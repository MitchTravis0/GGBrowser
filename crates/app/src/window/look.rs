//! While the open folder is in an archive: what is different then.

use super::*;
use crate::extracting::Then;
use crate::inside::Contents;

/// Something selected in an archive.
#[derive(Clone)]
pub(super) struct Picked {
    pub contents: Arc<Contents>,
    /// As paths in the archive.
    pub only: Vec<PathBuf>,
}

impl Window {
    /// The archive that the open folder is in, once that is known.
    pub fn inside(&self) -> Option<&Arc<Contents>> {
        self.folder.as_ref()?.inside.as_ref()
    }

    /// Also while that isn't known yet, if the names look like it.
    pub(super) fn may_be_inside(&self) -> bool {
        match &self.folder {
            Some(folder) => folder.inside.is_some(),
            None => self.place.as_deref().is_some_and(inside::may_be_inside),
        }
    }

    pub(super) fn is_other_inside(&self) -> bool {
        self.other.as_ref().is_some_and(Side::may_be_inside)
    }

    pub(super) fn picked(&self) -> Option<Picked> {
        let contents = self.inside()?.clone();
        let only: Option<Vec<_>> = self.all_selected().iter().map(|path| contents.place_of(path)).collect();
        Some(Picked { contents, only: only.filter(|only| !only.is_empty())? })
    }

    fn about_archive(
        &self,
        contents: &Contents,
        only: Option<Vec<PathBuf>>,
        into: Option<PathBuf>,
        then: Then,
    ) -> extracting::Question {
        let mut question = extracting::Question::of(contents.archive.clone(), only, into, then);
        question.known = self.archives.clone();
        question
    }

    /// Extracts it into a folder, such as when it is dropped there.
    pub(super) fn take_out(&mut self, picked: Picked, into: PathBuf, ctx: &egui::Context) {
        let question = self.about_archive(&picked.contents, Some(picked.only), Some(into), Then::Extract);
        self.actions.extract(question, ctx);
    }

    /// Asks where the selected things go, or everything.
    pub(super) fn ask_to_take_out(&mut self, is_part: bool) {
        let Some(contents) = self.inside().cloned() else { return };
        let only = self.picked().filter(|_| is_part).map(|picked| picked.only);
        self.naming = None;
        self.problems.clear();
        self.hint = None;
        let other = self.other_place().flatten().filter(|_| !self.is_other_inside());
        let into = other.or(contents.archive.path.parent()).map(|folder| folder.to_string_lossy().into_owned());
        let mut question = self.about_archive(&contents, only, None, Then::Extract);
        question.ask(extracting::About::Folder, into.unwrap_or_default(), None);
        self.extracting = Some(question);
    }

    /// Opens a copy of a file in the archive.
    pub(super) fn open_from_archive(&mut self, file: &Path, ctx: &egui::Context) {
        let Some((contents, place)) = self.inside().and_then(|inside| Some((inside.clone(), inside.place_of(file)?)))
        else {
            return;
        };
        if archive::is_archive(&name_of(file)) {
            self.hint = Some("This is an archive in an archive. Extract it first to look into it.".into());
        } else if self.actions.busy() {
            self.hint = Some("Wait until the last action is finished.".into());
        } else {
            self.problems.clear();
            self.hint = None;
            let question = self.about_archive(&contents, Some(vec![place]), None, Then::Open);
            self.actions.extract(question, ctx);
        }
    }

    /// The copy is there, or not.
    pub(super) fn unpacked(&mut self, report: Report, ctx: &egui::Context) {
        match report.done.first() {
            Some(file) => self.open_with_system(file.clone(), true, ctx),
            None if report.problems.is_empty() => self.hint = Some("Stopped. Nothing was opened.".into()),
            None => self.tell(report, "Opened", ""),
        }
    }

    /// After a new list came: asks for the password if there is one, and goes on with a search that waited for it.
    pub(super) fn look_inside(&mut self, old: Option<&Answer>) {
        let now = self.inside().cloned();
        let before = old.and_then(|old| old.inside.as_ref());
        let is_new = match (&now, before) {
            (Some(now), Some(before)) => !Arc::ptr_eq(now, before),
            (now, before) => now.is_some() || before.is_some(),
        };
        if self.is_quiet {
            return;
        }
        let was_unknown = old.is_none() && self.place.as_deref().is_some_and(inside::may_be_inside);
        if self.asked.is_asked() && (is_new || was_unknown) {
            self.send_search();
        }
        if let Some(contents) = now.filter(|_| is_new && !self.is_asking())
            && let Some(is_wrong) = contents.lock
        {
            let mut question = self.about_archive(&contents, None, None, Then::Look);
            let problem = is_wrong.then(|| "This password is wrong, or the archive is damaged.".into());
            question.ask(extracting::About::Password, String::new(), problem);
            self.extracting = Some(question);
        }
    }

    /// Asks for what the list should show, wherever that comes from.
    pub(super) fn send_search(&self) {
        if self.is_quiet {
            return;
        }
        match self.inside() {
            Some(contents) if self.asked.is_search() => {
                self.searcher.ask_inside(contents.clone(), self.asked.clone());
            }
            // It goes on once that is known.
            None if self.asked.is_asked() && self.may_be_inside() => self.searcher.ask(Wanted::default()),
            _ => self.searcher.ask(self.asked.clone()),
        }
    }
}
