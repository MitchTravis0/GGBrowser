//! Lists the open folder from the drive itself, so it is right even where there is no index.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ggb_core::{By, Order, fold_char, natural};

use crate::inside::{self, Archives, Contents};
use crate::search::{Answer, Found, Source, Wanted, until_refresh};
use crate::sums::{self, Adder, Sizes};

/// What is above all folders: the list of drives.
pub const TOP: &str = "Home";

/// One thing in a folder.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Entry {
    pub name: OsString,
    /// Where it leads. Only for drives, because otherwise it is the folder with the name.
    pub path: Option<PathBuf>,
    pub size: u64,
    /// Everything in a folder, if that is known.
    pub inside: Option<u64>,
    pub modified: Option<i64>,
    /// Something that can be opened as a folder, so also a link to one.
    pub is_dir: bool,
    pub hidden: bool,
}

#[derive(Default)]
struct Listing {
    entries: Vec<Entry>,
    error: Option<String>,
    /// If the folder is in an archive.
    inside: Option<Arc<Contents>>,
}

/// How long a new list that is sorted by size waits for the sizes of its folders, so that it doesn't change at once.
const WAIT: Duration = Duration::from_millis(150);

struct State {
    /// Goes up with each folder that is opened. Threads for older ones end.
    visit: u64,
    in_front: bool,
    order: Order,
    new: Option<Answer>,
    /// The open folder and how much is in it, if it has folders to add up.
    to_add: Option<(PathBuf, usize)>,
    /// The answer, which is empty if there was none.
    sizes: Option<Arc<Sizes>>,
    is_over: bool,
}

struct Shared {
    state: Mutex<State>,
    /// The visit, the order, or whether the window is in front.
    changed: Condvar,
    arrived: Condvar,
    ready: Box<dyn Fn() + Send + Sync>,
    archives: Arc<Archives>,
    has_adder: bool,
}

pub struct Browser(Arc<Shared>);

impl Browser {
    /// `ready` is called from another thread whenever there is something new.
    pub fn new(ready: impl Fn() + Send + Sync + 'static) -> Self {
        Self::with(Arc::default(), None, ready)
    }

    /// The same, with the sizes of folders from this source. Shares what is known about archives.
    pub fn with(archives: Arc<Archives>, sizes: Option<Source>, ready: impl Fn() + Send + Sync + 'static) -> Self {
        let state = State {
            visit: 0,
            in_front: true,
            order: Order::default(),
            new: None,
            to_add: None,
            sizes: None,
            is_over: false,
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(state),
            changed: Condvar::new(),
            arrived: Condvar::new(),
            ready: Box::new(ready),
            archives,
            has_adder: sizes.is_some(),
        });
        if let Some(source) = sizes {
            let shared = shared.clone();
            std::thread::spawn(move || shared.add_up(Adder::new(source)));
        }
        Self(shared)
    }

    /// Lists this folder from now on, or the drives.
    ///
    /// Each one gets its own thread, because a network drive that is gone can block for a minute.
    pub fn open(&self, place: Option<PathBuf>) {
        let visit = self.leave();
        let shared = self.0.clone();
        std::thread::spawn(move || shared.follow(visit, place));
    }

    fn leave(&self) -> u64 {
        let mut state = self.0.lock();
        state.visit += 1;
        (state.new, state.to_add, state.sizes) = (None, None, None);
        self.0.changed.notify_all();
        state.visit
    }

    pub fn set_in_front(&self, in_front: bool) {
        let mut state = self.0.lock();
        if state.in_front != in_front {
            state.in_front = in_front;
            self.0.changed.notify_all();
        }
    }

    /// Sorts this folder and all others like this.
    pub fn sort(&self, order: Order) {
        self.0.lock().order = order;
        self.0.changed.notify_all();
    }

    /// The newest list, once.
    pub fn answer(&self) -> Option<Answer> {
        self.0.lock().new.take()
    }

    /// The same, but gives it a moment to arrive.
    pub fn answer_within(&self, time: Duration) -> Option<Answer> {
        let waited = self.0.arrived.wait_timeout_while(self.0.lock(), time, |state| state.new.is_none());
        waited.expect("listing never holds the lock while it can fail").0.new.take()
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.leave();
        self.0.lock().is_over = true;
        self.0.changed.notify_all();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("listing never holds the lock while it can fail")
    }

    /// Lists the folder again and again until another one is opened.
    ///
    /// Windows could also tell about changes, but that needs the folder to be kept open, and then nobody
    /// can rename the folders above it.
    fn follow(&self, visit: u64, place: Option<PathBuf>) {
        let mut shown: Option<Shown> = None;
        let mut inside: Option<Arc<Contents>> = None;
        let mut start = Instant::now();
        let mut time = Duration::ZERO;
        loop {
            let (order, mut sizes) = {
                let state = self.lock();
                (state.order, state.sizes.clone())
            };
            let listing = match &shown {
                // Only the order or the sizes have changed, so there is no need to wait for the drive.
                Some(old) if old.order != order || !is_same(&old.sizes, &sizes) => {
                    Listing { entries: old.entries.to_vec(), error: old.error.clone(), inside: inside.clone() }
                }
                _ => {
                    start = Instant::now();
                    let listing = match &place {
                        Some(place) => match self.list(visit, place) {
                            Some(listing) => listing,
                            None => return,
                        },
                        None => Listing { entries: top(), ..Listing::default() },
                    };
                    time = start.elapsed();
                    listing
                }
            };
            let Listing { mut entries, error, inside: now } = listing;
            // An archive can have a million files, and nothing in it changes.
            let is_unchanged = inside.as_ref().zip(now.as_ref()).is_some_and(|(old, now)| Arc::ptr_eq(old, now))
                && shown.as_ref().is_some_and(|old| old.order == order);
            inside = now;
            if self.has_adder && inside.is_none() {
                match self.sizes_for(visit, &place, &entries, order, shown.is_none()) {
                    Some(new) => sizes = new,
                    None => return,
                }
                fill(&mut entries, sizes.as_deref());
            }
            if !is_unchanged {
                sort(&mut entries, order);
            }
            let is_new = !is_unchanged
                && shown.as_ref().is_none_or(|old| *old.entries != entries || old.error != error || old.order != order);
            let mut state = self.lock();
            if state.visit != visit {
                return;
            }
            if is_new {
                let entries = Arc::new(entries);
                shown = Some(Shown { entries: entries.clone(), error: error.clone(), order, sizes: sizes.clone() });
                state.new = Some(Answer {
                    wanted: Wanted { place: place.clone(), text: String::new(), order, ..Wanted::default() },
                    total: entries.len() as u64,
                    rows: entries.len(),
                    found: Found::InFolder(place.clone(), entries),
                    error,
                    time,
                    inside: inside.clone(),
                });
                self.arrived.notify_all();
                drop(state);
                (self.ready)();
                state = self.lock();
            } else if let Some(shown) = &mut shown {
                shown.sizes = sizes.clone();
            }
            let pause = until_next(time);
            while state.visit == visit && state.order == order && is_same(&state.sizes, &sizes) {
                let left = pause.saturating_sub(start.elapsed());
                state = if !state.in_front {
                    self.changed.wait(state).expect("listing never holds the lock while it can fail")
                } else if left.is_zero() {
                    break;
                } else {
                    let waited = self.changed.wait_timeout(state, left);
                    waited.expect("listing never holds the lock while it can fail").0
                };
            }
            if state.visit != visit {
                return;
            }
        }
    }
}

/// What the window has now.
struct Shown {
    entries: Arc<Vec<Entry>>,
    error: Option<String>,
    order: Order,
    sizes: Option<Arc<Sizes>>,
}

fn is_same(old: &Option<Arc<Sizes>>, new: &Option<Arc<Sizes>>) -> bool {
    match (old, new) {
        (Some(old), Some(new)) => Arc::ptr_eq(old, new),
        (old, new) => old.is_none() && new.is_none(),
    }
}

fn fill(entries: &mut [Entry], sizes: Option<&Sizes>) {
    for entry in entries.iter_mut().filter(|entry| entry.is_dir) {
        entry.inside = sizes.and_then(|sizes| sizes.get(&entry.name).copied());
    }
}

impl Shared {
    /// Has the folders in this list added up, and returns what is known about them. `None` if another folder was
    /// opened meanwhile.
    fn sizes_for(
        &self,
        visit: u64,
        place: &Option<PathBuf>,
        entries: &[Entry],
        order: Order,
        is_first: bool,
    ) -> Option<Option<Arc<Sizes>>> {
        let to_add = place.clone().filter(|_| entries.iter().any(|entry| entry.is_dir));
        let mut state = self.lock();
        if state.visit != visit {
            return None;
        }
        let is_new = state.to_add.is_none() && to_add.is_some();
        state.to_add = to_add.map(|place| (place, entries.len()));
        if is_new {
            self.changed.notify_all();
            if is_first && order.by == By::Size {
                let waited =
                    self.changed.wait_timeout_while(state, WAIT, |state| state.visit == visit && state.sizes.is_none());
                state = waited.expect("listing never holds the lock while it can fail").0;
            }
        }
        (state.visit == visit).then(|| state.sizes.clone())
    }

    /// Adds up what is in the open folder again and again, as long as the window is in front.
    fn add_up(&self, mut adder: Adder) {
        let mut last: Option<(u64, Instant, Duration)> = None;
        loop {
            let mut state = self.lock();
            let (visit, place, count) = loop {
                if state.is_over {
                    return;
                }
                let left = last
                    .filter(|(visit, ..)| *visit == state.visit)
                    .map_or(Duration::ZERO, |(_, start, pause)| pause.saturating_sub(start.elapsed()));
                state = match &state.to_add {
                    Some((place, count)) if state.in_front && left.is_zero() => {
                        break (state.visit, place.clone(), *count);
                    }
                    Some(_) if state.in_front => {
                        let waited = self.changed.wait_timeout(state, left);
                        waited.expect("listing never holds the lock while it can fail").0
                    }
                    _ => {
                        adder.rest();
                        self.changed.wait(state).expect("listing never holds the lock while it can fail")
                    }
                };
            };
            drop(state);
            let start = Instant::now();
            let result = adder.add_up(&place, count);
            let pause = if result.is_ok() { sums::until_next(start.elapsed()) } else { sums::RETRY };
            last = Some((visit, Instant::now(), pause));
            // Old numbers could be wrong by now, so there are rather none.
            let sizes = result.unwrap_or_default();
            let mut state = self.lock();
            if state.visit == visit && state.sizes.as_deref() != Some(&sizes) {
                state.sizes = Some(Arc::new(sizes));
                self.changed.notify_all();
            }
        }
    }

    /// `None` if another folder was opened meanwhile.
    fn list(&self, visit: u64, place: &Path) -> Option<Listing> {
        let listing = list(place);
        let Some((archive, data)) = listing.error.as_ref().and_then(|_| inside::archive_of(place)) else {
            return Some(listing);
        };
        let contents = self.archives.read(&archive, &data, &|| self.lock().visit != visit)?;
        let (entries, error) = contents.list(place.strip_prefix(&archive).unwrap_or(Path::new("")));
        Some(Listing { entries, error, inside: Some(contents) })
    }
}

/// Large folders are listed less often. But one slow listing, because the drive was busy or asleep, must not stop the
/// updates for minutes.
fn until_next(took: Duration) -> Duration {
    until_refresh(took).min((took * 10).max(Duration::from_secs(5)))
}

fn list(folder: &Path) -> Listing {
    let found = match fs::read_dir(literal(folder)) {
        Ok(found) => found,
        Err(error) => return Listing { entries: Vec::new(), error: Some(explain(&error)), inside: None },
    };
    let mut listing = Listing::default();
    for entry in found {
        match entry {
            // Something that was just deleted is no reason to complain.
            Ok(entry) => listing.entries.extend(describe(&entry)),
            Err(error) => {
                listing.error = Some(format!("Not everything could be read: {error}"));
                break;
            }
        }
    }
    listing
}

fn describe(entry: &fs::DirEntry) -> Option<Entry> {
    let data = entry.metadata().ok()?;
    let name = entry.file_name();
    let is_link = data.file_type().is_symlink();
    let is_dir = if is_link { leads_to_folder(entry, &data) } else { data.is_dir() };
    Some(Entry {
        hidden: is_hidden(&name, &data),
        name,
        path: None,
        size: if is_dir { 0 } else { data.len() },
        inside: None,
        modified: data.modified().ok().map(seconds),
        is_dir,
    })
}

pub(crate) fn seconds(time: std::time::SystemTime) -> i64 {
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(after) => after.as_secs() as i64,
        // Rounds down, like the index.
        Err(before) => {
            let before = before.duration();
            -(before.as_secs() as i64) - i64::from(before.subsec_nanos() > 0)
        }
    }
}

/// Folders come first in any order. Ties go to the first name.
fn sort(entries: &mut Vec<Entry>, order: Order) {
    let key = |entry: Entry| (entry.name.to_string_lossy().chars().map(fold_char).collect::<String>(), entry);
    let mut keyed: Vec<_> = entries.drain(..).map(key).collect();
    keyed.sort_by(|(a, x), (b, y)| {
        let names = natural(a.as_bytes(), b.as_bytes());
        let wanted = match order.by {
            By::Best | By::Name => names,
            By::Size => (x.size, x.inside).cmp(&(y.size, y.inside)),
            By::Modified => x.modified.cmp(&y.modified),
        };
        let wanted = if order.is_down { wanted.reverse() } else { wanted };
        y.is_dir.cmp(&x.is_dir).then(wanted).then(names).then_with(|| x.name.cmp(&y.name))
    });
    entries.extend(keyed.into_iter().map(|(_, entry)| entry));
}

fn explain(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => "This folder doesn't exist.".into(),
        io::ErrorKind::PermissionDenied => "You don't have permission to open this folder.".into(),
        io::ErrorKind::NotADirectory => "This is not a folder.".into(),
        _ => format!("Can't open this folder: {error}"),
    }
}

/// The folder that a typed text names, if it is a full path.
pub fn typed(text: &str) -> Option<PathBuf> {
    let text = text.trim().trim_matches('"');
    let path = expanded(text).unwrap_or_else(|| PathBuf::from(text));
    if cfg!(windows) && text.len() == 2 && text.ends_with(':') {
        return Some(drive_root(path));
    }
    if !path.is_absolute() {
        return None;
    }
    // Without `..` and the like.
    std::path::absolute(path).ok()
}

/// With the folder that `~` or a variable such as `%APPDATA%` at the start stands for.
fn expanded(text: &str) -> Option<PathBuf> {
    if let Some(rest) = text.strip_prefix('~') {
        let rest = rest.strip_prefix(std::path::is_separator).or(rest.is_empty().then_some(""))?;
        return Some(std::env::home_dir()?.join(rest));
    }
    if cfg!(windows) {
        let (name, rest) = text.strip_prefix('%')?.split_once('%')?;
        let mut path = std::env::var_os(name).filter(|_| !name.is_empty())?;
        path.push(rest);
        return Some(path.into());
    }
    None
}

/// Whether it is on a drive of this PC. Only connecting to another one can tell it who the user is.
pub fn is_local(path: &Path) -> bool {
    use std::path::{Component, Prefix};

    match path.components().next() {
        Some(Component::Prefix(prefix)) => matches!(prefix.kind(), Prefix::Disk(_)),
        _ => cfg!(not(windows)),
    }
}

/// Whether there is a folder at this path, or something else. Can take long.
pub fn is_folder(path: &Path) -> Result<bool, String> {
    let found = fs::metadata(literal(path)).map(|data| data.is_dir());
    // An archive is one, too, and so is what is in it.
    if !matches!(found, Ok(true)) && inside::archive_of(path).is_some() {
        return Ok(true);
    }
    found.map_err(|error| match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => "There is no file or folder at this path.".into(),
        io::ErrorKind::PermissionDenied => "You don't have permission to open this path.".into(),
        _ => format!("Can't open this path: {error}"),
    })
}

/// `C:` as `C:\`. The first would be the current folder on that drive.
fn drive_root(path: PathBuf) -> PathBuf {
    if cfg!(windows) && path.as_os_str().len() == 2 && path.as_os_str().as_encoded_bytes()[1] == b':' {
        let mut root = path.into_os_string();
        root.push("\\");
        return root.into();
    }
    path
}

/// The path of something the service found.
pub fn path_of(bytes: &[u8]) -> PathBuf {
    drive_root(PathBuf::from(os_string(bytes)))
}

#[cfg(windows)]
fn os_string(bytes: &[u8]) -> OsString {
    use std::os::windows::ffi::OsStringExt;

    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.into();
    }
    // WTF-8: like UTF-8, but it can also hold half a character, as three bytes from ED A0 80 on.
    let mut units = Vec::new();
    let mut rest = bytes;
    while !rest.is_empty() {
        let good = match std::str::from_utf8(rest) {
            Ok(_) => rest.len(),
            Err(error) => error.valid_up_to(),
        };
        units.extend(String::from_utf8_lossy(&rest[..good]).encode_utf16());
        rest = &rest[good..];
        match rest {
            [0xED, b @ 0xA0..=0xBF, c @ 0x80..=0xBF, after @ ..] => {
                units.push(0xD000 | u16::from(b & 0x3F) << 6 | u16::from(c & 0x3F));
                rest = after;
            }
            [_, after @ ..] => {
                units.push(0xFFFD);
                rest = after;
            }
            [] => {}
        }
    }
    OsString::from_wide(&units)
}

#[cfg(not(windows))]
fn os_string(bytes: &[u8]) -> OsString {
    use std::os::unix::ffi::OsStringExt;
    OsString::from_vec(bytes.to_vec())
}

/// Tells Windows to take the name as it is. Otherwise it drops dots and spaces at the end, and long
/// paths don't work.
#[cfg(windows)]
pub(crate) fn literal(folder: &Path) -> PathBuf {
    use std::path::{Component, Prefix};

    match folder.components().next() {
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)) => {
            let mut path = OsString::from(r"\\?\");
            // With this prefix, only backslashes work.
            path.push(folder.components().collect::<PathBuf>());
            path.into()
        }
        _ => folder.into(),
    }
}

#[cfg(not(windows))]
pub(crate) fn literal(folder: &Path) -> PathBuf {
    folder.into()
}

#[cfg(windows)]
fn leads_to_folder(_: &fs::DirEntry, data: &fs::Metadata) -> bool {
    use std::os::windows::fs::FileTypeExt;
    // Windows keeps this with the link, so where it leads isn't touched.
    data.file_type().is_symlink_dir()
}

#[cfg(not(windows))]
fn leads_to_folder(entry: &fs::DirEntry, _: &fs::Metadata) -> bool {
    fs::metadata(entry.path()).is_ok_and(|data| data.is_dir())
}

#[cfg(windows)]
fn is_hidden(_: &OsString, data: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 2;
    data.file_attributes() & HIDDEN != 0
}

#[cfg(not(windows))]
fn is_hidden(name: &OsString, _: &fs::Metadata) -> bool {
    name.as_encoded_bytes().starts_with(b".")
}

/// The drives. Doesn't look into them, because that can wake a sleeping one.
#[cfg(windows)]
pub(crate) fn top() -> Vec<Entry> {
    // SAFETY: takes nothing and returns a number.
    let drives = unsafe { windows_sys::Win32::Storage::FileSystem::GetLogicalDrives() };
    let letters = (0..26u8).filter(|at| drives >> at & 1 != 0).map(|at| char::from(b'A' + at));
    letters.map(|letter| place(format!("{letter}:"), format!("{letter}:\\").into())).collect()
}

#[cfg(not(windows))]
pub(crate) fn top() -> Vec<Entry> {
    let home = std::env::home_dir().filter(|home| home.is_absolute());
    let home = home.map(|home| place(home.clone().into_os_string(), home));
    home.into_iter().chain([place("/", "/".into())]).collect()
}

fn place(name: impl Into<OsString>, path: PathBuf) -> Entry {
    Entry { name: name.into(), path: Some(path), size: 0, inside: None, modified: None, is_dir: true, hidden: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_sort_the_way_people_count() {
        let entry = |name: &str| Entry { is_dir: name.starts_with('d'), modified: None, ..place(name, PathBuf::new()) };
        let sorted =
            ["d1", "D2", "d10", "a", "file 1.txt", "File 2.txt", "file 010.txt", "file 10.txt", "file 11", "ä"];
        let mut entries: Vec<_> = sorted.iter().rev().map(|name| entry(name)).collect();
        for entry in &mut entries {
            entry.is_dir |= entry.name == "D2";
        }
        sort(&mut entries, Order::default());
        assert_eq!(entries.iter().map(|entry| entry.name.to_str().unwrap()).collect::<Vec<_>>(), sorted);

        // Folders stay on top, and ties keep the first name first.
        let mut sorted_by = |by, is_down, values: [i64; 4]| {
            let of = |name: &str, value: i64| Entry { size: value as u64, modified: Some(value), ..entry(name) };
            entries = ["d", "a", "b", "c"].iter().zip(values).map(|(name, value)| of(name, value)).collect();
            sort(&mut entries, Order::new(by, is_down));
            entries.iter().map(|entry| entry.name.to_str().unwrap()).collect::<String>()
        };
        assert_eq!(sorted_by(By::Name, true, [0; 4]), "dcba");
        assert_eq!(sorted_by(By::Size, false, [0, 5, 3, 5]), "dbac");
        assert_eq!(sorted_by(By::Size, true, [0, 5, 3, 5]), "dacb");
        assert_eq!(sorted_by(By::Modified, false, [9, 0, -1, 7]), "dbac");
        assert_eq!(sorted_by(By::Modified, true, [9, 0, -1, 7]), "dcab");
    }

    #[test]
    fn a_slow_listing_does_not_stop_updates() {
        let after = |ms| until_next(Duration::from_millis(ms)).as_millis();
        assert_eq!([1, 5, 20, 100, 5000].map(after), [500, 500, 2000, 5000, 50_000]);
    }

    #[cfg(windows)]
    #[test]
    fn typed_paths() {
        let data = PathBuf::from(std::env::var_os("APPDATA").unwrap());
        assert_eq!(typed("%AppData%"), Some(data.clone()));
        assert_eq!(typed(r#""%APPDATA%\a b""#), Some(data.join("a b")));
        assert_eq!(typed(r"~\x"), Some(std::env::home_dir().unwrap().join("x")));
        for text in ["%", "%%", "%no such thing%", "100%", "~x"] {
            assert_eq!(typed(text), None, "{text}");
        }
        assert!(is_local(r"C:\a".as_ref()));
        for path in [r"\\server\share", r"\\.\pipe\x", r"\\?\UNC\server\share"] {
            assert!(!is_local(path.as_ref()), "{path}");
        }
        assert_eq!(typed("G:"), Some(r"G:\".into()));
        assert_eq!(typed(r#" "G:\a b\..\c/d" "#), Some(r"G:\c\d".into()));
        for text in ["report", "ext:pdf", r"a\b", "", r"\a", "é:"] {
            assert_eq!(typed(text), None, "{text}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn found_paths() {
        use std::os::windows::ffi::OsStrExt;
        assert_eq!(path_of(b"C:"), Path::new(r"C:\"));
        assert_eq!(path_of("C:\\ä😀".as_bytes()), Path::new("C:\\ä😀"));
        let broken = path_of(b"C:\\a\xED\xA0\x80b");
        assert_eq!(broken.as_os_str().encode_wide().skip(3).collect::<Vec<_>>(), [0x61, 0xD800, 0x62]);
    }
}
