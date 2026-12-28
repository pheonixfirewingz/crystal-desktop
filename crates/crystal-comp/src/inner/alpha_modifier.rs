//! `wp_alpha_modifier_v1` and `wp_alpha_modifier_surface_v1` requests.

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
        Object::AlphaModifier => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error(
                        "wp_alpha_modifier_v1 target is not a wl_surface",
                    ));
                }
                if context.alpha_modifiers.contains_key(&surface) {
                    return Err(protocol_error_code(
                        error::ALPHA_MODIFIER_ALREADY_CONSTRUCTED,
                        "wl_surface already has a wp_alpha_modifier_surface_v1",
                    ));
                }
                context.alpha_modifiers.insert(surface, id);
                connection.register_interface(id, "wp_alpha_modifier_surface_v1");
                objects.insert(
                    id,
                    Object::AlphaModifierSurface {
                        surface: Some(surface),
                    },
                );
            }
            _ => return Err(protocol_error("invalid wp_alpha_modifier_v1 opcode")),
        },
        Object::AlphaModifierSurface { surface } => {
            let surface = *surface;
            match (message.opcode, surface) {
                // The multiplier returns to opaque on the surface's next commit.
                (0, surface) => {
                    objects.remove(&message.sender_id);
                    if let Some(surface) = surface {
                        context.alpha_modifiers.remove(&surface);
                        context.pending_alpha.insert(surface, u32::MAX);
                    }
                }
                (1, Some(surface)) => {
                    let factor = Reader::new(&message.body).uint()?;
                    context.pending_alpha.insert(surface, factor);
                }
                (1, None) => {
                    return Err(protocol_error_code(
                        error::ALPHA_MODIFIER_SURFACE_NO_SURFACE,
                        "wp_alpha_modifier_surface_v1 surface was destroyed",
                    ));
                }
                _ => {
                    return Err(protocol_error(
                        "invalid wp_alpha_modifier_surface_v1 opcode",
                    ));
                }
            }
        }
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}
