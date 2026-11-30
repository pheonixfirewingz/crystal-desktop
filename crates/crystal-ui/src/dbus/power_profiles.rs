//! Power modes from `power-profiles-daemon`, or from TuneD through its
//! `tuned-ppd` compatibility service (both answer the same API), with
//! TuneD's own interface as a fallback. Without a daemon Crystal switches
//! the firmware platform profile and the CPU energy preference itself
//! ([`crystal_sys::power`]). Short-lived connections only: the modes change
//! when someone picks one, never in the background.
use super::BusKind;
use super::bus::{Bus, PROPERTIES};
use super::value::Value;
use std::io;
use std::time::Duration;

/// The service names of the power-profiles API, newest first.
const SERVICES: [(&str, &str, &str); 2] = [
    (
        "org.freedesktop.UPower.PowerProfiles",
        "/org/freedesktop/UPower/PowerProfiles",
        "org.freedesktop.UPower.PowerProfiles",
    ),
    (
        "net.hadess.PowerProfiles",
        "/net/hadess/PowerProfiles",
        "net.hadess.PowerProfiles",
    ),
];
const TUNED: &str = "com.redhat.tuned";
const TUNED_PATH: &str = "/Tuned";
const TUNED_CONTROL: &str = "com.redhat.tuned.control";
const TIMEOUT: Duration = Duration::from_secs(3);

/// Which daemon answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Backend {
    /// The power-profiles API (`power-saver`, `balanced`, `performance`).
    Profiles(usize),
    /// TuneD's own profiles (`powersave`, `balanced`, `throughput-performance`…).
    Tuned,
    /// No daemon: the firmware profile and CPU energy preference
    /// (`low-power`, `balanced`, `performance`…), written directly.
    Firmware,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PowerModes {
    pub backend: Backend,
    pub active: String,
    pub available: Vec<String>,
}

impl PowerModes {
    /// The profile that saves energy on this backend.
    pub fn saver(&self) -> Option<&str> {
        let wanted: &[&str] = match self.backend {
            Backend::Profiles(_) => &["power-saver"],
            Backend::Tuned => &["powersave", "laptop-battery-powersave"],
            Backend::Firmware => &["low-power", "quiet", "cool"],
        };
        wanted
            .iter()
            .find(|name| self.available.iter().any(|a| a == *name))
            .copied()
    }

    /// The everyday profile.
    pub fn balanced(&self) -> Option<&str> {
        let wanted: &[&str] = match self.backend {
            Backend::Profiles(_) => &["balanced"],
            Backend::Tuned => &["balanced", "desktop"],
            Backend::Firmware => &["balanced"],
        };
        wanted
            .iter()
            .find(|name| self.available.iter().any(|a| a == *name))
            .copied()
    }
}

/// A readable name for a profile.
pub fn label(profile: &str) -> String {
    match profile {
        "power-saver" | "powersave" | "low-power" => "Power saver".into(),
        "balanced" => "Balanced".into(),
        "performance" | "throughput-performance" => "Performance".into(),
        other => {
            let mut text = other.replace(['-', '_'], " ");
            if let Some(first) = text.get(..1) {
                text.replace_range(..1, &first.to_uppercase());
            }
            text
        }
    }
}

/// The modes Crystal switches itself when no daemon runs, if the firmware or
/// CPU offers any and this user may write them.
pub fn firmware() -> Option<PowerModes> {
    let profile = crystal_sys::power::platform_profile()?;
    (profile.writable && !profile.choices.is_empty()).then_some(PowerModes {
        backend: Backend::Firmware,
        active: profile.active,
        available: profile.choices,
    })
}

/// Reads the power modes from whichever daemon runs, else [`firmware`].
pub fn read(bus: &mut Bus) -> Option<PowerModes> {
    read_daemon(bus).or_else(firmware)
}

fn read_daemon(bus: &mut Bus) -> Option<PowerModes> {
    for (index, (service, path, interface)) in SERVICES.iter().enumerate() {
        let Ok(reply) = bus.call_wait(
            service,
            path,
            PROPERTIES,
            "GetAll",
            &[Value::str(*interface)],
            TIMEOUT,
        ) else {
            continue;
        };
        let Some(props) = reply.args.first() else {
            continue;
        };
        let active = props
            .get("ActiveProfile")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let available = props
            .get("Profiles")
            .map(|profiles| {
                profiles
                    .items()
                    .iter()
                    .filter_map(|profile| profile.get("Profile")?.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        return Some(PowerModes {
            backend: Backend::Profiles(index),
            active,
            available,
        });
    }
    let call = |bus: &mut Bus, member: &str| {
        bus.call_wait(TUNED, TUNED_PATH, TUNED_CONTROL, member, &[], TIMEOUT)
            .ok()
    };
    let active = call(bus, "active_profile")?
        .args
        .first()?
        .as_str()?
        .to_owned();
    let available = call(bus, "profiles")
        .and_then(|reply| reply.args.into_iter().next())
        .map(|list| {
            list.items()
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .take(32)
                .collect()
        })
        .unwrap_or_default();
    Some(PowerModes {
        backend: Backend::Tuned,
        active,
        available,
    })
}

/// Switches to `profile`. The power-profiles API lets the active session
/// do this without a password; TuneD may ask polkit for one.
pub fn set(bus: &mut Bus, backend: Backend, profile: &str) -> io::Result<()> {
    match backend {
        Backend::Firmware => crystal_sys::power::set_platform_profile(profile),
        Backend::Profiles(index) => {
            let (service, path, interface) = SERVICES[index.min(SERVICES.len() - 1)];
            bus.call_wait(
                service,
                path,
                PROPERTIES,
                "Set",
                &[
                    Value::str(interface),
                    Value::str("ActiveProfile"),
                    Value::variant(Value::str(profile)),
                ],
                TIMEOUT,
            )
            .map(|_| ())
        }
        Backend::Tuned => {
            let reply = bus.call_wait(
                TUNED,
                TUNED_PATH,
                TUNED_CONTROL,
                "switch_profile",
                &[Value::str(profile)],
                TIMEOUT,
            )?;
            let ok = reply
                .args
                .first()
                .and_then(|result| result.fields().first())
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if ok {
                Ok(())
            } else {
                Err(io::Error::other("TuneD did not switch the profile"))
            }
        }
    }
}

/// Follows Crystal's Power saver switch: the saver profile when on, and
/// back to balanced when off (only if the saver profile is still active,
/// so a mode picked by hand is kept). Returns whether any modes exist.
pub fn follow_power_saver(on: bool) -> io::Result<bool> {
    let mut bus = Bus::open(BusKind::System)?;
    let Some(modes) = read(&mut bus) else {
        return Ok(false);
    };
    let target = if on {
        modes.saver()
    } else if modes.saver() == Some(modes.active.as_str()) {
        modes.balanced()
    } else {
        None
    };
    if let Some(target) = target.filter(|target| *target != modes.active) {
        set(&mut bus, modes.backend, target)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_saver_and_balanced_profiles() {
        let modes = PowerModes {
            backend: Backend::Profiles(0),
            active: "balanced".into(),
            available: vec![
                "power-saver".into(),
                "balanced".into(),
                "performance".into(),
            ],
        };
        assert_eq!(modes.saver(), Some("power-saver"));
        assert_eq!(modes.balanced(), Some("balanced"));
        let tuned = PowerModes {
            backend: Backend::Tuned,
            active: "throughput-performance".into(),
            available: vec!["desktop".into(), "laptop-battery-powersave".into()],
        };
        assert_eq!(tuned.saver(), Some("laptop-battery-powersave"));
        assert_eq!(tuned.balanced(), Some("desktop"));
        let firmware = PowerModes {
            backend: Backend::Firmware,
            active: "performance".into(),
            available: vec!["low-power".into(), "balanced".into(), "performance".into()],
        };
        assert_eq!(firmware.saver(), Some("low-power"));
        assert_eq!(firmware.balanced(), Some("balanced"));
        assert_eq!(label("low-power"), "Power saver");
        assert_eq!(label("power-saver"), "Power saver");
        assert_eq!(label("virtual-guest"), "Virtual guest");
    }
}
