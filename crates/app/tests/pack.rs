//! Makes archives in temporary folders, and extracts them again. Undo uses the real trash, like the tests for copying,
//! and needs the same: `GGB_BROWSE_FOLDER=G:\folder cargo test -p ggb-app --test pack -- --include-ignored`

mod common;

use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use common::files::*;
use ggb_app::extracting;
use ggb_app::jobs::{Outcome, Report};
use ggb_app::pack::{Format, Order};
use ggb_app::unfinished;

const MB: usize = 1 << 20;

/// Can't be made smaller.
fn noise(size: usize) -> Vec<u8> {
    let mut state = 1_u64;
    let mut next = || {
        state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (state >> 33) as u8
    };
    (0..size).map(|_| next()).collect()
}

fn words(size: usize) -> Vec<u8> {
    (0_u64..).flat_map(|one| format!("{} words, ", one * one % 9973).into_bytes()).take(size).collect()
}

/// Everything that could go wrong with sizes, names and dates.
fn make(root: &Path) {
    let long = format!("{}/{}", "long".repeat(15), "name".repeat(20));
    let files = [
        ("empty.txt", vec![]),
        ("one.txt", vec![b'1']),
        ("exact.txt", words(MB)),
        ("two.txt", words(2 * MB)),
        ("sub/large.log", words(5 * MB + 17)),
        ("sub/noise.bin", noise(3 * MB + 1)),
        ("sub/photo.JPG", noise(2 * MB + 5)),
        ("sub/deep/ünï cödé 日本.txt", words(1000)),
        (&long, words(200_000)),
    ];
    for (name, data) in files {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, data).unwrap();
        let file = File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000)).unwrap();
    }
    fs::create_dir(root.join("nothing in here")).unwrap();
}

/// Content and date. Folders have none.
type Content = Option<(Vec<u8>, SystemTime)>;

fn all(root: &Path) -> Vec<(PathBuf, Content)> {
    let mut found = Vec::new();
    let mut open = vec![root.to_owned()];
    while let Some(folder) = open.pop() {
        for entry in fs::read_dir(folder).unwrap().flatten() {
            let (path, data) = (entry.path(), entry.metadata().unwrap());
            let name = path.strip_prefix(root).unwrap().to_owned();
            if data.is_dir() {
                open.push(path);
                found.push((name, None));
            } else {
                found.push((name, Some((fs::read(&path).unwrap(), data.modified().unwrap()))));
            }
        }
    }
    found.sort();
    found
}

fn order(paths: &[PathBuf], into: &Path, format: Format, password: &str) -> Order {
    Order {
        chosen: paths.iter().map(|path| chosen(path)).collect(),
        into: into.into(),
        name: "made".into(),
        format,
        password: password.into(),
    }
}

fn pack(user: &mut User, order: Order) -> Report {
    user.actions.pack(order, &user.ctx.clone());
    wait(user)
}

fn wait(user: &mut User) -> Report {
    let start = Instant::now();
    loop {
        match user.actions.outcome() {
            Some(Outcome::Packed(report)) => return report,
            Some(_) => panic!("something else"),
            None => assert!(start.elapsed() < Duration::from_secs(200)),
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn extract(user: &mut User, archive: &Path, into: &Path, password: &str) -> Report {
    let mut question = extracting::Question::new(vec![chosen(archive)], Some(into.into()));
    loop {
        user.actions.extract(question, &user.ctx.clone());
        let start = Instant::now();
        question = loop {
            match user.actions.outcome() {
                Some(Outcome::Extracted(report)) => return report,
                Some(Outcome::AsksToExtract(question)) => break question,
                Some(_) => panic!("something else"),
                None => assert!(start.elapsed() < Duration::from_secs(100)),
            }
            std::thread::sleep(Duration::from_millis(1));
        };
        assert!(!password.is_empty() && question.problem.is_none(), "{:?}", question.problem);
        question.text = password.into();
        assert!(question.answer());
    }
}

fn is_clean(folder: &Folder) -> bool {
    !tree_names(&folder.0).iter().any(|name| name.contains(".ggb-"))
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn there_and_back() {
    let folder = Folder::new("pack");
    let root = folder.from("photos");
    make(&root);
    let before = all(&root);
    let mut user = User::new(&folder);
    for format in Format::ALL {
        for password in ["", "pässword 1"] {
            if !password.is_empty() && !format.can_lock() {
                continue;
            }
            let into = folder.to(&format!("{format:?}{}", password.len()));
            fs::create_dir_all(&into).unwrap();
            let report = pack(&mut user, order(std::slice::from_ref(&root), &into, format, password));
            assert_eq!(report.problems, Vec::<String>::new(), "{format:?}");
            let archive = into.join(format!("made{}", format.ending()));
            assert!(report.done.iter().eq([&archive]));
            // Smaller, though a part of it can't be.
            let size = fs::metadata(&archive).unwrap().len() as usize;
            assert!(size > 5 * MB && size < 9 * MB, "{format:?}: {size}");
            // 7z hides the names, too, which it has in UTF-16.
            if format == Format::SevenZip && !password.is_empty() {
                let data = fs::read(&archive).unwrap();
                let shown: [&[u8]; 2] = [b"photo", b"p\0h\0o\0t\0o"];
                assert!(!shown.iter().any(|name| data.windows(name.len()).any(|part| part == *name)));
            }

            let out = into.join("out");
            fs::create_dir(&out).unwrap();
            let report = extract(&mut user, &archive, &out, password);
            assert_eq!(report.problems, Vec::<String>::new(), "{format:?}");
            assert!(all(&out.join("photos")) == before, "{format:?} {password}");
        }
    }
    assert!(all(&root) == before, "the originals");
    assert!(is_clean(&folder));
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn names_and_undo() {
    let folder = Folder::new("pack-names");
    let mut user = User::new(&folder);
    for name in ["a/same.txt", "b/same.txt"] {
        write(&folder.from(name), name);
    }
    let both = [folder.from("a/same.txt"), folder.from("b/same.txt")];
    for format in Format::ALL {
        let taken = folder.to(&format!("made{}", format.ending()));
        fs::write(&taken, "mine").unwrap();
        let report = pack(&mut user, order(&both, &folder.to(""), format, ""));
        let second = folder.to(&format!("made (2){}", format.ending()));
        assert_eq!((report.done, report.problems), (vec![second.clone()], vec![]));
        assert_eq!(fs::read_to_string(&taken).unwrap(), "mine");
        let out = folder.0.join(format!("out{format:?}"));
        fs::create_dir(&out).unwrap();
        extract(&mut user, &second, &out, "");
        let read = |name: &str| fs::read_to_string(out.join("made (2)").join(name)).unwrap();
        assert_eq!([read("same.txt"), read("same (2).txt")], ["a/same.txt", "b/same.txt"]);
        // First what was extracted, then the archive.
        for _ in 0..2 {
            user.undo();
        }
        assert!(!second.exists() && taken.exists() && both.iter().all(|path| path.exists()));
    }
    // A folder that is gone is asked about.
    user.actions.pack(order(&both, &folder.to("gone"), Format::Zip, "x"), &user.ctx.clone());
    let start = Instant::now();
    let mut question = loop {
        match user.actions.outcome() {
            Some(Outcome::AsksToPack(question)) => break question,
            Some(_) => panic!("something else"),
            None => assert!(start.elapsed() < Duration::from_secs(20)),
        }
    };
    assert_eq!(question.problem.as_deref(), Some("This folder doesn't exist."));
    question.into = folder.to("").to_str().unwrap().into();
    let again = question.answer().unwrap();
    assert_eq!((again.chosen.len(), &again.password[..], &again.name[..]), (2, "x", "made"));
    assert!(is_clean(&folder));
}

/// One can't be opened, and one breaks off in the middle, because others use them.
#[test]
#[cfg(windows)]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn files_in_use() {
    use std::os::windows::fs::OpenOptionsExt;
    let folder = Folder::new("pack-in-use");
    let root = folder.from("all");
    fs::create_dir_all(&root).unwrap();
    for (name, size) in [("a.txt", 3 * MB), ("closed.txt", 10), ("half.txt", 3 * MB), ("z.txt", 2 * MB)] {
        fs::write(root.join(name), words(size)).unwrap();
    }
    let _closed = File::options().read(true).share_mode(0).open(root.join("closed.txt")).unwrap();
    // Can be opened, but not read.
    let half = File::options().read(true).write(true).open(root.join("half.txt")).unwrap();
    half.lock().unwrap();
    let mut user = User::new(&folder);
    for format in Format::ALL {
        let report = pack(&mut user, order(std::slice::from_ref(&root), &folder.to(""), format, ""));
        assert_eq!(
            report.problems,
            [
                "“closed.txt” isn't in the archive: another program is using it",
                "“half.txt” isn't in the archive: another program is using it"
            ],
            "{format:?}"
        );
        let out = folder.0.join(format!("out{format:?}"));
        fs::create_dir(&out).unwrap();
        assert_eq!(extract(&mut user, &report.done[0], &out, "").problems, Vec::<String>::new());
        assert_eq!(tree_names(&out.join("all")).len(), 2);
        assert!(fs::read(out.join("all/z.txt")).unwrap() == words(2 * MB));
    }
    // Nothing at all can be read.
    let report = pack(&mut user, order(&[root.join("closed.txt")], &folder.to(""), Format::Zip, ""));
    assert!(report.done.is_empty() && report.problems[0].starts_with("No archive was made."), "{:?}", report.problems);
    assert!(is_clean(&folder));
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn stopped() {
    let folder = Folder::new("pack-stopped");
    let root = folder.from("all");
    fs::create_dir_all(&root).unwrap();
    for number in 0..12 {
        fs::write(root.join(format!("{number}.txt")), words(12 * MB)).unwrap();
    }
    let mut user = User::new(&folder);
    for format in Format::ALL {
        for wait_for in [0, 30, 120] {
            let order = order(std::slice::from_ref(&root), &folder.to(""), format, "");
            user.actions.pack(order, &user.ctx.clone());
            std::thread::sleep(Duration::from_millis(wait_for));
            user.actions.stop();
            let since = Instant::now();
            let report = wait(&mut user);
            assert!(since.elapsed() < Duration::from_secs(10), "{format:?} took {:?}", since.elapsed());
            assert!(report.problems.is_empty(), "{:?}", report.problems);
            // On a fast PC it can have ended by then.
            report.done.iter().for_each(|path| fs::remove_file(path).unwrap());
            assert_eq!(fs::read_dir(folder.to("")).unwrap().count(), 0, "{format:?}");
        }
    }
    assert!(!user.lists.exists() || fs::read_dir(&user.lists).unwrap().count() == 0);
}

const CHILD: &str = "GGB_PACK_CHILD";

/// Not a test, but the program that is killed.
#[test]
#[ignore = "only for the test below"]
fn child() {
    let Some(root) = std::env::var_os(CHILD).map(PathBuf::from) else { return };
    let mut actions = ggb_app::jobs::Actions::new(Some(root.join("lists")));
    actions.pack(order(&[root.join("from/all")], &root.join("to"), Format::Zip, ""), &Default::default());
    while actions.outcome().is_none() {
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn killed() {
    let folder = Folder::new("pack-killed");
    let root = folder.from("all");
    fs::create_dir_all(&root).unwrap();
    for number in 0..12 {
        fs::write(root.join(format!("{number}.txt")), words(12 * MB)).unwrap();
    }
    let lists = folder.0.join("lists");
    let mut cut = 0;
    for pause in [0, 0, 20, 80, 200] {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["child", "--exact", "--include-ignored"])
            .env(CHILD, &folder.0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let start = Instant::now();
        while fs::read_dir(folder.to("")).unwrap().count() == 0 && start.elapsed() < Duration::from_secs(20) {}
        std::thread::sleep(Duration::from_millis(pause));
        child.kill().unwrap();
        child.wait().unwrap();
        cut += usize::from(!is_clean(&folder));
        for left in unfinished::left(&lists) {
            assert_eq!(left.what, unfinished::What::Pack);
            assert_eq!(left.tidy(), Vec::<String>::new());
        }
        assert!(is_clean(&folder));
        // With its real name, it is complete.
        if let Ok(file) = File::open(folder.to("made.zip")) {
            assert_eq!(zip::ZipArchive::new(file).unwrap().len(), 13);
        }
        clear(&folder.to(""));
        assert_eq!(fs::read_dir(&root).unwrap().count(), 12);
    }
    assert!(cut > 0, "never killed in the middle");
}

#[cfg(unix)]
#[test]
fn links_and_rights() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let folder = Folder::new("pack-links");
    let root = folder.from("all");
    fs::create_dir_all(root.join("sub")).unwrap();
    fs::write(root.join("run.sh"), "x").unwrap();
    fs::set_permissions(root.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    symlink("../run.sh", root.join("sub/link")).unwrap();
    // Never followed, or this would not end.
    symlink("..", root.join("sub/up")).unwrap();
    assert!(Command::new("mkfifo").arg(root.join("pipe")).status().unwrap().success());
    let mut user = User::new(&folder);
    for format in Format::ALL {
        let report = pack(&mut user, order(std::slice::from_ref(&root), &folder.to(""), format, ""));
        assert_eq!(report.problems, ["“pipe” isn't in the archive: it isn't a normal file"]);
        let out = folder.0.join(format!("out{format:?}"));
        fs::create_dir(&out).unwrap();
        assert_eq!(extract(&mut user, &report.done[0], &out, "").problems, Vec::<String>::new());
        assert_eq!(fs::read_link(out.join("all/sub/link")).unwrap(), Path::new("../run.sh"));
        assert_eq!(fs::read_link(out.join("all/sub/up")).unwrap(), Path::new(".."));
        assert!(fs::metadata(out.join("all/run.sh")).unwrap().permissions().mode() & 0o100 != 0);
    }
}

/// More than 4 GB, for the longer fields of ZIP. Needs 10 GB in `GGB_OTHER_FOLDER`.
#[test]
#[ignore = "large and slow"]
fn time_large() {
    let other = PathBuf::from(std::env::var_os("GGB_OTHER_FOLDER").unwrap());
    let folder = Folder::new("pack-large");
    let place = other.join(format!("target-pack-large-{}", std::process::id()));
    fs::create_dir(&place).unwrap();
    let large = (4 << 30) + 12_345;
    // The first is stored as it is, so what follows begins behind 4 GB.
    for name in ["a.mp4", "b.txt"] {
        File::create(place.join(name)).unwrap().set_len(large).unwrap();
    }
    fs::write(place.join("c.txt"), "the end").unwrap();
    let mut user = User::new(&folder);
    let start = Instant::now();
    let paths = ["a.mp4", "b.txt", "c.txt"].map(|name| place.join(name));
    let report = pack(&mut user, order(&paths, &place, Format::Zip, ""));
    println!("{:?}", start.elapsed());
    let result = std::panic::catch_unwind(|| {
        assert_eq!(report.problems, Vec::<String>::new());
        let mut zip = zip::ZipArchive::new(File::open(&report.done[0]).unwrap()).unwrap();
        for (name, size) in [("a.mp4", large), ("b.txt", large), ("c.txt", 7)] {
            let mut file = zip.by_name(name).unwrap();
            assert_eq!(file.size(), size);
            // Checks the checksum at the end.
            let mut bytes = vec![0; MB];
            while file.read(&mut bytes).unwrap() > 0 {}
        }
    });
    fs::remove_dir_all(&place).unwrap();
    result.unwrap();
}

/// Packs the folder `GGB_PACK` in all ways into `GGB_PACK_INTO`, where other programs can then try the archives.
#[test]
#[ignore = "needs GGB_PACK and GGB_PACK_INTO"]
fn time_all_formats() {
    let get = |name| PathBuf::from(std::env::var_os(name).unwrap());
    let (from, into) = (get("GGB_PACK"), get("GGB_PACK_INTO"));
    let folder = Folder::new("pack-time");
    let mut user = User::new(&folder);
    for (format, password) in Format::ALL.into_iter().flat_map(|one| [(one, ""), (one, "secret")]) {
        if !password.is_empty() && !format.can_lock() {
            continue;
        }
        let start = Instant::now();
        let name = if password.is_empty() { "open" } else { "locked" }.into();
        let report = pack(&mut user, Order { name, ..order(std::slice::from_ref(&from), &into, format, password) });
        let time = start.elapsed();
        assert_eq!(report.problems, Vec::<String>::new());
        let size = fs::metadata(&report.done[0]).unwrap().len() >> 10;
        println!("{} {time:.2?}, {size} KB", report.done[0].file_name().unwrap().display());
    }
}
