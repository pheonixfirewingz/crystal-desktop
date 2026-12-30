//! Deterministic startup scenarios, `--input-script` replay, and capture output.

use crate::options::Options;
use crystal_comp::desktop::{Backend, DesktopState, InputEvent, write_ppm};
use crystal_comp::inner::{InnerServer, SurfaceKind, SurfaceSnapshot};
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub(crate) const CAPTURE_SETTLE: Duration = Duration::from_millis(200);

/// Startup scenario hooks used by deterministic captures.
pub(crate) struct Scenario<'a> {
    pub(crate) options: &'a Options,
    pub(crate) applied: bool,
    pub(crate) capture: Capture,
    pub(crate) started: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Capture {
    /// Waiting for the surfaces and delay the capture needs.
    Waiting,
    /// Ready; written once the frame containing everything is composed.
    Ready,
    Done,
}

impl Scenario<'_> {
    /// Applies `--maximize-debug-app`, `--open switcher`, `--open home`, and
    /// friends once the surfaces they act on have mapped. Returns whether
    /// inner surface state changed.
    pub(crate) fn apply(
        &mut self,
        inner: &InnerServer,
        surfaces: &[SurfaceSnapshot],
        shell: bool,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        if self.applied {
            return Ok(false);
        }
        if !self.options.debug_apps.is_empty() {
            if surfaces
                .iter()
                .filter(|surface| surface.kind == SurfaceKind::Application)
                .count()
                < self.options.debug_apps.len()
            {
                return Ok(false);
            }
            // Wait until the app has drawn at the size Crystal configured.
            let configured = inner.new_window_size();
            let Some(surface) = surfaces.iter().find(|surface| {
                surface.kind == SurfaceKind::Application
                    && (self.options.debug_apps.len() > 1
                        || (surface.width, surface.height) == configured)
            }) else {
                return Ok(false);
            };
            if self.options.maximize_debug_app {
                inner.window_action(
                    surface.client_id,
                    surface.surface_id,
                    crystal_comp::inner::WindowAction::Maximize(true),
                );
            }
            if self.options.unfocus_debug_app {
                inner.clear_window_focus();
            }
            if let Some(control) = self.options.decoration_hover.as_deref() {
                let layout = crystal_renderer::DecorationLayout::for_window(
                    crystal_renderer::Rect {
                        x: surface.x,
                        y: surface.y,
                        width: surface.width,
                        height: surface.height,
                    },
                    crystal_renderer::WindowState {
                        maximized: surface.maximized && !surface.tiled,
                        tiled: surface.tiled,
                        ..crystal_renderer::WindowState::FLOATING
                    },
                );
                let rect = match control {
                    "minimize" => layout.minimize,
                    "maximize" => layout.maximize,
                    _ => layout.close,
                };
                inner.forward_input(InputEvent::PointerMotion {
                    x: f64::from(rect.x + 2),
                    y: f64::from(rect.y + 2),
                });
            }
        } else {
            let ready = !shell
                || (inner.shell_ready()
                    && surfaces
                        .iter()
                        .any(|surface| surface.kind == SurfaceKind::Wallpaper));
            if !ready {
                return Ok(false);
            }
        }
        match self.options.open_panel.as_deref() {
            Some("switcher") => inner.phone_open_switcher(),
            Some("home") => inner.phone_go_home(),
            Some("overview") => inner.open_overview(),
            _ => {}
        }
        self.applied = true;
        Ok(true)
    }

    /// Reports whether every surface the capture waits for is mapped.
    pub(crate) fn ready(
        &self,
        inner: &InnerServer,
        surfaces: &[SurfaceSnapshot],
        shell: bool,
        output_height: u32,
    ) -> bool {
        let has = |kind| surfaces.iter().any(|surface| surface.kind == kind);
        let opens_shell_panel = matches!(
            self.options.open_panel.as_deref(),
            Some("start" | "quick-settings" | "centre" | "usage")
        );
        let status_strip_ready = !inner.is_phone()
            || surfaces
                .iter()
                .any(|surface| surface.kind == SurfaceKind::Panel && surface.y == 0);
        let phone_home_dock_ready = self.options.open_panel.as_deref() != Some("home")
            || !inner.is_phone()
            || surfaces.iter().any(|surface| {
                surface.kind == SurfaceKind::Panel
                    && surface.y > 0
                    && surface.y < output_height as i32
            });
        let shell_ready = !shell
            || (has(SurfaceKind::Panel)
                && inner.shell_ready()
                && status_strip_ready
                && phone_home_dock_ready
                && (!opens_shell_panel || has(SurfaceKind::TrayPopup))
                && (!self.options.open_desktop_menu
                    || !self.options.deterministic
                    || has(SurfaceKind::Overlay))
                && ((!self.options.wait_for_notification
                    && self.options.startup_notifications.is_empty())
                    // The open centre lists notifications instead of a banner.
                    || self.options.open_panel.as_deref() == Some("centre")
                    || has(SurfaceKind::Notification)));
        let switcher_ready = !matches!(
            self.options.open_panel.as_deref(),
            Some("switcher" | "overview")
        ) || inner.switcher_scene().is_some();
        let home_ready =
            self.options.open_panel.as_deref() != Some("home") || !inner.home_bar_visible();
        let kiosk_ready = self.options.kiosk.is_none()
            || surfaces
                .iter()
                .any(|surface| surface.kind == SurfaceKind::Application && surface.fullscreen);
        self.applied
            && shell_ready
            && switcher_ready
            && home_ready
            && kiosk_ready
            && self.started.elapsed() >= self.options.capture_delay
    }

    /// Time until a pending capture's delay expires.
    pub(crate) fn timeout(&self) -> Option<Duration> {
        (self.options.capture.is_some() && self.capture == Capture::Waiting)
            .then(|| {
                self.options
                    .capture_delay
                    .saturating_sub(self.started.elapsed())
            })
            .filter(|remaining| !remaining.is_zero())
    }
}

/// `--input-script`: pointer steps replayed into the session, one per line
/// (`#` comments): `wait MS`, `move X Y`, `click [left|right]`,
/// `press [left|right]`, `release [left|right]`, `capture FILE.ppm`, `exit`. Each step waits on a real deadline.
#[derive(Default)]
pub(crate) struct InputScript {
    steps: std::collections::VecDeque<ScriptStep>,
    next_at: Option<Instant>,
    /// Modifiers held by the script's own keys (XKB bits).
    modifiers: u32,
    pub(crate) exit: bool,
}

enum ScriptStep {
    Wait(Duration),
    Move(f64, f64),
    Click(u32),
    Button(u32, bool),
    /// Touchpad scrolling down by this many pixels (negative: up).
    Scroll(f64),
    /// An evdev key code going down or up.
    Key(u32, bool),
    Capture(PathBuf),
    Exit,
}

impl InputScript {
    pub(crate) fn load(path: &std::path::Path) -> Result<Self, Box<dyn std::error::Error>> {
        let mut steps = std::collections::VecDeque::new();
        for (number, line) in std::fs::read_to_string(path)?.lines().enumerate() {
            let words: Vec<&str> = line
                .split('#')
                .next()
                .unwrap_or("")
                .split_whitespace()
                .collect();
            let step = match words.as_slice() {
                [] => continue,
                ["wait", ms] => ScriptStep::Wait(Duration::from_millis(ms.parse()?)),
                ["move", x, y] => ScriptStep::Move(x.parse()?, y.parse()?),
                ["click"] | ["click", "left"] => ScriptStep::Click(0x110),
                ["click", "right"] => ScriptStep::Click(0x111),
                ["press"] | ["press", "left"] => ScriptStep::Button(0x110, true),
                ["press", "right"] => ScriptStep::Button(0x111, true),
                ["release"] | ["release", "left"] => ScriptStep::Button(0x110, false),
                ["release", "right"] => ScriptStep::Button(0x111, false),
                ["scroll", pixels] => ScriptStep::Scroll(pixels.parse()?),
                ["key", code, "down"] => ScriptStep::Key(code.parse()?, true),
                ["key", code, "up"] => ScriptStep::Key(code.parse()?, false),
                ["capture", file] => ScriptStep::Capture(PathBuf::from(file)),
                ["exit"] => ScriptStep::Exit,
                _ => return Err(format!("input script line {}: {line}", number + 1).into()),
            };
            steps.push_back(step);
        }
        Ok(Self {
            steps,
            next_at: Some(Instant::now()),
            modifiers: 0,
            exit: false,
        })
    }

    /// Runs every step that is due. Returns whether input was injected.
    pub(crate) fn run_due<B: Backend>(
        &mut self,
        inner: &InnerServer,
        desktop: &mut DesktopState,
        backend: &mut B,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        let mut injected = false;
        while self.next_at.is_some_and(|at| Instant::now() >= at) {
            let Some(step) = self.steps.pop_front() else {
                self.next_at = None;
                break;
            };
            let mut send = |event: InputEvent| {
                inner.forward_input(event);
                desktop.handle_input(event);
                injected = true;
            };
            match step {
                ScriptStep::Wait(delay) => self.next_at = Some(Instant::now() + delay),
                ScriptStep::Move(x, y) => send(InputEvent::PointerMotion { x, y }),
                ScriptStep::Click(button) => {
                    for pressed in [true, false] {
                        send(InputEvent::PointerButton { button, pressed });
                    }
                }
                ScriptStep::Button(button, pressed) => {
                    send(InputEvent::PointerButton { button, pressed });
                }
                ScriptStep::Scroll(value) => send(InputEvent::PointerAxis {
                    axis: 0,
                    value,
                    source: crystal_sys::input::ScrollSource::Finger,
                    v120: 0,
                    inverted: false,
                }),
                ScriptStep::Key(key, pressed) => {
                    send(InputEvent::Key { key, pressed });
                    // A seat reports the modifiers after the key.
                    let bit = match key {
                        42 | 54 => 1,        // Shift
                        29 | 97 => 1 << 2,   // Ctrl
                        56 => 1 << 3,        // Alt
                        125 | 126 => 1 << 6, // Super
                        _ => 0,
                    };
                    if bit != 0 {
                        if pressed {
                            self.modifiers |= bit;
                        } else {
                            self.modifiers &= !bit;
                        }
                        send(InputEvent::Modifiers {
                            depressed: self.modifiers,
                            latched: 0,
                            locked: 0,
                            group: 0,
                        });
                    }
                }
                ScriptStep::Capture(path) => {
                    let (width, height) = backend.size();
                    write_ppm(&path, backend.framebuffer(), width, height)?;
                    println!("script captured {}", path.display());
                    for surface in inner.surfaces() {
                        println!(
                            "  client {} surface {} {:?} at {},{} {}x{} buffer {:?}{}",
                            surface.client_id,
                            surface.surface_id,
                            surface.kind,
                            surface.x,
                            surface.y,
                            surface.width,
                            surface.height,
                            surface.buffer_size,
                            if surface.dmabuf.is_some() {
                                " dma-buf"
                            } else {
                                ""
                            }
                        );
                    }
                }
                ScriptStep::Exit => {
                    self.exit = true;
                    self.next_at = None;
                }
            }
        }
        Ok(injected)
    }

    pub(crate) fn finished_exit(&self) -> bool {
        self.exit
    }

    pub(crate) fn timeout(&self) -> Option<Duration> {
        self.next_at
            .map(|at| at.saturating_duration_since(Instant::now()))
    }
}

/// Writes one frame for `crystal-capture` into its file from offset 0:
/// `[width: u32][height: u32]` then the pixels, little-endian.
pub(crate) fn write_capture(
    fd: crystal_sys::fd::OwnedFd,
    pixels: &[u32],
    width: u32,
    height: u32,
) -> std::io::Result<()> {
    use std::io::{Seek, Write};
    let mut file = std::fs::File::from(fd);
    file.seek(std::io::SeekFrom::Start(0))?;
    file.write_all(&width.to_le_bytes())?;
    file.write_all(&height.to_le_bytes())?;
    // In 64 KiB pieces: one bounded buffer, few system calls.
    let mut bytes = Vec::with_capacity(64 * 1024);
    for chunk in pixels.chunks(16 * 1024) {
        bytes.clear();
        bytes.extend(chunk.iter().flat_map(|pixel| pixel.to_le_bytes()));
        file.write_all(&bytes)?;
    }
    Ok(())
}
