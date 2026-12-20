//! Deadline-driven animation helpers and the Crystal Glass ease-out curve.
//!
//! Only motions from `plan/ui_design_spec.md` run, all on `cubic-bezier(0.2, 0.8, 0.2, 1)`.
//! Animations wake the loop only until the last tween settles, and every
//! duration collapses to zero when `animations` is off, `reduce_motion` is
//! enabled, or `power_saver` is active.

use crate::tree::WidgetId;
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const POPOVER_DURATION: Duration = Duration::from_millis(160);
pub const BANNER_IN_DURATION: Duration = Duration::from_millis(280);
pub const BANNER_OUT_DURATION: Duration = Duration::from_millis(220);
pub const WINDOW_DURATION: Duration = Duration::from_millis(160);
pub const TILING_DURATION: Duration = Duration::from_millis(200);
pub const WORKSPACE_DURATION: Duration = Duration::from_millis(240);
pub const DOCK_DURATION: Duration = Duration::from_millis(220);
/// Taskbar apps sliding to their new places while one is reordered.
pub const REORDER_DURATION: Duration = Duration::from_millis(200);
pub const SWITCHER_CLOSE_DURATION: Duration = Duration::from_millis(200);
pub const SCROLLBAR_HOLD_DURATION: Duration = Duration::from_millis(900);
pub const SCROLLBAR_FADE_DURATION: Duration = Duration::from_millis(160);

/// Maximum simultaneous animated widget properties stored in [`Animator`].
pub const MAX_ACTIVE_ANIMATIONS: usize = 256;

/// Runtime policy controlling whether motions run or complete instantaneously.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MotionPolicy {
    pub animations: bool,
    pub reduce_motion: bool,
    pub power_saver: bool,
}

impl Default for MotionPolicy {
    fn default() -> Self {
        Self {
            animations: true,
            reduce_motion: false,
            power_saver: false,
        }
    }
}

impl MotionPolicy {
    pub const fn enabled(self) -> bool {
        self.animations && !self.reduce_motion && !self.power_saver
    }

    pub const fn effective_duration(self, duration: Duration) -> Duration {
        if self.enabled() {
            duration
        } else {
            Duration::ZERO
        }
    }

    /// Target frame pacing interval while an animation is actively advancing
    /// (`30 Hz` in power saver, `60 Hz` otherwise).
    pub const fn frame_interval(self) -> Duration {
        if self.power_saver {
            Duration::from_nanos(33_333_333)
        } else {
            Duration::from_nanos(16_666_667)
        }
    }
}

/// Evaluates CSS `cubic-bezier(x1, y1, x2, y2)` at normalized time `t` (`0.0..=1.0`).
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if t >= 1.0 {
        return 1.0;
    }
    let target_x = f64::from(t);
    let x1 = f64::from(x1);
    let y1 = f64::from(y1);
    let x2 = f64::from(x2);
    let y2 = f64::from(y2);

    let sample_x = |u: f64| -> f64 {
        let inv = 1.0 - u;
        3.0 * inv * inv * u * x1 + 3.0 * inv * u * u * x2 + u * u * u
    };
    let sample_dx = |u: f64| -> f64 {
        let inv = 1.0 - u;
        3.0 * inv * inv * x1 + 6.0 * inv * u * (x2 - x1) + 3.0 * u * u * (1.0 - x2)
    };
    let sample_y = |u: f64| -> f64 {
        let inv = 1.0 - u;
        3.0 * inv * inv * u * y1 + 3.0 * inv * u * u * y2 + u * u * u
    };

    // Newton-Raphson with bracketed bisection fallback.
    let mut lo = 0.0f64;
    let mut hi = 1.0f64;
    let mut u = target_x;
    for _ in 0..8 {
        let err = sample_x(u) - target_x;
        if err.abs() < 1e-7 {
            return sample_y(u) as f32;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        let dx = sample_dx(u);
        if dx.abs() < 1e-6 {
            break;
        }
        let next = u - err / dx;
        u = if next > lo && next < hi {
            next
        } else {
            0.5 * (lo + hi)
        };
    }
    for _ in 0..24 {
        let err = sample_x(u) - target_x;
        if err.abs() < 1e-7 {
            break;
        }
        if err < 0.0 {
            lo = u;
        } else {
            hi = u;
        }
        u = 0.5 * (lo + hi);
    }
    sample_y(u) as f32
}

/// Crystal Desktop's single motion curve: `cubic-bezier(0.2, 0.8, 0.2, 1)`.
pub fn spec_ease_out(t: f32) -> f32 {
    cubic_bezier(0.2, 0.8, 0.2, 1.0, t)
}

/// Scalar property interpolation driven by explicit timestamps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tween {
    pub from: f32,
    pub to: f32,
    pub started: Instant,
    pub duration: Duration,
}

impl Tween {
    pub fn settled(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            started: Instant::now(),
            duration: Duration::ZERO,
        }
    }

    pub fn start(
        from: f32,
        to: f32,
        now: Instant,
        duration: Duration,
        policy: MotionPolicy,
    ) -> Self {
        let effective = policy.effective_duration(duration);
        if effective.is_zero() || (from - to).abs() <= f32::EPSILON {
            Self {
                from: to,
                to,
                started: now,
                duration: Duration::ZERO,
            }
        } else {
            Self {
                from,
                to,
                started: now,
                duration: effective,
            }
        }
    }

    pub fn retarget(&mut self, to: f32, now: Instant, duration: Duration, policy: MotionPolicy) {
        if (self.to - to).abs() <= f32::EPSILON && !self.is_active(now) {
            return;
        }
        let current = self.value(now);
        *self = Self::start(current, to, now, duration, policy);
    }

    pub fn value(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return self.to;
        }
        let elapsed = now.saturating_duration_since(self.started);
        if elapsed >= self.duration {
            return self.to;
        }
        let t = (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        let eased = spec_ease_out(t);
        self.from + (self.to - self.from) * eased
    }

    pub fn is_active(&self, now: Instant) -> bool {
        !self.duration.is_zero() && now.saturating_duration_since(self.started) < self.duration
    }

    pub fn end_time(&self) -> Option<Instant> {
        (!self.duration.is_zero()).then(|| self.started + self.duration)
    }
}

/// Bounded active-animation registry keyed by `(WidgetId, property_tag)`.
#[derive(Debug, Default)]
pub struct Animator {
    tweens: HashMap<(WidgetId, u16), Tween>,
}

impl Animator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.tweens.is_empty()
    }

    pub fn len(&self) -> usize {
        self.tweens.len()
    }

    pub fn clear(&mut self) {
        self.tweens.clear();
    }

    pub fn set(&mut self, id: WidgetId, prop: u16, tween: Tween, now: Instant) {
        if !tween.is_active(now) {
            self.tweens.remove(&(id, prop));
            return;
        }
        if self.tweens.len() >= MAX_ACTIVE_ANIMATIONS && !self.tweens.contains_key(&(id, prop)) {
            self.tweens.retain(|_, existing| existing.is_active(now));
            if self.tweens.len() >= MAX_ACTIVE_ANIMATIONS {
                // Evict the animation closest to finishing if still at cap.
                if let Some(soonest) = self
                    .tweens
                    .iter()
                    .min_by_key(|(_, existing)| existing.end_time())
                    .map(|(k, _)| *k)
                {
                    self.tweens.remove(&soonest);
                }
            }
        }
        self.tweens.insert((id, prop), tween);
    }

    pub fn get(&self, id: WidgetId, prop: u16, now: Instant) -> Option<f32> {
        self.tweens.get(&(id, prop)).map(|t| t.value(now))
    }

    /// Advances active animations to `now`, pruning finished tweens and
    /// returning every affected [`WidgetId`].
    pub fn tick(&mut self, now: Instant) -> Vec<WidgetId> {
        if self.tweens.is_empty() {
            return Vec::new();
        }
        let mut affected = Vec::with_capacity(self.tweens.len());
        let mut completed = Vec::new();
        for (&(id, prop), tween) in &self.tweens {
            if !affected.contains(&id) {
                affected.push(id);
            }
            if !tween.is_active(now) {
                completed.push((id, prop));
            }
        }
        for key in completed {
            self.tweens.remove(&key);
        }
        affected
    }

    /// Earliest wakeup timestamp for active animations, or `None` when idle.
    pub fn next_deadline(&self, now: Instant, policy: MotionPolicy) -> Option<Instant> {
        if !policy.enabled() {
            return None;
        }
        let mut earliest: Option<Instant> = None;
        for tween in self.tweens.values() {
            let Some(end) = tween.end_time() else {
                continue;
            };
            if now >= end {
                return Some(now);
            }
            let next_tick = (now + policy.frame_interval()).min(end);
            earliest = Some(earliest.map_or(next_tick, |cur| cur.min(next_tick)));
        }
        earliest
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_ease_out_matches_cubic_bezier_endpoints_and_curve() {
        assert!((spec_ease_out(0.0) - 0.0).abs() < 1e-6);
        assert!((spec_ease_out(1.0) - 1.0).abs() < 1e-6);

        // At u = 0.5, x(0.5) = 0.275 and y(0.5) = 0.80 for cubic-bezier(0.2, 0.8, 0.2, 1.0).
        let y_at_x0275 = spec_ease_out(0.275);
        assert!((y_at_x0275 - 0.80).abs() < 1e-4, "got {y_at_x0275}");

        let mut prev = 0.0f32;
        for i in 1..=20 {
            let y = spec_ease_out(i as f32 / 20.0);
            assert!(y >= prev && y <= 1.0);
            prev = y;
        }
    }

    #[test]
    fn motion_policy_collapses_durations_to_zero_when_disabled() {
        let on = MotionPolicy::default();
        assert!(on.enabled());
        assert_eq!(on.effective_duration(POPOVER_DURATION), POPOVER_DURATION);

        for off in [
            MotionPolicy {
                animations: false,
                ..MotionPolicy::default()
            },
            MotionPolicy {
                reduce_motion: true,
                ..MotionPolicy::default()
            },
            MotionPolicy {
                power_saver: true,
                ..MotionPolicy::default()
            },
        ] {
            assert!(!off.enabled());
            assert_eq!(off.effective_duration(POPOVER_DURATION), Duration::ZERO);
            let now = Instant::now();
            let tween = Tween::start(0.0, 1.0, now, POPOVER_DURATION, off);
            assert!(!tween.is_active(now));
            assert_eq!(tween.value(now), 1.0);
        }
    }

    #[test]
    fn animator_returns_none_deadline_when_idle_or_settled() {
        let mut anim = Animator::new();
        let policy = MotionPolicy::default();
        let t0 = Instant::now();
        assert_eq!(anim.next_deadline(t0, policy), None);

        let id = WidgetId(42);
        let tween = Tween::start(0.0, 100.0, t0, POPOVER_DURATION, policy);
        anim.set(id, 1, tween, t0);
        assert!(anim.next_deadline(t0, policy).is_some());

        let mid = t0 + Duration::from_millis(80);
        let mid_val = anim.get(id, 1, mid).unwrap();
        assert!(mid_val > 50.0 && mid_val < 100.0);
        assert_eq!(anim.tick(mid), vec![id]);
        assert!(!anim.is_empty());

        let done = t0 + POPOVER_DURATION;
        assert_eq!(anim.tick(done), vec![id]);
        assert!(anim.is_empty());
        assert_eq!(anim.next_deadline(done, policy), None);
    }
}
