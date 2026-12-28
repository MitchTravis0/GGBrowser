//! The groups that were found, what is ticked in them, and what of that is left after deleting.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use super::guard::{Guard, is_same};
use super::{Group, Twin, read};
use crate::trash::Chosen;

/// Which copy "Tick all but one" keeps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keep {
    Oldest,
    Newest,
    /// The one in this folder, or somewhere below.
    In(PathBuf),
}

struct Listed {
    group: Group,
    ticks: Vec<bool>,
    /// Gone or changed, but it can come back by undoing.
    away: Vec<bool>,
}

/// A line of the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    Group(usize),
    /// The group, and the place in it.
    File(usize, usize),
}

#[derive(Default)]
pub struct List {
    /// In the order in which they were found, so that their numbers stay.
    all: Vec<Listed>,
    rows: Vec<Row>,
    /// Looks whether these are still there.
    looks: Vec<Receiver<Vec<(PathBuf, bool)>>>,
}

impl Listed {
    fn is_there(&self, at: usize) -> bool {
        !self.away[at]
    }

    /// Those that may go or stay.
    fn own(&self) -> impl Iterator<Item = (usize, &Twin)> {
        self.group.files.iter().enumerate().filter(|(at, file)| self.is_there(*at) && file.may_go())
    }

    fn count(&self) -> usize {
        self.away.iter().filter(|away| !**away).count()
    }

    fn gain(&self) -> u64 {
        // One with other names elsewhere frees nothing, so best it is the one that stays.
        let freeing = self.own().filter(|(_, file)| frees(file)).count();
        let all = self.own().count();
        self.group.size * freeing.min(all.saturating_sub(1)) as u64
    }

    /// The only one that fits.
    fn one_to_keep(&self, keep: &Keep) -> Option<usize> {
        let by_date = |is_better: fn(i64, i64) -> bool| {
            let dates: Option<Vec<_>> = self.own().map(|(at, file)| Some((at, file.modified?))).collect();
            let dates = dates?;
            let (at, best) = *dates.iter().reduce(|a, b| if is_better(b.1, a.1) { b } else { a })?;
            (dates.iter().filter(|(_, date)| *date == best).count() == 1).then_some(at)
        };
        match keep {
            Keep::Oldest => by_date(|a, b| a < b),
            Keep::Newest => by_date(|a, b| a > b),
            Keep::In(folder) => {
                let mut fits = self.own().filter(|(_, file)| is_in(&file.path, folder));
                fits.next().filter(|_| fits.next().is_none()).map(|(at, _)| at)
            }
        }
    }
}

/// Whether the space is free once this one is gone.
fn frees(file: &Twin) -> bool {
    file.state.names <= 1
}

fn is_in(path: &Path, folder: &Path) -> bool {
    if !cfg!(windows) {
        return path.starts_with(folder);
    }
    let mut parts = path.components();
    folder.components().all(|one| parts.next().is_some_and(|part| part.as_os_str().eq_ignore_ascii_case(one)))
}

impl List {
    pub fn add(&mut self, new: Vec<Group>) {
        if new.is_empty() {
            return;
        }
        self.all.extend(new.into_iter().map(|group| {
            let count = group.files.len();
            Listed { group, ticks: vec![false; count], away: vec![false; count] }
        }));
        self.arrange();
    }

    /// Largest gain first. Groups with only one file left don't show.
    fn arrange(&mut self) {
        let mut order: Vec<_> = (0..self.all.len()).filter(|&at| self.all[at].count() > 1).collect();
        order.sort_by_key(|&at| std::cmp::Reverse((self.all[at].gain(), self.all[at].group.size)));
        self.rows.clear();
        for group in order {
            self.rows.push(Row::Group(group));
            let there = (0..self.all[group].away.len()).filter(|&at| self.all[group].is_there(at));
            self.rows.extend(there.map(|at| Row::File(group, at)));
        }
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn group(&self, at: usize) -> &Group {
        &self.all[at].group
    }

    pub fn file(&self, group: usize, at: usize) -> &Twin {
        &self.all[group].group.files[at]
    }

    /// How many copies are there, and how many bytes can be freed.
    pub fn about(&self, group: usize) -> (usize, u64) {
        (self.all[group].count(), self.all[group].gain())
    }

    pub fn groups(&self) -> usize {
        self.rows.iter().filter(|row| matches!(row, Row::Group(_))).count()
    }

    pub fn gain(&self) -> u64 {
        self.all.iter().filter(|one| one.count() > 1).map(Listed::gain).sum()
    }

    pub fn is_ticked(&self, group: usize, at: usize) -> bool {
        self.all[group].ticks[at]
    }

    /// Whether this one is left when the ticked ones are gone, if any are ticked.
    pub fn stays(&self, group: usize, at: usize) -> bool {
        let one = &self.all[group];
        !one.ticks[at] && one.group.files[at].may_go() && one.ticks.contains(&true)
    }

    /// Whether everything that would stay could be unplugged.
    pub fn keeps_only_removable(&self, group: usize) -> bool {
        let one = &self.all[group];
        one.ticks.contains(&true) && one.own().filter(|(at, _)| !one.ticks[*at]).all(|(_, file)| file.is_on_removable)
    }

    /// Ticks it or takes the tick away. Says why if that isn't possible.
    pub fn toggle(&mut self, group: usize, at: usize) -> Result<(), &'static str> {
        let one = &self.all[group];
        if one.ticks[at] {
            self.all[group].ticks[at] = false;
            return Ok(());
        }
        let file = &one.group.files[at];
        if file.is_system {
            return Err("The system or a program may need this copy, so it can't be ticked.");
        }
        if !file.may_go() || !one.is_there(at) {
            return Err("This drive can't say which file is which, so this copy can't be ticked.");
        }
        if one.own().filter(|(other, _)| *other != at && !one.ticks[*other]).count() == 0 {
            return Err(if one.own().count() == 1 {
                "This is the only copy outside the folders of the system and of programs, so it has to stay."
            } else {
                "One copy always has to stay. Take away another tick first."
            });
        }
        self.all[group].ticks[at] = true;
        Ok(())
    }

    /// Returns in how many groups nothing is ticked, because none or several fit.
    pub fn tick_all_but(&mut self, keep: &Keep) -> usize {
        let mut unclear = 0;
        for one in &mut self.all {
            let is_shown = one.count() > 1 && one.own().count() > 1;
            let stays = one.one_to_keep(keep).filter(|_| is_shown);
            let own: HashSet<_> = one.own().map(|(at, _)| at).collect();
            unclear += usize::from(is_shown && stays.is_none());
            for at in 0..one.ticks.len() {
                one.ticks[at] = own.contains(&at) && stays.is_some_and(|stays| stays != at);
            }
        }
        unclear
    }

    pub fn untick(&mut self) {
        self.all.iter_mut().for_each(|one| one.ticks.fill(false));
    }

    /// How many files, and how many bytes that frees.
    pub fn ticked(&self) -> (usize, u64) {
        self.all.iter().fold((0, 0), |(files, bytes), one| {
            let ticked: Vec<_> = (0..one.ticks.len()).filter(|&at| one.ticks[at]).collect();
            let freeing = ticked.iter().filter(|&&at| frees(&one.group.files[at])).count() as u64;
            (files + ticked.len(), bytes + freeing * one.group.size)
        })
    }

    /// What to delete, with what makes sure that one of each stays.
    pub fn to_delete(&self, for_good: bool) -> (Guard, Vec<Chosen>) {
        // The largest gain first, as shown. What is away can't be the one that stays.
        let groups = self.rows.iter().filter_map(|row| match row {
            Row::Group(at) if self.all[*at].ticks.contains(&true) => Some(&self.all[*at]),
            _ => None,
        });
        let there: Vec<_> = groups
            .map(|one| {
                let is_there = |at: &usize| one.is_there(*at);
                let places: Vec<_> = (0..one.away.len()).filter(is_there).collect();
                let files = places.iter().map(|&at| one.group.files[at].clone()).collect();
                (Group { files, ..one.group.clone() }, places.iter().map(|&at| one.ticks[at]).collect::<Vec<_>>())
            })
            .collect();
        Guard::new(there.iter().map(|(group, ticks)| (group, ticks.clone())), for_good)
    }

    /// All files in these folders or below.
    pub fn below(&self, folders: &[PathBuf]) -> Vec<PathBuf> {
        let files = self.all.iter().flat_map(|one| &one.group.files).map(|file| &file.path);
        files.filter(|path| folders.iter().any(|folder| is_in(path, folder))).cloned().collect()
    }

    /// Takes over new names, and returns them.
    pub fn rename(&mut self, new_name: impl Fn(&Path) -> Option<PathBuf>) -> Vec<PathBuf> {
        let mut renamed = Vec::new();
        for file in self.all.iter_mut().flat_map(|one| &mut one.group.files) {
            if let Some(path) = new_name(&file.path) {
                renamed.push(path.clone());
                file.path = path;
            }
        }
        renamed
    }

    /// Looks on another thread which files are still as they were, in the groups with one of these or with a tick.
    pub fn look_again(&mut self, paths: &[PathBuf], ready: impl FnOnce() + Send + 'static) {
        let paths: HashSet<_> = paths.iter().map(PathBuf::as_path).collect();
        let is_about = |one: &&Listed| {
            one.ticks.contains(&true) || one.group.files.iter().any(|file| paths.contains(file.path.as_path()))
        };
        let files: Vec<_> = self.all.iter().filter(is_about).flat_map(|one| one.group.files.clone()).collect();
        if files.is_empty() {
            return;
        }
        let (send, receive) = channel();
        self.looks.push(receive);
        std::thread::spawn(move || {
            let look = |file: Twin| {
                let now = read::open(&file.path).and_then(|open| read::state(&open));
                // Without a number, the date has to do. Those can't be ticked anyway.
                let is_there = now.is_ok_and(|now| {
                    is_same(&now, &file.state) || (now.who.id.is_none() && now.content == file.state.content)
                });
                (file.path, is_there)
            };
            let _ = send.send(files.into_iter().map(look).collect());
            ready();
        });
    }

    /// Takes over what came of looking. Returns whether something changed.
    pub fn follow(&mut self) -> bool {
        // One after the other, because the last one knows best.
        let Some(found) = self.looks.first().and_then(|look| look.try_recv().ok()) else { return false };
        self.looks.remove(0);
        let found: HashMap<_, _> = found.into_iter().collect();
        for one in &mut self.all {
            for at in 0..one.away.len() {
                if let Some(is_there) = found.get(&one.group.files[at].path) {
                    one.away[at] = !is_there;
                    one.ticks[at] &= is_there;
                }
            }
            // The one that would have stayed may be gone.
            if one.own().all(|(at, _)| one.ticks[at]) {
                one.ticks.fill(false);
            }
        }
        self.arrange();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::Identity;
    use crate::twins::read::State;

    fn group(size: u64, files: &[(&str, i64, bool)]) -> Group {
        let twin = |(at, &(path, date, is_system)): (usize, &(&str, i64, bool))| Twin {
            path: path.into(),
            state: State {
                who: Identity { id: Some((1, at as u128 + 1)), created: None, is_dir: false },
                content: Some((size, None)),
                names: 1,
            },
            modified: Some(date),
            is_system,
            is_on_removable: path.starts_with("stick"),
        };
        Group { size, print: [0; 32], files: files.iter().enumerate().map(twin).collect(), shares: false }
    }

    fn list() -> List {
        let mut list = List::default();
        list.add(vec![
            group(10, &[("a/1", 5, false), ("b/1", 3, false), ("stick/1", 9, false)]),
            group(50, &[("a/2", 5, false), ("a/x/2", 5, false)]),
            group(99, &[("a/3", 1, false), ("programs/3", 0, true)]),
        ]);
        list
    }

    #[test]
    fn largest_gain_first() {
        let list = list();
        let groups: Vec<_> =
            list.rows().iter().filter_map(|row| if let Row::Group(at) = row { Some(*at) } else { None }).collect();
        // The last one frees nothing, because a program needs its copy.
        assert_eq!((groups, list.gain()), (vec![1, 0, 2], 70));
        assert_eq!(list.ticked(), (0, 0));
    }

    #[test]
    fn one_always_stays() {
        let mut list = list();
        assert!(list.toggle(0, 0).is_ok() && list.toggle(0, 1).is_ok());
        assert!(list.toggle(0, 2).is_err());
        assert!(list.stays(0, 2) && list.keeps_only_removable(0) && !list.stays(1, 0));
        assert_eq!(list.ticked(), (2, 20));
        // One tick away, and another one fits again.
        assert!(list.toggle(0, 0).is_ok() && list.toggle(0, 2).is_ok());
        assert!(!list.keeps_only_removable(0));
        assert!(list.toggle(2, 0).is_err() && list.toggle(2, 1).is_err());
        assert_eq!(list.to_delete(false).1.len(), 2);
    }

    #[test]
    fn all_but_one() {
        let mut list = list();
        let ticks = |list: &List| list.all.iter().map(|one| one.ticks.clone()).collect::<Vec<_>>();
        // The two in the second group have the same date.
        assert_eq!(list.tick_all_but(&Keep::Oldest), 1);
        assert_eq!(ticks(&list), [vec![true, false, true], vec![false; 2], vec![false; 2]]);
        assert_eq!(list.tick_all_but(&Keep::Newest), 1);
        assert_eq!(ticks(&list)[0], [true, true, false]);
        // Several fit in "a", and only one below it.
        assert_eq!(list.tick_all_but(&Keep::In("a".into())), 1);
        assert_eq!(ticks(&list), [vec![false, true, true], vec![false; 2], vec![false; 2]]);
        assert_eq!(list.tick_all_but(&Keep::In("a/x".into())), 1);
        assert_eq!(ticks(&list), [vec![false; 3], vec![true, false], vec![false; 2]]);
        list.untick();
        assert_eq!(list.ticked(), (0, 0));
    }

    #[test]
    fn new_names_and_drives() {
        let mut list = list();
        let renamed = list.rename(|path| Some(Path::new("c").join(path.strip_prefix("a").ok()?)));
        assert_eq!(renamed, ["c/1", "c/2", "c/x/2", "c/3"].map(PathBuf::from));
        assert_eq!(list.below(&["stick".into(), "c/x".into()]), ["stick/1", "c/x/2"].map(PathBuf::from));
        assert!(list.below(&["a".into()]).is_empty());
    }

    #[test]
    fn other_names_free_nothing() {
        let mut list = list();
        list.all[0].group.files[0].state.names = 2;
        assert_eq!(list.about(0), (3, 20));
        list.all[0].group.files[1].state.names = 2;
        assert_eq!(list.about(0), (3, 10));
        list.tick_all_but(&Keep::Newest);
        assert_eq!(list.ticked(), (2, 0));
    }

    #[test]
    fn what_is_gone_leaves_its_group() {
        let mut list = list();
        list.tick_all_but(&Keep::Newest);
        let (send, receive) = channel();
        list.looks.push(receive);
        // The one that would have stayed.
        send.send(vec![("stick/1".into(), false), ("a/1".into(), true), ("a/2".into(), false)]).unwrap();
        assert!(list.follow() && !list.follow());
        assert_eq!(list.ticked(), (0, 0));
        assert_eq!((list.about(0), list.groups()), ((2, 10), 2));
        // After undoing, it is back.
        let (send, receive) = channel();
        list.looks.push(receive);
        send.send(vec![("stick/1".into(), true), ("a/2".into(), true)]).unwrap();
        assert!(list.follow());
        assert_eq!((list.about(0), list.groups()), ((3, 20), 3));
    }
}
