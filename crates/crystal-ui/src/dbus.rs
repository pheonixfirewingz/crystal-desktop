//! Minimal D-Bus session-bus wire support used by Crystal's shell services.
use crystal_sys::fd::AsFd;
use crystal_sys::net::UnixStream;
use std::collections::{HashMap, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const METHOD_CALL: u8 = 1;
const METHOD_RETURN: u8 = 2;
const ERROR: u8 = 3;
const SIGNAL: u8 = 4;
const FIELD_PATH: u8 = 1;
const FIELD_INTERFACE: u8 = 2;
const FIELD_MEMBER: u8 = 3;
const FIELD_ERROR_NAME: u8 = 4;
const FIELD_REPLY_SERIAL: u8 = 5;
const FIELD_DESTINATION: u8 = 6;
const FIELD_SENDER: u8 = 7;
const FIELD_SIGNATURE: u8 = 8;

#[derive(Clone, Debug)]
pub enum NotificationEvent {
    Show(Box<IncomingNotification>),
    Close { id: u32 },
}

/// Most actions kept per notification (`default` and `inline-reply` count).
pub const MAX_ACTIONS: usize = 6;
/// Largest side of a notification image kept, in pixels (two per point).
pub const IMAGE_PIXELS: u32 = 128;
/// Longest action label, reply placeholder, and hint string kept.
const MAX_HINT: usize = 128;
/// Senders remembered for addressing `ActionInvoked` and friends.
const MAX_SENDERS: usize = 256;
/// Replies waiting for the service thread; more are dropped.
const MAX_OUTBOX: usize = 64;
/// Largest message body kept. A bigger one is read past and refused.
const MAX_BODY: usize = 16 * 1024 * 1024;
/// Largest header kept, as [`MAX_BODY`].
const MAX_FIELDS: usize = 64 * 1024;
/// The specification's limit on a whole message. The bus passes on no
/// larger one, so past it the stream cannot be trusted.
const MAX_WIRE_MESSAGE: u64 = 128 * 1024 * 1024;
/// Largest `image-path` file read (PNG only).
const MAX_IMAGE_FILE: u64 = 8 * 1024 * 1024;

/// How urgent a notification says it is (`urgency` hint).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Urgency {
    Low,
    #[default]
    Normal,
    Critical,
}

/// One `Notify` call, with its actions and the hints Crystal shows.
#[derive(Clone, Debug, Default)]
pub struct IncomingNotification {
    pub id: u32,
    /// The sender's `app_name` argument (may be empty).
    pub app: String,
    /// The `desktop-entry` hint (an app id), if given.
    pub desktop_entry: String,
    pub summary: String,
    pub body: String,
    /// The `value` hint: 0–100.
    pub progress: Option<u8>,
    /// `(key, label)` pairs, at most [`MAX_ACTIONS`]. `default` is the
    /// click on the card; `inline-reply` asks for a reply field.
    pub actions: Vec<(String, String)>,
    pub urgency: Urgency,
    /// `image-data` or a PNG `image-path`, shrunk to [`IMAGE_PIXELS`].
    pub image: Option<Arc<crate::widgets::Thumbnail>>,
    /// `x-kde-reply-placeholder-text`.
    pub reply_placeholder: String,
    /// Stays after an action is invoked (`resident` hint).
    pub resident: bool,
    /// Is not kept once its banner leaves (`transient` hint).
    pub transient: bool,
}

impl IncomingNotification {
    #[cfg(test)]
    pub fn has_action(&self, key: &str) -> bool {
        self.actions.iter().any(|(k, _)| k == key)
    }
}

/// What the shell tells a notification's sender. Reasons follow the
/// specification: 1 expired, 2 dismissed by the user, 3 closed by a call,
/// 4 other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationReply {
    Action { id: u32, key: String },
    Replied { id: u32, text: String },
    Closed { id: u32, reason: u32 },
}

/// Replies from the shell to the notification service thread, which sleeps
/// on its waker beside the bus.
pub struct NotificationOutbox {
    queue: Mutex<VecDeque<NotificationReply>>,
    /// The id of the next new notification. Kept here so a restarted
    /// service does not reuse the ids of notifications still shown.
    next_id: Mutex<u32>,
    waker: crystal_sys::poll::Waker,
}

impl std::fmt::Debug for NotificationOutbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NotificationOutbox").finish_non_exhaustive()
    }
}

impl NotificationOutbox {
    pub fn new() -> io::Result<Self> {
        Ok(Self {
            queue: Mutex::new(VecDeque::new()),
            next_id: Mutex::new(1),
            waker: crystal_sys::poll::Waker::new()?,
        })
    }

    pub fn send(&self, reply: NotificationReply) {
        let mut queue = self
            .queue
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if queue.len() < MAX_OUTBOX {
            queue.push_back(reply);
        }
        drop(queue);
        self.waker.wake();
    }

    fn allocate_id(&self) -> u32 {
        let mut next = self
            .next_id
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let id = *next;
        *next = next.wrapping_add(1).max(1);
        id
    }

    /// Takes the queued replies (the service thread does this).
    pub fn take(&self) -> Vec<NotificationReply> {
        let _ = self.waker.drain();
        self.queue
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .drain(..)
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum FieldValue {
    Text(String),
    Uint(u32),
}

#[derive(Debug)]
struct WireMessage {
    kind: u8,
    serial: u32,
    fields: HashMap<u8, FieldValue>,
    body: Vec<u8>,
    /// The message was over a limit: `body` is empty, and so are `fields`
    /// if the header was the part that was too large.
    oversized: bool,
}

impl WireMessage {
    fn text(&self, field: u8) -> Option<&str> {
        match self.fields.get(&field) {
            Some(FieldValue::Text(value)) => Some(value),
            _ => None,
        }
    }
    fn uint(&self, field: u8) -> Option<u32> {
        match self.fields.get(&field) {
            Some(FieldValue::Uint(value)) => Some(*value),
            _ => None,
        }
    }
}

/// Most app names one [`NotificationFilter`] holds.
pub const MAX_BLOCKED_APPS: usize = 256;

/// App names whose notifications the service drops on its own thread, so a
/// muted app never wakes the receiver. Names compare case-insensitively
/// with the `app_name` of `Notify`.
#[derive(Debug, Default)]
pub struct NotificationFilter {
    blocked: Mutex<Vec<String>>,
}

impl NotificationFilter {
    /// Replaces the blocked names (at most [`MAX_BLOCKED_APPS`]).
    pub fn set_blocked(&self, names: impl IntoIterator<Item = String>) {
        let names = names
            .into_iter()
            .map(|name| name.to_lowercase())
            .filter(|name| !name.is_empty())
            .take(MAX_BLOCKED_APPS)
            .collect();
        *self
            .blocked
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = names;
    }

    pub fn allows(&self, app: &str) -> bool {
        let blocked = self
            .blocked
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        blocked.is_empty() || !blocked.iter().any(|name| name.eq_ignore_ascii_case(app))
    }
}

/// Serves `org.freedesktop.Notifications` on a thread. Events go to
/// `sender`; `waker` is woken once per burst (when no further message is
/// already waiting on the bus) and when the thread exits, so the receiving
/// event loop sleeps on it and a burst of `Notify` calls wakes it once.
/// Notifications from apps `filter` blocks are answered but never sent.
/// Replies queued on `outbox` become `ActionInvoked`,
/// `NotificationReplied`, and `NotificationClosed` signals addressed to the
/// notification's sender.
pub fn spawn_notification_service(
    sender: Sender<NotificationEvent>,
    waker: Arc<crystal_sys::poll::Waker>,
    filter: Arc<NotificationFilter>,
    outbox: Arc<NotificationOutbox>,
) -> std::thread::JoinHandle<io::Result<()>> {
    std::thread::spawn(move || {
        let result = serve_notifications(&sender, &waker, &filter, &outbox);
        waker.wake();
        result
    })
}

/// Who sent each notification, oldest first, so signals reach only it.
#[derive(Default)]
struct Senders(VecDeque<(u32, String)>);

impl Senders {
    fn remember(&mut self, id: u32, sender: &str) {
        self.0.retain(|(other, _)| *other != id);
        if self.0.len() == MAX_SENDERS {
            self.0.pop_front();
        }
        self.0.push_back((id, sender.to_owned()));
    }

    fn get(&self, id: u32) -> Option<&str> {
        self.0
            .iter()
            .find(|(other, _)| *other == id)
            .map(|(_, sender)| sender.as_str())
    }

    fn forget(&mut self, id: u32) {
        self.0.retain(|(other, _)| *other != id);
    }
}

fn send_reply(
    stream: &UnixStream,
    serial: &mut u32,
    senders: &mut Senders,
    reply: NotificationReply,
) -> io::Result<()> {
    let id = match &reply {
        NotificationReply::Action { id, .. }
        | NotificationReply::Replied { id, .. }
        | NotificationReply::Closed { id, .. } => *id,
    };
    let destination = senders.get(id).map(str::to_owned);
    let (member, signature, body) = match reply {
        NotificationReply::Action { id, key } => {
            let mut body = u32_body(id);
            put_string(&mut body, &key);
            ("ActionInvoked", "us", body)
        }
        NotificationReply::Replied { id, text } => {
            let mut body = u32_body(id);
            put_string(&mut body, &text);
            ("NotificationReplied", "us", body)
        }
        NotificationReply::Closed { id, reason } => {
            senders.forget(id);
            let mut body = u32_body(id);
            put_u32(&mut body, 4, reason);
            ("NotificationClosed", "uu", body)
        }
    };
    send_signal(
        stream,
        serial,
        destination.as_deref(),
        member,
        signature,
        &body,
    )
}

/// Whether more bytes already wait on `stream` (a zero-timeout poll).
fn more_waiting(stream: &UnixStream) -> io::Result<bool> {
    let mut fds = [crystal_sys::poll::PollFd::readable(stream.as_fd())];
    Ok(crystal_sys::poll::wait(&mut fds, Some(Duration::ZERO))? > 0)
}

fn serve_notifications(
    sender: &Sender<NotificationEvent>,
    waker: &crystal_sys::poll::Waker,
    filter: &NotificationFilter,
    outbox: &NotificationOutbox,
) -> io::Result<()> {
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS")
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "session bus address is unset"))?;
    let path = session_bus_path(&address)?;
    let stream = UnixStream::connect(path)?;
    authenticate(&stream)?;
    let mut reader = BufReader::with_capacity(16 * 1024, &stream);
    let stream = &stream;
    let mut serial = 1;
    call_and_wait(
        stream,
        &mut reader,
        &mut serial,
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "Hello",
        "org.freedesktop.DBus",
        "",
        &[],
    )?;
    let mut request_body = Vec::new();
    put_string(&mut request_body, "org.freedesktop.Notifications");
    put_u32(&mut request_body, 4, 0);
    let reply = call_and_wait(
        stream,
        &mut reader,
        &mut serial,
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "RequestName",
        "org.freedesktop.DBus",
        "su",
        &request_body,
    )?;
    let mut reply_body = BodyReader::new(&reply.body);
    if reply_body.uint()? != 1 {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "org.freedesktop.Notifications already has an owner",
        ));
    }

    serve_calls(
        stream,
        &mut reader,
        &mut serial,
        sender,
        waker,
        filter,
        outbox,
    )
}

/// Answers calls and sends the shell's replies until the bus goes away.
fn serve_calls(
    stream: &UnixStream,
    reader: &mut BufReader<&UnixStream>,
    serial: &mut u32,
    sender: &Sender<NotificationEvent>,
    waker: &crystal_sys::poll::Waker,
    filter: &NotificationFilter,
    outbox: &NotificationOutbox,
) -> io::Result<()> {
    let mut unwoken = false;
    let mut senders = Senders::default();
    loop {
        if reader.buffer().is_empty() {
            if unwoken && !more_waiting(stream)? {
                waker.wake();
                unwoken = false;
            }
            let mut fds = [
                crystal_sys::poll::PollFd::readable(stream.as_fd()),
                crystal_sys::poll::PollFd::readable(outbox.waker.as_fd()),
            ];
            crystal_sys::poll::wait(&mut fds, None)?;
            if fds[1].is_ready() {
                for reply in outbox.take() {
                    send_reply(stream, serial, &mut senders, reply)?;
                }
            }
            if !fds[0].is_ready() {
                continue;
            }
        }
        let message = read_message(reader)?;
        if message.oversized {
            // Without its header there is nobody to answer.
            if message.kind == METHOD_CALL
                && let Some(destination) = message.text(FIELD_SENDER)
            {
                send_error(
                    stream,
                    serial,
                    &message,
                    destination,
                    "org.freedesktop.DBus.Error.LimitsExceeded",
                    "The message is too large",
                )?;
            }
            continue;
        }
        if message.kind != METHOD_CALL
            || message.text(FIELD_PATH) != Some("/org/freedesktop/Notifications")
        {
            continue;
        }
        unwoken |= handle_notification_call(
            stream,
            serial,
            &message,
            sender,
            filter,
            outbox,
            &mut senders,
        )?;
    }
}

/// Answers one call on `/org/freedesktop/Notifications`, returning whether
/// it queued an event for the shell. Malformed arguments from a client get
/// an `InvalidArgs` error; only bus failures end the service.
fn handle_notification_call(
    stream: &UnixStream,
    serial: &mut u32,
    message: &WireMessage,
    sender: &Sender<NotificationEvent>,
    filter: &NotificationFilter,
    outbox: &NotificationOutbox,
    senders: &mut Senders,
) -> io::Result<bool> {
    let destination = message.text(FIELD_SENDER).unwrap_or("");
    let invalid = |stream, serial: &mut u32, what: &str| {
        send_error(
            stream,
            serial,
            message,
            destination,
            "org.freedesktop.DBus.Error.InvalidArgs",
            what,
        )
    };
    match message.text(FIELD_MEMBER).unwrap_or("") {
        "Notify" => {
            let Some(mut notification) = parse_notify(&message.body) else {
                invalid(stream, serial, "Malformed Notify arguments")?;
                return Ok(false);
            };
            notification.id = if notification.id == 0 {
                outbox.allocate_id()
            } else {
                notification.id
            };
            let id = notification.id;
            let mut queued = false;
            if filter.allows(&notification.app)
                && (notification.desktop_entry.is_empty()
                    || filter.allows(&notification.desktop_entry))
            {
                senders.remember(id, destination);
                let _ = sender.send(NotificationEvent::Show(Box::new(notification)));
                queued = true;
            }
            send_return(stream, serial, message, destination, "u", &u32_body(id))?;
            Ok(queued)
        }
        "CloseNotification" => {
            let Ok(id) = BodyReader::new(&message.body).uint() else {
                invalid(stream, serial, "Malformed CloseNotification arguments")?;
                return Ok(false);
            };
            let _ = sender.send(NotificationEvent::Close { id });
            send_return(stream, serial, message, destination, "", &[])?;
            let to = senders.get(id).map(str::to_owned);
            senders.forget(id);
            let mut body = u32_body(id);
            put_u32(&mut body, 4, 3);
            send_signal(
                stream,
                serial,
                to.as_deref(),
                "NotificationClosed",
                "uu",
                &body,
            )?;
            Ok(true)
        }
        "GetCapabilities" => {
            let body = string_array_body(&["actions", "body", "inline-reply", "persistence"]);
            send_return(stream, serial, message, destination, "as", &body)?;
            Ok(false)
        }
        "GetServerInformation" => {
            let mut body = Vec::new();
            for value in [
                "Crystal",
                "Crystal Desktop",
                env!("CARGO_PKG_VERSION"),
                "1.2",
            ] {
                put_string(&mut body, value);
            }
            send_return(stream, serial, message, destination, "ssss", &body)?;
            Ok(false)
        }
        _ => {
            send_error(
                stream,
                serial,
                message,
                destination,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "Unknown notification method",
            )?;
            Ok(false)
        }
    }
}

fn bounded(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => text[..end].to_owned(),
        None => text.to_owned(),
    }
}

/// Decodes `Notify(susssasa{sv}i)`; `id` holds `replaces_id`. `None` when
/// the arguments are malformed. Hints are walked in place: only the ones
/// Crystal shows are decoded, and image bytes are read straight from the
/// body, never as one value per byte.
fn parse_notify(body: &[u8]) -> Option<IncomingNotification> {
    let mut reader = BodyReader::new(body);
    let app = reader.string().ok()?.to_owned();
    let replaces = reader.uint().ok()?;
    let _icon = reader.string().ok()?;
    let summary = reader.string().ok()?.to_owned();
    let text = reader.string().ok()?.to_owned();
    if reader.offset == body.len() {
        // Some minimal clients send no actions, hints, or timeout.
        return Some(IncomingNotification {
            id: replaces,
            app,
            summary,
            body: text,
            ..IncomingNotification::default()
        });
    }
    let actions_end = array_end(&mut reader, 4)?;
    let mut actions = Vec::new();
    while reader.offset < actions_end {
        let key = reader.string().ok()?;
        let label = reader.string().ok()?;
        if !key.is_empty() && actions.len() < MAX_ACTIONS {
            actions.push((bounded(key, MAX_HINT), bounded(label, MAX_HINT)));
        }
    }
    let mut notification = IncomingNotification {
        id: replaces,
        app,
        summary,
        body: text,
        actions,
        ..IncomingNotification::default()
    };
    let hints_end = array_end(&mut reader, 8)?;
    while reader.offset < hints_end {
        reader.offset = align_offset(reader.offset, 8);
        let key = reader.string().ok()?;
        let length = usize::from(*body.get(reader.offset)?);
        let signature = read_text(body, reader.offset + 1, length).ok()?;
        let at = reader.offset + length + 2;
        reader.offset = value::skip_at(signature, body, at).ok()?;
        let decoded = || {
            value::decode_at(signature, body, at)
                .ok()
                .and_then(|mut values| values.pop())
        };
        let text = || {
            decoded()
                .and_then(|v| v.as_str().map(|t| bounded(t, MAX_HINT)))
                .unwrap_or_default()
        };
        match key {
            "urgency" => {
                notification.urgency = match decoded().and_then(|v| v.as_u8()) {
                    Some(0) => Urgency::Low,
                    Some(2) => Urgency::Critical,
                    _ => Urgency::Normal,
                }
            }
            "value" => {
                notification.progress = decoded().and_then(|value| match value {
                    Value::I32(v) => Some(v.clamp(0, 100) as u8),
                    other => other.as_u32().map(|v| v.min(100) as u8),
                })
            }
            "desktop-entry" => notification.desktop_entry = text(),
            "x-kde-reply-placeholder-text" => notification.reply_placeholder = text(),
            "resident" => notification.resident = decoded().and_then(|v| v.as_bool()) == Some(true),
            "transient" => {
                notification.transient = decoded().and_then(|v| v.as_bool()) == Some(true)
            }
            "image-data" | "image_data" | "icon_data"
                if signature == "(iiibiiay)" && notification.image.is_none() =>
            {
                notification.image = image_from_data(body, at);
            }
            "image-path" | "image_path" if signature == "s" && notification.image.is_none() => {
                notification.image = image_from_path(&text());
            }
            _ => {}
        }
    }
    if reader.offset != hints_end {
        return None;
    }
    Some(notification)
}

/// Reads an array's length at the reader and returns where it ends, with
/// the reader at its first element.
fn array_end(reader: &mut BodyReader<'_>, alignment: usize) -> Option<usize> {
    let length = reader.uint().ok()? as usize;
    reader.offset = align_offset(reader.offset, alignment);
    let end = reader.offset.checked_add(length)?;
    (end <= reader.bytes.len()).then_some(end)
}

/// `image-data` (`iiibiiay`: width, height, rowstride, alpha, bits per
/// sample, channels, bytes) at `at`, as a premultiplied thumbnail.
fn image_from_data(body: &[u8], at: usize) -> Option<Arc<crate::widgets::Thumbnail>> {
    let start = align_offset(at, 8);
    let int = |index: usize| {
        read_u32(body, start + index * 4)
            .ok()
            .and_then(|v| usize::try_from(v as i32).ok())
    };
    let (width, height, stride) = (int(0)?, int(1)?, int(2)?);
    let alpha = read_u32(body, start + 12).ok()? != 0;
    let (bits, channels) = (int(4)?, int(5)?);
    let length = read_u32(body, start + 24).ok()? as usize;
    let bytes = body.get(start + 28..start.checked_add(28 + length)?)?;
    if bits != 8
        || channels != if alpha { 4 } else { 3 }
        || width == 0
        || height == 0
        || width > 4096
        || height > 4096
        || stride < width * channels
        || bytes.len() < stride * (height - 1) + width * channels
    {
        return None;
    }
    let mut pixels = Vec::with_capacity(width * height);
    for row in 0..height {
        let line = &bytes[row * stride..row * stride + width * channels];
        for px in line.chunks_exact(channels) {
            let a = if alpha { px[3] } else { 255 };
            let mul = |c: u8| (u32::from(c) * u32::from(a) + 127) / 255;
            pixels.push(u32::from(a) << 24 | mul(px[0]) << 16 | mul(px[1]) << 8 | mul(px[2]));
        }
    }
    let image = crystal_renderer::ArgbImage {
        width: width as u32,
        height: height as u32,
        pixels,
    };
    Some(Arc::new(crate::widgets::Thumbnail::from_image(
        &image,
        IMAGE_PIXELS,
        IMAGE_PIXELS,
    )))
}

/// An `image-path` that names a PNG file of bounded size.
fn image_from_path(path: &str) -> Option<Arc<crate::widgets::Thumbnail>> {
    let path = path.strip_prefix("file://").unwrap_or(path);
    let path = std::path::Path::new(path);
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
        || std::fs::metadata(path)
            .map(|meta| !meta.is_file() || meta.len() > MAX_IMAGE_FILE)
            .unwrap_or(true)
    {
        return None;
    }
    crate::widgets::Thumbnail::load_png(path, IMAGE_PIXELS, IMAGE_PIXELS).ok()
}

#[allow(clippy::too_many_arguments)]
fn call_and_wait(
    stream: &UnixStream,
    reader: &mut impl BufRead,
    serial: &mut u32,
    path: &str,
    interface: &str,
    member: &str,
    destination: &str,
    signature: &str,
    body: &[u8],
) -> io::Result<WireMessage> {
    let call_serial = *serial;
    let mut writer = stream;
    writer.write_all(&method(
        call_serial,
        path,
        interface,
        member,
        destination,
        signature,
        body,
    ))?;
    *serial = serial.wrapping_add(1).max(1);
    loop {
        let reply = read_message(reader)?;
        if reply.uint(FIELD_REPLY_SERIAL) == Some(call_serial) {
            if reply.kind == ERROR {
                return Err(io::Error::other(
                    reply.text(FIELD_ERROR_NAME).unwrap_or("D-Bus method error"),
                ));
            }
            if reply.oversized {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "large D-Bus reply",
                ));
            }
            return Ok(reply);
        }
    }
}

fn send_return(
    stream: &UnixStream,
    serial: &mut u32,
    request: &WireMessage,
    destination: &str,
    signature: &str,
    body: &[u8],
) -> io::Result<()> {
    let fields = vec![
        (FIELD_REPLY_SERIAL, 'u', FieldValue::Uint(request.serial)),
        (FIELD_DESTINATION, 's', FieldValue::Text(destination.into())),
        (FIELD_SIGNATURE, 'g', FieldValue::Text(signature.into())),
    ];
    let mut writer = stream;
    writer.write_all(&encode_message(METHOD_RETURN, *serial, &fields, body))?;
    *serial = serial.wrapping_add(1).max(1);
    Ok(())
}

fn send_error(
    stream: &UnixStream,
    serial: &mut u32,
    request: &WireMessage,
    destination: &str,
    name: &str,
    description: &str,
) -> io::Result<()> {
    let fields = vec![
        (FIELD_ERROR_NAME, 's', FieldValue::Text(name.into())),
        (FIELD_REPLY_SERIAL, 'u', FieldValue::Uint(request.serial)),
        (FIELD_DESTINATION, 's', FieldValue::Text(destination.into())),
        (FIELD_SIGNATURE, 'g', FieldValue::Text("s".into())),
    ];
    let mut body = Vec::new();
    put_string(&mut body, description);
    let mut writer = stream;
    writer.write_all(&encode_message(ERROR, *serial, &fields, &body))?;
    *serial = serial.wrapping_add(1).max(1);
    Ok(())
}

/// Emits a `org.freedesktop.Notifications` signal, to `destination` only
/// when given (so other clients are not woken).
fn send_signal(
    stream: &UnixStream,
    serial: &mut u32,
    destination: Option<&str>,
    member: &str,
    signature: &str,
    body: &[u8],
) -> io::Result<()> {
    let mut fields = vec![
        (
            FIELD_PATH,
            'o',
            FieldValue::Text("/org/freedesktop/Notifications".into()),
        ),
        (
            FIELD_INTERFACE,
            's',
            FieldValue::Text("org.freedesktop.Notifications".into()),
        ),
        (FIELD_MEMBER, 's', FieldValue::Text(member.into())),
        (FIELD_SIGNATURE, 'g', FieldValue::Text(signature.into())),
    ];
    if let Some(destination) = destination.filter(|d| !d.is_empty()) {
        fields.push((FIELD_DESTINATION, 's', FieldValue::Text(destination.into())));
    }
    let mut writer = stream;
    writer.write_all(&encode_message(SIGNAL, *serial, &fields, body))?;
    *serial = serial.wrapping_add(1).max(1);
    Ok(())
}

fn authenticate(stream: &UnixStream) -> io::Result<()> {
    authenticate_with_fds(stream, false).map(|_| ())
}

fn authenticate_with_fds(stream: &UnixStream, negotiate_fd: bool) -> io::Result<bool> {
    let mut stream = stream;
    let uid = crystal_sys::process::user_id().to_string();
    let encoded = uid
        .bytes()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    stream.write_all(format!("\0AUTH EXTERNAL {encoded}\r\n").as_bytes())?;
    let response = read_auth_line(&mut stream)?;
    if !response.starts_with("OK ") {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("D-Bus authentication failed: {response}"),
        ));
    }
    let unix_fds = if negotiate_fd {
        stream.write_all(b"NEGOTIATE_UNIX_FD\r\n")?;
        read_auth_line(&mut stream)?.starts_with("AGREE_UNIX_FD")
    } else {
        false
    };
    stream.write_all(b"BEGIN\r\n")?;
    Ok(unix_fds)
}

fn read_auth_line(stream: &mut impl Read) -> io::Result<String> {
    let mut bytes = Vec::new();
    loop {
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        bytes.push(byte[0]);
        if bytes.ends_with(b"\r\n") {
            bytes.truncate(bytes.len() - 2);
            return String::from_utf8(bytes)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-ASCII auth reply"));
        }
        if bytes.len() > 4096 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "long auth reply",
            ));
        }
    }
}

fn session_bus_path(address: &str) -> io::Result<String> {
    let path = address
        .split(';')
        .find_map(|entry| entry.strip_prefix("unix:path="))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unsupported bus address"))?;
    percent_decode(path.split(',').next().unwrap_or(path))
}

fn percent_decode(value: &str) -> io::Result<String> {
    let bytes = value.as_bytes();
    let mut result = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let encoded = bytes
                .get(index + 1..index + 3)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "bad percent escape"))?;
            let text = std::str::from_utf8(encoded)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad percent escape"))?;
            result.push(
                u8::from_str_radix(text, 16).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "bad percent escape")
                })?,
            );
            index += 3;
        } else {
            result.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(result)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "non-UTF-8 bus path"))
}

fn encode_message(
    kind: u8,
    serial: u32,
    fields: &[(u8, char, FieldValue)],
    body: &[u8],
) -> Vec<u8> {
    let mut encoded_fields = Vec::new();
    for (code, signature, value) in fields {
        align(&mut encoded_fields, 8);
        encoded_fields.push(*code);
        encoded_fields.extend([1, *signature as u8, 0]);
        match value {
            FieldValue::Text(text) if *signature == 'g' => put_signature(&mut encoded_fields, text),
            FieldValue::Text(text) => put_string(&mut encoded_fields, text),
            FieldValue::Uint(value) => put_u32(&mut encoded_fields, 4, *value),
        }
    }
    let mut message = vec![b'l', kind, 0, 1];
    message.extend((body.len() as u32).to_le_bytes());
    message.extend(serial.to_le_bytes());
    message.extend((encoded_fields.len() as u32).to_le_bytes());
    message.extend(encoded_fields);
    align(&mut message, 8);
    message.extend(body);
    message
}

fn read_message(stream: &mut impl Read) -> io::Result<WireMessage> {
    let mut fixed = [0u8; 16];
    stream.read_exact(&mut fixed)?;
    if fixed[0] != b'l' || fixed[3] != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported D-Bus header",
        ));
    }
    let body_len = u32::from_le_bytes([fixed[4], fixed[5], fixed[6], fixed[7]]) as usize;
    let serial = u32::from_le_bytes([fixed[8], fixed[9], fixed[10], fixed[11]]);
    let fields_len = u32::from_le_bytes([fixed[12], fixed[13], fixed[14], fixed[15]]) as usize;
    let padded_fields = (fields_len + 7) & !7;
    let length = (padded_fields as u64).saturating_add(body_len as u64);
    if length > MAX_WIRE_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "large D-Bus message",
        ));
    }
    let mut message = WireMessage {
        kind: fixed[1],
        serial,
        fields: HashMap::new(),
        body: Vec::new(),
        oversized: true,
    };
    if fields_len > MAX_FIELDS {
        skip(stream, length)?;
        return Ok(message);
    }
    let mut fields = vec![0; padded_fields];
    stream.read_exact(&mut fields)?;
    message.fields = decode_fields(&fields[..fields_len])?;
    if body_len > MAX_BODY {
        skip(stream, body_len as u64)?;
        return Ok(message);
    }
    message.body = vec![0; body_len];
    stream.read_exact(&mut message.body)?;
    message.oversized = false;
    Ok(message)
}

/// Reads past `length` bytes without keeping them.
fn skip(stream: &mut impl Read, length: u64) -> io::Result<()> {
    if io::copy(&mut stream.take(length), &mut io::sink())? == length {
        Ok(())
    } else {
        Err(short())
    }
}

fn decode_fields(bytes: &[u8]) -> io::Result<HashMap<u8, FieldValue>> {
    let mut fields = HashMap::new();
    let mut offset = 0;
    while offset < bytes.len() {
        offset = align_offset(offset, 8);
        if offset >= bytes.len() {
            break;
        }
        let code = bytes[offset];
        offset += 1;
        let signature_len = *bytes.get(offset).ok_or_else(short)? as usize;
        offset += 1;
        let signature = *bytes.get(offset).ok_or_else(short)? as char;
        offset += signature_len + 1;
        let value = if signature == 'u' {
            offset = align_offset(offset, 4);
            let value = read_u32(bytes, offset)?;
            offset += 4;
            FieldValue::Uint(value)
        } else if signature == 'g' {
            let length = *bytes.get(offset).ok_or_else(short)? as usize;
            offset += 1;
            let value = read_text(bytes, offset, length)?.to_owned();
            offset += length + 1;
            FieldValue::Text(value)
        } else {
            offset = align_offset(offset, 4);
            let length = read_u32(bytes, offset)? as usize;
            offset += 4;
            let value = read_text(bytes, offset, length)?.to_owned();
            offset += length + 1;
            FieldValue::Text(value)
        };
        fields.insert(code, value);
    }
    Ok(fields)
}

struct BodyReader<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl<'a> BodyReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }
    fn uint(&mut self) -> io::Result<u32> {
        self.offset = align_offset(self.offset, 4);
        let value = read_u32(self.bytes, self.offset)?;
        self.offset += 4;
        Ok(value)
    }
    fn string(&mut self) -> io::Result<&'a str> {
        self.offset = align_offset(self.offset, 4);
        let length = read_u32(self.bytes, self.offset)? as usize;
        self.offset += 4;
        let value = read_text(self.bytes, self.offset, length)?;
        self.offset += length + 1;
        Ok(value)
    }
}

fn string_array_body(values: &[&str]) -> Vec<u8> {
    let mut array = Vec::new();
    for value in values {
        put_string(&mut array, value);
    }
    let mut body = Vec::new();
    put_u32(&mut body, 4, array.len() as u32);
    body.extend(array);
    body
}
fn u32_body(value: u32) -> Vec<u8> {
    value.to_le_bytes().to_vec()
}
fn put_string(bytes: &mut Vec<u8>, value: &str) {
    align(bytes, 4);
    bytes.extend((value.len() as u32).to_le_bytes());
    bytes.extend(value.as_bytes());
    bytes.push(0);
}
fn put_signature(bytes: &mut Vec<u8>, value: &str) {
    bytes.push(value.len() as u8);
    bytes.extend(value.as_bytes());
    bytes.push(0);
}
fn put_u32(bytes: &mut Vec<u8>, alignment: usize, value: u32) {
    align(bytes, alignment);
    bytes.extend(value.to_le_bytes());
}
fn align(bytes: &mut Vec<u8>, alignment: usize) {
    bytes.resize(align_offset(bytes.len(), alignment), 0);
}
fn align_offset(offset: usize, alignment: usize) -> usize {
    (offset + alignment - 1) & !(alignment - 1)
}
fn read_u32(bytes: &[u8], offset: usize) -> io::Result<u32> {
    let chunk = bytes
        .get(offset..)
        .and_then(<[u8]>::first_chunk::<4>)
        .ok_or_else(short)?;
    Ok(u32::from_le_bytes(*chunk))
}
fn read_text(bytes: &[u8], offset: usize, length: usize) -> io::Result<&str> {
    let value = bytes.get(offset..offset + length).ok_or_else(short)?;
    std::str::from_utf8(value)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 D-Bus string"))
}
fn short() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "short D-Bus message")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_notify_gets_an_error_and_the_service_keeps_running() {
        let (service, client) = UnixStream::pair().unwrap();
        let (sender, events) = std::sync::mpsc::channel();
        let filter = NotificationFilter::default();
        let outbox = NotificationOutbox::new().unwrap();
        let mut serial = 1;
        let call = |member: &str, body: Vec<u8>| WireMessage {
            kind: METHOD_CALL,
            serial: 7,
            fields: HashMap::from([
                (FIELD_MEMBER, FieldValue::Text(member.into())),
                (FIELD_SENDER, FieldValue::Text(":1.42".into())),
            ]),
            body,
            oversized: false,
        };
        // A Notify carrying only a uint, and a non-UTF-8 summary.
        for body in [vec![1, 0, 0, 0], {
            let mut body = Vec::new();
            put_string(&mut body, "app");
            put_u32(&mut body, 4, 0);
            put_string(&mut body, "");
            body.extend([2, 0, 0, 0, 0xff, 0xfe, 0]);
            body
        }] {
            let queued = handle_notification_call(
                &service,
                &mut serial,
                &call("Notify", body),
                &sender,
                &filter,
                &outbox,
                &mut Senders::default(),
            )
            .unwrap();
            assert!(!queued);
            let reply = read_message(&mut &client).unwrap();
            assert_eq!(reply.kind, ERROR);
            assert_eq!(
                reply.text(FIELD_ERROR_NAME),
                Some("org.freedesktop.DBus.Error.InvalidArgs")
            );
        }
        assert!(
            handle_notification_call(
                &service,
                &mut serial,
                &call("CloseNotification", Vec::new()),
                &sender,
                &filter,
                &outbox,
                &mut Senders::default(),
            )
            .is_ok()
        );
        assert_eq!(read_message(&mut &client).unwrap().kind, ERROR);
        assert!(events.try_recv().is_err());

        // A well-formed one afterwards still shows.
        let mut body = Vec::new();
        for text in ["Onyx", ""] {
            put_string(&mut body, text);
            if text == "Onyx" {
                put_u32(&mut body, 4, 0);
            }
        }
        put_string(&mut body, "Done");
        put_string(&mut body, "Build finished");
        let queued = handle_notification_call(
            &service,
            &mut serial,
            &call("Notify", body),
            &sender,
            &filter,
            &outbox,
            &mut Senders::default(),
        )
        .unwrap();
        assert!(queued);
        assert!(matches!(
            events.try_recv(),
            Ok(NotificationEvent::Show(n)) if n.id == 1
        ));
    }

    #[test]
    fn an_oversized_message_is_refused_and_the_service_keeps_serving() {
        let (service, client) = UnixStream::pair().unwrap();
        // A service that ended fails the test instead of blocking it.
        client
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let (sender, _events) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut reader = BufReader::with_capacity(16 * 1024, &service);
            serve_calls(
                &service,
                &mut reader,
                &mut 1,
                &sender,
                &crystal_sys::poll::Waker::new().unwrap(),
                &NotificationFilter::default(),
                &NotificationOutbox::new().unwrap(),
            )
        });
        let call = |serial: u32, member: &str, padding: usize, body: &[u8]| {
            let fields = [
                (
                    FIELD_PATH,
                    'o',
                    FieldValue::Text("/org/freedesktop/Notifications".into()),
                ),
                (FIELD_MEMBER, 's', FieldValue::Text(member.into())),
                (FIELD_SENDER, 's', FieldValue::Text(":1.42".into())),
                (
                    FIELD_INTERFACE,
                    's',
                    FieldValue::Text("x".repeat(padding + 1)),
                ),
            ];
            let message = encode_message(METHOD_CALL, serial, &fields, body);
            // The service may have ended: the reply below tells.
            let _ = (&client).write_all(&message);
        };
        call(7, "Notify", 0, &vec![0; MAX_BODY + 1]);
        let refused = read_message(&mut &client).unwrap();
        assert_eq!(refused.kind, ERROR);
        assert_eq!(refused.uint(FIELD_REPLY_SERIAL), Some(7));
        assert_eq!(refused.text(FIELD_DESTINATION), Some(":1.42"));
        assert_eq!(
            refused.text(FIELD_ERROR_NAME),
            Some("org.freedesktop.DBus.Error.LimitsExceeded")
        );
        // Too large a header names nobody to answer, but is read past too.
        call(8, "Notify", MAX_FIELDS, &[1; 100]);
        call(9, "GetServerInformation", 0, &[]);
        let answered = read_message(&mut &client).unwrap();
        assert_eq!(answered.kind, METHOD_RETURN);
        assert_eq!(answered.uint(FIELD_REPLY_SERIAL), Some(9));
        drop(client);
        let ended = thread.join().unwrap().unwrap_err();
        assert_eq!(ended.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn method_call_header_and_body_round_trip() {
        let mut body = Vec::new();
        put_string(&mut body, "org.freedesktop.Notifications");
        put_u32(&mut body, 4, 0);
        let fields = vec![
            (FIELD_PATH, 'o', FieldValue::Text("/org/test".into())),
            (FIELD_MEMBER, 's', FieldValue::Text("RequestName".into())),
            (FIELD_SIGNATURE, 'g', FieldValue::Text("su".into())),
        ];
        let encoded = encode_message(METHOD_CALL, 42, &fields, &body);
        let message = read_message(&mut std::io::Cursor::new(encoded)).unwrap();
        assert_eq!(message.serial, 42);
        assert_eq!(message.text(FIELD_MEMBER), Some("RequestName"));
        let mut body = BodyReader::new(&message.body);
        assert_eq!(body.string().unwrap(), "org.freedesktop.Notifications");
        assert_eq!(body.uint().unwrap(), 0);
    }

    #[test]
    fn filter_drops_blocked_apps_case_insensitively_and_is_bounded() {
        let filter = NotificationFilter::default();
        assert!(filter.allows("Onyx"));
        filter.set_blocked(["Onyx".to_owned(), String::new()]);
        assert!(!filter.allows("onyx"));
        assert!(!filter.allows("ONYX"));
        assert!(filter.allows("lattice"));
        filter.set_blocked((0..1000).map(|index| format!("app{index}")));
        assert_eq!(filter.blocked.lock().unwrap().len(), MAX_BLOCKED_APPS);
        filter.set_blocked(Vec::new());
        assert!(filter.allows("onyx"));
    }

    #[test]
    fn decodes_percent_escaped_session_path() {
        assert_eq!(
            session_bus_path("unix:path=/run/user/1000/bus%2dtest,guid=abc").unwrap(),
            "/run/user/1000/bus-test"
        );
    }

    #[test]
    fn parses_actions_hints_and_image_data() {
        let image = Value::Struct(vec![
            Value::I32(2),
            Value::I32(1),
            Value::I32(8),
            Value::Bool(true),
            Value::I32(8),
            Value::I32(4),
            Value::bytes(&[255, 0, 0, 255, 0, 0, 255, 128]),
        ]);
        let args = [
            Value::str("Chat"),
            Value::U32(0),
            Value::str(""),
            Value::str("Ada"),
            Value::str("Lunch?"),
            Value::Array {
                item: "s".into(),
                items: ["default", "Open", "inline-reply", "Reply", "mute", "Mute"]
                    .into_iter()
                    .map(Value::str)
                    .collect(),
            },
            Value::properties([
                ("urgency", Value::Byte(2)),
                ("value", Value::I32(250)),
                ("desktop-entry", Value::str("org.chat")),
                ("x-kde-reply-placeholder-text", Value::str("Say")),
                ("big", Value::bytes(&[7; 4096])),
                ("image-data", image),
                ("resident", Value::Bool(true)),
            ]),
            Value::I32(-1),
        ];
        let (signature, body) = value::encode_body(&args);
        assert_eq!(signature, "susssasa{sv}i");
        let n = parse_notify(&body).unwrap();
        assert_eq!(n.summary, "Ada");
        assert_eq!(n.actions.len(), 3);
        assert!(n.has_action("inline-reply"));
        assert_eq!(n.urgency, Urgency::Critical);
        assert_eq!(n.progress, Some(100));
        assert_eq!(n.desktop_entry, "org.chat");
        assert_eq!(n.reply_placeholder, "Say");
        assert!(n.resident && !n.transient);
        let image = n.image.unwrap();
        assert_eq!((image.source_width, image.source_height), (2, 1));
        // A truncated body is refused, not misread.
        assert!(parse_notify(&body[..body.len() - 40]).is_none());
    }
}

pub mod bluez;
mod bus;
pub mod nm;
pub mod power_profiles;
pub mod system;
mod value;
pub use bluez::{Bluetooth, BluetoothDevice};
pub use bus::{Bus, BusKind, Kind, Message, error_of, reply_result};
pub use value::Value;

pub fn send_test_notification() -> io::Result<()> {
    send_notification(
        "crystal.refract",
        "Test notification",
        "Refract sent a test notification.",
    )
}

pub fn send_notification(app_id: &str, summary: &str, message: &str) -> io::Result<()> {
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS").map_err(io::Error::other)?;
    let stream = UnixStream::connect(session_bus_path(&address)?)?;
    authenticate(&stream)?;
    // D-Bus processes queued calls in order. No reply is needed by the UI.
    let mut writer = &stream;
    writer.write_all(&method(
        1,
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
        "Hello",
        "org.freedesktop.DBus",
        "",
        &[],
    ))?;
    let mut body = Vec::new();
    put_string(&mut body, app_id);
    put_u32(&mut body, 4, 0);
    for text in ["", summary, message] {
        put_string(&mut body, text);
    }
    put_u32(&mut body, 4, 0); // actions
    put_u32(&mut body, 4, 0); // hints
    align(&mut body, 8);
    put_u32(&mut body, 4, u32::MAX); // server decides expiration
    writer.write_all(&method(
        2,
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
        "Notify",
        "org.freedesktop.Notifications",
        "susssasa{sv}i",
        &body,
    ))
}

#[allow(clippy::too_many_arguments)]
fn method(
    serial: u32,
    path: &str,
    interface: &str,
    member: &str,
    destination: &str,
    signature: &str,
    body: &[u8],
) -> Vec<u8> {
    let fields = [
        (FIELD_PATH, 'o', FieldValue::Text(path.into())),
        (FIELD_INTERFACE, 's', FieldValue::Text(interface.into())),
        (FIELD_MEMBER, 's', FieldValue::Text(member.into())),
        (FIELD_DESTINATION, 's', FieldValue::Text(destination.into())),
        (FIELD_SIGNATURE, 'g', FieldValue::Text(signature.into())),
    ];
    encode_message(METHOD_CALL, serial, &fields, body)
}
