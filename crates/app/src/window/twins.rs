//! The view with files that have the same content. While it is open, nothing can happen to the list that it covers.

use super::*;
use crate::picker::Picking;
use crate::twins::list::{Keep, List, Row as Line};
use crate::twins::{Finder, Progress, Wish};

/// Bytes, and how the choice is called. Short, because they stand in one line.
const SMALLEST: [(u64, &str); 4] = [(1, "Any"), (1 << 20, "1 MB"), (10 << 20, "10 MB"), (100 << 20, "100 MB")];
/// How often to show how far it is. Each time takes a little from reading.
const SHOW: Duration = Duration::from_millis(100);
/// The place of the box in a line.
const TICK: f32 = 18.0;

pub(super) struct Twins {
    wish: Wish,
    finder: Finder,
    progress: Progress,
    pub(super) list: List,
    at: Option<Line>,
    pub(super) is_shown: bool,
    /// The folder of a file that was shown there. From it, the same key leads back.
    left_to: Option<PathBuf>,
    /// The drives that were there last.
    drives: Vec<PathBuf>,
    /// Whether to scroll to the line.
    reveal: bool,
    /// Where the list is scrolled to, and its height.
    view: (f32, f32),
    picking: Picking,
}

/// What the next search looks for.
#[derive(Clone, Copy)]
pub(super) struct Options {
    smallest: u64,
    with_system: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { smallest: 1 << 20, with_system: false }
    }
}

impl Twins {
    /// What is selected, if it is a file.
    fn file(&self) -> Option<&crate::twins::Twin> {
        match self.at? {
            Line::File(group, at) => Some(self.list.file(group, at)),
            Line::Group(_) => None,
        }
    }

    fn describe(&self) -> String {
        let Progress { files, done, read, is_comparing, is_finished, is_stopped, problem, .. } = &self.progress;
        if let Some(problem) = problem {
            return problem.clone();
        }
        if !is_comparing && !is_finished {
            return "Looking for files of the same size…".into();
        }
        let groups = self.list.groups() as u64;
        let mut line = String::new();
        let (ticked, bytes) = self.list.ticked();
        if ticked > 0 {
            line = format!("{} ticked, which frees {}. ", space::files(ticked as u64), text::size(bytes));
        }
        if !is_finished {
            line += &format!(
                "Compared {} of {}, the largest first, {} read. ",
                text::count(*done),
                space::files(*files),
                text::size(*read)
            );
        } else if *is_stopped {
            line += "Stopped, so there may be more. ";
        }
        line += &match groups {
            0 if *is_finished => "No duplicates found.".into(),
            0 => String::new(),
            1 => format!("1 group of duplicates, {} can be freed.", text::size(self.list.gain())),
            _ => {
                format!("{} groups of duplicates, {} can be freed.", text::count(groups), text::size(self.list.gain()))
            }
        };
        line.trim_end().into()
    }

    /// Everything that wasn't compared.
    fn left_out(&self) -> Option<String> {
        let skipped = &self.progress.skipped;
        let parts: Vec<_> = [
            (skipped.unreadable, "that can't be read"),
            (skipped.cloud, "that are only in the cloud"),
            (skipped.changed, "that changed meanwhile"),
            (skipped.system, "in folders of the system and of programs"),
            (skipped.too_many, "smaller ones, because there are too many"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{} {what}", text::count(count)))
        .collect();
        let mut line = if parts.is_empty() { String::new() } else { format!("Not compared: {}.", parts.join(", ")) };
        if skipped.missing_drives > 0 {
            line += " Some drives aren't ready yet.";
        }
        Some(line.trim().to_owned()).filter(|line| !line.is_empty())
    }
}

impl Window {
    pub fn has_twins_open(&self) -> bool {
        self.twins.as_ref().is_some_and(|twins| twins.is_shown)
    }

    /// The groups that were found.
    pub fn twins(&mut self) -> Option<&mut List> {
        self.twins.as_mut().map(|twins| &mut twins.list)
    }

    /// The file that the keys have reached.
    pub fn selected_twin_path(&self) -> Option<PathBuf> {
        self.selected_twin().map(|(_, path)| path)
    }

    /// Whether everything is compared.
    pub fn has_all_twins(&self) -> bool {
        self.twins.as_ref().is_some_and(|twins| twins.progress.is_finished)
    }

    /// What this view allows, or nothing if it isn't open. Most actions are about the list that it covers.
    pub(super) fn twins_can(&self, action: Do) -> Option<bool> {
        let twins = self.twins.as_ref().filter(|twins| twins.is_shown)?;
        match action {
            Do::Open | Do::ShowInFolder => Some(twins.file().is_some()),
            Do::Delete | Do::DeleteForGood => Some(!self.actions.busy() && twins.list.ticked().0 > 0),
            Do::Twins | Do::Refresh => Some(true),
            Do::OpenOutside
            | Do::OpenWith
            | Do::OpenInTab
            | Do::Cut
            | Do::Copy
            | Do::CopyPath
            | Do::Paste
            | Do::CopyAcross
            | Do::MoveAcross
            | Do::Extract
            | Do::ExtractTo
            | Do::ExtractAll
            | Do::Compress
            | Do::NewFolder
            | Do::Rename
            | Do::PinThis
            | Do::Terminal
            | Do::Properties
            | Do::SaveSearch
            | Do::SelectAll
            | Do::SortName
            | Do::SortSize
            | Do::SortDate => Some(false),
            _ => None,
        }
    }

    /// Does what means something else here. Returns whether it did.
    pub(super) fn run_in_twins(&mut self, action: Do, ctx: &egui::Context) -> bool {
        let Some(twins) = self.twins.as_mut().filter(|twins| twins.is_shown) else { return false };
        match action {
            Do::Open => {
                if let Some(path) = twins.file().map(|file| file.path.clone()) {
                    self.open_file(path, ctx);
                }
            }
            Do::ShowInFolder => {
                if let Some(path) = twins.file().map(|file| file.path.clone()) {
                    twins.left_to = path.parent().map(Path::to_owned);
                    self.open(path.parent().map(Path::to_owned), Some(path));
                    self.hide_twins();
                    self.hint = Some("Press F8 to go back to the duplicates.".into());
                }
            }
            Do::Delete => self.delete_twins(false, ctx),
            Do::DeleteForGood => self.delete_twins(true, ctx),
            Do::Refresh => self.find_twins(ctx),
            _ => return false,
        }
        true
    }

    /// Opens or closes the view. After closing it, nothing is kept. After going somewhere else, it can be opened again
    /// as it was, or a slip of the finger would throw away a long search.
    pub(super) fn change_twins(&mut self, ctx: &egui::Context) {
        let place = self.place.clone();
        self.hint = None;
        match &mut self.twins {
            Some(twins) if twins.is_shown => self.close_twins(),
            Some(twins) if twins.left_to.is_some() && twins.left_to == place || twins.wish.place == place => {
                (twins.is_shown, twins.left_to) = (true, None);
                let paths: Vec<_> = twins.file().map(|file| file.path.clone()).into_iter().collect();
                let ctx = ctx.clone();
                twins.list.look_again(&paths, move || ctx.request_repaint());
            }
            _ => {
                self.twins = None;
                self.start_twins(place, ctx);
            }
        }
    }

    fn start_twins(&mut self, place: Option<PathBuf>, ctx: &egui::Context) {
        let Options { smallest, with_system } = self.twin_options;
        let wish = Wish { place, smallest, with_system };
        let ready = ctx.clone();
        let finder = Finder::start(wish.clone(), self.source.clone(), self.known_twins.clone(), move || {
            ready.request_repaint_after(SHOW);
        });
        self.naming = None;
        self.twins = Some(Twins {
            wish,
            finder,
            progress: Progress::default(),
            list: List::default(),
            at: None,
            is_shown: true,
            left_to: None,
            drives: Vec::new(),
            reveal: false,
            view: (0.0, 0.0),
            picking: Picking::default(),
        });
    }

    /// The same once more, with what is chosen now.
    fn find_twins(&mut self, ctx: &egui::Context) {
        if let Some(twins) = self.twins.take() {
            self.hint = None;
            self.start_twins(twins.wish.place, ctx);
        }
    }

    fn close_twins(&mut self) {
        self.twins = None;
        // A search that is about to stop may still hold the old one, but not for long.
        self.known_twins = Default::default();
    }

    pub(super) fn hide_twins(&mut self) {
        if let Some(twins) = &mut self.twins {
            twins.is_shown = false;
        }
    }

    /// After something was deleted or came back.
    pub(super) fn look_at_twins(&mut self, paths: &[PathBuf]) {
        if let Some(twins) = &mut self.twins {
            let ctx = self.ctx.clone();
            twins.list.look_again(paths, move || ctx.request_repaint());
        }
    }

    /// These have other names now.
    pub(super) fn rename_twins(&mut self, ways: &[(PathBuf, PathBuf)]) {
        if let Some(twins) = &mut self.twins {
            let paths = twins.list.rename(|path| sides::follow_all(path, ways));
            let ctx = self.ctx.clone();
            twins.list.look_again(&paths, move || ctx.request_repaint());
        }
    }

    pub(super) fn follow_twins(&mut self) {
        if self.twins.is_none() {
            return;
        }
        let drives: Vec<_> = self.drives.list().iter().map(|drive| drive.path.clone()).collect();
        let Some(twins) = &mut self.twins else { return };
        if twins.drives != drives {
            let gone: Vec<_> = twins.drives.iter().filter(|drive| !drives.contains(drive)).cloned().collect();
            let back = drives.iter().filter(|drive| !twins.drives.contains(drive)).cloned();
            let paths = twins.list.below(&gone.into_iter().chain(back).collect::<Vec<_>>());
            twins.drives = drives;
            let ctx = self.ctx.clone();
            twins.list.look_again(&paths, move || ctx.request_repaint());
        }
        // In this order, or the last ones could be missed.
        twins.progress = twins.finder.progress();
        twins.list.add(twins.finder.take());
        let was_at = twins.at.and_then(|at| twins.list.rows().iter().position(|row| *row == at));
        if twins.list.follow()
            && let Some(was_at) = was_at
        {
            // If it is gone, the keys go on from about the same place.
            let rows = twins.list.rows();
            twins.at = twins.at.filter(|at| rows.contains(at)).or(rows.get(was_at.min(rows.len().max(1) - 1)).copied());
        }
        let (mut folder, mut problem) = (String::new(), None);
        if twins.picking.take(&mut folder, &mut problem) {
            if !folder.is_empty() {
                self.tick_twins(&Keep::In(folder.into()));
            } else if problem.is_some() {
                self.hint = problem;
            }
        }
    }

    fn tick_twins(&mut self, keep: &Keep) {
        let Some(twins) = &mut self.twins else { return };
        let unclear = twins.list.tick_all_but(keep);
        self.hint = (unclear > 0).then(|| {
            let why = match keep {
                Keep::Oldest | Keep::Newest => "several copies have the same date",
                Keep::In(_) => "none or several copies are in that folder",
            };
            let groups =
                if unclear == 1 { "1 group".into() } else { format!("{} groups", text::count(unclear as u64)) };
            let (ticked, bytes) = twins.list.ticked();
            format!(
                "Ticked {}, {}. Nothing in {groups}, because {why}.",
                space::files(ticked as u64),
                text::size(bytes)
            )
        });
    }

    pub(super) fn tick_for_picture(&mut self) {
        self.tick_twins(&Keep::Oldest);
        if let Some(twins) = &mut self.twins {
            twins.at = twins.list.rows().get(1).copied();
        }
    }

    fn toggle_twin(&mut self, group: usize, at: usize) {
        if let Some(twins) = &mut self.twins {
            self.hint = twins.list.toggle(group, at).err().map(Into::into);
        }
    }

    fn delete_twins(&mut self, for_good: bool, ctx: &egui::Context) {
        let Some(twins) = self.twins.as_ref().filter(|_| !self.actions.busy()) else { return };
        let (guard, chosen) = twins.list.to_delete(for_good);
        self.problems.clear();
        self.hint = chosen.is_empty().then(|| "Tick the copies to delete first, with a click or the Space key.".into());
        self.actions.delete_twins(guard, chosen, for_good, ctx);
    }

    /// The line at the bottom.
    pub(super) fn twins_status(&self) -> Option<String> {
        self.twins.as_ref().filter(|twins| twins.is_shown).map(Twins::describe)
    }

    /// What the panel on the right is about.
    pub(super) fn selected_twin(&self) -> Option<(About, PathBuf)> {
        let twins = self.twins.as_ref().filter(|twins| twins.is_shown)?;
        let file = twins.file()?;
        let size = file.state.content.map_or(0, |(size, _)| size);
        let about = About {
            name: name_of(&file.path),
            folder: file.path.parent().map(|folder| folder.display().to_string()).unwrap_or_default(),
            size: text::size(size),
            modified: file.modified.map(process::local_time),
            is_dir: false,
            hidden: false,
            is_top: false,
            spoken: String::new(),
            version: (size, file.modified),
            part: None,
        };
        Some((about, file.path.clone()))
    }

    /// The keys that the list would get otherwise.
    pub(super) fn twins_keys(&mut self, ui: &mut Ui) {
        let new = |ui: &Ui, key| ui.input(|input| input.events.iter().any(|event| is_new_press(event, key)));
        let Some(twins) = &mut self.twins else { return };
        let rows = twins.list.rows();
        let page = ((twins.view.1 / ROW) as isize - 1).max(1);
        let step = ui.input_mut(|input| {
            let mut count = |key| input.count_and_consume_key(Modifiers::NONE, key) as isize;
            count(Key::ArrowDown) - count(Key::ArrowUp) + (count(Key::PageDown) - count(Key::PageUp)) * page
        });
        if step != 0 && !rows.is_empty() {
            let now = twins.at.and_then(|at| rows.iter().position(|row| *row == at)).map_or(-1, |at| at as isize);
            twins.at = Some(rows[(now + step).clamp(0, rows.len() as isize - 1) as usize]);
            twins.reveal = true;
            self.hint = None;
        }
        let at = twins.at;
        let is_free = self.text.is_empty();
        let pressed = new(ui, Key::Space);
        if is_free && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Space)) {
            // Or it would also be typed.
            take_event(ui, |event| matches!(event, egui::Event::Text(text) if text == " "));
            match at {
                Some(Line::File(group, at)) if pressed => self.toggle_twin(group, at),
                _ => {}
            }
        }
        let ctx = ui.ctx().clone();
        let pressed = new(ui, Key::Enter);
        if ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Enter)) && pressed {
            self.run(Do::ShowInFolder, &ctx);
        }
        if ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter)) && pressed {
            self.run(Do::Open, &ctx);
        }
        // On Windows, egui makes "cut" of Shift+Delete (egui-winit 0.38.1).
        let shift = ui.input(|input| input.modifiers.shift_only());
        let plain = ui.input(|input| input.modifiers.is_none());
        let pressed = new(ui, Key::Delete);
        let is_cut = take_event(ui, |event| matches!(event, egui::Event::Cut)) && shift;
        if ui.input_mut(|input| input.consume_key(Modifiers::SHIFT, Key::Delete)) && pressed && shift || is_cut {
            self.delete_twins(true, &ctx);
        } else if ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Delete)) && pressed && plain {
            self.delete_twins(false, &ctx);
        }
        let pressed = new(ui, Key::Z);
        if is_free && ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::Z)) && pressed && !shift {
            self.undo(&ctx);
        }
        if ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            self.close_twins();
        }
    }

    pub(super) fn draw_twins(&mut self, ui: &mut Ui) {
        let colors = palette(ui);
        let small = |text: &str| egui::RichText::new(text).size(13.0);
        let ctx = ui.ctx().clone();
        let picker = self.picker.clone();
        let is_busy = self.actions.busy();
        let mut options = self.twin_options;
        let Some(twins) = &mut self.twins else { return };
        let (mut action, mut keep, mut again, mut untick) = (None, None, false, false);
        let place = twins.wish.place.as_deref().map_or("all built-in drives".into(), short_name);

        ui.horizontal_wrapped(|ui| {
            ui.add_space(GAP);
            let title = format!("Duplicate files in {place}");
            ui.label(egui::RichText::new(title).font(theme::strong(TEXT)).color(colors.ink));
            ui.add_space(8.0);
            if ui.button(small("Show the files")).on_hover_text("F8").clicked() {
                action = Some(Do::Twins);
            }
            if twins.progress.is_finished {
                again = ui.button(small("Search again")).on_hover_text("F5").clicked();
            } else if ui.button(small("Stop")).on_hover_text("Keeps what was found").clicked() {
                twins.finder.stop();
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.add_space(GAP);
            ui.label(small("Smallest size").color(colors.muted));
            for (size, name) in SMALLEST {
                if ui
                    .selectable_label(options.smallest == size, small(name))
                    .on_hover_text("The smallest files to compare")
                    .clicked()
                    && options.smallest != size
                {
                    (options.smallest, again) = (size, true);
                }
            }
            ui.add_space(8.0);
            let system = ui.selectable_label(options.with_system, small("Also system and programs"));
            if system.on_hover_text("Shows copies in their folders. They can't be ticked.").clicked() {
                (options.with_system, again) = (!options.with_system, true);
            }
        });
        if let Some(line) = twins.left_out() {
            ui.horizontal(|ui| {
                ui.add_space(GAP);
                let label = ui.add(egui::Label::new(small(&line).color(colors.muted)).truncate());
                let names = &twins.progress.skipped.names;
                if !names.is_empty() {
                    label.on_hover_text(names.iter().take(20).cloned().collect::<Vec<_>>().join("\n"));
                }
            });
        }
        let (ticked, _) = twins.list.ticked();
        ui.horizontal_wrapped(|ui| {
            ui.add_space(GAP);
            let is_ready = twins.list.groups() > 0 && !is_busy;
            ui.add_enabled_ui(is_ready, |ui| {
                ui.menu_button(small("Tick all but one"), |ui| {
                    ui.set_min_width(230.0);
                    ui.label(small("Which one stays?").color(colors.muted));
                    if ui.button("The oldest").clicked() {
                        keep = Some(Keep::Oldest);
                    }
                    if ui.button("The newest").clicked() {
                        keep = Some(Keep::Newest);
                    }
                    let folder = twins.file().and_then(|file| file.path.parent()).map(Path::to_owned);
                    if let Some(folder) = folder
                        && ui.button(format!("The one in “{}”", short_name(&folder))).clicked()
                    {
                        keep = Some(Keep::In(folder));
                    }
                    if ui.button("The one in a folder…").clicked() {
                        twins.picking.open(&ctx, &picker, "", twins.wish.place.as_deref());
                        ui.close();
                    }
                });
            });
            untick = ui.add_enabled(ticked > 0 && !is_busy, Button::new(small("Take all ticks away"))).clicked();
            ui.add_space(8.0);
            let bin = Button::new(small(&format!("Move ticked to the {TRASH}")));
            if ui.add_enabled(ticked > 0 && !is_busy, bin).on_hover_text("Del").clicked() {
                action = Some(Do::Delete);
            }
            let for_good = Button::new(small("Delete permanently…").color(colors.red));
            if ui.add_enabled(ticked > 0 && !is_busy, for_good).on_hover_text("Shift+Del").clicked() {
                action = Some(Do::DeleteForGood);
            }
        });
        ui.add_space(4.0);

        let clicked = draw_rows(ui, twins, is_busy);
        self.twin_options = options;
        match clicked {
            Some(Clicked::Tick(group, at)) => self.toggle_twin(group, at),
            Some(Clicked::Do(one)) => action = Some(one),
            None => {}
        }
        if untick && let Some(twins) = &mut self.twins {
            twins.list.untick();
            self.hint = None;
        }
        if let Some(keep) = keep {
            self.tick_twins(&keep);
        }
        if again {
            self.find_twins(&ctx);
        } else if action.is_some() {
            self.pending = action;
        }
    }
}

enum Clicked {
    Tick(usize, usize),
    Do(Do),
}

fn draw_rows(ui: &mut Ui, twins: &mut Twins, is_busy: bool) -> Option<Clicked> {
    let colors = palette(ui);
    let mut clicked = None;
    if twins.list.rows().is_empty() {
        ui.add_space(24.0);
        ui.vertical_centered(|ui| {
            let words = match &twins.progress {
                Progress { problem: Some(problem), .. } => problem,
                Progress { is_finished: true, .. } => "No duplicates found.",
                _ => "The largest files come first, so the first groups here free the most.",
            };
            ui.label(egui::RichText::new(words).color(colors.muted));
        });
        return None;
    }
    let mut area = ScrollArea::vertical().id_salt("twins").auto_shrink(false);
    if std::mem::take(&mut twins.reveal)
        && let Some(at) = twins.at.and_then(|at| twins.list.rows().iter().position(|row| *row == at))
    {
        let (top, height) = (at as f32 * ROW, twins.view.1);
        let from = if top < twins.view.0 { top } else { twins.view.0.max(top + ROW - height) };
        area = area.vertical_scroll_offset(from.max(0.0));
    }
    ui.spacing_mut().item_spacing.y = 0.0;
    let count = twins.list.rows().len();
    let now = now();
    let output = area.show_rows(ui, ROW, count, |ui, range| {
        for row in range {
            let (place, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::hover());
            let line = twins.list.rows()[row];
            let is_selected = twins.at == Some(line);
            let response = ui.interact(place, ui.scope_id().with(("twin", row)), Sense::CLICK);
            if is_selected {
                // The keys go to the search box, so a screen reader has to be told where they are.
                ui.ctx()
                    .accesskit_node_builder(search_id(), |node| node.set_active_descendant(response.id.accesskit_id()));
            }
            if is_selected {
                ui.painter().rect_filled(place, 8.0, colors.selected);
            } else if response.hovered() {
                ui.painter().rect_filled(place, 8.0, colors.hover);
            }
            match line {
                Line::Group(group) => draw_group(ui, place, &twins.list, group, &response, is_selected),
                Line::File(group, at) => {
                    let tick = draw_file(ui, place, &twins.list, (group, at), now, &response);
                    let is_on_tick = response.interact_pointer_pos().is_some_and(|at| tick.expand(7.0).contains(at));
                    if response.clicked() && is_on_tick && !is_busy {
                        clicked = Some(Clicked::Tick(group, at));
                    } else if response.double_clicked() {
                        clicked = Some(Clicked::Do(Do::Open));
                    }
                    response.context_menu(|ui| {
                        twins.at = Some(line);
                        for action in [Do::Open, Do::ShowInFolder] {
                            let (name, key) = commands::about(action);
                            if ui.add(Button::new(name).shortcut_text(key)).clicked() {
                                clicked = Some(Clicked::Do(action));
                                ui.close();
                            }
                        }
                    });
                }
            }
            if response.clicked() {
                twins.at = Some(line);
            }
        }
    });
    twins.view = (output.state.clamped_offset().y, output.inner_rect.height());
    clicked
}

fn draw_group(ui: &Ui, place: Rect, list: &List, group: usize, response: &egui::Response, is_selected: bool) {
    let colors = palette(ui);
    let (count, gain) = list.about(group);
    let about = list.group(group);
    let mut words = format!("{count} copies, {} each", text::size(about.size));
    words += &match gain {
        0 => ", nothing can be freed".into(),
        _ if about.shares => format!(", up to {} can be freed", text::size(gain)),
        _ => format!(", {} can be freed", text::size(gain)),
    };
    let mut notes = Vec::new();
    if about.is_on_several_drives() {
        notes.push("On different drives, so one may be your backup");
    }
    let is_risky = list.keeps_only_removable(group);
    if is_risky {
        notes.push("The copy that stays is on a removable drive");
    }
    let notes = notes.join(". ");
    let spoken = if notes.is_empty() { words.clone() } else { format!("{words}. {notes}") };
    response.widget_info(|| WidgetInfo::selected(egui::Role::ListBoxOption, true, is_selected, &spoken));
    ui.painter().hline(place.x_range(), place.top(), egui::Stroke::new(1.0, colors.line));
    let text = ui.painter().layout_no_wrap(words, theme::strong(TEXT), colors.ink);
    let width = text.size().x;
    let at = Align2::LEFT_CENTER.anchor_size(pos2(place.left() + GAP, place.center().y), text.size());
    ui.painter().galley(at.min, text, colors.ink);
    let color = if is_risky { colors.red } else { colors.muted };
    line(ui, place, (at.left() + width + 20.0, place.right() - GAP), notes, color, true);
}

/// Returns where the box for the tick is.
fn draw_file(
    ui: &Ui,
    place: Rect,
    list: &List,
    (group, at): (usize, usize),
    now: i64,
    response: &egui::Response,
) -> Rect {
    let colors = palette(ui);
    let file = list.file(group, at);
    let (is_ticked, stays) = (list.is_ticked(group, at), list.stays(group, at));
    let name = name_of(&file.path);
    let folder = file.path.parent().map(|folder| folder.display().to_string()).unwrap_or_default();
    let modified = file.modified.map(process::local_time);
    let note = match () {
        () if file.is_system => "Needed",
        () if !file.may_go() => "Locked",
        () if stays => "Stays",
        () if file.state.names > 1 => "No gain",
        () if is_ticked => "Goes",
        () => "",
    };
    let why = match () {
        () if file.is_system => "In a folder of the system or of a program, which may need its own copy.",
        () if !file.may_go() => "This drive can't say which file is which.",
        () if file.state.names > 1 => "This file has other names elsewhere, so deleting this one frees nothing.",
        () => "",
    };
    response.widget_info(|| {
        let date = modified.map(text::date).unwrap_or_default();
        let parts = [&*name, &format!("in {folder}"), &date, note, why];
        let spoken = parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(", ");
        WidgetInfo::selected(egui::Role::CheckBox, file.may_go(), is_ticked, spoken)
    });
    let tick = Rect::from_center_size(pos2(place.left() + GAP + TICK, place.center().y), vec2(TICK, TICK));
    if is_ticked {
        ui.painter().rect_filled(tick, 5.0, colors.accent);
        let points = [vec2(-4.5, 0.0), vec2(-1.2, 3.5), vec2(4.8, -3.8)].map(|part| tick.center() + part);
        ui.painter().line(points.to_vec(), egui::Stroke::new(2.0, colors.back));
    } else {
        let color = if file.may_go() { colors.muted } else { colors.line };
        ui.painter().rect_stroke(tick, 5.0, egui::Stroke::new(1.3, color), egui::StrokeKind::Inside);
    }
    if !why.is_empty() {
        response.clone().on_hover_text(why);
    }
    let space = Rect::from_min_max(pos2(tick.right() + 4.0, place.top()), place.max);
    let columns = Columns::new(space, true);
    let ink = if file.is_system { colors.muted } else { colors.ink };
    let (middle, left) = icons::beside(space, columns.name.0);
    icons::draw(ui.painter(), middle, 20.0, icons::of_file(&name), colors.muted, colors.soft);
    line(ui, place, (left, columns.name.1), name, ink, false);
    if let Some(column) = columns.folder {
        line(ui, place, column, shorten(ui, folder, column.1 - column.0), colors.muted, false);
    }
    let modified = modified.map(|modified| text::when(modified, now)).unwrap_or_default();
    line(ui, place, columns.date, modified, colors.muted, false);
    let color = if stays { colors.accent } else { colors.muted };
    line(ui, place, columns.size, note.into(), color, true);
    tick
}
