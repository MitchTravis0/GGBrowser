//! Keeps the index of one drive up to date on Linux.
//!
//! The kernel says at which names something happened, but not in a reliable order, and not what was there. So
//! an event only means that this name must be looked at again. Linux keeps no record of what happens while
//! nobody listens, so every start needs a scan. A saved index only helps until that is done.

use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::fmt;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, RwLock, RwLockReadGuard};
use std::time::{Duration, Instant};

use ggb_core::{BuildError, Found, Live, LoadError, Seen};
use rustix::fs::{CWD, Mode, OFlags, fstatvfs, openat};
use rustix::io::Errno;
use rustix::mount::{OpenTreeFlags, open_tree};

use crate::kernel::{Handle, Names, Pending, Watch};
use crate::mounts::Mounts;
use crate::read::{ABOVE, Edges, Look, Rule, Table, find, is_replaced, list, number_above, open_in, read_all};
use crate::subvolume::{Subvolumes, whole};

/// The next version of any contents. Far apart, so that two are never the same.
static NEXT_VERSION: AtomicU64 = AtomicU64::new(1);

/// What a drive holds, for searching while a `Follower` keeps it up to date.
pub struct Contents {
    live: Live,
    /// The number of the rule of each folder.
    permissions: HashMap<u64, u32>,
    version: u64,
    /// The top folder and those above it, if it is mounted inside another drive.
    unlisted: Vec<u64>,
}

impl Contents {
    fn new(live: Live, permissions: HashMap<u64, u32>, at: &Path, top: u64) -> Self {
        let depth = at.components().count() - 1;
        let unlisted = if depth == 0 { Vec::new() } else { (0..depth).map(number_above).chain([top]).collect() };
        Self { live, permissions, version: NEXT_VERSION.fetch_add(1 << 32, Relaxed), unlisted }
    }

    pub fn live(&self) -> &Live {
        &self.live
    }

    /// Changes whenever a `Visible` made before is void, and with it all IDs. It doesn't change for new
    /// sizes and dates.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The number of a folder's rule. `None` means it is unknown, so it must count as closed.
    pub fn permissions(&self, folder: u64) -> Option<u32> {
        self.permissions.get(&folder).copied()
    }

    /// All folders with the number of their rule.
    pub fn folders(&self) -> impl Iterator<Item = (u64, u32)> {
        self.permissions.iter().map(|(&folder, &number)| (folder, number))
    }

    /// Entries that are only there for the paths. Another drive lists them.
    pub fn unlisted(&self) -> impl Iterator<Item = u32> {
        self.unlisted.iter().filter_map(|&folder| self.live.folder(folder))
    }

    /// Returns names to look at again.
    fn apply(&mut self, update: &Update) -> Result<Vec<(u64, Vec<u8>)>, BuildError> {
        let shape = self.live.shape();
        let left = self.live.apply_seen(&update.seen, &update.dates)?;
        let mut changed = false;
        for folder in &left.gone {
            changed |= self.permissions.remove(folder).is_some();
        }
        for &(folder, number) in &update.permissions {
            changed |= match number.filter(|_| self.live.folder(folder).is_some()) {
                Some(number) => self.permissions.insert(folder, number) != Some(number),
                None => self.permissions.remove(&folder).is_some(),
            };
        }
        if self.live.should_compact() {
            self.live.compact();
        }
        self.version += u64::from(changed || self.live.shape() != shape);
        Ok(left.look)
    }
}

#[derive(Default)]
struct Update {
    seen: Vec<Seen>,
    dates: Vec<(u64, i64)>,
    /// In the order they were read, so the last one for a folder counts.
    permissions: Vec<(u64, Option<u32>)>,
}

#[derive(Debug)]
pub enum FollowError {
    /// The drive isn't mounted there any more.
    Gone,
    Io(io::Error),
    Build(BuildError),
}

impl fmt::Display for FollowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gone => f.write_str("the drive was unmounted"),
            Self::Io(error) => error.fmt(f),
            Self::Build(error) => write!(f, "can't update the index: {error}"),
        }
    }
}

impl std::error::Error for FollowError {}

impl From<io::Error> for FollowError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<Errno> for FollowError {
    fn from(error: Errno) -> Self {
        Self::Io(error.into())
    }
}

impl From<BuildError> for FollowError {
    fn from(error: BuildError) -> Self {
        Self::Build(error)
    }
}

/// Work done so far.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    /// Names that were looked at.
    pub names: usize,
    pub scans: usize,
    /// How long the last scan took.
    pub scan_time: Duration,
    /// What the last scan couldn't read.
    pub failed: usize,
}

pub struct Follower {
    at: PathBuf,
    /// Which device and subvolume it is.
    drive: (String, Option<u64>),
    mounts: Mounts,
    /// The drive's top folder in a view of our own, where nothing is mounted over its folders.
    top: OwnedFd,
    /// Keeps that view. Without it, unmounting would work but leave the drive in use.
    _view: OwnedFd,
    /// Where all of it can be reached by handle. On Btrfs, that includes the other subvolumes.
    whole: OwnedFd,
    top_file: u64,
    edges: Edges,
    watch: Watch,
    table: Table,
    contents: Option<Arc<RwLock<Contents>>>,
    scanned: Option<Instant>,
    /// Only tests change it.
    #[doc(hidden)]
    pub between_scans: Duration,
    pub stats: Stats,
}

/// Don't start another scan before this long.
const BETWEEN_SCANS: Duration = Duration::from_secs(60);

type Stopping<'a> = &'a (dyn Fn() -> bool + Sync);

impl Follower {
    /// Starts to collect changes of the drive mounted at `at`. Needs root. Call `scan` or `load` next.
    pub fn start(at: &Path) -> Result<Self, FollowError> {
        let mounts = Mounts::open()?;
        let place = mounts.at(at)?.ok_or(FollowError::Gone)?;
        let view = open_tree(CWD, at, OpenTreeFlags::OPEN_TREE_CLONE | OpenTreeFlags::OPEN_TREE_CLOEXEC)?;
        let top = openat(&view, c".", OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?;
        let top_file = Look::at(&top)?.file;
        let number = |path: &PathBuf| {
            let path = CString::new(path.strip_prefix(at).ok()?.as_os_str().as_bytes()).ok()?;
            Handle::at(&top, &path).ok()?.number()
        };
        let edges = Edges {
            covered: place.covered.iter().filter_map(number).collect(),
            subvolumes: Subvolumes::new(top_file, &place.others),
        };
        let whole = match place.drive.1 {
            Some(_) => whole(&place.source)?,
            None => top.try_clone()?,
        };
        let watch = Watch::start(&whole, edges.subvolumes.clone())?;
        Ok(Self {
            at: at.to_owned(),
            drive: place.drive,
            mounts,
            top,
            _view: view,
            whole,
            top_file,
            edges,
            watch,
            table: Table::default(),
            contents: None,
            scanned: None,
            between_scans: BETWEEN_SCANS,
            stats: Stats::default(),
        })
    }

    /// The same for as long as the drive isn't formatted.
    pub fn id(&self) -> io::Result<u64> {
        Ok(fstatvfs(&self.top)?.f_fsid)
    }

    /// For searching from other threads. `None` before the first `load` or `scan`.
    pub fn contents(&self) -> Option<&Arc<RwLock<Contents>>> {
        self.contents.as_ref()
    }

    /// As if there had been too many changes to note.
    #[doc(hidden)]
    pub fn lose_changes(&self) {
        self.watch.lose();
    }

    fn read(&self) -> Option<RwLockReadGuard<'_, Contents>> {
        Some(self.contents.as_ref()?.read().expect("an update stopped halfway"))
    }

    /// The rules behind the numbers, and a version that goes up when there are others.
    pub fn rules(&self) -> (impl Iterator<Item = (u32, &Rule)>, u64) {
        (self.table.numbers.iter().map(|(rule, &number)| (number, rule)), self.table.version)
    }

    /// Goes on with a saved index, which is out of date until the next `scan`.
    pub fn load(&mut self, saved: &Path) -> Result<(), LoadError> {
        let (live, note) = Live::load(saved)?;
        let (table, permissions) = read_note(&note, &self.at).ok_or(LoadError::Damaged)?;
        self.table = table;
        self.publish(Contents::new(live, permissions, &self.at, self.top_file));
        Ok(())
    }

    /// Later versions of the same drive replace the earlier ones where others already look at them.
    fn publish(&mut self, contents: Contents) {
        match &self.contents {
            Some(old) => *old.write().expect("an update stopped halfway") = contents,
            None => self.contents = Some(Arc::new(RwLock::new(contents))),
        }
    }

    /// Saves the index if there is one.
    pub fn save(&self, to: &Path) -> io::Result<()> {
        let Some(contents) = &self.contents else { return Ok(()) };
        {
            let mut contents = contents.write().expect("an update stopped halfway");
            contents.live.compact();
            contents.version += 1;
        }
        let contents = contents.read().expect("an update stopped halfway");
        contents.live.save(to, &write_note(&self.table, &contents.permissions, &self.at))
    }

    /// Reads the whole drive. Stops early, without a result, once `stopping` says so.
    pub fn scan(&mut self, stopping: Stopping) -> Result<(), FollowError> {
        let start = Instant::now();
        // The scan sees all of these.
        self.watch.take()?;
        let whole = read_all(&self.top, &self.at, &mut self.table, &self.edges, stopping)?;
        let Some(whole) = whole else { return Ok(()) };
        self.stats.failed = whole.failed;
        let live = Live::new(whole.index, whole.files, &[]);
        let mut contents = Contents::new(live, whole.permissions, &self.at, self.top_file);
        // What happened meanwhile may be only half in it.
        let pending = self.watch.take()?;
        if pending.lost {
            self.watch.lose();
        } else {
            let update = self.look(&contents, pending, true);
            let again = contents.apply(&update)?;
            contents.apply(&self.look_again(&contents, again))?;
        }
        self.publish(contents);
        self.stats.scans += 1;
        self.stats.scan_time = start.elapsed();
        self.scanned = Some(Instant::now());
        Ok(())
    }

    /// Applies what happened since the last time. Call this about once a second.
    ///
    /// Scans again if changes were lost. After an error, the index is usable but out of date.
    pub fn catch_up(&mut self, stopping: Stopping) -> Result<(), FollowError> {
        if self.mounts.have_changed()? && self.mounts.at(&self.at)?.is_none_or(|place| place.drive != self.drive) {
            return Err(FollowError::Gone);
        }
        let pending = self.watch.take()?;
        if pending.lost || self.contents.is_none() {
            // Also not before ten times as long as the last one took.
            let least = self.between_scans.max(self.stats.scan_time * 10);
            if self.scanned.is_some_and(|when| when.elapsed() < least) {
                self.watch.lose();
                return Ok(());
            }
            return self.scan(stopping);
        }
        if pending.folders.is_empty() {
            return Ok(());
        }
        let contents = self.contents.clone().expect("checked above");
        // Only this follower ever writes, so reading during slow lookups blocks nobody.
        let update = self.look(&contents.read().expect("an update stopped halfway"), pending, false);
        let again = contents.write().expect("an update stopped halfway").apply(&update)?;
        if !again.is_empty() {
            let update = self.look_again(&contents.read().expect("an update stopped halfway"), again);
            contents.write().expect("an update stopped halfway").apply(&update)?;
        }
        if self.table.is_filling() {
            let used: HashSet<u32> = self
                .read()
                .into_iter()
                .flat_map(|contents| contents.folders().map(|(_, n)| n).collect::<Vec<_>>())
                .collect();
            self.table.keep(|number| used.contains(&number));
        }
        Ok(())
    }

    /// Finds out what is at these names now. With `is_first`, folders that were moved are read again, because
    /// the scan may have missed them in both places.
    fn look(&mut self, contents: &Contents, pending: Pending, is_first: bool) -> Update {
        let mut update = Update::default();
        let mut there = Vec::new();
        for (handle, names) in pending.folders {
            let Some(folder) = handle.number() else {
                self.watch.lose();
                continue;
            };
            if !self.edges.enters(folder) {
                continue;
            }
            self.stats.names += names.len();
            match handle.open(&self.whole) {
                Ok(opened) => there.push((handle, folder, opened, names)),
                // These come first, because a new folder can have the number of one that is gone.
                Err(error) if Errno::from_io_error(&error).is_some_and(is_replaced) => {
                    update.seen.extend(names.into_keys().map(|name| Seen { folder, name, found: None }));
                }
                Err(_) => self.watch.put_back(handle, names),
            }
        }
        for (handle, folder, opened, names) in there {
            self.note(&mut update, &opened, folder);
            self.look_in(&mut update, contents, &handle, folder, &opened, names, is_first);
        }
        // Folders that nobody knows are covered, or out of sight for now. Once they are back, all of them is read.
        let found: HashSet<u64> = update
            .seen
            .iter()
            .filter_map(|seen| seen.found)
            .filter(|found| found.is_dir)
            .map(|found| found.file)
            .collect();
        update.seen.retain(|seen| {
            seen.found.is_none() || found.contains(&seen.folder) || contents.live.folder(seen.folder).is_some()
        });
        update
    }

    #[allow(clippy::too_many_arguments)]
    fn look_in(
        &mut self,
        update: &mut Update,
        contents: &Contents,
        handle: &Handle,
        folder: u64,
        opened: &OwnedFd,
        names: Names,
        is_first: bool,
    ) {
        let mut later = Names::new();
        for (name, moved) in names {
            if name == b"." {
                continue;
            }
            let Ok(c_name) = CString::new(name.clone()) else { continue };
            let mut found = match find(opened, folder, &c_name) {
                Ok(found) => found,
                Err(_) => {
                    later.insert(name, moved);
                    continue;
                }
            };
            if let Some(Found { file, is_dir: true, .. }) = found
                && self.edges.enters(file)
            {
                // Its number may have belonged to another folder before, with other permissions.
                match open_in(opened, Path::new(OsStr::from_bytes(&name))) {
                    Ok(inner) if self.note(update, &inner, file) => {
                        if contents.live.folder(file).is_none() || is_first && moved {
                            self.look_at_all(update, inner, file);
                        }
                    }
                    // It was replaced this moment, so there will be another event.
                    Ok(_) => found = None,
                    Err(error) if is_replaced(error) => found = None,
                    // It can be listed, but nobody can be shown what is in it.
                    Err(_) => update.permissions.push((file, None)),
                }
            }
            update.seen.push(Seen { folder, name, found });
        }
        if !later.is_empty() {
            self.watch.put_back(handle.clone(), later);
        }
    }

    /// Notes the date and rule of an open folder. Returns whether it is the expected one.
    fn note(&mut self, update: &mut Update, opened: &OwnedFd, folder: u64) -> bool {
        match Look::at(opened) {
            Ok(look) if look.file == folder => {
                update.dates.push((folder, look.modified));
                update.permissions.push((folder, look.rule.and_then(|rule| self.table.number(rule))));
                true
            }
            _ => false,
        }
    }

    /// Everything inside a folder that wasn't known before.
    fn look_at_all(&mut self, update: &mut Update, top: OwnedFd, folder: u64) {
        let mut folders = vec![(PathBuf::new(), folder)];
        while let Some((path, folder)) = folders.pop() {
            // Whatever goes wrong here either comes with an event of its own, or would again.
            let Ok(opened) = open_in(&top, &path) else { continue };
            if !self.note(update, &opened, folder) {
                continue;
            }
            if !self.edges.holds(&opened, folder) {
                update.permissions.push((folder, None));
                continue;
            }
            for (name, found) in list(&opened, folder, &mut 0) {
                if found.is_dir && self.edges.enters(found.file) {
                    folders.push((path.join(OsStr::from_bytes(name.as_bytes())), found.file));
                }
                update.seen.push(Seen { folder, name: name.into_bytes(), found: Some(found) });
            }
        }
    }

    /// Looks at names for which there was no event.
    fn look_again(&mut self, contents: &Contents, names: Vec<(u64, Vec<u8>)>) -> Update {
        let mut update = Update::default();
        for (folder, name) in names {
            let Some(id) = contents.live.folder(folder) else { continue };
            let path = PathBuf::from(OsStr::from_bytes(&contents.live.index().path(id, b'/')).to_owned());
            let Ok(path) = path.strip_prefix(&self.at) else { continue };
            // If it was moved or deleted meanwhile, there is an event for that.
            let Ok(opened) = open_in(&self.top, path) else { continue };
            if self.note(&mut update, &opened, folder)
                && let Ok(c_name) = CString::new(name.clone())
                && let Ok(found) = find(&opened, folder, &c_name)
            {
                update.seen.push(Seen { folder, name, found });
            }
        }
        update
    }
}

/// Opens a folder by its full path, to ask who may list it.
pub fn rule_of(folder: &Path) -> io::Result<Rule> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    Rule::of(&openat(CWD.as_fd(), folder, flags, Mode::empty())?)
}

const NOTE: &[u8; 4] = b"ggL1";

fn write_note(table: &Table, permissions: &HashMap<u64, u32>, at: &Path) -> Vec<u8> {
    let mut note = NOTE.to_vec();
    let mut add = |bytes: &[u8]| {
        note.extend((bytes.len() as u32).to_le_bytes());
        note.extend(bytes);
    };
    add(at.as_os_str().as_bytes());
    for (rule, number) in &table.numbers {
        if *number != ABOVE {
            let mut bytes = Vec::new();
            for part in [*number, rule.owner, rule.group, rule.mode.into()] {
                bytes.extend(part.to_le_bytes());
            }
            bytes.extend(&rule.list);
            add(&bytes);
        }
    }
    add(&[]);
    for (folder, number) in permissions {
        note.extend(folder.to_le_bytes());
        note.extend(number.to_le_bytes());
    }
    note
}

fn read_note(note: &[u8], at: &Path) -> Option<(Table, HashMap<u64, u32>)> {
    fn part<'a>(rest: &mut &'a [u8]) -> Option<&'a [u8]> {
        let (length, after) = rest.split_first_chunk()?;
        let (bytes, after) = after.split_at_checked(u32::from_le_bytes(*length) as usize)?;
        *rest = after;
        Some(bytes)
    }
    let mut rest = note.strip_prefix(NOTE)?;
    // Moved elsewhere, its paths would be wrong.
    if part(&mut rest)? != at.as_os_str().as_bytes() {
        return None;
    }
    let mut table = Table::default();
    let mut new = HashMap::from([(ABOVE, ABOVE)]);
    loop {
        let bytes = part(&mut rest)?;
        if bytes.is_empty() {
            break;
        }
        let (numbers, list) = bytes.split_at_checked(16)?;
        let number = |at: usize| u32::from_le_bytes(numbers[at..at + 4].try_into().expect("4 bytes"));
        let rule = Rule { owner: number(4), group: number(8), mode: number(12) as u16, list: list.to_vec() };
        new.insert(number(0), table.number(rule)?);
    }
    if !rest.len().is_multiple_of(12) {
        return None;
    }
    let folder = |bytes: &[u8]| {
        let (folder, number) = bytes.split_at(8);
        let number = u32::from_le_bytes(number.try_into().expect("4 bytes"));
        Some((u64::from_le_bytes(folder.try_into().expect("8 bytes")), *new.get(&number)?))
    };
    // One without a rule stays closed.
    Some((table, rest.chunks(12).filter_map(folder).collect()))
}
