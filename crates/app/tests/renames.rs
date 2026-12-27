//! Renames many real files at once in a temporary folder, and undoes it.
//!
//! Set `GGB_BROWSE_FOLDER` to an existing folder to try another drive.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

use ggb_app::actions::{Problem, identify};
use ggb_app::jobs::Progress;
use ggb_app::renames::{Outcome, Wish, run, undo};

struct Folder(PathBuf);

impl Folder {
    /// Each file has its name as text.
    fn new(name: &str, files: &[&str]) -> Self {
        let base = std::env::var("GGB_BROWSE_FOLDER").unwrap_or_else(|_| env!("CARGO_TARGET_TMPDIR").into());
        let path = std::path::absolute(base).unwrap().join(format!("target-renames-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        files.iter().for_each(|file| fs::write(path.join(file), file).unwrap());
        Self(path)
    }

    fn wish(&self, from: &str, name: &str) -> Wish {
        let from = self.0.join(from);
        Wish { who: identify(&from).map_err(Problem::from), from, name: name.into() }
    }

    fn wishes(&self, names: &[(&str, &str)]) -> Vec<Wish> {
        names.iter().map(|(from, name)| self.wish(from, name)).collect()
    }

    /// Every file, with what is in it.
    fn all(&self) -> BTreeMap<String, String> {
        fn add(folder: &Path, start: &str, all: &mut BTreeMap<String, String>) {
            for entry in fs::read_dir(folder).unwrap().map(Result::unwrap) {
                let name = format!("{start}{}", entry.file_name().to_str().unwrap());
                if entry.file_type().unwrap().is_dir() {
                    add(&entry.path(), &format!("{name}/"), all);
                } else {
                    all.insert(name, fs::read_to_string(entry.path()).unwrap());
                }
            }
        }
        let mut all = BTreeMap::new();
        add(&self.0, "", &mut all);
        all
    }

    fn check(&self, expected: &[(&str, &str)]) {
        let expected: BTreeMap<_, _> =
            expected.iter().map(|(name, text)| ((*name).to_owned(), (*text).to_owned())).collect();
        assert_eq!(self.all(), expected);
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn go(wishes: &[Wish]) -> Outcome {
    run(wishes, &Progress::default(), &|| {})
}

fn back(outcome: Outcome) -> Outcome {
    undo(outcome.steps, &Progress::default(), &|| {})
}

#[test]
fn chains_and_circles() {
    let folder = Folder::new("chains", &["1", "2", "3", "a", "b", "c", "x"]);
    let before = folder.all();
    // Each in the order that doesn't work.
    let wishes = [("1", "2"), ("2", "3"), ("3", "4"), ("a", "b"), ("b", "c"), ("c", "a"), ("x", "X")];
    let done = go(&folder.wishes(&wishes));
    assert_eq!((&done.problems, done.done.len(), done.left), (&vec![], 7, 0));
    folder.check(&[("2", "1"), ("3", "2"), ("4", "3"), ("b", "a"), ("c", "b"), ("a", "c"), ("X", "x")]);
    let undone = back(done);
    assert!(undone.problems.is_empty() && undone.steps.is_empty(), "{:?}", undone.problems);
    assert_eq!(folder.all(), before);
}

#[test]
fn what_does_not_work_stays() {
    let folder = Folder::new("taken", &["a", "b", "c", "d", "other", "p", "q", "r"]);
    // `other` isn't part of it, and `r` is another file by now.
    let mut wishes = folder.wishes(&[("a", "b"), ("b", "other"), ("c", "e"), ("p", "q"), ("q", "r"), ("r", "p")]);
    // Kept, so that its number isn't given to the new one.
    fs::rename(folder.0.join("r"), folder.0.join("kept")).unwrap();
    fs::write(folder.0.join("r"), "a different one").unwrap();
    wishes.push(folder.wish("missing", "m"));
    wishes.push(folder.wish("d", "bad/name"));
    let done = go(&wishes);
    assert_eq!(done.done, [folder.0.join("c")]);
    assert!(done.problems.len() >= 5, "{:?}", done.problems);
    let stay = |name| (name, name);
    let rest =
        [("kept", "r"), stay("a"), stay("b"), stay("d"), stay("other"), stay("p"), stay("q"), ("r", "a different one")];
    folder.check(&[&rest[..], &[("e", "c")]].concat());
    back(done);
    folder.check(&[&rest[..], &[stay("c")]].concat());
}

#[test]
fn folders_and_what_is_in_them() {
    let folder = Folder::new("nested", &[]);
    fs::create_dir_all(folder.0.join("top/sub")).unwrap();
    for file in ["top/one", "top/sub/two"] {
        fs::write(folder.0.join(file), file).unwrap();
    }
    let before = folder.all();
    let wishes = folder.wishes(&[("top", "T2"), ("top/sub", "S2"), ("top/one", "O2"), ("top/sub/two", "W2")]);
    let done = go(&wishes);
    assert!(done.problems.is_empty(), "{:?}", done.problems);
    folder.check(&[("T2/O2", "top/one"), ("T2/S2/W2", "top/sub/two")]);
    // The old name of the folder is taken, so nothing in it can be found by its old way.
    fs::write(folder.0.join("top"), "in the way").unwrap();
    let undone = back(done);
    assert_eq!((undone.problems.len(), undone.steps.len(), undone.done.len()), (2, 4, 0));
    folder.check(&[("T2/O2", "top/one"), ("T2/S2/W2", "top/sub/two"), ("top", "in the way")]);
    fs::remove_file(folder.0.join("top")).unwrap();
    let undone = back(undone);
    assert!(undone.problems.is_empty(), "{:?}", undone.problems);
    assert_eq!(folder.all(), before);
}

#[test]
fn undo_leaves_changed_files_alone() {
    let folder = Folder::new("changed", &["1", "2", "3"]);
    let done = go(&folder.wishes(&[("1", "2"), ("2", "3"), ("3", "4")]));
    // It is in the way of the one before it.
    fs::write(folder.0.join("3"), "changed since").unwrap();
    let undone = back(done);
    // The first could go back, and the last waits for the changed one.
    assert_eq!(undone.done, [folder.0.join("2")]);
    assert_eq!((undone.problems.len(), undone.steps.len()), (2, 1));
    assert_eq!(undone.problems[1], "Because of that, 1 more kept their names.");
    folder.check(&[("1", "1"), ("3", "changed since"), ("4", "3")]);
}

/// Compares thousands of random renames with a simple model.
#[test]
fn random_names() {
    let names = ["a", "b", "c", "d", "e", "f", "g", "h"];
    let mut seed = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos() as u64 | 1;
    println!("seed {seed}");
    let mut random = |below: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % below as u64) as usize
    };
    let folder = Folder::new("random", &names[..6]);
    let start = Instant::now();
    let mut rounds = 0;
    while start.elapsed() < Duration::from_secs(5) {
        let before = folder.all();
        // Every one of them wants a different name.
        let mut free: Vec<_> = names.to_vec();
        let mut wanted: BTreeMap<String, String> = BTreeMap::new();
        for from in before.keys() {
            let name = free.remove(random(free.len()));
            if random(4) > 0 {
                wanted.insert(from.clone(), name.into());
            }
        }
        wanted.retain(|from, to| from != to);
        // Those that stay are in the way. Nothing may be lost then, whatever else happens.
        let is_free = wanted.values().all(|to| wanted.contains_key(to) || !before.contains_key(to));
        let wishes: Vec<_> = wanted.iter().map(|(from, to)| folder.wish(from, to)).collect();
        let done = go(&wishes);
        let now = folder.all();
        if is_free {
            let model: BTreeMap<_, _> =
                before.iter().map(|(name, text)| (wanted.get(name).unwrap_or(name).clone(), text.clone())).collect();
            assert_eq!((now, &done.problems), (model, &vec![]));
        } else {
            let texts = |all: &BTreeMap<String, String>| {
                let mut texts: Vec<_> = all.values().cloned().collect();
                texts.sort();
                texts
            };
            assert_eq!(texts(&now), texts(&before));
            assert!(!done.problems.is_empty() && now.keys().all(|name| !name.contains("renaming")), "{now:?}");
        }
        if random(2) == 0 {
            let undone = back(done);
            assert!(undone.problems.is_empty(), "{:?}", undone.problems);
            assert_eq!(folder.all(), before);
        }
        rounds += 1;
    }
    println!("{rounds} rounds");
    assert!(rounds > 20);
}

/// `--ignored --nocapture`, in a release build.
#[test]
#[ignore = "only measures"]
fn time_many() {
    use eframe::egui;
    use ggb_app::renaming::{Question, Way};
    use ggb_app::trash::Chosen;

    let count = 20_000;
    let folder = Folder::new("time", &[]);
    let chosen: Vec<_> = (0..count)
        .map(|at| {
            let path = folder.0.join(format!("IMG_{at:05}.jpg"));
            fs::write(&path, "").unwrap();
            Chosen::new(path, false, 0, Some(0))
        })
        .collect();
    let mut question = Question::new(chosen, &egui::Context::default());
    question.way = Way::Pattern;
    question.pattern = "IMG_{number}".into();
    question.start = "00001".into();
    let start = Instant::now();
    question.look();
    println!("names: {:?}", start.elapsed());
    let wishes: Vec<_> =
        (0..count).map(|at| folder.wish(&format!("IMG_{at:05}.jpg"), &format!("IMG_{:05}.jpg", at + 1))).collect();
    let start = Instant::now();
    let done = go(&wishes);
    println!("renaming: {:?}", start.elapsed());
    assert_eq!((done.done.len(), done.problems.len()), (count, 0));
    let start = Instant::now();
    assert_eq!(back(done).done.len(), count);
    println!("undo: {:?}", start.elapsed());
}
