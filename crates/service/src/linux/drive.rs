//! Follows a file system of Linux.

use std::io;
use std::path::Path;
use std::time::Duration;

use ggb_core::LoadError;
use ggb_platform::{FollowError, Follower, rule_of};

use super::Drive;
use crate::access::User;
use crate::protocol::DriveState;
use crate::rules::Key;
use crate::server::Shared;

/// How often to look for changes.
const PAUSE: Duration = Duration::from_millis(500);

/// How long to wait after a drive could not be indexed, or was unmounted.
const RETRY: Duration = Duration::from_secs(60);

/// There is only one way.
pub type HowToRead = ();

impl Drive {
    /// Whether the user can get to where it is mounted. Those folders are on other drives.
    pub fn is_reachable(&self, user: &User) -> bool {
        let above = Path::new(&self.name).ancestors().skip(1);
        user.account == 0
            || above.into_iter().all(|folder| rule_of(folder).and_then(|rule| user.can_list(&rule)).unwrap_or(false))
    }

    /// Runs until the service stops. `at` is this drive's place in the service.
    pub fn run(&self, shared: &Shared, at: usize, (): HowToRead) {
        while let Err(error) = self.follow(shared, at) {
            shared.log(&format!("{} {error}", self.name));
            self.set_contents(None);
            self.set_state(DriveState::Failed);
            if shared.wait(RETRY) {
                return;
            }
        }
    }

    fn follow(&self, shared: &Shared, at: usize) -> Result<(), FollowError> {
        let stopping = || shared.stopping();
        let mut follower = Follower::start(Path::new(&self.name))?;
        let saved = shared.data.join(format!("{:016x}.ggb", follower.id()?));
        let mut learned = 0;
        match follower.load(&saved) {
            Ok(()) => {
                self.learn(&mut learned, &follower);
                self.show(&follower);
                shared.log(&format!("{} shows the saved index until it was read again", self.name));
            }
            Err(LoadError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
                shared.log(&format!("{} is indexed for the first time", self.name));
            }
            Err(error) => shared.log(&format!("{} has a saved index that can't be used: {error}", self.name)),
        }
        follower.scan(&stopping)?;
        if follower.stats.scans == 0 {
            return Ok(());
        }
        self.learn(&mut learned, &follower);
        self.show(&follower);
        let names = follower.contents().map_or(0, |contents| contents.read().map_or(0, |all| all.live().count()));
        let (time, failed) = (follower.stats.scan_time.as_secs_f32(), follower.stats.failed);
        shared.log(&format!("{} ready, {names} names in {time:.1} s, {failed} not readable", self.name));
        self.save(shared, &follower, &saved);
        let mut failing = false;
        loop {
            match follower.catch_up(&stopping) {
                Err(FollowError::Gone) => return Err(FollowError::Gone),
                // Only the first of a series, so that the log stays short.
                Err(error) if !failing => {
                    shared.log(&format!("{} can't follow changes: {error}", self.name));
                    failing = true;
                }
                result => failing = result.is_err(),
            }
            self.learn(&mut learned, &follower);
            shared.refresh(at);
            // Every start reads the drive again, so saving more often would only wear it out.
            if shared.stopping() {
                self.save(shared, &follower, &saved);
                return Ok(());
            }
            shared.wait(PAUSE);
        }
    }

    fn show(&self, follower: &Follower) {
        self.set_contents(follower.contents().cloned());
        self.set_state(DriveState::Ready);
    }

    fn save(&self, shared: &Shared, follower: &Follower, to: &Path) {
        if let Err(error) = follower.save(to) {
            shared.log(&format!("{} can't save the index: {error}", self.name));
        }
    }

    /// Until this is done, folders with new rules are closed.
    fn learn(&self, learned: &mut u64, follower: &Follower) {
        let (rules, version) = follower.rules();
        if *learned != version {
            *learned = version;
            let known = rules.map(|(number, rule)| (Key(number), rule.clone())).collect();
            let mut rules = self.rules.write().expect("adding rules can't fail");
            rules.known = known;
            rules.version += 1;
        }
    }
}
