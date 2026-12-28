//! `xdg_toplevel_drag_manager_v1` and `xdg_toplevel_drag_v1` requests.

use super::dispatch::{surface_mapped, toplevel_surface};
use super::{
    ClientContext, DataSourceUse, DraggedToplevel, Object, ensure_new_id, error, protocol_error,
    protocol_error_code,
};
use crate::sync::Locked;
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
        Object::ToplevelDragManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let source = reader.uint()?;
                ensure_new_id(objects, id)?;
                match objects.get(&source) {
                    Some(Object::DataSource {
                        usage: DataSourceUse::Unused,
                        ..
                    }) => {}
                    _ => {
                        return Err(protocol_error_code(
                            error::TOPLEVEL_DRAG_MANAGER_INVALID_SOURCE,
                            "toplevel drag source is invalid",
                        ));
                    }
                }
                if objects.values().any(
                    |object| matches!(object, Object::ToplevelDrag { source: used, .. } if *used == source),
                ) {
                    return Err(protocol_error_code(error::TOPLEVEL_DRAG_MANAGER_INVALID_SOURCE, "data source already has a toplevel drag"));
                }
                connection.register_interface(id, "xdg_toplevel_drag_v1");
                objects.insert(
                    id,
                    Object::ToplevelDrag {
                        source,
                        manager: message.sender_id,
                        attached: None,
                    },
                );
            }
            _ => {
                return Err(protocol_error(
                    "invalid xdg_toplevel_drag_manager_v1 opcode",
                ));
            }
        },
        Object::ToplevelDrag {
            source, attached, ..
        } => {
            let source = *source;
            let previous = *attached;
            match message.opcode {
                0 => {
                    if drag_in_progress(context, source) {
                        return Err(protocol_error_code(
                            error::TOPLEVEL_DRAG_ONGOING_DRAG,
                            "toplevel drag destroyed during its drag",
                        ));
                    }
                    objects.remove(&message.sender_id);
                }
                1 => {
                    let mut reader = Reader::new(&message.body);
                    let toplevel = reader.uint()?;
                    let offset = (reader.int()?, reader.int()?);
                    let Some(surface) = toplevel_surface(objects, toplevel) else {
                        return Err(protocol_error(
                            "toplevel drag target is not an xdg_toplevel",
                        ));
                    };
                    if let Some((old, _, _)) = previous
                        && old != toplevel
                        && toplevel_surface(objects, old)
                            .is_some_and(|old| surface_mapped(context, old))
                    {
                        return Err(protocol_error_code(
                            error::TOPLEVEL_DRAG_TOPLEVEL_ATTACHED,
                            "a mapped toplevel is already attached",
                        ));
                    }
                    if let Some(Object::ToplevelDrag { attached, .. }) =
                        objects.get_mut(&message.sender_id)
                    {
                        *attached = Some((toplevel, offset.0, offset.1));
                    }
                    let mut clipboard = context.clipboard.locked();
                    if let Some(drag) = clipboard.drag.as_mut()
                        && !drag.dropped
                        && drag.source.as_ref().is_some_and(|drag_source| {
                            drag_source.client == context.client_id && drag_source.source == source
                        })
                    {
                        drag.toplevel = Some(DraggedToplevel { surface, offset });
                    }
                }
                _ => return Err(protocol_error("invalid xdg_toplevel_drag_v1 opcode")),
            }
        }
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}

/// The client's drag with data source `source` has not ended (no drop or
/// cancellation yet).
fn drag_in_progress(context: &ClientContext<'_>, source: u32) -> bool {
    context
        .clipboard
        .locked()
        .drag
        .as_ref()
        .is_some_and(|drag| {
            !drag.dropped
                && drag.source.as_ref().is_some_and(|drag_source| {
                    drag_source.client == context.client_id && drag_source.source == source
                })
        })
}
