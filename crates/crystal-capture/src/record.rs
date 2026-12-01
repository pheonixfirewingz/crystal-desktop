//! Screen recording: ask, then stream frames into a GStreamer encoder (a
//! WebM or MP4 file in `~/Videos`, whichever encoder GStreamer has) until the user stops it from the tray icon this
//! process puts in the taskbar (a StatusNotifierItem; activating it stops).
//! Unchanged frames are not copied again; nothing runs after.

use crate::ui::Request;
use crystal_sys::fd::AsFd;
use crystal_ui::dbus::{Bus, BusKind, Kind, Value};
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

const ITEM_PATH: &str = "/StatusNotifierItem";
const ITEM: &str = "org.kde.StatusNotifierItem";

/// Serves the tray icon until `stop` is set (with `wake` rung); activating
/// it sets `stop`. It sleeps on the bus and the waker only.
fn tray(
    stop: Arc<AtomicBool>,
    wake: Arc<crystal_sys::poll::Waker>,
    ended: Arc<crystal_sys::poll::Waker>,
) -> io::Result<()> {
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
            crystal_sys::poll::PollFd::readable(ended.as_fd()),
        ];
        crystal_sys::poll::wait(&mut fds, None)?;
        if fds[2].is_ready() {
            // The recording ended by itself.
            return Ok(());
        }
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
    let encoder = match (crate::stream::gst(), crate::stream::encoder()) {
        (Some(_), Some(encoder)) => encoder,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "recording needs gst-launch-1.0 and a video encoder \
                 (gst-plugins-good for VP8, or an H.264 encoder)",
            ));
        }
    };
    if crate::ask(Request::Record)?.is_none() {
        return Ok(());
    }
    std::thread::sleep(crate::SETTLE);
    let dir = crate::user_dir("XDG_VIDEOS_DIR", "Videos");
    std::fs::create_dir_all(&dir)?;
    let out = dir.join(format!(
        "Recording {}.{}",
        crate::local_stamp(),
        encoder.extension
    ));
    let stream = crate::stream::Stream::start(crate::stream::Sink::File(&out, encoder))?;
    let stop = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(crystal_sys::poll::Waker::new()?);
    let (tray_stop, tray_wake) = (Arc::clone(&stop), Arc::clone(&wake));
    let ended = Arc::clone(&stream.ended);
    let tray_thread = std::thread::spawn(move || tray(tray_stop, tray_wake, ended));
    let result = tray_thread.join();
    let finished = stream.stop()?;
    if let Ok(Err(error)) = result {
        eprintln!("crystal-capture: tray icon: {error}");
    }
    if !finished {
        return Err(io::Error::other("the encoder failed"));
    }
    eprintln!("crystal-capture: saved {}", out.display());
    Ok(())
}
