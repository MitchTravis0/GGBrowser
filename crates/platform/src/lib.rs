//! Finds the files on a drive and adds them to an index.
//!
//! Scanning only reads names, sizes, dates and attributes. It never opens or changes a file.

#![deny(unsafe_code)]

#[cfg(windows)]
mod device;
#[cfg(target_os = "linux")]
#[path = "linux/follow.rs"]
mod follow;
#[cfg(windows)]
mod follower;
#[cfg(windows)]
mod journal;
#[cfg(target_os = "linux")]
#[path = "linux/kernel.rs"]
mod kernel;
#[cfg(target_os = "linux")]
#[path = "linux/mounts.rs"]
mod mounts;
#[cfg(any(windows, target_os = "linux"))]
mod ntfs;
#[cfg(target_os = "linux")]
#[path = "linux.rs"]
mod os;
#[cfg(windows)]
#[path = "windows.rs"]
mod os;
#[cfg(target_os = "linux")]
#[path = "linux/read.rs"]
mod read;
#[cfg(any(windows, target_os = "linux"))]
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
mod record;
#[cfg(target_os = "linux")]
#[path = "linux/subvolume.rs"]
mod subvolume;
mod walk;

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use std::{fmt, io};

use ggb_core::{BuildError, IndexBuilder};

#[cfg(target_os = "linux")]
pub use follow::{Contents, FollowError, Follower, Stats, rule_of};
#[cfg(windows)]
pub use follower::{Contents, FollowError, Follower, OPEN_FILES, SECOND_LOOK, Scan, Scanned, Start, Stats, scan_table};
#[cfg(windows)]
pub use journal::{Journal, JournalError, OpenFiles, Position, Touched, Updates, make_journal};
#[cfg(target_os = "linux")]
pub use mounts::followed_mounts;
#[cfg(any(windows, target_os = "linux"))]
pub use ntfs::NtfsTable;
#[cfg(target_os = "linux")]
pub use read::Rule;
#[cfg(target_os = "linux")]
pub use subvolume::is_on_drive;
pub use walk::Walker;

/// A way of finding every file under a folder.
pub trait Scanner {
    /// Adds `root`, the folders above it, and everything inside it.
    ///
    /// Links are added but not followed, and other drives mounted inside are not entered. After
    /// an error, `index` may hold part of the scan and should be thrown away.
    fn scan(&self, root: &Path, index: &mut IndexBuilder, cancel: &AtomicBool) -> Result<Report, ScanError>;
}

/// What a scan found, and what it had to leave out.
#[derive(Debug, Default)]
pub struct Report {
    pub files: usize,
    pub folders: usize,
    pub links: usize,
    /// Folders whose contents were not read because they are on another file system.
    pub other_file_systems: Vec<PathBuf>,
    /// Cloud folders whose contents were not read because that would download them.
    pub online_only: Vec<PathBuf>,
    /// Items that were gone by the time they were read.
    pub vanished: usize,
    /// Files in the drive's own table that are left out because their name or folder is missing.
    pub unplaced: usize,
    /// Time spent reading that table. The rest went on building the tree.
    pub table_time: Duration,
    /// Folder IDs, and the number NTFS gives to their permissions. Folders with the same number have the
    /// same permissions. Folders without an entry must be treated as closed.
    pub permissions: Vec<(u32, u32)>,
    /// The file number of every entry in the index, for `Live`. Only a table scan of an empty index fills it.
    pub files_of: Vec<u64>,
    /// Items that could not be read, or only in part.
    pub denied: Vec<PathBuf>,
    pub failed: Vec<(PathBuf, io::Error)>,
}

#[derive(Debug)]
pub enum ScanError {
    /// The root itself could not be read.
    Root(io::Error),
    Build(BuildError),
    Cancelled,
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Root(error) => write!(f, "can't scan this folder: {error}"),
            Self::Build(error) => write!(f, "can't index this folder: {error}"),
            Self::Cancelled => f.write_str("the scan was cancelled"),
        }
    }
}

impl std::error::Error for ScanError {}
