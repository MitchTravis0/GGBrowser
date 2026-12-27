//! Keeps an index up to date.
//!
//! A change says what a file is like now, not what happened to it. So applying one twice does no
//! harm, and a change may already describe a later moment than the ones around it. Once the last
//! change to every file has been applied, the index is the same as a fresh one.
//!
//! Between two calls of `apply`, a file's folder can be unknown, because the change that brings
//! the folder hasn't come yet. Such a file and everything in it is *lost*: kept, but never found.

use std::collections::HashMap;

use hashbrown::HashTable;

use crate::fold::fold_into;
use crate::index::{BuildError, DIR, GONE, Index, LOST, NO_PARENT};

/// What one file or folder is like now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// Identifies the file on its drive for as long as it exists, and is never used again.
    pub file: u64,
    /// One for each hard link. Empty if the file is gone. Only the first counts for a folder.
    pub names: Vec<Name>,
    pub size: u64,
    /// Bytes it takes on the drive.
    pub used: u64,
    /// Seconds since 1970, UTC.
    pub modified: i64,
    pub is_dir: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name {
    /// The folder this name is in. `None` for the top of a drive.
    pub folder: Option<u64>,
    /// See `Entry::name`.
    pub name: Vec<u8>,
}

/// What is at one name in a folder now. For systems that report the names that changed, not the files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub folder: u64,
    /// See `Entry::name`.
    pub name: Vec<u8>,
    /// `None` if nothing has this name now.
    pub found: Option<Found>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    /// See `Change::file`, except that it may be used again after the file is gone.
    pub file: u64,
    pub size: u64,
    /// Bytes it takes on the drive.
    pub used: u64,
    /// Seconds since 1970, UTC.
    pub modified: i64,
    pub is_dir: bool,
}

/// What is left to do after `Live::apply_seen`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Left {
    /// Folders that are gone, or were moved out of sight for now.
    pub gone: Vec<u64>,
    /// The other names, with their folders, of files that lost one. The file may also have changed under the
    /// name that is gone, so look at these too.
    pub look: Vec<(u64, Vec<u8>)>,
}

/// An index that can change.
///
/// Changes add entries at the end and mark old ones as gone. `compact` removes those.
pub struct Live {
    index: Index,
    /// The file each entry belongs to.
    files: Vec<u64>,
    /// Finds the entries of a file. Holds only IDs, because `files` has the rest.
    by_file: HashTable<u32>,
    /// Entries whose folder is unknown, with the folder they should be in. They have no parent.
    waiting: HashMap<u32, u64>,
    gone: usize,
    shape: u64,
}

impl Live {
    /// `files` gives the file of each entry. `waiting` lists entries that were given no parent only
    /// because their folder, named here, wasn't found.
    ///
    /// # Panics
    ///
    /// If `files` doesn't have one item for each entry.
    pub fn new(index: Index, files: Vec<u64>, waiting: &[(u32, u64)]) -> Self {
        assert_eq!(index.len(), files.len(), "each entry needs a file");
        let mut live = Self {
            index,
            files,
            by_file: HashTable::new(),
            waiting: waiting.iter().copied().collect(),
            gone: 0,
            shape: 0,
        };
        live.fill_table();
        live.connect(false);
        live
    }

    /// For searching. IDs keep their meaning until the next call of `compact`.
    pub fn index(&self) -> &Index {
        &self.index
    }

    pub(crate) fn files(&self) -> &[u64] {
        &self.files
    }

    /// Entries whose folder is unknown, with that folder, in order.
    pub(crate) fn waiting_entries(&self) -> Vec<(u32, u64)> {
        let mut waiting: Vec<_> = self.waiting.iter().map(|(&id, &folder)| (id, folder)).collect();
        waiting.sort_unstable();
        waiting
    }

    /// The date of a folder, if there is an entry for it.
    pub fn folder_date(&self, file: u64) -> Option<i64> {
        self.folder(file).map(|id| self.index.modified(id))
    }

    /// The file an entry belongs to.
    pub fn file(&self, id: u32) -> u64 {
        self.files[id as usize]
    }

    /// Entries that exist, whether lost or not.
    pub fn count(&self) -> usize {
        self.index.len() - self.gone
    }

    /// Entries whose folder is unknown, not counting what is inside them.
    pub fn waiting(&self) -> usize {
        self.waiting.len()
    }

    /// Memory held, except for a little while files are waiting.
    pub fn heap_bytes(&self) -> usize {
        self.index.heap_bytes() + 8 * self.files.capacity() + self.by_file.allocation_size()
    }

    /// Applies changes. They can be in any order, except that the last one for a file counts.
    ///
    /// If there is an error, nothing was changed.
    pub fn apply(&mut self, changes: &[Change]) -> Result<(), BuildError> {
        self.check(changes)?;
        let had_lost = !self.waiting.is_empty();
        let mut folder_went = false;
        for change in changes {
            folder_went |= self.set(change);
        }
        if folder_went {
            self.leave_gone_folders();
        }
        self.connect(had_lost);
        Ok(())
    }

    /// Applies what was seen at some names, and new dates of folders. If a name comes more than once, the
    /// last one counts.
    ///
    /// If there is an error, nothing was changed.
    pub fn apply_seen(&mut self, seen: &[Seen], dates: &[(u64, i64)]) -> Result<Left, BuildError> {
        let mut touched = HashMap::<(u64, &[u8]), Option<Found>>::new();
        // Every file that has one of these names now, with those names, or that had one before.
        let mut files = HashMap::<u64, (Option<Found>, Vec<Name>)>::new();
        // The last one first, because a folder that is moved meanwhile can be seen in two places.
        for Seen { folder, name, found } in seen.iter().rev() {
            if touched.contains_key(&(*folder, &**name)) {
                continue;
            }
            touched.insert((*folder, name), *found);
            if let Some(found) = found {
                let (now, names) = files.entry(found.file).or_default();
                now.get_or_insert(*found);
                names.push(Name { folder: Some(*folder), name: name.clone() });
            }
        }
        let is_known = |(&(folder, name), found): (&(u64, &[u8]), &Option<Found>)| {
            found.is_some_and(|found| {
                self.entries(found.file).any(|id| self.folder_of(id) == Some(folder) && self.index.name(id) == name)
            })
        };
        if !touched.iter().all(is_known) {
            // One pass over everything takes about a millisecond, and saves a table of all names.
            let mut is_touched = vec![false; self.index.len()];
            for (folder, _) in touched.keys() {
                if let Some(id) = self.folder(*folder) {
                    is_touched[id as usize] = true;
                }
            }
            for (i, &parent) in self.index.parents.iter().enumerate() {
                if parent != NO_PARENT
                    && is_touched[parent as usize]
                    && touched.contains_key(&(self.files[parent as usize], self.index.name(i as u32)))
                {
                    files.entry(self.files[i]).or_default();
                }
            }
            for (&id, &folder) in &self.waiting {
                if touched.contains_key(&(folder, self.index.name(id))) {
                    files.entry(self.files[id as usize]).or_default();
                }
            }
        }

        let mut left = Left::default();
        let mut changes = Vec::with_capacity(files.len());
        for (file, (found, mut names)) in files {
            let old: Vec<u32> = self.entries(file).collect();
            let was = old.first().map(|&id| Found {
                file,
                size: self.index.size(id),
                used: self.index.used(id),
                modified: self.index.modified(id),
                is_dir: self.index.is_dir(id),
            });
            let Some(now) = found.or(was) else { continue };
            for id in old {
                let (folder, name) = (self.folder_of(id), self.index.name(id));
                let is_kept = folder.is_none_or(|folder| !touched.contains_key(&(folder, name)));
                // Another kind of file means that this one got the number of an older one.
                if is_kept && self.index.is_dir(id) == now.is_dir {
                    names.push(Name { folder, name: name.to_vec() });
                }
            }
            if names.is_empty() && now.is_dir {
                left.gone.push(file);
            }
            if found.is_none() && !now.is_dir {
                left.look.extend(names.iter().filter_map(|name| Some((name.folder?, name.name.clone()))));
            }
            changes.push(Change {
                file,
                names,
                size: now.size,
                used: now.used,
                modified: now.modified,
                is_dir: now.is_dir,
            });
        }
        // So that the same changes always give the same index.
        changes.sort_unstable_by_key(|change| change.file);
        self.apply(&changes)?;
        for &(folder, date) in dates {
            if let Some(id) = self.folder(folder) {
                self.index.modified[id as usize] = date;
            }
        }
        Ok(left)
    }

    /// Whether a file has hard links.
    pub(crate) fn has_more_names(&self, file: u64) -> bool {
        self.entries(file).nth(1).is_some()
    }

    /// The entry of a folder, if there is one.
    pub fn folder(&self, file: u64) -> Option<u32> {
        self.entries(file).find(|&id| self.index.is_dir(id))
    }

    /// Changes whenever something was added, removed, renamed or moved, or got another ID. A `Visible`
    /// made before is void then. New sizes and dates don't count.
    pub fn shape(&self) -> u64 {
        self.shape
    }

    /// Whether enough entries are gone for `compact` to be worth its time.
    pub fn should_compact(&self) -> bool {
        self.gone > 10_000 && self.gone > self.index.len() / 8
    }

    /// Removes entries that are gone. This changes IDs, so older results and `Visible` are void.
    pub fn compact(&mut self) {
        if self.gone == 0 {
            return;
        }
        self.shape += 1;
        let index = &mut self.index;
        let mut next = 0;
        let new_ids: Vec<u32> = index
            .flags
            .iter()
            .map(|flags| {
                let id = next;
                next += u32::from(flags & GONE == 0);
                id
            })
            .collect();
        // Everything moves towards the start, so this needs no second copy of the index.
        let mut to = 0;
        let (mut names, mut folded) = (0, 0);
        for from in 0..new_ids.len() {
            let name = index.name_at[from] as usize..index.name_at[from + 1] as usize;
            let fold = index.folded_at[from] as usize..index.folded_at[from + 1] as usize;
            if index.flags[from] & GONE != 0 {
                continue;
            }
            index.name_at[to] = names as u32;
            index.folded_at[to] = folded as u32;
            index.names.copy_within(name.clone(), names);
            index.folded.copy_within(fold.clone(), folded);
            names += name.len();
            folded += fold.len();
            let parent = index.parents[from];
            index.parents[to] = if parent == NO_PARENT { NO_PARENT } else { new_ids[parent as usize] };
            index.sizes[to] = index.sizes[from];
            index.used[to] = index.used[from];
            index.modified[to] = index.modified[from];
            index.flags[to] = index.flags[from];
            self.files[to] = self.files[from];
            to += 1;
            // Entry `from + 1` still needs its start, so only write an end that is behind it.
            if to <= from {
                index.name_at[to] = names as u32;
                index.folded_at[to] = folded as u32;
            }
        }
        index.name_at[to] = names as u32;
        index.folded_at[to] = folded as u32;
        index.name_at.truncate(to + 1);
        index.folded_at.truncate(to + 1);
        index.names.truncate(names);
        index.folded.truncate(folded);
        index.parents.truncate(to);
        index.sizes.truncate(to);
        index.used.truncate(to);
        index.modified.truncate(to);
        index.flags.truncate(to);
        self.files.truncate(to);
        self.waiting = self.waiting.iter().map(|(&id, &folder)| (new_ids[id as usize], folder)).collect();
        self.gone = 0;
        self.fill_table();
    }

    /// Refuses changes that can't be stored, so that `apply` never stops halfway.
    fn check(&self, changes: &[Change]) -> Result<(), BuildError> {
        let mut entries = self.index.len();
        let mut bytes = self.index.folded.len().max(self.index.names.len());
        for name in changes.iter().flat_map(|change| &change.names) {
            if name.name.is_empty() || name.name.contains(&0) {
                return Err(BuildError::BadName);
            }
            entries += 1;
            // No character gets more than three times as long when folded.
            bytes += 3 * name.name.len() + 1;
        }
        // The highest ID stands for "no parent".
        if entries >= NO_PARENT as usize || bytes > u32::MAX as usize {
            return Err(BuildError::TooLarge);
        }
        Ok(())
    }

    /// Makes the entries of one file match a change, leaving new links to folders for `connect`.
    /// Returns whether an entry of a folder went, which may have left others inside it.
    fn set(&mut self, change: &Change) -> bool {
        let mut old: Vec<u32> = self.entries(change.file).collect();
        old.sort_unstable();
        let mut folder_went = false;
        if old.first().is_some_and(|&id| self.index.is_dir(id) != change.is_dir) {
            for id in old.drain(..) {
                folder_went |= self.remove(id);
            }
        }
        let names = if change.is_dir { &change.names[..change.names.len().min(1)] } else { &change.names[..] };
        let mut wanted: Vec<&Name> = Vec::with_capacity(names.len());
        for name in names {
            if !wanted.contains(&name) {
                wanted.push(name);
            }
        }

        // Keep names that are still right, then those that only moved. The rest are made anew.
        for moved in [false, true] {
            wanted.retain(|want| {
                let fits = |&id: &u32| self.index.name(id) == want.name && (moved || self.folder_of(id) == want.folder);
                let Some(at) = old.iter().position(fits) else { return true };
                let id = old.swap_remove(at);
                if moved {
                    self.put_in(id, want.folder);
                }
                self.index.sizes[id as usize] = change.size;
                self.index.used[id as usize] = change.used;
                self.index.modified[id as usize] = change.modified;
                false
            });
        }
        for id in old {
            folder_went |= self.remove(id);
        }
        for want in wanted {
            self.push(change, want);
        }
        folder_went
    }

    fn push(&mut self, change: &Change, name: &Name) {
        let index = &mut self.index;
        let id = index.len() as u32;
        make_room(&mut index.names, name.name.len());
        index.names.extend_from_slice(&name.name);
        make_room(&mut index.folded, 3 * name.name.len() + 1);
        fold_into(&name.name, &mut index.folded);
        index.folded.push(0);
        let ends = (index.names.len() as u32, index.folded.len() as u32);
        add(&mut index.name_at, ends.0);
        add(&mut index.folded_at, ends.1);
        add(&mut index.parents, NO_PARENT);
        add(&mut index.sizes, change.size);
        add(&mut index.used, change.used);
        add(&mut index.modified, change.modified);
        add(&mut index.flags, if change.is_dir { DIR } else { 0 });
        add(&mut self.files, change.file);
        let files = &self.files;
        self.by_file.insert_unique(hash(change.file), id, |&id| hash(files[id as usize]));
        self.put_in(id, name.folder);
    }

    /// Returns whether it was a folder.
    fn remove(&mut self, id: u32) -> bool {
        self.shape += 1;
        let i = id as usize;
        if let Ok(entry) = self.by_file.find_entry(hash(self.files[i]), |&other| other == id) {
            entry.remove();
        }
        self.waiting.remove(&id);
        self.index.parents[i] = NO_PARENT;
        self.index.flags[i] = self.index.flags[i] & DIR | GONE;
        self.gone += 1;
        self.index.is_dir(id)
    }

    /// Takes an entry out of its folder. `connect` puts it in the new one.
    fn put_in(&mut self, id: u32, folder: Option<u64>) {
        self.shape += 1;
        self.index.parents[id as usize] = NO_PARENT;
        match folder {
            Some(folder) => self.waiting.insert(id, folder),
            None => self.waiting.remove(&id),
        };
    }

    /// Entries still in a folder that went are moved to its new entry if it was renamed. If it is
    /// really gone, they wait: a change that moves them, or something above them, is on its way.
    fn leave_gone_folders(&mut self) {
        for i in 0..self.index.len() {
            let parent = self.index.parents[i];
            if parent == NO_PARENT || self.index.flags[parent as usize] & GONE == 0 {
                continue;
            }
            let folder = self.files[parent as usize];
            // `connect` finds the new entry. Not here, because on a damaged drive that can be inside this one.
            self.put_in(i as u32, Some(folder));
        }
    }

    /// Puts waiting entries in their folders where possible, and works out what is lost.
    fn connect(&mut self, had_lost: bool) {
        for (id, folder) in self.waiting_entries() {
            // Changes that describe different moments can put two folders inside each other. Then
            // one waits, because following parents must always come to an end.
            if let Some(parent) = self.folder(folder)
                && !(self.index.is_dir(id) && self.index.is_at_or_in(parent, id))
            {
                self.index.parents[id as usize] = parent;
                self.waiting.remove(&id);
            }
        }
        if self.waiting.is_empty() {
            // Dropping the memory matters after a large batch.
            self.waiting = HashMap::new();
            if !had_lost {
                return;
            }
        }
        for flags in &mut self.index.flags {
            *flags &= !LOST;
        }
        if !self.waiting.is_empty() {
            let found = self.index.visible(|folder| !self.waiting.contains_key(&folder));
            for id in 0..self.index.len() as u32 {
                let flags = &mut self.index.flags[id as usize];
                if *flags & GONE == 0 && (!found.contains(id) || self.waiting.contains_key(&id)) {
                    *flags |= LOST;
                }
            }
        }
    }

    fn folder_of(&self, id: u32) -> Option<u64> {
        let parent = self.index.parent(id).map(|parent| self.files[parent as usize]);
        parent.or_else(|| self.waiting.get(&id).copied())
    }

    fn entries(&self, file: u64) -> impl Iterator<Item = u32> {
        self.by_file.iter_hash(hash(file)).copied().filter(move |&id| self.files[id as usize] == file)
    }

    fn fill_table(&mut self) {
        let files = &self.files;
        self.by_file.clear();
        self.by_file.reserve(files.len(), |&id| hash(files[id as usize]));
        for (id, &file) in files.iter().enumerate() {
            self.by_file.insert_unique(hash(file), id as u32, |&id| hash(files[id as usize]));
        }
    }
}

/// Files on a drive have numbers in a row, so mix them well.
fn hash(file: u64) -> u64 {
    let mut z = file.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn add<T>(values: &mut Vec<T>, value: T) {
    make_room(values, 1);
    values.push(value);
}

/// A full `Vec` would double, which is far too much memory for a few new files.
fn make_room<T>(values: &mut Vec<T>, more: usize) {
    if values.capacity() - values.len() < more {
        values.reserve_exact(more + values.len() / 32);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::index::{Entry, IndexBuilder};

    fn change(file: u64, is_dir: bool, names: &[(u64, &str)]) -> Change {
        let name = |&(folder, name): &(u64, &str)| Name {
            folder: Some(folder).filter(|&folder| folder != 0),
            name: name.as_bytes().to_vec(),
        };
        Change { file, names: names.iter().map(name).collect(), size: file * 10, used: file * 10, modified: 0, is_dir }
    }

    fn folder(file: u64, parent: u64, name: &str) -> Change {
        change(file, true, &[(parent, name)])
    }

    fn file(file: u64, parent: u64, name: &str) -> Change {
        change(file, false, &[(parent, name)])
    }

    fn live(changes: &[Change]) -> Live {
        let mut live = Live::new(IndexBuilder::default().finish().unwrap().0, Vec::new(), &[]);
        live.apply(changes).unwrap();
        live
    }

    /// Paths of everything that a search can find.
    fn paths(live: &Live) -> Vec<String> {
        let all = live.index().search(&"".parse().unwrap(), usize::MAX, &AtomicBool::new(false)).unwrap();
        let mut paths: Vec<_> =
            all.ids.iter().map(|&id| String::from_utf8(live.index().path(id, b'/')).unwrap()).collect();
        paths.sort();
        paths
    }

    #[test]
    fn renaming_and_moving_folders() {
        let mut live = live(&[file(4, 3, "x"), folder(3, 2, "b"), folder(2, 1, "a"), folder(1, 0, "C:")]);
        assert_eq!(paths(&live), ["C:", "C:/a", "C:/a/b", "C:/a/b/x"]);
        live.apply(&[folder(2, 1, "longer name")]).unwrap();
        assert_eq!(paths(&live), ["C:", "C:/longer name", "C:/longer name/b", "C:/longer name/b/x"]);
        // Swap the two folders, and rename both.
        live.apply(&[folder(2, 3, "in"), folder(3, 1, "out")]).unwrap();
        assert_eq!(paths(&live), ["C:", "C:/out", "C:/out/in", "C:/out/x"]);
        assert_eq!(live.count(), 4);
        live.compact();
        assert_eq!(paths(&live), ["C:", "C:/out", "C:/out/in", "C:/out/x"]);
        assert_eq!((live.count(), live.index().len()), (4, 4));
        live.apply(&[folder(3, 1, "o")]).unwrap();
        assert_eq!(paths(&live), ["C:", "C:/o", "C:/o/in", "C:/o/x"]);
    }

    /// Only a damaged or crafted drive has a folder with two names. Following parents must still end.
    #[test]
    fn a_folder_inside_itself() {
        let mut builder = IndexBuilder::default();
        let entry = |name, parent| Entry { name, parent, size: 0, used: 0, modified: 0, is_dir: true };
        let top = builder.push(entry(b"C:", None)).unwrap();
        let outer = builder.push(entry(b"a", Some(top))).unwrap();
        builder.push(entry(b"b", Some(outer))).unwrap();
        let mut live = Live::new(builder.finish().unwrap().0, vec![1, 2, 2], &[]);
        live.apply(&[folder(2, 2, "b")]).unwrap();
        assert_eq!(paths(&live), ["C:"]);
        live.apply(&[folder(2, 1, "a")]).unwrap();
        assert_eq!(paths(&live), ["C:", "C:/a"]);
    }

    #[test]
    fn hard_links() {
        let mut live =
            live(&[folder(1, 0, "C:"), folder(2, 1, "a"), change(3, false, &[(1, "x"), (2, "x"), (2, "y")])]);
        assert_eq!(paths(&live), ["C:", "C:/a", "C:/a/x", "C:/a/y", "C:/x"]);
        live.apply(&[change(3, false, &[(2, "y"), (1, "z"), (1, "z")])]).unwrap();
        assert_eq!(paths(&live), ["C:", "C:/a", "C:/a/y", "C:/z"]);
        live.apply(&[Change { size: 7, ..change(3, false, &[(2, "y"), (1, "z")]) }]).unwrap();
        assert_eq!(live.index().search(&"size:7".parse().unwrap(), 9, &AtomicBool::new(false)).unwrap().total, 2);
        live.apply(&[change(3, false, &[])]).unwrap();
        assert_eq!(paths(&live), ["C:", "C:/a"]);
    }

    #[test]
    fn lost_until_the_folder_is_known() {
        let mut live = live(&[folder(1, 0, "C:"), folder(3, 2, "b"), file(4, 3, "x")]);
        assert_eq!((paths(&live), live.waiting()), (vec!["C:".to_string()], 1));
        assert_eq!(live.index().visible(|_| true).count(), 1);
        live.compact();
        live.apply(&[folder(2, 1, "a")]).unwrap();
        assert_eq!((paths(&live).len(), live.waiting()), (4, 0));
        // The folder goes before we hear that something in it had been moved out.
        live.apply(&[change(2, true, &[])]).unwrap();
        assert_eq!(paths(&live), ["C:"]);
        live.apply(&[folder(3, 1, "b")]).unwrap();
        assert_eq!(paths(&live), ["C:", "C:/b", "C:/b/x"]);
    }

    #[test]
    fn folders_inside_each_other() {
        let mut live = live(&[folder(1, 0, "C:"), folder(2, 1, "a"), folder(3, 2, "b"), file(4, 3, "x")]);
        live.apply(&[folder(2, 3, "a")]).unwrap();
        assert_eq!((paths(&live), live.waiting()), (vec!["C:".to_string()], 1));
        live.apply(&[folder(3, 1, "b")]).unwrap();
        assert_eq!(paths(&live), ["C:", "C:/b", "C:/b/a", "C:/b/x"]);
        live.apply(&[folder(3, 3, "b")]).unwrap();
        assert_eq!(paths(&live), ["C:"]);
    }

    #[test]
    fn a_bad_change_changes_nothing() {
        let mut live = live(&[folder(1, 0, "C:")]);
        for name in ["", "a\0b"] {
            assert_eq!(live.apply(&[file(2, 1, "good"), file(3, 1, name)]), Err(BuildError::BadName));
        }
        assert_eq!(paths(&live), ["C:"]);
    }

    /// A made-up drive whose files have names in several folders and whose numbers are used again.
    #[test]
    fn names_seen_in_any_order() {
        use std::collections::{BTreeMap, BTreeSet};
        type Drive = BTreeMap<(u64, String), Found>;
        fn listed(live: &Live) -> BTreeSet<(Option<u64>, String, u64, u64, i64, bool)> {
            let index = live.index();
            let all = index.visible(|_| true);
            (0..index.len() as u32)
                .filter(|&id| all.contains(id))
                .map(|id| {
                    let name = String::from_utf8(index.name(id).to_vec()).unwrap();
                    let folder = index.parent(id).map(|parent| live.file(parent));
                    (folder, name, live.file(id), index.size(id), index.modified(id), index.is_dir(id))
                })
                .collect()
        }
        let mut state = 7u64;
        let mut random = move |below: usize| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (state >> 33) as usize % below
        };
        for round in 0..200 {
            let mut drive = Drive::new();
            let mut live = live(&[]);
            live.apply(&[folder(1, 0, "/")]).unwrap();
            let mut top_date = 0;
            for step in 0..60 {
                // Several changes, of which only the names are known afterwards.
                let mut names = Vec::new();
                let before = drive.clone();
                for _ in 0..=random(6) {
                    let folders: Vec<u64> =
                        [1].into_iter().chain(drive.values().filter(|f| f.is_dir).map(|f| f.file)).collect();
                    let free = (2..).find(|file| drive.values().all(|found| found.file != *file)).unwrap();
                    let place = (folders[random(folders.len())], format!("n{}", random(4)));
                    let some = drive.keys().nth(random(drive.len().max(1))).cloned();
                    match (random(6), some) {
                        (0 | 1, _) if !drive.contains_key(&place) => {
                            let is_dir = random(2) == 0;
                            let size = if is_dir { 0 } else { step };
                            drive.insert(place.clone(), Found { file: free, size, used: size, modified: 0, is_dir });
                            names.push(place);
                        }
                        (2, Some(old)) => {
                            let found = drive[&old];
                            if !found.is_dir || drive.keys().all(|(folder, _)| *folder != found.file) {
                                drive.remove(&old);
                                names.push(old);
                            }
                        }
                        (3, Some(old)) if !drive.contains_key(&place) => {
                            let mut above = place.0;
                            while above != 1 && above != drive[&old].file {
                                above = drive.iter().find(|(_, found)| found.file == above).unwrap().0.0;
                            }
                            // A folder can't go into itself.
                            if above == 1 {
                                let found = drive.remove(&old).unwrap();
                                drive.insert(place.clone(), found);
                                names.extend([old, place]);
                            }
                        }
                        (4, Some(old)) if !drive[&old].is_dir && !drive.contains_key(&place) => {
                            drive.insert(place.clone(), drive[&old]);
                            names.push(place);
                        }
                        // Nobody can know what was written through a name that came and went unseen.
                        (5, Some(old))
                            if !drive[&old].is_dir && before.get(&old).is_some_and(|f| f.file == drive[&old].file) =>
                        {
                            let file = drive[&old].file;
                            for found in drive.values_mut().filter(|found| found.file == file) {
                                found.size += 100;
                            }
                            names.push(old);
                        }
                        _ => top_date += 1,
                    }
                }
                let mut seen: Vec<Seen> = names
                    .into_iter()
                    .map(|key| Seen { found: drive.get(&key).copied(), folder: key.0, name: key.1.into_bytes() })
                    .collect();
                for i in (1..seen.len()).rev() {
                    seen.swap(i, random(i + 1));
                }
                let left = live.apply_seen(&seen, &[(1, top_date)]).unwrap();
                let again: Vec<Seen> = left
                    .look
                    .into_iter()
                    .map(|(folder, name)| {
                        let key = (folder, String::from_utf8(name.clone()).unwrap());
                        Seen { folder, name, found: drive.get(&key).copied() }
                    })
                    .collect();
                assert_eq!(live.apply_seen(&again, &[]).unwrap(), Left::default());
                if step % 20 == 0 {
                    live.compact();
                }
                let mut wanted: BTreeSet<_> = drive
                    .iter()
                    .map(|((folder, name), f)| (Some(*folder), name.clone(), f.file, f.size, f.modified, f.is_dir))
                    .collect();
                wanted.insert((None, "/".into(), 1, 10, top_date, true));
                assert_eq!(listed(&live), wanted, "round {round}, step {step}");
                assert_eq!(live.waiting(), 0);
            }
        }
    }

    #[test]
    fn a_folder_that_is_between_two_places() {
        let mut live = live(&[]);
        live.apply(&[folder(1, 0, "/"), folder(2, 1, "a"), folder(3, 1, "b"), folder(4, 2, "x"), file(5, 4, "in")])
            .unwrap();
        let seen = |folder, name: &str, found| Seen { folder, name: name.into(), found };
        let x = Found { file: 4, size: 0, used: 0, modified: 0, is_dir: true };
        assert_eq!(live.apply_seen(&[seen(2, "x", None)], &[]).unwrap().gone, [4]);
        assert_eq!(live.index().visible(|_| true).count(), 3);
        assert_eq!(live.apply_seen(&[seen(3, "y", Some(x))], &[]).unwrap(), Left::default());
        assert_eq!(live.index().visible(|_| true).count(), 5);
        // Seen in both, and the later look is right.
        live.apply_seen(&[seen(3, "y", Some(x)), seen(2, "x", Some(x))], &[]).unwrap();
        let id = live.folder(4).unwrap();
        assert_eq!(live.index().path(id, b'/'), b"/a/x");
    }
}
