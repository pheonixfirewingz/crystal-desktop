//! The greeter's messages: a little-endian `u32` length, then UTF-8 fields
//! separated by `\x1f` (unit separator), which no user name, prompt, or
//! password typed at a login screen contains.

use std::io::{self, Read, Write};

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

/// Collects messages from a non-blocking stream as bytes arrive.
#[derive(Default)]
pub struct Reader {
    buffer: Vec<u8>,
}

impl Reader {
    /// Reads what is available; returns the whole messages and whether the
    /// peer closed. Malformed input is an error.
    pub fn read(&mut self, stream: &mut impl Read) -> io::Result<(Vec<Vec<String>>, bool)> {
        let mut chunk = [0u8; 4096];
        let mut closed = false;
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => {
                    closed = true;
                    break;
                }
                Ok(n) => {
                    self.buffer.extend_from_slice(&chunk[..n]);
                    if self.oversized() {
                        return Err(too_long());
                    }
                    if self.buffer.len() >= MAX_BUFFERED {
                        break;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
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
    pub fn read_one(&mut self, stream: &mut impl Read) -> io::Result<Option<Vec<String>>> {
        let mut chunk = [0u8; 4096];
        loop {
            if let Some(message) = self.take_next()? {
                return Ok(Some(message));
            }
            if self.oversized() {
                return Err(too_long());
            }
            match stream.read(&mut chunk) {
                Ok(0) => return Ok(None),
                Ok(n) => self.buffer.extend_from_slice(&chunk[..n]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    fn take_next(&mut self) -> io::Result<Option<Vec<String>>> {
        let Some(len) = self.complete() else {
            return Ok(None);
        };
        let body: Vec<u8> = self.buffer.drain(..4 + len).skip(4).collect();
        let text = String::from_utf8(body)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "message is not UTF-8"))?;
        Ok(Some(text.split(SEPARATOR).map(str::to_owned).collect()))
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
        assert_eq!(
            messages,
            [vec!["login", "ada", "crystal"], vec!["answer", "pass word"]]
        );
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
            reader.read_one(&mut slice).unwrap(),
            Some(vec!["prompt".into(), "secret".into(), "Password:".into()])
        );
        assert_eq!(
            reader.read_one(&mut slice).unwrap(),
            Some(vec!["authenticated".into()])
        );
        assert_eq!(reader.read_one(&mut slice).unwrap(), None);
    }
}
