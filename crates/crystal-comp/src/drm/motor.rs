//! Motor aids (Refract › Accessibility): sticky, slow, and bounce keys,
//! mouse keys, and dwell click.
//!
//! A filter between the input devices and XKB. Keys run through slow keys,
//! bounce keys, mouse keys, then sticky keys. A sticky modifier is a key
//! whose release is held back, so clients, Crystal's shortcuts, and the lock
//! screen need no knowledge of it. Deadlines exist only while a key is held
//! or the pointer has just moved; an idle desktop has none.

use crate::desktop::MotorSettings;
use crystal_sys::input::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

/// Left and right Ctrl, Shift, and Alt, then Super.
const MODIFIERS: [u16; 8] = [29, 97, 42, 54, 56, 100, 125, 126];
/// Right Alt (which can act as Super) and Super: a second tap releases
/// them instead of locking, so Start stays reachable.
const UNLOCKABLE: [u16; 3] = [100, 125, 126];

/// How often a held mouse key moves the pointer.
const MOVE_INTERVAL: Duration = Duration::from_millis(16);
/// A mouse key press nudges once, then moves after this delay.
const MOVE_DELAY: Duration = Duration::from_millis(200);
/// Pixels of the first nudge.
const MOVE_NUDGE: f64 = 2.0;
/// Pointer speed (pixels a second) at the start and end of `MOVE_RAMP`.
const MOVE_SPEED: (f64, f64) = (80.0, 1000.0);
const MOVE_RAMP: Duration = Duration::from_millis(1500);

/// What the filter lets through.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Output {
    Key(u16, bool),
    Button(u32, bool),
    Motion(f64, f64),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Latch {
    #[default]
    Off,
    /// Until the next key or click.
    Once,
    /// Until pressed again.
    Locked,
}

#[derive(Clone, Copy, Debug, Default)]
struct Modifier {
    /// Held by the user.
    held: bool,
    /// Another key or button was pressed while it was held: a chord, which
    /// does not latch.
    chord: bool,
    latch: Latch,
}

#[derive(Default)]
struct MouseKeys {
    /// Number-pad keys whose press was taken, so their release is too.
    taken: BTreeSet<u16>,
    /// Direction keys held.
    held: BTreeSet<u16>,
    started: Option<Instant>,
    next: Option<Instant>,
    last: Option<Instant>,
    /// The button `5` clicks.
    button: Option<u32>,
    /// The button `0` holds for a drag.
    dragging: Option<u32>,
}

#[derive(Default)]
struct Dwell {
    anchor: Option<(f64, f64)>,
    deadline: Option<Instant>,
}

#[derive(Default)]
pub struct Motor {
    settings: MotorSettings,
    modifiers: [Modifier; MODIFIERS.len()],
    /// A key was pressed with a modifier latched: its release ends the latch.
    latch_used: bool,
    /// Slow keys pressed but not yet accepted.
    pending: Vec<(u16, Instant)>,
    last_release: Option<(u16, Instant)>,
    /// Presses bounce keys rejected; their releases are dropped too.
    bounced: BTreeSet<u16>,
    mouse: MouseKeys,
    buttons: BTreeSet<u32>,
    dwell: Dwell,
}

impl Motor {
    /// Applies `settings`. Changed settings restart the filter, so nothing
    /// stays latched, dragging, or pending.
    pub fn configure(&mut self, settings: MotorSettings) -> Vec<Output> {
        if self.settings == settings {
            return Vec::new();
        }
        let out = self.reset();
        self.settings = settings;
        out
    }

    /// Forgets all held state and returns the releases that ends.
    pub fn reset(&mut self) -> Vec<Output> {
        let mut out = Vec::new();
        for (key, modifier) in MODIFIERS.iter().zip(&self.modifiers) {
            if modifier.latch != Latch::Off && !modifier.held {
                out.push(Output::Key(*key, false));
            }
        }
        out.extend(
            self.mouse
                .dragging
                .map(|button| Output::Button(button, false)),
        );
        *self = Self {
            settings: self.settings,
            ..Self::default()
        };
        out
    }

    /// One key transition from a device. A press repeated without a release
    /// (held media keys) passes unless the key is pending or rejected.
    pub fn key(&mut self, key: u16, pressed: bool, num_lock: bool, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        if let Some(delay) = self.settings.slow_keys {
            let pending = self.pending.iter().position(|&(held, _)| held == key);
            match (pressed, pending) {
                (true, Some(_)) => return out,
                (true, None) => {
                    self.pending.push((key, now + delay));
                    return out;
                }
                (false, Some(index)) => {
                    self.pending.remove(index);
                    return out;
                }
                (false, None) => {}
            }
        }
        self.accept(key, pressed, num_lock, now, &mut out);
        out
    }

    /// A key that passed slow keys.
    fn accept(
        &mut self,
        key: u16,
        pressed: bool,
        num_lock: bool,
        now: Instant,
        out: &mut Vec<Output>,
    ) {
        if let Some(delay) = self.settings.bounce_keys {
            if pressed {
                if self.bounced.contains(&key) {
                    return;
                }
                if self.last_release.is_some_and(|(last, at)| {
                    last == key && now.saturating_duration_since(at) < delay
                }) {
                    self.bounced.insert(key);
                    return;
                }
            } else {
                self.last_release = Some((key, now));
                if self.bounced.remove(&key) {
                    return;
                }
            }
        }
        if self.mouse_key(key, pressed, num_lock, now, out) {
            return;
        }
        if self.settings.sticky_keys {
            self.sticky_key(key, pressed, out);
        } else {
            out.push(Output::Key(key, pressed));
        }
    }

    fn sticky_key(&mut self, key: u16, pressed: bool, out: &mut Vec<Output>) {
        let Some(index) = MODIFIERS.iter().position(|&modifier| modifier == key) else {
            if pressed {
                if self.latch_used {
                    self.release_latched(out);
                }
                self.mark_chord();
                self.latch_used = self.latched();
            }
            out.push(Output::Key(key, pressed));
            if !pressed && self.latch_used {
                self.release_latched(out);
            }
            return;
        };
        let modifier = &mut self.modifiers[index];
        if pressed {
            let down = modifier.held || modifier.latch != Latch::Off;
            modifier.held = true;
            modifier.chord = false;
            if !down {
                out.push(Output::Key(key, true));
            }
            return;
        }
        // Pressed before sticky keys were turned on: an ordinary release.
        if !std::mem::take(&mut modifier.held) {
            if modifier.latch == Latch::Off {
                out.push(Output::Key(key, false));
            }
            return;
        }
        modifier.latch = match (modifier.latch, modifier.chord) {
            (Latch::Locked, true) => Latch::Locked,
            (Latch::Off, false) => Latch::Once,
            (Latch::Once, false) if !UNLOCKABLE.contains(&key) => Latch::Locked,
            _ => Latch::Off,
        };
        if modifier.latch == Latch::Off {
            out.push(Output::Key(key, false));
        }
        if !self.latched() {
            self.latch_used = false;
        }
    }

    fn latched(&self) -> bool {
        self.modifiers
            .iter()
            .any(|modifier| modifier.latch == Latch::Once)
    }

    fn mark_chord(&mut self) {
        for modifier in &mut self.modifiers {
            modifier.chord |= modifier.held;
        }
    }

    fn release_latched(&mut self, out: &mut Vec<Output>) {
        self.latch_used = false;
        for (key, modifier) in MODIFIERS.iter().zip(&mut self.modifiers) {
            if modifier.latch == Latch::Once {
                modifier.latch = Latch::Off;
                if !modifier.held {
                    out.push(Output::Key(*key, false));
                }
            }
        }
    }

    /// One pointer button transition, from a device or from this filter. A
    /// click ends a latch as a key does.
    pub fn button(&mut self, button: u32, pressed: bool) -> Vec<Output> {
        let mut out = vec![Output::Button(button, pressed)];
        if pressed {
            self.buttons.insert(button);
            self.mark_chord();
        } else {
            self.buttons.remove(&button);
            if self.buttons.is_empty() {
                self.release_latched(&mut out);
            }
        }
        // A real click is never also a dwell click.
        self.dwell = Dwell::default();
        out
    }

    /// The pointer moved to `position`, in output pixels. Moves within
    /// `radius` of where it came to rest (a tremor) do not count.
    pub fn moved(&mut self, position: (f64, f64), radius: f64, now: Instant) {
        let Some(delay) = self.settings.dwell_click else {
            return;
        };
        if !self.buttons.is_empty() {
            return;
        }
        match self.dwell.anchor {
            Some((x, y)) if (position.0 - x).hypot(position.1 - y) <= radius => {}
            // The first motion after a click only sets where it rests.
            None => self.dwell.anchor = Some(position),
            Some(_) => {
                self.dwell = Dwell {
                    anchor: Some(position),
                    deadline: Some(now + delay),
                }
            }
        }
    }

    /// Scrolling rests the pointer on purpose.
    pub fn cancel_dwell(&mut self) {
        self.dwell.deadline = None;
    }

    /// Takes a number-pad key while mouse keys are on and Num Lock is off.
    fn mouse_key(
        &mut self,
        key: u16,
        pressed: bool,
        num_lock: bool,
        now: Instant,
        out: &mut Vec<Output>,
    ) -> bool {
        if !pressed {
            if !self.mouse.taken.remove(&key) {
                return false;
            }
            if self.mouse.held.remove(&key) && self.mouse.held.is_empty() {
                self.mouse.started = None;
                self.mouse.next = None;
            }
            return true;
        }
        if !self.settings.mouse_keys || num_lock {
            return false;
        }
        let direction = direction(key);
        if direction.is_none() && !matches!(key, 55 | 74 | 76 | 78 | 82 | 83 | 98) {
            return false;
        }
        if !self.mouse.taken.insert(key) {
            return true;
        }
        if let Some((x, y)) = direction {
            if self.mouse.held.is_empty() {
                self.mouse.started = Some(now);
                self.mouse.next = Some(now + MOVE_DELAY);
                self.mouse.last = None;
            }
            self.mouse.held.insert(key);
            out.push(Output::Motion(x * MOVE_NUDGE, y * MOVE_NUDGE));
            return true;
        }
        let button = self.mouse.button.unwrap_or(u32::from(BTN_LEFT));
        let click = |out: &mut Vec<Output>| {
            out.extend([Output::Button(button, true), Output::Button(button, false)]);
        };
        match key {
            98 => self.mouse.button = Some(u32::from(BTN_LEFT)),
            55 => self.mouse.button = Some(u32::from(BTN_MIDDLE)),
            74 => self.mouse.button = Some(u32::from(BTN_RIGHT)),
            // 0 holds the button for a drag; `.`, 5, or + lets it go.
            82 => {
                if self.mouse.dragging.is_none() {
                    self.mouse.dragging = Some(button);
                    out.push(Output::Button(button, true));
                }
            }
            _ => {
                if let Some(dragged) = self.mouse.dragging.take() {
                    out.push(Output::Button(dragged, false));
                } else if key == 76 {
                    click(out);
                } else if key == 78 {
                    click(out);
                    click(out);
                }
            }
        }
        true
    }

    /// When [`Self::tick`] has work.
    pub fn deadline(&self) -> Option<Instant> {
        self.pending
            .iter()
            .map(|&(_, at)| at)
            .chain(self.mouse.next)
            .chain(self.dwell.deadline)
            .min()
    }

    /// Runs the deadlines that have passed.
    pub fn tick(&mut self, num_lock: bool, now: Instant) -> Vec<Output> {
        let mut out = Vec::new();
        let mut index = 0;
        while index < self.pending.len() {
            if self.pending[index].1 <= now {
                let (key, _) = self.pending.remove(index);
                self.accept(key, true, num_lock, now, &mut out);
            } else {
                index += 1;
            }
        }
        if self.mouse.next.is_some_and(|at| at <= now) {
            let elapsed = self.mouse.last.map_or(MOVE_INTERVAL, |last| {
                // A late tick must not make the pointer jump.
                now.saturating_duration_since(last).min(MOVE_INTERVAL * 3)
            });
            self.mouse.last = Some(now);
            self.mouse.next = Some(now + MOVE_INTERVAL);
            let held = self.mouse.started.map_or(Duration::ZERO, |started| {
                now.saturating_duration_since(started)
                    .saturating_sub(MOVE_DELAY)
            });
            let ramp = (held.as_secs_f64() / MOVE_RAMP.as_secs_f64()).min(1.0);
            let speed = MOVE_SPEED.0 + (MOVE_SPEED.1 - MOVE_SPEED.0) * ramp * ramp;
            let (x, y) = self
                .mouse
                .held
                .iter()
                .filter_map(|&key| direction(key))
                .fold((0.0, 0.0), |sum, (x, y)| (sum.0 + x, sum.1 + y));
            let length = x.hypot(y);
            if length > 0.0 {
                let distance = speed * elapsed.as_secs_f64() / length;
                out.push(Output::Motion(x * distance, y * distance));
            }
        }
        if self.dwell.deadline.is_some_and(|at| at <= now) {
            self.dwell.deadline = None;
            let button = u32::from(BTN_LEFT);
            out.extend([Output::Button(button, true), Output::Button(button, false)]);
        }
        out
    }
}

/// The direction a number-pad key moves the pointer.
fn direction(key: u16) -> Option<(f64, f64)> {
    Some(match key {
        71 => (-1.0, -1.0),
        72 => (0.0, -1.0),
        73 => (1.0, -1.0),
        75 => (-1.0, 0.0),
        77 => (1.0, 0.0),
        79 => (-1.0, 1.0),
        80 => (0.0, 1.0),
        81 => (1.0, 1.0),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHIFT: u16 = 42;
    const SUPER: u16 = 125;
    const A: u16 = 30;
    const B: u16 = 48;
    const LEFT: u32 = BTN_LEFT as u32;

    fn motor(settings: MotorSettings) -> Motor {
        let mut motor = Motor::default();
        assert!(motor.configure(settings).is_empty());
        motor
    }

    fn sticky() -> Motor {
        motor(MotorSettings {
            sticky_keys: true,
            ..MotorSettings::default()
        })
    }

    fn feed(motor: &mut Motor, keys: &[(u16, bool)]) -> Vec<(u16, bool)> {
        let now = Instant::now();
        keys.iter()
            .flat_map(|&(key, pressed)| motor.key(key, pressed, false, now))
            .map(|output| match output {
                Output::Key(key, pressed) => (key, pressed),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    const fn ms(value: u64) -> Duration {
        Duration::from_millis(value)
    }

    #[test]
    fn everything_passes_when_off() {
        let mut motor = motor(MotorSettings::default());
        let keys = [(SHIFT, true), (SHIFT, false), (72, true), (72, false)];
        assert_eq!(feed(&mut motor, &keys), keys);
        motor.moved((0.0, 0.0), 10.0, Instant::now());
        motor.moved((90.0, 0.0), 10.0, Instant::now());
        assert_eq!(motor.deadline(), None);
    }

    #[test]
    fn a_tapped_modifier_holds_until_the_next_key() {
        let mut motor = sticky();
        assert_eq!(
            feed(&mut motor, &[(SHIFT, true), (SHIFT, false)]),
            [(SHIFT, true)]
        );
        assert_eq!(
            feed(&mut motor, &[(A, true), (A, false), (A, true), (A, false)]),
            [(A, true), (A, false), (SHIFT, false), (A, true), (A, false)]
        );
        // Overlapping typing: only the first key takes the latch.
        feed(&mut motor, &[(SHIFT, true), (SHIFT, false)]);
        assert_eq!(
            feed(&mut motor, &[(A, true), (B, true), (A, false)]),
            [(A, true), (SHIFT, false), (B, true), (A, false)]
        );
    }

    #[test]
    fn a_second_tap_locks_and_a_third_releases() {
        let mut motor = sticky();
        let tap = [(SHIFT, true), (SHIFT, false)];
        feed(&mut motor, &tap);
        assert_eq!(feed(&mut motor, &tap), []);
        let keys = [(A, true), (A, false), (B, true), (B, false)];
        assert_eq!(feed(&mut motor, &keys), keys);
        assert_eq!(feed(&mut motor, &tap), [(SHIFT, false)]);
        // Super releases on the second tap, which opens Start.
        let tap = [(SUPER, true), (SUPER, false)];
        assert_eq!(feed(&mut motor, &tap), [(SUPER, true)]);
        assert_eq!(feed(&mut motor, &tap), [(SUPER, false)]);
    }

    #[test]
    fn chords_do_not_latch_and_clicks_end_a_latch() {
        let mut motor = sticky();
        let keys = [(SHIFT, true), (A, true), (A, false), (SHIFT, false)];
        assert_eq!(feed(&mut motor, &keys), keys);
        feed(&mut motor, &[(SHIFT, true), (SHIFT, false)]);
        assert_eq!(motor.button(LEFT, true), [Output::Button(LEFT, true)]);
        assert_eq!(
            motor.button(LEFT, false),
            [Output::Button(LEFT, false), Output::Key(SHIFT, false)]
        );
        // Turning sticky keys off leaves nothing held.
        feed(&mut motor, &[(SHIFT, true), (SHIFT, false)]);
        assert_eq!(
            motor.configure(MotorSettings::default()),
            [Output::Key(SHIFT, false)]
        );
    }

    #[test]
    fn a_modifier_held_while_sticky_keys_turn_on_is_released() {
        let mut motor = sticky();
        assert_eq!(feed(&mut motor, &[(SHIFT, false)]), [(SHIFT, false)]);
    }

    #[test]
    fn slow_keys_accept_only_held_keys() {
        let mut motor = motor(MotorSettings {
            slow_keys: Some(ms(500)),
            ..MotorSettings::default()
        });
        let now = Instant::now();
        assert!(motor.key(A, true, false, now).is_empty());
        assert_eq!(motor.deadline(), Some(now + ms(500)));
        assert!(motor.key(A, false, false, now + ms(100)).is_empty());
        assert_eq!(motor.deadline(), None);
        assert!(motor.key(B, true, false, now).is_empty());
        assert!(motor.tick(false, now + ms(499)).is_empty());
        assert_eq!(motor.tick(false, now + ms(500)), [Output::Key(B, true)]);
        assert_eq!(motor.deadline(), None);
        assert_eq!(
            motor.key(B, false, false, now + ms(600)),
            [Output::Key(B, false)]
        );
    }

    #[test]
    fn bounce_keys_drop_fast_repeats_of_one_key() {
        let mut motor = motor(MotorSettings {
            bounce_keys: Some(ms(500)),
            ..MotorSettings::default()
        });
        let now = Instant::now();
        assert_eq!(motor.key(A, true, false, now).len(), 1);
        assert_eq!(motor.key(A, false, false, now).len(), 1);
        assert!(motor.key(A, true, false, now + ms(100)).is_empty());
        assert!(motor.key(A, false, false, now + ms(120)).is_empty());
        assert_eq!(motor.key(B, true, false, now + ms(130)).len(), 1);
        assert_eq!(motor.key(A, true, false, now + ms(700)).len(), 1);
    }

    #[test]
    fn mouse_keys_move_click_and_drag() {
        let mut motor = motor(MotorSettings {
            mouse_keys: true,
            ..MotorSettings::default()
        });
        let now = Instant::now();
        // Num Lock on types digits.
        assert_eq!(motor.key(77, true, true, now), [Output::Key(77, true)]);
        assert_eq!(motor.key(77, false, true, now), [Output::Key(77, false)]);
        assert_eq!(
            motor.key(77, true, false, now),
            [Output::Motion(MOVE_NUDGE, 0.0)]
        );
        assert_eq!(motor.deadline(), Some(now + MOVE_DELAY));
        let step = |motor: &mut Motor, at| match motor.tick(false, at)[..] {
            [Output::Motion(x, 0.0)] => x,
            ref other => panic!("{other:?}"),
        };
        let slow = step(&mut motor, now + MOVE_DELAY);
        assert!(slow > 0.0);
        assert!(step(&mut motor, now + ms(3000)) > slow);
        // The release is taken even if Num Lock was turned on meanwhile.
        assert!(motor.key(77, false, true, now).is_empty());
        assert_eq!(motor.deadline(), None);

        assert_eq!(
            motor.key(76, true, false, now),
            [Output::Button(LEFT, true), Output::Button(LEFT, false)]
        );
        motor.key(76, false, false, now);
        motor.key(74, true, false, now);
        motor.key(74, false, false, now);
        let right = u32::from(BTN_RIGHT);
        assert_eq!(
            motor.key(82, true, false, now),
            [Output::Button(right, true)]
        );
        motor.key(82, false, false, now);
        assert_eq!(
            motor.key(83, true, false, now),
            [Output::Button(right, false)]
        );
        motor.key(83, false, false, now);
        motor.key(82, true, false, now);
        assert_eq!(motor.reset(), [Output::Button(right, false)]);
    }

    #[test]
    fn dwell_clicks_once_where_the_pointer_rests() {
        let mut motor = motor(MotorSettings {
            dwell_click: Some(ms(1000)),
            ..MotorSettings::default()
        });
        let now = Instant::now();
        motor.moved((0.0, 0.0), 10.0, now);
        assert_eq!(motor.deadline(), None);
        motor.moved((50.0, 0.0), 10.0, now);
        // A tremor neither restarts nor cancels the dwell.
        motor.moved((54.0, 3.0), 10.0, now + ms(900));
        assert_eq!(motor.deadline(), Some(now + ms(1000)));
        assert_eq!(
            motor.tick(false, now + ms(1000)),
            [Output::Button(LEFT, true), Output::Button(LEFT, false)]
        );
        motor.moved((52.0, 0.0), 10.0, now + ms(1100));
        assert_eq!(motor.deadline(), None);
        // A real click cancels it, and dragging never dwells.
        motor.moved((200.0, 0.0), 10.0, now + ms(1200));
        motor.button(LEFT, true);
        motor.moved((400.0, 0.0), 10.0, now + ms(1300));
        assert_eq!(motor.deadline(), None);
    }
}
