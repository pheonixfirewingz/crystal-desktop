//! Screen recording: ask, then stream frames into a GStreamer encoder (a
//! WebM or MP4 file in `~/Videos`, whichever encoder GStreamer has) until the user stops it from the tray icon this
//! process puts in the taskbar (a StatusNotifierItem; activating it stops).
//! Unchanged frames are not copied again; nothing runs after.

use crate::stream::{Sink, Stream};
use crate::ui::Request;
use crystal_sys::fd::AsFd;
use crystal_sys::poll::{PollFd, Waker};
use crystal_ui::dbus::{Bus, BusKind, Kind, Value};
use std::io;

const ITEM_PATH: &str = "/StatusNotifierItem";
const ITEM: &str = "org.kde.StatusNotifierItem";
/// `RequestName` flag: fail rather than queue behind another owner.
const DO_NOT_QUEUE: u32 = 0x4;

/// Serves the tray icon until it is activated or `ended` is rung (the
/// recording stopped by itself). It sleeps on the bus and `ended` only.
fn tray(ended: &Waker) -> io::Result<()> {
    let mut bus = Bus::open(BusKind::Session)?;
    let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
    bus.request_name(&name, DO_NOT_QUEUE)?;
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
    loop {
        let mut fds = [
            PollFd::readable(bus.as_fd()),
            PollFd::readable(ended.as_fd()),
        ];
        crystal_sys::poll::wait(&mut fds, None)?;
        if fds[1].is_ready() {
            return Ok(());
        }
        if !fds[0].is_ready() {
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
                    bus.reply(&call, &[])?;
                    return Ok(());
                }
                _ if call.path == ITEM_PATH => bus.reply(&call, &[])?,
                _ => {}
            }
        }
    }
}

/// `--record`: ask, then record until the tray icon is activated.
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
    let stream = Stream::start(Sink::File(&out, encoder))?;
    let tray = tray(&stream.ended);
    let finished = stream.stop()?;
    if let Err(error) = tray {
        eprintln!("crystal-capture: tray icon: {error}");
    }
    if !finished {
        return Err(io::Error::other("the encoder failed"));
    }
    eprintln!("crystal-capture: saved {}", out.display());
    Ok(())
}
