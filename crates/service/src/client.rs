//! The app's end of the connection.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
use windows_sys::Win32::Storage::FileSystem::{READ_CONTROL, SECURITY_IDENTIFICATION, SYNCHRONIZE};

use crate::access::Rule;
use crate::protocol::{Reply, Request};

const READ_AND_WRITE: u32 = SYNCHRONIZE | READ_CONTROL | 0x183; // Data and attributes, both ways, and the owner.

/// Pipes on this computer. On another one, "administrators" would be other people.
const LOCAL: &str = r"\\.\pipe\";

/// Who may be running the service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunBy {
    /// Windows itself or an administrator. The only right choice for an app: any other program could
    /// have taken the service's name to read searches and make up results.
    Administrator,
    /// This account too, to try a service that was started without administrator rights.
    AlsoThisAccount,
}

pub struct Client(File);

impl Client {
    /// Connects, and makes sure that it is the real service before sending it anything.
    pub fn connect(pipe: &str, run_by: RunBy) -> io::Result<Self> {
        let refuse = |why| Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
        if !pipe.starts_with(LOCAL) {
            return refuse("the service must be on this computer");
        }
        let file = open(pipe)?;
        // Windows sets the owner when the pipe is made. Only administrators and Windows can make things
        // that belong to them, and our service lets nobody else add ends to its pipe.
        if !Rule::owner_of(&file)?.is_owned_by(run_by)? {
            return refuse("another program is answering in place of the search service");
        }
        Ok(Self(file))
    }

    pub fn ask(&mut self, request: &Request) -> io::Result<Reply> {
        let sent = request.send(&mut self.0);
        // If there are too many connections, the service says so and hangs up without reading.
        let reply = Reply::receive(&mut self.0);
        if reply.is_err() { sent.and(reply) } else { reply }
    }
}

/// Opens the pipe without knowing who is at the other end.
pub(crate) fn open(pipe: &str) -> io::Result<File> {
    let start = Instant::now();
    loop {
        // The service may find out who we are, but not act as us.
        let opened =
            OpenOptions::new().access_mode(READ_AND_WRITE).security_qos_flags(SECURITY_IDENTIFICATION).open(pipe);
        match opened {
            // Every end is taken for a moment.
            Err(error)
                if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && start.elapsed() < Duration::from_secs(2) =>
            {
                std::thread::sleep(Duration::from_millis(1));
            }
            opened => return opened,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;
    use crate::pipe;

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
