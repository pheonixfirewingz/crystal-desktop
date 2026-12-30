//! XWayland on demand: Crystal holds the X11 display sockets and starts
//! `xwayland-satellite` (which runs rootless `Xwayland` and its X11 window
//! manager) when the first X11 client connects. X11 windows then reach the
//! inner server as ordinary `xdg_toplevel`s and popups.
//!
//! Until that first connection nothing runs and nothing wakes: the main
//! loop only polls the listening sockets. While satellite runs it owns the
//! sockets (`-listenfd`) and the loop polls its exit instead. A satellite
//! that dies soon after starting is restarted with backoff, and only once
//! a client connects again. One left without clients is stopped (it holds
//! about 40 MB); the next client starts it again.

use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use crystal_sys::poll::PollFd;
use crystal_sys::x11::X11Sockets;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

/// The program started for X11 clients (the `xwayland-satellite` package).
pub const EXECUTABLE: &str = "xwayland-satellite";

/// A run at least this long resets the restart backoff.
const STABLE_RUN: Duration = Duration::from_secs(10);
/// How often a running satellite is checked for clients, at most. Checked
/// only when the main loop woke anyway (the clock does every minute); two
/// checks in a row without a client stop it.
const CLIENT_CHECK: Duration = Duration::from_secs(55);
const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_mins(1);

struct Running {
    child: Child,
    exited: OwnedFd,
    started: Instant,
    checked: Instant,
    /// The last check found no client.
    unused: bool,
}

impl Running {
    /// Whether to stop, given what a due check for clients finds.
    fn unused_at(&mut self, now: Instant, has_clients: impl FnOnce() -> bool) -> bool {
        if now.saturating_duration_since(self.checked) < CLIENT_CHECK {
            return false;
        }
        self.checked = now;
        let unused = !has_clients();
        std::mem::replace(&mut self.unused, unused) && unused
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct Xwayland {
    sockets: X11Sockets,
    executable: PathBuf,
    running: Option<Running>,
    /// Satellite failed: the sockets are not watched until then.
    restart_at: Option<Instant>,
    backoff: Duration,
}

impl Xwayland {
    /// Claims an X11 display for `executable`. Nothing starts yet.
    pub fn bind(executable: PathBuf) -> io::Result<Self> {
        Ok(Self {
            sockets: X11Sockets::bind()?,
            executable,
            running: None,
            restart_at: None,
            backoff: BACKOFF_START,
        })
    }

    /// `xwayland-satellite` on `PATH`, if installed.
    pub fn find_executable() -> Option<PathBuf> {
        let path = std::env::var_os("PATH")?;
        find_in_path(&path, EXECUTABLE)
    }

    /// The `DISPLAY` value for clients, such as `:0`.
    pub fn display_name(&self) -> String {
        format!(":{}", self.sockets.display())
    }

    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// What the main loop waits on: satellite's exit while it runs, else
    /// the sockets (unless a restart is being held back).
    pub fn wait_fds(&self) -> Vec<BorrowedFd<'_>> {
        match &self.running {
            Some(running) => vec![running.exited.as_fd()],
            None if self.restart_at.is_none() => self
                .sockets
                .listeners()
                .iter()
                .map(|listener| listener.as_fd())
                .collect(),
            None => Vec::new(),
        }
    }

    /// The end of a restart backoff, the only deadline here.
    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        self.restart_at.map(|at| at.saturating_duration_since(now))
    }

    /// Reaps an exited satellite and starts one when a client is waiting.
    /// `env` gives the environment clients get (`WAYLAND_DISPLAY` and
    /// friends), built only when satellite starts. Cheap when nothing
    /// changed.
    pub fn supervise<'a>(&mut self, now: Instant, env: impl FnOnce() -> Vec<(&'a str, String)>) {
        if let Some(running) = self.running.as_mut()
            && !matches!(running.child.try_wait(), Ok(None))
        {
            let stable = now.saturating_duration_since(running.started) >= STABLE_RUN;
            self.running = None;
            if stable {
                self.backoff = BACKOFF_START;
            } else {
                eprintln!(
                    "{EXECUTABLE} exited early; X11 clients wait {}s",
                    self.backoff.as_secs()
                );
                self.restart_at = Some(now + self.backoff);
                self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
            }
        }
        // A failed check counts as a client. One that connects while the
        // satellite stops stays queued on the sockets and starts the next.
        let sockets = &self.sockets;
        if let Some(running) = self.running.as_mut()
            && running.unused_at(now, || sockets.has_clients().unwrap_or(true))
        {
            self.running = None;
            self.backoff = BACKOFF_START;
        }
        if self.restart_at.is_some_and(|at| now >= at) {
            self.restart_at = None;
        }
        if self.running.is_some() || self.restart_at.is_some() || !self.client_waiting() {
            return;
        }
        match self.spawn(&env()) {
            Ok(running) => self.running = Some(running),
            Err(error) => {
                eprintln!("failed to start {EXECUTABLE}: {error}");
                self.restart_at = Some(now + self.backoff);
                self.backoff = (self.backoff * 2).min(BACKOFF_MAX);
            }
        }
    }

    /// A connection is queued on a socket. A readiness check without
    /// waiting, made only when the main loop woke anyway.
    fn client_waiting(&self) -> bool {
        let mut fds = self
            .sockets
            .listeners()
            .iter()
            .map(|listener| PollFd::readable(listener.as_fd()))
            .collect::<Vec<_>>();
        crystal_sys::poll::wait(&mut fds, Some(Duration::ZERO)).is_ok_and(|ready| ready > 0)
    }

    fn spawn(&self, env: &[(&str, String)]) -> io::Result<Running> {
        let mut command = Command::new(&self.executable);
        command.args(satellite_args(
            self.sockets.display(),
            self.sockets.listeners().len(),
        ));
        command.envs(env.iter().map(|(name, value)| (*name, value)));
        let fds = self
            .sockets
            .listeners()
            .iter()
            .map(|listener| listener.as_fd())
            .collect::<Vec<_>>();
        let mut child = crystal_sys::process::spawn_with_fds(&mut command, &fds)?;
        match crystal_sys::process::exit_notifier(&child) {
            Ok(exited) => {
                let started = Instant::now();
                Ok(Running {
                    child,
                    exited,
                    started,
                    checked: started,
                    unused: false,
                })
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }
}

/// `:N -listenfd 3 -listenfd 4 …`: the sockets arrive from descriptor 3 up.
fn satellite_args(display: u32, sockets: usize) -> Vec<String> {
    let mut args = vec![format!(":{display}")];
    for index in 0..sockets {
        args.push("-listenfd".to_owned());
        args.push((3 + index).to_string());
    }
    args
}

fn find_in_path(path: &std::ffi::OsStr, name: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable_file(candidate))
}

fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && crystal_sys::fs::is_executable(&metadata))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_satellite_stops_after_two_checks_without_clients() {
        let mut child = Command::new("true").spawn().unwrap();
        let exited = crystal_sys::process::exit_notifier(&child).unwrap();
        child.wait().unwrap();
        let start = Instant::now();
        let mut running = Running {
            child,
            exited,
            started: start,
            checked: start,
            unused: false,
        };
        let at = |checks: u32| start + CLIENT_CHECK * checks;
        // Not due yet: nothing is read.
        assert!(!running.unused_at(start, || panic!("checked too early")));
        assert!(!running.unused_at(at(1), || false));
        // A client in between starts the count again.
        assert!(!running.unused_at(at(2), || true));
        assert!(!running.unused_at(at(3), || false));
        assert!(running.unused_at(at(4), || false));
    }

    #[test]
    fn finds_the_first_executable_on_the_path() {
        let base = std::env::temp_dir().join(format!("crystal-xwayland-{}", std::process::id()));
        let (first, second) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        // Not executable: skipped.
        std::fs::write(first.join(EXECUTABLE), b"").unwrap();
        std::fs::write(second.join(EXECUTABLE), b"").unwrap();
        crystal_sys::fs::set_executable(&second.join(EXECUTABLE)).unwrap();
        let path = std::env::join_paths([&first, &second]).unwrap();
        assert_eq!(
            find_in_path(&path, EXECUTABLE),
            Some(second.join(EXECUTABLE))
        );
        std::fs::remove_dir_all(base).unwrap();
    }
}
