//! Follows a drive with NTFS.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ggb_platform::{FollowError, Follower, JournalError, Scan, Start};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES};

use crate::access::User;
use crate::protocol::DriveState;
use crate::rules::{Key, Learner, MOST_BYTES};
use crate::server::Shared;

use super::Drive;

/// How often to look for changes.
const PAUSE: Duration = Duration::from_millis(500);

/// How long to wait after a drive could not be indexed.
const RETRY: Duration = Duration::from_secs(60);

/// A drive waits this long for permissions to stay the same, so that a user who keeps changing some can't
/// keep it from everyone. Folders whose permissions aren't certain stay closed.
const SETTLE: Duration = Duration::from_secs(10);

/// Save after this many bytes of the journal. The file is large, so not after every change. Windows keeps
/// about 32 MB, and what isn't saved is only read again after a crash.
const SAVE_AFTER: i64 = 8 << 20;

/// How to scan it.
pub type HowToRead = Box<dyn Fn() -> Scan + Send>;

impl Drive {
    /// The user can get to every drive.
    pub fn is_reachable(&self, _: &User) -> bool {
        true
    }

    /// Runs until the service stops. `at` is this drive's place in the service.
    pub fn run(&self, shared: &Shared, at: usize, scan: HowToRead) {
        let root = PathBuf::from(format!(r"{}\", self.name));
        let saved = shared.data.join(format!("{}.ggb", self.name.trim_end_matches(':')));
        let start = || {
            with_journal(
                || Follower::start(&root, &saved, scan()),
                || {
                    let made = shared.make_journal?(&root);
                    shared.log(&match &made {
                        Ok(()) => format!("{} had no change journal, so Windows keeps one now", self.name),
                        Err(error) => format!("{} has no change journal, and none can be made: {error}", self.name),
                    });
                    made.ok()
                },
            )
        };
        let (mut follower, folder) = loop {
            let started =
                start().and_then(|started| Ok((started, open(&root).map_err(|e| FollowError::Journal(e.into()))?)));
            match started {
                Ok(((follower, from), folder)) => {
                    shared.log(&format!("{} {}", self.name, describe(&from)));
                    break (follower, folder);
                }
                Err(error) => {
                    shared.log(&format!("{} {error}", self.name));
                    self.set_state(DriveState::Failed);
                    if shared.wait(RETRY) {
                        return;
                    }
                }
            }
        };
        let mut learner = Learner::default();
        let mut saved_at = None;
        let mut failing = false;
        let mut looked = None;
        loop {
            let result = follower.catch_up();
            // Only the first of a series, so that the log stays short.
            if let Err(error) = &result
                && !failing
            {
                shared.log(&format!("{} can't follow changes: {error}", self.name));
            }
            failing = result.is_err();
            self.learn(&mut learner, &follower, &folder);
            let is_long = looked.get_or_insert_with(Instant::now).elapsed() > SETTLE;
            // Not before the changes since the last run are in, and the permissions are certain.
            if !failing && self.contents().is_none() && (learner.is_settled() || is_long) {
                self.set_contents(Some(follower.contents().clone()));
                self.set_state(DriveState::Ready);
                shared.log(&format!("{} ready, {} names", self.name, follower.read().live().count()));
            }
            shared.refresh(at);
            let stop = shared.stopping();
            let position = follower.position();
            let due = saved_at.is_none_or(|at| position.at - at >= SAVE_AFTER || position.at < at);
            // Without changes there is nothing new to save.
            if !failing && (due || stop && saved_at != Some(position.at)) {
                match follower.save(&saved) {
                    Ok(()) => saved_at = Some(position.at),
                    Err(error) => {
                        shared.log(&format!("{} can't save the index: {error}", self.name));
                        // Try again after the next stretch, not every time.
                        saved_at = Some(position.at);
                    }
                }
            }
            if stop || shared.wait(PAUSE) && failing {
                return;
            }
        }
    }

    fn learn(&self, learner: &mut Learner, follower: &Follower, folder: &File) {
        // Only this thread writes, so the lookups don't have to hold up searches.
        let known = self.rules.read().expect("adding rules can't fail");
        let new = learner.learn(follower, folder, &known.known, MOST_BYTES.saturating_sub(known.bytes));
        drop(known);
        if !new.is_empty() {
            let mut rules = self.rules.write().expect("adding rules can't fail");
            rules.add(new);
            if rules.bytes > MOST_BYTES / 2 {
                let used = follower.read().folders().map(|(folder, number)| Key::new(folder, number)).collect();
                rules.keep(&used);
            }
        }
    }
}

/// Tries again if there was no journal and `make` made one.
fn with_journal<T>(
    start: impl Fn() -> Result<T, FollowError>,
    make: impl FnOnce() -> Option<()>,
) -> Result<T, FollowError> {
    match start() {
        Err(FollowError::Journal(JournalError::None)) if make().is_some() => start(),
        result => result,
    }
}

fn open(root: &std::path::Path) -> io::Result<File> {
    OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(root)
}

fn describe(from: &Start) -> String {
    match from {
        Start::Resumed => "continuing from the saved index".into(),
        Start::First => "indexed for the first time".into(),
        Start::Unreadable(error) => format!("indexed again, because the saved index can't be used: {error}"),
        Start::TooOld => "indexed again, because the saved index is too old".into(),
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// Making one for real would change a drive.
    #[test]
    fn makes_a_journal_only_where_there_is_none() {
        let none = || Err(FollowError::Journal(JournalError::None));
        let (made, tries) = (Cell::new(0), Cell::new(0));
        let make = || {
            made.set(made.get() + 1);
            Some(())
        };
        let start = || {
            tries.set(tries.get() + 1);
            if made.get() == 0 { none() } else { Ok(()) }
        };
        assert!(with_journal(start, make).is_ok());
        assert_eq!((made.get(), tries.get()), (1, 2));
        // It isn't made again, and other errors don't lead to one.
        assert!(with_journal(start, make).is_ok());
        for error in [JournalError::Lost, JournalError::Io(io::ErrorKind::PermissionDenied.into())] {
            let error = Cell::new(Some(error));
            assert!(with_journal(|| Err::<(), _>(FollowError::Journal(error.take().unwrap())), make).is_err());
        }
        assert_eq!(made.get(), 1);
        // If that fails, once is enough.
        tries.set(0);
        let again = || {
            tries.set(tries.get() + 1);
            none()
        };
        assert!(with_journal::<()>(again, || None).is_err());
        assert_eq!(tries.get(), 1);
    }
}
