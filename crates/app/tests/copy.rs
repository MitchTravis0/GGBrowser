//! Copies harmless files in temporary folders. Undo uses the real trash, and the files are removed from it afterwards.
//!
//! On Windows only when `GGB_BROWSE_FOLDER` says on which drive, because a full Recycle Bin drops its oldest things:
//! `GGB_BROWSE_FOLDER=G:\folder cargo test -p ggb-app --test copy -- --include-ignored --test-threads 1`

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use common::files::*;
use ggb_app::copy::{Answer, Both, Clash};
use ggb_app::jobs::Outcome;
use ggb_app::unfinished;

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn everything_is_kept() {
    let folder = Folder::new("kept");
    write(&folder.from("a/deep/er/one.txt"), "one");
    write(&folder.from("a/ä 日本 100% & (1).txt"), "two");
    write(&folder.from("a/empty file"), "");
    fs::create_dir(folder.from("a/empty")).unwrap();
    link(&folder.from("a/deep"), &folder.from("a/link"));
    let big: String = "0123456789abcdef".repeat(700_000);
    write(&folder.from("big.bin"), &big);
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    fs::File::options().write(true).open(folder.from("big.bin")).unwrap().set_modified(old).unwrap();
    let locked = folder.from("a/read-only.txt");
    write(&locked, "locked");
    #[cfg(windows)]
    {
        write(&PathBuf::from(format!("{}:Zone.Identifier", locked.display())), "[ZoneTransfer]\r\nZoneId=3");
        assert!(Command::new("attrib").arg("+h").arg(folder.from("a/deep")).output().unwrap().status.success());
    }
    let mut rights = fs::metadata(&locked).unwrap().permissions();
    rights.set_readonly(true);
    fs::set_permissions(&locked, rights).unwrap();
    let before = tree(&folder.from(""));

    let mut user = User::new(&folder);
    let report = user.copy(&[folder.from("a"), folder.from("big.bin")], &folder.to(""), never);
    assert_eq!(report.problems, Vec::<String>::new());
    assert_eq!(report.done, [folder.to("a"), folder.to("big.bin")]);
    assert_eq!(tree(&folder.from("")), before, "the originals changed");
    assert_eq!(tree(&folder.to("")), before);
    assert_eq!(fs::metadata(folder.to("big.bin")).unwrap().modified().unwrap(), old);
    let copy = folder.to("a/read-only.txt");
    assert!(fs::metadata(&copy).unwrap().permissions().readonly());
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        let mark = fs::read_to_string(format!("{}:Zone.Identifier", copy.display())).unwrap();
        assert!(mark.contains("ZoneId=3"));
        assert!(fs::metadata(folder.to("a/deep")).unwrap().file_attributes() & 2 != 0);
    }
    user.check_clean(&folder);

    // All of it goes, as one step, and to the trash.
    let report = user.undo();
    assert_eq!((report.done.len(), report.problems.len()), (2, 0));
    assert!(tree(&folder.to("")).is_empty() && user.actions.next_undo().is_none());
    assert_eq!(tree(&folder.from("")), before);
}

/// `to` has some of the same names.
fn make_clashes(folder: &Folder) {
    for name in ["a/same.txt", "a/new.txt", "a/sub/same.txt", "a/mixed", "b/x", "file.txt", "other.txt"] {
        write(&folder.from(name), &format!("new {name}"));
    }
    for name in ["a/same.txt", "a/sub/same.txt", "a/mixed/y", "a/old.txt", "b/x", "file.txt", "file (2).txt"] {
        write(&folder.to(name), &format!("old {name}"));
    }
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn taken_names() {
    let folder = Folder::new("taken");
    make_clashes(&folder);
    let all = ["a", "b", "file.txt", "other.txt"].map(|name| folder.from(name));
    let before = tree(&folder.to(""));
    let mut user = User::new(&folder);

    // Everything is asked before anything changes.
    let mut asked = Vec::new();
    user.copy(&all, &folder.to(""), |clash| {
        assert_eq!(tree(&folder.to("")), before);
        asked.push((clash.name.clone(), clash.both));
        (clash.name != "mixed").then(|| clash.both.answers()[0])
    });
    asked.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(asked.contains(&("a".into(), Both::Folders)) && asked.contains(&("file.txt".into(), Both::Files)));
    assert_eq!(tree(&folder.to("")), before, "cancelled, but something was copied");
    assert!(user.actions.next_undo().is_none());

    // Merge `a`, a new folder for `b`, and in the end skip one.
    let mut asked = Vec::new();
    let report = user.copy(&all, &folder.to(""), |clash| {
        asked.push(
            clash.folder.join(&clash.name).strip_prefix(folder.to("")).unwrap().to_str().unwrap().replace('\\', "/"),
        );
        Some(match &clash.name[..] {
            "b" => Answer::KeepBoth,
            "same.txt" if clash.folder.ends_with("sub") => Answer::Skip,
            _ => clash.both.answers()[0],
        })
    });
    asked.sort();
    // Nothing about `b/x`, because its folder gets another name.
    assert_eq!(asked, ["a", "a/mixed", "a/same.txt", "a/sub", "a/sub/same.txt", "b", "file.txt"]);
    assert_eq!((report.problems.len(), report.skipped), (0, 1));
    let mut wanted = before.clone();
    for (name, text) in [
        ("a/same (2).txt", "new a/same.txt"),
        ("a/new.txt", "new a/new.txt"),
        ("a/mixed (2)", "new a/mixed"),
        ("b (2)", "/"),
        ("b (2)/x", "new b/x"),
        ("file (3).txt", "new file.txt"),
        ("other.txt", "new other.txt"),
    ] {
        wanted.insert(name.into(), text.into());
    }
    assert_eq!(tree(&folder.to("")), wanted);
    user.check_clean(&folder);
    // Only what was copied goes. What was there stays.
    assert_eq!(user.undo().problems, Vec::<String>::new());
    assert_eq!(tree(&folder.to("")), before);
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn into_itself_and_next_to_itself() {
    let folder = Folder::new("itself");
    write(&folder.from("a/b/x"), "x");
    let mut user = User::new(&folder);
    let before = tree(&folder.from(""));
    for into in ["a", "a/b"] {
        let report = user.copy(&[folder.from("a")], &folder.from(into), never);
        assert_eq!(report.problems, ["“a” can't be copied into itself."]);
        assert_eq!(tree(&folder.from("")), before);
    }
    // In the same folder, a copy next to it is the only thing that makes sense.
    let only_both = |clash: &Clash| {
        assert_eq!(clash.both, Both::Mixed);
        Some(clash.both.answers()[0])
    };
    user.copy(&[folder.from("a")], &folder.from(""), only_both);
    let mut wanted = before;
    wanted
        .extend([("a (2)", "/"), ("a (2)/b", "/"), ("a (2)/b/x", "x")].map(|(name, what)| (name.into(), what.into())));
    assert_eq!(tree(&folder.from("")), wanted);
    // Two different files with the same name, such as from a search.
    write(&folder.from("a/same"), "1");
    write(&folder.from("a/b/same"), "2");
    let mut asked = 0;
    user.copy(&[folder.from("a/same"), folder.from("a/b/same")], &folder.to(""), |_| {
        asked += 1;
        Some(Answer::KeepBoth)
    });
    assert_eq!(asked, 1);
    assert_eq!(tree(&folder.to("")), [("same", "1"), ("same (2)", "2")].map(|(a, b)| (a.into(), b.into())).into());
    // Still one step.
    user.undo();
    assert!(tree(&folder.to("")).is_empty());
    user.check_clean(&folder);
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn undo_leaves_changes_alone() {
    let folder = Folder::new("undo");
    for name in ["a/changed", "a/same", "a/sub/x", "a/sub/y", "b/x", "c/x"] {
        write(&folder.from(name), name);
    }
    let mut user = User::new(&folder);
    user.copy(&["a", "b", "c"].map(|name| folder.from(name)), &folder.to(""), never);
    write(&folder.to("a/changed"), "longer than it was");
    write(&folder.to("b/mine"), "not a copy");
    fs::remove_file(folder.to("c/x")).unwrap();
    let report = user.undo();
    assert_eq!(report.problems, ["“changed” has changed since, so it was left alone."]);
    let left = [("a", "/"), ("a/changed", "longer than it was"), ("b", "/"), ("b/mine", "not a copy")];
    assert_eq!(tree(&folder.to("")), left.map(|(name, what)| (name.into(), what.into())).into());
    assert!(user.actions.next_undo().is_none());
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn what_does_not_work() {
    let folder = Folder::new("fails");
    write(&folder.from("a/fine"), "fine");
    write(&folder.from("a/no"), "no");
    let mut user = User::new(&folder);
    let what = [folder.from("a")];
    #[cfg(windows)]
    let open = {
        use std::os::windows::fs::OpenOptionsExt;
        fs::File::options().read(true).share_mode(0).open(folder.from("a/no")).unwrap()
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(folder.from("a/no"), fs::Permissions::from_mode(0o000)).unwrap();
        assert!(Command::new("mkfifo").arg(folder.from("a/pipe")).status().unwrap().success());
    }
    let report = user.copy(&what, &folder.to(""), never);
    println!("{:?}", report.problems);
    assert_eq!(report.problems.len(), if cfg!(windows) { 1 } else { 2 });
    assert_eq!(tree(&folder.to("")), [("a", "/"), ("a/fine", "fine")].map(|(a, b)| (a.into(), b.into())).into());
    user.undo();
    #[cfg(windows)]
    drop(open);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::remove_file(folder.from("a/pipe")).unwrap();
        fs::set_permissions(folder.from("a/no"), fs::Permissions::from_mode(0o600)).unwrap();
    }

    // Changed or replaced since the list was read.
    let old = chosen(&folder.from("a/fine"));
    write(&folder.from("a/fine"), "longer now");
    user.actions.copy(vec![old], folder.to(""), false, &user.ctx);
    assert_eq!(user.wait(&mut never).problems, ["“fine” has changed since, so it was left alone."]);
    // Larger than the drive, but without using space.
    #[cfg(windows)]
    {
        let huge = folder.from("huge");
        write(&huge, "");
        assert!(Command::new("fsutil").args(["sparse", "setflag"]).arg(&huge).output().unwrap().status.success());
        fs::File::options().write(true).open(&huge).unwrap().set_len(15_000_000_000_000).unwrap();
        let report = user.copy(std::slice::from_ref(&huge), &folder.to(""), never);
        fs::remove_file(huge).unwrap();
        println!("{:?}", report.problems);
        assert!(report.problems[0].starts_with("Nothing was copied. It needs"));
    }
    assert!(tree(&folder.to("")).is_empty());
    user.check_clean(&folder);
}

/// Another program makes files with the same names all the time. None of them may be lost.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn race() {
    let folder = Folder::new("race");
    let paths: Vec<_> = (0..300)
        .map(|i| {
            write(&folder.from(&format!("f{i}")), "copy");
            folder.from(&format!("f{i}"))
        })
        .collect();
    let mut user = User::new(&folder);
    let stop = AtomicBool::new(false);
    let (mut rounds, mut asked, mut theirs) = (0, 0, 0);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(6) {
        rounds += 1;
        let into = folder.to(&format!("{rounds}"));
        fs::create_dir(&into).unwrap();
        let made = std::thread::scope(|scope| {
            stop.store(false, Ordering::Relaxed);
            let other = scope.spawn(|| {
                let mut made = Vec::new();
                let mut i = rounds * 7;
                while !stop.load(Ordering::Relaxed) {
                    i = (i * 31 + 17) % 300;
                    let path = into.join(format!("f{i}"));
                    if let Ok(mut file) = fs::File::create_new(&path) {
                        file.write_all(b"theirs").unwrap();
                        made.push(path);
                    }
                    std::thread::sleep(Duration::from_micros(300));
                }
                made
            });
            let report = user.copy(&paths, &into, |_| {
                asked += 1;
                Some(Answer::KeepBoth)
            });
            stop.store(true, Ordering::Relaxed);
            assert_eq!((report.done.len(), report.problems), (300, Vec::new()));
            other.join().unwrap()
        });
        theirs += made.len();
        for path in made {
            assert_eq!(fs::read_to_string(path).unwrap(), "theirs");
        }
        assert_eq!(tree(&into).values().filter(|text| *text == "copy").count(), 300);
    }
    println!("{rounds} rounds, {theirs} files of the other program, asked {asked} times");
    assert!(theirs > 100 && asked > 10);
    user.check_clean(&folder);
}

/// Random copies and undos, compared with a simple model.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn random() {
    type Tree = BTreeMap<String, String>;
    fn number(name: &str, wanted: &Tree) -> String {
        let (folder, name) = name.rsplit_once('/').map_or(("", name), |(folder, name)| (folder, name));
        let place = if folder.is_empty() { String::new() } else { format!("{folder}/") };
        (2..).map(|n| format!("{place}{name} ({n})")).find(|name| !wanted.contains_key(name)).unwrap()
    }
    /// What copying one thing with these answers should lead to.
    fn model(wanted: &mut Tree, from: &Tree, name: &str, to: &str, answers: &dyn Fn(&str) -> Answer) {
        let what = &from[name];
        let mut target = to.to_owned();
        if let Some(old) = wanted.get(to) {
            let both_folders = old == "/" && what == "/";
            match answers(to) {
                Answer::Skip => return,
                Answer::Merge if both_folders => {}
                _ => target = number(to, wanted),
            }
        }
        wanted.insert(target.clone(), what.clone());
        let start = format!("{name}/");
        for inner in from.keys().filter(|key| key.strip_prefix(&start).is_some_and(|rest| !rest.contains('/'))) {
            model(wanted, from, inner, &format!("{target}/{}", &inner[start.len()..]), answers);
        }
    }
    let folder = Folder::new("random");
    let mut user = User::new(&folder);
    let mut seed = 5u64;
    let mut next = |below: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % below
    };
    let mut history: Vec<Tree> = Vec::new();
    let (mut copies, mut undos, mut asked) = (0, 0, 0);
    for round in 0..if cfg!(windows) { 100 } else { 500 } {
        if next(3) == 0 && !history.is_empty() {
            let report = user.undo();
            assert!(report.problems.is_empty(), "{:?}", report.problems);
            assert_eq!(tree(&folder.to("")), history.pop().unwrap(), "undo in round {round}");
            undos += 1;
            continue;
        }
        fs::remove_dir_all(folder.from("")).unwrap();
        for i in 0..1 + next(7) {
            // The same few names, sometimes a file and sometimes a folder.
            let path: Vec<_> = (0..1 + next(3)).map(|_| ["a", "b", "c"][next(3)]).collect();
            let path = folder.from(&path.join("/"));
            if fs::create_dir_all(path.parent().unwrap()).is_ok() && !path.exists() {
                fs::write(path, format!("{round} {i}")).unwrap();
            }
        }
        let from = tree(&folder.from(""));
        let before = tree(&folder.to(""));
        let choice = next(1000);
        let answer = move |name: &str| {
            let sum = name.bytes().map(usize::from).sum::<usize>() + choice;
            [Answer::Merge, Answer::Merge, Answer::KeepBoth, Answer::Skip][sum % 4]
        };
        let tops: Vec<_> = from.keys().filter(|name| !name.contains('/')).cloned().collect();
        let mut wanted = before.clone();
        for top in &tops {
            model(&mut wanted, &from, top, top, &answer);
        }
        let paths: Vec<_> = tops.iter().map(|top| folder.from(top)).collect();
        let report = user.copy(&paths, &folder.to(""), |clash| {
            asked += 1;
            let path = clash.folder.join(&clash.name);
            let name = path.strip_prefix(folder.to("")).unwrap().to_str().unwrap().replace('\\', "/");
            Some(match answer(&name) {
                Answer::Merge if clash.both != Both::Folders => Answer::KeepBoth,
                answer => answer,
            })
        });
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        let now = tree(&folder.to(""));
        assert_eq!(now, wanted, "round {round}");
        assert_eq!(tree(&folder.from("")), from);
        // A round that made nothing can't be undone.
        if now != before {
            history.push(before);
        }
        copies += 1;
    }
    user.check_clean(&folder);
    println!("{copies} copies, {undos} undos, {asked} questions");
    assert!(copies > 50 && undos > 20 && asked > 50);
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn stopping() {
    let folder = Folder::new("stop");
    for i in 0..1200 {
        write(&folder.from(&format!("many/f{i}")), &format!("{i}"));
    }
    let big = "0123456789abcdef".repeat(1 << 16);
    let mut file = fs::File::create(folder.from("zbig")).unwrap();
    (0..1200).for_each(|_| file.write_all(big.as_bytes()).unwrap());
    drop(file);
    let mut user = User::new(&folder);
    let mut partly = 0;
    for wait in [0, 5, 50, 250, 700, 1200, 2000] {
        let what = ["many", "zbig"].map(|name| chosen(&folder.from(name)));
        user.actions.copy(what.into(), folder.to(""), false, &user.ctx);
        std::thread::sleep(Duration::from_millis(wait));
        user.actions.stop();
        let report = user.wait(&mut never);
        let made = tree_names(&folder.to(""));
        println!("stopped after {wait} ms: {} there, {} left", made.len(), report.left);
        // What is there is complete.
        for name in made.iter().filter(|name| name.starts_with("many/")) {
            assert_eq!(fs::read_to_string(folder.to(name)).unwrap(), name["many/f".len()..]);
        }
        if made.iter().any(|name| name == "zbig") {
            assert_eq!(fs::metadata(folder.to("zbig")).unwrap().len(), 1200 << 20);
        }
        partly += usize::from(report.left > 0 && !made.is_empty());
        user.check_names(&folder);
        if user.actions.next_undo().is_some() {
            user.undo();
        }
        assert!(tree_names(&folder.to("")).is_empty());
        common::purge_all(&folder.0);
    }
    assert!(partly > 0);
}

/// Not a test: copies until it gets killed by the test below.
#[test]
#[ignore = "started by the test below"]
fn child() {
    let Ok(folder) = std::env::var("GGB_CHILD_FOLDER") else { return };
    let folder = Folder::at(folder.into(), false, false);
    let mut user = User::new(&folder);
    fs::write(folder.0.join("started"), "").unwrap();
    user.copy(&[folder.from("many")], &folder.to(""), never);
    // The test cleans up.
    std::mem::forget(folder);
}

/// Kills the program again and again while it copies.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn killed() {
    let folder = Folder::new("killed");
    let text = |i: usize| format!("{i} ").repeat(1 + i * 40);
    const COUNT: usize = 600;
    for i in 0..COUNT {
        write(&folder.from(&format!("many/{}/f{i}", i % 5)), &text(i));
    }
    let before = tree(&folder.from(""));
    let lists = folder.0.join("lists");
    let (mut leftovers, mut copied, mut finished) = (0, 0, 0);
    let rounds = 25;
    for round in 0..rounds {
        let _ = fs::remove_file(folder.0.join("started"));
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child", "--ignored"])
            .env("GGB_CHILD_FOLDER", &folder.0)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        while !folder.0.join("started").exists() {
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_millis(if cfg!(windows) { 60 } else { 15 } * round));
        child.kill().unwrap();
        child.wait().unwrap();

        // Whatever has a real name is complete.
        let check = || {
            let there = tree(&folder.to(""));
            let mut count = 0;
            for (name, what) in there.iter().filter(|(name, _)| !name.contains(".ggb-")) {
                assert_eq!(Some(what), before.get(name), "{name}");
                count += usize::from(what != "/");
            }
            (count, there.keys().filter(|name| name.contains(".ggb-")).count())
        };
        let (count, temporary) = check();
        let left = unfinished::left(&lists);
        assert!(temporary == 0 || left.len() == 1, "{temporary} temporary files, {} lists", left.len());
        for left in left {
            assert!(left.what == unfinished::What::Copy && left.total == COUNT);
            // One can have its name already, but not be counted yet.
            assert!(left.finished <= count && count <= left.finished + 1, "{} {count}", left.finished);
            let problems = left.tidy();
            assert!(problems.len() <= 1, "{problems:?}");
            // Killed between making the file and noting who it is.
            if let [problem] = &problems[..] {
                println!("{problem}");
                assert!(problem.contains("isn't certain"));
                let path = PathBuf::from(problem.split_once(" is probably").unwrap().0);
                assert_eq!(fs::metadata(&path).unwrap().len(), 0);
                fs::remove_file(path).unwrap();
                fs::remove_dir_all(&lists).unwrap();
            }
        }
        if lists.exists() {
            assert_eq!(check(), (count, 0));
            assert!(unfinished::left(&lists).is_empty());
        }
        assert_eq!(tree(&folder.from("")), before);
        (leftovers, copied, finished) = (leftovers + temporary, copied + count, finished + usize::from(count == COUNT));
        fs::remove_dir_all(folder.to("")).unwrap();
        fs::create_dir(folder.to("")).unwrap();
    }
    println!(
        "{rounds} kills, {copied} copied before, {leftovers} temporary files tidied, {finished} were done already"
    );
    assert!(leftovers > 0 && copied > 0);
}

/// Only where `GGB_SMALL_DRIVE` is a folder on a drive with about 2 MB.
#[cfg(unix)]
#[test]
#[ignore = "needs GGB_SMALL_DRIVE"]
fn full_drive() {
    let folder = Folder::new("full");
    let small = PathBuf::from(std::env::var("GGB_SMALL_DRIVE").unwrap());
    // Together smaller than the drive, but each takes at least 4 kB there.
    for i in 0..1500 {
        write(&folder.from(&format!("many/f{i}")), "x");
    }
    write(&folder.from("large"), &"x".repeat(5 << 20));
    let mut user = User::new(&folder);
    let report = user.copy(&[folder.from("large")], &small, never);
    println!("{:?}", report.problems);
    assert!(report.problems[0].starts_with("Nothing was copied. It needs") && tree_names(&small).is_empty());
    let report = user.copy(&[folder.from("many")], &small, never);
    println!("{:?}, left {}", report.problems, report.left);
    assert_eq!(report.problems.len(), 1);
    assert!(report.problems[0].starts_with("The drive is full") && report.left > 0);
    let names = tree_names(&small);
    assert!(names.len() > 100 && !names.iter().any(|name| name.contains(".ggb-")), "{}", names.len());
    user.check_names(&folder);
}

#[test]
#[ignore = "a measurement"]
fn speed() {
    let folder = Folder::new("speed");
    for i in 0..1000 {
        write(&folder.from(&format!("small/f{i}")), &"x".repeat(4000));
    }
    let mut file = fs::File::create(folder.from("big")).unwrap();
    let part = vec![7u8; 1 << 20];
    (0..1000).for_each(|_| file.write_all(&part).unwrap());
    file.sync_all().unwrap();
    drop(file);
    let mut user = User::new(&folder);
    for what in ["small", "big"] {
        let start = Instant::now();
        let report = user.copy(&[folder.from(what)], &folder.to(""), never);
        assert!(report.problems.is_empty(), "{:?}", report.problems);
        println!("{what}: {:.0?}", start.elapsed());
    }
}

/// "Do the same for the rest" is only about the same kind of clash.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn same_for_the_rest() {
    let folder = Folder::new("rest");
    make_clashes(&folder);
    let mut user = User::new(&folder);
    let all = ["a", "b", "file.txt", "other.txt"].map(|name| chosen(&folder.from(name)));
    user.actions.copy(all.into(), folder.to(""), false, &user.ctx);
    let start = Instant::now();
    let mut question = loop {
        match user.actions.outcome() {
            Some(Outcome::Asks(question)) => break question,
            _ => assert!(start.elapsed() < Duration::from_secs(20)),
        }
    };
    let mut asked = Vec::new();
    while let Some(clash) = question.clash() {
        let both = clash.both;
        asked.push(both);
        question.tick = true;
        question.answer(both.answers()[0]);
    }
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!([Both::Files, Both::Folders, Both::Mixed].iter().all(|both| asked.contains(both)));
    user.actions.answered(question, &user.ctx);
    let report = user.wait(&mut never);
    assert!(report.problems.is_empty());
    let there = tree(&folder.to(""));
    for (name, text) in [("a/sub/same (2).txt", "new a/sub/same.txt"), ("b/x", "old b/x"), ("b/x (2)", "new b/x")] {
        assert_eq!(there.get(name).map(String::as_str), Some(text), "{name}");
    }
}
