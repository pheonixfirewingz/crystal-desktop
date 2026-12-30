//! Session child processes, shell/consumer supervisors, and Xwayland startup.

use crate::options::Options;
use crystal_comp::a11y::ConsumerKind;
use crystal_comp::inner::InnerServer;
use crystal_sys::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

const SHELL_BACKOFF_START: Duration = Duration::from_millis(100);
const SHELL_BACKOFF_MAX: Duration = Duration::from_secs(8);

/// A launched app with its exit descriptor (none if the platform has no
/// exit notifier; it is then reaped on the next wakeup).
pub(crate) fn with_exit_notifier(child: Child) -> (Child, Option<OwnedFd>) {
    let exited = crystal_sys::process::exit_notifier(&child).ok();
    (child, exited)
}

/// A session child and a descriptor that becomes readable when it exits.
pub(crate) struct SessionChild {
    pub(crate) child: Child,
    pub(crate) exited: OwnedFd,
    started: Instant,
}

impl SessionChild {
    pub(crate) fn new(mut child: Child) -> std::io::Result<Self> {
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

pub(crate) fn spawn_desktop(
    inner: &InnerServer,
    options: &Options,
) -> std::io::Result<SessionChild> {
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

pub(crate) fn spawn_debug_apps(
    inner: &InnerServer,
    options: &Options,
) -> std::io::Result<Vec<SessionChild>> {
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

pub(crate) fn sibling_executable(name: &str) -> PathBuf {
    let mut path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
    path.set_file_name(name);
    path
}

/// Restarts the shell with bounded exponential backoff.
pub(crate) struct ShellSupervisor {
    pub(crate) enabled: bool,
    pub(crate) process: Option<SessionChild>,
    pub(crate) restart_at: Option<Instant>,
    backoff: Duration,
}

impl ShellSupervisor {
    /// No shell (`--kiosk`).
    pub(crate) fn disabled() -> Self {
        Self {
            enabled: false,
            process: None,
            restart_at: None,
            backoff: SHELL_BACKOFF_START,
        }
    }

    pub(crate) fn start(inner: &InnerServer, options: &Options) -> std::io::Result<Self> {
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

    pub(crate) fn supervise(&mut self, inner: &InnerServer, options: &Options) {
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
pub(crate) struct ConsumerSupervisor {
    pub(crate) kind: ConsumerKind,
    insecure: bool,
    wanted: bool,
    pub(crate) process: Option<SessionChild>,
    pub(crate) restart_at: Option<Instant>,
    backoff: Duration,
    reported_missing: bool,
}

impl ConsumerSupervisor {
    pub(crate) fn new(kind: ConsumerKind, insecure: bool) -> Self {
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

    pub(crate) fn set_wanted(&mut self, inner: &InnerServer, wanted: bool) {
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

    pub(crate) fn supervise(&mut self, inner: &InnerServer) {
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

/// The environment of processes Crystal starts (the shell passes it on to
/// the apps it launches). Without GPU buffers (nested, software renderer)
/// Mesa's GL renders on the CPU into shared memory instead of failing.
pub(crate) fn client_env(inner: &InnerServer) -> Vec<(&'static str, String)> {
    let mut env = vec![("WAYLAND_DISPLAY", inner.display_name().to_owned())];
    // The private accessibility bus, when the bridge runs: apps never
    // register on a bus another program could read.
    if let Some(address) = inner.atspi_bus_address() {
        env.push(("AT_SPI_BUS_ADDRESS", address));
    }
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
pub(crate) fn start_xwayland(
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
