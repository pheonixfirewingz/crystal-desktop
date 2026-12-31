//! Live frames into GStreamer (`gst-launch-1.0`, from the host): a PipeWire
//! video node for screen sharing (`pipewiresink`, found by name and handed
//! to the portal), or an encoder writing a recording.
//!
//! One thread pumps frames while the stream runs. A screen share sends a
//! frame only when the compositor draws one (at most [`RATE`] a second):
//! the compositor holds the request while the screen is still, so a still
//! screen wakes nothing. A recording needs a steady rate for its timing, so
//! it asks [`RATE`] times a second; a frame the compositor did not redraw
//! is neither read back nor copied (`changed_only`), and the last one is
//! written again. Frames go to GStreamer without a copy in this process
//! ([`Grabber::send`]). Nothing runs once the stream stops.

use crate::grab::Grabber;
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::{PollFd, Waker};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Frames per second recorded, and the most a share sends.
pub const RATE: u32 = 15;
/// Most of a frame the pipe into GStreamer holds, and what GStreamer reads
/// at once: each time the pipe fills or empties, a process wakes.
const PIPE_BYTES: u32 = 1 << 20;
/// How long a recording may make no progress (its file not growing) while it
/// is finished before its encoder counts as stuck and is killed. A busy
/// machine gets as long as it needs: only a kill loses the recording.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);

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
        format!("blocksize={PIPE_BYTES}"),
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
    /// Rung to stop the pump; it waits for the next frame on this.
    stop: Arc<Waker>,
    /// Rung by the pump when it stops (asked to, or the screen or the
    /// encoder went away).
    pub ended: Arc<Waker>,
    /// The file a recording is written to.
    output: Option<PathBuf>,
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
        let size = grabber
            .next(false)?
            .ok_or_else(|| io::Error::other("the compositor sent no frame"))?;
        let (width, height) = size;
        let args = pipeline_args(width, height, &sink);
        let stop = Arc::new(Waker::new()?);
        let ended = Arc::new(Waker::new()?);
        let mut child = crystal_sys::process::spawn(
            Command::new(gst)
                .args(&args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null()),
        )?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| io::Error::other("no GStreamer input"))?;
        // Never more than a frame, so the pipe is past a frame when the next
        // one is in it ([`Grabber`]). Refused, it works as it is.
        let frame_bytes = width.saturating_mul(height).saturating_mul(4);
        if frame_bytes >= PIPE_BYTES {
            let _ = crystal_sys::pipe::set_capacity(stdin.as_fd(), PIPE_BYTES as usize);
        }
        let (pump_stop, pump_ended) = (Arc::clone(&stop), Arc::clone(&ended));
        let on_damage = matches!(sink, Sink::PipeWire(_));
        let spawned = std::thread::Builder::new()
            .name("capture-pump".into())
            .spawn(move || {
                let interval = Duration::from_secs(1) / RATE;
                let mut next = Instant::now();
                loop {
                    if grabber.send(size, &mut stdin).is_err() {
                        break;
                    }
                    next += interval;
                    // The next frame's deadline, cut short by a stop. A
                    // pump that fell behind only checks for one.
                    let wait = next.checked_duration_since(Instant::now());
                    if wait.is_none() {
                        next = Instant::now();
                    }
                    let mut fds = [PollFd::readable(pump_stop.as_fd())];
                    let stopped = crystal_sys::poll::wait(&mut fds, Some(wait.unwrap_or_default()))
                        .map_or(true, |_| fds[0].is_ready());
                    if stopped {
                        break;
                    }
                    let frame = if on_damage {
                        // Sleeps until the compositor draws, or a stop.
                        match grabber.next_change(&pump_stop) {
                            Ok(None) => break,
                            Ok(Some(drawn)) => {
                                // A share's next frame is due a full
                                // interval after this one, not after the
                                // last one sent long ago.
                                next = next.max(Instant::now());
                                Ok(Some(drawn))
                            }
                            Err(error) => Err(error),
                        }
                    } else {
                        grabber.next(true)
                    };
                    match frame {
                        Ok(None) => {}
                        Ok(Some(drawn)) if drawn == size => {}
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
            output: match sink {
                Sink::PipeWire(_) => None,
                Sink::File(path, _) => Some(path.to_path_buf()),
            },
            reaped: false,
        })
    }

    /// Stops the pump and waits for GStreamer to finish, so a recording is
    /// closed properly. GStreamer is killed only when it makes no progress
    /// for [`STALL_TIMEOUT`]. Returns whether it exited cleanly.
    pub fn stop(mut self) -> io::Result<bool> {
        self.stop.wake();
        // The pump finishes its current write and closes GStreamer's input.
        let pumped = wait_while_growing(self.ended.as_fd(), self.output.as_deref(), STALL_TIMEOUT);
        if !matches!(pumped, Ok(true)) {
            self.kill_and_reap();
            return Ok(false);
        }
        if let Some(pump) = self.pump.take() {
            // A panicked pump has dropped stdin all the same.
            let _ = pump.join();
        }
        let finished = crystal_sys::process::exit_notifier(&self.child).and_then(|exit| {
            wait_while_growing(exit.as_fd(), self.output.as_deref(), STALL_TIMEOUT)
        });
        if !matches!(finished, Ok(true)) {
            self.kill_and_reap();
            return Ok(false);
        }
        let status = self.child.wait()?;
        self.reaped = true;
        Ok(status.success())
    }

    /// Stops the pump, kills GStreamer immediately, and reaps it. Used for
    /// PipeWire screen shares (no file to finalize), so a stalled GStreamer
    /// cannot block closing other shares.
    pub fn terminate(mut self) {
        self.kill_and_reap();
    }

    fn kill_and_reap(&mut self) {
        self.stop.wake();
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

/// Blocks until `fd` is readable (`true`), or until `output` did not grow
/// for `stall` (`false`).
fn wait_while_growing(
    fd: BorrowedFd<'_>,
    output: Option<&Path>,
    stall: Duration,
) -> io::Result<bool> {
    let size = || {
        output
            .and_then(|path| std::fs::metadata(path).ok())
            .map_or(0, |file| file.len())
    };
    let mut seen = size();
    let mut deadline = Instant::now() + stall;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let mut fds = [PollFd::readable(fd)];
        crystal_sys::poll::wait(&mut fds, Some(remaining))?;
        if fds[0].is_ready() {
            return Ok(true);
        }
        if Instant::now() < deadline {
            // A signal interrupted the wait.
            continue;
        }
        let now = size();
        if now == seen {
            return Ok(false);
        }
        seen = now;
        deadline = Instant::now() + stall;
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
    use std::io::Write;

    #[test]
    fn pipelines_name_their_sink() {
        let args = pipeline_args(64, 32, &Sink::PipeWire("crystal-x"));
        assert!(args.iter().any(|a| a == "width=64"));
        assert!(args.iter().any(|a| a.contains("node.name=crystal-x")));
        let args = pipeline_args(64, 32, &Sink::File(Path::new("/tmp/r.webm"), &ENCODERS[0]));
        assert!(args.iter().any(|a| a == "location=/tmp/r.webm"));
        assert!(args.iter().any(|a| a == "webmmux"));
    }

    /// Runs `script` (its argument is an output file) and waits for it like a
    /// recording's encoder, with a short stall limit.
    fn finish(name: &str, script: &str) -> bool {
        let output = std::env::temp_dir().join(format!("crystal-{name}-{}", std::process::id()));
        let mut child = Command::new("sh")
            .args(["-c", script, "sh"])
            .arg(&output)
            .spawn()
            .unwrap();
        let exit = crystal_sys::process::exit_notifier(&child).unwrap();
        let finished =
            wait_while_growing(exit.as_fd(), Some(&output), Duration::from_millis(700)).unwrap();
        let _ = child.kill();
        let _ = child.wait();
        let _ = std::fs::remove_file(&output);
        finished
    }

    #[test]
    fn a_slow_encoder_may_finish_but_a_stuck_one_is_given_up() {
        // Twice the stall limit in all, but the file keeps growing.
        let slow = "for i in 1 2 3 4 5 6 7; do echo x >>\"$1\"; sleep 0.2; done";
        assert!(finish("slow-encoder", slow));
        assert!(!finish("stuck-encoder", "echo x >\"$1\"; exec sleep 30"));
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
