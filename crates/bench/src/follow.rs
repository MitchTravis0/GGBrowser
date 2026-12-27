//! Changes real files in a new folder, follows them through the change journal, and compares the
//! index with the files.

use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsString;
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, Write};
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ggb_core::{Entry, Index, IndexBuilder, Live};
use ggb_platform::{FollowError, Journal, JournalError, Position, Scan, ScanError, Scanned, Scanner, Walker};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_WRITE_ATTRIBUTES,
    GetFileInformationByHandle,
};

use crate::generate::Generator;
use crate::rng::Rng;

type Outcome<T = ()> = Result<T, Box<dyn Error>>;

/// Indexes one folder and the folders above it, with file numbers, by opening every file. A stand-in for
/// reading the file table, which needs administrator rights.
pub fn scan_folder(root: &Path) -> Scan {
    let root = root.to_path_buf();
    Box::new(move |_| {
        let scanned = walk_with_numbers(&root).map_err(ScanError::Root)?;
        // A change that the scan missed, so only the journal has it.
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_nanos());
        fs::write(root.join(format!("during scan {now}.txt")), "missed").map_err(ScanError::Root)?;
        let (index, files) = scanned;
        Ok(Scanned { index, files, permissions: Vec::new() })
    })
}

fn walk_with_numbers(root: &Path) -> io::Result<(Index, Vec<u64>)> {
    let mut builder = IndexBuilder::default();
    let mut files = Vec::new();
    let mut add = |path: &Path, parent: Option<u32>| {
        let data = fs::symlink_metadata(path)?;
        let modified = data.modified()?.duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs() as i64);
        let drive = index_path(path);
        let name = path.file_name().map_or(&drive[..2], |name| name.as_encoded_bytes());
        let size = if data.is_dir() { 0 } else { data.len() };
        let id = builder
            .push(Entry { name, parent, size, used: size, modified, is_dir: data.is_dir() })
            .map_err(io::Error::other)?;
        files.push(file_number(path)?);
        io::Result::Ok((id, data.is_dir()))
    };
    let mut above: Vec<_> = root.ancestors().collect();
    above.reverse();
    let mut parent = None;
    for folder in above {
        parent = Some(add(folder, parent)?.0);
    }
    let mut folders = vec![(root.to_path_buf(), parent)];
    while let Some((folder, id)) = folders.pop() {
        for item in fs::read_dir(folder)? {
            let path = item?.path();
            match add(&path, id) {
                Ok((id, true)) => folders.push((path, Some(id))),
                Ok(_) => {}
                // Deleted meanwhile. The journal has it.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok((builder.finish().map_err(io::Error::other)?.0, files))
}

fn file_number(path: &Path) -> io::Result<u64> {
    let mut open = OpenOptions::new();
    let file =
        open.access_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(path)?;
    let mut data = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the handle is open and `data` is writable for the whole call.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut data) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(u64::from(data.nFileIndexHigh) << 32 | u64::from(data.nFileIndexLow))
}

/// Positions in another journal, or that are long gone, must be refused.
pub fn check_positions(drive: &Path) -> Outcome {
    let journal = Journal::open(drive)?;
    let end = journal.end()?;
    for wrong in lost(end) {
        if !matches!(journal.read(&mut wrong.clone()), Err(JournalError::Lost)) {
            return Err(format!("{wrong:?} was accepted").into());
        }
    }
    // Going back in time must land on a place that can be read, all the way to the end.
    let mut back = journal.since(Duration::from_secs(300))?;
    if back.at > end.at {
        return Err("a position five minutes ago is later than now".into());
    }
    while back.at < end.at {
        journal.read(&mut back)?;
    }
    Ok(())
}

/// Places that a drive's journal can't go back to, as after it was deleted, wrapped or rolled back.
pub fn lost(Position { journal, at }: Position) -> [Position; 3] {
    [Position { journal: journal ^ 1, at }, Position { journal, at: 0 }, Position { journal, at: at + (1 << 40) }]
}

/// Where a restart would begin.
pub fn saved_place(saved: &Path) -> Outcome<i64> {
    let (_, note) = Live::load(saved)?;
    Ok(i64::from_le_bytes(note[8..16].try_into()?))
}

/// Changes the place in the journal in a saved index.
pub fn tamper(saved: &Path, position: Position) -> Outcome {
    let (live, mut note) = Live::load(saved)?;
    note[..8].copy_from_slice(&position.journal.to_le_bytes());
    note[8..16].copy_from_slice(&position.at.to_le_bytes());
    Ok(live.save(saved, &note)?)
}

/// Does random things to real files, all inside one folder.
pub struct Files {
    root: PathBuf,
    folders: Vec<PathBuf>,
    files: Vec<PathBuf>,
    names: Generator,
    rng: Rng,
    /// Kept open for a while, as programs do with logs.
    open: Option<File>,
    pub done: usize,
}

impl Files {
    /// `root` must be a new, empty folder.
    pub fn new(root: PathBuf, seed: u64) -> Self {
        let folders = vec![root.clone()];
        Self {
            root,
            folders,
            files: Vec::new(),
            names: Generator::new(1, seed),
            rng: Rng::new(seed),
            open: None,
            done: 0,
        }
    }

    pub fn step(&mut self) -> io::Result<()> {
        match self.act() {
            Ok(()) => self.done += 1,
            // Moving a folder changes the paths of everything inside, and names can collide.
            Err(error) if error.raw_os_error().is_some() => self.refresh()?,
            Err(error) => return Err(error),
        }
        Ok(())
    }

    /// Closes the file that is still open, so that Windows writes down its final size.
    pub fn close(&mut self) {
        self.open = None;
    }

    fn refresh(&mut self) -> io::Result<()> {
        self.folders = vec![self.root.clone()];
        self.files.clear();
        let mut at = 0;
        while at < self.folders.len() {
            for item in fs::read_dir(&self.folders[at])? {
                let item = item?;
                if item.file_type()?.is_dir() { &mut self.folders } else { &mut self.files }.push(item.path());
            }
            at += 1;
        }
        Ok(())
    }

    fn new_path(&mut self, is_dir: bool) -> PathBuf {
        let folder = self.rng.pick(&self.folders).clone();
        let name = match std::str::from_utf8(self.names.next_name(is_dir)) {
            Ok(name) => name.into(),
            // Half a character, which Windows allows.
            Err(_) => OsString::from_wide(&[0x62, 0xD800, 0x30 + self.rng.below(10) as u16]),
        };
        folder.join(name)
    }

    fn act(&mut self) -> io::Result<()> {
        let choice = self.rng.below(100);
        if self.files.is_empty() || choice < 25 {
            let path = self.new_path(false);
            let size = self.rng.skewed(20_000);
            File::create_new(&path)?.write_all(&vec![7; size])?;
            self.files.push(path);
            return Ok(());
        }
        if self.folders.len() < 5 || choice < 33 {
            let path = self.new_path(true);
            fs::create_dir(&path)?;
            self.folders.push(path);
            return Ok(());
        }
        let at = self.rng.below(self.files.len());
        let file = self.files[at].clone();
        match choice {
            33..43 => OpenOptions::new().append(true).open(file)?.write_all(&[1; 3000])?,
            43..46 => OpenOptions::new().write(true).open(file)?.set_len(self.rng.below(9000) as u64)?,
            46..50 => {
                let time = UNIX_EPOCH + Duration::from_secs(1_000_000_000 + self.rng.below(700_000_000) as u64);
                let times = FileTimes::new().set_modified(time);
                if choice < 48 {
                    OpenOptions::new().write(true).open(file)?.set_times(times)?;
                } else {
                    // Unpacking an archive does this to folders.
                    let folder = self.rng.pick(&self.folders[1..]);
                    let mut open = OpenOptions::new();
                    open.access_mode(FILE_WRITE_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
                    open.open(folder)?.set_times(times)?;
                }
            }
            50..52 => {
                let mut open = OpenOptions::new().append(true).open(file)?;
                open.write_all(&[2; 500])?;
                self.open = Some(open);
            }
            // Rename and move. If the name is taken, this replaces that file.
            52..67 => {
                let to = self.new_path(false);
                fs::rename(file, &to)?;
                self.files[at] = to;
            }
            67..73 => {
                let from = self.rng.pick(&self.folders[1..]).clone();
                let to = self.new_path(true);
                fs::rename(from, to)?;
                self.refresh()?;
            }
            73..79 => {
                let to = self.new_path(false);
                fs::hard_link(file, &to)?;
                self.files.push(to);
            }
            // Rarely, or the folders never fill up.
            85..87 if self.rng.one_in(6) => {
                let folder = self.rng.pick(&self.folders[1..]).clone();
                fs::remove_dir_all(folder)?;
                self.refresh()?;
            }
            85..90 => {
                fs::remove_file(file)?;
                self.files.swap_remove(at);
            }
            // The way many programs save: write a new file, then put it in place of the old one.
            79..85 => {
                let new = file.with_file_name("~new.tmp");
                fs::write(&new, vec![3; self.rng.below(5000)])?;
                fs::rename(new, file)?;
            }
            _ => fs::write(file, "short")?,
        }
        Ok(())
    }
}

/// Whether it is a folder, then size and date.
type Facts = (bool, u64, i64);

/// What is really in a folder. Asks each file itself, because folder listings can be out of date.
pub fn on_disk(root: &Path) -> Outcome<BTreeMap<Vec<u8>, Facts>> {
    let mut builder = IndexBuilder::default();
    Walker::default().scan(root, &mut builder, &AtomicBool::new(false))?;
    let index = builder.finish()?.0;
    let mut found = in_index(&index, &index_path(root));
    let mut folders = vec![root.to_path_buf()];
    let mut seen = 1;
    while let Some(folder) = folders.pop() {
        for item in fs::read_dir(folder)? {
            let path = item?.path();
            let data = fs::symlink_metadata(&path)?;
            let modified = data.modified()?;
            let seconds = modified.duration_since(SystemTime::UNIX_EPOCH)?.as_secs() as i64;
            let facts = (data.is_dir(), if data.is_dir() { 0 } else { data.len() }, seconds);
            *found.get_mut(&index_path(&path)).ok_or("the walk missed a file")? = facts;
            seen += 1;
            if data.is_dir() {
                folders.push(path);
            }
        }
    }
    if seen != found.len() { Err("the files changed while they were being compared".into()) } else { Ok(found) }
}

/// Everything the index has at this path or inside it.
pub fn in_index(index: &Index, root: &[u8]) -> BTreeMap<Vec<u8>, Facts> {
    let visible = index.visible(|_| true);
    let inside = |path: &[u8]| path.strip_prefix(root).is_some_and(|rest| rest.first().is_none_or(|&b| b == b'\\'));
    (0..index.len() as u32)
        .filter(|&id| visible.contains(id))
        .map(|id| (index.path(id, b'\\'), (index.is_dir(id), index.size(id), index.modified(id))))
        .filter(|(path, _)| inside(path))
        .collect()
}

/// The path as the index writes it.
pub fn index_path(path: &Path) -> Vec<u8> {
    let bytes = path.as_os_str().as_encoded_bytes();
    bytes.strip_prefix(br"\\?\").unwrap_or(bytes).to_vec()
}

/// The top folder of the drive that `path` is on.
pub fn drive_of(path: &Path) -> PathBuf {
    path.ancestors().last().unwrap_or(path).to_path_buf()
}

/// Whether Windows refused because this isn't an administrator.
pub fn refused(error: &FollowError) -> bool {
    matches!(error, FollowError::Journal(JournalError::Io(error)) if error.kind() == io::ErrorKind::PermissionDenied)
}
