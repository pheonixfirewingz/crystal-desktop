//! Firmware updates on the Software Update page, through `fwupd`.
//!
//! The device list and available releases come from the daemon over D-Bus
//! (`org.freedesktop.fwupd`) when the page opens, from metadata fwupd
//! already has. "Check for updates" first runs `fwupdmgr refresh` to fetch
//! new metadata. Installing runs `fwupdmgr update DEVICE --json`: fwupdmgr
//! downloads the release and the daemon asks Polkit (Crystal's agent) for an
//! administrator. `--json` turns off every prompt, so no report is uploaded.

use crate::admin::Task;
use crystal_sys::fd::BorrowedFd;
use crystal_ui::dbus::{Bus, BusKind, Value};
use std::process::{Command, Stdio};
use std::time::Duration;

const FWUPD: &str = "org.freedesktop.fwupd";
const TIMEOUT: Duration = Duration::from_secs(10);
/// `FWUPD_DEVICE_FLAG_UPDATABLE`.
const UPDATABLE: u64 = 1 << 1;
/// Devices checked for releases at most.
const MAX_DEVICES: usize = 64;

/// A device with a newer firmware release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FirmwareUpdate {
    pub device_id: String,
    pub name: String,
    pub vendor: String,
    pub current: String,
    pub available: String,
    pub summary: String,
}

impl FirmwareUpdate {
    pub fn title(&self) -> String {
        if self.vendor.is_empty() || self.name.starts_with(&self.vendor) {
            self.name.clone()
        } else {
            format!("{} {}", self.vendor, self.name)
        }
    }
}

/// What fwupd reported.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// fwupd answered on the system bus.
    pub available: bool,
    pub updatable_devices: usize,
    pub updates: Vec<FirmwareUpdate>,
}

pub struct Firmware {
    pub snapshot: Option<Snapshot>,
    loader: Option<Task<Snapshot>>,
    job: Option<Task<String>>,
    /// The device being updated.
    pub installing: Option<String>,
    pub status: Option<String>,
}

impl Firmware {
    pub fn open() -> Self {
        let mut this = Self {
            snapshot: None,
            loader: None,
            job: None,
            installing: None,
            status: None,
        };
        this.load(false);
        this
    }

    /// Reads devices and releases; `refresh` fetches new metadata first.
    pub fn load(&mut self, refresh: bool) {
        if self.loader.is_some() || self.job.is_some() {
            return;
        }
        if refresh && !self.snapshot.as_ref().is_some_and(|s| s.available) {
            return;
        }
        self.loader = Task::spawn("refract-fwupd", move || {
            if refresh {
                let _ = fwupdmgr(&["refresh"]);
            }
            read_snapshot()
        })
        .ok();
    }

    pub fn busy(&self) -> bool {
        self.loader.is_some() || self.job.is_some()
    }

    pub fn install(&mut self, device_id: String) {
        if self.busy() {
            return;
        }
        let Some(update) = self
            .snapshot
            .as_ref()
            .and_then(|s| s.updates.iter().find(|u| u.device_id == device_id))
            .cloned()
        else {
            return;
        };
        self.installing = Some(device_id);
        self.job = Task::spawn("refract-fwupd-install", move || install(&update)).ok();
    }

    pub fn fds(&self) -> (Option<BorrowedFd<'_>>, Option<BorrowedFd<'_>>) {
        (
            self.loader.as_ref().map(Task::as_fd),
            self.job.as_ref().map(Task::as_fd),
        )
    }

    pub fn ready(&mut self) -> bool {
        let mut changed = false;
        if let Some(snapshot) = self.loader.as_ref().and_then(Task::take) {
            self.snapshot = Some(snapshot);
            self.loader = None;
            changed = true;
        }
        if let Some(message) = self.job.as_ref().and_then(Task::take) {
            self.job = None;
            self.installing = None;
            // Empty when the authentication dialog was dismissed.
            self.status = (!message.is_empty()).then_some(message);
            self.load(false);
            changed = true;
        }
        changed
    }
}

fn fwupdmgr(args: &[&str]) -> std::io::Result<(i32, String)> {
    let mut command = Command::new("fwupdmgr");
    command
        .args(args)
        .args(["--json", "--no-unreported-check", "--no-remote-check"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let output = crystal_sys::process::spawn(&mut command)?.wait_with_output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let last = stderr
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    Ok((output.status.code().unwrap_or(-1), last))
}

fn install(update: &FirmwareUpdate) -> String {
    let title = update.title();
    match fwupdmgr(&[
        "update",
        &update.device_id,
        "--no-reboot-check",
        "--no-metadata-check",
    ]) {
        Ok((0, _)) => format!(
            "{title} was updated to {}. Some firmware finishes installing when you restart.",
            update.available
        ),
        Ok((_, reason)) if reason.to_lowercase().contains("not authorized") => {
            "Your account is not allowed to update firmware.".into()
        }
        Ok((_, reason)) if reason.to_lowercase().contains("dismissed") => String::new(),
        Ok((code, reason)) if reason.is_empty() => {
            format!("Updating {title} failed (exit {code}).")
        }
        Ok((_, reason)) => format!("Updating {title} failed: {reason}"),
        Err(error) => format!("fwupdmgr could not start: {error}"),
    }
}

fn text(entry: &Value, key: &str) -> String {
    entry
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .chars()
        .take(160)
        .collect()
}

fn flags(entry: &Value) -> u64 {
    match entry.get("Flags") {
        Some(Value::U64(flags)) => *flags,
        Some(other) => other
            .as_i64()
            .and_then(|f| u64::try_from(f).ok())
            .unwrap_or(0),
        None => 0,
    }
}

/// Devices fwupd can update and the newest release for each.
fn read_snapshot() -> Snapshot {
    let Ok(mut bus) = Bus::open(BusKind::System) else {
        return Snapshot::default();
    };
    let Ok(reply) = bus.call_wait(FWUPD, "/", FWUPD, "GetDevices", &[], TIMEOUT) else {
        return Snapshot::default();
    };
    let devices: Vec<Value> = reply
        .args
        .first()
        .map(|list| {
            list.items()
                .iter()
                .filter(|device| flags(device) & UPDATABLE != 0)
                .take(MAX_DEVICES)
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let mut snapshot = Snapshot {
        available: true,
        updatable_devices: devices.len(),
        updates: Vec::new(),
    };
    for device in &devices {
        let id = text(device, "DeviceId");
        // fwupd answers "nothing to do" with an error.
        let Ok(releases) = bus.call_wait(
            FWUPD,
            "/",
            FWUPD,
            "GetUpgrades",
            &[Value::str(&id)],
            TIMEOUT,
        ) else {
            continue;
        };
        if let Some(release) = releases.args.first().and_then(|list| list.items().first()) {
            snapshot.updates.push(FirmwareUpdate {
                device_id: id,
                name: text(device, "Name"),
                vendor: text(device, "Vendor"),
                current: text(device, "Version"),
                available: text(release, "Version"),
                summary: text(release, "Summary"),
            });
        }
    }
    snapshot
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_device_flags_and_titles() {
        let device = Value::properties([
            ("Flags", Value::U64(UPDATABLE | 1)),
            ("Name", Value::str("Thunderbolt Controller")),
        ]);
        assert_ne!(flags(&device) & UPDATABLE, 0);
        assert_eq!(text(&device, "Name"), "Thunderbolt Controller");
        assert_eq!(flags(&Value::properties([])), 0);
        let update = FirmwareUpdate {
            device_id: "x".into(),
            name: "Intel Management Engine".into(),
            vendor: "Intel".into(),
            current: "1".into(),
            available: "2".into(),
            summary: String::new(),
        };
        assert_eq!(update.title(), "Intel Management Engine");
        let other = FirmwareUpdate {
            vendor: "Lenovo".into(),
            name: "System Firmware".into(),
            ..update
        };
        assert_eq!(other.title(), "Lenovo System Firmware");
    }
}
