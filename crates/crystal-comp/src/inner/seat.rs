//! `wl_seat`, `wl_pointer`, `wl_keyboard`, `wl_touch`, and pointer gesture requests.

use super::{
    ClientContext, Object, SurfaceRole, ensure_new_id, error, protocol_error, protocol_error_code,
    publish_cursor, read_new_id,
};
use crate::sync::Locked;
use crystal_renderer::icon::CursorShape;
use crystal_wayland::{Connection, Message, Reader};
use std::collections::HashMap;
use std::io;

pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let object = objects
        .get_mut(&message.sender_id)
        .ok_or_else(|| protocol_error("request for unknown object"))?;
    match object {
        Object::Seat { version } => match (message.opcode, *version) {
            (0, version) => {
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "wl_pointer");
                objects.insert(id, Object::Pointer { version });
            }
            (1, version) => {
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "wl_keyboard");
                objects.insert(
                    id,
                    Object::Keyboard {
                        keymap_sent: 0,
                        version,
                    },
                );
            }
            (2, version) => {
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "wl_touch");
                objects.insert(id, Object::Touch { version });
                *context
                    .input
                    .locked()
                    .touch_clients
                    .entry(context.client_id)
                    .or_default() += 1;
            }
            (3, _) => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("unsupported wl_seat request")),
        },
        // wl_touch.release
        Object::Touch { version } => {
            if message.opcode != 0 || *version < 3 {
                return Err(protocol_error("invalid wl_touch opcode"));
            }
            objects.remove(&message.sender_id);
            let mut hub = context.input.locked();
            if let Some(count) = hub.touch_clients.get_mut(&context.client_id) {
                *count = count.saturating_sub(1);
            }
        }
        Object::PointerGestures { version } => match message.opcode {
            // get_swipe_gesture, get_pinch_gesture, get_hold_gesture (v3).
            0 | 1 | 3 => {
                if message.opcode == 3 && *version < 3 {
                    return Err(protocol_error("get_hold_gesture needs version 3"));
                }
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let pointer = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&pointer), Some(Object::Pointer { .. })) {
                    return Err(protocol_error("pointer gesture needs a wl_pointer"));
                }
                let (object, interface) = match message.opcode {
                    0 => (
                        Object::GestureSwipe { pointer },
                        "zwp_pointer_gesture_swipe_v1",
                    ),
                    1 => (
                        Object::GesturePinch { pointer },
                        "zwp_pointer_gesture_pinch_v1",
                    ),
                    _ => (
                        Object::GestureHold { pointer },
                        "zwp_pointer_gesture_hold_v1",
                    ),
                };
                objects.insert(id, object);
                connection.register_interface(id, interface);
            }
            // release (v2)
            2 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid zwp_pointer_gestures_v1 opcode")),
        },
        Object::GestureSwipe { .. } | Object::GesturePinch { .. } | Object::GestureHold { .. } => {
            if message.opcode != 0 {
                return Err(protocol_error("invalid pointer gesture opcode"));
            }
            objects.remove(&message.sender_id);
        }
        Object::Pointer { .. } => match message.opcode {
            0 => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let surface = reader.uint()?;
                let hotspot = (reader.int()?, reader.int()?);
                {
                    // A surface shows the client's own image once it has
                    // one; no surface hides the pointer (games, video
                    // players).
                    let mut hub = context.input.locked();
                    if hub
                        .pointer_focus
                        .is_some_and(|(focus, _)| focus == context.client_id)
                    {
                        let client = context.client_id;
                        hub.client_cursor_shape =
                            (surface == 0).then_some((client, CursorShape::Hidden));
                        hub.cursor_surface = (surface != 0).then_some((client, surface, hotspot));
                        hub.client_cursor = None;
                        if let Some(image) = context.cursor_images.get(&surface) {
                            publish_cursor(&mut hub, client, image.clone(), hotspot);
                        }
                        drop(hub);
                        context.bell.ring_compositor();
                    }
                }
                if surface != 0 {
                    match objects.get_mut(&surface) {
                        Some(Object::Surface { role, .. })
                            if role.is_none() || *role == Some(SurfaceRole::Cursor) =>
                        {
                            *role = Some(SurfaceRole::Cursor);
                        }
                        Some(Object::Surface { .. }) => {
                            return Err(protocol_error_code(
                                error::POINTER_ROLE,
                                "cursor surface already has a role",
                            ));
                        }
                        _ => return Err(protocol_error("cursor is not a wl_surface")),
                    }
                }
            }
            1 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("unsupported wl_pointer request")),
        },
        Object::Keyboard { .. } => {
            if message.opcode == 0 {
                objects.remove(&message.sender_id);
            } else {
                return Err(protocol_error("unsupported wl_keyboard request"));
            }
        }
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}
