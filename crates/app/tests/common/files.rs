//! What the tests for copying and moving share.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(windows)]
use std::process::Command;
use std::time::{Duration, Instant, SystemTime};

use eframe::egui;
use ggb_app::copy::{Answer, Clash};
use ggb_app::jobs::{Actions, Outcome, Report};
use ggb_app::trash::Chosen;
use ggb_app::unfinished;

/// The folder of a test, and what `from` and `to` are in, which can be on another drive.
pub struct Folder(pub PathBuf, pub PathBuf, pub PathBuf);

impl Folder {
    pub fn new(name: &str) -> Self {
        Self::between(name, false, false)
    }

    /// Each can be on the other drive, in `GGB_OTHER_FOLDER`.
    pub fn between(name: &str, from_other: bool, to_other: bool) -> Self {
        let base = match std::env::var("GGB_BROWSE_FOLDER") {
            Ok(base) => base,
            Err(_) if cfg!(windows) => panic!("set GGB_BROWSE_FOLDER to a folder on a drive whose bin may be used"),
            Err(_) => env!("CARGO_TARGET_TMPDIR").into(),
        };
        let path = std::path::absolute(base).unwrap().join(format!("target-copy-{name}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        let folder = Self::at(path, from_other, to_other);
        for part in [folder.from(""), folder.to("")] {
            fs::create_dir_all(part).unwrap();
        }
        folder
    }

    pub fn at(path: PathBuf, from_other: bool, to_other: bool) -> Self {
        let other = || {
            let other = match std::env::var("GGB_OTHER_FOLDER") {
                Ok(other) => PathBuf::from(other),
                Err(_) if cfg!(windows) => panic!("set GGB_OTHER_FOLDER to a folder on another drive"),
                Err(_) => "/dev/shm".into(),
            };
            other.join(path.file_name().unwrap())
        };
        let from = if from_other { other() } else { path.clone() };
        let to = if to_other { other() } else { path.clone() };
        Self(path, from, to)
    }

    /// `from/a/b` for `a/b`.
    pub fn from(&self, name: &str) -> PathBuf {
        self.1.join("from").components().chain(Path::new(name).components()).collect()
    }

    pub fn to(&self, name: &str) -> PathBuf {
        self.2.join("to").components().chain(Path::new(name).components()).collect()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        super::purge_all(&self.0);
        for path in [&self.0, &self.1, &self.2] {
            assert!(is_ours(path), "{} isn't a test's folder", path.display());
            // Read-only files, too.
            let _ = fs::remove_dir_all(if cfg!(windows) {
                format!(r"\\?\{}", path.display()).into()
            } else {
                path.clone()
            });
        }
    }
}

pub fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Every path below, with the content of files, where links lead, and `/` for folders.
pub fn tree(root: &Path) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let data = fs::symlink_metadata(&path).unwrap();
            let name = path.strip_prefix(root).unwrap().to_str().unwrap().replace('\\', "/");
            let what = if data.is_symlink() {
                format!("-> {}", fs::read_link(&path).unwrap().display())
            } else if data.is_dir() {
                folders.push(path);
                "/".into()
            } else {
                fs::read_to_string(&path).unwrap()
            };
            found.insert(name, what);
        }
    }
    found
}

pub fn chosen(path: &Path) -> Chosen {
    let data = fs::symlink_metadata(path).unwrap();
    let modified = data.modified().unwrap().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_secs() as i64;
    Chosen::new(path.into(), data.is_dir(), data.len(), Some(modified))
}

pub struct User {
    pub actions: Actions,
    pub ctx: egui::Context,
    pub lists: PathBuf,
    /// Whether the questions say that there is a trash, instead of finding out.
    pub is_final: Option<bool>,
}

impl User {
    pub fn new(folder: &Folder) -> Self {
        let lists = folder.0.join("lists");
        Self { actions: Actions::new(Some(lists.clone())), ctx: egui::Context::default(), lists, is_final: None }
    }

    pub fn copy(&mut self, from: &[PathBuf], to: &Path, answer: impl FnMut(&Clash) -> Option<Answer>) -> Report {
        self.start(from, to, false, answer)
    }

    pub fn start(
        &mut self,
        from: &[PathBuf],
        to: &Path,
        is_move: bool,
        mut answer: impl FnMut(&Clash) -> Option<Answer>,
    ) -> Report {
        self.actions.copy(from.iter().map(|path| chosen(path)).collect(), to.into(), is_move, &self.ctx);
        self.wait(&mut answer)
    }

    pub fn undo(&mut self) -> Report {
        self.actions.undo(&self.ctx);
        self.wait(&mut |_| None)
    }

    pub fn wait(&mut self, answer: &mut dyn FnMut(&Clash) -> Option<Answer>) -> Report {
        let start = Instant::now();
        loop {
            match self.actions.outcome() {
                Some(
                    Outcome::Copied(report)
                    | Outcome::CopyUndone(report)
                    | Outcome::Moved(report)
                    | Outcome::MoveUndone(report),
                ) => return report,
                Some(Outcome::Asks(mut question)) => {
                    if let Some(is_final) = self.is_final.take() {
                        question.set_final(is_final);
                        self.is_final = Some(is_final).filter(|is_final| *is_final);
                    }
                    loop {
                        let Some(clash) = question.clash() else {
                            self.actions.answered(question, &self.ctx);
                            break;
                        };
                        match answer(clash) {
                            Some(answer) => question.answer(answer),
                            None => return self.actions.give_up(question).unwrap_or_default(),
                        }
                    }
                }
                Some(_) => panic!("something else"),
                None => assert!(start.elapsed() < Duration::from_secs(100)),
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Nothing is left of an action that ended.
    pub fn check_clean(&self, folder: &Folder) {
        assert!(unfinished::left(&self.lists).is_empty());
        assert_eq!(fs::read_dir(&self.lists).unwrap().count(), 0);
        let temporary: Vec<_> = [&folder.0, &folder.1, &folder.2]
            .into_iter()
            .flat_map(|at| tree_names(at))
            .filter(|name| name.contains(".ggb-"))
            .collect();
        assert!(temporary.is_empty(), "{temporary:?}");
    }
}

pub fn never(clash: &Clash) -> Option<Answer> {
    panic!("asked about {clash:?}")
}

pub fn link(to: &Path, at: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(to, at).unwrap();
    #[cfg(windows)]
    assert!(Command::new("cmd").args(["/c", "mklink", "/J"]).arg(at).arg(to).output().unwrap().status.success());
}

pub fn tree_names(root: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name().into_string().unwrap();
        if entry.file_type().unwrap().is_dir() {
            names.extend(tree_names(&entry.path()).into_iter().map(|inner| format!("{name}/{inner}")));
        }
        names.push(name);
    }
    names
}

impl User {
    /// As `check_clean`, without reading the files.
    pub fn check_names(&self, folder: &Folder) {
        assert_eq!(fs::read_dir(&self.lists).map_or(0, |lists| lists.count()), 0);
        assert!(
            ![&folder.0, &folder.1, &folder.2]
                .into_iter()
                .flat_map(|at| tree_names(at))
                .any(|name| name.contains(".ggb-"))
        );
    }
}

/// Whether it is in a folder that such a test made, so that nothing else is ever emptied or removed.
pub fn is_ours(path: &Path) -> bool {
    path.is_absolute()
        && path.components().any(|part| part.as_os_str().to_string_lossy().starts_with("target-copy-"))
        && !path.components().any(|part| part == std::path::Component::ParentDir)
}

/// Empties a folder of a test.
pub fn clear(place: &Path) {
    assert!(is_ours(place), "{} isn't a test's folder", place.display());
    if place.exists() {
        fs::remove_dir_all(place).unwrap();
    }
    fs::create_dir(place).unwrap();
}
