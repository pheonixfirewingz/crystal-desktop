//! The portal backend for `Screenshot`, `PickColor`, and `ScreenCast`
//! (`org.freedesktop.impl.portal.desktop.crystal.capture`, D-Bus
//! activated; `crystal-portals.conf` routes these interfaces here).
//!
//! Every call must come from the root-owned `xdg-desktop-portal`, so no app
//! can skip the frontend; the app id shown in the prompt is the one the
//! frontend passes. Every call is asked about, whatever the permission
//! store holds. `PickColor` returns only the colour. `ScreenCast` streams
//! the screen as a PipeWire video node (see `stream`) after its prompt,
//! until the session closes. The process exits once it has been idle for a
//! while with no stream running.

use crate::grab;
use crate::stream::{Sink, Stream};
use crate::ui::{Mode, Outcome, Request};
use crystal_sys::fd::AsFd;
use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::time::Duration;

const NAME: &str = "org.freedesktop.impl.portal.desktop.crystal.capture";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SCREENSHOT: &str = "org.freedesktop.impl.portal.Screenshot";
const SCREENCAST: &str = "org.freedesktop.impl.portal.ScreenCast";
const REQUEST: &str = "org.freedesktop.impl.portal.Request";
const SESSION: &str = "org.freedesktop.impl.portal.Session";
const FRONTEND: &str = "xdg-desktop-portal";
const OK: u32 = 0;
const CANCELLED: u32 = 1;
const OTHER: u32 = 2;
/// The backend quits after this long without a call or a stream.
const IDLE_EXIT: Duration = Duration::from_secs(60);
/// Screen shares at once; more are refused.
const MAX_STREAMS: usize = 4;

/// Live screen shares, by session handle.
type Streams = HashMap<String, Stream>;

/// `ScreenCast.Start`: ask, start the PipeWire node, reply its id.
fn screencast(
    bus: &mut Bus,
    call: &Message,
    streams: &mut Streams,
    serial: &mut u32,
) -> io::Result<()> {
    let session = arg(call, 1);
    if session.is_empty() || streams.contains_key(&session) || streams.len() >= MAX_STREAMS {
        reply(bus, call, OTHER, empty());
        return Ok(());
    }
    if crate::ask(Request::ScreenCast { app: arg(call, 2) })?.is_none() {
        reply(bus, call, CANCELLED, empty());
        return Ok(());
    }
    std::thread::sleep(crate::SETTLE);
    *serial = serial.wrapping_add(1);
    let name = format!("crystal-capture-{}-{serial}", std::process::id());
    let stream = Stream::start(Sink::PipeWire(&name))?;
    let node = crystal_ui::pipewire::wait_for_node(&name, Duration::from_secs(5))?;
    let (width, height) = stream.size;
    let props = Value::properties([
        (
            "position",
            Value::Struct(vec![Value::I32(0), Value::I32(0)]),
        ),
        (
            "size",
            Value::Struct(vec![Value::I32(width as i32), Value::I32(height as i32)]),
        ),
        ("source_type", Value::U32(1)),
    ]);
    let streams_value = Value::Array {
        item: "(ua{sv})".into(),
        items: vec![Value::Struct(vec![Value::U32(node), props])],
    };
    streams.insert(session, stream);
    reply(
        bus,
        call,
        OK,
        Value::properties([("streams", streams_value)]),
    );
    Ok(())
}

/// Whether `pid` runs a root-owned `xdg-desktop-portal`.
fn is_frontend(pid: u32) -> bool {
    let Some(exe) = crystal_sys::process::launch_origin(pid).executable else {
        return false;
    };
    let path = Path::new(&exe);
    path.file_name().is_some_and(|name| name == FRONTEND)
        && crystal_sys::fs::root_owned_file(path).is_ok()
}

fn sender_is_frontend(bus: &mut Bus, call: &Message, known: &mut Option<String>) -> bool {
    if known.as_deref() == Some(call.sender.as_str()) {
        return true;
    }
    let trusted = bus
        .call_wait(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            &[Value::str(call.sender.clone())],
            Duration::from_secs(2),
        )
        .ok()
        .and_then(|reply| reply.args.first().and_then(Value::as_u32))
        .is_some_and(is_frontend);
    if trusted {
        *known = Some(call.sender.clone());
    }
    trusted
}

fn arg(call: &Message, index: usize) -> String {
    call.args
        .get(index)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn reply(bus: &mut Bus, call: &Message, code: u32, results: Value) {
    let _ = bus.reply(call, &[Value::U32(code), results]);
}

fn empty() -> Value {
    Value::properties([])
}

/// `Screenshot`: ask, grab, optionally pick a region, save, reply the URI.
fn screenshot(bus: &mut Bus, call: &Message) -> io::Result<()> {
    let interactive = call
        .args
        .get(3)
        .and_then(|o| o.get("interactive"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let request = Request::PortalScreenshot {
        app: arg(call, 1),
        interactive,
    };
    if crate::ask(request)?.is_none() {
        reply(bus, call, CANCELLED, empty());
        return Ok(());
    }
    std::thread::sleep(crate::SETTLE);
    let frame = grab::frame()?;
    let frame = if interactive {
        match crate::edit(frame, Mode::PickRegion, false)? {
            Outcome::Image(image) => image,
            _ => {
                reply(bus, call, CANCELLED, empty());
                return Ok(());
            }
        }
    } else {
        frame
    };
    let path = crate::save(&frame)?;
    let uri = format!("file://{}", path.display()).replace(' ', "%20");
    reply(bus, call, OK, Value::properties([("uri", Value::str(uri))]));
    Ok(())
}

/// `PickColor`: ask, grab, let the user click, reply only the colour.
fn pick_colour(bus: &mut Bus, call: &Message) -> io::Result<()> {
    if crate::ask(Request::PickColor { app: arg(call, 1) })?.is_none() {
        reply(bus, call, CANCELLED, empty());
        return Ok(());
    }
    std::thread::sleep(crate::SETTLE);
    let frame = grab::frame()?;
    match crate::edit(frame, Mode::PickColour, false)? {
        Outcome::Colour((r, g, b)) => reply(
            bus,
            call,
            OK,
            Value::properties([(
                "color",
                Value::Struct(vec![Value::F64(r), Value::F64(g), Value::F64(b)]),
            )]),
        ),
        _ => reply(bus, call, CANCELLED, empty()),
    }
    Ok(())
}

fn handle(
    bus: &mut Bus,
    call: &Message,
    frontend: &mut Option<String>,
    streams: &mut Streams,
    serial: &mut u32,
) -> io::Result<()> {
    if call.interface == REQUEST && call.member == "Close" {
        return bus.reply(call, &[]);
    }
    if call.interface == SESSION && call.member == "Close" {
        // Only the frontend may end a share.
        if sender_is_frontend(bus, call, frontend)
            && let Some(stream) = streams.remove(&call.path)
        {
            let _ = stream.stop();
        }
        let _ = bus.signal(&call.path, SESSION, "Closed", &[]);
        return bus.reply(call, &[]);
    }
    if call.path != PATH {
        return bus.reply_error(
            call,
            "org.freedesktop.DBus.Error.UnknownObject",
            "No such object",
        );
    }
    if call.interface == "org.freedesktop.DBus.Properties" && call.member == "Get" {
        let value = match arg(call, 1).as_str() {
            "version" => Value::U32(if arg(call, 0) == SCREENCAST { 5 } else { 2 }),
            // Monitors only (1); no cursor modes beyond hidden (1).
            "AvailableSourceTypes" | "AvailableCursorModes" => Value::U32(1),
            _ => {
                return bus.reply_error(
                    call,
                    "org.freedesktop.DBus.Error.UnknownProperty",
                    "Unknown property",
                );
            }
        };
        return bus.reply(call, &[Value::variant(value)]);
    }
    if !sender_is_frontend(bus, call, frontend) {
        eprintln!(
            "crystal-capture: refused {}.{} from {}: not {FRONTEND}",
            call.interface, call.member, call.sender
        );
        return bus.reply_error(
            call,
            "org.freedesktop.DBus.Error.AccessDenied",
            "Only xdg-desktop-portal may call this interface",
        );
    }
    match (call.interface.as_str(), call.member.as_str()) {
        (SCREENSHOT, "Screenshot") => {
            if let Err(error) = screenshot(bus, call) {
                eprintln!("crystal-capture: screenshot: {error}");
                reply(bus, call, OTHER, empty());
            }
            Ok(())
        }
        (SCREENSHOT, "PickColor") => {
            if let Err(error) = pick_colour(bus, call) {
                eprintln!("crystal-capture: pick colour: {error}");
                reply(bus, call, OTHER, empty());
            }
            Ok(())
        }
        (SCREENCAST, "CreateSession" | "SelectSources") => {
            bus.reply(call, &[Value::U32(OK), empty()])
        }
        (SCREENCAST, "Start") => {
            if let Err(error) = screencast(bus, call, streams, serial) {
                eprintln!("crystal-capture: screen share: {error}");
                reply(bus, call, OTHER, empty());
            }
            Ok(())
        }
        _ => bus.reply_error(
            call,
            "org.freedesktop.DBus.Error.UnknownMethod",
            "Unknown method",
        ),
    }
}

pub fn run() -> io::Result<()> {
    let mut bus = Bus::open(BusKind::Session)?;
    // Never replace or queue behind another owner.
    if bus.request_name(NAME, 0x4)? == 0 {
        return Ok(());
    }
    let mut frontend = None;
    let mut streams = Streams::new();
    let mut serial = 0;
    loop {
        // While a share runs, wait for the bus only: no idle exit.
        let idle = streams.is_empty().then_some(IDLE_EXIT);
        let mut fds = [crystal_sys::poll::PollFd::readable(bus.as_fd())];
        if crystal_sys::poll::wait(&mut fds, idle)? == 0 {
            return Ok(());
        }
        for message in bus.receive()? {
            if message.kind == Some(Kind::Call) {
                handle(&mut bus, &message, &mut frontend, &mut streams, &mut serial)?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn only_the_frontend_is_trusted() {
        assert!(!super::is_frontend(std::process::id()));
    }
}
