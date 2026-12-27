//! What Windows or the desktop shows for files, for real.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ggb_app::desktop::{Desktop, System};
use ggb_app::open::Owner;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let base = std::path::absolute(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let path = base.join(format!("target-desktop-{name}-{}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wait<T>(what: &str, look: impl Fn() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(start.elapsed() < Duration::from_secs(15), "never: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(windows)]
mod windows_itself {
    use std::ffi::OsStr;

    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE,
    };

    use super::*;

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

    #[test]
    #[ignore = "shows windows"]
    fn properties() {
        let folder = Folder::new("properties");
        let one = folder.0.join("one; ä.txt");
        let two = folder.0.join("two.txt");
        [&one, &two].into_iter().for_each(|path| std::fs::write(path, "text").unwrap());
        let other = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let cases = [vec![one.clone()], vec![folder.0.clone()], vec![one.clone(), two], vec![one.clone(), other]];
        for paths in cases {
            let list = paths.clone();
            let shown = std::thread::spawn(move || System.properties(&list, Owner::default()));
            let (window, title) = wait("the window", || windows().into_iter().find(|(_, title)| !title.is_empty()));
            println!("{title}");
            std::thread::sleep(Duration::from_millis(800));
            assert!(windows().iter().any(|(one, _)| *one == window), "it closed by itself");
            // Without the extension, if Explorer hides those.
            let name = paths[0].file_stem().and_then(OsStr::to_str).unwrap();
            assert!(title.contains(name), "{title}");
            // SAFETY: messages can go to any window, and this one is ours.
            unsafe { PostMessageW(window as HWND, WM_CLOSE, 0, 0) };
            wait("the end of it", || windows().is_empty().then_some(()));
            shown.join().unwrap().unwrap();
        }
        // Windows would show those of another file.
        for bad in [folder.0.join("two.txt "), folder.0.join("missing")] {
            assert!(System.properties(&[one.clone(), bad.clone()], Owner::default()).is_err(), "{bad:?}");
            assert!(System.open_with(&bad, Owner::default()).is_err(), "{bad:?}");
            assert!(System.terminal(&bad).is_err(), "{bad:?}");
        }
    }

    /// `GGB_SHOW=terminal` or `with`, for a look by eye.
    #[test]
    #[ignore = "leaves a window open"]
    fn show() {
        let folder = PathBuf::from(std::env::var_os("GGB_SHOW_FOLDER").expect("set GGB_SHOW_FOLDER"));
        match std::env::var("GGB_SHOW").as_deref() {
            Ok("terminal") => System.terminal(&folder).unwrap(),
            Ok("several") => {
                let paths = ["one.txt", "two.txt"].map(|name| folder.join(name));
                System.properties(&paths, Owner::default()).unwrap();
            }
            _ => println!("{:?}", System.open_with(&folder.join("one.txt"), Owner::default())),
        }
    }
}

/// Needs a bus of its own: `dbus-run-session -- cargo test --test desktop -- --include-ignored`
#[cfg(target_os = "linux")]
mod desktop {
    use std::collections::HashMap;
    use std::io::Read;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};

    use zbus::blocking::connection;
    use zbus::interface;
    use zbus::zvariant::{OwnedFd, OwnedObjectPath, OwnedValue, Value};

    use super::*;

    static ANSWER: AtomicU32 = AtomicU32::new(0);
    static SHOWN: Mutex<Vec<String>> = Mutex::new(Vec::new());

    struct Opener;

    #[interface(name = "org.freedesktop.portal.OpenURI")]
    impl Opener {
        async fn open_file(
            &self,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] bus: &zbus::Connection,
            _parent: String,
            file: OwnedFd,
            options: HashMap<String, OwnedValue>,
        ) -> OwnedObjectPath {
            assert_eq!(options["ask"].downcast_ref::<bool>(), Ok(true));
            let mut text = String::new();
            std::fs::File::from(std::os::fd::OwnedFd::from(file)).read_to_string(&mut text).unwrap();
            assert_eq!(text, "text");
            let token: String = options["handle_token"].try_clone().unwrap().try_into().unwrap();
            let sender = header.sender().unwrap().trim_start_matches(':').replace('.', "_");
            let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
            let body = (ANSWER.load(Ordering::Relaxed), HashMap::<&str, Value>::new());
            let to = header.sender().unwrap().to_owned();
            bus.emit_signal(Some(to), &path[..], "org.freedesktop.portal.Request", "Response", &body).await.unwrap();
            path.try_into().unwrap()
        }
    }

    struct Manager;

    #[interface(name = "org.freedesktop.FileManager1")]
    impl Manager {
        async fn show_item_properties(&self, addresses: Vec<String>, _startup: String) {
            SHOWN.lock().unwrap().extend(addresses);
        }
    }

    #[test]
    #[ignore = "needs a bus of its own"]
    fn the_desktop_answers() {
        let folder = Folder::new("bus");
        let file = folder.0.join("a #1.txt");
        std::fs::write(&file, "text").unwrap();
        let open = || System.open_with(&file, Owner::default());
        let properties = || System.properties(std::slice::from_ref(&file), Owner::default());
        for error in [open().unwrap_err(), properties().unwrap_err()] {
            assert!(error.to_string().contains("no window for that"), "{error}");
        }
        let _portal = connection::Builder::session()
            .and_then(|bus| bus.name("org.freedesktop.portal.Desktop"))
            .and_then(|bus| bus.name("org.freedesktop.FileManager1"))
            .and_then(|bus| bus.serve_at("/org/freedesktop/portal/desktop", Opener))
            .and_then(|bus| bus.serve_at("/org/freedesktop/FileManager1", Manager))
            .and_then(|bus| bus.build())
            .unwrap();
        assert!(open().unwrap());
        ANSWER.store(1, Ordering::Relaxed);
        assert!(!open().unwrap());
        ANSWER.store(2, Ordering::Relaxed);
        assert!(open().is_err());
        properties().unwrap();
        let shown = wait("the properties", || SHOWN.lock().unwrap().first().cloned());
        assert!(shown.starts_with("file:///") && shown.ends_with("/a%20%231.txt"), "{shown}");
        assert!(System.open_with(&folder.0, Owner::default()).is_err(), "a folder");
    }
}
