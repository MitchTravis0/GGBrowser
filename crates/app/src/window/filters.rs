//! Buttons that narrow a search down.

use super::*;

const KINDS: [Icon; 7] =
    [Icon::Document, Icon::Picture, Icon::Video, Icon::Sound, Icon::Code, Icon::Archive, Icon::Program];
const DAYS: [(u32, &str); 4] =
    [(1, "Last 24 hours"), (7, "Last 7 days"), (30, "Last 30 days"), (365, "Last 12 months")];
const SIZES: [(u64, &str); 4] =
    [(1 << 20, "Over 1 MB"), (10 << 20, "Over 10 MB"), (100 << 20, "Over 100 MB"), (1 << 30, "Over 1 GB")];

/// One button with its choices.
fn choice<T: Copy + PartialEq>(ui: &mut Ui, all: &str, now: &mut Option<T>, choices: &[(T, &str)]) {
    let colors = palette(ui);
    let name = choices.iter().find(|(one, _)| Some(*one) == *now).map(|(_, name)| *name);
    let color = if name.is_some() { colors.accent } else { colors.muted };
    let text = egui::RichText::new(name.unwrap_or(all)).size(13.0).color(color);
    ui.menu_button(text, |ui| {
        ui.set_min_width(150.0);
        for (value, name) in [(None, all)].into_iter().chain(choices.iter().map(|(one, name)| (Some(*one), *name))) {
            if ui.selectable_label(*now == value, name).clicked() {
                *now = value;
                ui.close();
            }
        }
    });
}

impl Window {
    pub(super) fn filters(&mut self, ui: &mut Ui) {
        if self.wanted().is_space() {
            return self.space_line(ui);
        }
        if !self.wanted().is_search() {
            return;
        }
        ui.add_space(2.0);
        ui.horizontal(|ui| {
            ui.add_space(4.0);
            let kinds = KINDS.map(|kind| (kind, icons::kind(kind)));
            choice(ui, "Any kind", &mut self.filter.kind, &kinds);
            choice(ui, "Any date", &mut self.filter.days, &DAYS);
            choice(ui, "Any size", &mut self.filter.size, &SIZES);
        });
        self.ask();
    }
}
