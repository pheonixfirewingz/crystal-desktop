//! systemd-coredump's store: one file per crashed process, named
//! `core.<comm>.<uid>.<boot id>.<pid>.<µs since the epoch>[.zst|.xz|.lz4]`.
//! An inotify watch on the directory wakes only when a dump arrives or is
//! vacuumed; `coredumpctl` reads the journal entry with the stack trace.
use super::watch::DirectoryWatcher;
use crate::crash::Crash;
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::Path;
use std::process::{Command, Stdio};

const STORE: &str = "/var/lib/systemd/coredump";
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";
/// Directory entries read per listing; the store is vacuumed far below this.
const MAX_ENTRIES: usize = 4096;

pub struct CrashWatcher {
    watcher: DirectoryWatcher,
    uid: u32,
    /// This boot's id as file names spell it: 32 hex digits, no dashes.
    boot: String,
}

impl AsFd for CrashWatcher {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.watcher.as_fd()
    }
}

impl CrashWatcher {
    /// Fails when the store is absent (no systemd-coredump).
    pub fn open() -> io::Result<Self> {
        let boot: String = std::fs::read_to_string(BOOT_ID)?
            .trim()
            .chars()
            .filter(|c| *c != '-')
            .collect();
        Ok(Self {
            watcher: DirectoryWatcher::new(Path::new(STORE))?,
            uid: super::process::user_id(),
            boot,
        })
    }

    /// Drains change events; `true` when the store changed.
    pub fn changed(&mut self) -> io::Result<bool> {
        self.watcher.changed()
    }

    /// The calling user's crashes in this boot, oldest first.
    pub fn crashes(&self) -> io::Result<Vec<Crash>> {
        let mut crashes = Vec::new();
        for entry in std::fs::read_dir(STORE)?.take(MAX_ENTRIES) {
            let name = entry?.file_name();
            let Some(name) = name.to_str() else { continue };
            if let Some((crash, uid, boot)) = parse_name(name)
                && uid == self.uid
                && boot == self.boot
            {
                crashes.push(crash);
            }
        }
        crashes.sort_by_key(|crash| (crash.time_us, crash.pid));
        Ok(crashes)
    }

    /// `coredumpctl info` for `crash`: metadata and the stack trace on
    /// stdout. It fails until systemd-coredump has written the journal
    /// entry, which follows the file by a moment.
    pub fn report_command(&self, crash: &Crash) -> Command {
        let mut command = Command::new("coredumpctl");
        command
            .arg("info")
            .arg("--no-pager")
            .arg("--no-legend")
            .arg(format!("COREDUMP_PID={}", crash.pid))
            .arg(format!("_BOOT_ID={}", self.boot))
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        command
    }
}

/// Splits a store file name into the crash, its uid, and its boot id.
/// Temporary files (`.#core…`) and foreign names give `None`.
fn parse_name(name: &str) -> Option<(Crash, u32, &str)> {
    let rest = name.strip_prefix("core.")?;
    // systemd escapes '.', '/', and ' ' in the name as `\xNN`, so every dot
    // separates fields.
    let mut fields = rest.split('.');
    let command = unescape(fields.next()?)?;
    let uid = fields.next()?.parse().ok()?;
    let boot = fields.next()?;
    let pid = fields.next()?.parse().ok()?;
    let time_us = fields.next()?.parse().ok()?;
    if boot.len() != 32 || !boot.bytes().all(|b| b.is_ascii_hexdigit()) || fields.nth(1).is_some() {
        return None;
    }
    Some((
        Crash {
            command,
            pid,
            time_us,
        },
        uid,
        boot,
    ))
}

fn unescape(field: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(field.len());
    let mut rest = field.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        if byte == b'\\'
            && let [b'x', high, low, after @ ..] = tail
        {
            let hex = std::str::from_utf8(&[*high, *low]).ok()?.to_owned();
            bytes.push(u8::from_str_radix(&hex, 16).ok()?);
            rest = after;
        } else {
            bytes.push(byte);
            rest = tail;
        }
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOT: &str = "86008451362843cdb61d0d11b3cfb8ff";

    #[test]
    fn parses_store_names() {
        let name = format!("core.brave.1000.{BOOT}.15025.1795702407000000.zst");
        let (crash, uid, boot) = parse_name(&name).unwrap();
        assert_eq!(crash.command, "brave");
        assert_eq!(
            (crash.pid, crash.time_us, uid, boot),
            (15025, 1795702407000000, 1000, BOOT)
        );
        let (crash, ..) = parse_name(&format!("core.crystal-comp.1000.{BOOT}.7.1")).unwrap();
        assert_eq!(crash.command, "crystal-comp");
        let (crash, ..) = parse_name(&format!("core.Web\\x20Content.1000.{BOOT}.7.1.zst")).unwrap();
        assert_eq!(crash.command, "Web Content");
    }

    /// Needs systemd-coredump: `cargo test -p crystal-sys -- --ignored live_store`.
    #[test]
    #[ignore]
    fn live_store_wakes_on_a_fresh_crash() {
        use crate::poll::{PollFd, wait};
        let mut watcher = CrashWatcher::open().unwrap();
        let before = watcher.crashes().unwrap().len();
        let mut child = Command::new("sh")
            .args(["-c", "kill -SEGV $$"])
            .spawn()
            .unwrap();
        let pid = child.id();
        let _ = child.wait();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!left.is_zero(), "no dump for {pid}");
            let mut fds = [PollFd::readable(watcher.as_fd())];
            if wait(&mut fds, Some(left)).unwrap() > 0 && watcher.changed().unwrap() {
                let crashes = watcher.crashes().unwrap();
                if let Some(crash) = crashes.iter().find(|crash| crash.pid == pid) {
                    assert_eq!(crash.command, "sh");
                    assert!(crashes.len() > before);
                    break;
                }
            }
        }
    }

    #[test]
    fn rejects_foreign_names() {
        for name in [
            format!(".#core.brave.1000.{BOOT}.1.1"),
            format!("core.brave.x.{BOOT}.1.1"),
            "core.brave.1000.nothex.1.1".to_owned(),
            format!("core.brave.1000.{BOOT}.1"),
            format!("core.brave.1000.{BOOT}.1.1.zst.extra"),
            "coredump.txt".to_owned(),
        ] {
            assert_eq!(parse_name(&name), None, "{name}");
        }
    }
}
