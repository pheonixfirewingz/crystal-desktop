//! A D-Bus connection for event loops: method calls are sent without
//! waiting, and replies, signals, and incoming calls are read when the
//! socket is readable. One connection serves every client of a bus in a
//! program, so the poll set holds one descriptor per bus.
use super::value::{self, Value};
use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use crystal_sys::net::UnixStream;
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

const MAX_MESSAGE: usize = 4 * 1024 * 1024;
/// Most messages handed out by one [`Bus::receive`]; the rest wait for the
/// next readiness.
const MAX_BATCH: usize = 256;
/// Drop idle receive buffer capacity above this threshold once fully parsed.
const MAX_IDLE_RECEIVED_CAP: usize = 64 * 1024;
const NO_REPLY_EXPECTED: u8 = 0x1;
const ALLOW_INTERACTIVE_AUTHORIZATION: u8 = 0x4;
pub const DBUS: &str = "org.freedesktop.DBus";
pub const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
pub const OBJECT_MANAGER: &str = "org.freedesktop.DBus.ObjectManager";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Call = 1,
    Return = 2,
    Error = 3,
    Signal = 4,
}

/// One received message with its header fields and decoded arguments.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Message {
    pub kind: Option<Kind>,
    pub serial: u32,
    pub reply_serial: Option<u32>,
    pub path: String,
    pub interface: String,
    pub member: String,
    pub error_name: String,
    pub sender: String,
    pub unix_fds: u32,
    pub args: Vec<Value>,
}

impl Message {
    pub fn is_signal(&self, interface: &str, member: &str) -> bool {
        self.kind == Some(Kind::Signal) && self.interface == interface && self.member == member
    }

    /// The first string argument (an error's description).
    pub fn text(&self) -> &str {
        self.args.first().and_then(Value::as_str).unwrap_or("")
    }
}

/// Which message bus to connect to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BusKind {
    System,
    Session,
}

pub struct Bus {
    stream: UnixStream,
    received: Vec<u8>,
    received_fds: VecDeque<OwnedFd>,
    serial: u32,
    queued: VecDeque<(Message, Vec<OwnedFd>)>,
}

impl std::fmt::Debug for Bus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bus")
            .field("serial", &self.serial)
            .field("queued", &self.queued.len())
            .finish_non_exhaustive()
    }
}

impl AsFd for Bus {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

impl Bus {
    pub fn open(kind: BusKind) -> io::Result<Self> {
        Self::open_inner(kind, false)
    }

    /// Opens a bus connection with Unix file descriptor passing negotiated
    /// (`NEGOTIATE_UNIX_FD`), needed for methods like `login1.Manager.Inhibit`.
    pub fn open_with_fds(kind: BusKind) -> io::Result<Self> {
        Self::open_inner(kind, true)
    }

    fn open_inner(kind: BusKind, with_fds: bool) -> io::Result<Self> {
        let path = match kind {
            BusKind::System => std::env::var("DBUS_SYSTEM_BUS_ADDRESS").ok().map_or_else(
                || Ok("/run/dbus/system_bus_socket".into()),
                |address| super::session_bus_path(&address),
            )?,
            BusKind::Session => {
                super::session_bus_path(&std::env::var("DBUS_SESSION_BUS_ADDRESS").map_err(
                    |_| io::Error::new(io::ErrorKind::NotFound, "session bus address is unset"),
                )?)?
            }
        };
        let stream = UnixStream::connect(path)?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let agreed = super::authenticate_with_fds(&stream, with_fds)?;
        if with_fds && !agreed {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the bus does not support Unix file descriptor passing",
            ));
        }
        let mut bus = Self {
            stream,
            received: Vec::new(),
            received_fds: VecDeque::new(),
            serial: 1,
            queued: VecDeque::new(),
        };
        bus.call(DBUS, "/org/freedesktop/DBus", DBUS, "Hello", &[])?;
        Ok(bus)
    }

    #[cfg(test)]
    pub(crate) fn for_test(stream: UnixStream) -> Self {
        Self {
            stream,
            received: Vec::new(),
            received_fds: VecDeque::new(),
            serial: 1,
            queued: VecDeque::new(),
        }
    }

    fn next_serial(&mut self) -> u32 {
        let serial = self.serial;
        self.serial = self.serial.wrapping_add(1).max(1);
        serial
    }

    fn send(
        &mut self,
        kind: Kind,
        flags: u8,
        fields: Vec<(u8, Value)>,
        args: &[Value],
    ) -> io::Result<u32> {
        let serial = self.next_serial();
        let (signature, body) = value::encode_body(args);
        let mut fields = fields;
        if !signature.is_empty() {
            fields.push((8, Value::Signature(signature)));
        }
        let message = encode_message(kind, flags, serial, fields, &body);
        (&self.stream).write_all(&message)?;
        Ok(serial)
    }

    /// Sends a method call and returns its serial; the reply arrives
    /// through [`Self::receive`].
    pub fn call(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        args: &[Value],
    ) -> io::Result<u32> {
        self.send(
            Kind::Call,
            0,
            call_fields(destination, path, interface, member),
            args,
        )
    }

    /// A call that may ask the user to authorize it (polkit).
    pub fn call_interactive(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        args: &[Value],
    ) -> io::Result<u32> {
        self.send(
            Kind::Call,
            ALLOW_INTERACTIVE_AUTHORIZATION,
            call_fields(destination, path, interface, member),
            args,
        )
    }

    /// A call whose reply nobody reads.
    pub fn call_no_reply(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        args: &[Value],
    ) -> io::Result<()> {
        self.send(
            Kind::Call,
            NO_REPLY_EXPECTED,
            call_fields(destination, path, interface, member),
            args,
        )
        .map(|_| ())
    }

    pub fn get_all(&mut self, destination: &str, path: &str, interface: &str) -> io::Result<u32> {
        self.call(
            destination,
            path,
            PROPERTIES,
            "GetAll",
            &[Value::str(interface)],
        )
    }

    pub fn get(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        name: &str,
    ) -> io::Result<u32> {
        self.call(
            destination,
            path,
            PROPERTIES,
            "Get",
            &[Value::str(interface), Value::str(name)],
        )
    }

    pub fn set(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        name: &str,
        value: Value,
    ) -> io::Result<u32> {
        self.call_interactive(
            destination,
            path,
            PROPERTIES,
            "Set",
            &[
                Value::str(interface),
                Value::str(name),
                Value::variant(value),
            ],
        )
    }

    /// Subscribes to signals matching `rule`.
    pub fn add_match(&mut self, rule: &str) -> io::Result<()> {
        self.call_no_reply(
            DBUS,
            "/org/freedesktop/DBus",
            DBUS,
            "AddMatch",
            &[Value::str(rule)],
        )
    }

    /// Unsubscribes from signals matching `rule`.
    pub fn remove_match(&mut self, rule: &str) -> io::Result<()> {
        self.call_no_reply(
            DBUS,
            "/org/freedesktop/DBus",
            DBUS,
            "RemoveMatch",
            &[Value::str(rule)],
        )
    }

    /// Requests a well-known bus name (`org.freedesktop.DBus.RequestName`).
    pub fn request_name(&mut self, name: &str, flags: u32) -> io::Result<u32> {
        self.call(
            DBUS,
            "/org/freedesktop/DBus",
            DBUS,
            "RequestName",
            &[Value::str(name), Value::U32(flags)],
        )
    }

    /// Emits a D-Bus signal on `path`, `interface`, and `member`.
    pub fn signal(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        args: &[Value],
    ) -> io::Result<()> {
        let fields = vec![
            (1, Value::path(path)),
            (2, Value::str(interface)),
            (3, Value::str(member)),
        ];
        self.send(Kind::Signal, NO_REPLY_EXPECTED, fields, args)
            .map(|_| ())
    }

    pub fn reply(&mut self, call: &Message, args: &[Value]) -> io::Result<()> {
        let fields = vec![
            (5, Value::U32(call.serial)),
            (6, Value::str(call.sender.clone())),
        ];
        self.send(Kind::Return, NO_REPLY_EXPECTED, fields, args)
            .map(|_| ())
    }

    pub fn reply_error(&mut self, call: &Message, name: &str, text: &str) -> io::Result<()> {
        let fields = vec![
            (4, Value::str(name)),
            (5, Value::U32(call.serial)),
            (6, Value::str(call.sender.clone())),
        ];
        self.send(Kind::Error, NO_REPLY_EXPECTED, fields, &[Value::str(text)])
            .map(|_| ())
    }

    /// Reads what the socket holds now and returns the complete messages.
    /// Call it when the descriptor is readable. An error means the bus
    /// went away.
    pub fn receive(&mut self) -> io::Result<Vec<Message>> {
        let mut messages: Vec<Message> = self.queued.drain(..).map(|(msg, _)| msg).collect();
        let mut chunk = [0u8; 16 * 1024];
        for _ in 0..64 {
            if messages.len() >= MAX_BATCH || !self.readable(Duration::ZERO)? {
                break;
            }
            match self.stream.read(&mut chunk) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the bus disconnected",
                    ));
                }
                Ok(count) => self.received.extend_from_slice(&chunk[..count]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
            self.parse(&mut messages)?;
        }
        Ok(messages)
    }

    fn readable(&self, timeout: Duration) -> io::Result<bool> {
        let mut fds = [crystal_sys::poll::PollFd::readable(self.stream.as_fd())];
        Ok(crystal_sys::poll::wait(&mut fds, Some(timeout))? > 0)
    }

    fn parse(&mut self, messages: &mut Vec<Message>) -> io::Result<()> {
        let mut offset = 0;
        while let Some(length) = message_length(&self.received[offset..])? {
            if self.received.len() - offset < length {
                break;
            }
            messages.push(decode_message(&self.received[offset..offset + length])?);
            offset += length;
        }
        self.received.drain(..offset);
        self.shrink_received();
        Ok(())
    }

    fn shrink_received(&mut self) {
        if self.received.is_empty() && self.received.capacity() > MAX_IDLE_RECEIVED_CAP {
            self.received = Vec::new();
        }
    }

    /// Sends a call and blocks until its reply, for short-lived
    /// connections only: other messages read meanwhile are kept for the
    /// next [`Self::receive`], which a sleeping event loop would not call.
    pub fn call_wait(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        args: &[Value],
        timeout: Duration,
    ) -> io::Result<Message> {
        let serial = self.call_interactive(destination, path, interface, member, args)?;
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || !self.readable(remaining)? {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{member} timed out"),
                ));
            }
            let mut reply = None;
            for message in self.receive()? {
                if reply.is_none() && message.reply_serial == Some(serial) {
                    reply = Some(message);
                } else if self.queued.len() < MAX_BATCH {
                    self.queued.push_back((message, Vec::new()));
                }
            }
            if let Some(message) = reply {
                return reply_result(message);
            }
        }
    }

    /// Sends a call and blocks until its reply along with any attached Unix
    /// file descriptors, for short-lived connections opened with
    /// [`Self::open_with_fds`].
    pub fn call_wait_with_fds(
        &mut self,
        destination: &str,
        path: &str,
        interface: &str,
        member: &str,
        args: &[Value],
        timeout: Duration,
    ) -> io::Result<(Message, Vec<OwnedFd>)> {
        let serial = self.call_interactive(destination, path, interface, member, args)?;
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || !self.readable(remaining)? {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("{member} timed out"),
                ));
            }
            let mut reply = None;
            for (message, fds) in self.receive_with_fds()? {
                if reply.is_none() && message.reply_serial == Some(serial) {
                    reply = Some((message, fds));
                } else if self.queued.len() < MAX_BATCH {
                    self.queued.push_back((message, fds));
                }
            }
            if let Some((message, fds)) = reply {
                return reply_result(message).map(|reply| (reply, fds));
            }
        }
    }

    /// Receives pending D-Bus messages together with any attached Unix file descriptors.
    pub fn receive_with_fds(&mut self) -> io::Result<Vec<(Message, Vec<OwnedFd>)>> {
        let mut messages: Vec<(Message, Vec<OwnedFd>)> = self.queued.drain(..).collect();
        let mut chunk = [0u8; 16 * 1024];
        let mut fds = Vec::new();
        for _ in 0..64 {
            if messages.len() >= MAX_BATCH || !self.readable(Duration::ZERO)? {
                break;
            }
            fds.clear();
            match crystal_sys::net::recv_with_fds(&self.stream, &mut chunk, &mut fds) {
                Ok(received) if received.bytes == 0 => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "the bus disconnected",
                    ));
                }
                Ok(received) => {
                    self.received.extend_from_slice(&chunk[..received.bytes]);
                    self.received_fds.extend(fds.drain(..));
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
            let mut offset = 0;
            while let Some(length) = message_length(&self.received[offset..])? {
                if self.received.len() - offset < length {
                    break;
                }
                let message = decode_message(&self.received[offset..offset + length])?;
                let fd_count = message.unix_fds as usize;
                if self.received_fds.len() < fd_count {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "D-Bus message declared more file descriptors than arrived",
                    ));
                }
                let attached = self.received_fds.drain(..fd_count).collect();
                messages.push((message, attached));
                offset += length;
            }
            self.received.drain(..offset);
            self.shrink_received();
        }
        Ok(messages)
    }
}

/// Turns an error reply into an `io::Error` named after the D-Bus error.
pub fn reply_result(message: Message) -> io::Result<Message> {
    if message.kind == Some(Kind::Error) {
        Err(error_of(&message))
    } else {
        Ok(message)
    }
}

pub fn error_of(message: &Message) -> io::Error {
    let kind = match message.error_name.as_str() {
        "org.freedesktop.DBus.Error.AccessDenied"
        | "org.freedesktop.DBus.Error.InteractiveAuthorizationRequired"
        | "org.freedesktop.PolicyKit1.Error.NotAuthorized" => io::ErrorKind::PermissionDenied,
        "org.freedesktop.DBus.Error.ServiceUnknown"
        | "org.freedesktop.DBus.Error.NameHasNoOwner" => io::ErrorKind::NotFound,
        _ => io::ErrorKind::Other,
    };
    let text = message.text();
    io::Error::new(
        kind,
        if text.is_empty() {
            message.error_name.clone()
        } else {
            text.to_owned()
        },
    )
}

fn call_fields(destination: &str, path: &str, interface: &str, member: &str) -> Vec<(u8, Value)> {
    vec![
        (1, Value::path(path)),
        (2, Value::str(interface)),
        (3, Value::str(member)),
        (6, Value::str(destination)),
    ]
}

fn encode_message(
    kind: Kind,
    flags: u8,
    serial: u32,
    fields: Vec<(u8, Value)>,
    body: &[u8],
) -> Vec<u8> {
    let mut message = vec![b'l', kind as u8, flags, 1];
    message.extend_from_slice(&(body.len() as u32).to_le_bytes());
    message.extend_from_slice(&serial.to_le_bytes());
    let fields = Value::Array {
        item: "(yv)".into(),
        items: fields
            .into_iter()
            .map(|(code, value)| Value::Struct(vec![Value::Byte(code), Value::variant(value)]))
            .collect(),
    };
    value::encode(&fields, &mut message);
    value::align(&mut message, 8);
    message.extend_from_slice(body);
    message
}

/// The total length of the message at the start of `bytes`, once its fixed
/// header has arrived.
fn message_length(bytes: &[u8]) -> io::Result<Option<usize>> {
    if bytes.len() < 16 {
        return Ok(None);
    }
    if bytes[0] != b'l' || bytes[3] != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported D-Bus message",
        ));
    }
    let body = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    let fields = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
    let length = 16 + fields.next_multiple_of(8) + body;
    if length > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "D-Bus message too large",
        ));
    }
    Ok(Some(length))
}

fn decode_message(bytes: &[u8]) -> io::Result<Message> {
    let Some(header_bytes) = bytes.first_chunk::<16>() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "truncated D-Bus header",
        ));
    };
    let fields_length = u32::from_le_bytes([
        header_bytes[12],
        header_bytes[13],
        header_bytes[14],
        header_bytes[15],
    ]) as usize;
    let header_end = 16usize
        .checked_add(fields_length)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "truncated D-Bus header"))?;
    let header = value::decode_at("a(yv)", &bytes[..header_end], 12)?;
    let mut message = Message {
        kind: match header_bytes[1] {
            1 => Some(Kind::Call),
            2 => Some(Kind::Return),
            3 => Some(Kind::Error),
            4 => Some(Kind::Signal),
            _ => None,
        },
        serial: u32::from_le_bytes([
            header_bytes[8],
            header_bytes[9],
            header_bytes[10],
            header_bytes[11],
        ]),
        ..Message::default()
    };
    let mut signature = String::new();
    for field in header.first().map_or(&[][..], Value::items) {
        let [code, value] = field.fields() else {
            continue;
        };
        let text = || value.as_str().unwrap_or_default().to_owned();
        match code.as_u8() {
            Some(1) => message.path = text(),
            Some(2) => message.interface = text(),
            Some(3) => message.member = text(),
            Some(4) => message.error_name = text(),
            Some(5) => message.reply_serial = value.as_u32(),
            Some(7) => message.sender = text(),
            Some(8) => signature = text(),
            Some(9) => message.unix_fds = value.as_u32().unwrap_or(0),
            _ => {}
        }
    }
    let body_start = (16 + fields_length).next_multiple_of(8);
    message.args = value::decode_body(&signature, &bytes[body_start..])?;
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip_through_the_wire_format() {
        let mut fields = call_fields("org.bluez", "/org/bluez/hci0", PROPERTIES, "Set");
        let args = [
            Value::str("org.bluez.Adapter1"),
            Value::str("Powered"),
            Value::variant(Value::Bool(true)),
        ];
        let (signature, body) = value::encode_body(&args);
        fields.push((8, Value::Signature(signature)));
        fields.push((7, Value::str(":1.42")));
        let bytes = encode_message(Kind::Call, 0, 9, fields, &body);
        assert_eq!(message_length(&bytes).unwrap(), Some(bytes.len()));
        assert_eq!(message_length(&bytes[..10]).unwrap(), None);
        let message = decode_message(&bytes).unwrap();
        assert_eq!(message.kind, Some(Kind::Call));
        assert_eq!(message.serial, 9);
        assert_eq!(message.path, "/org/bluez/hci0");
        assert_eq!(message.member, "Set");
        assert_eq!(message.sender, ":1.42");
        assert_eq!(message.args, args);
    }

    #[test]
    fn error_replies_carry_their_name_and_text() {
        let message = Message {
            kind: Some(Kind::Error),
            error_name: "org.freedesktop.DBus.Error.AccessDenied".into(),
            args: vec![Value::str("Not allowed")],
            ..Message::default()
        };
        let error = reply_result(message).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(), "Not allowed");
    }

    #[test]
    fn call_wait_preserves_trailing_messages_and_shrinks_large_buffer() {
        let (client_stream, mut server_stream) = UnixStream::pair().expect("unix socket pair");
        let mut bus = Bus::for_test(client_stream);

        // Pre-populate a reply (serial 1) followed immediately by a signal in one write.
        let reply = encode_message(Kind::Return, 0, 10, vec![(5, Value::U32(1))], &[]);
        let signal = encode_message(
            Kind::Signal,
            0,
            11,
            vec![
                (1, Value::path("/org/test")),
                (2, Value::str("org.test.Iface")),
                (3, Value::str("Ping")),
            ],
            &[],
        );
        let mut combined = Vec::new();
        combined.extend_from_slice(&reply);
        combined.extend_from_slice(&signal);
        server_stream.write_all(&combined).unwrap();

        let got = bus
            .call_wait(
                "org.test",
                "/org/test",
                "org.test.Iface",
                "Echo",
                &[],
                Duration::from_secs(1),
            )
            .expect("call_wait reply");
        assert_eq!(got.reply_serial, Some(1));

        // The trailing signal must still be queued for the next receive().
        let trailing = bus.receive().expect("queued trailing messages");
        assert_eq!(trailing.len(), 1);
        assert!(trailing[0].is_signal("org.test.Iface", "Ping"));

        // Oversized idle receive buffer should shrink back down.
        bus.received.reserve(MAX_IDLE_RECEIVED_CAP + 4096);
        assert!(bus.received.capacity() > MAX_IDLE_RECEIVED_CAP);
        bus.shrink_received();
        assert_eq!(bus.received.capacity(), 0);
    }
}
