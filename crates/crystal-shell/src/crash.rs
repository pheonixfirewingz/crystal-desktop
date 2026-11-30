//! Crash reporting (`plan/ui_design_spec.md`, "Crash reports"): a
//! notification when an app quits unexpectedly, and a saved `coredumpctl`
//! report when the process was Crystal's own.
//!
//! Crashes come from the system's core dump store
//! ([`crystal_sys::crash::CrashWatcher`]): its descriptor wakes the shell
//! only when a dump arrives, so an idle desktop never looks. The newest
//! crash handled is kept in the reports folder, so crashes of the
//! compositor or the shell itself are reported by the next shell of the
//! same boot. A report waits a moment for systemd-coredump to finish its
//! journal entry; that wait is the only timer, and only while one is due.

use crystal_sys::crash::{Crash, CrashWatcher};
use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::{Duration, Instant};

/// Reports kept; the oldest are deleted.
pub const MAX_REPORTS: usize = 20;
/// Crashes handled per wake: a burst of more reports only the newest.
const MAX_BATCH: usize = 8;
/// Reports waiting to be collected.
const MAX_PENDING: usize = 8;
/// Recent window owners remembered, so a crash is matched to its app after
/// the window is gone.
const MAX_OWNERS: usize = 32;
/// When each collection attempt runs after the crash: `coredumpctl` fails
/// until systemd-coredump has written the journal entry with the trace.
const ATTEMPTS: [Duration; 4] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(15),
    Duration::from_secs(60),
];
/// File in the reports folder holding the newest crash handled.
const SEEN_FILE: &str = ".seen";

struct Pending {
    crash: Crash,
    attempt: usize,
    due: Instant,
}

struct Running {
    pending: Pending,
    child: Child,
    exit: OwnedFd,
    path: PathBuf,
}

/// The store watch, the reports being collected, and recent window owners.
#[derive(Default)]
pub struct Crashes {
    watcher: Option<CrashWatcher>,
    /// `$XDG_STATE_HOME/crystal/crashes`.
    dir: Option<PathBuf>,
    /// Newest crash handled: (time in µs, pid).
    seen: (u64, u32),
    pending: VecDeque<Pending>,
    running: Option<Running>,
    /// (pid, taskbar key) of windows seen, newest last.
    owners: VecDeque<(u32, String)>,
}

impl Crashes {
    /// Watches the store. Without one (no systemd-coredump) nothing is
    /// reported and nothing wakes.
    pub fn open() -> Self {
        let dir = reports_dir();
        let seen = dir
            .as_deref()
            .and_then(|dir| std::fs::read_to_string(dir.join(SEEN_FILE)).ok())
            .and_then(|text| parse_seen(&text))
            .unwrap_or_default();
        Self {
            watcher: CrashWatcher::open().ok(),
            dir,
            seen,
            ..Self::default()
        }
    }

    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.watcher.as_ref().map(AsFd::as_fd)
    }

    /// Readable when the running collection exits.
    pub fn report_fd(&self) -> Option<BorrowedFd<'_>> {
        self.running.as_ref().map(|running| running.exit.as_fd())
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Remembers who owns a window, for crashes after it closes.
    pub fn note_owner(&mut self, pid: u32, key: &str) {
        if pid == 0
            || self
                .owners
                .iter()
                .any(|(owner, k)| *owner == pid && k == key)
        {
            return;
        }
        if self.owners.len() == MAX_OWNERS {
            self.owners.pop_front();
        }
        self.owners.push_back((pid, key.to_owned()));
    }

    /// The taskbar key of the window `pid` owned, if any.
    pub fn owner(&self, pid: u32) -> Option<&str> {
        self.owners
            .iter()
            .rev()
            .find(|(owner, _)| *owner == pid)
            .map(|(_, key)| key.as_str())
    }

    /// Drains the store's events (`drain`) and returns crashes not handled
    /// yet, oldest first. Called once at startup without draining.
    pub fn take_new(&mut self, drain: bool) -> Vec<Crash> {
        let Some(watcher) = &mut self.watcher else {
            return Vec::new();
        };
        if drain {
            match watcher.changed() {
                Ok(true) => {}
                Ok(false) => return Vec::new(),
                Err(error) => {
                    eprintln!("crystal-shell: crash watch failed: {error}");
                    self.watcher = None;
                    return Vec::new();
                }
            }
        }
        let crashes = watcher.crashes().unwrap_or_default();
        let new = newer_than(crashes, self.seen);
        if let Some(last) = new.last() {
            self.seen = (last.time_us, last.pid);
            self.save_seen();
        }
        new
    }

    /// Queues a report for one of Crystal's own processes.
    pub fn collect(&mut self, crash: Crash, now: Instant) {
        if self.dir.is_none() || self.pending.len() == MAX_PENDING {
            return;
        }
        self.pending.push_back(Pending {
            crash,
            attempt: 0,
            due: now + ATTEMPTS[0],
        });
    }

    /// When the next collection starts (none runs meanwhile).
    pub fn next_deadline(&self) -> Option<Instant> {
        if self.running.is_some() {
            return None;
        }
        self.pending.iter().map(|pending| pending.due).min()
    }

    /// Starts the first due collection.
    pub fn on_deadline(&mut self, now: Instant) {
        if self.running.is_some() {
            return;
        }
        let Some(index) = self.pending.iter().position(|pending| pending.due <= now) else {
            return;
        };
        let pending = self.pending.remove(index).expect("index is in range");
        if let Err(error) = self.start(pending) {
            eprintln!("crystal-shell: cannot collect a crash report: {error}");
        }
    }

    fn start(&mut self, pending: Pending) -> std::io::Result<()> {
        let (Some(watcher), Some(dir)) = (&self.watcher, &self.dir) else {
            return Ok(());
        };
        std::fs::create_dir_all(dir)?;
        let path = dir.join(report_name(&pending.crash));
        let file = std::fs::File::create(&path)?;
        let mut command = watcher.report_command(&pending.crash);
        command.stdout(file);
        let child = match crystal_sys::process::spawn(&mut command) {
            Ok(child) => child,
            Err(error) => {
                let _ = std::fs::remove_file(&path);
                return Err(error);
            }
        };
        let exit = match crystal_sys::process::exit_notifier(&child) {
            Ok(exit) => exit,
            Err(error) => {
                // Without a wake it would be reaped only on the minute.
                let mut child = child;
                let _ = child.kill();
                let _ = child.wait();
                let _ = std::fs::remove_file(&path);
                return Err(error);
            }
        };
        self.running = Some(Running {
            pending,
            child,
            exit,
            path,
        });
        Ok(())
    }

    /// Reaps the collection; keeps its report, or retries later.
    pub fn on_report_exit(&mut self, now: Instant) {
        let Some(running) = &mut self.running else {
            return;
        };
        let status = match running.child.try_wait() {
            Ok(None) => return,
            Ok(Some(status)) => Some(status),
            Err(_) => None,
        };
        let Some(Running { pending, path, .. }) = self.running.take() else {
            return;
        };
        let saved = status.is_some_and(|status| status.success())
            && std::fs::metadata(&path).is_ok_and(|metadata| metadata.len() > 0);
        if saved {
            if let Some(dir) = &self.dir {
                prune(dir, MAX_REPORTS);
            }
            return;
        }
        let _ = std::fs::remove_file(&path);
        let attempt = pending.attempt + 1;
        if let Some(delay) = ATTEMPTS.get(attempt) {
            let since_first = ATTEMPTS[pending.attempt];
            self.pending.push_back(Pending {
                crash: pending.crash,
                attempt,
                due: now + delay.saturating_sub(since_first),
            });
        }
    }

    fn save_seen(&self) {
        let Some(dir) = &self.dir else { return };
        let _ = std::fs::create_dir_all(dir).and_then(|()| {
            std::fs::write(
                dir.join(SEEN_FILE),
                format!("{} {}\n", self.seen.0, self.seen.1),
            )
        });
    }
}

/// Whether the crash is one of Crystal's own processes.
pub fn is_crystal(crash: &Crash) -> bool {
    crash.command.starts_with("crystal-")
}

/// The name of a Crystal process that is not an app.
pub fn component_name(command: &str) -> Option<&'static str> {
    match command {
        "crystal-comp" => Some("Crystal Desktop"),
        "crystal-shell" => Some("The taskbar"),
        _ => None,
    }
}

/// Whether `app` runs the program a crash names. The name is the kernel's
/// `comm`, cut to 15 bytes.
pub fn runs(app: &crate::apps::AppEntry, command: &str) -> bool {
    app.command
        .first()
        .and_then(|program| Path::new(program).file_name())
        .and_then(|file| file.to_str())
        .is_some_and(|file| {
            file.as_bytes().get(..15).unwrap_or(file.as_bytes()) == command.as_bytes()
        })
}

fn reports_dir() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".local/state")))?;
    Some(state.join("crystal/crashes"))
}

fn parse_seen(text: &str) -> Option<(u64, u32)> {
    let mut fields = text.split_whitespace();
    Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
}

/// Crashes after `seen`, at most the newest [`MAX_BATCH`].
fn newer_than(crashes: Vec<Crash>, seen: (u64, u32)) -> Vec<Crash> {
    let mut new: Vec<Crash> = crashes
        .into_iter()
        .filter(|crash| (crash.time_us, crash.pid) > seen)
        .collect();
    let skip = new.len().saturating_sub(MAX_BATCH);
    new.drain(..skip);
    new
}

/// `crystal-lattice-2026-11-30T09-41-07Z-4182.txt`.
fn report_name(crash: &Crash) -> String {
    let command: String = crash
        .command
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let seconds = crash.time_us / 1_000_000;
    let (year, month, day) = civil_from_days((seconds / 86_400) as i64);
    let time = seconds % 86_400;
    format!(
        "{command}-{year:04}-{month:02}-{day:02}T{:02}-{:02}-{:02}Z-{}.txt",
        time / 3600,
        time / 60 % 60,
        time % 60,
        crash.pid
    )
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's
/// `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// Deletes all but the newest `keep` reports.
fn prune(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut reports: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".txt"))
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    if reports.len() <= keep {
        return;
    }
    reports.sort();
    for (_, path) in &reports[..reports.len() - keep] {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crash(command: &str, pid: u32, time_us: u64) -> Crash {
        Crash {
            command: command.into(),
            pid,
            time_us,
        }
    }

    #[test]
    fn only_new_crashes_are_taken() {
        let all = vec![
            crash("a", 5, 10),
            crash("b", 6, 20),
            crash("c", 3, 20),
            crash("d", 9, 30),
        ];
        let new = newer_than(all.clone(), (20, 3));
        assert_eq!(new, vec![crash("b", 6, 20), crash("d", 9, 30)]);
        assert_eq!(newer_than(all, (30, 9)), Vec::new());
        let burst: Vec<_> = (0..20).map(|i| crash("x", i, u64::from(i))).collect();
        let new = newer_than(burst, (0, 0));
        assert_eq!(new.len(), MAX_BATCH);
        assert_eq!(new.last().unwrap().pid, 19);
    }

    #[test]
    fn seen_marker_round_trips() {
        assert_eq!(
            parse_seen("1795702407000000 15025\n"),
            Some((1795702407000000, 15025))
        );
        assert_eq!(parse_seen("garbage"), None);
    }

    #[test]
    fn reports_are_named_by_process_and_utc_time() {
        let name = report_name(&crash("crystal-lattice", 4182, 1_795_702_407_000_000));
        assert_eq!(name, "crystal-lattice-2026-11-26T14-13-27Z-4182.txt");
        assert_eq!(
            report_name(&crash("a b/c", 1, 0)),
            "a_b_c-1970-01-01T00-00-00Z-1.txt"
        );
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }

    #[test]
    fn window_owners_are_bounded() {
        let mut crashes = Crashes::default();
        for pid in 1..=(MAX_OWNERS as u32 + 4) {
            crashes.note_owner(pid, "app");
        }
        crashes.note_owner(0, "ignored");
        assert_eq!(crashes.owners.len(), MAX_OWNERS);
        assert_eq!(crashes.owner(1), None);
        assert_eq!(crashes.owner(MAX_OWNERS as u32 + 4), Some("app"));
    }

    #[test]
    fn collection_waits_and_retries() {
        let mut crashes = Crashes {
            dir: Some(PathBuf::from("/nonexistent")),
            ..Crashes::default()
        };
        let now = Instant::now();
        crashes.collect(crash("crystal-onyx", 7, 1), now);
        assert_eq!(crashes.next_deadline(), Some(now + ATTEMPTS[0]));
        for i in 0..MAX_PENDING + 2 {
            crashes.collect(crash("crystal-onyx", i as u32, 1), now);
        }
        assert_eq!(crashes.pending.len(), MAX_PENDING);
        // Not due yet: nothing starts.
        crashes.on_deadline(now);
        assert_eq!(crashes.pending.len(), MAX_PENDING);
    }
}
