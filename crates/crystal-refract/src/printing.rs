//! Printers & Scanners: CUPS printers, their queue, finding and adding
//! printers, and SANE scanners.
//!
//! Refract speaks IPP (RFC 8010) to `cupsd` over its local socket
//! (`/run/cups/cups.sock`, or `$CUPS_SERVER`), with HTTP/1.1 written by
//! hand: no libcups and no helper processes. New printers use CUPS's
//! driverless IPP Everywhere support (`ppd-name everywhere`), which covers
//! nearly every network and USB printer sold since 2010. Administrator
//! operations authenticate with `PeerCred` (the socket proves who we are;
//! CUPS accepts it for members of its system group). When CUPS still wants
//! a password, the change goes through cups-pk-helper
//! (`org.opensuse.CupsPkHelper.Mechanism`), whose Polkit actions the
//! shell's agent asks for; Refract never sends a password. Scanners go through SANE's
//! `scanimage`. Nothing is polled: while the page is open it holds an IPP
//! subscription with CUPS's D-Bus notifier (`notify-recipient-uri dbus://`)
//! and rereads the printers and queue when `org.cups.cupsd.Notifier`
//! signals a change, so a printing document's state follows along. The
//! subscription's lease is renewed shortly before it ends and cancelled
//! when the page closes; if Refract dies, CUPS drops it when the lease runs
//! out.

use crate::admin::{self, Task};
use crystal_sys::fd::BorrowedFd;
use crystal_sys::net::UnixStream;
use crystal_ui::dbus::{Bus, BusKind, Value};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const SOCKET: &str = "/run/cups/cups.sock";
const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// Largest IPP response read; a printer list is a few kilobytes.
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
pub const MAX_PRINTERS: usize = 32;
pub const MAX_JOBS: usize = 32;
pub const MAX_DEVICES: usize = 24;
pub const MAX_SCANNERS: usize = 8;

// Operations (RFC 8011, CUPS Implementation of IPP).
const PRINT_JOB: u16 = 0x0002;
const CANCEL_JOB: u16 = 0x0008;
const GET_JOBS: u16 = 0x000a;
const PAUSE_PRINTER: u16 = 0x0010;
const RESUME_PRINTER: u16 = 0x0011;
const CUPS_GET_DEFAULT: u16 = 0x4001;
const CUPS_GET_PRINTERS: u16 = 0x4002;
const CUPS_ADD_MODIFY_PRINTER: u16 = 0x4003;
const CUPS_DELETE_PRINTER: u16 = 0x4004;
const CUPS_SET_DEFAULT: u16 = 0x400a;
const CUPS_GET_DEVICES: u16 = 0x400b;
const CUPS_ACCEPT_JOBS: u16 = 0x4008;
// Event notifications (RFC 3995).
const CREATE_PRINTER_SUBSCRIPTIONS: u16 = 0x0016;
const RENEW_SUBSCRIPTION: u16 = 0x001a;
const CANCEL_SUBSCRIPTION: u16 = 0x001b;

// Delimiter and value tags.
const OPERATION_GROUP: u8 = 0x01;
const JOB_GROUP: u8 = 0x02;
const END_OF_ATTRIBUTES: u8 = 0x03;
const PRINTER_GROUP: u8 = 0x04;
const SUBSCRIPTION_GROUP: u8 = 0x06;
const INTEGER: u8 = 0x21;
const BOOLEAN: u8 = 0x22;
const ENUM: u8 = 0x23;
const TEXT: u8 = 0x41;
const NAME: u8 = 0x42;
const KEYWORD: u8 = 0x44;
const URI: u8 = 0x45;
const CHARSET: u8 = 0x47;
const LANGUAGE: u8 = 0x48;
const MIME_TYPE: u8 = 0x49;

/// One IPP attribute value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IppValue {
    Integer(i32),
    Boolean(bool),
    Text(String),
    Other,
}

impl IppValue {
    fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    fn integer(&self) -> Option<i32> {
        match self {
            Self::Integer(value) => Some(*value),
            _ => None,
        }
    }
}

/// An attribute group from a response (one printer, job, or device).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Group {
    pub tag: u8,
    pub attributes: Vec<(String, Vec<IppValue>)>,
}

impl Group {
    fn get(&self, name: &str) -> Option<&IppValue> {
        self.attributes
            .iter()
            .find(|(key, _)| key == name)
            .and_then(|(_, values)| values.first())
    }

    fn text(&self, name: &str) -> String {
        self.get(name)
            .and_then(IppValue::text)
            .unwrap_or_default()
            .to_owned()
    }

    fn integer(&self, name: &str) -> Option<i32> {
        self.get(name).and_then(IppValue::integer)
    }
}

/// An IPP request under construction.
pub struct Request {
    bytes: Vec<u8>,
    group: u8,
}

impl Request {
    pub fn new(operation: u16, request_id: u32) -> Self {
        let mut bytes = vec![2, 0];
        bytes.extend_from_slice(&operation.to_be_bytes());
        bytes.extend_from_slice(&request_id.to_be_bytes());
        let mut request = Self { bytes, group: 0 };
        request.group(OPERATION_GROUP);
        request.attr(CHARSET, "attributes-charset", b"utf-8");
        request.attr(LANGUAGE, "attributes-natural-language", b"en");
        request
    }

    fn group(&mut self, tag: u8) {
        if self.group != tag {
            self.bytes.push(tag);
            self.group = tag;
        }
    }

    fn attr(&mut self, tag: u8, name: &str, value: &[u8]) -> &mut Self {
        self.bytes.push(tag);
        self.bytes
            .extend_from_slice(&(name.len() as u16).to_be_bytes());
        self.bytes.extend_from_slice(name.as_bytes());
        self.bytes
            .extend_from_slice(&(value.len().min(u16::MAX as usize) as u16).to_be_bytes());
        self.bytes
            .extend_from_slice(&value[..value.len().min(u16::MAX as usize)]);
        self
    }

    fn text(&mut self, tag: u8, name: &str, value: &str) -> &mut Self {
        self.attr(tag, name, value.as_bytes())
    }

    fn integer(&mut self, tag: u8, name: &str, value: i32) -> &mut Self {
        self.attr(tag, name, &value.to_be_bytes())
    }

    fn boolean(&mut self, name: &str, value: bool) -> &mut Self {
        self.attr(BOOLEAN, name, &[u8::from(value)])
    }

    /// A multi-valued keyword attribute (`requested-attributes`).
    fn keywords(&mut self, name: &str, values: &[&str]) -> &mut Self {
        for (index, value) in values.iter().enumerate() {
            self.attr(
                KEYWORD,
                if index == 0 { name } else { "" },
                value.as_bytes(),
            );
        }
        self
    }

    pub fn finish(mut self, data: &[u8]) -> Vec<u8> {
        self.bytes.push(END_OF_ATTRIBUTES);
        self.bytes.extend_from_slice(data);
        self.bytes
    }
}

/// A decoded IPP response: its status and attribute groups.
#[derive(Debug, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub groups: Vec<Group>,
}

impl Response {
    pub fn ok(&self) -> bool {
        self.status < 0x0100
    }

    fn groups(&self, tag: u8) -> impl Iterator<Item = &Group> {
        self.groups.iter().filter(move |group| group.tag == tag)
    }

    /// The server's explanation (`status-message`), else the status code.
    fn message(&self) -> String {
        self.groups(OPERATION_GROUP)
            .map(|group| group.text("status-message"))
            .find(|message| !message.is_empty())
            .unwrap_or_else(|| format!("CUPS refused (status 0x{:04x})", self.status))
    }
}

pub fn decode(bytes: &[u8]) -> io::Result<Response> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "malformed IPP response");
    if bytes.len() < 8 {
        return Err(bad());
    }
    let status = u16::from_be_bytes([bytes[2], bytes[3]]);
    let mut groups: Vec<Group> = Vec::new();
    let mut at = 8;
    let take = |at: &mut usize, len: usize| -> io::Result<&[u8]> {
        let slice = bytes.get(*at..*at + len).ok_or_else(bad)?;
        *at += len;
        Ok(slice)
    };
    loop {
        let tag = *take(&mut at, 1)?.first().ok_or_else(bad)?;
        if tag == END_OF_ATTRIBUTES {
            break;
        }
        if tag < 0x10 {
            groups.push(Group {
                tag,
                attributes: Vec::new(),
            });
            continue;
        }
        let name_len = usize::from(u16::from_be_bytes(take(&mut at, 2)?.try_into().unwrap()));
        let name = String::from_utf8_lossy(take(&mut at, name_len)?).into_owned();
        let value_len = usize::from(u16::from_be_bytes(take(&mut at, 2)?.try_into().unwrap()));
        let raw = take(&mut at, value_len)?;
        let value = match tag {
            INTEGER | ENUM if raw.len() == 4 => {
                IppValue::Integer(i32::from_be_bytes(raw.try_into().unwrap()))
            }
            BOOLEAN if raw.len() == 1 => IppValue::Boolean(raw[0] != 0),
            0x40..=0x4f => IppValue::Text(String::from_utf8_lossy(raw).into_owned()),
            _ => IppValue::Other,
        };
        let group = groups.last_mut().ok_or_else(bad)?;
        if name.is_empty() {
            if let Some((_, values)) = group.attributes.last_mut() {
                values.push(value);
            }
        } else if group.attributes.len() < 256 {
            group.attributes.push((name, vec![value]));
        }
    }
    Ok(Response { status, groups })
}

/// How an administrator operation proves who asks.
#[derive(Clone, Copy)]
enum Auth<'a> {
    None,
    PeerCred(&'a str),
}

/// An HTTP reply: its status code, the `WWW-Authenticate` header, and body.
struct HttpReply {
    code: u16,
    authenticate: String,
    body: Vec<u8>,
}

fn socket_path() -> PathBuf {
    std::env::var_os("CUPS_SERVER")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .unwrap_or_else(|| PathBuf::from(SOCKET))
}

pub fn cups_available() -> bool {
    socket_path().exists()
}

/// Decodes a `Transfer-Encoding: chunked` body.
fn dechunk(mut body: &[u8]) -> io::Result<Vec<u8>> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "malformed chunked body");
    let mut out = Vec::new();
    loop {
        let line_end = body.windows(2).position(|w| w == b"\r\n").ok_or_else(bad)?;
        let size_text = std::str::from_utf8(&body[..line_end]).map_err(|_| bad())?;
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| bad())?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        out.extend_from_slice(body.get(..size).ok_or_else(bad)?);
        body = body.get(size + 2..).ok_or_else(bad)?;
        if out.len() > MAX_RESPONSE {
            return Err(bad());
        }
    }
}

fn parse_http(raw: &[u8]) -> io::Result<HttpReply> {
    let bad = || io::Error::new(io::ErrorKind::InvalidData, "malformed HTTP reply");
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(bad)?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let mut lines = head.split("\r\n");
    let code = lines
        .next()
        .and_then(|status| status.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or_else(bad)?;
    let (mut chunked, mut authenticate) = (false, String::new());
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("transfer-encoding") {
            chunked = value.eq_ignore_ascii_case("chunked");
        } else if name.eq_ignore_ascii_case("www-authenticate") {
            authenticate = value.to_owned();
        }
    }
    let body = &raw[split + 4..];
    Ok(HttpReply {
        code,
        authenticate,
        body: if chunked {
            dechunk(body)?
        } else {
            body.to_vec()
        },
    })
}

fn post(resource: &str, body: &[u8], auth: Auth<'_>) -> io::Result<HttpReply> {
    let mut stream = UnixStream::connect(socket_path())
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "CUPS is not running"))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let authorization = match auth {
        Auth::None => String::new(),
        Auth::PeerCred(user) => format!("Authorization: PeerCred {user}\r\n"),
    };
    let head = format!(
        "POST {resource} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\n\
         Content-Length: {}\r\nConnection: close\r\n{authorization}\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    let mut raw = Vec::new();
    (&mut stream)
        .take(MAX_RESPONSE as u64)
        .read_to_end(&mut raw)?;
    parse_http(&raw)
}

/// Sends one IPP request. Administrator operations retry with PeerCred
/// when CUPS asks for authentication; if it still refuses, the caller goes
/// through Polkit ([`Failure::NeedsAdmin`]).
fn ipp(resource: &str, body: &[u8], user: &str) -> Result<Response, Failure> {
    let mut reply = post(resource, body, Auth::None).map_err(Failure::from)?;
    if reply.code == 401 && reply.authenticate.contains("PeerCred") {
        reply = post(resource, body, Auth::PeerCred(user)).map_err(Failure::from)?;
    }
    if matches!(reply.code, 401 | 403) {
        return Err(Failure::NeedsAdmin);
    }
    if reply.code != 200 {
        return Err(Failure::Message(format!(
            "CUPS answered HTTP {}",
            reply.code
        )));
    }
    let response = decode(&reply.body).map_err(Failure::from)?;
    if response.ok() {
        Ok(response)
    } else {
        Err(Failure::Message(response.message()))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// CUPS wants an administrator: go through cups-pk-helper.
    NeedsAdmin,
    Message(String),
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Message(error.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrinterState {
    Idle,
    Printing,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Printer {
    pub name: String,
    pub info: String,
    pub model: String,
    pub state: PrinterState,
    pub message: String,
    pub accepting: bool,
    pub default: bool,
}

impl Printer {
    pub fn label(&self) -> &str {
        if self.info.is_empty() {
            &self.name
        } else {
            &self.info
        }
    }

    pub fn summary(&self) -> String {
        let state = match self.state {
            PrinterState::Idle => "Ready",
            PrinterState::Printing => "Printing",
            PrinterState::Stopped => "Paused",
        };
        let mut parts = vec![state.to_owned()];
        if self.default {
            parts.push("Default".into());
        }
        if !self.message.is_empty() && self.state != PrinterState::Idle {
            parts.push(self.message.chars().take(60).collect());
        } else if !self.model.is_empty() {
            parts.push(self.model.clone());
        }
        parts.join(" · ")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub id: i32,
    pub name: String,
    pub printer: String,
    pub state: String,
}

/// A printer CUPS found that is not set up yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub uri: String,
    pub info: String,
    pub model: String,
}

impl Device {
    /// A queue name from the device's description: letters, digits, and
    /// `_`, as CUPS allows.
    pub fn queue_name(&self) -> String {
        queue_name(if self.info.is_empty() {
            &self.model
        } else {
            &self.info
        })
    }
}

pub fn queue_name(label: &str) -> String {
    let mut name: String = label
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .take(64)
        .collect();
    while name.contains("__") {
        name = name.replace("__", "_");
    }
    let name = name.trim_matches('_');
    if name.is_empty() {
        "Printer".into()
    } else {
        name.to_owned()
    }
}

pub fn parse_printers(response: &Response, default: &str) -> Vec<Printer> {
    response
        .groups(PRINTER_GROUP)
        .map(|group| {
            let name = group.text("printer-name");
            Printer {
                default: name == default,
                info: group.text("printer-info"),
                model: group.text("printer-make-and-model"),
                state: match group.integer("printer-state") {
                    Some(4) => PrinterState::Printing,
                    Some(5) => PrinterState::Stopped,
                    _ => PrinterState::Idle,
                },
                message: group.text("printer-state-message"),
                accepting: !matches!(
                    group.get("printer-is-accepting-jobs"),
                    Some(IppValue::Boolean(false))
                ),
                name,
            }
        })
        .filter(|printer| !printer.name.is_empty())
        .take(MAX_PRINTERS)
        .collect()
}

pub fn parse_jobs(response: &Response) -> Vec<Job> {
    response
        .groups(JOB_GROUP)
        .filter_map(|group| {
            let printer = group.text("job-printer-uri");
            Some(Job {
                id: group.integer("job-id")?,
                name: group.text("job-name"),
                printer: printer.rsplit('/').next().unwrap_or_default().to_owned(),
                state: match group.integer("job-state") {
                    Some(3) => "Waiting",
                    Some(4) => "Held",
                    Some(5) => "Printing",
                    Some(6) => "Stopped",
                    _ => "Queued",
                }
                .into(),
            })
        })
        .take(MAX_JOBS)
        .collect()
}

pub fn parse_devices(response: &Response) -> Vec<Device> {
    response
        .groups(PRINTER_GROUP)
        .filter(|group| {
            group.text("device-class") == "network"
                || !group
                    .text("device-make-and-model")
                    .eq_ignore_ascii_case("unknown")
        })
        .map(|group| Device {
            uri: group.text("device-uri"),
            info: group.text("device-info"),
            model: group.text("device-make-and-model"),
        })
        // Driverless printers (IPP Everywhere, AirPrint) and USB printers;
        // bare backends such as `socket` or `lpd` without a host are skipped.
        .filter(|device| device.uri.contains(':') && device.uri.contains("/"))
        .take(MAX_DEVICES)
        .collect()
}

fn user() -> String {
    crystal_sys::auth::current_username().unwrap_or_else(|_| "root".into())
}

fn printer_uri(name: &str) -> String {
    format!("ipp://localhost/printers/{name}")
}

/// Reads printers, the default, and the unfinished jobs.
fn read_cups() -> Result<(Vec<Printer>, Vec<Job>), String> {
    let user = user();
    let ask = |request: Request| -> Result<Response, String> {
        ipp("/", &request.finish(&[]), &user).map_err(|failure| match failure {
            Failure::Message(message) => message,
            Failure::NeedsAdmin => "CUPS refused to list printers".into(),
        })
    };
    let default = ask(Request::new(CUPS_GET_DEFAULT, 1))
        .ok()
        .and_then(|response| {
            response
                .groups(PRINTER_GROUP)
                .next()
                .map(|group| group.text("printer-name"))
        })
        .unwrap_or_default();
    let mut request = Request::new(CUPS_GET_PRINTERS, 2);
    request.keywords(
        "requested-attributes",
        &[
            "printer-name",
            "printer-info",
            "printer-make-and-model",
            "printer-state",
            "printer-state-message",
            "printer-is-accepting-jobs",
        ],
    );
    let printers = match ask(request) {
        Ok(response) => parse_printers(&response, &default),
        // CUPS answers "not found" when no printer is set up.
        Err(message) if message.to_lowercase().contains("no destinations") => Vec::new(),
        Err(message) => return Err(message),
    };
    let mut request = Request::new(GET_JOBS, 3);
    request
        .text(URI, "printer-uri", "ipp://localhost/")
        .text(NAME, "requesting-user-name", &user)
        .text(KEYWORD, "which-jobs", "not-completed")
        .keywords(
            "requested-attributes",
            &["job-id", "job-name", "job-state", "job-printer-uri"],
        );
    let jobs = ask(request)
        .map(|response| parse_jobs(&response))
        .unwrap_or_default();
    Ok((printers, jobs))
}

/// CUPS's D-Bus notifier: one signal per event, on the system bus.
const NOTIFIER: &str = "org.cups.cupsd.Notifier";
/// The events that change what the page shows.
const NOTIFY_EVENTS: [&str; 7] = [
    "job-created",
    "job-completed",
    "job-state-changed",
    "printer-added",
    "printer-deleted",
    "printer-modified",
    "printer-state-changed",
];
/// How long a subscription lives unless renewed; renewed a minute early.
const LEASE_SECONDS: i32 = 3600;
const RENEW_EARLY: Duration = Duration::from_secs(60);

/// Asks CUPS to signal changes on D-Bus for the next [`LEASE_SECONDS`];
/// answers the subscription id.
fn subscribe(user: &str) -> Result<i32, Failure> {
    let mut request = Request::new(CREATE_PRINTER_SUBSCRIPTIONS, 5);
    request
        .text(URI, "printer-uri", "ipp://localhost/")
        .text(NAME, "requesting-user-name", user);
    request.group(SUBSCRIPTION_GROUP);
    request
        .text(URI, "notify-recipient-uri", "dbus://")
        .keywords("notify-events", &NOTIFY_EVENTS)
        .integer(INTEGER, "notify-lease-duration", LEASE_SECONDS);
    let response = ipp("/", &request.finish(&[]), user)?;
    parse_subscription(&response)
        .ok_or_else(|| Failure::Message("CUPS did not answer a subscription".into()))
}

/// The id in a Create-Printer-Subscriptions response.
pub fn parse_subscription(response: &Response) -> Option<i32> {
    response
        .groups(SUBSCRIPTION_GROUP)
        .find_map(|group| group.integer("notify-subscription-id"))
}

/// Renews or cancels subscription `id`.
fn subscription_request(operation: u16, id: i32, user: &str) -> Vec<u8> {
    let mut request = Request::new(operation, 6);
    request
        .text(URI, "printer-uri", "ipp://localhost/")
        .text(NAME, "requesting-user-name", user)
        .integer(INTEGER, "notify-subscription-id", id);
    if operation == RENEW_SUBSCRIPTION {
        request.group(SUBSCRIPTION_GROUP);
        request.integer(INTEGER, "notify-lease-duration", LEASE_SECONDS);
    }
    request.finish(&[])
}

/// Keeps subscription `id` for another lease, or makes a new one when CUPS
/// forgot it.
fn renew(id: i32, user: &str) -> Option<i32> {
    ipp(
        "/",
        &subscription_request(RENEW_SUBSCRIPTION, id, user),
        user,
    )
    .map(|_| id)
    .or_else(|_| subscribe(user))
    .ok()
}

/// What the loader does with the change subscription.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Lease {
    /// No system bus to hear signals on: do not subscribe.
    Off,
    /// Subscribe (again).
    New,
    Keep(i32),
    Renew(i32),
}

/// Asks CUPS's backends for printers (DNS-SD, USB). Slow by nature: the
/// network search waits `timeout` seconds.
fn find_devices() -> Result<Vec<Device>, Failure> {
    let mut request = Request::new(CUPS_GET_DEVICES, 4);
    request
        .integer(INTEGER, "timeout", 8)
        .keywords("exclude-schemes", &EXCLUDED_SCHEMES);
    let response = ipp("/admin/", &request.finish(&[]), &user())?;
    Ok(parse_devices(&response))
}

const EXCLUDED_SCHEMES: [&str; 4] = ["cups-pdf", "parallel", "serial", "beh"];
const PK_HELPER: &str = "org.opensuse.CupsPkHelper.Mechanism";
/// Polkit may wait for the person to type a password.
const PK_TIMEOUT: Duration = Duration::from_secs(120);

/// Runs one cups-pk-helper method; every method answers an error string,
/// empty on success.
fn pk_call(bus: &mut Bus, method: &str, args: &[Value]) -> Result<Vec<Value>, String> {
    let reply = bus
        .call_wait(PK_HELPER, "/", PK_HELPER, method, args, PK_TIMEOUT)
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => {
                "Changing printers needs cups-pk-helper, or membership of CUPS's admin group"
                    .to_owned()
            }
            io::ErrorKind::PermissionDenied => {
                "Your account may not change printers on this computer".to_owned()
            }
            _ => error.to_string(),
        })?;
    match reply.args.first().and_then(Value::as_str) {
        Some(error) if !error.is_empty() => Err(error.chars().take(200).collect()),
        _ => Ok(reply.args),
    }
}

/// Parses `DevicesGet`'s `a{ss}`: `device-uri:0`, `device-info:0`, ….
pub fn pk_devices(map: &Value) -> Vec<Device> {
    let field = |key: &str, index: usize| {
        map.get(&format!("{key}:{index}"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let mut devices = Vec::new();
    for index in 0..64 {
        let uri = field("device-uri", index);
        if uri.is_empty() {
            break;
        }
        let model = field("device-make-and-model", index);
        let network = field("device-class", index) == "network";
        if (network || !model.eq_ignore_ascii_case("unknown"))
            && uri.contains(':')
            && uri.contains('/')
            && devices.len() < MAX_DEVICES
        {
            devices.push(Device {
                uri,
                info: field("device-info", index),
                model,
            });
        }
    }
    devices
}

/// The same change through cups-pk-helper, which asks Polkit.
fn via_polkit(action: &Action) -> Result<Option<Vec<Device>>, String> {
    let mut bus = Bus::open(BusKind::System).map_err(|e| e.to_string())?;
    let bus = &mut bus;
    match action {
        Action::FindDevices => {
            let schemes = |items: &[&str]| Value::Array {
                item: "s".into(),
                items: items.iter().map(|s| Value::str(*s)).collect(),
            };
            let reply = pk_call(
                bus,
                "DevicesGet",
                &[
                    Value::I32(8),
                    Value::I32(0),
                    schemes(&[]),
                    schemes(&EXCLUDED_SCHEMES),
                ],
            )?;
            return Ok(Some(reply.get(1).map(pk_devices).unwrap_or_default()));
        }
        Action::Add { name, uri, info } => {
            pk_call(
                bus,
                "PrinterAdd",
                &[
                    Value::str(name),
                    Value::str(uri),
                    Value::str("everywhere"),
                    Value::str(info),
                    Value::str(""),
                ],
            )?;
            pk_call(
                bus,
                "PrinterSetEnabled",
                &[Value::str(name), Value::Bool(true)],
            )?;
            pk_call(
                bus,
                "PrinterSetAcceptJobs",
                &[Value::str(name), Value::Bool(true), Value::str("")],
            )?;
        }
        Action::Remove(name) => {
            pk_call(bus, "PrinterDelete", &[Value::str(name)])?;
        }
        Action::SetDefault(name) => {
            pk_call(bus, "PrinterSetDefault", &[Value::str(name)])?;
        }
        Action::Pause(name) | Action::Resume(name) => {
            let enabled = matches!(action, Action::Resume(_));
            pk_call(
                bus,
                "PrinterSetEnabled",
                &[Value::str(name), Value::Bool(enabled)],
            )?;
        }
        Action::Cancel(id) => {
            pk_call(
                bus,
                "JobCancelPurge",
                &[Value::I32(*id), Value::Bool(false)],
            )?;
        }
        Action::TestPage(_) | Action::Scan(_) => {
            return Err("CUPS refused to print the test page".into());
        }
    }
    Ok(None)
}

/// A change to printing.
#[derive(Clone)]
pub enum Action {
    Add {
        name: String,
        uri: String,
        info: String,
    },
    Remove(String),
    SetDefault(String),
    Pause(String),
    Resume(String),
    Cancel(i32),
    TestPage(String),
    FindDevices,
    /// Scans one page from scanner `device` into the Pictures folder.
    Scan(String),
}

impl Action {
    fn done(&self) -> String {
        match self {
            Self::Add { info, .. } => format!("Added {info}."),
            Self::Remove(name) => format!("Removed {name}."),
            Self::SetDefault(name) => format!("{name} is the default printer."),
            Self::Pause(name) => format!("Paused {name}."),
            Self::Resume(name) => format!("{name} is printing again."),
            Self::Cancel(_) => "Cancelled the document.".into(),
            Self::TestPage(name) => format!("Sent a test page to {name}."),
            Self::FindDevices | Self::Scan(_) => String::new(),
        }
    }
}

pub enum ActionResult {
    Done(String),
    Devices(Vec<Device>),
    Failed(String),
}

const TEST_PAGE: &str = "Crystal test page\n\n\
    If you can read this, your printer is set up and Crystal can print to it.\n";

fn run_action(action: Action) -> ActionResult {
    let user = user();
    let result = match &action {
        Action::FindDevices => {
            return match find_devices() {
                Ok(devices) => ActionResult::Devices(devices),
                Err(Failure::NeedsAdmin) => match via_polkit(&action) {
                    Ok(devices) => ActionResult::Devices(devices.unwrap_or_default()),
                    Err(message) => ActionResult::Failed(message),
                },
                Err(Failure::Message(message)) => ActionResult::Failed(message),
            };
        }
        Action::Scan(device) => {
            return match scan(device) {
                Ok(path) => ActionResult::Done(format!("Saved the scan as {}.", path.display())),
                Err(message) => ActionResult::Failed(message),
            };
        }
        Action::Add { name, uri, info } => {
            let mut request = Request::new(CUPS_ADD_MODIFY_PRINTER, 10);
            request
                .text(URI, "printer-uri", &printer_uri(name))
                .text(NAME, "requesting-user-name", &user)
                .text(NAME, "ppd-name", "everywhere");
            request.group(PRINTER_GROUP);
            request
                .text(URI, "device-uri", uri)
                .text(TEXT, "printer-info", info)
                .boolean("printer-is-accepting-jobs", true)
                .integer(ENUM, "printer-state", 3);
            ipp("/admin/", &request.finish(&[]), &user).and_then(|_| {
                let mut accept = Request::new(CUPS_ACCEPT_JOBS, 11);
                accept.text(URI, "printer-uri", &printer_uri(name)).text(
                    NAME,
                    "requesting-user-name",
                    &user,
                );
                ipp("/admin/", &accept.finish(&[]), &user)
            })
        }
        Action::Remove(name) | Action::SetDefault(name) => {
            let operation = if matches!(action, Action::Remove(_)) {
                CUPS_DELETE_PRINTER
            } else {
                CUPS_SET_DEFAULT
            };
            let mut request = Request::new(operation, 12);
            request.text(URI, "printer-uri", &printer_uri(name)).text(
                NAME,
                "requesting-user-name",
                &user,
            );
            ipp("/admin/", &request.finish(&[]), &user)
        }
        Action::Pause(name) | Action::Resume(name) => {
            let operation = if matches!(action, Action::Pause(_)) {
                PAUSE_PRINTER
            } else {
                RESUME_PRINTER
            };
            let mut request = Request::new(operation, 13);
            request.text(URI, "printer-uri", &printer_uri(name)).text(
                NAME,
                "requesting-user-name",
                &user,
            );
            ipp("/admin/", &request.finish(&[]), &user)
        }
        Action::Cancel(id) => {
            let mut request = Request::new(CANCEL_JOB, 14);
            request
                .text(URI, "job-uri", &format!("ipp://localhost/jobs/{id}"))
                .text(NAME, "requesting-user-name", &user);
            ipp("/jobs/", &request.finish(&[]), &user)
        }
        Action::TestPage(name) => {
            let mut request = Request::new(PRINT_JOB, 15);
            request
                .text(URI, "printer-uri", &printer_uri(name))
                .text(NAME, "requesting-user-name", &user)
                .text(NAME, "job-name", "Crystal test page")
                .text(MIME_TYPE, "document-format", "text/plain");
            ipp(
                &format!("/printers/{name}"),
                &request.finish(TEST_PAGE.as_bytes()),
                &user,
            )
        }
    };
    match result {
        Ok(_) => ActionResult::Done(action.done()),
        Err(Failure::NeedsAdmin) => match via_polkit(&action) {
            Ok(_) => ActionResult::Done(action.done()),
            Err(message) => ActionResult::Failed(message),
        },
        Err(Failure::Message(message)) => ActionResult::Failed(message),
    }
}

/// A SANE scanner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Scanner {
    pub device: String,
    pub label: String,
}

/// Parses `scanimage -f '%d\t%v %m\n'` output.
pub fn parse_scanners(output: &str) -> Vec<Scanner> {
    output
        .lines()
        .filter_map(|line| {
            let (device, label) = line.split_once('\t')?;
            (!device.is_empty()).then(|| Scanner {
                device: device.to_owned(),
                label: label.trim().to_owned(),
            })
        })
        .take(MAX_SCANNERS)
        .collect()
}

fn read_scanners() -> Result<Vec<Scanner>, String> {
    match admin::run("scanimage", &["-f", "%d\t%v %m\n"]) {
        Ok((0, stdout, _)) => Ok(parse_scanners(&stdout)),
        Ok((_, _, stderr)) => Err(stderr),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err("Install SANE (scanimage) to use scanners".into())
        }
        Err(error) => Err(error.to_string()),
    }
}

/// Scans one page at 300 dpi into `~/Pictures/Scan YYYY-MM-DD HH.MM.SS.png`.
fn scan(device: &str) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("no home")?;
    let pictures = crystal_ui::userdirs::load(&home)
        .into_iter()
        .find(|(dir, _)| *dir == crystal_ui::userdirs::UserDir::Pictures)
        .map_or_else(|| home.join("Pictures"), |(_, path)| path);
    std::fs::create_dir_all(&pictures).map_err(|e| e.to_string())?;
    let stamp = crystal_sys::time::local_time().map_or_else(
        || "scan".to_owned(),
        |t| {
            format!(
                "{:04}-{:02}-{:02} {:02}.{:02}.{:02}",
                t.year, t.month, t.day, t.hour, t.minute, t.second
            )
        },
    );
    let path = pictures.join(format!("Scan {stamp}.png"));
    let target = path.to_str().ok_or("invalid path")?;
    match admin::run(
        "scanimage",
        &[
            "-d",
            device,
            "--format=png",
            "--resolution",
            "300",
            "-o",
            target,
        ],
    ) {
        Ok((0, _, _)) => Ok(path),
        Ok((_, _, stderr)) => {
            let _ = std::fs::remove_file(&path);
            Err(if stderr.is_empty() {
                "The scanner did not answer".into()
            } else {
                stderr
            })
        }
        Err(error) => Err(error.to_string()),
    }
}

pub struct Snapshot {
    pub printers: Result<Vec<Printer>, String>,
    pub jobs: Vec<Job>,
    pub scanners: Result<Vec<Scanner>, String>,
    /// The change subscription CUPS holds for the page.
    subscription: Option<i32>,
}

/// Reads CUPS, and SANE unless `scanners` carries the last answer.
/// Subscribes before reading, so no change falls between the two.
fn read_snapshot(lease: Lease, scanners: Option<Result<Vec<Scanner>, String>>) -> Snapshot {
    let available = cups_available();
    let subscription = match lease {
        _ if !available => None,
        Lease::Off => None,
        Lease::Keep(id) => Some(id),
        Lease::Renew(id) => renew(id, &user()),
        Lease::New => subscribe(&user()).ok(),
    };
    let (printers, jobs) = if available {
        match read_cups() {
            Ok((printers, jobs)) => (Ok(printers), jobs),
            Err(error) => (Err(error), Vec::new()),
        }
    } else {
        (
            Err("Install CUPS and start cups.socket to print".into()),
            Vec::new(),
        )
    };
    Snapshot {
        printers,
        jobs,
        scanners: scanners.unwrap_or_else(read_scanners),
        subscription,
    }
}

/// The Printers page's live state.
pub struct Printing {
    pub snapshot: Option<Snapshot>,
    loader: Option<Task<Snapshot>>,
    job: Option<Task<ActionResult>>,
    /// The system bus, for CUPS's change signals.
    bus: Option<Bus>,
    subscription: Option<i32>,
    /// When the subscription's lease is renewed.
    renew_at: Option<Instant>,
    renew_due: bool,
    /// A read asked for while one runs, and whether it includes scanners.
    queued: Option<bool>,
    /// Printers found by [`Action::FindDevices`], while the Add dialog is up.
    pub devices: Option<Vec<Device>>,
    pub searching: bool,
    pub status: Option<String>,
}

impl Printing {
    pub fn open() -> Self {
        let bus = cups_available()
            .then(|| Bus::open(BusKind::System).ok())
            .flatten()
            .and_then(|mut bus| {
                bus.add_match(&format!("type='signal',interface='{NOTIFIER}'"))
                    .ok()?;
                Some(bus)
            });
        let mut this = Self {
            snapshot: None,
            loader: None,
            job: None,
            bus,
            subscription: None,
            renew_at: None,
            renew_due: false,
            queued: None,
            devices: None,
            searching: false,
            status: None,
        };
        this.reload();
        this
    }

    /// Rereads printers, the queue, and scanners.
    pub fn reload(&mut self) {
        self.load(true);
    }

    /// Rereads printers and the queue after a change.
    fn refresh(&mut self) {
        self.load(false);
    }

    fn load(&mut self, scanners: bool) {
        if self.loader.is_some() {
            self.queued = Some(self.queued.unwrap_or(false) || scanners);
            return;
        }
        let lease = match (self.bus.is_some(), self.subscription) {
            (false, _) => Lease::Off,
            (true, None) => Lease::New,
            (true, Some(id)) if std::mem::take(&mut self.renew_due) => Lease::Renew(id),
            (true, Some(id)) => Lease::Keep(id),
        };
        let known = if scanners {
            None
        } else {
            self.snapshot
                .as_ref()
                .map(|snapshot| snapshot.scanners.clone())
        };
        self.loader = Task::spawn("refract-printing", move || read_snapshot(lease, known)).ok();
    }

    /// When the change subscription must be renewed.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.renew_at
    }

    /// Renews the subscription once its deadline passed.
    pub fn on_deadline(&mut self, now: Instant) {
        if self.renew_at.is_some_and(|due| due <= now) {
            self.renew_at = None;
            self.renew_due = true;
            self.refresh();
        }
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub fn start(&mut self, action: Action) {
        if self.job.is_some() {
            return;
        }
        match &action {
            Action::FindDevices => {
                self.searching = true;
                self.devices = None;
            }
            Action::Scan(_) => self.status = Some("Scanning…".into()),
            _ => {}
        }
        self.job = Task::spawn("refract-printing-job", move || run_action(action)).ok();
    }

    /// The loader, the action, and the bus descriptors.
    pub fn fds(&self) -> [Option<BorrowedFd<'_>>; 3] {
        [
            self.loader.as_ref().map(Task::as_fd),
            self.job.as_ref().map(Task::as_fd),
            self.bus.as_ref().map(crystal_sys::fd::AsFd::as_fd),
        ]
    }

    pub fn ready(&mut self) -> bool {
        let mut changed = false;
        if let Some(bus) = &mut self.bus {
            match bus.receive() {
                Ok(messages) => {
                    if messages.iter().any(|message| message.interface == NOTIFIER) {
                        self.refresh();
                    }
                }
                Err(_) => {
                    self.bus = None;
                    self.renew_at = None;
                }
            }
        }
        if let Some(snapshot) = self.loader.as_ref().and_then(Task::take) {
            self.loader = None;
            self.subscription = snapshot.subscription;
            self.renew_at = match (self.subscription, self.renew_at) {
                (None, _) => None,
                (Some(_), Some(due)) => Some(due),
                (Some(_), None) => {
                    Some(Instant::now() + Duration::from_secs(LEASE_SECONDS as u64) - RENEW_EARLY)
                }
            };
            self.snapshot = Some(snapshot);
            changed = true;
            if let Some(scanners) = self.queued.take() {
                self.load(scanners);
            }
        }
        if let Some(result) = self.job.as_ref().and_then(Task::take) {
            self.job = None;
            changed = true;
            match result {
                ActionResult::Done(message) => {
                    self.status = (!message.is_empty()).then_some(message);
                    self.refresh();
                }
                ActionResult::Devices(devices) => {
                    self.searching = false;
                    self.devices = Some(devices);
                }
                ActionResult::Failed(message) => {
                    self.searching = false;
                    self.status = Some(message);
                }
            }
        }
        changed
    }
}

impl Drop for Printing {
    /// Cancels the subscription off the event loop; if Refract exits first,
    /// the lease runs out instead.
    fn drop(&mut self) {
        if let Some(id) = self.subscription {
            let _ = std::thread::Builder::new()
                .name("refract-printing-unsubscribe".into())
                .spawn(move || {
                    let user = user();
                    let _ = ipp(
                        "/",
                        &subscription_request(CANCEL_SUBSCRIPTION, id, &user),
                        &user,
                    );
                });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Attribute<'a> = (u8, &'a str, &'a [u8]);

    /// Builds a response the way `cupsd` does.
    fn response(status: u16, groups: &[(u8, &[Attribute<'_>])]) -> Vec<u8> {
        let mut bytes = vec![2, 0];
        bytes.extend_from_slice(&status.to_be_bytes());
        bytes.extend_from_slice(&7u32.to_be_bytes());
        for (tag, attributes) in groups {
            bytes.push(*tag);
            for (value_tag, name, value) in *attributes {
                bytes.push(*value_tag);
                bytes.extend_from_slice(&(name.len() as u16).to_be_bytes());
                bytes.extend_from_slice(name.as_bytes());
                bytes.extend_from_slice(&(value.len() as u16).to_be_bytes());
                bytes.extend_from_slice(value);
            }
        }
        bytes.push(END_OF_ATTRIBUTES);
        bytes
    }

    #[test]
    fn encodes_requests_per_rfc_8010() {
        let mut request = Request::new(CUPS_GET_PRINTERS, 9);
        request.keywords("requested-attributes", &["printer-name", "printer-state"]);
        let bytes = request.finish(b"");
        assert_eq!(&bytes[..8], &[2, 0, 0x40, 0x02, 0, 0, 0, 9]);
        assert_eq!(bytes[8], OPERATION_GROUP);
        assert_eq!(bytes[9], CHARSET);
        assert_eq!(&bytes[10..12], &18u16.to_be_bytes());
        assert_eq!(&bytes[12..30], b"attributes-charset");
        // The second keyword is an additional value: empty name.
        let tail = b"\x44\x00\x00\x00\x0dprinter-state\x03";
        assert!(bytes.ends_with(tail));
    }

    #[test]
    fn decodes_printers_jobs_and_devices() {
        let bytes = response(
            0,
            &[
                (
                    OPERATION_GROUP,
                    &[(CHARSET, "attributes-charset", b"utf-8")],
                ),
                (
                    PRINTER_GROUP,
                    &[
                        (NAME, "printer-name", b"Office"),
                        (TEXT, "printer-info", b"Office laser"),
                        (ENUM, "printer-state", &4i32.to_be_bytes()),
                        (TEXT, "printer-state-message", b"Printing page 2"),
                        (BOOLEAN, "printer-is-accepting-jobs", &[1]),
                    ],
                ),
                (
                    PRINTER_GROUP,
                    &[
                        (NAME, "printer-name", b"Home"),
                        (ENUM, "printer-state", &5i32.to_be_bytes()),
                        (TEXT, "printer-make-and-model", b"HP OfficeJet"),
                    ],
                ),
            ],
        );
        let decoded = decode(&bytes).unwrap();
        assert!(decoded.ok());
        let printers = parse_printers(&decoded, "Home");
        assert_eq!(printers.len(), 2);
        assert_eq!(printers[0].label(), "Office laser");
        assert_eq!(printers[0].state, PrinterState::Printing);
        assert_eq!(printers[0].summary(), "Printing · Printing page 2");
        assert!(printers[1].default);
        assert_eq!(printers[1].summary(), "Paused · Default · HP OfficeJet");

        let bytes = response(
            0,
            &[(
                JOB_GROUP,
                &[
                    (INTEGER, "job-id", &42i32.to_be_bytes()),
                    (NAME, "job-name", b"report.pdf"),
                    (ENUM, "job-state", &5i32.to_be_bytes()),
                    (URI, "job-printer-uri", b"ipp://localhost/printers/Office"),
                ],
            )],
        );
        let jobs = parse_jobs(&decode(&bytes).unwrap());
        assert_eq!(
            jobs,
            [Job {
                id: 42,
                name: "report.pdf".into(),
                printer: "Office".into(),
                state: "Printing".into()
            }]
        );

        let bytes = response(
            0,
            &[
                (
                    PRINTER_GROUP,
                    &[
                        (URI, "device-uri", b"dnssd://HP%20Laser._ipp._tcp.local/"),
                        (TEXT, "device-info", b"HP Laser 107w"),
                        (TEXT, "device-make-and-model", b"HP Laser 107w"),
                        (KEYWORD, "device-class", b"network"),
                    ],
                ),
                (
                    PRINTER_GROUP,
                    &[
                        (URI, "device-uri", b"socket"),
                        (TEXT, "device-make-and-model", b"Unknown"),
                        (KEYWORD, "device-class", b"network"),
                    ],
                ),
            ],
        );
        let devices = parse_devices(&decode(&bytes).unwrap());
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].queue_name(), "HP_Laser_107w");
    }

    #[test]
    fn reports_server_refusals() {
        let bytes = response(
            0x0406,
            &[(
                OPERATION_GROUP,
                &[(TEXT, "status-message", b"No destinations added.")],
            )],
        );
        let decoded = decode(&bytes).unwrap();
        assert!(!decoded.ok());
        assert_eq!(decoded.message(), "No destinations added.");
        assert!(decode(&[2, 0, 0]).is_err());
        assert!(decode(&response(0, &[])[..8]).is_err());
        assert!(decode(&response(0, &[])).unwrap().groups.is_empty());
    }

    #[test]
    fn subscribes_to_cups_dbus_notifier() {
        let bytes = subscription_request(RENEW_SUBSCRIPTION, 42, "ada");
        assert_eq!(&bytes[2..4], &RENEW_SUBSCRIPTION.to_be_bytes());
        let tail = bytes
            .windows(4)
            .rposition(|w| w == 42i32.to_be_bytes())
            .unwrap();
        assert!(
            bytes[..tail]
                .windows(22)
                .any(|w| w == b"notify-subscription-id")
        );
        assert!(bytes.contains(&SUBSCRIPTION_GROUP));
        let cancel = subscription_request(CANCEL_SUBSCRIPTION, 42, "ada");
        assert!(!cancel[8..].contains(&SUBSCRIPTION_GROUP));
        let created = response(
            0,
            &[
                (OPERATION_GROUP, &[]),
                (
                    SUBSCRIPTION_GROUP,
                    &[(INTEGER, "notify-subscription-id", &7i32.to_be_bytes())],
                ),
            ],
        );
        assert_eq!(parse_subscription(&decode(&created).unwrap()), Some(7));
        assert_eq!(
            parse_subscription(&decode(&response(0, &[])).unwrap()),
            None
        );
    }

    #[test]
    fn parses_http_replies() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/ipp\r\n\
            Transfer-Encoding: chunked\r\n\r\n4\r\nabcd\r\n2\r\nef\r\n0\r\n\r\n";
        let reply = parse_http(raw).unwrap();
        assert_eq!((reply.code, reply.body.as_slice()), (200, &b"abcdef"[..]));
        let raw = b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: PeerCred\r\n\
            WWW-Authenticate: Basic realm=\"CUPS\"\r\nContent-Length: 0\r\n\r\n";
        let reply = parse_http(raw).unwrap();
        assert_eq!(reply.code, 401);
        assert!(reply.authenticate.contains("Basic"));
    }

    #[test]
    fn reads_cups_pk_helper_devices() {
        let map = Value::Dict {
            key: "s".into(),
            value: "s".into(),
            entries: [
                ("device-uri:0", "ipp://printer.local/ipp/print"),
                ("device-info:0", "HP OfficeJet"),
                ("device-class:0", "network"),
                ("device-make-and-model:0", "HP OfficeJet 8010"),
                ("device-uri:1", "parallel"),
                ("device-class:1", "direct"),
                ("device-make-and-model:1", "Unknown"),
            ]
            .into_iter()
            .map(|(k, v)| (Value::str(k), Value::str(v)))
            .collect(),
        };
        let devices = pk_devices(&map);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].info, "HP OfficeJet");
    }

    #[test]
    fn parses_scanners_and_queue_names() {
        let scanners = parse_scanners("airscan:e0:HP\tHP OfficeJet 8010\nbad line\n");
        assert_eq!(scanners.len(), 1);
        assert_eq!(scanners[0].label, "HP OfficeJet 8010");
        assert_eq!(
            queue_name("  Brother HL-L2350DW (USB)  "),
            "Brother_HL_L2350DW_USB"
        );
        assert_eq!(queue_name("***"), "Printer");
    }
}
