//! Moves harmless files in temporary folders, within a drive and to another one, and replaces files.
//!
//! What gets replaced goes to the real trash, and is removed from it afterwards. On Windows, `GGB_BROWSE_FOLDER` says on
//! which drive, and only that one's Recycle Bin is used. `GGB_OTHER_FOLDER` has to be on another drive:
//! `GGB_BROWSE_FOLDER=G:\folder GGB_OTHER_FOLDER=C:\folder cargo test -p ggb-app --test moving -- --include-ignored`
//!
//! Only files that a test made itself are ever moved.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use common::files::*;
use common::trashed;
use ggb_app::copy::{Answer, Both, Clash};
use ggb_app::unfinished::{self, What};

/// Within the drive, to the other one, and from it. Nothing goes to the trash of the other drive.
const WAYS: [(&str, bool, bool); 3] = [("same", false, false), ("there", false, true), ("back", true, false)];

type Tree = BTreeMap<String, String>;

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn everything_is_kept() {
    for (way, from_other, to_other) in WAYS {
        let folder = Folder::between(&format!("move-kept-{way}"), from_other, to_other);
        write(&folder.from("a/deep/er/one.txt"), "one");
        write(&folder.from("a/ä 日本 100% & (1).txt"), "two");
        write(&folder.from("a/empty file"), "");
        fs::create_dir(folder.from("a/empty")).unwrap();
        link(&folder.0, &folder.from("a/link"));
        write(&folder.from("big.bin"), &"0123456789abcdef".repeat(700_000));
        let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        fs::File::options().write(true).open(folder.from("big.bin")).unwrap().set_modified(old).unwrap();
        let locked = folder.from("a/read-only.txt");
        write(&locked, "locked");
        let extra = |path: &PathBuf, name: &str| PathBuf::from(format!("{}:{name}", path.display()));
        if cfg!(windows) {
            write(&extra(&locked, "Zone.Identifier"), "[ZoneTransfer]\r\nZoneId=3");
            write(&extra(&locked, "extra"), "more");
        }
        let mut rights = fs::metadata(&locked).unwrap().permissions();
        rights.set_readonly(true);
        fs::set_permissions(&locked, rights).unwrap();
        let before = tree(&folder.from(""));

        let mut user = User::new(&folder);
        let report = user.start(&[folder.from("a"), folder.from("big.bin")], &folder.to(""), true, never);
        assert_eq!(report.problems, Vec::<String>::new(), "{way}");
        assert_eq!(report.done, [folder.to("a"), folder.to("big.bin")]);
        assert_eq!((tree(&folder.from("")), tree(&folder.to(""))), (Tree::new(), before.clone()), "{way}");
        assert_eq!(fs::metadata(folder.to("big.bin")).unwrap().modified().unwrap(), old);
        let there = folder.to("a/read-only.txt");
        assert!(fs::metadata(&there).unwrap().permissions().readonly());
        if cfg!(windows) {
            assert!(fs::read_to_string(extra(&there, "Zone.Identifier")).unwrap().contains("ZoneId=3"));
            assert_eq!(fs::read_to_string(extra(&there, "extra")).unwrap(), "more");
        }
        user.check_clean(&folder);

        let report = user.undo();
        assert_eq!((report.done.len(), report.problems), (2, Vec::new()), "{way}");
        assert_eq!((tree(&folder.from("")), tree(&folder.to(""))), (before, Tree::new()), "{way}");
        assert!(user.actions.next_undo().is_none());
        user.check_clean(&folder);
    }
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn replacing() {
    for (way, from_other, is_move) in [("copy", false, false), ("move", false, true), ("other", true, true)] {
        let folder = Folder::between(&format!("replace-{way}"), from_other, false);
        for name in ["d/x", "d/new", "e", "f"] {
            write(&folder.from(name), &format!("new {name}"));
        }
        for name in ["d/x", "d/old", "e", "f"] {
            write(&folder.to(name), &format!("old {name}"));
        }
        let date_of_e = fs::metadata(folder.to("e")).unwrap().modified().unwrap();
        let before = (tree(&folder.from("")), tree(&folder.to("")));
        let mut user = User::new(&folder);
        let all = ["d", "e", "f"].map(|name| folder.from(name));
        let mut asked = 0;
        let report = user.start(&all, &folder.to(""), is_move, |clash| {
            if clash.name == "e" {
                asked += 1;
                if asked == 1 {
                    // Another file of the same size takes the place, after the question showed the old one.
                    let new = folder.0.join("other");
                    fs::write(&new, "OLD e").unwrap();
                    fs::File::options().write(true).open(&new).unwrap().set_modified(date_of_e).unwrap();
                    fs::rename(new, folder.to("e")).unwrap();
                }
            }
            Some(if clash.both == Both::Folders { Answer::Merge } else { Answer::Replace })
        });
        assert_eq!((report.problems, asked), (Vec::<String>::new(), 2), "{way}");
        let after = tree(&folder.to(""));
        let wanted = [("d", "/"), ("d/new", "new d/new"), ("d/old", "old d/old"), ("d/x", "new d/x")];
        let wanted = wanted.into_iter().chain([("e", "new e"), ("f", "new f")]);
        assert_eq!(after, wanted.map(|(name, what)| (name.into(), what.into())).collect(), "{way}");
        assert_eq!(tree(&folder.from("")), if is_move { Tree::new() } else { before.0.clone() });
        let mut old = trashed(&folder.0);
        old.sort();
        assert_eq!(old, ["OLD e", "old d/x", "old f"]);
        user.check_clean(&folder);

        // One was edited since, so it and what it replaced stay as they are.
        fs::write(folder.to("f"), "edited").unwrap();
        let report = user.undo();
        assert_eq!(report.problems, ["“f” has changed since, so it was left alone."]);
        let (mut from, mut to) = before;
        to.insert("f".into(), "edited".into());
        to.insert("e".into(), "OLD e".into());
        if is_move {
            from.remove("f");
        }
        assert_eq!((tree(&folder.from("")), tree(&folder.to(""))), (from, to), "{way}");
        assert!(trashed(&folder.0).contains(&"old f".into()));
        user.check_clean(&folder);
    }
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn what_does_not_work() {
    for (way, from_other, to_other) in WAYS {
        let folder = Folder::between(&format!("move-no-{way}"), from_other, to_other);
        write(&folder.from("a/b/x"), "x");
        write(&folder.from("a/busy"), "busy");
        write(&folder.from("changed"), "1");
        write(&folder.from("fine"), "fine");
        let before = tree(&folder.from(""));
        let mut user = User::new(&folder);
        let mut refused = |what: &str, into: PathBuf, why: &str| {
            let report = user.start(&[folder.from(what)], &into, true, never);
            assert_eq!(report.problems, [why]);
            assert_eq!(tree(&folder.from("")), before);
        };
        refused("a", folder.from("a"), "“a” can't be moved into itself.");
        refused("a", folder.from("a/b"), "“a” can't be moved into itself.");
        refused("fine", folder.from(""), "“fine” is in this folder already.");
        refused("a/b/x", folder.from("a/b"), "“x” is in this folder already.");

        // Changed after the list showed it.
        let old = ggb_app::trash::Chosen::new(folder.from("changed"), false, 7, None);
        user.actions.copy(vec![old], folder.to(""), true, &user.ctx);
        let report = user.wait(&mut never);
        assert_eq!(report.problems, ["“changed” has changed since, so it was left alone."]);

        // One that can't be removed stays, and leaves no copy behind. The others move.
        #[cfg(windows)]
        let hold = {
            use std::os::windows::fs::OpenOptionsExt;
            // Everything is allowed but to delete it.
            fs::File::options().read(true).share_mode(3).open(folder.from("a/busy")).unwrap()
        };
        #[cfg(unix)]
        let set = |mode| {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(folder.from("a"), fs::Permissions::from_mode(mode)).unwrap();
        };
        #[cfg(unix)]
        set(0o500);
        let report = user.start(&[folder.from("a"), folder.from("fine")], &folder.to(""), true, never);
        #[cfg(windows)]
        drop(hold);
        #[cfg(unix)]
        if folder.from("a").exists() {
            set(0o700);
        }
        println!("{way}: {:?}", report.problems);
        let (from, to) = (tree(&folder.from("")), tree(&folder.to("")));
        assert!(!from.contains_key("fine") && to["fine"] == "fine");
        // Linux lets a folder move as a whole that nothing may be taken out of.
        if cfg!(windows) || way != "same" {
            assert!(!report.problems.is_empty());
            assert_eq!(from["a/busy"], "busy");
            assert!(!to.contains_key("a/busy"));
        }
        assert!(from.contains_key("a/b/x") != to.contains_key("a/b/x"));
        user.check_clean(&folder);
        #[cfg(unix)]
        if folder.to("a").exists() {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(folder.to("a"), fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert_eq!(user.undo().problems, Vec::<String>::new());
        assert_eq!((tree(&folder.from("")), tree(&folder.to(""))), (before, Tree::new()), "{way}");
    }
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn undo_leaves_changes_alone() {
    for (way, from_other, to_other) in WAYS {
        let folder = Folder::between(&format!("move-undo-{way}"), from_other, to_other);
        for name in ["a", "b", "c", "d/x", "d/y"] {
            write(&folder.from(name), name);
        }
        fs::create_dir(folder.to("d")).unwrap();
        let mut user = User::new(&folder);
        let all = ["a", "b", "c", "d"].map(|name| folder.from(name));
        user.start(&all, &folder.to(""), true, |_| Some(Answer::Merge));
        assert!(tree(&folder.from("")).is_empty());
        fs::write(folder.to("a"), "edited").unwrap();
        write(&folder.from("b"), "another");
        write(&folder.to("d/theirs"), "theirs");
        fs::remove_file(folder.to("c")).unwrap();
        let report = user.undo();
        assert_eq!(report.problems.len(), 3, "{:?}", report.problems);
        let wanted = |list: &[(&str, &str)]| -> Tree {
            list.iter().map(|(name, what)| ((*name).into(), (*what).into())).collect()
        };
        let from = wanted(&[("b", "another"), ("d", "/"), ("d/x", "d/x"), ("d/y", "d/y")]);
        let to = wanted(&[("a", "edited"), ("b", "b"), ("d", "/"), ("d/theirs", "theirs")]);
        assert_eq!((tree(&folder.from("")), tree(&folder.to(""))), (from, to), "{way}");
        // Once the name is free, it can be tried again.
        fs::remove_file(folder.from("b")).unwrap();
        assert_eq!(user.undo().problems, Vec::<String>::new());
        assert_eq!(fs::read_to_string(folder.from("b")).unwrap(), "b");
        assert!(user.actions.next_undo().is_none());
        user.check_clean(&folder);

        // The same inside a folder that is gone by then.
        write(&folder.to("e/keep"), "keep");
        fs::rename(folder.from("d"), folder.from("e")).unwrap();
        user = User::new(&folder);
        user.start(&[folder.from("e")], &folder.to(""), true, |_| Some(Answer::Merge));
        assert!(!folder.from("e").exists() && folder.to("e/x").exists());
        write(&folder.from("e/x"), "in the way");
        assert_eq!(user.undo().problems.len(), 1);
        assert!(folder.from("e/y").exists() && folder.to("e/x").exists());
        fs::remove_dir_all(folder.from("e")).unwrap();
        assert_eq!(user.undo().problems, Vec::<String>::new());
        assert_eq!(fs::read_to_string(folder.from("e/x")).unwrap(), "d/x");
        user.check_clean(&folder);
    }
}

/// Another program makes files with the same names all the time, also inside folders.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn race() {
    let ways = [("copy", false, false), ("same", false, true), ("there", true, true)];
    for (way, to_other, is_move) in ways {
        let folder = Folder::between(&format!("move-race-{way}"), false, to_other);
        let name = |i: usize| if i.is_multiple_of(2) { format!("f{i}") } else { format!("d/in/f{i}") };
        let mut user = User::new(&folder);
        let stop = AtomicBool::new(false);
        let (mut rounds, mut asked, mut theirs) = (0, 0, 0);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(4) || rounds < 2 {
            rounds += 1;
            (0..200).for_each(|i| write(&folder.from(&name(i)), "ours"));
            let into = folder.to(&format!("{rounds}"));
            fs::create_dir_all(into.join("d")).unwrap();
            let mut paths: Vec<_> = (0..200).step_by(2).map(|i| folder.from(&name(i))).collect();
            paths.push(folder.from("d"));
            let made = std::thread::scope(|scope| {
                stop.store(false, Ordering::Relaxed);
                let other = scope.spawn(|| {
                    let mut made = Vec::new();
                    let mut i = rounds * 7;
                    while !stop.load(Ordering::Relaxed) {
                        i = (i + 73) % 200;
                        let path = into.join(name(i));
                        if let Ok(mut file) = fs::File::create_new(&path) {
                            file.write_all(b"theirs").unwrap();
                            made.push(path);
                        }
                        std::thread::sleep(Duration::from_micros(200));
                    }
                    made
                });
                let report = user.start(&paths, &into, is_move, |clash| {
                    asked += 1;
                    Some(if clash.both == Both::Folders { Answer::Merge } else { Answer::KeepBoth })
                });
                stop.store(true, Ordering::Relaxed);
                assert_eq!(report.problems, Vec::<String>::new(), "{way}");
                other.join().unwrap()
            });
            theirs += made.len();
            for path in made {
                assert_eq!(fs::read_to_string(path).unwrap(), "theirs");
            }
            assert_eq!(tree(&into).values().filter(|text| *text == "ours").count(), 200, "{way}");
            assert_eq!(tree(&folder.from("")).is_empty(), is_move, "{way}");
        }
        println!("{way}: {rounds} rounds, {theirs} files of the other program, asked {asked} times");
        assert!(theirs > 50 && asked > rounds);
        user.check_clean(&folder);
    }
}

/// A program goes on writing to the files while they move. No change may get lost.
#[cfg(windows)]
#[test]
#[ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER"]
fn writer() {
    const COUNT: usize = 60;
    let folder = Folder::between("move-writer", false, true);
    let mut user = User::new(&folder);
    let (mut kept, mut moved, mut writes) = (0, 0, 0);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(8) {
        clear(&folder.from(""));
        clear(&folder.to(""));
        (0..COUNT).for_each(|i| write(&folder.from(&format!("f{i}")), "."));
        let paths: Vec<_> = (0..COUNT).map(|i| folder.from(&format!("f{i}"))).collect();
        let stop = AtomicBool::new(false);
        let lengths = std::thread::scope(|scope| {
            let other = scope.spawn(|| {
                use std::os::windows::fs::OpenOptionsExt;
                let mut lengths = vec![1; COUNT];
                let mut i = writes;
                while !stop.load(Ordering::Relaxed) {
                    i = (i * 31 + 17) % COUNT;
                    // Allows others everything, also to delete it.
                    if let Ok(mut file) = fs::File::options().append(true).share_mode(7).open(&paths[i]) {
                        // Open for a moment before it writes.
                        std::thread::sleep(Duration::from_millis(2));
                        file.write_all(b"x").unwrap();
                        lengths[i] += 1;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                lengths
            });
            user.start(&paths, &folder.to(""), true, never);
            stop.store(true, Ordering::Relaxed);
            other.join().unwrap()
        });
        for (i, length) in lengths.into_iter().enumerate() {
            let [from, to] = [folder.from(&format!("f{i}")), folder.to(&format!("f{i}"))];
            assert!(from.exists() != to.exists(), "f{i} is in both places or in none");
            let now = fs::read_to_string(if from.exists() { &from } else { &to }).unwrap();
            assert_eq!(now.len(), length, "a change of f{i} got lost");
            kept += usize::from(from.exists());
            moved += usize::from(to.exists());
            writes += length - 1;
        }
    }
    println!("{writes} writes, {kept} stayed because of them, {moved} moved");
    assert!(kept > 5 && moved > 5);
}

fn number(name: &str, there: &Tree) -> String {
    (2..).map(|n| format!("{name} ({n})")).find(|name| !there.contains_key(name)).unwrap()
}

fn inner(tree: &Tree, name: &str) -> Vec<String> {
    let start = format!("{name}/");
    let is_inner = |key: &&String| key.strip_prefix(&start).is_some_and(|rest| !rest.contains('/'));
    tree.keys().filter(is_inner).cloned().collect()
}

/// What moving or copying one thing with these answers should lead to.
fn model(state: &mut (Tree, Tree), name: &str, to: &str, is_move: bool, answers: &dyn Fn(&str) -> Answer) {
    let what = state.0[name].clone();
    let mut target = to.to_owned();
    if let Some(old) = state.1.get(to) {
        match (answers(to), old == "/", what == "/") {
            (Answer::Skip, ..) => return,
            (Answer::Merge, true, true) | (Answer::Replace, false, false) => {}
            _ => target = number(to, &state.1),
        }
    }
    state.1.insert(target.clone(), what);
    for one in inner(&state.0, name) {
        model(state, &one, &format!("{target}/{}", &one[name.len() + 1..]), is_move, answers);
    }
    if is_move && inner(&state.0, name).is_empty() {
        state.0.remove(name);
    }
}

/// Random moves, copies and undos, compared with the model.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn random() {
    let mut seed = 9u64;
    let mut next = |below: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % below
    };
    for (way, from_other, to_other) in WAYS {
        let folder = Folder::between(&format!("move-random-{way}"), from_other, to_other);
        let mut user = User::new(&folder);
        let now = || (tree(&folder.from("")), tree(&folder.to("")));
        let (mut moves, mut copies, mut undos, mut replaced) = (0, 0, 0, 0);
        for round in 0..if cfg!(windows) { 45 } else { 200 } {
            for place in [folder.from(""), folder.to("")] {
                clear(&place);
                for i in 0..1 + next(9) {
                    // The same few names, sometimes a file and sometimes a folder.
                    let mut path = place.clone();
                    (0..1 + next(5).saturating_sub(2)).for_each(|_| path.push(["a", "b", "c"][next(3)]));
                    if fs::create_dir_all(path.parent().unwrap()).is_ok() && !path.exists() {
                        if next(5) == 0 {
                            fs::create_dir(path).unwrap();
                        } else {
                            fs::write(path, format!("{round} {i} {}", place.ends_with("to"))).unwrap();
                        }
                    }
                }
            }
            let mut history = Vec::new();
            for _ in 0..1 + next(3) {
                let before = now();
                let mut tops: Vec<_> = before.0.keys().filter(|name| !name.contains('/')).cloned().collect();
                tops.retain(|_| next(4) > 0);
                if tops.is_empty() {
                    continue;
                }
                let choice = next(1000);
                // The trash of the other drive isn't used, so there is no copy to undo there either.
                let is_move = to_other || next(3) > 0;
                let answer = move |name: &str| {
                    let sum = name.bytes().map(usize::from).sum::<usize>() + choice;
                    let all = [
                        Answer::Merge,
                        Answer::Replace,
                        Answer::Replace,
                        Answer::KeepBoth,
                        Answer::Skip,
                        Answer::Merge,
                    ];
                    match all[sum % 6] {
                        Answer::Replace if to_other => Answer::KeepBoth,
                        answer => answer,
                    }
                };
                let mut wanted = before.clone();
                tops.iter().for_each(|top| model(&mut wanted, top, top, is_move, &answer));
                let paths: Vec<_> = tops.iter().map(|top| folder.from(top)).collect();
                let report = user.start(&paths, &folder.to(""), is_move, |clash: &Clash| {
                    let path = clash.folder.join(&clash.name);
                    let name = path.strip_prefix(folder.to("")).unwrap().to_str().unwrap().replace('\\', "/");
                    let answer = answer(&name);
                    let is_possible = clash.both.answers().contains(&answer);
                    replaced += usize::from(is_possible && answer == Answer::Replace);
                    Some(if is_possible { answer } else { Answer::KeepBoth })
                });
                assert!(report.problems.is_empty(), "{:?}", report.problems);
                assert_eq!(now(), wanted, "{way}, round {round}, move: {is_move}");
                // Replacing something by the same looks like nothing, but is a step, too.
                if wanted != before || !report.done.is_empty() {
                    history.push(before);
                }
                *if is_move { &mut moves } else { &mut copies } += 1;
            }
            for before in history.into_iter().rev() {
                let what = user.actions.next_undo();
                let report = user.undo();
                assert!(report.problems.is_empty(), "{:?}", report.problems);
                assert_eq!(now(), before, "{way}, undo in round {round}: {what:?}");
                undos += 1;
            }
            assert_eq!(user.actions.next_undo(), None, "{way}, round {round}");
        }
        user.check_clean(&folder);
        println!("{way}: {moves} moves, {copies} copies, {undos} undos, {replaced} replaced");
        assert!(moves > 20 && undos > 20 && (to_other || replaced > 5));
    }
}

/// Until the originals go, stopping means that nothing has happened. Afterwards each file is in one place.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn stopping() {
    let folder = Folder::between("move-stop", false, true);
    for i in 0..800 {
        write(&folder.from(&format!("many/f{i}")), &format!("{i}"));
    }
    fs::create_dir(folder.from("many/empty")).unwrap();
    let before = tree(&folder.from(""));
    let mut user = User::new(&folder);
    let mut whole = Duration::ZERO;
    let (mut nothing, mut partly) = (0, 0);
    for part in 0..14 {
        user.actions.copy(vec![chosen(&folder.from("many"))], folder.to(""), true, &user.ctx);
        let start = Instant::now();
        if part > 0 {
            // Mostly early, because the first time can be much slower than the others.
            std::thread::sleep(whole.mul_f64((f64::from(part) / 13.0).powi(3)));
            user.actions.stop();
        }
        let report = user.wait(&mut never);
        whole = if part == 0 { start.elapsed() } else { whole };
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        let (from, to) = (tree(&folder.from("")), tree(&folder.to("")));
        println!("stopped, step {part} of 13 within {whole:.0?}: {} there, {} left", to.len(), report.left);
        for (name, what) in before.iter().filter(|(_, what)| *what != "/") {
            let places = [from.get(name), to.get(name)];
            assert!(places == [Some(what), None] || places == [None, Some(what)], "{name}: {places:?}");
        }
        nothing += usize::from(from == before && to.is_empty());
        partly += usize::from(!to.is_empty() && from.contains_key("many"));
        user.check_names(&folder);
        while user.actions.next_undo().is_some() {
            assert_eq!(user.undo().problems, Vec::<String>::new());
        }
        assert_eq!((tree(&folder.from("")), tree(&folder.to(""))), (before.clone(), Tree::new()));
    }
    println!("{nothing} times nothing had happened, {partly} times it was in between");
    assert!(nothing > 2);
}

#[test]
#[ignore = "a measurement"]
fn speed() {
    for (way, from_other, to_other) in WAYS {
        let folder = Folder::between(&format!("move-speed-{way}"), from_other, to_other);
        for i in 0..1000 {
            write(&folder.from(&format!("small/f{i}")), &"x".repeat(4000));
        }
        fs::write(folder.from("big"), vec![7u8; 500 << 20]).unwrap();
        let mut user = User::new(&folder);
        for what in ["small", "big"] {
            let start = Instant::now();
            let report = user.start(&[folder.from(what)], &folder.to(""), true, never);
            assert!(report.problems.is_empty(), "{:?}", report.problems);
            println!("{way}, {what}: {:.0?}", start.elapsed());
        }
    }
}

/// Not a test: moves until it gets killed by the test below.
#[test]
#[ignore = "started by the test below"]
fn child() {
    let Ok(path) = std::env::var("GGB_CHILD_FOLDER") else { return };
    let folder = Folder::at(path.into(), std::env::var("GGB_CHILD_WAY").unwrap() == "other", false);
    assert!(is_ours(&folder.0));
    let mut user = User::new(&folder);
    fs::write(folder.0.join("started"), "").unwrap();
    user.start(&[folder.from("many")], &folder.to(""), true, |clash| {
        Some(if clash.both == Both::Folders { Answer::Merge } else { Answer::Replace })
    });
    // The test cleans up.
    std::mem::forget(folder);
}

const COUNT: usize = 240;

fn new(i: usize) -> String {
    format!("new {i} ").repeat(1 + i * 5)
}

fn place_of(i: usize) -> String {
    format!("many/{}/f{i}", i % 3)
}

/// Whatever has a real name is complete, and every file is somewhere. Returns how many temporary names there are, and
/// how many files have arrived.
fn check_all(folder: &Folder) -> (usize, usize) {
    let (from, to, bin) = (tree(&folder.from("")), tree(&folder.to("")), trashed(&folder.0));
    for i in 0..COUNT {
        let (new, old, name) = (new(i), format!("old {i}"), place_of(i));
        assert!(from.get(&name).is_none_or(|what| *what == new), "{name} isn't complete in the old place");
        let there = to.get(&name);
        assert!(there.is_none_or(|what| *what == new || *what == old), "{name} isn't complete");
        assert!(from.contains_key(&name) || there == Some(&new), "{name} is lost");
        if i.is_multiple_of(4) {
            let holds = to.iter().any(|(name, what)| name.ends_with(".hold") && *what == old);
            assert!(there == Some(&old) || bin.contains(&old) || holds, "the old {name} is lost");
        }
    }
    let temporary = to.keys().filter(|name| name.contains(".ggb-")).count();
    (temporary, to.iter().filter(|(name, what)| !name.contains(".ggb-") && what.starts_with("new")).count())
}

/// Kills the program again and again while it moves and replaces.
fn killed(way: &str, rounds: u32) {
    let folder = Folder::between(&format!("move-killed-{way}"), way == "other", false);
    let lists = folder.0.join("lists");
    let (mut arrived, mut temporaries, mut halfway, mut unnoted, mut whole) = (0, 0, 0, 0, Duration::ZERO);
    for round in 0..=rounds {
        common::purge_all(&folder.0);
        [folder.from(""), folder.to(""), lists.clone()].iter().for_each(|place| clear(place));
        for i in 0..COUNT {
            write(&folder.from(&place_of(i)), &new(i));
            if i.is_multiple_of(4) {
                write(&folder.to(&place_of(i)), &format!("old {i}"));
            }
        }
        let _ = fs::remove_file(folder.0.join("started"));
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child", "--ignored"])
            .env("GGB_CHILD_FOLDER", &folder.0)
            .env("GGB_CHILD_WAY", way)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        while !folder.0.join("started").exists() {
            std::thread::sleep(Duration::from_millis(1));
        }
        let start = Instant::now();
        if round > 0 {
            std::thread::sleep(whole * round / rounds);
            child.kill().unwrap();
        }
        child.wait().unwrap();
        whole = if round == 0 { start.elapsed() } else { whole };

        let (temporary, there) = check_all(&folder);
        (arrived, temporaries) = (arrived + there, temporaries + temporary);
        let left = unfinished::left(&lists);
        assert!(temporary == 0 || left.len() == 1, "{temporary} temporary files, {} lists", left.len());
        for left in left {
            assert!(left.what == What::Move && left.finished <= left.total);
            let missing = left.halfway().map(|one| one.path.to_owned());
            halfway += usize::from(missing.is_some());
            let mut finish = round.is_multiple_of(2);
            let problems = if finish { left.tidy() } else { left.bring_back() };
            assert!(problems.len() <= 1, "{problems:?}");
            for problem in &problems {
                println!("{problem}");
                // Killed between the old one going to the trash and the note about it.
                if problem.contains("is back, but other people") {
                    unnoted += 1;
                    continue;
                }
                if cfg!(unix) && problem.contains("bring it back from there") {
                    // There is no second name there, so finishing is the only way.
                    assert_eq!(unfinished::left(&lists).pop().unwrap().tidy(), Vec::<String>::new());
                    (unnoted, finish) = (unnoted + 1, true);
                    continue;
                }
                let path = PathBuf::from(problem.split_once(" is probably").unwrap().0);
                assert!(is_ours(&path) && fs::metadata(&path).unwrap().len() == 0);
                fs::remove_file(path).unwrap();
            }
            if let Some(path) = missing {
                let now = fs::read_to_string(path).unwrap();
                assert_eq!(now.starts_with("new"), finish, "{now}");
            }
        }
        assert_eq!(check_all(&folder).0, 0);
    }
    println!(
        "{way}: {rounds} kills within {whole:.0?}, {arrived} files had arrived, {temporaries} temporary names, \
         {halfway} replaced halfway, {unnoted} of them not noted"
    );
    assert!(arrived > COUNT && (way == "same" || temporaries > 0));
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn killed_same_drive() {
    killed("same", 12);
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn killed_other_drive() {
    killed("other", 12);
}

/// While it still copies, the first files have their new names already. All of them have to go again.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn stopping_while_copying() {
    let folder = Folder::between("move-stop-early", false, true);
    (0..300).for_each(|i| write(&folder.from(&format!("many/f{i}")), "small"));
    write(&folder.from("many/z/deep/big"), &"0123456789abcdef".repeat(40 << 16));
    let before = tree(&folder.from(""));
    let mut user = User::new(&folder);
    let mut tries = 0;
    for _ in 0..5 {
        user.actions.copy(vec![chosen(&folder.from("many"))], folder.to(""), true, &user.ctx);
        let start = Instant::now();
        let has_names =
            || folder.to("many").exists() && tree_names(&folder.to("many")).iter().any(|name| name.starts_with('f'));
        while !has_names() && start.elapsed() < Duration::from_secs(20) {}
        user.actions.stop();
        let report = user.wait(&mut never);
        // Too late if the originals were going already.
        if user.actions.next_undo().is_some() {
            user.undo();
            continue;
        }
        tries += 1;
        assert!(report.left > 0 && report.problems.is_empty());
        assert_eq!((tree(&folder.from("")) == before, tree(&folder.to(""))), (true, Tree::new()));
        user.check_names(&folder);
    }
    println!("stopped {tries} times after the first names");
    assert!(tries > 0);
}

/// What the other drive can't keep must not get lost. Only where `GGB_PLAIN_DRIVE` is a folder on such a drive.
#[cfg(unix)]
#[test]
#[ignore = "needs GGB_PLAIN_DRIVE"]
fn extras_stay() {
    let folder = Folder::new("move-extras");
    let plain = PathBuf::from(std::env::var("GGB_PLAIN_DRIVE").unwrap());
    write(&folder.from("noted"), "noted");
    write(&folder.from("fine"), "fine");
    rustix::fs::setxattr(folder.from("noted"), "user.note", b"important", rustix::fs::XattrFlags::empty()).unwrap();
    let mut user = User::new(&folder);
    let report = user.start(&["noted", "fine"].map(|name| folder.from(name)), &plain, true, never);
    println!("{:?}", report.problems);
    assert_eq!(report.problems.len(), 1);
    assert!(folder.from("noted").exists() && !folder.from("fine").exists());
    assert_eq!(tree_names(&plain), ["fine"]);
}
