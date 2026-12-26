//! Renames real files in a temporary folder, and undoes it.
//!
//! Set `GGB_BROWSE_FOLDER` to an existing folder to try another drive.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs::{self, File, FileTimes};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use ggb_app::actions::{Problem, Renamed, identify, rename, undo};

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let base = std::env::var("GGB_BROWSE_FOLDER").unwrap_or_else(|_| env!("CARGO_TARGET_TMPDIR").into());
        let path = std::path::absolute(base).unwrap().join(format!("target-rename-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, name).unwrap();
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
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn go(from: &Path, name: &str) -> Result<Renamed, Problem> {
    rename(from, &identify(from)?, OsStr::new(name))
}

#[test]
fn files_folders_and_capitals() {
    let folder = Folder::new("simple");
    let a = folder.file("a");
    let done = go(&a, "b c.txt").unwrap();
    assert_eq!(folder.names(), ["b c.txt"]);
    undo(&done).unwrap();
    assert_eq!(folder.names(), ["a"]);

    let done = go(&a, "A").unwrap();
    assert_eq!(folder.names(), ["A"]);
    undo(&done).unwrap();
    assert_eq!(folder.names(), ["a"]);

    // A folder with something in it, which changes before the undo.
    let sub = folder.0.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("inside"), "x").unwrap();
    let done = go(&sub, "other").unwrap();
    fs::write(folder.0.join("other/more"), "y").unwrap();
    undo(&done).unwrap();
    assert_eq!(fs::read_to_string(sub.join("more")).unwrap(), "y");

    // Read-only files can be renamed in Explorer too.
    let mut rights = fs::metadata(&a).unwrap().permissions();
    rights.set_readonly(true);
    fs::set_permissions(&a, rights.clone()).unwrap();
    let done = go(&a, "b").unwrap();
    undo(&done).unwrap();
    #[expect(clippy::permissions_set_readonly_false)]
    rights.set_readonly(false);
    fs::set_permissions(&a, rights).unwrap();
}

#[test]
fn never_overwrites() {
    let folder = Folder::new("taken");
    let (a, b) = (folder.file("a"), folder.file("b"));
    fs::create_dir(folder.0.join("d")).unwrap();
    fs::hard_link(&a, folder.0.join("same")).unwrap();
    let mut taken = vec!["b", "d", "same"];
    if cfg!(windows) {
        taken.push("B");
    }
    for name in taken {
        assert!(matches!(go(&a, name), Err(Problem::Taken)), "{name}");
    }
    assert!(matches!(go(&folder.0.join("d"), "b"), Err(Problem::Taken)));
    assert_eq!(folder.names(), ["a", "b", "d", "same"]);

    // Undo doesn't either.
    let done = go(&b, "c").unwrap();
    folder.file("b");
    assert!(matches!(undo(&done), Err(Problem::Taken)));
    assert_eq!(fs::read_to_string(folder.0.join("c")).unwrap(), "b");
}

#[test]
fn only_the_same_file() {
    let folder = Folder::new("same");
    let a = folder.file("a");
    let who = identify(&a).unwrap();
    // Keeps the first one, so that its number isn't given to the second.
    fs::rename(&a, folder.0.join("moved away")).unwrap();
    assert!(matches!(rename(&a, &who, OsStr::new("x")), Err(Problem::Gone)));
    folder.file("a");
    assert!(matches!(rename(&a, &who, OsStr::new("x")), Err(Problem::Replaced)));

    let done = go(&a, "b").unwrap();
    let b = folder.0.join("b");
    // Same size, another date.
    let time = SystemTime::now() + Duration::from_secs(100);
    File::options().write(true).open(&b).unwrap().set_times(FileTimes::new().set_modified(time)).unwrap();
    assert!(matches!(undo(&done), Err(Problem::Changed)));
    fs::rename(&b, folder.0.join("moved away too")).unwrap();
    folder.file("b");
    assert!(matches!(undo(&done), Err(Problem::Replaced)));
    fs::remove_file(&b).unwrap();
    assert!(matches!(undo(&done), Err(Problem::Gone)));
}

/// A link is renamed itself, and what it leads to stays.
#[test]
fn links() {
    let folder = Folder::new("links");
    let target = folder.0.join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("inside"), "x").unwrap();
    let link = folder.0.join("link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, &link).unwrap();
    #[cfg(windows)]
    {
        // The only kind that needs no special right.
        let mut command = std::process::Command::new("cmd");
        let done = command.args(["/c", "mklink", "/J"]).arg(&link).arg(&target).output().unwrap();
        assert!(done.status.success());
    }
    let done = go(&link, "new").unwrap();
    assert_eq!(folder.names(), ["new", "target"]);
    assert_eq!(fs::read_to_string(folder.0.join("new/inside")).unwrap(), "x");
    undo(&done).unwrap();
    assert_eq!(folder.names(), ["link", "target"]);
}

#[cfg(windows)]
#[test]
fn windows_oddities() {
    use std::os::windows::fs::OpenOptionsExt;

    let folder = Folder::new("odd");
    // In use without permission to delete, which is how most programs open files.
    let a = folder.file("a");
    let open = File::options().read(true).share_mode(3).open(&a).unwrap();
    assert!(matches!(go(&a, "b"), Err(Problem::InUse)));
    // A short use is waited for.
    std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(120));
            drop(open);
        });
        go(&a, "b").unwrap();
    });

    // Away from a name that Windows would change, next to the file that it would change it into.
    let literal = |name: &str| PathBuf::from(format!(r"\\?\{}\{name}", folder.0.display()));
    fs::write(literal("b."), "dot").unwrap();
    go(&folder.0.join("b."), "good").unwrap();
    assert_eq!(folder.names(), ["b", "good"]);
    assert_eq!(fs::read_to_string(folder.0.join("good")).unwrap(), "dot");

    // Deeper than old programs can reach.
    let long = "x".repeat(200);
    let mut deep = literal(&long);
    fs::create_dir(&deep).unwrap();
    deep.push(&long);
    fs::create_dir(&deep).unwrap();
    fs::write(deep.join("file"), "far").unwrap();
    let done = go(&folder.0.join(&long).join(&long).join("file"), &"y".repeat(250)).unwrap();
    undo(&done).unwrap();
    assert_eq!(fs::read_to_string(deep.join("file")).unwrap(), "far");
    assert!(go(&folder.0.join("good"), &"y".repeat(256)).is_err());
    assert!(folder.0.join("good").exists());
    fs::remove_dir_all(literal(&long)).unwrap();
}

/// Thousands of random renames and undos, compared with a simple list of what should be there.
#[test]
fn random() {
    let folder = Folder::new("random");
    let mut names: BTreeMap<String, String> = (0..12).map(|i| (format!("n{i}"), format!("n{i}"))).collect();
    for name in names.keys() {
        folder.file(name);
    }
    let mut done: Vec<Renamed> = Vec::new();
    let mut seed = 7u64;
    let mut next = |below: u64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % below
    };
    let (mut renamed, mut refused, mut undone) = (0, 0, 0);
    for step in 0..4000 {
        if next(3) == 0 {
            if let Some(last) = done.pop() {
                undo(&last).unwrap();
                let name = |path: &Path| path.file_name().unwrap().to_str().unwrap().to_owned();
                let content = names.remove(&name(&last.to)).unwrap();
                assert!(names.insert(name(&last.from), content).is_none());
                undone += 1;
            }
        } else {
            let from = names.keys().nth(next(names.len() as u64) as usize).unwrap().clone();
            let to = format!("n{}", next(24));
            if from == to {
                continue;
            }
            match go(&folder.0.join(&from), &to) {
                Ok(new) => {
                    let content = names.remove(&from).unwrap();
                    assert!(names.insert(to, content).is_none());
                    done.push(new);
                    renamed += 1;
                }
                Err(Problem::Taken) => {
                    assert!(names.contains_key(&to));
                    refused += 1;
                }
                Err(problem) => panic!("{from} to {to}: {problem:?}"),
            }
        }
        if step % 100 == 0 {
            let real: BTreeMap<_, _> = folder
                .names()
                .into_iter()
                .map(|name| (name.clone(), fs::read_to_string(folder.0.join(name)).unwrap()))
                .collect();
            assert_eq!(real, names);
        }
    }
    println!("{renamed} renamed, {refused} refused, {undone} undone");
    assert!(renamed > 500 && refused > 500 && undone > 500);
}

/// Another program keeps creating files with the name that is wanted. None may be lost.
#[test]
fn against_another_program() {
    let folder = Folder::new("race");
    let ours = folder.file("ours");
    let wanted = folder.0.join("wanted");
    let stop = AtomicBool::new(false);
    let (mut won, mut lost) = (0, 0);
    let made = std::thread::scope(|scope| {
        let other = scope.spawn(|| {
            let mut made = 0;
            while !stop.load(Ordering::Relaxed) {
                // Fails while the name is taken.
                if let Ok(mut file) = File::create_new(&wanted) {
                    std::io::Write::write_all(&mut file, b"theirs").unwrap();
                    drop(file);
                    made += 1;
                    fs::rename(&wanted, folder.0.join(format!("theirs {made}"))).unwrap();
                }
            }
            made
        });
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            match go(&ours, "wanted") {
                Ok(done) => {
                    won += 1;
                    undo(&done).unwrap();
                }
                Err(Problem::Taken) => lost += 1,
                Err(problem) => panic!("{problem:?}"),
            }
        }
        stop.store(true, Ordering::Relaxed);
        other.join().unwrap()
    });
    println!("{won} renamed, {lost} refused, {made} made by the other");
    assert!(won > 0 && lost > 0 && made > 0);
    assert_eq!(fs::read_to_string(&ours).unwrap(), "ours");
    assert_eq!(folder.names().len(), made + 1);
    for i in 1..=made {
        assert_eq!(fs::read_to_string(folder.0.join(format!("theirs {i}"))).unwrap(), "theirs");
    }
}
