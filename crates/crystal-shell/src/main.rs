//! Trusted Crystal desktop shell (`plan/ui_design_spec.md`): wallpaper,
//! taskbar, Start, Quick Settings, menus, and notification cards.
//!
//! The shell is one `crystal_ui::App` on the crystal-ui run loop: one poll
//! set (compositor socket, config inotify, kernel uevents, PulseAudio
//! subscription, the D-Bus notification waker, child exit notifiers) and
//! one retained widget tree per surface. The only timer is the clock's
//! minute boundary, plus a 160ms popover fade while one runs.

mod apps;
mod menu;
mod notify;
mod quick;
mod recent;
mod start;
mod status;
mod taskbar;
mod wallpaper;

use apps::AppEntry;
use crystal_config::{ConfigStore, ConfigWatcher, QuickSettings};
use crystal_renderer::Theme;
use crystal_sys::fd::{AsFd, FromRawFd, OwnedFd, RawFd};
use crystal_sys::net::UnixStream;
use crystal_ui::anim::{MotionPolicy, POPOVER_DURATION};
use crystal_ui::event::{Key, KeyEvent, PointerButton};
use crystal_ui::tree::Node;
use crystal_ui::{
    App, Fit, Redraw, RunOptions, Source, SourceSet, SurfaceId, SurfaceRoleSpec, SurfaceSpec,
    UpdateCx, ViewCx, WireArg,
};
use notify::Notification;
use status::Status;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub mod protocol {
    pub const CRYSTAL_SHELL_VERSION: u32 = 1;
    pub const SHELL_REQ_ACTIVATE: u16 = 0;
    pub const SHELL_REQ_MINIMIZE: u16 = 1;
    pub const SHELL_REQ_CLOSE: u16 = 2;
    pub const SHELL_REQ_MOVE_TO_WORKSPACE: u16 = 3;
    pub const SHELL_REQ_SET_MAXIMIZED: u16 = 4;
    pub const SHELL_REQ_SET_FULLSCREEN: u16 = 5;
    pub const SHELL_REQ_SET_ROLE: u16 = 6;
    pub const SHELL_REQ_RESERVE_EDGE: u16 = 7;
    pub const SHELL_REQ_READY: u16 = 8;
    pub const SHELL_REQ_SET_WORKSPACE: u16 = 9;
    pub const SHELL_REQ_SET_ACTIVE_PANEL: u16 = 10;
    pub const SHELL_REQ_SET_POSITION: u16 = 11;
    pub const SHELL_REQ_LOGOUT: u16 = 12;
    pub const SHELL_REQ_SET_LAYOUT_MODE: u16 = 13;
    pub const SHELL_REQ_SET_FLOATING: u16 = 14;

    pub const SHELL_EVT_WINDOWS_CLEAR: u16 = 0;
    pub const SHELL_EVT_WINDOW: u16 = 1;
    pub const SHELL_EVT_STATE: u16 = 2;
    pub const SHELL_EVT_OPEN_PANEL: u16 = 3;
    pub const SHELL_EVT_WINDOW_MENU: u16 = 4;

    pub const SHELL_REQUESTS: &[(u16, &str)] = &[
        (SHELL_REQ_ACTIVATE, "activate"),
        (SHELL_REQ_MINIMIZE, "minimize"),
        (SHELL_REQ_CLOSE, "close"),
        (SHELL_REQ_MOVE_TO_WORKSPACE, "move_to_workspace"),
        (SHELL_REQ_SET_MAXIMIZED, "set_maximized"),
        (SHELL_REQ_SET_FULLSCREEN, "set_fullscreen"),
        (SHELL_REQ_SET_ROLE, "set_role"),
        (SHELL_REQ_RESERVE_EDGE, "reserve_edge"),
        (SHELL_REQ_READY, "ready"),
        (SHELL_REQ_SET_WORKSPACE, "set_workspace"),
        (SHELL_REQ_SET_ACTIVE_PANEL, "set_active_panel"),
        (SHELL_REQ_SET_POSITION, "set_position"),
        (SHELL_REQ_LOGOUT, "logout"),
        (SHELL_REQ_SET_LAYOUT_MODE, "set_layout_mode"),
        (SHELL_REQ_SET_FLOATING, "set_floating"),
    ];
    pub const SHELL_EVENTS: &[(u16, &str)] = &[
        (SHELL_EVT_WINDOWS_CLEAR, "windows_clear"),
        (SHELL_EVT_WINDOW, "window"),
        (SHELL_EVT_STATE, "state"),
        (SHELL_EVT_OPEN_PANEL, "open_panel"),
        (SHELL_EVT_WINDOW_MENU, "window_menu"),
    ];

    /// `open_panel` / `set_active_panel` panel numbers.
    pub const PANEL_START: u32 = 0;
    pub const PANEL_START_SEARCH: u32 = 1;
    pub const PANEL_QUICK_SETTINGS: u32 = 2;
    pub const PANEL_CLOSE: u32 = 5;
    pub const PANEL_MENU: u32 = 6;

    /// `crystal_shell_v1` surface roles.
    pub const ROLE_WALLPAPER: u32 = 0;
    pub const ROLE_PANEL: u32 = 2;
    pub const ROLE_OVERLAY: u32 = 3;
    pub const ROLE_NOTIFICATION: u32 = 4;
    pub const ROLE_POPOVER: u32 = 5;

    /// `reserve_edge` edges.
    pub const EDGE_BOTTOM: u32 = 3;

    pub const CRYSTAL_THEME_VERSION: u32 = 1;
    pub const THEME_REQ_DESTROY: u16 = 0;
    pub const THEME_EVT_TOKENS: u16 = 0;
    pub const THEME_EVT_SURFACE_TOKENS: u16 = 1;
    pub const THEME_REQUESTS: &[(u16, &str)] = &[(THEME_REQ_DESTROY, "destroy")];
    pub const THEME_EVENTS: &[(u16, &str)] = &[
        (THEME_EVT_TOKENS, "tokens"),
        (THEME_EVT_SURFACE_TOKENS, "surface_tokens"),
    ];
}

/// Shell surfaces. The taskbar is the run loop's primary surface.
pub const TASKBAR: SurfaceId = SurfaceId::PRIMARY;
pub const WALLPAPER: SurfaceId = SurfaceId(1);
pub const START: SurfaceId = SurfaceId(2);
pub const QUICK: SurfaceId = SurfaceId(3);
pub const MENU: SurfaceId = SurfaceId(4);
pub const NOTIFY: SurfaceId = SurfaceId(5);

/// Transparent margin around floating glass for its drop shadow (offset
/// 0/12, blur 32, spread −8): 24px at the sides, 12px above, 36px below.
pub const SHADOW_SIDE: i32 = 24;
pub const SHADOW_TOP: i32 = 12;
pub const SHADOW_BOTTOM: i32 = 36;
/// Taskbar surface height: the 48px bar 8px above the bottom edge, plus
/// room above it for the bar's shadow.
pub const TASKBAR_SURFACE_HEIGHT: u32 = 72;
/// Popovers rise this far while they fade in.
const POPOVER_RISE: f32 = 8.0;

const SOURCE_CONFIG: u32 = 1;
const SOURCE_UEVENT: u32 = 2;
const SOURCE_PULSE: u32 = 3;
const SOURCE_NOTIFY: u32 = 4;
const SOURCE_CHILD: u32 = 100;
/// Children whose exit wakes the shell; more are reaped on the minute.
const MAX_WATCHED_CHILDREN: usize = 16;

/// Layout modes on the wire.
pub const LAYOUT_TILING: u32 = 0;
pub const LAYOUT_FLOATING: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub client: u64,
    pub surface: u32,
    pub workspace: u32,
    pub minimized: bool,
    pub title: String,
    pub app_id: String,
    pub floating: bool,
}

impl Window {
    pub fn id(&self) -> (u64, u32) {
        (self.client, self.surface)
    }
}

/// Quick Settings toggles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    Wifi,
    Bluetooth,
    DoNotDisturb,
    PowerSaver,
}

/// Power menu entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    Lock,
    Sleep,
    Restart,
    ShutDown,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Workspace(u32),
    WorkspaceStep(i32),
    ToggleLayout,
    StartButton,
    TaskbarApp(String),
    TaskbarNew(String),
    TaskbarMenu(String),
    StatusButton,
    ClockButton,
    Run(start::Item),
    StartPower,
    Toggle(Toggle),
    Brightness(f32),
    BrightnessDone,
    Volume(f32),
    VolumeDone,
    Layout(u32),
    OpenSettings,
    QuickPower,
    Menu(menu::Action),
    Dismiss(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Start,
    Quick,
}

/// A popover surface's fade (opacity 0–1) and the 8px rise that goes with it.
#[derive(Clone, Copy, Debug)]
struct Fade {
    from: f32,
    to: f32,
    started: Instant,
    duration: Duration,
}

impl Fade {
    fn settled(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            started: Instant::now(),
            duration: Duration::ZERO,
        }
    }

    fn value(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return self.to;
        }
        let t = (now.saturating_duration_since(self.started).as_secs_f32()
            / self.duration.as_secs_f32())
        .clamp(0.0, 1.0);
        self.from + (self.to - self.from) * crystal_ui::anim::spec_ease_out(t)
    }

    fn running(&self, now: Instant) -> bool {
        !self.duration.is_zero() && now.saturating_duration_since(self.started) < self.duration
    }

    fn retarget(&mut self, to: f32, now: Instant, duration: Duration) {
        self.from = self.value(now);
        self.to = to;
        self.started = now;
        self.duration = duration;
    }
}

/// One popover surface (Start or Quick Settings) and its motion.
struct Popover {
    id: SurfaceId,
    open: bool,
    mapped: bool,
    fade: Fade,
}

impl Popover {
    fn new(id: SurfaceId) -> Self {
        Self {
            id,
            open: false,
            mapped: false,
            fade: Fade::settled(0.0),
        }
    }
}

pub struct Shell {
    config: ConfigStore,
    config_watcher: ConfigWatcher,
    config_error: Option<String>,
    applied_quick: QuickSettings,
    deterministic: bool,
    animations_env: bool,
    system_session: bool,
    pub apps: Vec<AppEntry>,
    pub windows: Vec<Window>,
    pub focus: (u64, u32),
    pub workspace: u32,
    pub occupancy: u16,
    pub layout: u32,
    pub output: (u32, u32),
    pub status: Status,
    uevents: Option<crystal_sys::uevent::UeventSocket>,
    /// Whether uevents wake the shell. After one batch the socket leaves the
    /// poll set until the next minute, so a chatty battery driver (some
    /// report every half second) costs at most one wakeup a minute.
    uevents_armed: bool,
    pulse: Option<crystal_ui::pulse::Subscription>,
    /// Slider values while dragged (shown instead of the hardware value).
    pub dragging_brightness: Option<u8>,
    pub dragging_volume: Option<u8>,
    start_popover: Popover,
    quick_popover: Popover,
    pub start: start::StartState,
    pub menu: Option<menu::Menu>,
    pub notifications: Vec<Notification>,
    notify_mapped: bool,
    notification_rx: Option<Receiver<crystal_ui::dbus::NotificationEvent>>,
    notification_waker: Arc<crystal_sys::poll::Waker>,
    notification_thread: Option<std::thread::JoinHandle<std::io::Result<()>>>,
    children: Vec<(std::process::Child, Option<OwnedFd>)>,
    next_minute: Instant,
    /// Next popover animation frame, while one runs.
    next_frame: Option<Instant>,
    wallpaper_applied: Option<(String, (u32, u32))>,
    sent_panel: Option<(u32, bool)>,
    pending_open: Option<String>,
    pending_desktop_menu: bool,
    auto_saver_armed: bool,
}

/// The next instant the wall clock crosses a minute.
fn next_minute_boundary() -> Instant {
    let second = crystal_sys::time::local_time().map_or(0, |time| time.second.min(59));
    Instant::now() + Duration::from_secs(u64::from(60 - second))
}

fn window_args(client: u64, surface: u32) -> Vec<WireArg> {
    vec![
        WireArg::Uint(client as u32),
        WireArg::Uint((client >> 32) as u32),
        WireArg::Uint(surface),
    ]
}

impl Shell {
    pub fn config_error_text(&self) -> Option<String> {
        self.config_error.clone()
    }

    pub fn quick(&self) -> &QuickSettings {
        &self.config.current().quick
    }

    pub fn compact(&self) -> bool {
        self.output.0 > 0 && (self.output.0 as f32) < crystal_ui::event::COMPACT_MAX_WIDTH
    }

    fn animations(&self) -> bool {
        self.animations_env && self.config.current().motion_enabled()
    }

    fn motion_policy(&self) -> MotionPolicy {
        MotionPolicy {
            animations: self.animations(),
            reduce_motion: false,
            power_saver: self.quick().power_saver,
        }
    }

    pub fn panel(&self) -> Option<Panel> {
        if self.start_popover.open {
            Some(Panel::Start)
        } else if self.quick_popover.open {
            Some(Panel::Quick)
        } else {
            None
        }
    }

    /// Unread count for the clock button's badge.
    pub fn unread(&self) -> u32 {
        self.notifications.len() as u32
    }

    /// Shown brightness: the dragged value, the backlight, or the config.
    pub fn brightness(&self) -> u8 {
        self.dragging_brightness
            .or(self.status.brightness)
            .unwrap_or(self.quick().brightness)
    }

    /// Shown volume: the dragged value, the sink, or the config.
    pub fn volume(&self) -> u8 {
        self.dragging_volume
            .or(self.status.volume())
            .unwrap_or(self.quick().volume)
    }

    fn spawn(&mut self, app: &AppEntry, extra: &[&std::ffi::OsStr]) {
        match apps::launch(app, extra) {
            Ok(child) => {
                let watched = self
                    .children
                    .iter()
                    .filter(|(_, notifier)| notifier.is_some())
                    .count();
                let notifier = (watched < MAX_WATCHED_CHILDREN)
                    .then(|| crystal_sys::process::exit_notifier(&child).ok())
                    .flatten();
                self.children.push((child, notifier));
            }
            Err(error) => eprintln!("crystal-shell: failed to launch {}: {error}", app.name),
        }
    }

    fn launch_id(&mut self, id: &str, extra: &[&std::ffi::OsStr]) {
        if let Some(app) = self.apps.iter().find(|app| app.id == id).cloned() {
            self.spawn(&app, extra);
        }
    }

    fn reap_children(&mut self) {
        self.children
            .retain_mut(|(child, _)| child.try_wait().ok().flatten().is_none());
    }

    fn save_quick(&mut self, change: impl FnOnce(&mut QuickSettings)) {
        let mut config = self.config.current().clone();
        change(&mut config.quick);
        if config != *self.config.current() {
            if let Err(error) = self.config.save(config) {
                eprintln!("crystal-shell: cannot save the configuration: {error}");
            }
            self.applied_quick = self.config.current().quick;
        }
    }

    /// Applies volume and brightness that another program (Refract) wrote
    /// to the configuration.
    fn apply_quick_from_config(&mut self) {
        let quick = *self.quick();
        if quick.volume != self.applied_quick.volume
            && let Some(sink) = self.status.sink.clone()
            && let Err(error) = crystal_ui::pulse::set_volume(&sink, u32::from(quick.volume))
        {
            eprintln!("crystal-shell: failed to change volume: {error}");
        }
        if quick.brightness != self.applied_quick.brightness
            && let Err(error) = status::set_brightness(quick.brightness)
        {
            eprintln!("crystal-shell: cannot set brightness: {error}");
        }
        self.applied_quick = quick;
    }

    fn reload_config(&mut self, cx: &mut UpdateCx) {
        match self.config.reload() {
            Ok(changed) => {
                self.config_error = None;
                if changed {
                    self.apply_quick_from_config();
                    self.status.refresh_sink();
                    self.status.refresh_backlight();
                }
            }
            Err(error) => {
                self.config_error = Some(format!(
                    "{error}. The last valid configuration remains active."
                ));
            }
        }
        cx.set_motion_policy(self.motion_policy());
        self.sync_notifications(cx);
        self.sync_wallpaper(cx);
    }

    fn request(&self, cx: &mut UpdateCx, opcode: u16, args: Vec<WireArg>) {
        cx.shell_request(opcode, args);
    }

    // ── Surfaces ────────────────────────────────────────────────────────

    fn shell_spec(role: u32, size: (u32, u32), position: (i32, i32)) -> SurfaceSpec {
        SurfaceSpec {
            role: SurfaceRoleSpec::Shell { role, position },
            initial_size: size,
            argb: true,
        }
    }

    fn place_taskbar(&self, cx: &mut UpdateCx) {
        let (width, height) = self.output;
        cx.resize_surface(TASKBAR, width.max(1), TASKBAR_SURFACE_HEIGHT);
        cx.place_surface(TASKBAR, 0, height as i32 - TASKBAR_SURFACE_HEIGHT as i32);
    }

    fn sync_wallpaper(&mut self, cx: &mut UpdateCx) {
        if self.output.0 == 0 {
            return;
        }
        let wanted = (self.config.current().wallpaper.clone(), self.output);
        if self.wallpaper_applied.as_ref() == Some(&wanted) {
            return;
        }
        let (width, height) = self.output;
        let pixels = wallpaper::pixels(width, height, &wanted.0);
        cx.commit_buffer(WALLPAPER, width, height, false, pixels);
        self.wallpaper_applied = Some(wanted);
    }

    /// Where a popover's surface goes: its bottom 8px above the taskbar.
    fn popover_fit(&self, panel: Panel, rise: f32) -> Fit {
        let (width, height) = (self.output.0 as i32, self.output.1 as i32);
        let panel_width = match panel {
            Panel::Start if self.compact() => width - 16,
            Panel::Start => Theme::START_WIDTH as i32,
            Panel::Quick if self.compact() => width - 16,
            Panel::Quick => Theme::QUICK_SETTINGS_WIDTH as i32,
        };
        let x = match panel {
            Panel::Start => (width - panel_width) / 2,
            Panel::Quick => width - Theme::TASKBAR_MARGIN as i32 - panel_width,
        };
        Fit {
            x: x - SHADOW_SIDE,
            y: height - Theme::TASKBAR_RESERVE as i32 + SHADOW_BOTTOM + rise.round() as i32,
            from_bottom: true,
        }
    }

    pub fn popover_surface_width(&self, panel: Panel) -> u32 {
        let width = match panel {
            _ if self.compact() => self.output.0.saturating_sub(16),
            Panel::Start => Theme::START_WIDTH,
            Panel::Quick => Theme::QUICK_SETTINGS_WIDTH,
        };
        width + SHADOW_SIDE as u32 * 2
    }

    fn popover_mut(&mut self, panel: Panel) -> &mut Popover {
        match panel {
            Panel::Start => &mut self.start_popover,
            Panel::Quick => &mut self.quick_popover,
        }
    }

    fn set_panel(&mut self, panel: Option<Panel>, cx: &mut UpdateCx) {
        let now = Instant::now();
        let duration = if self.animations() {
            POPOVER_DURATION
        } else {
            Duration::ZERO
        };
        for which in [Panel::Start, Panel::Quick] {
            let open = panel == Some(which);
            let width = self.popover_surface_width(which);
            let popover = self.popover_mut(which);
            if popover.open == open {
                continue;
            }
            popover.open = open;
            popover
                .fade
                .retarget(if open { 1.0 } else { 0.0 }, now, duration);
            if open && !popover.mapped {
                popover.mapped = true;
                let id = popover.id;
                cx.open_surface(
                    id,
                    Self::shell_spec(protocol::ROLE_POPOVER, (width, 1), (0, 0)),
                );
            }
            if open && which == Panel::Start {
                self.start.open(self.compact());
            }
        }
        if panel.is_some() {
            self.menu = None;
        }
        self.animate_popovers(now, cx);
        self.sync_panel(cx, false);
    }

    /// Applies the popovers' current fade and rise; unmaps finished ones.
    fn animate_popovers(&mut self, now: Instant, cx: &mut UpdateCx) {
        let mut running_any = false;
        for which in [Panel::Start, Panel::Quick] {
            let popover = match which {
                Panel::Start => &self.start_popover,
                Panel::Quick => &self.quick_popover,
            };
            if !popover.mapped {
                continue;
            }
            let value = popover.fade.value(now);
            let (id, open, running) = (popover.id, popover.open, popover.fade.running(now));
            running_any |= running;
            if !open && !running {
                cx.close_surface(id);
                self.popover_mut(which).mapped = false;
                continue;
            }
            cx.set_surface_opacity(id, value);
            cx.fit_surface(id, self.popover_fit(which, (1.0 - value) * POPOVER_RISE));
        }
        self.next_frame = running_any.then(|| now + self.motion_policy().frame_interval());
    }

    /// Tells the compositor which panel is open and whether it takes the
    /// keyboard (Start's search does).
    fn sync_panel(&mut self, cx: &mut UpdateCx, force: bool) {
        let (panel, keyboard) = match (self.menu.is_some(), self.panel()) {
            (true, _) => (protocol::PANEL_MENU, false),
            (false, Some(Panel::Start)) => (protocol::PANEL_START, true),
            (false, Some(Panel::Quick)) => (protocol::PANEL_QUICK_SETTINGS, false),
            (false, None) => (protocol::PANEL_CLOSE, false),
        };
        if !force && self.sent_panel == Some((panel, keyboard)) {
            return;
        }
        self.sent_panel = Some((panel, keyboard));
        let mut args = vec![WireArg::Uint(panel)];
        args.push(if keyboard {
            WireArg::Surface(START)
        } else {
            WireArg::Uint(0)
        });
        self.request(cx, protocol::SHELL_REQ_SET_ACTIVE_PANEL, args);
    }

    fn open_menu(&mut self, menu: menu::Menu, cx: &mut UpdateCx) {
        let mapped = self.menu.is_some();
        let fit = menu.fit;
        self.menu = Some(menu);
        if !mapped {
            cx.open_surface(
                MENU,
                Self::shell_spec(
                    protocol::ROLE_OVERLAY,
                    (menu::WIDTH as u32 + SHADOW_SIDE as u32 * 2, 1),
                    (fit.x, fit.y),
                ),
            );
        }
        cx.fit_surface(MENU, fit);
        cx.invalidate_surface(MENU, Redraw::View);
        self.sync_panel(cx, false);
    }

    fn close_menu(&mut self, cx: &mut UpdateCx) {
        if self.menu.take().is_some() {
            cx.close_surface(MENU);
            self.sync_panel(cx, false);
        }
    }

    fn close_all(&mut self, cx: &mut UpdateCx) {
        self.close_menu(cx);
        self.set_panel(None, cx);
    }

    fn sync_notifications(&mut self, cx: &mut UpdateCx) {
        let visible = !self.quick().do_not_disturb
            && (!self.notifications.is_empty() || self.config_error.is_some());
        let mapped = self.notify_mapped;
        if visible && !mapped {
            self.notify_mapped = true;
            cx.open_surface(
                NOTIFY,
                Self::shell_spec(
                    protocol::ROLE_NOTIFICATION,
                    (notify::WIDTH as u32 + SHADOW_SIDE as u32 * 2, 1),
                    (0, 0),
                ),
            );
        } else if !visible && mapped {
            self.notify_mapped = false;
            cx.close_surface(NOTIFY);
        }
        if visible {
            cx.fit_surface(
                NOTIFY,
                Fit {
                    x: self.output.0 as i32 - 12 - notify::WIDTH as i32 - SHADOW_SIDE,
                    y: 12 - SHADOW_TOP,
                    from_bottom: false,
                },
            );
            cx.invalidate_surface(NOTIFY, Redraw::View);
        }
    }

    // ── Compositor events ───────────────────────────────────────────────

    fn on_state(&mut self, body: &[u8], cx: &mut UpdateCx) -> Result<()> {
        let mut reader = crystal_wayland::Reader::new(body);
        let workspace = reader.uint()?;
        let focus = (
            u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32),
            reader.uint()?,
        );
        let output = (reader.uint()?, reader.uint()?);
        let layout = reader.uint()?;
        let occupancy = reader.uint()? as u16;
        let output_changed = output != self.output;
        self.workspace = workspace;
        self.focus = focus;
        self.layout = layout;
        self.occupancy = occupancy;
        if output_changed {
            self.output = output;
            self.place_taskbar(cx);
            self.sync_wallpaper(cx);
            self.sync_notifications(cx);
            let now = Instant::now();
            self.animate_popovers(now, cx);
            if let Some(panel) = self.pending_open.take() {
                let panel = match panel.as_str() {
                    "quick-settings" => Panel::Quick,
                    _ => Panel::Start,
                };
                self.set_panel(Some(panel), cx);
            }
            if std::mem::take(&mut self.pending_desktop_menu) {
                self.open_menu(menu::desktop(self, 132, 112), cx);
            }
        }
        Ok(())
    }

    fn on_window(&mut self, body: &[u8]) -> Result<()> {
        let mut reader = crystal_wayland::Reader::new(body);
        let client = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
        let surface = reader.uint()?;
        let workspace = reader.uint()?;
        let minimized = reader.uint()? != 0;
        let title = reader.string()?.chars().take(256).collect();
        let app_id = reader.string()?.chars().take(256).collect();
        let _maximized = reader.uint()?;
        let _fullscreen = reader.uint()?;
        let floating = reader.uint()? != 0;
        if self.windows.len() < 512 {
            self.windows.push(Window {
                client,
                surface,
                workspace,
                minimized,
                title,
                app_id,
                floating,
            });
        }
        Ok(())
    }

    fn on_open_panel(&mut self, panel: u32, cx: &mut UpdateCx) {
        match panel {
            protocol::PANEL_START | protocol::PANEL_START_SEARCH => {
                self.close_menu(cx);
                if self.panel() != Some(Panel::Start) {
                    self.set_panel(Some(Panel::Start), cx);
                }
            }
            protocol::PANEL_QUICK_SETTINGS => {
                self.close_menu(cx);
                if self.panel() != Some(Panel::Quick) {
                    self.refresh_on_open();
                    self.set_panel(Some(Panel::Quick), cx);
                }
            }
            // The notification centre (step 6) and the phone switcher
            // (step 7) are not built yet; closing keeps input un-modal.
            _ => self.close_all(cx),
        }
        self.sync_panel(cx, true);
    }

    /// Values without an event source are sampled when a panel shows them.
    fn refresh_on_open(&mut self) {
        self.status.refresh_network();
        if self.pulse.is_none() {
            self.status.refresh_sink();
        }
    }

    // ── Taskbar actions ─────────────────────────────────────────────────

    pub fn taskbar_windows(&self, key: &str) -> Vec<&Window> {
        let app = self.apps.iter().find(|app| app.id == key);
        self.windows
            .iter()
            .filter(|window| match app {
                Some(app) => apps::app_for_window(&self.apps, &window.app_id)
                    .is_some_and(|found| found.id == app.id),
                None => window.app_id.to_lowercase() == key,
            })
            .collect()
    }

    fn taskbar_click(&mut self, key: &str, cx: &mut UpdateCx) {
        let windows: Vec<Window> = self.taskbar_windows(key).into_iter().cloned().collect();
        let here: Vec<&Window> = windows
            .iter()
            .filter(|window| window.workspace == self.workspace)
            .collect();
        if here.is_empty() {
            match windows.last() {
                Some(window) => {
                    self.request(
                        cx,
                        protocol::SHELL_REQ_SET_WORKSPACE,
                        vec![WireArg::Uint(window.workspace)],
                    );
                    self.request(
                        cx,
                        protocol::SHELL_REQ_ACTIVATE,
                        window_args(window.client, window.surface),
                    );
                }
                None => self.launch_id(key, &[]),
            }
            return;
        }
        let focused = here
            .iter()
            .position(|window| window.id() == self.focus && !window.minimized);
        let (opcode, target) = match focused {
            Some(index) if here.len() > 1 => {
                (protocol::SHELL_REQ_ACTIVATE, here[(index + 1) % here.len()])
            }
            Some(index) if self.layout == LAYOUT_FLOATING || here[index].floating => {
                (protocol::SHELL_REQ_MINIMIZE, here[index])
            }
            Some(_) => return,
            None => (protocol::SHELL_REQ_ACTIVATE, here[here.len() - 1]),
        };
        self.request(cx, opcode, window_args(target.client, target.surface));
    }

    fn close_app_windows(&mut self, key: &str, cx: &mut UpdateCx) {
        let targets: Vec<(u64, u32)> = self
            .taskbar_windows(key)
            .into_iter()
            .map(Window::id)
            .collect();
        for (client, surface) in targets {
            self.request(cx, protocol::SHELL_REQ_CLOSE, window_args(client, surface));
        }
    }

    fn set_layout(&mut self, mode: u32, cx: &mut UpdateCx) {
        if self.compact() {
            return;
        }
        self.layout = mode;
        self.request(
            cx,
            protocol::SHELL_REQ_SET_LAYOUT_MODE,
            vec![WireArg::Uint(mode)],
        );
    }

    fn power(&mut self, action: Power, cx: &mut UpdateCx) {
        self.close_all(cx);
        if !self.system_session {
            // A nested or headless session never acts on the machine.
            match action {
                Power::Restart | Power::ShutDown => {
                    self.request(cx, protocol::SHELL_REQ_LOGOUT, Vec::new());
                }
                Power::Lock | Power::Sleep => {
                    eprintln!("crystal-shell: lock and sleep need a system session");
                }
            }
            return;
        }
        let command: &[&str] = match action {
            Power::Lock => &["loginctl", "lock-session"],
            Power::Sleep => &["systemctl", "suspend"],
            Power::Restart => &["systemctl", "reboot"],
            Power::ShutDown => &["systemctl", "poweroff"],
        };
        match std::process::Command::new(command[0])
            .args(&command[1..])
            .spawn()
        {
            Ok(child) => {
                let notifier = crystal_sys::process::exit_notifier(&child).ok();
                self.children.push((child, notifier));
            }
            Err(error) => eprintln!("crystal-shell: {}: {error}", command.join(" ")),
        }
    }

    fn run_item(&mut self, item: start::Item, cx: &mut UpdateCx) {
        self.set_panel(None, cx);
        match item {
            start::Item::App(index) => {
                if let Some(app) = self.apps.get(index) {
                    let id = app.id.clone();
                    self.taskbar_click(&id, cx);
                }
            }
            start::Item::Recent(index) => {
                if let Some(file) = self.start.recent.get(index) {
                    let folder = file.folder_path().as_os_str().to_owned();
                    self.launch_id("crystal.lattice", &[folder.as_os_str()]);
                }
            }
            start::Item::Action(action) => match action {
                start::Action::UseTiling => self.set_layout(LAYOUT_TILING, cx),
                start::Action::UseFloating => self.set_layout(LAYOUT_FLOATING, cx),
                start::Action::ChangeWallpaper => self.launch_id("crystal.refract", &[]),
                start::Action::DoNotDisturb => {
                    self.save_quick(|quick| quick.do_not_disturb = !quick.do_not_disturb);
                    self.sync_notifications(cx);
                }
                start::Action::PowerSaver => {
                    self.save_quick(|quick| quick.power_saver = !quick.power_saver);
                    cx.set_motion_policy(self.motion_policy());
                }
            },
        }
    }

    fn power_menu(&mut self, from: Panel, cx: &mut UpdateCx) {
        let base = self.popover_fit(from, 0.0);
        let width = self.popover_surface_width(from) as i32;
        // Right-aligned with the panel, just above its footer.
        let fit = Fit {
            x: base.x + width - SHADOW_SIDE * 2 - menu::WIDTH as i32 - 12,
            y: base.y - SHADOW_BOTTOM - 48 + SHADOW_BOTTOM,
            from_bottom: true,
        };
        self.open_menu(menu::power(fit), cx);
    }

    /// Battery at 15% or less turns Power saver on once per discharge.
    fn check_auto_saver(&mut self) {
        match self.status.battery {
            Some(battery) if !battery.charging && battery.percent <= 15 => {
                if self.auto_saver_armed && !self.quick().power_saver {
                    self.save_quick(|quick| quick.power_saver = true);
                }
                self.auto_saver_armed = false;
            }
            Some(battery) if battery.charging || battery.percent > 20 => {
                self.auto_saver_armed = true;
            }
            _ => {}
        }
    }

    /// Reads every pending uevent; reports power-supply and backlight ones.
    fn drain_uevents(&mut self) -> (bool, bool) {
        let mut power = false;
        let mut backlight = false;
        if let Some(uevents) = self.uevents.as_mut() {
            loop {
                match uevents.read() {
                    Ok(Some(event)) => match event.subsystem.as_str() {
                        "power_supply" => power = true,
                        "backlight" => backlight = true,
                        _ => {}
                    },
                    Ok(None) => break,
                    Err(error) => {
                        eprintln!("crystal-shell: uevents unavailable: {error}");
                        self.uevents = None;
                        break;
                    }
                }
            }
        }
        (power, backlight)
    }

    fn refresh_device_status(&mut self, power: bool, backlight: bool) -> bool {
        let mut changed = false;
        if power {
            changed |= self.status.refresh_power();
            self.check_auto_saver();
        }
        if backlight && self.dragging_brightness.is_none() {
            changed |= self.status.refresh_backlight();
        }
        changed
    }

    fn on_start_key(&mut self, key: &KeyEvent, cx: &mut UpdateCx) -> Redraw {
        let count = self.start.items(&self.apps, self.compact()).len();
        match key.key {
            Key::Escape => {
                self.set_panel(None, cx);
            }
            Key::Enter => {
                if let Some(item) = self.start.selected_item(&self.apps, self.compact()) {
                    self.run_item(item, cx);
                }
            }
            Key::Down | Key::Right if count > 0 => {
                self.start.selection = Some(match self.start.selection {
                    Some(index) => (index + 1) % count,
                    None => 0,
                });
            }
            Key::Up | Key::Left if count > 0 => {
                self.start.selection = Some(match self.start.selection {
                    Some(index) => (index + count - 1) % count,
                    None => count - 1,
                });
            }
            Key::Backspace => self.start.backspace(),
            _ => {
                if let Some(text) = key.text {
                    self.start.type_char(text);
                }
            }
        }
        Redraw::View
    }
}

impl App for Shell {
    type Msg = Msg;

    fn view(&self, cx: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        self.view_surface(TASKBAR, cx)
    }

    fn view_surface(&self, surface: SurfaceId, _cx: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        match surface {
            START => start::view(self),
            QUICK => quick::view(self),
            MENU => menu::view(self),
            NOTIFY => notify::view(self),
            _ => taskbar::view(self),
        }
    }

    fn init(&mut self, cx: &mut UpdateCx) -> Redraw {
        cx.open_buffer_surface(
            WALLPAPER,
            SurfaceSpec {
                role: SurfaceRoleSpec::Shell {
                    role: protocol::ROLE_WALLPAPER,
                    position: (0, 0),
                },
                initial_size: (1, 1),
                argb: false,
            },
        );
        self.request(
            cx,
            protocol::SHELL_REQ_RESERVE_EDGE,
            vec![
                WireArg::Uint(protocol::EDGE_BOTTOM),
                WireArg::Uint(Theme::TASKBAR_RESERVE),
            ],
        );
        self.request(cx, protocol::SHELL_REQ_READY, Vec::new());
        cx.set_motion_policy(self.motion_policy());
        self.sync_notifications(cx);
        Redraw::None
    }

    fn update(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        let from_panel_surface = matches!(cx.surface(), START | QUICK);
        if from_panel_surface && self.menu.is_some() && !matches!(msg, Msg::Menu(_)) {
            self.close_menu(cx);
        }
        match msg {
            Msg::Workspace(index) => {
                self.request(
                    cx,
                    protocol::SHELL_REQ_SET_WORKSPACE,
                    vec![WireArg::Uint(index)],
                );
            }
            Msg::WorkspaceStep(step) => {
                let next = (self.workspace as i32 + step).clamp(0, 8) as u32;
                if next != self.workspace {
                    self.request(
                        cx,
                        protocol::SHELL_REQ_SET_WORKSPACE,
                        vec![WireArg::Uint(next)],
                    );
                }
            }
            Msg::ToggleLayout => {
                let next = if self.layout == LAYOUT_TILING {
                    LAYOUT_FLOATING
                } else {
                    LAYOUT_TILING
                };
                self.set_layout(next, cx);
            }
            Msg::StartButton => {
                let open = self.panel() == Some(Panel::Start);
                self.set_panel((!open).then_some(Panel::Start), cx);
            }
            Msg::TaskbarApp(key) => self.taskbar_click(&key, cx),
            Msg::TaskbarNew(key) => {
                self.close_menu(cx);
                self.launch_id(&key, &[]);
            }
            Msg::TaskbarMenu(key) => {
                let fit = taskbar::app_menu_fit(self, &key);
                let windows = self.taskbar_windows(&key).len();
                let launchable = self.apps.iter().any(|app| app.id == key);
                self.open_menu(menu::taskbar_app(&key, windows, launchable, fit), cx);
            }
            Msg::StatusButton => {
                let open = self.panel() == Some(Panel::Quick);
                if !open {
                    self.refresh_on_open();
                }
                self.set_panel((!open).then_some(Panel::Quick), cx);
            }
            Msg::ClockButton => {
                // The notification centre arrives in step 6.
            }
            Msg::Run(item) => self.run_item(item, cx),
            Msg::StartPower => self.power_menu(Panel::Start, cx),
            Msg::QuickPower => self.power_menu(Panel::Quick, cx),
            Msg::Toggle(toggle) => {
                self.save_quick(|quick| match toggle {
                    Toggle::Wifi => quick.wifi = !quick.wifi,
                    Toggle::Bluetooth => quick.bluetooth = !quick.bluetooth,
                    Toggle::DoNotDisturb => quick.do_not_disturb = !quick.do_not_disturb,
                    Toggle::PowerSaver => quick.power_saver = !quick.power_saver,
                });
                cx.set_motion_policy(self.motion_policy());
                self.sync_notifications(cx);
            }
            Msg::Brightness(fraction) => {
                let min = f32::from(crystal_config::MIN_BRIGHTNESS);
                let percent = (min + fraction * (100.0 - min)).round() as u8;
                if self.dragging_brightness != Some(percent) {
                    self.dragging_brightness = Some(percent);
                    if let Err(error) = status::set_brightness(percent) {
                        eprintln!("crystal-shell: cannot set brightness: {error}");
                    }
                }
            }
            Msg::BrightnessDone => {
                if let Some(percent) = self.dragging_brightness.take() {
                    self.status.refresh_backlight();
                    self.save_quick(|quick| quick.brightness = percent);
                }
            }
            Msg::Volume(fraction) => {
                let percent = (fraction * 100.0).round() as u8;
                if self.dragging_volume != Some(percent) {
                    self.dragging_volume = Some(percent);
                    if let Some(sink) = self.status.sink.clone()
                        && let Err(error) = crystal_ui::pulse::set_volume(&sink, u32::from(percent))
                    {
                        eprintln!("crystal-shell: failed to change volume: {error}");
                    }
                }
            }
            Msg::VolumeDone => {
                if let Some(percent) = self.dragging_volume.take() {
                    if self.pulse.is_none() {
                        self.status.refresh_sink();
                    }
                    self.save_quick(|quick| quick.volume = percent);
                }
            }
            Msg::Layout(mode) => self.set_layout(mode, cx),
            Msg::OpenSettings => {
                self.set_panel(None, cx);
                self.launch_id("crystal.refract", &[]);
            }
            Msg::Menu(action) => {
                self.close_menu(cx);
                match action {
                    menu::Action::Power(power) => self.power(power, cx),
                    menu::Action::Launch(id) => {
                        self.close_all(cx);
                        self.launch_id(id, &[]);
                    }
                    menu::Action::NewWindow(key) => self.launch_id(&key, &[]),
                    menu::Action::CloseWindows(key) => self.close_app_windows(&key, cx),
                    menu::Action::Layout(mode) => self.set_layout(mode, cx),
                }
            }
            Msg::Dismiss(id) => {
                if id == notify::CONFIG_ERROR {
                    self.config_error = None;
                } else {
                    self.notifications
                        .retain(|notification| notification.id != id);
                }
                self.sync_notifications(cx);
            }
        }
        Redraw::View
    }

    fn on_buffer_press(
        &mut self,
        surface: SurfaceId,
        button: PointerButton,
        x: f32,
        y: f32,
        cx: &mut UpdateCx,
    ) -> Redraw {
        if surface == WALLPAPER && button == PointerButton::Right {
            let menu = menu::desktop(self, x as i32, y as i32);
            self.open_menu(menu, cx);
            return Redraw::View;
        }
        Redraw::None
    }

    fn on_protocol(&mut self, opcode: u16, body: &[u8], cx: &mut UpdateCx) -> Redraw {
        let result = match opcode {
            protocol::SHELL_EVT_WINDOWS_CLEAR => {
                self.windows.clear();
                Ok(())
            }
            protocol::SHELL_EVT_WINDOW => self.on_window(body),
            protocol::SHELL_EVT_STATE => self.on_state(body, cx),
            protocol::SHELL_EVT_OPEN_PANEL => crystal_wayland::Reader::new(body)
                .uint()
                .map(|panel| self.on_open_panel(panel, cx))
                .map_err(Into::into),
            // The window menu is drawn by step 9.
            _ => Ok(()),
        };
        if let Err(error) = result {
            eprintln!("crystal-shell: invalid crystal_shell_v1 event: {error}");
        }
        if opcode == protocol::SHELL_EVT_STATE {
            Redraw::View
        } else {
            Redraw::None
        }
    }

    fn on_key(&mut self, surface: SurfaceId, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        if !key.pressed {
            return None;
        }
        if self.menu.is_some() && key.key == Key::Escape {
            self.close_menu(cx);
            return Some(Redraw::View);
        }
        if surface == START && self.panel() == Some(Panel::Start) {
            let redraw = self.on_start_key(key, cx);
            cx.invalidate_surface(START, redraw);
            return Some(Redraw::None);
        }
        None
    }

    fn sources(&self) -> SourceSet<'_> {
        let mut sources = SourceSet::new();
        sources.push(Source::new(SOURCE_CONFIG, self.config_watcher.as_fd()));
        sources.push(Source::new(SOURCE_NOTIFY, self.notification_waker.as_fd()));
        if let Some(uevents) = self.uevents.as_ref().filter(|_| self.uevents_armed) {
            sources.push(Source::new(SOURCE_UEVENT, uevents.as_fd()));
        }
        if let Some(pulse) = &self.pulse {
            sources.push(Source::new(SOURCE_PULSE, pulse.as_fd()));
        }
        for (index, (_, notifier)) in self.children.iter().enumerate() {
            if let Some(notifier) = notifier {
                sources.push(Source::new(SOURCE_CHILD + index as u32, notifier.as_fd()));
            }
        }
        sources
    }

    fn on_source(&mut self, source_id: u32, cx: &mut UpdateCx) -> Redraw {
        match source_id {
            SOURCE_CONFIG => {
                match self.config_watcher.changed() {
                    Ok(true) => self.reload_config(cx),
                    Ok(false) => return Redraw::None,
                    Err(error) => eprintln!("crystal-shell: config watch failed: {error}"),
                }
                Redraw::View
            }
            SOURCE_UEVENT => {
                let (power, backlight) = self.drain_uevents();
                if power || backlight {
                    self.uevents_armed = false;
                }
                if self.refresh_device_status(power, backlight) {
                    Redraw::View
                } else {
                    Redraw::None
                }
            }
            SOURCE_PULSE => {
                let event = self.pulse.as_mut().map(|pulse| pulse.drain());
                match event {
                    Some(Ok(true)) if self.dragging_volume.is_none() => {
                        if self.status.refresh_sink() {
                            return Redraw::View;
                        }
                    }
                    Some(Err(_)) => {
                        // The server went away; retry on the next minute.
                        self.pulse = None;
                        self.status.sink = None;
                        return Redraw::View;
                    }
                    _ => {}
                }
                Redraw::None
            }
            SOURCE_NOTIFY => {
                self.notification_waker.drain();
                let mut changed = false;
                if let Some(receiver) = &self.notification_rx {
                    while let Ok(event) = receiver.try_recv() {
                        notify::apply(&mut self.notifications, event);
                        changed = true;
                    }
                }
                if self
                    .notification_thread
                    .as_ref()
                    .is_some_and(|thread| thread.is_finished())
                    && let Some(thread) = self.notification_thread.take()
                    && let Ok(Err(error)) = thread.join()
                {
                    eprintln!("crystal-shell: notification service unavailable: {error}");
                }
                if changed {
                    self.sync_notifications(cx);
                }
                Redraw::None
            }
            id if id >= SOURCE_CHILD => {
                self.reap_children();
                Redraw::None
            }
            _ => Redraw::None,
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        Some(
            self.next_frame
                .map_or(self.next_minute, |frame| frame.min(self.next_minute)),
        )
    }

    fn on_deadline(&mut self, now: Instant, cx: &mut UpdateCx) -> Redraw {
        if self.next_frame.is_some_and(|frame| now >= frame) {
            self.animate_popovers(now, cx);
        }
        if now < self.next_minute {
            return Redraw::None;
        }
        self.next_minute = next_minute_boundary();
        self.reap_children();
        let mut changed = self.status.refresh_clock();
        // No event source for these: sample once a minute, on the minute.
        changed |= self.status.refresh_network();
        if self.uevents.is_some() {
            // Catch up on what arrived while uevents were disarmed.
            let (power, backlight) = self.drain_uevents();
            let rearm = !self.uevents_armed;
            changed |= self.refresh_device_status(power || rearm, backlight || rearm);
            self.uevents_armed = true;
        } else {
            changed |= self.status.refresh_power();
            changed |= self.status.refresh_backlight();
        }
        if self.pulse.is_none() && !self.deterministic {
            self.pulse = crystal_ui::pulse::Subscription::connect().ok();
            changed |= self.status.refresh_sink();
        }
        self.check_auto_saver();
        if changed {
            cx.invalidate_surface(TASKBAR, Redraw::View);
            cx.invalidate_surface(QUICK, Redraw::View);
        }
        Redraw::None
    }
}

fn main() -> Result<()> {
    let fd: RawFd = std::env::var("CRYSTAL_SHELL_FD")?.parse()?;
    // SAFETY: crystal-comp passes unique ownership of this inherited descriptor.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    let deterministic = std::env::var_os("CRYSTAL_DETERMINISTIC").is_some();
    let apps = apps::discover_apps();
    eprintln!("crystal-shell: discovered {} applications", apps.len());
    let (config, config_error) = ConfigStore::open_resilient(crystal_config::config_path()?)?;
    let config_watcher = ConfigWatcher::new(config.path())?;
    let notification_waker = Arc::new(crystal_sys::poll::Waker::new()?);
    let (notification_tx, notification_rx) = std::sync::mpsc::channel();
    let notification_thread = (!deterministic).then(|| {
        crystal_ui::dbus::spawn_notification_service(
            notification_tx,
            Arc::clone(&notification_waker),
        )
    });
    let applied_quick = config.current().quick;
    let shell = Shell {
        config,
        config_watcher,
        config_error,
        applied_quick,
        deterministic,
        animations_env: std::env::var_os("CRYSTAL_DISABLE_ANIMATIONS").is_none(),
        system_session: std::env::var_os("CRYSTAL_SYSTEM_SESSION").is_some(),
        apps,
        windows: Vec::new(),
        focus: (0, 0),
        workspace: 0,
        occupancy: 0,
        layout: LAYOUT_TILING,
        output: (0, 0),
        status: Status::read(),
        uevents: (!deterministic)
            .then(|| crystal_sys::uevent::UeventSocket::open().ok())
            .flatten(),
        uevents_armed: true,
        pulse: (!deterministic)
            .then(|| crystal_ui::pulse::Subscription::connect().ok())
            .flatten(),
        dragging_brightness: None,
        dragging_volume: None,
        start_popover: Popover::new(START),
        quick_popover: Popover::new(QUICK),
        start: start::StartState::default(),
        menu: None,
        notifications: notify::startup_notifications(),
        notify_mapped: false,
        notification_rx: Some(notification_rx),
        notification_waker,
        notification_thread,
        children: Vec::new(),
        next_minute: next_minute_boundary(),
        next_frame: None,
        wallpaper_applied: None,
        sent_panel: None,
        pending_open: std::env::var("CRYSTAL_OPEN_PANEL").ok(),
        pending_desktop_menu: std::env::var_os("CRYSTAL_OPEN_DESKTOP_MENU").is_some(),
        auto_saver_armed: true,
    };
    let options = RunOptions {
        stream: Some(Arc::new(stream)),
        ..RunOptions::default()
    };
    crystal_ui::run_with_options(
        Shell::shell_spec(protocol::ROLE_PANEL, (1, TASKBAR_SURFACE_HEIGHT), (0, 0)),
        options,
        shell,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
