//! Live frames into GStreamer (`gst-launch-1.0`, from the host): a PipeWire
//! video node for screen sharing (`pipewiresink`, found by name and handed
//! to the portal), or an encoder writing a recording.
//!
//! One thread pumps frames at a steady rate while the stream runs; a frame
//! the compositor did not redraw is not copied again (`changed_only`), and
//! the last one is sent instead. Nothing runs once the stream stops.

use crate::grab::Grabber;
use crystal_sys::fd::AsFd;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Frames per second shared and recorded.
pub const RATE: u32 = 15;
/// Bounded wait for the pump thread to close stdin before killing a stalled pipeline.
const PUMP_STOP_TIMEOUT: Duration = Duration::from_secs(2);
/// Bounded wait for GStreamer to finalize a recording after stdin closes.
const FINISH_TIMEOUT: Duration = Duration::from_secs(5);

/// GStreamer, from root-owned system directories only.
pub fn gst() -> Option<PathBuf> {
    ["/usr/bin/gst-launch-1.0", "/bin/gst-launch-1.0"]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

/// A video encoder and container GStreamer has, in order of preference.
#[derive(Debug, PartialEq, Eq)]
pub struct Encoder {
    /// Pipeline elements after `videoconvert`, ending in the muxer.
    pub elements: &'static [&'static str],
    pub extension: &'static str,
    /// Elements that must be installed.
    needs: &'static [&'static str],
}

const ENCODERS: [Encoder; 4] = [
    Encoder {
        elements: &["vp8enc", "deadline=1", "cpu-used=8", "!", "webmmux"],
        extension: "webm",
        needs: &["vp8enc", "webmmux"],
    },
    Encoder {
        elements: &["vah264enc", "!", "h264parse", "!", "mp4mux"],
        extension: "mp4",
        needs: &["vah264enc", "h264parse", "mp4mux"],
    },
    Encoder {
        elements: &[
            "x264enc",
            "speed-preset=veryfast",
            "tune=zerolatency",
            "!",
            "h264parse",
            "!",
            "mp4mux",
        ],
        extension: "mp4",
        needs: &["x264enc", "h264parse", "mp4mux"],
    },
    Encoder {
        elements: &["openh264enc", "!", "h264parse", "!", "mp4mux"],
        extension: "mp4",
        needs: &["openh264enc", "h264parse", "mp4mux"],
    },
];

/// The first encoder whose elements are all installed.
pub fn encoder() -> Option<&'static Encoder> {
    let inspect = ["/usr/bin/gst-inspect-1.0", "/bin/gst-inspect-1.0"]
        .into_iter()
        .map(Path::new)
        .find(|path| path.is_file())?;
    let has = |element: &str| {
        Command::new(inspect)
            .args(["--exists", element])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    };
    ENCODERS.iter().find(|e| e.needs.iter().all(|n| has(n)))
}

/// Where a stream's frames go.
#[derive(Clone, Copy, Debug)]
pub enum Sink<'a> {
    /// A PipeWire `Video/Source` node with this `node.name`.
    PipeWire(&'a str),
    /// A recording with the given encoder, finished when the stream stops.
    File(&'a Path, &'a Encoder),
}

/// `gst-launch-1.0` arguments: raw BGRA frames on stdin into `sink`.
fn pipeline_args(width: u32, height: u32, sink: &Sink<'_>) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-q".into(),
        "-e".into(),
        "fdsrc".into(),
        "fd=0".into(),
        "!".into(),
        "rawvideoparse".into(),
        format!("width={width}"),
        format!("height={height}"),
        "format=bgra".into(),
        format!("framerate={RATE}/1"),
        "!".into(),
        "videoconvert".into(),
        "!".into(),
    ];
    match sink {
        Sink::PipeWire(name) => {
            args.extend([
                "pipewiresink".into(),
                "mode=provide".into(),
                format!(
                    "stream-properties=props,media.class=Video/Source,node.name={name},\
                     node.description=Crystal-screen,media.role=Screen"
                ),
            ]);
        }
        Sink::File(path, encoder) => {
            args.extend(encoder.elements.iter().map(|e| (*e).to_owned()));
            args.extend([
                "!".into(),
                "filesink".into(),
                format!("location={}", path.display()),
            ]);
        }
    }
    args
}

/// A running GStreamer pipeline fed by a frame pump thread. Dropping it
/// stops the pump and reaps GStreamer.
pub struct Stream {
    /// The frame size in pixels.
    pub size: (u32, u32),
    child: Child,
    pump: Option<JoinHandle<()>>,
    stop: Arc<AtomicBool>,
    /// Rung by the pump when it stops (asked to, or the screen or the
    /// encoder went away).
    pub ended: Arc<crystal_sys::poll::Waker>,
    reaped: bool,
}

impl Stream {
    /// Starts GStreamer and the frame pump.
    pub fn start(sink: Sink<'_>) -> io::Result<Self> {
        let gst = gst().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "this needs gst-launch-1.0 in /usr/bin",
            )
        })?;
        let mut grabber = Grabber::open()?;
        let mut bytes = Vec::new();
        let (width, height) = grabber
            .next(false, &mut bytes)?
            .ok_or_else(|| io::Error::other("the compositor sent no frame"))?;
        let args = pipeline_args(width, height, &sink);
        let stop = Arc::new(AtomicBool::new(false));
        let ended = Arc::new(crystal_sys::poll::Waker::new()?);
        let mut child = Command::new(gst)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("no GStreamer input"))?;
        let (pump_stop, pump_ended) = (Arc::clone(&stop), Arc::clone(&ended));
        let spawned = std::thread::Builder::new()
            .name("capture-pump".into())
            .spawn(move || {
                let interval = Duration::from_secs(1) / RATE;
                let mut next = Instant::now();
                while !pump_stop.load(Ordering::Relaxed) {
                    if stdin.write_all(&bytes).is_err() {
                        break;
                    }
                    next += interval;
                    match next.checked_duration_since(Instant::now()) {
                        Some(wait) => std::thread::sleep(wait),
                        None => next = Instant::now(),
                    }
                    match grabber.next(true, &mut bytes) {
                        Ok(None) => {}
                        Ok(Some(size)) if size == (width, height) => {}
                        // The output changed size or went away.
                        _ => break,
                    }
                }
                pump_ended.wake();
                // Dropping stdin ends the pipeline (end of stream).
            });
        let pump = match spawned {
            Ok(pump) => pump,
            Err(error) => {
                // No pump will close GStreamer's input: end it and reap it.
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        Ok(Self {
            size: (width, height),
            child,
            pump: Some(pump),
            stop,
            ended,
            reaped: false,
        })
    }

    /// Stops the pump and waits boundedly for GStreamer to finish (a recording
    /// is closed properly), falling back to killing it if the pipeline stalls.
    /// Returns whether GStreamer exited cleanly.
    pub fn stop(mut self) -> io::Result<bool> {
        self.stop.store(true, Ordering::Relaxed);
        // Wait boundedly for the pump to finish its current write and drop stdin.
        let pump_deadline = Instant::now() + PUMP_STOP_TIMEOUT;
        let mut pump_done = false;
        while !pump_done {
            let remaining = pump_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            let mut fds = [crystal_sys::poll::PollFd::readable(self.ended.as_fd())];
            match crystal_sys::poll::wait(&mut fds, Some(remaining)) {
                Ok(_) if fds[0].is_ready() => pump_done = true,
                Ok(_) => {}
                Err(_) => break,
            }
        }
        if !pump_done {
            self.kill_and_reap();
            return Ok(false);
        }
        if let Some(pump) = self.pump.take() {
            // A panicked pump has dropped stdin all the same.
            let _ = pump.join();
        }
        let Ok(exit) = crystal_sys::process::exit_notifier(&self.child) else {
            self.kill_and_reap();
            return Ok(false);
        };
        let finish_deadline = Instant::now() + FINISH_TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait()? {
                self.reaped = true;
                return Ok(status.success());
            }
            let remaining = finish_deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                self.kill_and_reap();
                return Ok(false);
            }
            let mut fds = [crystal_sys::poll::PollFd::readable(exit.as_fd())];
            if crystal_sys::poll::wait(&mut fds, Some(remaining)).is_err() {
                self.kill_and_reap();
                return Ok(false);
            }
        }
    }

    /// Stops the pump, kills GStreamer immediately, and reaps it. Used for
    /// PipeWire screen shares (no file to finalize), so a stalled GStreamer
    /// cannot block closing other shares.
    pub fn terminate(mut self) {
        self.kill_and_reap();
    }

    fn kill_and_reap(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Kill before joining the pump so a blocked stdin write unblocks at once.
        let _ = self.child.kill();
        if let Some(pump) = self.pump.take() {
            let _ = pump.join();
        }
        if !self.reaped {
            let _ = self.child.wait();
            self.reaped = true;
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if !self.reaped || self.pump.is_some() {
            self.kill_and_reap();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipelines_name_their_sink() {
        let args = pipeline_args(64, 32, &Sink::PipeWire("crystal-x"));
        assert!(args.iter().any(|a| a == "width=64"));
        assert!(args.iter().any(|a| a.contains("node.name=crystal-x")));
        let args = pipeline_args(64, 32, &Sink::File(Path::new("/tmp/r.webm"), &ENCODERS[0]));
        assert!(args.iter().any(|a| a == "location=/tmp/r.webm"));
        assert!(args.iter().any(|a| a == "webmmux"));
    }

    /// Needs a running PipeWire and GStreamer: the node a share hands to
    /// the portal really appears.
    #[test]
    #[ignore]
    fn the_pipewire_node_appears() {
        let name = format!("crystal-capture-test-{}", std::process::id());
        let mut child = Command::new(gst().unwrap())
            .args(pipeline_args(64, 32, &Sink::PipeWire(&name)))
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let frame = vec![0u8; 64 * 32 * 4];
        let writer = std::thread::spawn(move || {
            for _ in 0..60 {
                if stdin.write_all(&frame).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(66));
            }
        });
        let node = crystal_ui::pipewire::wait_for_node(&name, Duration::from_secs(5));
        writer.join().unwrap();
        let _ = child.wait();
        assert!(node.is_ok(), "{node:?}");
    }

    /// Needs GStreamer with an encoder: a recording comes out as a file.
    #[test]
    #[ignore]
    fn a_recording_is_written() {
        let Some(encoder) = encoder() else {
            eprintln!("no GStreamer video encoder installed; skipped");
            return;
        };
        let path = std::env::temp_dir().join(format!(
            "crystal-rec-{}.{}",
            std::process::id(),
            encoder.extension
        ));
        let mut child = Command::new(gst().unwrap())
            .args(pipeline_args(64, 32, &Sink::File(&path, encoder)))
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let frame = vec![0x80u8; 64 * 32 * 4];
        for _ in 0..30 {
            stdin.write_all(&frame).unwrap();
        }
        drop(stdin);
        assert!(child.wait().unwrap().success());
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!(bytes.len() > 64, "a recording with frames in it");
    }
}
