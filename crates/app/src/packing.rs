//! What the user is asked before an archive is made: its name, folder, kind and password.

use std::path::Path;

use eframe::egui::{self, Button, Id, Modal, RichText, TextEdit};

use crate::actions::check_name;
use crate::extracting::Choice;
use crate::folder;
use crate::pack::{Format, Order};
use crate::picker::{Picker, Picking};
use crate::rename::name_of;
use crate::text;
use crate::theme;
use crate::trash::Chosen;

pub struct Question {
    pub(crate) chosen: Vec<Chosen>,
    pub name: String,
    /// The folder, as it is typed.
    pub into: String,
    pub format: Format,
    pub password: String,
    /// Typed a second time, because nobody can see a mistake.
    pub again: String,
    show_password: bool,
    /// What was wrong with the last answer.
    pub problem: Option<String>,
    is_new: bool,
    /// The field with the mistake.
    wrong: usize,
    picking: Picking,
}

impl Question {
    /// Named after the only one, or the folder that they are in.
    pub fn new(chosen: Vec<Chosen>, into: &Path) -> Self {
        let name = match &chosen[..] {
            [one] if one.is_dir => one.path.file_name(),
            [one] => one.path.file_stem(),
            _ => {
                let folder = chosen.first().and_then(|one| one.path.parent());
                let is_same = chosen.iter().all(|one| one.path.parent() == folder);
                folder.filter(|_| is_same).and_then(Path::file_name)
            }
        };
        Self {
            name: name.map_or("Archive".into(), |name| name.to_string_lossy().into_owned()),
            chosen,
            into: into.to_string_lossy().into_owned(),
            format: Format::Zip,
            password: String::new(),
            again: String::new(),
            show_password: false,
            problem: None,
            is_new: true,
            wrong: 0,
            picking: Picking::default(),
        }
    }

    /// The same again, because of this.
    pub(crate) fn again(order: Order, problem: String) -> Self {
        let Order { chosen, into, name, format, password } = order;
        Self { name, format, again: password.clone(), password, problem: Some(problem), ..Self::new(chosen, &into) }
    }

    /// `None` if something can't be right. Then it says what.
    pub fn answer(&mut self) -> Option<Order> {
        self.problem = None;
        let mut name = self.name.trim();
        // Some type it, too.
        let ending = self.format.ending();
        if let Some(at) = name.len().checked_sub(ending.len()).filter(|at| *at > 0 && name.is_char_boundary(*at))
            && name[at..].eq_ignore_ascii_case(ending)
        {
            name = &name[..at];
        }
        let password = if self.format.can_lock() { self.password.clone() } else { String::new() };
        let result = match (check_name(format!("{name}{ending}").as_ref()), folder::typed(&self.into)) {
            _ if name.is_empty() => Err((0, "Type a name.".into())),
            (Err(problem), _) => Err((0, problem.explain(name, name))),
            (_, None) => Err((1, "Choose a folder with Browse, or type its whole path.".into())),
            _ if !password.is_empty() && !self.show_password && password != self.again => {
                Err((3, "The two passwords aren't the same.".into()))
            }
            (_, Some(into)) => Ok((name.to_owned(), into)),
        };
        match result {
            Ok((name, into)) => {
                let chosen = std::mem::take(&mut self.chosen);
                Some(Order { chosen, into, name, format: self.format, password })
            }
            Err((field, problem)) => {
                (self.wrong, self.problem) = (field, Some(problem));
                None
            }
        }
    }

    pub(crate) fn show(&mut self, ctx: &egui::Context, picker: &Picker) -> (Choice, Option<Order>) {
        self.picking.take(&mut self.into, &mut self.problem);
        let title = match &self.chosen[..] {
            [one] => format!("Compress “{}”", name_of(&one.path)),
            more => format!("Compress {} things", text::count(more.len() as u64)),
        };
        let (mut choice, mut order) = (Choice::None, None);
        let modal = Modal::new(Id::unique("packing")).frame(theme::question(ctx)).show(ctx, |ui| {
            ui.set_width(460.0);
            let id = ui.unique_id();
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_role(egui::Role::Dialog);
                node.set_modal();
                node.set_label(title.clone());
            });
            ui.label(RichText::new(&title).font(theme::strong(17.0)));
            ui.add_space(8.0);
            let mut fields = Vec::new();

            let label = ui.label("Name");
            let field = ui.horizontal(|ui| {
                let field = TextEdit::singleline(&mut self.name).desired_width(ui.available_width() - 90.0);
                let field = ui.add(field).labelled_by(label.id);
                ui.weak(self.format.ending());
                field
            });
            if std::mem::take(&mut self.is_new) {
                field.inner.request_focus();
            }
            fields.push(field.inner);
            ui.add_space(4.0);

            let label = ui.label("In this folder");
            ui.horizontal(|ui| {
                let field = TextEdit::singleline(&mut self.into).desired_width(ui.available_width() - 90.0);
                fields.push(ui.add(field).labelled_by(label.id));
                if ui.add_enabled(!self.picking.is_open(), Button::new("Browse…")).clicked() {
                    let beside = self.chosen.first().and_then(|one| one.path.parent());
                    self.problem = None;
                    self.picking.open(ui.ctx(), picker, &self.into, beside);
                }
            });
            ui.add_space(4.0);

            ui.label("Kind");
            ui.horizontal(|ui| {
                show_edges(ui);
                for (format, name) in Format::ALL.into_iter().zip(["ZIP", "7z", "tar.zst"]) {
                    ui.radio_value(&mut self.format, format, name);
                }
            });
            ui.weak(match self.format {
                Format::Zip => "Opens everywhere.",
                Format::SevenZip => "Smallest, but slower. Windows 10 needs an app such as 7-Zip to open it.",
                Format::TarZst => "Fastest. Good for backups and Linux. Can't have a password.",
            });
            ui.add_space(4.0);

            if self.format.can_lock() {
                let label = ui.label("Password (optional)");
                let is_secret = !self.show_password;
                let field =
                    TextEdit::singleline(&mut self.password).password(is_secret).desired_width(f32::INFINITY);
                fields.push(ui.add(field).labelled_by(label.id));
                if !self.password.is_empty() {
                    if is_secret {
                        let label = ui.label("The same password again");
                        let field = TextEdit::singleline(&mut self.again).password(true).desired_width(f32::INFINITY);
                        fields.push(ui.add(field).labelled_by(label.id));
                    }
                    ui.scope(|ui| {
                        show_edges(ui);
                        ui.checkbox(&mut self.show_password, "Show the password");
                    });
                    ui.weak(match self.format {
                        Format::Zip => {
                            "Explorer can't open it with this strong encryption, but 7-Zip and GGBrowser can. The names \
                             of the files stay visible; 7z hides them."
                        }
                        _ => "Hides the names of the files, too.",
                    });
                    ui.weak("Without the password, nobody can open it, and nobody can recover it.");
                }
            }
            if let Some(problem) = &self.problem {
                ui.add_space(4.0);
                ui.label(RichText::new(problem).color(ui.visuals().error_fg_color));
            }
            ui.add_space(8.0);
            let is_enter = fields.iter().any(egui::Response::lost_focus)
                && ui.input(|input| input.key_pressed(egui::Key::Enter));
            ui.horizontal(|ui| {
                if ui.button("Compress").clicked() || is_enter {
                    order = self.answer();
                    match order {
                        Some(_) => choice = Choice::Go,
                        // Otherwise the keys would go nowhere.
                        None => fields[self.wrong.min(fields.len() - 1)].request_focus(),
                    }
                }
                if ui.button("Cancel").clicked() {
                    choice = Choice::Cancel;
                }
            });
        });
        if modal.should_close() { (Choice::Cancel, None) } else { (choice, order) }
    }
}

/// Otherwise nobody sees what can be chosen: the inside has almost the color of the box.
pub(crate) fn show_edges(ui: &mut egui::Ui) {
    let color = ui.visuals().weak_text_color();
    ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::new(1.0, color);
}
