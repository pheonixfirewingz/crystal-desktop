//! evdev keyboards, mice, and touchpads translated into Crystal input.
//!
//! Touchpads are first-class (Crystal is laptop-first): relative motion with
//! acceleration, two-finger scrolling, tap-to-click (one finger left,
//! two right, three middle), clickfinger buttons on clickpads, and
//! disable-while-typing.

use crate::desktop::InputEvent;
use crystal_sys::input::{
    ABS_X, ABS_Y, AbsRange, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, BTN_TOOL_DOUBLETAP, BTN_TOOL_FINGER,
    BTN_TOOL_QUADTAP, BTN_TOOL_TRIPLETAP, BTN_TOUCH, EV_ABS, EV_KEY, EV_REL, EV_SYN,
    INPUT_PROP_BUTTONPAD, INPUT_PROP_DIRECT, InputDevice, KEY_A, MEDIA_KEYS, REL_HWHEEL, REL_WHEEL,
    REL_X, REL_Y, RawInputEvent, SYN_DROPPED, SYN_REPORT,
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
            touchpad,
            dropped: false,
        })
    }

    /// Applies the touchpad preferences (Refract › Mouse & Touchpad).
    pub fn configure(&mut self, settings: &crate::desktop::InputSettings) {
        if let Some(touchpad) = &mut self.touchpad {
            touchpad.natural_scroll = settings.natural_scroll;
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
                        // The kernel overflowed; discard until the next report.
                        self.pending.clear();
                        self.dropped = true;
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
                // the shell's media keys use the kernel's.
                (EV_KEY, code)
                    if code < 0x100 && (event.value != 2 || MEDIA_KEYS.contains(&code)) =>
                {
                    keys.push((code, event.value != 0));
                }
                (EV_REL, REL_X) => self.rel.0 += event.value,
                (EV_REL, REL_Y) => self.rel.1 += event.value,
                (EV_REL, REL_WHEEL) => frame.events.push(InputEvent::PointerAxis {
                    axis: 0,
                    value: -f64::from(event.value) * WHEEL_STEP,
                }),
                (EV_REL, REL_HWHEEL) => frame.events.push(InputEvent::PointerAxis {
                    axis: 1,
                    value: f64::from(event.value) * WHEEL_STEP,
                }),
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

/// Mouse acceleration: slow movement maps a count to a pixel, fast
/// movement up to three. A pause restarts slow.
fn mouse_gain(counts: f64, last: Option<Instant>, now: Instant) -> f64 {
    let elapsed_ms = last.map_or(50.0, |at| {
        (now.duration_since(at).as_secs_f64() * 1000.0).clamp(1.0, 50.0)
    });
    1.0 + (counts / elapsed_ms / MOUSE_ACCEL).min(MOUSE_ACCEL_MAX)
}

struct Touchpad {
    units_per_mm: (f64, f64),
    buttonpad: bool,
    position: (i32, i32),
    last: Option<(i32, i32)>,
    last_motion_at: Option<Instant>,
    touching: bool,
    fingers: u8,
    tap: Option<TapCandidate>,
    pressed_button: Option<u32>,
    natural_scroll: bool,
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
        let scale = |range: Option<AbsRange>| {
            let range = range.unwrap_or_default();
            if range.resolution > 0 {
                f64::from(range.resolution)
            } else {
                // Unreported resolution: assume a 100 mm wide pad.
                (f64::from(range.maximum) - f64::from(range.minimum)).max(100.0) / 100.0
            }
        };
        Self {
            units_per_mm: (
                scale(device.abs_range(ABS_X)),
                scale(device.abs_range(ABS_Y)),
            ),
            buttonpad: device.has_property(INPUT_PROP_BUTTONPAD),
            position: (0, 0),
            last: None,
            last_motion_at: None,
            touching: false,
            fingers: 0,
            tap: None,
            pressed_button: None,
            natural_scroll: false,
            tap_to_click: true,
            clickfinger: true,
        }
    }

    fn frame(&mut self, events: &[RawInputEvent], frame: &mut Frame, typing: bool, now: Instant) {
        let fingers_before = self.fingers;
        let mut touch_change = None;
        let mut click = None;
        for event in events {
            match (event.kind, event.code) {
                (EV_ABS, ABS_X) => self.position.0 = event.value,
                (EV_ABS, ABS_Y) => self.position.1 = event.value,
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
        if let Some((button, pressed)) = click {
            self.click(button, pressed, frame);
        }
        match touch_change {
            Some(true) => {
                self.touching = true;
                self.last = None;
                self.tap = (!typing).then_some(TapCandidate {
                    started: now,
                    travelled_mm: 0.0,
                    max_fingers: self.fingers.max(1),
                });
            }
            Some(false) => {
                self.touching = false;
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
        let elapsed = self
            .last_motion_at
            .replace(now)
            .map_or(0.01, |at| now.duration_since(at).as_secs_f64().max(0.001));
        if typing {
            return;
        }
        if self.fingers >= 2 {
            // Natural scrolling moves the content with the fingers.
            let direction = if self.natural_scroll { -1.0 } else { 1.0 };
            if dy != 0.0 {
                frame.events.push(InputEvent::PointerAxis {
                    axis: 0,
                    value: dy * SCROLL_SPEED * direction,
                });
            }
            if dx != 0.0 {
                frame.events.push(InputEvent::PointerAxis {
                    axis: 1,
                    value: dx * SCROLL_SPEED * direction,
                });
            }
        } else if self.pressed_button.is_none() || self.buttonpad {
            // Acceleration: slow strokes stay precise, fast flicks cross
            // the screen.
            let speed = distance / elapsed;
            let gain = TOUCHPAD_SPEED + (speed / TOUCHPAD_ACCEL).min(TOUCHPAD_ACCEL_MAX);
            frame.motion.0 += dx * gain;
            frame.motion.1 += dy * gain;
        }
    }

    fn click(&mut self, button: u32, pressed: bool, frame: &mut Frame) {
        // A physical click is never also a tap.
        self.tap = None;
        if pressed {
            let button = if self.buttonpad && self.clickfinger {
                match self.fingers {
                    2 => u32::from(BTN_RIGHT),
                    3 => u32::from(BTN_MIDDLE),
                    _ => button,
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
            buttonpad: true,
            position: (0, 0),
            last: None,
            last_motion_at: None,
            touching: false,
            fingers: 0,
            tap: None,
            pressed_button: None,
            natural_scroll: false,
            tap_to_click: true,
            clickfinger: true,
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
            ev(EV_ABS, ABS_Y, 500),
        ]
    }

    #[test]
    fn short_still_touches_tap_by_finger_count() {
        for (tool, button) in [(BTN_TOOL_FINGER, BTN_LEFT), (BTN_TOOL_DOUBLETAP, BTN_RIGHT)] {
            let mut touchpad = pad();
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
    fn preferences_turn_off_taps_and_reverse_scrolling() {
        let start = Instant::now();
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

        for (natural, sign) in [(false, 1.0), (true, -1.0)] {
            let mut touchpad = pad();
            touchpad.natural_scroll = natural;
            let mut frame = Frame::default();
            touchpad.frame(&down(BTN_TOOL_DOUBLETAP), &mut frame, false, start);
            touchpad.frame(
                &[ev(EV_ABS, ABS_Y, 600)],
                &mut frame,
                false,
                start + Duration::from_millis(16),
            );
            let InputEvent::PointerAxis { axis: 0, value } = frame.events[0] else {
                panic!("expected a vertical scroll");
            };
            assert!(value * sign > 0.0, "natural={natural} value={value}");
        }
    }

    #[test]
    fn moving_finger_points_and_does_not_tap() {
        let mut touchpad = pad();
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
    fn two_fingers_scroll_and_typing_suppresses_the_pad() {
        let mut touchpad = pad();
        let start = Instant::now();
        let mut frame = Frame::default();
        touchpad.frame(&down(BTN_TOOL_DOUBLETAP), &mut frame, false, start);
        touchpad.frame(
            &[ev(EV_ABS, ABS_Y, 600)],
            &mut frame,
            false,
            start + Duration::from_millis(16),
        );
        assert_eq!(
            frame.events,
            vec![InputEvent::PointerAxis {
                axis: 0,
                value: 10.0 * SCROLL_SPEED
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
    fn clickpad_two_finger_click_is_a_right_click() {
        let mut touchpad = pad();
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
