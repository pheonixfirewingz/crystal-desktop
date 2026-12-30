//! Wayland wire primitives used for both client and server roles: frame
//! decoding and encoding, argument marshalling, and [`Connection`], a Unix
//! socket that carries frames and descriptors.

pub mod a11y;
pub mod protocol;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use crystal_sys::net::UnixStream;
use crystal_sys::poll::PollFd;

/// Least free room offered to each `recvmsg`. Messages larger than this
/// arrive in fragments that the decoder reassembles, so it only bounds
/// syscall batching.
const RECEIVE_CHUNK: usize = 16 * 1024;
/// Receive buffer kept once drained. A burst of large messages grows it
/// past this, and it is freed when the burst has been decoded.
const RETAINED_BUFFER: usize = 4 * RECEIVE_CHUNK;

/// Bytes in a frame header: sender id, then size and opcode.
pub const HEADER_LEN: usize = 8;
/// Largest frame, header included: the size field is 16 bits.
pub const MAX_MESSAGE_LEN: usize = u16::MAX as usize;
/// Descriptors a peer may have queued ahead of the messages that consume
/// them. A peer that attaches descriptors to requests that take none would
/// otherwise pin them here until the process runs out.
pub const MAX_QUEUED_FDS: usize = 256;
/// Undecoded bytes a peer may have buffered ahead of frame decoding. A peer
/// that sends a frame expecting a descriptor without sending the descriptor
/// would otherwise grow the receive buffer without bound.
pub const MAX_BUFFERED_BYTES: usize = 256 * 1024;
/// Bytes kept for a peer that does not read them (see
/// [`Connection::queue_output`]). A peer further behind is disconnected.
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
static TRACE_OUTER: AtomicBool = AtomicBool::new(false);
static TRACE_INNER: AtomicBool = AtomicBool::new(false);

/// Traces every frame on host-facing connections to stderr. The
/// `CRYSTAL_TRACE_OUTER` environment variable does the same.
pub fn set_outer_trace(enabled: bool) {
    TRACE_OUTER.store(enabled, Ordering::Relaxed);
}

/// Traces every frame on client connections to stderr. The
/// `CRYSTAL_TRACE_INNER` environment variable does the same.
pub fn set_inner_trace(enabled: bool) {
    TRACE_INNER.store(enabled, Ordering::Relaxed);
}

fn outer_trace_enabled() -> bool {
    TRACE_OUTER.load(Ordering::Relaxed) || std::env::var_os("CRYSTAL_TRACE_OUTER").is_some()
}

fn inner_trace_enabled() -> bool {
    TRACE_INNER.load(Ordering::Relaxed) || std::env::var_os("CRYSTAL_TRACE_INNER").is_some()
}

/// One decoded frame.
#[derive(Debug)]
pub struct Message {
    /// The object the request or event is sent on.
    pub sender_id: u32,
    pub opcode: u16,
    /// The arguments, without the header.
    pub body: Vec<u8>,
    /// The descriptors the protocol says this message carries, in order.
    pub fds: Vec<OwnedFd>,
}

/// A frame or descriptor queue that breaks the wire format's rules. The
/// connection cannot recover from any of them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    /// A frame size below [`HEADER_LEN`] or above [`MAX_MESSAGE_LEN`].
    InvalidSize(usize),
    /// A frame size that is not a multiple of 4.
    UnalignedSize(usize),
    /// More than [`MAX_QUEUED_FDS`] descriptors queued, or a message
    /// expecting more than the decoder allows per message.
    TooManyFds,
    /// More than [`MAX_BUFFERED_BYTES`] undecoded bytes queued.
    BufferFull,
    /// More than [`MAX_OUTPUT_BYTES`] or [`MAX_QUEUED_FDS`] waiting for a
    /// peer that does not read them.
    OutputFull,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSize(size) => write!(f, "invalid Wayland message size {size}"),
            Self::UnalignedSize(size) => {
                write!(f, "Wayland message size {size} is not a multiple of 4")
            }
            Self::TooManyFds => f.write_str("too many Wayland file descriptors"),
            Self::BufferFull => f.write_str("Wayland receive buffer is full"),
            Self::OutputFull => f.write_str("Wayland peer stopped reading its messages"),
        }
    }
}

impl std::error::Error for WireError {}

/// A frame header.
#[derive(Clone, Copy)]
struct Header {
    sender: u32,
    opcode: u16,
    /// The whole frame, header included.
    size: usize,
}

/// Reassembles frames from a byte stream and its descriptors.
///
/// Received bytes stay where they landed until a whole frame is decoded,
/// so decoding never moves the bytes behind it.
#[derive(Debug)]
pub struct Decoder {
    /// `buffer[start..end]` is received but not decoded; the bytes past
    /// `end` are room for the next read.
    buffer: Vec<u8>,
    start: usize,
    end: usize,
    fds: VecDeque<OwnedFd>,
    max_fds_per_message: usize,
}

impl Decoder {
    /// A decoder that rejects messages expecting more than
    /// `max_fds_per_message` descriptors.
    #[must_use]
    pub fn new(max_fds_per_message: usize) -> Self {
        Self {
            buffer: Vec::new(),
            start: 0,
            end: 0,
            fds: VecDeque::new(),
            max_fds_per_message,
        }
    }

    /// Queues received bytes and the descriptors that came with them.
    ///
    /// # Errors
    ///
    /// [`WireError::BufferFull`] when more than [`MAX_BUFFERED_BYTES`]
    /// undecoded bytes would be buffered, or [`WireError::TooManyFds`]
    /// when more than [`MAX_QUEUED_FDS`] descriptors would be queued.
    /// They are all closed, and the connection is unusable afterwards.
    pub fn push(
        &mut self,
        bytes: &[u8],
        fds: impl IntoIterator<Item = OwnedFd>,
    ) -> Result<(), WireError> {
        self.spare(bytes.len())?[..bytes.len()].copy_from_slice(bytes);
        self.end += bytes.len();
        self.queue_fds(fds)
    }

    fn queue_fds(&mut self, fds: impl IntoIterator<Item = OwnedFd>) -> Result<(), WireError> {
        self.fds.extend(fds);
        if self.fds.len() > MAX_QUEUED_FDS {
            // Close them now; the connection is unusable after this error.
            self.fds.clear();
            return Err(WireError::TooManyFds);
        }
        Ok(())
    }

    /// Room for at least `len` bytes after the undecoded ones. The
    /// undecoded bytes move to the front only when that avoids growing.
    fn spare(&mut self, len: usize) -> Result<&mut [u8], WireError> {
        let pending = self.end - self.start;
        if pending
            .checked_add(len)
            .is_none_or(|total| total > MAX_BUFFERED_BYTES)
        {
            return Err(WireError::BufferFull);
        }
        if self.buffer.len() - self.end < len {
            if self.start > 0 {
                self.buffer.copy_within(self.start..self.end, 0);
                self.end -= self.start;
                self.start = 0;
            }
            if self.buffer.len() - self.end < len {
                self.buffer.resize(self.end + len, 0);
            }
        }
        Ok(&mut self.buffer[self.end..])
    }

    fn pending(&self) -> &[u8] {
        &self.buffer[self.start..self.end]
    }

    fn header(&self) -> Result<Option<Header>, WireError> {
        let Some((sender, rest)) = self.pending().split_first_chunk::<4>() else {
            return Ok(None);
        };
        let Some(word) = rest.first_chunk::<4>() else {
            return Ok(None);
        };
        let word = u32::from_ne_bytes(*word);
        let size = (word >> 16) as usize;
        if !(HEADER_LEN..=MAX_MESSAGE_LEN).contains(&size) {
            return Err(WireError::InvalidSize(size));
        }
        if size & 3 != 0 {
            return Err(WireError::UnalignedSize(size));
        }
        Ok(Some(Header {
            sender: u32::from_ne_bytes(*sender),
            // The low half of the word.
            opcode: word as u16,
            size,
        }))
    }

    /// The sender and opcode of the next frame, once its header is here.
    ///
    /// # Errors
    ///
    /// A [`WireError`] when the header announces an invalid size.
    pub fn peek_header(&self) -> Result<Option<(u32, u16)>, WireError> {
        Ok(self.header()?.map(|header| (header.sender, header.opcode)))
    }

    /// Reports whether the buffered bytes and descriptors hold one complete
    /// frame of the header's size.
    #[must_use]
    pub fn complete(&self, expected_fds: usize) -> bool {
        matches!(self.header(), Ok(Some(header)) if self.pending().len() >= header.size)
            && self.fds.len() >= expected_fds
    }

    /// Decodes one complete frame. `expected_fds` comes from protocol
    /// metadata. `Ok(None)` means the frame or its descriptors have not
    /// all arrived yet.
    ///
    /// # Errors
    ///
    /// A [`WireError`] when the header announces an invalid size or the
    /// message expects more descriptors than this decoder allows.
    pub fn next(&mut self, expected_fds: usize) -> Result<Option<Message>, WireError> {
        let Some(header) = self.header()? else {
            return Ok(None);
        };
        if expected_fds > self.max_fds_per_message {
            return Err(WireError::TooManyFds);
        }
        if self.pending().len() < header.size || self.fds.len() < expected_fds {
            return Ok(None);
        }
        let frame = self.start..self.start + header.size;
        let body = self.buffer[frame.start + HEADER_LEN..frame.end].to_vec();
        self.start = frame.end;
        if self.start == self.end {
            self.start = 0;
            self.end = 0;
            if self.buffer.capacity() > RETAINED_BUFFER {
                // Return memory after a burst of large requests.
                self.buffer = Vec::new();
            }
        }
        let fds = self.fds.drain(..expected_fds).collect();
        Ok(Some(Message {
            sender_id: header.sender,
            opcode: header.opcode,
            body,
            fds,
        }))
    }
}

/// One frame: the header for `sender_id` and `opcode`, then `body`.
///
/// # Errors
///
/// A [`WireError`] when the frame would be larger than
/// [`MAX_MESSAGE_LEN`] or `body` is not a multiple of 4 bytes long.
pub fn encode(sender_id: u32, opcode: u16, body: &[u8]) -> Result<Vec<u8>, WireError> {
    let size = HEADER_LEN + body.len();
    if size > MAX_MESSAGE_LEN {
        return Err(WireError::InvalidSize(size));
    }
    if size & 3 != 0 {
        return Err(WireError::UnalignedSize(size));
    }
    // Fits: `size` is at most `MAX_MESSAGE_LEN`.
    let size_word = (size as u32) << 16;
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&sender_id.to_ne_bytes());
    out.extend_from_slice(&(size_word | u32::from(opcode)).to_ne_bytes());
    out.extend_from_slice(body);
    Ok(out)
}

/// A wire length field. Anything that does not fit is far past
/// [`MAX_MESSAGE_LEN`], so [`encode`] rejects the frame anyway.
fn length_field(len: usize) -> u32 {
    u32::try_from(len).unwrap_or(u32::MAX)
}

/// Builds a message body argument by argument, in protocol order.
#[derive(Debug, Clone, Default)]
pub struct Arguments(Vec<u8>);

impl Arguments {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A `uint` argument; also the encoding of `object`, `new_id`, `enum`,
    /// and `fixed` (pass its raw bits).
    #[must_use]
    pub fn uint(mut self, value: u32) -> Self {
        self.0.extend(value.to_ne_bytes());
        self
    }

    #[must_use]
    pub fn int(self, value: i32) -> Self {
        self.uint(value.cast_unsigned())
    }

    #[must_use]
    pub fn object(self, id: u32) -> Self {
        self.uint(id)
    }

    #[must_use]
    pub fn new_id(self, id: u32) -> Self {
        self.uint(id)
    }

    /// A non-null `string`: length with terminator, bytes, NUL, padding.
    #[must_use]
    pub fn string(mut self, value: &str) -> Self {
        self.0.extend(length_field(value.len() + 1).to_ne_bytes());
        self.0.extend(value.as_bytes());
        self.0.push(0);
        self.pad();
        self
    }

    /// A nullable `string`: `None` is the zero length.
    #[must_use]
    pub fn optional_string(self, value: Option<&str>) -> Self {
        match value {
            Some(value) => self.string(value),
            None => self.uint(0),
        }
    }

    #[must_use]
    pub fn array(mut self, value: &[u8]) -> Self {
        self.0.extend(length_field(value.len()).to_ne_bytes());
        self.0.extend(value);
        self.pad();
        self
    }

    fn pad(&mut self) {
        self.0.resize(self.0.len().next_multiple_of(4), 0);
    }

    /// The encoded body.
    #[must_use]
    pub fn finish(self) -> Vec<u8> {
        self.0
    }
}

/// Reads a message body argument by argument, in protocol order.
///
/// Every method fails with [`io::ErrorKind::InvalidData`] when the body
/// ends early or holds a malformed argument.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Reader<'a> {
    #[must_use]
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    /// The next `len` bytes, then the cursor moves to the next 4-byte
    /// boundary.
    fn take(&mut self, len: usize, short: &'static str) -> io::Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(len)
            .filter(|&end| end <= self.bytes.len())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, short))?;
        let bytes = &self.bytes[self.offset..end];
        self.offset = end.next_multiple_of(4);
        Ok(bytes)
    }

    /// A `uint`, `object`, `new_id`, `enum`, or raw `fixed` argument.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidData`] when fewer than 4 bytes are left.
    pub fn uint(&mut self) -> io::Result<u32> {
        let bytes = self.take(4, "short Wayland argument")?;
        let word = bytes.first_chunk::<4>().copied().unwrap_or_default();
        Ok(u32::from_ne_bytes(word))
    }

    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidData`] when fewer than 4 bytes are left.
    pub fn int(&mut self) -> io::Result<i32> {
        Ok(self.uint()?.cast_signed())
    }

    /// A `string`; a null string reads as `""`.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidData`] when the string is cut short, lacks
    /// its terminator, or is not UTF-8.
    pub fn string(&mut self) -> io::Result<&'a str> {
        let len = self.uint()? as usize;
        if len == 0 {
            return Ok("");
        }
        let bytes = self.take(len, "short Wayland string")?;
        let Some((0, text)) = bytes.split_last() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unterminated Wayland string",
            ));
        };
        std::str::from_utf8(text)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 Wayland string"))
    }

    /// An `array`.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::InvalidData`] when the array is cut short.
    pub fn array(&mut self) -> io::Result<&'a [u8]> {
        let len = self.uint()? as usize;
        self.take(len, "short Wayland array")
    }
}

/// Frames the socket had no room for, oldest first.
#[derive(Debug, Default)]
struct Output {
    bytes: VecDeque<u8>,
    /// Descriptors, each with the stream position of its message's first
    /// byte, in order.
    fds: VecDeque<(u64, OwnedFd)>,
    /// Stream position of the first byte of `bytes`.
    start: u64,
}

impl Output {
    fn push(&mut self, bytes: &[u8], fd: Option<BorrowedFd<'_>>) -> io::Result<()> {
        if self.bytes.len() + bytes.len() > MAX_OUTPUT_BYTES
            || (fd.is_some() && self.fds.len() >= MAX_QUEUED_FDS)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                WireError::OutputFull,
            ));
        }
        if let Some(fd) = fd {
            let position = self.start + self.bytes.len() as u64;
            self.fds.push_back((position, fd.try_clone_to_owned()?));
        }
        self.bytes.extend(bytes);
        Ok(())
    }

    /// Queues a frame carrying several descriptors: the `n`th travels with
    /// the frame's `n`th byte, so each is sent with a byte of its own.
    fn push_many(&mut self, bytes: &[u8], fds: &[BorrowedFd<'_>]) -> io::Result<()> {
        if self.bytes.len() + bytes.len() > MAX_OUTPUT_BYTES
            || self.fds.len() + fds.len() > MAX_QUEUED_FDS
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                WireError::OutputFull,
            ));
        }
        let position = self.start + self.bytes.len() as u64;
        for (offset, fd) in fds.iter().enumerate() {
            self.fds
                .push_back((position + offset as u64, fd.try_clone_to_owned()?));
        }
        self.bytes.extend(bytes);
        Ok(())
    }

    /// Sends until the socket is full or nothing is left.
    fn flush(&mut self, stream: &UnixStream) -> io::Result<()> {
        loop {
            let (front, _) = self.bytes.as_slices();
            if front.is_empty() {
                break;
            }
            // Each send carries at most one descriptor, with the first byte
            // of its own message, and stops before the next one's.
            let until =
                |(position, _): &(u64, OwnedFd)| (position - self.start).min(usize::MAX as u64);
            let fd = self.fds.front().filter(|fd| until(fd) == 0);
            let end = self
                .fds
                .get(usize::from(fd.is_some()))
                .map_or(front.len(), |fd| front.len().min(until(fd) as usize));
            let sent = match fd {
                Some((_, fd)) => crystal_sys::net::send_with_fd(stream, &front[..end], fd.as_fd()),
                None => crystal_sys::net::send(stream, &front[..end]),
            };
            let sent = match sent {
                Ok(sent) => sent,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) => return Err(error),
            };
            if fd.is_some() {
                self.fds.pop_front();
            }
            self.bytes.drain(..sent);
            self.start += sent as u64;
        }
        // Keep no memory once the peer has caught up.
        self.bytes = VecDeque::new();
        self.fds = VecDeque::new();
        Ok(())
    }
}

/// A Wayland socket: sends frames, and receives them with the descriptors
/// the protocol says each carries.
#[derive(Debug)]
pub struct Connection {
    stream: UnixStream,
    /// Present once [`Connection::queue_output`] was called.
    output: Option<Output>,
    decoder: Decoder,
    /// Descriptors each `(object, opcode)` carries; absent means none.
    fd_events: HashMap<(u32, u16), usize>,
    trace_role: Option<String>,
    interfaces: HashMap<u32, &'static str>,
}

impl Connection {
    /// Connects to the compositor socket at `path`.
    ///
    /// # Errors
    ///
    /// The error from connecting the socket.
    pub fn connect(path: &std::path::Path) -> io::Result<Self> {
        let mut connection = Self::from_stream(UnixStream::connect(path)?)?;
        if outer_trace_enabled() {
            connection.trace_role = Some("outer".into());
        }
        Ok(connection)
    }

    /// Wraps a connected socket.
    ///
    /// # Errors
    ///
    /// Never fails today; the `Result` is kept for API stability.
    pub fn from_stream(stream: UnixStream) -> io::Result<Self> {
        Ok(Self {
            stream,
            output: None,
            decoder: Decoder::new(8),
            fd_events: HashMap::new(),
            trace_role: inner_trace_enabled().then(|| "inner".into()),
            interfaces: HashMap::new(),
        })
    }

    /// Marks this connection as the host-facing connection. This also clears
    /// an inherited inner trace setting when only inner tracing was requested.
    pub fn mark_outer(&mut self) {
        self.trace_role = outer_trace_enabled().then(|| "outer".into());
    }

    /// Marks this connection as the compositor's connection to client
    /// `client_id`, for tracing.
    pub fn mark_inner(&mut self, client_id: u64) {
        self.trace_role = inner_trace_enabled().then(|| format!("inner client={client_id}"));
    }

    /// Names `object`'s interface in trace output.
    pub fn register_interface(&mut self, object: u32, interface: &'static str) {
        self.interfaces.insert(object, interface);
    }

    /// Forgets a destroyed object's interface and descriptor counts.
    pub fn unregister_interface(&mut self, object: u32) {
        self.interfaces.remove(&object);
        self.fd_events.retain(|&(id, _), _| id != object);
    }

    /// Declares that messages with `opcode` from `object` carry `count`
    /// descriptors.
    pub fn register_fd_event(&mut self, object: u32, opcode: u16, count: usize) {
        self.fd_events.insert((object, opcode), count);
    }

    /// # Errors
    ///
    /// The error from `setsockopt`.
    pub fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        self.stream.set_read_timeout(timeout)
    }

    /// # Errors
    ///
    /// The error from `fcntl`.
    pub fn set_nonblocking(&self, enabled: bool) -> io::Result<()> {
        self.stream.set_nonblocking(enabled)
    }

    /// For a nonblocking socket whose owner calls [`Connection::flush`] when
    /// it is writable: from now on messages a full socket does not take wait
    /// here, at most [`MAX_OUTPUT_BYTES`], instead of failing the send.
    pub fn queue_output(&mut self) {
        self.output.get_or_insert_default();
    }

    /// Whether messages wait for the peer to read. The owner then also
    /// watches the socket for writability and calls [`Connection::flush`].
    #[must_use]
    pub fn has_queued_output(&self) -> bool {
        self.output
            .as_ref()
            .is_some_and(|output| !output.bytes.is_empty())
    }

    /// Whether so much output waits that the caller should drop messages
    /// the peer can do without.
    #[must_use]
    pub fn output_nearly_full(&self) -> bool {
        self.output.as_ref().is_some_and(|output| {
            output.bytes.len() > MAX_OUTPUT_BYTES / 2 || output.fds.len() > MAX_QUEUED_FDS / 2
        })
    }

    /// Sends what waits, as far as the socket takes it without blocking.
    ///
    /// # Errors
    ///
    /// The error from `sendmsg`, except `WouldBlock`.
    pub fn flush(&mut self) -> io::Result<()> {
        match &mut self.output {
            Some(output) if !output.bytes.is_empty() => output.flush(&self.stream),
            _ => Ok(()),
        }
    }

    /// Sends one message without descriptors.
    ///
    /// # Errors
    ///
    /// [`io::ErrorKind::Other`] wrapping a [`WireError`] when the frame is
    /// invalid, the error from `sendmsg`, or [`io::ErrorKind::WriteZero`]
    /// when it sends only part of the frame. After
    /// [`Connection::queue_output`], a full socket is an error only when the
    /// queue is full too: [`io::ErrorKind::InvalidData`] wrapping
    /// [`WireError::OutputFull`].
    pub fn send(&mut self, sender: u32, opcode: u16, args: Arguments) -> io::Result<()> {
        let bytes = encode(sender, opcode, &args.finish()).map_err(io::Error::other)?;
        self.trace_send(sender, opcode, bytes.len(), 0);
        self.send_frame(&bytes, None)
    }

    fn send_frame(&mut self, bytes: &[u8], fd: Option<BorrowedFd<'_>>) -> io::Result<()> {
        if let Some(output) = self.output.as_mut().filter(|o| !o.bytes.is_empty()) {
            // Behind: keep the order. The peer may have read since.
            return match output.push(bytes, fd) {
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    output.flush(&self.stream)?;
                    output.push(bytes, fd)
                }
                result => result,
            };
        }
        let sent = match fd {
            Some(fd) => crystal_sys::net::send_with_fd(&self.stream, bytes, fd),
            None => crystal_sys::net::send(&self.stream, bytes),
        };
        match (sent, &mut self.output) {
            (Ok(sent), Some(output)) if sent < bytes.len() => {
                // The descriptor went with the first byte.
                output.push(&bytes[sent..], None)
            }
            (Err(error), Some(output)) if error.kind() == io::ErrorKind::WouldBlock => {
                output.push(bytes, fd)
            }
            (sent, _) => check_complete(sent?, bytes.len()),
        }
    }

    /// Sends one message carrying `fd`.
    ///
    /// # Errors
    ///
    /// As for [`Connection::send`].
    pub fn send_fd(
        &mut self,
        sender: u32,
        opcode: u16,
        args: Arguments,
        fd: BorrowedFd<'_>,
    ) -> io::Result<()> {
        let bytes = encode(sender, opcode, &args.finish()).map_err(io::Error::other)?;
        self.trace_send(sender, opcode, bytes.len(), 1);
        self.send_frame(&bytes, Some(fd))
    }

    /// Sends one message carrying every descriptor in `fds`, in order. Each
    /// goes with a byte of its own (the first with the frame's first byte,
    /// the next with the second, and so on), as a peer that queues
    /// descriptors apart from frames expects.
    ///
    /// # Errors
    ///
    /// As for [`Connection::send`], and [`io::ErrorKind::InvalidInput`]
    /// for more descriptors than the frame has bytes.
    pub fn send_fds(
        &mut self,
        sender: u32,
        opcode: u16,
        args: Arguments,
        fds: &[BorrowedFd<'_>],
    ) -> io::Result<()> {
        let bytes = encode(sender, opcode, &args.finish()).map_err(io::Error::other)?;
        if fds.len() > bytes.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "more descriptors than frame bytes",
            ));
        }
        self.trace_send(sender, opcode, bytes.len(), fds.len());
        match fds {
            [] => return self.send_frame(&bytes, None),
            [fd] => return self.send_frame(&bytes, Some(*fd)),
            _ => {}
        }
        if let Some(output) = self.output.as_mut() {
            output.push_many(&bytes, fds)?;
            return output.flush(&self.stream);
        }
        let last = fds.len() - 1;
        for (index, fd) in fds.iter().enumerate() {
            let piece = if index == last {
                &bytes[index..]
            } else {
                &bytes[index..=index]
            };
            check_complete(
                crystal_sys::net::send_with_fd(&self.stream, piece, *fd)?,
                piece.len(),
            )?;
        }
        Ok(())
    }

    fn interface(&self, object: u32) -> &'static str {
        self.interfaces.get(&object).copied().unwrap_or("unknown")
    }

    fn trace_send(&self, sender: u32, opcode: u16, bytes: usize, fds: usize) {
        if let Some(role) = self.trace_role.as_deref() {
            eprintln!(
                "{role} -> object={sender} interface={} opcode={opcode} bytes={bytes} fds={fds}",
                self.interface(sender),
            );
        }
    }

    /// Receives one message, blocking (or failing with `WouldBlock` on a
    /// nonblocking socket) until a complete frame is available.
    ///
    /// # Errors
    ///
    /// The error from `recvmsg`; [`io::ErrorKind::UnexpectedEof`] when the
    /// peer closed; [`io::ErrorKind::InvalidData`] for truncated ancillary
    /// data or too many queued descriptors; [`io::ErrorKind::Other`]
    /// wrapping a [`WireError`] for an invalid frame.
    pub fn receive(&mut self) -> io::Result<Message> {
        loop {
            if let Some(message) = self.decode_buffered()? {
                return Ok(message);
            }
            self.fill()?;
        }
    }

    /// Returns a message only if one is already available without sleeping:
    /// a buffered frame, or data the socket reports readable right now.
    ///
    /// # Errors
    ///
    /// As for [`Connection::receive`], except that `WouldBlock` is
    /// `Ok(None)`.
    pub fn try_receive(&mut self) -> io::Result<Option<Message>> {
        loop {
            if let Some(message) = self.decode_buffered()? {
                return Ok(Some(message));
            }
            let mut fds = [PollFd::readable(self.stream.as_fd())];
            if crystal_sys::poll::wait(&mut fds, Some(std::time::Duration::ZERO))? == 0 {
                return Ok(None);
            }
            match self.fill() {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
                Err(error) => return Err(error),
            }
        }
    }

    /// Reports whether a complete frame is already buffered, in which case
    /// the caller must dispatch it instead of sleeping on the socket.
    #[must_use]
    pub fn has_buffered_message(&self) -> bool {
        match self.decoder.peek_header() {
            Ok(Some(key)) => self.decoder.complete(self.expected_fds(key)),
            Ok(None) => false,
            // Let the next receive surface the protocol error.
            Err(_) => true,
        }
    }

    fn expected_fds(&self, key: (u32, u16)) -> usize {
        self.fd_events.get(&key).copied().unwrap_or(0)
    }

    fn decode_buffered(&mut self) -> io::Result<Option<Message>> {
        let Some(key) = self.decoder.peek_header().map_err(io::Error::other)? else {
            return Ok(None);
        };
        let expected = self.expected_fds(key);
        let Some(message) = self.decoder.next(expected).map_err(io::Error::other)? else {
            return Ok(None);
        };
        if let Some(role) = self.trace_role.as_deref() {
            eprintln!(
                "{role} <- object={} interface={} opcode={} bytes={} fds={}",
                message.sender_id,
                self.interface(message.sender_id),
                message.opcode,
                message.body.len() + HEADER_LEN,
                message.fds.len()
            );
        }
        Ok(Some(message))
    }

    /// Reads once from the socket straight into the decoder's buffer.
    fn fill(&mut self) -> io::Result<()> {
        let remaining = MAX_BUFFERED_BYTES.saturating_sub(self.decoder.pending().len());
        if remaining == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                WireError::BufferFull,
            ));
        }
        let mut fds = Vec::new();
        let spare = self
            .decoder
            .spare(RECEIVE_CHUNK.min(remaining))
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let received = crystal_sys::net::recv_with_fds(&self.stream, spare, &mut fds)?;
        if received.bytes == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Wayland peer closed",
            ));
        }
        if received.control_truncated {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated Wayland ancillary data",
            ));
        }
        self.decoder.end += received.bytes;
        self.decoder
            .queue_fds(fds)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }
}

impl AsFd for Connection {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

fn check_complete(sent: usize, expected: usize) -> io::Result<()> {
    if sent == expected {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "partial Wayland sendmsg",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_fragment_boundary_and_coalesced_fd_assignment_decode_exactly() {
        let first = encode(7, 2, &[10, 20, 30, 40]).unwrap();
        for split in 0..=first.len() {
            let mut decoder = Decoder::new(1);
            decoder.push(&first[..split], []).unwrap();
            if split < first.len() {
                assert!(decoder.next(0).unwrap().is_none());
            }
            decoder.push(&first[split..], []).unwrap();
            let message = decoder.next(0).unwrap().unwrap();
            assert_eq!((message.sender_id, message.opcode), (7, 2));
            assert_eq!(message.body, [10, 20, 30, 40]);
        }

        let second = encode(8, 4, &[50, 60, 70, 80]).unwrap();
        let mut decoder = Decoder::new(1);
        let descriptor: OwnedFd = std::fs::File::open("/dev/null").unwrap().into();
        let mut coalesced = first.clone();
        coalesced.extend_from_slice(&second);
        decoder.push(&coalesced, [descriptor]).unwrap();
        let first_message = decoder.next(0).unwrap().unwrap();
        assert!(first_message.fds.is_empty());
        let second_message = decoder.next(1).unwrap().unwrap();
        assert_eq!((second_message.sender_id, second_message.opcode), (8, 4));
        assert_eq!(second_message.fds.len(), 1);
        assert!(decoder.next(0).unwrap().is_none());
    }
    #[test]
    fn surplus_descriptors_are_bounded() {
        let mut decoder = Decoder::new(1);
        let file = std::fs::File::open("/dev/null").unwrap();
        let fds = (0..MAX_QUEUED_FDS).map(|_| OwnedFd::from(file.try_clone().unwrap()));
        decoder.push(&[], fds).unwrap();
        let extra = OwnedFd::from(file.try_clone().unwrap());
        assert_eq!(decoder.push(&[], [extra]), Err(WireError::TooManyFds));
        assert!(decoder.fds.is_empty());
    }

    #[test]
    fn many_frames_in_one_read_decode_in_order_without_moving() {
        let mut wire = Vec::new();
        for sender in 0..100u32 {
            wire.extend(encode(sender, 1, &sender.to_ne_bytes()).unwrap());
        }
        let mut decoder = Decoder::new(0);
        decoder.push(&wire, []).unwrap();
        let buffer = decoder.buffer.as_ptr();
        for sender in 0..100u32 {
            let message = decoder.next(0).unwrap().unwrap();
            assert_eq!(message.sender_id, sender);
            assert_eq!(message.body, sender.to_ne_bytes());
        }
        assert!(decoder.next(0).unwrap().is_none());
        assert_eq!((decoder.start, decoder.end), (0, 0));
        assert_eq!(decoder.buffer.as_ptr(), buffer, "a small buffer is kept");
    }

    #[test]
    fn partial_frame_moves_to_the_front_only_when_room_runs_out() {
        let first = encode(1, 0, &[0; 8]).unwrap();
        let second = encode(2, 0, &[7; 4]).unwrap();
        let mut decoder = Decoder::new(0);
        decoder.push(&first, []).unwrap();
        decoder.push(&second[..6], []).unwrap();
        assert_eq!(decoder.next(0).unwrap().unwrap().sender_id, 1);
        assert_eq!(decoder.start, first.len());
        // More than the spare room left: the partial frame moves first.
        decoder.spare(decoder.buffer.len()).unwrap();
        assert_eq!((decoder.start, decoder.end), (0, 6));
        decoder.push(&second[6..], []).unwrap();
        let message = decoder.next(0).unwrap().unwrap();
        assert_eq!((message.sender_id, message.body), (2, vec![7; 4]));
    }

    #[test]
    fn large_frames_cross_reads_and_the_burst_buffer_is_freed() {
        let (left, right) = UnixStream::pair().unwrap();
        let mut sender = Connection::from_stream(left).unwrap();
        let mut receiver = Connection::from_stream(right).unwrap();
        let payload = vec![5u8; MAX_MESSAGE_LEN - HEADER_LEN - 4 - 3];
        let writer = std::thread::spawn(move || {
            for _ in 0..3 {
                sender.send(9, 2, Arguments::new().array(&payload)).unwrap();
            }
        });
        for _ in 0..3 {
            let message = receiver.receive().unwrap();
            let mut reader = Reader::new(&message.body);
            assert_eq!(
                reader.array().unwrap().len(),
                MAX_MESSAGE_LEN - HEADER_LEN - 4 - 3
            );
        }
        writer.join().unwrap();
        assert!(receiver.decoder.buffer.capacity() <= RETAINED_BUFFER);
    }

    #[test]
    fn fragmented_max_frame_releases_oversized_capacity() {
        let frame = encode(7, 1, &vec![3u8; MAX_MESSAGE_LEN - HEADER_LEN - 3]).unwrap();
        assert_eq!(frame.len(), 65_532);
        let mut decoder = Decoder::new(0);
        decoder.push(&frame[..frame.len() - 1], []).unwrap();
        assert!(decoder.next(0).unwrap().is_none());
        decoder.push(&frame[frame.len() - 1..], []).unwrap();
        assert!(decoder.buffer.capacity() > RETAINED_BUFFER);
        let message = decoder.next(0).unwrap().unwrap();
        assert_eq!(message.sender_id, 7);
        assert_eq!(message.body.len(), frame.len() - HEADER_LEN);
        assert!(decoder.buffer.capacity() <= RETAINED_BUFFER);
    }

    #[test]
    fn hostile_lengths_are_errors() {
        for len in [u32::MAX, u32::MAX - 2, 5] {
            let body = Arguments::new().uint(len).finish();
            assert_eq!(
                Reader::new(&body).string().unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(
                Reader::new(&body).array().unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        let unterminated = Arguments::new().uint(4).uint(0x6161_6161).finish();
        assert!(Reader::new(&unterminated).string().is_err());
        let mut d = Decoder::new(0);
        d.push(&[1, 0, 0, 0, 0, 0, 9, 0, 0], []).unwrap();
        assert!(matches!(d.next(0), Err(WireError::UnalignedSize(9))));
    }

    #[test]
    fn wire_errors_read_as_sentences() {
        assert_eq!(
            WireError::UnalignedSize(9).to_string(),
            "Wayland message size 9 is not a multiple of 4"
        );
        assert_eq!(
            encode(1, 0, &vec![0; MAX_MESSAGE_LEN]),
            Err(WireError::InvalidSize(MAX_MESSAGE_LEN + HEADER_LEN))
        );
    }

    #[test]
    fn arguments_round_trip_strings_and_integers() {
        let body = Arguments::new()
            .uint(7)
            .int(-2)
            .string("wl_compositor")
            .array(&[1, 2, 3])
            .finish();
        let mut reader = Reader::new(&body);
        assert_eq!(reader.uint().unwrap(), 7);
        assert_eq!(reader.int().unwrap(), -2);
        assert_eq!(reader.string().unwrap(), "wl_compositor");
        assert_eq!(reader.array().unwrap(), &[1, 2, 3]);

        let nullable = Arguments::new()
            .optional_string(None)
            .optional_string(Some("text/plain"))
            .finish();
        assert_eq!(&nullable[..4], &[0, 0, 0, 0]);
        let mut reader = Reader::new(&nullable);
        assert_eq!(reader.string().unwrap(), "");
        assert_eq!(reader.string().unwrap(), "text/plain");
    }

    #[test]
    fn connection_carries_descriptors_with_their_fd_events() {
        use crystal_sys::fd::AsFd;
        let (left, right) = UnixStream::pair().unwrap();
        let mut sender = Connection::from_stream(left).unwrap();
        let mut receiver = Connection::from_stream(right).unwrap();
        receiver.register_fd_event(3, 1, 1);
        let file = std::fs::File::open("/dev/null").unwrap();
        sender
            .send_fd(3, 1, Arguments::new().uint(9), file.as_fd())
            .unwrap();
        sender.send(4, 0, Arguments::new()).unwrap();
        let first = receiver.receive().unwrap();
        assert_eq!((first.sender_id, first.opcode, first.fds.len()), (3, 1, 1));
        assert_eq!(first.body, 9u32.to_ne_bytes());
        let second = receiver.receive().unwrap();
        assert_eq!((second.sender_id, second.fds.len()), (4, 0));
    }

    #[test]
    fn one_message_carries_several_descriptors_in_order() {
        use crystal_sys::fd::AsFd;
        use std::io::{Read, Seek, Write};
        for queued in [false, true] {
            let (left, right) = UnixStream::pair().unwrap();
            let mut sender = Connection::from_stream(left).unwrap();
            if queued {
                sender.queue_output();
            }
            let mut receiver = Connection::from_stream(right).unwrap();
            receiver.register_fd_event(3, 1, 2);
            let mut files: Vec<std::fs::File> = (0..2u8)
                .map(|index| {
                    let mut file = crystal_sys::shm::memfd("crystal-wayland-test").unwrap();
                    file.write_all(&[index]).unwrap();
                    file
                })
                .collect();
            let fds: Vec<_> = files.iter().map(AsFd::as_fd).collect();
            sender
                .send_fds(3, 1, Arguments::new().uint(5), &fds)
                .unwrap();
            sender.send(4, 0, Arguments::new()).unwrap();
            let message = receiver.receive().unwrap();
            assert_eq!(message.body, 5u32.to_ne_bytes());
            assert_eq!(message.fds.len(), 2);
            for (index, fd) in message.fds.into_iter().enumerate() {
                let mut file = std::fs::File::from(fd);
                file.rewind().unwrap();
                let mut byte = [0u8; 1];
                file.read_exact(&mut byte).unwrap();
                assert_eq!(byte[0], index as u8, "queued {queued}");
            }
            assert_eq!(receiver.receive().unwrap().sender_id, 4);
            files.clear();
        }
    }

    #[test]
    fn a_stalled_peer_gets_every_message_and_descriptor_in_order() {
        use std::io::{Read, Seek, Write};
        let (left, right) = UnixStream::pair().unwrap();
        left.set_nonblocking(true).unwrap();
        let mut sender = Connection::from_stream(left).unwrap();
        sender.queue_output();
        let mut receiver = Connection::from_stream(right).unwrap();
        receiver.register_fd_event(3, 1, 1);
        // Far more than the socket holds, with large frames that are sent
        // in parts and a descriptor on every 40th message.
        let padding = [7u8; 600];
        const COUNT: u32 = 1200;
        for index in 0..COUNT {
            if index % 40 == 0 {
                let mut file = crystal_sys::shm::memfd("crystal-wayland-test").unwrap();
                file.write_all(&index.to_ne_bytes()).unwrap();
                sender
                    .send_fd(3, 1, Arguments::new().uint(index), file.as_fd())
                    .unwrap();
            } else {
                sender
                    .send(4, 0, Arguments::new().uint(index).array(&padding))
                    .unwrap();
            }
        }
        assert!(sender.has_queued_output());
        for index in 0..COUNT {
            let message = loop {
                match receiver.try_receive().unwrap() {
                    Some(message) => break message,
                    None => sender.flush().unwrap(),
                }
            };
            check(index, message);
        }
        fn check(index: u32, message: Message) {
            assert_eq!(Reader::new(&message.body).uint().unwrap(), index);
            assert_eq!(
                message.sender_id,
                if index.is_multiple_of(40) { 3 } else { 4 }
            );
            for fd in message.fds {
                let mut file = std::fs::File::from(fd);
                file.rewind().unwrap();
                let mut bytes = [0; 4];
                file.read_exact(&mut bytes).unwrap();
                assert_eq!(u32::from_ne_bytes(bytes), index);
            }
        }
        assert!(!sender.has_queued_output());
    }

    #[test]
    fn output_for_a_peer_that_never_reads_is_bounded() {
        let (left, _right) = UnixStream::pair().unwrap();
        left.set_nonblocking(true).unwrap();
        let mut sender = Connection::from_stream(left).unwrap();
        sender.queue_output();
        let payload = [0u8; 4096];
        let error = (0..10_000)
            .find_map(|_| sender.send(4, 0, Arguments::new().array(&payload)).err())
            .expect("the queue must be bounded");
        assert_eq!(
            error.get_ref().and_then(|e| e.downcast_ref::<WireError>()),
            Some(&WireError::OutputFull)
        );
        assert!(sender.output.as_ref().unwrap().bytes.len() <= MAX_OUTPUT_BYTES);
    }

    #[test]
    fn try_receive_never_blocks_and_reports_buffered_frames() {
        let (left, right) = UnixStream::pair().unwrap();
        let mut sender = Connection::from_stream(left).unwrap();
        let mut receiver = Connection::from_stream(right).unwrap();
        assert!(receiver.try_receive().unwrap().is_none());
        sender.send(5, 0, Arguments::new()).unwrap();
        sender.send(6, 0, Arguments::new()).unwrap();
        assert_eq!(receiver.try_receive().unwrap().unwrap().sender_id, 5);
        assert!(receiver.has_buffered_message());
        assert_eq!(receiver.try_receive().unwrap().unwrap().sender_id, 6);
        assert!(!receiver.has_buffered_message());
        assert!(receiver.try_receive().unwrap().is_none());
    }

    #[test]
    fn undecoded_bytes_are_bounded() {
        let mut decoder = Decoder::new(1);
        let chunk = vec![0u8; MAX_BUFFERED_BYTES];
        decoder.push(&chunk, []).unwrap();
        assert_eq!(decoder.push(&[1], []), Err(WireError::BufferFull));

        // Connection::receive fails with InvalidData/BufferFull if a peer
        // stalls decoding by withholding an expected FD and floods bytes.
        let (left, right) = UnixStream::pair().unwrap();
        let mut sender = Connection::from_stream(left).unwrap();
        let mut receiver = Connection::from_stream(right).unwrap();
        receiver.register_fd_event(3, 1, 1);
        let payload = vec![0u8; 4096];
        let writer = std::thread::spawn(move || {
            // First frame expects an FD that we withhold.
            let _ = sender.send(3, 1, Arguments::new().array(&payload));
            for _ in 0..(MAX_BUFFERED_BYTES / payload.len() + 2) {
                if sender.send(4, 0, Arguments::new().array(&payload)).is_err() {
                    break;
                }
            }
        });
        let err = receiver.receive().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(
            err.get_ref().and_then(|e| e.downcast_ref::<WireError>()),
            Some(&WireError::BufferFull)
        );
        drop(receiver);
        writer.join().unwrap();
    }
}
