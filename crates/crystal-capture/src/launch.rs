//! `crystal-capture` started any way but by the compositor (D-Bus
//! activation of the portal, `--record` from a menu or a terminal): it gets
//! no pixels, so it only asks the compositor, over
//! `crystal_capture_launcher_v1`, to start its own `crystal-capture` for
//! the same mode, then exits. That one comes from the root-owned install
//! with an allowlisted environment and the compositor's connection, so no
//! library preloaded into this process ever sees a frame.

use crystal_sys::fd::AsFd;
use crystal_sys::poll::PollFd;
use crystal_ui::dbus::{Bus, BusKind, Kind, Value};
use crystal_wayland::{Arguments, Connection, Reader};
use std::io;
use std::time::{Duration, Instant};

const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const SYNC: u32 = 3;
const LAUNCHER: u32 = 4;
const DONE: u32 = 5;
const LAUNCHER_VERSION: u32 = 1;
const REQ_LAUNCH: u16 = 1;
const DBUS: &str = "org.freedesktop.DBus";
/// How long D-Bus activation waits for the compositor's portal to own its
/// name before this launcher gives up.
const PORTAL_START: Duration = Duration::from_secs(10);

/// What to start, as `crystal_capture_launcher_v1.launch` modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Screenshot = 0,
    Record = 1,
    Portal = 2,
}

/// Asks the compositor to start `crystal-capture` for `mode`. For the
/// portal it waits until that one owns the bus name, so that D-Bus
/// activation, which started this process, sees the name appear.
pub fn run(mode: Mode) -> io::Result<()> {
    if mode != Mode::Portal {
        return ask(mode);
    }
    let mut bus = Bus::open(BusKind::Session)?;
    let rule = crystal_ui::dbus::name_owner_match_rule(crate::portal::NAME)
        .ok_or_else(|| io::Error::other("bad portal name"))?;
    // Subscribe first, then look: an owner arriving in between is seen.
    bus.add_match(&rule)?;
    if has_owner(&mut bus)? {
        return Ok(());
    }
    ask(mode)?;
    let deadline = Instant::now() + PORTAL_START;
    loop {
        for message in bus.receive()? {
            let owned = message.kind == Some(Kind::Signal)
                && message.is_signal(DBUS, "NameOwnerChanged")
                && message.args.first().and_then(Value::as_str) == Some(crate::portal::NAME)
                && message
                    .args
                    .get(2)
                    .and_then(Value::as_str)
                    .is_some_and(|owner| !owner.is_empty());
            if owned {
                return Ok(());
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the compositor's crystal-capture did not take the portal name",
            ));
        }
        let mut fds = [PollFd::readable(bus.as_fd())];
        crystal_sys::poll::wait(&mut fds, Some(remaining))?;
    }
}

fn has_owner(bus: &mut Bus) -> io::Result<bool> {
    let reply = bus.call_wait(
        DBUS,
        "/org/freedesktop/DBus",
        DBUS,
        "NameHasOwner",
        &[Value::str(crate::portal::NAME)],
        Duration::from_secs(2),
    )?;
    Ok(reply.args.first().and_then(Value::as_bool).unwrap_or(false))
}

/// Binds the launcher global, sends `launch`, and waits for a round trip
/// so the request has reached the compositor before this process exits.
fn ask(mode: Mode) -> io::Result<()> {
    let runtime = crystal_sys::dirs::runtime_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is unset"))?;
    let display = std::env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-0".into());
    let mut connection = Connection::connect(&std::path::Path::new(&runtime).join(display))?;
    connection.send(DISPLAY, 1, Arguments::new().new_id(REGISTRY))?;
    connection.send(DISPLAY, 0, Arguments::new().new_id(SYNC))?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut bound = false;
    loop {
        let message = crate::grab::receive(&mut connection, deadline)?;
        if message.sender_id == REGISTRY && message.opcode == 0 {
            let mut reader = Reader::new(&message.body);
            let name = reader.uint()?;
            if reader.string()? == "crystal_capture_launcher_v1" {
                connection.send(
                    REGISTRY,
                    0,
                    Arguments::new()
                        .uint(name)
                        .string("crystal_capture_launcher_v1")
                        .uint(LAUNCHER_VERSION)
                        .new_id(LAUNCHER),
                )?;
                bound = true;
            }
        } else if message.sender_id == SYNC {
            break;
        } else if message.sender_id == DISPLAY && message.opcode == 0 {
            return Err(io::Error::other("the compositor refused the launcher"));
        }
    }
    if !bound {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the compositor cannot start crystal-capture (not a Crystal session)",
        ));
    }
    connection.send(LAUNCHER, REQ_LAUNCH, Arguments::new().uint(mode as u32))?;
    connection.send(DISPLAY, 0, Arguments::new().new_id(DONE))?;
    loop {
        let message = crate::grab::receive(&mut connection, deadline)?;
        if message.sender_id == DONE {
            return Ok(());
        }
        if message.sender_id == DISPLAY && message.opcode == 0 {
            return Err(io::Error::other("the compositor refused the launch"));
        }
    }
}
