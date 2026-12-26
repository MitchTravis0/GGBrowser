//! What copying needs from Windows.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::Ordering;

use windows_sys::Wdk::Storage::FileSystem::NtFlushBuffersFileEx;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE, RtlNtStatusToDosError};
use windows_sys::Win32::Storage::FileSystem::{
    CopyFileExW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_SYSTEM, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FindClose, FindFirstStreamW, FindNextStreamW,
    FindStreamInfoStandard, GetDiskFreeSpaceExW, PROGRESS_CANCEL, PROGRESS_CONTINUE, SetFileAttributesW,
    WIN32_FIND_STREAM_DATA,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{FSCTL_GET_REPARSE_POINT, FSCTL_SET_REPARSE_POINT};
use windows_sys::Win32::System::SystemServices::{
    FLUSH_FLAGS_NO_SYNC, IO_REPARSE_TAG_MOUNT_POINT, IO_REPARSE_TAG_SYMLINK,
};

use crate::actions::system::{NOT_HERE, identity, open};
use crate::actions::{Content, Identity, Problem, compare};
use crate::folder::literal;
use crate::jobs::Progress;

fn wide(path: &Path) -> Vec<u16> {
    literal(path).as_os_str().encode_wide().chain([0]).collect()
}

/// Nothing if it isn't known.
pub fn free_space(folder: &Path) -> Option<u64> {
    let mut free = 0;
    // SAFETY: the path ends with a zero.
    let known = unsafe { GetDiskFreeSpaceExW(wide(folder).as_ptr(), &mut free, null_mut(), null_mut()) };
    (known != 0).then_some(free)
}

/// Makes a folder that is hidden or not like the other one. Who may use it comes from the folder above.
pub fn make_folder(path: &Path, like: &Path) -> Result<(), Problem> {
    std::fs::create_dir(literal(path))?;
    if let Ok(data) = std::fs::symlink_metadata(literal(like)) {
        let keep = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_SYSTEM;
        if data.file_attributes() & keep != 0 {
            // SAFETY: the path ends with a zero.
            unsafe { SetFileAttributesW(wide(path).as_ptr(), data.file_attributes() & keep) };
        }
    }
    Ok(())
}

struct Call<'a> {
    progress: &'a Progress,
    before: u64,
    /// Who the target has to be. Checked once.
    expected: Option<Identity>,
    error: Option<Problem>,
}

/// Windows calls this first when both files are open, and then after each piece.
unsafe extern "system" fn step(
    _: i64,
    done: i64,
    _: i64,
    _: i64,
    _: u32,
    _: u32,
    _: HANDLE,
    to: HANDLE,
    call: *const c_void,
) -> u32 {
    // SAFETY: this is the struct that `copy_file` passes, and only one thread uses it.
    let call = unsafe { &mut *call.cast_mut().cast::<Call>() };
    if let Some(expected) = call.expected.take() {
        // SAFETY: Windows keeps the file open during this call, and we don't close it.
        let file = std::mem::ManuallyDrop::new(unsafe { File::from_raw_handle(to) });
        if !file.metadata().is_ok_and(|data| identity(&file, &data) == expected) {
            call.error = Some(Problem::Replaced);
            return PROGRESS_CANCEL;
        }
    }
    call.progress.bytes.store(call.before + done as u64, Ordering::Relaxed);
    if call.progress.is_stopped() { PROGRESS_CANCEL } else { PROGRESS_CONTINUE }
}

/// Copies to a name that is free, with date, attributes and extra streams. Says what got lost, if anything.
pub fn copy_file(
    from: &Path,
    to: &Path,
    (who, before): (&Identity, &Content),
    progress: &Progress,
    on_created: &mut dyn FnMut(Identity) -> io::Result<()>,
) -> Result<Option<&'static str>, Problem> {
    // As long as it is open like this, nobody can rename it or put another file in its place.
    let source = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(literal(from))?;
    let data = source.metadata()?;
    compare(&identity(&source, &data), &data, who, Some(before))?;
    if data.file_attributes() & NOT_HERE != 0 {
        return Err(Problem::Cloud);
    }
    // Made by us, so that it is noted at once who it is. Windows would take much longer until it says so.
    let target = File::create_new(literal(to))?;
    let ours = identity(&target, &target.metadata()?);
    on_created(ours.clone())?;
    drop(target);
    let done_before = progress.bytes.load(Ordering::Relaxed);
    let mut call = Call { progress, before: done_before, expected: Some(ours), error: None };
    // SAFETY: the paths end with a zero, and `call` outlives the copy, which uses it only on this thread.
    let copied = unsafe {
        let call = (&raw mut call).cast();
        let (from, to) = (wide(from), wide(to));
        CopyFileExW(from.as_ptr(), to.as_ptr(), Some(step), call, null_mut(), 0) != 0
    };
    if !copied {
        let error = io::Error::last_os_error();
        return Err(call.error.unwrap_or_else(|| error.into()));
    }
    let after = source.metadata()?;
    compare(&identity(&source, &after), &after, who, Some(before))?;
    if std::fs::metadata(literal(to))?.len() != data.len() {
        return Err(Problem::Changed);
    }
    progress.bytes.store(done_before + data.len(), Ordering::Relaxed);
    let has_mark = |path: &Path| {
        let mut stream = literal(path).into_os_string();
        stream.push(":Zone.Identifier");
        std::fs::metadata(stream).is_ok()
    };
    let lost = has_mark(from) && !has_mark(to);
    Ok(lost.then_some("this drive can't keep the mark that it was downloaded, so Windows won't warn about it."))
}

/// Copies the link and not what it leads to.
pub fn copy_link(
    from: &Path,
    to: &Path,
    who: &Identity,
    on_created: &mut dyn FnMut(Identity) -> io::Result<()>,
) -> Result<Option<&'static str>, Problem> {
    const READ_ATTRIBUTES: u32 = 0x80;
    let source = open(from, READ_ATTRIBUTES)?;
    let data = source.metadata()?;
    if identity(&source, &data) != *who {
        return Err(Problem::Replaced);
    }
    // The most that Windows allows, in numbers of 4 bytes, because it starts with one.
    let mut link = vec![0u32; 4096];
    let mut size = 0;
    // SAFETY: the file is open, and Windows writes no more than the size that is passed.
    let known = unsafe {
        let (buffer, length) = (link.as_mut_ptr().cast(), (link.len() * 4) as u32);
        DeviceIoControl(
            source.as_raw_handle(),
            FSCTL_GET_REPARSE_POINT,
            null(),
            0,
            buffer,
            length,
            &mut size,
            null_mut(),
        )
    };
    if known == 0 {
        return Err(io::Error::last_os_error().into());
    }
    if !matches!(link[0], IO_REPARSE_TAG_MOUNT_POINT | IO_REPARSE_TAG_SYMLINK) {
        return Err(Problem::Other(io::Error::other("it is a special kind of link")));
    }
    if data.file_attributes() & 0x10 != 0 {
        std::fs::create_dir(literal(to))?;
    } else {
        File::create_new(literal(to))?;
    }
    let target = open(to, FILE_WRITE_DATA | FILE_WRITE_ATTRIBUTES | READ_ATTRIBUTES)?;
    // It counts as a folder only until it is a link.
    on_created(Identity { is_dir: false, ..identity(&target, &target.metadata()?) })?;
    // SAFETY: the file is open, and the data is what Windows gave us.
    let done = unsafe {
        let handle = target.as_raw_handle();
        DeviceIoControl(handle, FSCTL_SET_REPARSE_POINT, link.as_ptr().cast(), size, null_mut(), 0, &mut 0, null_mut())
    };
    if done == 0 { Err(io::Error::last_os_error().into()) } else { Ok(None) }
}

/// Returns once all of them are on the disk. Each is handed to the disk by itself, and at the end the disk is told once
/// to empty its own memory, which is the slow part.
pub fn write_through(files: &[&Path]) -> io::Result<()> {
    for (at, path) in files.iter().enumerate() {
        let data = std::fs::metadata(literal(path))?;
        let is_readonly = data.permissions().readonly();
        let set_readonly = |readonly| {
            let mut rights = data.permissions();
            rights.set_readonly(readonly);
            std::fs::set_permissions(literal(path), rights)
        };
        if is_readonly {
            set_readonly(false)?;
        }
        let file = open(path, FILE_WRITE_DATA)?;
        if at + 1 == files.len() {
            file.sync_all()?;
        } else {
            // SAFETY: only numbers and pointers, for which zero is fine.
            let mut status = unsafe { std::mem::zeroed() };
            // SAFETY: the file is open, and this flag takes no parameters.
            let result =
                unsafe { NtFlushBuffersFileEx(file.as_raw_handle(), FLUSH_FLAGS_NO_SYNC, null(), 0, &mut status) };
            if result < 0 {
                // SAFETY: only turns one number into another.
                return Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(result) } as i32));
            }
        }
        if is_readonly {
            set_readonly(true)?;
        }
    }
    Ok(())
}

/// The same after they got their real names. All of those are in one log of the drive, so the last one takes the others along.
pub fn write_names(files: &[&Path]) -> io::Result<()> {
    write_through(&files[files.len().saturating_sub(1)..])
}

/// Whether everything besides the content arrived, too: NTFS can keep more streams of data in one file. Not about the
/// mark of downloaded files, which is reported by itself.
pub fn keeps_extras(from: &Path, to: &Path) -> bool {
    let without_mark = |path| {
        let mut streams = streams(path)?;
        streams.retain(|(name, _)| name != ":Zone.Identifier:$DATA");
        streams.sort();
        Some(streams)
    };
    match (without_mark(from), without_mark(to)) {
        (Some(from), Some(to)) => from == to,
        // The old drive has no such thing.
        (None, _) => true,
        // Only the content itself.
        (Some(from), None) => from.len() <= 1,
    }
}

/// Names and sizes. Nothing if the drive can't have several.
fn streams(path: &Path) -> Option<Vec<(String, i64)>> {
    // SAFETY: only numbers, for which zero is fine.
    let mut found: WIN32_FIND_STREAM_DATA = unsafe { std::mem::zeroed() };
    let mut all = Vec::new();
    // SAFETY: the path ends with a zero, the struct has the right type, and the search is closed.
    unsafe {
        let search = FindFirstStreamW(wide(path).as_ptr(), FindStreamInfoStandard, (&raw mut found).cast(), 0);
        if search == INVALID_HANDLE_VALUE {
            return None;
        }
        loop {
            let end = found.cStreamName.iter().position(|unit| *unit == 0).unwrap_or(found.cStreamName.len());
            all.push((String::from_utf16_lossy(&found.cStreamName[..end]), found.StreamSize));
            if FindNextStreamW(search, (&raw mut found).cast()) == 0 {
                break;
            }
        }
        FindClose(search);
    }
    Some(all)
}
