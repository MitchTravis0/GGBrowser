//! Changes files, following the rules in file-actions.md. This has the checks that all of them share, and renaming.

use std::ffi::OsStr;
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// What the system calls the place where deleted files go.
pub const TRASH: &str = if cfg!(windows) { "Recycle Bin" } else { "trash" };

/// Tells whether a name still leads to the same file. The name alone doesn't: another file may have it by now.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Identity {
    /// The drive and the file's number on it.
    pub(crate) id: Option<(u64, u128)>,
    /// Only where there are no numbers.
    pub(crate) created: Option<SystemTime>,
    pub(crate) is_dir: bool,
}

/// A rename that worked, and what is needed to undo it.
#[derive(Clone, Debug)]
pub struct Renamed {
    pub from: PathBuf,
    pub to: PathBuf,
    /// Taken afterwards, because on some drives a file's number changes with its name.
    identity: Identity,
    /// Size and date, to see changes. Not for folders, whose date changes with what is in them.
    content: Option<(u64, Option<SystemTime>)>,
}

/// Why nothing was changed.
#[derive(Debug)]
pub enum Problem {
    BadName(&'static str),
    Gone,
    /// Another file has the name by now.
    Replaced,
    Changed,
    /// A new folder, by now with something in it.
    NotEmpty,
    Taken,
    InUse,
    NotAllowed,
    /// It would be deleted permanently instead.
    NoTrash,
    /// It isn't in the trash any more.
    Emptied,
    /// The folder that it was in is gone.
    NoPlace,
    /// Only its name is on this PC.
    Cloud,
    /// The system deleted it although it had promised not to.
    Destroyed,
    /// The drive can't promise that nothing gets overwritten.
    Unsafe,
    Other(io::Error),
}

impl Problem {
    /// `name` is what it was about, and `new` the name it should have got.
    pub fn explain(&self, name: &str, new: &str) -> String {
        match self {
            Self::BadName(why) => (*why).into(),
            Self::Gone => format!("“{name}” doesn't exist any more."),
            Self::Replaced => format!("“{name}” is a different file now, so it was left alone."),
            Self::Changed => format!("“{name}” has changed since, so it was left alone."),
            Self::NotEmpty => format!("There is something in “{name}” by now, so it was left alone."),
            Self::Taken => format!("There is already something called “{new}” in this folder."),
            Self::InUse => format!("“{name}” is open in another program."),
            Self::NotAllowed => {
                format!("“{name}” can't be changed. It may be in use, or you don't have permission.")
            }
            Self::NoTrash => format!("“{name}” can't go to the {TRASH}, so it wasn't deleted."),
            Self::Emptied => format!("“{name}” isn't in the {TRASH} any more."),
            Self::NoPlace => format!("The folder that “{name}” was in doesn't exist any more."),
            Self::Cloud => format!("“{name}” isn't on this PC yet, so it was left alone."),
            Self::Destroyed => format!("“{name}” was deleted permanently by the system, against its promise."),
            Self::Unsafe => "This drive can't rename without the risk of overwriting something.".into(),
            Self::Other(error) => format!("“{name}” can't be changed: {error}"),
        }
    }

    /// Such as "it has changed", for the middle of a sentence.
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::Other(error) => error.to_string(),
            other => other.explain("it", "it"),
        }
    }

    /// The same once more. Errors of the system can't be copied, but their text can.
    pub(crate) fn again(&self) -> Self {
        match self {
            Self::BadName(why) => Self::BadName(why),
            Self::Gone => Self::Gone,
            Self::InUse => Self::InUse,
            Self::NotAllowed => Self::NotAllowed,
            other => Self::Other(io::Error::other(match other {
                Self::Other(error) => error.to_string(),
                other => other.explain("", ""),
            })),
        }
    }

    /// Whether the same thing can work later.
    pub fn may_pass(&self) -> bool {
        matches!(self, Self::Taken | Self::InUse | Self::NotAllowed | Self::NoPlace | Self::Other(_))
    }
}

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        #[cfg(windows)]
        if matches!(error.raw_os_error(), Some(SHARING_VIOLATION | LOCK_VIOLATION)) {
            return Self::InUse;
        }
        match error.kind() {
            io::ErrorKind::NotFound => Self::Gone,
            io::ErrorKind::AlreadyExists => Self::Taken,
            io::ErrorKind::PermissionDenied => Self::NotAllowed,
            io::ErrorKind::InvalidFilename => Self::BadName("This name isn't allowed here, or is too long."),
            _ => Self::Other(error),
        }
    }
}

#[cfg(windows)]
const SHARING_VIOLATION: i32 = 32;
#[cfg(windows)]
const LOCK_VIOLATION: i32 = 33;
#[cfg(windows)]
const INVALID_FUNCTION: i32 = 1;
#[cfg(windows)]
const NOT_SUPPORTED: i32 = 50;
#[cfg(windows)]
const INVALID_PARAMETER: i32 = 87;

/// Refuses names that the system doesn't allow, or would change into another one.
pub fn check_name(name: &OsStr) -> Result<(), Problem> {
    let bad = |why| Err(Problem::BadName(why));
    let bytes = name.as_encoded_bytes();
    if bytes.is_empty() {
        return bad("The name can't be empty.");
    }
    if bytes == b"." || bytes == b".." {
        return bad("This name has a special meaning.");
    }
    if cfg!(not(windows)) {
        return if bytes.iter().any(|byte| matches!(byte, b'/' | 0)) { bad("A name can't contain /") } else { Ok(()) };
    }
    if bytes.iter().any(|byte| *byte < 32 || br#"<>:"/\|?*"#.contains(byte)) {
        return bad(r#"A name can't contain < > : " / \ | ? *"#);
    }
    if bytes.ends_with(b".") || bytes.ends_with(b" ") {
        return bad("A name can't end with a dot or a space.");
    }
    // These mean devices, whatever comes after the first dot.
    let stem = name.to_string_lossy();
    let stem = stem.split('.').next().unwrap_or_default().trim_end().to_uppercase();
    let is_port =
        |rest: &str| matches!(rest, "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³");
    let port = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT")).is_some_and(is_port);
    if port || matches!(&stem[..], "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return bad("Windows keeps this name for itself.");
    }
    Ok(())
}

/// Reads who this is. Can take long on a sleeping or distant drive.
pub fn identify(path: &Path) -> io::Result<Identity> {
    system::identify(path)
}

/// Makes a folder. Never touches one that is there already. Without its identity if that can't be read, so it can't be
/// taken back.
pub fn new_folder(inside: &Path, name: &OsStr) -> Result<(PathBuf, Option<Identity>), Problem> {
    check_name(name)?;
    let path = inside.join(name);
    std::fs::create_dir(crate::folder::literal(&path))?;
    let who = identify(&path).ok();
    Ok((path, who))
}

/// Takes a new folder away again, if it is still the same and nothing is in it.
pub fn unmake_folder(path: &Path, who: &Identity) -> Result<(), Problem> {
    patiently(|| match system::remove_name(path, who) {
        Err(Problem::Other(error)) if error.kind() == io::ErrorKind::DirectoryNotEmpty => Err(Problem::NotEmpty),
        result => result,
    })
}

/// Gives it another name in the same folder. Never overwrites anything.
pub fn rename(from: &Path, expected: &Identity, name: &OsStr) -> Result<Renamed, Problem> {
    check_name(name)?;
    let folder = from.parent().ok_or(Problem::NotAllowed)?;
    let to = folder.join(name);
    let (identity, data) = patiently(|| system::rename(from, &to, expected, None))?;
    Ok(Renamed { from: from.into(), to, content: content(&data), identity })
}

/// Gives it the old name back, if it is still the same and the old name is free.
pub fn undo(done: &Renamed) -> Result<(), Problem> {
    patiently(|| system::rename(&done.to, &done.from, &done.identity, Some(&done.content)))?;
    Ok(())
}

pub(crate) type Content = Option<(u64, Option<SystemTime>)>;

pub(crate) fn content(data: &Metadata) -> Content {
    (!data.is_dir()).then(|| (data.len(), data.modified().ok()))
}

/// Virus scanners, and our own listing, often have something open for just a moment.
pub(crate) fn patiently<T>(mut action: impl FnMut() -> Result<T, Problem>) -> Result<T, Problem> {
    for _ in 0..6 {
        match action() {
            Err(Problem::InUse | Problem::NotAllowed) if cfg!(windows) => std::thread::sleep(Duration::from_millis(50)),
            result => return result,
        }
    }
    action()
}

pub(crate) fn compare(
    identity: &Identity,
    data: &Metadata,
    expected: &Identity,
    before: Option<&Content>,
) -> Result<(), Problem> {
    if identity != expected {
        return Err(Problem::Replaced);
    }
    if before.is_some_and(|before| *before != content(data)) {
        return Err(Problem::Changed);
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) mod system {
    pub use crate::copy_windows::*;

    use std::fs::{File, OpenOptions};
    use std::mem::{offset_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_DISPOSITION_FLAG_DELETE,
        FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO,
        FILE_DISPOSITION_INFO_EX, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO,
        FILE_READ_ATTRIBUTES, FILE_RENAME_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        FileDispositionInfo, FileDispositionInfoEx, FileIdInfo, FileRenameInfo, FindClose, FindFirstFileW,
        GetFileInformationByHandle, GetFileInformationByHandleEx, SetFileInformationByHandle, WIN32_FIND_DATAW,
    };

    use super::*;
    use crate::folder::literal;

    /// Offline, or fetched from the internet when something opens or reads it.
    pub const NOT_HERE: u32 = 0x1000 | 0x4_0000 | 0x40_0000;

    /// Opens files, folders, and links themselves.
    pub fn open(path: &Path, access: u32) -> io::Result<File> {
        OpenOptions::new()
            .access_mode(access)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(literal(path))
    }

    pub fn identify(path: &Path) -> io::Result<Identity> {
        let file = open(path, FILE_READ_ATTRIBUTES)?;
        Ok(identity(&file, &file.metadata()?))
    }

    /// Who and what it is, without following a link. Refuses what is only on the internet.
    pub fn look(path: &Path) -> Result<(Identity, Metadata), Problem> {
        let file = open(path, FILE_READ_ATTRIBUTES)?;
        let data = file.metadata()?;
        if data.file_attributes() & NOT_HERE != 0 {
            return Err(Problem::Cloud);
        }
        Ok((identity(&file, &data), data))
    }

    pub fn identity(file: &File, data: &Metadata) -> Identity {
        // SAFETY: only numbers, for which zero is fine.
        let mut info: FILE_ID_INFO = unsafe { zeroed() };
        // SAFETY: the file is open, and the size is that of the struct.
        let known = unsafe {
            let size = size_of::<FILE_ID_INFO>() as u32;
            GetFileInformationByHandleEx(file.as_raw_handle(), FileIdInfo, (&raw mut info).cast(), size) != 0
        };
        let number = u128::from_le_bytes(info.FileId.Identifier);
        // Drives without numbers say so with one of these.
        let id = (known && number != 0 && number != u128::MAX).then_some((info.VolumeSerialNumber, number));
        Identity { id, created: if id.is_none() { data.created().ok() } else { None }, is_dir: data.is_dir() }
    }

    /// How many names it has.
    pub fn links(file: &File) -> io::Result<u32> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the file is open and the struct has the right type.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.nNumberOfLinks)
    }

    /// Takes this one name away, for good, if it still leads to this file.
    pub fn remove_name(path: &Path, expected: &Identity) -> Result<(), Problem> {
        remove(&open(path, DELETE | FILE_READ_ATTRIBUTES)?, expected, None)
    }

    /// The same, but only if nobody changed it. Fails while a program has it open for writing, and none can from the
    /// check until it is gone.
    pub fn remove_unchanged(path: &Path, expected: &Identity, before: &Content) -> Result<(), Problem> {
        let file = OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(literal(path))?;
        remove(&file, expected, Some(before))
    }

    /// Whether we would be allowed to remove it.
    pub fn may_remove(path: &Path) -> io::Result<()> {
        open(path, DELETE).map(drop)
    }

    fn remove(file: &File, expected: &Identity, before: Option<&Content>) -> Result<(), Problem> {
        let data = file.metadata()?;
        compare(&identity(file, &data), &data, expected, before)?;
        // At once, even if a virus scanner has it open, and also if it is read-only.
        let how = FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE;
        let info = FILE_DISPOSITION_INFO_EX { Flags: how };
        // SAFETY: the file is open, and the size is that of the struct.
        let done = unsafe {
            let size = size_of::<FILE_DISPOSITION_INFO_EX>() as u32;
            SetFileInformationByHandle(file.as_raw_handle(), FileDispositionInfoEx, (&raw const info).cast(), size)
        };
        if done != 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(INVALID_FUNCTION | NOT_SUPPORTED | INVALID_PARAMETER)) {
            return Err(error.into());
        }
        // Drives without that, such as USB sticks and network drives, only know the older way.
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: the file is open, and the size is that of the struct.
        let done = unsafe {
            let size = size_of::<FILE_DISPOSITION_INFO>() as u32;
            SetFileInformationByHandle(file.as_raw_handle(), FileDispositionInfo, (&raw const info).cast(), size)
        };
        if done == 0 { Err(io::Error::last_os_error().into()) } else { Ok(()) }
    }

    /// A file can have several names (hard links). Renaming one to another counts as nothing to replace for Windows,
    /// but the first name would be gone. Changing only capitals also finds the same file, and is fine.
    fn is_other_name(same: &Identity, from: &Path, to: &Path) -> bool {
        if !identify(to).is_ok_and(|identity| identity == *same) {
            return false;
        }
        let name: Vec<u16> = literal(to).as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: only numbers, for which zero is fine.
        let mut found: WIN32_FIND_DATAW = unsafe { zeroed() };
        // SAFETY: the name ends with a zero, and the search is closed if it was opened.
        unsafe {
            let search = FindFirstFileW(name.as_ptr(), &mut found);
            if search == INVALID_HANDLE_VALUE {
                return false;
            }
            FindClose(search);
        }
        // The name as the folder has it.
        let end = found.cFileName.iter().position(|unit| *unit == 0).unwrap_or(found.cFileName.len());
        from.file_name().is_none_or(|from| !from.encode_wide().eq(found.cFileName[..end].iter().copied()))
    }

    /// The file stays open from the check to the rename, so no other file can take its place in between.
    pub fn rename(
        from: &Path,
        to: &Path,
        expected: &Identity,
        before: Option<&Content>,
    ) -> Result<(Identity, Metadata), Problem> {
        let file = open(from, DELETE | FILE_READ_ATTRIBUTES)?;
        let data = file.metadata()?;
        compare(&identity(&file, &data), &data, expected, before)?;

        if is_other_name(&identity(&file, &data), from, to) {
            return Err(Problem::Taken);
        }
        let name: Vec<u16> = literal(to).as_os_str().encode_wide().collect();
        let start = offset_of!(FILE_RENAME_INFO, FileName);
        let size = start + (name.len() + 1) * 2;
        // Numbers of 8 bytes, so that it is aligned like the struct. All zero means: don't replace.
        let mut info = vec![0u64; size.max(size_of::<FILE_RENAME_INFO>()).div_ceil(8)];
        let info = info.as_mut_ptr().cast::<FILE_RENAME_INFO>();
        // SAFETY: the memory is large enough for the struct, the name and a zero after it, and the file is open.
        let done = unsafe {
            (*info).FileNameLength = (name.len() * 2) as u32;
            info.byte_add(start).cast::<u16>().copy_from_nonoverlapping(name.as_ptr(), name.len());
            SetFileInformationByHandle(file.as_raw_handle(), FileRenameInfo, info.cast(), size as u32) != 0
        };
        if !done {
            return Err(io::Error::last_os_error().into());
        }
        // It is renamed now, so a problem from here on is none.
        let data = file.metadata().unwrap_or(data);
        Ok((identity(&file, &data), data))
    }
}

#[cfg(not(windows))]
pub(crate) mod system {
    pub use crate::copy_linux::*;

    use std::fs::symlink_metadata;
    use std::os::unix::fs::MetadataExt;

    use rustix::fs::{CWD, RenameFlags, renameat_with};
    use rustix::io::Errno;

    use super::*;

    pub fn identify(path: &Path) -> io::Result<Identity> {
        Ok(identity(&symlink_metadata(path)?))
    }

    pub fn identity(data: &Metadata) -> Identity {
        Identity { id: Some((data.dev(), data.ino().into())), created: None, is_dir: data.is_dir() }
    }

    pub fn look(path: &Path) -> Result<(Identity, Metadata), Problem> {
        let data = symlink_metadata(path)?;
        Ok((identity(&data), data))
    }

    /// Takes this one name away, for good, if it still leads to this file.
    pub fn remove_name(path: &Path, expected: &Identity) -> Result<(), Problem> {
        remove(path, expected, None)
    }

    /// The same, but only if nobody changed it.
    pub fn remove_unchanged(path: &Path, expected: &Identity, before: &Content) -> Result<(), Problem> {
        remove(path, expected, Some(before))
    }

    /// Whether we would be allowed to remove it.
    pub fn may_remove(path: &Path) -> io::Result<()> {
        use rustix::fs::Access;
        Ok(rustix::fs::access(path.parent().unwrap_or(path), Access::WRITE_OK | Access::EXEC_OK)?)
    }

    fn remove(path: &Path, expected: &Identity, before: Option<&Content>) -> Result<(), Problem> {
        let data = symlink_metadata(path)?;
        compare(&identity(&data), &data, expected, before)?;
        if data.is_dir() {
            std::fs::remove_dir(path)?
        } else {
            std::fs::remove_file(path)?
        }
        Ok(())
    }

    fn move_to(from: &Path, to: &Path) -> Result<(), Problem> {
        renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE).map_err(|error| match error {
            // Either the kernel or this kind of drive doesn't know the flag.
            Errno::INVAL | Errno::NOSYS | Errno::NOTSUP => Problem::Unsafe,
            _ => io::Error::from(error).into(),
        })
    }

    pub fn rename(
        from: &Path,
        to: &Path,
        expected: &Identity,
        before: Option<&Content>,
    ) -> Result<(Identity, Metadata), Problem> {
        let data = symlink_metadata(from)?;
        compare(&identity(&data), &data, expected, before)?;
        move_to(from, to)?;
        let after = symlink_metadata(to).unwrap_or(data);
        // Linux can only rename by name. If another file took the place in between, it gets its name back.
        if identity(&after) != *expected && move_to(to, from).is_ok() {
            return Err(Problem::Replaced);
        }
        Ok((identity(&after), after))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let ok = |name: &str| check_name(OsStr::new(name)).is_ok();
        for name in ["a", ".hidden", "ä 日本 100%.txt", " a", "a.b.c", "console", "com10", "'&;"] {
            assert!(ok(name), "{name}");
        }
        for name in ["", ".", "..", "a/b"] {
            assert!(!ok(name), "{name}");
        }
        for name in ["a\\b", "a:b", "a?", "a\n", "a ", "a.", "con", "NUL.txt", "Com1", "lpt²", "aux .x", "CONIN$"] {
            assert_eq!(ok(name), cfg!(not(windows)), "{name}");
        }
    }
}
