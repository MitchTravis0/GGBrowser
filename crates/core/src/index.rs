use std::fmt;

use crate::fold::fold_into;

pub(crate) const NO_PARENT: u32 = u32::MAX;
pub(crate) const DIR: u8 = 1;
/// Only in a `Live` index: removed, or in a folder that isn't known yet. Never found by a search.
pub(crate) const GONE: u8 = 2;
pub(crate) const LOST: u8 = 4;
pub(crate) const HIDDEN: u8 = GONE | LOST;

/// One name in one folder. A file with several hard links has one entry per name.
#[derive(Clone, Copy, Debug)]
pub struct Entry<'a> {
    /// Raw name: UTF-8 where possible, otherwise the lossless bytes (WTF-8 on Windows).
    pub name: &'a [u8],
    /// ID of the containing folder. It may be added later than this entry.
    pub parent: Option<u32>,
    pub size: u64,
    /// Bytes it takes on the drive.
    pub used: u64,
    /// Seconds since 1970, UTC.
    pub modified: i64,
    pub is_dir: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum BuildError {
    /// Names must not be empty or contain a zero byte.
    BadName,
    /// Over 4 GiB of names, or too many entries for a 32-bit ID.
    TooLarge,
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::BadName => "a name is empty or contains a zero byte",
            Self::TooLarge => "too many names for one index",
        })
    }
}

impl std::error::Error for BuildError {}

/// Entries are stored as parallel arrays, indexed by ID.
#[derive(Debug)]
pub struct Index {
    pub(crate) names: Vec<u8>,
    /// Start of each name, plus the end of the last one.
    pub(crate) name_at: Vec<u32>,
    /// Folded names, each followed by a zero byte so that a match can't span two names.
    pub(crate) folded: Vec<u8>,
    pub(crate) folded_at: Vec<u32>,
    /// Never contains a loop: `Links::check` runs on every way of creating an index.
    pub(crate) parents: Vec<u32>,
    pub(crate) sizes: Vec<u64>,
    pub(crate) used: Vec<u64>,
    pub(crate) modified: Vec<i64>,
    pub(crate) flags: Vec<u8>,
}

impl Index {
    pub fn len(&self) -> usize {
        self.parents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parents.is_empty()
    }

    pub fn name(&self, id: u32) -> &[u8] {
        let i = id as usize;
        &self.names[self.name_at[i] as usize..self.name_at[i + 1] as usize]
    }

    pub(crate) fn folded_name(&self, i: usize) -> &[u8] {
        &self.folded[self.folded_at[i] as usize..self.folded_at[i + 1] as usize - 1]
    }

    pub fn parent(&self, id: u32) -> Option<u32> {
        Some(self.parents[id as usize]).filter(|&p| p != NO_PARENT)
    }

    pub fn size(&self, id: u32) -> u64 {
        self.sizes[id as usize]
    }

    /// Bytes it takes on the drive.
    pub fn used(&self, id: u32) -> u64 {
        self.used[id as usize]
    }

    pub fn modified(&self, id: u32) -> i64 {
        self.modified[id as usize]
    }

    pub fn is_dir(&self, id: u32) -> bool {
        self.flags[id as usize] & DIR != 0
    }

    /// Whether `id` is `folder` or somewhere inside it.
    pub(crate) fn is_at_or_in(&self, mut id: u32, folder: u32) -> bool {
        while id != folder {
            id = self.parents[id as usize];
            if id == NO_PARENT {
                return false;
            }
        }
        true
    }

    /// Full path, built by following parents.
    pub fn path(&self, id: u32, separator: u8) -> Vec<u8> {
        let mut chain = vec![id];
        while let Some(parent) = self.parent(chain[chain.len() - 1]) {
            chain.push(parent);
        }
        let mut path = Vec::new();
        for &part in chain.iter().rev() {
            // A root such as "/" already ends with its separator.
            if path.last().is_some_and(|&b| b != separator) {
                path.push(separator);
            }
            path.extend_from_slice(self.name(part));
        }
        path
    }

    /// Memory held by the index arrays.
    pub fn heap_bytes(&self) -> usize {
        self.names.capacity()
            + self.folded.capacity()
            + self.flags.capacity()
            + 4 * (self.name_at.capacity() + self.folded_at.capacity() + self.parents.capacity())
            + 8 * (self.sizes.capacity() + self.used.capacity() + self.modified.capacity())
    }

    /// Fills in the folded names. Everything else must already be in place.
    pub(crate) fn fold_names(&mut self) -> Result<(), BuildError> {
        self.folded = Vec::with_capacity(self.names.len() + self.len());
        self.folded_at = Vec::with_capacity(self.len() + 1);
        self.folded_at.push(0);
        for span in self.name_at.windows(2) {
            fold_into(&self.names[span[0] as usize..span[1] as usize], &mut self.folded);
            self.folded.push(0);
            let end = u32::try_from(self.folded.len()).map_err(|_| BuildError::TooLarge)?;
            self.folded_at.push(end);
        }
        Ok(())
    }
}

pub struct IndexBuilder {
    index: Index,
}

impl Default for IndexBuilder {
    fn default() -> Self {
        Self::with_capacity(0)
    }
}

impl IndexBuilder {
    pub fn with_capacity(entries: usize) -> Self {
        let mut name_at = Vec::with_capacity(entries + 1);
        name_at.push(0);
        Self {
            index: Index {
                names: Vec::with_capacity(entries * 20),
                name_at,
                folded: Vec::new(),
                folded_at: Vec::new(),
                parents: Vec::with_capacity(entries),
                sizes: Vec::with_capacity(entries),
                used: Vec::with_capacity(entries),
                modified: Vec::with_capacity(entries),
                flags: Vec::with_capacity(entries),
            },
        }
    }

    /// Adds an entry and returns its ID. IDs count up from zero.
    pub fn push(&mut self, entry: Entry) -> Result<u32, BuildError> {
        if entry.name.is_empty() || entry.name.contains(&0) {
            return Err(BuildError::BadName);
        }
        let index = &mut self.index;
        let id = u32::try_from(index.len()).ok().filter(|&id| id != NO_PARENT);
        let end = u32::try_from(index.names.len() + entry.name.len());
        let (Some(id), Ok(end)) = (id, end) else {
            return Err(BuildError::TooLarge);
        };
        index.names.extend_from_slice(entry.name);
        index.name_at.push(end);
        index.parents.push(entry.parent.unwrap_or(NO_PARENT));
        index.sizes.push(entry.size);
        index.used.push(entry.used);
        index.modified.push(entry.modified);
        index.flags.push(if entry.is_dir { DIR } else { 0 });
        Ok(id)
    }

    /// Leaves an entry out of all searches. It still counts for the paths of what is in it.
    pub fn hide(&mut self, id: u32) {
        self.index.flags[id as usize] |= GONE;
    }

    /// Finishes the index. Also returns how many entries had a missing, non-folder or looping
    /// parent; those are kept, but detached so that they have no parent.
    pub fn finish(mut self) -> Result<(Index, usize), BuildError> {
        let index = &mut self.index;
        let bad = bad_links(&index.parents, &index.flags);
        for &id in &bad {
            index.parents[id as usize] = NO_PARENT;
        }
        index.names.shrink_to_fit();
        index.name_at.shrink_to_fit();
        index.parents.shrink_to_fit();
        index.sizes.shrink_to_fit();
        index.used.shrink_to_fit();
        index.modified.shrink_to_fit();
        index.flags.shrink_to_fit();
        index.fold_names()?;
        Ok((self.index, bad.len()))
    }
}

/// IDs whose parent link must be cut so that every chain of parents ends.
pub(crate) fn bad_links(parents: &[u32], flags: &[u8]) -> Vec<u32> {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        New,
        Walking,
        Done,
    }
    let mut state = vec![State::New; parents.len()];
    let mut bad = Vec::new();
    let mut chain = Vec::new();
    for start in 0..parents.len() {
        let mut at = start;
        while state[at] == State::New {
            state[at] = State::Walking;
            chain.push(at);
            let parent = parents[at];
            if parent == NO_PARENT {
                break;
            }
            let next = parent as usize;
            let valid = flags.get(next).is_some_and(|f| f & DIR != 0);
            if !valid || state[next] == State::Walking {
                bad.push(at as u32);
                break;
            }
            at = next;
        }
        for i in chain.drain(..) {
            state[i] = State::Done;
        }
    }
    bad
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, parent: Option<u32>, is_dir: bool) -> Entry<'_> {
        Entry { name: name.as_bytes(), parent, size: 0, used: 0, modified: 0, is_dir }
    }

    fn build(entries: &[Entry]) -> (Index, usize) {
        let mut builder = IndexBuilder::default();
        for &e in entries {
            builder.push(e).unwrap();
        }
        builder.finish().unwrap()
    }

    #[test]
    fn paths_and_late_parents() {
        let (index, bad) = build(&[
            entry("a.txt", Some(1), false),
            entry("docs", Some(2), true),
            entry("C:", None, true),
            entry("/", None, true),
            entry("home", Some(3), true),
        ]);
        assert_eq!(bad, 0);
        assert_eq!(index.path(0, b'\\'), br"C:\docs\a.txt");
        assert_eq!(index.path(4, b'/'), b"/home");
        assert_eq!(index.path(3, b'/'), b"/");
    }

    #[test]
    fn broken_parents_are_detached() {
        let (index, bad) = build(&[
            entry("a", Some(1), true),
            entry("b", Some(2), true),
            entry("c", Some(0), true),
            entry("self", Some(3), true),
            entry("missing", Some(99), false),
            entry("file", Some(0), false),
            entry("in-a-file", Some(5), false),
        ]);
        assert_eq!(bad, 4);
        assert_eq!(index.path(0, b'/'), b"c/b/a");
        for (id, path) in [(3, "self"), (4, "missing"), (6, "in-a-file")] {
            assert_eq!(index.path(id, b'/'), path.as_bytes());
        }
    }

    #[test]
    fn rejects_bad_names() {
        let mut builder = IndexBuilder::default();
        assert_eq!(builder.push(entry("", None, false)), Err(BuildError::BadName));
        assert_eq!(builder.push(entry("a\0b", None, false)), Err(BuildError::BadName));
    }
}
