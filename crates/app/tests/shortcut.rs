//! Keys that work in every program, for real, but under other names than those of the app.
#![cfg(windows)]

use std::ptr::null_mut;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use ggb_app::shortcut::{Keys, Shortcut, State, System, listen};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_KEYBOARD, KEYEVENTF_KEYUP, MOD_ALT, MOD_CONTROL, MOD_SHIFT, RegisterHotKey, SendInput,
    UnregisterHotKey, VK_CONTROL, VK_F21, VK_F24, VK_MENU, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, DispatchMessageW, FindWindowW, MSG, PM_REMOVE, PeekMessageW, PostMessageW,
    WM_HOTKEY, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WS_VISIBLE,
};

/// Turns it off again, also after a test that failed.
struct Test(System, String);

impl Test {
    fn new(name: &str) -> Self {
        let name = format!("GGBrowser test {name} {}", std::process::id());
        Self(System::named(&name, env!("CARGO_BIN_EXE_ggb-app").into()), format!("{name} shortcut"))
    }
}

impl Drop for Test {
    fn drop(&mut self) {
        let _ = self.0.set(None);
    }
}

fn keys(text: &str) -> Option<Keys> {
    Some(Keys::read(text).unwrap())
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

#[test]
fn on_and_off() {
    let test = Test::new("on");
    let system = &test.0;
    assert_eq!(system.state(), State::default());
    system.set(None).unwrap();
    // Nothing to do while it is off.
    system.ensure();
    assert_eq!(system.state(), State::default());

    let (first, second) = (keys("Ctrl+Alt+Shift+F20"), keys("Ctrl+Alt+Shift+F22"));
    system.set(first).unwrap();
    assert_eq!(system.state(), State { keys: first, is_waiting: true });
    system.set(second).unwrap();
    assert_eq!(system.state(), State { keys: second, is_waiting: true });
    // The first ones are free again, and the second ones aren't.
    let register = |key: u16| {
        // SAFETY: takes only numbers.
        unsafe { RegisterHotKey(null_mut(), 7, MOD_CONTROL | MOD_ALT | MOD_SHIFT, key.into()) != 0 }
    };
    assert!(register(VK_F21 - 1) && !register(VK_F21 + 1));
    // Those that someone else has are refused, and it stays as it was.
    let why = system.set(first).unwrap_err();
    assert!(why.starts_with("Another program already uses Ctrl+Alt+Shift+F20"), "{why}");
    assert_eq!(system.state(), State { keys: second, is_waiting: true });
    // SAFETY: the same number as above.
    unsafe { UnregisterHotKey(null_mut(), 7) };

    system.set(None).unwrap();
    assert_eq!(system.state(), State::default());
}

/// Presses the keys in the ordinary way. They are ones that no keyboard has, so nothing else reacts.
fn press() {
    let input = |key, flags| {
        let mut input = INPUT { r#type: INPUT_KEYBOARD, ..INPUT::default() };
        input.Anonymous.ki.wVk = key;
        input.Anonymous.ki.dwFlags = flags;
        input
    };
    let all = [VK_CONTROL, VK_MENU, VK_SHIFT, VK_F24];
    let down = all.iter().map(|key| input(*key, 0));
    let inputs: Vec<_> = down.chain(all.iter().rev().map(|key| input(*key, KEYEVENTF_KEYUP))).collect();
    // SAFETY: the number and the size are those of the list.
    let sent = unsafe { SendInput(inputs.len() as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    assert_eq!(sent as usize, inputs.len());
}

/// The waiting program finds the window of the app and calls it.
fn calls(name: &str, press: impl Fn(&str)) {
    let test = Test::new(name);
    // SAFETY: the class is one of Windows, and the texts end with a zero.
    let window = unsafe {
        let class = wide("STATIC");
        let (style, more) = (WS_POPUP | WS_VISIBLE, WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE);
        let nobody = null_mut();
        CreateWindowExW(
            more,
            class.as_ptr(),
            wide("a window").as_ptr(),
            style,
            0,
            0,
            1,
            1,
            nobody,
            nobody,
            nobody,
            null_mut(),
        )
    };
    let (send, called) = channel();
    listen(window, move || send.send(()).unwrap());
    test.0.set(keys("Ctrl+Alt+Shift+F24")).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    for _ in 0..3 {
        press(&test.1);
        let start = Instant::now();
        // The window has to take its messages meanwhile, as that of the app does.
        while called.try_recv().is_err() {
            assert!(start.elapsed() < Duration::from_secs(5), "nobody called");
            let mut message = MSG::default();
            // SAFETY: the pointer is to a live local.
            while unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) } != 0 {
                unsafe { DispatchMessageW(&message) };
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        println!("called after {:?}", start.elapsed());
    }
    // SAFETY: our own window.
    unsafe { DestroyWindow(window) };
}

#[test]
fn calls_the_window() {
    calls("calls", |waiting| {
        // SAFETY: the text ends with a zero, and the message is only posted.
        unsafe {
            let waiting = FindWindowW(null_mut(), wide(waiting).as_ptr());
            assert!(!waiting.is_null() && PostMessageW(waiting, WM_HOTKEY, 1, 0) != 0);
        }
    });
}

#[test]
#[ignore = "presses keys on the real keyboard"]
fn real_keys() {
    calls("real", |_| press());
}
