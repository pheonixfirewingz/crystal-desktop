//! `crystal_capture_v1` requests from the root-owned `crystal-capture`.

use super::{
    CaptureRequest, ClientContext, Object, SurfaceKind, capture_wire, protocol_error, truncate_utf8,
};
use crate::sync::Locked;
use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::Ordering;

pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext<'_>,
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
