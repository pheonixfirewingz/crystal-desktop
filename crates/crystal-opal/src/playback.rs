//! Playing an animated picture.
//!
//! Every frame is decoded up front (within Opal's pixel budget), so
//! playing a loop costs no decoding. The next frame is scheduled only after
//! the current one has reached the screen: a window that is minimized or
//! covered gets no frame callbacks, so it gets no deadlines and no wakeups.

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
}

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
            self.due = Some(now + self.frames[self.index].1);
        }
    }

    /// Moves to the next frame if it is due; returns whether it moved.
    pub fn advance(&mut self, now: Instant) -> bool {
        match self.deadline() {
            Some(due) if due <= now => {}
            _ => return false,
        }
        self.due = None;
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
            return true;
        }
        self.shown(now);
        false
    }

    pub fn pause(&mut self) {
        self.playing = false;
        self.due = None;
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
    fn a_still_picture_has_no_playback() {
        assert!(Playback::new(frames(1), 0, true).is_none());
    }

    #[test]
    fn frames_wait_for_the_screen_and_loops_end_on_the_last_frame() {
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
