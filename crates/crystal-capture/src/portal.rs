//! The portal backend for `Screenshot`, `PickColor`, and `ScreenCast`
//! (`org.freedesktop.impl.portal.desktop.crystal.capture`, D-Bus
//! activated; `crystal-portals.conf` routes these interfaces here).
//!
//! Every call must come from the root-owned `xdg-desktop-portal`, so no app
//! can skip the frontend; the app id shown in the prompt is the one the
//! frontend passes. Every call is asked about, whatever the permission
//! store holds. `PickColor` returns only the colour. `ScreenCast` streams
//! the screen as a PipeWire video node (see `stream`) after its prompt,
//! until the session closes or the stream ends by itself (then the session
//! is closed from this side). The process exits once it has been idle for a
//! while with no stream running.

use crate::grab;
use crate::stream::{Sink, Stream};
use crate::ui::{Delivery, Mode, Outcome, Request};
use crystal_sys::fd::AsFd;
use crystal_sys::poll::PollFd;
use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use std::collections::HashMap;
use std::fmt::Write as _;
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
/// `RequestName` flag: fail rather than queue behind another owner.
const DO_NOT_QUEUE: u32 = 0x4;
/// Portal response codes.
const OK: u32 = 0;
const CANCELLED: u32 = 1;
const OTHER: u32 = 2;
/// The backend quits after this long without a call or a stream.
const IDLE_EXIT: Duration = Duration::from_secs(60);
/// Screen shares at once; more are refused.
const MAX_STREAMS: usize = 4;

/// Whether `pid` runs a root-owned `xdg-desktop-portal`.
fn is_frontend(pid: u32) -> bool {
    let Some(exe) = crystal_sys::process::launch_origin(pid).executable else {
        return false;
    };
    let path = Path::new(&exe);
    path.file_name().is_some_and(|name| name == FRONTEND)
        && crystal_sys::fs::root_owned_file(path).is_ok()
}

/// The string argument at `index`, or empty.
fn arg(call: &Message, index: usize) -> String {
    call.args
        .get(index)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Replies a portal response; a caller gone meanwhile is not an error.
fn reply(bus: &mut Bus, call: &Message, code: u32, results: Value) {
    let _ = bus.reply(call, &[Value::U32(code), results]);
}

fn empty() -> Value {
    Value::properties([])
}

/// A `file://` URI for `path`: every byte outside RFC 3986's unreserved
/// characters and `/` is percent-encoded.
fn file_uri(path: &Path) -> String {
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            let _ = write!(uri, "%{byte:02X}");
        }
    }
    uri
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
        match crate::edit(frame, Mode::PickRegion, Delivery::Caller)? {
            Outcome::Image(image) => image,
            _ => {
                reply(bus, call, CANCELLED, empty());
                return Ok(());
            }
        }
    } else {
        frame
    };
    let uri = file_uri(&crate::save(&frame)?);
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
    match crate::edit(frame, Mode::PickColour, Delivery::Caller)? {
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

/// The backend's state between calls.
struct Portal {
    bus: Bus,
    /// The frontend's unique bus name, once its process was checked.
    frontend: Option<String>,
    /// Live screen shares, by session handle.
    streams: HashMap<String, Stream>,
    /// Numbers PipeWire node names, one per share.
    serial: u32,
}

impl Portal {
    /// Whether `call` comes from the root-owned frontend.
    fn sender_is_frontend(&mut self, call: &Message) -> bool {
        if self.frontend.as_deref() == Some(call.sender.as_str()) {
            return true;
        }
        let trusted = self
            .bus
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
            self.frontend = Some(call.sender.clone());
        }
        trusted
    }

    /// Refuses `call`: its sender is not the frontend.
    fn refuse(&mut self, call: &Message) -> io::Result<()> {
        eprintln!(
            "crystal-capture: refused {}.{} from {}: not {FRONTEND}",
            call.interface, call.member, call.sender
        );
        self.bus.reply_error(
            call,
            "org.freedesktop.DBus.Error.AccessDenied",
            "Only xdg-desktop-portal may call this interface",
        )
    }

    /// Stops and reaps the share of `session`, if any, and tells the
    /// frontend the session is closed.
    fn close_session(&mut self, session: &str) {
        if let Some(stream) = self.streams.remove(session) {
            let _ = stream.stop();
        }
        let _ = self.bus.signal(session, SESSION, "Closed", &[]);
    }

    /// `ScreenCast.Start`: ask, start the PipeWire node, reply its id.
    fn screencast(&mut self, call: &Message) -> io::Result<()> {
        let session = arg(call, 1);
        if session.is_empty()
            || self.streams.contains_key(&session)
            || self.streams.len() >= MAX_STREAMS
        {
            reply(&mut self.bus, call, OTHER, empty());
            return Ok(());
        }
        if crate::ask(Request::ScreenCast { app: arg(call, 2) })?.is_none() {
            reply(&mut self.bus, call, CANCELLED, empty());
            return Ok(());
        }
        std::thread::sleep(crate::SETTLE);
        self.serial = self.serial.wrapping_add(1);
        let name = format!("crystal-capture-{}-{}", std::process::id(), self.serial);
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
                Value::Struct(vec![
                    Value::I32(i32::try_from(width).unwrap_or(i32::MAX)),
                    Value::I32(i32::try_from(height).unwrap_or(i32::MAX)),
                ]),
            ),
            ("source_type", Value::U32(1)),
        ]);
        let streams_value = Value::Array {
            item: "(ua{sv})".into(),
            items: vec![Value::Struct(vec![Value::U32(node), props])],
        };
        self.streams.insert(session, stream);
        reply(
            &mut self.bus,
            call,
            OK,
            Value::properties([("streams", streams_value)]),
        );
        Ok(())
    }

    fn handle(&mut self, call: &Message) -> io::Result<()> {
        if call.interface == REQUEST && call.member == "Close" {
            return self.bus.reply(call, &[]);
        }
        if call.interface == SESSION && call.member == "Close" {
            // Only the frontend may end a share.
            if self.sender_is_frontend(call)
                && let Some(stream) = self.streams.remove(&call.path)
            {
                let _ = stream.stop();
            }
            let _ = self.bus.signal(&call.path, SESSION, "Closed", &[]);
            return self.bus.reply(call, &[]);
        }
        if call.path != PATH {
            return self.bus.reply_error(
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
                    return self.bus.reply_error(
                        call,
                        "org.freedesktop.DBus.Error.UnknownProperty",
                        "Unknown property",
                    );
                }
            };
            return self.bus.reply(call, &[Value::variant(value)]);
        }
        if !self.sender_is_frontend(call) {
            return self.refuse(call);
        }
        let result = match (call.interface.as_str(), call.member.as_str()) {
            (SCREENSHOT, "Screenshot") => {
                screenshot(&mut self.bus, call).map_err(|error| ("screenshot", error))
            }
            (SCREENSHOT, "PickColor") => {
                pick_colour(&mut self.bus, call).map_err(|error| ("pick colour", error))
            }
            (SCREENCAST, "CreateSession" | "SelectSources") => {
                return self.bus.reply(call, &[Value::U32(OK), empty()]);
            }
            (SCREENCAST, "Start") => self
                .screencast(call)
                .map_err(|error| ("screen share", error)),
            _ => {
                return self.bus.reply_error(
                    call,
                    "org.freedesktop.DBus.Error.UnknownMethod",
                    "Unknown method",
                );
            }
        };
        if let Err((what, error)) = result {
            eprintln!("crystal-capture: {what}: {error}");
            reply(&mut self.bus, call, OTHER, empty());
        }
        Ok(())
    }

    /// Waits for calls and for shares that end by themselves. Returns
    /// `false` once idle for [`IDLE_EXIT`] with no share running.
    fn turn(&mut self) -> io::Result<bool> {
        // While a share runs, there is no idle exit.
        let idle = self.streams.is_empty().then_some(IDLE_EXIT);
        let (calls, ended): (bool, Vec<String>) = {
            let mut fds = Vec::with_capacity(1 + self.streams.len());
            fds.push(PollFd::readable(self.bus.as_fd()));
            fds.extend(
                self.streams
                    .values()
                    .map(|stream| PollFd::readable(stream.ended.as_fd())),
            );
            if crystal_sys::poll::wait(&mut fds, idle)? == 0 {
                return Ok(!self.streams.is_empty());
            }
            let ended = self
                .streams
                .keys()
                .zip(&fds[1..])
                .filter(|(_, fd)| fd.is_ready())
                .map(|(session, _)| session.clone())
                .collect();
            (fds[0].is_ready(), ended)
        };
        // The screen changed size or GStreamer quit: reap it, end the session.
        for session in ended {
            self.close_session(&session);
        }
        if calls {
            for message in self.bus.receive()? {
                if message.kind == Some(Kind::Call) {
                    self.handle(&message)?;
                }
            }
        }
        Ok(true)
    }
}

/// `--portal`: serve the portal interfaces until idle.
pub fn run() -> io::Result<()> {
    let mut bus = Bus::open(BusKind::Session)?;
    // Never replace or queue behind another owner.
    if bus.request_name(NAME, DO_NOT_QUEUE)? == 0 {
        return Ok(());
    }
    let mut portal = Portal {
        bus,
        frontend: None,
        streams: HashMap::new(),
        serial: 0,
    };
    while portal.turn()? {}
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_frontend_is_trusted() {
        assert!(!is_frontend(std::process::id()));
    }

    #[test]
    fn file_uris_are_percent_encoded() {
        assert_eq!(
            file_uri(Path::new("/home/a b/Shot #1 é%.png")),
            "file:///home/a%20b/Shot%20%231%20%C3%A9%25.png"
        );
    }
}
