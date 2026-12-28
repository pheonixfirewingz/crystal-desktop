//! The pixels: one frame of the screen, and where the windows are, from
//! `crystal_capture_v1`. The compositor offers that global only on the
//! connection it made when it started this process (descriptor 3,
//! `CRYSTAL_CAPTURE_FD`) and on connections passed in over that one with
//! `connect`; every other process, the shell included, gets nothing. Each
//! grab, stream, or window list has a connection of its own made that way.

use crystal_sys::fd::AsFd;
use crystal_sys::poll::{PollFd, Waker};
use crystal_wayland::{Arguments, Connection, Reader};
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const CAPTURE: u32 = 3;
const SYNC: u32 = 4;
const VERSION: u32 = 1;
const REQ_CAPTURE: u16 = 1;
const REQ_LIST_WINDOWS: u16 = 2;
const REQ_CONNECT: u16 = 3;
const EVT_DONE: u16 = 0;
const EVT_WINDOW: u16 = 1;
const EVT_WINDOWS_DONE: u16 = 2;
/// Largest frame accepted (8K).
const MAX_SIDE: u32 = 8192;

/// One frame: premultiplied ARGB.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u32>,
}

impl Frame {
    /// The part of the frame inside `(x, y, width, height)`, clamped to
    /// the frame and at least one pixel.
    pub fn crop(&self, x: i32, y: i32, width: u32, height: u32) -> Frame {
        let expected = (self.width as usize).saturating_mul(self.height as usize);
        if self.width == 0 || self.height == 0 || self.pixels.len() < expected {
            return Frame {
                width: 0,
                height: 0,
                pixels: Vec::new(),
            };
        }
        // `max(0)` makes the casts lossless; the origin stays on the frame.
        let x0 = (x.max(0) as u32).min(self.width.saturating_sub(1));
        let y0 = (y.max(0) as u32).min(self.height.saturating_sub(1));
        let x1 = x0.saturating_add(width).min(self.width);
        let y1 = y0.saturating_add(height).min(self.height);
        let (w, h) = ((x1 - x0).max(1), (y1 - y0).max(1));
        let mut pixels = Vec::with_capacity((w * h) as usize);
        for row in y0..y0 + h {
            let start = (row * self.width + x0) as usize;
            pixels.extend_from_slice(&self.pixels[start..start + w as usize]);
        }
        Frame {
            width: w,
            height: h,
            pixels,
        }
    }

    /// The frame encoded as a PNG file.
    pub fn png(&self) -> io::Result<Vec<u8>> {
        crystal_renderer::encode_png(self.width, self.height, &self.pixels)
    }

    /// The colour at `(x, y)` as 0–1 sRGB, unpremultiplied; `None` outside
    /// the frame.
    pub fn colour(&self, x: u32, y: u32) -> Option<(f64, f64, f64)> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let pixel = *self.pixels.get((y * self.width + x) as usize)?;
        let alpha = (pixel >> 24) & 0xff;
        let channel = |shift: u32| {
            let value = (pixel >> shift) & 0xff;
            if alpha == 0 {
                0.0
            } else {
                (f64::from(value) * 255.0 / f64::from(alpha)).min(255.0) / 255.0
            }
        };
        Some((channel(16), channel(8), channel(0)))
    }
}

/// A window on the current workspace, in logical pixels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub title: String,
}

/// The connection the compositor made for this process, with
/// `crystal_capture_v1` bound; it only passes in the others.
static ROOT: Mutex<Option<Connection>> = Mutex::new(None);

/// Takes the compositor's connection on descriptor 3 and binds the capture
/// global on it. Runs first in `main`, before anything else is opened, so
/// the descriptor is not passed on to programs this process starts.
pub fn take_root() -> io::Result<()> {
    let stream = crystal_sys::net::take_inherited_stream(3)?;
    let session = Session::bind(Connection::from_stream(stream)?)?;
    *ROOT.lock().unwrap_or_else(PoisonError::into_inner) = Some(session.connection);
    Ok(())
}

struct Session {
    connection: Connection,
}

impl Session {
    /// A new capture connection, passed in over the root one.
    fn open() -> io::Result<Self> {
        let ours = {
            let mut root = ROOT.lock().unwrap_or_else(PoisonError::into_inner);
            let root = root.as_mut().ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "no capture connection: crystal-capture captures only when the compositor \
                     starts it",
                )
            })?;
            // The root connection is only written to; drop what it was sent.
            while root.try_receive()?.is_some() {}
            let (ours, theirs) = crystal_sys::net::UnixStream::pair()?;
            root.send_fd(CAPTURE, REQ_CONNECT, Arguments::new(), theirs.as_fd())?;
            drop(theirs);
            ours
        };
        Self::bind(Connection::from_stream(ours)?)
    }

    /// Binds `crystal_capture_v1` on `connection`.
    fn bind(mut connection: Connection) -> io::Result<Self> {
        connection.send(DISPLAY, 1, Arguments::new().new_id(REGISTRY))?;
        connection.send(DISPLAY, 0, Arguments::new().new_id(SYNC))?;
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut bound = false;
        loop {
            let message = receive(&mut connection, deadline)?;
            if message.sender_id == REGISTRY && message.opcode == 0 {
                let mut reader = Reader::new(&message.body);
                let name = reader.uint()?;
                if reader.string()? == "crystal_capture_v1" {
                    connection.send(
                        REGISTRY,
                        0,
                        Arguments::new()
                            .uint(name)
                            .string("crystal_capture_v1")
                            .uint(VERSION)
                            .new_id(CAPTURE),
                    )?;
                    bound = true;
                }
            } else if message.sender_id == SYNC {
                break;
            } else if message.sender_id == DISPLAY && message.opcode == 0 {
                return Err(io::Error::other("the compositor refused the capture"));
            }
        }
        if !bound {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the compositor offers no capture on this connection (it was not made \
                 for a root-owned crystal-capture the compositor started)",
            ));
        }
        Ok(Self { connection })
    }
}

/// The next message on `connection`, or `TimedOut` at `deadline`.
pub(crate) fn receive(
    connection: &mut Connection,
    deadline: Instant,
) -> io::Result<crystal_wayland::Message> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "the compositor did not answer",
            ));
        }
        if !connection.has_buffered_message() {
            let mut fds = [crystal_sys::poll::PollFd::readable(connection.as_fd())];
            if crystal_sys::poll::wait(&mut fds, Some(remaining))? == 0 {
                continue;
            }
        }
        if let Some(message) = connection.try_receive()? {
            return Ok(message);
        }
    }
}

/// One frame of the whole screen.
pub fn frame() -> io::Result<Frame> {
    let mut grabber = Grabber::open()?;
    let mut bytes = Vec::new();
    let (width, height) = grabber
        .next(false, &mut bytes)?
        .ok_or_else(|| io::Error::other("the compositor sent no frame"))?;
    let pixels = bytes
        .chunks_exact(4)
        .map(|px| u32::from_le_bytes([px[0], px[1], px[2], px[3]]))
        .collect();
    Ok(Frame {
        width,
        height,
        pixels,
    })
}

const FLAG_CHANGED_ONLY: u32 = 1;
/// With `FLAG_CHANGED_ONLY`: the compositor holds the request until it
/// draws a new frame.
const FLAG_NEXT_CHANGE: u32 = 2;
const STATUS_OK: u32 = 0;
const STATUS_UNCHANGED: u32 = 2;

/// Frames one after another on one connection and one memory file, for
/// streams and recordings.
pub struct Grabber {
    session: Session,
    file: std::fs::File,
    next_id: u32,
}

impl Grabber {
    pub fn open() -> io::Result<Self> {
        Ok(Self {
            session: Session::open()?,
            file: crystal_sys::shm::memfd("crystal-capture")?,
            next_id: 1,
        })
    }

    /// The next frame as little-endian BGRA bytes in `bytes`, and its size;
    /// `None` when `changed_only` and nothing was drawn since the last one
    /// (then `bytes` still holds that one, and nothing was copied).
    pub fn next(
        &mut self,
        changed_only: bool,
        bytes: &mut Vec<u8>,
    ) -> io::Result<Option<(u32, u32)>> {
        let flags = if changed_only { FLAG_CHANGED_ONLY } else { 0 };
        let id = self.request(flags)?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let message = receive(&mut self.session.connection, deadline)?;
            if let Some(done) = self.done(&message, id, bytes)? {
                return Ok(done);
            }
        }
    }

    /// The next frame the compositor draws (as [`Grabber::next`]), waiting
    /// as long as the screen stays still: the compositor holds the request
    /// until then, so a still screen wakes neither process. `Ok(None)` when
    /// `stop` is rung first.
    pub fn next_change(
        &mut self,
        bytes: &mut Vec<u8>,
        stop: &Waker,
    ) -> io::Result<Option<(u32, u32)>> {
        let mut id = self.request(FLAG_CHANGED_ONLY | FLAG_NEXT_CHANGE)?;
        loop {
            if !self.session.connection.has_buffered_message() {
                let stopped = {
                    let mut fds = [
                        PollFd::readable(self.session.connection.as_fd()),
                        PollFd::readable(stop.as_fd()),
                    ];
                    crystal_sys::poll::wait(&mut fds, None)?;
                    fds[1].is_ready()
                };
                if stopped {
                    return Ok(None);
                }
            }
            let Some(message) = self.session.connection.try_receive()? else {
                continue;
            };
            match self.done(&message, id, bytes)? {
                Some(Some(size)) => return Ok(Some(size)),
                // Too many requests were held: ask again.
                Some(None) => id = self.request(FLAG_CHANGED_ONLY | FLAG_NEXT_CHANGE)?,
                None => {}
            }
        }
    }

    /// Sends a capture request; returns its id.
    fn request(&mut self, flags: u32) -> io::Result<u32> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.session.connection.send_fd(
            CAPTURE,
            REQ_CAPTURE,
            Arguments::new().uint(id).uint(flags),
            self.file.as_fd(),
        )?;
        Ok(id)
    }

    /// For the `done` of request `id`: `Some(None)` unchanged, or
    /// `Some(Some(size))` with the frame read into `bytes`. `None` for any
    /// other message.
    fn done(
        &mut self,
        message: &crystal_wayland::Message,
        id: u32,
        bytes: &mut Vec<u8>,
    ) -> io::Result<Option<Option<(u32, u32)>>> {
        if message.sender_id != CAPTURE || message.opcode != EVT_DONE {
            return Ok(None);
        }
        let mut reader = Reader::new(&message.body);
        let (done, width, height, status) = (
            reader.uint()?,
            reader.uint()?,
            reader.uint()?,
            reader.uint()?,
        );
        if done != id {
            return Ok(None);
        }
        match status {
            STATUS_UNCHANGED => Ok(Some(None)),
            STATUS_OK => {
                read_bytes(&mut self.file, width, height, bytes)?;
                Ok(Some(Some((width, height))))
            }
            _ => Err(io::Error::other(
                "the compositor could not capture the screen",
            )),
        }
    }
}

fn read_bytes(
    file: &mut std::fs::File,
    width: u32,
    height: u32,
    bytes: &mut Vec<u8>,
) -> io::Result<()> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad frame size"));
    }
    file.seek(SeekFrom::Start(0))?;
    let mut header = [0u8; 8];
    file.read_exact(&mut header)?;
    // Filled in place: one buffer for the whole stream.
    bytes.resize((width * height * 4) as usize, 0);
    file.read_exact(bytes)
}

/// The windows on the current workspace and the output scale (×120).
pub fn windows() -> io::Result<(Vec<Window>, u32)> {
    let mut session = Session::open()?;
    session
        .connection
        .send(CAPTURE, REQ_LIST_WINDOWS, Arguments::new())?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut windows = Vec::new();
    loop {
        let message = receive(&mut session.connection, deadline)?;
        if message.sender_id != CAPTURE {
            continue;
        }
        let mut reader = Reader::new(&message.body);
        match message.opcode {
            EVT_WINDOW => windows.push(Window {
                x: reader.int()?,
                y: reader.int()?,
                width: reader.uint()?,
                height: reader.uint()?,
                title: reader.string()?.to_owned(),
            }),
            EVT_WINDOWS_DONE => return Ok((windows, reader.uint()?.max(120))),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crops_and_reads_colours() {
        let frame = Frame {
            width: 3,
            height: 2,
            pixels: vec![0xff00_0000, 0xffff_0000, 0x8080_0000, 1, 2, 3],
        };
        let part = frame.crop(1, 0, 5, 1);
        assert_eq!((part.width, part.height), (2, 1));
        assert_eq!(part.pixels, vec![0xffff_0000, 0x8080_0000]);
        assert_eq!(frame.colour(1, 0), Some((1.0, 0.0, 0.0)));
        assert_eq!(frame.colour(2, 0).unwrap().0, 1.0, "unpremultiplied");
        assert_eq!(frame.colour(9, 9), None);
        assert_eq!(
            frame.colour(3, 0),
            None,
            "past the row end, not the next row"
        );
        assert_eq!(frame.crop(1, 1, u32::MAX, u32::MAX).pixels, vec![2, 3]);
        assert_eq!(
            frame.crop(3, 2, 4, 4).pixels,
            vec![3],
            "origin past the end"
        );
        let empty = Frame {
            width: 0,
            height: 0,
            pixels: Vec::new(),
        };
        assert_eq!(empty.crop(0, 0, 10, 10), empty);
        let zero_h = Frame {
            width: 4,
            height: 0,
            pixels: Vec::new(),
        };
        assert_eq!(zero_h.crop(0, 0, 2, 2), empty);
    }
}
