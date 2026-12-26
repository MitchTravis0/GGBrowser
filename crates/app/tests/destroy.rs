//! Deletes harmless files for good, only in folders that the tests made.
//!
//! On Windows: `GGB_BROWSE_FOLDER=G:\folder cargo test -p ggb-app --test destroy -- --ignored`

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::files::{Folder, User, chosen, is_ours, link, tree, write};
use ggb_app::destroy::Question;
use ggb_app::jobs::{Outcome, Report};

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

fn ask(user: &mut User, paths: &[PathBuf]) -> Question {
    assert!(paths.iter().all(|path| is_ours(path)));
    user.actions.ask_to_delete(paths.iter().map(|path| chosen(path)).collect(), &user.ctx);
    match outcome(user) {
        Outcome::AsksToDelete(question) => question,
        Outcome::Deleted(report) => panic!("nothing to delete: {:?}", report.problems),
        _ => panic!("something else"),
    }
}

fn answer(user: &mut User, question: Question) -> Report {
    user.actions.delete(question, &user.ctx);
    match outcome(user) {
        Outcome::Deleted(report) => report,
        _ => panic!("something else"),
    }
}

/// Paths that Windows would change otherwise.
fn literal(path: &Path) -> PathBuf {
    if cfg!(windows) { format!(r"\\?\{}", path.display()).into() } else { path.into() }
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn all_kinds() {
    let folder = Folder::new("destroy-all");
    write(&folder.to("precious/file"), "precious");
    for name in ["d/a", "d/b/c", "d/b/e/f", "one", "stays"] {
        write(&folder.from(name), name);
    }
    fs::create_dir(folder.from("d/empty")).unwrap();
    link(&folder.to("precious"), &folder.from("d/link"));
    link(&folder.to("precious"), &folder.from("top link"));
    let mut fixed = fs::metadata(folder.from("d/a")).unwrap().permissions();
    fixed.set_readonly(true);
    fs::set_permissions(folder.from("d/a"), fixed).unwrap();
    let long = "x".repeat(200);
    let deep = folder.from("d").join(&long).join(&long);
    fs::create_dir_all(literal(&deep)).unwrap();
    fs::write(literal(&deep.join("dot.")), "x").unwrap();

    let mut user = User::new(&folder);
    // What is inside of a chosen folder doesn't count twice.
    let question = ask(&mut user, &["d", "one", "top link", "d/a"].map(|name| folder.from(name)));
    let lines = question.lines();
    println!("{lines:#?}");
    assert_eq!(lines[0], "Delete 2 files and 1 folder permanently?");
    assert!(lines.contains(&"“d”, “one”, “top link”".to_owned()));
    // a, c, f, dot. and one are files, and there are two links. The folders are d, b, e, empty and two long ones.
    assert!(lines[2].starts_with("Altogether 7 files and 6 folders, "), "{}", lines[2]);
    assert_eq!(lines.last().unwrap(), "This can't be undone.");
    assert!(folder.from("one").exists(), "before the answer");
    let report = answer(&mut user, question);
    assert_eq!((report.problems, report.done.len(), report.left), (Vec::<String>::new(), 3, 0));
    assert_eq!(tree(&folder.from("")).into_keys().collect::<Vec<_>>(), ["stays"]);
    assert_eq!(fs::read_to_string(folder.to("precious/file")).unwrap(), "precious");
    assert!(user.actions.next_undo().is_none());
    assert!(common::trashed(&folder.0).is_empty());

    let question = ask(&mut user, &[folder.from("stays")]);
    assert_eq!(question.lines()[..2], ["Delete “stays” permanently?", "Size: 5 B"]);
    drop(question);
    assert!(folder.from("stays").exists());
}

/// Whatever happens between the question and the answer.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn only_what_was_asked() {
    let folder = Folder::new("destroy-asked");
    let names = ["new/a", "new/b", "changed/a", "changed/b", "other/a", "other/b", "link/a", "file", "gone"];
    names.iter().for_each(|name| write(&folder.from(name), "text"));
    write(&folder.to("precious/a"), "text");
    let mut user = User::new(&folder);
    let all = ["new", "changed", "other", "link", "file", "gone"].map(|name| folder.from(name));
    let question = ask(&mut user, &all);

    let date = |path: &Path| fs::metadata(path).unwrap().modified().unwrap();
    write(&folder.from("new/later"), "later");
    write(&folder.from("changed/a"), "more text");
    // Same name, size and date, but another file.
    for name in ["other/a", "file"] {
        let path = folder.from(name);
        let (old, new) = (date(&path), folder.to("new"));
        fs::write(&new, "TEXT").unwrap();
        fs::File::options().write(true).open(&new).unwrap().set_modified(old).unwrap();
        fs::remove_file(&path).unwrap();
        fs::rename(new, path).unwrap();
    }
    // A link to another folder takes the place, with a file of the same name in it.
    fs::remove_dir_all(folder.from("link")).unwrap();
    link(&folder.to("precious"), &folder.from("link"));
    fs::remove_file(folder.from("gone")).unwrap();

    let report = answer(&mut user, question);
    println!("{:#?}", report.problems);
    assert_eq!(report.done, [folder.from("gone")]);
    let left = tree(&folder.from(""));
    let files: Vec<_> =
        left.iter().filter(|(_, what)| *what != "/").map(|(name, what)| (&name[..], &what[..])).collect();
    assert_eq!(files[..3], [("changed/a", "more text"), ("file", "TEXT"), ("link", files[2].1)]);
    assert_eq!(files[3..], [("new/later", "later"), ("other/a", "TEXT")]);
    assert_eq!(fs::read_to_string(folder.to("precious/a")).unwrap(), "text");
    assert!(
        report
            .problems
            .iter()
            .any(|line| line.starts_with("“new” is still there, because not everything in it was deleted. 2 things"))
    );

    // What the list showed isn't there any more, so there is no question.
    let mut old = chosen(&folder.from("file"));
    old.size += 1;
    user.actions.ask_to_delete(vec![old], &user.ctx);
    assert!(matches!(outcome(&mut user), Outcome::Deleted(report) if report.problems.len() == 1));
    assert!(folder.from("file").exists());
}

#[cfg(windows)]
#[test]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn in_use() {
    use std::os::windows::fs::OpenOptionsExt;

    let folder = Folder::new("destroy-used");
    ["d/kept", "d/writing", "d/free", "free"].iter().for_each(|name| write(&folder.from(name), name));
    let _kept = fs::File::options().read(true).share_mode(3).open(folder.from("d/kept")).unwrap();
    // This program would allow it, but what it writes would be lost.
    let _writing = fs::File::options().append(true).open(folder.from("d/writing")).unwrap();
    let mut user = User::new(&folder);
    let question = ask(&mut user, &[folder.from("d"), folder.from("free")]);
    let report = answer(&mut user, question);
    println!("{:?}", report.problems);
    assert_eq!((report.done, report.problems.len()), (vec![folder.from("free")], 3));
    assert_eq!(tree(&folder.from("")).into_keys().collect::<Vec<_>>(), ["d", "d/kept", "d/writing"]);
}

/// Another program saves files into the folders all the time. None of them may get lost.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn race() {
    let folder = Folder::new("destroy-race");
    let mut user = User::new(&folder);
    let (mut saved, mut kept_folders) = (0, 0);
    for round in 0..12 {
        let top = folder.from(&format!("r{round}"));
        (0..200).for_each(|i| write(&top.join(format!("d{}", i % 20)).join(format!("f{i}")), "old"));
        let question = ask(&mut user, std::slice::from_ref(&top));
        let stop = Arc::new(AtomicBool::new(false));
        let (other_top, other_stop) = (top.clone(), stop.clone());
        let other = std::thread::spawn(move || {
            let mut mine = Vec::new();
            for i in (0..).take_while(|_| !other_stop.load(Ordering::Relaxed)) {
                let path = other_top.join(format!("d{}", i * 7 % 20)).join(format!("new{i}"));
                // Fails once the folder is gone.
                if fs::write(&path, "new").is_ok() {
                    mine.push(path);
                }
                std::thread::sleep(Duration::from_micros(500));
            }
            mine
        });
        std::thread::sleep(Duration::from_millis(2));
        let report = answer(&mut user, question);
        stop.store(true, Ordering::Relaxed);
        let mine = other.join().unwrap();
        for path in &mine {
            assert_eq!(fs::read_to_string(path).ok().as_deref(), Some("new"), "{}", path.display());
        }
        assert_eq!(report.done.is_empty(), !mine.is_empty());
        saved += mine.len();
        kept_folders += usize::from(!mine.is_empty());
    }
    println!("{saved} new files, all still there, in {kept_folders} of 12 folders");
    assert!(saved > 20);
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn stopping() {
    let folder = Folder::new("destroy-stop");
    (0..3000).for_each(|i| write(&folder.from(&format!("d{}/f{i}", i % 10)), "text"));
    let mut user = User::new(&folder);
    let tops: Vec<_> = (0..10).map(|i| folder.from(&format!("d{i}"))).collect();
    let question = ask(&mut user, &tops);
    user.actions.delete(question, &user.ctx);
    let start = Instant::now();
    while tree_len(&folder) > 2990 && start.elapsed() < Duration::from_secs(20) {}
    user.actions.stop();
    let Outcome::Deleted(report) = outcome(&mut user) else { panic!("something else") };
    let left = tree(&folder.from(""));
    println!("{} left, says {}", left.len(), report.left);
    assert!(report.left > 0 && left.len() == report.left);
    assert!(left.values().all(|what| what == "/" || what == "text"));
}

fn tree_len(folder: &Folder) -> usize {
    common::files::tree_names(&folder.from("")).len()
}

/// What can't go to the Recycle Bin is asked about, and the rest goes there.
#[cfg(windows)]
#[test]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn too_big_for_the_bin() {
    let folder = Folder::new("destroy-big");
    let big = folder.from("big");
    let make_big = || {
        write(&big, "");
        let done = std::process::Command::new("fsutil").args(["sparse", "setflag"]).arg(&big).output().unwrap();
        assert!(done.status.success());
        fs::File::options().write(true).open(&big).unwrap().set_len(900_000_000_000).unwrap();
    };
    make_big();
    write(&folder.from("small"), "small");
    let mut user = User::new(&folder);
    let start = |user: &mut User, names: &[&str]| {
        user.actions.trash(names.iter().map(|name| chosen(&folder.from(name))).collect(), &user.ctx);
        match outcome(user) {
            Outcome::AsksToDelete(question) => question,
            _ => panic!("no question"),
        }
    };
    let question = start(&mut user, &["big", "small"]);
    println!("{:#?}", question.lines());
    assert_eq!(question.lines()[..2], ["Delete “big” permanently?", "It can't go to the Recycle Bin."]);
    assert!(big.exists() && !folder.from("small").exists());
    // The file is another one by the time of the answer.
    fs::remove_file(&big).unwrap();
    make_big();
    let report = answer(&mut user, question);
    assert!(report.done.is_empty() && big.exists(), "{:?}", report.problems);
    let question = start(&mut user, &["big"]);
    assert_eq!(answer(&mut user, question).done.len(), 1);
    assert!(!big.exists());
    // Only the other one can come back.
    user.actions.undo(&user.ctx);
    assert!(matches!(outcome(&mut user), Outcome::Restored(report) if report.done == [folder.from("small")]));
    assert!(user.actions.next_undo().is_none());
    user.check_clean(&folder);
}

/// A drive without a bin that isn't NTFS either: the files of Linux, if there is one.
#[cfg(windows)]
#[test]
#[ignore = "needs GGB_BROWSE_FOLDER and WSL"]
fn network_drive() {
    let folder = Folder::new("destroy-net");
    let net = PathBuf::from(r"\\wsl.localhost\Ubuntu\tmp").join(format!("target-copy-net-{}", std::process::id()));
    fs::create_dir(&net).unwrap();
    ["d/a", "d/b", "one"].iter().for_each(|name| write(&net.join(name.replace('/', "\\")), "text"));
    let mut user = User::new(&folder);
    let all = ["d", "one"].iter().map(|name| chosen(&net.join(name))).collect::<Vec<_>>();
    user.actions.trash(all, &user.ctx);
    let Outcome::AsksToDelete(question) = outcome(&mut user) else { panic!("no question") };
    println!("{:#?}", question.lines());
    assert!(net.join("d\\a").exists() && net.join("one").exists());
    let report = answer(&mut user, question);
    let left = fs::read_dir(&net).unwrap().count();
    assert!(is_ours(&net));
    fs::remove_dir_all(&net).unwrap();
    assert_eq!((report.problems, left), (Vec::new(), 0));
}

/// Random folders, choices and changes, compared with a simple model.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn random() {
    use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
    let mut state = 7u64;
    let mut next = |below: usize| {
        state += 1;
        (BuildHasherDefault::<DefaultHasher>::default().hash_one(state) % below as u64) as usize
    };
    let folder = Folder::new("destroy-random");
    let mut user = User::new(&folder);
    let (mut deleted, mut stayed) = (0, 0);
    for round in 0..60 {
        let root = folder.from(&format!("r{round}"));
        fs::create_dir(&root).unwrap();
        for i in 0..5 + next(25) {
            let depth = 1 + next(3);
            let mut path = root.clone();
            (0..depth).for_each(|_| path.push(["a", "b", "c"][next(3)]));
            write(&path.join(format!("f{i}")), "old");
        }
        let before = tree(&root);
        let names: Vec<_> = before.keys().cloned().collect();
        let picked: Vec<String> = (0..1 + next(4)).map(|_| names[next(names.len())].clone()).collect();
        let at = |name: &str| -> PathBuf { root.join(name.split('/').collect::<PathBuf>()) };
        let mut unique = picked.clone();
        unique.sort();
        unique.dedup();
        let question = ask(&mut user, &unique.iter().map(|name| at(name)).collect::<Vec<_>>());
        // Changes and new files meanwhile.
        let mut want = before.clone();
        let mut keep = Vec::new();
        for i in 0..next(4) {
            let name = &names[next(names.len())];
            let name = if before[name] == "/" { format!("{name}/new{i}") } else { name.clone() };
            fs::write(at(&name), "newer").unwrap();
            want.insert(name.clone(), "newer".into());
            keep.push(name);
        }
        let is_picked = |name: &str| {
            unique
                .iter()
                .any(|top| name == top || name.strip_prefix(&top[..]).is_some_and(|rest| rest.starts_with('/')))
        };
        let is_kept = |name: &str| keep.iter().any(|kept| kept == name || kept.starts_with(&format!("{name}/")));
        want.retain(|name, _| !is_picked(name) || is_kept(name));
        let report = answer(&mut user, question);
        assert_eq!(tree(&root), want, "round {round}: {unique:?}, {keep:?}, {:?}", report.problems);
        deleted += before.len().saturating_sub(want.len());
        stayed += keep.iter().filter(|name| is_picked(name)).count();
    }
    println!("{deleted} deleted, {stayed} stayed because they were new or changed");
    assert!(deleted > 200 && stayed > 15);
}
