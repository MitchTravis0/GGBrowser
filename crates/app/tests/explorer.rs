//! Copies files between the window and the code that Explorer uses, with a clipboard of its own.
//!
//! The clipboard belongs to a "window station". The tests make one, start themselves again in it, and refuse to do
//! anything in the usual one, because that has the clipboard of the user.
//!
//! `GGB_BROWSE_FOLDER=G:\folder cargo test -p ggb-app --test explorer -- --ignored --skip isolated`
#![cfg(windows)]

mod common;

use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::ptr::null;
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::files::{Folder, tree, write};
use eframe::App;
use eframe::egui::{self, Event, Key, Modifiers, RawInput, Rect, pos2, vec2};
use ggb_app::clipboard::{Clipboard, Files, System};
use ggb_app::search::Source;
use ggb_app::window::{Options, Window};
use windows_sys::Win32::Foundation::CloseHandle;
use windows_sys::Win32::System::StationsAndDesktops::{
    CreateDesktopW, CreateWindowStationW, GetProcessWindowStation, GetUserObjectInformationW, SetProcessWindowStation,
    UOI_NAME,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
};

/// As the window library reports it on Windows.
const CTRL: Modifiers = Modifiers { alt: false, ctrl: true, shift: false, mac_cmd: false, command: true };

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn name_of(station: *mut std::ffi::c_void) -> String {
    let mut name = [0u16; 256];
    let mut length = 0;
    // SAFETY: the buffer is as long as said.
    let done = unsafe { GetUserObjectInformationW(station, UOI_NAME, name.as_mut_ptr().cast(), 512, &mut length) };
    assert!(done != 0);
    String::from_utf16_lossy(&name[..name.iter().position(|unit| *unit == 0).unwrap()])
}

/// Starts one of the tests below with a clipboard of its own.
fn run(test: &str) {
    let folder = Folder::new(test);
    let log = folder.0.join("log.txt");
    let exe = std::env::current_exe().unwrap();
    let mut command = wide(&format!(
        r#"cmd /c ""{}" --exact {test} --ignored --nocapture > "{}" 2>&1""#,
        exe.display(),
        log.display()
    ));
    // SAFETY: all names end with a zero and live long enough, and the structs have their sizes. The usual station is
    // set again before anything else happens.
    let code = unsafe {
        let usual = GetProcessWindowStation();
        let station = CreateWindowStationW(null(), 0, 0x37F, null());
        assert!(!station.is_null() && SetProcessWindowStation(station) != 0);
        let desktop = CreateDesktopW(wide("default").as_ptr(), null(), null(), 0, 0x1FF, null());
        assert!(SetProcessWindowStation(usual) != 0 && !desktop.is_null());
        let mut place = wide(&format!(r"{}\default", name_of(station)));
        std::env::set_var("GGB_ISOLATED_FOLDER", &folder.0);
        let start =
            STARTUPINFOW { cb: size_of::<STARTUPINFOW>() as u32, lpDesktop: place.as_mut_ptr(), ..Default::default() };
        let mut child = PROCESS_INFORMATION::default();
        const NO_WINDOW: u32 = 0x0800_0000;
        let program = command.as_mut_ptr();
        let done = CreateProcessW(null(), program, null(), null(), 0, NO_WINDOW, null(), null(), &start, &mut child);
        assert!(done != 0, "{}", std::io::Error::last_os_error());
        let mut code = 1;
        if WaitForSingleObject(child.hProcess, 90_000) != 0 {
            TerminateProcess(child.hProcess, 1);
        } else {
            GetExitCodeProcess(child.hProcess, &mut code);
        }
        CloseHandle(child.hThread);
        CloseHandle(child.hProcess);
        code
    };
    println!("{}", fs::read_to_string(log).unwrap_or_default());
    assert_eq!(code, 0);
}

/// Fails before anything is touched if this is the clipboard of the user.
fn folder_if_isolated() -> PathBuf {
    // SAFETY: takes nothing.
    let station = name_of(unsafe { GetProcessWindowStation() });
    assert!(!station.is_empty() && station != "WinSta0", "this would use the clipboard of the user");
    std::env::var_os("GGB_ISOLATED_FOLDER").unwrap().into()
}

/// Only one at a time, because the environment belongs to the whole process.
#[test]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn with_explorer() {
    run("isolated_clipboard");
    run("isolated_window");
}

/// Does something with the code of Explorer. For "copy" and "cut" it goes on until it is dropped, like Explorer.
struct Shell(Child);

impl Shell {
    fn new(verb: &str, items: &[PathBuf]) -> Self {
        let quoted: Vec<_> = items.iter().map(|path| format!("'{}'", path.display())).collect();
        // Explorer's own command for one item. Several are put there by .NET, which writes the same formats.
        let script = format!(
            r"Add-Type -AssemblyName System.Windows.Forms
            $shell = New-Object -ComObject Shell.Application
            if ('{verb}' -eq 'paste') {{ $shell.NameSpace({0}).Self.InvokeVerb('paste') }}
            else {{
                $list = New-Object System.Collections.Specialized.StringCollection
                {0} | ForEach-Object {{ [void]$list.Add($_) }}
                if ($list.Count -eq 1) {{
                    $item = $shell.NameSpace([IO.Path]::GetDirectoryName($list[0])).ParseName([IO.Path]::GetFileName($list[0]))
                    # The first call in a new process often does nothing.
                    for ($try = 0; $try -lt 10; $try++) {{
                        $item.InvokeVerb('{verb}')
                        for ($i = 0; $i -lt 20; $i++) {{ [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 10 }}
                        if ([Windows.Forms.Clipboard]::GetFileDropList() -contains $list[0]) {{ break }}
                    }}
                }} else {{
                    $data = New-Object System.Windows.Forms.DataObject
                    $data.SetFileDropList($list)
                    [Windows.Forms.Clipboard]::SetDataObject($data, $false)
                }}
            }}
            for ($i = 0; $i -lt 3000; $i++) {{ [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 10 }}",
            quoted.join(",")
        );
        let mut command = Command::new("powershell");
        command.args(["-NoProfile", "-STA", "-Command", &script]).stdin(Stdio::null());
        Self(command.spawn().unwrap())
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what} never came");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What the module writes and reads, also compared with what .NET makes of it.
#[test]
#[ignore = "started by another test"]
fn isolated_clipboard() {
    let root = folder_if_isolated();
    // An earlier test can have left something in it.
    System.clear(System.read().unwrap().number);
    let content = System.read().unwrap();
    assert!(content.text.is_none() && content.files.is_none() && !content.is_unfinished);

    let odd = std::ffi::OsString::from_wide(&"half \u{1F600}".encode_utf16().take(6).collect::<Vec<_>>());
    let paths: Vec<PathBuf> =
        vec![root.join("a b.txt"), root.join("ä 日本 'x'"), root.join(&odd), r"\\server\share\x".into()];
    for is_move in [false, true] {
        let files = Files { paths: paths.clone(), is_move };
        let number = System.write("one\ntwo", Some(&files)).unwrap();
        let content = System.read().unwrap();
        assert_eq!((content.files, content.text.as_deref()), (Some(files), Some("one\r\ntwo")));
        assert_eq!((content.number, content.is_unfinished), (number, false));
    }
    let script = "Add-Type -AssemblyName System.Windows.Forms
        $data = [Windows.Forms.Clipboard]::GetDataObject()
        [Console]::OutputEncoding = [Text.Encoding]::Unicode
        [Console]::Write(($data.GetData('FileDrop') -join '|') + '|' + $data.GetData('Preferred DropEffect').ReadByte())";
    let output = Command::new("powershell").args(["-NoProfile", "-STA", "-Command", script]).output().unwrap();
    let units: Vec<_> = output.stdout.as_chunks::<2>().0.iter().map(|unit| u16::from_le_bytes(*unit)).collect();
    let mut wanted: Vec<u16> = Vec::new();
    paths.iter().for_each(|path| wanted.extend(path.as_os_str().encode_wide().chain([u16::from(b'|')])));
    wanted.extend("2".encode_utf16());
    // Half a character can't be printed.
    assert_eq!(String::from_utf16_lossy(&units).replace('?', "\u{FFFD}"), String::from_utf16_lossy(&wanted));

    // Only the one that was meant is emptied.
    let old = System.read().unwrap().number;
    let new = System.write("text", None).unwrap();
    System.clear(old);
    let content = System.read().unwrap();
    assert_eq!((content.text.as_deref(), content.files), (Some("text"), None));
    System.clear(new);
    assert!(System.read().unwrap().text.is_none());

    // Many, and how long that takes.
    let paths: Vec<_> = (0..100_000).map(|i| root.join(format!("some file {i}"))).collect();
    let files = Files { paths, is_move: false };
    let start = Instant::now();
    System.write("", Some(&files)).unwrap();
    let written = start.elapsed();
    assert_eq!(System.read().unwrap().files.unwrap(), files);
    println!("100,000 files: written in {written:.0?}, read in {:.0?}", start.elapsed() - written);
    System.clear(System.read().unwrap().number);
}

struct User {
    window: Window,
    ctx: egui::Context,
    start: Instant,
}

impl User {
    fn new(folder: &Path, lists: &Path) -> Self {
        let ctx = egui::Context::default();
        let options = Options {
            source: Some(Source::Service(r"\\.\pipe\ggbrowser-not-there".into())),
            folder: Some(folder.into()),
            lists: Some(lists.into()),
            clipboard: Some(Rc::new(System)),
            ..Options::default()
        };
        let window = Window::new(options, &ctx);
        let mut user = Self { window, ctx, start: Instant::now() };
        user.until("the list", |window| window.shown().is_some());
        user
    }

    fn frame(&mut self, events: Vec<Event>) {
        let mut input = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1100.0, 700.0))),
            time: Some(self.start.elapsed().as_secs_f64()),
            focused: true,
            events,
            ..RawInput::default()
        };
        self.window.raw_input_hook(&self.ctx, &mut input);
        self.ctx.run_ui(input, |ui| self.window.show(ui)).drop_without_applying_deltas();
    }

    fn until(&mut self, what: &str, done: impl Fn(&Window) -> bool) {
        let start = Instant::now();
        while !done(&self.window) {
            assert!(start.elapsed() < Duration::from_secs(20), "{what} never came: {}", self.window.status());
            self.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn press(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            let press = Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
            self.frame(vec![Event::ModifiersChanged(modifiers), press]);
        }
        self.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
    }
}

/// Both ways, copying and moving.
#[test]
#[ignore = "started by another test"]
fn isolated_window() {
    let root = folder_if_isolated();
    let (ours, theirs, lists) = (root.join("ours"), root.join("theirs"), root.join("lists"));
    ["b copied.txt", "c cut.txt", "a folder/in it.txt"].iter().for_each(|name| write(&ours.join(name), name));
    ["d copied.txt", "e cut.txt"].iter().for_each(|name| write(&theirs.join(name), name));
    let mut user = User::new(&ours, &lists);

    // From the window to Explorer. The folder is first in the list.
    for (key, name) in [(Key::C, "a folder"), (Key::C, "b copied.txt"), (Key::X, "c cut.txt")] {
        user.press(Key::ArrowDown, Modifiers::NONE);
        assert_eq!(user.window.selected(), Some(ours.join(name)));
        user.press(key, CTRL);
        assert!(user.window.status().contains("here or in Explorer"), "{}", user.window.status());
        let _shell = Shell::new("paste", std::slice::from_ref(&theirs));
        let file = if name == "a folder" { "a folder/in it.txt" } else { name };
        // Explorer can still be writing it.
        wait(name, || fs::read_to_string(theirs.join(file)).is_ok_and(|text| text == file));
        wait("the end", || ours.join(name).exists() == (key == Key::C));
    }
    assert_eq!(tree(&theirs)["c cut.txt"], "c cut.txt");
    println!("after a cut that Explorer pasted: {:?}", System.read().unwrap().files);

    // From Explorer to the window.
    let before = System.read().unwrap().number;
    let shell = Shell::new("cut", &[theirs.join("e cut.txt")]);
    wait("the clipboard", || System.read().is_ok_and(|content| content.files.is_some() && content.number != before));
    let found = System.read().unwrap();
    assert_eq!((found.text, found.files.unwrap().is_move), (None, true));
    user.press(Key::V, CTRL);
    user.until("the move", |window| window.status() == "Moved “e cut.txt” here.");
    assert!(!theirs.join("e cut.txt").exists() && tree(&ours)["e cut.txt"] == "e cut.txt");
    assert!(System.read().unwrap().files.is_none(), "it can't be pasted twice");
    user.press(Key::Z, CTRL);
    user.until("the undo", |window| window.status() == "Moved “e cut.txt” back.");
    assert!(theirs.join("e cut.txt").exists());
    drop(shell);

    let shell = Shell::new("copy", &[theirs.join("d copied.txt")]);
    wait("the clipboard", || System.read().is_ok_and(|content| content.files.is_some()));
    let files = System.read().unwrap().files.unwrap();
    assert_eq!((files.paths, files.is_move), (vec![theirs.join("d copied.txt")], false));
    drop(shell);
    System.clear(System.read().unwrap().number);
    let shell = Shell::new("copy", &[theirs.join("d copied.txt"), theirs.join("e cut.txt")]);
    wait("the clipboard", || System.read().is_ok_and(|content| content.files.is_some()));
    // Holding the key copies once.
    for _ in 0..4 {
        let key = Event::Key { key: Key::V, physical_key: None, pressed: true, repeat: false, modifiers: CTRL };
        user.frame(vec![Event::ModifiersChanged(CTRL), key]);
        std::thread::sleep(Duration::from_millis(150));
    }
    user.until("the copy", |window| window.status() == "Copied 2 things here.");
    std::thread::sleep(Duration::from_millis(200));
    user.frame(Vec::new());
    assert!(user.window.question().is_none() && theirs.join("d copied.txt").exists());
    assert_eq!(fs::read_dir(&ours).unwrap().count(), 4);
    drop(shell);
}
