//! `wl_subsurface` state: a synchronized subsurface's commits wait in a
//! cache until its parent's state is applied, positions and stacking
//! changes wait for the parent's commit, and siblings stack above or
//! below their parent.

use super::buffer::union_damage;
use super::commit::{commit_surface, place_subsurfaces};
use super::fifo;
use super::input::subsurface_root;
use super::{
    ClientContext, InputRegion, Object, SurfaceRole, SurfaceSnapshot, discard_feedback, error,
    protocol_error_code, unmap_surface,
};
use crate::desktop::{ContentType, SurfaceColor};
use crate::sync::Locked;
use crystal_renderer::Rect;
use crystal_wayland::{Arguments, Connection};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;

/// Deepest subsurface tree walked.
const MAX_DEPTH: u32 = 8;

type SyncPoint = (u32, Arc<crystal_sys::drm::SyncobjTimeline>, u64);

/// A surface's double-buffered state: what its requests set for the next
/// commit, or what a synchronized subsurface committed and its parent
/// has not yet applied.
#[derive(Default)]
pub(super) struct SurfaceState {
    attached: Option<Option<u32>>,
    buffer_scale: u32,
    damage: Option<Rect>,
    surface_damage: Option<Rect>,
    frame_callbacks: Vec<u32>,
    acquire: Option<SyncPoint>,
    release: Option<SyncPoint>,
    color: Option<Option<SurfaceColor>>,
    alpha: Option<u32>,
    input_region: Option<Option<InputRegion>>,
    opaque_region: Option<Option<InputRegion>>,
    feedback: Option<Vec<u32>>,
    offset: Option<(i32, i32)>,
    transform: Option<u32>,
    release_callbacks: Vec<u32>,
    hints: (Option<ContentType>, Option<bool>),
}

/// `wl_surface.commit`: a synchronized subsurface caches its state;
/// any other surface applies it, then its children's cached state.
pub(super) fn surface_commit(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    surface: u32,
    context: &mut ClientContext,
) -> io::Result<()> {
    let constraints = fifo::take(context, surface);
    let scrolled = context.surface_index.pending_scrolled.remove(&surface);
    if synchronized(objects, surface) {
        let pending = take_pending(objects, context, surface);
        let cached = match context.cached_commits.remove(&surface) {
            Some(mut cached) => {
                merge(connection, objects, context, &mut cached, pending)?;
                cached
            }
            None => pending,
        };
        context.cached_commits.insert(surface, cached);
        return Ok(());
    }
    if fifo::must_queue(context, surface, &constraints) {
        let pending = take_pending(objects, context, surface);
        return fifo::queue(connection, objects, context, surface, pending, constraints);
    }
    // Only true of the commit right before, not of one still cached.
    context.surface_index.scrolled = scrolled
        .filter(|_| !context.cached_commits.contains_key(&surface))
        .map(|scrolled| (surface, scrolled));
    let applied = apply_unqueued(connection, objects, surface, context);
    context.surface_index.scrolled = None;
    applied?;
    fifo::applied(context, surface, &constraints);
    Ok(())
}

/// Applies the pending state of a surface that is not synchronized.
pub(super) fn apply_unqueued(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    surface: u32,
    context: &mut ClientContext,
) -> io::Result<()> {
    // A desynchronized commit adds its state to what was cached and
    // applies the whole.
    if let Some(mut cached) = context.cached_commits.remove(&surface) {
        let pending = take_pending(objects, context, surface);
        merge(connection, objects, context, &mut cached, pending)?;
        put_pending(objects, context, surface, cached);
    }
    apply_commit(connection, objects, surface, context, 0)
}

/// Applies `surface`'s pending state, then that of its subsurfaces: their
/// positions and stacking, and the commits their synchronized ones cached.
fn apply_commit(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    surface: u32,
    context: &mut ClientContext,
    depth: u32,
) -> io::Result<()> {
    let restacked = match context.pending_stacks.remove(&surface) {
        Some(stack) => {
            context.subsurface_stacks.insert(surface, stack);
            true
        }
        None => false,
    };
    let mut children = Vec::new();
    let mut moved = false;
    for object in objects.values_mut() {
        if let Object::Subsurface {
            surface: child,
            parent,
            x,
            y,
            pending_position,
            ..
        } = object
            && *parent == surface
        {
            if let Some((new_x, new_y)) = pending_position.take() {
                moved |= (*x, *y) != (new_x, new_y);
                (*x, *y) = (new_x, new_y);
            }
            children.push(*child);
        }
    }
    commit_surface(connection, objects, surface, context)?;
    for child in children {
        let Some(cached) = context.cached_commits.remove(&child) else {
            continue;
        };
        if depth >= MAX_DEPTH {
            continue;
        }
        // The cached state is applied; what the client has set since
        // stays pending.
        let newer = take_pending(objects, context, child);
        put_pending(objects, context, child, cached);
        apply_commit(connection, objects, child, context, depth + 1)?;
        put_pending(objects, context, child, newer);
    }
    if moved || restacked {
        let root = subsurface_root(objects, surface).unwrap_or(surface);
        let mut surfaces = context.shared.locked();
        if moved {
            place_subsurfaces(
                objects,
                &context.surface_offsets,
                context.client_id,
                &mut surfaces,
                surface,
                0,
            );
        }
        restack(
            &context.subsurface_stacks,
            context.client_id,
            &mut surfaces,
            root,
        );
    }
    Ok(())
}

/// Whether `surface` is a subsurface whose commits wait for its parent:
/// it is synchronized, or one of its ancestors is.
fn synchronized(objects: &HashMap<u32, Object>, mut surface: u32) -> bool {
    for _ in 0..=MAX_DEPTH {
        let Some(Object::Surface {
            role: Some(SurfaceRole::Subsurface(id)),
            ..
        }) = objects.get(&surface)
        else {
            return false;
        };
        let Some(&Object::Subsurface {
            parent,
            synchronized,
            ..
        }) = objects.get(id)
        else {
            return false;
        };
        if synchronized {
            return true;
        }
        surface = parent;
    }
    false
}

pub(super) fn take_pending(
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext,
    surface: u32,
) -> SurfaceState {
    let mut state = SurfaceState {
        buffer_scale: 1,
        ..SurfaceState::default()
    };
    if let Some(Object::Surface {
        attached,
        frame_callbacks,
        pending_buffer_scale,
        damage,
        surface_damage,
        ..
    }) = objects.get_mut(&surface)
    {
        state.attached = attached.take();
        state.buffer_scale = *pending_buffer_scale;
        state.damage = damage.take();
        state.surface_damage = surface_damage.take();
        state.frame_callbacks = std::mem::take(frame_callbacks);
    }
    if let Some(&syncobj) = context.surface_index.syncobjs.get(&surface)
        && let Some(Object::SyncobjSurface {
            acquire, release, ..
        }) = objects.get_mut(&syncobj)
    {
        state.acquire = acquire.take();
        state.release = release.take();
    }
    state.color = context.pending_surface_colors.remove(&surface);
    state.alpha = context.pending_alpha.remove(&surface);
    state.input_region = context.pending_input_regions.remove(&surface);
    state.opaque_region = context.surface_index.pending_opaque.remove(&surface);
    state.feedback = context.feedback_requests.remove(&surface);
    state.offset = context.pending_offsets.remove(&surface);
    state.transform = context.pending_transforms.remove(&surface);
    state.release_callbacks = context
        .pending_release_callbacks
        .remove(&surface)
        .unwrap_or_default();
    state.hints = context.hints.take_pending(surface);
    state
}

pub(super) fn put_pending(
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext,
    surface: u32,
    state: SurfaceState,
) {
    if let Some(Object::Surface {
        attached,
        frame_callbacks,
        pending_buffer_scale,
        damage,
        surface_damage,
        ..
    }) = objects.get_mut(&surface)
    {
        *attached = state.attached;
        *pending_buffer_scale = state.buffer_scale;
        *damage = state.damage;
        *surface_damage = state.surface_damage;
        *frame_callbacks = state.frame_callbacks;
    }
    if let Some(&syncobj) = context.surface_index.syncobjs.get(&surface)
        && let Some(Object::SyncobjSurface {
            acquire, release, ..
        }) = objects.get_mut(&syncobj)
    {
        *acquire = state.acquire.clone();
        *release = state.release.clone();
    }
    if let Some(color) = state.color {
        context.pending_surface_colors.insert(surface, color);
    }
    if let Some(alpha) = state.alpha {
        context.pending_alpha.insert(surface, alpha);
    }
    if let Some(region) = state.input_region {
        context.pending_input_regions.insert(surface, region);
    }
    if let Some(region) = state.opaque_region {
        context.surface_index.pending_opaque.insert(surface, region);
    }
    if let Some(feedback) = state.feedback {
        context.feedback_requests.insert(surface, feedback);
    }
    if let Some(offset) = state.offset {
        context.pending_offsets.insert(surface, offset);
    }
    if let Some(transform) = state.transform {
        context.pending_transforms.insert(surface, transform);
    }
    if !state.release_callbacks.is_empty() {
        context
            .pending_release_callbacks
            .insert(surface, state.release_callbacks);
    }
    context.hints.restore_pending(surface, state.hints);
}

/// Adds a later commit's state to `cached`. A buffer it replaces is never
/// shown, so it goes back to the client now.
fn merge(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext,
    cached: &mut SurfaceState,
    newer: SurfaceState,
) -> io::Result<()> {
    if let Some(next) = newer.attached {
        if let Some(Some(old)) = cached.attached
            && Some(old) != next
        {
            release_unshown(connection, objects, context, old, cached.release.take())?;
        }
        // The replaced buffer is free: so say its release callbacks.
        let replaced = std::mem::take(&mut cached.release_callbacks);
        super::commit::fire_release_callbacks(connection, objects, replaced)?;
        cached.attached = Some(next);
        cached.acquire = newer.acquire;
        cached.release = newer.release;
    } else if newer.acquire.is_some() || newer.release.is_some() {
        cached.acquire = newer.acquire;
        cached.release = newer.release;
    }
    cached.buffer_scale = newer.buffer_scale;
    cached.damage = union(cached.damage, newer.damage);
    cached.surface_damage = union(cached.surface_damage, newer.surface_damage);
    cached.frame_callbacks.extend(newer.frame_callbacks);
    cached.color = newer.color.or(cached.color.take());
    cached.alpha = newer.alpha.or(cached.alpha);
    cached.input_region = newer.input_region.or(cached.input_region.take());
    cached.opaque_region = newer.opaque_region.or(cached.opaque_region.take());
    if let Some(feedback) = newer.feedback {
        // The update the older feedback asked about is never shown.
        for old in cached.feedback.replace(feedback).unwrap_or_default() {
            discard_feedback(connection, objects, old)?;
        }
    }
    cached.offset = match (cached.offset, newer.offset) {
        (Some(a), Some(b)) => Some((a.0.saturating_add(b.0), a.1.saturating_add(b.1))),
        (a, b) => b.or(a),
    };
    cached.transform = newer.transform.or(cached.transform);
    cached.release_callbacks.extend(newer.release_callbacks);
    cached.hints = (
        newer.hints.0.or(cached.hints.0),
        newer.hints.1.or(cached.hints.1),
    );
    Ok(())
}

fn union(a: Option<Rect>, b: Option<Rect>) -> Option<Rect> {
    match (a, b) {
        (Some(a), Some(b)) => Some(union_damage(a, b)),
        (a, b) => a.or(b),
    }
}

/// Hands back a committed buffer the compositor never showed.
fn release_unshown(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    context: &mut ClientContext,
    buffer: u32,
    release: Option<SyncPoint>,
) -> io::Result<()> {
    match objects.get(&buffer) {
        // Released with the next batch of events (generation 0 has
        // always retired); an explicit-sync buffer gets its point signalled.
        Some(Object::DmabufBuffer(_)) => {
            context.pending_releases.push((
                buffer,
                0,
                release.map(|(_, timeline, point)| (timeline, point)),
            ));
        }
        Some(Object::Buffer(_) | Object::SinglePixelBuffer { .. }) => {
            connection.send(buffer, 0, Arguments::new())?;
        }
        _ => {}
    }
    Ok(())
}

/// Forgets what `surface` cached, handing its buffer back: the surface is
/// no longer a subsurface, or is gone.
pub(super) fn drop_cached(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext,
    surface: u32,
) -> io::Result<()> {
    let Some(cached) = context.cached_commits.remove(&surface) else {
        return Ok(());
    };
    discard(connection, objects, context, cached)
}

/// Drops a state that will never be applied, handing its buffer back.
pub(super) fn discard(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext,
    cached: SurfaceState,
) -> io::Result<()> {
    if let Some(Some(buffer)) = cached.attached {
        release_unshown(connection, objects, context, buffer, cached.release)?;
    }
    for feedback in cached.feedback.unwrap_or_default() {
        discard_feedback(connection, objects, feedback)?;
    }
    super::commit::fire_release_callbacks(connection, objects, cached.release_callbacks)?;
    // Frame callbacks of a state never shown still fire with the next
    // events, like those of a commit that changes nothing.
    let now = context
        .presentation
        .load(std::sync::atomic::Ordering::Acquire);
    context.pending_callbacks.extend(
        cached
            .frame_callbacks
            .into_iter()
            .map(|callback| (callback, now)),
    );
    Ok(())
}

/// `wl_subcompositor.get_subsurface`: the new subsurface starts on top of
/// its parent and siblings.
pub(super) fn stack_new_child(context: &mut ClientContext, parent: u32, child: u32) {
    let push = |stack: &mut Vec<u32>| {
        stack.retain(|&entry| entry != child);
        stack.push(child);
    };
    push(
        context
            .subsurface_stacks
            .entry(parent)
            .or_insert_with(|| vec![parent]),
    );
    if let Some(stack) = context.pending_stacks.get_mut(&parent) {
        push(stack);
    }
}

/// `wl_subsurface.place_above` (`above`) or `place_below`: `child` moves
/// next to `sibling` (its parent or another child of it) when the parent
/// next commits.
pub(super) fn restack_child(
    context: &mut ClientContext,
    parent: u32,
    child: u32,
    sibling: u32,
    above: bool,
) -> io::Result<()> {
    if sibling == child {
        return Err(protocol_error_code(
            error::SUBSURFACE_BAD_SURFACE,
            "subsurface cannot be placed next to itself",
        ));
    }
    let current = context.subsurface_stacks.get(&parent);
    let stack = context
        .pending_stacks
        .entry(parent)
        .or_insert_with(|| current.cloned().unwrap_or_else(|| vec![parent, child]));
    stack.retain(|&entry| entry != child);
    let Some(index) = stack.iter().position(|&entry| entry == sibling) else {
        return Err(protocol_error_code(
            error::SUBSURFACE_BAD_SURFACE,
            "subsurface sibling is neither the parent nor a sibling",
        ));
    };
    stack.insert(if above { index + 1 } else { index }, child);
    Ok(())
}

/// `surface` is no longer a subsurface (or no longer exists): it leaves
/// its parent's stack, and its own children's order is forgotten.
pub(super) fn unstack(context: &mut ClientContext, surface: u32, children_too: bool) {
    for stacks in [&mut context.subsurface_stacks, &mut context.pending_stacks] {
        if children_too {
            stacks.remove(&surface);
        }
        for (&parent, stack) in stacks.iter_mut() {
            if parent != surface {
                stack.retain(|&entry| entry != surface);
            }
        }
    }
}

/// `wl_subsurface.destroy`: the surface is unmapped at once and what it
/// cached is dropped.
pub(super) fn end_subsurface(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext,
    surface: u32,
) -> io::Result<()> {
    drop_cached(connection, objects, context, surface)?;
    unstack(context, surface, false);
    unmap_surface(context, surface);
    Ok(())
}

/// Orders the subsurfaces of the tree at `root` by their stacks: each
/// one's anchor gets its place counted from the root (negative: below).
pub(super) fn restack(
    stacks: &HashMap<u32, Vec<u32>>,
    client: u64,
    surfaces: &mut [SurfaceSnapshot],
    root: u32,
) {
    let mut order = Vec::new();
    flatten(stacks, root, &mut order, 0);
    let base = order.iter().position(|&entry| entry == root).unwrap_or(0);
    for (index, &surface) in order.iter().enumerate() {
        if surface == root {
            continue;
        }
        if let Some(anchor) = surfaces
            .iter_mut()
            .find(|snapshot| snapshot.client_id == client && snapshot.surface_id == surface)
            .and_then(|snapshot| snapshot.anchor.as_mut())
        {
            anchor.z = index as i32 - base as i32;
        }
    }
}

fn flatten(stacks: &HashMap<u32, Vec<u32>>, surface: u32, out: &mut Vec<u32>, depth: u32) {
    match stacks.get(&surface) {
        Some(stack) if depth < MAX_DEPTH => {
            for &entry in stack {
                if entry == surface {
                    out.push(surface);
                } else if !out.contains(&entry) {
                    flatten(stacks, entry, out, depth + 1);
                }
            }
        }
        _ => out.push(surface),
    }
}
