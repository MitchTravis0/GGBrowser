//! What Linux reports about a whole file system: which names in which folders something happened to.
#![allow(unsafe_code)]

use std::collections::HashMap;
use std::ffi::CStr;
use std::io;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use rustix::event::{PollFd, PollFlags, poll};

use crate::subvolume::{Subvolumes, number, subvolume};

/// Changes to a file itself are reported when it is written to, and again when it is closed, because
/// writing through mapped memory isn't reported.
const EVENTS: u64 = libc::FAN_CREATE
    | libc::FAN_DELETE
    | libc::FAN_MOVED_FROM
    | libc::FAN_MOVED_TO
    | libc::FAN_MODIFY
    | libc::FAN_CLOSE_WRITE
    | libc::FAN_ATTRIB
    | libc::FAN_ONDIR;

/// Reading the changes this often is enough, and lets the kernel put equal ones together.
const PAUSE: Duration = Duration::from_millis(100);

/// More different names than this between two looks, and scanning again is better.
const MOST_NAMES: usize = 1_000_000;

/// How the kernel names a folder, for as long as it exists. A later folder with the same number has another.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Handle {
    kind: i32,
    bytes: Vec<u8>,
}

impl Handle {
    /// Of what has this name in a folder, or of the folder itself if the name is empty.
    pub fn at(folder: &OwnedFd, name: &CStr) -> io::Result<Self> {
        // Handles have at most 128 bytes. Before them are their length and kind.
        const ROOM: u32 = 128;
        let mut handle = [0u32; 2 + ROOM as usize / 4];
        handle[0] = ROOM;
        let (mut mount, empty) = (0, if name.is_empty() { libc::AT_EMPTY_PATH } else { 0 });
        // SAFETY: the name ends in zero, and the handle has the room that its first number says.
        let result = unsafe {
            libc::name_to_handle_at(folder.as_raw_fd(), name.as_ptr(), handle.as_mut_ptr().cast(), &mut mount, empty)
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        let bytes = handle[2..].iter().flat_map(|part| part.to_ne_bytes()).take(handle[0] as usize).collect();
        // Some versions of Linux put flags for themselves above the kind.
        Ok(Self { kind: (handle[1] & 0xffff) as i32, bytes })
    }

    /// Our number for it, from the way that ext4 and Btrfs write handles. `None` for others.
    pub fn number(&self) -> Option<u64> {
        let part = |at| self.bytes.get(at..at + 8)?.try_into().ok().map(u64::from_ne_bytes);
        match (self.kind, self.bytes.len()) {
            // The inode and its generation, 4 bytes each.
            (1, 8) => number(0, u32::from_ne_bytes(*self.bytes.first_chunk()?).into()),
            // The inode and the subvolume, 8 bytes each, and the generation. Perhaps then the folder above.
            (0x4d..=0x4f, 20..) => number(part(8)?, part(0)?),
            _ => None,
        }
    }

    /// Opens the folder. An error with `ESTALE` means that it is gone.
    pub fn open(&self, mount: &OwnedFd) -> io::Result<OwnedFd> {
        // The kernel's `file_handle` is two numbers and then the bytes. It needs their alignment.
        let mut handle = vec![0u32; 2 + self.bytes.len().div_ceil(4)];
        handle[0] = self.bytes.len() as u32;
        handle[1] = self.kind as u32;
        for (part, bytes) in handle[2..].iter_mut().zip(self.bytes.chunks(4)) {
            let mut all = [0; 4];
            all[..bytes.len()].copy_from_slice(bytes);
            *part = u32::from_ne_bytes(all);
        }
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOATIME;
        // SAFETY: the handle is as long as its first number says, and the file is owned once.
        unsafe {
            let file = libc::open_by_handle_at(mount.as_raw_fd(), handle.as_mut_ptr().cast(), flags);
            if file < 0 { Err(io::Error::last_os_error()) } else { Ok(OwnedFd::from_raw_fd(file)) }
        }
    }
}

/// Names in one folder, and whether something was moved there. A name of `.` is the folder itself.
pub(crate) type Names = HashMap<Vec<u8>, bool>;

#[derive(Default)]
pub(crate) struct Pending {
    pub folders: HashMap<Handle, Names>,
    count: usize,
    /// Changes were lost, so only a scan helps.
    pub lost: bool,
}

impl Pending {
    pub fn add(&mut self, folder: Handle, name: &[u8], moved: bool) {
        if self.lost {
            return;
        }
        let names = self.folders.entry(folder).or_default();
        match names.get_mut(name) {
            Some(before) => *before |= moved,
            None => {
                names.insert(name.to_vec(), moved);
                self.count += 1;
            }
        }
        if self.count > MOST_NAMES {
            self.lose();
        }
    }

    fn lose(&mut self) {
        *self = Self { lost: true, ..Self::default() };
    }

    /// Adds what the kernel wrote about these subvolumes. `None` if it makes no sense.
    fn read(&mut self, mut bytes: &[u8], subvolumes: &HashMap<u64, bool>) -> Option<()> {
        // Laid out like `fanotify_event_metadata`, `fanotify_event_info_fid` and `file_handle`.
        fn part<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
            bytes.get(at..at + N)?.try_into().ok()
        }
        while !bytes.is_empty() {
            let (event, rest) = bytes.split_at_checked(u32::from_ne_bytes(part(bytes, 0)?) as usize)?;
            bytes = rest;
            let mask = u64::from_ne_bytes(part(event, 8)?);
            let mut infos = event.get(u16::from_ne_bytes(part(event, 6)?) as usize..)?;
            if event[4] != libc::FANOTIFY_METADATA_VERSION {
                return None;
            }
            if mask & libc::FAN_Q_OVERFLOW != 0 {
                self.lose();
                continue;
            }
            while !infos.is_empty() {
                let (info, rest) = infos.split_at_checked(u16::from_ne_bytes(part(infos, 2)?) as usize)?;
                infos = rest;
                let kind = *info.first()?;
                if kind != libc::FAN_EVENT_INFO_TYPE_DFID_NAME {
                    continue;
                }
                let length = u32::from_ne_bytes(part(info, 12)?) as usize;
                let handle =
                    Handle { kind: i32::from_ne_bytes(part(info, 16)?), bytes: info.get(20..20 + length)?.to_vec() };
                let name = CStr::from_bytes_until_nul(info.get(20 + length..)?).ok()?;
                if handle.number().is_some_and(|number| subvolumes.get(&subvolume(number)) != Some(&true)) {
                    continue;
                }
                self.add(handle, name.to_bytes(), mask & libc::FAN_MOVED_TO != 0);
            }
        }
        Some(())
    }
}

/// Collects changes on its own thread from the moment it is made.
pub(crate) struct Watch {
    events: Arc<OwnedFd>,
    pending: Arc<Mutex<Pending>>,
    subvolumes: Subvolumes,
    /// Closing it ends the thread.
    stop: Option<OwnedFd>,
    thread: Option<JoinHandle<io::Result<()>>>,
}

fn lock(pending: &Mutex<Pending>) -> MutexGuard<'_, Pending> {
    pending.lock().expect("noting a change can't fail")
}

impl Watch {
    /// Watches the file system with this top folder, but only collects what happens in these subvolumes. Only
    /// root may.
    pub fn start(top: &OwnedFd, subvolumes: Subvolumes) -> io::Result<Self> {
        let flags = libc::FAN_CLASS_NOTIF
            | libc::FAN_REPORT_DFID_NAME
            | libc::FAN_UNLIMITED_QUEUE
            | libc::FAN_NONBLOCK
            | libc::FAN_CLOEXEC;
        // SAFETY: takes only numbers, and the file is owned once.
        let events = unsafe {
            let file = libc::fanotify_init(flags, libc::O_RDONLY as u32);
            if file < 0 {
                return Err(io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(file)
        };
        let how = libc::FAN_MARK_ADD | libc::FAN_MARK_FILESYSTEM;
        // SAFETY: both files are open, and the path ends in zero.
        if unsafe { libc::fanotify_mark(events.as_raw_fd(), how, EVENTS, top.as_raw_fd(), c".".as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let (stopped, stop) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)?;
        let (events, pending) = (Arc::new(events), Arc::<Mutex<Pending>>::default());
        let for_thread = (events.clone(), pending.clone(), subvolumes.clone());
        let thread = std::thread::spawn(move || collect(&for_thread.0, &stopped, &for_thread.1, &for_thread.2));
        Ok(Self { events, pending, subvolumes, stop: Some(stop), thread: Some(thread) })
    }

    /// Everything that happened before this call and wasn't taken yet.
    pub fn take(&self) -> io::Result<Pending> {
        if self.thread.as_ref().is_some_and(JoinHandle::is_finished) {
            return Err(io::Error::other("Linux stopped reporting changes"));
        }
        // The thread may not have read the latest yet.
        let mut pending = lock(&self.pending);
        drain(&self.events, &mut pending, &self.subvolumes, &mut vec![0; BUFFER])?;
        Ok(std::mem::take(&mut pending))
    }

    /// For those that couldn't be looked at now.
    pub fn put_back(&self, folder: Handle, names: Names) {
        let mut pending = lock(&self.pending);
        for (name, moved) in names {
            pending.add(folder.clone(), &name, moved);
        }
    }

    pub fn lose(&self) {
        lock(&self.pending).lose();
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Room for many events at a time.
const BUFFER: usize = 256 * 1024;

/// Whoever reads must already hold what it is read into. Otherwise another could look between the two.
fn drain(events: &OwnedFd, pending: &mut Pending, subvolumes: &Subvolumes, buffer: &mut [u8]) -> io::Result<()> {
    loop {
        match rustix::io::read(events.as_fd(), &mut *buffer) {
            Ok(0) | Err(rustix::io::Errno::AGAIN) => return Ok(()),
            Err(rustix::io::Errno::INTR) => {}
            Err(error) => return Err(error.into()),
            Ok(length) => {
                if pending.read(&buffer[..length], &subvolumes.known()).is_none() {
                    pending.lose();
                }
            }
        }
    }
}

fn collect(events: &OwnedFd, stopped: &OwnedFd, pending: &Mutex<Pending>, subvolumes: &Subvolumes) -> io::Result<()> {
    let mut buffer = vec![0; BUFFER];
    loop {
        let mut files = [PollFd::new(events, PollFlags::IN), PollFd::new(stopped, PollFlags::IN)];
        match poll(&mut files, None) {
            Err(rustix::io::Errno::INTR) => continue,
            result => result?,
        };
        drain(events, &mut lock(pending), subvolumes, &mut buffer)?;
        // Waits here instead of above, so that a busy drive doesn't keep waking us.
        let pause = PAUSE.try_into().expect("a short time fits");
        match poll(&mut [PollFd::new(stopped, PollFlags::IN)], Some(&pause)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => {}
            _ => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(mask: u64, handle: &[u8], name: &[u8]) -> Vec<u8> {
        let mut info = vec![libc::FAN_EVENT_INFO_TYPE_DFID_NAME, 0, 0, 0];
        info.extend([0; 8]);
        info.extend((handle.len() as u32).to_ne_bytes());
        info.extend(1i32.to_ne_bytes());
        info.extend(handle);
        info.extend(name);
        info.push(0);
        info.resize(info.len().next_multiple_of(4), 0);
        let length = info.len() as u16;
        info[2..4].copy_from_slice(&length.to_ne_bytes());
        let mut all = (24 + u32::from(length)).to_ne_bytes().to_vec();
        all.extend([libc::FANOTIFY_METADATA_VERSION, 0]);
        all.extend(24u16.to_ne_bytes());
        all.extend(mask.to_ne_bytes());
        all.extend([0; 8]);
        all.extend(info);
        all
    }

    #[test]
    fn numbers_of_btrfs() {
        let mut bytes = 261u64.to_ne_bytes().to_vec();
        bytes.extend(300u64.to_ne_bytes());
        bytes.extend([1, 0, 0, 0]);
        let handle = Handle { kind: 0x4d, bytes };
        assert_eq!(handle.number(), number(300, 261));
        // What happens in a subvolume that doesn't belong to the drive isn't collected.
        let count = |known: &[(u64, bool)]| {
            let mut pending = Pending::default();
            let mut event = event(libc::FAN_CREATE, &handle.bytes, b"name");
            event[24 + 16..24 + 20].copy_from_slice(&handle.kind.to_ne_bytes());
            pending.read(&event, &known.iter().copied().collect()).unwrap();
            pending.count
        };
        assert_eq!([count(&[]), count(&[(300, false)]), count(&[(300, true)])], [0, 0, 1]);
    }

    #[test]
    fn reads_events() {
        let subvolumes = &HashMap::from([(0, true)]);
        let mut bytes = event(libc::FAN_CREATE, &[5, 0, 0, 0, 9, 9, 9, 9], b"a name");
        bytes.extend(event(libc::FAN_MOVED_TO, &[5, 0, 0, 0, 9, 9, 9, 9], b"a name"));
        bytes.extend(event(libc::FAN_ATTRIB, &[6, 0, 0, 0, 9, 9, 9, 9], b"."));
        let mut pending = Pending::default();
        pending.read(&bytes, subvolumes).unwrap();
        assert_eq!((pending.count, pending.folders.len(), pending.lost), (2, 2, false));
        let folder = pending.folders.iter().find(|(handle, _)| handle.number() == Some(5)).unwrap();
        assert!(folder.1[&b"a name"[..]]);
        // Damaged ones must not crash it, wherever they end or whatever they say.
        for end in 1..bytes.len() {
            let _ = Pending::default().read(&bytes[..end], subvolumes);
        }
        for at in 0..bytes.len() {
            for new in [0, 1, 2, 0x7f, 0xff] {
                let mut bytes = bytes.clone();
                bytes[at] = new;
                let _ = Pending::default().read(&bytes, subvolumes);
            }
        }
        let overflow = event(libc::FAN_Q_OVERFLOW, &[], b"");
        pending.read(&overflow, subvolumes).unwrap();
        assert!(pending.lost && pending.folders.is_empty());
    }

    #[test]
    fn has_a_limit() {
        let mut pending = Pending::default();
        let handle = Handle { kind: 1, bytes: vec![0; 8] };
        for i in 0..=MOST_NAMES {
            pending.add(handle.clone(), &i.to_le_bytes(), false);
        }
        assert!(pending.lost && pending.folders.is_empty());
    }
}
