//! The system's own window to choose a folder.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ggb_app::open::Owner;
use ggb_app::picker::pick;

/// Shows the real one for a moment, and answers it like a user.
#[cfg(windows)]
#[test]
#[ignore = "shows a window"]
fn windows_shows_it() {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IDCANCEL, IDOK, IsWindowVisible, PostMessageW,
        WM_COMMAND,
    };

    unsafe extern "system" fn look(window: HWND, found: LPARAM) -> i32 {
        let (mut process, mut title) = (0, [0; 40]);
        // SAFETY: all pointers are to live locals, and `found` is the one given below.
        unsafe {
            GetWindowThreadProcessId(window, &mut process);
            let length = GetWindowTextW(window, title.as_mut_ptr(), 40) as usize;
            let is_ours = process == GetCurrentProcessId() && IsWindowVisible(window) != 0;
            if is_ours && String::from_utf16_lossy(&title[..length]) == "Choose a folder" {
                *(found as *mut HWND) = window;
                return 0;
            }
        }
        1
    }

    let start = std::env::temp_dir();
    for (button, chosen) in [(IDCANCEL, None), (IDOK, Some(start.clone()))] {
        let folder = start.clone();
        let user = std::thread::spawn(move || pick(&folder, Owner::default()));
        let since = Instant::now();
        while !user.is_finished() {
            let mut window: HWND = std::ptr::null_mut();
            // SAFETY: only during the call, `window` is written to. Messages can go to any window.
            unsafe {
                EnumWindows(Some(look), &raw mut window as LPARAM);
                if !window.is_null() {
                    std::thread::sleep(Duration::from_millis(500));
                    PostMessageW(window, WM_COMMAND, button as usize, 0);
                }
            }
            assert!(since.elapsed() < Duration::from_secs(30), "it doesn't close");
            std::thread::sleep(Duration::from_millis(100));
        }
        let got: Option<PathBuf> = user.join().unwrap().unwrap();
        let real = |path: &Path| std::fs::canonicalize(path).unwrap();
        assert_eq!(got.as_deref().map(real), chosen.as_deref().map(real));
    }
}

/// Needs a bus of its own: `dbus-run-session -- cargo test --test picker -- --include-ignored`
#[cfg(target_os = "linux")]
mod portal {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU32, Ordering};

    use zbus::blocking::{Connection, connection};
    use zbus::interface;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    use super::*;

    static ANSWER: AtomicU32 = AtomicU32::new(0);

    struct Chooser;

    #[interface(name = "org.freedesktop.portal.FileChooser")]
    impl Chooser {
        async fn open_file(
            &self,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] bus: &zbus::Connection,
            _parent: String,
            _title: String,
            options: HashMap<String, OwnedValue>,
        ) -> OwnedObjectPath {
            assert_eq!(options["directory"].downcast_ref::<bool>(), Ok(true));
            let folder: Vec<u8> = options["current_folder"].try_clone().unwrap().try_into().unwrap();
            assert_eq!(folder, b"/tmp\0");
            let token: String = options["handle_token"].try_clone().unwrap().try_into().unwrap();
            let sender = header.sender().unwrap().trim_start_matches(':').replace('.', "_");
            let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
            let results = HashMap::from([("uris", Value::from(vec!["file:///tmp/a%20b"]))]);
            let body = (ANSWER.load(Ordering::Relaxed), results);
            // Before the call returns, which is allowed.
            let to = header.sender().unwrap().to_owned();
            bus.emit_signal(Some(to), &path[..], "org.freedesktop.portal.Request", "Response", &body).await.unwrap();
            path.try_into().unwrap()
        }
    }

    #[test]
    #[ignore = "needs a bus of its own"]
    fn the_desktop_answers() {
        let started = Instant::now();
        let none = pick(Path::new("/tmp"), Owner::default());
        assert!(none.unwrap_err().to_string().contains("no window for that"), "without a portal");
        let _portal: Connection = connection::Builder::session()
            .unwrap()
            .name("org.freedesktop.portal.Desktop")
            .unwrap()
            .serve_at("/org/freedesktop/portal/desktop", Chooser)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(pick(Path::new("/tmp"), Owner::default()).unwrap(), Some(PathBuf::from("/tmp/a b")));
        ANSWER.store(1, Ordering::Relaxed);
        assert_eq!(pick(Path::new("/tmp"), Owner::default()).unwrap(), None);
        assert!(started.elapsed() < Duration::from_secs(20));
    }
}
