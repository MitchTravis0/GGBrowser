//! What takes the most space in a folder.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashSet};

use crate::fold::fold_into;
use crate::index::{DIR, HIDDEN, Index, NO_PARENT};
use crate::live::Live;
use crate::visible::Visible;

/// A file or folder, with everything in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Share {
    pub id: u32,
    /// The place in the list of the folder it is in. Only the first has none.
    pub parent: Option<u32>,
    pub size: u64,
    /// Bytes on the drive.
    pub used: u64,
    pub files: u64,
}

/// Damaged drives can claim sizes that don't add up.
fn plus(a: (u64, u64, u64), b: (u64, u64, u64)) -> (u64, u64, u64) {
    (a.0.saturating_add(b.0), a.1.saturating_add(b.1), a.2 + b.2)
}

impl Index {
    /// The folder with this path. If only another one differs in nothing but case, that one.
    pub fn folder_at(&self, path: &[u8], separator: u8) -> Option<u32> {
        let mut parts: Vec<&[u8]> = path.split(|&byte| byte == separator).filter(|part| !part.is_empty()).collect();
        let top = [separator];
        // The top of a Linux drive is just the separator, and it belongs to every path there.
        if path.first() == Some(&separator) && self.name_is_root(separator) {
            parts.insert(0, &top);
        }
        let folded = |name: &[u8]| {
            let mut folded = Vec::with_capacity(name.len());
            fold_into(name, &mut folded);
            folded
        };
        let wanted: Vec<_> = parts.iter().map(|part| folded(part)).collect();
        let last = wanted.last()?;
        let mut close = None;
        for i in 0..self.len() {
            if self.flags[i] & DIR == 0 || self.flags[i] & HIDDEN != 0 || self.folded_name(i) != &last[..] {
                continue;
            }
            let (mut at, mut is_exact) = (i as u32, true);
            let is_it = parts.iter().zip(&wanted).rev().all(|(part, wanted)| {
                let fits = at != NO_PARENT && self.folded_name(at as usize) == &wanted[..];
                if fits {
                    is_exact &= self.name(at) == *part;
                    at = self.parents[at as usize];
                }
                fits
            });
            if is_it && at == NO_PARENT {
                if is_exact {
                    return Some(i as u32);
                }
                close.get_or_insert(i as u32);
            }
        }
        close
    }

    fn name_is_root(&self, separator: u8) -> bool {
        (0..self.len() as u32).any(|id| self.parents[id as usize] == NO_PARENT && self.name(id) == [separator])
    }

    /// The folder `at`, what is directly in it, and then what takes the most space anywhere below, so that every item
    /// comes after its folder. `rows` limits the first part and `most` the whole list. The numbers count everything.
    ///
    /// `visible` can leave things out as if they did not exist. `file` gives the number of an entry's file if that has
    /// more names. It then counts only once, at the first of them. The others keep their size, but take no space.
    pub fn space(
        &self,
        at: u32,
        visible: Option<&Visible>,
        file: impl Fn(u32) -> Option<u64>,
        rows: usize,
        most: usize,
    ) -> Vec<Share> {
        let is_shown =
            |i: usize| self.flags[i] & HIDDEN == 0 && visible.is_none_or(|visible| visible.contains(i as u32));
        if !is_shown(at as usize) {
            return Vec::new();
        }
        // Everything in a folder, as a chain. Building it backwards leaves the lowest first.
        let mut first = vec![NO_PARENT; self.len()];
        let mut next = vec![NO_PARENT; self.len()];
        for i in (0..self.len()).rev() {
            let parent = self.parents[i];
            if parent != NO_PARENT && is_shown(i) {
                next[i] = std::mem::replace(&mut first[parent as usize], i as u32);
            }
        }
        let next = &next;
        let inside = |folder: u32| {
            let some = |id: u32| Some(id).filter(|&id| id != NO_PARENT);
            std::iter::successors(some(first[folder as usize]), move |&id| some(next[id as usize]))
        };

        // Size, space and files. Only folders have a place in `sums`, in the order they were reached.
        let mut folders = vec![at];
        let mut place = vec![0u32; self.len()];
        let mut sums = vec![(self.sizes[at as usize], self.used[at as usize], 0)];
        let mut counted = HashSet::new();
        let mut again = HashSet::new();
        let mut done = 0;
        while let Some(&folder) = folders.get(done) {
            for id in inside(folder) {
                let i = id as usize;
                let own = (self.sizes[i], self.used[i], 0);
                if self.flags[i] & DIR != 0 {
                    place[i] = folders.len() as u32;
                    folders.push(id);
                    sums.push(own);
                    continue;
                }
                let is_new = file(id).is_none_or(|file| counted.insert(file));
                if !is_new {
                    again.insert(id);
                }
                let own = if is_new { own } else { (0, 0, 0) };
                sums[done] = plus(sums[done], (own.0, own.1, 1));
            }
            done += 1;
        }
        for i in (1..folders.len()).rev() {
            let above = place[self.parents[folders[i] as usize] as usize] as usize;
            sums[above] = plus(sums[above], sums[i]);
        }

        let share = |id: u32, parent| {
            let i = id as usize;
            let (size, used, files) = match self.flags[i] & DIR != 0 {
                true => sums[place[i] as usize],
                false if again.contains(&id) => (self.sizes[i], 0, 1),
                false => (self.sizes[i], self.used[i], 1),
            };
            Share { id, parent, size, used, files }
        };
        let mut found = vec![share(at, None)];
        let mut rest = BinaryHeap::new();
        let inside = &inside;
        let add = |rest: &mut BinaryHeap<_>, folder: u32, parent: u32| {
            for one in inside(folder).map(|id| share(id, Some(parent))) {
                rest.push((one.used, one.size, Reverse(one.id), parent));
            }
        };
        add(&mut rest, at, 0);
        let mut below = BinaryHeap::new();
        while found.len() <= rows
            && let Some((.., Reverse(id), parent)) = rest.pop()
        {
            if self.flags[id as usize] & DIR != 0 {
                add(&mut below, id, found.len() as u32);
            }
            found.push(share(id, Some(parent)));
        }
        while found.len() < most
            && let Some((used, _, Reverse(id), parent)) = below.pop()
            && used > 0
        {
            if self.flags[id as usize] & DIR != 0 {
                add(&mut below, id, found.len() as u32);
            }
            found.push(share(id, Some(parent)));
        }
        found
    }
}

impl Live {
    /// Like `Index::space`, with the hard links.
    pub fn space(&self, at: u32, visible: &Visible, rows: usize, most: usize) -> Vec<Share> {
        let file = |id| Some(self.file(id)).filter(|&file| self.has_more_names(file));
        self.index().space(at, Some(visible), file, rows, most)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{Entry, IndexBuilder};
    use crate::live::{Change, Name};

    fn index(top: &str, items: &[(&str, u32, u64, bool)]) -> Index {
        let mut builder = IndexBuilder::default();
        let entry = |name, parent, size| Entry { name, parent, size, used: size * 2, modified: 0, is_dir: true };
        builder.push(entry(top.as_bytes(), None, 0)).unwrap();
        for &(name, parent, size, is_dir) in items {
            builder.push(Entry { is_dir, ..entry(name.as_bytes(), Some(parent), size) }).unwrap();
        }
        builder.finish().unwrap().0
    }

    fn brief(found: &[Share]) -> Vec<(u32, Option<u32>, u64, u64, u64)> {
        found.iter().map(|one| (one.id, one.parent, one.size, one.used, one.files)).collect()
    }

    #[test]
    fn largest_first_and_folders_before_their_files() {
        // 1 docs (2 a, 3 deep (4 b, 5 c)), 6 empty, 7 top file
        let items = [
            ("docs", 0, 0, true),
            ("a", 1, 10, false),
            ("deep", 1, 0, true),
            ("b", 3, 100, false),
            ("c", 3, 1, false),
            ("empty", 0, 0, true),
            ("top", 0, 50, false),
        ];
        let index = index("C:", &items);
        let all = index.space(0, None, |_| None, 100, 100);
        let expected = [
            (0, None, 161, 322, 4),
            (1, Some(0), 111, 222, 3),
            (7, Some(0), 50, 100, 1),
            (6, Some(0), 0, 0, 0),
            (3, Some(1), 101, 202, 2),
            (4, Some(4), 100, 200, 1),
            (2, Some(1), 10, 20, 1),
            (5, Some(4), 1, 2, 1),
        ];
        assert_eq!(brief(&all), expected);
        // Fewer are the first of the same, and the numbers still count everything.
        assert_eq!(brief(&index.space(0, None, |_| None, 100, 6)), expected[..6]);
        assert_eq!(brief(&index.space(0, None, |_| None, 1, 1)), expected[..2]);
        assert_eq!(index.space(3, None, |_| None, 9, 9).len(), 3);

        let closed = index.visible(|id| id != 3);
        let some = index.space(0, Some(&closed), |_| None, 100, 100);
        assert_eq!((some[0].size, some[0].files), (60, 2));
        assert!(some.iter().all(|one| ![4, 5].contains(&one.id)));
        // Not even how much is in it.
        assert_eq!(index.space(3, Some(&closed), |_| None, 9, 9)[0].files, 0);
        let hidden = index.visible(|id| id != 1);
        assert!(index.space(3, Some(&hidden), |_| None, 9, 9).is_empty());
    }

    #[test]
    fn hard_links_count_once_in_what_was_asked_for() {
        let index = index("C:", &[("one", 0, 0, true), ("two", 0, 0, true)]);
        let mut live = Live::new(index, vec![1, 2, 3], &[]);
        let name = |folder| Name { folder: Some(folder), name: b"same".to_vec() };
        live.apply(&[Change { file: 9, names: vec![name(2), name(3)], size: 5, used: 8, modified: 0, is_dir: false }])
            .unwrap();
        let all = live.index().visible(|_| true);
        let top = live.space(0, &all, 9, 9);
        assert_eq!((top[0].size, top[0].used, top[0].files), (5, 8, 2));
        for folder in [1, 2] {
            assert_eq!(live.space(folder, &all, 9, 9)[0].used, 8);
        }
        // Someone who only sees the second name gets it there.
        let second = live.index().visible(|id| id != 1);
        assert_eq!(live.space(0, &second, 9, 9)[0].used, 8);
    }

    #[test]
    fn paths_to_folders() {
        let windows = index("C:", &[("Docs", 0, 0, true), ("docs", 0, 0, true), ("file", 0, 1, false)]);
        let at = |path: &str| windows.folder_at(path.as_bytes(), b'\\');
        assert_eq!(
            ["C:", "C:\\", "c:\\Docs", r"C:\docs", r"C:\DOCS\", r"C:\file", "Docs", "", "D:"].map(at),
            [Some(0), Some(0), Some(1), Some(2), Some(1), None, None, None, None]
        );
        let linux = index("/", &[("home", 0, 0, true), ("Home", 0, 0, true)]);
        let at = |path: &str| linux.folder_at(path.as_bytes(), b'/');
        assert_eq!(["/", "/home", "/Home", "/x", "home"].map(at), [Some(0), Some(1), Some(2), None, None]);
    }
}
