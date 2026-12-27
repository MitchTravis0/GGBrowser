//! Tries the service on whole drives: `host` runs it as administrator, and `ask` is an ordinary user.
//!
//! Prints totals only, never file names.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ggb_core::{Entry, Index, IndexBuilder};
use ggb_platform::{Scan, scan_table};
use ggb_service::client::{Client, RunBy};
use ggb_service::protocol::{DriveState, Item, MOST_RESULTS, Reply, Request, Results};
use ggb_service::{Service, Settings};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};

use crate::follow::scan_folder;
use crate::memory;
use crate::rng::Rng;

type Outcome<T = ()> = Result<T, Box<dyn Error>>;

/// Where the service is, and who may be running it.
pub struct Pipe {
    pub name: String,
    pub run_by: RunBy,
}

impl Pipe {
    fn connect(&self) -> io::Result<Client> {
        Client::connect(&self.name, self.run_by)
    }
}

/// The host ends by itself after this long, in case nobody makes the stop file.
const LONGEST: Duration = Duration::from_secs(30 * 60);

/// Another process, to notice when it ends.
pub struct Other(OwnedHandle);

impl Other {
    pub fn new(id: u32) -> io::Result<Self> {
        // SAFETY: the handle is owned once it is known to be valid.
        unsafe {
            let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, id);
            if handle.is_null() {
                Err(io::Error::last_os_error())
            } else {
                Ok(Self(OwnedHandle::from_raw_handle(handle)))
            }
        }
    }

    fn has_ended(&self) -> bool {
        // SAFETY: the handle is open. Zero means not to wait.
        unsafe { WaitForSingleObject(self.0.as_raw_handle(), 0) == WAIT_OBJECT_0 }
    }
}

/// Runs the service until the file `stop` appears or `alongside` ends. With `folder` it indexes only that, which needs no
/// administrator rights.
pub fn host(
    data: &Path,
    pipe: &Pipe,
    stop: &Path,
    alongside: Option<Other>,
    folder: Option<PathBuf>,
    drives: &[String],
) -> Outcome {
    let started = Instant::now();
    let make = |folder: Option<PathBuf>| -> Box<dyn Fn() -> Scan + Send> {
        Box::new(move || folder.as_deref().map_or_else(scan_table, scan_folder))
    };
    let service = Service::start(Settings {
        pipe: pipe.name.clone(),
        data: data.into(),
        drives: drives.iter().map(|drive| (drive.clone(), make(folder.clone()))).collect(),
        make_journal: None,
        log: Box::new(move |line| println!("{:7.1} s  {line}", started.elapsed().as_secs_f64())),
    })?;
    let mut ready = false;
    let mut last = (Instant::now(), cpu_time());
    while !stop.exists() && !alongside.as_ref().is_some_and(Other::has_ended) && started.elapsed() < LONGEST {
        if service.is_broken() {
            return Err("a part of the service broke down".into());
        }
        std::thread::sleep(Duration::from_millis(200));
        if !ready && states(&mut pipe.connect()?)?.iter().all(|state| *state != DriveState::Starting) {
            ready = true;
            for drive in drives {
                let total = search(&mut pipe.connect()?, &format!("under:{drive}"), 0)?.total;
                println!("{drive} {total} names for the account that runs the service");
            }
        }
        if last.0.elapsed() >= Duration::from_secs(10) {
            let cpu = cpu_time();
            let (now, peak) = memory::private().unwrap_or_default();
            println!(
                "{:7.1} s  processor {:.1} % of one core, memory {:.0} MB, peak {:.0} MB",
                started.elapsed().as_secs_f64(),
                (cpu - last.1).as_secs_f64() / last.0.elapsed().as_secs_f64() * 100.0,
                now as f64 / 1e6,
                peak as f64 / 1e6
            );
            last = (Instant::now(), cpu);
        }
    }
    let stopping = Instant::now();
    drop(service);
    println!("saved and stopped in {:.1} s", stopping.elapsed().as_secs_f64());
    Ok(())
}

/// Processor time this program has used so far.
fn cpu_time() -> Duration {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut times = [FILETIME::default(); 4];
    let [created, ended, kernel, user] = &mut times;
    // SAFETY: all four point to live, writable values.
    if unsafe { GetProcessTimes(GetCurrentProcess(), created, ended, kernel, user) } == 0 {
        return Duration::ZERO;
    }
    let ticks = |time: FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
    Duration::from_nanos((ticks(times[2]) + ticks(times[3])) * 100)
}

fn states(client: &mut Client) -> Outcome<Vec<DriveState>> {
    match client.ask(&Request::Status)? {
        Reply::Status(drives) => Ok(drives.iter().map(|drive| drive.state).collect()),
        other => Err(format!("instead of a status: {other:?}").into()),
    }
}

fn search(client: &mut Client, text: &str, limit: u32) -> Outcome<Results> {
    match client.ask(&Request::Search { text: text.into(), limit, order: Default::default() })? {
        Reply::Results(results) => Ok(results),
        // Doesn't repeat the query, which can hold a file name.
        _ => Err("the service refused a search".into()),
    }
}

/// Waits until every drive is ready.
pub fn ready(pipe: &Pipe, stop: &Path) -> Outcome {
    let start = Instant::now();
    loop {
        if stop.exists() {
            return Err("the service has stopped".into());
        }
        match pipe.connect() {
            Ok(mut client) => {
                let states = states(&mut client)?;
                if states.contains(&DriveState::Failed) {
                    return Err("a drive could not be indexed".into());
                }
                if states.iter().all(|state| *state == DriveState::Ready) {
                    println!("every drive ready after {:.1} s of waiting", start.elapsed().as_secs_f64());
                    return Ok(());
                }
            }
            // Waiting doesn't turn it into the real service.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => return Err(error.into()),
            Err(_) => {}
        }
        if start.elapsed() > Duration::from_secs(300) {
            return Err("not ready after five minutes".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub fn count(pipe: &Pipe, drives: &[String]) -> Outcome {
    let mut client = pipe.connect()?;
    for drive in drives {
        println!("{drive} {} names for this account", search(&mut client, &format!("under:{drive}"), 0)?.total);
    }
    Ok(())
}

/// One part of a drive, small enough in the end to get all its names in one search.
#[derive(Clone)]
enum Part {
    /// Changed on these days, counted from 1970.
    Days(i64, i64),
    /// Files changed on one day, of these sizes. Folders have no size, so they are missing here.
    Sizes(i64, u64, u64),
}

const FIRST_DAY: i64 = 0;
const LAST_DAY: i64 = 60_000;

fn date(day: i64) -> String {
    // Howard Hinnant's algorithm, with years that begin in March.
    let day = day + 719_468;
    let era = day.div_euclid(146_097);
    let of_era = day.rem_euclid(146_097);
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let month = (5 * of_year + 2) / 153;
    let (d, m) = (of_year - (153 * month + 2) / 5 + 1, if month < 10 { month + 3 } else { month - 9 });
    format!("{:04}-{m:02}-{d:02}", year + era * 400 + i64::from(m <= 2))
}

impl Part {
    fn query(&self) -> String {
        match self {
            Self::Days(FIRST_DAY, LAST_DAY) => String::new(),
            Self::Days(from, to) => {
                let from = if *from == FIRST_DAY { String::new() } else { date(*from) };
                let to = if *to == LAST_DAY { String::new() } else { date(*to) };
                format!("date:{from}..{to}")
            }
            Self::Sizes(day, from, to) => format!("date:{} size:{from}..{to}", date(*day)),
        }
    }

    fn split(&self) -> Option<[Self; 2]> {
        match *self {
            Self::Days(from, to) if from < to => {
                let middle = (from + to).div_euclid(2);
                Some([Self::Days(from, middle), Self::Days(middle + 1, to)])
            }
            Self::Sizes(day, from, to) if from < to => {
                // Most files are small, so halve the number of digits, not the size.
                let middle = if to > 4 * (from + 1) {
                    ((from + 1) as f64 * to as f64).sqrt() as u64
                } else {
                    from + (to - from) / 2
                };
                Some([Self::Sizes(day, from, middle), Self::Sizes(day, middle + 1, to)])
            }
            _ => None,
        }
    }
}

/// Gets every name the user may see on a drive, in many searches, and saves them as an index.
///
/// More than 10,000 names from one day in one folder can't be split further, which can leave out empty
/// folders. So it asks by name for whatever is in `walk`, an index made by an ordinary walk, but not found.
pub fn list(pipe: &Pipe, drive: &str, walk: Option<&Path>, out: &Path) -> Outcome {
    let start = Instant::now();
    let mut client = pipe.connect()?;
    let everything = search(&mut client, &format!("under:{drive}"), 0)?.total;
    let mut found = HashMap::<Vec<u8>, Item>::new();
    let mut searches = 0;
    let mut parts = vec![(Part::Days(FIRST_DAY, LAST_DAY), drive.to_owned())];
    while let Some((part, folder)) = parts.pop() {
        let results = search(&mut client, &format!("under:\"{folder}\" {}", part.query()), MOST_RESULTS)?;
        searches += 1;
        let complete = results.items.len() as u64 == results.total;
        if !complete && let Some(halves) = part.split() {
            parts.extend(halves.map(|half| (half, folder.clone())));
            continue;
        }
        if !complete {
            if let Part::Days(day, _) = part {
                // Lists the files. The folders among them come from going folder by folder.
                parts.push((Part::Sizes(day, 0, 1 << 50), folder.clone()));
            }
            // Go on in each folder that is known to hold some of these, and hope for the rest here.
            let depth = folder.matches('\\').count() + 1;
            let inner: BTreeSet<_> = results
                .items
                .iter()
                .filter_map(|item| std::str::from_utf8(&item.path).ok())
                .filter(|path| path.matches('\\').count() > depth)
                .map(|path| path.split('\\').take(depth + 1).collect::<Vec<_>>().join("\\"))
                .collect();
            parts.extend(inner.into_iter().map(|inner| (part.clone(), inner)));
        }
        found.extend(results.items.into_iter().map(|item| (item.path.clone(), item)));
    }
    let mut by_name = 0;
    if let Some(walk) = walk {
        let walk = Index::load(walk)?;
        for id in 0..walk.len() as u32 {
            let path = walk.path(id, b'\\');
            if found.contains_key(&path) {
                continue;
            }
            let Some((above, name)) = std::str::from_utf8(&path).ok().and_then(|path| path.rsplit_once('\\')) else {
                continue;
            };
            if name.is_empty() {
                continue;
            }
            let results = search(&mut client, &format!("under:\"{above}\" \"{name}\""), MOST_RESULTS)?;
            searches += 1;
            if let Some(item) = results.items.into_iter().find(|item| item.path == path) {
                by_name += 1;
                found.insert(path, item);
            }
        }
    }
    // A folder can be left out of a list that was too long, while things inside it were found.
    let mut missing: Vec<_> = found.keys().cloned().collect();
    while let Some(path) = missing.pop() {
        let Some(cut) = path.iter().rposition(|&byte| byte == b'\\') else { continue };
        let folder = &path[..cut];
        if folder == drive.as_bytes() || found.contains_key(folder) {
            continue;
        }
        let Some((above, name)) = std::str::from_utf8(folder).ok().and_then(|folder| folder.rsplit_once('\\')) else {
            continue;
        };
        // Exact names come first.
        let results = search(&mut client, &format!("under:\"{above}\" \"{name}\""), MOST_RESULTS)?;
        searches += 1;
        if let Some(item) = results.items.into_iter().find(|item| item.path == folder) {
            missing.push(folder.to_vec());
            found.insert(folder.to_vec(), item);
        }
    }
    let time = start.elapsed();
    // Folders sort before what is in them.
    let sorted: BTreeMap<_, _> = found.into_iter().collect();
    let mut builder = IndexBuilder::default();
    let mut folders = HashMap::<Vec<u8>, u32>::new();
    let top =
        builder.push(Entry { name: drive.as_bytes(), parent: None, size: 0, used: 0, modified: 0, is_dir: true })?;
    folders.insert(drive.as_bytes().to_vec(), top);
    let mut orphans = 0;
    for (path, item) in &sorted {
        let Some(cut) = path.iter().rposition(|&byte| byte == b'\\') else { continue };
        let Some(&parent) = folders.get(&path[..cut]) else {
            orphans += 1;
            continue;
        };
        let entry = Entry {
            name: &path[cut + 1..],
            parent: Some(parent),
            size: item.size,
            used: item.size,
            modified: item.modified,
            is_dir: item.is_dir,
        };
        let id = builder.push(entry)?;
        if item.is_dir {
            folders.insert(path.clone(), id);
        }
    }
    println!(
        "{drive} {everything} names counted, {} listed with {searches} searches in {:.1} s, {by_name} of them by name; {} not listed; {orphans} without a folder",
        sorted.len(),
        time.as_secs_f64(),
        everything.saturating_sub(sorted.len() as u64)
    );
    builder.finish()?.0.save(out)?;
    Ok(())
}

/// Picks folders at random among many results, lists them as this user, and compares both ways.
pub fn check(pipe: &Pipe, drive: &str, folders: usize) -> Outcome {
    let mut client = pipe.connect()?;
    let mut parents = BTreeSet::new();
    for text in ["a", "e", "1", "config", "ext:txt", "ext:png,jpg", "size:>10m", "date:..2020", "date:2025.."] {
        let results = search(&mut client, &format!("under:{drive} {text}"), MOST_RESULTS)?;
        let paths = results.items.iter().filter_map(|item| std::str::from_utf8(&item.path).ok());
        parents.extend(paths.filter_map(|path| Some(path.rsplit_once('\\')?.0.to_owned())));
    }
    let mut parents: Vec<_> = parents.into_iter().collect();
    let mut rng = Rng::new(1);
    let (mut names, mut closed, mut extra, mut missing, mut skipped, mut done) = (0, 0, 0, 0, 0, 0);
    while done < folders && !parents.is_empty() {
        let parent = parents.swap_remove(rng.below(parents.len()));
        let results = search(&mut client, &format!("under:\"{parent}\""), MOST_RESULTS)?;
        if results.items.len() as u64 != results.total {
            skipped += 1;
            continue;
        }
        done += 1;
        let Ok(entries) = fs::read_dir(format!(r"\\?\{parent}\")) else {
            closed += 1;
            continue;
        };
        let real: HashSet<OsString> = entries.filter_map(|entry| Some(entry.ok()?.file_name())).collect();
        let inside = results.items.iter().filter_map(|item| std::str::from_utf8(&item.path).ok());
        let given: HashSet<OsString> = inside
            .filter_map(|path| path.strip_prefix(&parent)?.strip_prefix('\\'))
            .filter(|rest| !rest.contains('\\'))
            .map(Into::into)
            .collect();
        names += real.len();
        extra += given.difference(&real).count();
        missing += real.difference(&given).filter(|name| name.to_str().is_some()).count();
    }
    println!(
        "{drive} {done} folders with {names} names compared: {closed} folders closed to this account, {extra} names too many, {missing} missing; {skipped} folders were too large"
    );
    Ok(())
}

/// How long answers take, from sending the search to having the results.
pub fn time(pipe: &Pipe, samples: usize) -> Outcome {
    let mut client = pipe.connect()?;
    println!("| Search | Matches | Median ms | 95th | 99th | Worst |\n|---|---|---|---|---|---|");
    let mut all = Vec::new();
    let texts = ["e", "re", "report", "config json", "ext:pdf", "size:>100m", "date:2025", "zqxjkv"];
    for text in texts {
        let mut times = Vec::new();
        let mut total = 0;
        for _ in 0..samples {
            let start = Instant::now();
            total = search(&mut client, text, 200)?.total;
            times.push(start.elapsed());
            // Spreads them over the moments when changes come in.
            std::thread::sleep(Duration::from_millis(15));
        }
        all.extend(&times);
        row(text, total, times);
    }
    row("all", 0, all);
    Ok(())
}

fn row(label: &str, total: u64, mut times: Vec<Duration>) {
    times.sort();
    let at = |percent: usize| times[(times.len() * percent).div_ceil(100).max(1) - 1].as_secs_f64() * 1e3;
    println!("| {label} | {total} | {:.2} | {:.2} | {:.2} | {:.2} |", at(50), at(95), at(99), at(100));
}

/// How much each drive holds, to compare with what Windows says is in use.
pub fn space(pipe: &Pipe) -> Outcome {
    let start = Instant::now();
    match pipe.connect()?.ask(&Request::Space { place: Vec::new(), limit: MOST_RESULTS })? {
        Reply::Space(shares) => {
            for drive in shares.iter().filter(|share| share.parent.is_none()) {
                let gb = |bytes: u64| bytes as f64 / (1u64 << 30) as f64;
                let name = String::from_utf8_lossy(&drive.name);
                println!(
                    "{name} {:.2} GB on the drive, sizes {:.2} GB, {} files",
                    gb(drive.used),
                    gb(drive.size),
                    drive.files
                );
            }
            println!("after {:.0} ms", start.elapsed().as_secs_f64() * 1e3);
            Ok(())
        }
        other => Err(format!("no answer about space: {}", matches!(other, Reply::Refused(_))).into()),
    }
}

/// Stays connected without searching, as an app that is open. The host's own lines show what that costs.
pub fn idle(pipe: &Pipe, time: Duration) -> Outcome {
    let mut client = pipe.connect()?;
    search(&mut client, "e", 1)?;
    std::thread::sleep(time);
    drop(client);
    println!("idle for {} s", time.as_secs());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        for (day, text) in [(0, "1970-01-01"), (59, "1970-03-01"), (11_016, "2000-02-29"), (20_454, "2026-01-01")] {
            assert_eq!(date(day), text);
        }
    }

    #[test]
    fn parts_cover_everything_once() {
        let mut parts = vec![Part::Sizes(5, 0, 1000)];
        let mut sizes = Vec::new();
        while let Some(part) = parts.pop() {
            match part.split() {
                Some(halves) => parts.extend(halves),
                None => {
                    let Part::Sizes(5, from, to) = part else { panic!() };
                    assert_eq!(from, to);
                    sizes.push(from);
                }
            }
        }
        sizes.sort();
        assert_eq!(sizes, (0..=1000).collect::<Vec<_>>());
    }
}
