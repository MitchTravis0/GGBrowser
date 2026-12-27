//! What other programs do with our files: choosing a program for one, showing the properties, and terminals.

use std::io;
use std::path::{Path, PathBuf};

use crate::open::Owner;

/// All of them may wait for the user or for a slow program, so call them on a thread of their own.
pub trait Desktop: Send + Sync {
    /// Asks the user for a program and opens the file with it. `false` if they decided against it, or if that isn't
    /// known.
    fn open_with(&self, file: &Path, owner: Owner) -> io::Result<bool>;
    /// On Windows this takes until they are closed.
    fn properties(&self, paths: &[PathBuf], owner: Owner) -> io::Result<()>;
    fn terminal(&self, folder: &Path) -> io::Result<()>;
}

/// What Windows or the desktop has for it.
pub struct System;

#[cfg(windows)]
impl Desktop for System {
    fn open_with(&self, file: &Path, owner: Owner) -> io::Result<bool> {
        use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
        use windows::Win32::UI::Shell::{
            OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OAIF_REGISTER_EXT, OPENASINFO, SHOpenWithDialog,
        };
        use windows_core::{HSTRING, PCWSTR};

        crate::open::check(file)?;
        let name = HSTRING::from(file);
        let about = OPENASINFO {
            pcszFile: PCWSTR(name.as_ptr()),
            // Windows also offers to always use that program.
            oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT | OAIF_EXEC,
            ..OPENASINFO::default()
        };
        // SAFETY: the name lives until after the call.
        match with_com(|| unsafe { SHOpenWithDialog(Some(HWND(owner.number() as _)), &about) }) {
            // Windows 11 says this also when the user closes the window.
            Ok(()) => Ok(false),
            Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => Ok(false),
            Err(error) => Err(io::Error::other(error.message())),
        }
    }

    fn properties(&self, paths: &[PathBuf], _: Owner) -> io::Result<()> {
        use windows::Win32::System::Com::IDataObject;
        use windows::Win32::UI::Shell::{
            BHID_DataObject, ILCreateFromPathW, ILFree, SHCreateShellItemArrayFromIDLists, SHMultiFileProperties,
            SHOP_FILEPATH, SHObjectProperties,
        };
        use windows_core::{Error, HSTRING, PCWSTR};

        paths.iter().try_for_each(|path| crate::open::check(path))?;
        // Without our window, or they would be in front of it all the time.
        with_com(|| {
            while_shown(|| {
                if let [path] = paths {
                    // SAFETY: the name lives until after the call.
                    let done =
                        unsafe { SHObjectProperties(None, SHOP_FILEPATH, &HSTRING::from(&**path), PCWSTR::null()) };
                    return if done.as_bool() { Ok(()) } else { Err(Error::from_thread()) };
                }
                // SAFETY: the names live until after the calls, and the lists are freed once nothing needs them.
                unsafe {
                    let lists: Vec<_> = paths.iter().map(|path| ILCreateFromPathW(&HSTRING::from(&**path))).collect();
                    let show = || {
                        if lists.iter().any(|list| list.is_null()) {
                            return Err(Error::from_thread());
                        }
                        let lists: Vec<_> = lists.iter().map(|list| list.cast_const()).collect();
                        let items = SHCreateShellItemArrayFromIDLists(&lists)?;
                        let data: IDataObject = items.BindToHandler(None, &BHID_DataObject)?;
                        SHMultiFileProperties(&data, 0)
                    };
                    let result = show();
                    lists.into_iter().for_each(|list| ILFree(Some(list)));
                    result
                }
            })
        })
        .map_err(|error| io::Error::other(error.message()))
    }

    fn terminal(&self, folder: &Path) -> io::Result<()> {
        use std::os::windows::process::CommandExt;
        use std::process::Command;

        use windows_sys::Win32::System::Threading::CREATE_NEW_CONSOLE;

        crate::open::check(folder)?;
        // By their full paths, so that no program of that name elsewhere is started. The folder isn't given as text,
        // because a semicolon in it would mean something to Windows Terminal.
        let variable = |name| std::env::var_os(name).map(PathBuf::from).ok_or(io::ErrorKind::NotFound);
        if let Ok(own) = variable("LOCALAPPDATA") {
            let terminal = own.join(r"Microsoft\WindowsApps\wt.exe");
            if Command::new(terminal).args(["-d", "."]).current_dir(folder).spawn().is_ok() {
                return Ok(());
            }
        }
        let shell = variable("SystemRoot")?.join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        Command::new(shell).current_dir(folder).creation_flags(CREATE_NEW_CONSOLE).spawn().map(|_| ())
    }
}

/// Windows shows properties on threads of its own, which ask this one about the files. So this waits until they are
/// closed, and answers.
#[cfg(windows)]
fn while_shown(show: impl FnOnce() -> windows_core::Result<()>) -> windows_core::Result<()> {
    use std::ptr::null_mut;
    use std::sync::atomic::{AtomicI32, Ordering};

    use windows::Win32::UI::Shell::{SHCreateThreadRef, SHSetThreadRef};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage,
    };

    // Those threads count themselves in here while they live, which can be longer than we wait after an error.
    let count: &'static AtomicI32 = Box::leak(Box::new(AtomicI32::new(0)));
    let mut own = None;
    // SAFETY: the count stays for ever, and the messages are for windows of this thread.
    unsafe {
        SHCreateThreadRef(count.as_ptr(), &mut own)?;
        SHSetThreadRef(own.as_ref())?;
        let result = show();
        while count.load(Ordering::SeqCst) > 1 {
            MsgWaitForMultipleObjects(0, null_mut(), 0, 200, QS_ALLINPUT);
            let mut message = MSG::default();
            while PeekMessageW(&mut message, null_mut(), 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        SHSetThreadRef(None::<&windows_core::IUnknown>)?;
        result
    }
}

/// Opens COM on this thread for as long as that takes.
#[cfg(windows)]
fn with_com<T>(work: impl FnOnce() -> T) -> T {
    use windows::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };

    // SAFETY: only closed if it was opened, and after everything that needs it.
    unsafe {
        let ready = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        let result = work();
        if ready {
            CoUninitialize();
        }
        result
    }
}

#[cfg(not(windows))]
impl Desktop for System {
    fn open_with(&self, file: &Path, _: Owner) -> io::Result<bool> {
        use zbus::zvariant::{Fd, Value};

        // Opening a pipe would wait for ever.
        if !std::fs::metadata(file)?.is_file() {
            return Err(io::Error::other("this isn't an ordinary file"));
        }
        let open = std::fs::File::open(file)?;
        let (code, _) = crate::portal::ask("OpenURI", |portal, mut options| {
            options.insert("ask", Value::from(true));
            options.insert("writable", Value::from(true));
            portal.call_method("OpenFile", &("", Fd::from(&open), options)).map(|_| ())
        })?;
        match code {
            0 => Ok(true),
            1 => Ok(false),
            _ => Err(io::Error::other("the desktop could not open it")),
        }
    }

    fn properties(&self, paths: &[PathBuf], _: Owner) -> io::Result<()> {
        paths.iter().try_for_each(|path| std::fs::symlink_metadata(path).map(|_| ()))?;
        let addresses: Vec<_> = paths.iter().map(|path| crate::portal::address_of(path)).collect();
        const MANAGER: &str = "org.freedesktop.FileManager1";
        zbus::blocking::Connection::session()
            .and_then(|bus| {
                let place = "/org/freedesktop/FileManager1";
                bus.call_method(Some(MANAGER), place, Some(MANAGER), "ShowItemProperties", &(addresses, ""))
            })
            .map(|_| ())
            .map_err(|error| io::Error::other(format!("this desktop has no window for that ({error})")))
    }

    fn terminal(&self, folder: &Path) -> io::Result<()> {
        std::fs::read_dir(folder)?;
        start_first(&terminals(std::env::var_os("TERMINAL"), folder), folder)
    }
}

#[cfg(not(windows))]
type Program = (std::ffi::OsString, Vec<std::ffi::OsString>);

/// What the user or the desktop chose comes first. Most start in the folder that they are started from. Those with
/// a single process for all windows need to be told.
#[cfg(not(windows))]
fn terminals(chosen: Option<std::ffi::OsString>, folder: &Path) -> Vec<Program> {
    let known: [(&str, &[&str], Option<&str>); 14] = [
        ("xdg-terminal-exec", &[], None),
        ("ptyxis", &["--new-window"], Some("--working-directory=")),
        ("gnome-terminal", &[], Some("--working-directory=")),
        ("kgx", &[], Some("--working-directory=")),
        ("konsole", &[], None),
        ("xfce4-terminal", &[], Some("--working-directory=")),
        ("ghostty", &[], Some("--working-directory=")),
        ("alacritty", &[], None),
        ("kitty", &[], None),
        ("foot", &[], None),
        ("wezterm", &["start", "--cwd", "."], None),
        ("tilix", &[], Some("--working-directory=")),
        ("x-terminal-emulator", &[], None),
        ("xterm", &[], None),
    ];
    let known = known.into_iter().map(|(name, words, flag)| {
        let place = flag.map(|flag| {
            let mut word = std::ffi::OsString::from(flag);
            word.push(folder);
            word
        });
        (name.into(), words.iter().map(Into::into).chain(place).collect())
    });
    chosen.filter(|name| !name.is_empty()).map(|name| (name, Vec::new())).into_iter().chain(known).collect()
}

/// Starts the first that is installed and doesn't fail at once.
#[cfg(not(windows))]
fn start_first(programs: &[Program], folder: &Path) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::Duration;

    for (name, words) in programs {
        let mut command = Command::new(name);
        command.args(words).current_dir(folder).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        // So that it stays when we are stopped with Ctrl+C.
        let Ok(mut child) = command.process_group(0).spawn() else { continue };
        let mut ended = None;
        for _ in 0..25 {
            ended = child.try_wait()?;
            if ended.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if ended.is_none_or(|status| status.success()) {
            // An ended program stays in the list until someone asks how it went.
            std::thread::spawn(move || child.wait());
            return Ok(());
        }
    }
    Err(io::Error::other("no terminal was found. Name yours in the variable TERMINAL"))
}

#[cfg(all(test, not(windows)))]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn the_first_terminal_that_works() {
        let folder = std::env::temp_dir().join(format!("ggb-terminal-{}", std::process::id()));
        let place = folder.join("a; b $(c)");
        fs::create_dir_all(&place).unwrap();
        let program = |name: &str, text: &str| {
            let path = folder.join(name);
            fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            (path.into_os_string(), vec!["x y".into()])
        };
        let broken = program("broken", "exit 1");
        let good = program("good", "pwd > \"$0.txt\"; echo \"$1\" >> \"$0.txt\"");
        let missing = (folder.join("missing").into_os_string(), Vec::new());
        start_first(&[missing.clone(), broken.clone(), good], &place).unwrap();
        assert_eq!(fs::read_to_string(folder.join("good.txt")).unwrap(), format!("{}\nx y\n", place.display()));
        assert!(start_first(&[missing, broken], &place).unwrap_err().to_string().contains("no terminal"));
        fs::remove_dir_all(&folder).unwrap();

        let names = |chosen: Option<&str>| terminals(chosen.map(Into::into), Path::new("/a b"));
        assert_eq!(names(Some("mine"))[0], ("mine".into(), Vec::new()));
        assert_eq!(names(Some(""))[0].0, "xdg-terminal-exec");
        assert_eq!(names(None)[1].1, ["--new-window", "--working-directory=/a b"]);
    }
}
