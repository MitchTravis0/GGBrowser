//! Asks a real service about real files, the way the window does. Needs root, so `scripts/linux-tests.sh` runs it.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ggb_app::folder::Browser;
use ggb_app::search::{Answer, Searcher, Source, Wanted};
use ggb_app::twins::{Finder, Wish};
use ggb_service::{Service, Settings};

fn wait(searcher: &Searcher, what: &str, fits: impl Fn(&Answer) -> bool) -> Answer {
    let start = Instant::now();
    loop {
        if let Some(answer) = searcher.answer()
            && fits(&answer)
        {
            println!("{what}: after {:.0} ms", start.elapsed().as_secs_f64() * 1e3);
            return answer;
        }
        assert!(start.elapsed() < Duration::from_secs(15), "{what}: never, notice {:?}", searcher.notice());
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// All groups, as the names of the files in them. The service makes the list, and the app compares.
fn twins(source: Source, place: Option<PathBuf>, ready: usize) -> Vec<Vec<String>> {
    let start = Instant::now();
    // Changes take a moment until they are in the index.
    loop {
        // The drive for this test is mounted below /var, where files belong to the system.
        let wish = Wish { place: place.clone(), smallest: 1 << 20, with_system: true };
        let finder = Finder::start(wish, source.clone(), Default::default(), || {});
        while !finder.progress().is_finished {
            assert!(start.elapsed() < Duration::from_secs(20), "duplicates: never");
            std::thread::sleep(Duration::from_millis(1));
        }
        let progress = finder.progress();
        assert!(progress.problem.is_none(), "{:?}", progress.problem);
        let name = |twin: &ggb_app::twins::Twin| twin.path.file_name().unwrap().to_str().unwrap().to_owned();
        let groups: Vec<Vec<_>> = finder.take().iter().map(|group| group.files.iter().map(name).collect()).collect();
        if groups.len() == ready {
            println!("duplicates: after {:.0} ms", start.elapsed().as_secs_f64() * 1e3);
            return groups;
        }
        assert!(start.elapsed() < Duration::from_secs(15), "{groups:?}");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Three of the same size, of which two are the same.
fn make_twins(folder: &Path) {
    for (name, last) in [("twin a", 1), ("twin b", 1), ("twin c", 2)] {
        let mut content = vec![7; 3 << 20];
        *content.last_mut().unwrap() = last;
        fs::write(folder.join(name), content).unwrap();
    }
}

#[test]
#[ignore = "needs root and a drive made for it"]
fn finds_real_files() {
    let drive = PathBuf::from(std::env::var_os("GGB_LINUX_DRIVE").expect("run scripts/linux-tests.sh"));
    let folder = std::env::temp_dir().join(format!("ggb-app-{}", std::process::id()));
    fs::create_dir(&folder).unwrap();
    let socket = folder.join("run/socket").to_str().unwrap().to_owned();
    fs::create_dir(drive.join("inner")).unwrap();
    for i in 0..1500 {
        fs::write(drive.join(format!("inner/apptest {i}.txt")), "x").unwrap();
    }
    std::os::unix::fs::symlink(drive.join("inner"), folder.join("link")).unwrap();
    let in_place = |place: Option<&Path>, text: &str| Wanted {
        place: place.map(Path::to_owned),
        text: text.into(),
        ..Wanted::default()
    };

    // Without a service, only the open folder can be searched.
    let searcher = Searcher::start(Source::Service(socket.clone()), || {});
    searcher.ask(in_place(Some(&drive.join("inner")), "\"apptest 77.txt\""));
    wait(&searcher, "without a service", |answer| answer.total == 1);
    assert_eq!(searcher.is_missing(), Some(true));

    let service = Service::start(Settings {
        pipe: socket.clone(),
        data: folder.join("data"),
        drives: vec![(drive.to_str().unwrap().into(), ())],
        log: Box::new(|line| println!("  service: {line}")),
    })
    .unwrap();
    let start = Instant::now();
    while searcher.is_missing() != Some(false) {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }
    searcher.ask(in_place(None, "apptest"));
    let answer = wait(&searcher, "everywhere", |answer| answer.total == 1500 && answer.found.len() == 1500);
    let row = answer.found.row(0);
    assert_eq!((Path::new(&row.folder), row.size), (&*drive.join("inner"), 1));
    assert_eq!(answer.found.path(0), drive.join("inner").join(&row.name));

    // It stays current.
    fs::write(drive.join("inner/apptest new.txt"), "x").unwrap();
    wait(&searcher, "a new file", |answer| answer.total == 1501);
    fs::remove_dir_all(drive.join("inner")).unwrap();
    wait(&searcher, "all deleted", |answer| answer.total == 0);
    fs::create_dir(drive.join("inner")).unwrap();
    fs::write(drive.join("inner/apptest again"), "x").unwrap();

    // Files with the same content, in a folder and on all drives.
    make_twins(&drive.join("inner"));
    let source = Source::Service(socket.clone());
    assert_eq!(twins(source.clone(), Some(drive.join("inner")), 1), [["twin a", "twin b"]]);
    assert_eq!(twins(source.clone(), None, 1), [["twin a", "twin b"]]);
    for name in ["twin a", "twin b", "twin c"] {
        fs::remove_file(drive.join("inner").join(name)).unwrap();
    }
    assert!(twins(source, None, 0).is_empty());

    // The list of a folder has the sizes of those in it, also through a link.
    fs::create_dir(drive.join("inner/sub")).unwrap();
    fs::write(drive.join("inner/sub/some"), vec![1; 5000]).unwrap();
    let browser = Browser::with(Arc::default(), Some(Source::Service(socket)), || {});
    browser.open(Some(folder.join("link")));
    let start = Instant::now();
    while browser
        .answer_within(Duration::from_millis(50))
        .is_none_or(|answer| answer.found.is_empty() || answer.found.row(0).inside != Some(5000))
    {
        assert!(start.elapsed() < Duration::from_secs(15), "no size of a folder");
    }

    // Through a link, and in a folder on a drive that the service doesn't know.
    searcher.ask(in_place(Some(&folder.join("link")), "apptest"));
    let in_link = Some(folder.join("link"));
    wait(&searcher, "through a link", |answer| answer.wanted.place == in_link && answer.total == 1);
    searcher.ask(in_place(Some(&drive.join("covered")), "drive"));
    let covered = Some(drive.join("covered"));
    let answer = wait(&searcher, "on another drive", |answer| answer.wanted.place == covered && answer.total == 1);
    assert_eq!(answer.found.row(0).name, "on another drive");
    drop(service);
    fs::remove_dir_all(folder).unwrap();
}
