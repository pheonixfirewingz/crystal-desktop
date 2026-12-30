//! Touchscreens and drawing tablets: native `wl_touch` and tablet tools
//! where a client takes them, pointer emulation everywhere else.

use crystal_comp::desktop::InputEvent;
use crystal_comp::inner::InnerServer;
use crystal_sys::input::{Gesture, TabletAxes, TabletEvent, TabletTool};
use std::collections::VecDeque;

/// `BTN_LEFT`, which a touch or a pen tip on anything else becomes.
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
/// The pen's barrel buttons, which emulate the right and middle buttons.
const BTN_STYLUS: u32 = 0x14b;
const BTN_STYLUS2: u32 = 0x14c;
/// Touch points a client is told about at once.
const MAX_NATIVE: usize = 16;
/// Tablet tools in range at once.
const MAX_TOOLS: usize = 32;

/// A tablet tool in range.
struct Tool {
    tool: TabletTool,
    device: u32,
    /// The window under it takes tablet input.
    native: bool,
    down: bool,
}

/// Splits touch events between clients and pointer emulation.
#[derive(Default)]
pub struct TouchInput {
    /// The finger driving the emulated pointer.
    emulating: Option<i32>,
    /// Fingers clients see as `wl_touch` points.
    native: Vec<i32>,
    /// A native point changed since the last `wl_touch.frame`.
    frame_pending: bool,
    /// Events to handle before polling the backend again.
    queued: VecDeque<InputEvent>,
    tools: Vec<Tool>,
    /// Where a native tablet tool moved the cursor (backend coordinates).
    cursor: Option<(f64, f64)>,
}

impl TouchInput {
    /// A finger is down, natively or as the pointer: it finishes there
    /// before the screen reader takes the touchscreen.
    pub fn busy(&self) -> bool {
        self.emulating.is_some() || !self.native.is_empty()
    }

    /// The next queued emulated event.
    pub fn pop(&mut self) -> Option<InputEvent> {
        self.queued.pop_front()
    }

    /// Where a tablet tool clients see natively put the cursor since the
    /// last call, in backend coordinates.
    pub fn take_cursor(&mut self) -> Option<(f64, f64)> {
        self.cursor.take()
    }

    /// What `event` (backend coordinates) becomes: `None` when it was
    /// consumed or queued. Touch positions and gesture deltas go to
    /// clients in logical coordinates; emulated pointer events stay in
    /// backend coordinates like real ones.
    pub fn translate(
        &mut self,
        event: InputEvent,
        inner: &InnerServer,
        locked: bool,
        scale_120: u32,
    ) -> Option<InputEvent> {
        let inv = 120.0 / f64::from(scale_120.max(1));
        // A lock taking over mid-touch ends what clients were shown.
        if locked && !self.native.is_empty() {
            self.native.clear();
            self.frame_pending = false;
            inner.forward_input(InputEvent::TouchCancel);
        }
        if locked {
            for tool in self.tools.iter_mut().filter(|tool| tool.native) {
                tool.native = false;
                tool.down = false;
                inner.forward_input(InputEvent::Tablet(leave(tool)));
            }
        }
        match event {
            InputEvent::TouchDown { id, x, y } => {
                if self.emulating.is_some() {
                    return None;
                }
                if locked || (self.native.is_empty() && !inner.wants_touch(x * inv, y * inv)) {
                    self.emulating = Some(id);
                    self.queued.push_back(InputEvent::PointerButton {
                        button: BTN_LEFT,
                        pressed: true,
                    });
                    return Some(InputEvent::PointerMotion { x, y });
                }
                if self.native.len() >= MAX_NATIVE || self.native.contains(&id) {
                    return None;
                }
                self.native.push(id);
                self.frame_pending = true;
                Some(InputEvent::TouchDown {
                    id,
                    x: x * inv,
                    y: y * inv,
                })
            }
            InputEvent::TouchMotion { id, x, y } => {
                if self.emulating == Some(id) {
                    return Some(InputEvent::PointerMotion { x, y });
                }
                self.native.contains(&id).then(|| {
                    self.frame_pending = true;
                    InputEvent::TouchMotion {
                        id,
                        x: x * inv,
                        y: y * inv,
                    }
                })
            }
            InputEvent::TouchUp { id } => {
                if self.emulating == Some(id) {
                    self.emulating = None;
                    return Some(InputEvent::PointerButton {
                        button: BTN_LEFT,
                        pressed: false,
                    });
                }
                let index = self.native.iter().position(|&native| native == id)?;
                self.native.swap_remove(index);
                self.frame_pending = true;
                Some(InputEvent::TouchUp { id })
            }
            InputEvent::TouchFrame => {
                std::mem::take(&mut self.frame_pending).then_some(InputEvent::TouchFrame)
            }
            InputEvent::TouchCancel => {
                self.frame_pending = false;
                if self.emulating.take().is_some() {
                    self.queued.push_back(InputEvent::PointerButton {
                        button: BTN_LEFT,
                        pressed: false,
                    });
                }
                if self.native.is_empty() {
                    return self.queued.pop_front();
                }
                self.native.clear();
                Some(InputEvent::TouchCancel)
            }
            InputEvent::Gesture(gesture) => Some(InputEvent::Gesture(match gesture {
                Gesture::SwipeUpdate { dx, dy } => Gesture::SwipeUpdate {
                    dx: dx * inv,
                    dy: dy * inv,
                },
                Gesture::PinchUpdate {
                    dx,
                    dy,
                    scale,
                    rotation,
                } => Gesture::PinchUpdate {
                    dx: dx * inv,
                    dy: dy * inv,
                    scale,
                    rotation,
                },
                gesture => gesture,
            })),
            InputEvent::Tablet(event) => self.tablet(event, inner, locked, inv),
            event => Some(event),
        }
    }

    fn tablet(
        &mut self,
        event: TabletEvent,
        inner: &InnerServer,
        locked: bool,
        inv: f64,
    ) -> Option<InputEvent> {
        let logical = |mut axes: TabletAxes| {
            axes.x *= inv;
            axes.y *= inv;
            axes
        };
        let (device, tool, axes) = match event {
            TabletEvent::Added { .. } | TabletEvent::Removed { .. } => {
                if let TabletEvent::Removed { device } = event {
                    self.tools.retain(|tool| tool.device != device);
                }
                return Some(InputEvent::Tablet(event));
            }
            TabletEvent::Button {
                tool,
                button,
                pressed,
                ..
            } => {
                let known = self.tools.iter().find(|known| known.tool.id == tool.id)?;
                if known.native {
                    return Some(InputEvent::Tablet(event));
                }
                let button = match button {
                    BTN_STYLUS => BTN_RIGHT,
                    BTN_STYLUS2 => BTN_MIDDLE,
                    button => button,
                };
                return Some(InputEvent::PointerButton { button, pressed });
            }
            TabletEvent::Proximity {
                tool,
                entered: false,
                axes,
                ..
            } => {
                let index = self
                    .tools
                    .iter()
                    .position(|known| known.tool.id == tool.id)?;
                let known = self.tools.swap_remove(index);
                if known.native {
                    return Some(InputEvent::Tablet(leave(&known)));
                }
                self.queued
                    .extend(known.down.then_some(InputEvent::PointerButton {
                        button: BTN_LEFT,
                        pressed: false,
                    }));
                return Some(InputEvent::PointerMotion {
                    x: axes.x,
                    y: axes.y,
                });
            }
            TabletEvent::Proximity {
                device, tool, axes, ..
            }
            | TabletEvent::Axis { device, tool, axes }
            | TabletEvent::Tip {
                device, tool, axes, ..
            } => (device, tool, axes),
        };
        let index = match self.tools.iter().position(|known| known.tool.id == tool.id) {
            Some(index) => index,
            None if self.tools.len() < MAX_TOOLS => {
                self.tools.push(Tool {
                    tool,
                    device,
                    native: false,
                    down: false,
                });
                self.tools.len() - 1
            }
            None => return None,
        };
        let known = &mut self.tools[index];
        // The window under the tool decides, except while the tip is down.
        let was_native = known.native;
        if !known.down {
            known.native = !locked && inner.wants_tablet(axes.x * inv, axes.y * inv);
        }
        if let TabletEvent::Tip { down, .. } = event {
            known.down = down;
        }
        if known.native {
            self.cursor = Some((axes.x, axes.y));
            return Some(InputEvent::Tablet(match event {
                // Coming from a pointer-driven window: in range anew.
                _ if !was_native => TabletEvent::Proximity {
                    device,
                    tool,
                    entered: true,
                    axes: logical(axes),
                },
                TabletEvent::Tip { down, .. } => TabletEvent::Tip {
                    device,
                    tool,
                    down,
                    axes: logical(axes),
                },
                _ => TabletEvent::Axis {
                    device,
                    tool,
                    axes: logical(axes),
                },
            }));
        }
        if was_native {
            inner.forward_input(InputEvent::Tablet(leave(known)));
        }
        if let TabletEvent::Tip { down, .. } = event {
            self.queued.push_back(InputEvent::PointerButton {
                button: BTN_LEFT,
                pressed: down,
            });
        }
        Some(InputEvent::PointerMotion {
            x: axes.x,
            y: axes.y,
        })
    }
}

/// `tool` leaving the clients that see it natively.
fn leave(tool: &Tool) -> TabletEvent {
    TabletEvent::Proximity {
        device: tool.device,
        tool: tool.tool,
        entered: false,
        axes: TabletAxes::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystal_sys::input::TabletToolKind;

    fn drain(input: &mut TouchInput, first: Option<InputEvent>) -> Vec<InputEvent> {
        first
            .into_iter()
            .chain(std::iter::from_fn(|| input.pop()))
            .collect()
    }

    #[test]
    fn touches_and_pens_away_from_aware_windows_are_a_pointer() {
        let dir = std::env::temp_dir().join(format!("crystal-touch-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let inner = InnerServer::start(&dir).unwrap();
        let mut input = TouchInput::default();
        let press = |pressed| InputEvent::PointerButton {
            button: BTN_LEFT,
            pressed,
        };
        let feed = |input: &mut TouchInput, event, locked| {
            let first = input.translate(event, &inner, locked, 240);
            drain(input, first)
        };

        // The first finger is the pointer, in backend pixels; others are
        // ignored until it lifts.
        let down = InputEvent::TouchDown {
            id: 1,
            x: 40.0,
            y: 20.0,
        };
        let motion = InputEvent::PointerMotion { x: 40.0, y: 20.0 };
        assert_eq!(feed(&mut input, down, false), [motion, press(true)]);
        let other = InputEvent::TouchDown {
            id: 2,
            x: 9.0,
            y: 9.0,
        };
        assert!(feed(&mut input, other, false).is_empty());
        assert!(feed(&mut input, InputEvent::TouchFrame, false).is_empty());
        let moved = InputEvent::TouchMotion {
            id: 1,
            x: 42.0,
            y: 20.0,
        };
        assert_eq!(
            feed(&mut input, moved, false),
            [InputEvent::PointerMotion { x: 42.0, y: 20.0 }]
        );
        let up = InputEvent::TouchUp { id: 1 };
        assert_eq!(feed(&mut input, up, false), [press(false)]);
        // A cancel mid-touch lets the button go.
        assert_eq!(feed(&mut input, down, false), [motion, press(true)]);
        assert_eq!(
            feed(&mut input, InputEvent::TouchCancel, false),
            [press(false)]
        );

        let tool = TabletTool {
            id: 7,
            kind: TabletToolKind::Pen,
            serial: 0,
            hardware_id: 0,
            axes: 0,
        };
        let axes = TabletAxes {
            x: 10.0,
            y: 30.0,
            ..TabletAxes::default()
        };
        let pen = InputEvent::PointerMotion { x: 10.0, y: 30.0 };
        let tablet = |event| InputEvent::Tablet(event);
        let near = tablet(TabletEvent::Proximity {
            device: 0,
            tool,
            entered: true,
            axes,
        });
        assert_eq!(feed(&mut input, near, false), [pen]);
        let tip = tablet(TabletEvent::Tip {
            device: 0,
            tool,
            down: true,
            axes,
        });
        assert_eq!(feed(&mut input, tip, false), [pen, press(true)]);
        let barrel = tablet(TabletEvent::Button {
            device: 0,
            tool,
            button: BTN_STYLUS,
            pressed: true,
        });
        assert_eq!(
            feed(&mut input, barrel, false),
            [InputEvent::PointerButton {
                button: BTN_RIGHT,
                pressed: true
            }]
        );
        // Leaving range with the tip down lets the button go.
        let away = tablet(TabletEvent::Proximity {
            device: 0,
            tool,
            entered: false,
            axes,
        });
        assert_eq!(feed(&mut input, away, true), [pen, press(false)]);
        assert!(input.take_cursor().is_none());
        drop(inner);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
