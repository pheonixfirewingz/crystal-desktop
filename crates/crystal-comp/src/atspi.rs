//! Runs `crystal-atspi`, the bridge that makes apps without a Crystal
//! provider (GTK, Qt, Chromium, Firefox, Electron) readable and operable
//! by the screen reader and the AI connection (`plan/accessibility.md`,
//! "AT-SPI bridge").
//!
//! The bridge hosts the session's private AT-SPI bus: the compositor opens
//! its listening socket before any app starts
//! ([`InnerServer::open_atspi_bus`]), apps find it through
//! `AT_SPI_BUS_ADDRESS`, and the bridge is handed the socket over its
//! compositor-made connection. No other program can read the trees on it:
//! the bridge refuses app-to-app calls. It describes windows only through
//! `crystal_a11y_bridge_v1`, so the broker's policy applies to what it
//! reports exactly as to a Crystal app.
//!
//! It is started the way accessibility consumers are: from the root-owned
//! install next to the compositor (unless `--insecure-dev-consumers`),
//! with an allowlisted environment and a compositor-made connection on
//! descriptor 3. It stays running (blocked in `poll` while nothing
//! happens) and is restarted with backoff.

use crate::inner::InnerServer;
use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The bridge executable beside `crystal-comp`.
pub const EXECUTABLE: &str = "crystal-atspi";

/// A run at least this long resets the restart backoff.
const STABLE_RUN: Duration = Duration::from_secs(10);
const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_mins(1);

/// The complete environment of `crystal-atspi`: the shared
/// [`crate::a11y::helper_environment`] of `inherited` (the session bus, to
/// own `org.a11y.Bus`), `CRYSTAL_ATSPI_FD=3`, and the private bus's
/// `address` (what `org.a11y.Bus.GetAddress` answers). The caller clears
/// the command's environment first.
pub fn environment(
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
    address: Option<&str>,
) -> Vec<(OsString, OsString)> {
    let mut env = crate::a11y::helper_environment(inherited);
    env.push(("CRYSTAL_ATSPI_FD".into(), "3".into()));
    if let Some(address) = address {
        env.push(("AT_SPI_BUS_ADDRESS".into(), address.into()));
    }
    env
}

/// `crystal-atspi` next to `own_executable`, refused unless, without
/// `insecure`, it and every directory above it are root-owned and not
/// group- or world-writable.
pub fn executable(own_executable: &Path, insecure: bool) -> io::Result<PathBuf> {
    crate::a11y::helper_executable(own_executable, EXECUTABLE, insecure)
}

struct Running {
    child: Child,
    exited: OwnedFd,
    started: Instant,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Keeps `crystal-atspi` running for the whole session once it is found.
pub struct AtspiSupervisor {
    executable: Option<PathBuf>,
    running: Option<Running>,
    restart_at: Option<Instant>,
    backoff: Duration,
}

impl AtspiSupervisor {
    /// Finds the bridge and, when it is installed, opens the private bus
    /// socket. Call before the shell starts, so every app it launches
    /// gets `AT_SPI_BUS_ADDRESS`. Without the bridge (or with
    /// `disabled`) apps keep the host's bus lookup.
    pub fn new(inner: &InnerServer, insecure: bool, disabled: bool) -> Self {
        let own = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
        let executable = if disabled {
            None
        } else {
            match executable(&own, insecure) {
                Ok(executable) => Some(executable),
                Err(error) => {
                    if error.kind() != io::ErrorKind::NotFound {
                        eprintln!("not starting {EXECUTABLE}: {error}");
                    }
                    None
                }
            }
        };
        let executable = executable.filter(|_| match inner.open_atspi_bus() {
            Ok(()) => true,
            Err(error) => {
                eprintln!("no private accessibility bus: {error}");
                false
            }
        });
        let mut supervisor = Self {
            executable,
            running: None,
            restart_at: None,
            backoff: BACKOFF_START,
        };
        supervisor.start(inner);
        supervisor
    }

    fn start(&mut self, inner: &InnerServer) {
        let Some(executable) = self.executable.as_deref() else {
            return;
        };
        match spawn(inner, executable) {
            Ok(running) => {
                self.running = Some(running);
                self.restart_at = None;
            }
            Err(error) => {
                eprintln!("failed to start {EXECUTABLE}: {error}");
                self.schedule_restart();
            }
        }
    }

    /// Reaps an exited bridge and restarts it when its backoff is over.
    pub fn supervise(&mut self, inner: &InnerServer, now: Instant) {
        if let Some(running) = self.running.as_mut()
            && !matches!(running.child.try_wait(), Ok(None))
        {
            if running.started.elapsed() >= STABLE_RUN {
                self.backoff = BACKOFF_START;
            }
            self.running = None;
            eprintln!(
                "{EXECUTABLE} exited; restarting in {}ms",
                self.backoff.as_millis()
            );
            self.schedule_restart();
        }
        if self.running.is_none() && self.restart_at.is_some_and(|at| now >= at) {
            self.restart_at = None;
            self.start(inner);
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

    /// Readable when the bridge exits.
    pub fn wait_fd(&self) -> Option<BorrowedFd<'_>> {
        self.running.as_ref().map(|running| running.exited.as_fd())
    }
}

fn spawn(inner: &InnerServer, executable: &Path) -> io::Result<Running> {
    let (server, client) = crystal_sys::net::UnixStream::pair()?;
    let mut command = Command::new(executable);
    command
        .env_clear()
        .envs(environment(
            std::env::vars_os(),
            inner.atspi_bus_address().as_deref(),
        ))
        .stdin(Stdio::null());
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
    inner.attach_atspi_bridge(server);
    Ok(Running {
        child,
        exited,
        started: Instant::now(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_is_an_allowlist() {
        let env = environment(
            [
                ("HOME".into(), "/home/u".into()),
                ("LD_PRELOAD".into(), "/tmp/evil.so".into()),
                ("AT_SPI_BUS_ADDRESS".into(), "unix:path=/tmp/x".into()),
                (
                    "DBUS_SESSION_BUS_ADDRESS".into(),
                    "unix:path=/run/user/1000/bus".into(),
                ),
            ],
            Some("unix:path=/run/user/1000/crystal-wayland-1-atspi"),
        );
        let names: Vec<_> = env.iter().map(|(n, _)| n.to_str().unwrap()).collect();
        assert!(names.contains(&"HOME"));
        assert!(names.contains(&"DBUS_SESSION_BUS_ADDRESS"));
        assert!(!names.contains(&"LD_PRELOAD"));
        // Only the compositor's own private bus, never an inherited one.
        assert!(env.contains(&(
            "AT_SPI_BUS_ADDRESS".into(),
            "unix:path=/run/user/1000/crystal-wayland-1-atspi".into()
        )));
        assert!(!env.contains(&("AT_SPI_BUS_ADDRESS".into(), "unix:path=/tmp/x".into())));
        assert!(env.contains(&("CRYSTAL_ATSPI_FD".into(), "3".into())));
    }
}
