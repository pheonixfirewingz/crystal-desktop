use crystal_comp::a11y::ConsumerKind;
use crystal_comp::desktop::{
    Backend, DebugSnapshot, DesktopState, HeadlessBackend, InputEvent, LayerKind, SurfaceLayer,
    render_desktop, write_ppm,
};
use crystal_comp::drm::{DrmBackend, DrmOptions, RendererChoice};
use crystal_comp::inner::{InnerServer, SurfaceKind, SurfaceSnapshot};
use crystal_comp::nested::NestedBackend;
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::poll::PollFd;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const CAPTURE_SETTLE: Duration = Duration::from_millis(200);
const KEY_F11: u32 = 87;
const KEY_F12: u32 = 88;
const SHELL_BACKOFF_START: Duration = Duration::from_millis(100);
/// Pace of frame callbacks released without a rendered frame.
const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);
/// 30 Hz frame pacing when Power saver is enabled.
const POWER_SAVER_FRAME_INTERVAL: Duration = Duration::from_micros(33_333);
/// How long the visual bell tints the screen, and the least time between
/// two (photosensitivity: at most two flashes a second).
const BELL_FLASH_TIME: Duration = Duration::from_millis(150);
const BELL_FLASH_INTERVAL: Duration = Duration::from_millis(500);
const SHELL_BACKOFF_MAX: Duration = Duration::from_secs(8);
/// Fallback deadline for waiting on the initial shell or kiosk frame so a
/// broken child can never leave the display permanently blank.
const STARTUP_READY_TIMEOUT: Duration = Duration::from_secs(3);
/// Duration of the entrance reveal fade from black once the first frame is ready.
const FADE_IN_DURATION: Duration = Duration::from_millis(340);
/// Duration of the exit fade to black before a `--seamless-exit` handoff.
const FADE_OUT_DURATION: Duration = Duration::from_millis(220);
/// Hard cap on waiting for the final fade-out flip to finish.
const FADE_OUT_HARD_CAP: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScreenTransition {
    WaitingForStartup {
        deadline: Instant,
    },
    FadeIn {
        started: Instant,
    },
    Idle,
    FadeOut {
        started: Instant,
        final_presented: bool,
    },
}

impl ScreenTransition {
    fn fade_in_alpha(elapsed: Duration) -> u8 {
        let t = (elapsed.as_secs_f32() / FADE_IN_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        let inv = 1.0 - t;
        (inv * inv * inv * 255.0).round().clamp(0.0, 255.0) as u8
    }

    fn fade_out_alpha(elapsed: Duration) -> u8 {
        let t = (elapsed.as_secs_f32() / FADE_OUT_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        let eased = if t < 0.5 {
            4.0 * t * t * t
        } else {
            let u = -2.0 * t + 2.0;
            1.0 - (u * u * u) / 2.0
        };
        (eased * 255.0).round().clamp(0.0, 255.0) as u8
    }

    fn is_fading(self) -> bool {
        matches!(self, Self::FadeIn { .. } | Self::FadeOut { .. })
    }
}

const USAGE: &str = "crystal-comp [--backend auto|nested|drm|headless|offscreen] [--size WIDTHxHEIGHT] \
[--fixed-size WIDTHxHEIGHT] [--scale PERCENT|FACTOR] [--drm-device PATH] [--idle-blank SECONDS] \
[--renderer auto|vulkan|software] [--capture FILE.ppm] \
[--capture-delay-ms N] [--exit-after-capture] [--debug-app EXECUTABLE] [--debug-app-arg ARG] \
[--kiosk EXECUTABLE] [--kiosk-arg ARG] [--seamless-exit] \
[--floating] [--exit-delay-ms N] [--maximize-debug-app] [--unfocus-debug-app] [--decoration-hover minimize|maximize|close] \
[--trace-wayland=outer|inner|all] [--damage-overlay] [--frame-stats] [--debug-overlay] \
[--open start|quick-settings|centre|usage|switcher|home|overview] [--open-desktop-menu] \
[--notification SUMMARY] [--wait-for-notification] [--no-blur] [--no-animations] [--no-xwayland (Linux)] [--deterministic] \
[--log-host-pings] [--input-script FILE] [--insecure-dev-consumers]";

#[derive(Default)]
struct Options {
    backend: String,
    size: (u32, u32),
    size_explicit: bool,
    fixed_size: bool,
    /// Explicit `--scale` in 1/120ths (`120` = 1.0×, `150` = 1.25×, `180` = 1.5×, `240` = 2.0×).
    scale_120: Option<u32>,
    drm: DrmOptions,
    /// `--renderer` was given; otherwise Refract's choice applies.
    renderer_explicit: bool,
    capture: Option<PathBuf>,
    capture_delay: Duration,
    exit_after_capture: bool,
    damage_overlay: bool,
    frame_stats: bool,
    debug_overlay: bool,
    no_blur: bool,
    no_animations: bool,
    /// `--no-xwayland`: no X11 display, whatever the setting (Linux).
    #[cfg(target_os = "linux")]
    no_xwayland: bool,
    deterministic: bool,
    open_desktop_menu: bool,
    /// Panel or view opened at startup for goldens (`start`,
    /// `quick-settings`, `centre`, `switcher`, `home`, `overview`).
    open_panel: Option<String>,
    startup_notifications: Vec<String>,
    wait_for_notification: bool,
    debug_apps: Vec<(PathBuf, Vec<String>)>,
    /// `--kiosk`: run this one program full screen with no shell or desktop,
    /// and exit when it does (the login screen).
    kiosk: Option<(PathBuf, Vec<String>)>,
    /// Fade to black on exit and keep the VT in graphics mode for a flicker-free
    /// handoff between the greeter and a desktop session.
    seamless_exit: bool,
    floating: bool,
    acceptance_drag: bool,
    /// Pointer steps to replay (`--input-script`), for testing apps.
    input_script: Option<PathBuf>,
    log_host_pings: bool,
    /// Spawn accessibility consumers, and count executables next to the
    /// compositor as Crystal apps, even when the install is not root-owned.
    /// Development only; a command-line flag so neither configuration nor
    /// the environment can turn it on.
    insecure_dev_consumers: bool,
    exit_delay: Option<Duration>,
    maximize_debug_app: bool,
    unfocus_debug_app: bool,
    decoration_hover: Option<String>,
}

fn parse_size(value: &str) -> Result<(u32, u32), Box<dyn std::error::Error>> {
    let (w, h) = value.split_once('x').ok_or("size must be WIDTHxHEIGHT")?;
    Ok((w.parse()?, h.parse()?))
}

fn parse_scale_120(value: &str) -> Result<u32, Box<dyn std::error::Error>> {
    let trimmed = value.trim();
    if let Some(s) = crystal_config::display_scale_120(trimmed) {
        return Ok(s);
    }
    let stripped = trimmed.trim_end_matches('%');
    let parsed: f64 = stripped
        .parse()
        .map_err(|_| format!("invalid --scale value: {value}"))?;
    let factor = if trimmed.ends_with('%') || parsed >= 10.0 {
        parsed / 100.0
    } else {
        parsed
    };
    if !factor.is_finite() || !(1.0..=4.0).contains(&factor) {
        return Err(format!("--scale must be between 100% (1.0) and 400% (4.0): {value}").into());
    }
    // Snap to quarter steps (multiples of 30 in 1/120ths) per spec.
    let quarters = (factor * 4.0).round().clamp(4.0, 16.0) as u32;
    Ok(quarters * 30)
}

fn resolve_scale_120(
    options: &Options,
    config: &crystal_config::Config,
    backend_scale_120: u32,
    phys_w: u32,
    phys_h: u32,
) -> u32 {
    if let Some(scale) = options.scale_120 {
        return scale;
    }
    if options.deterministic {
        return 120;
    }
    if let Some(choice) = config.preferences.get("display_scale")
        && let Some(scale) = crystal_config::display_scale_120(choice)
    {
        return scale;
    }
    if options.backend == "drm" {
        return crystal_config::default_scale_120_for_resolution(phys_w, phys_h);
    }
    backend_scale_120.max(120)
}

fn to_phys_rect(x: i32, y: i32, w: u32, h: u32, scale_120: u32) -> crystal_renderer::Rect {
    if scale_120 <= 120 {
        return crystal_renderer::Rect {
            x,
            y,
            width: w,
            height: h,
        };
    }
    let s = f64::from(scale_120) / 120.0;
    let x0 = (f64::from(x) * s).round() as i32;
    let y0 = (f64::from(y) * s).round() as i32;
    let x1 = (f64::from(x + w as i32) * s).round() as i32;
    let y1 = (f64::from(y + h as i32) * s).round() as i32;
    crystal_renderer::Rect {
        x: x0,
        y: y0,
        width: x1.saturating_sub(x0).max(1) as u32,
        height: y1.saturating_sub(y0).max(1) as u32,
    }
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
            "--scale" => options.scale_120 = Some(parse_scale_120(&value("--scale")?)?),
            "--drm-device" => options.drm.device = Some(value("--drm-device")?.into()),
            "--renderer" => {
                options.drm.renderer = value("--renderer")?.parse()?;
                options.renderer_explicit = true;
            }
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
            "--frame-stats" => options.frame_stats = true,
            "--debug-overlay" => options.debug_overlay = true,
            "--no-blur" => options.no_blur = true,
            "--no-animations" => options.no_animations = true,
            #[cfg(target_os = "linux")]
            "--no-xwayland" => options.no_xwayland = true,
            "--deterministic" => options.deterministic = true,
            "--open" => {
                let panel = value("--open")?;
                if !matches!(
                    panel.as_str(),
                    "start"
                        | "quick-settings"
                        | "centre"
                        | "usage"
                        | "switcher"
                        | "home"
                        | "overview"
                ) {
                    return Err(
                        "--open takes start, quick-settings, centre, usage, switcher, home, \
                         or overview"
                            .into(),
                    );
                }
                options.open_panel = Some(panel);
            }
            "--open-desktop-menu" => options.open_desktop_menu = true,
            "--notification" => options.startup_notifications.push(value("--notification")?),
            "--wait-for-notification" => options.wait_for_notification = true,
            "--debug-app" => options
                .debug_apps
                .push((value("--debug-app")?.into(), Vec::new())),
            "--debug-app-arg" => options
                .debug_apps
                .last_mut()
                .ok_or("--debug-app-arg requires a preceding --debug-app")?
                .1
                .push(value("--debug-app-arg")?),
            "--kiosk" => options.kiosk = Some((value("--kiosk")?.into(), Vec::new())),
            "--kiosk-arg" => options
                .kiosk
                .as_mut()
                .ok_or("--kiosk-arg requires a preceding --kiosk")?
                .1
                .push(value("--kiosk-arg")?),
            "--seamless-exit" => {
                options.seamless_exit = true;
                options.drm.seamless_exit = true;
            }
            "--acceptance-drag" => options.acceptance_drag = true,
            "--input-script" => {
                options.input_script = Some(PathBuf::from(value("--input-script")?));
            }
            "--log-host-pings" => options.log_host_pings = true,
            "--insecure-dev-consumers" => options.insecure_dev_consumers = true,
            "--floating" => options.floating = true,
            "--exit-delay-ms" => {
                options.exit_delay =
                    Some(Duration::from_millis(value("--exit-delay-ms")?.parse()?));
            }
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
    if options.acceptance_drag
        && (!options.floating
            || !options.damage_overlay
            || !options.deterministic
            || options.capture.is_none()
            || options.exit_after_capture
            || options.debug_apps.len() != 1)
    {
        return Err("--acceptance-drag requires a deterministic capture, floating layout, damage overlay, and one debug app".into());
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
    // Surface buffers are large; give them back to the system when freed.
    let _ = crystal_sys::process::return_large_allocations();
    // Run the compositor (and its worker threads) on efficiency cores when
    // available so P-cores can stay in deep sleep; user apps launched through
    // `crystal_sys::process::spawn` restore the full CPU mask.
    let _ = crystal_sys::process::prefer_efficiency_cores();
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
            let mut backend = NestedBackend::connect_with_persistence(
                options.size.0,
                options.size.1,
                options.fixed_size,
                !options.size_explicit && !options.deterministic,
            )?;
            backend.set_log_host_pings(options.log_host_pings);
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
        "drm" => {
            let mut drm = options.drm.clone();
            if !options.renderer_explicit && !options.deterministic && configured_software()? {
                drm.renderer = RendererChoice::Software;
            }
            run(DrmBackend::open(&drm)?, &options)
        }
        // The full session composed by Vulkan into an image nobody sees:
        // tests the GPU renderer and client dma-bufs without a display.
        "offscreen" => {
            let device = crystal_sys::gpu::Device::open(None, false)?;
            let mut gpu =
                crystal_comp::gpu::GpuPainter::new(device, options.size.0, options.size.1)?;
            gpu.add_offscreen_target()?;
            run(crystal_comp::gpu::OffscreenBackend::new(gpu), &options)
        }
        other => Err(format!("unsupported backend: {other}").into()),
    }
}

/// Refract › Displays › Rendering is Software. Read once at start: the
/// renderer, and the GPU buffers and environment every client gets from it,
/// are fixed for the session.
fn configured_software() -> Result<bool, Box<dyn std::error::Error>> {
    let (store, _) = crystal_config::ConfigStore::open_resilient(crystal_config::config_path()?)?;
    Ok(store.current().software_rendering())
}

/// A launched app with its exit descriptor (none if the platform has no
/// exit notifier; it is then reaped on the next wakeup).
fn with_exit_notifier(child: Child) -> (Child, Option<OwnedFd>) {
    let exited = crystal_sys::process::exit_notifier(&child).ok();
    (child, exited)
}

/// A session child and a descriptor that becomes readable when it exits.
struct SessionChild {
    child: Child,
    exited: OwnedFd,
    started: Instant,
}

impl SessionChild {
    fn new(mut child: Child) -> std::io::Result<Self> {
        match crystal_sys::process::exit_notifier(&child) {
            Ok(exited) => Ok(Self {
                child,
                exited,
                started: Instant::now(),
            }),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }

    fn was_stable(&self) -> bool {
        self.started.elapsed() >= Duration::from_secs(10)
    }
}

impl Drop for SessionChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_shell(inner: &InnerServer, options: &Options) -> std::io::Result<SessionChild> {
    let (server, client) = crystal_sys::net::UnixStream::pair()?;
    let executable = std::env::var_os("CRYSTAL_SHELL_EXECUTABLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| sibling_executable("crystal-shell"));
    let mut command = Command::new(executable);
    command.env("CRYSTAL_SHELL_FD", "3");
    command.envs(client_env(inner));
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
        && matches!(panel, "start" | "quick-settings" | "centre" | "usage")
    {
        command.env("CRYSTAL_OPEN_PANEL", panel);
    }
    if !options.startup_notifications.is_empty() {
        command.env(
            "CRYSTAL_STARTUP_NOTIFICATIONS",
            options.startup_notifications.join("\u{1f}"),
        );
    }
    let process = SessionChild::new(crystal_sys::process::spawn_with_fd(
        &mut command,
        client.as_fd(),
        3,
    )?)?;
    drop(client);
    inner.attach_shell(server);
    Ok(process)
}

fn spawn_desktop(inner: &InnerServer, options: &Options) -> std::io::Result<SessionChild> {
    let (server, client) = crystal_sys::net::UnixStream::pair()?;
    let mut command = Command::new(sibling_executable("crystal-lattice"));
    command
        .arg("--desktop")
        .env("CRYSTAL_DESKTOP_FD", "3")
        .envs(client_env(inner));
    if options.no_animations {
        command.env("CRYSTAL_DISABLE_ANIMATIONS", "1");
    }
    if options.open_desktop_menu {
        command.arg("--open-context-menu");
    }
    let process = SessionChild::new(crystal_sys::process::spawn_with_fd(
        &mut command,
        client.as_fd(),
        3,
    )?)?;
    inner.attach_desktop(server);
    Ok(process)
}

fn spawn_debug_apps(inner: &InnerServer, options: &Options) -> std::io::Result<Vec<SessionChild>> {
    let mut children = Vec::new();
    for (executable, args) in &options.debug_apps {
        let mut command = Command::new(executable);
        command.args(args).envs(client_env(inner));
        if options.deterministic {
            command.env("CRYSTAL_DETERMINISTIC", "1");
        }
        if options.no_animations {
            command.env("CRYSTAL_DISABLE_ANIMATIONS", "1");
        }
        children.push(SessionChild::new(crystal_sys::process::spawn(
            &mut command,
        )?)?);
    }
    Ok(children)
}

fn sibling_executable(name: &str) -> PathBuf {
    let mut path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    path.set_file_name(name);
    path
}

/// Restarts the shell with bounded exponential backoff.
struct ShellSupervisor {
    enabled: bool,
    process: Option<SessionChild>,
    restart_at: Option<Instant>,
    backoff: Duration,
}

impl ShellSupervisor {
    /// No shell (`--kiosk`).
    fn disabled() -> Self {
        Self {
            enabled: false,
            process: None,
            restart_at: None,
            backoff: SHELL_BACKOFF_START,
        }
    }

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
            && !matches!(process.child.try_wait(), Ok(None))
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

/// Spawns an accessibility consumer from its compiled-in executable next to
/// the compositor's own (I2): no configuration, argument, or environment
/// variable can name another binary, and unless `insecure` the binary and
/// every directory above it must be root-owned and not group- or
/// world-writable (H1). It starts with an allowlisted environment (no
/// `LD_PRELOAD`, `LD_LIBRARY_PATH`, or `WAYLAND_DISPLAY`), and its only
/// connection is the socketpair passed as descriptor 3 (I1).
fn spawn_consumer(
    inner: &InnerServer,
    kind: ConsumerKind,
    insecure: bool,
) -> std::io::Result<SessionChild> {
    let own = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    let executable = crystal_comp::a11y::consumer_executable(&own, kind, insecure)?;
    let (server, client) = crystal_sys::net::UnixStream::pair()?;
    let mut command = Command::new(executable);
    command
        .env_clear()
        .envs(crystal_comp::a11y::consumer_environment(
            kind,
            std::env::vars_os(),
        ));
    let process = SessionChild::new(crystal_sys::process::spawn_with_fd(
        &mut command,
        client.as_fd(),
        3,
    )?)?;
    drop(client);
    inner.attach_a11y_consumer(server, kind);
    Ok(process)
}

/// Runs one consumer while configuration enables it, restarting it with
/// backoff (I10). A consumer that is not installed is reported once and not
/// retried until it is switched on again, so it costs no wakeups.
/// Modifiers as the lock screen sees them, for the screen reader's keys
/// there (the inner server, which handles them otherwise, gets no keys
/// while locked).
#[derive(Default)]
struct LockKeys {
    super_down: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
    /// Keys whose press was taken: their release is taken too.
    held: Vec<u32>,
}

impl LockKeys {
    /// Takes `key` when it is the screen reader shortcut or, while a
    /// reader listens, a Super+Alt reader command. Modifiers always pass
    /// on to the lock screen.
    fn take(
        &mut self,
        key: u32,
        pressed: bool,
        inner: &InnerServer,
        shortcuts: &std::collections::BTreeMap<String, String>,
    ) -> bool {
        match key {
            125 | 126 => self.super_down = pressed,
            29 | 97 => self.ctrl = pressed,
            56 | 100 => self.alt = pressed,
            42 | 54 => self.shift = pressed,
            _ => {
                if !pressed {
                    let held = self.held.len();
                    self.held.retain(|&k| k != key);
                    return self.held.len() != held;
                }
                let mods = u8::from(self.shift)
                    | (u8::from(self.ctrl) << 1)
                    | (u8::from(self.alt) << 2)
                    | (u8::from(self.super_down) << 3);
                let toggle = crystal_config::effective_shortcut(
                    shortcuts,
                    crystal_config::ShortcutAction::ToggleScreenReader,
                );
                let taken = if toggle == Some(crystal_config::KeyCombo::new(mods, key)) {
                    inner.request_screen_reader_toggle();
                    true
                } else if self.super_down
                    && self.alt
                    && !self.ctrl
                    && inner.reader_listening()
                    && let Some(command) =
                        crystal_wayland::a11y::wire::command_for_key(key, self.shift)
                {
                    inner.reader_command(command);
                    true
                } else {
                    false
                };
                if taken && self.held.len() < 16 {
                    self.held.push(key);
                }
                return taken;
            }
        }
        false
    }
}

struct ConsumerSupervisor {
    kind: ConsumerKind,
    insecure: bool,
    wanted: bool,
    process: Option<SessionChild>,
    restart_at: Option<Instant>,
    backoff: Duration,
    reported_missing: bool,
}

impl ConsumerSupervisor {
    fn new(kind: ConsumerKind, insecure: bool) -> Self {
        Self {
            kind,
            insecure,
            wanted: false,
            process: None,
            restart_at: None,
            backoff: SHELL_BACKOFF_START,
            reported_missing: false,
        }
    }

    fn set_wanted(&mut self, inner: &InnerServer, wanted: bool) {
        if wanted == self.wanted {
            return;
        }
        self.wanted = wanted;
        self.restart_at = None;
        self.backoff = SHELL_BACKOFF_START;
        if wanted {
            self.start(inner);
        } else {
            // Disconnect at once, then kill and reap (SessionChild::drop).
            inner.close_a11y_consumers(self.kind);
            self.process = None;
        }
    }

    fn start(&mut self, inner: &InnerServer) {
        match spawn_consumer(inner, self.kind, self.insecure) {
            Ok(process) => {
                self.process = Some(process);
                self.restart_at = None;
            }
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                if !self.reported_missing {
                    self.reported_missing = true;
                    eprintln!(
                        "refusing to start {}: {error}; {} stays off (a user-writable \
                         install such as ~/.local/lib/crystal gets no consumers)",
                        self.kind.executable(),
                        self.kind.env_value()
                    );
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if !self.reported_missing {
                    self.reported_missing = true;
                    eprintln!(
                        "{} is not installed; {} stays off",
                        self.kind.executable(),
                        self.kind.env_value()
                    );
                }
            }
            Err(error) => {
                eprintln!("failed to start {}: {error}", self.kind.executable());
                self.schedule_restart();
            }
        }
    }

    fn supervise(&mut self, inner: &InnerServer) {
        if let Some(process) = self.process.as_mut()
            && !matches!(process.child.try_wait(), Ok(None))
        {
            if process.was_stable() {
                self.backoff = SHELL_BACKOFF_START;
            }
            self.process = None;
            inner.close_a11y_consumers(self.kind);
            if self.wanted {
                eprintln!(
                    "{} exited; restarting in {}ms",
                    self.kind.executable(),
                    self.backoff.as_millis()
                );
                self.schedule_restart();
            }
        }
        if self.wanted
            && self.process.is_none()
            && self.restart_at.is_some_and(|at| Instant::now() >= at)
        {
            self.restart_at = None;
            self.start(inner);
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
            Some("overview") => inner.open_overview(),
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

fn layer(surface: SurfaceSnapshot, scale_120: u32) -> SurfaceLayer {
    let phys = to_phys_rect(
        surface.x,
        surface.y,
        surface.width,
        surface.height,
        scale_120,
    );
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
            client_decorated: surface.client_decorated,
            icon: surface.icon.as_ref().and_then(|icon| icon.titlebar.clone()),
        },
    );
    // A trimmed surface is drawn as just the part its pixels hold (in buffer pixels).
    let (x, y, width, height, buffer_size, scale_buffer) =
        if let Some(bounds) = surface.pixel_bounds {
            (
                phys.x + bounds.x,
                phys.y + bounds.y,
                bounds.width,
                bounds.height,
                Some((bounds.width, bounds.height)),
                false,
            )
        } else {
            let needs_scale = if surface.kind == SurfaceKind::Application {
                scale_120 != 120 && surface.buffer_size != (phys.width, phys.height)
            } else {
                surface.buffer_size != (phys.width, phys.height)
            };
            (
                phys.x,
                phys.y,
                phys.width,
                phys.height,
                Some(surface.buffer_size),
                needs_scale,
            )
        };
    SurfaceLayer {
        client_id: surface.client_id,
        surface_id: surface.surface_id,
        x,
        y,
        width,
        height,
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
        glass_regions: trim_glass(surface.glass_regions, surface.pixel_bounds),
        history: surface.history,
        dmabuf: surface.dmabuf,
        source_offset: surface.source_offset,
        buffer_size,
        scale_buffer,
        color: surface.color,
        alpha_multiplier: surface.alpha_multiplier,
        hints: surface.hints,
    }
}

/// Moves surface-relative glass regions into a trimmed layer's space. They
/// are not clipped, so a region keeps its rounded shape as drawn.
fn trim_glass(
    regions: std::sync::Arc<[crystal_renderer::GlassRegion]>,
    bounds: Option<crystal_renderer::Rect>,
) -> std::sync::Arc<[crystal_renderer::GlassRegion]> {
    match bounds {
        Some(bounds) if !regions.is_empty() && (bounds.x, bounds.y) != (0, 0) => regions
            .iter()
            .map(|region| crystal_renderer::GlassRegion {
                rect: crystal_renderer::Rect {
                    x: region.rect.x - bounds.x,
                    y: region.rect.y - bounds.y,
                    ..region.rect
                },
                ..*region
            })
            .collect(),
        _ => regions,
    }
}

/// `--input-script`: pointer steps replayed into the session, one per line
/// (`#` comments): `wait MS`, `move X Y`, `click [left|right]`,
/// `press [left|right]`, `release [left|right]`, `capture FILE.ppm`, `exit`. Each step waits on a real deadline.
#[derive(Default)]
struct InputScript {
    steps: std::collections::VecDeque<ScriptStep>,
    next_at: Option<Instant>,
    exit: bool,
}

enum ScriptStep {
    Wait(Duration),
    Move(f64, f64),
    Click(u32),
    Button(u32, bool),
    /// An evdev key code going down or up.
    Key(u32, bool),
    Capture(PathBuf),
    Exit,
}

impl InputScript {
    fn load(path: &std::path::Path) -> Result<Self, Box<dyn std::error::Error>> {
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
            exit: false,
        })
    }

    /// Runs every step that is due. Returns whether input was injected.
    fn run_due<B: Backend>(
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
                ScriptStep::Key(key, pressed) => send(InputEvent::Key { key, pressed }),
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

    fn finished_exit(&self) -> bool {
        self.exit
    }

    fn timeout(&self) -> Option<Duration> {
        self.next_at
            .map(|at| at.saturating_duration_since(Instant::now()))
    }
}

/// The environment of processes Crystal starts (the shell passes it on to
/// the apps it launches). Without GPU buffers (nested, software renderer)
/// Mesa's GL renders on the CPU into shared memory instead of failing.
fn client_env(inner: &InnerServer) -> Vec<(&'static str, String)> {
    let mut env = vec![("WAYLAND_DISPLAY", inner.display_name().to_owned())];
    if !inner.dmabuf_enabled() {
        env.push(("LIBGL_ALWAYS_SOFTWARE", "1".to_owned()));
    }
    env
}

/// Claims an X11 display for X11 apps when `xwayland` is on (the default)
/// and `xwayland-satellite` is installed. Nothing runs until an X11 client
/// connects. Read once per session: apps keep the `DISPLAY` they started
/// with. Linux only: LunaOS has no X11 legacy.
#[cfg(target_os = "linux")]
fn start_xwayland(
    options: &Options,
    config: &crystal_config::Config,
) -> Option<crystal_comp::xwayland::Xwayland> {
    if options.no_xwayland || options.deterministic || config.preference("xwayland", "on") != "on" {
        return None;
    }
    let Some(executable) = crystal_comp::xwayland::Xwayland::find_executable() else {
        eprintln!(
            "X11 apps need the {} package",
            crystal_comp::xwayland::EXECUTABLE
        );
        return None;
    };
    match crystal_comp::xwayland::Xwayland::bind(executable) {
        Ok(xwayland) => {
            println!("X11 display: {}", xwayland.display_name());
            Some(xwayland)
        }
        Err(error) => {
            eprintln!("no X11 display: {error}");
            None
        }
    }
}

/// Offers client dma-bufs while the backend's renderer can draw them.
fn sync_client_buffers<B: Backend>(inner: &InnerServer, backend: &B) -> std::io::Result<()> {
    match backend.client_buffer_formats() {
        Some((device, formats)) if !inner.dmabuf_enabled() => {
            inner.enable_dmabuf(device, formats, backend.scanout_formats())
        }
        None if inner.dmabuf_enabled() => {
            inner.disable_dmabuf();
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Mean Rec. 709 luma of the configured wallpaper (preset or custom PNG),
/// used before a wallpaper surface is mapped and in `--kiosk` mode where no
/// wallpaper layer exists.
fn provisional_wallpaper_luma(configured: &str) -> Option<f32> {
    if let Some(preset) = crystal_config::WallpaperPreset::parse(configured) {
        return Some(preset.nominal_luma());
    }
    let path = if let Some(relative) = configured.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        PathBuf::from(home).join(relative)
    } else {
        PathBuf::from(configured)
    };
    let Ok(image) = crystal_renderer::open_png(&path) else {
        return Some(crystal_config::WallpaperPreset::Aurora.nominal_luma());
    };
    if image.pixels.is_empty() {
        return Some(crystal_config::WallpaperPreset::Aurora.nominal_luma());
    }
    let step = (image.pixels.len() / 4096).max(1);
    let mut sum = 0.0f64;
    let mut count = 0usize;
    for &pixel in image.pixels.iter().step_by(step) {
        let opaque = if (pixel >> 24) < 255 {
            crystal_renderer::over(0xff05_070c, pixel)
        } else {
            pixel
        };
        sum += f64::from(crystal_renderer::rgb_luma([
            ((opaque >> 16) & 255) as u8,
            ((opaque >> 8) & 255) as u8,
            (opaque & 255) as u8,
        ]));
        count += 1;
    }
    Some((sum / count.max(1) as f64) as f32)
}

/// Writes a raw XRGB8888 capture (8-byte LE width/height header + pixel bytes)
/// for `crystal-shell`'s Screenshot and ScreenCast portals. The destination
/// path must live inside `XDG_RUNTIME_DIR`.
/// Writes one frame for `crystal-capture` into its file from offset 0:
/// `[width: u32][height: u32]` then the pixels, little-endian.
fn write_capture(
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

/// Runs the desktop on `backend` until it closes. The loop sleeps in one
/// `poll` on the backend, the inner server, config changes, and the shell;
/// it never wakes on a timer unless a deadline (capture, shell restart,
/// idle blank) is actually pending.
/// Keyboard, pointer, and screen-off preferences for backends that read
/// devices themselves.
fn apply_input_config<B: Backend>(
    backend: &mut B,
    config: &crystal_config::Config,
    options: &Options,
    idle_inhibited: bool,
) {
    if options.deterministic {
        return;
    }
    let flag = |key: &str, default: &str| config.preference(key, default) == "on";
    backend.configure_input(&crystal_comp::desktop::InputSettings {
        layout: config.keyboard_layout.clone(),
        variant: config.keyboard_variant.clone(),
        options: config.keyboard_options.clone(),
        model: config.keyboard_model.clone(),
        caps_lock: match config.preference("caps_key", "Caps Lock") {
            "Escape" => crystal_comp::desktop::CapsLockKey::Escape,
            "Control" => crystal_comp::desktop::CapsLockKey::Control,
            _ => crystal_comp::desktop::CapsLockKey::CapsLock,
        },
        pointer_speed: crystal_config::pointer_speed(
            config
                .preference("pointer_speed", "50")
                .parse()
                .unwrap_or(50),
        ),
        natural_scroll: flag("natural_scroll", "off"),
        two_finger_scroll: flag("two_finger_scroll", "off"),
        tap_to_click: flag("tap_click", "on"),
        clickfinger: flag("two_finger", "off"),
        motor: crystal_comp::desktop::MotorSettings {
            sticky_keys: flag("sticky_keys", "off"),
            slow_keys: crystal_config::aid_delay(config.preference("slow_keys", "Off")),
            bounce_keys: crystal_config::aid_delay(config.preference("bounce_keys", "Off")),
            mouse_keys: flag("mouse_keys", "off"),
            dwell_click: crystal_config::aid_delay(config.preference("dwell_click", "Off")),
        },
    });
    // Block sleep or a client zwp_idle_inhibitor_v1 disables idle blanking;
    // otherwise Refract's screen_off or the command line's --idle-blank holds.
    if config.quick.block_sleep || idle_inhibited {
        backend.set_idle_blank(None);
    } else if let Some(choice) = config.preferences.get("screen_off") {
        backend.set_idle_blank(crystal_config::screen_off(choice));
    } else {
        backend.set_idle_blank(options.drm.idle_blank);
    }
}

fn run<B: Backend>(mut backend: B, options: &Options) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is unset")?;
    let inner = InnerServer::start(std::path::Path::new(&runtime))?;
    let (mut config, _) =
        crystal_config::ConfigStore::open_resilient(crystal_config::config_path()?)?;
    let mut config_watcher = crystal_config::ConfigWatcher::new(config.path())?;
    // Publish the real output size and scale before any client can create a
    // toplevel; initial window placement and fractional scale derive from it.
    let (width, height) = backend.size();
    let mut active_scale_120 = resolve_scale_120(
        options,
        config.current(),
        backend.scale_120(),
        width,
        height,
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
    let apply_config = |desktop: &mut DesktopState,
                        inner: &InnerServer,
                        config: &crystal_config::Config| {
        desktop.set_blur_radius(config.effective_blur_radius());
        desktop.set_accent(config.accent_rgb());
        let now = (!options.deterministic)
            .then(crystal_sys::time::local_time)
            .flatten();
        if !desktop.has_measured_wallpaper() {
            desktop
                .set_provisional_luma(provisional_wallpaper_luma(config.effective_wallpaper(now)));
        }
        inner.set_animations_enabled(config.motion_enabled() && !options.no_animations);
        let percent =
            |key: &str, default: &str| config.preference(key, default).parse::<u8>().unwrap_or(50);
        inner.set_repeat_info(
            crystal_config::repeat_rate_hz(percent(
                "repeat_rate",
                crystal_config::DEFAULT_REPEAT_RATE,
            )) as i32,
            crystal_config::repeat_delay_ms(percent(
                "repeat_delay",
                crystal_config::DEFAULT_REPEAT_DELAY,
            )) as i32,
        );
        inner.set_visual_bell(
            config.preference("visual_bell", "off") == "on" && !config.quick.do_not_disturb,
        );
        inner.set_right_alt_super(config.preference("right_alt_super", "on") == "on");
        inner.set_wm_config(
            config.window_rules.clone(),
            config.hot_corners,
            config.shortcuts.clone(),
            config.session_restore,
        );
        inner.set_a11y_policy(config.accessibility.screen_reader, config.assistant.clone());
        if !options.deterministic {
            desktop.update_magnifier(|magnifier| magnifier.configure(config));
            let size = |choice: &str| crystal_config::pointer_size(choice) as f32;
            desktop.set_pointer_scale(
                size(config.preference("pointer_size", "Normal")) / size("Normal"),
            );
        }
        inner.set_theme(desktop.theme_wire());
        inner.set_surface_themes(desktop.surface_theme_wires());
    };
    apply_config(&mut desktop, &inner, config.current());
    if !options.deterministic {
        inner.load_session();
    }
    let mut last_idle_inhibited = false;
    apply_input_config(&mut backend, config.current(), options, last_idle_inhibited);
    // Night Light, the ICC profile, and HDR; re-applied when the config or
    // the schedule changes, and published to wp_color_management_v1.
    let mut color = crystal_comp::color::ColorController::default();
    let apply_color = |color: &mut crystal_comp::color::ColorController,
                       backend: &mut B,
                       config: &crystal_config::Config| {
        let wanted = color.update(config, options.deterministic);
        backend.set_color(&wanted);
        wanted.filter
    };
    let mut color_filter = apply_color(&mut color, &mut backend, config.current());
    let mut published_color = None;
    inner.set_keyboard_layout_config(
        backend.num_keyboard_layouts(),
        config.current().keyboard_per_window,
    );
    let mut power_saver = config.current().quick.power_saver && !options.deterministic;
    desktop.set_power_saver(power_saver);
    // Before any child starts: they all get its DISPLAY, or none at all
    // (a nested session must not send X11 apps to the host's display).
    #[cfg(target_os = "linux")]
    let mut xwayland = start_xwayland(options, config.current());
    // X11 apps compose text through the engine's own XIM server
    // (`XMODIFIERS`), which `crystal-ime` points at this display.
    #[cfg(target_os = "linux")]
    crystal_sys::process::set_child_environment(vec![
        (
            "DISPLAY".to_owned(),
            xwayland
                .as_ref()
                .map(crystal_comp::xwayland::Xwayland::display_name),
        ),
        (
            "XMODIFIERS".to_owned(),
            xwayland
                .as_ref()
                .and_then(|_| {
                    crystal_comp::ime::Engine::from_preference(
                        config.current().preference("input_method", "auto"),
                        std::env::var_os("PATH").as_deref(),
                    )
                    .xmodifiers()
                })
                .map(str::to_owned),
        ),
    ]);
    let mut shell = if options.kiosk.is_some() {
        ShellSupervisor::disabled()
    } else {
        ShellSupervisor::start(&inner, options)?
    };
    let mut kiosk = match &options.kiosk {
        Some((program, args)) => {
            let mut command = Command::new(program);
            command.args(args).envs(client_env(&inner));
            if options.no_animations {
                command.env("CRYSTAL_DISABLE_ANIMATIONS", "1");
            }
            Some(SessionChild::new(crystal_sys::process::spawn(
                &mut command,
            )?)?)
        }
        None => None,
    };
    let mut desktop_client = if options.deterministic || options.kiosk.is_some() {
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
    let mut debug_apps_pending =
        options.deterministic && shell.enabled && !options.debug_apps.is_empty();
    let mut debug_children = if debug_apps_pending {
        Vec::new()
    } else {
        spawn_debug_apps(&inner, options)?
    };
    // Apps started for shortcuts, each with a descriptor that becomes
    // readable when it exits, so an idle loop wakes to reap it.
    let mut launched = Vec::<(Child, Option<OwnedFd>)>::new();
    let mut scenario = Scenario {
        options,
        applied: false,
        capture: Capture::Waiting,
        started: Instant::now(),
    };
    let mut surfaces_changed = true;
    // `InnerServer::buffer_generation` of the snapshots the layers came from,
    // and of the most recently presented frame (buffers replaced by a newer
    // commit stay held until the flip away from the previous frame finishes).
    let mut layers_generation = 0;
    let mut presented_generation = 0;
    let mut capture_quiet_until = None;
    let mut drag_frame = 0;
    // When the last frame was presented, to pace frame callbacks of commits
    // that changed nothing on screen.
    let mut last_presented = Instant::now();
    // A shown surface waits on frame callbacks a rendered frame did not
    // release.
    let mut frame_tick_wanted = false;
    let mut drag_origin = (0.0, 0.0);
    let exit_at = options.exit_delay.map(|delay| Instant::now() + delay);
    let mut script = match options.input_script.as_deref() {
        Some(path) => InputScript::load(path)?,
        None => InputScript::default(),
    };
    let mut lock_screen = crystal_comp::lock::LockScreen::new()?;
    // Where the pointer is while locked, for the lock screen's media buttons.
    let mut lock_pointer = (0.0_f64, 0.0_f64);
    let mut lock_keys = LockKeys::default();
    let mut bell_flash_started: Option<Instant> = None;
    let mut bell_flash_until: Option<Instant> = None;
    // The frame each capture client last got, for changed-only captures.
    let mut capture_frames: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();
    lock_screen.set_xkb_config(
        &config.current().keyboard_layout,
        &config.current().keyboard_variant,
        &config.current().keyboard_options,
        &config.current().keyboard_model,
    );
    inner.set_search_layout(
        &config.current().keyboard_layout,
        &config.current().keyboard_variant,
        &config.current().keyboard_options,
        &config.current().keyboard_model,
    );
    if options.insecure_dev_consumers {
        eprintln!(
            "WARNING: --insecure-dev-consumers: accessibility consumers and Crystal apps are \
             trusted from {} whoever owns it. Any process of this user can replace them and \
             read every window. Never use this outside development.",
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.display().to_string()))
                .unwrap_or_else(|| "the compositor's directory".into())
        );
        inner.trust_insecure_a11y_install();
    }
    let mut consumers =
        ConsumerKind::ALL.map(|kind| ConsumerSupervisor::new(kind, options.insecure_dev_consumers));
    let consumers_wanted = |config: &crystal_config::Config, kind| {
        !options.deterministic
            && match kind {
                ConsumerKind::ScreenReader => config.accessibility.screen_reader,
                ConsumerKind::Agent => config.assistant.enabled,
            }
    };
    for consumer in &mut consumers {
        let wanted = consumers_wanted(config.current(), consumer.kind);
        consumer.set_wanted(&inner, wanted);
    }
    // Composed input and the emoji picker (`crystal-ime`).
    let mut ime = crystal_comp::ime::ImeSupervisor::new(options.insecure_dev_consumers);
    let ime_engine = |config: &crystal_config::Config| {
        if options.deterministic {
            crystal_comp::ime::Engine::None
        } else {
            crystal_comp::ime::Engine::from_preference(
                config.preference("input_method", "auto"),
                std::env::var_os("PATH").as_deref(),
            )
        }
    };
    ime.set_engine(&inner, ime_engine(config.current()));
    let mut transition = if !options.deterministic
        && options.capture.is_none()
        && (shell.enabled || kiosk.is_some())
    {
        ScreenTransition::WaitingForStartup {
            deadline: Instant::now() + STARTUP_READY_TIMEOUT,
        }
    } else {
        ScreenTransition::Idle
    };
    let mut startup_surfaces_ready = matches!(transition, ScreenTransition::Idle);
    loop {
        if exit_at.is_some_and(|at| Instant::now() >= at) {
            break;
        }
        if script.run_due(&inner, &mut desktop, &mut backend)? {
            surfaces_changed = true;
        }
        if script.finished_exit() {
            break;
        }
        if let Some(process) = &mut kiosk
            && let Some(status) = process.child.try_wait()?
        {
            if !status.success() {
                eprintln!("crystal-comp: kiosk program exited with {status}");
            }
            break;
        }
        for process in &mut debug_children {
            if let Some(status) = process.child.try_wait()? {
                return Err(
                    format!("debug app {} exited with {status}", process.child.id()).into(),
                );
            }
        }
        // Super+Ctrl+Enter: the screen reader, like the Refract switch. The
        // saved file wakes the watcher too, but reload then finds nothing new.
        let mut config_changed = false;
        if inner.take_screen_reader_toggle() && !options.deterministic {
            let mut next = config.current().clone();
            next.accessibility.screen_reader = !next.accessibility.screen_reader;
            match config.save(next) {
                Ok(()) => config_changed = true,
                Err(error) => eprintln!("crystal-comp: screen reader switch not saved: {error}"),
            }
        }
        if config_watcher.changed()? && config.reload().unwrap_or(false) {
            config_changed = true;
        }
        if config_changed {
            apply_config(&mut desktop, &inner, config.current());
            apply_input_config(&mut backend, config.current(), options, last_idle_inhibited);
            color_filter = apply_color(&mut color, &mut backend, config.current());
            inner.set_keyboard_layout_config(
                backend.num_keyboard_layouts(),
                config.current().keyboard_per_window,
            );
            lock_screen.set_xkb_config(
                &config.current().keyboard_layout,
                &config.current().keyboard_variant,
                &config.current().keyboard_options,
                &config.current().keyboard_model,
            );
            inner.set_search_layout(
                &config.current().keyboard_layout,
                &config.current().keyboard_variant,
                &config.current().keyboard_options,
                &config.current().keyboard_model,
            );
            for consumer in &mut consumers {
                let wanted = consumers_wanted(config.current(), consumer.kind);
                consumer.set_wanted(&inner, wanted);
            }
            ime.set_engine(&inner, ime_engine(config.current()));
            power_saver = config.current().quick.power_saver && !options.deterministic;
            desktop.set_power_saver(power_saver);
        }
        // Night Light's schedule: before rendering, so an HDR re-encode it
        // asks for is drawn in this iteration.
        if color.due() {
            color_filter = apply_color(&mut color, &mut backend, config.current());
        }
        shell.supervise(&inner, options);
        #[cfg(target_os = "linux")]
        if let Some(xwayland) = xwayland.as_mut() {
            xwayland.supervise(Instant::now(), || client_env(&inner));
        }
        for consumer in &mut consumers {
            consumer.supervise(&inner);
        }
        ime.supervise(&inner, Instant::now());
        // The engine serves X11 apps once their display runs (starting it
        // earlier would start Xwayland for nothing).
        #[cfg(target_os = "linux")]
        ime.set_x11_display(
            xwayland
                .as_ref()
                .filter(|xwayland| xwayland.is_running())
                .map(crystal_comp::xwayland::Xwayland::display_name),
        );
        if inner.take_emoji_picker_request() && !options.deterministic {
            ime.show_picker(&inner);
        }
        if desktop_client
            .as_mut()
            .is_some_and(|process| !matches!(process.child.try_wait(), Ok(None)))
        {
            desktop_client = None;
        }
        // Kept only while still running: an error (already reaped) drops it
        // too, or its readable exit descriptor would spin the loop.
        launched.retain_mut(|(child, _)| matches!(child.try_wait(), Ok(None)));
        if let Some(keymap) = backend.take_keymap() {
            inner.set_keymap(keymap.format, keymap.fd, keymap.size);
        }
        if let Some(group) = inner.take_keyboard_group_request() {
            backend.set_keyboard_group(group);
        }
        let animations_enabled = config.current().motion_enabled() && !options.no_animations;
        let mut exit_requested = inner.take_logout_request();
        if exit_requested && !options.deterministic {
            inner.save_session();
        }
        if inner.take_lock_request() && !options.deterministic {
            lock_screen.lock();
            lock_keys = LockKeys::default();
            inner.set_a11y_gate(true, backend.output_active());
            inner.set_a11y_lock_screen(lock_screen.a11y_tree());
            desktop.set_lock_screen(lock_screen.view());
            surfaces_changed = true;
        }
        if let Some((media, lines)) = inner.take_lock_info() {
            lock_screen.set_info(&media, &lines);
            if lock_screen.is_active() {
                desktop.set_lock_screen(lock_screen.view());
                surfaces_changed = true;
            }
        }
        if lock_screen.poll_auth() {
            desktop.set_lock_screen(lock_screen.view());
            surfaces_changed = true;
        }
        if inner.take_terminal_request() {
            let mut command = terminal_command(
                config
                    .current()
                    .preference("default_terminal", "crystal.onyx"),
            );
            command.envs(client_env(&inner));
            command.envs(config.current().toolkit_environment());
            match crystal_sys::process::spawn(&mut command) {
                Ok(child) => launched.push(with_exit_notifier(child)),
                Err(error) => eprintln!("failed to launch terminal for Super+Q/T: {error}"),
            }
        }
        if inner.take_capture_launch() {
            // The compositor gives it pixels only if it is the root-owned
            // install beside this one.
            let mut command = Command::new(sibling_executable("crystal-capture"));
            command.envs(client_env(&inner));
            match crystal_sys::process::spawn(&mut command) {
                Ok(child) => launched.push(with_exit_notifier(child)),
                Err(error) => eprintln!("failed to launch crystal-capture for Print: {error}"),
            }
        }
        if inner.take_files_request() {
            let mut command = Command::new(sibling_executable("crystal-lattice"));
            command.envs(client_env(&inner));
            if options.no_animations {
                command.arg("--no-animations");
            }
            match crystal_sys::process::spawn(&mut command) {
                Ok(child) => launched.push(with_exit_notifier(child)),
                Err(error) => eprintln!("failed to launch Lattice for Super+E: {error}"),
            }
        }
        if inner.take_browser_request() {
            let mut command = browser_command(config.current().preference("default_browser", ""));
            command.envs(client_env(&inner));
            command.envs(config.current().toolkit_environment());
            match crystal_sys::process::spawn(&mut command) {
                Ok(child) => launched.push(with_exit_notifier(child)),
                Err(error) => eprintln!("failed to launch default browser for Super+B: {error}"),
            }
        }
        let mut running = true;
        while let Some(event) = backend.poll_event()? {
            surfaces_changed = true;
            if options.deterministic {
                running &= event != InputEvent::Close;
                continue;
            }
            if lock_screen.is_active() {
                match event {
                    InputEvent::Close => running = false,
                    // Volume, brightness, and playback keys still work.
                    InputEvent::Key { key, pressed }
                        if u16::try_from(key)
                            .is_ok_and(|key| crystal_sys::input::MEDIA_KEYS.contains(&key)) =>
                    {
                        if pressed {
                            inner.shell_media_key(key);
                        }
                    }
                    // The screen reader's keys and its on/off shortcut work
                    // here too; the password never sees them.
                    InputEvent::Key { key, pressed }
                        if lock_keys.take(key, pressed, &inner, &config.current().shortcuts) => {}
                    InputEvent::Key { key, pressed } if lock_screen.handle_key(key, pressed) => {
                        desktop.set_lock_screen(lock_screen.view());
                    }
                    InputEvent::PointerMotion { x, y } => {
                        lock_pointer = (x, y);
                        // The magnifier follows the pointer here too.
                        desktop.handle_input(event);
                    }
                    InputEvent::PointerButton { pressed: true, .. } => {
                        if let Some(key) = desktop.lock_media_key_at(lock_pointer.0, lock_pointer.1)
                        {
                            inner.shell_media_key(key);
                        }
                    }
                    _ => {}
                }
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
                InputEvent::PointerMotion { x, y } if active_scale_120 != 120 => {
                    let inv = 120.0 / f64::from(active_scale_120);
                    inner.forward_input(InputEvent::PointerMotion {
                        x: x * inv,
                        y: y * inv,
                    });
                }
                event => inner.forward_input(event),
            }
            running &= desktop.handle_input(event);
            desktop.set_cursor_shape(inner.cursor_shape());
        }
        if !running {
            exit_requested = true;
        }
        if exit_requested {
            if options.seamless_exit
                && animations_enabled
                && backend.output_active()
                && matches!(
                    transition,
                    ScreenTransition::Idle | ScreenTransition::FadeIn { .. }
                )
            {
                transition = ScreenTransition::FadeOut {
                    started: Instant::now(),
                    final_presented: false,
                };
            } else {
                break;
            }
        }
        if inner.tick_animations(Instant::now()) {
            surfaces_changed = true;
        }
        // The visual bell shows and clears without a fade, so it works with
        // animations off. It never flashes more than twice a second.
        let now = Instant::now();
        if inner.take_bell_flash()
            && !options.deterministic
            && backend.output_active()
            && bell_flash_started.is_none_or(|at| now - at >= BELL_FLASH_INTERVAL)
        {
            desktop.set_bell_flash(true);
            bell_flash_started = Some(now);
            bell_flash_until = Some(now + BELL_FLASH_TIME);
        }
        if bell_flash_until.is_some_and(|until| now >= until) {
            desktop.set_bell_flash(false);
            bell_flash_until = None;
        }
        let zoom_steps = inner.take_zoom_steps();
        for _ in 0..zoom_steps.unsigned_abs() {
            desktop.update_magnifier(|magnifier| magnifier.step(zoom_steps > 0));
        }
        // A display that filters by itself leaves the frames alone; HDR
        // and driver errors change which it is.
        desktop.set_color_filter(if backend.filters_color() {
            crystal_renderer::color::ColorFilter::Off
        } else {
            color_filter
        });
        let idle_inhibited = inner.idle_inhibited();
        if idle_inhibited != last_idle_inhibited {
            last_idle_inhibited = idle_inhibited;
            apply_input_config(&mut backend, config.current(), options, idle_inhibited);
        }
        let (output_width, output_height) = backend.size();
        let next_scale_120 = resolve_scale_120(
            options,
            config.current(),
            backend.scale_120(),
            output_width,
            output_height,
        );
        if next_scale_120 != active_scale_120 {
            active_scale_120 = next_scale_120;
            surfaces_changed = true;
        }
        inner.set_output_geometry(output_width, output_height, active_scale_120);
        desktop.set_output_geometry_120(output_width, output_height, active_scale_120);
        let (_, logical_output_height) =
            InnerServer::logical_output_size(output_width, output_height, active_scale_120);
        if options.acceptance_drag
            && scenario.capture == Capture::Done
            && !desktop.has_pending_damage()
            && !backend.frame_pending()
        {
            let window = || {
                inner
                    .surfaces()
                    .into_iter()
                    .find(|surface| surface.kind == SurfaceKind::Application)
                    .ok_or("drag window disappeared")
            };
            if drag_frame == 60 {
                inner.forward_input(InputEvent::PointerButton {
                    button: 0x110,
                    pressed: false,
                });
                break;
            }
            let old = window()?;
            drag_frame += 1;
            let event = InputEvent::PointerMotion {
                x: drag_origin.0 + f64::from(drag_frame + 5),
                y: drag_origin.1,
            };
            inner.forward_input(event);
            desktop.handle_input(event);
            let new = window()?;
            if old.x == new.x || old.y != new.y {
                return Err("scripted drag did not move horizontally".into());
            }
            print!("drag");
            for rect in [old, new].map(|surface| {
                crystal_comp::desktop::layer_damage_scaled(
                    &layer(surface, active_scale_120),
                    active_scale_120,
                )
            }) {
                print!(" {} {} {} {}", rect.x, rect.y, rect.width, rect.height);
            }
            println!();
            surfaces_changed = true;
        }
        let capture_waiting = options.capture.is_some() && scenario.capture == Capture::Waiting;
        if inner.take_wakeup() || surfaces_changed || capture_waiting {
            surfaces_changed = false;
            // Read before the snapshots: a buffer replaced later may still be
            // in them.
            layers_generation = inner.buffer_generation();
            let mut surfaces = inner.surfaces();
            // The kiosk program owns the whole screen.
            if kiosk.is_some() {
                for surface in surfaces.iter().filter(|surface| {
                    surface.kind == SurfaceKind::Application && !surface.fullscreen
                }) {
                    inner.window_action(
                        surface.client_id,
                        surface.surface_id,
                        crystal_comp::inner::WindowAction::Fullscreen(true),
                    );
                }
            }
            // The shell reserves the work area before mapping its panel. Launch
            // fixture apps after that reservation so their initial configure is stable.
            let launch_debug_apps = debug_apps_pending
                && inner.shell_ready()
                && surfaces.iter().any(|s| s.kind == SurfaceKind::Panel)
                && surfaces.iter().any(|s| s.kind == SurfaceKind::Wallpaper);
            if scenario.apply(&inner, &surfaces, shell.enabled)? {
                if options.acceptance_drag
                    && let Some(window) =
                        surfaces.iter().find(|s| s.kind == SurfaceKind::Application)
                {
                    drag_origin = (f64::from(window.x + 80), f64::from(window.y - 15));
                    let event = InputEvent::PointerMotion {
                        x: drag_origin.0,
                        y: drag_origin.1,
                    };
                    inner.forward_input(event);
                    desktop.handle_input(event);
                    inner.forward_input(InputEvent::PointerButton {
                        button: 0x110,
                        pressed: true,
                    });
                    scenario.started = Instant::now();
                }
                surfaces = inner.surfaces();
            }
            if !startup_surfaces_ready {
                startup_surfaces_ready = if kiosk.is_some() {
                    surfaces
                        .iter()
                        .any(|s| s.kind == SurfaceKind::Application && s.fullscreen)
                } else if shell.enabled {
                    inner.shell_ready()
                        && surfaces.iter().any(|s| s.kind == SurfaceKind::Wallpaper)
                        && surfaces.iter().any(|s| s.kind == SurfaceKind::Panel)
                } else {
                    true
                };
            }
            if scenario.capture == Capture::Waiting
                && options.capture.is_some()
                && scenario.ready(&inner, &surfaces, shell.enabled, logical_output_height)
            {
                scenario.capture = Capture::Ready;
            }
            let debug = inner.debug_state();
            desktop.set_layers(
                surfaces
                    .into_iter()
                    .map(|surface| layer(surface, active_scale_120))
                    .collect(),
            );
            desktop.set_snap_preview(inner.snap_preview().map(|rect| {
                to_phys_rect(rect.x, rect.y, rect.width, rect.height, active_scale_120)
            }));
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
            inner.set_surface_themes(desktop.surface_theme_wires());
            inner.set_wallpaper_luma(desktop.wallpaper_luma());
            if launch_debug_apps {
                debug_children = spawn_debug_apps(&inner, options)?;
                debug_apps_pending = false;
            }
            desktop.set_debug_snapshot(DebugSnapshot {
                surface_count: debug.surface_count,
                focused_window: debug.focused_window,
                workspace: debug.workspace,
                protocol_errors: debug.protocol_errors,
            });
        } else {
            inner.set_theme(desktop.theme_wire());
            inner.set_surface_themes(desktop.surface_theme_wires());
        }
        if !backend.frame_pending() {
            // The last presented frame reached the display: client dma-bufs
            // it replaced are no longer being read or scanned out.
            inner.release_buffers(presented_generation);
        }
        let frame_interval = if power_saver {
            POWER_SAVER_FRAME_INTERVAL
        } else {
            FRAME_INTERVAL
        };
        let now = Instant::now();
        match transition {
            ScreenTransition::WaitingForStartup { deadline } => {
                if startup_surfaces_ready || now >= deadline {
                    if animations_enabled {
                        transition = ScreenTransition::FadeIn { started: now };
                        desktop
                            .set_transition_veil(ScreenTransition::fade_in_alpha(Duration::ZERO));
                    } else {
                        transition = ScreenTransition::Idle;
                        desktop.set_transition_veil(0);
                    }
                }
            }
            ScreenTransition::FadeIn { started } => {
                if !animations_enabled {
                    desktop.set_transition_veil(0);
                    transition = ScreenTransition::Idle;
                } else {
                    let elapsed = now.saturating_duration_since(started);
                    let alpha = ScreenTransition::fade_in_alpha(elapsed);
                    desktop.set_transition_veil(alpha);
                    if elapsed >= FADE_IN_DURATION {
                        transition = ScreenTransition::Idle;
                    }
                }
            }
            ScreenTransition::Idle => {}
            ScreenTransition::FadeOut {
                started,
                final_presented,
            } => {
                let elapsed = now.saturating_duration_since(started);
                if (final_presented && !backend.frame_pending())
                    || elapsed >= FADE_OUT_HARD_CAP
                    || !backend.output_active()
                {
                    break;
                }
                let alpha =
                    ScreenTransition::fade_out_alpha(elapsed).max(desktop.transition_veil());
                desktop.set_transition_veil(alpha);
            }
        }
        let waiting_for_startup = matches!(transition, ScreenTransition::WaitingForStartup { .. });
        let mut render_pace_at = None;
        let mut transition_tick_at = None;
        if !waiting_for_startup {
            // Keep the hardware cursor instantaneous even when Power saver caps
            // full frame composition to 30 Hz.
            desktop.sync_cursor_plane(&mut backend);
            let render_paced = if power_saver
                && !transition.is_fading()
                && !backend.frame_pending()
                && backend.output_active()
                && desktop.has_pending_damage()
            {
                let next_at = last_presented + POWER_SAVER_FRAME_INTERVAL;
                if Instant::now() < next_at {
                    render_pace_at = Some(next_at);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !render_paced && desktop.render(&mut backend)? {
                presented_generation = layers_generation;
                if !backend.frame_pending() {
                    inner.release_buffers(presented_generation);
                }
                inner.presented();
                last_presented = Instant::now();
                frame_tick_wanted = false;
                if let ScreenTransition::FadeOut {
                    ref mut final_presented,
                    ..
                } = transition
                    && desktop.transition_veil() == 255
                {
                    *final_presented = true;
                    if !backend.frame_pending() {
                        break;
                    }
                }
                if options.deterministic
                    && options.capture.is_some()
                    && scenario.capture != Capture::Done
                {
                    // Let configure, theme, and frame events settle before recording
                    // a deterministic screenshot. Any new damage moves this deadline.
                    capture_quiet_until = Some(Instant::now() + CAPTURE_SETTLE);
                }
            } else if !render_paced && !backend.frame_pending() && !desktop.has_pending_damage() {
                // A hidden or unchanged surface replaced its buffer without
                // producing a frame: release it once no flip is in flight.
                presented_generation = layers_generation;
                inner.release_buffers(presented_generation);
            }
            if inner.has_capture_requests() {
                let requests = inner.take_capture_requests();
                let (width, height) = backend.size();
                let pixels = desktop.captured(&mut backend);
                let frame = desktop.frame_count();
                for request in requests {
                    use crystal_comp::inner::capture_wire::{
                        FLAG_CHANGED_ONLY, STATUS_FAILED, STATUS_OK, STATUS_UNCHANGED,
                    };
                    let unchanged = request.flags & FLAG_CHANGED_ONLY != 0
                        && capture_frames.get(&request.client) == Some(&frame);
                    if unchanged {
                        inner.complete_capture(
                            request.client,
                            request.id,
                            width,
                            height,
                            STATUS_UNCHANGED,
                        );
                        continue;
                    }
                    if capture_frames.len() >= 16 && !capture_frames.contains_key(&request.client) {
                        capture_frames.clear();
                    }
                    capture_frames.insert(request.client, frame);
                    let status = match write_capture(request.fd, pixels, width, height) {
                        Ok(()) => STATUS_OK,
                        Err(error) => {
                            eprintln!("crystal-comp: capture failed: {error}");
                            STATUS_FAILED
                        }
                    };
                    inner.complete_capture(request.client, request.id, width, height, status);
                }
            }
            if transition.is_fading() && !backend.frame_pending() && backend.output_active() {
                transition_tick_at = Some(last_presented + frame_interval);
            } else if let ScreenTransition::FadeOut { started, .. } = transition {
                transition_tick_at = Some(started + FADE_OUT_HARD_CAP);
            }
        } else if let ScreenTransition::WaitingForStartup { deadline } = transition {
            transition_tick_at = Some(deadline);
        }
        // Commits that changed nothing on screen still wait for their
        // frame callbacks (Firefox paces its refresh driver on them): release
        // them one frame interval after the last frame, never while the
        // output is off.
        // Hidden surfaces (minimized, other workspaces, under the
        // switcher) wait for a real frame, so their apps stay asleep.
        if inner.frame_wanted() {
            frame_tick_wanted |= inner
                .take_frame_surfaces()
                .into_iter()
                .any(|surface| desktop.shows_surface(surface));
        }
        let mut frame_tick_at = None;
        if frame_tick_wanted && !backend.frame_pending() && backend.output_active() {
            let at = last_presented + frame_interval;
            if Instant::now() >= at {
                inner.presented();
                last_presented = Instant::now();
                frame_tick_wanted = false;
            } else {
                frame_tick_at = Some(at);
            }
        }
        // The refresh rate follows fullscreen content.
        inner.set_output_refresh(backend.refresh_mhz());
        // A renderer that fell back to software stops taking dma-bufs.
        sync_client_buffers(&inner, &backend)?;
        // HDR can turn on or off (a VT switch, a renderer fallback): clients
        // follow the output's description.
        let description = output_description(&backend.color_info(), color.icc_profile());
        if published_color.as_ref() != Some(&description) {
            inner.set_output_color(description);
            published_color = Some(description);
        }
        if scenario.capture == Capture::Ready
            && !desktop.has_pending_damage()
            && capture_quiet_until.is_none_or(|at| Instant::now() >= at)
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
        // I6: nothing is served while locked, blanked, or on another VT.
        // Before the `continue` below, so sustained input cannot keep the
        // gate open after the output went inactive (L8).
        inner.set_a11y_gate(lock_screen.is_active(), backend.output_active());
        // The lock screen's tree for the screen reader; unchanged trees
        // (typing a password) cost a comparison and send nothing.
        inner.set_a11y_lock_screen(lock_screen.a11y_tree());
        if backend.has_buffered_work()
            || (options.acceptance_drag
                && scenario.capture == Capture::Done
                && !backend.frame_pending())
        {
            continue;
        }
        if lock_screen.is_active() {
            desktop.set_lock_screen(lock_screen.view());
        }
        let timeout = [
            backend.wake_timeout(),
            inner.wake_timeout(Instant::now()),
            lock_screen.wake_timeout(),
            shell
                .restart_at
                .map(|at| at.saturating_duration_since(Instant::now())),
            consumers
                .iter()
                .filter_map(|consumer| consumer.restart_at)
                .min()
                .map(|at| at.saturating_duration_since(Instant::now())),
            ime.timeout(Instant::now()),
            scenario.timeout(),
            capture_quiet_until
                .filter(|_| scenario.capture == Capture::Ready)
                .map(|at| at.saturating_duration_since(Instant::now()))
                .filter(|remaining| !remaining.is_zero()),
            exit_at.map(|at| at.saturating_duration_since(Instant::now())),
            script.timeout(),
            render_pace_at.map(|at| at.saturating_duration_since(Instant::now())),
            transition_tick_at.map(|at| at.saturating_duration_since(Instant::now())),
            frame_tick_at.map(|at| at.saturating_duration_since(Instant::now())),
            color.timeout(),
            bell_flash_until.map(|at| at.saturating_duration_since(Instant::now())),
        ]
        .into_iter()
        .flatten()
        .min();
        #[cfg(target_os = "linux")]
        let timeout = timeout
            .into_iter()
            .chain(
                xwayland
                    .as_ref()
                    .and_then(|xwayland| xwayland.timeout(Instant::now())),
            )
            .min();
        let backend_fds = backend.wait_fds();
        let mut fds = backend_fds
            .into_iter()
            .map(PollFd::readable)
            .collect::<Vec<_>>();
        fds.push(PollFd::readable(inner.wakeup_fd()));
        fds.push(PollFd::readable(lock_screen.wakeup_fd()));
        fds.push(PollFd::readable(config_watcher.as_fd()));
        fds.extend(ime.wait_fd().map(PollFd::readable));
        #[cfg(target_os = "linux")]
        fds.extend(
            xwayland
                .iter()
                .flat_map(crystal_comp::xwayland::Xwayland::wait_fds)
                .map(PollFd::readable),
        );
        for process in [
            shell.process.as_ref(),
            desktop_client.as_ref(),
            kiosk.as_ref(),
        ]
        .into_iter()
        .chain(consumers.iter().map(|consumer| consumer.process.as_ref()))
        .flatten()
        {
            fds.push(PollFd::readable(process.exited.as_fd()));
        }
        fds.extend(
            debug_children
                .iter()
                .map(|process| PollFd::readable(process.exited.as_fd())),
        );
        fds.extend(
            launched
                .iter()
                .filter_map(|(_, exited)| exited.as_ref())
                .map(|exited| PollFd::readable(exited.as_fd())),
        );
        crystal_sys::poll::wait(&mut fds, timeout)?;
    }
    Ok(())
}

/// The output's image description for `wp_color_management_v1`: its
/// signal (HDR or sRGB) and the display's own gamut, from the ICC profile
/// or else the EDID.
fn output_description(
    info: &crystal_comp::desktop::OutputColorInfo,
    profile: Option<&std::sync::Arc<crystal_renderer::color::IccProfile>>,
) -> crystal_comp::inner::OutputDescription {
    let edid = info.edid.as_ref();
    let hdr = edid.and_then(|edid| edid.hdr);
    crystal_comp::inner::OutputDescription {
        hdr: info.hdr_active,
        target_primaries: profile
            .and_then(|profile| profile.primaries)
            .or_else(|| edid.and_then(|edid| edid.primaries)),
        sdr_white_nits: info.sdr_white_nits,
        max_nits: hdr
            .and_then(|hdr| hdr.max_nits)
            .map(|nits| nits.round() as u32),
        min_nits_10000: hdr
            .and_then(|hdr| hdr.min_nits)
            .map(|nits| (nits * 10_000.0).round() as u32),
    }
}

fn terminal_command(configured_id: &str) -> Command {
    if !configured_id.is_empty()
        && configured_id != "crystal.onyx"
        && let Some(cmd) = command_for_desktop_id(configured_id)
    {
        return cmd;
    }
    Command::new(sibling_executable("crystal-onyx"))
}

fn browser_command(configured_id: &str) -> Command {
    if !configured_id.is_empty() {
        if let Some(cmd) = command_for_desktop_id(configured_id) {
            return cmd;
        }
        return Command::new(configured_id);
    }
    if let Some(desktop_id) = default_browser_from_mimeapps()
        && let Some(cmd) = command_for_desktop_id(&desktop_id)
    {
        return cmd;
    }
    if let Ok(browser) = std::env::var("BROWSER")
        && let Some(first) = browser.split(':').find(|s| !s.trim().is_empty())
    {
        return Command::new(first.trim());
    }
    if let Some(cmd) = first_web_browser_desktop_command() {
        return cmd;
    }
    let mut fallback = Command::new("xdg-open");
    fallback.arg("https://");
    fallback
}

fn desktop_app_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(data_home).join("applications"));
    } else if let Some(home) = &home {
        dirs.push(home.join(".local/share/applications"));
    }
    if let Some(home) = &home {
        dirs.push(home.join(".local/share/flatpak/exports/share/applications"));
    }
    let data_dirs =
        std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    for entry in std::env::split_paths(&data_dirs) {
        if !entry.as_os_str().is_empty() {
            dirs.push(entry.join("applications"));
        }
    }
    dirs
}

fn command_for_desktop_id(desktop_id: &str) -> Option<Command> {
    let file_name = if desktop_id.ends_with(".desktop") {
        desktop_id.to_owned()
    } else {
        format!("{desktop_id}.desktop")
    };
    for dir in desktop_app_dirs() {
        let candidate = dir.join(&file_name);
        if let Ok(contents) = crystal_sys::fs::read_to_string(&candidate)
            && let Some(argv) = parse_desktop_exec(&contents)
        {
            return command_from_argv(&argv);
        }
    }
    None
}

fn first_web_browser_desktop_command() -> Option<Command> {
    for dir in desktop_app_dirs() {
        let Ok(entries) = crystal_sys::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten().take(512) {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Ok(contents) = crystal_sys::fs::read_to_string(&path) else {
                continue;
            };
            if desktop_is_web_browser(&contents)
                && let Some(argv) = parse_desktop_exec(&contents)
                && let Some(cmd) = command_from_argv(&argv)
            {
                return Some(cmd);
            }
        }
    }
    None
}

fn default_browser_from_mimeapps() -> Option<String> {
    let mut paths = Vec::new();
    if let Some(config_home) = std::env::var_os("XDG_CONFIG_HOME") {
        paths.push(PathBuf::from(config_home).join("mimeapps.list"));
    } else if let Some(home) = std::env::var_os("HOME") {
        paths.push(PathBuf::from(home).join(".config/mimeapps.list"));
    }
    for dir in desktop_app_dirs() {
        paths.push(dir.join("mimeapps.list"));
    }
    for path in paths {
        if let Ok(contents) = crystal_sys::fs::read_to_string(&path)
            && let Some(id) = parse_mimeapps_browser(&contents)
        {
            return Some(id);
        }
    }
    None
}

fn parse_mimeapps_browser(contents: &str) -> Option<String> {
    let mut in_default = false;
    let mut fallback = None;
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_default = line == "[Default Applications]";
            continue;
        }
        if !in_default {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let first = value
                .split(';')
                .map(str::trim)
                .find(|entry| !entry.is_empty());
            let Some(first) = first else {
                continue;
            };
            if key.trim() == "x-scheme-handler/https" {
                return Some(first.to_owned());
            }
            if matches!(key.trim(), "x-scheme-handler/http" | "text/html") && fallback.is_none() {
                fallback = Some(first.to_owned());
            }
        }
    }
    fallback
}

fn desktop_is_web_browser(contents: &str) -> bool {
    let mut in_entry = false;
    let mut has_browser = false;
    for raw in contents.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            if in_entry {
                break;
            }
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some((key, val)) = line.split_once('=') {
            match key.trim() {
                "NoDisplay" | "Hidden" if val.trim().eq_ignore_ascii_case("true") => {
                    return false;
                }
                "Categories" if val.split(';').any(|c| c.trim() == "WebBrowser") => {
                    has_browser = true;
                }
                _ => {}
            }
        }
    }
    has_browser
}

fn parse_desktop_exec(contents: &str) -> Option<Vec<String>> {
    let mut in_entry = false;
    for raw in contents.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            if in_entry {
                break;
            }
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some((key, val)) = line.split_once('=')
            && key.trim() == "Exec"
        {
            return split_desktop_exec(val.trim());
        }
    }
    None
}

fn split_desktop_exec(exec: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = exec.chars();
    while let Some(ch) = chars.next() {
        if in_quotes {
            match ch {
                '"' => in_quotes = false,
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                _ => current.push(ch),
            }
        } else {
            match ch {
                '"' => in_quotes = true,
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                c if c.is_ascii_whitespace() => {
                    if !current.is_empty() {
                        args.push(std::mem::take(&mut current));
                    }
                }
                _ => current.push(ch),
            }
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    let cleaned: Vec<String> = args
        .into_iter()
        .filter(|arg| {
            !matches!(
                arg.as_str(),
                "%f" | "%F"
                    | "%u"
                    | "%U"
                    | "%d"
                    | "%D"
                    | "%n"
                    | "%N"
                    | "%i"
                    | "%c"
                    | "%k"
                    | "%v"
                    | "%m"
            )
        })
        .map(|arg| arg.replace("%%", "%"))
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

fn command_from_argv(argv: &[String]) -> Option<Command> {
    let (program, rest) = argv.split_first()?;
    let mut cmd = if program.starts_with("crystal-") {
        Command::new(sibling_executable(program))
    } else {
        Command::new(program)
    };
    cmd.args(rest);
    Some(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_exec_and_strips_field_codes() {
        let desktop = "\
[Desktop Entry]
Type=Application
Name=Firefox
Categories=Network;WebBrowser;
Exec=\"/usr/bin/firefox\" --new-window %u
";
        assert!(desktop_is_web_browser(desktop));
        assert_eq!(
            parse_desktop_exec(desktop),
            Some(vec!["/usr/bin/firefox".into(), "--new-window".into()])
        );
    }

    #[test]
    fn parses_default_browser_from_mimeapps() {
        let mimeapps = "\
[Default Applications]
x-scheme-handler/http=chromium.desktop;
x-scheme-handler/https=firefox.desktop;chromium.desktop;
";
        assert_eq!(
            parse_mimeapps_browser(mimeapps).as_deref(),
            Some("firefox.desktop")
        );
    }
}
