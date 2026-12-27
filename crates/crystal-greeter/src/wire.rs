//! The greeter's messages: a little-endian `u32` length, then UTF-8 fields
//! separated by `\x1f` (unit separator), which no user name, prompt, or
//! password typed at a login screen contains.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::ops::Deref;

/// Largest message accepted.
pub const MAX_MESSAGE: usize = 16 * 1024;
/// Bytes buffered by one [`Reader::read`] call. A peer that keeps writing
/// is read again on the next poll instead of growing the buffer without
/// bound (or holding the caller in this loop).
const MAX_BUFFERED: usize = 4 * (4 + MAX_MESSAGE);
const SEPARATOR: char = '\u{1f}';

pub fn encode(fields: &[&str]) -> io::Result<Vec<u8>> {
    if fields.iter().any(|field| field.contains(SEPARATOR)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "separator in a field",
        ));
    }
    // Written straight into one buffer of the final size: a password field
    // is copied once, into bytes `send` zeroes, never into a temporary.
    let separators = fields.len().saturating_sub(1) * SEPARATOR.len_utf8();
    let length = fields.iter().map(|field| field.len()).sum::<usize>() + separators;
    if length > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "message too long",
        ));
    }
    let mut out = Vec::with_capacity(4 + length);
    out.extend_from_slice(&(length as u32).to_le_bytes());
    let mut separator = [0; 4];
    let separator = SEPARATOR.encode_utf8(&mut separator).as_bytes();
    for (index, field) in fields.iter().enumerate() {
        if index > 0 {
            out.extend_from_slice(separator);
        }
        out.extend_from_slice(field.as_bytes());
    }
    debug_assert_eq!(out.len(), out.capacity());
    Ok(out)
}

pub fn send(stream: &mut impl Write, fields: &[&str]) -> io::Result<()> {
    let mut bytes = encode(fields)?;
    let result = stream.write_all(&bytes);
    // Answers may carry a password.
    // `encode` allocates exactly the message, so this covers the buffer.
    crystal_sys::secret::zeroize(&mut bytes);
    result
}

/// Most bytes an [`Outbox`] holds for a peer that is not reading.
const MAX_QUEUED: usize = 4 * (4 + MAX_MESSAGE);

/// Sends messages on a non-blocking stream: what the socket cannot take
/// now waits here, and goes out when the stream is writable again
/// ([`Self::flush`]). Queued bytes are zeroed once written or dropped, as
/// they may hold a password.
#[derive(Default)]
pub struct Outbox {
    queue: VecDeque<Vec<u8>>,
    /// Bytes of the front message already written.
    sent: usize,
    queued: usize,
}

impl Outbox {
    /// Queues one message and writes what the stream takes. An error means
    /// the peer is gone, the message is malformed, or the peer has stopped
    /// reading with [`MAX_QUEUED`] bytes waiting.
    pub fn send(&mut self, stream: &mut impl Write, fields: &[&str]) -> io::Result<()> {
        let mut bytes = encode(fields)?;
        if self.queued + bytes.len() > MAX_QUEUED {
            crystal_sys::secret::zeroize(&mut bytes);
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "the peer is not reading",
            ));
        }
        self.queued += bytes.len();
        self.queue.push_back(bytes);
        self.flush(stream)
    }

    /// Writes queued bytes until the stream would block.
    pub fn flush(&mut self, stream: &mut impl Write) -> io::Result<()> {
        while let Some(front) = self.queue.front_mut() {
            match stream.write(&front[self.sent..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(written) => {
                    self.sent += written;
                    if self.sent == front.len() {
                        self.queued -= front.len();
                        crystal_sys::secret::zeroize(front);
                        self.queue.pop_front();
                        self.sent = 0;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Whether bytes wait for the stream to become writable.
    pub fn pending(&self) -> bool {
        !self.queue.is_empty()
    }
}

impl Drop for Outbox {
    fn drop(&mut self) {
        for bytes in &mut self.queue {
            crystal_sys::secret::zeroize(bytes);
        }
    }
}

/// One message's fields. They may hold a password (an `answer`), so each
/// is zeroed when the message is dropped.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Fields(Vec<String>);

impl Deref for Fields {
    type Target = [String];

    fn deref(&self) -> &[String] {
        &self.0
    }
}

impl Drop for Fields {
    fn drop(&mut self) {
        for field in &mut self.0 {
            crystal_sys::secret::wipe_text(field);
        }
    }
}

impl<const N: usize> PartialEq<[&str; N]> for Fields {
    fn eq(&self, other: &[&str; N]) -> bool {
        self.0.iter().map(String::as_str).eq(other.iter().copied())
    }
}

/// Collects messages from a non-blocking stream as bytes arrive. Bytes
/// that leave the buffer are zeroed, and so is every allocation it
/// outgrows, so no answer stays behind in its spare capacity or in freed
/// memory.
#[derive(Default)]
pub struct Reader {
    buffer: Vec<u8>,
}

impl Drop for Reader {
    fn drop(&mut self) {
        crystal_sys::secret::zeroize(&mut self.buffer);
    }
}

impl Reader {
    /// Reads what is available; returns the whole messages and whether the
    /// peer closed. Malformed input is an error.
    pub fn read(&mut self, stream: &mut impl Read) -> io::Result<(Vec<Fields>, bool)> {
        let mut chunk = [0u8; 4096];
        let mut closed = false;
        let read = loop {
            match stream.read(&mut chunk) {
                Ok(0) => {
                    closed = true;
                    break Ok(());
                }
                Ok(n) => {
                    self.append(&chunk[..n]);
                    if self.oversized() {
                        break Err(too_long());
                    }
                    if self.buffer.len() >= MAX_BUFFERED {
                        break Ok(());
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break Ok(()),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => break Err(error),
            }
        };
        crystal_sys::secret::zeroize(&mut chunk);
        read?;
        let mut messages = Vec::new();
        while let Some(message) = self.take_next()? {
            messages.push(message);
        }
        if self.oversized() {
            return Err(too_long());
        }
        Ok((messages, closed))
    }

    /// Reads one complete message from a blocking stream, or `None` on EOF.
    pub fn read_one(&mut self, stream: &mut impl Read) -> io::Result<Option<Fields>> {
        let mut chunk = [0u8; 4096];
        let result = loop {
            match self.take_next() {
                Ok(Some(message)) => break Ok(Some(message)),
                Ok(None) => {}
                Err(error) => break Err(error),
            }
            if self.oversized() {
                break Err(too_long());
            }
            match stream.read(&mut chunk) {
                Ok(0) => break Ok(None),
                Ok(n) => self.append(&chunk[..n]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => break Err(error),
            }
        };
        crystal_sys::secret::zeroize(&mut chunk);
        result
    }

    /// Appends `bytes`, moving to a larger buffer by hand so the old one
    /// is zeroed rather than left in freed memory.
    fn append(&mut self, bytes: &[u8]) {
        if self.buffer.capacity() - self.buffer.len() < bytes.len() {
            let wanted = (self.buffer.len() + bytes.len()).max(2 * self.buffer.capacity());
            let mut grown = Vec::with_capacity(wanted);
            grown.extend_from_slice(&self.buffer);
            let mut old = std::mem::replace(&mut self.buffer, grown);
            crystal_sys::secret::zeroize(&mut old);
        }
        self.buffer.extend_from_slice(bytes);
    }

    fn take_next(&mut self) -> io::Result<Option<Fields>> {
        let Some(len) = self.complete() else {
            return Ok(None);
        };
        let end = 4 + len;
        let parsed = std::str::from_utf8(&self.buffer[4..end])
            .map(|text| Fields(text.split(SEPARATOR).map(str::to_owned).collect()))
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "message is not UTF-8"));
        // Moves the rest to the front in place and zeroes the bytes that
        // were left past the new end.
        let total = self.buffer.len();
        self.buffer.copy_within(end.., 0);
        let rest = total - end;
        crystal_sys::secret::zeroize(&mut self.buffer[rest..]);
        self.buffer.truncate(rest);
        parsed.map(Some)
    }

    fn length(&self) -> Option<usize> {
        Some(u32::from_le_bytes(self.buffer.get(..4)?.try_into().ok()?) as usize)
    }

    fn oversized(&self) -> bool {
        self.length().is_some_and(|len| len > MAX_MESSAGE)
    }

    fn complete(&self) -> Option<usize> {
        let len = self.length()?;
        (len <= MAX_MESSAGE && self.buffer.len() >= 4 + len).then_some(len)
    }
}

fn too_long() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "message too long")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_messages() {
        let mut bytes = Vec::new();
        send(&mut bytes, &["login", "ada", "crystal"]).unwrap();
        send(&mut bytes, &["answer", "pass word"]).unwrap();
        assert!(encode(&["a\u{1f}b"]).is_err());
        let mut collect = Reader::default();
        let mut half = &bytes[..6];
        let (messages, closed) = collect.read(&mut half).unwrap();
        assert!(messages.is_empty() && closed);
        let mut collect = Reader::default();
        let mut whole = &bytes[..];
        let (messages, closed) = collect.read(&mut whole).unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0], ["login", "ada", "crystal"]);
        assert_eq!(messages[1], ["answer", "pass word"]);
        assert!(closed);
        let mut huge = &u32::MAX.to_le_bytes()[..];
        assert!(Reader::default().read(&mut huge).is_err());
    }

    #[test]
    fn a_flood_is_read_in_bounded_batches() {
        let mut bytes = Vec::new();
        for _ in 0..10_000 {
            send(&mut bytes, &["answer", "x"]).unwrap();
        }
        let mut stream = &bytes[..];
        let mut reader = Reader::default();
        let (first, closed) = reader.read(&mut stream).unwrap();
        assert!(!closed && !first.is_empty() && first.len() < 10_000);
        assert!(reader.buffer.len() < MAX_BUFFERED);
        let mut total = first.len();
        loop {
            let (messages, closed) = reader.read(&mut stream).unwrap();
            total += messages.len();
            if closed {
                break;
            }
        }
        assert_eq!(total, 10_000);
    }

    #[test]
    fn reads_one_message_at_a_time_from_blocking_stream() {
        let mut bytes = Vec::new();
        send(&mut bytes, &["prompt", "secret", "Password:"]).unwrap();
        send(&mut bytes, &["authenticated"]).unwrap();
        let mut slice = &bytes[..];
        let mut reader = Reader::default();
        assert_eq!(
            reader.read_one(&mut slice).unwrap().unwrap(),
            ["prompt", "secret", "Password:"]
        );
        assert_eq!(
            reader.read_one(&mut slice).unwrap().unwrap(),
            ["authenticated"]
        );
        assert_eq!(reader.read_one(&mut slice).unwrap(), None);
    }

    #[test]
    fn a_partial_message_moves_to_the_front() {
        let mut bytes = Vec::new();
        send(&mut bytes, &["answer", "hunter2"]).unwrap();
        send(&mut bytes, &["cancel"]).unwrap();
        let mut reader = Reader::default();
        reader.append(&bytes[..bytes.len() - 3]);
        assert_eq!(reader.take_next().unwrap().unwrap(), ["answer", "hunter2"]);
        assert!(reader.take_next().unwrap().is_none());
        reader.append(&bytes[bytes.len() - 3..]);
        assert_eq!(reader.take_next().unwrap().unwrap(), ["cancel"]);
        assert!(reader.buffer.is_empty());
    }

    /// A stream that takes at most `room` bytes, then would block.
    struct Narrow {
        written: Vec<u8>,
        room: usize,
    }

    impl Write for Narrow {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.room == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let n = bytes.len().min(self.room);
            self.room -= n;
            self.written.extend_from_slice(&bytes[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn the_outbox_keeps_what_a_full_socket_cannot_take() {
        let mut stream = Narrow {
            written: Vec::new(),
            room: 5,
        };
        let mut outbox = Outbox::default();
        outbox.send(&mut stream, &["select", "ada"]).unwrap();
        outbox.send(&mut stream, &["session", "crystal"]).unwrap();
        assert!(outbox.pending());
        stream.room = usize::MAX;
        outbox.flush(&mut stream).unwrap();
        assert!(!outbox.pending());
        let mut reader = Reader::default();
        let (messages, _) = reader.read(&mut &stream.written[..]).unwrap();
        assert_eq!(messages[0], ["select", "ada"]);
        assert_eq!(messages[1], ["session", "crystal"]);
        // A peer that never reads is given up on, not buffered for ever.
        stream.room = 0;
        let full = (0..100).find_map(|_| outbox.send(&mut stream, &["x"; 1000]).err());
        assert!(full.is_some());
    }
}
