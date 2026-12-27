//! Extracts archives in temporary folders, also ones that are made to do harm. Undo uses the real trash, like the tests
//! for copying, and needs the same: `GGB_BROWSE_FOLDER=G:\folder cargo test -p ggb-app --test extract -- --include-ignored`

mod common;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use common::files::*;
use ggb_app::extracting::{About, Question};
use ggb_app::folder::Browser;
use ggb_app::jobs::{Outcome, Report};
use ggb_app::unfinished;
use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderMethod, encoder_options::AesEncoderOptions};
use zip::write::SimpleFileOptions;
use zip::{AesMode, CompressionMethod, ZipWriter};

/// A name in an archive and what it is.
#[derive(Clone, Copy)]
enum Is<'a> {
    Folder,
    File(&'a str),
    Link(&'a str),
    /// Another name of a file before it.
    Same(&'a str),
}

type Things<'a> = [(&'a str, Is<'a>)];

fn zip(things: &Things, method: CompressionMethod, password: Option<&str>) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, is) in things {
        let mut options = SimpleFileOptions::default().compression_method(method);
        if let Some(password) = password {
            options = options.with_aes_encryption(AesMode::Aes256, password);
        }
        match is {
            Is::Folder => zip.add_directory(*name, options).unwrap(),
            Is::File(text) => {
                zip.start_file(*name, options).unwrap();
                zip.write_all(text.as_bytes()).unwrap();
            }
            Is::Link(target) => zip.add_symlink(*name, *target, options).unwrap(),
            Is::Same(_) => panic!("ZIP has no such thing"),
        }
    }
    zip.finish().unwrap().into_inner()
}

fn tar(things: &Things) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (name, is) in things {
        let mut header = tar::Header::new_gnu();
        // Past the check that the library has for names.
        header.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
        header.set_mode(0o4755);
        header.set_mtime(1_500_000_000);
        let (kind, text, link) = match is {
            Is::Folder => (tar::EntryType::Directory, "", ""),
            Is::File(text) => (tar::EntryType::Regular, *text, ""),
            Is::Link(to) => (tar::EntryType::Symlink, "", *to),
            Is::Same(to) => (tar::EntryType::Link, "", *to),
        };
        header.set_entry_type(kind);
        header.as_old_mut().linkname[..link.len()].copy_from_slice(link.as_bytes());
        header.set_size(text.len() as u64);
        header.set_cksum();
        tar.append(&header, text.as_bytes()).unwrap();
    }
    tar.into_inner().unwrap()
}

fn seven(things: &Things, password: Option<&str>) -> Vec<u8> {
    let mut seven = ArchiveWriter::new(Cursor::new(Vec::new())).unwrap();
    if let Some(password) = password {
        seven.set_content_methods(vec![AesEncoderOptions::new(password.into()).into(), EncoderMethod::LZMA2.into()]);
        seven.set_encrypt_header(false);
    }
    for (name, is) in things {
        match is {
            Is::Folder => {
                seven.push_archive_entry::<&[u8]>(ArchiveEntry::new_directory(name), None).unwrap();
            }
            Is::File(text) => {
                seven.push_archive_entry(ArchiveEntry::new_file(name), Some(text.as_bytes())).unwrap();
            }
            Is::Link(to) => {
                let mut entry = ArchiveEntry::new_file(name);
                (entry.has_windows_attributes, entry.windows_attributes) = (true, 0o120_777 << 16 | 0x8000);
                seven.push_archive_entry(entry, Some(to.as_bytes())).unwrap();
            }
            Is::Same(_) => panic!("7z has no such thing"),
        }
    }
    seven.finish().unwrap().into_inner()
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gzip.write_all(data).unwrap();
    gzip.finish().unwrap()
}

fn bzip2(data: &[u8]) -> Vec<u8> {
    let mut bzip2 = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
    bzip2.write_all(data).unwrap();
    bzip2.finish().unwrap()
}

fn xz(data: &[u8]) -> Vec<u8> {
    let mut xz = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1)).unwrap();
    xz.write_all(data).unwrap();
    xz.finish().unwrap()
}

/// Extracts and waits. The answer is asked for each password.
fn extract(
    user: &mut User,
    archives: &[PathBuf],
    into: Option<&Path>,
    mut answer: impl FnMut(&Question) -> Option<String>,
) -> Report {
    let question = Question::new(archives.iter().map(|path| chosen(path)).collect(), into.map(Path::to_owned));
    user.actions.extract(question, &user.ctx.clone());
    let start = Instant::now();
    loop {
        match user.actions.outcome() {
            Some(Outcome::Extracted(report)) => return report,
            Some(Outcome::AsksToExtract(mut question)) => match answer(&question) {
                Some(text) => {
                    question.text = text;
                    assert!(question.answer());
                    user.actions.extract(question, &user.ctx.clone());
                }
                None => return user.actions.leave_archives(question).unwrap_or_default(),
            },
            Some(_) => panic!("something else"),
            None => assert!(start.elapsed() < Duration::from_secs(100)),
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn no_question(question: &Question) -> Option<String> {
    panic!("asked for {:?}: {:?}", question.about, question.problem)
}

/// Writes the archive and extracts it into `to`.
fn try_one(user: &mut User, folder: &Folder, name: &str, data: &[u8]) -> Report {
    let archive = folder.from(name);
    fs::write(&archive, data).unwrap();
    extract(user, &[archive], Some(&folder.to("")), no_question)
}

const PLAIN: [(&str, Is); 5] = [
    ("top/", Is::Folder),
    ("top/ä 日本.txt", Is::File("one")),
    ("top/deep/er/two.txt", Is::File("two")),
    ("top/empty", Is::File("")),
    ("top/nothing/", Is::Folder),
];

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn every_format() {
    let folder = Folder::new("formats");
    let mut user = User::new(&folder);
    let plain_tar = tar(&PLAIN);
    let archives = [
        ("a.zip", zip(&PLAIN, CompressionMethod::Deflated, None)),
        ("b.zip", zip(&PLAIN, CompressionMethod::Stored, None)),
        ("c.zip", zip(&PLAIN, CompressionMethod::Bzip2, None)),
        ("d.zip", zip(&PLAIN, CompressionMethod::Zstd, None)),
        ("e.7z", seven(&PLAIN, None)),
        ("f.tar", plain_tar.clone()),
        ("g.tar.gz", gzip(&plain_tar)),
        ("h.tbz2", bzip2(&plain_tar)),
        ("i.tar.xz", xz(&plain_tar)),
        ("j.tar.zst", zstd::encode_all(&plain_tar[..], 1).unwrap()),
        // The content counts, not the name.
        ("k.zip", gzip(&plain_tar)),
    ];
    for (name, data) in archives {
        let report = try_one(&mut user, &folder, name, &data);
        assert_eq!(report.problems, Vec::<String>::new(), "{name}");
        // The one folder in it isn't put into another.
        assert_eq!(report.done, [folder.to("top")], "{name}");
        let made = tree(&folder.to(""));
        let expected = [
            ("top", "/"),
            ("top/deep", "/"),
            ("top/deep/er", "/"),
            ("top/deep/er/two.txt", "two"),
            ("top/empty", ""),
            ("top/nothing", "/"),
            ("top/ä 日本.txt", "one"),
        ];
        assert_eq!(made, expected.map(|(name, what)| (name.into(), what.into())).into(), "{name}");
        user.check_names(&folder);
        clear(&folder.to(""));
    }
    // Not archives of several files.
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_400_000_000);
    fs::write(folder.from("notes.txt.gz"), gzip(b"text")).unwrap();
    File::options().write(true).open(folder.from("notes.txt.gz")).unwrap().set_modified(modified).unwrap();
    let report = extract(&mut user, &[folder.from("notes.txt.gz")], Some(&folder.to("")), no_question);
    assert_eq!((report.done, report.problems), (vec![folder.to("notes.txt")], vec![]));
    assert_eq!(fs::read_to_string(folder.to("notes.txt")).unwrap(), "text");
    assert_eq!(fs::metadata(folder.to("notes.txt")).unwrap().modified().unwrap(), modified);
    user.check_names(&folder);
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn several_things_get_a_folder_and_nothing_is_overwritten() {
    let folder = Folder::new("several");
    let mut user = User::new(&folder);
    let data = gzip(&tar(&[("one", Is::File("1")), ("two", Is::File("2")), ("one", Is::File("again"))]));
    write(&folder.to("some.v2/mine"), "mine");
    let report = try_one(&mut user, &folder, "some.v2.tar.gz", &data);
    assert_eq!((report.done, report.problems), (vec![folder.to("some.v2 (2)")], vec![]));
    let made = tree(&folder.to(""));
    let made: Vec<_> = made.iter().map(|(name, what)| (&name[..], &what[..])).collect();
    assert_eq!(
        made,
        [
            ("some.v2", "/"),
            ("some.v2 (2)", "/"),
            ("some.v2 (2)/one", "1"),
            ("some.v2 (2)/one (2)", "again"),
            ("some.v2 (2)/two", "2"),
            ("some.v2/mine", "mine"),
        ]
    );
    user.check_names(&folder);

    // One step back, to the trash. What was there stays.
    let report = user.undo();
    assert_eq!((report.done.len(), report.problems), (1, vec![]));
    assert_eq!(tree(&folder.to("")).len(), 2);
    assert!(folder.from("some.v2.tar.gz").exists());

    // What was changed since stays when undoing.
    extract(&mut user, &[folder.from("some.v2.tar.gz")], Some(&folder.to("")), no_question);
    write(&folder.to("some.v2 (2)/two"), "changed since");
    let report = user.undo();
    assert_eq!(report.problems.len(), 1);
    assert_eq!(fs::read_to_string(folder.to("some.v2 (2)/two")).unwrap(), "changed since");
    assert!(!folder.to("some.v2 (2)/one").exists());
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn nothing_gets_out() {
    let folder = Folder::new("outside");
    let mut user = User::new(&folder);
    write(&folder.0.join("victim"), "safe");
    let victim = folder.0.join("victim");
    let full = victim.to_str().unwrap().replace('\\', "/");
    let bad = [
        ("../victim", Is::File("bad")),
        ("../../victim", Is::File("bad")),
        ("a/../../victim", Is::File("bad")),
        ("good", Is::File("good")),
    ];
    for (name, data) in
        [("a.zip", zip(&bad, CompressionMethod::Stored, None)), ("a.7z", seven(&bad, None)), ("a.tar", tar(&bad))]
    {
        let report = try_one(&mut user, &folder, name, &data);
        assert!(report.problems[0].starts_with("3 things were left out"), "{name}: {:?}", report.problems);
        assert_eq!(tree(&folder.to("")), [("good".into(), "good".into())].into());
        clear(&folder.to(""));
    }
    // A whole path becomes one inside.
    let report =
        try_one(&mut user, &folder, "b.zip", &zip(&[(&full, Is::File("bad"))], CompressionMethod::Stored, None));
    assert_eq!(report.done.len(), 1);
    clear(&folder.to(""));

    // Links that lead out, and files that would go through them.
    let links = [
        ("up", Is::Link("../..")),
        ("whole", Is::Link(&full)),
        ("d/up", Is::Link("../../x")),
        ("first", Is::Link("d")),
        ("first/x", Is::File("through")),
        ("second", Is::Link("d/../../..")),
        ("d/fine", Is::Link("../good")),
        ("good", Is::File("good")),
    ];
    for (name, data) in
        [("c.zip", zip(&links, CompressionMethod::Stored, None)), ("c.7z", seven(&links, None)), ("c.tar", tar(&links))]
    {
        let report = try_one(&mut user, &folder, name, &data);
        assert!(
            report.problems.iter().any(|line| line.starts_with(if cfg!(windows) {
                "3 things were left out"
            } else {
                "4 things were left out"
            })),
            "{:?}",
            report.problems
        );
        let made = tree(&folder.to("c"));
        assert_eq!(made["first/x"], "through", "it went through a link");
        assert_eq!(made.get("d/fine").map(|to| &to[..]), cfg!(unix).then_some("-> ../good"));
        assert_eq!(made.values().filter(|what| what.starts_with("->")).count(), usize::from(cfg!(unix)));
        clear(&folder.to(""));
    }
    // A second name for a file outside.
    let same = [
        ("good", Is::File("good")),
        ("copy", Is::Same("good")),
        ("bad", Is::Same(&full)),
        ("up", Is::Same("../../victim")),
    ];
    let report = try_one(&mut user, &folder, "e.tar", &tar(&same));
    assert_eq!(report.problems.len(), 2, "{:?}", report.problems);
    assert_eq!(tree(&folder.to("e")), [("copy".into(), "good".into()), ("good".into(), "good".into())].into());
    fs::write(folder.to("e/copy"), "changed").unwrap();
    assert_eq!(fs::read_to_string(folder.to("e/good")).unwrap(), "good", "they are one file");
    assert_eq!(fs::read_to_string(&victim).unwrap(), "safe");
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(fs::metadata(folder.to("e/good")).unwrap().mode() & 0o7000, 0, "runs as someone else");
    }
    user.check_names(&folder);
}

#[test]
#[cfg(windows)]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn names_that_windows_does_not_allow() {
    let folder = Folder::new("names");
    let mut user = User::new(&folder);
    let things = [
        ("CON", Is::File("1")),
        ("a:stream", Is::File("2")),
        ("dot.", Is::File("3")),
        ("dot", Is::File("4")),
        ("d /x", Is::File("5")),
        (r"back\slash", Is::File("6")),
        ("File", Is::File("7")),
        ("file", Is::File("8")),
        ("C:/Windows/x", Is::File("9")),
    ];
    let report = try_one(&mut user, &folder, "n.zip", &zip(&things, CompressionMethod::Stored, None));
    assert_eq!(report.problems.len(), 1, "{:?}", report.problems);
    let made = tree(&folder.to("n"));
    let files: Vec<_> = made.iter().filter(|(_, what)| *what != "/").map(|(name, _)| &name[..]).collect();
    assert_eq!(files, ["C_/Windows/x", "File", "_CON", "a_stream", "back/slash", "d/x", "dot", "dot (2)", "file (2)"]);
    user.check_names(&folder);

    // The mark of a file from the internet goes to everything in it.
    let archive = folder.from("marked.zip");
    fs::write(&archive, zip(&PLAIN, CompressionMethod::Deflated, None)).unwrap();
    fs::write(format!("{}:Zone.Identifier", archive.display()), "[ZoneTransfer]\r\nZoneId=3").unwrap();
    let report = extract(&mut user, &[archive], Some(&folder.to("")), no_question);
    assert_eq!(report.problems, Vec::<String>::new());
    let mark = fs::read_to_string(format!("{}:Zone.Identifier", folder.to("top/empty").display())).unwrap();
    assert!(mark.contains("ZoneId=3"));
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn passwords() {
    let folder = Folder::new("password");
    let mut user = User::new(&folder);
    for (name, data) in
        [("p.zip", zip(&PLAIN, CompressionMethod::Deflated, Some("right"))), ("p.7z", seven(&PLAIN, Some("right")))]
    {
        fs::write(folder.from(name), data).unwrap();
        let mut asked = Vec::new();
        let report = extract(&mut user, &[folder.from(name)], Some(&folder.to("")), |question| {
            assert_eq!(question.about, About::Password);
            asked.push(question.problem.is_some());
            Some(if asked.len() == 1 { "wrong" } else { "right" }.into())
        });
        assert_eq!((asked, report.problems), (vec![false, true], vec![]), "{name}");
        assert_eq!(fs::read_to_string(folder.to("top/deep/er/two.txt")).unwrap(), "two");
        clear(&folder.to(""));
        user.check_names(&folder);
        // No answer changes nothing.
        let report = extract(&mut user, &[folder.from(name)], Some(&folder.to("")), |_| None);
        assert!(report.done.is_empty() && tree(&folder.to("")).is_empty());
    }
    // Two archives: the first one stays, also after cancelling the second.
    fs::write(folder.from("open.zip"), zip(&PLAIN, CompressionMethod::Deflated, None)).unwrap();
    let report = extract(&mut user, &[folder.from("open.zip"), folder.from("p.zip")], None, |_| None);
    assert_eq!((report.done, report.left), (vec![folder.from("top")], 1));
    assert_eq!(user.undo().done.len(), 1);
    // A folder that isn't there is asked again.
    let missing = folder.to("missing");
    let report = extract(&mut user, &[folder.from("open.zip")], Some(&missing), |question| {
        assert_eq!((question.about, &question.text[..]), (About::Folder, missing.to_str().unwrap()));
        Some(folder.to("").to_str().unwrap().into())
    });
    assert_eq!(report.done, [folder.to("top")]);
    user.check_names(&folder);
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn damaged_archives() {
    let folder = Folder::new("damaged");
    let mut user = User::new(&folder);
    let text: String = (0..60_000).map(|number| format!("{number} ")).collect();
    let things = [("a", Is::File("fine")), ("big", Is::File(&text)), ("z", Is::File("last"))];
    let plain_tar = tar(&things);
    let archives = [
        ("a.zip", zip(&things, CompressionMethod::Deflated, None)),
        ("a.7z", seven(&things, None)),
        ("a.tar", plain_tar.clone()),
        ("a.tar.gz", gzip(&plain_tar)),
        ("a.tar.xz", xz(&plain_tar)),
        ("a.tar.bz2", bzip2(&plain_tar)),
        ("a.tar.zst", zstd::encode_all(&plain_tar[..], 1).unwrap()),
    ];
    for (name, data) in &archives {
        // Cut off, one bit wrong, and nothing but noise after the start.
        let mut flipped = data.clone();
        flipped[data.len() / 2] ^= 0x10;
        let noise: Vec<u8> =
            data[..20].iter().copied().chain((0..5000u32).map(|at| ((at * 7919) >> 5) as u8)).collect();
        for (how, data) in [("cut", &data[..data.len() / 2]), ("flipped", &flipped), ("noise", &noise)] {
            let report = try_one(&mut user, &folder, name, data);
            // A tar has no checksums for the content, and this zst has none either.
            if how != "flipped" || !["a.tar", "a.tar.zst"].contains(name) {
                assert!(!report.problems.is_empty(), "{name} {how} looks fine");
            }
            // Every file that is there is complete.
            for (made, what) in tree(&folder.to("")).into_iter().filter(|(_, what)| what != "/") {
                let end = made.rsplit('/').next().unwrap();
                let right = things.iter().find(|(name, _)| *name == end);
                if let (Some((_, Is::File(text))), true) = (right, !name.starts_with("a.tar")) {
                    assert!(what == *text, "{name} {how}: {made} is wrong");
                }
            }
            user.check_names(&folder);
            clear(&folder.to(""));
        }
    }
    let report = try_one(&mut user, &folder, "text.zip", b"this is only text");
    assert!(report.done.is_empty() && report.problems.len() == 1);
    let report = try_one(&mut user, &folder, "empty.zip", b"");
    assert!(report.done.is_empty() && report.problems.len() == 1);
}

/// It says that it needs more than any drive has, or less than it does.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn sizes_that_are_not_true() {
    let folder = Folder::new("sizes");
    let mut user = User::new(&folder);
    let data = zip(&[("big", Is::File("0123456789"))], CompressionMethod::Deflated, None);
    let list = data.windows(4).position(|four| four == b"PK\x01\x02").unwrap();
    for (size, is_huge) in [(0xFFFF_FFF0u32, true), (3, false)] {
        let mut data = data.clone();
        data[list + 24..list + 28].copy_from_slice(&size.to_le_bytes());
        let report = try_one(&mut user, &folder, "s.zip", &data);
        // The content is right, whatever the list says, or it isn't there.
        match &report.done[..] {
            [] => assert!(!report.problems.is_empty(), "{is_huge}"),
            [one] => assert_eq!(fs::read_to_string(one).unwrap(), "0123456789", "{is_huge}"),
            _ => panic!("more than one"),
        }
        clear(&folder.to(""));
        user.check_names(&folder);
    }
    // A tar whose name claims to be 8 GB long.
    let mut header = tar::Header::new_gnu();
    header.as_old_mut().name[..13].copy_from_slice(b"././@LongLink");
    header.set_entry_type(tar::EntryType::GNULongName);
    header.set_size(8 << 30);
    header.set_cksum();
    let mut data = header.as_bytes().to_vec();
    data.resize(4 << 20, b'x');
    let report = try_one(&mut user, &folder, "l.tar", &data);
    assert!(report.done.is_empty() && report.problems.len() == 1);
    user.check_names(&folder);
}

fn many_files(count: usize) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for at in 0..count {
        zip.start_file(format!("many/{}/{at}", at % 50), options).unwrap();
        zip.write_all(&[b'x'; 2000]).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn stopped() {
    let folder = Folder::new("stopped");
    let mut user = User::new(&folder);
    fs::write(folder.from("m.zip"), many_files(20_000)).unwrap();
    let question = Question::new(vec![chosen(&folder.from("m.zip"))], Some(folder.to("")));
    user.actions.extract(question, &user.ctx.clone());
    while tree_names(&folder.to("")).len() < 20 {
        std::thread::sleep(Duration::from_millis(1));
    }
    user.actions.stop();
    let start = Instant::now();
    let report = loop {
        match user.actions.outcome() {
            Some(Outcome::Extracted(report)) => break report,
            Some(_) => panic!("something else"),
            None => assert!(start.elapsed() < Duration::from_secs(60)),
        }
    };
    assert_eq!((report.done.len(), report.left, report.problems), (0, 1, vec![]));
    assert!(tree(&folder.to("")).is_empty());
    user.check_names(&folder);
}

const CHILD: &str = "GGB_EXTRACT_CHILD";

/// Runs in another process, which is ended in the middle.
#[test]
#[ignore = "started by another test"]
fn child() {
    let Ok(path) = std::env::var(CHILD) else { return };
    let folder = Folder::at(path.into(), false, false);
    let mut user = User::new(&folder);
    extract(&mut user, &[folder.from("m.zip")], Some(&folder.to("")), no_question);
    // Its folder belongs to the other process.
    std::process::exit(0);
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn killed() {
    let folder = Folder::new("killed");
    fs::write(folder.from("m.zip"), many_files(3000)).unwrap();
    write(&folder.0.join("victim/inner"), "safe");
    let lists = folder.0.join("lists");
    for round in 0..6 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["child", "--exact", "--include-ignored"])
            .env(CHILD, &folder.0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let start = Instant::now();
        while fs::read_dir(folder.to("")).unwrap().count() == 0 && start.elapsed() < Duration::from_secs(20) {}
        std::thread::sleep(Duration::from_millis([0, 20, 80, 200, 400, 800][round]));
        child.kill().unwrap();
        child.wait().unwrap();
        // Either nothing with its real name, or all of it.
        if folder.to("many").exists() {
            assert_eq!(tree(&folder.to("many")).len(), 3050);
        }
        // Someone put a link into the leftovers. Tidying up must not follow it.
        for entry in fs::read_dir(folder.to("")).unwrap().flatten() {
            let is_empty = fs::read_dir(entry.path()).unwrap().next().is_none();
            if entry.file_name().to_string_lossy().starts_with(".ggb-") && !is_empty {
                link(&folder.0.join("victim"), &entry.path().join("trap"));
            }
        }
        let found = unfinished::left(&lists).len();
        let note = fs::read_dir(&lists)
            .unwrap()
            .flatten()
            .map(|one| fs::read_to_string(one.path()).unwrap_or_default())
            .collect::<Vec<_>>();
        for left in unfinished::left(&lists) {
            assert_eq!(left.what, unfinished::What::Extract);
            assert_eq!(left.tidy(), Vec::<String>::new());
        }
        let rest: Vec<_> =
            tree_names(&folder.to("")).into_iter().filter(|name| name.contains(".ggb-")).take(3).collect();
        assert!(rest.is_empty(), "round {round}: {rest:?}, {found} lists: {note:?}");
        assert_eq!(fs::read_to_string(folder.0.join("victim/inner")).unwrap(), "safe");
        clear(&folder.to(""));
    }
}

/// Needs a small drive: `GGB_SMALL_FOLDER`. What is unpacked is far larger than that, and than the archive says.
#[test]
#[ignore = "needs GGB_SMALL_FOLDER"]
fn a_full_drive() {
    let Ok(small) = std::env::var("GGB_SMALL_FOLDER") else { return };
    let folder = Folder::new("full");
    let mut user = User::new(&folder);
    let zeros = vec![0; 200 << 20];
    let mut header = tar::Header::new_gnu();
    header.set_path("zeros").unwrap();
    header.set_size(zeros.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    let mut data = header.as_bytes().to_vec();
    data.extend(&zeros);
    for (name, data) in [("bomb.tar.gz", gzip(&data)), ("bomb.gz", gzip(&zeros))] {
        fs::write(folder.from(name), data).unwrap();
        let report = extract(&mut user, &[folder.from(name)], Some(Path::new(&small)), no_question);
        assert!(report.done.is_empty() && report.problems[0].contains("enough space"), "{:?}", report.problems);
        assert_eq!(
            fs::read_dir(&small).unwrap().filter(|one| one.as_ref().unwrap().file_name() != "lost+found").count(),
            0
        );
    }
    user.check_names(&folder);
}

/// Extracts the archives of other programs in `GGB_ARCHIVES`, and compares with the folder they were made of.
#[test]
#[ignore = "needs GGB_ARCHIVES"]
fn time_archives_of_other_programs() {
    let Ok(given) = std::env::var("GGB_ARCHIVES") else { return };
    let folder = Folder::between("others", false, cfg!(windows));
    let mut user = User::new(&folder);
    let read = |root: &Path| -> Vec<(String, Vec<u8>, SystemTime)> {
        let mut names = tree_names(root);
        names.sort();
        let file = |name: &String| root.join(name);
        let files = names.iter().filter(|name| !file(name).is_dir());
        files
            .map(|name| {
                (name.clone(), fs::read(file(name)).unwrap(), fs::metadata(file(name)).unwrap().modified().unwrap())
            })
            .collect()
    };
    let original = read(&Path::new(&given).join("src"));
    assert!(!original.is_empty());
    for entry in fs::read_dir(&given).unwrap().flatten().filter(|entry| entry.path().is_file()) {
        let start = Instant::now();
        let report = extract(&mut user, &[entry.path()], Some(&folder.to("")), no_question);
        println!("{:?}: {:.2} s, {} files", entry.file_name(), start.elapsed().as_secs_f64(), original.len());
        assert_eq!((report.done, report.problems), (vec![folder.to("src")], vec![]));
        let made = read(&folder.to("src"));
        assert_eq!(made.len(), original.len());
        for (made, original) in made.iter().zip(&original) {
            assert!((&made.0, &made.1) == (&original.0, &original.1), "{} differs", made.0);
            let apart = made.2.max(original.2).duration_since(made.2.min(original.2)).unwrap();
            assert!(apart < Duration::from_secs(3), "{}: the date is {apart:?} off", made.0);
        }
        clear(&folder.to(""));
    }
}

/// What the window would show in an archive, all folders of it, and what is wrong with it.
fn listed(archive: &Path) -> (BTreeMap<String, u64>, Option<String>) {
    let browser = Browser::new(|| {});
    let (mut found, mut problem) = (BTreeMap::new(), None);
    let mut open = vec![archive.to_owned()];
    while let Some(folder) = open.pop() {
        browser.open(Some(folder.clone()));
        let answer = browser.answer_within(Duration::from_secs(20)).unwrap();
        assert!(answer.inside.is_some());
        problem = problem.or(answer.error);
        for row in 0..answer.found.len() {
            let (about, path) = (answer.found.row(row), answer.found.path(row));
            let name = path.strip_prefix(archive).unwrap().to_string_lossy().replace('\\', "/");
            found.insert(name, about.size);
            open.extend(about.is_dir.then_some(path));
        }
    }
    (found, problem)
}

/// The same of a real folder.
fn real(root: &Path) -> BTreeMap<String, u64> {
    let mut found = BTreeMap::new();
    let mut open = vec![root.to_owned()];
    while let Some(folder) = open.pop() {
        for entry in fs::read_dir(folder).unwrap().flatten() {
            let data = entry.metadata().unwrap();
            let name = entry.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            found.insert(name, if data.is_dir() { 0 } else { data.len() });
            open.extend(data.is_dir().then(|| entry.path()));
        }
    }
    found
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn lists_match_what_comes_out() {
    let folder = Folder::new("lists");
    let mut user = User::new(&folder);
    // Some of these are made to do harm, or can't be names on every system.
    let odd = [
        ("a/one.txt", Is::File("one")),
        ("./a//two.txt", Is::File("two")),
        ("a/", Is::Folder),
        ("../out.txt", Is::File("out")),
        ("b/../../out.txt", Is::File("out")),
        ("b/con", Is::File("con")),
        ("b/what?.txt", Is::File("what")),
        ("b/dot.", Is::File("dot")),
        ("last/of/all/", Is::Folder),
    ];
    for (what, things) in [("plain", &PLAIN[..]), ("odd", &odd[..])] {
        let packed = tar(things);
        let archives = [
            ("a.zip", zip(things, CompressionMethod::Deflated, None)),
            ("b.7z", seven(things, None)),
            ("c.tar", packed.clone()),
            ("d.tar.gz", gzip(&packed)),
            ("e.tbz2", bzip2(&packed)),
            ("f.txz", xz(&packed)),
            ("g.tar.zst", zstd::encode_all(&packed[..], 3).unwrap()),
            // Its content is in the list as it says, encrypted or not.
            ("h.zip", zip(things, CompressionMethod::Deflated, Some("secret"))),
        ];
        for (name, data) in archives {
            let archive = folder.from(&format!("{what}-{name}"));
            fs::write(&archive, data).unwrap();
            let into = folder.to(&format!("{what}-{name}-out"));
            fs::create_dir_all(&into).unwrap();
            let report = extract(&mut user, std::slice::from_ref(&archive), Some(&into), |_| Some("secret".into()));
            let (shown, problem) = listed(&archive);
            // Several things get a folder of their own.
            let root = if what == "odd" { report.done[0].clone() } else { into };
            assert_eq!(shown, real(&root), "{what} {name}");
            assert_eq!(problem.is_some(), what == "odd", "{name}: {problem:?}");
        }
    }
    for (name, data) in [("note.txt.gz", gzip(b"some text")), ("note.txt.xz", xz(b"some text"))] {
        fs::write(folder.from(name), data).unwrap();
        assert_eq!(listed(&folder.from(name)).0, BTreeMap::from([("note.txt".into(), 9)]));
    }
    // What is no archive, or a broken one, says so.
    let whole = zip(&PLAIN, CompressionMethod::Deflated, None);
    for (name, data) in [("text.zip", &b"only text"[..]), ("empty.7z", b""), ("half.zip", &whole[..whole.len() / 2])] {
        fs::write(folder.from(name), data).unwrap();
        let (shown, problem) = listed(&folder.from(name));
        assert!(shown.is_empty() && problem.is_some(), "{name}");
    }
    // The first part of a damaged tar is still there.
    fs::write(folder.from("half.tar.gz"), &gzip(&tar(&PLAIN))[..60]).unwrap();
    assert!(listed(&folder.from("half.tar.gz")).1.is_some());
    // A file with something in it, the same file twice, and folders that nobody mentions.
    let twice = [("x", Is::File("1")), ("x/y", Is::File("2")), ("z", Is::File("3")), ("z", Is::File("45"))];
    fs::write(folder.from("twice.tar"), tar(&twice)).unwrap();
    assert_eq!(listed(&folder.from("twice.tar")).0, BTreeMap::from([("x".into(), 1), ("z".into(), 1)]));
    // A real folder with such a name is only a folder.
    fs::create_dir_all(folder.from("real.zip/sub")).unwrap();
    let browser = Browser::new(|| {});
    browser.open(Some(folder.from("real.zip")));
    let answer = browser.answer_within(Duration::from_secs(20)).unwrap();
    assert!(answer.inside.is_none() && answer.error.is_none() && answer.found.len() == 1);
}

/// A folder for each of very many files, which a small archive can ask for, and the time for many real ones.
#[test]
#[ignore = "large and slow"]
fn time_large_lists() {
    let folder = Folder::new("large-lists");
    let deep = "d/".repeat(150);
    let mut tar =
        tar::Builder::new(zstd::Encoder::new(File::create(folder.0.join("deep.tar.zst")).unwrap(), 1).unwrap());
    for number in 0..100_000 {
        let mut header = tar::Header::new_gnu();
        header.set_size(0);
        tar.append_data(&mut header, format!("{number}/{deep}x"), &[][..]).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();
    let mut zip = ZipWriter::new(std::io::BufWriter::new(File::create(folder.0.join("many.zip")).unwrap()));
    for number in 0..200_000 {
        zip.start_file(format!("folder {}/file {number}.txt", number % 1000), SimpleFileOptions::default()).unwrap();
        zip.write_all(b"some text").unwrap();
    }
    zip.finish().unwrap();
    for name in ["deep.tar.zst", "many.zip"] {
        let browser = Browser::new(|| {});
        let start = Instant::now();
        browser.open(Some(folder.0.join(name)));
        let answer = browser.answer_within(Duration::from_secs(60)).unwrap();
        let memory = ggb_app::process::memory() >> 20;
        println!("{name}: {} in {:.2?}, {memory} MB, {:?}", answer.found.len(), start.elapsed(), answer.error);
        // Leaving stops it.
        drop(browser);
    }
}
