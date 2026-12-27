use std::collections::HashMap;
use std::error::Error;
use std::hint::black_box;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ggb_bench::generate::Generator;
use ggb_bench::memory;
use ggb_bench::queries::{Kind, sample};
use ggb_bench::reference::Reference;
use ggb_bench::rng::Rng;
use ggb_core::{Change, Index, IndexBuilder, Live, Name, Order, Query, Results, Visible};
use ggb_platform::{NtfsTable, Scanner, Walker};
use rayon::prelude::*;

const HELP: &str = "\
Usage: ggb-bench <command> [options]

  generate  --out FILE [--count 1000000] [--seed 1]   Make up names and save an index
  search    --index FILE [--limit 20] QUERY           Search a saved index
  verify    [--count 100000] [--seed 1] [--queries 1000] [--closed 0]
                                                      Compare with the reference search
  bench     --index FILE [--samples 1000] [--seed 1] [--closed 0]
                                                      Measure search times. Closed is how many folders
                                                      in 10,000 the user can't open
  time      --index FILE [--samples 30] [--limit 100] [--order 0] WORD...
                                                         Time these searches: word, matches, median, 95th, load
                                                      Order: 0 best, 1 and 2 name, 3 and 4 size, 5 and 6 date
  live      --index FILE [--samples 200] [--seed 1]    Measure what it costs to keep an index up to date
  follow    --folder NEW_FOLDER [--steps 3000] [--seed 1] [--save FOLDER]
                                                      Change real files in a new folder, follow them through
                                                      the change journal, and compare. With --save, starts
                                                      from the whole drive (needs administrator rights), and
                                                      saves the index before and after a new scan (Windows)
  serve     --folder NEW_FOLDER [--rounds 4] [--seed 1]
                                                      Run the service on real files with random permissions,
                                                      and check what limited users get (Windows)
  host      --data FOLDER --stop FILE [--alongside PROCESS] [--pipe NAME] [--folder FOLDER] DRIVE...
                                                      Run the service until the stop file appears, or the
                                                      process with that number ends. Needs
                                                      administrator rights, except with --folder (Windows)
  ask       --do ready|count|list|check|time|space|idle [--pipe NAME] [--own yes] [--out FILE] [--stop FILE] DRIVE...
                                                      Try a running host as whoever runs this (Windows)
  scan      --out FILE [--threads N] [--method walk] [--buffer-kb 256] FOLDER...
                                                      Index real folders and save the result. The table
                                                      method reads a whole NTFS drive, and needs
                                                      administrator rights. With --permissions FILE, also
                                                      save the permissions of every folder (Windows)
  visible   --index FILE --permissions FILE --out FILE
                                                      Keep only what you may see (Windows)
  compare   [--details FILE] INDEX INDEX              Count the differences. The details hold real names
  list      --index FILE                              Print kind, size, date and path of everything
  stats     --index FILE                              Print totals about the names, but no names

Build with --release before measuring.";

/// Results on screen are far fewer, but this leaves room for scrolling.
const TOP: usize = 200;

type Outcome = Result<(), Box<dyn Error>>;

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_default();
    let outcome = Options::parse(args).and_then(|options| match command.as_str() {
        "generate" => generate(&options),
        "search" => search(&options),
        "verify" => verify(&options),
        "bench" => bench(&options),
        "time" => time(&options),
        "live" => live(&options),
        #[cfg(windows)]
        "follow" => follow(&options),
        #[cfg(windows)]
        "host" => host(&options),
        #[cfg(windows)]
        "ask" => ask(&options),
        #[cfg(windows)]
        "serve" => {
            ggb_bench::serve::run(&options.file("folder")?, options.number("rounds", 4)?, options.number("seed", 1)?)
        }
        "scan" => scan(&options),
        "list" => list(&options),
        "compare" => compare(&options),
        #[cfg(windows)]
        "visible" => visible(&options),
        "stats" => stats(&options),
        _ => Err(HELP.into()),
    });
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

struct Options {
    named: HashMap<String, String>,
    text: Vec<String>,
}

impl Options {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self, Box<dyn Error>> {
        let mut options = Self { named: HashMap::new(), text: Vec::new() };
        while let Some(arg) = args.next() {
            match arg.strip_prefix("--") {
                Some(name) => {
                    let value = args.next().ok_or_else(|| format!("--{name} needs a value"))?;
                    options.named.insert(name.into(), value);
                }
                None => options.text.push(arg),
            }
        }
        Ok(options)
    }

    fn number<T: FromStr>(&self, name: &str, default: T) -> Result<T, Box<dyn Error>> {
        match self.named.get(name) {
            Some(value) => value.parse().map_err(|_| format!("--{name} can't be {value}").into()),
            None => Ok(default),
        }
    }

    fn file(&self, name: &str) -> Result<PathBuf, Box<dyn Error>> {
        Ok(self.named.get(name).ok_or_else(|| format!("--{name} is required\n\n{HELP}"))?.into())
    }
}

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1e6
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1e3
}

fn generate(options: &Options) -> Outcome {
    let count = options.number("count", 1_000_000)?;
    let path = options.file("out")?;
    let mut generator = Generator::new(count, options.number("seed", 1)?);
    let start = Instant::now();
    let mut builder = IndexBuilder::with_capacity(count);
    for id in 0..count {
        builder.push(generator.next_entry(id))?;
    }
    let made = start.elapsed();
    let start = Instant::now();
    let (index, _) = builder.finish()?;
    let finished = start.elapsed();
    let peak = memory::private().map_or(0, |m| m.1);
    let start = Instant::now();
    index.save(&path)?;
    let name_bytes: usize = (0..index.len() as u32).map(|id| index.name(id).len()).sum();
    println!("entries              {}", index.len());
    println!("average name         {:.1} bytes", name_bytes as f64 / index.len().max(1) as f64);
    let depths =
        (0..index.len() as u32).map(|id| std::iter::successors(index.parent(id), |&p| index.parent(p)).count());
    let (total, deepest) = depths.fold((0, 0), |(total, most), depth| (total + depth, most.max(depth)));
    println!("folder depth         {:.1} average, {deepest} at most", total as f64 / index.len().max(1) as f64);
    println!("generate and add     {:.0} ms", ms(made));
    println!("finish               {:.0} ms", ms(finished));
    println!("save                 {:.0} ms", ms(start.elapsed()));
    println!("file                 {:.1} MB", mb(std::fs::metadata(&path)?.len()));
    println!("peak process memory  {:.1} MB, including the generator", mb(peak));
    Ok(())
}

fn search(options: &Options) -> Outcome {
    let index = Index::load(&options.file("index")?)?;
    let query = options.text.join(" ").parse::<Query>()?.sorted(order(options)?);
    let start = Instant::now();
    let results = index
        .search(&query, options.number("limit", 20)?, &AtomicBool::new(false))
        .ok_or("the search was cancelled")?;
    let time = start.elapsed();
    for id in results.ids {
        println!("{}", String::from_utf8_lossy(&index.path(id, b'\\')));
    }
    println!("{} matches in {:.2} ms", results.total, ms(time));
    Ok(())
}

fn verify(options: &Options) -> Outcome {
    let count = options.number("count", 100_000)?;
    let seed = options.number("seed", 1)?;
    let queries = options.number("queries", 1000)?;
    let mut generator = Generator::new(count, seed);
    let mut builder = IndexBuilder::with_capacity(count);
    let mut reference = Reference::default();
    for id in 0..count {
        let entry = generator.next_entry(id);
        builder.push(entry)?;
        reference.push(entry);
    }
    let (index, _) = builder.finish()?;
    let closed = options.number("closed", 0)?;
    let can_list = |id| is_open(id, closed);
    let visible = (closed > 0).then(|| index.visible(can_list));

    let checked: Vec<Result<bool, String>> = (0..queries)
        .into_par_iter()
        .map(|number: u64| {
            let kind = Kind::ALL[number as usize % Kind::ALL.len()];
            let mut sample = sample(&index, kind, &mut Rng::new(seed << 32 | number));
            let mut query: Query = sample.text.parse().map_err(|e| format!("{:?}: {e}", sample.text))?;
            query.order = Order::ALL[number as usize / Kind::ALL.len() % Order::ALL.len()];
            sample.meaning.order = query.order;
            let go = AtomicBool::new(false);
            let expected = reference.search_visible(&sample.meaning, &can_list);
            let all = find(&index, &query, visible.as_ref(), count, &go).ok_or("cancelled")?;
            let top = find(&index, &query, visible.as_ref(), TOP, &go).ok_or("cancelled")?;
            let same = all.total == expected.len()
                && all.ids == expected
                && top.total == expected.len()
                && top.ids == expected[..expected.len().min(TOP)];
            if !same {
                return Err(format!(
                    "{:?} by {:?}: reference found {}, core found {}",
                    sample.text,
                    query.order,
                    expected.len(),
                    all.total
                ));
            }
            Ok(!expected.is_empty())
        })
        .collect();
    let failures: Vec<_> = checked.iter().filter_map(|c| c.as_ref().err()).collect();
    for failure in failures.iter().take(10) {
        println!("MISMATCH {failure}");
    }
    let matching = checked.iter().filter(|c| matches!(c, Ok(true))).count();
    println!("{queries} queries on {count} names: {} mismatches, {matching} had results", failures.len());
    if failures.is_empty() { Ok(()) } else { Err("the two searches disagree".into()) }
}

/// Whether the made-up user can list this folder. `closed` in 10,000 are refused, but never the first
/// one, which is the drive.
fn is_open(id: u32, closed: usize) -> bool {
    id == 0 || Rng::new(u64::from(id) ^ 0x5EC0_0000_0000).below(10_000) >= closed
}

fn find(index: &Index, query: &Query, visible: Option<&Visible>, limit: usize, cancel: &AtomicBool) -> Option<Results> {
    match visible {
        Some(visible) => index.search_visible(query, visible, limit, cancel),
        None => index.search(query, limit, cancel),
    }
}

struct Times(Vec<Duration>);

impl Times {
    fn row(mut self, label: &str, average_matches: usize) {
        self.0.sort();
        let at = |percent: usize| ms(self.0[(self.0.len() * percent).div_ceil(100).max(1) - 1]);
        println!("| {label} | {average_matches} | {:.2} | {:.2} | {:.2} | {:.2} |", at(50), at(95), at(99), at(100));
    }
}

/// One search: parse, count, rank, and build paths for the top results.
fn timed(index: &Index, visible: Option<&Visible>, text: &str) -> Result<(Duration, usize), Box<dyn Error>> {
    let go = AtomicBool::new(false);
    let start = Instant::now();
    let query: Query = text.parse()?;
    let results = find(index, &query, visible, TOP, &go).ok_or("cancelled")?;
    for &id in &results.ids {
        black_box(index.path(id, b'\\'));
    }
    Ok((start.elapsed(), results.total))
}

fn order(options: &Options) -> Result<Order, Box<dyn Error>> {
    let number = options.number("order", 0)?;
    Order::ALL.get(number).copied().ok_or_else(|| "--order must be 0 to 6".into())
}

/// Times given searches, for comparing with other tools. Prints tab-separated lines.
fn time(options: &Options) -> Outcome {
    let samples: usize = options.number("samples", 30)?;
    let limit = options.number("limit", 100)?;
    if samples == 0 {
        return Err("--samples must be at least 1".into());
    }
    let order = order(options)?;
    let start = Instant::now();
    let index = Index::load(&options.file("index")?)?;
    println!("load\t{}\t{:.3}", index.len(), ms(start.elapsed()));
    for text in &options.text {
        let mut times = Vec::with_capacity(samples);
        let mut matches = 0;
        // The first two are warm-up.
        for round in 0..samples + 2 {
            let start = Instant::now();
            let results = index
                .search(&text.parse::<Query>()?.sorted(order), limit, &AtomicBool::new(false))
                .ok_or("the search was cancelled")?;
            for &id in &results.ids {
                black_box(index.path(id, b'\\'));
            }
            if round >= 2 {
                times.push(start.elapsed());
            }
            matches = results.total;
        }
        times.sort();
        let at = |percent: usize| ms(times[(times.len() * percent).div_ceil(100).max(1) - 1]);
        println!("search\t{text}\t{matches}\t{:.3}\t{:.3}", at(50), at(95));
    }
    // As the service does it: for one user, with what is directly in the folder and the largest below.
    let visible = index.visible(|_| true);
    let mut times: Vec<_> = (0..samples + 2)
        .map(|_| {
            let start = Instant::now();
            black_box(index.space(0, Some(&visible), |_| None, 2000, 4000));
            start.elapsed()
        })
        .collect();
    times.sort();
    println!("space\t{}\t{:.3}\t{:.3}", index.len(), ms(times[times.len() / 2]), ms(times[times.len() * 95 / 100]));
    if let Some((now, peak)) = memory::private() {
        println!("memory\t{:.1}\t{:.1}", mb(now), mb(peak));
    }
    Ok(())
}

/// A random change to a random file, with the index as the only record of what is there.
fn random_change(live: &Live, kind: &str, rng: &mut Rng, names: &mut Generator) -> Change {
    let index = live.index();
    let mut any = |wanted: &dyn Fn(u32) -> bool| loop {
        let id = rng.below(index.len()) as u32;
        // Entries that are gone have no parent, and the top folder must stay.
        if index.parent(id).is_some() && wanted(id) {
            return id;
        }
    };
    let id = any(&|id| index.is_dir(id) == (kind == "rename a folder"));
    let folder = any(&|id| index.is_dir(id));
    let parent = index.parent(id).map(|parent| live.file(parent));
    let mut change = Change {
        file: live.file(id),
        names: vec![Name { folder: parent, name: index.name(id).to_vec() }],
        size: index.size(id),
        used: index.used(id),
        modified: index.modified(id) + 1,
        is_dir: index.is_dir(id),
    };
    match kind {
        "create" => {
            change.file = rng.next_u64();
            change.names = vec![Name { folder: Some(live.file(folder)), name: names.next_name(false).to_vec() }];
        }
        "delete" => change.names.clear(),
        "move" => change.names[0].folder = Some(live.file(folder)),
        "rename" | "rename a folder" => change.names[0].name = names.next_name(change.is_dir).to_vec(),
        _ => change.size += 1,
    }
    change
}

#[cfg(windows)]
fn follow(options: &Options) -> Outcome {
    use ggb_bench::follow::{
        Files, check_positions, drive_of, in_index, index_path, lost, on_disk, refused, saved_place, scan_folder,
        tamper,
    };
    use ggb_platform::{Follower, OPEN_FILES, SECOND_LOOK, Start, scan_table};
    let folder = options.file("folder")?;
    let steps: usize = options.number("steps", 3000)?;
    let seed = options.number("seed", 1)?;
    let save = options.file("save").ok();
    // Only ever touches a folder that it made itself, and one file beside it.
    std::fs::create_dir(&folder).map_err(|e| format!("can't make a new folder there: {e}"))?;
    let root = std::fs::canonicalize(&folder)?;
    let drive = drive_of(&root);
    let saved = root.with_extension("saved.ggb");

    let run = || -> Outcome {
        let start = || {
            let scan = if save.is_some() { scan_table() } else { scan_folder(&root) };
            let begin = Instant::now();
            let (follower, from) = Follower::start(&drive, &saved, scan).map_err(|error| -> Box<dyn Error> {
                if refused(&error) { "Windows allows this only for administrators".into() } else { error.into() }
            })?;
            Ok::<_, Box<dyn Error>>((follower, from, begin.elapsed()))
        };
        let (mut follower, from, time) = start()?;
        println!("{from:?}: {} names in {:.0} ms", follower.read().live().count(), ms(time));
        check_positions(&drive)?;
        std::fs::write(root.join("first.txt"), "hello")?;
        follower.catch_up()?;
        let time = Instant::now();
        follower.save(&saved)?;
        println!("saved {:.1} MB in {:.0} ms", mb(std::fs::metadata(&saved)?.len()), ms(time.elapsed()));

        let mut files = Files::new(root.clone(), seed);
        let mut rng = Rng::new(seed ^ 0xF0);
        let mut mistakes = 0;
        let (mut restarts, mut crashes, mut rescans) = (0, 0, 0);
        let mut slowest = (Duration::ZERO, Duration::ZERO);
        for step in 1..=steps / 2 {
            files.step()?;
            if rng.one_in(50) {
                follower.catch_up()?;
            }
            if rng.one_in(150) {
                follower.save(&saved)?;
            }
            if rng.one_in(100) {
                // Stop, with or without saving first, and miss some changes.
                if rng.one_in(2) {
                    follower.save(&saved)?;
                    restarts += 1;
                } else {
                    crashes += 1;
                }
                drop(follower);
                (0..rng.below(40)).try_for_each(|_| files.step())?;
                let (next, from, time) = start()?;
                if !matches!(from, Start::Resumed) {
                    return Err(format!("expected to resume, but: {from:?}").into());
                }
                follower = next;
                let begin = Instant::now();
                follower.catch_up()?;
                slowest = (slowest.0.max(time), slowest.1.max(begin.elapsed()));
            }
            if step % (steps / 4).max(1) == 0 {
                // Everything that must lead to a new scan, both at the start and while running.
                // Whole drives take long to scan, so there once is enough.
                let tries = if save.is_some() { 1 } else { 3 };
                for lost in lost(follower.position()).into_iter().take(tries) {
                    follower.save(&saved)?;
                    tamper(&saved, lost)?;
                    drop(follower);
                    (0..10).try_for_each(|_| files.step())?;
                    let (next, from, _) = start()?;
                    if !matches!(from, Start::TooOld) {
                        return Err(format!("{lost:?} was not noticed: {from:?}").into());
                    }
                    follower = next;
                    follower.catch_up()?;
                    let (before, version) = (follower.stats.rescans, follower.read().version());
                    follower.go_to(lost);
                    follower.catch_up()?;
                    if follower.stats.rescans != before + 1 || follower.read().version() == version {
                        return Err(format!("{lost:?} was not noticed while running").into());
                    }
                    rescans += 2;
                }
                follower.save(&saved)?;
                let mut bytes = std::fs::read(&saved)?;
                let at = rng.below(bytes.len());
                bytes[at] ^= 4;
                std::fs::write(&saved, bytes)?;
                drop(follower);
                let (next, from, _) = start()?;
                if !matches!(from, Start::Unreadable(_)) {
                    return Err(format!("damage was not noticed: {from:?}").into());
                }
                follower = next;
                rescans += 1;

                // Now with changes going on during the lookups.
                std::thread::scope(|scope| -> Outcome {
                    let busy = scope.spawn(|| (0..steps / 4).try_for_each(|_| files.step()));
                    while !busy.is_finished() {
                        follower.catch_up()?;
                    }
                    Ok(busy.join().expect("the changing thread panicked")?)
                })?;
                // Windows reports only the first of these two writes, because the file stays open.
                let mut held = std::fs::File::create(root.join(format!("held {step}.log")))?;
                held.write_all(b"reported")?;
                follower.catch_up()?;
                std::thread::sleep(SECOND_LOOK + Duration::from_millis(50));
                follower.catch_up()?;
                // The second write happens while nobody is following.
                follower.save(&saved)?;
                drop(follower);
                held.write_all(b", not reported")?;
                // A folder's record can keep its old date. After a pause, that shows.
                std::thread::sleep(OPEN_FILES);
                (0..60).try_for_each(|_| files.step())?;
                files.close();
                (follower, _, _) = start()?;
                follower.catch_up()?;
                // The second look must survive a crash right after saving.
                let before = follower.position().at;
                files.step()?;
                follower.catch_up()?;
                follower.save(&saved)?;
                if saved_place(&saved)? > before {
                    return Err("the saved place skips the second look".into());
                }
                (follower, _, _) = start()?;
                follower.catch_up()?;
                std::thread::sleep(SECOND_LOOK + Duration::from_millis(50));
                follower.catch_up()?;
                // Before looking at the files, in case that makes Windows write something down.
                let indexed = in_index(follower.read().live().index(), &index_path(&root));
                let real = on_disk(&root)?;
                drop(held);
                let missing = real.keys().filter(|path| !indexed.contains_key(*path)).count();
                let extra = indexed.keys().filter(|path| !real.contains_key(*path)).count();
                let differ = |part: &dyn Fn(&(bool, u64, i64)) -> i64| {
                    let both = real.iter().filter_map(|(path, a)| indexed.get(path).map(|b| (a, b)));
                    both.filter(|(a, b)| !a.0 && part(a) != part(b)).count()
                };
                let kinds = real.iter().filter(|(path, a)| indexed.get(*path).is_some_and(|b| a.0 != b.0)).count();
                let (size, date) = (differ(&|f| f.1 as i64), differ(&|f| f.2));
                let gap = |path: &Vec<u8>, a: &(bool, u64, i64)| indexed.get(path).map_or(0, |b| a.2.abs_diff(b.2));
                let gaps: Vec<_> = real.iter().filter(|(_, a)| a.0).map(|(path, a)| gap(path, a)).collect();
                // The journal has its own clock reading, which can fall just past the next second.
                let by_one = gaps.iter().filter(|&&gap| gap == 1).count();
                let by_more = gaps.iter().filter(|&&gap| gap > 1).count();
                println!(
                    "step {step}: {} items; missing {missing}, extra {extra}, wrong kind {kinds}, wrong size {size}, wrong date {date}, folder dates off by a second {by_one}, by more {by_more}",
                    real.len()
                );
                mistakes += missing + extra + kinds + size + date + by_more;
            }
        }
        println!(
            "{} steps worked; {restarts} restarts after saving, {crashes} without, {rescans} forced scans; slowest start {:.0} ms, catching up {:.0} ms",
            files.done,
            ms(slowest.0),
            ms(slowest.1)
        );
        let stats = &follower.stats;
        println!(
            "since the last start: {} looked up in {:.0} ms, {} unclear, at most {} waiting; {} files left open, checked in {:.1} ms",
            stats.looked_up,
            ms(stats.time),
            stats.unclear,
            stats.waiting,
            follower.open_files(),
            ms(stats.open_time)
        );
        if let Some(save) = &save {
            // Saves only the names, to compare with a new scan.
            let mut keep = |name: &str| -> Outcome {
                for _ in 0..20 {
                    follower.catch_up()?;
                    if follower.read().live().waiting() == 0 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(200));
                }
                // Removes what is gone.
                follower.save(&saved)?;
                Ok(follower.read().live().index().save(&save.join(name))?)
            };
            keep("follow-before.ggb")?;
            scan_table()(&drive)?.index.save(&save.join("follow-scan.ggb"))?;
            keep("follow-after.ggb")?;
        }
        std::fs::remove_dir_all(&root)?;
        follower.catch_up()?;
        std::thread::sleep(SECOND_LOOK + Duration::from_millis(50));
        follower.catch_up()?;
        let left =
            in_index(follower.read().live().index(), &index_path(&root)).len() + follower.read().live().waiting();
        println!("after deleting the folder: {left} left in the index or waiting");
        if mistakes + left > 0 { Err(format!("{} differences", mistakes + left).into()) } else { Ok(()) }
    };
    let outcome = run();
    // After an error these are still there. Everything in them was made here.
    if root.exists() {
        std::fs::remove_dir_all(&root)?;
    }
    if saved.exists() {
        std::fs::remove_file(&saved)?;
    }
    outcome
}

fn live(options: &Options) -> Outcome {
    const KINDS: [&str; 6] = ["size and date", "create", "delete", "rename", "move", "rename a folder"];
    let samples: usize = options.number("samples", 200)?;
    let mut rng = Rng::new(options.number("seed", 1)?);
    if samples == 0 {
        return Err("--samples must be at least 1".into());
    }
    let mut names = Generator::new(1, 7);
    let index = Index::load(&options.file("index")?)?;
    let report = |label: &str, live: &Live| {
        let process = memory::private()
            .map_or(String::new(), |(now, peak)| format!(", process {:.1} MB, peak {:.1} MB", mb(now), mb(peak)));
        println!(
            "{label}: {} rows, {} exist, {:.1} MB{process}",
            live.index().len(),
            live.count(),
            mb(live.heap_bytes() as u64)
        );
    };
    println!("index alone: {} rows, {:.1} MB", index.len(), mb(index.heap_bytes() as u64));
    let files: Vec<u64> = (0..index.len() as u64).map(|id| id << 1 | 1 << 48).collect();
    let start = Instant::now();
    let mut live = Live::new(index, files, &[]);
    println!("made ready for changes in {:.0} ms", ms(start.elapsed()));
    report("ready", &live);

    let searches = |live: &Live, label: &str| -> Outcome {
        timed(live.index(), None, "warm up")?;
        for text in ["e", "report", "config"] {
            let times: Result<Vec<_>, _> = (0..samples).map(|_| timed(live.index(), None, text).map(|t| t.0)).collect();
            Times(times?).row(&format!("Search {text}, {label}"), 0);
        }
        Ok(())
    };
    println!("\n| What | Matches | Median ms | 95th | 99th | Worst |\n|---|---|---|---|---|---|");
    searches(&live, "before changes")?;
    for size in [1, 100, 10_000] {
        for kind in KINDS {
            let mut times = Vec::new();
            for _ in 0..(samples / size).max(3) {
                let changes: Vec<_> = (0..size).map(|_| random_change(&live, kind, &mut rng, &mut names)).collect();
                let start = Instant::now();
                live.apply(&changes)?;
                times.push(start.elapsed());
            }
            Times(times).row(&format!("{size} x {kind}"), 0);
        }
    }
    report("\nafter these changes", &live);
    // Until a tenth is gone, close to where it gets cleaned up.
    while live.index().len() - live.count() < live.index().len() / 10 {
        let changes: Vec<_> =
            (0..10_000).map(|n| random_change(&live, KINDS[1 + n % 4], &mut rng, &mut names)).collect();
        live.apply(&changes)?;
    }
    report("a tenth gone", &live);
    searches(&live, "a tenth gone")?;
    let start = Instant::now();
    let visible = live.index().visible(|_| true);
    println!("visible worked out in {:.1} ms, {} shown", ms(start.elapsed()), visible.count());
    let start = Instant::now();
    live.compact();
    println!("compacted in {:.0} ms", ms(start.elapsed()));
    let path = options.file("index")?.with_extension("live-test");
    let start = Instant::now();
    let saved = live.save(&path, b"");
    let time = start.elapsed();
    let bytes = std::fs::metadata(&path).map_or(0, |data| data.len());
    let start = Instant::now();
    let loaded = Live::load(&path).map(|(live, _)| live.count());
    println!("saved {:.1} MB in {:.0} ms, loaded in {:.0} ms", mb(bytes), ms(time), ms(start.elapsed()));
    let _ = std::fs::remove_file(&path);
    saved?;
    assert_eq!(loaded?, live.count());
    report("compacted", &live);
    searches(&live, "compacted")
}

fn bench(options: &Options) -> Outcome {
    let samples: usize = options.number("samples", 1000)?;
    if samples == 0 {
        return Err("--samples must be at least 1".into());
    }
    let mut rng = Rng::new(options.number("seed", 1)?);
    let start = Instant::now();
    let index = Index::load(&options.file("index")?)?;
    println!("entries {}, threads {}, samples {samples}", index.len(), rayon::current_num_threads());
    println!("load {:.0} ms, index arrays {:.1} MB", ms(start.elapsed()), mb(index.heap_bytes() as u64));
    if let Some((now, peak)) = memory::private() {
        println!("process memory after loading {:.1} MB, peak {:.1} MB", mb(now), mb(peak));
    }
    let closed = options.number("closed", 0)?;
    let start = Instant::now();
    let visible = (closed > 0).then(|| index.visible(|id| is_open(id, closed)));
    if let Some(visible) = &visible {
        let share = 100.0 * visible.count() as f64 / index.len() as f64;
        println!("visible {share:.1} %, worked out in {:.1} ms without checking permissions", ms(start.elapsed()));
    }
    let visible = visible.as_ref();
    timed(&index, visible, "warm up")?;

    println!("\n| Query type | Average matches | Median ms | 95th | 99th | Worst |");
    println!("|---|---|---|---|---|---|");
    for kind in Kind::ALL {
        let mut times = Vec::with_capacity(samples);
        let mut matches = 0;
        for _ in 0..samples {
            let (time, total) = timed(&index, visible, &sample(&index, kind, &mut rng).text)?;
            times.push(time);
            matches += total;
        }
        Times(times).row(&format!("{kind:?}"), matches / samples);
    }

    // Typing leaves gaps, so threads go to sleep and have to be woken for each key.
    let phrases = ["report", "index.js", "config data", "img_2019", "microsoft windows", "system32", "final budget"];
    let keys = phrases.iter().flat_map(|p| p.char_indices().map(|(at, c)| &p[..at + c.len_utf8()]));
    let mut times = Vec::new();
    let mut matches = 0;
    for text in keys.cycle().take(samples.div_ceil(2)) {
        std::thread::sleep(Duration::from_millis(15));
        let (time, total) = timed(&index, visible, text)?;
        times.push(time);
        matches += total;
    }
    let count = times.len();
    Times(times).row("Typing, with pauses", matches / count);

    // Cancel at a random moment, and time how long the search takes to notice.
    let query: Query = "e a".parse()?;
    let mut stops = Vec::new();
    for _ in 0..samples {
        let cancel = AtomicBool::new(false);
        let delay = Duration::from_micros(rng.below(1500) as u64);
        let stopped = std::thread::scope(|scope| {
            let search = scope.spawn(|| (index.search(&query, TOP, &cancel).is_none(), Instant::now()));
            let start = Instant::now();
            while start.elapsed() < delay {
                std::hint::spin_loop();
            }
            let asked = Instant::now();
            cancel.store(true, Ordering::Relaxed);
            let (cancelled, ended) = search.join().expect("search thread panicked");
            cancelled.then(|| ended.saturating_duration_since(asked))
        });
        stops.extend(stopped);
    }
    if !stops.is_empty() {
        let label = format!("Time to cancel ({} of {samples} stopped early)", stops.len());
        Times(stops).row(&label, 0);
    }
    Ok(())
}

fn scan(options: &Options) -> Outcome {
    let out = options.file("out")?;
    if options.text.is_empty() {
        return Err("name at least one folder to scan".into());
    }
    let method = options.named.get("method").map_or("walk", |method| method);
    let default = if method == "table" { NtfsTable::default().threads } else { Walker::default().threads };
    let threads = options.number("threads", default)?;
    let scanner: Box<dyn Scanner> = match method {
        "walk" => Box::new(Walker { threads }),
        "table" => Box::new(NtfsTable {
            threads,
            buffer_bytes: options.number("buffer-kb", 256)? * 1024,
            details: options.named.contains_key("permissions"),
        }),
        _ => return Err("--method must be walk or table".into()),
    };
    let mut builder = IndexBuilder::default();
    if options.named.contains_key("permissions") && options.text.len() > 1 {
        return Err("--permissions works with one drive at a time".into());
    }
    let mut permissions = Vec::new();
    let start = Instant::now();
    for root in &options.text {
        let before = Instant::now();
        let mut report = scanner.scan(Path::new(root), &mut builder, &AtomicBool::new(false))?;
        permissions.append(&mut report.permissions);
        println!("{root}: {:.2} s, {method}, {threads} threads", before.elapsed().as_secs_f64());
        if !report.table_time.is_zero() {
            println!("  of which reading the table {:.2} s", report.table_time.as_secs_f64());
        }
        println!("  files {}, folders {}, links {}", report.files, report.folders, report.links);
        println!(
            "  denied {}, vanished {}, failed {}, unplaced {}",
            report.denied.len(),
            report.vanished,
            report.failed.len(),
            report.unplaced
        );
        println!(
            "  not entered: other file systems {}, online only {}",
            report.other_file_systems.len(),
            report.online_only.len()
        );
        // Only the reasons: paths on a real drive are private.
        let mut reasons = HashMap::<_, usize>::new();
        for (_, error) in &report.failed {
            *reasons.entry(error.to_string()).or_default() += 1;
        }
        for (reason, count) in reasons {
            println!("    {count} x {reason}");
        }
    }
    let scanned = start.elapsed();
    let (index, _) = builder.finish()?;
    let peak = memory::private().map_or(0, |m| m.1);
    index.save(&out)?;
    #[cfg(windows)]
    if let Some(path) = options.named.get("permissions") {
        save_permissions(&index, permissions, Path::new(path))?;
    }
    println!(
        "total {:.2} s, {} entries, {:.0} per second",
        scanned.as_secs_f64(),
        index.len(),
        index.len() as f64 / scanned.as_secs_f64()
    );
    println!("index arrays {:.1} MB, peak process memory {:.1} MB", mb(index.heap_bytes() as u64), mb(peak));
    Ok(())
}

#[cfg(windows)]
fn save_permissions(index: &Index, numbers: Vec<(u32, u32)>, path: &Path) -> Outcome {
    use ggb_bench::folder_rules::FolderRules;

    println!("may read any folder's permissions: {}", ggb_service::access::read_any_rule()?);
    let start = Instant::now();
    let mut rules = match numbers.is_empty() {
        true => FolderRules::from_folders(index),
        false => FolderRules::from_numbers(index, numbers),
    };
    let missing = rules.add_missing(index);
    println!(
        "permissions of {} folders: {} different sets, {} unknown, {} disagreements, {missing} without a number, looked up in {:.0} ms",
        rules.folders(),
        rules.different(),
        rules.unknown(),
        rules.disagreements,
        ms(start.elapsed())
    );
    Ok(rules.save(path)?)
}

/// Saves only what the user running this may see.
#[cfg(windows)]
fn visible(options: &Options) -> Outcome {
    use ggb_bench::folder_rules::FolderRules;
    use ggb_core::Entry;
    use ggb_service::access::User;

    let index = Index::load(&options.file("index")?)?;
    let rules = FolderRules::load(&options.file("permissions")?)?;
    let start = Instant::now();
    let visible = rules.visible_to(&User::current()?, &index)?;
    let time = start.elapsed();
    let mut builder = IndexBuilder::default();
    let mut new_ids = vec![None; index.len()];
    // Parents have lower IDs than their contents in every index that a scan makes.
    for id in (0..index.len() as u32).filter(|&id| visible.contains(id)) {
        let entry = Entry {
            name: index.name(id),
            parent: index.parent(id).and_then(|parent| new_ids[parent as usize]),
            size: index.size(id),
            used: index.used(id),
            modified: index.modified(id),
            is_dir: index.is_dir(id),
        };
        new_ids[id as usize] = Some(builder.push(entry)?);
    }
    builder.finish()?.0.save(&options.file("out")?)?;
    println!("{} of {} entries are visible, worked out in {:.1} ms", visible.count(), index.len(), ms(time));
    Ok(())
}

fn list(options: &Options) -> Outcome {
    let index = Index::load(&options.file("index")?)?;
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for id in 0..index.len() as u32 {
        let kind = if index.is_dir(id) { "d" } else { "f" };
        write!(out, "{kind} {} {} ", index.size(id), index.modified(id))?;
        out.write_all(&index.path(id, b'/'))?;
        writeln!(out)?;
    }
    out.flush()?;
    Ok(())
}

fn compare(options: &Options) -> Outcome {
    let [left, right] = &options.text[..] else {
        return Err("name two index files".into());
    };
    let indexes = [Index::load(Path::new(left))?, Index::load(Path::new(right))?];
    let mut details = match options.named.get("details") {
        Some(path) => Some(std::io::BufWriter::new(std::fs::File::create(path)?)),
        None => None,
    };
    let sorted = indexes.each_ref().map(|index| {
        let mut paths: Vec<_> = (0..index.len() as u32).into_par_iter().map(|id| (index.path(id, b'/'), id)).collect();
        paths.par_sort_unstable();
        paths
    });
    let mut counts = std::collections::BTreeMap::<String, usize>::new();
    let mut note =
        |what: String, index: &Index, id: u32, second: Option<(u64, i64)>, path: &[u8]| -> std::io::Result<()> {
            if let Some(out) = &mut details {
                let (size, date) = second.unwrap_or_default();
                write!(out, "{what}\t{}\t{}\t{size}\t{date}\t", index.size(id), index.modified(id))?;
                out.write_all(path)?;
                writeln!(out)?;
            }
            *counts.entry(what).or_default() += 1;
            Ok(())
        };
    let kind = |index: &Index, id| if index.is_dir(id) { "folder" } else { "file or link" };
    let (mut a, mut b) = (0, 0);
    while a < sorted[0].len() || b < sorted[1].len() {
        let order = match (sorted[0].get(a), sorted[1].get(b)) {
            (Some(left), Some(right)) => left.0.cmp(&right.0),
            (Some(_), None) => std::cmp::Ordering::Less,
            _ => std::cmp::Ordering::Greater,
        };
        if order.is_lt() {
            let (path, id) = &sorted[0][a];
            note(format!("only in the first, {}", kind(&indexes[0], *id)), &indexes[0], *id, None, path)?;
        } else if order.is_gt() {
            let (path, id) = &sorted[1][b];
            note(format!("only in the second, {}", kind(&indexes[1], *id)), &indexes[1], *id, None, path)?;
        } else {
            let ((path, left), (_, right)) = (&sorted[0][a], &sorted[1][b]);
            let values = |index: &Index, id| (index.is_dir(id), index.size(id), index.modified(id));
            let (left_values, right_values) = (values(&indexes[0], *left), values(&indexes[1], *right));
            if left_values != right_values {
                let mut parts = Vec::new();
                if left_values.0 != right_values.0 {
                    parts.push("kind");
                }
                if left_values.1 != right_values.1 {
                    parts.push("size");
                }
                if left_values.2 != right_values.2 {
                    parts.push("date");
                }
                let what = format!("different {}, {}", parts.join(" and "), kind(&indexes[0], *left));
                note(what, &indexes[0], *left, Some((right_values.1, right_values.2)), path)?;
            }
        }
        a += usize::from(!order.is_gt());
        b += usize::from(!order.is_lt());
    }
    println!("entries {} and {}", indexes[0].len(), indexes[1].len());
    for (what, count) in &counts {
        println!("  {count:>8}  {what}");
    }
    if counts.is_empty() {
        println!("  no differences");
    }
    Ok(())
}

fn stats(options: &Options) -> Outcome {
    let index = Index::load(&options.file("index")?)?;
    let ids = 0..index.len() as u32;
    let share = |test: &dyn Fn(u32) -> bool| {
        100.0 * ids.clone().filter(|&id| test(id)).count() as f64 / index.len().max(1) as f64
    };
    let spread = |label: &str, value: &dyn Fn(u32) -> usize| {
        let mut values: Vec<_> = ids.clone().map(value).collect();
        values.sort_unstable();
        let at = |percent: usize| values[(values.len() - 1) * percent / 100];
        let average = values.iter().sum::<usize>() as f64 / values.len() as f64;
        println!(
            "{label:<16} average {average:.1}, median {}, 95th {}, 99th {}, most {}",
            at(50),
            at(95),
            at(99),
            at(100)
        );
    };
    if index.is_empty() {
        return Err("the index is empty".into());
    }
    let mut children = vec![0; index.len()];
    for parent in ids.clone().filter_map(|id| index.parent(id)) {
        children[parent as usize] += 1;
    }
    println!("entries          {}", index.len());
    spread("name bytes", &|id| index.name(id).len());
    spread("folder depth", &|id| std::iter::successors(index.parent(id), |&p| index.parent(p)).count());
    println!("folders          {:.1} %", share(&|id| index.is_dir(id)));
    println!("largest folder   {} entries", children.iter().max().unwrap_or(&0));
    println!("not ASCII        {:.2} %", share(&|id| !index.name(id).is_ascii()));
    println!("invalid Unicode  {:.4} %", share(&|id| std::str::from_utf8(index.name(id)).is_err()));
    println!("no extension     {:.1} % of all", share(&|id| !index.is_dir(id) && !index.name(id).contains(&b'.')));
    let distinct: std::collections::HashSet<_> = ids.clone().map(|id| index.name(id)).collect();
    println!("distinct names   {:.1} %", 100.0 * distinct.len() as f64 / index.len() as f64);
    Ok(())
}

#[cfg(windows)]
fn host(options: &Options) -> Outcome {
    let folder = options.file("folder").ok();
    let pipe = pipe(options, folder.is_some());
    let id = options.number("alongside", 0)?;
    let alongside = if id == 0 { None } else { Some(ggb_bench::ask::Other::new(id)?) };
    ggb_bench::ask::host(&options.file("data")?, &pipe, &options.file("stop")?, alongside, folder, &options.text)
}

#[cfg(windows)]
fn ask(options: &Options) -> Outcome {
    use ggb_bench::ask;
    let pipe = pipe(options, options.named.contains_key("own"));
    let drive = || options.text.first().ok_or("name a drive, such as C:");
    match options.named.get("do").map_or("", |what| what) {
        "ready" => ask::ready(&pipe, &options.file("stop")?),
        "count" => ask::count(&pipe, &options.text),
        "list" => ask::list(&pipe, drive()?, options.file("walk").ok().as_deref(), &options.file("out")?),
        "check" => ask::check(&pipe, drive()?, options.number("folders", 1000)?),
        "time" => ask::time(&pipe, options.number("samples", 200)?.max(1)),
        "space" => ask::space(&pipe),
        "idle" => ask::idle(&pipe, Duration::from_secs(options.number("seconds", 30)?)),
        _ => Err("--do must be ready, count, list, check, time, space or idle".into()),
    }
}

#[cfg(windows)]
fn pipe(options: &Options, own: bool) -> ggb_bench::ask::Pipe {
    use ggb_service::client::RunBy;
    let name = format!(r"\\.\pipe\{}", options.named.get("pipe").map_or("ggbrowser-test", |name| name));
    ggb_bench::ask::Pipe { name, run_by: if own { RunBy::AlsoThisAccount } else { RunBy::Administrator } }
}
