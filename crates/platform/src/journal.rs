//! Follows changes on an NTFS drive through its change journal.
//!
//! The journal says which files changed, but not their size, and by the time it is read a file may
//! have changed again. So each file is looked up in the file table, and what it is like now goes
//! to the index. Nothing is opened, and nothing on the drive is changed, except by `make_journal`.
//!
//! On the Windows drive this needs administrator rights. As with the table, Windows does not check
//! what the user may see.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use std::{fmt, io};

use ggb_core::{Change, Name};
use windows_sys::Win32::Foundation::{
    ERROR_JOURNAL_DELETE_IN_PROGRESS, ERROR_JOURNAL_ENTRY_DELETED, ERROR_JOURNAL_NOT_ACTIVE,
};
use windows_sys::Win32::Storage::FileSystem::FILE_TRAVERSE;
use windows_sys::Win32::System::Ioctl::{
    FSCTL_CREATE_USN_JOURNAL, FSCTL_GET_NTFS_FILE_RECORD, FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_USN_JOURNAL,
    USN_REASON_BASIC_INFO_CHANGE, USN_REASON_CLOSE, USN_REASON_FILE_CREATE, USN_REASON_FILE_DELETE,
    USN_REASON_HARD_LINK_CHANGE, USN_REASON_RENAME_NEW_NAME, USN_REASON_RENAME_OLD_NAME,
};

use crate::device::ask;
use crate::ntfs::{FIRST_USER_RECORD, ROOT, ROOT_FILE, drive_letter, push_wtf8, unix_seconds};
use crate::record::{Details, Found, look_up, number, restore_sector_ends};

/// These also change the date of the folder, which the journal doesn't mention.
const CHANGES_FOLDER: u32 = USN_REASON_FILE_CREATE
    | USN_REASON_FILE_DELETE
    | USN_REASON_HARD_LINK_CHANGE
    | USN_REASON_RENAME_NEW_NAME
    | USN_REASON_RENAME_OLD_NAME;

/// A place in one drive's journal. Everything before it has been read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    /// A drive gets a new journal, with a new number, if the old one is deleted.
    pub journal: u64,
    pub at: i64,
}

/// Says that something about a file changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Touched {
    pub file: u64,
    /// The folder it is in, or was in.
    pub folder: u64,
    pub reasons: u32,
    /// Seconds since 1970, UTC.
    pub when: i64,
}

impl FromIterator<u64> for OpenFiles {
    fn from_iter<T: IntoIterator<Item = u64>>(files: T) -> Self {
        Self { files: files.into_iter().collect() }
    }
}

/// What changed files are like now, for `Live::apply`.
#[derive(Debug, Default)]
pub struct Updates {
    pub changes: Vec<Change>,
    /// Folders that were looked up, and the number of their permissions, as in `Report`.
    pub permissions: Vec<(u64, u32)>,
    /// Files that couldn't be understood. What the index says about them may be out of date.
    pub unclear: Vec<u64>,
}

impl Touched {
    /// Whether the file is gone for good. A new one can get its number, but not the whole reference.
    pub fn is_deleted(&self) -> bool {
        self.is_closed() && self.reasons & USN_REASON_FILE_DELETE != 0
    }

    /// Whether the last program that had the file open has closed it.
    pub fn is_closed(&self) -> bool {
        self.reasons & USN_REASON_CLOSE != 0
    }
}

/// Files that programs still have open after changing them.
///
/// Windows reports the first write to an open file, then nothing until it is closed. Databases and
/// logs can stay open for days, so these have to be looked up again now and then.
#[derive(Debug, Default)]
pub struct OpenFiles {
    files: HashSet<u64>,
}

impl OpenFiles {
    pub fn note(&mut self, touched: &[Touched]) {
        for touched in touched {
            if touched.is_closed() {
                self.files.remove(&touched.file);
            } else {
                self.files.insert(touched.file);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// For `Journal::look_up`.
    pub fn list(&self) -> Vec<Touched> {
        self.files.iter().map(|&file| Touched { file, folder: 0, reasons: 0, when: 0 }).collect()
    }
}

#[derive(Debug)]
pub enum JournalError {
    /// The drive has no journal. Making one changes the drive, so that only happens in `make_journal`.
    None,
    /// Changes after this position are lost, so the drive has to be scanned again.
    Lost,
    Io(io::Error),
}

impl fmt::Display for JournalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("this drive has no change journal"),
            Self::Lost => f.write_str("the change journal no longer goes back far enough"),
            Self::Io(error) => write!(f, "can't read the change journal: {error}"),
        }
    }
}

impl std::error::Error for JournalError {}

impl From<io::Error> for JournalError {
    fn from(error: io::Error) -> Self {
        match error.raw_os_error().map(|code| code as u32) {
            Some(ERROR_JOURNAL_NOT_ACTIVE | ERROR_JOURNAL_DELETE_IN_PROGRESS) => Self::None,
            Some(ERROR_JOURNAL_ENTRY_DELETED) => Self::Lost,
            _ => Self::Io(error),
        }
    }
}

pub struct Journal {
    volume: File,
    /// The drive's name in the index, such as `C:`.
    drive: Vec<u8>,
}

/// Has Windows keep a journal from now on, as it does by itself on most drives. This stays, also after a restart.
///
/// Only for a drive without one: an existing one would get this size. Needs an administrator.
pub fn make_journal(root: &Path) -> io::Result<()> {
    let letter = drive_letter(&fs::canonicalize(root)?)?;
    let volume = OpenOptions::new().read(true).write(true).open(format!(r"\\.\{letter}:"))?;
    // What Windows itself chooses.
    let mut wanted = Vec::with_capacity(16);
    // CREATE_USN_JOURNAL_DATA: the most it may take, and how much is added at a time.
    wanted.extend((32u64 << 20).to_le_bytes());
    wanted.extend((8u64 << 20).to_le_bytes());
    ask(&volume, FSCTL_CREATE_USN_JOURNAL, &wanted, &mut []).map(|_| ())
}

/// The journal as it is right now.
struct State {
    id: u64,
    first: i64,
    next: i64,
}

impl Journal {
    /// `root` must be the top folder of an NTFS drive.
    pub fn open(root: &Path) -> Result<Self, JournalError> {
        let letter = drive_letter(&fs::canonicalize(root)?)?;
        // The least that Windows accepts for these requests.
        let volume = OpenOptions::new().access_mode(FILE_TRAVERSE).open(format!(r"\\.\{letter}:"))?;
        let journal = Self { volume, drive: format!("{letter}:").into_bytes() };
        journal.state()?;
        Ok(journal)
    }

    /// The end of the journal, to follow what happens from now on.
    pub fn end(&self) -> Result<Position, JournalError> {
        let state = self.state()?;
        Ok(Position { journal: state.id, at: state.next })
    }

    /// Whether everything after this position can still be read.
    pub fn reaches(&self, position: Position) -> Result<bool, JournalError> {
        let state = self.state()?;
        Ok(state.id == position.journal && (state.first..=state.next).contains(&position.at))
    }

    /// Where the changes of the last while begin, or the start of the journal if that is later.
    ///
    /// To index a drive, take this position, scan, and then read on from here. The scan reads the
    /// disk, which doesn't have the latest changes yet, so the end would be too late.
    pub fn since(&self, ago: Duration) -> Result<Position, JournalError> {
        let state = self.state()?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let from = now.saturating_sub(ago).as_secs() as i64;
        let mut position = Position { journal: state.id, at: state.first };
        while position.at < state.next {
            let start = position;
            let touched = self.read(&mut position)?;
            if touched.is_empty() || touched.iter().any(|touched| touched.when >= from) {
                return Ok(start);
            }
        }
        Ok(position)
    }

    /// Files that were changed before `end` and not closed since, as far back as the journal goes.
    pub fn open_files(&self, end: Position) -> Result<OpenFiles, JournalError> {
        let mut position = Position { journal: end.journal, at: self.state()?.first };
        let mut open = OpenFiles::default();
        while position.at < end.at {
            let touched = self.read(&mut position)?;
            if touched.is_empty() {
                break;
            }
            open.note(&touched);
        }
        Ok(open)
    }

    /// Reads the next changes and moves the position past them. Returns none at the end.
    pub fn read(&self, position: &mut Position) -> Result<Vec<Touched>, JournalError> {
        if !self.reaches(*position)? {
            return Err(JournalError::Lost);
        }
        // READ_USN_JOURNAL_DATA_V0: start, reasons, only when closed, how long and for how much to wait, journal.
        // This version makes Windows send version 2 records, which have 64-bit file numbers.
        let mut input = Vec::with_capacity(40);
        input.extend(position.at.to_le_bytes());
        input.extend(u32::MAX.to_le_bytes());
        input.extend([0; 20]);
        input.extend(position.journal.to_le_bytes());
        let mut output = vec![0; 1 << 16];
        let filled = ask(&self.volume, FSCTL_READ_USN_JOURNAL, &input, &mut output)?;
        let (next, touched) = parse(&output[..filled]).ok_or_else(damaged)?;
        position.at = next;
        Ok(touched)
    }

    /// Finds out what the files are like now. `known` gives the date that the index has for
    /// a folder, or `None` if it doesn't have it.
    ///
    /// Do this again for the same files about a second later: Windows writes to the journal before it has
    /// finished updating the file's record.
    ///
    /// Files in `deleted` are known to be gone. For a free number Windows goes back to the last one in use,
    /// which takes long after very many files were deleted.
    ///
    /// Folders that it doesn't have are looked up too, so that nothing waits for them.
    pub fn look_up(
        &self,
        touched: &[Touched],
        deleted: &HashSet<u64>,
        known: impl Fn(u64) -> Option<i64>,
    ) -> Result<Updates, JournalError> {
        let mut table = Table { journal: self, known: &known, found: HashMap::new(), places: HashMap::new() };
        let mut files = Vec::new();
        // When the contents of each folder last changed.
        let mut dates = HashMap::<u64, i64>::new();
        // Folders whose date someone set, as programs do that unpack archives.
        let mut date_set = HashSet::new();
        for touched in touched {
            files.push(touched.file);
            if touched.reasons & CHANGES_FOLDER != 0 {
                files.push(touched.folder);
            }
            if touched.reasons & USN_REASON_BASIC_INFO_CHANGE != 0 {
                // Someone set the date, so earlier changes no longer count.
                dates.remove(&whole_reference(touched.file));
                date_set.insert(whole_reference(touched.file));
            }
            if is_first_word(touched.reasons) {
                let date = dates.entry(whole_reference(touched.folder)).or_insert(touched.when);
                *date = touched.when.max(*date);
            }
        }
        let mut updates = Updates::default();
        let mut done = HashSet::new();
        // Folders are added to the list as they turn out to be missing.
        while let Some(file) = files.pop().map(whole_reference) {
            if is_system(file) || !done.insert(file) {
                continue;
            }
            if deleted.contains(&file) {
                table.found.insert(file, Found::Gone);
            }
            table.fetch(file)?;
            let details = match &table.found[&file] {
                Found::File(details) => details,
                Found::Gone => {
                    updates.changes.push(Change {
                        file,
                        names: Vec::new(),
                        size: 0,
                        used: 0,
                        modified: 0,
                        is_dir: false,
                    });
                    continue;
                }
                Found::Unclear => {
                    updates.unclear.push(file);
                    continue;
                }
            };
            if details.is_dir {
                updates.permissions.push((file, details.permissions));
            }
            let (size, used, is_dir) = (details.size, details.used, details.is_dir);
            let mut modified = details.modified;
            if is_dir {
                // A folder's record can keep an old date until something opens the folder, and can even
                // fall back to one. So the date only goes back if someone set it.
                let seen = known(file).filter(|_| !date_set.contains(&file));
                modified = dates.get(&file).copied().into_iter().chain(seen).fold(modified, i64::max);
            }
            let mut names = Vec::new();
            if file == ROOT_FILE {
                names.push(Name { folder: None, name: self.drive.clone() });
            } else {
                for (folder, name) in details.names.clone() {
                    let folder = whole_reference(folder);
                    if table.has_place(folder)? {
                        let mut bytes = Vec::with_capacity(name.len());
                        push_wtf8(name.into_iter(), &mut bytes);
                        names.push(Name { folder: Some(folder), name: bytes });
                        if known(folder).is_none() {
                            files.push(folder);
                        }
                    }
                }
            }
            updates.changes.push(Change { file, names, size, used, modified, is_dir });
        }
        Ok(updates)
    }

    /// The number NTFS gives to a folder's permissions, or 0 if it has none. `None` if the folder is gone.
    pub fn permissions_of(&self, folder: u64) -> io::Result<Option<u32>> {
        match look_up(folder, &mut |number| self.record(number))? {
            Found::File(details) if details.is_dir => Ok(Some(details.permissions)),
            _ => Ok(None),
        }
    }

    fn state(&self) -> Result<State, JournalError> {
        let mut output = [0; 80];
        let filled = ask(&self.volume, FSCTL_QUERY_USN_JOURNAL, &[], &mut output)?;
        let at = |i: usize| output[..filled].as_chunks::<8>().0.get(i).copied().ok_or_else(damaged);
        Ok(State {
            id: u64::from_le_bytes(at(0)?),
            first: i64::from_le_bytes(at(1)?),
            next: i64::from_le_bytes(at(2)?),
        })
    }

    /// The record in use at this number.
    fn record(&self, wanted: u64) -> io::Result<Option<Vec<u8>>> {
        // The largest record NTFS uses is 4 KiB. Its number and length come first.
        let mut output = vec![0; 12 + 4096];
        let filled = ask(&self.volume, FSCTL_GET_NTFS_FILE_RECORD, &wanted.to_le_bytes(), &mut output)?;
        let (Some(found), Some(_)) = (output[..filled].first_chunk::<8>(), output.get(12..filled)) else {
            return Err(damaged());
        };
        // For a number that isn't in use, Windows sends the closest one before it that is.
        if number(u64::from_le_bytes(*found)) != wanted {
            return Ok(None);
        }
        let mut record = output[12..filled].to_vec();
        restore_sector_ends(&mut record);
        Ok(Some(record))
    }
}

/// Files looked up for one batch. Each is read once, so that the answers fit together.
struct Table<'a> {
    journal: &'a Journal,
    known: &'a dyn Fn(u64) -> Option<i64>,
    found: HashMap<u64, Found>,
    places: HashMap<u64, bool>,
}

impl Table<'_> {
    fn fetch(&mut self, file: u64) -> io::Result<()> {
        if !self.found.contains_key(&file) {
            let found = look_up(file, &mut |number| self.journal.record(number))?;
            self.found.insert(file, found);
        }
        Ok(())
    }

    /// Whether going up from this folder ends at the top of the drive. It doesn't for folders that
    /// are gone, or in NTFS's own hidden folder, where deleted files go while still open.
    fn has_place(&mut self, folder: u64) -> io::Result<bool> {
        let mut chain = Vec::new();
        let mut at = folder;
        let answer = loop {
            if at == ROOT_FILE || (self.known)(at).is_some() {
                break true;
            }
            if let Some(&answer) = self.places.get(&at) {
                break answer;
            }
            // Folders read at different moments can seem to contain each other.
            if is_system(at) || chain.contains(&at) {
                break false;
            }
            self.fetch(at)?;
            let Found::File(Details { is_dir: true, names, .. }) = &self.found[&at] else { break false };
            let Some(name) = names.first() else { break false };
            chain.push(at);
            at = whole_reference(name.0);
        };
        self.places.extend(chain.into_iter().map(|folder| (folder, answer)));
        Ok(answer)
    }
}

/// Whether this is when a folder's contents changed. Windows repeats the reasons in later records
/// until the file is closed, which can be much later.
fn is_first_word(reasons: u32) -> bool {
    // These come only once, when the file is closed.
    let deleted = reasons & (USN_REASON_FILE_DELETE | USN_REASON_HARD_LINK_CHANGE) != 0;
    let created = reasons & USN_REASON_FILE_CREATE != 0;
    deleted
        || reasons & CHANGES_FOLDER != 0
            && reasons & USN_REASON_CLOSE == 0
            && (!created || reasons == USN_REASON_FILE_CREATE)
}

/// The top folder is the only one of NTFS's own files that is indexed.
fn is_system(file: u64) -> bool {
    number(file) < FIRST_USER_RECORD && file != ROOT_FILE
}

/// Some references to the top folder leave out its sequence.
fn whole_reference(file: u64) -> u64 {
    if number(file) == ROOT { ROOT_FILE } else { file }
}

fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Windows sent something unexpected")
}

/// Reads the next position and a series of USN_RECORD_V2.
fn parse(bytes: &[u8]) -> Option<(i64, Vec<Touched>)> {
    let u64_at = |record: &[u8], at: usize| Some(u64::from_le_bytes(record.get(at..at + 8)?.try_into().ok()?));
    let u32_at = |record: &[u8], at: usize| Some(u32::from_le_bytes(record.get(at..at + 4)?.try_into().ok()?));
    let next = u64_at(bytes, 0)? as i64;
    let mut rest = &bytes[8..];
    let mut touched = Vec::new();
    while !rest.is_empty() {
        let (record, after) = rest.split_at_checked(u32_at(rest, 0)? as usize)?;
        // An unknown version would put everything elsewhere.
        if record.len() < 60 || record[4..6] != [2, 0] {
            return None;
        }
        touched.push(Touched {
            file: u64_at(record, 8)?,
            folder: u64_at(record, 16)?,
            reasons: u32_at(record, 40)?,
            when: unix_seconds(u64_at(record, 32)?),
        });
        rest = after;
    }
    Some((next, touched))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_left_open() {
        let touched = |file, reasons| Touched { file, folder: 5, reasons, when: 0 };
        let mut open = OpenFiles::default();
        open.note(&[touched(1, 2), touched(2, 2), touched(1, 2 | USN_REASON_CLOSE), touched(3, 1)]);
        open.note(&[touched(3, 1 | USN_REASON_CLOSE), touched(1, 4)]);
        let mut files: Vec<_> = open.list().iter().map(|touched| touched.file).collect();
        files.sort();
        assert_eq!(files, [1, 2]);
    }

    #[test]
    fn when_a_folder_changed() {
        let (create, extend, close) = (USN_REASON_FILE_CREATE, 2, USN_REASON_CLOSE);
        let (delete, renamed) = (USN_REASON_FILE_DELETE, USN_REASON_RENAME_NEW_NAME);
        for (reasons, first) in [
            (create, true),
            (create | extend, false),
            (create | extend | close, false),
            (renamed, true),
            (renamed | close, false),
            (delete | close, true),
            (USN_REASON_HARD_LINK_CHANGE | close, true),
            (extend, false),
        ] {
            assert_eq!(is_first_word(reasons), first, "{reasons:x}");
        }
    }

    #[test]
    fn reads_records() {
        let mut bytes = 777u64.to_le_bytes().to_vec();
        for file in [50u64, 51] {
            let mut record = vec![0; 72];
            record[0] = 72;
            record[4] = 2;
            record[8..16].copy_from_slice(&file.to_le_bytes());
            record[16] = 5;
            record[32..40].copy_from_slice(&(11_644_473_601u64 * 10_000_000).to_le_bytes());
            record[41] = 1;
            bytes.extend(record);
        }
        let expected = |file| Touched { file, folder: 5, reasons: USN_REASON_FILE_CREATE, when: 1 };
        assert_eq!(parse(&bytes), Some((777, vec![expected(50), expected(51)])));
        assert_eq!(parse(&bytes[..8]), Some((777, vec![])));
        for at in 0..bytes.len() {
            parse(&bytes[..at]);
            let mut bad = bytes.clone();
            bad[at] = 0xFF;
            parse(&bad);
        }
        bytes[8 + 4] = 3;
        assert_eq!(parse(&bytes), None);
        bytes[8] = 0;
        assert_eq!(parse(&bytes), None);
    }
}
