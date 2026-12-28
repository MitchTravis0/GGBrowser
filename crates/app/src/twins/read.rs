//! Reads a file to compare it, and makes sure that it didn't change meanwhile.

use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::actions::{Content, Identity, Problem, content, system};

pub type Print = [u8; 32];

/// From the beginning, the middle and the end.
const PIECE: usize = 16 * 1024;
/// Files up to this are read whole at once.
pub const SMALL: u64 = 4 * PIECE as u64;
const STEP: usize = 1 << 20;

/// A file as it was when it was read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub who: Identity,
    pub content: Content,
    /// How many names it has.
    pub names: u64,
}

pub enum Trouble {
    /// On this PC there is only its name.
    Cloud,
    /// It isn't what the list said any more.
    Changed,
    Unreadable(Problem),
    Stopped,
}

impl From<io::Error> for Trouble {
    fn from(error: io::Error) -> Self {
        match error.into() {
            Problem::Gone => Self::Changed,
            problem => Self::Unreadable(problem),
        }
    }
}

/// For reading. Never waits, never follows a link at the end of the path, and never gets anything from the internet.
#[cfg(windows)]
pub fn open(path: &Path) -> Result<File, Trouble> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_GENERIC_READ, FILE_READ_ATTRIBUTES};

    // Asking first, because opening some of them for reading already gets them.
    let first = system::open(path, FILE_READ_ATTRIBUTES)?.metadata()?;
    if first.file_attributes() & system::NOT_HERE != 0 {
        return Err(Trouble::Cloud);
    }
    if !first.is_file() {
        return Err(Trouble::Changed);
    }
    let file = system::open(path, FILE_GENERIC_READ)?;
    if file.metadata()?.file_attributes() & system::NOT_HERE != 0 { Err(Trouble::Cloud) } else { Ok(file) }
}

#[cfg(not(windows))]
pub fn open(path: &Path) -> Result<File, Trouble> {
    use rustix::fs::{Mode, OFlags};

    // A pipe with a file's name would wait forever.
    let how = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    // Without changing the date of the last visit, which only the owner may ask for.
    let file = rustix::fs::open(path, how | OFlags::NOATIME, Mode::empty())
        .or_else(|_| rustix::fs::open(path, how, Mode::empty()));
    match file {
        Ok(file) => Ok(file.into()),
        Err(rustix::io::Errno::LOOP) => Err(Trouble::Changed),
        Err(error) => Err(io::Error::from(error).into()),
    }
}

#[cfg(windows)]
fn state_of(file: &File, data: &Metadata) -> io::Result<State> {
    Ok(State { who: system::identity(file, data), content: content(data), names: system::links(file)?.into() })
}

#[cfg(not(windows))]
fn state_of(_: &File, data: &Metadata) -> io::Result<State> {
    use std::os::unix::fs::MetadataExt;
    Ok(State { who: system::identity(data), content: content(data), names: data.nlink() })
}

pub fn state(file: &File) -> Result<State, Trouble> {
    let data = file.metadata()?;
    if data.is_file() { Ok(state_of(file, &data)?) } else { Err(Trouble::Changed) }
}

/// The start, the middle and the end. For a small file everything.
pub fn sample(file: &mut File, size: u64) -> Result<Print, Trouble> {
    let mut sum = Sha256::new();
    if size <= SMALL {
        return whole(file, size, &mut |_| true);
    }
    let mut piece = vec![0; PIECE];
    for at in [0, size / 2, size - PIECE as u64] {
        file.seek(SeekFrom::Start(at))?;
        exactly(file, &mut piece)?;
        sum.update(&piece);
    }
    Ok(sum.finalize().into())
}

fn exactly(file: &mut File, piece: &mut [u8]) -> Result<(), Trouble> {
    file.read_exact(piece).map_err(|error| match error.kind() {
        io::ErrorKind::UnexpectedEof => Trouble::Changed,
        _ => error.into(),
    })
}

/// Everything. `go_on` gets how many bytes were just read, and can stop it.
pub fn whole(file: &mut File, size: u64, go_on: &mut dyn FnMut(usize) -> bool) -> Result<Print, Trouble> {
    file.seek(SeekFrom::Start(0))?;
    let mut sum = Sha256::new();
    let mut piece = vec![0; STEP.min(usize::try_from(size).unwrap_or(STEP))];
    let mut left = size;
    while left > 0 {
        let now = piece.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        exactly(file, &mut piece[..now])?;
        sum.update(&piece[..now]);
        left -= now as u64;
        if !go_on(now) {
            return Err(Trouble::Stopped);
        }
    }
    // One that grew is another one.
    if file.read(&mut [0])? == 0 { Ok(sum.finalize().into()) } else { Err(Trouble::Changed) }
}
