//! Starts everything and takes connections.

use std::io;
#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::access::{User, private_folder, read_any_rule};
use crate::drive::{Drive, HowToRead};
use crate::pipe::{self, Listener, Stream};
use crate::places::Places;
use crate::protocol::{Reply, Request};
use crate::session::Session;

pub struct Settings {
    /// Such as `\\.\pipe\ggbrowser` or `/run/ggbrowser/socket`.
    pub pipe: String,
    /// For the saved indexes. Made if it doesn't exist, and closed to other users.
    pub data: PathBuf,
    /// Such as `C:` or `/home`.
    pub drives: Vec<(String, HowToRead)>,
    /// How to give a drive a change journal if it has none. Without this, such a drive can't be indexed.
    #[cfg(windows)]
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
    #[cfg(windows)]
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
    fn serve(&self, mut pipe: Stream) -> io::Result<()> {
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
                Request::Space { place, limit } => session.space(&self.drives, &place, limit),
                Request::Twins { place, smallest, largest } => session.twins(&self.drives, &place, smallest, largest),
            };
            reply.send(&mut pipe)?;
        }
    }
}

impl Service {
    pub fn start(settings: Settings) -> io::Result<Self> {
        let Settings { pipe: name, data, drives, log, .. } = settings;
        #[cfg(windows)]
        let make_journal = settings.make_journal;
        private_folder(&data)?;
        if !read_any_rule()? {
            log("not an administrator, so folders closed to this account stay hidden from everyone");
        }
        let listener = Listener::new(&name)?;
        let shared = Arc::new(Shared {
            data,
            #[cfg(windows)]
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
        let for_thread = shared.clone();
        threads.push(std::thread::spawn(move || accept(listener, &for_thread)));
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
        let _ = pipe::open(&self.pipe);
        for thread in self.threads.drain(..) {
            if thread.join().is_err() {
                self.shared.log("a part of the service broke down");
            }
        }
        // Until the last connection ends, the name of the pipe stays taken.
        self.shared.places.wait_until_free(Duration::from_secs(1));
    }
}

fn accept(mut listener: Listener, shared: &Arc<Shared>) {
    loop {
        let client = listener.accept(|error| {
            shared.log(&format!("can't take more connections: {error}"));
            shared.wait(Duration::from_secs(1))
        });
        if shared.stopping() {
            return;
        }
        // It can hang up before we get to it.
        let Some(mut client) = client else { continue };
        let Ok(session) = pipe::person_of(&client) else { continue };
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
