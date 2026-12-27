//! What the user chose and expects to find again: the look, and pinned folders.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;
use std::{fs, io};

use crate::rename::moved;
use crate::unfinished::{from_hex, hex};
use crate::updates::Version;

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Look {
    /// Like the rest of the system.
    #[default]
    System,
    Light,
    Dark,
}

/// How many opened files to remember.
const RECENT: usize = 12;

#[derive(Clone, Default, PartialEq, Eq, Debug)]
struct Kept {
    look: Look,
    pins: Vec<PathBuf>,
    is_grid: bool,
    is_heat: bool,
    no_preview: bool,
    /// Setting up search was offered, and the user has decided.
    is_welcomed: bool,
    /// Whether to look for new versions by itself. `None` until the user has decided.
    updates: Option<bool>,
    /// When that last worked, in seconds since 1970.
    checked: i64,
    /// A version that the user doesn't want to hear about again.
    skipped: Option<Version>,
    /// Files that were opened, the last one first, with the time in seconds since 1970.
    recent: Vec<(PathBuf, i64)>,
    /// Lines from a newer version of the app, which must not get lost.
    other: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum Edit {
    Look(Look),
    Pin(PathBuf),
    Unpin(PathBuf),
    Grid(bool),
    /// Whether the map of what takes space shows sizes with its colours, and not kinds of files.
    Heat(bool),
    Preview(bool),
    Opened(PathBuf, i64),
    ForgetOpened,
    Welcomed,
    Updates(bool),
    Checked(i64),
    Skip(Version),
    Up(PathBuf),
    Down(PathBuf),
    /// Something got another name.
    Moved(PathBuf, PathBuf),
}

fn read_opened(text: &str) -> Option<(PathBuf, i64)> {
    let (time, path) = text.split_once(' ')?;
    Some((from_hex(path)?, time.parse().ok()?))
}

impl Kept {
    fn apply(&mut self, edit: &Edit) {
        let at = |pins: &[PathBuf], path: &Path| pins.iter().position(|pin| pin == path);
        match edit {
            Edit::Look(look) => self.look = *look,
            Edit::Pin(path) if at(&self.pins, path).is_none() => self.pins.push(path.clone()),
            Edit::Pin(_) => {}
            Edit::Unpin(path) => self.pins.retain(|pin| pin != path),
            Edit::Grid(is_grid) => self.is_grid = *is_grid,
            Edit::Heat(is_heat) => self.is_heat = *is_heat,
            Edit::Preview(is_shown) => self.no_preview = !is_shown,
            Edit::Opened(path, time) => {
                self.recent.retain(|(old, _)| old != path);
                self.recent.insert(0, (path.clone(), *time));
                self.recent.truncate(RECENT);
            }
            Edit::Welcomed => self.is_welcomed = true,
            Edit::Updates(by_itself) => self.updates = Some(*by_itself),
            Edit::Checked(time) => self.checked = *time,
            Edit::Skip(version) => self.skipped = Some(*version),
            Edit::ForgetOpened => self.recent.clear(),
            Edit::Up(path) => {
                if let Some(at @ 1..) = at(&self.pins, path) {
                    self.pins.swap(at, at - 1);
                }
            }
            Edit::Down(path) => {
                if let Some(at) = at(&self.pins, path).filter(|at| at + 1 < self.pins.len()) {
                    self.pins.swap(at, at + 1);
                }
            }
            Edit::Moved(from, to) => {
                for pin in self.pins.iter_mut().chain(self.recent.iter_mut().map(|(path, _)| path)) {
                    *pin = moved(pin, from, to).unwrap_or_else(|| std::mem::take(pin));
                }
            }
        }
    }

    fn read(text: &str) -> Self {
        let mut kept = Self::default();
        for line in text.lines() {
            match line.split_once(' ') {
                Some(("look", "light")) => kept.look = Look::Light,
                Some(("look", "dark")) => kept.look = Look::Dark,
                Some(("look", "system")) => kept.look = Look::System,
                Some(("view", "grid")) => kept.is_grid = true,
                Some(("view", "list")) => kept.is_grid = false,
                Some(("map", "size")) => kept.is_heat = true,
                Some(("map", "type")) => kept.is_heat = false,
                Some(("welcomed", "yes")) => kept.is_welcomed = true,
                Some(("updates", "automatic")) => kept.updates = Some(true),
                Some(("updates", "manual")) => kept.updates = Some(false),
                Some(("checked", time)) if let Ok(time) = time.parse() => kept.checked = time,
                Some(("skip", version)) if let Some(version) = Version::read(version) => kept.skipped = Some(version),
                Some(("preview", "on")) => kept.no_preview = false,
                Some(("preview", "off")) => kept.no_preview = true,
                Some(("opened", rest)) if let Some(opened) = read_opened(rest) => kept.recent.push(opened),
                // The readable path after it is only for people.
                Some(("pin", rest)) if let Some(path) = from_hex(rest.split(' ').next().unwrap_or_default()) => {
                    kept.pins.push(path);
                }
                _ => kept.other.push(line.into()),
            }
        }
        kept
    }

    fn write(&self) -> String {
        let look = match self.look {
            Look::System => "system",
            Look::Light => "light",
            Look::Dark => "dark",
        };
        let view = if self.is_grid { "grid" } else { "list" };
        let preview = if self.no_preview { "off" } else { "on" };
        let mut text = format!("look {look}\nview {view}\npreview {preview}\n");
        if self.is_heat {
            text += "map size\n";
        }
        if self.is_welcomed {
            text += "welcomed yes\n";
        }
        if let Some(by_itself) = self.updates {
            text += if by_itself { "updates automatic\n" } else { "updates manual\n" };
        }
        if self.checked != 0 {
            text += &format!("checked {}\n", self.checked);
        }
        if let Some(version) = self.skipped {
            text += &format!("skip {version}\n");
        }
        for pin in &self.pins {
            // Some paths can't be written as text, and a name on Linux can have line ends.
            let readable = pin.to_string_lossy().replace(['\n', '\r'], " ");
            text += &format!("pin {} {readable}\n", hex(pin));
        }
        for (path, time) in &self.recent {
            text += &format!("opened {time} {}\n", hex(path));
        }
        self.other.iter().fold(text, |text, line| text + line + "\n")
    }

    /// The usual folders of the user, if nothing was saved yet.
    fn load(file: &Path) -> io::Result<Self> {
        match fs::read_to_string(file) {
            Ok(text) => Ok(Self::read(&text)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self { pins: usual(), ..Self::default() }),
            Err(error) => Err(error),
        }
    }

    fn save(&self, file: &Path) -> io::Result<()> {
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        // Whole or not at all.
        let new = file.with_extension(format!("{}.new", std::process::id()));
        fs::write(&new, self.write())?;
        fs::rename(&new, file).inspect_err(|_| {
            let _ = fs::remove_file(&new);
        })
    }
}

#[derive(Default)]
pub struct Settings {
    kept: Kept,
    /// Saves on its own thread. `None` if nothing is to be kept.
    saver: Option<(Sender<Edit>, JoinHandle<()>)>,
}

impl Settings {
    /// Reads them from this file, and keeps later changes there.
    pub fn open(file: Option<PathBuf>) -> Self {
        let Some(file) = file else { return Self::default() };
        let kept = Kept::load(&file).unwrap_or_default();
        let (edits, new) = channel::<Edit>();
        let saver = std::thread::spawn(move || {
            for edit in new {
                // Another window may have changed something. If the file can't be read, it must not be overwritten.
                let done = Kept::load(&file).and_then(|mut kept| {
                    kept.apply(&edit);
                    kept.save(&file)
                });
                if let Err(error) = done {
                    eprintln!("can't save the settings: {error}");
                }
            }
        });
        Self { kept, saver: Some((edits, saver)) }
    }

    pub fn look(&self) -> Look {
        self.kept.look
    }

    pub fn pins(&self) -> &[PathBuf] {
        &self.kept.pins
    }

    pub fn is_grid(&self) -> bool {
        self.kept.is_grid
    }

    pub fn is_heat(&self) -> bool {
        self.kept.is_heat
    }

    pub fn has_preview(&self) -> bool {
        !self.kept.no_preview
    }

    pub fn is_welcomed(&self) -> bool {
        self.kept.is_welcomed
    }

    /// Whether to look for new versions by itself, if the user has decided.
    pub fn updates(&self) -> Option<bool> {
        self.kept.updates
    }

    pub fn checked(&self) -> i64 {
        self.kept.checked
    }

    pub fn skipped(&self) -> Option<Version> {
        self.kept.skipped
    }

    pub fn recent(&self) -> &[(PathBuf, i64)] {
        &self.kept.recent
    }

    pub fn is_pinned(&self, folder: &Path) -> bool {
        self.kept.pins.iter().any(|pin| pin == folder)
    }

    pub fn edit(&mut self, edit: Edit) {
        self.kept.apply(&edit);
        if let Some((edits, _)) = &self.saver {
            let _ = edits.send(edit);
        }
    }
}

impl Drop for Settings {
    fn drop(&mut self) {
        // The last change would be lost if the app ended before it is saved.
        if let Some((edits, saver)) = self.saver.take() {
            drop(edits);
            let _ = saver.join();
        }
    }
}

/// Wherever they are, because Windows lets people move them.
#[cfg(windows)]
fn usual() -> Vec<PathBuf> {
    use std::os::windows::ffi::OsStringExt;

    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, SHGetKnownFolderPath,
    };
    let folders = [FOLDERID_Desktop, FOLDERID_Downloads, FOLDERID_Documents, FOLDERID_Pictures];
    let path = |id: windows_sys::core::GUID| {
        let mut text = std::ptr::null_mut();
        // SAFETY: the pointers are to live locals. The text ends with a zero and has to be freed in any case.
        unsafe {
            let result = SHGetKnownFolderPath(&id, 0, std::ptr::null_mut(), &mut text);
            let path = (result == 0 && !text.is_null()).then(|| {
                let length = (0..).take_while(|at| *text.add(*at) != 0).count();
                PathBuf::from(std::ffi::OsString::from_wide(std::slice::from_raw_parts(text, length)))
            });
            CoTaskMemFree(text.cast());
            path
        }
    };
    folders.into_iter().filter_map(path).collect()
}

#[cfg(not(windows))]
fn usual() -> Vec<PathBuf> {
    let Some(home) = std::env::home_dir().filter(|home| home.is_absolute()) else { return Vec::new() };
    let names = ["Desktop", "Downloads", "Documents", "Pictures"];
    names.map(|name| home.join(name)).into_iter().filter(|folder| folder.is_dir()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_and_changed() {
        let folder = std::env::temp_dir().join(format!("ggbrowser-settings-{}", std::process::id()));
        let file = folder.join("settings.txt");
        let [a, b, c] = ["a", "b ä\u{1F600}", "c"].map(|name| folder.join(name));
        {
            let mut first = Settings::open(Some(file.clone()));
            first.pins().to_vec().into_iter().for_each(|pin| first.edit(Edit::Unpin(pin)));
            [&a, &b, &c, &a].into_iter().for_each(|path| first.edit(Edit::Pin(path.clone())));
            assert_eq!(first.pins(), [a.clone(), b.clone(), c.clone()]);
            first.edit(Edit::Up(c.clone()));
            first.edit(Edit::Up(a.clone()));
            first.edit(Edit::Down(b.clone()));
            first.edit(Edit::Look(Look::Dark));
            first.edit(Edit::Heat(true));
        }
        fs::write(&file, fs::read_to_string(&file).unwrap() + "tabs 3\n").unwrap();
        {
            let mut one = Settings::open(Some(file.clone()));
            let mut two = Settings::open(Some(file.clone()));
            assert_eq!((one.look(), one.pins()), (Look::Dark, &[a.clone(), c.clone(), b.clone()][..]));
            // Neither window loses what the other one did.
            one.edit(Edit::Unpin(c.clone()));
            drop(one);
            two.edit(Edit::Moved(b.clone(), folder.join("new")));
        }
        assert_eq!(Settings::open(Some(file.clone())).pins(), [a, folder.join("new")]);
        assert!(fs::read_to_string(&file).unwrap().ends_with("tabs 3\n"));
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);

        // What can't be read stays as it is.
        fs::write(&file, b"look dark\n\xFF\xFE").unwrap();
        Settings::open(Some(file.clone())).edit(Edit::Look(Look::Light));
        assert_eq!(fs::read(&file).unwrap(), b"look dark\n\xFF\xFE");
        fs::remove_dir_all(&folder).unwrap();
    }
}
