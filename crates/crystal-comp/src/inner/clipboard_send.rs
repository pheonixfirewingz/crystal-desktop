//! Writes the clipboard data the compositor holds to the apps pasting it.
//!
//! A paste that fits the app's pipe is written at once, in the app's own
//! thread. What is left waits for the app to read, on one thread for all
//! pastes that runs only while something is left.

use super::ClipboardHub;
use crate::sync::Locked;
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::pipe::PeerWriter;
use crystal_sys::poll::{MAX_FDS, PollFd, Waker};
use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

/// Unfinished pastes over all apps, each holding a descriptor and its data.
/// Over this the one that went longest without its app reading ends.
const MAX_TRANSFERS: usize = 16;
/// Unfinished pastes of one app. Over this its oldest ends.
const MAX_CLIENT_TRANSFERS: usize = 4;
/// Threads writing to descriptors that only take blocking writes, one for
/// an app at most.
const MAX_BLOCKING_SENDS: usize = 4;
/// Written to one app before the others get their turn.
const TURN_BYTES: usize = 256 * 1024;
const _: () = assert!(MAX_TRANSFERS < MAX_FDS);

/// What a paste writes.
#[derive(Clone)]
pub(super) enum Payload {
    Text(Arc<str>),
    Bytes(Arc<[u8]>),
}

impl Payload {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Text(text) => text.as_bytes(),
            Self::Bytes(bytes) => bytes,
        }
    }
}

struct Transfer {
    client: u64,
    payload: Payload,
    written: usize,
    writer: PeerWriter,
}

impl Transfer {
    /// Writes what the app takes now. Answers whether it is still there and
    /// something is left for later.
    fn advance(&mut self) -> bool {
        let bytes = self.payload.bytes();
        let turn = bytes.len().min(self.written + TURN_BYTES);
        while self.written < turn {
            match self.writer.write(&bytes[self.written..turn]) {
                Ok(0) => return false,
                Ok(count) => self.written += count,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return error.kind() == io::ErrorKind::WouldBlock,
            }
        }
        self.written < bytes.len()
    }
}

/// The pastes that did not fit at once (in [`ClipboardHub`]).
#[derive(Default)]
pub(super) struct Sends {
    /// Not yet taken by the thread, oldest first.
    waiting: VecDeque<Transfer>,
    /// Wakes the thread; `None` while there is none.
    waker: Option<Arc<Waker>>,
    /// Apps with a blocking send running.
    blocking: HashSet<u64>,
}

/// Ends pastes until `transfers`, ordered by when their apps last read,
/// keeps the limits.
fn enforce_limits(transfers: &mut VecDeque<Transfer>) {
    let mut index = transfers.len();
    let mut seen = Vec::<u64>::with_capacity(transfers.len());
    while index > 0 {
        index -= 1;
        let client = transfers[index].client;
        if seen.iter().filter(|&&other| other == client).count() >= MAX_CLIENT_TRANSFERS {
            transfers.remove(index);
        } else {
            seen.push(client);
        }
    }
    while transfers.len() > MAX_TRANSFERS {
        transfers.pop_front();
    }
}

/// Writes `payload` to the descriptor `client` sent with its request.
/// Never blocks the calling thread.
pub(super) fn send(
    clipboard: &Arc<Mutex<ClipboardHub>>,
    client: u64,
    payload: Payload,
    fd: OwnedFd,
) {
    let writer = match PeerWriter::new(fd) {
        Ok(writer) => writer,
        Err(fd) => return send_blocking(clipboard, client, payload, fd),
    };
    let mut transfer = Transfer {
        client,
        payload,
        written: 0,
        writer,
    };
    if !transfer.advance() {
        return;
    }
    let mut hub = clipboard.locked();
    hub.sends.waiting.push_back(transfer);
    enforce_limits(&mut hub.sends.waiting);
    if let Some(waker) = &hub.sends.waker {
        waker.wake();
        return;
    }
    let spawned = Waker::new().and_then(|waker| {
        let waker = Arc::new(waker);
        hub.sends.waker = Some(Arc::clone(&waker));
        let clipboard = Arc::clone(clipboard);
        std::thread::Builder::new()
            .name("clipboard-send".into())
            .spawn(move || run(&clipboard, &waker))
            .map(drop)
    });
    if spawned.is_err() {
        hub.sends.waker = None;
        hub.sends.waiting.clear();
    }
}

/// The thread: ends when every paste has.
fn run(clipboard: &Mutex<ClipboardHub>, waker: &Waker) {
    let mut transfers = VecDeque::<Transfer>::new();
    loop {
        waker.drain();
        {
            let mut hub = clipboard.locked();
            transfers.append(&mut hub.sends.waiting);
            if transfers.is_empty() {
                hub.sends.waker = None;
                return;
            }
        }
        enforce_limits(&mut transfers);
        let mut fds = Vec::with_capacity(transfers.len() + 1);
        fds.push(PollFd::readable(waker.as_fd()));
        fds.extend(
            transfers
                .iter()
                .map(|transfer| PollFd::writable(transfer.writer.as_fd())),
        );
        if crystal_sys::poll::wait(&mut fds, None).is_err() {
            // The waiting pastes end, but later ones start a new thread.
            let mut hub = clipboard.locked();
            hub.sends.waker = None;
            hub.sends.waiting.clear();
            return;
        }
        let ready: Vec<bool> = fds[1..].iter().map(PollFd::is_ready).collect();
        drop(fds);
        // Apps that read move to the back, away from the limit.
        let mut read = VecDeque::new();
        let mut unread = VecDeque::with_capacity(transfers.len());
        for (mut transfer, ready) in transfers.drain(..).zip(ready) {
            if !ready {
                unread.push_back(transfer);
            } else if transfer.advance() {
                read.push_back(transfer);
            }
        }
        unread.append(&mut read);
        transfers = unread;
    }
}

/// A descriptor that is neither a pipe nor a socket (a file, a terminal)
/// may block, so it gets a thread. Refused while the app has one already.
fn send_blocking(clipboard: &Arc<Mutex<ClipboardHub>>, client: u64, payload: Payload, fd: OwnedFd) {
    {
        let blocking = &mut clipboard.locked().sends.blocking;
        if blocking.len() >= MAX_BLOCKING_SENDS || !blocking.insert(client) {
            return;
        }
    }
    let hub = Arc::clone(clipboard);
    let spawned = std::thread::Builder::new()
        .name("clipboard-send".into())
        .spawn(move || {
            let _ = File::from(fd).write_all(payload.bytes());
            hub.locked().sends.blocking.remove(&client);
        });
    if spawned.is_err() {
        clipboard.locked().sends.blocking.remove(&client);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystal_sys::pipe::nonblocking_read_pipe;

    fn read_all(mut pipe: &File) -> usize {
        use std::io::Read;
        let (mut total, mut chunk) = (0, vec![0; 1 << 16]);
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => return total,
                Ok(count) => total += count,
                Err(error) => {
                    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
                    let mut fds = [PollFd::readable(pipe.as_fd())];
                    let timeout = Some(std::time::Duration::from_secs(10));
                    assert_ne!(crystal_sys::poll::wait(&mut fds, timeout).unwrap(), 0);
                }
            }
        }
    }

    /// Many apps that never read cannot end the paste of one that does.
    #[test]
    fn the_paste_that_is_read_outlives_stalled_ones() {
        use std::io::Read;
        let hub = Arc::new(Mutex::new(ClipboardHub::default()));
        let payload = Payload::Bytes(vec![7; 4 << 20].into());
        let start = |client| {
            let (reader, writer) = nonblocking_read_pipe().unwrap();
            send(&hub, client, payload.clone(), writer.into());
            reader
        };
        let reading = start(1);
        let mut stalled = Vec::new();
        let (mut total, mut client) = (0, 2);
        let mut chunk = vec![0; 1 << 16];
        loop {
            let mut fds = [PollFd::readable(reading.as_fd())];
            let timeout = Some(std::time::Duration::from_secs(10));
            assert_ne!(crystal_sys::poll::wait(&mut fds, timeout).unwrap(), 0);
            match (&reading).read(&mut chunk).unwrap() {
                0 => break,
                count => total += count,
            }
            // It read, so one more stalled paste ends another stalled one.
            // The thread must have seen the read before the next arrives.
            if client < 40 {
                let mut fds = [PollFd::readable(reading.as_fd())];
                crystal_sys::poll::wait(&mut fds, timeout).unwrap();
                stalled.push(start(client));
                client += 1;
            }
        }
        assert_eq!(total, 4 << 20);
        assert_eq!(client, 40);
        // The oldest stalled ones ended to make room.
        let ended = stalled.iter().filter(|pipe| read_all(pipe) < 4 << 20);
        assert!(ended.count() >= 38 - MAX_TRANSFERS);
    }
}
