//! Files on the clipboard, in the way that Explorer and most other programs on Windows do it. Text goes along, for
//! programs that only take that.

use std::io;
use std::path::{Path, PathBuf};

/// Files that are to be copied or moved.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Files {
    pub paths: Vec<PathBuf>,
    pub is_move: bool,
}

#[derive(Clone, Default, Debug)]
pub struct Content {
    pub text: Option<String>,
    pub files: Option<Files>,
    /// Such as an attachment of a mail, which isn't a file on a drive yet.
    pub is_unfinished: bool,
    /// Changes whenever the clipboard does.
    pub number: u32,
}

pub trait Clipboard {
    fn read(&self) -> io::Result<Content>;
    /// Returns the new number.
    fn write(&self, text: &str, files: Option<&Files>) -> io::Result<u32>;
    /// Empties it, if it is still the one with this number.
    fn clear(&self, number: u32);
}

/// Whether other programs take the path for the same file. Windows leaves out dots and spaces at the end of a name, so
/// they could copy or move another file.
pub fn is_plain(path: &Path) -> bool {
    std::path::absolute(path).is_ok_and(|plain| plain.as_os_str() == path.as_os_str())
        && !path.as_os_str().as_encoded_bytes().starts_with(br"\\?\")
}

#[cfg(windows)]
pub use imp::System;
#[cfg(windows)]
pub(crate) use imp::{list_of, names_in};

#[cfg(windows)]
mod imp {
    use std::ffi::OsString;
    use std::mem::offset_of;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::ptr::{null, null_mut};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{GlobalFree, HWND};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber, IsClipboardFormatAvailable,
        OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock};
    use windows_sys::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT};
    use windows_sys::Win32::UI::Shell::{DROPFILES, DragQueryFileW};
    use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};
    use windows_sys::w;

    use super::*;

    const COPY: u32 = 1;
    const MOVE: u32 = 2;
    const LINK: u32 = 4;

    /// The one of Windows.
    pub struct System;

    /// Closes the clipboard again, and the window that it was opened for.
    struct Open(HWND);

    impl Open {
        fn new() -> io::Result<Self> {
            // SAFETY: a window without anything to see, of a kind that Windows brings along. Null is allowed elsewhere.
            let window = unsafe {
                CreateWindowExW(0, w!("STATIC"), null(), 0, 0, 0, 0, 0, HWND_MESSAGE, null_mut(), null_mut(), null())
            };
            if window.is_null() {
                return Err(io::Error::last_os_error());
            }
            // Other programs have it open for a moment now and then.
            for _ in 0..20 {
                // SAFETY: the window exists.
                if unsafe { OpenClipboard(window) } != 0 {
                    return Ok(Self(window));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let error = io::Error::last_os_error();
            // SAFETY: we made it on this thread.
            unsafe { DestroyWindow(window) };
            Err(error)
        }
    }

    impl Drop for Open {
        fn drop(&mut self) {
            // SAFETY: we opened both on this thread.
            unsafe {
                CloseClipboard();
                DestroyWindow(self.0);
            }
        }
    }

    fn effect_format() -> u32 {
        // SAFETY: the name ends with a zero. The same name always gives the same number.
        unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
    }

    /// A copy of the bytes, while the clipboard is open.
    fn bytes(_: &Open, format: u32) -> Option<Vec<u8>> {
        // SAFETY: the clipboard is open, so the memory stays, and its size comes from Windows.
        unsafe {
            let handle = GetClipboardData(format);
            if handle.is_null() {
                return None;
            }
            let start = GlobalLock(handle).cast::<u8>();
            if start.is_null() {
                return None;
            }
            let copy = std::slice::from_raw_parts(start, GlobalSize(handle)).to_vec();
            GlobalUnlock(handle);
            Some(copy)
        }
    }

    /// The names in a list of files. Nothing if it is one of a very old program, or broken.
    pub(crate) fn names_in(list: &[u8]) -> Option<Vec<PathBuf>> {
        let number = |at: usize| Some(u32::from_le_bytes(*list.get(at..)?.first_chunk()?));
        if number(offset_of!(DROPFILES, fWide))? == 0 {
            return None;
        }
        let units: Vec<_> =
            list.get(number(0)? as usize..)?.as_chunks().0.iter().copied().map(u16::from_le_bytes).collect();
        let names = units.split(|unit| *unit == 0).take_while(|name| !name.is_empty());
        Some(names.map(|name| OsString::from_wide(name).into()).collect())
    }

    /// The opposite.
    pub(crate) fn list_of(paths: &[PathBuf]) -> Vec<u8> {
        let start = size_of::<DROPFILES>();
        // The struct, by hand: where the names start, a point, a flag, and that names have two bytes.
        let mut list = [start as u32, 0, 0, 0, 1].iter().flat_map(|part| part.to_le_bytes()).collect::<Vec<_>>();
        debug_assert_eq!(list.len(), start);
        for path in paths {
            list.extend(path.as_os_str().encode_wide().chain([0]).flat_map(u16::to_le_bytes));
        }
        list.extend([0, 0]);
        list
    }

    fn paths(open: &Open) -> Option<Vec<PathBuf>> {
        // Read by hand, because `DragQueryFileW` starts at the first name each time, which takes minutes for 100,000.
        if let Some(names) = names_in(&bytes(open, CF_HDROP.into())?) {
            return Some(names);
        }
        // Very old programs. Windows knows which characters they mean.
        // SAFETY: the clipboard is open, and each buffer is as long as said.
        unsafe {
            let handle = GetClipboardData(CF_HDROP.into());
            if handle.is_null() {
                return None;
            }
            let count = DragQueryFileW(handle, u32::MAX, null_mut(), 0);
            let one = |at| {
                let mut name = vec![0u16; DragQueryFileW(handle, at, null_mut(), 0) as usize + 1];
                let length = DragQueryFileW(handle, at, name.as_mut_ptr(), name.len() as u32) as usize;
                PathBuf::from(OsString::from_wide(&name[..length]))
            };
            Some((0..count).map(one).collect())
        }
    }

    fn put(_: &Open, format: u32, content: &[u8]) -> io::Result<()> {
        // SAFETY: the memory is as large as the content. It belongs to Windows once that has taken it.
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, content.len());
            let start = if memory.is_null() { null_mut() } else { GlobalLock(memory).cast::<u8>() };
            if start.is_null() {
                return Err(io::Error::last_os_error());
            }
            start.copy_from_nonoverlapping(content.as_ptr(), content.len());
            GlobalUnlock(memory);
            if SetClipboardData(format, memory).is_null() {
                let error = io::Error::last_os_error();
                GlobalFree(memory);
                return Err(error);
            }
        }
        Ok(())
    }

    fn number() -> u32 {
        // SAFETY: takes nothing.
        unsafe { GetClipboardSequenceNumber() }
    }

    impl Clipboard for System {
        fn read(&self) -> io::Result<Content> {
            let open = Open::new()?;
            let text = bytes(&open, CF_UNICODETEXT.into()).map(|bytes| {
                let units = bytes.as_chunks::<2>().0.iter().map(|unit| u16::from_le_bytes(*unit));
                String::from_utf16_lossy(&units.take_while(|unit| *unit != 0).collect::<Vec<_>>())
            });
            let files = paths(&open).filter(|paths| !paths.is_empty()).map(|paths| {
                let effect = bytes(&open, effect_format()).and_then(|bytes| Some(*bytes.first_chunk::<4>()?));
                let effect = effect.map_or(COPY, u32::from_le_bytes);
                // Only if copying isn't allowed as well.
                Files { paths, is_move: effect & (MOVE | COPY) == MOVE }
            });
            // SAFETY: the name ends with a zero.
            let is_unfinished = files.is_none()
                && unsafe { IsClipboardFormatAvailable(RegisterClipboardFormatW(w!("FileGroupDescriptorW"))) } != 0;
            Ok(Content { text, files, is_unfinished, number: number() })
        }

        fn write(&self, text: &str, files: Option<&Files>) -> io::Result<u32> {
            let open = Open::new()?;
            let empty = || {
                // SAFETY: it is open for a window of ours.
                if unsafe { EmptyClipboard() } == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
            };
            empty()?;
            let wide = |units: &mut dyn Iterator<Item = u16>| units.flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
            let write = || {
                if let Some(Files { paths, is_move }) = files {
                    // First, so that nobody can take a move for a copy.
                    let effect = if *is_move { MOVE } else { COPY | LINK };
                    put(&open, effect_format(), &effect.to_le_bytes())?;
                    put(&open, CF_HDROP.into(), &list_of(paths))?;
                }
                put(&open, CF_UNICODETEXT.into(), &wide(&mut text.replace('\n', "\r\n").encode_utf16().chain([0])))
            };
            // Half of it would be misleading.
            write().inspect_err(|_| drop(empty()))?;
            drop(open);
            Ok(number())
        }

        fn clear(&self, expected: u32) {
            if let Ok(_open) = Open::new()
                && number() == expected
            {
                // SAFETY: it is open for a window of ours.
                unsafe { EmptyClipboard() };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_paths() {
        let good = if cfg!(windows) { [r"C:\a b\ä.txt", r"\\server\share\x"] } else { ["/a b/ä.txt", "/x"] };
        assert!(good.iter().all(|path| is_plain(Path::new(path))));
        for path in ["a", r"C:\a.", r"C:\a ", r"C:\a.\b", r"C:\a\..\b", r"\\?\C:\a", r"C:\NUL"] {
            assert!(!cfg!(windows) || !is_plain(Path::new(path)), "{path}");
        }
    }
}
