//! `xx_session_manager_v1` and `xdg_session_management_v1` requests.

use super::dispatch::{activation_token, surface_mapped};
use super::{
    ClientContext, Object, ensure_new_id, error, object_error, protocol_error, protocol_error_code,
};
use crate::sync::Locked;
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
        Object::SessionManager { stable } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                // get_session(id: new_id, reason: uint, session: string [allow-null])
                let stable = *stable;
                let mut reader = Reader::new(&message.body);
                let new_id = reader.uint()?;
                ensure_new_id(objects, new_id)?;
                let reason = reader.uint()?;
                if stable && !(1..=3).contains(&reason) {
                    return Err(protocol_error_code(
                        error::SESSION_MANAGER_INVALID_REASON,
                        "invalid_reason: unknown session reason",
                    ));
                }
                let requested = reader.string().unwrap_or_default().to_owned();
                let (session_id, restored) = {
                    let mut input = context.input.locked();
                    // One client at a time holds a session.
                    if !requested.is_empty()
                        && input
                            .session_owners
                            .get(&requested)
                            .is_some_and(|&owner| owner != context.client_id)
                    {
                        return Err(protocol_error_code(
                            error::SESSION_MANAGER_IN_USE,
                            "in_use: the session is already in use",
                        ));
                    }
                    if !requested.is_empty()
                        && input.session_store.sessions.contains_key(&requested)
                    {
                        (requested, true)
                    } else {
                        // A new id no other app can guess, so none can take
                        // this one's windows.
                        let id = match activation_token() {
                            Some(token) => format!("crystal-{token}"),
                            None => {
                                input.next_session_id = input.next_session_id.wrapping_add(1);
                                format!(
                                    "crystal-{:x}-{:x}",
                                    context.client_id, input.next_session_id
                                )
                            }
                        };
                        // Through the cap: random ids must not push saved
                        // windows out of the store.
                        input.session_store.add_session(&id);
                        (id, false)
                    }
                };
                const MAX_SESSION_OWNERS: usize = 256;
                {
                    let mut input = context.input.locked();
                    if input.session_owners.len() < MAX_SESSION_OWNERS {
                        input
                            .session_owners
                            .insert(session_id.clone(), context.client_id);
                    }
                }
                connection.register_interface(
                    new_id,
                    if stable {
                        "xdg_session_v1"
                    } else {
                        "xx_session_v1"
                    },
                );
                objects.insert(
                    new_id,
                    Object::Session {
                        stable,
                        session_id: session_id.clone(),
                    },
                );
                if restored {
                    // restored (event 1)
                    connection.send(new_id, 1, Arguments::new())?;
                } else {
                    // created(id: string) (event 0)
                    connection.send(new_id, 0, Arguments::new().string(&session_id))?;
                }
            }
            _ => return Err(protocol_error("invalid session manager opcode")),
        },
        Object::Session { stable, session_id } => match message.opcode {
            0 | 1 => {
                let sid = session_id.clone();
                objects.remove(&message.sender_id);
                let mut input = context.input.locked();
                if message.opcode == 1 {
                    input.session_store.remove_session(&sid);
                }
                input.session_owners.remove(&sid);
            }
            2 | 3 => {
                // 2 = add_toplevel(id, toplevel, name), 3 = restore_toplevel(id, toplevel, name)
                let stable = *stable;
                let sid = session_id.clone();
                let mut reader = Reader::new(&message.body);
                let new_id = reader.uint()?;
                ensure_new_id(objects, new_id)?;
                let toplevel = reader.uint()?;
                let name = reader.string()?.to_owned();
                let surface_id = match objects.get(&toplevel) {
                    Some(Object::XdgToplevel { xdg_surface, .. }) => match objects.get(xdg_surface)
                    {
                        Some(Object::XdgSurface { surface, .. }) => *surface,
                        _ => {
                            return Err(protocol_error("session toplevel has no xdg_surface"));
                        }
                    },
                    _ => {
                        return Err(protocol_error("session target is not an xdg_toplevel"));
                    }
                };
                let win_id = (context.client_id, surface_id);
                if stable {
                    if name.is_empty() {
                        return Err(protocol_error_code(
                            error::SESSION_INVALID_NAME,
                            "invalid_name: empty toplevel name",
                        ));
                    }
                    let input = context.input.locked();
                    if input.session_bindings.contains_key(&win_id) {
                        return Err(protocol_error_code(
                            error::SESSION_ALREADY_ADDED,
                            "already_added: toplevel is in a session",
                        ));
                    }
                    if input
                        .session_bindings
                        .values()
                        .any(|(s, n)| *s == sid && *n == name)
                    {
                        return Err(protocol_error_code(
                            error::SESSION_NAME_IN_USE,
                            "name_in_use: toplevel name is in use",
                        ));
                    }
                    drop(input);
                    if message.opcode == 3 && surface_mapped(context, surface_id) {
                        return Err(protocol_error_code(
                            error::SESSION_ALREADY_MAPPED,
                            "already_mapped: restore before mapping",
                        ));
                    }
                }
                connection.register_interface(
                    new_id,
                    if stable {
                        "xdg_toplevel_session_v1"
                    } else {
                        "xx_toplevel_session_v1"
                    },
                );
                objects.insert(
                    new_id,
                    Object::ToplevelSession {
                        stable,
                        session_id: sid.clone(),
                        name: name.clone(),
                        window: win_id,
                    },
                );
                let mut input = context.input.locked();
                input
                    .session_bindings
                    .insert(win_id, (sid.clone(), name.clone()));
                if message.opcode == 3
                    && input.session_restore
                    && let Some(saved) = input
                        .session_store
                        .get_session_toplevel(&sid, &name)
                        .cloned()
                {
                    input.pending_session_restore.insert(win_id, saved);
                    drop(input);
                    // restored (event 0): the old protocol names the toplevel.
                    let args = if stable {
                        Arguments::new()
                    } else {
                        Arguments::new().uint(toplevel)
                    };
                    connection.send(new_id, 0, args)?;
                }
            }
            // xdg_session_v1.remove_toplevel(name)
            4 if *stable => {
                let sid = session_id.clone();
                let name = Reader::new(&message.body).string()?.to_owned();
                let mut input = context.input.locked();
                input.session_store.remove_session_toplevel(&sid, &name);
                input
                    .session_bindings
                    .retain(|_, (s, n)| !(*s == sid && *n == name));
            }
            _ => return Err(protocol_error("invalid session opcode")),
        },
        Object::ToplevelSession {
            stable,
            session_id,
            name,
            window,
        } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            // xdg_toplevel_session_v1.rename(name)
            1 if *stable => {
                let new_name = Reader::new(&message.body).string()?.to_owned();
                let (sid, old, window) = (session_id.clone(), name.clone(), *window);
                // xdg_toplevel_session_v1 has no error enum: the name errors
                // belong to its xdg_session_v1, raised there while it lives.
                let session_error = |code: u32, text: &str| {
                    let session = objects.iter().find_map(|(&id, object)| {
                        matches!(
                            object,
                            Object::Session { stable: true, session_id } if *session_id == sid
                        )
                        .then_some(id)
                    });
                    match session {
                        Some(session) => object_error(session, code, text),
                        None => protocol_error(text),
                    }
                };
                if new_name.is_empty() {
                    return Err(session_error(
                        error::SESSION_INVALID_NAME,
                        "invalid_name: empty toplevel name",
                    ));
                }
                let mut input = context.input.locked();
                if new_name != old
                    && input
                        .session_bindings
                        .values()
                        .any(|(s, n)| *s == sid && *n == new_name)
                {
                    return Err(session_error(
                        error::SESSION_NAME_IN_USE,
                        "name_in_use: toplevel name is in use",
                    ));
                }
                if let Some(saved) = input
                    .session_store
                    .get_session_toplevel(&sid, &old)
                    .cloned()
                {
                    input.session_store.remove_session_toplevel(&sid, &old);
                    input
                        .session_store
                        .put_session_toplevel(&sid, &new_name, saved);
                }
                if let Some(binding) = input.session_bindings.get_mut(&window) {
                    binding.1 = new_name.clone();
                }
                drop(input);
                if let Some(Object::ToplevelSession { name, .. }) =
                    objects.get_mut(&message.sender_id)
                {
                    *name = new_name;
                }
            }
            // xx_toplevel_session_v1.remove
            1 => {
                let sid = session_id.clone();
                let tl_name = name.clone();
                context
                    .input
                    .locked()
                    .session_store
                    .remove_session_toplevel(&sid, &tl_name);
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid toplevel session opcode")),
        },
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}
