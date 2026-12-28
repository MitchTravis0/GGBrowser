//! What takes the most space: a list of the open folder, and under it a map with everything inside.

use super::*;
use crate::search::TOO_OLD;
use crate::space::{Block, Group, HEAT_NAMES, Space, TITLE, block_at};

/// Below this height only the list is shown.
const WITH_MAP: f32 = 300.0;
/// What is searched for by "Find the largest files".
const LARGE: &str = "size:>100m";

/// The colour of a file on the map, or of a folder without anything in it that could be drawn.
fn color_of(ui: &Ui, space: &Space, at: u32, is_heat: bool) -> (usize, Color32) {
    let colors = palette(ui);
    if is_heat {
        let step = space.heat(at);
        return (step, colors.heat[step]);
    }
    let group = space.group(at) as usize;
    (group, colors.groups[group])
}

fn name_of_share(name: &[u8]) -> String {
    String::from_utf8_lossy(name).into_owned()
}

/// Such as `40 %`.
pub(super) fn percent(part: f32) -> String {
    match part * 100.0 {
        0.0 => "0 %".into(),
        less if less < 1.0 => "< 1 %".into(),
        more => format!("{more:.0} %"),
    }
}

pub(super) fn files(count: u64) -> String {
    format!("{} file{}", text::count(count), if count == 1 { "" } else { "s" })
}

/// How much of the folder a row takes.
pub(super) fn draw_part(ui: &Ui, row: Rect, (left, right): (f32, f32), part: f32) {
    let colors = palette(ui);
    let words = 44.0;
    let track = Rect::from_x_y_ranges(left..=right - words - 6.0, row.center().y - 3.0..=row.center().y + 3.0);
    ui.painter().rect_filled(track, 3.0, colors.line);
    if part > 0.0 {
        let full = Rect::from_min_size(track.min, vec2((track.width() * part.min(1.0)).max(3.0), track.height()));
        ui.painter().rect_filled(full, 3.0, colors.accent);
    }
    line(ui, row, (right - words, right), percent(part), colors.muted, true);
}

/// What the line at the bottom says.
pub(super) fn describe(space: &Space, drives: &[Drive]) -> String {
    let (used, count) = space.total();
    let mut line = format!("{} in {}", text::size(used), files(count));
    if space.is_cut() {
        line += &format!(", listing the {} largest", text::count(space.rows() as u64));
    }
    if !space.is_on_drive {
        line += ". These are the sizes of the files. What they take on this drive can differ.";
    }
    let drive = space.place.as_ref().and_then(|place| drives.iter().find(|drive| drive.path == *place));
    if let Some((free, all)) = drive.and_then(|drive| drive.space) {
        let more = all.saturating_sub(free).saturating_sub(used);
        if more > all / 100 {
            line += &format!(
                ". Another {} is in use, such as by the system or in folders that you can't open.",
                text::size(more)
            );
        }
    }
    line
}

impl Window {
    /// Shows the open folder this way, or its files again.
    pub(super) fn change_space(&mut self) {
        let here = self.spot();
        let wanted = Wanted { place: self.place.clone(), space: !self.asked.is_space(), ..Wanted::default() };
        self.go_on(here, wanted);
    }

    /// A search for large files in the open folder, with the largest first.
    pub(super) fn find_largest(&mut self) {
        let here = self.spot();
        let order = Order::new(By::Size, true);
        self.go_on(here, Wanted { place: self.place.clone(), text: LARGE.into(), order, ..Wanted::default() });
    }

    /// As a new step that can be undone with "back".
    fn go_on(&mut self, here: Spot, wanted: Wanted) {
        let selected = here.selected.clone();
        self.back.push(here);
        self.forward.clear();
        self.go(Spot { wanted, selected, scroll: 0.0 });
    }

    /// Says what this is.
    pub(super) fn space_line(&mut self, ui: &mut Ui) {
        let colors = palette(ui);
        ui.add_space(2.0);
        ui.horizontal_wrapped(|ui| {
            ui.add_space(GAP);
            ui.label(egui::RichText::new("What takes space").font(theme::strong(TEXT)).color(colors.ink));
            ui.add_space(8.0);
            let back = ui.button(egui::RichText::new("Show the files").size(13.0)).on_hover_text("F7");
            if back.clicked() {
                back.surrender_focus();
                self.pending = Some(Do::Space);
            }
            let largest = ui.button(egui::RichText::new("Find the largest files").size(13.0));
            if largest.clicked() {
                largest.surrender_focus();
                self.pending = Some(Do::Largest);
            }
            let twins = ui.button(egui::RichText::new("Find duplicate files").size(13.0)).on_hover_text("F8");
            if twins.clicked() {
                twins.surrender_focus();
                self.pending = Some(Do::Twins);
            }
            ui.add_space(8.0);
            let is_heat = self.settings.is_heat();
            for (name, value) in [("By type", false), ("By size", true)] {
                let choice = ui.selectable_label(is_heat == value, egui::RichText::new(name).size(13.0));
                if choice.on_hover_text("The colors of the map").clicked() && is_heat != value {
                    self.pending = Some(Do::Heat);
                }
            }
        });
    }

    /// The files, or what takes the space with a map under it.
    pub(super) fn list_and_map(&mut self, ui: &mut Ui) {
        let error = self.shown().and_then(|answer| answer.error.clone()).filter(|_| self.asked.is_space());
        if let Some(error) = error {
            return self.why_not(ui, &error);
        }
        let place = ui.available_rect_before_wrap();
        let space = match self.shown().map(|answer| &answer.found) {
            Some(Found::InSpace(space)) if place.height() >= WITH_MAP && space.total().0 > 0 => space.clone(),
            _ => return self.list(ui),
        };
        // The rows get what they need, but no more than half.
        let rows = (space.rows() + 1) as f32 * ROW + 6.0;
        let list = place.with_max_y(place.top() + rows.min(place.height() * 0.45));
        // What isn't on the map isn't explained either.
        let is_heat = self.settings.is_heat();
        let blocks = space.map(place.with_min_y(list.bottom() + LEGEND));
        let has: HashSet<usize> =
            solid(&blocks, &space).map(|block| color_of(ui, &space, block.at, is_heat).0).collect();
        let (legend, pointed) = draw_legend(ui, Rect::from_min_max(list.left_bottom(), place.max), is_heat, &has);
        let map = Rect::from_min_max(legend.left_bottom(), place.max - vec2(0.0, 4.0));
        ui.scope_builder(egui::UiBuilder::new().max_rect(list).id_salt("list"), |ui| {
            ui.set_clip_rect(list.intersect(ui.clip_rect()));
            self.list(ui);
        });
        self.draw_map(ui, map, &space, pointed);
    }

    /// Instead of the list, if nothing could be added up.
    fn why_not(&mut self, ui: &mut Ui, error: &str) {
        ui.add_space(60.0);
        ui.vertical_centered(|ui| {
            ui.set_max_width(460.0);
            ui.add(egui::Label::new(egui::RichText::new(error).size(15.0)).wrap());
            ui.add_space(8.0);
            let can_update = cfg!(windows) && error == TOO_OLD && self.can(Do::SetUp);
            if can_update && ui.button("Update search").clicked() {
                self.pending = Some(Do::SetUp);
            }
        });
    }

    fn draw_map(&mut self, ui: &mut Ui, place: Rect, space: &Arc<Space>, pointed: Option<usize>) {
        let colors = palette(ui);
        ui.painter().rect_filled(place, 8.0, colors.hover);
        let blocks = space.map(place);
        let response = ui.interact(place, ui.scope_id().with("map"), Sense::CLICK);
        response.widget_info(|| {
            WidgetInfo::labeled(egui::Role::Image, true, "Map of what takes space. The list has the same as text.")
        });
        let selected: Vec<_> = self.selection.rows().map(|row| space.path_of_row(row)).collect();
        let is_selected =
            |block: &Block| block.depth == 0 && !selected.is_empty() && selected.contains(&space.path(block.at));
        let is_heat = self.settings.is_heat();
        for (at, block) in blocks.iter().enumerate() {
            let share = space.share(block.at);
            let name = name_of_share(&share.name);
            // Small ones would lose their corners, and with them most of their colour.
            let round = (block.place.size().min_elem() / 6.0).min(4.0);
            if !is_solid(&blocks, at, space) {
                let fill = if block.depth.is_multiple_of(2) { colors.line } else { colors.side };
                ui.painter().rect_filled(block.place, round, fill);
            } else {
                let mut content = block.place;
                if block.has_title {
                    ui.painter().rect_filled(content, round, colors.line);
                    content.min.y += TITLE;
                }
                let (number, mut color) = color_of(ui, space, block.at, is_heat);
                if block.is_rest && !is_heat {
                    // Most likely the same as what is listed next to it.
                    color = color.lerp_to_gamma(colors.line, 0.55);
                }
                if pointed.is_some_and(|pointed| pointed != number) {
                    color = color.lerp_to_gamma(colors.line, 0.8);
                }
                ui.painter().rect_filled(content, round, color);
            }
            if block.has_title {
                let title = block.place.with_max_y(block.place.top() + TITLE);
                let sides = (title.left() + 5.0, title.right() - 4.0);
                let size = text::size(share.used);
                let is_wide = title.width() > 150.0;
                let end = if is_wide { sides.1 - 58.0 } else { sides.1 };
                small_line(ui, title, (sides.0, end), name, colors.ink, false);
                if is_wide {
                    small_line(ui, title, sides, size, colors.muted, true);
                }
            }
        }
        // On top, because what is inside comes later.
        for block in blocks.iter().filter(|block| is_selected(block)) {
            ui.painter().rect_stroke(block.place, 4.0, egui::Stroke::new(2.5, colors.accent), egui::StrokeKind::Inside);
        }
        let Some(block) = response.hover_pos().and_then(|at| block_at(&blocks, at)) else { return };
        ui.painter().rect_stroke(block.place, 3.0, egui::Stroke::new(2.0, colors.ink), egui::StrokeKind::Inside);
        let share = space.share(block.at);
        let path = space.path(block.at);
        let row = space.row_around(block.at);
        let what = if block.is_rest {
            "smaller files in this folder".to_owned()
        } else if share.is_dir {
            files(share.files)
        } else {
            let icon = icons::of_file(&name_of_share(&share.name));
            let group = space.group(block.at);
            match icon {
                Icon::File => Group::ALL.iter().find(|(one, _)| *one == group).map_or("File", |(_, name)| name),
                icon => icons::kind(icon),
            }
            .to_owned()
        };
        let several = ui.input(|input| input.modifiers.shift || input.modifiers.command);
        if response.double_clicked() && !several {
            if share.is_dir {
                self.open(Some(path), None);
            } else if block.depth > 0
                && let Some(folder) = path.parent()
            {
                // To the file, but it isn't opened: from here it is hard to see what it is.
                self.open(Some(folder.to_owned()), Some(path.clone()));
            }
            ui.ctx().request_repaint();
        } else if (response.clicked() || response.secondary_clicked())
            && let Some(row) = row
        {
            self.leave_text(ui.ctx());
            self.is_typing = false;
            self.seek = None;
            self.hint = None;
            self.naming = None;
            if response.clicked() && several {
                self.selection.toggle(row);
            } else if response.clicked() || !self.selection.contains(row) {
                self.selection.only(row);
            }
            self.reveal = Some(None);
            ui.ctx().request_repaint();
        } else {
            let text = format!("{}\n{}, {what}", path.display(), text::size(share.used));
            response.on_hover_ui_at_pointer(|ui| {
                ui.set_max_width(460.0);
                ui.label(text);
            });
        }
    }
}

/// The height of a line of the legend.
const LEGEND: f32 = 22.0;

/// Whether a block has one colour: a file, or a folder where nothing inside is large enough to be drawn.
fn is_solid(blocks: &[Block], at: usize, space: &Space) -> bool {
    let block = &blocks[at];
    !space.share(block.at).is_dir
        || block.is_rest
        || blocks.get(at + 1).is_none_or(|next| next.depth <= blocks[at].depth)
}

fn solid<'a>(blocks: &'a [Block], space: &'a Space) -> impl Iterator<Item = &'a Block> {
    (0..blocks.len()).filter(|at| is_solid(blocks, *at, space)).map(|at| &blocks[at])
}

/// What the colours mean, on as many lines as it takes. Returns its place, and which one the mouse is on.
fn draw_legend(ui: &Ui, place: Rect, is_heat: bool, has: &HashSet<usize>) -> (Rect, Option<usize>) {
    let colors = palette(ui);
    let names: Vec<_> = match is_heat {
        true => HEAT_NAMES.iter().zip(colors.heat).enumerate().map(|(at, (name, color))| (at, *name, color)).collect(),
        false => Group::ALL.iter().map(|(at, name)| (*at as usize, *name, colors.groups[*at as usize])).collect(),
    };
    let mut at = place.left_top() + vec2(4.0, 0.0);
    let mut pointed = None;
    // Sizes are a scale, so all of it is shown.
    for (number, name, color) in names.into_iter().filter(|(number, ..)| is_heat || has.contains(number)) {
        let name = ui.painter().layout_no_wrap(name.into(), FontId::proportional(12.0), colors.muted);
        let width = name.size().x + 30.0;
        if at.x + width > place.right() && at.x > place.left() + 4.0 {
            at = pos2(place.left() + 4.0, at.y + LEGEND);
        }
        let item = Rect::from_min_size(at, vec2(width, LEGEND));
        if ui.interact(item, ui.scope_id().with(("legend", number)), Sense::HOVER).hovered() {
            pointed = Some(number);
        }
        let mark = Rect::from_center_size(pos2(at.x + 5.0, item.center().y), vec2(10.0, 10.0));
        ui.painter().rect_filled(mark, 3.0, color);
        ui.painter().galley(pos2(at.x + 16.0, item.center().y - name.size().y / 2.0), name, colors.muted);
        at.x += width;
    }
    (Rect::from_min_max(place.min, pos2(place.right(), at.y + LEGEND)), pointed)
}

/// Like `line`, but smaller.
fn small_line(ui: &Ui, row: Rect, (left, right): (f32, f32), text: String, color: Color32, to_the_right: bool) {
    let mut job = LayoutJob::simple_singleline(text, FontId::proportional(12.0), color);
    job.wrap = TextWrapping::truncate_at_width((right - left).max(0.0));
    let text = ui.painter().layout_job(job);
    let x = if to_the_right { right - text.size().x } else { left };
    ui.painter().galley(pos2(x, row.center().y - text.size().y / 2.0), text, color);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ggb_service::protocol::Share;

    #[test]
    fn says_what_was_counted() {
        let share =
            Share { parent: None, name: Vec::new(), size: 9, used: 5 << 30, files: 1234, modified: 0, is_dir: true };
        let path = PathBuf::from(if cfg!(windows) { r"C:\" } else { "/" });
        let space = |is_on_drive| Space::new(Some(path.clone()), vec![share.clone()], is_on_drive);
        let drive = |all: u64| [Drive { path: path.clone(), name: "C:".into(), space: Some((1 << 30, all << 30)) }];
        assert!(describe(&space(true), &[]).starts_with("5.0 GB in 1,234 files, listing the 0 largest"));
        assert!(!describe(&space(true), &drive(6)).contains("Another"));
        assert!(describe(&space(true), &drive(20)).contains("Another 14 GB is in use"));
        assert!(describe(&space(false), &[]).contains("can differ"));
        assert_eq!([0.0, 0.004, 0.014, 1.0].map(percent), ["0 %", "< 1 %", "1 %", "100 %"]);
    }
}
