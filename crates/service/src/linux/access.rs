//! Who is asking, and which folders they may list.

use std::fs::{self, Permissions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::Path;

pub use ggb_platform::Rule;

const LIST: u16 = 4;
const PASS: u16 = 1;

/// An account with its groups.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub account: u32,
    pub groups: Vec<u32>,
}

impl User {
    /// Whoever opened the other end. Linux notes it at that moment.
    pub(crate) fn of_client(stream: &UnixStream) -> io::Result<Self> {
        let peer = rustix::net::sockopt::socket_peercred(stream)?;
        let mut groups = groups_of(stream)?;
        groups.push(peer.gid.as_raw());
        Ok(Self { account: peer.uid.as_raw(), groups })
    }

    /// Whether this user can find what is in a folder by listing it, and get to it.
    pub fn can_list(&self, rule: &Rule) -> io::Result<bool> {
        Ok(self.account == 0 || self.may(rule, LIST) && self.may(rule, PASS))
    }

    /// Goes by the same steps as Linux: the first that fits decides, except that one of several groups is enough.
    fn may(&self, rule: &Rule, right: u16) -> bool {
        let has = |bits: u16| bits & right != 0;
        let in_group = |group: u32| self.groups.contains(&group);
        // Linux doesn't even look at a list whose mask, which is in the group bits, is empty.
        if rule.list.is_empty() || rule.mode & 0o070 == 0 {
            return has(if rule.owner == self.account {
                rule.mode >> 6
            } else if in_group(rule.group) {
                rule.mode >> 3
            } else {
                rule.mode
            });
        }
        // A version, then 8 bytes for each entry: its kind, rights and whom it is for.
        let Some((&[2, 0, 0, 0], entries)) = rule.list.split_first_chunk::<4>() else { return false };
        if entries.len() % 8 != 0 {
            return false;
        }
        let entries = entries.chunks(8).map(|entry| {
            let half = |at: usize| u16::from_le_bytes([entry[at], entry[at + 1]]);
            (half(0), half(2), u32::from_le_bytes([entry[4], entry[5], entry[6], entry[7]]))
        });
        const OWNER: u16 = 1;
        const ACCOUNT: u16 = 2;
        const OWNING_GROUP: u16 = 4;
        const GROUP: u16 = 8;
        const MOST: u16 = 16;
        const OTHERS: u16 = 32;
        let first = |wanted: u16| entries.clone().find(|(kind, ..)| *kind == wanted).map(|(_, rights, _)| rights);
        // Limits everyone but the owner and the others.
        let most = first(MOST).unwrap_or(0o7);
        if rule.owner == self.account {
            return first(OWNER).is_some_and(has);
        }
        if let Some((_, rights, _)) = entries.clone().find(|&(kind, _, whom)| kind == ACCOUNT && whom == self.account) {
            return has(rights & most);
        }
        let mut groups = entries
            .clone()
            .filter(|&(kind, _, whom)| kind == OWNING_GROUP && in_group(rule.group) || kind == GROUP && in_group(whom))
            .peekable();
        if groups.peek().is_some() {
            return groups.any(|(_, rights, _)| has(rights & most));
        }
        first(OTHERS).is_some_and(has)
    }
}

fn groups_of(stream: &UnixStream) -> io::Result<Vec<u32>> {
    let mut groups = vec![0u32; 64];
    loop {
        let mut size = size_of_val(&groups[..]) as libc::socklen_t;
        // SAFETY: the size is that of the buffer, and Linux writes numbers of 4 bytes.
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERGROUPS,
                groups.as_mut_ptr().cast(),
                &mut size,
            )
        };
        let count = size as usize / 4;
        if result == 0 {
            groups.truncate(count);
            return Ok(groups);
        }
        let error = io::Error::last_os_error();
        // Then the size says how much is needed.
        if error.raw_os_error() != Some(libc::ERANGE) || count <= groups.len() {
            return Err(error);
        }
        groups.resize(count, 0);
    }
}

pub fn read_any_rule() -> io::Result<bool> {
    if rustix::process::geteuid().is_root() {
        return Ok(true);
    }
    Err(io::Error::new(io::ErrorKind::PermissionDenied, "the search service must be started by root"))
}

/// Makes a folder that other users can't open, or checks one that exists.
pub fn private_folder(path: &Path) -> io::Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    let data = fs::symlink_metadata(path)?;
    let is_ours = data.is_dir() && data.uid() == rustix::process::geteuid().as_raw();
    if !is_ours || data.mode() & 0o077 != 0 || !Rule::of(&fs::File::open(path)?.into())?.list.is_empty() {
        let why = "other users may be able to open the data folder";
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, why));
    }
    Ok(())
}

/// Makes a folder that everyone may look into but only we may change, or checks one that exists.
pub(crate) fn public_folder(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => fs::set_permissions(path, Permissions::from_mode(0o755))?,
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
        Err(_) => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(owner: u32, group: u32, mode: u16, list: &[(u16, u16, u32)]) -> Rule {
        let mut bytes = Vec::new();
        if !list.is_empty() {
            bytes.extend([2, 0, 0, 0]);
        }
        for (kind, rights, whom) in list {
            bytes.extend(kind.to_le_bytes());
            bytes.extend(rights.to_le_bytes());
            bytes.extend(whom.to_le_bytes());
        }
        Rule { owner, group, mode, list: bytes }
    }

    fn can(account: u32, groups: &[u32], rule: &Rule) -> bool {
        User { account, groups: groups.to_vec() }.can_list(rule).unwrap()
    }

    #[test]
    fn plain_modes() {
        assert!(can(10, &[], &rule(10, 5, 0o700, &[])));
        assert!(!can(11, &[5], &rule(10, 5, 0o700, &[])));
        assert!(can(11, &[4, 5], &rule(10, 5, 0o750, &[])));
        assert!(!can(11, &[4], &rule(10, 5, 0o750, &[])));
        // The first that fits decides, even if others may more.
        assert!(!can(10, &[5], &rule(10, 5, 0o077, &[])));
        assert!(!can(11, &[5], &rule(10, 5, 0o707, &[])));
        // Names can be listed without getting to the files, or the other way round.
        assert!(!can(11, &[], &rule(10, 5, 0o774, &[])));
        assert!(!can(11, &[], &rule(10, 5, 0o771, &[])));
        assert!(can(0, &[], &rule(10, 5, 0, &[])));
    }

    #[test]
    fn access_lists() {
        let list = |entries| rule(10, 5, 0o770, entries);
        let all = [(1, 7, 0), (2, 5, 20), (2, 0, 21), (4, 0, 0), (8, 5, 30), (8, 0, 31), (16, 7, 0), (32, 0, 0)];
        let all = list(&all);
        for (account, groups, may) in [
            (10, &[][..], true),
            (20, &[], true),
            (21, &[30], false),
            (22, &[5], false),
            (22, &[5, 30], true),
            (22, &[31, 30], true),
            (22, &[31], false),
            (22, &[], false),
        ] {
            assert_eq!(can(account, groups, &all), may, "{account} {groups:?}");
        }
        // The mask limits all but the owner and the others.
        let masked = list(&[(1, 7, 0), (2, 7, 20), (4, 7, 0), (16, 4, 0), (32, 5, 0)]);
        assert!(can(10, &[], &masked) && !can(20, &[], &masked) && !can(22, &[5], &masked) && can(22, &[], &masked));
        // With an empty one, Linux ignores the list, so even someone it shuts out counts as one of the others.
        let ignored = Rule { mode: 0o705, ..list(&[(1, 7, 0), (2, 0, 20), (4, 7, 0), (16, 0, 0), (32, 5, 0)]) };
        assert!(can(20, &[], &ignored) && !can(20, &[5], &ignored));
        // What makes no sense stays closed.
        for bytes in [&b"\x02\0\0\0\x01"[..], b"\x01\0\0\0", b"\x02", b"\x02\0\0\0"] {
            assert!(!can(10, &[], &Rule { list: bytes.to_vec(), ..rule(10, 5, 0o777, &[]) }), "{bytes:?}");
        }
    }
}
