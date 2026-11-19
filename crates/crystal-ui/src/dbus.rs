//! Minimal D-Bus session-bus wire support used by Crystal's shell services.
use crystal_sys::net::UnixStream;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::sync::mpsc::Sender;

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
struct Message {
    kind: u8,
    serial: u32,
    fields: HashMap<u8, FieldValue>,
    body: Vec<u8>,
}

impl Message {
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

/// Serves `org.freedesktop.Notifications` on a thread. Every event sent to
/// `sender` (and the thread's exit) also wakes `waker`, so the receiving
/// event loop can sleep on it.
pub fn spawn_notification_service(
    sender: Sender<NotificationEvent>,
    waker: std::sync::Arc<crystal_sys::poll::Waker>,
) -> std::thread::JoinHandle<io::Result<()>> {
    std::thread::spawn(move || {
        let result = serve_notifications(&sender, &waker);
        waker.wake();
        result
    })
}

fn serve_notifications(
    sender: &Sender<NotificationEvent>,
    waker: &crystal_sys::poll::Waker,
) -> io::Result<()> {
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS")
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "session bus address is unset"))?;
    let path = session_bus_path(&address)?;
    let mut stream = UnixStream::connect(path)?;
    authenticate(&mut stream)?;
    let mut serial = 1;
    call_and_wait(
        &mut stream,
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
        &mut stream,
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
    loop {
        let message = read_message(&mut stream)?;
        if message.kind != METHOD_CALL
            || message.text(FIELD_PATH) != Some("/org/freedesktop/Notifications")
        {
            continue;
        }
        let destination = message.text(FIELD_SENDER).unwrap_or("");
        match message.text(FIELD_MEMBER).unwrap_or("") {
            "Notify" => {
                let mut body = BodyReader::new(&message.body);
                let _app_name = body.string()?;
                let replaces = body.uint()?;
                let _icon = body.string()?;
                let summary = body.string()?.to_owned();
                let notification_body = body.string()?.to_owned();
                let progress = notification_progress(&message.body);
                let id = if replaces == 0 {
                    let id = next_id;
                    next_id = next_id.wrapping_add(1).max(1);
                    id
                } else {
                    replaces
                };
                let _ = sender.send(NotificationEvent::Show {
                    id,
                    summary,
                    body: notification_body,
                    progress,
                });
                waker.wake();
                send_return(
                    &mut stream,
                    &mut serial,
                    &message,
                    destination,
                    "u",
                    &u32_body(id),
                )?;
            }
            "CloseNotification" => {
                let id = BodyReader::new(&message.body).uint()?;
                let _ = sender.send(NotificationEvent::Close { id });
                waker.wake();
                send_return(&mut stream, &mut serial, &message, destination, "", &[])?;
                send_notification_closed(&mut stream, &mut serial, id, 3)?;
            }
            "GetCapabilities" => {
                let body = string_array_body(&["body"]);
                send_return(&mut stream, &mut serial, &message, destination, "as", &body)?;
            }
            "GetServerInformation" => {
                let mut body = Vec::new();
                for value in ["Crystal", "Crystal Desktop", "0.1.0", "1.2"] {
                    put_string(&mut body, value);
                }
                send_return(
                    &mut stream,
                    &mut serial,
                    &message,
                    destination,
                    "ssss",
                    &body,
                )?;
            }
            _ => send_error(
                &mut stream,
                &mut serial,
                &message,
                destination,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "Unknown notification method",
            )?,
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
    stream: &mut UnixStream,
    serial: &mut u32,
    path: &str,
    interface: &str,
    member: &str,
    destination: &str,
    signature: &str,
    body: &[u8],
) -> io::Result<Message> {
    let call_serial = *serial;
    let fields = vec![
        (FIELD_PATH, 'o', FieldValue::Text(path.into())),
        (FIELD_INTERFACE, 's', FieldValue::Text(interface.into())),
        (FIELD_MEMBER, 's', FieldValue::Text(member.into())),
        (FIELD_DESTINATION, 's', FieldValue::Text(destination.into())),
        (FIELD_SIGNATURE, 'g', FieldValue::Text(signature.into())),
    ];
    stream.write_all(&encode_message(METHOD_CALL, call_serial, &fields, body))?;
    *serial = serial.wrapping_add(1).max(1);
    loop {
        let reply = read_message(stream)?;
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
    stream: &mut UnixStream,
    serial: &mut u32,
    request: &Message,
    destination: &str,
    signature: &str,
    body: &[u8],
) -> io::Result<()> {
    let fields = vec![
        (FIELD_REPLY_SERIAL, 'u', FieldValue::Uint(request.serial)),
        (FIELD_DESTINATION, 's', FieldValue::Text(destination.into())),
        (FIELD_SIGNATURE, 'g', FieldValue::Text(signature.into())),
    ];
    stream.write_all(&encode_message(METHOD_RETURN, *serial, &fields, body))?;
    *serial = serial.wrapping_add(1).max(1);
    Ok(())
}

fn send_error(
    stream: &mut UnixStream,
    serial: &mut u32,
    request: &Message,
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
    stream.write_all(&encode_message(ERROR, *serial, &fields, &body))?;
    *serial = serial.wrapping_add(1).max(1);
    Ok(())
}

fn send_notification_closed(
    stream: &mut UnixStream,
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
    stream.write_all(&encode_message(SIGNAL, *serial, &fields, &body))?;
    *serial = serial.wrapping_add(1).max(1);
    Ok(())
}

fn authenticate(stream: &mut UnixStream) -> io::Result<()> {
    let uid = crystal_sys::process::user_id().to_string();
    let encoded = uid
        .bytes()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    stream.write_all(format!("\0AUTH EXTERNAL {encoded}\r\n").as_bytes())?;
    let response = read_auth_line(stream)?;
    if !response.starts_with("OK ") {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("D-Bus authentication failed: {response}"),
        ));
    }
    stream.write_all(b"BEGIN\r\n")
}

fn read_auth_line(stream: &mut UnixStream) -> io::Result<String> {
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

fn read_message(stream: &mut impl Read) -> io::Result<Message> {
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
    Ok(Message {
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
