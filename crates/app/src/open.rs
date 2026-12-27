//! Opens files with their usual program, as Explorer would. Programs and scripts run.

use std::io;
use std::path::Path;

/// The window that questions from the system belong to.
#[derive(Clone, Copy, Default)]
pub struct Owner(#[cfg_attr(not(windows), allow(dead_code))] usize);

impl Owner {
    /// Must be called on the thread of the window.
    #[cfg(windows)]
    pub fn this_window() -> Self {
        // SAFETY: takes nothing, and may return null, which is allowed later.
        Self(unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow() } as usize)
    }

    #[cfg(not(windows))]
    pub fn this_window() -> Self {
        Self(0)
    }

    /// As Windows calls it, or 0.
    #[cfg(windows)]
    pub(crate) fn number(self) -> usize {
        self.0
    }
}

/// Waits until the program was started, or the user has answered what Windows asks first. Call this on a thread of
/// its own. `false` if the user decided against it.
#[cfg(windows)]
pub fn open(file: &Path, owner: Owner) -> io::Result<bool> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null;

    use windows_sys::Win32::Foundation::ERROR_CANCELLED;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    check(file)?;
    let wide = |path: &Path| path.as_os_str().encode_wide().chain([0]).collect::<Vec<u16>>();
    let (name, folder) = (wide(file), file.parent().map(wide));
    // No verb means what a double click does. Without `SEE_MASK_NOZONECHECKS` Windows warns about downloaded files,
    // and without `SEE_MASK_FLAG_NO_UI` it asks which program to use if there is no usual one.
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        // This thread ends right after.
        fMask: SEE_MASK_NOASYNC,
        hwnd: owner.0 as _,
        lpFile: name.as_ptr(),
        lpDirectory: folder.as_ref().map_or(null(), |folder| folder.as_ptr()),
        nShow: SW_SHOWNORMAL,
        ..SHELLEXECUTEINFOW::default()
    };
    // SAFETY: all pointers are to texts that end with a zero and live until after the call. COM is only
    // closed if it was opened.
    unsafe {
        let ready = CoInitializeEx(null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32) >= 0;
        let done = ShellExecuteExW(&mut info) != 0;
        let error = io::Error::last_os_error();
        if ready {
            CoUninitialize();
        }
        match error.raw_os_error() {
            _ if done => Ok(true),
            Some(code) if code as u32 == ERROR_CANCELLED => Ok(false),
            _ => Err(error),
        }
    }
}

/// Refuses names that Windows would change into another one. A file `setup.exe` could be next to `setup.exe `.
#[cfg(windows)]
pub(crate) fn check(file: &Path) -> io::Result<()> {
    if std::path::absolute(file)?.as_os_str() != file.as_os_str() {
        return Err(io::Error::other("Windows can't open files with such a name"));
    }
    std::fs::symlink_metadata(crate::folder::literal(file)).map(|_| ())
}

#[cfg(not(windows))]
pub fn open(file: &Path, _: Owner) -> io::Result<bool> {
    use std::process::{Command, Stdio};

    std::fs::symlink_metadata(file)?;
    let mut command = Command::new("xdg-open");
    command.arg(file).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Some(folder) = file.parent() {
        command.current_dir(folder);
    }
    let status = command.status().map_err(|error| match error.kind() {
        io::ErrorKind::NotFound => io::Error::other("xdg-open is not installed"),
        _ => error,
    })?;
    match status.code() {
        Some(0) => Ok(true),
        Some(3) => Err(io::Error::other("no program for this kind of file")),
        _ => Err(io::Error::other("the system could not open it")),
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn names_that_windows_would_change_are_refused() {
        for name in [r"C:\no such folder\setup.exe ", r"C:\no such folder\setup.exe.", r"C:\no such folder\..\a", "a"] {
            assert!(check(Path::new(name)).unwrap_err().to_string().contains("such a name"), "{name}");
        }
        assert_eq!(check(Path::new(r"C:\no such folder\setup.exe")).unwrap_err().kind(), io::ErrorKind::NotFound);
    }
}

/// Shows the Recycle Bin, or the trash on Linux, in the program that the system has for it.
pub fn show_trash() -> io::Result<()> {
    let mut command = if cfg!(windows) {
        let windows = std::env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?;
        let mut command = std::process::Command::new(Path::new(&windows).join("explorer.exe"));
        command.arg("shell:RecycleBinFolder");
        command
    } else {
        let mut command = std::process::Command::new("xdg-open");
        command.arg("trash:///");
        command
    };
    let mut child = command.spawn()?;
    // On Linux an ended program stays in the list until someone asks how it went.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Opens one of our own pages in the usual browser.
pub fn web(address: &str) -> io::Result<()> {
    assert!(address.starts_with("https://github.com/MitchTravis0/GGBrowser/"), "only our own pages");
    let mut command = if cfg!(windows) {
        let windows = std::env::var_os("SystemRoot").ok_or(io::ErrorKind::NotFound)?;
        std::process::Command::new(Path::new(&windows).join("explorer.exe"))
    } else {
        std::process::Command::new("xdg-open")
    };
    let mut child = command.arg(address).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}
