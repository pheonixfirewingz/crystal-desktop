//! `wp_viewporter` and `wp_viewport` requests.

use super::surface::NO_SURFACE;
use super::{ClientContext, Object, ensure_new_id, error, protocol_error, protocol_error_code};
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
        Object::Viewporter => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error("viewport target is not a surface"));
                }
                if context.surface_index.viewports.contains_key(&surface) {
                    return Err(protocol_error_code(
                        error::VIEWPORTER_VIEWPORT_EXISTS,
                        "surface already has a viewport",
                    ));
                }
                context.surface_index.viewports.insert(surface, id);
                connection.register_interface(id, "wp_viewport");
                objects.insert(
                    id,
                    Object::Viewport {
                        surface,
                        source: None,
                        destination: None,
                    },
                );
            }
            _ => return Err(protocol_error("invalid wp_viewporter opcode")),
        },
        Object::Viewport {
            surface,
            source,
            destination,
        } => match message.opcode {
            0 => {
                let surface = *surface;
                objects.remove(&message.sender_id);
                context.surface_index.remove(surface, message.sender_id);
            }
            1 | 2 if *surface == NO_SURFACE => {
                return Err(protocol_error_code(
                    error::VIEWPORT_NO_SURFACE,
                    "no_surface: the viewport's surface is gone",
                ));
            }
            1 => {
                // `wl_fixed` (24.8) values: all -1.0 unsets the source.
                const MINUS_ONE: i32 = -256;
                let mut reader = Reader::new(&message.body);
                let candidate = (reader.int()?, reader.int()?, reader.int()?, reader.int()?);
                let unset = candidate == (MINUS_ONE, MINUS_ONE, MINUS_ONE, MINUS_ONE);
                if !unset
                    && (candidate.0 < 0 || candidate.1 < 0 || candidate.2 <= 0 || candidate.3 <= 0)
                {
                    return Err(protocol_error_code(
                        error::VIEWPORT_BAD_VALUE,
                        "invalid viewport source",
                    ));
                }
                *source = (!unset).then_some(candidate);
            }
            2 => {
                let mut reader = Reader::new(&message.body);
                let candidate = (reader.int()?, reader.int()?);
                let unset = candidate == (-1, -1);
                if !unset && (candidate.0 <= 0 || candidate.1 <= 0) {
                    return Err(protocol_error_code(
                        error::VIEWPORT_BAD_VALUE,
                        "invalid viewport destination",
                    ));
                }
                *destination = (!unset).then_some(candidate);
            }
            _ => return Err(protocol_error("invalid wp_viewport opcode")),
        },
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}
