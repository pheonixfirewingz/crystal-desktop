//! Clipboard and drag data written to the app that pastes or drops it.
//!
//! What fits the app's pipe is written at once. The rest waits in the
//! app's own poll set ([`crate::client::WaylandRuntime::wait`]) and is
//! written as the pipe drains. Sends are bounded in number and each has a
//! deadline, so an app that never reads holds neither a thread nor memory.

use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use crystal_sys::pipe::PeerWriter;
use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Unfinished sends; over this the oldest ends.
pub(crate) const MAX_SENDS: usize = 8;
/// How long an app may take to read one send.
pub(crate) const SEND_DEADLINE: Duration = Duration::from_secs(30);

struct Send {
    writer: PeerWriter,
    bytes: Arc<[u8]>,
    written: usize,
    deadline: Instant,
}

impl Send {
    /// Writes what the app takes now. Answers whether something is left
    /// and the app is still there.
    fn advance(&mut self) -> bool {
        while self.written < self.bytes.len() {
            match self.writer.write(&self.bytes[self.written..]) {
                Ok(0) => return false,
                Ok(count) => self.written += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return error.kind() == io::ErrorKind::WouldBlock,
            }
        }
        false
    }
}

#[derive(Default)]
pub(crate) struct Sends(VecDeque<Send>);

impl Sends {
    /// Starts writing `bytes` to `fd`, a pipe or socket the paster sent.
    /// Any other descriptor (a file, a terminal) could block, and is
    /// closed unwritten.
    pub(crate) fn start(&mut self, fd: OwnedFd, bytes: Arc<[u8]>, now: Instant) {
        let Ok(writer) = PeerWriter::new(fd) else {
            return;
        };
        let mut send = Send {
            writer,
            bytes,
            written: 0,
            deadline: now + SEND_DEADLINE,
        };
        if !send.advance() {
            return;
        }
        if self.0.len() == MAX_SENDS {
            self.0.pop_front();
        }
        self.0.push_back(send);
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// The descriptors to poll for writing, in order.
    pub(crate) fn fds(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        self.0.iter().map(|send| send.writer.as_fd())
    }

    /// The earliest deadline, while any send is left.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.0.iter().map(|send| send.deadline).min()
    }

    /// Writes the sends whose descriptor `ready` says is writable (or
    /// closed), and ends those finished, gone, or past their deadline.
    pub(crate) fn advance(&mut self, ready: &[bool], now: Instant) {
        let mut index = 0;
        self.0.retain_mut(|send| {
            let is_ready = ready.get(index).copied().unwrap_or(false);
            index += 1;
            if is_ready && !send.advance() {
                return false;
            }
            send.deadline > now
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn ready_all(sends: &Sends) -> Vec<bool> {
        vec![true; sends.len()]
    }

    #[test]
    fn large_sends_are_written_as_the_reader_drains() {
        let (mut reader, writer) = crystal_sys::pipe::nonblocking_read_pipe().unwrap();
        let mut sends = Sends::default();
        let payload: Arc<[u8]> = (0..1024 * 1024).map(|i| i as u8).collect();
        let now = Instant::now();
        sends.start(OwnedFd::from(writer), Arc::clone(&payload), now);
        assert_eq!(sends.len(), 1, "a 1 MiB send cannot fit a pipe at once");
        let mut received = Vec::new();
        let mut buffer = vec![0; 64 * 1024];
        while sends.len() > 0 {
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => received.extend_from_slice(&buffer[..count]),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) => panic!("{error}"),
                }
            }
            let ready = ready_all(&sends);
            sends.advance(&ready, now);
        }
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => received.extend_from_slice(&buffer[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("{error}"),
            }
        }
        assert_eq!(&received[..], &payload[..]);
    }

    #[test]
    fn sends_are_bounded_and_end_at_their_deadline() {
        let payload: Arc<[u8]> = vec![7; 1024 * 1024].into();
        let now = Instant::now();
        let mut sends = Sends::default();
        let mut readers = Vec::new();
        for _ in 0..MAX_SENDS + 3 {
            let (reader, writer) = crystal_sys::pipe::nonblocking_read_pipe().unwrap();
            readers.push(reader);
            sends.start(OwnedFd::from(writer), Arc::clone(&payload), now);
        }
        assert_eq!(sends.len(), MAX_SENDS);
        assert_eq!(sends.deadline(), Some(now + SEND_DEADLINE));
        // Nobody reads: nothing ends before the deadline, all end at it.
        sends.advance(&[false; MAX_SENDS], now + SEND_DEADLINE / 2);
        assert_eq!(sends.len(), MAX_SENDS);
        sends.advance(&[false; MAX_SENDS], now + SEND_DEADLINE);
        assert_eq!(sends.len(), 0);
        assert_eq!(sends.deadline(), None);
    }

    #[test]
    fn a_closed_reader_ends_its_send() {
        let (reader, writer) = crystal_sys::pipe::nonblocking_read_pipe().unwrap();
        let mut sends = Sends::default();
        let now = Instant::now();
        sends.start(OwnedFd::from(writer), vec![1; 1024 * 1024].into(), now);
        assert_eq!(sends.len(), 1);
        drop(reader);
        // A child another test thread is forking can hold a copy of the
        // read end until it execs, so the closed pipe may show a moment
        // later.
        for _ in 0..100 {
            sends.advance(&[true], now);
            if sends.len() == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(sends.len(), 0);
    }
}
