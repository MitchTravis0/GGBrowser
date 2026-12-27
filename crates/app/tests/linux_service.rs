//! Asks a real service about real files, the way the window does. Needs root, so `scripts/linux-tests.sh` runs it.
#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ggb_app::search::{Answer, Searcher, Source, Wanted};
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
        pipe: socket,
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

    // Through a link, and in a folder on a drive that the service doesn't know.
    searcher.ask(in_place(Some(&folder.join("link")), "apptest"));
    wait(&searcher, "through a link", |answer| answer.total == 1);
    searcher.ask(in_place(Some(&drive.join("covered")), "drive"));
    let answer = wait(&searcher, "on another drive", |answer| answer.total == 1);
    assert_eq!(answer.found.row(0).name, "on another drive");
    drop(service);
    fs::remove_dir_all(folder).unwrap();
}
