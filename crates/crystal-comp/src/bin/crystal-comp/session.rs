//! The compositor session: everything `run` sets up, and one turn of its
//! event loop split into the steps it takes in order.

use super::{
    BELL_FLASH_INTERVAL, BELL_FLASH_TIME, FADE_IN_DURATION, FADE_OUT_HARD_CAP, FRAME_INTERVAL,
    HeldCaptures, KEY_F11, KEY_F12, LockKeys, POWER_SAVER_FRAME_INTERVAL, STARTUP_READY_TIMEOUT,
    ScreenTransition, apply_input_config, layer, output_description, provisional_wallpaper_luma,
    report_shown, serve_captures, sync_client_buffers, to_phys_rect, touch,
};
use crate::apps::{browser_command, terminal_command};
use crate::heads::Heads;
use crate::options::{Options, resolve_scale_120};
use crate::scenario::{CAPTURE_SETTLE, Capture, InputScript, Scenario};
#[cfg(target_os = "linux")]
use crate::supervise::start_xwayland;
use crate::supervise::{
    ConsumerSupervisor, SessionChild, ShellSupervisor, client_env, sibling_executable,
    spawn_debug_apps, spawn_desktop, with_exit_notifier,
};
use crystal_comp::a11y::ConsumerKind;
use crystal_comp::desktop::{
    Backend, DamageHistory, DebugSnapshot, DesktopState, InputEvent, PresentedFrame,
};
use crystal_comp::inner::{HeldPixels, InnerServer, SurfaceKind};
use crystal_renderer::color::ColorFilter;
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::poll::PollFd;
use std::collections::HashMap;
use std::error::Error;
use std::ops::ControlFlow;
use std::process::{Child, Command};
use std::sync::Arc;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Whether the loop goes on (`Continue`) or the session ends (`Break`).
type Flow<T = ()> = ControlFlow<(), T>;

/// The deadlines a turn of the loop leaves for the wait at its end.
#[derive(Default)]
struct Deadlines {
    /// Power saver holds the next frame until then.
    render_pace_at: Option<Instant>,
    /// The next frame of a fade, or the end of waiting for startup.
    transition_tick_at: Option<Instant>,
    /// When frame callbacks of commits that showed nothing go out.
    frame_tick_at: Option<Instant>,
    /// When buffers of large uploads go, once, after drawing stopped.
    trim_uploads_at: Option<Instant>,
}

pub(super) struct Session<'a, B: Backend> {
    options: &'a Options,
    backend: B,
    inner: InnerServer,
    config: crystal_config::ConfigStore,
    config_watcher: crystal_config::ConfigWatcher,
    active_scale_120: u32,
    /// The primary display's desktop.
    desktop: DesktopState,
    /// Every other display.
    heads: Heads,
    /// The provisional wallpaper luma, decoded once per wallpaper value,
    /// not on every config change until the shell's wallpaper is measured.
    provisional: Option<(String, Option<f32>)>,
    last_idle_inhibited: bool,
    /// Night Light, the ICC profile, and HDR; re-applied when the config or
    /// the schedule changes, and published to wp_color_management_v1.
    color: crystal_comp::color::ColorController,
    color_filter: ColorFilter,
    published_color: Option<crystal_comp::inner::OutputDescription>,
    /// The other displays' colour descriptions, as last published.
    published_head_colors: Vec<(String, crystal_comp::inner::OutputDescription)>,
    power_saver: bool,
    #[cfg(target_os = "linux")]
    xwayland: Option<crystal_comp::xwayland::Xwayland>,
    shell: ShellSupervisor,
    kiosk: Option<SessionChild>,
    desktop_client: Option<SessionChild>,
    debug_apps_pending: bool,
    debug_children: Vec<SessionChild>,
    /// Apps started for shortcuts, each with a descriptor that becomes
    /// readable when it exits, so an idle loop wakes to reap it.
    launched: Vec<(Child, Option<OwnedFd>)>,
    scenario: Scenario<'a>,
    surfaces_changed: bool,
    last_lock_key: Option<u64>,
    /// `InnerServer::buffer_generation` of the snapshots the layers came
    /// from, and of the most recently presented frame (buffers replaced by
    /// a newer commit stay held until the flip away from the previous frame
    /// finishes).
    layers_generation: u64,
    /// Idle windows shown from the GPU's copy alone: `(client, surface)` and
    /// the commit it must hold.
    packed_layers: Vec<(u64, u32, DamageHistory, HeldPixels)>,
    presented_generation: u64,
    capture_quiet_until: Option<Instant>,
    drag_frame: i32,
    /// When the last frame was presented, to pace frame callbacks of
    /// commits that changed nothing on screen.
    last_presented: Instant,
    /// The drawn frame whose presentation feedback waits for the backend
    /// to show it.
    awaiting_shown: Option<u64>,
    /// The pointer confinement the backend has.
    last_confinement: Option<Arc<[crystal_renderer::Rect]>>,
    /// A shown surface waits on frame callbacks a rendered frame did not
    /// release.
    frame_tick_wanted: bool,
    drag_origin: (f64, f64),
    exit_at: Option<Instant>,
    script: InputScript,
    lock_screen: crystal_comp::lock::LockScreen,
    /// When to tell the shell a requested lock is on screen (sleep waits).
    lock_shown: crystal_comp::lock::LockShown,
    /// Where the pointer is while locked, for the lock screen's media
    /// buttons.
    lock_pointer: (f64, f64),
    touch_input: touch::TouchInput,
    /// True after a touch down until a physical keyboard key is pressed
    /// (keeps the on-screen keyboard available in touch sessions without
    /// spawning it on desktop-only sessions).
    touch_active: bool,
    /// The touchscreen while the screen reader listens.
    reader_touch: crate::reader_touch::ReaderGestures,
    /// The AI connection's `drag`, while it runs.
    agent_drag: Option<crate::agent_drag::DragRun>,
    lock_keys: LockKeys,
    bell_flash_started: Option<Instant>,
    bell_flash_until: Option<Instant>,
    /// The frame each capture client last got, for changed-only captures.
    capture_frames: HashMap<u64, u64>,
    /// Next-change captures held until a new frame is drawn.
    capture_held: HeldCaptures,
    /// The screen reader, switched on in Settings. The agent is not
    /// supervised: it runs only for AI connection sessions (`agents`).
    consumers: [ConsumerSupervisor; 1],
    agents: crystal_comp::agent::AgentSessions,
    /// Composed input and the emoji picker (`crystal-ime`).
    ime: crystal_comp::ime::ImeSupervisor,
    /// The AT-SPI bridge (`crystal-atspi`): other toolkits' apps for the
    /// screen reader and the AI connection.
    atspi: crystal_comp::atspi::AtspiSupervisor,
    captures: crystal_comp::capture::Captures,
    transition: ScreenTransition,
    startup_surfaces_ready: bool,
    /// Tracks transitions into blanked/lid-closed/inactive state so dormant
    /// shadow and glass buffers are released once per transition.
    was_output_active: bool,
}

/// Applies the compositor's share of `config`.
fn apply_config(
    desktop: &mut DesktopState,
    inner: &InnerServer,
    config: &crystal_config::Config,
    options: &Options,
    provisional: &mut Option<(String, Option<f32>)>,
) {
    desktop.set_blur_radius(config.effective_blur_radius());
    desktop.set_accent(config.accent_rgb());
    desktop.set_text_scale(crystal_config::text_scale(
        config.preference("text_size", "Default"),
    ));
    let now = (!options.deterministic)
        .then(crystal_sys::time::local_time)
        .flatten();
    let effective_wallpaper = config.effective_wallpaper(now);
    desktop.set_wallpaper_preset(
        (!options.deterministic)
            .then(|| crystal_config::WallpaperPreset::parse(effective_wallpaper))
            .flatten(),
    );
    if !desktop.has_measured_wallpaper() {
        let wallpaper = effective_wallpaper;
        let luma = match provisional.as_ref() {
            Some((value, luma)) if value == wallpaper => *luma,
            _ => {
                let luma = provisional_wallpaper_luma(wallpaper);
                *provisional = Some((wallpaper.to_owned(), luma));
                luma
            }
        };
        desktop.set_provisional_luma(luma);
    }
    inner.set_animations_enabled(config.motion_enabled() && !options.no_animations);
    inner.set_jelly_windows(config.jelly_windows_enabled() && !options.no_animations);
    let percent =
        |key: &str, default: &str| config.preference(key, default).parse::<u8>().unwrap_or(50);
    inner.set_repeat_info(
        crystal_config::repeat_rate_hz(percent("repeat_rate", crystal_config::DEFAULT_REPEAT_RATE))
            as i32,
        crystal_config::repeat_delay_ms(percent(
            "repeat_delay",
            crystal_config::DEFAULT_REPEAT_DELAY,
        )) as i32,
    );
    inner.set_visual_bell(
        config.preference("visual_bell", "off") == "on" && !config.quick.do_not_disturb,
    );
    inner.set_right_alt_super(crystal_comp::inner::RightAlt::from_preference(
        config.preference("right_alt_super", "auto"),
    ));
    inner.set_wm_config(
        config.window_rules.clone(),
        config.hot_corners,
        config.shortcuts.clone(),
        config.session_restore,
    );
    inner.set_a11y_policy(
        config.accessibility.screen_reader,
        assistant_settings(config, options),
    );
    if !options.deterministic {
        desktop.update_magnifier(|magnifier| magnifier.configure(config));
        let size = |choice: &str| crystal_config::pointer_size(choice) as f32;
        desktop
            .set_pointer_scale(size(config.preference("pointer_size", "Normal")) / size("Normal"));
    }
    inner.set_theme(desktop.theme_wire());
    inner.set_surface_themes(desktop.surface_theme_wires());
}

/// Hands `config`'s colour settings to the backend; returns the
/// screen-wide filter.
fn apply_color<B: Backend>(
    color: &mut crystal_comp::color::ColorController,
    backend: &mut B,
    config: &crystal_config::Config,
    options: &Options,
) -> ColorFilter {
    let wanted = color.update(config, options.deterministic);
    backend.set_color(&wanted);
    wanted.filter
}

/// The display Refract's choice makes the main one.
fn main_display<'c>(config: &'c crystal_config::Config, options: &Options) -> Option<&'c str> {
    config.main_display().filter(|_| !options.deterministic)
}

fn consumer_wanted(config: &crystal_config::Config, kind: ConsumerKind, options: &Options) -> bool {
    !options.deterministic
        && match kind {
            ConsumerKind::ScreenReader => config.accessibility.screen_reader,
            // Started per AI connection session, never kept running.
            ConsumerKind::Agent => false,
        }
}

fn ime_engine(config: &crystal_config::Config, options: &Options) -> crystal_comp::ime::Engine {
    if options.deterministic {
        crystal_comp::ime::Engine::None
    } else {
        crystal_comp::ime::Engine::from_preference(
            config.preference("input_method", "auto"),
            std::env::var_os("PATH").as_deref(),
        )
    }
}

fn set_keyboard_config(
    lock_screen: &mut crystal_comp::lock::LockScreen,
    inner: &InnerServer,
    config: &crystal_config::Config,
) {
    lock_screen.set_xkb_config(
        &config.keyboard_layout,
        &config.keyboard_variant,
        &config.keyboard_options,
        &config.keyboard_model,
    );
    inner.set_search_layout(
        &config.keyboard_layout,
        &config.keyboard_variant,
        &config.keyboard_options,
        &config.keyboard_model,
    );
}

/// Starts `options.kiosk`'s program, if any.
fn start_kiosk(inner: &InnerServer, options: &Options) -> Result<Option<SessionChild>> {
    let Some((program, args)) = &options.kiosk else {
        return Ok(None);
    };
    let mut command = Command::new(program);
    command.args(args).envs(client_env(inner));
    if options.no_animations {
        command.env("CRYSTAL_DISABLE_ANIMATIONS", "1");
    }
    Ok(Some(SessionChild::new(crystal_sys::process::spawn(
        &mut command,
    )?)?))
}

/// Points child processes at the X11 display, if one runs. Before any
/// child starts: they all get its `DISPLAY`, or none at all (a nested
/// session must not send X11 apps to the host's display). X11 apps compose
/// text through the engine's own XIM server (`XMODIFIERS`), which
/// `crystal-ime` points at this display.
#[cfg(target_os = "linux")]
fn set_x11_environment(
    xwayland: Option<&crystal_comp::xwayland::Xwayland>,
    config: &crystal_config::Config,
) {
    crystal_sys::process::set_child_environment(vec![
        (
            "DISPLAY".to_owned(),
            xwayland.map(crystal_comp::xwayland::Xwayland::display_name),
        ),
        (
            "XMODIFIERS".to_owned(),
            xwayland
                .and_then(|_| {
                    crystal_comp::ime::Engine::from_preference(
                        config.preference("input_method", "auto"),
                        std::env::var_os("PATH").as_deref(),
                    )
                    .xmodifiers()
                })
                .map(str::to_owned),
        ),
    ]);
}

/// The AI connection settings in force: `config`'s, or everything on with
/// `--dev-allow-agent` (the person's excluded apps stay excluded).
fn assistant_settings(
    config: &crystal_config::Config,
    options: &Options,
) -> crystal_config::AssistantSettings {
    let mut assistant = config.assistant.clone();
    if options.dev_allow_agent {
        assistant.enabled = true;
        assistant.act = true;
    }
    assistant
}

fn warn_insecure_consumers() {
    eprintln!(
        "WARNING: --insecure-dev-consumers: accessibility consumers are trusted from {} \
         whoever owns it. Any process of this user can replace them and \
         read every window. Never use this outside development.",
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.display().to_string()))
            .unwrap_or_else(|| "the compositor's directory".into())
    );
}

/// Spawns `command` for a shortcut, reaped when it exits.
fn launch(launched: &mut Vec<(Child, Option<OwnedFd>)>, mut command: Command, what: &str) {
    match crystal_sys::process::spawn(&mut command) {
        Ok(child) => launched.push(with_exit_notifier(child)),
        Err(error) => eprintln!("failed to launch {what}: {error}"),
    }
}

/// Whether the renderer can draw a window at `history` without its pixels.
fn gpu_has<B: Backend>(
    backend: &B,
    (client, surface): (u64, u32),
    history: &DamageHistory,
    held: &HeldPixels,
) -> bool {
    held.patched().map_or_else(
        || backend.has_uploaded_surface(client, surface, history),
        |patched| backend.can_patch_surface(client, surface, &patched),
    )
}

fn remaining(at: Instant) -> Duration {
    at.saturating_duration_since(Instant::now())
}

impl<'a, B: Backend> Session<'a, B> {
    /// Starts the inner server and every child, in the order they need.
    pub(super) fn start(mut backend: B, options: &'a Options) -> Result<Self> {
        let runtime = crystal_sys::dirs::runtime_dir().ok_or("XDG_RUNTIME_DIR is unset")?;
        let inner = InnerServer::start(&runtime)?;
        let (config, _) =
            crystal_config::ConfigStore::open_resilient(crystal_config::config_path()?)?;
        let config_watcher = crystal_config::ConfigWatcher::new(config.path())?;
        // Publish the real output size and scale before any client can create
        // a toplevel; initial window placement and fractional scale derive
        // from it.
        backend.set_main_display(main_display(config.current(), options));
        let (width, height) = backend.size();
        let active_scale_120 = resolve_scale_120(
            options,
            config.current(),
            backend.scale_120(),
            width,
            height,
            backend.primary_name(),
        );
        inner.set_output_geometry(width, height, active_scale_120);
        sync_client_buffers(&inner, &backend)?;
        if options.floating
            || options.maximize_debug_app
            || matches!(
                options.decoration_hover.as_deref(),
                Some("minimize" | "maximize")
            )
        {
            inner.set_layout_mode(crystal_comp::wm::LayoutMode::Floating);
            let _ = inner.tick_animations(Instant::now() + Duration::from_secs(2));
        }
        println!("inner Wayland display: {}", inner.display_name());
        // Theme state exists before the shell connects: its first frames use
        // the configured wallpaper's side, not a default.
        let mut desktop = DesktopState::new(width, height);
        desktop.set_damage_overlay(options.damage_overlay);
        desktop.set_frame_stats(options.frame_stats);
        desktop.set_debug_overlay(options.debug_overlay);
        desktop.set_deterministic_metrics(options.deterministic);
        desktop.set_blur_enabled(!options.no_blur);
        desktop.set_kiosk_mode(options.kiosk.is_some());
        desktop.set_output_geometry_120(width, height, active_scale_120);
        let mut provisional = None;
        apply_config(
            &mut desktop,
            &inner,
            config.current(),
            options,
            &mut provisional,
        );
        if !options.deterministic {
            inner.load_session();
        }
        let last_idle_inhibited = false;
        apply_input_config(&mut backend, config.current(), options, last_idle_inhibited);
        let mut color = crystal_comp::color::ColorController::default();
        let color_filter = apply_color(&mut color, &mut backend, config.current(), options);
        inner.set_keyboard_layout_config(
            backend.num_keyboard_layouts(),
            config.current().keyboard_per_window,
        );
        let power_saver = config.current().quick.power_saver && !options.deterministic;
        desktop.set_power_saver(power_saver);
        let mut heads = Heads::new();
        heads.relayout(
            &mut backend,
            &inner,
            options,
            config.current(),
            active_scale_120,
        );
        heads.set_color_filter(color_filter);
        #[cfg(target_os = "linux")]
        let xwayland = start_xwayland(options, config.current());
        #[cfg(target_os = "linux")]
        set_x11_environment(xwayland.as_ref(), config.current());
        // Before the shell: every app it starts gets the private bus.
        let atspi = crystal_comp::atspi::AtspiSupervisor::new(
            &inner,
            options.insecure_dev_consumers,
            options.deterministic,
        );
        let shell = if options.kiosk.is_some() {
            ShellSupervisor::disabled()
        } else {
            ShellSupervisor::start(&inner, options)?
        };
        let kiosk = start_kiosk(&inner, options)?;
        let desktop_client = if options.deterministic || options.kiosk.is_some() {
            None
        } else {
            match spawn_desktop(&inner, options) {
                Ok(process) => Some(process),
                Err(e) => {
                    eprintln!("crystal-lattice desktop: {e}");
                    None
                }
            }
        };
        let debug_apps_pending =
            options.deterministic && shell.enabled && !options.debug_apps.is_empty();
        let debug_children = if debug_apps_pending {
            Vec::new()
        } else {
            spawn_debug_apps(&inner, options)?
        };
        let scenario = Scenario {
            options,
            applied: false,
            capture: Capture::Waiting,
            started: Instant::now(),
        };
        let last_presented = Instant::now();
        let exit_at = options.exit_delay.map(|delay| Instant::now() + delay);
        let script = match options.input_script.as_deref() {
            Some(path) => InputScript::load(path)?,
            None => InputScript::default(),
        };
        let mut lock_screen = crystal_comp::lock::LockScreen::new()?;
        set_keyboard_config(&mut lock_screen, &inner, config.current());
        if options.insecure_dev_consumers {
            warn_insecure_consumers();
        }
        #[cfg(debug_assertions)]
        if options.dev_allow_agent {
            eprintln!(
                "WARNING: --dev-allow-agent: any program of this user can read and control \
                 this session through crystal-agent, unasked."
            );
            inner.allow_agents_unasked();
        }
        let mut consumers = [ConsumerSupervisor::new(
            ConsumerKind::ScreenReader,
            options.insecure_dev_consumers,
        )];
        for consumer in &mut consumers {
            let wanted = consumer_wanted(config.current(), consumer.kind, options);
            consumer.set_wanted(&inner, wanted);
        }
        let mut ime = crystal_comp::ime::ImeSupervisor::new(options.insecure_dev_consumers);
        let captures = crystal_comp::capture::Captures::new(options.insecure_dev_consumers);
        ime.set_engine(&inner, ime_engine(config.current(), options));
        let transition = if !options.deterministic
            && options.capture.is_none()
            && (shell.enabled || kiosk.is_some())
        {
            ScreenTransition::WaitingForStartup {
                deadline: Instant::now() + STARTUP_READY_TIMEOUT,
            }
        } else {
            ScreenTransition::Idle
        };
        let startup_surfaces_ready = matches!(transition, ScreenTransition::Idle);
        Ok(Self {
            options,
            backend,
            inner,
            config,
            config_watcher,
            active_scale_120,
            desktop,
            heads,
            provisional,
            last_idle_inhibited,
            color,
            color_filter,
            published_color: None,
            published_head_colors: Vec::new(),
            power_saver,
            #[cfg(target_os = "linux")]
            xwayland,
            shell,
            kiosk,
            desktop_client,
            debug_apps_pending,
            debug_children,
            launched: Vec::new(),
            scenario,
            surfaces_changed: true,
            last_lock_key: None,
            layers_generation: 0,
            packed_layers: Vec::new(),
            presented_generation: 0,
            capture_quiet_until: None,
            drag_frame: 0,
            last_presented,
            awaiting_shown: None,
            last_confinement: None,
            frame_tick_wanted: false,
            drag_origin: (0.0, 0.0),
            exit_at,
            script,
            lock_screen,
            lock_shown: crystal_comp::lock::LockShown::default(),
            lock_pointer: (0.0, 0.0),
            touch_input: touch::TouchInput::default(),
            touch_active: false,
            reader_touch: crate::reader_touch::ReaderGestures::default(),
            agent_drag: None,
            lock_keys: LockKeys::default(),
            bell_flash_started: None,
            bell_flash_until: None,
            capture_frames: HashMap::new(),
            capture_held: HeldCaptures::default(),
            consumers,
            agents: crystal_comp::agent::AgentSessions::new(options.insecure_dev_consumers),
            ime,
            atspi,
            captures,
            transition,
            startup_surfaces_ready,
            was_output_active: true,
        })
    }

    /// Runs the event loop until the session ends.
    pub(super) fn run(mut self) -> Result<()> {
        while self.turn()?.is_continue() {}
        Ok(())
    }

    /// One turn of the event loop: take what happened, draw, then wait.
    fn turn(&mut self) -> Result<Flow> {
        if self.finished()? {
            return Ok(Flow::Break(()));
        }
        self.follow_config()?;
        self.supervise();
        let animations_enabled = self.animations_enabled();
        let mut exit_requested = self.inner.take_logout_request();
        if exit_requested && !self.options.deterministic {
            self.inner.save_session();
        }
        self.follow_lock();
        self.launch_requested();
        self.sync_pointer();
        if !self.route_input()? || !self.run_agent_drag()? {
            exit_requested = true;
        }
        if exit_requested && self.begin_exit(animations_enabled).is_break() {
            return Ok(Flow::Break(()));
        }
        self.update_effects();
        let logical_output_height = self.update_output_geometry();
        if self.acceptance_drag()?.is_break() {
            return Ok(Flow::Break(()));
        }
        self.refresh_scene(logical_output_height)?;
        if !self.heads.any_pending(&mut self.backend) {
            // The last presented frame reached the display: client dma-bufs
            // it replaced are no longer being read or scanned out.
            self.inner.release_buffers(self.presented_generation);
        }
        let frame_interval = if self.power_saver {
            POWER_SAVER_FRAME_INTERVAL
        } else {
            FRAME_INTERVAL
        };
        if self.advance_transition(animations_enabled).is_break() {
            return Ok(Flow::Break(()));
        }
        let Flow::Continue(mut deadlines) = self.present(frame_interval)? else {
            return Ok(Flow::Break(()));
        };
        deadlines.frame_tick_at = self.release_frame_callbacks(frame_interval);
        deadlines.trim_uploads_at = self.backend.trim_uploads(Instant::now());
        self.publish_output()?;
        if self.write_capture()?.is_break() {
            return Ok(Flow::Break(()));
        }
        self.gate_a11y();
        if self.backend.has_buffered_work()
            || (self.options.acceptance_drag
                && self.scenario.capture == Capture::Done
                && !self.backend.frame_pending())
        {
            return Ok(Flow::Continue(()));
        }
        // Rebuilt only when something it shows changed, not every wakeup.
        let lock_key = self.lock_screen.view_key();
        if lock_key.is_some() && lock_key != self.last_lock_key {
            self.set_lock_view();
        }
        self.last_lock_key = lock_key;
        self.wait(&deadlines)?;
        Ok(Flow::Continue(()))
    }

    /// Shows the lock screen's current view on every head.
    fn set_lock_view(&mut self) {
        let view = self.lock_screen.view();
        for desktop in self.heads.desktops() {
            desktop.set_lock_screen(view.clone());
        }
        self.desktop.set_lock_screen(view);
    }

    /// The startup and exit fade, on every head.
    fn set_veil(&mut self, alpha: u8) {
        self.desktop.set_transition_veil(alpha);
        for desktop in self.heads.desktops() {
            desktop.set_transition_veil(alpha);
        }
    }

    /// Tells clients each surface's theme, from whichever head shows it.
    fn publish_surface_themes(&self) {
        match self.heads.surface_themes(&self.desktop) {
            Some(themes) => self.inner.set_surface_themes(&themes),
            None => self
                .inner
                .set_surface_themes(self.desktop.surface_theme_wires()),
        }
    }

    /// Presentation feedback for the last drawn frame, once its head shows
    /// it.
    fn report_shown(&mut self) {
        if self.heads.is_single() {
            report_shown(&mut self.backend, &self.inner, &mut self.awaiting_shown);
        } else {
            self.heads
                .report_shown(&mut self.backend, &self.inner, &mut self.awaiting_shown);
        }
    }

    fn animations_enabled(&self) -> bool {
        self.config.current().motion_enabled() && !self.options.no_animations
    }

    /// Whether the session is over: its time is up, the input script or
    /// the kiosk program ended. A debug app that exits is an error.
    fn finished(&mut self) -> Result<bool> {
        if self.exit_at.is_some_and(|at| Instant::now() >= at) {
            return Ok(true);
        }
        if self
            .script
            .run_due(&self.inner, &mut self.desktop, &mut self.backend)?
        {
            self.surfaces_changed = true;
        }
        if self.script.finished_exit() {
            return Ok(true);
        }
        if let Some(process) = &mut self.kiosk
            && let Some(status) = process.child.try_wait()?
        {
            if !status.success() {
                eprintln!("crystal-comp: kiosk program exited with {status}");
            }
            return Ok(true);
        }
        for process in &mut self.debug_children {
            if let Some(status) = process.child.try_wait()? {
                return Err(
                    format!("debug app {} exited with {status}", process.child.id()).into(),
                );
            }
        }
        Ok(false)
    }

    /// Takes a changed config (from the file or Super+Ctrl+Enter) and
    /// Night Light's schedule.
    fn follow_config(&mut self) -> Result<()> {
        let options = self.options;
        // Super+Ctrl+Enter: the screen reader, like the Refract switch. The
        // saved file wakes the watcher too, but reload then finds nothing new.
        let mut config_changed = false;
        if self.inner.take_screen_reader_toggle() && !options.deterministic {
            let mut next = self.config.current().clone();
            next.accessibility.screen_reader = !next.accessibility.screen_reader;
            match self.config.save(next) {
                Ok(()) => config_changed = true,
                Err(error) => eprintln!("crystal-comp: screen reader switch not saved: {error}"),
            }
        }
        if self.config_watcher.changed()? && self.config.reload().unwrap_or(false) {
            config_changed = true;
        }
        if config_changed {
            let config = self.config.current();
            apply_config(
                &mut self.desktop,
                &self.inner,
                config,
                options,
                &mut self.provisional,
            );
            apply_input_config(&mut self.backend, config, options, self.last_idle_inhibited);
            // Before the colour: HDR can depend on which display is main.
            self.backend.set_main_display(main_display(config, options));
            self.color_filter = apply_color(&mut self.color, &mut self.backend, config, options);
            self.inner.set_keyboard_layout_config(
                self.backend.num_keyboard_layouts(),
                config.keyboard_per_window,
            );
            set_keyboard_config(&mut self.lock_screen, &self.inner, config);
            for consumer in &mut self.consumers {
                let wanted = consumer_wanted(config, consumer.kind, options);
                consumer.set_wanted(&self.inner, wanted);
            }
            if !assistant_settings(config, options).enabled {
                self.agents
                    .end_all(&self.inner, crystal_comp::a11y::wire::ENDED_DISABLED);
            }
            self.ime
                .set_engine(&self.inner, ime_engine(config, options));
            self.power_saver = config.quick.power_saver && !options.deterministic;
            self.desktop.set_power_saver(self.power_saver);
            for desktop in self.heads.desktops() {
                crate::heads::configure_head(desktop, config, options);
            }
            self.heads.dirty = true;
        }
        // Night Light's schedule: before rendering, so an HDR re-encode it
        // asks for is drawn in this iteration.
        if self.color.due() {
            self.color_filter = apply_color(
                &mut self.color,
                &mut self.backend,
                self.config.current(),
                options,
            );
        }
        Ok(())
    }

    /// Restarts and reaps the session's children; takes the keymap and
    /// layout switches.
    fn supervise(&mut self) {
        self.shell.supervise(&self.inner, self.options);
        #[cfg(target_os = "linux")]
        if let Some(xwayland) = self.xwayland.as_mut() {
            let inner = &self.inner;
            xwayland.supervise(Instant::now(), || client_env(inner));
        }
        for consumer in &mut self.consumers {
            consumer.supervise(&self.inner);
        }
        self.ime.supervise(&self.inner, Instant::now());
        self.atspi.supervise(&self.inner, Instant::now());
        // The engine serves X11 apps once their display runs (starting it
        // earlier would start Xwayland for nothing).
        #[cfg(target_os = "linux")]
        self.ime.set_x11_display(
            self.xwayland
                .as_ref()
                .filter(|xwayland| xwayland.is_running())
                .map(crystal_comp::xwayland::Xwayland::display_name),
        );
        if self.inner.take_emoji_picker_request() && !self.options.deterministic {
            self.ime.show_picker(&self.inner);
        }
        if !self.options.deterministic {
            let logical_width = (u64::from(self.backend.size().0) * 120
                / u64::from(self.active_scale_120.max(1)))
            .max(320) as u32;
            let osk_wanted =
                self.inner.is_phone() || self.backend.tablet_mode() || self.touch_active;
            self.ime.set_osk(&self.inner, osk_wanted, logical_width);
            if let Some(show) = self.inner.take_osk_request()
                && (!show || osk_wanted || self.backend.touch_available())
            {
                self.ime.set_osk_visible(&self.inner, show, logical_width);
            }
        }
        if self
            .desktop_client
            .as_mut()
            .is_some_and(|process| !matches!(process.child.try_wait(), Ok(None)))
        {
            self.desktop_client = None;
        }
        // Kept only while still running: an error (already reaped) drops it
        // too, or its readable exit descriptor would spin the loop.
        self.launched
            .retain_mut(|(child, _)| matches!(child.try_wait(), Ok(None)));
        if let Some(keymap) = self.backend.take_keymap() {
            self.inner.set_keymap(keymap.format, keymap.fd, keymap.size);
        }
        if let Some(group) = self.inner.take_keyboard_group_request() {
            self.backend.set_keyboard_group(group);
        }
    }

    /// Locks on request or idle, and follows the lock screen's media
    /// info and authentication.
    fn follow_lock(&mut self) {
        // The shell's lock (Super+L, Start, before sleep) or the idle lock.
        let lock_requested = self.inner.take_lock_request();
        if lock_requested {
            self.lock_shown.requested();
        }
        if (lock_requested || self.backend.take_idle_lock())
            && !self.options.deterministic
            && !self.lock_screen.is_active()
        {
            self.lock_screen.lock();
            self.lock_shown.locked();
            // A display that is off must not come back showing the desktop.
            self.backend.conceal();
            self.lock_keys = LockKeys::default();
            self.inner.set_session_locked(true);
            self.inner.set_a11y_gate(true, self.backend.output_active());
            self.inner
                .set_a11y_lock_screen(self.lock_screen.a11y_tree());
            self.set_lock_view();
            self.surfaces_changed = true;
        }
        if let Some((media, lines)) = self.inner.take_lock_info() {
            self.lock_screen.set_info(&media, &lines);
            if self.lock_screen.is_active() {
                self.set_lock_view();
                self.surfaces_changed = true;
            }
        }
        if self.lock_screen.poll_auth() {
            if !self.lock_screen.is_active() {
                self.inner.set_session_locked(false);
            }
            self.set_lock_view();
            self.surfaces_changed = true;
        }
    }

    /// Starts the apps shortcuts asked for: the terminal, captures, files,
    /// and the browser.
    fn launch_requested(&mut self) {
        let config = self.config.current();
        if self.inner.take_terminal_request() {
            let mut command =
                terminal_command(config.preference("default_terminal", "crystal.onyx"));
            command.envs(client_env(&self.inner));
            command.envs(config.toolkit_environment());
            launch(&mut self.launched, command, "terminal for Super+T");
        }
        // Print, or a launcher: start the root-owned install with the
        // compositor's own connection, the only one offered pixels.
        self.captures.reap();
        self.captures.launch_requested(&self.inner);
        // AI connection sessions: each asks the person before it sees
        // anything (crystal_comp::agent).
        self.agents.supervise(&self.inner);
        self.agents.launch_requested(
            &self.inner,
            assistant_settings(config, self.options).enabled && !self.options.deterministic,
        );
        if self.inner.take_files_request() {
            let mut command = Command::new(sibling_executable("crystal-lattice"));
            command.envs(client_env(&self.inner));
            if self.options.no_animations {
                command.arg("--no-animations");
            }
            launch(&mut self.launched, command, "Lattice for Super+E");
        }
        if self.inner.take_browser_request() {
            let mut command = browser_command(config.preference("default_browser", ""));
            command.envs(client_env(&self.inner));
            command.envs(config.toolkit_environment());
            launch(&mut self.launched, command, "default browser for Super+B");
        }
    }

    /// Hands pointer locks, confinement, and warps to the backend.
    fn sync_pointer(&mut self) {
        let active_scale_120 = self.active_scale_120;
        // A game holding the pointer locked keeps it still; the lock screen
        // always gets a moving pointer.
        self.backend
            .set_pointer_locked(!self.lock_screen.is_active() && self.inner.pointer_locked());
        // A confining client keeps the pointer in its region; the lock
        // screen frees it.
        let confinement = if self.lock_screen.is_active() {
            None
        } else {
            self.inner.pointer_confinement()
        };
        if confinement != self.last_confinement {
            let scale = |value: i32| value * active_scale_120 as i32 / 120;
            let size = |value: u32| (value * active_scale_120).div_ceil(120);
            self.backend
                .set_pointer_confinement(confinement.as_ref().map(|rects| {
                    rects
                        .iter()
                        .map(|rect| crystal_renderer::Rect {
                            x: scale(rect.x),
                            y: scale(rect.y),
                            width: size(rect.width),
                            height: size(rect.height),
                        })
                        .collect()
                }));
            self.last_confinement = confinement;
        }
        // A lock that ended puts the pointer where the game drew its own.
        if let Some((x, y)) = self.inner.take_pointer_warp() {
            let scale = f64::from(active_scale_120) / 120.0;
            self.backend.warp_pointer(x * scale, y * scale);
        }
        self.inner
            .set_touch_available(self.backend.touch_available());
    }

    /// Routes every pending input event. Returns whether the session keeps
    /// running (no event closed it).
    fn route_input(&mut self) -> Result<bool> {
        let mut running = true;
        loop {
            let event = match self.touch_input.pop() {
                Some(event) => event,
                None => match self.backend.poll_event()? {
                    Some(event) => event,
                    None => break,
                },
            };
            // Pointer motion usually changes no layer: it is checked against
            // `layers_key` below instead of rebuilding every snapshot.
            let motion = matches!(
                event,
                InputEvent::PointerMotion { .. } | InputEvent::PointerDelta { .. }
            );
            if !motion {
                self.surfaces_changed = true;
            }
            if self.options.deterministic {
                running &= event != InputEvent::Close;
                continue;
            }
            // With the screen reader on, the touchscreen explores and takes
            // its gestures; apps get no touches until the fingers lift.
            let touch = matches!(
                event,
                InputEvent::TouchDown { .. }
                    | InputEvent::TouchMotion { .. }
                    | InputEvent::TouchUp { .. }
                    | InputEvent::TouchFrame
                    | InputEvent::TouchCancel
            );
            if matches!(event, InputEvent::TouchDown { .. }) {
                self.touch_active = true;
            } else if matches!(event, InputEvent::Key { pressed: true, .. }) {
                self.touch_active = false;
            }
            if touch
                && (self.reader_touch.active()
                    || (self.inner.reader_listening() && !self.touch_input.busy()))
            {
                let inv = 120.0 / f64::from(self.active_scale_120.max(1));
                let actions = self.reader_touch.handle(&event, Instant::now(), inv);
                for action in actions {
                    match action {
                        crate::reader_touch::ReaderTouch::Explore(x, y) => {
                            self.inner.reader_explore(x, y);
                        }
                        crate::reader_touch::ReaderTouch::Command(command) => {
                            self.inner.reader_command(command);
                        }
                    }
                }
                continue;
            }
            let contact = matches!(
                event,
                InputEvent::TouchDown { .. }
                    | InputEvent::TouchMotion { .. }
                    | InputEvent::Tablet(_)
            );
            let translated = self.touch_input.translate(
                event,
                &self.inner,
                self.lock_screen.is_active(),
                self.active_scale_120,
            );
            // A pen over a tablet-aware window still moves the cursor.
            if let Some((x, y)) = self.touch_input.take_cursor() {
                self.backend.set_pointer_position(x, y);
                self.desktop
                    .handle_input(InputEvent::PointerMotion { x, y });
            }
            let Some(event) = translated else {
                continue;
            };
            // Mouse motion carries on from where a finger or pen left
            // the pointer.
            if contact && let InputEvent::PointerMotion { x, y } = event {
                self.backend.set_pointer_position(x, y);
            }
            if self.lock_screen.is_active() {
                running &= self.route_locked_input(event);
                continue;
            }
            running &= self.route_unlocked_input(event)?;
        }
        if !self.heads.is_single() {
            self.heads
                .move_pointer(self.desktop.pointer_position(), self.active_scale_120);
        }
        Ok(running)
    }

    /// Routes `event` while the lock screen is up. Returns false when it
    /// closes the session.
    fn route_locked_input(&mut self, event: InputEvent) -> bool {
        let scale = f64::from(self.active_scale_120);
        self.inner.track_locked_input(match event {
            InputEvent::PointerMotion { x, y } => InputEvent::PointerMotion {
                x: x * 120.0 / scale,
                y: y * 120.0 / scale,
            },
            event => event,
        });
        match event {
            InputEvent::Close => return false,
            // Volume, brightness, and playback keys still work.
            InputEvent::Key { key, pressed }
                if u16::try_from(key)
                    .is_ok_and(|key| crystal_sys::input::MEDIA_KEYS.contains(&key)) =>
            {
                if pressed {
                    self.inner.shell_media_key(key);
                }
            }
            // The screen reader's keys and its on/off shortcut work
            // here too; the password never sees them.
            InputEvent::Key { key, pressed }
                if self.lock_keys.take(
                    key,
                    pressed,
                    &self.inner,
                    &self.config.current().shortcuts,
                ) => {}
            InputEvent::Key { key, pressed } if self.lock_screen.handle_key(key, pressed) => {
                self.set_lock_view();
            }
            InputEvent::PointerMotion { x, y } => {
                self.lock_pointer = (x, y);
                // The magnifier follows the pointer here too.
                self.desktop.handle_input(event);
            }
            InputEvent::PointerButton { pressed: true, .. } => {
                if let Some(key) = self
                    .desktop
                    .lock_media_key_at(self.lock_pointer.0, self.lock_pointer.1)
                {
                    self.inner.shell_media_key(key);
                }
            }
            _ => {}
        }
        true
    }

    /// Starts, steps, and ends the AI connection's `drag`
    /// ([`crate::agent_drag`]). False when an event closed the session.
    fn run_agent_drag(&mut self) -> Result<bool> {
        use crate::agent_drag::{DragRun, Step};
        let now = Instant::now();
        let mut outcome = None;
        let events = match self.agent_drag.as_mut() {
            None => {
                let Some(drag) = self.inner.take_agent_drag() else {
                    return Ok(true);
                };
                let Some(to) = self.inner.agent_drop_point(&drag, false) else {
                    self.inner
                        .agent_drag_done(crystal_comp::a11y::wire::OUTCOME_REFUSED);
                    return Ok(true);
                };
                let (run, start) = DragRun::start(drag, to, now);
                self.agent_drag = Some(run);
                start
            }
            Some(run) => {
                let inner = &self.inner;
                let locked = self.lock_screen.is_active() || !self.backend.output_active();
                let drag = run.drag().clone();
                match run.advance(now, || inner.agent_drop_point(&drag, true), locked) {
                    None => return Ok(true),
                    Some(Step::Input(step)) => step,
                    Some(Step::Done(step, done)) => {
                        outcome = Some(done);
                        step
                    }
                }
            }
        };
        let scale = f64::from(self.active_scale_120) / 120.0;
        let mut running = true;
        for event in events {
            // The router takes logical pixels after the host's scale; the
            // input path starts from output pixels.
            let event = match event {
                InputEvent::PointerMotion { x, y } => InputEvent::PointerMotion {
                    x: x * scale,
                    y: y * scale,
                },
                event => event,
            };
            self.surfaces_changed = true;
            running &= self.route_unlocked_input(event)?;
        }
        if let Some(outcome) = outcome {
            self.agent_drag = None;
            self.inner.agent_drag_done(outcome);
        }
        Ok(running)
    }

    /// Routes `event` to the host window, the clients, and the desktop.
    /// Returns false when it closes the session.
    fn route_unlocked_input(&mut self, event: InputEvent) -> Result<bool> {
        let active_scale_120 = self.active_scale_120;
        let layers_before = (!self.surfaces_changed).then(|| self.inner.layers_key());
        match event {
            // Only a host window keeps F11 and F12; elsewhere apps get
            // them.
            InputEvent::Key {
                key: KEY_F11,
                pressed,
            } if self.backend.owns_window_keys() => {
                if pressed {
                    self.backend.toggle_fullscreen()?;
                }
                return Ok(true);
            }
            InputEvent::Key {
                key: KEY_F12,
                pressed,
            } if self.backend.owns_window_keys() => {
                if pressed {
                    self.desktop.toggle_debug_overlay();
                }
                return Ok(true);
            }
            InputEvent::PointerMotion { x, y } if active_scale_120 != 120 => {
                let inv = 120.0 / f64::from(active_scale_120);
                self.inner.forward_input(InputEvent::PointerMotion {
                    x: x * inv,
                    y: y * inv,
                });
            }
            InputEvent::PointerDelta {
                dx,
                dy,
                unaccel_dx,
                unaccel_dy,
            } if active_scale_120 != 120 => {
                let inv = 120.0 / f64::from(active_scale_120);
                self.inner.forward_input(InputEvent::PointerDelta {
                    dx: dx * inv,
                    dy: dy * inv,
                    unaccel_dx: unaccel_dx * inv,
                    unaccel_dy: unaccel_dy * inv,
                });
            }
            event => self.inner.forward_input(event),
        }
        if let Some(before) = layers_before {
            self.surfaces_changed |= self.inner.layers_key() != before;
        }
        let locked = self.inner.pointer_locked();
        self.backend.set_pointer_locked(locked);
        let mut running = true;
        // A locked pointer stays where it is on screen too (a nested
        // host keeps sending positions).
        if !(locked && matches!(event, InputEvent::PointerMotion { .. })) {
            running = self.desktop.handle_input(event);
        }
        self.desktop.set_cursor_shape(self.inner.cursor_shape());
        Ok(running)
    }

    /// Ends the session, after a fade out when it is seamless.
    fn begin_exit(&mut self, animations_enabled: bool) -> Flow {
        if self.options.seamless_exit
            && animations_enabled
            && self.backend.output_active()
            && matches!(
                self.transition,
                ScreenTransition::Idle | ScreenTransition::FadeIn { .. }
            )
        {
            self.transition = ScreenTransition::FadeOut {
                started: Instant::now(),
                final_presented: false,
            };
            Flow::Continue(())
        } else {
            Flow::Break(())
        }
    }

    /// Animations, the visual bell, zoom steps, the colour filter, and
    /// idle inhibition.
    fn update_effects(&mut self) {
        if self.inner.tick_animations(Instant::now()) {
            self.surfaces_changed = true;
        }
        // The visual bell shows and clears without a fade, so it works with
        // animations off. It never flashes more than twice a second.
        let now = Instant::now();
        if self.inner.take_bell_flash()
            && !self.options.deterministic
            && self.backend.output_active()
            && self
                .bell_flash_started
                .is_none_or(|at| now - at >= BELL_FLASH_INTERVAL)
        {
            self.desktop.set_bell_flash(true);
            for desktop in self.heads.desktops() {
                desktop.set_bell_flash(true);
            }
            self.bell_flash_started = Some(now);
            self.bell_flash_until = Some(now + BELL_FLASH_TIME);
        }
        if self.bell_flash_until.is_some_and(|until| now >= until) {
            self.desktop.set_bell_flash(false);
            for desktop in self.heads.desktops() {
                desktop.set_bell_flash(false);
            }
            self.bell_flash_until = None;
        }
        let zoom_steps = self.inner.take_zoom_steps();
        for _ in 0..zoom_steps.unsigned_abs() {
            self.desktop
                .update_magnifier(|magnifier| magnifier.step(zoom_steps > 0));
        }
        // A display that filters by itself leaves the frames alone; HDR
        // and driver errors change which it is.
        let filter = if self.backend.filters_color() {
            ColorFilter::Off
        } else {
            self.color_filter
        };
        self.desktop.set_color_filter(filter);
        self.heads.set_color_filter(filter);
        let idle_inhibited = self.inner.idle_inhibited();
        if idle_inhibited != self.last_idle_inhibited {
            self.last_idle_inhibited = idle_inhibited;
            apply_input_config(
                &mut self.backend,
                self.config.current(),
                self.options,
                idle_inhibited,
            );
        }
    }

    /// Follows the output's size and scale. Returns its logical height.
    fn update_output_geometry(&mut self) -> u32 {
        let (output_width, output_height) = self.backend.size();
        let next_scale_120 = resolve_scale_120(
            self.options,
            self.config.current(),
            self.backend.scale_120(),
            output_width,
            output_height,
            self.backend.primary_name(),
        );
        if next_scale_120 != self.active_scale_120 {
            self.active_scale_120 = next_scale_120;
            self.surfaces_changed = true;
            self.heads.dirty = true;
        }
        // The heads first: they carry the primary's new size with its new
        // place, so windows change once.
        if self.heads.relayout(
            &mut self.backend,
            &self.inner,
            self.options,
            self.config.current(),
            self.active_scale_120,
        ) {
            self.surfaces_changed = true;
            self.desktop.output_replaced();
            for desktop in self.heads.desktops() {
                desktop.output_replaced();
            }
        }
        self.inner
            .set_output_geometry(output_width, output_height, self.active_scale_120);
        self.desktop
            .set_output_geometry_120(output_width, output_height, self.active_scale_120);
        let (_, logical_output_height) =
            InnerServer::logical_output_size(output_width, output_height, self.active_scale_120);
        logical_output_height
    }

    /// `--acceptance-drag`: one frame of the scripted window drag, printing
    /// the damage it causes. Ends the session after 60 frames.
    fn acceptance_drag(&mut self) -> Result<Flow> {
        if !(self.options.acceptance_drag
            && self.scenario.capture == Capture::Done
            && !self.desktop.has_pending_damage()
            && !self.backend.frame_pending())
        {
            return Ok(Flow::Continue(()));
        }
        let inner = &self.inner;
        let window = || {
            inner
                .surfaces()
                .into_iter()
                .find(|surface| surface.kind == SurfaceKind::Application)
                .ok_or("drag window disappeared")
        };
        if self.drag_frame == 60 {
            inner.forward_input(InputEvent::PointerButton {
                button: 0x110,
                pressed: false,
            });
            return Ok(Flow::Break(()));
        }
        let old = window()?;
        self.drag_frame += 1;
        let event = InputEvent::PointerMotion {
            x: self.drag_origin.0 + f64::from(self.drag_frame + 5),
            y: self.drag_origin.1,
        };
        inner.forward_input(event);
        self.desktop.handle_input(event);
        let new = window()?;
        if old.x == new.x || old.y != new.y {
            return Err("scripted drag did not move horizontally".into());
        }
        print!("drag");
        for rect in [old, new].map(|surface| {
            crystal_comp::desktop::layer_damage_scaled(
                &layer(surface, self.active_scale_120),
                self.active_scale_120,
            )
        }) {
            print!(" {} {} {} {}", rect.x, rect.y, rect.width, rect.height);
        }
        println!();
        self.surfaces_changed = true;
        Ok(Flow::Continue(()))
    }

    /// Rebuilds the desktop's layers and overlays from the clients' state
    /// when anything changed, and launches the deterministic debug apps
    /// once the shell is ready.
    fn refresh_scene(&mut self, logical_output_height: u32) -> Result<()> {
        let options = self.options;
        let active_scale_120 = self.active_scale_120;
        // Client pointer images change on commits as well as on input.
        self.desktop.set_cursor_shape(self.inner.cursor_shape());
        self.desktop.set_client_cursor(self.inner.client_cursor());
        let capture_waiting =
            options.capture.is_some() && self.scenario.capture == Capture::Waiting;
        // The GPU lost an idle window's only unpacked copy (it fell back to
        // software): hand the pixels over again.
        let backend = &self.backend;
        self.surfaces_changed |= !self.packed_layers.is_empty() && !self.heads.is_single();
        self.surfaces_changed |=
            self.packed_layers
                .iter()
                .any(|(client, surface, history, held)| {
                    !gpu_has(backend, (*client, *surface), history, held)
                });
        if !(self.inner.take_wakeup() || self.surfaces_changed || capture_waiting) {
            self.inner.set_theme(self.desktop.theme_wire());
            self.publish_surface_themes();
            return Ok(());
        }
        let inner = &self.inner;
        self.surfaces_changed = false;
        // Read before the snapshots: a buffer replaced later may still be
        // in them.
        self.layers_generation = inner.buffer_generation();
        let mut surfaces = inner.surfaces();
        // The kiosk program owns the whole screen.
        if self.kiosk.is_some() {
            for surface in surfaces
                .iter()
                .filter(|surface| surface.kind == SurfaceKind::Application && !surface.fullscreen)
            {
                inner.window_action(
                    surface.client_id,
                    surface.surface_id,
                    crystal_comp::inner::WindowAction::Fullscreen(true),
                );
            }
        }
        // The shell reserves the work area before mapping its panel. Launch
        // fixture apps after that reservation so their initial configure is
        // stable.
        let launch_debug_apps = self.debug_apps_pending
            && inner.shell_ready()
            && surfaces.iter().any(|s| s.kind == SurfaceKind::Panel)
            && surfaces.iter().any(|s| s.kind == SurfaceKind::Wallpaper);
        if self.scenario.apply(inner, &surfaces, self.shell.enabled)? {
            if options.acceptance_drag
                && let Some(window) = surfaces.iter().find(|s| s.kind == SurfaceKind::Application)
            {
                self.drag_origin = (f64::from(window.x + 80), f64::from(window.y - 15));
                let event = InputEvent::PointerMotion {
                    x: self.drag_origin.0,
                    y: self.drag_origin.1,
                };
                inner.forward_input(event);
                self.desktop.handle_input(event);
                inner.forward_input(InputEvent::PointerButton {
                    button: 0x110,
                    pressed: true,
                });
                self.scenario.started = Instant::now();
            }
            surfaces = inner.surfaces();
        }
        if !self.startup_surfaces_ready {
            self.startup_surfaces_ready = if self.kiosk.is_some() {
                surfaces
                    .iter()
                    .any(|s| s.kind == SurfaceKind::Application && s.fullscreen)
            } else if self.shell.enabled {
                inner.shell_ready()
                    && surfaces.iter().any(|s| s.kind == SurfaceKind::Wallpaper)
                    && surfaces.iter().any(|s| s.kind == SurfaceKind::Panel)
            } else {
                true
            };
        }
        if self.scenario.capture == Capture::Waiting
            && options.capture.is_some()
            && self
                .scenario
                .ready(inner, &surfaces, self.shell.enabled, logical_output_height)
        {
            self.scenario.capture = Capture::Ready;
        }
        self.packed_layers.clear();
        for surface in &mut surfaces {
            let Some(held) = &surface.packed else {
                continue;
            };
            let id = (surface.client_id, surface.surface_id);
            // A window drawn scaled (a phone swipe) is cut from its pixels,
            // and other displays' renderers have their own copies.
            if surface.scaled
                || !self.heads.is_single()
                || !gpu_has(&self.backend, id, &surface.history, held)
            {
                surface.pixels = inner
                    .unpack_window(id, surface.history.commit)
                    .unwrap_or_else(|| held.whole());
            } else {
                self.packed_layers
                    .push((id.0, id.1, surface.history.clone(), held.clone()));
            }
        }
        let debug = inner.debug_state();
        if !options.deterministic && self.config.current().wallpaper_schedule.enabled {
            let preset = crystal_config::WallpaperPreset::parse(
                self.config
                    .current()
                    .effective_wallpaper(crystal_sys::time::local_time()),
            );
            self.desktop.set_wallpaper_preset(preset);
            for desktop in self.heads.desktops() {
                desktop.set_wallpaper_preset(preset);
            }
        }
        self.heads.set_layers(&mut self.backend, &surfaces);
        self.heads.set_snap_preview(inner.snap_preview());
        let primary = (!self.heads.is_single())
            .then(|| self.heads.layout.primary().cloned())
            .flatten();
        let desktop = &mut self.desktop;
        desktop.set_layers(
            surfaces
                .into_iter()
                .filter(|surface| {
                    primary
                        .as_ref()
                        .is_none_or(|primary| crate::heads::primary_shows(surface, primary))
                })
                .map(|surface| layer(surface, active_scale_120))
                .collect(),
        );
        desktop.set_snap_preview(
            inner
                .snap_preview()
                .filter(|rect| {
                    primary.as_ref().is_none_or(|primary| {
                        rect.x < primary.logical.x + primary.logical.width as i32
                    })
                })
                .map(|rect| {
                    to_phys_rect(rect.x, rect.y, rect.width, rect.height, active_scale_120)
                }),
        );
        desktop.set_snap_popup(inner.snap_popup().map(|mut popup| {
            popup.rect = to_phys_rect(
                popup.rect.x,
                popup.rect.y,
                popup.rect.width,
                popup.rect.height,
                active_scale_120,
            );
            popup.button_rect = to_phys_rect(
                popup.button_rect.x,
                popup.button_rect.y,
                popup.button_rect.width,
                popup.button_rect.height,
                active_scale_120,
            );
            popup
        }));
        desktop.set_osd_pill(inner.osd_pill());
        desktop.set_scrim(inner.scrim());
        desktop.set_home_bar(inner.home_bar_visible());
        desktop.set_switcher(inner.switcher_scene());
        inner.set_theme(desktop.theme_wire());
        inner.set_wallpaper_luma(desktop.wallpaper_luma());
        if launch_debug_apps {
            self.debug_children = spawn_debug_apps(inner, options)?;
            self.debug_apps_pending = false;
        }
        self.desktop.set_debug_snapshot(DebugSnapshot {
            surface_count: debug.surface_count,
            focused_window: debug.focused_window,
            workspace: debug.workspace,
            protocol_errors: debug.protocol_errors,
        });
        self.publish_surface_themes();
        Ok(())
    }

    /// Steps the startup wait and the fades. Breaks when a fade out is
    /// over.
    fn advance_transition(&mut self, animations_enabled: bool) -> Flow {
        let now = Instant::now();
        match self.transition {
            ScreenTransition::WaitingForStartup { deadline } => {
                if self.startup_surfaces_ready || now >= deadline {
                    if animations_enabled {
                        self.transition = ScreenTransition::FadeIn { started: now };
                        self.set_veil(ScreenTransition::fade_in_alpha(Duration::ZERO));
                    } else {
                        self.transition = ScreenTransition::Idle;
                        self.set_veil(0);
                    }
                }
            }
            ScreenTransition::FadeIn { started } => {
                if !animations_enabled {
                    self.set_veil(0);
                    self.transition = ScreenTransition::Idle;
                } else {
                    let elapsed = now.saturating_duration_since(started);
                    let alpha = ScreenTransition::fade_in_alpha(elapsed);
                    self.set_veil(alpha);
                    if elapsed >= FADE_IN_DURATION {
                        self.transition = ScreenTransition::Idle;
                    }
                }
            }
            ScreenTransition::Idle => {}
            ScreenTransition::FadeOut {
                started,
                final_presented,
            } => {
                let elapsed = now.saturating_duration_since(started);
                if (final_presented && !self.backend.frame_pending())
                    || elapsed >= FADE_OUT_HARD_CAP
                    || !self.backend.output_active()
                {
                    return Flow::Break(());
                }
                let alpha =
                    ScreenTransition::fade_out_alpha(elapsed).max(self.desktop.transition_veil());
                self.set_veil(alpha);
            }
        }
        Flow::Continue(())
    }

    /// Draws and presents a frame when one is due, serves captures, and
    /// returns the render and transition deadlines. Breaks when the last
    /// frame of a fade out is on screen.
    fn present(&mut self, frame_interval: Duration) -> Result<Flow<Deadlines>> {
        let mut deadlines = Deadlines::default();
        if let ScreenTransition::WaitingForStartup { deadline } = self.transition {
            deadlines.transition_tick_at = Some(deadline);
            return Ok(Flow::Continue(deadlines));
        }
        // Keep the hardware cursor instantaneous even when Power saver caps
        // full frame composition to 30 Hz.
        self.desktop.sync_cursor_plane(&mut self.backend);
        self.heads.sync_cursor_planes(&mut self.backend);
        let render_paced = if self.power_saver
            && !self.transition.is_fading()
            && !self.backend.frame_pending()
            && self.backend.output_active()
            && self.desktop.has_pending_damage()
        {
            let next_at = self.last_presented + POWER_SAVER_FRAME_INTERVAL;
            if Instant::now() < next_at {
                deadlines.render_pace_at = Some(next_at);
                true
            } else {
                false
            }
        } else {
            false
        };
        self.report_shown();
        let drew = if render_paced {
            None
        } else if self.desktop.render(&mut self.backend)? {
            self.heads.render(&mut self.backend)?;
            Some(0)
        } else {
            self.heads.render(&mut self.backend)?
        };
        if let Some(head) = drew {
            self.heads.shown_head = head;
            if self.frame_presented().is_break() {
                return Ok(Flow::Break(()));
            }
        } else if !render_paced
            && !self.heads.any_pending(&mut self.backend)
            && !self.desktop.has_pending_damage()
            && !self.heads.has_pending_damage()
        {
            // A hidden or unchanged surface replaced its buffer without
            // producing a frame: release it once no flip is in flight.
            self.presented_generation = self.layers_generation;
            self.inner.release_buffers(self.presented_generation);
        }
        if self.inner.has_capture_requests()
            || self
                .capture_held
                .waiting_for(self.desktop.frame_count(), &self.capture_frames)
        {
            serve_captures(
                &self.inner,
                &self.desktop,
                &mut self.backend,
                &mut self.capture_frames,
                &mut self.capture_held,
            );
        }
        if self.transition.is_fading()
            && !self.backend.frame_pending()
            && self.backend.output_active()
        {
            deadlines.transition_tick_at = Some(self.last_presented + frame_interval);
        } else if let ScreenTransition::FadeOut { started, .. } = self.transition {
            deadlines.transition_tick_at = Some(started + FADE_OUT_HARD_CAP);
        }
        Ok(Flow::Continue(deadlines))
    }

    /// Bookkeeping after a frame was drawn: buffers it replaced, its
    /// presentation feedback, the lock and fade it shows.
    fn frame_presented(&mut self) -> Flow {
        // Other heads draw the wallpaper from the CPU copy too.
        if self.heads.is_single()
            && let Some((client, surface, commit)) =
                self.desktop.release_uploaded_wallpaper(&self.backend)
        {
            self.inner.release_uploaded_pixels(client, surface, commit);
            crystal_sys::process::trim_heap();
        }
        if !self.desktop.has_pending_damage() && !self.heads.has_pending_damage() {
            self.presented_generation = self.layers_generation;
            if !self.heads.any_pending(&mut self.backend) {
                self.inner.release_buffers(self.presented_generation);
            }
        }
        self.awaiting_shown = Some(self.inner.presented());
        self.report_shown();
        self.lock_shown.presented(self.lock_screen.is_active());
        self.last_presented = Instant::now();
        self.frame_tick_wanted = false;
        if let ScreenTransition::FadeOut {
            ref mut final_presented,
            ..
        } = self.transition
            && self.desktop.transition_veil() == 255
        {
            *final_presented = true;
            if !self.backend.frame_pending() {
                return Flow::Break(());
            }
        }
        if self.options.deterministic
            && self.options.capture.is_some()
            && self.scenario.capture != Capture::Done
        {
            // Let configure, theme, and frame events settle before recording
            // a deterministic screenshot. Any new damage moves this deadline.
            self.capture_quiet_until = Some(Instant::now() + CAPTURE_SETTLE);
        }
        Flow::Continue(())
    }

    /// Commits that changed nothing on screen still wait for their frame
    /// callbacks (Firefox paces its refresh driver on them): release them
    /// one frame interval after the last frame, never while the output is
    /// off. Hidden surfaces (minimized, other workspaces, under the
    /// switcher) wait for a real frame, so their apps stay asleep. Returns
    /// when the callbacks are due, if not yet.
    fn release_frame_callbacks(&mut self, frame_interval: Duration) -> Option<Instant> {
        if self.inner.frame_wanted() {
            let desktop = &self.desktop;
            let heads = &self.heads;
            self.frame_tick_wanted |= self
                .inner
                .take_frame_surfaces()
                .into_iter()
                .any(|surface| desktop.shows_surface(surface) || heads.shows_surface(surface));
        }
        if !(self.frame_tick_wanted
            && !self.heads.any_pending(&mut self.backend)
            && self.backend.output_active())
        {
            return None;
        }
        let at = self.last_presented + frame_interval;
        if Instant::now() < at {
            return Some(at);
        }
        // What those commits show is on screen already: their
        // presentation feedback goes out with this tick.
        let frame = self.inner.presented();
        self.awaiting_shown = None;
        self.inner
            .frame_shown(frame, PresentedFrame::now(), self.backend.refresh_mhz());
        self.last_presented = Instant::now();
        self.frame_tick_wanted = false;
        None
    }

    /// Tells clients the output's refresh rate, buffer types, and colour.
    fn publish_output(&mut self) -> Result<()> {
        // The refresh rate follows fullscreen content.
        self.inner.set_output_refresh(self.backend.refresh_mhz());
        // A renderer that fell back to software stops taking dma-bufs.
        sync_client_buffers(&self.inner, &self.backend)?;
        // HDR can turn on or off (a VT switch, a renderer fallback): clients
        // follow the output's description.
        let description = output_description(&self.backend.color_info(), self.color.icc_profile());
        if self.published_color.as_ref() != Some(&description) {
            self.inner.set_output_color(description);
            self.published_color = Some(description);
        }
        // The other displays, each from its own EDID and HDR state (the
        // colour profile is the main display's).
        // Compared in place, so an unchanged loop pass allocates nothing.
        let heads = &self.heads.layout.heads;
        let describe =
            |index: usize| output_description(&self.backend.head_color_info(index), None);
        let unchanged = heads.len().saturating_sub(1) == self.published_head_colors.len()
            && heads
                .iter()
                .enumerate()
                .skip(1)
                .zip(&self.published_head_colors)
                .all(|((index, head), (name, published))| {
                    head.info.name == *name && describe(index) == *published
                });
        if !unchanged {
            let colors: Vec<_> = heads
                .iter()
                .enumerate()
                .skip(1)
                .map(|(index, head)| (head.info.name.clone(), describe(index)))
                .collect();
            self.inner.set_head_colors(colors.clone());
            self.published_head_colors = colors;
        }
        Ok(())
    }

    /// `--capture`: writes the screenshot once the scene settled. Breaks
    /// with `--exit-after-capture`.
    fn write_capture(&mut self) -> Result<Flow> {
        if self.scenario.capture == Capture::Ready
            && !self.desktop.has_pending_damage()
            && self
                .capture_quiet_until
                .is_none_or(|at| Instant::now() >= at)
            && let Some(path) = self.options.capture.as_deref()
        {
            let (width, height) = self.backend.size();
            crystal_comp::desktop::write_ppm(path, self.backend.framebuffer(), width, height)?;
            // Other heads next to it: `shot.ppm` → `shot-1.ppm`.
            for head in 1..=self.heads.extra.len() {
                let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                let extension = path.extension().map_or(String::new(), |extension| {
                    format!(".{}", extension.to_string_lossy())
                });
                let head_path = path.with_file_name(format!("{stem}-{head}{extension}"));
                self.backend.select_head(head);
                let (width, height) = self.backend.size();
                let result = crystal_comp::desktop::write_ppm(
                    &head_path,
                    self.backend.framebuffer(),
                    width,
                    height,
                );
                self.backend.select_head(0);
                result?;
            }
            self.scenario.capture = Capture::Done;
            if self.options.exit_after_capture {
                return Ok(Flow::Break(()));
            }
            println!("captured {}", path.display());
        }
        Ok(Flow::Continue(()))
    }

    /// Accessibility follows the lock and the output; the shell hears
    /// when a requested lock is on screen.
    fn gate_a11y(&mut self) {
        let output_active = self.backend.output_active();
        if self.was_output_active && !output_active {
            self.desktop.release_dormant_buffers();
            for desktop in self.heads.desktops() {
                desktop.release_dormant_buffers();
            }
            crystal_sys::process::trim_heap();
        }
        self.was_output_active = output_active;
        // I6: nothing is served while locked, blanked, or on another VT.
        // Before the `continue` below, so sustained input cannot keep the
        // gate open after the output went inactive (L8).
        self.inner
            .set_a11y_gate(self.lock_screen.is_active(), output_active);
        // The lock screen's tree for the screen reader; unchanged trees
        // (typing a password) cost a comparison and send nothing.
        self.inner
            .set_a11y_lock_screen(self.lock_screen.a11y_tree());
        // The screen reader's cursor ring and curtain; unchanged ones
        // damage nothing.
        let overlay = self.inner.reader_overlay();
        let ring = overlay
            .highlight
            .map(|(x, y, w, h)| super::to_phys_rect(x, y, w, h, self.active_scale_120));
        self.desktop.set_reader_overlay(ring, overlay.curtain);
        if let Some(shown) = self.lock_shown.take(
            self.lock_screen.is_active(),
            self.backend.output_active(),
            self.backend.frame_pending(),
        ) {
            self.inner.send_lock_shown(shown);
        }
    }

    /// Blocks on every descriptor the session watches until one is ready
    /// or the nearest deadline passes.
    fn wait(&self, deadlines: &Deadlines) -> Result<()> {
        let timeout = [
            self.backend.wake_timeout(),
            self.inner.wake_timeout(Instant::now()),
            // The lock screen's clock, only while it can be seen.
            self.lock_screen
                .wake_timeout()
                .filter(|_| self.backend.output_active()),
            self.shell.restart_at.map(remaining),
            self.consumers
                .iter()
                .filter_map(|consumer| consumer.restart_at)
                .min()
                .map(remaining),
            self.ime.timeout(Instant::now()),
            self.atspi.timeout(Instant::now()),
            self.scenario.timeout(),
            self.capture_quiet_until
                .filter(|_| self.scenario.capture == Capture::Ready)
                .map(remaining)
                .filter(|remaining| !remaining.is_zero()),
            self.exit_at.map(remaining),
            self.script.timeout(),
            deadlines.render_pace_at.map(remaining),
            deadlines.transition_tick_at.map(remaining),
            deadlines.frame_tick_at.map(remaining),
            deadlines.trim_uploads_at.map(remaining),
            self.color.timeout(),
            self.bell_flash_until.map(remaining),
            self.agent_drag
                .as_ref()
                .map(|run| remaining(run.deadline())),
        ]
        .into_iter()
        .flatten()
        .min();
        #[cfg(target_os = "linux")]
        let timeout = timeout
            .into_iter()
            .chain(
                self.xwayland
                    .as_ref()
                    .and_then(|xwayland| xwayland.timeout(Instant::now())),
            )
            .min();
        let backend_fds = self.backend.wait_fds();
        let mut fds = backend_fds
            .into_iter()
            .map(PollFd::readable)
            .collect::<Vec<_>>();
        fds.push(PollFd::readable(self.inner.wakeup_fd()));
        fds.push(PollFd::readable(self.lock_screen.wakeup_fd()));
        fds.push(PollFd::readable(self.config_watcher.as_fd()));
        fds.extend(self.ime.wait_fd().map(PollFd::readable));
        fds.extend(self.atspi.wait_fd().map(PollFd::readable));
        #[cfg(target_os = "linux")]
        fds.extend(
            self.xwayland
                .iter()
                .flat_map(crystal_comp::xwayland::Xwayland::wait_fds)
                .map(PollFd::readable),
        );
        for process in [
            self.shell.process.as_ref(),
            self.desktop_client.as_ref(),
            self.kiosk.as_ref(),
        ]
        .into_iter()
        .chain(
            self.consumers
                .iter()
                .map(|consumer| consumer.process.as_ref()),
        )
        .flatten()
        {
            fds.push(PollFd::readable(process.exited.as_fd()));
        }
        fds.extend(
            self.debug_children
                .iter()
                .map(|process| PollFd::readable(process.exited.as_fd())),
        );
        fds.extend(
            self.launched
                .iter()
                .filter_map(|(_, exited)| exited.as_ref())
                .map(|exited| PollFd::readable(exited.as_fd())),
        );
        fds.extend(self.captures.exit_fds().map(PollFd::readable));
        fds.extend(self.agents.exit_fds().map(PollFd::readable));
        crystal_sys::poll::wait(&mut fds, timeout)?;
        Ok(())
    }
}
