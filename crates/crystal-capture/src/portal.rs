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
//! is closed from this side). Each call's prompt runs on a thread of its
//! own, one at a time, so the bus is served meanwhile (`Session.Close`
//! ends a share, or a share still being asked about, while a prompt is
//! open). The process exits once it has been idle for a while with no
//! stream or prompt running.

use crate::grab;
use crate::stream::{Sink, Stream};
use crate::ui::{Delivery, Mode, Outcome, Request};
use crystal_sys::fd::AsFd;
use crystal_sys::poll::{PollFd, Waker};
use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use crystal_ui::dnd::file_uri;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::Duration;

pub(crate) const NAME: &str = "org.freedesktop.impl.portal.desktop.crystal.capture";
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

/// What a job's worker hands back: the response for its call and, for a
/// screen share, the running stream.
struct Done {
    code: u32,
    results: Value,
    stream: Option<Stream>,
}

impl Done {
    fn answer(code: u32) -> Self {
        Self {
            code,
            results: empty(),
            stream: None,
        }
    }
}

/// `Screenshot`: ask, grab, optionally pick a region, save, the URI.
fn screenshot(app: String, interactive: bool) -> io::Result<Done> {
    let request = Request::PortalScreenshot { app, interactive };
    if crate::ask(request)?.is_none() {
        return Ok(Done::answer(CANCELLED));
    }
    std::thread::sleep(crate::SETTLE);
    let frame = grab::frame()?;
    let frame = if interactive {
        match crate::edit(frame, Mode::PickRegion, Delivery::Caller)? {
            Outcome::Image(image) => image,
            _ => return Ok(Done::answer(CANCELLED)),
        }
    } else {
        frame
    };
    let uri = file_uri(&crate::save(&frame)?);
    Ok(Done {
        code: OK,
        results: Value::properties([("uri", Value::str(uri))]),
        stream: None,
    })
}

/// `PickColor`: ask, grab, let the user click, only the colour.
fn pick_colour(app: String) -> io::Result<Done> {
    if crate::ask(Request::PickColor { app })?.is_none() {
        return Ok(Done::answer(CANCELLED));
    }
    std::thread::sleep(crate::SETTLE);
    let frame = grab::frame()?;
    Ok(
        match crate::edit(frame, Mode::PickColour, Delivery::Caller)? {
            Outcome::Colour((r, g, b)) => Done {
                code: OK,
                results: Value::properties([(
                    "color",
                    Value::Struct(vec![Value::F64(r), Value::F64(g), Value::F64(b)]),
                )]),
                stream: None,
            },
            _ => Done::answer(CANCELLED),
        },
    )
}

/// `ScreenCast.Start`: ask, start the PipeWire node named `name`, its id
/// and size.
fn screencast(app: String, name: String) -> io::Result<Done> {
    if crate::ask(Request::ScreenCast { app })?.is_none() {
        return Ok(Done::answer(CANCELLED));
    }
    std::thread::sleep(crate::SETTLE);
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
    Ok(Done {
        code: OK,
        results: Value::properties([("streams", streams_value)]),
        stream: Some(stream),
    })
}

/// Calls waiting for the prompt; more are answered at once with an error.
const MAX_QUEUED: usize = 4;

/// The prompt (and grab, editor, or share start) of one call, running on
/// its own thread so the bus keeps being served: `Session.Close` and the
/// end of a share work while a prompt is open. One runs at a time, so no
/// prompt of this process is on screen when another call grabs the frame.
struct Job {
    call: Message,
    /// The share's session, for `ScreenCast.Start`.
    session: Option<String>,
    /// The frontend closed that session while the prompt was open.
    closed: bool,
    done: mpsc::Receiver<io::Result<Done>>,
    waker: Arc<Waker>,
    thread: Option<std::thread::JoinHandle<()>>,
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
    /// The call whose prompt is open.
    job: Option<Job>,
    /// Calls waiting for it, in order.
    queued: VecDeque<Message>,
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
    /// frontend the session is closed. A share still being asked about is
    /// stopped as soon as its prompt ends.
    fn close_session(&mut self, session: &str) {
        if let Some(stream) = self.streams.remove(session) {
            stream.terminate();
        }
        if let Some(job) = &mut self.job
            && job.session.as_deref() == Some(session)
        {
            job.closed = true;
        }
        self.queued
            .retain(|call| !(call.member == "Start" && arg(call, 1) == session));
        let _ = self.bus.signal(session, SESSION, "Closed", &[]);
    }

    /// Shares running or being started.
    fn shares(&self) -> usize {
        self.streams.len()
            + usize::from(self.job.as_ref().is_some_and(|job| job.session.is_some()))
            + self
                .queued
                .iter()
                .filter(|call| call.member == "Start")
                .count()
    }

    /// Queues a call that asks the user; starts it if nothing else is.
    fn enqueue(&mut self, call: &Message) -> io::Result<()> {
        if call.member == "Start" {
            let session = arg(call, 1);
            if session.is_empty()
                || self.streams.contains_key(&session)
                || self.shares() >= MAX_STREAMS
            {
                reply(&mut self.bus, call, OTHER, empty());
                return Ok(());
            }
        }
        if self.queued.len() >= MAX_QUEUED {
            reply(&mut self.bus, call, OTHER, empty());
            return Ok(());
        }
        self.queued.push_back(call.clone());
        self.start_next();
        Ok(())
    }

    /// Starts the next queued call's prompt, if none is open.
    fn start_next(&mut self) {
        while self.job.is_none()
            && let Some(call) = self.queued.pop_front()
        {
            if let Err(error) = self.start(call.clone()) {
                eprintln!("crystal-capture: cannot start the prompt: {error}");
                reply(&mut self.bus, &call, OTHER, empty());
            }
        }
    }

    fn start(&mut self, call: Message) -> io::Result<()> {
        let app = arg(&call, if call.member == "Start" { 2 } else { 1 });
        let session = (call.member == "Start").then(|| arg(&call, 1));
        let work: Box<dyn FnOnce() -> io::Result<Done> + Send> = match call.member.as_str() {
            "Screenshot" => {
                let interactive = call
                    .args
                    .get(3)
                    .and_then(|o| o.get("interactive"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                Box::new(move || screenshot(app, interactive))
            }
            "PickColor" => Box::new(move || pick_colour(app)),
            _ => {
                self.serial = self.serial.wrapping_add(1);
                let name = format!("crystal-capture-{}-{}", std::process::id(), self.serial);
                Box::new(move || screencast(app, name))
            }
        };
        let waker = Arc::new(Waker::new()?);
        let (tx, done) = mpsc::channel();
        let worker_waker = Arc::clone(&waker);
        let thread = std::thread::Builder::new()
            .name("capture-prompt".into())
            .spawn(move || {
                let _ = tx.send(work());
                worker_waker.wake();
            })?;
        self.job = Some(Job {
            call,
            session,
            closed: false,
            done,
            waker,
            thread: Some(thread),
        });
        Ok(())
    }

    /// Replies to the finished job's call and starts the next one.
    fn finish_job(&mut self) {
        let Some(mut job) = self.job.take() else {
            return;
        };
        let result = job
            .done
            .try_recv()
            .unwrap_or_else(|_| Err(io::Error::other("the prompt thread ended")));
        if let Some(thread) = job.thread.take() {
            let _ = thread.join();
        }
        let done = match result {
            Ok(done) => done,
            Err(error) => {
                let what = match job.call.member.as_str() {
                    "Screenshot" => "screenshot",
                    "PickColor" => "pick colour",
                    _ => "screen share",
                };
                eprintln!("crystal-capture: {what}: {error}");
                Done::answer(OTHER)
            }
        };
        match (done.stream, job.session) {
            // The frontend closed the session while the prompt was open.
            (Some(stream), Some(_)) if job.closed => {
                stream.terminate();
                reply(&mut self.bus, &job.call, CANCELLED, empty());
            }
            (Some(stream), Some(session)) => {
                self.streams.insert(session, stream);
                reply(&mut self.bus, &job.call, done.code, done.results);
            }
            _ => reply(&mut self.bus, &job.call, done.code, done.results),
        }
        self.start_next();
    }

    fn handle(&mut self, call: &Message) -> io::Result<()> {
        if call.interface == REQUEST && call.member == "Close" {
            return self.bus.reply(call, &[]);
        }
        if call.interface == SESSION && call.member == "Close" {
            // Only the frontend may end a share or announce its end.
            if !self.sender_is_frontend(call) {
                return self.refuse(call);
            }
            self.close_session(&call.path);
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
        match (call.interface.as_str(), call.member.as_str()) {
            (SCREENSHOT, "Screenshot" | "PickColor") | (SCREENCAST, "Start") => self.enqueue(call),
            (SCREENCAST, "CreateSession" | "SelectSources") => {
                self.bus.reply(call, &[Value::U32(OK), empty()])
            }
            _ => self.bus.reply_error(
                call,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "Unknown method",
            ),
        }
    }

    /// Waits for calls, a finished prompt, and shares that end by
    /// themselves. Returns `false` once idle for [`IDLE_EXIT`] with no
    /// share or prompt running.
    fn turn(&mut self) -> io::Result<bool> {
        let busy = !self.streams.is_empty() || self.job.is_some();
        let idle = (!busy).then_some(IDLE_EXIT);
        let (calls, job_done, ended): (bool, bool, Vec<String>) = {
            let mut fds = Vec::with_capacity(2 + self.streams.len());
            fds.push(PollFd::readable(self.bus.as_fd()));
            if let Some(job) = &self.job {
                fds.push(PollFd::readable(job.waker.as_fd()));
            }
            let first_stream = fds.len();
            fds.extend(
                self.streams
                    .values()
                    .map(|stream| PollFd::readable(stream.ended.as_fd())),
            );
            if crystal_sys::poll::wait(&mut fds, idle)? == 0 {
                return Ok(busy);
            }
            let ended = self
                .streams
                .keys()
                .zip(&fds[first_stream..])
                .filter(|(_, fd)| fd.is_ready())
                .map(|(session, _)| session.clone())
                .collect();
            (
                fds[0].is_ready(),
                first_stream == 2 && fds[1].is_ready(),
                ended,
            )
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
        if job_done {
            self.finish_job();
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
        job: None,
        queued: VecDeque::new(),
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
