//! Asks a real service about real files, the way the window does. Needs a drive whose journal this account may
//! read, so it only runs when told where:
//!
//! `GGB_TEST_FOLDER=G:\new-folder cargo test -p ggb-app --features own-service -- --ignored --nocapture`
#![cfg(windows)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use std::{env, fs};

use ggb_app::folder::Browser;
use ggb_app::search::{Answer, Found, Searcher, Source, Wanted};
use ggb_app::twins::{Finder, Wish};
use ggb_bench::follow::scan_folder;
use ggb_core::{By, Order};
use ggb_platform::Scan;
use ggb_service::client::{Client, RunBy};
use ggb_service::{Service, Settings};

struct Test {
    root: PathBuf,
    pipe: String,
}

impl Test {
    /// Indexes only the test folder, slowly, so that there is time to see it happen.
    fn service(&self) -> Service {
        let root = self.root.clone();
        let scan = move || -> Scan {
            let scan = scan_folder(&root);
            Box::new(move |drive| {
                std::thread::sleep(Duration::from_millis(1500));
                scan(drive)
            })
        };
        let drive = self.root.to_str().unwrap()[..2].to_owned();
        Service::start(Settings {
            pipe: self.pipe.clone(),
            data: self.root.with_extension("data"),
            drives: vec![(drive, Box::new(scan))],
            make_journal: None,
            log: Box::new(|line| println!("  service: {line}")),
        })
        .unwrap()
    }

    /// What a search for `word` in the test folder should list.
    fn real(&self, word: &str) -> BTreeSet<String> {
        let files = fs::read_dir(&self.root).unwrap().map(|file| file.unwrap().file_name().into_string().unwrap());
        files.filter(|name| name.contains(word)).collect()
    }
}

impl Drop for Test {
    fn drop(&mut self) {
        for made in [self.root.clone(), self.root.with_extension("data")] {
            let _ = fs::remove_dir_all(made);
        }
    }
}

fn everywhere(text: &str) -> Wanted {
    Wanted { place: None, text: text.into(), ..Wanted::default() }
}

fn names(answer: &Answer) -> Vec<String> {
    (0..answer.found.len()).map(|row| answer.found.row(row).name).collect()
}

/// Waits for an answer that fits, and says how long it took.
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

fn wait_for_notice(searcher: &Searcher, part: Option<&str>) {
    let start = Instant::now();
    loop {
        let notice = searcher.notice();
        let fits = match part {
            Some(part) => notice.as_ref().is_some_and(|notice| notice.contains(part)),
            None => notice.is_none(),
        };
        if fits {
            println!("notice {notice:?}: after {:.0} ms", start.elapsed().as_secs_f64() * 1e3);
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(15), "instead of {part:?}: {notice:?}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// All groups, as the names of the files in them. The service makes the list, and the app compares.
fn twins(source: Source, place: Option<PathBuf>, ready: usize) -> Vec<Vec<String>> {
    let start = Instant::now();
    // Changes take a moment until they are in the index.
    loop {
        let wish = Wish { place: place.clone(), smallest: 1 << 20, with_system: false };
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
#[ignore = "needs GGB_TEST_FOLDER"]
fn finds_real_files() {
    let root = PathBuf::from(env::var("GGB_TEST_FOLDER").expect("set GGB_TEST_FOLDER to a new folder"));
    fs::create_dir(&root).unwrap();
    let test = Test { root, pipe: format!(r"\\.\pipe\ggbrowser-app-{}", std::process::id()) };
    let file = |name: &str| test.root.join(name);
    for i in 0..1500 {
        fs::write(file(&format!("apptest many {i}.txt")), "x").unwrap();
    }
    fs::write(file("apptest one.pdf"), "0123456789").unwrap();

    // Nothing is there yet, and nothing breaks.
    let searcher = Searcher::start(Source::Service(test.pipe.clone()), || {});
    wait_for_notice(&searcher, Some("isn't running"));
    searcher.ask(everywhere("\"apptest one\""));
    std::thread::sleep(Duration::from_millis(300));
    assert!(searcher.answer().is_none());

    // It gets by itself from no service to results.
    let service = test.service();
    wait_for_notice(&searcher, Some("Still indexing"));
    // The setup screen says the same.
    use ggb_app::setup::{State, drives_of};
    assert_eq!(drives_of(&test.pipe).unwrap()[0].state, State::Reading(None));
    let answer = wait(&searcher, "first result", |answer| answer.total == 1);
    let row = answer.found.row(0);
    assert_eq!((&*row.name, row.size, row.is_dir), ("apptest one.pdf", 10, false));
    assert_eq!(Path::new(&row.folder), test.root);
    let modified = fs::metadata(file("apptest one.pdf")).unwrap().modified().unwrap();
    assert_eq!(row.modified, Some(modified.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64));
    wait_for_notice(&searcher, None);

    assert_eq!(drives_of(&test.pipe).unwrap()[0].state, State::Ready);

    // The best come first, and then all, in the same order.
    searcher.ask(everywhere("\"apptest many\""));
    let first = wait(&searcher, "best 1,000", |answer| answer.wanted.text.contains("many"));
    assert_eq!((first.found.len(), first.rows, first.total), (1000, 1500, 1500));
    let all = wait(&searcher, "all 1,500", |answer| answer.found.len() > 1000);
    assert_eq!((all.found.len(), all.rows, all.total), (1500, 1500, 1500));
    assert_eq!(names(&all)[..1000], names(&first));
    assert_eq!(names(&all).into_iter().collect::<BTreeSet<_>>(), test.real("apptest many"));

    // Only inside one folder.
    fs::create_dir(file("app sub")).unwrap();
    fs::write(file("app sub").join("apptest one inside.txt"), "").unwrap();
    searcher.ask(Wanted { place: Some(file("app sub")), text: "apptest one".into(), ..Wanted::default() });
    let inside = wait(&searcher, "inside a folder", |answer| answer.total > 0);
    assert_eq!(names(&inside), ["apptest one inside.txt"]);
    assert_eq!(inside.found.path(0), file("app sub").join("apptest one inside.txt"));
    searcher.ask(Wanted { place: Some("Q:\\".into()), text: "apptest".into(), ..Wanted::default() });
    let gone = wait(&searcher, "a drive without an index", |answer| answer.error.is_some());
    assert!(gone.error.unwrap().contains("read this folder"));
    searcher.ask(everywhere("\"apptest one\""));
    wait_for_notice(&searcher, None);

    // Changes show up while the results are on the screen.
    let has = |name: &'static str| move |answer: &Answer| names(answer).iter().any(|found| found == name);
    searcher.ask(everywhere("appnew"));
    wait(&searcher, "nothing found", |answer| answer.total == 0);
    for _ in 0..3 {
        fs::write(file("appnew.txt"), "").unwrap();
        wait(&searcher, "new file", has("appnew.txt"));
        fs::rename(file("appnew.txt"), file("appnew renamed.txt")).unwrap();
        wait(&searcher, "renamed file", has("appnew renamed.txt"));
        fs::remove_file(file("appnew renamed.txt")).unwrap();
        wait(&searcher, "deleted file", |answer| answer.total == 0);
    }

    // In the background it rests, and catches up afterwards.
    searcher.set_in_front(false);
    std::thread::sleep(Duration::from_millis(1100));
    searcher.answer();
    fs::write(file("appnew.txt"), "").unwrap();
    std::thread::sleep(Duration::from_secs(4));
    assert!(searcher.answer().is_none(), "it searched in the background");
    searcher.set_in_front(true);
    wait(&searcher, "back in front", has("appnew.txt"));

    // What takes space, down to a deleted file.
    let space = |place: PathBuf| Wanted { place: Some(place), space: true, ..Wanted::default() };
    fs::write(file("app sub").join("large.bin"), vec![1; 300_000]).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    searcher.ask(space(test.root.clone()));
    let sums = wait(&searcher, "what takes space", |answer| answer.wanted.space);
    assert_eq!((&*sums.found.row(0).name, sums.found.path(0)), ("app sub", file("app sub")));
    let Found::InSpace(shown) = &sums.found else { panic!("something else") };
    let count = fs::read_dir(&test.root).unwrap().filter(|one| one.as_ref().unwrap().path().is_file()).count() + 2;
    assert_eq!(shown.total().1, count as u64);
    assert!(shown.row(0).used >= 300_000 && shown.row(0).size == 300_000, "{:?}", shown.row(0));
    fs::remove_file(file("app sub").join("large.bin")).unwrap();
    searcher.ask(space(test.root.clone()));
    wait(
        &searcher,
        "without the deleted file",
        |answer| matches!(&answer.found, Found::InSpace(space) if space.total().1 == count as u64 - 1),
    );
    searcher.ask(Wanted { space: true, ..Wanted::default() });
    let drives = wait(&searcher, "all drives", |answer| answer.wanted.place.is_none() && answer.wanted.space);
    assert_eq!((drives.found.len(), drives.found.path(0)), (1, test.root.ancestors().last().unwrap().to_owned()));
    assert!(drives.found.is_top());
    searcher.ask(space(file("not there")));
    wait(&searcher, "a missing folder", |answer| answer.error.as_ref().is_some_and(|why| why.contains("in the index")));
    searcher.ask(space("Q:\\".into()));
    wait(&searcher, "a missing drive", |answer| {
        answer.error.as_ref().is_some_and(|why| why.contains("read this folder"))
    });

    // Files with the same content.
    fs::create_dir(file("app twins")).unwrap();
    make_twins(&file("app twins"));
    let source = Source::Service(test.pipe.clone());
    assert_eq!(twins(source.clone(), Some(test.root.clone()), 1), [["twin a", "twin b"]]);
    fs::remove_file(file("app twins").join("twin b")).unwrap();
    assert!(twins(source, Some(test.root.clone()), 0).is_empty());
    fs::remove_dir_all(file("app twins")).unwrap();

    searcher.ask(everywhere("size:huge"));
    let wrong = wait(&searcher, "wrong search", |answer| answer.error.is_some());
    assert!(wrong.error.unwrap().contains("needs a size"));

    // The list of a folder has the sizes of those in it, also after a change.
    let by_size = Order::new(By::Size, true);
    let browser = Browser::with(Arc::default(), Some(Source::Service(test.pipe.clone())), || {});
    browser.sort(by_size);
    browser.open(Some(test.root.clone()));
    let wait_for_size = |what: &str, size: Option<u64>| {
        let start = Instant::now();
        loop {
            if let Some(answer) = browser.answer_within(Duration::from_millis(50)) {
                let row = answer.found.row(0);
                if (&*row.name, row.inside) == ("app sub", size) {
                    return println!("{what}: after {:.0} ms", start.elapsed().as_secs_f64() * 1e3);
                }
            }
            assert!(start.elapsed() < Duration::from_secs(15), "{what}: never");
        }
    };
    // Its only file is empty, which is still known.
    wait_for_size("size of a folder", Some(0));
    fs::write(file("app sub").join("more.bin"), vec![1; 70_000]).unwrap();
    wait_for_size("new size of a folder", Some(70_000));
    fs::remove_file(file("app sub").join("more.bin")).unwrap();
    wait_for_size("old size of a folder", Some(0));

    // The service stops and comes back, while a file changes in between.
    searcher.ask(everywhere("appnew"));
    wait(&searcher, "right search", has("appnew.txt"));
    drop(service);
    wait_for_size("no size without a service", None);
    wait_for_notice(&searcher, Some("isn't running"));
    fs::write(file("appnew second.txt"), "").unwrap();
    let service = test.service();
    wait(&searcher, "after a restart", has("appnew second.txt"));
    wait_for_size("size after a restart", Some(0));
    drop(browser);
    wait_for_notice(&searcher, None);

    // Another window, when this user has all the connections allowed already.
    let mut others = Vec::new();
    while others.len() < 15 {
        others.push(Client::connect(&test.pipe, RunBy::AlsoThisAccount).unwrap());
    }
    let second = Searcher::start(Source::Service(test.pipe.clone()), || {});
    second.ask(everywhere("appnew"));
    wait_for_notice(&second, Some("too many"));
    drop(others);
    wait(&second, "with a free connection", has("appnew.txt"));
    wait_for_notice(&second, None);
    drop(service);
}

/// With a service that runs, the window doesn't offer setup by itself, but the user can ask for it.
#[test]
fn setting_up_again() {
    use eframe::egui;
    use ggb_app::setup::StandIn;
    use ggb_app::window::{Options, Window};

    let data = env::temp_dir().join(format!("ggb-again-{}", std::process::id()));
    let pipe = format!(r"\\.\pipe\ggbrowser-again-{}", std::process::id());
    let service = Service::start(Settings {
        pipe: pipe.clone(),
        data: data.clone(),
        drives: Vec::new(),
        make_journal: None,
        log: Box::new(|_| {}),
    })
    .unwrap();
    use egui::{Event, Key, Modifiers};
    let ctx = egui::Context::default();
    let options = Options {
        source: Some(Source::Service(pipe.clone())),
        setup: Some(std::sync::Arc::new(StandIn::new(Vec::new(), Duration::ZERO))),
        ..Options::default()
    };
    let mut window = Window::new(options, &ctx);
    // Long enough to find out that there is a service.
    let mut frames = |events: Vec<Event>, count| {
        let mut events = Some(events);
        for _ in 0..count {
            let input =
                egui::RawInput { events: events.take().unwrap_or_default(), focused: true, ..Default::default() };
            ctx.run_ui(input, |ui| window.show(ui)).drop_without_applying_deltas();
            std::thread::sleep(Duration::from_millis(10));
        }
        window.is_welcome()
    };
    let key = |key, modifiers| {
        vec![
            Event::ModifiersChanged(modifiers),
            Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers },
            Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers },
        ]
    };
    assert!(!frames(Vec::new(), 100));
    for action in ["update search", "remove search"] {
        frames(key(Key::K, Modifiers::CTRL | Modifiers::COMMAND), 3);
        frames(vec![Event::ModifiersChanged(Modifiers::NONE), Event::Text(action.into())], 3);
        assert!(frames(key(Key::Enter, Modifiers::NONE), 100), "{action}");
    }
    drop(service);
    fs::remove_dir_all(data).unwrap();
}
