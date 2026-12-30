//! The session's private AT-SPI bus: a minimal D-Bus broker that apps
//! register their accessibility trees on, and that only the bridge reads.
//!
//! It is not a message bus. Apps talk to it alone: `org.freedesktop.DBus`
//! (hello, names, match rules) and the AT-SPI registry (`Socket.Embed`,
//! registered events) are answered here, and every call one app addresses
//! to another is refused. Signals apps emit (their AT-SPI events) go to the
//! bridge and nowhere else, and the bus reveals no other connection's name
//! or process. So no program but Crystal's own screen reader and AI
//! connection, through the compositor's broker, can read what apps expose
//! here.

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::net::{UnixListener, UnixStream};
use crystal_ui::dbus::{Kind, Message, Value, wire};
use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};

/// The bridge's own unique name: the bus, the registry, and the caller of
/// every query.
pub const BRIDGE_NAME: &str = ":1.0";
pub const DBUS: &str = "org.freedesktop.DBus";
pub const REGISTRY: &str = "org.a11y.atspi.Registry";
pub const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
const REGISTRY_PATH: &str = "/org/a11y/atspi/registry";

/// Apps connected at once; more are refused (one poll set holds them all).
pub const MAX_CONNECTIONS: usize = 48;
/// Bytes of the authentication exchange before `BEGIN`.
const MAX_AUTH_BYTES: usize = 2048;
/// Largest message read; a connection sending more is dropped.
const MAX_MESSAGE: usize = 8 << 20;
/// Bytes queued to one app before it is dropped as stuck.
const MAX_QUEUED: usize = 4 << 20;
/// Well-known names one connection may own.
const MAX_NAMES: usize = 8;
const READ_CHUNK: usize = 64 * 1024;

/// A connection id (never reused).
pub type ConnId = u64;

/// What the broker hands the bridge.
#[derive(Debug)]
pub enum Incoming {
    /// An app's answer to one of the bridge's calls (`Kind::Return` or
    /// `Kind::Error`).
    Reply { conn: ConnId, message: Box<Message> },
    /// An app emitted an AT-SPI event (its tree changed).
    Event(ConnId),
    /// A connection closed.
    Closed(ConnId),
}

enum Phase {
    /// Waiting for the credentials byte.
    Start,
    /// SASL lines; `waiting_data` after `AUTH EXTERNAL` without an identity,
    /// `authed` once `OK` has been sent.
    Auth {
        waiting_data: bool,
        authed: bool,
    },
    Running,
}

struct Conn {
    stream: UnixStream,
    pid: u32,
    unique: String,
    phase: Phase,
    input: Vec<u8>,
    output: VecDeque<u8>,
    hello: bool,
    names: Vec<String>,
    /// The bus name and path the app embedded as its root.
    root: Option<(String, String)>,
}

pub struct Broker {
    listener: Option<UnixListener>,
    uid: u32,
    guid: String,
    conns: HashMap<ConnId, Conn>,
    next_conn: ConnId,
    serial: u32,
    /// The AT-SPI events apps are asked to emit (empty while nobody
    /// follows a window, so idle apps send nothing).
    events: Vec<&'static str>,
    incoming: Vec<Incoming>,
}

impl Broker {
    /// `uid`: the session's user; other users are refused.
    pub fn new(uid: u32) -> Self {
        let mut guid = [0u8; 16];
        let _ = crystal_sys::random::fill(&mut guid);
        Self {
            listener: None,
            uid,
            guid: guid.iter().map(|b| format!("{b:02x}")).collect(),
            conns: HashMap::new(),
            next_conn: 1,
            serial: 0,
            events: Vec::new(),
            incoming: Vec::new(),
        }
    }

    pub fn set_listener(&mut self, listener: UnixListener) {
        self.listener = Some(listener);
    }

    pub fn listener_fd(&self) -> Option<BorrowedFd<'_>> {
        self.listener.as_ref().map(AsFd::as_fd)
    }

    /// Each connection's descriptor and whether output waits for it.
    pub fn conn_fds(&self) -> Vec<(ConnId, BorrowedFd<'_>, bool)> {
        self.conns
            .iter()
            .map(|(&id, conn)| (id, conn.stream.as_fd(), !conn.output.is_empty()))
            .collect()
    }

    pub fn take_incoming(&mut self) -> Vec<Incoming> {
        std::mem::take(&mut self.incoming)
    }

    /// Connections with an embedded root: `(conn, pid, bus name, path)`.
    pub fn roots(&self) -> Vec<(ConnId, u32, String, String)> {
        let mut roots: Vec<_> = self
            .conns
            .iter()
            .filter_map(|(&id, conn)| {
                let (name, path) = conn.root.clone()?;
                Some((id, conn.pid, name, path))
            })
            .collect();
        roots.sort_unstable_by_key(|root| root.0);
        roots
    }

    pub fn is_open(&self, conn: ConnId) -> bool {
        self.conns.contains_key(&conn)
    }

    /// Accepts every waiting connection.
    pub fn accept(&mut self) {
        let Some(listener) = &self.listener else {
            return;
        };
        while let Ok((stream, _)) = listener.accept() {
            if self.conns.len() >= MAX_CONNECTIONS
                || crystal_sys::net::peer_uid(&stream) != Some(self.uid)
                || stream.set_nonblocking(true).is_err()
            {
                continue;
            }
            let id = self.next_conn;
            self.next_conn += 1;
            let pid = crystal_sys::net::peer_pid(&stream).unwrap_or(0);
            self.conns.insert(
                id,
                Conn {
                    stream,
                    pid,
                    unique: format!(":1.{id}"),
                    phase: Phase::Start,
                    input: Vec::new(),
                    output: VecDeque::new(),
                    hello: false,
                    names: Vec::new(),
                    root: None,
                },
            );
        }
    }

    /// Reads what `conn` sent and handles it; drops it on error or EOF.
    pub fn readable(&mut self, conn: ConnId) {
        if let Err(_error) = self.read(conn) {
            self.close(conn);
        }
    }

    /// Writes queued output to `conn`.
    pub fn writable(&mut self, conn: ConnId) {
        if self.flush(conn).is_err() {
            self.close(conn);
        }
    }

    fn close(&mut self, conn: ConnId) {
        if self.conns.remove(&conn).is_some() {
            self.incoming.push(Incoming::Closed(conn));
        }
    }

    fn read(&mut self, id: ConnId) -> io::Result<()> {
        let Some(conn) = self.conns.get_mut(&id) else {
            return Ok(());
        };
        let mut chunk = vec![0u8; READ_CHUNK];
        // One read per readiness: a busy app cannot starve the others.
        let read = match conn.stream.read(&mut chunk) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Ok(()),
            Err(error) => return Err(error),
        };
        conn.input.extend_from_slice(&chunk[..read]);
        drop(chunk);
        self.process(id)?;
        self.flush(id)
    }

    fn process(&mut self, id: ConnId) -> io::Result<()> {
        loop {
            let Some(conn) = self.conns.get_mut(&id) else {
                return Ok(());
            };
            match conn.phase {
                Phase::Start => {
                    let Some(&first) = conn.input.first() else {
                        return Ok(());
                    };
                    if first != 0 {
                        return Err(io::Error::other("no credentials byte"));
                    }
                    conn.input.remove(0);
                    conn.phase = Phase::Auth {
                        waiting_data: false,
                        authed: false,
                    };
                }
                Phase::Auth { .. } => {
                    let Some(end) = conn.input.windows(2).position(|w| w == b"\r\n") else {
                        if conn.input.len() > MAX_AUTH_BYTES {
                            return Err(io::Error::other("authentication too long"));
                        }
                        return Ok(());
                    };
                    let line: Vec<u8> = conn.input.drain(..end + 2).collect();
                    let line = String::from_utf8_lossy(&line[..end]).into_owned();
                    let uid = self.uid;
                    let guid = self.guid.clone();
                    let conn = self.conns.get_mut(&id).expect("present");
                    let reply = auth_line(&mut conn.phase, &line, uid, &guid);
                    if let Some(reply) = reply {
                        conn.output.extend(reply.as_bytes());
                    }
                }
                Phase::Running => {
                    let Some(length) = wire::frame_length(&conn.input)? else {
                        return Ok(());
                    };
                    if length > MAX_MESSAGE {
                        return Err(io::Error::other("message too large"));
                    }
                    if conn.input.len() < length {
                        return Ok(());
                    }
                    let bytes: Vec<u8> = conn.input.drain(..length).collect();
                    if conn.input.is_empty() {
                        conn.input = Vec::new();
                    }
                    let message = wire::decode(&bytes)?;
                    self.handle(id, message);
                }
            }
        }
    }

    fn flush(&mut self, id: ConnId) -> io::Result<()> {
        let Some(conn) = self.conns.get_mut(&id) else {
            return Ok(());
        };
        while !conn.output.is_empty() {
            let (front, _) = conn.output.as_slices();
            match conn.stream.write(front) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(written) => {
                    conn.output.drain(..written);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        if conn.output.len() > MAX_QUEUED {
            return Err(io::Error::other("app does not read"));
        }
        if conn.output.is_empty() {
            conn.output = VecDeque::new();
        }
        Ok(())
    }

    fn queue(&mut self, id: ConnId, bytes: Vec<u8>) {
        if let Some(conn) = self.conns.get_mut(&id) {
            conn.output.extend(bytes);
        }
        if self.flush(id).is_err() {
            self.close(id);
        }
    }

    fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1).max(1);
        self.serial
    }

    /// Calls a method of an app's object. Returns the serial its reply
    /// will name, or `None` when the connection is gone.
    pub fn call(
        &mut self,
        conn: ConnId,
        path: &str,
        interface: &str,
        member: &str,
        args: &[Value],
    ) -> Option<u32> {
        let unique = self.conns.get(&conn)?.unique.clone();
        let serial = self.next_serial();
        let fields = vec![
            (1, Value::path(path)),
            (2, Value::str(interface)),
            (3, Value::str(member)),
            (6, Value::str(unique)),
            (7, Value::str(BRIDGE_NAME)),
        ];
        self.queue(conn, wire::encode(Kind::Call, 0, serial, fields, args));
        self.conns.contains_key(&conn).then_some(serial)
    }

    /// Asks apps to emit `events` (AT-SPI event names) from now on.
    pub fn set_events(&mut self, events: &[&'static str]) {
        if self.events == events {
            return;
        }
        let old = std::mem::replace(&mut self.events, events.to_vec());
        let ids: Vec<ConnId> = self
            .conns
            .iter()
            .filter(|(_, conn)| conn.hello)
            .map(|(&id, _)| id)
            .collect();
        for id in ids {
            for event in events.iter().filter(|event| !old.contains(event)) {
                self.registry_signal(
                    id,
                    "EventListenerRegistered",
                    &[
                        Value::str(BRIDGE_NAME),
                        Value::str(*event),
                        Value::Array {
                            item: "s".into(),
                            items: Vec::new(),
                        },
                    ],
                );
            }
            for event in old.iter().filter(|event| !events.contains(event)) {
                self.registry_signal(
                    id,
                    "EventListenerDeregistered",
                    &[Value::str(BRIDGE_NAME), Value::str(*event)],
                );
            }
        }
    }

    fn registry_signal(&mut self, id: ConnId, member: &str, args: &[Value]) {
        let Some(unique) = self.conns.get(&id).map(|conn| conn.unique.clone()) else {
            return;
        };
        let serial = self.next_serial();
        let fields = vec![
            (1, Value::path(REGISTRY_PATH)),
            (2, Value::str(REGISTRY)),
            (3, Value::str(member)),
            (6, Value::str(unique)),
            (7, Value::str(BRIDGE_NAME)),
        ];
        self.queue(
            id,
            wire::encode(Kind::Signal, wire::NO_REPLY_EXPECTED, serial, fields, args),
        );
    }

    fn reply(&mut self, id: ConnId, call: &Message, sender: &str, args: &[Value]) {
        if call.flags & wire::NO_REPLY_EXPECTED != 0 {
            return;
        }
        let Some(unique) = self.conns.get(&id).map(|conn| conn.unique.clone()) else {
            return;
        };
        let serial = self.next_serial();
        let fields = vec![
            (5, Value::U32(call.serial)),
            (6, Value::str(unique)),
            (7, Value::str(sender)),
        ];
        self.queue(
            id,
            wire::encode(Kind::Return, wire::NO_REPLY_EXPECTED, serial, fields, args),
        );
    }

    fn error(&mut self, id: ConnId, call: &Message, sender: &str, name: &str, text: &str) {
        if call.flags & wire::NO_REPLY_EXPECTED != 0 {
            return;
        }
        let Some(unique) = self.conns.get(&id).map(|conn| conn.unique.clone()) else {
            return;
        };
        let serial = self.next_serial();
        let fields = vec![
            (4, Value::str(name)),
            (5, Value::U32(call.serial)),
            (6, Value::str(unique)),
            (7, Value::str(sender)),
        ];
        self.queue(
            id,
            wire::encode(
                Kind::Error,
                wire::NO_REPLY_EXPECTED,
                serial,
                fields,
                &[Value::str(text)],
            ),
        );
    }

    fn handle(&mut self, id: ConnId, message: Message) {
        let hello = self.conns.get(&id).is_some_and(|conn| conn.hello);
        match message.kind {
            Some(Kind::Call) => {
                if !hello && !(message.destination == DBUS && message.member == "Hello") {
                    let text = "Hello first";
                    return self.error(
                        id,
                        &message,
                        DBUS,
                        "org.freedesktop.DBus.Error.AccessDenied",
                        text,
                    );
                }
                match message.destination.as_str() {
                    DBUS => self.bus_call(id, &message),
                    REGISTRY | BRIDGE_NAME => self.registry_call(id, &message),
                    // The connection's own name: refused like any other
                    // app's (nothing on this bus talks to itself).
                    _ => self.error(
                        id,
                        &message,
                        DBUS,
                        "org.freedesktop.DBus.Error.AccessDenied",
                        "the accessibility bus is private to Crystal",
                    ),
                }
            }
            Some(Kind::Return | Kind::Error) if message.destination == BRIDGE_NAME => {
                self.incoming.push(Incoming::Reply {
                    conn: id,
                    message: Box::new(message),
                });
            }
            Some(Kind::Signal)
                if hello && message.interface.starts_with("org.a11y.atspi.Event.") =>
            {
                self.incoming.push(Incoming::Event(id));
            }
            // Replies to anyone else and other signals go nowhere.
            _ => {}
        }
    }

    fn bus_call(&mut self, id: ConnId, call: &Message) {
        let Some(conn) = self.conns.get(&id) else {
            return;
        };
        let unique = conn.unique.clone();
        let pid = conn.pid;
        let arg = call
            .args
            .first()
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        // Only these names exist for an app: the bus, the registry, and
        // its own (no other connection can be found or reached).
        let own =
            |name: &str, conn: &Conn| name == conn.unique || conn.names.iter().any(|n| n == name);
        let known = |name: &str| name == DBUS || name == REGISTRY || name == BRIDGE_NAME;
        let not_found = "org.freedesktop.DBus.Error.NameHasNoOwner";
        match (call.interface.as_str(), call.member.as_str()) {
            (DBUS | "", "Hello") => {
                if self.conns.get(&id).is_some_and(|conn| conn.hello) {
                    return self.error(
                        id,
                        call,
                        DBUS,
                        "org.freedesktop.DBus.Error.Failed",
                        "already said hello",
                    );
                }
                if let Some(conn) = self.conns.get_mut(&id) {
                    conn.hello = true;
                }
                self.reply(id, call, DBUS, &[Value::str(unique.clone())]);
                let serial = self.next_serial();
                let fields = vec![
                    (1, Value::path("/org/freedesktop/DBus")),
                    (2, Value::str(DBUS)),
                    (3, Value::str("NameAcquired")),
                    (6, Value::str(unique.clone())),
                    (7, Value::str(DBUS)),
                ];
                self.queue(
                    id,
                    wire::encode(
                        Kind::Signal,
                        wire::NO_REPLY_EXPECTED,
                        serial,
                        fields,
                        &[Value::str(unique)],
                    ),
                );
            }
            (DBUS | "", "RequestName") => {
                let taken = known(&arg)
                    || arg.starts_with(':')
                    || self
                        .conns
                        .iter()
                        .any(|(&other, conn)| other != id && conn.names.contains(&arg));
                let result = if taken {
                    3 // EXISTS
                } else if let Some(conn) = self.conns.get_mut(&id) {
                    if conn.names.contains(&arg) {
                        4 // ALREADY_OWNER
                    } else if conn.names.len() < MAX_NAMES {
                        conn.names.push(arg);
                        1 // PRIMARY_OWNER
                    } else {
                        3
                    }
                } else {
                    return;
                };
                self.reply(id, call, DBUS, &[Value::U32(result)]);
            }
            (DBUS | "", "ReleaseName") => {
                let released = self.conns.get_mut(&id).is_some_and(|conn| {
                    let before = conn.names.len();
                    conn.names.retain(|name| *name != arg);
                    before != conn.names.len()
                });
                self.reply(id, call, DBUS, &[Value::U32(if released { 1 } else { 2 })]);
            }
            (DBUS | "", "GetNameOwner") => {
                let conn = &self.conns[&id];
                let owner = if arg == DBUS {
                    Some(DBUS.to_owned())
                } else if known(&arg) {
                    Some(BRIDGE_NAME.to_owned())
                } else if own(&arg, conn) {
                    Some(conn.unique.clone())
                } else {
                    None
                };
                match owner {
                    Some(owner) => self.reply(id, call, DBUS, &[Value::str(owner)]),
                    None => self.error(id, call, DBUS, not_found, "no such name"),
                }
            }
            (DBUS | "", "NameHasOwner") => {
                let has = known(&arg) || own(&arg, &self.conns[&id]);
                self.reply(id, call, DBUS, &[Value::Bool(has)]);
            }
            (DBUS | "", "ListNames") => {
                let conn = &self.conns[&id];
                let mut names = vec![
                    DBUS.to_owned(),
                    REGISTRY.to_owned(),
                    BRIDGE_NAME.to_owned(),
                    conn.unique.clone(),
                ];
                names.extend(conn.names.iter().cloned());
                let items = names.into_iter().map(Value::Str).collect();
                self.reply(
                    id,
                    call,
                    DBUS,
                    &[Value::Array {
                        item: "s".into(),
                        items,
                    }],
                );
            }
            (DBUS | "", "ListActivatableNames") => {
                let items = vec![Value::str(DBUS)];
                self.reply(
                    id,
                    call,
                    DBUS,
                    &[Value::Array {
                        item: "s".into(),
                        items,
                    }],
                );
            }
            (DBUS | "", "AddMatch" | "RemoveMatch") => self.reply(id, call, DBUS, &[]),
            (DBUS | "", "GetId") => {
                let guid = self.guid.clone();
                self.reply(id, call, DBUS, &[Value::str(guid)]);
            }
            (
                DBUS | "",
                "GetConnectionUnixProcessID" | "GetConnectionUnixUser" | "GetConnectionCredentials",
            ) => {
                // Only about itself, or the bridge (which runs as the user).
                let conn = &self.conns[&id];
                let pid = if own(&arg, conn) {
                    pid
                } else if known(&arg) {
                    std::process::id()
                } else {
                    return self.error(id, call, DBUS, not_found, "no such name");
                };
                let uid = self.uid;
                let reply = match call.member.as_str() {
                    "GetConnectionUnixProcessID" => Value::U32(pid),
                    "GetConnectionUnixUser" => Value::U32(uid),
                    _ => Value::properties([
                        ("UnixUserID", Value::U32(uid)),
                        ("ProcessID", Value::U32(pid)),
                    ]),
                };
                self.reply(id, call, DBUS, &[reply]);
            }
            ("org.freedesktop.DBus.Peer", "Ping") => self.reply(id, call, DBUS, &[]),
            ("org.freedesktop.DBus.Introspectable", "Introspect") => {
                self.reply(id, call, DBUS, &[Value::str(INTROSPECT_BUS)]);
            }
            (DBUS | "", "StartServiceByName") => {
                self.error(
                    id,
                    call,
                    DBUS,
                    "org.freedesktop.DBus.Error.ServiceUnknown",
                    "nothing is activatable",
                );
            }
            _ => self.error(
                id,
                call,
                DBUS,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "not supported here",
            ),
        }
    }

    fn registry_call(&mut self, id: ConnId, call: &Message) {
        let unknown = "org.freedesktop.DBus.Error.UnknownMethod";
        match (call.interface.as_str(), call.member.as_str()) {
            ("org.a11y.atspi.Socket", "Embed") => {
                let plug = call.args.first().map(Value::fields).unwrap_or(&[]);
                let path = plug.get(1).and_then(Value::as_str).unwrap_or("").to_owned();
                let unique = self.conns[&id].unique.clone();
                if path.is_empty() || path.len() > 255 {
                    return self.error(
                        id,
                        call,
                        BRIDGE_NAME,
                        "org.freedesktop.DBus.Error.InvalidArgs",
                        "no root",
                    );
                }
                // The plug always names the app's own connection.
                if let Some(conn) = self.conns.get_mut(&id) {
                    conn.root = Some((unique, path));
                }
                self.reply(
                    id,
                    call,
                    BRIDGE_NAME,
                    &[Value::Struct(vec![
                        Value::str(BRIDGE_NAME),
                        Value::path(ROOT_PATH),
                    ])],
                );
            }
            ("org.a11y.atspi.Socket", "Unembed") => {
                if let Some(conn) = self.conns.get_mut(&id) {
                    conn.root = None;
                }
                self.reply(id, call, BRIDGE_NAME, &[]);
            }
            (REGISTRY, "GetRegisteredEvents") => {
                let items = self
                    .events
                    .iter()
                    .map(|event| Value::Struct(vec![Value::str(BRIDGE_NAME), Value::str(*event)]))
                    .collect();
                self.reply(
                    id,
                    call,
                    BRIDGE_NAME,
                    &[Value::Array {
                        item: "(ss)".into(),
                        items,
                    }],
                );
            }
            (REGISTRY, "RegisterEvent" | "DeregisterEvent") => {
                // Apps do not listen to each other here.
                self.error(
                    id,
                    call,
                    BRIDGE_NAME,
                    "org.freedesktop.DBus.Error.AccessDenied",
                    "the accessibility bus is private to Crystal",
                );
            }
            ("org.a11y.atspi.DeviceEventController", "GetKeystrokeListeners") => {
                self.reply(
                    id,
                    call,
                    BRIDGE_NAME,
                    &[Value::Array {
                        item: "(souua(iisi)u(bbb))".into(),
                        items: Vec::new(),
                    }],
                );
            }
            ("org.a11y.atspi.DeviceEventController", "GetDeviceEventListeners") => {
                self.reply(
                    id,
                    call,
                    BRIDGE_NAME,
                    &[Value::Array {
                        item: "(sou)".into(),
                        items: Vec::new(),
                    }],
                );
            }
            (
                "org.a11y.atspi.DeviceEventController",
                "NotifyListenersSync" | "NotifyListenersAsync",
            ) => {
                self.reply(id, call, BRIDGE_NAME, &[Value::Bool(false)]);
            }
            ("org.freedesktop.DBus.Peer", "Ping") => self.reply(id, call, BRIDGE_NAME, &[]),
            ("org.freedesktop.DBus.Introspectable", "Introspect") => {
                self.reply(id, call, BRIDGE_NAME, &[Value::str("<node/>")]);
            }
            _ => self.error(id, call, BRIDGE_NAME, unknown, "not supported here"),
        }
    }
}

const INTROSPECT_BUS: &str = r#"<node><interface name="org.freedesktop.DBus"><method name="Hello"><arg direction="out" type="s"/></method></interface></node>"#;

/// One SASL line from an app; the answer to send, if any.
fn auth_line(phase: &mut Phase, line: &str, uid: u32, guid: &str) -> Option<String> {
    let ok = format!("OK {guid}\r\n");
    let rejected = "REJECTED EXTERNAL\r\n".to_owned();
    let identity_ok =
        |hex: &str| hex.is_empty() || decode_hex(hex).is_some_and(|text| text == uid.to_string());
    let mut words = line.split(' ');
    let command = words.next().unwrap_or("");
    let (waiting_data, authed) = match *phase {
        Phase::Auth {
            waiting_data,
            authed,
        } => (waiting_data, authed),
        _ => (false, false),
    };
    match command {
        "AUTH" => match (words.next(), words.next()) {
            (Some("EXTERNAL"), Some(hex)) if identity_ok(hex) => {
                *phase = Phase::Auth {
                    waiting_data: false,
                    authed: true,
                };
                Some(ok)
            }
            (Some("EXTERNAL"), None) => {
                *phase = Phase::Auth {
                    waiting_data: true,
                    authed: false,
                };
                Some("DATA\r\n".into())
            }
            _ => {
                *phase = Phase::Auth {
                    waiting_data: false,
                    authed: false,
                };
                Some(rejected)
            }
        },
        "DATA" if waiting_data => {
            if identity_ok(words.next().unwrap_or("")) {
                *phase = Phase::Auth {
                    waiting_data: false,
                    authed: true,
                };
                Some(ok)
            } else {
                *phase = Phase::Auth {
                    waiting_data: false,
                    authed: false,
                };
                Some(rejected)
            }
        }
        // Descriptors are not passed on this bus.
        "NEGOTIATE_UNIX_FD" => Some("ERROR fd passing is not supported\r\n".into()),
        "BEGIN" if authed => {
            *phase = Phase::Running;
            None
        }
        "BEGIN" => Some("ERROR not authenticated\r\n".into()),
        "CANCEL" | "ERROR" => {
            *phase = Phase::Auth {
                waiting_data: false,
                authed: false,
            };
            Some(rejected)
        }
        _ => Some("ERROR\r\n".into()),
    }
}

fn decode_hex(hex: &str) -> Option<String> {
    if !hex.len().is_multiple_of(2) || hex.len() > 64 {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
        .collect();
    String::from_utf8(bytes?).ok()
}

#[cfg(test)]
mod tests;
