//! The app's end of the connection.

use std::io;

use crate::pipe;
use crate::protocol::{Reply, Request};

/// Who may be running the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunBy {
    /// Windows itself, an administrator, or root. The only right choice for an app: any other program could
    /// have taken the service's name to read searches and make up results.
    Administrator,
    /// This account too, to try a service that was started without administrator rights.
    AlsoThisAccount,
}

pub struct Client(pipe::Stream);

impl Client {
    /// Connects, and makes sure that it is the real service before sending it anything.
    pub fn connect(name: &str, run_by: RunBy) -> io::Result<Self> {
        pipe::connect(name, run_by).map(Self)
    }

    pub fn ask(&mut self, request: &Request) -> io::Result<Reply> {
        let sent = request.send(&mut self.0);
        // If there are too many connections, the service says so and hangs up without reading.
        let reply = Reply::receive(&mut self.0);
        if reply.is_err() { sent.and(reply) } else { reply }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::io::Read;

    use super::*;
    use crate::access::Rule;
    use crate::pipe::{self, LOCAL};

    #[test]
    fn a_fake_service_learns_nothing() {
        let name = format!("{LOCAL}ggbrowser-fake-{}", std::process::id());
        let mut fake = pipe::listen(&name, true).unwrap();
        let listener = std::thread::spawn(move || {
            // The client may have left already. What it sent could still be read.
            let _ = pipe::wait(&fake);
            let mut got = Vec::new();
            let _ = fake.read_to_end(&mut got);
            got
        });
        let error = Client::connect(&name, RunBy::Administrator).err().expect("the fake was trusted");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("in place of"), "{error}");
        assert_eq!(listener.join().unwrap(), b"");
    }

    #[test]
    fn trusts_what_windows_runs() {
        // Always there and open to everyone. Nothing is sent to it.
        Client::connect(r"\\.\pipe\lsass", RunBy::Administrator).unwrap();
        assert!(Client::connect(r"\\localhost\pipe\lsass", RunBy::Administrator).is_err());
    }

    #[test]
    fn only_some_owners_count() {
        for (owner, administrator) in [
            ("O:SY", true),
            ("O:BA", true),
            ("O:BU", false),
            ("O:WD", false),
            ("O:LS", false),
            ("O:NS", false),
            ("O:S-1-5-21-1-2-3-1001", false),
            ("D:(A;;GA;;;WD)", false),
        ] {
            let rule = Rule::parse(owner).unwrap();
            assert_eq!(rule.is_owned_by(RunBy::Administrator).unwrap(), administrator, "{owner}");
            // None of these is this account.
            assert_eq!(rule.is_owned_by(RunBy::AlsoThisAccount).unwrap(), administrator, "{owner}");
        }
    }
}
