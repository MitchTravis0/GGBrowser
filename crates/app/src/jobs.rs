//! Runs actions on another thread, one at a time, and remembers them for undo until the window is closed.

use std::collections::HashSet;
use std::ffi::OsString;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use eframe::egui;

use crate::actions::{self, Identity, Problem, Renamed, TRASH, system};
use crate::archive::{self, Only, Stop};
use crate::copy::{self, Made, Moved};
use crate::destroy;
use crate::extracting::{self, About, Then};
use crate::folder::literal;
use crate::inside;
use crate::pack::{self, Order};
use crate::packing;
use crate::question::Question;
use crate::rename::{Naming, name_of};
use crate::renames::{self, Wish};
use crate::text;
use crate::trash::{self, Chosen, Trashed};
use crate::twins::guard::{Anything, Guard, Watch};
use crate::unfinished::List;

/// Something that can be undone.
enum Done {
    Made(PathBuf, Identity),
    Renamed(Renamed),
    /// Step by step.
    RenamedMany(Vec<Renamed>),
    Trashed(Vec<Trashed>),
    /// And whether taking them back deletes them for good.
    Copied(Vec<Made>, bool),
    Moved(Vec<Moved>),
}

/// What came of an action.
pub enum Outcome {
    /// The new folder, or its name and why it couldn't be made.
    Made(Result<PathBuf, (String, Problem)>),
    Unmade(Result<(), Problem>, PathBuf),
    Renamed(Result<Renamed, Problem>, PathBuf, String),
    RenameUndone(Result<(), Problem>, Renamed),
    /// What went from where to where, step by step.
    RenamedMany(Report, Vec<(PathBuf, PathBuf)>),
    ManyUndone(Report, Vec<(PathBuf, PathBuf)>),
    Trashed(Report),
    Restored(Report),
    Copied(Report),
    CopyUndone(Report),
    Moved(Report),
    MoveUndone(Report),
    /// For good.
    Deleted(Report),
    /// Whether to delete for good.
    AsksToDelete(destroy::Question),
    /// This program has a mistake. The list of unfinished things is still there.
    Broken,
    /// Some names are taken.
    Asks(Question),
    Extracted(Report),
    /// A copy of a file in an archive, to open it.
    Unpacked(Report),
    /// Where to, or the password.
    AsksToExtract(extracting::Question),
    Packed(Report),
    /// The folder is gone.
    AsksToPack(packing::Question),
}

/// What came of an action, and what of it can be undone.
type Message = (Outcome, Option<Done>);

/// What came of an action with several things.
#[derive(Default)]
pub struct Report {
    /// Their old places.
    pub done: Vec<PathBuf>,
    /// One line for each that didn't work.
    pub problems: Vec<String>,
    /// How many weren't tried, because the user stopped it.
    pub left: usize,
    /// How many the user chose to skip.
    pub skipped: usize,
}

/// How far the current action is.
#[derive(Default)]
pub struct Progress {
    pub(crate) done: AtomicUsize,
    pub(crate) total: AtomicUsize,
    /// Only for copying.
    pub(crate) bytes: AtomicU64,
    pub(crate) total_bytes: AtomicU64,
    stop: AtomicBool,
}

impl Progress {
    pub(crate) fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

struct Job {
    since: Instant,
    /// Such as "Moving to the trash".
    what: String,
    progress: Arc<Progress>,
}

pub struct Actions {
    done: Vec<Done>,
    job: Option<Job>,
    outcome: (Sender<Message>, Receiver<Message>),
    /// Where the list of unfinished things goes.
    lists: Option<PathBuf>,
}

impl Actions {
    pub fn new(lists: Option<PathBuf>) -> Self {
        Self { done: Vec::new(), job: None, outcome: channel(), lists }
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// What it is doing, if that takes long enough to say so.
    pub fn progress(&self) -> Option<String> {
        let Job { since, what, progress } = self.job.as_ref()?;
        let (done, total) = (progress.done.load(Ordering::Relaxed), progress.total.load(Ordering::Relaxed));
        let bytes = progress.total_bytes.load(Ordering::Relaxed);
        let stopping = if progress.is_stopped() { " Stopping…" } else { "" };
        (since.elapsed() > crate::window::SLOW).then(|| match total {
            0 if bytes > 0 => {
                let now = text::size(progress.bytes.load(Ordering::Relaxed).min(bytes));
                format!("{what}: {now} of {}.{stopping}", text::size(bytes))
            }
            0 => format!("{what}…{stopping}"),
            _ if bytes > 0 => {
                let now = text::size(progress.bytes.load(Ordering::Relaxed).min(bytes));
                format!("{what}: {done} of {total} files, {now} of {}.{stopping}", text::size(bytes))
            }
            _ => format!("{what}: {done} of {total}.{stopping}"),
        })
    }

    /// Finishes the current file and leaves the rest.
    pub fn stop(&self) {
        if let Some(job) = &self.job {
            job.progress.stop.store(true, Ordering::Relaxed);
        }
    }

    /// What Undo would do next.
    pub fn next_undo(&self) -> Option<String> {
        Some(match self.done.last()? {
            Done::Made(path, _) => format!("Remove the new folder “{}”", name_of(path)),
            Done::Renamed(done) => format!("Give “{}” its old name back", name_of(&done.from)),
            Done::RenamedMany(_) => "Give the renamed things their old names back".into(),
            Done::Trashed(done) => match &done[..] {
                [one] => format!("Bring “{}” back from the {TRASH}", name_of(&one.from)),
                more => format!("Bring {} things back from the {TRASH}", more.len()),
            },
            Done::Copied(made, true) => format!("Delete {} permanently, after asking", copies(made)),
            Done::Copied(made, false) => format!("Move {} to the {TRASH}", copies(made)),
            Done::Moved(moved) => match &moved.iter().filter(|one| one.is_top()).collect::<Vec<_>>()[..] {
                [one] => format!("Move “{}” back", name_of(&one.from)),
                more => format!("Move {} things back", text::count(more.len() as u64)),
            },
        })
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        what: String,
        action: impl FnOnce(&Progress, &dyn Fn()) -> Message + Send + 'static,
    ) {
        let progress = Arc::new(Progress::default());
        self.job = Some(Job { since: Instant::now(), what, progress: progress.clone() });
        let (done, ctx) = (self.outcome.0.clone(), ctx.clone());
        // For the text that tells that it takes long.
        ctx.request_repaint_after(crate::window::SLOW);
        std::thread::spawn(move || {
            // A mistake in this program must not leave the window waiting forever.
            let action = AssertUnwindSafe(|| action(&progress, &|| ctx.request_repaint()));
            let result = catch_unwind(action).unwrap_or((Outcome::Broken, None));
            // Fails if the window was closed meanwhile.
            let _ = done.send(result);
            ctx.request_repaint();
        });
    }

    pub fn make_folder(&mut self, inside: PathBuf, name: String, ctx: &egui::Context) {
        if self.busy() {
            return;
        }
        self.start(ctx, "Making a folder".into(), move |_, _| match actions::new_folder(&inside, name.as_ref()) {
            Ok((path, who)) => (Outcome::Made(Ok(path.clone())), who.map(|who| Done::Made(path, who))),
            Err(problem) => (Outcome::Made(Err((name, problem))), None),
        });
    }

    /// `false` if there is nothing to do, because the name is as before.
    pub fn rename(&mut self, naming: &mut Naming, ctx: &egui::Context) -> bool {
        if naming.text == naming.old {
            return false;
        }
        if self.busy() {
            return true;
        }
        let name = OsString::from(&naming.text);
        if let Err(problem) = actions::check_name(&name) {
            naming.problem = Some(problem.explain(&naming.old, &naming.text));
            return true;
        }
        let Some(who) = naming.who.take() else { return true };
        // For another try with another name. It is still about the same file as in the beginning.
        let (again, next) = channel();
        naming.who = Some(next);
        let (path, text) = (naming.path.clone(), naming.text.clone());
        self.start(ctx, "Renaming".into(), move |_, _| {
            let who = who.recv().unwrap_or(Err(Problem::Gone));
            let result = who.and_then(|who| {
                let _ = again.send(Ok(who.clone()));
                actions::rename(&path, &who, &name)
            });
            let undo = result.as_ref().ok().cloned().map(Done::Renamed);
            (Outcome::Renamed(result, path, text), undo)
        });
        true
    }

    pub fn rename_many(&mut self, wishes: Vec<Wish>, ctx: &egui::Context) {
        if self.busy() || wishes.is_empty() {
            return;
        }
        self.start(ctx, "Renaming".into(), move |progress, show| {
            let renames::Outcome { steps, done, problems, left } = renames::run(&wishes, progress, show);
            let ways = steps.iter().map(|step| (step.from.clone(), step.to.clone())).collect();
            let undo = (!steps.is_empty()).then_some(Done::RenamedMany(steps));
            (Outcome::RenamedMany(Report { done, problems, left, skipped: 0 }, ways), undo)
        });
    }

    pub fn trash(&mut self, chosen: Vec<Chosen>, ctx: &egui::Context) {
        if self.busy() || chosen.is_empty() {
            return;
        }
        let lists = self.lists.clone();
        self.start(ctx, format!("Moving to the {TRASH}"), move |progress, show| {
            let (mut report, done, _, refused) = trash_all(&chosen, lists, &mut Anything, progress, show);
            let undo = (!done.is_empty()).then_some(Done::Trashed(done));
            let outcome = match destroy::scan(&refused, true, progress) {
                Ok(mut question) => {
                    question.before = Some(report);
                    Outcome::AsksToDelete(question)
                }
                Err(more) => {
                    report.problems.extend(more.problems);
                    report.left += more.left;
                    Outcome::Trashed(report)
                }
            };
            (outcome, undo)
        });
    }

    /// Deletes some copies of files, and makes sure that one of each stays. For good only after a question.
    pub fn delete_twins(&mut self, mut guard: Guard, chosen: Vec<Chosen>, for_good: bool, ctx: &egui::Context) {
        if self.busy() || chosen.is_empty() {
            return;
        }
        let lists = self.lists.clone();
        let what = if for_good { "Counting what would be deleted".into() } else { format!("Moving to the {TRASH}") };
        self.start(ctx, what, move |progress, show| {
            let turn = match &lists {
                Some(folder) => guard.take_turn(folder),
                None => Err(std::io::Error::other("the folder for this app's own files is missing")),
            };
            if let Err(error) = turn {
                let problems = vec![format!("Nothing was deleted: {error}.")];
                return (Outcome::Trashed(Report { problems, ..Report::default() }), None);
            }
            let (mut report, done, refused) = if for_good {
                (Report::default(), Vec::new(), chosen)
            } else {
                let (report, done, _, refused) = trash_all(&chosen, lists, &mut guard, progress, show);
                (report, done, refused)
            };
            let undo = (!done.is_empty()).then_some(Done::Trashed(done));
            let outcome = match destroy::scan(&refused, !for_good, progress) {
                Ok(mut question) => {
                    question.before = (!for_good).then_some(report);
                    guard.read_again();
                    question.guard = Some(guard);
                    Outcome::AsksToDelete(question)
                }
                Err(more) => {
                    report.problems.extend(more.problems);
                    report.left += more.left;
                    if for_good { Outcome::Deleted(report) } else { Outcome::Trashed(report) }
                }
            };
            (outcome, undo)
        });
    }

    /// Asks whether to delete it for good. Nothing is changed before the answer.
    pub fn ask_to_delete(&mut self, chosen: Vec<Chosen>, ctx: &egui::Context) {
        if self.busy() || chosen.is_empty() {
            return;
        }
        self.start(ctx, "Counting what would be deleted".into(), move |progress, _| {
            let result = destroy::scan(&chosen, false, progress);
            (result.map_or_else(Outcome::Deleted, Outcome::AsksToDelete), None)
        });
    }

    /// Deletes for good what the question was about, after the user said yes.
    pub fn delete(&mut self, mut question: destroy::Question, ctx: &egui::Context) {
        let made = question.copies.take();
        self.start(ctx, "Deleting permanently".into(), move |progress, show| {
            let (mut report, again) = destroy::run(question, progress, show);
            let undo = made.and_then(|made| {
                let old = clean_up(&made, &mut report.problems);
                let is_again =
                    |made: &Made| old.contains(&made.path) || again.iter().any(|path| path.starts_with(&made.path));
                let again: Vec<_> = made.into_iter().filter(is_again).collect();
                (!again.is_empty()).then(|| copied(again))
            });
            (Outcome::Deleted(report), undo)
        });
    }

    /// The user said no. If it was about undoing, that can be tried again. Returns whether it was.
    pub fn keep(&mut self, question: destroy::Question) -> bool {
        let copies = question.copies.map(copied);
        let is_undo = copies.is_some();
        self.done.extend(copies);
        is_undo
    }

    /// Copies or moves into a folder, or asks first if names are taken.
    pub fn copy(&mut self, chosen: Vec<Chosen>, into: PathBuf, is_move: bool, ctx: &egui::Context) {
        self.copy_these(move || (chosen, Vec::new()), into, is_move, ctx);
    }

    /// The same for what another program put on the clipboard. Nobody has looked at these files yet.
    pub fn copy_paths(&mut self, paths: Vec<PathBuf>, into: PathBuf, is_move: bool, ctx: &egui::Context) {
        let look = move || {
            let (mut chosen, mut problems) = (Vec::new(), Vec::new());
            for path in paths {
                // Without the name of a drive, it could mean anything.
                let data = if path.is_absolute() { system::look(&path) } else { Err(Problem::Gone) };
                match data {
                    Ok((who, data)) => {
                        let modified = data.modified().ok().map(crate::folder::seconds);
                        let one = Chosen::new(path, data.is_dir(), data.len(), modified);
                        chosen.push(Chosen { who: Some(who), ..one });
                    }
                    Err(problem) => problems.push(problem.explain(&name_of(&path), "")),
                }
            }
            (chosen, problems)
        };
        self.copy_these(look, into, is_move, ctx);
    }

    fn copy_these(
        &mut self,
        get: impl FnOnce() -> (Vec<Chosen>, Vec<String>) + Send + 'static,
        into: PathBuf,
        is_move: bool,
        ctx: &egui::Context,
    ) {
        if self.busy() {
            return;
        }
        let lists = self.lists.clone();
        self.start(ctx, copying(is_move), move |progress, show| {
            let (chosen, mut problems) = get();
            let (task, more) = copy::scan(&chosen, &into, is_move, progress);
            problems.extend(more);
            if progress.is_stopped() {
                let report = Report { left: chosen.len(), ..Report::default() };
                return (if is_move { Outcome::Moved(report) } else { Outcome::Copied(report) }, None);
            }
            let question = Question::new(task, Default::default(), Report { problems, ..Report::default() });
            if question.is_answered() {
                copy_on(question, lists, progress, show)
            } else {
                (Outcome::Asks(question), None)
            }
        });
    }

    /// Extracts archives one after the other. Asks if one needs a password.
    pub fn extract(&mut self, question: extracting::Question, ctx: &egui::Context) {
        if self.busy() {
            return;
        }
        let lists = self.lists.clone();
        let what = if question.then == Then::Open { "Getting the file out of the archive" } else { "Extracting" };
        self.start(ctx, what.into(), move |progress, show| extract(question, lists, progress, show));
    }

    /// Makes an archive.
    pub fn pack(&mut self, order: Order, ctx: &egui::Context) {
        if self.busy() {
            return;
        }
        let lists = self.lists.clone();
        self.start(ctx, "Compressing".into(), move |progress, show| {
            let mut report = Report::default();
            match pack::pack(&order, lists.as_deref(), progress, show) {
                Ok((made, problems)) => {
                    report.done.push(made.path.clone());
                    report.problems = problems;
                    return (Outcome::Packed(report), Some(copied(vec![made])));
                }
                Err(Stop::Cancelled) => {}
                Err(Stop::NoFolder) => {
                    let question = packing::Question::again(order, "This folder doesn't exist.".into());
                    return (Outcome::AsksToPack(question), None);
                }
                Err(Stop::Failed(why)) => report.problems.push(format!("No archive was made. {why}")),
                Err(Stop::Password { .. }) => unreachable!("there is no wrong one for a new archive"),
            }
            (Outcome::Packed(report), None)
        });
    }

    /// The user closed that question. What was extracted before it stays.
    pub fn leave_archives(&mut self, question: extracting::Question) -> Option<Report> {
        let extracting::Question { made, report, archives, .. } = question;
        if made.is_empty() && report.problems.is_empty() {
            return None;
        }
        self.done.extend((!made.is_empty()).then(|| copied(made)));
        Some(Report { left: archives.len(), ..report })
    }

    /// Goes on after the question.
    pub fn answered(&mut self, question: Question, ctx: &egui::Context) {
        let lists = self.lists.clone();
        self.start(ctx, copying(question.is_move()), move |progress, show| copy_on(question, lists, progress, show));
    }

    /// The user closed the question. What was done before it stays.
    pub fn give_up(&mut self, question: Question) -> Option<Report> {
        let Question { made, moved, report, .. } = question;
        let (report, done) = ended(made, moved, report);
        self.done.push(done?);
        Some(report)
    }

    pub fn undo(&mut self, ctx: &egui::Context) {
        if self.busy() {
            return;
        }
        match self.done.pop() {
            Some(Done::Made(path, who)) => self.start(ctx, "Undoing".into(), move |_, _| {
                let result = actions::unmake_folder(&path, &who);
                let again = result.as_ref().is_err_and(Problem::may_pass).then(|| Done::Made(path.clone(), who));
                (Outcome::Unmade(result, path), again)
            }),
            Some(Done::Renamed(last)) => self.start(ctx, "Undoing".into(), move |_, _| {
                let result = actions::undo(&last);
                // It can be tried again, for example after closing the program that has the file open.
                let again = result.as_ref().is_err_and(Problem::may_pass).then(|| Done::Renamed(last.clone()));
                (Outcome::RenameUndone(result, last), again)
            }),
            Some(Done::RenamedMany(steps)) => self.start(ctx, "Undoing".into(), move |progress, show| {
                let mut ways: Vec<_> = steps.iter().map(|step| (step.to.clone(), step.from.clone())).collect();
                ways.reverse();
                let renames::Outcome { steps: again, done, problems, left } = renames::undo(steps, progress, show);
                let is_back: HashSet<_> = done.iter().collect();
                ways.retain(|(from, _)| is_back.contains(from));
                let done = renames::last_places(&ways);
                let undo = (!again.is_empty()).then_some(Done::RenamedMany(again));
                (Outcome::ManyUndone(Report { done, problems, left, skipped: 0 }, ways), undo)
            }),
            Some(Done::Trashed(things)) => {
                self.start(ctx, format!("Bringing back from the {TRASH}"), move |progress, show| {
                    let (report, again) = restore_all(things, progress, show);
                    (Outcome::Restored(report), (!again.is_empty()).then_some(Done::Trashed(again)))
                });
            }
            Some(Done::Copied(made, _)) => {
                let lists = self.lists.clone();
                self.start(ctx, "Undoing".into(), move |progress, show| undo_copy(made, lists, progress, show));
            }
            Some(Done::Moved(moved)) => {
                let lists = self.lists.clone();
                self.start(ctx, "Moving back".into(), move |progress, show| {
                    let (result, done, again) = copy::undo_move(moved, lists.as_deref(), progress, show);
                    let report = Report { done, problems: result.problems, left: result.left, skipped: 0 };
                    (Outcome::MoveUndone(report), (!again.is_empty()).then_some(Done::Moved(again)))
                });
            }
            None => {}
        }
    }

    pub fn outcome(&mut self) -> Option<Outcome> {
        let (outcome, undo) = self.outcome.1.try_recv().ok()?;
        self.job = None;
        self.done.extend(undo);
        Some(outcome)
    }
}

fn trash_all(
    chosen: &[Chosen],
    lists: Option<PathBuf>,
    watch: &mut dyn Watch,
    progress: &Progress,
    show: &dyn Fn(),
) -> (Report, Vec<Trashed>, Vec<PathBuf>, Vec<Chosen>) {
    let mut report = Report::default();
    // What the trash doesn't take. Nothing was done to it.
    let mut refused = Vec::new();
    // What can be tried again.
    let mut again = Vec::new();
    let explain = |path: &PathBuf, problem: Problem| problem.explain(&name_of(path), &name_of(path));
    let (mut plans, mut sources) = (Vec::new(), Vec::new());
    for one in trash::outermost(chosen) {
        match trash::plan(one, &trash::hold_name(plans.len())) {
            Ok(plan) => {
                sources.push(one);
                plans.push(plan);
            }
            Err(Problem::NoTrash) => refused.push(one.clone()),
            Err(problem) => report.problems.push(explain(&one.path, problem)),
        }
    }
    progress.total.store(plans.len(), Ordering::Relaxed);
    let mut list = None;
    if !plans.is_empty() {
        let written = match &lists {
            Some(folder) => List::write(folder, &plans),
            None => Err(std::io::Error::other("the folder for this app's own files is missing")),
        };
        match written {
            Ok(written) => list = Some(written),
            Err(error) => {
                report
                    .problems
                    .push(format!("Nothing was deleted, because the app can't write its own files: {error}"));
                return (report, Vec::new(), again, Vec::new());
            }
        }
    }
    let mut done = Vec::new();
    for (at, plan) in plans.iter().enumerate() {
        if progress.is_stopped() {
            report.left = plans.len() - at;
            again.extend(plans[at..].iter().map(|plan| plan.path.clone()));
            break;
        }
        let result = watch.before(&plan.path, progress).and_then(|()| trash::trash(plan)).and_then(|one| {
            let Err(why) = watch.after() else { return Ok(one) };
            match trash::restore(&one) {
                Ok(_) => Err(why),
                // It is still in the trash, so it can be undone like the others.
                Err(problem) => {
                    report.problems.push(format!(
                        "“{}” should have come back, because {why}. It is in the {TRASH}. {}",
                        name_of(&one.from),
                        explain(&one.from, problem),
                        why = why.reason(),
                    ));
                    Ok(one)
                }
            }
        });
        match result {
            Ok(one) => {
                report.done.push(one.from.clone());
                done.push(one);
            }
            // Still the same one, or it would be left alone.
            Err(Problem::NoTrash) => refused.push(Chosen { who: Some(plan.who.clone()), ..sources[at].clone() }),
            Err(problem) => {
                if problem.may_pass() {
                    again.push(plan.path.clone());
                }
                report.problems.push(explain(&plan.path, problem));
            }
        }
        progress.done.store(at + 1, Ordering::Relaxed);
        show();
    }
    let remains = |plan: &trash::Plan| {
        plan.hold.as_ref().is_some_and(|hold| std::fs::symlink_metadata(crate::folder::literal(hold)).is_ok())
    };
    if let Some(list) = list {
        match plans.iter().filter(|plan| remains(plan)).count() {
            0 => list.finish(),
            // The list stays, so the next start offers to remove them.
            many => report.problems.push(format!(
                "{many} temporary names (.ggb-….hold) couldn't be removed yet. The app offers it at its next start."
            )),
        }
    }
    (report, done, again, refused)
}

/// Also returns what can be tried again.
fn restore_all(things: Vec<Trashed>, progress: &Progress, show: &dyn Fn()) -> (Report, Vec<Trashed>) {
    let mut report = Report::default();
    let mut again = Vec::new();
    progress.total.store(things.len(), Ordering::Relaxed);
    // The last one first.
    for (at, one) in things.into_iter().rev().enumerate() {
        if progress.is_stopped() {
            report.left += 1;
            again.push(one);
            continue;
        }
        match trash::restore(&one) {
            Ok(same_rights) => {
                if !same_rights {
                    let name = name_of(&one.from);
                    report
                        .problems
                        .push(format!("“{name}” is back, but other people may have more or less access to it."));
                }
                report.done.push(one.from);
            }
            Err(problem) => {
                report.problems.push(problem.explain(&name_of(&one.from), &name_of(&one.from)));
                if problem.may_pass() {
                    again.push(one);
                }
            }
        }
        progress.done.store(at + 1, Ordering::Relaxed);
        show();
    }
    again.reverse();
    (report, again)
}

/// Such as `“report.txt”` or `3 copies`.
fn copies(made: &[Made]) -> String {
    let mut tops = made.iter().filter(|made| made.is_top());
    let is_extracted = made.iter().any(Made::is_extracted);
    match (tops.next(), tops.count()) {
        (Some(one), 0) if is_extracted => format!("“{}”", name_of(&one.path)),
        (_, more) if is_extracted => format!("{} extracted things", text::count(more as u64 + 1)),
        (Some(one), 0) => format!("the copy “{}”", name_of(&one.path)),
        (_, more) => format!("{} copies", text::count(more as u64 + 1)),
    }
}

fn copying(is_move: bool) -> String {
    if is_move { "Moving".into() } else { "Copying".into() }
}

/// Copies or moves what has been answered. Names that were taken meanwhile lead to another question.
fn copy_on(question: Question, lists: Option<PathBuf>, progress: &Progress, show: &dyn Fn()) -> Message {
    let (task, answers, (mut made, mut moved), mut report) = question.into_parts();
    let is_move = task.is_move;
    let copied = copy::run(&task, &answers, lists.as_deref(), progress, show);
    report.problems.extend(copied.problems);
    report.skipped += copied.skipped;
    report.left = copied.left;
    made.extend(copied.made);
    moved.extend(copied.moved);
    if !copied.later.is_empty() && !progress.is_stopped() {
        let mut later = copied.later;
        later.explore(&mut report.problems, progress);
        let question = Question::new(later, (made, moved), report);
        // Its name can be free again by now.
        return if question.is_answered() {
            copy_on(question, lists, progress, show)
        } else {
            (Outcome::Asks(question), None)
        };
    }
    let (report, done) = ended(made, moved, report);
    (if is_move { Outcome::Moved(report) } else { Outcome::Copied(report) }, done)
}

fn extract(
    mut question: extracting::Question,
    lists: Option<PathBuf>,
    progress: &Progress,
    show: &dyn Fn(),
) -> Message {
    let is_copy = question.then == Then::Open;
    if is_copy && question.into.is_none() {
        let copies = lists.as_ref().map(|lists| lists.join(inside::COPIES)).ok_or(std::io::ErrorKind::NotFound.into());
        match copies.and_then(|copies| inside::new_copy(&copies)) {
            Ok(folder) => question.into = Some(folder),
            Err(error) => {
                let problems = vec![format!("The app can't write its own files: {error}")];
                return (Outcome::Unpacked(Report { problems, ..Report::default() }), None);
            }
        }
    }
    while let Some(one) = question.archives.first() {
        if progress.is_stopped() {
            break;
        }
        let into = question.into.clone().or_else(|| Some(one.path.parent()?.to_owned())).unwrap_or_default();
        if question.password.is_empty() {
            question.password = question.known.password(&one.path);
        }
        let only = question.only.clone().map(Only::new);
        match archive::extract(one, &into, &question.password, only, lists.as_deref(), progress, show) {
            Ok((made, problems)) => {
                question.known.remember(&one.path, &question.password);
                question.report.done.extend(made.iter().filter(|made| made.is_top()).map(|made| made.path.clone()));
                question.made.extend(made);
                question.report.problems.extend(problems);
            }
            Err(Stop::Cancelled) => break,
            Err(Stop::NoFolder) if question.into.is_some() && !is_copy => {
                let problem = "This folder doesn't exist.".into();
                question.ask(About::Folder, into.to_string_lossy().into_owned(), Some(problem));
                return (Outcome::AsksToExtract(question), None);
            }
            Err(Stop::Password { is_wrong }) => {
                let problem = is_wrong.then(|| "This password is wrong, or the archive is damaged.".into());
                question.ask(About::Password, String::new(), problem);
                return (Outcome::AsksToExtract(question), None);
            }
            Err(problem) => {
                let why = match problem {
                    Stop::Failed(why) => why,
                    _ => "The folder doesn't exist any more.".into(),
                };
                question.report.problems.push(format!("“{}” wasn't extracted. {why}", name_of(&one.path)));
            }
        }
        question.archives.remove(0);
    }
    let extracting::Question { archives, made, mut report, .. } = question;
    report.left = archives.len();
    if is_copy {
        // Programs say then that they can't save it here, instead of losing the changes with the copy.
        for file in &report.done {
            let _ = std::fs::metadata(literal(file)).and_then(|data| {
                let mut rights = data.permissions();
                rights.set_readonly(true);
                std::fs::set_permissions(literal(file), rights)
            });
        }
        return (Outcome::Unpacked(report), None);
    }
    (Outcome::Extracted(report), (!made.is_empty()).then(|| copied(made)))
}

/// Nothing more comes, so this is what happened.
fn ended(made: Vec<Made>, mut moved: Vec<Moved>, mut report: Report) -> (Report, Option<Done>) {
    copy::close_folders(&mut moved, &mut report.problems);
    report.done.extend(made.iter().filter(|made| made.is_top()).map(|made| made.path.clone()));
    report.done.extend(moved.iter().filter(|moved| moved.is_top()).map(|moved| moved.to.clone()));
    let done = match (made.is_empty(), moved.is_empty()) {
        (false, _) => Some(copied(made)),
        (_, false) => Some(Done::Moved(moved)),
        _ => None,
    };
    (report, done)
}

/// Takes back copies. What the trash doesn't take is asked about, and stays until the answer.
fn undo_copy(made: Vec<Made>, lists: Option<PathBuf>, progress: &Progress, show: &dyn Fn()) -> Message {
    let (chosen, mut problems) = copy::to_undo(&made);
    let (mut report, _, again, refused) = trash_all(&chosen, lists, &mut Anything, progress, show);
    problems.append(&mut report.problems);
    report.problems = problems;
    // Also the folders around them, to remove them then.
    let is_near = |made: &Made, path: &PathBuf| made.path.starts_with(path) || path.starts_with(&made.path);
    let (waiting, made): (Vec<_>, Vec<_>) =
        made.into_iter().partition(|made| refused.iter().any(|one| is_near(made, &one.path)));
    let old = clean_up(&made, &mut report.problems);
    let mut again: Vec<Made> = made
        .into_iter()
        .filter(|made| old.contains(&made.path) || again.iter().any(|path| is_near(made, path)))
        .collect();
    if !refused.is_empty() {
        let result = if progress.is_stopped() {
            Err(Report { left: refused.len(), ..Report::default() })
        } else {
            destroy::scan(&refused, true, progress)
        };
        match result.and_then(|question| question.only_copies(waiting.clone())) {
            Ok(mut question) => {
                question.before = Some(report);
                let undo = (!again.is_empty()).then(|| copied(again));
                return (Outcome::AsksToDelete(question), undo);
            }
            Err(more) => {
                if more.left > 0 {
                    again.extend(waiting);
                }
                report.problems.extend(more.problems);
                report.left += more.left;
            }
        }
    }
    (Outcome::CopyUndone(report), (!again.is_empty()).then(|| copied(again)))
}

/// After the copies are gone: removes their folders if nothing else is in them, and brings back what they replaced.
/// Returns those where that can be tried again.
fn clean_up(made: &[Made], problems: &mut Vec<String>) -> Vec<PathBuf> {
    copy::remove_empty(made);
    let old = made.iter().filter(|one| one.bring_back_old(problems).is_none());
    old.map(|one| one.path.clone()).collect()
}

/// To undo it later.
fn copied(made: Vec<Made>) -> Done {
    let is_final = made.iter().find(|made| made.is_top()).is_some_and(|made| !trash::may_take(&made.path));
    Done::Copied(made, is_final)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_crash_is_reported() {
        let mut actions = Actions::new(None);
        actions.start(&egui::Context::default(), "Testing".into(), |_, _| panic!("on purpose"));
        let start = Instant::now();
        let outcome = loop {
            match actions.outcome() {
                Some(outcome) => break outcome,
                None => assert!(start.elapsed().as_secs() < 5),
            }
        };
        assert!(matches!(outcome, Outcome::Broken) && !actions.busy());
    }
}
