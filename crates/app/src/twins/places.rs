//! What is known about where a file is: the kind of its drive, and whether the folder belongs to the system or a program.

use std::path::{Component, Path, PathBuf};

/// How a drive likes to be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    pub top: PathBuf,
    /// Without moving parts, so that several files can be read at the same time.
    pub is_fast: bool,
    pub is_removable: bool,
    /// Copies can share their space there.
    pub shares: bool,
    pub is_network: bool,
}

/// The name of a folder on the way to a file.
fn names(path: &Path) -> impl Iterator<Item = &str> {
    path.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name.to_str().unwrap_or("?")),
        _ => None,
    })
}

/// In a trash or an old state of the drive, or one of our own that only exists for a moment. Never compared.
pub fn is_ignored(path: &Path) -> bool {
    let mut before = "";
    for (at, name) in names(path).enumerate() {
        let is_ignored = if cfg!(windows) {
            at == 0
                && ["$Recycle.Bin", "System Volume Information", "Recovery"]
                    .iter()
                    .any(|one| one.eq_ignore_ascii_case(name))
        } else {
            name == ".snapshots" || name.starts_with(".Trash") || (name == "Trash" && before == "share")
        };
        if is_ignored || name.starts_with(".ggb-") {
            return true;
        }
        before = name;
    }
    false
}

/// Whether the system or a program may need the file exactly here.
#[cfg(windows)]
pub fn is_system(path: &Path) -> bool {
    const TOP: [&str; 6] =
        ["Windows", "Program Files", "Program Files (x86)", "ProgramData", "$WinREAgent", "WindowsApps"];
    const ANYWHERE: [&str; 2] = ["AppData", "steamapps"];
    static ELSEWHERE: std::sync::LazyLock<Vec<PathBuf>> = std::sync::LazyLock::new(|| {
        let names = ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"];
        names.iter().filter_map(std::env::var_os).map(PathBuf::from).filter(|path| path.is_absolute()).collect()
    });
    let is_in = |folder: &PathBuf| {
        let mut parts = path.components();
        folder
            .components()
            .all(|one| parts.next().is_some_and(|part| part.as_os_str().eq_ignore_ascii_case(one.as_os_str())))
    };
    // Files directly on the drive, such as the one for swapping, are left to the rights that they have.
    let is_named = names(path).enumerate().any(|(at, name)| {
        ANYWHERE.iter().any(|one| one.eq_ignore_ascii_case(name))
            || (at == 0 && TOP.iter().any(|one| one.eq_ignore_ascii_case(name)))
    });
    is_named || ELSEWHERE.iter().any(is_in)
}

#[cfg(not(windows))]
pub fn is_system(path: &Path) -> bool {
    // People's own files can be below these two.
    if path.starts_with("/run/media") || path.starts_with("/var/home") {
        return is_programs_own(path);
    }
    const TOP: [&str; 20] = [
        "bin", "boot", "dev", "etc", "gnu", "lib", "lib32", "lib64", "libx32", "nix", "opt", "proc", "root", "run",
        "sbin", "snap", "srv", "sys", "usr", "var",
    ];
    names(path).next().is_some_and(|first| TOP.contains(&first)) || is_programs_own(path)
}

/// Where programs keep their things in the user's folder.
#[cfg(not(windows))]
fn is_programs_own(path: &Path) -> bool {
    names(path).any(|name| [".cache", ".config", ".local", ".var", ".steam", "steamapps"].contains(&name))
}

/// The drives with files, the innermost first.
#[cfg(windows)]
pub fn drives() -> Vec<Drive> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    const REMOVABLE: u32 = 2;
    const FIXED: u32 = 3;
    const NETWORK: u32 = 4;

    let tops = crate::folder::top().into_iter().filter_map(|entry| entry.path);
    tops.map(|top| {
        let name: Vec<u16> = top.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the name ends with a zero.
        let kind = unsafe { GetDriveTypeW(name.as_ptr()) };
        Drive {
            is_fast: kind == FIXED && !has_moving_parts(&top).unwrap_or(true),
            is_removable: kind == REMOVABLE,
            shares: false,
            is_network: kind == NETWORK,
            top,
        }
    })
    .collect()
}

/// Asks the drive itself. Needs no rights, because nothing is read from it.
#[cfg(windows)]
fn has_moving_parts(top: &Path) -> Option<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_PROPERTY_QUERY,
        StorageDeviceSeekPenaltyProperty,
    };

    let name = format!(r"\\.\{}", top.to_str()?.trim_end_matches('\\'));
    let drive = std::fs::OpenOptions::new().access_mode(0).share_mode(7).open(name).ok()?;
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceSeekPenaltyProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let mut answer = DEVICE_SEEK_PENALTY_DESCRIPTOR::default();
    let mut length = 0;
    // SAFETY: the drive is open, and both sizes are those of the structs.
    let done = unsafe {
        DeviceIoControl(
            drive.as_raw_handle(),
            IOCTL_STORAGE_QUERY_PROPERTY,
            (&raw const query).cast(),
            size_of_val(&query) as u32,
            (&raw mut answer).cast(),
            size_of_val(&answer) as u32,
            &mut length,
            std::ptr::null_mut(),
        )
    };
    (done != 0 && length as usize >= size_of_val(&answer)).then_some(answer.IncursSeekPenalty)
}

#[cfg(not(windows))]
pub fn drives() -> Vec<Drive> {
    let text = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let mut drives: Vec<_> = text.lines().filter_map(drive_of).collect();
    // Later ones are on top of earlier ones at the same place.
    drives.reverse();
    drives.sort_by_key(|drive| std::cmp::Reverse(drive.top.components().count()));
    drives
}

/// From a line such as `36 35 8:1 / /home rw,noatime shared:1 - ext4 /dev/sda1 rw`.
#[cfg(not(windows))]
fn drive_of(line: &str) -> Option<Drive> {
    use std::os::unix::ffi::OsStringExt;

    let (first, second) = line.split_once(" - ")?;
    let mut last = second.split(' ');
    let (kind, source) = (last.next()?, last.next()?);
    // Blanks and such are written as \040.
    let written = first.split(' ').nth(4)?.as_bytes();
    let (mut name, mut at) = (Vec::new(), 0);
    while at < written.len() {
        let code = written.get(at + 1..at + 4).filter(|_| written[at] == b'\\');
        let code = code.and_then(|code| u8::from_str_radix(std::str::from_utf8(code).ok()?, 8).ok());
        name.push(code.unwrap_or(written[at]));
        at += if code.is_some() { 4 } else { 1 };
    }
    // Encrypted and joined drives have a link there.
    let device = std::fs::canonicalize(source)
        .ok()
        .and_then(|device| std::fs::canonicalize(Path::new("/sys/class/block").join(device.file_name()?)).ok());
    // A part of a drive is in the folder of the whole one.
    let says = |file: &str| {
        let device = device.as_ref()?;
        let text = [device.as_path(), device.parent()?].iter().find_map(|at| std::fs::read(at.join(file)).ok())?;
        Some(text.first() == Some(&b'1'))
    };
    const NETWORK: [&str; 9] = ["9p", "afs", "ceph", "cifs", "fuse.sshfs", "fuse.rclone", "nfs", "nfs4", "smb3"];
    Some(Drive {
        top: std::ffi::OsString::from_vec(name).into(),
        is_fast: says("queue/rotational") == Some(false),
        is_removable: says("removable") == Some(true),
        shares: matches!(kind, "btrfs" | "xfs" | "bcachefs"),
        is_network: NETWORK.contains(&kind),
    })
}

/// The one that a file is on.
pub fn drive<'a>(drives: &'a [Drive], path: &Path) -> Option<&'a Drive> {
    drives.iter().find(|drive| path.starts_with(&drive.top))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_of_the_system_and_programs() {
        let system: &[&str] = if cfg!(windows) {
            &[
                r"C:\Windows\a",
                r"c:\program files (x86)\a\b",
                r"D:\Program Files\a",
                r"C:\Users\me\appdata\Local\a",
                r"E:\Games\SteamApps\common\a",
            ]
        } else {
            &[
                "/usr/lib/a",
                "/var/lib/a",
                "/home/me/.cache/a",
                "/home/me/.local/share/a",
                "/run/a",
                "/var/home/me/.var/a",
            ]
        };
        let own: &[&str] = if cfg!(windows) {
            &[r"C:\Users\me\Windows\a", r"D:\Windows old\a", r"D:\a", r"C:\Users\me\Program Files\a"]
        } else {
            &["/home/me/usr/a", "/mnt/var/a", "/run/media/me/stick/a", "/var/home/me/a", "/a", "/users/a"]
        };
        for path in system {
            assert!(is_system(Path::new(path)) && !is_ignored(Path::new(path)), "{path}");
        }
        for path in own {
            assert!(!is_system(Path::new(path)) && !is_ignored(Path::new(path)), "{path}");
        }
        let ignored: &[&str] = if cfg!(windows) {
            &[r"D:\$RECYCLE.BIN\a", r"D:\a\.ggb-1.hold"]
        } else {
            &["/home/me/.local/share/Trash/files/a", "/mnt/a/.Trash-1000/files/a", "/.snapshots/1/a", "/a/.ggb-1.new"]
        };
        assert!(ignored.iter().all(|path| is_ignored(Path::new(path))));
    }

    #[test]
    fn each_file_has_a_drive() {
        let drives = drives();
        let here = std::env::temp_dir();
        assert!(drive(&drives, &here).is_some(), "{drives:?}");
    }

    #[cfg(not(windows))]
    #[test]
    fn mounted_drives() {
        let drive = drive_of(r"36 35 0:27 /@ /my\040disk rw,noatime shared:1 - btrfs /dev/none rw,subvol=/@").unwrap();
        assert_eq!((drive.top.to_str(), drive.shares, drive.is_fast), (Some("/my disk"), true, false));
        assert!(drive_of("36 35 0:27 / /a rw - nfs4 host:/a rw").unwrap().is_network);
        assert!(drive_of("nonsense").is_none());
    }
}
