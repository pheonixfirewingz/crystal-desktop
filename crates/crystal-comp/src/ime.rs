//! Runs `crystal-ime`, Crystal's input method: the bridge to Fcitx5 or
//! IBus for composed input (CJK and others), and the emoji and symbol
//! picker (`Super+.`).
//!
//! It is the only program given `zwp_input_method_v2`, so it is started
//! the way accessibility consumers are: from the root-owned install next
//! to the compositor (unless `--insecure-dev-consumers`), with an
//! allowlisted environment and a compositor-made connection on descriptor
//! 3 as its only Wayland connection. Its standard input is a pipe from the
//! compositor: each `p` line asks for the picker.
//!
//! With an engine configured (`input_method` preference: `auto` finds
//! `fcitx5` or `ibus-daemon`) it stays running and is restarted with
//! backoff. Without one it starts only for the picker and exits when the
//! picker closes, so an idle session pays nothing for it.

use crate::inner::InnerServer;
use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::time::{Duration, Instant};

/// The input method executable beside `crystal-comp`.
pub const EXECUTABLE: &str = "crystal-ime";

/// A run at least this long resets the restart backoff.
const STABLE_RUN: Duration = Duration::from_secs(10);
const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(60);

/// The engine `crystal-ime` bridges to (`input_method` preference).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    None,
    Fcitx5,
    Ibus,
}

impl Engine {
    /// The engine for the `input_method` preference: `none`, `fcitx5`,
    /// `ibus`, or `auto` (the default), which picks an installed one
    /// (Fcitx5 first) by looking in `path` (the session's `PATH`).
    pub fn from_preference(value: &str, path: Option<&std::ffi::OsStr>) -> Self {
        match value {
            "none" | "off" => Self::None,
            "fcitx5" | "fcitx" => Self::Fcitx5,
            "ibus" => Self::Ibus,
            _ => {
                let installed = |name: &str| {
                    path.into_iter()
                        .flat_map(std::env::split_paths)
                        .any(|dir| dir.join(name).is_file())
                };
                if installed("fcitx5") {
                    Self::Fcitx5
                } else if installed("ibus-daemon") {
                    Self::Ibus
                } else {
                    Self::None
                }
            }
        }
    }

    /// `XMODIFIERS` for X11 apps: the engine's XIM server.
    pub fn xmodifiers(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Fcitx5 => Some("@im=fcitx"),
            Self::Ibus => Some("@im=ibus"),
        }
    }

    pub fn arg(self) -> &'static str {
        match self {
            Self::None => "--engine=none",
            Self::Fcitx5 => "--engine=fcitx5",
            Self::Ibus => "--engine=ibus",
        }
    }
}

/// Inherited variables `crystal-ime` keeps: what it needs to reach the
/// session bus and read its configuration. `LD_PRELOAD` and the rest are
/// dropped; it sees every key typed into text fields.
const ENV_ALLOW: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LANGUAGE",
    "TZ",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "XDG_CONFIG_DIRS",
    "XDG_DATA_DIRS",
    "DBUS_SESSION_BUS_ADDRESS",
];

/// The complete environment of `crystal-ime`, built from `inherited` by
/// an allowlist ([`ENV_ALLOW`] and `LC_*`), a fixed `PATH`, and
/// `CRYSTAL_IME_FD=3`. The caller clears the command's environment first.
pub fn environment(
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = inherited
        .into_iter()
        .filter(|(name, _)| {
            name.to_str().is_some_and(|name| {
                ENV_ALLOW.contains(&name)
                    || (name.starts_with("LC_")
                        && name[3..].bytes().all(|b| b.is_ascii_uppercase()))
            })
        })
        .collect();
    env.push(("PATH".into(), crate::a11y::CONSUMER_PATH.into()));
    env.push(("CRYSTAL_IME_FD".into(), "3".into()));
    env
}

/// `crystal-ime` next to `own_executable`, refused unless, without
/// `insecure`, it and every directory above it are root-owned and not
/// group- or world-writable.
pub fn executable(own_executable: &Path, insecure: bool) -> io::Result<PathBuf> {
    let mut executable = own_executable.to_path_buf();
    executable.set_file_name(EXECUTABLE);
    if !executable.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "compositor executable path unknown",
        ));
    }
    if insecure {
        return if executable.is_file() {
            Ok(executable)
        } else {
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} is not installed", executable.display()),
            ))
        };
    }
    match crystal_sys::fs::root_owned_file(&executable) {
        Ok(_) => Ok(executable),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Err(error),
        Err(error) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "{} is not a root-owned install ({error}); install Crystal under a root-owned \
                 directory such as /usr/lib/crystal",
                executable.display()
            ),
        )),
    }
}

struct Running {
    child: Child,
    exited: OwnedFd,
    started: Instant,
    /// Picker requests go here.
    commands: ChildStdin,
    engine: Engine,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Keeps `crystal-ime` running while an engine is configured, and starts
/// it for the picker otherwise.
pub struct ImeSupervisor {
    insecure: bool,
    engine: Engine,
    running: Option<Running>,
    restart_at: Option<Instant>,
    backoff: Duration,
    reported: bool,
    /// The running X11 display, which the engine is asked to serve.
    x11_display: Option<String>,
}

impl ImeSupervisor {
    pub fn new(insecure: bool) -> Self {
        Self {
            insecure,
            engine: Engine::None,
            running: None,
            restart_at: None,
            backoff: BACKOFF_START,
            reported: false,
            x11_display: None,
        }
    }

    /// The X11 display runs (`Some`) or stopped: `crystal-ime` asks its
    /// engine to serve X11 apps there (`x DISPLAY` on its command pipe).
    pub fn set_x11_display(&mut self, display: Option<String>) {
        if display == self.x11_display {
            return;
        }
        self.x11_display = display;
        self.send_x11_display();
    }

    fn send_x11_display(&mut self) {
        let Some(display) = self.x11_display.as_deref() else {
            return;
        };
        if let Some(running) = self.running.as_mut()
            && running.engine != Engine::None
        {
            let _ = running
                .commands
                .write_all(format!("x {display}\n").as_bytes());
        }
    }

    /// Applies the configured engine: a new engine restarts `crystal-ime`
    /// with it; `None` stops a resident one.
    pub fn set_engine(&mut self, inner: &InnerServer, engine: Engine) {
        if engine == self.engine {
            return;
        }
        self.engine = engine;
        self.restart_at = None;
        self.backoff = BACKOFF_START;
        self.reported = false;
        self.running = None;
        if engine != Engine::None {
            self.start(inner, false);
        }
    }

    /// `Super+.`: shows the picker, starting `crystal-ime` for it first
    /// when it is not running.
    pub fn show_picker(&mut self, inner: &InnerServer) {
        if let Some(running) = self.running.as_mut() {
            if running.commands.write_all(b"p\n").is_ok() {
                return;
            }
            self.running = None;
        }
        self.start(inner, true);
    }

    fn start(&mut self, inner: &InnerServer, picker: bool) {
        let own = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
        match spawn(inner, &own, self.insecure, self.engine, picker) {
            Ok(running) => {
                self.running = Some(running);
                self.restart_at = None;
                self.send_x11_display();
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                ) =>
            {
                if !self.reported {
                    self.reported = true;
                    eprintln!("not starting {EXECUTABLE}: {error}");
                }
            }
            Err(error) => {
                eprintln!("failed to start {EXECUTABLE}: {error}");
                self.schedule_restart();
            }
        }
    }

    /// Reaps an exited `crystal-ime` and restarts a resident one when its
    /// backoff is over.
    pub fn supervise(&mut self, inner: &InnerServer, now: Instant) {
        if let Some(running) = self.running.as_mut()
            && !matches!(running.child.try_wait(), Ok(None))
        {
            let stable = running.started.elapsed() >= STABLE_RUN;
            let resident = running.engine != Engine::None;
            self.running = None;
            if stable {
                self.backoff = BACKOFF_START;
            }
            if resident && self.engine != Engine::None {
                eprintln!(
                    "{EXECUTABLE} exited; restarting in {}ms",
                    self.backoff.as_millis()
                );
                self.schedule_restart();
            }
        }
        if self.engine != Engine::None
            && self.running.is_none()
            && self.restart_at.is_some_and(|at| now >= at)
        {
            self.restart_at = None;
            self.start(inner, false);
        }
    }

    fn schedule_restart(&mut self) {
        self.restart_at = Some(Instant::now() + self.backoff);
        self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
    }

    /// When [`Self::supervise`] has a restart to make.
    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        self.restart_at.map(|at| at.saturating_duration_since(now))
    }

    /// Readable when `crystal-ime` exits.
    pub fn wait_fd(&self) -> Option<BorrowedFd<'_>> {
        self.running.as_ref().map(|running| running.exited.as_fd())
    }
}

fn spawn(
    inner: &InnerServer,
    own: &Path,
    insecure: bool,
    engine: Engine,
    picker: bool,
) -> io::Result<Running> {
    let executable = executable(own, insecure)?;
    let (server, client) = crystal_sys::net::UnixStream::pair()?;
    let mut command = Command::new(executable);
    command
        .env_clear()
        .envs(environment(std::env::vars_os()))
        .arg(engine.arg())
        .stdin(Stdio::piped());
    if picker {
        command.arg("--picker");
    }
    let mut child = crystal_sys::process::spawn_with_fd(&mut command, client.as_fd(), 3)?;
    drop(client);
    let exited = match crystal_sys::process::exit_notifier(&child) {
        Ok(exited) => exited,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    };
    let Some(commands) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other("no command pipe"));
    };
    inner.attach_input_method(server);
    Ok(Running {
        child,
        exited,
        started: Instant::now(),
        commands,
        engine,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_is_an_allowlist() {
        let env = environment([
            ("HOME".into(), "/home/u".into()),
            ("LD_PRELOAD".into(), "/tmp/evil.so".into()),
            ("WAYLAND_DISPLAY".into(), "wayland-1".into()),
            ("LC_ALL".into(), "C".into()),
            ("PATH".into(), "/tmp".into()),
        ]);
        let names: Vec<_> = env.iter().map(|(n, _)| n.to_str().unwrap()).collect();
        assert!(names.contains(&"HOME"));
        assert!(names.contains(&"LC_ALL"));
        assert!(!names.contains(&"LD_PRELOAD"));
        assert!(!names.contains(&"WAYLAND_DISPLAY"));
        assert!(env.contains(&("PATH".into(), crate::a11y::CONSUMER_PATH.into())));
        assert!(env.contains(&("CRYSTAL_IME_FD".into(), "3".into())));
    }

    #[test]
    fn engines_come_from_the_preference() {
        assert_eq!(Engine::from_preference("none", None), Engine::None);
        assert_eq!(Engine::from_preference("ibus", None), Engine::Ibus);
        assert_eq!(Engine::from_preference("fcitx5", None), Engine::Fcitx5);
        let dir = std::env::temp_dir().join(format!("crystal-ime-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            Engine::from_preference("auto", Some(dir.as_os_str())),
            Engine::None
        );
        std::fs::write(dir.join("ibus-daemon"), b"").unwrap();
        assert_eq!(
            Engine::from_preference("auto", Some(dir.as_os_str())),
            Engine::Ibus
        );
        std::fs::write(dir.join("fcitx5"), b"").unwrap();
        assert_eq!(
            Engine::from_preference("", Some(dir.as_os_str())),
            Engine::Fcitx5
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_untrusted_install_is_refused() {
        let dir = std::env::temp_dir().join(format!("crystal-ime-exe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let own = dir.join("crystal-comp");
        assert_eq!(
            executable(&own, true).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        std::fs::write(dir.join(EXECUTABLE), b"").unwrap();
        assert!(executable(&own, true).is_ok());
        // The temporary directory belongs to the test's user.
        assert_eq!(
            executable(&own, false).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
