//! Asking once whether to look for new versions, and telling about one.

use super::*;
use crate::updates::{News, Package, Stage, Version, page};

/// How often it looks by itself.
const DAY: i64 = 24 * 60 * 60;
/// If that didn't work, such as without a connection.
const AGAIN: Duration = Duration::from_secs(60 * 60);

enum Choice {
    Decide(bool),
    Install,
    Read(Version),
    Copy(String),
    Skip(Version),
    Later,
}

impl Window {
    pub(super) fn can_check_updates(&self) -> bool {
        self.updates.as_ref().is_some_and(|updates| matches!(updates.stage, Stage::Idle | Stage::Found(_)))
    }

    pub(super) fn check_updates(&mut self, by_hand: bool, ctx: &egui::Context) {
        let Some(updates) = &mut self.updates else { return };
        updates.check(by_hand, ctx);
        if by_hand {
            self.is_update_later = false;
            self.hint = Some("Looking for a new version…".into());
        }
    }

    pub(super) fn update_by_itself(&mut self, by_itself: bool, ctx: &egui::Context) {
        self.settings.edit(Edit::Updates(by_itself));
        self.hint = Some(
            if by_itself {
                if self.updates.as_ref().is_some_and(|updates| updates.package().is_some()) {
                    "GGBrowser looks for a new version once a day, and tells you if there is one."
                } else {
                    "GGBrowser looks for a new version once a day, and asks before installing it."
                }
            } else {
                "GGBrowser only looks for a new version when you choose “Check for updates” (Ctrl+K)."
            }
            .into(),
        );
        if by_itself && self.can_check_updates() {
            self.look_for_updates(ctx);
        }
    }

    fn look_for_updates(&mut self, ctx: &egui::Context) {
        self.looked_at = Some(Instant::now());
        self.check_updates(false, ctx);
    }

    /// Takes over what happened, and looks for a new version once a day if the user wants that.
    pub(super) fn follow_updates(&mut self, ctx: &egui::Context) {
        while let Some(news) = self.updates.as_mut().and_then(Updates::receive) {
            match news {
                News::Checked(by_hand, result) => {
                    if result.is_ok() {
                        self.settings.edit(Edit::Checked(now()));
                    }
                    self.hint = match result {
                        Ok(None) if by_hand => Some(format!("This is the newest version ({}).", Version::ours())),
                        Err(error) if by_hand => Some(format!("Can't check for updates: {error}.")),
                        Ok(Some(new)) if !by_hand => {
                            // Whoever asks wants to hear about any version.
                            self.is_update_later = self.settings.skipped() == Some(new.version);
                            self.hint.take()
                        }
                        Ok(Some(_)) => None,
                        _ => self.hint.take(),
                    };
                }
                News::Asking => {}
                News::Installed(result) => {
                    self.hint = Some(match result {
                        // Usually the installer has closed this window by now.
                        Ok(true) => "The new version is installed. Close this window and open GGBrowser again.".into(),
                        Ok(false) => "The new version wasn't installed. Nothing was changed.".into(),
                        Err(error) => format!("Updating didn't work: {error}."),
                    });
                }
            }
        }
        let is_due = |then: i64| !(then..then + DAY).contains(&now());
        if self.settings.updates() == Some(true)
            && self.updates.as_ref().is_some_and(|updates| updates.stage == Stage::Idle)
            && is_due(self.settings.checked())
            && self.looked_at.is_none_or(|then| then.elapsed() > AGAIN)
        {
            self.look_for_updates(ctx);
        }
    }

    /// The question, or the news about a new version, above the files.
    pub(super) fn about_updates(&mut self, ui: &mut Ui) {
        let Some(updates) = &self.updates else { return };
        let colors = palette(ui);
        let words = |ui: &mut Ui, text: String| {
            ui.add(egui::Label::new(egui::RichText::new(text).color(colors.ink)).wrap());
        };
        let main = |ui: &mut Ui, text: &str, is_free| {
            let text = egui::RichText::new(text).color(colors.back);
            ui.add_enabled(is_free, Button::new(text).fill(colors.accent)).clicked()
        };
        let package = updates.package();
        let mut choice = None;
        let mut strip = |ui: &mut Ui, draw: &mut dyn FnMut(&mut Ui, &mut Option<Choice>)| {
            let frame = egui::Frame::new().fill(colors.side).inner_margin(10.0).corner_radius(10.0);
            frame.show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| draw(ui, &mut choice));
            });
        };
        match &updates.stage {
            Stage::Found(new) if !self.is_update_later => {
                let version = new.version;
                let is_free = !self.actions.busy();
                strip(ui, &mut |ui, choice| {
                    words(ui, format!("GGBrowser {version} is available. You have {}.", Version::ours()));
                    let mut read = "What's new";
                    if let Some(package) = package {
                        let (how, command) = package.how(version);
                        words(ui, how.into());
                        // The command is easier to read in one piece.
                        ui.end_row();
                        ui.add(egui::Label::new(egui::RichText::new(&command).monospace().color(colors.ink)).wrap());
                        if main(ui, "Copy the command", true) {
                            *choice = Some(Choice::Copy(command));
                        }
                        if package == Package::Deb {
                            read = "Open the download page";
                        }
                    } else if main(ui, "Install and reopen", is_free) {
                        *choice = Some(Choice::Install);
                    }
                    for (text, one) in [
                        (read, Choice::Read(version)),
                        ("Skip this version", Choice::Skip(version)),
                        ("Later", Choice::Later),
                    ] {
                        if ui.button(text).clicked() {
                            *choice = Some(one);
                        }
                    }
                });
            }
            Stage::Loading(new) => {
                strip(ui, &mut |ui, _| {
                    ui.spinner();
                    words(ui, format!("Getting GGBrowser {}…", new.version));
                });
            }
            Stage::Installing(new) => strip(ui, &mut |ui, _| {
                words(
                    ui,
                    format!(
                        "Installing GGBrowser {}. Windows asks for permission, then this window closes and opens again.",
                        new.version
                    ),
                );
            }),
            // Not at the same time as the question about search.
            _ if self.settings.updates().is_none() && !self.is_welcome() => {
                strip(ui, &mut |ui, choice| {
                    let (question, then) = if package.is_some() {
                        ("Look for new versions automatically?", "shows you how to install it")
                    } else {
                        ("Turn on automatic updates?", "asks you before installing it")
                    };
                    let text = format!(
                        "{question} GGBrowser then asks GitHub once a day whether there is a new version, and {then}. \
                         It sends nothing about you or your files."
                    );
                    words(ui, text);
                    if main(ui, "Turn on", true) {
                        *choice = Some(Choice::Decide(true));
                    }
                    if ui.button("No, I'll check myself").clicked() {
                        *choice = Some(Choice::Decide(false));
                    }
                });
            }
            _ => {}
        }
        let Some(choice) = choice else { return };
        let ctx = ui.ctx().clone();
        let stays = matches!(choice, Choice::Read(_) | Choice::Copy(_));
        match choice {
            Choice::Decide(by_itself) => self.update_by_itself(by_itself, &ctx),
            Choice::Install => {
                if let Some(updates) = &mut self.updates {
                    updates.install(&ctx);
                }
            }
            Choice::Read(version) => {
                if let Err(error) = open::web(&page(version)) {
                    self.hint = Some(format!("Can't open the web page: {error}"));
                }
            }
            Choice::Copy(command) => {
                ctx.copy_text(command);
                self.hint = Some("Copied. Paste it in a terminal.".into());
            }
            Choice::Skip(version) => {
                self.settings.edit(Edit::Skip(version));
                self.is_update_later = true;
            }
            Choice::Later => self.is_update_later = true,
        }
        if !stays {
            // The button is gone, and the keys go back to the search box.
            ctx.memory_mut(|memory| {
                if let Some(focused) = memory.focused() {
                    memory.surrender_focus(focused);
                }
            });
        }
        ctx.request_repaint();
    }
}
