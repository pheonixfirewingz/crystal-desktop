//! Playing an animated picture.
//!
//! Every frame is decoded up front (within Opal's pixel budget), so
//! playing a loop costs no decoding. The next frame is scheduled only after
//! the current one has reached the screen: a window that is minimized or
//! covered gets no frame callbacks, so it gets no deadlines and no wakeups.
//! Frames too short to be drawn at the app's frame rate are skipped, so the
//! animation keeps its speed.

use crystal_renderer::{ArgbImage, Frame};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub struct Playback {
    frames: Vec<(Arc<ArgbImage>, Duration)>,
    index: usize,
    /// Times the animation plays; 0 is forever.
    loops: u32,
    played: u32,
    playing: bool,
    /// When the next frame is due, set once the current frame is shown.
    due: Option<Instant>,
    /// When the current frame was due: its time is counted from then, not
    /// from when it reached the screen.
    started: Option<Instant>,
}

/// A frame this late was not merely waiting to be drawn; the window was
/// hidden, and the animation resumes instead of catching up.
const MAX_LATE: Duration = Duration::from_millis(250);

impl Playback {
    /// An animation from decoded frames; `None` for a single frame.
    pub fn new(frames: Vec<Frame>, loops: u32, playing: bool) -> Option<Self> {
        if frames.len() < 2 {
            return None;
        }
        Some(Self {
            frames: frames
                .into_iter()
                .map(|frame| (Arc::new(frame.image), frame.delay))
                .collect(),
            index: 0,
            loops,
            played: 0,
            playing,
            due: None,
            started: None,
        })
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn is_playing(&self) -> bool {
        self.playing
    }

    pub fn frame(&self) -> &Arc<ArgbImage> {
        &self.frames[self.index].0
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.due.filter(|_| self.playing)
    }

    /// The current frame reached the screen at `now`: schedule the next.
    pub fn shown(&mut self, now: Instant) {
        if self.playing && self.due.is_none() {
            let started = self
                .started
                .filter(|&at| now.saturating_duration_since(at) < MAX_LATE)
                .unwrap_or(now);
            self.started = Some(started);
            self.due = Some(started + self.frames[self.index].1);
        }
    }

    /// Moves to the frame due at `now`; returns whether it moved.
    pub fn advance(&mut self, now: Instant) -> bool {
        let mut moved = false;
        // At most one loop, whatever the delays claim.
        for _ in 0..self.frames.len() {
            let Some(due) = self.deadline().filter(|&due| due <= now) else {
                break;
            };
            self.started = Some(due);
            self.due = None;
            if !self.step() {
                return moved;
            }
            moved = true;
            let next = due + self.frames[self.index].1;
            if next <= now {
                self.due = Some(next);
            }
        }
        if moved {
            // Scheduled again once this frame is shown.
            self.due = None;
        }
        moved
    }

    /// Goes to the next frame, or stops after the last loop.
    fn step(&mut self) -> bool {
        if self.index + 1 < self.frames.len() {
            self.index += 1;
            return true;
        }
        self.played = self.played.saturating_add(1);
        if self.loops != 0 && self.played >= self.loops {
            // Finished: stay on the last frame.
            self.playing = false;
            return false;
        }
        self.index = 0;
        true
    }

    /// Starts or pauses; returns whether the frame changed (a finished
    /// animation starts over). `now` schedules the next frame at once,
    /// since the current one is already on screen.
    pub fn toggle(&mut self, now: Instant) -> bool {
        if self.playing {
            self.pause();
            return false;
        }
        self.playing = true;
        let restart = self.loops != 0 && self.played >= self.loops;
        if restart {
            self.played = 0;
            self.index = 0;
            self.started = None;
            return true;
        }
        self.shown(now);
        false
    }

    pub fn pause(&mut self) {
        self.playing = false;
        self.due = None;
        self.started = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frames(count: usize) -> Vec<Frame> {
        (0..count)
            .map(|i| Frame {
                image: ArgbImage {
                    width: 1,
                    height: 1,
                    pixels: vec![i as u32],
                },
                delay: Duration::from_millis(100),
            })
            .collect()
    }

    #[test]
    fn frames_wait_for_the_screen_and_loops_end_on_the_last_frame() {
        assert!(Playback::new(frames(1), 0, true).is_none());

        let start = Instant::now();
        let mut playback = Playback::new(frames(2), 1, true).unwrap();
        // Nothing is scheduled until the first frame is shown.
        assert_eq!(playback.deadline(), None);
        assert!(!playback.advance(start + Duration::from_secs(9)));
        playback.shown(start);
        assert_eq!(
            playback.deadline(),
            Some(start + Duration::from_millis(100))
        );
        assert!(!playback.advance(start + Duration::from_millis(50)));
        assert!(playback.advance(start + Duration::from_millis(100)));
        assert_eq!(playback.index, 1);
        // Not shown yet (the window may be hidden): no deadline.
        assert_eq!(playback.deadline(), None);
        playback.shown(start + Duration::from_millis(120));
        // One loop only: it stops on the last frame.
        assert!(!playback.advance(start + Duration::from_millis(220)));
        assert!(!playback.playing);
        assert_eq!(playback.index, 1);
        // Playing again starts over.
        assert!(playback.toggle(start + Duration::from_secs(1)));
        assert_eq!(playback.index, 0);
    }

    #[test]
    fn frames_shorter_than_a_drawn_one_are_skipped_at_full_speed() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut short = frames(10);
        for frame in &mut short {
            frame.delay = Duration::from_millis(20);
        }
        let mut playback = Playback::new(short, 0, true).unwrap();
        playback.shown(start);
        // Drawn every 42 ms, each frame reaching the screen 10 ms later.
        for step in 1..=20u64 {
            let now = step * 42;
            assert!(playback.advance(at(now)));
            assert_eq!(playback.index as u64, now / 20 % 10, "at {now} ms");
            playback.shown(at(now + 10));
        }
        // Hidden for a while: it goes on from the same frame.
        let index = playback.index;
        assert!(playback.advance(at(1000)));
        let resumed = playback.index;
        playback.shown(at(9000));
        assert_eq!(playback.deadline(), Some(at(9020)));
        assert!(resumed != index);
    }

    #[test]
    fn pausing_clears_the_deadline() {
        let start = Instant::now();
        let mut playback = Playback::new(frames(3), 0, true).unwrap();
        playback.shown(start);
        playback.pause();
        assert_eq!(playback.deadline(), None);
        assert!(!playback.toggle(start));
        assert_eq!(
            playback.deadline(),
            Some(start + Duration::from_millis(100))
        );
    }
}
