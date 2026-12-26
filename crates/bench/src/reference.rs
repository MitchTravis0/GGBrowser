//! A slow, obvious search to check `ggb-core` against.
//!
//! It follows the same written rules but shares no code: names are lists of characters, every
//! name is compared position by position, and all matches are sorted. It is given the meaning of
//! a query directly, so it also checks the query parser.

use std::collections::HashMap;

use ggb_core::{By, Entry, Order};

/// One character, or an invalid byte stored above the Unicode range.
type Symbol = u32;
const INVALID: Symbol = 0x11_0000;

/// What a query means, without its text.
#[derive(Clone, Debug, Default)]
pub struct Meaning {
    pub words: Vec<String>,
    pub extensions: Vec<String>,
    /// Inclusive.
    pub size: Option<(u64, u64)>,
    /// Inclusive, in seconds.
    pub date: Option<(i64, i64)>,
    /// Full path with `\` between parts.
    pub under: Option<String>,
    pub order: Order,
}

struct Item {
    name: Vec<u8>,
    symbols: Vec<Symbol>,
    parent: Option<usize>,
    size: u64,
    modified: i64,
    is_dir: bool,
}

#[derive(Default)]
pub struct Reference {
    items: Vec<Item>,
    folders: HashMap<Vec<Symbol>, Vec<usize>>,
}

impl Reference {
    /// Parents must be added before their contents.
    pub fn push(&mut self, entry: Entry) {
        let id = self.items.len();
        self.items.push(Item {
            name: entry.name.to_vec(),
            symbols: symbols(entry.name),
            parent: entry.parent.map(|p| p as usize),
            size: entry.size,
            modified: entry.modified,
            is_dir: entry.is_dir,
        });
        if entry.is_dir {
            let mut parts = vec![id];
            while let Some(parent) = self.items[parts[0]].parent {
                parts.insert(0, parent);
            }
            let names: Vec<_> = parts.iter().map(|&p| self.items[p].symbols.clone()).collect();
            self.folders.entry(names.join(&('\\' as Symbol))).or_default().push(id);
        }
    }

    /// Every match, sorted.
    pub fn search(&self, meaning: &Meaning) -> Vec<u32> {
        self.search_visible(meaning, &|_| true)
    }

    /// Leaves out everything with a folder above it that `can_list` refuses.
    pub fn search_visible(&self, meaning: &Meaning, can_list: &dyn Fn(u32) -> bool) -> Vec<u32> {
        let words: Vec<_> = meaning.words.iter().map(|w| symbols(w.as_bytes())).collect();
        let extensions: Vec<_> = meaning.extensions.iter().map(|e| symbols(e.as_bytes())).collect();
        let none = Vec::new();
        let roots = meaning.under.as_ref().map(|p| self.folders.get(&symbols(p.as_bytes())).unwrap_or(&none));

        let mut matches: Vec<u32> = Vec::new();
        for (id, item) in self.items.iter().enumerate() {
            let words_match = words.iter().all(|word| !positions(&item.symbols, word).is_empty());
            let extension_matches =
                extensions.is_empty() || !item.is_dir && extensions.iter().any(|e| extension_is(&item.symbols, e));
            let size_matches = meaning.size.is_none_or(|(lo, hi)| !item.is_dir && item.size >= lo && item.size <= hi);
            let date_matches = meaning.date.is_none_or(|(lo, hi)| item.modified >= lo && item.modified <= hi);
            let folder_matches = || roots.is_none_or(|roots| self.is_under(item, roots));
            if words_match
                && extension_matches
                && size_matches
                && date_matches
                && folder_matches()
                && self.can_reach(item, can_list)
            {
                matches.push(id as u32);
            }
        }
        // From the least important rule to the most important one. Each step keeps the order of what is equal.
        let item = |id: &u32| &self.items[*id as usize];
        matches.sort_by(|a, b| item(a).name.cmp(&item(b).name));
        let Order { by, is_down } = meaning.order;
        if by == By::Best {
            matches.sort_by_key(|id| item(id).name.len());
            matches.sort_by_key(|id| tier(&item(id).symbols, &words));
            return matches;
        }
        matches.sort_by_cached_key(|id| counted(&item(id).symbols));
        let order = |a: &u32, b: &u32| match by {
            By::Best => unreachable!("sorted above"),
            By::Name => counted(&item(a).symbols).cmp(&counted(&item(b).symbols)),
            By::Size => item(a).size.cmp(&item(b).size),
            By::Modified => item(a).modified.cmp(&item(b).modified),
        };
        matches.sort_by(|a, b| if is_down { order(b, a) } else { order(a, b) });
        if by == By::Size {
            matches.sort_by_key(|id| item(id).is_dir);
        }
        matches
    }

    fn can_reach(&self, item: &Item, can_list: &dyn Fn(u32) -> bool) -> bool {
        item.parent.is_none_or(|parent| can_list(parent as u32) && self.can_reach(&self.items[parent], can_list))
    }

    fn is_under(&self, item: &Item, roots: &[usize]) -> bool {
        match item.parent {
            None => false,
            Some(parent) => roots.contains(&parent) || self.is_under(&self.items[parent], roots),
        }
    }
}

fn symbols(mut bytes: &[u8]) -> Vec<Symbol> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let character = (1..=bytes.len().min(4))
            .find_map(|n| std::str::from_utf8(&bytes[..n]).ok().map(|s| (s.chars().next().unwrap(), n)));
        let (symbol, used) = match character {
            Some((c, n)) => (ignore_case(c), n),
            None => (INVALID + Symbol::from(bytes[0]), 1),
        };
        out.push(symbol);
        bytes = &bytes[used..];
    }
    out
}

/// Upper case, then lower case, leaving out any step that gives several characters.
fn ignore_case(c: char) -> Symbol {
    let upper: Vec<char> = c.to_uppercase().collect();
    let c = if upper.len() == 1 { upper[0] } else { c };
    let lower: Vec<char> = c.to_lowercase().collect();
    Symbol::from(if lower.len() == 1 { lower[0] } else { c })
}

/// The bytes of a name, but each number as a whole: a zero, how many digits it has, and the digits.
fn counted(name: &[Symbol]) -> Vec<(u8, usize, String)> {
    let mut parts = Vec::new();
    let mut at = 0;
    while at < name.len() {
        let digits: String = name[at..].iter().map_while(|&s| char::from_u32(s).filter(char::is_ascii_digit)).collect();
        if !digits.is_empty() {
            at += digits.len();
            let digits = digits.trim_start_matches('0').to_owned();
            parts.push((b'0', digits.len(), digits));
            continue;
        }
        match char::from_u32(name[at]) {
            Some(c) => parts.extend(c.to_string().bytes().map(|byte| (byte, 0, String::new()))),
            None => parts.push(((name[at] - INVALID) as u8, 0, String::new())),
        }
        at += 1;
    }
    parts
}

fn positions(name: &[Symbol], word: &[Symbol]) -> Vec<usize> {
    let last = (name.len() + 1).saturating_sub(word.len());
    (0..last).filter(|&at| name[at..at + word.len()] == *word).collect()
}

fn extension_is(name: &[Symbol], extension: &[Symbol]) -> bool {
    let dot = (name.len()).checked_sub(extension.len() + 1);
    dot.is_some_and(|dot| dot > 0 && name[dot] == '.' as Symbol && name[dot + 1..] == *extension)
}

fn tier(name: &[Symbol], words: &[Vec<Symbol>]) -> u8 {
    let Some(first) = words.first() else { return 4 };
    let starts_word = |at: usize| at == 0 || !char::from_u32(name[at - 1]).is_some_and(char::is_alphanumeric);
    if name == words.join(&(' ' as Symbol)) {
        1
    } else if name.starts_with(first) {
        2
    } else if words.iter().all(|word| positions(name, word).into_iter().any(starts_word)) {
        3
    } else {
        4
    }
}
