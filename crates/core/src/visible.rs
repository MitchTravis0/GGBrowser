use crate::index::{HIDDEN, Index, NO_PARENT};

/// Which entries one user may see: those where they can list every folder above.
///
/// This is what the user would find by browsing from the top. It must be made again after every
/// change to the index: something moved into a closed folder keeps its ID, so an old one still shows it.
pub struct Visible {
    bits: Vec<u64>,
    /// May be seen, but are never found.
    unlisted: Vec<u32>,
}

impl Visible {
    pub fn contains(&self, id: u32) -> bool {
        self.bits.get(id as usize / 64).is_some_and(|bits| bits >> (id % 64) & 1 != 0)
    }

    /// Keeps an entry for paths, but out of what a search finds.
    pub fn unlist(&mut self, id: u32) {
        self.unlisted.push(id);
    }

    pub(crate) fn is_listed(&self, id: u32) -> bool {
        !self.unlisted.contains(&id)
    }

    pub fn count(&self) -> usize {
        self.bits.iter().map(|bits| bits.count_ones() as usize).sum()
    }
}

impl Index {
    /// Asks `can_list` about each folder at most once, and only if the user can reach it.
    pub fn visible(&self, mut can_list: impl FnMut(u32) -> bool) -> Visible {
        #[derive(Clone, Copy, PartialEq)]
        enum State {
            Unknown,
            Open,
            Closed,
        }
        let mut folders = vec![State::Unknown; self.len()];
        let mut bits = vec![0; self.len().div_ceil(64)];
        let mut chain = Vec::new();
        for id in 0..self.len() {
            // Go up to a folder with a known answer, then back down.
            let mut folder = self.parents[id];
            while folder != NO_PARENT && folders[folder as usize] == State::Unknown {
                chain.push(folder);
                folder = self.parents[folder as usize];
            }
            let mut open = folder == NO_PARENT || folders[folder as usize] == State::Open;
            while let Some(folder) = chain.pop() {
                open = open && can_list(folder);
                folders[folder as usize] = if open { State::Open } else { State::Closed };
            }
            let shown = open && self.flags[id] & HIDDEN == 0;
            bits[id / 64] |= u64::from(shown) << (id % 64);
        }
        Visible { bits, unlisted: Vec::new() }
    }
}
