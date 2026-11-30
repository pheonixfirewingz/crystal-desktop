//! Thunderbolt and USB4 device authorization on the Privacy & Security
//! page, through `boltd` (`org.freedesktop.bolt`).
//!
//! The device list is read when the page opens and after each change.
//! Allowing a device enrols it with bolt's default policy, so it is
//! authorized now and whenever it is plugged in again; forgetting it makes
//! it ask again. boltd asks Polkit (Crystal's agent) when it needs an
//! administrator. Without boltd or Thunderbolt hardware the section hides.

use crate::admin::Task;
use crystal_sys::fd::BorrowedFd;
use crystal_ui::dbus::{Bus, BusKind, Value};
use std::time::Duration;

const BOLT: &str = "org.freedesktop.bolt";
const MANAGER_PATH: &str = "/org/freedesktop/bolt";
const MANAGER: &str = "org.freedesktop.bolt1.Manager";
const DEVICE: &str = "org.freedesktop.bolt1.Device";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const TIMEOUT: Duration = Duration::from_secs(5);
/// Authorizing may wait for Polkit to ask for a password.
const AUTH_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_DEVICES: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub uid: String,
    pub name: String,
    pub vendor: String,
    /// bolt's status: `disconnected`, `connected` (not authorized),
    /// `authorizing`, `authorized`, `auth-error`.
    pub status: String,
    /// Enrolled: authorized automatically when plugged in.
    pub stored: bool,
}

impl Device {
    pub fn title(&self) -> String {
        if self.vendor.is_empty() || self.name.starts_with(&self.vendor) {
            self.name.clone()
        } else {
            format!("{} {}", self.vendor, self.name)
        }
    }

    pub fn waiting(&self) -> bool {
        matches!(self.status.as_str(), "connected" | "auth-error")
    }

    pub fn state(&self) -> &'static str {
        match (self.status.as_str(), self.stored) {
            ("authorized", true) => "Allowed · connected",
            ("authorized", false) => "Connected for now",
            ("authorizing", _) => "Allowing…",
            ("connected", _) => "Waiting for your approval",
            ("auth-error", _) => "Could not be allowed",
            (_, true) => "Allowed · not connected",
            _ => "Not connected",
        }
    }
}

pub enum Job {
    Allow(String),
    Forget(String),
}

pub struct Thunderbolt {
    /// `None` until read; empty without boltd or devices.
    pub devices: Option<Vec<Device>>,
    loader: Option<Task<Vec<Device>>>,
    job: Option<Task<Result<String, String>>>,
    pub status: Option<String>,
}

impl Thunderbolt {
    pub fn open() -> Self {
        let mut this = Self {
            devices: None,
            loader: None,
            job: None,
            status: None,
        };
        this.reload();
        this
    }

    fn reload(&mut self) {
        self.loader = Task::spawn("refract-bolt", read_devices).ok();
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub fn start(&mut self, job: Job) {
        if self.busy() {
            return;
        }
        self.job = Task::spawn("refract-bolt-job", move || {
            run_job(job).map_err(|error| match error.kind() {
                std::io::ErrorKind::PermissionDenied => {
                    "Your account is not allowed to authorize devices".to_owned()
                }
                _ => error.to_string(),
            })
        })
        .ok();
    }

    pub fn fds(&self) -> (Option<BorrowedFd<'_>>, Option<BorrowedFd<'_>>) {
        (
            self.loader.as_ref().map(Task::as_fd),
            self.job.as_ref().map(Task::as_fd),
        )
    }

    pub fn ready(&mut self) -> bool {
        let mut changed = false;
        if let Some(devices) = self.loader.as_ref().and_then(Task::take) {
            self.devices = Some(devices);
            self.loader = None;
            changed = true;
        }
        if let Some(result) = self.job.as_ref().and_then(Task::take) {
            self.job = None;
            self.status = Some(result.unwrap_or_else(|error| error));
            self.reload();
            changed = true;
        }
        changed
    }
}

fn run_job(job: Job) -> std::io::Result<String> {
    let mut bus = Bus::open(BusKind::System)?;
    match job {
        Job::Allow(uid) => {
            bus.call_wait(
                BOLT,
                MANAGER_PATH,
                MANAGER,
                "EnrollDevice",
                &[Value::str(&uid), Value::str("default"), Value::str("")],
                AUTH_TIMEOUT,
            )?;
            Ok("The device is allowed, now and when you plug it in again.".into())
        }
        Job::Forget(uid) => {
            bus.call_wait(
                BOLT,
                MANAGER_PATH,
                MANAGER,
                "ForgetDevice",
                &[Value::str(&uid)],
                AUTH_TIMEOUT,
            )?;
            Ok("The device will ask again the next time it is plugged in.".into())
        }
    }
}

fn device(properties: &Value) -> Option<Device> {
    let text = |key: &str| {
        properties
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .chars()
            .take(80)
            .collect::<String>()
    };
    // The computer's own controller is listed too.
    if text("Type") == "host" {
        return None;
    }
    let uid = text("Uid");
    (!uid.is_empty()).then(|| Device {
        uid,
        name: text("Name"),
        vendor: text("Vendor"),
        status: text("Status"),
        stored: properties
            .get("Stored")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

/// Peripherals boltd knows: connected ones and enrolled ones.
fn read_devices() -> Vec<Device> {
    let Ok(mut bus) = Bus::open(BusKind::System) else {
        return Vec::new();
    };
    let Ok(reply) = bus.call_wait(BOLT, MANAGER_PATH, MANAGER, "ListDevices", &[], TIMEOUT) else {
        return Vec::new();
    };
    let paths: Vec<String> = reply
        .args
        .first()
        .map(|list| {
            list.items()
                .iter()
                .filter_map(Value::as_str)
                .take(MAX_DEVICES)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let mut devices: Vec<Device> = paths
        .iter()
        .filter_map(|path| {
            let reply = bus
                .call_wait(
                    BOLT,
                    path,
                    PROPERTIES,
                    "GetAll",
                    &[Value::str(DEVICE)],
                    TIMEOUT,
                )
                .ok()?;
            device(reply.args.first()?)
        })
        .collect();
    devices.sort_by(|a, b| {
        b.waiting()
            .cmp(&a.waiting())
            .then(a.title().cmp(&b.title()))
    });
    devices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_peripherals_and_skips_the_host() {
        let dock = Value::properties([
            ("Uid", Value::str("c4010000-0070-8718-23f2-8c0e40f41105")),
            ("Name", Value::str("Thunderbolt Dock")),
            ("Vendor", Value::str("Lenovo")),
            ("Type", Value::str("peripheral")),
            ("Status", Value::str("connected")),
            ("Stored", Value::Bool(false)),
        ]);
        let device = device(&dock).unwrap();
        assert_eq!(device.title(), "Lenovo Thunderbolt Dock");
        assert!(device.waiting());
        assert_eq!(device.state(), "Waiting for your approval");
        let host = Value::properties([("Uid", Value::str("x")), ("Type", Value::str("host"))]);
        assert!(super::device(&host).is_none());
    }
}
