//! Surface and buffer commits, window configure, popup positioning, and subsurfaces.

use super::buffer::{MAX_DAMAGE_EXTENT, SparePixels};
use super::dispatch::{apply_toplevel_icon, transient_of, xdg_toplevel_of};
use super::packed::MIN_PIXELS;
use super::{
    ClientContext, HeldPixels, InputHub, MAX_BUFFER_BYTES, Object, PatchedPixels, PositionerState,
    RoutedInput, SurfaceKind, SurfaceList, SurfaceRole, SurfaceSnapshot, SyncobjRelease,
    anchor_subsurface, content_rect, discard_feedback, error, follow_anchors, input_method,
    next_serial, object_error, protocol_error, protocol_error_code, publish_cursor, queue_input,
    read_buffer_rows, read_transformed_shm, read_trimmed, read_viewport_shm, read_whole,
    set_keyboard_focus, settle_resize, shown_input_region, union_damage, unmap_surface,
};
use crate::desktop::{BufferTransform, ClientBuffer, DamageHistory};
use crate::sync::Locked;
use crate::wm::{self, LayoutMode, WindowManager};
use crystal_renderer::{DecorationLayout, GlassRegion, Rect, Theme, WindowState};
use crystal_wayland::{Arguments, Connection};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

/// A window's frame for its content rectangle: client-decorated windows
/// have no Crystal title bar or border, so the two are the same.
pub(super) fn frame_of(
    content: Rect,
    maximized: bool,
    fullscreen: bool,
    client_decorated: bool,
) -> Rect {
    if client_decorated {
        content
    } else {
        DecorationLayout::frame_for_content(
            content,
            WindowState {
                maximized,
                fullscreen,
                ..WindowState::FLOATING
            },
        )
    }
}

/// The `wl_surface` behind an xdg role object (toplevel or popup).
pub(super) fn xdg_role_surface(objects: &HashMap<u32, Object>, xdg_surface: u32) -> Option<u32> {
    match objects.get(&xdg_surface) {
        Some(Object::XdgSurface { surface, .. }) => Some(*surface),
        _ => None,
    }
}

/// Called after `surface` stops showing its dma-buf (a new buffer, a null
/// attach, or destruction): the buffer goes back to the client once the
/// compositor no longer reads it, signaling its explicit-sync release timeline
/// point if one was attached.
/// `wl_surface.get_release` callbacks whose buffer is free: `done` (with
/// 0), and the objects are gone.
pub(super) fn fire_release_callbacks(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    callbacks: Vec<u32>,
) -> io::Result<()> {
    for callback in callbacks {
        if objects.remove(&callback).is_some() {
            connection.send(callback, 0, Arguments::new().uint(0))?;
            connection.send(1, 1, Arguments::new().uint(callback))?;
            connection.unregister_interface(callback);
        }
    }
    Ok(())
}

/// Sends the `wl_buffer.release` held back for a copied SHM or
/// single-pixel buffer, if its buffer still exists.
pub(super) fn send_held_release(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    context: &mut ClientContext,
) -> io::Result<()> {
    if let Some(buffer) = context.held_release.take()
        && matches!(
            objects.get(&buffer),
            Some(Object::Buffer(_) | Object::SinglePixelBuffer { .. })
        )
    {
        connection.send(buffer, 0, Arguments::new())?;
    }
    Ok(())
}

pub(super) fn retire_dmabuf(
    context: &mut ClientContext,
    surface: u32,
    next: Option<(u32, Option<SyncobjRelease>)>,
) {
    // The release callbacks of the commit shown so far fire once the GPU
    // is done with its buffer.
    let retired_callbacks = context.shown_release_callbacks.remove(&surface);
    let next_id = next.as_ref().map(|(id, _)| *id);
    let previous = match next {
        Some(entry) => context.current_dmabufs.insert(surface, entry),
        None => context.current_dmabufs.remove(&surface),
    };
    if let Some(buffer) = next_id {
        // Showing a buffer again cancels its pending implicit wl_buffer.release
        // (explicit-sync release timeline points must still be signaled).
        context
            .pending_releases
            .retain(|(id, _, syncobj)| syncobj.is_some() || *id != buffer);
    }
    if let Some((prev_id, prev_release)) = previous
        && (Some(prev_id) != next_id || prev_release.is_some())
    {
        let generation = context.gpu.replaced.fetch_add(1, Ordering::AcqRel) + 1;
        let release_buf = if Some(prev_id) == next_id { 0 } else { prev_id };
        context
            .pending_releases
            .push((release_buf, generation, prev_release));
    }
    if let Some(callbacks) = retired_callbacks {
        let generation = context.gpu.replaced.load(Ordering::Acquire);
        context.release_callback_queue.push((generation, callbacks));
    }
}

pub(super) const STATE_MAXIMIZED: u32 = 1;
pub(super) const STATE_FULLSCREEN: u32 = 2;
pub(super) const STATE_RESIZING: u32 = 3;
pub(super) const STATE_ACTIVATED: u32 = 4;
/// `tiled_left`, `tiled_right`, `tiled_top`, `tiled_bottom` (version 2).
pub(super) const STATES_TILED: [u32; 4] = [5, 6, 7, 8];
/// `suspended` (version 6): not visible, so frames are wasted.
const STATE_SUSPENDED: u32 = 9;
/// `constrained_left` … `constrained_bottom` (version 7).
const STATES_CONSTRAINED: [u32; 4] = [10, 11, 12, 13];

/// Sends `xdg_toplevel.configure` (after `configure_bounds`) for
/// `toplevel` on `surface`: the size respects the client's size limits
/// unless the window fills an area, and states the client's version does
/// not know are left out. The caller follows with `xdg_surface.configure`.
pub(super) fn send_toplevel_configure(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    context: &ClientContext,
    (toplevel, surface): (u32, u32),
    size: (i32, i32),
    mut states: Vec<u32>,
) -> io::Result<()> {
    let Some(Object::XdgToplevel {
        version,
        min_size,
        max_size,
        ..
    }) = objects.get(&toplevel)
    else {
        return Ok(());
    };
    let version = *version;
    let fills = states
        .iter()
        .any(|state| matches!(*state, STATE_MAXIMIZED | STATE_FULLSCREEN));
    let tiled = states.contains(&STATES_TILED[0]);
    let limit = |value: i32, min: u32, max: u32| {
        if value <= 0 || fills {
            return value;
        }
        let value = if max > 0 {
            value.min(max as i32)
        } else {
            value
        };
        value.max(min as i32)
    };
    let size = (
        limit(size.0, min_size.0, max_size.0),
        limit(size.1, min_size.1, max_size.1),
    );
    let (suspended, area) = {
        let input = context.input.locked();
        let id = (context.client_id, surface);
        let suspended = input.session_locked
            || input
                .wm
                .window(id)
                .is_some_and(|w| w.minimized || !input.wm.shows_window(id, w.workspace));
        let output = unpack_size(context.output_size.load(Ordering::Acquire));
        (
            suspended,
            input
                .wm
                .window_area(id, output, (input.reserved_top, input.reserved_bottom)),
        )
    };
    if suspended {
        states.push(STATE_SUSPENDED);
    }
    if tiled || fills {
        states.extend(STATES_CONSTRAINED);
    }
    states.retain(|&state| match state {
        5..=8 => version >= 2,
        STATE_SUSPENDED => version >= 6,
        10..=13 => version >= 7,
        _ => true,
    });
    if version >= 4 {
        // The largest a floating window should ask for: the work area.
        let title_bar = if context.server_decorated.contains(&toplevel) {
            Theme::TITLEBAR_HEIGHT
        } else {
            0
        };
        connection.send(
            toplevel,
            2,
            Arguments::new()
                .int(area.width as i32)
                .int(area.height.saturating_sub(title_bar) as i32),
        )?;
    }
    let bytes: Vec<u8> = states
        .iter()
        .flat_map(|state| state.to_ne_bytes())
        .collect();
    connection.send(
        toplevel,
        0,
        Arguments::new().int(size.0).int(size.1).array(&bytes),
    )
}

pub(super) fn configure_window(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    toplevel: u32,
    xdg_surface: u32,
    maximized: bool,
    fullscreen: bool,
    context: &mut ClientContext,
) -> io::Result<()> {
    let surface = match objects.get(&xdg_surface) {
        Some(Object::XdgSurface { surface, .. }) => *surface,
        _ => return Err(protocol_error("toplevel lost its xdg_surface")),
    };
    let packed = context.output_size.load(Ordering::Acquire);
    let width = (packed >> 32) as i32;
    let height = packed as u32 as i32;
    let key = (context.client_id, surface);
    // In tiling mode a tiled window keeps its tile: maximizing is
    // remembered for floating mode, and the configure keeps the tile size.
    let fixed = matches!(
        objects.get(&toplevel),
        Some(Object::XdgToplevel { min_size, max_size, .. })
            if min_size.0 > 0 && min_size.1 > 0 && min_size == max_size
    );
    let transient = transient_of(objects, context.client_id, toplevel)
        .0
        .is_some();
    let (is_phone, area, full, tile) = {
        let input = context.input.locked();
        let output = (width as u32, height as u32);
        let reserved = (input.reserved_top, input.reserved_bottom);
        let tiling = input.wm.layout_mode() == LayoutMode::Tiling && !input.wm.is_phone();
        let tile = match input.wm.window(key) {
            Some(w) if tiling && !w.floating && !fullscreen => input
                .wm
                .target_content_rect(key)
                .map(|rect| (rect.width as i32, rect.height as i32)),
            None if tiling && !transient && !fixed && !fullscreen => {
                let (w, h) = configured_size_for_new_window(
                    &input.wm,
                    output,
                    reserved,
                    !context.server_decorated.contains(&toplevel),
                );
                Some((w as i32, h as i32))
            }
            _ => None,
        };
        // The display the window is on; a new window opens on the
        // focused one.
        let head = input.wm.window_head(key);
        (
            input.wm.is_phone(),
            input.wm.head_area(head, output, reserved),
            input.wm.head_rect(head, output),
            tile,
        )
    };
    let effective_maximized = maximized && !is_phone && tile.is_none();
    // Client-decorated windows draw their own title bar.
    let title_bar = if context.server_decorated.contains(&toplevel) {
        Theme::TITLEBAR_HEIGHT
    } else {
        0
    };
    let mut states = Vec::new();
    if effective_maximized {
        states.push(STATE_MAXIMIZED);
    }
    if fullscreen {
        states.push(STATE_FULLSCREEN);
    }
    states.push(STATE_ACTIVATED);
    let phone = wm::phone_area((width as u32, height as u32));
    if tile.is_some() {
        states.extend(STATES_TILED);
    }
    let (configured_width, configured_height) = if fullscreen && !is_phone {
        (full.width as i32, full.height as i32)
    } else if fullscreen {
        (width, height)
    } else if let Some(tile) = tile {
        tile
    } else if is_phone {
        (phone.width as i32, phone.height as i32)
    } else if effective_maximized {
        (
            area.width as i32,
            area.height.saturating_sub(title_bar) as i32,
        )
    } else {
        (0, 0)
    };
    send_toplevel_configure(
        connection,
        objects,
        context,
        (toplevel, surface),
        (configured_width, configured_height),
        states,
    )?;
    let serial = next_serial(context);
    let Some(Object::XdgSurface {
        configure_serial, ..
    }) = objects.get_mut(&xdg_surface)
    else {
        return Err(protocol_error("toplevel lost configure target"));
    };
    *configure_serial = Some(serial);
    connection.send(xdg_surface, 0, Arguments::new().uint(serial))?;
    let mut surfaces = context.shared.locked();
    let mut input = context.input.locked();
    if let Some(w) = input.wm.window_mut(key) {
        if !is_phone {
            // A tiled window remembers the request for floating mode.
            w.maximized = maximized;
        }
        w.fullscreen = fullscreen;
        let ws = w.workspace;
        let reserved = (input.reserved_top, input.reserved_bottom);
        input.wm.relayout_workspace(
            ws,
            (width as u32, height as u32),
            reserved,
            Instant::now(),
            false,
        );
    }
    if let Some(window) = surfaces
        .iter_mut()
        .find(|window| window.client_id == context.client_id && window.surface_id == surface)
    {
        if !is_phone {
            window.maximized = effective_maximized;
        }
        window.fullscreen = fullscreen;
        if is_phone {
            (window.x, window.y) = if fullscreen {
                (0, 0)
            } else {
                (phone.x, phone.y)
            };
        } else if effective_maximized || fullscreen {
            input
                .restore_positions
                .entry(key)
                .or_insert((window.x, window.y));
            (window.x, window.y) = if fullscreen {
                (0, 0)
            } else {
                (area.x, area.y + title_bar as i32)
            };
        } else if let Some((x, y)) = input.restore_positions.remove(&key) {
            window.x = x;
            window.y = y;
        }
    }
    follow_anchors(&mut surfaces);
    Ok(())
}

pub(super) fn unpack_size(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, packed as u32)
}

/// Content size a new toplevel is first configured with: a comfortable
/// share of the work area, capped so large screens do not get huge windows.
/// There is no top bar; the taskbar's 64px reserve is assumed even before
/// the shell has announced it.
pub fn initial_window_size(output: (u32, u32), reserved: (u32, u32)) -> (u32, u32) {
    let reserved = (reserved.0, reserved.1.max(Theme::TASKBAR_RESERVE));
    let area = wm::work_area(output, reserved);
    let width = (area.width * 62 / 100).clamp(1, 1100).min(area.width);
    let height = (area.height * 74 / 100)
        .saturating_sub(Theme::TITLEBAR_HEIGHT)
        .clamp(1, 760);
    (width, height)
}

pub(super) fn configured_size_for_new_window(
    wm: &WindowManager,
    output: (u32, u32),
    reserved: (u32, u32),
    client_decorated: bool,
) -> (u32, u32) {
    if wm.is_phone() {
        let area = wm::phone_area(output);
        return (area.width, area.height);
    }
    let float_size = initial_window_size(output, reserved);
    match wm.layout_mode() {
        LayoutMode::Floating => float_size,
        LayoutMode::Tiling => {
            let frame = wm.next_window_frame(output, reserved, float_size);
            if client_decorated {
                return (frame.width, frame.height);
            }
            let content = DecorationLayout::content_for_frame(frame, WindowState::FLOATING);
            (content.width, content.height)
        }
    }
}

/// Where a dialog of `size` opens: centred over its parent's content
/// `parent`, kept inside `area` with its title bar showing.
pub(super) fn centred_over(
    parent: Rect,
    size: (u32, u32),
    area: Rect,
    client_decorated: bool,
) -> (i32, i32) {
    let titlebar = if client_decorated {
        0
    } else {
        Theme::TITLEBAR_HEIGHT as i32
    };
    let x = parent.x + (parent.width as i32 - size.0 as i32) / 2;
    let y = parent.y + (parent.height as i32 - size.1 as i32) / 2;
    let max_x = area.x + area.width as i32 - size.0 as i32;
    let max_y = area.y + area.height as i32 - size.1 as i32;
    (
        x.min(max_x).max(area.x),
        y.min(max_y).max(area.y + titlebar),
    )
}

/// Centres a new window's frame in `area`, cascading later windows.
pub(super) fn centered_position(area: Rect, size: (u32, u32), index: i32) -> (i32, i32) {
    let cascade = (index.rem_euclid(6)) * 28;
    let frame_height = size.1 + Theme::TITLEBAR_HEIGHT;
    let x = area.x + (area.width as i32 - size.0 as i32) / 2 + cascade;
    let y = area.y + (area.height as i32 - frame_height as i32) / 2 + cascade;
    (x.max(area.x), y.max(area.y) + Theme::TITLEBAR_HEIGHT as i32)
}

/// The output in `parent`'s coordinates (from its window geometry): the
/// area a popup of it must stay in. `None` when the parent is not placed.
pub(super) fn popup_bounds(
    objects: &HashMap<u32, Object>,
    context: &ClientContext,
    parent: Option<u32>,
) -> Option<Rect> {
    let surface = xdg_role_surface(objects, parent?)?;
    let (x, y) = context
        .shared
        .locked()
        .iter()
        .find(|candidate| {
            candidate.client_id == context.client_id && candidate.surface_id == surface
        })
        .map(|parent| (parent.x, parent.y))?;
    let (width, height) = unpack_size(context.output_size.load(Ordering::Acquire));
    Some(Rect {
        x: -x,
        y: -y,
        width,
        height,
    })
}

/// An `xdg_positioner` anchor or gravity as edges on each axis: `-1` left
/// or top, `0` centre, `1` right or bottom.
pub(super) fn positioner_edges(value: u32) -> (i32, i32) {
    match value {
        1 => (0, -1),
        2 => (0, 1),
        3 => (-1, 0),
        4 => (1, 0),
        5 => (-1, -1),
        6 => (-1, 1),
        7 => (1, -1),
        8 => (1, 1),
        _ => (0, 0),
    }
}

/// One axis of a popup: where it starts and how long it is.
pub(super) struct PopupAxis {
    /// The anchor rectangle's start and length.
    rect: (i32, i32),
    anchor: i32,
    gravity: i32,
    size: i32,
    offset: i32,
    /// The allowed `[start, end)`, when known.
    bounds: Option<(i32, i32)>,
    flip: bool,
    slide: bool,
    resize: bool,
}

impl PopupAxis {
    fn place(&self, anchor: i32, gravity: i32, offset: i32) -> i32 {
        let (start, length) = self.rect;
        let point = match anchor {
            -1 => start,
            0 => start.saturating_add(length / 2),
            _ => start.saturating_add(length),
        };
        match gravity {
            -1 => point.saturating_sub(self.size),
            0 => point.saturating_sub(self.size / 2),
            _ => point,
        }
        .saturating_add(offset)
    }

    /// Applies the positioner's constraint adjustments, in the protocol's
    /// order: flip, then slide, then resize.
    fn solve(&self) -> (i32, i32) {
        let mut position = self.place(self.anchor, self.gravity, self.offset);
        let mut size = self.size;
        let Some((low, high)) = self.bounds else {
            return (position, size);
        };
        let fits =
            |position: i32, size: i32| position >= low && position.saturating_add(size) <= high;
        if fits(position, size) {
            return (position, size);
        }
        if self.flip {
            let flipped = self.place(-self.anchor, -self.gravity, -self.offset);
            if fits(flipped, size) {
                return (flipped, size);
            }
        }
        if self.slide {
            if position.saturating_add(size) > high {
                position = high.saturating_sub(size);
            }
            // When it cannot fit, the start stays visible.
            position = position.max(low);
        }
        if self.resize {
            let start = position.max(low);
            let end = position.saturating_add(size).min(high);
            if end > start {
                (position, size) = (start, end - start);
            }
        }
        (position, size)
    }
}

/// Popup `(x, y, width, height)` from its positioner, kept inside `bounds`
/// (the output, in the same coordinates) as far as the client's
/// constraint adjustments allow. Every value is the client's, so the sums
/// saturate instead of overflowing.
pub(super) fn popup_geometry(
    positioner: &PositionerState,
    bounds: Option<Rect>,
) -> (i32, i32, i32, i32) {
    let (width, height) = positioner.size.unwrap_or((1, 1));
    let (rect_x, rect_y, rect_width, rect_height) = positioner.anchor_rect.unwrap_or((0, 0, 1, 1));
    let anchor = positioner_edges(positioner.anchor);
    let gravity = positioner_edges(positioner.gravity);
    let adjust = positioner.constraint_adjustment;
    let span = |start: i32, length: u32| (start, start.saturating_add(length as i32));
    let (x, width) = PopupAxis {
        rect: (rect_x, rect_width),
        anchor: anchor.0,
        gravity: gravity.0,
        size: width,
        offset: positioner.offset.0,
        bounds: bounds.map(|b| span(b.x, b.width)),
        flip: adjust & 4 != 0,
        slide: adjust & 1 != 0,
        resize: adjust & 16 != 0,
    }
    .solve();
    let (y, height) = PopupAxis {
        rect: (rect_y, rect_height),
        anchor: anchor.1,
        gravity: gravity.1,
        size: height,
        offset: positioner.offset.1,
        bounds: bounds.map(|b| span(b.y, b.height)),
        flip: adjust & 8 != 0,
        slide: adjust & 2 != 0,
        resize: adjust & 32 != 0,
    }
    .solve();
    (x, y, width, height)
}

/// `wl_surface.commit`: applies the pending state of `surface_id`.
pub(super) fn commit_surface(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    surface_id: u32,
    context: &mut ClientContext,
) -> io::Result<()> {
    // A new frame: the app may report one more tree change.
    context.a11y.changed.remove(&surface_id);
    let Some(Object::Surface {
        attached,
        role,
        frame_callbacks,
        glass_regions,
        glass_dirty,
        buffer_scale,
        pending_buffer_scale,
        damage,
        surface_damage,
        ..
    }) = objects.get_mut(&surface_id)
    else {
        return Err(protocol_error("commit of an unknown surface"));
    };
    *buffer_scale = (*pending_buffer_scale).max(1);
    let committed_buffer_scale = *buffer_scale;
    let buffer_change = attached.take();
    let mut committed_damage = damage.take();
    let committed_surface_damage = surface_damage.take();
    let surface_role = *role;
    let callbacks = std::mem::take(frame_callbacks);
    let regions: Arc<[GlassRegion]> = Arc::from(glass_regions.as_slice());
    let dirty_glass = std::mem::take(glass_dirty);
    if let Some(SurfaceRole::Xdg(xdg)) = surface_role
        && !matches!(objects.get(&xdg), Some(Object::XdgSurface { .. }))
    {
        return Err(protocol_error("invalid surface role"));
    }
    let mut syncobj_acquire = None;
    let mut syncobj_release = None;
    let syncobj = context
        .surface_index
        .syncobjs
        .get(&surface_id)
        .copied()
        .unwrap_or(0);
    if let Some(Object::SyncobjSurface {
        acquire, release, ..
    }) = objects.get_mut(&syncobj)
    {
        syncobj_acquire = acquire.take();
        syncobj_release = release.take();
    }
    let explicit_sync = match (syncobj_acquire, syncobj_release) {
        (None, None) => None,
        (Some(_), None) => {
            return Err(object_error(
                syncobj,
                error::SYNCOBJ_NO_RELEASE_POINT,
                "syncobj acquire point without release point",
            ));
        }
        (None, Some(_)) => {
            return Err(object_error(
                syncobj,
                error::SYNCOBJ_NO_ACQUIRE_POINT,
                "syncobj release point without acquire point",
            ));
        }
        (Some((acq_id, acq_tl, acq_pt)), Some((rel_id, rel_tl, rel_pt))) => {
            if acq_id == rel_id && acq_pt == rel_pt {
                return Err(object_error(
                    syncobj,
                    error::SYNCOBJ_CONFLICTING_POINTS,
                    "syncobj acquire and release points conflict",
                ));
            }
            match buffer_change {
                Some(Some(buf_id)) => match objects.get(&buf_id) {
                    Some(Object::DmabufBuffer(dmabuf)) => {
                        let fence = acq_tl.export_sync_file(acq_pt).ok().flatten();
                        dmabuf.set_acquire_fence(fence);
                        Some((rel_tl, rel_pt))
                    }
                    _ => {
                        return Err(object_error(
                            syncobj,
                            error::SYNCOBJ_UNSUPPORTED_BUFFER,
                            "syncobj requires a dma-buf buffer",
                        ));
                    }
                },
                _ => {
                    return Err(object_error(
                        syncobj,
                        error::SYNCOBJ_NO_BUFFER,
                        "syncobj points committed without a buffer",
                    ));
                }
            }
        }
    };
    if let Some(color) = context.pending_surface_colors.remove(&surface_id) {
        match color {
            Some(color) => context.surface_colors.insert(surface_id, color),
            None => context.surface_colors.remove(&surface_id),
        };
        if let Some(snapshot) = context.shared.locked().iter_mut().find(|snapshot| {
            snapshot.client_id == context.client_id && snapshot.surface_id == surface_id
        }) {
            snapshot.color = color;
        }
    }
    if let Some(alpha) = context.pending_alpha.remove(&surface_id) {
        if alpha == u32::MAX {
            context.surface_alpha.remove(&surface_id);
        } else {
            context.surface_alpha.insert(surface_id, alpha);
        }
        if let Some(snapshot) = context.shared.locked().iter_mut().find(|snapshot| {
            snapshot.client_id == context.client_id && snapshot.surface_id == surface_id
        }) {
            snapshot.alpha_multiplier = alpha;
        }
    }
    if let Some(hints) = context.hints.commit(surface_id)
        && let Some(snapshot) = context.shared.locked().iter_mut().find(|snapshot| {
            snapshot.client_id == context.client_id && snapshot.surface_id == surface_id
        })
    {
        snapshot.hints = hints;
    }
    if let Some(region) = context.pending_input_regions.remove(&surface_id) {
        match region {
            Some(region) => context.input_regions.insert(surface_id, region),
            None => context.input_regions.remove(&surface_id),
        };
        let shown = shown_input_region(context, surface_id);
        if let Some(snapshot) = context.shared.locked().iter_mut().find(|snapshot| {
            snapshot.client_id == context.client_id && snapshot.surface_id == surface_id
        }) {
            snapshot.input_region = shown;
        }
    }
    if let Some(region) = context.surface_index.pending_opaque.remove(&surface_id) {
        match region {
            Some(region) => context.surface_index.opaque.insert(surface_id, region),
            None => context.surface_index.opaque.remove(&surface_id),
        };
    }
    super::constraints::commit(objects, context, surface_id);
    if let Some(transform) = context.pending_transforms.remove(&surface_id) {
        let previous = if transform == 0 {
            context.buffer_transforms.remove(&surface_id)
        } else {
            context.buffer_transforms.insert(surface_id, transform)
        };
        // Turned another way, every pixel moves.
        if previous.unwrap_or(0) != transform {
            committed_damage = Some(Rect {
                x: 0,
                y: 0,
                width: MAX_DAMAGE_EXTENT as u32,
                height: MAX_DAMAGE_EXTENT as u32,
            });
        }
    }
    if let Some(requested) = context.feedback_requests.remove(&surface_id) {
        // The frame that can show this update: read before anything goes
        // out, so a frame drawn meanwhile cannot claim it.
        let target = context.presentation.load(Ordering::Acquire) + 1;
        // Updates not yet shown are superseded by this one.
        let mut superseded = Vec::new();
        context.feedback_queue.retain(|&(feedback, surface, _)| {
            if surface == surface_id {
                superseded.push(feedback);
            }
            surface != surface_id
        });
        for feedback in superseded {
            discard_feedback(connection, objects, feedback)?;
        }
        context.feedback_queue.extend(
            requested
                .into_iter()
                .map(|feedback| (feedback, surface_id, target)),
        );
    }
    if let Some(SurfaceRole::Xdg(xdg)) = surface_role
        && let Some(toplevel) = xdg_toplevel_of(objects, xdg)
        && let Some(Object::XdgToplevel { icon, .. }) = objects.get_mut(&toplevel)
        && let Some(icon) = icon.take()
    {
        apply_toplevel_icon(context, surface_id, icon);
    }
    if let Some(SurfaceRole::Xdg(xdg)) = surface_role
        && let Some((toplevel, _)) = context.initial_configures.get(&xdg).copied()
        && let Some(&Object::XdgToplevel {
            maximized,
            fullscreen,
            ..
        }) = objects.get(&toplevel)
        && (maximized || fullscreen)
    {
        context.initial_configures.remove(&xdg);
        configure_window(
            connection, objects, toplevel, xdg, maximized, fullscreen, context,
        )?;
    }
    if let Some(SurfaceRole::Xdg(xdg)) = surface_role
        && let Some((toplevel, serial)) = context.initial_configures.remove(&xdg)
    {
        let transient = transient_of(objects, context.client_id, toplevel)
            .0
            .is_some();
        let (width, height, tiled) = {
            let input = context.input.locked();
            if transient && !input.wm.is_phone() {
                // Dialogs float at the size they choose.
                (0, 0, false)
            } else {
                let (w, h) = configured_size_for_new_window(
                    &input.wm,
                    unpack_size(context.output_size.load(Ordering::Acquire)),
                    (input.reserved_top, input.reserved_bottom),
                    !context.server_decorated.contains(&toplevel),
                );
                let tiled = !input.wm.is_phone() && input.wm.layout_mode() == LayoutMode::Tiling;
                (w, h, tiled)
            }
        };
        let states = if tiled {
            STATES_TILED.to_vec()
        } else {
            Vec::new()
        };
        send_toplevel_configure(
            connection,
            objects,
            context,
            (toplevel, surface_id),
            (width as i32, height as i32),
            states,
        )?;
        connection.send(xdg, 0, Arguments::new().uint(serial))?;
    }
    let release_callbacks = context
        .pending_release_callbacks
        .remove(&surface_id)
        .unwrap_or_default();
    if !release_callbacks.is_empty() && !matches!(buffer_change, Some(Some(_))) {
        return Err(protocol_error_code(
            error::SURFACE_NO_BUFFER,
            "no_buffer: wl_surface.get_release without a buffer",
        ));
    }
    let offset = context.pending_offsets.remove(&surface_id);
    if surface_role == Some(SurfaceRole::Cursor) {
        commit_cursor(
            connection,
            objects,
            surface_id,
            buffer_change,
            committed_buffer_scale,
            offset.unwrap_or_default(),
            context,
        )?;
    } else if let (Some(SurfaceRole::DragIcon), Some(offset)) = (surface_role, offset) {
        let mut clipboard = context.clipboard.locked();
        if let Some(drag) = clipboard.drag.as_mut()
            && drag.origin_client == context.client_id
            && drag.icon_surface == Some(surface_id)
        {
            drag.icon_offset.0 = drag.icon_offset.0.saturating_add(offset.0);
            drag.icon_offset.1 = drag.icon_offset.1.saturating_add(offset.1);
        }
    }
    match buffer_change {
        // Pointer images are copied above; the buffer is handed back.
        Some(_) if surface_role == Some(SurfaceRole::Cursor) => {}
        Some(Some(buffer_id)) => commit_buffer(
            objects,
            buffer_id,
            surface_id,
            committed_buffer_scale,
            committed_damage,
            committed_surface_damage,
            connection,
            surface_role,
            regions,
            explicit_sync,
            context,
        )?,
        Some(None) => {
            // An unmapped popup no longer holds its grab.
            if let Some(SurfaceRole::Xdg(xdg)) = surface_role
                && let Some(&Object::XdgSurface {
                    popup: Some(popup), ..
                }) = objects.get(&xdg)
            {
                super::dispatch::release_popup_grab(context, popup);
            }
            unmap_surface(context, surface_id);
        }
        None => {
            if dirty_glass
                && let Some(snapshot) = context.shared.locked().iter_mut().find(|surface| {
                    surface.client_id == context.client_id && surface.surface_id == surface_id
                })
            {
                snapshot.glass_regions = regions;
            }
        }
    }
    if let Some(Some(buffer)) = buffer_change
        && !release_callbacks.is_empty()
    {
        if matches!(objects.get(&buffer), Some(Object::DmabufBuffer(_))) {
            // Read until a later commit replaces it.
            context
                .shown_release_callbacks
                .insert(surface_id, release_callbacks);
        } else {
            // SHM and single-pixel contents were copied: free already.
            fire_release_callbacks(connection, objects, release_callbacks)?;
        }
    }
    if matches!(buffer_change, Some(Some(_))) && context.on_output.insert(surface_id) {
        context.output_changes.push((surface_id, true));
        // A grabbing popup takes the keyboard once it is shown.
        let mut hub = context.input.locked();
        if hub
            .popup_grabs
            .last()
            .is_some_and(|&(c, _, s)| c == context.client_id && s == surface_id)
        {
            set_keyboard_focus(&mut hub, Some((context.client_id, surface_id)));
        }
    }
    if surface_role == Some(SurfaceRole::InputPopup) {
        // A new size can move the popup (flip above the cursor); its own
        // connection sends the new rectangle after this request.
        let output = unpack_size(context.output_size.load(Ordering::Acquire));
        let mut surfaces = context.shared.locked();
        let mut hub = context.input.locked();
        let phone = hub.wm.is_phone();
        input_method::place_popups(&mut hub.ime, &mut surfaces, output, phone, true);
    }
    let target = context.presentation.load(Ordering::Acquire) + 1;
    // A commit that changes nothing on screen still gets its
    // callbacks: the compositor ticks a frame for them.
    if !callbacks.is_empty() {
        const MAX_FRAME_SURFACES: usize = 256;
        let mut wanted = context.bell.frame_surfaces.locked();
        if wanted.len() < MAX_FRAME_SURFACES {
            wanted.insert((context.client_id, surface_id));
        }
        drop(wanted);
        if !context.bell.frame_wanted.swap(true, Ordering::AcqRel) {
            context.bell.ring_compositor();
        }
    }
    context
        .pending_callbacks
        .extend(callbacks.into_iter().map(|id| (id, target)));
    Ok(())
}

/// Largest client pointer image, in buffer pixels per side.
const MAX_CURSOR_PIXELS: u32 = 512;
/// Cursor images one client keeps: at most this many MiB.
const MAX_CURSOR_IMAGES: usize = 8;

/// Applies a commit to a cursor-role surface: the image is copied (SHM or
/// single-pixel; a dma-buf shows the arrow), the buffer released, and the
/// hotspot moved by the attach offset.
fn commit_cursor(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    surface_id: u32,
    buffer_change: Option<Option<u32>>,
    scale: u32,
    offset: (i32, i32),
    context: &mut ClientContext,
) -> io::Result<()> {
    let image = match buffer_change {
        None => None,
        Some(None) => {
            context.cursor_images.remove(&surface_id);
            None
        }
        Some(Some(buffer_id)) => {
            let image = match objects.get(&buffer_id) {
                Some(Object::Buffer(buffer))
                    if buffer.width <= MAX_CURSOR_PIXELS && buffer.height <= MAX_CURSOR_PIXELS =>
                {
                    let (width, height) = (buffer.width as usize, buffer.height as usize);
                    let mut pixels = vec![0u32; width * height];
                    read_buffer_rows(buffer, &mut pixels, (width, (0, 0)), 0..height, 0..width)?;
                    if !buffer.argb {
                        for pixel in &mut pixels {
                            *pixel |= 0xff00_0000;
                        }
                    }
                    Some((Arc::from(pixels), buffer.width, buffer.height, scale))
                }
                Some(Object::SinglePixelBuffer { pixel, .. }) => {
                    Some((Arc::from(vec![*pixel]), 1, 1, scale))
                }
                _ => None,
            };
            connection.send(buffer_id, 0, Arguments::new())?;
            match &image {
                Some(image) => {
                    // A client switching between a few cursor surfaces
                    // keeps their images; more evict one that is not
                    // showing.
                    if context.cursor_images.len() >= MAX_CURSOR_IMAGES
                        && !context.cursor_images.contains_key(&surface_id)
                    {
                        let showing = context.input.locked().cursor_surface.and_then(
                            |(client, surface, _)| (client == context.client_id).then_some(surface),
                        );
                        let evict = context
                            .cursor_images
                            .keys()
                            .copied()
                            .find(|&id| Some(id) != showing);
                        if let Some(evict) = evict {
                            context.cursor_images.remove(&evict);
                        }
                    }
                    context.cursor_images.insert(surface_id, image.clone())
                }
                None => context.cursor_images.remove(&surface_id),
            };
            image
        }
    };
    let mut hub = context.input.locked();
    let Some((client, surface, hotspot)) = hub.cursor_surface else {
        return Ok(());
    };
    if client != context.client_id || surface != surface_id {
        return Ok(());
    }
    // The image moves by the offset, so the hotspot moves the other way.
    let hotspot = (
        hotspot.0.saturating_sub(offset.0),
        hotspot.1.saturating_sub(offset.1),
    );
    hub.cursor_surface = Some((client, surface, hotspot));
    match (buffer_change, image) {
        (_, Some(image)) => publish_cursor(&mut hub, client, image, hotspot),
        (Some(_), None) => hub.client_cursor = None,
        (None, None) if offset != (0, 0) => {
            if let Some(image) = context.cursor_images.get(&surface_id).cloned() {
                publish_cursor(&mut hub, client, image, hotspot);
            }
        }
        (None, None) => return Ok(()),
    }
    drop(hub);
    context.bell.ring_compositor();
    Ok(())
}

/// The buffer a commit attached: exactly one of the three is set.
struct Attached<'a> {
    shm: Option<&'a super::Buffer>,
    dmabuf: Option<Arc<ClientBuffer>>,
    /// `wp_single_pixel_buffer_v1`: (pixel, has alpha).
    single_pixel: Option<(u32, bool)>,
    /// Untransformed buffer size.
    size: (u32, u32),
    argb: bool,
}

/// A surface's contents after a commit.
struct Contents {
    pixels: Arc<[u32]>,
    /// See [`SurfaceSnapshot::packed`].
    packed: Option<HeldPixels>,
    history: DamageHistory,
    /// See [`SurfaceSnapshot::pixel_bounds`].
    bounds: Option<Rect>,
}

/// Where a committed buffer's shown part lies, in the turned buffer's
/// pixels (see [`BufferTransform`]).
struct BufferLayout {
    /// `wl_surface.set_buffer_transform` (0 for a single-pixel buffer).
    transform: u32,
    /// The turned buffer's size.
    raw: (u32, u32),
    vp_source: Option<(i32, i32, i32, i32)>,
    logical_rect: Rect,
    /// The window geometry inside `logical_rect`.
    crop: Rect,
    /// The crop starts where it started at the last commit.
    same_origin: bool,
    /// The shown part in buffer pixels: (x, y, width, height).
    buf: (u32, u32, u32, u32),
    /// What changed, relative to `buf`.
    damage: Option<Rect>,
    /// Where a dma-buf's shown part starts (viewport source and crop).
    source_offset: (u32, u32),
}

/// An xdg popup's parent `xdg_surface` and its geometry from the
/// parent's window geometry `(x, y, width, height)`.
type PopupPlace = (Option<u32>, (i32, i32, i32, i32));

/// What a surface's role says about it at this commit.
struct RoleDetails {
    /// An xdg popup's parent `xdg_surface` and geometry.
    popup: Option<PopupPlace>,
    kind: SurfaceKind,
    is_xdg_toplevel: bool,
    toplevel_tag: Option<String>,
    /// The window this toplevel is transient for (dialogs open over it),
    /// and whether it is modal.
    transient: (Option<wm::WindowId>, bool),
    /// The client acked the latest configure, so this commit answers it.
    acked: bool,
    /// Decorated by the client unless it negotiated Crystal's frame.
    client_decorated: bool,
    title: String,
    app_id: String,
    maximized: bool,
    fullscreen: bool,
    min_size: (u32, u32),
    max_size: (u32, u32),
}

/// Where a surface goes before the window manager has its say.
struct Placement {
    workspace: u8,
    /// Its last snapshot's (x, y, workspace, minimized).
    previous: Option<(i32, i32, u8, bool)>,
    output: (u32, u32),
    default_position: (i32, i32),
    position: (i32, i32),
}

/// A toplevel's commit, as [`manage_toplevel`] needs it.
#[derive(Clone, Copy)]
struct NewWindow<'a> {
    id: wm::WindowId,
    size: (u32, u32),
    output: (u32, u32),
    workspace: u8,
    default_position: (i32, i32),
    details: &'a RoleDetails,
}

#[expect(
    clippy::too_many_arguments,
    reason = "the commit's pending state, unpacked by the one caller"
)]
pub(super) fn commit_buffer(
    objects: &HashMap<u32, Object>,
    buffer_id: u32,
    surface_id: u32,
    buffer_scale: u32,
    damage: Option<Rect>,
    surface_damage: Option<Rect>,
    connection: &mut Connection,
    role: Option<SurfaceRole>,
    glass_regions: Arc<[GlassRegion]>,
    syncobj_release: Option<SyncobjRelease>,
    context: &mut ClientContext,
) -> io::Result<()> {
    let attached = attached_buffer(objects, buffer_id)?;
    let layout = buffer_layout(
        objects,
        &attached,
        surface_id,
        buffer_scale,
        (damage, surface_damage),
        role,
        context,
    )?;
    let Contents {
        pixels,
        packed,
        history,
        bounds: pixel_bounds,
    } = read_contents(&attached, &layout, surface_id, role, context)?;
    let details = role_details(objects, role, context);
    let (width, height) = (layout.crop.width, layout.crop.height);
    let Placement {
        workspace,
        previous: placement,
        output,
        default_position,
        mut position,
    } = place_surface(
        objects,
        role,
        surface_id,
        &details,
        (width, height),
        context,
    );
    let Attached {
        shm,
        dmabuf,
        single_pixel,
        argb,
        ..
    } = attached;
    let RoleDetails {
        kind,
        is_xdg_toplevel,
        client_decorated,
        ref title,
        ref app_id,
        maximized,
        fullscreen,
        ..
    } = details;
    let (buf_w, buf_h) = (layout.buf.2, layout.buf.3);
    let packs = context.gpu.packs_idle_windows();
    let mut surfaces = context.shared.locked();
    let mut input = context.input.locked();
    let id = (context.client_id, surface_id);
    if is_xdg_toplevel {
        settle_resize(
            &mut input,
            id,
            (width, height),
            details.acked,
            &mut position,
        );
    }
    let (tiled, floating) = if kind == SurfaceKind::Application && is_xdg_toplevel {
        manage_toplevel(
            &mut surfaces,
            &mut input,
            context,
            NewWindow {
                id,
                size: (width, height),
                output,
                workspace,
                default_position,
                details: &details,
            },
            &mut position,
        )
    } else {
        (false, false)
    };
    let surface_workspace = input.wm.window(id).map_or_else(
        || placement.map_or(workspace, |value| value.2),
        |w| w.workspace,
    );
    let opaque_surface = glass_regions.is_empty()
        && context
            .surface_index
            .opaque
            .get(&surface_id)
            .is_some_and(|rects| {
                rects.iter().any(|&(rx, ry, rw, rh)| {
                    rx <= layout.crop.x
                        && ry <= layout.crop.y
                        && i64::from(rx) + i64::from(rw)
                            >= i64::from(layout.crop.x) + i64::from(layout.crop.width)
                        && i64::from(ry) + i64::from(rh)
                            >= i64::from(layout.crop.y) + i64::from(layout.crop.height)
                })
            });
    let argb = argb && !opaque_surface;
    let snapshot = SurfaceSnapshot {
        client_id: context.client_id,
        surface_id,
        width,
        height,
        buffer_size: (buf_w, buf_h),
        pixels,
        title: title.clone(),
        app_id: app_id.clone(),
        maximized,
        fullscreen,
        tiled,
        floating,
        focused: false,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x: position.0,
        y: position.1,
        workspace: surface_workspace,
        minimized: placement.is_some_and(|value| value.3),
        kind,
        argb,
        glass_regions,
        history,
        source_offset: if shm.is_some() {
            (0, 0)
        } else {
            layout.source_offset
        },
        buffer_transform: if dmabuf.is_some() {
            BufferTransform::new(layout.transform)
        } else {
            BufferTransform::NORMAL
        },
        pixel_bounds,
        packed,
        dmabuf,
        client_decorated,
        icon: if is_xdg_toplevel {
            context.toplevel_icons.get(&surface_id).cloned()
        } else {
            None
        },
        input_region: shown_input_region(context, surface_id),
        color: context.surface_colors.get(&surface_id).copied(),
        alpha_multiplier: context
            .surface_alpha
            .get(&surface_id)
            .copied()
            .unwrap_or(u32::MAX),
        hints: context.hints.committed(surface_id),
        jelly: crate::jelly::JellyWarp::NONE,
        anchor: None,
    };
    let held = if kind == SurfaceKind::Application && packs {
        let patched = snapshot.packed.as_ref().and_then(HeldPixels::patched);
        patched.map_or(snapshot.pixels.len(), |patched| patched.len())
    } else {
        0
    };
    context.idle_windows.drew(surface_id, held, Instant::now());
    let inserted = if let Some(old) = surfaces
        .iter_mut()
        .find(|s| s.client_id == context.client_id && s.surface_id == surface_id)
    {
        *old = snapshot;
        false
    } else {
        surfaces.push(snapshot);
        true
    };
    // Subsurfaces committed before this surface was placed (Firefox fills
    // a popup's content subsurface before mapping the popup) follow it.
    place_subsurfaces(
        objects,
        &context.surface_offsets,
        context.client_id,
        &mut surfaces,
        surface_id,
        0,
    );
    anchor_subsurface(objects, context.client_id, &mut surfaces, surface_id);
    if inserted {
        // A newly shown surface takes its place in its tree's stack.
        let root = super::input::subsurface_root(objects, surface_id).unwrap_or(surface_id);
        super::subsurface::restack(
            &context.subsurface_stacks,
            context.client_id,
            &mut surfaces,
            root,
        );
    }
    // Other windows this commit re-tiled carry their subsurfaces along.
    follow_anchors(&mut surfaces);
    super::input::update_surface_heads(&mut input, &surfaces);
    if inserted && kind == SurfaceKind::Application && surface_workspace == input.active_workspace {
        input.switcher = None;
        input.wm.set_focused(Some(id));
        set_keyboard_focus(&mut input, Some(id));
    }
    // A fresh window id per mapping (lock order: surfaces, input, a11y).
    let a11y_wake = inserted.then(|| {
        let mut hub = context.a11y.hub.locked();
        hub.window_mapped(context.client_id, surface_id, kind);
        hub.take_wake()
    });
    drop(input);
    drop(surfaces);
    for client in a11y_wake.into_iter().flatten() {
        context.bell.ring(client);
    }
    if shm.is_some() || single_pixel.is_some() {
        // SHM / single-pixel contents were copied above: released with
        // the frame callback (see `ClientContext::held_release`).
        if context.held_release != Some(buffer_id) {
            send_held_release(connection, objects, context)?;
            context.held_release = Some(buffer_id);
        }
        retire_dmabuf(context, surface_id, None);
    } else {
        retire_dmabuf(context, surface_id, Some((buffer_id, syncobj_release)));
    }
    Ok(())
}

/// The buffer `buffer_id` names.
fn attached_buffer(objects: &HashMap<u32, Object>, buffer_id: u32) -> io::Result<Attached<'_>> {
    let (shm, dmabuf, single_pixel) = match objects.get(&buffer_id) {
        Some(Object::Buffer(buffer)) => (Some(buffer), None, None),
        Some(Object::DmabufBuffer(buffer)) => (None, Some(Arc::clone(buffer)), None),
        Some(Object::SinglePixelBuffer { pixel, argb }) => (None, None, Some((*pixel, *argb))),
        Some(_) => return Err(protocol_error("attached object is not a buffer")),
        None => return Err(protocol_error("missing attached buffer")),
    };
    let (raw_width, raw_height, argb) = match (shm, &dmabuf, single_pixel) {
        (Some(buffer), _, _) => (buffer.width, buffer.height, buffer.argb),
        (None, Some(buffer), _) => (
            buffer.dmabuf.width,
            buffer.dmabuf.height,
            !buffer.dmabuf.format.opaque(),
        ),
        (None, None, Some((_, argb))) => (1, 1, argb),
        (None, None, None) => unreachable!("a buffer is SHM, dma-buf, or single-pixel"),
    };
    Ok(Attached {
        shm,
        dmabuf,
        single_pixel,
        size: (raw_width, raw_height),
        argb,
    })
}

/// Validates the viewport against `attached` and works out which part of
/// it the surface shows, and what changed.
fn buffer_layout(
    objects: &HashMap<u32, Object>,
    attached: &Attached<'_>,
    surface_id: u32,
    buffer_scale: u32,
    (damage, surface_damage): (Option<Rect>, Option<Rect>),
    role: Option<SurfaceRole>,
    context: &mut ClientContext,
) -> io::Result<BufferLayout> {
    let (raw_width, raw_height) = attached.size;
    let (dmabuf, single_pixel) = (&attached.dmabuf, attached.single_pixel);
    let viewport_id = context
        .surface_index
        .viewports
        .get(&surface_id)
        .copied()
        .unwrap_or(0);
    let viewport = match objects.get(&viewport_id) {
        Some(Object::Viewport {
            source,
            destination,
            ..
        }) => Some((*source, *destination)),
        _ => None,
    };
    // A buffer drawn rotated or flipped is handled the right way round
    // from here on: its size is the surface's. SHM contents are read
    // turned; a dma-buf keeps its transform and the GPU samples it turned.
    let transform = context
        .buffer_transforms
        .get(&surface_id)
        .copied()
        .filter(|_| single_pixel.is_none())
        .unwrap_or(0);
    let turned = BufferTransform::new(transform);
    // Buffer damage names untransformed buffer pixels.
    let damage = damage.map(|rect| turned.buffer_rect_to_surface(rect, (raw_width, raw_height)));
    let (raw_width, raw_height) = turned.shown_size((raw_width, raw_height));
    let (vp_source, vp_dest) = viewport.unwrap_or((None, None));
    if let Some((sx, sy, sw, sh)) = vp_source {
        if vp_dest.is_none() && (sw % 256 != 0 || sh % 256 != 0) {
            return Err(object_error(
                viewport_id,
                error::VIEWPORT_BAD_SIZE,
                "viewport source size is not an integer",
            ));
        }
        if i64::from(sx) + i64::from(sw) > i64::from(raw_width) * 256
            || i64::from(sy) + i64::from(sh) > i64::from(raw_height) * 256
        {
            return Err(object_error(
                viewport_id,
                error::VIEWPORT_OUT_OF_BUFFER,
                "viewport source rectangle out of buffer",
            ));
        }
    }
    let buffer_scale = buffer_scale.max(1);
    let (logical_w, logical_h) = match (vp_dest, vp_source) {
        (Some((dw, dh)), _) => {
            let (w, h) = (dw as u32, dh as u32);
            if dmabuf.is_some() {
                if dw > MAX_DAMAGE_EXTENT || dh > MAX_DAMAGE_EXTENT {
                    return Err(protocol_error(
                        "viewport destination exceeds maximum extent",
                    ));
                }
            } else if (w as usize)
                .checked_mul(h as usize)
                .and_then(|pixels| pixels.checked_mul(4))
                .is_none_or(|bytes| bytes > MAX_BUFFER_BYTES)
            {
                return Err(protocol_error("viewport destination exceeds buffer limit"));
            }
            (w, h)
        }
        (None, Some((_, _, sw, sh))) => ((sw / 256) as u32, (sh / 256) as u32),
        (None, None) => (
            raw_width.div_ceil(buffer_scale).max(1),
            raw_height.div_ceil(buffer_scale).max(1),
        ),
    };
    // Show only the window geometry: client-drawn shadows and resize
    // borders around it are cropped, and Crystal draws the frame.
    let logical_rect = Rect {
        x: 0,
        y: 0,
        width: logical_w,
        height: logical_h,
    };
    let crop = match role {
        Some(SurfaceRole::Xdg(xdg)) => context.window_geometry.get(&xdg).copied(),
        _ => None,
    }
    .and_then(|geometry| geometry.intersect(logical_rect))
    .unwrap_or(logical_rect);
    let origin = (crop.x, crop.y);
    let (width, height) = (crop.width, crop.height);
    let previous_origin = context.surface_offsets.insert(surface_id, origin);
    let same_origin = previous_origin.is_none_or(|previous| previous == origin);
    // The AT-SPI bridge maps toolkits' window coordinates (which may count
    // the shadow) to the cropped window.
    if previous_origin.unwrap_or((0, 0)) != origin {
        super::a11y_dispatch::with_a11y(context, |hub, client| {
            hub.set_window_origin(client, surface_id, origin);
        });
    }
    // Map logical window-geometry crop into native buffer pixels so HiDPI and
    // fractional-scale buffers keep their full physical resolution. SHM and
    // single-pixel buffers with `wp_viewport.set_source` are resampled on the
    // CPU into `(width, height)`, whereas dma-bufs keep their native source
    // rectangle and are sampled directly on the GPU.
    let (buf_x, buf_y, buf_w, buf_h) = if single_pixel.is_some()
        || (vp_source.is_some() && dmabuf.is_none())
    {
        (0u32, 0u32, width, height)
    } else {
        let (src_x, src_y, src_w, src_h) = match vp_source {
            Some((sx, sy, sw, sh)) => {
                let scale = i64::from(buffer_scale);
                let sx_px = ((i64::from(sx) * scale + 128) / 256)
                    .clamp(0, i64::from(raw_width.saturating_sub(1)))
                    as u32;
                let sy_px = ((i64::from(sy) * scale + 128) / 256)
                    .clamp(0, i64::from(raw_height.saturating_sub(1)))
                    as u32;
                let sw_px = ((i64::from(sw) * scale + 128) / 256)
                    .clamp(1, i64::from(raw_width - sx_px)) as u32;
                let sh_px = ((i64::from(sh) * scale + 128) / 256)
                    .clamp(1, i64::from(raw_height - sy_px)) as u32;
                (sx_px, sy_px, sw_px, sh_px)
            }
            None => (0u32, 0u32, raw_width, raw_height),
        };
        if crop.x == 0 && crop.y == 0 && crop.width == logical_w && crop.height == logical_h {
            (src_x, src_y, src_w, src_h)
        } else {
            let lw = u64::from(logical_w.max(1));
            let lh = u64::from(logical_h.max(1));
            let bx0 = src_x
                + ((u64::from(crop.x.max(0) as u32) * u64::from(src_w) + lw / 2) / lw)
                    .min(u64::from(src_w.saturating_sub(1))) as u32;
            let by0 = src_y
                + ((u64::from(crop.y.max(0) as u32) * u64::from(src_h) + lh / 2) / lh)
                    .min(u64::from(src_h.saturating_sub(1))) as u32;
            let bx1 = src_x
                + ((u64::from((crop.x + crop.width as i32).max(0) as u32) * u64::from(src_w)
                    + lw / 2)
                    / lw)
                    .min(u64::from(src_w)) as u32;
            let by1 = src_y
                + ((u64::from((crop.y + crop.height as i32).max(0) as u32) * u64::from(src_h)
                    + lh / 2)
                    / lh)
                    .min(u64::from(src_h)) as u32;
            let buf_w = bx1.saturating_sub(bx0).max(1).min(raw_width - bx0);
            let buf_h = by1.saturating_sub(by0).max(1).min(raw_height - by0);
            (bx0, by0, buf_w, buf_h)
        }
    };
    let scaled_surface_damage = surface_damage.map(|rect| {
        if raw_width == logical_w && raw_height == logical_h {
            rect
        } else {
            let sx = f64::from(raw_width) / f64::from(logical_w.max(1));
            let sy = f64::from(raw_height) / f64::from(logical_h.max(1));
            let x0 = (f64::from(rect.x) * sx).floor() as i32;
            let y0 = (f64::from(rect.y) * sy).floor() as i32;
            let x1 = (f64::from(rect.x + rect.width as i32) * sx).ceil() as i32;
            let y1 = (f64::from(rect.y + rect.height as i32) * sy).ceil() as i32;
            Rect {
                x: x0,
                y: y0,
                width: x1.saturating_sub(x0).max(1) as u32,
                height: y1.saturating_sub(y0).max(1) as u32,
            }
        }
    });
    let combined_damage = match (damage, scaled_surface_damage) {
        (Some(a), Some(b)) => Some(union_damage(a, b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
    .map(|rect| Rect {
        x: rect.x - buf_x as i32,
        y: rect.y - buf_y as i32,
        ..rect
    });
    let source_offset = (buf_x, buf_y);
    Ok(BufferLayout {
        transform,
        raw: (raw_width, raw_height),
        vp_source,
        logical_rect,
        crop,
        same_origin,
        buf: (buf_x, buf_y, buf_w, buf_h),
        damage: combined_damage,
        source_offset,
    })
}

/// The surface's pixels after this commit: read from an SHM buffer
/// (only the damaged rows when the size is unchanged), filled from a
/// single-pixel buffer, or none for a dma-buf, whose damage is still kept.
fn read_contents(
    attached: &Attached<'_>,
    layout: &BufferLayout,
    surface_id: u32,
    role: Option<SurfaceRole>,
    context: &mut ClientContext,
) -> io::Result<Contents> {
    let (shm, single_pixel, argb) = (attached.shm, attached.single_pixel, attached.argb);
    let BufferLayout {
        transform,
        raw: (raw_width, raw_height),
        vp_source,
        logical_rect,
        crop,
        same_origin,
        buf: (buf_x, buf_y, buf_w, buf_h),
        damage: combined_damage,
        ..
    } = *layout;
    let read_shape = (buf_w as usize, (buf_x as usize, buf_y as usize));
    let full = Rect {
        x: 0,
        y: 0,
        width: buf_w,
        height: buf_h,
    };
    // With the previous contents at the same size, only the damaged rows are
    // read from the client; everything else is copied from the last commit.
    let previous = context
        .shared
        .locked()
        .iter()
        .find(|s| s.client_id == context.client_id && s.surface_id == surface_id)
        .filter(|s| same_origin && s.buffer_size == (buf_w, buf_h))
        .map(|s| (s.held_pixels(), s.history.clone(), s.pixel_bounds));
    let damaged = combined_damage.and_then(|rect| rect.intersect(full));
    let scrolled = context
        .surface_index
        .scrolled
        .take_if(|(id, _)| *id == surface_id)
        .and_then(|(_, scrolled)| scrolled.within((buf_x, buf_y), (buf_w, buf_h)));
    // One scrolled frame between others (a fling too fast to move pixels) is
    // not worth changing how the window is held: that costs a new buffer.
    let scrolling = &mut context.surface_index.scrolling;
    let scrolls_on = if scrolled.is_some() {
        !scrolling.insert(surface_id)
    } else {
        scrolling.remove(&surface_id);
        false
    };
    let plain = shm.is_some() && transform == 0 && vp_source.is_none();
    // A commit without damage changes nothing visible.
    if let Some((held, history, None)) = &previous
        && plain
        && damaged.is_none()
        && !matches!(held, HeldPixels::Whole(_))
    {
        return Ok(Contents {
            pixels: Arc::from([]),
            packed: Some(held.clone()),
            history: history.clone(),
            bounds: None,
        });
    }
    // The GPU draws a scrolling window from its own copy and what changed.
    if let (Some(buffer), Some((held, history, None)), Some(rect)) = (shm, &previous, damaged)
        && plain
        && matches!(role, Some(SurfaceRole::Xdg(_)))
        && buf_w as usize * buf_h as usize >= MIN_PIXELS
        && (scrolls_on || matches!(held, HeldPixels::Patched(_)))
        && context.gpu.packs_idle_windows()
        && let Some((patched, history)) = PatchedPixels::after_commit(
            buffer,
            read_shape.1,
            (buf_w, buf_h),
            (held, history),
            rect,
            scrolled.clone(),
        )?
    {
        context.spare_pixels.remove(&surface_id);
        return Ok(Contents {
            pixels: Arc::from([]),
            packed: Some(HeldPixels::Patched(patched)),
            history,
            bounds: None,
        });
    }
    // Made whole without the lock, and only when some of it is kept.
    let previous = previous.map(|(pixels, history, bounds)| {
        let pixels = match pixels {
            HeldPixels::Packed(_) if damaged == Some(full) => Arc::from([]),
            // Reading the client's buffer whole is less work.
            HeldPixels::Patched(_) if shm.is_some() => Arc::from([]),
            pixels => pixels.whole(),
        };
        (pixels, history, bounds)
    });
    // The desktop-icon layer covers the output but is almost all
    // transparent: only its drawn part is kept.
    let trim = vp_source.is_none()
        && argb
        && matches!(role, Some(SurfaceRole::Shell(SurfaceKind::Desktop)));
    let (last_commit, spare) = context
        .spare_pixels
        .remove(&surface_id)
        .map(SparePixels::into_parts)
        .unzip();
    let spare = spare.flatten();
    let (pixels, history, bounds) = match (shm, single_pixel, previous) {
        (Some(buffer), None, _) if transform != 0 && vp_source.is_none() => {
            let pixels = read_transformed_shm(
                buffer,
                transform,
                (raw_width, raw_height),
                (buf_x, buf_y, buf_w, buf_h),
            )?;
            (pixels, DamageHistory::default().after(full), None)
        }
        (None, Some((pixel, _)), _) => (
            Arc::from(vec![pixel; (buf_w as usize) * (buf_h as usize)]),
            DamageHistory::default().after(full),
            None,
        ),
        (Some(buffer), None, _) if vp_source.is_some() => {
            let src =
                vp_source.unwrap_or((0, 0, (raw_width as i32) * 256, (raw_height as i32) * 256));
            let pixels =
                read_viewport_shm(buffer, src, (logical_rect.width, logical_rect.height), crop)?;
            (pixels, DamageHistory::default().after(full), None)
        }
        (Some(buffer), None, previous) if trim => {
            let previous = previous.and_then(|(pixels, history, bounds)| {
                bounds.map(|bounds| (pixels, history, bounds))
            });
            let (pixels, history, bounds) =
                read_trimmed(buffer, read_shape, full, damaged, previous)?;
            (pixels, history, Some(bounds))
        }
        (shm, None, previous) => {
            let is_wallpaper = matches!(role, Some(SurfaceRole::Shell(SurfaceKind::Wallpaper)));
            let previous = previous
                .filter(|(_, _, bounds)| bounds.is_none())
                .map(|(pixels, history, _)| (pixels, history));
            let (pixels, history, next_spare) =
                read_whole(shm, read_shape, full, damaged, scrolled, previous, spare)?;
            if shm.is_some() && !is_wallpaper {
                let spare = SparePixels::after_commit(last_commit, next_spare, Instant::now());
                if spare.has_frame() {
                    // Keep at most one recycled spare buffer per client so
                    // multi-surface clients (e.g. shell) never hoard spares.
                    context.spare_pixels.clear();
                }
                context.spare_pixels.insert(surface_id, spare);
            }
            (pixels, history, None)
        }
        (Some(_), Some(_), _) => unreachable!("a buffer is never both SHM and single-pixel"),
    };
    Ok(Contents {
        pixels,
        packed: None,
        history,
        bounds,
    })
}

/// Reads what `role` says about the surface from its xdg objects.
fn role_details(
    objects: &HashMap<u32, Object>,
    role: Option<SurfaceRole>,
    context: &ClientContext,
) -> RoleDetails {
    let popup = role.and_then(|role| {
        let SurfaceRole::Xdg(xdg) = role else {
            return None;
        };
        let Object::XdgSurface {
            popup: Some(popup), ..
        } = objects.get(&xdg)?
        else {
            return None;
        };
        let Object::XdgPopup {
            parent, geometry, ..
        } = objects.get(popup)?
        else {
            return None;
        };
        Some((*parent, *geometry))
    });
    let kind = match role {
        Some(SurfaceRole::Shell(kind)) => kind,
        Some(SurfaceRole::Subsurface(_)) => SurfaceKind::Subsurface,
        Some(SurfaceRole::Xdg(_)) if popup.is_some() => SurfaceKind::Popup,
        Some(SurfaceRole::DragIcon) => SurfaceKind::Overlay,
        Some(SurfaceRole::InputPopup) => SurfaceKind::Popup,
        _ => SurfaceKind::Application,
    };
    let toplevel_xdg = role
        .and_then(|role| match role {
            SurfaceRole::Xdg(id) => objects.get(&id),
            _ => None,
        })
        .filter(|obj| {
            matches!(
                obj,
                Object::XdgSurface {
                    toplevel: Some(_),
                    ..
                }
            )
        });
    let is_xdg_toplevel = toplevel_xdg.is_some();
    let toplevel_tag = match toplevel_xdg {
        Some(Object::XdgSurface {
            toplevel: Some(toplevel),
            ..
        }) => match objects.get(toplevel) {
            Some(Object::XdgToplevel { tag, .. }) if !tag.is_empty() => Some(tag.clone()),
            _ => None,
        },
        _ => None,
    };
    // The window this toplevel is transient for (dialogs open over it).
    let transient = match toplevel_xdg {
        Some(Object::XdgSurface {
            toplevel: Some(toplevel),
            ..
        }) => transient_of(objects, context.client_id, *toplevel),
        _ => (None, false),
    };
    // The client acked the latest configure, so this commit answers it.
    let acked = matches!(toplevel_xdg, Some(Object::XdgSurface { acked: true, .. }));
    // Decorated by the client unless it negotiated Crystal's frame.
    let client_decorated = role
        .and_then(|role| match role {
            SurfaceRole::Xdg(id) => match objects.get(&id) {
                Some(Object::XdgSurface {
                    toplevel: Some(toplevel),
                    ..
                }) => Some(*toplevel),
                _ => None,
            },
            _ => None,
        })
        .is_some_and(|toplevel| !context.server_decorated.contains(&toplevel));
    let (title, app_id, maximized, fullscreen, (min_size, max_size)) = role
        .and_then(|role| match role {
            SurfaceRole::Xdg(id) => Some(id),
            SurfaceRole::Shell(_)
            | SurfaceRole::Subsurface(_)
            | SurfaceRole::DragIcon
            | SurfaceRole::Cursor
            | SurfaceRole::InputPopup => None,
        })
        .and_then(|id| match objects.get(&id) {
            Some(Object::XdgSurface {
                toplevel: Some(top),
                ..
            }) => match objects.get(top) {
                Some(Object::XdgToplevel {
                    title,
                    app_id,
                    maximized,
                    fullscreen,
                    min_size,
                    max_size,
                    ..
                }) => Some((
                    title.clone(),
                    app_id.clone(),
                    *maximized,
                    *fullscreen,
                    (*min_size, *max_size),
                )),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or_default();
    RoleDetails {
        popup,
        kind,
        is_xdg_toplevel,
        toplevel_tag,
        transient,
        acked,
        client_decorated,
        title,
        app_id,
        maximized,
        fullscreen,
        min_size,
        max_size,
    }
}

/// Where the surface goes by its kind, before the window manager places a
/// toplevel.
fn place_surface(
    objects: &HashMap<u32, Object>,
    role: Option<SurfaceRole>,
    surface_id: u32,
    details: &RoleDetails,
    (width, height): (u32, u32),
    context: &ClientContext,
) -> Placement {
    let (kind, popup) = (details.kind, details.popup);
    let workspace = context.input.locked().active_workspace;
    let placement = context
        .shared
        .locked()
        .iter()
        .find(|surface| surface.client_id == context.client_id && surface.surface_id == surface_id)
        .map(|surface| (surface.x, surface.y, surface.workspace, surface.minimized));
    let index = context
        .shared
        .locked()
        .iter()
        .filter(|surface| {
            surface.kind == SurfaceKind::Application
                && (surface.client_id != context.client_id || surface.surface_id != surface_id)
        })
        .count() as i32;
    let output_packed = context.output_size.load(Ordering::Acquire);
    let output = unpack_size(output_packed);
    let output_height = output.1;
    let subsurface_position = role.and_then(|role| {
        let SurfaceRole::Subsurface(id) = role else {
            return None;
        };
        let Object::Subsurface { parent, x, y, .. } = objects.get(&id)? else {
            return None;
        };
        // Relative to the parent's buffer, not its cropped window.
        let offset = context
            .surface_offsets
            .get(parent)
            .copied()
            .unwrap_or((0, 0));
        context
            .shared
            .locked()
            .iter()
            .find(|candidate| {
                candidate.client_id == context.client_id && candidate.surface_id == *parent
            })
            .map(|parent| (parent.x - offset.0 + *x, parent.y - offset.1 + *y))
    });
    let popup_position = popup.map(|(parent, (x, y, _, _))| {
        let parent_position = parent
            .and_then(|parent_xdg| match objects.get(&parent_xdg) {
                Some(Object::XdgSurface { surface, .. }) => Some(*surface),
                _ => None,
            })
            .and_then(|parent_surface| {
                context
                    .shared
                    .locked()
                    .iter()
                    .find(|candidate| {
                        candidate.client_id == context.client_id
                            && candidate.surface_id == parent_surface
                    })
                    .map(|parent| (parent.x, parent.y))
            })
            .unwrap_or((0, 0));
        (parent_position.0 + x, parent_position.1 + y)
    });
    let default_position = match kind {
        SurfaceKind::Wallpaper => (0, 0),
        SurfaceKind::Desktop => (0, 0),
        SurfaceKind::Panel => (0, output_height.saturating_sub(height) as i32),
        SurfaceKind::TrayPopup => {
            let output_width = output.0;
            (
                output_width.saturating_sub(width + 16) as i32,
                output_height.saturating_sub(height + 64) as i32,
            )
        }
        SurfaceKind::Notification => {
            let output_width = output.0;
            (output_width.saturating_sub(width + 16) as i32, 16)
        }
        SurfaceKind::Overlay => {
            if matches!(role, Some(SurfaceRole::DragIcon)) {
                let offset = context
                    .clipboard
                    .locked()
                    .drag
                    .as_ref()
                    .map_or((0, 0), |drag| drag.icon_offset);
                let input = context.input.locked();
                (
                    input.pointer_x as i32 + offset.0,
                    input.pointer_y as i32 + offset.1,
                )
            } else {
                (0, 0)
            }
        }
        SurfaceKind::Application => {
            let input = context.input.locked();
            let reserved = (input.reserved_top, input.reserved_bottom);
            let area = input
                .wm
                .head_area(input.wm.focused_head(), output, reserved);
            centered_position(area, (width, height), index)
        }
        SurfaceKind::Subsurface => subsurface_position.unwrap_or((0, 0)),
        SurfaceKind::Popup => popup_position.unwrap_or((0, 0)),
    };
    let position = match role {
        Some(SurfaceRole::Shell(_)) => context
            .shell_positions
            .get(&surface_id)
            .copied()
            .unwrap_or(default_position),
        _ if kind == SurfaceKind::Application => {
            placement.map_or(default_position, |value| (value.0, value.1))
        }
        _ => default_position,
    };
    Placement {
        workspace,
        previous: placement,
        output,
        default_position,
        position,
    }
}

/// Lets the window manager place a toplevel: a new one is mapped (rules,
/// restored session state, dialogs over their parent), a known one keeps
/// its floating frame. Returns whether it is (tiled, floating).
fn manage_toplevel(
    surfaces: &mut SurfaceList,
    input: &mut InputHub,
    context: &ClientContext,
    window: NewWindow<'_>,
    position: &mut (i32, i32),
) -> (bool, bool) {
    let NewWindow {
        id,
        size: (width, height),
        details,
        ..
    } = window;
    let RoleDetails {
        client_decorated,
        maximized,
        fullscreen,
        ..
    } = *details;
    if !input.wm.contains(id) {
        map_new_window(surfaces, input, context, window, position);
    } else {
        let mode = input.wm.layout_mode();
        let is_phone = input.wm.is_phone();
        if let Some(w) = input.wm.window_mut(id) {
            if !is_phone {
                w.maximized = maximized;
            }
            w.fullscreen = fullscreen;
            if !is_phone && w.is_floating(mode) && !maximized && !fullscreen && w.snapped.is_none()
            {
                let frame = frame_of(
                    Rect {
                        x: position.0,
                        y: position.1,
                        width,
                        height,
                    },
                    false,
                    false,
                    client_decorated,
                );
                w.float_frame = frame;
                w.target_frame = frame;
            }
        }
    }
    if let Some(target) = input.wm.target_content_rect(id)
        && (input.wm.is_window_tiled(id) || maximized || fullscreen || input.wm.is_phone())
    {
        *position = (target.x, target.y);
    }
    (
        input.wm.is_window_tiled(id),
        input.wm.window(id).is_some_and(|w| w.floating),
    )
}

/// Maps a toplevel's first commit into the window manager.
fn map_new_window(
    surfaces: &mut SurfaceList,
    input: &mut InputHub,
    context: &ClientContext,
    window: NewWindow<'_>,
    position: &mut (i32, i32),
) {
    let NewWindow {
        id,
        size: (width, height),
        output,
        workspace,
        default_position,
        details,
    } = window;
    let RoleDetails {
        ref toplevel_tag,
        transient,
        client_decorated,
        ref title,
        ref app_id,
        maximized,
        fullscreen,
        min_size,
        max_size,
        ..
    } = *details;
    let reserved = (input.reserved_top, input.reserved_bottom);
    let now = Instant::now();
    let parent = transient
        .0
        .filter(|&parent| input.wm.contains(parent) && !input.wm.is_phone());
    let area = input.wm.workspace_area(workspace, output, reserved);
    // A toplevel being dragged opens under the pointer; a
    // dialog opens centred over its parent.
    let dragged = {
        let clipboard = context.clipboard.locked();
        clipboard
            .drag
            .as_ref()
            .filter(|drag| !drag.dropped && drag.origin_client == context.client_id)
            .and_then(|drag| drag.toplevel)
            .filter(|dragged| dragged.surface == id.1)
    };
    let start = if let Some(dragged) = dragged.filter(|_| !input.wm.is_phone()) {
        Some((
            input.pointer_x as i32 - dragged.offset.0,
            input.pointer_y as i32 - dragged.offset.1,
        ))
    } else {
        parent
            .and_then(|parent| {
                surfaces
                    .iter()
                    .find(|s| (s.client_id, s.surface_id) == parent)
            })
            .map(|parent| {
                centred_over(
                    content_rect(parent),
                    (width, height),
                    area,
                    client_decorated,
                )
            })
    };
    if let Some(start) = start {
        *position = start;
    }
    let float_frame = frame_of(
        Rect {
            x: start.map_or(default_position.0, |p| p.0),
            y: start.map_or(default_position.1, |p| p.1),
            width,
            height,
        },
        maximized && input.wm.layout_mode() == LayoutMode::Floating,
        fullscreen,
        client_decorated,
    );
    input
        .wm
        .insert_window(id, float_frame, output, reserved, now);
    if let Some(w) = input.wm.window_mut(id) {
        w.maximized = maximized;
        w.fullscreen = fullscreen;
        w.client_decorated = client_decorated;
        w.min_content_size = min_size;
        w.max_content_size = max_size;
        if w.is_fixed_size() {
            w.floating = true;
        }
        if (min_size, max_size) != ((0, 0), (0, 0)) {
            let (min_frame, max_frame) = (w.min_frame_size(), w.max_frame_size());
            w.float_frame =
                wm::clamp_floating_frame_with_limits(area, w.float_frame, min_frame, max_frame);
        }
        if dragged.is_some() {
            w.floating = true;
        }
    }
    input.wm.set_transient(id, parent, transient.1);
    if let Some(t) = toplevel_tag {
        input.window_tags.insert(id, t.clone());
    }
    // Apply first matching window rule (app_id and/or xdg_toplevel_tag_v1).
    let matched_rule = input
        .window_rules
        .iter()
        .find(|rule| rule.matches(app_id, toplevel_tag.as_deref()))
        .cloned();
    let mut rule_changed = (min_size, max_size) != ((0, 0), (0, 0));
    // Restore saved session state (xx_session_manager_v1 first, then fallback)
    // before applying explicit window rules so rules take precedence.
    let restored = input.pending_session_restore.remove(&id).or_else(|| {
        (input.session_restore && parent.is_none() && dragged.is_none())
            .then(|| {
                input
                    .session_store
                    .take_fallback(app_id, toplevel_tag.as_deref())
            })
            .flatten()
    });
    if let Some(saved) = restored
        && !input.wm.is_phone()
        && let Some(w) = input.wm.window_mut(id)
    {
        w.workspace = saved.workspace.min(wm::MAX_WORKSPACE);
        w.floating = saved.floating;
        w.maximized = saved.maximized;
        w.always_on_top = saved.always_on_top;
        let clamped = wm::clamp_floating_frame(area, saved.frame());
        w.float_frame = clamped;
        w.target_frame = clamped;
        rule_changed = true;
    }
    if let Some(rule) = &matched_rule {
        if let Some(ws) = rule.workspace {
            let target_ws = ws.saturating_sub(1).min(wm::MAX_WORKSPACE);
            if let Some(w) = input.wm.window_mut(id) {
                w.workspace = target_ws;
                rule_changed = true;
            }
        }
        if let Some(f) = rule.floating
            && let Some(w) = input.wm.window_mut(id)
        {
            w.floating = f;
            rule_changed = true;
        }
        if let Some(aot) = rule.always_on_top
            && let Some(w) = input.wm.window_mut(id)
        {
            w.always_on_top = aot;
            rule_changed = true;
        }
        if (rule.size.is_some() || rule.position.is_some())
            && let Some(w) = input.wm.window_mut(id)
        {
            let mut frame = w.float_frame;
            if let Some((rw, rh)) = rule.size {
                frame.width = rw;
                frame.height = rh;
            }
            if let Some((rx, ry)) = rule.position {
                frame.x = rx;
                frame.y = ry;
            }
            let clamped = wm::clamp_floating_frame(area, frame);
            w.float_frame = clamped;
            w.target_frame = clamped;
            rule_changed = true;
        }
        if let Some(op) = rule.opacity_u32() {
            input.rule_opacity.insert(id, op);
        }
        if rule.pip == Some(true) {
            input.wm.set_pip(id, true, output, reserved, now);
            rule_changed = true;
        }
    }
    // Automatic Picture-in-Picture for browser/video PiP windows
    // unless a window rule explicitly opted out.
    let auto_pip = matched_rule.as_ref().and_then(|r| r.pip) != Some(false)
        && (title.eq_ignore_ascii_case("picture-in-picture")
            || title.eq_ignore_ascii_case("picture in picture")
            || toplevel_tag
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("picture-in-picture")));
    if auto_pip && !input.wm.is_phone() {
        input.wm.set_pip(id, true, output, reserved, now);
        rule_changed = true;
    }
    let final_ws = input.wm.window(id).map_or(workspace, |w| w.workspace);
    if maximized || fullscreen || parent.is_some() || dragged.is_some() || rule_changed {
        input
            .wm
            .relayout_workspace(final_ws, output, reserved, now, false);
        if final_ws != workspace {
            input
                .wm
                .relayout_workspace(workspace, output, reserved, now, false);
        }
    }
    // Reconfigure any existing sibling tiles on this workspace whose geometry changed.
    for other in surfaces.iter_mut() {
        if other.kind != SurfaceKind::Application || (other.client_id, other.surface_id) == id {
            continue;
        }
        let other_id = (other.client_id, other.surface_id);
        if let Some(target) = input.wm.target_content_rect(other_id) {
            other.x = target.x;
            other.y = target.y;
            if (other.width, other.height) != (target.width, target.height) {
                other.width = target.width;
                other.height = target.height;
                queue_input(
                    input,
                    other.client_id,
                    RoutedInput::Configure {
                        surface: other.surface_id,
                        width: target.width,
                        height: target.height,
                    },
                );
            }
        }
    }
    // The new window drew at the size of its initial configure,
    // which predates windows mapped since (apps started
    // together). Tell it the size the layout actually gave it.
    if input.wm.is_window_tiled(id)
        && !maximized
        && !fullscreen
        && let Some(target) = input.wm.target_content_rect(id)
        && (target.width, target.height) != (width, height)
    {
        queue_input(
            input,
            context.client_id,
            RoutedInput::Configure {
                surface: id.1,
                width: target.width,
                height: target.height,
            },
        );
    }
}

/// Moves the subsurfaces of `parent` (and theirs) to their offsets from
/// its current position.
pub(super) fn place_subsurfaces(
    objects: &HashMap<u32, Object>,
    offsets: &HashMap<u32, (i32, i32)>,
    client: u64,
    surfaces: &mut [SurfaceSnapshot],
    parent: u32,
    depth: u32,
) {
    const MAX_DEPTH: u32 = 8;
    let Some((parent_x, parent_y)) = surfaces
        .iter()
        .find(|surface| surface.client_id == client && surface.surface_id == parent)
        .map(|surface| (surface.x, surface.y))
    else {
        return;
    };
    // Subsurface offsets are relative to the parent's buffer, not its
    // cropped window.
    let (offset_x, offset_y) = offsets.get(&parent).copied().unwrap_or((0, 0));
    for object in objects.values() {
        let &Object::Subsurface {
            surface: child,
            parent: owner,
            x,
            y,
            ..
        } = object
        else {
            continue;
        };
        if owner != parent {
            continue;
        }
        if let Some(snapshot) = surfaces
            .iter_mut()
            .find(|surface| surface.client_id == client && surface.surface_id == child)
        {
            snapshot.x = parent_x - offset_x + x;
            snapshot.y = parent_y - offset_y + y;
        }
        anchor_subsurface(objects, client, surfaces, child);
        if depth < MAX_DEPTH {
            place_subsurfaces(objects, offsets, client, surfaces, child, depth + 1);
        }
    }
}
