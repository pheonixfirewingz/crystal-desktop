use crystal_comp::desktop::{
    Backend, DebugSnapshot, DesktopState, HeadlessBackend, InputEvent, LayerKind, SurfaceLayer,
    render_desktop, write_ppm,
};
use crystal_comp::drm::{DrmBackend, DrmOptions};
use crystal_comp::inner::{InnerServer, SurfaceKind, SurfaceSnapshot};
use crystal_comp::nested::NestedBackend;
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::poll::PollFd;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const KEY_F11: u32 = 87;
const KEY_F12: u32 = 88;
const SHELL_BACKOFF_START: Duration = Duration::from_millis(100);
const SHELL_BACKOFF_MAX: Duration = Duration::from_secs(8);

const USAGE: &str = "crystal-comp [--backend auto|nested|drm|headless] [--size WIDTHxHEIGHT] \
[--fixed-size WIDTHxHEIGHT] [--drm-device PATH] [--idle-blank SECONDS] [--capture FILE.ppm] \
[--capture-delay-ms N] [--exit-after-capture] [--debug-app EXECUTABLE] [--debug-app-arg ARG] \
[--maximize-debug-app] [--unfocus-debug-app] [--decoration-hover minimize|maximize|close] \
[--trace-wayland=outer|inner|all] [--damage-overlay] [--debug-overlay] \
[--open start|quick-settings|centre|switcher|home] [--open-desktop-menu] \
[--notification SUMMARY] [--wait-for-notification] [--no-blur] [--no-animations] [--deterministic]";

#[derive(Default)]
struct Options {
    backend: String,
    size: (u32, u32),
    size_explicit: bool,
    fixed_size: bool,
    drm: DrmOptions,
    capture: Option<PathBuf>,
    capture_delay: Duration,
    exit_after_capture: bool,
    damage_overlay: bool,
    debug_overlay: bool,
    no_blur: bool,
    no_animations: bool,
    deterministic: bool,
    open_desktop_menu: bool,
    /// Panel or view opened at startup for goldens (`start`,
    /// `quick-settings`, `centre`, `switcher`, `home`).
    open_panel: Option<String>,
    startup_notifications: Vec<String>,
    wait_for_notification: bool,
    debug_app: Option<PathBuf>,
    debug_app_args: Vec<String>,
    maximize_debug_app: bool,
    unfocus_debug_app: bool,
    decoration_hover: Option<String>,
}

fn parse_size(value: &str) -> Result<(u32, u32), Box<dyn std::error::Error>> {
    let (w, h) = value.split_once('x').ok_or("size must be WIDTHxHEIGHT")?;
    Ok((w.parse()?, h.parse()?))
}

/// Parses arguments; `None` means `--help` was printed.
fn parse_options() -> Result<Option<Options>, Box<dyn std::error::Error>> {
    let mut options = Options {
        backend: "auto".into(),
        size: (1280, 720),
        ..Options::default()
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} requires a value"));
        match arg.as_str() {
            "--backend" => options.backend = value("--backend")?,
            "--size" => {
                options.size = parse_size(&value("--size")?)?;
                options.size_explicit = true;
            }
            "--fixed-size" => {
                options.size = parse_size(&value("--fixed-size")?)?;
                options.size_explicit = true;
                options.fixed_size = true;
            }
            "--drm-device" => options.drm.device = Some(value("--drm-device")?.into()),
            "--idle-blank" => {
                let seconds: u64 = value("--idle-blank")?.parse()?;
                options.drm.idle_blank = (seconds > 0).then(|| Duration::from_secs(seconds));
            }
            "--capture" => options.capture = Some(value("--capture")?.into()),
            "--capture-delay-ms" => {
                options.capture_delay =
                    Duration::from_millis(value("--capture-delay-ms")?.parse()?);
            }
            "--exit-after-capture" => options.exit_after_capture = true,
            "--damage-overlay" => options.damage_overlay = true,
            "--debug-overlay" => options.debug_overlay = true,
            "--no-blur" => options.no_blur = true,
            "--no-animations" => options.no_animations = true,
            "--deterministic" => options.deterministic = true,
            "--open" => {
                let panel = value("--open")?;
                if !matches!(
                    panel.as_str(),
                    "start" | "quick-settings" | "centre" | "switcher" | "home"
                ) {
                    return Err(
                        "--open takes start, quick-settings, centre, switcher, or home".into(),
                    );
                }
                options.open_panel = Some(panel);
            }
            "--open-desktop-menu" => options.open_desktop_menu = true,
            "--notification" => options.startup_notifications.push(value("--notification")?),
            "--wait-for-notification" => options.wait_for_notification = true,
            "--debug-app" => options.debug_app = Some(value("--debug-app")?.into()),
            "--debug-app-arg" => options.debug_app_args.push(value("--debug-app-arg")?),
            "--maximize-debug-app" => options.maximize_debug_app = true,
            "--unfocus-debug-app" => options.unfocus_debug_app = true,
            "--decoration-hover" => {
                let control = value("--decoration-hover")?;
                if !matches!(control.as_str(), "minimize" | "maximize" | "close") {
                    return Err("--decoration-hover takes minimize, maximize, or close".into());
                }
                options.decoration_hover = Some(control);
            }
            value if value.starts_with("--trace-wayland=") => {
                match value.trim_start_matches("--trace-wayland=") {
                    "outer" => crystal_wayland::set_outer_trace(true),
                    "inner" => crystal_wayland::set_inner_trace(true),
                    "all" => {
                        crystal_wayland::set_outer_trace(true);
                        crystal_wayland::set_inner_trace(true);
                    }
                    _ => return Err("trace target must be outer, inner, or all".into()),
                }
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(None);
            }
            _ => return Err(format!("unknown argument: {arg}").into()),
        }
    }
    if options.backend == "auto" {
        options.backend = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            "nested".into()
        } else {
            "drm".into()
        };
    }
    Ok(Some(options))
}

fn main() -> std::process::ExitCode {
    match start() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("crystal-comp: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn start() -> Result<(), Box<dyn std::error::Error>> {
    let Some(options) = parse_options()? else {
        return Ok(());
    };
    match options.backend.as_str() {
        "headless" => {
            let mut backend = HeadlessBackend::new(options.size.0, options.size.1)?;
            render_desktop(&mut backend)?;
            let capture = options
                .capture
                .clone()
                .unwrap_or_else(|| PathBuf::from("crystal.ppm"));
            backend.capture_ppm(&capture)?;
            println!(
                "captured deterministic {}x{} frame to {}",
                options.size.0,
                options.size.1,
                capture.display()
            );
            Ok(())
        }
        "nested" => {
            let backend = NestedBackend::connect_with_persistence(
                options.size.0,
                options.size.1,
                options.fixed_size,
                !options.size_explicit && !options.deterministic,
            )?;
            println!(
                "host shortcut inhibition: {}",
                if backend.shortcut_inhibition_available() {
                    "available"
                } else {
                    "unavailable (Right Alt is Crystal Super)"
                }
            );
            run(backend, &options)
        }
        // Opened before any thread exists: it blocks the session signals.
        "drm" => run(DrmBackend::open(&options.drm)?, &options),
        other => Err(format!("unsupported backend: {other}").into()),
    }
}

/// The supervised `crystal-shell` process and a descriptor that becomes
/// readable when it exits.
struct ShellProcess {
    child: Child,
    exited: OwnedFd,
    started: Instant,
}

impl ShellProcess {
    fn was_stable(&self) -> bool {
        self.started.elapsed() >= Duration::from_secs(10)
    }
}

impl Drop for ShellProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_shell(inner: &InnerServer, options: &Options) -> std::io::Result<ShellProcess> {
    let (server, client) = crystal_sys::net::UnixStream::pair()?;
    let executable = std::env::var_os("CRYSTAL_SHELL_EXECUTABLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| sibling_executable("crystal-shell"));
    let mut command = Command::new(executable);
    command.env("CRYSTAL_SHELL_FD", "3");
    command.env("WAYLAND_DISPLAY", inner.display_name());
    if options.no_animations {
        command.env("CRYSTAL_DISABLE_ANIMATIONS", "1");
    }
    if options.deterministic {
        command.env("CRYSTAL_DETERMINISTIC", "1");
    }
    if options.backend == "drm" {
        // Power actions (sleep, restart, shut down) act on the machine only
        // in a real session, never from a nested or headless one.
        command.env("CRYSTAL_SYSTEM_SESSION", "1");
    }
    if options.open_desktop_menu && options.deterministic {
        command.env("CRYSTAL_OPEN_DESKTOP_MENU", "1");
    }
    if let Some(panel) = options.open_panel.as_deref()
        && matches!(panel, "start" | "quick-settings" | "centre")
    {
        command.env("CRYSTAL_OPEN_PANEL", panel);
    }
    if !options.startup_notifications.is_empty() {
        command.env(
            "CRYSTAL_STARTUP_NOTIFICATIONS",
            options.startup_notifications.join("\u{1f}"),
        );
    }
    let child = crystal_sys::process::spawn_with_fd(&mut command, client.as_fd(), 3)?;
    drop(client);
    let exited = crystal_sys::process::exit_notifier(&child)?;
    inner.attach_shell(server);
    Ok(ShellProcess {
        child,
        exited,
        started: Instant::now(),
    })
}

fn spawn_desktop(inner: &InnerServer, options: &Options) -> std::io::Result<ShellProcess> {
    let (server, client) = crystal_sys::net::UnixStream::pair()?;
    let mut command = Command::new(sibling_executable("crystal-lattice"));
    command
        .arg("--desktop")
        .env("CRYSTAL_DESKTOP_FD", "3")
        .env("WAYLAND_DISPLAY", inner.display_name());
    if options.no_animations {
        command.env("CRYSTAL_DISABLE_ANIMATIONS", "1");
    }
    if options.open_desktop_menu {
        command.arg("--open-context-menu");
    }
    let mut child = crystal_sys::process::spawn_with_fd(&mut command, client.as_fd(), 3)?;
    let exited = match crystal_sys::process::exit_notifier(&child) {
        Ok(fd) => fd,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    };
    inner.attach_desktop(server);
    Ok(ShellProcess {
        child,
        exited,
        started: Instant::now(),
    })
}

fn sibling_executable(name: &str) -> PathBuf {
    let mut path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    path.set_file_name(name);
    path
}

/// Restarts the shell with bounded exponential backoff.
struct ShellSupervisor {
    enabled: bool,
    process: Option<ShellProcess>,
    restart_at: Option<Instant>,
    backoff: Duration,
}

impl ShellSupervisor {
    fn start(inner: &InnerServer, options: &Options) -> std::io::Result<Self> {
        let process = match spawn_shell(inner, options) {
            Ok(process) => Some(process),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                eprintln!(
                    "crystal-shell is not built; run `cargo build --workspace` or set CRYSTAL_SHELL_EXECUTABLE"
                );
                None
            }
            Err(error) => return Err(error),
        };
        Ok(Self {
            enabled: process.is_some(),
            process,
            restart_at: None,
            backoff: SHELL_BACKOFF_START,
        })
    }

    fn supervise(&mut self, inner: &InnerServer, options: &Options) {
        if let Some(process) = self.process.as_mut()
            && process.child.try_wait().ok().flatten().is_some()
        {
            if process.was_stable() {
                self.backoff = SHELL_BACKOFF_START;
            }
            eprintln!(
                "crystal-shell exited; restarting in {}ms",
                self.backoff.as_millis()
            );
            self.process = None;
            self.schedule_restart();
        }
        if self.enabled
            && self.process.is_none()
            && self.restart_at.is_some_and(|at| Instant::now() >= at)
        {
            match spawn_shell(inner, options) {
                Ok(process) => {
                    self.process = Some(process);
                    self.restart_at = None;
                }
                Err(error) => {
                    eprintln!("failed to restart crystal-shell: {error}");
                    self.schedule_restart();
                }
            }
        }
    }

    fn schedule_restart(&mut self) {
        self.restart_at = Some(Instant::now() + self.backoff);
        self.backoff = (self.backoff * 2).min(SHELL_BACKOFF_MAX);
    }
}

/// Startup scenario hooks used by deterministic captures.
struct Scenario<'a> {
    options: &'a Options,
    applied: bool,
    capture: Capture,
    started: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Capture {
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
    fn apply(
        &mut self,
        inner: &InnerServer,
        surfaces: &[SurfaceSnapshot],
        shell: bool,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        if self.applied {
            return Ok(false);
        }
        if self.options.debug_app.is_some() {
            // Wait until the app has drawn at the size Crystal configured.
            let configured = inner.new_window_size();
            let Some(surface) = surfaces.iter().find(|surface| {
                surface.kind == SurfaceKind::Application
                    && (surface.width, surface.height) == configured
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
                    surface.maximized && !surface.tiled,
                    surface.tiled,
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
            _ => {}
        }
        self.applied = true;
        Ok(true)
    }

    /// Reports whether every surface the capture waits for is mapped.
    fn ready(
        &self,
        inner: &InnerServer,
        surfaces: &[SurfaceSnapshot],
        shell: bool,
        output_height: u32,
    ) -> bool {
        let has = |kind| surfaces.iter().any(|surface| surface.kind == kind);
        let opens_shell_panel = matches!(
            self.options.open_panel.as_deref(),
            Some("start" | "quick-settings" | "centre")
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
                && ((!self.options.wait_for_notification
                    && self.options.startup_notifications.is_empty())
                    // The open centre lists notifications instead of a banner.
                    || self.options.open_panel.as_deref() == Some("centre")
                    || has(SurfaceKind::Notification)));
        let switcher_ready = self.options.open_panel.as_deref() != Some("switcher")
            || inner.switcher_scene().is_some();
        let home_ready =
            self.options.open_panel.as_deref() != Some("home") || !inner.home_bar_visible();
        self.applied
            && shell_ready
            && switcher_ready
            && home_ready
            && self.started.elapsed() >= self.options.capture_delay
    }

    /// Time until a pending capture's delay expires.
    fn timeout(&self) -> Option<Duration> {
        (self.options.capture.is_some() && self.capture == Capture::Waiting)
            .then(|| {
                self.options
                    .capture_delay
                    .saturating_sub(self.started.elapsed())
            })
            .filter(|remaining| !remaining.is_zero())
    }
}

fn layer(surface: SurfaceSnapshot) -> SurfaceLayer {
    let decoration = (surface.kind == SurfaceKind::Application).then_some(
        crystal_comp::desktop::DecorationMetadata {
            app_id: surface.app_id,
            focused: surface.focused,
            title: surface.title,
            maximized: surface.maximized,
            fullscreen: surface.fullscreen,
            tiled: surface.tiled,
            hovered_control: surface.decoration_hover,
            buffer_size: Some(surface.buffer_size),
            flat: surface.flat,
            scaled: surface.scaled,
        },
    );
    SurfaceLayer {
        client_id: surface.client_id,
        surface_id: surface.surface_id,
        x: surface.x,
        y: surface.y,
        width: surface.width,
        height: surface.height,
        pixels: surface.pixels,
        kind: match surface.kind {
            SurfaceKind::Wallpaper => LayerKind::Wallpaper,
            SurfaceKind::Desktop => LayerKind::Desktop,
            SurfaceKind::Application => LayerKind::Application,
            SurfaceKind::Subsurface => LayerKind::Subsurface,
            SurfaceKind::Popup => LayerKind::Popup,
            SurfaceKind::Panel => LayerKind::Panel,
            SurfaceKind::TrayPopup | SurfaceKind::Overlay => LayerKind::Overlay,
            SurfaceKind::Notification => LayerKind::Notification,
        },
        argb: surface.argb,
        decoration,
        glass_regions: surface.glass_regions,
    }
}

/// Runs the desktop on `backend` until it closes. The loop sleeps in one
/// `poll` on the backend, the inner server, config changes, and the shell;
/// it never wakes on a timer unless a deadline (capture, shell restart,
/// idle blank) is actually pending.
fn run<B: Backend>(mut backend: B, options: &Options) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is unset")?;
    let inner = InnerServer::start(std::path::Path::new(&runtime))?;
    // Publish the real output size before any client can create a toplevel;
    // initial window placement is derived from it.
    let (width, height) = backend.size();
    inner.set_output_size(width, height);
    if options.maximize_debug_app
        || matches!(
            options.decoration_hover.as_deref(),
            Some("minimize" | "maximize")
        )
    {
        inner.set_layout_mode(crystal_comp::wm::LayoutMode::Floating);
        let _ = inner.tick_animations(Instant::now() + Duration::from_secs(2));
    }
    println!("inner Wayland display: {}", inner.display_name());
    let mut shell = ShellSupervisor::start(&inner, options)?;
    let mut desktop_client = if options.deterministic {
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
    let mut debug_child = options
        .debug_app
        .as_ref()
        .map(|executable| {
            let mut command = Command::new(executable);
            command
                .args(&options.debug_app_args)
                .env("WAYLAND_DISPLAY", inner.display_name());
            if options.deterministic {
                command.env("CRYSTAL_DETERMINISTIC", "1");
            }
            if options.no_animations {
                command.env("CRYSTAL_DISABLE_ANIMATIONS", "1");
            }
            command.spawn()
        })
        .transpose()?;
    let mut launched = Vec::<Child>::new();
    let mut desktop = DesktopState::new(width, height);
    desktop.set_damage_overlay(options.damage_overlay);
    desktop.set_debug_overlay(options.debug_overlay);
    desktop.set_deterministic_metrics(options.deterministic);
    desktop.set_blur_enabled(!options.no_blur);
    desktop.set_output_geometry(width, height, backend.scale().max(1));
    let (mut config, _) =
        crystal_config::ConfigStore::open_resilient(crystal_config::config_path()?)?;
    let mut config_watcher = crystal_config::ConfigWatcher::new(config.path())?;
    let apply_config =
        |desktop: &mut DesktopState, inner: &InnerServer, config: &crystal_config::Config| {
            desktop.set_blur_radius(config.effective_blur_radius());
            desktop.set_accent(config.accent_rgb());
            inner.set_animations_enabled(config.motion_enabled() && !options.no_animations);
            inner.set_theme(desktop.theme_wire());
            inner.set_surface_themes(desktop.surface_theme_wires());
        };
    apply_config(&mut desktop, &inner, config.current());
    let mut scenario = Scenario {
        options,
        applied: false,
        capture: Capture::Waiting,
        started: Instant::now(),
    };
    let mut surfaces_changed = true;
    loop {
        if config_watcher.changed()? && config.reload().unwrap_or(false) {
            apply_config(&mut desktop, &inner, config.current());
        }
        shell.supervise(&inner, options);
        if desktop_client
            .as_mut()
            .is_some_and(|process| process.child.try_wait().ok().flatten().is_some())
        {
            desktop_client = None;
        }
        launched.retain_mut(|child| child.try_wait().ok().flatten().is_none());
        if let Some(keymap) = backend.take_keymap() {
            inner.set_keymap(keymap.format, keymap.fd, keymap.size);
        }
        if inner.take_logout_request() {
            break;
        }
        if inner.take_terminal_request() {
            match Command::new(sibling_executable("crystal-onyx"))
                .env("WAYLAND_DISPLAY", inner.display_name())
                .spawn()
            {
                Ok(child) => launched.push(child),
                Err(error) => eprintln!("failed to launch Onyx for Super+Q: {error}"),
            }
        }
        if inner.take_files_request() {
            let mut command = Command::new(sibling_executable("crystal-lattice"));
            command.env("WAYLAND_DISPLAY", inner.display_name());
            if options.no_animations {
                command.arg("--no-animations");
            }
            match command.spawn() {
                Ok(child) => launched.push(child),
                Err(error) => eprintln!("failed to launch Lattice for Super+E: {error}"),
            }
        }
        let mut running = true;
        while let Some(event) = backend.poll_event()? {
            surfaces_changed = true;
            if options.deterministic {
                running &= event != InputEvent::Close;
                continue;
            }
            match event {
                InputEvent::Key {
                    key: KEY_F11,
                    pressed: true,
                } => backend.toggle_fullscreen()?,
                InputEvent::Key {
                    key: KEY_F12,
                    pressed: true,
                } => {}
                event => inner.forward_input(event),
            }
            running &= desktop.handle_input(event);
        }
        if !running {
            break;
        }
        if inner.tick_animations(Instant::now()) {
            surfaces_changed = true;
        }
        let (output_width, output_height) = backend.size();
        let output_scale = backend.scale().max(1);
        inner.set_output_size(output_width, output_height);
        desktop.set_output_geometry(output_width, output_height, output_scale);
        let capture_waiting = options.capture.is_some() && scenario.capture == Capture::Waiting;
        if inner.take_wakeup() || surfaces_changed || capture_waiting {
            surfaces_changed = false;
            let mut surfaces = inner.surfaces();
            if scenario.apply(&inner, &surfaces, shell.enabled)? {
                surfaces = inner.surfaces();
            }
            if scenario.capture == Capture::Waiting
                && options.capture.is_some()
                && scenario.ready(&inner, &surfaces, shell.enabled, output_height)
            {
                scenario.capture = Capture::Ready;
            }
            let debug = inner.debug_state();
            desktop.set_layers(surfaces.into_iter().map(layer).collect());
            desktop.set_snap_preview(inner.snap_preview());
            desktop.set_osd_pill(inner.osd_pill());
            desktop.set_scrim(inner.scrim());
            desktop.set_home_bar(inner.home_bar_visible());
            desktop.set_switcher(inner.switcher_scene());
            inner.set_theme(desktop.theme_wire());
            inner.set_surface_themes(desktop.surface_theme_wires());
            desktop.set_debug_snapshot(DebugSnapshot {
                surface_count: debug.surface_count,
                focused_window: debug.focused_window,
                workspace: debug.workspace,
                protocol_errors: debug.protocol_errors,
            });
        } else {
            inner.set_theme(desktop.theme_wire());
        }
        if desktop.render(&mut backend)? {
            inner.presented();
        }
        if scenario.capture == Capture::Ready
            && !desktop.has_pending_damage()
            && let Some(path) = options.capture.as_deref()
        {
            let (width, height) = backend.size();
            write_ppm(path, backend.framebuffer(), width, height)?;
            scenario.capture = Capture::Done;
            if options.exit_after_capture {
                break;
            }
            println!("captured {}", path.display());
        }
        if backend.has_buffered_work() {
            continue;
        }
        let timeout = [
            backend.wake_timeout(),
            inner.wake_timeout(Instant::now()),
            shell
                .restart_at
                .map(|at| at.saturating_duration_since(Instant::now())),
            scenario.timeout(),
        ]
        .into_iter()
        .flatten()
        .min();
        let backend_fds = backend.wait_fds();
        let mut fds = backend_fds
            .into_iter()
            .map(PollFd::readable)
            .collect::<Vec<_>>();
        fds.push(PollFd::readable(inner.wakeup_fd()));
        fds.push(PollFd::readable(config_watcher.as_fd()));
        for process in [shell.process.as_ref(), desktop_client.as_ref()]
            .into_iter()
            .flatten()
        {
            fds.push(PollFd::readable(process.exited.as_fd()));
        }
        crystal_sys::poll::wait(&mut fds, timeout)?;
    }
    if let Some(mut child) = debug_child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}
