//! `crystal_capture_v1` requests from the `crystal-capture` the compositor
//! started, and `crystal_capture_launcher_v1`, which asks it to start one.

use super::globals::PendingClient;
use super::{
    CaptureLaunch, CaptureRequest, ClientContext, ClientShared, Object, SurfaceKind, capture_wire,
    protocol_error, truncate_utf8,
};
use crate::sync::Locked;
use crystal_sys::net::UnixStream;
use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// Client ids of capture connections, apart from every other range (public
/// clients count up from 1, sandboxed ones from 1 << 48, `crystal-ime`
/// from 1 << 60, a11y consumers from 1 << 62).
pub(super) const CAPTURE_ID_BASE: u64 = 1 << 58;
static NEXT_CAPTURE_ID: AtomicU64 = AtomicU64::new(CAPTURE_ID_BASE);
/// Capture connections served now.
static LIVE: AtomicUsize = AtomicUsize::new(0);

/// Holds one slot in [`LIVE`] until the capture client's [`super::ClientSlot`]
/// finishes.
pub(super) struct LiveGuard;

impl LiveGuard {
    fn try_acquire() -> Option<Self> {
        if LIVE.fetch_add(1, Ordering::AcqRel) >= capture_wire::MAX_CONNECTIONS {
            LIVE.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Self)
    }
}

impl Drop for LiveGuard {
    fn drop(&mut self) {
        LIVE.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Whether `client` is a capture connection the compositor made.
pub(super) fn is_capture_client(client: u64) -> bool {
    (CAPTURE_ID_BASE..CAPTURE_ID_BASE << 1).contains(&client)
}

/// Enqueues `stream` as a capture connection on the inner server's single poll
/// set, unless [`capture_wire::MAX_CONNECTIONS`] are served already (then it is
/// closed).
pub(super) fn serve(stream: UnixStream, shared: ClientShared) {
    let Some(guard) = LiveGuard::try_acquire() else {
        eprintln!("crystal-inner: refused a capture connection: too many");
        return;
    };
    let client_id = NEXT_CAPTURE_ID.fetch_add(1, Ordering::Relaxed);
    shared.pending_clients.push(PendingClient {
        stream,
        client_id,
        trusted_shell: false,
        security_context: None,
        label: "capture connection",
        capture_guard: Some(guard),
    });
    shared.bell.ring_server();
}

/// `crystal_capture_launcher_v1`: records the launch for the compositor's
/// loop, which starts its own `crystal-capture` (or does nothing while
/// enough run).
pub(super) fn dispatch_launcher(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: &Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    match message.opcode {
        capture_wire::LAUNCHER_REQ_DESTROY => {
            objects.remove(&message.sender_id);
            connection.unregister_interface(message.sender_id);
        }
        capture_wire::LAUNCHER_REQ_LAUNCH => {
            let mode = Reader::new(&message.body).uint()?;
            let launch = CaptureLaunch::from_wire(mode)
                .ok_or_else(|| protocol_error("invalid crystal_capture_launcher_v1 mode"))?;
            context.input.locked().capture_launches[launch.wire() as usize] = true;
        }
        _ => return Err(protocol_error("invalid crystal_capture_launcher_v1 opcode")),
    }
    Ok(())
}

pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let object = objects
        .get_mut(&message.sender_id)
        .ok_or_else(|| protocol_error("request for unknown object"))?;
    match object {
        Object::CrystalCapture => match message.opcode {
            capture_wire::REQ_DESTROY => {
                objects.remove(&message.sender_id);
                connection.unregister_interface(message.sender_id);
            }
            capture_wire::REQ_CAPTURE => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let flags = reader.uint()?;
                let fd = message
                    .fds
                    .pop()
                    .ok_or_else(|| protocol_error("capture is missing its fd"))?;
                let mut input = context.input.locked();
                if input.capture_requests.len() < 4 {
                    input.capture_requests.push_back(CaptureRequest {
                        client: context.client_id,
                        id,
                        flags,
                        fd,
                    });
                } else {
                    input
                        .capture_results
                        .push_back((context.client_id, id, 0, 0, 1));
                }
            }
            capture_wire::REQ_CONNECT => {
                let fd = message
                    .fds
                    .pop()
                    .ok_or_else(|| protocol_error("connect is missing its fd"))?;
                let shared = context
                    .shared_state
                    .clone()
                    .ok_or_else(|| protocol_error("connect is not served here"))?;
                serve(UnixStream::from(fd), shared);
            }
            capture_wire::REQ_LIST_WINDOWS => {
                let windows: Vec<(i32, i32, u32, u32, String)> = {
                    let surfaces = context.shared.locked();
                    let workspace = context.input.locked().active_workspace;
                    surfaces
                        .iter()
                        .filter(|s| {
                            s.kind == SurfaceKind::Application
                                && !s.minimized
                                && s.workspace == workspace
                                && s.width > 0
                                && s.height > 0
                        })
                        .take(64)
                        .map(|s| (s.x, s.y, s.width, s.height, s.title.clone()))
                        .collect()
                };
                let scale = context.output_scale_120.load(Ordering::Acquire);
                for (x, y, width, height, title) in windows {
                    connection.send(
                        message.sender_id,
                        capture_wire::EVT_WINDOW,
                        Arguments::new()
                            .int(x)
                            .int(y)
                            .uint(width)
                            .uint(height)
                            .string(truncate_utf8(&title, 256)),
                    )?;
                }
                connection.send(
                    message.sender_id,
                    capture_wire::EVT_WINDOWS_DONE,
                    Arguments::new().uint(scale),
                )?;
            }
            _ => return Err(protocol_error("invalid crystal_capture_v1 opcode")),
        },
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}
