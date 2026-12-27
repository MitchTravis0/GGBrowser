//! One indexed drive, kept up to date by its own thread.

use std::collections::HashMap;
#[cfg(windows)]
use std::collections::HashSet;
use std::sync::{Arc, Mutex, RwLock};

use ggb_platform::Contents;

use crate::access::Rule;
use crate::protocol::DriveState;
use crate::rules::Key;

#[cfg(target_os = "linux")]
#[path = "linux/drive.rs"]
mod follow;
#[cfg(windows)]
#[path = "windows/drive.rs"]
mod follow;

pub use follow::HowToRead;

pub struct Drive {
    /// Such as `C:` or `/home`.
    pub name: String,
    pub state: Mutex<DriveState>,
    /// Empty until the drive was indexed.
    contents: Mutex<Option<Arc<RwLock<Contents>>>>,
    pub rules: RwLock<Rules>,
}

#[derive(Default)]
pub struct Rules {
    pub known: HashMap<Key, Rule>,
    /// Goes up with every new rule.
    pub version: u64,
    /// How much `known` holds.
    #[cfg(windows)]
    bytes: usize,
}

#[cfg(windows)]
impl Rules {
    fn add(&mut self, new: Vec<(Key, Rule)>) {
        for (key, rule) in new {
            self.bytes += rule.size();
            let old = self.known.insert(key, rule);
            self.bytes -= old.map_or(0, |old| old.size());
        }
        self.version += 1;
    }

    /// Forgets those that no folder has any more.
    fn keep(&mut self, used: &HashSet<Key>) {
        self.known.retain(|key, _| used.contains(key));
        self.bytes = self.known.values().map(|rule| rule.size()).sum();
        self.version += 1;
    }
}

impl Drive {
    pub fn new(name: String) -> Self {
        Self { name, state: Mutex::new(DriveState::Starting), contents: Mutex::default(), rules: RwLock::default() }
    }

    fn set_state(&self, state: DriveState) {
        *self.state.lock().expect("setting a state can't fail") = state;
    }

    /// What it holds, once it was indexed.
    pub fn contents(&self) -> Option<Arc<RwLock<Contents>>> {
        self.contents.lock().expect("setting contents can't fail").clone()
    }

    fn set_contents(&self, contents: Option<Arc<RwLock<Contents>>>) {
        *self.contents.lock().expect("setting contents can't fail") = contents;
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// Permissions can be up to 64 KB long, and anyone can make many.
    #[test]
    fn permissions_take_limited_memory() {
        let rule = Rule::parse("O:BAG:BAD:P(A;;FA;;;WD)").unwrap();
        let size = rule.size();
        let mut rules = Rules::default();
        rules.add((0..10).map(|number| (Key::Number(number), rule.clone())).collect());
        rules.add(vec![(Key::Number(0), rule.clone())]);
        assert_eq!((rules.bytes, rules.version), (10 * size, 2));
        rules.keep(&HashSet::from([Key::Number(3), Key::Number(99)]));
        assert_eq!((rules.bytes, rules.version, rules.known.len()), (size, 3, 1));
        assert!(rules.known.contains_key(&Key::Number(3)));
    }
}
