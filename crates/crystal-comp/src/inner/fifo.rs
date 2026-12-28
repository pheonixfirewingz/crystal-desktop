//! `wp_fifo_v1` and `wp_commit_timing_v1`: content updates that are not
//! ready yet wait in a short per-surface queue, in order, until the
//! refresh cycle after a FIFO barrier passes or their target time comes.
//!
//! The queue holds what a commit set (its [`SurfaceState`]) and applies it
//! later exactly as a commit would. A client that commits faster than the
//! display runs out of buffers, since queued ones are not released, and
//! blocks: that is the throttling FIFO presentation asks for, with no
//! timer. Only a commit-timing target arms one, for its real deadline.

use super::subsurface::{self, SurfaceState};
use super::{ClientContext, Object, error, protocol_error, protocol_error_code};
use crate::sync::Locked;
use crystal_wayland::{Connection, Reader};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// Most updates one surface queues. A further commit applies the oldest at
/// once, which the protocol allows for the client's forward progress.
const MAX_QUEUED: usize = 4;

/// What the next commit of a surface waits for, and the barrier it sets.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(super) struct Constraints {
    pub set_barrier: bool,
    pub wait_barrier: bool,
    /// The earliest time it may be shown, on the monotonic clock.
    pub not_before: Option<Duration>,
}

pub(super) struct Queued {
    state: SurfaceState,
    constraints: Constraints,
}

/// The fifo and commit-timing state of one client.
#[derive(Default)]
pub(super) struct Fifo {
    pending: HashMap<u32, Constraints>,
    /// Surfaces with a barrier: the frame count when it was set. It clears
    /// once a later frame is drawn.
    barriers: HashMap<u32, u64>,
    queues: HashMap<u32, VecDeque<Queued>>,
}

impl Fifo {
    fn barrier_up(&self, surface: u32, presented: u64) -> bool {
        self.barriers
            .get(&surface)
            .is_some_and(|&set| presented <= set)
    }

    fn ready(&self, surface: u32, update: &Constraints, presented: u64, now: Duration) -> bool {
        !(update.wait_barrier && self.barrier_up(surface, presented))
            && update.not_before.is_none_or(|at| at <= now)
    }

    /// Whether a queued update waits for a frame to be drawn.
    pub(super) fn waits_for_frame(&self) -> bool {
        self.queues.iter().any(|(_, queue)| {
            queue
                .front()
                .is_some_and(|update| update.constraints.wait_barrier)
        })
    }

    /// Whether a frame drawn since let a queued update go.
    pub(super) fn frame_ready(&self, presented: u64) -> bool {
        self.queues.iter().any(|(&surface, queue)| {
            queue.front().is_some_and(|update| {
                update.constraints.wait_barrier && !self.barrier_up(surface, presented)
            })
        })
    }

    /// When the first update waiting for its time may go. A time too far
    /// off to represent is never.
    pub(super) fn deadline(&self) -> Option<Instant> {
        let at = self
            .queues
            .values()
            .filter_map(|queue| queue.front()?.constraints.not_before)
            .min()?;
        Instant::now().checked_add(at.saturating_sub(crystal_sys::time::monotonic()))
    }
}

/// `wp_fifo_v1.set_barrier` (`wait` false) or `wait_barrier`.
pub(super) fn barrier(
    context: &mut ClientContext<'_>,
    surface: Option<u32>,
    wait: bool,
) -> io::Result<()> {
    let Some(surface) = surface else {
        return Err(protocol_error_code(
            error::FIFO_SURFACE_DESTROYED,
            "surface_destroyed: the fifo's surface is gone",
        ));
    };
    let pending = context.fifo.pending.entry(surface).or_default();
    if wait {
        pending.wait_barrier = true;
    } else {
        pending.set_barrier = true;
    }
    Ok(())
}

/// `wp_commit_timer_v1.set_timestamp`.
pub(super) fn set_timestamp(
    context: &mut ClientContext<'_>,
    surface: Option<u32>,
    body: &[u8],
) -> io::Result<()> {
    let Some(surface) = surface else {
        return Err(protocol_error_code(
            error::COMMIT_TIMER_SURFACE_DESTROYED,
            "surface_destroyed: the timer's surface is gone",
        ));
    };
    let mut reader = Reader::new(body);
    let seconds = (u64::from(reader.uint()?) << 32) | u64::from(reader.uint()?);
    let nanos = reader.uint()?;
    if nanos >= 1_000_000_000 {
        return Err(protocol_error_code(
            error::COMMIT_TIMER_INVALID_TIMESTAMP,
            "invalid_timestamp: tv_nsec out of range",
        ));
    }
    let pending = context.fifo.pending.entry(surface).or_default();
    if pending.not_before.is_some() {
        return Err(protocol_error_code(
            error::COMMIT_TIMER_TIMESTAMP_EXISTS,
            "timestamp_exists: one timestamp per commit",
        ));
    }
    pending.not_before = Some(Duration::new(seconds, nanos));
    Ok(())
}

/// The constraints of `surface`'s commit, taken from what is pending. A
/// synchronized subsurface ignores them: its parent paces it.
pub(super) fn take(context: &mut ClientContext<'_>, surface: u32) -> Constraints {
    context.fifo.pending.remove(&surface).unwrap_or_default()
}

/// Whether a commit with `constraints` must wait behind the queue, or for
/// its own constraints.
pub(super) fn must_queue(
    context: &ClientContext<'_>,
    surface: u32,
    constraints: &Constraints,
) -> bool {
    if context
        .fifo
        .queues
        .get(&surface)
        .is_some_and(|queue| !queue.is_empty())
    {
        return true;
    }
    let presented = context.presentation.load(Ordering::Acquire);
    !context.fifo.ready(
        surface,
        constraints,
        presented,
        crystal_sys::time::monotonic(),
    )
}

/// Queues `state`. A full queue applies its oldest update first.
pub(super) fn queue(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    surface: u32,
    state: SurfaceState,
    constraints: Constraints,
) -> io::Result<()> {
    let full = context
        .fifo
        .queues
        .get(&surface)
        .is_some_and(|queue| queue.len() >= MAX_QUEUED);
    if full
        && let Some(oldest) = context
            .fifo
            .queues
            .get_mut(&surface)
            .and_then(VecDeque::pop_front)
    {
        apply(connection, objects, context, surface, oldest)?;
    }
    context
        .fifo
        .queues
        .entry(surface)
        .or_default()
        .push_back(Queued { state, constraints });
    // A barrier on content that drew nothing still clears with a frame.
    if constraints.wait_barrier {
        request_frame(context, surface);
    }
    Ok(())
}

/// A commit's state was applied: its barrier goes up.
pub(super) fn applied(context: &mut ClientContext<'_>, surface: u32, constraints: &Constraints) {
    if constraints.set_barrier {
        let presented = context.presentation.load(Ordering::Acquire);
        context.fifo.barriers.insert(surface, presented);
    } else if let Some(&set) = context.fifo.barriers.get(&surface)
        && context.presentation.load(Ordering::Acquire) > set
    {
        context.fifo.barriers.remove(&surface);
    }
}

/// Applies the queued updates that are ready, in order per surface.
pub(super) fn drain(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    if context.fifo.queues.is_empty() {
        return Ok(());
    }
    let mut surfaces: Vec<u32> = context.fifo.queues.keys().copied().collect();
    surfaces.sort_unstable();
    for surface in surfaces {
        loop {
            let presented = context.presentation.load(Ordering::Acquire);
            let now = crystal_sys::time::monotonic();
            let Some(queue) = context.fifo.queues.get(&surface) else {
                break;
            };
            let Some(front) = queue.front() else {
                context.fifo.queues.remove(&surface);
                break;
            };
            if !context
                .fifo
                .ready(surface, &front.constraints, presented, now)
            {
                if front.constraints.wait_barrier {
                    request_frame(context, surface);
                }
                break;
            }
            let Some(update) = context
                .fifo
                .queues
                .get_mut(&surface)
                .and_then(VecDeque::pop_front)
            else {
                break;
            };
            apply(connection, objects, context, surface, update)?;
        }
    }
    Ok(())
}

fn apply(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    surface: u32,
    update: Queued,
) -> io::Result<()> {
    // What the client set since stays pending for its next commit.
    let newer = subsurface::take_pending(objects, context, surface);
    subsurface::put_pending(objects, context, surface, update.state);
    subsurface::apply_unqueued(connection, objects, surface, context)?;
    applied(context, surface, &update.constraints);
    subsurface::put_pending(objects, context, surface, newer);
    // Outside a request, nothing else says the content changed.
    if std::mem::take(&mut context.wake_peers) {
        context.bell.ring_others(context.client_id);
    } else {
        context.bell.ring_compositor();
    }
    Ok(())
}

/// Asks the compositor for a frame, as frame callbacks do, so a barrier on
/// a shown surface clears even when nothing on screen changed. A hidden
/// surface waits for a real frame, so its app sleeps.
fn request_frame(context: &ClientContext<'_>, surface: u32) {
    const MAX_FRAME_SURFACES: usize = 256;
    let mut wanted = context.bell.frame_surfaces.locked();
    if wanted.len() < MAX_FRAME_SURFACES {
        wanted.insert((context.client_id, surface));
    }
    drop(wanted);
    if !context.bell.frame_wanted.swap(true, Ordering::AcqRel) {
        context.bell.ring_compositor();
    }
}

/// `surface` is gone: its queued updates are dropped, their buffers
/// handed back.
pub(super) fn surface_gone(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    surface: u32,
) -> io::Result<()> {
    context.fifo.pending.remove(&surface);
    context.fifo.barriers.remove(&surface);
    for update in context.fifo.queues.remove(&surface).unwrap_or_default() {
        subsurface::discard(connection, objects, context, update.state)?;
    }
    for object in objects.values_mut() {
        if let Object::Fifo { surface: target } | Object::CommitTimer { surface: target } = object
            && *target == Some(surface)
        {
            *target = None;
        }
    }
    Ok(())
}

/// `get_fifo` / `get_timer`: one of each per surface.
pub(super) fn ensure_unique(
    objects: &HashMap<u32, Object>,
    surface: u32,
    timer: bool,
) -> io::Result<()> {
    if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
        return Err(protocol_error(
            "fifo or commit timer target is not a surface",
        ));
    }
    let taken = objects.values().any(|object| match object {
        Object::Fifo { surface: target } if !timer => *target == Some(surface),
        Object::CommitTimer { surface: target } if timer => *target == Some(surface),
        _ => false,
    });
    if taken {
        return Err(protocol_error_code(
            error::FIFO_OR_TIMER_EXISTS,
            if timer {
                "commit_timer_exists: the surface already has a commit timer"
            } else {
                "already_exists: the surface already has a fifo"
            },
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_time_past_what_instant_holds_is_never() {
        let mut fifo = Fifo::default();
        let update = Queued {
            state: SurfaceState::default(),
            constraints: Constraints {
                not_before: Some(Duration::new(u64::MAX, 999_999_999)),
                ..Constraints::default()
            },
        };
        fifo.queues.insert(1, VecDeque::from([update]));
        assert_eq!(fifo.deadline(), None);
    }
}
