//! `crystal-atspi`: Crystal's AT-SPI bridge. The compositor starts it from
//! the root-owned install with a compositor-made connection as descriptor 3
//! (`CRYSTAL_ATSPI_FD`), the only one offered `crystal_a11y_bridge_v1`
//! (`plan/accessibility.md`, "AT-SPI bridge").
//!
//! It hosts the session's private AT-SPI bus on the socket the compositor
//! hands it (`bus_socket`), takes `org.a11y.Bus` on the session bus, and
//! describes the windows of apps without a Crystal provider (GTK, Qt,
//! Chromium, Firefox, Electron) to the compositor's broker, which applies
//! the same policy to them as to Crystal's apps. No other program can read
//! the bus: apps reach only the bridge, never each other.
//!
//! One poll set holds the compositor connection, the bus socket, every app
//! connection, and the session bus. With nothing asked it waits with no
//! timeout; the only deadlines are a running walk, an action, and a held
//! change.

mod bridge;
mod broker;
mod roles;
mod session;
mod walk;

use bridge::{Bridge, Out, PerformRequest, WindowInfo};
use broker::Broker;
use crystal_sys::fd::AsFd;
use crystal_sys::poll::PollFd;
use crystal_wayland::a11y::wire::{
    BRIDGE_EVT_BUS_SOCKET, BRIDGE_EVT_ENABLED, BRIDGE_EVT_PERFORM, BRIDGE_EVT_SNAPSHOT_REQUEST,
    BRIDGE_EVT_SUBSCRIBE, BRIDGE_EVT_WINDOW, BRIDGE_EVT_WINDOW_REMOVED, BRIDGE_REQ_CHANGED,
    BRIDGE_REQ_NO_TREE, BRIDGE_REQ_PERFORMED, BRIDGE_REQ_SNAPSHOT, BRIDGE_VERSION, join, split,
};
use crystal_wayland::a11y::{self as codec, Action};
use crystal_wayland::{Arguments, Connection, Message, Reader as Args};
use session::SessionBus;
use std::io;
use std::time::Instant;

const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const SYNC: u32 = 3;
const BRIDGE: u32 = 4;

const DISPLAY_REQ_SYNC: u16 = 0;
const DISPLAY_REQ_GET_REGISTRY: u16 = 1;
const DISPLAY_EVT_ERROR: u16 = 0;
const REGISTRY_REQ_BIND: u16 = 0;
const REGISTRY_EVT_GLOBAL: u16 = 0;
const CALLBACK_EVT_DONE: u16 = 0;

fn main() {
    let _ = crystal_sys::process::return_large_allocations();
    let fd = std::env::var("CRYSTAL_ATSPI_FD")
        .ok()
        .and_then(|fd| fd.parse().ok());
    let stream = match fd.map(crystal_sys::net::take_inherited_stream) {
        Some(Ok(stream)) => stream,
        _ => {
            eprintln!("crystal-atspi: the compositor starts it; it cannot be run on its own");
            std::process::exit(2);
        }
    };
    let Some(uid) = crystal_sys::net::peer_uid(&stream) else {
        eprintln!("crystal-atspi: cannot tell the session's user");
        std::process::exit(2);
    };
    let address = std::env::var("AT_SPI_BUS_ADDRESS").unwrap_or_default();
    let connection = match Connection::from_stream(stream) {
        Ok(connection) => connection,
        Err(error) => {
            eprintln!("crystal-atspi: {error}");
            std::process::exit(1);
        }
    };
    if let Err(error) = run(connection, uid, address)
        && error.kind() != io::ErrorKind::UnexpectedEof
    {
        eprintln!("crystal-atspi: {error}");
        std::process::exit(1);
    }
}

fn run(mut connection: Connection, uid: u32, address: String) -> io::Result<()> {
    bind_bridge(&mut connection)?;
    let mut broker = Broker::new(uid);
    let mut bridge = Bridge::default();
    let mut session = (!address.is_empty())
        .then(|| SessionBus::open(address))
        .flatten();
    loop {
        while connection.has_buffered_message() {
            let message = connection.receive()?;
            compositor_event(&mut broker, &mut bridge, &mut session, message)?;
        }
        flush_out(&mut connection, &mut bridge)?;
        let now = Instant::now();
        let timeout = bridge
            .deadline()
            .map(|at| at.saturating_duration_since(now));
        // Ready flags: compositor, bus socket, session bus, then apps.
        let (compositor, listener, session_ready, apps) = {
            let mut fds = vec![PollFd::readable(connection.as_fd())];
            let listener_at = broker.listener_fd().map(|fd| {
                fds.push(PollFd::readable(fd));
                fds.len() - 1
            });
            let session_at = session.as_ref().map(|session| {
                fds.push(PollFd::readable(session.bus().as_fd()));
                fds.len() - 1
            });
            let conns = broker.conn_fds();
            let first_app = fds.len();
            for &(_, fd, writing) in &conns {
                fds.push(if writing {
                    PollFd::readable_or_writable(fd)
                } else {
                    PollFd::readable(fd)
                });
            }
            crystal_sys::poll::wait(&mut fds, timeout)?;
            let ready = |at: Option<usize>| at.is_some_and(|at| fds[at].is_ready());
            let apps: Vec<(broker::ConnId, bool)> = conns
                .iter()
                .enumerate()
                .filter(|(index, _)| fds[first_app + index].is_ready())
                .map(|(_, &(id, _, writing))| (id, writing))
                .collect();
            (
                fds[0].is_ready(),
                ready(listener_at),
                ready(session_at),
                apps,
            )
        };
        if compositor {
            let message = connection.receive()?;
            compositor_event(&mut broker, &mut bridge, &mut session, message)?;
        }
        if listener {
            broker.accept();
        }
        if session_ready
            && let Some(bus) = session.as_mut()
            && bus.readable().is_err()
        {
            session = None;
        }
        for (conn, writing) in apps {
            if writing {
                broker.writable(conn);
            }
            broker.readable(conn);
        }
        let now = Instant::now();
        let incoming = broker.take_incoming();
        bridge.incoming(&mut broker, incoming, now);
        bridge.expire(now);
    }
}

/// One event from the compositor's broker.
fn compositor_event(
    broker: &mut Broker,
    bridge: &mut Bridge,
    session: &mut Option<SessionBus>,
    message: Message,
) -> io::Result<()> {
    if message.sender_id == DISPLAY && message.opcode == DISPLAY_EVT_ERROR {
        return Err(display_error(&message));
    }
    if message.sender_id != BRIDGE {
        return Ok(());
    }
    let mut args = Args::new(&message.body);
    let now = Instant::now();
    match message.opcode {
        BRIDGE_EVT_BUS_SOCKET => {
            let Some(fd) = message.fds.into_iter().next() else {
                return Ok(());
            };
            broker.set_listener(crystal_sys::net::listener_from_fd(fd)?);
        }
        BRIDGE_EVT_ENABLED => {
            let on = args.uint()? != 0;
            bridge.set_enabled(broker, on);
            if let Some(bus) = session.as_mut()
                && bus.set_enabled(on).is_err()
            {
                *session = None;
            }
        }
        BRIDGE_EVT_WINDOW => {
            let window = join(args.uint()?, args.uint()?);
            let pid = args.uint()?;
            let app_id = args.string()?.to_owned();
            let title = args.string()?.to_owned();
            let focused = args.uint()? != 0;
            let origin = (args.int()?, args.int()?);
            let size = (args.uint()?, args.uint()?);
            bridge.window(
                window,
                WindowInfo {
                    pid,
                    app_id,
                    title,
                    focused,
                    origin,
                    size,
                },
            );
        }
        BRIDGE_EVT_WINDOW_REMOVED => {
            let window = join(args.uint()?, args.uint()?);
            bridge.window_removed(broker, window);
        }
        BRIDGE_EVT_SUBSCRIBE => {
            let window = join(args.uint()?, args.uint()?);
            let on = args.uint()? != 0;
            bridge.subscribe(broker, window, on);
        }
        BRIDGE_EVT_SNAPSHOT_REQUEST => {
            let serial = args.uint()?;
            let window = join(args.uint()?, args.uint()?);
            bridge.snapshot_request(broker, serial, window, now);
        }
        BRIDGE_EVT_PERFORM => {
            let serial = args.uint()?;
            let window = join(args.uint()?, args.uint()?);
            let node = join(args.uint()?, args.uint()?);
            let _generation = join(args.uint()?, args.uint()?);
            let action = Action::from_wire(args.uint()?);
            let value = args.string()?.to_owned();
            bridge.perform(
                broker,
                PerformRequest {
                    serial,
                    window,
                    node,
                    action,
                    value,
                },
                now,
            );
        }
        _ => {}
    }
    Ok(())
}

/// Sends the bridge's answers to the compositor.
fn flush_out(connection: &mut Connection, bridge: &mut Bridge) -> io::Result<()> {
    for out in bridge.take_out() {
        match out {
            Out::Snapshot { serial, snapshot } => {
                let file = codec::encode(&snapshot)
                    .ok()
                    .and_then(|bytes| crystal_sys::shm::sealed_memfd("crystal-atspi", &bytes).ok());
                match file {
                    Some(file) => {
                        let size = file.metadata().map_or(0, |m| m.len()) as u32;
                        connection.send_fd(
                            BRIDGE,
                            BRIDGE_REQ_SNAPSHOT,
                            Arguments::new().uint(serial).uint(size),
                            file.as_fd(),
                        )?;
                    }
                    None => {
                        connection.send(
                            BRIDGE,
                            BRIDGE_REQ_NO_TREE,
                            Arguments::new().uint(serial),
                        )?;
                    }
                }
            }
            Out::NoTree(serial) => {
                connection.send(BRIDGE, BRIDGE_REQ_NO_TREE, Arguments::new().uint(serial))?;
            }
            Out::Performed { serial, result } => {
                connection.send(
                    BRIDGE,
                    BRIDGE_REQ_PERFORMED,
                    Arguments::new().uint(serial).uint(result),
                )?;
            }
            Out::Changed(window) => {
                let (lo, hi) = split(window);
                connection.send(
                    BRIDGE,
                    BRIDGE_REQ_CHANGED,
                    Arguments::new().uint(lo).uint(hi),
                )?;
            }
        }
    }
    Ok(())
}

/// Binds `crystal_a11y_bridge_v1`, which the compositor offers only on
/// this connection. A `wl_display.sync` bounds the wait for the globals.
fn bind_bridge(connection: &mut Connection) -> io::Result<()> {
    connection.send(
        DISPLAY,
        DISPLAY_REQ_GET_REGISTRY,
        Arguments::new().new_id(REGISTRY),
    )?;
    connection.send(DISPLAY, DISPLAY_REQ_SYNC, Arguments::new().new_id(SYNC))?;
    let mut global = None;
    loop {
        let message = connection.receive()?;
        match (message.sender_id, message.opcode) {
            (REGISTRY, REGISTRY_EVT_GLOBAL) => {
                let mut args = Args::new(&message.body);
                let name = args.uint()?;
                let interface = args.string()?;
                let version = args.uint()?;
                if interface == "crystal_a11y_bridge_v1" && version >= BRIDGE_VERSION {
                    global = Some(name);
                }
            }
            (SYNC, CALLBACK_EVT_DONE) => break,
            (DISPLAY, DISPLAY_EVT_ERROR) => return Err(display_error(&message)),
            _ => {}
        }
    }
    let name = global.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "the compositor offers no crystal_a11y_bridge_v1 here",
        )
    })?;
    connection.send(
        REGISTRY,
        REGISTRY_REQ_BIND,
        Arguments::new()
            .uint(name)
            .string("crystal_a11y_bridge_v1")
            .uint(BRIDGE_VERSION)
            .new_id(BRIDGE),
    )?;
    connection.register_interface(BRIDGE, "crystal_a11y_bridge_v1");
    connection.register_fd_event(BRIDGE, BRIDGE_EVT_BUS_SOCKET, 1);
    Ok(())
}

fn display_error(message: &Message) -> io::Error {
    let mut args = Args::new(&message.body);
    let detail = (|| -> io::Result<String> {
        let object = args.uint()?;
        let code = args.uint()?;
        Ok(format!("object {object} code {code}: {}", args.string()?))
    })()
    .unwrap_or_else(|_| "malformed error".into());
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("protocol error: {detail}"),
    )
}
