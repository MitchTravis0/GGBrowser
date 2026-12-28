//! The guide over the darkened window: a tour, and all keys.

use eframe::egui::RichText;

use super::commands::{Do, about};
use super::*;

/// A part of the window that the tour shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Mark {
    Bar,
    Filters,
    Side,
    List,
    Preview,
    /// One of the buttons at the top.
    Button(Icon),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Tour,
    Keys,
}

/// The open guide.
pub struct Guide {
    pub tab: Tab,
    pub step: usize,
    /// What the list of keys is searched for.
    find: String,
    /// Whether the keys have to go to the button or box that is most likely needed.
    is_new: bool,
}

struct Step {
    icon: Icon,
    title: &'static str,
    text: &'static str,
    /// Something to press or type, and what it does.
    lines: Vec<(&'static str, &'static str)>,
    marks: &'static [Mark],
}

const STEPS: usize = 9;

fn step(at: usize) -> Step {
    let key = |action| about(action).1;
    match at {
        0 => Step {
            icon: Icon::Search,
            title: "Find anything",
            text: "Just start typing, there is no need to click anywhere. From Home, this looks on all drives. In a \
                   folder, it looks only there and in the folders inside.",
            lines: vec![
                ("Enter", "Open the best result, or the one you selected"),
                (key(Do::ShowInFolder), "Show it in its folder"),
                ("Escape", "Clear the search"),
            ],
            marks: &[Mark::Bar],
        },
        1 => Step {
            icon: Icon::More,
            title: "Narrow it down",
            text: "While you search, buttons for kind, date and size appear below the bar. You can also type these:",
            lines: vec![
                ("ext:pdf,docx", "Only these kinds of files"),
                ("size:>100m", "Larger than 100 MB"),
                ("date:2024", "Changed in 2024"),
                (key(Do::SaveSearch), "Keep the search in the side bar, under a name"),
            ],
            marks: &[Mark::Bar, Mark::Filters],
        },
        2 => Step {
            icon: Icon::Folder,
            title: "Get around",
            text: "Your drives and pinned folders are on the left. The bar at the top shows where you are: click a \
                   folder in it to go there, or paste a path and press Enter.",
            lines: vec![
                (key(Do::Back), "Go back"),
                (key(Do::Up), "Go to the folder above"),
                (key(Do::Pin), "Pin the open folder, or unpin it"),
            ],
            marks: &[Mark::Side, Mark::Bar],
        },
        3 => Step {
            icon: Icon::Document,
            title: "Work with files",
            text: "Right-click anything to see all you can do with it. Copying, moving, renaming and deleting can be \
                   undone, except deleting permanently.",
            lines: vec![
                (key(Do::Rename), "Rename. With several selected, all at once"),
                (key(Do::Copy), "Copy. Ctrl+X cuts and Ctrl+V pastes, also from and to other programs"),
                (key(Do::Delete), if cfg!(windows) { "Move to the Recycle Bin" } else { "Move to the trash" }),
                (key(Do::Undo), "Undo the last change"),
            ],
            marks: &[Mark::List],
        },
        4 => Step {
            icon: Icon::Split,
            title: "Tabs and two sides",
            text: "Keep several folders open in tabs, or show two side by side and drag files from one to the other.",
            lines: vec![
                (key(Do::NewTab), "New tab"),
                (key(Do::Split), "Two folders side by side, on or off"),
                (key(Do::OtherSide), "Go to the other side"),
            ],
            marks: &[Mark::Button(Icon::Split)],
        },
        5 => Step {
            icon: Icon::Panel,
            title: "See what is inside",
            text: "The preview on the right shows pictures and text without opening them. The grid shows a whole \
                   folder of pictures.",
            lines: vec![(key(Do::Preview), "Preview, on or off"), (key(Do::Grid), "Show as grid or list")],
            marks: &[Mark::Preview, Mark::Button(Icon::Panel), Mark::Button(Icon::Grid), Mark::Button(Icon::List)],
        },
        6 => Step {
            icon: Icon::Space,
            title: "Find what takes space",
            text: "A map of the open folder or drive, where larger blocks take more space. Click a block to see which \
                   file it is.",
            lines: vec![
                (key(Do::Space), "Show the map, or the files again"),
                (key(Do::Twins), "Find duplicate files, and keep one of each"),
            ],
            marks: &[Mark::Button(Icon::Space)],
        },
        7 => Step {
            icon: Icon::Archive,
            title: "Archives",
            text: "ZIP, 7z and tar files open like folders. You can look around in them, search, and copy files out \
                   without extracting everything.",
            lines: vec![
                ("Right-click", "Extract here, or to another folder"),
                ("Right-click", "Compress files into a new archive"),
            ],
            marks: &[Mark::List],
        },
        _ => Step {
            icon: Icon::Help,
            title: "Everything else",
            text: "All actions are in one list that you can search, so you don't have to remember any keys. Look there \
                   for “Search from anywhere” to open GGBrowser from any program.",
            lines: vec![("Ctrl+K", "All actions"), (key(Do::Help), "This guide and all keys")],
            marks: &[Mark::Button(Icon::More), Mark::Button(Icon::Help)],
        },
    }
}

/// Something in the list of keys.
enum Line {
    /// With the name and key that it has everywhere else.
    Action(Do),
    Other(&'static str, &'static str),
}

use Line::{Action, Other};

const ALTERNATIVES: &[Line] =
    if cfg!(windows) { &[Other("Ctrl+Insert", "Copy"), Other("Shift+Insert", "Paste")] } else { &[] };

const GROUPS: [(&str, &[Line]); 9] = [
    (
        "Search",
        &[
            Other("Any letter", "Start searching, without clicking anywhere"),
            Action(Do::ShowInFolder),
            Action(Do::SaveSearch),
            Other("Escape", "Clear the search, then the selection"),
            Other("Ctrl+Alt+F", "Search from any program, once you have set that up"),
        ],
    ),
    (
        "Getting around",
        &[
            Action(Do::Open),
            Action(Do::Back),
            Action(Do::Forward),
            Action(Do::Up),
            Other("Backspace", "Go to the folder above, if nothing is typed"),
            Action(Do::Refresh),
            Action(Do::Pin),
            Other("Tab", "Go to the next button. Escape leads back to the search"),
        ],
    ),
    (
        "Selecting",
        &[
            Other("Up / Down", "Select the file above or below. In a grid also Left and Right"),
            Other("Page Up / Page Down", "Go up or down by a page"),
            Other("Shift+Up / Shift+Down", "Select several in a row"),
            Other("Ctrl+Up / Ctrl+Down", "Go on without changing what is selected"),
            Other("Ctrl+Space", "Add or remove the file reached that way"),
            Action(Do::SelectAll),
        ],
    ),
    (
        "Files",
        &[
            Action(Do::Copy),
            Action(Do::Cut),
            Action(Do::Paste),
            Action(Do::CopyPath),
            Action(Do::NewFolder),
            Action(Do::Rename),
            Action(Do::Delete),
            Action(Do::DeleteForGood),
            Action(Do::Undo),
            Action(Do::Properties),
        ],
    ),
    ("Other keys for files", ALTERNATIVES),
    (
        "View",
        &[
            Action(Do::Grid),
            Action(Do::Preview),
            Action(Do::Space),
            Action(Do::Twins),
            Action(Do::SortName),
            Action(Do::SortSize),
            Action(Do::SortDate),
        ],
    ),
    (
        "Tabs and sides",
        &[
            Action(Do::NewTab),
            Action(Do::CloseTab),
            Action(Do::NextTab),
            Other("Ctrl+Shift+Tab", "Previous tab"),
            Action(Do::Split),
            Action(Do::OtherSide),
        ],
    ),
    (
        "Mouse",
        &[
            Other("Double-click", "Open"),
            Other("Right-click", "Show what can be done"),
            Other("Middle-click", "Open a folder in a new tab"),
            Other("Ctrl+Click", "Add to the selection, or remove from it"),
            Other("Shift+Click", "Select everything up to here"),
            Other("Shift+Drag", "Move, also to another drive"),
            Other("Ctrl+Drag", "Copy, also on the same drive"),
            Other("Side buttons", "Go back or forward"),
        ],
    ),
    ("Help", &[Other("Ctrl+K", "All actions, with a box to search in them"), Action(Do::Help)]),
];

impl Line {
    fn parts(&self) -> (&'static str, &'static str) {
        match self {
            Action(action) => {
                let (name, key) = about(*action);
                (key, name)
            }
            Other(key, name) => (key, name),
        }
    }
}

/// Keys that belong together, each on its own cap.
fn caps(ui: &mut Ui, keys: &str) {
    let colors = palette(ui);
    ui.spacing_mut().item_spacing.x = 4.0;
    for (at, keys) in keys.split(" / ").enumerate() {
        if at > 0 {
            ui.label(RichText::new("/").size(12.5).color(colors.muted));
        }
        for key in keys.split('+') {
            let frame = egui::Frame::new()
                .fill(colors.hover)
                .stroke(egui::Stroke::new(1.0, colors.line))
                .corner_radius(6)
                .inner_margin(egui::Margin::symmetric(7, 3));
            frame.show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(key).size(12.5).color(colors.ink)).extend());
            });
        }
    }
}

/// What is left of `all` without the holes.
fn around(all: Rect, holes: &[Rect]) -> Vec<Rect> {
    let mut rest = vec![all];
    for hole in holes {
        rest = rest
            .into_iter()
            .flat_map(|part| {
                let hole = hole.intersect(part);
                if !hole.is_positive() {
                    return vec![part];
                }
                let beside = |left, right| Rect::from_min_max(pos2(left, hole.top()), pos2(right, hole.bottom()));
                vec![
                    Rect::from_min_max(part.min, pos2(part.right(), hole.top())),
                    Rect::from_min_max(pos2(part.left(), hole.bottom()), part.max),
                    beside(part.left(), hole.left()),
                    beside(hole.right(), part.right()),
                ]
            })
            .filter(Rect::is_positive)
            .collect();
    }
    rest
}

impl Window {
    /// The guide, if it is open.
    pub fn guide(&self) -> Option<&Guide> {
        self.guide.as_ref()
    }

    pub(super) fn open_guide(&mut self) {
        self.naming = None;
        self.guide = Some(Guide { tab: Tab::Tour, step: 0, find: String::new(), is_new: true });
    }

    pub(super) fn mark(&mut self, mark: Mark, place: Rect) {
        self.marks.push((mark, place));
    }

    /// Everything gets dark, except for these parts.
    fn darken(&self, ctx: &egui::Context, marks: &[Mark]) {
        let all = ctx.content_rect();
        let holes: Vec<_> = self
            .marks
            .iter()
            .filter(|(mark, _)| marks.contains(mark))
            .map(|(_, place)| place.expand(3.0).intersect(all.shrink(2.0)))
            .collect();
        // Above the window and below the guide.
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Middle, Id::unique("dark")));
        for part in around(all, &holes) {
            painter.rect_filled(part, 0.0, Color32::from_black_alpha(150));
        }
        let accent = ctx.global_style().visuals.selection.stroke.color;
        for hole in holes {
            painter.rect_stroke(hole, 2.0, egui::Stroke::new(2.0, accent), egui::StrokeKind::Inside);
        }
    }

    pub(super) fn show_guide(&mut self, ctx: &egui::Context) {
        let Some(mut guide) = self.guide.take() else { return };
        let is_tour = guide.tab == Tab::Tour;
        self.darken(ctx, if is_tour { step(guide.step).marks } else { &[] });
        let screen = ctx.content_rect().size();
        let size = vec2(720.0_f32.min(screen.x - 80.0), 400.0_f32.min(screen.y - 150.0));
        let mut is_done = false;
        let modal = egui::Modal::new(Id::unique("guide")).backdrop_color(Color32::TRANSPARENT);
        let modal = modal.frame(theme::question(ctx)).show(ctx, |ui| {
            ui.set_width(size.x);
            let id = ui.unique_id();
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_role(egui::Role::Dialog);
                node.set_modal();
                node.set_label("Guide");
            });
            ui.horizontal(|ui| {
                for (tab, name) in [(Tab::Tour, "Tour"), (Tab::Keys, "Keyboard shortcuts")] {
                    let text = RichText::new(name).font(theme::strong(15.0));
                    if ui.selectable_label(guide.tab == tab, text).clicked() && guide.tab != tab {
                        (guide.tab, guide.is_new) = (tab, true);
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                    is_done = icon_button(ui, Icon::Close, 30.0, true, "Close", "Escape");
                });
            });
            ui.add_space(4.0);
            ui.separator();
            ui.add_space(8.0);
            if guide.tab == Tab::Tour {
                is_done |= guide.show_tour(ui, size);
            } else {
                // As high as the tour, so that nothing jumps.
                ui.allocate_ui_with_layout(size, egui::Layout::top_down(Align::Min), |ui| {
                    ui.set_min_height(size.y);
                    guide.show_keys(ui, size.y);
                });
            }
        });
        // The key that opened it.
        let is_new = ctx.input(|input| input.events.iter().any(|event| is_new_press(event, Key::F1)));
        let is_closed = ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::F1)) && is_new;
        if !(is_done || is_closed || modal.should_close()) {
            self.guide = Some(guide);
            return;
        }
        // The keys go back to the search box.
        ctx.memory_mut(|memory| {
            if let Some(focused) = memory.focused() {
                memory.surrender_focus(focused);
            }
        });
        ctx.request_repaint();
    }
}

impl Guide {
    /// For pictures: at a step of the tour, or else with the keys.
    pub(super) fn at(self, step: Option<usize>) -> Self {
        let tab = if step.is_some() { Tab::Tour } else { Tab::Keys };
        Self { tab, step: step.unwrap_or_default().min(STEPS - 1), ..self }
    }

    fn go(&mut self, step: usize) {
        (self.step, self.is_new) = (step, true);
    }

    /// Whether it is over.
    fn show_tour(&mut self, ui: &mut Ui, size: egui::Vec2) -> bool {
        let colors = palette(ui);
        let mut is_done = false;
        let turn = ui.input_mut(|input| {
            input.count_and_consume_key(Modifiers::NONE, Key::ArrowRight) as isize
                - input.count_and_consume_key(Modifiers::NONE, Key::ArrowLeft) as isize
        });
        if turn != 0 {
            self.go(self.step.saturating_add_signed(turn).min(STEPS - 1));
        }
        let with_list = size.x > 560.0;
        ui.allocate_ui_with_layout(size, egui::Layout::left_to_right(Align::Min), |ui| {
            ui.set_min_height(size.y);
            if with_list {
                ui.allocate_ui_with_layout(vec2(190.0, size.y), egui::Layout::top_down_justified(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ScrollArea::vertical().id_salt("steps").show(ui, |ui| {
                        for at in 0..STEPS {
                            let button = side_row(ui, step(at).icon, step(at).title, at == self.step, ("step", at));
                            if button.clicked() {
                                self.go(at);
                            }
                        }
                    });
                });
                ui.add_space(14.0);
            }
            ui.vertical(|ui| {
                let Step { icon, title, text, lines, .. } = step(self.step);
                ScrollArea::vertical().id_salt("step").max_height(size.y - 46.0).auto_shrink(false).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (place, _) = ui.allocate_exact_size(vec2(34.0, 34.0), Sense::hover());
                        icons::draw(ui.painter(), place.center(), 30.0, icon, colors.accent, colors.soft);
                        let title = ui.label(RichText::new(title).font(theme::strong(22.0)));
                        ui.ctx().accesskit_node_builder(title.id, |node| node.set_role(egui::Role::Heading));
                    });
                    ui.add_space(10.0);
                    ui.add(egui::Label::new(RichText::new(text).size(15.0)).wrap());
                    ui.add_space(14.0);
                    for (keys, what) in lines {
                        ui.horizontal(|ui| {
                            ui.scope(|ui| {
                                ui.set_min_width(120.0);
                                caps(ui, keys);
                            });
                            ui.add_space(6.0);
                            ui.add(egui::Label::new(RichText::new(what).color(colors.muted)).wrap());
                        });
                        ui.add_space(4.0);
                    }
                });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(self.step > 0, Button::new("Back")).clicked() {
                        self.go(self.step - 1);
                    }
                    ui.label(RichText::new(format!("{} of {STEPS}", self.step + 1)).color(colors.muted));
                    ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                        let is_last = self.step + 1 == STEPS;
                        let text = RichText::new(if is_last { "Done" } else { "Next" }).color(colors.back);
                        let next = ui.add(Button::new(text).fill(colors.accent));
                        // Also if it was lost, such as when the window got narrow.
                        if std::mem::take(&mut self.is_new) || ui.memory(|memory| memory.focused().is_none()) {
                            next.request_focus();
                        }
                        if next.has_focus() {
                            draw_focus(ui, next.rect.expand(3.0));
                        }
                        if next.clicked() && is_last {
                            is_done = true;
                        } else if next.clicked() {
                            self.go(self.step + 1);
                        }
                    });
                });
            });
        });
        is_done
    }

    fn show_keys(&mut self, ui: &mut Ui, height: f32) {
        let colors = palette(ui);
        let hint = "Search for a key or what it does";
        let field = ui.add(egui::TextEdit::singleline(&mut self.find).hint_text(hint).desired_width(f32::INFINITY));
        ui.ctx().accesskit_node_builder(field.id, |node| node.set_label(hint));
        if std::mem::take(&mut self.is_new) || ui.memory(|memory| memory.focused().is_none()) {
            field.request_focus();
        }
        ui.add_space(6.0);
        let words: Vec<_> = self.find.split_whitespace().map(str::to_lowercase).collect();
        // The box has no use for these.
        let scroll: f32 = ui.input_mut(|input| {
            [(Key::ArrowDown, 1.0), (Key::ArrowUp, -1.0), (Key::PageDown, 8.0), (Key::PageUp, -8.0)]
                .map(|(key, lines)| input.count_and_consume_key(Modifiers::NONE, key) as f32 * lines * 32.0)
                .iter()
                .sum()
        });
        let left = height - 46.0;
        // At once, because each key would start a slow movement again.
        let area = ScrollArea::vertical().id_salt("keys").max_height(left).auto_shrink(false).animated(false);
        area.show(ui, |ui| {
            ui.set_min_height(left);
            if scroll != 0.0 {
                ui.scroll_with_delta(vec2(0.0, -scroll));
            }
            ui.spacing_mut().item_spacing.y = 2.0;
            let mut is_empty = true;
            for (title, lines) in GROUPS {
                let found: Vec<_> = lines
                    .iter()
                    .map(Line::parts)
                    .filter(|(key, name)| {
                        let all = format!("{title} {key} {name}").to_lowercase();
                        words.iter().all(|word| all.contains(word))
                    })
                    .collect();
                if found.is_empty() {
                    continue;
                }
                if !std::mem::take(&mut is_empty) {
                    ui.add_space(12.0);
                }
                let title = ui.label(RichText::new(title).font(theme::strong(15.0)).color(colors.accent));
                ui.ctx().accesskit_node_builder(title.id, |node| node.set_role(egui::Role::Heading));
                for (key, name) in found {
                    ui.horizontal(|ui| {
                        ui.set_min_height(30.0);
                        ui.label(name);
                        ui.with_layout(egui::Layout::right_to_left(Align::Center), |ui| {
                            ui.add_space(10.0);
                            // From the left again, or the keys would come in the wrong order.
                            ui.allocate_ui_with_layout(
                                vec2(width(ui, key), 24.0),
                                egui::Layout::left_to_right(Align::Center),
                                |ui| caps(ui, key),
                            );
                        });
                    });
                }
            }
            if is_empty {
                ui.label(RichText::new("No key for that").color(colors.muted));
            }
        });
    }
}

/// How wide `caps` gets.
fn width(ui: &Ui, keys: &str) -> f32 {
    let text = |text: &str| {
        ui.painter().layout_no_wrap(text.to_owned(), FontId::proportional(12.5), Color32::PLACEHOLDER).size().x
    };
    let caps: Vec<_> = keys.split(" / ").flat_map(|keys| keys.split('+')).collect();
    let slashes = keys.matches(" / ").count() as f32;
    let keys: f32 = caps.iter().map(|key| text(key) + 16.0 + 4.0).sum();
    keys + slashes * (text("/") + 4.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dark_leaves_the_holes_out() {
        let all = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 80.0));
        let holes = [
            Rect::from_min_max(pos2(10.0, 10.0), pos2(30.0, 20.0)),
            Rect::from_min_max(pos2(20.0, 15.0), pos2(50.0, 60.0)),
            Rect::from_min_max(pos2(0.0, 70.0), pos2(100.0, 80.0)),
        ];
        let parts = around(all, &holes);
        for x in 0..100 {
            for y in 0..80 {
                let at = pos2(x as f32 + 0.5, y as f32 + 0.5);
                let count = parts.iter().filter(|part| part.contains(at)).count();
                assert_eq!(count, usize::from(!holes.iter().any(|hole| hole.contains(at))), "{at:?}");
            }
        }
        assert_eq!(around(all, &[]), [all]);
    }

    #[test]
    fn every_key_is_listed_once() {
        let listed: Vec<_> = GROUPS.iter().flat_map(|(_, lines)| lines.iter()).map(Line::parts).collect();
        for (key, name) in commands::with_keys() {
            assert_eq!(listed.iter().filter(|one| **one == (key, name)).count(), 1, "{key}, {name}");
        }
        for (at, (key, name)) in listed.iter().enumerate() {
            assert!(!key.is_empty() && !name.is_empty(), "{key} {name}");
            let is_double = |(other, _): &&(&str, &str)| other == key;
            assert!(!listed[..at].iter().any(|one| is_double(&one)), "{key} twice");
        }
    }

    /// The examples have to work.
    #[test]
    fn the_tour_is_right() {
        for at in 0..STEPS {
            let Step { title, text, lines, marks, .. } = step(at);
            assert!(!title.is_empty() && !text.is_empty() && !lines.is_empty() && !marks.is_empty());
            for (key, what) in lines {
                assert!(!key.is_empty(), "{what}");
                if key.contains(':') {
                    assert!(key.parse::<ggb_core::Query>().is_ok(), "{key}");
                }
            }
        }
        assert!((1..STEPS).all(|at| step(at).title != step(at - 1).title));
    }
}
