//! Dragging files with the mouse, onto folders in the window and to and from other programs.

use super::*;
use crate::drag::{Desk, Ended, Load, Outside, Target, wish};

/// How close to the edge of the list it begins to scroll, and how fast.
const EDGE: f32 = 32.0;
const SPEED: f32 = 900.0;

/// What is being dragged.
pub(super) struct Carry {
    chosen: Vec<Chosen>,
    load: Load,
    what: String,
    /// If it is in an archive.
    picked: Option<Picked>,
}

impl Window {
    /// Where the window and the system tell each other about dragged files.
    pub fn desk(&self) -> Rc<std::cell::RefCell<Desk>> {
        self.desk.clone()
    }

    /// Lets files be dragged to other programs.
    pub fn connect(&mut self, outside: Box<dyn Outside>) {
        self.outside = Some(outside);
    }

    /// Whether files are being dragged.
    pub fn is_carrying(&self) -> bool {
        self.carry.is_some()
    }

    /// Files can be dropped here.
    pub(super) fn target(&self, ui: &Ui, place: Rect, into: &Path) {
        // Nothing can be put into an archive.
        if self.inside().is_some_and(|inside| into.starts_with(&inside.archive.path)) {
            return;
        }
        let place = place.intersect(ui.clip_rect());
        if place.is_positive() {
            self.desk.borrow_mut().targets.push(Target { place, into: into.into() });
        }
    }

    /// Begins to drag what is selected.
    pub(super) fn start_carry(&mut self, ui: &Ui) {
        self.naming = None;
        self.is_typing = false;
        self.leave_text(ui.ctx());
        self.hint = None;
        // A finger scrolls instead.
        if ui.input(|input| input.any_touches()) || self.is_asking() {
            return;
        }
        if self.actions.busy() {
            self.hint = Some("Wait until the last action is finished.".into());
            return;
        }
        let picked = self.picked();
        let chosen = if picked.is_some() { self.listed() } else { self.chosen() };
        let Some(chosen) = chosen.filter(|chosen| !chosen.is_empty()) else {
            self.hint = Some(self.not_here("moved"));
            return;
        };
        let load = Load::new(chosen.iter().map(|one| &*one.path), &self.desk.borrow().drives);
        let what = match &chosen[..] {
            [one] => format!("“{}”", name_of(&one.path)),
            more => things(more.len()),
        };
        self.carry = Some(Carry { chosen, load, what, picked });
    }

    /// Escape, before it means something for the list.
    pub(super) fn drop_nothing(&mut self, ui: &mut Ui) {
        if self.carry.is_some() && ui.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            self.carry = None;
            self.hint = Some("Nothing was moved or copied.".into());
        }
    }

    /// How far the list should scroll because files are held at its edge.
    pub(super) fn edge_scroll(&self, ui: &Ui, view: Rect) -> f32 {
        let over = self.desk.borrow().over.as_ref().map(|over| over.at);
        let at = if self.carry.is_some() { ui.input(|input| input.pointer.latest_pos()) } else { over };
        let Some(at) = at.filter(|at| view.contains(*at)) else { return 0.0 };
        let step = SPEED * ui.input(|input| input.stable_dt.min(0.05));
        let how = |distance: f32| (1.0 - distance / EDGE).max(0.0) * step;
        let by = how(at.y - view.top()) - how(view.bottom() - at.y);
        if by != 0.0 {
            ui.ctx().request_repaint();
        }
        by
    }

    /// After everything is drawn: shows where the files would go, and lets them go there.
    pub(super) fn carry_on(&mut self, ui: &Ui) {
        let is_open = !self.is_asking() && !self.actions.busy() && self.finder.is_none() && !self.is_welcome();
        let space = ui.ctx().content_rect();
        let (over, dropped) = {
            let mut desk = self.desk.borrow_mut();
            desk.is_open = is_open;
            (desk.space, desk.scale) = (space, ui.ctx().pixels_per_point());
            desk.drives = self.drives.list().iter().map(|drive| drive.path.clone()).collect();
            (desk.over.clone(), desk.dropped.take())
        };
        if let Some(dropped) = dropped {
            // For what comes of it, and maybe a question.
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
            if is_open {
                self.prepare(&dropped.into);
                self.actions.copy_paths(dropped.paths, dropped.into, dropped.is_move, ui.ctx());
            } else {
                self.hint = Some("Nothing was moved or copied, because the window was busy.".into());
            }
            return;
        }
        if let Some((target, is_move)) = over.as_ref().and_then(|over| over.into.as_ref()) {
            let text = goes(&things(over.as_ref().map_or(0, |over| over.count)), &target.into, *is_move);
            mark(ui, target.place);
            // The other program draws something at the pointer.
            label(ui, space.center_bottom() - vec2(0.0, 60.0), Align2::CENTER_CENTER, text);
        }

        let Some(carry) = self.carry.take() else { return };
        let (at, is_down, is_new, keys) = ui.input(|input| {
            let pointer = &input.pointer;
            (pointer.latest_pos(), pointer.primary_down(), pointer.primary_pressed(), input.modifiers)
        });
        if is_new || !is_open {
            // We didn't hear that the button was let go. This press is about something else.
            return;
        }
        let target = at.and_then(|at| self.desk.borrow().target(at).cloned());
        let into = target.and_then(|target| {
            let can_move = carry.picked.is_none();
            let wish = wish(keys.command, keys.shift).filter(|_| can_move);
            let is_move = carry.load.drop_into(&target.into, wish, true, can_move)?;
            Some((target, is_move))
        });
        if !is_down {
            if let Some((target, is_move)) = into {
                self.prepare(&target.into);
                match carry.picked {
                    Some(picked) => self.take_out(picked, target.into, ui.ctx()),
                    None => self.actions.copy(carry.chosen, target.into, is_move, ui.ctx()),
                }
            }
            return;
        }
        if self.outside.is_some() && at.is_none_or(|at| !space.contains(at)) {
            self.is_leaving = true;
            ui.ctx().request_repaint();
        }
        if let Some(at) = at.filter(|at| space.contains(*at)) {
            let text = match &into {
                Some((target, is_move)) => {
                    mark(ui, target.place);
                    goes(&carry.what, &target.into, *is_move)
                }
                None => carry.what.clone(),
            };
            label(ui, at + vec2(16.0, 18.0), Align2::LEFT_TOP, text);
            ui.ctx().set_cursor_icon(if into.is_some() {
                egui::CursorIcon::Grabbing
            } else {
                egui::CursorIcon::NoDrop
            });
        }
        self.carry = Some(carry);
    }

    fn prepare(&mut self, into: &Path) {
        self.naming = None;
        self.problems.clear();
        self.hint = None;
        self.moving = None;
        self.target = Some(into.into());
    }

    /// Before a frame, because dragging to other programs only returns when it is over.
    pub(super) fn leave_with_files(&mut self, input: &mut egui::RawInput) {
        if !std::mem::take(&mut self.is_leaving) {
            return;
        }
        let Some((carry, outside)) = self.carry.as_ref().zip(self.outside.as_ref()) else { return };
        if carry.picked.is_some() {
            self.carry = None;
            self.hint = Some("Extract it to a folder first. Other programs can't look into the archive.".into());
            return;
        }
        let paths: Vec<_> = carry.chosen.iter().map(|one| one.path.clone()).collect();
        if !paths.iter().all(|path| clipboard::is_plain(path)) {
            self.carry = None;
            self.hint = Some("Other programs can't open files with such a name or path.".into());
            return;
        }
        let release = |pos, modifiers| {
            let button = PointerButton::Primary;
            egui::Event::PointerButton { pos, button, pressed: false, modifiers }
        };
        match outside.drag(&paths) {
            Ended::Back(back) => {
                let modifiers = Modifiers { ctrl: back.ctrl, command: back.ctrl, shift: back.shift, ..Modifiers::NONE };
                input.events.push(egui::Event::ModifiersChanged(modifiers));
                input.events.push(egui::Event::PointerMoved(back.at));
                if !back.is_down {
                    input.events.push(release(back.at, modifiers));
                }
            }
            Ended::Done(result) => {
                self.carry = None;
                // The system took it for itself, so we never hear of it.
                input.events.push(release(pos2(-1.0, -1.0), Modifiers::NONE));
                input.events.push(egui::Event::PointerGone);
                if let Err(error) = result {
                    self.hint = Some(format!("Dragging to other programs doesn't work: {error}"));
                }
                self.refresh();
            }
        }
    }
}

fn things(count: usize) -> String {
    if count == 1 { "1 thing".into() } else { format!("{} things", text::count(count as u64)) }
}

fn goes(what: &str, into: &Path, is_move: bool) -> String {
    format!("{} {what} to “{}”", if is_move { "Move" } else { "Copy" }, short_name(into))
}

/// Where the files would go.
fn mark(ui: &Ui, place: Rect) {
    let colors = palette(ui);
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, Id::unique("dragged")));
    let stroke = egui::Stroke::new(2.0, colors.accent);
    painter.rect(place.shrink(1.0), 8.0, colors.accent.gamma_multiply(0.12), stroke, egui::StrokeKind::Inside);
}

fn label(ui: &Ui, at: egui::Pos2, align: Align2, text: String) {
    let colors = palette(ui);
    let painter = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, Id::unique("dragged")));
    let mut job = LayoutJob::simple_singleline(text, FontId::proportional(13.0), colors.back);
    job.wrap = TextWrapping::truncate_at_width(360.0);
    let text = painter.layout_job(job);
    let space = ui.ctx().content_rect().shrink(4.0);
    let mut place = align.anchor_size(at, text.size() + vec2(20.0, 12.0));
    place = place.translate((space.max - place.max).min(vec2(0.0, 0.0)));
    painter.rect_filled(place, 8.0, colors.ink);
    painter.galley(place.min + vec2(10.0, 6.0), text, colors.back);
}
