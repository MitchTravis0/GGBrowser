//! Asks what to do about names that are taken, one after the other, before anything is copied or moved.

use std::time::Instant;

use eframe::egui::{self, Button, Id, Modal, RichText, Ui};

use crate::actions::TRASH;
use crate::copy::{Answer, Both, Clash, Made, Moved, Side, Task};
use crate::destroy::PAUSE;
use crate::jobs::Report;
use crate::text;
use crate::theme;

/// What came of the rounds before.
pub(crate) type Before = (Vec<Made>, Vec<Moved>);

pub struct Question {
    task: Task,
    /// One for each clash so far. Those inside a folder that isn't merged are never asked.
    answers: Vec<Answer>,
    /// "Do the same for the rest", which is only about the same kind of clash.
    same: Vec<((Both, bool), Answer)>,
    pub tick: bool,
    /// Since when this one is shown, with its number.
    since: Option<(usize, Instant)>,
    /// From the rounds before.
    pub(crate) made: Vec<Made>,
    pub(crate) moved: Vec<Moved>,
    pub(crate) report: Report,
}

/// What the user did with the window of the question.
pub enum Choice {
    None,
    Answered,
    Cancel,
}

impl Question {
    pub(crate) fn new(task: Task, (made, moved): Before, report: Report) -> Self {
        Self { task, answers: Vec::new(), same: Vec::new(), tick: false, since: None, made, moved, report }
    }

    pub(crate) fn into_parts(self) -> (Task, Vec<Answer>, Before, Report) {
        (self.task, self.answers, (self.made, self.moved), self.report)
    }

    pub fn is_move(&self) -> bool {
        self.task.is_move
    }

    pub fn is_answered(&self) -> bool {
        self.answers.len() == self.task.clashes.len()
    }

    /// What is asked now.
    pub fn clash(&self) -> Option<&Clash> {
        self.task.clashes.get(self.answers.len())
    }

    /// Asks as if there was no trash, or as if there was one. Only for tests.
    #[doc(hidden)]
    pub fn set_final(&mut self, is_final: bool) {
        self.task.clashes.iter_mut().for_each(|clash| clash.is_final = is_final && clash.both == Both::Files);
    }

    pub fn answer(&mut self, answer: Answer) {
        let kind = |clash: &Clash| (clash.both, clash.is_final);
        let Some(this) = self.clash().map(kind) else { return };
        if self.tick {
            self.same.push((this, answer));
        }
        self.tick = false;
        self.answers.push(answer);
        // The next ones that need no question.
        while let Some(clash) = self.clash() {
            let answered = self.task.clashes.iter().zip(&self.answers);
            // Its folder gets another name or isn't copied, so there is nothing in the way.
            let is_moot = answered
                .filter(|(_, answer)| **answer != Answer::Merge)
                .any(|(outer, _)| self.task.is_inside(clash, outer));
            let same = self.same.iter().find(|(same, _)| *same == kind(clash)).map(|(_, answer)| *answer);
            match same {
                _ if is_moot => self.answers.push(Answer::KeepBoth),
                Some(answer) => self.answers.push(answer),
                None => break,
            }
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Choice {
        let Some(clash) = self.clash().cloned() else { return Choice::Answered };
        let left = self.task.clashes.len() - self.answers.len() - 1;
        let is_move = self.task.is_move;
        let shown = match self.since {
            Some((at, since)) if at == self.answers.len() => since,
            _ => self.since.insert((self.answers.len(), Instant::now())).1,
        };
        // So that a click or key that was meant for something else can't delete a file for good.
        let is_ready = !clash.is_final || shown.elapsed() >= PAUSE;
        if !is_ready {
            ctx.request_repaint_after(PAUSE.saturating_sub(shown.elapsed()));
        }
        let warning = format!("There is no {TRASH} for it. If you replace it, the old one is deleted permanently.");
        let mut answer = None;
        let mut cancel = false;
        let modal = Modal::new(Id::unique("name taken")).frame(theme::question(ctx)).show(ctx, |ui| {
            ui.set_width(460.0);
            let mut title = format!("“{}” is already there in {}", clash.name, clash.folder.display());
            if clash.is_final {
                title = format!("{title}. {warning}");
            }
            let id = ui.unique_id();
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_role(egui::Role::Dialog);
                node.set_modal();
                node.set_label(title);
            });
            ui.label(RichText::new(format!("“{}” is already there", clash.name)).font(theme::strong(17.0)));
            ui.label(format!("In {}", clash.folder.display()));
            ui.add_space(8.0);
            egui::Grid::new("both").num_columns(4).spacing([16.0, 4.0]).show(ui, |ui| {
                describe(ui, "There now", &clash.old);
                describe(ui, if is_move { "To move" } else { "To copy" }, &clash.new);
            });
            ui.add_space(8.0);
            if clash.is_final {
                ui.label(&warning);
                ui.add_space(8.0);
            }
            if left > 0 {
                let kind = match clash.both {
                    Both::Files => "files",
                    Both::Folders => "folders",
                    Both::Mixed => "mixed cases",
                };
                let more = format!(
                    "Do the same for the other {kind} (up to {} more names are taken)",
                    text::count(left as u64)
                );
                ui.checkbox(&mut self.tick, more);
                ui.add_space(4.0);
            }
            ui.horizontal(|ui| {
                for (at, choice) in clash.both.answers().iter().enumerate() {
                    let (name, tip) = match choice {
                        Answer::KeepBoth => ("Keep both", "The new one gets a number, such as “report (2).txt”"),
                        Answer::Skip if is_move => ("Skip", "Leave this one where it is"),
                        Answer::Skip => ("Skip", "Don't copy this one"),
                        Answer::Replace if clash.is_final => {
                            ("Replace permanently", "The one that is there is deleted, and can't be brought back")
                        }
                        Answer::Replace if cfg!(windows) => {
                            ("Replace", "The one that is there goes to the Recycle Bin, so it can be undone")
                        }
                        Answer::Replace => ("Replace", "The one that is there goes to the trash, so it can be undone"),
                        Answer::Merge => {
                            ("Merge", "Puts what is in the folder into the one that is there. Overwrites nothing")
                        }
                    };
                    let mut text = RichText::new(name);
                    let is_final = *choice == Answer::Replace && clash.is_final;
                    if is_final {
                        text = text.color(ui.visuals().error_fg_color);
                    }
                    let button = ui.add_enabled(!is_final || is_ready, Button::new(text)).on_hover_text(tip);
                    // The first is the default, so Enter means that one.
                    if at == 0 && ui.memory(|memory| memory.focused().is_none()) {
                        button.request_focus();
                    }
                    if button.clicked() {
                        answer = Some(*choice);
                    }
                }
                ui.add_space(24.0);
                let cancel_text = match (self.made.is_empty() && self.moved.is_empty(), is_move) {
                    (false, _) => "Cancel the rest",
                    (_, true) => "Cancel, move nothing",
                    (_, false) => "Cancel, copy nothing",
                };
                cancel = ui.button(cancel_text).clicked();
            });
        });
        if cancel || modal.should_close() {
            return Choice::Cancel;
        }
        if let Some(answer) = answer {
            // The next question starts at its own default.
            ctx.memory_mut(|memory| {
                if let Some(focused) = memory.focused() {
                    memory.surrender_focus(focused);
                }
            });
            self.answer(answer);
        }
        if self.is_answered() { Choice::Answered } else { Choice::None }
    }
}

fn describe(ui: &mut Ui, which: &str, side: &Side) {
    ui.label(which);
    ui.label(if side.is_dir { "Folder" } else { "File" });
    ui.label(if side.is_dir { String::new() } else { text::size(side.size) });
    ui.label(side.modified.map(|modified| text::date(crate::process::local_time(modified))).unwrap_or_default());
    ui.end_row();
}
