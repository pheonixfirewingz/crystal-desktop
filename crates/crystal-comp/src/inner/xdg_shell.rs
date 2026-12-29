//! `xdg_wm_base`, `xdg_surface`, `xdg_positioner`, `xdg_toplevel`, and `xdg_popup` requests.

use super::dispatch::{release_popup_grab, sync_transient, unmap_surface};
use super::{
    ClientContext, Contact, MoveDrag, Object, PositionerState, RoutedInput, SurfaceRole,
    begin_resize, configure_window, content_rect, ensure_new_id, error, next_serial, object_error,
    popup_bounds, popup_geometry, protocol_error, protocol_error_code, queue_input, read_new_id,
    set_keyboard_focus, sync_wm_to_surfaces_and_configure, unpack_size, update_pointer_focus,
    xdg_role_surface,
};
use crate::sync::Locked;
use crate::wm::ResizeEdges;
use crystal_renderer::Rect;
use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::collections::HashMap;
use std::io;
use std::sync::atomic::Ordering;
use std::time::Instant;

/// An `xdg_wm_base` error raised on `wm_base`, the one that created the
/// failing xdg_surface; generic once that object is gone, since its code
/// means nothing on another interface.
fn wm_base_error(
    objects: &HashMap<u32, Object>,
    wm_base: u32,
    code: u32,
    message: &str,
) -> io::Error {
    if matches!(objects.get(&wm_base), Some(Object::XdgWmBase { .. })) {
        object_error(wm_base, code, message)
    } else {
        protocol_error(message)
    }
}

pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let mut prepared_popup = if message.opcode == 2
        && let Some(&Object::XdgSurface { wm_base, .. }) = objects.get(&message.sender_id)
    {
        let mut reader = Reader::new(&message.body);
        let id = reader.uint()?;
        let parent = reader.uint()?;
        let positioner_id = reader.uint()?;
        ensure_new_id(objects, id)?;
        let positioner = match objects.get(&positioner_id) {
            Some(Object::XdgPositioner(positioner))
                if positioner.size.is_some() && positioner.anchor_rect.is_some() =>
            {
                positioner.clone()
            }
            Some(Object::XdgPositioner(_)) => {
                return Err(wm_base_error(
                    objects,
                    wm_base,
                    error::WM_BASE_INVALID_POSITIONER,
                    "incomplete xdg_positioner",
                ));
            }
            _ => return Err(protocol_error("popup positioner is invalid")),
        };
        if parent != 0 && !matches!(objects.get(&parent), Some(Object::XdgSurface { .. })) {
            return Err(wm_base_error(
                objects,
                wm_base,
                error::WM_BASE_INVALID_POPUP_PARENT,
                "popup parent is not an xdg_surface",
            ));
        }
        let bounds = popup_bounds(objects, context, (parent != 0).then_some(parent));
        let geometry = popup_geometry(&positioner, bounds);
        Some((id, parent, positioner, geometry))
    } else {
        None
    };
    let mut prepared_reposition = if message.opcode == 2
        && let Some(&Object::XdgPopup {
            xdg_surface,
            parent,
            ..
        }) = objects.get(&message.sender_id)
    {
        let mut reader = Reader::new(&message.body);
        let positioner_id = reader.uint()?;
        let token = reader.uint()?;
        let positioner = match objects.get(&positioner_id) {
            Some(Object::XdgPositioner(value))
                if value.size.is_some() && value.anchor_rect.is_some() =>
            {
                value.clone()
            }
            Some(Object::XdgPositioner(_)) => {
                let wm_base = match objects.get(&xdg_surface) {
                    Some(&Object::XdgSurface { wm_base, .. }) => wm_base,
                    _ => 0,
                };
                return Err(wm_base_error(
                    objects,
                    wm_base,
                    error::WM_BASE_INVALID_POSITIONER,
                    "incomplete xdg_positioner",
                ));
            }
            _ => return Err(protocol_error("popup repositioner is invalid")),
        };
        let geometry = popup_geometry(&positioner, popup_bounds(objects, context, parent));
        Some((positioner, token, geometry))
    } else {
        None
    };
    let object = objects
        .get_mut(&message.sender_id)
        .ok_or_else(|| protocol_error("request for unknown object"))?;
    match object {
        Object::XdgWmBase { version } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "xdg_positioner");
                objects.insert(id, Object::XdgPositioner(PositionerState::default()));
            }
            2 => {
                let wm_version = *version;
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                ensure_new_id(objects, id)?;
                let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) else {
                    return Err(protocol_error("xdg role target is not a surface"));
                };
                if role.is_some() {
                    return Err(protocol_error_code(
                        error::WM_BASE_ROLE,
                        "surface already has a role",
                    ));
                }
                *role = Some(SurfaceRole::Xdg(id));
                connection.register_interface(id, "xdg_surface");
                objects.insert(
                    id,
                    Object::XdgSurface {
                        surface,
                        wm_base: message.sender_id,
                        version: wm_version,
                        configure_serial: None,
                        acked: false,
                        toplevel: None,
                        popup: None,
                    },
                );
            }
            3 => {}
            _ => return Err(protocol_error("unsupported xdg_wm_base request")),
        },
        Object::XdgSurface {
            surface: _,
            wm_base: _,
            version,
            configure_serial,
            acked,
            toplevel,
            popup,
        } => match message.opcode {
            0 => {
                let xdg = message.sender_id;
                let surface = xdg_role_surface(objects, xdg);
                objects.remove(&xdg);
                context.window_geometry.remove(&xdg);
                context.initial_configures.remove(&xdg);
                if let Some(surface) = surface {
                    // The wl_surface may get a new role later.
                    if let Some(Object::Surface { role, .. }) = objects.get_mut(&surface)
                        && *role == Some(SurfaceRole::Xdg(xdg))
                    {
                        *role = None;
                    }
                    unmap_surface(context, surface);
                }
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                if id == 0 {
                    return Err(protocol_error("invalid new object id"));
                }
                if toplevel.is_some() {
                    return Err(protocol_error_code(
                        error::XDG_SURFACE_ALREADY_CONSTRUCTED,
                        "xdg_surface already has a role",
                    ));
                }
                if popup.is_some() {
                    return Err(protocol_error_code(
                        error::XDG_SURFACE_ALREADY_CONSTRUCTED,
                        "xdg_surface already has a role",
                    ));
                }
                *toplevel = Some(id);
                let surface_version = *version;
                let xdg_surface = message.sender_id;
                let configured = context.serial;
                context.serial = context.serial.wrapping_add(1).max(1);
                *configure_serial = Some(configured);
                *acked = false;
                ensure_new_id(objects, id)?;
                connection.register_interface(id, "xdg_toplevel");
                objects.insert(
                    id,
                    Object::XdgToplevel {
                        xdg_surface,
                        version: surface_version,
                        title: String::new(),
                        app_id: String::new(),
                        maximized: false,
                        fullscreen: false,
                        parent: None,
                        foreign_parent: None,
                        dialog: false,
                        modal: false,
                        icon: None,
                        tag: String::new(),
                        min_size: (0, 0),
                        max_size: (0, 0),
                    },
                );
                // xdg-shell: the first configure answers the client's
                // initial commit (some clients are not ready before it).
                context
                    .initial_configures
                    .insert(xdg_surface, (id, configured));
                if surface_version >= 5 {
                    // window_menu, maximize, fullscreen, minimize; a phone
                    // has no window menu and no maximize.
                    let capabilities: &[u32] = if context.input.locked().wm.is_phone() {
                        &[3, 4]
                    } else {
                        &[1, 2, 3, 4]
                    };
                    let bytes: Vec<u8> = capabilities
                        .iter()
                        .flat_map(|capability| capability.to_ne_bytes())
                        .collect();
                    connection.send(id, 3, Arguments::new().array(&bytes))?;
                }
            }
            2 => {
                let (id, parent, positioner, geometry) = prepared_popup
                    .take()
                    .ok_or_else(|| protocol_error("invalid popup request"))?;
                if toplevel.is_some() || popup.is_some() {
                    return Err(protocol_error_code(
                        error::XDG_SURFACE_ALREADY_CONSTRUCTED,
                        "xdg_surface already has a role",
                    ));
                }
                *popup = Some(id);
                let xdg_surface = message.sender_id;
                let (x, y, width, height) = geometry;
                let configured = context.serial;
                context.serial = context.serial.wrapping_add(1).max(1);
                *configure_serial = Some(configured);
                *acked = false;
                connection.register_interface(id, "xdg_popup");
                objects.insert(
                    id,
                    Object::XdgPopup {
                        xdg_surface,
                        parent: (parent != 0).then_some(parent),
                        positioner,
                        geometry,
                    },
                );
                connection.send(id, 0, Arguments::new().int(x).int(y).int(width).int(height))?;
                connection.send(xdg_surface, 0, Arguments::new().uint(configured))?;
            }
            3 => {
                // The visible window inside the buffer; client-drawn
                // shadows outside it are cropped (server-side frames).
                let mut reader = Reader::new(&message.body);
                let (x, y) = (reader.int()?, reader.int()?);
                let (width, height) = (reader.int()?, reader.int()?);
                if width <= 0 || height <= 0 {
                    return Err(protocol_error_code(
                        error::XDG_SURFACE_INVALID_SIZE,
                        "invalid window geometry",
                    ));
                }
                context.window_geometry.insert(
                    message.sender_id,
                    Rect {
                        x,
                        y,
                        width: width as u32,
                        height: height as u32,
                    },
                );
            }
            4 => {
                let mut reader = Reader::new(&message.body);
                let received = reader.uint()?;
                if received == 0 || configure_serial.is_none() {
                    return Err(protocol_error_code(
                        error::XDG_SURFACE_INVALID_SERIAL,
                        "invalid ack_configure serial",
                    ));
                }
                // Acked up to the latest configure: the next commit shows it.
                *acked = *configure_serial == Some(received);
            }
            _ => return Err(protocol_error("unsupported xdg_surface request")),
        },
        Object::XdgPositioner(positioner) => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let size = (reader.int()?, reader.int()?);
                if size.0 <= 0 || size.1 <= 0 {
                    return Err(protocol_error_code(
                        error::POSITIONER_INVALID_INPUT,
                        "invalid positioner size",
                    ));
                }
                positioner.size = Some(size);
            }
            2 => {
                let mut reader = Reader::new(&message.body);
                let rect = (reader.int()?, reader.int()?, reader.int()?, reader.int()?);
                if rect.2 <= 0 || rect.3 <= 0 {
                    return Err(protocol_error_code(
                        error::POSITIONER_INVALID_INPUT,
                        "invalid positioner anchor rectangle",
                    ));
                }
                positioner.anchor_rect = Some(rect);
            }
            3 => {
                let value = Reader::new(&message.body).uint()?;
                if value > 8 {
                    return Err(protocol_error_code(
                        error::POSITIONER_INVALID_INPUT,
                        "invalid positioner anchor",
                    ));
                }
                positioner.anchor = value;
            }
            4 => {
                let value = Reader::new(&message.body).uint()?;
                if value > 8 {
                    return Err(protocol_error_code(
                        error::POSITIONER_INVALID_INPUT,
                        "invalid positioner gravity",
                    ));
                }
                positioner.gravity = value;
            }
            5 => positioner.constraint_adjustment = Reader::new(&message.body).uint()?,
            6 => {
                let mut reader = Reader::new(&message.body);
                positioner.offset = (reader.int()?, reader.int()?);
            }
            7 => positioner.reactive = true,
            8 => {
                let mut reader = Reader::new(&message.body);
                let size = (reader.int()?, reader.int()?);
                if size.0 <= 0 || size.1 <= 0 {
                    return Err(protocol_error_code(
                        error::POSITIONER_INVALID_INPUT,
                        "invalid positioner parent size",
                    ));
                }
                positioner.parent_size = Some(size);
            }
            9 => positioner.parent_configure = Some(Reader::new(&message.body).uint()?),
            _ => return Err(protocol_error("invalid xdg_positioner opcode")),
        },
        Object::XdgToplevel {
            xdg_surface,
            title,
            app_id,
            maximized,
            fullscreen,
            parent,
            min_size,
            max_size,
            ..
        } => match message.opcode {
            0 => {
                let xdg = *xdg_surface;
                let grandparent = *parent;
                let toplevel = message.sender_id;
                let surface = xdg_role_surface(objects, xdg);
                objects.remove(&toplevel);
                // Its dialogs now belong to its own parent; dialog and
                // drag objects naming it become inert.
                for object in objects.values_mut() {
                    match object {
                        Object::XdgToplevel { parent, .. } if *parent == Some(toplevel) => {
                            *parent = grandparent;
                        }
                        Object::Dialog { toplevel: target } if *target == Some(toplevel) => {
                            *target = None;
                        }
                        Object::ToplevelDrag { attached, .. }
                            if attached.is_some_and(|(target, _, _)| target == toplevel) =>
                        {
                            *attached = None;
                        }
                        _ => {}
                    }
                }
                if let Some(Object::XdgSurface { toplevel, .. }) = objects.get_mut(&xdg) {
                    *toplevel = None;
                }
                if let Some(surface) = surface {
                    unmap_surface(context, surface);
                }
            }
            1 => {
                let toplevel = message.sender_id;
                let requested = Reader::new(&message.body).uint()?;
                let requested = (requested != 0).then_some(requested);
                if let Some(candidate) = requested {
                    if !matches!(objects.get(&candidate), Some(Object::XdgToplevel { .. })) {
                        return Err(protocol_error_code(
                            error::TOPLEVEL_INVALID_PARENT,
                            "xdg_toplevel parent is not an xdg_toplevel",
                        ));
                    }
                    // invalid_parent: a toplevel may not be its own ancestor.
                    let mut cursor = Some(candidate);
                    while let Some(ancestor) = cursor {
                        if ancestor == toplevel {
                            return Err(protocol_error_code(
                                error::TOPLEVEL_INVALID_PARENT,
                                "xdg_toplevel parent would form a loop",
                            ));
                        }
                        cursor = match objects.get(&ancestor) {
                            Some(Object::XdgToplevel { parent, .. }) => *parent,
                            _ => None,
                        };
                    }
                }
                if let Some(Object::XdgToplevel { parent, .. }) = objects.get_mut(&toplevel) {
                    *parent = requested;
                }
                sync_transient(objects, context, toplevel);
            }
            2 => {
                let mut reader = Reader::new(&message.body);
                *title = reader.string()?.chars().take(256).collect();
            }
            3 => {
                *app_id = Reader::new(&message.body)
                    .string()?
                    .chars()
                    .take(256)
                    .collect();
            }
            // A client-drawn title bar asks for Crystal's window menu at
            // (x, y) in its window geometry.
            4 => {
                let mut reader = Reader::new(&message.body);
                let _seat = reader.uint()?;
                let _serial = reader.uint()?;
                let (x, y) = (reader.int()?, reader.int()?);
                let xdg = *xdg_surface;
                if let Some(surface) = xdg_role_surface(objects, xdg) {
                    let client = context.client_id;
                    let origin = context
                        .shared
                        .locked()
                        .iter()
                        .find(|s| s.client_id == client && s.surface_id == surface)
                        .map(|s| (s.x, s.y));
                    let mut hub = context.input.locked();
                    // Only in answer to the user's input to this window.
                    let pointed = hub.pointer_focus.is_some_and(|(c, _)| c == client);
                    if let Some((wx, wy)) = origin
                        && pointed
                        && !hub.wm.is_phone()
                    {
                        hub.request_window_menu((
                            client,
                            surface,
                            wx.saturating_add(x),
                            wy.saturating_add(y),
                        ));
                        drop(hub);
                        context.bell.ring_compositor();
                    }
                }
            }
            5 | 6 => {
                let mut reader = Reader::new(&message.body);
                let _seat = reader.uint()?;
                let serial = reader.uint()?;
                let edges = if message.opcode == 6 {
                    reader.uint()?
                } else {
                    0
                };
                let xdg = *xdg_surface;
                // Only in answer to a button press, touch, or pen tip the
                // client got and that is still down: a late request must
                // not start a drag that no release ends.
                let by = if context.last_pointer_button_serial == Some(serial) {
                    Some(None)
                } else {
                    context
                        .last_contact_serial
                        .filter(|&(down, _)| down == serial)
                        .map(|(_, contact)| Some(contact))
                };
                if let Some(surface) = xdg_role_surface(objects, xdg)
                    && let Some(contact) = by
                {
                    begin_client_drag(context, surface, message.opcode == 6, edges, contact);
                }
            }
            7 | 8 => {
                let mut reader = Reader::new(&message.body);
                let width = reader.int()?;
                let height = reader.int()?;
                if width < 0 || height < 0 {
                    return Err(protocol_error_code(
                        error::TOPLEVEL_INVALID_SIZE,
                        "xdg_toplevel size limit is negative",
                    ));
                }
                let next = (width as u32, height as u32);
                if message.opcode == 7 {
                    *max_size = next;
                } else {
                    *min_size = next;
                }
                let limits = (*min_size, *max_size);
                let xdg = *xdg_surface;
                if let Some(surface) = xdg_role_surface(objects, xdg) {
                    let id = (context.client_id, surface);
                    let output = unpack_size(context.output_size.load(Ordering::Acquire));
                    let now = Instant::now();
                    let mut surfaces = context.shared.locked();
                    let mut hub = context.input.locked();
                    let reserved = (hub.reserved_top, hub.reserved_bottom);
                    let area = hub.wm.window_area(id, output, reserved);
                    if hub.wm.set_size_limits(id, limits.0, limits.1, area)
                        && let Some(ws) = hub.wm.window(id).map(|w| w.workspace)
                    {
                        let active_ws = hub.active_workspace;
                        hub.wm
                            .relayout_workspace(ws, output, reserved, now, ws == active_ws);
                        sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                    }
                }
            }
            13 => {
                let xdg = *xdg_surface;
                let surface = match objects.get(&xdg) {
                    Some(Object::XdgSurface { surface, .. }) => *surface,
                    _ => return Err(protocol_error("minimized toplevel lost surface")),
                };
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.locked();
                let mut hub = context.input.locked();
                if let Some(window) = surfaces.iter_mut().find(|window| {
                    window.client_id == context.client_id && window.surface_id == surface
                }) {
                    window.minimized = true;
                }
                let ws = if let Some(w) = hub.wm.window_mut((context.client_id, surface)) {
                    w.minimized = true;
                    Some(w.workspace)
                } else {
                    None
                };
                if let Some(ws) = ws {
                    let reserved = (hub.reserved_top, hub.reserved_bottom);
                    let active_ws = hub.active_workspace;
                    hub.wm
                        .relayout_workspace(ws, output, reserved, now, ws == active_ws);
                    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                }
            }
            9..=12 => {
                let is_phone = context.input.locked().wm.is_phone();
                match message.opcode {
                    9 if !is_phone => *maximized = true,
                    10 if !is_phone => *maximized = false,
                    11 => *fullscreen = true,
                    12 => *fullscreen = false,
                    _ => {}
                }
                let xdg = *xdg_surface;
                let max = *maximized;
                let full = *fullscreen;
                // Before the initial commit the state only waits for the
                // first configure: a configure now and another after the
                // commit would resize the window twice (Firefox asks to be
                // maximized up front).
                if !context.initial_configures.contains_key(&xdg) {
                    configure_window(
                        connection,
                        objects,
                        message.sender_id,
                        xdg,
                        max,
                        full,
                        context,
                    )?;
                }
            }
            _ => return Err(protocol_error("unsupported xdg_toplevel request")),
        },
        Object::XdgPopup {
            xdg_surface,
            parent: _,
            positioner,
            geometry,
        } => match message.opcode {
            0 => {
                let xdg = *xdg_surface;
                let surface = xdg_role_surface(objects, xdg);
                objects.remove(&message.sender_id);
                if let Some(Object::XdgSurface { popup, .. }) = objects.get_mut(&xdg) {
                    *popup = None;
                }
                release_popup_grab(context, message.sender_id);
                if let Some(surface) = surface {
                    unmap_surface(context, surface);
                }
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let seat = reader.uint()?;
                let serial = reader.uint()?;
                let xdg = *xdg_surface;
                if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                    return Err(protocol_error("popup grab seat is invalid"));
                }
                let popup = message.sender_id;
                let Some(surface) = xdg_role_surface(objects, xdg) else {
                    return Err(protocol_error("popup grab lost its surface"));
                };
                let mut hub = context.input.locked();
                let client = context.client_id;
                // A grab answers the user's own input to this client: its
                // window has the keyboard or the pointer, and the serial is
                // one the client was sent (a stale or foreign one cannot
                // take the keyboard).
                let focused = hub.keyboard_focus.is_some_and(|(c, _)| c == client)
                    || hub.pointer_focus.is_some_and(|(c, _)| c == client);
                let other = hub
                    .popup_grabs
                    .first()
                    .is_some_and(|&(c, _, _)| c != client);
                if !focused || other || serial == 0 || serial > context.serial {
                    // Dismissed at once, as the protocol allows.
                    queue_input(&mut hub, client, RoutedInput::PopupDone { popup });
                } else {
                    hub.popup_grabs.retain(|&(_, grabbed, _)| grabbed != popup);
                    hub.popup_grabs.push((client, popup, surface));
                    if context.on_output.contains(&surface) {
                        set_keyboard_focus(&mut hub, Some((client, surface)));
                    }
                }
                drop(hub);
                context.bell.ring(context.client_id);
            }
            2 => {
                let (replacement, token, constrained) = prepared_reposition
                    .take()
                    .ok_or_else(|| protocol_error("invalid popup reposition request"))?;
                *positioner = replacement;
                *geometry = constrained;
                let (x, y, width, height) = constrained;
                let xdg = *xdg_surface;
                connection.send(
                    message.sender_id,
                    0,
                    Arguments::new().int(x).int(y).int(width).int(height),
                )?;
                connection.send(message.sender_id, 2, Arguments::new().uint(token))?;
                let serial = next_serial(context);
                if let Some(Object::XdgSurface {
                    configure_serial,
                    acked,
                    ..
                }) = objects.get_mut(&xdg)
                {
                    *configure_serial = Some(serial);
                    *acked = false;
                }
                connection.send(xdg, 0, Arguments::new().uint(serial))?;
            }
            _ => return Err(protocol_error("invalid xdg_popup opcode")),
        },
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}

/// `xdg_toplevel.move` / `resize`: a client-drawn title bar or border
/// was pressed, so start the same drag Crystal's own decorations start.
/// `edges` uses the protocol's bits (top 1, bottom 2, left 4, right 8).
/// `contact` is the finger or pen tip that pressed, `None` for a pointer
/// button: the drag then follows it until it lifts.
fn begin_client_drag(
    context: &ClientContext<'_>,
    surface: u32,
    resize: bool,
    edges: u32,
    contact: Option<Contact>,
) {
    let id = (context.client_id, surface);
    let surfaces = context.shared.locked();
    let mut hub = context.input.locked();
    let Some(window) = surfaces
        .iter()
        .find(|s| s.client_id == id.0 && s.surface_id == id.1)
    else {
        return;
    };
    let held = match contact {
        None => hub
            .client_buttons
            .iter()
            .any(|&(client, _)| client == id.0)
            .then_some((hub.pointer_x, hub.pointer_y)),
        Some(contact) => super::input::contact_held_at(&hub, contact, id.0),
    };
    let Some((px, py)) = held else {
        return;
    };
    if hub.wm.is_phone() || window.fullscreen {
        return;
    }
    if resize && (hub.wm.is_window_tiled(id) || window.maximized) {
        return;
    }
    // The finger or pen takes the pointer's place for the drag.
    if let Some(contact) = contact {
        super::input::begin_contact_drag(&mut hub, contact, (px, py));
    }
    let tiled = hub.wm.is_window_tiled(id);
    if resize {
        let start = content_rect(window);
        begin_resize(&mut hub, id, (px, py), start, ResizeEdges::from_xdg(edges));
    } else if tiled {
        hub.swap_dragging = Some(id);
    } else {
        hub.dragging = Some(MoveDrag {
            client: id.0,
            surface: id.1,
            offset_x: px - f64::from(window.x),
            offset_y: py - f64::from(window.y),
            start_x: px,
            start_y: py,
            moved: false,
            snap_target: None,
        });
    }
    // The drag owns the pointer until the button (or contact) is released.
    update_pointer_focus(&mut hub, None);
}
