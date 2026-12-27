//! Which file systems there are and where they can be reached.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read, Seek};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use rustix::event::{PollFd, PollFlags, Timespec, poll};

/// File systems whose changes can be followed.
const SUPPORTED: [&str; 2] = ["btrfs", "ext4"];

/// Where desktops mount what can be unplugged. Being indexed would keep such a drive busy.
const PLUGGED_IN: [&str; 2] = ["/media", "/run/media"];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Mount {
    /// Such as `8:1`.
    device: String,
    /// Which part of the file system is there. `/` for all of it.
    part: PathBuf,
    at: PathBuf,
    kind: String,
    /// Such as `/dev/sda1`.
    source: String,
    /// The number and path of the subvolume, on Btrfs.
    subvolume: Option<(u64, PathBuf)>,
}

impl Mount {
    /// Whether all of a drive or subvolume is there, not just one of its folders.
    fn is_whole(&self) -> bool {
        self.part == self.subvolume.as_ref().map_or(Path::new("/"), |(_, path)| path)
    }

    /// The same for each mount of the same files.
    fn drive(&self) -> (&str, Option<u64>) {
        (&self.device, self.subvolume.as_ref().map(|(number, _)| *number))
    }
}

/// What is mounted at one place.
pub(crate) struct Place {
    /// The device, and the subvolume on Btrfs. Something else is mounted there once this differs.
    pub drive: (String, Option<u64>),
    pub source: String,
    /// The places inside it where others cover it.
    pub covered: Vec<PathBuf>,
    /// Other subvolumes of the same drive that are followed on their own.
    pub others: Vec<u64>,
}

fn parse(text: &[u8]) -> Vec<Mount> {
    // Spaces and the like are written as \040.
    let path = |text: &[u8]| {
        let mut bytes = Vec::new();
        let mut rest = text;
        while let Some((&first, after)) = rest.split_first() {
            let code = rest.get(1..4).filter(|_| first == b'\\');
            match code.and_then(|code| u8::from_str_radix(std::str::from_utf8(code).ok()?, 8).ok()) {
                Some(byte) => (bytes.push(byte), rest = &rest[4..]).1,
                None => (bytes.push(first), rest = after).1,
            }
        }
        PathBuf::from(OsString::from_vec(bytes))
    };
    let line = |line: &[u8]| {
        let mut words = line.split(|&byte| byte == b' ');
        let device = String::from_utf8(words.nth(2)?.to_vec()).ok()?;
        let (part, at) = (path(words.next()?), path(words.next()?));
        let mut words = words.skip_while(|word| *word != b"-").skip(1);
        let kind = String::from_utf8(words.next()?.to_vec()).ok()?;
        let source = path(words.next()?).into_os_string().into_string().ok()?;
        let mut subvolume = || {
            let options = words.next()?;
            // The path comes last, because it may hold commas.
            let after = |text: &[u8]| Some(options.windows(text.len()).position(|part| part == text)? + text.len());
            let (number, name) = (after(b",subvolid=")?, after(b",subvol=")?);
            let digits = options[number..].split(|&byte| byte == b',').next()?;
            Some((std::str::from_utf8(digits).ok()?.parse().ok()?, path(&options[name..])))
        };
        let subvolume = if kind == "btrfs" { Some(subvolume()?) } else { None };
        Some(Mount { device, part, at, kind, source, subvolume })
    };
    text.split(|&byte| byte == b'\n').filter_map(line).collect()
}

/// The system's list of mounts, which can tell when it has changed.
pub(crate) struct Mounts(File);

impl Mounts {
    pub fn open() -> io::Result<Self> {
        File::open("/proc/self/mountinfo").map(Self)
    }

    fn list(&self) -> io::Result<Vec<Mount>> {
        let mut text = Vec::new();
        (&self.0).rewind()?;
        (&self.0).read_to_end(&mut text)?;
        Ok(parse(&text))
    }

    pub fn have_changed(&self) -> io::Result<bool> {
        let mut file = [PollFd::new(&self.0, PollFlags::PRI)];
        poll(&mut file, Some(&Timespec { tv_sec: 0, tv_nsec: 0 }))?;
        Ok(file[0].revents().contains(PollFlags::PRI))
    }

    pub fn at(&self, path: &Path) -> io::Result<Option<Place>> {
        let mounts = self.list()?;
        // A later one covers those before it.
        let Some(mount) = mounts.iter().rfind(|mount| mount.at == path) else { return Ok(None) };
        let covered = mounts.iter().filter(|other| other.at != path && other.at.starts_with(path));
        let (device, subvolume) = mount.drive();
        let others = choose(&mounts).into_iter().map(Mount::drive);
        Ok(Some(Place {
            drive: (device.to_owned(), subvolume),
            source: mount.source.clone(),
            covered: covered.map(|other| other.at.clone()).collect(),
            others: others
                .filter(|other| other.0 == device && other.1 != subvolume)
                .filter_map(|other| other.1)
                .collect(),
        }))
    }
}

fn choose(mounts: &[Mount]) -> Vec<&Mount> {
    let mut found: Vec<&Mount> = Vec::new();
    for (i, mount) in mounts.iter().enumerate() {
        let is_covered =
            mounts[i + 1..].iter().any(|later| mount.at.starts_with(&later.at) && later.at != Path::new("/"));
        if !SUPPORTED.contains(&&*mount.kind)
            || !mount.is_whole()
            || is_covered
            || PLUGGED_IN.iter().any(|place| mount.at.starts_with(place))
        {
            continue;
        }
        // Each once, under its shortest name.
        match found.iter_mut().find(|other| other.drive() == mount.drive()) {
            Some(other) if other.at.as_os_str().len() > mount.at.as_os_str().len() => *other = mount,
            Some(_) => {}
            None => found.push(mount),
        }
    }
    found.sort_by(|a, b| a.at.cmp(&b.at));
    found
}

/// The built-in drives that can be followed, by where they are mounted.
pub fn followed_mounts() -> io::Result<Vec<PathBuf>> {
    Ok(choose(&Mounts::open()?.list()?).into_iter().map(|mount| mount.at.clone()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chooses_drives() {
        let text = br"22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
23 22 0:21 / /proc rw - proc proc rw
24 22 8:3 / /home rw shared:2 master:1 - ext4 /dev/sda3 rw
25 22 8:3 /me/project /srv/project rw - ext4 /dev/sda3 rw
26 22 8:3 / /srv rw - ext4 /dev/sda3 rw
27 22 8:17 / /media/me/USB\040stick rw - ext4 /dev/sdb1 rw
28 22 8:4 / /mnt/big\040one rw - ext4 /dev/sda4 rw
29 22 7:1 / /snap/x/1 ro - squashfs /dev/loop1 ro
30 22 8:5 / /hidden/inside rw - ext4 /dev/sda5 rw
31 22 0:40 / /hidden rw - tmpfs tmpfs rw
nonsense
";
        let mounts = parse(text);
        assert_eq!(mounts.len(), 10);
        let chosen = |mounts: &[Mount]| choose(mounts).iter().map(|mount| mount.at.clone()).collect::<Vec<_>>();
        assert_eq!(chosen(&mounts), ["/", "/mnt/big one", "/srv"].map(PathBuf::from));
        // With the same length, the first is kept.
        assert_eq!(chosen(&mounts[..4]), ["/", "/home"].map(PathBuf::from));

        // Each subvolume counts, but not a folder in one, also if the names are difficult.
        let text = br"22 1 0:30 /@ / rw shared:1 - btrfs /dev/sda2 rw,ssd,space_cache=v2,subvolid=256,subvol=/@
23 22 0:30 /@home /home rw - btrfs /dev/sda2 rw,subvolid=257,subvol=/@home
24 22 0:30 /@home/me /srv rw - btrfs /dev/sda2 rw,subvolid=257,subvol=/@home
25 22 0:30 / /mnt/top rw - btrfs /dev/sda2 rw,subvolid=5,subvol=/
26 22 0:30 /@/a,\040b /b rw - btrfs /dev/sda2 rw,subvolid=300,subvol=/@/a,\040b
27 22 0:30 /@home /mnt/home rw - btrfs /dev/sda2 rw,subvolid=257,subvol=/@home
28 22 0:31 / /odd rw - btrfs /dev/sdb1 rw
";
        let mounts = parse(text);
        assert_eq!(mounts.len(), 6);
        assert_eq!(chosen(&mounts), ["/", "/b", "/home", "/mnt/top"].map(PathBuf::from));
        assert_eq!(mounts[4].subvolume, Some((300, "/@/a, b".into())));
    }

    #[test]
    fn reads_the_real_list() {
        let mounts = Mounts::open().unwrap();
        let place = mounts.at(Path::new("/")).unwrap().unwrap();
        assert!(place.covered.contains(&"/proc".into()));
        assert!(mounts.at(Path::new("/proc/self")).unwrap().is_none());
    }
}
