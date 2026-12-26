//! Replacing files where there is no trash. Only touches files in folders that the tests create.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::files::{Folder, User, clear, is_ours, tree, write};
use common::trashed;
use ggb_app::copy::{Answer, Both, Clash};
use ggb_app::unfinished;

const WAYS: [(&str, bool, bool); 3] = [("copy", false, false), ("move", false, true), ("other", true, true)];

fn replace(clash: &Clash) -> Option<Answer> {
    Some(if clash.both == Both::Folders { Answer::Merge } else { Answer::Replace })
}

fn final_user(folder: &Folder) -> User {
    User { is_final: Some(true), ..User::new(folder) }
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn replacing() {
    for (way, from_other, is_move) in WAYS {
        let folder = Folder::between(&format!("final-{way}"), from_other, false);
        for name in ["d/x", "e", "f", "g"] {
            write(&folder.from(name), &format!("new {name}"));
        }
        for name in ["d/x", "d/old", "e", "f"] {
            write(&folder.to(name), &format!("old {name}"));
        }
        let mut user = final_user(&folder);
        let before = (tree(&folder.from("")), tree(&folder.to("")));
        let all = ["d", "e", "f", "g"].map(|name| folder.from(name));
        // Nothing happens before the answer, or without one.
        user.start(&all, &folder.to(""), is_move, |_| None);
        assert_eq!((tree(&folder.from("")), tree(&folder.to(""))), before);

        let mut asked = 0;
        let report = user.start(&all, &folder.to(""), is_move, |clash| {
            assert_eq!(clash.is_final, clash.both == Both::Files);
            if clash.name == "e" {
                asked += 1;
                if asked == 1 {
                    fs::write(folder.to("e"), "edited after the question was made").unwrap();
                }
            }
            replace(clash)
        });
        assert_eq!((report.problems, asked), (Vec::<String>::new(), 2), "{way}");
        let mut wanted = before.1.clone();
        for name in ["d/x", "e", "f", "g"] {
            wanted.insert(name.into(), format!("new {name}"));
        }
        assert_eq!(tree(&folder.to("")), wanted, "{way}");
        assert_eq!(tree(&folder.from("")), if is_move { Default::default() } else { before.0.clone() });
        assert_eq!(trashed(&folder.0), Vec::<String>::new(), "{way}");
        user.check_clean(&folder);

        // Undo takes the new ones away and says that the old ones stay gone.
        let report = user.undo();
        let mut problems = report.problems;
        problems.sort();
        let gone = |name| format!("The old “{name}” isn't back, because it was deleted permanently.");
        assert_eq!(problems, ["e", "f", "x"].map(gone), "{way}");
        assert_eq!(tree(&folder.from("")), before.0, "{way}");
        wanted.retain(|_, text| !text.starts_with("new"));
        assert_eq!(tree(&folder.to("")), wanted, "{way}");
        user.check_clean(&folder);
    }
}

/// Asked about the trash, answered with yes, but the trash doesn't take it. That was no yes to deleting it.
#[test]
#[cfg(windows)]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn asked_again() {
    for (way, _, is_move) in &WAYS[..2] {
        for is_told in [None, Some(false)] {
            let folder = Folder::new(&format!("final-again-{way}"));
            // Windows' own functions would take such a name for another one, so it can't go to the bin.
            let literal = |path: PathBuf| PathBuf::from(format!(r"\\?\{}", path.display()));
            let old = literal(folder.to("f."));
            fs::write(&old, "old").unwrap();
            let new = folder.from("f.");
            fs::write(literal(new.clone()), "new").unwrap();
            let data = fs::metadata(literal(new.clone())).unwrap();
            let chosen = ggb_app::trash::Chosen::new(new.clone(), false, data.len(), None);
            let mut user = User { is_final: is_told, ..User::new(&folder) };
            let mut asked = Vec::new();
            user.actions.copy(vec![chosen], folder.to(""), *is_move, &user.ctx);
            let report = user.wait(&mut |clash| {
                assert_eq!(fs::read_to_string(&old).unwrap(), "old");
                asked.push(clash.is_final);
                Some(Answer::Replace)
            });
            assert_eq!(report.problems, Vec::<String>::new());
            assert_eq!(asked, if is_told.is_none() { vec![true] } else { vec![false, true] });
            assert_eq!(fs::read_to_string(&old).unwrap(), "new");
            assert_eq!(fs::exists(literal(new)).unwrap(), !is_move);
            assert_eq!(fs::read_dir(&user.lists).unwrap().count(), 0);
        }
    }
}

/// While another program has the old one open, it can be set aside but not deleted. Then it stays, under another name.
#[test]
#[cfg(windows)]
#[ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER"]
fn open_elsewhere() {
    for (way, from_other, is_move) in WAYS {
        let folder = Folder::between(&format!("final-open-{way}"), from_other, false);
        write(&folder.from("f.txt"), "new");
        write(&folder.to("f.txt"), "old");
        let open = fs::File::options().append(true).open(folder.to("f.txt")).unwrap();
        let mut user = final_user(&folder);
        let report = user.start(&[folder.from("f.txt")], &folder.to(""), is_move, replace);
        assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
        assert!(report.problems[0].starts_with("The old “f.txt” was kept as “f (2).txt”."), "{:?}", report.problems);
        drop(open);
        let there = tree(&folder.to(""));
        assert_eq!((&*there["f.txt"], &*there["f (2).txt"], there.len()), ("new", "old", 2));
        user.check_clean(&folder);
        // A read-only one is no obstacle.
        write(&folder.from("r"), "new");
        write(&folder.to("r"), "old");
        let mut rights = fs::metadata(folder.to("r")).unwrap().permissions();
        rights.set_readonly(true);
        fs::set_permissions(folder.to("r"), rights).unwrap();
        let report = user.start(&[folder.from("r")], &folder.to(""), is_move, replace);
        assert_eq!((report.problems, &*tree(&folder.to(""))["r"]), (Vec::new(), "new"));
    }
}

/// Another program takes the names in the moment when they are free.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn race() {
    const COUNT: usize = 150;
    let mut taken = 0;
    for (way, from_other, is_move) in WAYS {
        let folder = Folder::between(&format!("final-race-{way}"), from_other, false);
        for i in 0..COUNT {
            write(&folder.from(&format!("d/f{i}")), &format!("new {i}"));
            write(&folder.to(&format!("d/f{i}")), &format!("old {i}"));
        }
        let mut user = final_user(&folder);
        let is_over = AtomicBool::new(false);
        let (report, theirs) = std::thread::scope(|scope| {
            let other = scope.spawn(|| {
                let mut theirs = Vec::new();
                while !is_over.load(Ordering::Relaxed) {
                    for i in (0..COUNT).step_by(3) {
                        let path = folder.to(&format!("d/f{i}"));
                        if !theirs.contains(&i) && !path.exists() {
                            use std::io::Write;
                            if let Ok(mut file) = fs::File::create_new(&path) {
                                file.write_all(format!("theirs {i}").as_bytes()).unwrap();
                                theirs.push(i);
                            }
                        }
                    }
                }
                theirs
            });
            // What is asked again is skipped, so that what the other program made stays.
            let mut asked = std::collections::HashSet::new();
            let report = user.start(&[folder.from("d")], &folder.to(""), is_move, |clash| {
                if clash.both == Both::Folders || asked.insert(clash.name.clone()) {
                    replace(clash)
                } else {
                    Some(Answer::Skip)
                }
            });
            is_over.store(true, Ordering::Relaxed);
            (report, other.join().unwrap())
        });
        let (from, to) = (tree(&folder.from("")), tree(&folder.to("")));
        let has = |text: String| to.values().any(|there| *there == text);
        for i in 0..COUNT {
            let name = format!("d/f{i}");
            let is_new = to[&name] == format!("new {i}");
            assert!(is_new || from[&name] == format!("new {i}"), "{way}: {name} is lost");
            assert_eq!(from.contains_key(&name), !is_move || !is_new, "{way}: {name}");
            // The old one only goes if the new one has its place.
            assert_eq!(has(format!("old {i}")), !is_new, "{way}: the old {name}");
            assert!(!theirs.contains(&i) || has(format!("theirs {i}")), "{way}: their {name}");
        }
        assert_eq!(report.problems.len(), theirs.len(), "{:?}", report.problems);
        taken += theirs.len();
        user.check_clean(&folder);
    }
    println!("{taken} names were taken in between");
}

/// Stopped while it copies to another drive: what was replaced already comes back.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn stopping() {
    let folder = Folder::between("final-stop", true, false);
    for i in 0..600 {
        write(&folder.from(&format!("d/f{i}")), &format!("new {i}"));
        write(&folder.to(&format!("d/f{i}")), &format!("old {i}"));
    }
    let before = (tree(&folder.from("")), tree(&folder.to("")));
    let mut user = final_user(&folder);
    user.actions.copy(vec![common::files::chosen(&folder.from("d"))], folder.to(""), true, &user.ctx);
    let mut question = loop {
        if let Some(ggb_app::jobs::Outcome::Asks(question)) = user.actions.outcome() {
            break question;
        }
    };
    question.set_final(true);
    while let Some(clash) = question.clash().cloned() {
        question.answer(replace(&clash).unwrap());
    }
    user.actions.answered(question, &user.ctx);
    // After the first batch has its names.
    let start = Instant::now();
    while fs::read_to_string(folder.to("d/f0")).ok().as_deref() != Some("new 0") {
        assert!(start.elapsed() < Duration::from_secs(60));
    }
    user.actions.stop();
    let report = user.wait(&mut common::files::never);
    assert_eq!((report.problems, report.done.len()), (Vec::new(), 0));
    assert_eq!((tree(&folder.from("")), tree(&folder.to(""))), before);
    user.check_clean(&folder);
}

/// "Do the same for the rest" for the trash is no answer for what would be deleted for good.
#[test]
#[cfg(windows)]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn the_same_for_the_rest() {
    let folder = Folder::new("final-rest");
    let literal = |path: PathBuf| format!(r"\\?\{}", path.display());
    let names = ["a", "b.", "c", "d."];
    let mut all = Vec::new();
    for name in names {
        fs::write(literal(folder.from(name)), "new").unwrap();
        fs::write(literal(folder.to(name)), "old").unwrap();
        all.push(ggb_app::trash::Chosen::new(folder.from(name), false, 3, None));
    }
    let user = &mut User::new(&folder);
    user.actions.copy(all, folder.to(""), false, &user.ctx);
    let mut question = loop {
        if let Some(ggb_app::jobs::Outcome::Asks(question)) = user.actions.outcome() {
            break question;
        }
    };
    let mut asked = Vec::new();
    while let Some(clash) = question.clash() {
        asked.push((clash.name.clone(), clash.is_final));
        let answer = if clash.is_final { Answer::Skip } else { Answer::Replace };
        question.tick = true;
        question.answer(answer);
    }
    assert_eq!(asked, [("a".into(), false), ("b.".into(), true)]);
    user.actions.answered(question, &user.ctx);
    assert_eq!(user.wait(&mut common::files::never).problems, Vec::<String>::new());
    let now = names.map(|name| fs::read_to_string(literal(folder.to(name))).unwrap());
    assert_eq!(now, ["new", "old", "new", "old"]);
    for name in ["b.", "d."] {
        fs::remove_file(literal(folder.from(name))).unwrap();
        fs::remove_file(literal(folder.to(name))).unwrap();
    }
}

/// Another program writes to the old ones while they wait to be deleted.
#[test]
#[cfg(windows)]
#[ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER"]
fn edited_while_waiting() {
    use std::io::Write;
    const COUNT: usize = 400;
    let folder = Folder::between("final-edited", true, false);
    for i in 0..COUNT {
        write(&folder.from(&format!("d/f{i}")), &format!("new {i}"));
        write(&folder.to(&format!("d/f{i}")), &format!("old {i}"));
    }
    let mut user = final_user(&folder);
    let is_over = AtomicBool::new(false);
    let (report, edited) = std::thread::scope(|scope| {
        let other = scope.spawn(|| {
            let mut edited = std::collections::HashSet::new();
            while !is_over.load(Ordering::Relaxed) {
                for entry in fs::read_dir(folder.to("d")).unwrap().flatten() {
                    let path = entry.path();
                    if edited.len() < 40 && path.extension().is_some_and(|ending| ending == "old") {
                        let Ok(text) = fs::read_to_string(&path) else { continue };
                        if text.contains("edited") {
                            continue;
                        }
                        // Only if it is still there.
                        let file = fs::OpenOptions::new().append(true).open(&path);
                        if file.is_ok_and(|mut file| file.write_all(b", edited").is_ok()) {
                            edited.insert(format!("{text}, edited"));
                        }
                    }
                }
            }
            edited
        });
        let report = user.start(&[folder.from("d")], &folder.to(""), true, replace);
        is_over.store(true, Ordering::Relaxed);
        (report, other.join().unwrap())
    });
    let to = tree(&folder.to(""));
    for i in 0..COUNT {
        assert_eq!(to[&format!("d/f{i}")], format!("new {i}"));
    }
    let kept: std::collections::HashSet<_> = to.values().filter(|text| text.starts_with("old")).cloned().collect();
    assert!(!edited.is_empty() && edited.is_subset(&kept), "{} edited, {} kept", edited.len(), kept.len());
    assert_eq!(report.problems.len(), kept.len());
    user.check_clean(&folder);
}

const COUNT: usize = 50;

fn new(i: usize) -> String {
    format!("new {i} ").repeat(1 + i * 5)
}

/// Not a test: replaces until it gets killed by the test below.
#[test]
#[ignore = "started by the test below"]
fn child() {
    let Ok(path) = std::env::var("GGB_CHILD_FOLDER") else { return };
    let way = std::env::var("GGB_CHILD_WAY").unwrap();
    let (_, from_other, is_move) = WAYS.into_iter().find(|one| one.0 == way).unwrap();
    let folder = Folder::at(path.into(), from_other, false);
    assert!(is_ours(&folder.0));
    let mut user = final_user(&folder);
    fs::write(folder.0.join("started"), "").unwrap();
    user.start(&[folder.from("d")], &folder.to(""), is_move, replace);
    // The test cleans up.
    std::mem::forget(folder);
}

/// Every file with a real name is complete. The old ones are there until the new ones are. Returns how many are set
/// aside, and how many are done.
fn check_all(folder: &Folder, is_move: bool) -> (usize, usize) {
    let (from, to) = (tree(&folder.from("")), tree(&folder.to("")));
    for i in 0..COUNT {
        let (name, new, old) = (format!("d/f{i}"), new(i), format!("old {i}"));
        assert!(from.get(&name).is_none_or(|text| *text == new));
        let there = to.get(&name);
        assert!(there.is_none_or(|text| *text == new || *text == old), "{name} isn't complete");
        let waits = |ending: &str, text: &String| to.iter().any(|(name, now)| name.ends_with(ending) && now == text);
        assert!(from.contains_key(&name) || (is_move && there == Some(&new)), "{name} is lost");
        assert!(there == Some(&old) || there == Some(&new) || waits(".old", &old), "the old {name} is lost");
    }
    let count = |what: &dyn Fn(&str, &str) -> bool| to.iter().filter(|(name, text)| what(name, text)).count();
    (count(&|name, _| name.ends_with(".old")), count(&|name, text| !name.contains(".ggb-") && text.starts_with("new")))
}

fn killed(way: &str) {
    const ROUNDS: u32 = 12;
    let (_, from_other, is_move) = WAYS.into_iter().find(|one| one.0 == way).unwrap();
    let folder = Folder::between(&format!("final-killed-{way}"), from_other, false);
    let lists = folder.0.join("lists");
    let (mut asides, mut arrived, mut back, mut both, mut whole) = (0, 0, 0, 0, Duration::ZERO);
    for round in 0..=ROUNDS {
        [folder.from(""), folder.to(""), lists.clone()].iter().for_each(|place| clear(place));
        for i in 0..COUNT {
            write(&folder.from(&format!("d/f{i}")), &new(i));
            write(&folder.to(&format!("d/f{i}")), &format!("old {i}"));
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
        if round % 3 == 1 {
            std::thread::sleep(whole * round / ROUNDS);
        } else if round > 0 {
            // Once the first old one is set aside, and a little later each time.
            let is_aside = || {
                let names = fs::read_dir(folder.to("d")).unwrap();
                names.flatten().any(|entry| entry.file_name().to_string_lossy().ends_with(".old"))
            };
            while child.try_wait().unwrap().is_none() && !is_aside() {}
            std::thread::sleep(Duration::from_micros(300) * (round - 2) * round);
        }
        if round > 0 {
            child.kill().unwrap();
        }
        child.wait().unwrap();
        whole = if round == 0 { start.elapsed() } else { whole };

        let (aside, done) = check_all(&folder, is_move);
        (asides, arrived) = (asides + aside, arrived + done);
        let left = unfinished::left(&lists);
        assert!(aside == 0 || left.len() == 1);
        let finish = round.is_multiple_of(2);
        let mut is_unsure = false;
        for left in left {
            let halfway = left.halfway().map(|one| (one.count, one.is_in_trash));
            assert_eq!(halfway, (aside > 0).then_some((aside, false)));
            let names: Vec<_> = aside_names(&folder);
            let gone: Vec<_> = (0..COUNT).filter(|i| !folder.from(&format!("d/f{i}")).exists()).collect();
            let problems = if finish { left.tidy() } else { left.bring_back() };
            for problem in problems {
                if problem.contains("The new one has moved completely") {
                    both += 1;
                    continue;
                }
                // The kill came right after making it.
                let path = PathBuf::from(problem.split_once(" is probably").expect(&problem).0);
                assert!(is_ours(&path) && fs::metadata(&path).unwrap().len() == 0);
                fs::remove_file(path).unwrap();
                is_unsure = true;
            }
            let to = tree(&folder.to(""));
            for i in names {
                let is_done = is_move && from_other && gone.contains(&i);
                back += usize::from(!finish && !is_done);
                let wanted = if finish || is_done { new(i) } else { format!("old {i}") };
                assert_eq!(to[&format!("d/f{i}")], wanted);
                assert!(finish || !is_done || to[&format!("d/f{i} (2)")] == format!("old {i}"));
                let is_there = folder.from(&format!("d/f{i}")).exists();
                assert!(is_there || (is_move && (finish || is_done)), "the new f{i} is lost");
            }
        }
        check_all(&folder, is_move);
        // The list stays for that one. Now that it is gone, nothing is left to say.
        for left in unfinished::left(&lists).into_iter().filter(|_| is_unsure) {
            assert!(left.tidy().is_empty());
        }
        assert!(!tree(&folder.to("")).keys().any(|name| name.contains(".ggb-")));
        // Killed before it wrote anything into its list.
        assert!(fs::read_dir(&lists).unwrap().all(|list| list.unwrap().metadata().unwrap().len() == 0));
    }
    println!(
        "{way}: {ROUNDS} kills within {whole:.0?}, {arrived} had arrived, {asides} set aside, {back} brought back, {both} times both kept"
    );
    assert!(arrived > COUNT && asides > 0 && back > 0);
}

/// The numbers of those that are set aside.
fn aside_names(folder: &Folder) -> Vec<usize> {
    let to = tree(&folder.to(""));
    let old = to.iter().filter(|(name, _)| name.ends_with(".old"));
    old.map(|(_, text)| text.strip_prefix("old ").unwrap().parse().unwrap()).collect()
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn killed_copy() {
    killed("copy");
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn killed_move() {
    killed("move");
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER and GGB_OTHER_FOLDER")]
fn killed_other() {
    killed("other");
}

/// Only where `GGB_NO_TRASH_DRIVE` is a folder on a drive that can't have a trash. Nothing is told beforehand here.
#[test]
#[ignore = "needs GGB_NO_TRASH_DRIVE"]
fn without_a_trash() {
    let drive = PathBuf::from(std::env::var("GGB_NO_TRASH_DRIVE").unwrap());
    let folder = Folder::new("final-drive");
    let there = |name: &str| drive.join(name);
    for (from, is_move) in [(folder.from("a"), false), (folder.from("b"), true), (there("in/c"), true)] {
        let name = from.file_name().unwrap().to_owned();
        write(&from, "new");
        write(&drive.join(&name), "old");
        let mut user = User::new(&folder);
        let report = user.start(std::slice::from_ref(&from), &drive, is_move, |clash| {
            assert!(clash.is_final);
            Some(Answer::Replace)
        });
        assert_eq!(report.problems, Vec::<String>::new());
        assert_eq!((fs::read_to_string(drive.join(&name)).unwrap().as_str(), from.exists()), ("new", !is_move));
        assert!(!has_temporary(&drive) && fs::read_dir(&user.lists).unwrap().count() == 0);
    }
}

fn has_temporary(folder: &Path) -> bool {
    fs::read_dir(folder).unwrap().any(|entry| entry.unwrap().file_name().to_string_lossy().starts_with(".ggb-"))
}
