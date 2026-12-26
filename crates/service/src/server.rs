//! Starts everything and takes connections.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use ggb_platform::Scan;

use crate::access::{User, private_folder, read_any_rule};
use crate::client;
use crate::drive::Drive;
use crate::pipe;
use crate::places::Places;
use crate::protocol::{Reply, Request};
use crate::session::Session;

pub struct Settings {
    /// Such as `\\.\pipe\ggbrowser`.
    pub pipe: String,
    /// For the saved indexes. Made if it doesn't exist, and closed to other users.
    pub data: PathBuf,
    /// Such as `C:`, with the way to scan it.
    pub drives: Vec<(String, Box<dyn Fn() -> Scan + Send>)>,
    /// How to give a drive a change journal if it has none. Without this, such a drive can't be indexed.
    pub make_journal: Option<fn(&Path) -> io::Result<()>>,
    /// Gets a line for each event. They never hold file names.
    pub log: Box<dyn Fn(&str) + Send + Sync>,
}

/// A running service. Stops when dropped.
pub struct Service {
    shared: Arc<Shared>,
    pipe: String,
    threads: Vec<JoinHandle<()>>,
}

pub struct Shared {
    pub data: PathBuf,
    pub make_journal: Option<fn(&Path) -> io::Result<()>>,
    drives: Vec<Drive>,
    sessions: Mutex<Vec<Weak<Session>>>,
    log: Box<dyn Fn(&str) + Send + Sync>,
    stop: Mutex<bool>,
    stopped: Condvar,
    places: Arc<Places>,
}

impl Shared {
    pub fn log(&self, line: &str) {
        (self.log)(line);
    }

    pub fn stopping(&self) -> bool {
        *self.stop.lock().expect("setting a flag can't fail")
    }

    /// Waits this long, or until the service stops. Returns whether it stops.
    pub fn wait(&self, time: Duration) -> bool {
        let stop = self.stop.lock().expect("setting a flag can't fail");
        *self.stopped.wait_timeout_while(stop, time, |stop| !*stop).expect("setting a flag can't fail").0
    }

    /// Prepares everyone who searched lately for the next search on this drive.
    pub fn refresh(&self, at: usize) {
        // The list is free again before the work starts, because new connections need it.
        let sessions: Vec<_> = {
            let mut sessions = self.sessions.lock().expect("listing sessions can't fail");
            sessions.retain(|session| session.strong_count() > 0);
            sessions.iter().filter_map(Weak::upgrade).collect()
        };
        for session in sessions {
            session.refresh(at, &self.drives[at]);
        }
    }

    /// Answers one program until it hangs up or sends nonsense.
    fn serve(&self, mut pipe: File) -> io::Result<()> {
        let mut session = None;
        loop {
            let request = Request::receive(&mut pipe)?;
            // From now on nothing keeps the index current.
            if self.stopping() {
                return Ok(());
            }
            let session = match &session {
                Some(session) => session,
                // Windows only tells who it is after the first message.
                None => {
                    let new = Arc::new(Session::new(User::of_client(&pipe)?, self.drives.len()));
                    self.sessions.lock().expect("listing sessions can't fail").push(Arc::downgrade(&new));
                    session.insert(new)
                }
            };
            let reply = match request {
                Request::Search { text, limit, order } => session.search(&self.drives, &text, limit, order),
                Request::Status => session.status(&self.drives),
            };
            reply.send(&mut pipe)?;
        }
    }
}

impl Service {
    pub fn start(settings: Settings) -> io::Result<Self> {
        let Settings { pipe: name, data, drives, make_journal, log } = settings;
        private_folder(&data)?;
        if !read_any_rule()? {
            log("not an administrator, so folders closed to this account stay hidden from everyone");
        }
        let first = pipe::listen(&name, true).map_err(|error| match error.kind() {
            io::ErrorKind::PermissionDenied => {
                io::Error::new(error.kind(), "the service is already running, or another program has taken its name")
            }
            _ => error,
        })?;
        let shared = Arc::new(Shared {
            data,
            make_journal,
            drives: drives.iter().map(|(name, _)| Drive::new(name.clone())).collect(),
            sessions: Mutex::default(),
            log,
            stop: Mutex::new(false),
            stopped: Condvar::new(),
            places: Arc::default(),
        });
        let mut threads = Vec::new();
        for (at, (_, scan)) in drives.into_iter().enumerate() {
            let shared = shared.clone();
            threads.push(std::thread::spawn(move || shared.drives[at].run(&shared, at, scan)));
        }
        let (name, for_thread) = (name.clone(), (name, shared.clone()));
        threads.push(std::thread::spawn(move || accept(&for_thread.0, first, &for_thread.1)));
        Ok(Self { shared, pipe: name, threads })
    }

    /// Whether one of its threads broke down. It should be started again then.
    pub fn is_broken(&self) -> bool {
        self.threads.iter().any(JoinHandle::is_finished)
    }
}

impl Drop for Service {
    /// Saves the indexes and stops taking connections. Those that are
    /// open get a second to finish, and otherwise end with the program.
    fn drop(&mut self) {
        *self.shared.stop.lock().unwrap_or_else(|error| error.into_inner()) = true;
        self.shared.stopped.notify_all();
        // Wakes the thread that waits for a connection.
        let _ = client::open(&self.pipe);
        for thread in self.threads.drain(..) {
            if thread.join().is_err() {
                self.shared.log("a part of the service broke down");
            }
        }
        // Until the last connection ends, the name of the pipe stays taken.
        self.shared.places.wait_until_free(Duration::from_secs(1));
    }
}

fn accept(name: &str, mut pipe: File, shared: &Arc<Shared>) {
    loop {
        let result = pipe::wait(&pipe);
        if shared.stopping() {
            return;
        }
        // Always keep an end open, so that no other program can take the name.
        let next = loop {
            match pipe::listen(name, false) {
                Ok(next) => break next,
                Err(error) => {
                    shared.log(&format!("can't take more connections: {error}"));
                    if shared.wait(Duration::from_secs(1)) {
                        return;
                    }
                }
            }
        };
        let mut client = std::mem::replace(&mut pipe, next);
        // It can hang up before we get to it.
        if result.is_err() {
            continue;
        }
        let Ok(session) = pipe::session_of(&client) else { continue };
        let Some(place) = shared.places.take(session) else {
            // Fits in the pipe's buffer, so a client that doesn't read can't hold us up.
            let _ =
                Reply::Refused("too many programs of yours are searching at the same time".into()).send(&mut client);
            continue;
        };
        let shared = shared.clone();
        std::thread::spawn(move || {
            let _place = place;
            // An error means that the client is gone or talks nonsense. Either way this is the end.
            let _ = shared.serve(client);
        });
    }
}
