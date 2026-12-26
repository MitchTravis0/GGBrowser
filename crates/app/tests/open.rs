//! Opens harmless scripts for real. A black window flashes, so it only runs when told where:
//!
//! `GGB_OPEN_FOLDER=G:\folder cargo test -p ggb-app --test open -- --ignored --nocapture`
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::{env, fs};

use ggb_app::open::{Owner, open};
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
};

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        // The script may still be ending.
        for _ in 0..20 {
            if fs::remove_dir_all(&self.0).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

fn wait(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(15), "never: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Visible windows of this process, with their titles.
fn windows() -> Vec<(usize, String)> {
    unsafe extern "system" fn add(window: HWND, list: LPARAM) -> i32 {
        let mut process = 0;
        let mut title = [0; 200];
        // SAFETY: `list` is the vector below, and Windows only calls this while it lives.
        unsafe {
            GetWindowThreadProcessId(window, &mut process);
            if process == std::process::id() && IsWindowVisible(window) != 0 {
                let length = GetWindowTextW(window, title.as_mut_ptr(), title.len() as i32);
                let list = &mut *(list as *mut Vec<(usize, String)>);
                list.push((window as usize, String::from_utf16_lossy(&title[..length as usize])));
            }
        }
        1
    }
    let mut list = Vec::new();
    // SAFETY: see above.
    unsafe { EnumWindows(Some(add), &raw mut list as LPARAM) };
    list
}

/// Writes down the folder that it was started in.
const SCRIPT: &str = "@cd > marker.txt\r\n@exit\r\n";

#[test]
#[ignore = "needs GGB_OPEN_FOLDER"]
fn opens_scripts_and_warns_about_downloads() {
    let base = env::var("GGB_OPEN_FOLDER").expect("set GGB_OPEN_FOLDER to an existing folder");
    let folder = Folder(Path::new(&base).join(format!("target-open-{}", std::process::id())));
    fs::create_dir(&folder.0).unwrap();

    for name in ["plain", "with spaces & signs (1)", "ä 日本 100%", "it's, a; test"] {
        let inside = folder.0.join(name);
        fs::create_dir(&inside).unwrap();
        let script = inside.join(format!("{name}.cmd"));
        fs::write(&script, SCRIPT).unwrap();
        let start = Instant::now();
        assert!(open(&script, Owner::default()).unwrap());
        println!("{name}: started after {:.0?}", start.elapsed());
        let marker = inside.join("marker.txt");
        wait(name, || fs::metadata(&marker).is_ok_and(|data| data.len() > 0));
        if name.is_ascii() {
            assert_eq!(fs::read_to_string(&marker).unwrap().trim(), inside.to_str().unwrap());
        }
    }

    // Marked the way browsers mark downloads.
    let downloaded = folder.0.join("downloaded.cmd");
    fs::write(&downloaded, SCRIPT).unwrap();
    fs::write(format!("{}:Zone.Identifier", downloaded.display()), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
    let opening = std::thread::spawn({
        let downloaded = downloaded.clone();
        move || open(&downloaded, Owner::default())
    });
    // Closing it means no. It is asked again and again, because other windows can come first.
    let start = Instant::now();
    let mut seen = Vec::new();
    while !opening.is_finished() {
        for (window, title) in windows() {
            if !seen.contains(&title) {
                println!("window after {:.0?}: {title:?}", start.elapsed());
                seen.push(title.clone());
            }
            if title.contains("Security Warning") {
                // SAFETY: only sends a message, and to a window of this process.
                unsafe { PostMessageW(window as HWND, WM_CLOSE, 0, 0) };
            }
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let answer = opening.join().unwrap();
    println!("answer after {:.0?}: {answer:?}", start.elapsed());
    std::thread::sleep(Duration::from_millis(500));
    assert!(seen.iter().any(|title| title.contains("Security Warning")), "there was no warning");
    assert!(!answer.unwrap());
    assert!(!folder.0.join("marker.txt").exists(), "it ran anyway");

    // Doesn't fall back to the file whose name is almost the same.
    let literal = format!(r"\\?\{}\downloaded.cmd ", folder.0.display());
    fs::write(&literal, SCRIPT).unwrap();
    assert!(open(&folder.0.join("downloaded.cmd "), Owner::default()).is_err());
    fs::remove_file(&literal).unwrap();
}
