//! One connected program and what its user may see. The only place that searches.

use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ggb_core::{Order, Query, Visible};
use ggb_platform::Contents;

use crate::access::User;
use crate::drive::{Drive, Rules};
use crate::protocol::{DriveState, FULL_REPLY, Item, MOST_RESULTS, MOST_SHARES, Reply, Results, Share};
use crate::rules::Key;

const SEPARATOR: u8 = std::path::MAIN_SEPARATOR as u8;

/// Keep things ready for this long after a search.
const RECENT: Duration = Duration::from_secs(60);

/// Far more than anyone types. Without limits, one user's search could keep the others waiting.
const MOST_PARTS: usize = 64;
const LONGEST_SEARCH: Duration = Duration::from_secs(5);

/// Adding up a drive takes some memory for each file, so only one at a time.
static ADDING_UP: Mutex<()> = Mutex::new(());

pub struct Session {
    user: User,
    views: Vec<Mutex<View>>,
    last_search: Mutex<Instant>,
}

/// What the user may see of one drive.
#[derive(Default)]
struct View {
    visible: Option<Visible>,
    /// The contents and rules it was made from.
    versions: (u64, u64),
    /// Whether the user may list folders with these permissions. A rule never changes, and neither does
    /// the identity of a connection, so an answer holds for as long as the connection.
    answers: HashMap<Key, bool>,
}

impl Session {
    pub fn new(user: User, drives: usize) -> Self {
        let views = (0..drives).map(|_| Mutex::default()).collect();
        Self { user, views, last_search: Mutex::new(Instant::now()) }
    }

    fn view(&self, at: usize) -> MutexGuard<'_, View> {
        self.views[at].lock().expect("working out what is visible failed")
    }

    /// Prepares the next search after a change, so that typing stays fast.
    pub fn refresh(&self, at: usize, drive: &Drive) {
        if self.last_search.lock().expect("setting a time can't fail").elapsed() < RECENT
            && let Some(contents) = drive.contents()
            // While it is searching, the drive must not wait for it.
            && let Ok(mut view) = self.views[at].try_lock()
        {
            let contents = contents.read().expect("an update stopped halfway");
            let rules = drive.rules.read().expect("adding rules can't fail");
            view.update(&self.user, &contents, &rules);
        }
    }

    pub fn search(&self, drives: &[Drive], text: &str, limit: u32, order: Order) -> Reply {
        *self.last_search.lock().expect("setting a time can't fail") = Instant::now();
        let query = match text.parse::<Query>() {
            Ok(query) if query.parts() > MOST_PARTS => return Reply::Refused("the search has too many words".into()),
            Ok(query) => query.sorted(order).within(LONGEST_SEARCH),
            Err(error) => return Reply::Refused(format!("{error}")),
        };
        let limit = limit.min(MOST_RESULTS) as usize;
        let mut reply = Results::default();
        let mut found = Vec::new();
        for (at, drive) in drives.iter().enumerate() {
            if !drive.is_reachable(&self.user) {
                continue;
            }
            let Some(contents) = drive.contents() else {
                reply.missing_drives += 1;
                continue;
            };
            let mut view = self.view(at);
            // Held until the names are copied, so that IDs, names and permissions belong together.
            let contents = contents.read().expect("an update stopped halfway");
            let rules = drive.rules.read().expect("adding rules can't fail");
            let visible = view.update(&self.user, &contents, &rules);
            let index = contents.live().index();
            let Some(results) = index.search_visible(&query, visible, limit, &AtomicBool::new(false)) else {
                return Reply::Refused("the search took too long".into());
            };
            reply.total += results.total as u64;
            let mut size = 0;
            for id in results.ids {
                let item = Item {
                    path: index.path(id, SEPARATOR),
                    size: index.size(id),
                    modified: index.modified(id),
                    is_dir: index.is_dir(id),
                };
                size += item.path.len() + 32;
                if size > FULL_REPLY {
                    break;
                }
                found.push((index.rank(&query, id).to_owned(), item));
            }
        }
        if drives.len() > 1 {
            // Keeps the order within a drive.
            found.sort_by(|a, b| a.0.cmp(&b.0));
        }
        let mut size = 0;
        for (_, item) in found.into_iter().take(limit) {
            size += item.path.len() + 32;
            if size > FULL_REPLY {
                break;
            }
            reply.items.push(item);
        }
        Reply::Results(reply)
    }

    /// What takes the most space in this folder, or on each drive. Only counts what the user may see.
    pub fn space(&self, drives: &[Drive], place: &[u8], limit: u32) -> Reply {
        *self.last_search.lock().expect("setting a time can't fail") = Instant::now();
        let reachable = drives.iter().enumerate().filter(|(_, drive)| drive.is_reachable(&self.user));
        let chosen: Vec<_> = if place.is_empty() {
            reachable.collect()
        } else {
            // Drives of Linux can be inside each other. The folder is on the innermost.
            reachable
                .filter(|(_, drive)| is_at_or_in(place, drive.name.as_bytes()))
                .max_by_key(|(_, drive)| drive.name.len())
                .into_iter()
                .collect()
        };
        let limit = limit.min(MOST_SHARES) as usize / chosen.len().max(1);
        let mut reply = Vec::new();
        let mut size = 0;
        for (at, drive) in chosen {
            let Some(contents) = drive.contents() else { continue };
            let _turn = ADDING_UP.lock().unwrap_or_else(|error| error.into_inner());
            let mut view = self.view(at);
            let contents = contents.read().expect("an update stopped halfway");
            let rules = drive.rules.read().expect("adding rules can't fail");
            let visible = view.update(&self.user, &contents, &rules);
            let (live, index) = (contents.live(), contents.live().index());
            let place = if place.is_empty() { drive.name.as_bytes() } else { place };
            let Some(folder) = index.folder_at(place, SEPARATOR) else { continue };
            let start = reply.len() as u32;
            // Half of it for what is directly in the folder, and the rest for what is inside of that.
            for one in live.space(folder, visible, limit / 2, limit) {
                let id = one.id;
                let name = match one.parent {
                    None => index.path(id, SEPARATOR),
                    Some(_) => index.name(id).to_vec(),
                };
                size += name.len() + 41;
                if size > FULL_REPLY {
                    break;
                }
                reply.push(Share {
                    parent: one.parent.map(|parent| start + parent),
                    name,
                    size: one.size,
                    used: one.used,
                    files: one.files,
                    modified: index.modified(id),
                    is_dir: index.is_dir(id),
                });
            }
        }
        Reply::Space(reply)
    }

    pub fn status(&self, drives: &[Drive]) -> Reply {
        let describe = |drive: &Drive| crate::protocol::Drive {
            name: drive.name.clone(),
            state: drive.state.lock().map_or(DriveState::Failed, |state| *state),
        };
        // No numbers of files: they would tell how much is hidden.
        Reply::Status(drives.iter().map(describe).collect())
    }
}

/// Whether a path leads to this folder or into it.
fn is_at_or_in(path: &[u8], folder: &[u8]) -> bool {
    let folder = folder.strip_suffix(&[SEPARATOR]).unwrap_or(folder);
    let Some((start, rest)) = path.split_at_checked(folder.len()) else { return false };
    let is_same = if cfg!(windows) { start.eq_ignore_ascii_case(folder) } else { start == folder };
    is_same && rest.first().is_none_or(|&byte| byte == SEPARATOR)
}

impl View {
    fn update(&mut self, user: &User, contents: &Contents, rules: &Rules) -> &Visible {
        let versions = (contents.version(), rules.version);
        if self.versions != versions {
            self.visible = None;
            self.answers.retain(|key, _| rules.known.contains_key(key));
        }
        let answers = &mut self.answers;
        self.versions = versions;
        self.visible.get_or_insert_with(|| {
            let live = contents.live();
            let mut visible = live.index().visible(|id| {
                let folder = live.file(id);
                // Anything unknown counts as closed.
                let Some(number) = contents.permissions(folder) else { return false };
                let key = Key::new(folder, number);
                let Some(rule) = rules.known.get(&key) else { return false };
                *answers.entry(key).or_insert_with(|| user.can_list(rule).unwrap_or(false))
            });
            contents.unlisted().for_each(|id| visible.unlist(id));
            visible
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_drive_a_folder_is_on() {
        let is_in = |path: &str, drive: &str| is_at_or_in(path.as_bytes(), drive.as_bytes());
        if cfg!(windows) {
            assert_eq!(
                [r"C:\", "c:", r"C:\a", r"D:\", ""].map(|path| is_in(path, "C:")),
                [true, true, true, false, false]
            );
        } else {
            let paths = ["/home", "/home/a", "/homes", "/", "/Home"];
            assert_eq!(paths.map(|path| is_in(path, "/home")), [true, true, false, false, false]);
            assert_eq!(paths.map(|path| is_in(path, "/")), [true; 5]);
        }
    }
}
