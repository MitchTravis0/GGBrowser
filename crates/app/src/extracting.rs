//! What the user is asked about archives: where to extract them, and the password.

use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{self, Button, Id, Modal, RichText, TextEdit};

use crate::copy::Made;
use crate::jobs::Report;
use crate::open::Owner;
use crate::picker::Picker;
use crate::rename::name_of;
use crate::text;
use crate::theme;
use crate::trash::Chosen;
use crate::{archive, folder};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum About {
    Folder,
    Password,
}

pub struct Question {
    /// Those that are left. The first one is asked about.
    pub(crate) archives: Vec<Chosen>,
    /// `None` means next to each archive.
    pub(crate) into: Option<PathBuf>,
    pub about: About,
    /// What is typed.
    pub text: String,
    pub(crate) password: String,
    /// What was wrong with the last answer.
    pub problem: Option<String>,
    show_password: bool,
    is_new: bool,
    /// What the user chooses in the window of the system.
    picking: Option<Receiver<io::Result<Option<PathBuf>>>>,
    /// From the archives before.
    pub(crate) made: Vec<Made>,
    pub(crate) report: Report,
}

pub enum Choice {
    None,
    Extract,
    Cancel,
}

impl Question {
    /// Without a question, next to each archive.
    pub fn new(archives: Vec<Chosen>, into: Option<PathBuf>) -> Self {
        Self {
            archives,
            into,
            about: About::Folder,
            text: String::new(),
            password: String::new(),
            problem: None,
            show_password: false,
            is_new: true,
            picking: None,
            made: Vec::new(),
            report: Report::default(),
        }
    }

    pub(crate) fn ask(&mut self, about: About, text: String, problem: Option<String>) {
        (self.about, self.text, self.problem, self.is_new) = (about, text, problem, true);
    }

    /// Opens the window of the system to choose a folder.
    fn browse(&mut self, ctx: &egui::Context, picker: &Picker) {
        let (send, receive) = channel();
        self.picking = Some(receive);
        self.problem = None;
        let typed = folder::typed(&self.text);
        let start = typed.or_else(|| Some(self.archives.first()?.path.parent()?.to_owned())).unwrap_or_default();
        let (picker, ctx, owner) = (picker.clone(), ctx.clone(), Owner::this_window());
        std::thread::spawn(move || {
            // Fails if the question was closed meanwhile.
            let _ = send.send(picker(&start, owner));
            ctx.request_repaint();
        });
    }

    /// Takes over what was chosen.
    fn picked(&mut self) {
        let Some(result) = self.picking.as_ref().and_then(|picking| picking.try_recv().ok()) else { return };
        self.picking = None;
        self.is_new = true;
        match result {
            Ok(Some(folder)) => self.text = folder.to_string_lossy().into_owned(),
            Ok(None) => {}
            Err(error) => self.problem = Some(format!("Can't open the window to choose a folder: {error}")),
        }
    }

    /// Takes what is typed. `false` if it can't be right.
    pub fn answer(&mut self) -> bool {
        match self.about {
            About::Folder => match folder::typed(&self.text) {
                Some(into) => self.into = Some(into),
                None => {
                    self.problem = Some("Choose a folder with Browse, or type its whole path.".into());
                    return false;
                }
            },
            About::Password if self.text.is_empty() => return false,
            About::Password => self.password = std::mem::take(&mut self.text),
        }
        self.problem = None;
        true
    }

    pub(crate) fn show(&mut self, ctx: &egui::Context, picker: &Picker) -> Choice {
        self.picked();
        let what = match &self.archives[..] {
            [one] => format!("“{}”", name_of(&one.path)),
            more if self.about == About::Folder => format!("{} archives", text::count(more.len() as u64)),
            more => format!("“{}”", more.first().map(|one| name_of(&one.path)).unwrap_or_default()),
        };
        let (title, label, button) = match self.about {
            About::Folder => (format!("Extract {what}"), "To this folder", "Extract"),
            About::Password => (format!("{what} needs a password"), "Password", "Extract"),
        };
        let mut choice = Choice::None;
        let modal = Modal::new(Id::unique("extracting")).frame(theme::question(ctx)).show(ctx, |ui| {
            ui.set_width(460.0);
            let id = ui.unique_id();
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_role(egui::Role::Dialog);
                node.set_modal();
                node.set_label(title.clone());
            });
            ui.label(RichText::new(&title).font(theme::strong(17.0)));
            ui.add_space(8.0);
            let label = ui.label(label);
            let is_secret = self.about == About::Password && !self.show_password;
            let is_folder = self.about == About::Folder;
            let mut browses = false;
            let field = ui.horizontal(|ui| {
                let width = ui.available_width() - if is_folder { 90.0 } else { 0.0 };
                let field = TextEdit::singleline(&mut self.text).password(is_secret).desired_width(width);
                let field = ui.add(field).labelled_by(label.id);
                if is_folder {
                    browses = ui.add_enabled(self.picking.is_none(), Button::new("Browse…")).clicked();
                }
                field
            });
            let field = field.inner;
            if browses {
                self.browse(ui.ctx(), picker);
            }
            if std::mem::take(&mut self.is_new) {
                field.request_focus();
            }
            let is_enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if self.about == About::Password {
                ui.checkbox(&mut self.show_password, "Show the password");
            }
            if let Some(problem) = &self.problem {
                ui.label(RichText::new(problem).color(ui.visuals().error_fg_color));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if (ui.button(button).clicked() || is_enter) && self.answer() {
                    choice = Choice::Extract;
                } else if is_enter {
                    self.is_new = true;
                }
                if ui.button("Cancel").clicked() {
                    choice = Choice::Cancel;
                }
            });
        });
        if modal.should_close() { Choice::Cancel } else { choice }
    }
}

/// Whether all of these can probably be extracted. Stops at the first that can't.
pub(crate) fn are_archives(mut names: impl Iterator<Item = (String, bool)>) -> bool {
    names.all(|(name, is_dir)| !is_dir && archive::is_archive(&name))
}
