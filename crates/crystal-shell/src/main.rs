//! Trusted Crystal desktop shell: wallpaper, top bar, dock, start menu,
//! popovers, and notifications (`plan/ui_design_spec.md`).
//!
//! Every surface is rendered by its module from one immutable [`View`] and
//! committed only when marked dirty, so an idle desktop commits nothing.

mod apps;
mod bar;
mod dock;
mod notify;
mod popover;
mod pulse;
mod start;
mod status;
mod ui;
mod wallpaper;

use apps::AppEntry;
use crystal_renderer::{Theme, ThemeWire, Tokens};
use crystal_sys::fd::{AsFd, FromRawFd, RawFd};
use crystal_sys::net::UnixStream;
use crystal_sys::poll::PollFd;
use crystal_wayland::{Arguments, Connection, Reader};
use notify::Notification;
use status::PanelStatus;
use std::collections::HashMap;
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
    pub const SHELL_REQ_TOGGLE_START: u16 = 10;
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
        (SHELL_REQ_TOGGLE_START, "toggle_start"),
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

const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const SYNC: u32 = 3;
const SHELL: u32 = 4;
const COMPOSITOR: u32 = 5;
const SHM: u32 = 6;
const SEAT: u32 = 7;
const POINTER: u32 = 8;
const WALLPAPER: u32 = 9;
const BAR: u32 = 10;
const DOCK: u32 = 11;
const START: u32 = 12;
const NOTIFY: u32 = 13;
const POPOVER: u32 = 14;
const CRYSTAL_THEME: u32 = 15;
const FIRST_DYNAMIC_ID: u32 = 32;

/// `crystal_shell_v1` surface roles.
const ROLE_WALLPAPER: u32 = 0;
const ROLE_PANEL: u32 = 2;
const ROLE_OVERLAY: u32 = 3;
const ROLE_NOTIFICATION: u32 = 4;
const ROLE_POPOVER: u32 = 5;

/// `crystal_shell_v1` requests.
const REQUEST_ACTIVATE: u16 = protocol::SHELL_REQ_ACTIVATE;
const REQUEST_MINIMIZE: u16 = protocol::SHELL_REQ_MINIMIZE;
const REQUEST_ROLE: u16 = protocol::SHELL_REQ_SET_ROLE;
const REQUEST_RESERVE: u16 = protocol::SHELL_REQ_RESERVE_EDGE;
const REQUEST_READY: u16 = protocol::SHELL_REQ_READY;
const REQUEST_WORKSPACE: u16 = protocol::SHELL_REQ_SET_WORKSPACE;
const REQUEST_TOGGLE_START: u16 = protocol::SHELL_REQ_TOGGLE_START;
const REQUEST_POSITION: u16 = protocol::SHELL_REQ_SET_POSITION;
const REQUEST_LOGOUT: u16 = protocol::SHELL_REQ_LOGOUT;

const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const START_FADE: Duration = Duration::from_millis(160);

#[derive(Debug)]
pub struct Window {
    pub client: u64,
    pub surface: u32,
    pub workspace: u32,
    pub minimized: bool,
    pub title: String,
    pub app_id: String,
}

/// Everything a surface needs to render.
pub struct View<'a> {
    pub tokens: Tokens,
    pub blur: bool,
    pub output: (u32, u32),
    pub workspace: u32,
    pub focus: (u64, u32),
    pub windows: &'a [Window],
    pub apps: &'a [AppEntry],
    pub status: &'a PanelStatus,
}

impl View<'_> {
    /// Apps pinned to the dock: Crystal's own apps.
    pub fn pinned(&self) -> Vec<usize> {
        self.apps
            .iter()
            .enumerate()
            .filter(|(_, app)| app.id.starts_with("crystal."))
            .map(|(index, _)| index)
            .collect()
    }

    /// The focused window's app name (or title), or "Desktop".
    pub fn focused_name(&self) -> String {
        self.windows
            .iter()
            .find(|window| (window.client, window.surface) == self.focus)
            .map_or_else(
                || "Desktop".into(),
                |window| {
                    apps::app_for_window(self.apps, &window.app_id)
                        .map_or_else(|| window.title.clone(), |app| app.name.clone())
                },
            )
    }
}

/// A timed, reversible opacity transition.
#[derive(Clone, Debug)]
struct Fade {
    from: f32,
    target: bool,
    started: Instant,
    duration: Duration,
}

impl Fade {
    fn settled(visible: bool) -> Self {
        Self {
            from: if visible { 1.0 } else { 0.0 },
            target: visible,
            started: Instant::now(),
            duration: Duration::ZERO,
        }
    }

    fn value(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return if self.target { 1.0 } else { 0.0 };
        }
        let progress = (now.saturating_duration_since(self.started).as_secs_f32()
            / self.duration.as_secs_f32())
        .clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - progress).powi(3);
        let target = if self.target { 1.0 } else { 0.0 };
        self.from + (target - self.from) * eased
    }

    fn set_target(&mut self, visible: bool, now: Instant, duration: Duration) {
        if self.target != visible {
            self.from = self.value(now);
            self.target = visible;
            self.started = now;
            self.duration = duration;
        }
    }

    fn animating(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) < self.duration
    }
}

#[derive(Default)]
struct Dirty {
    wallpaper: bool,
    bar: bool,
    dock: bool,
    start: bool,
    popover: bool,
    notify: bool,
}

impl Dirty {
    fn all() -> Self {
        Self {
            wallpaper: true,
            bar: true,
            dock: true,
            start: true,
            popover: true,
            notify: true,
        }
    }
}

struct Shell {
    connection: Connection,
    next_id: u32,
    buffers: std::collections::HashSet<u32>,
    config: crystal_config::ConfigStore,
    tokens: Tokens,
    surface_tokens: HashMap<u32, Tokens>,
    crystal_theme: bool,
    applied_wallpaper: String,
    blur: bool,
    animations: bool,
    apps: Vec<AppEntry>,
    windows: Vec<Window>,
    focus: (u64, u32),
    workspace: u32,
    output: (u32, u32),
    status: PanelStatus,
    brightness: Option<u8>,
    notifications: Vec<Notification>,
    start_visible: bool,
    query: String,
    selection: usize,
    activation: u64,
    start_fade: Fade,
    start_mapped: bool,
    popover: Option<popover::Kind>,
    popover_mapped: bool,
    notify_mapped: bool,
    pointer: (u32, i32, i32),
    hover_bar: Option<bar::Hit>,
    hover_dock: Option<usize>,
    hover_start: Option<start::Hit>,
    hover_popover: Option<popover::Hit>,
    dirty: Dirty,
    children: Vec<std::process::Child>,
    pending_desktop_menu: bool,
}

impl Shell {
    fn tokens_for(&self, surface: u32) -> Tokens {
        self.surface_tokens
            .get(&surface)
            .copied()
            .unwrap_or(self.tokens)
    }

    fn view_for(&self, surface: u32) -> View<'_> {
        View {
            tokens: self.tokens_for(surface),
            blur: self.blur,
            output: self.output,
            workspace: self.workspace,
            focus: self.focus,
            windows: &self.windows,
            apps: &self.apps,
            status: &self.status,
        }
    }

    fn view(&self) -> View<'_> {
        self.view_for(BAR)
    }

    fn apply_config(&mut self) {
        let config = self.config.current();
        let next_blur = config.blur > 0 && std::env::var_os("CRYSTAL_NO_BLUR").is_none();
        let wallpaper_changed = config.wallpaper != self.applied_wallpaper;
        let blur_changed = next_blur != self.blur;
        self.blur = next_blur;
        self.animations =
            config.animations && std::env::var_os("CRYSTAL_DISABLE_ANIMATIONS").is_none();
        if wallpaper_changed {
            self.dirty.wallpaper = true;
        }
        if blur_changed {
            self.dirty.bar = true;
            self.dirty.dock = true;
            self.dirty.start = true;
            self.dirty.popover = true;
            self.dirty.notify = true;
        }
    }

    fn matches(&self) -> Vec<&AppEntry> {
        apps::matching_apps(&self.apps, &self.query)
    }

    fn start_app(&mut self, app: &AppEntry) {
        match apps::launch(app) {
            Ok(child) => self.children.push(child),
            Err(error) => eprintln!("crystal-shell: failed to launch {}: {error}", app.name),
        }
    }

    fn start_builtin(&mut self, id: &str) {
        if let Some(app) = self.apps.iter().find(|app| app.id == id).cloned() {
            self.start_app(&app);
        }
    }

    fn request(&mut self, opcode: u16, arguments: Arguments) -> Result<()> {
        Ok(self.connection.send(SHELL, opcode, arguments)?)
    }

    fn window_request(&mut self, opcode: u16, client: u64, surface: u32) -> Result<()> {
        self.request(
            opcode,
            Arguments::new()
                .uint(client as u32)
                .uint((client >> 32) as u32)
                .uint(surface),
        )
    }

    fn set_popover(&mut self, popover: Option<popover::Kind>) {
        if self.popover != popover {
            self.popover = popover;
            self.hover_popover = None;
            self.dirty.popover = true;
            self.dirty.bar = true;
        }
    }

    fn refresh_status(&mut self) {
        let status = PanelStatus::read();
        let brightness = status::brightness();
        if status != self.status || brightness != self.brightness {
            self.status = status;
            self.brightness = brightness;
            self.dirty.bar = true;
            self.dirty.popover = true;
        }
    }

    /// Commits `painter` to `surface` at `position`.
    fn commit(&mut self, surface: u32, painter: &ui::Painter, position: (i32, i32)) -> Result<()> {
        self.request(
            REQUEST_POSITION,
            Arguments::new()
                .object(surface)
                .int(position.0)
                .int(position.1),
        )?;
        let pool = self.next_id;
        let buffer = pool + 1;
        self.next_id = buffer + 1;
        let byte_len = painter.pixels.len() * 4;
        let file = crystal_sys::shm::pixel_memfd("crystal-shell-buffer", &painter.pixels)?;
        let connection = &mut self.connection;
        connection.send_fd(
            SHM,
            0,
            Arguments::new().new_id(pool).int(byte_len as i32),
            file.as_fd(),
        )?;
        connection.send(
            pool,
            0,
            Arguments::new()
                .new_id(buffer)
                .int(0)
                .int(painter.width as i32)
                .int(painter.height as i32)
                .int((painter.width * 4) as i32)
                .uint(u32::from(surface == WALLPAPER)),
        )?;
        connection.send(surface, 1, Arguments::new().object(buffer).int(0).int(0))?;
        connection.send(
            surface,
            2,
            Arguments::new()
                .int(0)
                .int(0)
                .int(painter.width as i32)
                .int(painter.height as i32),
        )?;
        connection.send(surface, 6, Arguments::new())?;
        connection.send(pool, 1, Arguments::new())?;
        self.buffers.insert(buffer);
        Ok(())
    }

    fn unmap(&mut self, surface: u32) -> Result<()> {
        self.connection
            .send(surface, 1, Arguments::new().object(0).int(0).int(0))?;
        self.connection.send(surface, 6, Arguments::new())?;
        Ok(())
    }

    /// Renders and commits every dirty surface.
    fn flush(&mut self) -> Result<()> {
        if self.output.0 == 0 {
            return Ok(());
        }
        let dirty = std::mem::take(&mut self.dirty);
        if dirty.wallpaper {
            let configured = self.config.current().wallpaper.clone();
            let painter = ui::Painter {
                width: self.output.0,
                height: self.output.1,
                pixels: wallpaper::pixels(self.output.0, self.output.1, &configured),
            };
            self.commit(WALLPAPER, &painter, (0, 0))?;
            self.applied_wallpaper = configured;
        }
        if dirty.bar {
            let painter = bar::render(
                &self.view_for(BAR),
                self.hover_bar,
                self.popover == Some(popover::Kind::QuickSettings),
            );
            self.commit(BAR, &painter, (0, 0))?;
        }
        if dirty.dock {
            let view = self.view_for(DOCK);
            let layout = dock::Layout::new(&view);
            let painter = dock::render(&view, &layout, self.hover_dock, self.start_visible);
            self.commit(DOCK, &painter, layout.position)?;
        }
        if dirty.start {
            self.flush_start()?;
        }
        if dirty.popover {
            match self.popover {
                Some(kind) => {
                    let view = self.view_for(POPOVER);
                    let layout = popover::Layout::new(
                        &view,
                        kind,
                        self.status_anchor(),
                        self.brightness.is_some(),
                    );
                    let painter =
                        popover::render(&view, &layout, kind, self.hover_popover, self.brightness);
                    self.commit(POPOVER, &painter, layout.position)?;
                    self.popover_mapped = true;
                }
                None if self.popover_mapped => {
                    self.unmap(POPOVER)?;
                    self.popover_mapped = false;
                }
                None => {}
            }
        }
        if dirty.notify {
            if self.notifications.is_empty() {
                if self.notify_mapped {
                    self.unmap(NOTIFY)?;
                    self.notify_mapped = false;
                }
            } else {
                let view = self.view_for(NOTIFY);
                let layout = notify::Layout::new(&view, self.notifications.len());
                let painter = notify::render(&view, &layout, &self.notifications);
                self.commit(NOTIFY, &painter, layout.position)?;
                self.notify_mapped = true;
            }
        }
        Ok(())
    }

    fn status_anchor(&self) -> i32 {
        let layout = bar::Layout::new(&self.view_for(BAR));
        layout.status.x + layout.status.width as i32
    }

    fn flush_start(&mut self) -> Result<()> {
        let opacity = self.start_fade.value(Instant::now());
        if opacity <= 0.0 {
            if self.start_mapped {
                self.unmap(START)?;
                self.start_mapped = false;
            }
            return Ok(());
        }
        let view = self.view_for(START);
        let matches = apps::matching_apps(view.apps, &self.query);
        let layout = start::Layout::new(&view, matches.len(), !self.query.is_empty());
        let mut painter = start::render(
            &view,
            &layout,
            &start::Menu {
                matches: &matches,
                query: &self.query,
                selection: self.selection,
                hover: self.hover_start,
            },
        );
        let mut position = layout.position;
        if opacity < 1.0 {
            let alpha = (opacity * 255.0).round() as u32;
            for pixel in &mut painter.pixels {
                let scale = |channel: u32| ((channel & 255) * alpha + 127) / 255;
                *pixel = (scale(*pixel >> 24) << 24)
                    | (scale(*pixel >> 16) << 16)
                    | (scale(*pixel >> 8) << 8)
                    | scale(*pixel);
            }
            position.1 += ((1.0 - opacity) * 8.0).round() as i32;
        }
        self.commit(START, &painter, position)?;
        self.start_mapped = true;
        Ok(())
    }

    fn animating(&self, now: Instant) -> bool {
        self.start_fade.animating(now)
    }

    /// Recomputes hover for the surface under the pointer.
    fn update_hover(&mut self) {
        let (surface, x, y) = self.pointer;
        let view = self.view();
        let bar = (surface == BAR)
            .then(|| bar::Layout::new(&view).hit(x, y))
            .flatten();
        let dock = (surface == DOCK)
            .then(|| dock::Layout::new(&view).hit(x, y))
            .flatten();
        let start = (surface == START)
            .then(|| {
                let matches = apps::matching_apps(view.apps, &self.query);
                start::Layout::new(&view, matches.len(), !self.query.is_empty()).hit(x, y)
            })
            .flatten();
        let popover = (surface == POPOVER)
            .then(|| {
                self.popover.and_then(|kind| {
                    popover::Layout::new(
                        &view,
                        kind,
                        self.status_anchor(),
                        self.brightness.is_some(),
                    )
                    .hit(x, y)
                })
            })
            .flatten()
            // Slider positions change constantly; hover only cares which control.
            .map(|hit| match hit {
                popover::Hit::Volume(_) => popover::Hit::Volume(0),
                popover::Hit::Brightness(_) => popover::Hit::Brightness(0),
                hit => hit,
            });
        if bar != self.hover_bar {
            self.hover_bar = bar;
            self.dirty.bar = true;
        }
        if dock != self.hover_dock {
            self.hover_dock = dock;
            self.dirty.dock = true;
        }
        if start != self.hover_start {
            self.hover_start = start;
            self.dirty.start = true;
        }
        if popover != self.hover_popover {
            self.hover_popover = popover;
            self.dirty.popover = true;
        }
    }

    fn click(&mut self, button: u32) -> Result<()> {
        let (surface, x, y) = self.pointer;
        if surface != POPOVER && !(surface == BAR && self.hover_bar == Some(bar::Hit::Status)) {
            self.set_popover(None);
        }
        match (surface, button) {
            (WALLPAPER, BTN_RIGHT) => self.set_popover(Some(popover::Kind::DesktopMenu(x, y))),
            (BAR, BTN_LEFT) => match bar::Layout::new(&self.view()).hit(x, y) {
                Some(bar::Hit::Workspace(index)) => {
                    self.request(REQUEST_WORKSPACE, Arguments::new().uint(index))?;
                }
                Some(bar::Hit::Status | bar::Hit::Clock) => {
                    let open = self.popover == Some(popover::Kind::QuickSettings);
                    self.set_popover((!open).then_some(popover::Kind::QuickSettings));
                    if !open {
                        self.refresh_status();
                    }
                }
                None => {}
            },
            (DOCK, BTN_LEFT) => {
                let view = self.view();
                let layout = dock::Layout::new(&view);
                if let Some(item) = layout
                    .hit(x, y)
                    .and_then(|index| layout.items.get(index).cloned())
                {
                    self.activate_dock_item(&item)?;
                }
            }
            (START, BTN_LEFT) => {
                let matches = self.matches().into_iter().cloned().collect::<Vec<_>>();
                let layout =
                    start::Layout::new(&self.view(), matches.len(), !self.query.is_empty());
                match layout.hit(x, y) {
                    Some(start::Hit::App(index)) => {
                        if let Some(app) = matches.get(index) {
                            self.start_app(app);
                        }
                        self.request(REQUEST_TOGGLE_START, Arguments::new())?;
                    }
                    Some(start::Hit::Power) => self.request(REQUEST_LOGOUT, Arguments::new())?,
                    None => {}
                }
            }
            (POPOVER, BTN_LEFT) => self.popover_click(x, y)?,
            (NOTIFY, BTN_LEFT) => {
                let layout = notify::Layout::new(&self.view(), self.notifications.len());
                if let Some(index) = layout.hit(x, y) {
                    self.notifications.remove(index);
                    self.dirty.notify = true;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn activate_dock_item(&mut self, item: &dock::Item) -> Result<()> {
        let target = {
            let view = self.view();
            let windows = dock::windows_for(&view, item);
            if let Some(window) = windows
                .iter()
                .find(|window| (window.client, window.surface) == view.focus && !window.minimized)
            {
                Some((REQUEST_MINIMIZE, window.client, window.surface))
            } else {
                windows
                    .last()
                    .map(|window| (REQUEST_ACTIVATE, window.client, window.surface))
            }
        };
        match (target, item) {
            (_, dock::Item::Start) => self.request(REQUEST_TOGGLE_START, Arguments::new())?,
            (Some((opcode, client, surface)), _) => self.window_request(opcode, client, surface)?,
            (None, dock::Item::App(index)) => {
                let app = self.apps[*index].clone();
                self.start_app(&app);
            }
            (None, dock::Item::Other(_)) => {}
        }
        Ok(())
    }

    fn popover_click(&mut self, x: i32, y: i32) -> Result<()> {
        let Some(kind) = self.popover else {
            return Ok(());
        };
        let layout = popover::Layout::new(
            &self.view(),
            kind,
            self.status_anchor(),
            self.brightness.is_some(),
        );
        match layout.hit(x, y) {
            Some(popover::Hit::MenuItem(index)) => {
                self.start_builtin(["crystal.onyx", "crystal.lattice", "crystal.refract"][index]);
                self.set_popover(None);
            }
            Some(popover::Hit::Mute) => {
                if let Some(audio) = self.status.audio.as_ref()
                    && let Err(error) = pulse::set_muted(audio, !audio.muted)
                {
                    eprintln!("crystal-shell: failed to toggle mute: {error}");
                }
                self.refresh_status();
            }
            Some(popover::Hit::Volume(percent)) => {
                if let Some(audio) = self.status.audio.as_ref()
                    && let Err(error) =
                        pulse::adjust_volume(audio, i32::from(percent) - audio.percent() as i32)
                {
                    eprintln!("crystal-shell: failed to change volume: {error}");
                }
                self.refresh_status();
            }
            Some(popover::Hit::Brightness(percent)) => {
                if let Err(error) = status::set_brightness(percent) {
                    eprintln!("crystal-shell: cannot set brightness: {error}");
                }
                self.refresh_status();
            }
            Some(popover::Hit::Settings) => {
                self.start_builtin("crystal.refract");
                self.set_popover(None);
            }
            Some(popover::Hit::Power) => self.request(REQUEST_LOGOUT, Arguments::new())?,
            None => {}
        }
        Ok(())
    }

    fn scroll(&mut self, value: i32) {
        let over_volume = (self.pointer.0 == BAR && self.hover_bar == Some(bar::Hit::Status))
            || (self.pointer.0 == POPOVER
                && matches!(
                    self.hover_popover,
                    Some(popover::Hit::Volume(_) | popover::Hit::Mute)
                ));
        if !over_volume || value == 0 {
            return;
        }
        if let Some(audio) = self.status.audio.as_ref()
            && let Err(error) = pulse::adjust_volume(audio, if value < 0 { 5 } else { -5 })
        {
            eprintln!("crystal-shell: failed to change volume: {error}");
        }
        self.refresh_status();
    }

    /// Applies a compositor state event.
    fn state(&mut self, body: &[u8]) -> Result<()> {
        let mut reader = Reader::new(body);
        let workspace = reader.uint()?;
        let focus = (
            u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32),
            reader.uint()?,
        );
        let output = (reader.uint()?, reader.uint()?);
        let start_visible = reader.uint()? != 0;
        let query = reader.string()?.to_owned();
        let selection = reader.uint()? as usize;
        let activation = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
        if output != self.output {
            self.output = output;
            self.dirty = Dirty::all();
            if std::mem::take(&mut self.pending_desktop_menu) {
                self.popover = Some(popover::Kind::DesktopMenu(132, 112));
            }
        }
        if focus != self.focus {
            // Clicking a window moves focus: close any popover.
            self.set_popover(None);
        }
        self.workspace = workspace;
        self.focus = focus;
        let matches = self.matches().len();
        let selection = selection.min(matches.saturating_sub(1));
        if start_visible != self.start_visible || query != self.query || selection != self.selection
        {
            self.dirty.start = true;
            self.dirty.dock = true;
            self.hover_start = None;
        }
        if start_visible != self.start_visible {
            let duration = if self.animations {
                START_FADE
            } else {
                Duration::ZERO
            };
            self.start_fade
                .set_target(start_visible, Instant::now(), duration);
            self.start_visible = start_visible;
            if start_visible {
                self.set_popover(None);
            }
        }
        self.query = query;
        self.selection = selection;
        if activation != 0 && activation != self.activation {
            self.activation = activation;
            if let Some(app) = self.matches().get(self.selection).map(|app| (*app).clone()) {
                self.start_app(&app);
            }
        }
        self.dirty.bar = true;
        self.dirty.dock = true;
        eprintln!(
            "crystal-shell: ready workspace={} windows={} focus={}",
            workspace + 1,
            self.windows.len(),
            self.view().focused_name()
        );
        Ok(())
    }
}

/// The next instant the wall clock crosses a minute.
fn next_minute_boundary() -> Instant {
    let second = crystal_sys::time::local_time().map_or(0, |time| time.second.min(59));
    Instant::now() + Duration::from_secs(u64::from(60 - second))
}

fn bind_globals(connection: &mut Connection) -> Result<bool> {
    connection.send(DISPLAY, 1, Arguments::new().new_id(REGISTRY))?;
    connection.send(DISPLAY, 0, Arguments::new().new_id(SYNC))?;
    let mut globals = std::collections::HashMap::new();
    loop {
        let message = connection.receive()?;
        match (message.sender_id, message.opcode) {
            (REGISTRY, 0) => {
                let mut reader = Reader::new(&message.body);
                let name = reader.uint()?;
                let interface = reader.string()?.to_owned();
                globals.insert(interface, name);
            }
            (SYNC, 0) => break,
            _ => {}
        }
    }
    for (interface, version, id) in [
        ("crystal_shell_v1", protocol::CRYSTAL_SHELL_VERSION, SHELL),
        ("wl_seat", 7, SEAT),
        ("wl_compositor", 4, COMPOSITOR),
        ("wl_shm", 1, SHM),
    ] {
        let name = *globals
            .get(interface)
            .ok_or_else(|| format!("{interface} was not advertised"))?;
        connection.send(
            REGISTRY,
            0,
            Arguments::new()
                .uint(name)
                .string(interface)
                .uint(version)
                .new_id(id),
        )?;
    }
    let crystal_theme = if let Some(&name) = globals.get("crystal_theme_v1") {
        connection.send(
            REGISTRY,
            0,
            Arguments::new()
                .uint(name)
                .string("crystal_theme_v1")
                .uint(protocol::CRYSTAL_THEME_VERSION)
                .new_id(CRYSTAL_THEME),
        )?;
        true
    } else {
        false
    };
    connection.send(SEAT, 0, Arguments::new().new_id(POINTER))?;
    for (surface, role) in [
        (WALLPAPER, ROLE_WALLPAPER),
        (BAR, ROLE_PANEL),
        (DOCK, ROLE_PANEL),
        (START, ROLE_OVERLAY),
        (NOTIFY, ROLE_NOTIFICATION),
        (POPOVER, ROLE_POPOVER),
    ] {
        connection.send(COMPOSITOR, 0, Arguments::new().new_id(surface))?;
        connection.send(
            SHELL,
            REQUEST_ROLE,
            Arguments::new().object(surface).uint(role),
        )?;
    }
    connection.send(
        SHELL,
        REQUEST_RESERVE,
        Arguments::new().uint(0).uint(Theme::TOP_BAR_HEIGHT),
    )?;
    connection.send(
        SHELL,
        REQUEST_RESERVE,
        Arguments::new().uint(3).uint(Theme::DOCK_RESERVE),
    )?;
    connection.send(SHELL, REQUEST_READY, Arguments::new())?;
    Ok(crystal_theme)
}

fn startup_notifications() -> Vec<Notification> {
    std::env::var("CRYSTAL_STARTUP_NOTIFICATIONS")
        .ok()
        .map(|value| {
            value
                .split('\u{1f}')
                .filter(|summary| !summary.is_empty())
                .take(notify::MAX_CARDS)
                .enumerate()
                .map(|(index, summary)| Notification {
                    id: 0,
                    summary: summary.to_owned(),
                    body: "Crystal system notification".into(),
                    progress: Some([68, 100, 42, 85][index]),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn main() -> Result<()> {
    let fd: RawFd = std::env::var("CRYSTAL_SHELL_FD")?.parse()?;
    // SAFETY: crystal-comp passes unique ownership of this inherited descriptor.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    let mut connection = Connection::from_stream(stream)?;
    let crystal_theme = bind_globals(&mut connection)?;

    let deterministic = std::env::var_os("CRYSTAL_DETERMINISTIC").is_some();
    let apps = apps::discover_apps();
    eprintln!("crystal-shell: discovered {} applications", apps.len());
    let (config, config_error) =
        crystal_config::ConfigStore::open_resilient(crystal_config::config_path()?)?;
    let mut config_watcher = crystal_config::ConfigWatcher::new(config.path())?;
    let mut notifications = startup_notifications();
    if let Some(error) = config_error {
        notifications.push(Notification {
            id: u32::MAX,
            summary: "Invalid Crystal configuration".into(),
            body: error.to_string(),
            progress: None,
        });
    }
    let popover = std::env::var_os("CRYSTAL_OPEN_TRAY_POPUP").map(|_| popover::Kind::QuickSettings);
    let mut shell = Shell {
        connection,
        next_id: FIRST_DYNAMIC_ID,
        buffers: std::collections::HashSet::new(),
        config,
        tokens: Tokens::default(),
        surface_tokens: HashMap::new(),
        crystal_theme,
        applied_wallpaper: String::new(),
        blur: true,
        animations: true,
        apps,
        windows: Vec::new(),
        focus: (0, 0),
        workspace: 0,
        output: (0, 0),
        status: PanelStatus::read(),
        brightness: status::brightness(),
        notifications,
        start_visible: false,
        query: String::new(),
        selection: 0,
        activation: 0,
        start_fade: Fade::settled(false),
        start_mapped: false,
        popover,
        popover_mapped: false,
        notify_mapped: false,
        pointer: (0, 0, 0),
        hover_bar: None,
        hover_dock: None,
        hover_start: None,
        hover_popover: None,
        dirty: Dirty::all(),
        children: Vec::new(),
        pending_desktop_menu: std::env::var_os("CRYSTAL_OPEN_DESKTOP_MENU").is_some(),
    };
    shell.apply_config();
    let mut next_status_refresh = next_minute_boundary();
    let (notification_sender, notification_receiver) = std::sync::mpsc::channel();
    let notification_waker = std::sync::Arc::new(crystal_sys::poll::Waker::new()?);
    let mut dbus_thread = (!deterministic).then(|| {
        crystal_ui::dbus::spawn_notification_service(
            notification_sender,
            std::sync::Arc::clone(&notification_waker),
        )
    });
    loop {
        shell
            .children
            .retain_mut(|child| child.try_wait().ok().flatten().is_none());
        let now = Instant::now();
        // Status is sampled once a minute, aligned to the clock; the bar
        // is redrawn only if something visible changed.
        if now >= next_status_refresh {
            next_status_refresh = next_minute_boundary();
            shell.refresh_status();
        }
        if config_watcher.changed()? {
            match shell.config.reload() {
                Ok(_) => {
                    shell
                        .notifications
                        .retain(|notification| notification.id != u32::MAX);
                    shell.apply_config();
                }
                Err(error) => {
                    shell
                        .notifications
                        .retain(|notification| notification.id != u32::MAX);
                    shell.notifications.push(Notification {
                        id: u32::MAX,
                        summary: "Invalid Crystal configuration".into(),
                        body: format!("{error}. The last valid configuration remains active."),
                        progress: None,
                    });
                    shell.dirty.notify = true;
                }
            }
        }
        while let Ok(event) = notification_receiver.try_recv() {
            match event {
                crystal_ui::dbus::NotificationEvent::Show {
                    id,
                    summary,
                    body,
                    progress,
                } => {
                    if let Some(existing) = shell
                        .notifications
                        .iter_mut()
                        .find(|notification| notification.id == id)
                    {
                        existing.summary = summary;
                        existing.body = body;
                        existing.progress = progress;
                    } else {
                        if shell.notifications.len() == notify::MAX_CARDS {
                            shell.notifications.remove(0);
                        }
                        shell.notifications.push(Notification {
                            id,
                            summary,
                            body,
                            progress,
                        });
                    }
                }
                crystal_ui::dbus::NotificationEvent::Close { id } => {
                    shell
                        .notifications
                        .retain(|notification| notification.id != id);
                }
            }
            shell.dirty.notify = true;
        }
        if dbus_thread
            .as_ref()
            .is_some_and(|thread| thread.is_finished())
            && let Some(thread) = dbus_thread.take()
            && let Ok(Err(error)) = thread.join()
        {
            eprintln!("crystal-shell: notification service unavailable: {error}");
        }
        if shell.animating(now) || shell.start_fade.duration != Duration::ZERO {
            shell.dirty.start = true;
            if !shell.animating(now) {
                shell.start_fade = Fade::settled(shell.start_fade.target);
            }
        }
        shell.flush()?;
        let Some(message) = shell.connection.try_receive()? else {
            // Sleep until the compositor, the config file, or the
            // notification service has something; wake on a timer only for
            // the minute clock and while the start menu fades.
            let mut timeout = next_status_refresh.saturating_duration_since(Instant::now());
            if shell.animating(Instant::now()) {
                timeout = timeout.min(Duration::from_millis(16));
            }
            notification_waker.drain();
            let mut fds = [
                PollFd::readable(shell.connection.as_fd()),
                PollFd::readable(config_watcher.as_fd()),
                PollFd::readable(notification_waker.as_fd()),
            ];
            crystal_sys::poll::wait(&mut fds, Some(timeout))?;
            continue;
        };
        if message.opcode == 0 && shell.buffers.remove(&message.sender_id) {
            shell
                .connection
                .send(message.sender_id, 0, Arguments::new())?;
            continue;
        }
        if message.sender_id == POINTER {
            let mut reader = Reader::new(&message.body);
            match message.opcode {
                0 => {
                    let _serial = reader.uint()?;
                    let surface = reader.uint()?;
                    shell.pointer = (surface, reader.int()? / 256, reader.int()? / 256);
                    shell.update_hover();
                }
                1 => {
                    shell.pointer = (0, 0, 0);
                    shell.update_hover();
                }
                2 => {
                    let _time = reader.uint()?;
                    shell.pointer.1 = reader.int()? / 256;
                    shell.pointer.2 = reader.int()? / 256;
                    shell.update_hover();
                }
                3 => {
                    let _serial = reader.uint()?;
                    let _time = reader.uint()?;
                    let button = reader.uint()?;
                    if reader.uint()? == 1 {
                        shell.click(button)?;
                    }
                }
                4 => {
                    let _time = reader.uint()?;
                    let axis = reader.uint()?;
                    let value = reader.int()? / 256;
                    if axis == 0 {
                        shell.scroll(value);
                    }
                }
                _ => {}
            }
            continue;
        }
        if message.sender_id == CRYSTAL_THEME && shell.crystal_theme {
            let mut reader = Reader::new(&message.body);
            match message.opcode {
                protocol::THEME_EVT_TOKENS => {
                    let wire = ThemeWire {
                        side: reader.uint()?,
                        k: reader.uint()?,
                        luma: reader.uint()?,
                        accent: reader.uint()?,
                        flags: reader.uint()?,
                    };
                    if let Some(tokens) = wire.to_tokens()
                        && !shell.tokens.visual_eq(&tokens)
                    {
                        shell.tokens = tokens;
                        shell.dirty.bar = true;
                        shell.dirty.dock = true;
                        shell.dirty.start = true;
                        shell.dirty.popover = true;
                        shell.dirty.notify = true;
                    }
                }
                protocol::THEME_EVT_SURFACE_TOKENS => {
                    let surface = reader.uint()?;
                    let wire = ThemeWire {
                        side: reader.uint()?,
                        k: reader.uint()?,
                        luma: reader.uint()?,
                        accent: reader.uint()?,
                        flags: reader.uint()?,
                    };
                    if let Some(tokens) = wire.to_tokens()
                        && !shell.tokens_for(surface).visual_eq(&tokens)
                    {
                        shell.surface_tokens.insert(surface, tokens);
                        match surface {
                            BAR => shell.dirty.bar = true,
                            DOCK => shell.dirty.dock = true,
                            START => shell.dirty.start = true,
                            NOTIFY => shell.dirty.notify = true,
                            POPOVER => shell.dirty.popover = true,
                            _ => {}
                        }
                    }
                }
                _ => return Err("invalid crystal_theme_v1 event".into()),
            }
            continue;
        }
        if message.sender_id != SHELL {
            continue;
        }
        match message.opcode {
            0 => shell.windows.clear(),
            1 => {
                let mut reader = Reader::new(&message.body);
                let client = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
                shell.windows.push(Window {
                    client,
                    surface: reader.uint()?,
                    workspace: reader.uint()?,
                    minimized: reader.uint()? != 0,
                    title: reader.string()?.to_owned(),
                    app_id: reader.string()?.to_owned(),
                });
            }
            2 => shell.state(&message.body)?,
            3 => {
                let mut reader = Reader::new(&message.body);
                match reader.uint()? {
                    2 => {
                        let open = shell.popover == Some(popover::Kind::QuickSettings);
                        shell.set_popover((!open).then_some(popover::Kind::QuickSettings));
                        if !open {
                            shell.refresh_status();
                        }
                    }
                    5 => shell.set_popover(None),
                    _ => {}
                }
            }
            4 => {}
            _ => return Err("invalid crystal_shell_v1 event".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystal_renderer::Side;

    fn view<'a>(
        tokens: Tokens,
        windows: &'a [Window],
        apps: &'a [AppEntry],
        status: &'a PanelStatus,
    ) -> View<'a> {
        View {
            tokens,
            blur: true,
            output: (1280, 720),
            workspace: 0,
            focus: (7, 3),
            windows,
            apps,
            status,
        }
    }

    fn status() -> PanelStatus {
        PanelStatus {
            network: None,
            audio: None,
            battery: None,
            clock: "09:41".into(),
            date: "Tue 21 Jul".into(),
        }
    }

    #[test]
    fn fade_is_timed_and_reversible() {
        let start = Instant::now();
        let mut fade = Fade::settled(false);
        fade.set_target(true, start, START_FADE);
        assert_eq!(fade.value(start), 0.0);
        let middle = fade.value(start + START_FADE / 2);
        assert!(middle > 0.5 && middle < 1.0);
        assert!(!fade.animating(start + Duration::from_secs(1)));
        assert_eq!(fade.value(start + Duration::from_secs(1)), 1.0);
    }

    #[test]
    fn dock_groups_windows_and_marks_focus() {
        let apps = apps::builtin_apps();
        let windows = vec![
            Window {
                client: 7,
                surface: 3,
                workspace: 0,
                minimized: false,
                title: "Terminal".into(),
                app_id: "crystal.onyx".into(),
            },
            Window {
                client: 8,
                surface: 1,
                workspace: 0,
                minimized: false,
                title: "Browser".into(),
                app_id: "org.example.browser".into(),
            },
        ];
        let status = status();
        let view = view(Tokens::default(), &windows, &apps, &status);
        let layout = dock::Layout::new(&view);
        // Start, three pinned apps, then the unknown running app.
        assert_eq!(layout.items.len(), 5);
        assert_eq!(layout.items[0], dock::Item::Start);
        assert!(matches!(layout.items[4], dock::Item::Other(_)));
        assert!(layout.divider.is_some());
        assert_eq!(dock::windows_for(&view, &layout.items[2]).len(), 1);
        let first = layout.cells[1];
        assert_eq!(layout.hit(first.x + 10, first.y + 10), Some(1));
        assert_eq!(view.focused_name(), "Terminal");
        // The dock is centred on the output.
        assert!((layout.position.0 * 2 + layout.size.0 as i32 - 1280).abs() <= 1);
    }

    #[test]
    fn bar_regions_and_start_grid_are_hit_testable() {
        let apps = apps::builtin_apps();
        let status = status();
        let view = view(Tokens::default(), &[], &apps, &status);
        let bar = bar::Layout::new(&view);
        let dot = bar.workspaces[1];
        assert_eq!(bar.hit(dot.x + 2, 10), Some(bar::Hit::Workspace(1)));
        assert_eq!(bar.hit(bar.status.x + 4, 10), Some(bar::Hit::Status));
        assert_eq!(bar.hit(1279, 10), None);
        let start = start::Layout::new(&view, apps.len(), false);
        assert_eq!(start.entries.len(), 3);
        let second = start.entries[1];
        assert_eq!(
            start.hit(second.x + 40, second.y + 40),
            Some(start::Hit::App(1))
        );
        assert_eq!(
            start.hit(start.power.x + 4, start.power.y + 4),
            Some(start::Hit::Power)
        );
    }

    #[test]
    fn surfaces_render_translucent_glass_with_text() {
        let apps = apps::builtin_apps();
        let status = status();
        let dim = Tokens::derive(0.12, None, None, true);
        assert_eq!(dim.side, Side::Dim);
        let view = view(dim, &[], &apps, &status);
        let bar = bar::render(&view, None, false);
        assert!(bar.pixels.iter().all(|pixel| pixel >> 24 > 0));
        assert!(bar.pixels.iter().any(|pixel| pixel >> 24 < 255));
        let layout = dock::Layout::new(&view);
        let dock = dock::render(&view, &layout, Some(1), false);
        // Tooltip space above the pill stays transparent except the tooltip.
        assert_eq!(dock.pixels[0], 0);
        assert!(dock.pixels.contains(&dim.text));
    }

    #[test]
    fn bright_and_dim_tokens_render_distinct_shell_surfaces() {
        let apps = apps::builtin_apps();
        let status = status();
        let bright = Tokens::derive(0.90, None, None, true);
        let dim = Tokens::derive(0.12, None, None, true);
        let bright_bar = bar::render(&view(bright, &[], &apps, &status), None, false);
        let dim_bar = bar::render(&view(dim, &[], &apps, &status), None, false);
        assert_ne!(bright_bar.pixels, dim_bar.pixels);
        let bright_view = view(bright, &[], &apps, &status);
        let dim_view = view(dim, &[], &apps, &status);
        let bright_dock = dock::render(&bright_view, &dock::Layout::new(&bright_view), None, false);
        let dim_dock = dock::render(&dim_view, &dock::Layout::new(&dim_view), None, false);
        assert_ne!(bright_dock.pixels, dim_dock.pixels);
    }

    #[test]
    fn protocol_xml_matches_shell_opcode_tables() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocols");
        for (file, expected_name, expected_version, expected_reqs, expected_evts) in [
            (
                "crystal_shell_v1.xml",
                "crystal_shell_v1",
                protocol::CRYSTAL_SHELL_VERSION,
                protocol::SHELL_REQUESTS,
                protocol::SHELL_EVENTS,
            ),
            (
                "crystal_theme_v1.xml",
                "crystal_theme_v1",
                protocol::CRYSTAL_THEME_VERSION,
                protocol::THEME_REQUESTS,
                protocol::THEME_EVENTS,
            ),
        ] {
            let xml = std::fs::read_to_string(root.join(file)).unwrap();
            let interfaces = crystal_protocol_gen::parse(&xml).unwrap();
            assert_eq!(interfaces.len(), 1, "{file}");
            let iface = &interfaces[0];
            assert_eq!(iface.name, expected_name);
            assert_eq!(iface.version, expected_version);
            let reqs = iface
                .requests
                .iter()
                .enumerate()
                .map(|(i, m)| (i as u16, m.name.as_str()))
                .collect::<Vec<_>>();
            let evts = iface
                .events
                .iter()
                .enumerate()
                .map(|(i, m)| (i as u16, m.name.as_str()))
                .collect::<Vec<_>>();
            assert_eq!(reqs, expected_reqs, "{file} requests");
            assert_eq!(evts, expected_evts, "{file} events");
        }
    }
}
