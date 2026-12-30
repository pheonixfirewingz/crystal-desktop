//! Outbound Wayland events: shell state, captures, theme, outputs, keymap, and input.

use super::commit::{
    STATE_ACTIVATED, STATE_FULLSCREEN, STATE_MAXIMIZED, STATE_RESIZING, STATES_TILED,
    send_toplevel_configure, unpack_size,
};
use super::{
    ClientContext, Contact, DEFAULT_REFRESH_MHZ, DESKTOP_CLIENT, Keymap, MAX_CLIPBOARD_WIRE_BYTES,
    Object, RoutedInput, SHELL_CLIENT, ShellState, SurfaceKind, Timed, WindowInfo, capture_wire,
    color_management, configure_window, input_method, next_serial, protocol,
    send_primary_selection_offer, send_selection_offer, sync_surfaces_into_wm_if_changed,
    to_buffer_space, to_fixed, truncate_utf8,
};
use crate::sync::Locked;
use crate::wm;
use crystal_renderer::Rect;
use crystal_sys::fd::AsFd;
use crystal_wayland::{Arguments, Connection};
use std::collections::{HashMap, VecDeque};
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
    sync_surfaces_into_wm_if_changed(&mut input, &raw_surfaces);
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
                attention: input.attention.contains(&id),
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
    let output = unpack_size(context.output_size.load(Ordering::Acquire));
    let reserved = (0, 0);
    let screens: Vec<(Rect, u8)> = input
        .wm
        .shown_workspaces()
        .into_iter()
        .enumerate()
        .map(|(head, shown)| (input.wm.head_area(head, output, reserved), shown))
        .collect();
    let focused_screen = input.wm.focused_head();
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
            screens: screens.clone(),
            focused_screen,
        };
        let screens_changed = last_state
            .as_ref()
            .is_none_or(|last| (&last.screens, last.focused_screen) != (&screens, focused_screen));
        if screens_changed {
            let bytes: Vec<u8> = screens
                .iter()
                .flat_map(|&(rect, shown)| {
                    [
                        rect.x,
                        rect.y,
                        rect.width as i32,
                        rect.height as i32,
                        i32::from(shown),
                    ]
                })
                .flat_map(i32::to_ne_bytes)
                .collect();
            connection.send(
                *id,
                protocol::SHELL_EVT_SCREENS,
                Arguments::new().uint(focused_screen as u32).array(&bytes),
            )?;
        }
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
                let flags = u32::from(window.always_on_top)
                    | (u32::from(window.pip) << 1)
                    | (u32::from(window.attention) << 2);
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
    // Only Crystal apps bind `crystal_theme_v1`, usually once.
    let themes: Vec<u32> = objects
        .iter()
        .filter_map(|(&id, object)| matches!(object, Object::CrystalTheme { .. }).then_some(id))
        .collect();
    if themes.is_empty() {
        return Ok(());
    }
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
    let live = |objects: &HashMap<u32, Object>, surface: &u32| {
        matches!(objects.get(surface), Some(Object::Surface { .. }))
    };
    for id in themes {
        // Which of the surfaces it last told about are gone.
        let gone: Vec<u32> = match objects.get(&id) {
            Some(Object::CrystalTheme { last_surfaces, .. }) => last_surfaces
                .keys()
                .filter(|surface| !live(objects, surface))
                .copied()
                .collect(),
            _ => continue,
        };
        let fresh: Vec<_> = owned_surfaces
            .iter()
            .filter(|(surface, _)| live(objects, surface))
            .copied()
            .collect();
        let Some(Object::CrystalTheme {
            version,
            last_state,
            last_surfaces,
            last_layout,
        }) = objects.get_mut(&id)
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
        for surface in gone {
            last_surfaces.remove(&surface);
        }
        for (surface_id, wire) in fresh {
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

/// What a `wl_output` and its `zxdg_output_v1` objects describe.
#[derive(Clone)]
pub(super) struct OutputState {
    /// Logical size, packed as `width << 32 | height`.
    pub logical_size: u64,
    /// Mode size in pixels, packed the same way.
    pub physical_size: u64,
    pub scale_120: u32,
    pub refresh_mhz: u32,
    /// Logical top-left corner on the desktop.
    pub position: (i32, i32),
    /// `wl_output.name` (the connector) and `description`.
    pub name: String,
    pub description: String,
    /// Physical size in millimetres.
    pub mm: (u32, u32),
}

impl OutputState {
    /// The primary display's state: its size and scale from the session's
    /// atomics, the rest from `heads`.
    pub fn primary(context: &ClientContext<'_>) -> Self {
        let heads = context.gpu.heads.locked();
        let primary = heads.head(0);
        Self {
            logical_size: context.output_size.load(Ordering::Acquire),
            physical_size: context.physical_output_size.load(Ordering::Acquire),
            scale_120: context.output_scale_120.load(Ordering::Acquire),
            refresh_mhz: context.gpu.refresh.load(Ordering::Acquire),
            position: (0, 0),
            name: primary.map_or_else(|| "Crystal-0".to_owned(), |head| head.name.clone()),
            description: primary
                .map(|head| head.description.clone())
                .filter(|description| !description.is_empty())
                .unwrap_or_else(|| "Crystal Virtual Output".to_owned()),
            mm: primary.map_or((300, 170), |head| head.mm),
        }
    }

    /// Head `id`'s state; the primary's for `0`, `None` once it is gone.
    pub fn of_head(context: &ClientContext<'_>, id: u32) -> Option<Self> {
        if id == 0 {
            return Some(Self::primary(context));
        }
        let heads = context.gpu.heads.locked();
        let head = heads.head(id)?;
        let pack = |(width, height): (u32, u32)| (u64::from(width) << 32) | u64::from(height);
        Some(Self {
            logical_size: pack((head.logical.width, head.logical.height)),
            physical_size: pack(head.physical),
            scale_120: head.scale_120,
            refresh_mhz: head.refresh_mhz,
            position: (head.logical.x, head.logical.y),
            name: head.name.clone(),
            description: if head.description.is_empty() {
                head.name.clone()
            } else {
                head.description.clone()
            },
            mm: head.mm,
        })
    }
}

/// Sends `zxdg_output_v1`'s geometry; `first` adds the name and
/// description it gets once. Before version 3 it ends with its own `done`.
pub(super) fn send_xdg_output(
    connection: &mut Connection,
    id: u32,
    version: u32,
    state: &OutputState,
    first: bool,
) -> io::Result<()> {
    let (width, height) = unpack_size(state.logical_size);
    connection.send(
        id,
        0,
        Arguments::new().int(state.position.0).int(state.position.1),
    )?;
    connection.send(id, 1, Arguments::new().int(width as i32).int(height as i32))?;
    if first && version >= 2 {
        connection.send(id, 3, Arguments::new().string(&state.name))?;
        connection.send(id, 4, Arguments::new().string(&state.description))?;
    }
    if version < 3 {
        connection.send(id, 2, Arguments::new())?;
    }
    Ok(())
}

pub(super) fn send_output(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    id: u32,
    state: &OutputState,
    version: u32,
) -> io::Result<()> {
    let refresh_mhz = match state.refresh_mhz {
        0 => DEFAULT_REFRESH_MHZ,
        refresh => refresh,
    };
    let width = (state.physical_size >> 32) as i32;
    let height = state.physical_size as u32 as i32;
    let int_scale = integer_output_scale(state.scale_120);
    connection.send(
        id,
        0,
        Arguments::new()
            .int(state.position.0)
            .int(state.position.1)
            .int(state.mm.0 as i32)
            .int(state.mm.1 as i32)
            .int(0)
            .string("Crystal")
            .string(&state.description)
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
        connection.send(id, 4, Arguments::new().string(&state.name))?;
        connection.send(id, 5, Arguments::new().string(&state.description))?;
    }
    let mut xdg_outputs: Vec<(u32, u32)> = objects
        .iter()
        .filter_map(|(&xdg, object)| match *object {
            Object::XdgOutput { output, version } if output == id => Some((xdg, version)),
            _ => None,
        })
        .collect();
    xdg_outputs.sort_unstable();
    for (xdg, xdg_version) in xdg_outputs {
        send_xdg_output(connection, xdg, xdg_version, state, false)?;
    }
    if version >= 2 {
        connection.send(id, 2, Arguments::new())?;
    }
    Ok(())
}

/// Announces displays that appeared to every registry of the client and
/// withdraws those that went, then describes changed ones again.
pub(super) fn send_pending_heads(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let (generation, extra) = {
        let heads = context.gpu.heads.locked();
        (
            heads.generation,
            heads
                .heads
                .iter()
                .skip(1)
                .map(|head| head.id)
                .collect::<Vec<_>>(),
        )
    };
    if generation == context.last_heads_generation {
        return Ok(());
    }
    context.last_heads_generation = generation;
    context.outputs_dirty = true;
    let mut registries: Vec<u32> = objects
        .iter()
        .filter_map(|(&id, object)| matches!(object, Object::Registry).then_some(id))
        .collect();
    registries.sort_unstable();
    let gone: Vec<u32> = context
        .announced_heads
        .iter()
        .copied()
        .filter(|id| !extra.contains(id))
        .collect();
    let new: Vec<u32> = extra
        .iter()
        .copied()
        .filter(|id| !context.announced_heads.contains(id))
        .collect();
    // Leave unplugged outputs and enter remaining ones before withdrawing
    // their globals, so clients never see a surface still attached to a
    // removed `wl_output`.
    if !gone.is_empty() {
        send_surface_outputs(connection, objects, context)?;
    }
    if !registries.is_empty() {
        for &head in &gone {
            let name = super::GLOBAL_EXTRA_OUTPUT + head;
            *context.removed_globals.entry(name).or_insert(0) += registries.len();
        }
    }
    for &registry in &registries {
        for &head in &gone {
            connection.send(
                registry,
                1,
                Arguments::new().uint(super::GLOBAL_EXTRA_OUTPUT + head),
            )?;
        }
        for &head in &new {
            announce_head(connection, registry, head)?;
        }
    }
    if !new.is_empty() {
        context.outputs_dirty = true;
    }
    context.announced_heads = extra;
    let mut outputs: Vec<(u32, u32, u32)> = objects
        .iter()
        .filter_map(|(&id, object)| match *object {
            Object::Output { version, head } if head != 0 => Some((id, version, head)),
            _ => None,
        })
        .collect();
    outputs.sort_unstable();
    for (id, version, head) in outputs {
        if let Some(state) = OutputState::of_head(context, head) {
            send_output(connection, objects, id, &state, version)?;
        }
    }
    // The primary's name and description may have changed with it.
    let primary = OutputState::primary(context);
    let mut primaries: Vec<(u32, u32)> = objects
        .iter()
        .filter_map(|(&id, object)| match *object {
            Object::Output { version, head: 0 } => Some((id, version)),
            _ => None,
        })
        .collect();
    primaries.sort_unstable();
    for (id, version) in primaries {
        send_output(connection, objects, id, &primary, version)?;
    }
    Ok(())
}

/// `wl_registry.global` for extra display `head`.
pub(super) fn announce_head(
    connection: &mut Connection,
    registry: u32,
    head: u32,
) -> io::Result<()> {
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(super::GLOBAL_EXTRA_OUTPUT + head)
            .string("wl_output")
            .uint(4),
    )
}

/// Sends `wl_surface.enter` and `leave` so every surface with content is
/// on the outputs of the displays it overlaps (all of them while the
/// compositor has not placed it), and, with more than one display, the
/// largest of their scales as the surface's preferred scale.
pub(super) fn send_surface_outputs(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    if context.output_changes.is_empty() && !context.outputs_dirty {
        return Ok(());
    }
    context.outputs_dirty = false;
    let is_surface = |id: u32| matches!(objects.get(&id), Some(Object::Surface { .. }));
    let is_output = |id: u32| matches!(objects.get(&id), Some(Object::Output { .. }));
    for (surface, entered) in std::mem::take(&mut context.output_changes) {
        if entered {
            continue;
        }
        context.surface_scales.remove(&surface);
        context.surface_heads.remove(&surface);
        let Some(sent) = context.surface_outputs.remove(&surface) else {
            continue;
        };
        if is_surface(surface) {
            for output in sent.into_iter().filter(|&output| is_output(output)) {
                connection.send(surface, 1, Arguments::new().object(output))?;
            }
        }
    }
    let heads: Vec<(u32, u32, Rect)> = context
        .gpu
        .heads
        .locked()
        .heads
        .iter()
        .map(|head| (head.id, head.scale_120, head.logical))
        .collect();
    let live_head = |head: u32| {
        if heads.is_empty() {
            head == 0
        } else {
            heads.iter().any(|(id, _, _)| *id == head)
        }
    };
    let mut outputs: Vec<(u32, u32)> = objects
        .iter()
        .filter_map(|(&id, object)| match *object {
            Object::Output { head, .. } if live_head(head) => Some((id, head)),
            _ => None,
        })
        .collect();
    outputs.sort_unstable();
    // Where every shown surface is, when the compositor placed it.
    let mut shown: Vec<(u32, Option<Rect>)> = {
        let surfaces = context.shared.locked();
        context
            .on_output
            .iter()
            .map(|&surface| {
                let rect = surfaces
                    .iter()
                    .find(|s| s.client_id == context.client_id && s.surface_id == surface)
                    .filter(|s| s.width > 0 && s.height > 0)
                    .map(|s| Rect {
                        x: s.x,
                        y: s.y,
                        width: s.width,
                        height: s.height,
                    });
                (surface, rect)
            })
            .collect()
    };
    shown.sort_unstable_by_key(|&(surface, _)| surface);
    let primary_scale = context.output_scale_120.load(Ordering::Acquire);
    for (surface, rect) in shown {
        if !is_surface(surface) {
            continue;
        }
        let on: Vec<(u32, u32)> = match rect {
            Some(rect) if heads.len() > 1 => heads
                .iter()
                .filter(|(_, _, area)| area.intersect(rect).is_some())
                .map(|&(id, scale, _)| (id, scale))
                .collect(),
            _ => Vec::new(),
        };
        // Off every display (a hidden workspace): it stays where it was,
        // unless one of the outputs it was on has since been unplugged.
        if on.is_empty()
            && heads.len() > 1
            && context.surface_outputs.get(&surface).is_some_and(|sent| {
                !sent.is_empty()
                    && sent
                        .iter()
                        .all(|id| outputs.iter().any(|(live, _)| live == id))
            })
        {
            continue;
        }
        let wanted: Vec<u32> = outputs
            .iter()
            .filter(|(_, head)| on.is_empty() || on.iter().any(|(id, _)| id == head))
            .map(|&(output, _)| output)
            .collect();
        let sent = context.surface_outputs.entry(surface).or_default();
        sent.retain(|&output| is_output(output));
        for &output in sent.iter().filter(|output| !wanted.contains(output)) {
            connection.send(surface, 1, Arguments::new().object(output))?;
        }
        for &output in wanted.iter().filter(|output| !sent.contains(output)) {
            connection.send(surface, 0, Arguments::new().object(output))?;
        }
        *sent = wanted;
        // The display most of it is on gives its preferred colour.
        let main = match rect {
            Some(rect) if heads.len() > 1 => heads
                .iter()
                .filter_map(|&(id, _, area)| {
                    let shared = area.intersect(rect)?;
                    Some((u64::from(shared.width) * u64::from(shared.height), id))
                })
                .max_by_key(|&(shared, id)| (shared, std::cmp::Reverse(id)))
                .map_or(0, |(_, id)| id),
            _ => 0,
        };
        let before = if main == 0 {
            context.surface_heads.remove(&surface)
        } else {
            context.surface_heads.insert(surface, main)
        };
        if before.unwrap_or(0) != main {
            color_management::send_preferred_changed(connection, objects, context, surface)?;
        }
        if heads.len() < 2 && !context.surface_scales.contains_key(&surface) {
            continue;
        }
        let scale = on
            .iter()
            .map(|&(_, scale)| scale)
            .max()
            .unwrap_or(primary_scale);
        if context.surface_scales.insert(surface, scale) != Some(scale) {
            send_preferred_scale(connection, objects, surface, scale)?;
        }
    }
    if heads.len() < 2 {
        context.surface_scales.clear();
    }
    Ok(())
}

/// Sends `surface` its preferred scale: `wp_fractional_scale_v1` and,
/// from `wl_surface` version 6, the integer buffer scale.
fn send_preferred_scale(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    surface: u32,
    scale_120: u32,
) -> io::Result<()> {
    let fractional: Vec<u32> = objects
        .iter()
        .filter_map(|(&id, object)| {
            matches!(object, Object::FractionalScale { surface: s } if *s == surface).then_some(id)
        })
        .collect();
    for id in fractional {
        connection.send(id, 0, Arguments::new().uint(scale_120))?;
    }
    if matches!(objects.get(&surface), Some(Object::Surface { version, .. }) if *version >= 6) {
        connection.send(
            surface,
            2,
            Arguments::new().int(integer_output_scale(scale_120)),
        )?;
    }
    Ok(())
}

pub(super) fn send_pending_output(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    send_pending_heads(connection, objects, context)?;
    let color_generation = context.gpu.color.locked().0;
    if color_generation != context.last_color_generation {
        context.last_color_generation = color_generation;
        color_management::send_output_changed(connection, objects, context)?;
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
            Object::Output { version, head: 0 } => Some((*id, *version)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let state = OutputState::primary(context);
    for (id, version) in outputs {
        send_output(connection, objects, id, &state, version)?;
    }
    if scale_changed {
        // Surfaces on other displays get their own scale again.
        context.surface_scales.clear();
        context.outputs_dirty = true;
        let fractional_ids: Vec<u32> = objects
            .iter()
            .filter_map(|(id, object)| {
                matches!(object, Object::FractionalScale { surface } if *surface != super::surface::NO_SURFACE)
                    .then_some(*id)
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
    let keymap = keymap.locked();
    let Some(keymap) = keymap.as_ref() else {
        return Ok(());
    };
    let generation = keymap.generation;
    // Look before touching the descriptor: almost every call has nothing
    // to send.
    let stale = objects.values().any(|object| {
        matches!(object, Object::Keyboard { keymap_sent, .. } if *keymap_sent != generation)
    });
    if !stale {
        return Ok(());
    }
    let (format, size, repeat) = (keymap.format, keymap.size, keymap.repeat);
    let file = &keymap.file;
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
    /// Position and time of the latest motion.
    pointer: Option<(f64, f64, u64)>,
    /// Summed `(dx, dy, unaccelerated dx, dy)` and the latest time.
    relative: Option<([f64; 4], u64)>,
    /// `wl_data_device.motion`.
    pub(super) drag: Option<(f64, f64)>,
}

impl HeldInput {
    /// Keeps `event` back when it is motion.
    fn hold(&mut self, timed: &Timed) -> bool {
        match timed.event {
            RoutedInput::PointerMotion { x, y } => self.pointer = Some((x, y, timed.usec)),
            RoutedInput::RelativePointerMotion {
                dx,
                dy,
                unaccel_dx,
                unaccel_dy,
            } => {
                let (sum, usec) = self.relative.get_or_insert_default();
                for (sum, step) in sum.iter_mut().zip([dx, dy, unaccel_dx, unaccel_dy]) {
                    *sum += step;
                }
                *usec = timed.usec;
            }
            _ => return false,
        }
        true
    }

    /// Motion is kept back to send.
    fn holds_motion(&self) -> bool {
        self.pointer.is_some() || self.relative.is_some()
    }

    /// The motion kept back, one event at a time.
    fn release(&mut self) -> Option<Timed> {
        if let Some(([dx, dy, unaccel_dx, unaccel_dy], usec)) = self.relative.take() {
            return Some(Timed {
                usec,
                event: RoutedInput::RelativePointerMotion {
                    dx,
                    dy,
                    unaccel_dx,
                    unaccel_dy,
                },
            });
        }
        let (x, y, usec) = self.pointer.take()?;
        Some(Timed {
            usec,
            event: RoutedInput::PointerMotion { x, y },
        })
    }

    /// The next event to send from `events`, or `None` when the rest can
    /// wait. `behind`: the client has not read what it was sent before.
    fn next(&mut self, events: &mut VecDeque<Timed>, behind: bool) -> Option<Timed> {
        while behind && self.hold(events.front()?) {
            events.pop_front();
        }
        self.release().or_else(|| events.pop_front())
    }
}

/// The client's `wl_touch` objects, in id order.
fn touches(objects: &HashMap<u32, Object>) -> Vec<u32> {
    let mut touches: Vec<u32> = objects
        .iter()
        .filter_map(|(&id, object)| matches!(object, Object::Touch { .. }).then_some(id))
        .collect();
    touches.sort_unstable();
    touches
}

/// A touchpad gesture, to the client's gesture objects of that kind.
fn send_gesture(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    pointers: &[u32],
    gesture: crystal_sys::input::Gesture,
    surface: u32,
    time: u32,
) -> io::Result<()> {
    use crystal_sys::input::Gesture;
    #[derive(PartialEq)]
    enum Kind {
        Swipe,
        Pinch,
        Hold,
    }
    let kind = match gesture {
        Gesture::SwipeBegin { .. } | Gesture::SwipeUpdate { .. } | Gesture::SwipeEnd { .. } => {
            Kind::Swipe
        }
        Gesture::PinchBegin { .. } | Gesture::PinchUpdate { .. } | Gesture::PinchEnd { .. } => {
            Kind::Pinch
        }
        Gesture::HoldBegin { .. } | Gesture::HoldEnd { .. } => Kind::Hold,
    };
    let mut targets: Vec<u32> = objects
        .iter()
        .filter_map(|(&id, object)| {
            let (pointer, of) = match *object {
                Object::GestureSwipe { pointer } => (pointer, Kind::Swipe),
                Object::GesturePinch { pointer } => (pointer, Kind::Pinch),
                Object::GestureHold { pointer } => (pointer, Kind::Hold),
                _ => return None,
            };
            (of == kind && pointers.contains(&pointer)).then_some(id)
        })
        .collect();
    if targets.is_empty() {
        return Ok(());
    }
    targets.sort_unstable();
    let fixed = |value: f64| to_fixed(value);
    let args = match gesture {
        Gesture::SwipeBegin { fingers }
        | Gesture::PinchBegin { fingers }
        | Gesture::HoldBegin { fingers } => (
            0,
            Arguments::new()
                .uint(next_serial(context))
                .uint(time)
                .object(surface)
                .uint(fingers),
        ),
        Gesture::SwipeUpdate { dx, dy } => {
            (1, Arguments::new().uint(time).int(fixed(dx)).int(fixed(dy)))
        }
        Gesture::PinchUpdate {
            dx,
            dy,
            scale,
            rotation,
        } => (
            1,
            Arguments::new()
                .uint(time)
                .int(fixed(dx))
                .int(fixed(dy))
                .int(fixed(scale))
                .int(fixed(rotation)),
        ),
        Gesture::SwipeEnd { cancelled } | Gesture::PinchEnd { cancelled } => (
            2,
            Arguments::new()
                .uint(next_serial(context))
                .uint(time)
                .int(i32::from(cancelled)),
        ),
        Gesture::HoldEnd { cancelled } => (
            1,
            Arguments::new()
                .uint(next_serial(context))
                .uint(time)
                .int(i32::from(cancelled)),
        ),
    };
    let (opcode, args) = args;
    for id in targets {
        connection.send(id, opcode, args.clone())?;
    }
    Ok(())
}

/// `zwp_input_timestamps_v1.timestamp`, in nanoseconds, before an event
/// with a time on `target`.
/// `wl_pointer.button` or `wl_keyboard.key` (both opcode 3, the same
/// arguments) to each of `targets`, after its input timestamp:
/// `(serial, time, button or key, pressed)`.
fn send_press(
    connection: &mut Connection,
    stamps: &[(u32, u32)],
    targets: &[u32],
    usec: u64,
    (serial, time, code, pressed): (u32, u32, u32, bool),
) -> io::Result<()> {
    for &id in targets {
        stamp(connection, stamps, id, usec)?;
        connection.send(
            id,
            3,
            Arguments::new()
                .uint(serial)
                .uint(time)
                .uint(code)
                .uint(u32::from(pressed)),
        )?;
    }
    Ok(())
}

fn stamp(
    connection: &mut Connection,
    stamps: &[(u32, u32)],
    target: u32,
    usec: u64,
) -> io::Result<()> {
    for &(id, of) in stamps {
        if of == target {
            let seconds = usec / 1_000_000;
            let nanos = (usec % 1_000_000) as u32 * 1000;
            connection.send(
                id,
                0,
                Arguments::new()
                    .uint((seconds >> 32) as u32)
                    .uint(seconds as u32)
                    .uint(nanos),
            )?;
        }
    }
    Ok(())
}

pub(super) fn send_pending_input(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let mut events = context
        .input
        .locked()
        .queues
        .remove(&context.client_id)
        .unwrap_or_default()
        .0;
    // Most calls find nothing: look before listing the client's devices.
    if events.is_empty() && !context.held_input.holds_motion() {
        return Ok(());
    }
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
    // `zwp_input_timestamps_v1` objects and the pointer, keyboard, or
    // touch each stamps; most clients have none.
    let stamps: Vec<(u32, u32)> = if context.timestamp_objects == 0 || events.is_empty() {
        Vec::new()
    } else {
        objects
            .iter()
            .filter_map(|(&id, object)| match *object {
                Object::InputTimestamps { target } => Some((id, target)),
                _ => None,
            })
            .collect()
    };
    while let Some(timed) = context
        .held_input
        .next(&mut events, connection.has_queued_output())
    {
        let time = timed.msec();
        let usec = timed.usec;
        let event = timed.event;
        let mut pointer_event = matches!(
            event,
            RoutedInput::PointerEnter { .. }
                | RoutedInput::PointerLeave { .. }
                | RoutedInput::PointerMotion { .. }
                | RoutedInput::PointerWarp { .. }
                | RoutedInput::PointerButton { .. }
                | RoutedInput::PointerAxis { .. }
                | RoutedInput::PointerAxisStop { .. }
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
                    context.last_pointer_enter_serial = Some(serial);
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
                // yet active) takes effect once the pointer is in its
                // region over its surface and the client has the keyboard.
                super::constraints::activate(connection, objects, context, surface, (x, y))?;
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
                super::constraints::deactivate(connection, objects, context, surface)?;
            }
            RoutedInput::PointerUnconstrain { surface } => {
                pointer_event = false;
                super::constraints::deactivate(connection, objects, context, surface)?;
            }
            RoutedInput::Gesture { gesture, surface } => {
                if objects.contains_key(&surface) {
                    send_gesture(
                        connection, objects, context, &pointers, gesture, surface, time,
                    )?;
                }
            }
            RoutedInput::TouchDown { id, surface, x, y } => {
                if !objects.contains_key(&surface) {
                    continue;
                }
                // The hub holds 16 points at once, so this stays bounded. An
                // id may come back while still listed: a window drag took
                // its point over.
                if !context.touch_ids.contains(&id) {
                    context.touch_ids.push(id);
                }
                let (x, y) = to_buffer_space(context, Some(surface), x, y);
                let serial = next_serial(context);
                context.last_contact_serial = Some((serial, Contact::Touch(id)));
                for touch in touches(objects) {
                    stamp(connection, &stamps, touch, usec)?;
                    connection.send(
                        touch,
                        0,
                        Arguments::new()
                            .uint(serial)
                            .uint(time)
                            .object(surface)
                            .int(id)
                            .int(to_fixed(x))
                            .int(to_fixed(y)),
                    )?;
                }
            }
            RoutedInput::TouchMotion { id, surface, x, y } => {
                if !context.touch_ids.contains(&id) {
                    continue;
                }
                let (x, y) = to_buffer_space(context, Some(surface), x, y);
                for touch in touches(objects) {
                    stamp(connection, &stamps, touch, usec)?;
                    connection.send(
                        touch,
                        2,
                        Arguments::new()
                            .uint(time)
                            .int(id)
                            .int(to_fixed(x))
                            .int(to_fixed(y)),
                    )?;
                }
            }
            RoutedInput::TouchUp { id } => {
                let Some(index) = context.touch_ids.iter().position(|&known| known == id) else {
                    continue;
                };
                context.touch_ids.swap_remove(index);
                let serial = next_serial(context);
                for touch in touches(objects) {
                    stamp(connection, &stamps, touch, usec)?;
                    connection.send(touch, 1, Arguments::new().uint(serial).uint(time).int(id))?;
                }
            }
            RoutedInput::TouchFrame | RoutedInput::TouchCancel => {
                let opcode = if matches!(event, RoutedInput::TouchFrame) {
                    3
                } else {
                    context.touch_ids.clear();
                    4
                };
                for touch in touches(objects) {
                    connection.send(touch, opcode, Arguments::new())?;
                }
            }
            RoutedInput::Tablet(routed) => {
                super::tablet::send(connection, objects, context, routed, time)?;
            }
            RoutedInput::SeatCapabilities => {
                let capabilities = super::dispatch::seat_capabilities(context);
                let mut seats: Vec<u32> = objects
                    .iter()
                    .filter_map(|(&id, object)| matches!(object, Object::Seat { .. }).then_some(id))
                    .collect();
                seats.sort_unstable();
                for seat in seats {
                    connection.send(seat, 0, Arguments::new().uint(capabilities))?;
                }
            }
            RoutedInput::PointerWarp { x, y } => {
                let (x, y) = to_buffer_space(context, context.pointer_surface, x, y);
                for &id in &pointers {
                    if matches!(objects.get(&id), Some(Object::Pointer { version }) if *version >= 11)
                    {
                        connection.send(
                            id,
                            11,
                            Arguments::new().int(to_fixed(x)).int(to_fixed(y)),
                        )?;
                    }
                }
            }
            RoutedInput::PointerMotion { x, y } => {
                let (x, y) = to_buffer_space(context, context.pointer_surface, x, y);
                for &id in &pointers {
                    stamp(connection, &stamps, id, usec)?;
                    connection.send(
                        id,
                        2,
                        Arguments::new()
                            .uint(time)
                            .int(to_fixed(x))
                            .int(to_fixed(y)),
                    )?;
                }
                // A constraint waiting for the pointer to reach its region.
                if let Some(surface) = context.pointer_surface
                    && super::constraints::waiting(objects, surface)
                {
                    super::constraints::activate(connection, objects, context, surface, (x, y))?;
                }
            }
            RoutedInput::PointerButton { button, pressed } => {
                if !pointers.is_empty() {
                    let serial = next_serial(context);
                    if pressed {
                        context.last_pointer_button_serial = Some(serial);
                    }
                    let press = (serial, time, button, pressed);
                    send_press(connection, &stamps, &pointers, usec, press)?;
                }
            }
            RoutedInput::PointerAxis {
                axis,
                value,
                source,
                v120,
                inverted,
            } => {
                for &id in &pointers {
                    let version = match objects.get(&id) {
                        Some(Object::Pointer { version }) => *version,
                        _ => 1,
                    };
                    if version >= 5 {
                        connection.send(id, 6, Arguments::new().uint(source.wayland()))?;
                    }
                    // Only wheels click; finger and continuous scrolling
                    // have no discrete steps.
                    if version >= 8 && v120 != 0 {
                        connection.send(id, 9, Arguments::new().uint(axis).int(v120))?;
                    } else if (5..8).contains(&version) && v120 != 0 {
                        // axis_discrete: whole clicks.
                        let clicks = v120 / 120;
                        if clicks != 0 {
                            connection.send(id, 8, Arguments::new().uint(axis).int(clicks))?;
                        }
                    }
                    if version >= 9 {
                        connection.send(
                            id,
                            10,
                            Arguments::new().uint(axis).uint(u32::from(inverted)),
                        )?;
                    }
                    stamp(connection, &stamps, id, usec)?;
                    connection.send(
                        id,
                        4,
                        Arguments::new().uint(time).uint(axis).int(to_fixed(value)),
                    )?;
                }
            }
            RoutedInput::PointerAxisStop { axis } => {
                for &id in &pointers {
                    if matches!(objects.get(&id), Some(Object::Pointer { version }) if *version >= 5)
                    {
                        stamp(connection, &stamps, id, usec)?;
                        connection.send(id, 7, Arguments::new().uint(time).uint(axis))?;
                    }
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
                            .uint((timed.usec >> 32) as u32)
                            .uint(timed.usec as u32)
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
                    let keys = held_keyboard_keys(&context.input.locked());
                    for &id in &keyboards {
                        connection.send(
                            id,
                            1,
                            Arguments::new().uint(serial).object(surface).array(&keys),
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
                    if pressed {
                        context.last_key_serial = Some(serial);
                    }
                    let press = (serial, time, key, pressed);
                    send_press(connection, &stamps, &keyboards, usec, press)?;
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
            RoutedInput::PopupDone { popup } => {
                if matches!(objects.get(&popup), Some(Object::XdgPopup { .. })) {
                    connection.send(popup, 1, Arguments::new())?;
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
                    let mut states = vec![STATE_ACTIVATED];
                    if maximized {
                        states.push(STATE_MAXIMIZED);
                    }
                    if fullscreen {
                        states.push(STATE_FULLSCREEN);
                    }
                    if resizing {
                        states.push(STATE_RESIZING);
                    }
                    if tiled {
                        states.extend(STATES_TILED);
                    }
                    send_toplevel_configure(
                        connection,
                        objects,
                        context,
                        (top, surface),
                        (size.0 as i32, size.1 as i32),
                        states,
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
            RoutedInput::Outputs => context.outputs_dirty = true,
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

/// The keys down as the keyboard enters a surface, for `wl_keyboard.enter`:
/// keyboard keys only (not mouse or other buttons), and not those whose
/// press went to the lock screen, whose release nobody hears.
fn held_keyboard_keys(hub: &super::InputHub) -> Vec<u8> {
    /// `BTN_MISC` up to `KEY_OK`: buttons, which share the code space.
    const BUTTONS: std::ops::Range<u32> = 0x100..0x160;
    let mut keys: Vec<u32> = hub
        .held_keys
        .iter()
        .copied()
        .filter(|key| !BUTTONS.contains(key) && !hub.stale_keys.contains(key))
        .collect();
    keys.sort_unstable();
    keys.iter().flat_map(|key| key.to_ne_bytes()).collect()
}
