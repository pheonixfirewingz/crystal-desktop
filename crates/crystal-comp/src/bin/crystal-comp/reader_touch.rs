//! Touch while the screen reader listens: the touchscreen explores and
//! takes the screen reader's gestures instead of tapping apps
//! (`plan/accessibility.md`, "Touch").
//!
//! Every decision is made when a finger moves or lifts, never on a timer:
//! a tap explores when it lifts, and a second tap soon after activates.

use crystal_comp::desktop::InputEvent;
use crystal_wayland::a11y::wire::{
    COMMAND_ACTIVATE, COMMAND_CURTAIN, COMMAND_FIRST, COMMAND_NEXT, COMMAND_NEXT_WINDOW,
    COMMAND_PREVIOUS, COMMAND_PREVIOUS_WINDOW, COMMAND_ROTOR_DOWN, COMMAND_ROTOR_NEXT,
    COMMAND_ROTOR_PREVIOUS, COMMAND_ROTOR_UP, COMMAND_SAY_ALL, COMMAND_STOP,
};
use std::f64::consts::PI;
use std::time::{Duration, Instant};

/// Fingers followed at once; more are ignored.
const MAX_FINGERS: usize = 5;
/// Farther than this (logical pixels) from where it went down, a finger
/// moved: no longer a tap.
const TAP_SLOP: f64 = 12.0;
/// A swipe travels at least this far...
const SWIPE_DISTANCE: f64 = 40.0;
/// ...within this long. Slower movement explores.
const SWIPE_TIME: Duration = Duration::from_millis(350);
/// A finger that moved and is still down after this explores.
const EXPLORE_AFTER: Duration = Duration::from_millis(150);
/// Taps this close together in time count as one double or triple tap.
const MULTI_TAP: Duration = Duration::from_millis(400);
/// ...and this close together in place (one finger).
const MULTI_TAP_DISTANCE: f64 = 48.0;
/// Turning two fingers this far (radians) turns the rotor one setting.
const ROTOR_STEP: f64 = PI / 6.0;

/// What a gesture does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReaderTouch {
    /// Read what is under this point (output logical pixels).
    Explore(f64, f64),
    /// A `crystal_a11y_consumer_v1.command`.
    Command(u32),
}

#[derive(Clone, Copy)]
struct Finger {
    id: i32,
    start: (f64, f64),
    at: (f64, f64),
}

struct Gesture {
    started: Instant,
    most_fingers: usize,
    moved: bool,
    exploring: bool,
    rotated: bool,
    /// The angle between two fingers when the rotor last turned.
    angle: Option<f64>,
    /// Sum of lifted fingers' travel, and how many lifted.
    travel: (f64, f64),
    lifted: usize,
    /// Where the first finger is or lifted.
    point: (f64, f64),
}

#[derive(Clone, Copy)]
struct Taps {
    fingers: usize,
    count: u32,
    at: Instant,
    point: (f64, f64),
}

#[derive(Default)]
pub struct ReaderGestures {
    fingers: Vec<Finger>,
    gesture: Option<Gesture>,
    taps: Option<Taps>,
}

impl ReaderGestures {
    /// A gesture is under way: its fingers stay with the recognizer even
    /// if the reader stops listening before they lift.
    pub fn active(&self) -> bool {
        self.gesture.is_some()
    }

    /// Takes one touch event in backend coordinates; `inv` turns them into
    /// logical pixels.
    pub fn handle(&mut self, event: &InputEvent, now: Instant, inv: f64) -> Vec<ReaderTouch> {
        match *event {
            InputEvent::TouchDown { id, x, y } => {
                let at = (x * inv, y * inv);
                let gesture = self.gesture.get_or_insert(Gesture {
                    started: now,
                    most_fingers: 0,
                    moved: false,
                    exploring: false,
                    rotated: false,
                    angle: None,
                    travel: (0.0, 0.0),
                    lifted: 0,
                    point: at,
                });
                if self.fingers.len() < MAX_FINGERS && !self.fingers.iter().any(|f| f.id == id) {
                    self.fingers.push(Finger { id, start: at, at });
                    gesture.most_fingers = gesture.most_fingers.max(self.fingers.len());
                    gesture.angle = (self.fingers.len() == 2).then(|| angle(&self.fingers));
                }
                Vec::new()
            }
            InputEvent::TouchMotion { id, x, y } => self.moved(id, (x * inv, y * inv), now),
            InputEvent::TouchUp { id } => self.lifted(id, now),
            // Fingers move one event at a time; the pair's angle is only
            // meaningful once the frame moved them all.
            InputEvent::TouchFrame => self.turned(),
            InputEvent::TouchCancel => {
                self.fingers.clear();
                self.gesture = None;
                self.taps = None;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn moved(&mut self, id: i32, at: (f64, f64), now: Instant) -> Vec<ReaderTouch> {
        let (Some(gesture), Some(index)) = (
            self.gesture.as_mut(),
            self.fingers.iter().position(|f| f.id == id),
        ) else {
            return Vec::new();
        };
        let finger = &mut self.fingers[index];
        finger.at = at;
        if distance(finger.start, at) > TAP_SLOP {
            gesture.moved = true;
        }
        if index == 0 {
            gesture.point = at;
        }
        let mut out = Vec::new();
        if gesture.most_fingers == 1
            && gesture.moved
            && (gesture.exploring || now.duration_since(gesture.started) >= EXPLORE_AFTER)
        {
            gesture.exploring = true;
            out.push(ReaderTouch::Explore(at.0, at.1));
        }
        out
    }

    fn turned(&mut self) -> Vec<ReaderTouch> {
        let mut out = Vec::new();
        if let Some(gesture) = self.gesture.as_mut()
            && self.fingers.len() == 2
            && let Some(reference) = gesture.angle
        {
            let now_angle = angle(&self.fingers);
            let mut turned = now_angle - reference;
            if turned > PI {
                turned -= 2.0 * PI;
            } else if turned < -PI {
                turned += 2.0 * PI;
            }
            if turned.abs() >= ROTOR_STEP {
                // Screen y grows downwards, so a growing angle is clockwise.
                out.push(ReaderTouch::Command(if turned > 0.0 {
                    COMMAND_ROTOR_NEXT
                } else {
                    COMMAND_ROTOR_PREVIOUS
                }));
                gesture.angle = Some(now_angle);
                gesture.rotated = true;
            }
        }
        out
    }

    fn lifted(&mut self, id: i32, now: Instant) -> Vec<ReaderTouch> {
        let Some(index) = self.fingers.iter().position(|f| f.id == id) else {
            return Vec::new();
        };
        let finger = self.fingers.remove(index);
        let Some(gesture) = self.gesture.as_mut() else {
            return Vec::new();
        };
        gesture.travel.0 += finger.at.0 - finger.start.0;
        gesture.travel.1 += finger.at.1 - finger.start.1;
        gesture.lifted += 1;
        if index == 0 {
            gesture.point = finger.at;
        }
        // Fewer fingers left: the rotor follows a pair only.
        gesture.angle = None;
        if !self.fingers.is_empty() {
            return Vec::new();
        }
        let gesture = self.gesture.take().expect("checked above");
        self.finish(&gesture, now)
    }

    fn finish(&mut self, gesture: &Gesture, now: Instant) -> Vec<ReaderTouch> {
        let fingers = gesture.most_fingers;
        if gesture.rotated || gesture.exploring {
            self.taps = None;
            return Vec::new();
        }
        let lifted = gesture.lifted.max(1) as f64;
        let travel = (gesture.travel.0 / lifted, gesture.travel.1 / lifted);
        let quick = now.duration_since(gesture.started) <= SWIPE_TIME;
        if !gesture.moved {
            return self.tap(fingers, gesture.point, now);
        }
        self.taps = None;
        if !quick || distance((0.0, 0.0), travel) < SWIPE_DISTANCE {
            // A slow slide that never explored (it stopped before the
            // explore delay): read where it ended.
            return if fingers == 1 {
                vec![ReaderTouch::Explore(gesture.point.0, gesture.point.1)]
            } else {
                Vec::new()
            };
        }
        let horizontal = travel.0.abs() >= travel.1.abs();
        let commands: &[u32] = match (fingers, horizontal) {
            (1, true) if travel.0 > 0.0 => &[COMMAND_NEXT],
            (1, true) => &[COMMAND_PREVIOUS],
            (1, false) if travel.1 > 0.0 => &[COMMAND_ROTOR_DOWN],
            (1, false) => &[COMMAND_ROTOR_UP],
            // Two fingers up reads from the top, down from the item.
            (2, false) if travel.1 < 0.0 => &[COMMAND_FIRST, COMMAND_SAY_ALL],
            (2, false) => &[COMMAND_SAY_ALL],
            (3, true) if travel.0 < 0.0 => &[COMMAND_NEXT_WINDOW],
            (3, true) => &[COMMAND_PREVIOUS_WINDOW],
            _ => &[],
        };
        commands.iter().map(|&c| ReaderTouch::Command(c)).collect()
    }

    fn tap(&mut self, fingers: usize, point: (f64, f64), now: Instant) -> Vec<ReaderTouch> {
        let count = match self.taps {
            Some(taps)
                if taps.fingers == fingers
                    && now.duration_since(taps.at) <= MULTI_TAP
                    && (fingers > 1 || distance(taps.point, point) <= MULTI_TAP_DISTANCE) =>
            {
                taps.count + 1
            }
            _ => 1,
        };
        self.taps = Some(Taps {
            fingers,
            count,
            at: now,
            point,
        });
        let out = match (fingers, count) {
            (1, 1) => vec![ReaderTouch::Explore(point.0, point.1)],
            (1, 2) => vec![ReaderTouch::Command(COMMAND_ACTIVATE)],
            (2, 1) => vec![ReaderTouch::Command(COMMAND_STOP)],
            (3, 3) => vec![ReaderTouch::Command(COMMAND_CURTAIN)],
            _ => Vec::new(),
        };
        // A finished double or triple tap starts counting again.
        if matches!((fingers, count), (1, 2) | (3, 3)) {
            self.taps = None;
        }
        out
    }
}

fn distance(a: (f64, f64), b: (f64, f64)) -> f64 {
    (a.0 - b.0).hypot(a.1 - b.1)
}

fn angle(fingers: &[Finger]) -> f64 {
    let (a, b) = (fingers[0].at, fingers[1].at);
    (b.1 - a.1).atan2(b.0 - a.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Hand {
        gestures: ReaderGestures,
        now: Instant,
    }

    impl Hand {
        fn new() -> Self {
            Self {
                gestures: ReaderGestures::default(),
                now: Instant::now(),
            }
        }

        fn after(&mut self, ms: u64) -> &mut Self {
            self.now += Duration::from_millis(ms);
            self
        }

        fn send(&mut self, event: InputEvent) -> Vec<ReaderTouch> {
            self.gestures.handle(&event, self.now, 1.0)
        }

        fn down(&mut self, id: i32, x: f64, y: f64) -> Vec<ReaderTouch> {
            self.send(InputEvent::TouchDown { id, x, y })
        }

        fn to(&mut self, id: i32, x: f64, y: f64) -> Vec<ReaderTouch> {
            self.send(InputEvent::TouchMotion { id, x, y })
        }

        fn up(&mut self, id: i32) -> Vec<ReaderTouch> {
            self.send(InputEvent::TouchUp { id })
        }

        fn tap(&mut self, fingers: i32) -> Vec<ReaderTouch> {
            for id in 0..fingers {
                self.down(id, 100.0 + f64::from(id) * 60.0, 100.0);
            }
            self.after(60);
            let mut out = Vec::new();
            for id in 0..fingers {
                out.extend(self.up(id));
            }
            out
        }

        fn swipe(&mut self, fingers: i32, dx: f64, dy: f64) -> Vec<ReaderTouch> {
            for id in 0..fingers {
                self.down(id, 200.0 + f64::from(id) * 60.0, 200.0);
            }
            self.after(50);
            let mut out = Vec::new();
            for id in 0..fingers {
                out.extend(self.to(id, 200.0 + f64::from(id) * 60.0 + dx, 200.0 + dy));
            }
            out.extend(self.send(InputEvent::TouchFrame));
            self.after(50);
            for id in 0..fingers {
                out.extend(self.up(id));
            }
            out
        }
    }

    use ReaderTouch::{Command, Explore};

    #[test]
    fn a_tap_reads_and_a_double_tap_activates() {
        let mut hand = Hand::new();
        assert_eq!(hand.tap(1), [Explore(100.0, 100.0)]);
        hand.after(150);
        assert_eq!(hand.tap(1), [Command(COMMAND_ACTIVATE)]);
        hand.after(150);
        assert_eq!(
            hand.tap(1),
            [Explore(100.0, 100.0)],
            "counting starts again"
        );
        hand.after(900);
        assert_eq!(
            hand.tap(1),
            [Explore(100.0, 100.0)],
            "too late for a double tap"
        );
    }

    #[test]
    fn dragging_explores_as_it_goes() {
        let mut hand = Hand::new();
        hand.down(0, 10.0, 10.0);
        hand.after(200);
        assert_eq!(hand.to(0, 60.0, 10.0), [Explore(60.0, 10.0)]);
        assert_eq!(hand.to(0, 62.0, 10.0), [Explore(62.0, 10.0)]);
        assert!(
            hand.up(0).is_empty(),
            "lifting leaves the cursor where it is"
        );
    }

    #[test]
    fn swipes_move_and_turn_through_the_rotor() {
        let mut hand = Hand::new();
        assert_eq!(hand.swipe(1, 80.0, 0.0), [Command(COMMAND_NEXT)]);
        assert_eq!(hand.swipe(1, -80.0, 5.0), [Command(COMMAND_PREVIOUS)]);
        assert_eq!(hand.swipe(1, 0.0, 80.0), [Command(COMMAND_ROTOR_DOWN)]);
        assert_eq!(hand.swipe(1, 3.0, -80.0), [Command(COMMAND_ROTOR_UP)]);
        assert_eq!(
            hand.swipe(2, 0.0, -80.0),
            [Command(COMMAND_FIRST), Command(COMMAND_SAY_ALL)]
        );
        assert_eq!(hand.swipe(2, 0.0, 80.0), [Command(COMMAND_SAY_ALL)]);
        assert_eq!(hand.swipe(3, -80.0, 0.0), [Command(COMMAND_NEXT_WINDOW)]);
        assert_eq!(hand.swipe(3, 80.0, 0.0), [Command(COMMAND_PREVIOUS_WINDOW)]);

        // Two fingers turned clockwise a quarter turn: three rotor steps.
        hand.down(0, 100.0, 100.0);
        hand.down(1, 200.0, 100.0);
        let mut turned = Vec::new();
        for step in 1..=9 {
            let a = f64::from(step) * PI / 18.0;
            turned.extend(hand.to(1, 100.0 + 100.0 * a.cos(), 100.0 + 100.0 * a.sin()));
            turned.extend(hand.send(InputEvent::TouchFrame));
        }
        assert_eq!(turned, [Command(COMMAND_ROTOR_NEXT); 3]);
        assert!(hand.up(1).is_empty() && hand.up(0).is_empty());
        assert!(!hand.gestures.active());
    }

    #[test]
    fn multi_finger_taps_stop_speech_and_draw_the_curtain() {
        let mut hand = Hand::new();
        assert_eq!(hand.tap(2), [Command(COMMAND_STOP)]);
        hand.after(500);
        assert!(hand.tap(3).is_empty());
        hand.after(100);
        assert!(hand.tap(3).is_empty());
        hand.after(100);
        assert_eq!(hand.tap(3), [Command(COMMAND_CURTAIN)]);
        hand.send(InputEvent::TouchDown {
            id: 4,
            x: 0.0,
            y: 0.0,
        });
        assert!(hand.gestures.active());
        hand.send(InputEvent::TouchCancel);
        assert!(!hand.gestures.active());
    }
}
