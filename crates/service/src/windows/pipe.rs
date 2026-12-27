//! The connection between the service and programs on this computer: a named pipe.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::ptr::null_mut;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX, READ_CONTROL, SECURITY_IDENTIFICATION, SYNCHRONIZE,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientSessionId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

use crate::access::Rule;
use crate::client::RunBy;

pub type Stream = File;

const READ_AND_WRITE: u32 = SYNCHRONIZE | READ_CONTROL | 0x183; // Data and attributes, both ways, and the owner.

/// Pipes on this computer. On another one, "administrators" would be other people.
pub(crate) const LOCAL: &str = r"\\.\pipe\";

/// Nothing over the network. People signed in at this computer may talk to the service, but not (4) make
/// more ends of the pipe, because then they could answer in its place. With no trust label given, Windows
/// keeps sandboxed programs out.
const WHO_MAY_CONNECT: &str = "D:P(D;;GA;;;NU)(A;;0x12019b;;;IU)(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)";

/// Takes connections one after another.
pub struct Listener {
    name: String,
    /// Always there, so that no other program can take the name.
    next: File,
}

impl Listener {
    pub fn new(name: &str) -> io::Result<Self> {
        let next = listen(name, true).map_err(|error| match error.kind() {
            io::ErrorKind::PermissionDenied => {
                io::Error::new(error.kind(), "the service is already running, or another program has taken its name")
            }
            _ => error,
        })?;
        Ok(Self { name: name.to_owned(), next })
    }

    /// Waits for the next client. `None` if it hung up at once, or if `wait` gave up after an error.
    pub fn accept(&mut self, mut wait_after: impl FnMut(io::Error) -> bool) -> Option<File> {
        let result = wait(&self.next);
        let next = loop {
            match listen(&self.name, false) {
                Ok(next) => break next,
                Err(error) => {
                    if wait_after(error) {
                        return None;
                    }
                }
            }
        };
        let client = std::mem::replace(&mut self.next, next);
        result.is_ok().then_some(client)
    }
}

/// Makes one more end for a client to connect to.
///
/// With `first` it fails if the pipe exists, so that another program can't have taken the name before.
pub(crate) fn listen(name: &str, first: bool) -> io::Result<File> {
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let rule = Rule::parse(WHO_MAY_CONNECT)?;
    let open = PIPE_ACCESS_DUPLEX | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
    let mode = PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS;
    let size = 64 * 1024;
    // SAFETY: the name ends in zero, the attributes point into `rule`, which outlives the call, and
    // the handle is owned once it is known to be valid.
    unsafe {
        let handle =
            CreateNamedPipeW(name.as_ptr(), open, mode, PIPE_UNLIMITED_INSTANCES, size, size, 0, &rule.attributes());
        if handle == INVALID_HANDLE_VALUE { Err(io::Error::last_os_error()) } else { Ok(File::from_raw_handle(handle)) }
    }
}

/// The Windows session that a client is in. Windows notes it when the client connects.
pub fn person_of(pipe: &File) -> io::Result<u32> {
    let mut session = 0;
    // SAFETY: the pipe is open, and `session` is a live local.
    if unsafe { GetNamedPipeClientSessionId(pipe.as_raw_handle(), &mut session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(session)
}

/// Connects, and makes sure that it is the real service before anything is sent to it.
pub fn connect(name: &str, run_by: RunBy) -> io::Result<File> {
    let refuse = |why| Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
    if !name.starts_with(LOCAL) {
        return refuse("the service must be on this computer");
    }
    let file = open(name)?;
    // Windows sets the owner when the pipe is made. Only administrators and Windows can make things
    // that belong to them, and our service lets nobody else add ends to its pipe.
    if !Rule::owner_of(&file)?.is_owned_by(run_by)? {
        return refuse("another program is answering in place of the search service");
    }
    Ok(file)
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

/// Waits until a client is there.
pub(crate) fn wait(pipe: &File) -> io::Result<()> {
    // SAFETY: the pipe is open and wasn't made for overlapped use.
    if unsafe { ConnectNamedPipe(pipe.as_raw_handle(), null_mut()) } != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // It was faster than us.
    if error.raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) { Ok(()) } else { Err(error) }
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;

    use super::*;

    #[test]
    fn knows_the_session_before_the_client_says_anything() {
        let name = format!(r"\\.\pipe\ggbrowser-session-{}", std::process::id());
        let pipe = listen(&name, true).unwrap();
        let _client = open(&name).unwrap();
        wait(&pipe).unwrap();
        let mut session = 0;
        // SAFETY: `session` is a live local.
        assert_ne!(unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }, 0);
        assert_eq!(person_of(&pipe).unwrap(), session);
        // Services are in session 0, so nobody who runs this test is.
        assert_ne!(session, 0);
    }
}
