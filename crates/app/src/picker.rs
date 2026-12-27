//! Lets the user choose a folder in the window that the system has for that.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use eframe::egui;

use crate::folder;
use crate::open::Owner;

/// Starts in a folder. `None` if the user closed it without choosing.
pub type Picker = Arc<dyn Fn(&Path, Owner) -> io::Result<Option<PathBuf>> + Send + Sync>;

/// The window of the system, while it is open for a box with a path.
#[derive(Default)]
pub(crate) struct Picking(Option<Receiver<io::Result<Option<PathBuf>>>>);

impl Picking {
    pub(crate) fn is_open(&self) -> bool {
        self.0.is_some()
    }

    /// Starts at the typed folder, or else at the other one.
    pub(crate) fn open(&mut self, ctx: &egui::Context, picker: &Picker, typed: &str, or: Option<&Path>) {
        let (send, receive) = channel();
        self.0 = Some(receive);
        let start = folder::typed(typed).or_else(|| or.map(Path::to_owned)).unwrap_or_default();
        let (picker, ctx, owner) = (picker.clone(), ctx.clone(), Owner::this_window());
        std::thread::spawn(move || {
            // Fails if the question was closed meanwhile.
            let _ = send.send(picker(&start, owner));
            ctx.request_repaint();
        });
    }

    /// Takes over what was chosen. Returns whether the window has closed.
    pub(crate) fn take(&mut self, text: &mut String, problem: &mut Option<String>) -> bool {
        let Some(result) = self.0.as_ref().and_then(|picking| picking.try_recv().ok()) else { return false };
        self.0 = None;
        match result {
            Ok(Some(folder)) => *text = folder.to_string_lossy().into_owned(),
            Ok(None) => {}
            Err(error) => *problem = Some(format!("Can't open the window to choose a folder: {error}")),
        }
        true
    }
}

/// Waits for the user, so call this on a thread of its own.
#[cfg(windows)]
pub fn pick(start: &Path, owner: Owner) -> io::Result<Option<PathBuf>> {
    use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };
    use windows::Win32::UI::Shell::{
        FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog, IFileOpenDialog,
        IShellItem, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };
    use windows_core::{HSTRING, Result as ComResult, w};

    /// COM has to be open on this thread.
    unsafe fn show(start: &Path, owner: Owner) -> ComResult<PathBuf> {
        // SAFETY: the caller opened COM, and the text is freed after it was read.
        unsafe {
            let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL)?;
            let options = FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR;
            dialog.SetOptions(dialog.GetOptions()? | options)?;
            dialog.SetTitle(w!("Choose a folder"))?;
            dialog.SetOkButtonLabel(w!("Choose this folder"))?;
            // Otherwise it starts where it was the last time.
            if let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(start), None) {
                dialog.SetFolder(&folder)?;
            }
            dialog.Show(Some(HWND(owner.number() as _)))?;
            let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = PathBuf::from(HSTRING::from_wide(name.as_wide()).to_os_string());
            CoTaskMemFree(Some(name.0 as _));
            Ok(path)
        }
    }

    // SAFETY: COM is open on this thread while it is used, and only closed if it was opened.
    let result = unsafe {
        let ready = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).is_ok();
        let result = show(start, owner);
        if ready {
            CoUninitialize();
        }
        result
    };
    match result {
        Ok(path) => Ok(Some(path)),
        Err(error) if error.code() == ERROR_CANCELLED.to_hresult() => Ok(None),
        Err(error) => Err(io::Error::other(error.message())),
    }
}

/// Asks the desktop, by way of its "portal".
#[cfg(not(windows))]
pub fn pick(start: &Path, _: Owner) -> io::Result<Option<PathBuf>> {
    use std::collections::HashMap;
    use std::os::unix::ffi::OsStrExt;

    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    let missing = |error: zbus::Error| io::Error::other(format!("this desktop has no window for that ({error})"));
    let bus = Connection::session().map_err(missing)?;
    let token = format!("ggbrowser{}", std::process::id());
    let sender = bus.unique_name().map(|name| name.trim_start_matches(':').replace('.', "_")).unwrap_or_default();
    const PORTAL: &str = "org.freedesktop.portal.Desktop";
    // Listens before it asks, or a fast answer is lost.
    let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let request = Proxy::new(&bus, PORTAL, path, "org.freedesktop.portal.Request").map_err(missing)?;
    let mut answers = request.receive_signal("Response").map_err(missing)?;
    let chooser = Proxy::new(&bus, PORTAL, "/org/freedesktop/portal/desktop", "org.freedesktop.portal.FileChooser")
        .map_err(missing)?;
    let mut folder = start.as_os_str().as_bytes().to_vec();
    folder.push(0);
    let options: HashMap<&str, Value> = HashMap::from([
        ("handle_token", Value::from(&token[..])),
        ("directory", Value::from(true)),
        ("accept_label", Value::from("Choose this folder")),
        ("current_folder", Value::from(folder)),
    ]);
    let _: OwnedObjectPath = chooser.call("OpenFile", &("", "Choose a folder", options)).map_err(missing)?;
    let Some(answer) = answers.next() else { return Ok(None) };
    let body = answer.body();
    let (code, mut results): (u32, HashMap<String, OwnedValue>) = body.deserialize().map_err(missing)?;
    if code != 0 {
        return Ok(None);
    }
    let addresses: Vec<String> = results.remove("uris").and_then(|uris| uris.try_into().ok()).unwrap_or_default();
    let folder = addresses.first().and_then(|address| from_address(address));
    folder.map(Some).ok_or_else(|| io::Error::other("this place isn't a folder on a drive"))
}

/// The path of `file:///a%20b`.
#[cfg(not(windows))]
fn from_address(address: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;

    let mut rest = address.strip_prefix("file://")?.bytes();
    let mut path = Vec::new();
    while let Some(byte) = rest.next() {
        path.push(match byte {
            b'%' => {
                let digit = |byte: u8| (byte as char).to_digit(16);
                (digit(rest.next()?)? * 16 + digit(rest.next()?)?) as u8
            }
            byte => byte,
        });
    }
    path.starts_with(b"/").then(|| std::ffi::OsString::from_vec(path).into())
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(from_address("file:///a%20b/%C3%A4"), Some("/a b/ä".into()));
        for bad in ["file://host/a", "http://a/b", "file:///a%2", "file:///a%zz"] {
            assert_eq!(from_address(bad), None, "{bad}");
        }
    }
}
