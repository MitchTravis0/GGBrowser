//! Deleting duplicates: whatever happens meanwhile, one copy of each stays. Uses the real trash, only with files in
//! folders that the tests create, and removes them from it afterwards.

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use common::files::{Folder, User, tree_names, write};
use common::trashed;
use ggb_app::jobs::{Outcome, Report};
use ggb_app::search::Source;
use ggb_app::twins::guard::Guard;
use ggb_app::twins::{Finder, Group, Known, Wish};
use ggb_app::unfinished;

/// The groups in this folder, by their files.
fn find(place: &Path) -> Vec<Group> {
    let wish = Wish { place: Some(place.into()), smallest: 1, with_system: true };
    let finder = Finder::start(wish, Source::File("nowhere".into()), Known::default(), || {});
    let start = Instant::now();
    while !finder.progress().is_finished {
        assert!(start.elapsed() < Duration::from_secs(60));
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut found = finder.take();
    found.sort_by(|a, b| a.files[0].path.cmp(&b.files[0].path));
    // The tests' folder may be in one that counts as a program's.
    found.iter_mut().flat_map(|group| &mut group.files).for_each(|file| file.is_system = false);
    found
}

/// Two copies of each, in `to/stay` and `to/go`.
fn make(folder: &Folder, count: usize) {
    for at in 0..count {
        for place in ["stay", "go"] {
            write(&folder.to(&format!("{place}/{at:04}")), &text(at));
        }
    }
}

fn text(at: usize) -> String {
    format!("{at} ").repeat(1 + at % 9 * 4000)
}

fn go(group: &Group) -> Vec<bool> {
    group.files.iter().map(|file| file.path.components().any(|part| part.as_os_str() == "go")).collect()
}

fn delete(user: &mut User, groups: &[Group], ticks: impl Fn(&Group) -> Vec<bool>, for_good: bool) -> Report {
    let (guard, chosen) = Guard::new(groups.iter().map(|group| (group, ticks(group))), for_good);
    if chosen.is_empty() {
        return Report::default();
    }
    user.actions.delete_twins(guard, chosen, for_good, &user.ctx);
    match wait(user) {
        Outcome::Trashed(report) | Outcome::Deleted(report) => report,
        Outcome::AsksToDelete(question) => {
            assert!(for_good);
            user.actions.delete(question, &user.ctx);
            let Outcome::Deleted(report) = wait(user) else { panic!("something else") };
            report
        }
        _ => panic!("something else"),
    }
}

fn wait(user: &mut User) -> Outcome {
    let start = Instant::now();
    loop {
        if let Some(outcome) = user.actions.outcome() {
            return outcome;
        }
        assert!(start.elapsed() < Duration::from_secs(100));
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn check_clean(folder: &Folder) {
    let left = unfinished::left(&folder.0.join("lists"));
    assert!(left.is_empty());
    assert!(!tree_names(&folder.0).iter().any(|name| name.contains(".ggb-")));
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn the_ticked_ones_go_and_come_back() {
    for for_good in [false, true] {
        let folder = Folder::new("twins-delete");
        make(&folder, 12);
        let mut user = User::new(&folder);
        let groups = find(&folder.to(""));
        assert_eq!(groups.len(), 12);
        let report = delete(&mut user, &groups, go, for_good);
        assert_eq!((report.done.len(), report.problems), (12, vec![]));
        assert_eq!(fs::read_dir(folder.to("go")).unwrap().count(), 0);
        for at in 0..12 {
            assert_eq!(fs::read_to_string(folder.to(&format!("stay/{at:04}"))).unwrap(), text(at));
        }
        assert_eq!(trashed(&folder.0).len(), if for_good { 0 } else { 12 });
        check_clean(&folder);
        if !for_good {
            user.actions.undo(&user.ctx);
            let Outcome::Restored(report) = wait(&mut user) else { panic!("something else") };
            assert_eq!((report.done.len(), report.problems.len()), (12, 0));
            assert_eq!(find(&folder.to("")).len(), 12);
        }
    }
}

#[test]
fn never_all_of_them() {
    let folder = Folder::new("twins-all");
    make(&folder, 3);
    let mut groups = find(&folder.to(""));
    let all = |group: &Group| vec![true; group.files.len()];
    let chosen = |groups: &[Group], ticks: &dyn Fn(&Group) -> Vec<bool>| {
        Guard::new(groups.iter().map(|group| (group, ticks(group))), false).1.len()
    };
    assert_eq!(chosen(&groups, &all), 0);
    assert_eq!(chosen(&groups, &go), 3);
    // A program's copy doesn't count as the one that stays, and never goes.
    for file in groups.iter_mut().flat_map(|group| &mut group.files) {
        file.is_system = file.path.components().any(|part| part.as_os_str() == "stay");
    }
    assert_eq!(chosen(&groups, &all) + chosen(&groups, &go), 0);
}

/// What may have happened between finding and deleting.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn nothing_goes_if_the_other_copy_changed() {
    for for_good in [false, true] {
        let folder = Folder::new("twins-changed");
        make(&folder, 10);
        let groups = find(&folder.to(""));
        let stay = |at: usize| folder.to(&format!("stay/{at:04}"));
        let gone = |at: usize| folder.to(&format!("go/{at:04}"));
        // Later writes must get another date.
        std::thread::sleep(Duration::from_millis(30));
        fs::remove_file(stay(0)).unwrap();
        fs::write(stay(1), text(1).replace('1', "2")).unwrap();
        fs::remove_file(stay(2)).unwrap();
        fs::write(stay(2), "another file with the same name").unwrap();
        // A link to the one that is to go.
        fs::remove_file(stay(3)).unwrap();
        fs::hard_link(gone(3), stay(3)).unwrap();
        fs::write(gone(4), text(4).replace('4', "5")).unwrap();
        fs::remove_file(gone(5)).unwrap();
        fs::rename(stay(6), folder.to("stay/renamed")).unwrap();
        #[cfg(windows)]
        let writer = fs::File::options().append(true).open(stay(7)).unwrap();
        // Same size and date, but other content. Only reading again can tell.
        let date = fs::metadata(stay(8)).unwrap().modified().unwrap();
        fs::write(stay(8), text(8).replace('8', "9")).unwrap();
        fs::File::options().write(true).open(stay(8)).unwrap().set_modified(date).unwrap();

        let report = delete(&mut User::new(&folder), &groups, go, for_good);
        let stays: BTreeSet<_> = (0..10).filter(|at| gone(*at).exists()).collect();
        let mut expected = BTreeSet::from([0, 1, 2, 3, 4, 6]);
        expected.extend(cfg!(windows).then_some(7));
        expected.extend(for_good.then_some(8));
        assert_eq!(stays, expected, "{:?}", report.problems);
        assert_eq!(report.done.len(), 9 - expected.len());
        assert_eq!(report.problems.len(), expected.len() + 1, "{:?}", report.problems);
        assert_eq!(fs::read_to_string(gone(4)).unwrap(), text(4).replace('4', "5"));
        #[cfg(windows)]
        drop(writer);
        check_clean(&folder);
    }
}

/// The search never shows these as two copies, but deleting doesn't rely on it.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn one_file_under_two_names() {
    for for_good in [false, true] {
        let folder = Folder::new("twins-names");
        make(&folder, 1);
        let mut groups = find(&folder.to(""));
        let (stay, gone) = (folder.to("stay/0000"), folder.to("go/0000"));
        fs::remove_file(&gone).unwrap();
        fs::hard_link(&stay, &gone).unwrap();
        let state = groups[0].files.iter().find(|file| file.path == stay).unwrap().state.clone();
        groups[0].files.iter_mut().for_each(|file| file.state = state.clone());
        let report = delete(&mut User::new(&folder), &groups, go, for_good);
        assert!(report.done.is_empty() && report.problems[0].contains("same file"), "{:?}", report.problems);
        assert!(stay.exists() && gone.exists());
        check_clean(&folder);
    }
}

/// Another program goes for the copies that stay, while the others are being deleted.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn another_program_at_the_worst_moments() {
    let folder = Folder::new("twins-race");
    const COUNT: usize = 150;
    make(&folder, COUNT);
    let groups = find(&folder.to(""));
    assert_eq!(groups.len(), COUNT);
    let is_over = AtomicBool::new(false);
    let (report, must_be_there) = std::thread::scope(|scope| {
        let enemy = scope.spawn(|| {
            let mut must_be_there = Vec::new();
            let mut left: Vec<usize> = (0..COUNT).filter(|at| at % 2 == 0).collect();
            while !is_over.load(Ordering::Relaxed) {
                // The one that has its turn soon, or right now.
                let first = (0..COUNT)
                    .filter(|at| !must_be_there.contains(at))
                    .find(|at| folder.to(&format!("go/{at:04}")).exists())
                    .unwrap_or(COUNT);
                left.retain(|&at| at + 1 >= first);
                for at in left.clone().into_iter().filter(|&at| at <= first + at % 7) {
                    let stay = folder.to(&format!("stay/{at:04}"));
                    let is_done = match at / 2 % 4 {
                        0 => fs::write(&stay, "x").is_ok(),
                        1 => fs::remove_file(&stay).is_ok(),
                        2 => fs::rename(&stay, stay.with_extension("away")).is_ok(),
                        _ => {
                            let new = stay.with_extension("new");
                            fs::write(&new, "x").unwrap();
                            fs::rename(&new, &stay).is_ok()
                        }
                    };
                    if is_done {
                        left.retain(|&one| one != at);
                        // From now on, this must not go any more.
                        if folder.to(&format!("go/{at:04}")).exists() {
                            must_be_there.push(at);
                        }
                    }
                }
            }
            must_be_there
        });
        let report = delete(&mut User::new(&folder), &groups, go, false);
        is_over.store(true, Ordering::Relaxed);
        (report, enemy.join().unwrap())
    });
    println!("{} went, {} were saved", report.done.len(), must_be_there.len());
    for &at in &must_be_there {
        let file = folder.to(&format!("go/{at:04}"));
        assert_eq!(fs::read_to_string(&file).ok(), Some(text(at)), "{at} is gone");
    }
    assert!(must_be_there.len() > 5 && report.done.len() >= COUNT / 2);
    for at in (1..COUNT).step_by(2) {
        assert_eq!(fs::read_to_string(folder.to(&format!("stay/{at:04}"))).unwrap(), text(at));
    }
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn only_one_window_at_a_time() {
    let folder = Folder::new("twins-two");
    make(&folder, 2);
    let groups = find(&folder.to(""));
    let (mut one, mut two) = (User::new(&folder), User::new(&folder));
    let (guard, chosen) = Guard::new(groups.iter().map(|group| (group, go(group))), true);
    one.actions.delete_twins(guard, chosen, true, &one.ctx);
    let Outcome::AsksToDelete(question) = wait(&mut one) else { panic!("something else") };
    let lines = question.lines().join(" ");
    assert!(lines.contains("2 different files") && lines.contains("can't be undone"), "{lines}");
    // The other one would delete just the others.
    let opposite = |group: &Group| go(group).into_iter().map(|goes| !goes).collect();
    let report = delete(&mut two, &groups, opposite, false);
    assert!(report.done.is_empty() && report.problems[0].contains("another window"), "{:?}", report.problems);
    one.actions.keep(question);
    assert_eq!(find(&folder.to("")).len(), 2);
    // After the first is done, its answer is out of date for the other.
    assert_eq!(delete(&mut one, &groups, go, false).done.len(), 2);
    let report = delete(&mut two, &groups, opposite, false);
    assert_eq!((report.done.len(), report.problems.len()), (0, 2));
    assert_eq!(fs::read_dir(folder.to("stay")).unwrap().count(), 2);
}

#[test]
#[ignore = "only for the next test"]
fn child() {
    let Ok(folder) = std::env::var("GGB_CHILD_FOLDER") else { return };
    let folder = Folder::at(folder.into(), false, false);
    let for_good = std::env::var_os("GGB_CHILD_FINAL").is_some();
    let groups = find(&folder.to(""));
    fs::write(folder.0.join("started"), "").unwrap();
    delete(&mut User::new(&folder), &groups, go, for_good);
    // The test cleans up.
    std::mem::forget(folder);
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn killed() {
    const COUNT: usize = 60;
    let mut halfway = 0;
    for round in 0..16u64 {
        let for_good = round % 2 == 1;
        let folder = Folder::new("twins-killed");
        make(&folder, COUNT);
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "child", "--ignored"]).env("GGB_CHILD_FOLDER", &folder.0).stdout(Stdio::null());
        if for_good {
            command.env("GGB_CHILD_FINAL", "1");
        }
        let mut child = command.spawn().unwrap();
        let start = Instant::now();
        while !folder.0.join("started").exists() {
            assert!(start.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(1));
        }
        // Not after some time, because how fast it is depends on the drive.
        let goal = COUNT - (round as usize / 2) * 7;
        while fs::read_dir(folder.to("go")).unwrap().count() > goal {
            assert!(start.elapsed() < Duration::from_secs(60));
        }
        child.kill().unwrap();
        child.wait().unwrap();

        for left in unfinished::left(&folder.0.join("lists")) {
            let problems = left.tidy();
            assert!(problems.is_empty(), "{problems:?}");
        }
        check_clean(&folder);
        let in_trash: Vec<PathBuf> = trashed(&folder.0).into_iter().map(PathBuf::from).collect();
        let mut there = 0;
        for at in 0..COUNT {
            assert_eq!(fs::read_to_string(folder.to(&format!("stay/{at:04}"))).unwrap(), text(at));
            match fs::read_to_string(folder.to(&format!("go/{at:04}"))) {
                Ok(content) => {
                    assert_eq!(content, text(at));
                    there += 1;
                }
                Err(_) => assert!(for_good || !in_trash.is_empty()),
            }
        }
        if !for_good {
            assert!(in_trash.len() + there >= COUNT, "{} in the trash, {there} in place", in_trash.len());
        }
        halfway += usize::from(there > 0 && there < COUNT);
    }
    println!("{halfway} kills in the middle");
    assert!(halfway > 3);
}
