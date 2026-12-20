//! Surface and buffer commits, window configure, popup positioning, and subsurfaces.

use super::buffer::{MAX_DAMAGE_EXTENT, SparePixels};
use super::dispatch::{apply_toplevel_icon, transient_of, xdg_toplevel_of};
use super::{
    ClientContext, MAX_BUFFER_BYTES, Object, PositionerState, RoutedInput, SurfaceKind,
    SurfaceRole, SurfaceSnapshot, SyncobjRelease, anchor_subsurface, content_rect,
    discard_feedback, follow_anchors, input_method, next_serial, protocol_error, queue_input,
    read_trimmed, read_viewport_shm, read_whole, set_keyboard_focus, settle_resize,
    shown_input_region, union_damage, unmap_surface,
};
use crate::desktop::DamageHistory;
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
pub(super) fn retire_dmabuf(
    context: &mut ClientContext<'_>,
    surface: u32,
    next: Option<(u32, Option<SyncobjRelease>)>,
) {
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
}

pub(super) fn configure_window(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    toplevel: u32,
    xdg_surface: u32,
    maximized: bool,
    fullscreen: bool,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let surface = match objects.get(&xdg_surface) {
        Some(Object::XdgSurface { surface, .. }) => *surface,
        _ => return Err(protocol_error("toplevel lost its xdg_surface")),
    };
    let packed = context.output_size.load(Ordering::Acquire);
    let width = (packed >> 32) as i32;
    let height = packed as u32 as i32;
    let (is_phone, area) = {
        let input = context.input.locked();
        (
            input.wm.is_phone(),
            wm::work_area(
                (width as u32, height as u32),
                (input.reserved_top, input.reserved_bottom),
            ),
        )
    };
    let effective_maximized = maximized && !is_phone;
    // Client-decorated windows draw their own title bar.
    let title_bar = if context.server_decorated.contains(&toplevel) {
        Theme::TITLEBAR_HEIGHT
    } else {
        0
    };
    let mut states = Vec::new();
    if effective_maximized {
        states.extend(1u32.to_ne_bytes());
    }
    if fullscreen {
        states.extend(2u32.to_ne_bytes());
    }
    states.extend(4u32.to_ne_bytes());
    let phone = wm::phone_area((width as u32, height as u32));
    let (configured_width, configured_height) = if fullscreen {
        (width, height)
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
    connection.send(
        toplevel,
        0,
        Arguments::new()
            .int(configured_width)
            .int(configured_height)
            .array(&states),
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
    let key = (context.client_id, surface);
    if let Some(w) = input.wm.window_mut(key) {
        if !is_phone {
            w.maximized = effective_maximized;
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
    context: &ClientContext<'_>,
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
    context: &mut ClientContext<'_>,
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
    }) = objects.get_mut(&surface_id)
    else {
        return Err(protocol_error("commit of an unknown surface"));
    };
    *buffer_scale = (*pending_buffer_scale).max(1);
    let committed_buffer_scale = *buffer_scale;
    let buffer_change = attached.take();
    let committed_damage = damage.take();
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
    for object in objects.values_mut() {
        if let Object::SyncobjSurface {
            surface,
            acquire,
            release,
        } = object
            && *surface == surface_id
        {
            syncobj_acquire = acquire.take();
            syncobj_release = release.take();
        }
    }
    let explicit_sync = match (syncobj_acquire, syncobj_release) {
        (None, None) => None,
        (Some(_), None) => {
            return Err(protocol_error(
                "syncobj acquire point without release point",
            ));
        }
        (None, Some(_)) => {
            return Err(protocol_error(
                "syncobj release point without acquire point",
            ));
        }
        (Some((acq_id, acq_tl, acq_pt)), Some((rel_id, rel_tl, rel_pt))) => {
            if acq_id == rel_id && acq_pt == rel_pt {
                return Err(protocol_error(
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
                        return Err(protocol_error("syncobj requires a dma-buf buffer"));
                    }
                },
                _ => {
                    return Err(protocol_error("syncobj points committed without a buffer"));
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
    if let Some(requested) = context.feedback_requests.remove(&surface_id) {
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
        let target = context.presentation.load(Ordering::Acquire) + 1;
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
        let transient = transient_of(objects, toplevel).0.is_some();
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
        let toplevel_version = match objects.get(&toplevel) {
            Some(Object::XdgToplevel { version, .. }) => *version,
            _ => 1,
        };
        let mut states = Vec::new();
        if tiled && toplevel_version >= 2 {
            for state in 5u32..=8 {
                states.extend(state.to_ne_bytes());
            }
        }
        connection.send(
            toplevel,
            0,
            Arguments::new()
                .int(width as i32)
                .int(height as i32)
                .array(&states),
        )?;
        connection.send(xdg, 0, Arguments::new().uint(serial))?;
    }
    match buffer_change {
        // Pointer images are not shown; hand the buffer back.
        Some(Some(buffer_id)) if surface_role == Some(SurfaceRole::Cursor) => {
            connection.send(buffer_id, 0, Arguments::new())?;
        }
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
        Some(None) => unmap_surface(context, surface_id),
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
    if surface_role == Some(SurfaceRole::InputPopup) {
        // A new size can move the popup (flip above the cursor); its own
        // connection sends the new rectangle after this request.
        let output = unpack_size(context.output_size.load(Ordering::Acquire));
        let mut surfaces = context.shared.locked();
        let mut hub = context.input.locked();
        input_method::place_popups(&mut hub.ime, &mut surfaces, output, true);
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
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let (shm, dmabuf, single_pixel) = match objects.get(&buffer_id) {
        Some(Object::Buffer(buffer)) => (Some(buffer), None, None),
        Some(Object::DmabufBuffer(buffer)) => (None, Some(Arc::clone(buffer)), None),
        Some(Object::SinglePixelBuffer { pixel, argb }) => (None, None, Some((*pixel, *argb))),
        Some(_) => return Err(protocol_error("attached object is not a buffer")),
        None => return Err(protocol_error("missing attached buffer")),
    };
    let viewport = objects.values().find_map(|object| match object {
        Object::Viewport {
            surface,
            source,
            destination,
        } if *surface == surface_id => Some((*source, *destination)),
        _ => None,
    });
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
    let (vp_source, vp_dest) = viewport.unwrap_or((None, None));
    if let Some((sx, sy, sw, sh)) = vp_source {
        if vp_dest.is_none() && (sw % 256 != 0 || sh % 256 != 0) {
            return Err(protocol_error("viewport source size is not an integer"));
        }
        if i64::from(sx) + i64::from(sw) > i64::from(raw_width) * 256
            || i64::from(sy) + i64::from(sh) > i64::from(raw_height) * 256
        {
            return Err(protocol_error("viewport source rectangle out of buffer"));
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
    let same_origin = context
        .surface_offsets
        .insert(surface_id, origin)
        .is_none_or(|previous| previous == origin);
    // Map logical window-geometry crop into native buffer pixels so HiDPI and
    // fractional-scale buffers keep their full physical resolution.
    let (buf_x, buf_y, buf_w, buf_h) = if vp_source.is_some() || single_pixel.is_some() {
        (0u32, 0u32, width, height)
    } else if crop.x == 0 && crop.y == 0 && crop.width == logical_w && crop.height == logical_h {
        (0u32, 0u32, raw_width, raw_height)
    } else {
        let lw = u64::from(logical_w.max(1));
        let lh = u64::from(logical_h.max(1));
        let bx0 = ((u64::from(crop.x.max(0) as u32) * u64::from(raw_width) + lw / 2) / lw)
            .min(u64::from(raw_width.saturating_sub(1))) as u32;
        let by0 = ((u64::from(crop.y.max(0) as u32) * u64::from(raw_height) + lh / 2) / lh)
            .min(u64::from(raw_height.saturating_sub(1))) as u32;
        let bx1 = ((u64::from((crop.x + crop.width as i32).max(0) as u32) * u64::from(raw_width)
            + lw / 2)
            / lw)
            .min(u64::from(raw_width)) as u32;
        let by1 = ((u64::from((crop.y + crop.height as i32).max(0) as u32) * u64::from(raw_height)
            + lh / 2)
            / lh)
            .min(u64::from(raw_height)) as u32;
        let buf_w = bx1.saturating_sub(bx0).max(1).min(raw_width - bx0);
        let buf_h = by1.saturating_sub(by0).max(1).min(raw_height - by0);
        (bx0, by0, buf_w, buf_h)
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
    let vp_src_origin = vp_source.map_or((0u32, 0u32), |(sx, sy, _, _)| {
        ((sx / 256) as u32, (sy / 256) as u32)
    });
    let source_offset = (
        vp_src_origin.0.saturating_add(buf_x),
        vp_src_origin.1.saturating_add(buf_y),
    );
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
        .map(|s| (Arc::clone(&s.pixels), s.history.clone(), s.pixel_bounds));
    let damaged = combined_damage.and_then(|rect| rect.intersect(full));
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
    let (pixels, history, pixel_bounds): (Arc<[u32]>, DamageHistory, Option<Rect>) =
        match (shm, single_pixel, previous) {
            (None, Some((pixel, _)), _) => (
                Arc::from(vec![pixel; (buf_w as usize) * (buf_h as usize)]),
                DamageHistory::default().after(full),
                None,
            ),
            (Some(buffer), None, _) if vp_source.is_some() => {
                let src = vp_source.unwrap_or((
                    0,
                    0,
                    (raw_width as i32) * 256,
                    (raw_height as i32) * 256,
                ));
                let pixels = read_viewport_shm(
                    buffer,
                    src,
                    (logical_rect.width, logical_rect.height),
                    crop,
                )?;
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
                    read_whole(shm, read_shape, full, damaged, previous, spare)?;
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
        }) => transient_of(objects, *toplevel),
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
    let (title, app_id, maximized, fullscreen, min_size) = role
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
                    ..
                }) => Some((
                    title.clone(),
                    app_id.clone(),
                    *maximized,
                    *fullscreen,
                    *min_size,
                )),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or_default();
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
                let input = context.input.locked();
                (input.pointer_x as i32, input.pointer_y as i32)
            } else {
                (0, 0)
            }
        }
        SurfaceKind::Application => {
            let input = context.input.locked();
            let area = wm::work_area(output, (input.reserved_top, input.reserved_bottom));
            centered_position(area, (width, height), index)
        }
        SurfaceKind::Subsurface => subsurface_position.unwrap_or((0, 0)),
        SurfaceKind::Popup => popup_position.unwrap_or((0, 0)),
    };
    let mut position = match role {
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
    let mut surfaces = context.shared.locked();
    let mut input = context.input.locked();
    let id = (context.client_id, surface_id);
    if is_xdg_toplevel {
        settle_resize(&mut input, id, (width, height), acked, &mut position);
    }
    let mut tiled = false;
    let mut floating = false;
    if kind == SurfaceKind::Application {
        let reserved = (input.reserved_top, input.reserved_bottom);
        let now = Instant::now();
        if is_xdg_toplevel {
            if !input.wm.contains(id) {
                let parent = transient
                    .0
                    .map(|parent| (context.client_id, parent))
                    .filter(|&parent| input.wm.contains(parent) && !input.wm.is_phone());
                let area = wm::work_area(output, reserved);
                // A toplevel being dragged opens under the pointer; a
                // dialog opens centred over its parent.
                let dragged = {
                    let clipboard = context.clipboard.locked();
                    clipboard
                        .drag
                        .as_ref()
                        .filter(|drag| !drag.dropped && drag.origin_client == context.client_id)
                        .and_then(|drag| drag.toplevel)
                        .filter(|dragged| dragged.surface == surface_id)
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
                    position = start;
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
                    if min_size != (0, 0) {
                        let min_frame = w.min_frame_size();
                        w.float_frame =
                            wm::clamp_floating_frame_with_min(area, w.float_frame, min_frame);
                    }
                    if dragged.is_some() {
                        w.floating = true;
                    }
                }
                input.wm.set_transient(id, parent, transient.1);
                if let Some(ref t) = toplevel_tag {
                    input.window_tags.insert(id, t.clone());
                }
                // Apply first matching window rule (app_id and/or xdg_toplevel_tag_v1).
                let matched_rule = input
                    .window_rules
                    .iter()
                    .find(|rule| rule.matches(&app_id, toplevel_tag.as_deref()))
                    .cloned();
                let mut rule_changed = min_size != (0, 0);
                // Restore saved session state (xx_session_manager_v1 first, then fallback)
                // before applying explicit window rules so rules take precedence.
                let restored = input.pending_session_restore.remove(&id).or_else(|| {
                    (input.session_restore && parent.is_none() && dragged.is_none())
                        .then(|| {
                            input
                                .session_store
                                .take_fallback(&app_id, toplevel_tag.as_deref())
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
                if maximized || fullscreen || parent.is_some() || dragged.is_some() || rule_changed
                {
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
                    if other.kind != SurfaceKind::Application
                        || (other.client_id, other.surface_id) == id
                    {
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
                                &mut input,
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
                        &mut input,
                        context.client_id,
                        RoutedInput::Configure {
                            surface: surface_id,
                            width: target.width,
                            height: target.height,
                        },
                    );
                }
            } else {
                let mode = input.wm.layout_mode();
                let is_phone = input.wm.is_phone();
                if let Some(w) = input.wm.window_mut(id) {
                    if !is_phone {
                        w.maximized = maximized;
                    }
                    w.fullscreen = fullscreen;
                    if !is_phone
                        && w.is_floating(mode)
                        && !maximized
                        && !fullscreen
                        && w.snapped.is_none()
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
                position = (target.x, target.y);
            }
            tiled = input.wm.is_window_tiled(id);
            floating = input.wm.window(id).is_some_and(|w| w.floating);
        }
    }
    let surface_workspace = input.wm.window(id).map_or_else(
        || placement.map_or(workspace, |value| value.2),
        |w| w.workspace,
    );
    let snapshot = SurfaceSnapshot {
        client_id: context.client_id,
        surface_id,
        width,
        height,
        buffer_size: (buf_w, buf_h),
        pixels,
        title,
        app_id,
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
        source_offset: if shm.is_some() { (0, 0) } else { source_offset },
        pixel_bounds,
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
        anchor: None,
    };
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
    // Other windows this commit re-tiled carry their subsurfaces along.
    follow_anchors(&mut surfaces);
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
        // SHM / single-pixel contents were copied above.
        connection.send(buffer_id, 0, Arguments::new())?;
        retire_dmabuf(context, surface_id, None);
    } else {
        retire_dmabuf(context, surface_id, Some((buffer_id, syncobj_release)));
    }
    Ok(())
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
