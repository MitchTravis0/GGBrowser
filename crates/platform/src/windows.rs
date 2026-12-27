use std::borrow::Cow;
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, Prefix, PrefixComponent};

use crate::ntfs::{push_wtf8, unix_seconds};
use crate::walk::{Item, Kind, Listing};

/// Listing a folder with either of these can make a cloud service download its contents.
const RECALL_ON_OPEN: u32 = 0x0004_0000;
const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

/// Other drives only appear inside folders as links, so there is nothing to compare.
pub struct FileSystem;

impl FileSystem {
    pub fn of(_: &Path) -> io::Result<Self> {
        Ok(Self)
    }
}

pub fn prefix_name(prefix: PrefixComponent) -> Vec<u8> {
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => vec![letter.to_ascii_uppercase(), b':'],
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
            [br"\\", &*name_bytes(server), br"\", &*name_bytes(share)].concat()
        }
        _ => name_bytes(prefix.as_os_str()).into_owned(),
    }
}

/// UTF-8, or WTF-8 for names that are not valid UTF-16.
///
/// `as_encoded_bytes` gives the same today, but its format isn't promised, and these get saved.
pub fn name_bytes(name: &OsStr) -> Cow<'_, [u8]> {
    if let Some(name) = name.to_str() {
        return Cow::Borrowed(name.as_bytes());
    }
    let mut bytes = Vec::new();
    push_wtf8(name.encode_wide(), &mut bytes);
    Cow::Owned(bytes)
}

pub fn modified(data: &Metadata) -> i64 {
    unix_seconds(data.last_write_time())
}

pub fn list(folder: &Path, _: &FileSystem) -> io::Result<Listing> {
    let mut listing = Listing::default();
    for entry in fs::read_dir(folder)? {
        // Windows returns all of this with the name, so nothing else is read from the drive.
        let found = entry.and_then(|entry| Ok((entry.metadata()?, entry)));
        let (data, entry) = match found {
            Ok(found) => found,
            Err(error) => {
                listing.errors.push((folder.to_owned(), error));
                break;
            }
        };
        let recall = data.file_attributes() & (RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0;
        let kind = match data.file_type() {
            // Includes junctions and drives mounted in a folder.
            kind if kind.is_symlink() => Kind::Link,
            kind if kind.is_dir() && recall => Kind::OnlineOnly,
            kind if kind.is_dir() => Kind::Folder,
            _ => Kind::File,
        };
        listing.names.extend_from_slice(&name_bytes(&entry.file_name()));
        listing.items.push(Item {
            name_end: listing.names.len(),
            kind,
            size: if kind == Kind::File { data.file_size() } else { 0 },
            // What is only in the cloud takes nothing.
            used: if kind == Kind::File && !recall { data.file_size() } else { 0 },
            modified: modified(&data),
            path: (!matches!(kind, Kind::File | Kind::Link)).then(|| entry.path()),
        });
    }
    Ok(listing)
}
