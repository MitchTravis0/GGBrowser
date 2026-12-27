//! Keeps the index of one drive up to date, also across restarts.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};

use ggb_core::{BuildError, Index, IndexBuilder, Live, LoadError};

use crate::{Journal, JournalError, NtfsTable, OpenFiles, Position, ScanError, Scanner, Touched, Updates};

/// Windows writes to the journal before it has finished updating the file's own record, so everything
/// is looked at again after this long. Without that, some sizes stay wrong.
pub const SECOND_LOOK: Duration = Duration::from_secs(1);

/// How often to look at files that stay open.
pub const OPEN_FILES: Duration = Duration::from_secs(5);

/// How far before a scan to start reading the journal, because the scan misses the latest changes.
const BEFORE_SCAN: Duration = Duration::from_secs(300);

/// Changes looked up at a time.
const BATCH: usize = 20_000;

/// Indexes a drive from nothing.
pub type Scan = Box<dyn Fn(&Path) -> Result<Scanned, ScanError> + Send>;

pub struct Scanned {
    pub index: Index,
    /// The file number of each entry.
    pub files: Vec<u64>,
    /// See `Report::permissions`. Folders that are left out are looked up one by one.
    pub permissions: Vec<(u32, u32)>,
}

/// What a drive holds, for searching while a `Follower` keeps it up to date.
pub struct Contents {
    live: Live,
    /// The number of the permissions of each folder.
    permissions: HashMap<u64, u32>,
    version: u64,
}

impl Contents {
    pub fn live(&self) -> &Live {
        &self.live
    }

    /// Changes whenever a `Visible` made before is void, and with it all IDs. It doesn't change for new
    /// sizes and dates.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The number of a folder's permissions, or 0 if NTFS gave it none. `None` means they are unknown, so
    /// it must count as closed.
    pub fn permissions(&self, folder: u64) -> Option<u32> {
        self.permissions.get(&folder).copied()
    }

    /// Entries that are only there for the paths. Drives of Windows have none.
    pub fn unlisted(&self) -> impl Iterator<Item = u32> {
        std::iter::empty()
    }

    /// All folders with the number of their permissions.
    pub fn folders(&self) -> impl Iterator<Item = (u64, u32)> {
        self.permissions.iter().map(|(&folder, &number)| (folder, number))
    }

    fn apply(&mut self, updates: &Updates) -> Result<(), BuildError> {
        let shape = self.live.shape();
        self.live.apply(&updates.changes)?;
        let mut changed = false;
        for change in updates.changes.iter().filter(|change| change.names.is_empty()) {
            changed |= self.permissions.remove(&change.file).is_some();
        }
        // Better to hide too much than to go by old permissions.
        for file in &updates.unclear {
            changed |= self.permissions.remove(file).is_some();
        }
        for &(folder, number) in &updates.permissions {
            changed |= self.permissions.insert(folder, number) != Some(number);
        }
        if self.live.should_compact() {
            self.live.compact();
        }
        self.version += u64::from(changed || self.live.shape() != shape);
        Ok(())
    }
}

pub struct Follower {
    journal: Journal,
    drive: PathBuf,
    scan: Scan,
    contents: Arc<RwLock<Contents>>,
    /// Everything before this has been applied.
    position: Position,
    /// Changes that still need their second look, and where they start in the journal.
    recent: VecDeque<(Instant, Position, Vec<Touched>)>,
    /// Files that are gone, as long as `recent` may name them.
    deleted: HashSet<u64>,
    open: OpenFiles,
    open_checked: Instant,
    pub stats: Stats,
}

/// Work done so far.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    /// Records in the journal, counted each time they are looked at.
    pub records: usize,
    pub looked_up: usize,
    /// See `Updates::unclear`.
    pub unclear: usize,
    /// Most files that had to wait for their folder after a batch.
    pub waiting: usize,
    pub rescans: usize,
    pub time: Duration,
    /// How long it took to look at the open files, the last time.
    pub open_time: Duration,
}

/// Where the index came from.
#[derive(Debug)]
pub enum Start {
    /// From the saved file, so it only has to catch up.
    Resumed,
    /// There was no saved file.
    First,
    /// The saved file could not be used.
    Unreadable(LoadError),
    /// Changes since it was saved are no longer in the journal.
    TooOld,
}

#[derive(Debug)]
pub enum FollowError {
    Journal(JournalError),
    Scan(ScanError),
    Build(BuildError),
}

impl fmt::Display for FollowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Journal(error) => error.fmt(f),
            Self::Scan(error) => error.fmt(f),
            Self::Build(error) => write!(f, "can't update the index: {error}"),
        }
    }
}

impl std::error::Error for FollowError {}

impl From<JournalError> for FollowError {
    fn from(error: JournalError) -> Self {
        Self::Journal(error)
    }
}

impl From<ScanError> for FollowError {
    fn from(error: ScanError) -> Self {
        Self::Scan(error)
    }
}

impl From<BuildError> for FollowError {
    fn from(error: BuildError) -> Self {
        Self::Build(error)
    }
}

/// Reads the drive's file table. Needs administrator rights.
pub fn scan_table() -> Scan {
    Box::new(|drive| {
        let mut builder = IndexBuilder::default();
        let table = NtfsTable::default();
        let report = table.scan(drive, &mut builder, &Default::default())?;
        let index = builder.finish().map_err(ScanError::Build)?.0;
        Ok(Scanned { index, files: report.files_of, permissions: report.permissions })
    })
}

impl Follower {
    /// Continues from the saved file if it can, and otherwise scans the drive. Either way,
    /// `catch_up` must be called to get what changed since.
    pub fn start(drive: &Path, saved: &Path, scan: Scan) -> Result<(Self, Start), FollowError> {
        let journal = Journal::open(drive)?;
        let start = match Live::load(saved) {
            Ok((live, note)) => match read_note(&note) {
                Some((position, open, permissions)) if journal.reaches(position)? => {
                    let contents = Contents { live, permissions, version: 0 };
                    let follower = Self::new(journal, drive, scan, contents, position, open);
                    return Ok((follower, Start::Resumed));
                }
                Some(_) => Start::TooOld,
                None => Start::Unreadable(LoadError::Damaged),
            },
            Err(LoadError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Start::First,
            Err(error) => Start::Unreadable(error),
        };
        let (contents, position, open) = scan_drive(&journal, drive, &scan)?;
        Ok((Self::new(journal, drive, scan, contents, position, open), start))
    }

    fn new(
        journal: Journal,
        drive: &Path,
        scan: Scan,
        contents: Contents,
        position: Position,
        open: OpenFiles,
    ) -> Self {
        Self {
            journal,
            drive: drive.to_path_buf(),
            scan,
            contents: Arc::new(RwLock::new(contents)),
            position,
            recent: VecDeque::new(),
            deleted: HashSet::new(),
            open,
            // They may have been written to while nobody was following.
            open_checked: Instant::now().checked_sub(OPEN_FILES).unwrap_or_else(Instant::now),
            stats: Stats::default(),
        }
    }

    /// For searching from other threads. It is only locked for changes for a few milliseconds.
    pub fn contents(&self) -> &Arc<RwLock<Contents>> {
        &self.contents
    }

    pub fn read(&self) -> RwLockReadGuard<'_, Contents> {
        self.contents.read().expect("an update stopped halfway")
    }

    fn write(&self) -> RwLockWriteGuard<'_, Contents> {
        self.contents.write().expect("an update stopped halfway")
    }

    /// Asks Windows for the number of a folder's permissions right now. `None` if the folder is gone.
    pub fn permissions_now(&self, folder: u64) -> io::Result<Option<u32>> {
        self.journal.permissions_of(folder)
    }

    pub fn position(&self) -> Position {
        self.position
    }

    pub fn open_files(&self) -> usize {
        self.open.len()
    }

    /// Goes to another place in the journal. Going back is harmless; anything else loses changes.
    pub fn go_to(&mut self, position: Position) {
        self.position = position;
    }

    /// Applies everything up to the current end of the journal. Call this about once a second.
    ///
    /// Scans the drive again if the journal no longer has all changes. After an error, the index is
    /// usable but out of date, and the next call tries again.
    pub fn catch_up(&mut self) -> Result<(), FollowError> {
        let start = Instant::now();
        let mut result = self.read_journal();
        if let Err(FollowError::Journal(JournalError::Lost)) = result {
            result = self.scan_again().and_then(|()| self.read_journal());
        }
        self.stats.time += start.elapsed();
        result
    }

    fn scan_again(&mut self) -> Result<(), FollowError> {
        let (mut contents, position, open) = scan_drive(&self.journal, &self.drive, &self.scan)?;
        (self.position, self.open) = (position, open);
        let mut old = self.write();
        contents.version = old.version + 1;
        *old = contents;
        drop(old);
        self.recent.clear();
        self.stats.rescans += 1;
        Ok(())
    }

    fn read_journal(&mut self) -> Result<(), FollowError> {
        // Other programs keep adding to it, so don't chase the end forever.
        let end = self.journal.end()?;
        if end.journal != self.position.journal || end.at < self.position.at {
            return Err(JournalError::Lost.into());
        }
        // All of it first, to know what was deleted later. The journal is small enough for that.
        let mut position = self.position;
        let mut batches = Vec::new();
        while position.at < end.at {
            let start = position;
            let mut touched = Vec::new();
            while position.at < end.at && touched.len() < BATCH {
                touched.extend(self.journal.read(&mut position)?);
            }
            self.deleted.extend(touched.iter().filter(|touched| touched.is_deleted()).map(|touched| touched.file));
            batches.push((start, touched, position));
        }
        for (start, touched, position) in batches {
            // The position only moves once the changes are in the index, so an error loses nothing.
            self.apply(&touched)?;
            self.open.note(&touched);
            self.recent.push_back((Instant::now(), start, touched));
            self.position = position;
        }
        while self.recent.front().is_some_and(|(when, ..)| when.elapsed() >= SECOND_LOOK) {
            let Some((when, start, touched)) = self.recent.pop_front() else { break };
            if let Err(error) = self.apply(&touched) {
                self.recent.push_front((when, start, touched));
                return Err(error);
            }
        }
        if self.recent.is_empty() {
            self.deleted = HashSet::new();
        }
        if self.open_checked.elapsed() >= OPEN_FILES {
            let start = Instant::now();
            self.apply(&self.open.list())?;
            self.open_checked = Instant::now();
            self.stats.open_time = start.elapsed();
        }
        Ok(())
    }

    fn apply(&mut self, touched: &[Touched]) -> Result<(), FollowError> {
        // Only this follower ever writes, so reading during slow lookups blocks nobody.
        let contents = self.read();
        let updates = self.journal.look_up(touched, &self.deleted, |folder| contents.live.folder_date(folder))?;
        drop(contents);
        // Names and permissions change together, so that no search sees one without the other.
        self.write().apply(&updates)?;
        self.stats.records += touched.len();
        self.stats.looked_up += updates.changes.len();
        self.stats.unclear += updates.unclear.len();
        let waiting = self.read().live.waiting();
        self.stats.waiting = self.stats.waiting.max(waiting);
        Ok(())
    }

    /// Saves the index and its place in the journal. The file holds the name of everything on the
    /// drive, so other users must not be able to read it. Searching goes on meanwhile.
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        let mut contents = self.write();
        let shape = contents.live.shape();
        contents.live.compact();
        contents.version += u64::from(contents.live.shape() != shape);
        drop(contents);
        let contents = self.read();
        let note = write_note(self.oldest(), &self.open, &contents.permissions);
        contents.live.save(path, &note)
    }

    /// Changes before this have had their second look too, so a restart can begin here.
    fn oldest(&self) -> Position {
        self.recent.front().map_or(self.position, |&(_, position, _)| position)
    }
}

fn scan_drive(journal: &Journal, drive: &Path, scan: &Scan) -> Result<(Contents, Position, OpenFiles), FollowError> {
    let position = journal.since(BEFORE_SCAN)?;
    let open = journal.open_files(position)?;
    let Scanned { index, files, permissions: found } = scan(drive)?;
    let mut permissions: HashMap<_, _> = found.into_iter().map(|(id, number)| (files[id as usize], number)).collect();
    for id in (0..index.len() as u32).filter(|&id| index.is_dir(id)) {
        let folder = files[id as usize];
        if !permissions.contains_key(&folder)
            && let Some(number) = journal.permissions_of(folder).map_err(JournalError::Io)?
        {
            permissions.insert(folder, number);
        }
    }
    Ok((Contents { live: Live::new(index, files, &[]), permissions, version: 0 }, position, open))
}

const NOTE_VERSION: u64 = 1;

/// Position, version, number of open files, the open files, then each folder with its permissions. All of
/// them take 8 bytes.
fn write_note(position: Position, open: &OpenFiles, permissions: &HashMap<u64, u32>) -> Vec<u8> {
    let open = open.list();
    let start = [position.journal, position.at as u64, NOTE_VERSION, open.len() as u64];
    let folders = permissions.iter().flat_map(|(&folder, &number)| [folder, u64::from(number)]);
    start.into_iter().chain(open.iter().map(|open| open.file)).chain(folders).flat_map(u64::to_le_bytes).collect()
}

fn read_note(note: &[u8]) -> Option<(Position, OpenFiles, HashMap<u64, u32>)> {
    let (numbers, []) = note.as_chunks::<8>() else { return None };
    let numbers: Vec<_> = numbers.iter().map(|&bytes| u64::from_le_bytes(bytes)).collect();
    let [journal, at, NOTE_VERSION, open, rest @ ..] = &numbers[..] else { return None };
    let (open, folders) = rest.split_at_checked(usize::try_from(*open).ok()?)?;
    let (folders, []) = folders.as_chunks::<2>() else { return None };
    let folders = folders.iter().map(|&[folder, number]| Some((folder, u32::try_from(number).ok()?)));
    let position = Position { journal: *journal, at: *at as i64 };
    Some((position, open.iter().copied().collect(), folders.collect::<Option<_>>()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes() {
        let position = Position { journal: 7, at: 1 << 40 };
        let open: OpenFiles = [9, 8].into_iter().collect();
        let permissions = HashMap::from([(5, 0), (77, 300)]);
        let note = write_note(position, &open, &permissions);
        let (again, files, folders) = read_note(&note).unwrap();
        assert_eq!((again, files.len(), folders), (position, 2, permissions));
        for length in [0, 8, 24, 32, 40, 56, 79] {
            assert!(read_note(&note[..length]).is_none(), "{length}");
        }
    }
}
