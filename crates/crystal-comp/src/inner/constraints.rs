//! `zwp_pointer_constraints_v1`: a locked pointer stays put, a confined
//! one stays in its region, and both take effect only while the pointer is
//! in their region over their surface and the client has the keyboard.

use super::{ClientContext, InputRegion, ONESHOT, ONESHOT_SPENT, Object, pointer_lock_allowed};
use crate::sync::Locked;
use crystal_renderer::Rect;
use crystal_wayland::{Arguments, Connection};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;

/// Rectangles kept from a constraint region.
const MAX_RECTANGLES: usize = 64;

/// A constraint's double-buffered state, applied by its surface's commit.
#[derive(Clone, Debug, Default)]
pub(super) struct ConstraintChange {
    /// `set_region`: `Some(None)` is the whole surface again.
    pub region: Option<Option<InputRegion>>,
    /// `zwp_locked_pointer_v1.set_cursor_position_hint`, surface-local.
    pub hint: Option<(f64, f64)>,
}

/// The pointer is confined to `rects`, from the window's `(x, y)`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Confinement {
    pub client: u64,
    pub surface: u32,
    pub rects: Arc<[Rect]>,
}

/// Whether surface-local `point` lies in `region` (`None`: everywhere).
fn region_contains(region: Option<&InputRegion>, (x, y): (f64, f64)) -> bool {
    region.is_none_or(|rects| {
        rects.iter().any(|&(rx, ry, width, height)| {
            x >= f64::from(rx)
                && y >= f64::from(ry)
                && x < f64::from(rx) + f64::from(width)
                && y < f64::from(ry) + f64::from(height)
        })
    })
}

/// Where the window's content starts in its surface (the window geometry
/// origin), and how big it is.
fn window_in_surface(context: &ClientContext<'_>, surface: u32) -> Option<Rect> {
    let (offset_x, offset_y) = context
        .surface_offsets
        .get(&surface)
        .copied()
        .unwrap_or((0, 0));
    let shared = context.shared.locked();
    let snapshot = shared
        .iter()
        .find(|s| s.client_id == context.client_id && s.surface_id == surface)?;
    Some(Rect {
        x: offset_x,
        y: offset_y,
        width: snapshot.width,
        height: snapshot.height,
    })
}

/// The confinement area of a constraint with `region` on `surface`: the
/// region within the window, from the window's `(x, y)`.
fn confinement_rects(
    context: &ClientContext<'_>,
    surface: u32,
    region: Option<&InputRegion>,
) -> Option<Arc<[Rect]>> {
    let window = window_in_surface(context, surface)?;
    let cut = |(x, y, width, height): (i32, i32, u32, u32)| {
        let left = x.max(window.x);
        let top = y.max(window.y);
        let right =
            (i64::from(x) + i64::from(width)).min(i64::from(window.x) + i64::from(window.width));
        let bottom =
            (i64::from(y) + i64::from(height)).min(i64::from(window.y) + i64::from(window.height));
        (right > i64::from(left) && bottom > i64::from(top)).then(|| Rect {
            x: left - window.x,
            y: top - window.y,
            width: (right - i64::from(left)) as u32,
            height: (bottom - i64::from(top)) as u32,
        })
    };
    let whole = [(window.x, window.y, window.width, window.height)];
    let rects: Vec<Rect> = match region {
        Some(rects) => rects
            .iter()
            .copied()
            .filter_map(cut)
            .take(MAX_RECTANGLES)
            .collect(),
        None => whole.into_iter().filter_map(cut).collect(),
    };
    // A region outside the window confines to nothing: the window then.
    if rects.is_empty() {
        return Some(Arc::from(
            &[Rect {
                x: 0,
                y: 0,
                width: window.width,
                height: window.height,
            }][..],
        ));
    }
    Some(Arc::from(rects))
}

/// Where the pointer is on `surface`, surface-local, when it is over it.
pub(super) fn pointer_at(context: &ClientContext<'_>, surface: u32) -> Option<(f64, f64)> {
    let window = window_in_surface(context, surface)?;
    let origin = {
        let shared = context.shared.locked();
        let snapshot = shared
            .iter()
            .find(|s| s.client_id == context.client_id && s.surface_id == surface)?;
        (snapshot.x, snapshot.y)
    };
    let hub = context.input.locked();
    (hub.pointer_focus == Some((context.client_id, surface))).then(|| {
        (
            hub.pointer_x - f64::from(origin.0) + f64::from(window.x),
            hub.pointer_y - f64::from(origin.1) + f64::from(window.y),
        )
    })
}

/// Activates the waiting constraints of `surface` (persistent ones, and
/// one-shot ones never active) when the pointer is at surface-local
/// `point` in their region and the client may constrain it.
pub(super) fn activate(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext<'_>,
    surface: u32,
    point: (f64, f64),
) -> io::Result<()> {
    if !pointer_lock_allowed(&context.input.locked(), context.client_id) {
        return Ok(());
    }
    let mut activated = Vec::new();
    let mut confinement = None;
    for (&id, object) in objects.iter_mut() {
        match object {
            Object::LockedPointer {
                surface: s,
                lifetime,
                active,
                region,
                ..
            } if *s == surface
                && !*active
                && *lifetime != ONESHOT_SPENT
                && region_contains(region.as_ref(), point) =>
            {
                *active = true;
                activated.push((id, true));
            }
            Object::ConfinedPointer {
                surface: s,
                lifetime,
                active,
                region,
                ..
            } if *s == surface
                && !*active
                && *lifetime != ONESHOT_SPENT
                && region_contains(region.as_ref(), point) =>
            {
                *active = true;
                confinement = Some(region.clone());
                activated.push((id, false));
            }
            _ => {}
        }
    }
    if activated.is_empty() {
        return Ok(());
    }
    let rects = confinement.map(|region| confinement_rects(context, surface, region.as_ref()));
    let mut hub = context.input.locked();
    if activated.iter().any(|&(_, lock)| lock) {
        hub.pointer_lock = Some((context.client_id, surface));
    }
    if let Some(Some(rects)) = rects {
        hub.pointer_confine = Some(Confinement {
            client: context.client_id,
            surface,
            rects,
        });
    }
    drop(hub);
    for (id, _) in activated {
        connection.send(id, 0, Arguments::new())?;
    }
    Ok(())
}

/// Whether `surface` has a constraint waiting for the pointer.
pub(super) fn waiting(objects: &HashMap<u32, Object>, surface: u32) -> bool {
    objects.values().any(|object| {
        matches!(
            object,
            Object::LockedPointer { surface: s, lifetime, active, .. }
                | Object::ConfinedPointer { surface: s, lifetime, active, .. }
                if *s == surface && !*active && *lifetime != ONESHOT_SPENT
        )
    })
}

/// Ends the active constraints on `surface`: a one-shot one is spent, a
/// persistent one waits for the pointer to come back. A lock that ends
/// puts the pointer where the client last said its cursor was.
pub(super) fn deactivate(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext<'_>,
    surface: u32,
) -> io::Result<()> {
    let mut deactivated = Vec::new();
    let mut warp = None;
    for (&id, object) in objects.iter_mut() {
        match object {
            Object::LockedPointer {
                surface: s,
                lifetime,
                active,
                hint,
                ..
            }
            | Object::ConfinedPointer {
                surface: s,
                lifetime,
                active,
                hint,
                ..
            } if *s == surface && *active => {
                *active = false;
                if *lifetime == ONESHOT {
                    *lifetime = ONESHOT_SPENT;
                }
                warp = warp.or(*hint);
                deactivated.push(id);
            }
            _ => {}
        }
    }
    release(context, surface, warp);
    for id in deactivated {
        connection.send(id, 1, Arguments::new())?;
    }
    Ok(())
}

/// Frees the pointer from `surface`'s constraints in the hub, and moves it
/// to surface-local `warp` when the lock had a cursor position hint.
pub(super) fn release(context: &ClientContext<'_>, surface: u32, warp: Option<(f64, f64)>) {
    let origin = warp.and_then(|_| {
        let window = window_in_surface(context, surface)?;
        let shared = context.shared.locked();
        let snapshot = shared
            .iter()
            .find(|s| s.client_id == context.client_id && s.surface_id == surface)?;
        Some((snapshot.x - window.x, snapshot.y - window.y))
    });
    let id = (context.client_id, surface);
    let mut hub = context.input.locked();
    if hub.pointer_lock == Some(id) {
        hub.pointer_lock = None;
        if let (Some((x, y)), Some((origin_x, origin_y))) = (warp, origin) {
            hub.pointer_warp = Some((f64::from(origin_x) + x, f64::from(origin_y) + y));
            drop(hub);
            context.bell.ring_compositor();
            hub = context.input.locked();
        }
    }
    if hub
        .pointer_confine
        .as_ref()
        .is_some_and(|confine| (confine.client, confine.surface) == id)
    {
        hub.pointer_confine = None;
    }
}

/// `wp_pointer_warp_v1.warp_pointer`: moves the pointer to `(x, y)` in
/// `surface` when it is the surface under the pointer, `serial` is the
/// client's last enter, and the point is in the window. Anything else is
/// ignored, as the protocol allows.
pub(super) fn warp(context: &ClientContext<'_>, surface: u32, x: f64, y: f64, serial: u32) {
    if context.last_pointer_enter_serial != Some(serial) {
        return;
    }
    let Some(window) = window_in_surface(context, surface) else {
        return;
    };
    let inside = x >= f64::from(window.x)
        && y >= f64::from(window.y)
        && x < f64::from(window.x + window.width as i32)
        && y < f64::from(window.y + window.height as i32);
    if !inside {
        return;
    }
    let origin = {
        let shared = context.shared.locked();
        shared
            .iter()
            .find(|s| s.client_id == context.client_id && s.surface_id == surface)
            .map(|s| (s.x - window.x, s.y - window.y))
    };
    let Some((origin_x, origin_y)) = origin else {
        return;
    };
    {
        let mut hub = context.input.locked();
        // A held pointer stays where the lock holds it.
        if hub.pointer_focus != Some((context.client_id, surface)) || hub.pointer_lock.is_some() {
            return;
        }
        hub.pointer_warp = Some((f64::from(origin_x) + x, f64::from(origin_y) + y));
    }
    context.bell.ring_compositor();
}

/// `surface` committed: its constraints take their new region and hint.
/// An active confinement follows the new region.
pub(super) fn commit(
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext<'_>,
    surface: u32,
) {
    let mut confined = None;
    for object in objects.values_mut() {
        let (Object::LockedPointer {
            surface: s,
            region,
            hint,
            pending,
            active,
            ..
        }
        | Object::ConfinedPointer {
            surface: s,
            region,
            hint,
            pending,
            active,
            ..
        }) = object
        else {
            continue;
        };
        if *s != surface {
            continue;
        }
        let change = std::mem::take(pending);
        if let Some(new_region) = change.region {
            *region = new_region;
        }
        if let Some(new_hint) = change.hint {
            *hint = Some(new_hint);
        }
        let active = *active;
        if active && let Object::ConfinedPointer { region, .. } = object {
            confined = Some(region.clone());
        }
    }
    // The window may also have changed size: the area is recomputed.
    if let Some(region) = confined
        && let Some(rects) = confinement_rects(context, surface, region.as_ref())
    {
        let mut hub = context.input.locked();
        if let Some(confine) = hub.pointer_confine.as_mut()
            && (confine.client, confine.surface) == (context.client_id, surface)
        {
            confine.rects = rects;
        }
    }
}

/// A `wl_region`'s rectangles as a constraint region.
pub(super) fn region_of(objects: &HashMap<u32, Object>, region: u32) -> Option<InputRegion> {
    match objects.get(&region) {
        Some(Object::Region { rectangles }) => Some(InputRegion::from(&rectangles[..])),
        _ => None,
    }
}
