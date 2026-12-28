//! Everything that can be done, for the list of actions and the menus.

use super::*;
use crate::setup::Job;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Do {
    Open,
    OpenOutside,
    OpenWith,
    OpenInTab,
    ShowInFolder,
    Cut,
    Copy,
    CopyPath,
    Paste,
    CopyAcross,
    MoveAcross,
    Extract,
    ExtractTo,
    ExtractAll,
    Compress,
    NewFolder,
    Rename,
    Delete,
    DeleteForGood,
    PinThis,
    Terminal,
    Properties,
    Undo,
    Back,
    Forward,
    Up,
    Home,
    Refresh,
    Pin,
    NewTab,
    CloseTab,
    NextTab,
    Split,
    OtherSide,
    Grid,
    Preview,
    Space,
    Twins,
    Largest,
    SaveSearch,
    Heat,
    SelectAll,
    SortName,
    SortSize,
    SortDate,
    Look,
    Bin,
    ForgetOpened,
    SetUp,
    RemoveSearch,
    CheckUpdates,
    UpdatesOn,
    UpdatesOff,
    Shortcut,
    Help,
}

const ALL: [(Do, &str, &str); 55] = [
    (Do::Open, "Open", "Enter"),
    (Do::OpenOutside, "Open with its usual program", ""),
    (Do::OpenWith, "Open with…", ""),
    (Do::OpenInTab, "Open in a new tab", ""),
    (Do::ShowInFolder, "Show in its folder", "Ctrl+Enter"),
    (Do::Cut, "Cut", "Ctrl+X"),
    (Do::Copy, "Copy", "Ctrl+C"),
    (Do::CopyPath, "Copy path", "Ctrl+Shift+C"),
    (Do::Paste, "Paste", "Ctrl+V"),
    (Do::CopyAcross, "Copy to the other side", ""),
    (Do::MoveAcross, "Move to the other side", ""),
    (Do::Extract, "Extract here", ""),
    (Do::ExtractTo, "Extract to…", ""),
    (Do::ExtractAll, "Extract everything to…", ""),
    (Do::Compress, "Compress…", ""),
    (Do::NewFolder, "New folder", "Ctrl+Shift+N"),
    (Do::Rename, "Rename", "F2"),
    (Do::Delete, "Delete", "Del"),
    (Do::DeleteForGood, "Delete permanently…", "Shift+Del"),
    (Do::PinThis, "Pin to the side bar", ""),
    (Do::Terminal, "Open a terminal here", ""),
    (Do::Properties, "Properties", "Alt+Enter"),
    (Do::Undo, "Undo", "Ctrl+Z"),
    (Do::Back, "Go back", "Alt+Left"),
    (Do::Forward, "Go forward", "Alt+Right"),
    (Do::Up, "Go to the folder above", "Alt+Up"),
    (Do::Home, "Go to Home", ""),
    (Do::Refresh, "Refresh", "F5"),
    (Do::Pin, "Pin or unpin the open folder", "Ctrl+D"),
    (Do::NewTab, "New tab", "Ctrl+T"),
    (Do::CloseTab, "Close this tab", "Ctrl+W"),
    (Do::NextTab, "Next tab", "Ctrl+Tab"),
    (Do::Split, "Two folders side by side, on or off", "F4"),
    (Do::OtherSide, "Go to the other side", "F6"),
    (Do::Grid, "Show as grid or list", "Ctrl+G"),
    (Do::Preview, "Preview, on or off", "Ctrl+P"),
    (Do::Space, "Show what takes space, or the files", "F7"),
    (Do::Twins, "Find duplicate files here, or go back", "F8"),
    (Do::Largest, "Find the largest files here", ""),
    (Do::SaveSearch, "Save, rename or remove this search…", "Ctrl+S"),
    (Do::Heat, "Color the map by file size, or by type", ""),
    (Do::SelectAll, "Select everything", "Ctrl+A"),
    (Do::SortName, "Sort by name", "Ctrl+1"),
    (Do::SortSize, "Sort by size", "Ctrl+2"),
    (Do::SortDate, "Sort by date", "Ctrl+3"),
    (Do::Look, "Light or dark look", ""),
    (Do::Bin, "Open the Recycle Bin", ""),
    (Do::ForgetOpened, "Forget the recently opened files", ""),
    (Do::SetUp, "Set up or update search", ""),
    (Do::RemoveSearch, "Remove search from this PC", ""),
    (Do::CheckUpdates, "Check for updates", ""),
    (Do::UpdatesOn, "Turn on automatic update checks", ""),
    (Do::UpdatesOff, "Turn off automatic update checks", ""),
    (Do::Shortcut, "Search from anywhere…", ""),
    (Do::Help, "Tour and keyboard shortcuts", "F1"),
];

/// The menu of a file, in groups.
const MENU: [&[Do]; 7] = [
    &[Do::Open, Do::OpenOutside, Do::OpenWith, Do::OpenInTab, Do::ShowInFolder],
    &[Do::Extract, Do::ExtractTo, Do::Compress],
    &[Do::Cut, Do::Copy, Do::CopyPath, Do::Paste],
    &[Do::CopyAcross, Do::MoveAcross],
    &[Do::Rename, Do::Delete, Do::DeleteForGood],
    &[Do::PinThis, Do::Terminal],
    &[Do::Properties],
];

/// That of the space next to the files.
const EMPTY_MENU: [&[Do]; 4] = [
    &[Do::NewFolder, Do::Paste, Do::ExtractAll],
    &[Do::SelectAll, Do::Refresh],
    &[Do::Space, Do::Twins, Do::Pin, Do::CopyPath, Do::Terminal],
    &[Do::Properties],
];

/// Those that work everywhere, with their keys.
const KEYS: [(Modifiers, Key, Do); 16] = [
    (Modifiers::ALT, Key::Enter, Do::Properties),
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::C, Do::CopyPath),
    (Modifiers::COMMAND.plus(Modifiers::SHIFT), Key::N, Do::NewFolder),
    (Modifiers::COMMAND, Key::T, Do::NewTab),
    (Modifiers::COMMAND, Key::W, Do::CloseTab),
    (Modifiers::COMMAND, Key::Tab, Do::NextTab),
    (Modifiers::COMMAND, Key::G, Do::Grid),
    (Modifiers::COMMAND, Key::P, Do::Preview),
    (Modifiers::NONE, Key::F1, Do::Help),
    (Modifiers::NONE, Key::F4, Do::Split),
    (Modifiers::NONE, Key::F5, Do::Refresh),
    (Modifiers::NONE, Key::F6, Do::OtherSide),
    (Modifiers::NONE, Key::F7, Do::Space),
    (Modifiers::NONE, Key::F8, Do::Twins),
    (Modifiers::COMMAND, Key::D, Do::Pin),
    (Modifiers::COMMAND, Key::S, Do::SaveSearch),
];

/// The open list of actions.
#[derive(Default)]
pub(super) struct Finder {
    text: String,
    at: usize,
}

/// The keys of all actions that have some, with the name of the action.
#[cfg(test)]
pub(super) fn with_keys() -> impl Iterator<Item = (&'static str, &'static str)> {
    ALL.iter().filter(|(.., key)| !key.is_empty()).map(|(_, name, key)| (*key, *name))
}

pub(super) fn about(action: Do) -> (&'static str, &'static str) {
    ALL.iter().find(|(one, ..)| *one == action).map_or(("", ""), |(_, name, key)| (name, key))
}

impl Window {
    pub fn can(&self, action: Do) -> bool {
        if let Some(can) = self.twins_can(action) {
            return can;
        }
        let is_top = !self.asked.is_search() && self.place.is_none();
        let is_free = !self.actions.busy();
        let some = !self.selection.is_empty() && !is_top;
        let is_inside = self.may_be_inside();
        let one = || Some(self.shown()?.found.row(self.selection.one()?).is_dir);
        match action {
            Do::Open => self.selection.one().is_some(),
            Do::OpenOutside => one() == Some(false) && !is_top && !is_inside && self.has_archives(),
            Do::OpenWith => one() == Some(false) && !is_inside,
            Do::CopyPath => !self.selection.is_empty() || self.place.is_some(),
            Do::Terminal => !is_inside && self.selection.len() <= 1 && self.terminal_place().is_some(),
            Do::Properties => !is_inside && (!self.selection.is_empty() || self.place.is_some()),
            Do::OpenInTab => one() == Some(true),
            Do::PinThis => one() == Some(true) && !is_inside,
            Do::ShowInFolder => {
                self.selection.one().is_some() && (self.asked.is_search() || is_top && one() == Some(false))
            }
            Do::Copy => some,
            Do::Cut | Do::Rename | Do::Delete | Do::DeleteForGood => some && !is_inside,
            Do::Paste | Do::NewFolder => is_free && !is_inside && self.place.is_some() && !self.asked.is_search(),
            Do::CopyAcross | Do::MoveAcross => {
                some && is_free
                    && !(is_inside && action == Do::MoveAcross)
                    && !self.is_other_inside()
                    && self.other_place().flatten().is_some_and(|other| Some(other) != self.place())
            }
            Do::ExtractTo if is_inside => some && is_free && self.inside().is_some(),
            Do::ExtractAll => is_free && self.inside().is_some_and(|inside| inside.lock.is_none()),
            Do::Extract | Do::ExtractTo => some && is_free && !is_inside && self.has_archives(),
            Do::Compress => some && is_free && !is_inside,
            Do::Undo => is_free && self.actions.next_undo().is_some(),
            Do::Back => !self.back.is_empty(),
            Do::Forward => !self.forward.is_empty(),
            Do::Up => self.place.is_some(),
            Do::Pin => self.place.is_some() && !is_inside,
            Do::Space | Do::Twins => !is_inside,
            Do::SaveSearch => self.asked.is_search(),
            Do::CloseTab | Do::NextTab => self.tabs.len() > 1,
            Do::OtherSide => self.other.is_some(),
            Do::SelectAll => !self.is_welcome() && self.shown().is_some_and(|answer| !answer.found.is_empty()),
            Do::SortName | Do::SortSize | Do::SortDate => !is_top && !self.asked.is_space(),
            Do::SetUp => self.setup.is_some(),
            Do::RemoveSearch => self.can_remove_search(),
            Do::CheckUpdates => self.can_check_updates(),
            Do::UpdatesOn => self.updates.is_some() && self.settings.updates() != Some(true),
            Do::UpdatesOff => self.updates.is_some() && self.settings.updates() != Some(false),
            Do::Shortcut => self.can_have_shortcut(),
            Do::ForgetOpened => !self.settings.recent().is_empty(),
            Do::Home
            | Do::Refresh
            | Do::NewTab
            | Do::Split
            | Do::Grid
            | Do::Preview
            | Do::Largest
            | Do::Heat
            | Do::Look
            | Do::Help
            | Do::Bin => true,
        }
    }

    pub fn run(&mut self, action: Do, ctx: &egui::Context) {
        // The keys do nothing if it can't, which needs a reason here.
        let why = match action {
            Do::OpenWith
            | Do::Terminal
            | Do::Properties
            | Do::NewFolder
            | Do::Compress
            | Do::Extract
            | Do::MoveAcross
            | Do::Pin
            | Do::PinThis
            | Do::Space
            | Do::Twins
                if self.may_be_inside() =>
            {
                Some("This doesn't work in an archive. Extract it first.")
            }
            Do::SaveSearch if !self.asked.is_search() => Some("Search for something first. Then you can save it."),
            Do::CopyAcross | Do::MoveAcross if self.is_other_inside() => {
                Some("Files can't be added to an archive yet.")
            }
            _ => None,
        };
        if why.is_some() {
            self.hint = why.map(Into::into);
            return;
        }
        if !self.can(action) {
            return;
        }
        if self.run_in_twins(action, ctx) {
            ctx.request_repaint();
            return;
        }
        match action {
            Do::Open => self.enter(ctx),
            Do::OpenOutside => {
                if let Some(path) = self.selected() {
                    self.open_file(path, ctx);
                }
            }
            Do::OpenWith => {
                if let Some(path) = self.selected() {
                    self.open_with(path, ctx);
                }
            }
            Do::CopyPath => self.copy_paths(ctx),
            Do::Terminal => self.open_terminal(ctx),
            Do::Properties => self.show_properties(ctx),
            Do::OpenInTab => self.new_tab(self.selected()),
            Do::ShowInFolder => self.show_in_folder(),
            Do::Cut => self.remember(true, ctx),
            Do::Copy => self.remember(false, ctx),
            Do::Paste => self.paste_now(ctx),
            Do::CopyAcross => self.send_across(false, ctx),
            Do::MoveAcross => self.send_across(true, ctx),
            Do::Extract => self.extract(false, ctx),
            Do::ExtractAll => self.ask_to_take_out(false),
            Do::ExtractTo if self.inside().is_some() => self.ask_to_take_out(true),
            Do::ExtractTo => self.extract(true, ctx),
            Do::Compress => self.compress(),
            Do::NewFolder => self.start_folder(),
            Do::Rename => self.start_naming(),
            Do::Delete => self.delete(false, ctx),
            Do::DeleteForGood => self.delete(true, ctx),
            Do::PinThis => {
                if let Some(path) = self.selected() {
                    self.hint = Some(format!("Pinned “{}”.", short_name(&path)));
                    self.settings.edit(Edit::Pin(path));
                }
            }
            Do::Undo => self.undo(ctx),
            Do::Back => self.go_back(),
            Do::Forward => self.go_forward(),
            Do::Up => self.go_up(),
            Do::Home => self.open(None, None),
            Do::Refresh => {
                if let Some(inside) = self.inside() {
                    self.archives.retry(&inside.archive.path);
                }
                self.refresh();
            }
            Do::Pin => self.pin_or_unpin(),
            Do::NewTab => self.new_tab(self.place.clone()),
            Do::CloseTab => self.close_tab(self.tab),
            Do::NextTab => self.select_tab((self.tab + 1) % self.tabs.len()),
            Do::Split => self.split(),
            Do::OtherSide => self.go_to_other_side(),
            Do::Grid => {
                self.settings.edit(Edit::Grid(!self.settings.is_grid()));
                self.reveal = Some(None);
            }
            Do::Preview => self.settings.edit(Edit::Preview(!self.settings.has_preview())),
            Do::Space => self.change_space(),
            Do::Twins => self.change_twins(ctx),
            Do::Largest => self.find_largest(),
            Do::SaveSearch => self.save_search(self.asked.clone()),
            Do::Heat => self.settings.edit(Edit::Heat(!self.settings.is_heat())),
            Do::SelectAll => {
                let count = self.shown().map_or(0, |answer| answer.found.len());
                self.selection.all(count);
            }
            Do::SortName => self.sort_by(By::Name),
            Do::SortSize => self.sort_by(By::Size),
            Do::SortDate => self.sort_by(By::Modified),
            Do::Look => self.change_look(ctx),
            Do::Bin => {
                if let Err(error) = open::show_trash() {
                    self.hint = Some(format!("Can't open the {TRASH}: {error}"));
                }
            }
            Do::SetUp => self.open_setup(Job::Install),
            Do::RemoveSearch => self.open_setup(Job::Remove),
            Do::CheckUpdates => self.check_updates(true, ctx),
            Do::UpdatesOn => self.update_by_itself(true, ctx),
            Do::UpdatesOff => self.update_by_itself(false, ctx),
            Do::Shortcut => self.ask_for_shortcut(),
            Do::Help => self.open_guide(),
            Do::ForgetOpened => {
                self.settings.edit(Edit::ForgetOpened);
                self.hint = Some("Forgot the recently opened files.".into());
                self.refresh();
            }
        }
        ctx.request_repaint();
    }

    /// For pictures of the window.
    pub(super) fn run_by_name(&mut self, name: &str, ctx: &egui::Context) {
        if let Some(file) = name.strip_prefix("select ") {
            let row =
                self.shown().and_then(|answer| (0..answer.found.len()).find(|row| answer.found.row(*row).name == file));
            row.into_iter().for_each(|row| self.selection.only(row));
        } else if let ("start setup", Some(setup), true) = (name, &mut self.setup, self.trial.is_some()) {
            setup.start(Owner::default(), ctx);
        } else if let ("say yes", Some(trial)) = (name, &self.trial) {
            trial.answer(crate::setup::Answer::Yes);
        } else if let (Some(pattern), Some(question)) = (name.strip_prefix("rename to "), &mut self.renaming) {
            (question.way, question.pattern) = (renaming::Way::Pattern, pattern.into());
            question.look();
        } else if let Some(page) = name.strip_prefix("guide ") {
            self.open_guide();
            self.guide = self.guide.take().map(|guide| guide.at(page.parse().ok()));
        } else if name == "tick duplicates" {
            self.tick_for_picture();
        } else if name == "All actions" {
            self.finder = Some(Finder::default());
        } else if let Some((action, ..)) = ALL.iter().find(|(_, one, _)| *one == name) {
            // In the next frame, like a click. A box that opens after this one would lose the keys to the search.
            self.pending = Some(*action);
        }
        ctx.request_repaint();
    }

    /// Whether only archives are selected.
    fn has_archives(&self) -> bool {
        self.shown().is_some_and(|answer| {
            let rows = self.selection.rows().map(|row| answer.found.row(row));
            extracting::are_archives(rows.map(|row| (row.name, row.is_dir)))
        })
    }

    fn extract(&mut self, asks: bool, ctx: &egui::Context) {
        let Some(archives) = self.chosen() else { return };
        self.naming = None;
        self.problems.clear();
        self.hint = None;
        let mut question = extracting::Question::new(archives, None);
        if asks {
            // The other side is where it is most likely to go. A search has no folder, but the archive does.
            let beside = || question.archives.first()?.path.parent();
            let other = self.other_place().flatten().filter(|_| !self.is_other_inside());
            let other = other.or_else(beside).map(Path::to_owned);
            let folder = other.map(|folder| folder.to_string_lossy().into_owned()).unwrap_or_default();
            question.ask(extracting::About::Folder, folder, None);
            self.extracting = Some(question);
        } else {
            self.actions.extract(question, ctx);
        }
    }

    fn compress(&mut self) {
        let Some(chosen) = self.chosen() else { return };
        self.naming = None;
        self.problems.clear();
        self.hint = None;
        // Next to the originals, where people look for it.
        let beside = chosen.first().and_then(|one| one.path.parent()).unwrap_or(Path::new("")).to_owned();
        self.packing = Some(packing::Question::new(chosen, &beside));
    }

    fn send_across(&mut self, is_move: bool, ctx: &egui::Context) {
        let place = self.other_place().flatten().map(Path::to_owned);
        if let Some((picked, place)) = self.picked().zip(place.clone()) {
            self.naming = None;
            self.problems.clear();
            self.hint = None;
            self.take_out(picked, place, ctx);
            return;
        }
        let Some((chosen, place)) = self.chosen().zip(place) else { return };
        self.naming = None;
        self.problems.clear();
        self.hint = None;
        self.moving = None;
        self.target = Some(place.clone());
        self.actions.copy(chosen, place, is_move, ctx);
    }

    /// Without the key, so the clipboard was not read yet.
    fn paste_now(&mut self, ctx: &egui::Context) {
        let Some(clipboard) = &self.clipboard else { return self.paste(None, ctx) };
        match clipboard.read() {
            Ok(content) => {
                let is_own_text = content.files.is_none()
                    && self.to_copy.as_ref().is_some_and(|own| {
                        content.text.as_ref().is_some_and(|text| text.replace("\r\n", "\n") == own.paths)
                    });
                if is_own_text {
                    self.paste(None, ctx);
                } else if content.files.is_none() && !content.is_unfinished {
                    self.hint = Some("There are no files to paste.".into());
                } else {
                    self.paste_content(content, ctx);
                }
            }
            Err(error) => self.hint = Some(format!("The clipboard can't be used right now: {error}")),
        }
    }

    /// The keys that work whatever has the focus.
    pub(super) fn command_keys(&mut self, ui: &mut Ui) {
        let is_new = |ui: &Ui, key| ui.input(|input| input.events.iter().any(|event| is_new_press(event, key)));
        let taken = |ui: &mut Ui, modifiers, key| ui.input_mut(|input| input.consume_key(modifiers, key));
        if self.naming.is_some() {
            return;
        }
        let new = is_new(ui, Key::K);
        if taken(ui, Modifiers::COMMAND, Key::K) && new {
            self.finder = Some(Finder::default());
            return;
        }
        let new = is_new(ui, Key::Tab);
        if taken(ui, Modifiers::COMMAND | Modifiers::SHIFT, Key::Tab) && new {
            self.select_tab((self.tab + self.tabs.len() - 1) % self.tabs.len());
        }
        for (modifiers, key, action) in KEYS {
            let new = is_new(ui, key);
            if taken(ui, modifiers, key) && new {
                let ctx = ui.ctx().clone();
                self.run(action, &ctx);
            }
        }
    }

    /// Returns what was chosen.
    pub(super) fn menu(&self, ui: &mut Ui, is_file: bool) -> Option<Do> {
        let mut chosen = None;
        ui.set_min_width(230.0);
        let mut is_first = true;
        for group in if is_file { &MENU[..] } else { &EMPTY_MENU[..] } {
            let group: Vec<_> = group.iter().copied().filter(|action| self.can(*action)).collect();
            if group.is_empty() {
                continue;
            }
            if !std::mem::take(&mut is_first) {
                ui.separator();
            }
            for action in group {
                let (name, key) = about(action);
                if ui.add(Button::new(name).shortcut_text(key)).clicked() {
                    chosen = Some(action);
                    ui.close();
                }
            }
        }
        if is_first {
            ui.label("Nothing to do here.");
        }
        chosen
    }

    /// The list of all actions, with a box to search in it.
    pub(super) fn show_finder(&mut self, ctx: &egui::Context) {
        let Some(mut finder) = self.finder.take() else { return };
        let mut chosen = None;
        let frame = theme::question(ctx).inner_margin(14.0);
        let modal = egui::Modal::new(Id::unique("actions")).frame(frame).show(ctx, |ui| {
            let colors = palette(ui);
            ui.set_width(460.0);
            let id = ui.unique_id();
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_role(egui::Role::Dialog);
                node.set_modal();
                node.set_label("All actions");
            });
            let step = ui.input_mut(|input| {
                input.count_and_consume_key(Modifiers::NONE, Key::ArrowDown) as isize
                    - input.count_and_consume_key(Modifiers::NONE, Key::ArrowUp) as isize
            });
            let new = ui.input(|input| input.events.iter().any(|event| is_new_press(event, Key::Enter)));
            let enter = ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter)) && new;
            let hint = "What do you want to do?";
            let edit = egui::TextEdit::singleline(&mut finder.text)
                .hint_text(hint)
                .font(FontId::proportional(16.0))
                .frame(egui::Frame::NONE)
                .desired_width(f32::INFINITY);
            let edit = ui.add(edit);
            edit.request_focus();
            ui.ctx().accesskit_node_builder(edit.id, |node| node.set_label(hint));
            if edit.changed() {
                finder.at = 0;
            }
            ui.add_space(6.0);
            ui.separator();
            let words: Vec<String> = finder.text.split_whitespace().map(str::to_lowercase).collect();
            let found: Vec<_> = ALL
                .iter()
                .filter(|(action, name, _)| {
                    let name = name.to_lowercase();
                    words.iter().all(|word| name.contains(word)) && self.can(*action)
                })
                .collect();
            finder.at = finder.at.saturating_add_signed(step).min(found.len().saturating_sub(1));
            if found.is_empty() {
                ui.label(egui::RichText::new("No action with that name").color(colors.muted));
            }
            ScrollArea::vertical().max_height(340.0).auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (at, (action, name, key)) in found.into_iter().enumerate() {
                    let (place, response) = ui.allocate_exact_size(vec2(ui.available_width(), ROW), Sense::CLICK);
                    let is_at = at == finder.at;
                    response.widget_info(|| WidgetInfo::selected(egui::Role::ListBoxOption, true, is_at, *name));
                    if is_at {
                        ui.painter().rect_filled(place, 8.0, colors.selected);
                        if step != 0 {
                            ui.scroll_to_rect(place, None);
                        }
                        ui.ctx().accesskit_node_builder(edit.id, |node| {
                            node.set_active_descendant(response.id.accesskit_id());
                        });
                    } else if response.hovered() {
                        ui.painter().rect_filled(place, 8.0, colors.hover);
                    }
                    let sides = (place.left() + GAP, place.right() - GAP);
                    line(ui, place, sides, (*name).into(), colors.ink, false);
                    line(ui, place, sides, (*key).into(), colors.muted, true);
                    if response.clicked() || (enter && is_at) {
                        chosen = Some(*action);
                    }
                }
            });
        });
        let is_closed = modal.should_close();
        if chosen.is_some() {
            self.pending = chosen;
        } else if !is_closed {
            self.finder = Some(finder);
        }
        if self.finder.is_none() {
            // The keys go back to the search box.
            ctx.memory_mut(|memory| {
                if let Some(focused) = memory.focused() {
                    memory.surrender_focus(focused);
                }
            });
            ctx.request_repaint();
        }
    }

    /// Whether the list of actions is open.
    pub fn is_finding(&self) -> bool {
        self.finder.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_action_has_a_name_and_the_right_key() {
        for action in MENU.iter().chain(&EMPTY_MENU).copied().flatten().chain(KEYS.iter().map(|(.., action)| action)) {
            assert!(!about(*action).0.is_empty(), "{action:?}");
        }
        for (modifiers, key, action) in KEYS {
            let shift = if modifiers.shift { "Shift+" } else { "" };
            let text = match modifiers {
                Modifiers::NONE => key.name().into(),
                Modifiers::ALT => format!("Alt+{}", key.name()),
                _ => format!("Ctrl+{shift}{}", key.name()),
            };
            assert_eq!(about(action).1, text);
        }
    }
}
