//! Deadline-driven animation helpers and the Crystal Glass ease-out curve.
//!
//! Only motions from `plan/design.md` run, all on `cubic-bezier(0.2, 0.8, 0.2, 1)`.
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

/// Frames an app draws per second at most.
const FRAMES_PER_SECOND: u32 = 24;

/// The least time between two frames of a surface: apps draw at most 24
/// frames a second and sleep in between. The first frame after a pause is
/// drawn at once. `CRYSTAL_APP_FPS` sets another limit, to measure frames
/// faster than they are ever shown.
pub fn frame_interval() -> Duration {
    static INTERVAL: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *INTERVAL.get_or_init(|| {
        let wanted = std::env::var("CRYSTAL_APP_FPS").ok();
        interval_for(wanted.as_deref())
    })
}

fn interval_for(frames_per_second: Option<&str>) -> Duration {
    let rate = frames_per_second
        .and_then(|rate| rate.parse().ok())
        .filter(|rate| (1..=1000).contains(rate))
        .unwrap_or(FRAMES_PER_SECOND);
    Duration::from_secs(1) / rate
}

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

    /// The time between the steps of an advancing animation: one per frame.
    pub fn frame_interval(self) -> Duration {
        frame_interval()
    }
}

pub use crystal_renderer::motion::cubic_bezier;

/// Crystal Desktop's single motion curve: `cubic-bezier(0.2, 0.8, 0.2, 1)`.
pub fn spec_ease_out(t: f32) -> f32 {
    crystal_renderer::motion::ease_out(t)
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
        for &(id, _) in self.tweens.keys() {
            if !affected.contains(&id) {
                affected.push(id);
            }
        }
        self.tweens.retain(|_, tween| tween.is_active(now));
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
    fn apps_draw_24_frames_a_second_unless_measured() {
        assert_eq!(interval_for(None), Duration::from_secs(1) / 24);
        assert_eq!(interval_for(Some("0")), Duration::from_secs(1) / 24);
        assert_eq!(interval_for(Some("fast")), Duration::from_secs(1) / 24);
        assert_eq!(interval_for(Some("250")), Duration::from_millis(4));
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
