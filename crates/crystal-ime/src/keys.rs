//! Keys from the keyboard grab: their symbols (the grab's keymap), the
//! order they reach the app in, and repeat for keys the input method keeps.
//!
//! The engine answers keys asynchronously, but the app must see the keys
//! it gets back in the order they were typed: [`KeyQueue`] holds each key
//! until it and every key before it are decided. A key the engine does not
//! answer in time goes to the app.

use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

/// How long a key waits for the engine before it goes to the app.
pub const ANSWER_TIMEOUT: Duration = Duration::from_millis(300);
/// Fastest key repeat rate honoured (keys per second); guards against a
/// zero-duration repeat timer if a compositor sends an extreme `repeat_info`.
pub const MAX_REPEAT_RATE: i32 = 250;

/// The grab's keymap and modifier state.
#[derive(Default)]
pub struct Keyboard {
    state: Option<crystal_sys::xkb::State>,
    /// depressed, latched, locked, group.
    modifiers: [u32; 4],
    /// Keys per second and delay in ms (`repeat_info`).
    pub repeat: (i32, i32),
}

impl Keyboard {
    pub fn set_keymap(&mut self, text: &str) {
        self.state = crystal_sys::xkb::Keymap::from_string(text)
            .and_then(|keymap| keymap.new_state())
            .ok();
        let [depressed, latched, locked, group] = self.modifiers;
        self.set_modifiers([depressed, latched, locked, group]);
    }

    pub fn set_modifiers(&mut self, modifiers: [u32; 4]) {
        self.modifiers = modifiers;
        if let Some(state) = self.state.as_mut() {
            let [depressed, latched, locked, group] = modifiers;
            state.update_mask(depressed, latched, locked, 0, 0, group);
        }
    }

    /// The keysym `key` (evdev) produces now; 0 without a keymap.
    pub fn keysym(&self, key: u32) -> u32 {
        self.state.as_ref().map_or(0, |state| state.key_sym(key))
    }

    /// The text `key` types now.
    pub fn text(&self, key: u32) -> Option<String> {
        self.state
            .as_ref()
            .and_then(|state| state.key_utf8(key))
            .filter(|text| !text.chars().any(char::is_control))
    }

    /// The X core modifier mask engines take (Shift, Lock, Control,
    /// Mod1-Mod5 are the keymap's first eight modifiers).
    pub fn x_state(&self) -> u32 {
        (self.modifiers[0] | self.modifiers[1] | self.modifiers[2]) & 0xff
    }

    /// Control, Alt, or Super is held: the key is a shortcut, not text.
    pub fn shortcut_held(&self) -> bool {
        // Control (4), Mod1/Alt (8), Mod4/Super (64).
        (self.modifiers[0] | self.modifiers[1]) & (4 | 8 | 64) != 0
    }

    /// The evdev key that produces `keysym` with the current modifiers.
    pub fn key_for(&self, keysym: u32) -> Option<u32> {
        let state = self.state.as_ref()?;
        (1..256).find(|&key| state.key_sym(key) == keysym)
    }
}

/// Whether `keysym` is a modifier (they never repeat).
pub fn is_modifier(keysym: u32) -> bool {
    (0xffe1..=0xffee).contains(&keysym) || (0xfe01..=0xfe0f).contains(&keysym)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fate {
    /// Waiting for the engine's answer to this serial.
    Waiting(u32, Instant),
    /// Goes to the app.
    Forward,
    /// The input method keeps it.
    Keep,
    /// A release: goes to the app if its press did.
    Follow,
}

#[derive(Clone, Copy, Debug)]
struct Queued {
    key: u32,
    pressed: bool,
    fate: Fate,
}

/// What became of a key, in typing order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decided {
    /// Send it to the app.
    Forward { key: u32, pressed: bool },
    /// The engine kept this press: it may repeat.
    Kept { key: u32 },
}

#[derive(Default)]
pub struct KeyQueue {
    keys: VecDeque<Queued>,
    /// Presses the app got, so their releases follow.
    forwarded: HashSet<u32>,
}

impl KeyQueue {
    /// A press waiting for the engine's answer to `serial`.
    pub fn press_waiting(&mut self, key: u32, serial: u32, now: Instant) {
        self.push(key, true, Fate::Waiting(serial, now + ANSWER_TIMEOUT));
    }

    /// A press decided already to go to the app.
    pub fn press_forward(&mut self, key: u32) {
        self.push(key, true, Fate::Forward);
    }

    /// A release: it goes where its press went.
    pub fn release(&mut self, key: u32) {
        self.push(key, false, Fate::Follow);
    }

    fn push(&mut self, key: u32, pressed: bool, fate: Fate) {
        // Bounded: a stuck engine cannot grow it (the oldest is decided
        // as forwarded).
        if self.keys.len() >= 256
            && let Some(front) = self.keys.front_mut()
            && matches!(front.fate, Fate::Waiting(..))
        {
            front.fate = Fate::Forward;
        }
        self.keys.push_back(Queued { key, pressed, fate });
    }

    /// The engine answered `serial`.
    pub fn answer(&mut self, serial: u32, handled: bool) {
        for queued in &mut self.keys {
            if matches!(queued.fate, Fate::Waiting(s, _) if s == serial) {
                queued.fate = if handled { Fate::Keep } else { Fate::Forward };
            }
        }
    }

    /// Keys whose answer is overdue go to the app.
    pub fn expire(&mut self, now: Instant) {
        for queued in &mut self.keys {
            if matches!(queued.fate, Fate::Waiting(_, at) if at <= now) {
                queued.fate = Fate::Forward;
            }
        }
    }

    /// Every key waiting goes to the app (the engine went away).
    pub fn forward_all(&mut self) {
        for queued in &mut self.keys {
            if matches!(queued.fate, Fate::Waiting(..)) {
                queued.fate = Fate::Forward;
            }
        }
    }

    /// When the first waiting key times out.
    pub fn deadline(&self) -> Option<Instant> {
        self.keys.iter().find_map(|queued| match queued.fate {
            Fate::Waiting(_, at) => Some(at),
            _ => None,
        })
    }

    /// Takes the decided keys at the front, in order.
    pub fn take_decided(&mut self) -> Vec<Decided> {
        let mut decided = Vec::new();
        while let Some(front) = self.keys.front() {
            let (key, pressed) = (front.key, front.pressed);
            match front.fate {
                Fate::Waiting(..) => break,
                Fate::Forward => {
                    if pressed {
                        self.forwarded.insert(key);
                    }
                    decided.push(Decided::Forward { key, pressed });
                }
                Fate::Keep => decided.push(Decided::Kept { key }),
                Fate::Follow => {
                    if self.forwarded.remove(&key) {
                        decided.push(Decided::Forward { key, pressed });
                    }
                }
            }
            self.keys.pop_front();
        }
        decided
    }

    /// Releases for every press the app still holds (the grab ends).
    pub fn release_forwarded(&mut self) -> Vec<u32> {
        self.keys.clear();
        self.forwarded.drain().collect()
    }
}

/// Key repeat for keys the input method keeps (the app repeats the ones it
/// gets itself).
#[derive(Default)]
pub struct Repeat {
    held: Option<(u32, Instant)>,
}

impl Repeat {
    /// `key` is held and kept: repeat it after the delay.
    pub fn start(&mut self, key: u32, keyboard: &Keyboard, now: Instant) {
        let (rate, delay) = keyboard.repeat;
        self.held = (rate > 0).then(|| {
            (
                key,
                now + Duration::from_millis(u64::try_from(delay.max(0)).unwrap_or(0)),
            )
        });
    }

    pub fn stop(&mut self, key: Option<u32>) {
        if key.is_none() || self.held.map(|(held, _)| held) == key {
            self.held = None;
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.held.map(|(_, at)| at)
    }

    /// The key to repeat now, if its time came.
    pub fn due(&mut self, keyboard: &Keyboard, now: Instant) -> Option<u32> {
        let (key, at) = self.held?;
        if now < at {
            return None;
        }
        let rate = keyboard.repeat.0.clamp(1, MAX_REPEAT_RATE) as u64;
        self.held = Some((key, now + Duration::from_micros(1_000_000 / rate)));
        Some(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_reach_the_app_in_typing_order() {
        let now = Instant::now();
        let mut queue = KeyQueue::default();
        queue.press_waiting(30, 1, now);
        queue.release(30);
        queue.press_waiting(31, 2, now);
        queue.release(31);
        // The second answer comes first: nothing moves past the first.
        queue.answer(2, false);
        assert!(queue.take_decided().is_empty());
        queue.answer(1, true);
        assert_eq!(
            queue.take_decided(),
            [
                Decided::Kept { key: 30 },
                Decided::Forward {
                    key: 31,
                    pressed: true
                },
                Decided::Forward {
                    key: 31,
                    pressed: false
                },
            ]
        );
    }

    #[test]
    fn late_answers_forward_the_key() {
        let now = Instant::now();
        let mut queue = KeyQueue::default();
        queue.press_waiting(30, 1, now);
        assert_eq!(queue.deadline(), Some(now + ANSWER_TIMEOUT));
        queue.expire(now + ANSWER_TIMEOUT);
        assert_eq!(
            queue.take_decided(),
            [Decided::Forward {
                key: 30,
                pressed: true
            }]
        );
        // The answer that comes after changes nothing.
        queue.answer(1, true);
        queue.release(30);
        assert_eq!(
            queue.take_decided(),
            [Decided::Forward {
                key: 30,
                pressed: false
            }]
        );
        assert!(queue.release_forwarded().is_empty());

        queue.press_forward(42);
        queue.take_decided();
        assert_eq!(queue.release_forwarded(), [42]);
    }

    #[test]
    fn repeat_waits_the_delay_then_follows_the_rate() {
        let keyboard = Keyboard {
            repeat: (25, 600),
            ..Keyboard::default()
        };
        let now = Instant::now();
        let mut repeat = Repeat::default();
        repeat.start(14, &keyboard, now);
        assert_eq!(repeat.due(&keyboard, now), None);
        let first = now + Duration::from_millis(600);
        assert_eq!(repeat.due(&keyboard, first), Some(14));
        assert_eq!(repeat.deadline(), Some(first + Duration::from_millis(40)));
        repeat.stop(Some(15));
        assert!(repeat.deadline().is_some());
        repeat.stop(Some(14));
        assert_eq!(repeat.deadline(), None);
        let off = Keyboard {
            repeat: (0, 600),
            ..Keyboard::default()
        };
        repeat.start(14, &off, now);
        assert_eq!(repeat.deadline(), None);
    }

    #[test]
    fn repeat_clamps_extreme_rates_to_positive_interval() {
        let extreme = Keyboard {
            repeat: (i32::MAX, 0),
            ..Keyboard::default()
        };
        let now = Instant::now();
        let mut repeat = Repeat::default();
        repeat.start(14, &extreme, now);
        assert_eq!(repeat.due(&extreme, now), Some(14));
        assert_eq!(
            repeat.deadline(),
            Some(now + Duration::from_micros(1_000_000 / MAX_REPEAT_RATE as u64)),
            "extreme repeat_info rate must clamp to MAX_REPEAT_RATE"
        );
    }
}
