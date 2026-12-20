//! Idle deadlines: the screen turns off (`screen_off`, `--idle-blank`) and
//! the session locks (`screen_lock`) after that long without input.
//!
//! Both count from the same last input, and the loop sleeps only until the
//! nearer one that is still to come, so an idle desktop wakes at most once
//! per deadline and never when both are `None`. Each fires once per idle
//! period; input starts a new one. Blanking is undone by input, locking only
//! by the lock screen.

use std::time::{Duration, Instant};

/// What became due in [`IdleTimer::due`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IdleDue {
    pub blank: bool,
    pub lock: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct IdleTimer {
    blank: Option<Duration>,
    lock: Option<Duration>,
    last_activity: Instant,
    /// The lock deadline of this idle period already fired.
    lock_fired: bool,
}

impl IdleTimer {
    pub fn new(blank: Option<Duration>, now: Instant) -> Self {
        Self {
            blank: blank.filter(|timeout| !timeout.is_zero()),
            lock: None,
            last_activity: now,
            lock_fired: false,
        }
    }

    /// Input (or a motor-aid action) happened at `now`.
    pub fn activity(&mut self, now: Instant) {
        self.last_activity = now;
        self.lock_fired = false;
    }

    /// The blank delay; `None` (or zero) never blanks. Counting restarts.
    pub fn set_blank(&mut self, timeout: Option<Duration>, now: Instant) {
        self.blank = timeout.filter(|timeout| !timeout.is_zero());
        self.activity(now);
    }

    /// The lock delay; `None` (or zero) never locks. A changed delay
    /// restarts counting; an unchanged one (a config reload) does not.
    pub fn set_lock(&mut self, timeout: Option<Duration>, now: Instant) {
        let timeout = timeout.filter(|timeout| !timeout.is_zero());
        if timeout != self.lock {
            self.lock = timeout;
            self.activity(now);
        }
    }

    /// What is due at `now`. `blanked` is whether the screen is already
    /// off. The lock is reported once per idle period.
    pub fn due(&mut self, now: Instant, blanked: bool) -> IdleDue {
        let idle = now.saturating_duration_since(self.last_activity);
        let blank = !blanked && self.blank.is_some_and(|timeout| idle >= timeout);
        let lock = !self.lock_fired && self.lock.is_some_and(|timeout| idle >= timeout);
        self.lock_fired |= lock;
        IdleDue { blank, lock }
    }

    /// How long until the next deadline that has not fired; `None` when
    /// nothing is pending.
    pub fn timeout(&self, now: Instant, blanked: bool) -> Option<Duration> {
        let idle = now.saturating_duration_since(self.last_activity);
        let blank = self.blank.filter(|_| !blanked);
        let lock = self.lock.filter(|_| !self.lock_fired);
        blank
            .into_iter()
            .chain(lock)
            .map(|timeout| timeout.saturating_sub(idle))
            .min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: Duration = Duration::from_mins(1);

    #[test]
    fn nothing_configured_means_no_deadline() {
        let start = Instant::now();
        let mut timer = IdleTimer::new(None, start);
        timer.set_lock(None, start);
        assert_eq!(timer.timeout(start, false), None);
        assert_eq!(timer.due(start + 60 * MIN, false), IdleDue::default());
        assert_eq!(timer.timeout(start + 60 * MIN, false), None);
    }

    #[test]
    fn one_deadline_at_a_time_and_the_lock_fires_once_per_idle_period() {
        let start = Instant::now();
        let mut timer = IdleTimer::new(Some(5 * MIN), start);
        timer.set_lock(Some(15 * MIN), start);
        assert_eq!(timer.timeout(start, false), Some(5 * MIN));
        let due = timer.due(start + 5 * MIN, false);
        assert_eq!(
            due,
            IdleDue {
                blank: true,
                lock: false
            }
        );
        // Blanked: the lock is the only deadline left.
        assert_eq!(timer.timeout(start + 5 * MIN, true), Some(10 * MIN));
        let due = timer.due(start + 15 * MIN, true);
        assert!(due.lock && !due.blank);
        // Fired: no deadline remains, so a blanked, locked desktop sleeps.
        assert_eq!(timer.timeout(start + 15 * MIN, true), None);
        assert!(!timer.due(start + 30 * MIN, true).lock);
        // Input starts a new idle period.
        timer.activity(start + 31 * MIN);
        assert_eq!(timer.timeout(start + 31 * MIN, false), Some(5 * MIN));
        assert!(timer.due(start + 46 * MIN, false).lock);
    }

    #[test]
    fn equal_delays_blank_and_lock_together() {
        let start = Instant::now();
        let mut timer = IdleTimer::new(Some(5 * MIN), start);
        timer.set_lock(Some(5 * MIN), start);
        assert_eq!(
            timer.due(start + 5 * MIN, false),
            IdleDue {
                blank: true,
                lock: true
            }
        );
    }

    #[test]
    fn reapplying_the_same_lock_delay_keeps_counting() {
        let start = Instant::now();
        let mut timer = IdleTimer::new(None, start);
        timer.set_lock(Some(5 * MIN), start);
        timer.set_lock(Some(5 * MIN), start + 4 * MIN);
        assert_eq!(timer.timeout(start + 4 * MIN, false), Some(MIN));
        // An inhibitor (None) and its release start over.
        timer.set_lock(None, start + 4 * MIN);
        assert_eq!(timer.timeout(start + 4 * MIN, false), None);
        timer.set_lock(Some(5 * MIN), start + 4 * MIN);
        assert_eq!(timer.timeout(start + 4 * MIN, false), Some(5 * MIN));
    }
}
