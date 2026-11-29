//! Minimal D-Bus session-bus wire support used by Crystal's shell services.
use crystal_sys::fd::AsFd;
use crystal_sys::net::UnixStream;
use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::Mutex;
use std::sync::mpsc::Sender;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationEvent {
    Show {
        id: u32,
        /// The sender's `app_name` argument (may be empty).
        app: String,
        summary: String,
        body: String,
        progress: Option<u8>,
    },
    Close {
        id: u32,
    },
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
pub fn spawn_notification_service(
    sender: Sender<NotificationEvent>,
    waker: std::sync::Arc<crystal_sys::poll::Waker>,
    filter: std::sync::Arc<NotificationFilter>,
) -> std::thread::JoinHandle<io::Result<()>> {
    std::thread::spawn(move || {
        let result = serve_notifications(&sender, &waker, &filter);
        waker.wake();
        result
    })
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

    let mut next_id = 1u32;
    let mut unwoken = false;
    loop {
        if unwoken && reader.buffer().is_empty() && !more_waiting(stream)? {
            waker.wake();
            unwoken = false;
        }
        let message = read_message(&mut reader)?;
        if message.kind != METHOD_CALL
            || message.text(FIELD_PATH) != Some("/org/freedesktop/Notifications")
        {
            continue;
        }
        unwoken |=
            handle_notification_call(stream, &mut serial, &message, sender, filter, &mut next_id)?;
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
    next_id: &mut u32,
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
            let parsed = (|| -> io::Result<_> {
                let mut body = BodyReader::new(&message.body);
                let app = body.string()?.to_owned();
                let replaces = body.uint()?;
                let _icon = body.string()?;
                let summary = body.string()?.to_owned();
                let notification_body = body.string()?.to_owned();
                Ok((app, replaces, summary, notification_body))
            })();
            let Ok((app, replaces, summary, notification_body)) = parsed else {
                invalid(stream, serial, "Malformed Notify arguments")?;
                return Ok(false);
            };
            let progress = notification_progress(&message.body);
            let id = if replaces == 0 {
                let id = *next_id;
                *next_id = next_id.wrapping_add(1).max(1);
                id
            } else {
                replaces
            };
            let mut queued = false;
            if filter.allows(&app) {
                let _ = sender.send(NotificationEvent::Show {
                    id,
                    app,
                    summary,
                    body: notification_body,
                    progress,
                });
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
            send_notification_closed(stream, serial, id, 3)?;
            Ok(true)
        }
        "GetCapabilities" => {
            let body = string_array_body(&["body"]);
            send_return(stream, serial, message, destination, "as", &body)?;
            Ok(false)
        }
        "GetServerInformation" => {
            let mut body = Vec::new();
            for value in ["Crystal", "Crystal Desktop", "0.1.0", "1.2"] {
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

fn notification_progress(body: &[u8]) -> Option<u8> {
    const KEY: &[u8] = b"\x05\0\0\0value\0";
    for start in 0..=body.len().saturating_sub(KEY.len()) {
        if body.get(start..start + KEY.len()) != Some(KEY) {
            continue;
        }
        let signature = start + KEY.len();
        let kind = *body.get(signature + 1)?;
        if *body.get(signature)? != 1 || *body.get(signature + 2)? != 0 {
            continue;
        }
        let value_offset = align_offset(signature + 3, 4);
        let raw = read_u32(body, value_offset).ok()?;
        let value = match kind {
            b'u' => raw.min(100),
            b'i' => (raw as i32).clamp(0, 100) as u32,
            _ => continue,
        };
        return Some(value as u8);
    }
    None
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

fn send_notification_closed(
    stream: &UnixStream,
    serial: &mut u32,
    id: u32,
    reason: u32,
) -> io::Result<()> {
    let fields = vec![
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
        (
            FIELD_MEMBER,
            's',
            FieldValue::Text("NotificationClosed".into()),
        ),
        (FIELD_SIGNATURE, 'g', FieldValue::Text("uu".into())),
    ];
    let mut body = u32_body(id);
    put_u32(&mut body, 4, reason);
    let mut writer = stream;
    writer.write_all(&encode_message(SIGNAL, *serial, &fields, &body))?;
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
    let body_len = u32::from_le_bytes(fixed[4..8].try_into().unwrap()) as usize;
    let serial = u32::from_le_bytes(fixed[8..12].try_into().unwrap());
    let fields_len = u32::from_le_bytes(fixed[12..16].try_into().unwrap()) as usize;
    if body_len > 16 * 1024 * 1024 || fields_len > 64 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "large D-Bus message",
        ));
    }
    let padded_fields = (fields_len + 7) & !7;
    let mut remainder = vec![0; padded_fields + body_len];
    stream.read_exact(&mut remainder)?;
    let fields = decode_fields(&remainder[..fields_len])?;
    Ok(WireMessage {
        kind: fixed[1],
        serial,
        fields,
        body: remainder[padded_fields..].to_vec(),
    })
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
    let value = bytes.get(offset..offset + 4).ok_or_else(short)?;
    Ok(u32::from_le_bytes(value.try_into().unwrap()))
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
        let (mut serial, mut next_id) = (1, 1);
        let call = |member: &str, body: Vec<u8>| WireMessage {
            kind: METHOD_CALL,
            serial: 7,
            fields: HashMap::from([
                (FIELD_MEMBER, FieldValue::Text(member.into())),
                (FIELD_SENDER, FieldValue::Text(":1.42".into())),
            ]),
            body,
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
                &mut next_id,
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
                &mut next_id,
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
            &mut next_id,
        )
        .unwrap();
        assert!(queued);
        assert!(matches!(
            events.try_recv(),
            Ok(NotificationEvent::Show { id: 1, .. })
        ));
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
    fn extracts_bounded_notification_progress_hint() {
        let mut body = Vec::new();
        align(&mut body, 8);
        put_string(&mut body, "value");
        put_signature(&mut body, "i");
        align(&mut body, 4);
        body.extend(73_i32.to_le_bytes());
        assert_eq!(notification_progress(&body), Some(73));

        let end = body.len() - 4;
        body[end..].copy_from_slice(&250_i32.to_le_bytes());
        assert_eq!(notification_progress(&body), Some(100));
        assert_eq!(notification_progress(b"not a hint"), None);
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
