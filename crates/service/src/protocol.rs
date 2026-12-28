//! What the app and the service say to each other.
//!
//! The app sends a request and waits for its reply. Each message is its length as 4 bytes, then its
//! body. All numbers are little-endian. Neither side trusts the lengths and counts it gets.

use std::io::{self, Read, Write};

use ggb_core::Order;

/// The first byte of a request. Goes up with every change that older programs can't read.
const VERSION: u8 = 2;
const LONGEST_REQUEST: usize = 16 * 1024;
/// Replies stop adding items at this size, so that nobody can make the service use much memory.
pub const FULL_REPLY: usize = 4 << 20;
/// One path can't be longer than about 100 KB, so this is always enough for a full reply.
const LONGEST_REPLY: usize = FULL_REPLY + (1 << 20);
/// Most results that one search returns.
pub const MOST_RESULTS: u32 = 10_000;
/// Most files and folders in an answer about space.
pub const MOST_SHARES: u32 = 10_000;

const SEARCH: u8 = 1;
const STATUS: u8 = 2;
const SPACE: u8 = 3;
const TWINS: u8 = 4;
const REFUSED: u8 = 0;

/// Stands for the folder of something that isn't in one.
const NO_FOLDER: u32 = u32::MAX;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// At most `MOST_RESULTS` are returned, whatever the limit.
    Search {
        text: String,
        limit: u32,
        order: Order,
    },
    Status,
    /// What takes the most space in a folder, or on each drive if there is no path. At most `MOST_SHARES` are
    /// returned, whatever the limit.
    Space {
        place: Vec<u8>,
        limit: u32,
    },
    /// Files in a folder and below, or on all drives if there is no path, of which another has the same size. The
    /// largest first. Services before 0.4.0 don't know this and hang up.
    Twins {
        place: Vec<u8>,
        smallest: u64,
        /// Leaves out larger ones, which an earlier answer had.
        largest: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// Can be shown to the user.
    Refused(String),
    Results(Results),
    Status(Vec<Drive>),
    /// Each comes after the folder it is in. Empty if there is no such folder that this user may see.
    Space(Vec<Share>),
    Twins(Twins),
}

/// A file or folder, with everything in it that this user may see.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    /// The place of its folder in the list. The folder that was asked for has none, and neither do drives.
    pub parent: Option<u32>,
    /// See `Item::path`. For the first folder and for drives, the whole path.
    pub name: Vec<u8>,
    pub size: u64,
    /// Bytes on the drive.
    pub used: u64,
    pub files: u64,
    /// Seconds since 1970.
    pub modified: i64,
    pub is_dir: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Results {
    /// All matches that this user may see, including those not in `items`.
    pub total: u64,
    /// Drives left out because they are not ready.
    pub missing_drives: u8,
    /// In the order that was asked for.
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Twins {
    /// Files of the same size are next to each other, and all in the same answer. Names of one file (hard links) are
    /// all there.
    pub items: Vec<Item>,
    /// The `largest` for the next question, or 0 if this was all.
    pub next: u64,
    /// Files that had no place in any answer, because too many have the same size.
    pub left_out: u64,
    /// Drives left out because they are not ready.
    pub missing_drives: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// UTF-8, but Windows names can also hold unpaired surrogates (WTF-8).
    pub path: Vec<u8>,
    /// 0 for folders.
    pub size: u64,
    /// Seconds since 1970.
    pub modified: i64,
    pub is_dir: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    /// Such as `C:`.
    pub name: String,
    pub state: DriveState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveState {
    Starting = 0,
    Ready = 1,
    /// It tries again by itself.
    Failed = 2,
}

fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "the message makes no sense")
}

fn send(out: &mut impl Write, mut message: Vec<u8>) -> io::Result<()> {
    let length = u32::try_from(message.len() - 4).map_err(|_| damaged())?;
    message[..4].copy_from_slice(&length.to_le_bytes());
    // In one piece, because each write is a trip through the system.
    out.write_all(&message)
}

fn receive(input: &mut impl Read, longest: usize) -> io::Result<Vec<u8>> {
    let mut length = [0; 4];
    input.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > longest {
        return Err(damaged());
    }
    // Takes memory only as the bytes come in.
    let mut body = Vec::new();
    input.take(length as u64).read_to_end(&mut body)?;
    if body.len() < length { Err(io::ErrorKind::UnexpectedEof.into()) } else { Ok(body) }
}

fn add_item(message: &mut Vec<u8>, item: &Item) {
    message.push(item.is_dir.into());
    message.extend(item.size.to_le_bytes());
    message.extend(item.modified.to_le_bytes());
    message.extend((item.path.len() as u32).to_le_bytes());
    message.extend(&item.path);
}

/// Reads values off the front of a message.
struct Parts<'a>(&'a [u8]);

impl<'a> Parts<'a> {
    fn bytes(&mut self, count: usize) -> io::Result<&'a [u8]> {
        let (bytes, rest) = self.0.split_at_checked(count).ok_or_else(damaged)?;
        self.0 = rest;
        Ok(bytes)
    }

    fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        Ok(self.bytes(N)?.try_into().expect("this many bytes were asked for"))
    }

    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn item(&mut self) -> io::Result<Item> {
        let is_dir = self.u8()? != 0;
        let size = self.u64()?;
        let modified = self.u64()? as i64;
        let length = self.u32()? as usize;
        Ok(Item { path: self.bytes(length)?.to_vec(), size, modified, is_dir })
    }

    fn rest_as_text(&mut self) -> io::Result<String> {
        let text = std::str::from_utf8(self.0).map_err(|_| damaged())?;
        self.0 = &[];
        Ok(text.to_owned())
    }

    fn end(self) -> io::Result<()> {
        if self.0.is_empty() { Ok(()) } else { Err(damaged()) }
    }
}

impl Request {
    pub fn send(&self, out: &mut impl Write) -> io::Result<()> {
        let mut message = vec![0, 0, 0, 0, VERSION];
        match self {
            Self::Search { text, limit, order } => {
                message.push(SEARCH);
                message.push(Order::ALL.iter().position(|one| one == order).unwrap_or(0) as u8);
                message.extend(limit.to_le_bytes());
                message.extend(text.as_bytes());
            }
            Self::Status => message.push(STATUS),
            Self::Space { place, limit } => {
                message.push(SPACE);
                message.extend(limit.to_le_bytes());
                message.extend(place);
            }
            Self::Twins { place, smallest, largest } => {
                message.push(TWINS);
                message.extend(smallest.to_le_bytes());
                message.extend(largest.to_le_bytes());
                message.extend(place);
            }
        }
        send(out, message)
    }

    pub fn receive(input: &mut impl Read) -> io::Result<Self> {
        let body = receive(input, LONGEST_REQUEST)?;
        let mut parts = Parts(&body);
        if parts.u8()? != VERSION {
            return Err(damaged());
        }
        let request = match parts.u8()? {
            SEARCH => {
                let order = *Order::ALL.get(usize::from(parts.u8()?)).ok_or_else(damaged)?;
                Self::Search { order, limit: parts.u32()?, text: parts.rest_as_text()? }
            }
            STATUS => Self::Status,
            SPACE => Self::Space { limit: parts.u32()?, place: std::mem::take(&mut parts.0).to_vec() },
            TWINS => Self::Twins {
                smallest: parts.u64()?,
                largest: parts.u64()?,
                place: std::mem::take(&mut parts.0).to_vec(),
            },
            _ => return Err(damaged()),
        };
        parts.end()?;
        Ok(request)
    }
}

impl Reply {
    pub fn send(&self, out: &mut impl Write) -> io::Result<()> {
        let mut message = vec![0; 4];
        match self {
            Self::Refused(why) => {
                message.push(REFUSED);
                message.extend(why.as_bytes());
            }
            Self::Results(results) => {
                message.push(SEARCH);
                message.extend(results.total.to_le_bytes());
                message.push(results.missing_drives);
                message.extend((results.items.len() as u32).to_le_bytes());
                results.items.iter().for_each(|item| add_item(&mut message, item));
            }
            Self::Status(drives) => {
                message.push(STATUS);
                for drive in drives {
                    message.extend([drive.state as u8, drive.name.len() as u8]);
                    message.extend(drive.name.as_bytes());
                }
            }
            Self::Space(shares) => {
                message.push(SPACE);
                for share in shares {
                    message.push(share.is_dir.into());
                    message.extend(share.parent.unwrap_or(NO_FOLDER).to_le_bytes());
                    for number in [share.size, share.used, share.files, share.modified as u64] {
                        message.extend(number.to_le_bytes());
                    }
                    message.extend((share.name.len() as u32).to_le_bytes());
                    message.extend(&share.name);
                }
            }
            Self::Twins(twins) => {
                message.push(TWINS);
                message.extend(twins.next.to_le_bytes());
                message.extend(twins.left_out.to_le_bytes());
                message.push(twins.missing_drives);
                twins.items.iter().for_each(|item| add_item(&mut message, item));
            }
        }
        send(out, message)
    }

    pub fn receive(input: &mut impl Read) -> io::Result<Self> {
        let body = receive(input, LONGEST_REPLY)?;
        let mut parts = Parts(&body);
        let reply = match parts.u8()? {
            REFUSED => Self::Refused(parts.rest_as_text()?),
            SEARCH => {
                let mut results = Results { total: parts.u64()?, missing_drives: parts.u8()?, items: Vec::new() };
                for _ in 0..parts.u32()? {
                    results.items.push(parts.item()?);
                }
                Self::Results(results)
            }
            STATUS => {
                let mut drives = Vec::new();
                while !parts.0.is_empty() {
                    let state = match parts.u8()? {
                        0 => DriveState::Starting,
                        1 => DriveState::Ready,
                        2 => DriveState::Failed,
                        _ => return Err(damaged()),
                    };
                    let length = parts.u8()?.into();
                    let name = std::str::from_utf8(parts.bytes(length)?).map_err(|_| damaged())?.to_owned();
                    drives.push(Drive { name, state });
                }
                Self::Status(drives)
            }
            SPACE => {
                let mut shares = Vec::<Share>::new();
                while !parts.0.is_empty() {
                    let is_dir = parts.u8()? != 0;
                    let parent = Some(parts.u32()?).filter(|&parent| parent != NO_FOLDER);
                    if parent.is_some_and(|parent| !shares.get(parent as usize).is_some_and(|folder| folder.is_dir)) {
                        return Err(damaged());
                    }
                    let (size, used, files, modified) = (parts.u64()?, parts.u64()?, parts.u64()?, parts.u64()? as i64);
                    let length = parts.u32()? as usize;
                    let name = parts.bytes(length)?.to_vec();
                    shares.push(Share { parent, name, size, used, files, modified, is_dir });
                }
                Self::Space(shares)
            }
            TWINS => {
                let mut twins = Twins {
                    next: parts.u64()?,
                    left_out: parts.u64()?,
                    missing_drives: parts.u8()?,
                    items: Vec::new(),
                };
                while !parts.0.is_empty() {
                    twins.items.push(parts.item()?);
                }
                Self::Twins(twins)
            }
            _ => return Err(damaged()),
        };
        parts.end()?;
        Ok(reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requests() -> Vec<Request> {
        let search = |order| Request::Search { text: "größe ext:txt".into(), limit: 7, order };
        Order::ALL
            .into_iter()
            .map(search)
            .chain([
                Request::Status,
                Request::Space { place: b"C:\\a".to_vec(), limit: 9 },
                Request::Twins { place: b"C:\\a".to_vec(), smallest: 1 << 20, largest: u64::MAX },
            ])
            .collect()
    }

    fn replies() -> Vec<Reply> {
        let share = |parent, is_dir| Share {
            parent,
            name: b"C:".to_vec(),
            size: 1 << 40,
            used: 3,
            files: 2,
            modified: -5,
            is_dir,
        };
        let item = |path: &[u8]| Item { path: path.to_vec(), size: 1 << 40, modified: -5, is_dir: true };
        vec![
            Reply::Refused("no".into()),
            Reply::Results(Results { total: 9, missing_drives: 1, items: vec![item(b"C:\\a"), item(b"\xED\xA0\x80")] }),
            Reply::Status(vec![Drive { name: "C:".into(), state: DriveState::Failed }]),
            Reply::Space(vec![share(None, true), share(Some(0), true), share(Some(1), false)]),
            Reply::Twins(Twins {
                items: vec![item(b"C:\\a"), item(b"C:\\b")],
                next: 7,
                left_out: 3,
                missing_drives: 1,
            }),
        ]
    }

    #[test]
    fn round_trips() {
        for request in requests() {
            let mut bytes = Vec::new();
            request.send(&mut bytes).unwrap();
            assert_eq!(Request::receive(&mut &bytes[..]).unwrap(), request);
        }
        for reply in replies() {
            let mut bytes = Vec::new();
            reply.send(&mut bytes).unwrap();
            assert_eq!(Reply::receive(&mut &bytes[..]).unwrap(), reply);
        }
    }

    /// Any answer is fine, but no panic and no large allocation.
    #[test]
    fn damaged_messages_are_safe() {
        let mut messages = Vec::new();
        for request in requests() {
            messages.push(Vec::new());
            request.send(messages.last_mut().unwrap()).unwrap();
        }
        for reply in replies() {
            messages.push(Vec::new());
            reply.send(messages.last_mut().unwrap()).unwrap();
        }
        for good in messages {
            for length in 0..good.len() {
                assert!(
                    Request::receive(&mut &good[..length]).is_err() && Reply::receive(&mut &good[..length]).is_err()
                );
            }
            for at in 0..good.len() {
                for value in 0..=255 {
                    let mut bad = good.clone();
                    bad[at] = value;
                    let _ = (Request::receive(&mut &bad[..]), Reply::receive(&mut &bad[..]));
                }
            }
        }
        assert!(Request::receive(&mut &[255; 64][..]).is_err());
    }
}
