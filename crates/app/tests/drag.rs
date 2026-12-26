//! Hands dragged files to the code of Explorer and takes them from it, without a mouse.
//!
//! `GGB_BROWSE_FOLDER=G:\folder cargo test -p ggb-app --test drag -- --ignored`
#![cfg(windows)]

mod common;

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::files::{Folder, write};
use eframe::egui::{Context, Rect, pos2};
use ggb_app::drag::{Desk, Ended, Outside, System, Target, files, receiver};
use windows::Win32::Foundation::POINTL;
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget, OleInitialize,
};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_LBUTTON, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{BHID_DataObject, BHID_SFUIObject, IShellItem, SHCreateItemFromParsingName};
use windows_core::{GUID, HSTRING, Interface};
use windows_sys::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};

const ALL: DROPEFFECT = DROPEFFECT(DROPEFFECT_COPY.0 | DROPEFFECT_MOVE.0 | DROPEFFECT_LINK.0);

/// What Explorer uses for this file or folder.
fn of_explorer<T: Interface>(path: &Path, what: &GUID) -> T {
    // SAFETY: only takes and gives objects.
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None).unwrap();
        item.BindToHandler(None, what).unwrap()
    }
}

/// Everything from the first step to letting go. Returns what both sides heard.
fn drop_on(
    target: &IDropTarget,
    data: &IDataObject,
    at: (i32, i32),
    keys: MODIFIERKEYS_FLAGS,
    allowed: DROPEFFECT,
) -> (DROPEFFECT, DROPEFFECT) {
    let at = POINTL { x: at.0, y: at.1 };
    let held = keys | MK_LBUTTON;
    // SAFETY: the objects and numbers live long enough.
    unsafe {
        let mut effect = allowed;
        target.DragEnter(data, held, at, &mut effect).unwrap();
        effect = allowed;
        target.DragOver(held, at, &mut effect).unwrap();
        let shown = effect;
        if shown == DROPEFFECT_NONE {
            target.DragLeave().unwrap();
            return (shown, shown);
        }
        effect = allowed;
        target.Drop(data, keys, at, &mut effect).unwrap();
        (shown, effect)
    }
}

fn wait(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        // SAFETY: the message is written before it is used.
        unsafe {
            let mut message: MSG = std::mem::zeroed();
            while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                DispatchMessageW(&message);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn to_explorer() {
    // SAFETY: once for this thread.
    unsafe { OleInitialize(None).unwrap() };
    let folder = Folder::new("drag-out");
    for name in ["one ä 日.txt", "two.txt", "three.txt"] {
        write(&folder.from(name), name);
    }
    let paths = |names: &[&str]| names.iter().map(|name| folder.from(name)).collect::<Vec<PathBuf>>();
    let target: IDropTarget = of_explorer(&folder.to(""), &BHID_SFUIObject);
    // The same drive, so Explorer moves by itself, and copies with Ctrl.
    let data = files(&paths(&["one ä 日.txt", "two.txt"])).unwrap();
    let (shown, _) = drop_on(&target, &data, (0, 0), MK_CONTROL, ALL);
    assert_eq!(shown, DROPEFFECT_COPY);
    wait("the copies", || folder.to("one ä 日.txt").exists() && folder.to("two.txt").exists());
    assert_eq!(fs::read(folder.to("one ä 日.txt")).unwrap(), "one ä 日.txt".as_bytes());
    assert!(folder.from("one ä 日.txt").exists() && folder.from("two.txt").exists());
    let data = files(&paths(&["three.txt"])).unwrap();
    let (shown, _) = drop_on(&target, &data, (0, 0), MODIFIERKEYS_FLAGS(0), ALL);
    assert_eq!(shown, DROPEFFECT_MOVE);
    wait("the move", || folder.to("three.txt").exists() && !folder.from("three.txt").exists());
}

#[test]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn from_explorer() {
    // SAFETY: once for this thread.
    unsafe { OleInitialize(None).unwrap() };
    let folder = Folder::new("drag-in");
    let file = folder.from("one ä 日.txt");
    write(&file, "1");
    let desk = Rc::new(RefCell::new(Desk::default()));
    {
        let mut desk = desk.borrow_mut();
        let (space, half) = (Rect::from_min_max(pos2(0.0, 0.0), pos2(200.0, 200.0)), pos2(200.0, 100.0));
        desk.targets = vec![
            Target { place: space, into: folder.to("") },
            Target { place: Rect::from_min_max(pos2(0.0, 0.0), half), into: folder.from("") },
        ];
        (desk.is_open, desk.space, desk.scale) = (true, space, 2.0);
    }
    // Without a window, places on the screen count from its corner.
    let ours = receiver(null_mut(), desk.clone(), Context::default());
    let data: IDataObject = of_explorer(&file, &BHID_DataObject);
    let none = MODIFIERKEYS_FLAGS(0);
    // In pixels, of which a point has two.
    let (from, to) = ((100, 100), (100, 300));

    let take = || desk.borrow_mut().dropped.take();
    // A move. The other program must not hear of it, or it would delete its file.
    assert_eq!(drop_on(&ours, &data, to, none, ALL), (DROPEFFECT_MOVE, DROPEFFECT_NONE));
    let dropped = take().unwrap();
    assert_eq!((&dropped.paths[..], &dropped.into, dropped.is_move), (&[file.clone()][..], &folder.to(""), true));
    assert_eq!(desk.borrow().over, None);
    assert_eq!(drop_on(&ours, &data, to, MK_CONTROL, ALL), (DROPEFFECT_COPY, DROPEFFECT_COPY));
    assert!(!take().unwrap().is_move);
    // Where nothing may happen: where it is already, outside, not allowed, the right button, and a busy window.
    let refused = (DROPEFFECT_NONE, DROPEFFECT_NONE);
    assert_eq!(drop_on(&ours, &data, from, none, ALL), refused);
    assert_eq!(drop_on(&ours, &data, (500, 100), none, ALL), refused);
    assert_eq!(drop_on(&ours, &data, to, MK_SHIFT, DROPEFFECT_COPY), refused);
    assert_eq!(drop_on(&ours, &data, to, none, DROPEFFECT_LINK), refused);
    assert_eq!(drop_on(&ours, &data, to, MK_RBUTTON, ALL), refused);
    desk.borrow_mut().is_open = false;
    assert_eq!(drop_on(&ours, &data, to, none, ALL), refused);
    desk.borrow_mut().is_open = true;
    // Our own files on their way back. They are never taken as those of another program.
    desk.borrow_mut().is_out = true;
    assert_eq!(drop_on(&ours, &data, (500, 100), none, ALL), refused);
    assert_eq!(desk.borrow().back, None);
    assert_eq!(drop_on(&ours, &data, to, MK_CONTROL, ALL), refused);
    let back = desk.borrow_mut().back.take().unwrap();
    assert_eq!((back.at, back.ctrl, back.shift), (pos2(50.0, 150.0), true, false));
    assert_eq!(take(), None);
    assert_eq!(desk.borrow().over, None);
    assert_eq!(fs::read(&file).unwrap(), b"1");
}

#[test]
fn nothing_is_dropped_without_the_button() {
    // Without a window it can't be registered, and that is said instead of failing later.
    let desk = Rc::new(RefCell::new(Desk::default()));
    assert!(System::new(null_mut(), desk, Context::default()).is_err());
    // Only that these fit together: the real one needs a mouse.
    let _: fn(&System, &[PathBuf]) -> Ended = <System as Outside>::drag;
}
