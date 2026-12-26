//! Uses the window by itself, with the same events that a person would cause, and times each frame.

use std::time::{Duration, Instant};

use eframe::egui::{
    self, Event, Modifiers, MouseWheelSource, MouseWheelUnit, RawInput, TouchPhase, ViewportCommand, vec2,
};

use crate::process;
use crate::window::Window;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Start,
    Use,
}

/// Searches to type, one key at a time.
const TYPED: [&str; 4] = ["report", "config json", "ext:pdf invoice", "отчёт"];
const KEY_EVERY: Duration = Duration::from_millis(120);
const EACH_SCROLL: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Step {
    /// Until the first results are drawn.
    First,
    Typing,
    /// Until the long list is there.
    LongList,
    Still,
    Wheel,
    FastWheel,
    /// Like pulling the scroll bar through the whole list.
    Drag,
    /// To a new place every frame, so that nothing can be reused.
    Jumps,
    Idle,
    Done,
}

pub struct Measure {
    kind: Kind,
    step: Step,
    since: Instant,
    last_frame: Option<Instant>,
    first_frame: Option<Duration>,
    /// Time between frames, and the time spent working on each.
    frames: Vec<(Duration, Duration)>,
    keys: Vec<(usize, String)>,
    /// When the last key was pressed, until its results are drawn.
    waiting: Option<Instant>,
    /// Results went into the last frame, so by now they are on the screen.
    drawn: bool,
    next_key: Instant,
    delays: Vec<Duration>,
    wheel: bool,
}

impl Measure {
    pub fn new(kind: Kind) -> Self {
        let mut keys: Vec<_> =
            TYPED.iter().flat_map(|text| text.chars().enumerate().map(|(at, key)| (at, key.to_string()))).collect();
        keys.reverse();
        Self {
            kind,
            step: Step::First,
            since: Instant::now(),
            last_frame: None,
            first_frame: None,
            frames: Vec::new(),
            keys,
            waiting: None,
            drawn: false,
            next_key: Instant::now(),
            delays: Vec::new(),
            wheel: false,
        }
    }

    /// Adds events before the window sees them.
    pub fn input(&mut self, input: &mut RawInput) {
        match self.step {
            Step::Typing if self.waiting.is_none() && Instant::now() >= self.next_key => {
                if let Some((_, key)) = self.keys.pop() {
                    input.events.push(Event::Text(key));
                    self.waiting = Some(Instant::now());
                    self.next_key = Instant::now() + KEY_EVERY;
                }
            }
            Step::Wheel | Step::FastWheel => {
                input.events.push(Event::PointerMoved(egui::pos2(400.0, 400.0)));
                // One notch is 3 lines. Slow: 15 notches a second. Fast: as with a free-spinning wheel.
                let (notches, every) = if self.step == Step::Wheel { (1.0, 66) } else { (10.0, 20) };
                if self.next_key <= Instant::now() {
                    self.next_key = Instant::now() + Duration::from_millis(every);
                    input.events.push(Event::MouseWheel {
                        unit: MouseWheelUnit::Line,
                        delta: vec2(0.0, -notches),
                        phase: TouchPhase::Move,
                        source: MouseWheelSource::Unknown,
                        modifiers: Modifiers::NONE,
                    });
                    self.wheel = true;
                }
            }
            _ => {}
        }
    }

    /// Runs at the start of each frame. By then the last one is on the screen.
    pub fn frame(&mut self, window: &mut Window, ctx: &egui::Context, work: Option<f32>) {
        let now = Instant::now();
        if let Some(last) = self.last_frame.replace(now) {
            self.frames.push((now - last, Duration::from_secs_f32(work.unwrap_or(0.0))));
            // This is the second frame, so the window has been visible since the end of the first.
            self.first_frame.get_or_insert_with(process::age);
        }
        let current = window.answer.as_ref().is_some_and(|answer| answer.wanted.text == window.text);
        match self.step {
            Step::First => {
                if window.text.is_empty() {
                    window.text = "report".into();
                }
                if std::mem::replace(&mut self.drawn, current) {
                    println!(
                        "window drawn after {} ms, results after {} ms",
                        self.first_frame.unwrap_or_default().as_millis(),
                        process::age().as_millis()
                    );
                    if self.kind == Kind::Start {
                        self.go(Step::Done);
                    } else {
                        self.go(Step::Typing);
                        window.text.clear();
                    }
                }
            }
            Step::Typing => {
                if self.waiting.is_some() && std::mem::replace(&mut self.drawn, current) {
                    self.drawn = false;
                    self.delays.extend(self.waiting.take().map(|pressed| pressed.elapsed()));
                    match self.keys.last() {
                        Some((0, _)) => window.text.clear(),
                        Some(_) => {}
                        None => {
                            println!(
                                "typing: {} keys, results on the screen after {}",
                                self.delays.len(),
                                spread(self.delays.clone())
                            );
                            window.text = "e".into();
                            self.go(Step::LongList);
                        }
                    }
                }
            }
            Step::LongList => {
                let complete = window.answer.as_ref().is_some_and(|answer| answer.found.len() == answer.rows);
                if std::mem::replace(&mut self.drawn, current && complete) {
                    let rows = window.answer.as_ref().map_or(0, |answer| answer.found.len());
                    println!("scrolling {rows} rows:");
                    self.go(Step::Still);
                }
            }
            Step::Still => self.go_after(Duration::from_secs(1), Step::Wheel),
            Step::Wheel => self.go_after(EACH_SCROLL, Step::FastWheel),
            Step::FastWheel => self.go_after(EACH_SCROLL, Step::Drag),
            Step::Drag => {
                window.scroll_to = Some(self.rows(window) * self.since.elapsed().as_secs_f32() / 4.0);
                self.go_after(EACH_SCROLL, Step::Jumps);
            }
            Step::Jumps => {
                // Steps by the golden ratio visit all parts of the list evenly.
                window.scroll_to = Some(self.rows(window) * (self.frames.len() as f32 * 0.618_034).fract());
                self.go_after(EACH_SCROLL, Step::Idle);
                if self.step == Step::Idle {
                    // Past the end, where the list must come to rest too.
                    window.scroll_to = Some(self.rows(window) + 10.0);
                }
            }
            Step::Idle => {
                if self.since.elapsed() > Duration::from_secs(3) {
                    println!("idle: {} frames in 3 s", self.frames.len());
                    println!("memory: {:.0} MB", process::memory() as f64 / 1e6);
                    self.go(Step::Done);
                } else {
                    ctx.request_repaint_after(Duration::from_millis(3100).saturating_sub(self.since.elapsed()));
                    return;
                }
            }
            Step::Done => ctx.send_viewport_cmd(ViewportCommand::Close),
        }
        ctx.request_repaint();
    }

    fn rows(&self, window: &Window) -> f32 {
        window.answer.as_ref().map_or(0.0, |answer| answer.found.len() as f32)
    }

    fn go_after(&mut self, time: Duration, next: Step) {
        if self.since.elapsed() < time {
            return;
        }
        // The first frames still belong to the step before.
        let frames = self.frames.split_off(self.frames.len().min(3));
        let between: Vec<_> = frames.iter().map(|frame| frame.0).collect();
        let mut sorted = between.clone();
        sorted.sort();
        // The median is the pace of the screen. Later than one and a half times that is a missed one.
        let pace = sorted.get(sorted.len() / 2).copied().unwrap_or_default();
        let missed = between.iter().filter(|time| **time > pace * 3 / 2).count();
        println!(
            "  {:<9} {} frames, pace {:.1} ms, {missed} late, longest {:.1} ms; work {}",
            format!("{:?}", self.step),
            frames.len(),
            ms(pace),
            ms(sorted.last().copied().unwrap_or_default()),
            spread(frames.iter().map(|frame| frame.1).collect())
        );
        if matches!(self.step, Step::Wheel | Step::FastWheel) && !std::mem::take(&mut self.wheel) {
            println!("  the wheel was never turned");
        }
        self.go(next);
    }

    fn go(&mut self, next: Step) {
        self.step = next;
        self.since = Instant::now();
        self.frames.clear();
        self.drawn = false;
    }
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1e3
}

fn spread(mut times: Vec<Duration>) -> String {
    times.sort();
    let at =
        |share: f64| times.get((times.len() as f64 * share) as usize).or(times.last()).copied().unwrap_or_default();
    format!(
        "median {:.1} ms, 95th {:.1}, 99th {:.1}, worst {:.1}",
        ms(at(0.5)),
        ms(at(0.95)),
        ms(at(0.99)),
        ms(at(1.0))
    )
}
