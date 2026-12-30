//! D-Bus for Crystal: the bus connection ([`Bus`]) and its values, clients
//! of system services, and the `org.freedesktop.Notifications` service the
//! shell runs on its own thread.
use crystal_sys::fd::AsFd;
use crystal_sys::net::UnixStream;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";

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

/// Who sent each notification, oldest first, so signals reach only it and
/// only it may replace or close it; and what files recent senders may name
/// as images.
#[derive(Default)]
struct Senders {
    ids: VecDeque<(u32, String)>,
    access: VecDeque<(String, ImageAccess)>,
}

/// Senders whose [`ImageAccess`] is remembered.
const MAX_ACCESS: usize = 32;

impl Senders {
    fn remember(&mut self, id: u32, sender: &str) {
        self.ids.retain(|(other, _)| *other != id);
        if self.ids.len() == MAX_SENDERS {
            self.ids.pop_front();
        }
        self.ids.push_back((id, sender.to_owned()));
    }

    fn get(&self, id: u32) -> Option<&str> {
        self.ids
            .iter()
            .find(|(other, _)| *other == id)
            .map(|(_, sender)| sender.as_str())
    }

    fn forget(&mut self, id: u32) {
        self.ids.retain(|(other, _)| *other != id);
    }

    /// Whether `sender` sent notification `id` (and it is still known).
    fn owns(&self, id: u32, sender: &str) -> bool {
        self.get(id) == Some(sender)
    }

    /// What `sender` may name as an image, asking the bus once per sender.
    fn access(&mut self, bus: &mut Bus, sender: &str) -> ImageAccess {
        if let Some((_, access)) = self.access.iter().find(|(name, _)| name == sender) {
            return access.clone();
        }
        let access = ImageAccess::of_sender(bus, sender);
        if self.access.len() == MAX_ACCESS {
            self.access.pop_front();
        }
        self.access.push_back((sender.to_owned(), access.clone()));
        access
    }
}

fn send_reply(bus: &mut Bus, senders: &mut Senders, reply: NotificationReply) -> io::Result<()> {
    let (id, member, detail) = match reply {
        NotificationReply::Action { id, key } => (id, "ActionInvoked", Value::Str(key)),
        NotificationReply::Replied { id, text } => (id, "NotificationReplied", Value::Str(text)),
        NotificationReply::Closed { id, reason } => (id, "NotificationClosed", Value::U32(reason)),
    };
    let destination = senders.get(id).map(str::to_owned);
    if member == "NotificationClosed" {
        senders.forget(id);
    }
    bus.signal_to(
        destination.as_deref(),
        NOTIFICATIONS_PATH,
        NOTIFICATIONS,
        member,
        &[Value::U32(id), detail],
    )
}

fn serve_notifications(
    sender: &Sender<NotificationEvent>,
    waker: &crystal_sys::poll::Waker,
    filter: &NotificationFilter,
    outbox: &NotificationOutbox,
) -> io::Result<()> {
    let mut bus = Bus::open(BusKind::Session)?;
    bus.serve_raw_calls();
    let reply = bus.call_wait(
        bus::DBUS,
        "/org/freedesktop/DBus",
        bus::DBUS,
        "RequestName",
        &[Value::str(NOTIFICATIONS), Value::U32(0)],
        Duration::from_secs(5),
    )?;
    if reply.args.first().and_then(Value::as_u32) != Some(1) {
        return Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "org.freedesktop.Notifications already has an owner",
        ));
    }
    serve_calls(&mut bus, sender, waker, filter, outbox)
}

/// Answers calls and sends the shell's replies until the bus goes away.
fn serve_calls(
    bus: &mut Bus,
    sender: &Sender<NotificationEvent>,
    waker: &crystal_sys::poll::Waker,
    filter: &NotificationFilter,
    outbox: &NotificationOutbox,
) -> io::Result<()> {
    let mut unwoken = false;
    let mut senders = Senders::default();
    loop {
        for message in bus.receive()? {
            if message.kind != Some(Kind::Call) {
                continue;
            }
            if message.oversized {
                // Without its header there is nobody to answer.
                if !message.sender.is_empty() {
                    bus.reply_error(
                        &message,
                        "org.freedesktop.DBus.Error.LimitsExceeded",
                        "The message is too large",
                    )?;
                }
                continue;
            }
            if message.path != NOTIFICATIONS_PATH {
                continue;
            }
            unwoken |=
                handle_notification_call(bus, &message, sender, filter, outbox, &mut senders)?;
        }
        if unwoken && !bus.pending()? {
            waker.wake();
            unwoken = false;
        }
        let mut fds = [
            crystal_sys::poll::PollFd::readable(bus.as_fd()),
            crystal_sys::poll::PollFd::readable(outbox.waker.as_fd()),
        ];
        crystal_sys::poll::wait(&mut fds, None)?;
        if fds[1].is_ready() {
            for reply in outbox.take() {
                send_reply(bus, &mut senders, reply)?;
            }
        }
    }
}

/// Answers one call on `/org/freedesktop/Notifications`, returning whether
/// it queued an event for the shell. Malformed arguments from a client get
/// an `InvalidArgs` error; only bus failures end the service.
fn handle_notification_call(
    bus: &mut Bus,
    message: &Message,
    sender: &Sender<NotificationEvent>,
    filter: &NotificationFilter,
    outbox: &NotificationOutbox,
    senders: &mut Senders,
) -> io::Result<bool> {
    let invalid = |bus: &mut Bus, what: &str| {
        bus.reply_error(message, "org.freedesktop.DBus.Error.InvalidArgs", what)
    };
    match message.member.as_str() {
        "Notify" => {
            let Some((mut notification, image_path)) = parse_notify(&message.body) else {
                invalid(bus, "Malformed Notify arguments")?;
                return Ok(false);
            };
            // Only the connection that sent a notification may replace
            // it; any other `replaces_id` gets a new notification.
            notification.id =
                if notification.id != 0 && senders.owns(notification.id, &message.sender) {
                    notification.id
                } else {
                    outbox.allocate_id()
                };
            if let Some(path) = image_path {
                let access = senders.access(bus, &message.sender);
                notification.image = image_from_path(&path, &access);
            }
            let id = notification.id;
            let mut queued = false;
            if filter.allows(&notification.app)
                && (notification.desktop_entry.is_empty()
                    || filter.allows(&notification.desktop_entry))
            {
                senders.remember(id, &message.sender);
                let _ = sender.send(NotificationEvent::Show(Box::new(notification)));
                queued = true;
            }
            bus.reply(message, &[Value::U32(id)])?;
            Ok(queued)
        }
        "CloseNotification" => {
            let Ok(id) = BodyReader::new(&message.body).uint() else {
                invalid(bus, "Malformed CloseNotification arguments")?;
                return Ok(false);
            };
            bus.reply(message, &[])?;
            // Only the sender may close its notification.
            if !senders.owns(id, &message.sender) {
                return Ok(false);
            }
            let _ = sender.send(NotificationEvent::Close { id });
            let to = senders.get(id).map(str::to_owned);
            senders.forget(id);
            bus.signal_to(
                to.as_deref(),
                NOTIFICATIONS_PATH,
                NOTIFICATIONS,
                "NotificationClosed",
                &[Value::U32(id), Value::U32(3)],
            )?;
            Ok(true)
        }
        "GetCapabilities" => {
            let capabilities = ["actions", "body", "inline-reply", "persistence"];
            bus.reply(
                message,
                &[Value::Array {
                    item: "s".into(),
                    items: capabilities.into_iter().map(Value::str).collect(),
                }],
            )?;
            Ok(false)
        }
        "GetServerInformation" => {
            let information = [
                "Crystal",
                "Crystal Desktop",
                env!("CARGO_PKG_VERSION"),
                "1.2",
            ];
            bus.reply(message, &information.map(Value::str))?;
            Ok(false)
        }
        _ => {
            bus.reply_error(
                message,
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
/// body, never as one value per byte. The `image-path` hint is returned
/// apart, unread: whether the sender may name that file is checked first
/// ([`ImageAccess`]).
fn parse_notify(body: &[u8]) -> Option<(IncomingNotification, Option<String>)> {
    let mut reader = BodyReader::new(body);
    let app = reader.string().ok()?.to_owned();
    let replaces = reader.uint().ok()?;
    let _icon = reader.string().ok()?;
    let summary = reader.string().ok()?.to_owned();
    let text = reader.string().ok()?.to_owned();
    if reader.offset == body.len() {
        // Some minimal clients send no actions, hints, or timeout.
        let notification = IncomingNotification {
            id: replaces,
            app,
            summary,
            body: text,
            ..IncomingNotification::default()
        };
        return Some((notification, None));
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
    let mut image_path = None;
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
            "image-path" | "image_path" if signature == "s" && image_path.is_none() => {
                // Paths longer than this are not real image files.
                image_path = decoded()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .filter(|path| path.len() <= 4096);
            }
            _ => {}
        }
    }
    if reader.offset != hints_end {
        return None;
    }
    if notification.image.is_some() {
        image_path = None;
    }
    Some((notification, image_path))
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

/// Which files a notification sender may name in `image-path`.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ImageAccess {
    /// A host process of this user: it could read the file itself.
    Any,
    /// A sandboxed app: only files under the directories it shares with
    /// the host (a Flatpak app's `~/.var/app/<id>` and
    /// `$XDG_RUNTIME_DIR/app/<id>`).
    Under(Vec<std::path::PathBuf>),
    /// Unknown sender: no file at all.
    Nothing,
}

impl ImageAccess {
    /// What `sender` may name: its process's `/.flatpak-info` (read
    /// through `/proc/<pid>/root`) marks a Flatpak app. A sender whose
    /// process cannot be found or inspected gets [`ImageAccess::Nothing`].
    fn of_sender(bus: &mut Bus, sender: &str) -> Self {
        let pid = bus
            .call_wait(
                bus::DBUS,
                "/org/freedesktop/DBus",
                bus::DBUS,
                "GetConnectionUnixProcessID",
                &[Value::str(sender)],
                Duration::from_secs(2),
            )
            .ok()
            .and_then(|reply| reply.args.first().and_then(Value::as_u32));
        let Some(pid) = pid else {
            return Self::Nothing;
        };
        let info = format!("/proc/{pid}/root/.flatpak-info");
        let info = crystal_sys::fs::open_untrusted_file(std::path::Path::new(&info), 64 * 1024)
            .and_then(|file| {
                let mut text = String::new();
                (&file).take(64 * 1024).read_to_string(&mut text)?;
                Ok(text)
            });
        match info {
            Ok(info) => match flatpak_app_id(&info) {
                Some(app) => Self::flatpak(&app),
                None => Self::Nothing,
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::Any,
            Err(_) => Self::Nothing,
        }
    }

    fn flatpak(app: &str) -> Self {
        let mut roots = Vec::new();
        if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
            roots.push(std::path::Path::new(&home).join(".var/app").join(app));
        }
        if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| !dir.is_empty()) {
            roots.push(std::path::Path::new(&runtime).join("app").join(app));
        }
        // Compared with the opened file's real path, so links in the
        // roots themselves (`/home` to `/var/home`) are resolved too.
        Self::Under(
            roots
                .into_iter()
                .filter_map(|root| crystal_sys::fs::canonicalize(root).ok())
                .collect(),
        )
    }

    /// Whether the file now open at `resolved` (its real path, every link
    /// followed) may be shown.
    fn allows(&self, resolved: &std::path::Path) -> bool {
        match self {
            Self::Any => true,
            Self::Under(roots) => roots.iter().any(|root| resolved.starts_with(root)),
            Self::Nothing => false,
        }
    }
}

/// The app id in a `.flatpak-info` file (`[Application]`, `name=`), if it
/// is a plausible one (no path separators, not `.` or `..`).
fn flatpak_app_id(info: &str) -> Option<String> {
    let mut in_application = false;
    for line in info.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_application = line == "[Application]";
        } else if in_application && let Some(name) = line.strip_prefix("name=") {
            let valid = !name.is_empty()
                && name.len() <= 255
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                && !name.starts_with('.');
            return valid.then(|| name.to_owned());
        }
    }
    None
}

/// An `image-path` the sender may share ([`ImageAccess`]) that names a
/// regular PNG file of bounded size. The file is opened without following
/// a final link or blocking on a FIFO, and the check is made on the file
/// actually opened, so swapping a directory for a link cannot escape.
fn image_from_path(path: &str, access: &ImageAccess) -> Option<Arc<crate::widgets::Thumbnail>> {
    if *access == ImageAccess::Nothing {
        return None;
    }
    let path = match path.strip_prefix("file://") {
        Some(uri) => crystal_sys::fs::path_from_bytes(crate::dnd::percent_decode(uri)?),
        None => std::path::PathBuf::from(path),
    };
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
    {
        return None;
    }
    let file = crystal_sys::fs::open_untrusted_file(&path, MAX_IMAGE_FILE).ok()?;
    let resolved = crystal_sys::fs::fd_path(file.as_fd()).ok()?;
    if !access.allows(&resolved) {
        return None;
    }
    let mut bytes = Vec::new();
    (&file).take(MAX_IMAGE_FILE).read_to_end(&mut bytes).ok()?;
    let image = crystal_renderer::decode_png(io::Cursor::new(bytes)).ok()?;
    Some(Arc::new(crate::widgets::Thumbnail::from_image(
        &image,
        IMAGE_PIXELS,
        IMAGE_PIXELS,
    )))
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
    let bad = |what| io::Error::new(io::ErrorKind::InvalidInput, what);
    let bytes = crate::dnd::percent_decode(path.split(',').next().unwrap_or(path))
        .ok_or_else(|| bad("bad percent escape"))?;
    String::from_utf8(bytes).map_err(|_| bad("non-UTF-8 bus path"))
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

    /// The next message `bus` receives, waiting up to 30 s for it.
    fn next(bus: &mut Bus, queue: &mut VecDeque<Message>) -> Message {
        loop {
            if let Some(message) = queue.pop_front() {
                return message;
            }
            let mut fds = [crystal_sys::poll::PollFd::readable(bus.as_fd())];
            assert!(
                crystal_sys::poll::wait(&mut fds, Some(Duration::from_secs(30))).unwrap() > 0,
                "no message within 30 s"
            );
            queue.extend(bus.receive().unwrap());
        }
    }

    fn notify_call(body: Vec<u8>) -> Message {
        Message {
            kind: Some(Kind::Call),
            serial: 7,
            path: NOTIFICATIONS_PATH.into(),
            member: "Notify".into(),
            sender: ":1.42".into(),
            body,
            ..Message::default()
        }
    }

    #[test]
    fn malformed_notify_gets_an_error_and_the_service_keeps_running() {
        let (service, client) = UnixStream::pair().unwrap();
        let mut service = Bus::for_test(service);
        let mut client = Bus::for_test(client);
        let mut replies = VecDeque::new();
        let (sender, events) = std::sync::mpsc::channel();
        let filter = NotificationFilter::default();
        let outbox = NotificationOutbox::new().unwrap();
        // A Notify carrying only a uint, and a non-UTF-8 summary.
        let (_, mut bad_utf8) =
            value::encode_body(&[Value::str("app"), Value::U32(0), Value::str("")]);
        bad_utf8.extend([2, 0, 0, 0, 0xff, 0xfe, 0]);
        for body in [vec![1, 0, 0, 0], bad_utf8] {
            let queued = handle_notification_call(
                &mut service,
                &notify_call(body),
                &sender,
                &filter,
                &outbox,
                &mut Senders::default(),
            )
            .unwrap();
            assert!(!queued);
            let reply = next(&mut client, &mut replies);
            assert_eq!(reply.kind, Some(Kind::Error));
            assert_eq!(reply.error_name, "org.freedesktop.DBus.Error.InvalidArgs");
            assert_eq!(reply.reply_serial, Some(7));
        }
        let close = Message {
            member: "CloseNotification".into(),
            ..notify_call(Vec::new())
        };
        assert!(
            handle_notification_call(
                &mut service,
                &close,
                &sender,
                &filter,
                &outbox,
                &mut Senders::default(),
            )
            .is_ok()
        );
        assert_eq!(next(&mut client, &mut replies).kind, Some(Kind::Error));
        assert!(events.try_recv().is_err());

        // A well-formed one afterwards still shows.
        let (_, body) = value::encode_body(&[
            Value::str("Onyx"),
            Value::U32(0),
            Value::str(""),
            Value::str("Done"),
            Value::str("Build finished"),
        ]);
        let queued = handle_notification_call(
            &mut service,
            &notify_call(body),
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
        let reply = next(&mut client, &mut replies);
        assert_eq!(reply.kind, Some(Kind::Return));
        assert_eq!(reply.args, [Value::U32(1)]);
    }

    #[test]
    fn an_oversized_message_is_refused_and_the_service_keeps_serving() {
        let (service, client) = UnixStream::pair().unwrap();
        let writer = client.try_clone().unwrap();
        let mut client = Bus::for_test(client);
        let mut replies = VecDeque::new();
        let (sender, _events) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let mut bus = Bus::for_test(service);
            bus.serve_raw_calls();
            serve_calls(
                &mut bus,
                &sender,
                &crystal_sys::poll::Waker::new().unwrap(),
                &NotificationFilter::default(),
                &NotificationOutbox::new().unwrap(),
            )
        });
        let call = |serial: u32, member: &str, padding: usize, body: &[u8]| {
            let fields = vec![
                (1, Value::path(NOTIFICATIONS_PATH)),
                (3, Value::str(member)),
                (7, Value::str(":1.42")),
                (2, Value::str("x".repeat(padding + 1))),
            ];
            let message = bus::encode_message(Kind::Call, 0, serial, fields, body);
            // The service may have ended: the reply below tells.
            let _ = (&writer).write_all(&message);
        };
        call(7, "Notify", 0, &vec![0; 16 * 1024 * 1024 + 1]);
        let refused = next(&mut client, &mut replies);
        assert_eq!(refused.kind, Some(Kind::Error));
        assert_eq!(refused.reply_serial, Some(7));
        assert_eq!(
            refused.error_name,
            "org.freedesktop.DBus.Error.LimitsExceeded"
        );
        // Too large a header names nobody to answer, but is read past too.
        call(8, "Notify", 64 * 1024, &[1; 100]);
        call(9, "GetServerInformation", 0, &[]);
        let answered = next(&mut client, &mut replies);
        assert_eq!(answered.kind, Some(Kind::Return));
        assert_eq!(answered.reply_serial, Some(9));
        assert_eq!(answered.args[1], Value::str("Crystal Desktop"));
        drop((client, writer));
        let ended = thread.join().unwrap().unwrap_err();
        assert_eq!(ended.kind(), io::ErrorKind::UnexpectedEof);
    }

    fn notify_body(replaces: u32, hints: Vec<(&str, Value)>) -> Vec<u8> {
        value::encode_body(&[
            Value::str("app"),
            Value::U32(replaces),
            Value::str(""),
            Value::str("Summary"),
            Value::str("Body"),
            Value::Array {
                item: "s".into(),
                items: Vec::new(),
            },
            Value::properties(hints),
            Value::I32(-1),
        ])
        .1
    }

    #[test]
    fn only_the_sender_replaces_or_closes_its_notification() {
        let (service, client) = UnixStream::pair().unwrap();
        let mut service = Bus::for_test(service);
        let mut client = Bus::for_test(client);
        let mut replies = VecDeque::new();
        let (sender, events) = std::sync::mpsc::channel();
        let filter = NotificationFilter::default();
        let outbox = NotificationOutbox::new().unwrap();
        let mut senders = Senders::default();
        let mut call = |from: &str, member: &str, body: Vec<u8>| {
            let message = Message {
                sender: from.into(),
                member: member.into(),
                ..notify_call(body)
            };
            handle_notification_call(
                &mut service,
                &message,
                &sender,
                &filter,
                &outbox,
                &mut senders,
            )
            .unwrap()
        };
        assert!(call(":1.1", "Notify", notify_body(0, Vec::new())));
        assert_eq!(next(&mut client, &mut replies).args, [Value::U32(1)]);
        // Another connection naming id 1 gets a new notification.
        assert!(call(":1.2", "Notify", notify_body(1, Vec::new())));
        assert_eq!(next(&mut client, &mut replies).args, [Value::U32(2)]);
        // The owner replaces its own.
        assert!(call(":1.1", "Notify", notify_body(1, Vec::new())));
        assert_eq!(next(&mut client, &mut replies).args, [Value::U32(1)]);
        let shown: Vec<u32> = events
            .try_iter()
            .map(|event| match event {
                NotificationEvent::Show(n) => n.id,
                NotificationEvent::Close { id } => panic!("closed {id}"),
            })
            .collect();
        assert_eq!(shown, [1, 2, 1]);
        // A stranger's close is answered but does nothing.
        let (_, close) = value::encode_body(&[Value::U32(1)]);
        assert!(!call(":1.2", "CloseNotification", close.clone()));
        assert_eq!(next(&mut client, &mut replies).kind, Some(Kind::Return));
        assert!(events.try_recv().is_err());
        assert!(call(":1.1", "CloseNotification", close));
        assert!(matches!(
            events.try_recv(),
            Ok(NotificationEvent::Close { id: 1 })
        ));
    }

    #[test]
    fn flatpak_info_names_the_app() {
        let info = "[Application]\nname=org.example.Chat\nruntime=x\n[Instance]\nname=bad\n";
        assert_eq!(flatpak_app_id(info).as_deref(), Some("org.example.Chat"));
        assert_eq!(flatpak_app_id("[Application]\nname=../../etc\n"), None);
        assert_eq!(flatpak_app_id("[Instance]\nname=org.a.B\n"), None);
    }

    #[test]
    fn image_paths_are_checked_on_the_opened_file() {
        let dir = std::env::temp_dir().join(format!("crystal-notify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let shared = dir.join("var/app/org.a.B");
        std::fs::create_dir_all(&shared).unwrap();
        let png = crystal_renderer::encode_png(2, 1, &[0xff00_00ff, 0xffff_0000]).unwrap();
        let inside = shared.join("a.png");
        std::fs::write(&inside, &png).unwrap();
        let outside = dir.join("secret.png");
        std::fs::write(&outside, &png).unwrap();
        let sandboxed = ImageAccess::Under(vec![crystal_sys::fs::canonicalize(&shared).unwrap()]);
        let path = |p: &std::path::Path| p.to_str().unwrap().to_owned();

        assert!(image_from_path(&path(&inside), &sandboxed).is_some());
        assert!(image_from_path(&format!("file://{}", path(&inside)), &sandboxed).is_some());
        assert!(image_from_path(&path(&outside), &sandboxed).is_none());
        assert!(image_from_path(&path(&outside), &ImageAccess::Any).is_some());
        assert!(image_from_path(&path(&inside), &ImageAccess::Nothing).is_none());
        // A link inside the shared directory to a file outside it.
        let link = shared.join("link.png");
        crystal_sys::fs::symlink(&outside, &link).unwrap();
        assert!(image_from_path(&path(&link), &sandboxed).is_none());
        assert!(image_from_path(&path(&link), &ImageAccess::Any).is_none());
        // A directory link out of the shared directory.
        crystal_sys::fs::symlink(&dir, &shared.join("up")).unwrap();
        let escape = shared.join("up/secret.png");
        assert!(image_from_path(&path(&escape), &sandboxed).is_none());
        // A FIFO is refused at once instead of blocking the thread.
        let fifo = dir.join("fifo.png");
        if std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .is_ok_and(|status| status.success())
        {
            assert!(image_from_path(&path(&fifo), &ImageAccess::Any).is_none());
        }
        std::fs::remove_dir_all(&dir).unwrap();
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
        let (n, _) = parse_notify(&body).unwrap();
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
pub use bus::{Bus, BusKind, Kind, Message, error_of, name_owner_match_rule, reply_result, wire};
pub use value::Value;

pub fn send_test_notification() -> io::Result<()> {
    send_notification(
        "crystal.refract",
        "Test notification",
        "Refract sent a test notification.",
    )
}

/// Shows a notification through whichever server owns
/// `org.freedesktop.Notifications`, without waiting for its answer.
pub fn send_notification(app_id: &str, summary: &str, message: &str) -> io::Result<()> {
    // The bus delivers queued calls in order; the UI needs no reply.
    Bus::open(BusKind::Session)?.call_no_reply(
        NOTIFICATIONS,
        NOTIFICATIONS_PATH,
        NOTIFICATIONS,
        "Notify",
        &[
            Value::str(app_id),
            Value::U32(0),
            Value::str(""),
            Value::str(summary),
            Value::str(message),
            Value::Array {
                item: "s".into(),
                items: Vec::new(),
            },
            Value::properties([]),
            // The server decides when it expires.
            Value::I32(-1),
        ],
    )
}
