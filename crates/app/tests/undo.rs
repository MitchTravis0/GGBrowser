//! Undoing copies where there is no trash. Only touches files in folders that the tests create.
//!
//! On Windows, the names end in a dot. Windows' own functions would take them for other names, so they can't go to the
//! bin. On Linux: `GGB_NO_TRASH_DRIVE` is a folder on a drive that can't have a trash.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::files::{Folder, User, tree};
use ggb_app::copy::Answer;
use ggb_app::destroy::Question;
use ggb_app::jobs::{Outcome, Report};
use ggb_app::trash::Chosen;

const DOT: &str = if cfg!(windows) { "." } else { "" };

/// A folder of a test, and where the copies go.
struct Places {
    folder: Folder,
    to: PathBuf,
}

impl Places {
    fn new(name: &str) -> Self {
        let folder = Folder::new(&format!("undo-{name}"));
        let to = match std::env::var("GGB_NO_TRASH_DRIVE") {
            _ if cfg!(windows) => folder.to(""),
            Ok(drive) => PathBuf::from(drive).join(folder.0.file_name().unwrap()),
            Err(_) => panic!("set GGB_NO_TRASH_DRIVE"),
        };
        fs::create_dir_all(&to).unwrap();
        Self { folder, to }
    }

    fn from(&self, name: &str) -> PathBuf {
        self.folder.from("").join(name)
    }

    fn to(&self, name: &str) -> PathBuf {
        self.to.join(name)
    }

    fn there(&self) -> Vec<String> {
        tree(&literal(&self.to)).into_keys().collect()
    }

    fn copy(&self, user: &mut User, names: &[&str]) {
        let chosen = names.iter().map(|name| {
            let data = fs::metadata(literal(&self.from(name))).unwrap();
            Chosen::new(self.from(name), data.is_dir(), data.len(), None)
        });
        user.actions.copy(chosen.collect(), self.to.clone(), false, &user.ctx);
        let report = user.wait(&mut |_| Some(Answer::Replace));
        assert_eq!(report.problems, Vec::<String>::new());
    }
}

impl Drop for Places {
    fn drop(&mut self) {
        assert!(common::files::is_ours(&self.to));
        let _ = fs::remove_dir_all(literal(&self.to));
    }
}

fn literal(path: &Path) -> PathBuf {
    if cfg!(windows) { format!(r"\\?\{}", path.display()).into() } else { path.into() }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(literal(path.parent().unwrap())).unwrap();
    fs::write(literal(path), text).unwrap();
}

fn outcome(user: &mut User) -> Outcome {
    let start = Instant::now();
    loop {
        if let Some(outcome) = user.actions.outcome() {
            return outcome;
        }
        assert!(start.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn undo(user: &mut User) -> Question {
    user.actions.undo(&user.ctx);
    match outcome(user) {
        Outcome::AsksToDelete(question) => question,
        Outcome::CopyUndone(report) => panic!("not asked: {:?}", report.problems),
        _ => panic!("something else"),
    }
}

fn delete(user: &mut User, question: Question) -> Report {
    user.actions.delete(question, &user.ctx);
    match outcome(user) {
        Outcome::Deleted(report) => report,
        _ => panic!("something else"),
    }
}

fn says(question: &Question, what: &str) -> bool {
    question.lines().iter().any(|line| line.contains(what))
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
#[cfg_attr(not(windows), ignore = "needs GGB_NO_TRASH_DRIVE")]
fn asking() {
    let places = Places::new("asking");
    let (one, whole) = (&*format!("x{DOT}"), &*format!("whole{DOT}"));
    write(&places.from(one), "x");
    write(&places.from(whole).join("p"), "p");
    write(&places.from(whole).join("sub").join("q"), "q");
    fs::create_dir(literal(&places.from(whole).join("empty"))).unwrap();
    let originals = tree(&literal(&places.from("")));
    let mut user = User::new(&places.folder);
    places.copy(&mut user, &[one, whole]);
    assert_eq!(tree(&literal(&places.to)), originals);
    assert_eq!(user.actions.next_undo().unwrap(), "Delete 2 copies permanently, after asking");

    // Nothing is gone before the answer, and "no" leaves it possible.
    for _ in 0..2 {
        let question = undo(&mut user);
        assert_eq!(question.lines()[0], "Undo copying by deleting 1 file and 1 folder permanently?");
        assert!(says(&question, "Altogether 3 files and 3 folders") && says(&question, "This can't be undone."));
        assert!(!says(&question, "original") && !says(&question, "replaced"), "{:?}", question.lines());
        assert_eq!(tree(&literal(&places.to)), originals);
        assert!(user.actions.next_undo().is_none());
        assert!(user.actions.keep(question));
        assert!(user.actions.next_undo().is_some());
    }
    let question = undo(&mut user);
    let report = delete(&mut user, question);
    assert_eq!((report.problems, report.done.len()), (Vec::<String>::new(), 2));
    assert_eq!(places.there(), Vec::<String>::new());
    assert_eq!(tree(&literal(&places.from(""))), originals);
    assert!(user.actions.next_undo().is_none());
}

/// What isn't a copy any more stays. What is the last copy is said.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
#[cfg_attr(not(windows), ignore = "needs GGB_NO_TRASH_DRIVE")]
fn changes() {
    let places = Places::new("changes");
    let names = ["edited", "gone", "last", "d"].map(|name| format!("{name}{DOT}"));
    let [edited, gone, last, d] = names.each_ref().map(|name| &**name);
    for name in [edited, gone, last] {
        write(&places.from(name), name);
    }
    for name in ["a", "b", "late"] {
        write(&places.from(d).join(name), name);
    }
    let mut user = User::new(&places.folder);
    places.copy(&mut user, &[edited, gone, last, d]);
    write(&places.to(edited), "edited by the user");
    fs::remove_file(literal(&places.to(gone))).unwrap();
    fs::remove_file(literal(&places.from(last))).unwrap();
    write(&places.from(d).join("a"), "the original is different now");
    write(&places.to(d).join("mine"), "not a copy");

    let mut question = undo(&mut user);
    assert!(says(&question, "The originals of 2 files are gone or have changed"), "{:?}", question.lines());
    // Changed while the question is open.
    write(&places.to(d).join("late"), "edited late");
    let report = delete(&mut user, question);
    assert_eq!(report.done.len(), 3, "{:?}", report.done);
    assert_eq!(report.problems, ["“late” has changed since, so it was left alone."]);
    let left = |name: &str| places.there().contains(&name.to_owned());
    assert!(left(edited) && !left(last) && !left(&format!("{d}/a")) && !left(&format!("{d}/b")));
    assert!(left(&format!("{d}/mine")) && left(&format!("{d}/late")));
    assert_eq!(places.there().len(), 4);

    // Just one, whose original is gone.
    let one = &*format!("one{DOT}");
    write(&places.from(one), "one");
    places.copy(&mut user, &[one]);
    fs::remove_file(literal(&places.from(one))).unwrap();
    question = undo(&mut user);
    assert_eq!(question.lines()[0], format!("Undo copying by deleting “{one}” permanently?"));
    assert!(says(&question, "Its original is gone or has changed"));
}

/// Undoing the copy of a file that replaced another for good leaves neither of them there.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
#[cfg_attr(not(windows), ignore = "needs GGB_NO_TRASH_DRIVE")]
fn replaced() {
    let places = Places::new("replaced");
    let one = &*format!("f{DOT}");
    write(&places.from(one), "new");
    write(&places.to(one), "old");
    let mut user = User::new(&places.folder);
    places.copy(&mut user, &[one]);
    let question = undo(&mut user);
    assert!(says(&question, "What was replaced here was deleted permanently"));
    let report = delete(&mut user, question);
    assert_eq!(report.problems, [format!("The old “{one}” isn't back, because it was deleted permanently.")]);
    assert_eq!(places.there(), Vec::<String>::new());
}

/// What the trash takes goes there without a question, and only the rest is asked about.
#[test]
#[cfg(windows)]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn some_of_each() {
    let places = Places::new("each");
    for name in ["a", "b."] {
        write(&places.from(name), name);
    }
    let mut user = User::new(&places.folder);
    places.copy(&mut user, &["a", "b."]);
    let question = undo(&mut user);
    assert_eq!(places.there(), ["b."]);
    assert!(user.actions.keep(question));
    assert_eq!(user.actions.next_undo().unwrap(), "Delete the copy “b.” permanently, after asking");
    // In use: it stays, and can be tried again.
    let open = fs::File::options().append(true).open(literal(&places.to("b."))).unwrap();
    let question = undo(&mut user);
    let report = delete(&mut user, question);
    assert_eq!((report.done.len(), report.problems.len()), (0, 1));
    drop(open);
    let question = undo(&mut user);
    assert_eq!(delete(&mut user, question).done.len(), 1);
    assert_eq!((places.there(), user.actions.next_undo()), (Vec::<String>::new(), None));
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
#[cfg_attr(not(windows), ignore = "needs GGB_NO_TRASH_DRIVE")]
fn stopping() {
    let places = Places::new("stopping");
    let d = &*format!("d{DOT}");
    for i in 0..500 {
        write(&places.from(d).join(format!("f{i}")), "x");
    }
    let mut user = User::new(&places.folder);
    places.copy(&mut user, &[d]);
    let question = undo(&mut user);
    user.actions.delete(question, &user.ctx);
    user.actions.stop();
    let Outcome::Deleted(report) = outcome(&mut user) else { panic!("something else") };
    assert!(report.left > 0 && !places.there().is_empty());
    let question = undo(&mut user);
    let report = delete(&mut user, question);
    assert_eq!((report.problems, places.there()), (Vec::<String>::new(), Vec::<String>::new()));
    assert!(user.actions.next_undo().is_none());
}

/// Another program puts files into the copied folders all the time.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
#[cfg_attr(not(windows), ignore = "needs GGB_NO_TRASH_DRIVE")]
fn race() {
    let mut in_the_middle = 0;
    for round in 0..25 {
        let places = Places::new("race");
        let names: Vec<_> = (0..12).map(|i| format!("d{i}{DOT}")).collect();
        for name in &names {
            for file in ["a", "b", "c"] {
                write(&places.from(name).join(file), "copy");
            }
        }
        let mut user = User::new(&places.folder);
        places.copy(&mut user, &names.iter().map(|name| &**name).collect::<Vec<_>>());
        let is_over = AtomicBool::new(false);
        let theirs = std::thread::scope(|scope| {
            let other = scope.spawn(|| {
                let mut theirs = Vec::new();
                std::thread::sleep(
                    if cfg!(windows) { Duration::from_millis(2) } else { Duration::from_micros(400) } * round,
                );
                for name in names.iter().rev() {
                    let path = places.to(name).join("theirs");
                    if !is_over.load(Ordering::Relaxed) && fs::write(literal(&path), "theirs").is_ok() {
                        theirs.push(format!("{name}/theirs"));
                    }
                }
                theirs
            });
            user.actions.undo(&user.ctx);
            if let Outcome::AsksToDelete(question) = outcome(&mut user) {
                delete(&mut user, question);
            }
            is_over.store(true, Ordering::Relaxed);
            other.join().unwrap()
        });
        let there = places.there();
        assert!(theirs.iter().all(|name| there.contains(name)), "{there:?}");
        in_the_middle += theirs.len();
    }
    println!("{in_the_middle} of 300 files were put there before the folder was gone");
    assert!(in_the_middle > 0);
}

/// A folder goes, too, if what kept it is gone by the time of the answer.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
#[cfg_attr(not(windows), ignore = "needs GGB_NO_TRASH_DRIVE")]
fn emptied_folder() {
    let places = Places::new("emptied");
    let d = &*format!("d{DOT}");
    write(&places.from(d).join("a"), "a");
    let mut user = User::new(&places.folder);
    places.copy(&mut user, &[d]);
    write(&places.to(d).join("mine"), "not a copy");
    let question = undo(&mut user);
    fs::remove_file(literal(&places.to(d).join("mine"))).unwrap();
    let report = delete(&mut user, question);
    assert_eq!((report.problems, places.there()), (Vec::<String>::new(), Vec::<String>::new()));
}
