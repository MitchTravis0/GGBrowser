//! What the user is asked about archives: where to extract them, and the password.

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui::{self, Button, Id, Modal, RichText, TextEdit};

use crate::copy::Made;
use crate::inside::Archives;
use crate::jobs::Report;
use crate::picker::{Picker, Picking};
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

/// What the question is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Then {
    Extract,
    /// Only to see what is in it.
    Look,
    /// To open one file with its usual program.
    Open,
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
    picking: Picking,
    pub(crate) then: Then,
    /// The paths in the archive, if only some of it is wanted.
    pub(crate) only: Option<Vec<PathBuf>>,
    /// Knows the passwords that were typed before.
    pub(crate) known: Arc<Archives>,
    /// From the archives before.
    pub(crate) made: Vec<Made>,
    pub(crate) report: Report,
}

pub enum Choice {
    None,
    Go,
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
            picking: Picking::default(),
            then: Then::Extract,
            only: None,
            known: Arc::default(),
            made: Vec::new(),
            report: Report::default(),
        }
    }

    /// About this part of an archive, or all of it.
    pub(crate) fn of(archive: Chosen, only: Option<Vec<PathBuf>>, into: Option<PathBuf>, then: Then) -> Self {
        Self { only, then, ..Self::new(vec![archive], into) }
    }

    pub(crate) fn ask(&mut self, about: About, text: String, problem: Option<String>) {
        (self.about, self.text, self.problem, self.is_new) = (about, text, problem, true);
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
        self.is_new |= self.picking.take(&mut self.text, &mut self.problem);
        let what = match (&self.archives[..], &self.only) {
            ([one], only) if self.about == About::Folder => match only.as_deref() {
                Some([part]) => format!("“{}”", name_of(part)),
                Some(parts) => format!("{} things", text::count(parts.len() as u64)),
                None => format!("“{}”", name_of(&one.path)),
            },
            (more, _) if self.about == About::Folder => format!("{} archives", text::count(more.len() as u64)),
            (more, _) => format!("“{}”", more.first().map(|one| name_of(&one.path)).unwrap_or_default()),
        };
        let (title, label, button) = match self.about {
            About::Folder => (format!("Extract {what}"), "To this folder", "Extract"),
            About::Password => {
                let button = if self.then == Then::Extract { "Extract" } else { "Open" };
                (format!("{what} needs a password"), "Password", button)
            }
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
                    browses = ui.add_enabled(!self.picking.is_open(), Button::new("Browse…")).clicked();
                }
                field
            });
            let field = field.inner;
            if browses {
                self.problem = None;
                let beside = self.archives.first().and_then(|one| one.path.parent());
                self.picking.open(ui.ctx(), picker, &self.text, beside);
            }
            if std::mem::take(&mut self.is_new) {
                field.request_focus();
            }
            let is_enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            if self.about == About::Password {
                ui.scope(|ui| {
                    crate::packing::show_edges(ui);
                    ui.checkbox(&mut self.show_password, "Show the password");
                });
            }
            if let Some(problem) = &self.problem {
                ui.label(RichText::new(problem).color(ui.visuals().error_fg_color));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if (ui.button(button).clicked() || is_enter) && self.answer() {
                    choice = Choice::Go;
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
