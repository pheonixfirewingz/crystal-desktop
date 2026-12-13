//! Quartz — Crystal Desktop's Windows 11 Task Manager replica.
//!
//! Named after **Quartz**, the piezoelectric crystal oscillator that drives
//! every computer's CPU clock and symbolizes clarity, precision, and energy
//! flow. Quartz reveals every running process, thread, memory allocation,
//! disk transfer, network flow, startup entry, and system service while
//! respecting Crystal's energy-first design (single poll loop, configurable
//! cadence, zero wakeups when paused).

mod telemetry;
mod views;

use crate::telemetry::{SampleScope, SortColumn, TelemetryState, UpdateSpeed};
use crystal_config::{ConfigStore, ConfigWatcher};
use crystal_sys::fd::AsFd;
use crystal_sys::process::ProcessSignal;
use crystal_ui::apps::{AppEntry, discover_apps};
use crystal_ui::client::{SurfaceId, SurfaceSpec};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::icon::IconName;
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{EditorPointer, TextField};
use crystal_ui::{App, Redraw, RunOptions, Source, SourceSet, UpdateCx, ViewCx, run_with_options};
use std::collections::HashSet;
use std::io;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const APP_ID: &str = "crystal.quartz";

/// Linux evdev keycodes for Quartz's keyboard shortcuts.
const KEY_1: u32 = 2;
const KEY_2: u32 = 3;
const KEY_3: u32 = 4;
const KEY_4: u32 = 5;
const KEY_5: u32 = 6;
const KEY_6: u32 = 7;
const KEY_F: u32 = 33;
const KEY_F5: u32 = 63;

pub(crate) const TEAL_ICON: ColorToken = ColorToken::IconData(0x0022_a8a0);
pub(crate) const VIOLET_ICON: ColorToken = ColorToken::IconData(0x007b_5cff);
pub(crate) const AMBER_ICON: ColorToken = ColorToken::IconData(0x00f0_a01c);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Processes,
    Performance,
    AppHistory,
    Startup,
    Details,
    Services,
}

impl Page {
    pub const ALL: [Self; 6] = [
        Self::Processes,
        Self::Performance,
        Self::AppHistory,
        Self::Startup,
        Self::Details,
        Self::Services,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Processes => "Processes",
            Self::Performance => "Performance",
            Self::AppHistory => "App history",
            Self::Startup => "Startup apps",
            Self::Details => "Details",
            Self::Services => "Services",
        }
    }

    pub const fn icon(self) -> IconName {
        match self {
            Self::Processes => IconName::TableCellsLarge,
            Self::Performance => IconName::Microchip,
            Self::AppHistory => IconName::Clock,
            Self::Startup => IconName::Bolt,
            Self::Details => IconName::List,
            Self::Services => IconName::Gear,
        }
    }

    pub(crate) const fn icon_color(self) -> ColorToken {
        match self {
            Self::Processes => TEAL_ICON,
            Self::Performance => ColorToken::Accent,
            Self::AppHistory => VIOLET_ICON,
            Self::Startup => AMBER_ICON,
            Self::Details | Self::Services => ColorToken::Text2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PerfTarget {
    Cpu,
    Memory,
    Disk(usize),
    Net(usize),
    Gpu(usize),
    Power,
}

#[derive(Clone)]
pub(crate) enum Msg {
    SelectPage(Page),
    SelectPerf(PerfTarget),
    ToggleLogicalProcessors,
    SortBy(SortColumn),
    SelectPid(u32),
    ToggleGroup(String),
    CollapseAllGroups,
    GoToDetails(u32),
    SignalSelected(ProcessSignal),
    CopySelectedCmd,
    CycleSpeed,
    RefreshNow,
    ClearAppHistory,
    /// Turn the autostart file with this ID on or off.
    SetStartup(String, bool),
    OpenRunDialog,
    CloseRunDialog,
    SubmitRunDialog,
    SearchPointer(EditorPointer),
    RunDialogPointer(EditorPointer),
}

pub(crate) struct Quartz {
    pub(crate) page: Page,
    pub(crate) perf_target: PerfTarget,
    pub(crate) logical_processors: bool,
    pub(crate) sort_column: SortColumn,
    pub(crate) sort_ascending: bool,
    pub(crate) selected_pid: Option<u32>,
    pub(crate) expanded_groups: HashSet<String>,
    pub(crate) speed: UpdateSpeed,
    pub(crate) telemetry: TelemetryState,
    pub(crate) search: TextField,
    pub(crate) search_focused: bool,
    pub(crate) run_dialog: Option<TextField>,
    pub(crate) status_message: Option<String>,
    status_expires: Option<Instant>,
    apps: Vec<AppEntry>,
    next_sample: Option<Instant>,
    children: Vec<Child>,
    window_focused: bool,
    /// Sampling stopped because the window was not on screen; the next
    /// shown frame wakes it (see `on_frame_shown`).
    asleep: bool,
    no_animations: bool,
    config: Option<(ConfigStore, ConfigWatcher)>,
}

impl Quartz {
    fn new() -> Self {
        let apps = discover_apps();
        let mut telemetry = TelemetryState::new();
        let now = Instant::now();
        telemetry.sample(&apps, now, SampleScope::Full);
        let config = crystal_config::config_path().ok().and_then(|path| {
            let (store, _) = ConfigStore::open_resilient(path).ok()?;
            let watcher = ConfigWatcher::new(store.path()).ok()?;
            Some((store, watcher))
        });
        let speed = UpdateSpeed::Normal;
        Self {
            page: Page::Processes,
            perf_target: PerfTarget::Cpu,
            logical_processors: false,
            sort_column: SortColumn::Cpu,
            sort_ascending: false,
            selected_pid: None,
            expanded_groups: HashSet::new(),
            speed,
            telemetry,
            search: TextField::new(String::new()),
            search_focused: false,
            run_dialog: None,
            status_message: None,
            status_expires: None,
            apps,
            next_sample: speed.interval().map(|d| now + d),
            children: Vec::new(),
            window_focused: false,
            asleep: false,
            no_animations: std::env::var_os("CRYSTAL_DISABLE_ANIMATIONS").is_some(),
            config,
        }
    }

    pub(crate) fn search_query(&self) -> String {
        self.search.with_text(|t| t.trim().to_lowercase())
    }

    fn sync_config(&self, cx: &mut UpdateCx) {
        let config = self.config.as_ref().map(|(store, _)| store.current());
        if let Some(config) = config {
            cx.apply_accessibility(config);
        }
        let steady = self.no_animations || config.is_some_and(|c| !c.motion_enabled());
        self.search.set_steady_caret(steady);
        if let Some(field) = &self.run_dialog {
            field.set_steady_caret(steady);
        }
    }

    fn set_status(&mut self, msg: impl Into<String>, now: Instant) {
        self.status_message = Some(msg.into());
        self.status_expires = Some(now + Duration::from_secs(4));
    }

    fn sample_scope(&self) -> SampleScope {
        match self.page {
            Page::Processes | Page::Details | Page::AppHistory => SampleScope::Full,
            Page::Performance => SampleScope::PerformanceOnly,
            Page::Startup | Page::Services => SampleScope::Lightweight,
        }
    }

    fn effective_interval(&self) -> Option<Duration> {
        let base = self.speed.interval()?;
        let power_saver = self
            .config
            .as_ref()
            .is_some_and(|(store, _)| store.current().quick.power_saver);
        if self.window_focused {
            if power_saver {
                Some(base.saturating_mul(2).max(Duration::from_secs(2)))
            } else {
                Some(base)
            }
        } else {
            // Save energy when Quartz is in the background: 4x slower, at least 4s.
            Some(base.saturating_mul(4).max(Duration::from_secs(4)))
        }
    }

    fn schedule_next_sample(&mut self, now: Instant) {
        self.next_sample = self.effective_interval().map(|d| now + d);
    }

    fn reap_children(&mut self) {
        self.children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));
    }

    fn launch_command(&mut self, raw: &str, now: Instant) -> Result<(), String> {
        let mut parts = raw.split_whitespace();
        let Some(program) = parts.next() else {
            return Err("Enter a command to run.".into());
        };
        let args: Vec<&str> = parts.collect();
        let mut command = Command::new(program);
        command.args(&args);
        match crystal_sys::process::spawn(&mut command) {
            Ok(child) => {
                let pid = child.id();
                self.children.push(child);
                self.set_status(format!("Started {program} (PID {pid})"), now);
                Ok(())
            }
            Err(err) => Err(format!("Could not start {program}: {err}")),
        }
    }
}

impl App for Quartz {
    type Msg = Msg;

    fn view(&self, cx: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        views::render(self, cx.viewport().width, cx.is_compact())
    }

    fn init(&mut self, cx: &mut UpdateCx) -> Redraw {
        self.sync_config(cx);
        Redraw::View
    }

    fn update(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        let now = Instant::now();
        match msg {
            Msg::SelectPage(page) => {
                let prev_scope = self.sample_scope();
                self.page = page;
                if page == Page::Startup {
                    self.telemetry.refresh_startup_apps();
                }
                if page == Page::Services && !self.telemetry.services_loaded {
                    self.telemetry.refresh_services();
                } else if self.sample_scope() != prev_scope && self.speed != UpdateSpeed::Paused {
                    self.telemetry.sample(&self.apps, now, self.sample_scope());
                    self.schedule_next_sample(now);
                }
                Redraw::View
            }
            Msg::SelectPerf(target) => {
                self.perf_target = target;
                Redraw::View
            }
            Msg::ToggleLogicalProcessors => {
                self.logical_processors = !self.logical_processors;
                Redraw::View
            }
            Msg::SortBy(col) => {
                if self.sort_column == col {
                    self.sort_ascending = !self.sort_ascending;
                } else {
                    self.sort_column = col;
                    self.sort_ascending = matches!(col, SortColumn::Name | SortColumn::Status);
                }
                Redraw::View
            }
            Msg::SelectPid(pid) => {
                self.selected_pid = Some(pid);
                Redraw::View
            }
            Msg::ToggleGroup(name) => {
                if !self.expanded_groups.remove(&name) {
                    self.expanded_groups.insert(name);
                }
                Redraw::View
            }
            Msg::CollapseAllGroups => {
                self.expanded_groups.clear();
                Redraw::View
            }
            Msg::GoToDetails(pid) => {
                self.selected_pid = Some(pid);
                self.page = Page::Details;
                Redraw::View
            }
            Msg::SignalSelected(signal) => {
                let Some(pid) = self.selected_pid else {
                    return Redraw::None;
                };
                if pid == std::process::id() {
                    self.set_status("Refusing to signal Quartz itself.", now);
                    return Redraw::View;
                }
                match crystal_sys::process::signal_process(pid, signal) {
                    Ok(()) => {
                        let verb = match signal {
                            ProcessSignal::Terminate => "Sent SIGTERM to",
                            ProcessSignal::Kill => "Killed",
                            ProcessSignal::Stop => "Suspended",
                            ProcessSignal::Continue => "Resumed",
                        };
                        self.set_status(format!("{verb} PID {pid}"), now);
                        self.telemetry.sample(&self.apps, now, self.sample_scope());
                        self.schedule_next_sample(now);
                    }
                    Err(err) => {
                        self.set_status(format!("Could not signal PID {pid}: {err}"), now);
                    }
                }
                Redraw::View
            }
            Msg::CopySelectedCmd => {
                if let Some(pid) = self.selected_pid
                    && let Some(row) = self.telemetry.processes.iter().find(|p| p.pid == pid)
                {
                    let text = if row.cmdline.is_empty() {
                        row.name.clone()
                    } else {
                        row.cmdline.clone()
                    };
                    cx.set_clipboard(text);
                    self.set_status(format!("Copied command for PID {pid}"), now);
                    return Redraw::View;
                }
                Redraw::None
            }
            Msg::CycleSpeed => {
                self.speed = self.speed.next();
                self.schedule_next_sample(now);
                self.set_status(format!("Update speed: {}", self.speed.label()), now);
                Redraw::View
            }
            Msg::RefreshNow => {
                self.reap_children();
                self.telemetry.sample(&self.apps, now, self.sample_scope());
                if self.page == Page::Services {
                    self.telemetry.refresh_services();
                } else if self.page == Page::Startup {
                    self.telemetry.refresh_startup_apps();
                }
                self.schedule_next_sample(now);
                Redraw::View
            }
            Msg::ClearAppHistory => {
                self.telemetry.clear_app_history();
                self.set_status("Cleared session app history.", now);
                Redraw::View
            }
            Msg::SetStartup(id, enabled) => {
                match crystal_ui::autostart::set_enabled(&id, enabled) {
                    Ok(()) => self.set_status("Takes effect at the next sign-in.", now),
                    Err(err) => {
                        self.set_status(format!("Could not change the startup app: {err}"), now);
                    }
                }
                self.telemetry.refresh_startup_apps();
                Redraw::View
            }
            Msg::OpenRunDialog => {
                self.search.set_focus(false);
                self.search_focused = false;
                let field = TextField::new(String::new());
                field.set_focus(true);
                self.run_dialog = Some(field);
                self.status_message = None;
                self.sync_config(cx);
                Redraw::View
            }
            Msg::CloseRunDialog => {
                self.run_dialog = None;
                self.status_message = None;
                Redraw::View
            }
            Msg::SubmitRunDialog => {
                let Some(field) = &self.run_dialog else {
                    return Redraw::None;
                };
                let cmd = field.with_text(|t| t.trim().to_owned());
                match self.launch_command(&cmd, now) {
                    Ok(()) => {
                        self.run_dialog = None;
                        self.telemetry.sample(&self.apps, now, self.sample_scope());
                        self.schedule_next_sample(now);
                    }
                    Err(err) => {
                        self.status_message = Some(err);
                    }
                }
                Redraw::View
            }
            Msg::SearchPointer(ev) => {
                self.search_focused = true;
                self.search.set_focus(true);
                self.search.pointer(ev, cx.modifiers().shift)
            }
            Msg::RunDialogPointer(ev) => {
                if let Some(field) = &self.run_dialog {
                    field.pointer(ev, cx.modifiers().shift)
                } else {
                    Redraw::None
                }
            }
        }
    }

    fn on_keyboard_focus(&mut self, focused: bool, _: &mut UpdateCx) -> Redraw {
        let was_focused = self.window_focused;
        self.window_focused = focused;
        let now = Instant::now();
        let mut redraw = Redraw::None;
        if focused && !was_focused && self.speed != UpdateSpeed::Paused {
            self.telemetry.sample(&self.apps, now, self.sample_scope());
            redraw = Redraw::View;
        }
        self.schedule_next_sample(now);
        if let Some(field) = &self.run_dialog {
            field.set_focus(focused);
            return Redraw::View;
        }
        if self.search_focused {
            self.search.set_focus(focused);
            return Redraw::View;
        }
        redraw
    }

    fn on_key(&mut self, _: SurfaceId, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        if !key.pressed || key.modifiers.alt || key.modifiers.super_key {
            return None;
        }
        if self.run_dialog.is_some() {
            return match key.key {
                Key::Escape => Some(self.update(Msg::CloseRunDialog, cx)),
                Key::Enter => Some(self.update(Msg::SubmitRunDialog, cx)),
                _ => self
                    .run_dialog
                    .as_ref()
                    .map(|field| field.key(key, cx).redraw()),
            };
        }

        // Ctrl+F focuses search bar
        if key.modifiers.ctrl && key.code == KEY_F {
            self.search_focused = true;
            self.search.set_focus(true);
            return Some(Redraw::View);
        }

        // F5 refreshes telemetry immediately
        if key.code == KEY_F5 {
            return Some(self.update(Msg::RefreshNow, cx));
        }

        if self.search_focused {
            if key.key == Key::Escape {
                self.search = TextField::new(String::new());
                self.search_focused = false;
                self.search.set_focus(false);
                return Some(Redraw::View);
            }
            let res = self.search.key(key, cx);
            return Some(res.redraw());
        }

        // Delete ends selected task
        if key.key == Key::Delete && self.selected_pid.is_some() {
            return Some(self.update(Msg::SignalSelected(ProcessSignal::Terminate), cx));
        }

        // Number keys 1..=6 switch tabs when not typing in search
        if !key.modifiers.ctrl {
            let page = match key.code {
                KEY_1 => Some(Page::Processes),
                KEY_2 => Some(Page::Performance),
                KEY_3 => Some(Page::AppHistory),
                KEY_4 => Some(Page::Startup),
                KEY_5 => Some(Page::Details),
                KEY_6 => Some(Page::Services),
                _ => None,
            };
            if let Some(page) = page {
                return Some(self.update(Msg::SelectPage(page), cx));
            }
        }
        None
    }

    fn on_clipboard(&mut self, text: String, _: &mut UpdateCx) -> Redraw {
        if let Some(field) = &self.run_dialog {
            return field.paste(&text).redraw();
        }
        if self.search_focused {
            return self.search.paste(&text).redraw();
        }
        Redraw::None
    }

    fn sources(&self) -> SourceSet<'_> {
        self.config
            .as_ref()
            .map_or_else(SourceSet::new, |(_, watcher)| {
                SourceSet::single(Source::new(1, watcher.as_fd()))
            })
    }

    fn on_source(&mut self, _: u32, cx: &mut UpdateCx) -> Redraw {
        if let Some((store, watcher)) = &mut self.config
            && watcher.changed().unwrap_or(false)
            && store.reload().unwrap_or(false)
        {
            self.sync_config(cx);
            return Redraw::View;
        }
        Redraw::None
    }

    fn next_deadline(&self) -> Option<Instant> {
        let editor_deadline = if let Some(field) = &self.run_dialog {
            field.deadline()
        } else if self.search_focused {
            self.search.deadline()
        } else {
            None
        };
        editor_deadline
            .into_iter()
            .chain(self.next_sample)
            .chain(self.status_expires)
            .min()
    }

    fn on_deadline(&mut self, now: Instant, cx: &mut UpdateCx) -> Redraw {
        let mut redraw = Redraw::None;
        if let Some(field) = &self.run_dialog {
            redraw = redraw.max(field.tick(now));
        } else if self.search_focused {
            redraw = redraw.max(self.search.tick(now));
        }
        if self.status_expires.is_some_and(|exp| exp <= now) {
            self.status_expires = None;
            self.status_message = None;
            redraw = Redraw::View;
        }
        if self.next_sample.is_some_and(|due| due <= now) {
            self.reap_children();
            if cx.frame_unseen() {
                // The last sample never reached the screen: nobody is
                // looking, so stop reading /proc until a frame is shown.
                self.next_sample = None;
                self.asleep = true;
            } else {
                self.telemetry.sample(&self.apps, now, self.sample_scope());
                self.schedule_next_sample(now);
                redraw = Redraw::View;
            }
        }
        redraw
    }

    fn on_frame_shown(&mut self, surface: SurfaceId, _: &mut UpdateCx) -> Redraw {
        if surface != SurfaceId::PRIMARY || !std::mem::take(&mut self.asleep) {
            return Redraw::None;
        }
        // Shown again: catch up at once, then resume the cadence.
        let now = Instant::now();
        if self.speed.interval().is_some() {
            self.telemetry.sample(&self.apps, now, self.sample_scope());
        }
        self.schedule_next_sample(now);
        Redraw::View
    }
}

fn main() -> io::Result<()> {
    let _ = crystal_sys::process::return_large_allocations();
    // Telemetry samples run on 0.5s–4s cadences; allow the kernel to coalesce
    // timer wakeups with nearby interrupts to save laptop battery.
    let _ = crystal_sys::process::set_timer_slack(Duration::from_millis(25));
    let app = Quartz::new();
    run_with_options(
        SurfaceSpec::toplevel("Quartz — Task Manager", APP_ID, (1040, 680)),
        RunOptions {
            ui_font_only: true,
            ..RunOptions::default()
        },
        app,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paused_speed_clears_sampling_deadline() {
        let mut app = Quartz::new();
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        assert!(app.next_sample.is_some());
        // Unfocused window throttles to >= 4s; focused window runs at 1s.
        assert_eq!(app.effective_interval(), Some(Duration::from_secs(4)));
        app.on_keyboard_focus(true, &mut cx);
        assert_eq!(app.effective_interval(), Some(Duration::from_secs(1)));
        // Normal -> Low -> Paused
        app.update(Msg::CycleSpeed, &mut cx);
        assert_eq!(app.speed, UpdateSpeed::Low);
        app.update(Msg::CycleSpeed, &mut cx);
        assert_eq!(app.speed, UpdateSpeed::Paused);
        assert_eq!(app.next_sample, None);
    }

    #[test]
    fn sampling_sleeps_while_unseen_and_resumes_when_shown() {
        let mut app = Quartz::new();
        let due = app.next_sample.expect("sampling armed");
        // The previous frame never reached the screen: stop sampling.
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY).with_frame_unseen(true);
        assert_eq!(app.on_deadline(due, &mut cx), Redraw::None);
        assert_eq!(app.next_sample, None);
        assert!(app.asleep);
        // A shown frame wakes it with an immediate sample and a new deadline.
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        assert_eq!(
            app.on_frame_shown(SurfaceId::PRIMARY, &mut cx),
            Redraw::View
        );
        assert!(!app.asleep);
        assert!(app.next_sample.is_some());
        // Later frames while awake change nothing.
        assert_eq!(
            app.on_frame_shown(SurfaceId::PRIMARY, &mut cx),
            Redraw::None
        );
    }

    #[test]
    fn switching_pages_and_sorting_updates_state() {
        let mut app = Quartz::new();
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        app.update(Msg::SelectPage(Page::Performance), &mut cx);
        assert_eq!(app.page, Page::Performance);
        app.update(Msg::ToggleLogicalProcessors, &mut cx);
        assert!(app.logical_processors);
        app.update(Msg::SortBy(SortColumn::Memory), &mut cx);
        assert_eq!(app.sort_column, SortColumn::Memory);
        assert!(!app.sort_ascending);
        app.update(Msg::SortBy(SortColumn::Memory), &mut cx);
        assert!(app.sort_ascending);
        app.update(Msg::ToggleGroup("Firefox".into()), &mut cx);
        assert!(app.expanded_groups.contains("Firefox"));
        app.update(Msg::ToggleGroup("Firefox".into()), &mut cx);
        assert!(!app.expanded_groups.contains("Firefox"));
    }

    #[test]
    fn renders_cleanly_across_standard_and_odd_window_sizes() {
        use crystal_renderer::{SoftwareFont, Tokens};
        use crystal_ui::HeadlessSurface;
        use crystal_ui::geom::Scale;

        let Ok(font) = SoftwareFont::open_default() else {
            return;
        };
        let mut app = Quartz::new();
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        // Ensure a realistic GPU entry exists even on headless CI without DRM.
        if app.telemetry.gpus.is_empty() {
            app.telemetry.gpus.push(crate::telemetry::GpuTelemetry {
                card: "card0".into(),
                name: "Intel Iris Xe Graphics".into(),
                driver: "i915".into(),
                pci_slot: "0000:00:02.0".into(),
                utilization_percent: 24.0,
                freq_mhz: Some(650),
                max_freq_mhz: Some(1250),
                vram_used_bytes: None,
                vram_total_bytes: None,
                shared_total_bytes: 8 * 1024 * 1024 * 1024,
                shared_used_bytes: None,
                temp_c: Some(48),
                util_history: Default::default(),
                vram_history: Default::default(),
            });
        }

        // Standard, narrow, phone, tiling, and odd/prime dimensions
        let sizes: &[(u32, u32)] = &[
            (361, 641),
            (481, 599),
            (513, 487),
            (639, 711),
            (640, 480),
            (733, 519),
            (853, 601),
            (967, 613),
            (1040, 680),
            (1279, 721),
            (1920, 1080),
        ];

        let mut surface: HeadlessSurface<Msg> =
            HeadlessSurface::new(1040, 680, Scale::default(), font);
        surface.set_tokens(Tokens::default());

        for &(w, h) in sizes {
            surface.surface.configure(w, h, Scale::default());
            let compact = w < 640;

            for page in [
                Page::Processes,
                Page::Performance,
                Page::AppHistory,
                Page::Startup,
                Page::Details,
            ] {
                app.update(Msg::SelectPage(page), &mut cx);
                if page == Page::Performance {
                    for target in [
                        PerfTarget::Cpu,
                        PerfTarget::Memory,
                        PerfTarget::Gpu(0),
                        PerfTarget::Power,
                    ] {
                        app.update(Msg::SelectPerf(target), &mut cx);
                        let frame = surface.render_node(views::render(&app, w as f32, compact));
                        assert_eq!((frame.width, frame.height), (w, h));
                    }
                } else {
                    let frame = surface.render_node(views::render(&app, w as f32, compact));
                    assert_eq!((frame.width, frame.height), (w, h));
                }
            }
        }
    }
}
