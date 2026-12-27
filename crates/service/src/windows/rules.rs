//! The permissions behind the numbers that NTFS gives them.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fs::File;
use std::time::{Duration, Instant};

use ggb_platform::{Follower, SECOND_LOOK};

use crate::access::Rule;

/// Names a set of permissions that never changes. NTFS gives a new number to every new set.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    Number(u32),
    /// For folders without a number, by file number. They get one when their permissions change.
    Folder(u64),
}

impl Key {
    pub fn new(folder: u64, number: u32) -> Self {
        if number == 0 { Self::Folder(folder) } else { Self::Number(number) }
    }
}

/// Memory for one drive's permissions. Ordinary drives need a few megabytes at most. What doesn't fit
/// counts as closed, so that nobody can fill the memory by giving many folders long permissions.
pub const MOST_BYTES: usize = 64 << 20;

/// Folders asked for each number, in case some can't be opened.
const EXAMPLES: usize = 3;

/// How long to wait after nothing could be found out.
const RETRY: Duration = Duration::from_secs(30);

enum Found {
    /// Seen, but not yet for long enough.
    Once(Rule, Instant),
    Nothing(Instant),
}

/// Works out what the numbers stand for. `known` is what searches may use.
///
/// Windows can report new permissions a moment before a folder gets its new number. Taking those for the
/// meaning of the old number would be wrong for good and for every folder that has it. So a rule only
/// counts once it was the same twice, a second apart, with the number unchanged around each look.
#[derive(Default)]
pub struct Learner {
    unsure: HashMap<Key, Found>,
    version: Option<u64>,
}

impl Learner {
    /// Call this after every `catch_up`. Returns rules to add to the known ones, for which
    /// there are `room` bytes.
    pub fn learn(
        &mut self,
        follower: &Follower,
        drive: &File,
        known: &HashMap<Key, Rule>,
        room: usize,
    ) -> Vec<(Key, Rule)> {
        let mut wanted = HashMap::<Key, Vec<(u64, u32)>>::new();
        {
            let contents = follower.read();
            if self.unsure.is_empty() && self.version == Some(contents.version()) {
                return Vec::new();
            }
            self.version = Some(contents.version());
            for (folder, number) in contents.folders() {
                let key = Key::new(folder, number);
                if !known.contains_key(&key) {
                    let examples = wanted.entry(key).or_default();
                    if examples.len() < EXAMPLES {
                        examples.push((folder, number));
                    }
                }
            }
        }
        self.unsure.retain(|key, _| wanted.contains_key(key));
        let mut room = room.saturating_sub(self.bytes());
        let mut sure = Vec::new();
        for (key, examples) in wanted {
            match self.unsure.get(&key) {
                Some(Found::Once(_, when)) if when.elapsed() < SECOND_LOOK => continue,
                Some(Found::Nothing(when)) if when.elapsed() < RETRY => continue,
                _ => {}
            }
            let same = |folder, number| follower.permissions_now(folder).is_ok_and(|now| now == Some(number));
            let rule = examples.into_iter().find_map(|(folder, number)| {
                let rule = same(folder, number).then(|| Rule::of_number(drive, folder).ok())??;
                same(folder, number).then_some(rule)
            });
            let rule = rule.filter(|rule| rule.bytes().len() <= room);
            let Some(rule) = rule else {
                self.unsure.insert(key, Found::Nothing(Instant::now()));
                continue;
            };
            match self.unsure.entry(key) {
                Entry::Occupied(before) if matches!(before.get(), Found::Once(old, _) if *old == rule) => {
                    before.remove();
                    sure.push((key, rule));
                }
                entry => {
                    room -= rule.bytes().len();
                    entry.insert_entry(Found::Once(rule, Instant::now()));
                }
            }
        }
        sure
    }

    fn bytes(&self) -> usize {
        let size = |found: &Found| if let Found::Once(rule, _) = found { rule.bytes().len() } else { 0 };
        self.unsure.values().map(size).sum()
    }

    /// Whether everything that can be found out has been. What remains is closed to everyone.
    pub fn is_settled(&self) -> bool {
        !self.unsure.values().any(|found| matches!(found, Found::Once(..)))
    }
}
