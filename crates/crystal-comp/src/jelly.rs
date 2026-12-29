//! Elastic spring physics for desktop "jelly windows".
//!
//! When enabled in desktop mode (`jelly_windows = true` with motion on),
//! moving a window injects an impulse into an underdamped spring-damper for
//! that window. The compositor renders the window in horizontal strips curved
//! around the grab row, then settles back to its rectangular frame and drops
//! the spring so an idle desktop makes zero wakeups.

use crate::wm::WindowId;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Spring stiffness (s⁻²): ~2.5 Hz natural frequency for a snappy wobble.
const STIFFNESS: f32 = 240.0;
/// Viscous damping (s⁻¹): damping ratio ~0.45 gives 2–3 oscillations before
/// settling in roughly half a second.
const DAMPING: f32 = 14.0;
/// Maximum horizontal trailing lag in logical pixels.
const MAX_OFFSET_X: f32 = 48.0;
/// Maximum vertical trailing lag in logical pixels.
const MAX_OFFSET_Y: f32 = 24.0;
/// Fraction of horizontal movement transferred into spring lag.
const IMPULSE_SCALE_X: f32 = 0.65;
/// Fraction of vertical movement transferred into spring lag.
const IMPULSE_SCALE_Y: f32 = 0.35;
/// Fixed physics substep (240 Hz) for refresh-rate-independent stability.
const SUBSTEP_SECS: f32 = 1.0 / 240.0;
/// Maximum elapsed time integrated in a single tick.
const MAX_DT_SECS: f32 = 0.05;
/// Displacement below which a spring is considered settled (logical pixels).
const SETTLE_OFFSET: f32 = 0.25;
/// Velocity below which a spring is considered settled (logical px/s).
const SETTLE_VEL: f32 = 2.0;
/// Hard ceiling on how long a spring may run without new motion.
const MAX_SETTLE_TIME: Duration = Duration::from_secs(2);
/// Upper bound on tracked window springs.
const MAX_SPRINGS: usize = 64;
/// Fixed-point scale for [`JellyWarp`] offsets (1/16 px).
const Q4_SCALE: f32 = 16.0;

/// Instantaneous elastic deformation of a moving desktop window.
///
/// Offsets are stored in 1/16-pixel fixed point so [`SurfaceSnapshot`](crate::inner::SurfaceSnapshot)
/// and [`DecorationMetadata`](crate::desktop::DecorationMetadata) keep exact `Eq`
/// comparison for damage diffing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JellyWarp {
    /// Horizontal trailing lag of the edge farthest from the grab row, in 1/16 px.
    pub offset_x_q4: i16,
    /// Vertical trailing lag of the edge farthest from the grab row, in 1/16 px.
    pub offset_y_q4: i16,
    /// Normalized vertical grab row (`0` = top edge, `255` = bottom edge).
    pub grab_v_q8: u8,
}

impl JellyWarp {
    /// No deformation.
    pub const NONE: Self = Self {
        offset_x_q4: 0,
        offset_y_q4: 0,
        grab_v_q8: 0,
    };

    /// Builds a warp from logical pixel offsets and a normalized grab row in `0.0..=1.0`.
    #[must_use]
    pub fn new(offset_x: f32, offset_y: f32, grab_v: f32) -> Self {
        let qx = (offset_x * Q4_SCALE)
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
        let qy = (offset_y * Q4_SCALE)
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16;
        if qx == 0 && qy == 0 {
            return Self::NONE;
        }
        Self {
            offset_x_q4: qx,
            offset_y_q4: qy,
            grab_v_q8: (grab_v.clamp(0.0, 1.0) * 255.0).round() as u8,
        }
    }

    /// Whether this warp visibly deforms the window.
    #[must_use]
    pub const fn is_active(self) -> bool {
        self.offset_x_q4 != 0 || self.offset_y_q4 != 0
    }

    /// Scales logical-pixel offsets to physical pixels for `scale_120` (`120` = 1.0×).
    #[must_use]
    pub fn scaled(self, scale_120: u32) -> Self {
        if !self.is_active() || scale_120 <= 120 {
            return self;
        }
        let scale = |q4: i16| -> i16 {
            let scaled =
                (i64::from(q4) * i64::from(scale_120) + if q4 >= 0 { 60 } else { -60 }) / 120;
            scaled.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16
        };
        Self {
            offset_x_q4: scale(self.offset_x_q4),
            offset_y_q4: scale(self.offset_y_q4),
            grab_v_q8: self.grab_v_q8,
        }
    }

    /// Horizontal offset in pixels (floating point).
    #[must_use]
    pub fn offset_x(self) -> f32 {
        f32::from(self.offset_x_q4) / Q4_SCALE
    }

    /// Vertical offset in pixels (floating point).
    #[must_use]
    pub fn offset_y(self) -> f32 {
        f32::from(self.offset_y_q4) / Q4_SCALE
    }

    /// Normalized vertical grab row in `0.0..=1.0`.
    #[must_use]
    pub fn grab_v(self) -> f32 {
        f32::from(self.grab_v_q8) / 255.0
    }

    /// Smooth C-curve weight in `0.0..=1.0` for a row at vertical fraction `t`.
    ///
    /// Zero at the grab row so the point under the pointer stays locked to the
    /// cursor; grows smoothly with distance so both ends trail behind the motion.
    #[must_use]
    pub fn weight(self, t: f32) -> f32 {
        let d = (t.clamp(0.0, 1.0) - self.grab_v()).abs();
        d * (0.35 + 0.65 * d)
    }

    /// Pixel displacement `(dx, dy)` for a horizontal strip at vertical fraction `t`
    /// of a window with total height `height` pixels.
    #[must_use]
    pub fn strip_offset(self, t: f32, height: u32) -> (i32, i32) {
        if !self.is_active() {
            return (0, 0);
        }
        let w = self.weight(t);
        let dx = (self.offset_x() * w).round() as i32;
        // Clamp vertical warp relative to window height so strips never invert.
        let max_y = (height as f32 * 0.2).max(1.0);
        let oy = self.offset_y().clamp(-max_y, max_y);
        let dy = (oy * w).round() as i32;
        (dx, dy)
    }

    /// Conservative pixel expansion `(left, right, top, bottom)` around the
    /// nominal window bounds so damage tracking never leaves trails.
    #[must_use]
    pub fn damage_padding(self) -> (u32, u32, u32, u32) {
        if !self.is_active() {
            return (0, 0, 0, 0);
        }
        let ox = self.offset_x();
        let oy = self.offset_y();
        let left = (-ox).max(0.0).ceil() as u32;
        let right = ox.max(0.0).ceil() as u32;
        let top = (-oy).max(0.0).ceil() as u32;
        let bottom = oy.max(0.0).ceil() as u32;
        (left, right, top, bottom)
    }
}

#[derive(Clone, Copy, Debug)]
struct WindowSpring {
    offset_x: f32,
    offset_y: f32,
    vel_x: f32,
    vel_y: f32,
    grab_v: f32,
    last_tick: Instant,
    last_impulse: Instant,
}

/// Per-window jelly spring simulation owned by [`WindowManager`](crate::wm::WindowManager).
#[derive(Clone, Debug, Default)]
pub struct JellyState {
    springs: HashMap<WindowId, WindowSpring>,
}

impl JellyState {
    /// Whether no window is currently wobbling (zero wakeups needed).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.springs.is_empty()
    }

    /// Drops all active springs immediately.
    pub fn clear(&mut self) {
        self.springs.clear();
    }

    /// Removes a single window's spring (closed, minimized, maximized, etc.).
    pub fn remove(&mut self, id: WindowId) {
        self.springs.remove(&id);
    }

    /// Injects a movement impulse `(dx, dy)` in logical pixels for `id` grabbed
    /// at normalized vertical fraction `grab_v` (`0.0` = top, `1.0` = bottom).
    pub fn impulse(&mut self, id: WindowId, dx: f32, dy: f32, grab_v: f32, now: Instant) {
        if dx.abs() < 0.01 && dy.abs() < 0.01 {
            return;
        }
        if !self.springs.contains_key(&id) && self.springs.len() >= MAX_SPRINGS {
            // Evict the oldest spring so memory stays strictly bounded.
            if let Some(oldest) = self
                .springs
                .iter()
                .min_by_key(|(_, spring)| spring.last_impulse)
                .map(|(&key, _)| key)
            {
                self.springs.remove(&oldest);
            }
        }
        let spring = self.springs.entry(id).or_insert(WindowSpring {
            offset_x: 0.0,
            offset_y: 0.0,
            vel_x: 0.0,
            vel_y: 0.0,
            grab_v: grab_v.clamp(0.0, 1.0),
            last_tick: now,
            last_impulse: now,
        });
        spring.offset_x =
            (spring.offset_x - dx * IMPULSE_SCALE_X).clamp(-MAX_OFFSET_X, MAX_OFFSET_X);
        spring.offset_y =
            (spring.offset_y - dy * IMPULSE_SCALE_Y).clamp(-MAX_OFFSET_Y, MAX_OFFSET_Y);
        spring.grab_v = grab_v.clamp(0.0, 1.0);
        spring.last_impulse = now;
    }

    /// Advances all active springs to `now`. Returns `true` if any window's
    /// deformation changed (including when a spring finishes settling to zero).
    pub fn tick(&mut self, now: Instant) -> bool {
        if self.springs.is_empty() {
            return false;
        }
        let mut changed = false;
        self.springs.retain(|_, spring| {
            let elapsed = now.saturating_duration_since(spring.last_tick);
            if elapsed.is_zero() {
                return true;
            }
            spring.last_tick = now;
            if now.saturating_duration_since(spring.last_impulse) >= MAX_SETTLE_TIME {
                changed = true;
                return false;
            }
            let mut remaining = elapsed.as_secs_f32().min(MAX_DT_SECS);
            while remaining > 0.0 {
                let dt = remaining.min(SUBSTEP_SECS);
                let ax = -STIFFNESS * spring.offset_x - DAMPING * spring.vel_x;
                let ay = -STIFFNESS * spring.offset_y - DAMPING * spring.vel_y;
                spring.vel_x += ax * dt;
                spring.vel_y += ay * dt;
                spring.offset_x =
                    (spring.offset_x + spring.vel_x * dt).clamp(-MAX_OFFSET_X, MAX_OFFSET_X);
                spring.offset_y =
                    (spring.offset_y + spring.vel_y * dt).clamp(-MAX_OFFSET_Y, MAX_OFFSET_Y);
                remaining -= dt;
            }
            changed = true;
            let settled = spring.offset_x.abs() < SETTLE_OFFSET
                && spring.offset_y.abs() < SETTLE_OFFSET
                && spring.vel_x.abs() < SETTLE_VEL
                && spring.vel_y.abs() < SETTLE_VEL;
            !settled
        });
        changed
    }

    /// Current warp for `id`, or [`JellyWarp::NONE`] when settled.
    #[must_use]
    pub fn warp(&self, id: WindowId) -> JellyWarp {
        self.springs.get(&id).map_or(JellyWarp::NONE, |spring| {
            JellyWarp::new(spring.offset_x, spring.offset_y, spring.grab_v)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn impulse_curves_behind_motion_and_settles_to_idle() {
        let mut state = JellyState::default();
        let id = (1, 1);
        let t0 = Instant::now();
        assert!(state.is_empty());

        // Dragging right from the titlebar makes the bottom trail left (negative x).
        state.impulse(id, 40.0, 0.0, 0.0, t0);
        assert!(!state.is_empty());
        let warp = state.warp(id);
        assert!(warp.is_active());
        assert_eq!(warp.strip_offset(0.0, 400), (0, 0), "grab row stays locked");
        let (bottom_dx, _) = warp.strip_offset(1.0, 400);
        assert!(
            bottom_dx < 0,
            "bottom trails left when dragged right: {bottom_dx}"
        );

        // Underdamped spring overshoots positive on its way back, then settles.
        let mut saw_overshoot = false;
        let mut t = t0;
        for _ in 0..120 {
            t += Duration::from_millis(16);
            state.tick(t);
            if state.warp(id).offset_x() > 1.0 {
                saw_overshoot = true;
            }
            if state.is_empty() {
                break;
            }
        }
        assert!(
            saw_overshoot,
            "spring should wobble past zero before settling"
        );
        assert!(
            state.is_empty(),
            "spring must settle to idle with zero wakeups"
        );
        assert_eq!(state.warp(id), JellyWarp::NONE);
    }

    #[test]
    fn center_grab_bends_both_top_and_bottom_behind_motion() {
        let warp = JellyWarp::new(-30.0, 0.0, 0.5);
        let (top_dx, _) = warp.strip_offset(0.0, 400);
        let (mid_dx, _) = warp.strip_offset(0.5, 400);
        let (bot_dx, _) = warp.strip_offset(1.0, 400);
        assert_eq!(mid_dx, 0);
        assert!(
            top_dx < 0 && bot_dx < 0,
            "both ends trail left: top={top_dx}, bot={bot_dx}"
        );
        assert_eq!(top_dx, bot_dx);
    }

    #[test]
    fn damage_padding_covers_all_strip_offsets() {
        let warp = JellyWarp::new(-28.5, 14.2, 0.0);
        let (left, right, top, bottom) = warp.damage_padding();
        assert_eq!(left, 29);
        assert_eq!(right, 0);
        assert_eq!(top, 0);
        assert_eq!(bottom, 15);
        for step in 0..=10 {
            let (dx, dy) = warp.strip_offset(step as f32 / 10.0, 500);
            assert!(dx >= -(left as i32) && dx <= right as i32);
            assert!(dy >= -(top as i32) && dy <= bottom as i32);
        }
    }

    #[test]
    fn scaled_scales_offsets_for_hidpi() {
        let warp = JellyWarp::new(-16.0, 8.0, 0.25);
        let scaled = warp.scaled(240); // 2.0x
        assert!((scaled.offset_x() - (-32.0)).abs() < 0.1);
        assert!((scaled.offset_y() - 16.0).abs() < 0.1);
        assert_eq!(scaled.grab_v_q8, warp.grab_v_q8);
    }
}
