//! Keys that open the search from any program.
//!
//! On Windows a second copy of the app waits for them. It has no window, and starts when the user signs in. Only if the
//! user wants that. On Linux the desktop does it, because programs there can't hear keys that are meant for others.

use std::fmt;

use eframe::egui::{Key, Modifiers};

#[cfg(windows)]
pub use windows::{System, listen, wait};

/// Some keys held together, such as `Ctrl+Alt+F`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Keys {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// A letter, a digit, a space, or 1 to 24 for the function keys.
    key: u8,
}

impl Keys {
    pub const USUAL: Self = Self { ctrl: true, alt: true, shift: false, key: b'F' };

    /// `None` if other programs need these keys themselves, or Windows doesn't give them away.
    fn new(ctrl: bool, alt: bool, shift: bool, key: u8) -> Option<Self> {
        let is_function = (1..=24).contains(&key);
        let is_known = is_function || key.is_ascii_uppercase() || key.is_ascii_digit() || key == b' ';
        // One of them alone is what programs use for their own keys: Ctrl+F, Alt+F4, Shift+F10.
        let held = [ctrl, alt, shift].into_iter().filter(|held| *held).count();
        (is_known && held >= 2).then_some(Self { ctrl, alt, shift, key })
    }

    pub fn read(text: &str) -> Option<Self> {
        let (mut ctrl, mut alt, mut shift, mut key) = (false, false, false, None);
        for part in text.split('+') {
            match part.to_ascii_lowercase().as_str() {
                "ctrl" => ctrl = true,
                "alt" => alt = true,
                "shift" => shift = true,
                _ if key.is_some() => return None,
                "space" => key = Some(b' '),
                part if part.len() == 1 => key = Some(part.as_bytes()[0].to_ascii_uppercase()),
                part => key = Some(part.strip_prefix('f')?.parse().ok().filter(|number| (1..=24).contains(number))?),
            }
        }
        Self::new(ctrl, alt, shift, key?)
    }

    /// Those that were pressed in our window.
    pub fn pressed(modifiers: Modifiers, key: Key) -> Option<Self> {
        let key = match key.name() {
            "Space" => b' ',
            name if name.len() == 1 => name.as_bytes()[0],
            name => name.strip_prefix('F')?.parse().ok().filter(|number| (1..=24).contains(number))?,
        };
        Self::new(modifiers.ctrl, modifiers.alt, modifiers.shift, key)
    }
}

impl fmt::Display for Keys {
    fn fmt(&self, out: &mut fmt::Formatter) -> fmt::Result {
        for (held, name) in [(self.ctrl, "Ctrl+"), (self.alt, "Alt+"), (self.shift, "Shift+")] {
            if held {
                out.write_str(name)?;
            }
        }
        match self.key {
            b' ' => out.write_str("Space"),
            number @ 1..=24 => write!(out, "F{number}"),
            key => write!(out, "{}", char::from(key)),
        }
    }
}

/// How it is now.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct State {
    /// `None` if it is off.
    pub keys: Option<Keys>,
    /// Whether something waits for the keys right now.
    pub is_waiting: bool,
}

/// Turns the keys on and off. Can take a moment.
pub trait Shortcut: Send + Sync {
    fn state(&self) -> State;

    /// If it doesn't work, everything stays as it was, and it says why.
    fn set(&self, keys: Option<Keys>) -> Result<(), String>;

    /// Waits for the keys again if they are on, such as after an update.
    fn ensure(&self);
}

#[cfg(windows)]
mod windows {
    use std::io;
    use std::process::{Command, Stdio};
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, ERROR_SUCCESS, GetLastError, HWND, LPARAM};
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey, VK_F1,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, CreateWindowExW, DispatchMessageW, EnumWindows, FindWindowW, GetMessageW, GetPropW,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, MSG, PostMessageW, RegisterWindowMessageW, SW_RESTORE,
        SetForegroundWindow, SetPropW, ShowWindowAsync, WM_CLOSE, WM_HOTKEY, WS_POPUP,
    };

    use super::{Keys, Shortcut, State};

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// How long the waiting program may take to start or to end.
    const PATIENCE: Duration = Duration::from_secs(5);

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// The name of our entry among the programs that start with Windows, and of the waiting window. The installer knows
    /// both. Tests take other names.
    #[derive(Clone, Debug)]
    pub struct System {
        entry: String,
        window: String,
        /// The program that waits.
        program: std::path::PathBuf,
    }

    impl System {
        pub fn new() -> io::Result<Self> {
            Ok(Self {
                entry: "GGBrowser".into(),
                window: "GGBrowser shortcut".into(),
                program: std::env::current_exe()?,
            })
        }

        /// For tests, which must not touch the real ones.
        pub fn named(name: &str, program: std::path::PathBuf) -> Self {
            Self { entry: name.into(), window: format!("{name} shortcut"), program }
        }

        fn waiting(&self) -> HWND {
            // SAFETY: the name ends with a zero, and no class means any.
            unsafe { FindWindowW(null(), wide(&self.window).as_ptr()) }
        }

        fn wait_until(&self, is_there: bool) -> bool {
            let start = Instant::now();
            while self.waiting().is_null() == is_there {
                if start.elapsed() > PATIENCE {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            true
        }

        fn stop(&self) -> bool {
            let window = self.waiting();
            // SAFETY: only posts a message. The window may be gone already.
            window.is_null() || unsafe { PostMessageW(window, WM_CLOSE, 0, 0) } != 0 && self.wait_until(false)
        }

        fn start(&self, keys: Keys) -> bool {
            let mut command = Command::new(&self.program);
            command.args(["--wait", &keys.to_string()]);
            if self.entry != "GGBrowser" {
                command.env("GGB_SHORTCUT_NAME", &self.window);
            }
            command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            if let Some(folder) = self.program.parent() {
                // Not the open folder, which couldn't be deleted then.
                command.current_dir(folder);
            }
            command.spawn().is_ok() && self.wait_until(true)
        }

        fn write(&self, keys: Option<Keys>) -> io::Result<()> {
            let (key, name) = (wide(RUN), wide(&self.entry));
            let done = match keys {
                Some(keys) => {
                    let text = wide(&format!("\"{}\" --wait {keys}", self.program.display()));
                    let size = (text.len() * 2) as u32;
                    // SAFETY: the texts end with a zero and live long enough, and the size is that of the text.
                    unsafe {
                        let text = text.as_ptr().cast();
                        RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, text, size)
                    }
                }
                // SAFETY: as above.
                None => match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) } {
                    windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND => ERROR_SUCCESS,
                    done => done,
                },
            };
            if done == ERROR_SUCCESS { Ok(()) } else { Err(io::Error::from_raw_os_error(done as i32)) }
        }

        fn entry(&self) -> Option<String> {
            let mut text = [0u16; 1024];
            let mut size = size_of_val(&text) as u32;
            // SAFETY: the texts end with a zero, and the size is that of the buffer.
            let done = unsafe {
                let (key, name) = (wide(RUN), wide(&self.entry));
                let to = text.as_mut_ptr().cast();
                let kind = RRF_RT_REG_SZ;
                RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), kind, null_mut(), to, &mut size)
            };
            let length = text.iter().position(|unit| *unit == 0)?;
            (done == ERROR_SUCCESS).then(|| String::from_utf16_lossy(&text[..length]))
        }
    }

    impl Shortcut for System {
        fn state(&self) -> State {
            let entry = self.entry();
            let keys = entry.as_deref().and_then(|entry| Keys::read(entry.rsplit_once(" --wait ")?.1));
            State { keys, is_waiting: !self.waiting().is_null() }
        }

        fn set(&self, keys: Option<Keys>) -> Result<(), String> {
            let before = self.state();
            if !self.stop() {
                return Err("The program that waits for the keys doesn't end.".into());
            }
            let back = |why: String| {
                let _ = self.write(before.keys);
                if let Some(keys) = before.keys.filter(|_| before.is_waiting) {
                    self.start(keys);
                }
                Err(why)
            };
            // Only a try, to hear about it here.
            if let Some(keys) = keys
                && let Err(why) = Registered::new(null_mut(), keys)
            {
                return back(why);
            }
            if let Err(error) = self.write(keys) {
                return back(format!("Windows didn't save it: {error}"));
            }
            match keys {
                Some(keys) if !self.start(keys) => back("The program that waits for the keys didn't start.".into()),
                _ => Ok(()),
            }
        }

        fn ensure(&self) {
            let State { keys: Some(keys), is_waiting: false } = self.state() else { return };
            // The program may be somewhere else now.
            if self.write(Some(keys)).is_ok() {
                self.start(keys);
            }
        }
    }

    /// Keys that Windows tells us about, as long as it lives. On the thread that made it.
    struct Registered(HWND);

    impl Registered {
        fn new(window: HWND, keys: Keys) -> Result<Self, String> {
            let mut held = MOD_NOREPEAT;
            for (is_held, one) in [(keys.ctrl, MOD_CONTROL), (keys.alt, MOD_ALT), (keys.shift, MOD_SHIFT)] {
                held |= if is_held { one } else { 0 };
            }
            // Letters, digits and the space have their own number as key.
            let key = if keys.key <= 24 { u32::from(VK_F1) + u32::from(keys.key) - 1 } else { keys.key.into() };
            // SAFETY: takes only numbers and our window, or none.
            if unsafe { RegisterHotKey(window, 1, held, key) } != 0 {
                return Ok(Self(window));
            }
            // SAFETY: always safe.
            Err(match unsafe { GetLastError() } {
                ERROR_HOTKEY_ALREADY_REGISTERED => format!("Another program already uses {keys}. Press other keys."),
                error => format!("{keys} can't be used: {}", io::Error::from_raw_os_error(error as i32)),
            })
        }
    }

    impl Drop for Registered {
        fn drop(&mut self) {
            // SAFETY: the same window and number as before.
            unsafe { UnregisterHotKey(self.0, 1) };
        }
    }

    /// A window that nobody sees, for messages.
    fn hidden(name: &str) -> HWND {
        let (class, name) = (wide("STATIC"), wide(name));
        // SAFETY: the texts end with a zero, and the class is one of Windows.
        unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                name.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                null_mut(),
                null(),
            )
        }
    }

    /// Passes on every message until `done` is told to stop.
    fn messages(mut take: impl FnMut(&MSG) -> bool) {
        let mut message = MSG::default();
        // SAFETY: the pointer is to a live local.
        while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
            if !take(&message) {
                return;
            }
            // SAFETY: the message is one from Windows.
            unsafe { DispatchMessageW(&message) };
        }
    }

    /// The message to a window of ours that it is wanted.
    fn call() -> u32 {
        // SAFETY: the text ends with a zero. The number is the same for all programs until Windows ends.
        unsafe { RegisterWindowMessageW(wide("GGBrowser search from anywhere").as_ptr()) }
    }

    /// On the window of the app, the one that takes its calls.
    const LISTENER: &str = "GGBrowser listener";

    /// Waits for the keys, and calls the app each time. Returns when told to end, or if the keys are taken.
    pub fn wait(keys: Keys) -> Result<(), String> {
        let name = std::env::var("GGB_SHORTCUT_NAME").unwrap_or_else(|_| "GGBrowser shortcut".into());
        // Before the window, so that nobody finds a window that doesn't work.
        let taken = |window| Registered::new(window, keys);
        drop(taken(null_mut())?);
        let window = hidden(&name);
        let _registered = taken(window)?;
        messages(|message| {
            if message.message == WM_HOTKEY && !call_window() {
                start_app();
            }
            message.message != WM_CLOSE
        });
        Ok(())
    }

    fn start_app() {
        let Ok(program) = std::env::current_exe() else { return };
        let mut command = Command::new(&program);
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if let Ok(child) = command.spawn() {
            // SAFETY: takes only a number.
            unsafe { AllowSetForegroundWindow(child.id()) };
        }
    }

    /// Calls the window of the app that was used last. `false` if there is none.
    fn call_window() -> bool {
        unsafe extern "system" fn look(window: HWND, found: LPARAM) -> i32 {
            // SAFETY: Windows passes on what `EnumWindows` got, which is a live pair, and a window.
            unsafe {
                let listener = GetPropW(window, wide(LISTENER).as_ptr());
                if listener.is_null() || IsWindowVisible(window) == 0 {
                    return 1;
                }
                *(found as *mut (HWND, HWND)) = (window, listener);
            }
            0
        }
        let mut found: (HWND, HWND) = (null_mut(), null_mut());
        // SAFETY: the pair lives until it returns. The windows come from the front to the back.
        unsafe { EnumWindows(Some(look), &raw mut found as LPARAM) };
        let (window, listener) = found;
        if window.is_null() {
            return false;
        }
        let mut process = 0;
        // SAFETY: a window that is gone by now only makes these fail.
        unsafe {
            GetWindowThreadProcessId(window, &mut process);
            // Only the program that got the keys may choose who comes to the front.
            AllowSetForegroundWindow(process);
            PostMessageW(listener, call(), 0, 0) != 0
        }
    }

    /// Brings this window to the front whenever the keys are pressed, and tells about it from another thread.
    pub fn listen(window: *mut core::ffi::c_void, called: impl Fn() + Send + 'static) {
        let number = window as usize;
        std::thread::spawn(move || {
            let window = number as HWND;
            let listener = hidden(LISTENER);
            let call = call();
            // SAFETY: our own windows, and the text ends with a zero.
            if listener.is_null() || unsafe { SetPropW(window, wide(LISTENER).as_ptr(), listener) } == 0 {
                return;
            }
            messages(|message| {
                if message.message == call {
                    // SAFETY: takes only our own window.
                    unsafe {
                        if IsIconic(window) != 0 {
                            ShowWindowAsync(window, SW_RESTORE);
                        }
                        SetForegroundWindow(window);
                    }
                    called();
                }
                true
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_as_text() {
        for text in ["Ctrl+Alt+F", "Ctrl+Shift+Space", "Alt+Shift+F12", "Ctrl+Alt+Shift+F24", "Ctrl+Alt+7"] {
            assert_eq!(Keys::read(text).unwrap().to_string(), text);
        }
        assert_eq!(Keys::read("alt+CTRL+f"), Some(Keys::USUAL));
        // `Ctrl+Alt+Ä` and the like are different keys on every keyboard.
        for text in ["", "F", "Ctrl+F", "Alt+F4", "Shift+F10", "Ctrl+Alt", "Ctrl+Alt+F25", "Ctrl+Alt+F0", "Ctrl+Alt+ä"]
        {
            assert_eq!(Keys::read(text), None, "{text}");
        }
        for text in ["Ctrl+Alt+A+B", "Ctrl+Alt+Del", "Ctrl+Alt+.", "Ctrl+Alt+", "Ctrl+Alt+F1 --folder x"] {
            assert_eq!(Keys::read(text), None, "{text}");
        }
        let both = Modifiers::CTRL | Modifiers::ALT;
        assert_eq!(Keys::pressed(both, Key::F), Some(Keys::USUAL));
        assert_eq!(Keys::pressed(both, Key::F5), Keys::read("Ctrl+Alt+F5"));
        assert_eq!(Keys::pressed(both, Key::Space), Keys::read("Ctrl+Alt+Space"));
        assert_eq!(Keys::pressed(both, Key::Num3), Keys::read("Ctrl+Alt+3"));
        for key in [Key::Enter, Key::Tab, Key::Escape, Key::Period, Key::ArrowUp] {
            assert_eq!(Keys::pressed(both, key), None, "{key:?}");
        }
        assert_eq!(Keys::pressed(Modifiers::CTRL, Key::F), None);
    }
}
