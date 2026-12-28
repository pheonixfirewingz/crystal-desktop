//! `xdg_wm_dialog_v1` and `xdg_dialog_v1` requests.

use super::dispatch::sync_transient;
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
        Object::WmDialog => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let toplevel = reader.uint()?;
                ensure_new_id(objects, id)?;
                match objects.get_mut(&toplevel) {
                    Some(Object::XdgToplevel { dialog: true, .. }) => {
                        return Err(protocol_error_code(
                            error::WM_DIALOG_ALREADY_USED,
                            "xdg_toplevel already has an xdg_dialog_v1",
                        ));
                    }
                    Some(Object::XdgToplevel { dialog, .. }) => *dialog = true,
                    _ => {
                        return Err(protocol_error(
                            "xdg_dialog_v1 target is not an xdg_toplevel",
                        ));
                    }
                }
                connection.register_interface(id, "xdg_dialog_v1");
                objects.insert(
                    id,
                    Object::Dialog {
                        toplevel: Some(toplevel),
                    },
                );
            }
            _ => return Err(protocol_error("invalid xdg_wm_dialog_v1 opcode")),
        },
        Object::Dialog { toplevel } => {
            let target = *toplevel;
            let modal = match message.opcode {
                // Destroying the dialog object unapplies its effects.
                0 => {
                    objects.remove(&message.sender_id);
                    false
                }
                1 => true,
                2 => false,
                _ => return Err(protocol_error("invalid xdg_dialog_v1 opcode")),
            };
            if let Some(target) = target
                && let Some(Object::XdgToplevel {
                    dialog,
                    modal: current,
                    ..
                }) = objects.get_mut(&target)
            {
                *current = modal;
                if message.opcode == 0 {
                    *dialog = false;
                }
                sync_transient(objects, context, target);
            }
        }
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}
