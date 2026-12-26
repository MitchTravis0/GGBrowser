//! Moves harmless files to the real trash and back, and removes them from it for good afterwards.
//!
//! On Windows only when `GGB_BROWSE_FOLDER` says on which drive, because a full Recycle Bin drops its oldest things:
//! `GGB_BROWSE_FOLDER=G:\folder cargo test -p ggb-app --test trash -- --ignored --test-threads 1`

mod common;

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use eframe::egui;
use ggb_app::actions::Problem;
use ggb_app::jobs::{Actions, Outcome, Report};
use ggb_app::trash::{self, Chosen, Trashed};
use ggb_app::unfinished;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let base = match std::env::var("GGB_BROWSE_FOLDER") {
            Ok(base) => base,
            Err(_) if cfg!(windows) => panic!("set GGB_BROWSE_FOLDER to a folder on a drive whose bin may be used"),
            Err(_) => env!("CARGO_TARGET_TMPDIR").into(),
        };
        let path = std::path::absolute(base).unwrap().join(format!("target-trash-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> PathBuf {
        let path: PathBuf = self.0.join(name).components().collect();
        fs::write(&path, format!("ggb test {name}")).unwrap();
        path
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> =
            fs::read_dir(&self.0).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        common::purge_all(&self.0);
        let _ = fs::remove_dir_all(literal(&self.0));
    }
}

fn literal(path: &Path) -> PathBuf {
    if cfg!(windows) {
        format!(r"\\?\{}", path.components().collect::<PathBuf>().display()).into()
    } else {
        path.into()
    }
}

fn chosen(path: &Path) -> Chosen {
    let data = fs::symlink_metadata(literal(path)).unwrap();
    let modified = data.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    Chosen::new(path.into(), data.is_dir(), data.len(), Some(modified))
}

fn seen_size(path: &Path) -> u64 {
    fs::metadata(path).unwrap().len()
}

fn go(path: &Path) -> Result<Trashed, Problem> {
    trash::trash(&trash::plan(&chosen(path), &trash::hold_name(0))?)
}

/// Removes one of our things from the trash for good.
fn purge(done: &Trashed) {
    let place = done.at.to_str().unwrap().to_lowercase();
    assert!(place.contains(if cfg!(windows) { r"\$recycle.bin\" } else { "trash" }), "{place}");
    let at = literal(&done.at);
    let data = fs::symlink_metadata(&at).unwrap();
    if data.is_dir() {
        fs::remove_dir_all(&at).unwrap();
    } else if fs::remove_file(&at).is_err() {
        fs::remove_dir(&at).unwrap();
    }
    fs::remove_file(&done.info).unwrap();
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn there_and_back() {
    let folder = Folder::new("simple");
    fs::create_dir_all(folder.0.join("folder/deep")).unwrap();
    folder.file("folder/deep/inside");
    let locked = folder.file("read-only.txt");
    let mut rights = fs::metadata(&locked).unwrap().permissions();
    rights.set_readonly(true);
    fs::set_permissions(&locked, rights).unwrap();
    fs::create_dir(folder.0.join("empty")).unwrap();
    fs::create_dir(folder.0.join("page_files")).unwrap();
    folder.file("page_files/picture");
    let mut all = vec![locked, folder.0.join("folder"), folder.0.join("empty")];
    all.extend(
        ["plain.txt", "ä 日本 100% & (1).txt", "no ending", ".hidden", "page.htm"].map(|name| folder.file(name)),
    );
    let link = folder.0.join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(folder.0.join("page_files"), &link).unwrap();
    #[cfg(windows)]
    {
        fs::create_dir(folder.0.join("target")).unwrap();
        let mut command = std::process::Command::new("cmd");
        let done = command.args(["/c", "mklink", "/J"]).arg(&link).arg(folder.0.join("target")).output().unwrap();
        assert!(done.status.success());
    }
    all.push(link);
    #[cfg(windows)]
    for (name, how) in [
        ("plain.txt", vec!["/inheritance:r", "/grant:r", "*S-1-5-32-545:F"]),
        ("folder\\deep", vec!["/grant", "*S-1-1-0:(OI)(CI)R"]),
        ("empty", vec!["/inheritance:d"]),
    ] {
        assert!(
            std::process::Command::new("icacls").arg(folder.0.join(name)).args(how).output().unwrap().status.success()
        );
    }
    let before = folder.names();
    let rights = || {
        #[cfg(windows)]
        return std::process::Command::new("icacls").arg(&folder.0).args(["/t"]).output().unwrap().stdout;
        #[cfg(unix)]
        return std::process::Command::new("ls").arg("-lR").arg(&folder.0).output().unwrap().stdout;
    };
    let rights_before = rights();

    let start = Instant::now();
    let done: Vec<_> =
        all.iter().map(|path| go(path).unwrap_or_else(|problem| panic!("{path:?}: {problem:?}"))).collect();
    println!("{} things in {:.0?}", done.len(), start.elapsed());
    for one in &done {
        assert!(fs::symlink_metadata(&one.from).is_err() && one.info.exists());
        assert!(fs::symlink_metadata(&one.at).is_ok());
    }
    // Only what wasn't chosen, without any temporary names.
    let left = if cfg!(windows) { vec!["page_files", "target"] } else { vec!["page_files"] };
    assert_eq!(folder.names(), left);
    for one in &done {
        assert!(trash::restore(one).unwrap());
        assert!(fs::symlink_metadata(&one.at).is_err() && !one.info.exists());
    }
    assert_eq!(folder.names(), before);
    let (before, after) =
        (String::from_utf8_lossy(&rights_before).into_owned(), String::from_utf8_lossy(&rights()).into_owned());
    for (before, after) in before.lines().zip(after.lines()).filter(|(before, after)| before != after) {
        println!("rights before: {before}\nrights after:  {after}");
    }
    assert_eq!(before, after);
    for name in ["plain.txt", "folder/deep/inside"] {
        assert_eq!(fs::read_to_string(folder.0.join(name)).unwrap(), format!("ggb test {name}"));
    }
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn undo_is_careful() {
    let folder = Folder::new("undo");
    for name in ["one", "two"] {
        fs::create_dir(folder.0.join(name)).unwrap();
    }
    // Two with the same name.
    let paths = [folder.file("one/same.txt"), folder.file("two/same.txt")];
    let done = paths.each_ref().map(|path| go(path).unwrap());
    assert_ne!(done[0].at, done[1].at);

    fs::write(&paths[0], "new").unwrap();
    assert!(matches!(trash::restore(&done[0]), Err(Problem::Taken)));
    assert_eq!(fs::read_to_string(&paths[0]).unwrap(), "new");
    fs::remove_file(&paths[0]).unwrap();
    fs::remove_dir(folder.0.join("one")).unwrap();
    assert!(matches!(trash::restore(&done[0]), Err(Problem::NoPlace)));
    fs::create_dir(folder.0.join("one")).unwrap();
    trash::restore(&done[0]).unwrap();
    assert_eq!(fs::read_to_string(&paths[0]).unwrap(), "ggb test one/same.txt");
    // Emptied meanwhile.
    purge(&done[1]);
    assert!(matches!(trash::restore(&done[1]), Err(Problem::Emptied)));
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn only_what_the_list_showed() {
    let folder = Folder::new("seen");
    let a = folder.file("a");
    let seen = chosen(&a);
    fs::write(&a, "longer than before, by another program").unwrap();
    assert!(matches!(trash::plan(&seen, "x"), Err(Problem::Changed)));
    let older = Chosen::new(a.clone(), false, seen_size(&a), Some(1));
    assert!(matches!(trash::plan(&older, "x"), Err(Problem::Changed)));
    // Replaced between the check and the deed.
    let plan = trash::plan(&chosen(&a), &trash::hold_name(1)).unwrap();
    fs::rename(&a, folder.0.join("away")).unwrap();
    assert!(matches!(trash::trash(&plan), Err(Problem::Gone)));
    fs::create_dir(&a).unwrap();
    assert!(trash::trash(&plan).is_err());
    assert!(matches!(trash::plan(&seen, "x"), Err(Problem::Replaced)));
    fs::remove_dir(&a).unwrap();
    folder.file("a");
    assert!(matches!(trash::trash(&plan), Err(Problem::Replaced)));
    assert_eq!(folder.names(), ["a", "away"]);
}

/// What Windows would delete for good stays where it is.
#[cfg(windows)]
#[test]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn never_deletes_for_good() {
    use std::os::windows::fs::OpenOptionsExt;

    let folder = Folder::new("refuse");
    // Only if there is nothing of the user's that could be pushed out.
    let small = go(&folder.file("small")).unwrap();
    let bin = small.at.parent().unwrap().to_owned();
    purge(&small);
    let others =
        fs::read_dir(&bin).unwrap().filter(|entry| entry.as_ref().unwrap().file_name() != "desktop.ini").count();
    assert_eq!(others, 0, "the bin of this drive isn't empty");

    // Larger than the bin, but without using space.
    let large = |name: &str| {
        let path = folder.file(name);
        let done = std::process::Command::new("fsutil").args(["sparse", "setflag"]).arg(&path).output().unwrap();
        assert!(done.status.success());
        fs::File::options().write(true).open(&path).unwrap().set_len(900_000_000_000).unwrap();
        path
    };
    let refused = |path: &Path| {
        let result = go(path);
        assert!(matches!(result, Err(Problem::NoTrash)), "{path:?}: {result:?}");
        assert!(fs::symlink_metadata(literal(path)).is_ok(), "{path:?} is gone");
    };
    let big = large("big");
    refused(&big);
    assert_eq!(fs::metadata(&big).unwrap().len(), 900_000_000_000);
    fs::create_dir(folder.0.join("with big")).unwrap();
    folder.file("with big/a small one");
    large("with big/big");
    refused(&folder.0.join("with big"));
    assert_eq!(fs::read_dir(folder.0.join("with big")).unwrap().count(), 2);

    // Too deep, itself or what is in it.
    let long = "x".repeat(200);
    let deep = folder.0.join("deep").join(&long).join(&long);
    fs::create_dir_all(literal(&deep)).unwrap();
    fs::write(literal(&deep.join("file")), "x").unwrap();
    refused(&deep.join("file"));
    refused(&folder.0.join("deep"));
    assert!(literal(&deep.join("file")).exists());

    // A name that Windows would take for another one's.
    folder.file("dot");
    fs::write(literal(&folder.0.join("dot.")), "x").unwrap();
    refused(&folder.0.join("dot."));

    // A network drive.
    let net = PathBuf::from(r"\\wsl.localhost\Ubuntu\tmp").join(format!("ggb-trash-{}", std::process::id()));
    if fs::write(&net, "x").is_ok() {
        let result =
            trash::plan(&Chosen::new(net.clone(), false, 1, None), ".hold").and_then(|plan| trash::trash(&plan));
        assert!(result.is_err() && net.exists(), "{result:?}");
        println!("network drive: {result:?}");
        fs::remove_file(&net).unwrap();
    }

    let used = folder.file("used");
    let open = fs::File::options().read(true).share_mode(3).open(&used).unwrap();
    let result = go(&used);
    assert!(matches!(result, Err(Problem::InUse)), "{result:?}");
    drop(open);
    assert_eq!(folder.names(), ["big", "deep", "dot", "dot.", "used", "with big"]);
}

#[cfg(unix)]
#[test]
fn linux_notes_and_other_drives() {
    let folder = Folder::new("notes");
    let done = go(&folder.file("a b%ä")).unwrap();
    let note = fs::read_to_string(&done.info).unwrap();
    println!("{note}");
    assert!(note.starts_with("[Trash Info]\nPath=/") && note.contains("/a%20b%25%C3%A4\nDeletionDate=20"));
    trash::restore(&done).unwrap();

    // Another drive, if there is one.
    use std::os::unix::fs::MetadataExt;
    let other = Path::new("/dev/shm");
    if fs::metadata(other).is_ok_and(|other| other.dev() != fs::metadata(&folder.0).unwrap().dev()) {
        let file = other.join(format!("ggb-trash-{}", std::process::id()));
        fs::write(&file, "x").unwrap();
        let done = go(&file).unwrap();
        assert!(done.at.to_str().unwrap().starts_with("/dev/shm/.Trash-"), "{done:?}");
        assert!(fs::read_to_string(&done.info).unwrap().contains("Path=ggb-trash-"));
        trash::restore(&done).unwrap();
        let bin = done.at.parent().unwrap().parent().unwrap();
        fs::remove_file(&file).unwrap();
        for empty in ["files", "info", ""] {
            fs::remove_dir(bin.join(empty)).unwrap();
        }
    }
}

/// Random deletes and undos, compared with a simple list of what should be there.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn random() {
    let folder = Folder::new("random");
    let mut here: BTreeMap<String, String> = BTreeMap::new();
    let mut done: Vec<(Trashed, String, String)> = Vec::new();
    let mut seed = 11u64;
    let mut next = |below: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % below
    };
    let mut counts = [0; 4];
    for step in 0..900 {
        let name = format!("n{}", next(8));
        let path = folder.0.join(&name);
        match next(3) {
            0 if !here.contains_key(&name) => {
                fs::write(&path, format!("ggb test {step}")).unwrap();
                here.insert(name, format!("ggb test {step}"));
                counts[0] += 1;
            }
            1 if here.contains_key(&name) => {
                done.push((go(&path).unwrap(), name.clone(), here.remove(&name).unwrap()));
                counts[1] += 1;
            }
            2 if !done.is_empty() => {
                let (one, name, content) = done.pop().unwrap();
                if let Entry::Vacant(place) = here.entry(name) {
                    trash::restore(&one).unwrap();
                    place.insert(content);
                    counts[3] += 1;
                } else {
                    assert!(matches!(trash::restore(&one), Err(Problem::Taken)));
                    purge(&one);
                    counts[2] += 1;
                }
            }
            _ => {}
        }
        if step % 20 == 0 {
            let real: BTreeMap<_, _> = folder
                .names()
                .into_iter()
                .map(|name| (name.clone(), fs::read_to_string(folder.0.join(name)).unwrap()))
                .collect();
            assert_eq!(real, here);
        }
    }
    done.iter().for_each(|(one, ..)| purge(one));
    println!("made, deleted, refused, undone: {counts:?}");
    assert!(counts.iter().all(|count| *count > 20));
}

fn wait(actions: &mut Actions) -> Report {
    let start = Instant::now();
    loop {
        match actions.outcome() {
            Some(Outcome::Trashed(report) | Outcome::Restored(report)) => return report,
            Some(_) => panic!("something else"),
            None => assert!(start.elapsed() < Duration::from_secs(60)),
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn many_at_once() {
    let folder = Folder::new("many");
    let lists = folder.0.join("lists");
    fs::create_dir(folder.0.join("sub")).unwrap();
    let mut paths: Vec<_> = (0..200).map(|i| folder.file(&format!("f{i}"))).collect();
    paths.push(folder.0.join("sub"));
    // Goes along with its folder.
    paths.push(folder.file("sub/inside"));
    let all: Vec<_> = paths.iter().map(|path| chosen(path)).collect();
    fs::remove_file(&paths[7]).unwrap();
    let (mut actions, ctx) = (Actions::new(Some(lists.clone())), egui::Context::default());
    let start = Instant::now();
    actions.trash(all, &ctx);
    let report = wait(&mut actions);
    println!("{} deleted in {:.0?}", report.done.len(), start.elapsed());
    assert_eq!((report.done.len(), report.left), (200, 0));
    assert_eq!(report.problems, ["“f7” doesn't exist any more."]);
    assert!(unfinished::left(&lists).is_empty());
    assert_eq!(folder.names().iter().filter(|name| *name != "lists").count(), 0);
    // Stopped, and then the rest.
    let start = Instant::now();
    actions.undo(&ctx);
    actions.stop();
    let first = wait(&mut actions);
    assert_eq!(first.done.len() + first.left, 200);
    if first.left > 0 {
        actions.undo(&ctx);
        assert_eq!(wait(&mut actions).done.len(), first.left);
    }
    println!("stopped with {} left, brought back in {:.0?}", first.left, start.elapsed());
    assert!(actions.next_undo().is_none());
    assert_eq!(fs::read_to_string(folder.0.join("sub/inside")).unwrap(), "ggb test sub/inside");
    assert_eq!(folder.names().iter().filter(|name| *name != "lists").count(), 200);
}

/// Not a test: deletes the files in a folder until it gets killed by the test below.
#[test]
#[ignore = "started by the test below"]
fn child() {
    let Ok(folder) = std::env::var("GGB_CHILD_FOLDER") else { return };
    let folder = PathBuf::from(folder);
    let all = fs::read_dir(folder.join("files")).unwrap().map(|entry| chosen(&entry.unwrap().path())).collect();
    let (mut actions, ctx) = (Actions::new(Some(folder.join("lists"))), egui::Context::default());
    actions.trash(all, &ctx);
    fs::write(folder.join("started"), "").unwrap();
    wait(&mut actions);
}

/// Kills the program again and again while it deletes. Each file has to be in its place or in the trash.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn killed() {
    let folder = Folder::new("killed");
    let bin = go(&folder.file("probe")).unwrap();
    purge(&bin);
    let bin = bin.at.parent().unwrap().to_owned();
    let names =
        |bin: &Path| -> Vec<PathBuf> { fs::read_dir(bin).unwrap().map(|entry| entry.unwrap().path()).collect() };
    let notes = if cfg!(windows) { bin.clone() } else { bin.with_file_name("info") };
    let before = names(&notes);
    let files = folder.0.join("files");
    fs::create_dir(&files).unwrap();
    let token = format!("ggb killed {}", std::process::id());
    const COUNT: usize = 60;
    let (mut leftovers, mut deleted, mut early) = (0, 0, 0);
    let rounds = 40;
    for round in 0..rounds {
        for i in 0..COUNT {
            fs::write(files.join(format!("f{i}")), format!("{token} {i}")).unwrap();
        }
        let _ = fs::remove_file(folder.0.join("started"));
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "child", "--ignored"])
            .env("GGB_CHILD_FOLDER", &folder.0)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        while !folder.0.join("started").exists() {
            std::thread::sleep(Duration::from_millis(1));
        }
        // Another moment each time.
        std::thread::sleep(Duration::from_micros(if cfg!(windows) { 9700 } else { 400 } * round as u64));
        child.kill().unwrap();
        child.wait().unwrap();

        // Which files still exist somewhere.
        let mut found = [false; COUNT];
        let mut mark = |path: &Path| {
            let text = fs::read_to_string(path).unwrap_or_default();
            let number = text.strip_prefix(&token).and_then(|rest| rest.trim().parse::<usize>().ok());
            if let Some(number) = number {
                found[number] = true;
            }
            number.is_some()
        };
        let mut holds = 0;
        for entry in fs::read_dir(&files).unwrap() {
            let path = entry.unwrap().path();
            assert!(mark(&path));
            holds += usize::from(path.extension().is_some_and(|x| x == "hold"));
        }
        let mut ours = Vec::new();
        for entry in fs::read_dir(&bin).unwrap() {
            let path = entry.unwrap().path();
            if !path.file_name().unwrap().to_string_lossy().starts_with("$I") && mark(&path) {
                ours.push(path);
            }
        }
        assert!(found.iter().all(|found| *found), "a file is lost");

        let left = unfinished::left(&folder.0.join("lists"));
        assert!(holds <= 1 && (holds == 0 || left.len() == 1), "{holds} temporary names, {} lists", left.len());
        for left in left {
            assert_eq!(left.finished, ours.len());
            assert!(left.tidy().is_empty());
        }
        assert!(unfinished::left(&folder.0.join("lists")).is_empty());
        let here = fs::read_dir(&files).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap());
        let here: Vec<_> = here.collect();
        assert!(here.iter().all(|name| name.starts_with('f')), "{here:?}");
        assert_eq!(here.len() + ours.len(), COUNT);
        (leftovers, deleted, early) = (leftovers + holds, deleted + ours.len(), early + usize::from(ours.is_empty()));
        for path in ours {
            fs::remove_file(&path).unwrap();
            let name = path.file_name().unwrap().to_str().unwrap();
            let info = if cfg!(windows) {
                path.with_file_name(name.replacen("$R", "$I", 1))
            } else {
                bin.with_file_name("info").join(format!("{name}.trashinfo"))
            };
            fs::remove_file(info).unwrap();
        }
    }
    // The program was killed while writing these notes, so they don't say yet whose they are. Nobody else uses this bin now.
    for note in names(&notes).iter().filter(|path| !before.contains(path)) {
        if fs::metadata(note).unwrap().len() <= 28 {
            fs::remove_file(note).unwrap();
        }
    }
    println!("{rounds} kills, {deleted} deleted before, {early} before the first, {leftovers} temporary names tidied");
    assert!(deleted > 0 && early < rounds);
}

/// Windows deleted the file for good and then the program was killed. The second name is all that is left.
#[cfg(windows)]
#[test]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn tidying_saves_the_last_copy() {
    let folder = Folder::new("tidy");
    let lists = folder.0.join("lists");
    let names = ["only copy", "in place", "place taken", "replaced"];
    let plans = names.map(|name| {
        let path = folder.file(name);
        let hold = folder.0.join(format!("{name}.hold"));
        let plan = trash::plan(&chosen(&path), hold.file_name().unwrap().to_str().unwrap()).unwrap();
        fs::hard_link(&path, &hold).unwrap();
        plan
    });
    drop(unfinished::List::write(&lists, &plans).unwrap());
    fs::remove_file(folder.0.join("only copy")).unwrap();
    fs::remove_file(folder.0.join("place taken")).unwrap();
    fs::write(folder.0.join("place taken"), "another").unwrap();
    fs::remove_file(folder.0.join("replaced.hold")).unwrap();
    fs::write(folder.0.join("replaced.hold"), "the user's own").unwrap();

    let left = unfinished::left(&lists).pop().unwrap();
    let problems = left.tidy();
    println!("{problems:#?}");
    assert_eq!(problems.len(), 2);
    let read = |name: &str| fs::read_to_string(folder.0.join(name)).ok();
    assert_eq!(read("only copy").as_deref(), Some("ggb test only copy"));
    assert_eq!((read("only copy.hold"), read("in place.hold")), (None, None));
    assert!(read("in place").is_some());
    // Nothing is overwritten or lost, and it is offered again.
    assert_eq!(read("place taken").as_deref(), Some("another"));
    assert_eq!(read("place taken.hold").as_deref(), Some("ggb test place taken"));
    assert_eq!(read("replaced.hold").as_deref(), Some("the user's own"));
    assert_eq!(unfinished::left(&lists).len(), 1);
}

/// Windows' lists can be behind, above all for a file with two names that was changed through the other one. That may
/// refuse the first try, but not every later one.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn lists_that_are_behind() {
    use std::io::Write;

    let folder = Folder::new("behind");
    let (a, b) = (folder.file("a"), folder.0.join("b"));
    fs::hard_link(&a, &b).unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    fs::File::options().append(true).open(&a).unwrap().write_all(b"more").unwrap();
    let listed = || {
        let entry =
            fs::read_dir(&folder.0).unwrap().map(|entry| entry.unwrap()).find(|entry| entry.path() == b).unwrap();
        let data = entry.metadata().unwrap();
        let modified = data.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        Chosen::new(b.clone(), false, data.len(), Some(modified))
    };
    let mut tries = 0;
    let done = loop {
        tries += 1;
        let seen = listed();
        match trash::plan(&seen, &trash::hold_name(0)).and_then(|plan| trash::trash(&plan)) {
            Ok(done) => break done,
            Err(problem) => println!("try {tries}: size {} listed, {problem:?}", seen.size),
        }
        assert!(tries < 3, "refused again and again");
    };
    println!("worked at try {tries}");
    // The other name stays, with everything.
    assert_eq!(fs::read_to_string(&a).unwrap(), "ggb test amore");
    assert!(trash::restore(&done).unwrap());
    assert_eq!(fs::read_to_string(&b).unwrap(), "ggb test amore");
}
