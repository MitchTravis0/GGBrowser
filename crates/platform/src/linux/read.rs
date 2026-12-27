//! Reads folders with everything that searching and permissions need.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use ggb_core::{BuildError, Entry, Found, Index, IndexBuilder};
use rayon::Scope;
use rustix::fs::{AtFlags, FileType, Mode, OFlags, RawDir, Stat, fgetxattr, fstat, openat, statat};
use rustix::io::Errno;

use crate::kernel::Handle;
use crate::os::on_drive;
use crate::subvolume::{Subvolumes, is_stub, number_in};

/// Who may list a folder: its owner, group and mode, and its access list if it has one.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Rule {
    pub owner: u32,
    pub group: u32,
    pub mode: u16,
    /// As the kernel gives it, or empty.
    pub list: Vec<u8>,
}

impl Rule {
    /// Roughly how much memory it takes.
    pub fn size(&self) -> usize {
        size_of::<Self>() + self.list.len()
    }

    /// Of an open folder.
    pub fn of(folder: &OwnedFd) -> io::Result<Self> {
        Ok(Self::with(folder, &fstat(folder)?)?)
    }

    fn with(folder: &OwnedFd, data: &Stat) -> Result<Self, Errno> {
        let mut list = vec![0; 256];
        let length = loop {
            match fgetxattr(folder, c"system.posix_acl_access", &mut list[..]) {
                Ok(length) => break length,
                Err(Errno::NODATA | Errno::OPNOTSUPP) => break 0,
                // An attribute is never longer than 64 KB.
                Err(Errno::RANGE) if list.len() < 1 << 17 => list.resize(list.len() * 8, 0),
                Err(error) => return Err(error),
            }
        };
        list.truncate(length);
        list.shrink_to_fit();
        Ok(Self { owner: data.st_uid, group: data.st_gid, mode: (data.st_mode & 0o7777) as u16, list })
    }
}

/// Memory for one drive's rules. What doesn't fit counts as closed, so that nobody can fill the memory by
/// giving many folders long access lists.
const MOST_BYTES: usize = 32 << 20;

/// The next number for a rule. Never used again, also not after a drive was unmounted, because whoever searches
/// remembers answers by number.
static NEXT: AtomicU32 = AtomicU32::new(ABOVE + 1);

/// Gives each rule a number. The same rule has the same number.
pub(crate) struct Table {
    pub numbers: HashMap<Rule, u32>,
    /// Goes up with every change.
    pub version: u64,
    bytes: usize,
}

/// For the folders above a drive, which are on others. Whoever searches must ask those themselves.
pub(crate) const ABOVE: u32 = 0;

impl Default for Table {
    fn default() -> Self {
        let everyone = Rule { owner: 0, group: 0, mode: 0o10000 | 0o777, list: Vec::new() };
        Self { numbers: HashMap::from([(everyone, ABOVE)]), version: 1, bytes: 0 }
    }
}

impl Table {
    pub fn number(&mut self, rule: Rule) -> Option<u32> {
        if let Some(number) = self.numbers.get(&rule) {
            return Some(*number);
        }
        if self.bytes + rule.size() > MOST_BYTES {
            return None;
        }
        // None is left after four billion, and then new rules count as closed.
        let number = NEXT.try_update(Relaxed, Relaxed, |next| next.checked_add(1)).ok()?;
        self.bytes += rule.size();
        self.version += 1;
        self.numbers.insert(rule, number);
        Some(number)
    }

    pub fn is_filling(&self) -> bool {
        self.bytes > MOST_BYTES / 2
    }

    /// Forgets those that no folder has any more.
    pub fn keep(&mut self, is_used: impl Fn(u32) -> bool) {
        self.numbers.retain(|_, number| *number == ABOVE || is_used(*number));
        self.bytes = self.numbers.keys().map(Rule::size).sum();
        self.version += 1;
    }
}

const FOLDER: OFlags =
    OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC).union(OFlags::NOATIME);

/// Opens a folder inside another, without following links in the last part.
pub(crate) fn open_in(top: &OwnedFd, path: &Path) -> Result<OwnedFd, Errno> {
    if path.as_os_str().is_empty() {
        return openat(top, c".", FOLDER, Mode::empty());
    }
    match openat(top, path, FOLDER, Mode::empty()) {
        // The kernel takes paths of up to 4096 bytes, but folders can nest deeper than that.
        Err(Errno::NAMETOOLONG) => {
            let mut parts = path.components();
            let mut at = openat(top, parts.next().ok_or(Errno::NOENT)?.as_os_str(), FOLDER, Mode::empty())?;
            for part in parts {
                at = openat(&at, part.as_os_str(), FOLDER, Mode::empty())?;
            }
            Ok(at)
        }
        result => result,
    }
}

/// Whether something else, or nothing, is where a folder was a moment ago.
pub(crate) fn is_replaced(error: Errno) -> bool {
    matches!(error, Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::STALE)
}

fn errno(error: io::Error) -> Errno {
    Errno::from_io_error(&error).unwrap_or(Errno::OVERFLOW)
}

/// Where a drive ends, so what is in some of its folders doesn't count.
pub(crate) struct Edges {
    /// Folders that others are mounted on. Nobody can see what is really in them.
    pub covered: HashSet<u64>,
    pub subvolumes: Subvolumes,
}

impl Edges {
    /// Whether it is worth opening a folder. Once it is open, ask `holds`.
    pub fn enters(&self, folder: u64) -> bool {
        !self.covered.contains(&folder) && !is_stub(folder)
    }

    pub fn holds(&self, opened: &OwnedFd, folder: u64) -> bool {
        self.subvolumes.hold(opened, folder)
    }
}

/// A folder itself.
pub(crate) struct Look {
    pub file: u64,
    pub modified: i64,
    /// `None` if it can't be read, so the folder must stay closed.
    pub rule: Option<Rule>,
}

impl Look {
    pub fn at(folder: &OwnedFd) -> Result<Self, Errno> {
        let data = fstat(folder)?;
        let file = Handle::at(folder, c"").map_err(errno)?.number().ok_or(Errno::OVERFLOW)?;
        Ok(Self { file, modified: data.st_mtime, rule: Rule::with(folder, &data).ok() })
    }
}

/// What has this name in a folder now.
pub(crate) fn find(folder: &OwnedFd, number: u64, name: &CStr) -> Result<Option<Found>, Errno> {
    match statat(folder, name, AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT) {
        Ok(data) => {
            let kind = FileType::from_raw_mode(data.st_mode);
            let is_dir = kind == FileType::Directory;
            let file = match number_in(folder, number, name, data.st_ino, is_dir) {
                Ok(file) => file,
                // Deleted this moment.
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(errno(error)),
            };
            Ok(Some(Found {
                file,
                size: if kind == FileType::RegularFile { data.st_size as u64 } else { 0 },
                used: on_drive(&data),
                modified: data.st_mtime,
                is_dir,
            }))
        }
        Err(Errno::NOENT) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Everything in a folder. What can't be read is left out and counted.
pub(crate) fn list(folder: &OwnedFd, number: u64, failed: &mut usize) -> Vec<(CString, Found)> {
    let mut names = Vec::new();
    let mut buffer = [MaybeUninit::uninit(); 32 * 1024];
    let mut entries = RawDir::new(folder, &mut buffer);
    while let Some(entry) = entries.next() {
        match entry {
            Ok(entry) if matches!(entry.file_name().to_bytes(), b"." | b"..") => {}
            Ok(entry) => names.push((entry.ino(), entry.file_name().to_owned())),
            Err(error) => {
                // Reading a folder that was deleted meanwhile says that it isn't there.
                *failed += usize::from(!is_replaced(error));
                break;
            }
        }
    }
    // Hard disks have the details of files in this order.
    names.sort_unstable();
    let mut found = Vec::with_capacity(names.len());
    for (_, name) in names {
        match find(folder, number, &name) {
            Ok(Some(item)) => found.push((name, item)),
            Ok(None) => {}
            Err(error) => *failed += usize::from(!is_replaced(error)),
        }
    }
    found
}

/// A drive as it was read.
pub(crate) struct Whole {
    pub index: Index,
    pub files: Vec<u64>,
    pub permissions: HashMap<u64, u32>,
    /// Folders and files that couldn't be read.
    pub failed: usize,
}

struct Reading<'a> {
    top: &'a OwnedFd,
    edges: &'a Edges,
    stopping: &'a (dyn Fn() -> bool + Sync),
    output: Mutex<Output<'a>>,
}

struct Output<'a> {
    index: IndexBuilder,
    files: Vec<u64>,
    permissions: HashMap<u64, u32>,
    table: &'a mut Table,
    failed: usize,
    error: Option<BuildError>,
}

impl Output<'_> {
    fn push(&mut self, name: &[u8], parent: Option<u32>, found: Found) -> Result<u32, BuildError> {
        let Found { file, size, used, modified, is_dir } = found;
        let id = self.index.push(Entry { name, parent, size, used, modified, is_dir })?;
        self.files.push(file);
        Ok(id)
    }
}

/// Stands for a folder above the drive. Real files never have such high numbers.
pub(crate) fn number_above(depth: usize) -> u64 {
    u64::MAX - depth as u64
}

/// Reads the whole drive at `at`, whose top folder is `top`. `None` if it was stopped.
pub(crate) fn read_all(
    top: &OwnedFd,
    at: &Path,
    table: &mut Table,
    edges: &Edges,
    stopping: &(dyn Fn() -> bool + Sync),
) -> io::Result<Option<Whole>> {
    let mut output = Output {
        index: IndexBuilder::default(),
        files: Vec::new(),
        permissions: HashMap::new(),
        table,
        failed: 0,
        error: None,
    };
    // The folders above come first, so that paths and `under:` work from the top.
    let depth = at.components().count() - 1;
    let mut parent = None;
    let top_look = Look::at(top)?;
    for (i, part) in at.components().enumerate() {
        let file = if i == depth { top_look.file } else { number_above(i) };
        let modified = if i == depth { top_look.modified } else { 0 };
        let found = Found { file, size: 0, used: 0, modified, is_dir: true };
        if i < depth {
            output.permissions.insert(file, ABOVE);
        }
        parent = Some(output.push(part.as_os_str().as_bytes(), parent, found).map_err(io::Error::other)?);
    }
    let id = parent.ok_or(io::ErrorKind::InvalidInput)?;
    let pool =
        rayon::ThreadPoolBuilder::new().thread_name(|i| format!("scan-{i}")).build().map_err(io::Error::other)?;
    let reading = Reading { top, edges, stopping, output: Mutex::new(output) };
    pool.scope(|scope| visit(scope, &reading, Path::new("").into(), top_look.file, id));
    let output = reading.output.into_inner().expect("a scan thread panicked");
    if stopping() {
        return Ok(None);
    }
    if let Some(error) = output.error {
        return Err(io::Error::other(error));
    }
    let (index, _) = output.index.finish().map_err(io::Error::other)?;
    Ok(Some(Whole { index, files: output.files, permissions: output.permissions, failed: output.failed }))
}

fn visit<'s>(scope: &Scope<'s>, reading: &'s Reading, path: Box<Path>, file: u64, id: u32) {
    if (reading.stopping)() {
        return;
    }
    let mut failed = 0;
    // Another folder can have come to this place meanwhile. Then there are changes to look at later.
    let read = open_in(reading.top, &path).and_then(|folder| Ok((Look::at(&folder)?, folder)));
    let (rule, items) = match read {
        Ok((look, _)) if look.file != file => return,
        Ok((_, folder)) if !reading.edges.holds(&folder, file) => return,
        Ok((look, folder)) => (look.rule, list(&folder, file, &mut failed)),
        Err(error) if is_replaced(error) => return,
        Err(_) => {
            failed += 1;
            (None, Vec::new())
        }
    };
    let mut inside = Vec::new();
    let mut output = reading.output.lock().expect("a scan thread panicked");
    if output.error.is_some() {
        return;
    }
    output.failed += failed;
    if let Some(number) = rule.and_then(|rule| output.table.number(rule)) {
        output.permissions.insert(file, number);
    }
    for (name, found) in items {
        let id = match output.push(name.as_bytes(), Some(id), found) {
            Ok(id) => id,
            Err(error) => {
                output.error = Some(error);
                return;
            }
        };
        if found.is_dir && reading.edges.enters(found.file) {
            inside.push((path.join(std::ffi::OsStr::from_bytes(name.as_bytes())).into_boxed_path(), found.file, id));
        }
    }
    drop(output);
    for (path, file, id) in inside {
        scope.spawn(move |scope| visit(scope, reading, path, file, id));
    }
}
