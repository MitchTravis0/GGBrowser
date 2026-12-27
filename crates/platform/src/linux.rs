use std::borrow::Cow;
use std::ffi::OsStr;
use std::fs::Metadata;
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PrefixComponent};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RawDir, Stat, open, openat, stat, statat};
use rustix::io::Errno;

use crate::walk::{Item, Kind, Listing};

pub struct FileSystem {
    device: u64,
}

impl FileSystem {
    pub fn of(folder: &Path) -> io::Result<Self> {
        Ok(Self { device: stat(folder)?.st_dev })
    }
}

pub fn prefix_name(_: PrefixComponent) -> Vec<u8> {
    unreachable!("only Windows paths have a prefix")
}

pub fn name_bytes(name: &OsStr) -> Cow<'_, [u8]> {
    Cow::Borrowed(name.as_bytes())
}

pub fn modified(data: &Metadata) -> i64 {
    data.mtime()
}

fn open_folder(folder: &Path) -> Result<OwnedFd, Errno> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    match open(folder, flags, Mode::empty()) {
        // The kernel takes paths of up to 4096 bytes, but folders can nest deeper than that.
        Err(Errno::NAMETOOLONG) => {
            let mut parts = folder.components();
            let mut at = open(parts.next().ok_or(Errno::NOENT)?.as_os_str(), flags, Mode::empty())?;
            for part in parts {
                at = openat(&at, part.as_os_str(), flags, Mode::empty())?;
            }
            Ok(at)
        }
        result => result,
    }
}

/// Folders and links take space too. Linux always counts in blocks of 512 bytes here.
pub(crate) fn on_drive(data: &Stat) -> u64 {
    data.st_blocks as u64 * 512
}

pub fn list(path: &Path, file_system: &FileSystem) -> io::Result<Listing> {
    let folder = open_folder(path)?;
    let mut listing = Listing::default();
    let mut buffer = [MaybeUninit::uninit(); 32 * 1024];
    let mut entries = RawDir::new(&folder, &mut buffer);
    while let Some(entry) = entries.next() {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                listing.errors.push((path.to_owned(), error.into()));
                break;
            }
        };
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let full_path = || path.join(OsStr::from_bytes(name.to_bytes()));
        let (kind, size, used, modified) =
            match statat(&folder, name, AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT) {
                Ok(data) => {
                    let kind = match FileType::from_raw_mode(data.st_mode) {
                        FileType::Symlink => Kind::Link,
                        FileType::Directory if data.st_dev != file_system.device => Kind::OtherFileSystem,
                        FileType::Directory => Kind::Folder,
                        _ => Kind::File,
                    };
                    (kind, data.st_size as u64, on_drive(&data), data.st_mtime)
                }
                Err(error) => {
                    listing.errors.push((full_path(), error.into()));
                    if error == Errno::NOENT {
                        continue;
                    }
                    // The name is known even if the details aren't, so keep it.
                    let kind = match entry.file_type() {
                        FileType::Directory => Kind::Folder,
                        FileType::Symlink => Kind::Link,
                        _ => Kind::File,
                    };
                    (kind, 0, 0, 0)
                }
            };
        listing.names.extend_from_slice(name.to_bytes());
        listing.items.push(Item {
            name_end: listing.names.len(),
            kind,
            size: if kind == Kind::File { size } else { 0 },
            used,
            modified,
            path: (!matches!(kind, Kind::File | Kind::Link)).then(full_path),
        });
    }
    Ok(listing)
}
