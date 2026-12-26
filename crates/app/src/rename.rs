//! The line where a new name is typed.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::text::{CCursor, CCursorRange};
use eframe::egui::text_edit::TextEditState;
use eframe::egui::{self, Button, EventFilter, Id, Key, Modifiers, Ui};

use crate::actions::{self, Identity, Problem};

/// The box for the new name.
pub fn box_id() -> Id {
    Id::unique("new name")
}

pub fn name_of(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// While a new name is typed.
pub struct Naming {
    pub(crate) path: PathBuf,
    pub(crate) old: String,
    pub text: String,
    /// Who it was when this began. Read on another thread, because the drive may be asleep.
    pub(crate) who: Option<Receiver<Result<Identity, Problem>>>,
    is_new: bool,
    /// It is for a new folder, and `path` is the one to make it in.
    pub(crate) is_folder: bool,
    /// Letters before the dot, which are selected at first.
    stem: usize,
    pub problem: Option<String>,
}

/// What the user did with it.
#[derive(PartialEq, Eq)]
pub enum Choice {
    None,
    Rename,
    Cancel,
}

impl Naming {
    pub fn new(path: PathBuf, is_dir: bool) -> Self {
        let old = name_of(&path);
        let end = if is_dir { None } else { old.rfind('.').filter(|dot| *dot > 0) };
        let stem = old[..end.unwrap_or(old.len())].chars().count();
        let mut naming =
            Self { path, text: old.clone(), old, who: None, is_new: true, is_folder: false, stem, problem: None };
        naming.identify();
        naming
    }

    /// For a new folder in this one.
    pub fn folder(inside: PathBuf, text: String) -> Self {
        let stem = text.chars().count();
        Self { path: inside, old: String::new(), text, who: None, is_new: true, is_folder: true, stem, problem: None }
    }

    /// Whether it is about this file.
    pub fn is_about(&self, path: &Path) -> bool {
        !self.is_folder && self.path == path
    }

    fn identify(&mut self) {
        let (path, (done, who)) = (self.path.clone(), channel());
        std::thread::spawn(move || {
            let _ = done.send(actions::identify(&path).map_err(Problem::from));
        });
        self.who = Some(who);
    }

    pub fn show(&mut self, ui: &mut Ui, busy: bool) -> Choice {
        let id = box_id();
        let was_new = self.is_new;
        if self.is_new {
            // With a new state, because undo in the box would bring back earlier names.
            let mut state = TextEditState::default();
            state.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(self.stem))));
            state.store(ui.ctx(), id);
            ui.memory_mut(|memory| memory.request_focus(id));
            self.is_new = false;
        }
        let mut choice = Choice::None;
        if ui.memory(|memory| memory.has_focus(id)) {
            // Before the box sees them, because it would lose the focus.
            let pressed = |key| {
                let new = ui.input(|input| input.events.iter().any(|event| crate::window::is_new_press(event, key)));
                ui.input_mut(|input| input.consume_key(Modifiers::NONE, key)) && new
            };
            if pressed(Key::Enter) {
                choice = Choice::Rename;
            }
            if pressed(Key::Escape) {
                choice = Choice::Cancel;
            }
        }
        ui.horizontal(|ui| {
            let label = ui.label(if self.is_folder { "New folder:" } else { "New name:" });
            let width = (ui.available_width() - 170.0).max(100.0);
            let edit = egui::TextEdit::singleline(&mut self.text).id(id).desired_width(width);
            if ui.add(edit).labelled_by(label.id).changed() {
                self.problem = None;
            }
            if ui.add_enabled(!busy, Button::new(if self.is_folder { "Create" } else { "Rename" })).clicked() {
                choice = Choice::Rename;
            }
            if ui.button("Cancel").clicked() {
                choice = Choice::Cancel;
            }
        });
        if was_new {
            // The click that opened it counts as one next to it, which takes the focus away.
            ui.memory_mut(|memory| memory.request_focus(id));
        }
        // Otherwise Escape would first take the focus away, and then mean something for the list. The box sets its
        // own filter, so this has to come after it.
        let filter = EventFilter { tab: false, horizontal_arrows: true, vertical_arrows: true, escape: true };
        ui.memory_mut(|memory| memory.set_focus_lock_filter(id, filter));
        if let Some(problem) = &self.problem {
            ui.colored_label(ui.visuals().error_fg_color, problem);
        }
        if busy && choice == Choice::Rename { Choice::None } else { choice }
    }
}

/// Where something is after a folder above it, or itself, got another name.
pub fn moved(path: &Path, from: &Path, to: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(from).ok()?;
    // Joining nothing would add a separator.
    Some(if rest.as_os_str().is_empty() { to.into() } else { to.join(rest) })
}
