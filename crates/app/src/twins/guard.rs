//! Makes sure that one copy stays whenever another one goes. Every file is checked right before and after.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};

use super::read::{self, Print, State, Trouble};
use super::{Group, Twin};
use crate::actions::{Problem, patiently};
use crate::jobs::Progress;
use crate::trash::Chosen;

/// Asked about each thing that is about to be deleted, and again when that is done.
pub(crate) trait Watch {
    /// Nothing happens to the file if this fails.
    fn before(&mut self, path: &Path, progress: &Progress) -> Result<(), Problem>;
    /// If this fails, the file should come back.
    fn after(&mut self) -> Result<(), Problem>;
}

/// For everything that isn't a duplicate.
pub(crate) struct Anything;

impl Watch for Anything {
    fn before(&mut self, _: &Path, _: &Progress) -> Result<(), Problem> {
        Ok(())
    }

    fn after(&mut self) -> Result<(), Problem> {
        Ok(())
    }
}

/// The copies of one file that aren't ticked.
struct Keep {
    size: u64,
    print: Print,
    files: Vec<Twin>,
}

/// The one that stays, for as long as others of its group go.
struct Held {
    group: usize,
    path: PathBuf,
    state: State,
    file: File,
}

pub struct Guard {
    groups: Vec<Keep>,
    /// What may go, and the group it is in.
    ticked: HashMap<PathBuf, (usize, State)>,
    /// Whether to read everything again.
    is_deep: bool,
    held: Option<Held>,
    /// As long as this is open, no other window can delete duplicates.
    _turn: Option<File>,
}

fn other(why: &str) -> Problem {
    Problem::Other(io::Error::other(why.to_owned()))
}

fn problem(trouble: Trouble) -> Problem {
    match trouble {
        Trouble::Cloud => Problem::Cloud,
        Trouble::Changed => Problem::Changed,
        Trouble::Unreadable(problem) => problem,
        Trouble::Stopped => other("it was stopped"),
    }
}

/// The number of names doesn't matter here.
pub(super) fn is_same(now: &State, before: &State) -> bool {
    now.who.id.is_some() && now.who == before.who && now.content == before.content
}

/// Opens it so that nobody can change, rename or delete it. Only Windows can do that.
fn hold(path: &Path) -> Result<File, Problem> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ};
        // This also refuses what is only on the internet.
        drop(read::open(path).map_err(problem)?);
        let mut how = fs::OpenOptions::new();
        how.read(true).share_mode(FILE_SHARE_READ).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        patiently(|| Ok(how.open(crate::folder::literal(path))?))
    }
    #[cfg(not(windows))]
    patiently(|| read::open(path).map_err(problem))
}

fn check(file: &mut File, before: &State, print: Option<(&Print, u64)>, progress: &Progress) -> Result<(), Problem> {
    let state = read::state(file).map_err(problem)?;
    if !is_same(&state, before) {
        return Err(Problem::Changed);
    }
    if let Some((print, size)) = print {
        let now = read::whole(file, size, &mut |_| !progress.is_stopped()).map_err(problem)?;
        if now != *print || !is_same(&read::state(file).map_err(problem)?, before) {
            return Err(Problem::Changed);
        }
    }
    Ok(())
}

impl Guard {
    /// Also returns what is to be deleted. `ticked` tells for each file of a group whether it goes. Groups in which
    /// none would stay are left out, whatever the window did.
    pub fn new<'a>(groups: impl IntoIterator<Item = (&'a Group, Vec<bool>)>, is_deep: bool) -> (Self, Vec<Chosen>) {
        let mut this = Self { groups: Vec::new(), ticked: HashMap::new(), is_deep, held: None, _turn: None };
        let mut chosen = Vec::new();
        for (group, ticks) in groups {
            let is_going = |at: usize| ticks.get(at).copied().unwrap_or(false);
            let all = || group.files.iter().enumerate().filter(|(_, file)| file.may_go());
            let files: Vec<_> = all().filter(|(at, _)| !is_going(*at)).map(|(_, file)| file.clone()).collect();
            if files.is_empty() {
                continue;
            }
            for (_, file) in all().filter(|(at, _)| is_going(*at)) {
                this.ticked.insert(file.path.clone(), (this.groups.len(), file.state.clone()));
                let one = Chosen::new(file.path.clone(), false, group.size, file.modified);
                chosen.push(Chosen { who: Some(file.state.who.clone()), ..one });
            }
            this.groups.push(Keep { size: group.size, print: group.print, files });
        }
        (this, chosen)
    }

    /// Waits for nobody: two windows could each delete the copy that the other one keeps.
    pub(crate) fn take_turn(&mut self, folder: &Path) -> io::Result<()> {
        crate::unfinished::make_private(folder)?;
        let file =
            File::options().create(true).truncate(false).read(true).write(true).open(folder.join("duplicates.lock"))?;
        file.try_lock().map_err(|error| match error {
            fs::TryLockError::WouldBlock => io::Error::other("another window is deleting duplicates"),
            fs::TryLockError::Error(error) => error,
        })?;
        self._turn = Some(file);
        Ok(())
    }

    /// From now on, both files are read again before one goes.
    pub(crate) fn read_again(&mut self) {
        self.is_deep = true;
        self.held = None;
    }

    /// How many groups these files are from.
    pub(crate) fn groups_of<'a>(&self, paths: impl Iterator<Item = &'a Path>) -> usize {
        let mut groups: Vec<_> = paths.filter_map(|path| Some(self.ticked.get(path)?.0)).collect();
        groups.sort_unstable();
        groups.dedup();
        groups.len()
    }

    /// Finds one that is still as it was.
    fn hold_one(&mut self, group: usize, progress: &Progress) -> Result<&mut Held, Problem> {
        if self.held.as_ref().is_none_or(|held| held.group != group) {
            self.held = None;
            let Keep { size, print, files } = &self.groups[group];
            let print = self.is_deep.then_some((print, *size));
            self.held = files.iter().find_map(|twin| {
                let mut file = hold(&twin.path).ok()?;
                check(&mut file, &twin.state, print, progress).ok()?;
                Some(Held { group, path: twin.path.clone(), state: twin.state.clone(), file })
            });
        }
        self.held.as_mut().ok_or_else(|| other("the copy that would stay is in use, gone or has changed"))
    }
}

impl Watch for Guard {
    fn before(&mut self, path: &Path, progress: &Progress) -> Result<(), Problem> {
        let (group, before) = self.ticked.get(path).cloned().ok_or(Problem::Replaced)?;
        let print = self.is_deep.then(|| (self.groups[group].print, self.groups[group].size));
        let kept = self.hold_one(group, progress)?.state.who.clone();
        if kept == before.who || kept.id.is_none() {
            return Err(other("it is the same file as the copy that would stay"));
        }
        let mut file = read::open(path).map_err(problem)?;
        check(&mut file, &before, print.as_ref().map(|(print, size)| (print, *size)), progress)?;
        // Reading can take long.
        self.after()
    }

    fn after(&mut self) -> Result<(), Problem> {
        let Some(held) = &mut self.held else { return Err(Problem::Gone) };
        // Whether the name still leads to it, and whether that is still what was compared.
        let by_name = read::open(&held.path).and_then(|file| read::state(&file));
        let is_there = by_name.is_ok_and(|state| is_same(&state, &held.state))
            && read::state(&held.file).is_ok_and(|state| is_same(&state, &held.state));
        if !is_there {
            self.held = None;
            return Err(other("the copy that would stay is gone or has changed"));
        }
        Ok(())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// What rule 1 relies on.
    #[test]
    fn a_held_file_stays() {
        let top = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
        for top in [top.to_owned(), std::env::temp_dir()] {
            let top = top.join(format!("target-hold-{}", std::process::id()));
            let folder = top.join("folder/deep");
            fs::create_dir_all(&folder).unwrap();
            let file = folder.join("file");
            fs::write(&file, "content").unwrap();
            let held = hold(&file).unwrap();
            // Others can still read it.
            assert_eq!(fs::read(&file).unwrap(), b"content");
            assert!(fs::write(&file, "x").is_err());
            assert!(File::options().append(true).open(&file).is_err());
            assert!(fs::remove_file(&file).is_err());
            assert!(fs::rename(&file, folder.join("other")).is_err());
            fs::write(folder.join("new"), "x").unwrap();
            assert!(fs::rename(folder.join("new"), &file).is_err());
            assert!(fs::rename(top.join("folder"), top.join("moved")).is_err());
            assert!(fs::remove_dir_all(top.join("folder")).is_err());
            assert_eq!(fs::read(&file).unwrap(), b"content");
            drop(held);
            // And nobody can be holding it for writing.
            let writer = File::options().append(true).open(&file).unwrap();
            assert!(matches!(hold(&file), Err(Problem::InUse)));
            drop(writer);
            fs::remove_dir_all(top).unwrap();
        }
    }
}
