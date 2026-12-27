//! Numbers for files that are unique on a whole drive, and the subvolumes of Btrfs.
//!
//! Each subvolume of Btrfs numbers its files on its own. So our numbers also hold the subvolume. On other file
//! systems that part is 0.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::CStr;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use rustix::fs::{CWD, Mode, OFlags, openat};
use rustix::mount::{
    FsMountFlags, FsOpenFlags, MountAttrFlags, fsconfig_create, fsconfig_set_flag, fsconfig_set_string, fsmount, fsopen,
};

use crate::kernel::Handle;
use crate::mounts::Mounts;

/// Room for a trillion files in each of 16 million subvolumes. Neither number is ever used again by Btrfs.
const INODE_BITS: u32 = 40;

/// The top folder of every subvolume.
const TOP: u64 = 256;

/// What a snapshot has in place of the subvolumes that were inside: folders that are always empty, and that all
/// have this number.
const STUB: u64 = 2;

/// Set in the numbers that we make up for those.
const MADE_UP: u64 = 1 << (INODE_BITS - 1);

/// `None` if there is no room for it. The highest subvolume is used for the folders above a drive.
pub(crate) fn number(subvolume: u64, inode: u64) -> Option<u64> {
    let fits = subvolume < (1 << (64 - INODE_BITS)) - 1 && inode < 1 << INODE_BITS;
    fits.then_some(subvolume << INODE_BITS | inode)
}

pub(crate) fn subvolume(number: u64) -> u64 {
    number >> INODE_BITS
}

/// Whether nothing can ever be in this folder.
pub(crate) fn is_stub(number: u64) -> bool {
    subvolume(number) != 0 && number & MADE_UP != 0
}

/// The number of what has this name in a folder.
pub(crate) fn number_in(
    folder: &OwnedFd,
    folder_number: u64,
    name: &CStr,
    inode: u64,
    is_dir: bool,
) -> io::Result<u64> {
    let own = subvolume(folder_number);
    let found = match inode {
        TOP if is_dir && own != 0 => Handle::at(folder, name)?.number(),
        STUB if is_dir && own != 0 => {
            let mut hasher = DefaultHasher::new();
            (folder_number, name).hash(&mut hasher);
            number(own, MADE_UP | hasher.finish() & (MADE_UP - 1))
        }
        _ => number(own, inode),
    };
    found.ok_or_else(|| io::Error::other("a file number is too high"))
}

/// Whether an open folder's subvolume was made as a copy of another.
fn is_snapshot(folder: &OwnedFd) -> io::Result<bool> {
    // The size of `btrfs_ioctl_get_subvol_info_args`, and where `parent_uuid` is in it.
    const SIZE: usize = 504;
    const PARENT: usize = 312;
    const CALL: libc::Ioctl = libc::_IOR::<[u64; SIZE / 8]>(0x94, 60);
    let mut info = [0u64; SIZE / 8];
    // Linux answers 1 for some folders, although it worked.
    // SAFETY: the kernel writes as much as the call's number says, which is the size of `info`.
    if unsafe { libc::ioctl(folder.as_raw_fd(), CALL, info.as_mut_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info[PARENT / 8..PARENT / 8 + 2] != [0, 0])
}

/// Which subvolumes belong to a drive, for those that ask and those that find out.
///
/// Snapshots don't, because they would show every file several times. Neither do those that are mounted as a
/// drive of their own.
#[derive(Clone, Default)]
pub(crate) struct Subvolumes(Arc<Mutex<HashMap<u64, bool>>>);

impl Subvolumes {
    /// The one with the drive's top folder always belongs to it, also if it is a snapshot. That is how a system
    /// looks after going back to one.
    pub fn new(top: u64, others: &[u64]) -> Self {
        let mut known: HashMap<u64, bool> = others.iter().map(|&other| (other, false)).collect();
        known.insert(subvolume(top), true);
        Self(Arc::new(Mutex::new(known)))
    }

    pub fn known(&self) -> MutexGuard<'_, HashMap<u64, bool>> {
        self.0.lock().expect("noting a subvolume can't fail")
    }

    /// Whether an open folder belongs to the drive. From then on, changes in its subvolume are collected, so
    /// ask before reading the folder.
    pub fn hold(&self, folder: &OwnedFd, number: u64) -> bool {
        let subvolume = subvolume(number);
        if let Some(&known) = self.known().get(&subvolume) {
            return known;
        }
        match is_snapshot(folder) {
            Ok(is_snapshot) => {
                self.known().insert(subvolume, !is_snapshot);
                !is_snapshot
            }
            Err(_) => false,
        }
    }
}

/// The top of a whole Btrfs drive, in a view of our own. Only there can all of it be watched.
pub(crate) fn whole(source: &str) -> io::Result<OwnedFd> {
    let open = |read_only: bool| -> io::Result<OwnedFd> {
        let drive = fsopen("btrfs", FsOpenFlags::FSOPEN_CLOEXEC)?;
        fsconfig_set_string(&drive, "source", source)?;
        fsconfig_set_string(&drive, "subvolid", "5")?;
        if read_only {
            fsconfig_set_flag(&drive, "ro")?;
        }
        fsconfig_create(&drive)?;
        let attributes = MountAttrFlags::MOUNT_ATTR_RDONLY
            | MountAttrFlags::MOUNT_ATTR_NOSUID
            | MountAttrFlags::MOUNT_ATTR_NODEV
            | MountAttrFlags::MOUNT_ATTR_NOEXEC;
        let view = fsmount(&drive, FsMountFlags::FSMOUNT_CLOEXEC, attributes)?;
        Ok(openat(&view, c".", OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?)
    };
    // Some versions of Linux want the same as where it is mounted already.
    open(false).or_else(|_| open(true))
}

/// Whether the drive mounted at one of these places also holds this folder, as far as anybody can tell.
pub fn is_on_drive(folder: &Path, drives: &[&Path]) -> bool {
    let device = |path: &Path| std::fs::metadata(path).ok().map(|data| data.dev());
    let drives: Vec<_> = drives.iter().filter_map(|drive| device(drive)).collect();
    let Ok(mut at) = std::fs::canonicalize(folder) else { return false };
    loop {
        let Some(own) = device(&at) else { return false };
        if drives.contains(&own) {
            return true;
        }
        // A subvolume inside looks like another drive, but isn't mounted.
        while let Some(above) = at.parent().filter(|above| device(above) == Some(own)) {
            at = above.to_owned();
        }
        let is_mounted = Mounts::open().and_then(|mounts| mounts.at(&at)).map_or(true, |mount| mount.is_some());
        let is_plain = || {
            let folder = openat(CWD, &at, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
            Ok::<_, io::Error>(!is_snapshot(&folder)?)
        };
        if is_mounted || !is_plain().unwrap_or(false) || !at.pop() {
            return false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_hold_both() {
        assert_eq!(number(0, 77), Some(77));
        let both = number(300, 256).unwrap();
        assert_eq!((subvolume(both), both & 0xffff), (300, 256));
        assert!(!is_stub(both) && !is_stub(MADE_UP) && is_stub(both | MADE_UP));
        assert_eq!(number(0, 1 << INODE_BITS), None);
        let highest = (1 << (64 - INODE_BITS)) - 1;
        assert_eq!(number(highest, 0), None);
        assert!(number(highest - 1, (1 << INODE_BITS) - 1).unwrap() < crate::read::number_above(4096));
    }
}
