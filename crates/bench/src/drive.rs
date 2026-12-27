//! A made-up drive that changes, and reports its changes the way a real one does.
//!
//! Like the Windows change journal, it only says which file changed. What the file is like now has
//! to be looked up, and by then it may have changed again.

use std::collections::{BTreeMap, BTreeSet};

use ggb_core::{Change, Entry, Index, IndexBuilder, Name};

use crate::generate::Generator;
use crate::reference::Reference;
use crate::rng::Rng;

const TOP: u64 = 1;

pub struct Drive {
    files: BTreeMap<u64, Change>,
    /// The files with a name in each folder.
    inside: BTreeMap<u64, BTreeSet<u64>>,
    names: Generator,
    rng: Rng,
    next_file: u64,
    /// Every change so far, oldest first.
    pub journal: Vec<u64>,
}

impl Drive {
    pub fn new(count: usize, seed: u64) -> Self {
        let mut names = Generator::new(count, seed);
        let mut drive = Self {
            files: BTreeMap::new(),
            inside: BTreeMap::new(),
            names: Generator::new(1, seed ^ 0xD21),
            rng: Rng::new(seed ^ 0xC4A6),
            next_file: TOP,
            journal: Vec::new(),
        };
        for id in 0..count {
            let entry = names.next_entry(id);
            let name = Name { folder: entry.parent.map(|p| u64::from(p) + TOP), name: entry.name.to_vec() };
            drive.add(vec![name], entry.size, entry.modified, entry.is_dir);
        }
        drive
    }

    pub fn len(&self) -> usize {
        self.files.values().map(|file| file.names.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// What the file is like now. No names if it is gone.
    pub fn look_up(&self, file: u64) -> Change {
        let gone = Change { file, names: Vec::new(), size: 0, used: 0, modified: 0, is_dir: false };
        self.files.get(&file).cloned().unwrap_or(gone)
    }

    /// Builds both searches from what is there now, and gives the file of each entry.
    pub fn build(&self) -> (Index, Reference, Vec<u64>) {
        let mut builder = IndexBuilder::default();
        let mut reference = Reference::default();
        let mut files = Vec::new();
        let mut folders = vec![(None, TOP, None)];
        while let Some((parent, file, folder)) = folders.pop() {
            let item = &self.files[&file];
            for name in item.names.iter().filter(|name| name.folder == folder) {
                let entry = Entry {
                    name: &name.name,
                    parent,
                    size: item.size,
                    used: item.used,
                    modified: item.modified,
                    is_dir: item.is_dir,
                };
                let id = builder.push(entry).unwrap();
                reference.push(entry);
                files.push(file);
                if item.is_dir {
                    folders.extend(self.inside[&file].iter().map(|&inner| (Some(id), inner, Some(file))));
                }
            }
        }
        let (index, detached) = builder.finish().unwrap();
        assert_eq!((detached, index.len()), (0, self.len()));
        (index, reference, files)
    }

    /// Does one random thing. It can change many files, such as when a full folder is deleted.
    pub fn step(&mut self) {
        let file = self.any_file();
        match self.rng.below(100) {
            0..20 => self.create(),
            20..40 => {
                let item = self.files.get_mut(&file).unwrap();
                item.size = if item.is_dir { 0 } else { self.rng.next_u64() >> 40 };
                item.modified = 1_262_304_000 + self.rng.below(1 << 29) as i64;
                self.journal.push(file);
            }
            40..60 => self.rename(file, false),
            60..75 => self.rename(file, true),
            75..80 => self.add_link(file),
            // A program saving a file: write a new one, delete the old, take its name.
            80..83 => self.turn_inside_out(),
            83..88 if !self.files[&file].is_dir => {
                let names = self.files[&file].names.clone();
                self.delete(file);
                self.add(names, 1234, 1_600_000_000, false);
            }
            // Mostly files, or the drive would soon be empty.
            _ if self.files[&file].is_dir && self.rng.below(100) < 90 => self.create(),
            _ => self.delete(file),
        }
    }

    /// Moves a folder out of its parent, and then the parent into it.
    fn turn_inside_out(&mut self) {
        let inner = self.any_folder();
        let Some(outer) = self.files[&inner].names[0].folder.filter(|&outer| outer != TOP) else { return };
        let above = self.files[&outer].names[0].folder;
        self.journal.push(outer);
        for (folder, to) in [(inner, above), (outer, Some(inner))] {
            self.files.get_mut(&folder).unwrap().names[0].folder = to;
            self.settle(folder);
        }
    }

    fn create(&mut self) {
        let folder = self.any_folder();
        let is_dir = self.rng.one_in(4);
        let name = Name { folder: Some(folder), name: self.names.next_name(is_dir).to_vec() };
        let (size, modified) = (if is_dir { 0 } else { self.rng.next_u64() >> 44 }, 1_700_000_000);
        self.add(vec![name], size, modified, is_dir);
    }

    fn add(&mut self, names: Vec<Name>, size: u64, modified: i64, is_dir: bool) {
        let file = self.next_file;
        self.next_file += 1;
        for folder in names.iter().filter_map(|name| name.folder) {
            self.inside.get_mut(&folder).unwrap().insert(file);
        }
        if is_dir {
            self.inside.insert(file, BTreeSet::new());
        }
        self.files.insert(file, Change { file, names, size, used: size.next_multiple_of(4096), modified, is_dir });
        self.journal.push(file);
    }

    /// Changes one of a file's names, or the folder it is in, or both.
    fn rename(&mut self, file: u64, change_folder: bool) {
        let to = change_folder.then(|| self.any_folder());
        if file == TOP || to.is_some_and(|to| self.is_inside(to, file)) {
            return;
        }
        let item = &self.files[&file];
        let at = self.rng.below(item.names.len());
        let mut name = item.names[at].clone();
        if let Some(to) = to {
            name.folder = Some(to);
        }
        if !change_folder || self.rng.one_in(4) {
            name.name = self.names.next_name(item.is_dir).to_vec();
        }
        if !item.names.contains(&name) {
            self.files.get_mut(&file).unwrap().names[at] = name;
            self.settle(file);
        }
    }

    /// Adds a hard link, or takes one away.
    fn add_link(&mut self, file: u64) {
        let folder = Some(self.any_folder());
        let new = Name { folder, name: self.names.next_name(false).to_vec() };
        let item = self.files.get_mut(&file).unwrap();
        if item.is_dir || item.names.contains(&new) {
            return;
        }
        if item.names.len() > 1 && self.rng.one_in(2) {
            item.names.remove(0);
        } else {
            item.names.push(new);
        }
        self.settle(file);
    }

    /// Works out again which folders the file is in.
    fn settle(&mut self, file: u64) {
        let names = &self.files[&file].names;
        for (&folder, inside) in &mut self.inside {
            if names.iter().any(|name| name.folder == Some(folder)) {
                inside.insert(file);
            } else {
                inside.remove(&file);
            }
        }
        self.journal.push(file);
    }

    fn delete(&mut self, file: u64) {
        if file == TOP {
            return;
        }
        for inner in self.inside.get(&file).cloned().unwrap_or_default() {
            // A file with another name elsewhere stays.
            let names = &mut self.files.get_mut(&inner).unwrap().names;
            if names.iter().any(|name| name.folder != Some(file)) {
                names.retain(|name| name.folder != Some(file));
                self.journal.push(inner);
            } else {
                self.delete(inner);
            }
        }
        self.inside.remove(&file);
        for inside in self.inside.values_mut() {
            inside.remove(&file);
        }
        self.files.remove(&file);
        self.journal.push(file);
    }

    fn is_inside(&self, mut folder: u64, other: u64) -> bool {
        while folder != other {
            match self.files[&folder].names[0].folder {
                Some(parent) => folder = parent,
                None => return false,
            }
        }
        true
    }

    fn any_file(&mut self) -> u64 {
        let from = 1 + self.rng.below(self.next_file as usize - 1) as u64;
        *self.files.range(from..).next().or_else(|| self.files.iter().next()).unwrap().0
    }

    fn any_folder(&mut self) -> u64 {
        let from = 1 + self.rng.below(self.next_file as usize - 1) as u64;
        *self.inside.range(from..).next().or_else(|| self.inside.iter().next()).unwrap().0
    }
}
