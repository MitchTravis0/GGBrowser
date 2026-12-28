//! Finds files with the same content, following the rules in duplicates.md. Only reads.

use std::collections::{BinaryHeap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

use ggb_core::IndexBuilder;
use ggb_platform::{Scanner, Walker};
use ggb_service::client::Client;
use ggb_service::protocol::{Reply, Request};

use crate::folder::{path_of, seconds};
use crate::rename::name_of;
use crate::search::{RUN_BY, Source};

pub mod guard;
pub mod list;
pub mod places;
pub mod read;

use places::Drive;
use read::{Print, State, Trouble};

/// The largest ones come first, so what is left out frees the least.
const MOST: usize = 1_000_000;
/// How many files a drive without moving parts reads at the same time.
const AT_ONCE: usize = 4;
/// How many names of files that couldn't be compared are kept.
const MOST_NAMES: usize = 50;

/// What to look for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wish {
    /// Without one, all built-in drives.
    pub place: Option<PathBuf>,
    pub smallest: u64,
    /// Also in folders of the system and of programs.
    pub with_system: bool,
}

/// One of several files with the same content.
#[derive(Clone, Debug)]
pub struct Twin {
    pub path: PathBuf,
    pub state: State,
    /// In seconds since 1970.
    pub modified: Option<i64>,
    /// In a folder of the system or a program.
    pub is_system: bool,
    pub is_on_removable: bool,
}

impl Twin {
    /// Whether deleting it can be offered at all, and whether it can be the one that stays.
    pub fn may_go(&self) -> bool {
        // Without a number, nobody can say whether it is another file or the same once more.
        !self.is_system && self.state.who.id.is_some()
    }

    fn drive(&self) -> Option<u64> {
        self.state.who.id.map(|(drive, _)| drive)
    }
}

/// Files with the same content. At least two.
#[derive(Clone, Debug)]
pub struct Group {
    pub size: u64,
    pub print: Print,
    pub files: Vec<Twin>,
    /// Copies may share their space already.
    pub shares: bool,
}

impl Group {
    /// How many bytes are more than needed. Names of programs' copies don't count, because they have to stay.
    pub fn gain(&self) -> u64 {
        let many = self.files.iter().filter(|file| file.may_go()).count() as u64;
        self.size * many.saturating_sub(1)
    }

    pub fn is_on_several_drives(&self) -> bool {
        self.files.iter().any(|file| file.drive() != self.files[0].drive())
    }
}

/// What wasn't compared.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub unreadable: u64,
    pub cloud: u64,
    pub changed: u64,
    /// In folders of the system and of programs.
    pub system: u64,
    /// More files than this can handle.
    pub too_many: u64,
    pub missing_drives: u8,
    /// Why some couldn't be read, one line each.
    pub names: Vec<String>,
}

/// How far it is.
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct Progress {
    /// Files that have another of the same size, and how many of them are done.
    pub files: u64,
    pub done: u64,
    /// Bytes that were read.
    pub read: u64,
    pub skipped: Skipped,
    /// `false` while it still collects the files.
    pub is_comparing: bool,
    pub is_finished: bool,
    pub is_stopped: bool,
    /// Why there is nothing.
    pub problem: Option<String>,
}

/// What was read before, for as long as the program runs. Only counts while the file is unchanged.
pub type Known = Arc<Mutex<HashMap<(u64, u128), (State, Print)>>>;

#[derive(Default)]
struct Shared {
    stop: AtomicBool,
    read: AtomicU64,
    progress: Mutex<Progress>,
    /// Found, but not taken yet.
    found: Mutex<Vec<Group>>,
}

/// A search that runs on its own threads. It stops when this is dropped.
pub struct Finder(Arc<Shared>);

impl Drop for Finder {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Finder {
    /// `ready` is called on other threads when there is something new.
    pub fn start(wish: Wish, source: Source, known: Known, ready: impl Fn() + Send + Sync + 'static) -> Self {
        let shared: Arc<Shared> = Arc::default();
        let this = Self(shared.clone());
        std::thread::spawn(move || {
            let work = std::panic::AssertUnwindSafe(|| run(&wish, source, &known, &shared, &ready));
            let result = std::panic::catch_unwind(work)
                .unwrap_or_else(|_| Err("This app made a mistake. What was found until then is right.".into()));
            let mut progress = shared.progress();
            progress.is_stopped = shared.stop.load(Ordering::Relaxed);
            progress.problem = result.err();
            progress.is_finished = true;
            drop(progress);
            ready();
        });
        this
    }

    /// Keeps what was found.
    pub fn stop(&self) {
        self.0.stop.store(true, Ordering::Relaxed);
    }

    pub fn progress(&self) -> Progress {
        Progress { read: self.0.read.load(Ordering::Relaxed), ..self.0.progress().clone() }
    }

    /// What was found since the last call.
    pub fn take(&self) -> Vec<Group> {
        std::mem::take(&mut self.0.found.lock().expect("nothing can fail while it is locked"))
    }
}

impl Shared {
    fn progress(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().expect("nothing can fail while it is locked")
    }

    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    fn skip(&self, path: &Path, why: Trouble) {
        let skipped = &mut self.progress().skipped;
        match why {
            Trouble::Cloud => skipped.cloud += 1,
            Trouble::Changed => skipped.changed += 1,
            Trouble::Unreadable(problem) => {
                skipped.unreadable += 1;
                if skipped.names.len() < MOST_NAMES {
                    skipped.names.push(problem.explain(&name_of(path), "").replace("changed", "read"));
                }
            }
            Trouble::Stopped => {}
        }
    }
}

/// Size and path of each file that has another of the same size, the largest first.
fn collect(wish: &Wish, source: Source, shared: &Shared) -> Result<Vec<(u64, PathBuf)>, String> {
    let mut found = Vec::new();
    // On Linux, a folder is often reached through a link, but the service only knows its real path.
    let place = match &wish.place {
        Some(place) if cfg!(windows) => Some(place.clone()),
        Some(place) => Some(std::fs::canonicalize(place).map_err(|error| format!("Can't read this folder: {error}"))?),
        None => None,
    };
    let result = match source {
        Source::Service(pipe) => ask(&pipe, place.as_deref(), wish.smallest, &mut found, shared),
        Source::File(_) => Err(io::ErrorKind::Unsupported.into()),
    };
    if let Err(error) = result {
        let Some(place) = place else {
            return Err(match error.kind() {
                io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset => {
                    "Fast search has to be updated for this. In a single folder it works without.".into()
                }
                _ => "On all drives, this needs fast search. In a single folder it works without.".into(),
            });
        };
        found.clear();
        *shared.progress() = Progress::default();
        walk(&place, wish.smallest, &mut found, shared)?;
    }
    Ok(found)
}

fn ask(
    pipe: &str,
    place: Option<&Path>,
    smallest: u64,
    found: &mut Vec<(u64, PathBuf)>,
    shared: &Shared,
) -> io::Result<()> {
    let place = place.map(|place| place.as_os_str().as_encoded_bytes().to_vec()).unwrap_or_default();
    let mut client = Client::connect(pipe, RUN_BY)?;
    let mut largest = u64::MAX;
    while !shared.is_stopped() {
        let Reply::Twins(twins) = client.ask(&Request::Twins { place: place.clone(), smallest, largest })? else {
            return Err(io::ErrorKind::InvalidData.into());
        };
        let mut progress = shared.progress();
        progress.skipped.too_many += twins.left_out;
        progress.skipped.missing_drives = twins.missing_drives;
        if twins.missing_drives > 0 && twins.items.is_empty() && !place.is_empty() {
            // It is still reading this drive. The app can do the same for one folder.
            return Err(io::ErrorKind::WouldBlock.into());
        }
        drop(progress);
        found.extend(twins.items.into_iter().map(|item| (item.size, path_of(&item.path))));
        // Each answer must get further, whatever the other side says.
        if twins.next == 0 || twins.next >= largest || found.len() >= MOST {
            break;
        }
        largest = twins.next;
    }
    Ok(())
}

fn walk(place: &Path, smallest: u64, found: &mut Vec<(u64, PathBuf)>, shared: &Shared) -> Result<(), String> {
    let mut index = IndexBuilder::default();
    let result = Walker::default().scan(place, &mut index, &shared.stop);
    if shared.is_stopped() {
        return Ok(());
    }
    result.map_err(|error| error.to_string())?;
    let (index, _) = index.finish().map_err(|error| error.to_string())?;
    // The first one is the drive, or the folder itself, and everything else is below it.
    let mut all = index.sizes_below(0, None, smallest);
    all.sort_unstable_by(|a, b| b.cmp(a));
    for same in all.chunk_by(|a, b| a.0 == b.0).filter(|same| same.len() > 1) {
        found.extend(same.iter().map(|&(size, id)| (size, path_of(&index.path(id, std::path::MAIN_SEPARATOR as u8)))));
    }
    Ok(())
}

struct File {
    path: PathBuf,
    /// Its place in the list of drives.
    drive: usize,
    is_system: bool,
    /// After it was read.
    result: Option<(State, Print)>,
}

/// Files that may be the same, as far as is known.
struct Set {
    size: u64,
    files: Vec<File>,
    waiting: usize,
    is_whole: bool,
}

/// The next file to read. The order of the fields is what comes first: the largest, and among those what is nearly done.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Job {
    size: u64,
    is_whole: bool,
    set: usize,
    file: usize,
}

/// Who reads what.
struct Board {
    jobs: Vec<BinaryHeap<Job>>,
    sets: Vec<Option<Set>>,
    /// Sets that aren't done.
    open: usize,
}

struct Work<'a> {
    board: Mutex<Board>,
    changed: Condvar,
    drives: &'a [Drive],
    known: &'a Known,
    shared: &'a Shared,
    ready: &'a (dyn Fn() + Sync),
}

fn run(wish: &Wish, source: Source, known: &Known, shared: &Shared, ready: &(dyn Fn() + Sync)) -> Result<(), String> {
    let mut found = collect(wish, source, shared)?;
    let drives = places::drives();
    let mut skipped_system = 0;
    let mut sets = Vec::new();
    let mut files = 0;
    // A size that was only partly sent would be incomplete, but its groups are still right.
    let mut start = 0;
    while start < found.len() {
        let size = found[start].0;
        let end = start + found[start..].iter().take_while(|one| one.0 == size).count();
        let mut set = Set { size, files: Vec::new(), waiting: 0, is_whole: false };
        for (_, path) in &mut found[start..end] {
            let path = std::mem::take(path);
            if places::is_ignored(&path) {
                continue;
            }
            let is_system = places::is_system(&path);
            if is_system && !wish.with_system {
                skipped_system += 1;
                continue;
            }
            let Some(drive) = drives.iter().position(|drive| path.starts_with(&drive.top)) else { continue };
            // From Home, only what is built in.
            if drives[drive].is_network || (wish.place.is_none() && drives[drive].is_removable) {
                continue;
            }
            set.files.push(File { path, drive, is_system, result: None });
        }
        start = end;
        if files >= MOST {
            shared.progress().skipped.too_many += set.files.len() as u64;
        } else if set.files.len() > 1 {
            files += set.files.len();
            sets.push(Some(set));
        }
    }
    drop(found);
    {
        let mut progress = shared.progress();
        progress.skipped.system = skipped_system;
        progress.files = files as u64;
        progress.is_comparing = true;
    }
    ready();

    let mut jobs: Vec<_> = drives.iter().map(|_| BinaryHeap::new()).collect();
    for (at, set) in sets.iter_mut().enumerate() {
        let set = set.as_mut().expect("none is done yet");
        set.waiting = set.files.len();
        for (file, one) in set.files.iter().enumerate() {
            jobs[one.drive].push(Job { size: set.size, is_whole: false, set: at, file });
        }
    }
    let readers: Vec<_> = (0..drives.len())
        .filter(|&at| !jobs[at].is_empty())
        .flat_map(|at| std::iter::repeat_n(at, if drives[at].is_fast { AT_ONCE } else { 1 }))
        .collect();
    let board = Mutex::new(Board { jobs, open: sets.len(), sets });
    let work = Work { board, changed: Condvar::new(), drives: &drives, known, shared, ready };
    let work = &work;
    std::thread::scope(|scope| {
        for drive in readers {
            scope.spawn(move || {
                // Otherwise the others would wait forever for what this one had.
                let _close = Close(work);
                work.read_all(drive);
            });
        }
    });
    Ok(())
}

/// Ends the work of all if one of them breaks.
struct Close<'a>(&'a Work<'a>);

impl Drop for Close<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.shared.stop.store(true, Ordering::Relaxed);
        }
        self.0.changed.notify_all();
    }
}

impl Work<'_> {
    fn board(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn read_all(&self, drive: usize) {
        loop {
            let mut board = self.board();
            let job = loop {
                if self.shared.is_stopped() || board.open == 0 {
                    return;
                }
                match board.jobs[drive].pop() {
                    Some(job) => break job,
                    // Others may still find that more has to be read here. The time is for a stop.
                    None => {
                        let time = std::time::Duration::from_millis(100);
                        board = self.changed.wait_timeout(board, time).unwrap_or_else(|error| error.into_inner()).0;
                    }
                }
            };
            let file = &board.sets[job.set].as_ref().expect("it still waits for this file").files[job.file];
            let (path, before) = (file.path.clone(), file.result.as_ref().map(|(state, _)| state.clone()));
            drop(board);
            let result = self.read(&path, job.size, job.is_whole, before.as_ref());
            if let Err(why) = result {
                self.finish(&job, None);
                self.shared.skip(&path, why);
            } else {
                self.finish(&job, result.ok());
            }
        }
    }

    fn read(&self, path: &Path, size: u64, is_whole: bool, before: Option<&State>) -> Result<(State, Print), Trouble> {
        let mut file = read::open(path)?;
        let state = read::state(&file)?;
        if state.content.is_none_or(|(now, _)| now != size) || before.is_some_and(|before| *before != state) {
            return Err(Trouble::Changed);
        }
        let print = if is_whole {
            let known = state.who.id.and_then(|id| self.known.lock().ok()?.get(&id).cloned());
            match known.filter(|(old, _)| *old == state) {
                Some((_, print)) => print,
                None => {
                    let print = read::whole(&mut file, size, &mut |bytes| {
                        self.shared.read.fetch_add(bytes as u64, Ordering::Relaxed);
                        (self.ready)();
                        !self.shared.is_stopped()
                    })?;
                    if let (Some(id), Ok(mut known)) = (state.who.id, self.known.lock()) {
                        known.insert(id, (state.clone(), print));
                    }
                    print
                }
            }
        } else {
            read::sample(&mut file, size)?
        };
        // Whatever was written meanwhile, the date or the size tell.
        if read::state(&file)? != state { Err(Trouble::Changed) } else { Ok((state, print)) }
    }

    /// Takes the result, and goes on with the set once all of its files are there.
    fn finish(&self, job: &Job, result: Option<(State, Print)>) {
        let mut board = self.board();
        let set = board.sets[job.set].as_mut().expect("it still waits for this file");
        set.files[job.file].result = result;
        set.waiting -= 1;
        if set.waiting > 0 {
            return;
        }
        let set = board.sets[job.set].take().expect("it was just there");
        board.open -= 1;
        let all = set.files.len() as u64;
        let is_done = set.is_whole || set.size <= read::SMALL;
        let mut goes_on = 0;
        for files in split(set.files) {
            if is_done {
                self.found(set.size, files);
                continue;
            }
            goes_on += files.len() as u64;
            let at = board.sets.len();
            for (file, one) in files.iter().enumerate() {
                board.jobs[one.drive].push(Job { size: set.size, is_whole: true, set: at, file });
            }
            board.open += 1;
            board.sets.push(Some(Set { waiting: files.len(), files, size: set.size, is_whole: true }));
        }
        drop(board);
        self.changed.notify_all();
        self.shared.progress().done += all - goes_on;
        (self.ready)();
    }

    fn found(&self, size: u64, files: Vec<File>) {
        let shares = files.iter().any(|file| self.drives[file.drive].shares);
        let files: Vec<_> = files
            .into_iter()
            .filter_map(|file| {
                let (state, print) = file.result?;
                let modified = state.content.and_then(|(_, date)| date).map(seconds);
                let is_on_removable = self.drives[file.drive].is_removable;
                Some((Twin { path: file.path, state, modified, is_system: file.is_system, is_on_removable }, print))
            })
            .collect();
        let print = files[0].1;
        let mut files: Vec<_> = files.into_iter().map(|(file, _)| file).collect();
        files.sort_by(|a, b| a.path.cmp(&b.path));
        self.shared.found.lock().expect("nothing can fail while it is locked").push(Group {
            size,
            print,
            files,
            shares,
        });
    }
}

/// Files with the same result, without those that have it alone. Of the names of one file, only one stays.
fn split(files: Vec<File>) -> Vec<Vec<File>> {
    let mut groups = HashMap::<Print, Vec<File>>::new();
    // Where each file is in its group.
    let mut places = HashMap::new();
    for file in files {
        let Some((state, print)) = &file.result else { continue };
        let group = groups.entry(*print).or_default();
        match state.who.id.and_then(|id| places.insert((*print, id), group.len()).map(|old| (id, old))) {
            Some((id, old)) => {
                places.insert((*print, id), old);
                // The one that a program needs is what matters.
                if file.is_system {
                    group[old] = file;
                }
            }
            None => group.push(file),
        }
    }
    groups.into_values().filter(|group| group.len() > 1).collect()
}
