//! Asks a real service as different accounts. Needs root, so `scripts/linux-tests.sh` runs it.
#![cfg(target_os = "linux")]

use std::collections::BTreeSet;
use std::ffi::CString;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ggb_core::Order;
use ggb_service::client::{Client, RunBy};
use ggb_service::protocol::{DriveState, Reply, Request, Results};
use ggb_service::{Service, Settings};

const PEOPLE: [(u32, &[u32]); 5] =
    [(0, &[0]), (1001, &[2001]), (1002, &[2002, 2001]), (1003, &[2003]), (65534, &[65534])];

/// Does something as another account, on a thread that never becomes root again.
fn as_person<T: Send>((account, groups): (u32, &[u32]), work: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        let thread = scope.spawn(|| {
            // SAFETY: only numbers and a live list. Unlike the functions of the C library, these calls change only
            // this thread.
            unsafe {
                assert_eq!(libc::syscall(libc::SYS_setgroups, groups.len(), groups.as_ptr()), 0);
                assert_eq!(libc::syscall(libc::SYS_setresgid, groups[0], groups[0], groups[0]), 0);
                assert_eq!(libc::syscall(libc::SYS_setresuid, account, account, account), 0);
            }
            work()
        });
        thread.join().unwrap()
    })
}

struct Test {
    drive: PathBuf,
    /// Everything happens in here.
    top: PathBuf,
    socket: String,
    data: PathBuf,
}

impl Test {
    fn new(name: &str) -> Self {
        let drive = PathBuf::from(std::env::var_os("GGB_LINUX_DRIVE").expect("run scripts/linux-tests.sh"));
        let top = drive.join(name);
        fs::create_dir(&top).unwrap();
        // Not on the drive, so that saving isn't a change.
        let folder = std::env::temp_dir().join(format!("ggb-service-{}-{name}", std::process::id()));
        fs::create_dir(&folder).unwrap();
        let socket = folder.join("run/socket").to_str().unwrap().to_owned();
        Self { drive, top, socket, data: folder.join("data") }
    }

    fn service(&self) -> Service {
        Service::start(Settings {
            pipe: self.socket.clone(),
            data: self.data.clone(),
            drives: vec![(self.drive.to_str().unwrap().into(), ())],
            log: Box::new(|line| println!("  service: {line}")),
        })
        .unwrap()
    }

    fn ask(&self, text: &str) -> io::Result<Results> {
        let request = Request::Search { text: text.into(), limit: 10_000, order: Order::default() };
        match Client::connect(&self.socket, RunBy::Administrator)?.ask(&request)? {
            Reply::Results(results) => Ok(results),
            other => panic!("{other:?}"),
        }
    }

    fn wait_until_ready(&self) {
        let start = Instant::now();
        loop {
            let mut client = Client::connect(&self.socket, RunBy::Administrator).unwrap();
            let Reply::Status(drives) = client.ask(&Request::Status).unwrap() else { panic!("no status") };
            if drives[0].state == DriveState::Ready {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// What this account finds by opening one folder after another.
    fn browsed(&self) -> BTreeSet<PathBuf> {
        let mut found = BTreeSet::new();
        let mut folders = vec![self.top.clone()];
        while let Some(folder) = folders.pop() {
            let Ok(entries) = fs::read_dir(&folder) else { continue };
            // Seeing names but not getting to anything counts as closed.
            if fs::metadata(folder.join(".")).is_err() {
                continue;
            }
            for entry in entries {
                let entry = entry.unwrap();
                found.insert(entry.path());
                if entry.file_type().unwrap().is_dir() {
                    folders.push(entry.path());
                }
            }
        }
        found
    }

    fn searched(&self) -> BTreeSet<PathBuf> {
        let results = self.ask(&format!("under:\"{}\"", self.top.display())).unwrap();
        assert_eq!(results.total, results.items.len() as u64);
        assert_eq!(results.missing_drives, 0);
        results.items.into_iter().map(|item| PathBuf::from(std::ffi::OsStr::from_bytes(&item.path))).collect()
    }

    /// Files that this account can get to, and how much of the drive they take.
    fn counted(&self, found: &BTreeSet<PathBuf>) -> (u64, u64) {
        let mut seen = std::collections::HashSet::new();
        let files = found.iter().filter_map(|path| fs::symlink_metadata(path).ok()).filter(|data| !data.is_dir());
        files.fold((0, 0), |sum, data| {
            let is_new = seen.insert((data.dev(), data.ino()));
            (sum.0 + 1, sum.1 + if is_new { data.blocks() * 512 } else { 0 })
        })
    }

    fn added_up(&self) -> (u64, u64) {
        let place = self.top.as_os_str().as_bytes().to_vec();
        let request = Request::Space { place, limit: u32::MAX };
        match Client::connect(&self.socket, RunBy::Administrator).unwrap().ask(&request).unwrap() {
            Reply::Space(shares) => {
                let used = shares.iter().filter(|share| !share.is_dir).map(|share| share.used).sum();
                (shares.first().map_or(0, |top| top.files), used)
            }
            other => panic!("{other:?}"),
        }
    }

    /// Compares both for everyone, giving the service a moment to notice changes.
    fn compare(&self, what: &str) {
        let start = Instant::now();
        let mut counts = Vec::new();
        for person in PEOPLE {
            counts.push(loop {
                let (real, ours) = as_person(person, || (self.browsed(), self.searched()));
                let (counted, added) = as_person(person, || (self.counted(&real), self.added_up()));
                if real == ours && counted == added {
                    break real.len();
                }
                if start.elapsed() > Duration::from_secs(4) {
                    println!("files and bytes: {counted:?}, added up {added:?}");
                    println!("hidden: {:#?}", real.difference(&ours).take(5).collect::<Vec<_>>());
                    println!("leaked: {:#?}", ours.difference(&real).take(5).collect::<Vec<_>>());
                    panic!("{what}: {person:?} finds {} instead of {}", ours.len(), real.len());
                }
                std::thread::sleep(Duration::from_millis(100));
            });
        }
        println!("{what}: {counts:?} names after {:?}", start.elapsed());
    }
}

impl Drop for Test {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(self.data.parent().unwrap());
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, below: usize) -> usize {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as usize % below
    }

    fn rights(&mut self) -> u32 {
        [7, 7, 5, 5, 5, 0, 1, 4][self.below(8)]
    }

    /// Gives a folder a random owner, group, mode and maybe an access list.
    fn close(&mut self, folder: &Path) {
        let accounts = [0, 1001, 1002, 1003];
        chown(folder, Some(accounts[self.below(4)]), Some([0, 2001, 2002][self.below(3)])).unwrap();
        let mode = self.rights() << 6 | self.rights() << 3 | self.rights();
        fs::set_permissions(folder, Permissions::from_mode(mode)).unwrap();
        let name = CString::new(folder.as_os_str().as_bytes()).unwrap();
        if self.below(3) == 0 {
            let mut list = 2u32.to_le_bytes().to_vec();
            let mut add = |kind: u16, rights: u32, whom: u32| {
                list.extend(kind.to_le_bytes());
                list.extend((rights as u16).to_le_bytes());
                list.extend(whom.to_le_bytes());
            };
            add(1, self.rights(), u32::MAX);
            for account in [1001, 1002, 1003] {
                if self.below(2) == 0 {
                    add(2, self.rights(), account);
                }
            }
            add(4, self.rights(), u32::MAX);
            for group in [2001, 2002, 2003] {
                if self.below(2) == 0 {
                    add(8, self.rights(), group);
                }
            }
            add(16, self.rights(), u32::MAX);
            add(32, self.rights(), u32::MAX);
            // SAFETY: both names end in zero, and the length is that of the list.
            let result = unsafe {
                libc::setxattr(name.as_ptr(), c"system.posix_acl_access".as_ptr(), list.as_ptr().cast(), list.len(), 0)
            };
            assert_eq!(result, 0, "{}", io::Error::last_os_error());
        } else {
            // SAFETY: both names end in zero.
            unsafe { libc::removexattr(name.as_ptr(), c"system.posix_acl_access".as_ptr()) };
        }
    }
}

#[test]
#[ignore = "needs root and a drive made for it"]
fn everyone_finds_what_they_can_browse() {
    let test = Test::new("people");
    fs::set_permissions(&test.top, Permissions::from_mode(0o755)).unwrap();
    let mut random = Random(std::env::var("GGB_SEED").map_or(1, |seed| seed.parse().unwrap()));
    let mut folders = vec![test.top.clone()];
    for i in 0..400 {
        // Mostly near the top, where more people get to.
        let parent = folders[random.below(folders.len().min(60))].clone();
        let folder = parent.join(format!("folder {i}"));
        if i % 7 == 0 && std::env::var("GGB_KIND").is_ok_and(|kind| kind == "btrfs") {
            let made = std::process::Command::new("btrfs").args(["-q", "subvolume", "create"]).arg(&folder).status();
            assert!(made.unwrap().success());
        } else {
            fs::create_dir(&folder).unwrap();
        }
        for j in 0..random.below(8) {
            fs::write(folder.join(format!("file {i} {j}")), "x").unwrap();
        }
        folders.push(folder);
    }
    for folder in &folders[1..] {
        random.close(folder);
    }
    let service = test.service();
    test.wait_until_ready();
    test.compare("after the scan");
    for round in 0..12 {
        for _ in 0..20 {
            let at = 1 + random.below(folders.len() - 1);
            random.close(&folders[at]);
        }
        // Into a folder that may be closed, or out of one.
        let (from, to) = (1 + random.below(folders.len() - 1), random.below(folders.len()));
        let (old, name) = (folders[from].clone(), folders[from].file_name().unwrap().to_owned());
        let new = folders[to].join(name);
        // Folders can't be moved to another subvolume.
        if !folders[to].starts_with(&old) && fs::rename(&old, &new).is_ok() {
            for folder in &mut folders {
                if let Ok(inside) = folder.clone().strip_prefix(&old) {
                    *folder = if inside.as_os_str().is_empty() { new.clone() } else { new.join(inside) };
                }
            }
        }
        test.compare(&format!("round {round}"));
    }

    // The folders above the drive belong to another one, but count too. At once, because nothing is remembered.
    let above = test.drive.parent().unwrap();
    assert!(as_person(PEOPLE[1], || !test.searched().is_empty()));
    fs::set_permissions(above, Permissions::from_mode(0o700)).unwrap();
    for person in &PEOPLE[1..] {
        assert!(as_person(*person, || test.searched().is_empty()));
    }
    assert!(!test.searched().is_empty());
    fs::set_permissions(above, Permissions::from_mode(0o755)).unwrap();
    test.compare("open again");

    // The top of the drive is listed by the drive it is mounted on, and what is covered by nobody.
    let name = test.drive.file_name().unwrap().to_str().unwrap();
    assert!(test.ask(name).unwrap().items.iter().all(|item| item.path != test.drive.as_os_str().as_bytes()));
    assert_eq!(test.ask("\"nobody sees this\"").unwrap().total, 0);
    assert_eq!(test.ask("\"on another drive\"").unwrap().total, 0);
    drop(service);
    assert!(!Path::new(&test.socket).exists());
}

#[test]
#[ignore = "needs root and a drive made for it"]
fn starts_again_with_what_it_had() {
    let test = Test::new("restart");
    fs::write(test.top.join("restart before"), "x").unwrap();
    drop(test.service());
    let service = test.service();
    test.wait_until_ready();
    assert_eq!(test.ask("\"restart before\"").unwrap().total, 1);
    // Two at once would answer in each other's place.
    let second =
        Settings { pipe: test.socket.clone(), data: test.data.clone(), drives: Vec::new(), log: Box::new(|_| {}) };
    assert!(Service::start(second).is_err());
    drop(service);
    assert_eq!(fs::metadata(&test.data).unwrap().mode() & 0o777, 0o700);
    assert_eq!(fs::read_dir(&test.data).unwrap().count(), 1);

    fs::remove_file(test.top.join("restart before")).unwrap();
    fs::write(test.top.join("restart meanwhile"), "x").unwrap();
    // As if it had been killed.
    drop(std::os::unix::net::UnixListener::bind(&test.socket).unwrap());
    let _service = test.service();
    test.wait_until_ready();
    let start = Instant::now();
    while test.ask("\"restart before\"").unwrap().total != 0 || test.ask("\"restart meanwhile\"").unwrap().total != 1 {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }

    // A data folder that others can open is refused.
    let open = test.top.join("open");
    fs::create_dir(&open).unwrap();
    let settings =
        Settings { pipe: format!("{}2", test.socket), data: open, drives: Vec::new(), log: Box::new(|_| {}) };
    assert!(Service::start(settings).is_err());
}

#[test]
#[ignore = "needs root and a drive made for it"]
fn one_person_cannot_lock_out_another() {
    let test = Test::new("places");
    let _service = test.service();
    test.wait_until_ready();
    let connect = || Client::connect(&test.socket, RunBy::Administrator).unwrap();
    let (greedy, refused) = as_person(PEOPLE[1], || {
        let mut greedy: Vec<_> = (0..16).map(|_| connect()).collect();
        for client in &mut greedy {
            assert!(matches!(client.ask(&Request::Status), Ok(Reply::Status(_))));
        }
        (greedy, connect().ask(&Request::Status).unwrap())
    });
    assert!(matches!(refused, Reply::Refused(_)));
    assert!(matches!(as_person(PEOPLE[2], || connect().ask(&Request::Status)), Ok(Reply::Status(_))));
    drop(greedy);
}
