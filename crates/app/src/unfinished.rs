//! The list of what an action is about to do, so that a crash or a power cut leaves no mystery files behind.
//!
//! It holds names of files, so it is in a folder that only the user, administrators and the system can read, and it is
//! deleted when the action ends.

use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::actions::{Content, Identity, Problem, content, patiently, system};
use crate::copy::Aside;
use crate::folder::{literal, path_of};
use crate::trash::{self, Plan, Trashed};

const HEADER: &str = "ggbrowser unfinished 1";

/// Where the lists are.
pub fn folder() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
    } else {
        let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
        state.or_else(|| Some(std::env::home_dir()?.join(".local/state")))
    };
    Some(base.filter(|base| base.is_absolute())?.join(if cfg!(windows) { "GGBrowser" } else { "ggbrowser" }))
}

/// A list that is in use. The lock on it ends with the process, however that ends.
pub struct List {
    path: PathBuf,
    _file: File,
}

impl List {
    /// Returns once it is on the disk.
    pub fn write(folder: &Path, plans: &[Plan]) -> io::Result<Self> {
        make_private(folder)?;
        let path = folder.join(format!("{}.list", crate::trash::hold_name(plans.len()).trim_matches('.')));
        let mut file = File::create_new(&path)?;
        file.lock()?;
        let mut text = format!("{HEADER}\n");
        for plan in plans {
            if let Some(line) = line_of(plan) {
                text += &line;
                text.push('\n');
            }
        }
        // So that a list that was cut off isn't taken for a whole one.
        text += "end\n";
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        Ok(Self { path, _file: file })
    }

    /// Everything is done.
    pub fn finish(self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// The same for copying and moving, which adds a line for each file, because nobody knows before who it will be.
pub struct CopyList {
    path: PathBuf,
    file: File,
    /// Those that couldn't be removed.
    remains: usize,
}

const COPY_HEADER: &str = "ggbrowser copying 3";
const MOVE_HEADER: &str = "ggbrowser moving 3";
const EXTRACT_HEADER: &str = "ggbrowser extracting 1";
const PACK_HEADER: &str = "ggbrowser packing 1";
/// Without the lines about files that are set aside.
const OLD_HEADERS: [&str; 2] = ["ggbrowser copying 2", "ggbrowser moving 2"];

impl CopyList {
    /// Returns once it is on the disk.
    pub(crate) fn write(folder: &Path, total: usize, is_move: bool) -> io::Result<Self> {
        Self::begin(folder, total, if is_move { MOVE_HEADER } else { COPY_HEADER })
    }

    /// For the one folder that an archive is extracted into.
    pub(crate) fn extracting(folder: &Path) -> io::Result<Self> {
        Self::begin(folder, 1, EXTRACT_HEADER)
    }

    /// For one archive.
    pub(crate) fn packing(folder: &Path) -> io::Result<Self> {
        Self::begin(folder, 1, PACK_HEADER)
    }

    fn begin(folder: &Path, total: usize, header: &str) -> io::Result<Self> {
        make_private(folder)?;
        let path = folder.join(format!("{}.list", crate::trash::random_name(total, "copy").trim_matches('.')));
        let mut file = File::create_new(&path)?;
        file.lock()?;
        file.write_all(format!("{header}\n{total}\n").as_bytes())?;
        file.sync_all()?;
        Ok(Self { path, file, remains: 0 })
    }

    /// A copy of `from` with this name comes next.
    pub(crate) fn next(&mut self, path: &Path, from: &Path) -> io::Result<()> {
        self.file.write_all(format!("+ {} {}\n", hex(path), hex(from)).as_bytes())
    }

    /// An old file is about to go to the trash, for the new one that waits at `new_at`. Returns once that is on the disk.
    pub(crate) fn replacing(&mut self, plan: &Plan, new_at: &Path, new_who: &Identity) -> io::Result<()> {
        let (drive, number) = new_who.id.unwrap_or_default();
        let old = line_of(plan).unwrap_or_default();
        self.file.write_all(format!("~ {} {drive} {number} {old}\n", hex(new_at)).as_bytes())?;
        self.file.sync_all()
    }

    /// Now it is there.
    pub(crate) fn trashed(&mut self, old: &Trashed) -> io::Result<()> {
        let (drive, number) = old.identity.id.unwrap_or_default();
        #[cfg(windows)]
        let rights: Vec<_> = old.rights.numbers().iter().map(|number| format!("{number:x}")).collect();
        #[cfg(not(windows))]
        let rights = ["-"];
        let (at, info) = (hex(&old.at), hex(&old.info));
        self.file.write_all(format!("t {at} {info} {drive} {number} {}\n", rights.join(",")).as_bytes())
    }

    /// An old file is about to be set aside, for the new one that waits at `new_at`. Returns once that is on the disk.
    pub(crate) fn setting_aside(
        &mut self,
        old: &Aside,
        new_at: &Path,
        (new_who, new_content): (&Identity, &Content),
    ) -> io::Result<()> {
        let one = |path: &Path, who: &Identity, content: &Content| {
            let (drive, number) = who.id.unwrap_or_default();
            format!("{} {drive} {number} {}", hex(path), numbers(content))
        };
        let (new, old_one) = (one(new_at, new_who, new_content), one(&old.at, &old.who, &old.content));
        self.file.write_all(format!("a {} {old_one} {new}\n", hex(&old.from)).as_bytes())?;
        self.file.sync_all()
    }

    /// Now it is. On some drives it has another number under its new name.
    pub(crate) fn is_aside(&mut self, who: &Identity) -> io::Result<()> {
        let Some((drive, number)) = who.id else { return Ok(()) };
        self.file.write_all(format!("s {drive} {number}\n").as_bytes())
    }

    /// Something is left for the next start.
    pub(crate) fn keep(&mut self) {
        self.remains += 1;
    }

    /// The second name should be gone by now. If not, the list stays.
    pub(crate) fn check_hold(&mut self, plan: &Plan) {
        self.remains += usize::from(plan.hold.as_ref().is_some_and(|hold| exists(hold)));
    }

    /// Now it exists, and this is who it is.
    pub(crate) fn created(&mut self, who: &Identity) -> io::Result<()> {
        let Some((drive, number)) = who.id else { return Ok(()) };
        self.file.write_all(format!("= {drive} {number}\n").as_bytes())
    }

    /// One is complete and has its name.
    pub(crate) fn named(&mut self) {
        // Only for the number that the next start shows.
        let _ = self.file.write_all(b"!\n");
    }

    /// Removes a file that didn't get its name.
    pub(crate) fn remove(&mut self, path: &Path, who: &Identity) {
        match patiently(|| system::remove_name(path, who)) {
            Ok(()) | Err(Problem::Gone) => {}
            Err(_) => self.remains += 1,
        }
    }

    /// Returns how many temporary files are left. Then the list stays too.
    pub(crate) fn finish(self) -> usize {
        if self.remains == 0 {
            let _ = fs::remove_file(&self.path);
        }
        self.remains
    }
}

#[cfg(unix)]
pub(crate) fn make_private(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(folder)
}

/// The user's own folders are private already.
#[cfg(not(unix))]
pub(crate) fn make_private(folder: &Path) -> io::Result<()> {
    fs::create_dir_all(folder)
}

pub(crate) fn hex(path: &Path) -> String {
    path.as_os_str().as_encoded_bytes().iter().map(|byte| format!("{byte:02x}")).collect()
}

pub(crate) fn from_hex(text: &str) -> Option<PathBuf> {
    Some(path_of(&bytes_of(text)?))
}

pub(crate) fn bytes_of(hex: &str) -> Option<Vec<u8>> {
    let digits = hex.as_bytes().chunks(2);
    digits.map(|two| u8::from_str_radix(std::str::from_utf8(two).ok()?, 16).ok()).collect()
}

/// Size and date, as exactly as the system tells it.
fn numbers(content: &Content) -> String {
    let date = |date: SystemTime| Some(date.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_nanos().to_string());
    match content {
        Some((size, time)) => format!("{size}:{}", time.and_then(date).unwrap_or("-".into())),
        None => "-".into(),
    }
}

/// `None` if there is no date, because the size alone says too little.
fn from_numbers(text: &str) -> Content {
    let (size, date) = text.split_once(':')?;
    let date: u128 = date.parse().ok()?;
    let date = Duration::new(u64::try_from(date / 1_000_000_000).ok()?, (date % 1_000_000_000) as u32);
    Some((size.parse().ok()?, Some(SystemTime::UNIX_EPOCH.checked_add(date)?)))
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(literal(path)).is_ok()
}

fn line_of(plan: &Plan) -> Option<String> {
    let (drive, number) = plan.who.id?;
    let hold = plan.hold.as_deref().map_or("-".into(), hex);
    Some(format!("{} {drive} {number} {hold} {}", plan.links, hex(&plan.path)))
}

fn plan_of(line: &str) -> Option<Plan> {
    let mut parts = line.split(' ');
    let links = parts.next()?.parse().ok()?;
    let who = who_of(parts.next()?, parts.next()?)?;
    let hold = match parts.next()? {
        "-" => None,
        hold => Some(from_hex(hold)?),
    };
    Some(Plan { path: from_hex(parts.next()?)?, who, links, hold })
}

/// Links and files only, so it is never a folder.
fn who_of(drive: &str, number: &str) -> Option<Identity> {
    Some(Identity { id: Some((drive.parse().ok()?, number.parse().ok()?)), created: None, is_dir: false })
}

fn read(text: &str) -> Option<Vec<Plan>> {
    let mut lines = text.strip_prefix(HEADER)?.trim_start().lines();
    let plans = lines.by_ref().take_while(|line| *line != "end").map(plan_of);
    let plans: Option<Vec<_>> = plans.collect();
    plans.filter(|_| text.ends_with("end\n"))
}

/// A temporary file, or a link.
struct Temporary {
    path: PathBuf,
    /// What it is a copy of.
    from: PathBuf,
    who: Option<Identity>,
}

/// A file that was about to replace another.
struct Replacing {
    new_at: PathBuf,
    new_who: Identity,
    old: Plan,
    /// Where the old one is now, if that was noted.
    trashed: Option<Trashed>,
}

impl Replacing {
    /// The old one has gone, and the new one hasn't got its name.
    fn is_halfway(&self) -> bool {
        !exists(&self.old.path) && system::identify(&self.new_at).is_ok_and(|who| who == self.new_who)
    }
}

/// A file that was about to replace another where there is no trash.
struct Waiting {
    old: Aside,
    new_at: PathBuf,
    new_who: Option<Identity>,
    new_content: Content,
}

/// Who is at this path, if it is this file. Some drives give files new numbers, for example when they are renamed or
/// plugged in again. Then size and date have to do, down to the smallest part that the drive keeps.
fn find(path: &Path, who: Option<&Identity>, before: &Content) -> Option<(Identity, bool)> {
    let (now, data) = system::look(path).ok()?;
    let is_unchanged = data.is_file() && before.is_some() && content(&data) == *before;
    (is_unchanged || Some(&now) == who).then_some((now, is_unchanged))
}

impl Waiting {
    /// Finishes replacing, or brings the old one back. Never deletes the only complete one of the two. Returns what is
    /// worth saying although everything is settled.
    fn end(&self, finish: bool, temporary: &mut [Temporary]) -> Result<Option<String>, String> {
        let Aside { from: place, at, who, content: before } = &self.old;
        let name = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let explain = |problem: Problem| format!("{} ({})", problem.explain(&name(place), &name(place)), at.display());
        if !exists(at) {
            // Either it never got that name, or everything is done.
            return Ok(None);
        }
        let Some((who, is_unchanged)) = find(at, Some(who), before) else {
            return Err(format!("{} is a different file now, so it was left alone.", at.display()));
        };
        let old = Aside { who, ..self.old.clone() };
        let keep = |why: &str| match old.keep() {
            Ok(path) if path == *place => Ok(None),
            Ok(path) => Ok(Some(format!("The old “{}” was kept as “{}”. {why}", name(place), name(&path)))),
            Err(problem) => Err(explain(problem)),
        };
        let remove = || {
            system::write_through(&[place]).map_err(|error| explain(error.into()))?;
            if !is_unchanged {
                return keep("It has changed since.");
            }
            match patiently(|| system::remove_unchanged(at, &old.who, before)) {
                Ok(()) | Err(Problem::Gone) => Ok(None),
                Err(problem) => Err(explain(problem)),
            }
        };
        if !exists(place) {
            return match find(&self.new_at, self.new_who.as_ref(), &self.new_content) {
                Some((new, true)) if finish => {
                    patiently(|| system::rename(&self.new_at, place, &new, Some(&self.new_content)))
                        .map_err(explain)?;
                    remove()
                }
                _ => keep(""),
            };
        }
        match find(place, self.new_who.as_ref(), &self.new_content) {
            Some(_) if finish => remove(),
            Some(_) if temporary.iter().any(|one| one.path == self.new_at && !exists(&one.from)) => {
                keep("The new one has moved completely, so it stays, too.")
            }
            // Back to where it waited.
            Some((new, true)) => {
                let (new, _) = patiently(|| system::rename(place, &self.new_at, &new, Some(&self.new_content)))
                    .map_err(explain)?;
                if let Some(one) = temporary.iter_mut().find(|one| one.path == self.new_at) {
                    one.who = Some(new);
                }
                keep("")
            }
            Some((_, false)) => keep("The new one has changed since, so it stays."),
            None => keep("Another file has its place now."),
        }
    }
}

#[derive(Default)]
struct Copying {
    total: usize,
    finished: usize,
    temporary: Vec<Temporary>,
    replacing: Vec<Replacing>,
    waiting: Vec<Waiting>,
}

fn read_copy(text: &str) -> Option<Copying> {
    let headers = [COPY_HEADER, MOVE_HEADER, EXTRACT_HEADER, PACK_HEADER].into_iter().chain(OLD_HEADERS);
    let mut lines = headers.into_iter().find_map(|header| text.strip_prefix(header))?.trim_start().lines();
    let mut list = Copying { total: lines.next()?.parse().ok()?, ..Copying::default() };
    for line in lines {
        // The last line can be cut off. Then it isn't noted who that file is.
        let (what, rest) = line.split_once(' ').unwrap_or((line, ""));
        let parts: Vec<_> = rest.split(' ').collect();
        match (what, &parts[..]) {
            ("!", _) => list.finished += 1,
            ("+", [path, from]) => {
                if let (Some(path), Some(from)) = (from_hex(path), from_hex(from)) {
                    list.temporary.push(Temporary { path, from, who: None });
                }
            }
            ("=", [drive, number]) => {
                if let Some(last) = list.temporary.last_mut() {
                    last.who = who_of(drive, number);
                }
            }
            ("~", [new_at, drive, number, ..]) => {
                let old = rest.splitn(4, ' ').nth(3).and_then(plan_of);
                if let (Some(new_at), Some(new_who), Some(old)) = (from_hex(new_at), who_of(drive, number), old) {
                    list.replacing.push(Replacing { new_at, new_who, old, trashed: None });
                }
            }
            ("t", [at, info, drive, number, rights]) => {
                if let Some(last) = list.replacing.last_mut() {
                    last.trashed = trashed_of(&last.old.path, [at, info, drive, number, rights]);
                }
            }
            ("a", [from, at, drive, number, content, new_at, new_drive, new_number, new_content]) => {
                if let (Some(from), Some(at), Some(who), Some(new_at)) =
                    (from_hex(from), from_hex(at), who_of(drive, number), from_hex(new_at))
                {
                    list.waiting.push(Waiting {
                        old: Aside { from, at, who, content: from_numbers(content) },
                        new_at,
                        new_who: who_of(new_drive, new_number),
                        new_content: from_numbers(new_content),
                    });
                }
            }
            ("s", [drive, number]) => {
                if let (Some(last), Some(who)) = (list.waiting.last_mut(), who_of(drive, number)) {
                    last.old.who = who;
                }
            }
            _ => {}
        }
    }
    Some(list)
}

fn trashed_of(from: &Path, [at, info, drive, number, rights]: [&str; 5]) -> Option<Trashed> {
    #[cfg(windows)]
    let rights = {
        let numbers: Result<Vec<_>, _> = rights.split(',').map(|number| u32::from_str_radix(number, 16)).collect();
        crate::rights::Rights::from_numbers(numbers.ok()?)?
    };
    #[cfg(not(windows))]
    let _ = rights;
    Some(Trashed {
        from: from.into(),
        at: from_hex(at)?,
        info: from_hex(info)?,
        identity: who_of(drive, number)?,
        content: None,
        #[cfg(windows)]
        rights,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum What {
    Trash,
    Copy,
    Move,
    Extract,
    Pack,
}

/// Files that were being replaced, and can still be replaced or not.
pub struct Halfway<'a> {
    /// One of them.
    pub path: &'a Path,
    pub count: usize,
    pub is_in_trash: bool,
}

/// What an earlier run of the program didn't finish. Locked, so that no other window offers the same.
pub struct Left {
    path: PathBuf,
    _file: File,
    pub what: What,
    pub plans: Vec<Plan>,
    temporary: Vec<Temporary>,
    replacing: Vec<Replacing>,
    waiting: Vec<Waiting>,
    pub total: usize,
    /// How many are gone from their place, or were copied or moved.
    pub finished: usize,
}

impl Left {
    /// Those whose old one is in the trash or set aside.
    pub fn halfway(&self) -> Option<Halfway<'_>> {
        let waiting: Vec<_> = self.waiting.iter().filter(|one| exists(&one.old.at)).collect();
        if let [first, ..] = waiting[..] {
            return Some(Halfway { path: &first.old.from, count: waiting.len(), is_in_trash: false });
        }
        let one = self.replacing.iter().find(|one| one.is_halfway())?;
        Some(Halfway { path: &one.old.path, count: 1, is_in_trash: true })
    }

    /// Removes leftovers, or brings the file back if one is all that is left of it. A file that was being replaced is
    /// finished. Says what didn't work.
    pub fn tidy(self) -> Vec<String> {
        self.end(true)
    }

    /// The same, but brings back the old one of a file that was being replaced.
    pub fn bring_back(self) -> Vec<String> {
        self.end(false)
    }

    fn end(mut self, finish: bool) -> Vec<String> {
        let mut problems = Vec::new();
        let name = |path: &Path| path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        #[cfg(windows)]
        for one in self.replacing.iter().filter(|one| !finish && one.trashed.is_none() && one.is_halfway()) {
            // It is in the trash, but nobody noted where. The second name is still there in that case.
            let Plan { path, who, hold: Some(hold), .. } = &one.old else { continue };
            if patiently(|| system::rename(hold, path, who, None)).is_ok() {
                problems.push(format!(
                    "“{}” is back, but other people may have more or less access to it. It is also still in the {}.",
                    name(path),
                    crate::actions::TRASH
                ));
            }
        }
        // Everything is done then, and there is only something to say.
        let mut notes = problems.len();
        #[cfg(windows)]
        for plan in self.plans.iter().chain(self.replacing.iter().map(|one| &one.old)) {
            if let Err(problem) = trash::tidy(plan) {
                let hold = plan.hold.as_deref().unwrap_or(&plan.path);
                problems.push(format!("{} ({})", problem.explain(&name(hold), &name(&plan.path)), hold.display()));
            }
        }
        for one in self.replacing.iter().filter(|one| one.is_halfway()) {
            let old = &one.old.path;
            let result = match &one.trashed {
                _ if finish => patiently(|| system::rename(&one.new_at, old, &one.new_who, None)).map(|_| true),
                Some(trashed) => trash::restore(trashed),
                None => Err(Problem::Emptied),
            };
            match result {
                Ok(true) => {}
                Ok(false) => problems
                    .push(format!("“{}” is back, but other people may have more or less access to it.", name(old))),
                Err(problem) => {
                    let why = match problem {
                        Problem::Emptied if one.trashed.is_none() => format!(
                            "The app doesn't know where “{}” is in the {}. You can bring it back from there yourself.",
                            name(old),
                            crate::actions::TRASH
                        ),
                        problem => problem.explain(&name(old), &name(old)),
                    };
                    problems.push(format!("{why} ({}) Both files are kept.", old.display()));
                    // Without either of them in its place, nothing else is touched.
                    return problems;
                }
            }
        }
        let before = problems.len();
        for one in &self.waiting {
            match one.end(finish, &mut self.temporary) {
                Ok(note) => {
                    notes += usize::from(note.is_some());
                    problems.extend(note);
                }
                Err(problem) => problems.push(problem),
            }
        }
        if problems.len() > before && self.waiting.iter().any(|one| !exists(&one.old.from)) {
            // The new one may be all there is.
            return problems;
        }
        for Temporary { path, from, who } in &self.temporary {
            let result = match who {
                _ if !exists(path) => Ok(()),
                // Can only happen if the disk lost something in a power cut.
                Some(_) if self.what == What::Move && !exists(from) => {
                    problems.push(format!(
                        "{} is a copy of {}, which is gone, so it was kept. Rename it to use it.",
                        path.display(),
                        from.display()
                    ));
                    Ok(())
                }
                // The list doesn't say that it is a folder.
                Some(who) if self.what == What::Extract => {
                    crate::archive::remove(path, &Identity { is_dir: true, ..who.clone() })
                }
                Some(who) => patiently(|| system::remove_name(path, who)),
                // It ended right after making the folder. Works only if nothing is in it.
                None if self.what == What::Extract && fs::remove_dir(literal(path)).is_ok() => Ok(()),
                None if self.what == What::Pack
                    && fs::symlink_metadata(literal(path)).is_ok_and(|data| data.len() == 0) =>
                {
                    patiently(|| Ok(fs::remove_file(literal(path))?))
                }
                None => {
                    problems.push(format!(
                        "{} is probably the start of a copy, but that isn't certain, so it was left alone. If it is empty, you can delete it.",
                        path.display()
                    ));
                    Ok(())
                }
            };
            if let Err(problem) = result
                && !matches!(problem, Problem::Gone)
            {
                problems.push(format!("{} ({})", problem.explain(&name(path), &name(path)), path.display()));
            }
        }
        if problems.len() == notes {
            let _ = fs::remove_file(&self.path);
        }
        problems
    }
}

/// Finds the lists of runs that ended too early.
pub fn left(folder: &Path) -> Vec<Left> {
    let Ok(entries) = fs::read_dir(folder) else { return Vec::new() };
    let lists =
        entries.flatten().map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|x| x == "list"));
    lists
        .filter_map(|path| {
            let mut file = File::options().read(true).write(true).open(&path).ok()?;
            if let Err(TryLockError::WouldBlock | TryLockError::Error(_)) = file.try_lock() {
                // Still in use.
                return None;
            }
            let mut text = String::new();
            file.read_to_string(&mut text).ok()?;
            if let Some(Copying { total, finished, temporary, replacing, waiting }) = read_copy(&text) {
                let what = match () {
                    () if text.starts_with("ggbrowser moving") => What::Move,
                    () if text.starts_with(EXTRACT_HEADER) => What::Extract,
                    () if text.starts_with(PACK_HEADER) => What::Pack,
                    () => What::Copy,
                };
                return Some(Left {
                    path,
                    _file: file,
                    what,
                    plans: Vec::new(),
                    temporary,
                    replacing,
                    waiting,
                    total,
                    finished,
                });
            }
            match read(&text) {
                Some(plans) if !plans.is_empty() => {
                    let finished = plans.iter().filter(|plan| fs::symlink_metadata(&plan.path).is_err()).count();
                    let total = plans.len();
                    Some(Left {
                        path,
                        _file: file,
                        what: What::Trash,
                        plans,
                        temporary: Vec::new(),
                        replacing: Vec::new(),
                        waiting: Vec::new(),
                        total,
                        finished,
                    })
                }
                // Ended while writing the list, so before doing anything.
                _ => {
                    if !text.is_empty() {
                        let _ = fs::remove_file(&path);
                    }
                    None
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The only list there. On Linux, a program that another test starts at that moment shares our locks for an
    /// instant, so it can still look as if it were in use.
    fn one_left(lists: &Path) -> Left {
        let start = std::time::Instant::now();
        loop {
            if let Some(one) = left(lists).pop() {
                return one;
            }
            assert!(start.elapsed().as_secs() < 5, "nothing is left over");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Ended right after the old file went to the trash. Then both ways out.
    #[test]
    #[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
    fn replaced_halfway() {
        let base = std::env::var("GGB_BROWSE_FOLDER").map_or_else(|_| std::env::temp_dir(), PathBuf::from);
        for (is_noted, is_held) in [(true, false), (false, cfg!(windows)), (false, false)] {
            for finish in [true, false] {
                let base = base.join(format!("target-copy-halfway-{}", std::process::id()));
                fs::create_dir(&base).unwrap();
                let [path, new, from] = ["file", ".ggb-1.part", "from"].map(|name| base.join(name));
                fs::write(&path, "old").unwrap();
                fs::write(&new, "new").unwrap();
                fs::write(&from, "new").unwrap();
                let who = system::identify(&new).unwrap();
                let lists = base.join("lists");
                let mut list = CopyList::write(&lists, 1, true).unwrap();
                list.next(&new, &from).unwrap();
                list.created(&who).unwrap();
                let plan = trash::plan(&trash::Chosen::new(path.clone(), false, 3, None), ".ggb-1.hold").unwrap();
                list.replacing(&plan, &new, &who).unwrap();
                let old = trash::trash(&plan).unwrap();
                if is_noted {
                    list.trashed(&old).unwrap();
                }
                if is_held {
                    // Ended before the note, so the second name is still there.
                    fs::hard_link(&old.at, plan.hold.as_ref().unwrap()).unwrap();
                }
                drop(list);

                let left = one_left(&lists);
                assert_eq!((left.what, left.halfway().map(|one| one.path)), (What::Move, Some(&*path)));
                let problems = if finish { left.tidy() } else { left.bring_back() };
                let now = |path: &Path| fs::read_to_string(path).ok();
                if finish || is_noted || is_held {
                    assert_eq!(problems.len(), usize::from(is_held && !finish), "{problems:?}");
                    assert!(!lists.read_dir().unwrap().any(|_| true));
                    assert!(plan.hold.as_ref().is_none_or(|hold| !hold.exists()));
                    assert_eq!(now(&path).unwrap(), if finish { "new" } else { "old" });
                    assert!(!new.exists() && now(&from).unwrap() == "new");
                } else {
                    // Nobody knows where the old one is, so nothing is touched.
                    assert_eq!(problems.len(), 1);
                    assert!(!path.exists() && now(&new).unwrap() == "new");
                }
                assert_eq!(now(&old.at).is_some(), finish || !is_noted);
                if old.at.exists() {
                    fs::remove_file(&old.at).unwrap();
                    fs::remove_file(&old.info).unwrap();
                }
                fs::remove_dir_all(&base).unwrap();
            }
        }
    }

    /// Every state that a crash can leave where there is no trash, also on drives that give files new numbers.
    #[test]
    #[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
    fn set_aside() {
        #[derive(Clone, Copy, PartialEq, Debug)]
        enum At {
            NotYet,
            Aside,
            Named,
            /// And the original has gone.
            Arrived,
            Edited,
            Foreign,
            OldEdited,
            Lost,
            Done,
        }
        let base = std::env::var("GGB_BROWSE_FOLDER").map_or_else(|_| std::env::temp_dir(), PathBuf::from);
        let states =
            [At::NotYet, At::Aside, At::Named, At::Edited, At::Foreign, At::OldEdited, At::Lost, At::Done, At::Arrived];
        for (state, finish) in states.into_iter().flat_map(|state| [(state, true), (state, false)]) {
            // Moving within the drive has no temporary file.
            for (is_renumbered, is_rename) in [(false, false), (true, false), (false, true), (true, true)] {
                let base = base.join(format!("target-copy-aside-{}", std::process::id()));
                fs::create_dir(&base).unwrap();
                let [path, part, from, at] =
                    ["file.txt", ".ggb-1.part", "from", ".ggb-2.old"].map(|name| base.join(name));
                fs::write(&path, "old").unwrap();
                fs::write(&from, "newer").unwrap();
                let new = if is_rename { &from } else { &part };
                fs::write(new, "newer").unwrap();
                let look = |path: &Path| {
                    let (who, data) = system::look(path).unwrap();
                    let other = Identity { id: Some((1, 2)), created: None, is_dir: false };
                    (if is_renumbered { other } else { who }, content(&data))
                };
                let lists = base.join("lists");
                let mut list = CopyList::write(&lists, 1, is_rename).unwrap();
                if !is_rename {
                    list.next(&part, &from).unwrap();
                    list.created(&system::identify(&part).unwrap()).unwrap();
                }
                let (who, before) = look(&path);
                let old = Aside { from: path.clone(), at: at.clone(), who, content: before };
                let (new_who, new_content) = look(new);
                list.setting_aside(&old, new, (&new_who, &new_content)).unwrap();
                if state != At::NotYet {
                    fs::rename(&path, &at).unwrap();
                    list.is_aside(&old.who).unwrap();
                }
                match state {
                    At::Named | At::Edited | At::Done | At::Arrived => fs::rename(new, &path).unwrap(),
                    At::Foreign => fs::write(&path, "theirs").unwrap(),
                    At::OldEdited => fs::write(&at, "old, edited").unwrap(),
                    At::Lost => fs::remove_file(new).unwrap(),
                    _ => {}
                }
                match state {
                    At::Edited => fs::write(&path, "newer, edited").unwrap(),
                    At::Done => fs::remove_file(&at).unwrap(),
                    At::Arrived if !is_rename => fs::remove_file(&from).unwrap(),
                    _ => {}
                }
                drop(list);

                let left = one_left(&lists);
                let is_halfway = !matches!(state, At::NotYet | At::Done);
                assert_eq!(left.halfway().map(|one| (one.count, one.is_in_trash)), is_halfway.then_some((1, false)));
                let problems = if finish { left.tidy() } else { left.bring_back() };
                let case = format!("{state:?} {finish} {is_renumbered} {is_rename}: {problems:?}");
                let now = |path: &Path| fs::read_to_string(path).ok();
                let all: Vec<_> =
                    fs::read_dir(&base).unwrap().filter_map(|entry| now(&entry.unwrap().path())).collect();
                let has = |text: &str| all.iter().any(|one| one == text);
                let there = now(&path).unwrap_or_default();
                // Never lost, whatever happens.
                if !matches!(state, At::Lost | At::Edited) || !is_rename {
                    assert!(has("newer"), "{case}");
                }
                assert!(state != At::Edited || has("newer, edited"), "{case}");
                assert!(state != At::Foreign || (there == "theirs" && has("old")), "{case}");
                match state {
                    At::NotYet | At::Lost => assert_eq!(there, "old", "{case}"),
                    At::Arrived if !is_rename => {
                        assert_eq!((there.as_str(), problems.len()), ("newer", usize::from(!finish)), "{case}");
                        assert_eq!(now(&base.join("file (2).txt")), (!finish).then_some("old".into()), "{case}");
                        // Both are kept, and that is settled. The next start must not ask again.
                        assert!(!lists.read_dir().unwrap().any(|_| true), "{case}");
                    }
                    At::Aside | At::Named | At::Arrived => {
                        assert_eq!(there, if finish { "newer" } else { "old" }, "{case}");
                        assert_eq!(has("old"), !finish, "{case}");
                    }
                    At::Done => assert_eq!(there, "newer", "{case}"),
                    // With new numbers, nobody can tell that it is the old one.
                    At::OldEdited => assert!(has("old, edited"), "{case}"),
                    _ => {}
                }
                if matches!(state, At::NotYet | At::Aside | At::Named | At::Lost | At::Done) {
                    assert!(problems.is_empty() && !lists.read_dir().unwrap().any(|_| true), "{case}");
                    assert!(!at.exists() && !part.exists(), "{case}");
                }
                fs::remove_dir_all(&base).unwrap();
            }
        }
    }

    /// After a power cut, a disk can have lost the new name although the original is gone. Then the copy is all there is.
    #[test]
    fn the_only_copy_is_kept() {
        let base = std::env::temp_dir().join(format!("ggb-only-copy-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        for (is_move, has_original) in [(true, false), (true, true), (false, false)] {
            let [copy, from] = [".ggb-2.part", "from"].map(|name| base.join(name));
            fs::write(&copy, "all").unwrap();
            if has_original {
                fs::write(&from, "all").unwrap();
            }
            let lists = base.join("lists");
            let mut list = CopyList::write(&lists, 1, is_move).unwrap();
            list.next(&copy, &from).unwrap();
            list.created(&system::identify(&copy).unwrap()).unwrap();
            drop(list);
            let problems = one_left(&lists).tidy();
            let is_only_one = is_move && !has_original;
            assert_eq!((copy.exists(), problems.len()), (is_only_one, usize::from(is_only_one)));
            fs::remove_dir_all(&lists).unwrap();
            let _ = fs::remove_file(&from);
        }
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn lists_are_read_back() {
        let base = std::env::temp_dir().join(format!("ggb-unfinished-{}", std::process::id()));
        let path = std::path::absolute("a ä\u{1F600}.txt").unwrap();
        let who = Identity { id: Some((7, u128::MAX - 1)), created: None, is_dir: false };
        let plan = Plan { hold: Some(path.with_file_name("hold")), path, who, links: 1 };
        let folder = Plan { hold: None, ..plan.clone() };
        let list = List::write(&base, &[plan.clone(), folder.clone()]).unwrap();
        // In use, so not left over.
        assert!(left(&base).is_empty());
        let file = list.path.clone();
        drop(list);
        let found = vec![one_left(&base)];
        assert_eq!(found[0].plans, [plan, folder]);
        assert_eq!(found[0].finished, 2);
        assert!(left(&base).is_empty(), "two windows offer the same");
        drop(found);
        // Cut off.
        let text = fs::read_to_string(&file).unwrap();
        fs::write(&file, &text[..text.len() - 5]).unwrap();
        assert!(left(&base).is_empty() && !file.exists());
        fs::remove_dir_all(&base).unwrap();
    }
}
