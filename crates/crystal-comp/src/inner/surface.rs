//! `wl_compositor`, `wl_surface`, and `wl_region` requests.

use super::subsurface;
use super::{
    ClientContext, InputRegion, MAX_DAMAGE_EXTENT, Object, cancel_drag, discard_feedback,
    ensure_new_id, error, integer_output_scale, peer_view, protocol_error, protocol_error_code,
    read_new_id, retire_dmabuf, set_keyboard_focus, sync_wm_to_surfaces_and_configure,
    union_damage, unpack_size, with_a11y,
};
use crate::sync::Locked;
use crystal_renderer::{Rect, ScrolledPixels};
use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::atomic::Ordering;
use std::time::Instant;

/// The `surface` of a per-surface object whose surface was destroyed: no
/// object has ID 0, so the object is inert and never matches a new surface
/// that reuses the old ID.
pub(super) const NO_SURFACE: u32 = 0;

/// Each surface's `wp_viewport` and `wp_linux_drm_syncobj_surface_v1`, so a
/// commit finds them without scanning every object. Bounded by the
/// client's objects.
#[derive(Default)]
pub(super) struct SurfaceIndex {
    pub(super) viewports: HashMap<u32, u32>,
    pub(super) syncobjs: HashMap<u32, u32>,
    pub(super) pending_opaque: HashMap<u32, Option<InputRegion>>,
    pub(super) opaque: HashMap<u32, InputRegion>,
    /// What `crystal_scroll_v1` said about each surface's next commit.
    pub(super) pending_scrolled: HashMap<u32, ScrolledPixels>,
    /// The surface now committing and what was said about it.
    pub(super) scrolled: Option<(u32, ScrolledPixels)>,
    /// The surfaces whose last commit scrolled.
    pub(super) scrolling: HashSet<u32>,
}

impl SurfaceIndex {
    /// Forgets `object` as `surface`'s viewport or syncobj surface.
    pub(super) fn remove(&mut self, surface: u32, object: u32) {
        for map in [&mut self.viewports, &mut self.syncobjs] {
            if map.get(&surface) == Some(&object) {
                map.remove(&surface);
            }
        }
    }

    /// `surface` was destroyed: its extension objects are inert.
    fn forget_surface(&mut self, surface: u32) {
        self.viewports.remove(&surface);
        self.syncobjs.remove(&surface);
        self.pending_opaque.remove(&surface);
        self.opaque.remove(&surface);
        self.pending_scrolled.remove(&surface);
        self.scrolling.remove(&surface);
    }
}

/// Makes the per-surface objects of destroyed `surface` inert, so a new
/// surface given the same ID inherits none of them: viewports, fractional
/// scales, syncobj surfaces, pointer constraints (ended first), shortcut
/// inhibitors, colour management surfaces and feedback, and input-method
/// popups.
fn detach_surface_objects(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext,
    surface: u32,
) -> io::Result<()> {
    super::constraints::deactivate(connection, objects, context, surface)?;
    context.surface_index.forget_surface(surface);
    let mut popups = Vec::new();
    for (&id, object) in objects.iter_mut() {
        match object {
            Object::Viewport { surface: s, .. }
            | Object::FractionalScale { surface: s }
            | Object::SyncobjSurface { surface: s, .. }
            | Object::KeyboardShortcutsInhibitor { surface: s }
            | Object::ColorSurface { surface: s }
            | Object::ColorFeedback { surface: s, .. }
                if *s == surface =>
            {
                *s = NO_SURFACE;
            }
            Object::LockedPointer {
                surface: s,
                lifetime,
                ..
            }
            | Object::ConfinedPointer {
                surface: s,
                lifetime,
                ..
            } if *s == surface => {
                *s = NO_SURFACE;
                *lifetime = super::ONESHOT_SPENT;
            }
            Object::InputPopup { surface: s } if *s == surface => {
                *s = NO_SURFACE;
                popups.push(id);
            }
            _ => {}
        }
    }
    if !popups.is_empty() {
        let mut hub = context.input.locked();
        for popup in popups {
            hub.ime.popup_gone(popup);
        }
    }
    Ok(())
}

pub(super) fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    message: Message,
    context: &mut ClientContext,
) -> io::Result<()> {
    let object = objects
        .get_mut(&message.sender_id)
        .ok_or_else(|| protocol_error("request for unknown object"))?;
    match object {
        Object::Compositor { version } => match message.opcode {
            0 => {
                let comp_version = *version;
                let id = read_new_id(&message.body, objects)?;
                objects.insert(
                    id,
                    Object::Surface {
                        attached: None,
                        role: None,
                        frame_callbacks: Vec::new(),
                        glass_regions: Vec::new(),
                        glass_dirty: false,
                        buffer_scale: 1,
                        pending_buffer_scale: 1,
                        damage: None,
                        surface_damage: None,
                        version: comp_version,
                    },
                );
                connection.register_interface(id, "wl_surface");
                if comp_version >= 6 {
                    // preferred_buffer_scale (op 2, int) + preferred_buffer_transform (op 3, uint)
                    let int_scale =
                        integer_output_scale(context.output_scale_120.load(Ordering::Acquire));
                    connection.send(id, 2, Arguments::new().int(int_scale))?;
                    connection.send(id, 3, Arguments::new().uint(0))?;
                }
            }
            1 => {
                let id = read_new_id(&message.body, objects)?;
                connection.register_interface(id, "wl_region");
                objects.insert(
                    id,
                    Object::Region {
                        rectangles: Vec::new(),
                    },
                );
            }
            // `release` (version 7).
            2 if *version >= 7 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid wl_compositor opcode")),
        },
        Object::Surface {
            attached,
            frame_callbacks,
            pending_buffer_scale,
            damage,
            surface_damage,
            version,
            ..
        } => match message.opcode {
            // Requests newer than the bound version do not exist for this
            // object, as libwayland refuses them.
            opcode if *version < surface_request_since(opcode) => {
                return Err(protocol_error(&format!(
                    "wl_surface request {opcode} needs version {}, bound {version}",
                    surface_request_since(opcode),
                )));
            }
            0 => {
                let id = message.sender_id;
                objects.remove(&id);
                context.toplevel_icons.remove(&id);
                context.surface_colors.remove(&id);
                context.pending_surface_colors.remove(&id);
                context.surface_alpha.remove(&id);
                context.pending_alpha.remove(&id);
                context.hints.surface_gone(id);
                if let Some(modifier) = context.alpha_modifiers.remove(&id)
                    && let Some(Object::AlphaModifierSurface { surface }) =
                        objects.get_mut(&modifier)
                {
                    *surface = None;
                }
                context.pending_input_regions.remove(&id);
                context.input_regions.remove(&id);
                // Its content updates can no longer be shown.
                let mut discarded = context.feedback_requests.remove(&id).unwrap_or_default();
                context.feedback_queue.retain(|&(feedback, surface, _)| {
                    if surface == id {
                        discarded.push(feedback);
                    }
                    surface != id
                });
                for feedback in discarded {
                    discard_feedback(connection, objects, feedback)?;
                }
                {
                    let output = unpack_size(context.output_size.load(Ordering::Acquire));
                    let now = Instant::now();
                    let mut surfaces = context.shared.locked();
                    let mut hub = context.input.locked();
                    surfaces.retain(|s| !(s.client_id == context.client_id && s.surface_id == id));
                    let reserved = (hub.reserved_top, hub.reserved_bottom);
                    if hub
                        .wm
                        .remove_window((context.client_id, id), output, reserved, now)
                    {
                        if hub.keyboard_focus == Some((context.client_id, id)) {
                            let next = hub.wm.focused();
                            set_keyboard_focus(&mut hub, next);
                        }
                        sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                    }
                    hub.idle_inhibitors
                        .retain(|&(c, _, s)| !(c == context.client_id && s == id));
                    hub.shortcut_inhibitors.remove(&(context.client_id, id));
                    hub.attention.remove(&(context.client_id, id));
                    if hub.pointer_focus == Some((context.client_id, id)) {
                        hub.pointer_focus = None;
                    }
                    if hub.pointer_lock == Some((context.client_id, id)) {
                        hub.pointer_lock = None;
                    }
                    if hub.keyboard_focus == Some((context.client_id, id)) {
                        let next = hub.wm.focused();
                        set_keyboard_focus(&mut hub, next);
                    }
                }
                if context.pointer_surface == Some(id) {
                    context.pointer_surface = None;
                }
                context.pending_offsets.remove(&id);
                context.surface_offsets.remove(&id);
                context.shell_positions.remove(&id);
                context.pending_transforms.remove(&id);
                context.buffer_transforms.remove(&id);
                super::fifo::surface_gone(connection, objects, context, id)?;
                super::foreign::surface_gone(context, id);
                detach_surface_objects(connection, objects, context, id)?;
                for object in objects.values_mut() {
                    if let Object::BackgroundEffect { surface }
                    | Object::ColorRepresentation { surface } = object
                        && *surface == Some(id)
                    {
                        *surface = None;
                    }
                }
                if let Some(callbacks) = context.pending_release_callbacks.remove(&id) {
                    super::commit::fire_release_callbacks(connection, objects, callbacks)?;
                }
                subsurface::drop_cached(connection, objects, context, id)?;
                subsurface::unstack(context, id, true);
                context.on_output.remove(&id);
                context.output_changes.retain(|&(surface, _)| surface != id);
                if context.cursor_images.remove(&id).is_some() {
                    let mut hub = context.input.locked();
                    if hub
                        .cursor_surface
                        .is_some_and(|(c, s, _)| c == context.client_id && s == id)
                    {
                        hub.cursor_surface = None;
                        hub.client_cursor = None;
                    }
                }
                // The id may be reused: nothing more may name it.
                with_a11y(context, |a11y, client| a11y.window_gone(client, id, false));
                context.a11y.changed.remove(&id);
                retire_dmabuf(context, id, None);
                let mut clipboard = context.clipboard.locked();
                if clipboard.drag.as_ref().is_some_and(|drag| {
                    drag.origin_client == context.client_id && drag.origin_surface == id
                }) {
                    cancel_drag(&mut clipboard);
                } else if let Some(drag) = clipboard.drag.as_mut()
                    && drag.origin_client == context.client_id
                    && drag.icon_surface == Some(id)
                {
                    drag.icon_surface = None;
                }
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let buffer = reader.uint()?;
                let offset = (reader.int()?, reader.int()?);
                // From version 5 the offset is set with `wl_surface.offset`.
                if *version >= 5 && offset != (0, 0) {
                    return Err(protocol_error_code(
                        error::SURFACE_INVALID_OFFSET,
                        "attach with a non-zero offset; use wl_surface.offset",
                    ));
                }
                *attached = Some((buffer != 0).then_some(buffer));
                if offset != (0, 0) {
                    add_pending_offset(context, message.sender_id, offset);
                }
            }
            2 | 9 => {
                let mut reader = Reader::new(&message.body);
                let (x, y) = (reader.int()?, reader.int()?);
                let (width, height) = (reader.int()?, reader.int()?);
                // Clamp absurd values (clients pass i32::MAX for "everything").
                let x0 = x.clamp(0, MAX_DAMAGE_EXTENT);
                let y0 = y.clamp(0, MAX_DAMAGE_EXTENT);
                let x1 = x.saturating_add(width).clamp(0, MAX_DAMAGE_EXTENT);
                let y1 = y.saturating_add(height).clamp(0, MAX_DAMAGE_EXTENT);
                if x1 > x0 && y1 > y0 {
                    let rect = Rect {
                        x: x0,
                        y: y0,
                        width: (x1 - x0) as u32,
                        height: (y1 - y0) as u32,
                    };
                    let target = if message.opcode == 2 {
                        surface_damage
                    } else {
                        damage
                    };
                    *target = Some(target.map_or(rect, |old| union_damage(old, rect)));
                }
            }
            3 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                if id == 0 {
                    return Err(protocol_error("invalid new object id"));
                }
                frame_callbacks.push(id);
                ensure_new_id(objects, id)?;
                connection.register_interface(id, "wl_callback");
                objects.insert(id, Object::Callback);
            }
            4 | 5 => {
                let region = Reader::new(&message.body).uint()?;
                let rectangles = match objects.get(&region) {
                    _ if region == 0 => None,
                    Some(Object::Region { rectangles }) => Some(InputRegion::from(&rectangles[..])),
                    _ => return Err(protocol_error("surface region is not a wl_region")),
                };
                if message.opcode == 5 {
                    context
                        .pending_input_regions
                        .insert(message.sender_id, rectangles);
                } else {
                    context
                        .surface_index
                        .pending_opaque
                        .insert(message.sender_id, rectangles);
                }
            }
            8 => {
                let scale = Reader::new(&message.body).int()?;
                if scale < 1 {
                    return Err(protocol_error_code(
                        error::SURFACE_INVALID_SCALE,
                        "invalid buffer scale",
                    ));
                }
                *pending_buffer_scale = scale as u32;
            }
            7 => {
                let transform = Reader::new(&message.body).int()?;
                if !(0..=7).contains(&transform) {
                    return Err(protocol_error_code(
                        error::SURFACE_INVALID_TRANSFORM,
                        "invalid buffer transform",
                    ));
                }
                context
                    .pending_transforms
                    .insert(message.sender_id, transform as u32);
            }
            10 => {
                let mut reader = Reader::new(&message.body);
                let offset = (reader.int()?, reader.int()?);
                add_pending_offset(context, message.sender_id, offset);
            }
            // `get_release` (version 7): a callback for when the buffer of
            // the next commit is no longer used.
            11 => {
                let id = Reader::new(&message.body).uint()?;
                ensure_new_id(objects, id)?;
                connection.register_interface(id, "wl_callback");
                objects.insert(id, Object::Callback);
                context
                    .pending_release_callbacks
                    .entry(message.sender_id)
                    .or_default()
                    .push(id);
            }
            6 => {
                let peers_before = peer_view(context, message.sender_id);
                subsurface::surface_commit(connection, objects, message.sender_id, context)?;
                if peer_view(context, message.sender_id) != peers_before {
                    context.wake_peers = true;
                }
            }
            _ => return Err(protocol_error("invalid wl_surface opcode")),
        },
        Object::Region { rectangles } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 | 2 => {
                let mut reader = Reader::new(&message.body);
                let x = reader.int()?;
                let y = reader.int()?;
                let width = reader.int()?;
                let height = reader.int()?;
                // Empty rectangles change nothing (Chromium sends them).
                if width <= 0 || height <= 0 {
                    return Ok(());
                }
                let rectangle = (x, y, width as u32, height as u32);
                if message.opcode == 1 {
                    rectangles.push(rectangle);
                } else {
                    *rectangles = subtract_rectangle(rectangles, rectangle);
                }
                if rectangles.len() > MAX_REGION_RECTANGLES {
                    // Too detailed to keep: the bounding box stands in (a
                    // larger input region only catches more clicks).
                    *rectangles = vec![bounding_box(rectangles)];
                }
            }
            _ => return Err(protocol_error("invalid wl_region opcode")),
        },
        _ => unreachable!("dispatch routes only these objects here"),
    }
    Ok(())
}

pub(super) type RegionRect = (i32, i32, u32, u32);

/// Most rectangles one `wl_region` keeps before it becomes its bounding box.
const MAX_REGION_RECTANGLES: usize = 256;

/// The version that added `wl_surface` request `opcode`.
fn surface_request_since(opcode: u16) -> u32 {
    match opcode {
        7 => 2,
        8 => 3,
        9 => 4,
        10 => 5,
        11 => 7,
        _ => 1,
    }
}

/// `rectangles` minus `cut`: each rectangle is split into the parts
/// above, below, left, and right of the cut.
pub(super) fn subtract_rectangle(rectangles: &[RegionRect], cut: RegionRect) -> Vec<RegionRect> {
    let edges = |(x, y, w, h): RegionRect| {
        (
            i64::from(x),
            i64::from(y),
            i64::from(x) + i64::from(w),
            i64::from(y) + i64::from(h),
        )
    };
    let (cx0, cy0, cx1, cy1) = edges(cut);
    let mut out = Vec::with_capacity(rectangles.len());
    for &rectangle in rectangles {
        let (x0, y0, x1, y1) = edges(rectangle);
        if x1 <= cx0 || cx1 <= x0 || y1 <= cy0 || cy1 <= y0 {
            out.push(rectangle);
            continue;
        }
        let mut piece = |left: i64, top: i64, right: i64, bottom: i64| {
            if right > left && bottom > top {
                out.push((
                    left as i32,
                    top as i32,
                    (right - left) as u32,
                    (bottom - top) as u32,
                ));
            }
        };
        let (my0, my1) = (y0.max(cy0), y1.min(cy1));
        piece(x0, y0, x1, my0);
        piece(x0, my1, x1, y1);
        piece(x0, my0, x0.max(cx0), my1);
        piece(x1.min(cx1), my0, x1, my1);
    }
    out
}

/// The smallest rectangle around all of `rectangles`.
fn bounding_box(rectangles: &[RegionRect]) -> RegionRect {
    let mut bounds: Option<(i64, i64, i64, i64)> = None;
    for &(x, y, w, h) in rectangles {
        let (x0, y0) = (i64::from(x), i64::from(y));
        let (x1, y1) = (x0 + i64::from(w), y0 + i64::from(h));
        bounds = Some(bounds.map_or((x0, y0, x1, y1), |(a, b, c, d)| {
            (a.min(x0), b.min(y0), c.max(x1), d.max(y1))
        }));
    }
    let (x0, y0, x1, y1) = bounds.unwrap_or_default();
    let clamp = |value: i64| value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let (left, top) = (clamp(x0), clamp(y0));
    (
        left,
        top,
        (x1 - i64::from(left)).clamp(0, i64::from(u32::MAX)) as u32,
        (y1 - i64::from(top)).clamp(0, i64::from(u32::MAX)) as u32,
    )
}

/// Adds `offset` to the surface's pending `wl_surface.attach`/`offset` move.
fn add_pending_offset(context: &mut ClientContext, surface: u32, offset: (i32, i32)) {
    let pending = context.pending_offsets.entry(surface).or_default();
    pending.0 = pending.0.saturating_add(offset.0);
    pending.1 = pending.1.saturating_add(offset.1);
}
