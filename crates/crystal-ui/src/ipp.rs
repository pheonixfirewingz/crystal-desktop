//! A small IPP (RFC 8010) client for CUPS.
//!
//! Speaks to `cupsd` over its local socket (`/run/cups/cups.sock`, or
//! `$CUPS_SERVER`) with HTTP/1.1 written by hand: no libcups and no helper
//! processes. Refract's Printers page and the shell's Print portal share it.
//! Every call blocks; callers run it on a worker thread.

use crystal_sys::net::UnixStream;
use std::fmt;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

const SOCKET: &str = "/run/cups/cups.sock";
const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// Largest IPP response read; a printer list is a few kilobytes.
const MAX_RESPONSE: usize = 4 * 1024 * 1024;
pub const MAX_PRINTERS: usize = 32;
/// Bytes read from a document per write to CUPS.
const DOCUMENT_CHUNK: usize = 64 * 1024;
/// The largest document [`print_document`] sends.
pub const MAX_DOCUMENT: u64 = 2 * 1024 * 1024 * 1024;

// Operations (RFC 8011, CUPS Implementation of IPP).
pub const PRINT_JOB: u16 = 0x0002;
pub const CANCEL_JOB: u16 = 0x0008;
pub const GET_JOBS: u16 = 0x000a;
pub const PAUSE_PRINTER: u16 = 0x0010;
pub const RESUME_PRINTER: u16 = 0x0011;
pub const CUPS_GET_DEFAULT: u16 = 0x4001;
pub const CUPS_GET_PRINTERS: u16 = 0x4002;
pub const CUPS_ADD_MODIFY_PRINTER: u16 = 0x4003;
pub const CUPS_DELETE_PRINTER: u16 = 0x4004;
pub const CUPS_SET_DEFAULT: u16 = 0x400a;
pub const CUPS_GET_DEVICES: u16 = 0x400b;
pub const CUPS_ACCEPT_JOBS: u16 = 0x4008;
// Event notifications (RFC 3995).
pub const CREATE_PRINTER_SUBSCRIPTIONS: u16 = 0x0016;
pub const RENEW_SUBSCRIPTION: u16 = 0x001a;
pub const CANCEL_SUBSCRIPTION: u16 = 0x001b;

// Delimiter and value tags.
pub const OPERATION_GROUP: u8 = 0x01;
pub const JOB_GROUP: u8 = 0x02;
pub const END_OF_ATTRIBUTES: u8 = 0x03;
pub const PRINTER_GROUP: u8 = 0x04;
pub const SUBSCRIPTION_GROUP: u8 = 0x06;
pub const INTEGER: u8 = 0x21;
pub const BOOLEAN: u8 = 0x22;
pub const ENUM: u8 = 0x23;
pub const TEXT: u8 = 0x41;
pub const NAME: u8 = 0x42;
pub const KEYWORD: u8 = 0x44;
pub const URI: u8 = 0x45;
pub const CHARSET: u8 = 0x47;
pub const LANGUAGE: u8 = 0x48;
pub const MIME_TYPE: u8 = 0x49;
pub const RANGE_OF_INTEGER: u8 = 0x33;

/// One IPP attribute value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IppValue {
    Integer(i32),
    Boolean(bool),
    Text(String),
    Other,
}

impl IppValue {
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn integer(&self) -> Option<i32> {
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
    pub fn get(&self, name: &str) -> Option<&IppValue> {
        self.attributes
            .iter()
            .find(|(key, _)| key == name)
            .and_then(|(_, values)| values.first())
    }

    pub fn text(&self, name: &str) -> String {
        self.get(name)
            .and_then(IppValue::text)
            .unwrap_or_default()
            .to_owned()
    }

    pub fn integer(&self, name: &str) -> Option<i32> {
        self.get(name).and_then(IppValue::integer)
    }
}

/// An IPP request under construction.
#[derive(Clone)]
pub struct Request {
    bytes: Vec<u8>,
    group: u8,
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Request")
            .field("bytes", &self.bytes.len())
            .field("group", &self.group)
            .finish_non_exhaustive()
    }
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

    pub fn group(&mut self, tag: u8) {
        if self.group != tag {
            self.bytes.push(tag);
            self.group = tag;
        }
    }

    pub fn attr(&mut self, tag: u8, name: &str, value: &[u8]) -> &mut Self {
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

    pub fn text(&mut self, tag: u8, name: &str, value: &str) -> &mut Self {
        self.attr(tag, name, value.as_bytes())
    }

    pub fn integer(&mut self, tag: u8, name: &str, value: i32) -> &mut Self {
        self.attr(tag, name, &value.to_be_bytes())
    }

    pub fn boolean(&mut self, name: &str, value: bool) -> &mut Self {
        self.attr(BOOLEAN, name, &[u8::from(value)])
    }

    /// A multi-valued keyword attribute (`requested-attributes`).
    pub fn keywords(&mut self, name: &str, values: &[&str]) -> &mut Self {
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

    pub fn groups(&self, tag: u8) -> impl Iterator<Item = &Group> {
        self.groups.iter().filter(move |group| group.tag == tag)
    }

    /// The server's explanation (`status-message`), else the status code.
    pub fn message(&self) -> String {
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
        let name_len = usize::from(u16::from_be_bytes(
            *take(&mut at, 2)?.first_chunk::<2>().ok_or_else(bad)?,
        ));
        let name = String::from_utf8_lossy(take(&mut at, name_len)?).into_owned();
        let value_len = usize::from(u16::from_be_bytes(
            *take(&mut at, 2)?.first_chunk::<2>().ok_or_else(bad)?,
        ));
        let raw = take(&mut at, value_len)?;
        let value = match tag {
            INTEGER | ENUM if raw.len() == 4 => {
                let bytes = raw.first_chunk::<4>().ok_or_else(bad)?;
                IppValue::Integer(i32::from_be_bytes(*bytes))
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

fn connect() -> io::Result<UnixStream> {
    let stream = UnixStream::connect(socket_path())
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, "CUPS is not running"))?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    Ok(stream)
}

fn read_reply(stream: &mut UnixStream) -> io::Result<HttpReply> {
    let mut raw = Vec::new();
    stream.take(MAX_RESPONSE as u64).read_to_end(&mut raw)?;
    parse_http(&raw)
}

fn post(resource: &str, body: &[u8], auth: Auth<'_>) -> io::Result<HttpReply> {
    let mut stream = connect()?;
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
    read_reply(&mut stream)
}

/// Writes one HTTP/1.1 chunk.
fn write_chunk(out: &mut impl Write, data: &[u8]) -> io::Result<()> {
    write!(out, "{:x}\r\n", data.len())?;
    out.write_all(data)?;
    out.write_all(b"\r\n")
}

/// Posts `request` followed by `document`, chunked, so a document of any
/// size passes through one small buffer. More than `limit` bytes aborts the
/// upload, and CUPS then drops the job.
fn post_document(
    resource: &str,
    request: &[u8],
    document: &mut dyn Read,
    limit: u64,
) -> io::Result<HttpReply> {
    let mut stream = connect()?;
    let head = format!(
        "POST {resource} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\n\
         Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(head.as_bytes())?;
    write_chunk(&mut stream, request)?;
    let mut buffer = vec![0u8; DOCUMENT_CHUNK];
    let mut sent = 0u64;
    loop {
        let read = match document.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        sent += read as u64;
        if sent > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the document is too large to print",
            ));
        }
        write_chunk(&mut stream, &buffer[..read])?;
    }
    drop(buffer);
    stream.write_all(b"0\r\n\r\n")?;
    read_reply(&mut stream)
}

/// Checks an HTTP reply and decodes the IPP response, preserving decode I/O errors.
fn response_of_ipp(reply: &HttpReply, unauthorized: &'static str) -> Result<Response, IppError> {
    if matches!(reply.code, 401 | 403) {
        return Err(IppError::Unauthorized(unauthorized));
    }
    if reply.code != 200 {
        return Err(IppError::Cups(format!("CUPS answered HTTP {}", reply.code)));
    }
    let response = decode(&reply.body)?;
    if response.ok() {
        Ok(response)
    } else {
        Err(IppError::Cups(response.message()))
    }
}

/// Checks an HTTP reply and decodes the IPP response in it.
fn response_of(reply: &HttpReply) -> Result<Response, Failure> {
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

/// Sends one IPP request. Administrator operations retry with PeerCred
/// when CUPS asks for authentication; if it still refuses, the caller goes
/// through Polkit ([`Failure::NeedsAdmin`]).
pub fn ipp(resource: &str, body: &[u8], user: &str) -> Result<Response, Failure> {
    let mut reply = post(resource, body, Auth::None).map_err(Failure::from)?;
    if reply.code == 401 && reply.authenticate.contains("PeerCred") {
        reply = post(resource, body, Auth::PeerCred(user)).map_err(Failure::from)?;
    }
    response_of(&reply)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    /// CUPS wants an administrator: go through cups-pk-helper.
    NeedsAdmin,
    Message(String),
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NeedsAdmin => f.write_str("CUPS requires administrator authentication"),
            Self::Message(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Failure {}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::Message(error.to_string())
    }
}

/// Error returned by [`read_printers`] and [`print_document`].
#[derive(Debug)]
pub enum IppError {
    /// Underlying socket, HTTP, or IPP framing I/O failure.
    Io(io::Error),
    /// CUPS refused the request with HTTP 401 or 403.
    Unauthorized(&'static str),
    /// CUPS answered with an error status or non-200 HTTP response.
    Cups(String),
}

impl fmt::Display for IppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(source) => write!(f, "{source}"),
            Self::Unauthorized(message) => f.write_str(message),
            Self::Cups(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for IppError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(source) => Some(source),
            Self::Unauthorized(_) | Self::Cups(_) => None,
        }
    }
}

impl From<io::Error> for IppError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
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

pub fn user() -> String {
    crystal_sys::auth::current_username().unwrap_or_else(|_| "root".into())
}

pub fn printer_uri(name: &str) -> String {
    format!("ipp://localhost/printers/{name}")
}

/// The configured printers, with the default marked.
///
/// # Errors
///
/// Fails with [`IppError`] if CUPS cannot be reached, refuses the request, or
/// returns an error status other than "no destinations".
pub fn read_printers(user: &str) -> Result<Vec<Printer>, IppError> {
    let ask = |request: Request| -> Result<Response, IppError> {
        let body = request.finish(&[]);
        let mut reply = post("/", &body, Auth::None)?;
        if reply.code == 401 && reply.authenticate.contains("PeerCred") {
            reply = post("/", &body, Auth::PeerCred(user))?;
        }
        response_of_ipp(&reply, "CUPS refused to list printers")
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
    match ask(request) {
        Ok(response) => Ok(parse_printers(&response, &default)),
        // CUPS answers "not found" when no printer is set up.
        Err(IppError::Cups(message)) if message.to_lowercase().contains("no destinations") => {
            Ok(Vec::new())
        }
        Err(error) => Err(error),
    }
}

/// How a job is printed: Print-Job's job template attributes (RFC 8011
/// 5.2). Values the printer does not support are left to its defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JobOptions {
    pub copies: u32,
    /// `orientation-requested`: 3 portrait, 4 landscape, 0 the document's.
    pub orientation: i32,
    /// A PWG media name such as `iso_a4_210x297mm`; empty for the default.
    pub media: String,
    /// `sides`: `one-sided`, `two-sided-long-edge`, …; empty for the default.
    pub sides: String,
    /// `page-ranges` as (first, last) pairs, 1-based; empty for all pages.
    pub page_ranges: Vec<(i32, i32)>,
}

/// Print-Job: sends `document` (read to its end) to `printer`, letting CUPS
/// detect its format. Answers the new job's id.
///
/// # Errors
///
/// Fails with [`IppError`] if streaming the document fails, CUPS refuses the
/// document, or CUPS returns an error status.
pub fn print_document(
    printer: &str,
    user: &str,
    job_name: &str,
    options: &JobOptions,
    document: &mut dyn Read,
) -> Result<i32, IppError> {
    let mut request = Request::new(PRINT_JOB, 20);
    request
        .text(URI, "printer-uri", &printer_uri(printer))
        .text(NAME, "requesting-user-name", user)
        .text(NAME, "job-name", job_name)
        .text(MIME_TYPE, "document-format", "application/octet-stream");
    request.group(JOB_GROUP);
    if options.copies > 1 {
        request.integer(INTEGER, "copies", options.copies.min(999) as i32);
    }
    if matches!(options.orientation, 3..=6) {
        request.integer(ENUM, "orientation-requested", options.orientation);
    }
    if !options.media.is_empty() {
        request.text(KEYWORD, "media", &options.media);
    }
    if !options.sides.is_empty() {
        request.text(KEYWORD, "sides", &options.sides);
    }
    for (index, &(first, last)) in options.page_ranges.iter().take(32).enumerate() {
        let mut range = [0u8; 8];
        range[..4].copy_from_slice(&first.to_be_bytes());
        range[4..].copy_from_slice(&last.to_be_bytes());
        request.attr(
            RANGE_OF_INTEGER,
            if index == 0 { "page-ranges" } else { "" },
            &range,
        );
    }
    let reply = post_document(
        &format!("/printers/{printer}"),
        &request.finish(&[]),
        document,
        MAX_DOCUMENT,
    )?;
    let response = response_of_ipp(&reply, "CUPS refused the document")?;
    Ok(response
        .groups(JOB_GROUP)
        .find_map(|group| group.integer("job-id"))
        .unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn chunks_request_bodies() {
        let mut out = Vec::new();
        write_chunk(&mut out, b"hello, printer").unwrap();
        assert_eq!(out, b"e\r\nhello, printer\r\n");
    }
}
