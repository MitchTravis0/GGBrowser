//! What is in the folders of a list, added up. Only the index knows that fast enough.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ggb_core::Index;
use ggb_service::client::Client;
use ggb_service::protocol::{MOST_SHARES, Reply, Request};

use crate::folder::path_of;
use crate::search::{RUN_BY, Source, until_refresh};

/// Bytes in each folder, by its name. Those that aren't known are missing.
pub(crate) type Sizes = HashMap<OsString, u64>;

/// Files that the index has, but not the list. Their number is a guess.
const EXTRA: usize = 64;
/// After this it asks again, if there was no answer.
pub(crate) const RETRY: Duration = Duration::from_secs(10);

/// Each question goes through the whole index, and hardly anyone watches these numbers.
pub(crate) fn until_next(took: Duration) -> Duration {
    until_refresh(took).max(Duration::from_secs(5))
}

pub(crate) enum Adder {
    File(PathBuf, Box<Option<Index>>),
    /// With its own connection, so that a search never waits for this.
    Service(String, Option<Client>),
}

impl Adder {
    pub fn new(source: Source) -> Self {
        match source {
            Source::File(file) => Self::File(file, Box::default()),
            Source::Service(pipe) => Self::Service(pipe, None),
        }
    }

    /// Leaves its place at the service to others, because each user only gets a few.
    pub fn rest(&mut self) {
        if let Self::Service(_, client) = self {
            *client = None;
        }
    }

    /// The folders in this one, which has about `count` files and folders. If it has very many, only the largest.
    pub fn add_up(&mut self, place: &Path, count: usize) -> io::Result<Sizes> {
        // The service only knows the real path, but on Linux many lead through links.
        let real = if cfg!(windows) { place.to_owned() } else { std::fs::canonicalize(place)? };
        let place = real.into_os_string().into_encoded_bytes();
        // Half of an answer is for what is directly in the folder.
        let limit = ((count + EXTRA) * 2).min(MOST_SHARES as usize);
        match self {
            Self::File(file, index) => {
                let index = match &mut **index {
                    Some(index) => index,
                    empty => empty.insert(Index::load(file).map_err(io::Error::other)?),
                };
                let Some(at) = index.folder_at(&place, std::path::MAIN_SEPARATOR as u8) else {
                    return Ok(Sizes::new());
                };
                let found = index.space(at, None, |_| None, limit / 2, limit);
                let folders = found.iter().filter(|one| one.parent == Some(0) && index.is_dir(one.id) && one.files > 0);
                Ok(folders.map(|one| (path_of(index.name(one.id)).into(), one.size)).collect())
            }
            Self::Service(pipe, client) => {
                let request = Request::Space { place, limit: limit as u32 };
                let old = client.take().and_then(|mut client| Some((client.ask(&request).ok()?, client)));
                let (reply, used) = match old {
                    Some(answered) => answered,
                    // Also if the service was started again since the last question.
                    None => {
                        let mut new = Client::connect(pipe, RUN_BY)?;
                        (new.ask(&request)?, new)
                    }
                };
                let Reply::Space(shares) = reply else { return Err(io::ErrorKind::InvalidData.into()) };
                *client = Some(used);
                // One without files may only look empty, because this account can't open it.
                let folders = shares.iter().filter(|one| one.parent == Some(0) && one.is_dir && one.files > 0);
                Ok(folders.map(|one| (path_of(&one.name).into(), one.size)).collect())
            }
        }
    }
}
