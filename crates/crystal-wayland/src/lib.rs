//! Wayland wire primitives used for both client and server roles.

pub mod a11y;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use crystal_sys::net::UnixStream;
use crystal_sys::poll::PollFd;

/// Bytes read per `recvmsg`. Messages larger than this arrive in fragments
/// that the decoder reassembles, so the buffer only bounds syscall batching.
const RECEIVE_CHUNK: usize = 16 * 1024;

pub const HEADER_LEN: usize = 8;
pub const MAX_MESSAGE_LEN: usize = u16::MAX as usize;
/// Descriptors a peer may have queued ahead of the messages that consume
/// them. A peer that attaches descriptors to requests that take none would
/// otherwise pin them here until the process runs out.
pub const MAX_QUEUED_FDS: usize = 256;
static TRACE_OUTER: AtomicBool = AtomicBool::new(false);
static TRACE_INNER: AtomicBool = AtomicBool::new(false);

pub fn set_outer_trace(enabled: bool) {
    TRACE_OUTER.store(enabled, Ordering::Relaxed);
}
pub fn set_inner_trace(enabled: bool) {
    TRACE_INNER.store(enabled, Ordering::Relaxed);
}

fn outer_trace_enabled() -> bool {
    TRACE_OUTER.load(Ordering::Relaxed) || std::env::var_os("CRYSTAL_TRACE_OUTER").is_some()
}

fn inner_trace_enabled() -> bool {
    TRACE_INNER.load(Ordering::Relaxed) || std::env::var_os("CRYSTAL_TRACE_INNER").is_some()
}

#[derive(Debug)]
pub struct Message {
    pub sender_id: u32,
    pub opcode: u16,
    pub body: Vec<u8>,
    pub fds: Vec<OwnedFd>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireError {
    InvalidSize(usize),
    UnalignedSize(usize),
    TooManyFds,
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for WireError {}

pub struct Decoder {
    bytes: Vec<u8>,
    fds: VecDeque<OwnedFd>,
    max_fds_per_message: usize,
}

impl Decoder {
    pub fn new(max_fds_per_message: usize) -> Self {
        Self {
            bytes: Vec::new(),
            fds: VecDeque::new(),
            max_fds_per_message,
        }
    }
    pub fn push(
        &mut self,
        bytes: &[u8],
        fds: impl IntoIterator<Item = OwnedFd>,
    ) -> Result<(), WireError> {
        self.bytes.extend_from_slice(bytes);
        self.fds.extend(fds);
        if self.fds.len() > MAX_QUEUED_FDS {
            // Close them now; the connection is unusable after this error.
            self.fds.clear();
            return Err(WireError::TooManyFds);
        }
        Ok(())
    }

    pub fn peek_header(&self) -> Result<Option<(u32, u16)>, WireError> {
        if self.bytes.len() < HEADER_LEN {
            return Ok(None);
        }
        let sender = u32::from_ne_bytes(self.bytes[0..4].try_into().unwrap());
        let word = u32::from_ne_bytes(self.bytes[4..8].try_into().unwrap());
        let size = (word >> 16) as usize;
        if !(HEADER_LEN..=MAX_MESSAGE_LEN).contains(&size) {
            return Err(WireError::InvalidSize(size));
        }
        if size & 3 != 0 {
            return Err(WireError::UnalignedSize(size));
        }
        Ok(Some((sender, word as u16)))
    }

    /// Reports whether the buffered bytes and descriptors hold one complete
    /// frame of the header's size.
    pub fn complete(&self, expected_fds: usize) -> bool {
        self.bytes.len() >= HEADER_LEN
            && self.bytes.len()
                >= (u32::from_ne_bytes(self.bytes[4..8].try_into().unwrap()) >> 16) as usize
            && self.fds.len() >= expected_fds
    }

    /// Decodes one complete frame. `expected_fds` comes from protocol metadata.
    pub fn next(&mut self, expected_fds: usize) -> Result<Option<Message>, WireError> {
        if self.bytes.len() < HEADER_LEN {
            return Ok(None);
        }
        let sender_id = u32::from_ne_bytes(self.bytes[0..4].try_into().unwrap());
        let word = u32::from_ne_bytes(self.bytes[4..8].try_into().unwrap());
        let opcode = word as u16;
        let size = (word >> 16) as usize;
        if !(HEADER_LEN..=MAX_MESSAGE_LEN).contains(&size) {
            return Err(WireError::InvalidSize(size));
        }
        if size & 3 != 0 {
            return Err(WireError::UnalignedSize(size));
        }
        if expected_fds > self.max_fds_per_message {
            return Err(WireError::TooManyFds);
        }
        if self.bytes.len() < size || self.fds.len() < expected_fds {
            return Ok(None);
        }
        let body = self.bytes[HEADER_LEN..size].to_vec();
        self.bytes.drain(..size);
        if self.bytes.is_empty() && self.bytes.capacity() > 4 * RECEIVE_CHUNK {
            // Return memory after a burst of large requests.
            self.bytes = Vec::new();
        }
        let fds = self.fds.drain(..expected_fds).collect();
        Ok(Some(Message {
            sender_id,
            opcode,
            body,
            fds,
        }))
    }
}

pub fn encode(sender_id: u32, opcode: u16, body: &[u8]) -> Result<Vec<u8>, WireError> {
    let size = HEADER_LEN + body.len();
    if size > MAX_MESSAGE_LEN {
        return Err(WireError::InvalidSize(size));
    }
    if size & 3 != 0 {
        return Err(WireError::UnalignedSize(size));
    }
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(&sender_id.to_ne_bytes());
    out.extend_from_slice(&(((size as u32) << 16) | opcode as u32).to_ne_bytes());
    out.extend_from_slice(body);
    Ok(out)
}

#[derive(Default)]
pub struct Arguments(Vec<u8>);

impl Arguments {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn uint(mut self, value: u32) -> Self {
        self.0.extend(value.to_ne_bytes());
        self
    }
    pub fn int(self, value: i32) -> Self {
        self.uint(value as u32)
    }
    pub fn object(self, id: u32) -> Self {
        self.uint(id)
    }
    pub fn new_id(self, id: u32) -> Self {
        self.uint(id)
    }
    pub fn string(mut self, value: &str) -> Self {
        let len = value.len() + 1;
        self.0.extend((len as u32).to_ne_bytes());
        self.0.extend(value.as_bytes());
        self.0.push(0);
        while self.0.len() & 3 != 0 {
            self.0.push(0);
        }
        self
    }
    pub fn optional_string(self, value: Option<&str>) -> Self {
        match value {
            Some(value) => self.string(value),
            None => self.uint(0),
        }
    }
    pub fn array(mut self, value: &[u8]) -> Self {
        self.0.extend((value.len() as u32).to_ne_bytes());
        self.0.extend(value);
        while self.0.len() & 3 != 0 {
            self.0.push(0);
        }
        self
    }
    pub fn finish(self) -> Vec<u8> {
        self.0
    }
}

pub struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }
    pub fn uint(&mut self) -> io::Result<u32> {
        let bytes = self
            .bytes
            .get(self.offset..self.offset + 4)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "short Wayland argument"))?;
        self.offset += 4;
        Ok(u32::from_ne_bytes(bytes.try_into().unwrap()))
    }
    pub fn int(&mut self) -> io::Result<i32> {
        Ok(self.uint()? as i32)
    }
    pub fn string(&mut self) -> io::Result<&'a str> {
        let len = self.uint()? as usize;
        if len == 0 {
            return Ok("");
        }
        let bytes = self
            .bytes
            .get(self.offset..self.offset + len)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "short Wayland string"))?;
        if bytes.last() != Some(&0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unterminated Wayland string",
            ));
        }
        self.offset = (self.offset + len + 3) & !3;
        std::str::from_utf8(&bytes[..len - 1])
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 Wayland string"))
    }
    pub fn array(&mut self) -> io::Result<&'a [u8]> {
        let len = self.uint()? as usize;
        let bytes = self
            .bytes
            .get(self.offset..self.offset + len)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "short Wayland array"))?;
        self.offset = (self.offset + len + 3) & !3;
        Ok(bytes)
    }
}

pub struct Connection {
    stream: UnixStream,
    decoder: Decoder,
    scratch: Vec<u8>,
    fd_events: HashMap<(u32, u16), usize>,
    trace_role: Option<String>,
    interfaces: HashMap<u32, &'static str>,
}
impl Connection {
    pub fn connect(path: &std::path::Path) -> io::Result<Self> {
        let mut connection = Self::from_stream(UnixStream::connect(path)?)?;
        if outer_trace_enabled() {
            connection.trace_role = Some("outer".into());
        }
        Ok(connection)
    }
    pub fn from_stream(stream: UnixStream) -> io::Result<Self> {
        Ok(Self {
            stream,
            decoder: Decoder::new(8),
            scratch: Vec::new(),
            fd_events: HashMap::new(),
            trace_role: inner_trace_enabled().then(|| "inner".into()),
            interfaces: HashMap::new(),
        })
    }
    pub fn set_trace_role(&mut self, role: impl Into<String>) {
        self.trace_role = Some(role.into());
    }
    /// Marks this connection as the host-facing connection. This also clears
    /// an inherited inner trace setting when only inner tracing was requested.
    pub fn mark_outer(&mut self) {
        self.trace_role = outer_trace_enabled().then(|| "outer".into());
    }
    pub fn mark_inner(&mut self, client_id: u64) {
        self.trace_role = inner_trace_enabled().then(|| format!("inner client={client_id}"));
    }
    pub fn register_interface(&mut self, object: u32, interface: &'static str) {
        self.interfaces.insert(object, interface);
    }
    pub fn unregister_interface(&mut self, object: u32) {
        self.interfaces.remove(&object);
        self.fd_events.retain(|&(id, _), _| id != object);
    }
    pub fn register_fd_event(&mut self, object: u32, opcode: u16, count: usize) {
        self.fd_events.insert((object, opcode), count);
    }
    pub fn set_read_timeout(&self, timeout: Option<std::time::Duration>) -> io::Result<()> {
        self.stream.set_read_timeout(timeout)
    }
    pub fn set_nonblocking(&self, enabled: bool) -> io::Result<()> {
        self.stream.set_nonblocking(enabled)
    }
    pub fn send(&mut self, sender: u32, opcode: u16, args: Arguments) -> io::Result<()> {
        let bytes = encode(sender, opcode, &args.finish()).map_err(io::Error::other)?;
        if let Some(role) = self.trace_role.as_deref() {
            eprintln!(
                "{role} -> object={sender} interface={} opcode={opcode} bytes={} fds=0",
                self.interfaces.get(&sender).copied().unwrap_or("unknown"),
                bytes.len()
            );
        }
        crystal_send_plain(&self.stream, &bytes)
    }
    pub fn send_fd(
        &mut self,
        sender: u32,
        opcode: u16,
        args: Arguments,
        fd: BorrowedFd<'_>,
    ) -> io::Result<()> {
        let bytes = encode(sender, opcode, &args.finish()).map_err(io::Error::other)?;
        if let Some(role) = self.trace_role.as_deref() {
            eprintln!(
                "{role} -> object={sender} interface={} opcode={opcode} bytes={} fds=1",
                self.interfaces.get(&sender).copied().unwrap_or("unknown"),
                bytes.len()
            );
        }
        crystal_send_fd(&self.stream, &bytes, fd)
    }
    /// Receives one message, blocking (or failing with `WouldBlock` on a
    /// nonblocking socket) until a complete frame is available.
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
    pub fn has_buffered_message(&self) -> bool {
        match self.decoder.peek_header() {
            Ok(Some(key)) => {
                let expected = self.fd_events.get(&key).copied().unwrap_or(0);
                self.decoder.complete(expected)
            }
            Ok(None) => false,
            // Let the next receive surface the protocol error.
            Err(_) => true,
        }
    }

    fn decode_buffered(&mut self) -> io::Result<Option<Message>> {
        let Some(key) = self.decoder.peek_header().map_err(io::Error::other)? else {
            return Ok(None);
        };
        let expected = self.fd_events.get(&key).copied().unwrap_or(0);
        let Some(message) = self.decoder.next(expected).map_err(io::Error::other)? else {
            return Ok(None);
        };
        if let Some(role) = self.trace_role.as_deref() {
            eprintln!(
                "{role} <- object={} interface={} opcode={} bytes={} fds={}",
                message.sender_id,
                self.interfaces
                    .get(&message.sender_id)
                    .copied()
                    .unwrap_or("unknown"),
                message.opcode,
                message.body.len() + HEADER_LEN,
                message.fds.len()
            );
        }
        Ok(Some(message))
    }

    fn fill(&mut self) -> io::Result<()> {
        if self.scratch.len() != RECEIVE_CHUNK {
            self.scratch.resize(RECEIVE_CHUNK, 0);
        }
        let mut fds = Vec::new();
        let received = crystal_sys::net::recv_with_fds(&self.stream, &mut self.scratch, &mut fds)?;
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
        self.decoder
            .push(&self.scratch[..received.bytes], fds)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }
}

impl AsFd for Connection {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stream.as_fd()
    }
}

fn crystal_send_plain(stream: &UnixStream, bytes: &[u8]) -> io::Result<()> {
    let sent = crystal_sys::net::send(stream, bytes)?;
    check_complete(sent, bytes.len())
}

fn crystal_send_fd(stream: &UnixStream, bytes: &[u8], fd: BorrowedFd<'_>) -> io::Result<()> {
    let sent = crystal_sys::net::send_with_fd(stream, bytes, fd)?;
    check_complete(sent, bytes.len())
}

fn check_complete(sent: usize, expected: usize) -> io::Result<()> {
    if sent != expected {
        Err(io::Error::new(
            io::ErrorKind::WriteZero,
            "partial Wayland sendmsg",
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fragmented_frame_waits_then_decodes() {
        let wire = encode(42, 3, &[1, 2, 3, 4]).unwrap();
        let mut d = Decoder::new(8);
        d.push(&wire[..5], []).unwrap();
        assert!(d.next(0).unwrap().is_none());
        d.push(&wire[5..], []).unwrap();
        let msg = d.next(0).unwrap().unwrap();
        assert_eq!(
            (msg.sender_id, msg.opcode, msg.body),
            (42, 3, vec![1, 2, 3, 4])
        );
    }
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
    fn rejects_bad_alignment() {
        let mut d = Decoder::new(0);
        d.push(&[1, 0, 0, 0, 0, 0, 9, 0, 0], []).unwrap();
        assert!(matches!(d.next(0), Err(WireError::UnalignedSize(9))));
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
    }

    #[test]
    fn nullable_strings_encode_a_zero_length_for_none() {
        let body = Arguments::new()
            .optional_string(None)
            .optional_string(Some("text/plain"))
            .finish();
        assert_eq!(&body[..4], &[0, 0, 0, 0]);
        let mut reader = Reader::new(&body);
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
}
