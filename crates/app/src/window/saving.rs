//! Searches with a name, in the sidebar.

use super::*;
use crate::settings::Saved;

/// The box for the name of a search.
pub struct Saving {
    wanted: Wanted,
    pub name: String,
    /// Whether it had one before.
    is_saved: bool,
    is_new: bool,
}

/// What a search looks for, in words.
fn describe(wanted: &Wanted) -> Vec<String> {
    let mut parts = vec![wanted.text.trim().to_owned()];
    parts.extend(filters::describe(wanted.filter));
    parts
}

fn place(wanted: &Wanted) -> String {
    match &wanted.place {
        Some(place) => format!("In {}", place.display()),
        None => "Everywhere".into(),
    }
}

impl Window {
    /// The box that asks for a name, if it is open.
    pub fn saving(&self) -> Option<&Saving> {
        self.saving.as_ref()
    }

    pub(super) fn save_search(&mut self, wanted: Wanted) {
        let old = self.settings.saved(&wanted).map(|saved| saved.name.clone());
        let is_saved = old.is_some();
        let name = old.unwrap_or_else(|| describe(&wanted).join(", "));
        self.saving = Some(Saving { wanted, name, is_saved, is_new: true });
    }

    fn open_search(&mut self, wanted: Wanted) {
        let here = self.spot();
        if here.wanted != wanted {
            self.back.push(here);
            self.forward.clear();
        }
        self.go(Spot { wanted, selected: None, scroll: 0.0 });
    }

    /// The part of the sidebar with all of them.
    pub(super) fn saved_searches(&mut self, ui: &mut Ui) {
        if self.settings.searches().is_empty() {
            return;
        }
        side_title(ui, "Searches");
        let (mut open, mut name, mut edit) = (None, None, None);
        for (at, Saved { name: text, wanted }) in self.settings.searches().iter().enumerate() {
            let is_here = self.asked.is_search() && self.asked.is_same_search(wanted);
            let response = side_row(ui, Icon::Search, text, is_here, ("search", at));
            let response = response.on_hover_text(format!("{}\n{}", describe(wanted).join(", "), place(wanted)));
            if response.clicked() {
                open = Some(wanted.clone());
            }
            response.context_menu(|ui| {
                if ui.button("Rename…").clicked() {
                    name = Some(wanted.clone());
                    ui.close();
                }
                for (text, change) in [
                    ("Move up", Edit::SearchUp(wanted.clone())),
                    ("Move down", Edit::SearchDown(wanted.clone())),
                    ("Remove", Edit::Forget(wanted.clone())),
                ] {
                    if ui.button(text).clicked() {
                        edit = Some(change);
                        ui.close();
                    }
                }
            });
        }
        if let Some(edit) = edit {
            self.settings.edit(edit);
        }
        if let Some(wanted) = name {
            self.save_search(wanted);
        } else if let Some(wanted) = open {
            self.open_search(wanted);
        }
    }

    pub(super) fn show_saving(&mut self, ctx: &egui::Context) {
        let Some(saving) = &mut self.saving else { return };
        let title = if saving.is_saved { "Saved search" } else { "Save this search" };
        let enter = ctx.input(|input| input.events.iter().any(|event| is_new_press(event, Key::Enter)));
        let (mut is_done, mut is_removed, mut is_closed) = (false, false, false);
        let modal = shortcut::in_a_box(ctx, title, |ui| {
            ui.add(egui::Label::new(describe(&saving.wanted).join(", ")).wrap());
            ui.weak(place(&saving.wanted));
            ui.add_space(10.0);
            let label = ui.label("Name");
            let output = egui::TextEdit::singleline(&mut saving.name).desired_width(f32::INFINITY).show(ui);
            let field = output.response.response.labelled_by(label.id);
            if std::mem::take(&mut saving.is_new) {
                field.request_focus();
                let mut state = output.state;
                let all = egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(saving.name.chars().count()),
                );
                state.cursor.set_char_range(Some(all));
                state.store(ui.ctx(), field.id);
            }
            let name = saving.name.trim();
            let is_taken = self
                .settings
                .searches()
                .iter()
                .any(|one| one.name == name && !one.wanted.is_same_search(&saving.wanted));
            // Also when it is empty, or the buttons below would become other ones and lose the keys.
            let problem = if is_taken { "Another saved search has this name." } else { "" };
            ui.add_space(4.0);
            ui.colored_label(ui.visuals().error_fg_color, problem);
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let is_right = !name.is_empty() && !is_taken;
                let save = ui.add_enabled(is_right, Button::new("Save"));
                let entered = enter && field.lost_focus();
                is_done = save.clicked() || is_right && entered;
                if entered && !is_right {
                    field.request_focus();
                }
                if saving.is_saved {
                    is_removed = ui.button("Remove").clicked();
                }
                is_closed = ui.button("Cancel").clicked();
            });
        });
        if !(is_done || is_removed || is_closed || modal) {
            return;
        }
        let Some(Saving { wanted, name, .. }) = self.saving.take() else { return };
        let name = name.trim().to_owned();
        if is_done {
            self.hint = Some(format!("“{name}” is in the side bar."));
            self.settings.edit(Edit::Save(Saved { name, wanted }));
        } else if is_removed {
            self.hint = Some("The search is no longer in the side bar.".into());
            self.settings.edit(Edit::Forget(wanted));
        }
        // The keys go back to the search box.
        ctx.memory_mut(|memory| {
            if let Some(focused) = memory.focused() {
                memory.surrender_focus(focused);
            }
        });
        ctx.request_repaint();
    }
}
