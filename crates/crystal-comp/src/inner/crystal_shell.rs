//! `crystal_shell_v1` requests from the trusted shell and the desktop.

use super::{
    ClientContext, DESKTOP_CLIENT, Object, RoutedInput, SHELL_CLIENT, SurfaceKind, SurfaceRole,
    activate_window, close_view, is_terminal_app_id, minimize_window, open_overview, open_switcher,
    protocol, protocol_error, queue_input, set_keyboard_focus, set_keyboard_grab,
    sync_surfaces_into_wm, sync_wm_to_surfaces_and_configure, unpack_size,
};
use crate::sync::Locked;
use crate::wm::{self, LayoutMode, SnapTarget};
use crystal_wayland::{Connection, Message, Reader};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

pub(super) fn dispatch(
    _connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let object = objects
        .get_mut(&message.sender_id)
        .ok_or_else(|| protocol_error("request for unknown object"))?;
    match object {
        Object::CrystalShell { .. } => {
            let mut reader = Reader::new(&message.body);
            if context.client_id == DESKTOP_CLIENT
                && !matches!(
                    message.opcode,
                    protocol::SHELL_REQ_SET_ROLE
                        | protocol::SHELL_REQ_SET_POSITION
                        | protocol::SHELL_REQ_SET_LAYOUT_MODE
                        | protocol::SHELL_REQ_SET_TITLE
                )
            {
                return Err(protocol_error("request unavailable to desktop peer"));
            }
            if message.opcode == protocol::SHELL_REQ_SET_ROLE {
                let surface = reader.uint()?;
                let kind = match reader.uint()? {
                    0 => SurfaceKind::Wallpaper,
                    1 => SurfaceKind::Desktop,
                    2 => SurfaceKind::Panel,
                    3 => SurfaceKind::Overlay,
                    4 => SurfaceKind::Notification,
                    5 => SurfaceKind::TrayPopup,
                    _ => return Err(protocol_error("invalid shell surface role")),
                };
                if context.client_id == DESKTOP_CLIENT && kind != SurfaceKind::Desktop {
                    return Err(protocol_error(
                        "desktop peer may assign only the desktop role",
                    ));
                }
                let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) else {
                    return Err(protocol_error("shell role target is not a surface"));
                };
                if role.is_some() {
                    return Err(protocol_error("surface already has a role"));
                }
                *role = Some(SurfaceRole::Shell(kind));
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_RESERVE_EDGE {
                let edge = reader.uint()?;
                let size = reader.uint()?;
                if size > 256 {
                    return Err(protocol_error("invalid shell reserved size"));
                }
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.locked();
                let mut input = context.input.locked();
                match edge {
                    0 => input.reserved_top = size,
                    3 => input.reserved_bottom = size,
                    _ => return Err(protocol_error("invalid shell reserved edge")),
                }
                let reserved = (input.reserved_top, input.reserved_bottom);
                input.wm.relayout_all(output, reserved, now);
                sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_POSITION {
                let surface = reader.uint()?;
                let position = (reader.int()?, reader.int()?);
                if !matches!(
                    objects.get(&surface),
                    Some(Object::Surface {
                        role: Some(SurfaceRole::Shell(_)),
                        ..
                    })
                ) {
                    return Err(protocol_error(
                        "shell position target is not a shell surface",
                    ));
                }
                context.shell_positions.insert(surface, position);
                if let Some(snapshot) = context.shared.locked().iter_mut().find(|candidate| {
                    candidate.client_id == context.client_id && candidate.surface_id == surface
                }) {
                    snapshot.x = position.0;
                    snapshot.y = position.1;
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_TITLE {
                let surface = reader.uint()?;
                let title = reader.string()?;
                if !matches!(
                    objects.get(&surface),
                    Some(Object::Surface {
                        role: Some(SurfaceRole::Shell(_)),
                        ..
                    })
                ) || title.len() > 255
                {
                    return Err(protocol_error("invalid shell surface title"));
                }
                let title = title.to_owned();
                context
                    .a11y
                    .hub
                    .locked()
                    .name_surface(context.client_id, surface, &title);
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_LOGOUT {
                context.input.locked().logout_requested = true;
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_LOCK {
                context.input.locked().lock_requested = true;
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_OPEN_OVERVIEW {
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let mut surfaces = context.shared.locked();
                let mut input = context.input.locked();
                sync_surfaces_into_wm(&mut input, &surfaces);
                if input.overview.is_some() {
                    close_view(&mut input, &mut surfaces, None, output, Instant::now());
                } else if input.wm.is_phone() {
                    open_switcher(&mut input, &surfaces, output);
                } else {
                    open_overview(&mut input, &surfaces, output, Instant::now());
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SHOW_DESKTOP {
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.locked();
                let mut input = context.input.locked();
                sync_surfaces_into_wm(&mut input, &surfaces);
                let reserved = (input.reserved_top, input.reserved_bottom);
                input.wm.toggle_show_desktop(output, reserved, now);
                let next_focus = input.wm.focused();
                set_keyboard_focus(&mut input, next_focus);
                sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_READY {
                context.input.locked().shell_ready = true;
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_WORKSPACE {
                let target = reader.uint()?.min(u32::from(wm::MAX_WORKSPACE)) as u8;
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.locked();
                let mut input = context.input.locked();
                sync_surfaces_into_wm(&mut input, &surfaces);
                let reserved = (input.reserved_top, input.reserved_bottom);
                if input.wm.set_workspace(target, output, reserved, now) {
                    input.active_workspace = input.wm.active_workspace();
                    input.pointer_focus = None;
                    let next_focus = input.wm.focused();
                    set_keyboard_focus(&mut input, next_focus);
                    sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                } else if !input.wm.is_phone() {
                    input.active_workspace = target;
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_ACTIVE_PANEL {
                let panel = reader.uint()?;
                let surface = reader.uint()?;
                if panel > protocol::PANEL_TASKBAR {
                    return Err(protocol_error("invalid crystal_shell_v1 panel"));
                }
                if surface != 0
                    && !matches!(
                        objects.get(&surface),
                        Some(Object::Surface {
                            role: Some(SurfaceRole::Shell(_)),
                            ..
                        })
                    )
                {
                    return Err(protocol_error("keyboard panel is not a shell surface"));
                }
                let mut input = context.input.locked();
                input.active_panel = (panel != protocol::PANEL_CLOSE).then_some(panel);
                let grab = (surface != 0 && input.active_panel.is_some())
                    .then_some((context.client_id, surface));
                set_keyboard_grab(&mut input, grab);
                if input.active_panel.is_none() {
                    input.pointer_focus = None;
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_CLIPBOARD_PASTE {
                let entry_id = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
                let text = {
                    let mut clipboard = context.clipboard.locked();
                    let found = clipboard.history.iter().position(|e| e.id == entry_id);
                    if let Some(pos) = found {
                        let entry = clipboard.history.remove(pos);
                        let text = Arc::clone(&entry.text);
                        clipboard.set_compositor_entry(&entry);
                        clipboard.history.insert(0, entry);
                        clipboard.history_generation = clipboard.history_generation.wrapping_add(1);
                        Some(text)
                    } else {
                        None
                    }
                };
                if text.is_some() {
                    let surfaces = context.shared.locked();
                    let mut input = context.input.locked();
                    input.active_panel = None;
                    input.pointer_focus = None;
                    set_keyboard_grab(&mut input, None);
                    if let Some((target_client, target_surface)) = input.keyboard_focus {
                        let terminal = surfaces
                            .iter()
                            .find(|s| {
                                s.client_id == target_client && s.surface_id == target_surface
                            })
                            .is_some_and(|s| is_terminal_app_id(&s.app_id));
                        let locked = input.locked_modifiers;
                        let depressed = if terminal {
                            (1 << 2) | (1 << 0) // Ctrl + Shift
                        } else {
                            1 << 2 // Ctrl
                        };
                        queue_input(
                            &mut input,
                            target_client,
                            RoutedInput::Modifiers {
                                depressed,
                                latched: 0,
                                locked,
                                group: 0,
                            },
                        );
                        queue_input(
                            &mut input,
                            target_client,
                            RoutedInput::Key {
                                key: 47,
                                pressed: true,
                            },
                        );
                        queue_input(
                            &mut input,
                            target_client,
                            RoutedInput::Key {
                                key: 47,
                                pressed: false,
                            },
                        );
                        queue_input(
                            &mut input,
                            target_client,
                            RoutedInput::Modifiers {
                                depressed: 0,
                                latched: 0,
                                locked,
                                group: 0,
                            },
                        );
                    }
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_CLIPBOARD_PIN {
                let entry_id = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
                let pinned = reader.uint()? != 0;
                let mut clipboard = context.clipboard.locked();
                if let Some(entry) = clipboard.history.iter_mut().find(|e| e.id == entry_id) {
                    entry.pinned = pinned;
                    clipboard.history_generation = clipboard.history_generation.wrapping_add(1);
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_CLIPBOARD_DELETE {
                let entry_id = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
                let mut clipboard = context.clipboard.locked();
                let before = clipboard.history.len();
                clipboard.history.retain(|e| e.id != entry_id);
                if clipboard.history.len() != before {
                    clipboard.history_generation = clipboard.history_generation.wrapping_add(1);
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_CLIPBOARD_CLEAR {
                let mut clipboard = context.clipboard.locked();
                let before = clipboard.history.len();
                clipboard.history.retain(|e| e.pinned);
                if clipboard.history.len() != before {
                    clipboard.history_generation = clipboard.history_generation.wrapping_add(1);
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_LAYOUT_MODE {
                let Some(mode) = LayoutMode::from_u32(reader.uint()?) else {
                    return Err(protocol_error("invalid crystal_shell_v1 layout mode"));
                };
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.locked();
                let mut input = context.input.locked();
                sync_surfaces_into_wm(&mut input, &surfaces);
                let reserved = (input.reserved_top, input.reserved_bottom);
                if input.wm.set_layout_mode(mode, output, reserved, now) {
                    sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_PORTAL_INHIBIT {
                let inhibited = reader.uint()? != 0;
                context.input.locked().portal_inhibited = inhibited;
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_LOCK_INFO {
                let media = reader.string()?.chars().take(256).collect();
                let lines = reader.string()?.chars().take(1024).collect();
                context.input.locked().lock_info = Some((media, lines));
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_REGISTER_SHORTCUT {
                let shortcut_id = reader.uint()?;
                let mods = reader.uint()?;
                let key = reader.uint()?;
                let mut input = context.input.locked();
                input
                    .portal_shortcuts
                    .retain(|&(id, _, _)| id != shortcut_id);
                // Ctrl, Alt, or Super must be held (Shift 1, Ctrl 2, Alt 4,
                // Super 8): a plain key would take typing from every window.
                if mods & (2 | 4 | 8) != 0 && input.portal_shortcuts.len() < 128 {
                    input.portal_shortcuts.push((shortcut_id, mods, key));
                }
                return Ok(());
            }
            // The AI connection prompt and its sessions belong to the shell
            // alone, never to the desktop client.
            if matches!(
                message.opcode,
                protocol::SHELL_REQ_AGENT_CONSENT_ANSWER
                    | protocol::SHELL_REQ_END_AGENT_SESSIONS
                    | protocol::SHELL_REQ_AGENT_LAUNCH_RESULT
            ) {
                if context.client_id != SHELL_CLIENT {
                    return Err(protocol_error("AI connection requests are the shell's"));
                }
                match message.opcode {
                    protocol::SHELL_REQ_AGENT_CONSENT_ANSWER => {
                        let session = reader.uint()?;
                        let grant = reader.uint()?;
                        super::a11y_dispatch::with_a11y(context, |hub, _| {
                            hub.answer_consent(session, grant);
                        });
                    }
                    protocol::SHELL_REQ_AGENT_LAUNCH_RESULT => {
                        let serial = reader.uint()?;
                        let launched = reader.uint()? != 0;
                        super::a11y_dispatch::with_a11y(context, |hub, _| {
                            hub.launch_answered(serial, launched);
                        });
                    }
                    _ => {
                        context.input.locked().end_agent_sessions = true;
                        context.bell.ring_compositor();
                    }
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_UNREGISTER_SHORTCUT {
                let shortcut_id = reader.uint()?;
                let mut input = context.input.locked();
                input
                    .portal_shortcuts
                    .retain(|&(id, _, _)| id != shortcut_id);
                input.active_portal_shortcuts.remove(&shortcut_id);
                return Ok(());
            }
            let client = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
            let surface = reader.uint()?;
            let output = unpack_size(context.output_size.load(Ordering::Acquire));
            let now = Instant::now();
            let mut surfaces = context.shared.locked();
            let Some(index) = surfaces
                .iter()
                .position(|window| window.client_id == client && window.surface_id == surface)
            else {
                // The window may have closed while the request was in
                // flight; the shell learns of that from its own events.
                return Ok(());
            };
            let mut input = context.input.locked();
            sync_surfaces_into_wm(&mut input, &surfaces);
            let reserved = (input.reserved_top, input.reserved_bottom);
            let id = (client, surface);
            match message.opcode {
                protocol::SHELL_REQ_ACTIVATE => {
                    activate_window(&mut input, &mut surfaces, index, output, now);
                }
                protocol::SHELL_REQ_MINIMIZE => {
                    minimize_window(&mut input, &mut surfaces, index, output, now);
                }
                protocol::SHELL_REQ_CLOSE => {
                    queue_input(&mut input, client, RoutedInput::Close { surface });
                }
                protocol::SHELL_REQ_MOVE_TO_WORKSPACE => {
                    let target = reader.uint()?.min(u32::from(wm::MAX_WORKSPACE)) as u8;
                    if input
                        .wm
                        .move_to_workspace(id, target, output, reserved, now)
                    {
                        surfaces[index].workspace = target;
                        if input.keyboard_focus == Some(id) && target != input.active_workspace {
                            let next = input.wm.focused();
                            set_keyboard_focus(&mut input, next);
                        }
                        sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                    }
                }
                protocol::SHELL_REQ_SET_MAXIMIZED | protocol::SHELL_REQ_SET_FULLSCREEN => {
                    let value = reader.uint()? != 0;
                    if message.opcode == protocol::SHELL_REQ_SET_MAXIMIZED {
                        if input.wm.is_phone() {
                            return Ok(());
                        }
                        surfaces[index].maximized = value;
                        if let Some(w) = input.wm.window_mut(id) {
                            w.maximized = value;
                        }
                    } else {
                        surfaces[index].fullscreen = value;
                        if let Some(w) = input.wm.window_mut(id) {
                            w.fullscreen = value;
                        }
                    }
                    input.wm.relayout_workspace(
                        surfaces[index].workspace,
                        output,
                        reserved,
                        now,
                        false,
                    );
                    queue_input(
                        &mut input,
                        client,
                        RoutedInput::WindowState {
                            surface,
                            maximized: (message.opcode == protocol::SHELL_REQ_SET_MAXIMIZED)
                                .then_some(value),
                            fullscreen: (message.opcode == protocol::SHELL_REQ_SET_FULLSCREEN)
                                .then_some(value),
                        },
                    );
                }
                protocol::SHELL_REQ_SET_FLOATING => {
                    let value = reader.uint()? != 0;
                    if input
                        .wm
                        .set_window_floating(id, value, output, reserved, now)
                    {
                        sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                    }
                }
                protocol::SHELL_REQ_SET_ALWAYS_ON_TOP => {
                    let value = reader.uint()? != 0;
                    if input.wm.set_always_on_top(id, value) {
                        sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                    }
                }
                protocol::SHELL_REQ_SET_PIP => {
                    let value = reader.uint()? != 0;
                    if input.wm.set_pip(id, value, output, reserved, now) {
                        let max_state = input.wm.window(id).map(|w| w.maximized);
                        if let Some(max) = max_state {
                            queue_input(
                                &mut input,
                                client,
                                RoutedInput::WindowState {
                                    surface,
                                    maximized: Some(max),
                                    fullscreen: Some(false),
                                },
                            );
                        }
                        sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                    }
                }
                protocol::SHELL_REQ_SNAP_WINDOW => {
                    let zone = reader.uint()?;
                    if let Some(target) = SnapTarget::from_u32(zone) {
                        if input.wm.is_window_tiled(id) {
                            let _ = input
                                .wm
                                .set_window_floating(id, true, output, reserved, now);
                        }
                        if input.wm.snap_window(id, target, output, reserved, now) {
                            let max_state = input.wm.window(id).map(|w| w.maximized);
                            if let Some(max) = max_state {
                                queue_input(
                                    &mut input,
                                    client,
                                    RoutedInput::WindowState {
                                        surface,
                                        maximized: Some(max),
                                        fullscreen: None,
                                    },
                                );
                            }
                            sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                        }
                    }
                }
                _ => return Err(protocol_error("unsupported crystal_shell_v1 request")),
            }
        }
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}
