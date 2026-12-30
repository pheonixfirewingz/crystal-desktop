//! AI connection sessions (`plan/accessibility.md`, "AI connection").
//!
//! An AI client starts `crystal-agent` as an MCP server on its standard
//! input and output. That process gets no access of its own: it passes its
//! pipes to `crystal_agent_launcher_v1.start` and waits. For each start the
//! compositor runs its own `crystal-agent` the way it runs the screen
//! reader (I1, I2): from the root-owned install next to the compositor
//! (unless `--insecure-dev-consumers`), with an allowlisted environment and
//! a compositor-made consumer connection on descriptor 3, the only kind
//! offered `crystal_a11y_consumer_v1`. The pipes reach it over that
//! connection (`transport`). It sees no window until the person answers
//! the prompt the shell draws for its `request_access`, and the answer holds
//! for that one session: the next session asks again.
//!
//! A session ends when its `crystal-agent` exits (the AI client closed its
//! input), when the launcher is destroyed or its client disconnects, when
//! the person ends it from the reading indicator, or when Settings turn
//! the AI connection off. Nothing runs while no session does.

use crate::a11y::{self, ConsumerKind, wire};
use crate::inner::{AgentLaunch, InnerServer};
use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use std::io;
use std::process::{Child, Command};

/// Sessions at once; more are answered `busy`.
pub const MAX_SESSIONS: usize = 2;

struct Session {
    /// The launcher told `ended`: `(client, object)`.
    launcher: (u64, u32),
    /// The agent's consumer connection.
    consumer: u64,
    child: Child,
    exited: OwnedFd,
}

/// The `crystal-agent` processes the compositor started, one per session.
pub struct AgentSessions {
    insecure: bool,
    sessions: Vec<Session>,
    last_session: u32,
}

impl AgentSessions {
    pub fn new(insecure: bool) -> Self {
        Self {
            insecure,
            sessions: Vec::new(),
            last_session: 0,
        }
    }

    /// Starts a session for each launch asked for since the last call, or
    /// tells the launcher why not: `enabled` is the AI connection switch.
    pub fn launch_requested(&mut self, inner: &InnerServer, enabled: bool) {
        for launch in inner.take_agent_launches() {
            let reason = if !enabled {
                Some(wire::ENDED_DISABLED)
            } else if self.sessions.len() >= MAX_SESSIONS {
                Some(wire::ENDED_BUSY)
            } else {
                None
            };
            if let Some(reason) = reason {
                inner.agent_ended(launch.client, launch.object, reason);
                continue;
            }
            let launcher = (launch.client, launch.object);
            match self.spawn(inner, launch) {
                Ok(session) => self.sessions.push(session),
                Err(error) => {
                    eprintln!(
                        "failed to start {}: {error}",
                        ConsumerKind::Agent.executable()
                    );
                    let reason = match error.kind() {
                        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => {
                            wire::ENDED_UNAVAILABLE
                        }
                        _ => wire::ENDED_BUSY,
                    };
                    inner.agent_ended(launcher.0, launcher.1, reason);
                }
            }
        }
    }

    fn spawn(&mut self, inner: &InnerServer, launch: AgentLaunch) -> io::Result<Session> {
        let own = std::env::current_exe()?;
        let executable = a11y::consumer_executable(&own, ConsumerKind::Agent, self.insecure)?;
        let (server, client) = crystal_sys::net::UnixStream::pair()?;
        let mut command = Command::new(executable);
        command.env_clear().envs(a11y::consumer_environment(
            ConsumerKind::Agent,
            std::env::vars_os(),
        ));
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
        self.last_session = self.last_session.wrapping_add(1).max(1);
        let consumer = inner.attach_agent_session(
            server,
            self.last_session,
            launch.requester,
            (launch.input, launch.output),
        );
        Ok(Session {
            launcher: (launch.client, launch.object),
            consumer,
            child,
            exited,
        })
    }

    /// Reaps sessions whose `crystal-agent` exited, and ends those whose
    /// launcher went away or that the person ended (`end_all`).
    pub fn supervise(&mut self, inner: &InnerServer) {
        let gone = inner.take_agent_launchers_gone();
        let end_all = inner.take_end_agent_sessions();
        self.sessions.retain_mut(|session| {
            let exited = !matches!(session.child.try_wait(), Ok(None));
            let launcher_gone = gone.iter().any(|&(client, object)| {
                client == session.launcher.0 && (object == u32::MAX || object == session.launcher.1)
            });
            if !(exited || launcher_gone || end_all) {
                return true;
            }
            let reason = if end_all && !exited {
                wire::ENDED_REVOKED
            } else {
                wire::ENDED_FINISHED
            };
            end(inner, session, reason);
            false
        });
    }

    /// Ends every session (the AI connection was switched off).
    pub fn end_all(&mut self, inner: &InnerServer, reason: u32) {
        for mut session in self.sessions.drain(..) {
            end(inner, &mut session, reason);
        }
    }

    /// Whether any session runs.
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// Readable when a session's `crystal-agent` exits, for the poll set.
    pub fn exit_fds(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        self.sessions.iter().map(|session| session.exited.as_fd())
    }
}

/// Disconnects the session's consumer at once (its access ends with it),
/// kills and reaps its `crystal-agent`, and tells the launcher.
fn end(inner: &InnerServer, session: &mut Session, reason: u32) {
    inner.close_a11y_consumer(session.consumer);
    let _ = session.child.kill();
    let _ = session.child.wait();
    inner.agent_ended(session.launcher.0, session.launcher.1, reason);
}

impl Drop for AgentSessions {
    fn drop(&mut self) {
        for session in &mut self.sessions {
            let _ = session.child.kill();
            let _ = session.child.wait();
        }
    }
}
