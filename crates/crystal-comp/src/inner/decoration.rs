//! `zxdg_decoration_manager_v1` and `zxdg_toplevel_decoration_v1` requests.

use super::{
    ClientContext, Object, ensure_new_id, error, next_serial, protocol_error, protocol_error_code,
};
use crystal_wayland::{Arguments, Connection, Message, Reader};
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
        Object::DecorationManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let toplevel = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&toplevel), Some(Object::XdgToplevel { .. })) {
                    return Err(protocol_error("decoration target is not an xdg_toplevel"));
                }
                if objects.values().any(|object| {
                    matches!(object, Object::ToplevelDecoration { toplevel: existing } if *existing == toplevel)
                }) {
                    return Err(protocol_error_code(error::TOPLEVEL_DECORATION_ALREADY_CONSTRUCTED, "toplevel already has a decoration object"));
                }
                connection.register_interface(id, "zxdg_toplevel_decoration_v1");
                objects.insert(id, Object::ToplevelDecoration { toplevel });
                // Crystal prefers its own frame until the client asks otherwise.
                context.server_decorated.insert(toplevel);
                connection.send(id, 0, Arguments::new().uint(2))?;
                // Made for a window already shown (version 2): the mode
                // takes effect with a configure.
                end_decoration_configure(connection, objects, context, toplevel)?;
            }
            _ => return Err(protocol_error("invalid decoration manager opcode")),
        },
        Object::ToplevelDecoration { toplevel } => match message.opcode {
            // Without a decoration object the client draws its own frame.
            0 => {
                context.server_decorated.remove(toplevel);
                objects.remove(&message.sender_id);
            }
            // The client's choice is honoured: 1 draws its own frame
            // (client-side), 2 gets Crystal's title bar (server-side).
            1 => {
                let mut reader = Reader::new(&message.body);
                let mode = reader.uint()?;
                if mode != 1 && mode != 2 {
                    return Err(protocol_error_code(
                        error::TOPLEVEL_DECORATION_INVALID_MODE,
                        "invalid decoration mode",
                    ));
                }
                let toplevel = *toplevel;
                if mode == 2 {
                    context.server_decorated.insert(toplevel);
                } else {
                    context.server_decorated.remove(&toplevel);
                }
                connection.send(message.sender_id, 0, Arguments::new().uint(mode))?;
                end_decoration_configure(connection, objects, context, toplevel)?;
            }
            // No preference: Crystal's.
            2 => {
                let toplevel = *toplevel;
                context.server_decorated.insert(toplevel);
                connection.send(message.sender_id, 0, Arguments::new().uint(2))?;
                end_decoration_configure(connection, objects, context, toplevel)?;
            }
            _ => return Err(protocol_error("invalid toplevel decoration opcode")),
        },
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}

/// Ends a decoration `configure` with `xdg_surface.configure`, which the
/// client acks before the new mode applies. Before the first configure
/// the initial one does that.
fn end_decoration_configure(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    toplevel: u32,
) -> io::Result<()> {
    let Some(&Object::XdgToplevel { xdg_surface, .. }) = objects.get(&toplevel) else {
        return Ok(());
    };
    if context.initial_configures.contains_key(&xdg_surface) {
        return Ok(());
    }
    let serial = next_serial(context);
    if let Some(Object::XdgSurface {
        configure_serial,
        acked,
        ..
    }) = objects.get_mut(&xdg_surface)
    {
        *configure_serial = Some(serial);
        *acked = false;
    }
    connection.send(xdg_surface, 0, Arguments::new().uint(serial))
}
