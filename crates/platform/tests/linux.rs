//! Follows real changes on a drive made for this. Needs root, so `scripts/linux-tests.sh` runs it.
#![cfg(target_os = "linux")]

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions, Permissions};
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ggb_platform::{FollowError, Follower, followed_mounts, is_on_drive};

/// Path, then number, size, date, whether it is a folder, and for folders who may list it.
type Tree = BTreeMap<Vec<u8>, (u64, u64, i64, bool, Option<(u32, u32)>)>;

fn drive() -> PathBuf {
    std::env::var_os("GGB_LINUX_DRIVE").expect("run scripts/linux-tests.sh").into()
}

fn is_btrfs() -> bool {
    std::env::var_os("GGB_KIND").is_some_and(|kind| kind == "btrfs")
}

/// Folders that only their name counts of, because something is mounted there, or because they are snapshots.
fn closed(at: &Path) -> HashSet<PathBuf> {
    let mounts = fs::read_to_string("/proc/mounts").unwrap();
    let mut all: HashSet<PathBuf> = mounts.lines().map(|line| line.split(' ').nth(1).unwrap().into()).collect();
    if is_btrfs() {
        let list = Command::new("btrfs").args(["subvolume", "list", "-s"]).arg(at).output().unwrap();
        assert!(list.status.success());
        let list = String::from_utf8(list.stdout).unwrap();
        let paths = list.lines().filter_map(|line| Some(line.split_once(" path ")?.1));
        all.extend(paths.map(|path| at.join(path)));
    }
    all.remove(at);
    all
}

/// What an ordinary program sees.
fn walked(at: &Path) -> Tree {
    let mut tree = Tree::new();
    let closed = closed(at);
    let mut paths = vec![at.to_owned()];
    while let Some(path) = paths.pop() {
        let data = fs::symlink_metadata(&path).unwrap();
        let mut about = (data.ino(), if data.is_file() { data.size() } else { 0 }, data.mtime(), data.is_dir(), None);
        if data.is_dir() && data.ino() == 2 {
            // Always as if it had been made this moment.
            about.2 = 0;
        }
        if closed.contains(&path) {
            about = (0, 0, 0, true, None);
        } else if data.is_dir() {
            about.4 = Some((data.uid(), data.mode() & 0o7777));
            paths.extend(fs::read_dir(&path).unwrap().map(|entry| entry.unwrap().path()));
        }
        tree.insert(path.as_os_str().as_bytes().to_vec(), about);
    }
    tree
}

fn followed(follower: &Follower, at: &Path) -> Tree {
    let closed = closed(at);
    let contents = follower.contents().unwrap().read().unwrap();
    let rules: BTreeMap<u32, _> = follower.rules().0.map(|(number, rule)| (number, rule.clone())).collect();
    let (live, index) = (contents.live(), contents.live().index());
    let above: Vec<u32> = contents.unlisted().collect();
    let shown = index.visible(|_| true);
    let mut tree = Tree::new();
    for id in (0..index.len() as u32).filter(|id| shown.contains(*id)) {
        let file = live.file(id);
        // The last one is the top folder itself.
        if above.contains(&id) && above.last() != Some(&id) {
            continue;
        }
        let path = index.path(id, b'/');
        let rule = index.is_dir(id).then(|| {
            let rule = &rules[&contents.permissions(file)?];
            Some((rule.owner, u32::from(rule.mode)))
        });
        // Without the subvolume, and with the number that empty places of subvolumes really have.
        let inode = if file >> 40 != 0 && file & 1 << 39 != 0 { 2 } else { file & ((1 << 40) - 1) };
        let mut about = (inode, index.size(id), index.modified(id), index.is_dir(id), rule.flatten());
        if inode == 2 {
            (about.2, about.4) = (0, Some((0, 0o755)));
        }
        if closed.contains(Path::new(OsStr::from_bytes(&path))) {
            about = (0, 0, 0, true, None);
        }
        assert!(tree.insert(path, about).is_none(), "a name is there twice");
    }
    tree
}

fn check(follower: &mut Follower, at: &Path, what: &str) {
    let start = Instant::now();
    loop {
        follower.catch_up(&|| false).unwrap();
        let (real, ours) = (walked(at), followed(follower, at));
        if real == ours {
            println!("{what}: {} names, right after {:?}", real.len(), start.elapsed());
            return;
        }
        if start.elapsed() > Duration::from_secs(3) {
            let show = |tree: &Tree, than: &Tree| {
                for (path, about) in tree.iter().filter(|(path, about)| than.get(*path) != Some(about)).take(15) {
                    println!("  {} {about:?}", String::from_utf8_lossy(path));
                }
            };
            println!("really:");
            show(&real, &ours);
            println!("ours:");
            show(&ours, &real);
            panic!("{what}: {} names instead of {}", ours.len(), real.len());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Does random things until told to stop. Several of these get in each other's way, so much of it fails.
fn change(at: &Path, mut state: u64, stop: &AtomicBool) -> usize {
    let mut random = move |below: usize| {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (state >> 33) as usize % below
    };
    let mut done = 0;
    while !stop.load(Ordering::Relaxed) {
        let place = |random: &mut dyn FnMut(usize) -> usize| {
            let mut path = at.to_owned();
            for _ in 0..=random(4) {
                path.push(["a", "b", "c", "dé", "e f"][random(5)]);
            }
            path
        };
        let (one, two) = (place(&mut random), place(&mut random));
        let append =
            |path: &Path| OpenOptions::new().append(true).open(path).and_then(|mut file| file.write_all(b"xyz"));
        let btrfs = |words: &[&str], paths: &[&Path]| {
            let done = Command::new("btrfs").arg("subvolume").args(words).args(paths).output()?;
            if done.status.success() { Ok(()) } else { Err(std::io::ErrorKind::Other.into()) }
        };
        // Rarely, because these wait for the disk.
        let what = if is_btrfs() && random(50) == 0 { 16 + random(4) } else { random(16) };
        let result = match what {
            16 | 17 => btrfs(&["create"], &[&one]),
            18 if random(3) == 0 => btrfs(&["snapshot"], &[at, &one]),
            18 => btrfs(&["snapshot"], &[&two, &one]),
            19 => btrfs(&["delete"], &[&one]),
            0 | 1 => fs::create_dir(&one),
            2 | 3 => fs::write(&one, &b"0123456789"[..random(10)]),
            4 => fs::create_dir_all(&one).and_then(|()| fs::write(one.join("inside"), "x")),
            5..=7 => fs::rename(&one, &two),
            8 => fs::hard_link(&one, &two),
            9 => append(&one),
            10 | 11 => fs::remove_file(&one),
            12 => fs::remove_dir(&one),
            13 if random(6) == 0 => fs::remove_dir_all(&one),
            13 => symlink("anywhere", &one),
            14 => fs::symlink_metadata(&one).and_then(|data| {
                let mode = if data.is_dir() { 0o700 + random(0o100) as u32 } else { 0o600 };
                if data.is_symlink() { Ok(()) } else { fs::set_permissions(&one, Permissions::from_mode(mode)) }
            }),
            // As editors save.
            _ => fs::write(at.join("temporary"), "new").and_then(|()| fs::rename(at.join("temporary"), &one)),
        };
        done += usize::from(result.is_ok());
    }
    done
}

#[test]
#[ignore = "needs root and a drive made for it"]
fn follows_everything() {
    let (at, never) = (drive(), || false);
    let seed: u64 = std::env::var("GGB_SEED").map_or(1, |seed| seed.parse().unwrap());
    for round in seed..seed + 12 {
        let mut follower = Follower::start(&at).unwrap();
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let threads: Vec<_> = (0..4)
                .map(|i| {
                    let (at, stop) = (&at, &stop);
                    scope.spawn(move || change(at, round * 100 + i, stop))
                })
                .collect();
            // Changes start before the scan, and go on after it.
            std::thread::sleep(Duration::from_millis(50));
            for _ in 0..3 {
                follower.scan(&never).unwrap();
            }
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(1500) {
                follower.catch_up(&never).unwrap();
                std::thread::sleep(Duration::from_millis(round * 7 % 60));
            }
            stop.store(true, Ordering::Relaxed);
            let done: usize = threads.into_iter().map(|thread| thread.join().unwrap()).sum();
            println!("round {round}: {done} changes, {:?}", follower.stats);
        });
        check(&mut follower, &at, "after everything");
        assert_eq!(follower.stats.scans, 3);
        assert_eq!(follower.stats.failed, 0);

        // Saved and loaded, it is the same.
        let saved = std::env::temp_dir().join(format!("ggb-linux-{}.ggb", std::process::id()));
        follower.save(&saved).unwrap();
        let mut loaded = Follower::start(&at).unwrap();
        loaded.load(&saved).unwrap();
        assert!(followed(&loaded, &at) == followed(&follower, &at));
        check(&mut loaded, &at, "loaded");
        assert!(Follower::start(Path::new("/")).unwrap().load(&saved).is_err(), "it took another drive's index");
        fs::remove_file(saved).unwrap();
    }
}

#[test]
#[ignore = "needs root and a drive made for it"]
fn finds_the_drive() {
    let drives = followed_mounts().unwrap();
    assert!(drives.contains(&drive()) && drives.contains(&"/".into()), "{drives:?}");
    assert!(!drives.contains(&drive().join("covered")));
    assert_eq!(drives.contains(&drive().join("home")), is_btrfs());
}

#[test]
#[ignore = "needs root and a drive made for it"]
fn scans_again_after_losing_changes() {
    let mut follower = Follower::start(&drive()).unwrap();
    follower.catch_up(&|| false).unwrap();
    assert_eq!(follower.stats.scans, 1);
    // Not at once, because a very busy drive would be read over and over.
    follower.lose_changes();
    follower.catch_up(&|| false).unwrap();
    assert_eq!(follower.stats.scans, 1);
    follower.between_scans = Duration::ZERO;
    std::thread::sleep(follower.stats.scan_time * 10);
    follower.catch_up(&|| false).unwrap();
    assert_eq!(follower.stats.scans, 2);
    follower.catch_up(&|| false).unwrap();
    assert_eq!(follower.stats.scans, 2);
    // Stopping leaves what was there.
    follower.scan(&|| true).unwrap();
    assert_eq!(follower.stats.scans, 2);
}

fn run(program: &str, words: &[&str]) {
    let done = Command::new(program).args(words).output().unwrap();
    assert!(done.status.success(), "{program} {words:?}: {}", String::from_utf8_lossy(&done.stderr));
}

#[test]
#[ignore = "needs root and a drive made for it"]
fn unmounting_lets_go_of_the_drive() {
    let folder = std::env::temp_dir().join(format!("ggb-unmount-{}", std::process::id()));
    let at = folder.join("it's a drive");
    fs::create_dir_all(&at).unwrap();
    let image = folder.join("image");
    fs::File::create(&image).unwrap().set_len(200 << 20).unwrap();
    let (at_text, image_text) = (at.to_str().unwrap(), image.to_str().unwrap());
    if is_btrfs() {
        run("mkfs.btrfs", &["-q", image_text]);
    } else {
        run("mkfs.ext4", &["-q", "-F", image_text]);
    }
    run("mount", &["-o", "loop", image_text, at_text]);
    fs::create_dir(at.join("inside")).unwrap();
    let mut follower = Follower::start(&at).unwrap();
    follower.scan(&|| false).unwrap();
    fs::write(at.join("a file"), "x").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    follower.catch_up(&|| false).unwrap();
    let id = follower.id().unwrap();
    // Mounting something elsewhere changes nothing.
    run("mount", &["-t", "tmpfs", "tmpfs", at.join("inside").to_str().unwrap()]);
    follower.catch_up(&|| false).unwrap();
    run("umount", &[at.join("inside").to_str().unwrap()]);
    run("umount", &[at_text]);
    assert!(matches!(follower.catch_up(&|| false), Err(FollowError::Gone)));
    drop(follower);
    // The image is free again, so a new mount of it is the first one.
    let start = Instant::now();
    while !Command::new("losetup").args(["-j", image_text]).output().unwrap().stdout.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(5), "the drive is still in use");
        std::thread::sleep(Duration::from_millis(50));
    }
    run("mount", &["-o", "loop", image_text, at_text]);
    let again = Follower::start(&at).unwrap();
    assert_eq!(again.id().unwrap(), id);
    drop(again);
    run("umount", &[at_text]);
    fs::remove_dir_all(folder).unwrap();
}

/// Moves a folder at every possible moment of a scan, and looks right after it.
#[test]
#[ignore = "needs root and a drive made for it"]
fn nothing_is_missed_during_a_scan() {
    let top = drive().join("moments");
    let places = [top.join("a/moved"), top.join("z/moved")];
    fs::create_dir_all(&places[0]).unwrap();
    if is_btrfs() {
        run("btrfs", &["subvolume", "create", places[0].join("in").to_str().unwrap()]);
    }
    fs::create_dir_all(places[0].join("in/deeper")).unwrap();
    fs::create_dir_all(places[1].parent().unwrap()).unwrap();
    fs::write(places[0].join("in/deeper/file"), "x").unwrap();
    let mut follower = Follower::start(&drive()).unwrap();
    let find = |follower: &Follower| -> Vec<Vec<u8>> {
        let start = top.as_os_str().as_bytes().to_vec();
        followed(follower, &drive()).into_keys().filter(|path| path.starts_with(&start)).collect()
    };
    for moment in 0..60 {
        // The scan asks before every folder whether to stop, so this happens in the middle of it.
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let (from, to) = (&places[moment % 2], &places[(moment + 1) % 2]);
        let stopping = || {
            if asked.fetch_add(1, Ordering::SeqCst) == moment / 2 {
                fs::rename(from, to).unwrap();
                fs::write(to.join("in/deeper/file"), vec![0; moment]).unwrap();
            }
            false
        };
        follower.scan(&stopping).unwrap();
        if asked.load(Ordering::SeqCst) <= moment / 2 {
            fs::rename(from, to).unwrap();
            follower.catch_up(&|| false).unwrap();
        }
        let mut real: Vec<_> = walked(&top).into_keys().collect();
        real.sort();
        assert_eq!(find(&follower), real, "moved at moment {}", moment / 2);
    }
    fs::remove_dir_all(top).unwrap();
}

#[test]
#[ignore = "needs root and a drive made for it"]
fn sizes_of_files_with_several_names() {
    let top = drive().join("names");
    fs::create_dir(&top).unwrap();
    fs::write(top.join("one"), "x").unwrap();
    fs::hard_link(top.join("one"), top.join("two")).unwrap();
    let mut follower = Follower::start(&drive()).unwrap();
    follower.scan(&|| false).unwrap();
    let size = |follower: &Follower, name: &str| {
        followed(follower, &drive()).get(top.join(name).as_os_str().as_bytes()).map(|about| about.1)
    };
    assert_eq!((size(&follower, "one"), size(&follower, "two")), (Some(1), Some(1)));
    // Linux only names the one that was written to.
    fs::write(top.join("two"), "longer").unwrap();
    follower.catch_up(&|| false).unwrap();
    assert_eq!((size(&follower, "one"), size(&follower, "two")), (Some(6), Some(6)));
    // And that one is gone by the time we look.
    fs::write(top.join("two"), "longer still").unwrap();
    fs::remove_file(top.join("two")).unwrap();
    follower.catch_up(&|| false).unwrap();
    assert_eq!((size(&follower, "one"), size(&follower, "two")), (Some(12), None));
    fs::remove_dir_all(top).unwrap();
}

/// What desktops do with subvolumes: some mounted, some inside others, and going back to a snapshot.
#[test]
#[ignore = "needs root and a drive made for it"]
fn subvolumes_and_snapshots() {
    if !is_btrfs() {
        return;
    }
    let folder = std::env::temp_dir().join(format!("ggb-subvolumes-{}", std::process::id()));
    let (all, root, var) = (folder.join("all"), folder.join("root"), folder.join("var"));
    for place in [&all, &root, &var] {
        fs::create_dir_all(place).unwrap();
    }
    let text = |path: &Path| path.to_str().unwrap().to_owned();
    let create = |path: &Path| run("btrfs", &["subvolume", "create", &text(path)]);
    let copy = |from: &Path, to: &Path| run("btrfs", &["subvolume", "snapshot", "-r", &text(from), &text(to)]);
    let image = folder.join("image");
    fs::File::create(&image).unwrap().set_len(300 << 20).unwrap();
    run("mkfs.btrfs", &["-q", &text(&image)]);
    run("mount", &["-o", "loop", &text(&image), &text(&all)]);
    let device = Command::new("findmnt").args(["-n", "-o", "SOURCE"]).arg(&all).output().unwrap().stdout;
    let device = String::from_utf8(device).unwrap().trim().to_owned();
    let mount = |options: &str, at: &Path| run("mount", &["-o", options, &device, &text(at)]);
    let system = all.join("system, 1");
    create(&system);
    create(&system.join("var"));
    create(&system.join("one"));
    create(&system.join("two"));
    fs::create_dir(system.join("one/deep")).unwrap();
    fs::write(system.join("one/deep/file"), "x").unwrap();
    fs::write(system.join("var/log"), "x").unwrap();
    copy(&system, &system.join("before"));
    copy(&system, &all.join("back"));
    // Mount options can't hold a comma.
    fs::rename(&system, all.join("system 1")).unwrap();
    let system = all.join("system 1");
    mount("subvol=system 1", &root);
    mount("subvol=system 1/var", &var);

    let paths = |follower: &Follower, at: &Path| -> Vec<String> {
        let contents = follower.contents().unwrap().read().unwrap();
        let (index, above) = (contents.live().index(), contents.unlisted().collect::<Vec<_>>());
        let shown = index.visible(|_| true);
        let ids = (0..index.len() as u32).filter(|id| shown.contains(*id) && !above.contains(id));
        let start = at.as_os_str().len() + 1;
        let mut all: Vec<_> =
            ids.map(|id| String::from_utf8(index.path(id, b'/')[start..].to_vec()).unwrap()).collect();
        all.sort();
        all
    };
    let start = |at: &Path| {
        let mut follower = Follower::start(at).unwrap();
        follower.scan(&|| false).unwrap();
        assert_eq!(follower.stats.failed, 0);
        follower
    };
    // Each file once, under the drive that is nearest.
    let mut in_root = start(&root);
    let mut in_all = start(&all);
    let mut in_var = start(&var);
    assert_eq!(paths(&in_root, &root), ["before", "one", "one/deep", "one/deep/file", "two", "var"]);
    assert_eq!(paths(&in_all, &all), ["back", "system 1"]);
    assert_eq!(paths(&in_var, &var), ["log"]);
    let ids = [&in_root, &in_all, &in_var].map(|follower| follower.id().unwrap());
    assert!(ids[0] != ids[1] && ids[1] != ids[2] && ids[0] != ids[2]);

    // Everyone only looks at their own changes, whichever way they were made.
    let before = [in_root.stats.names, in_all.stats.names, in_var.stats.names];
    fs::write(system.join("one/through the top"), "x").unwrap();
    fs::write(root.join("var/log 2"), "x").unwrap();
    for follower in [&mut in_root, &mut in_all, &mut in_var] {
        follower.catch_up(&|| false).unwrap();
    }
    assert_eq!(paths(&in_root, &root)[4], "one/through the top");
    assert_eq!(paths(&in_var, &var), ["log", "log 2"]);
    let looked = [in_root.stats.names, in_all.stats.names, in_var.stats.names];
    assert_eq!([0, 1, 2].map(|i| looked[i] - before[i]), [1, 0, 1]);

    // New ones, with something in them right away. Then all of it is gone in one go.
    create(&root.join("three"));
    create(&root.join("three/four"));
    fs::write(root.join("three/four/file"), "x").unwrap();
    copy(&root.join("three"), &root.join("copy"));
    in_root.catch_up(&|| false).unwrap();
    let now = paths(&in_root, &root);
    assert_eq!(now[1], "copy");
    assert_eq!(now[now.len() - 5..], ["three", "three/four", "three/four/file", "two", "var"]);
    fs::write(root.join("three/four/later"), "x").unwrap();
    run("btrfs", &["subvolume", "delete", &text(&root.join("three/four"))]);
    run("btrfs", &["subvolume", "delete", &text(&root.join("three")), &text(&root.join("copy"))]);
    in_root.catch_up(&|| false).unwrap();
    assert!(!paths(&in_root, &root).iter().any(|path| path.starts_with("three") || path == "copy"));

    // The window needs to know where the index helps.
    let on = |place: PathBuf, drive: &Path| is_on_drive(&place, &[drive]);
    assert!(on(root.clone(), &root) && on(root.join("one/deep"), &root) && on(var.clone(), &var));
    assert!(!on(root.join("before"), &root) && !on(root.join("before/one"), &root) && !on(var.clone(), &root));
    assert!(!on(folder.clone(), &root) && !on(root.join("missing"), &root));

    // Another subvolume at the same place is another drive.
    run("umount", &[&text(&root)]);
    mount("subvol=back,ro", &root);
    assert!(matches!(in_root.catch_up(&|| false), Err(FollowError::Gone)));
    // Going back to a snapshot leaves empty folders where subvolumes were. They all have the same number.
    let back = start(&root);
    assert_eq!(paths(&back, &root), ["before", "one", "two", "var"]);
    let numbers: HashSet<u64> = {
        let contents = back.contents().unwrap().read().unwrap();
        (0..contents.live().index().len() as u32).map(|id| contents.live().file(id)).collect()
    };
    assert_eq!(numbers.len(), back.contents().unwrap().read().unwrap().live().count());

    // With everything mounted read-only.
    drop((back, in_root, in_all, in_var));
    for place in [&root, &var, &all] {
        run("umount", &[&text(place)]);
    }
    run("mount", &["-o", "loop,ro", &text(&image), &text(&all)]);
    let only = start(&all);
    let now = paths(&only, &all);
    assert!(now.contains(&"system 1/var/log 2".into()) && now.contains(&"system 1/one/deep/file".into()), "{now:?}");
    assert!(!now.contains(&"back/one".into()) && !now.contains(&"system 1/before/one".into()), "{now:?}");
    drop(only);
    run("umount", &[&text(&all)]);
    fs::remove_dir_all(folder).unwrap();
}
