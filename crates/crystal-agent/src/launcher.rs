//! `crystal-agent` started by an AI client: it has no access of its own. It
//! hands its standard input and output to the compositor over
//! `crystal_agent_launcher_v1.start` and waits for `ended`; the
//! compositor's own `crystal-agent` serves the session on those pipes.
//! When no session can start, it answers the client itself, with every
//! tool explaining why, so the client never hangs.

use crate::mcp::{self, Incoming};
use crystal_sys::fd::AsFd;
use crystal_sys::poll::PollFd;
use crystal_wayland::a11y::wire::{
    ENDED_BUSY, ENDED_DISABLED, ENDED_FINISHED, ENDED_REVOKED, ENDED_UNAVAILABLE,
    LAUNCHER_EVT_ENDED, LAUNCHER_REQ_START, LAUNCHER_VERSION,
};
use crystal_wayland::{Arguments, Connection, Reader};
use std::io::{self, BufRead, Read, Write};
use std::time::{Duration, Instant};

const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const SYNC: u32 = 3;
const LAUNCHER: u32 = 4;
const INTERFACE: &str = "crystal_agent_launcher_v1";

/// Starts the session and waits for it to end.
pub fn run() -> io::Result<()> {
    let reason = match start_session() {
        Ok(reason) => reason,
        Err(error) => {
            eprintln!("crystal-agent: {error}");
            return serve_unavailable(
                "The AI connection is only available inside a Crystal desktop session.",
            );
        }
    };
    match reason {
        ENDED_FINISHED | ENDED_REVOKED => Ok(()),
        ENDED_DISABLED => serve_unavailable(
            "The AI connection is off. The person can turn it on in Settings › \
             Accessibility; each session then asks them first.",
        ),
        ENDED_BUSY => serve_unavailable(
            "Too many AI connection sessions are running. Close one and start again.",
        ),
        ENDED_UNAVAILABLE => serve_unavailable(
            "Crystal's agent is not installed where the desktop trusts it (a root-owned \
             install such as /usr/lib/crystal).",
        ),
        _ => serve_unavailable("The desktop ended this AI connection session."),
    }
}

/// Connects, passes the pipes, and blocks until `ended`, whose reason it
/// returns. The connection closing counts as the session finishing.
fn start_session() -> io::Result<u32> {
    let runtime = crystal_sys::dirs::runtime_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is unset"))?;
    let display = std::env::var_os("WAYLAND_DISPLAY")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "WAYLAND_DISPLAY is unset"))?;
    let mut connection = Connection::connect(&std::path::Path::new(&runtime).join(display))?;
    connection.send(DISPLAY, 1, Arguments::new().new_id(REGISTRY))?;
    connection.send(DISPLAY, 0, Arguments::new().new_id(SYNC))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut bound = false;
    loop {
        let message = receive(&mut connection, Some(deadline))?;
        match (message.sender_id, message.opcode) {
            (REGISTRY, 0) => {
                let mut reader = Reader::new(&message.body);
                let name = reader.uint()?;
                if reader.string()? == INTERFACE && reader.uint()? >= LAUNCHER_VERSION {
                    connection.send(
                        REGISTRY,
                        0,
                        Arguments::new()
                            .uint(name)
                            .string(INTERFACE)
                            .uint(LAUNCHER_VERSION)
                            .new_id(LAUNCHER),
                    )?;
                    bound = true;
                }
            }
            (SYNC, 0) => break,
            (DISPLAY, 0) => return Err(io::Error::other("the compositor refused the launcher")),
            _ => {}
        }
    }
    if !bound {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the compositor offers no AI connection (not a Crystal session)",
        ));
    }
    let stdin = io::stdin();
    let stdout = io::stdout();
    connection.send_fds(
        LAUNCHER,
        LAUNCHER_REQ_START,
        Arguments::new(),
        &[stdin.as_fd(), stdout.as_fd()],
    )?;
    // No deadline: the session lasts as long as the AI client wants it.
    loop {
        let message = match receive(&mut connection, None) {
            Ok(message) => message,
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                return Ok(ENDED_FINISHED);
            }
            Err(error) => return Err(error),
        };
        if message.sender_id == LAUNCHER && message.opcode == LAUNCHER_EVT_ENDED {
            return Reader::new(&message.body).uint();
        }
        if message.sender_id == DISPLAY && message.opcode == 0 {
            return Err(io::Error::other("the compositor refused the session"));
        }
    }
}

fn receive(
    connection: &mut Connection,
    deadline: Option<Instant>,
) -> io::Result<crystal_wayland::Message> {
    loop {
        if connection.has_buffered_message() {
            return connection.receive();
        }
        let timeout = deadline.map(|at| at.saturating_duration_since(Instant::now()));
        if timeout.is_some_and(|timeout| timeout.is_zero()) {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the compositor did not answer",
            ));
        }
        let mut fds = [PollFd::readable(connection.as_fd())];
        if crystal_sys::poll::wait(&mut fds, timeout)? > 0 {
            return connection.receive();
        }
    }
}

/// Answers the client with `reason` for every tool call until it closes
/// its input. Blocking reads only: nothing runs between messages.
fn serve_unavailable(reason: &str) -> io::Result<()> {
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut stdout = io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = input
            .by_ref()
            .take(mcp::MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(());
        }
        if line.len() > mcp::MAX_LINE {
            // Drop the rest of an overlong line.
            let mut rest = Vec::new();
            input.read_until(b'\n', &mut rest)?;
            continue;
        }
        let answer = match mcp::parse(&line) {
            Some(Incoming::Call { id, .. }) => Some(mcp::tool_result(&id, reason, true)),
            Some(Incoming::Request { id, method, params }) => {
                Some(mcp::answer_common(&id, &method, &params))
            }
            Some(Incoming::Invalid { id, code, message }) => Some(mcp::error(&id, code, &message)),
            Some(Incoming::Notification { .. }) | None => None,
        };
        if let Some(answer) = answer {
            stdout.write_all(answer.as_bytes())?;
            stdout.write_all(b"\n")?;
            stdout.flush()?;
        }
    }
}
