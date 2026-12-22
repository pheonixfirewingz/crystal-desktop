//! evdev keyboards, mice, and touchpads translated into Crystal input.
//!
//! Touchpads are first-class (Crystal is laptop-first): relative motion with
//! acceleration, clickpad bottom-left / bottom-right physical button areas,
//! multi-touch slot tracking so a resting thumb on a button does not interfere
//! with pointing or dragging, click-roll jitter suppression, disable-while-
//! typing, and opt-in gestures (two-finger scrolling, tap-to-click,
//! clickfinger — all off by default).

use crate::desktop::{InputEvent, ScrollSource};
use crystal_sys::input::{
    ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_SLOT, ABS_MT_TRACKING_ID, ABS_X, ABS_Y, AbsRange,
    BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_TOOL_DOUBLETAP, BTN_TOOL_FINGER, BTN_TOOL_QUADTAP,
    BTN_TOOL_TRIPLETAP, BTN_TOUCH, EV_ABS, EV_KEY, EV_REL, EV_SYN, INPUT_PROP_BUTTONPAD,
    INPUT_PROP_DIRECT, InputDevice, KEY_A, MEDIA_KEYS, REL_HWHEEL, REL_WHEEL, REL_X, REL_Y,
    REPEATING_MEDIA_KEYS, RawInputEvent, SYN_DROPPED, SYN_REPORT,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Wayland scroll distance of one wheel notch.
const WHEEL_STEP: f64 = 15.0;
/// Longest touch that still counts as a tap.
const TAP_TIME: Duration = Duration::from_millis(180);
/// Farthest a tapping finger may travel.
const TAP_MOVEMENT_MM: f64 = 1.5;
/// Touchpad input ignored after typing, so palms do not move the pointer.
const TYPING_TIMEOUT: Duration = Duration::from_millis(300);
/// Pointer pixels per millimetre of finger travel at low speed.
const TOUCHPAD_SPEED: f64 = 4.0;
/// Finger speed (mm/s) that adds one pixel per millimetre of gain.
const TOUCHPAD_ACCEL: f64 = 10.0;
/// Most gain acceleration adds: a quick flick across the pad crosses a
/// 1080p screen.
const TOUCHPAD_ACCEL_MAX: f64 = 30.0;
/// Assumed interval (seconds) between back-to-back evdev frames read in one
/// batch (~125 Hz touchpad report rate), avoiding bogus 1 ms spikes.
const TOUCHPAD_BATCH_DT: f64 = 0.008;
/// Bottom fraction of a clickpad reserved for physical left/right buttons.
const BUTTON_AREA_HEIGHT_FRACTION: f64 = 0.20;
/// Distance (mm) a finger starting in the bottom button area must travel
/// outside the button area before it starts moving the pointer.
const BUTTON_AREA_LEAVE_MM: f64 = 5.0;
/// Small finger roll (mm) absorbed right after a physical button press or
/// release so clicking does not nudge the cursor off target.
const CLICK_JITTER_MM: f64 = 1.5;
/// Maximum simultaneous MT slots tracked on a touchpad.
const MAX_SLOTS: usize = 10;
/// Mouse speed (counts/ms) that adds 1× gain, up to `MOUSE_ACCEL_MAX`.
const MOUSE_ACCEL: f64 = 6.0;
const MOUSE_ACCEL_MAX: f64 = 2.0;
/// Scroll units per millimetre of two-finger travel.
const SCROLL_SPEED: f64 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Keyboard,
    Mouse,
    Touchpad,
}

/// Pointer-relevant output of one device frame.
#[derive(Default)]
pub struct Frame {
    pub motion: (f64, f64),
    pub events: Vec<InputEvent>,
}

pub struct Device {
    pub path: PathBuf,
    pub device: InputDevice,
    pub kind: Kind,
    pending: Vec<RawInputEvent>,
    rel: (i32, i32),
    /// When the mouse last reported motion, for its acceleration.
    last_rel_at: Option<Instant>,
    natural_scroll: bool,
    touchpad: Option<Touchpad>,
    dropped: bool,
}

impl Device {
    /// Opens and classifies `path`; returns `None` for devices Crystal does
    /// not drive (touchscreens, tablets, switches, power buttons).
    pub fn open(path: &Path) -> Option<Self> {
        let device = InputDevice::open(path).ok()?;
        let kind = if device.supports(EV_ABS, ABS_X)
            && device.supports(EV_KEY, BTN_TOOL_FINGER)
            && !device.has_property(INPUT_PROP_DIRECT)
        {
            Kind::Touchpad
        } else if device.supports(EV_REL, REL_X) && device.supports(EV_KEY, BTN_LEFT) {
            Kind::Mouse
        } else if device.supports(EV_KEY, KEY_A)
            || MEDIA_KEYS.iter().any(|&key| device.supports(EV_KEY, key))
        {
            // Volume and backlight keys often sit on their own device
            // ("Consumer Control", "Video Bus", vendor hotkeys).
            Kind::Keyboard
        } else {
            return None;
        };
        let touchpad = (kind == Kind::Touchpad).then(|| Touchpad::new(&device));
        Some(Self {
            path: path.to_path_buf(),
            device,
            kind,
            pending: Vec::new(),
            rel: (0, 0),
            last_rel_at: None,
            natural_scroll: false,
            touchpad,
            dropped: false,
        })
    }

    /// Applies the pointer and touchpad preferences (Refract › Mouse & Touchpad).
    pub fn configure(&mut self, settings: &crate::desktop::InputSettings) {
        self.natural_scroll = settings.natural_scroll;
        if let Some(touchpad) = &mut self.touchpad {
            touchpad.natural_scroll = settings.natural_scroll;
            touchpad.two_finger_scroll = settings.two_finger_scroll;
            touchpad.tap_to_click = settings.tap_to_click;
            touchpad.clickfinger = settings.clickfinger;
        }
    }

    /// Reads queued events. Keys go to `keys` as `(code, pressed)`; pointer
    /// output accumulates in `frame`. `last_typing` gates the touchpad.
    pub fn read(
        &mut self,
        keys: &mut Vec<(u16, bool)>,
        frame: &mut Frame,
        last_typing: Option<Instant>,
        now: Instant,
    ) -> std::io::Result<()> {
        let mut raw = Vec::new();
        self.device.read(&mut raw)?;
        for event in raw {
            if event.kind == EV_SYN {
                match event.code {
                    SYN_DROPPED => {
                        // The kernel overflowed; discard until the next report
                        // and clear any in-flight touch state so slots never stick.
                        self.pending.clear();
                        self.dropped = true;
                        if let Some(touchpad) = &mut self.touchpad {
                            touchpad.reset_after_drop();
                        }
                    }
                    SYN_REPORT if self.dropped => self.dropped = false,
                    SYN_REPORT => {
                        let events = std::mem::take(&mut self.pending);
                        self.apply(&events, keys, frame, last_typing, now);
                    }
                    _ => {}
                }
            } else if !self.dropped {
                self.pending.push(event);
            }
        }
        Ok(())
    }

    fn apply(
        &mut self,
        events: &[RawInputEvent],
        keys: &mut Vec<(u16, bool)>,
        frame: &mut Frame,
        last_typing: Option<Instant>,
        now: Instant,
    ) {
        if let Some(touchpad) = self.touchpad.as_mut() {
            let typing = last_typing.is_some_and(|at| now.duration_since(at) < TYPING_TIMEOUT);
            touchpad.frame(events, frame, typing, now);
            return;
        }
        for event in events {
            match (event.kind, event.code) {
                (EV_KEY, code @ 0x110..=0x117) if event.value != 2 => {
                    frame.events.push(InputEvent::PointerButton {
                        button: u32::from(code),
                        pressed: event.value != 0,
                    });
                }
                // Clients implement key repeat from wl_keyboard.repeat_info;
                // the shell's level keys use the kernel's.
                (EV_KEY, code)
                    if code < 0x100
                        && (event.value != 2 || REPEATING_MEDIA_KEYS.contains(&code)) =>
                {
                    keys.push((code, event.value != 0));
                }
                (EV_REL, REL_X) => self.rel.0 += event.value,
                (EV_REL, REL_Y) => self.rel.1 += event.value,
                (EV_REL, REL_WHEEL) => {
                    frame
                        .events
                        .push(wheel_axis(event.value, 0, self.natural_scroll))
                }
                (EV_REL, REL_HWHEEL) => {
                    frame
                        .events
                        .push(wheel_axis(event.value, 1, self.natural_scroll));
                }
                _ => {}
            }
        }
        let (dx, dy) = std::mem::take(&mut self.rel);
        if (dx, dy) != (0, 0) {
            let gain = mouse_gain(f64::from(dx).hypot(f64::from(dy)), self.last_rel_at, now);
            self.last_rel_at = Some(now);
            frame.motion.0 += f64::from(dx) * gain;
            frame.motion.1 += f64::from(dy) * gain;
        }
    }
}

/// Wayland axis value for one evdev wheel step.
///
/// Traditional (`natural_scroll = false`): wheel down (`REL_WHEEL = -1`) maps
/// to positive vertical scroll, wheel right (`REL_HWHEEL = +1`) to positive
/// horizontal scroll. Natural scrolling reverses both axes.
/// A wheel turn of `delta` clicks as a Wayland scroll on `axis`.
fn wheel_axis(delta: i32, axis: u32, natural_scroll: bool) -> InputEvent {
    let value = wheel_scroll_value(delta, axis, natural_scroll);
    InputEvent::PointerAxis {
        axis,
        value,
        source: ScrollSource::Wheel,
        // One click is 120, signed like the value.
        v120: (value.signum() * f64::from(delta.unsigned_abs()) * 120.0) as i32,
        inverted: natural_scroll,
    }
}

fn wheel_scroll_value(delta: i32, axis: u32, natural_scroll: bool) -> f64 {
    let base = if axis == 0 {
        -f64::from(delta)
    } else {
        f64::from(delta)
    };
    let direction = if natural_scroll { -1.0 } else { 1.0 };
    base * WHEEL_STEP * direction
}

/// Mouse acceleration: slow movement maps a count to a pixel, fast
/// movement up to three. A pause restarts slow.
fn mouse_gain(counts: f64, last: Option<Instant>, now: Instant) -> f64 {
    let elapsed_ms = last.map_or(50.0, |at| {
        (now.duration_since(at).as_secs_f64() * 1000.0).clamp(1.0, 50.0)
    });
    1.0 + (counts / elapsed_ms / MOUSE_ACCEL).min(MOUSE_ACCEL_MAX)
}

#[derive(Clone, Copy, Debug, Default)]
struct Slot {
    active: bool,
    just_started: bool,
    x: i32,
    y: i32,
    origin: (i32, i32),
    last: Option<(i32, i32)>,
    in_button_area: bool,
}

struct Touchpad {
    units_per_mm: (f64, f64),
    x_range: (i32, i32),
    y_range: (i32, i32),
    buttonpad: bool,
    position: (i32, i32),
    origin: (i32, i32),
    last: Option<(i32, i32)>,
    last_motion_at: Option<Instant>,
    touching: bool,
    single_in_button_area: bool,
    fingers: u8,
    uses_mt: bool,
    current_slot: usize,
    slots: [Slot; MAX_SLOTS],
    tap: Option<TapCandidate>,
    pressed_button: Option<u32>,
    /// Remaining click-roll jitter suppression (mm) after a physical click edge.
    click_jitter_mm: f64,
    /// Finger scrolling ran on the vertical and horizontal axis and has
    /// not been stopped.
    scrolling: [bool; 2],
    natural_scroll: bool,
    two_finger_scroll: bool,
    tap_to_click: bool,
    clickfinger: bool,
}

struct TapCandidate {
    started: Instant,
    travelled_mm: f64,
    max_fingers: u8,
}

impl Touchpad {
    fn new(device: &InputDevice) -> Self {
        let x_abs = device.abs_range(ABS_X).unwrap_or_default();
        let y_abs = device.abs_range(ABS_Y).unwrap_or_default();
        let scale = |range: AbsRange| {
            if range.resolution > 0 {
                f64::from(range.resolution)
            } else {
                // Unreported resolution: assume a 100 mm wide pad.
                (f64::from(range.maximum) - f64::from(range.minimum)).max(100.0) / 100.0
            }
        };
        Self {
            units_per_mm: (scale(x_abs), scale(y_abs)),
            x_range: (x_abs.minimum, x_abs.maximum),
            y_range: (y_abs.minimum, y_abs.maximum),
            buttonpad: device.has_property(INPUT_PROP_BUTTONPAD),
            position: (0, 0),
            origin: (0, 0),
            last: None,
            last_motion_at: None,
            touching: false,
            single_in_button_area: false,
            fingers: 0,
            uses_mt: false,
            current_slot: 0,
            slots: [Slot::default(); MAX_SLOTS],
            tap: None,
            pressed_button: None,
            click_jitter_mm: 0.0,
            scrolling: [false; 2],
            natural_scroll: false,
            two_finger_scroll: false,
            tap_to_click: true,
            clickfinger: false,
        }
    }

    fn reset_after_drop(&mut self) {
        self.touching = false;
        self.single_in_button_area = false;
        self.fingers = 0;
        self.last = None;
        self.tap = None;
        self.click_jitter_mm = 0.0;
        self.slots = [Slot::default(); MAX_SLOTS];
    }

    fn has_valid_bounds(&self) -> bool {
        self.x_range.1 > self.x_range.0 && self.y_range.1 > self.y_range.0
    }

    /// True when `(x, y)` sits inside the clickpad's bottom button strip.
    fn in_button_area(&self, x: i32, y: i32) -> bool {
        if !self.buttonpad || !self.has_valid_bounds() {
            return false;
        }
        let _ = x;
        let height = f64::from(self.y_range.1 - self.y_range.0);
        let top = f64::from(self.y_range.1) - height * BUTTON_AREA_HEIGHT_FRACTION;
        f64::from(y) >= top
    }

    /// True when `(x, y)` is in the right half of the pad.
    fn in_right_half(&self, x: i32) -> bool {
        let mid = f64::from(self.x_range.0) + f64::from(self.x_range.1 - self.x_range.0) * 0.5;
        f64::from(x) >= mid
    }

    fn distance_mm(&self, a: (i32, i32), b: (i32, i32)) -> f64 {
        let dx = f64::from(a.0 - b.0) / self.units_per_mm.0;
        let dy = f64::from(a.1 - b.1) / self.units_per_mm.1;
        dx.hypot(dy)
    }

    fn motion_elapsed(&mut self, now: Instant) -> f64 {
        match self.last_motion_at.replace(now) {
            Some(at) if now > at => now.duration_since(at).as_secs_f64().clamp(0.004, 0.1),
            Some(_) => TOUCHPAD_BATCH_DT,
            None => 0.01,
        }
    }

    fn apply_pointer_motion(&mut self, dx: f64, dy: f64, elapsed: f64, frame: &mut Frame) {
        let distance = dx.hypot(dy);
        if distance == 0.0 {
            return;
        }
        if self.click_jitter_mm > 0.0 {
            if distance <= self.click_jitter_mm {
                self.click_jitter_mm -= distance;
                return;
            }
            let keep = (distance - self.click_jitter_mm) / distance;
            self.click_jitter_mm = 0.0;
            let dx = dx * keep;
            let dy = dy * keep;
            let speed = (distance * keep) / elapsed;
            let gain = TOUCHPAD_SPEED + (speed / TOUCHPAD_ACCEL).min(TOUCHPAD_ACCEL_MAX);
            frame.motion.0 += dx * gain;
            frame.motion.1 += dy * gain;
            return;
        }
        // Acceleration: slow strokes stay precise, fast flicks cross the screen.
        let speed = distance / elapsed;
        let gain = TOUCHPAD_SPEED + (speed / TOUCHPAD_ACCEL).min(TOUCHPAD_ACCEL_MAX);
        frame.motion.0 += dx * gain;
        frame.motion.1 += dy * gain;
    }

    fn frame(&mut self, events: &[RawInputEvent], frame: &mut Frame, typing: bool, now: Instant) {
        let fingers_before = self.fingers;
        let mut touch_change = None;
        let mut click = None;
        for event in events {
            match (event.kind, event.code) {
                (EV_ABS, ABS_X) => self.position.0 = event.value,
                (EV_ABS, ABS_Y) => self.position.1 = event.value,
                (EV_ABS, ABS_MT_SLOT) => {
                    self.current_slot =
                        usize::try_from(event.value).unwrap_or(0).min(MAX_SLOTS - 1);
                }
                (EV_ABS, ABS_MT_TRACKING_ID) => {
                    self.uses_mt = true;
                    let slot = &mut self.slots[self.current_slot];
                    if event.value >= 0 {
                        slot.active = true;
                        slot.just_started = true;
                        slot.last = None;
                        slot.in_button_area = false;
                    } else {
                        slot.active = false;
                        slot.just_started = false;
                        slot.last = None;
                        slot.in_button_area = false;
                    }
                }
                (EV_ABS, ABS_MT_POSITION_X) => {
                    self.slots[self.current_slot].x = event.value;
                }
                (EV_ABS, ABS_MT_POSITION_Y) => {
                    self.slots[self.current_slot].y = event.value;
                }
                (EV_KEY, BTN_TOUCH) => touch_change = Some(event.value != 0),
                (EV_KEY, BTN_TOOL_FINGER) if event.value != 0 => self.fingers = 1,
                (EV_KEY, BTN_TOOL_DOUBLETAP) if event.value != 0 => self.fingers = 2,
                (EV_KEY, BTN_TOOL_TRIPLETAP) if event.value != 0 => self.fingers = 3,
                (EV_KEY, BTN_TOOL_QUADTAP) if event.value != 0 => self.fingers = 4,
                (EV_KEY, code @ 0x110..=0x112) if event.value != 2 => {
                    click = Some((u32::from(code), event.value != 0));
                }
                _ => {}
            }
        }

        if self.uses_mt {
            self.frame_mt(touch_change, click, frame, typing, now);
        } else {
            self.frame_single(fingers_before, touch_change, click, frame, typing, now);
        }
        self.end_scroll(frame);
    }

    fn frame_mt(
        &mut self,
        touch_change: Option<bool>,
        click: Option<(u32, bool)>,
        frame: &mut Frame,
        typing: bool,
        now: Instant,
    ) {
        // Finalize newly touched slots now that their X/Y arrived in this frame.
        for index in 0..MAX_SLOTS {
            if self.slots[index].active && self.slots[index].just_started {
                let (x, y) = (self.slots[index].x, self.slots[index].y);
                let in_btn = self.in_button_area(x, y);
                let slot = &mut self.slots[index];
                slot.origin = (x, y);
                slot.last = Some((x, y));
                slot.in_button_area = in_btn;
                slot.just_started = false;
            } else if self.slots[index].active && self.slots[index].in_button_area {
                let pos = (self.slots[index].x, self.slots[index].y);
                let origin = self.slots[index].origin;
                // A finger that starts in the button area stays suppressed while
                // resting/clicking there, but dragging well out into the main pad
                // promotes it to a pointer finger.
                if !self.in_button_area(pos.0, pos.1)
                    && self.distance_mm(pos, origin) > BUTTON_AREA_LEAVE_MM
                {
                    self.slots[index].in_button_area = false;
                    self.slots[index].last = Some(pos);
                }
            }
        }

        let active_count = self.slots.iter().filter(|s| s.active).count() as u8;
        let was_touching = self.touching;
        self.touching = active_count > 0;

        if let Some((button, pressed)) = click {
            self.click_mt(button, pressed, frame);
        }

        if !was_touching && self.touching {
            self.tap = (!typing && self.tap_to_click).then_some(TapCandidate {
                started: now,
                travelled_mm: 0.0,
                max_fingers: active_count.max(1),
            });
            self.last_motion_at = Some(now);
            return;
        }
        if (was_touching && !self.touching) || touch_change == Some(false) {
            self.touching = false;
            self.finish_tap(frame, now);
            self.fingers = 0;
            return;
        }
        if !self.touching {
            return;
        }

        if let Some(tap) = self.tap.as_mut() {
            tap.max_fingers = tap.max_fingers.max(active_count);
        }

        // Collect deltas for non-button-area (pointer) slots.
        let mut pointer_deltas = [(0.0_f64, 0.0_f64); MAX_SLOTS];
        let mut pointer_count = 0usize;
        let mut max_travel = 0.0_f64;
        for slot in &mut self.slots {
            if !slot.active || slot.in_button_area {
                continue;
            }
            let pos = (slot.x, slot.y);
            if let Some(prev) = slot.last.replace(pos) {
                let dx = f64::from(pos.0 - prev.0) / self.units_per_mm.0;
                let dy = f64::from(pos.1 - prev.1) / self.units_per_mm.1;
                max_travel = max_travel.max(dx.hypot(dy));
                pointer_deltas[pointer_count] = (dx, dy);
            }
            pointer_count += 1;
        }

        if let Some(tap) = self.tap.as_mut() {
            tap.travelled_mm += max_travel;
        }

        let elapsed = self.motion_elapsed(now);
        if typing || pointer_count == 0 {
            return;
        }

        if pointer_count == 1 {
            let (dx, dy) = pointer_deltas[0];
            if self.pressed_button.is_none() || self.buttonpad {
                self.apply_pointer_motion(dx, dy, elapsed, frame);
            }
        } else if pointer_count == 2 && self.two_finger_scroll && self.pressed_button.is_none() {
            let dx = (pointer_deltas[0].0 + pointer_deltas[1].0) * 0.5;
            let dy = (pointer_deltas[0].1 + pointer_deltas[1].1) * 0.5;
            self.emit_scroll(dx, dy, frame);
        }
        // Multi-finger touches when `two_finger_scroll` is off (or 3+ fingers)
        // are ignored.
    }

    fn click_mt(&mut self, button: u32, pressed: bool, frame: &mut Frame) {
        self.tap = None;
        self.click_jitter_mm = CLICK_JITTER_MM;
        if pressed {
            let resolved = if self.buttonpad && button == u32::from(BTN_LEFT) {
                self.resolve_clickpad_button_mt()
            } else {
                button
            };
            self.pressed_button = Some(resolved);
            frame.events.push(InputEvent::PointerButton {
                button: resolved,
                pressed: true,
            });
        } else if let Some(button) = self.pressed_button.take() {
            frame.events.push(InputEvent::PointerButton {
                button,
                pressed: false,
            });
        }
    }

    fn resolve_clickpad_button_mt(&self) -> u32 {
        // 1. If any active finger is inside the bottom button strip, use the
        //    lowest finger (preferring one that started in the button area) to
        //    decide left vs right click.
        let button_finger = self
            .slots
            .iter()
            .filter(|s| s.active && (s.in_button_area || self.in_button_area(s.x, s.y)))
            .max_by_key(|s| (s.in_button_area, s.y));
        if let Some(slot) = button_finger {
            return if self.in_right_half(slot.x) {
                u32::from(BTN_RIGHT)
            } else {
                u32::from(BTN_LEFT)
            };
        }
        // 2. Otherwise (clicked in the main area), optionally honor clickfinger.
        if self.clickfinger {
            let pointer_fingers = self.slots.iter().filter(|s| s.active).count();
            return match pointer_fingers {
                2 => u32::from(BTN_RIGHT),
                3 => u32::from(BTN_MIDDLE),
                _ => u32::from(BTN_LEFT),
            };
        }
        u32::from(BTN_LEFT)
    }

    fn frame_single(
        &mut self,
        fingers_before: u8,
        touch_change: Option<bool>,
        click: Option<(u32, bool)>,
        frame: &mut Frame,
        typing: bool,
        now: Instant,
    ) {
        if let Some((button, pressed)) = click {
            self.click_single(button, pressed, frame);
        }
        match touch_change {
            Some(true) => {
                self.touching = true;
                self.origin = self.position;
                self.single_in_button_area = self.in_button_area(self.position.0, self.position.1);
                self.last = None;
                self.tap = (!typing && self.tap_to_click).then_some(TapCandidate {
                    started: now,
                    travelled_mm: 0.0,
                    max_fingers: self.fingers.max(1),
                });
            }
            Some(false) => {
                self.touching = false;
                self.single_in_button_area = false;
                self.last = None;
                self.finish_tap(frame, now);
                self.fingers = 0;
                return;
            }
            None => {}
        }
        if !self.touching {
            return;
        }
        if self.single_in_button_area {
            if !self.in_button_area(self.position.0, self.position.1)
                && self.distance_mm(self.position, self.origin) > BUTTON_AREA_LEAVE_MM
            {
                self.single_in_button_area = false;
                self.last = Some(self.position);
            } else {
                self.last = Some(self.position);
                return;
            }
        }
        if self.fingers != fingers_before {
            // Finger changes move the reported position; restart deltas.
            self.last = None;
        }
        if let Some(tap) = self.tap.as_mut() {
            tap.max_fingers = tap.max_fingers.max(self.fingers);
        }
        let previous = self.last.replace(self.position);
        let Some(previous) = previous else {
            self.last_motion_at = Some(now);
            return;
        };
        let dx = f64::from(self.position.0 - previous.0) / self.units_per_mm.0;
        let dy = f64::from(self.position.1 - previous.1) / self.units_per_mm.1;
        let distance = dx.hypot(dy);
        if let Some(tap) = self.tap.as_mut() {
            tap.travelled_mm += distance;
        }
        let elapsed = self.motion_elapsed(now);
        if typing {
            return;
        }
        if self.fingers >= 2 {
            if self.two_finger_scroll && self.fingers == 2 && self.pressed_button.is_none() {
                self.emit_scroll(dx, dy, frame);
            }
        } else if self.pressed_button.is_none() || self.buttonpad {
            self.apply_pointer_motion(dx, dy, elapsed, frame);
        }
    }

    fn emit_scroll(&mut self, dx: f64, dy: f64, frame: &mut Frame) {
        // Natural scrolling moves the content with the fingers.
        let direction = if self.natural_scroll { -1.0 } else { 1.0 };
        for (axis, delta) in [(0, dy), (1, dx)] {
            if delta != 0.0 {
                self.scrolling[axis as usize] = true;
                frame.events.push(InputEvent::PointerAxis {
                    axis,
                    value: delta * SCROLL_SPEED * direction,
                    source: ScrollSource::Finger,
                    v120: 0,
                    inverted: self.natural_scroll,
                });
            }
        }
    }

    /// Ends finger scrolling once two fingers no longer rest on the pad,
    /// so clients may start kinetic scrolling.
    fn end_scroll(&mut self, frame: &mut Frame) {
        let resting = if self.uses_mt {
            self.slots.iter().filter(|slot| slot.active).count() == 2
        } else {
            self.touching && self.fingers == 2
        };
        if resting {
            return;
        }
        for axis in 0..2u32 {
            if std::mem::take(&mut self.scrolling[axis as usize]) {
                frame.events.push(InputEvent::PointerAxisStop { axis });
            }
        }
    }

    fn click_single(&mut self, button: u32, pressed: bool, frame: &mut Frame) {
        // A physical click is never also a tap.
        self.tap = None;
        self.click_jitter_mm = CLICK_JITTER_MM;
        if pressed {
            let button = if self.buttonpad && button == u32::from(BTN_LEFT) {
                if self.touching && self.in_button_area(self.position.0, self.position.1) {
                    if self.in_right_half(self.position.0) {
                        u32::from(BTN_RIGHT)
                    } else {
                        u32::from(BTN_LEFT)
                    }
                } else if self.clickfinger {
                    match self.fingers {
                        2 => u32::from(BTN_RIGHT),
                        3 => u32::from(BTN_MIDDLE),
                        _ => button,
                    }
                } else {
                    button
                }
            } else {
                button
            };
            self.pressed_button = Some(button);
            frame.events.push(InputEvent::PointerButton {
                button,
                pressed: true,
            });
        } else if let Some(button) = self.pressed_button.take() {
            frame.events.push(InputEvent::PointerButton {
                button,
                pressed: false,
            });
        }
    }

    fn finish_tap(&mut self, frame: &mut Frame, now: Instant) {
        let Some(tap) = self.tap.take().filter(|_| self.tap_to_click) else {
            return;
        };
        if now.duration_since(tap.started) > TAP_TIME || tap.travelled_mm > TAP_MOVEMENT_MM {
            return;
        }
        let button = u32::from(match tap.max_fingers {
            1 => BTN_LEFT,
            2 => BTN_RIGHT,
            _ => BTN_MIDDLE,
        });
        for pressed in [true, false] {
            frame
                .events
                .push(InputEvent::PointerButton { button, pressed });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad() -> Touchpad {
        Touchpad {
            units_per_mm: (10.0, 10.0),
            x_range: (0, 1000),
            y_range: (0, 800),
            buttonpad: true,
            position: (0, 0),
            origin: (0, 0),
            last: None,
            last_motion_at: None,
            touching: false,
            single_in_button_area: false,
            fingers: 0,
            uses_mt: false,
            current_slot: 0,
            slots: [Slot::default(); MAX_SLOTS],
            tap: None,
            pressed_button: None,
            click_jitter_mm: 0.0,
            scrolling: [false; 2],
            natural_scroll: false,
            two_finger_scroll: false,
            tap_to_click: true,
            clickfinger: false,
        }
    }

    fn ev(kind: u16, code: u16, value: i32) -> RawInputEvent {
        RawInputEvent { kind, code, value }
    }

    fn down(fingers: u16) -> Vec<RawInputEvent> {
        vec![
            ev(EV_KEY, BTN_TOUCH, 1),
            ev(EV_KEY, fingers, 1),
            ev(EV_ABS, ABS_X, 500),
            ev(EV_ABS, ABS_Y, 400),
        ]
    }

    fn mt_down(slot: i32, id: i32, x: i32, y: i32) -> Vec<RawInputEvent> {
        vec![
            ev(EV_ABS, ABS_MT_SLOT, slot),
            ev(EV_ABS, ABS_MT_TRACKING_ID, id),
            ev(EV_ABS, ABS_MT_POSITION_X, x),
            ev(EV_ABS, ABS_MT_POSITION_Y, y),
        ]
    }

    #[test]
    fn gestures_are_ignored_by_default() {
        let start = Instant::now();
        // Tap does nothing when turned off.
        let mut touchpad = pad();
        touchpad.tap_to_click = false;
        let mut frame = Frame::default();
        touchpad.frame(&down(BTN_TOOL_FINGER), &mut frame, false, start);
        touchpad.frame(
            &[ev(EV_KEY, BTN_TOUCH, 0)],
            &mut frame,
            false,
            start + Duration::from_millis(80),
        );
        assert!(frame.events.is_empty());

        // Two-finger scroll does nothing.
        let mut touchpad = pad();
        let mut frame = Frame::default();
        touchpad.frame(&down(BTN_TOOL_DOUBLETAP), &mut frame, false, start);
        touchpad.frame(
            &[ev(EV_ABS, ABS_Y, 500)],
            &mut frame,
            false,
            start + Duration::from_millis(16),
        );
        assert!(frame.events.is_empty());
        assert_eq!(frame.motion, (0.0, 0.0));

        // Two-finger click in main area is still left click, not right click.
        let mut touchpad = pad();
        let mut frame = Frame::default();
        let mut press = down(BTN_TOOL_DOUBLETAP);
        press.push(ev(EV_KEY, BTN_LEFT, 1));
        touchpad.frame(&press, &mut frame, false, start);
        touchpad.frame(&[ev(EV_KEY, BTN_LEFT, 0)], &mut frame, false, start);
        assert_eq!(
            frame.events,
            vec![
                InputEvent::PointerButton {
                    button: u32::from(BTN_LEFT),
                    pressed: true,
                },
                InputEvent::PointerButton {
                    button: u32::from(BTN_LEFT),
                    pressed: false,
                },
            ]
        );
    }

    #[test]
    fn clickpad_bottom_areas_distinguish_left_and_right_click() {
        let start = Instant::now();
        for (x, expected) in [(200, BTN_LEFT), (800, BTN_RIGHT)] {
            let mut touchpad = pad();
            let mut frame = Frame::default();
            let mut press = mt_down(0, 1, x, 740);
            press.push(ev(EV_KEY, BTN_LEFT, 1));
            touchpad.frame(&press, &mut frame, false, start);
            // Small finger jitter in the button area does not move the pointer.
            touchpad.frame(
                &[
                    ev(EV_ABS, ABS_MT_SLOT, 0),
                    ev(EV_ABS, ABS_MT_POSITION_X, x + 20),
                    ev(EV_ABS, ABS_MT_POSITION_Y, 750),
                ],
                &mut frame,
                false,
                start + Duration::from_millis(16),
            );
            touchpad.frame(
                &[
                    ev(EV_KEY, BTN_LEFT, 0),
                    ev(EV_ABS, ABS_MT_SLOT, 0),
                    ev(EV_ABS, ABS_MT_TRACKING_ID, -1),
                ],
                &mut frame,
                false,
                start + Duration::from_millis(40),
            );
            assert_eq!(frame.motion, (0.0, 0.0));
            assert_eq!(
                frame.events,
                vec![
                    InputEvent::PointerButton {
                        button: u32::from(expected),
                        pressed: true,
                    },
                    InputEvent::PointerButton {
                        button: u32::from(expected),
                        pressed: false,
                    },
                ]
            );
        }
    }

    #[test]
    fn thumb_on_button_area_allows_index_finger_pointing_and_clicking() {
        let start = Instant::now();
        let mut touchpad = pad();
        let mut frame = Frame::default();
        // Index finger in main area (slot 0) + thumb resting in bottom-right (slot 1).
        let mut init = mt_down(0, 10, 400, 300);
        init.extend(mt_down(1, 11, 800, 740));
        touchpad.frame(&init, &mut frame, false, start);

        // Index finger moves: pointer moves smoothly (not treated as 2-finger gesture).
        touchpad.frame(
            &[
                ev(EV_ABS, ABS_MT_SLOT, 0),
                ev(EV_ABS, ABS_MT_POSITION_X, 500),
            ],
            &mut frame,
            false,
            start + Duration::from_millis(16),
        );
        assert!(frame.motion.0 > 10.0 * TOUCHPAD_SPEED - 1.0);
        assert!(frame.events.is_empty());

        // Thumb clicks in bottom-right: emits BTN_RIGHT!
        touchpad.frame(
            &[ev(EV_KEY, BTN_LEFT, 1)],
            &mut frame,
            false,
            start + Duration::from_millis(32),
        );
        touchpad.frame(
            &[ev(EV_KEY, BTN_LEFT, 0)],
            &mut frame,
            false,
            start + Duration::from_millis(64),
        );
        assert_eq!(
            frame.events,
            vec![
                InputEvent::PointerButton {
                    button: u32::from(BTN_RIGHT),
                    pressed: true,
                },
                InputEvent::PointerButton {
                    button: u32::from(BTN_RIGHT),
                    pressed: false,
                },
            ]
        );
    }

    #[test]
    fn batched_frames_with_same_timestamp_do_not_spike_acceleration() {
        let start = Instant::now();
        let mut touchpad = pad();
        let mut frame = Frame::default();
        touchpad.frame(&mt_down(0, 1, 500, 400), &mut frame, false, start);
        // Two frames in the exact same `read()` call (same `now`), 0.5 mm each.
        touchpad.frame(
            &[
                ev(EV_ABS, ABS_MT_SLOT, 0),
                ev(EV_ABS, ABS_MT_POSITION_X, 505),
            ],
            &mut frame,
            false,
            start,
        );
        touchpad.frame(
            &[
                ev(EV_ABS, ABS_MT_SLOT, 0),
                ev(EV_ABS, ABS_MT_POSITION_X, 510),
            ],
            &mut frame,
            false,
            start,
        );
        // 1 mm total at ~62 mm/s should move ~10 px, nowhere near the 34 px max-accel spike.
        assert!(frame.motion.0 < 15.0, "motion spiked to {}", frame.motion.0);
    }

    #[test]
    fn short_still_touches_tap_when_enabled() {
        for (tool, button) in [(BTN_TOOL_FINGER, BTN_LEFT), (BTN_TOOL_DOUBLETAP, BTN_RIGHT)] {
            let mut touchpad = pad();
            touchpad.tap_to_click = true;
            let start = Instant::now();
            let mut frame = Frame::default();
            touchpad.frame(&down(tool), &mut frame, false, start);
            touchpad.frame(
                &[ev(EV_KEY, BTN_TOUCH, 0)],
                &mut frame,
                false,
                start + Duration::from_millis(80),
            );
            assert_eq!(
                frame.events,
                vec![
                    InputEvent::PointerButton {
                        button: u32::from(button),
                        pressed: true
                    },
                    InputEvent::PointerButton {
                        button: u32::from(button),
                        pressed: false
                    }
                ]
            );
        }
    }

    #[test]
    fn wheel_scroll_respects_natural_scroll() {
        // Traditional (default): wheel down (-1) scrolls down (+), right (+1) scrolls right (+).
        assert_eq!(wheel_scroll_value(-1, 0, false), WHEEL_STEP);
        assert_eq!(wheel_scroll_value(1, 0, false), -WHEEL_STEP);
        assert_eq!(wheel_scroll_value(1, 1, false), WHEEL_STEP);
        // Natural scrolling reverses both axes.
        assert_eq!(wheel_scroll_value(-1, 0, true), -WHEEL_STEP);
        assert_eq!(wheel_scroll_value(1, 0, true), WHEEL_STEP);
        assert_eq!(wheel_scroll_value(1, 1, true), -WHEEL_STEP);
    }

    #[test]
    fn preferences_enable_scrolling_and_reverse_direction() {
        let start = Instant::now();
        for (natural, sign) in [(false, 1.0), (true, -1.0)] {
            let mut touchpad = pad();
            touchpad.two_finger_scroll = true;
            touchpad.natural_scroll = natural;
            let mut frame = Frame::default();
            touchpad.frame(&down(BTN_TOOL_DOUBLETAP), &mut frame, false, start);
            touchpad.frame(
                &[ev(EV_ABS, ABS_Y, 500)],
                &mut frame,
                false,
                start + Duration::from_millis(16),
            );
            let InputEvent::PointerAxis { axis: 0, value, .. } = frame.events[0] else {
                panic!("expected a vertical scroll");
            };
            assert!(value * sign > 0.0, "natural={natural} value={value}");
        }
    }

    #[test]
    fn moving_finger_points_and_does_not_tap() {
        let mut touchpad = pad();
        touchpad.tap_to_click = true;
        let start = Instant::now();
        let mut frame = Frame::default();
        touchpad.frame(&down(BTN_TOOL_FINGER), &mut frame, false, start);
        touchpad.frame(
            &[ev(EV_ABS, ABS_X, 700)],
            &mut frame,
            false,
            start + Duration::from_millis(16),
        );
        assert!(frame.motion.0 > 20.0 * TOUCHPAD_SPEED - 1.0);
        touchpad.frame(
            &[ev(EV_KEY, BTN_TOUCH, 0)],
            &mut frame,
            false,
            start + Duration::from_millis(40),
        );
        assert!(frame.events.is_empty());
    }

    #[test]
    fn two_fingers_scroll_when_enabled_and_typing_suppresses_the_pad() {
        let mut touchpad = pad();
        touchpad.two_finger_scroll = true;
        let start = Instant::now();
        let mut frame = Frame::default();
        touchpad.frame(&down(BTN_TOOL_DOUBLETAP), &mut frame, false, start);
        touchpad.frame(
            &[ev(EV_ABS, ABS_Y, 500)],
            &mut frame,
            false,
            start + Duration::from_millis(16),
        );
        assert_eq!(
            frame.events,
            vec![InputEvent::PointerAxis {
                axis: 0,
                value: 10.0 * SCROLL_SPEED,
                source: ScrollSource::Finger,
                v120: 0,
                inverted: false,
            }]
        );
        assert_eq!(frame.motion, (0.0, 0.0));

        let mut touchpad = pad();
        let mut frame = Frame::default();
        touchpad.frame(&down(BTN_TOOL_FINGER), &mut frame, true, start);
        touchpad.frame(
            &[ev(EV_ABS, ABS_X, 900)],
            &mut frame,
            true,
            start + Duration::from_millis(16),
        );
        touchpad.frame(
            &[ev(EV_KEY, BTN_TOUCH, 0)],
            &mut frame,
            true,
            start + Duration::from_millis(30),
        );
        assert_eq!(frame.motion, (0.0, 0.0));
        assert!(frame.events.is_empty());
    }

    #[test]
    fn clickpad_two_finger_click_is_a_right_click_when_clickfinger_enabled() {
        let mut touchpad = pad();
        touchpad.clickfinger = true;
        let start = Instant::now();
        let mut frame = Frame::default();
        let mut press = down(BTN_TOOL_DOUBLETAP);
        press.push(ev(EV_KEY, BTN_LEFT, 1));
        touchpad.frame(&press, &mut frame, false, start);
        touchpad.frame(&[ev(EV_KEY, BTN_LEFT, 0)], &mut frame, false, start);
        let right = u32::from(BTN_RIGHT);
        assert_eq!(
            frame.events,
            vec![
                InputEvent::PointerButton {
                    button: right,
                    pressed: true
                },
                InputEvent::PointerButton {
                    button: right,
                    pressed: false
                }
            ]
        );
    }

    #[test]
    fn pointer_acceleration_keeps_slow_moves_precise_and_flicks_long() {
        let start = Instant::now();
        let later = |ms| start + Duration::from_millis(ms);
        // Mouse: a count per 8 ms report is nearly one pixel; fast
        // reports reach three.
        assert!(mouse_gain(1.0, Some(start), later(8)) < 1.05);
        assert_eq!(
            mouse_gain(40.0, Some(start), later(1)),
            1.0 + MOUSE_ACCEL_MAX
        );
        assert!(mouse_gain(40.0, None, start) < 1.2, "a pause restarts slow");
        // Touchpad: a slow 1 mm move stays near TOUCHPAD_SPEED, while a
        // 60 mm flick in 200 ms crosses a 1920 px screen.
        let mut slow = Frame::default();
        let mut pad_slow = pad();
        pad_slow.frame(&down(BTN_TOOL_FINGER), &mut slow, false, start);
        pad_slow.frame(&[ev(EV_ABS, ABS_X, 510)], &mut slow, false, later(100));
        assert!(slow.motion.0 < 1.5 * TOUCHPAD_SPEED, "{}", slow.motion.0);
        let mut flick = Frame::default();
        let mut pad_flick = pad();
        pad_flick.frame(&down(BTN_TOOL_FINGER), &mut flick, false, start);
        for step in 1..=10 {
            pad_flick.frame(
                &[ev(EV_ABS, ABS_X, 500 + step * 60)],
                &mut flick,
                false,
                later(step as u64 * 20),
            );
        }
        assert!(flick.motion.0 > 1920.0, "{}", flick.motion.0);
    }
}
