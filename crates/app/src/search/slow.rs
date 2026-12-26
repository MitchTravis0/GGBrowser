//! Searches one folder without the service: reads everything in it first, as any program could.

use std::path::{Component, Path, PathBuf};

use ggb_core::IndexBuilder;
use ggb_platform::{Scanner, Walker};

use super::*;

/// How often to look whether the folder is read.
const LOOK: Duration = Duration::from_millis(50);
/// How long to go on with what was read, at least. Reading keeps the drive busy.
const FRESH: Duration = Duration::from_secs(10);

/// What is in a folder.
struct Walked {
    place: PathBuf,
    index: Arc<Index>,
    /// The folder as the index calls it. Links and drives with two names lead elsewhere.
    under: String,
    at: Instant,
    took: Duration,
}

type Done = Arc<Mutex<Option<Result<Walked, String>>>>;

struct Running {
    place: PathBuf,
    cancel: Arc<AtomicBool>,
    done: Done,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct Slow {
    ready: Option<Walked>,
    running: Option<Running>,
    /// What was answered from `ready`.
    answered: Option<Wanted>,
}

fn walk(place: PathBuf, cancel: &AtomicBool) -> Result<Walked, String> {
    let start = Instant::now();
    let real = std::fs::canonicalize(&place).map_err(|error| format!("Can't read this folder: {error}"))?;
    let mut index = IndexBuilder::default();
    Walker::default().scan(&real, &mut index, cancel).map_err(|error| error.to_string())?;
    let (index, _) = index.finish().map_err(|error| error.to_string())?;
    // It begins with the folders above. `\` after a drive isn't one of them.
    let above = real.components().enumerate().filter(|(at, part)| *at == 0 || *part != Component::RootDir).count() - 1;
    let under = String::from_utf8_lossy(&index.path(above as u32, std::path::MAIN_SEPARATOR as u8)).into_owned();
    Ok(Walked { place, index: index.into(), under, at: Instant::now(), took: start.elapsed() })
}

impl Slow {
    /// Frees what was read.
    pub fn stop(&mut self) {
        *self = Self::default();
    }

    /// Does what is needed most, and says how long to wait before the next step.
    pub fn step(&mut self, wanted: &Wanted, place: &Path, shared: &Shared) -> Duration {
        if self.running.as_ref().is_some_and(|running| running.place != place) {
            self.running = None;
        }
        let done = self.running.as_ref().and_then(|running| running.done.lock().unwrap().take());
        match done {
            Some(Ok(walked)) => {
                (self.running, self.ready, self.answered) = (None, Some(walked), None);
            }
            Some(Err(error)) => {
                (self.running, self.ready) = (None, None);
                shared.notice(None);
                shared.refuse(wanted.clone(), error, Duration::ZERO);
                return FRESH;
            }
            None => {}
        }
        self.ready.take_if(|ready| ready.place != place);
        let left = self.ready.as_ref().map(|ready| FRESH.max(ready.took * 50).saturating_sub(ready.at.elapsed()));
        if left.is_none_or(|left| left.is_zero()) && self.running.is_none() {
            self.start(place);
        }
        match &self.ready {
            Some(ready) => {
                shared.notice(None);
                if self.answered.as_ref() != Some(wanted) {
                    let text = wanted.query_in(Some(&ready.under));
                    if search_index(&ready.index, wanted, &text, ready.took, shared) {
                        self.answered = Some(wanted.clone());
                    }
                }
            }
            None => {
                let name = place.file_name().unwrap_or(place.as_os_str()).to_string_lossy();
                shared.notice(Some(format!("Reading “{name}” to search in it…")));
            }
        }
        if self.running.is_some() { LOOK } else { left.unwrap_or(LOOK).max(LOOK) }
    }

    fn start(&mut self, place: &Path) {
        let (cancel, done) = (Arc::new(AtomicBool::new(false)), Done::default());
        self.running = Some(Running { place: place.into(), cancel: cancel.clone(), done: done.clone() });
        let place = place.to_owned();
        std::thread::spawn(move || {
            let walked = walk(place, &cancel);
            *done.lock().unwrap() = Some(walked);
        });
    }
}

/// Where there is no service at all.
#[cfg(not(windows))]
pub(super) fn run(shared: &Shared) {
    let mut slow = Slow::default();
    let mut wanted = Wanted::default();
    shared.missing(true);
    loop {
        let pause = match &wanted.place {
            Some(place) if wanted.is_search() => Some(slow.step(&wanted, place, shared)),
            _ => {
                slow.stop();
                shared.notice(Some(NOT_RUNNING.into()));
                None
            }
        };
        if let Some(new) = shared.next(pause, slow.running.is_none()) {
            wanted = new;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As when changing between two tabs.
    #[test]
    fn from_one_folder_to_another() {
        let top = std::env::temp_dir().join(format!("ggb-slow-{}", std::process::id()));
        for (folder, count) in [("one", 1), ("two", 2)] {
            std::fs::create_dir_all(top.join(folder)).unwrap();
            for i in 0..count {
                std::fs::write(top.join(folder).join(format!("slowtest {i}")), "").unwrap();
            }
        }
        let shared = Shared {
            wanted: Mutex::default(),
            changed: Condvar::default(),
            cancel: AtomicBool::default(),
            in_front: AtomicBool::new(true),
            answer: Mutex::default(),
            notice: Mutex::default(),
            is_missing: Mutex::default(),
            ready: Box::new(|| {}),
        };
        let mut slow = Slow::default();
        for (folder, count) in [("one", 1), ("two", 2), ("one", 1)] {
            let place = top.join(folder);
            let wanted = Wanted { place: Some(place.clone()), text: "slowtest".into(), ..Wanted::default() };
            let start = Instant::now();
            let answer = loop {
                assert!(start.elapsed() < Duration::from_secs(10));
                let pause = slow.step(&wanted, &place, &shared);
                if let Some(answer) = shared.answer.lock().unwrap().take() {
                    assert!(slow.running.is_none(), "it reads again at once");
                    assert!(pause > LOOK);
                    break answer;
                }
                std::thread::sleep(Duration::from_millis(5));
            };
            assert_eq!((answer.wanted.place, answer.total), (Some(place), count));
        }
        std::fs::remove_dir_all(top).unwrap();
    }
}
