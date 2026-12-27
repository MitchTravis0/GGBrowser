//! Extracts archives: ZIP, 7z, tar, and single files packed with gzip, bzip2, xz or Zstandard.
//!
//! An archive can come from anyone, so nothing in it is trusted. The libraries only decode. Where each file goes is
//! decided here, one part of the path after the other:
//!
//! - Everything goes into a new folder with a temporary name. When it is complete and on the disk, it gets its real
//!   name in one step, so half an archive never looks finished, and there is one thing to remove after a crash.
//! - Nothing is ever written through a link, because links are made last, and only if they stay inside.
//! - It stops before the drive is full, whatever the archive says about its size.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sevenz_rust2::{ArchiveReader, EntryDecision, Error as SevenError, Password};
use zip::ZipArchive;
use zip::read::ZipReadOptions;
use zip::result::ZipError;

use crate::actions::{Content, Identity, Problem, check_name, content, patiently, system};
use crate::copy::{Kind, Made, with_free_name};
use crate::folder::{literal, seconds};
use crate::jobs::Progress;
use crate::rename::name_of;
use crate::text;
use crate::trash::{self, Chosen};
use crate::unfinished::CopyList;

/// What a decoder may use. The archive says how much it wants, up to 4 GB.
const MEMORY_KB: u32 = 1 << 20;
/// For the names and links of one file in a tar, which can say that they are as long as they like.
const HEADERS: u64 = 1 << 20;
/// How deep folders can be.
const DEPTH: usize = 200;
/// How much stays free on the drive.
const SPARE: u64 = 256 << 20;
/// How often to look at the free space, in bytes.
const LOOK: u64 = 16 << 20;
const LONGEST_LINK: u64 = 4096;
/// More lines than this help nobody.
const MOST_PROBLEMS: usize = 200;

const ENDS: [&str; 13] = ["zip", "7z", "tar", "tgz", "gz", "tbz", "tbz2", "bz2", "txz", "xz", "tzst", "zst", "taz"];

/// Whether a file with this name can probably be extracted.
pub fn is_archive(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, end)| ENDS.iter().any(|one| end.eq_ignore_ascii_case(one)))
}

/// The chosen parts of an archive, as paths in it. What is in a chosen folder belongs to it.
#[derive(Clone, Debug)]
pub(crate) struct Only(HashSet<PathBuf>);

impl Only {
    pub(crate) fn new(chosen: impl IntoIterator<Item = PathBuf>) -> Self {
        Self(chosen.into_iter().collect())
    }

    /// How many folders above the chosen part are left out. `None` if this isn't in any.
    fn above(&self, place: &Path) -> Option<usize> {
        let chosen = place.ancestors().filter(|part| self.0.contains(*part)).last()?;
        Some(chosen.components().count() - 1)
    }
}

/// Why nothing was extracted.
#[derive(Debug)]
pub enum Stop {
    Cancelled,
    /// It needs one, or this one is wrong.
    Password {
        is_wrong: bool,
    },
    /// Where it should go.
    NoFolder,
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Packed {
    No,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

enum Format {
    Zip,
    SevenZip,
    /// A tar, or if it isn't one, a single file.
    Stream(Packed),
}

fn format(start: &[u8], name: &str) -> Option<Format> {
    let is = |magic: &[u8]| start.starts_with(magic);
    Some(match () {
        () if is(b"PK\x03\x04") || is(b"PK\x05\x06") || is(b"PK\x07\x08") => Format::Zip,
        () if is(b"7z\xBC\xAF\x27\x1C") => Format::SevenZip,
        () if is(b"\x1F\x8B") => Format::Stream(Packed::Gzip),
        () if is(b"BZh") => Format::Stream(Packed::Bzip2),
        () if is(b"\xFD7zXZ\0") => Format::Stream(Packed::Xz),
        () if is(b"\x28\xB5\x2F\xFD") => Format::Stream(Packed::Zstd),
        () if is_tar(start) || has_end(name, ".tar") => Format::Stream(Packed::No),
        // Such as one that extracts itself. Its list is at the end, so it is found anyway.
        () if has_end(name, ".zip") => Format::Zip,
        () => return None,
    })
}

fn has_end(name: &str, end: &str) -> bool {
    name.len() > end.len() && name.to_ascii_lowercase().ends_with(end)
}

fn is_tar(start: &[u8]) -> bool {
    start.get(257..262) == Some(b"ustar")
}

/// The name without its end, for the folder or the single file.
fn stem(name: &OsStr) -> OsString {
    let path = Path::new(name);
    let stem = path.file_stem().unwrap_or(name);
    let has_two = Path::new(stem).extension().is_some_and(|end| end.eq_ignore_ascii_case("tar"));
    let stem = if has_two { Path::new(stem).file_stem().unwrap_or(stem) } else { stem };
    clean(stem.as_encoded_bytes()).0
}

/// A name that this system allows, and whether it had to be changed.
fn clean(part: &[u8]) -> (OsString, bool) {
    #[cfg(unix)]
    let name = {
        use std::os::unix::ffi::OsStrExt;
        OsStr::from_bytes(part).to_owned()
    };
    #[cfg(not(unix))]
    let name = OsString::from(String::from_utf8_lossy(part).into_owned());
    if check_name(&name).is_ok() {
        return (name, false);
    }
    let bad = |one: char| one < ' ' || r#"<>:"/\|?*"#.contains(one);
    let text: String = name.to_string_lossy().chars().map(|one| if bad(one) { '_' } else { one }).collect();
    let text = text.trim_end_matches([' ', '.']);
    let name = OsString::from(text);
    if check_name(&name).is_ok() {
        return (name, true);
    }
    // Such as `CON`, or nothing at all.
    (OsString::from(format!("_{text}")), true)
}

/// The parts of a path in an archive. `None` if it leads outside.
fn parts(path: &[u8], with_backslash: bool) -> Option<Vec<&[u8]>> {
    let parts = path.split(|byte| *byte == b'/' || with_backslash && *byte == b'\\');
    let parts: Vec<_> = parts.filter(|part| !part.is_empty() && *part != b".").collect();
    (!parts.contains(&&b".."[..])).then_some(parts)
}

/// Where it goes on this system.
fn cleaned(parts: &[&[u8]]) -> PathBuf {
    parts.iter().map(|part| clean(part).0).collect()
}

/// Whether a link in a folder this deep stays inside of the archive. Links can lead through other links, so after the
/// first real name it must not go up again: that would be up from wherever the other link leads.
fn stays_inside(target: &[u8], depth: usize) -> bool {
    if target.is_empty() || target[0] == b'/' || target.contains(&0) {
        return false;
    }
    let parts: Vec<_> = target.split(|byte| *byte == b'/').filter(|part| !part.is_empty() && *part != b".").collect();
    let up = parts.iter().take_while(|part| **part == b"..").count();
    up <= depth && !parts[up..].contains(&&b".."[..])
}

/// What one thing in the archive is.
enum What<'a> {
    Folder,
    File {
        data: &'a mut dyn Read,
        is_program: bool,
        modified: Option<SystemTime>,
    },
    Link(Vec<u8>),
    /// Another name of a file before it.
    Same(Vec<u8>),
}

/// Where everything goes.
struct Into<'a> {
    root: PathBuf,
    progress: &'a Progress,
    show: &'a dyn Fn(),
    /// The mark of a downloaded file. What comes out of it is as dangerous as the archive.
    mark: Option<Vec<u8>>,
    with_backslash: bool,
    /// Progress is counted by what comes out, not by what is read.
    counts_output: bool,
    /// The folders that exist, from the root.
    folders: HashSet<PathBuf>,
    /// Files by their path in the archive, for more names of the same.
    files: HashMap<Vec<u8>, PathBuf>,
    links: Vec<(PathBuf, Vec<u8>)>,
    made: Vec<(PathBuf, Kind, Identity, Content)>,
    spare: u64,
    written: u64,
    problems: Vec<String>,
    more_problems: usize,
    outside: usize,
    renamed: usize,
    special: usize,
    no_mark: bool,
    /// Everything if there is none.
    only: Option<Only>,
}

/// What ends all of it, and not only one file.
type Flow = Result<(), Stop>;

impl Into<'_> {
    /// How many folders at the start of the path are left out. `None` if nobody chose this.
    fn above(&self, parts: &[&[u8]]) -> Option<usize> {
        self.only.as_ref().map_or(Some(0), |only| only.above(&cleaned(parts)))
    }

    /// Whether it has to be read at all.
    fn wants(&self, name: &[u8]) -> bool {
        self.only.is_none() || parts(name, self.with_backslash).is_some_and(|parts| self.above(&parts).is_some())
    }

    fn problem(&mut self, name: &[u8], why: &str) {
        if self.problems.len() < MOST_PROBLEMS {
            self.problems.push(format!("“{}” wasn't extracted: {why}", String::from_utf8_lossy(name)));
        } else {
            self.more_problems += 1;
        }
    }

    fn is_full(&self) -> bool {
        system::free_space(&self.root).is_some_and(|free| free < self.spare)
    }

    /// Something went wrong with the drive, not with the archive.
    fn failed(&self, error: &io::Error) -> Stop {
        if error.kind() == io::ErrorKind::StorageFull || self.is_full() { full() } else { Stop::Failed(cannot(error)) }
    }

    /// Makes the folders of a path, and says where it goes. An error is about this path only.
    fn place(&mut self, parts: &[&[u8]]) -> io::Result<PathBuf> {
        let mut place = PathBuf::new();
        for (at, part) in parts.iter().enumerate() {
            let (name, is_changed) = clean(part);
            place.push(name);
            if at + 1 == parts.len() {
                self.renamed += usize::from(is_changed);
            } else {
                self.folder(&place)?;
            }
        }
        Ok(place)
    }

    fn folder(&mut self, place: &Path) -> io::Result<()> {
        if self.folders.contains(place) {
            return Ok(());
        }
        let path = self.root.join(place);
        match fs::create_dir(literal(&path)) {
            Ok(()) => {
                let who = system::identify(&path)?;
                self.made.push((place.into(), Kind::Folder, who, None));
            }
            // With other capitals. There are no links yet, so it is a real one.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                if !fs::symlink_metadata(literal(&path))?.is_dir() {
                    return Err(io::Error::other("a file has the name of its folder"));
                }
            }
            Err(error) => return Err(error),
        }
        self.folders.insert(place.into());
        Ok(())
    }

    fn add(&mut self, name: &[u8], what: What) -> Flow {
        if self.progress.is_stopped() {
            return Err(Stop::Cancelled);
        }
        let result = self.add_one(name, what);
        self.progress.done.fetch_add(1, Ordering::Relaxed);
        (self.show)();
        result
    }

    fn add_one(&mut self, name: &[u8], what: What) -> Flow {
        let Some(parts) = parts(name, self.with_backslash) else {
            self.outside += 1;
            return Ok(());
        };
        // Such as `./`.
        if parts.is_empty() {
            return Ok(());
        }
        if parts.len() > DEPTH {
            self.problem(name, "it is in too many folders");
            return Ok(());
        }
        let key = parts.join(&b'/');
        let Some(above) = self.above(&parts) else { return Ok(()) };
        let parts = &parts[above..];
        let place = match self.place(parts) {
            Ok(place) => place,
            Err(error) if error.kind() == io::ErrorKind::StorageFull => return Err(full()),
            Err(error) => {
                self.problem(name, &error.to_string());
                return Ok(());
            }
        };
        match what {
            What::Folder => {
                if let Err(error) = self.folder(&place) {
                    self.problem(name, &error.to_string());
                }
                Ok(())
            }
            What::Link(target) => {
                if stays_inside(&target, parts.len() - 1) {
                    self.links.push((place, target));
                } else {
                    self.outside += 1;
                }
                Ok(())
            }
            What::File { data, is_program, modified } => {
                let place = self.file(name, &place, data, is_program, modified)?;
                if let Some(place) = place {
                    self.files.insert(key, place);
                }
                Ok(())
            }
            What::Same(first) => {
                let first = self::parts(&first, self.with_backslash).map(|parts| parts.join(&b'/'));
                let Some(first) = first.and_then(|first| self.files.get(&first)) else {
                    let why = match self.only {
                        Some(_) => "it is another name of a file that wasn't chosen",
                        None => "it is another name of a file that isn't there",
                    };
                    self.problem(name, why);
                    return Ok(());
                };
                let path = self.root.join(first);
                let opened = File::open(literal(&path)).and_then(|file| Ok((file.metadata()?, file)));
                match opened {
                    Ok((data, mut file)) => {
                        #[cfg(unix)]
                        let is_program = std::os::unix::fs::MetadataExt::mode(&data) & 0o111 != 0;
                        #[cfg(not(unix))]
                        let is_program = false;
                        self.file(name, &place, &mut file, is_program, data.modified().ok()).map(|_| ())
                    }
                    Err(error) => Err(self.failed(&error)),
                }
            }
        }
    }

    /// Writes one file, with a number in its name if there are two of the same. `None` if only this one didn't work.
    fn file(
        &mut self,
        name: &[u8],
        place: &Path,
        data: &mut dyn Read,
        is_program: bool,
        modified: Option<SystemTime>,
    ) -> Result<Option<PathBuf>, Stop> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, if is_program { 0o777 } else { 0o666 });
        #[cfg(not(unix))]
        let _ = is_program;
        let opened = with_free_name(place.file_name().unwrap_or_default(), false, true, |name| {
            let place = place.with_file_name(name);
            Ok((options.open(literal(&self.root.join(&place)))?, place))
        });
        let (mut file, place) = match opened {
            Ok(opened) => opened,
            Err(Problem::Other(error)) if error.kind() == io::ErrorKind::StorageFull => return Err(full()),
            Err(problem) => {
                self.problem(name, &problem.explain(&String::from_utf8_lossy(name), ""));
                return Ok(None);
            }
        };
        let path = self.root.join(&place);
        match self.write(&mut file, data)? {
            ControlFlow::Continue(()) => {}
            ControlFlow::Break(why) => {
                drop(file);
                // If that fails, the damaged file mustn't stay.
                patiently(|| Ok(fs::remove_file(literal(&path))?))
                    .map_err(|_| Stop::Failed("A damaged file couldn't be removed.".into()))?;
                self.problem(name, &why);
                return Ok(None);
            }
        }
        // Before the date, because it changes that.
        self.put_mark(&path);
        if let Some(modified) = modified {
            let _ = file.set_modified(modified);
        }
        drop(file);
        let (who, data) = system::look(&path).map_err(|problem| Stop::Failed(problem.explain(&name_of(&path), "")))?;
        self.made.push((place.clone(), Kind::File, who, content(&data)));
        Ok(Some(place))
    }

    fn write(&mut self, file: &mut File, data: &mut dyn Read) -> Result<ControlFlow<String>, Stop> {
        let mut bytes = vec![0; 128 << 10];
        loop {
            if self.progress.is_stopped() {
                return Err(Stop::Cancelled);
            }
            let count = match data.read(&mut bytes) {
                Ok(0) => return Ok(ControlFlow::Continue(())),
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Ok(ControlFlow::Break(format!("the archive is damaged here ({error})"))),
            };
            file.write_all(&bytes[..count]).map_err(|error| self.failed(&error))?;
            if self.counts_output {
                self.progress.bytes.fetch_add(count as u64, Ordering::Relaxed);
            }
            self.written += count as u64;
            if self.written >= LOOK {
                self.written = 0;
                (self.show)();
                if self.is_full() {
                    return Err(full());
                }
            }
        }
    }

    #[cfg(windows)]
    fn put_mark(&mut self, path: &Path) {
        if let Some(mark) = &self.mark
            && fs::write(mark_of(path), mark).is_err()
        {
            self.no_mark = true;
        }
    }

    #[cfg(not(windows))]
    fn put_mark(&mut self, _: &Path) {
        let _ = &self.mark;
    }

    #[cfg(unix)]
    fn make_links(&mut self) {
        use std::os::unix::ffi::OsStrExt;
        for (place, target) in std::mem::take(&mut self.links) {
            let path = self.root.join(&place);
            let made = std::os::unix::fs::symlink(OsStr::from_bytes(&target), &path);
            match made.and_then(|()| system::identify(&path)) {
                Ok(who) => {
                    let content = fs::symlink_metadata(&path).map_or(None, |data| content(&data));
                    self.made.push((place, Kind::Link, who, content));
                }
                Err(error) => self.problem(place.as_os_str().as_bytes(), &error.to_string()),
            }
        }
    }

    /// Windows lets only administrators and developers make links.
    #[cfg(not(unix))]
    fn make_links(&mut self) {
        let count = std::mem::take(&mut self.links).len();
        if count > 0 {
            self.problems
                .push(format!("{} left out, because Windows doesn't let every user make them.", many(count, "link")));
        }
    }

    /// Lines about more than one file.
    fn sum_up(&mut self) {
        if self.outside > 0 {
            let count = many(self.outside, "thing");
            self.problems
                .push(format!("{count} left out, because the path leads out of the archive. That can be an attack."));
        }
        if self.special > 0 {
            self.problems.push(format!(
                "{} left out, because this app doesn't make devices or pipes.",
                many(self.special, "special file")
            ));
        }
        if self.renamed > 0 {
            let count = text::count(self.renamed as u64);
            self.problems.push(format!("Changed in {count} names what this system doesn't allow."));
        }
        if self.no_mark {
            self.problems.push(
                "This drive can't note that the files came from the internet, so Windows won't warn about them.".into(),
            );
        }
        if self.more_problems > 0 {
            self.problems.push(format!("The same for {} more.", text::count(self.more_problems as u64)));
        }
    }
}

fn many(count: usize, what: &str) -> String {
    if count == 1 { format!("One {what} was") } else { format!("{} {what}s were", text::count(count as u64)) }
}

fn full() -> Stop {
    Stop::Failed("There isn't enough space on the drive.".into())
}

fn cannot(error: &io::Error) -> String {
    format!("It can't be extracted here: {error}")
}

fn damaged(error: &dyn std::fmt::Display) -> Stop {
    Stop::Failed(format!("The archive is damaged or of a kind that this app can't read ({error})."))
}

#[cfg(windows)]
fn mark_of(path: &Path) -> OsString {
    let mut mark = literal(path).into_os_string();
    mark.push(":Zone.Identifier");
    mark
}

#[cfg(windows)]
fn read_mark(path: &Path) -> Option<Vec<u8>> {
    let mut mark = Vec::new();
    File::open(mark_of(path)).ok()?.take(64 << 10).read_to_end(&mut mark).ok()?;
    Some(mark)
}

#[cfg(not(windows))]
fn read_mark(_: &Path) -> Option<Vec<u8>> {
    None
}

fn open(path: &Path) -> Result<(File, Format), Stop> {
    let mut file = File::open(literal(path)).map_err(|error| Stop::Failed(format!("It can't be opened: {error}")))?;
    let mut start = Vec::new();
    Read::by_ref(&mut file).take(512).read_to_end(&mut start).map_err(|error| damaged(&error))?;
    file.seek(SeekFrom::Start(0)).map_err(|error| damaged(&error))?;
    let format =
        format(&start, &name_of(path)).ok_or_else(|| Stop::Failed("This isn't a ZIP, 7z or tar archive.".into()))?;
    Ok((file, format))
}

fn open_seven(file: &File, password: &str) -> Result<ArchiveReader<BufReader<File>>, Stop> {
    let open = |password: &str| {
        let mut file = file.try_clone()?;
        file.seek(SeekFrom::Start(0))?;
        ArchiveReader::new_with_memory_limit(BufReader::new(file), Password::from(password), MEMORY_KB as usize)
    };
    match open(password) {
        Ok(seven) => Ok(seven),
        Err(SevenError::PasswordRequired) => Err(Stop::Password { is_wrong: false }),
        Err(_) if !password.is_empty() && matches!(open(""), Err(SevenError::PasswordRequired)) => {
            Err(Stop::Password { is_wrong: true })
        }
        Err(SevenError::MaxMemLimited { .. }) => Err(too_much_memory()),
        Err(error) => Err(damaged(&error)),
    }
}

/// Also if it isn't text.
fn zip_name(zip: &mut ZipArchive<BufReader<File>>, at: usize) -> Vec<u8> {
    if let Some(Ok(name)) = zip.name_for_index(at) {
        return name.as_bytes().to_vec();
    }
    zip.by_index_raw(at).map(|entry| entry.name_raw().to_vec()).unwrap_or_default()
}

/// One thing in an archive, where extracting would put it.
pub(crate) struct Item {
    pub place: PathBuf,
    pub is_dir: bool,
    pub size: u64,
    /// In seconds since 1970.
    pub modified: Option<i64>,
}

/// What is in an archive.
#[derive(Default)]
pub(crate) struct List {
    pub items: Vec<Item>,
    /// Why something is missing.
    pub problem: Option<String>,
    /// Of all paths, which are kept in memory.
    bytes: usize,
    outside: usize,
}

impl List {
    /// `false` if it is full.
    fn add(&mut self, name: &[u8], with_backslash: bool, is_dir: bool, size: u64, modified: Option<i64>) -> bool {
        let Some(parts) = parts(name, with_backslash).filter(|parts| parts.len() <= DEPTH) else {
            self.outside += 1;
            return true;
        };
        if parts.is_empty() {
            return true;
        }
        self.bytes += name.len();
        if self.items.len() >= MOST_ITEMS || self.bytes > MOST_BYTES {
            let count = text::count(self.items.len() as u64);
            self.problem = Some(format!("Only the first {count} things are shown. Extracting gets all."));
            return false;
        }
        self.items.push(Item { place: cleaned(&parts), is_dir, size, modified });
        true
    }
}

const MOST_ITEMS: usize = 1_000_000;
const MOST_BYTES: usize = 256 << 20;

/// Fails once nobody wants it any more. A packed tar has to be read to its end, which can take minutes.
struct Watched<'a, R> {
    inner: R,
    is_stopped: &'a dyn Fn() -> bool,
}

impl<R: Read> Read for Watched<'_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if (self.is_stopped)() { Err(io::Error::other("stopped")) } else { self.inner.read(bytes) }
    }
}

/// Lists what is in an archive, without extracting anything.
pub(crate) fn list(path: &Path, password: &str, is_stopped: &dyn Fn() -> bool) -> Result<List, Stop> {
    let (file, format) = open(path)?;
    let mut list = List::default();
    match format {
        Format::Zip => {
            let mut zip = ZipArchive::new(BufReader::new(file)).map_err(|error| damaged(&error))?;
            for at in 0..zip.len() {
                if is_stopped() {
                    return Err(Stop::Cancelled);
                }
                let name = zip_name(&mut zip, at);
                let entry = zip.by_index_data(at).map_err(|error| damaged(&error))?;
                let is_dir = entry.is_dir() || name.ends_with(b"\\") && entry.size() == 0;
                let modified = entry.last_modified().and_then(from_dos).map(seconds);
                if !list.add(&name, true, is_dir, entry.size(), modified) {
                    break;
                }
            }
        }
        Format::SevenZip => {
            let seven = open_seven(&file, password)?;
            for entry in seven.archive().files.iter().filter(|entry| !entry.is_anti_item) {
                let modified = entry.has_last_modified_date.then(|| seconds(entry.last_modified_date.into()));
                if !list.add(entry.name.as_bytes(), true, entry.is_directory, entry.size, modified) {
                    break;
                }
            }
        }
        Format::Stream(packed) => {
            let result = list_stream(&file, packed, path, &mut list, is_stopped);
            if is_stopped() {
                return Err(Stop::Cancelled);
            }
            result?;
        }
    }
    if list.outside > 0 {
        let count = many(list.outside, "thing");
        list.problem.get_or_insert(format!("{count} left out, because the path leads out of the archive."));
    }
    Ok(list)
}

fn list_stream(
    file: &File,
    packed: Packed,
    path: &Path,
    list: &mut List,
    is_stopped: &dyn Fn() -> bool,
) -> Result<(), Stop> {
    let left = Rc::new(Cell::new(HEADERS));
    if packed == Packed::No {
        // The content is jumped over.
        let mut tar = tar::Archive::new(Limited { inner: BufReader::new(file), left: left.clone() });
        let entries = tar.entries_with_seek().map_err(|error| damaged(&error))?;
        return list_tar(entries, &left, false, list, is_stopped);
    }
    let file = BufReader::with_capacity(128 << 10, Watched { inner: file, is_stopped });
    let mut data = unpacked(file, packed)?;
    let mut start = Vec::new();
    data.by_ref().take(512).read_to_end(&mut start).map_err(|error| damaged(&error))?;
    if start.len() == 512 && is_tar(&start) {
        let data = io::Cursor::new(start).chain(data);
        let mut tar = tar::Archive::new(Limited { inner: data, left: left.clone() });
        let entries = tar.entries().map_err(|error| damaged(&error))?;
        return list_tar(entries, &left, true, list, is_stopped);
    }
    // Nothing says how large it is, except reading all of it.
    let rest = io::copy(&mut data, &mut io::sink()).map_err(|error| damaged(&error))?;
    let modified = fs::metadata(literal(path)).and_then(|data| data.modified()).ok().map(seconds);
    let name = stem_of_single(path.file_name().unwrap_or_default());
    list.add(&name, false, false, start.len() as u64 + rest, modified);
    Ok(())
}

fn list_tar<R: Read>(
    mut entries: tar::Entries<R>,
    left: &Cell<u64>,
    drains: bool,
    list: &mut List,
    is_stopped: &dyn Fn() -> bool,
) -> Result<(), Stop> {
    loop {
        left.set(HEADERS);
        let Some(entry) = entries.next() else { return Ok(()) };
        left.set(u64::MAX);
        let mut entry = match entry {
            Ok(entry) => entry,
            Err(error) if list.items.is_empty() => return Err(damaged(&error)),
            Err(error) => {
                list.problem = Some(format!("The archive is damaged ({error}), so the files after that are missing."));
                return Ok(());
            }
        };
        if is_stopped() {
            return Err(Stop::Cancelled);
        }
        let name = entry.path_bytes().into_owned();
        let header = entry.header();
        let kind = header.entry_type();
        let is_dir = kind.is_dir() || kind.is_file() && name.ends_with(b"/");
        let modified = header.mtime().ok().and_then(|time| i64::try_from(time).ok());
        let is_shown = is_dir
            || kind.is_file()
            || kind.is_contiguous()
            || kind.is_gnu_sparse()
            || kind.is_symlink()
            || kind.is_hard_link();
        if is_shown && !list.add(&name, false, is_dir, entry.size(), modified) {
            return Ok(());
        }
        // Otherwise the rest would count as the next header.
        if drains && let Err(error) = io::copy(&mut entry, &mut io::sink()) {
            list.problem = Some(format!("The archive is damaged ({error}), so the files after that are missing."));
            return Ok(());
        }
    }
}

/// Extracts one archive into a folder, or only some of it. Returns what was made there and what didn't work. Otherwise nothing is left.
pub(crate) fn extract(
    archive: &Chosen,
    into: &Path,
    password: &str,
    only: Option<Only>,
    lists: Option<&Path>,
    progress: &Progress,
    show: &dyn Fn(),
) -> Result<(Vec<Made>, Vec<String>), Stop> {
    let name = archive.path.file_name().unwrap_or_default();
    let (file, format) = open(&archive.path)?;
    let size = file.metadata().map_err(|error| damaged(&error))?.len();
    let free = system::free_space(into);
    let enough = |bytes: u64| match free {
        Some(free) if free < bytes => {
            Err(Stop::Failed(format!("It needs {}, but only {} is free.", text::size(bytes), text::size(free))))
        }
        _ => Ok(()),
    };
    progress.done.store(0, Ordering::Relaxed);
    progress.bytes.store(0, Ordering::Relaxed);
    let start_count = |files: usize, bytes: u64| {
        progress.total.store(files, Ordering::Relaxed);
        progress.total_bytes.store(bytes, Ordering::Relaxed);
    };

    let root = into.join(trash::random_name(0, "extract"));
    let mut target = Into {
        root: root.clone(),
        progress,
        show,
        mark: read_mark(&archive.path),
        with_backslash: !matches!(format, Format::Stream(_)),
        counts_output: !matches!(format, Format::Stream(_)),
        folders: HashSet::new(),
        files: HashMap::new(),
        links: Vec::new(),
        made: Vec::new(),
        spare: free.map_or(0, |free| SPARE.min(free / 20)),
        written: 0,
        problems: Vec::new(),
        more_problems: 0,
        outside: 0,
        renamed: 0,
        special: 0,
        no_mark: false,
        only,
    };
    // Everything that needs no writing comes first, such as asking for the password.
    let mut work: Box<dyn FnMut(&mut Into) -> Flow> = match format {
        Format::Zip => {
            let mut zip = ZipArchive::new(BufReader::new(file)).map_err(|error| damaged(&error))?;
            let (mut bytes, mut count) = (0u64, 0);
            for at in 0..zip.len() {
                if !target.wants(&zip_name(&mut zip, at)) {
                    continue;
                }
                count += 1;
                let entry = zip.by_index_data(at).map_err(|error| damaged(&error))?;
                if entry.encrypted() && password.is_empty() {
                    return Err(Stop::Password { is_wrong: false });
                }
                bytes = bytes.saturating_add(entry.size());
            }
            enough(bytes)?;
            start_count(count, bytes);
            let password = password.to_owned();
            Box::new(move |target| from_zip(&mut zip, &password, target))
        }
        Format::SevenZip => {
            let mut seven = open_seven(&file, password)?;
            let entries = &seven.archive().files;
            let wanted = || entries.iter().filter(|entry| target.wants(entry.name.as_bytes()));
            let is_locked = (0..entries.len()).any(|at| seven.archive().is_file_encrypted(at));
            if is_locked && password.is_empty() {
                return Err(Stop::Password { is_wrong: false });
            }
            let bytes = wanted().fold(0u64, |sum, entry| sum.saturating_add(entry.size));
            enough(bytes)?;
            start_count(wanted().count(), bytes);
            Box::new(move |target| from_seven(&mut seven, is_locked, target))
        }
        Format::Stream(packed) => {
            start_count(0, size);
            let mut file = Some(file);
            let name = stem_of_single(name);
            let modified = archive.modified;
            Box::new(move |target| match file.take() {
                Some(file) => from_stream(file, packed, &name, modified, target),
                None => Ok(()),
            })
        }
    };

    let own_files = |why: String| Stop::Failed(format!("The app can't write its own files: {why}"));
    let mut list = match lists.map(CopyList::extracting) {
        Some(Ok(list)) => list,
        Some(Err(error)) => return Err(own_files(error.to_string())),
        None => return Err(own_files("their folder is missing.".into())),
    };
    let made = list.next(&root, &archive.path).and_then(|()| fs::create_dir(literal(&root)));
    let who = made.and_then(|()| system::identify(&root)).and_then(|who| list.created(&who).map(|()| who));
    let who = match who {
        Ok(who) => who,
        Err(error) => {
            // It is empty, if it is there at all.
            let _ = fs::remove_dir(literal(&root));
            list.finish();
            return Err(match error.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Stop::NoFolder,
                io::ErrorKind::PermissionDenied => {
                    Stop::Failed("You don't have permission to make files in this folder.".into())
                }
                _ => Stop::Failed(cannot(&error)),
            });
        }
    };
    let result = work(&mut target).and_then(|()| {
        target.make_links();
        target.sum_up();
        if target.made.is_empty() {
            let why = match (target.problems.is_empty(), &target.only) {
                (false, _) => target.problems.join("\n"),
                (true, None) => "The archive is empty.".into(),
                (true, Some(_)) => "It isn't in the archive any more.".into(),
            };
            return Err(Stop::Failed(why));
        }
        finish(&mut target, &who, into, &stem(name), archive)
    });
    drop(work);
    // What is left of the folder: all of it, or nothing, or it is empty.
    if let Err(problem) = remove(&root, &who) {
        list.keep();
        target.problems.push(format!(
            "The temporary folder {} couldn't be removed yet ({}). The app offers it at its next start.",
            root.display(),
            problem.explain(&name_of(&root), "")
        ));
    }
    list.finish();
    result.map(|made| (made, target.problems))
}

/// Removes a folder of ours with everything in it. Links in it are removed, and not followed.
pub(crate) fn remove(root: &Path, who: &Identity) -> Result<(), Problem> {
    match system::identify(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(now) if now != *who => Err(Problem::Replaced),
        Ok(_) => patiently(|| Ok(fs::remove_dir_all(literal(root))?)),
    }
}

/// Waits until everything is on the disk, and then gives it its real name in one step.
fn finish(target: &mut Into, who: &Identity, into: &Path, stem: &OsStr, archive: &Chosen) -> Result<Vec<Made>, Stop> {
    let files: Vec<_> =
        target.made.iter().filter(|made| made.1 == Kind::File).map(|made| target.root.join(&made.0)).collect();
    let files: Vec<_> = files.iter().map(PathBuf::as_path).collect();
    // On Windows one by one, so that it can be stopped in between.
    for some in files.chunks(if cfg!(windows) { 256 } else { usize::MAX }) {
        if target.progress.is_stopped() {
            return Err(Stop::Cancelled);
        }
        system::write_through(some).map_err(|error| target.failed(&error))?;
    }
    if target.progress.is_stopped() {
        return Err(Stop::Cancelled);
    }
    if target.only.is_some() {
        return finish_each(target, into, archive);
    }
    let is_top = |place: &Path| place.components().count() == 1;
    let mut tops = target.made.iter().filter(|made| is_top(&made.0));
    let single = tops.next().filter(|_| tops.next().is_none());
    let result = match single {
        // No folder around a single one.
        Some((place, kind, who, _)) => with_free_name(place.as_os_str(), *kind == Kind::Folder, true, |name| {
            let path = into.join(name);
            patiently(|| system::rename(&target.root.join(place), &path, who, None)).map(|(who, _)| (path, who))
        }),
        None => with_free_name(stem, true, true, |name| {
            let path = into.join(name);
            patiently(|| system::rename(&target.root, &path, who, None)).map(|(who, _)| (path, who))
        }),
    };
    let (top, top_who) = result.map_err(|problem| Stop::Failed(problem.explain(&stem.to_string_lossy(), "")))?;
    let mut made = Vec::with_capacity(target.made.len() + 1);
    if single.is_none() {
        made.push(Made::extracted(&archive.path, (top.clone(), top_who.clone(), None), Kind::Folder, true));
    }
    for (place, kind, who, content) in &target.made {
        let is_first = single.is_some() && is_top(place);
        let (path, who) = match single {
            Some((first, ..)) => match place.strip_prefix(first) {
                Ok(rest) if rest.as_os_str().is_empty() => (top.clone(), top_who.clone()),
                Ok(rest) => (top.join(rest), who.clone()),
                Err(_) => (top.clone(), who.clone()),
            },
            None => (top.join(place), who.clone()),
        };
        made.push(Made::extracted(&archive.path, (path, who, *content), *kind, is_first));
    }
    Ok(made)
}

/// Without a folder around them, because only some things were chosen. Each one gets its real name in one step.
fn finish_each(target: &mut Into, into: &Path, archive: &Chosen) -> Result<Vec<Made>, Stop> {
    let mut moved = HashMap::new();
    let mut problems = Vec::new();
    for (place, kind, who, _) in target.made.iter().filter(|made| made.0.components().count() == 1) {
        let result = with_free_name(place.as_os_str(), *kind == Kind::Folder, true, |name| {
            let path = into.join(name);
            patiently(|| system::rename(&target.root.join(place), &path, who, None)).map(|(who, _)| (path, who))
        });
        match result {
            Ok(top) => drop(moved.insert(place.clone(), top)),
            Err(problem) => problems.push(problem.explain(&place.to_string_lossy(), "")),
        }
    }
    if moved.is_empty() {
        return Err(Stop::Failed(problems.join("\n")));
    }
    target.problems.append(&mut problems);
    let made = target.made.iter().filter_map(|(place, kind, who, content)| {
        let first = PathBuf::from(place.components().next()?.as_os_str());
        let (top, top_who) = moved.get(&first)?;
        let is_first = *place == first;
        let path = if is_first { top.clone() } else { top.join(place.strip_prefix(&first).ok()?) };
        let who = if is_first { top_who.clone() } else { who.clone() };
        Some(Made::extracted(&archive.path, (path, who, *content), *kind, is_first))
    });
    Ok(made.collect())
}

fn too_much_memory() -> Stop {
    Stop::Failed("It needs more than 1 GB of memory to extract, which this app doesn't allow.".into())
}

fn from_zip(zip: &mut ZipArchive<BufReader<File>>, password: &str, target: &mut Into) -> Flow {
    for at in 0..zip.len() {
        // Read before the entry borrows the archive.
        let shown = zip_name(zip, at);
        if !target.wants(&shown) {
            continue;
        }
        let options = ZipReadOptions::new().password((!password.is_empty()).then_some(password.as_bytes()));
        let mut entry = match zip.by_index_with_options(at, options) {
            Ok(entry) => entry,
            Err(ZipError::InvalidPassword) => return Err(Stop::Password { is_wrong: true }),
            Err(error) => {
                target.problem(&shown, &format!("this app can't read it ({error})"));
                target.progress.done.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };
        let name = shown;
        let mode = entry.unix_mode().unwrap_or(0);
        let modified = entry.last_modified().and_then(from_dos);
        // Some programs write folders with a backslash.
        if entry.is_dir() || name.ends_with(b"\\") && entry.size() == 0 {
            target.add(&name, What::Folder)?;
        } else if entry.is_symlink() {
            add_link(&name, &mut entry, target)?;
        } else {
            let before = target.problems.len() + target.more_problems;
            let is_locked = entry.encrypted();
            target.add(&name, What::File { data: &mut entry, is_program: mode & 0o111 != 0, modified })?;
            // The old encryption only notices most of the wrong ones at once.
            let is_first = target.made.iter().all(|made| made.1 == Kind::Folder);
            if is_locked && is_first && target.problems.len() + target.more_problems > before {
                return Err(Stop::Password { is_wrong: true });
            }
        }
    }
    Ok(())
}

fn add_link(name: &[u8], data: &mut dyn Read, target: &mut Into) -> Flow {
    let mut link = Vec::new();
    match data.take(LONGEST_LINK).read_to_end(&mut link) {
        Ok(_) => target.add(name, What::Link(link)),
        Err(error) => {
            target.problem(name, &format!("the archive is damaged here ({error})"));
            Ok(())
        }
    }
}

fn from_seven(seven: &mut ArchiveReader<BufReader<File>>, is_locked: bool, target: &mut Into) -> Flow {
    let mut flow = Ok(());
    let needed = needed(seven.archive(), target);
    let result = seven.for_each_entries_with_decision(|entry, data| {
        // The upper half is from Unix, if this is set.
        let mode = if entry.windows_attributes & 0x8000 != 0 { entry.windows_attributes >> 16 } else { 0 };
        let before = target.problems.len() + target.more_problems;
        let name = entry.name.as_bytes();
        if !target.wants(name) {
            // The rest of the block is only read if something in it is wanted.
            let is_needed = needed.contains(&entry.name);
            return Ok(if is_needed { EntryDecision::Continue } else { EntryDecision::SkipBlock });
        }
        flow = if entry.is_anti_item {
            // Means "delete this", which we don't.
            Ok(())
        } else if entry.is_directory {
            target.add(name, What::Folder)
        } else if mode & 0o170_000 == 0o120_000 {
            add_link(name, data, target)
        } else {
            let modified = entry.has_last_modified_date.then(|| SystemTime::from(entry.last_modified_date));
            target.add(name, What::File { data, is_program: mode & 0o111 != 0, modified })
        };
        if flow.is_err() {
            return Ok(EntryDecision::Stop);
        }
        if target.problems.len() + target.more_problems == before {
            return Ok(EntryDecision::Continue);
        }
        if is_locked && target.made.iter().all(|made| made.1 == Kind::Folder) {
            flow = Err(Stop::Password { is_wrong: true });
            return Ok(EntryDecision::Stop);
        }
        // What comes after it in the same block needs it, too.
        Ok(EntryDecision::Continue)
    });
    flow?;
    let nothing = target.made.iter().all(|made| made.1 == Kind::Folder);
    match result {
        Ok(()) => Ok(()),
        Err(SevenError::PasswordRequired) => Err(Stop::Password { is_wrong: false }),
        Err(SevenError::MaybeBadPassword(_)) if nothing => Err(Stop::Password { is_wrong: true }),
        Err(_) if is_locked && nothing => Err(Stop::Password { is_wrong: true }),
        Err(SevenError::MaxMemLimited { .. }) if nothing => Err(too_much_memory()),
        Err(error) if nothing => Err(damaged(&error)),
        Err(error) => {
            target.problems.push(ends_early(&error));
            Ok(())
        }
    }
}

/// The names that come before something wanted in the same block, because a block can only be read from its start.
fn needed(archive: &sevenz_rust2::Archive, target: &Into) -> HashSet<String> {
    if target.only.is_none() {
        return HashSet::new();
    }
    let mut needed = HashSet::new();
    let mut wanted = HashSet::new();
    for (entry, block) in archive.files.iter().zip(&archive.stream_map.file_block_index).rev() {
        if target.wants(entry.name.as_bytes()) {
            wanted.insert(*block);
        }
        if wanted.contains(block) {
            needed.insert(entry.name.clone());
        }
    }
    needed
}

fn ends_early(error: &dyn std::fmt::Display) -> String {
    format!("The archive is damaged ({error}), so the files after that are missing.")
}

/// Counts what is read, for the progress.
struct Counted<'a> {
    file: File,
    progress: &'a Progress,
}

impl Read for Counted<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let count = self.file.read(bytes)?;
        self.progress.bytes.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }
}

/// Fails if more is read than allowed. For the headers of a tar, which are kept in memory.
struct Limited<R> {
    inner: R,
    left: Rc<Cell<u64>>,
}

impl<R: Read> Read for Limited<R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let left = self.left.get();
        if left == 0 && !bytes.is_empty() {
            return Err(io::Error::other("the name of a file is too long"));
        }
        let most = bytes.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let count = self.inner.read(&mut bytes[..most])?;
        self.left.set(left - count as u64);
        Ok(count)
    }
}

impl<R: Seek> Seek for Limited<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.inner.seek(to)
    }
}

/// The name of a single packed file: without the last end.
fn stem_of_single(name: &OsStr) -> Vec<u8> {
    Path::new(name).file_stem().unwrap_or(name).as_encoded_bytes().to_vec()
}

fn unpacked<'a>(file: BufReader<impl Read + 'a>, packed: Packed) -> Result<Box<dyn Read + 'a>, Stop> {
    Ok(match packed {
        Packed::No => Box::new(file),
        Packed::Gzip => Box::new(flate2::bufread::MultiGzDecoder::new(file)),
        Packed::Bzip2 => Box::new(bzip2::bufread::MultiBzDecoder::new(file)),
        Packed::Xz => Box::new(lzma_rust2::XzReader::new_mem_limit(file, true, MEMORY_KB)),
        Packed::Zstd => {
            let mut data = zstd::stream::read::Decoder::with_buffer(file).map_err(|error| damaged(&error))?;
            data.window_log_max(30).map_err(|error| damaged(&error))?;
            Box::new(data)
        }
    })
}

fn from_stream(file: File, packed: Packed, name: &[u8], modified: Option<i64>, target: &mut Into) -> Flow {
    let progress = target.progress;
    let file = BufReader::with_capacity(128 << 10, Counted { file, progress });
    let mut data = unpacked(file, packed)?;
    let mut start = Vec::new();
    data.by_ref().take(512).read_to_end(&mut start).map_err(|error| damaged(&error))?;
    let is_all = start.len() < 512;
    let is_tar = is_tar(&start) || packed == Packed::No;
    let mut data = io::Cursor::new(start).chain(data);
    if !is_tar || is_all && packed != Packed::No {
        let modified = modified.and_then(from_seconds);
        return target.add(name, What::File { data: &mut data, is_program: false, modified });
    }
    from_tar(data, target)
}

fn from_tar(data: impl Read, target: &mut Into) -> Flow {
    let left = Rc::new(Cell::new(HEADERS));
    let mut tar = tar::Archive::new(Limited { inner: data, left: left.clone() });
    let mut entries = tar.entries().map_err(|error| damaged(&error))?;
    loop {
        left.set(HEADERS);
        let Some(entry) = entries.next() else { break };
        // From here on it is the content, which goes to the drive.
        left.set(u64::MAX);
        let mut entry = match entry {
            Ok(entry) => entry,
            Err(error) if target.made.is_empty() => return Err(damaged(&error)),
            Err(error) => {
                target.problems.push(tar_ends_early(&error));
                return Ok(());
            }
        };
        let name = entry.path_bytes().into_owned();
        let link = entry.link_name_bytes().map(|link| link.into_owned()).unwrap_or_default();
        let header = entry.header();
        let is_program = header.mode().is_ok_and(|mode| mode & 0o111 != 0);
        let modified = header.mtime().ok().and_then(|time| from_seconds(i64::try_from(time).ok()?));
        let kind = header.entry_type();
        match kind {
            _ if !target.wants(&name) => {}
            _ if kind.is_dir() || kind.is_file() && name.ends_with(b"/") => target.add(&name, What::Folder)?,
            _ if kind.is_file() || kind.is_contiguous() || kind.is_gnu_sparse() => {
                target.add(&name, What::File { data: &mut entry, is_program, modified })?;
            }
            _ if kind.is_symlink() => target.add(&name, What::Link(link))?,
            _ if kind.is_hard_link() => target.add(&name, What::Same(link))?,
            _ if kind.is_pax_global_extensions() => {}
            _ => target.special += 1,
        }
        // Otherwise the rest would count as the next header.
        if let Err(error) = io::copy(&mut entry, &mut io::sink()) {
            target.problems.push(tar_ends_early(&error));
            return Ok(());
        }
    }
    // The checksum of the packed data comes after the end of the tar.
    left.set(u64::MAX);
    let mut rest = tar.into_inner().inner;
    let mut bytes = vec![0; 128 << 10];
    loop {
        if target.progress.is_stopped() {
            return Err(Stop::Cancelled);
        }
        match rest.read(&mut bytes) {
            Ok(0) => return Ok(()),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                target.problems.push(format!("The archive is damaged ({error}), so any of these files can be wrong."));
                return Ok(());
            }
        }
    }
}

fn from_seconds(seconds: i64) -> Option<SystemTime> {
    let apart = Duration::from_secs(seconds.unsigned_abs());
    if seconds < 0 { UNIX_EPOCH.checked_sub(apart) } else { UNIX_EPOCH.checked_add(apart) }
}

fn from_dos(date: zip::DateTime) -> Option<SystemTime> {
    from_local(
        (date.year().into(), date.month().into(), date.day().into()),
        [date.hour().into(), date.minute().into(), date.second().into()],
    )
}

/// ZIP has the time of the clock on the wall where it was made. Taken as that of this place, like other programs do.
fn from_local((year, month, day): (i64, i64, i64), [hour, minute, second]: [i64; 3]) -> Option<SystemTime> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days since 1970, after Howard Hinnant's "days_from_civil". Years begin in March, so leap days come last.
    let year = if month <= 2 { year - 1 } else { year };
    let (era, month) = (year.div_euclid(400), (month + 9) % 12);
    let of_era = year.rem_euclid(400);
    let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + (153 * month + 2) / 5 + day - 1 - 719_468;
    let there = days * 86_400 + hour * 3600 + minute * 60 + second;
    let apart = crate::process::local_time(there) - there;
    from_seconds(there - apart)
}

/// Unlike the others, a tar has no checksum for each file.
fn tar_ends_early(error: &dyn std::fmt::Display) -> String {
    format!("The archive is damaged ({error}). Files after that are missing, and those before it can be wrong.")
}
