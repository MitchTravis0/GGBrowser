//! Files as pictures, and the panel on the right.

use super::*;
use crate::pictures::{self, Wish};

/// The least width of a tile.
const TILE: f32 = 148.0;
pub(super) const TILE_HEIGHT: f32 = 156.0;
pub(super) const PANEL: f32 = 280.0;
/// In pixels, for the pictures in tiles and in the panel. Texts are only made for the latter.
const SMALL: u32 = 256;
const LARGE: u32 = 512;

pub(super) fn across(width: f32) -> usize {
    ((width / TILE) as usize).max(1)
}

/// As large as fits, but never larger than it is.
fn draw_picture(ui: &Ui, picture: &egui::TextureHandle, place: Rect) {
    let size = picture.resolution_vec2();
    let scale = (place.width() / size.x).min(place.height() / size.y).min(1.0);
    egui::Image::from_texture(picture)
        .corner_radius(6.0)
        .paint_at(ui, Rect::from_center_size(place.center(), size * scale));
}

impl Window {
    pub(super) fn draw_tile(
        &self,
        ui: &Ui,
        place: Rect,
        look: &RowLook,
        answer: &Answer,
        row: usize,
    ) -> egui::Response {
        let colors = palette(ui);
        let place = place.shrink(3.0);
        let about = About::new(answer, row, look);
        let is_selected = self.selection.contains(row);
        let response = ui.interact(place, ui.scope_id().with(row), row_sense(ui));
        response.widget_info(|| WidgetInfo::selected(egui::Role::ListBoxOption, true, is_selected, &about.spoken));
        if is_selected {
            ui.painter().rect_filled(place, 10.0, colors.selected);
        } else if response.hovered() {
            ui.painter().rect_filled(place, 10.0, colors.hover);
        }
        if self.selection.at() == Some(row) && self.selection.one() != Some(row) {
            draw_focus(ui, place);
        }
        let space = Rect::from_min_max(place.min + vec2(8.0, 8.0), pos2(place.right() - 8.0, place.bottom() - 32.0));
        let content = (!about.is_dir && answer.inside.is_none() && pictures::has_content(&about.name)).then(|| {
            let (size, modified) = about.version;
            self.pictures.borrow_mut().get(Wish { path: answer.found.path(row), size, modified, side: SMALL })
        });
        if let Some(Some(pictures::Content::Picture(picture))) = content {
            draw_picture(ui, &picture, space);
        } else {
            let icon = about.icon();
            let color = if icon == Icon::Folder { colors.accent } else { colors.muted };
            icons::draw(ui.painter(), space.center(), 56.0, icon, color, colors.soft);
        }
        let words = Rect::from_min_max(pos2(place.left(), place.bottom() - 30.0), place.max);
        let mut job = LayoutJob::simple_singleline(
            about.name,
            FontId::proportional(13.0),
            if about.hidden { colors.muted } else { colors.ink },
        );
        job.wrap = TextWrapping::truncate_at_width(words.width() - 12.0);
        let text = ui.painter().layout_job(job);
        let at = Align2::CENTER_CENTER.anchor_size(words.center(), text.size());
        ui.painter().galley(at.min, text, colors.ink);
        response
    }

    /// More about what is selected.
    pub(super) fn panel(&mut self, ui: &mut Ui) {
        let colors = palette(ui);
        let edge = ui.clip_rect();
        ui.painter().vline(edge.left() + 0.5, edge.y_range(), egui::Stroke::new(1.0, colors.line));
        let title = |ui: &mut Ui, text: &str| {
            ui.add(egui::Label::new(egui::RichText::new(text).font(theme::strong(15.0)).color(colors.ink)).wrap());
        };
        let small = |ui: &mut Ui, text: String| {
            ui.add(egui::Label::new(egui::RichText::new(text).size(13.0).color(colors.muted)).wrap());
        };
        let shown = self.shown().zip(self.selection.one()).filter(|(answer, row)| *row < answer.found.len());
        let Some((answer, row)) = shown else {
            ui.add_space(20.0);
            if self.selection.len() > 1 {
                title(ui, &format!("{} selected", text::count(self.selection.len() as u64)));
            } else {
                title(ui, &self.place.as_deref().map_or(folder::TOP.into(), short_name));
                small(ui, "Select a file to see more about it.".into());
            }
            return;
        };
        let drives = self.drives.list();
        let look = RowLook { columns: Columns::new(ui.max_rect(), false), now: now(), drives: &drives };
        let about = About::new(answer, row, &look);
        let path = answer.found.path(row);
        let mut action = None;
        ScrollArea::vertical().id_salt("panel").auto_shrink(false).show(ui, |ui| {
            let (space, _) = ui.allocate_exact_size(vec2(ui.available_width(), 210.0), Sense::hover());
            ui.painter().rect_filled(space, 10.0, colors.side);
            let content = (!about.is_dir && answer.inside.is_none() && pictures::has_content(&about.name)).then(|| {
                let (size, modified) = about.version;
                self.pictures.borrow_mut().get(Wish { path: path.clone(), size, modified, side: LARGE })
            });
            match content {
                Some(Some(pictures::Content::Picture(picture))) => draw_picture(ui, &picture, space.shrink(8.0)),
                Some(Some(pictures::Content::Text(text))) => {
                    let text = ui.painter().layout_no_wrap(text.to_string(), FontId::monospace(11.0), colors.ink);
                    let inside = space.shrink(10.0);
                    ui.painter().with_clip_rect(inside.intersect(ui.clip_rect())).galley(inside.min, text, colors.ink);
                }
                // Still being made. An icon would only flash.
                Some(None) => {}
                _ => {
                    let icon = about.icon();
                    let color = if icon == Icon::Folder { colors.accent } else { colors.muted };
                    icons::draw(ui.painter(), space.center(), 72.0, icon, color, colors.soft);
                }
            }
            ui.add_space(10.0);
            title(ui, &about.name);
            let kind = icons::kind(about.icon());
            small(
                ui,
                if about.size.is_empty() || about.is_dir && !about.is_top && about.part.is_none() {
                    kind.into()
                } else {
                    format!("{kind}, {}", about.size)
                },
            );
            if let Some(modified) = about.modified {
                let what = if about.is_top { "Opened" } else { "Changed" };
                small(ui, format!("{what} {}", text::when(modified, look.now)));
            }
            if let Some(folder) = path.parent() {
                small(ui, format!("In {}", folder.display()));
            }
            ui.add_space(10.0);
            let open = Button::new(egui::RichText::new("Open").color(colors.back)).fill(colors.accent);
            if ui.add_sized([ui.available_width(), 34.0], open).clicked() {
                action = Some(Do::Open);
            }
        });
        if action.is_some() {
            self.pending = action;
        }
    }
}
