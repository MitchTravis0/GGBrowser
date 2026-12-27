//! The box for the keys that open the search from any program.

use std::sync::mpsc::{Receiver, channel};

use eframe::egui::RichText;

use super::*;
use crate::shortcut::{Keys, Shortcut, State};

/// The program as packages on Linux install it.
const COMMAND: &str = "ggbrowser";

/// The open box.
pub struct Asking {
    pub keys: Keys,
    pub state: State,
    pub problem: Option<String>,
    is_new: bool,
}

/// Keys on their way to being turned on, or off if there are none.
struct Running {
    keys: Option<Keys>,
    done: Receiver<Result<(), String>>,
}

/// The keys, and the box if it is open.
#[derive(Default)]
pub(super) struct Anywhere {
    /// `None` where programs can't do it themselves.
    system: Option<Arc<dyn Shortcut>>,
    asking: Option<Asking>,
    /// Turning them on or off takes a moment.
    running: Option<Running>,
    /// Calls from the program that waits.
    called: Option<Receiver<()>>,
}

impl Anywhere {
    pub(super) fn new(system: Option<Arc<dyn Shortcut>>) -> Self {
        if let Some(system) = system.clone() {
            std::thread::spawn(move || system.ensure());
        }
        Self { system, ..Self::default() }
    }

    pub(super) fn is_asking(&self) -> bool {
        self.asking.is_some()
    }
}

impl Window {
    /// Where calls come from when the keys are pressed.
    pub fn take_calls(&mut self, called: Receiver<()>) {
        self.anywhere.called = Some(called);
    }

    pub fn shortcut(&self) -> Option<&Asking> {
        self.anywhere.asking.as_ref()
    }

    pub(super) fn can_have_shortcut(&self) -> bool {
        self.anywhere.running.is_none() && (self.anywhere.system.is_some() || cfg!(not(windows)))
    }

    pub(super) fn ask_for_shortcut(&mut self) {
        let state = self.anywhere.system.as_ref().map(|system| system.state()).unwrap_or_default();
        let keys = state.keys.unwrap_or(Keys::USUAL);
        self.anywhere.asking = Some(Asking { keys, state, problem: None, is_new: true });
    }

    /// Ready to type what to search everywhere. The open folders stay in their tabs.
    fn search_anywhere(&mut self, ctx: &egui::Context) {
        // A question has to be answered first.
        if self.is_asking() {
            return;
        }
        self.naming = None;
        if self.place.is_some() || self.is_space {
            match self.home_tab() {
                Some(at) => self.select_tab(at),
                None => self.new_tab(None),
            }
        }
        self.text.clear();
        // The box takes them when nothing else has them.
        ctx.memory_mut(|memory| {
            if let Some(id) = memory.focused() {
                memory.surrender_focus(id);
            }
        });
    }

    /// Before the box is drawn, so that the first letter goes there.
    pub(super) fn take_call(&mut self, ctx: &egui::Context) {
        let calls = self.anywhere.called.as_ref().map_or(0, |called| called.try_iter().count());
        if calls > 0 {
            self.search_anywhere(ctx);
        }
    }

    pub(super) fn follow_shortcut(&mut self, ctx: &egui::Context) {
        let result =
            self.anywhere.running.as_ref().and_then(|running| Some((running.keys, running.done.try_recv().ok()?)));
        if let Some((keys, result)) = result {
            self.anywhere.running = None;
            match (result, keys) {
                (Ok(()), Some(keys)) => {
                    self.anywhere.asking = None;
                    self.hint = Some(format!("Press {keys} in any program to search."));
                }
                (Ok(()), None) => {
                    self.anywhere.asking = None;
                    self.hint = Some("The shortcut is off.".into());
                }
                (Err(why), _) => {
                    if let Some(asking) = &mut self.anywhere.asking {
                        asking.problem = Some(why);
                    }
                }
            }
        }
        if cfg!(windows) { self.show_shortcut(ctx) } else { self.explain_shortcut(ctx) }
    }

    fn set_shortcut(&mut self, keys: Option<Keys>, ctx: &egui::Context) {
        let Some(system) = self.anywhere.system.clone() else { return };
        let (send, done) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = send.send(system.set(keys));
            ctx.request_repaint();
        });
        self.anywhere.running = Some(Running { keys, done });
    }

    fn show_shortcut(&mut self, ctx: &egui::Context) {
        let is_running = self.anywhere.running.is_some();
        let Some(asking) = &mut self.anywhere.asking else { return };
        let mut wish = None;
        let mut is_closed = false;
        // Before the buttons can take them.
        if !is_running {
            ctx.input_mut(|input| {
                input.events.retain(|event| {
                    let egui::Event::Key { key, modifiers, pressed: true, .. } = event else { return true };
                    let held =
                        [modifiers.ctrl, modifiers.alt, modifiers.shift].into_iter().filter(|held| *held).count();
                    if held < 2 {
                        return true;
                    }
                    match Keys::pressed(*modifiers, *key) {
                        Some(keys) => (asking.keys, asking.problem) = (keys, None),
                        None if *key == Key::Tab => return true,
                        None => asking.problem = Some("Use a letter, a digit, Space or F1 to F12.".into()),
                    }
                    false
                });
            });
        }
        let Asking { keys, state, problem, is_new } = asking;
        let modal = in_a_box(ctx, "Search from anywhere", |ui| {
            ui.label("In any program, these keys bring GGBrowser to the front, ready to search:");
            ui.add_space(10.0);
            ui.vertical_centered(|ui| ui.label(RichText::new(keys.to_string()).font(theme::strong(22.0))));
            ui.add_space(10.0);
            ui.weak("To change them, hold at least two of Ctrl, Alt and Shift, and press a key.");
            ui.add_space(6.0);
            ui.weak(
                "While this is on, a small program without a window waits for the keys. It starts when you sign in.",
            );
            let missing = state.keys.is_some() && !state.is_waiting;
            let missing = missing.then_some("It is on, but nothing waits for the keys. Another program may use them.");
            // Also when it is empty, or the buttons below would become other ones and lose the keys.
            ui.add_space(8.0);
            ui.colored_label(ui.visuals().error_fg_color, problem.as_deref().or(missing).unwrap_or_default());
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let is_same = state.keys == Some(*keys) && state.is_waiting;
                let text = if state.keys.is_some() { "Use these keys" } else { "Turn on" };
                let button = ui.add_enabled(!is_running && !is_same, Button::new(text));
                if button.clicked() {
                    wish = Some(Some(*keys));
                }
                if state.keys.is_some() && ui.add_enabled(!is_running, Button::new("Turn off")).clicked() {
                    wish = Some(None);
                }
                let close = ui.button(if is_same { "Close" } else { "Cancel" });
                if std::mem::take(is_new) {
                    if is_same { &close } else { &button }.request_focus();
                }
                is_closed = close.clicked();
                if is_running {
                    ui.spinner();
                }
            });
        });
        if (is_closed || modal) && !is_running {
            self.anywhere.asking = None;
        } else if let Some(keys) = wish {
            self.set_shortcut(keys, ctx);
        }
    }

    /// On Linux only the desktop can do it.
    fn explain_shortcut(&mut self, ctx: &egui::Context) {
        let Some(asking) = &mut self.anywhere.asking else { return };
        let is_hyprland = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some();
        let text = if is_hyprland { format!("bind = CTRL ALT, F, exec, {COMMAND}") } else { COMMAND.into() };
        let mut is_closed = false;
        let mut is_copied = false;
        let modal = in_a_box(ctx, "Search from anywhere", |ui| {
            ui.label(if is_hyprland {
                "Add this line to your Hyprland settings. Then Ctrl+Alt+F opens GGBrowser from any program, ready to search:"
            } else {
                "In the settings of your desktop, under keyboard shortcuts, add one that runs this command. It opens GGBrowser, ready to search:"
            });
            ui.add_space(8.0);
            ui.label(RichText::new(&text).monospace());
            if is_hyprland {
                ui.add_space(8.0);
                ui.weak("They are usually in ~/.config/hypr. On Omarchy: bindings.conf.");
            }
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let copy = ui.button("Copy");
                if std::mem::take(&mut asking.is_new) {
                    copy.request_focus();
                }
                is_copied = copy.clicked();
                is_closed = ui.button("Close").clicked();
            });
        });
        if is_copied {
            ctx.copy_text(text);
            self.hint = Some("Copied.".into());
        }
        if is_closed || is_copied || modal {
            self.anywhere.asking = None;
        }
    }
}

/// Returns whether it is to be closed.
pub(super) fn in_a_box(ctx: &egui::Context, title: &str, content: impl FnOnce(&mut Ui)) -> bool {
    let modal = egui::Modal::new(Id::unique(("box", title))).frame(theme::question(ctx)).show(ctx, |ui| {
        ui.set_width(440.0);
        let id = ui.unique_id();
        ui.ctx().accesskit_node_builder(id, |node| {
            node.set_role(egui::Role::Dialog);
            node.set_modal();
            node.set_label(title);
        });
        ui.label(RichText::new(title).font(theme::strong(17.0)));
        ui.add_space(8.0);
        content(ui);
    });
    modal.should_close()
}
