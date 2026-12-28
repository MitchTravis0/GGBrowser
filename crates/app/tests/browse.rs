//! Uses the window without a screen: keys and clicks go in, and the list has to match the real folders.
//!
//! Set `GGB_BROWSE_FOLDER` to an existing folder to try another drive.

mod common;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{env, fs, io};

use eframe::egui::accesskit::{Live, Role};
use eframe::egui::{self, Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, pos2, vec2};
use ggb_app::clipboard::{Clipboard, Content, Files};
use ggb_app::desktop::Desktop;
use ggb_app::drag::{Back, Dropped, Ended, Outside, Over};
use ggb_app::folder::Browser;
use ggb_app::open::Owner;
use ggb_app::pack::Format;
use ggb_app::search::{Found, Source};
use ggb_app::setup::{Answer, Installer, Progress, StandIn};
use ggb_app::trash::{self, Chosen};
use ggb_app::twins;
use ggb_app::unfinished::List;
use ggb_app::updates::{self, Package, Version};
use ggb_app::window::guide::Tab;
use ggb_app::window::{Do, Options, ROW, Window};
use ggb_core::{By, Entry, IndexBuilder, Order};

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let base = env::var("GGB_BROWSE_FOLDER").unwrap_or_else(|_| env!("CARGO_TARGET_TMPDIR").into());
        let path = std::path::absolute(base).unwrap().join(format!("target-browse-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        common::purge_all(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Points to try, one below the other. A click on a title would sort the list.
fn below_titles(user: &mut User) -> impl Iterator<Item = Pos2> + use<> {
    let top = user.find_text("Name").y as i32 + 12;
    (top..top + 170).map(|y| pos2(500.0, y as f32))
}

struct User {
    window: Window,
    ctx: egui::Context,
    start: Instant,
    /// Files that were opened, if only in pretence.
    opened: Arc<Mutex<Vec<PathBuf>>>,
}

impl User {
    /// Clicks on a button with this text, or fails if there is none.
    fn click_text(&mut self, text: &str) {
        let at = self.find_text(text);
        self.mouse(at, PointerButton::Primary);
    }

    /// Scrolling takes a moment, so it may only show up then.
    #[track_caller]
    fn find_text(&mut self, text: &str) -> Pos2 {
        let start = Instant::now();
        loop {
            if let Some(at) = self.see_text(text) {
                return at;
            }
            assert!(start.elapsed() < Duration::from_secs(2), "no {text}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn see_text(&mut self, text: &str) -> Option<Pos2> {
        let input = RawInput { time: Some(self.start.elapsed().as_secs_f64()), focused: true, ..RawInput::default() };
        let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 700.0)));
        let output = self.ctx.run_ui(RawInput { screen_rect, ..input }, |ui| self.window.show(ui));
        let at = output.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(shape) if shape.galley.text() == text => Some(shape.visual_bounding_rect().center()),
            _ => None,
        });
        output.drop_without_applying_deltas();
        at
    }

    fn new(folder: Option<PathBuf>) -> Self {
        // Nobody has a service with that name, so there are no search results.
        Self::with_source(folder, Source::Service(r"\\.\pipe\ggbrowser-not-there".into()))
    }

    fn with_source(folder: Option<PathBuf>, source: Source) -> Self {
        Self::with(folder, source, None)
    }

    fn with(folder: Option<PathBuf>, source: Source, clipboard: Option<Rc<dyn Clipboard>>) -> Self {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let list = opened.clone();
        let opener = move |file: &Path, _| {
            list.lock().unwrap().push(file.to_owned());
            if file.ends_with("broken.txt") { Err(io::Error::other("out of order")) } else { Ok(true) }
        };
        // Never the real one of this account.
        let lists = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lists");
        let ctx = egui::Context::default();
        let window = Window::new(
            Options {
                source: Some(source),
                folder,
                opener: Some(Arc::new(opener)),
                lists: Some(lists),
                clipboard,
                ..Options::default()
            },
            &ctx,
        );
        let mut user = Self { window, ctx, start: Instant::now(), opened };
        user.wait("the first list", |window| window.shown().is_some());
        user
    }

    fn frame(&mut self, mut events: Vec<Event>) {
        let modifiers = events.iter().find_map(|event| match event {
            Event::Key { modifiers, .. } => Some(*modifiers),
            _ => None,
        });
        events.insert(0, Event::ModifiersChanged(modifiers.unwrap_or_default()));
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 700.0))),
            time: Some(self.start.elapsed().as_secs_f64()),
            focused: true,
            events,
            ..RawInput::default()
        };
        self.ctx.run_ui(input, |ui| self.window.show(ui)).drop_without_applying_deltas();
    }

    fn wait(&mut self, what: &str, done: impl Fn(&Window) -> bool) {
        let start = Instant::now();
        loop {
            self.frame(Vec::new());
            if done(&self.window) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "{what} never came: {}", self.window.status());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn press(&mut self, key: Key, modifiers: Modifiers) {
        for pressed in [true, false] {
            self.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }]);
        }
        self.settle();
    }

    fn settle(&mut self) {
        self.wait("a list", |window| window.shown().is_some() || !window.text.is_empty() || window.has_twins_open());
        self.frame(Vec::new());
    }

    fn type_text(&mut self, text: &str) {
        self.frame(vec![Event::Text(text.into())]);
    }

    fn mouse(&mut self, at: Pos2, button: PointerButton) {
        for pressed in [true, false] {
            let modifiers = Modifiers::NONE;
            self.frame(vec![Event::PointerMoved(at), Event::PointerButton { pos: at, button, pressed, modifiers }]);
        }
    }

    fn names(&self) -> Vec<String> {
        let found = &self.window.shown().unwrap().found;
        (0..found.len()).map(|row| found.row(row).name).collect()
    }

    fn selected(&self) -> Option<String> {
        self.window.selected().map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
    }

    /// Compares with the drive.
    fn check(&self, folder: &Path) {
        assert_eq!(self.window.place(), Some(folder));
        let found = &self.window.shown().unwrap().found;
        assert!(matches!(found, Found::InFolder(..)));
        let listed: BTreeSet<_> = (0..found.len()).map(|row| found.path(row)).collect();
        // From the list of the folder, because the dates of folders in it can be a moment behind.
        let entries = fs::read_dir(folder).unwrap().map(|entry| entry.unwrap());
        let real: BTreeMap<_, _> = entries.map(|entry| (entry.path(), entry.metadata().unwrap())).collect();
        assert!(listed.iter().eq(real.keys()), "{listed:?} {:?}", real.keys());
        for row in 0..found.len() {
            let (path, row) = (found.path(row), found.row(row));
            let data = &real[&path];
            assert_eq!((row.is_dir, row.size), (data.is_dir(), if data.is_dir() { 0 } else { data.len() }), "{path:?}");
            let modified = data.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
            assert_eq!(row.modified, Some(modified as i64), "{path:?}");
        }
    }
}

const NONE: Modifiers = Modifiers::NONE;
const ALT: Modifiers = Modifiers::ALT;

/// `a` with `a/b` in it and a few files, and 200 more files next to it.
fn make(root: &Path) {
    fs::create_dir_all(root.join("a/b")).unwrap();
    fs::create_dir(root.join("c")).unwrap();
    for (file, size) in [("a/one.txt", 1), ("a/two.txt", 2000), ("a/b/deep.txt", 3)] {
        fs::write(root.join(file), vec![b'x'; size]).unwrap();
    }
    for i in 1..=200 {
        fs::write(root.join(format!("file {i}.txt")), "").unwrap();
    }
}

#[test]
fn keys_and_history() {
    let folder = Folder::new("keys");
    let root = folder.0.clone();
    make(&root);
    let mut user = User::new(Some(root.clone()));
    user.check(&root);
    assert_eq!(user.names()[..4], ["a", "c", "file 1.txt", "file 2.txt"]);
    assert_eq!(user.window.status(), "2 folders, 200 files");

    // Down to `a`, and into it.
    user.press(Key::ArrowDown, NONE);
    assert_eq!(user.selected().as_deref(), Some("a"));
    user.press(Key::Enter, NONE);
    user.check(&root.join("a"));
    assert_eq!((user.names(), user.selected()), (vec!["b".into(), "one.txt".into(), "two.txt".into()], None));

    // A file opens, and the folder stays.
    for _ in 0..2 {
        user.press(Key::ArrowDown, NONE);
    }
    user.press(Key::Enter, NONE);
    user.wait("the file", |window| !window.status().starts_with("Opening"));
    assert_eq!(*user.opened.lock().unwrap(), [root.join("a/one.txt")]);
    user.check(&root.join("a"));
    user.press(Key::ArrowUp, NONE);
    user.press(Key::Enter, NONE);
    user.check(&root.join("a/b"));

    // Back has the selection as it was, and forward goes in again.
    user.press(Key::ArrowLeft, ALT);
    user.check(&root.join("a"));
    assert_eq!(user.selected().as_deref(), Some("b"));
    user.press(Key::ArrowRight, ALT);
    user.check(&root.join("a/b"));
    user.press(Key::ArrowRight, ALT);
    user.check(&root.join("a/b"));

    // Up selects the folder it came from, also with Backspace in the empty box.
    user.press(Key::ArrowUp, ALT);
    user.check(&root.join("a"));
    assert_eq!(user.selected().as_deref(), Some("b"));
    user.press(Key::Backspace, NONE);
    user.check(&root);
    assert_eq!(user.selected().as_deref(), Some("a"));

    // Backspace with text only deletes, and holding it stops there.
    user.type_text("xy");
    user.press(Key::Backspace, NONE);
    assert_eq!(user.window.text, "x");
    for pressed in [true, true, true, false] {
        let key = Key::Backspace;
        user.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: NONE }]);
    }
    assert_eq!(user.window.text, "");
    user.settle();
    user.check(&root);

    // Escape ends a search.
    user.type_text("something");
    assert!(user.window.shown().is_none());
    user.press(Key::Escape, NONE);
    user.check(&root);

    // Up to the drives, and a typed path.
    for _ in 0..root.ancestors().count() {
        user.press(Key::ArrowUp, ALT);
    }
    assert_eq!(user.window.place(), None);
    let drives = user.names();
    assert!(drives.contains(&if cfg!(windows) { "C:".into() } else { "/".to_owned() }), "{drives:?}");
    user.type_text(root.join("c").to_str().unwrap());
    user.press(Key::Enter, NONE);
    user.wait("the typed folder", |window| window.shown().is_some());
    user.check(&root.join("c"));
    assert_eq!(user.window.status(), "This folder is empty");

    // All the way back to the start.
    for _ in 0..30 {
        user.press(Key::ArrowLeft, ALT);
    }
    user.check(&root);
}

#[test]
fn mouse_and_scrolling() {
    let folder = Folder::new("mouse");
    let root = folder.0.clone();
    make(&root);
    let mut user = User::new(Some(root.clone()));
    // The rows begin somewhere below the box. Look for the first one.
    let first = below_titles(&mut user).find(|at| {
        user.mouse(*at, PointerButton::Primary);
        user.selected().as_deref() == Some("a")
    });
    let first = first.expect("no row can be clicked") + vec2(0.0, 10.0);
    // So that the next click isn't the second half of a double click.
    let pause = || std::thread::sleep(Duration::from_millis(700));
    pause();
    user.mouse(first, PointerButton::Primary);
    user.check(&root);
    user.mouse(first, PointerButton::Primary);
    user.settle();
    user.check(&root.join("a"));
    user.mouse(first, PointerButton::Extra1);
    user.settle();
    user.check(&root);
    user.mouse(first, PointerButton::Extra2);
    user.settle();
    user.check(&root.join("a"));
    user.mouse(first, PointerButton::Extra1);
    user.settle();

    // Scroll down, open a folder from there, and come back to the same rows.
    user.window.scroll_to = Some(100.0);
    user.frame(Vec::new());
    pause();
    user.mouse(first, PointerButton::Primary);
    let there = user.selected();
    assert_eq!(there.as_deref(), Some("file 99.txt"));
    user.window.open(Some(root.join("a")), None);
    user.settle();
    user.check(&root.join("a"));
    pause();
    user.mouse(first, PointerButton::Primary);
    assert_eq!(user.selected().as_deref(), Some("b"), "a new folder starts at the top");
    user.press(Key::ArrowLeft, ALT);
    assert_eq!(user.selected(), there);
    pause();
    user.mouse(first, PointerButton::Primary);
    assert_eq!(user.selected(), there, "it scrolled somewhere else");
}

#[test]
fn follows_changes() {
    let folder = Folder::new("changes");
    let root = folder.0.join("inside");
    fs::create_dir(&root).unwrap();
    make(&root);
    let mut user = User::new(Some(root.join("a")));
    for _ in 0..3 {
        user.press(Key::ArrowDown, NONE);
    }
    assert_eq!(user.selected().as_deref(), Some("two.txt"));
    let start = Instant::now();
    fs::write(root.join("a/new.txt"), "12345").unwrap();
    fs::remove_file(root.join("a/one.txt")).unwrap();
    fs::write(root.join("a/before.txt"), "").unwrap();
    user.wait("the changes", |window| window.shown().is_some_and(|answer| answer.found.len() == 4));
    // Usually about a second. While other tests keep the drive busy, the window looks less often, on purpose.
    assert!(start.elapsed() < Duration::from_secs(6));
    println!("changes showed after {:?}", start.elapsed());
    user.check(&root.join("a"));
    assert_eq!(user.selected().as_deref(), Some("two.txt"));

    // Nothing keeps the open folder from being renamed, as open folders do on Windows.
    fs::rename(&root, folder.0.join("renamed")).unwrap();
    user.wait("the error", |window| window.status().contains("doesn't exist"));
    fs::rename(folder.0.join("renamed"), &root).unwrap();
    user.wait("the folder again", |window| window.shown().is_some_and(|answer| answer.found.len() == 4));
}

#[test]
fn opening_files() {
    let folder = Folder::new("open");
    let root = folder.0.clone();
    fs::create_dir(root.join("sub")).unwrap();
    for name in ["broken.txt", "fine.txt"] {
        fs::write(root.join(name), "").unwrap();
    }
    let mut user = User::new(Some(root.clone()));
    let opened = user.opened.clone();
    let count = || opened.lock().unwrap().len();
    user.press(Key::ArrowDown, NONE);
    user.press(Key::ArrowDown, NONE);
    user.press(Key::Enter, NONE);
    user.wait("the error", |window| window.status() == "Can't open broken.txt: out of order");
    user.press(Key::ArrowDown, NONE);
    assert_eq!(user.window.status(), "1 folder, 2 files");

    // Holding Enter opens it once.
    for pressed in [true, true, true, true, false] {
        let key = Key::Enter;
        user.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: NONE }]);
    }
    std::thread::sleep(Duration::from_millis(50));
    user.settle();
    assert_eq!(opened.lock().unwrap()[1..], [root.join("fine.txt")]);
    assert_eq!(user.window.status(), "1 folder, 2 files");

    // With the mouse, only the second click opens it.
    let row = below_titles(&mut user).find(|at| {
        user.mouse(*at, PointerButton::Primary);
        user.selected().as_deref() == Some("sub")
    });
    // Two rows further down.
    let row = row.unwrap() + vec2(0.0, 2.0 * ROW + 10.0);
    std::thread::sleep(Duration::from_millis(700));
    let before = count();
    user.mouse(row, PointerButton::Primary);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!((count(), user.selected().as_deref()), (before, Some("fine.txt")));
    user.mouse(row, PointerButton::Primary);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(count(), before + 1);

    // A new file moves the others down between the clicks. Then the second click opens nothing.
    // Long enough that the clicks before don't make it a triple click.
    std::thread::sleep(Duration::from_secs(3));
    user.mouse(row, PointerButton::Primary);
    // So that waiting for the file isn't too long for a double click.
    user.ctx.options_mut(|options| options.input_options.max_double_click_delay = 1.4);
    fs::write(root.join("a new one.txt"), "").unwrap();
    user.wait("the new file", |window| window.shown().is_some_and(|answer| answer.found.len() == 4));
    let before = count();
    user.mouse(row, PointerButton::Primary);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(count(), before);
}

/// Enter without a selection opens the best result only if it is a folder.
#[test]
fn enter_on_the_best_result() {
    let folder = Folder::new("best");
    make(&folder.0);
    let mut index = IndexBuilder::default();
    let mut parent = None;
    let whole = folder.0.join("a");
    for part in whole.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let name = part.file_name().unwrap_or(part.as_os_str()).to_str().unwrap().trim_end_matches('\\');
        parent = Some(
            index.push(Entry { name: name.as_bytes(), parent, size: 0, used: 0, modified: 0, is_dir: true }).unwrap(),
        );
    }
    index.push(Entry { name: b"one.txt", parent, size: 1, used: 1, modified: 0, is_dir: false }).unwrap();
    let file = folder.0.join("test.ggb");
    index.finish().unwrap().0.save(&file).unwrap();
    let mut user = User::with_source(None, Source::File(file));
    // Both keys before the search has an answer.
    user.type_text("one.txt");
    user.press(Key::Enter, NONE);
    user.wait("the result", |window| window.status().starts_with("Press Enter again"));
    assert_eq!(user.window.selected(), Some(folder.0.join("a/one.txt").components().collect()));
    assert!(user.opened.lock().unwrap().is_empty());
    user.press(Key::Enter, NONE);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(user.opened.lock().unwrap().len(), 1);
    // A folder opens right away.
    user.press(Key::Escape, NONE);
    user.type_text(folder.0.file_name().unwrap().to_str().unwrap());
    user.press(Key::Enter, NONE);
    user.wait("the folder", |window| window.place().is_some() && window.shown().is_some());
    user.check(&folder.0);
}

const SHIFT: Modifiers = Modifiers::SHIFT;
const CTRL: Modifiers = Modifiers::COMMAND;

impl User {
    fn all_selected(&self) -> Vec<String> {
        self.window.all_selected().iter().map(|path| path.file_name().unwrap().to_str().unwrap().into()).collect()
    }

    fn click(&mut self, at: Pos2, modifiers: Modifiers) {
        for pressed in [true, false] {
            let button = PointerButton::Primary;
            // The key without effect tells `frame` about Shift and Ctrl.
            let key = Event::Key { key: Key::F20, physical_key: None, pressed, repeat: false, modifiers };
            self.frame(vec![
                key,
                Event::PointerMoved(at),
                Event::PointerButton { pos: at, button, pressed, modifiers },
            ]);
        }
    }

    /// Replaces the text in the box for a new name.
    fn new_name(&mut self, name: &str) {
        self.press(Key::A, CTRL);
        self.type_text(name);
    }

    /// Presses the X of the window. Whether that was held up.
    fn close(&mut self) -> bool {
        let mut input =
            RawInput { time: Some(self.start.elapsed().as_secs_f64()), focused: true, ..RawInput::default() };
        input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 700.0)));
        input.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        let output = self.ctx.run_ui(input, |ui| self.window.show(ui));
        let held =
            output.viewport_output.values().any(|view| view.commands.contains(&egui::ViewportCommand::CancelClose));
        output.drop_without_applying_deltas();
        held
    }

    fn finish(&mut self, start: &str) {
        self.wait(start, |window| window.status().starts_with(start));
        self.frame(Vec::new());
    }
}

#[test]
fn selecting_several() {
    let folder = Folder::new("several");
    let root = folder.0.clone();
    for i in 0..10 {
        fs::write(root.join(format!("f{i}")), "").unwrap();
    }
    let mut user = User::new(Some(root.clone()));
    user.press(Key::ArrowDown, NONE);
    user.press(Key::ArrowDown, SHIFT);
    user.press(Key::ArrowDown, SHIFT);
    assert_eq!(user.all_selected(), ["f0", "f1", "f2"]);
    assert_eq!(user.window.status(), "3 selected. 10 files");
    user.press(Key::ArrowUp, SHIFT);
    assert_eq!(user.all_selected(), ["f0", "f1"]);

    // Doesn't open several.
    user.press(Key::Enter, NONE);
    assert!(user.window.status().starts_with("Select only one"));
    assert!(user.opened.lock().unwrap().is_empty());

    // The selection stays with its files.
    fs::write(root.join("a new one"), "").unwrap();
    fs::remove_file(root.join("f0")).unwrap();
    user.wait("the change", |window| {
        window.shown().is_some_and(|answer| answer.found.row(0).name == "a new one" && answer.found.row(1).name == "f1")
    });
    assert_eq!(user.all_selected(), ["f1"]);

    user.press(Key::A, CTRL);
    assert_eq!(user.all_selected().len(), 10);
    fs::remove_file(root.join("a new one")).unwrap();
    user.wait("the change", |window| window.shown().is_some_and(|answer| answer.found.len() == 9));
    assert_eq!(user.all_selected().len(), 9);
    user.press(Key::Escape, NONE);
    assert!(user.all_selected().is_empty());

    // With the mouse.
    let first = below_titles(&mut user).find(|at| {
        user.mouse(*at, PointerButton::Primary);
        user.selected().as_deref() == Some("f1")
    });
    let row = |row: usize| first.unwrap() + vec2(0.0, 10.0 + ROW * row as f32);
    user.click(row(2), CTRL);
    assert_eq!(user.all_selected(), ["f1", "f3"]);
    user.click(row(4), SHIFT);
    assert_eq!(user.all_selected(), ["f3", "f4", "f5"]);
    user.click(row(3), CTRL);
    assert_eq!(user.all_selected(), ["f3", "f5"]);
    // Two clicks with Ctrl aren't a double click.
    user.click(row(3), CTRL);
    user.click(row(3), CTRL);
    assert!(user.opened.lock().unwrap().is_empty());
    std::thread::sleep(Duration::from_millis(700));
    user.mouse(row(6), PointerButton::Primary);
    assert_eq!(user.all_selected(), ["f7"]);
}

#[test]
fn renaming() {
    let folder = Folder::new("naming");
    let root = folder.0.clone();
    fs::create_dir(root.join("sub")).unwrap();
    for name in ["one.txt", "two.txt"] {
        fs::write(root.join(name), name).unwrap();
    }
    let mut user = User::new(Some(root.clone()));
    user.press(Key::F2, NONE);
    assert!(user.window.naming().is_none(), "nothing is selected");
    user.press(Key::ArrowDown, NONE);
    user.press(Key::ArrowDown, NONE);
    assert_eq!(user.selected().as_deref(), Some("one.txt"));

    // Typing replaces the name and keeps the ending.
    user.press(Key::F2, NONE);
    user.type_text("first");
    assert_eq!(user.window.naming(), Some(("first.txt", None)));
    assert_eq!(user.window.text, "");
    user.press(Key::Enter, NONE);
    user.finish("Renamed “one.txt” to “first.txt”.");
    user.wait("the new name", |window| window.selected() == Some(root.join("first.txt")));
    user.check(&root);
    assert!(user.window.naming().is_none());

    // Bad and taken names keep the box open.
    user.press(Key::F2, NONE);
    user.new_name("a/b");
    user.press(Key::Enter, NONE);
    assert!(user.window.naming().unwrap().1.unwrap().starts_with("A name can't contain"));
    user.new_name("two.txt");
    user.press(Key::Enter, NONE);
    user.wait("the problem", |window| window.naming().unwrap().1.is_some());
    assert!(user.window.naming().unwrap().1.unwrap().contains("already something called “two.txt”"));
    user.new_name("three.txt");
    user.press(Key::Enter, NONE);
    user.finish("Renamed “first.txt”");

    // Escape, a click elsewhere, and leaving the folder change nothing.
    user.wait("the new name", |window| window.selected() == Some(root.join("three.txt")));
    user.press(Key::F2, NONE);
    user.new_name("wrong");
    user.press(Key::Escape, NONE);
    assert!(user.window.naming().is_none());
    assert_eq!(user.selected().as_deref(), Some("three.txt"));
    user.press(Key::F2, NONE);
    user.new_name("wrong");
    user.press(Key::ArrowUp, ALT);
    assert!(user.window.naming().is_none());
    user.press(Key::ArrowLeft, ALT);
    user.check(&root);
    // The search box has the keys again.
    user.type_text("x");
    assert_eq!(user.window.text, "x");
    // Ctrl+Z belongs to the text while there is some.
    user.press(Key::Z, CTRL);
    user.window.text.clear();
    user.settle();
    assert!(root.join("three.txt").exists());

    // Holding it undoes one step, and Shift none.
    user.press(Key::Z, CTRL | SHIFT);
    let key = Key::Z;
    for pressed in [true, true, true, false] {
        user.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: CTRL }]);
        std::thread::sleep(Duration::from_millis(30));
    }
    user.finish("“three.txt” has its old name “first.txt” again.");
    let has =
        |window: &Window, name| window.shown().is_some_and(|answer| answer.found.row_of(&root.join(name)).is_some());
    user.wait("the old name", |window| has(window, "first.txt") && !has(window, "three.txt"));
    user.settle();
    user.check(&root);
    assert!(root.join("first.txt").exists());

    // The old name is taken now. It says so, and works once it is free.
    fs::write(root.join("one.txt"), "another").unwrap();
    user.press(Key::Z, CTRL);
    user.finish("Not undone. There is already something called “one.txt”");
    assert_eq!(fs::read_to_string(root.join("one.txt")).unwrap(), "another");
    fs::remove_file(root.join("one.txt")).unwrap();
    user.press(Key::Z, CTRL);
    user.finish("“first.txt” has its old name");
    user.wait("the old name", |window| window.selected() == Some(root.join("one.txt")));
    user.check(&root);
    user.press(Key::Z, CTRL);
    user.check(&root);

    // Something else took its place while the name was typed.
    user.press(Key::F2, NONE);
    std::thread::sleep(Duration::from_millis(100));
    fs::rename(root.join("one.txt"), root.join("away.txt")).unwrap();
    fs::write(root.join("one.txt"), "another").unwrap();
    user.new_name("wrong");
    user.press(Key::Enter, NONE);
    user.finish("“one.txt” is a different file now");
    assert!(!root.join("wrong").exists());
}

/// Undoing the rename of the folder that is open, or of one above it, keeps everything open.
#[test]
fn renaming_folders_above() {
    let folder = Folder::new("above");
    let root = folder.0.clone();
    fs::create_dir_all(root.join("old/deep")).unwrap();
    fs::write(root.join("old/deep/file"), "").unwrap();
    let mut user = User::new(Some(root.clone()));
    user.press(Key::ArrowDown, NONE);
    user.press(Key::F2, NONE);
    user.new_name("new");
    user.press(Key::Enter, NONE);
    user.finish("Renamed “old” to “new”.");
    user.wait("the new name", |window| window.selected() == Some(root.join("new")));
    user.press(Key::Enter, NONE);
    user.press(Key::ArrowDown, NONE);
    user.press(Key::Enter, NONE);
    user.press(Key::ArrowDown, NONE);
    user.check(&root.join("new/deep"));
    user.press(Key::Z, CTRL);
    user.finish("“new” has its old name “old” again.");
    user.wait("the file", |window| window.selected() == Some(root.join("old/deep/file")));
    user.check(&root.join("old/deep"));
    user.press(Key::ArrowLeft, ALT);
    user.check(&root.join("old"));
    assert_eq!(user.selected().as_deref(), Some("deep"));
    user.press(Key::ArrowLeft, ALT);
    user.check(&root);
    assert_eq!(user.selected().as_deref(), Some("old"));
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER on a drive whose bin may be used")]
fn deleting() {
    assert!(cfg!(not(windows)) || env::var("GGB_BROWSE_FOLDER").is_ok());
    let bin = ggb_app::actions::TRASH;
    let folder = Folder::new("deleting");
    let root = folder.0.clone();
    fs::create_dir(root.join("sub")).unwrap();
    for i in 0..5 {
        fs::write(root.join(format!("f{i}")), "ggb test").unwrap();
    }
    let mut user = User::new(Some(root.clone()));
    user.press(Key::Delete, NONE);
    assert_eq!(user.names().len(), 6, "nothing was selected");
    for _ in 0..2 {
        user.press(Key::ArrowDown, NONE);
    }
    user.press(Key::ArrowDown, SHIFT);
    assert_eq!(user.all_selected(), ["f0", "f1"]);
    // With Shift it asks first, and that is another test.
    // Holding it deletes only what was selected.
    let key = Key::Delete;
    for pressed in [true, true, true, false] {
        user.frame(vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: NONE }]);
    }
    user.finish(&format!("Moved 2 things to the {bin}."));
    user.wait("the new list", |window| window.shown().is_some_and(|answer| answer.found.len() == 4));
    user.check(&root);
    assert!(user.all_selected().is_empty());
    user.press(Key::ArrowDown, NONE);
    user.press(Key::Delete, NONE);
    user.finish(&format!("Moved “sub” to the {bin}."));
    user.press(Key::Z, CTRL);
    user.finish(&format!("Brought “sub” back from the {bin}."));
    user.wait("the folder", |window| window.selected() == Some(root.join("sub")));
    // One place is taken now. The rest comes back, and that one later.
    fs::write(root.join("f1"), "new").unwrap();
    user.press(Key::Z, CTRL);
    user.finish(&format!("Brought “f0” back from the {bin}. There is already something called “f1”"));
    assert_eq!(fs::read_to_string(root.join("f1")).unwrap(), "new");
    fs::remove_file(root.join("f1")).unwrap();
    user.press(Key::Z, CTRL);
    user.finish(&format!("Brought “f1” back from the {bin}."));
    let is_new = |window: &Window| {
        let found = &window.shown().unwrap().found;
        // The other `f1` was shorter.
        found.len() == 6 && (0..6).map(|row| found.row(row)).any(|row| row.name == "f1" && row.size == 8)
    };
    user.wait("all of them", is_new);
    user.check(&root);

    // Closing the window while it works waits for an answer.
    for i in 0..60 {
        fs::write(root.join(format!("many {i}")), "ggb test").unwrap();
    }
    user.wait("all of them", |window| window.shown().is_some_and(|answer| answer.found.len() == 66));
    user.press(Key::A, CTRL);
    user.frame(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: NONE }]);
    assert!(user.close(), "it would close in the middle");
    user.click_text("when it is done");
    user.finish(&format!("Moved 66 things to the {bin}."));
    assert!(!user.close());
    user.press(Key::Z, CTRL);
    user.finish(&format!("Brought 66 things back from the {bin}."));
    user.wait("all of them", |window| window.shown().is_some_and(|answer| answer.found.len() == 66));
    user.check(&root);
}

/// An earlier run ended while it deleted three things: one is in the trash, one was next, and of one only the second
/// name is left.
#[test]
fn after_a_crash() {
    let folder = Folder::new("crash");
    let lists = folder.0.join("lists");
    let files = folder.0.join("files");
    fs::create_dir(&files).unwrap();
    let plans = ["gone", "next", "lost"].map(|name| {
        let path = files.join(name);
        fs::write(&path, name).unwrap();
        let chosen = Chosen::new(path.clone(), false, 4, None);
        trash::plan(&chosen, &format!("{name}.hold")).unwrap()
    });
    drop(List::write(&lists, &plans).unwrap());
    fs::remove_file(files.join("gone")).unwrap();
    if cfg!(windows) {
        fs::rename(files.join("lost"), files.join("lost.hold")).unwrap();
    }
    let options =
        |lists: &Path| Options { folder: Some(files.clone()), lists: Some(lists.into()), ..Options::default() };
    let mut user = User::new(None);
    user.window = Window::new(options(&lists), &user.ctx);
    // Nothing happens by itself.
    user.wait("the list", |window| window.shown().is_some_and(|answer| answer.found.len() == 2));
    user.click_text("Tidy up");
    assert_eq!(user.window.status(), "Tidied up.");
    user.wait("the file", |window| {
        let found = &window.shown().unwrap().found;
        (0..found.len()).map(|row| found.row(row).name).eq(["lost", "next"])
    });
    assert_eq!(fs::read_to_string(files.join("lost")).unwrap(), "lost");
    assert_eq!(fs::read_dir(&lists).unwrap().count(), 0);
}

/// Presses Ctrl+C, and returns what is on the clipboard then.
fn copy_key(user: &mut User) -> Option<String> {
    clipboard(user, Event::Copy)
}

fn clipboard(user: &mut User, event: Event) -> Option<String> {
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 700.0))),
        time: Some(user.start.elapsed().as_secs_f64()),
        focused: true,
        events: vec![event],
        ..RawInput::default()
    };
    let output = user.ctx.run_ui(input, |ui| user.window.show(ui));
    let text = output.platform_output.commands.iter().find_map(|command| match command {
        egui::OutputCommand::CopyText(text) => Some(text.clone()),
        _ => None,
    });
    output.drop_without_applying_deltas();
    text
}

#[test]
fn deleting_for_good() {
    let folder = Folder::new("for-good");
    let root = folder.0.clone();
    for name in ["f0", "f1", "f2"] {
        fs::write(root.join(name), "text").unwrap();
    }
    let mut user = User::new(Some(root.clone()));
    // What the window library makes of Shift+Delete, on Windows and elsewhere.
    let on_windows = || vec![Event::ModifiersChanged(SHIFT), Event::Cut];
    let elsewhere =
        || vec![Event::Key { key: Key::Delete, physical_key: None, pressed: true, repeat: false, modifiers: SHIFT }];
    user.frame(on_windows());
    assert!(user.window.destroying().is_none() && user.window.status().contains('3'), "nothing was selected");
    user.press(Key::ArrowDown, NONE);
    for (way, close) in [(on_windows(), Key::Enter), (elsewhere(), Key::Escape), (on_windows(), Key::Space)] {
        user.frame(way);
        user.wait("the question", |window| window.destroying().is_some());
        user.frame(Vec::new());
        std::thread::sleep(Duration::from_millis(700));
        // Delete and others do nothing while it is open.
        user.press(Key::Delete, NONE);
        user.frame(on_windows());
        assert!(user.window.destroying().is_some());
        user.press(close, NONE);
        assert_eq!((user.window.destroying().is_none(), &user.window.status()[..]), (true, "Nothing was deleted."));
        user.check(&root);
    }
    // Too early, the button does nothing.
    user.frame(on_windows());
    user.wait("the question", |window| window.destroying().is_some());
    user.click_text("Delete permanently");
    assert!(user.window.destroying().is_some() && root.join("f0").exists());
    std::thread::sleep(Duration::from_millis(700));
    user.click_text("Delete permanently");
    user.finish("Deleted “f0” permanently.");
    assert!(!root.join("f0").exists());
    user.wait("the new list", |window| window.shown().is_some_and(|answer| answer.found.len() == 2));
    user.check(&root);
    // Ctrl+X still means something else.
    user.press(Key::ArrowDown, NONE);
    user.frame(vec![Event::ModifiersChanged(CTRL), Event::Cut]);
    assert!(user.window.status().starts_with("Ready to move") && user.window.destroying().is_none());
}

/// A clipboard that other programs also use, without touching the real one.
#[derive(Default)]
struct Shared(RefCell<Content>);

impl Clipboard for Shared {
    fn read(&self) -> io::Result<Content> {
        Ok(self.0.borrow().clone())
    }
    fn write(&self, text: &str, files: Option<&Files>) -> io::Result<u32> {
        let number = self.0.borrow().number + 1;
        *self.0.borrow_mut() = Content { text: Some(text.into()), files: files.cloned(), is_unfinished: false, number };
        Ok(number)
    }
    fn clear(&self, number: u32) {
        if self.0.borrow().number == number {
            *self.0.borrow_mut() = Content { number: number + 1, ..Content::default() };
        }
    }
}

impl Shared {
    fn put(&self, paths: &[PathBuf], is_move: bool) {
        self.write("", Some(&Files { paths: paths.to_vec(), is_move })).unwrap();
        self.0.borrow_mut().text = None;
    }
}

#[test]
fn files_of_other_programs() {
    use eframe::App;
    let folder = Folder::new("shared");
    let root = folder.0.clone();
    fs::create_dir_all(root.join("here")).unwrap();
    for name in ["one", "two", "three", "here/two", "here/own"] {
        fs::write(root.join(name), name).unwrap();
    }
    let shared = Rc::new(Shared::default());
    let mut user = User::new(None);
    let options = Options {
        source: Some(Source::Service(r"\\.\pipe\ggbrowser-not-there".into())),
        folder: Some(root.join("here")),
        lists: Some(root.join("lists")),
        clipboard: Some(shared.clone()),
        ..Options::default()
    };
    user.window = Window::new(options, &user.ctx);
    user.wait("the list", |window| window.shown().is_some());
    let press = |user: &mut User, key: Key, modifiers: Modifiers| {
        for pressed in [true, false] {
            let events = vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers }];
            let mut input = RawInput { focused: true, events, ..RawInput::default() };
            user.window.raw_input_hook(&user.ctx.clone(), &mut input);
            user.frame(input.events);
        }
    };
    let paste = |user: &mut User| press(user, Key::V, CTRL);
    let here = |name: &str| fs::read_to_string(root.join("here").join(name)).ok();

    // Nothing there, and text for the box.
    paste(&mut user);
    assert_eq!(user.window.text, "");
    shared.write("words", None).unwrap();
    paste(&mut user);
    assert_eq!(user.window.text, "words");
    // Not into a search.
    shared.put(&[root.join("one")], false);
    paste(&mut user);
    assert!(user.window.status().starts_with("Empty the search box first"), "{}", user.window.status());
    user.press(Key::Escape, NONE);

    // A missing one, and a relative path don't stop the others.
    shared.put(&[root.join("one"), root.join("gone"), "here".into()], false);
    paste(&mut user);
    user.finish("Copied “one” here. 2 didn't work:");
    assert_eq!((here("one"), root.join("one").exists()), (Some("one".into()), true));

    // A move with a taken name: after "Cancel" everything can be pasted again, and at the end nothing.
    shared.put(&[root.join("two"), root.join("three")], true);
    paste(&mut user);
    user.wait("the question", |window| window.question().is_some());
    paste(&mut user);
    user.press(Key::Escape, NONE);
    assert_eq!(user.window.status(), "Nothing was moved.");
    assert!(shared.read().unwrap().files.is_some());
    paste(&mut user);
    user.wait("the question", |window| window.question().is_some());
    user.frame(Vec::new());
    user.press(Key::Enter, NONE);
    user.finish("Moved 2 things here.");
    assert_eq!(
        (here("two"), here("two (2)"), here("three")),
        (Some("here/two".into()), Some("two".into()), Some("three".into()))
    );
    assert!(!root.join("two").exists() && shared.read().unwrap().files.is_none());

    // Something skipped stays on the clipboard.
    shared.put(&[root.join("one")], true);
    paste(&mut user);
    user.wait("the question", |window| window.question().is_some());
    user.frame(Vec::new());
    user.click_text("Skip");
    user.finish("Skipped 1.");
    assert!(root.join("one").exists() && shared.read().unwrap().files.is_some());

    // Also if the others were moved.
    fs::write(root.join("four"), "four").unwrap();
    shared.put(&[root.join("one"), root.join("four")], true);
    paste(&mut user);
    user.wait("the question", |window| window.question().is_some());
    user.frame(Vec::new());
    user.click_text("Skip");
    user.finish("Moved “four” here.");
    assert!(root.join("one").exists() && !root.join("four").exists());
    assert!(shared.read().unwrap().files.is_some(), "{}", user.window.status());

    // What this window copies is there for others, but only if they would find the same file.
    user.window.open(Some(root.join("here")), Some(root.join("here/own")));
    user.window.open(None, None);
    user.window.open(Some(root.join("here")), Some(root.join("here/own")));
    user.wait("the file", |window| window.selected() == Some(root.join("here/own")));
    press(&mut user, Key::X, CTRL);
    let content = shared.read().unwrap();
    assert_eq!(content.files, Some(Files { paths: vec![root.join("here/own").components().collect()], is_move: true }));
    // It changes before the paste, so it isn't the one that was cut.
    fs::write(root.join("here/own"), "longer than before").unwrap();
    user.window.open(Some(root.clone()), None);
    user.settle();
    paste(&mut user);
    user.finish("“own” has changed since");
    assert!(root.join("here/own").exists() && !root.join("own").exists());

    // Without files on a drive.
    *shared.0.borrow_mut() = Content { is_unfinished: true, number: 99, ..Content::default() };
    paste(&mut user);
    assert!(user.window.status().starts_with("These aren't files on a drive yet"));

    #[cfg(windows)]
    {
        let dot = PathBuf::from(format!(r"\\?\{}\here\own.", root.display()));
        fs::write(&dot, "dot").unwrap();
        let path = root.join("here").join("own.");
        user.window.open(Some(root.join("here")), Some(path.clone()));
        user.wait("the file", |window| window.selected() == Some(path.clone()));
        press(&mut user, Key::C, CTRL);
        assert_eq!(shared.read().unwrap().files, None);
        assert!(!user.window.status().contains("Explorer"), "{}", user.window.status());
        user.window.open(Some(root.clone()), None);
        user.settle();
        paste(&mut user);
        user.finish("Copied “own.” here.");
        fs::remove_file(&dot).unwrap();
        fs::remove_file(format!(r"\\?\{}\own.", root.display())).unwrap();
    }
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER on a drive whose bin may be used")]
fn moving_and_replacing() {
    let folder = Folder::new("moving-and-deleting");
    let root = folder.0.clone();
    fs::create_dir_all(root.join("sub")).unwrap();
    for name in ["f1", "f2", "sub/f1"] {
        fs::write(root.join(name), name).unwrap();
    }
    let mut user = User::new(Some(root.clone()));
    user.press(Key::ArrowDown, NONE);
    user.press(Key::ArrowDown, NONE);
    user.press(Key::ArrowDown, SHIFT);
    assert_eq!(user.all_selected(), ["f1", "f2"]);
    let paths = clipboard(&mut user, Event::Cut).unwrap();
    assert!(user.window.status().starts_with("Ready to move 2 things"), "{}", user.window.status());
    assert!(root.join("f1").exists(), "Ctrl+X alone changes nothing");
    // In the same folder there is nothing to do.
    user.frame(vec![Event::Paste(paths.clone())]);
    user.wait("the answer", |window| window.status().starts_with("2 didn't work"));
    assert!(root.join("f1").exists() && root.join("f2").exists());

    user.window.open(Some(root.join("sub")), None);
    user.settle();
    user.frame(vec![Event::Paste(paths.clone())]);
    user.wait("the question", |window| window.question().is_some());
    assert!(user.window.question().unwrap().is_move());
    user.press(Key::Escape, NONE);
    assert_eq!(user.window.status(), "Nothing was moved.");
    user.frame(vec![Event::Paste(paths)]);
    user.wait("the question", |window| window.question().is_some());
    user.frame(Vec::new());
    user.click_text("Replace");
    user.finish("Moved 2 things here.");
    let read = |name: &str| fs::read_to_string(root.join(name)).ok();
    assert_eq!(
        [read("f1"), read("f2"), read("sub/f1"), read("sub/f2")],
        [None, None, Some("f1".into()), Some("f2".into())]
    );
    user.press(Key::Z, CTRL);
    user.finish("Moved 2 things back.");
    assert_eq!(
        ["f1", "f2", "sub/f1", "sub/f2"].map(read),
        [Some("f1".into()), Some("f2".into()), Some("sub/f1".into()), None]
    );
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER on a drive whose bin may be used")]
fn copying() {
    assert!(cfg!(not(windows)) || env::var("GGB_BROWSE_FOLDER").is_ok());
    let folder = Folder::new("copying-and-deleting");
    let root = folder.0.clone();
    fs::create_dir_all(root.join("sub")).unwrap();
    for name in ["f1", "f2", "f3", "sub/f1", "sub/f2"] {
        fs::write(root.join(name), name).unwrap();
    }
    let mut user = User::new(Some(root.clone()));
    assert_eq!(copy_key(&mut user), None, "nothing was selected");
    user.press(Key::ArrowDown, NONE);
    user.press(Key::ArrowDown, NONE);
    for _ in 0..2 {
        user.press(Key::ArrowDown, SHIFT);
    }
    assert_eq!(user.all_selected(), ["f1", "f2", "f3"]);
    let paths = copy_key(&mut user).unwrap();
    assert_eq!(paths, ["f1", "f2", "f3"].map(|name| root.join(name).display().to_string()).join("\n"));
    user.press(Key::ArrowUp, NONE);
    user.window.open(Some(root.join("sub")), None);
    user.settle();

    // Other text goes into the box as always, and there is no copying into a search.
    user.frame(vec![Event::Paste("words".into())]);
    assert_eq!(user.window.text, "words");
    user.frame(vec![Event::Paste(paths.clone())]);
    assert_eq!((&user.window.text[..], user.window.question().is_some()), ("words", false));
    assert!(user.window.status().starts_with("Empty the search box first"), "{}", user.window.status());
    user.press(Key::Escape, NONE);

    // Escape in the question copies nothing.
    user.frame(vec![Event::Paste(paths.clone())]);
    user.wait("the question", |window| window.question().is_some());
    // The keys belong to the question now.
    for key in [Key::Delete, Key::Backspace, Key::ArrowDown] {
        user.frame(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: NONE }]);
    }
    user.type_text("typed");
    assert_eq!((user.window.place(), &user.window.text[..]), (Some(&*root.join("sub")), ""));
    user.press(Key::Escape, NONE);
    assert!(user.window.question().is_none());
    assert_eq!(user.window.status(), "Nothing was copied.");
    assert_eq!(fs::read_dir(root.join("sub")).unwrap().count(), 2);

    // Enter means the default, and Skip is a click.
    user.frame(vec![Event::Paste(paths.clone())]);
    user.wait("the question", |window| window.question().is_some());
    user.frame(Vec::new());
    assert_eq!(user.window.question().unwrap().clash().unwrap().name, "f1");
    user.press(Key::Enter, NONE);
    assert_eq!(user.window.question().unwrap().clash().unwrap().name, "f2");
    user.frame(Vec::new());
    user.click_text("Skip");
    user.finish("Copied 2 things here. Skipped 1.");
    user.wait("the new list", |window| window.shown().is_some_and(|answer| answer.found.len() == 4));
    user.check(&root.join("sub"));
    assert_eq!(user.names(), ["f1", "f1 (2)", "f2", "f3"]);
    user.press(Key::Z, CTRL);
    user.finish("Moved 2 things");
    user.wait("the old list", |window| window.shown().is_some_and(|answer| answer.found.len() == 2));

    // "Do the same for the rest".
    fs::write(root.join("sub/f3"), "third").unwrap();
    user.frame(vec![Event::Paste(paths)]);
    user.wait("the question", |window| window.question().is_some());
    user.frame(Vec::new());
    user.click_text("Do the same for the other files (up to 2 more names are taken)");
    user.click_text("Keep both");
    user.finish("Copied 3 things here.");
    // For a moment, the list can still have the temporary names.
    user.wait("the new list", |window| {
        let found = &window.shown().unwrap().found;
        (0..found.len()).map(|row| found.row(row).name).eq(["f1", "f1 (2)", "f2", "f2 (2)", "f3", "f3 (2)"])
    });
    // And one more, next to itself.
    user.press(Key::ArrowDown, NONE);
    let (selected, focus) = (user.all_selected(), user.ctx.memory(|memory| memory.focused()));
    let copied = copy_key(&mut user);
    assert!(copied.is_some(), "{selected:?} {focus:?} {:?} {}", user.all_selected(), user.window.status());
}

/// While the text cursor has something behind it, Delete belongs to the text.
#[test]
fn delete_in_the_text() {
    let folder = Folder::new("text");
    let file = folder.0.join("one.txt");
    fs::write(&file, "x").unwrap();
    let mut index = IndexBuilder::default();
    let mut parent = None;
    for part in folder.0.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let name = part.file_name().unwrap_or(part.as_os_str()).to_str().unwrap().trim_end_matches('\\');
        parent = Some(
            index.push(Entry { name: name.as_bytes(), parent, size: 0, used: 0, modified: 0, is_dir: true }).unwrap(),
        );
    }
    // An old date, so the file in the list isn't the one on the drive.
    index.push(Entry { name: b"one.txt", parent, size: 1, used: 1, modified: 0, is_dir: false }).unwrap();
    let saved = folder.0.join("test.ggb");
    index.finish().unwrap().0.save(&saved).unwrap();
    let mut user = User::with_source(None, Source::File(saved));
    user.press(Key::ArrowDown, NONE);
    user.press(Key::Delete, NONE);
    assert_eq!(user.window.status(), "Drives can't be deleted.");
    user.type_text("one.txt");
    user.wait("the result", |window| window.answer.as_ref().is_some_and(|answer| answer.found.len() == 1));
    user.press(Key::ArrowDown, NONE);
    user.press(Key::ArrowLeft, NONE);
    user.press(Key::Delete, NONE);
    assert_eq!(user.window.text, "one.tx");
    user.type_text("t");
    user.wait("the result", |window| {
        window.text == "one.txt" && window.answer.as_ref().is_some_and(|answer| answer.wanted.text == "one.txt")
    });
    user.press(Key::ArrowLeft, NONE);
    // Choosing something in the list again gives it the key.
    user.press(Key::ArrowDown, NONE);
    user.press(Key::Delete, NONE);
    user.finish("“one.txt” has changed since");
    assert_eq!(user.window.text, "one.txt");
    assert!(file.exists());
}

/// A folder that takes long must not show up after another one was opened.
fn listed(user: &User) -> Vec<String> {
    let found = &user.window.shown().unwrap().found;
    (0..found.len()).map(|row| found.row(row).name).collect()
}

#[test]
fn sorting_a_folder() {
    let folder = Folder::new("sorting");
    let root = &folder.0;
    // Name, size, and days since 1970.
    let files = [("a10", 5, 300), ("a9", 700, 100), ("B", 5, 200), ("c", 0, 400)];
    for (name, size, day) in files {
        fs::write(root.join(name), vec![0; size]).unwrap();
        let time = std::time::UNIX_EPOCH + Duration::from_secs(day * 86400);
        fs::File::options().write(true).open(root.join(name)).unwrap().set_modified(time).unwrap();
    }
    fs::create_dir_all(root.join("x/inner")).unwrap();
    fs::create_dir(root.join("y")).unwrap();
    let mut user = User::new(Some(root.clone()));
    let sorted = |user: &mut User, title: &str, wanted: &str| {
        user.click_text(title);
        user.wait(wanted, |window| {
            let found = &window.shown().unwrap().found;
            (0..found.len()).map(|row| found.row(row).name).collect::<Vec<_>>().join(" ") == wanted
        });
    };
    assert_eq!(listed(&user).join(" "), "x y a9 a10 B c");
    sorted(&mut user, "Size", "x y a9 a10 B c");
    sorted(&mut user, "Size", "x y c a10 B a9");
    // A folder has no third way.
    sorted(&mut user, "Size", "x y a9 a10 B c");
    sorted(&mut user, "Name", "x y a9 a10 B c");
    sorted(&mut user, "Name", "y x c B a10 a9");

    // The dates of the two folders are the same or not, so only the files count here.
    let file_order = |user: &User| listed(user)[2..].join(" ");
    user.click_text("Modified");
    user.wait("the newest", |window| window.shown().unwrap().found.row(3).name == "a10");
    assert_eq!(file_order(&user), "c a10 B a9");
    // What was selected stays selected.
    user.press(Key::PageDown, NONE);
    assert_eq!(user.window.selected(), Some(root.join("a9")));
    user.click_text("Modified");
    user.wait("the oldest", |window| window.shown().unwrap().found.row(2).name == "a9");
    assert_eq!(file_order(&user), "a9 B a10 c");
    user.settle();
    assert_eq!(user.window.all_selected(), [root.join("a9")]);
    user.press(Key::A, CTRL);
    user.click_text("Size");
    user.wait("the largest", |window| window.shown().unwrap().found.row(3).name == "a10");
    assert_eq!(user.window.all_selected().len(), 6);

    // It holds for new files and other folders, also after going back.
    fs::write(root.join("new"), vec![0; 6]).unwrap();
    user.wait("the new file", |window| window.shown().unwrap().found.len() == 7);
    assert_eq!(file_order(&user), "a9 new a10 B c");
    fs::write(root.join("x/small"), "1").unwrap();
    fs::write(root.join("x/zlarge"), "123").unwrap();
    user.window.open(Some(root.join("x")), None);
    user.wait("the folder", |window| window.shown().is_some_and(|answer| answer.found.len() == 3));
    assert_eq!(listed(&user), ["inner", "zlarge", "small"]);
    user.press(Key::ArrowLeft, Modifiers::ALT);
    user.wait("the first folder", |window| window.shown().is_some_and(|answer| answer.found.len() == 7));
    assert_eq!(file_order(&user), "a9 new a10 B c");
}

/// More results than arrive at first, so the largest of all aren't among the best.
#[test]
fn sorting_a_search() {
    let folder = Folder::new("sorting-search");
    let count = 5000u32;
    let mut builder = IndexBuilder::with_capacity(count as usize + 2);
    let names: Vec<_> = (0..count).map(|i| format!("f{i}")).collect();
    let entry = |name, parent, size, is_dir| Entry { name, parent, size, used: size, modified: 0, is_dir };
    builder.push(entry(b"C:", None, 0, true)).unwrap();
    let size = |i: u32| u64::from(i * 7919 % count);
    for (i, name) in (0..count).zip(&names) {
        let modified = -i64::from(i);
        builder.push(Entry { modified, ..entry(name.as_bytes(), Some(0), size(i), false) }).unwrap();
    }
    builder.push(entry(b"folder", Some(0), 0, true)).unwrap();
    let file = folder.0.join("names.ggb");
    builder.finish().unwrap().0.save(&file).unwrap();
    let mut user = User::with_source(None, Source::File(file));
    let full = |user: &mut User, order: Order| {
        user.wait("all results", |window| {
            window
                .shown()
                .is_some_and(|answer| answer.found.len() == count as usize + 1 && answer.wanted.order == order)
        });
        user.settle();
    };
    user.window.text = "f".into();
    full(&mut user, Order::default());
    assert_eq!(listed(&user)[..2], ["f0", "f1"]);
    // One that isn't among the first 1,000 in the new order.
    user.press(Key::ArrowDown, NONE);
    let selected = user.window.selected();
    assert_eq!(user.window.shown().unwrap().found.row(0).size, 0);

    user.click_text("Size");
    full(&mut user, Order::new(By::Size, true));
    let sizes: Vec<_> = (0..count as usize).map(|row| user.window.shown().unwrap().found.row(row).size).collect();
    assert_eq!(sizes, (0..u64::from(count)).rev().collect::<Vec<_>>());
    assert_eq!(listed(&user).last().unwrap(), "folder");
    assert_eq!((user.window.selected(), user.window.all_selected().len()), (selected, 1));

    // Typing more keeps the order, a new search doesn't.
    user.window.text = "f1".into();
    user.wait("the search", |window| window.shown().is_some_and(|answer| answer.wanted.text == "f1"));
    assert_eq!(user.window.shown().unwrap().wanted.order, Order::new(By::Size, true));
    user.press(Key::Escape, NONE);
    user.window.text = "f".into();
    full(&mut user, Order::default());

    for (title, order, first) in [
        ("Name", Order::new(By::Name, false), "f0"),
        ("Name", Order::new(By::Name, true), "folder"),
        ("Name", Order::default(), "f0"),
        ("Modified", Order::new(By::Modified, true), "f0"),
        ("Modified", Order::new(By::Modified, false), "f4999"),
    ] {
        user.click_text(title);
        full(&mut user, order);
        assert_eq!(listed(&user)[0], first, "{order:?}");
    }
    // Going into a folder and back brings back the sorted search, but folders have their own order.
    user.press(Key::Enter, NONE);
    user.window.open(Some(folder.0.clone()), None);
    user.wait("the folder", |window| window.shown().is_some_and(|answer| matches!(answer.found, Found::InFolder(..))));
    assert_eq!(user.window.shown().unwrap().wanted.order, Order::new(By::Name, false));
    user.press(Key::ArrowLeft, Modifiers::ALT);
    full(&mut user, Order::new(By::Modified, false));
}

#[test]
fn pages() {
    let folder = Folder::new("pages");
    (0..200).for_each(|i| fs::write(folder.0.join(format!("{i:03}")), "").unwrap());
    let mut user = User::new(Some(folder.0.clone()));
    user.settle();
    let at =
        |user: &User| user.window.selected().unwrap().file_name().unwrap().to_str().unwrap().parse::<isize>().unwrap();
    user.press(Key::PageDown, NONE);
    let top = user.find_text("000").y - ROW / 2.0;
    let status = user.window.status();
    // The line at the bottom, with a bit of space.
    let bottom = user.find_text(&status).y - 19.0;
    let page = at(&user) + 1;
    // One less than fits, so that there is something to go on from.
    assert_eq!(page, ((bottom - top) / ROW) as isize - 1);
    user.press(Key::PageDown, NONE);
    assert_eq!(at(&user), 2 * page - 1);
    user.press(Key::PageUp, NONE);
    assert_eq!(at(&user), page - 1);
    user.press(Key::PageDown, Modifiers::SHIFT);
    assert_eq!((at(&user), user.window.all_selected().len() as isize), (2 * page - 1, page + 1));
    (0..20).for_each(|_| user.press(Key::PageDown, NONE));
    assert_eq!((at(&user), user.window.all_selected().len()), (199, 1));
    (0..20).for_each(|_| user.press(Key::PageUp, NONE));
    assert_eq!(at(&user), 0);
    // Sorting goes along with what is selected, and otherwise to the top.
    user.find_text("Name");
    user.click_text("Name");
    user.wait("the other way", |window| window.shown().unwrap().found.row(0).name == "199");
    user.settle();
    assert_eq!(at(&user), 0);
    user.find_text("000");
    user.press(Key::Escape, NONE);
    user.click_text("Name");
    user.wait("the first way", |window| window.shown().unwrap().found.row(0).name == "000");
    user.settle();
    user.find_text("000");
    // An empty folder has nothing to select.
    fs::create_dir(folder.0.join("empty")).unwrap();
    user.window.open(Some(folder.0.join("empty")), None);
    user.settle();
    user.press(Key::PageDown, NONE);
    assert_eq!(user.window.selected(), None);
}

#[test]
fn late_answers_are_dropped() {
    let folder = Folder::new("late");
    make(&folder.0);
    let small = Some(folder.0.join("a"));
    let browser = Browser::new(|| {});
    for _ in 0..20 {
        browser.open(Some(folder.0.clone()));
        browser.open(small.clone());
        std::thread::sleep(Duration::from_millis(20));
        let answer = browser.answer_within(Duration::from_secs(5)).unwrap();
        assert_eq!(answer.wanted.place, small);
    }
}

/// Names that Windows would change if asked in the usual way, and a path that is too long for it.
#[test]
fn odd_names() {
    let folder = Folder::new("odd");
    let long = "long name ".repeat(12) + "end";
    let deep = [&*long, &*long, &*long].iter().collect::<PathBuf>();
    let mut names = vec!["ends with a dot.", "ends with a space ", "ä😀 日本", "a'b & c"];
    if cfg!(windows) {
        // Opened as it is only with this prefix.
        let literal = PathBuf::from(format!(r"\\?\{}", folder.0.display()));
        fs::create_dir_all(literal.join(&deep)).unwrap();
        fs::write(literal.join(&deep).join("deepest.txt"), "").unwrap();
        for name in &names {
            fs::create_dir(literal.join(name)).unwrap();
            fs::write(literal.join(name).join(format!("in {}.txt", name.trim_end_matches(['.', ' ']))), "").unwrap();
        }
    } else {
        fs::create_dir_all(folder.0.join(&deep)).unwrap();
        fs::write(folder.0.join(&deep).join("deepest.txt"), "").unwrap();
        for name in &names {
            fs::create_dir(folder.0.join(name)).unwrap();
            fs::write(folder.0.join(name).join(format!("in {}.txt", name.trim_end_matches(['.', ' ']))), "").unwrap();
        }
    }
    names.push(&long);
    let mut user = User::new(Some(folder.0.clone()));
    assert_eq!(user.names().into_iter().collect::<BTreeSet<_>>(), names.iter().map(|name| name.to_string()).collect());
    for row in 0..names.len() {
        let name = user.names()[row].clone();
        let place = user.window.shown().unwrap().found.path(row);
        user.window.open(Some(place), None);
        user.settle();
        if name != long {
            assert_eq!(user.names(), [format!("in {}.txt", name.trim_end_matches(['.', ' ']))]);
        }
        user.press(Key::ArrowLeft, ALT);
    }
    user.window.open(Some(folder.0.join(&deep)), None);
    user.settle();
    assert_eq!(user.names(), ["deepest.txt"], "{}", user.window.status());
    if cfg!(windows) {
        fs::remove_dir_all(format!(r"\\?\{}", folder.0.display())).unwrap();
    }
}

/// Links to folders can be opened. A link to nowhere doesn't break the list.
#[cfg(unix)]
#[test]
fn links() {
    let folder = Folder::new("links");
    make(&folder.0);
    std::os::unix::fs::symlink(folder.0.join("a"), folder.0.join("to a")).unwrap();
    std::os::unix::fs::symlink("nowhere", folder.0.join("to nowhere")).unwrap();
    let mut user = User::new(Some(folder.0.clone()));
    let found = &user.window.shown().unwrap().found;
    let is_dir = |name: &str| found.row(found.row_of(&folder.0.join(name)).unwrap()).is_dir;
    assert_eq!([is_dir("to a"), is_dir("to nowhere")], [true, false]);
    user.window.open(Some(folder.0.join("to a")), None);
    user.settle();
    assert_eq!(user.names(), ["b", "one.txt", "two.txt"]);
}

/// Times opening very large folders: `cargo test --release -p ggb-app --test browse -- --ignored --nocapture`
#[test]
#[ignore = "only measures"]
fn time_large_folders() {
    let folder = Folder::new("large");
    let mut made = 0;
    for count in [1000, 10_000, 100_000] {
        for i in made..count {
            fs::write(folder.0.join(format!("some file with a usual name {i}.txt")), "").unwrap();
        }
        made = count;
        let mut times = Vec::new();
        let mut read = Duration::ZERO;
        for _ in 0..5 {
            let mut user = User::new(Some(folder.0.parent().unwrap().to_owned()));
            let start = Instant::now();
            user.window.open(Some(folder.0.clone()), None);
            user.wait("the large folder", |window| window.shown().is_some());
            assert_eq!(user.names().len(), count);
            times.push(start.elapsed());
            read = user.window.shown().unwrap().time;
        }
        times.sort();
        println!("{count} files: {:.0?} median, {:.0?} worst, last read and sorted in {read:.0?}", times[2], times[4]);
    }
    // Selecting all of them, and a change while they are.
    let mut user = User::new(Some(folder.0.clone()));
    let slowest = |what: &str, user: &mut User, events: Vec<Event>, done: &dyn Fn(&User) -> bool| {
        let (mut events, mut worst) = (Some(events), Duration::ZERO);
        while events.is_some() || !done(user) {
            let start = Instant::now();
            user.frame(events.take().unwrap_or_default());
            worst = worst.max(start.elapsed());
        }
        println!("{what}: slowest frame {worst:.1?}");
    };
    let key = |key, modifiers| vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }];
    slowest("select all", &mut user, key(Key::A, CTRL), &|_| true);
    slowest("resting", &mut user, Vec::new(), &|_| true);
    fs::write(folder.0.join("a new one"), "").unwrap();
    slowest("a change", &mut user, Vec::new(), &|user| user.window.shown().unwrap().found.len() == made + 1);
    assert_eq!(user.window.all_selected().len(), made);
}

/// The window as a screen reader gets it.
fn spoken(user: &mut User) -> accesskit_consumer::Tree {
    user.ctx.enable_accesskit();
    let mut update = None;
    // The first one may still be from before.
    for _ in 0..2 {
        let input = RawInput { time: Some(user.start.elapsed().as_secs_f64()), focused: true, ..RawInput::default() };
        let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 700.0)));
        let output = user.ctx.run_ui(RawInput { screen_rect, ..input }, |ui| user.window.show(ui));
        update = output.platform_output.accesskit_update.clone();
        output.drop_without_applying_deltas();
    }
    accesskit_consumer::Tree::new(update.unwrap(), true)
}

fn all<'a>(node: accesskit_consumer::NodeRef<'a>, found: &mut Vec<accesskit_consumer::NodeRef<'a>>) {
    found.push(node);
    node.children().for_each(|child| all(child, found));
}

fn focused(user: &mut User) -> (Role, String) {
    let tree = spoken(user);
    let node = tree.state().focus().unwrap();
    (node.role(), node.label().unwrap_or_default())
}

/// The names of all buttons that can be used now.
fn buttons(user: &mut User) -> BTreeSet<String> {
    let tree = spoken(user);
    let mut nodes = Vec::new();
    all(tree.state().root(), &mut nodes);
    let buttons = nodes.iter().filter(|node| node.role() == Role::Button && !node.is_disabled());
    buttons.map(|node| node.label().expect("a button without a name")).collect()
}

/// The names of everything that Tab reaches, until it is back at the start.
fn tabbed(user: &mut User) -> Vec<String> {
    let start = focused(user);
    let mut found = Vec::new();
    for _ in 0..60 {
        user.press(Key::Tab, NONE);
        let now = focused(user);
        if now == start {
            return found;
        }
        found.push(now.1);
    }
    panic!("Tab never came back: {found:?}");
}

#[test]
fn reading_aloud() {
    let folder = Folder::new("aloud");
    let root = &folder.0;
    fs::create_dir(root.join("inner")).unwrap();
    fs::write(root.join("a.txt"), "12345").unwrap();
    fs::write(root.join("b.txt"), "").unwrap();
    let mut user = User::new(Some(root.clone()));
    assert_eq!(
        focused(&mut user),
        (Role::TextInput, format!("Search in {}", root.file_name().unwrap().to_str().unwrap()))
    );

    // Going through the list reads the rows, though the focus stays in the box.
    user.press(Key::ArrowDown, NONE);
    let (role, text) = focused(&mut user);
    assert!(role == Role::ListBoxOption && text.starts_with("inner, Folder, 20"), "{text}");
    user.press(Key::ArrowDown, NONE);
    let tree = spoken(&mut user);
    let row = tree.state().focus().unwrap();
    assert!(row.label().unwrap().starts_with("a.txt, 5 B, 20"), "{:?}", row.label());
    assert_eq!((row.is_selected(), row.position_in_set(), row.size_of_set()), (Some(true), Some(2), Some(3)));
    let list = row.parent().unwrap();
    assert_eq!((list.role(), list.label().unwrap()), (Role::ListBox, "Files".into()));
    let mut nodes = Vec::new();
    all(tree.state().root(), &mut nodes);
    let live: Vec<_> = nodes.iter().filter(|node| node.role() == Role::Label && node.live() == Live::Polite).collect();
    let name = root.file_name().unwrap().to_str().unwrap();
    assert_eq!(live.len(), 1, "{:?}", live.iter().map(|node| (node.role(), node.value())).collect::<Vec<_>>());
    assert_eq!(live[0].value().unwrap(), format!("{name}: 1 folder, 2 files"));

    // Picking things that aren't next to each other.
    user.press(Key::ArrowDown, CTRL);
    let tree = spoken(&mut user);
    let row = tree.state().focus().unwrap();
    assert!(row.label().unwrap().starts_with("b.txt") && row.is_selected() == Some(false));
    assert_eq!(user.window.all_selected(), [root.join("a.txt")]);
    user.press(Key::ArrowUp, CTRL);
    user.press(Key::ArrowUp, CTRL);
    user.press(Key::Space, CTRL);
    assert_eq!(user.window.all_selected(), [root.join("inner"), root.join("a.txt")]);
    assert_eq!(user.window.text, "");
    user.press(Key::Space, CTRL);
    assert_eq!(user.window.all_selected(), [root.join("a.txt")]);

    // Typing goes back to the text.
    user.frame(vec![Event::Text("x".into())]);
    assert_eq!(focused(&mut user).0, Role::TextInput);
    user.press(Key::Escape, NONE);

    // The question says what it is about.
    user.press(Key::ArrowDown, NONE);
    user.press(Key::Delete, Modifiers::SHIFT);
    user.wait("the question", |window| window.destroying().is_some());
    user.frame(Vec::new());
    let tree = spoken(&mut user);
    assert_eq!(tree.state().focus().unwrap().label().unwrap(), "Cancel");
    let title = tree.state().active_dialog().unwrap().label().unwrap();
    assert!(title.contains("“inner” permanently?") && title.ends_with("This can't be undone."), "{title}");
    user.press(Key::Escape, NONE);
    assert!(root.join("inner").exists() && user.window.destroying().is_none());
}

#[test]
fn everything_with_tab() {
    let folder = Folder::new("tab");
    let root = &folder.0;
    let deep = root.join("one").join("a very long name that takes much space in the window".repeat(3));
    fs::create_dir_all(&deep).unwrap();
    (0..3).for_each(|i| fs::write(deep.join(format!("{i}")), vec![0; i]).unwrap());
    let mut user = User::new(Some(root.clone()));
    user.window.open(Some(root.join("one")), None);
    user.settle();
    user.window.open(Some(deep.clone()), None);
    user.settle();
    user.press(Key::ArrowLeft, ALT);
    user.press(Key::ArrowRight, ALT);
    user.press(Key::ArrowLeft, ALT);

    let reached = tabbed(&mut user);
    assert_eq!(reached.iter().cloned().collect::<BTreeSet<_>>(), buttons(&mut user));
    for name in ["Back", "Forward", "Up", "one", "Sort by name, sorted up", "Sort by size", "Sort by modified"] {
        assert!(reached.iter().any(|one| one == name), "{name}: {reached:?}");
    }
    // Folders that don't fit still have their name.
    assert!(!reached.iter().any(|name| name.contains('…')), "{reached:?}");

    let go_to = |user: &mut User, name: &str| {
        for _ in 0..60 {
            if focused(user).1 == name {
                return;
            }
            user.press(Key::Tab, NONE);
        }
        panic!("Tab doesn't reach {name}");
    };
    // Back until there is nothing to go back to. Then the search box has the keys again.
    go_to(&mut user, "Back");
    user.press(Key::Space, NONE);
    assert_eq!(user.window.place(), Some(&**root));
    user.settle();
    assert_eq!(focused(&mut user).0, Role::TextInput);
    // A folder in the path.
    user.window.open(Some(deep.clone()), None);
    user.settle();
    go_to(&mut user, "one");
    user.press(Key::Enter, NONE);
    assert_eq!(user.window.place(), Some(&*root.join("one")));
    // The folder that it came from is selected, so that is read now.
    let (role, text) = focused(&mut user);
    assert!(role == Role::ListBoxOption && text.starts_with("a very long name"), "{role:?} {text}");
    user.press(Key::Enter, NONE);
    assert_eq!(user.window.place(), Some(&*deep));
    user.settle();

    // A title can be used again and again, and Escape leads back.
    go_to(&mut user, "Sort by size");
    user.press(Key::Enter, NONE);
    user.wait("the largest", |window| window.shown().unwrap().found.row(0).name == "2");
    assert_eq!(focused(&mut user).1, "Sort by size, sorted down");
    user.press(Key::Space, NONE);
    user.wait("the smallest", |window| window.shown().unwrap().found.row(0).name == "0");
    assert_eq!(focused(&mut user).1, "Sort by size, sorted up");
    user.press(Key::Escape, NONE);
    user.settle();
    assert_eq!(focused(&mut user).0, Role::TextInput);

    // Without going there. Holding the key sorts once.
    let event = |key, pressed| vec![Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: CTRL }];
    for (key, order) in [
        (Key::Num1, Order::new(By::Name, false)),
        (Key::Num2, Order::new(By::Size, true)),
        (Key::Num3, Order::new(By::Modified, true)),
        (Key::Num3, Order::new(By::Modified, false)),
    ] {
        // egui itself notices that the later ones are repeats.
        (0..4).for_each(|_| user.frame(event(key, true)));
        user.frame(event(key, false));
        user.wait("the order", |window| window.shown().unwrap().wanted.order == order);
    }
    // Not while a new name is typed.
    user.press(Key::ArrowDown, NONE);
    user.press(Key::F2, NONE);
    user.press(Key::Num1, CTRL);
    assert!(user.window.naming().is_some());
    assert_eq!(user.window.shown().unwrap().wanted.order, Order::new(By::Modified, false));
}

#[test]
fn problems_and_questions_by_keyboard() {
    let folder = Folder::new("problems");
    let root = folder.0.clone();
    fs::create_dir_all(root.join("sub")).unwrap();
    for i in 0..30 {
        fs::write(root.join(format!("f{i:02}")), "1").unwrap();
    }
    fs::write(root.join("sub").join("f00"), "22").unwrap();
    let mut user = User::new(Some(root.clone()));
    let go_to = |user: &mut User, name: &str| {
        for _ in 0..60 {
            if focused(user).1 == name {
                return;
            }
            user.press(Key::Tab, NONE);
        }
        panic!("Tab doesn't reach {name}");
    };
    // Moving to the same folder fails for each one.
    user.press(Key::A, CTRL);
    let paths = clipboard(&mut user, Event::Cut).unwrap();
    user.frame(vec![Event::Paste(paths)]);
    user.wait("the answer", |window| window.status().contains("didn't work"));
    go_to(&mut user, "What didn't work");
    let top = |user: &mut User| {
        let tree = spoken(user);
        let mut nodes = Vec::new();
        all(tree.state().root(), &mut nodes);
        let first = nodes.iter().find(|node| node.value().is_some_and(|text| text.starts_with("“f00”"))).unwrap();
        first.bounding_box().unwrap().y0
    };
    let before = top(&mut user);
    let chosen = user.all_selected();
    (0..6).for_each(|_| user.press(Key::PageDown, NONE));
    let after = top(&mut user);
    assert!(after < before - 200.0, "the list has to scroll: {before} {after}");
    assert_eq!(focused(&mut user).1, "What didn't work");
    assert_eq!(user.all_selected(), chosen, "those keys weren't for the files");
    go_to(&mut user, "Close this list");
    user.press(Key::Enter, NONE);
    assert!(!buttons(&mut user).contains("Close this list"));
    // Selecting everything leaves no single row to read.
    assert_eq!(focused(&mut user).0, Role::TextInput);

    // A taken name: Tab stays in the question.
    user.press(Key::Escape, NONE);
    user.window.open(Some(root.clone()), Some(root.join("f00")));
    user.wait("the file", |window| window.selected() == Some(root.join("f00")));
    let paths = clipboard(&mut user, Event::Copy).unwrap();
    user.window.open(Some(root.join("sub")), None);
    user.settle();
    user.frame(vec![Event::Paste(paths)]);
    user.wait("the question", |window| window.question().is_some());
    user.frame(Vec::new());
    let title = spoken(&mut user).state().active_dialog().unwrap().label().unwrap();
    assert!(title.starts_with("“f00” is already there in "), "{title}");
    assert_eq!(focused(&mut user).1, "Keep both");
    assert_eq!(tabbed(&mut user), ["Skip", "Replace", "Cancel, copy nothing"]);
    user.press(Key::Enter, NONE);
    user.finish("Copied");
    assert!(root.join("sub").join("f00 (2)").exists());

    // Undo says what it takes back.
    user.window.open(Some(root.clone()), Some(root.join("f05")));
    user.wait("the file", |window| window.selected() == Some(root.join("f05")));
    user.press(Key::F2, NONE);
    user.frame(vec![Event::Text("new".into())]);
    user.press(Key::Enter, NONE);
    user.finish("Renamed");
    let undo = "Undo: Give “f05” its old name back";
    go_to(&mut user, undo);
    user.press(Key::Space, NONE);
    user.finish("");
    user.wait("the undo", |_| root.join("f05").exists() && !root.join("new").exists());
}

/// Sorting with the keys in a search, and what is read there.
#[test]
fn a_search_by_keyboard() {
    let folder = Folder::new("aloud-search");
    let entry = |name, parent, size, is_dir| Entry { name, parent, size, used: size, modified: 0, is_dir };
    let mut builder = IndexBuilder::default();
    builder.push(entry(b"C:", None, 0, true)).unwrap();
    builder.push(entry(b"report small", Some(0), 1, false)).unwrap();
    builder.push(entry(b"report large", Some(0), 2048, false)).unwrap();
    let file = folder.0.join("names.ggb");
    builder.finish().unwrap().0.save(&file).unwrap();
    let mut user = User::with_source(None, Source::File(file));
    user.frame(vec![Event::Text("report".into())]);
    user.wait("the results", |window| window.shown().is_some_and(|answer| answer.wanted.text == "report"));
    assert_eq!(focused(&mut user).0, Role::TextInput);
    user.press(Key::Num2, CTRL);
    user.wait("the largest", |window| window.shown().unwrap().wanted.order == Order::new(By::Size, true));
    assert_eq!(user.window.text, "report");
    user.press(Key::ArrowDown, NONE);
    let (role, text) = focused(&mut user);
    assert!(role == Role::ListBoxOption && text.starts_with("report large, 2") && text.contains(", in C:"), "{text}");
    // Typing on is about the text again, even while the old results are still there.
    user.ctx.enable_accesskit();
    // With few processor cores, the new ones are often there at once. Then it tries again, and with one core that can
    // be in vain.
    let had_old = (0..40).any(|_| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 700.0))),
            focused: true,
            events: vec![Event::Text(" l".into())],
            ..RawInput::default()
        };
        let output = user.ctx.run_ui(input, |ui| user.window.show(ui));
        let update = output.platform_output.accesskit_update.clone().unwrap();
        output.drop_without_applying_deltas();
        let had_old = user.window.selected().is_some();
        let tree = accesskit_consumer::Tree::new(update, true);
        assert_eq!(tree.state().focus().unwrap().role(), Role::TextInput);
        let text = user.window.text.clone();
        user.wait("the next results", |window| window.shown().is_some_and(|answer| answer.wanted.text == text));
        user.press(Key::ArrowDown, NONE);
        assert!(user.window.selected().is_some());
        had_old
    });
    if !had_old {
        eprintln!("not tested with old results, because the new ones always came at once");
    }
}

/// The list of the folder is still there then.
#[test]
fn showing_a_result_in_the_same_folder() {
    let folder = Folder::new("same");
    let root = folder.0.clone();
    (0..3).for_each(|i| fs::write(root.join(format!("file{i}")), "").unwrap());
    let mut builder = IndexBuilder::default();
    let entry = |name, parent, is_dir| Entry { name, parent, size: 0, used: 0, modified: 0, is_dir };
    let mut parent = None;
    for part in root.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let name = part.file_name().unwrap_or(part.as_os_str()).to_str().unwrap().trim_end_matches('\\');
        parent = Some(builder.push(entry(name.as_bytes(), parent, true)).unwrap());
    }
    builder.push(entry(b"file1", parent, false)).unwrap();
    let index = root.join("names.ggb");
    builder.finish().unwrap().0.save(&index).unwrap();
    let mut user = User::with_source(Some(root.clone()), Source::File(index));
    user.type_text("file1");
    user.wait("the result", |window| window.shown().is_some_and(|answer| answer.found.len() == 1));
    user.press(Key::ArrowDown, NONE);
    user.press(Key::Enter, CTRL);
    user.settle();
    assert_eq!((user.window.place(), &*user.window.text), (Some(&*root), ""));
    assert_eq!(user.window.selected(), Some(root.join("file1")));
    let (role, text) = focused(&mut user);
    assert!(role == Role::ListBoxOption && text.starts_with("file1"), "{text}");
    // Back to the search with its selected result, though the last keys were text.
    user.type_text("x");
    user.press(Key::ArrowLeft, ALT);
    user.wait("the results", |window| window.text == "file1" && window.selected().is_some());
    let (role, text) = focused(&mut user);
    assert!(role == Role::ListBoxOption && text.starts_with("file1"), "{role:?} {text}");
}

/// Windows' own functions would take a name with a dot at the end for another one, so it can't go to the bin.
#[test]
#[cfg(windows)]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn replacing_for_good() {
    let folder = Folder::new("replace-good");
    let root = folder.0.clone();
    fs::create_dir(root.join("sub")).unwrap();
    let literal = |name: &str| format!(r"\\?\{}\{name}", root.display());
    let read = |name: &str| fs::read_to_string(literal(name)).ok();
    for (name, text) in [("f.", "new"), (r"sub\f.", "old"), ("g", "new"), (r"sub\g", "old")] {
        fs::write(literal(name), text).unwrap();
    }
    let mut user = User::new(Some(root.clone()));
    user.press(Key::ArrowDown, NONE);
    user.press(Key::ArrowDown, NONE);
    user.press(Key::ArrowDown, SHIFT);
    assert_eq!(user.all_selected(), ["f.", "g"]);
    let paths = clipboard(&mut user, Event::Copy).unwrap();
    user.window.open(Some(root.join("sub")), None);
    user.settle();
    user.frame(vec![Event::Paste(paths)]);
    user.wait("the question", |window| window.question().is_some());
    user.frame(Vec::new());
    let title = |user: &mut User| spoken(user).state().active_dialog().unwrap().label().unwrap();
    let warning = "If you replace it, the old one is deleted permanently.";
    let (mut asked, start) = (Vec::new(), Instant::now());
    while let Some(clash) = user.window.question().and_then(|question| question.clash().cloned()) {
        assert_eq!((clash.is_final, title(&mut user).ends_with(warning)), (clash.name == "f.", clash.name == "f."));
        assert_eq!(focused(&mut user).1, "Keep both");
        if clash.is_final {
            // A click that came too early means nothing.
            assert!(!buttons(&mut user).contains("Replace permanently") && !buttons(&mut user).contains("Replace"));
            assert_eq!(read(r"sub\f.").unwrap(), "old");
            user.wait("the button", |_| start.elapsed() > Duration::from_millis(1500));
            user.click_text("Replace permanently");
        } else {
            user.click_text("Skip");
        }
        asked.push(clash.name);
        user.frame(Vec::new());
    }
    asked.sort();
    assert_eq!(asked, ["f.", "g"]);
    user.finish("Copied");
    assert_eq!([read(r"sub\f."), read(r"sub\g"), read("f.")].map(Option::unwrap), ["new", "old", "new"]);
    fs::remove_file(literal("f.")).unwrap();
    fs::remove_file(literal(r"sub\f.")).unwrap();
}

/// Undoing a copy that can't go to the bin asks first.
#[test]
#[cfg(windows)]
#[ignore = "needs GGB_BROWSE_FOLDER"]
fn undo_asks() {
    let folder = Folder::new("undo-asks");
    let root = folder.0.clone();
    fs::create_dir(root.join("sub")).unwrap();
    let literal = |name: &str| format!(r"\\?\{}\{name}", root.display());
    let read = |name: &str| fs::read_to_string(literal(name)).ok();
    fs::write(literal("f."), "text").unwrap();
    let mut user = User::new(Some(root.clone()));
    user.press(Key::ArrowDown, NONE);
    user.press(Key::ArrowDown, NONE);
    assert_eq!(user.all_selected(), ["f."]);
    let paths = clipboard(&mut user, Event::Copy).unwrap();
    user.window.open(Some(root.join("sub")), None);
    user.settle();
    user.frame(vec![Event::Paste(paths)]);
    user.finish("Copied");
    for answer in ["Cancel", "Delete permanently"] {
        user.press(Key::Z, Modifiers::COMMAND);
        user.wait("the question", |window| window.destroying().is_some());
        user.frame(Vec::new());
        let title = spoken(&mut user).state().active_dialog().unwrap().label().unwrap();
        assert!(title.starts_with("Undo copying by deleting “f.” permanently?"), "{title}");
        assert_eq!((focused(&mut user).1.as_str(), read(r"sub\f.")), ("Cancel", Some("text".into())));
        let start = Instant::now();
        user.wait("the button", |_| start.elapsed() > Duration::from_millis(700));
        user.click_text(answer);
        user.finish(if answer == "Cancel" {
            "Not undone, so the copies stay."
        } else {
            "Deleted “f.” permanently."
        });
        assert_eq!(read(r"sub\f.").is_some(), answer == "Cancel");
    }
    assert_eq!(read("f.").unwrap(), "text");
    fs::remove_file(literal("f.")).unwrap();
}

/// The same user with a window of their own settings.
fn with_settings(folder: &Path, settings: &Path) -> User {
    let mut user = User::new(None);
    let options = Options {
        source: Some(Source::Service(r"\\.\pipe\ggbrowser-not-there".into())),
        folder: Some(folder.to_owned()),
        lists: Some(Path::new(env!("CARGO_TARGET_TMPDIR")).join("lists")),
        settings: Some(settings.to_owned()),
        ..Options::default()
    };
    user.ctx = egui::Context::default();
    user.window = Window::new(options, &user.ctx);
    user.wait("the first list", |window| window.shown().is_some());
    user
}

#[test]
fn side_bar() {
    let folder = Folder::new("side");
    let [one, two] = ["first place", "second place"].map(|name| folder.0.join(name));
    [&one, &two].into_iter().for_each(|place| fs::create_dir(place).unwrap());
    fs::create_dir(one.join("deep")).unwrap();
    let settings = folder.0.join("kept").join("settings.txt");
    fs::create_dir(folder.0.join("kept")).unwrap();
    fs::write(&settings, "look light\n").unwrap();
    let mut user = with_settings(&one, &settings);
    assert!(!buttons(&mut user).contains("second place"));

    // Pinning with the key, once however long it is held, and with the mouse.
    for (repeat, pressed) in [(false, true), (true, true), (false, false)] {
        user.frame(vec![Event::Key { key: Key::D, physical_key: None, pressed, repeat, modifiers: CTRL }]);
    }
    assert_eq!(user.window.status(), "Pinned “first place”.");
    user.window.open(Some(two.clone()), None);
    user.settle();
    user.click_text("Pin this folder");
    assert_eq!(user.window.status(), "Pinned “second place”.");
    // The side bar comes first, so this isn't the one in the path.
    user.click_text("first place");
    user.settle();
    user.check(&one);
    // Typing goes to the search at once.
    user.type_text("x");
    assert_eq!(user.window.text, "x");
    user.press(Key::Escape, NONE);
    user.press(Key::ArrowLeft, Modifiers::ALT);
    assert_eq!(user.window.place(), Some(&*two));

    // With the keyboard, and then typing goes to the search as well.
    for _ in 0..60 {
        if focused(&mut user).1 == "first place" {
            break;
        }
        user.press(Key::Tab, Modifiers::SHIFT);
    }
    user.press(Key::Enter, NONE);
    assert_eq!(user.window.place(), Some(&*one));
    assert_eq!(focused(&mut user).0, Role::TextInput);

    // A pinned folder keeps its place when it gets another name.
    user.window.open(Some(folder.0.clone()), Some(one.clone()));
    user.settle();
    user.press(Key::F2, NONE);
    user.type_text("new name");
    user.press(Key::Enter, NONE);
    user.wait("the new name", |window| window.status().starts_with("Renamed"));
    assert!(buttons(&mut user).contains("new name") && !buttons(&mut user).contains("first place"));

    // The drives are there, and lead to their folders.
    let drive = user.window.place().unwrap().ancestors().last().unwrap().to_owned();
    let sign =
        if cfg!(windows) { format!("({})", drive.to_str().unwrap().trim_end_matches('\\')) } else { "Computer".into() };
    let start = Instant::now();
    let name = loop {
        if let Some(name) = buttons(&mut user).into_iter().find(|name| name.contains(&sign) && name.ends_with(" free"))
        {
            break name;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", buttons(&mut user));
        std::thread::sleep(Duration::from_millis(20));
    };
    user.click_text(name.split(", ").next().unwrap());
    user.settle();
    assert_eq!(user.window.place(), Some(&*drive));
    user.click_text("Home");
    user.settle();
    assert_eq!(user.window.place(), None);
    assert!(!buttons(&mut user).contains("Pin this folder"));

    // The look changes at once, and all of it is there the next time.
    assert!(!user.ctx.global_style().visuals.dark_mode);
    user.click_text("Dark look");
    user.frame(Vec::new());
    assert!(user.ctx.global_style().visuals.dark_mode);
    // Closing waits until it is saved.
    drop(user);
    let mut user = with_settings(&two, &settings);
    assert!(user.ctx.global_style().visuals.dark_mode);
    assert!(buttons(&mut user).contains("new name"));
    user.click_text("Unpin this folder");
    assert_eq!(user.window.status(), "Unpinned “second place”.");
    drop(user);
    let text = fs::read_to_string(&settings).unwrap();
    assert!(text.starts_with("look dark\n") && text.contains("new name") && !text.contains("second place"), "{text}");
}

#[test]
fn narrow_window() {
    let folder = Folder::new("narrow");
    let mut user = User::new(Some(folder.0.clone()));
    let texts = |user: &mut User, width: f32| {
        let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 500.0)));
        let mut found = Vec::new();
        // The first one still has the old size.
        for _ in 0..2 {
            let time = Some(user.start.elapsed().as_secs_f64());
            let input = RawInput { screen_rect, time, focused: true, ..RawInput::default() };
            let output = user.ctx.run_ui(input, |ui| user.window.show(ui));
            found = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some((text.galley.text().to_owned(), text.visual_bounding_rect())),
                    _ => None,
                })
                .collect();
            output.drop_without_applying_deltas();
        }
        found
    };
    let has = |found: &[(String, Rect)], wanted: &str| found.iter().any(|(text, _)| text == wanted);
    let wide = texts(&mut user, 900.0);
    assert!(has(&wide, "Pin this folder"));
    // Without the side bar, the path leads home.
    for width in [700.0, 420.0] {
        let narrow = texts(&mut user, width);
        assert!(has(&narrow, "Home") && !has(&narrow, "Pin this folder"));
        for (text, place) in narrow.iter().filter(|(text, _)| !text.is_empty()) {
            assert!(place.right() <= width + 1.0, "{text} ends at {}", place.right());
        }
    }
}

/// A folder with two folders in it, and files in the first.
fn two_places(name: &str) -> (Folder, PathBuf, PathBuf) {
    let folder = Folder::new(name);
    let [left, right] = ["left", "right"].map(|name| folder.0.join(name));
    [&left, &right].into_iter().for_each(|place| fs::create_dir(place).unwrap());
    for name in ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt"] {
        fs::write(left.join(name), format!("text of {name}")).unwrap();
    }
    (folder, left, right)
}

#[test]
fn tabs() {
    let (folder, left, right) = two_places("tabs");
    let mut user = User::new(Some(left.clone()));
    user.press(Key::ArrowDown, NONE);
    user.press(Key::ArrowDown, NONE);
    // Held down, it is still only one.
    for (repeat, pressed) in [(false, true), (true, true), (false, false)] {
        user.frame(vec![Event::Key { key: Key::T, physical_key: None, pressed, repeat, modifiers: CTRL }]);
    }
    user.settle();
    assert_eq!((user.window.tabs(), user.selected()), ((2, 1), None));
    user.check(&left);
    user.window.open(Some(right.clone()), None);
    user.settle();
    user.press(Key::Tab, CTRL);
    user.wait("the first tab", |window| window.selected().is_some());
    user.check(&left);
    assert_eq!((user.window.tabs(), user.selected().as_deref()), ((2, 0), Some("b.txt")));
    // Each has its own way back.
    user.press(Key::ArrowLeft, Modifiers::ALT);
    user.check(&left);
    user.press(Key::Tab, CTRL | SHIFT);
    user.check(&right);
    user.press(Key::ArrowLeft, Modifiers::ALT);
    user.check(&left);
    user.press(Key::ArrowRight, Modifiers::ALT);

    // A renamed folder is found again by a tab that wasn't open.
    user.press(Key::Tab, CTRL);
    user.window.open(Some(folder.0.clone()), Some(right));
    user.settle();
    user.press(Key::F2, NONE);
    user.type_text("new");
    user.press(Key::Enter, NONE);
    user.finish("Renamed");
    user.press(Key::Tab, CTRL);
    user.check(&folder.0.join("new"));

    // The same search in both, and each has its results.
    user.press(Key::W, CTRL);
    assert_eq!((user.window.tabs(), user.window.place()), ((1, 0), Some(&*folder.0)));
    user.press(Key::W, CTRL);
    assert_eq!(user.window.tabs(), (1, 0));
}

fn index(folder: &Path) -> Source {
    let entry = |name, size, is_dir: bool| Entry {
        name,
        parent: (!is_dir).then_some(0),
        size,
        used: size,
        modified: 0,
        is_dir,
    };
    let mut builder = IndexBuilder::default();
    builder.push(entry(b"C:", 0, true)).unwrap();
    builder.push(entry(b"report.pdf", 10, false)).unwrap();
    builder.push(entry(b"report.png", 5 << 20, false)).unwrap();
    let file = folder.join("names.ggb");
    builder.finish().unwrap().0.save(&file).unwrap();
    Source::File(file)
}

#[test]
fn searches_in_tabs_and_filters() {
    let folder = Folder::new("filters");
    let mut user = User::with_source(None, index(&folder.0));
    let found = |count| move |window: &Window| window.answer.as_ref().is_some_and(|answer| answer.total == count);
    assert!(user.see_text("Any kind").is_none());
    user.type_text("report");
    user.wait("both", found(2));
    user.press(Key::T, CTRL);
    user.type_text("report");
    user.wait("both in the new tab", found(2));
    // The same text as in the open tab.
    user.press(Key::Tab, CTRL);
    user.wait("both in the first tab", found(2));

    user.click_text("Any kind");
    user.click_text("Picture");
    user.wait("the picture", found(1));
    assert_eq!(user.names(), ["report.png"]);
    user.click_text("Any size");
    user.click_text("Over 10 MB");
    user.wait("nothing", found(0));
    // The other tab has its own.
    user.press(Key::Tab, CTRL);
    user.wait("both again", found(2));
    user.press(Key::Tab, CTRL);
    user.wait("nothing again", found(0));
    // A new search starts without them.
    user.press(Key::Escape, NONE);
    user.type_text("report");
    user.wait("both without filters", found(2));
}

#[test]
fn side_by_side() {
    let (folder, left, right) = two_places("two-sides");
    let mut user = User::new(Some(left.clone()));
    user.press(Key::F4, NONE);
    assert_eq!(user.window.other_place(), Some(Some(&*left)));
    user.press(Key::F6, NONE);
    user.window.open(Some(right.clone()), None);
    user.settle();
    user.check(&right);
    assert_eq!(user.window.other_place(), Some(Some(&*left)));

    // A click on a file on the other side goes there and selects it.
    user.click_text("c.txt");
    user.settle();
    user.check(&left);
    assert_eq!(user.selected().as_deref(), Some("c.txt"));
    user.press(Key::ArrowDown, SHIFT);
    assert_eq!(user.all_selected(), ["c.txt", "d.txt"]);
    // Keys stay on this side, and the other one keeps its folder.
    assert_eq!(user.window.other_place(), Some(Some(&*right)));

    // Each side has its own search.
    user.type_text("abc");
    user.press(Key::F6, NONE);
    assert_eq!(user.window.text, "");
    user.press(Key::F6, NONE);
    assert_eq!(user.window.text, "abc");
    user.press(Key::Escape, NONE);
    user.settle();
    user.click_text("c.txt");
    user.press(Key::ArrowDown, SHIFT);

    // Copying and moving to it, without the clipboard.
    user.window.run(Do::CopyAcross, &user.ctx.clone());
    user.finish("Copied 2 things to “right”.");
    assert_eq!(fs::read(right.join("d.txt")).unwrap(), b"text of d.txt");
    assert!(left.join("d.txt").exists());
    user.press(Key::Escape, NONE);
    user.click_text("g.txt");
    user.window.run(Do::MoveAcross, &user.ctx.clone());
    user.finish("Moved “g.txt” to “right”.");
    assert!(right.join("g.txt").exists() && !left.join("g.txt").exists());
    user.press(Key::F6, NONE);
    user.wait("the other list", |window| window.shown().is_some_and(|answer| answer.found.len() == 3));
    user.check(&right);

    // A tab remembers both sides.
    user.press(Key::T, CTRL);
    assert_eq!(user.window.other_place(), None);
    user.press(Key::Tab, CTRL);
    user.check(&right);
    assert_eq!(user.window.other_place(), Some(Some(&*left)));

    // Renaming the folder that the other side shows.
    user.window.open(Some(folder.0.clone()), Some(left));
    user.settle();
    user.press(Key::F2, NONE);
    user.type_text("new");
    user.press(Key::Enter, NONE);
    user.finish("Renamed");
    assert_eq!(user.window.other_place(), Some(Some(&*folder.0.join("new"))));
    user.press(Key::F6, NONE);
    user.settle();
    user.check(&folder.0.join("new"));
    user.press(Key::F4, NONE);
    assert_eq!(user.window.other_place(), None);
    user.check(&folder.0.join("new"));
}

#[test]
fn grid() {
    let (_folder, left, _) = two_places("grid");
    let mut user = User::new(Some(left));
    user.press(Key::G, CTRL);
    let line = |user: &mut User, name: &str| user.find_text(name).y;
    let top = line(&mut user, "a.txt");
    let across = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt", "f.txt", "g.txt"]
        .into_iter()
        .filter(|name| (line(&mut user, name) - top).abs() < 10.0)
        .count();
    assert!((2..7).contains(&across), "{across}");
    let names = user.names();
    for (key, at) in [
        (Key::ArrowDown, 0),
        (Key::ArrowRight, 1),
        (Key::ArrowDown, 1 + across),
        (Key::ArrowUp, 1),
        (Key::ArrowLeft, 0),
        (Key::ArrowLeft, 0),
    ] {
        user.press(key, NONE);
        assert_eq!(user.selected().as_ref(), Some(&names[at.min(6)]), "{key:?}");
    }
    user.click_text("b.txt");
    assert_eq!(user.selected().as_deref(), Some("b.txt"));
    // While typing, these keys are for the text.
    user.type_text("xy");
    user.press(Key::ArrowLeft, NONE);
    user.type_text("z");
    assert_eq!(user.window.text, "xzy");
}

#[test]
fn list_of_actions() {
    let (_folder, left, _) = two_places("actions");
    let mut user = User::new(Some(left.clone()));
    user.press(Key::ArrowDown, NONE);
    user.press(Key::K, CTRL);
    assert!(user.window.is_finding());
    // What can't be done now isn't there.
    assert!(user.see_text("Rename").is_some() && user.see_text("Go back").is_none());
    user.type_text("TAB new");
    user.press(Key::ArrowDown, NONE);
    user.press(Key::Enter, NONE);
    assert_eq!((user.window.tabs(), user.window.is_finding()), ((2, 1), false));
    assert_eq!(user.window.text, "", "typed into the list of actions only");
    user.press(Key::K, CTRL);
    user.type_text("no such thing");
    user.press(Key::Enter, NONE);
    assert!(user.window.is_finding());
    user.press(Key::Escape, NONE);
    assert!(!user.window.is_finding());
    user.type_text("q");
    assert_eq!(user.window.text, "q");
    assert_eq!(fs::read_dir(left).unwrap().count(), 7);
}

#[test]
fn menu_of_a_file() {
    let (_folder, left, _) = two_places("menu");
    let mut user = User::new(Some(left.clone()));
    let at = user.find_text("c.txt");
    user.mouse(at, PointerButton::Secondary);
    assert_eq!(user.selected().as_deref(), Some("c.txt"));
    if user.see_text("Rename").is_none() {
        user.mouse(at, PointerButton::Secondary);
    }
    assert!(user.see_text("Copy to the other side").is_none());
    user.click_text("Rename");
    user.settle();
    assert_eq!(user.window.naming().map(|(name, _)| name.to_owned()).as_deref(), Some("c.txt"));
    user.press(Key::Escape, NONE);
    // Of several, all stay selected.
    user.press(Key::ArrowDown, SHIFT);
    let at = user.find_text("d.txt");
    user.mouse(at, PointerButton::Secondary);
    assert_eq!(user.all_selected(), ["c.txt", "d.txt"]);
}

#[test]
fn preview_and_recent_files() {
    let (folder, left, _) = two_places("recent");
    let settings = folder.0.join("settings.txt");
    let mut user = with_settings(&left, &settings);
    user.press(Key::ArrowDown, NONE);
    user.find_text("text of a.txt");
    user.press(Key::P, CTRL);
    assert!(user.see_text("text of a.txt").is_none());
    user.press(Key::P, CTRL);
    drop(user);

    // Only what was really opened, and not what can't be.
    let mut user = with_settings(&left, &settings);
    let opener = |file: &Path, _| {
        if file.ends_with("b.txt") { Err(io::Error::other("out of order")) } else { Ok(!file.ends_with("c.txt")) }
    };
    user.window = Window::new(
        Options {
            source: Some(Source::Service(r"\\.\pipe\ggbrowser-not-there".into())),
            folder: Some(left.clone()),
            opener: Some(Arc::new(opener)),
            lists: Some(Path::new(env!("CARGO_TARGET_TMPDIR")).join("lists")),
            settings: Some(settings),
            ..Options::default()
        },
        &user.ctx,
    );
    user.wait("the list", |window| window.shown().is_some());
    for _ in 0..4 {
        user.press(Key::ArrowDown, NONE);
        user.press(Key::Enter, NONE);
        user.wait("the answer", |window| !window.status().starts_with("Opening"));
    }
    user.window.open(None, None);
    user.settle();
    let names = user.names();
    assert_eq!(names[names.len() - 2..], ["d.txt", "a.txt"]);
    let row = user.find_text("a.txt");
    user.mouse(row, PointerButton::Primary);
    assert_eq!(user.window.selected(), Some(left.join("a.txt")));
    user.press(Key::Delete, NONE);
    assert_eq!(user.window.status(), "Press Ctrl+Enter to go to the folder of the file first.");
    assert!(left.join("a.txt").exists());
    user.press(Key::Enter, CTRL);
    user.check(&left);
    assert_eq!(user.selected().as_deref(), Some("a.txt"));
    user.window.run(Do::ForgetOpened, &user.ctx.clone());
    user.window.open(None, None);
    user.settle();
    assert!(!user.names().contains(&"a.txt".into()));
}

/// Says what it is told to, like the real one but without a trial's words.
struct Fake(StandIn);

impl Installer for Fake {
    fn install(&self, owner: Owner) -> io::Result<bool> {
        self.0.install(owner)
    }

    fn progress(&self) -> io::Result<Vec<Progress>> {
        self.0.progress()
    }

    fn remove(&self, owner: Owner) -> io::Result<bool> {
        self.0.remove(owner)
    }
}

fn first_start(settings: &Path) -> (User, Arc<Fake>) {
    let fake = Arc::new(Fake(StandIn::new(vec!["C:".into(), "D:".into()], Duration::from_millis(150))));
    let mut user = User::new(None);
    user.ctx = egui::Context::default();
    user.window = Window::new(
        Options {
            source: Some(Source::Service(r"\\.\pipe\ggbrowser-not-there".into())),
            lists: Some(Path::new(env!("CARGO_TARGET_TMPDIR")).join("lists")),
            settings: Some(settings.to_owned()),
            setup: Some(fake.clone()),
            ..Options::default()
        },
        &user.ctx,
    );
    user.wait("the first list", |window| window.shown().is_some());
    user.wait("whether there is a service", |window| !window.status().is_empty());
    (user, fake)
}

#[test]
fn first_start_and_later() {
    let (folder, left, _) = two_places("welcome");
    let settings = folder.0.join("settings.txt");
    let (mut user, _) = first_start(&settings);
    assert!(user.window.is_welcome());
    assert_eq!(user.window.status(), "Search isn't set up yet");
    // The drives aren't on the screen, so the keys must not reach them.
    for key in [Key::ArrowDown, Key::Enter, Key::ArrowDown] {
        user.press(key, NONE);
        user.press(Key::A, CTRL);
        assert_eq!((user.window.place(), user.window.all_selected().len()), (None, 0));
    }
    // Folders and searches work, and Home still has the question afterwards.
    user.window.open(Some(left), None);
    user.settle();
    assert!(!user.window.is_welcome());
    user.click_text("Home");
    user.settle();
    assert!(user.window.is_welcome());
    user.click_text("Not now, just browse");
    user.settle();
    assert!(!user.window.is_welcome());
    user.type_text("x");
    assert_eq!(user.window.text, "x");
    drop(user);

    // It doesn't ask again, but it is still there.
    let (mut user, fake) = first_start(&settings);
    for _ in 0..5 {
        user.settle();
        assert!(!user.window.is_welcome());
    }
    user.type_text("report");
    user.find_text("Searching everywhere needs a short setup");
    // Both say the same, and this is the one in the middle.
    user.press(Key::K, CTRL);
    user.type_text("set up");
    user.press(Key::Enter, NONE);
    user.settle();
    assert!(user.window.is_welcome());
    assert_eq!(user.window.text, "");

    // Saying no, an error, and then a drive that can't be read.
    let next = |user: &mut User, button: &str, answer: Answer, status: &str| {
        for _ in 0..60 {
            if focused(user).1 == button {
                break;
            }
            user.press(Key::Tab, NONE);
        }
        assert_eq!(focused(user).1, button);
        user.press(Key::Enter, NONE);
        assert_eq!(user.window.status(), "Waiting for your permission");
        fake.0.answer(answer);
        user.wait(status, |window| window.status() == status);
    };
    // From the side bar, the one in the middle comes last.
    user.press(Key::Tab, NONE);
    next(&mut user, "Set up search", Answer::No, "Search wasn't set up, because permission wasn't given");
    next(&mut user, "Ask again", Answer::Error, "Setting up search didn't work");
    user.find_text("Setting up search failed: this is only a made-up error.");
    next(&mut user, "Try again", Answer::BadDrive, "Reading the lists of files on your drives");
    // The rest happens while browsing, and is told there.
    user.find_text("Next");
    user.click_text("Start browsing");
    assert!(!user.window.is_welcome());
    user.finish("Search is ready.");
}

/// Without a service, a search in a folder reads that folder.
#[test]
fn searching_a_folder_without_setup() {
    let (folder, left, right) = two_places("slow");
    fs::create_dir(right.join("deep")).unwrap();
    fs::write(right.join("deep").join("b.txt here"), "123").unwrap();
    let mut user = User::new(Some(folder.0.clone()));
    let found = |count| move |window: &Window| window.answer.as_ref().is_some_and(|answer| answer.total == count);
    user.type_text("b.txt");
    user.wait("both", found(2));
    let mut paths: Vec<_> = (0..2).map(|row| user.window.shown().unwrap().found.path(row)).collect();
    paths.sort();
    assert_eq!(paths, [left.join("b.txt"), right.join("deep").join("b.txt here")]);
    // Typing on doesn't read it again, so it doesn't see this one.
    fs::write(left.join("b.txt here too"), "").unwrap();
    user.type_text(" here");
    user.wait("one", found(1));
    // The names of the folders around it are not a part of it.
    user.press(Key::Escape, NONE);
    user.type_text("target-browse");
    user.wait("nothing", found(0));
    // Another folder has its own.
    user.press(Key::Escape, NONE);
    user.window.open(Some(left.clone()), None);
    user.settle();
    user.type_text("here");
    user.wait("the new one", found(1));
    assert_eq!(user.names(), ["b.txt here too"]);
    user.press(Key::ArrowDown, NONE);
    user.press(Key::Enter, CTRL);
    user.check(&left);
    assert_eq!(user.selected().as_deref(), Some("b.txt here too"));
    // A folder that is gone says so.
    user.window.open(Some(folder.0.join("gone")), None);
    user.type_text("a");
    user.wait("the error", |window| window.status().contains("Can't read this folder"));
}

/// Taking search away again, on a trial, which has it once it was set up.
#[test]
fn removing_search() {
    let (folder, ..) = two_places("remove");
    let trial = Arc::new(StandIn::new(vec!["C:".into()], Duration::from_millis(50)));
    let mut user = User::new(None);
    user.ctx = egui::Context::default();
    user.window = Window::new(
        Options {
            source: Some(Source::Service(r"\\.\pipe\ggbrowser-not-there".into())),
            lists: Some(folder.0.join("lists")),
            settings: Some(folder.0.join("settings.txt")),
            setup: Some(trial.clone()),
            trial: Some(trial.clone()),
            ..Options::default()
        },
        &user.ctx,
    );
    user.wait("the welcome screen", Window::is_welcome);
    let choose = |user: &mut User| {
        user.press(Key::K, CTRL);
        user.type_text("remove search");
        user.press(Key::Enter, NONE);
        user.settle();
    };
    // Nothing is there to remove.
    choose(&mut user);
    assert_eq!(user.window.status(), "Search isn't set up yet");
    user.press(Key::Escape, NONE);
    user.press(Key::Escape, NONE);
    user.settle();
    let click = |user: &mut User, button: &str, answer, status: &str| {
        user.click_text(button);
        user.settle();
        trial.answer(answer);
        user.wait(status, |window| window.status() == status);
    };
    // The side bar has one of the same name after it.
    user.press(Key::Tab, NONE);
    while focused(&mut user).1 != "Set up search" {
        user.press(Key::Tab, NONE);
    }
    user.press(Key::Enter, NONE);
    assert_eq!(user.window.status(), "Waiting for your permission");
    trial.answer(Answer::Yes);
    user.wait("search", |window| window.status() == "Search is ready");
    user.click_text("Take the tour");
    user.settle();
    assert!(user.window.guide().is_some() && !user.window.is_welcome());
    user.press(Key::Escape, NONE);
    assert!(user.window.guide().is_none());
    choose(&mut user);
    assert_eq!(user.window.status(), "Search is set up");
    user.find_text("Remove search?");
    click(&mut user, "Remove search", Answer::No, "Search wasn't removed, because permission wasn't given");
    click(&mut user, "Ask again", Answer::Error, "Removing search didn't work");
    click(&mut user, "Try again", Answer::Yes, "Search was removed");
    user.click_text("Start browsing");
    user.settle();
    assert!(!user.window.is_welcome());
}

const CTRL_SHIFT: Modifiers = Modifiers { shift: true, ..CTRL };

#[test]
fn new_folder() {
    let (_folder, left, right) = two_places("new-folder");
    let mut user = User::new(Some(right.clone()));
    let naming = |user: &User| user.window.naming().map(|(name, why)| (name.to_owned(), why.map(str::to_owned)));
    user.press(Key::N, CTRL_SHIFT);
    assert_eq!(naming(&user), Some(("New folder".into(), None)));
    assert!(user.see_text("Create").is_some() && user.see_text("Rename").is_none());
    // Nothing is made before Enter.
    user.press(Key::Escape, NONE);
    assert_eq!((naming(&user), fs::read_dir(&right).unwrap().count()), (None, 0));

    user.press(Key::N, CTRL_SHIFT);
    user.press(Key::Enter, NONE);
    user.finish("Made the folder “New folder”.");
    user.wait("the folder", |window| window.selected().is_some());
    user.check(&right);
    assert_eq!(user.selected().as_deref(), Some("New folder"));
    // The next one gets another name by itself, and a taken one is refused without touching what is there.
    fs::write(right.join("New folder/x.txt"), "x").unwrap();
    user.press(Key::N, CTRL_SHIFT);
    assert_eq!(naming(&user).unwrap().0, "New folder (2)");
    for (name, why) in [("New folder", "already"), ("a/b", "contain")] {
        user.press(Key::A, CTRL);
        user.type_text(name);
        user.press(Key::Enter, NONE);
        user.wait("the reason", |window| window.naming().is_some_and(|(_, why)| why.is_some()));
        assert!(naming(&user).unwrap().1.unwrap().contains(why), "{:?}", naming(&user));
    }
    assert_eq!(fs::read(right.join("New folder/x.txt")).unwrap(), b"x");
    user.press(Key::A, CTRL);
    user.type_text("second");
    user.press(Key::Enter, NONE);
    user.finish("Made the folder “second”.");
    assert!(right.join("second").is_dir());

    // Undo removes it, but never with something in it.
    user.press(Key::Z, CTRL);
    user.finish("Removed the new folder “second”.");
    assert!(!right.join("second").exists());
    user.press(Key::Z, CTRL);
    user.finish("Not undone. There is something in “New folder” by now, so it was left alone.");
    assert_eq!(fs::read(right.join("New folder/x.txt")).unwrap(), b"x");
    user.wait("the end", |window| !window.status().contains("Undoing"));

    // Another folder with the same name stays.
    user.press(Key::N, CTRL_SHIFT);
    user.press(Key::A, CTRL);
    user.type_text("third");
    user.press(Key::Enter, NONE);
    user.finish("Made the folder “third”.");
    fs::rename(right.join("third"), right.join("kept")).unwrap();
    fs::create_dir(right.join("third")).unwrap();
    user.press(Key::Z, CTRL);
    user.finish("Not undone. “third” is a different file");
    assert!(right.join("third").is_dir() && right.join("kept").is_dir());

    // With the button above the files.
    user.press(Key::P, CTRL);
    let tree = spoken(&mut user);
    let mut nodes = Vec::new();
    all(tree.state().root(), &mut nodes);
    let button =
        nodes.iter().find(|node| node.role() == Role::Button && node.label().as_deref() == Some("New folder")).unwrap();
    let place = button.bounding_box().unwrap();
    let at = pos2(((place.x0 + place.x1) / 2.0) as f32, ((place.y0 + place.y1) / 2.0) as f32);
    user.mouse(at, PointerButton::Primary);
    user.settle();
    assert_eq!(naming(&user).unwrap().0, "New folder (2)");
    user.type_text("typed");
    assert_eq!(naming(&user).unwrap().0, "typed", "the whole name was selected");
    user.press(Key::Escape, NONE);

    // It goes into the open folder, also from the menu next to the files. A click there selects nothing.
    user.window.open(Some(left.clone()), None);
    user.settle();
    user.click_text("a.txt");
    user.mouse(pos2(500.0, 600.0), PointerButton::Primary);
    assert_eq!(user.selected(), None);
    user.mouse(pos2(500.0, 600.0), PointerButton::Secondary);
    user.frame(Vec::new());
    user.click_text("New folder");
    user.settle();
    user.press(Key::Enter, NONE);
    user.finish("Made the folder “New folder”.");
    assert!(left.join("New folder").is_dir());
    // Not in Home and not while searching.
    user.type_text("q");
    user.press(Key::N, CTRL_SHIFT);
    assert_eq!(naming(&user), None);
    user.press(Key::Escape, NONE);
    user.window.open(None, None);
    user.settle();
    user.press(Key::N, CTRL_SHIFT);
    assert_eq!(naming(&user), None);
}

impl User {
    fn pointer(&mut self, at: Pos2, pressed: Option<bool>, modifiers: Modifiers) {
        let button = PointerButton::Primary;
        let mut events = vec![Event::ModifiersChanged(modifiers), Event::PointerMoved(at)];
        events.extend(pressed.map(|pressed| Event::PointerButton { pos: at, button, pressed, modifiers }));
        self.frame(events);
    }

    /// Up to before the button is let go.
    fn hold(&mut self, from: Pos2, to: Pos2, modifiers: Modifiers) {
        self.pointer(from, None, NONE);
        self.pointer(from, Some(true), NONE);
        self.pointer(from + vec2(12.0, 0.0), None, modifiers);
        self.pointer(to, None, modifiers);
        self.pointer(to, None, modifiers);
    }

    fn drag(&mut self, from: &str, to: &str, modifiers: Modifiers) {
        let (from, to) = (self.find_text(from), self.find_text(to));
        self.hold(from, to, modifiers);
        self.pointer(to, Some(false), modifiers);
    }
}

#[test]
fn dragging() {
    let (_folder, left, right) = two_places("dragging");
    let inner = left.join("inner");
    fs::create_dir(&inner).unwrap();
    let mut user = User::new(Some(left.clone()));
    // It also shows the name.
    user.press(Key::P, CTRL);
    let all = |place: &Path| {
        let mut names: Vec<_> =
            fs::read_dir(place).unwrap().map(|entry| entry.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names.join(" ")
    };
    // One that isn't selected, onto a folder. It says so before.
    user.click_text("b.txt");
    let (from, to) = (user.find_text("a.txt"), user.find_text("inner"));
    user.hold(from, to, NONE);
    assert!(user.window.is_carrying() && user.see_text("Move “a.txt” to “inner”").is_some());
    user.pointer(to, None, CTRL);
    assert!(user.see_text("Copy “a.txt” to “inner”").is_some());
    assert_eq!(all(&inner), "");
    user.pointer(to, Some(false), NONE);
    assert!(!user.window.is_carrying());
    user.finish("Moved “a.txt” to “inner”.");
    assert_eq!((all(&inner), left.join("a.txt").exists()), ("a.txt".into(), false));
    user.press(Key::Z, CTRL);
    user.finish("Moved “a.txt” back.");
    assert_eq!((all(&inner), left.join("a.txt").exists()), (String::new(), true));

    // Several, as a copy.
    // The rows move when it is back in the list. A click before that would hit another one.
    user.wait("the file in the list", |window| {
        window.shown().is_some_and(|answer| (0..answer.found.len()).any(|row| answer.found.row(row).name == "a.txt"))
    });
    user.click_text("c.txt");
    user.press(Key::ArrowDown, SHIFT);
    user.drag("d.txt", "inner", CTRL);
    user.finish("Copied 2 things to “inner”.");
    assert_eq!((all(&inner), left.join("c.txt").exists()), ("c.txt d.txt".into(), true));
    assert_eq!(fs::read(inner.join("d.txt")).unwrap(), b"text of d.txt");
    // A plain click on one of several selects only that one.
    user.click_text("c.txt");
    assert_eq!(user.all_selected(), ["c.txt"]);

    // Where nothing should happen: among its neighbours, onto a file, onto itself, or given up.
    let before = all(&left);
    let next = user.find_text("e.txt");
    let empty = pos2(500.0, 600.0);
    for (what, to) in [("b.txt", next), ("b.txt", empty), ("inner", user.find_text("inner") + vec2(20.0, 0.0))] {
        let from = user.find_text(what);
        user.hold(from, to, NONE);
        assert!(user.window.is_carrying() && user.see_text(&format!("“{what}”")).is_some());
        user.pointer(to, Some(false), NONE);
        user.settle();
        assert!(!user.window.is_carrying());
    }
    let (from, to) = (user.find_text("b.txt"), user.find_text("inner"));
    user.hold(from, to, NONE);
    user.press(Key::Escape, NONE);
    assert!(!user.window.is_carrying() && user.window.status().contains("Nothing was moved"));
    user.pointer(to, Some(false), NONE);
    // The button was let go without us hearing of it, and a new press is about something else.
    user.hold(from, to, NONE);
    user.mouse(to, PointerButton::Primary);
    user.settle();
    assert_eq!((all(&left), all(&inner)), (before, "c.txt d.txt".into()));

    // Up in the path, and a taken name asks.
    fs::write(inner.join("up.txt"), "up").unwrap();
    user.window.open(Some(inner.clone()), None);
    user.settle();
    user.drag("up.txt", "left", NONE);
    user.finish("Moved “up.txt” to “left”.");
    assert!(left.join("up.txt").exists() && !inner.join("up.txt").exists());
    user.window.open(Some(left.clone()), None);
    fs::write(inner.join("f.txt"), "other").unwrap();
    user.settle();
    user.drag("f.txt", "inner", NONE);
    user.wait("the question", |window| window.question().is_some());
    assert_eq!(fs::read(inner.join("f.txt")).unwrap(), b"other");
    user.press(Key::Escape, NONE);

    // Onto the empty space of the other side.
    user.settle();
    user.press(Key::F4, NONE);
    user.press(Key::F6, NONE);
    user.window.open(Some(right.clone()), None);
    user.settle();
    let from = user.find_text("g.txt");
    let to = pos2(if from.x < 660.0 { 950.0 } else { 400.0 }, 400.0);
    user.hold(from, to, NONE);
    user.pointer(to, Some(false), NONE);
    user.finish("Moved “g.txt” to “right”.");
    assert_eq!(all(&right), "g.txt");
}

#[test]
fn dragging_in_long_lists_and_home() {
    let folder = Folder::new("drag-scroll");
    make(&folder.0);
    let mut user = User::new(Some(folder.0.clone()));
    let from = user.find_text("file 1.txt");
    // At the lower edge, the list goes on by itself.
    user.hold(from, pos2(500.0, 655.0), NONE);
    let start = Instant::now();
    while user.see_text("file 60.txt").is_none() {
        assert!(start.elapsed() < Duration::from_secs(8));
        user.pointer(pos2(500.0, 655.0), None, NONE);
        std::thread::sleep(Duration::from_millis(5));
    }
    user.pointer(pos2(500.0, 655.0), Some(false), NONE);
    user.settle();
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 202);
    // Drives stay where they are.
    user.window.open(None, None);
    user.settle();
    let name = user.names()[0].clone();
    let row = below_titles_of_home(&mut user);
    user.hold(row, row + vec2(0.0, 60.0), NONE);
    assert!(!user.window.is_carrying(), "{name}");
}

/// The first row of Home.
fn below_titles_of_home(user: &mut User) -> Pos2 {
    let title = if cfg!(windows) { "Drives" } else { "Places" };
    let y = user.find_text(title).y;
    pos2(500.0, y.min(160.0) + ROW)
}

/// Other programs, of which nobody needs a real one here.
struct Others {
    asked: Rc<RefCell<Vec<PathBuf>>>,
    back: Rc<RefCell<Option<Back>>>,
}

impl Outside for Others {
    fn drag(&self, paths: &[PathBuf]) -> Ended {
        self.asked.borrow_mut().extend(paths.iter().cloned());
        self.back.borrow_mut().take().map_or(Ended::Done(Ok(())), Ended::Back)
    }
}

#[test]
fn dragging_with_other_programs() {
    let (_folder, left, right) = two_places("drag-others");
    let inner = left.join("inner");
    fs::create_dir(&inner).unwrap();
    let mut user = User::new(Some(left.clone()));
    user.press(Key::P, CTRL);
    let (asked, back) = (Rc::<RefCell<Vec<PathBuf>>>::default(), Rc::<RefCell<Option<Back>>>::default());
    user.window.connect(Box::new(Others { asked: asked.clone(), back: back.clone() }));
    // As the window library calls it before each frame.
    let hook = |user: &mut User| {
        let mut input = RawInput::default();
        let ctx = user.ctx.clone();
        eframe::App::raw_input_hook(&mut user.window, &ctx, &mut input);
        input.events
    };
    let count = |place: &Path| fs::read_dir(place).unwrap().count();

    // Out, and dropped there. Whatever the other program did, nothing is deleted here.
    let from = user.find_text("a.txt");
    assert!(hook(&mut user).is_empty());
    user.hold(from, pos2(-50.0, 300.0), NONE);
    let events = hook(&mut user);
    assert_eq!(*asked.borrow(), [left.join("a.txt")]);
    assert!(!user.window.is_carrying());
    user.frame(events);
    user.settle();
    assert_eq!(count(&left), 8);
    // The button counts as let go, so moving on drags nothing.
    let to = user.find_text("inner");
    user.pointer(to, None, NONE);
    assert!(!user.window.is_carrying() && !user.ctx.input(|input| input.pointer.any_down()));

    // Out and back in, then let go over a folder.
    for is_down in [true, false] {
        asked.borrow_mut().clear();
        let name = if is_down { "a.txt" } else { "b.txt" };
        let from = user.find_text(name);
        let to = user.find_text("inner");
        *back.borrow_mut() = Some(Back { at: to, ctrl: true, shift: false, is_down });
        user.hold(from, pos2(300.0, -20.0), NONE);
        let events = hook(&mut user);
        assert_eq!(asked.borrow().len(), 1);
        user.frame(events);
        if is_down {
            assert!(user.window.is_carrying() && !inner.join(name).exists());
            user.pointer(to, Some(false), CTRL);
        }
        user.finish(&format!("Copied “{name}” to “inner”."));
        assert!(inner.join(name).exists() && left.join(name).exists());
        user.settle();
    }

    // From another program. The desk is what the system would write to.
    let desk = user.window.desk();
    user.frame(Vec::new());
    assert!(desk.borrow().is_open);
    let at = user.find_text("inner");
    assert_eq!(desk.borrow().target(at).unwrap().into, inner);
    assert_eq!(desk.borrow().target(pos2(500.0, 600.0)).unwrap().into, left);
    assert_eq!(desk.borrow().target(pos2(500.0, 3.0)), None);
    let target = desk.borrow().target(at).unwrap().clone();
    desk.borrow_mut().over = Some(Over { at, count: 2, into: Some((target, false)) });
    assert!(user.see_text("Copy 2 things to “inner”").is_some());
    desk.borrow_mut().over = None;
    fs::write(right.join("new.txt"), "new").unwrap();
    let paths = vec![right.join("new.txt"), right.join("gone.txt")];
    desk.borrow_mut().dropped = Some(Dropped { paths, into: inner.clone(), is_move: true });
    user.finish("Moved “new.txt” to “inner”. “gone.txt” doesn't exist any more.");
    assert!(inner.join("new.txt").exists() && !right.join("new.txt").exists());
    // Not while there is a question.
    fs::write(right.join("a.txt"), "other").unwrap();
    let dropped = Dropped { paths: vec![right.join("a.txt")], into: inner.clone(), is_move: true };
    desk.borrow_mut().dropped = Some(dropped.clone());
    user.wait("the question", |window| window.question().is_some());
    user.frame(Vec::new());
    assert!(!desk.borrow().is_open && desk.borrow().target(at).is_none());
    desk.borrow_mut().dropped = Some(dropped);
    user.frame(Vec::new());
    assert!(user.window.status().contains("because the window was busy"), "{}", user.window.status());
    assert_eq!(fs::read(right.join("a.txt")).unwrap(), b"other");
}

type Finds = Vec<io::Result<Option<updates::New>>>;

fn with_updates(folder: &Path, updater: Arc<updates::StandIn>) -> User {
    let mut user = User::new(None);
    user.ctx = egui::Context::default();
    user.window = Window::new(
        Options {
            source: Some(Source::Service(r"\\.\pipe\ggbrowser-not-there".into())),
            folder: Some(folder.to_owned()),
            lists: Some(folder.join("lists")),
            settings: Some(folder.join("settings.txt")),
            updates: Some(updater),
            ..Options::default()
        },
        &user.ctx,
    );
    user.wait("the first list", |window| window.shown().is_some());
    user
}

/// Packages are updated by the system, so the window only says how.
#[test]
fn updates_of_a_package() {
    let commands = [
        (Package::Deb, "sudo apt install ./ggbrowser_9.0.0_amd64.deb", "Open the download page"),
        (Package::ArchGit, "git restore PKGBUILD && git pull && makepkg -si", "What's new"),
    ];
    for (package, command, page) in commands {
        let folder = Folder::new("updates-package");
        let mut updater = updates::StandIn::new(Version(9, 0, 0), Duration::from_millis(30));
        updater.package = Some(package);
        // Would show if it were ever asked to.
        updater.installs.lock().unwrap().push(Err(io::Error::other("it installed something")));
        let updater = Arc::new(updater);
        let mut user = with_updates(&folder.0, updater.clone());
        assert_eq!(updater.finds.lock().unwrap().len(), 1, "it looked without being allowed to");
        user.click_text("Turn on");
        user.wait("the promise", |window| window.status().ends_with("tells you if there is one."));
        for text in [command, page, "Skip this version", "Later"] {
            user.find_text(text);
        }
        assert!(user.see_text("Install and reopen").is_none());
        let at = user.find_text("Copy the command");
        user.frame(vec![Event::PointerMoved(at)]);
        let button =
            |pressed| Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: NONE };
        user.frame(vec![button(true)]);
        assert_eq!(clipboard(&mut user, button(false)).as_deref(), Some(command));
        user.wait("the hint", |window| window.status() == "Copied. Paste it in a terminal.");
        // It stays until the user is done with it.
        user.click_text("Later");
        user.settle();
        assert!(user.see_text(command).is_none());
        assert_eq!(updater.installs.lock().unwrap().len(), 1);
    }
}

/// It asks once, goes online only if it may, and installs only on a click.
#[test]
fn updates_only_as_the_user_wants() {
    let folder = Folder::new("updates");
    let settings = folder.0.join("settings.txt");
    let start_with = |change: &dyn Fn(&mut Finds)| {
        let updater = updates::StandIn::new(Version(9, 0, 0), Duration::from_millis(30));
        // Before the window is there, because it may look at once.
        change(&mut updater.finds.lock().unwrap());
        let updater = Arc::new(updater);
        (with_updates(&folder.0, updater.clone()), updater)
    };
    let start = || start_with(&|_| {});
    let unused = |updater: &updates::StandIn| updater.finds.lock().unwrap().len() == 1;
    let available = format!("GGBrowser 9.0.0 is available. You have {}.", Version::ours());
    let idle = |user: &mut User| {
        for _ in 0..30 {
            user.frame(Vec::new());
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let choose = |user: &mut User, action: &str| {
        user.press(Key::K, CTRL);
        user.type_text(action);
        user.press(Key::Enter, NONE);
        user.settle();
    };

    // Before there is an answer, nothing goes online. Typing still searches.
    let (mut user, updater) = start();
    idle(&mut user);
    user.find_text("Turn on");
    assert!(unused(&updater));
    user.click_text("No, I'll check myself");
    idle(&mut user);
    assert!(user.see_text("Turn on").is_none() && unused(&updater));
    drop(user);

    // Not asked again. By hand it works all the same.
    let (mut user, updater) = start();
    idle(&mut user);
    assert!(user.see_text("Turn on").is_none() && unused(&updater));
    choose(&mut user, "check for updates");
    user.find_text(&available);
    // Saying no, then an error, after which it can be tried again.
    updater.installs.lock().unwrap().extend([Err(io::Error::other("made-up")), Ok(false)]);
    for status in ["The new version wasn't installed. Nothing was changed.", "Updating didn't work: made-up."] {
        user.click_text("Install and reopen");
        user.find_text("Getting GGBrowser 9.0.0…");
        user.wait(status, |window| window.status() == status);
    }
    user.click_text("Later");
    user.settle();
    assert!(user.see_text(&available).is_none());
    choose(&mut user, "check for updates");
    let newest = format!("This is the newest version ({}).", Version::ours());
    user.wait("the answer", |window| window.status() == newest);
    updater.finds.lock().unwrap().push(Err(io::Error::other("made-up")));
    choose(&mut user, "check for updates");
    user.wait("the error", |window| window.status() == "Can't check for updates: made-up.");
    choose(&mut user, "turn on automatic");
    drop(user);

    // It just looked, so not again today.
    let (mut user, updater) = start();
    idle(&mut user);
    assert!(unused(&updater));
    drop(user);
    let set_checked = |time: i64| {
        let text = fs::read_to_string(&settings).unwrap();
        let lines = text.lines().filter(|line| !line.starts_with("checked "));
        let text = lines.map(|line| format!("{line}\n")).collect::<String>() + &format!("checked {time}\n");
        fs::write(&settings, text).unwrap();
    };
    // A day later, or if the clock was wrong. Skipping lasts, except for a newer one or when asked.
    set_checked(1000);
    let (mut user, _) = start();
    user.find_text(&available);
    user.click_text("Skip this version");
    user.settle();
    drop(user);
    set_checked(i64::MAX / 2);
    let (mut user, updater) = start();
    idle(&mut user);
    assert!(!unused(&updater) && user.see_text(&available).is_none());
    drop(user);
    set_checked(1000);
    let (mut user, _) = start_with(&|finds| {
        if let Some(Ok(Some(new))) = finds.last_mut() {
            new.version = Version(9, 0, 1);
        }
    });
    user.find_text(&available.replace("9.0.0", "9.0.1"));
    drop(user);
    set_checked(1000);
    // Without a connection it says nothing, and doesn't try again at once.
    let (mut user, updater) = start_with(&|finds| *finds = vec![Ok(None), Err(io::Error::other("made-up"))]);
    idle(&mut user);
    assert!(!user.window.status().contains("update"), "{}", user.window.status());
    assert_eq!(updater.finds.lock().unwrap().len(), 1);
    choose(&mut user, "turn off automatic");
    drop(user);
    set_checked(1000);
    let (mut user, updater) = start();
    idle(&mut user);
    assert!(unused(&updater));
}

/// An index with this folder and what is in it. Sizes are made up.
fn index_of(folder: &Path, items: &[(&str, Option<usize>, u64, bool)]) -> PathBuf {
    let mut index = IndexBuilder::default();
    let mut parent = None;
    for part in folder.ancestors().collect::<Vec<_>>().into_iter().rev() {
        let name = part.file_name().unwrap_or(part.as_os_str()).to_str().unwrap().trim_end_matches('\\');
        let entry = Entry { name: name.as_bytes(), parent, size: 0, used: 0, modified: 0, is_dir: true };
        parent = Some(index.push(entry).unwrap());
    }
    let mut made = Vec::new();
    for &(name, inside, size, is_dir) in items {
        let parent = inside.map_or(parent, |inside| Some(made[inside]));
        let entry = Entry { name: name.as_bytes(), parent, size, used: size, modified: 0, is_dir };
        made.push(index.push(entry).unwrap());
    }
    let saved = folder.join("test.ggb");
    index.finish().unwrap().0.save(&saved).unwrap();
    saved
}

#[test]
fn what_takes_space() {
    let folder = Folder::new("space");
    let root = folder.0.clone();
    make(&root);
    let items = [
        ("c", None, 0, true),
        ("a", None, 0, true),
        ("b", Some(1), 0, true),
        ("deep.txt", Some(2), 600 << 20, false),
        ("one.txt", Some(1), 100 << 20, false),
        ("movie.mp4", None, 300 << 20, false),
    ];
    let saved = index_of(&root, &items);
    let mut user = User::with_source(Some(root.clone()), Source::File(saved));
    let in_space = |window: &Window| window.shown().is_some_and(|answer| matches!(answer.found, Found::InSpace(_)));
    user.press(Key::ArrowDown, NONE);
    user.press(Key::F7, NONE);
    user.wait("what takes space", in_space);
    assert_eq!(user.names(), ["a", "movie.mp4", "c"]);
    // The same thing is still selected, though it is in another row.
    assert_eq!(user.selected().as_deref(), Some("a"));
    assert!(user.window.status().starts_with("1000 MB in 3 files"), "{}", user.window.status());
    for text in ["70 %", "30 %", "0 %", "700 MB", "Video", "Documents"] {
        user.find_text(text);
    }
    // The colours can show sizes instead.
    user.window.run(Do::Heat, &user.ctx.clone());
    user.frame(Vec::new());
    for text in ["Under 1 MB", "Over 10 GB"] {
        user.find_text(text);
    }
    let by_type = user.find_text("By type");
    user.mouse(by_type, PointerButton::Primary);
    user.frame(Vec::new());
    user.find_text("Documents");
    // So that the clicks below don't count as more of the same.
    std::thread::sleep(Duration::from_millis(700));
    // The order is fixed, and nothing asks for another.
    user.press(Key::Num1, Modifiers::COMMAND);
    assert_eq!(user.names()[0], "a");

    // Folders open the same way, by key and in the map.
    user.press(Key::Enter, NONE);
    user.wait("the folder", |window| in_space(window) && window.place() == Some(&root.join("a")));
    assert_eq!(user.names(), ["b", "one.txt"]);
    user.press(Key::ArrowUp, ALT);
    user.wait("the folder above", |window| in_space(window) && window.place() == Some(&root));
    assert_eq!(user.selected().as_deref(), Some("a"));

    // Names in the map are smaller than those in the list, but the same text, so look for one that only it has.
    let deep = user.find_text("deep.txt") + vec2(0.0, 30.0);
    user.press(Key::ArrowDown, NONE);
    assert_eq!(user.selected().as_deref(), Some("movie.mp4"));
    user.mouse(deep, PointerButton::Primary);
    assert_eq!(user.selected().as_deref(), Some("a"));
    user.mouse(deep, PointerButton::Primary);
    user.wait("the folder of the file", |window| in_space(window) && window.place() == Some(&root.join("a/b")));
    assert_eq!(user.selected().as_deref(), Some("deep.txt"));
    assert!(user.opened.lock().unwrap().is_empty());

    // A search takes its place, and gives it back.
    user.type_text("movie");
    user.wait("a result", |window| window.shown().is_some_and(|answer| matches!(answer.found, Found::InFile(..))));
    user.press(Key::Escape, NONE);
    user.wait("what takes space again", in_space);
    // Back goes through all of it, to the files.
    for _ in 0..4 {
        user.press(Key::ArrowLeft, ALT);
    }
    user.wait("the files", |window| window.shown().is_some_and(|answer| matches!(answer.found, Found::InFolder(..))));
    assert_eq!(user.window.place(), Some(&*root));

    // Drives aren't deleted, here neither.
    for _ in 0..root.ancestors().count() {
        user.press(Key::ArrowUp, ALT);
    }
    user.press(Key::F7, NONE);
    user.wait("the drives", |window| in_space(window) && window.place().is_none());
    assert_eq!(user.names().len(), 1);
    user.press(Key::ArrowDown, NONE);
    for modifiers in [NONE, Modifiers::SHIFT] {
        user.press(Key::Delete, modifiers);
        assert_eq!(user.window.status(), "Drives can't be deleted.");
    }

    let ctx = user.ctx.clone();
    user.window.run(Do::Largest, &ctx);
    user.wait("the largest", |window| window.shown().is_some_and(|answer| answer.found.len() == 2));
    assert_eq!(user.names(), ["deep.txt", "movie.mp4"]);
}

/// On a drive without an index, the folder is read. What is deleted is gone from the sums.
#[test]
fn space_without_a_service() {
    let folder = Folder::new("space-deleting");
    let root = folder.0.clone();
    make(&root);
    let mut user = User::new(Some(root.clone()));
    user.press(Key::F7, NONE);
    let total = |window: &Window| match &window.shown()?.found {
        Found::InSpace(space) => Some((space.row(0).size, space.total().1)),
        _ => None,
    };
    user.wait("the sums", |window| total(window) == Some((2004, 203)));
    assert_eq!(user.names().len(), 202);
    user.press(Key::ArrowDown, NONE);
    user.press(Key::Enter, NONE);
    user.wait("the folder", |window| total(window).is_some() && window.place() == Some(&root.join("a")));
    let row = user.names().iter().position(|name| name == "two.txt").unwrap();
    for _ in 0..=row {
        user.press(Key::ArrowDown, NONE);
    }
    assert_eq!(user.selected().as_deref(), Some("two.txt"));
    user.press(Key::Delete, NONE);
    user.wait("less", |window| total(window).is_some_and(|(_, files)| files == 2));
    assert!(!root.join("a/two.txt").exists());
}

/// Two files, with a password if there is one.
fn small_zip(password: Option<&str>) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let mut options = zip::write::SimpleFileOptions::default();
    if let Some(password) = password {
        options = options.with_aes_encryption(zip::AesMode::Aes256, password);
    }
    for name in ["one.txt", "sub/two.txt"] {
        zip.start_file(name, options).unwrap();
        std::io::Write::write_all(&mut zip, name.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn extracting() {
    let (_folder, left, right) = two_places("extracting");
    for (name, password) in [("open.zip", None), ("secret.zip", Some("right"))] {
        fs::write(right.join(name), small_zip(password)).unwrap();
    }
    fs::write(right.join("other.txt"), "other").unwrap();
    let mut user = User::new(Some(right.clone()));
    user.wait("the files", |window| window.shown().is_some_and(|answer| answer.found.len() >= 3));
    // Only for archives, and not if something else is selected, too.
    user.click_text("other.txt");
    assert!(!user.window.can(Do::Extract));
    user.press(Key::A, CTRL);
    assert!(!user.window.can(Do::Extract));
    user.click_text("open.zip");
    assert!(user.window.can(Do::Extract) && user.window.can(Do::ExtractTo));
    let ctx = user.ctx.clone();
    user.window.run(Do::Extract, &ctx);
    user.finish("Extracted “open” here.");
    user.wait("the folder", |window| window.selected().is_some_and(|path| path.ends_with("open")));
    assert_eq!(fs::read_to_string(right.join("open/sub/two.txt")).unwrap(), "sub/two.txt");
    user.press(Key::Z, CTRL);
    user.finish("Moved “open” to the");
    assert!(!right.join("open").exists() && right.join("open.zip").exists());

    // Into another folder, only with the keyboard.
    user.click_text("open.zip");
    user.window.run(Do::ExtractTo, &ctx);
    user.frame(vec![]);
    user.frame(vec![]);
    assert_eq!(user.window.extracting().unwrap().text, right.to_str().unwrap());
    user.press(Key::A, CTRL);
    user.type_text("not a path");
    user.press(Key::Enter, NONE);
    assert!(user.window.extracting().unwrap().problem.is_some());
    user.frame(vec![]);
    user.press(Key::A, CTRL);
    user.type_text(left.to_str().unwrap());
    user.press(Key::Enter, NONE);
    user.finish("Extracted “open” to “");
    assert!(left.join("open/one.txt").exists() && !right.join("open").exists());

    // A wrong password, then the right one. Escape changes nothing.
    user.click_text("secret.zip");
    user.window.run(Do::Extract, &ctx);
    user.wait("the question", |window| window.extracting().is_some());
    user.press(Key::Escape, NONE);
    assert!(user.window.extracting().is_none() && user.window.status() == "Nothing was extracted.");
    user.window.run(Do::Extract, &ctx);
    user.wait("the question", |window| window.extracting().is_some());
    user.frame(vec![]);
    user.type_text("wrong");
    user.press(Key::Enter, NONE);
    user.wait("the reason", |window| window.extracting().is_some_and(|question| question.problem.is_some()));
    assert!(!right.join("secret").exists());
    user.frame(vec![]);
    user.type_text("right");
    user.press(Key::Enter, NONE);
    user.finish("Extracted “secret” here.");
    assert_eq!(fs::read_to_string(right.join("secret/one.txt")).unwrap(), "one.txt");
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn choosing_where_to_extract() {
    let (_folder, left, right) = two_places("where-to");
    fs::create_dir(right.join("sub")).unwrap();
    fs::write(right.join("sub/found.zip"), small_zip(None)).unwrap();
    let saved = index_of(&right, &[("sub", None, 0, true), ("found.zip", Some(0), 1, false)]);
    // What the user does in the window of the system: closes it, has none, and chooses a folder.
    let answers = Mutex::new(vec![Ok(Some(left.clone())), Err(io::Error::other("none")), Ok(None)]);
    let starts = Arc::new(Mutex::new(Vec::new()));
    let seen = starts.clone();
    let mut user = User::with_source(Some(right.clone()), Source::Service(r"\\.\pipe\ggbrowser-not-there".into()));
    user.window = Window::new(
        Options {
            source: Some(Source::File(saved)),
            folder: Some(right.clone()),
            picker: Some(Arc::new(move |start: &Path, _| {
                seen.lock().unwrap().push(start.to_owned());
                answers.lock().unwrap().pop().unwrap()
            })),
            lists: Some(Path::new(env!("CARGO_TARGET_TMPDIR")).join("lists")),
            ..Options::default()
        },
        &user.ctx.clone(),
    );
    user.wait("the list", |window| window.shown().is_some());
    // From a search, where no folder is open.
    user.window.text = "found".into();
    user.wait("the result", |window| window.shown().is_some_and(|answer| answer.found.len() == 1));
    user.click_text("found.zip");
    let ctx = user.ctx.clone();
    user.window.run(Do::ExtractTo, &ctx);
    user.frame(vec![]);
    let sub = right.join("sub");
    let text = |user: &User| user.window.extracting().unwrap().text.clone();
    assert_eq!(text(&user), sub.to_str().unwrap());
    for (what, is_done) in [
        ("closing it", (|_: &Window| true) as fn(&Window) -> bool),
        ("the reason", |window| window.extracting().unwrap().problem.is_some()),
        ("the choice", |window| window.extracting().unwrap().text.ends_with("left")),
    ] {
        let before = starts.lock().unwrap().len();
        user.frame(vec![]);
        user.click_text("Browse…");
        let started = starts.clone();
        user.wait(what, move |window| started.lock().unwrap().len() > before && is_done(window));
        user.frame(vec![]);
        std::thread::sleep(Duration::from_millis(30));
        user.frame(vec![]);
        if what != "the choice" {
            assert_eq!(text(&user), sub.to_str().unwrap());
        }
    }
    assert_eq!(*starts.lock().unwrap(), [sub.clone(), sub.clone(), sub]);
    // The keys are back in the box.
    user.press(Key::Enter, NONE);
    user.finish("Extracted “found” to “left”.");
    assert_eq!(fs::read_to_string(left.join("found/one.txt")).unwrap(), "one.txt");
}

#[test]
fn paths_in_the_bar() {
    let folder = Folder::new("paths");
    let root = folder.0.clone();
    make(&root);
    fs::create_dir(root.join("two words")).unwrap();
    fs::write(root.join("two words/file.txt"), "x").unwrap();
    let mut user = User::new(Some(root.clone()));
    let at = |place: PathBuf| move |window: &Window| window.place() == Some(&*place) && window.shown().is_some();
    let place = root.join("two words");

    // Pasting goes there at once, also with the quotes of "Copy as path".
    user.frame(vec![Event::Paste(format!("\"{}\"", place.display()))]);
    user.wait("the folder", at(place.clone()));
    assert_eq!((user.window.text.as_str(), &user.window.status()[..]), ("", "1 file"));
    user.press(Key::ArrowLeft, ALT);
    user.wait("the first folder", at(root.clone()));

    // A file is shown in its folder, and not opened.
    user.frame(vec![Event::Paste(place.join("file.txt").to_str().unwrap().into())]);
    user.wait("the file", |window| window.selected().is_some_and(|path| path.ends_with("file.txt")));
    assert!(user.window.place() == Some(&place) && user.opened.lock().unwrap().is_empty());

    // Typing waits for Enter, whatever was selected, and doesn't search meanwhile.
    user.type_text(root.to_str().unwrap());
    user.frame(vec![]);
    assert_eq!(user.window.status(), "Press Enter to go to this path.");
    assert!(user.window.place() == Some(&place) && user.window.selected().is_none() && user.names() == ["file.txt"]);
    user.press(Key::Enter, NONE);
    user.wait("the typed folder", at(root.clone()));

    // A wrong one stays, to correct it.
    let wrong = root.join("not there");
    user.frame(vec![Event::Paste(wrong.to_str().unwrap().into())]);
    user.wait("the reason", |window| window.status() == "There is no file or folder at this path.");
    assert_eq!((user.window.text.as_str(), user.window.place()), (wrong.to_str().unwrap(), Some(&*root)));
    user.press(Key::Escape, NONE);
    assert!(user.window.text.is_empty());

    // Other text is still a search, and nothing goes to another PC without Enter.
    user.frame(vec![Event::Paste("two words".into())]);
    user.frame(vec![]);
    assert_eq!((user.window.text.as_str(), user.window.place()), ("two words", Some(&*root)));
    user.press(Key::Escape, NONE);
    if cfg!(windows) {
        user.frame(vec![Event::Paste(r"\\ggb-no-such-server\share".into())]);
        std::thread::sleep(Duration::from_millis(50));
        user.frame(vec![]);
        assert_eq!(user.window.status(), "Press Enter to go to this path.");
    }
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn compressing() {
    let (_folder, left, right) = two_places("compressing");
    fs::create_dir(right.join("photos")).unwrap();
    fs::write(right.join("photos/one.txt"), "one").unwrap();
    fs::write(right.join("report.txt"), "report").unwrap();
    let mut user = User::new(Some(right.clone()));
    user.wait("the files", |window| window.shown().is_some_and(|answer| answer.found.len() >= 2));
    let ctx = user.ctx.clone();
    assert!(!user.window.can(Do::Compress));

    // Only Enter: a ZIP with the same name, next to it.
    user.click_text("photos");
    user.window.run(Do::Compress, &ctx);
    user.frame(vec![]);
    user.frame(vec![]);
    let question = user.window.packing().unwrap();
    assert_eq!((&question.name[..], &question.into[..]), ("photos", right.to_str().unwrap()));
    user.press(Key::Enter, NONE);
    user.finish("Made “photos.zip” here.");
    user.wait("the archive", |window| window.selected().is_some_and(|path| path.ends_with("photos.zip")));
    assert!(right.join("photos/one.txt").exists());
    user.press(Key::Z, CTRL);
    user.finish("Moved “photos.zip” to the");
    assert!(!right.join("photos.zip").exists());
    // The rows below it move up then.
    user.wait("the shorter list", |window| {
        window
            .shown()
            .is_some_and(|answer| (0..answer.found.len()).all(|row| answer.found.row(row).name != "photos.zip"))
    });

    // Everything else, only with the keyboard. First with mistakes.
    user.click_text("report.txt");
    user.window.run(Do::Compress, &ctx);
    user.frame(vec![]);
    user.frame(vec![]);
    user.press(Key::A, CTRL);
    user.type_text("a/b");
    user.press(Key::Enter, NONE);
    assert!(user.window.packing().unwrap().problem.is_some());
    user.frame(vec![]);
    user.press(Key::A, CTRL);
    user.type_text("mine.7Z");
    user.press(Key::Tab, NONE);
    user.press(Key::A, CTRL);
    user.type_text(left.to_str().unwrap());
    // Past Browse and ZIP to 7z, and past tar.zst to the password.
    for _ in 0..3 {
        user.press(Key::Tab, NONE);
    }
    user.press(Key::Space, NONE);
    assert_eq!(user.window.packing().unwrap().format, Format::SevenZip);
    user.press(Key::Tab, NONE);
    user.press(Key::Tab, NONE);
    user.type_text("secret");
    user.frame(vec![]);
    user.press(Key::Tab, NONE);
    user.type_text("secre");
    user.press(Key::Enter, NONE);
    assert_eq!(user.window.packing().unwrap().problem.as_deref(), Some("The two passwords aren't the same."));
    // The keys are where the mistake is.
    user.frame(vec![]);
    user.type_text("t");
    assert_eq!(user.window.packing().unwrap().again, "secret");
    user.press(Key::Enter, NONE);
    user.finish("Made “mine.7z” in “");
    assert!(fs::read(left.join("mine.7z")).unwrap().starts_with(b"7z"));

    user.window.run(Do::Compress, &ctx);
    user.frame(vec![]);
    user.press(Key::Escape, NONE);
    assert!(user.window.packing().is_none() && user.window.status() == "No archive was made.");
}

fn write_seven(path: &Path, password: &str) {
    use sevenz_rust2::encoder_options::AesEncoderOptions;
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter, EncoderMethod};

    let mut seven = ArchiveWriter::create(path).unwrap();
    seven.set_content_methods(vec![AesEncoderOptions::new(password.into()).into(), EncoderMethod::LZMA2.into()]);
    for name in ["one.txt", "sub/two.txt"] {
        seven.push_archive_entry(ArchiveEntry::new_file(name), Some(name.as_bytes())).unwrap();
    }
    seven.finish().unwrap();
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn looking_into_archives() {
    let (folder, left, right) = two_places("inside");
    let archive = right.join("open.zip");
    fs::write(&archive, small_zip(None)).unwrap();
    let before = fs::read(&archive).unwrap();
    let clipboard = Rc::new(Shared::default());
    let source = Source::Service(r"\\.\pipe\ggbrowser-not-there".into());
    let mut user = User::with(Some(right.clone()), source, Some(clipboard.clone()));
    let ctx = user.ctx.clone();
    // Pasting files reads the clipboard before the window gets the keys.
    let paste = |user: &mut User| {
        for pressed in [true, false] {
            let events = vec![Event::Key { key: Key::V, physical_key: None, pressed, repeat: false, modifiers: CTRL }];
            let mut input = RawInput { focused: true, events, ..RawInput::default() };
            eframe::App::raw_input_hook(&mut user.window, &user.ctx.clone(), &mut input);
            user.frame(input.events);
        }
    };
    let is_at = |window: &Window, place: &Path| window.place() == Some(place) && window.shown().is_some();

    // In with Enter, down with a double click's worth of keys, and out again.
    user.wait("the archive", |window| window.shown().is_some_and(|answer| answer.found.len() == 1));
    user.click_text("open.zip");
    assert!(user.window.can(Do::OpenOutside) && user.window.can(Do::Rename));
    user.press(Key::Enter, NONE);
    user.wait("its content", |window| is_at(window, &archive));
    assert_eq!(user.names(), ["sub", "one.txt"]);
    assert_eq!(user.window.status(), "1 folder, 1 file");
    user.click_text("sub");
    user.press(Key::Enter, NONE);
    user.wait("the folder in it", |window| is_at(window, &archive.join("sub")));
    assert_eq!(user.names(), ["two.txt"]);
    user.press(Key::ArrowUp, Modifiers::ALT);
    user.wait("the archive", |window| is_at(window, &archive) && window.selected() == Some(archive.join("sub")));

    // Nothing in it can be changed, by any key.
    user.click_text("one.txt");
    for action in
        [Do::Cut, Do::Delete, Do::DeleteForGood, Do::Rename, Do::NewFolder, Do::Paste, Do::Compress, Do::Space]
    {
        assert!(!user.window.can(action), "{action:?}");
    }
    user.press(Key::Delete, NONE);
    assert_eq!(user.window.status(), "Things in an archive can't be deleted. Extract them first.");
    user.press(Key::Delete, SHIFT);
    user.press(Key::F2, NONE);
    assert_eq!(user.window.status(), "Things in an archive can't be renamed. Extract them first.");
    user.frame(vec![Event::Cut]);
    assert_eq!(user.window.status(), "Things in an archive can't be moved. Extract them first.");
    clipboard.put(&[left.join("a.txt")], false);
    paste(&mut user);
    assert_eq!(user.window.status(), "Files can't be added to an archive yet.");
    for (key, modifiers) in [(Key::F7, NONE), (Key::D, CTRL), (Key::N, CTRL | SHIFT)] {
        user.press(key, modifiers);
        assert_eq!(user.window.status(), "This doesn't work in an archive. Extract it first.", "{key:?}");
    }
    let list = pos2(500.0, 500.0);
    assert!(user.window.desk().borrow().target(list).is_none());

    // Opens a copy that can't be written to, with the folder of its own.
    user.click_text("one.txt");
    user.press(Key::Enter, NONE);
    user.finish("Opened a read-only copy of “one.txt”.");
    let copy = user.opened.lock().unwrap().pop().unwrap();
    assert!(copy.ends_with("one.txt") && !copy.starts_with(&folder.0));
    assert_eq!(fs::read_to_string(&copy).unwrap(), "one.txt");
    assert!(fs::metadata(&copy).unwrap().permissions().readonly());
    fs::remove_dir_all(copy.parent().unwrap()).unwrap();

    // Searches in it, without any service.
    user.type_text("two");
    user.wait("a result", |window| window.answer.as_ref().is_some_and(|one| one.total == 1));
    assert_eq!(user.window.all_selected().len(), 0);
    user.press(Key::ArrowDown, NONE);
    assert_eq!(user.window.selected(), Some(archive.join("sub").join("two.txt")));
    // Copied from there, and pasted into a real folder, twice.
    user.frame(vec![Event::Copy]);
    user.press(Key::Escape, NONE);
    user.window.open(Some(left.clone()), None);
    user.settle();
    for name in ["two.txt", "two (2).txt"] {
        paste(&mut user);
        user.finish(&format!("Extracted “{name}” here."));
        assert_eq!(fs::read_to_string(left.join(name)).unwrap(), "sub/two.txt");
    }
    user.press(Key::Z, CTRL);
    user.finish("Moved “two (2).txt” to the");
    assert!(!left.join("two (2).txt").exists() && left.join("two.txt").exists());

    // Several at once, to a folder that is asked for. They don't get a folder around them.
    user.window.open(Some(archive.clone()), None);
    user.wait("the archive", |window| is_at(window, &archive));
    user.press(Key::A, CTRL);
    user.window.run(Do::ExtractTo, &ctx);
    user.frame(vec![]);
    user.frame(vec![]);
    assert_eq!(user.window.extracting().unwrap().text, right.to_str().unwrap());
    user.press(Key::Enter, NONE);
    user.finish("Extracted 2 things to “right”.");
    assert_eq!(fs::read_to_string(right.join("sub/two.txt")).unwrap(), "sub/two.txt");
    assert!(right.join("one.txt").exists() && fs::read_dir(&right).unwrap().count() == 3);
    user.press(Key::Z, CTRL);
    user.finish("Moved 2 things to the");
    assert_eq!(fs::read_dir(&right).unwrap().count(), 1);

    // Dragged to the other side.
    user.press(Key::F4, NONE);
    user.settle();
    user.press(Key::F6, NONE);
    user.settle();
    user.window.open(Some(right.clone()), None);
    user.settle();
    user.press(Key::F6, NONE);
    user.settle();
    assert!(user.window.can(Do::ExtractAll));
    user.click_text("sub");
    assert!(user.window.can(Do::CopyAcross) && !user.window.can(Do::MoveAcross));
    user.window.run(Do::CopyAcross, &ctx);
    user.finish("Extracted “sub” to “right”.");
    assert!(right.join("sub/two.txt").exists());
    // The mouse does the same, and never puts anything into the archive.
    let (from, free) = (user.find_text("one.txt"), pos2(670.0, 500.0));
    user.hold(from, free, SHIFT);
    assert!(user.see_text("Copy “one.txt” to “right”").is_some());
    user.pointer(free, Some(false), SHIFT);
    user.finish("Extracted “one.txt” to “right”.");
    assert!(right.join("one.txt").exists());
    user.press(Key::F6, NONE);
    user.settle();
    for _ in 0..3 {
        user.press(Key::ArrowDown, NONE);
    }
    assert_eq!(user.window.place(), Some(&*right));
    assert_eq!(user.selected().as_deref(), Some("open.zip"));
    assert!(!user.window.can(Do::CopyAcross) && !user.window.can(Do::MoveAcross));
    user.window.run(Do::MoveAcross, &ctx);
    assert_eq!(user.window.status(), "Files can't be added to an archive yet.");
    user.press(Key::F6, NONE);
    user.settle();

    // It changes while it is open, and then it is gone.
    fs::write(&archive, { small_zip(Some("x")) }).unwrap();
    fs::remove_file(&archive).unwrap();
    user.window.run(Do::Refresh, &ctx);
    user.wait("the reason", |window| window.shown().is_some_and(|answer| answer.error.is_some()));
    assert_eq!(user.window.shown().unwrap().error.as_deref(), Some("This folder doesn't exist."));
    fs::write(&archive, &before).unwrap();
    user.window.run(Do::Refresh, &ctx);
    user.wait("the archive", |window| window.shown().is_some_and(|answer| answer.found.len() == 2));
    assert_eq!(fs::read(&archive).unwrap(), before);
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn looking_into_locked_archives() {
    let (_folder, _, right) = two_places("locked");
    write_seven(&right.join("hidden.7z"), "right");
    fs::write(right.join("locked.zip"), small_zip(Some("right"))).unwrap();
    let mut user = User::new(Some(right.clone()));
    let ctx = user.ctx.clone();
    user.wait("the archives", |window| window.shown().is_some_and(|answer| answer.found.len() == 2));

    // Even the names need the password. Escape leaves it closed, and nothing asks again by itself.
    user.click_text("hidden.7z");
    user.press(Key::Enter, NONE);
    user.wait("the question", |window| window.extracting().is_some());
    user.frame(vec![]);
    user.press(Key::Escape, NONE);
    assert_eq!(user.window.status(), "Press F5 to type the password.");
    std::thread::sleep(Duration::from_millis(700));
    user.settle();
    assert!(user.window.extracting().is_none() && user.window.shown().unwrap().found.is_empty());
    user.press(Key::F5, NONE);
    user.wait("the question", |window| window.extracting().is_some());
    user.frame(vec![]);
    user.type_text("wrong");
    user.press(Key::Enter, NONE);
    user.wait("the reason", |window| window.extracting().is_some_and(|question| question.problem.is_some()));
    user.frame(vec![]);
    user.type_text("right");
    user.press(Key::Enter, NONE);
    user.wait("its content", |window| window.shown().is_some_and(|answer| answer.found.len() == 2));
    assert_eq!(user.names(), ["sub", "one.txt"]);
    // It isn't asked for again.
    user.click_text("one.txt");
    user.press(Key::Enter, NONE);
    user.finish("Opened a read-only copy of “one.txt”.");
    let copy = user.opened.lock().unwrap().pop().unwrap();
    assert_eq!(fs::read_to_string(&copy).unwrap(), "one.txt");
    fs::remove_dir_all(copy.parent().unwrap()).unwrap();

    // Here everybody sees the names, so it asks when a file is needed.
    user.window.open(Some(right.join("locked.zip")), None);
    user.wait("its content", |window| window.shown().is_some_and(|answer| answer.found.len() == 2));
    assert!(user.window.extracting().is_none());
    user.click_text("one.txt");
    user.press(Key::Enter, NONE);
    user.wait("the question", |window| window.extracting().is_some());
    user.frame(vec![]);
    user.type_text("right");
    user.press(Key::Enter, NONE);
    user.finish("Opened a read-only copy of “one.txt”.");
    let copy = user.opened.lock().unwrap().pop().unwrap();
    fs::remove_dir_all(copy.parent().unwrap()).unwrap();
    user.window.run(Do::ExtractAll, &ctx);
    user.frame(vec![]);
    user.frame(vec![]);
    user.press(Key::Enter, NONE);
    user.finish("Extracted “locked” to “right”.");
    assert_eq!(fs::read_to_string(right.join("locked/sub/two.txt")).unwrap(), "sub/two.txt");
}

/// Writes down what it was asked, and does nothing.
#[derive(Default)]
struct Pretend(Mutex<Vec<(&'static str, Vec<PathBuf>)>>);

impl Pretend {
    fn note(&self, what: &'static str, paths: &[PathBuf]) -> io::Result<()> {
        self.0.lock().unwrap().push((what, paths.to_vec()));
        if paths[0].ends_with("broken.txt") { Err(io::Error::other("out of order")) } else { Ok(()) }
    }
}

impl Desktop for Pretend {
    fn open_with(&self, file: &Path, _: Owner) -> io::Result<bool> {
        self.note("open with", &[file.to_owned()]).map(|()| !file.ends_with("no.txt"))
    }
    fn properties(&self, paths: &[PathBuf], _: Owner) -> io::Result<()> {
        self.note("properties", paths)
    }
    fn terminal(&self, folder: &Path) -> io::Result<()> {
        self.note("terminal", &[folder.to_owned()])
    }
}

#[test]
fn everyday_actions() {
    let folder = Folder::new("everyday");
    let root = folder.0.clone();
    fs::create_dir(root.join("sub; $x")).unwrap();
    for name in ["broken.txt", "no.txt", "one.txt"] {
        fs::write(root.join(name), name).unwrap();
    }
    fs::write(root.join("open.zip"), small_zip(None)).unwrap();
    let (desktop, clipboard) = (Arc::new(Pretend::default()), Rc::new(Shared::default()));
    let mut user = User::new(None);
    let options = Options {
        source: Some(Source::Service(r"\\.\pipe\ggbrowser-not-there".into())),
        folder: Some(root.clone()),
        lists: Some(root.join("lists")),
        clipboard: Some(clipboard.clone()),
        desktop: Some(desktop.clone()),
        ..Options::default()
    };
    user.window = Window::new(options, &user.ctx);
    user.wait("the list", |window| window.shown().is_some());
    let ctx = user.ctx.clone();
    let asked = |user: &mut User| {
        user.wait("the other program", |_| !desktop.0.lock().unwrap().is_empty());
        user.wait("the end of that", |window| {
            !["Choose", "Opening"].iter().any(|start| window.status().starts_with(start))
        });
        std::mem::take(&mut *desktop.0.lock().unwrap())
    };
    let is_text = |text: String| {
        let content = clipboard.read().unwrap();
        assert_eq!((content.text, content.files), (Some(text), None));
    };
    let text = |path: PathBuf| path.to_str().unwrap().to_owned();

    // With nothing selected they are about the open folder.
    assert!(!user.window.can(Do::OpenWith));
    user.press(Key::Enter, ALT);
    assert_eq!(asked(&mut user), [("properties", vec![root.clone()])]);
    user.window.run(Do::Terminal, &ctx);
    assert_eq!(asked(&mut user), [("terminal", vec![root.clone()])]);
    user.press(Key::C, CTRL | SHIFT);
    is_text(text(root.clone()));

    // A folder, which must not open by that key.
    user.click_text("sub; $x");
    user.press(Key::Enter, ALT);
    assert_eq!(asked(&mut user), [("properties", vec![root.join("sub; $x")])]);
    assert_eq!(user.window.place(), Some(&*root));
    user.window.run(Do::Terminal, &ctx);
    assert_eq!(asked(&mut user), [("terminal", vec![root.join("sub; $x")])]);
    assert!(!user.window.can(Do::OpenWith));

    // A file. The terminal starts next to it.
    user.click_text("one.txt");
    user.window.run(Do::Terminal, &ctx);
    assert_eq!(asked(&mut user), [("terminal", vec![root.clone()])]);
    user.window.run(Do::OpenWith, &ctx);
    assert_eq!(asked(&mut user), [("open with", vec![root.join("one.txt")])]);
    user.press(Key::C, CTRL | SHIFT);
    is_text(text(root.join("one.txt")));
    assert_eq!(user.window.status(), "Copied the path of “one.txt”.");

    // Files that were copied before are forgotten, or pasting the text would copy them.
    user.frame(vec![Event::Copy]);
    assert!(clipboard.read().unwrap().files.is_some());
    user.press(Key::C, CTRL | SHIFT);
    user.window.run(Do::Paste, &ctx);
    assert_eq!(user.window.status(), "There are no files to paste.");

    // Changing one's mind says nothing, and an error is shown.
    user.click_text("no.txt");
    user.window.run(Do::OpenWith, &ctx);
    asked(&mut user);
    assert!(!user.window.status().contains("no.txt"), "{}", user.window.status());
    user.click_text("broken.txt");
    user.window.run(Do::OpenWith, &ctx);
    asked(&mut user);
    assert_eq!(user.window.status(), "Can't open broken.txt: out of order");
    user.press(Key::Enter, ALT);
    asked(&mut user);
    assert_eq!(user.window.status(), "Can't show the properties: out of order");

    // The menu next to the files is about the open folder, whatever was selected before.
    let beside = pos2(user.find_text("one.txt").x, 640.0);
    user.mouse(beside, PointerButton::Secondary);
    user.frame(Vec::new());
    assert_eq!(user.selected(), None);
    user.click_text("Properties");
    assert_eq!(asked(&mut user), [("properties", vec![root.clone()])]);

    // Several.
    user.press(Key::A, CTRL);
    assert!(!user.window.can(Do::OpenWith) && !user.window.can(Do::Terminal));
    let all: Vec<_> = user.names().iter().map(|name| root.join(name)).collect();
    user.press(Key::Enter, ALT);
    assert_eq!(asked(&mut user), [("properties", all.clone())]);
    user.press(Key::C, CTRL | SHIFT);
    is_text(all.into_iter().map(text).collect::<Vec<_>>().join("\n"));

    // In an archive only the path makes sense.
    let archive = root.join("open.zip");
    user.click_text("open.zip");
    user.press(Key::Enter, NONE);
    user.wait("its content", |window| window.place() == Some(&archive) && window.shown().is_some());
    user.click_text("one.txt");
    for action in [Do::OpenWith, Do::Terminal, Do::Properties] {
        assert!(!user.window.can(action), "{action:?}");
        user.window.run(action, &ctx);
        assert_eq!(user.window.status(), "This doesn't work in an archive. Extract it first.");
    }
    user.press(Key::C, CTRL | SHIFT);
    is_text(text(archive.join("one.txt")));
    assert!(desktop.0.lock().unwrap().is_empty());
}

#[test]
fn renaming_many() {
    use ggb_app::renaming::Way;
    let folder = Folder::new("many");
    let root = folder.0.clone();
    for name in ["IMG_1.jpg", "IMG_2.jpg", "IMG_3.jpg", "z.txt"] {
        fs::write(root.join(name), name).unwrap();
    }
    let mut user = User::new(Some(root.clone()));
    let open = |user: &mut User| {
        user.press(Key::F2, NONE);
        assert!(user.window.renaming().is_some());
        user.frame(Vec::new());
    };
    user.click_text("IMG_1.jpg");
    user.press(Key::ArrowDown, SHIFT);
    user.press(Key::ArrowDown, SHIFT);

    // Closing it does nothing.
    open(&mut user);
    user.press(Key::Escape, NONE);
    assert!(user.window.renaming().is_none());
    assert_eq!(user.window.status(), "Nothing was renamed.");

    // Only with the keyboard. Enter does nothing as long as nothing would change.
    open(&mut user);
    user.press(Key::Enter, NONE);
    user.frame(Vec::new());
    user.type_text("img_");
    user.press(Key::Tab, NONE);
    user.type_text("Photo ");
    user.frame(Vec::new());
    let previews: Vec<_> = user.window.renaming().unwrap().previews().iter().map(|one| one.new.clone()).collect();
    assert_eq!(previews, ["Photo 1.jpg", "Photo 2.jpg", "Photo 3.jpg"].map(|name| Some(name.into())));
    let start = Instant::now();
    while user.window.renaming().unwrap().ready() != Some(3) {
        user.frame(Vec::new());
        assert!(start.elapsed() < Duration::from_secs(10));
    }
    user.press(Key::Enter, NONE);
    user.finish("Gave 3 things new names.");
    let photos = ["Photo 1.jpg", "Photo 2.jpg", "Photo 3.jpg"];
    user.wait("the new names", |window| window.all_selected().iter().filter(|path| path.exists()).count() == 3);
    assert_eq!(user.all_selected(), photos);

    // They are still selected, so the next change can follow at once. This one exchanges names.
    open(&mut user);
    user.click_text("New names");
    user.frame(Vec::new());
    let question = user.window.renaming().unwrap();
    assert_eq!(question.way, Way::Pattern);
    question.pattern = "Photo {number}".into();
    question.start = "2".into();
    question.look();
    user.wait("the button", |window| window.status() != "never" && window.all_selected().len() == 3);
    let start = Instant::now();
    while user.window.renaming().unwrap().ready() != Some(3) {
        user.frame(Vec::new());
        assert!(start.elapsed() < Duration::from_secs(10));
    }
    user.click_text("Rename 3");
    user.finish("Gave 3 things new names.");
    assert_eq!(fs::read_to_string(root.join("Photo 4.jpg")).unwrap(), "IMG_3.jpg");
    user.wait("the new names", |window| window.all_selected().iter().filter(|path| path.exists()).count() == 3);

    // One undo for each time.
    user.press(Key::Z, CTRL);
    user.finish("Gave 3 things their old names back.");
    assert_eq!(fs::read_to_string(root.join("Photo 1.jpg")).unwrap(), "IMG_1.jpg");
    user.press(Key::Z, CTRL);
    user.wait("the first names", |window| {
        window
            .shown()
            .is_some_and(|answer| (0..answer.found.len()).any(|row| answer.found.row(row).name == "IMG_1.jpg"))
    });
    assert_eq!(user.names(), ["IMG_1.jpg", "IMG_2.jpg", "IMG_3.jpg", "z.txt"]);

    // A name that is taken can't be chosen.
    user.press(Key::A, CTRL);
    open(&mut user);
    let question = user.window.renaming().unwrap();
    (question.way, question.pattern) = (Way::Pattern, "same".into());
    question.look();
    let start = Instant::now();
    while user.window.renaming().unwrap().previews()[0].problem.is_none() {
        assert!(start.elapsed() < Duration::from_secs(10));
    }
    user.find_text("3 names can't be used.");
    user.press(Key::Enter, NONE);
    assert!(user.window.renaming().is_some() && root.join("IMG_1.jpg").exists());
}

/// Remembers what it was told.
#[derive(Default)]
struct KnownKeys(Mutex<(ggb_app::shortcut::State, Option<String>)>);

impl ggb_app::shortcut::Shortcut for KnownKeys {
    fn state(&self) -> ggb_app::shortcut::State {
        self.0.lock().unwrap().0
    }

    fn set(&self, keys: Option<ggb_app::shortcut::Keys>) -> Result<(), String> {
        let mut known = self.0.lock().unwrap();
        if let Some(why) = known.1.take() {
            return Err(why);
        }
        known.0 = ggb_app::shortcut::State { keys, is_waiting: keys.is_some() };
        Ok(())
    }

    fn ensure(&self) {}
}

#[test]
fn searching_from_anywhere() {
    use ggb_app::shortcut::Keys;
    let folder = Folder::new("anywhere");
    let root = folder.0.clone();
    make(&root);
    let mut user = User::new(Some(root.clone()));
    let (call, called) = std::sync::mpsc::channel();
    user.window.take_calls(called);

    // The folder stays in its tab, and the box has the keys at once.
    user.press(Key::ArrowDown, NONE);
    user.type_text("old");
    call.send(()).unwrap();
    user.frame(Vec::new());
    assert_eq!((user.window.place(), user.window.tabs(), &user.window.text[..]), (None, (2, 1), ""));
    user.type_text("new");
    assert_eq!(user.window.text, "new");
    // Once more, and from the first tab: it doesn't fill up with tabs.
    call.send(()).unwrap();
    call.send(()).unwrap();
    user.frame(Vec::new());
    assert_eq!((user.window.tabs(), &user.window.text[..]), ((2, 1), ""));
    user.press(Key::Tab, CTRL);
    assert_eq!(user.window.place(), Some(&*root));
    // Something else has the keys.
    for _ in 0..3 {
        user.press(Key::Tab, NONE);
    }
    call.send(()).unwrap();
    user.frame(Vec::new());
    user.frame(Vec::new());
    user.type_text("x");
    assert_eq!((user.window.place(), user.window.tabs(), &user.window.text[..]), (None, (2, 1), "x"));

    // Also when a button of the same tab has them.
    user.press(Key::Tab, NONE);
    user.type_text("y");
    assert_eq!(user.window.text, "x");
    call.send(()).unwrap();
    user.frame(Vec::new());
    user.type_text("z");
    assert_eq!(user.window.text, "z");

    // A question stays.
    user.press(Key::Tab, CTRL);
    assert_eq!(user.window.text, "old");
    user.press(Key::Escape, NONE);
    user.wait("the files", |window| window.shown().is_some_and(|answer| !answer.found.is_empty()));
    user.press(Key::A, CTRL);
    user.press(Key::F2, NONE);
    assert!(user.window.renaming().is_some());
    call.send(()).unwrap();
    user.frame(Vec::new());
    assert!(user.window.renaming().is_some() && user.window.place() == Some(&*root));
    user.press(Key::Escape, NONE);

    // Turning it on, with other keys.
    if cfg!(not(windows)) {
        let ctx = user.ctx.clone();
        user.window.run(Do::Shortcut, &ctx);
        user.settle();
        assert!(user.see_text("ggbrowser").is_some());
        user.press(Key::Escape, NONE);
        assert!(user.window.shortcut().is_none());
        return;
    }
    assert!(!user.window.can(Do::Shortcut));
    let known = Arc::new(KnownKeys::default());
    let options = Options {
        folder: Some(root),
        lists: Some(folder.0.join("a")),
        shortcut: Some(known.clone()),
        ..Options::default()
    };
    let ctx = egui::Context::default();
    let window = Window::new(options, &ctx);
    let mut user = User { window, ctx: ctx.clone(), start: Instant::now(), opened: Arc::default() };
    user.settle();
    user.window.run(Do::Shortcut, &ctx);
    user.settle();
    assert_eq!(user.window.shortcut().unwrap().keys, Keys::USUAL);
    let both = Modifiers::CTRL | Modifiers::ALT;
    user.press(Key::Period, both);
    assert!(user.window.shortcut().unwrap().problem.is_some());
    user.press(Key::F9, both);
    let keys = Keys::read("Ctrl+Alt+F9");
    assert_eq!((Some(user.window.shortcut().unwrap().keys), &user.window.shortcut().unwrap().problem), (keys, &None));
    // The first time it doesn't work.
    known.0.lock().unwrap().1 = Some("taken".into());
    user.press(Key::Enter, NONE);
    user.wait("the problem", |window| window.shortcut().is_some_and(|box_| box_.problem.as_deref() == Some("taken")));
    user.click_text("Turn on");
    user.finish("Press Ctrl+Alt+F9 in any program to search.");
    assert!(user.window.shortcut().is_none() && known.0.lock().unwrap().0.keys == keys);
    user.window.run(Do::Shortcut, &ctx);
    user.settle();
    user.click_text("Turn off");
    user.finish("The shortcut is off.");
    assert_eq!(known.0.lock().unwrap().0.keys, None);
}

#[test]
fn sizes_of_folders() {
    let folder = Folder::new("sizes");
    let root = folder.0.join("files");
    fs::create_dir(&root).unwrap();
    for path in ["alone", "large/deep", "large/little", "small", "unknown"] {
        fs::create_dir_all(root.join(path)).unwrap();
    }
    for (path, size) in [("a file", 5000), ("small/one", 1)] {
        fs::write(root.join(path), vec![1; size]).unwrap();
    }
    let known = [
        ("a file", None, 5000, false),
        ("small", None, 0, true),
        ("one", Some(1), 1, false),
        ("large", None, 0, true),
        ("deep", Some(3), 0, true),
        ("x", Some(4), 3 << 20, false),
        ("little", Some(3), 0, true),
        ("y", Some(6), 1024, false),
        ("z", Some(3), 1024, false),
        ("alone", None, 0, true),
    ];
    let index = root.with_extension("ggb");
    fs::rename(index_of(&root, &known), &index).unwrap();
    let mut user = User::with_source(Some(root.clone()), Source::File(index));
    let sizes = |window: &Window| -> Vec<(String, Option<u64>)> {
        let found = &window.shown().unwrap().found;
        (0..found.len()).map(|row| found.row(row)).map(|row| (row.name, row.inside)).collect()
    };
    let expect =
        |list: &[(&str, Option<u64>)]| -> Vec<_> { list.iter().map(|(name, size)| ((*name).into(), *size)).collect() };
    let large = (3 << 20) + 2048;
    let by_name =
        expect(&[("alone", None), ("large", Some(large)), ("small", Some(1)), ("unknown", None), ("a file", None)]);
    user.wait("the sizes", |window| sizes(window) == by_name);
    // What is checked before deleting is still that of the folder itself.
    user.check(&root);
    user.find_text("3.0 MB");
    user.press(Key::ArrowDown, NONE);
    let (_, text) = focused(&mut user);
    assert!(text.starts_with("alone, Folder, 20"), "{text}");
    user.press(Key::ArrowDown, NONE);
    let (_, text) = focused(&mut user);
    assert!(text.starts_with("large, Folder, 3.0 MB, "), "{text}");

    // The largest first, those without a size last, and folders before files as always.
    user.press(Key::Num2, CTRL);
    let by_size =
        expect(&[("large", Some(large)), ("small", Some(1)), ("alone", None), ("unknown", None), ("a file", None)]);
    user.wait("the largest first", |window| sizes(window) == by_size);
    assert_eq!(user.selected().as_deref(), Some("large"));
    // From then on, lists are right when they first appear.
    let inside = expect(&[("deep", Some(3 << 20)), ("little", Some(1024))]);
    for _ in 0..10 {
        user.window.open(Some(root.join("large")), None);
        user.wait("the folder in it", |window| window.shown().is_some());
        assert_eq!(sizes(&user.window), inside);
        user.window.open(Some(root.clone()), None);
        user.wait("the first folder", |window| window.shown().is_some());
        assert_eq!(sizes(&user.window), by_size);
    }
    // A new folder has none yet.
    fs::create_dir(root.join("new")).unwrap();
    user.wait("the new one", |window| sizes(window).iter().any(|one| *one == ("new".into(), None)));
    assert_eq!(sizes(&user.window)[..2], by_size[..2]);
    // One that is gone and comes back under a name that the index knows.
    fs::remove_dir_all(root.join("small")).unwrap();
    user.wait("the deletion", |window| sizes(window).iter().all(|(name, _)| name != "small"));
    drop(user);

    // Without a service nothing waits for long, and nothing is made up.
    let mut user = User::new(Some(root.clone()));
    user.press(Key::Num2, CTRL);
    let start = Instant::now();
    user.window.open(Some(root.join("large")), None);
    user.wait("the folder", |window| window.shown().is_some());
    assert!(start.elapsed() < Duration::from_millis(1000));
    assert_eq!(sizes(&user.window), expect(&[("deep", None), ("little", None)]));
}

/// A folder that has none at first gets one while it is open.
#[test]
fn sizes_after_the_first_folder() {
    let folder = Folder::new("sizes-later");
    let root = folder.0.join("files");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("file"), "").unwrap();
    let index = root.with_extension("ggb");
    fs::rename(index_of(&root, &[("later", None, 0, true), ("one", Some(0), 7, false)]), &index).unwrap();
    let mut user = User::with_source(Some(root.clone()), Source::File(index));
    fs::create_dir(root.join("later")).unwrap();
    user.wait("its size", |window| {
        let found = &window.shown().unwrap().found;
        found.len() == 2 && found.row(0).inside == Some(7)
    });
}

#[test]
fn saved_searches() {
    let folder = Folder::new("saved");
    let root = folder.0.join("files");
    fs::create_dir_all(root.join("sub")).unwrap();
    let file = folder.0.join("settings.txt");
    let mut user = with_settings(&root, &file);
    // Nothing to save, which it says.
    user.press(Key::S, CTRL);
    assert!(user.window.saving().is_none());
    assert!(user.window.status().contains("Search for something first"), "{}", user.window.status());

    user.type_text("holiday");
    user.frame(Vec::new());
    user.click_text("Any kind");
    user.click_text("Video");
    user.click_text("Any size");
    user.click_text("Over 1 GB");
    user.click_text("Save search…");
    user.frame(Vec::new());
    assert_eq!(user.window.saving().unwrap().name, "holiday, Video, Over 1 GB");
    // The whole name is selected, so typing replaces it. None of it goes to the search.
    user.type_text("Films");
    user.frame(Vec::new());
    assert_eq!((&*user.window.saving().unwrap().name, &*user.window.text), ("Films", "holiday"));
    user.press(Key::Enter, NONE);
    assert!(user.window.saving().is_none());
    user.find_text("Searches");
    user.find_text("Saved as “Films”");

    // Another one, everywhere, may not have the same name.
    user.window.open(None, None);
    user.settle();
    user.type_text("size:>1g");
    user.frame(Vec::new());
    user.press(Key::S, CTRL);
    user.type_text("Films");
    user.press(Key::Enter, NONE);
    user.find_text("Another saved search has this name.");
    assert!(user.window.saving().is_some());
    user.type_text(" 2");
    user.press(Key::Enter, NONE);
    assert!(user.window.saving().is_none(), "the keys were lost");

    // A click brings all of it back, with the folder. Back leads to where one was.
    drop(user);
    let mut user = with_settings(&root.join("sub"), &file);
    user.click_text("Films");
    user.frame(Vec::new());
    assert_eq!((user.window.place(), &*user.window.text), (Some(&*root), "holiday"));
    user.find_text("Over 1 GB");
    user.find_text("Video");
    user.press(Key::ArrowLeft, ALT);
    user.settle();
    assert_eq!((user.window.place(), &*user.window.text), (Some(&*root.join("sub")), ""));
    user.click_text("Films 2");
    user.frame(Vec::new());
    assert_eq!((user.window.place(), &*user.window.text), (None, "size:>1g"));
    user.find_text("Any kind");

    // Another name, and removing it, both without the mouse.
    user.press(Key::S, CTRL);
    assert_eq!(user.window.saving().unwrap().name, "Films 2");
    user.type_text("Large");
    user.press(Key::Enter, NONE);
    user.find_text("Large");
    assert!(user.see_text("Films 2").is_none());
    user.press(Key::S, CTRL);
    user.press(Key::Tab, NONE);
    user.press(Key::Tab, NONE);
    user.press(Key::Space, NONE);
    assert!(user.window.saving().is_none());
    user.find_text("Save search…");
    assert!(user.see_text("Large").is_none());
    // Escape changes nothing, not even the search.
    user.press(Key::S, CTRL);
    user.press(Key::Escape, NONE);
    assert!(user.window.saving().is_none());
    assert_eq!(user.window.text, "size:>1g");
    drop(user);
    let kept = fs::read_to_string(&file).unwrap();
    assert_eq!(kept.lines().filter(|line| line.starts_with("search ")).count(), 1, "{kept}");
}

/// How many parts of the window the guide leaves bright, and whether its card is inside the window.
fn bright(user: &mut User, size: egui::Vec2) -> usize {
    let screen = Rect::from_min_size(Pos2::ZERO, size);
    let mut count = 0;
    // The card gets its place in the first frame with a new size.
    for _ in 0..3 {
        let input = RawInput {
            screen_rect: Some(screen),
            time: Some(user.start.elapsed().as_secs_f64()),
            focused: true,
            ..RawInput::default()
        };
        let output = user.ctx.run_ui(input, |ui| user.window.show(ui));
        let is_ring = |shape: &&egui::epaint::ClippedShape| matches!(&shape.shape, egui::Shape::Rect(rect) if rect.stroke.width == 2.0 && rect.corner_radius == egui::CornerRadius::same(2));
        count = output.shapes.iter().filter(is_ring).count();
        output.drop_without_applying_deltas();
    }
    let card = user.ctx.memory(|memory| memory.area_rect(egui::Id::unique("guide"))).unwrap();
    assert!(screen.contains_rect(card), "{card:?} in {screen:?}");
    count
}

#[test]
fn the_guide() {
    let folder = Folder::new("guide");
    let root = folder.0.clone();
    make(&root);
    let mut user = User::new(Some(root.clone()));
    assert!(buttons(&mut user).contains("Tour and keyboard shortcuts"));
    user.press(Key::ArrowDown, NONE);
    user.press(Key::F1, NONE);
    let at = |user: &User| user.window.guide().map(|guide| (guide.tab, guide.step));
    assert_eq!(at(&user), Some((Tab::Tour, 0)));
    // The window behind it does nothing now.
    user.type_text("x");
    user.press(Key::Delete, NONE);
    user.press(Key::ArrowDown, NONE);
    user.press(Key::A, CTRL);
    assert_eq!((&*user.window.text, user.all_selected()), ("", vec!["a".to_owned()]));

    // From the first step to the last with Enter alone, and each shows something in the window.
    for step in 0..9 {
        assert_eq!(at(&user), Some((Tab::Tour, step)));
        user.find_text(&format!("{} of 9", step + 1));
        // Wide enough for all the buttons at the top.
        assert!(bright(&mut user, vec2(1400.0, 800.0)) > 0, "step {step} shows nothing");
        bright(&mut user, vec2(420.0, 330.0));
        user.frame(Vec::new());
        assert_eq!(focused(&mut user).1, if step < 8 { "Next" } else { "Done" });
        if step == 4 {
            user.press(Key::ArrowLeft, NONE);
            assert_eq!(at(&user), Some((Tab::Tour, 3)));
            user.press(Key::ArrowRight, NONE);
        }
        user.press(Key::Enter, NONE);
    }
    assert_eq!(at(&user), None);
    assert!(root.join("a").exists());
    // The keys are back where they were.
    user.type_text("hello");
    user.frame(Vec::new());
    assert_eq!(user.window.text, "hello");

    // All keys, with a box to search in them. Neither that text nor Escape reaches the search.
    user.press(Key::F1, NONE);
    user.click_text("Archives");
    assert_eq!(at(&user), Some((Tab::Tour, 7)));
    user.click_text("Keyboard shortcuts");
    user.frame(Vec::new());
    assert_eq!(at(&user).unwrap().0, Tab::Keys);
    user.find_text("Start searching, without clicking anywhere");
    assert_eq!(bright(&mut user, vec2(1100.0, 700.0)), 0);
    user.type_text("undo");
    user.find_text("Z");
    assert!(user.see_text("Rename").is_none());
    user.type_text(" nothing like it");
    user.find_text("No key for that");
    user.press(Key::Escape, NONE);
    assert_eq!((at(&user), &*user.window.text), (None, "hello"));

    // The key that opens it closes it too, but not by being held.
    let key = |pressed| Event::Key { key: Key::F1, physical_key: None, pressed, repeat: false, modifiers: NONE };
    for _ in 0..3 {
        user.frame(vec![key(true)]);
        assert!(at(&user).is_some());
    }
    user.frame(vec![key(false)]);
    user.press(Key::F1, NONE);
    assert!(at(&user).is_none());
}

/// With the arrow keys, down to the last line.
#[test]
fn scrolling_the_keys() {
    let folder = Folder::new("guide-keys");
    let mut user = User::new(Some(folder.0.clone()));
    user.press(Key::F1, NONE);
    user.click_text("Keyboard shortcuts");
    user.frame(Vec::new());
    let last = "All actions, with a box to search in them";
    let is_visible = |user: &mut User| user.see_text(last).is_some_and(|at| at.y < 560.0);
    assert!(!is_visible(&mut user));
    for _ in 0..8 {
        user.press(Key::PageDown, NONE);
    }
    let start = Instant::now();
    while !is_visible(&mut user) {
        assert!(start.elapsed() < Duration::from_secs(2), "it is at {:?}", user.see_text(last));
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Only one window at a time may delete duplicates, and these share the place for such notes.
static DELETES_TWINS: Mutex<()> = Mutex::new(());

/// Two copies of a large file, three of a small one, and files that only have the same size.
fn make_twins(root: &Path) {
    for name in ["old", "new", "new/deep"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    let large = vec![b'l'; 3 << 20];
    let mut other = large.clone();
    other[2 << 20] = b'o';
    let small = vec![b's'; 1500 << 10];
    let files = [
        ("old/large.bin", &large),
        ("new/large copy.bin", &large),
        ("new/other.bin", &other),
        ("old/small.bin", &small),
        ("new/small.bin", &small),
        ("new/deep/small.bin", &small),
        ("old/tiny.txt", &b"tiny".to_vec()),
        ("new/tiny.txt", &b"tiny".to_vec()),
    ];
    for (name, content) in files {
        fs::write(root.join(name), content).unwrap();
        let file = fs::File::options().write(true).open(root.join(name)).unwrap();
        let age = Duration::from_secs(if name.starts_with("old") { 90_000 } else { 1000 });
        file.set_modified(std::time::SystemTime::now() - age).unwrap();
    }
}

/// How many copies there are, and which files are ticked.
fn twins_of(window: &mut Window) -> (Vec<usize>, Vec<String>) {
    let list = window.twins().unwrap();
    let (mut groups, mut ticked) = (Vec::new(), Vec::new());
    for row in list.rows().to_vec() {
        match row {
            twins::list::Row::Group(group) => groups.push(list.about(group).0),
            twins::list::Row::File(group, at) if list.is_ticked(group, at) => {
                let path = &list.file(group, at).path;
                let parent = path.parent().unwrap().file_name().unwrap().to_str().unwrap();
                ticked.push(format!("{parent}/{}", path.file_name().unwrap().to_str().unwrap()));
            }
            twins::list::Row::File(..) => {}
        }
    }
    ticked.sort();
    (groups, ticked)
}

#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn duplicates() {
    let _alone = DELETES_TWINS.lock().unwrap_or_else(|broken| broken.into_inner());
    let folder = Folder::new("twins");
    let root = folder.0.clone();
    make_twins(&root);
    let mut user = User::new(Some(root.clone()));
    user.press(Key::ArrowDown, NONE);
    assert_eq!(user.selected().as_deref(), Some("new"));
    user.press(Key::F8, NONE);
    assert!(user.window.has_twins_open());
    user.wait("all duplicates", |window| window.has_all_twins());
    // Largest gain first, nothing ticked, and the small ones left out.
    assert_eq!(twins_of(&mut user.window), (vec![2, 3], vec![]));
    assert_eq!(user.window.status(), "2 groups of duplicates, 5.9 MB can be freed.");
    user.find_text("2 copies, 3.0 MB each, 3.0 MB can be freed");

    // Nothing that is about the covered list works, though something is selected there.
    assert!(user.window.selected().is_none());
    for action in [Do::Rename, Do::Cut, Do::Copy, Do::Paste, Do::NewFolder, Do::Compress, Do::Properties, Do::Delete] {
        assert!(!user.window.can(action));
    }
    user.press(Key::Delete, NONE);
    assert!(user.window.status().starts_with("Tick the copies"), "{}", user.window.status());
    user.press(Key::F2, NONE);
    user.frame(vec![Event::Cut]);
    user.settle();
    assert!(root.join("new").exists() && user.window.has_twins_open());

    // By key, holding Space ticks once. The last copy can't be ticked.
    user.press(Key::ArrowDown, NONE);
    user.press(Key::ArrowDown, NONE);
    let space = |repeat, pressed| {
        let key = Event::Key { key: Key::Space, physical_key: None, pressed, repeat, modifiers: NONE };
        if pressed { vec![key, Event::Text(" ".into())] } else { vec![key] }
    };
    for (repeat, pressed) in [(false, true), (true, true), (true, true), (false, false)] {
        user.frame(space(repeat, pressed));
    }
    assert_eq!((twins_of(&mut user.window).1.len(), &*user.window.text), (1, ""));
    user.press(Key::ArrowDown, NONE);
    user.frame(space(false, true));
    assert_eq!(twins_of(&mut user.window).1.len(), 1);
    assert!(user.window.status().starts_with("One copy always has to stay"), "{}", user.window.status());
    user.find_text("Stays");

    // All but the oldest, from the menu.
    user.click_text("Tick all but one");
    user.click_text("The oldest");
    let all = vec!["deep/small.bin".to_owned(), "new/large copy.bin".into(), "new/small.bin".into()];
    assert_eq!(twins_of(&mut user.window).1, all);
    // The two newest small ones have nearly the same date, so take one that fits for sure.
    user.press(Key::Delete, NONE);
    user.wait("the trash", |window| window.status().starts_with("Moved"));
    assert!(user.window.status().ends_with("is emptied."), "{}", user.window.status());
    user.wait("no groups", |window| window.shown().is_none() && !window.status().contains("copies"));
    let start = Instant::now();
    while !twins_of(&mut user.window).0.is_empty() {
        assert!(start.elapsed() < Duration::from_secs(5));
        user.frame(Vec::new());
    }
    assert!(root.join("old/large.bin").exists() && root.join("old/small.bin").exists());
    assert!(!root.join("new/large copy.bin").exists() && !root.join("new/deep/small.bin").exists());
    assert_eq!(common::trashed(&root).len(), 3);

    // Undoing brings them back, also here.
    user.press(Key::Z, Modifiers::COMMAND);
    user.wait("the files", |window| window.status().starts_with("Restored") || window.status().contains("back"));
    let start = Instant::now();
    while twins_of(&mut user.window).0 != [2, 3] {
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", twins_of(&mut user.window));
        user.frame(Vec::new());
    }
    assert!(root.join("new/large copy.bin").exists());

    // Showing one in its folder, and back to the same list.
    user.press(Key::ArrowDown, NONE);
    user.press(Key::ArrowDown, NONE);
    user.press(Key::Enter, Modifiers::COMMAND);
    user.wait("its folder", |window| window.shown().is_some());
    assert_eq!(user.window.place().map(|place| place.parent() == Some(&root)), Some(true));
    assert!(user.selected().unwrap().starts_with("large"));
    // The app itself renamed it, so it stays in its group.
    user.press(Key::F2, NONE);
    user.new_name("renamed.bin");
    user.press(Key::Enter, NONE);
    user.wait("the new name", |window| window.status().starts_with("Renamed"));
    user.press(Key::F8, NONE);
    user.find_text("renamed.bin");
    let start = Instant::now();
    while start.elapsed() < Duration::from_millis(500) {
        user.frame(Vec::new());
    }
    assert_eq!(twins_of(&mut user.window).0, [2, 3]);
    // Another program changes one, and the list notices when it is opened again.
    let renamed = user.window.selected_twin_path().unwrap();
    user.press(Key::Enter, Modifiers::COMMAND);
    fs::write(&renamed, "other").unwrap();
    user.press(Key::F8, NONE);
    let start = Instant::now();
    while twins_of(&mut user.window).0 != [3] {
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", twins_of(&mut user.window));
        user.frame(Vec::new());
    }
    // Typing starts a search. After that the list is still there, but closing it keeps nothing.
    user.type_text("x");
    assert!(!user.window.has_twins_open() && user.window.twins().is_some());
    user.press(Key::Escape, NONE);
    user.window.open(Some(root.clone()), None);
    user.settle();
    user.press(Key::F8, NONE);
    assert_eq!(twins_of(&mut user.window).0, [3]);
    user.press(Key::Escape, NONE);
    assert!(user.window.twins().is_none() && user.window.shown().is_some());
}

/// Shift+Delete asks first, and reads both files again.
#[test]
#[cfg_attr(windows, ignore = "needs GGB_BROWSE_FOLDER")]
fn duplicates_for_good() {
    let _alone = DELETES_TWINS.lock().unwrap_or_else(|broken| broken.into_inner());
    let folder = Folder::new("twins-good");
    let root = folder.0.clone();
    make_twins(&root);
    let mut user = User::new(Some(root.clone()));
    user.press(Key::F8, NONE);
    user.wait("all duplicates", |window| window.has_all_twins());
    user.window.twins().unwrap().tick_all_but(&twins::list::Keep::In(root.join("old")));
    assert_eq!(twins_of(&mut user.window).1.len(), 3);
    // Changed in a way that the size and date don't show.
    let changed = root.join("new/large copy.bin");
    let date = fs::metadata(&changed).unwrap().modified().unwrap();
    let mut content = fs::read(&changed).unwrap();
    content[1 << 20] = b'?';
    fs::write(&changed, content).unwrap();
    fs::File::options().write(true).open(&changed).unwrap().set_modified(date).unwrap();
    user.frame(vec![Event::Key {
        key: Key::Delete,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::SHIFT,
    }]);
    user.wait("the question", |window| window.destroying().is_some());
    // Before that, the button does nothing.
    std::thread::sleep(Duration::from_millis(700));
    assert!(root.join("new/small.bin").exists());
    user.click_text("Delete permanently");
    let start = Instant::now();
    while root.join("new/small.bin").exists() || root.join("new/deep/small.bin").exists() {
        assert!(start.elapsed() < Duration::from_secs(5), "{}", user.window.status());
        user.frame(Vec::new());
    }
    assert!(changed.exists() && root.join("old/large.bin").exists() && root.join("old/small.bin").exists());
    assert!(common::trashed(&root).is_empty());
}
