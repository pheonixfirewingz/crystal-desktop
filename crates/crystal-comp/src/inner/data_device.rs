//! `wl_data_device_manager`, `wl_data_source`, `wl_data_device`, and `wl_data_offer` requests: the clipboard and drag and drop.

use super::clipboard_send::{self, Payload};
use super::dispatch::toplevel_surface;
use super::{
    ClientContext, ClipboardCapture, ClipboardEvent, ClipboardHub, DataSourceUse, DragDescriptor,
    DraggedToplevel, Object, PASSWORD_MANAGER_HINT, SECRET_CLIPBOARD_LIFETIME, SelectionDescriptor,
    SurfaceKind, SurfaceRole, cancel_drag, ctrl_held, dnd_action, ensure_new_id, error,
    may_set_selection, object_error, protocol_error, protocol_error_code, read_new_id,
    spawn_clipboard_capture,
};
use crate::sync::Locked;
use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::time::Instant;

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
        Object::DataDeviceManager { version } => match message.opcode {
            0 => {
                let manager_version = *version;
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "wl_data_source");
                objects.insert(
                    id,
                    Object::DataSource {
                        version: manager_version,
                        mime_types: Vec::new(),
                        actions: None,
                        usage: DataSourceUse::Unused,
                    },
                );
            }
            1 => {
                let manager_version = *version;
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let seat = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                    return Err(protocol_error("data device seat is invalid"));
                }
                connection.register_interface(id, "wl_data_device");
                objects.insert(
                    id,
                    Object::DataDevice {
                        version: manager_version,
                    },
                );
                // The selection is sent just before keyboard focus enters
                // (and while focused), never to an unfocused client: Qt 6
                // crashes on a selection that arrives during startup.
                let focused = {
                    let hub = context.input.locked();
                    hub.keyboard_grab
                        .or(hub.keyboard_focus)
                        .is_some_and(|(client, _)| client == context.client_id)
                };
                let mut clipboard = context.clipboard.locked();
                clipboard.devices.insert(context.client_id);
                let selection = clipboard.selection.clone();
                if focused {
                    clipboard.push(context.client_id, ClipboardEvent::Selection(selection));
                }
            }
            // `release` (version 4).
            2 if *version >= 4 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid data device manager opcode")),
        },
        Object::DataSource {
            version,
            mime_types,
            actions,
            usage,
        } => match message.opcode {
            0 => {
                let mime_type = Reader::new(&message.body).string()?.to_owned();
                if mime_type.is_empty() || mime_type.len() > 256 {
                    return Err(protocol_error("invalid data source MIME type"));
                }
                if !mime_types.iter().any(|existing| existing == &mime_type) {
                    if mime_types.len() >= 64 {
                        return Err(protocol_error("invalid data source MIME type"));
                    }
                    mime_types.push(mime_type);
                }
            }
            1 => {
                let source = message.sender_id;
                objects.remove(&message.sender_id);
                let mut clipboard = context.clipboard.locked();
                clipboard.promote_or_clear_client_selection(context.client_id, Some(source));
                if clipboard.drag.as_ref().is_some_and(|drag| {
                    drag.source.as_ref().is_some_and(|drag_source| {
                        drag_source.client == context.client_id && drag_source.source == source
                    })
                }) {
                    cancel_drag(&mut clipboard);
                }
            }
            2 => {
                let requested = Reader::new(&message.body).uint()?;
                if *version < 3
                    || requested == 0
                    || requested & !7 != 0
                    || actions.is_some()
                    || *usage != DataSourceUse::Unused
                {
                    return Err(protocol_error_code(
                        error::DATA_SOURCE_INVALID_ACTION_MASK,
                        "invalid data source actions",
                    ));
                }
                *actions = Some(requested);
            }
            _ => return Err(protocol_error("invalid data source opcode")),
        },
        Object::DataDevice { version: _ } => match message.opcode {
            0 => {
                let mut reader = Reader::new(&message.body);
                let source = reader.uint()?;
                let origin = reader.uint()?;
                let icon = reader.uint()?;
                let serial = reader.uint()?;
                if !matches!(objects.get(&origin), Some(Object::Surface { .. })) {
                    return Err(protocol_error("drag origin is not a client surface"));
                }
                // A drag answers a press the client got on a surface the
                // pointer is still over (a subsurface or popup of the same
                // client counts), or a finger or pen tip it got and that is
                // still down. Anything else is refused, not fatal: the
                // source is cancelled. So is a second drag while one runs.
                let (by_pointer, by_contact, copy) = {
                    let hub = context.input.locked();
                    let pointer_here = hub
                        .pointer_focus
                        .is_some_and(|(client, _)| client == context.client_id);
                    let by_contact = context
                        .last_contact_serial
                        .filter(|&(down, _)| down == serial)
                        .and_then(|(_, contact)| {
                            super::input::contact_held_at(&hub, contact, context.client_id)
                                .map(|at| (contact, at))
                        });
                    (
                        pointer_here && context.last_pointer_button_serial == Some(serial),
                        by_contact,
                        ctrl_held(hub.depressed_modifiers),
                    )
                };
                if (!by_pointer && by_contact.is_none())
                    || context.clipboard.locked().drag.is_some()
                {
                    if matches!(objects.get(&source), Some(Object::DataSource { .. })) {
                        connection.send(source, 2, Arguments::new())?;
                    }
                    return Ok(());
                }
                if icon != 0 {
                    let Some(Object::Surface { role, .. }) = objects.get_mut(&icon) else {
                        return Err(protocol_error("drag icon is not a client surface"));
                    };
                    if role.is_some() || icon == origin {
                        return Err(protocol_error_code(
                            error::DATA_DEVICE_ROLE,
                            "drag icon already has a role",
                        ));
                    }
                    *role = Some(SurfaceRole::DragIcon);
                    // An icon committed before the drag started was mapped
                    // without a role. It is an overlay at the pointer now,
                    // never a window or a drop target.
                    let mut surfaces = context.shared.locked();
                    if let Some(snapshot) = surfaces.iter_mut().find(|snapshot| {
                        snapshot.client_id == context.client_id && snapshot.surface_id == icon
                    }) {
                        let input = context.input.locked();
                        snapshot.kind = SurfaceKind::Overlay;
                        snapshot.x = input.pointer_x as i32;
                        snapshot.y = input.pointer_y as i32;
                    }
                }
                let descriptor = if source == 0 {
                    None
                } else {
                    let Some(Object::DataSource {
                        version,
                        mime_types,
                        actions,
                        usage,
                        ..
                    }) = objects.get_mut(&source)
                    else {
                        return Err(protocol_error("drag source is invalid"));
                    };
                    if *usage != DataSourceUse::Unused
                        || mime_types.is_empty()
                        || (*version >= 3 && actions.is_none())
                    {
                        return Err(protocol_error_code(
                            error::DATA_DEVICE_USED_SOURCE,
                            "drag source was already used or is empty",
                        ));
                    }
                    *usage = DataSourceUse::Drag;
                    Some(SelectionDescriptor {
                        client: context.client_id,
                        source,
                        mime_types: mime_types.clone(),
                        actions: actions.unwrap_or(1),
                        compositor_text: None,
                        compositor_bytes: None,
                    })
                };
                // A toplevel attached before the drag starts follows it.
                let attached_toplevel = objects
                    .values()
                    .find_map(|object| match object {
                        Object::ToplevelDrag {
                            source: dragged,
                            attached: Some((toplevel, x, y)),
                            ..
                        } if source != 0 && *dragged == source => Some((*toplevel, (*x, *y))),
                        _ => None,
                    })
                    .and_then(|(toplevel, offset)| {
                        toplevel_surface(objects, toplevel)
                            .map(|surface| DraggedToplevel { surface, offset })
                    });
                let mut clipboard = context.clipboard.locked();
                if clipboard.drag.is_some() {
                    // Another client's drag began meanwhile.
                    drop(clipboard);
                    if source != 0 {
                        connection.send(source, 2, Arguments::new())?;
                    }
                    return Ok(());
                }
                clipboard.drag = Some(DragDescriptor {
                    source: descriptor,
                    origin_client: context.client_id,
                    origin_surface: origin,
                    icon_surface: (icon != 0).then_some(icon),
                    icon_offset: (0, 0),
                    target: None,
                    dropped: false,
                    toplevel: attached_toplevel,
                    copy,
                });
                drop(clipboard);
                context.last_pointer_button_serial = None;
                // A finger or pen tip takes the pointer's place, as when it
                // moves a window: its motion moves the drag, lifting drops.
                if !by_pointer && let Some((contact, at)) = by_contact {
                    context.last_contact_serial = None;
                    super::input::begin_contact_drag(&mut context.input.locked(), contact, at);
                }
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let source = reader.uint()?;
                let _serial = reader.uint()?;
                let (selection, capture_mime, previous_usage) = if source == 0 {
                    (None, None, DataSourceUse::Unused)
                } else {
                    // xdg_toplevel_drag_manager_v1: a drag's source used as
                    // a selection raises invalid_source on the manager.
                    if let Some(manager) = objects.values().find_map(|object| match object {
                        Object::ToplevelDrag {
                            source: dragged,
                            manager,
                            ..
                        } if *dragged == source => Some(*manager),
                        _ => None,
                    }) {
                        let text = "toplevel drag source used as a selection";
                        return Err(
                            if matches!(objects.get(&manager), Some(Object::ToplevelDragManager)) {
                                object_error(
                                    manager,
                                    error::TOPLEVEL_DRAG_MANAGER_INVALID_SOURCE,
                                    text,
                                )
                            } else {
                                protocol_error(text)
                            },
                        );
                    }
                    let Some(Object::DataSource {
                        mime_types, usage, ..
                    }) = objects.get(&source)
                    else {
                        return Err(protocol_error("selection source is invalid"));
                    };
                    let previous_usage = *usage;
                    if previous_usage == DataSourceUse::Drag {
                        return Err(protocol_error_code(
                            error::DATA_DEVICE_USED_SOURCE,
                            "selection source was already used",
                        ));
                    }
                    if mime_types.is_empty() {
                        (None, None, previous_usage)
                    } else if mime_types.iter().any(|mime| mime == PASSWORD_MANAGER_HINT) {
                        // A secret: offered to peers, never captured.
                        (
                            Some(SelectionDescriptor {
                                client: context.client_id,
                                source,
                                mime_types: mime_types.clone(),
                                actions: 0,
                                compositor_text: None,
                                compositor_bytes: None,
                            }),
                            None,
                            previous_usage,
                        )
                    } else {
                        // Files and images first: their apps offer a text
                        // form too, which would lose what was copied.
                        let capture_mime = [
                            "text/uri-list",
                            "image/png",
                            "text/plain;charset=utf-8",
                            "UTF8_STRING",
                            "text/plain",
                            "TEXT",
                        ]
                        .into_iter()
                        .find(|candidate| mime_types.iter().any(|mime| mime == candidate))
                        .map(str::to_owned);
                        (
                            Some(SelectionDescriptor {
                                client: context.client_id,
                                source,
                                mime_types: mime_types.clone(),
                                actions: 0,
                                compositor_text: None,
                                compositor_bytes: None,
                            }),
                            capture_mime,
                            previous_usage,
                        )
                    }
                };
                if !may_set_selection(context) {
                    // Refused: the app neither has focus nor runs under the
                    // focused window. Its source is cancelled at once.
                    if source != 0 {
                        if previous_usage == DataSourceUse::Unused {
                            context
                                .clipboard
                                .locked()
                                .push(context.client_id, ClipboardEvent::Cancelled { source });
                        }
                        if let Some(Object::DataSource { usage, .. }) = objects.get_mut(&source) {
                            *usage = DataSourceUse::Selection {
                                captured: false,
                                published: true,
                            };
                        }
                    }
                    return Ok(());
                }
                let secret = capture_mime.is_none()
                    && selection.as_ref().is_some_and(|descriptor| {
                        descriptor
                            .mime_types
                            .iter()
                            .any(|mime| mime == PASSWORD_MANAGER_HINT)
                    });
                let shell_ready = capture_mime.is_some() && context.input.locked().shell_ready;
                let mut clipboard = context.clipboard.locked();
                // GTK 3 (and Gecko browsers via GTK 3) appends targets such as
                // SAVE_TARGETS to the active wl_data_source and calls
                // set_selection again with the same source. Update the active
                // selection's MIME types in place instead of disconnecting the
                // client, and ignore stale follow-ups if the source was
                // already superseded.
                if let DataSourceUse::Selection {
                    captured,
                    published: true,
                } = previous_usage
                {
                    let is_current = clipboard.selection.as_ref().is_some_and(|current| {
                        current.client == context.client_id && current.source == source
                    });
                    if !is_current {
                        return Ok(());
                    }
                    let unchanged = clipboard.selection.as_ref().is_some_and(|current| {
                        selection
                            .as_ref()
                            .is_some_and(|next| current.mime_types == next.mime_types)
                    });
                    if unchanged {
                        return Ok(());
                    }
                    clipboard.secret = secret.then(|| {
                        (
                            context.client_id,
                            source,
                            Instant::now() + SECRET_CLIPBOARD_LIFETIME,
                        )
                    });
                    clipboard.selection = selection.clone();
                    let peers = clipboard.devices.iter().copied().collect::<Vec<_>>();
                    for peer in peers {
                        clipboard.push(peer, ClipboardEvent::Selection(selection.clone()));
                    }
                    let mut now_captured = captured;
                    if !captured
                        && shell_ready
                        && let Some(mime_type) = capture_mime
                        && capture_selection(&mut clipboard, context, source, mime_type)
                    {
                        now_captured = true;
                    }
                    if let Some(Object::DataSource { usage, .. }) = objects.get_mut(&source) {
                        *usage = DataSourceUse::Selection {
                            captured: now_captured,
                            published: true,
                        };
                    }
                    return Ok(());
                }
                clipboard.secret = secret.then(|| {
                    (
                        context.client_id,
                        source,
                        Instant::now() + SECRET_CLIPBOARD_LIFETIME,
                    )
                });
                if let Some(previous) = clipboard.selection.as_ref()
                    && previous.client != 0
                    && selection.as_ref().is_none_or(|next| {
                        next.client != previous.client || next.source != previous.source
                    })
                {
                    let previous = previous.clone();
                    clipboard.push(
                        previous.client,
                        ClipboardEvent::Cancelled {
                            source: previous.source,
                        },
                    );
                }
                clipboard.selection = selection.clone();
                let peers = clipboard.devices.iter().copied().collect::<Vec<_>>();
                for peer in peers {
                    clipboard.push(peer, ClipboardEvent::Selection(selection.clone()));
                }
                let mut did_capture = false;
                if shell_ready
                    && let Some(mime_type) = capture_mime
                    && capture_selection(&mut clipboard, context, source, mime_type)
                {
                    did_capture = true;
                }
                if source != 0
                    && let Some(Object::DataSource { usage, .. }) = objects.get_mut(&source)
                {
                    *usage = DataSourceUse::Selection {
                        captured: did_capture,
                        published: selection.is_some(),
                    };
                }
            }
            2 => {
                objects.remove(&message.sender_id);
                // The client stays a clipboard peer while it holds another
                // data device (Firefox binds one per seat object).
                if !objects
                    .values()
                    .any(|object| matches!(object, Object::DataDevice { .. }))
                {
                    context
                        .clipboard
                        .locked()
                        .devices
                        .remove(&context.client_id);
                }
            }
            _ => return Err(protocol_error("invalid data device opcode")),
        },
        Object::DataOffer {
            version,
            source_client,
            source,
            mime_types,
            drag,
            accepted,
            source_actions,
            target_actions,
            preferred_action,
            chosen_action,
            dropped,
            left,
            finished,
            compositor_text,
            compositor_bytes,
        } => match message.opcode {
            // The drag left while these were on their way: nobody takes the
            // answer any more. Its descriptor is closed.
            0 | 1 | 3 | 4 if *left => {}
            0 => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let mime_type = reader.string()?.to_owned();
                if !mime_type.is_empty() && !mime_types.iter().any(|offered| offered == &mime_type)
                {
                    return Err(protocol_error("accepted MIME type was not offered"));
                }
                if *finished {
                    return Err(protocol_error_code(
                        error::DATA_OFFER_INVALID_OFFER,
                        "data offer is already finished",
                    ));
                }
                *accepted = (!mime_type.is_empty()).then_some(mime_type.clone());
                if *drag {
                    context.clipboard.locked().push(
                        *source_client,
                        ClipboardEvent::Target {
                            source: *source,
                            mime_type: accepted.clone(),
                        },
                    );
                }
            }
            1 => {
                if *finished {
                    return Err(protocol_error_code(
                        error::DATA_OFFER_INVALID_OFFER,
                        "data offer is already finished",
                    ));
                }
                let mime_type = Reader::new(&message.body).string()?.to_owned();
                let fd = message
                    .fds
                    .pop()
                    .ok_or_else(|| protocol_error("data offer receive is missing fd"))?;
                if !mime_types.iter().any(|offered| offered == &mime_type) {
                    return Ok(());
                }
                let held = match (compositor_bytes.as_ref(), compositor_text.as_ref()) {
                    (Some(bytes), _) => Some(Payload::Bytes(Arc::clone(bytes))),
                    (None, Some(text)) => Some(Payload::Text(Arc::clone(text))),
                    (None, None) => None,
                };
                if let Some(payload) = held {
                    clipboard_send::send(context.clipboard, context.client_id, payload, fd);
                } else if *source_client != 0 {
                    context.clipboard.locked().push(
                        *source_client,
                        ClipboardEvent::Send {
                            source: *source,
                            mime_type,
                            fd,
                        },
                    );
                }
            }
            2 => {
                if *drag && !*left && !*finished {
                    let mut clipboard = context.clipboard.locked();
                    clipboard.push(
                        *source_client,
                        ClipboardEvent::Cancelled { source: *source },
                    );
                    clipboard.drag = None;
                }
                objects.remove(&message.sender_id);
            }
            3 => {
                if *version < 3
                    || !*drag
                    || !*dropped
                    || *finished
                    || accepted.is_none()
                    || *chosen_action == 0
                {
                    return Err(protocol_error_code(
                        error::DATA_OFFER_INVALID_FINISH,
                        "data offer cannot be finished",
                    ));
                }
                *finished = true;
                let mut clipboard = context.clipboard.locked();
                clipboard.push(*source_client, ClipboardEvent::Finished { source: *source });
                clipboard.drag = None;
            }
            4 => {
                if *version < 3 || !*drag || *finished {
                    return Err(protocol_error_code(
                        error::DATA_OFFER_INVALID_OFFER,
                        "actions require an active drag offer",
                    ));
                }
                let mut reader = Reader::new(&message.body);
                let actions = reader.uint()?;
                let preferred = reader.uint()?;
                if actions & !7 != 0
                    || (preferred != 0
                        && (!preferred.is_power_of_two() || preferred & actions == 0))
                {
                    return Err(protocol_error_code(
                        error::DATA_OFFER_INVALID_ACTION_MASK,
                        "invalid data offer actions",
                    ));
                }
                *target_actions = actions;
                *preferred_action = preferred;
                let copy = context
                    .clipboard
                    .locked()
                    .drag
                    .as_ref()
                    .is_some_and(|drag| drag.copy);
                let action = dnd_action(*source_actions, actions, preferred, copy);
                if action != *chosen_action {
                    *chosen_action = action;
                    connection.send(message.sender_id, 2, Arguments::new().uint(action))?;
                    context.clipboard.locked().push(
                        *source_client,
                        ClipboardEvent::Action {
                            source: *source,
                            action,
                        },
                    );
                }
            }
            _ => return Err(protocol_error("invalid data offer opcode")),
        },
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}

/// Asks `source` for `mime_type` and has the clipboard history keep what
/// it sends. Returns whether the capture started.
fn capture_selection(
    clipboard: &mut ClipboardHub,
    context: &ClientContext<'_>,
    source: u32,
    mime_type: String,
) -> bool {
    let Ok((reader, writer)) = crystal_sys::pipe::nonblocking_read_pipe() else {
        return false;
    };
    clipboard.push(
        context.client_id,
        ClipboardEvent::Send {
            source,
            mime_type: mime_type.clone(),
            fd: writer.into(),
        },
    );
    spawn_clipboard_capture(
        clipboard,
        ClipboardCapture {
            reader,
            source: (context.client_id, source),
            mime_type,
        },
        context.clipboard,
        context.bell,
    );
    true
}
