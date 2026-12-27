//! Copies and moves files and folders. What exists already is only replaced if the user said so, and then goes to the
//! trash.
//!
//! On the same drive, moving gives things another place in one step. To another drive it copies everything, and removes
//! the originals only when all of that is on the disk. An original that can't be removed keeps its place, and its copy
//! goes away again.
//!
//! Each file is written under a temporary name next to its place. It gets its real name when the system says that it is
//! on the disk, in batches, because waiting for the disk after each file takes many times as long.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::actions::{Content, Identity, Problem, content, patiently, system};
use crate::folder::{literal, seconds};
use crate::jobs::Progress;
use crate::rename::name_of;
use crate::trash::{self, Chosen, Trashed};
use crate::unfinished::CopyList;

/// Files that wait together until they are on the disk.
const BATCH: usize = 256;
const BATCH_BYTES: u64 = 256 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    File,
    Folder,
    /// Copied as a link, never followed.
    Link,
}

#[derive(Clone, Debug)]
enum Parent {
    /// A folder that was there before.
    Folder(PathBuf),
    /// One that is copied too, and comes earlier in the list.
    Item(usize),
}

#[derive(Clone, Debug)]
struct Item {
    from: PathBuf,
    /// What it is called in the new place.
    name: OsString,
    who: Identity,
    content: Content,
    kind: Kind,
    size: u64,
    modified: Option<i64>,
    parent: Parent,
    /// Moves within the drive, in one step.
    by_rename: bool,
    /// Whether what is in the folder is in the list, too.
    is_open: bool,
    /// Only for undo: a folder that may be there already, and one that isn't ours to remove.
    use_existing: bool,
    keep_source: bool,
    /// The trash refused what has its name.
    is_refused: bool,
}

/// What has the same name.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Both {
    Files,
    Folders,
    /// One of each, a link, or something and itself.
    Mixed,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer {
    KeepBoth,
    Skip,
    Merge,
    /// The old one goes to the trash, or is deleted for good if the question said so.
    Replace,
}

/// What the question shows of one of the two.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Side {
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<i64>,
}

/// A name that is taken.
#[derive(Clone, Debug)]
pub struct Clash {
    item: usize,
    pub both: Both,
    pub name: String,
    pub folder: PathBuf,
    pub old: Side,
    pub new: Side,
    /// There is no trash for the old one, so replacing deletes it for good.
    pub is_final: bool,
    old_who: Option<Identity>,
}

impl Both {
    /// The first one is the default.
    pub fn answers(self) -> &'static [Answer] {
        match self {
            Self::Files => &[Answer::KeepBoth, Answer::Skip, Answer::Replace],
            Self::Mixed => &[Answer::KeepBoth, Answer::Skip],
            Self::Folders => &[Answer::Merge, Answer::KeepBoth, Answer::Skip],
        }
    }
}

/// Everything that will be copied, and what has to be asked first.
#[derive(Default)]
pub struct Task {
    items: Vec<Item>,
    pub clashes: Vec<Clash>,
    /// Where each folder goes, if that is a folder that exists.
    places: Vec<Option<PathBuf>>,
    pub is_move: bool,
    is_undo: bool,
}

/// A file that is replaced on a drive without a trash. It waits under a temporary name until the new one has its place.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Aside {
    /// Where it was.
    pub from: PathBuf,
    pub at: PathBuf,
    pub who: Identity,
    pub content: Content,
}

impl Aside {
    /// Gives it its name back, or the next free one with a number. Returns the path.
    pub(crate) fn keep(&self) -> Result<PathBuf, Problem> {
        with_free_name(self.from.file_name().unwrap_or_default(), false, true, |name| {
            let path = self.from.with_file_name(name);
            patiently(|| system::rename(&self.at, &path, &self.who, None))?;
            Ok(path)
        })
    }
}

/// What a new file replaced.
enum Old {
    None,
    Trashed(Trashed),
    Aside(Aside),
}

/// Something that this app made, for undo.
#[derive(Clone, Debug)]
pub struct Made {
    pub path: PathBuf,
    identity: Identity,
    content: Content,
    kind: Kind,
    /// Its folder isn't one of ours.
    is_top: bool,
    /// What was there before.
    pub(crate) replaced: Option<Trashed>,
    /// What was there is waiting to be deleted.
    aside: Option<Aside>,
    /// What was there is gone for good.
    is_final: bool,
    /// What it is a copy of.
    original: PathBuf,
    /// It came out of an archive.
    is_extracted: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Source {
    /// If nothing is in it any more.
    Remove,
    /// The move ended early, so the new one goes if nothing is in it.
    Stays,
    /// Undo: it was there before.
    Keep,
}

/// Something that has moved, for undo. Folders come before what is in them.
#[derive(Clone, Debug)]
pub struct Moved {
    pub from: PathBuf,
    /// The original.
    who: Identity,
    pub to: PathBuf,
    identity: Identity,
    content: Content,
    /// A folder that was made or found in the new place, for what moved one by one, and what becomes of the old one.
    shell: Option<Source>,
    /// Not a folder that was there before.
    is_ours: bool,
    is_top: bool,
    /// The old place is empty now.
    is_gone: bool,
    replaced: Option<Trashed>,
    is_final: bool,
    /// It is back already, and only what it had replaced isn't.
    only_old: bool,
}

/// What came of a round of copying.
#[derive(Default)]
pub struct Copied {
    pub made: Vec<Made>,
    pub moved: Vec<Moved>,
    pub problems: Vec<String>,
    pub skipped: usize,
    pub left: usize,
    /// What found its name taken only now.
    pub later: Task,
}

pub fn explain(problem: &Problem, path: &Path, is_move: bool) -> String {
    let name = name_of(path);
    let done = if is_move { "moved" } else { "copied" };
    match problem {
        Problem::NotAllowed if is_move => {
            format!("“{name}” can't be moved. It may be in use, or you don't have permission.")
        }
        Problem::NotAllowed => {
            format!("“{name}” can't be copied. You may not have permission to read it, or to write here.")
        }
        Problem::Unsafe => format!("“{name}” can't be {done}, because this drive can't promise to overwrite nothing."),
        Problem::Other(error) if error.kind() == io::ErrorKind::StorageFull => {
            format!("The drive is full. “{name}” wasn't {done}.")
        }
        Problem::Other(error) => format!("“{name}” can't be {done}: {error}"),
        other => other.explain(&name, &name),
    }
}

/// The drive that it is on, if drives have numbers.
fn drive(who: &Identity) -> Option<u64> {
    who.id.map(|(drive, _)| drive)
}

/// Reads what was chosen, and what is in it as far as that is needed. Changes nothing.
pub(crate) fn scan(chosen: &[Chosen], into: &Path, is_move: bool, progress: &Progress) -> (Task, Vec<String>) {
    let mut task = Task { is_move, ..Task::default() };
    let mut problems = Vec::new();
    // The folder that it goes to, and those around it.
    let around: Vec<_> = into.ancestors().filter_map(|folder| system::identify(folder).ok()).collect();
    let place = system::identify(into).ok();
    for one in trash::outermost(chosen) {
        let name = name_of(&one.path);
        let result = look(&one.path, Parent::Folder(into.into())).and_then(|(item, data)| {
            trash::compare(&data, one)?;
            Ok(item)
        });
        let mut item = match result {
            Ok(item) => item,
            Err(problem) => {
                problems.push(explain(&problem, &one.path, is_move));
                continue;
            }
        };
        if item.kind == Kind::Folder && around.contains(&item.who) {
            problems.push(format!("“{name}” can't be {} into itself.", if is_move { "moved" } else { "copied" }));
            continue;
        }
        if is_move {
            let Some(folder) = one.path.parent().and_then(|folder| system::identify(folder).ok()) else {
                problems.push(format!("“{name}” is a whole drive, so it can't be moved."));
                continue;
            };
            if Some(&folder) == place.as_ref() {
                problems.push(format!("“{name}” is in this folder already."));
                continue;
            }
            if is_mounted(&item, &folder) {
                problems.push(format!("“{name}” is a whole drive, so it can't be moved."));
                continue;
            }
            item.by_rename = drive(&item.who).is_some() && drive(&item.who) == place.as_ref().and_then(drive);
        }
        task.items.push(item);
    }
    task.explore(&mut problems, progress);
    (task, problems)
}

/// Another drive that shows up as a folder. Taking everything out of it wouldn't be moving a folder.
fn is_mounted(item: &Item, folder: &Identity) -> bool {
    item.kind == Kind::Folder && drive(&item.who) != drive(folder)
}

fn look(path: &Path, parent: Parent) -> Result<(Item, fs::Metadata), Problem> {
    let (who, data) = system::look(path)?;
    let kind = match data.file_type() {
        kind if kind.is_symlink() => Kind::Link,
        kind if kind.is_dir() => Kind::Folder,
        kind if kind.is_file() => Kind::File,
        // Pipes and devices on Linux never end.
        _ => return Err(Problem::Other(io::Error::other("it isn't a normal file"))),
    };
    let item = Item {
        from: path.into(),
        name: path.file_name().unwrap_or_default().into(),
        who,
        content: content(&data),
        kind,
        size: if kind == Kind::File { data.len() } else { 0 },
        modified: data.modified().ok().map(seconds),
        parent,
        by_rename: false,
        is_open: false,
        use_existing: false,
        keep_source: false,
        is_refused: false,
    };
    Ok((item, data))
}

impl Task {
    /// Looks at what is taken, as if folders were merged, and into the folders.
    pub(crate) fn explore(&mut self, problems: &mut Vec<String>, progress: &Progress) {
        self.clashes.clear();
        self.places.clear();
        // Folders come before what is in them, and the list grows while this goes on.
        let mut at = 0;
        while at < self.items.len() && !progress.is_stopped() {
            let place = self.find_clash(at);
            let item = &self.items[at];
            // What moves as a whole only needs a look inside if it may be merged.
            if item.kind == Kind::Folder && !item.is_open && (!item.by_rename || place.is_some()) {
                self.open(at, problems);
            }
            self.places.push(place);
            at += 1;
        }
    }

    fn open(&mut self, at: usize, problems: &mut Vec<String>) {
        let (folder, who, by_rename) =
            (self.items[at].from.clone(), self.items[at].who.clone(), self.items[at].by_rename);
        self.items[at].is_open = true;
        let is_move = self.is_move;
        let entries = match fs::read_dir(literal(&folder)) {
            Ok(entries) => entries,
            Err(error) => return problems.push(explain(&error.into(), &folder, is_move)),
        };
        for entry in entries {
            let path = match entry {
                Ok(entry) => folder.join(entry.file_name()),
                Err(error) => {
                    problems.push(explain(&error.into(), &folder, is_move));
                    continue;
                }
            };
            match look(&path, Parent::Item(at)) {
                Ok((item, _)) if is_move && is_mounted(&item, &who) => {
                    problems.push(format!("“{}” is a whole drive, so it can't be moved.", name_of(&path)));
                }
                Ok((item, _)) => self.items.push(Item { by_rename, ..item }),
                Err(problem) => problems.push(explain(&problem, &path, is_move)),
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// How many steps it takes, about.
    pub(crate) fn files(&self) -> usize {
        self.items.iter().filter(|item| item.kind != Kind::Folder || (item.by_rename && !item.is_open)).count()
    }

    /// How much is written.
    pub(crate) fn bytes(&self) -> u64 {
        self.items.iter().filter(|item| !item.by_rename).map(|item| item.size).sum()
    }

    /// Looks up whether the name exists already. Returns the place if both are folders.
    fn find_clash(&mut self, at: usize) -> Option<PathBuf> {
        let item = &self.items[at];
        let folder = match &item.parent {
            Parent::Folder(folder) => folder,
            Parent::Item(parent) => self.places[*parent].as_ref()?,
        };
        let path = folder.join(&item.name);
        let old = fs::symlink_metadata(literal(&path)).ok()?;
        let old_who = system::identify(&path).ok();
        let is_folder = old.is_dir() && !old.is_symlink();
        let is_same = old_who.as_ref() == Some(&item.who);
        let both = match (is_folder, item.kind) {
            _ if is_same => Both::Mixed,
            (true, Kind::Folder) => Both::Folders,
            (false, Kind::File) if old.is_file() => Both::Files,
            _ => Both::Mixed,
        };
        let is_final = both == Both::Files && (item.is_refused || !trash::may_take(&path));
        self.clashes.push(Clash {
            is_final,
            item: at,
            both,
            name: item.name.to_string_lossy().into_owned(),
            folder: folder.clone(),
            old: Side { is_dir: is_folder, size: old.len(), modified: old.modified().ok().map(seconds) },
            new: Side { is_dir: item.kind == Kind::Folder, size: item.size, modified: item.modified },
            old_who,
        });
        (both == Both::Folders).then_some(path)
    }

    /// Whether one clash is about something inside the folder of another.
    pub fn is_inside(&self, inner: &Clash, outer: &Clash) -> bool {
        let mut at = inner.item;
        while let Parent::Item(parent) = self.items[at].parent {
            if parent == outer.item {
                return true;
            }
            at = parent;
        }
        false
    }
}

/// `report (2).txt`
pub(crate) fn numbered(name: &OsStr, number: usize, is_dir: bool) -> OsString {
    let path = Path::new(name);
    let (stem, ending) = match (path.file_stem(), path.extension()) {
        (Some(stem), Some(ending)) if !is_dir => (stem, Some(ending)),
        _ => (name, None),
    };
    let mut new = stem.to_owned();
    new.push(format!(" ({number})"));
    if let Some(ending) = ending {
        new.push(".");
        new.push(ending);
    }
    new
}

/// Tries the name, and with numbers if both are kept.
pub(crate) fn with_free_name<T>(
    name: &OsStr,
    is_dir: bool,
    keep_both: bool,
    mut action: impl FnMut(&OsStr) -> Result<T, Problem>,
) -> Result<T, Problem> {
    let mut result = action(name);
    let mut number = 2;
    while keep_both && matches!(result, Err(Problem::Taken)) && number < 100_000 {
        result = action(&numbered(name, number, is_dir));
        number += 1;
    }
    result
}

/// Written, but still under its temporary name.
struct Waiting {
    at: usize,
    temporary: PathBuf,
    identity: Identity,
    content: Content,
    folder: PathBuf,
    is_top: bool,
}

enum Place {
    /// Its own folder wasn't copied either.
    Nowhere,
    /// The name was taken by surprise, so it has to be asked.
    Later,
    At {
        path: PathBuf,
        is_ours: bool,
    },
}

/// A file that was copied, or a folder that was made or found for what goes into it.
struct Step {
    at: usize,
    made: Made,
    is_ours: bool,
}

struct Run<'a> {
    task: &'a Task,
    answers: HashMap<usize, Answer>,
    progress: &'a Progress,
    show: &'a dyn Fn(),
    list: CopyList,
    waiting: Vec<Waiting>,
    waiting_bytes: u64,
    /// With the folder that each was to go to.
    later: HashMap<usize, PathBuf>,
    /// Those of them where the trash refused the old one.
    refused: HashSet<usize>,
    /// What was moved within the drive, and what it replaced.
    aside: Vec<(PathBuf, Aside)>,
    steps: Vec<Step>,
    moved: Vec<(usize, Moved)>,
    result: Copied,
}

/// Copies or moves everything. `answers` belong to the clashes with the same place in the list.
pub(crate) fn run(
    task: &Task,
    answers: &[Answer],
    lists: Option<&Path>,
    progress: &Progress,
    show: &dyn Fn(),
) -> Copied {
    let done = if task.is_move { "moved" } else { "copied" };
    let nothing = |why: String| Copied { problems: vec![format!("Nothing was {done}{why}")], ..Copied::default() };
    if task.is_empty() {
        return Copied::default();
    }
    if let Some((bytes, free)) = task.too_much() {
        let size = crate::text::size;
        return nothing(format!(". It needs {}, but only {} is free.", size(bytes), size(free)));
    }
    let list = match lists.map(|lists| CopyList::write(lists, task.files(), task.is_move)) {
        Some(Ok(list)) => list,
        Some(Err(error)) => return nothing(format!(", because the app can't write its own files: {error}")),
        None => return nothing(", because the folder for this app's own files is missing.".into()),
    };
    progress.total.store(task.files(), Ordering::Relaxed);
    progress.total_bytes.store(task.bytes(), Ordering::Relaxed);
    let mut run = Run {
        task,
        answers: task.clashes.iter().map(|clash| clash.item).zip(answers.iter().copied()).collect(),
        progress,
        show,
        list,
        waiting: Vec::new(),
        waiting_bytes: 0,
        later: HashMap::new(),
        refused: HashSet::new(),
        aside: Vec::new(),
        steps: Vec::new(),
        moved: Vec::new(),
        result: Copied::default(),
    };
    let is_broken = run.all();
    if task.is_move {
        run.finish_move(is_broken || progress.is_stopped());
    }
    let Run { list, mut result, later, refused, steps, mut moved, .. } = run;
    result.made = steps.into_iter().map(|step| step.made).collect();
    moved.sort_by_key(|(at, _)| *at);
    result.moved = moved.into_iter().map(|(_, moved)| moved).collect();
    result.later = rest(task, &later, &refused);
    match list.finish() {
        0 => {}
        many => result.problems.push(format!(
            "{many} temporary files (.ggb-…) couldn't be removed yet. The app offers it at its next start."
        )),
    }
    result
}

impl Task {
    /// What each drive would have to take, and how much is free there, if that isn't enough.
    fn too_much(&self) -> Option<(u64, u64)> {
        let mut drives: HashMap<Option<u64>, (&Path, u64)> = HashMap::new();
        let mut tops: Vec<Option<u64>> = Vec::with_capacity(self.items.len());
        for item in &self.items {
            let on = match &item.parent {
                Parent::Item(parent) => tops[*parent],
                Parent::Folder(folder) => {
                    // Undo makes folders again, so they may not exist yet.
                    let there = folder.ancestors().find_map(|folder| Some((folder, system::identify(folder).ok()?)));
                    let on = there.as_ref().and_then(|(_, who)| drive(who));
                    drives.entry(on).or_insert((there.map_or(folder, |(folder, _)| folder), 0));
                    on
                }
            };
            tops.push(on);
            if !item.by_rename
                && let Some((_, bytes)) = drives.get_mut(&on)
            {
                *bytes += item.size;
            }
        }
        drives.into_values().find_map(|(folder, bytes)| {
            system::free_space(folder).filter(|free| *free < bytes).map(|free| (bytes, free))
        })
    }
}

/// Only these, and what is in them.
fn rest(task: &Task, later: &HashMap<usize, PathBuf>, refused: &HashSet<usize>) -> Task {
    let mut numbers = HashMap::new();
    let mut rest = Task { is_move: task.is_move, ..Task::default() };
    if later.is_empty() {
        return rest;
    }
    for (at, item) in task.items.iter().enumerate() {
        let parent = match (&item.parent, later.get(&at)) {
            (_, Some(folder)) => Parent::Folder(folder.clone()),
            (Parent::Item(parent), None) if numbers.contains_key(parent) => Parent::Item(numbers[parent]),
            _ => continue,
        };
        numbers.insert(at, rest.items.len());
        let is_refused = refused.contains(&at) || item.is_refused;
        rest.items.push(Item { parent, is_refused, ..item.clone() });
    }
    rest
}

impl Run<'_> {
    /// Returns whether it ended early.
    fn all(&mut self) -> bool {
        let mut places: Vec<Place> = Vec::with_capacity(self.task.items.len());
        let mut full = false;
        for (at, item) in self.task.items.iter().enumerate() {
            if self.progress.is_stopped() || full {
                let more = self.task.items[at..].iter().filter(|item| matches!(item.parent, Parent::Folder(_)));
                self.result.left = self.result.left.max(more.count()).max(1);
                break;
            }
            let (folder, is_top) = match &item.parent {
                Parent::Folder(folder) => (folder.clone(), true),
                Parent::Item(parent) => match &places[*parent] {
                    Place::At { path, is_ours } => (path.clone(), !is_ours),
                    Place::Nowhere => {
                        places.push(Place::Nowhere);
                        continue;
                    }
                    Place::Later => {
                        places.push(Place::Later);
                        continue;
                    }
                },
            };
            let answer = self.answers.get(&at).copied();
            if answer == Some(Answer::Skip) {
                self.result.skipped += 1;
                places.push(Place::Nowhere);
                continue;
            }
            let result = match item.kind {
                Kind::Folder if !item.by_rename || item.use_existing || answer == Some(Answer::Merge) => {
                    self.folder(at, &folder, is_top, answer == Some(Answer::Merge))
                }
                _ if item.by_rename => self.rename(at, &folder, is_top).map(|()| Place::Nowhere),
                _ => self.file(at, &folder, is_top).map(|()| Place::Nowhere),
            };
            places.push(result.unwrap_or_else(|problem| {
                full = matches!(&problem, Problem::Other(error) if error.kind() == io::ErrorKind::StorageFull);
                self.failed(at, &problem, &folder, &mut full)
            }));
            if self.waiting.len() + self.aside.len() >= BATCH || self.waiting_bytes >= BATCH_BYTES {
                self.settle();
            }
        }
        self.settle();
        full
    }

    fn failed(&mut self, at: usize, problem: &Problem, folder: &Path, full: &mut bool) -> Place {
        let item = &self.task.items[at];
        let no_place = matches!(problem, Problem::Gone) && fs::metadata(literal(folder)).is_err();
        let name = name_of(&item.from);
        match problem {
            Problem::Taken if self.task.is_undo => {
                let old = item.name.to_string_lossy();
                self.result.problems.push(format!(
                    "There is already something called “{old}” in {}, so “{name}” wasn't moved back.",
                    folder.display()
                ));
            }
            Problem::Taken | Problem::NoTrash => {
                if matches!(problem, Problem::NoTrash) {
                    self.refused.insert(at);
                }
                self.later.insert(at, folder.into());
                return Place::Later;
            }
            // Not a problem of the file.
            _ if self.progress.is_stopped() => self.result.left = self.result.left.max(1),
            _ if no_place && self.task.is_undo => {
                self.result.problems.push(Problem::NoPlace.explain(&name, &name));
            }
            _ if no_place => {
                *full = true;
                self.result.problems.push(format!("The folder {} doesn't exist any more.", folder.display()));
            }
            _ => self.result.problems.push(explain(problem, &item.from, self.task.is_move)),
        }
        Place::Nowhere
    }

    fn keeps_both(&self, at: usize) -> bool {
        self.answers.get(&at) == Some(&Answer::KeepBoth)
    }

    fn folder(&mut self, at: usize, folder: &Path, is_top: bool, merge: bool) -> Result<Place, Problem> {
        let item = &self.task.items[at];
        let there = folder.join(&item.name);
        let is_ours = if merge || item.use_existing {
            match fs::symlink_metadata(literal(&there)) {
                Ok(data) if data.is_dir() && !data.is_symlink() => false,
                // Not through a link that took its place.
                Ok(_) => return Err(if merge { Problem::Replaced } else { Problem::Taken }),
                Err(error) if merge || error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
                Err(_) => true,
            }
        } else {
            true
        };
        let path = if is_ours {
            with_free_name(&item.name, true, self.keeps_both(at), |name| {
                let path = folder.join(name);
                system::make_folder(&path, &item.from)?;
                Ok(path)
            })?
        } else {
            there
        };
        if is_ours || self.task.is_move {
            let identity = system::identify(&path)?;
            let made =
                Made::new(&self.task.items[at].from, (path.clone(), identity, None), Kind::Folder, is_top, Old::None);
            self.steps.push(Step { at, made, is_ours });
        }
        Ok(Place::At { path, is_ours })
    }

    /// Moves it within the drive.
    fn rename(&mut self, at: usize, folder: &Path, is_top: bool) -> Result<(), Problem> {
        let item = &self.task.items[at];
        let old = self.make_room(at, folder, &item.from, (&item.who, &item.content))?;
        let result = with_free_name(&item.name, item.kind == Kind::Folder, self.keeps_both(at), |name| {
            let path = folder.join(name);
            let (identity, data) = patiently(|| system::rename(&item.from, &path, &item.who, Some(&item.content)))?;
            Ok((path, identity, content(&data)))
        });
        match result {
            Ok((to, identity, content)) => {
                let mut made = Made::new(&item.from, (to, identity, content), item.kind, is_top, old);
                self.aside.extend(made.aside.take().map(|old| (made.path.clone(), old)));
                self.moved.push((at, moved(item, made)));
                self.list.named();
                self.progress.done.fetch_add(1, Ordering::Relaxed);
                (self.show)();
                Ok(())
            }
            Err(problem) => {
                self.put_back(old);
                Err(problem)
            }
        }
    }

    /// If this one replaces another: takes that out of the way. `new_at` is where the new one waits.
    fn make_room(
        &mut self,
        at: usize,
        folder: &Path,
        new_at: &Path,
        new: (&Identity, &Content),
    ) -> Result<Old, Problem> {
        if self.answers.get(&at) != Some(&Answer::Replace) {
            return Ok(Old::None);
        }
        let task = self.task;
        let Some(clash) = task.clashes.iter().find(|clash| clash.item == at && clash.both == Both::Files) else {
            return Err(Problem::Taken);
        };
        let old = Chosen {
            path: folder.join(&task.items[at].name),
            is_dir: false,
            size: clash.old.size,
            modified: clash.old.modified,
            who: clash.old_who.clone(),
        };
        // Only if the question said that it would be gone for good.
        let result = if clash.is_final {
            self.set_aside(&old, at, new_at, new).map(Old::Aside)
        } else {
            trash::plan(&old, &trash::hold_name(at)).and_then(|plan| {
                self.list.replacing(&plan, new_at, new.0)?;
                let result = trash::trash_and_note(&plan, &mut |old| self.list.trashed(old));
                self.list.check_hold(&plan);
                result.map(Old::Trashed)
            })
        };
        let why = match result {
            Ok(old) => return Ok(old),
            // Then its name is free.
            Err(Problem::Gone) => return Ok(Old::None),
            // Not the one that the question was about, so it has to be asked again.
            Err(Problem::Changed | Problem::Replaced) => return Err(Problem::Taken),
            // The question was about the trash, so this has to be asked, too.
            Err(Problem::NoTrash) => return Err(Problem::NoTrash),
            Err(Problem::InUse) => "the one that is there is open in another program".into(),
            Err(Problem::Other(error)) => format!("the one that is there couldn't be replaced: {error}"),
            Err(problem) if clash.is_final => problem.explain(&clash.name, &clash.name),
            Err(_) => format!("the one that is there can't go to the {}", crate::actions::TRASH),
        };
        Err(Problem::Other(io::Error::other(why)))
    }

    /// Gives the old one a temporary name in the same folder.
    fn set_aside(
        &mut self,
        old: &Chosen,
        at: usize,
        new_at: &Path,
        new: (&Identity, &Content),
    ) -> Result<Aside, Problem> {
        let (who, data) = system::look(&old.path)?;
        trash::compare(&data, old)?;
        if !data.is_file() || old.who.as_ref().is_some_and(|expected| *expected != who) {
            return Err(Problem::Replaced);
        }
        let place = old.path.with_file_name(trash::random_name(at, "old"));
        let aside = Aside { from: old.path.clone(), at: place, who, content: content(&data) };
        self.list.setting_aside(&aside, new_at, new)?;
        let (who, data) = patiently(|| system::rename(&aside.from, &aside.at, &aside.who, Some(&aside.content)))?;
        let aside = Aside { who, content: content(&data), ..aside };
        if let Err(error) = self.list.is_aside(&aside.who) {
            self.keep_old(aside, None);
            return Err(error.into());
        }
        Ok(aside)
    }

    /// The new one didn't get its name.
    fn put_back(&mut self, old: Old) {
        match old {
            Old::None => {}
            Old::Trashed(old) => drop(bring_back(&old, &mut self.result.problems)),
            Old::Aside(old) => self.keep_old(old, None),
        }
    }

    /// Gives the old one its name back, or with a number if that is taken. `why` is said if it wasn't to stay.
    fn keep_old(&mut self, old: Aside, why: Option<&str>) {
        let name = name_of(&old.from);
        let why = why.map_or_else(String::new, |why| format!(" {why}"));
        match old.keep() {
            Ok(path) if path == old.from && why.is_empty() => {}
            Ok(path) => self.result.problems.push(format!("The old “{name}” was kept as “{}”.{why}", name_of(&path))),
            Err(problem) => {
                self.list.keep();
                let at = name_of(&old.at);
                let reason = problem.explain(&at, &name);
                self.result.problems.push(format!(
                    "The old “{name}” is still there as “{at}”.{why} {reason} The app offers to finish it at its next start."
                ));
            }
        }
    }

    /// The new ones have their names. Deletes for good what they replaced, once that is on the disk.
    fn drop_old(&mut self, all: Vec<(PathBuf, Aside)>) -> HashSet<PathBuf> {
        let mut lost = HashSet::new();
        if all.is_empty() {
            return lost;
        }
        // All of them, because such drives often have no log that would take the others along.
        let mut safe = Ok(());
        for files in by_drive(all.iter(), |(new, old)| (&old.who, new)) {
            safe = safe.and_then(|()| patiently(|| Ok(system::write_through(&files)?)));
        }
        for (new, old) in all {
            let result = match &safe {
                Ok(()) => patiently(|| system::remove_unchanged(&old.at, &old.who, &old.content)),
                Err(_) => Err(Problem::NotAllowed),
            };
            match result {
                Ok(()) | Err(Problem::Gone) => {
                    lost.insert(new);
                }
                Err(Problem::Changed) => self.keep_old(old, Some("It has changed since.")),
                Err(_) if safe.is_err() => {
                    self.keep_old(old, Some("It isn't certain that the new one is on the disk."))
                }
                Err(_) => self.keep_old(old, Some("It may be open in another program.")),
            }
        }
        lost
    }

    fn file(&mut self, at: usize, folder: &Path, is_top: bool) -> Result<(), Problem> {
        let item = &self.task.items[at];
        if self.task.is_move {
            // Better now than after copying it.
            patiently(|| Ok(system::may_remove(&item.from)?))?;
        }
        let temporary = folder.join(trash::random_name(at, "part"));
        self.list.next(&temporary, &item.from)?;
        let bytes = self.progress.bytes.load(Ordering::Relaxed);
        let mut created = None;
        let result = {
            let list = &mut self.list;
            let mut on_created = |identity: Identity| {
                let result = list.created(&identity);
                created = Some(identity);
                result
            };
            if item.kind == Kind::Link {
                system::copy_link(&item.from, &temporary, &item.who, &mut on_created)
            } else {
                let mut copy = || {
                    system::copy_file(
                        &item.from,
                        &temporary,
                        (&item.who, &item.content),
                        self.progress,
                        &mut on_created,
                    )
                };
                match copy() {
                    // Such as a program that is just saving it.
                    Err(Problem::InUse) => {
                        std::thread::sleep(std::time::Duration::from_millis(200));
                        copy()
                    }
                    result => result,
                }
            }
        };
        let result = result.and_then(|note| {
            let keeps = !self.task.is_move || item.kind == Kind::Link || system::keeps_extras(&item.from, &temporary);
            if keeps {
                return Ok(note);
            }
            Err(Problem::Other(io::Error::other("it has extra data that the new drive can't keep")))
        });
        match (result, created) {
            (Ok(note), Some(identity)) => {
                if let Some(note) = note {
                    let done = if self.task.is_move { "moved" } else { "copied" };
                    self.result.problems.push(format!("“{}” was {done}, but {note}", name_of(&item.from)));
                }
                // Again, because writing changes the date.
                let content = fs::symlink_metadata(literal(&temporary)).map(|data| content(&data));
                let content = content.inspect_err(|_| self.list.remove(&temporary, &identity))?;
                self.waiting_bytes += item.size;
                self.waiting.push(Waiting { at, temporary, identity, content, folder: folder.into(), is_top });
                Ok(())
            }
            (result, created) => {
                if let Some(identity) = created {
                    self.list.remove(&temporary, &identity);
                }
                self.progress.bytes.store(bytes, Ordering::Relaxed);
                Err(result.err().unwrap_or(Problem::NotAllowed))
            }
        }
    }

    /// Waits until the files are on the disk, and then gives them their names.
    fn settle(&mut self) {
        let gone = std::mem::take(&mut self.aside);
        let gone = self.drop_old(gone);
        for (_, moved) in self.moved.iter_mut().filter(|(_, moved)| gone.contains(&moved.to)) {
            moved.is_final = true;
        }
        let waiting = std::mem::take(&mut self.waiting);
        self.waiting_bytes = 0;
        if waiting.is_empty() {
            return;
        }
        // Undo can have files for several drives.
        let mut safe = Ok(());
        for files in by_drive(waiting.iter().filter(|one| self.task.items[one.at].kind == Kind::File), |one| {
            (&one.identity, &one.temporary)
        }) {
            safe = safe.and_then(|()| system::write_through(&files));
        }
        for one in waiting {
            let result = match &safe {
                Err(error) => Err(Problem::Other(io::Error::new(error.kind(), error.to_string()))),
                Ok(()) => self.name(&one),
            };
            match result {
                Ok(made) => {
                    self.steps.push(Step { at: one.at, made, is_ours: true });
                    self.list.named();
                    self.progress.done.fetch_add(1, Ordering::Relaxed);
                }
                Err(problem) => {
                    self.list.remove(&one.temporary, &one.identity);
                    self.failed(one.at, &problem, &one.folder, &mut false);
                }
            }
        }
        if !self.task.is_move {
            let waiting = self.steps.iter_mut();
            let waiting = waiting.filter_map(|step| Some((step.made.path.clone(), step.made.aside.take()?))).collect();
            let gone = self.drop_old(waiting);
            for step in self.steps.iter_mut().filter(|step| gone.contains(&step.made.path)) {
                step.made.is_final = true;
            }
        }
        (self.show)();
    }

    /// Gives it its real name.
    fn name(&mut self, one: &Waiting) -> Result<Made, Problem> {
        let item = &self.task.items[one.at];
        let old = self.make_room(one.at, &one.folder, &one.temporary, (&one.identity, &one.content))?;
        let result = with_free_name(&item.name, false, self.keeps_both(one.at), |name| {
            let path = one.folder.join(name);
            let before = Some(&one.content);
            let (identity, data) = patiently(|| system::rename(&one.temporary, &path, &one.identity, before))?;
            Ok((path, identity, content(&data)))
        });
        match result {
            Ok(done) => Ok(Made::new(&item.from, done, item.kind, one.is_top, old)),
            Err(problem) => {
                self.put_back(old);
                Err(problem)
            }
        }
    }

    /// Removes the originals of what was copied. If it ended early, the copies go instead.
    fn finish_move(&mut self, mut is_broken: bool) {
        let task = self.task;
        let (folders, files): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.steps).into_iter().partition(|step| step.made.kind == Kind::Folder);
        if !is_broken {
            // The new names have to be on the disk before the old ones go, or a power cut could take both.
            let copies = files.iter().filter(|step| step.made.kind == Kind::File);
            for files in by_drive(copies, |step| (&step.made.identity, &step.made.path)) {
                if let Err(error) = system::write_names(&files) {
                    self.result.problems.push(format!("The originals stay, because the drive reported: {error}"));
                    is_broken = true;
                }
            }
        }
        for mut step in files {
            let item = &task.items[step.at];
            if is_broken || self.progress.is_stopped() {
                self.result.left += usize::from(step.made.is_top);
                self.take_back(step);
                continue;
            }
            if step.made.check().is_err() {
                self.result.problems.push(format!(
                    "The copy of “{}” has changed or is gone, so the original stays where it was.",
                    name_of(&item.from)
                ));
                if let Some(old) = step.made.aside.take() {
                    self.keep_old(old, Some("It wasn't deleted."));
                }
                continue;
            }
            match patiently(|| system::remove_unchanged(&item.from, &item.who, &item.content)) {
                Ok(()) | Err(Problem::Gone) => self.arrived(step),
                Err(Problem::Replaced) => {
                    self.result.problems.push(explain(&Problem::Replaced, &item.from, true));
                    self.arrived(step);
                }
                Err(problem) => {
                    self.result.problems.push(explain(&problem, &item.from, true));
                    self.take_back(step);
                }
            }
        }
        self.settle();
        // Those go in the end, when nothing more can come out of them.
        for Step { at, made, is_ours } in folders {
            let item = &task.items[at];
            let source = match () {
                () if item.keep_source => Source::Keep,
                () if is_broken && !item.by_rename => Source::Stays,
                () => Source::Remove,
            };
            self.result.left += usize::from(matches!(source, Source::Stays) && is_ours && made.is_top);
            let shell = Moved { shell: Some(source), is_ours, is_gone: false, ..moved(item, made) };
            self.moved.push((at, shell));
        }
        if self.result.left == 0 && is_broken {
            self.result.left = 1;
        }
    }

    /// It is only in the new place now, so what was there can go.
    fn arrived(&mut self, mut step: Step) {
        self.aside.extend(step.made.aside.take().map(|old| (step.made.path.clone(), old)));
        self.moved.push((step.at, moved(&self.task.items[step.at], step.made)));
    }

    /// Removes a copy, because the original stays.
    fn take_back(&mut self, mut step: Step) {
        let item = &self.task.items[step.at];
        if system::identify(&item.from).ok().as_ref() != Some(&item.who) {
            // Then the copy is all there is.
            self.arrived(step);
            return;
        }
        match patiently(|| system::remove_unchanged(&step.made.path, &step.made.identity, &step.made.content)) {
            Ok(()) | Err(Problem::Gone) => {
                if let Some(old) = &step.made.replaced {
                    bring_back(old, &mut self.result.problems);
                }
                if let Some(old) = step.made.aside.take() {
                    self.keep_old(old, None);
                }
            }
            Err(problem) => {
                let name = name_of(&step.made.path);
                let why = problem.explain(&name, &name);
                self.result.problems.push(format!("“{name}” is in both places now. {why}"));
                if let Some(old) = step.made.aside.take() {
                    self.keep_old(old, Some("It wasn't deleted."));
                }
            }
        }
    }
}

fn moved(item: &Item, made: Made) -> Moved {
    Moved {
        from: item.from.clone(),
        who: item.who.clone(),
        to: made.path,
        identity: made.identity,
        content: made.content,
        shell: None,
        is_ours: true,
        is_top: made.is_top,
        is_gone: true,
        replaced: made.replaced,
        is_final: made.is_final,
        only_old: false,
    }
}

/// Removes the folders that everything has left, and those in the new place that got nothing. Once at the end of a move,
/// because names that are taken can lead to more questions. Afterwards the list has only what undo needs.
pub(crate) fn close_folders(all: &mut Vec<Moved>, problems: &mut Vec<String>) {
    // Inner ones first.
    for at in (0..all.len()).rev() {
        let one = &mut all[at];
        if one.shell == Some(Source::Remove) {
            let result = patiently_if_empty(&one.from, &one.who);
            one.is_gone = matches!(result, Ok(()) | Err(Problem::Gone));
            if let Err(problem) = result
                && !one.is_gone
                && is_empty(&one.from)
            {
                problems.push(explain(&problem, &one.from, true));
            }
        }
        // Fails if something is in it.
        let is_unused = one.is_ours && !one.is_gone && one.shell.as_ref().is_some_and(|source| *source != Source::Keep);
        if is_unused && system::remove_name(&one.to, &one.identity).is_ok() {
            all.remove(at);
        }
    }
    // Otherwise there is nothing to undo.
    if !all.iter().any(|one| one.is_gone) {
        all.clear();
    }
}

fn is_empty(folder: &Path) -> bool {
    fs::read_dir(literal(folder)).is_ok_and(|mut entries| entries.next().is_none())
}

/// Removes a folder. Only waits for others if that can help.
fn patiently_if_empty(folder: &Path, who: &Identity) -> Result<(), Problem> {
    let result = system::remove_name(folder, who);
    if result.is_err() && is_empty(folder) { patiently(|| system::remove_name(folder, who)) } else { result }
}

fn by_drive<'a, T: 'a>(
    all: impl Iterator<Item = &'a T>,
    get: impl Fn(&'a T) -> (&'a Identity, &'a PathBuf),
) -> Vec<Vec<&'a Path>> {
    let mut drives: HashMap<Option<u64>, Vec<&Path>> = HashMap::new();
    for one in all {
        let (who, path) = get(one);
        drives.entry(drive(who)).or_default().push(path);
    }
    drives.into_values().collect()
}

impl Moved {
    /// Whether it counts as one of the things that the user moved.
    pub fn is_top(&self) -> bool {
        self.is_top && (self.shell.is_none() || self.is_ours)
    }
}

/// Moves everything back that is as we left it. Never asks and never overwrites. Also returns what can be tried again.
pub(crate) fn undo_move(
    mut all: Vec<Moved>,
    lists: Option<&Path>,
    progress: &Progress,
    show: &dyn Fn(),
) -> (Copied, Vec<PathBuf>, Vec<Moved>) {
    #[derive(PartialEq)]
    enum State {
        Tried,
        /// It is where undo would bring it, or gone.
        NotThere,
        LeftAlone,
    }
    let mut task = Task { is_move: true, is_undo: true, ..Task::default() };
    let mut problems = Vec::new();
    let mut states = Vec::new();
    for one in &all {
        let name = name_of(&one.to);
        let (Some(folder), Some(old_name)) = (one.from.parent(), one.from.file_name()) else {
            states.push(State::LeftAlone);
            continue;
        };
        if one.only_old {
            states.push(State::NotThere);
            continue;
        }
        let result = look(&one.to, Parent::Folder(folder.into())).and_then(|(item, data)| {
            crate::actions::compare(&item.who, &data, &one.identity, Some(&one.content))?;
            Ok(item)
        });
        states.push(match result {
            Ok(item) => {
                let is_shell = one.shell.is_some();
                let there = folder.ancestors().find_map(|folder| system::identify(folder).ok());
                let by_rename = drive(&item.who).is_some() && drive(&item.who) == there.as_ref().and_then(drive);
                if item.kind == Kind::Folder && !is_shell && !by_rename {
                    // It went in one step, and the old place leads to another drive by now.
                    problems.push(Problem::NoPlace.explain(&name, &name));
                    states.push(State::LeftAlone);
                    continue;
                }
                task.items.push(Item {
                    name: old_name.into(),
                    by_rename,
                    // What is in it has its own place in the list.
                    is_open: is_shell,
                    use_existing: is_shell,
                    keep_source: is_shell && !one.is_ours,
                    ..item
                });
                State::Tried
            }
            Err(Problem::Gone) => {
                if one.shell.is_none() {
                    problems.push(Problem::Gone.explain(&name, &name));
                }
                State::NotThere
            }
            Err(problem) => {
                problems.push(problem.explain(&name, &name));
                State::LeftAlone
            }
        });
    }
    let mut result = run(&task, &[], lists, progress, show);
    let mut back = std::mem::take(&mut result.moved);
    // A folder that was there before stays, but counts.
    let kept: Vec<_> = back.iter().filter(|one| one.shell == Some(Source::Keep)).cloned().collect();
    close_folders(&mut back, &mut result.problems);
    let back: HashSet<PathBuf> = back.into_iter().chain(kept).map(|moved| moved.from).collect();
    problems.append(&mut result.problems);
    let (mut done, mut again) = (Vec::new(), Vec::new());
    for (one, state) in all.iter_mut().zip(&states) {
        let is_back = back.contains(&one.to);
        if is_back && one.is_top() {
            done.push(one.from.clone());
        }
        if is_back && one.is_final {
            problems.push(gone_for_good(&one.to));
        }
        if *state == State::Tried && !is_back {
            again.push(one.clone());
        } else if *state != State::LeftAlone
            && let Some(old) = &one.replaced
            && !bring_back(old, &mut problems)
        {
            again.push(Moved { only_old: true, ..one.clone() });
        }
    }
    // The folders around them are needed again.
    again.retain(|one| one.shell.is_none());
    let is_around = |one: &&Moved| one.shell.is_some() && again.iter().any(|inner| inner.to.starts_with(&one.to));
    let mut around: Vec<_> = all.iter().filter(is_around).cloned().collect();
    around.append(&mut again);
    result.problems = problems;
    (result, done, around)
}

/// Whether a copy still has the size and date of its original. Some drives keep dates only to 2 seconds.
fn is_same(one: &Content, other: &Content) -> bool {
    match (one, other) {
        (Some((size, Some(date))), Some((other_size, Some(other_date)))) => {
            let apart = date.duration_since(*other_date).unwrap_or_else(|error| error.duration());
            size == other_size && apart <= std::time::Duration::from_secs(2)
        }
        _ => false,
    }
}

impl Made {
    fn new(
        original: &Path,
        (path, identity, content): (PathBuf, Identity, Content),
        kind: Kind,
        is_top: bool,
        old: Old,
    ) -> Self {
        let (replaced, aside) = match old {
            Old::None => (None, None),
            Old::Trashed(old) => (Some(old), None),
            Old::Aside(old) => (None, Some(old)),
        };
        Self {
            path,
            identity,
            content,
            kind,
            is_top,
            replaced,
            aside,
            is_final: false,
            original: original.into(),
            is_extracted: false,
        }
    }

    pub(crate) fn extracted(archive: &Path, made: (PathBuf, Identity, Content), kind: Kind, is_top: bool) -> Self {
        Self { is_extracted: true, ..Self::new(archive, made, kind, is_top, Old::None) }
    }

    pub fn is_top(&self) -> bool {
        self.is_top
    }

    pub(crate) fn is_unchanged(&self) -> bool {
        self.check().is_ok()
    }

    pub(crate) fn kind(&self) -> Kind {
        self.kind
    }

    pub(crate) fn is_extracted(&self) -> bool {
        self.is_extracted
    }

    /// Whether the original isn't there any more as it was copied. Folders don't count, only what is in them.
    pub(crate) fn is_last(&self) -> bool {
        if self.is_extracted {
            return self.kind != Kind::Folder && fs::symlink_metadata(literal(&self.original)).is_err();
        }
        self.kind != Kind::Folder
            && !system::look(&self.original).is_ok_and(|(_, data)| match self.kind {
                Kind::File => data.is_file() && is_same(&content(&data), &self.content),
                _ => !data.is_file(),
            })
    }

    pub(crate) fn has_replaced_for_good(&self) -> bool {
        self.is_final
    }

    /// Checks that nobody changed it since.
    fn check(&self) -> Result<Chosen, Problem> {
        let (identity, data) = system::look(&self.path)?;
        crate::actions::compare(&identity, &data, &self.identity, Some(&self.content))?;
        let is_dir = self.kind == Kind::Folder;
        let modified = data.modified().ok().map(seconds);
        Ok(Chosen { path: self.path.clone(), is_dir, size: data.len(), modified, who: Some(identity) })
    }

    /// After undo has put it into the trash: brings back what it had replaced. `None` if that can be tried again.
    pub(crate) fn bring_back_old(&self, problems: &mut Vec<String>) -> Option<()> {
        let is_free = |path: &Path| {
            fs::symlink_metadata(literal(path)).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        };
        if self.is_final && is_free(&self.path) {
            problems.push(gone_for_good(&self.path));
        }
        let Some(old) = self.replaced.as_ref().filter(|_| is_free(&self.path)) else { return Some(()) };
        bring_back(old, problems).then_some(())
    }
}

fn gone_for_good(path: &Path) -> String {
    format!("The old “{}” isn't back, because it was deleted permanently.", name_of(path))
}

/// `false` if it can be tried again.
fn bring_back(old: &Trashed, problems: &mut Vec<String>) -> bool {
    let name = name_of(&old.from);
    match trash::restore(old) {
        Ok(true) => true,
        Ok(false) => {
            problems.push(format!("“{name}” is back, but other people may have more or less access to it."));
            true
        }
        Err(problem) => {
            problems.push(format!(
                "What was replaced is still in the {}: {}",
                crate::actions::TRASH,
                problem.explain(&name, &name)
            ));
            !problem.may_pass()
        }
    }
}

/// What undo puts into the trash: whole folders if there is nothing else in them, and otherwise file by file. Also what
/// it leaves alone.
pub(crate) fn to_undo(made: &[Made]) -> (Vec<Chosen>, Vec<String>) {
    let ours: HashMap<_, _> = made.iter().map(|made| (made.path.as_path(), made)).collect();
    let mut whole: HashSet<&Path> = HashSet::new();
    let (mut chosen, mut problems) = (Vec::new(), Vec::new());
    // Folders come before what is in them.
    for one in made {
        if one.path.ancestors().skip(1).any(|folder| whole.contains(folder)) {
            continue;
        }
        let is_folder = one.kind == Kind::Folder;
        match one.check() {
            Ok(_) if is_folder && !is_unchanged(&one.path, &ours) => {}
            Ok(this) => {
                if is_folder {
                    whole.insert(&one.path);
                }
                chosen.push(this);
            }
            // Already where undo would bring it.
            Err(Problem::Gone) => {}
            Err(problem) => problems.push(problem.explain(&name_of(&one.path), &name_of(&one.path))),
        }
    }
    (chosen, problems)
}

/// Whether everything in it is ours and as we left it.
fn is_unchanged(folder: &Path, ours: &HashMap<&Path, &Made>) -> bool {
    let Ok(mut entries) = fs::read_dir(literal(folder)) else { return false };
    entries.all(|entry| {
        let Ok(entry) = entry else { return false };
        let path = folder.join(entry.file_name());
        let Some(made) = ours.get(path.as_path()) else { return false };
        made.check().is_ok() && (made.kind != Kind::Folder || is_unchanged(&path, ours))
    })
}

/// Removes the folders that are empty now.
pub(crate) fn remove_empty(made: &[Made]) {
    for one in made.iter().rev().filter(|one| one.kind == Kind::Folder) {
        // Fails if something is in it.
        let _ = system::remove_name(&one.path, &one.identity);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Another program put something into the copied folder just before it was counted for deleting it for good.
    #[test]
    #[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
    fn only_copies_are_deleted() {
        let base = std::env::var("GGB_BROWSE_FOLDER").map_or_else(|_| std::env::temp_dir(), PathBuf::from);
        let base = base.join(format!("target-copy-only-{}", std::process::id()));
        let folder = base.join("d");
        fs::create_dir_all(folder.join("theirs")).unwrap();
        for name in ["ours", "changed", "mine", "theirs/inner"] {
            fs::write(folder.join(name), name).unwrap();
        }
        let made = ["", "ours", "changed"].map(|name| {
            let path = if name.is_empty() { folder.clone() } else { folder.join(name) };
            let (who, data) = system::look(&path).unwrap();
            let kind = if data.is_dir() { Kind::Folder } else { Kind::File };
            Made::new(&path, (path.clone(), who, content(&data)), kind, name.is_empty(), Old::None)
        });
        fs::write(folder.join("changed"), "changed since").unwrap();
        let chosen = Chosen::new(folder.clone(), true, 0, None);
        let progress = Progress::default();
        let question = crate::destroy::scan(&[chosen], true, &progress).ok().unwrap();
        let question = question.only_copies(made.into()).ok().unwrap();
        assert!(question.lines().iter().any(|line| line.contains("1 file and 1 folder")), "{:?}", question.lines());
        let (report, _) = crate::destroy::run(question, &progress, &|| {});
        assert!(report.done.is_empty() && !folder.join("ours").exists());
        assert!(["changed", "mine", "theirs/inner"].iter().all(|name| folder.join(name).exists()));
        fs::remove_dir_all(&base).unwrap();
    }

    /// Only reads. Nothing is moved, whatever comes out.
    #[test]
    fn whole_drives_are_refused() {
        let base = std::env::temp_dir();
        let root = base.ancestors().last().unwrap();
        let chosen = Chosen::new(root.into(), true, 0, None);
        let empty = Path::new("no such folder");
        let (task, problems) = scan(&[chosen], empty, true, &Progress::default());
        assert!(task.is_empty());
        assert!(problems[0].ends_with("is a whole drive, so it can't be moved."), "{problems:?}");
    }

    #[test]
    fn numbers() {
        let name = |name: &str, is_dir| numbered(OsStr::new(name), 2, is_dir).into_string().unwrap();
        assert_eq!(name("report.txt", false), "report (2).txt");
        assert_eq!(name("a.b", true), "a.b (2)");
        assert_eq!(name(".hidden", false), ".hidden (2)");
        assert_eq!(name("no ending", false), "no ending (2)");
    }
}
