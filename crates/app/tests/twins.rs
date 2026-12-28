//! Finding files with the same content, compared with a slow check that reads everything.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ggb_app::search::Source;
use ggb_app::twins::{Finder, Group, Known, Progress, Wish};
use ggb_bench::rng::Rng;

/// Removed at the end of the test.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        // The finder tells real paths.
        Self(if cfg!(windows) { path } else { fs::canonicalize(path).unwrap() })
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn no_service() -> Source {
    Source::File("there is no such file".into())
}

fn find(wish: Wish, known: &Known) -> (Vec<Group>, Progress) {
    let finder = Finder::start(wish, no_service(), known.clone(), || {});
    let start = Instant::now();
    let mut found = Vec::new();
    loop {
        let progress = finder.progress();
        found.extend(finder.take());
        if progress.is_finished {
            return (found, progress);
        }
        assert!(start.elapsed() < Duration::from_secs(60), "{progress:?}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wish(place: &Path, smallest: u64) -> Wish {
    Wish { place: Some(place.into()), smallest, with_system: true }
}

/// Every file with its content, read the simple way.
fn all_files(folder: &Path, found: &mut BTreeMap<PathBuf, Vec<u8>>) {
    for entry in fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_dir() {
            all_files(&entry.path(), found);
        } else {
            found.insert(entry.path(), fs::read(entry.path()).unwrap());
        }
    }
}

#[test]
fn random_sets_as_the_slow_check_has_them() {
    let folder = Folder::new("twins");
    let mut rng = Rng::new(7);
    for round in 0..12 {
        let top = folder.path().join(format!("round {round}"));
        let mut folders = vec![top.clone()];
        for at in 0..6 {
            folders.push(rng.pick(&folders).join(format!("folder {at}")));
        }
        folders.iter().for_each(|folder| fs::create_dir_all(folder).unwrap());
        // Some around the limits of what is a sample and what is everything.
        let sizes = [1, 16 * 1024, 64 * 1024 - 1, 64 * 1024, 64 * 1024 + 1, 200_000, (1 << 20) + 3];
        let mut names = Vec::new();
        for original in 0..14 {
            let size = *rng.pick(&sizes);
            let content: Vec<u8> = (0..size).map(|at| (at * 7 + original % 3) as u8).collect();
            for copy in 0..rng.below(4) {
                let mut content = content.clone();
                // Near copies differ in one byte, also where no sample looks.
                if rng.one_in(3) {
                    let at = *rng.pick(&[0, size / 5, size / 2, size - 1]);
                    content[at] ^= 1 << rng.below(8);
                }
                let path = rng.pick(&folders).join(format!("file {original} {copy}"));
                fs::write(&path, content).unwrap();
                names.push(path);
            }
        }
        let mut links = HashMap::new();
        for at in 0..3 {
            if let Some(file) = (!names.is_empty()).then(|| rng.pick(&names)) {
                let link = rng.pick(&folders).join(format!("link {at}"));
                fs::hard_link(file, &link).unwrap();
                links.insert(link, file.clone());
            }
        }
        fs::write(top.join("empty 1"), "").unwrap();
        fs::write(top.join("empty 2"), "").unwrap();

        let smallest = *rng.pick(&[0, 2, 100_000]);
        let mut files = BTreeMap::new();
        all_files(&top, &mut files);
        let mut expected = HashMap::<_, BTreeSet<PathBuf>>::new();
        for (path, content) in files.iter().filter(|(_, content)| content.len() as u64 >= smallest.max(1)) {
            // Each file by its first name.
            expected.entry(content).or_default().insert(links.get(path).unwrap_or(path).clone());
        }
        let expected: BTreeSet<_> = expected.into_values().filter(|files| files.len() > 1).collect();

        let known = Known::default();
        // The second time from memory.
        for time in 0..2 {
            let (found, progress) = find(wish(&top, smallest), &known);
            let got: BTreeSet<BTreeSet<_>> = found
                .iter()
                .map(|group| {
                    group.files.iter().map(|file| links.get(&file.path).unwrap_or(&file.path).clone()).collect()
                })
                .collect();
            assert_eq!(got, expected, "round {round}, time {time}");
            assert_eq!(found.len(), expected.len());
            assert!(progress.done == progress.files && progress.problem.is_none(), "{progress:?}");
            assert_eq!(progress.skipped.unreadable + progress.skipped.changed, 0);
            assert!(time == 0 || progress.read == 0, "it read again");
            for group in &found {
                for file in &group.files {
                    assert_eq!(files[&file.path].len() as u64, group.size);
                    let linked = links.iter().any(|(link, file_of)| [link, file_of].contains(&&file.path));
                    assert_eq!(file.state.names > 1, linked);
                }
            }
        }
        // The same size and date, but other content.
        if let Some(group) = find(wish(&top, smallest), &known).0.first() {
            let file = &group.files[0].path;
            let mut content = fs::read(file).unwrap();
            content[0] ^= 1;
            std::thread::sleep(Duration::from_millis(20));
            fs::write(file, content).unwrap();
            let after = find(wish(&top, smallest), &known).0;
            assert!(after.iter().all(|one| one.print != group.print || !one.files.iter().any(|one| one.path == *file)));
        }
    }
}

#[test]
fn says_what_it_left_out() {
    let folder = Folder::new("twins-left");
    let programs = folder.path().join(if cfg!(windows) { "AppData" } else { ".cache" });
    fs::create_dir(&programs).unwrap();
    for name in ["a", "b", "c"] {
        fs::write(folder.path().join(name), "the same").unwrap();
        fs::write(programs.join(name), "the same").unwrap();
    }
    let all = wish(folder.path(), 0);
    let (found, progress) = find(Wish { with_system: false, ..all.clone() }, &Known::default());
    // The temporary folder of Windows is in AppData, too.
    if folder.path().to_string_lossy().contains("AppData") {
        assert!(found.is_empty() && progress.skipped.system == 6);
    } else {
        assert_eq!((found.len(), found[0].files.len(), progress.skipped.system), (1, 3, 3));
        assert_eq!(found[0].gain(), 16);
        let found = find(all, &Known::default()).0;
        assert_eq!((found[0].files.len(), found[0].gain()), (6, 16));
        assert_eq!(found[0].files.iter().filter(|file| file.may_go()).count(), 3);
    }
}

#[test]
fn one_folder_needs_no_service_but_all_drives_do() {
    let (found, progress) = find(Wish { place: None, smallest: 1, with_system: false }, &Known::default());
    assert!(found.is_empty() && progress.problem.unwrap().contains("fast search"));
}

#[test]
fn stops_soon_and_keeps_what_it_has() {
    let folder = Folder::new("twins-stop");
    for name in ["a", "b", "c", "d"] {
        let file = fs::File::create(folder.path().join(name)).unwrap();
        file.set_len(1 << 30).unwrap();
    }
    let finder = Finder::start(wish(folder.path(), 0), no_service(), Known::default(), || {});
    let start = Instant::now();
    while finder.progress().read == 0 {
        assert!(start.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(2));
    }
    finder.stop();
    let start = Instant::now();
    while !finder.progress().is_finished {
        assert!(start.elapsed() < Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(finder.progress().is_stopped && finder.take().is_empty());
}

/// Reads real files, but tells only numbers: `GGB_TWINS_FOLDER='E:\' cargo test --release -p ggb-app --test twins measure
/// -- --ignored --nocapture`. Stops after a minute.
#[test]
#[ignore = "reads real files"]
fn measure() {
    let place = PathBuf::from(std::env::var_os("GGB_TWINS_FOLDER").expect("GGB_TWINS_FOLDER is missing"));
    let start = Instant::now();
    let news = Arc::new(());
    let wish = Wish { place: Some(place), smallest: 1 << 20, with_system: false };
    let finder = Finder::start(wish, no_service(), Known::default(), move || drop(news.clone()));
    let (mut groups, mut gain, mut files) = (0, 0, 0);
    let mut listed = None;
    let mut shown = Instant::now();
    loop {
        let progress = finder.progress();
        for group in finder.take() {
            groups += 1;
            gain += group.gain();
            files += group.files.len();
        }
        if progress.is_comparing && listed.is_none() {
            listed = Some(start.elapsed());
            println!("collected {} files after {:.1} s", progress.files, start.elapsed().as_secs_f64());
        }
        if shown.elapsed() > Duration::from_secs(10) || progress.is_finished {
            shown = Instant::now();
            println!(
                "{:.1} s: {} of {} files, {:.2} GB read, {groups} groups with {files} files, {:.2} GB more than needed",
                start.elapsed().as_secs_f64(),
                progress.done,
                progress.files,
                progress.read as f64 / 1e9,
                gain as f64 / 1e9
            );
        }
        if progress.is_finished {
            let skipped = progress.skipped;
            println!(
                "left out: {} unreadable, {} cloud, {} changed, {} system",
                skipped.unreadable, skipped.cloud, skipped.changed, skipped.system
            );
            break;
        }
        if start.elapsed() > Duration::from_secs(60) {
            finder.stop();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
