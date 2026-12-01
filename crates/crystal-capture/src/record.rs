//! Screen recording: ask, then feed frames to an encoder (`ffmpeg`, from
//! the host) until the user stops it from the tray icon this process puts
//! in the taskbar (a StatusNotifierItem; activating it stops). Frames are
//! taken at a steady rate only while recording; nothing runs after.

use crate::grab;
use crate::ui::Request;
use crystal_sys::fd::AsFd;
use crystal_ui::dbus::{Bus, BusKind, Kind, Value};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Frames per second recorded.
const RATE: u32 = 15;
const ITEM_PATH: &str = "/StatusNotifierItem";
const ITEM: &str = "org.kde.StatusNotifierItem";

/// The encoder, from root-owned system directories only.
fn encoder() -> Option<PathBuf> {
    ["/usr/bin/ffmpeg", "/bin/ffmpeg"]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

/// Serves the tray icon until `stop` is set (with `wake` rung); activating
/// it sets `stop`. It sleeps on the bus and the waker only.
fn tray(stop: Arc<AtomicBool>, wake: Arc<crystal_sys::poll::Waker>) -> io::Result<()> {
    let mut bus = Bus::open(BusKind::Session)?;
    let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
    bus.request_name(&name, 0x4)?;
    bus.call(
        "org.kde.StatusNotifierWatcher",
        "/StatusNotifierWatcher",
        "org.kde.StatusNotifierWatcher",
        "RegisterStatusNotifierItem",
        &[Value::str(name.clone())],
    )?;
    let property = |key: &str| -> Option<Value> {
        Some(match key {
            "Category" => Value::str("ApplicationStatus"),
            "Id" => Value::str("crystal-capture"),
            "Title" => Value::str("Recording the screen — click to stop"),
            "Status" => Value::str("NeedsAttention"),
            "IconName" | "AttentionIconName" => Value::str("media-record"),
            "ItemIsMenu" => Value::Bool(false),
            _ => return None,
        })
    };
    while !stop.load(Ordering::Relaxed) {
        let mut fds = [
            crystal_sys::poll::PollFd::readable(bus.as_fd()),
            crystal_sys::poll::PollFd::readable(wake.as_fd()),
        ];
        crystal_sys::poll::wait(&mut fds, None)?;
        if fds[1].is_ready() || !fds[0].is_ready() {
            continue;
        }
        for call in bus.receive()? {
            if call.kind != Some(Kind::Call) {
                continue;
            }
            match (call.interface.as_str(), call.member.as_str()) {
                ("org.freedesktop.DBus.Properties", "Get") => {
                    let key = call.args.get(1).and_then(Value::as_str).unwrap_or("");
                    match property(key) {
                        Some(value) => bus.reply(&call, &[Value::variant(value)])?,
                        None => bus.reply_error(
                            &call,
                            "org.freedesktop.DBus.Error.UnknownProperty",
                            "Unknown property",
                        )?,
                    }
                }
                ("org.freedesktop.DBus.Properties", "GetAll") => {
                    let props: Vec<(&str, Value)> = [
                        "Category",
                        "Id",
                        "Title",
                        "Status",
                        "IconName",
                        "ItemIsMenu",
                    ]
                    .into_iter()
                    .filter_map(|key| Some((key, property(key)?)))
                    .collect();
                    bus.reply(&call, &[Value::properties(props)])?;
                }
                (ITEM, "Activate" | "SecondaryActivate" | "ContextMenu") => {
                    stop.store(true, Ordering::Relaxed);
                    bus.reply(&call, &[])?;
                }
                _ if call.path == ITEM_PATH => bus.reply(&call, &[])?,
                _ => {}
            }
        }
    }
    Ok(())
}

pub fn run() -> io::Result<()> {
    let Some(ffmpeg) = encoder() else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "recording needs ffmpeg in /usr/bin",
        ));
    };
    if crate::ask(Request::Record)?.is_none() {
        return Ok(());
    }
    std::thread::sleep(crate::SETTLE);
    let first = grab::frame()?;
    let dir = crate::user_dir("XDG_VIDEOS_DIR", "Videos");
    std::fs::create_dir_all(&dir)?;
    let out = dir.join(format!("Recording {}.mp4", crate::local_stamp()));
    let size = format!("{}x{}", first.width, first.height);
    let mut child = Command::new(&ffmpeg)
        .args([
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "bgra",
            "-s",
            &size,
            "-r",
            &RATE.to_string(),
            "-i",
            "-",
            "-c:v",
            "libx264",
            "-preset",
            "veryfast",
            "-pix_fmt",
            "yuv420p",
        ])
        .arg(Path::new(&out))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()?;
    let stop = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(crystal_sys::poll::Waker::new()?);
    let (tray_stop, tray_wake) = (Arc::clone(&stop), Arc::clone(&wake));
    let tray_thread = std::thread::spawn(move || tray(tray_stop, tray_wake));
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("no encoder input"))?;
    let interval = Duration::from_secs(1) / RATE;
    let mut next = Instant::now();
    let mut frame = first;
    let mut bytes = Vec::with_capacity(frame.pixels.len() * 4);
    while !stop.load(Ordering::Relaxed) {
        bytes.clear();
        bytes.extend(frame.pixels.iter().flat_map(|px| px.to_le_bytes()));
        if stdin.write_all(&bytes).is_err() {
            break;
        }
        next += interval;
        if let Some(wait) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        } else {
            next = Instant::now();
        }
        match grab::frame() {
            Ok(next_frame)
                if (next_frame.width, next_frame.height) == (frame.width, frame.height) =>
            {
                frame = next_frame;
            }
            // The output changed size or went away: the recording ends.
            _ => break,
        }
    }
    stop.store(true, Ordering::Relaxed);
    wake.wake();
    drop(stdin);
    let status = child.wait()?;
    let _ = tray_thread.join();
    if !status.success() {
        return Err(io::Error::other("the encoder failed"));
    }
    eprintln!("crystal-capture: saved {}", out.display());
    Ok(())
}
