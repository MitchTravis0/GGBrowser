//! Renames many things as one action. Each step gives one thing another name in its folder, and fails if that is taken.
//! So whatever happens in between, everything has either its old or its new name.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::actions::{self, Identity, Problem, Renamed};
use crate::jobs::Progress;
use crate::rename::name_of;

/// Where things are after these steps. Leaves out where something was only for a moment.
pub fn last_places(ways: &[(PathBuf, PathBuf)]) -> Vec<PathBuf> {
    let mut later = HashSet::new();
    let mut places = Vec::new();
    for (from, to) in ways.iter().rev() {
        if !later.contains(to) {
            places.push(to.clone());
        }
        later.insert(from);
    }
    places.reverse();
    places
}

/// One thing that is to get another name.
pub struct Wish {
    pub from: PathBuf,
    /// Who it was when the user chose it.
    pub who: Result<Identity, Problem>,
    pub name: String,
}

/// What came of it.
#[derive(Default)]
pub struct Outcome {
    /// In order. Undo goes back through them. Something can be in it twice, if names were exchanged.
    pub steps: Vec<Renamed>,
    /// The old places of those that have their new names. After undo the places of each step, which are free again.
    pub done: Vec<PathBuf>,
    pub problems: Vec<String>,
    /// How many weren't tried, because the user stopped it.
    pub left: usize,
}

/// Names with the same key can't be in a folder together. Windows takes capitals and small letters for the same.
pub fn key(name: &OsStr) -> OsString {
    if cfg!(windows) { name.to_string_lossy().to_uppercase().into() } else { name.into() }
}

fn key_of(path: &Path) -> PathBuf {
    path.with_file_name(key(path.file_name().unwrap_or_default()))
}

fn step(wish: &Wish, from: &Path, name: &OsStr) -> Result<Renamed, Problem> {
    match &wish.who {
        Ok(who) => actions::rename(from, who, name),
        Err(problem) => Err(problem.again()),
    }
}

/// Where the names go round in a circle, one has to step aside for a moment. Its name says what it was, in case the
/// power fails right then.
fn step_aside(wish: &Wish) -> Result<Renamed, Problem> {
    let old = name_of(&wish.from);
    let start: String = old.char_indices().take_while(|(at, _)| *at < 180).map(|(_, letter)| letter).collect();
    let mut result = Err(Problem::Taken);
    for number in 1..100 {
        let end = if number == 1 { " (renaming)".into() } else { format!(" (renaming {number})") };
        result = step(wish, &wish.from, format!("{start}{end}").as_ref());
        if !matches!(result, Err(Problem::Taken)) {
            break;
        }
    }
    result
}

/// Renames what it can, and tells about the rest.
pub fn run(wishes: &[Wish], progress: &Progress, show: &dyn Fn()) -> Outcome {
    let mut outcome = Outcome::default();
    progress.total.store(wishes.len(), Ordering::Relaxed);
    let mut folders: HashMap<&Path, Vec<usize>> = HashMap::new();
    for (at, wish) in wishes.iter().enumerate() {
        folders.entry(wish.from.parent().unwrap_or(Path::new(""))).or_default().push(at);
    }
    // The deepest first. What is in a folder can't be found any more once that has another name.
    let mut folders: Vec<_> = folders.into_iter().collect();
    folders.sort_by_key(|(folder, all)| (std::cmp::Reverse(folder.components().count()), all[0]));

    let mut tried = 0;
    for (_, all) in folders {
        // Who has which name now, and who waits for it.
        let owner: HashMap<OsString, usize> =
            all.iter().map(|at| (key(wishes[*at].from.file_name().unwrap_or_default()), *at)).collect();
        let owner_of = |at: usize| owner.get(&key(wishes[at].name.as_ref())).copied().filter(|other| *other != at);
        let waiting: HashMap<usize, usize> = all.iter().filter_map(|at| Some((owner_of(*at)?, *at))).collect();
        let mut open: HashSet<usize> = all.iter().copied().collect();
        // First whoever waits for nobody, and then those behind them.
        for first in all.iter().copied().filter(|at| owner_of(*at).is_none()) {
            let mut next = Some(first);
            while let Some(at) = next.filter(|at| open.contains(at)) {
                if progress.is_stopped() {
                    outcome.left = wishes.len() - tried;
                    return outcome;
                }
                open.remove(&at);
                tried += 1;
                let wish = &wishes[at];
                match step(wish, &wish.from, wish.name.as_ref()) {
                    Ok(done) => {
                        outcome.steps.push(done);
                        outcome.done.push(wish.from.clone());
                    }
                    Err(problem) => outcome.problems.push(explain(wish, &problem)),
                }
                progress.done.store(tried, Ordering::Relaxed);
                show();
                next = waiting.get(&at).copied();
            }
        }
        // The others wait for each other.
        for first in all {
            if !open.contains(&first) {
                continue;
            }
            if progress.is_stopped() {
                outcome.left = wishes.len() - tried;
                return outcome;
            }
            let mut circle = vec![first];
            while let Some(next) = waiting.get(circle.last().unwrap_or(&first)).filter(|next| **next != first) {
                circle.push(*next);
            }
            for at in &circle {
                open.remove(at);
            }
            tried += circle.len();
            exchange(&circle.iter().map(|at| &wishes[*at]).collect::<Vec<_>>(), &mut outcome);
            progress.done.store(tried, Ordering::Relaxed);
            show();
        }
    }
    outcome
}

fn explain(wish: &Wish, problem: &Problem) -> String {
    problem.explain(&name_of(&wish.from), &wish.name)
}

/// Each of them gets the name of the one before, and the first that of the last. All of them, or none.
fn exchange(circle: &[&Wish], outcome: &mut Outcome) {
    let mut steps: Vec<Renamed> = Vec::new();
    let mut try_all = || {
        let first = circle[0];
        let aside = step_aside(first).map_err(|problem| explain(first, &problem))?;
        let at = aside.to.clone();
        steps.push(aside);
        for wish in &circle[1..] {
            steps.push(step(wish, &wish.from, wish.name.as_ref()).map_err(|problem| explain(wish, &problem))?);
        }
        steps.push(step(first, &at, first.name.as_ref()).map_err(|problem| explain(first, &problem))?);
        Ok::<_, String>(())
    };
    match try_all() {
        Ok(()) => {
            outcome.steps.extend(steps);
            outcome.done.extend(circle.iter().map(|wish| wish.from.clone()));
        }
        Err(why) => {
            outcome.problems.push(why);
            let others = circle.len() - 1;
            outcome.problems.push(format!("Because of that, {others} more kept their names."));
            // Whatever can't go back stays in the list for undo.
            while let Some(last) = steps.pop() {
                if let Err(problem) = actions::undo(&last) {
                    outcome.problems.push(problem.explain(&name_of(&last.to), &name_of(&last.from)));
                    steps.push(last);
                    break;
                }
            }
            outcome.steps.extend(steps);
        }
    }
}

/// Goes back through the steps. Those that can be tried again are in `steps` afterwards.
pub fn undo(steps: Vec<Renamed>, progress: &Progress, show: &dyn Fn()) -> Outcome {
    let mut outcome = Outcome::default();
    progress.total.store(steps.len(), Ordering::Relaxed);
    // Names that are still taken because of something that didn't work, and places where something should be by now.
    let (mut held, mut missing) = (HashSet::new(), HashSet::new());
    let mut waiting = 0;
    for (at, one) in steps.into_iter().rev().enumerate() {
        if progress.is_stopped() {
            outcome.left += 1;
            outcome.steps.push(one);
            continue;
        }
        let is_waiting =
            held.contains(&key_of(&one.from)) || one.to.ancestors().any(|place| missing.contains(&key_of(place)));
        let result = if is_waiting { Err(None) } else { actions::undo(&one).map_err(Some) };
        match result {
            Ok(()) => outcome.done.push(one.to),
            Err(problem) => {
                held.insert(key_of(&one.to));
                missing.insert(key_of(&one.from));
                match &problem {
                    Some(problem) => {
                        outcome.problems.push(problem.explain(&name_of(&one.to), &name_of(&one.from)));
                    }
                    None => waiting += 1,
                }
                if problem.is_none_or(|problem| problem.may_pass()) {
                    outcome.steps.push(one);
                }
            }
        }
        progress.done.store(at + 1, Ordering::Relaxed);
        show();
    }
    if waiting > 0 {
        outcome.problems.push(format!("Because of that, {waiting} more kept their names."));
    }
    outcome.steps.reverse();
    outcome
}
