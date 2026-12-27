//! The connection between the service and programs on this computer: a socket in a folder of root's.

use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};

use rustix::net::sockopt::socket_peercred;

use crate::access::public_folder;
use crate::client::RunBy;

pub type Stream = UnixStream;

pub struct Listener {
    socket: UnixListener,
    path: PathBuf,
}

impl Listener {
    pub fn new(name: &str) -> io::Result<Self> {
        let path = PathBuf::from(name);
        if let Some(folder) = path.parent() {
            public_folder(folder)?;
        }
        let taken = |_| io::Error::new(io::ErrorKind::PermissionDenied, "the service is already running");
        if UnixStream::connect(&path).is_ok() {
            return Err(taken(()));
        }
        // Left behind by one that was killed.
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let socket = UnixListener::bind(&path)?;
        // Who asks is checked for each connection.
        fs::set_permissions(&path, Permissions::from_mode(0o666))?;
        Ok(Self { socket, path })
    }

    /// Waits for the next client. `None` if it hung up at once, or after an error.
    pub fn accept(&mut self, mut wait_after: impl FnMut(io::Error) -> bool) -> Option<UnixStream> {
        match self.socket.accept() {
            Ok((stream, _)) => Some(stream),
            Err(error) => {
                wait_after(error);
                None
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// The account of a client. Linux notes it when the client connects.
pub fn person_of(stream: &UnixStream) -> io::Result<u32> {
    Ok(socket_peercred(stream)?.uid.as_raw())
}

/// Connects, and makes sure that it is the real service before anything is sent to it.
pub fn connect(name: &str, run_by: RunBy) -> io::Result<UnixStream> {
    let stream = open(name)?;
    let by = socket_peercred(&stream)?.uid;
    if by.is_root() || run_by == RunBy::AlsoThisAccount && by == rustix::process::geteuid() {
        return Ok(stream);
    }
    let why = "another program is answering in place of the search service";
    Err(io::Error::new(io::ErrorKind::PermissionDenied, why))
}

/// Opens it without knowing who is at the other end.
pub(crate) fn open(name: &str) -> io::Result<UnixStream> {
    UnixStream::connect(Path::new(name)).map_err(|error| match error.kind() {
        // Left behind by one that was killed.
        io::ErrorKind::ConnectionRefused => io::ErrorKind::NotFound.into(),
        _ => error,
    })
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;

    #[test]
    fn a_fake_service_learns_nothing() {
        // As root, this account is the right one.
        if rustix::process::geteuid().is_root() {
            return;
        }
        let folder = std::env::temp_dir().join(format!("ggb-fake-{}", std::process::id()));
        let name = folder.join("socket").to_str().unwrap().to_owned();
        assert_eq!(connect(&name, RunBy::Administrator).unwrap_err().kind(), io::ErrorKind::NotFound);
        let mut fake = Listener::new(&name).unwrap();
        assert!(Listener::new(&name).is_err());
        let _ = fake.accept(|_| true);
        let listener = std::thread::spawn(move || {
            let mut got = Vec::new();
            fake.accept(|_| true).unwrap().read_to_end(&mut got).unwrap();
            got
        });
        let error = connect(&name, RunBy::Administrator).unwrap_err();
        assert!(error.to_string().contains("in place of"), "{error}");
        assert_eq!(listener.join().unwrap(), b"");
        fs::remove_dir(folder).unwrap();
    }
}
