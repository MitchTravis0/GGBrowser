//! Files that could have the same content, because they have the same size.

use crate::index::{DIR, HIDDEN, Index, NO_PARENT};
use crate::visible::Visible;

const UNKNOWN: u8 = 0;
const INSIDE: u8 = 1;
const OUTSIDE: u8 = 2;

impl Index {
    /// Size and ID of all files anywhere below the folder `at` that have at least `smallest` bytes. Empty files never
    /// count. `visible` can leave things out, together with everything in them, as if they did not exist.
    pub fn sizes_below(&self, at: u32, visible: Option<&Visible>, smallest: u64) -> Vec<(u64, u32)> {
        let is_shown = |i: usize| self.flags[i] & HIDDEN == 0 && visible.is_none_or(|one| one.contains(i as u32));
        // Whether each folder is `at` or inside it.
        let mut place = vec![UNKNOWN; self.len()];
        place[at as usize] = if is_shown(at as usize) { INSIDE } else { OUTSIDE };
        let mut way = Vec::new();
        let mut found = Vec::new();
        for i in 0..self.len() {
            if self.flags[i] & DIR != 0 || self.sizes[i] < smallest.max(1) || !is_shown(i) {
                continue;
            }
            let mut folder = self.parents[i];
            let result = loop {
                if folder == NO_PARENT {
                    break OUTSIDE;
                }
                match place[folder as usize] {
                    UNKNOWN if !is_shown(folder as usize) => break OUTSIDE,
                    UNKNOWN => {
                        way.push(folder);
                        folder = self.parents[folder as usize];
                    }
                    known => break known,
                }
            };
            for folder in way.drain(..) {
                place[folder as usize] = result;
            }
            if result == INSIDE {
                found.push((self.sizes[i], i as u32));
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::index::{Entry, IndexBuilder};

    #[test]
    fn only_what_is_inside_and_visible() {
        // 0 C:, 1 a, 2 a\b, 3 file in a\b, 4 file in a, 5 file in C:, 6 empty file in a, 7 folder c, 8 file in c
        let items = [
            ("C:", None, 0, true),
            ("a", Some(0), 0, true),
            ("b", Some(1), 0, true),
            ("deep", Some(2), 10, false),
            ("in a", Some(1), 10, false),
            ("top", Some(0), 10, false),
            ("empty", Some(1), 0, false),
            ("c", Some(0), 0, true),
            ("other", Some(7), 5, false),
        ];
        let mut builder = IndexBuilder::default();
        for (name, parent, size, is_dir) in items {
            builder.push(Entry { name: name.as_bytes(), parent, size, used: size, modified: 0, is_dir }).unwrap();
        }
        let index = builder.finish().unwrap().0;
        let ids = |at, visible: Option<&Visible>, smallest| {
            index.sizes_below(at, visible, smallest).into_iter().map(|(_, id)| id).collect::<Vec<_>>()
        };
        assert_eq!(ids(0, None, 0), [3, 4, 5, 8]);
        assert_eq!(ids(0, None, 6), [3, 4, 5]);
        assert_eq!(ids(1, None, 0), [3, 4]);
        assert_eq!(ids(7, None, 0), [8]);
        // A closed folder also closes what is below it, and what is asked for.
        assert_eq!(ids(0, Some(&index.visible(|id| id != 2)), 0), [4, 5, 8]);
        assert_eq!(ids(0, Some(&index.visible(|id| id != 1)), 0), [5, 8]);
        assert_eq!(ids(2, Some(&index.visible(|id| id != 1)), 0), [0; 0]);
    }
}
