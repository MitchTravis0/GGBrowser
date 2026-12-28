//! Searches on its own thread, so that the window never waits.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use ggb_core::{Index, Order, Query};
use ggb_service::protocol::Results;

use crate::folder::{self, Entry};
use crate::icons::{self, Icon};
use crate::inside::Contents;
use crate::space::Space;
use crate::text;

/// These come first, because finding the best few is much faster than sorting very many.
const FIRST: u32 = 1000;
/// Most results listed from a file. The total still counts all.
const MOST_FROM_FILE: usize = 100_000;

#[derive(Clone)]
pub enum Source {
    /// An index of made-up names, for measuring.
    File(PathBuf),
    /// The service, by the name of its pipe or socket.
    Service(String),
}

mod slow;

/// An app must not trust a service that anyone but Windows or an administrator runs. Only a build
/// for testing does.
pub(crate) const RUN_BY: ggb_service::client::RunBy = if cfg!(feature = "own-service") {
    ggb_service::client::RunBy::AlsoThisAccount
} else {
    ggb_service::client::RunBy::Administrator
};

const NOT_RUNNING: &str = if cfg!(windows) {
    "The search service isn't running, so only the open folder can be searched."
} else {
    "The search service isn't running, so only the open folder can be searched. This starts it: sudo systemctl enable --now ggbrowser"
};

pub(crate) const TOO_OLD: &str = if cfg!(windows) {
    "The search service is older than this app, and can't add up sizes yet."
} else {
    "The search service is older than this app, and can't add up sizes yet. This starts the new one: sudo systemctl restart ggbrowser"
};

/// How often to look for changes, at most.
const REFRESH: Duration = Duration::from_millis(500);

/// A search can keep the whole processor busy, so at most a hundredth of the time goes into repeating it.
pub fn until_refresh(took: Duration) -> Duration {
    REFRESH.max(took * 100)
}

/// What the window shows, or should.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Wanted {
    /// The open folder. Without one, everything is searched.
    pub place: Option<PathBuf>,
    pub text: String,
    pub order: Order,
    pub filter: Filter,
    /// What takes the most space, unless something is searched for.
    pub space: bool,
}

/// Chosen with buttons instead of typed.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Filter {
    pub kind: Option<Icon>,
    /// Changed in the last days.
    pub days: Option<u32>,
    /// Larger than this.
    pub size: Option<u64>,
}

impl Filter {
    /// As the end of a query with this text. `now` is in seconds since 1970.
    fn text(self, typed: &str, now: i64) -> String {
        let mut text = String::new();
        // Two of these would add up instead of narrowing down.
        if let Some(kind) = self.kind.filter(|_| !typed.to_lowercase().contains("ext:")) {
            text += &format!(" ext:{}", icons::ends(kind).join(","));
        }
        if let Some(days) = self.days {
            text += &format!(" date:>={}", &text::date(now - i64::from(days) * 86_400)[..10]);
        }
        if let Some(size) = self.size {
            text += &format!(" size:>{size}");
        }
        text
    }
}

impl Wanted {
    pub fn is_search(&self) -> bool {
        !self.text.trim().is_empty()
    }

    /// Whether both look for the same, in whatever order they list it.
    pub fn is_same_search(&self, other: &Self) -> bool {
        self.place == other.place && self.text.trim() == other.text.trim() && self.filter == other.filter
    }

    pub fn is_space(&self) -> bool {
        self.space && !self.is_search()
    }

    /// Whether the searcher answers this. Otherwise the folder itself does.
    pub fn is_asked(&self) -> bool {
        self.space || self.is_search()
    }

    /// On Linux, a folder is often reached through a link, but the service only knows its real path.
    fn real_place(&self) -> Option<PathBuf> {
        self.place.as_ref().map(|place| match cfg!(windows) {
            true => place.clone(),
            false => std::fs::canonicalize(place).unwrap_or_else(|_| place.clone()),
        })
    }

    fn query(&self) -> String {
        self.query_in(self.real_place().map(|place| place.display().to_string()).as_deref())
    }

    fn query_in(&self, place: Option<&str>) -> String {
        let now = folder::seconds(std::time::SystemTime::now());
        let text = format!("{}{}", self.text, self.filter.text(&self.text, now));
        match place {
            // Names on Windows have no quotes in them.
            Some(place) => format!("under:\"{place}\" {text}"),
            None => text,
        }
    }
}

/// What was found, or what is in the folder.
pub struct Answer {
    pub wanted: Wanted,
    pub found: Found,
    /// All matches, listed or not.
    pub total: u64,
    /// How many rows the list has in the end. At first maybe only some of them are in `found`.
    pub rows: usize,
    /// Why the text can't be searched for.
    pub error: Option<String>,
    pub time: Duration,
    /// The archive that the open folder is in.
    pub inside: Option<Arc<Contents>>,
}

/// In the order that was asked for.
pub enum Found {
    Nothing,
    InFile(Arc<Index>, Vec<u32>),
    Real(Arc<Results>),
    /// The folder itself, and what is in it.
    InFolder(Option<PathBuf>, Arc<Vec<Entry>>),
    /// The same, with everything in each folder added up.
    InSpace(Arc<Space>),
}

pub struct Row {
    pub name: String,
    pub folder: String,
    pub size: u64,
    /// Everything in a folder, where the list shows that.
    pub inside: Option<u64>,
    pub modified: Option<i64>,
    pub is_dir: bool,
    pub hidden: bool,
}

impl Found {
    pub fn len(&self) -> usize {
        match self {
            Self::Nothing => 0,
            Self::InFile(_, ids) => ids.len(),
            Self::Real(results) => results.items.len(),
            Self::InFolder(_, entries) => entries.len(),
            Self::InSpace(space) => space.rows(),
        }
    }

    /// Whether these are the drives, which can't be renamed or deleted.
    pub fn is_top(&self) -> bool {
        match self {
            Self::InFolder(place, _) => place.is_none(),
            Self::InSpace(space) => space.place.is_none(),
            _ => false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn row(&self, row: usize) -> Row {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        match self {
            Self::Nothing => unreachable!("there are no rows"),
            Self::InFile(index, ids) => {
                let id = ids[row];
                Row {
                    name: text(index.name(id)),
                    folder: index
                        .parent(id)
                        .map(|parent| text(&index.path(parent, std::path::MAIN_SEPARATOR as u8)))
                        .unwrap_or_default(),
                    size: index.size(id),
                    inside: None,
                    modified: Some(index.modified(id)),
                    is_dir: index.is_dir(id),
                    hidden: false,
                }
            }
            Self::Real(results) => {
                let item = &results.items[row];
                let cut = item.path.iter().rposition(|&byte| byte == std::path::MAIN_SEPARATOR as u8);
                let (folder, name) =
                    cut.map_or((&[][..], &item.path[..]), |cut| (&item.path[..cut], &item.path[cut + 1..]));
                // On Linux, the top of everything is just its separator.
                let folder = if folder.is_empty() { &item.path[..cut.map_or(0, |cut| cut + 1)] } else { folder };
                Row {
                    name: text(name),
                    folder: text(folder),
                    size: item.size,
                    inside: None,
                    modified: Some(item.modified),
                    is_dir: item.is_dir,
                    hidden: false,
                }
            }
            Self::InFolder(_, entries) => {
                let Entry { name, size, inside, modified, is_dir, hidden, .. } = &entries[row];
                let (name, folder) = (name.to_string_lossy().into_owned(), String::new());
                Row {
                    name,
                    folder,
                    size: *size,
                    inside: *inside,
                    modified: *modified,
                    is_dir: *is_dir,
                    hidden: *hidden,
                }
            }
            Self::InSpace(space) => {
                let share = space.row(row);
                Row {
                    name: text(&share.name),
                    folder: String::new(),
                    // That of the file itself, which is checked before it is deleted.
                    size: if share.is_dir { 0 } else { share.size },
                    inside: None,
                    modified: Some(share.modified),
                    is_dir: share.is_dir,
                    hidden: false,
                }
            }
        }
    }

    pub fn path(&self, row: usize) -> PathBuf {
        match self {
            Self::Nothing => unreachable!("there are no rows"),
            Self::InFile(index, ids) => folder::path_of(&index.path(ids[row], std::path::MAIN_SEPARATOR as u8)),
            Self::Real(results) => folder::path_of(&results.items[row].path),
            Self::InFolder(place, entries) => {
                let Entry { name, path, .. } = &entries[row];
                path.clone().unwrap_or_else(|| place.as_deref().unwrap_or(Path::new("")).join(name))
            }
            Self::InSpace(space) => space.path_of_row(row),
        }
    }

    pub fn row_of(&self, path: &Path) -> Option<usize> {
        match self {
            // Much faster than making every path.
            Self::InFolder(Some(place), entries) => {
                let name = path.file_name().filter(|_| path.parent() == Some(place))?;
                entries.iter().position(|entry| entry.name == name)
            }
            Self::InSpace(space) => space.row_of(path),
            _ => (0..self.len()).find(|row| self.path(*row) == path),
        }
    }
}

struct Shared {
    wanted: Mutex<Option<Wanted>>,
    /// Also when the window comes to the front.
    changed: Condvar,
    /// Set when the running search is no longer wanted.
    cancel: AtomicBool,
    /// Whether someone may be looking, so that results should stay current.
    in_front: AtomicBool,
    answer: Mutex<Option<Answer>>,
    notice: Mutex<Option<String>>,
    /// Whether there is no service. Unknown at first.
    is_missing: Mutex<Option<bool>>,
    ready: Box<dyn Fn() + Send + Sync>,
    /// Tells the running search in an archive that it is no longer wanted.
    in_archive: Mutex<Arc<AtomicBool>>,
}

impl Shared {
    /// Returns what stops the next one.
    fn stop_in_archive(&self) -> Arc<AtomicBool> {
        let mut now = self.in_archive.lock().unwrap();
        now.store(true, Ordering::Relaxed);
        *now = Arc::default();
        now.clone()
    }

    /// Waits for the next search. After `pause` it gives up, but if `only_in_front`, then not while the window is
    /// in the background.
    fn next(&self, pause: Option<Duration>, only_in_front: bool) -> Option<Wanted> {
        let start = Instant::now();
        let mut wanted = self.wanted.lock().unwrap();
        loop {
            if wanted.is_some() {
                self.cancel.store(false, Ordering::Relaxed);
                return wanted.take();
            }
            let left = pause.filter(|_| !only_in_front || self.in_front.load(Ordering::Relaxed));
            wanted = match left.map(|pause| pause.saturating_sub(start.elapsed())) {
                Some(Duration::ZERO) => return None,
                Some(left) => self.changed.wait_timeout(wanted, left).unwrap().0,
                None => self.changed.wait(wanted).unwrap(),
            };
        }
    }

    fn answer(&self, answer: Answer) {
        *self.answer.lock().unwrap() = Some(answer);
        (self.ready)();
    }

    fn sum(&self, wanted: &Wanted, space: Arc<Space>, time: Duration) {
        let (total, rows) = (space.total().1, space.rows());
        self.answer(Answer {
            wanted: wanted.clone(),
            found: Found::InSpace(space),
            total,
            rows,
            error: None,
            time,
            inside: None,
        });
    }

    fn refuse(&self, wanted: Wanted, error: String, time: Duration) {
        self.answer(Answer {
            wanted,
            found: Found::Nothing,
            total: 0,
            rows: 0,
            error: Some(error),
            time,
            inside: None,
        });
    }

    fn missing(&self, is_missing: bool) {
        if self.is_missing.lock().unwrap().replace(is_missing) != Some(is_missing) {
            (self.ready)();
        }
    }

    fn notice(&self, notice: Option<String>) {
        let mut now = self.notice.lock().unwrap();
        if *now != notice {
            *now = notice;
            drop(now);
            (self.ready)();
        }
    }
}

pub struct Searcher(Arc<Shared>);

impl Searcher {
    /// `ready` is called from another thread whenever there is something new.
    pub fn start(source: Source, ready: impl Fn() + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Shared {
            wanted: Mutex::default(),
            changed: Condvar::new(),
            cancel: AtomicBool::new(false),
            in_front: AtomicBool::new(true),
            in_archive: Mutex::default(),
            answer: Mutex::default(),
            notice: Mutex::default(),
            is_missing: Mutex::default(),
            ready: Box::new(ready),
        });
        let for_thread = shared.clone();
        std::thread::spawn(move || match source {
            Source::File(file) => match Index::load(&file) {
                Ok(index) => search_file(&Arc::new(index), &for_thread),
                Err(error) => for_thread.notice(Some(format!("Can't open the index: {error}"))),
            },
            Source::Service(pipe) => service::run(&pipe, &for_thread),
        });
        Self(shared)
    }

    /// Searches for this instead of whatever is running or waiting. Nothing if it is empty.
    pub fn ask(&self, new: Wanted) {
        self.0.stop_in_archive();
        let mut wanted = self.0.wanted.lock().unwrap();
        *wanted = Some(new);
        // While locked, so that it can't hit this search.
        self.0.cancel.store(true, Ordering::Relaxed);
        self.0.changed.notify_one();
    }

    /// The same in an archive, which the service knows nothing about.
    pub(crate) fn ask_inside(&self, contents: Arc<Contents>, wanted: Wanted) {
        // Whatever the service is doing is no longer wanted.
        self.ask(Wanted::default());
        let is_old = self.0.stop_in_archive();
        let shared = self.0.clone();
        std::thread::spawn(move || {
            let start = Instant::now();
            let result = wanted.query_in(None).parse::<Query>().map_err(|error| error.to_string()).and_then(|query| {
                let place = wanted.place.as_deref().unwrap_or(Path::new(""));
                let index = contents.index(place).ok_or("There is too much in this archive to search in it.")?;
                Ok(index.search(&query.sorted(wanted.order), MOST_FROM_FILE, &is_old).map(|results| (index, results)))
            });
            let (found, total, error) = match result {
                Ok(Some((index, results))) => (Found::InFile(index, results.ids), results.total, None),
                Ok(None) => return,
                Err(error) => (Found::Nothing, 0, Some(error)),
            };
            let (rows, time) = (found.len(), start.elapsed());
            // Locked, so that it can't come after the answer to a newer search.
            let _now = shared.in_archive.lock().unwrap();
            if !is_old.load(Ordering::Relaxed) {
                let total = total as u64;
                shared.answer(Answer { wanted, found, total, rows, error, time, inside: Some(contents) });
            }
        });
    }

    pub fn set_in_front(&self, in_front: bool) {
        if self.0.in_front.swap(in_front, Ordering::Relaxed) != in_front {
            // While locked, so that it can't fall between checking and waiting.
            let _wanted = self.0.wanted.lock().unwrap();
            self.0.changed.notify_one();
        }
    }

    /// The newest answer, once.
    pub fn answer(&self) -> Option<Answer> {
        self.0.answer.lock().unwrap().take()
    }

    /// Whether there is no service, once that is known.
    pub fn is_missing(&self) -> Option<bool> {
        *self.0.is_missing.lock().unwrap()
    }

    /// Why searching doesn't work now, or not everywhere.
    pub fn notice(&self) -> Option<String> {
        self.0.notice.lock().unwrap().clone()
    }
}

fn search_file(index: &Arc<Index>, shared: &Shared) {
    loop {
        let wanted = shared.next(None, true).unwrap_or_default();
        if wanted.is_space() {
            let folders: Vec<_> = match &wanted.place {
                Some(place) => {
                    let path = place.as_os_str().as_encoded_bytes();
                    index.folder_at(path, std::path::MAIN_SEPARATOR as u8).into_iter().collect()
                }
                None => (0..index.len() as u32).filter(|id| index.parent(*id).is_none()).collect(),
            };
            add_up(index, &wanted, &folders, true, Duration::ZERO, shared);
        }
        if !wanted.is_search() {
            continue;
        }
        search_index(index, &wanted, &wanted.query(), Duration::ZERO, shared);
    }
}

fn add_up(index: &Index, wanted: &Wanted, at: &[u32], is_on_drive: bool, before: Duration, shared: &Shared) {
    let start = Instant::now();
    let space = Space::of_index(wanted.place.clone(), index, at, is_on_drive);
    shared.sum(wanted, space.into(), before + start.elapsed());
}

/// `false` if something else is wanted now. `before` is how long it took until the search could begin.
fn search_index(index: &Arc<Index>, wanted: &Wanted, text: &str, before: Duration, shared: &Shared) -> bool {
    let start = Instant::now();
    let query = match text.parse::<Query>() {
        Ok(query) => query.sorted(wanted.order),
        Err(error) => {
            shared.refuse(wanted.clone(), error.to_string(), start.elapsed());
            return true;
        }
    };
    for limit in [FIRST as usize, MOST_FROM_FILE] {
        let Some(results) = index.search(&query, limit, &shared.cancel) else { return false };
        shared.answer(Answer {
            wanted: wanted.clone(),
            found: Found::InFile(index.clone(), results.ids),
            total: results.total as u64,
            rows: results.total.min(MOST_FROM_FILE),
            error: None,
            time: before + start.elapsed(),
            inside: None,
        });
        if results.total <= limit {
            break;
        }
    }
    true
}

mod service {
    use std::io;

    use ggb_service::client::Client;
    use ggb_service::protocol::{Drive, DriveState, MOST_RESULTS, Reply, Request};

    use crate::space::MOST;

    use super::slow::Slow;
    use super::*;

    /// Typing has stopped, so the rest of the results can come. The service can't stop a search, so asking for them
    /// earlier would hold up the next letter.
    const TYPING: Duration = Duration::from_millis(100);

    /// How long after a question about space to look again. The service needs about this long to see a file that was
    /// just deleted.
    const SETTLED: Duration = Duration::from_millis(1500);

    /// What the window has now.
    struct Shown {
        results: Arc<Results>,
        limit: u32,
        time: Duration,
    }

    pub fn run(pipe: &str, shared: &Shared) {
        let mut client = None;
        let mut wanted = Wanted::default();
        let mut shown = None;
        let mut summed = None;
        let mut slow = Slow::default();
        loop {
            let result = if wanted.is_space() {
                add_up(pipe, &mut client, &wanted, &mut summed, &mut slow, shared)
            } else {
                step(pipe, &mut client, &wanted, &mut shown, &mut slow, shared)
            };
            let pause = match result {
                Ok(pause) => pause,
                Err(error) => {
                    // If it worked before, connecting again is worth a try at once.
                    let again = client.take().is_some_and(|connection| connection.worked);
                    if !again {
                        shared.missing(error.kind() == io::ErrorKind::NotFound);
                        (shown, summed) = (None, None);
                        if wanted.is_asked()
                            && let Some(place) = &wanted.place
                        {
                            let time = slow.step(&wanted, place, shared).min(REFRESH);
                            Pause { time: Some(time), only_in_front: false }
                        } else {
                            slow.stop();
                            shared.notice(Some(explain(&error)));
                            Pause { time: Some(REFRESH), only_in_front: false }
                        }
                    } else {
                        Pause { time: Some(Duration::ZERO), only_in_front: false }
                    }
                }
            };
            if let Some(new) = shared.next(pause.time, pause.only_in_front) {
                if new == wanted && new.is_space() {
                    // Something was changed, so what was read is out of date.
                    slow.stop();
                }
                (wanted, shown, summed) = (new, None, None);
            }
        }
    }

    struct Connection {
        client: Client,
        /// Whether it ever gave a proper answer.
        worked: bool,
    }

    impl Connection {
        fn ask(&mut self, request: &Request) -> io::Result<Reply> {
            let reply = self.client.ask(request)?;
            self.worked |= !matches!(reply, Reply::Refused(_));
            Ok(reply)
        }
    }

    struct Pause {
        time: Option<Duration>,
        only_in_front: bool,
    }

    fn connect<'a>(pipe: &str, client: &'a mut Option<Connection>) -> io::Result<&'a mut Connection> {
        Ok(match client {
            Some(client) => client,
            None => client.insert(Connection { client: Client::connect(pipe, RUN_BY)?, worked: false }),
        })
    }

    /// The same as `step`, for what takes the most space.
    fn add_up(
        pipe: &str,
        client: &mut Option<Connection>,
        wanted: &Wanted,
        summed: &mut Option<Arc<Space>>,
        slow: &mut Slow,
        shared: &Shared,
    ) -> io::Result<Pause> {
        let connection = connect(pipe, client)?;
        // This also shows that the service answers us at all.
        let drives = drives(connection)?;
        shared.missing(false);
        if let Some(place) = wanted.place.as_deref().filter(|place| !is_indexed(&drives, place)) {
            return Ok(Pause { time: Some(slow.step(wanted, place, shared)), only_in_front: false });
        }
        slow.stop();
        let ready = status(&drives, shared);
        let place = wanted.real_place().map(|place| place.into_os_string().into_encoded_bytes()).unwrap_or_default();
        let start = Instant::now();
        let shares = match connection.ask(&Request::Space { place, limit: MOST }) {
            Ok(Reply::Space(shares)) => shares,
            Ok(Reply::Refused(why)) => {
                shared.refuse(wanted.clone(), why, start.elapsed());
                return Ok(Pause { time: None, only_in_front: true });
            }
            Ok(_) => return Err(io::ErrorKind::InvalidData.into()),
            // Older ones hang up when they don't know a question.
            Err(_) => {
                *client = None;
                shared.refuse(wanted.clone(), TOO_OLD.into(), start.elapsed());
                return Ok(Pause { time: None, only_in_front: true });
            }
        };
        let time = start.elapsed();
        if shares.is_empty() {
            *summed = None;
            if ready {
                let why = "This folder isn't in the index, or this account may not open it.";
                shared.refuse(wanted.clone(), why.into(), time);
            }
            return Ok(Pause { time: Some(SETTLED), only_in_front: ready });
        }
        let space = Space::new(wanted.place.clone(), shares, true);
        let is_first = summed.is_none();
        if summed.as_deref() != Some(&space) {
            shared.sum(wanted, summed.insert(space.into()).clone(), time);
        }
        let pause = if is_first { SETTLED } else { until_refresh(time) };
        Ok(Pause { time: Some(pause), only_in_front: ready })
    }

    /// Does what is needed most, and says how long to wait before the next step.
    fn step(
        pipe: &str,
        client: &mut Option<Connection>,
        wanted: &Wanted,
        shown: &mut Option<Shown>,
        slow: &mut Slow,
        shared: &Shared,
    ) -> io::Result<Pause> {
        let client = connect(pipe, client)?;
        if !wanted.is_search() {
            slow.stop();
            let ready = status(&drives(client)?, shared);
            shared.missing(false);
            return Ok(Pause { time: (!ready).then_some(REFRESH), only_in_front: false });
        }
        let limit =
            shown.as_ref().map_or(FIRST, |shown| if shown.rest_is_missing() { MOST_RESULTS } else { shown.limit });
        let start = Instant::now();
        let reply = client.ask(&Request::Search { text: wanted.query(), limit, order: wanted.order })?;
        let time = start.elapsed();
        let results = match reply {
            Reply::Results(results) => Arc::new(results),
            // Not even one answer, and nothing is wrong with the text, so the service doesn't want us, such as when
            // it has too many connections.
            Reply::Refused(why) if !client.worked && wanted.query().parse::<Query>().is_ok() => {
                return Err(io::Error::other(why));
            }
            Reply::Refused(error) => {
                shared.notice(None);
                let (wanted, error) = (wanted.clone(), Some(error));
                shared.answer(Answer { wanted, found: Found::Nothing, total: 0, rows: 0, error, time, inside: None });
                // The same text would be refused again.
                return Ok(Pause { time: None, only_in_front: true });
            }
            Reply::Status(_) | Reply::Space(_) | Reply::Twins(_) => return Err(io::ErrorKind::InvalidData.into()),
        };
        shared.missing(false);
        let ready = if results.missing_drives > 0 || results.total == 0 {
            let drives = drives(client)?;
            if let Some(place) = wanted.place.as_deref().filter(|place| !is_indexed(&drives, place)) {
                // Such as a USB stick, which has no list of files that the service could read.
                *shown = None;
                return Ok(Pause { time: Some(slow.step(wanted, place, shared)), only_in_front: false });
            }
            status(&drives, shared)
        } else {
            shared.notice(None);
            true
        };
        if shown.as_ref().is_none_or(|shown| *shown.results != *results) {
            shared.answer(Answer {
                wanted: wanted.clone(),
                found: Found::Real(results.clone()),
                inside: None,
                total: results.total,
                // The service stops earlier if paths are very long.
                rows: if limit == FIRST {
                    results.total.min(MOST_RESULTS.into()) as usize
                } else {
                    results.items.len()
                },
                error: None,
                time,
            });
        }
        let now = shown.insert(Shown { results, limit, time });
        Ok(if now.rest_is_missing() {
            Pause { time: Some(TYPING), only_in_front: false }
        } else {
            Pause { time: Some(until_refresh(now.time)), only_in_front: ready }
        })
    }

    impl Shown {
        fn rest_is_missing(&self) -> bool {
            self.limit == FIRST && self.results.total > FIRST.into()
        }
    }

    fn drives(client: &mut Connection) -> io::Result<Vec<Drive>> {
        match client.ask(&Request::Status)? {
            Reply::Status(drives) => Ok(drives),
            Reply::Refused(why) => Err(io::Error::other(why)),
            Reply::Results(_) | Reply::Space(_) | Reply::Twins(_) => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    /// Tells which drives can't be searched yet. Returns whether all are ready.
    fn status(drives: &[Drive], shared: &Shared) -> bool {
        let notice = describe(drives);
        let ready = notice.is_none();
        shared.notice(notice);
        ready
    }

    /// Whether one of these drives holds this folder.
    #[cfg(windows)]
    fn is_indexed(drives: &[Drive], place: &Path) -> bool {
        let place = place.to_string_lossy();
        drives
            .iter()
            .any(|drive| place.get(..drive.name.len()).is_some_and(|start| start.eq_ignore_ascii_case(&drive.name)))
    }

    #[cfg(not(windows))]
    fn is_indexed(drives: &[Drive], place: &Path) -> bool {
        let drives: Vec<_> = drives.iter().map(|drive| Path::new(&drive.name)).collect();
        // One that is gone holds nothing, and only the service can say so.
        std::fs::metadata(place).is_err() || ggb_platform::is_on_drive(place, &drives)
    }

    fn describe(drives: &[Drive]) -> Option<String> {
        let list = |state| {
            let names: Vec<_> = drives.iter().filter(|drive| drive.state == state).map(|drive| &*drive.name).collect();
            (!names.is_empty()).then(|| names.join(", "))
        };
        let starting = list(DriveState::Starting).map(|names| format!("Still indexing {names}"));
        let failed = list(DriveState::Failed).map(|names| format!("Can't index {names}, trying again every minute"));
        let parts: Vec<_> = [starting, failed].into_iter().flatten().collect();
        (!parts.is_empty()).then(|| format!("{}. Results from there are missing.", parts.join(". ")))
    }

    fn explain(error: &io::Error) -> String {
        match (error.kind(), error.raw_os_error()) {
            (io::ErrorKind::NotFound, _) => NOT_RUNNING.into(),
            (io::ErrorKind::PermissionDenied, Some(_)) => "This account may not use the search service.".into(),
            // Our own words, such as that another program is answering in its place.
            (_, None) => format!("Search is not available: {error}."),
            _ => format!("Can't reach the search service: {error}"),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[cfg(windows)]
        #[test]
        fn says_when_a_drive_is_not_indexed() {
            let drives = [Drive { name: "C:".into(), state: DriveState::Ready }];
            let told = |place: &str| !is_indexed(&drives, Path::new(place));
            assert_eq!([r"C:\", r"c:\a", r"D:\a", r"\\server\c", "é"].map(told), [false, false, true, true, true]);
        }

        #[test]
        fn costly_searches_are_repeated_less_often() {
            let wait = |ms| until_refresh(Duration::from_millis(ms)).as_millis();
            assert_eq!([0, 3, 5, 18].map(wait), [500, 500, 500, 1800]);
        }

        #[test]
        fn says_which_drives_are_missing() {
            let drive = |name: &str, state| Drive { name: name.into(), state };
            use DriveState::{Failed, Ready, Starting};
            assert_eq!(describe(&[drive("C:", Ready)]), None);
            assert_eq!(
                describe(&[drive("C:", Starting), drive("D:", Ready), drive("E:", Starting), drive("F:", Failed)])
                    .unwrap(),
                "Still indexing C:, E:. Can't index F:, trying again every minute. Results from there are missing."
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use ggb_service::protocol::Item;

    use super::*;

    #[test]
    fn filters() {
        let filter = Filter { kind: Some(Icon::Video), days: Some(7), size: Some(1 << 20) };
        // 2024-03-05, a leap year.
        let text = filter.text("a", 1_709_596_800);
        assert!(text.starts_with(" ext:mp4,mkv") && text.ends_with(" date:>=2024-02-27 size:>1048576"), "{text}");
        assert!(format!("a{text}").parse::<Query>().is_ok());
        assert!(!filter.text("EXT:pdf", 0).contains("ext:"));
        assert_eq!(Filter::default().text("a", 0), "");
    }

    fn found(paths: &[&str]) -> Found {
        let item = |path: &&str| Item { path: path.as_bytes().to_vec(), size: 1, modified: 2, is_dir: false };
        Found::Real(Arc::new(Results { total: 0, missing_drives: 0, items: paths.iter().map(item).collect() }))
    }

    #[cfg(not(windows))]
    #[test]
    fn paths_are_split_into_name_and_folder() {
        let found = found(&["/a/b.txt", "/b.txt"]);
        let rows: Vec<_> = (0..2).map(|row| found.row(row)).map(|row| (row.folder, row.name)).collect();
        assert_eq!(rows, [("/a", "b.txt"), ("/", "b.txt")].map(|(folder, name)| (folder.into(), name.into())));
    }

    #[cfg(windows)]
    #[test]
    fn paths_are_split_into_name_and_folder() {
        let found = found(&[r"C:\a\b.txt", r"C:\b.txt", "C:"]);
        let rows: Vec<_> = (0..3).map(|row| found.row(row)).map(|row| (row.folder, row.name)).collect();
        let expected = [(r"C:\a", "b.txt"), ("C:", "b.txt"), ("", "C:")];
        assert_eq!(rows, expected.map(|(folder, name)| (folder.to_owned(), name.to_owned())));
    }

    #[test]
    fn a_selection_stays_with_its_file() {
        let new = found(&[r"C:\0", r"C:\a", r"C:\c"]);
        assert_eq!([r"C:\a", r"C:\b", r"C:\c"].map(|path| new.row_of(Path::new(path))), [Some(1), None, Some(2)]);
        assert_eq!(Found::Nothing.row_of(Path::new(r"C:\a")), None);
    }
}
