//! What Home shows until search is set up or put off.

use super::*;
use crate::setup::{self, Job, Progress, Stage, State};

const WIDTH: f32 = 460.0;

/// The large button that most people want.
fn main_button(ui: &mut Ui, text: &str) -> bool {
    let colors = palette(ui);
    let text = egui::RichText::new(text).font(theme::strong(15.0)).color(colors.back);
    let button = ui.add(Button::new(text).fill(colors.accent).min_size(vec2(150.0, 44.0)).corner_radius(10.0));
    if button.has_focus() {
        // The usual colour would not show on this button.
        ui.painter().rect_stroke(
            button.rect.expand(3.0),
            12.0,
            egui::Stroke::new(2.0, colors.accent),
            egui::StrokeKind::Outside,
        );
    }
    button.clicked()
}

fn other_button(ui: &mut Ui, text: &str) -> bool {
    let button =
        ui.add(Button::new(egui::RichText::new(text).size(15.0)).min_size(vec2(0.0, 44.0)).corner_radius(10.0));
    if button.has_focus() {
        draw_focus(ui, button.rect);
    }
    button.clicked()
}

fn paragraph(ui: &mut Ui, text: &str, size: f32) {
    let text = egui::RichText::new(text).size(size).color(palette(ui).muted);
    ui.add(egui::Label::new(text.line_height(Some(size * 1.5))).wrap());
}

fn drive_bar(ui: &mut Ui, name: &str, state: State) {
    let colors = palette(ui);
    let (place, response) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
    let (text, part, color) = match state {
        State::Waiting => ("Next".into(), 0.0, colors.accent),
        State::Reading(Some(part)) => (format!("Reading, {:.0}%", part * 100.0), part, colors.accent),
        State::Reading(None) => ("Reading…".into(), 0.0, colors.accent),
        State::Ready => ("Ready".into(), 1.0, colors.accent),
        State::Failed => ("Couldn't be read".into(), 1.0, colors.red),
    };
    response.widget_info(|| WidgetInfo::labeled(egui::Role::Label, true, format!("{name}: {text}")));
    let words = Rect::from_min_max(place.min, pos2(place.right(), place.bottom() - 14.0));
    line(ui, words, (place.left(), place.right() - 150.0), name.into(), colors.ink, false);
    let ink = if state == State::Failed { colors.red } else { colors.muted };
    line(ui, words, (place.right() - 145.0, place.right()), text, ink, true);
    let track =
        Rect::from_min_max(pos2(place.left(), place.bottom() - 10.0), pos2(place.right(), place.bottom() - 4.0));
    ui.painter().rect_filled(track, 3.0, colors.line);
    if part > 0.0 {
        let done = Rect::from_min_size(track.min, vec2((track.width() * part.min(1.0)).max(6.0), track.height()));
        ui.painter().rect_filled(done, 3.0, color);
    } else if state == State::Reading(None) {
        // Nobody knows how much is left, so a piece of the bar goes back and forth.
        let time = ui.input(|input| input.time);
        let part = (0.5 - 0.5 * (time * 2.0).cos()) as f32;
        let width = track.width() * 0.25;
        let left = track.left() + (track.width() - width) * part;
        ui.painter().rect_filled(Rect::from_min_size(pos2(left, track.top()), vec2(width, track.height())), 3.0, color);
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
    }
}

impl Window {
    /// Whether Home shows it now.
    pub fn is_welcome(&self) -> bool {
        self.is_setting_up && self.setup.is_some() && self.place.is_none() && !self.wanted().is_search()
    }

    pub(super) fn setup_job(&self) -> Job {
        self.setup.as_ref().map_or(Job::Install, |setup| setup.job)
    }

    pub fn setup_stage(&self) -> Option<&Stage> {
        self.setup.as_ref().map(|setup| &setup.stage)
    }

    /// Whether setting up search makes sense now.
    pub(super) fn can_set_up(&self) -> bool {
        self.setup.as_ref().is_some_and(|setup| setup.stage.is_running() || self.searcher.is_missing() == Some(true))
    }

    /// Whether there is something to remove. A trial has it once it is through.
    pub(super) fn can_remove_search(&self) -> bool {
        self.setup.as_ref().is_some_and(|setup| {
            let is_there = match &self.trial {
                Some(_) => setup.job == Job::Install && matches!(setup.stage, Stage::Done(_)),
                None => self.searcher.is_missing() == Some(false),
            };
            is_there && !setup.stage.is_running()
        })
    }

    /// Once it is known whether there is a service, this decides whether to offer it. News also come in here.
    pub(super) fn follow_setup(&mut self) {
        let Some(setup) = &mut self.setup else { return };
        if setup.receive() && !self.is_setting_up {
            // The user went on browsing meanwhile.
            self.hint = match &setup.stage {
                Stage::Done(_) | Stage::Failed(_) | Stage::Declined => {
                    Some(format!("{}.", setup.stage.describe(setup.job)))
                }
                _ => None,
            }
            .or(self.hint.take());
        }
        match self.searcher.is_missing() {
            // Somebody else set it up, or it was only slow to start.
            Some(false) if setup.stage == Stage::Offer && !setup.is_chosen => self.is_setting_up = false,
            Some(true) if !std::mem::replace(&mut self.was_offered, true) => {
                self.is_setting_up = !self.settings.is_welcomed();
            }
            _ => {}
        }
    }

    pub(super) fn open_setup(&mut self, job: Job) {
        if let Some(setup) = &mut self.setup {
            if !setup.stage.is_running() {
                setup.stage = Stage::Offer;
                setup.job = job;
                setup.is_chosen = true;
            }
            self.is_setting_up = true;
            self.was_offered = true;
            if self.asked.is_space() {
                self.change_space();
            }
            self.open(None, None);
        }
    }

    pub(super) fn welcome(&mut self, ui: &mut Ui) {
        let Some(stage) = self.setup_stage().cloned() else { return };
        let is_removal = self.setup_job() == Job::Remove;
        let is_there = self.searcher.is_missing() == Some(false);
        // Nothing of the list that isn't shown may be selected.
        self.selection.clear();
        let space = ui.max_rect();
        let width = WIDTH.min(space.width() - 32.0);
        let place = Rect::from_min_size(
            pos2(space.center().x - width / 2.0, space.top() + (space.height() * 0.16).min(120.0)),
            vec2(width, space.height()),
        );
        let (mut start, mut close, mut tour, mut answer) = (false, false, false, None);
        ui.scope_builder(egui::UiBuilder::new().max_rect(place.intersect(space)).id_salt("welcome"), |ui| {
            ScrollArea::vertical().id_salt("welcome").auto_shrink(false).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 14.0;
                let colors = palette(ui);
                let title = match &stage {
                    Stage::Offer | Stage::Asking if is_removal => "Remove search?",
                    Stage::Declined if is_removal => "Search is still set up",
                    Stage::Offer if is_there => "Set up search again?",
                    Stage::Done(_) if is_removal => "Search was removed",
                    Stage::Offer | Stage::Asking => "Find any file as you type",
                    Stage::Declined => "Search isn't set up",
                    Stage::Failed(_) => "That didn't work",
                    Stage::Reading(_) => "Reading your drives",
                    Stage::Done(_) => "Search is ready",
                };
                let title = egui::RichText::new(title).font(theme::strong(30.0)).color(colors.ink);
                let title = ui.add(egui::Label::new(title).wrap());
                ui.ctx().accesskit_node_builder(title.id, |node| node.set_role(egui::Role::Heading));
                match &stage {
                    Stage::Offer if is_removal => {
                        paragraph(
                            ui,
                            "This removes the search service and its lists of files. Your files stay as they are. You \
                             can still browse, and search one folder at a time.",
                            16.0,
                        );
                        paragraph(ui, "Windows will ask for permission.", 13.0);
                        ui.horizontal_wrapped(|ui| {
                            close = main_button(ui, "Keep search");
                            start = other_button(ui, "Remove search");
                        });
                    }
                    Stage::Declined if is_removal => {
                        paragraph(ui, "Permission wasn't given, so nothing was changed.", 16.0);
                        ui.horizontal_wrapped(|ui| {
                            close = main_button(ui, "Keep search");
                            start = other_button(ui, "Ask again");
                        });
                    }
                    Stage::Failed(why) if is_removal => {
                        paragraph(ui, &format!("Removing search failed: {why}."), 16.0);
                        ui.horizontal_wrapped(|ui| {
                            start = main_button(ui, "Try again");
                            close = other_button(ui, "Just browse");
                        });
                    }
                    Stage::Done(_) if is_removal => {
                        paragraph(
                            ui,
                            "You can still browse, and search one folder at a time. You can set search up again later.",
                            16.0,
                        );
                        close = ui.horizontal(|ui| main_button(ui, "Start browsing")).inner;
                    }
                    Stage::Offer if is_there => {
                        paragraph(
                            ui,
                            "This replaces the search service with the one that belongs to this app, and tries again \
                             to read drives that failed. Windows will ask for permission.",
                            16.0,
                        );
                        ui.horizontal_wrapped(|ui| {
                            start = main_button(ui, "Set up again");
                            close = other_button(ui, "Not now");
                        });
                    }
                    Stage::Offer => {
                        paragraph(
                            ui,
                            "To do that, the app reads the list of files on your drives once and keeps it current. \
                             Windows will ask for permission. Everything stays on this PC.",
                            16.0,
                        );
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            start = main_button(ui, "Set up search");
                            close = other_button(ui, "Not now, just browse");
                        });
                        paragraph(
                            ui,
                            "If Windows doesn't keep track of changes on a drive yet, that is turned on too (32 MB). \
                             Without setup, you can search one folder at a time, which is slower. You can set it up later.",
                            13.0,
                        );
                    }
                    Stage::Asking => {
                        paragraph(ui, "Windows is asking for permission. Choose Yes there to go on.", 16.0);
                        paragraph(ui, "If you don't see the question, look for a blinking shield in the taskbar.", 13.0);
                    }
                    Stage::Declined => {
                        paragraph(
                            ui,
                            "Permission wasn't given, so nothing was changed. You can still browse, and search one \
                             folder at a time.",
                            16.0,
                        );
                        ui.horizontal_wrapped(|ui| {
                            close = main_button(ui, "Just browse");
                            start = other_button(ui, "Ask again");
                        });
                    }
                    Stage::Failed(why) => {
                        paragraph(ui, &format!("Setting up search failed: {why}."), 16.0);
                        paragraph(ui, "You can still browse, and search one folder at a time.", 16.0);
                        ui.horizontal_wrapped(|ui| {
                            start = main_button(ui, "Try again");
                            close = other_button(ui, "Just browse");
                        });
                    }
                    Stage::Reading(drives) => {
                        paragraph(ui, "This happens only once. You can start browsing meanwhile.", 16.0);
                        self.drive_bars(ui, drives);
                        close = ui.horizontal(|ui| main_button(ui, "Start browsing")).inner;
                    }
                    Stage::Done(drives) => {
                        paragraph(ui, "Type anywhere to find files on all your drives.", 16.0);
                        self.drive_bars(ui, drives);
                        if drives.iter().any(|drive| drive.state == State::Failed) {
                            paragraph(
                                ui,
                                "On the drive that couldn't be read, you can still browse and search one folder at a time.",
                                13.0,
                            );
                        }
                        ui.horizontal_wrapped(|ui| {
                            close = main_button(ui, "Start browsing");
                            tour = other_button(ui, "Take the tour");
                        });
                    }
                }
                if self.trial.is_some() {
                    answer = trial_box(ui, stage == Stage::Asking);
                }
            });
        });
        let ctx = ui.ctx().clone();
        if let (Some(answer), Some(trial)) = (answer, &self.trial) {
            trial.answer(answer);
        }
        if start && let Some(setup) = &mut self.setup {
            setup.start(Owner::this_window(), &ctx);
        }
        if tour {
            self.pending = Some(Do::Help);
        }
        close |= tour;
        if close {
            self.is_setting_up = false;
            // A trial must not decide what the user sees later.
            if self.trial.is_none() {
                self.settings.edit(Edit::Welcomed);
            }
        }
        if start || close || answer.is_some() {
            // The button is gone, and the keys go back to the search box.
            ctx.memory_mut(|memory| {
                if let Some(focused) = memory.focused() {
                    memory.surrender_focus(focused);
                }
            });
            ctx.request_repaint();
        }
    }

    fn drive_bars(&self, ui: &mut Ui, drives: &[Progress]) {
        let known = self.drives.list();
        for Progress { drive, state } in drives {
            let is_it =
                |known: &&Drive| known.path.to_string_lossy().trim_end_matches('\\') == drive.trim_end_matches('\\');
            let name = known.iter().find(is_it).map_or(drive, |known| &known.name);
            drive_bar(ui, name, *state);
        }
    }

    /// Instead of the results of a search everywhere, when there is no service. Whether it was drawn.
    pub(super) fn search_is_missing(&mut self, ui: &mut Ui) -> bool {
        let is_everywhere = self.asked.is_asked() && self.place.is_none();
        if !is_everywhere || self.answer.is_some() || self.searcher.is_missing() != Some(true) {
            return false;
        }
        ui.add_space(60.0);
        ui.vertical_centered(|ui| {
            let (what, until) = if self.asked.is_space() {
                (
                    "Showing all drives at once needs a short setup",
                    "Until then, open a folder to see what takes space in it.",
                )
            } else {
                ("Searching everywhere needs a short setup", "Until then, open a folder to search in it.")
            };
            ui.label(egui::RichText::new(what).font(theme::strong(18.0)));
            ui.label(egui::RichText::new(until).color(palette(ui).muted));
            ui.add_space(8.0);
            if self.can_set_up() && main_button(ui, "Set up search") {
                self.pending = Some(Do::SetUp);
            }
        });
        true
    }
}

/// Says that nothing here is real, and lets the user choose how it goes on.
fn trial_box(ui: &mut Ui, is_asking: bool) -> Option<setup::Answer> {
    let colors = palette(ui);
    let mut answer = None;
    egui::Frame::new().fill(colors.side).inner_margin(14.0).corner_radius(10.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 8.0;
        paragraph(ui, "This is a trial. Nothing is installed or read, and Windows doesn't ask.", 13.0);
        if is_asking {
            paragraph(ui, "Choose how it goes on:", 13.0);
            ui.horizontal_wrapped(|ui| {
                for (name, one) in [
                    ("Say yes", setup::Answer::Yes),
                    ("Say no", setup::Answer::No),
                    ("An error", setup::Answer::Error),
                    ("One bad drive", setup::Answer::BadDrive),
                ] {
                    if ui.button(name).clicked() {
                        answer = Some(one);
                    }
                }
            });
        }
    });
    answer
}
