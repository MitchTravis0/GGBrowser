//! Parallel scan over the folded names.
//!
//! Unless told otherwise, best matches come first. A match is, in order of preference:
//!
//! 1. exact: the name is the query's words joined by single spaces
//! 2. prefix: the name starts with the first word
//! 3. word start: every word appears at the start of a word in the name
//! 4. anywhere
//!
//! Ties go to the shorter name, then to name bytes, then to the lower ID, so the order never
//! depends on threads.

use std::collections::BinaryHeap;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use memchr::memmem::Finder;
use rayon::prelude::*;

use crate::index::{DIR, HIDDEN, Index, NO_PARENT};
use crate::order::{By, Rank};
use crate::query::Query;
use crate::visible::Visible;

/// Entries scanned between checks for cancellation.
const CHUNK: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Results {
    /// Number of matches, including those not in `ids`.
    pub total: usize,
    /// The first matches in the order that was asked for.
    pub ids: Vec<u32>,
}

/// Field order gives the order of the results.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Candidate<'a> {
    rank: Rank<&'a [u8]>,
    id: u32,
}

const EXACT: u8 = 0;
const PREFIX: u8 = 1;
const WORD_START: u8 = 2;
const ANYWHERE: u8 = 3;

struct Plan<'q> {
    query: &'q Query,
    /// The longest word drives the scan, since it is likely to be the rarest.
    driver: Option<Finder<'q>>,
    others: Vec<Finder<'q>>,
    exact: Vec<u8>,
    /// For each `under:` filter, the folders with that path.
    under: Vec<Vec<u32>>,
    visible: Option<&'q Visible>,
    limit: usize,
}

/// Matches found so far by one worker.
struct Found<'a> {
    total: usize,
    best: BinaryHeap<Candidate<'a>>,
}

/// How well a folded name fits.
fn tier(words: &[Vec<u8>], exact: &[u8], name: &[u8]) -> u8 {
    if words.first().is_some_and(|word| name.starts_with(word)) {
        if name == exact { EXACT } else { PREFIX }
    } else if !words.is_empty() && words.iter().all(|word| at_word_start(name, word)) {
        WORD_START
    } else {
        ANYWHERE
    }
}

impl Index {
    /// Finds all matches and returns the first `limit` of them, in the order that the query asks for.
    ///
    /// Returns `None` if `cancel` was set, or the query's time was up, before the scan finished.
    pub fn search(&self, query: &Query, limit: usize, cancel: &AtomicBool) -> Option<Results> {
        self.run(query, None, limit, cancel)
    }

    /// Like `search`, but as if entries outside `visible` did not exist. They are not counted either.
    pub fn search_visible(
        &self,
        query: &Query,
        visible: &Visible,
        limit: usize,
        cancel: &AtomicBool,
    ) -> Option<Results> {
        self.run(query, Some(visible), limit, cancel)
    }

    /// Sorts a result among those of other indexes the way `search` sorts its own, lowest first.
    pub fn rank(&self, query: &Query, id: u32) -> Rank<&[u8]> {
        self.rank_with(query, &query.words.join(&b' '), id as usize)
    }

    fn rank_with(&self, query: &Query, exact: &[u8], i: usize) -> Rank<&[u8]> {
        let (name, folded) = (self.name(i as u32), self.folded_name(i));
        let is_down = query.order.is_down;
        let turned = |value: u64| if is_down { !value } else { value };
        let first = match query.order.by {
            By::Best => {
                let first = (tier(&query.words, exact, folded), name.len() as u64);
                return Rank { first, folded: b"", is_down: false, name };
            }
            By::Name => return Rank { first: (0, 0), folded, is_down, name },
            By::Size if self.flags[i] & DIR != 0 => (1, 0),
            By::Size => (0, turned(self.sizes[i])),
            // Moves the dates before 1970 to where they belong.
            By::Modified => (0, turned(self.modified[i] as u64 ^ 1 << 63)),
        };
        Rank { first, folded, is_down: false, name }
    }

    fn run(&self, query: &Query, visible: Option<&Visible>, limit: usize, cancel: &AtomicBool) -> Option<Results> {
        let mut words: Vec<_> = query.words.iter().collect();
        words.sort_by_key(|word| std::cmp::Reverse(word.len()));
        // Those that the user may not see must not even change how long it takes.
        let is_shown = |id: &u32| visible.is_none_or(|visible| visible.contains(*id));
        let is_over = || query.until.is_some_and(|until| Instant::now() > until);
        let folders_at =
            |path: &Vec<Vec<u8>>| -> Vec<u32> { self.folders_at(path).into_iter().filter(is_shown).collect() };
        let mut finders = words.into_iter().map(Finder::new);
        let plan = Plan {
            query,
            driver: finders.next(),
            others: finders.collect(),
            exact: query.words.join(&b' '),
            under: query.under.iter().map(folders_at).collect(),
            visible,
            limit,
        };

        let found = (0..self.len().div_ceil(CHUNK))
            .into_par_iter()
            .try_fold(
                || Found { total: 0, best: BinaryHeap::new() },
                |mut found, chunk| {
                    if cancel.load(Ordering::Relaxed) || is_over() {
                        return None;
                    }
                    let start = chunk * CHUNK;
                    self.scan(&plan, start..(start + CHUNK).min(self.len()), &mut found);
                    Some(found)
                },
            )
            .try_reduce(
                || Found { total: 0, best: BinaryHeap::new() },
                |mut a, mut b| {
                    if a.best.len() < b.best.len() {
                        std::mem::swap(&mut a, &mut b);
                    }
                    a.total += b.total;
                    for candidate in b.best {
                        keep(&mut a.best, candidate, limit);
                    }
                    Some(a)
                },
            )?;

        let ids = found.best.into_sorted_vec().into_iter().map(|c| c.id).collect();
        Some(Results { total: found.total, ids })
    }

    fn scan<'a>(&'a self, plan: &Plan, entries: Range<usize>, found: &mut Found<'a>) {
        // Neighbours often share a folder, so remember the last answer.
        let mut last_folder = (NO_PARENT, false);
        let Some(driver) = &plan.driver else {
            for i in entries {
                self.consider(plan, i, found, &mut last_folder);
            }
            return;
        };
        // Search the whole chunk as one block of text and look up which name each hit is in.
        let end = self.folded_at[entries.end] as usize;
        let mut at = self.folded_at[entries.start] as usize;
        let mut i = entries.start;
        while let Some(offset) = driver.find(&self.folded[at..end]) {
            let hit = at + offset;
            while self.folded_at[i + 1] as usize <= hit {
                i += 1;
            }
            self.consider(plan, i, found, &mut last_folder);
            i += 1;
            at = self.folded_at[i] as usize;
        }
    }

    /// Checks everything except the driving word, then ranks the entry.
    fn consider<'a>(&'a self, plan: &Plan, i: usize, found: &mut Found<'a>, last_folder: &mut (u32, bool)) {
        if self.flags[i] & HIDDEN != 0 || plan.visible.is_some_and(|visible| !visible.contains(i as u32)) {
            return;
        }
        let query = plan.query;
        let is_dir = self.flags[i] & DIR != 0;
        if is_dir && (query.size.is_some() || !query.exts.is_empty()) {
            return;
        }
        if query.size.is_some_and(|span| !span.contains(self.sizes[i]))
            || query.date.is_some_and(|span| !span.contains(self.modified[i]))
        {
            return;
        }
        let name = self.folded_name(i);
        let has_ext = |ext: &Vec<u8>| name.len() > ext.len() && name.ends_with(ext);
        if !query.exts.is_empty() && !query.exts.iter().any(has_ext) {
            return;
        }
        if !plan.others.iter().all(|word| word.find(name).is_some()) {
            return;
        }
        if !plan.under.is_empty() {
            let folder = self.parents[i];
            if last_folder.0 != folder || folder == NO_PARENT {
                *last_folder = (folder, plan.under.iter().all(|set| self.is_within(folder, set)));
            }
            if !last_folder.1 {
                return;
            }
        }

        if plan.visible.is_some_and(|visible| !visible.is_listed(i as u32)) {
            return;
        }
        found.total += 1;
        let len = u64::from(self.name_at[i + 1] - self.name_at[i]);
        let words = &query.words;
        let starts = words.first().is_some_and(|word| name.starts_with(word));
        if query.order.by == By::Best && found.best.len() >= plan.limit {
            // Skip the slower ranking work if even the best possible tier can't make the list.
            let best_tier = if starts { EXACT } else { WORD_START };
            if found.best.peek().is_none_or(|worst| (best_tier, len) > worst.rank.first) {
                return;
            }
        }
        let rank = self.rank_with(query, &plan.exact, i);
        keep(&mut found.best, Candidate { rank, id: i as u32 }, plan.limit);
    }

    /// Whether `folder` is one of `targets` or somewhere inside one.
    fn is_within(&self, mut folder: u32, targets: &[u32]) -> bool {
        while folder != NO_PARENT {
            if targets.contains(&folder) {
                return true;
            }
            folder = self.parents[folder as usize];
        }
        false
    }

    /// Folders with this path, ignoring case. There can be several on a case-sensitive drive.
    fn folders_at(&self, path: &[Vec<u8>]) -> Vec<u32> {
        // A root such as "/" is not written as a part of the path.
        let is_bare_root = |folder: u32| {
            let i = folder as usize;
            self.parents[i] == NO_PARENT && self.folded_name(i) == b"/"
        };
        let matches = |i: usize| {
            let mut folder = i as u32;
            for part in path.iter().rev() {
                if folder == NO_PARENT || self.folded_name(folder as usize) != part {
                    return false;
                }
                folder = self.parents[folder as usize];
            }
            if path.is_empty() { is_bare_root(folder) } else { folder == NO_PARENT || is_bare_root(folder) }
        };
        (0..self.len())
            .into_par_iter()
            .with_min_len(CHUNK)
            .filter(|&i| self.flags[i] & DIR != 0 && matches(i))
            .map(|i| i as u32)
            .collect()
    }
}

/// Adds a candidate, dropping the last one if there are more than `limit`.
fn keep<'a>(best: &mut BinaryHeap<Candidate<'a>>, candidate: Candidate<'a>, limit: usize) {
    if best.len() < limit {
        best.push(candidate);
    } else if let Some(mut worst) = best.peek_mut()
        && candidate < *worst
    {
        *worst = candidate;
    }
}

/// Whether `word` appears in `name` just after something that isn't a letter or digit.
fn at_word_start(name: &[u8], word: &[u8]) -> bool {
    let mut from = 0;
    while let Some(offset) = memchr::memmem::find(&name[from..], word) {
        let at = from + offset;
        if !char_before(name, at).is_some_and(char::is_alphanumeric) {
            return true;
        }
        from = at + 1;
    }
    false
}

/// The character ending at `at`, if there is one and it is valid.
fn char_before(name: &[u8], at: usize) -> Option<char> {
    (1..=at.min(4)).find_map(|len| std::str::from_utf8(&name[at - len..at]).ok()?.chars().next())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Order;
    use crate::index::{Entry, IndexBuilder};

    /// Names use `/` for folders, which must come before their contents. A trailing `/` marks a folder.
    fn index(paths: &[&[u8]]) -> Index {
        let mut builder = IndexBuilder::default();
        let mut folders: Vec<(&[u8], u32)> = Vec::new();
        for (i, path) in paths.iter().enumerate() {
            let (path, is_dir) = path.strip_suffix(b"/").map_or((*path, false), |p| (p, true));
            let (parent, name) = match path.iter().rposition(|&b| b == b'/') {
                Some(at) => {
                    let folder = folders.iter().find(|(p, _)| *p == &path[..at]).unwrap();
                    (Some(folder.1), &path[at + 1..])
                }
                None => (None, path),
            };
            let entry =
                Entry { name, parent, size: i as u64 * 100, used: i as u64 * 100, modified: i as i64 * 86_400, is_dir };
            let id = builder.push(entry).unwrap();
            if is_dir {
                folders.push((path, id));
            }
        }
        builder.finish().unwrap().0
    }

    #[test]
    fn gives_up_when_time_is_up() {
        let index = index(&[b"a", b"b"]);
        let query = |until| Query { until: Some(until), ..Query::default() };
        let (now, hour) = (Instant::now(), std::time::Duration::from_secs(3600));
        assert!(index.search(&query(now + hour), 9, &AtomicBool::new(false)).is_some());
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_eq!(index.search(&query(now), 9, &AtomicBool::new(false)), None);
    }

    #[test]
    fn counts_the_parts_of_a_query() {
        let parts = |text: &str| text.parse::<Query>().unwrap().parts();
        assert_eq!(parts(""), 0);
        // The same extension or folder again is no more work, so it doesn't count.
        assert_eq!(parts("a b ext:c,d,c under:/x under:/x size:1"), 5);
        assert_eq!(parts(&"a ".repeat(100)), 100);
    }

    fn find(index: &Index, query: &str) -> Vec<u32> {
        let results = index.search(&query.parse().unwrap(), 100, &AtomicBool::new(false)).unwrap();
        assert_eq!(results.total, results.ids.len());
        results.ids
    }

    #[test]
    fn ranking_order() {
        let index =
            index(&[b"xreport", b"my-report.txt", b"Report.txt", b"REPORT", b"report", b"reports", b"unrelated"]);
        assert_eq!(find(&index, "report"), [3, 4, 5, 2, 1, 0]);
    }

    #[test]
    fn several_words() {
        let index = index(&[b"big red dog", b"red dog", b"dogred", b"red", b"dog.red"]);
        assert_eq!(find(&index, "red dog"), [1, 4, 0, 2]);
        assert_eq!(find(&index, "RED DOG BIG"), [0]);
        assert_eq!(find(&index, r#""red dog""#), [1, 0]);
    }

    #[test]
    fn matches_never_span_names() {
        let index = index(&[b"ab", b"cd", b"bc"]);
        assert_eq!(find(&index, "bc"), [2]);
    }

    #[test]
    fn unicode_and_invalid_names() {
        let index =
            index(&["Éléphant.txt".as_bytes(), b"bad\xED\xA0\x80Name", "日本語.md".as_bytes(), "ΟΔΟΣ".as_bytes()]);
        assert_eq!(find(&index, "éLÉ"), [0]);
        assert_eq!(find(&index, "ele"), [0; 0]);
        assert_eq!(find(&index, "name"), [1]);
        assert_eq!(find(&index, "本"), [2]);
        assert_eq!(find(&index, "οδος"), [3]);
    }

    #[test]
    fn filters() {
        let index = index(&[
            b"C:/",
            b"C:/Docs/",
            b"C:/Docs/a.PDF",
            b"C:/Docs/Old/",
            b"C:/Docs/Old/b.tar.gz",
            b"C:/Docs2/",
            b"C:/Docs2/.pdf",
            b"C:/Docs2/folder.pdf/",
        ]);
        assert_eq!(find(&index, "ext:pdf"), [2]);
        assert_eq!(find(&index, "ext:gz"), [4]);
        assert_eq!(find(&index, "ext:tar.gz,pdf"), [2, 4]);
        assert_eq!(find(&index, "size:200..400"), [2, 4]);
        assert_eq!(find(&index, "date:1970-01-02..1970-01-04"), [3, 1, 2]);
        assert_eq!(find(&index, r"under:c:\docs"), [3, 2, 4]);
        assert_eq!(find(&index, r"under:c:\docs under:c:\docs\old"), [4]);
        assert_eq!(find(&index, r"under:docs"), [0; 0]);
        assert_eq!(find(&index, r"under:c:\docs\a.pdf"), [0; 0]);
        assert_eq!(find(&index, "").len(), 8);
    }

    #[test]
    fn linux_root() {
        let mut builder = IndexBuilder::default();
        for (name, parent) in [("/", None), ("home", Some(0)), ("me", Some(1))] {
            let entry = Entry { name: name.as_bytes(), parent, size: 0, used: 0, modified: 0, is_dir: true };
            builder.push(entry).unwrap();
        }
        let index = builder.finish().unwrap().0;
        assert_eq!(find(&index, "under:/home"), [2]);
        assert_eq!(find(&index, "under:/"), [2, 1]);
    }

    #[test]
    fn hidden_entries() {
        let index =
            index(&[b"C:/", b"C:/open/", b"C:/open/x1", b"C:/shut/", b"C:/shut/x2", b"C:/shut/in/", b"C:/shut/in/x3"]);
        let mut asked = Vec::new();
        let visible = index.visible(|id| {
            asked.push(id);
            id != 3
        });
        // The closed folder itself shows, but nothing in it, even inside a folder that is open.
        let all = |query: &str| {
            index.search_visible(&query.parse().unwrap(), &visible, 100, &AtomicBool::new(false)).unwrap()
        };
        assert_eq!(all("x"), Results { total: 1, ids: vec![2] });
        assert_eq!(all("shut").ids, [3]);
        assert_eq!(all(r"under:c:\shut").total, 0);
        assert_eq!(all(r"under:c:\shut\in").total, 0);
        assert_eq!((all("").total, visible.count()), (4, 4));
        // Folder 5 is out of reach, so nobody needs to ask about it.
        assert_eq!(asked, [0, 1, 3]);
        assert!(!visible.contains(1000));
    }

    #[test]
    fn dates_before_1970_and_folders_without_a_size() {
        let mut builder = IndexBuilder::with_capacity(4);
        let things = [(5, i64::MIN, false), (0, 0, true), (0, -1, false), (u64::MAX, i64::MAX, false)];
        for (size, modified, is_dir) in things {
            builder.push(Entry { name: b"a", parent: None, size, used: size, modified, is_dir }).unwrap();
        }
        let index = builder.finish().unwrap().0;
        let sorted = |by, is_down| {
            let query = "a".parse::<Query>().unwrap().sorted(Order::new(by, is_down));
            index.search(&query, 4, &AtomicBool::new(false)).unwrap().ids
        };
        assert_eq!(sorted(By::Modified, false), [0, 2, 1, 3]);
        assert_eq!(sorted(By::Modified, true), [3, 1, 2, 0]);
        assert_eq!(sorted(By::Size, false), [2, 0, 3, 1]);
        assert_eq!(sorted(By::Size, true), [3, 0, 2, 1]);
    }

    #[test]
    fn limit_and_cancel() {
        let index = index(&[b"a1", b"a", b"a22"]);
        let query = "a".parse().unwrap();
        let go = AtomicBool::new(false);
        assert_eq!(index.search(&query, 2, &go), Some(Results { total: 3, ids: vec![1, 0] }));
        assert_eq!(index.search(&query, 0, &go), Some(Results { total: 3, ids: vec![] }));
        assert_eq!(index.search(&query, 2, &AtomicBool::new(true)), None);
    }
}
