//! Runs `crystal-capture`, the only program given screen pixels.
//!
//! The compositor starts it the way it starts `crystal-ime` and the
//! accessibility consumers (I1): from the root-owned install next to the
//! compositor (unless `--insecure-dev-consumers`), with an allowlisted
//! environment (no `LD_PRELOAD`, `LD_LIBRARY_PATH`, or tool hooks), and with
//! a compositor-made connection on descriptor 3, the only kind offered
//! `crystal_capture_v1`. So the code that holds pixels is the installed
//! binary's, and its prompt runs before every capture.
//!
//! It is started for the Print key, and for
//! `crystal_capture_launcher_v1.launch` from a `crystal-capture` run any
//! other way (D-Bus activation of the portal, `--record` from a menu or a
//! terminal), which only asks and exits. Nothing runs while nobody
//! captures.

use crate::inner::{CaptureLaunch, InnerServer};
use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use std::ffi::OsString;
use std::io;
use std::process::{Child, Command};

pub use crate::inner::capture_wire::EXECUTABLE;

/// `crystal-capture` processes at once; launches past it are dropped.
const MAX_RUNNING: usize = 4;

/// Where XDG user directories may come from besides the helper allowlist:
/// where screenshots and recordings are saved.
const CAPTURE_ENV_ALLOW: &[&str] = &["XDG_PICTURES_DIR", "XDG_VIDEOS_DIR"];

/// The complete environment of a `crystal-capture` the compositor starts:
/// the [`crate::a11y::helper_environment`] of `inherited`, the user
/// directories it saves into, `WAYLAND_DISPLAY` for its windows (an
/// ordinary connection, with no capture), and `CRYSTAL_CAPTURE_FD=3`. The
/// caller clears the command's environment first.
pub fn environment(
    inherited: impl IntoIterator<Item = (OsString, OsString)>,
    display: &str,
) -> Vec<(OsString, OsString)> {
    let inherited: Vec<_> = inherited.into_iter().collect();
    let mut env = crate::a11y::helper_environment(inherited.iter().cloned());
    env.extend(inherited.into_iter().filter(|(name, _)| {
        name.to_str()
            .is_some_and(|name| CAPTURE_ENV_ALLOW.contains(&name))
    }));
    env.push(("WAYLAND_DISPLAY".into(), display.into()));
    env.push(("CRYSTAL_CAPTURE_FD".into(), "3".into()));
    env
}

struct Running {
    launch: CaptureLaunch,
    child: Child,
    exited: OwnedFd,
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The `crystal-capture` processes the compositor started.
pub struct Captures {
    insecure: bool,
    running: Vec<Running>,
}

impl Captures {
    pub fn new(insecure: bool) -> Self {
        Self {
            insecure,
            running: Vec::new(),
        }
    }

    /// Starts one for each launch asked for since the last call
    /// ([`InnerServer::take_capture_launches`]). A second portal or
    /// recording while one runs, or anything past [`MAX_RUNNING`], is
    /// dropped: the portal owns its bus name alone, and a recording is
    /// stopped from its tray icon.
    pub fn launch_requested(&mut self, inner: &InnerServer) {
        for (launch, wanted) in CaptureLaunch::ALL
            .into_iter()
            .zip(inner.take_capture_launches())
        {
            if !wanted {
                continue;
            }
            let busy = self.running.len() >= MAX_RUNNING
                || (launch != CaptureLaunch::Screenshot
                    && self.running.iter().any(|running| running.launch == launch));
            if busy {
                continue;
            }
            match self.spawn(inner, launch) {
                Ok(running) => self.running.push(running),
                Err(error) => eprintln!("failed to start {EXECUTABLE}: {error}"),
            }
        }
    }

    fn spawn(&self, inner: &InnerServer, launch: CaptureLaunch) -> io::Result<Running> {
        let own = std::env::current_exe()?;
        let executable = crate::a11y::helper_executable(&own, EXECUTABLE, self.insecure)?;
        let (server, client) = crystal_sys::net::UnixStream::pair()?;
        let mut command = Command::new(executable);
        command
            .env_clear()
            .envs(environment(std::env::vars_os(), inner.display_name()));
        if let Some(arg) = launch.arg() {
            command.arg(arg);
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
        inner.attach_capture(server);
        Ok(Running {
            launch,
            child,
            exited,
        })
    }

    /// Reaps the ones that exited.
    pub fn reap(&mut self) {
        self.running
            .retain_mut(|running| matches!(running.child.try_wait(), Ok(None)));
    }

    /// Readable when one exits, for the compositor's poll set.
    pub fn exit_fds(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        self.running.iter().map(|running| running.exited.as_fd())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_is_an_allowlist() {
        let env = environment(
            [
                ("HOME", "/home/u"),
                ("LD_PRELOAD", "/tmp/evil.so"),
                ("LD_LIBRARY_PATH", "/tmp"),
                ("WAYLAND_DISPLAY", "elsewhere"),
                ("XDG_PICTURES_DIR", "/home/u/Pics"),
                ("GST_PLUGIN_PATH", "/tmp"),
                ("CRYSTAL_CAPTURE_FD", "7"),
            ]
            .map(|(name, value)| (OsString::from(name), OsString::from(value))),
            "crystal-1",
        );
        let get = |name: &str| {
            let values: Vec<_> = env.iter().filter(|(key, _)| key == name).collect();
            assert!(values.len() <= 1, "{name} set once");
            values
                .first()
                .map(|(_, value)| value.to_str().unwrap().to_owned())
        };
        assert_eq!(get("HOME").as_deref(), Some("/home/u"));
        assert_eq!(get("XDG_PICTURES_DIR").as_deref(), Some("/home/u/Pics"));
        assert_eq!(get("WAYLAND_DISPLAY").as_deref(), Some("crystal-1"));
        assert_eq!(get("CRYSTAL_CAPTURE_FD").as_deref(), Some("3"));
        for name in ["LD_PRELOAD", "LD_LIBRARY_PATH", "GST_PLUGIN_PATH"] {
            assert_eq!(get(name), None, "{name} dropped");
        }
    }

    #[test]
    fn launches_round_trip() {
        for launch in CaptureLaunch::ALL {
            assert_eq!(CaptureLaunch::from_wire(launch.wire()), Some(launch));
        }
        assert_eq!(CaptureLaunch::from_wire(3), None);
    }
}
