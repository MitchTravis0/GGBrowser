//! Compares how much of the drive files take with what Windows says about them.
//!
//! Needs a drive whose journal this account may read: `GGB_BROWSE_FOLDER=G:\ cargo test -p ggb-bench --test space -- --ignored`
#![cfg(windows)]

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::process::Command;
use std::{env, fs};

use ggb_platform::Journal;
use windows_sys::Win32::Storage::FileSystem::GetCompressedFileSizeW;

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn by_windows(path: &OsStr) -> u64 {
    let path: Vec<u16> = path.encode_wide().chain([0]).collect();
    let mut high = 0;
    // SAFETY: the path ends in a zero, and `high` is writable.
    let low = unsafe { GetCompressedFileSizeW(path.as_ptr(), &mut high) };
    u64::from(high) << 32 | u64::from(low)
}

fn run(program: &str, arguments: &[&OsStr]) {
    let output = Command::new(program).args(arguments).output().unwrap();
    assert!(output.status.success(), "{program}: {}", String::from_utf8_lossy(&output.stdout));
}

#[test]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn as_windows_says() {
    let base = PathBuf::from(env::var("GGB_BROWSE_FOLDER").expect("set GGB_BROWSE_FOLDER"));
    let folder = Folder(base.join(format!("target-space-{}", std::process::id())));
    let drive = folder.0.ancestors().last().unwrap();
    let journal = Journal::open(drive).unwrap();
    let mut position = journal.end().unwrap();

    fs::create_dir(&folder.0).unwrap();
    let file = |name: &str| folder.0.join(name);
    let text = "Compresses well. ".repeat(60_000);
    fs::write(file("tiny"), "in the table").unwrap();
    fs::write(file("empty"), "").unwrap();
    for name in ["plain", "compressed", "packed", "streams"] {
        fs::write(file(name), &text).unwrap();
    }
    fs::write(folder.0.join("streams:more"), &text).unwrap();
    run("compact", &["/c".as_ref(), file("compressed").as_ref()]);
    run("compact", &["/c".as_ref(), "/exe:lzx".as_ref(), file("packed").as_ref()]);
    fs::write(file("holes"), "").unwrap();
    run("fsutil", &["sparse".as_ref(), "setflag".as_ref(), file("holes").as_ref()]);
    fs::OpenOptions::new().write(true).open(file("holes")).unwrap().set_len(50 << 20).unwrap();
    fs::hard_link(file("plain"), file("plain too")).unwrap();
    fs::create_dir(file("many")).unwrap();
    for i in 0..500 {
        fs::write(file("many").join(format!("a file with a longer name {i}")), "").unwrap();
    }
    std::thread::sleep(std::time::Duration::from_millis(500));

    let mut found = HashMap::new();
    loop {
        let before = position.at;
        let touched = journal.read(&mut position).unwrap();
        let updates = journal.look_up(&touched, &HashSet::new(), |_| None).unwrap();
        for change in updates.changes {
            for name in &change.names {
                found.insert(String::from_utf8_lossy(&name.name).into_owned(), change.clone());
            }
        }
        if position.at == before {
            break;
        }
    }
    let used = |name: &str| found[name].used;
    for name in ["plain", "plain too", "compressed", "holes"] {
        println!("{name}: {} of {}", used(name), found[name].size);
        // For ordinary files Windows gives the plain size here, but they take whole clusters.
        let real = by_windows(file(name).as_ref()).next_multiple_of(4096);
        assert_eq!(used(name), real, "{name}");
    }
    let size = text.len() as u64;
    println!("packed {} of {}, Windows says {}", used("packed"), size, by_windows(file("packed").as_ref()));
    assert_eq!([used("tiny"), used("empty")], [0, 0]);
    assert_eq!(found["packed"].size, size);
    assert!(used("packed") > 0 && used("packed") < size / 4);
    assert!(used("compressed") < size && used("plain") >= size);
    assert_eq!(used("streams"), 2 * used("plain"));
    assert!(used("many") > 0, "long lists of names take space");
}
