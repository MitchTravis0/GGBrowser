//! Scans by listing one folder after another. Works on any file system, without special rights.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use ggb_core::{BuildError, Entry, IndexBuilder};
use rayon::{Scope, ThreadPoolBuilder};

use crate::{Report, ScanError, Scanner, os};

/// Lists folders in parallel on its own threads, so that waiting for a drive can't hold up searches.
pub struct Walker {
    pub threads: usize,
}

impl Default for Walker {
    fn default() -> Self {
        Self { threads: std::thread::available_parallelism().map_or(4, |n| n.get()) }
    }
}

// Each system reports only one of the last two.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Folder,
    Link,
    OtherFileSystem,
    OnlineOnly,
}

pub(crate) struct Item {
    /// Where the name ends in `Listing::names`. It starts where the previous one ends.
    pub name_end: usize,
    pub kind: Kind,
    pub size: u64,
    /// Bytes on the drive. Windows only says that about files it opens, so there it is the size.
    pub used: u64,
    pub modified: i64,
    /// Full path, for everything but files and links.
    pub path: Option<PathBuf>,
}

/// The contents of one folder. Errors leave it incomplete rather than empty.
#[derive(Default)]
pub(crate) struct Listing {
    pub names: Vec<u8>,
    pub items: Vec<Item>,
    pub errors: Vec<(PathBuf, io::Error)>,
}

struct Shared<'a> {
    file_system: os::FileSystem,
    cancel: &'a AtomicBool,
    output: Mutex<Output<'a>>,
}

struct Output<'a> {
    index: &'a mut IndexBuilder,
    report: Report,
    error: Option<BuildError>,
}

impl Scanner for Walker {
    fn scan(&self, root: &Path, index: &mut IndexBuilder, cancel: &AtomicBool) -> Result<Report, ScanError> {
        // On Windows this also gives a \\?\ path, which allows long paths and names ending in a
        // dot or space.
        let root = fs::canonicalize(root).map_err(ScanError::Root)?;
        fs::read_dir(&root).map_err(ScanError::Root)?;
        let file_system = os::FileSystem::of(&root).map_err(ScanError::Root)?;
        let id = add_root(&root, index).map_err(ScanError::Build)?;

        let pool = ThreadPoolBuilder::new()
            .num_threads(self.threads)
            .thread_name(|i| format!("scan-{i}"))
            .build()
            .map_err(|error| ScanError::Root(io::Error::other(error)))?;
        let shared = Shared {
            file_system,
            cancel,
            output: Mutex::new(Output { index, report: Report::default(), error: None }),
        };
        pool.scope(|scope| visit(scope, &shared, root, id));

        let output = shared.output.into_inner().expect("a scan thread panicked");
        if let Some(error) = output.error {
            return Err(ScanError::Build(error));
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(ScanError::Cancelled);
        }
        Ok(output.report)
    }
}

/// Adds the root and the folders above it, so that paths and `under:` work from the top.
pub(crate) fn add_root(root: &Path, index: &mut IndexBuilder) -> Result<u32, BuildError> {
    let mut parent = None;
    let mut path = PathBuf::new();
    for part in root.components() {
        path.push(part);
        let name = match part {
            Component::Prefix(prefix) => os::prefix_name(prefix),
            // "C:" already stands for "C:\".
            Component::RootDir if parent.is_some() => continue,
            _ => os::name_bytes(part.as_os_str()).into_owned(),
        };
        let modified = fs::symlink_metadata(&path).map_or(0, |data| os::modified(&data));
        parent = Some(index.push(Entry { name: &name, parent, size: 0, used: 0, modified, is_dir: true })?);
    }
    parent.ok_or(BuildError::BadName)
}

fn visit<'s>(scope: &Scope<'s>, shared: &'s Shared, folder: PathBuf, id: u32) {
    if shared.cancel.load(Ordering::Relaxed) {
        return;
    }
    let mut listing = os::list(&folder, &shared.file_system)
        .unwrap_or_else(|error| Listing { errors: vec![(folder, error)], ..Listing::default() });
    let mut inside = Vec::new();

    let mut output = shared.output.lock().expect("a scan thread panicked");
    let Output { index, report, error } = &mut *output;
    if error.is_some() {
        return;
    }
    let mut start = 0;
    for item in listing.items {
        let name = &listing.names[start..item.name_end];
        start = item.name_end;
        let is_dir = !matches!(item.kind, Kind::File | Kind::Link);
        let entry = Entry { name, parent: Some(id), size: item.size, used: item.used, modified: item.modified, is_dir };
        let id = match index.push(entry) {
            Ok(id) => id,
            Err(problem) => {
                *error = Some(problem);
                return;
            }
        };
        match item.kind {
            Kind::File => report.files += 1,
            Kind::Link => report.links += 1,
            _ => report.folders += 1,
        }
        if let Some(path) = item.path {
            match item.kind {
                Kind::OtherFileSystem => report.other_file_systems.push(path),
                Kind::OnlineOnly => report.online_only.push(path),
                _ => inside.push((path, id)),
            }
        }
    }
    for (path, problem) in listing.errors.drain(..) {
        match problem.kind() {
            io::ErrorKind::NotFound => report.vanished += 1,
            io::ErrorKind::PermissionDenied => report.denied.push(path),
            _ => report.failed.push((path, problem)),
        }
    }
    drop(output);

    for (path, id) in inside {
        scope.spawn(move |scope| visit(scope, shared, path, id));
    }
}
