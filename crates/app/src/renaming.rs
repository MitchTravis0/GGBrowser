//! The box where many things get new names: by replacing a part, or by a pattern. It shows every name beforehand.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};

use eframe::egui::{self, Button, Id, Modal, RichText, ScrollArea, TextEdit};
use ggb_core::fold_char;

use crate::actions::{self, Identity, Problem};
use crate::extracting::Choice;
use crate::folder::literal;
use crate::packing::show_edges;
use crate::process::local_time;
use crate::renames::{Wish, key};
use crate::text;
use crate::theme;
use crate::trash::Chosen;

const NAME: &str = "{name}";
const NUMBER: &str = "{number}";
const DATE: &str = "{date}";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Way {
    /// Replaces a part of the names.
    Replace,
    /// Makes them after a pattern.
    Pattern,
}

struct Item {
    path: PathBuf,
    /// `None` if it has characters that can't be typed.
    name: Option<String>,
    /// Where its extension begins.
    stem: usize,
    modified: Option<i64>,
}

/// What it will be called.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Preview {
    pub old: String,
    /// `None` if it keeps its name.
    pub new: Option<String>,
    pub problem: Option<String>,
}

/// Read on another thread, because the drive may be asleep.
struct Known {
    who: Vec<Result<Identity, Problem>>,
    /// Every name in the folders.
    names: HashMap<PathBuf, HashSet<OsString>>,
}

pub struct Question {
    /// In the order of the list.
    items: Vec<Item>,
    pub way: Way,
    pub find: String,
    pub with: String,
    /// Whether capitals matter.
    pub is_exact: bool,
    /// Whether it also replaces in what is after the last dot.
    pub in_extension: bool,
    pub pattern: String,
    /// The first number, as it is typed. Zeros in front of it stay.
    pub start: String,
    known: Option<Known>,
    reading: Receiver<Known>,
    /// Ends the reading when the box is closed.
    is_closed: Arc<AtomicBool>,
    is_new: bool,
    /// Those with problems first.
    previews: Vec<Preview>,
    problems: usize,
    changes: usize,
}

impl Drop for Question {
    fn drop(&mut self) {
        self.is_closed.store(true, Ordering::Relaxed);
    }
}

impl Question {
    pub fn new(chosen: Vec<Chosen>, ctx: &egui::Context) -> Self {
        let items: Vec<_> = chosen
            .into_iter()
            .map(|Chosen { path, is_dir, modified, .. }| {
                let name = path.file_name().and_then(|name| name.to_str()).map(str::to_owned);
                let whole = name.as_ref().map_or(0, String::len);
                let dot = name.as_ref().filter(|_| !is_dir).and_then(|name| name.rfind('.'));
                Item { path, name, stem: dot.filter(|dot| *dot > 0).unwrap_or(whole), modified }
            })
            .collect();
        let ((send, reading), is_closed) = (channel(), Arc::new(AtomicBool::new(false)));
        let paths: Vec<_> = items.iter().map(|item| item.path.clone()).collect();
        let (ctx, stop) = (ctx.clone(), is_closed.clone());
        std::thread::spawn(move || {
            if let Some(known) = read(&paths, &stop) {
                let _ = send.send(known);
                ctx.request_repaint();
            }
        });
        let mut question = Self {
            items,
            way: Way::Replace,
            find: String::new(),
            with: String::new(),
            is_exact: false,
            in_extension: false,
            pattern: format!("{NAME} {NUMBER}"),
            start: "1".into(),
            known: None,
            reading,
            is_closed,
            is_new: true,
            previews: Vec::new(),
            problems: 0,
            changes: 0,
        };
        question.look();
        question
    }

    /// What everything will be called, those with problems first.
    pub fn previews(&self) -> &[Preview] {
        &self.previews
    }

    /// How many things it would rename. `None` if it can't be done, or isn't known yet.
    pub fn ready(&self) -> Option<usize> {
        (self.known.is_some() && self.problems == 0 && self.changes > 0).then_some(self.changes)
    }

    /// The new name of each, or `None` if it keeps its own.
    fn names(&self) -> Vec<Result<Option<String>, String>> {
        let start: Option<u64> = self.start.trim().parse().ok();
        let last = start.unwrap_or(0).saturating_add(self.items.len().saturating_sub(1) as u64);
        let digits = self.start.trim().len().max(last.to_string().len());
        let one = |(at, item): (usize, &Item)| {
            let Some(old) = &item.name else {
                return Err("It has characters that can't be typed. Leave it out.".into());
            };
            let (stem, extension) = old.split_at(item.stem);
            let new = match self.way {
                Way::Replace if self.in_extension => replace(old, &self.find, &self.with, self.is_exact),
                Way::Replace => replace(stem, &self.find, &self.with, self.is_exact)
                    .filter(|stem| !stem.is_empty() || extension.is_empty())
                    .map(|stem| stem + extension)
                    .or_else(|| replace(stem, &self.find, &self.with, self.is_exact)),
                Way::Pattern => {
                    let number = match start {
                        Some(start) => format!("{:0digits$}", start.saturating_add(at as u64)),
                        None if self.pattern.contains(NUMBER) => return Err("The first number isn't a number.".into()),
                        None => String::new(),
                    };
                    let date = item.modified.map(|modified| text::date(local_time(modified)));
                    let date = date.as_deref().and_then(|date| date.split(' ').next());
                    if date.is_none() && self.pattern.contains(DATE) {
                        return Err("It has no date.".into());
                    }
                    let new = fill(&self.pattern, &[(NAME, stem), (NUMBER, &number), (DATE, date.unwrap_or(""))]);
                    Some(if new.trim().is_empty() { String::new() } else { new.trim().to_owned() + extension })
                }
            };
            let new = new.filter(|new| new != old);
            match new.as_ref().map(|new| actions::check_name(new.as_ref())) {
                Some(Err(problem)) => Err(problem.explain(old, new.as_deref().unwrap_or_default())),
                _ => Ok(new),
            }
        };
        self.items.iter().enumerate().map(one).collect()
    }

    /// Works out all names again.
    pub fn look(&mut self) {
        let names = self.names();
        // Names that someone gives up are free. Only in the same folder, of course.
        let mut wanted: HashMap<(Option<&Path>, OsString), usize> = HashMap::new();
        let mut free = HashSet::new();
        for (item, new) in self.items.iter().zip(&names) {
            if let Ok(Some(new)) = new {
                *wanted.entry((item.path.parent(), key(new.as_ref()))).or_default() += 1;
                free.insert((item.path.parent(), key(item.path.file_name().unwrap_or_default())));
            }
        }
        let is_taken = |place: &(Option<&Path>, OsString)| {
            let names = self.known.as_ref().zip(place.0).and_then(|(known, folder)| known.names.get(folder));
            names.is_some_and(|names| names.contains(&place.1)) && !free.contains(place)
        };
        let mut previews: Vec<_> = self
            .items
            .iter()
            .zip(&names)
            .map(|(item, new)| {
                let old = crate::rename::name_of(&item.path);
                let (new, problem) = match new {
                    Err(problem) => (None, Some(problem.clone())),
                    Ok(None) => (None, None),
                    Ok(Some(new)) => {
                        let place = (item.path.parent(), key(new.as_ref()));
                        let problem = match wanted.get(&place) {
                            Some(2..) => Some("Several would get this name.".into()),
                            _ if is_taken(&place) => Some("Something else has this name already.".into()),
                            _ => None,
                        };
                        (Some(new.clone()), problem)
                    }
                };
                Preview { old, new, problem }
            })
            .collect();
        previews.sort_by_key(|one| one.problem.is_none());
        self.problems = previews.iter().take_while(|one| one.problem.is_some()).count();
        self.changes = previews.iter().filter(|one| one.new.is_some()).count();
        self.previews = previews;
    }

    /// Takes over what was read, once it is there.
    fn receive(&mut self) {
        if self.known.is_none()
            && let Ok(known) = self.reading.try_recv()
        {
            self.known = Some(known);
            self.look();
        }
    }

    /// What to do, if everything is all right.
    pub fn answer(&mut self) -> Option<Vec<Wish>> {
        self.look();
        self.ready()?;
        let names = self.names();
        let who = self.known.take()?.who;
        let items = self.items.iter().zip(names).zip(who);
        let wish = |((item, name), who): ((&Item, Result<Option<String>, String>), _)| {
            Some(Wish { from: item.path.clone(), who, name: name.ok()?? })
        };
        Some(items.filter_map(wish).collect())
    }

    pub(crate) fn show(&mut self, ctx: &egui::Context) -> (Choice, Option<Vec<Wish>>) {
        self.receive();
        let title = format!("Rename {} things", text::count(self.items.len() as u64));
        let (mut choice, mut wishes) = (Choice::None, None);
        let modal = Modal::new(Id::unique("renaming")).frame(theme::question(ctx)).show(ctx, |ui| {
            ui.set_width((ui.ctx().content_rect().width() - 80.0).clamp(300.0, 680.0));
            let id = ui.unique_id();
            ui.ctx().accesskit_node_builder(id, |node| {
                node.set_role(egui::Role::Dialog);
                node.set_modal();
                node.set_label(title.clone());
            });
            ui.label(RichText::new(&title).font(theme::strong(17.0)));
            ui.add_space(8.0);
            let old_way = self.way;
            ui.horizontal(|ui| {
                show_edges(ui);
                ui.radio_value(&mut self.way, Way::Replace, "Replace a part");
                ui.radio_value(&mut self.way, Way::Pattern, "New names");
            });
            ui.add_space(6.0);
            let mut is_changed = self.way != old_way;
            let mut fields = Vec::new();
            match self.way {
                Way::Replace => is_changed |= self.show_replace(ui, &mut fields),
                Way::Pattern => is_changed |= self.show_pattern(ui, &mut fields),
            }
            if std::mem::take(&mut self.is_new) || self.way != old_way {
                fields[0].request_focus();
            }
            if is_changed {
                self.look();
            }
            ui.add_space(8.0);
            self.show_previews(ui);
            ui.add_space(8.0);
            let is_enter =
                fields.iter().any(egui::Response::lost_focus) && ui.input(|input| input.key_pressed(egui::Key::Enter));
            let ready = self.ready();
            ui.horizontal(|ui| {
                let text = ready.map_or("Rename".into(), |count| format!("Rename {}", text::count(count as u64)));
                if ui.add_enabled(ready.is_some(), Button::new(text)).clicked() || (is_enter && ready.is_some()) {
                    wishes = self.answer();
                } else if is_enter {
                    // Otherwise the keys would go nowhere.
                    fields[0].request_focus();
                }
                if ui.button("Cancel").clicked() {
                    choice = Choice::Cancel;
                }
            });
        });
        if modal.should_close() { (Choice::Cancel, None) } else { (choice, wishes) }
    }

    fn show_replace(&mut self, ui: &mut egui::Ui, fields: &mut Vec<egui::Response>) -> bool {
        let mut is_changed = false;
        for (name, text) in [("Find", &mut self.find), ("Replace with", &mut self.with)] {
            let label = ui.label(name);
            let field = ui.add(TextEdit::singleline(text).desired_width(f32::INFINITY)).labelled_by(label.id);
            is_changed |= field.changed();
            fields.push(field);
            ui.add_space(4.0);
        }
        ui.horizontal(|ui| {
            show_edges(ui);
            is_changed |= ui.checkbox(&mut self.is_exact, "Match capitals").changed();
            is_changed |= ui.checkbox(&mut self.in_extension, "Also in the extension, such as .txt").changed();
        });
        is_changed
    }

    fn show_pattern(&mut self, ui: &mut egui::Ui, fields: &mut Vec<egui::Response>) -> bool {
        let label = ui.label("New name");
        let edit = TextEdit::singleline(&mut self.pattern).desired_width(f32::INFINITY);
        let field = ui.add(edit).labelled_by(label.id);
        let mut is_changed = field.changed();
        fields.push(field);
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            for (name, part) in [("+ Old name", NAME), ("+ Number", NUMBER), ("+ Date changed", DATE)] {
                if ui.button(name).clicked() {
                    self.pattern.push_str(part);
                    is_changed = true;
                }
            }
            if self.pattern.contains(NUMBER) {
                let label = ui.label("First number");
                let field = ui.add(TextEdit::singleline(&mut self.start).desired_width(60.0)).labelled_by(label.id);
                is_changed |= field.changed();
                fields.push(field);
            }
        });
        ui.weak("Numbers follow the order of the list. Extensions stay.");
        is_changed
    }

    fn show_previews(&self, ui: &mut egui::Ui) {
        const HEIGHT: f32 = 22.0;
        let colors = theme::palette(ui);
        let is_asked = self.way == Way::Pattern || !self.find.is_empty();
        let count = |count: usize| text::count(count as u64);
        let (summary, color) = match () {
            () if self.known.is_none() => ("Looking at the files…".into(), colors.muted),
            () if self.problems == 1 => ("One name can't be used.".into(), ui.visuals().error_fg_color),
            () if self.problems > 1 => {
                (format!("{} names can't be used.", count(self.problems)), ui.visuals().error_fg_color)
            }
            () if !is_asked => ("Type what to look for.".into(), colors.muted),
            () if self.changes == 0 => ("Nothing would change.".into(), colors.muted),
            () => (format!("{} of {} get a new name.", count(self.changes), count(self.items.len())), colors.muted),
        };
        ui.label(RichText::new(summary).color(color));
        ui.separator();
        // On small windows the buttons have to stay in sight.
        let height = (ui.ctx().content_rect().height() - 440.0).clamp(66.0, 264.0);
        let list = ScrollArea::vertical().max_height(height).min_scrolled_height(66.0).auto_shrink([false, true]);
        ui.spacing_mut().item_spacing.y = 0.0;
        list.show_rows(ui, HEIGHT, self.previews.len(), |ui, rows| {
            for one in &self.previews[rows] {
                let (row, response) =
                    ui.allocate_exact_size(egui::vec2(ui.available_width(), HEIGHT), egui::Sense::hover());
                let new = match (&one.new, &one.problem) {
                    (Some(new), Some(problem)) => format!("{new}: {problem}"),
                    (None, Some(problem)) => problem.clone(),
                    (Some(new), None) => new.clone(),
                    (None, None) => "stays".into(),
                };
                let spoken = format!("{}, {new}", one.old);
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, true, &spoken));
                let middle = row.left() + row.width() * 0.45;
                let color = match (&one.new, &one.problem) {
                    (_, Some(_)) => ui.visuals().error_fg_color,
                    (Some(_), None) => colors.ink,
                    (None, None) => colors.muted,
                };
                let draw = |(left, right), text, color| crate::window::line(ui, row, (left, right), text, color, false);
                draw((row.left(), middle - 24.0), one.old.clone(), colors.muted);
                draw((middle - 16.0, middle + 4.0), "→".into(), colors.muted);
                draw((middle + 8.0, row.right() - 12.0), new, color);
                response.on_hover_text(spoken);
            }
        });
    }
}

fn read(paths: &[PathBuf], stop: &AtomicBool) -> Option<Known> {
    let mut known = Known { who: Vec::new(), names: HashMap::new() };
    for path in paths {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        known.who.push(actions::identify(path).map_err(Problem::from));
        let folder = path.parent().unwrap_or(Path::new(""));
        if !known.names.contains_key(folder) {
            // Without the names, the system still refuses one that is taken.
            let entries = std::fs::read_dir(literal(folder)).into_iter().flatten().flatten();
            known.names.insert(folder.into(), entries.map(|entry| key(&entry.file_name())).collect());
        }
    }
    Some(known)
}

/// Replaces every place. `None` if there is none. Spaces that are left over at the ends go too.
fn replace(name: &str, find: &str, with: &str, is_exact: bool) -> Option<String> {
    let same = |one: char, other: char| one == other || !is_exact && fold_char(one) == fold_char(other);
    let (mut new, mut rest, mut is_found) = (String::new(), name, false);
    while let Some(letter) = rest.chars().next() {
        let mut after = rest.chars();
        if !find.is_empty() && find.chars().all(|wanted| after.next().is_some_and(|letter| same(letter, wanted))) {
            new.push_str(with);
            rest = after.as_str();
            is_found = true;
        } else {
            new.push(letter);
            rest = &rest[letter.len_utf8()..];
        }
    }
    if !name.starts_with(' ') {
        new.drain(..new.len() - new.trim_start_matches(' ').len());
    }
    if !name.ends_with(' ') {
        new.truncate(new.trim_end_matches(' ').len());
    }
    is_found.then_some(new)
}

/// Puts these in for their marks. What is put in isn't looked at again.
fn fill(pattern: &str, parts: &[(&str, &str)]) -> String {
    let (mut text, mut rest) = (String::new(), pattern);
    while let Some(letter) = rest.chars().next() {
        match parts.iter().find(|(mark, _)| rest.starts_with(mark)) {
            Some((mark, part)) => {
                text.push_str(part);
                rest = &rest[mark.len()..];
            }
            None => {
                text.push(letter);
                rest = &rest[letter.len_utf8()..];
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All in one folder, which has these other names too.
    fn question(names: &[&str], others: &[&str]) -> Question {
        let folder = Path::new("folder");
        let chosen = names.iter().map(|name| {
            let is_dir = name.ends_with('/');
            Chosen::new(folder.join(name.trim_end_matches('/')), is_dir, 1, Some(1_798_200_000))
        });
        let mut question = Question::new(chosen.collect(), &egui::Context::default());
        let all = names.iter().chain(others).map(|name| key(name.trim_end_matches('/').as_ref()));
        let who = names.iter().map(|_| Err(Problem::Gone)).collect();
        question.known = Some(Known { who, names: HashMap::from([(folder.into(), all.collect())]) });
        question
    }

    fn news(question: &mut Question) -> Vec<String> {
        question.look();
        question.names().into_iter().map(|new| new.map_or_else(|why| why, |new| new.unwrap_or("-".into()))).collect()
    }

    #[test]
    fn replacing() {
        for (name, find, with, new) in [
            ("aXbx", "x", "-", Some("a-b-")),
            ("aaa", "aa", "b", Some("ba")),
            ("ÄÖ", "ö", "", Some("Ä")),
            ("report (final)", "(final)", "", Some("report")),
            ("copy of a", "copy of", "", Some("a")),
            (" a b", "b", "", Some(" a")),
            ("abc", "", "x", None),
            ("abc", "abcd", "x", None),
            // Not again in what was put in.
            ("a", "a", "aa", Some("aa")),
        ] {
            assert_eq!(replace(name, find, with, false).as_deref(), new, "{name} {find}");
        }
        assert_eq!(replace("aXx", "x", "", true).as_deref(), Some("aX"));

        let mut question = question(&["txt.txt", "a.TXT", "txt.d/", ".txt"], &[]);
        question.find = "txt".into();
        question.with = "md".into();
        assert_eq!(news(&mut question), ["md.txt", "-", "md.d", ".md"]);
        question.in_extension = true;
        assert_eq!(news(&mut question), ["md.md", "a.md", "md.d", ".md"]);
        question.in_extension = false;
        question.with.clear();
        assert_eq!(news(&mut question)[0], "The name can't be empty.");
        assert_eq!(question.ready(), None);
    }

    #[test]
    fn patterns() {
        let mut question = question(&["b.jpg", "a.tar.gz", "{number}.txt", "f.old/"], &[]);
        question.way = Way::Pattern;
        question.pattern = "Trip {number} {name}".into();
        question.start = "9".into();
        assert_eq!(news(&mut question), ["Trip 09 b.jpg", "Trip 10 a.tar.gz", "Trip 11 {number}.txt", "Trip 12 f.old"]);
        question.start = "001".into();
        question.pattern = "{number}".into();
        assert_eq!(news(&mut question)[..2], ["001.jpg", "002.gz"]);
        assert_eq!(question.ready(), Some(4));
        question.start = "x".into();
        assert_eq!(news(&mut question)[0], "The first number isn't a number.");
        question.pattern = "{date} {other}".into();
        assert!(news(&mut question)[0].starts_with("2026-12-2") && news(&mut question)[0].ends_with(" {other}.jpg"));
        question.pattern = " ".into();
        assert_eq!(news(&mut question)[0], "The name can't be empty.");
        question.pattern = "a/b".into();
        assert_eq!(question.ready(), None);
    }

    #[test]
    fn names_that_are_taken() {
        let mut question = question(&["1.txt", "2.txt", "3.txt"], &["4.txt", "Other.txt"]);
        question.way = Way::Pattern;
        question.pattern = "{number}".into();
        // They make room for each other.
        question.start = "2".into();
        question.look();
        assert_eq!((question.problems, question.previews()[0].old.as_str()), (1, "3.txt"));
        question.start = "0".into();
        question.look();
        assert_eq!(question.ready(), Some(3));
        question.pattern = "same".into();
        question.look();
        assert_eq!(question.problems, 3);
        // One that keeps its name doesn't make room.
        question.way = Way::Replace;
        (question.find, question.with) = ("1".into(), "2".into());
        question.look();
        assert_eq!(question.problems, 1);
        question.with = "other".into();
        question.look();
        assert_eq!(question.problems, usize::from(cfg!(windows)));
        // Only capitals.
        question.find = "x".into();
        question.look();
        assert_eq!((question.problems, question.changes), (0, 0));
    }
}
