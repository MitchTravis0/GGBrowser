//! Limits how many connections there are, so that one user can't lock the others out.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// Connections at the same time from one person: a session on Windows, an account on Linux. An app needs one or two.
pub const MOST_PER_SESSION: usize = 16;
/// Connections at the same time from everyone, in case there are very many sessions.
const MOST: usize = 256;

#[derive(Default)]
pub struct Places {
    /// Sessions with at least one connection.
    taken: Mutex<HashMap<u32, usize>>,
    freed: Condvar,
}

impl Places {
    fn taken(&self) -> MutexGuard<'_, HashMap<u32, usize>> {
        self.taken.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Never waits, because everyone else would wait too.
    pub fn take(self: &Arc<Self>, session: u32) -> Option<Place> {
        let mut taken = self.taken();
        if taken.values().sum::<usize>() >= MOST || taken.get(&session).is_some_and(|count| *count >= MOST_PER_SESSION)
        {
            return None;
        }
        *taken.entry(session).or_default() += 1;
        Some(Place { places: self.clone(), session })
    }

    /// Waits until all places are free, but not longer than `time`.
    pub fn wait_until_free(&self, time: Duration) {
        let _ = self.freed.wait_timeout_while(self.taken(), time, |taken| !taken.is_empty());
    }
}

/// Frees a connection's place when dropped, also after a panic.
pub struct Place {
    places: Arc<Places>,
    session: u32,
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut taken = self.places.taken();
        if let Some(count) = taken.get_mut(&self.session) {
            *count -= 1;
            if *count == 0 {
                taken.remove(&self.session);
            }
        }
        self.places.freed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_session_cannot_lock_out_another() {
        let places = Arc::new(Places::default());
        let mut greedy: Vec<_> = std::iter::from_fn(|| places.take(1)).collect();
        assert_eq!(greedy.len(), MOST_PER_SESSION);
        let other: Vec<_> = std::iter::from_fn(|| places.take(2)).collect();
        assert_eq!(other.len(), MOST_PER_SESSION);
        // A place that gets free goes to the session that had it.
        greedy.pop();
        assert!(places.take(2).is_none());
        assert!(places.take(1).is_some());
        drop((greedy, other));
        assert!(places.taken().is_empty());
    }

    #[test]
    fn there_is_a_limit_for_everyone() {
        let places = Arc::new(Places::default());
        let all: Vec<_> = (0..1000).filter_map(|session| places.take(session)).collect();
        assert_eq!(all.len(), MOST);
    }
}
