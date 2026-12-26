//! Every test works in a temporary folder that it creates and removes itself.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use ggb_core::{Index, IndexBuilder};
use ggb_platform::{Report, ScanError, Scanner, Walker};

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("ggb-walk-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        // On Windows this gives the \\?\ form, needed to make the odd names below.
        Self(fs::canonicalize(path).unwrap())
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let result = fs::remove_dir_all(&self.0);
        if !std::thread::panicking() {
            result.unwrap();
        }
    }
}

fn scan_with(threads: usize, root: &Path) -> (Index, Report) {
    let mut builder = IndexBuilder::default();
    let report = Walker { threads }.scan(root, &mut builder, &AtomicBool::new(false)).unwrap();
    let (index, detached) = builder.finish().unwrap();
    assert_eq!(detached, 0);
    (index, report)
}

/// Paths below the root with `/` between parts, whether each is a folder, and its size.
fn contents(index: &Index, root: &Path) -> BTreeSet<(Vec<u8>, bool, u64)> {
    let above = root.components().filter(|part| !matches!(part, std::path::Component::RootDir)).count();
    // On Linux the root folder "/" is an entry of its own.
    let above = if cfg!(windows) { above } else { above + 1 };
    (above as u32..index.len() as u32)
        .map(|id| {
            let mut parts = vec![id];
            while let Some(parent) = index.parent(parts[parts.len() - 1]) {
                parts.push(parent);
            }
            let names: Vec<_> = parts.iter().rev().skip(above).map(|&part| index.name(part)).collect();
            (names.join(&b'/'), index.is_dir(id), index.size(id))
        })
        .collect()
}

fn item(path: &str, is_dir: bool, size: u64) -> (Vec<u8>, bool, u64) {
    (path.into(), is_dir, size)
}

#[cfg(windows)]
fn invalid_unicode() -> (OsString, &'static [u8]) {
    use std::os::windows::ffi::OsStringExt;
    (OsString::from_wide(&[0x61, 0xD800, 0x62, 0xDFFF]), b"a\xED\xA0\x80b\xED\xBF\xBF")
}

#[cfg(unix)]
fn invalid_unicode() -> (OsString, &'static [u8]) {
    use std::os::unix::ffi::OsStringExt;
    (OsString::from_vec(b"a\xFFb\xE2\x82".to_vec()), b"a\xFFb\xE2\x82")
}

#[test]
fn finds_everything() {
    let temp = Temp::new("everything");
    let root = &temp.0;
    let mut expected = BTreeSet::new();
    for folder in ["empty", "a", "a/b", "a/b/c", "many", "日本語 🎉", "ends with dot.", "ends with space "] {
        fs::create_dir(root.join(folder.replace('/', std::path::MAIN_SEPARATOR_STR))).unwrap();
        expected.insert(item(folder, true, 0));
        let file = root.join(folder.replace('/', std::path::MAIN_SEPARATOR_STR)).join("Fichier é.txt");
        if folder != "empty" {
            fs::write(file, vec![0; folder.len()]).unwrap();
            expected.insert(item(&format!("{folder}/Fichier é.txt"), false, folder.len() as u64));
        }
    }
    for number in 0..3000 {
        fs::write(root.join("many").join(format!("{number}")), "").unwrap();
        expected.insert(item(&format!("many/{number}"), false, 0));
    }
    let (name, bytes) = invalid_unicode();
    fs::write(root.join(name), "xyz").unwrap();
    expected.insert((bytes.to_vec(), false, 3));
    // A second name for the same file is a second entry.
    fs::write(root.join("first"), "12345").unwrap();
    fs::hard_link(root.join("first"), root.join("a").join("second")).unwrap();
    expected.insert(item("first", false, 5));
    expected.insert(item("a/second", false, 5));

    for threads in [1, 8] {
        let (index, report) = scan_with(threads, root);
        assert!(contents(&index, root) == expected);
        assert_eq!((report.folders, report.files), (8, expected.len() - 8));
        assert!(report.denied.is_empty() && report.failed.is_empty() && report.vanished == 0, "{report:?}");
        assert!(report.online_only.is_empty() && report.other_file_systems.is_empty());
    }
}

#[test]
fn dates_and_full_paths() {
    let temp = Temp::new("dates");
    let file = temp.0.join("old.txt");
    fs::write(&file, "x").unwrap();
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_millis(1_000_000_000_900);
    fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();

    let (index, _) = scan_with(4, &temp.0);
    let expected = file.to_str().unwrap().trim_start_matches(r"\\?\").to_owned();
    let folder = temp.0.to_str().unwrap().trim_start_matches(r"\\?\").to_owned();
    let query = format!("under:\"{folder}\" old date:2001-09-09").parse().unwrap();
    let results = index.search(&query, 10, &AtomicBool::new(false)).unwrap();
    assert_eq!(results.total, 1);
    assert_eq!(index.modified(results.ids[0]), 1_000_000_000);
    let path = index.path(results.ids[0], std::path::MAIN_SEPARATOR as u8);
    assert_eq!(String::from_utf8(path).unwrap(), expected);
}

#[test]
fn very_long_paths() {
    let temp = Temp::new("long");
    let name = "n".repeat(200);
    let depth = 40;
    make_chain(&temp.0, &name, depth);
    let (index, report) = scan_with(4, &temp.0);
    assert_eq!(report.folders, depth, "{:?}", report.failed);
    let longest = (0..index.len() as u32).map(|id| index.path(id, b'/').len()).max().unwrap();
    assert!(longest > depth * 201);
}

#[cfg(windows)]
fn make_chain(root: &Path, name: &str, depth: usize) {
    let mut path = root.to_owned();
    for _ in 0..depth {
        path.push(name);
        fs::create_dir(&path).unwrap();
    }
}

/// The path gets too long to pass in one go, so work down one folder at a time.
#[cfg(target_os = "linux")]
fn make_chain(root: &Path, name: &str, depth: usize) {
    use rustix::fs::{Mode, OFlags, mkdirat, open, openat};
    let mut at = open(root, OFlags::DIRECTORY, Mode::empty()).unwrap();
    for _ in 0..depth {
        mkdirat(&at, name, Mode::RWXU).unwrap();
        at = openat(&at, name, OFlags::DIRECTORY, Mode::empty()).unwrap();
    }
}

#[cfg(windows)]
fn link_folder(target: &Path, link: &Path) {
    // Unlike a symbolic link, a junction needs no special rights.
    let plain = |path: &Path| path.to_str().unwrap().trim_start_matches(r"\\?\").to_owned();
    let status = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J", &plain(link), &plain(target)])
        .stdout(std::process::Stdio::null())
        .status();
    assert!(status.unwrap().success());
}

#[cfg(unix)]
fn link_folder(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn links_are_listed_but_not_followed() {
    let temp = Temp::new("links");
    let root = &temp.0;
    fs::create_dir(root.join("folder")).unwrap();
    fs::write(root.join("folder").join("file"), "x").unwrap();
    link_folder(root, &root.join("folder").join("loop"));
    link_folder(&root.join("folder"), &root.join("other way in"));
    link_folder(&root.join("gone"), &root.join("broken"));

    let (index, report) = scan_with(4, root);
    let expected = [
        item("broken", false, 0),
        item("folder", true, 0),
        item("folder/file", false, 1),
        item("folder/loop", false, 0),
        item("other way in", false, 0),
    ];
    assert_eq!(contents(&index, root), expected.into());
    assert_eq!((report.folders, report.files, report.links), (1, 1, 3));
}

#[cfg(windows)]
fn set_readable(folder: &Path, readable: bool) {
    let plain = folder.to_str().unwrap().trim_start_matches(r"\\?\");
    // S-1-1-0 is Everyone, in any language.
    let change: &[&str] = if readable { &["/remove:d", "*S-1-1-0"] } else { &["/deny", "*S-1-1-0:(RD)"] };
    let output = std::process::Command::new("icacls").arg(plain).args(change).output().unwrap();
    assert!(output.status.success(), "{output:?}");
}

#[cfg(unix)]
fn set_readable(folder: &Path, readable: bool) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(folder, fs::Permissions::from_mode(if readable { 0o700 } else { 0 })).unwrap();
}

#[test]
fn unreadable_folders_are_reported() {
    let temp = Temp::new("denied");
    let private = temp.0.join("private");
    fs::create_dir(&private).unwrap();
    fs::write(private.join("secret"), "x").unwrap();
    fs::write(temp.0.join("public"), "x").unwrap();
    set_readable(&private, false);
    // Administrators may be able to read everything, such as on GitHub.
    let is_closed = fs::read_dir(&private).is_err();
    let (index, report) = scan_with(4, &temp.0);
    set_readable(&private, true);
    if !is_closed {
        eprintln!("not tested, because nothing is closed to this account");
        return;
    }
    assert_eq!(contents(&index, &temp.0), [item("private", true, 0), item("public", false, 1)].into());
    assert_eq!(report.denied, [private]);
}

#[test]
fn files_may_come_and_go_during_a_scan() {
    let temp = Temp::new("changing");
    let root = &temp.0;
    for folder in 0..20 {
        fs::create_dir_all(root.join(format!("stays{folder}"))).unwrap();
        for file in 0..50 {
            fs::write(root.join(format!("stays{folder}")).join(format!("{file}")), "").unwrap();
        }
    }
    let stop = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for worker in 0..4 {
            let stop = &stop;
            scope.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let folder = root.join(format!("stays{worker}")).join("temporary");
                    fs::create_dir_all(folder.join("inner")).unwrap();
                    fs::write(folder.join("inner").join("file"), "x").unwrap();
                    fs::remove_dir_all(&folder).unwrap();
                }
            });
        }
        let results = std::panic::catch_unwind(|| {
            for _ in 0..200 {
                let (index, report) = scan_with(8, root);
                let found = contents(&index, root);
                assert_eq!(found.iter().filter(|item| !item.0.windows(9).any(|w| w == b"temporary")).count(), 1020);
                // Windows can refuse access for a moment while a folder is being deleted.
                assert!(report.failed.is_empty(), "{:?}", report.failed);
            }
        });
        stop.store(true, Ordering::Relaxed);
        results.unwrap();
    });
}

#[test]
fn errors_and_cancelling() {
    let temp = Temp::new("errors");
    let file = temp.0.join("file");
    fs::write(&file, "").unwrap();
    let scan =
        |root: &Path, cancel| Walker::default().scan(root, &mut IndexBuilder::default(), &AtomicBool::new(cancel));
    assert!(matches!(scan(&temp.0.join("missing"), false), Err(ScanError::Root(_))));
    assert!(matches!(scan(&file, false), Err(ScanError::Root(_))));
    assert!(matches!(scan(&temp.0, true), Err(ScanError::Cancelled)));
}

#[test]
fn several_roots_share_an_index() {
    let temp = Temp::new("roots");
    let mut builder = IndexBuilder::default();
    for name in ["one", "two"] {
        fs::create_dir(temp.0.join(name)).unwrap();
        fs::write(temp.0.join(name).join(format!("in {name}")), "").unwrap();
        Walker::default().scan(&temp.0.join(name), &mut builder, &AtomicBool::new(false)).unwrap();
    }
    let index = builder.finish().unwrap().0;
    let results = index.search(&"\"in \"".parse().unwrap(), 10, &AtomicBool::new(false)).unwrap();
    assert_eq!(results.total, 2);
}
