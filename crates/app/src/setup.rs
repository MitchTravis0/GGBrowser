//! Setting up search: asking for permission once, then watching the drives being read.
//!
//! `Real` does it, with the help of `ggb-service`. `StandIn` only plays it and changes nothing.

use std::io;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;

use crate::open::Owner;

/// How often the progress is asked for.
const LOOK: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Waiting,
    /// With the part that is done, from 0 to 1, if that is known.
    Reading(Option<f32>),
    Ready,
    Failed,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Progress {
    /// Such as `C:`.
    pub drive: String,
    pub state: State,
}

/// Both are called on another thread, and may take long.
pub trait Installer: Send + Sync {
    /// Asks the user for permission and starts the service. `false` if the user said no.
    fn install(&self, owner: Owner) -> io::Result<bool>;
    fn progress(&self) -> io::Result<Vec<Progress>>;
    /// Asks for permission and takes everything away again. `false` if the user said no.
    fn remove(&self, owner: Owner) -> io::Result<bool>;
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Job {
    #[default]
    Install,
    Remove,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub enum Stage {
    #[default]
    Offer,
    /// The system is asking the user.
    Asking,
    Declined,
    Failed(String),
    Reading(Vec<Progress>),
    /// Some drives may have failed.
    Done(Vec<Progress>),
}

impl Stage {
    pub fn is_running(&self) -> bool {
        matches!(self, Self::Asking | Self::Reading(_))
    }

    /// For the line at the bottom and for screen readers.
    pub fn describe(&self, job: Job) -> &'static str {
        match self {
            Self::Offer if job == Job::Remove => "Search is set up",
            Self::Declined if job == Job::Remove => "Search wasn't removed, because permission wasn't given",
            Self::Failed(_) if job == Job::Remove => "Removing search didn't work",
            Self::Done(_) if job == Job::Remove => "Search was removed",
            Self::Offer => "Search isn't set up yet",
            Self::Asking => "Waiting for your permission",
            Self::Declined => "Search wasn't set up, because permission wasn't given",
            Self::Failed(_) => "Setting up search didn't work",
            Self::Reading(_) => "Reading the lists of files on your drives",
            Self::Done(_) => "Search is ready",
        }
    }
}

pub struct Setup {
    installer: Arc<dyn Installer>,
    pub stage: Stage,
    pub job: Job,
    /// The user opened it, so it stays even if there is a service already.
    pub is_chosen: bool,
    news: (Sender<Stage>, Receiver<Stage>),
}

impl Setup {
    pub fn new(installer: Arc<dyn Installer>) -> Self {
        Self { installer, stage: Stage::Offer, job: Job::Install, is_chosen: false, news: channel() }
    }

    /// Does nothing while it is running.
    pub fn start(&mut self, owner: Owner, ctx: &egui::Context) {
        if self.stage.is_running() {
            return;
        }
        self.stage = Stage::Asking;
        let job = self.job;
        let (installer, news, ctx) = (self.installer.clone(), self.news.0.clone(), ctx.clone());
        std::thread::spawn(move || {
            // Fails once the window is closed.
            let tell = |stage| {
                let is_open = news.send(stage).is_ok();
                ctx.request_repaint();
                is_open
            };
            let done = match job {
                Job::Install => installer.install(owner),
                Job::Remove => installer.remove(owner),
            };
            match done {
                Ok(true) if job == Job::Remove => {
                    tell(Stage::Done(Vec::new()));
                    return;
                }
                Ok(true) => {}
                Ok(false) => {
                    tell(Stage::Declined);
                    return;
                }
                Err(error) => {
                    tell(Stage::Failed(error.to_string()));
                    return;
                }
            }
            loop {
                let stage = match installer.progress() {
                    Ok(drives) => {
                        let is_over = |drive: &Progress| matches!(drive.state, State::Ready | State::Failed);
                        // Without any drive there would be nothing to search.
                        match (drives.iter().all(is_over), drives.iter().any(|drive| drive.state == State::Ready)) {
                            (true, true) => Stage::Done(drives),
                            (true, false) => Stage::Failed("no drive could be read".into()),
                            _ => Stage::Reading(drives),
                        }
                    }
                    Err(error) => Stage::Failed(error.to_string()),
                };
                let goes_on = matches!(stage, Stage::Reading(_));
                if !tell(stage) || !goes_on {
                    return;
                }
                std::thread::sleep(LOOK);
            }
        });
    }

    /// Takes over what happened since. Whether there was something.
    pub fn receive(&mut self) -> bool {
        let new = self.news.1.try_iter().last();
        let is_new = new.is_some();
        self.stage = new.unwrap_or_else(|| std::mem::take(&mut self.stage));
        is_new
    }
}

/// Sets up the search service of Windows.
#[cfg(windows)]
pub struct Real;

#[cfg(windows)]
impl Real {
    fn run(word: &str, owner: Owner) -> io::Result<bool> {
        let program = std::env::current_exe()?.with_file_name("ggb-service.exe");
        ggb_service::setup::ask_and_run(&program, word, owner.number())
    }
}

#[cfg(windows)]
impl Installer for Real {
    fn install(&self, owner: Owner) -> io::Result<bool> {
        Self::run("install", owner)
    }

    /// The service starts to read by itself.
    fn progress(&self) -> io::Result<Vec<Progress>> {
        let start = Instant::now();
        loop {
            match drives_of(ggb_service::PIPE) {
                // It can be busy for a moment, or start again.
                Err(_) if start.elapsed() < Duration::from_secs(5) => std::thread::sleep(LOOK),
                result => return result,
            }
        }
    }

    fn remove(&self, owner: Owner) -> io::Result<bool> {
        Self::run("remove", owner)
    }
}

/// How far the service at this pipe is.
pub fn drives_of(pipe: &str) -> io::Result<Vec<Progress>> {
    use ggb_service::client::Client;
    use ggb_service::protocol::{DriveState, Reply, Request};
    match Client::connect(pipe, crate::search::RUN_BY)?.ask(&Request::Status)? {
        Reply::Status(drives) => Ok(drives
            .into_iter()
            .map(|drive| Progress {
                drive: drive.name,
                state: match drive.state {
                    DriveState::Starting => State::Reading(None),
                    DriveState::Ready => State::Ready,
                    DriveState::Failed => State::Failed,
                },
            })
            .collect()),
        Reply::Refused(why) => Err(io::Error::other(why)),
        Reply::Results(_) | Reply::Space(_) | Reply::Twins(_) => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// How a trial goes on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Answer {
    Yes,
    No,
    /// Something goes wrong before anything is read.
    Error,
    /// The last drive can't be read.
    BadDrive,
}

/// Plays all steps without installing or reading anything.
pub struct StandIn {
    drives: Vec<String>,
    /// How long each drive takes.
    each: Duration,
    answers: (Mutex<Sender<Answer>>, Mutex<Receiver<Answer>>),
    begun: Mutex<Option<(Instant, Answer)>>,
}

impl StandIn {
    pub fn new(drives: Vec<String>, each: Duration) -> Self {
        let (sender, receiver) = channel();
        Self { drives, each, answers: (sender.into(), receiver.into()), begun: Mutex::default() }
    }

    /// Instead of the question from Windows.
    pub fn answer(&self, answer: Answer) {
        let _ = self.answers.0.lock().unwrap().send(answer);
    }
}

impl Installer for StandIn {
    fn remove(&self, owner: Owner) -> io::Result<bool> {
        self.install(owner)
    }

    fn install(&self, _: Owner) -> io::Result<bool> {
        let answer = self.answers.1.lock().unwrap().recv().map_err(io::Error::other)?;
        *self.begun.lock().unwrap() = Some((Instant::now(), answer));
        match answer {
            Answer::Yes | Answer::BadDrive => Ok(true),
            Answer::No => Ok(false),
            Answer::Error => Err(io::Error::other("this is only a made-up error")),
        }
    }

    fn progress(&self) -> io::Result<Vec<Progress>> {
        let (begun, answer) = self.begun.lock().unwrap().ok_or(io::ErrorKind::NotFound)?;
        let done = begun.elapsed().as_secs_f32() / self.each.as_secs_f32().max(0.001);
        let last = self.drives.len().saturating_sub(1);
        let state = |at: usize| match done - at as f32 {
            part if part < 0.0 => State::Waiting,
            part if part < 1.0 => State::Reading(Some(part)),
            _ if at == last && answer == Answer::BadDrive => State::Failed,
            _ => State::Ready,
        };
        Ok(self
            .drives
            .iter()
            .enumerate()
            .map(|(at, drive)| Progress { drive: drive.clone(), state: state(at) })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(drives: &[&str], answer: Answer) -> Vec<Stage> {
        let drives = drives.iter().map(|name| (*name).to_owned()).collect();
        let stand_in = Arc::new(StandIn::new(drives, Duration::from_millis(250)));
        stand_in.answer(answer);
        let mut setup = Setup::new(stand_in);
        let mut stages = Vec::new();
        setup.start(Owner::default(), &egui::Context::default());
        let start = Instant::now();
        while setup.stage.is_running() {
            assert!(start.elapsed() < Duration::from_secs(10));
            if setup.receive() {
                stages.push(setup.stage.clone());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        stages
    }

    #[test]
    fn every_way_it_can_go() {
        let stages = run(&["C:", "D:"], Answer::Yes);
        assert!(matches!(&stages[0], Stage::Reading(drives) if drives[1].state == State::Waiting), "{stages:?}");
        assert!(
            matches!(stages.last(), Some(Stage::Done(drives)) if drives.iter().all(|one| one.state == State::Ready))
        );
        let stages = run(&["C:", "D:"], Answer::BadDrive);
        let Some(Stage::Done(drives)) = stages.last() else { panic!("{stages:?}") };
        assert_eq!(drives.iter().map(|one| one.state).collect::<Vec<_>>(), [State::Ready, State::Failed]);
        assert_eq!(run(&["C:"], Answer::No), [Stage::Declined]);
        assert!(matches!(&run(&["C:"], Answer::Error)[..], [Stage::Failed(_)]));
        assert!(matches!(run(&["C:"], Answer::BadDrive).last(), Some(Stage::Failed(_))));
        assert!(matches!(run(&[], Answer::Yes).last(), Some(Stage::Failed(_))));

        // Taking it away again has no drives to read.
        let stand_in = Arc::new(StandIn::new(vec!["C:".into()], Duration::ZERO));
        let mut setup = Setup::new(stand_in.clone());
        setup.job = Job::Remove;
        for (answer, stage) in [(Answer::No, Stage::Declined), (Answer::Yes, Stage::Done(Vec::new()))] {
            stand_in.answer(answer);
            setup.start(Owner::default(), &egui::Context::default());
            while !setup.receive() {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(setup.stage, stage);
        }
    }
}
