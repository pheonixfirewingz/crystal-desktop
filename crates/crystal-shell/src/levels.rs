//! Volume, mute and brightness changes, applied off the UI thread.
//!
//! Each PipeWire change connects, binds the node and syncs, and a logind
//! brightness change needs the system bus; either can stall for seconds
//! on a busy or hung service. One worker thread applies them, blocked in
//! `recv` while there is nothing to do (no wakeups). Changes that queue
//! while it works are merged: only the newest of each kind is applied.
//! Slider drags are also thinned to one change per
//! [`PREVIEW_INTERVAL`]; the release sends the final value.
//!
//! The microphone mute key needs the mixer read first, so the worker also
//! does that and answers with the new state on a channel whose eventfd
//! waker is in the shell's poll set.

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::Waker;
use crystal_ui::dbus::{Bus, BusKind};
use crystal_ui::pulse::SinkState;
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

/// Shortest time between two changes sent while a slider is dragged.
/// Matches Refract's `SLIDER_PREVIEW_INTERVAL`.
pub const PREVIEW_INTERVAL: Duration = Duration::from_millis(25);

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Volume(SinkState, u8),
    Muted(SinkState, bool),
    Brightness(u8),
    /// The microphone mute key: flip the default source's mute.
    ToggleMicrophone,
}

/// What the worker reports back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The default source's mute after a [`Change::ToggleMicrophone`], or
    /// `None` when there is no microphone.
    Microphone(Option<bool>),
}

/// The newest change of each kind.
#[derive(Default, Debug, PartialEq)]
struct Merged {
    volume: Option<(SinkState, u8)>,
    muted: Option<(SinkState, bool)>,
    brightness: Option<u8>,
    /// Microphone key presses queued; an even count leaves the mute as it is.
    microphone_toggles: u32,
}

impl Merged {
    fn add(&mut self, change: Change) {
        match change {
            Change::Volume(sink, percent) => self.volume = Some((sink, percent)),
            Change::Muted(sink, muted) => self.muted = Some((sink, muted)),
            Change::Brightness(percent) => self.brightness = Some(percent),
            Change::ToggleMicrophone => {
                self.microphone_toggles = self.microphone_toggles.saturating_add(1);
            }
        }
    }
}

/// The shell's handle on the worker, started at the first change.
pub struct Levels {
    /// `false` in deterministic runs: nothing is applied.
    enabled: bool,
    worker: Option<Worker>,
    last_preview: Option<Instant>,
    /// A drag value held back by the throttle, sent at release.
    held: Option<Change>,
}

impl Levels {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            worker: None,
            last_preview: None,
            held: None,
        }
    }

    /// Applies `change` soon, without waiting for it.
    pub fn send(&mut self, change: Change) {
        if !self.enabled {
            return;
        }
        if let Some(worker) = &self.worker
            && worker.changes.send(change.clone()).is_ok()
        {
            return;
        }
        self.worker = None;
        match Worker::start() {
            Ok(worker) => {
                let _ = worker.changes.send(change);
                self.worker = Some(worker);
            }
            Err(error) => eprintln!("crystal-shell: cannot start the levels thread: {error}"),
        }
    }

    /// The worker's answer waker, for the poll set; `None` until the
    /// first change starts the worker.
    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.worker.as_ref().map(|worker| worker.waker.as_fd())
    }

    /// Answers the worker sent since the last call.
    pub fn answers(&mut self) -> Vec<Answer> {
        let Some(worker) = &self.worker else {
            return Vec::new();
        };
        worker.waker.drain();
        worker.answers.try_iter().collect()
    }

    /// A slider moved to `change`: sent unless one was sent within
    /// [`PREVIEW_INTERVAL`], in which case it is held for [`Self::release`].
    pub fn preview(&mut self, change: Change, now: Instant) {
        if self
            .last_preview
            .is_some_and(|last| now.saturating_duration_since(last) < PREVIEW_INTERVAL)
        {
            self.held = Some(change);
            return;
        }
        self.last_preview = Some(now);
        self.held = None;
        self.send(change);
    }

    /// The slider was let go: the last value held back is sent.
    pub fn release(&mut self) {
        self.last_preview = None;
        if let Some(change) = self.held.take() {
            self.send(change);
        }
    }
}

struct Worker {
    changes: Sender<Change>,
    answers: Receiver<Answer>,
    waker: Arc<Waker>,
}

impl Worker {
    fn start() -> io::Result<Self> {
        let waker = Arc::new(Waker::new()?);
        let (changes, receiver) = channel();
        let (reply, answers) = channel();
        let thread_waker = Arc::clone(&waker);
        std::thread::Builder::new()
            .name("levels".into())
            .spawn(move || run(&receiver, &reply, &thread_waker))?;
        Ok(Self {
            changes,
            answers,
            waker,
        })
    }
}

fn run(receiver: &Receiver<Change>, reply: &Sender<Answer>, waker: &Waker) {
    let mut system_bus = None;
    while let Ok(first) = receiver.recv() {
        let mut merged = Merged::default();
        merged.add(first);
        merged.extend_from(receiver);
        if let Some(answer) = apply(merged, &mut system_bus) {
            if reply.send(answer).is_err() {
                return;
            }
            waker.wake();
        }
    }
}

impl Merged {
    fn extend_from(&mut self, receiver: &Receiver<Change>) {
        while let Ok(change) = receiver.try_recv() {
            self.add(change);
        }
    }
}

fn apply(merged: Merged, system_bus: &mut Option<Bus>) -> Option<Answer> {
    if let Some((sink, percent)) = merged.volume
        && let Err(error) = crystal_ui::pulse::set_volume(&sink, u32::from(percent))
    {
        eprintln!("crystal-shell: failed to change volume: {error}");
    }
    if let Some((sink, muted)) = merged.muted
        && let Err(error) = crystal_ui::pulse::set_muted(&sink, muted)
    {
        eprintln!("crystal-shell: failed to change mute: {error}");
    }
    if let Some(percent) = merged.brightness
        && let Err(error) = set_brightness(system_bus, percent)
    {
        eprintln!("crystal-shell: cannot set brightness: {error}");
    }
    (merged.microphone_toggles > 0)
        .then(|| Answer::Microphone(toggle_microphone(merged.microphone_toggles % 2 == 1)))
}

/// Reads the default source and, when `flip`, inverts its mute. Returns
/// the mute it has afterwards, or `None` without a microphone.
fn toggle_microphone(flip: bool) -> Option<bool> {
    let mixer = crystal_ui::pulse::Mixer::read().ok()?;
    let source = mixer.source()?;
    if !flip {
        return Some(source.muted);
    }
    let muted = !source.muted;
    match crystal_ui::pulse::set_source_muted(source, muted) {
        Ok(()) => Some(muted),
        Err(error) => {
            eprintln!("crystal-shell: failed to change microphone mute: {error}");
            Some(source.muted)
        }
    }
}

/// Through sysfs when the backlight is writable, else logind on one
/// system bus connection kept for later changes.
fn set_brightness(system_bus: &mut Option<Bus>, percent: u8) -> io::Result<()> {
    if crystal_sys::power::backlight().is_some_and(|backlight| backlight.writable) {
        return crystal_sys::power::set_brightness(percent);
    }
    if system_bus.is_none() {
        *system_bus = Some(Bus::open(BusKind::System)?);
    }
    let result = crystal_ui::dbus::system::set_brightness(system_bus.as_mut(), percent);
    if result.is_err() {
        *system_bus = None;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sink() -> SinkState {
        SinkState {
            index: 3,
            name: "out".into(),
            volumes: vec![65536],
            muted: false,
        }
    }

    #[test]
    fn queued_changes_merge_to_the_newest_of_each_kind() {
        let (sender, receiver) = channel();
        for percent in 1..=50 {
            sender.send(Change::Volume(sink(), percent)).unwrap();
        }
        sender.send(Change::Brightness(40)).unwrap();
        sender.send(Change::Muted(sink(), true)).unwrap();
        sender.send(Change::Brightness(60)).unwrap();
        for _ in 0..3 {
            sender.send(Change::ToggleMicrophone).unwrap();
        }
        let mut merged = Merged::default();
        merged.extend_from(&receiver);
        assert_eq!(
            merged,
            Merged {
                volume: Some((sink(), 50)),
                muted: Some((sink(), true)),
                brightness: Some(60),
                microphone_toggles: 3,
            }
        );
    }

    #[test]
    fn drags_are_thinned_and_the_release_sends_the_last_value() {
        let mut levels = Levels::new(false);
        let t0 = Instant::now();
        levels.preview(Change::Brightness(10), t0);
        assert_eq!(levels.held, None);
        levels.preview(Change::Brightness(11), t0 + Duration::from_millis(5));
        levels.preview(Change::Brightness(12), t0 + Duration::from_millis(10));
        assert_eq!(levels.held, Some(Change::Brightness(12)));
        levels.preview(Change::Brightness(13), t0 + PREVIEW_INTERVAL);
        assert_eq!(levels.held, None);
        levels.preview(Change::Brightness(14), t0 + PREVIEW_INTERVAL);
        levels.release();
        assert_eq!(levels.held, None);
        assert_eq!(levels.last_preview, None);
    }
}
