//! Splits a long answer about files of equal size, without ever keeping more than one answer in memory.

use std::collections::BTreeMap;

use crate::protocol::{Item, Twins};

fn length(item: &Item) -> usize {
    item.path.len() + 32
}

/// The largest files that fit, whatever order they come in.
pub struct Page {
    limit: usize,
    bytes: usize,
    found: BTreeMap<u64, Vec<Item>>,
    /// The largest size that had to go, or 0.
    next: u64,
    left_out: u64,
}

impl Page {
    pub fn new(limit: usize) -> Self {
        Self { limit, bytes: 0, found: BTreeMap::new(), next: 0, left_out: 0 }
    }

    /// Whether files of this size still have a chance.
    pub fn wants(&self, size: u64) -> bool {
        size > self.next
    }

    pub fn add(&mut self, item: Item) {
        if !self.wants(item.size) {
            return;
        }
        self.bytes += length(&item);
        self.found.entry(item.size).or_default().push(item);
        while self.bytes > self.limit {
            if self.found.len() > 1 {
                let (size, items) = self.found.pop_first().expect("there are several");
                self.bytes -= items.iter().map(length).sum::<usize>();
                (self.next, self.left_out) = (size, 0);
            } else if let Some(item) = self.found.values_mut().next().and_then(Vec::pop) {
                self.bytes -= length(&item);
                self.left_out += 1;
            }
        }
    }

    pub fn finish(self, missing_drives: u8) -> Twins {
        let items = self.found.into_values().rev().flatten().collect();
        Twins { items, next: self.next, left_out: self.left_out, missing_drives }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_pages_together_have_everything() {
        // Sizes 1 to 9, as many files as the size, in a mixed order.
        let all: Vec<_> = (0..45u64)
            .map(|i| i * 7 % 45)
            .map(|i| {
                let size = (1..).find(|size| size * (size + 1) / 2 > i).unwrap();
                Item { path: format!("{i:08}").into(), size, modified: 0, is_dir: false }
            })
            .collect();
        // Room for one, 9, 12 and all files.
        for room in [1, 9, 12, 45] {
            let (mut largest, mut got, mut left_out) = (u64::MAX, Vec::new(), 0);
            loop {
                let mut page = Page::new(room * 40);
                all.iter().filter(|item| item.size <= largest).for_each(|item| page.add(item.clone()));
                let twins = page.finish(0);
                assert!(!twins.items.is_empty() && twins.items.len() <= room);
                assert!(twins.items.is_sorted_by(|a, b| a.size >= b.size));
                left_out += twins.left_out;
                got.extend(twins.items);
                match twins.next {
                    0 => break,
                    next => assert!(next < largest),
                }
                largest = twins.next;
            }
            let expected = (1..=9).map(|size| size.min(room)).sum::<usize>();
            assert_eq!((got.len(), left_out as usize), (expected, 45 - expected), "room for {room}");
            assert!(got.is_sorted_by(|a, b| a.size >= b.size));
            let mut paths: Vec<_> = got.iter().map(|item| &item.path).collect();
            paths.sort_unstable();
            paths.dedup();
            assert_eq!(paths.len(), expected);
        }
    }
}
