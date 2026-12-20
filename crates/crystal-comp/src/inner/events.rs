//! Outbound Wayland events: shell state, captures, theme, outputs, keymap, and input.

use super::{
    ClientContext, DEFAULT_REFRESH_MHZ, DESKTOP_CLIENT, Keymap, MAX_CLIPBOARD_WIRE_BYTES, Object,
    RoutedInput, SHELL_CLIENT, ShellState, SurfaceKind, WindowInfo, capture_wire, color_management,
    configure_window, input_method, next_serial, protocol, send_primary_selection_offer,
    send_selection_offer, sync_surfaces_into_wm, to_buffer_space, to_fixed, truncate_utf8,
};
use super::{ONESHOT, ONESHOT_SPENT, pointer_lock_allowed};
use crate::sync::Locked;
use crate::wm;
use crystal_sys::fd::AsFd;
use crystal_wayland::{Arguments, Connection};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

/// `crystal_shell_v1.window_icon`: the window's own icon, or none.
fn send_window_icon(
    connection: &mut Connection,
    shell: u32,
    window: &WindowInfo,
) -> io::Result<()> {
    let icon = window.icon.as_deref();
    let mut pixels = Vec::new();
    for pixel in icon.map_or(&[][..], |icon| &icon.pixels) {
        pixels.extend_from_slice(&pixel.to_ne_bytes());
    }
    connection.send(
        shell,
        protocol::SHELL_EVT_WINDOW_ICON,
        Arguments::new()
            .uint(window.client_id as u32)
            .uint((window.client_id >> 32) as u32)
            .uint(window.surface_id)
            .string(icon.and_then(|icon| icon.name.as_deref()).unwrap_or(""))
            .uint(icon.map_or(0, |icon| icon.size))
            .array(&pixels),
    )
}

/// Tells `crystal-capture` which of its frames are written.
pub(super) fn send_capture_results(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    if !context.capture_client {
        return Ok(());
    }
    let Some(object) = objects
        .iter()
        .find_map(|(id, object)| matches!(object, Object::CrystalCapture).then_some(*id))
    else {
        return Ok(());
    };
    let results: Vec<_> = {
        let mut input = context.input.locked();
        let (mine, rest): (VecDeque<_>, VecDeque<_>) = input
            .capture_results
            .drain(..)
            .partition(|result| result.0 == context.client_id);
        input.capture_results = rest;
        mine.into_iter().collect()
    };
    for (_, id, width, height, status) in results {
        connection.send(
            object,
            capture_wire::EVT_DONE,
            Arguments::new()
                .uint(id)
                .uint(width)
                .uint(height)
                .uint(status),
        )?;
    }
    Ok(())
}

pub(super) fn send_shell_state(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    let has_shell = objects
        .values()
        .any(|object| matches!(object, Object::CrystalShell { .. }));
    if !has_shell {
        return Ok(());
    }
    let raw_surfaces = context.shared.locked();
    let mut input = context.input.locked();
    sync_surfaces_into_wm(&mut input, &raw_surfaces);
    let windows = raw_surfaces
        .iter()
        .filter(|window| {
            context.client_id != DESKTOP_CLIENT && window.kind == SurfaceKind::Application
        })
        .map(|window| {
            let id = (window.client_id, window.surface_id);
            let wm_win = input.wm.window(id);
            let floating = wm_win.map_or(window.floating, |w| w.floating);
            let always_on_top = wm_win.is_some_and(|w| w.always_on_top);
            let pip = wm_win.is_some_and(|w| w.pip);
            WindowInfo {
                client_id: window.client_id,
                surface_id: window.surface_id,
                title: window.title.clone(),
                app_id: window.app_id.clone(),
                workspace: window.workspace,
                minimized: window.minimized,
                maximized: window.maximized,
                fullscreen: window.fullscreen,
                floating,
                always_on_top,
                pip,
                pid: input
                    .client_pids
                    .get(&window.client_id)
                    .copied()
                    .unwrap_or(0),
                icon: window.icon.clone(),
            }
        })
        .collect::<Vec<_>>();
    let mut workspace_occupancy = input.wm.workspace_occupancy();
    for window in &windows {
        if (window.workspace as usize) < wm::WORKSPACE_COUNT {
            workspace_occupancy |= 1u16 << window.workspace;
        }
    }
    let workspace = input.active_workspace;
    let focus = input.keyboard_focus;
    let layout_mode = input.wm.layout_mode();
    let phone = if !input.wm.is_phone() {
        protocol::PHONE_OFF
    } else if input.wm.phone_front().is_some() {
        protocol::PHONE_APP
    } else {
        protocol::PHONE_HOME
    };
    let (panel_events, menu_events, media_keys, shortcut_events, system_bell, lock_shown): (
        Vec<_>,
        Vec<_>,
        Vec<_>,
        Vec<_>,
        Option<_>,
        Option<bool>,
    ) = if context.client_id == SHELL_CLIENT {
        (
            input.panel_requests.drain(..).collect(),
            input.window_menu_requests.drain(..).collect(),
            input.media_keys.drain(..).collect(),
            input.shortcut_events.drain(..).collect(),
            input.system_bell.take(),
            input.lock_shown.take(),
        )
    } else {
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), None, None)
    };
    drop(input);
    drop(raw_surfaces);
    let clipboard_snapshot = if context.client_id == SHELL_CLIENT {
        let clipboard = context.clipboard.locked();
        Some((clipboard.history_generation, clipboard.history.clone()))
    } else {
        None
    };
    let wallpaper_luma_snapshot = if context.client_id == DESKTOP_CLIENT {
        let theme = context.theme.locked();
        Some((
            theme.wallpaper_luma_generation,
            theme.wallpaper_luma.clone(),
        ))
    } else {
        None
    };
    let output_size = context.output_size.load(Ordering::Acquire);
    for (id, object) in objects.iter_mut() {
        let Object::CrystalShell {
            last_state,
            clipboard_generation,
            wallpaper_luma_generation,
        } = object
        else {
            continue;
        };
        let state = ShellState {
            windows: windows.clone(),
            workspace,
            focus,
            output_size,
            layout_mode,
            workspace_occupancy,
            phone,
        };
        if last_state.as_ref() != Some(&state) {
            connection.send(*id, protocol::SHELL_EVT_WINDOWS_CLEAR, Arguments::new())?;
            for window in &windows {
                connection.send(
                    *id,
                    protocol::SHELL_EVT_WINDOW,
                    Arguments::new()
                        .uint(window.client_id as u32)
                        .uint((window.client_id >> 32) as u32)
                        .uint(window.surface_id)
                        .uint(u32::from(window.workspace))
                        .uint(u32::from(window.minimized))
                        .string(&window.title)
                        .string(&window.app_id)
                        .uint(u32::from(window.maximized))
                        .uint(u32::from(window.fullscreen))
                        .uint(u32::from(window.floating))
                        .uint(window.pid),
                )?;
                let flags = u32::from(window.always_on_top) | (u32::from(window.pip) << 1);
                if flags != 0 {
                    connection.send(
                        *id,
                        protocol::SHELL_EVT_WINDOW_FLAGS,
                        Arguments::new()
                            .uint(window.client_id as u32)
                            .uint((window.client_id >> 32) as u32)
                            .uint(window.surface_id)
                            .uint(flags),
                    )?;
                }
                // Icons go out only when they change (or on the first state).
                let previous = last_state.as_ref().and_then(|last| {
                    last.windows
                        .iter()
                        .find(|old| {
                            (old.client_id, old.surface_id) == (window.client_id, window.surface_id)
                        })
                        .map(|old| old.icon.as_ref())
                });
                let changed = match (previous, window.icon.as_ref()) {
                    (Some(Some(old)), Some(new)) => !Arc::ptr_eq(old, new),
                    (Some(old), new) => old.is_some() != new.is_some(),
                    (None, new) => new.is_some(),
                };
                if changed {
                    send_window_icon(connection, *id, window)?;
                }
            }
            let (focus_client, focus_surface) = focus.unwrap_or((0, 0));
            connection.send(
                *id,
                protocol::SHELL_EVT_STATE,
                Arguments::new()
                    .uint(u32::from(workspace))
                    .uint(focus_client as u32)
                    .uint((focus_client >> 32) as u32)
                    .uint(focus_surface)
                    .uint((output_size >> 32) as u32)
                    .uint(output_size as u32)
                    .uint(layout_mode.as_u32())
                    .uint(u32::from(workspace_occupancy))
                    .uint(phone),
            )?;
            *last_state = Some(state);
        }
        for &panel in &panel_events {
            connection.send(
                *id,
                protocol::SHELL_EVT_OPEN_PANEL,
                Arguments::new().uint(panel),
            )?;
        }
        for &key in &media_keys {
            connection.send(
                *id,
                protocol::SHELL_EVT_MEDIA_KEY,
                Arguments::new().uint(key),
            )?;
        }
        if let Some((client, surface)) = system_bell {
            connection.send(
                *id,
                protocol::SHELL_EVT_SYSTEM_BELL,
                Arguments::new()
                    .uint(client as u32)
                    .uint((client >> 32) as u32)
                    .uint(surface),
            )?;
        }
        if let Some(shown) = lock_shown {
            connection.send(
                *id,
                protocol::SHELL_EVT_LOCK_SHOWN,
                Arguments::new().uint(u32::from(shown)),
            )?;
        }
        for &(shortcut_id, pressed) in &shortcut_events {
            connection.send(
                *id,
                protocol::SHELL_EVT_SHORTCUT_TRIGGERED,
                Arguments::new().uint(shortcut_id).uint(pressed),
            )?;
        }
        for &(client, surface, x, y) in &menu_events {
            connection.send(
                *id,
                protocol::SHELL_EVT_WINDOW_MENU,
                Arguments::new()
                    .uint(client as u32)
                    .uint((client >> 32) as u32)
                    .uint(surface)
                    .int(x)
                    .int(y),
            )?;
        }
        if let Some((generation, ref entries)) = clipboard_snapshot
            && *clipboard_generation != generation
        {
            connection.send(*id, protocol::SHELL_EVT_CLIPBOARD_CLEAR, Arguments::new())?;
            for entry in entries {
                let preview = truncate_utf8(&entry.text, MAX_CLIPBOARD_WIRE_BYTES);
                let thumb = entry.data.as_ref().and_then(|data| data.thumb.as_deref());
                connection.send(
                    *id,
                    protocol::SHELL_EVT_CLIPBOARD_ITEM,
                    Arguments::new()
                        .uint(entry.id as u32)
                        .uint((entry.id >> 32) as u32)
                        .uint(u32::from(entry.pinned))
                        .string(preview)
                        .uint(entry.kind)
                        .uint(thumb.map_or(0, |t| t.0))
                        .uint(thumb.map_or(0, |t| t.1))
                        .array(thumb.map_or(&[][..], |t| &t.2)),
                )?;
            }
            *clipboard_generation = generation;
        }
        if let Some((generation, ref luma)) = wallpaper_luma_snapshot
            && *wallpaper_luma_generation != generation
        {
            if let Some((width, height, bytes)) = luma {
                connection.send(
                    *id,
                    protocol::SHELL_EVT_WALLPAPER_LUMA,
                    Arguments::new().uint(*width).uint(*height).array(bytes),
                )?;
            }
            *wallpaper_luma_generation = generation;
        }
    }
    Ok(())
}

pub(super) fn send_theme_state(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    let (global, owned_surfaces, compact) = {
        let theme = context.theme.locked();
        let owned = theme
            .surfaces
            .iter()
            .filter_map(|(&(client, surface), &wire)| {
                (client == context.client_id).then_some((surface, wire))
            })
            .collect::<Vec<_>>();
        (theme.global, owned, theme.compact)
    };
    let live_surfaces = objects
        .iter()
        .filter_map(|(&id, object)| matches!(object, Object::Surface { .. }).then_some(id))
        .collect::<HashSet<_>>();
    for (&id, object) in objects.iter_mut() {
        let Object::CrystalTheme {
            version,
            last_state,
            last_surfaces,
            last_layout,
        } = object
        else {
            continue;
        };
        if *version >= 2 && *last_layout != Some(compact) {
            let layout = if compact {
                protocol::LAYOUT_COMPACT
            } else {
                protocol::LAYOUT_DESKTOP
            };
            connection.send(
                id,
                protocol::THEME_EVT_LAYOUT,
                Arguments::new().uint(layout),
            )?;
            *last_layout = Some(compact);
        }
        if *last_state != Some(global) {
            connection.send(
                id,
                protocol::THEME_EVT_TOKENS,
                Arguments::new()
                    .uint(global.side)
                    .uint(global.k)
                    .uint(global.luma)
                    .uint(global.accent)
                    .uint(global.flags),
            )?;
            *last_state = Some(global);
        }
        last_surfaces.retain(|surface_id, _| live_surfaces.contains(surface_id));
        for &(surface_id, wire) in &owned_surfaces {
            if !live_surfaces.contains(&surface_id) {
                continue;
            }
            if last_surfaces.get(&surface_id) != Some(&wire) {
                connection.send(
                    id,
                    protocol::THEME_EVT_SURFACE_TOKENS,
                    Arguments::new()
                        .object(surface_id)
                        .uint(wire.side)
                        .uint(wire.k)
                        .uint(wire.luma)
                        .uint(wire.accent)
                        .uint(wire.flags),
                )?;
                last_surfaces.insert(surface_id, wire);
            }
        }
    }
    Ok(())
}

pub(super) fn integer_output_scale(scale_120: u32) -> i32 {
    scale_120.max(120).div_ceil(120) as i32
}

pub(super) fn send_output(
    connection: &mut Connection,
    id: u32,
    physical_size: u64,
    scale_120: u32,
    refresh_mhz: u32,
    version: u32,
) -> io::Result<()> {
    let refresh_mhz = match refresh_mhz {
        0 => DEFAULT_REFRESH_MHZ,
        refresh => refresh,
    };
    let width = (physical_size >> 32) as i32;
    let height = physical_size as u32 as i32;
    let int_scale = integer_output_scale(scale_120);
    connection.send(
        id,
        0,
        Arguments::new()
            .int(0)
            .int(0)
            .int(300)
            .int(170)
            .int(0)
            .string("Crystal")
            .string("Virtual Output")
            .int(0),
    )?;
    connection.send(
        id,
        1,
        Arguments::new()
            .uint(3)
            .int(width)
            .int(height)
            .int(refresh_mhz as i32),
    )?;
    if version >= 2 {
        connection.send(id, 3, Arguments::new().int(int_scale))?;
    }
    if version >= 4 {
        connection.send(id, 4, Arguments::new().string("Crystal-0"))?;
        connection.send(id, 5, Arguments::new().string("Crystal Virtual Output"))?;
    }
    if version >= 2 {
        connection.send(id, 2, Arguments::new())?;
    }
    Ok(())
}

pub(super) fn send_pending_output(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let (color_generation, color) = *context.gpu.color.locked();
    if color_generation != context.last_color_generation {
        context.last_color_generation = color_generation;
        color_management::send_output_changed(connection, objects, &color)?;
    }
    let size = context.output_size.load(Ordering::Acquire);
    let phys_size = context.physical_output_size.load(Ordering::Acquire);
    let scale_120 = context.output_scale_120.load(Ordering::Acquire);
    let size_changed = size != context.last_output_size;
    let phys_changed = phys_size != context.last_physical_output_size;
    let scale_changed = scale_120 != context.last_output_scale_120;
    let refresh = context.gpu.refresh.load(Ordering::Acquire);
    let refresh_changed = std::mem::replace(&mut context.last_refresh, refresh) != refresh;
    if !size_changed && !phys_changed && !scale_changed && !refresh_changed {
        return Ok(());
    }
    let outputs = objects
        .iter()
        .filter_map(|(id, object)| match object {
            Object::Output { version } => Some((*id, *version)),
            _ => None,
        })
        .collect::<Vec<_>>();
    for (id, version) in outputs {
        send_output(connection, id, phys_size, scale_120, refresh, version)?;
    }
    if scale_changed {
        let fractional_ids: Vec<u32> = objects
            .iter()
            .filter_map(|(id, object)| {
                matches!(object, Object::FractionalScale { .. }).then_some(*id)
            })
            .collect();
        for id in fractional_ids {
            connection.send(id, 0, Arguments::new().uint(scale_120))?;
        }
        let has_compositor_v6 = objects
            .values()
            .any(|object| matches!(object, Object::Compositor { version } if *version >= 6));
        if has_compositor_v6 {
            let int_scale = integer_output_scale(scale_120);
            let surface_ids: Vec<u32> = objects
                .iter()
                .filter_map(|(id, object)| matches!(object, Object::Surface { .. }).then_some(*id))
                .collect();
            for id in surface_ids {
                connection.send(id, 2, Arguments::new().int(int_scale))?;
            }
        }
    }
    if size_changed {
        let configured = objects
            .iter()
            .filter_map(|(id, object)| match object {
                Object::XdgToplevel {
                    xdg_surface,
                    maximized,
                    fullscreen,
                    ..
                } if *maximized || *fullscreen => {
                    Some((*id, *xdg_surface, *maximized, *fullscreen))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        for (toplevel, xdg_surface, maximized, fullscreen) in configured {
            configure_window(
                connection,
                objects,
                toplevel,
                xdg_surface,
                maximized,
                fullscreen,
                context,
            )?;
        }
    }
    context.last_output_size = size;
    context.last_physical_output_size = phys_size;
    context.last_output_scale_120 = scale_120;
    Ok(())
}

pub(super) fn send_pending_keymap(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    keymap: &Mutex<Option<Keymap>>,
) -> io::Result<()> {
    let Some(keymap) = keymap.locked().as_ref().map(|keymap| {
        (
            keymap.format,
            keymap.file.try_clone(),
            keymap.size,
            keymap.repeat,
            keymap.generation,
        )
    }) else {
        return Ok(());
    };
    let (format, file, size, repeat, generation) = keymap;
    let file = file?;
    for (id, object) in objects.iter_mut() {
        if let Object::Keyboard {
            keymap_sent,
            version,
        } = object
            && *keymap_sent != generation
        {
            connection.send_fd(
                *id,
                0,
                Arguments::new().uint(format).uint(size),
                file.as_fd(),
            )?;
            // `repeat_info` arrived in version 4.
            if *version >= 4 {
                connection.send(*id, 5, Arguments::new().int(repeat.0).int(repeat.1))?;
            }
            *keymap_sent = generation;
        }
    }
    Ok(())
}

/// Motion kept back while the client does not read. Each new position
/// replaces the last, so a busy app loses no click or key to a full queue;
/// it gets the latest position before the next other event, or once it has
/// read everything.
#[derive(Default)]
pub(super) struct HeldInput {
    pointer: Option<(f64, f64)>,
    /// Summed `(dx, dy, unaccelerated dx, dy)`.
    relative: Option<[f64; 4]>,
    /// `wl_data_device.motion`.
    pub(super) drag: Option<(f64, f64)>,
}

impl HeldInput {
    /// Keeps `event` back when it is motion.
    fn hold(&mut self, event: &RoutedInput) -> bool {
        match *event {
            RoutedInput::PointerMotion { x, y } => self.pointer = Some((x, y)),
            RoutedInput::RelativePointerMotion {
                dx,
                dy,
                unaccel_dx,
                unaccel_dy,
            } => {
                let sum = self.relative.get_or_insert_default();
                for (sum, step) in sum.iter_mut().zip([dx, dy, unaccel_dx, unaccel_dy]) {
                    *sum += step;
                }
            }
            _ => return false,
        }
        true
    }

    /// The motion kept back, one event at a time.
    fn release(&mut self) -> Option<RoutedInput> {
        if let Some([dx, dy, unaccel_dx, unaccel_dy]) = self.relative.take() {
            return Some(RoutedInput::RelativePointerMotion {
                dx,
                dy,
                unaccel_dx,
                unaccel_dy,
            });
        }
        let (x, y) = self.pointer.take()?;
        Some(RoutedInput::PointerMotion { x, y })
    }

    /// The next event to send from `events`, or `None` when the rest can
    /// wait. `behind`: the client has not read what it was sent before.
    fn next(&mut self, events: &mut VecDeque<RoutedInput>, behind: bool) -> Option<RoutedInput> {
        while behind && self.hold(events.front()?) {
            events.pop_front();
        }
        self.release().or_else(|| events.pop_front())
    }
}

pub(super) fn send_pending_input(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    // Every wl_pointer and wl_keyboard the client holds gets the events
    // (Firefox binds a second seat whose pointer GTK never reads).
    let mut pointers = objects
        .iter()
        .filter_map(|(id, object)| matches!(object, Object::Pointer { .. }).then_some(*id))
        .collect::<Vec<_>>();
    pointers.sort_unstable();
    // From version 5 a client applies pointer events only at `frame`
    // (GTK, Qt, Chromium, and Firefox ignore an unframed scroll).
    let framed = pointers
        .iter()
        .copied()
        .filter(|id| matches!(objects.get(id), Some(Object::Pointer { version }) if *version >= 5))
        .collect::<Vec<_>>();
    let mut keyboards = objects
        .iter()
        .filter_map(|(id, object)| matches!(object, Object::Keyboard { .. }).then_some(*id))
        .collect::<Vec<_>>();
    keyboards.sort_unstable();
    let mut events = context
        .input
        .locked()
        .queues
        .remove(&context.client_id)
        .unwrap_or_default();
    while let Some(event) = context
        .held_input
        .next(&mut events, connection.has_queued_output())
    {
        let mut pointer_event = matches!(
            event,
            RoutedInput::PointerEnter { .. }
                | RoutedInput::PointerLeave { .. }
                | RoutedInput::PointerMotion { .. }
                | RoutedInput::PointerButton { .. }
                | RoutedInput::PointerAxis { .. }
                | RoutedInput::RelativePointerMotion { .. }
        );
        match event {
            RoutedInput::PointerEnter { surface, x, y } => {
                if !objects.contains_key(&surface) {
                    continue;
                }
                context.pointer_surface = Some(surface);
                let (x, y) = to_buffer_space(context, Some(surface), x, y);
                if !pointers.is_empty() {
                    let serial = next_serial(context);
                    for &id in &pointers {
                        connection.send(
                            id,
                            0,
                            Arguments::new()
                                .uint(serial)
                                .object(surface)
                                .int(to_fixed(x))
                                .int(to_fixed(y)),
                        )?;
                    }
                }
                // A waiting constraint (persistent, or one-shot never
                // yet active) takes effect once the pointer is over its
                // surface and the client has the keyboard.
                let mut hub = context.input.locked();
                if pointer_lock_allowed(&hub, context.client_id) {
                    let mut activated = Vec::new();
                    for (&obj_id, obj) in objects.iter_mut() {
                        match obj {
                            Object::LockedPointer {
                                surface: s,
                                lifetime,
                                active,
                            } if *s == surface && !*active && *lifetime != ONESHOT_SPENT => {
                                *active = true;
                                hub.pointer_lock = Some((context.client_id, surface));
                                activated.push(obj_id);
                            }
                            Object::ConfinedPointer {
                                surface: s,
                                lifetime,
                                active,
                            } if *s == surface && !*active && *lifetime != ONESHOT_SPENT => {
                                *active = true;
                                activated.push(obj_id);
                            }
                            _ => {}
                        }
                    }
                    drop(hub);
                    for obj_id in activated {
                        connection.send(obj_id, 0, Arguments::new())?;
                    }
                }
            }
            RoutedInput::PointerLeave { surface } => {
                if objects.contains_key(&surface) {
                    if !pointers.is_empty() {
                        let serial = next_serial(context);
                        for &id in &pointers {
                            connection.send(
                                id,
                                1,
                                Arguments::new().uint(serial).object(surface),
                            )?;
                        }
                    }
                } else {
                    pointer_event = false;
                }
                deactivate_constraints(connection, objects, context, surface)?;
            }
            RoutedInput::PointerUnconstrain { surface } => {
                pointer_event = false;
                deactivate_constraints(connection, objects, context, surface)?;
            }
            RoutedInput::PointerMotion { x, y } => {
                let (x, y) = to_buffer_space(context, context.pointer_surface, x, y);
                for &id in &pointers {
                    connection.send(
                        id,
                        2,
                        Arguments::new().uint(0).int(to_fixed(x)).int(to_fixed(y)),
                    )?;
                }
            }
            RoutedInput::PointerButton { button, pressed } => {
                if !pointers.is_empty() {
                    let serial = next_serial(context);
                    if pressed {
                        context.last_pointer_button_serial = Some(serial);
                    }
                    for &id in &pointers {
                        connection.send(
                            id,
                            3,
                            Arguments::new()
                                .uint(serial)
                                .uint(0)
                                .uint(button)
                                .uint(u32::from(pressed)),
                        )?;
                    }
                }
            }
            RoutedInput::PointerAxis { axis, value } => {
                for &id in &pointers {
                    let version = match objects.get(&id) {
                        Some(Object::Pointer { version }) => *version,
                        _ => 1,
                    };
                    if version >= 5 {
                        connection.send(id, 6, Arguments::new().uint(0))?;
                    }
                    if version >= 8 {
                        let v120 = (value * 12.0).round() as i32;
                        connection.send(id, 9, Arguments::new().uint(axis).int(v120))?;
                    }
                    if version >= 9 {
                        connection.send(id, 10, Arguments::new().uint(axis).uint(0))?;
                    }
                    connection.send(
                        id,
                        4,
                        Arguments::new().uint(0).uint(axis).int(to_fixed(value)),
                    )?;
                }
            }
            RoutedInput::RelativePointerMotion {
                dx,
                dy,
                unaccel_dx,
                unaccel_dy,
            } => {
                let rel_pointers: Vec<u32> = objects
                    .iter()
                    .filter_map(|(id, obj)| matches!(obj, Object::RelativePointer).then_some(*id))
                    .collect();
                if rel_pointers.is_empty() {
                    // Nothing to tell, so no wl_pointer.frame either.
                    continue;
                }
                for id in rel_pointers {
                    connection.send(
                        id,
                        0,
                        Arguments::new()
                            .uint(0)
                            .uint(0)
                            .int(to_fixed(dx))
                            .int(to_fixed(dy))
                            .int(to_fixed(unaccel_dx))
                            .int(to_fixed(unaccel_dy)),
                    )?;
                }
            }
            RoutedInput::KeyboardEnter { surface } => {
                if !objects.contains_key(&surface) {
                    continue;
                }
                // Wayland requires sending the current wl_data_device.selection
                // immediately before wl_keyboard.enter so focused clients (GTK,
                // Qt, Firefox, Chrome, Crystal apps) always see the clipboard.
                let (current_selection, current_primary) = {
                    let clipboard = context.clipboard.locked();
                    (
                        clipboard.selection.clone(),
                        clipboard.primary_selection.clone(),
                    )
                };
                if current_selection.is_some() {
                    send_selection_offer(connection, objects, context, current_selection)?;
                }
                if current_primary.is_some() {
                    send_primary_selection_offer(connection, objects, context, current_primary)?;
                }
                if !keyboards.is_empty() {
                    let serial = next_serial(context);
                    for &id in &keyboards {
                        connection.send(
                            id,
                            1,
                            Arguments::new().uint(serial).object(surface).array(&[]),
                        )?;
                    }
                }
                input_method::enter(connection, objects, surface)?;
            }
            RoutedInput::KeyboardLeave { surface } => {
                if !objects.contains_key(&surface) {
                    continue;
                }
                if !keyboards.is_empty() {
                    let serial = next_serial(context);
                    for &id in &keyboards {
                        connection.send(id, 2, Arguments::new().uint(serial).object(surface))?;
                    }
                }
                input_method::leave(connection, objects, surface)?;
            }
            RoutedInput::Key { key, pressed } => {
                if !keyboards.is_empty() {
                    let serial = next_serial(context);
                    for &id in &keyboards {
                        connection.send(
                            id,
                            3,
                            Arguments::new()
                                .uint(serial)
                                .uint(0)
                                .uint(key)
                                .uint(u32::from(pressed)),
                        )?;
                    }
                }
            }
            RoutedInput::Modifiers {
                depressed,
                latched,
                locked,
                group,
            } => {
                if !keyboards.is_empty() {
                    let serial = next_serial(context);
                    for &id in &keyboards {
                        connection.send(
                            id,
                            4,
                            Arguments::new()
                                .uint(serial)
                                .uint(depressed)
                                .uint(latched)
                                .uint(locked)
                                .uint(group),
                        )?;
                    }
                }
            }
            RoutedInput::Close { surface } => {
                let top = objects.values().find_map(|object| match object {
                    Object::XdgSurface {
                        surface: xdg_surface,
                        toplevel: Some(top),
                        ..
                    } if *xdg_surface == surface => Some(*top),
                    _ => None,
                });
                if let Some(top) = top {
                    connection.send(top, 1, Arguments::new())?;
                }
            }
            RoutedInput::Configure {
                surface,
                width,
                height,
            } => {
                let target = objects.iter().find_map(|(id, object)| match object {
                    Object::XdgSurface {
                        surface: xdg_surface,
                        toplevel: Some(top),
                        ..
                    } if *xdg_surface == surface => Some((*id, *top)),
                    _ => None,
                });
                if let Some((xdg, top)) = target {
                    // Activated, plus resizing while a resize drag lasts and
                    // tiled edges when tiled (so GTK/Firefox drop CSD shadows
                    // and size strictly to the tile). Each configure replaces
                    // the whole state: leaving out fullscreen or maximized
                    // tells the client it ended (Chromium then shrinks a
                    // fullscreen video back into its page).
                    let id = (context.client_id, surface);
                    let (resizing, tiled, maximized, fullscreen, size) = {
                        let input = context.input.locked();
                        let tiled = input.wm.is_window_tiled(id);
                        let (maximized, fullscreen) =
                            input.wm.window(id).map_or((false, false), |w| {
                                let maximized = w.maximized && !tiled && !input.wm.is_phone();
                                (maximized, w.fullscreen)
                            });
                        // A size queued before the state changed is stale.
                        let size = input
                            .wm
                            .target_content_rect(id)
                            .filter(|_| maximized || fullscreen)
                            .map_or((width, height), |target| (target.width, target.height));
                        (
                            input
                                .resizing
                                .is_some_and(|resize| (resize.client, resize.surface) == id),
                            tiled,
                            maximized,
                            fullscreen,
                            size,
                        )
                    };
                    let toplevel_version = match objects.get(&top) {
                        Some(Object::XdgToplevel { version, .. }) => *version,
                        _ => 1,
                    };
                    let mut states = 4u32.to_ne_bytes().to_vec();
                    if maximized {
                        states.extend(1u32.to_ne_bytes());
                    }
                    if fullscreen {
                        states.extend(2u32.to_ne_bytes());
                    }
                    if resizing {
                        states.extend(3u32.to_ne_bytes());
                    }
                    if tiled && toplevel_version >= 2 {
                        for state in 5u32..=8 {
                            states.extend(state.to_ne_bytes());
                        }
                    }
                    connection.send(
                        top,
                        0,
                        Arguments::new()
                            .int(size.0 as i32)
                            .int(size.1 as i32)
                            .array(&states),
                    )?;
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
            }
            RoutedInput::WindowState {
                surface,
                maximized,
                fullscreen,
            } => {
                let target = objects.iter().find_map(|(id, object)| match object {
                    Object::XdgSurface {
                        surface: xdg_surface,
                        toplevel: Some(top),
                        ..
                    } if *xdg_surface == surface => Some((*id, *top)),
                    _ => None,
                });
                if let Some((xdg, top)) = target {
                    let (max, full) = match objects.get_mut(&top) {
                        Some(Object::XdgToplevel {
                            maximized: current_max,
                            fullscreen: current_full,
                            ..
                        }) => {
                            if let Some(value) = maximized {
                                *current_max = value;
                            }
                            if let Some(value) = fullscreen {
                                *current_full = value;
                            }
                            (*current_max, *current_full)
                        }
                        _ => continue,
                    };
                    configure_window(connection, objects, top, xdg, max, full, context)?;
                }
            }
        }
        if pointer_event {
            for &id in &framed {
                connection.send(id, 5, Arguments::new())?;
            }
        }
    }
    Ok(())
}

/// Ends the active pointer constraints on `surface`: a one-shot one is
/// spent, a persistent one waits for the pointer to come back.
fn deactivate_constraints(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext<'_>,
    surface: u32,
) -> io::Result<()> {
    let mut deactivated = Vec::new();
    for (&obj_id, obj) in objects.iter_mut() {
        match obj {
            Object::LockedPointer {
                surface: s,
                lifetime,
                active,
            }
            | Object::ConfinedPointer {
                surface: s,
                lifetime,
                active,
            } if *s == surface && *active => {
                *active = false;
                if *lifetime == ONESHOT {
                    *lifetime = ONESHOT_SPENT;
                }
                deactivated.push(obj_id);
            }
            _ => {}
        }
    }
    let mut hub = context.input.locked();
    if hub.pointer_lock == Some((context.client_id, surface)) {
        hub.pointer_lock = None;
    }
    drop(hub);
    for obj_id in deactivated {
        connection.send(obj_id, 1, Arguments::new())?;
    }
    Ok(())
}
