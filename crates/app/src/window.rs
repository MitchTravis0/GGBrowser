//! One list with two sources: the open folder, or what a search finds in it.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use eframe::egui::accesskit::Live;
use eframe::egui::text::{CCursor, CCursorRange, LayoutJob, TextWrapping};
use eframe::egui::text_edit::TextEditState;
use eframe::egui::{
    self, Align, Align2, Button, Color32, EventFilter, FocusDirection, FontId, Id, Key, Modifiers, PointerButton, Rect,
    ScrollArea, Sense, Ui, ViewportCommand, WidgetInfo, pos2, vec2,
};

use ggb_core::{By, Order, fold_char};

use crate::actions::{Problem, TRASH};
use crate::archive;
use crate::clipboard::{self, Clipboard, Content, Files};
use crate::desktop::{self, Desktop};
use crate::destroy;
use crate::drag::{Desk, Outside};
use crate::drives::{Drive, Drives};
use crate::extracting;
use crate::folder::{self, Browser};
use crate::icons::{self, Icon};
use crate::inside::{self, Archives};
use crate::jobs::{Actions, Outcome, Report};
use crate::measure::{Kind, Measure};
use crate::open::{self, Owner};
use crate::packing;
use crate::picker::{self, Picker};
use crate::pictures::Pictures;
use crate::question::{self, Question};
use crate::rename::{self, Choice, Naming, moved, name_of};
use crate::search::{Answer, Filter, Found, Row, Searcher, Source, Wanted};
use crate::selection::Selection;
use crate::settings::{Edit, Look, Settings};
use crate::setup::{Installer, Setup, StandIn};
use crate::shortcut::Shortcut;
use crate::theme::{self, palette};
use crate::trash::Chosen;
use crate::unfinished::{self, Left, What};
use crate::updates::{Updater, Updates};
use crate::{process, text};
use crate::{renames, renaming};

mod carry;
mod commands;
mod filters;
pub mod guide;
mod look;
mod saving;
mod shortcut;
mod sides;
mod space;
mod tiles;
mod twins;
mod updates;
mod welcome;

use carry::Carry;
pub use commands::Do;
use commands::Finder;
use extracting::Then;
use look::Picked;
use sides::{Side, Tab};

pub const ROW: f32 = 34.0;
const TEXT: f32 = 14.0;
/// The height of the bar with the path and the search.
const BAR: f32 = 40.0;
const SIDE_ROW: f32 = 34.0;
/// In narrower windows the files need the space.
const WITH_SIDEBAR: f32 = 720.0;
const WITH_PREVIEW: f32 = 1000.0;
/// What people call the trash of their system.
const BIN: &str = if cfg!(windows) { "Recycle Bin" } else { "Trash" };
const GAP: f32 = 12.0;
/// The height of a heading in Home.
const HEADING: f32 = 44.0;
/// Searches and folders that take longer than this say so.
pub const SLOW: Duration = Duration::from_millis(500);
/// Most folders are listed within this time. Waiting for it avoids a flash of an empty list.
const MOMENT: Duration = Duration::from_millis(15);
/// The name of the service's pipe.
pub const SERVICE: &str = ggb_service::PIPE;

/// Opens a file, and says whether the user agreed.
pub type Opener = Arc<dyn Fn(&Path, Owner) -> io::Result<bool> + Send + Sync>;

#[derive(Default)]
pub struct Options {
    /// The service if there is none.
    pub source: Option<Source>,
    pub folder: Option<PathBuf>,
    pub search: String,
    /// The usual program if there is none.
    pub opener: Option<Opener>,
    /// For properties, terminals and other programs. That of the system if there is none.
    pub desktop: Option<Arc<dyn Desktop>>,
    /// To choose a folder. That of the system if there is none.
    pub picker: Option<Picker>,
    /// Where to note unfinished actions. The user's own folder if there is none.
    pub lists: Option<PathBuf>,
    /// Where the look and the pinned folders are kept. Nowhere if there is none.
    pub settings: Option<PathBuf>,
    /// For files. Without one, only this window can paste what it copied. The window library must pass on the keys then
    /// (`clipboard_shortcuts: false`).
    pub clipboard: Option<Rc<dyn Clipboard>>,
    /// How to set up search. It isn't offered without one.
    pub setup: Option<Arc<dyn Installer>>,
    /// The same, if it is only a trial.
    pub trial: Option<Arc<StandIn>>,
    /// How to get new versions. Without one, the window never asks about them.
    pub updates: Option<Arc<dyn Updater>>,
    /// The keys that work in every program. Without it, they aren't offered on Windows.
    pub shortcut: Option<Arc<dyn Shortcut>>,
    /// Names of actions to do first, for pictures.
    pub run: Vec<String>,
    pub measure: Option<Kind>,
    pub picture: Option<PathBuf>,
}

/// Takes back the hint that a file is being opened, and may leave another.
struct Opened {
    before: String,
    after: Option<String>,
    /// The file, if it is open now.
    file: Option<PathBuf>,
}

/// Whether the window closes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Closing {
    No,
    /// The user has to decide, because an action is running.
    Asked,
    WhenDone,
}

/// Somewhere to go back to.
#[derive(Clone, Default)]
struct Spot {
    wanted: Wanted,
    selected: Option<PathBuf>,
    /// In points.
    scroll: f32,
}

/// What to select once it is in the list.
struct Seek {
    path: PathBuf,
    reveal: bool,
}

/// A path from the bar, until it is known what is there.
struct Going {
    /// As it was in the bar.
    text: String,
    path: PathBuf,
    found: Receiver<Result<bool, String>>,
}

const PRESS_ENTER: &str = "Press Enter to go to this path.";

pub struct Window {
    going: Option<Going>,
    pub text: String,
    /// Whether it shows what takes space.
    is_space: bool,
    place: Option<PathBuf>,
    /// What the list was last asked for, and when.
    asked: Wanted,
    asked_at: Instant,
    folder_order: Order,
    /// Only for this search. The next one starts with the best again.
    search_order: Order,
    /// Also only for this search.
    filter: Filter,
    searcher: Searcher,
    browser: Browser,
    drives: Drives,
    /// What is known about archives, for both sides and all tabs.
    /// Where searches and the sizes of folders come from.
    source: Source,
    archives: Arc<Archives>,
    settings: Settings,
    /// Whether the window is wide enough for it.
    has_sidebar: bool,
    /// What the search found.
    pub answer: Option<Answer>,
    /// What is in the open folder. Kept while searching, so that it is there at once afterwards.
    folder: Option<Answer>,
    selection: Selection,
    /// The last key changed the text, so a screen reader should read that and not the list.
    is_typing: bool,
    seek: Option<Seek>,
    /// Many things to select, once they are in the list.
    seek_all: HashSet<PathBuf>,
    /// Open the best result when it is there, because Enter was pressed before.
    open_best: bool,
    /// Scroll so that the selected row shows, there if given.
    reveal: Option<Option<Align>>,
    /// Until the first list in the new order is there.
    is_resorted: bool,
    /// How many lines Page Up and Down move.
    page: usize,
    /// How many things are in one line. In a list only one.
    across: usize,
    /// Scroll to here, in rows.
    pub scroll_to: Option<f32>,
    scroll: f32,
    back: Vec<Spot>,
    forward: Vec<Spot>,
    /// What came of the last key or click.
    hint: Option<String>,
    /// Open while a new name is typed.
    naming: Option<Naming>,
    actions: Actions,
    /// What didn't work in the last action, one line each.
    problems: Vec<String>,
    /// What an earlier run didn't finish.
    left: Vec<Left>,
    clipboard: Option<Rc<dyn Clipboard>>,
    /// What Ctrl+V found, until the keys are looked at.
    pasted: Option<Content>,
    /// Whether the key is still down.
    is_pasting: bool,
    /// The number of the clipboard whose files are being moved.
    moving: Option<u32>,
    /// What the next Ctrl+V copies, and the text that the clipboard has as long as that is right.
    to_copy: Option<ToCopy>,
    /// Names are taken, and the user has to say what to do.
    question: Option<Question>,
    /// Whether to delete for good.
    destroying: Option<destroy::Question>,
    extracting: Option<extracting::Question>,
    packing: Option<packing::Question>,
    renaming: Option<renaming::Question>,
    anywhere: shortcut::Anywhere,
    guide: Option<guide::Guide>,
    /// Where the parts are that the guide shows.
    marks: Vec<(guide::Mark, Rect)>,
    /// The box for the name of a search.
    saving: Option<saving::Saving>,
    /// What came of the first part of the same action, which went to the trash.
    first_part: Option<(String, Vec<String>)>,
    closing: Closing,
    opener: Opener,
    desktop: Arc<dyn Desktop>,
    picker: Picker,
    /// What to show, and instead of what, once a file is open or not.
    opened: (Sender<Opened>, Receiver<Opened>),
    measure: Option<Measure>,
    picture: Option<PathBuf>,
    /// Still to be done, the last one first.
    first: Vec<String>,
    ctx: egui::Context,
    /// At least one.
    tabs: Vec<Tab>,
    tab: usize,
    /// The side where the keys don't go, if there are two.
    other: Option<Side>,
    /// Whether the keys go to the right side.
    is_right: bool,
    /// While the other side has its turn. It mustn't search, because there is only one searcher.
    is_quiet: bool,
    /// Where the last copy or move went.
    target: Option<PathBuf>,
    pictures: std::cell::RefCell<Pictures>,
    /// Files with the same content, once they were looked for.
    twins: Option<twins::Twins>,
    twin_options: twins::Options,
    known_twins: crate::twins::Known,
    finder: Option<Finder>,
    setup: Option<Setup>,
    trial: Option<Arc<StandIn>>,
    /// Whether Home is about that now.
    is_setting_up: bool,
    /// Whether that was decided already, which happens once.
    was_offered: bool,
    updates: Option<Updates>,
    /// When it last looked for a new version by itself.
    looked_at: Option<Instant>,
    /// The user wants to hear about it later.
    is_update_later: bool,
    /// Chosen while drawing, and done afterwards.
    pending: Option<Do>,
    /// What is being dragged.
    carry: Option<Carry>,
    desk: Rc<std::cell::RefCell<Desk>>,
    outside: Option<Box<dyn Outside>>,
    /// The pointer left the window with files.
    is_leaving: bool,
}

/// What Ctrl+C or Ctrl+X was about.
struct ToCopy {
    /// As it is on the clipboard.
    paths: String,
    chosen: Vec<Chosen>,
    is_move: bool,
    /// Of the clipboard.
    number: u32,
    /// If it is in an archive.
    picked: Option<Picked>,
}

impl Window {
    pub fn new(options: Options, ctx: &egui::Context) -> Self {
        // Lists on Windows and Linux stop at the end instead of springing back. In long lists egui's spring also
        // never comes to rest (0.38.1), which redraws the window forever.
        ctx.all_styles_mut(|style| style.spacing.scroll.kinetic.rubber_band = false);
        theme::set_up(ctx);
        let settings = Settings::open(options.settings);
        if settings.look() != Look::System {
            use_look(ctx, settings.look());
        }
        let (for_drives, for_pictures) = (ctx.clone(), ctx.clone());
        let (for_search, for_folder) = (ctx.clone(), ctx.clone());
        let source = options.source.unwrap_or_else(|| Source::Service(SERVICE.into()));
        let lists = options.lists.or_else(unfinished::folder);
        if let Some(copies) = lists.as_ref().map(|lists| lists.join(inside::COPIES)) {
            std::thread::spawn(move || inside::remove_old_copies(&copies));
        }
        let archives: Arc<Archives> = Arc::default();
        let browser = Browser::with(archives.clone(), Some(source.clone()), move || for_folder.request_repaint());
        browser.sort(Order::new(By::Name, false));
        browser.open(options.folder.clone());
        Self {
            text: options.search,
            is_space: false,
            place: options.folder,
            asked: Wanted::default(),
            asked_at: Instant::now(),
            folder_order: Order::new(By::Name, false),
            search_order: Order::default(),
            filter: Filter::default(),
            searcher: Searcher::start(source.clone(), move || for_search.request_repaint()),
            browser,
            drives: Drives::new(move || for_drives.request_repaint()),
            source,
            archives,
            settings,
            has_sidebar: false,
            answer: None,
            folder: None,
            selection: Selection::default(),
            is_typing: false,
            seek: None,
            open_best: false,
            reveal: None,
            is_resorted: false,
            page: 1,
            across: 1,
            scroll_to: None,
            scroll: 0.0,
            back: Vec::new(),
            forward: Vec::new(),
            hint: None,
            naming: None,
            left: lists.as_deref().map(unfinished::left).unwrap_or_default(),
            actions: Actions::new(lists),
            problems: Vec::new(),
            clipboard: options.clipboard,
            pasted: None,
            is_pasting: false,
            moving: None,
            to_copy: None,
            question: None,
            destroying: None,
            extracting: None,
            packing: None,
            renaming: None,
            anywhere: shortcut::Anywhere::new(options.shortcut),
            guide: None,
            marks: Vec::new(),
            saving: None,
            seek_all: HashSet::new(),
            first_part: None,
            closing: Closing::No,
            going: None,
            opener: options.opener.unwrap_or_else(|| Arc::new(open::open)),
            desktop: options.desktop.unwrap_or_else(|| Arc::new(desktop::System)),
            picker: options.picker.unwrap_or_else(|| Arc::new(picker::pick)),
            opened: channel(),
            measure: options.measure.map(Measure::new),
            picture: options.picture,
            first: options.run.into_iter().rev().collect(),
            ctx: ctx.clone(),
            tabs: vec![Tab::default()],
            tab: 0,
            other: None,
            is_right: false,
            is_quiet: false,
            target: None,
            pictures: Pictures::new(move || for_pictures.request_repaint()).into(),
            twins: None,
            twin_options: Default::default(),
            known_twins: Default::default(),
            finder: None,
            setup: options.setup.map(Setup::new),
            trial: options.trial,
            updates: options.updates.map(Updates::new),
            looked_at: None,
            is_update_later: false,
            is_setting_up: false,
            was_offered: false,
            pending: None,
            carry: None,
            desk: Rc::default(),
            outside: None,
            is_leaving: false,
        }
    }

    /// The open folder.
    pub fn place(&self) -> Option<&Path> {
        self.place.as_deref()
    }

    fn wanted(&self) -> Wanted {
        let mut wanted = Wanted {
            place: self.place.clone(),
            // A path is a place to go to, and nothing to search.
            text: if folder::typed(&self.text).is_some() { String::new() } else { self.text.clone() },
            order: self.folder_order,
            space: self.is_space,
            ..Wanted::default()
        };
        if wanted.is_search() {
            (wanted.order, wanted.filter) = (self.search_order, self.filter);
        } else if wanted.space {
            wanted.order = Order::new(By::Size, true);
        }
        wanted
    }

    /// What the list shows. Nothing while duplicates cover it, so that no key or button can mean what isn't visible.
    pub fn shown(&self) -> Option<&Answer> {
        if self.has_twins_open() { None } else { self.covered() }
    }

    /// The same, also while it is covered.
    fn covered(&self) -> Option<&Answer> {
        if self.asked.is_asked() { self.answer.as_ref() } else { self.folder.as_ref() }
    }

    /// The selected thing, or of several the one that was reached last.
    pub fn selected(&self) -> Option<PathBuf> {
        let row = self.selection.at().filter(|row| self.selection.contains(*row));
        Some(self.shown()?.found.path(row.or(self.selection.one())?))
    }

    pub fn all_selected(&self) -> Vec<PathBuf> {
        let Some(answer) = self.shown() else { return Vec::new() };
        self.selection.rows().map(|row| answer.found.path(row)).collect()
    }

    fn spot(&self) -> Spot {
        Spot { wanted: self.wanted(), selected: self.selected(), scroll: self.scroll }
    }

    /// Opens a folder, or the list of drives, as a new step that can be undone with "back".
    pub fn open(&mut self, place: Option<PathBuf>, select: Option<PathBuf>) {
        let here = self.spot();
        let here_is_space = self.asked.is_space();
        if here.wanted.place != place || here.wanted.is_search() {
            self.back.push(here);
            self.forward.clear();
        }
        // From a list of what takes space to the next one, but from a search to the files. In an archive there is none.
        let space = here_is_space && !place.as_deref().is_some_and(inside::may_be_inside);
        self.go(Spot { wanted: Wanted { place, space, ..Wanted::default() }, selected: None, scroll: 0.0 });
        self.seek = select.map(|path| Seek { path, reveal: true });
        self.seek_in_loaded();
    }

    fn go(&mut self, spot: Spot) {
        self.hide_twins();
        self.is_resorted = false;
        self.naming = None;
        if self.place != spot.wanted.place || self.folder.as_ref().is_none_or(|folder| folder.error.is_some()) {
            self.browser.open(spot.wanted.place.clone());
            self.folder = None;
        }
        if spot.wanted.is_search() {
            (self.search_order, self.filter) = (spot.wanted.order, spot.wanted.filter);
        }
        (self.place, self.text, self.is_space) = (spot.wanted.place, spot.wanted.text, spot.wanted.space);
        self.answer = None;
        self.selection.clear();
        self.seek = spot.selected.map(|path| Seek { path, reveal: false });
        self.is_typing = false;
        self.scroll_to = Some(spot.scroll / ROW);
        self.ask();
        self.seek_in_loaded();
    }

    /// After a search in a folder its list is still there, so no new one comes that would select the thing.
    fn seek_in_loaded(&mut self) {
        if self.folder.is_some() && !self.asked.is_asked() {
            self.keep_selection(None);
        }
    }

    fn go_back(&mut self) {
        if let Some(spot) = self.back.pop() {
            self.forward.push(self.spot());
            self.go(spot);
        }
    }

    fn go_forward(&mut self) {
        if let Some(spot) = self.forward.pop() {
            self.back.push(self.spot());
            self.go(spot);
        }
    }

    /// Opens the folder around this one, with this one selected.
    fn go_up(&mut self) {
        if let Some(here) = self.place.clone() {
            self.open(here.parent().map(Path::to_owned), Some(here));
        }
    }

    /// Starts the search for what is in the box, or ends it.
    fn ask(&mut self) {
        let wanted = self.wanted();
        if !wanted.is_search() {
            (self.search_order, self.filter) = (Order::default(), Filter::default());
        }
        if wanted == self.asked {
            return;
        }
        if !self.is_quiet {
            self.hide_twins();
        }
        if !wanted.is_search() || !self.asked.is_search() {
            self.answer = None;
            self.selection.clear();
        }
        if std::mem::take(&mut self.is_resorted) {
            // It isn't about this list any more.
            self.seek = None;
        }
        self.naming = None;
        self.asked = wanted.clone();
        self.asked_at = Instant::now();
        self.open_best = false;
        self.hint = None;
        self.send_search();
    }

    /// Sorts by this, or turns the order around if it already is. A search goes back to the best after that.
    fn sort_by(&mut self, by: By) {
        if self.asked.is_space() {
            return;
        }
        let is_search = self.asked.is_search();
        // The largest and the newest are what people look for.
        let first = Order::new(by, by != By::Name);
        let order = match self.asked.order {
            now if now == first => Order::new(by, !first.is_down),
            now if now.by == by && is_search => Order::default(),
            _ => first,
        };
        if is_search {
            self.search_order = order;
        } else {
            self.folder_order = order;
            self.browser.sort(order);
        }
        // Otherwise the text has changed as well, and asking for that comes next.
        if (Wanted { order: self.asked.order, ..self.wanted() }) != self.asked {
            return;
        }
        self.asked.order = order;
        self.asked_at = Instant::now();
        self.naming = None;
        self.hint = None;
        // The list goes to the selected thing, or to the top.
        self.seek = self.selection.one().and_then(|_| self.selected()).map(|path| Seek { path, reveal: true });
        self.scroll_to = None;
        self.is_resorted = true;
        if is_search {
            self.send_search();
        }
    }

    fn open_row(&mut self, row: usize, ctx: &egui::Context) {
        let Some(found) = self.shown().map(|answer| &answer.found).filter(|found| row < found.len()) else { return };
        let (about, path) = (found.row(row), found.path(row));
        let is_inside = self.may_be_inside();
        if about.is_dir || !is_inside && archive::is_archive(&about.name) {
            self.open(Some(path), None);
            return;
        }
        self.selection.only(row);
        if is_inside {
            self.open_from_archive(&path, ctx);
        } else {
            self.open_file(path, ctx);
        }
    }

    /// On its own thread, because Windows may ask something first, and some programs start slowly.
    fn open_file(&mut self, file: PathBuf, ctx: &egui::Context) {
        self.open_with_system(file, false, ctx);
    }

    /// A copy comes from an archive.
    fn open_with_system(&mut self, file: PathBuf, is_copy: bool, ctx: &egui::Context) {
        let name = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let before = format!("Opening {name}…");
        self.hint = Some(before.clone());
        let (opener, done, ctx, owner) =
            (self.opener.clone(), self.opened.0.clone(), ctx.clone(), Owner::this_window());
        std::thread::spawn(move || {
            let mut is_open = false;
            let after = match opener(&file, owner) {
                Ok(agreed) => {
                    is_open = agreed;
                    (is_copy && agreed).then(|| {
                        format!("Opened a read-only copy of “{name}”. Changes to it don't go into the archive.")
                    })
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    Some(format!("{name} doesn't exist any more."))
                }
                Err(error) => Some(format!("Can't open {name}: {error}")),
            };
            // Fails if the window was closed meanwhile.
            let _ = done.send(Opened { before, after, file: (is_open && !is_copy).then_some(file) });
            ctx.request_repaint();
        });
    }

    /// Lets another program do something with files, on its own thread for the same reason. That says whether the file
    /// is open now.
    fn ask_desktop(
        &mut self,
        (before, failed): (String, String),
        ctx: &egui::Context,
        work: impl FnOnce(&dyn Desktop, Owner) -> io::Result<Option<PathBuf>> + Send + 'static,
    ) {
        self.hint = Some(before.clone()).filter(|text| !text.is_empty());
        let (desktop, done, ctx, owner) =
            (self.desktop.clone(), self.opened.0.clone(), ctx.clone(), Owner::this_window());
        std::thread::spawn(move || {
            let (file, after) = match work(&*desktop, owner) {
                Ok(file) => (file, None),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    (None, Some(format!("{failed}: it doesn't exist any more")))
                }
                Err(error) => (None, Some(format!("{failed}: {error}"))),
            };
            let _ = done.send(Opened { before, after, file });
            ctx.request_repaint();
        });
    }

    fn open_with(&mut self, file: PathBuf, ctx: &egui::Context) {
        let name = name_of(&file);
        let texts = (format!("Choose a program for {name}…"), format!("Can't open {name}"));
        self.ask_desktop(texts, ctx, move |desktop, owner| Ok(desktop.open_with(&file, owner)?.then_some(file)));
    }

    /// Of what is selected, or else of the open folder.
    fn show_properties(&mut self, ctx: &egui::Context) {
        let mut paths = self.all_selected();
        if paths.is_empty() {
            paths.extend(self.place.clone());
        }
        let texts = (String::new(), "Can't show the properties".into());
        self.ask_desktop(texts, ctx, move |desktop, owner| desktop.properties(&paths, owner).map(|()| None));
    }

    /// Where a terminal would start: in the selected folder, in that of the selected file, or in the open one.
    fn terminal_place(&self) -> Option<PathBuf> {
        let selected = self.shown().zip(self.selection.one()).map(|(answer, row)| {
            let path = answer.found.path(row);
            if answer.found.row(row).is_dir { Some(path) } else { path.parent().map(Path::to_owned) }
        });
        selected.unwrap_or_else(|| self.place.clone())
    }

    fn open_terminal(&mut self, ctx: &egui::Context) {
        let Some(place) = self.terminal_place() else { return };
        let texts = ("Opening a terminal…".into(), "Can't open a terminal".into());
        self.ask_desktop(texts, ctx, move |desktop, _| desktop.terminal(&place).map(|()| None));
    }

    /// The paths of what is selected, or else of the open folder, as text.
    fn copy_paths(&mut self, ctx: &egui::Context) {
        let mut paths = self.all_selected();
        if paths.is_empty() {
            paths.extend(self.place.clone());
        }
        let Some(texts) = paths.iter().map(|path| path.to_str()).collect::<Option<Vec<_>>>() else {
            self.hint = Some("This name has characters that can't be copied as text.".into());
            return;
        };
        let text = texts.join("\n");
        if let Some(clipboard) = &self.clipboard {
            if let Err(error) = clipboard.write(&text, None) {
                self.hint = Some(format!("The clipboard can't be used right now: {error}"));
                return;
            }
        } else {
            ctx.copy_text(text);
        }
        // Pasting means this text now, not files from before.
        self.to_copy = None;
        self.moving = None;
        self.hint = Some(match &paths[..] {
            [one] => format!("Copied the path of “{}”.", short_name(one)),
            more => format!("Copied {} paths.", text::count(more.len() as u64)),
        });
    }

    /// Asks for a new name.
    fn start_naming(&mut self) {
        self.hint = None;
        if self.selection.len() > 1 {
            self.rename_many();
            return;
        }
        let Some((answer, row)) = self.shown().zip(self.selection.one()) else { return };
        if self.may_be_inside() {
            self.hint = Some(self.not_here("renamed"));
            return;
        }
        let (path, is_dir) = (answer.found.path(row), answer.found.row(row).is_dir);
        if answer.found.is_top() || path.parent().is_none() {
            self.hint = Some(self.not_here("renamed"));
        } else {
            self.naming = Some(Naming::new(path, is_dir));
        }
    }

    fn rename_many(&mut self) {
        match self.chosen() {
            Some(chosen) => {
                self.naming = None;
                self.problems.clear();
                self.renaming = Some(renaming::Question::new(chosen, &self.ctx));
            }
            None => self.hint = Some(self.not_here("renamed")),
        }
    }

    /// Shows the box for many new names.
    fn ask_for_names(&mut self, ctx: &egui::Context) {
        let Some(mut question) = self.renaming.take() else { return };
        match question.show(ctx) {
            (_, Some(wishes)) => self.actions.rename_many(wishes, ctx),
            (extracting::Choice::Cancel, _) => self.hint = Some("Nothing was renamed.".into()),
            _ => self.renaming = Some(question),
        }
    }

    pub fn renaming(&mut self) -> Option<&mut renaming::Question> {
        self.renaming.as_mut()
    }

    /// Goes on with the same things selected, under their new names.
    fn renamed_many(&mut self, report: Report, ways: &[(PathBuf, PathBuf)], how: [&str; 2]) {
        let how = how[usize::from(report.done.len() != 1)];
        if report.done.is_empty() && report.problems.is_empty() {
            self.hint = Some("Stopped. Nothing was renamed.".into());
        } else {
            self.tell(report, "Gave", how);
        }
        let hint = self.hint.take();
        self.follow_renames(ways, false);
        self.seek_all = renames::last_places(ways).into_iter().collect();
        self.hint = hint;
    }

    /// Asks for the name of a new folder.
    fn start_folder(&mut self) {
        let Some(place) = self.place.clone() else { return };
        let taken: HashSet<_> = self.shown().map_or_else(HashSet::new, |answer| {
            (0..answer.found.len()).map(|row| answer.found.row(row).name.to_lowercase()).collect()
        });
        let names = (2..).map(|number| format!("New folder ({number})"));
        let name =
            std::iter::once("New folder".to_owned()).chain(names).find(|name| !taken.contains(&name.to_lowercase()));
        self.hint = None;
        self.naming = name.map(|name| Naming::folder(place, name));
    }

    /// Why something doesn't work in Home.
    fn not_here(&self, what: &str) -> String {
        if self.may_be_inside() {
            return format!("Things in an archive can't be {what}. Extract them first.");
        }
        let is_file = |row: usize| self.shown().is_some_and(|answer| !answer.found.row(row).is_dir);
        if self.selection.rows().any(is_file) {
            return "Press Ctrl+Enter to go to the folder of the file first.".into();
        }
        let here = if what == "renamed" { " here" } else { "" };
        format!("Drives can't be {what}{here}.")
    }

    fn undo(&mut self, ctx: &egui::Context) {
        self.naming = None;
        self.problems.clear();
        self.actions.undo(ctx);
    }

    /// Shows what came of an action.
    fn finish(&mut self, outcome: Outcome) {
        match &outcome {
            Outcome::Trashed(report) | Outcome::Deleted(report) | Outcome::Restored(report) => {
                self.look_at_twins(&report.done);
            }
            Outcome::AsksToDelete(question) => {
                if let Some(report) = &question.before {
                    self.look_at_twins(&report.done);
                }
            }
            _ => {}
        }
        let frees_later = self.has_twins_open()
            && matches!(&outcome, Outcome::Trashed(report) if !report.done.is_empty() && report.problems.is_empty());
        match outcome {
            Outcome::Made(Ok(path)) => {
                self.naming.take_if(|naming| naming.is_folder);
                self.hint = Some(format!("Made the folder “{}”.", name_of(&path)));
                if !self.asked.is_search() && self.place.as_deref() == path.parent() {
                    self.is_typing = false;
                    self.seek = Some(Seek { path, reveal: true });
                }
                self.refresh();
            }
            Outcome::Made(Err((name, problem))) => {
                let text = match problem {
                    Problem::NotAllowed => "You don't have permission to make a folder here.".into(),
                    Problem::Gone => "This folder doesn't exist any more.".into(),
                    Problem::Other(error) => format!("The folder can't be made: {error}"),
                    problem => problem.explain(&name, &name),
                };
                match self.naming.as_mut().filter(|naming| naming.is_folder) {
                    Some(naming) => naming.problem = Some(text),
                    None => self.hint = Some(text),
                }
            }
            Outcome::Unmade(result, path) => {
                let name = name_of(&path);
                self.hint = Some(match result {
                    Ok(()) => format!("Removed the new folder “{name}”."),
                    Err(problem) => format!("Not undone. {}", problem.explain(&name, &name)),
                });
                self.refresh();
            }
            Outcome::Renamed(Ok(done), ..) => {
                let hint = format!("Renamed “{}” to “{}”.", name_of(&done.from), name_of(&done.to));
                let select = self.naming.take_if(|naming| naming.is_about(&done.from)).is_some();
                self.follow_rename(&done.from, &done.to, select);
                self.hint = Some(hint);
            }
            Outcome::Renamed(Err(problem), path, new) => {
                let text = problem.explain(&name_of(&path), &new);
                let mut naming = self.naming.as_mut().filter(|naming| naming.is_about(&path));
                match &mut naming {
                    // Another name may work.
                    Some(naming) if problem.may_pass() || matches!(problem, Problem::BadName(_)) => {
                        naming.problem = Some(text);
                    }
                    _ => {
                        if naming.is_some() {
                            self.naming = None;
                        }
                        self.hint = Some(text);
                    }
                }
            }
            Outcome::RenameUndone(Ok(()), done) => {
                self.follow_rename(&done.to, &done.from, true);
                self.hint = Some(format!("“{}” has its old name “{}” again.", name_of(&done.to), name_of(&done.from)));
            }
            Outcome::RenameUndone(Err(problem), done) => {
                let why = problem.explain(&name_of(&done.to), &name_of(&done.from));
                self.hint = Some(format!("Not undone. {why}"));
            }
            Outcome::RenamedMany(report, ways) => self.renamed_many(report, &ways, ["a new name", "new names"]),
            Outcome::ManyUndone(report, ways) => {
                self.renamed_many(report, &ways, ["its old name back", "their old names back"]);
            }
            Outcome::Trashed(report) | Outcome::CopyUndone(report) => {
                self.tell(report, "Moved", &format!("to the {TRASH}"));
                if frees_later && let Some(hint) = &mut self.hint {
                    *hint += &format!(" The space is free once the {TRASH} is emptied.");
                }
                // Shows it without waiting for the next look.
                self.refresh();
            }
            Outcome::Asks(question) => self.question = Some(question),
            Outcome::AsksToDelete(mut question) => {
                if let Some(report) = question.before.take() {
                    self.tell(report, "Moved", &format!("to the {TRASH}"));
                    self.first_part = Some((self.hint.take().unwrap_or_default(), std::mem::take(&mut self.problems)));
                    self.refresh();
                }
                self.destroying = Some(question);
            }
            Outcome::Deleted(report) => {
                self.tell_rest(report);
                self.refresh();
            }
            Outcome::Broken => {
                self.hint = Some(
                    "Something went wrong in the app, so it stopped halfway. Close it and start it again: it will say what is unfinished."
                        .into(),
                );
                self.refresh();
            }
            Outcome::AsksToExtract(question) => self.extracting = Some(question),
            Outcome::Extracted(report) => self.extracted(report),
            Outcome::Unpacked(report) => self.unpacked(report, &self.ctx.clone()),
            Outcome::AsksToPack(question) => self.packing = Some(question),
            Outcome::Packed(report) => self.packed(report),
            Outcome::Copied(report) => self.copied(report, false),
            Outcome::Moved(report) => self.copied(report, true),
            Outcome::MoveUndone(report) => {
                self.seek_first(&report);
                self.tell(report, "Moved", "back");
                self.refresh();
            }
            Outcome::Restored(report) => {
                if let [one] = &report.done[..]
                    && (self.asked.is_search() || self.place.as_deref() == one.parent())
                {
                    self.seek = Some(Seek { path: one.clone(), reveal: true });
                }
                self.tell(report, "Brought", &format!("back from the {TRASH}"));
                self.refresh();
            }
        }
    }

    fn copied(&mut self, report: Report, is_move: bool) {
        // What was cut is gone from its place, so pasting it again makes no sense. If some of it is left, it does.
        let is_all = !report.done.is_empty() && report.problems.is_empty() && report.left + report.skipped == 0;
        if let (Some(number), Some(clipboard), true) = (self.moving.take(), &self.clipboard, is_move && is_all) {
            clipboard.clear(number);
            self.to_copy.take_if(|own| own.number == number);
        }
        self.seek_first(&report);
        let how = match self.target.take() {
            Some(target) if Some(&target) != self.place.as_ref() => format!("to “{}”", short_name(&target)),
            _ => "here".into(),
        };
        self.tell(report, if is_move { "Moved" } else { "Copied" }, &how);
        self.refresh();
    }

    fn extracted(&mut self, report: Report) {
        self.seek_first(&report);
        if report.done.is_empty() && report.problems.is_empty() {
            self.hint = Some("Stopped. Nothing was extracted.".into());
        } else {
            let how = match report.done.first().and_then(|first| first.parent()) {
                Some(folder) if Some(folder) != self.place.as_deref() => format!("to “{}”", short_name(folder)),
                _ => "here".into(),
            };
            self.tell(report, "Extracted", &how);
        }
        self.refresh();
    }

    /// Shows the question where to extract, or for the password.
    fn ask_about_archives(&mut self, ctx: &egui::Context) {
        let Some(mut question) = self.extracting.take() else { return };
        match question.show(ctx, &self.picker) {
            extracting::Choice::None => self.extracting = Some(question),
            extracting::Choice::Go if question.then == Then::Look => {
                self.archives.remember(&question.archives[0].path, &question.password);
                self.hint = None;
                self.refresh();
            }
            extracting::Choice::Go => self.actions.extract(question, ctx),
            extracting::Choice::Cancel if question.then == Then::Look => {
                self.hint = Some("Press F5 to type the password.".into());
            }
            extracting::Choice::Cancel if question.then == Then::Open => {
                self.hint = Some("Nothing was opened.".into());
            }
            extracting::Choice::Cancel => match self.actions.leave_archives(question) {
                Some(report) => self.extracted(report),
                None => self.hint = Some("Nothing was extracted.".into()),
            },
        }
    }

    fn packed(&mut self, report: Report) {
        self.seek_first(&report);
        if report.done.is_empty() && report.problems.is_empty() {
            self.hint = Some("Stopped. No archive was made.".into());
        } else {
            let how = match report.done.first().and_then(|first| first.parent()) {
                Some(folder) if Some(folder) != self.place.as_deref() => format!("in “{}”", short_name(folder)),
                _ => "here".into(),
            };
            self.tell(report, "Made", &how);
        }
        self.refresh();
    }

    /// Shows the question how to make an archive.
    fn ask_to_pack(&mut self, ctx: &egui::Context) {
        let Some(mut question) = self.packing.take() else { return };
        match question.show(ctx, &self.picker) {
            (_, Some(order)) => self.actions.pack(order, ctx),
            (extracting::Choice::Cancel, _) => self.hint = Some("No archive was made.".into()),
            _ => self.packing = Some(question),
        }
    }

    pub fn packing(&self) -> Option<&packing::Question> {
        self.packing.as_ref()
    }

    /// The question about archives that is open.
    pub fn extracting(&self) -> Option<&extracting::Question> {
        self.extracting.as_ref()
    }

    /// Selects the first one, if it is in the open folder.
    fn seek_first(&mut self, report: &Report) {
        if let Some(first) = report.done.first()
            && !self.asked.is_search()
            && self.place.as_deref() == first.parent()
        {
            self.seek = Some(Seek { path: first.clone(), reveal: true });
        }
    }

    /// Shows the question about taken names.
    fn ask_about_names(&mut self, ctx: &egui::Context) {
        let Some(mut question) = self.question.take() else { return };
        let is_move = question.is_move();
        match question.show(ctx) {
            question::Choice::None => self.question = Some(question),
            question::Choice::Answered => self.actions.answered(question, ctx),
            question::Choice::Cancel => {
                // The rest is still in its place, so it can be pasted again.
                self.moving = None;
                match self.actions.give_up(question) {
                    Some(report) => self.copied(report, is_move),
                    None => self.hint = Some(format!("Nothing was {}.", if is_move { "moved" } else { "copied" })),
                }
            }
        }
    }

    /// Shows the question about deleting for good.
    fn ask_to_delete(&mut self, ctx: &egui::Context) {
        let Some(mut question) = self.destroying.take() else { return };
        match question.show(ctx) {
            destroy::Choice::None => self.destroying = Some(question),
            destroy::Choice::Delete => self.actions.delete(question, ctx),
            destroy::Choice::Cancel => {
                self.tell_rest(Report { problems: question.kept(), ..Report::default() });
                let is_undo = self.actions.keep(question);
                let first = self.hint.take().filter(|hint| !hint.is_empty());
                self.hint = Some(match (first, is_undo) {
                    (Some(first), true) => format!("{first} The other copies stay."),
                    (Some(first), false) => first,
                    (None, true) => "Not undone, so the copies stay.".into(),
                    (None, false) => "Nothing was deleted.".into(),
                });
            }
        }
    }

    /// Says what was deleted for good, after what went to the trash in the same action.
    fn tell_rest(&mut self, report: Report) {
        let (first, mut problems) = self.first_part.take().unwrap_or_default();
        let single = report.problems.len() == 1 && !problems.is_empty();
        if single {
            problems.extend(report.problems.iter().cloned());
        }
        self.tell(report, "Deleted", "permanently");
        problems.append(&mut self.problems);
        self.problems = problems;
        let rest = self.hint.take().unwrap_or_default();
        self.hint = Some([first, rest].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" "));
    }

    /// The question about deleting for good that is open.
    pub fn destroying(&self) -> Option<&destroy::Question> {
        self.destroying.as_ref()
    }

    /// Whether a question has to be answered first.
    fn is_asking(&self) -> bool {
        self.question.is_some()
            || self.destroying.is_some()
            || self.extracting.is_some()
            || self.packing.is_some()
            || self.renaming.is_some()
            || self.finder.is_some()
            || self.anywhere.is_asking()
            || self.saving.is_some()
            || self.guide.is_some()
    }

    /// The question that is open.
    pub fn question(&self) -> Option<&Question> {
        self.question.as_ref()
    }

    /// Says what was done, and keeps what wasn't for the lines below.
    fn tell(&mut self, report: Report, verb: &str, how: &str) {
        let Report { done, problems, left, skipped } = report;
        let mut parts = Vec::new();
        match &done[..] {
            [] => {}
            [one] => parts.push(format!("{verb} “{}” {how}.", name_of(one))),
            more => parts.push(format!("{verb} {} things {how}.", text::count(more.len() as u64))),
        }
        if skipped > 0 {
            parts.push(format!("Skipped {}.", text::count(skipped as u64)));
        }
        if left > 0 {
            parts.push(format!("Stopped before the other {}.", text::count(left as u64)));
        }
        match &problems[..] {
            [] => {}
            [one] => parts.push(one.clone()),
            more => parts.push(format!("{} didn't work:", text::count(more.len() as u64))),
        }
        self.hint = Some(parts.join(" "));
        self.problems = if problems.len() > 1 { problems } else { Vec::new() };
    }

    /// What is selected, or nothing if it can't be changed: drives, and what is in an archive.
    fn chosen(&self) -> Option<Vec<Chosen>> {
        if self.may_be_inside() { None } else { self.listed() }
    }

    /// The same, also in an archive.
    fn listed(&self) -> Option<Vec<Chosen>> {
        let answer = self.shown()?;
        let chosen: Vec<_> = self
            .selection
            .rows()
            .map(|row| {
                let Row { size, modified, is_dir, .. } = answer.found.row(row);
                Chosen::new(answer.found.path(row), is_dir, size, modified)
            })
            .collect();
        let is_top = answer.found.is_top();
        (!is_top && chosen.iter().all(|one| one.path.parent().is_some())).then_some(chosen)
    }

    /// Moves what is selected to the trash, or asks whether to delete it for good.
    fn delete(&mut self, for_good: bool, ctx: &egui::Context) {
        self.naming = None;
        self.problems.clear();
        self.hint = None;
        match self.chosen() {
            Some(chosen) if for_good => self.actions.ask_to_delete(chosen, ctx),
            Some(chosen) => self.actions.trash(chosen, ctx),
            None => self.hint = Some(self.not_here("deleted")),
        }
    }

    /// Remembers what is selected, to copy or move it somewhere. The paths also go to the clipboard, as text for other programs.
    /// That also shows later whether something else was copied since.
    fn remember(&mut self, is_move: bool, ctx: &egui::Context) {
        let picked = if is_move { None } else { self.picked() };
        let Some(chosen) = (if picked.is_some() { self.listed() } else { self.chosen() }) else {
            self.hint = Some(self.not_here(if is_move { "moved" } else { "copied" }));
            return;
        };
        let paths: Vec<_> = chosen.iter().map(|one| one.path.to_string_lossy()).collect();
        let paths = paths.join("\n");
        let mut number = 0;
        let mut place = "a folder";
        if let Some(clipboard) = &self.clipboard {
            let files = Files { paths: chosen.iter().map(|one| one.path.clone()).collect(), is_move };
            // Other programs can't read them in an archive.
            let is_plain = picked.is_none() && files.paths.iter().all(|path| clipboard::is_plain(path));
            match clipboard.write(&paths, is_plain.then_some(&files)) {
                Ok(new) => number = new,
                Err(error) => {
                    self.to_copy = None;
                    self.hint = Some(format!("The clipboard can't be used right now: {error}"));
                    return;
                }
            }
            if is_plain {
                place = "a folder here or in Explorer";
            }
        } else {
            ctx.copy_text(paths.clone());
        }
        let what = match &chosen[..] {
            [one] => format!("“{}”", name_of(&one.path)),
            more => format!("{} things", text::count(more.len() as u64)),
        };
        let verb = if is_move { "move" } else { "copy" };
        self.hint = Some(format!("Ready to {verb} {what}. Open {place} and press Ctrl+V."));
        self.to_copy = Some(ToCopy { paths, chosen, is_move, number, picked });
    }

    /// Copies or moves what was remembered into the open folder, or these files that another program put on the clipboard.
    /// Files from the clipboard, which may be our own.
    fn paste_content(&mut self, content: Content, ctx: &egui::Context) {
        let Content { files: Some(files), number, .. } = content else {
            self.hint = Some("These aren't files on a drive yet. Paste them in Explorer first.".into());
            return;
        };
        // Of our own ones we know what the list showed.
        let is_own = self.to_copy.as_ref().is_some_and(|own| {
            own.number == number
                && own.is_move == files.is_move
                && own.chosen.iter().map(|one| &one.path).eq(&files.paths)
        });
        self.paste((!is_own).then_some((files, number)), ctx);
    }

    fn paste(&mut self, other: Option<(Files, u32)>, ctx: &egui::Context) {
        // With an action running, there would be nothing to see of it.
        if self.actions.busy() {
            return;
        }
        let Some((is_move, number)) = (match (&other, &self.to_copy) {
            (Some((files, number)), _) => Some((files.is_move, *number)),
            (None, own) => own.as_ref().map(|own| (own.is_move, own.number)),
        }) else {
            return;
        };
        let verb = if is_move { "move" } else { "copy" };
        if self.asked.is_search() || !self.text.is_empty() {
            self.hint = Some(format!("Empty the search box first. The {verb} goes into the open folder."));
        } else if self.may_be_inside() {
            self.hint = Some("Files can't be added to an archive yet.".into());
        } else if let Some(place) = self.place.clone() {
            self.naming = None;
            self.problems.clear();
            self.hint = None;
            self.moving = is_move.then_some(number);
            self.target = Some(place.clone());
            match (other, &self.to_copy) {
                (Some((files, _)), _) => self.actions.copy_paths(files.paths, place, is_move, ctx),
                (None, Some(ToCopy { picked: Some(picked), .. })) => self.take_out(picked.clone(), place, ctx),
                (None, Some(own)) => self.actions.copy(own.chosen.clone(), place, is_move, ctx),
                (None, None) => {}
            }
        } else {
            self.hint = Some(format!("Open a folder first. The {verb} goes into it."));
        }
    }

    /// Keeps the open folder and the way back right after something got another name.
    fn follow_rename(&mut self, from: &Path, to: &Path, select: bool) {
        self.follow_renames(&[(from.into(), to.into())], select);
    }

    /// The same for several, one after the other.
    fn follow_renames(&mut self, ways: &[(PathBuf, PathBuf)], select: bool) {
        for (from, to) in ways {
            let recent = self.settings.recent().iter().map(|(path, _)| path);
            if self.settings.pins().iter().chain(recent).any(|path| path.starts_with(from)) {
                self.settings.edit(Edit::Moved(from.clone(), to.clone()));
            }
        }
        self.follow_elsewhere(ways);
        self.rename_twins(ways);
        sides::follow_spots(self.back.iter_mut().chain(&mut self.forward), ways);
        if let Some(place) = self.place.as_deref().and_then(|place| sides::follow_all(place, ways)) {
            // The open folder itself, or one above it.
            let spot = self.spot();
            let selected = spot.selected.map(|path| sides::follow_all(&path, ways).unwrap_or(path));
            self.go(Spot { wanted: Wanted { place: Some(place), ..spot.wanted }, selected, ..spot });
            return;
        }
        if select
            && let [(_, to)] = ways
            && (self.asked.is_search() || self.place.as_deref() == to.parent())
        {
            self.seek = Some(Seek { path: to.clone(), reveal: true });
        }
        // Shows it without waiting for the next look.
        self.refresh();
    }

    /// Opens the folder that the selected thing is in.
    fn show_in_folder(&mut self) {
        if self.selection.len() > 1 {
            self.hint = Some("Select only one to show its folder.".into());
        } else if let Some(path) = self.selected()
            && let Some(folder) = path.parent()
        {
            self.open(Some(folder.to_owned()), Some(path));
        }
    }

    fn enter(&mut self, ctx: &egui::Context) {
        if self.selection.len() > 1 {
            self.hint = Some("Select only one to open it.".into());
        } else if let Some(row) = self.selection.one() {
            self.open_row(row, ctx);
        } else if let Some(path) = folder::typed(&self.text) {
            self.go_to(path, ctx);
        } else if self.asked.is_search() {
            self.open_best = true;
        }
    }

    /// Goes to a path from the bar. Looks at it on another thread, because the drive can be asleep or far away.
    fn go_to(&mut self, path: PathBuf, ctx: &egui::Context) {
        let (send, found) = channel();
        let (at, ctx) = (path.clone(), ctx.clone());
        std::thread::spawn(move || {
            // Fails if the user went elsewhere meanwhile.
            let _ = send.send(folder::is_folder(&at));
            ctx.request_repaint();
        });
        self.hint = Some("Looking…".into());
        self.going = Some(Going { text: self.text.clone(), path, found });
    }

    /// Opens the folder at the path, or that of the file.
    fn arrive(&mut self) {
        let Some(result) = self.going.as_ref().and_then(|going| going.found.try_recv().ok()) else { return };
        let Some(Going { text, path, .. }) = self.going.take() else { return };
        if text != self.text {
            return;
        }
        self.hint = None;
        match result {
            Ok(true) => self.open(Some(path), None),
            Ok(false) => self.open(path.parent().map(Path::to_owned), Some(path)),
            Err(why) => self.hint = Some(why),
        }
    }

    /// Makes the events for the clipboard, which the window library doesn't do for files: with only files there, it keeps
    /// Ctrl+V to itself.
    fn clipboard_keys(&mut self, input: &mut egui::RawInput) {
        let Some(clipboard) = &self.clipboard else { return };
        // Then the key can be let go without us hearing of it.
        self.is_pasting &= input.focused;
        for event in std::mem::take(&mut input.events) {
            let egui::Event::Key { key, pressed, modifiers, .. } = event else {
                input.events.push(event);
                continue;
            };
            let command = modifiers.command_only();
            let shift = modifiers.shift_only();
            let is_paste = key == Key::Paste || (command && key == Key::V) || (shift && key == Key::Insert);
            if !pressed {
                self.is_pasting &= !matches!(key, Key::Paste | Key::V | Key::Insert);
                input.events.push(event);
            } else if key == Key::Copy || (command && matches!(key, Key::C | Key::Insert)) {
                input.events.push(egui::Event::Copy);
            } else if key == Key::Cut || (command && key == Key::X) || (shift && key == Key::Delete) {
                input.events.push(egui::Event::Cut);
            } else if is_paste {
                match clipboard.read() {
                    Ok(mut content) => {
                        content.text =
                            content.text.filter(|text| !text.is_empty()).map(|text| text.replace("\r\n", "\n"));
                        // Holding the key must not copy files again and again.
                        if !self.is_pasting || content.files.is_none() {
                            input.events.extend(content.text.clone().map(egui::Event::Paste));
                            self.pasted = Some(content);
                        }
                    }
                    Err(error) => self.hint = Some(format!("The clipboard can't be used right now: {error}")),
                }
                self.is_pasting = true;
            } else {
                input.events.push(event);
            }
        }
    }

    /// Takes the keys that work everywhere before the search box sees them, so that the list can be used
    /// while typing.
    fn keys(&mut self, ui: &mut Ui, in_box: bool) {
        // If it isn't used now, it was meant for something else.
        let pasted = self.pasted.take();
        self.drop_nothing(ui);
        if self.is_asking() || self.carry.is_some() {
            return;
        }
        // Those with Alt first, because the others would also match with it.
        let alt = |ui: &mut Ui, key| ui.input_mut(|input| input.consume_key(Modifiers::ALT, key));
        let mouse = |ui: &mut Ui, button| ui.input(|input| input.pointer.button_pressed(button));
        if alt(ui, Key::ArrowLeft) | mouse(ui, PointerButton::Extra1) {
            self.go_back();
        }
        if alt(ui, Key::ArrowRight) | mouse(ui, PointerButton::Extra2) {
            self.go_forward();
        }
        if alt(ui, Key::ArrowUp) {
            self.go_up();
        }
        if self.has_twins_open() {
            self.command_keys(ui);
            // One of them may have closed it.
            if self.finder.is_none() && in_box && self.has_twins_open() {
                self.twins_keys(ui);
            }
            return;
        }
        for (key, by, _) in SORT_KEYS {
            let new = ui.input(|input| input.events.iter().any(|event| is_new_press(event, key)));
            if self.naming.is_none() && ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, key)) && new {
                self.leave_text(ui.ctx());
                self.sort_by(by);
            }
        }
        self.command_keys(ui);
        if self.finder.is_some() {
            return;
        }
        if !in_box {
            return;
        }
        let (page, across) = (self.page as isize, self.across as isize);
        // While typing, the text needs these keys.
        let sideways = across > 1 && (self.text.is_empty() || !self.selection.is_empty());
        let step = ui.input_mut(|input| {
            let mut count = |key| input.count_and_consume_key(Modifiers::NONE, key) as isize;
            let lines =
                count(Key::ArrowDown) - count(Key::ArrowUp) + (count(Key::PageDown) - count(Key::PageUp)) * page;
            lines * across + if sideways { count(Key::ArrowRight) - count(Key::ArrowLeft) } else { 0 }
        });
        let count = self.shown().filter(|_| !self.is_welcome()).map_or(0, |answer| answer.found.len());
        if step != 0 && count > 0 {
            self.leave_text(ui.ctx());
            // From nothing, the first key leads to the first thing.
            let row = match self.selection.at() {
                Some(row) => (row as isize + step).clamp(0, count as isize - 1) as usize,
                None if across > 1 => 0,
                None => (step - 1).clamp(0, count as isize - 1) as usize,
            };
            self.is_typing = false;
            if ui.input(|input| input.modifiers.shift) {
                self.selection.extend(row, false);
            } else {
                self.selection.only(row);
            }
            self.reveal = Some(None);
            self.seek = None;
            self.hint = None;
        }
        // Going on without changing the selection, to pick things that aren't next to each other.
        let step = ui.input_mut(|input| {
            let mut count = |key| input.count_and_consume_key(Modifiers::COMMAND, key) as isize;
            (count(Key::ArrowDown) - count(Key::ArrowUp)) * across
        });
        if step != 0 && count > 0 {
            self.leave_text(ui.ctx());
            let now = self.selection.at().map_or(-1, |row| row as isize);
            self.selection.move_to((now + step).clamp(0, count as isize - 1) as usize);
            self.is_typing = false;
            self.reveal = Some(None);
            self.seek = None;
        }
        if let Some(row) = self.selection.at()
            && ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Space))
        {
            self.leave_text(ui.ctx());
            self.selection.toggle(row);
            self.is_typing = false;
            self.seek = None;
            self.hint = None;
        }
        // While typing, this selects the text. After choosing something in the list, it goes on there.
        let is_list = self.text.is_empty() || !self.selection.is_empty();
        if count > 0 && is_list && ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::A)) {
            self.leave_text(ui.ctx());
            self.selection.all(count);
            self.seek = None;
            self.hint = None;
        }
        // Only new presses. Holding the key must not open a file again and again.
        let new = ui.input(|input| input.events.iter().any(|event| is_new_press(event, Key::Enter)));
        if ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Enter)) && new {
            self.show_in_folder();
        }
        if ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter)) && new {
            self.enter(ui.ctx());
        }
        // With Shift it means for good. On Windows, egui makes "cut" of that (egui-winit 0.38.1).
        let shift = ui.input(|input| input.modifiers.shift_only());
        if shift && !self.selection.is_empty() && self.is_text_at_end(ui.ctx()) {
            let new = ui.input(|input| input.events.iter().any(|event| is_new_press(event, Key::Delete)));
            let key = ui.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::Delete)) && new;
            if take_event(ui, |event| matches!(event, egui::Event::Cut)) || key {
                self.delete(true, ui.ctx());
            }
        }
        // Only a new press, or holding it would delete one thing after another. If there is something to delete behind the text cursor, the key belongs to the text.
        let new = ui.input(|input| input.events.iter().any(|event| is_new_press(event, Key::Delete)));
        let plain = ui.input(|input| input.modifiers.is_none());
        if !self.selection.is_empty()
            && self.is_text_at_end(ui.ctx())
            && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Delete))
            && new
            && plain
        {
            self.delete(false, ui.ctx());
        }
        // Selected text in the box is copied by the box itself.
        if !self.selection.is_empty() && self.has_no_text_selected(ui.ctx()) {
            if take_event(ui, |event| matches!(event, egui::Event::Copy)) {
                self.remember(false, ui.ctx());
            } else if !shift && take_event(ui, |event| matches!(event, egui::Event::Cut)) {
                self.remember(true, ui.ctx());
            }
        }
        match pasted {
            Some(content) if content.files.is_some() => {
                take_event(ui, |event| matches!(event, egui::Event::Paste(_)));
                self.paste_content(content, ui.ctx());
            }
            Some(content) if content.is_unfinished && content.text.is_none() => self.paste_content(content, ui.ctx()),
            _ => {}
        }
        if let Some(ToCopy { paths, .. }) = &self.to_copy
            && take_event(ui, |event| matches!(event, egui::Event::Paste(pasted) if pasted == paths))
        {
            self.paste(None, ui.ctx());
        }
        if ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::F2)) {
            self.start_naming();
        }
        // While there is text in the box, this belongs to the text, and otherwise never, or holding it would bring
        // back old text. Only a new press undoes something. With Shift it would mean the opposite.
        let new = ui.input(|input| input.events.iter().any(|event| is_new_press(event, Key::Z)));
        let shift = ui.input(|input| input.modifiers.shift);
        if self.text.is_empty() && ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Z)) && new && !shift
        {
            self.undo(ui.ctx());
        }
        if ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            if self.text.is_empty() {
                self.selection.clear();
            }
            self.text.clear();
        }
        // Only a new press. Holding the key to delete the text shouldn't go on to leave the folder.
        if self.text.is_empty()
            && ui.input(|input| input.events.iter().any(|event| is_new_press(event, Key::Backspace)))
        {
            self.go_up();
        }
    }

    fn has_no_text_selected(&self, ctx: &egui::Context) -> bool {
        let state = TextEditState::load(ctx, search_id());
        state.and_then(|state| state.cursor.char_range()).is_none_or(|range| range.is_empty())
    }

    fn is_text_at_end(&self, ctx: &egui::Context) -> bool {
        let state = TextEditState::load(ctx, search_id());
        state
            .and_then(|state| state.cursor.char_range())
            .is_none_or(|range| range.is_empty() && range.primary.index == CCursor::end_of_str(&self.text).index)
    }

    /// After something was chosen in the list, Delete means that and not the text.
    fn leave_text(&self, ctx: &egui::Context) {
        if let Some(mut state) = TextEditState::load(ctx, search_id()) {
            state.cursor.set_char_range(Some(CCursorRange::one(CCursor::end_of_str(&self.text))));
            state.store(ctx, search_id());
        }
    }

    fn search_box(&mut self, ui: &mut Ui) {
        let id = search_id();
        let focused = ui.memory(|memory| memory.focused());
        if focused == Some(id) {
            // Enter would mean something else again.
            self.naming = None;
        }
        self.keys(ui, focused.is_none_or(|focused| focused == id));
        let hint = match &self.place {
            Some(place) => format!("Search in {}", short_name(place)),
            None => "Search everything".into(),
        };
        let is_asking = self.is_asking();
        let has_text = !self.text.is_empty();
        ui.add_space(6.0);
        let edit = egui::TextEdit::singleline(&mut self.text)
            .id(id)
            .hint_text(egui::RichText::new(&hint).size(15.0))
            .font(FontId::proportional(15.0))
            .frame(egui::Frame::NONE)
            .align(Align2::LEFT_CENTER)
            .min_size(vec2(0.0, BAR))
            .desired_width(ui.available_width() - if has_text { 30.0 } else { 0.0 });
        let response = ui.add_enabled(!is_asking, edit);
        if has_text && icon_button(ui, Icon::Close, 28.0, !is_asking, "Clear the search", "Escape") {
            self.text.clear();
        }
        if response.changed() {
            self.is_typing = true;
            self.hint.take_if(|hint| hint == PRESS_ENTER);
            if let Some(path) = folder::typed(&self.text) {
                // Enter is about the path now.
                self.selection.clear();
                self.hint = Some(PRESS_ENTER.into());
                let is_pasted = ui.input(|input| {
                    input.events.iter().any(|event| matches!(event, egui::Event::Paste(text) if *text == self.text))
                });
                if is_pasted && folder::is_local(&path) {
                    self.go_to(path, ui.ctx());
                }
            }
        }
        self.arrive();
        ui.ctx().accesskit_node_builder(id, |node| {
            node.set_label(hint);
            node.set_keyboard_shortcut("Escape");
        });
        // From the first frame on, so that typing works at once.
        if !self.is_asking() && ui.memory(|memory| memory.focused().is_none()) {
            response.request_focus();
        }
        // Arrows move in the list and Escape ends the search. Otherwise egui would leave the box with them.
        let filter = EventFilter { tab: false, horizontal_arrows: true, vertical_arrows: true, escape: true };
        ui.memory_mut(|memory| memory.set_focus_lock_filter(id, filter));
        // But that only holds from the next frame on. Until then the arrows would lead to the button in that direction.
        if !ui.input(|input| input.key_pressed(Key::Tab)) {
            ui.memory_mut(|memory| {
                if memory.focused() == Some(id) {
                    memory.move_focus(FocusDirection::None);
                }
            });
        }
        self.ask();
    }

    /// Back, forward and up, then one bar that shows the open folder and takes what to search in it.
    fn bar(&mut self, ui: &mut Ui) {
        let colors = palette(ui);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            if icon_button(ui, Icon::Back, 36.0, !self.back.is_empty(), "Back", "Alt+Left") {
                self.go_back();
            }
            if icon_button(ui, Icon::Forward, 36.0, !self.forward.is_empty(), "Forward", "Alt+Right") {
                self.go_forward();
            }
            if icon_button(ui, Icon::Up, 36.0, self.place.is_some(), "Up", "Alt+Up") {
                self.go_up();
            }
            ui.add_space(6.0);
            let with_buttons = ui.available_width() > 600.0;
            let buttons = if with_buttons { 7.0 * 38.0 + 6.0 } else { 38.0 + 6.0 };
            let (bar, _) = ui.allocate_exact_size(vec2(ui.available_width() - buttons, BAR), Sense::hover());
            ui.painter().rect_filled(bar, 10.0, colors.hover);
            self.mark(guide::Mark::Bar, bar);
            let inside = egui::UiBuilder::new()
                .max_rect(bar.shrink2(vec2(6.0, 0.0)))
                .layout(egui::Layout::left_to_right(Align::Center));
            ui.scope_builder(inside, |ui| {
                self.path(ui);
                self.search_box(ui);
            });
            ui.add_space(6.0);
            if with_buttons {
                let view =
                    if self.settings.is_grid() { (Icon::List, "Show as list") } else { (Icon::Grid, "Show as grid") };
                let split = if self.other.is_some() { "One folder" } else { "Two folders side by side" };
                let preview = if self.settings.has_preview() { "Hide the preview" } else { "Show the preview" };
                for (icon, name, key, action) in [
                    (Icon::NewFolder, "New folder", "Ctrl+Shift+N", Do::NewFolder),
                    (view.0, view.1, "Ctrl+G", Do::Grid),
                    (
                        Icon::Space,
                        if self.asked.is_space() { "Show the files" } else { "Show what takes space" },
                        "F7",
                        Do::Space,
                    ),
                    (Icon::Split, split, "F4", Do::Split),
                    (Icon::Panel, preview, "Ctrl+P", Do::Preview),
                    (Icon::More, "All actions", "Ctrl+K", Do::Open),
                ] {
                    self.mark(guide::Mark::Button(icon), button_at(ui, bar));
                    if icon_button(ui, icon, 36.0, icon == Icon::More || self.can(action), name, key) {
                        match icon {
                            Icon::More => self.finder = Some(Finder::default()),
                            _ => self.pending = Some(action),
                        }
                    }
                }
            }
            // Also in a narrow window, where new users need it most.
            self.mark(guide::Mark::Button(Icon::Help), button_at(ui, bar));
            if icon_button(ui, Icon::Help, 36.0, true, "Tour and keyboard shortcuts", "F1") {
                self.pending = Some(Do::Help);
            }
        });
    }

    /// The folders above the open one, and itself.
    fn path(&mut self, ui: &mut Ui) {
        const NEXT: f32 = 12.0;
        let colors = palette(ui);
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.spacing_mut().button_padding = vec2(7.0, 4.0);
        ui.spacing_mut().interact_size.y = 28.0;
        ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;

        let top = if self.asked.is_search() && self.place.is_none() { "Everywhere" } else { folder::TOP };
        let mut parts = vec![(top.to_owned(), None)];
        if let Some(place) = &self.place {
            let folders: Vec<_> = place.ancestors().collect();
            parts.extend(folders.into_iter().rev().map(|folder| (short_name(folder), Some(folder.to_owned()))));
        }
        if self.has_sidebar && self.place.is_some() {
            // It is there already.
            parts.remove(0);
        }
        // If there isn't enough space, the folders in the middle go. The rest of the bar is for the search.
        let width = |ui: &Ui, text: &str| {
            let text = ui.painter().layout_no_wrap(text.to_owned(), theme::strong(TEXT), Color32::PLACEHOLDER);
            text.size().x + 14.0 + NEXT
        };
        let space = ui.available_width() * 0.6;
        let mut left = space - width(ui, &parts[0].0) - width(ui, "…");
        let mut first = parts.len();
        while first > 1 && (first == parts.len() || left >= width(ui, &parts[first - 1].0)) {
            first -= 1;
            left -= width(ui, &parts[first].0);
        }
        let mut clicked = None;
        for (at, (name, folder)) in parts.iter().enumerate() {
            if at > 0 && at + 1 < first {
                continue;
            }
            let shown = if at > 0 && at < first { "…" } else { name };
            let is_last = at + 1 == parts.len();
            let text = if is_last {
                egui::RichText::new(shown).font(theme::strong(TEXT)).color(colors.ink)
            } else {
                egui::RichText::new(shown).color(colors.muted)
            };
            let button = ui
                .scope(|ui| {
                    ui.set_max_width(space * 0.7);
                    ui.add(Button::new(text).truncate())
                })
                .inner;
            if shown != name {
                button.widget_info(|| WidgetInfo::labeled(egui::Role::Button, true, name));
            }
            if let Some(folder) = folder {
                self.target(ui, button.rect, folder);
            }
            if button.has_focus() {
                draw_focus(ui, button.rect);
            }
            if button.clicked() {
                // Then there are other buttons, so the focus would be on one that nobody chose.
                button.surrender_focus();
                clicked = Some(folder.clone());
            }
            let (next, _) = ui.allocate_exact_size(vec2(NEXT, BAR), Sense::hover());
            icons::draw(ui.painter(), next.center(), 18.0, Icon::Next, colors.muted, Color32::TRANSPARENT);
        }
        if let Some(folder) = clicked {
            // With the way back down selected.
            let inside = self.place.as_deref().and_then(|place| {
                place.ancestors().find(|inside| inside.parent() == folder.as_deref()).map(Path::to_owned)
            });
            self.open(folder, inside);
        }
    }

    /// Pinned folders and drives.
    fn sidebar(&mut self, ui: &mut Ui) {
        let colors = palette(ui);
        ui.spacing_mut().item_spacing.y = 2.0;
        let here = (!self.asked.is_search()).then(|| self.place.clone());
        let is_here = |place: Option<&Path>| here.as_ref().is_some_and(|here| here.as_deref() == place);
        let mut go = None;
        let mut in_tab = None;
        let mut edit = None;
        // The last lines stay at the bottom, and the rest scrolls if the window is low.
        let lines = if self.can_set_up() { 4.0 } else { 3.0 };
        let height = ui.available_height() - lines * (SIDE_ROW + 2.0);
        ScrollArea::vertical().id_salt("places").max_height(height).auto_shrink([false, false]).show(ui, |ui| {
            if side_row(ui, Icon::Home, folder::TOP, is_here(None), "home").clicked() {
                go = Some(None);
            }
            side_title(ui, "Pinned");
            for pin in self.settings.pins() {
                let response = side_row(ui, Icon::Folder, &short_name(pin), is_here(Some(pin)), pin);
                self.target(ui, response.rect, pin);
                let response = response.on_hover_text(pin.to_string_lossy());
                if response.clicked() {
                    go = Some(Some(pin.clone()));
                } else if response.middle_clicked() {
                    in_tab = Some(pin.clone());
                }
                response.context_menu(|ui| {
                    for (name, change) in [
                        ("Move up", Edit::Up(pin.clone())),
                        ("Move down", Edit::Down(pin.clone())),
                        ("Unpin", Edit::Unpin(pin.clone())),
                    ] {
                        if ui.button(name).clicked() {
                            edit = Some(change);
                            ui.close();
                        }
                    }
                });
            }
            self.saved_searches(ui);
            side_title(ui, if cfg!(windows) { "Drives" } else { "Places" });
            for drive in self.drives.list().iter() {
                let response = side_drive(ui, drive, is_here(Some(&drive.path)));
                self.target(ui, response.rect, &drive.path);
                if response.clicked() {
                    go = Some(Some(drive.path.clone()));
                }
            }
        });
        ui.add_space(2.0);
        let is_pinned = self.place.as_deref().is_some_and(|place| self.settings.is_pinned(place));
        let (icon, name) = if is_pinned { (Icon::Minus, "Unpin this folder") } else { (Icon::Plus, "Pin this folder") };
        ui.add_enabled_ui(self.can(Do::Pin), |ui| {
            if side_row(ui, icon, name, false, "pin").on_hover_text("Ctrl+D").clicked() {
                self.pin_or_unpin();
            }
        });
        if self.can_set_up() {
            let is_running = self.setup_stage().is_some_and(|stage| stage.is_running());
            let name = if is_running { "Setting up search…" } else { "Set up search" };
            if side_row(ui, Icon::Search, name, self.is_welcome(), "set up").clicked() {
                self.pending = Some(Do::SetUp);
            }
        }
        let is_dark = ui.visuals().dark_mode;
        let (icon, name) = if is_dark { (Icon::Sun, "Light look") } else { (Icon::Moon, "Dark look") };
        if side_row(ui, icon, name, false, "look").clicked() {
            self.pending = Some(Do::Look);
        }
        if side_row(ui, Icon::Bin, BIN, false, "bin").clicked() {
            self.pending = Some(Do::Bin);
        }
        // A line between it and the files.
        let edge = ui.clip_rect();
        ui.painter().vline(edge.right() - 0.5, edge.y_range(), egui::Stroke::new(1.0, colors.line));
        if let Some(edit) = edit {
            self.settings.edit(edit);
        }
        if let Some(place) = go {
            self.open(place, None);
        } else if in_tab.is_some() {
            self.new_tab(in_tab);
        }
    }

    fn change_look(&mut self, ctx: &egui::Context) {
        let new = if ctx.theme() == egui::Theme::Dark { egui::Theme::Light } else { egui::Theme::Dark };
        let look = match new {
            // From then on it changes along with the system again.
            new if ctx.system_theme() == Some(new) => Look::System,
            egui::Theme::Light => Look::Light,
            egui::Theme::Dark => Look::Dark,
        };
        self.settings.edit(Edit::Look(look));
        use_look(ctx, look);
    }

    fn pin_or_unpin(&mut self) {
        let Some(place) = self.place.clone() else { return };
        let is_pinned = self.settings.is_pinned(&place);
        let name = short_name(&place);
        self.hint = Some(format!("{} “{name}”.", if is_pinned { "Unpinned" } else { "Pinned" }));
        self.settings.edit(if is_pinned { Edit::Unpin(place) } else { Edit::Pin(place) });
    }

    /// The line at the bottom.
    pub fn status(&self) -> String {
        self.status_for(false)
    }

    /// What is read out also tells which folder is open, but not how fast it was.
    fn status_for(&self, spoken: bool) -> String {
        if let Some(progress) = self.actions.progress() {
            return progress;
        }
        if let Some(hint) = &self.hint {
            return hint.clone();
        }
        if let Some(status) = self.twins_status() {
            return status;
        }
        if self.is_welcome()
            && let Some(stage) = self.setup_stage()
        {
            return stage.describe(self.setup_job()).into();
        }
        let is_search = self.asked.is_asked();
        // Without a search the service only matters where one is likely to start.
        let notice = self.searcher.notice().filter(|_| (is_search || self.place.is_none()) && !self.may_be_inside());
        let waiting = self.shown().is_none_or(|answer| answer.wanted != self.asked && is_search);
        let mut line = match self.shown() {
            _ if waiting && (!is_search || notice.is_none()) => match (self.asked_at.elapsed() < SLOW, is_search) {
                (true, _) => String::new(),
                (false, true) if self.asked.is_space() => "Adding up…".into(),
                (false, true) => "Searching…".into(),
                (false, false) => "Opening…".into(),
            },
            None => String::new(),
            Some(Answer { found: Found::InSpace(space), .. }) => {
                let here = self.place.as_deref().map_or(folder::TOP.into(), short_name);
                let line = space::describe(space, &self.drives.list());
                if spoken { format!("{here}: {line}") } else { line }
            }
            Some(answer) => describe(answer, spoken),
        };
        if self.selection.len() > 1 {
            line = format!("{} selected. {line}", text::count(self.selection.len() as u64));
        }
        match notice {
            Some(notice) if line.is_empty() => notice,
            Some(notice) => format!("{notice} {line}"),
            None => line,
        }
    }

    /// What an earlier run left behind, and whether to close now.
    fn old_things(&mut self, ui: &mut Ui) {
        if ui.input(|input| input.viewport().close_requested()) && self.actions.busy() && self.closing != Closing::Asked
        {
            ui.ctx().send_viewport_cmd(ViewportCommand::CancelClose);
            self.closing = Closing::Asked;
        }
        if self.closing == Closing::Asked {
            ui.horizontal(|ui| {
                ui.label("Still working on files. Close");
                let finish = ui.button("when it is done").clicked();
                let stop = ui.button("after stopping").clicked();
                if stop {
                    self.actions.stop();
                }
                if finish || stop {
                    self.closing = Closing::WhenDone;
                }
                if ui.button("Don't close").clicked() {
                    self.closing = Closing::No;
                }
            });
        }
        if self.closing == Closing::WhenDone && !self.actions.busy() {
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        }
        let Some(left) = self.left.last() else { return };
        let (total, finished, what) = (left.total, left.finished, left.what);
        let halfway = left.halfway().map(|one| (name_of(one.path), one.count, one.is_in_trash));
        ui.horizontal_wrapped(|ui| {
            let tidy = ui.button(if halfway.is_some() { "Finish replacing" } else { "Tidy up" }).clicked();
            let bring_back = halfway.as_ref().is_some_and(|(_, count, _)| {
                let text = if *count == 1 { "Bring the old one back" } else { "Bring the old ones back" };
                ui.button(text).clicked()
            });
            if (tidy || bring_back)
                && let Some(left) = self.left.pop()
            {
                self.problems = if tidy { left.tidy() } else { left.bring_back() };
                let result = if self.problems.is_empty() { "Tidied up." } else { "Something is left:" };
                self.hint = Some(result.into());
                self.refresh();
            }
            let halfway = halfway.map(|(name, count, is_in_trash)| match (count, is_in_trash) {
                (_, true) => format!(
                    " “{name}” was being replaced: the old one is in the {TRASH}, and the new one is complete."
                ),
                (1, _) => format!(
                    " “{name}” was being replaced, and the old one is still there. Finishing deletes it permanently."
                ),
                _ => format!(
                    " {count} files were being replaced, such as “{name}”, and the old ones are still there. Finishing \
                     deletes them permanently."
                ),
            });
            let text = match what {
                What::Pack => "The app ended early while making an archive. The originals are untouched. Tidying up removes \
                               the unfinished archive."
                    .into(),
                What::Extract => "The app ended early while extracting an archive. The archive is untouched. Tidying up \
                                  removes the unfinished folder."
                    .into(),
                What::Copy => format!(
                    "The app ended early while copying. {finished} of {total} files were copied and stay. Unfinished files \
                     may be left."
                ),
                What::Move => format!(
                    "The app ended early while moving. {finished} of {total} arrived. Each file is complete in its old \
                     place, its new place, or both. Unfinished copies may be left."
                ),
                What::Trash => format!(
                    "The app ended early while moving files to the {TRASH}. {finished} of {total} are gone from their \
                     place. The rest is untouched, but temporary names may be left."
                ),
            };
            ui.label(text + &halfway.unwrap_or_default());
        });
    }

    /// Why some things weren't done.
    fn show_problems(&mut self, ui: &mut Ui) {
        if self.problems.is_empty() {
            return;
        }
        let id = Id::unique("problems");
        let has_focus = ui.memory(|memory| memory.has_focus(id));
        let area = ScrollArea::vertical().id_salt("problems").max_height(110.0).auto_shrink([false, true]);
        let area = area.animated(false).show(ui, |ui| {
            if has_focus {
                let mut lines = 0.0;
                for (key, step) in
                    [(Key::ArrowDown, 1.0), (Key::ArrowUp, -1.0), (Key::PageDown, 5.0), (Key::PageUp, -5.0)]
                {
                    lines += step * ui.input_mut(|input| input.count_and_consume_key(Modifiers::NONE, key)) as f32;
                }
                ui.scroll_with_delta(vec2(0.0, -lines * 18.0));
            }
            for problem in self.problems.iter().take(1000) {
                ui.label(problem);
            }
        });
        // So that Tab gets there and the arrow keys scroll.
        let response = ui.interact(area.inner_rect, id, Sense::focusable_noninteractive());
        response.widget_info(|| WidgetInfo::labeled(egui::Role::Group, true, "What didn't work"));
        if response.has_focus() {
            draw_focus(ui, area.inner_rect);
            let filter = EventFilter { vertical_arrows: true, ..EventFilter::default() };
            ui.memory_mut(|memory| memory.set_focus_lock_filter(id, filter));
        }
        if ui.small_button("Close this list").clicked() {
            self.problems.clear();
        }
    }

    /// The status with the button for undo.
    fn status_line(&mut self, ui: &mut Ui) {
        let next = self.actions.next_undo();
        ui.horizontal(|ui| {
            if let Some(next) = next {
                let button = ui.add_enabled(
                    !self.actions.busy(),
                    Button::new(egui::RichText::new("Undo").color(palette(ui).accent)),
                );
                let text = format!("{next} (Ctrl+Z while the search box is empty)");
                button.widget_info(|| {
                    WidgetInfo::labeled(egui::Role::Button, !self.actions.busy(), format!("Undo: {next}"))
                });
                if button.on_hover_text(text).clicked() {
                    self.undo(ui.ctx());
                }
            }
            if self.actions.progress().is_some() && self.closing != Closing::Asked && ui.small_button("Stop").clicked()
            {
                self.actions.stop();
            }
            let hints = if self.selection.one().is_some() && ui.available_width() > 640.0 { 260.0 } else { 0.0 };
            let text = egui::RichText::new(self.status()).color(palette(ui).muted);
            let status = ui.scope(|ui| {
                ui.set_max_width(ui.available_width() - hints);
                ui.add(egui::Label::new(text).truncate())
            });
            let status = status.inner;
            let is_working = self.actions.progress().is_some();
            let spoken = self.status_for(true);
            ui.ctx().accesskit_node_builder(status.id, |node| {
                node.set_value(spoken);
                // The numbers of a long action would never end.
                node.set_live(if is_working { Live::Off } else { Live::Polite });
            });
            if hints > 0.0 {
                key_hints(ui, self.may_be_inside());
            }
        });
    }

    /// What needs attention, and the box for a new name.
    fn messages(&mut self, ui: &mut Ui) {
        self.old_things(ui);
        self.about_updates(ui);
        self.show_problems(ui);
        let Some(mut naming) = self.naming.take() else { return };
        let keep = match naming.show(ui, self.actions.busy()) {
            Choice::None => true,
            Choice::Rename if naming.is_folder => {
                self.actions.make_folder(naming.path.clone(), naming.text.clone(), ui.ctx());
                true
            }
            Choice::Rename => self.actions.rename(&mut naming, ui.ctx()),
            Choice::Cancel => false,
        };
        if keep {
            self.naming = Some(naming);
        } else {
            ui.memory_mut(|memory| memory.surrender_focus(rename::box_id()));
        }
    }

    /// The box for a new name, if it is open: its text, and why the last one didn't work.
    pub fn naming(&self) -> Option<(&str, Option<&str>)> {
        self.naming.as_ref().map(|naming| (&naming.text[..], naming.problem.as_deref()))
    }

    /// Puts new answers into the list.
    fn receive(&mut self) {
        while let Some(outcome) = self.actions.outcome() {
            self.finish(outcome);
        }
        while let Ok(Opened { before, after, file }) = self.opened.1.try_recv() {
            if let Some(file) = file {
                let now = folder::seconds(std::time::SystemTime::now());
                self.settings.edit(Edit::Opened(file, now));
            }
            if self.hint.as_deref().unwrap_or_default() == before {
                self.hint = after;
            }
        }
        self.receive_folder();
        self.with_other(Self::receive_folder);
        self.receive_results();
    }

    fn receive_folder(&mut self) {
        let folder = if self.folder.is_none() { self.browser.answer_within(MOMENT) } else { self.browser.answer() };
        if let Some(mut folder) = folder {
            self.add_recent(&mut folder);
            let is_shown = !self.asked.is_asked();
            let old = self.folder.replace(folder);
            self.look_inside(old.as_ref());
            if is_shown {
                self.keep_selection(old);
            }
        }
    }

    /// Home also has the files that were opened last. Nothing is read for that, because a drive could be gone.
    fn add_recent(&self, answer: &mut Answer) {
        let Found::InFolder(None, entries) = &mut answer.found else { return };
        let entries = Arc::make_mut(entries);
        entries.extend(self.settings.recent().iter().map(|(path, time)| folder::Entry {
            name: path.file_name().unwrap_or(path.as_os_str()).to_owned(),
            path: Some(path.clone()),
            size: 0,
            inside: None,
            modified: Some(*time),
            is_dir: false,
            hidden: false,
        }));
        answer.rows = entries.len();
        answer.total = entries.len() as u64;
    }

    fn receive_results(&mut self) {
        if let Some(mut answer) = self.searcher.answer()
            && self.asked.is_asked()
            && answer.wanted.is_space() == self.asked.is_space()
            && answer.wanted.place == self.place
        {
            let old = self.answer.take();
            match &old {
                // The rest of the same results, or newer ones. How long the first took is what matters.
                Some(old) if old.wanted == answer.wanted => answer.time = old.time,
                Some(old) if (Wanted { order: answer.wanted.order, ..old.wanted.clone() }) == answer.wanted => {}
                _ => {
                    self.selection.clear();
                    self.scroll_to.get_or_insert(0.0);
                }
            }
            self.answer = Some(answer);
            self.keep_selection(old);
        }
        if self.open_best && self.answer.as_ref().is_some_and(|answer| answer.wanted == self.asked) {
            self.open_best = false;
            // A folder opens at once. A file could be a program, and nobody has seen yet which one is the best.
            let best = self.shown().filter(|answer| !answer.found.is_empty());
            match best.map(|answer| (answer.found.row(0).is_dir, answer.found.path(0))) {
                Some((true, folder)) => self.open(Some(folder), None),
                Some((false, _)) => {
                    self.selection.only(0);
                    self.hint = Some("Press Enter again to open this file.".into());
                }
                None => {}
            }
        }
    }

    /// Selects the same thing as in the old list, or what was waited for.
    fn keep_selection(&mut self, old: Option<Answer>) {
        let before = std::mem::take(&mut self.selection);
        let is_first = self.is_resorted && self.covered().is_some_and(|answer| answer.wanted == self.asked);
        let Some(found) = self.covered().map(|answer| &answer.found) else { return };
        if !self.seek_all.is_empty() {
            let all = Selection::new((0..found.len()).filter(|row| self.seek_all.contains(&found.path(*row))), None);
            // The service can be a moment behind.
            if !all.is_empty() {
                self.seek_all.clear();
                self.selection = all;
                return;
            }
        }
        let sought = self.seek.as_ref().and_then(|seek| found.row_of(&seek.path));
        self.selection = match (sought, old) {
            (Some(row), _) => Selection::new([row], Some(row)),
            (None, Some(old)) => follow(&before, &old.found, found),
            (None, None) => Selection::default(),
        };
        if is_first {
            self.is_resorted = false;
            if sought.is_none() {
                self.scroll_to = Some(0.0);
            }
        }
        if sought.is_some()
            && let Some(Seek { reveal: true, .. }) = self.seek.take()
        {
            self.reveal = Some(Some(Align::Center));
        }
    }

    fn list(&mut self, ui: &mut Ui) {
        let Some(answer) = self.shown() else { return };
        let in_space = matches!(answer.found, Found::InSpace(_));
        let in_folder = in_space || matches!(answer.found, Found::InFolder(..));
        let columns = Columns::new(ui.max_rect(), !in_folder);
        let (header, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
        if let Some(column) = columns.folder {
            line(ui, header, column, "Folder".into(), palette(ui).muted, false);
        }
        let order = self.asked.order;
        let mut sorted = None;
        let is_top = answer.found.is_top();
        // The files in Home come after the drives, under their own heading.
        let recent = match &answer.found {
            Found::InFolder(None, entries) => entries.iter().position(|entry| !entry.is_dir),
            _ => None,
        };
        let is_grid = self.settings.is_grid() && !is_top && !in_space;
        if in_space {
            let muted = palette(ui).muted;
            line(ui, header, columns.date, "Share".into(), muted, false);
            line(ui, header, columns.size, "Space".into(), muted, true);
        }
        if is_top || in_space {
            line(
                ui,
                header,
                columns.name,
                if !is_top {
                    "Name"
                } else if cfg!(windows) {
                    "Drives"
                } else {
                    "Places"
                }
                .into(),
                palette(ui).muted,
                false,
            );
        }
        for (at, (key, by, title)) in SORT_KEYS.into_iter().enumerate().filter(|_| !is_top && !in_space) {
            let column = [columns.name, columns.date, columns.size][at];
            let tip = format!("Sort by {} (Ctrl+{})", title.to_lowercase(), key.name());
            if draw_title(ui, header, column, title, by, order).on_hover_text(tip).clicked() {
                sorted = Some(by);
            }
        }

        ui.spacing_mut().item_spacing.y = 0.0;
        // An animation would go on to its old goal after the list was sorted another way.
        let mut area = ScrollArea::vertical().auto_shrink(false).animated(false);
        // Each list keeps its own place.
        area = area.id_salt((&answer.wanted.place, &answer.wanted.text, is_grid, in_space));
        let rows = answer.rows;
        if let Some(row) = self.scroll_to.take() {
            area = area.vertical_scroll_offset(row * ROW);
        }
        let (selection, reveal) = (&self.selection, self.reveal.take());
        let Some(answer) = self.shown() else { return };
        let several = ui.input(|input| input.modifiers.shift || input.modifiers.command);
        let drives = self.drives.list();
        let look = RowLook { columns, now: now(), drives: &drives };
        let (mut clicked, mut opened) = (None, None);
        let (mut menu_at, mut in_tab, mut pending) = (None, None, None);
        let (mut dragged, mut is_beside) = (None, false);
        let mut across = 1;
        let mut current = None;
        let mut page = 1;
        let output = area.show_viewport(ui, |ui, view| {
            // One less, so that there is something to go on from.
            let id = ui.unique_id();
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_role(egui::Role::ListBox);
                node.set_label(if in_folder { "Files" } else { "Results" });
                node.set_multiselectable();
                node.set_size_of_set(rows);
            });
            across = if is_grid { tiles::across(ui.available_width()) } else { 1 };
            let height = if is_grid { tiles::TILE_HEIGHT } else { ROW };
            page = ((view.height() / height) as usize).saturating_sub(1).max(1);
            ui.set_height(rows.div_ceil(across) as f32 * height + if recent.is_some() { HEADING } else { 0.0 });
            // Next to the files is the folder itself.
            if let Some(place) = answer.wanted.place.as_deref().filter(|_| in_folder) {
                self.target(ui, ui.clip_rect(), place);
            }
            let beside = ui.interact(ui.clip_rect(), ui.scope_id().with("beside"), Sense::CLICK);
            // The menu there is about the open folder.
            is_beside = beside.clicked() && !several || beside.secondary_clicked();
            if !self.is_quiet {
                beside.context_menu(|ui| pending = self.menu(ui, false));
            }
            let by = self.edge_scroll(ui, ui.clip_rect());
            if by != 0.0 {
                ui.scroll_with_delta(vec2(0.0, by));
            }
            let top = ui.max_rect().min;
            let width = ui.available_width() / across as f32;
            let row_at = |row: usize| {
                let above = if recent.is_some_and(|recent| row >= recent) { HEADING } else { 0.0 };
                let corner = vec2((row % across) as f32 * width, (row / across) as f32 * height + above);
                Rect::from_min_size(top + corner, vec2(width, height))
            };
            if let Some(recent) = recent {
                let first = row_at(recent);
                let place = Rect::from_min_max(first.min - vec2(0.0, 34.0), first.right_top());
                line(ui, place, look.columns.name, "Recently opened".into(), palette(ui).muted, false);
            }
            if let (Some(row), Some(align)) = (selection.at(), reveal) {
                ui.scroll_to_rect(row_at(row), align);
            }
            // The heading takes less space than two rows.
            let extra = if recent.is_some() { 2 } else { 0 };
            let first = ((view.min.y / height).floor().max(0.0) as usize).saturating_sub(extra) * across;
            let last = ((view.max.y / height).ceil().max(0.0) as usize * across).min(answer.found.len());
            for row in first..last {
                let response = if is_grid {
                    self.draw_tile(ui, row_at(row), &look, answer, row)
                } else {
                    draw_row(ui, row_at(row), &look, answer, row, selection)
                };
                if answer.found.row(row).is_dir {
                    self.target(ui, response.rect, &answer.found.path(row));
                }
                if response.drag_started_by(PointerButton::Primary) {
                    dragged = Some(row);
                }
                ui.ctx().accesskit_node_builder(response.id, |node| {
                    node.clear_toggled();
                    node.set_selected(selection.contains(row));
                    node.set_position_in_set(row + 1);
                    node.set_size_of_set(rows);
                });
                if selection.at() == Some(row) {
                    current = Some(response.id);
                }
                // If the list changed between the clicks, something else is here now.
                if response.double_clicked() && !several && selection.one() == Some(row) {
                    opened = Some(row);
                } else if response.clicked() {
                    clicked = Some(row);
                } else if response.secondary_clicked() {
                    menu_at = Some(row);
                } else if response.middle_clicked() {
                    in_tab = answer.found.row(row).is_dir.then(|| answer.found.path(row));
                }
                // On the first frame the menu would be about what was selected before.
                if menu_at.is_none() || selection.contains(row) {
                    response.context_menu(|ui| pending = self.menu(ui, true));
                }
            }
        });
        // The focus stays in the search box, so a screen reader has to be told which row the keys have reached.
        if !self.is_typing
            && !self.is_quiet
            && let Some(row) = current
        {
            ui.ctx().accesskit_node_builder(search_id(), |node| node.set_active_descendant(row.accesskit_id()));
        }
        self.scroll = output.state.clamped_offset().y;
        (self.page, self.across) = (page, across);
        if pending.is_some() {
            self.pending = pending;
        }
        if let Some(row) = menu_at.filter(|row| !self.selection.contains(*row)) {
            self.selection.only(row);
            self.seek = None;
            ui.ctx().request_repaint();
        }
        if in_tab.is_some() {
            self.new_tab(in_tab);
            return;
        }
        if let Some(row) = dragged {
            if !self.selection.contains(row) {
                self.selection.only(row);
            }
            self.seek = None;
            self.start_carry(ui);
            ui.ctx().request_repaint();
        }
        if is_beside {
            self.leave_text(ui.ctx());
            self.selection.clear();
            self.seek = None;
        }
        if let Some(by) = sorted {
            self.leave_text(ui.ctx());
            self.sort_by(by);
            ui.ctx().request_repaint();
            return;
        }
        if let Some(row) = clicked {
            self.is_typing = false;
            self.leave_text(ui.ctx());
            self.naming = None;
            match ui.input(|input| (input.modifiers.shift, input.modifiers.command)) {
                (true, keep) => self.selection.extend(row, keep),
                (false, true) => self.selection.toggle(row),
                (false, false) => self.selection.only(row),
            }
            self.seek = None;
            self.hint = None;
        }
        if let Some(row) = opened {
            self.open_row(row, ui.ctx());
            // Shows the new folder right away.
            ui.ctx().request_repaint();
        }
    }

    /// Draws everything.
    pub fn show(&mut self, ui: &mut Ui) {
        self.desk.borrow_mut().targets.clear();
        self.marks.clear();
        let in_front = ui.input(|input| input.focused);
        self.searcher.set_in_front(in_front);
        self.browser.set_in_front(in_front);
        self.with_other(|window| window.browser.set_in_front(in_front));
        self.drives.set_in_front(in_front);
        self.take_call(ui.ctx());
        self.follow_updates(ui.ctx());
        self.follow_setup();
        self.follow_twins();
        let colors = palette(ui);
        self.has_sidebar = ui.available_width() >= WITH_SIDEBAR;
        if self.has_sidebar {
            let frame = egui::Frame::new().fill(colors.side).inner_margin(egui::Margin::symmetric(10, 12));
            let panel = egui::Panel::left("places").resizable(false).show_separator_line(false).exact_size(232.0);
            let panel = panel.frame(frame).show(ui, |ui| self.sidebar(ui));
            self.mark(guide::Mark::Side, panel.response.rect);
        }
        let around = |top, bottom| {
            let margin = egui::Margin { left: 14, right: 14, top, bottom };
            egui::Frame::new().fill(colors.back).inner_margin(margin)
        };
        if ui.ctx().content_rect().width() >= WITH_PREVIEW
            && self.settings.has_preview()
            && (self.has_twins_open() || !self.is_welcome())
        {
            let frame = egui::Frame::new().fill(colors.back).inner_margin(egui::Margin::symmetric(14, 14));
            let panel =
                egui::Panel::right("preview").resizable(false).show_separator_line(false).exact_size(tiles::PANEL);
            let panel = panel.frame(frame).show(ui, |ui| self.panel(ui));
            self.mark(guide::Mark::Preview, panel.response.rect);
        }
        egui::Panel::top("search").show_separator_line(false).frame(around(10, 4)).show(ui, |ui| {
            self.tab_row(ui);
            self.bar(ui);
            // Only now, because opening a folder often has its answer at once.
            self.receive();
            // For the text that tells that something is slow.
            if self.shown().is_none_or(|answer| answer.wanted != self.asked)
                && let Some(left) = SLOW.checked_sub(self.asked_at.elapsed())
            {
                ui.ctx().request_repaint_after(left);
            }
            let top = ui.cursor().top();
            if !self.has_twins_open() {
                self.filters(ui);
            }
            let bottom = ui.cursor().top();
            if bottom > top {
                self.mark(guide::Mark::Filters, Rect::from_x_y_ranges(ui.max_rect().x_range(), top..=bottom));
            }
            // At the same time as those of keys, before the box for a new name takes the focus.
            if let Some(action) = self.pending.take() {
                let ctx = ui.ctx().clone();
                self.run(action, &ctx);
            }
            self.messages(ui);
        });
        let bottom = egui::Panel::bottom("status").show_separator_line(false).resizable(false);
        bottom.frame(around(4, 6)).show(ui, |ui| self.status_line(ui));
        egui::CentralPanel::default().frame(around(0, 0)).show(ui, |ui| {
            self.mark(guide::Mark::List, ui.max_rect());
            if self.has_twins_open() {
                self.draw_twins(ui);
            } else if self.is_welcome() {
                self.welcome(ui);
            } else if !self.search_is_missing(ui) {
                self.sides(ui);
            }
        });
        let ctx = ui.ctx().clone();
        self.show_finder(&ctx);
        self.ask_about_names(&ctx);
        self.ask_to_delete(&ctx);
        self.ask_about_archives(&ctx);
        self.ask_to_pack(&ctx);
        self.ask_for_names(&ctx);
        self.follow_shortcut(&ctx);
        self.show_saving(&ctx);
        self.show_guide(&ctx);
        self.carry_on(ui);
        if self.pending.is_some() {
            ctx.request_repaint();
        }
        self.pictures.get_mut().end_frame(&ctx);
    }
}

/// With Ctrl. In the order of the columns.
const SORT_KEYS: [(Key, By, &str); 3] =
    [(Key::Num1, By::Name, "Name"), (Key::Num3, By::Modified, "Modified"), (Key::Num2, By::Size, "Size")];

fn search_id() -> Id {
    Id::unique("search box")
}

/// Takes these events, so that nobody else sees them.
fn take_event(ui: &mut Ui, is_it: impl Fn(&egui::Event) -> bool) -> bool {
    ui.input_mut(|input| {
        let before = input.events.len();
        input.events.retain(|event| !is_it(event));
        input.events.len() < before
    })
}

pub fn is_new_press(event: &egui::Event, wanted: Key) -> bool {
    matches!(event, egui::Event::Key { key, pressed: true, repeat: false, .. } if *key == wanted)
}

/// The rows with the same things in another list.
fn follow(before: &Selection, old: &Found, new: &Found) -> Selection {
    let at = before.at().and_then(|row| new.row_of(&old.path(row)));
    if before.len() <= 1 {
        return Selection::new(before.one().and(at), at);
    }
    if let (Found::InFolder(from, old), Found::InFolder(to, new)) = (old, new) {
        // Much faster than making every path.
        let names: HashSet<_> = before.rows().filter(|_| from == to).map(|row| &old[row].name).collect();
        return Selection::new((0..new.len()).filter(|row| names.contains(&new[*row].name)), at);
    }
    let paths: HashSet<_> = before.rows().map(|row| old.path(row)).collect();
    Selection::new((0..new.len()).filter(|row| paths.contains(&new.path(*row))), at)
}

fn describe(answer: &Answer, spoken: bool) -> String {
    let place = match &answer.found {
        Found::InFolder(Some(place), _) if spoken => format!("{}: ", name_of(place)),
        Found::InFolder(None, _) if spoken => folder::TOP.into(),
        _ => String::new(),
    };
    if let Some(error) = &answer.error {
        return place + error;
    }
    if let Found::InFolder(open, entries) = &answer.found {
        let folders = entries.iter().filter(|entry| entry.is_dir).count() as u64;
        let many = |count: u64, what| format!("{} {what}{}", text::count(count), if count == 1 { "" } else { "s" });
        let text = match (open, folders, entries.len() as u64 - folders) {
            // The names of the drives say enough.
            (None, ..) => String::new(),
            (_, 0, 0) => "This folder is empty".into(),
            (_, folders, 0) => many(folders, "folder"),
            (_, 0, files) => many(files, "file"),
            (_, folders, files) => format!("{}, {}", many(folders, "folder"), many(files, "file")),
        };
        return place + &text;
    }
    if answer.total == 0 {
        return "Nothing found".into();
    }
    let listed = answer.rows as u64;
    let first = if listed < answer.total {
        format!(
            ", showing the {} {}",
            if answer.wanted.order.by == By::Best { "best" } else { "first" },
            text::count(listed)
        )
    } else {
        String::new()
    };
    let time = answer.time.as_secs_f64() * 1e3;
    if spoken {
        return format!("{} found{first}", text::count(answer.total));
    }
    format!("{} found in {time:.1} ms{first}", text::count(answer.total))
}

/// Where each column begins and ends.
struct Columns {
    name: (f32, f32),
    /// Only for search results.
    folder: Option<(f32, f32)>,
    size: (f32, f32),
    date: (f32, f32),
}

impl Columns {
    fn new(space: Rect, with_folder: bool) -> Self {
        let (left, right) = (space.left() + GAP, space.right() - GAP);
        let size = (right - 70.0, right);
        let date = (size.0 - GAP - 120.0, size.0 - GAP);
        let middle = left + (date.0 - left) * 0.5;
        let folder = with_folder.then_some((middle, date.0 - GAP));
        Self { name: (left, if with_folder { middle } else { date.0 } - GAP), folder, size, date }
    }
}

/// `C:` for the drive, and otherwise the name of the folder.
fn short_name(folder: &Path) -> String {
    let name = folder.file_name().unwrap_or(folder.as_os_str()).to_string_lossy();
    name.strip_suffix('\\').unwrap_or(&name).to_owned()
}

/// Also for the frame around the window, which Windows draws.
fn use_look(ctx: &egui::Context, look: Look) {
    let (preference, frame) = match look {
        Look::System => (egui::ThemePreference::System, egui::SystemTheme::SystemDefault),
        Look::Light => (egui::ThemePreference::Light, egui::SystemTheme::Light),
        Look::Dark => (egui::ThemePreference::Dark, egui::SystemTheme::Dark),
    };
    ctx.set_theme(preference);
    ctx.send_viewport_cmd(ViewportCommand::SetTheme(frame));
}

/// Where the next one at the top goes.
fn button_at(ui: &Ui, bar: Rect) -> Rect {
    Rect::from_center_size(pos2(ui.cursor().left() + 18.0, bar.center().y), vec2(36.0, 36.0))
}

/// Whether it was clicked.
fn icon_button(ui: &mut Ui, icon: Icon, size: f32, enabled: bool, name: &str, key: &str) -> bool {
    let colors = palette(ui);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (place, response) = ui.allocate_exact_size(vec2(size, size), sense);
    response.widget_info(|| WidgetInfo::labeled(egui::Role::Button, enabled, name));
    if enabled && response.hovered() {
        ui.painter().rect_filled(place, 8.0, colors.selected);
    }
    if response.has_focus() {
        draw_focus(ui, place);
    }
    let color = if enabled { colors.ink } else { colors.muted.gamma_multiply(0.45) };
    icons::draw(ui.painter(), place.center(), 20.0, icon, color, Color32::TRANSPARENT);
    let response = response.on_hover_text(format!("{name} ({key})"));
    if response.clicked() {
        // The keys go back to the search box.
        response.surrender_focus();
    }
    response.clicked()
}

/// What the keys do with the selected thing.
fn key_hints(ui: &mut Ui, is_inside: bool) {
    let colors = palette(ui);
    let mut job = LayoutJob::default();
    let last = if is_inside { ("Ctrl+C", "copy out") } else { ("Del", "delete") };
    let keys = [("Enter", "open"), ("F2", "rename"), last];
    // Nothing in an archive can be renamed.
    let keys = keys.into_iter().filter(|(key, _)| !is_inside || *key != "F2");
    for (at, (key, what)) in keys.enumerate() {
        let format = |color| egui::TextFormat { font_id: FontId::proportional(12.5), color, ..Default::default() };
        job.append(key, if at > 0 { 16.0 } else { 0.0 }, format(colors.ink));
        job.append(what, 5.0, format(colors.muted));
    }
    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| ui.label(job));
}

fn side_title(ui: &mut Ui, text: &str) {
    ui.add_space(14.0);
    ui.horizontal(|ui| {
        ui.add_space(10.0);
        ui.label(egui::RichText::new(text).size(12.0).color(palette(ui).muted));
    });
}

/// One line in the side bar.
fn side_row(ui: &mut Ui, icon: Icon, name: &str, is_here: bool, id: impl std::hash::Hash) -> egui::Response {
    let place = side_place(ui, SIDE_ROW);
    let response = side_button(ui, place, name, is_here, id);
    let colors = palette(ui);
    let (at, left) = icons::beside(place, place.left() + 9.0);
    let color = if icon == Icon::Folder { colors.accent } else { colors.muted };
    let ink = if ui.is_enabled() { colors.ink } else { colors.muted };
    icons::draw(ui.painter(), at, 19.0, icon, color, colors.soft);
    line(ui, place, (left, place.right() - 8.0), name.into(), ink, false);
    response
}

fn side_drive(ui: &mut Ui, drive: &Drive, is_here: bool) -> egui::Response {
    let colors = palette(ui);
    let place = side_place(ui, if drive.space.is_some() { 46.0 } else { SIDE_ROW });
    let free = drive.space.map(|(free, _)| format!("{} free", text::size(free)));
    let spoken = [Some(drive.name.clone()), free.clone()].into_iter().flatten().collect::<Vec<_>>().join(", ");
    let response = side_button(ui, place, &spoken, is_here, &drive.path);
    let (left, right) = (place.left() + 10.0, place.right() - 10.0);
    let (Some((free_bytes, all)), Some(free)) = (drive.space, free) else {
        line(ui, place, (left, right), drive.name.clone(), colors.ink, false);
        return response;
    };
    let words = Rect::from_x_y_ranges(place.x_range(), place.top() + 6.0..=place.top() + 28.0);
    let free = ui.painter().layout_no_wrap(free, FontId::proportional(12.0), colors.muted);
    let width = free.size().x;
    ui.painter().galley(pos2(right - width, words.center().y - free.size().y / 2.0), free, colors.muted);
    line(ui, words, (left, right - width - 8.0), drive.name.clone(), colors.ink, false);
    let track = Rect::from_x_y_ranges(left..=right, place.bottom() - 13.0..=place.bottom() - 9.0);
    ui.painter().rect_filled(track, 2.0, if is_here { colors.soft } else { colors.line });
    let used = 1.0 - (free_bytes as f64 / all as f64) as f32;
    // Red only when it matters.
    let color = if used > 0.95 { colors.red } else { colors.accent };
    let used = Rect::from_min_size(track.min, vec2((track.width() * used).max(4.0), track.height()));
    ui.painter().rect_filled(used, 2.0, color);
    response
}

fn side_place(ui: &mut Ui, height: f32) -> Rect {
    ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover()).0
}

fn side_button(ui: &Ui, place: Rect, spoken: &str, is_here: bool, id: impl std::hash::Hash) -> egui::Response {
    let sense = if ui.is_enabled() { Sense::click() } else { Sense::hover() };
    let response = ui.interact(place, Id::unique(("side bar", egui::util::hash(id))), sense);
    response.widget_info(|| WidgetInfo::selected(egui::Role::Button, ui.is_enabled(), is_here, spoken));
    let colors = palette(ui);
    if is_here {
        ui.painter().rect_filled(place, 8.0, colors.selected);
    } else if response.hovered() && ui.is_enabled() {
        ui.painter().rect_filled(place, 8.0, colors.line);
    }
    if response.has_focus() {
        draw_focus(ui, place);
    }
    if response.clicked() {
        response.surrender_focus();
    }
    response
}

/// Where the words of a search are in a name. Words with a colon are filters.
fn marks(name: &str, search: &str) -> Vec<std::ops::Range<usize>> {
    let letters: Vec<_> = name.char_indices().map(|(at, letter)| (at, fold_char(letter))).collect();
    let end = |at: usize| letters.get(at).map_or(name.len(), |(at, _)| *at);
    let mut found: Vec<std::ops::Range<usize>> = Vec::new();
    for word in search.split_whitespace().filter(|word| !word.contains(':')) {
        let word: Vec<_> = word.trim_matches('"').chars().map(fold_char).collect();
        if word.is_empty() {
            continue;
        }
        let is_at = |at: &usize| letters[*at..].iter().map(|(_, letter)| letter).take(word.len()).eq(&word);
        if let Some(at) = (0..letters.len()).find(is_at) {
            found.push(end(at)..end(at + word.len()));
        }
    }
    found.sort_by_key(|part| part.start);
    // Words can overlap, and each letter is drawn once.
    let mut last = 0;
    found.retain_mut(|part| {
        part.start = part.start.max(last);
        last = last.max(part.end);
        part.start < part.end
    });
    found
}

/// The name of a file, with what was searched for standing out.
fn name_line(ui: &Ui, row: Rect, (left, right): (f32, f32), name: &str, color: Color32, search: &str) {
    let marks = marks(name, search);
    if marks.is_empty() {
        return line(ui, row, (left, right), name.to_owned(), color, false);
    }
    let format = |font, color| egui::TextFormat { font_id: font, color, ..Default::default() };
    let (plain, marked) = (format(FontId::proportional(TEXT), color), format(theme::strong(TEXT), palette(ui).accent));
    let mut job = LayoutJob::default();
    let mut at = 0;
    for part in marks {
        job.append(&name[at..part.start], 0.0, plain.clone());
        job.append(&name[part.clone()], 0.0, marked.clone());
        at = part.end;
    }
    job.append(&name[at..], 0.0, plain);
    // Names on Linux can have line ends.
    job.break_on_newline = false;
    job.wrap = TextWrapping::truncate_at_width((right - left).max(0.0));
    let text = ui.painter().layout_job(job);
    ui.painter().galley(pos2(left, row.center().y - text.size().y / 2.0), text, color);
}

fn draw_focus(ui: &Ui, place: Rect) {
    let stroke = egui::Stroke::new(2.0, palette(ui).accent);
    ui.painter().rect_stroke(place, 7.0, stroke, egui::StrokeKind::Inside);
}

/// The top of a column. A click sorts by it.
fn draw_title(ui: &Ui, header: Rect, (left, right): (f32, f32), title: &str, by: By, order: Order) -> egui::Response {
    const ARROW: f32 = 14.0;
    let place = Rect::from_x_y_ranges(left - GAP / 2.0..=right + GAP / 2.0, header.y_range());
    let response = ui.interact(place, ui.scope_id().with(title), Sense::click());
    let now = (order.by == by).then_some(order.is_down);
    response.widget_info(|| {
        let how = match now {
            Some(true) => ", sorted down",
            Some(false) => ", sorted up",
            None => "",
        };
        WidgetInfo::labeled(egui::Role::Button, true, format!("Sort by {}{how}", title.to_lowercase()))
    });
    let visuals = ui.visuals();
    if response.hovered() {
        ui.painter().rect_filled(place, 8.0, visuals.faint_bg_color);
    }
    if response.has_focus() {
        draw_focus(ui, place);
    }
    let color = if now.is_some() { palette(ui).ink } else { palette(ui).muted };
    // The numbers are on the right, so the arrow goes to the left of the title there.
    let is_right = by == By::Size;
    line(ui, header, (left, right), title.into(), color, is_right);
    if let Some(is_down) = now {
        let width = ui.painter().layout_no_wrap(title.into(), FontId::proportional(TEXT), color).size().x;
        let x = if is_right { right - width - ARROW } else { left + width + ARROW };
        let (at, tip) = (pos2(x, header.center().y), if is_down { 3.0 } else { -3.0 });
        let corners = vec![at + vec2(-4.0, -tip), at + vec2(4.0, -tip), at + vec2(0.0, tip)];
        ui.painter().add(egui::Shape::convex_polygon(corners, color, egui::Stroke::NONE));
    }
    response
}

/// One line of text, cut off with "…" where the column ends.
pub(crate) fn line(ui: &Ui, row: Rect, (left, right): (f32, f32), text: String, color: Color32, to_the_right: bool) {
    let mut job = LayoutJob::simple_singleline(text, FontId::proportional(TEXT), color);
    job.wrap = TextWrapping::truncate_at_width((right - left).max(0.0));
    let text = ui.painter().layout_job(job);
    let x = if to_the_right { right - text.size().x } else { left };
    let place = Align2::LEFT_CENTER.anchor_size(pos2(x, row.center().y), text.size());
    ui.painter().galley(place.min, text, color);
}

/// Leaves out the middle of a path that is too wide, because its end says most.
fn shorten(ui: &Ui, path: String, width: f32) -> String {
    let full = ui.painter().layout_no_wrap(path.clone(), FontId::proportional(TEXT), Color32::PLACEHOLDER).size().x;
    if full <= width {
        return path;
    }
    // Letters differ in width, so this is a guess. Whatever is still too wide gets cut off at the end.
    let keep = (path.chars().count() as f32 * width / full * 0.95) as usize;
    let drive = path.split_inclusive('\\').next().unwrap_or_default();
    let skip = path.chars().count().saturating_sub(keep.saturating_sub(drive.chars().count() + 2));
    let rest: String = path.chars().skip(skip).collect();
    match rest.split_once('\\') {
        Some((_, rest)) if !rest.is_empty() => format!("{drive}…\\{rest}"),
        // The last folder alone is too wide.
        _ => format!("{drive}…\\{}", path.rsplit('\\').next().unwrap_or_default()),
    }
}

/// What all rows have in common.
struct RowLook<'a> {
    columns: Columns,
    /// On the clock on the wall, in seconds since 1970.
    now: i64,
    /// For their names and free space, in the list of drives.
    drives: &'a [Drive],
}

fn now() -> i64 {
    process::local_time(folder::seconds(std::time::SystemTime::now()))
}

/// What a row says.
struct About {
    name: String,
    folder: String,
    /// Empty if it isn't known. For drives, how much is free.
    size: String,
    /// On the clock on the wall. In Home, when it was opened.
    modified: Option<i64>,
    is_dir: bool,
    hidden: bool,
    is_top: bool,
    spoken: String,
    /// Changes with the content of the file.
    version: (u64, Option<i64>),
    /// How much of the open folder it takes, if that was asked for.
    part: Option<f32>,
}

impl About {
    fn new(answer: &Answer, row: usize, look: &RowLook) -> Self {
        let Row { mut name, mut folder, size, inside, modified, is_dir, hidden } = answer.found.row(row);
        let is_top = answer.found.is_top();
        let version = (size, modified);
        let mut free = None;
        if is_top {
            let path = answer.found.path(row);
            if let Some(drive) = look.drives.iter().find(|drive| drive.path == path) {
                name.clone_from(&drive.name);
                free = drive.space.map(|(free, all)| format!("{} free of {}", text::size(free), text::size(all)));
            } else if !is_dir {
                folder = path.parent().map(|parent| parent.display().to_string()).unwrap_or_default();
            }
        }
        let mut size = match (is_dir, is_top) {
            (_, true) => free.unwrap_or_default(),
            (true, false) => inside.map(text::size).unwrap_or_default(),
            (false, false) => text::size(size),
        };
        let mut part = None;
        let mut inside_it = String::new();
        if let Found::InSpace(space) = &answer.found {
            let share = space.row(row);
            part = Some(space.part(row));
            size = text::size(share.used);
            inside_it = space::percent(space.part(row));
            if is_dir {
                inside_it += &format!(", {}", space::files(share.files));
            }
        }
        let modified = modified.map(process::local_time);
        let mut spoken = name.clone();
        let kind = if is_dir && !is_top { "Folder" } else { "" };
        let hidden_text = if hidden { "hidden" } else { "" };
        let inside = if folder.is_empty() { String::new() } else { format!("in {folder}") };
        let date = modified.map(text::date).unwrap_or_default();
        for one in [kind, &*size, &inside_it, &date, &inside, hidden_text].into_iter().filter(|one| !one.is_empty()) {
            spoken = format!("{spoken}, {one}");
        }
        Self { name, folder, size, modified, is_dir, hidden, is_top, spoken, version, part }
    }

    fn icon(&self) -> Icon {
        match self.is_dir {
            true if self.is_top => Icon::Drive,
            true => Icon::Folder,
            false => icons::of_file(&self.name),
        }
    }
}

/// Fingers scroll the list instead of dragging files.
fn row_sense(ui: &Ui) -> Sense {
    if ui.input(|input| input.has_touch_screen()) { Sense::CLICK } else { Sense::CLICK | Sense::DRAG }
}

fn draw_row(
    ui: &Ui,
    place: Rect,
    look: &RowLook,
    answer: &Answer,
    row: usize,
    selection: &Selection,
) -> egui::Response {
    let (colors, columns) = (palette(ui), &look.columns);
    let selected = selection.contains(row);
    let about = About::new(answer, row, look);
    let icon = about.icon();
    let About { name, folder, size, modified, is_dir, hidden, is_top, spoken, part, .. } = about;
    // Without taking the focus, because the search box moves the selection.
    let response = ui.interact(place, ui.scope_id().with(row), row_sense(ui));
    response.widget_info(|| WidgetInfo::selected(egui::Role::ListBoxOption, true, selected, &spoken));
    if selected {
        // Without gaps between several, because they belong together.
        let round = |is_edge: bool| if is_edge { 8 } else { 0 };
        let above = round(row == 0 || !selection.contains(row - 1));
        let below = round(!selection.contains(row + 1));
        let corners = egui::CornerRadius { nw: above, ne: above, sw: below, se: below };
        ui.painter().rect_filled(place, corners, colors.selected);
    } else if response.hovered() {
        ui.painter().rect_filled(place, 8.0, colors.hover);
    }
    // With several, or none, it isn't clear where the arrow keys go on from.
    if selection.at() == Some(row) && selection.one() != Some(row) {
        draw_focus(ui, place);
    }
    let ink = if hidden { colors.muted } else { colors.ink };
    let (at, left) = icons::beside(place, columns.name.0);
    let color = if icon == Icon::Folder { colors.accent } else { colors.muted };
    let fade = if hidden { 0.6 } else { 1.0 };
    icons::draw(ui.painter(), at, 20.0, icon, color.gamma_multiply(fade), colors.soft.gamma_multiply(fade));
    let search = if answer.wanted.is_search() { &*answer.wanted.text } else { "" };
    if is_top && !is_dir {
        // Rows of Home have no column for the folder, so it goes between the others.
        let columns = Columns::new(place, true);
        name_line(ui, place, (left, columns.name.1), &name, ink, search);
        if let Some(column) = columns.folder {
            line(ui, place, column, shorten(ui, folder, column.1 - column.0), colors.muted, false);
        }
        let opened = modified.map(|modified| text::when(modified, look.now)).unwrap_or_default();
        line(ui, place, (columns.date.0, columns.size.1), opened, colors.muted, true);
        return response;
    }
    if let Some(part) = part {
        name_line(ui, place, (left, columns.name.1), &name, ink, search);
        space::draw_part(ui, place, columns.date, part);
        line(ui, place, columns.size, size, colors.ink, true);
        return response;
    }
    name_line(ui, place, (left, columns.name.1), &name, ink, search);
    if let Some(column) = columns.folder {
        line(ui, place, column, shorten(ui, folder, column.1 - column.0), colors.muted, false);
    }
    if is_top {
        line(ui, place, (columns.date.0 - 60.0, columns.size.1), size, colors.muted, true);
        return response;
    }
    line(ui, place, columns.size, size, colors.muted, true);
    let modified = modified.map(|modified| text::when(modified, look.now)).unwrap_or_default();
    line(ui, place, columns.date, modified, colors.muted, false);
    response
}

impl eframe::App for Window {
    fn raw_input_hook(&mut self, _: &egui::Context, input: &mut egui::RawInput) {
        if let Some(measure) = &mut self.measure {
            measure.input(input);
        }
        self.clipboard_keys(input);
        self.leave_with_files(input);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        if let Some(mut measure) = self.measure.take() {
            measure.frame(self, ui.ctx(), frame.info().cpu_usage);
            self.measure = Some(measure);
        }
        self.show(ui);
        // Once there is something to see.
        let done = self.shown().is_some_and(|answer| answer.wanted == self.asked)
            || self.has_twins_open() && self.has_all_twins()
            || self.searcher.notice().is_some();
        if done && let Some(name) = self.first.pop() {
            self.run_by_name(&name, ui.ctx());
        } else if done && let Some(file) = self.picture.take() {
            take_picture(ui.ctx(), file);
        }
    }
}

/// Saves the window as an uncompressed picture and closes it.
fn take_picture(ctx: &egui::Context, file: PathBuf) {
    let for_picture = ctx.clone();
    // Fonts for other scripts load after they are first needed.
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(700));
        let save = move |image: Arc<egui::ColorImage>| {
            let [width, height] = image.resolution().map(|side| side as i32);
            let mut bytes = b"BM".to_vec();
            let size = 54 + width * height * 4;
            for value in [size, 0, 54, 40, width, -height, 1 | 32 << 16, 0, 0, 0, 0, 0, 0] {
                bytes.extend(value.to_le_bytes());
            }
            bytes.extend(image.pixels().iter().flat_map(|color| [color.b(), color.g(), color.r(), 255]));
            if let Err(error) = std::fs::write(&file, bytes) {
                eprintln!("can't save the picture: {error}");
            }
            for_picture.send_viewport_cmd(ViewportCommand::Close);
            for_picture.request_repaint();
        };
        ctx.send_viewport_cmd(ViewportCommand::Screenshot(egui::ScreenshotCallback::new(save)));
        ctx.request_repaint();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_searched_for() {
        for (name, search, found) in [
            ("Annual Report.pdf", "report", &["Report"][..]),
            ("Annual Report.pdf", "pdf annual", &["Annual", "pdf"]),
            ("Annual Report.pdf", "ext:pdf rep", &["Rep"]),
            ("abcd", "abc bcd", &["abc", "d"]),
            ("abcd", "abcd bc", &["abcd"]),
            ("abcd", "abcd bc cd", &["abcd"]),
            ("ОТЧЁТ 😀.txt", "отчёт 😀", &["ОТЧЁТ", "😀"]),
            ("a", "ab", &[]),
            ("a", "\" \"", &[]),
            ("", "a", &[]),
        ] {
            let marked: Vec<_> = marks(name, search).into_iter().map(|part| &name[part]).collect();
            assert_eq!(marked, found, "{search} in {name}");
        }
    }
}
