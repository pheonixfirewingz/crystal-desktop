//! Runs the notification service thread and starts it again when it ends.
//! Restarts happen on the shell's minute tick, so waiting for one costs no
//! wakeup of its own.

use crystal_ui::dbus::{NotificationEvent, NotificationFilter, NotificationOutbox};
use std::io;
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Attempts in a row before the service stays off: a session without a bus
/// must not try for ever.
const MAX_FAILURES: u32 = 6;
/// A service that ran this long was healthy: its end counts as the first
/// failure again.
const HEALTHY: Duration = Duration::from_secs(600);

/// Counts failures and the minutes until the next attempt.
#[derive(Debug, Default)]
struct Backoff {
    failures: u32,
    minutes: u32,
}

impl Backoff {
    /// The service ended after running for `ran`. Waits 1 minute, then 2,
    /// 4, and so on, until it gives up.
    fn ended(&mut self, ran: Duration) {
        if ran >= HEALTHY {
            self.failures = 0;
        }
        self.failures += 1;
        self.minutes = if self.failures > MAX_FAILURES {
            0
        } else {
            1 << (self.failures - 1)
        };
    }

    /// A minute passed. Answers whether to start the service now.
    fn minute(&mut self) -> bool {
        let due = self.minutes == 1;
        self.minutes = self.minutes.saturating_sub(1);
        due
    }
}

type Start = Box<dyn Fn() -> JoinHandle<io::Result<()>>>;

/// The running service, or the wait for its next start.
pub struct Service {
    start: Start,
    thread: Option<JoinHandle<io::Result<()>>>,
    started: Instant,
    backoff: Backoff,
}

impl Service {
    pub fn spawn(
        sender: Sender<NotificationEvent>,
        waker: Arc<crystal_sys::poll::Waker>,
        filter: Arc<NotificationFilter>,
        outbox: Arc<NotificationOutbox>,
    ) -> Self {
        Self::new(Box::new(move || {
            crystal_ui::dbus::spawn_notification_service(
                sender.clone(),
                Arc::clone(&waker),
                Arc::clone(&filter),
                Arc::clone(&outbox),
            )
        }))
    }

    fn new(start: Start) -> Self {
        Self {
            thread: Some(start()),
            start,
            started: Instant::now(),
            backoff: Backoff::default(),
        }
    }

    /// Joins the thread if it ended and plans the next start.
    pub fn reap(&mut self) {
        if !self.thread.as_ref().is_some_and(JoinHandle::is_finished) {
            return;
        }
        let error = match self.thread.take().map(JoinHandle::join) {
            Some(Ok(Err(error))) => error.to_string(),
            Some(Err(_)) => "it panicked".to_owned(),
            _ => "it ended".to_owned(),
        };
        eprintln!("crystal-shell: notification service unavailable: {error}");
        self.backoff.ended(self.started.elapsed());
    }

    /// The shell's minute tick.
    pub fn minute(&mut self) {
        // A panicking thread wakes nobody, so look here as well.
        self.reap();
        if self.thread.is_none() && self.backoff.minute() {
            self.started = Instant::now();
            self.thread = Some((self.start)());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn a_service_that_ends_starts_again_with_backoff_and_then_gives_up() {
        let starts = Arc::new(AtomicU32::new(0));
        let counter = Arc::clone(&starts);
        let mut service = Service::new(Box::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
            std::thread::spawn(|| Err(io::Error::other("the bus is gone")))
        }));
        let mut started_at = Vec::new();
        for minute in 1..=600 {
            let before = starts.load(Ordering::Relaxed);
            while service.thread.as_ref().is_some_and(|t| !t.is_finished()) {
                std::thread::yield_now();
            }
            service.reap();
            service.minute();
            if starts.load(Ordering::Relaxed) > before {
                started_at.push(minute);
            }
        }
        assert_eq!(started_at, [1, 3, 7, 15, 31, 63]);
        assert!(service.thread.is_none());
    }

    #[test]
    fn a_healthy_run_resets_the_backoff() {
        let mut backoff = Backoff::default();
        for _ in 0..MAX_FAILURES {
            backoff.ended(Duration::from_secs(1));
        }
        assert_eq!(backoff.minutes, 32);
        backoff.ended(HEALTHY);
        assert_eq!(backoff.minutes, 1);
        assert!(backoff.minute());
        // Nothing to start while it runs.
        assert!(!backoff.minute());
    }
}
