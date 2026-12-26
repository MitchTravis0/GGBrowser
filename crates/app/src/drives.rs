//! The drives in the side bar, with their names and free space.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::folder;

/// How often to look for new drives.
const LOOK: Duration = Duration::from_secs(3);
/// How often to ask each one for its free space.
const ASK: Duration = Duration::from_secs(20);

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Drive {
    pub path: PathBuf,
    /// Such as `System (C:)`.
    pub name: String,
    /// Free bytes, and all. `None` until it has answered, or if there is no disk in it.
    pub space: Option<(u64, u64)>,
}

#[derive(Default)]
struct State {
    drives: Arc<Vec<Drive>>,
    /// When each was asked, and whether it still has to answer.
    asked: HashMap<PathBuf, (Instant, bool)>,
    in_front: bool,
    is_closed: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    ready: Box<dyn Fn() + Send + Sync>,
}

pub struct Drives(Arc<Shared>);

impl Drives {
    /// `ready` is called on another thread when something has changed.
    pub fn new(ready: impl Fn() + Send + Sync + 'static) -> Self {
        let state = State { in_front: true, ..State::default() };
        let shared = Arc::new(Shared { state: state.into(), changed: Condvar::new(), ready: Box::new(ready) });
        let this = Self(shared.clone());
        std::thread::spawn(move || shared.follow());
        this
    }

    pub fn list(&self) -> Arc<Vec<Drive>> {
        self.0.lock().drives.clone()
    }

    pub fn set_in_front(&self, in_front: bool) {
        let mut state = self.0.lock();
        if state.in_front != in_front {
            state.in_front = in_front;
            self.0.changed.notify_all();
        }
    }
}

impl Drop for Drives {
    fn drop(&mut self) {
        self.0.lock().is_closed = true;
        self.0.changed.notify_all();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("nothing can fail while the drives are locked")
    }

    fn follow(self: Arc<Self>) {
        loop {
            let found = folder::top();
            let mut state = self.lock();
            if state.is_closed {
                return;
            }
            let old = state.drives.clone();
            let drives: Vec<_> = found
                .into_iter()
                .filter_map(|entry| {
                    let path = entry.path?;
                    let known = old.iter().find(|drive| drive.path == path).cloned();
                    Some(known.unwrap_or_else(|| Drive { name: plain_name(&path), path, space: None }))
                })
                .collect();
            state.asked.retain(|path, _| drives.iter().any(|drive| drive.path == *path));
            for drive in &drives {
                let asked = state.asked.get(&drive.path);
                if asked.is_none_or(|(when, is_waiting)| !is_waiting && when.elapsed() >= ASK) {
                    state.asked.insert(drive.path.clone(), (Instant::now(), true));
                    // Each on its own thread, because a network drive that is gone can block for a minute.
                    let (shared, path) = (self.clone(), drive.path.clone());
                    std::thread::spawn(move || shared.ask(path));
                }
            }
            let is_new = *old != drives;
            if is_new {
                state.drives = Arc::new(drives);
                drop(state);
                (self.ready)();
                state = self.lock();
            }
            let start = Instant::now();
            while !state.is_closed && (!state.in_front || start.elapsed() < LOOK) {
                state = if state.in_front {
                    let left = LOOK.saturating_sub(start.elapsed());
                    self.changed.wait_timeout(state, left).expect("nothing can fail while the drives are locked").0
                } else {
                    self.changed.wait(state).expect("nothing can fail while the drives are locked")
                };
            }
        }
    }

    fn ask(&self, path: PathBuf) {
        let (name, space) = look(&path);
        let mut state = self.lock();
        if let Some((_, is_waiting)) = state.asked.get_mut(&path) {
            *is_waiting = false;
        }
        let mut drives = state.drives.to_vec();
        let Some(drive) = drives.iter_mut().find(|drive| drive.path == path) else { return };
        let new = Drive { path, name, space };
        if *drive != new && !state.is_closed {
            *drive = new;
            state.drives = Arc::new(drives);
            drop(state);
            (self.ready)();
        }
    }
}

/// Such as `C:`, without asking the drives.
pub fn names() -> Vec<String> {
    let places = crate::folder::top();
    places.into_iter().map(|place| place.name.to_string_lossy().into_owned()).collect()
}

/// `C:`, or the name of the folder on Linux.
fn plain_name(path: &Path) -> String {
    if cfg!(windows) {
        return path.to_string_lossy().trim_end_matches('\\').to_owned();
    }
    match path.file_name() {
        // The one place besides the whole computer is the user's own folder.
        Some(_) => "Home folder".into(),
        None => "Computer".into(),
    }
}

#[cfg(windows)]
fn look(path: &Path) -> (String, Option<(u64, u64)>) {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr::null_mut;

    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetVolumeInformationW};
    let root: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut name = [0u16; 261];
    let (mut free, mut all) = (0, 0);
    // SAFETY: the path ends with a zero, all pointers are to live locals or null where that is allowed, and the length of
    // the name is passed.
    let (kind, has_name, has_space) = unsafe {
        (
            GetDriveTypeW(root.as_ptr()),
            GetVolumeInformationW(
                root.as_ptr(),
                name.as_mut_ptr(),
                name.len() as u32,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                0,
            ) != 0,
            GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut all, null_mut()) != 0,
        )
    };
    let length = name.iter().position(|letter| *letter == 0).unwrap_or(0);
    let label = String::from_utf16_lossy(&name[..if has_name { length } else { 0 }]);
    let kind = match kind {
        2 => "Removable drive",
        4 => "Network drive",
        5 => "Disc drive",
        _ => "Local disk",
    };
    let label = if label.trim().is_empty() { kind } else { label.trim() };
    (format!("{label} ({})", plain_name(path)), (has_space && all > 0).then_some((free, all)))
}

#[cfg(not(windows))]
fn look(path: &Path) -> (String, Option<(u64, u64)>) {
    // The user's own folder is on a drive that is there already, or has no space of its own to tell.
    let is_root = path.parent().is_none();
    let space = rustix::fs::statvfs(path).ok().filter(|_| is_root);
    let space = space.map(|found| (found.f_bavail * found.f_frsize, found.f_blocks * found.f_frsize));
    (plain_name(path), space.filter(|(_, all)| *all > 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn found_with_their_space() {
        let (told, news) = std::sync::mpsc::channel();
        let drives = Drives::new(move || {
            let _ = told.send(());
        });
        let start = Instant::now();
        let own = std::env::current_dir().unwrap();
        let here = |list: &[Drive]| list.iter().rfind(|drive| own.starts_with(&drive.path)).cloned();
        let found = loop {
            // Every change is announced, or the window wouldn't show it.
            news.recv_timeout(Duration::from_secs(10)).expect("an answer");
            let list = drives.list();
            if let Some(drive) = here(&list).filter(|drive| drive.space.is_some()) {
                break drive;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "{list:?}");
        };
        let (free, all) = found.space.unwrap();
        assert!(free <= all && all > 1 << 20, "{found:?}");
        assert!(!cfg!(windows) || found.name.ends_with(":)"), "{found:?}");
    }
}
