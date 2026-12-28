//! Deletes for good, after its own question. There is no way back, so it only removes what the question counted: whatever
//! is new, changed or replaced since then stays.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use eframe::egui::{self, Button, Id, Modal, RichText};

use crate::actions::{Content, Identity, Problem, TRASH, content, patiently, system};
use crate::copy::{Kind, Made};
use crate::folder::literal;
use crate::jobs::{Progress, Report};
use crate::rename::name_of;
use crate::text;
use crate::theme;
use crate::trash::{self, Chosen};
use crate::twins::guard::{Anything, Guard, Watch};

/// So that a click or key that was meant for the list can't mean "yes".
pub(crate) const PAUSE: Duration = Duration::from_millis(600);

struct Item {
    path: PathBuf,
    who: Identity,
    /// Size and date. Nothing for folders.
    content: Content,
    /// The folder it is in, if that goes as well.
    parent: Option<usize>,
}

/// Everything that would be deleted. What is in a folder comes after the folder.
#[derive(Default)]
struct Task {
    items: Vec<Item>,
    files: u64,
    folders: u64,
    links: u64,
    bytes: u64,
    /// What stays anyway, and why.
    problems: Vec<String>,
}

pub struct Question {
    task: Task,
    /// These couldn't go to the trash.
    is_refused: bool,
    /// What went to the trash in the same action.
    pub(crate) before: Option<Report>,
    /// If this is to undo copying: the copies, and the folders around them.
    pub(crate) copies: Option<Vec<Made>>,
    /// If these are duplicates: makes sure that one of each stays.
    pub(crate) guard: Option<Guard>,
    /// How many of the copies have no original any more.
    last: u64,
    /// How many of the copies replaced something that is gone for good.
    replaced: u64,
    since: Option<Instant>,
}

pub enum Choice {
    None,
    Delete,
    Cancel,
}

fn explain(problem: &Problem, path: &Path) -> String {
    let name = name_of(path);
    problem.explain(&name, &name).replace("can't be changed", "can't be deleted")
}

/// Looks at everything that would go. Changes nothing. Without anything to delete, there is only the report.
pub(crate) fn scan(chosen: &[Chosen], is_refused: bool, progress: &Progress) -> Result<Question, Report> {
    let mut task = Task::default();
    for one in trash::outermost(chosen) {
        if let Err(problem) = add_chosen(&mut task, one) {
            task.problems.push(explain(&problem, &one.path));
        }
    }
    let mut at = 0;
    while at < task.items.len() && !progress.is_stopped() {
        if task.items[at].who.is_dir {
            open(&mut task, at);
        }
        at += 1;
    }
    if progress.is_stopped() {
        return Err(Report { left: chosen.len(), ..Report::default() });
    }
    if task.items.is_empty() {
        return Err(Report { problems: task.problems, ..Report::default() });
    }
    Ok(Question { task, is_refused, before: None, copies: None, guard: None, last: 0, replaced: 0, since: None })
}

fn add_chosen(task: &mut Task, one: &Chosen) -> Result<(), Problem> {
    let whole_drive = || Problem::Other(io::Error::other("it is a whole drive"));
    let folder = one.path.parent().ok_or_else(whole_drive)?;
    let (who, data) = system::look(&one.path)?;
    trash::compare(&data, one)?;
    if one.who.as_ref().is_some_and(|expected| *expected != who) {
        return Err(Problem::Replaced);
    }
    if is_mounted(&who, &system::identify(folder)?) {
        return Err(whole_drive());
    }
    add(task, one.path.clone(), who, &data, None);
    Ok(())
}

fn add(task: &mut Task, path: PathBuf, who: Identity, data: &fs::Metadata, parent: Option<usize>) {
    if data.is_symlink() {
        task.links += 1;
    } else if data.is_dir() {
        task.folders += 1;
    } else {
        task.files += 1;
        task.bytes += data.len();
    }
    task.items.push(Item { path, who, content: content(data), parent });
}

/// Adds what is in a folder. Never follows links.
fn open(task: &mut Task, at: usize) {
    let (folder, folder_who) = (task.items[at].path.clone(), task.items[at].who.clone());
    let entries = match fs::read_dir(literal(&folder)) {
        Ok(entries) => entries,
        Err(error) => return task.problems.push(explain(&error.into(), &folder)),
    };
    for entry in entries {
        let path = match entry {
            Ok(entry) => folder.join(entry.file_name()),
            Err(error) => {
                task.problems.push(explain(&error.into(), &folder));
                continue;
            }
        };
        match system::look(&path) {
            Ok((who, _)) if is_mounted(&who, &folder_who) => {
                task.problems.push(explain(&Problem::Other(io::Error::other("it is a whole drive")), &path));
            }
            Ok((who, data)) => add(task, path, who, &data, Some(at)),
            Err(problem) => task.problems.push(explain(&problem, &path)),
        }
    }
}

/// Another drive that shows up as a folder.
fn is_mounted(who: &Identity, folder: &Identity) -> bool {
    let drive = |who: &Identity| who.id.map(|(drive, _)| drive);
    who.is_dir && drive(who) != drive(folder)
}

/// Deletes it for good. Also returns what can be tried again.
pub(crate) fn run(question: Question, progress: &Progress, show: &dyn Fn()) -> (Report, Vec<PathBuf>) {
    let mut guard = question.guard;
    let watch: &mut dyn Watch = match &mut guard {
        Some(guard) => guard,
        None => &mut Anything,
    };
    let Task { items, problems, .. } = question.task;
    let mut report = Report { problems, ..Report::default() };
    progress.total.store(items.len(), Ordering::Relaxed);
    let mut again = Vec::new();
    let mut is_gone = vec![false; items.len()];
    // Whether something in this folder is known to stay, which has been explained then.
    let mut keeps = vec![false; items.len()];
    // For each chosen thing, how much of it is gone.
    let mut top: Vec<usize> = Vec::with_capacity(items.len());
    for (at, item) in items.iter().enumerate() {
        top.push(item.parent.map_or(at, |parent| top[parent]));
    }
    let mut gone_in = vec![0u64; items.len()];
    // The content of a folder first.
    for (at, item) in items.iter().enumerate().rev() {
        if progress.is_stopped() {
            report.left = at + 1;
            again.extend(items[..=at].iter().map(|item| item.path.clone()));
            break;
        }
        let result =
            if keeps[at] { None } else { Some(watch.before(&item.path, progress).and_then(|()| remove(item))) };
        match result {
            Some(Ok(())) => {
                is_gone[at] = true;
                gone_in[top[at]] += 1;
            }
            other => {
                let is_partly_gone = item.parent.is_none() && gone_in[at] > 0;
                if let Some(Err(problem)) = other {
                    let is_full =
                        matches!(&problem, Problem::Other(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty);
                    if problem.may_pass() && !is_full {
                        again.push(item.path.clone());
                    }
                    match problem {
                        Problem::Other(error) if error.kind() == io::ErrorKind::DirectoryNotEmpty => {
                            // Or the line about that at the end says it.
                            if !is_partly_gone {
                                report.problems.push(format!(
                                    "“{}” stays, because not everything in it was deleted.",
                                    name_of(&item.path)
                                ));
                            }
                        }
                        problem => report.problems.push(explain(&problem, &item.path)),
                    }
                }
                if let Some(parent) = item.parent {
                    keeps[parent] = true;
                }
            }
        }
        progress.done.fetch_add(1, Ordering::Relaxed);
        // Often enough to see it, without drawing for each of many files.
        if at % 64 == 0 {
            show();
        }
    }
    for (at, item) in items.iter().enumerate().filter(|(_, item)| item.parent.is_none()) {
        if is_gone[at] {
            report.done.push(item.path.clone());
        } else if gone_in[at] > 0 {
            report.problems.push(format!(
                "“{}” is still there, because not everything in it was deleted. {} gone for good.",
                name_of(&item.path),
                match gone_in[at] {
                    1 => "1 thing is".into(),
                    many => format!("{} things are", text::count(many)),
                }
            ));
        }
    }
    (report, again)
}

fn remove(item: &Item) -> Result<(), Problem> {
    let result = if item.who.is_dir {
        let empty = || fs::read_dir(literal(&item.path)).is_ok_and(|mut entries| entries.next().is_none());
        // Drives without numbers for files can also have dates that change by themselves (seen on the drive of WSL). Only
        // empty folders can be removed, so it is enough that it is still a folder and not a link.
        let now = if item.who.id.is_none() { system::identify(&item.path)? } else { item.who.clone() };
        let who = if now.id.is_none() && now.is_dir { &now } else { &item.who };
        match system::remove_name(&item.path, who) {
            // Waiting only helps if nothing is in it.
            Err(Problem::InUse | Problem::NotAllowed) if empty() => patiently(|| system::remove_name(&item.path, who)),
            result => result,
        }
    } else {
        patiently(|| system::remove_unchanged(&item.path, &item.who, &item.content))
    };
    match result {
        // Someone else was faster, and that is what was wanted.
        Err(Problem::Gone) => Ok(()),
        result => result,
    }
}

impl Question {
    /// To undo copying. Whatever isn't one of these copies any more stays, also if it was put there a moment ago.
    pub(crate) fn only_copies(mut self, made: Vec<Made>) -> Result<Self, Report> {
        let ours: HashMap<&Path, &Made> = made.iter().map(|made| (made.path.as_path(), made)).collect();
        let old = std::mem::take(&mut self.task);
        let mut places = vec![None; old.items.len()];
        let mut task = Task { problems: old.problems, ..Task::default() };
        for (at, mut item) in old.items.into_iter().enumerate() {
            let Some(copy) = ours.get(item.path.as_path()).filter(|copy| copy.is_unchanged()) else { continue };
            item.parent = item.parent.and_then(|parent: usize| places[parent]);
            places[at] = Some(task.items.len());
            match copy.kind() {
                Kind::Folder => task.folders += 1,
                Kind::Link => task.links += 1,
                Kind::File => {
                    task.files += 1;
                    task.bytes += item.content.map_or(0, |(size, _)| size);
                }
            }
            self.last += u64::from(copy.is_last());
            self.replaced += u64::from(copy.has_replaced_for_good());
            task.items.push(item);
        }
        if task.items.is_empty() {
            return Err(Report { problems: task.problems, ..Report::default() });
        }
        self.task = task;
        self.copies = Some(made);
        Ok(self)
    }

    /// Such as `“report.txt”` or `3 files and 1 folder`.
    fn what(&self) -> String {
        let tops: Vec<_> = self.tops().collect();
        if let [one] = tops[..] {
            return format!("“{}”", name_of(&one.path));
        }
        let folders = tops.iter().filter(|one| one.who.is_dir).count() as u64;
        numbers(tops.len() as u64 - folders, folders)
    }

    fn tops(&self) -> impl Iterator<Item = &Item> {
        self.task.items.iter().filter(|item| item.parent.is_none())
    }

    /// What the question says, one paragraph each.
    pub fn lines(&self) -> Vec<String> {
        let Task { items, files, folders, links, bytes, problems } = &self.task;
        let what = self.what();
        let mut lines = vec![match self.copies {
            Some(_) => format!("Undo copying by deleting {what} permanently?"),
            None => format!("Delete {what} permanently?"),
        }];
        let many = self.tops().count();
        if let Some(guard) = &self.guard {
            lines.push(match guard.groups_of(self.tops().map(|one| one.path.as_path())) {
                1 => "One copy of it stays. Both are read again before.".into(),
                groups => format!(
                    "These are copies of {} different files. One copy of each stays, and is read again before.",
                    text::count(groups as u64)
                ),
            });
        }
        if self.is_refused {
            lines.push(format!("{} can't go to the {TRASH}.", if many == 1 { "It" } else { "These" }));
        }
        if many > 1 {
            let mut names: Vec<_> = self.tops().take(5).map(|one| format!("“{}”", name_of(&one.path))).collect();
            if many > names.len() {
                names.push(format!("and {} more", text::count((many - names.len()) as u64)));
            }
            lines.push(names.join(", "));
        }
        let size = text::size(*bytes);
        if items.len() > many {
            // The folders themselves count, too.
            lines.push(format!("Altogether {}, {size}.", numbers(files + links, *folders)));
        } else if *files > 0 {
            lines.push(format!("Size: {size}"));
        } else if *folders > 0 {
            lines.push("Nothing is in it.".into());
        }
        if *links > 0 {
            lines.push("Links are deleted, but not what they lead to.".into());
        }
        if !problems.is_empty() {
            lines.push(match &problems[..] {
                [one] => one.clone(),
                more => format!("{} things can't be deleted and will stay.", text::count(more.len() as u64)),
            });
        }
        match self.last {
            0 => {}
            1 if *files + *links == 1 => {
                lines.push("Its original is gone or has changed, so this may be the last copy.".into())
            }
            1 => lines.push("The original of 1 file is gone or has changed, so this may be its last copy.".into()),
            many => lines.push(format!(
                "The originals of {} files are gone or have changed, so these may be the last copies.",
                text::count(many)
            )),
        }
        if self.replaced > 0 {
            lines.push("What was replaced here was deleted permanently, so it doesn't come back.".into());
        }
        lines.push("This can't be undone.".into());
        lines
    }

    /// Why nothing happened to these, if they should have gone to the trash.
    pub(crate) fn kept(&self) -> Vec<String> {
        let tops = self.tops().filter(|_| self.is_refused && self.copies.is_none());
        tops.map(|one| explain(&Problem::NoTrash, &one.path)).collect()
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Choice {
        let since = *self.since.get_or_insert_with(Instant::now);
        let is_ready = since.elapsed() >= PAUSE;
        if !is_ready {
            ctx.request_repaint_after(PAUSE - since.elapsed());
        }
        let mut choice = Choice::None;
        let modal = Modal::new(Id::unique("delete for good")).frame(theme::question(ctx)).show(ctx, |ui| {
            ui.set_width(460.0);
            let title = self.lines().join(" ");
            let id = ui.unique_id();
            ui.ctx().accesskit_node_builder(id, |node| {
                // The focus starts on "Cancel", so this is what tells what it is about.
                node.set_role(egui::Role::Dialog);
                node.set_modal();
                node.set_label(title);
            });
            for (at, line) in self.lines().into_iter().enumerate() {
                let text = RichText::new(line);
                ui.label(if at == 0 { text.font(theme::strong(17.0)) } else { text });
                ui.add_space(4.0);
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let cancel = ui.button("Cancel");
                // Enter means this one.
                if ui.memory(|memory| memory.focused().is_none()) {
                    cancel.request_focus();
                }
                if cancel.clicked() {
                    choice = Choice::Cancel;
                }
                ui.add_space(24.0);
                let color = ui.visuals().error_fg_color;
                let delete = Button::new(RichText::new("Delete permanently").color(color));
                if ui.add_enabled(is_ready, delete).clicked() {
                    choice = Choice::Delete;
                }
            });
        });
        if modal.should_close() { Choice::Cancel } else { choice }
    }
}

fn numbers(files: u64, folders: u64) -> String {
    let some = |many: u64, one: &str| match many {
        1 => format!("1 {one}"),
        _ => format!("{} {one}s", text::count(many)),
    };
    match (files, folders) {
        (_, 0) => some(files, "file"),
        (0, _) => some(folders, "folder"),
        _ => format!("{} and {}", some(files, "file"), some(folders, "folder")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only reads. Nothing is deleted, whatever comes out.
    #[test]
    fn whole_drives_are_refused() {
        let base = std::env::temp_dir();
        let root = base.ancestors().last().unwrap();
        let mut task = Task::default();
        let result = add_chosen(&mut task, &Chosen::new(root.into(), true, 0, None));
        assert!(result.is_err() && task.items.is_empty());
    }

    /// Between the trash refusing it and the question, another file can take the place. Only reads.
    #[test]
    fn only_the_refused_one() {
        let path = std::env::current_exe().unwrap();
        let who = system::identify(&path).unwrap();
        let one = Chosen::new(path.clone(), false, fs::metadata(&path).unwrap().len(), None);
        let mut task = Task::default();
        let other = Identity { is_dir: true, ..who.clone() };
        let result = add_chosen(&mut task, &Chosen { who: Some(other), ..one.clone() });
        assert!(matches!(result, Err(Problem::Replaced)) && task.items.is_empty());
        assert!(add_chosen(&mut task, &Chosen { who: Some(who), ..one }).is_ok() && task.items.len() == 1);
    }
}
