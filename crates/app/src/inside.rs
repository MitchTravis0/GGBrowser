//! Looks into archives as if they were folders. A path in one is that of the archive and then that in it, such as
//! `C:\photos.zip\2026\beach.jpg`, so everything that only needs a path works as usual.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use ggb_core::{Index, IndexBuilder};

use crate::archive::{self, Item, Stop, is_archive};
use crate::folder::{Entry, literal, seconds};
use crate::trash::{self, Chosen};

/// Of archives that were looked into. A large one takes long to read again, and much memory to keep.
const KEPT: usize = 4;
/// How long copies of opened files stay, because nobody tells when a program is done with them.
const COPIES_STAY: Duration = Duration::from_hours(24);

/// What is in an archive.
pub struct Contents {
    /// The archive itself.
    pub archive: Chosen,
    version: Version,
    /// It can't be read without a password, and whether the last one was wrong.
    pub lock: Option<bool>,
    /// Why nothing or not everything is there.
    problem: Option<String>,
    /// By the path in the archive.
    folders: HashMap<PathBuf, Vec<Entry>>,
    /// That of the last search, and the folder it is about.
    index: Mutex<Option<(PathBuf, Arc<Index>)>>,
}

type Version = (u64, Option<SystemTime>);

/// The archives that were looked into, and their passwords. Only kept until the app is closed.
#[derive(Default)]
pub struct Archives {
    known: Mutex<Vec<Arc<Contents>>>,
    passwords: Mutex<HashMap<PathBuf, String>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("nothing fails while this is locked")
}

impl Archives {
    /// Reads what is in this archive, unless that is known. `None` if it was stopped.
    pub(crate) fn read(&self, path: &Path, data: &Metadata, is_stopped: &dyn Fn() -> bool) -> Option<Arc<Contents>> {
        let version = (data.len(), data.modified().ok());
        let is_it = |one: &Arc<Contents>| one.archive.path == path && one.version == version;
        if let Some(contents) = lock(&self.known).iter().find(|one| is_it(one)) {
            return Some(contents.clone());
        }
        let password = self.password(path);
        let archive = Chosen::new(path.into(), false, data.len(), data.modified().ok().map(seconds));
        let mut contents = Contents {
            archive,
            version,
            lock: None,
            problem: None,
            folders: HashMap::from([(PathBuf::new(), Vec::new())]),
            index: Mutex::default(),
        };
        match archive::list(path, &password, is_stopped) {
            Ok(list) => {
                let (folders, is_all) = folders(list.items);
                contents.folders = folders;
                contents.problem = list.problem;
                if !is_all {
                    contents.problem = Some("There is too much in this archive to show all of it.".into());
                }
            }
            Err(Stop::Cancelled) => return None,
            Err(Stop::Password { is_wrong }) => {
                contents.lock = Some(is_wrong);
                contents.problem = Some("This archive needs a password. Press F5 to type it.".into());
            }
            Err(Stop::Failed(why)) => contents.problem = Some(why),
            Err(Stop::NoFolder) => contents.problem = Some("This archive doesn't exist any more.".into()),
        }
        let contents = Arc::new(contents);
        let mut known = lock(&self.known);
        known.retain(|one| one.archive.path != path);
        known.truncate(KEPT - 1);
        known.insert(0, contents.clone());
        Some(contents)
    }

    /// Empty if there is none.
    pub(crate) fn password(&self, archive: &Path) -> String {
        lock(&self.passwords).get(archive).cloned().unwrap_or_default()
    }

    pub(crate) fn remember(&self, archive: &Path, password: &str) {
        if !password.is_empty() {
            lock(&self.passwords).insert(archive.into(), password.into());
            lock(&self.known).retain(|one| one.archive.path != archive || one.lock.is_none());
        }
    }

    /// Forgets that it couldn't be read, to ask for the password again.
    pub(crate) fn retry(&self, archive: &Path) {
        lock(&self.known).retain(|one| one.archive.path != archive || one.lock.is_none());
    }
}

/// About what the lists of one archive may use. A small one can have a path of many folders for each of a million files.
const MOST_MEMORY: usize = 512 << 20;

/// Sorts everything into its folders, and says whether all of it fit. An archive doesn't have to list the folders
/// themselves.
fn folders(items: Vec<Item>) -> (HashMap<PathBuf, Vec<Entry>>, bool) {
    let mut folders: HashMap<PathBuf, Vec<Entry>> = HashMap::from([(PathBuf::new(), Vec::new())]);
    let mut used = 0;
    // Where each thing is in the list of its folder.
    let mut at: HashMap<PathBuf, usize> = HashMap::new();
    let entry = |name: &OsStr, is_dir, size, modified| Entry {
        hidden: cfg!(not(windows)) && name.as_encoded_bytes().starts_with(b"."),
        name: name.to_owned(),
        path: None,
        size,
        inside: None,
        modified,
        is_dir,
    };
    for Item { place, is_dir, size, modified } in items {
        // From the top down. The last of them is the thing itself.
        let mut parts: Vec<_> = place.ancestors().take_while(|part| !part.as_os_str().is_empty()).collect();
        parts.reverse();
        let last = parts.len();
        for (number, part) in parts.into_iter().enumerate() {
            let (is_it, above) = (number + 1 == last, part.parent().unwrap_or(Path::new("")));
            let Some(inside) = folders.get_mut(above) else { break };
            if let Some(known) = at.get(part) {
                let known = &mut inside[*known];
                if is_it && is_dir && known.is_dir {
                    known.modified = modified;
                }
                // The same name again. A file with something in it can't be extracted either.
                continue;
            }
            let is_dir = !is_it || is_dir;
            let name = part.file_name().unwrap_or_default();
            used += 2 * part.as_os_str().len() + 300;
            if used > MOST_MEMORY {
                return (folders, false);
            }
            at.insert(part.into(), inside.len());
            let modified = modified.filter(|_| is_it);
            inside.push(entry(name, is_dir, if is_dir { 0 } else { size }, modified));
            if is_dir {
                folders.insert(part.into(), Vec::new());
            }
        }
    }
    (folders, true)
}

impl Contents {
    /// What is in this folder, and what is wrong with it.
    pub(crate) fn list(&self, folder: &Path) -> (Vec<Entry>, Option<String>) {
        match self.folders.get(folder) {
            Some(entries) => (entries.clone(), self.problem.clone()),
            None => {
                let missing = || "There is no such folder in this archive.".into();
                (Vec::new(), Some(self.problem.clone().unwrap_or_else(missing)))
            }
        }
    }

    /// The path in the archive.
    pub fn place_of(&self, path: &Path) -> Option<PathBuf> {
        path.strip_prefix(&self.archive.path).ok().map(Path::to_owned)
    }

    /// To search in this folder and all below it. Its paths begin with `place`, which is itself never found.
    pub(crate) fn index(&self, place: &Path) -> Option<Arc<Index>> {
        let top = self.place_of(place)?;
        let mut kept = lock(&self.index);
        if let Some((_, index)) = kept.as_ref().filter(|(folder, _)| *folder == top) {
            return Some(index.clone());
        }
        let mut builder = IndexBuilder::default();
        fn new<'a>(name: &'a OsStr, parent: Option<u32>, entry: Option<&Entry>) -> ggb_core::Entry<'a> {
            let size = entry.map_or(0, |entry| entry.size);
            let modified = entry.and_then(|entry| entry.modified).unwrap_or(0);
            let is_dir = entry.is_none_or(|entry| entry.is_dir);
            ggb_core::Entry { name: name.as_encoded_bytes(), parent, size, used: size, modified, is_dir }
        }
        let id = builder.push(new(place.as_os_str(), None, None)).ok()?;
        builder.hide(id);
        let mut open = vec![(top.clone(), id)];
        while let Some((folder, id)) = open.pop() {
            for entry in self.folders.get(&folder).into_iter().flatten() {
                let Ok(inside) = builder.push(new(&entry.name, Some(id), Some(entry))) else { continue };
                if entry.is_dir {
                    open.push((folder.join(&entry.name), inside));
                }
            }
        }
        let index = Arc::new(builder.finish().ok()?.0);
        *kept = Some((top, index.clone()));
        Some(index)
    }
}

/// The archive that a path leads into, and what the drive says about it. Can take long.
pub(crate) fn archive_of(place: &Path) -> Option<(PathBuf, Metadata)> {
    let may_be = place.ancestors().filter(|part| has_archive_name(part));
    may_be.into_iter().find_map(|part| {
        let data = fs::metadata(literal(part)).ok().filter(Metadata::is_file)?;
        Some((part.to_owned(), data))
    })
}

fn has_archive_name(path: &Path) -> bool {
    path.file_name().is_some_and(|name| is_archive(&name.to_string_lossy()))
}

/// Whether it could be in an archive, only by its names. A folder can have such a name, too.
pub(crate) fn may_be_inside(place: &Path) -> bool {
    place.ancestors().any(has_archive_name)
}

/// Where the copies are, next to the lists of unfinished things.
pub(crate) const COPIES: &str = "opened";
const COPY: &str = "opened";

/// Makes a folder for the copy of a file that is opened from an archive.
pub(crate) fn new_copy(copies: &Path) -> io::Result<PathBuf> {
    let folder = copies.join(trash::random_name(0, COPY));
    crate::unfinished::make_private(copies)?;
    fs::create_dir(literal(&folder))?;
    Ok(folder)
}

/// Removes the copies of opened files that are old. Those that are still in use stay on Windows.
pub fn remove_old_copies(copies: &Path) {
    let Ok(found) = fs::read_dir(literal(copies)) else { return };
    for entry in found.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let is_ours = name.starts_with(".ggb-") && Path::new(&*name).extension() == Some(OsStr::new(COPY));
        let data = entry.metadata().ok().filter(|data| is_ours && data.is_dir());
        let age = data.and_then(|data| data.modified().ok()?.elapsed().ok());
        if age.is_some_and(|age| age > COPIES_STAY) {
            let _ = fs::remove_dir_all(literal(&entry.path()));
        }
    }
}
