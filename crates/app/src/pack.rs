//! Makes archives: ZIP, 7z and tar.zst.
//!
//! What goes in is never changed. The archive is written under a temporary name, and gets its real one in one step when
//! it is complete and on the disk. It never takes the place of something else. What can't be read is left out, and said.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

use sevenz_rust2::encoder_options::{AesEncoderOptions, Lzma2Options};
use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderConfiguration, EncoderMethod, NtTime, Password, SourceReader};

use crate::actions::{Problem, content, patiently, system};
use crate::archive::Stop;
use crate::copy::{Kind, Made, numbered, with_free_name};
use crate::folder::{literal, seconds};
use crate::jobs::Progress;
use crate::rename::name_of;
use crate::trash::{self, Chosen};
use crate::unfinished::CopyList;
use crate::{process, zipping};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Zip,
    SevenZip,
    TarZst,
}

impl Format {
    pub const ALL: [Self; 3] = [Self::Zip, Self::SevenZip, Self::TarZst];

    pub fn ending(self) -> &'static str {
        match self {
            Self::Zip => ".zip",
            Self::SevenZip => ".7z",
            Self::TarZst => ".tar.zst",
        }
    }

    pub fn can_lock(self) -> bool {
        self != Self::TarZst
    }
}

/// What to make.
pub struct Order {
    pub chosen: Vec<Chosen>,
    pub into: PathBuf,
    /// Without the ending.
    pub name: String,
    pub format: Format,
    /// Empty for none.
    pub password: String,
}

/// How much is read at once, and compressed by one core in a ZIP.
pub(crate) const PART: usize = 1 << 20;
/// A core compresses this much on its own for 7z. More would be smaller, but needs more memory.
const SEVEN_PART: u64 = 16 << 20;
/// What a core needs for that: the part, the result, and a dictionary with its index.
const SEVEN_MEMORY: u64 = 150 << 20;
const MOST_PROBLEMS: usize = 200;

/// Trying to compress these again only takes time. Mostly pictures, sound, video, and documents that are ZIP files.
const PACKED: [&str; 62] = [
    "zip", "7z", "rar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "zst", "tzst", "lz4", "br", "cab", "jpg", "jpeg",
    "png", "gif", "webp", "heic", "heif", "avif", "jxl", "mp3", "m4a", "aac", "ogg", "opus", "flac", "wma", "ape",
    "mp4", "m4v", "mkv", "webm", "mov", "avi", "wmv", "mpg", "mpeg", "ts", "m2ts", "flv", "3gp", "docx", "xlsx",
    "pptx", "odt", "ods", "odp", "epub", "jar", "apk", "appx", "msix", "xpi", "whl", "nupkg", "deb", "rpm", "woff",
    "woff2",
];

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum What {
    Folder,
    File,
    Link(Vec<u8>),
}

/// One thing that goes in.
pub(crate) struct Source {
    path: PathBuf,
    /// In the archive, with `/`.
    pub(crate) name: Vec<u8>,
    pub(crate) what: What,
    size: u64,
    modified: Option<SystemTime>,
    /// Type and rights, as Unix has them.
    pub(crate) mode: u32,
    /// Compressed already.
    pub(crate) is_packed: bool,
}

impl Source {
    #[cfg(test)]
    pub(crate) fn folder(name: &str) -> Self {
        let (path, name) = (PathBuf::new(), name.as_bytes().to_vec());
        Self { path, name, what: What::Folder, size: 0, modified: None, mode: 0o040_755, is_packed: false }
    }

    pub(crate) fn seconds(&self) -> i64 {
        self.modified.map_or(0, seconds)
    }
}

/// Why the archive isn't finished.
#[derive(Debug)]
pub(crate) enum Bad {
    Stopped,
    /// The other side ended, and knows why.
    Ended,
    /// A source can't be read to its end. Because it is partly in there, all starts again without it.
    Source,
    /// Something with the archive itself.
    Io(io::Error),
}

/// What all threads use.
pub(crate) struct Shared<'a> {
    progress: &'a Progress,
    lines: Mutex<Lines>,
    /// For the library of 7z.
    stop: Arc<AtomicBool>,
}

/// What didn't go in, or not as it should.
#[derive(Default)]
struct Lines {
    left_out: HashMap<usize, String>,
    changed: HashSet<usize>,
    /// The one that broke the last try.
    broken: Option<usize>,
}

impl<'b> Shared<'b> {
    pub(crate) fn new(progress: &'b Progress) -> Self {
        Self { progress, lines: Mutex::default(), stop: Arc::default() }
    }

    fn lines(&self) -> std::sync::MutexGuard<'_, Lines> {
        self.lines.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.progress.is_stopped()
    }

    pub(crate) fn one_done(&self) {
        self.progress.done.fetch_add(1, Ordering::Relaxed);
    }

    fn is_out(&self, at: usize) -> bool {
        self.lines().left_out.contains_key(&at)
    }

    /// `None` if it can't be opened. Then it is left out.
    pub(crate) fn open<'a, S: Fn()>(&'a self, at: usize, source: &'a Source, show: S) -> Option<Reader<'a, S>> {
        if self.is_out(at) {
            return None;
        }
        let opened = File::open(literal(&source.path)).and_then(|file| Ok((file.metadata()?, file)));
        match opened {
            Ok((data, file)) if data.is_file() => Some(Reader {
                shared: self,
                at,
                show,
                file: Some(file),
                left: data.len(),
                modified: data.modified().ok(),
                part: Vec::new(),
                used: 0,
            }),
            Ok(_) => {
                self.lines().left_out.insert(at, "it isn't a normal file any more".into());
                None
            }
            Err(error) => {
                self.lines().left_out.insert(at, why(&error));
                None
            }
        }
    }
}

fn why(error: &io::Error) -> String {
    #[cfg(windows)]
    const IN_USE: [i32; 2] = [32, 33];
    #[cfg(windows)]
    if error.raw_os_error().is_some_and(|code| IN_USE.contains(&code)) {
        return "another program is using it".into();
    }
    match error.kind() {
        io::ErrorKind::NotFound => "it isn't there any more".into(),
        io::ErrorKind::PermissionDenied => "you don't have permission to read it".into(),
        _ => format!("it can't be read ({error})"),
    }
}

/// Reads exactly as much of a file as it had when it was opened.
pub(crate) struct Reader<'a, S> {
    shared: &'a Shared<'a>,
    at: usize,
    show: S,
    file: Option<File>,
    left: u64,
    modified: Option<SystemTime>,
    part: Vec<u8>,
    used: usize,
}

impl<S: Fn()> Reader<'_, S> {
    /// How much there is still to read.
    pub(crate) fn left(&self) -> u64 {
        self.left
    }

    /// The next part. Only the last one is shorter than wanted.
    pub(crate) fn part(&mut self, size: usize) -> Result<Vec<u8>, Bad> {
        if self.shared.is_stopped() {
            return Err(Bad::Stopped);
        }
        let mut data = vec![0; size.min(usize::try_from(self.left).unwrap_or(usize::MAX))];
        let result = match &mut self.file {
            Some(file) => file.read_exact(&mut data),
            None => Ok(()),
        };
        if let Err(error) = result {
            let why = match error.kind() {
                io::ErrorKind::UnexpectedEof => "another program made it shorter meanwhile".into(),
                _ => why(&error),
            };
            let mut lines = self.shared.lines();
            lines.left_out.insert(self.at, why);
            lines.broken = Some(self.at);
            return Err(Bad::Source);
        }
        self.left -= data.len() as u64;
        self.shared.progress.bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
        (self.show)();
        if self.left == 0
            && let Some(file) = self.file.take()
            && file.metadata().is_ok_and(|now| now.modified().ok() != self.modified)
        {
            self.shared.lines().changed.insert(self.at);
        }
        Ok(data)
    }
}

impl<S: Fn()> Read for Reader<'_, S> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.used == self.part.len() {
            // Its memory isn't needed any longer.
            self.part = Vec::new();
            self.used = 0;
            if self.left > 0 {
                self.part = self.part(PART).map_err(|_| io::Error::other("stopped"))?;
            }
        }
        let count = bytes.len().min(self.part.len() - self.used);
        bytes[..count].copy_from_slice(&self.part[self.used..self.used + count]);
        self.used += count;
        Ok(count)
    }
}

/// Finds everything that goes in, with folders before what is in them.
fn scan(order: &Order, progress: &Progress, problems: &mut Problems) -> Vec<Source> {
    let mut sources = Vec::new();
    let mut names = HashSet::new();
    for one in trash::outermost(&order.chosen) {
        let Some(name) = one.path.file_name() else {
            problems.out(&one.path, "it is a whole drive");
            continue;
        };
        // Search results can have the same name.
        let mut own = name.to_owned();
        let mut number = 2;
        while !names.insert(own.to_string_lossy().to_lowercase()) {
            own = numbered(name, number, one.is_dir);
            number += 1;
        }
        let mut open = vec![(one.path.clone(), own.as_encoded_bytes().to_vec())];
        while let Some((path, name)) = open.pop() {
            if progress.is_stopped() {
                return sources;
            }
            let source = match look(&path, name, order.format) {
                Ok(source) => source,
                Err(why) => {
                    problems.out(&path, &why);
                    continue;
                }
            };
            if source.what == What::Folder {
                match fs::read_dir(literal(&path)).and_then(|entries| entries.collect::<Result<Vec<_>, _>>()) {
                    Ok(entries) => {
                        let mut names: Vec<_> = entries.iter().map(|entry| entry.file_name()).collect();
                        // The last one is taken first.
                        names.sort_by(|a, b| b.cmp(a));
                        open.extend(names.iter().map(|name| {
                            let inside = [&source.name[..], b"/", name.as_encoded_bytes()].concat();
                            (path.join(name), inside)
                        }));
                    }
                    Err(error) => problems.out(&path, &why(&error)),
                }
            }
            sources.push(source);
        }
    }
    sources
}

fn look(path: &Path, name: Vec<u8>, format: Format) -> Result<Source, String> {
    let is_text = std::str::from_utf8(&name).is_ok();
    if !is_text && (cfg!(windows) || format != Format::TarZst) {
        return Err("its name can't be written in this kind of archive".into());
    }
    if name.len() > 30_000 {
        return Err("its path is too long".into());
    }
    let (_, data) = system::look(path).map_err(|problem| match problem {
        Problem::Other(error) => why(&error),
        problem => problem.explain(&name_of(path), ""),
    })?;
    let kind = data.file_type();
    let what = match () {
        () if kind.is_symlink() => What::Link(target(path)?),
        () if kind.is_dir() => What::Folder,
        () if kind.is_file() => What::File,
        () => return Err("it isn't a normal file".into()),
    };
    #[cfg(unix)]
    let mode = std::os::unix::fs::MetadataExt::mode(&data);
    #[cfg(not(unix))]
    let mode = if what == What::Folder { 0o040_755 } else { 0o100_644 };
    let ending = path.extension().map(|ending| ending.to_string_lossy().to_lowercase());
    Ok(Source {
        path: path.into(),
        name,
        size: if what == What::File { data.len() } else { 0 },
        what,
        modified: data.modified().ok(),
        mode,
        is_packed: ending.is_some_and(|ending| PACKED.contains(&&ending[..])),
    })
}

#[cfg(unix)]
fn target(path: &Path) -> Result<Vec<u8>, String> {
    fs::read_link(path).map(|target| target.into_os_string().into_encoded_bytes()).map_err(|error| why(&error))
}

/// They lead to a place on this PC, and only administrators could extract them.
#[cfg(not(unix))]
fn target(_: &Path) -> Result<Vec<u8>, String> {
    Err("it is a link".into())
}

#[derive(Default)]
struct Problems {
    lines: Vec<String>,
    /// How many things aren't in the archive.
    out: usize,
}

impl Problems {
    fn out(&mut self, path: &Path, why: &str) {
        self.out += 1;
        if self.lines.len() < MOST_PROBLEMS {
            self.lines.push(format!("“{}” isn't in the archive: {why}", name_of(path)));
        }
    }
}

/// Returns the archive, how many files are in it, and what didn't work. If it fails, nothing is left.
pub(crate) fn pack(
    order: &Order,
    lists: Option<&Path>,
    progress: &Progress,
    show: &dyn Fn(),
) -> Result<(Made, Vec<String>), Stop> {
    let mut problems = Problems::default();
    let sources = scan(order, progress, &mut problems);
    if progress.is_stopped() {
        return Err(Stop::Cancelled);
    }
    if sources.is_empty() {
        return Err(Stop::Failed(problems.lines.join("\n")));
    }

    let own_files = |why: String| Stop::Failed(format!("The app can't write its own files: {why}"));
    let mut list = match lists.map(CopyList::packing) {
        Some(Ok(list)) => list,
        Some(Err(error)) => return Err(own_files(error.to_string())),
        None => return Err(own_files("their folder is missing.".into())),
    };
    let temporary = order.into.join(trash::random_name(0, "pack"));
    let made = list
        .next(&temporary, &sources[0].path)
        .and_then(|()| OpenOptions::new().read(true).write(true).create_new(true).open(literal(&temporary)));
    let file = match made {
        Ok(file) => file,
        Err(error) => {
            list.finish();
            return Err(match error.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => Stop::NoFolder,
                io::ErrorKind::PermissionDenied => {
                    Stop::Failed("You don't have permission to make files in this folder.".into())
                }
                _ => cannot(&error),
            });
        }
    };
    let who = system::identify(&temporary).and_then(|who| list.created(&who).map(|()| who));
    let who = match who {
        Ok(who) => who,
        Err(error) => {
            drop(file);
            let _ = fs::remove_file(literal(&temporary));
            list.finish();
            return Err(cannot(&error));
        }
    };

    let shared = Shared::new(progress);
    let written = write(file, &sources, order, &shared, show);
    let lines = shared.lines.into_inner().unwrap_or_else(|error| error.into_inner());
    let mut out: Vec<_> = lines.left_out.iter().collect();
    out.sort();
    out.iter().for_each(|(at, why)| problems.out(&sources[**at].path, why));
    let is_nothing = out.len() == sources.len();
    let result = written.and_then(|()| {
        if is_nothing {
            return Err(Stop::Failed(problems.lines.join("\n")));
        }
        system::write_through(&[&temporary]).map_err(|error| cannot(&error))?;
        if progress.is_stopped() {
            return Err(Stop::Cancelled);
        }
        let named = with_free_name(OsStr::new(&order.name), true, true, |name| {
            let mut name = OsString::from(name);
            name.push(order.format.ending());
            let path = order.into.join(name);
            patiently(|| system::rename(&temporary, &path, &who, None)).map(|(who, _)| (path, who))
        });
        named.map_err(|problem| Stop::Failed(problem.explain(&order.name, &order.name)))
    });
    let (path, who) = match result {
        Ok(done) => done,
        Err(stop) => {
            list.remove(&temporary, &who);
            list.finish();
            return Err(stop);
        }
    };
    list.finish();
    let data = fs::symlink_metadata(literal(&path)).ok();
    let made = Made::extracted(&sources[0].path, (path, who, data.as_ref().and_then(content)), Kind::File, true);
    for at in lines.changed.iter().filter(|at| !lines.left_out.contains_key(at)).take(MOST_PROBLEMS) {
        let name = name_of(&sources[*at].path);
        problems.lines.push(format!("“{name}” changed while it was read, so what is in the archive can be damaged."));
    }
    let listed = problems.out.min(MOST_PROBLEMS);
    if problems.out > listed {
        problems.lines.push("There are more, but the list would be too long.".into());
    }
    Ok((made, problems.lines))
}

fn cannot(error: &io::Error) -> Stop {
    Stop::Failed(match error.kind() {
        io::ErrorKind::StorageFull => "There isn't enough space on the drive.".into(),
        io::ErrorKind::FileTooLarge => "The archive is too large for this drive.".into(),
        _ => format!("It can't be written: {error}"),
    })
}

/// Tries again without a file that turned out to be unreadable halfway.
fn write(mut file: File, sources: &[Source], order: &Order, shared: &Shared, show: &dyn Fn()) -> Result<(), Stop> {
    let progress = shared.progress;
    let count = sources.iter().filter(|one| one.what != What::Folder).count();
    let is_solid = order.format == Format::SevenZip;
    if is_solid {
        // There, one that can't be opened would be noticed too late, and break all of it.
        for (at, source) in sources.iter().enumerate().filter(|(_, one)| one.what == What::File) {
            if shared.is_stopped() {
                return Err(Stop::Cancelled);
            }
            shared.open(at, source, || {});
        }
    }
    loop {
        progress.done.store(0, Ordering::Relaxed);
        progress.bytes.store(0, Ordering::Relaxed);
        // The library for 7z doesn't tell which file it is at.
        progress.total.store(if is_solid { 0 } else { count }, Ordering::Relaxed);
        progress.total_bytes.store(sources.iter().map(|one| one.size).sum(), Ordering::Relaxed);
        shared.lines().broken = None;
        shared.lines().changed.clear();
        file.seek(SeekFrom::Start(0)).and_then(|_| file.set_len(0)).map_err(|error| cannot(&error))?;
        // Dropping it would write the rest without telling whether that worked, so each way flushes it.
        let out = BufWriter::with_capacity(PART, &file);
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        let result = match order.format {
            Format::Zip => zipping::write(out, sources, &order.password, threads, shared, show).and_then(flush),
            Format::SevenZip => write_seven(out, sources, &order.password, threads, shared, show),
            Format::TarZst => write_tar(out, sources, threads, shared, show),
        };
        let broken = shared.lines().broken;
        return match result {
            Ok(()) => Ok(()),
            _ if shared.is_stopped() => Err(Stop::Cancelled),
            // Each time, there is one less.
            Err(_) if broken.is_some() => continue,
            Err(Bad::Io(error)) => Err(cannot(&error)),
            Err(why) => Err(Stop::Failed(format!("It can't be written: {why:?}"))),
        };
    }
}

fn flush<W: Write>(mut out: W) -> Result<(), Bad> {
    out.flush().map_err(Bad::Io)
}

fn write_seven<W: Write + Seek>(
    out: W,
    sources: &[Source],
    password: &str,
    threads: usize,
    shared: &Shared,
    show: &dyn Fn(),
) -> Result<(), Bad> {
    // The reason is inside, if the drive is the problem.
    let bad = |error: sevenz_rust2::Error| match error {
        sevenz_rust2::Error::Io(error, _) => Bad::Io(error),
        error => Bad::Io(io::Error::other(error.to_string())),
    };
    let memory = process::free_memory().map_or(4, |free| free / 2 / SEVEN_MEMORY);
    let threads = threads.min(usize::try_from(memory).unwrap_or(1)).clamp(1, 64) as u32;
    let mut seven = ArchiveWriter::new(out).map_err(bad)?;
    let lock = (!password.is_empty()).then(|| AesEncoderOptions::new(Password::from(password)));
    let entry = |source: &Source| {
        // In UTF-8, as `look` made sure.
        let name = String::from_utf8_lossy(&source.name);
        let is_dir = source.what == What::Folder;
        let mut entry = if is_dir { ArchiveEntry::new_directory(&name) } else { ArchiveEntry::new_file(&name) };
        if let Some(time) = source.modified.and_then(|time| NtTime::try_from(time).ok()) {
            (entry.has_last_modified_date, entry.last_modified_date) = (true, time);
        }
        let mode = match source.what {
            What::Link(_) => 0o120_777,
            _ => source.mode,
        };
        // Like 7-Zip: the rights are in the upper half.
        let for_unix = if cfg!(unix) { 0x8000 | (mode & 0xFFFF) << 16 } else { 0 };
        (entry.has_windows_attributes, entry.windows_attributes) = (true, if is_dir { 0x10 } else { 0x20 } | for_unix);
        entry
    };
    // Similar files next to each other make it smaller.
    let mut order: Vec<_> = (0..sources.len()).filter(|at| !shared.is_out(*at)).collect();
    order.sort_by_cached_key(|at| sources[*at].path.extension().map(OsStr::to_ascii_lowercase));
    let is_filled = |at: &usize| sources[*at].size > 0 || matches!(sources[*at].what, What::Link(_));
    let (filled, empty): (Vec<_>, Vec<_>) = order.into_iter().partition(is_filled);
    let (packed, normal): (Vec<_>, Vec<_>) = filled.into_iter().partition(|at| sources[*at].is_packed);
    for (group, is_packed) in [(normal, false), (packed, true)] {
        if group.is_empty() {
            continue;
        }
        let method = if is_packed {
            EncoderConfiguration::new(EncoderMethod::COPY)
        } else {
            let mut options = Lzma2Options::from_level_mt(6, threads, SEVEN_PART);
            options.set_cancellation(shared.stop.clone());
            options.into()
        };
        seven.set_content_methods(lock.iter().map(|lock| lock.clone().into()).chain([method]).collect());
        // One damaged place breaks everything after it in the same block, so there are several.
        let mut rest = &group[..];
        while !rest.is_empty() {
            let mut bytes = 0;
            let count = rest.iter().take_while(|at| {
                let is_free = bytes < BLOCK;
                bytes += sources[**at].size;
                is_free
            });
            let (block, more) = rest.split_at(count.count());
            rest = more;
            let entries = block.iter().map(|at| entry(&sources[*at])).collect();
            let readers = block.iter().map(|at| {
                let source = &sources[*at];
                let show = || {
                    shared.stop.store(shared.is_stopped(), Ordering::Relaxed);
                    show();
                };
                SourceReader::new(Late { shared, at: *at, source, show, reader: None })
            });
            seven.push_archive_entries(entries, readers.collect()).map_err(bad)?;
        }
    }
    for at in empty {
        seven.push_archive_entry::<&[u8]>(entry(&sources[at]), None).map_err(bad)?;
    }
    flush(seven.finish().map_err(Bad::Io)?)
}

/// How much is in one block of a 7z, at least, if there is more.
const BLOCK: u64 = 1 << 30;

/// Opens a file only when it is its turn. Thousands can't be open at once.
struct Late<'a, S> {
    shared: &'a Shared<'a>,
    at: usize,
    source: &'a Source,
    show: S,
    reader: Option<Box<dyn Read + 'a>>,
}

impl<'a, S: Fn() + Clone + 'a> Read for Late<'a, S> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self.reader.is_none() {
            self.reader = Some(match &self.source.what {
                What::Link(target) => Box::new(&target[..]),
                _ => match self.shared.open(self.at, self.source, self.show.clone()) {
                    Some(reader) => Box::new(reader),
                    None => {
                        self.shared.lines().broken = Some(self.at);
                        return Err(io::Error::other("it can't be opened"));
                    }
                },
            });
        }
        let reader = self.reader.as_mut().map_or(Ok(0), |reader| reader.read(bytes))?;
        if reader == 0 {
            // Closes it.
            self.reader = Some(Box::new(io::empty()));
        }
        Ok(reader)
    }
}

fn write_tar<W: Write>(
    out: W,
    sources: &[Source],
    threads: usize,
    shared: &Shared,
    show: &dyn Fn(),
) -> Result<(), Bad> {
    let mut packed = zstd::stream::write::Encoder::new(out, 3).map_err(Bad::Io)?;
    packed.include_checksum(true).map_err(Bad::Io)?;
    packed.multithread(threads.min(64) as u32).map_err(Bad::Io)?;
    let mut tar = tar::Builder::new(packed);
    for (at, source) in sources.iter().enumerate() {
        if shared.is_stopped() {
            return Err(Bad::Stopped);
        }
        let mut header = tar::Header::new_gnu();
        header.set_mode(source.mode & 0o7777);
        header.set_mtime(source.seconds().max(0) as u64);
        header.set_uid(0);
        header.set_gid(0);
        let name = crate::folder::path_of(&source.name);
        let result = match &source.what {
            What::Folder => {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_size(0);
                tar.append_data(&mut header, name, io::empty())
            }
            What::Link(target) => {
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                tar.append_link(&mut header, name, crate::folder::path_of(target))
            }
            What::File => {
                let Some(reader) = shared.open(at, source, show) else { continue };
                header.set_entry_type(tar::EntryType::Regular);
                header.set_size(reader.left());
                tar.append_data(&mut header, name, reader)
            }
        };
        result.map_err(Bad::Io)?;
        if source.what != What::Folder {
            shared.one_done();
        }
    }
    flush(tar.into_inner().and_then(|packed| packed.finish()).map_err(Bad::Io)?)
}
