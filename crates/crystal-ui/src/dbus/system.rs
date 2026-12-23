//! Small system-bus services: backlight fallback through logind when sysfs
//! is not writable, and the time zone and network time through timedated.
use super::bus::{Bus, Kind, Message, PROPERTIES, error_of};
use super::value::Value;
use std::io;

const LOGIN: &str = "org.freedesktop.login1";
const SESSION: &str = "org.freedesktop.login1.Session";
const TIMEDATE: &str = "org.freedesktop.timedate1";
const TIMEDATE_PATH: &str = "/org/freedesktop/timedate1";

/// Sets the backlight to `percent`. The sysfs node is written directly when
/// this user may; otherwise logind sets it for the active session (no
/// privileges or udev rule needed). `bus` is a system-bus connection the
/// caller keeps; without one a short-lived connection is opened.
pub fn set_brightness(bus: Option<&mut Bus>, percent: u8) -> io::Result<()> {
    let backlight = crystal_sys::power::backlight()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No backlight"))?;
    if backlight.writable {
        return crystal_sys::power::set_brightness(percent);
    }
    let args = [
        Value::str("backlight"),
        Value::str(backlight.name.clone()),
        Value::U32(backlight.level(percent)),
    ];
    let path = "/org/freedesktop/login1/session/auto";
    match bus {
        // Slider drags send many levels; nothing waits for the replies.
        Some(bus) => bus.call_no_reply(LOGIN, path, SESSION, "SetBrightness", &args),
        None => {
            let mut bus = Bus::open(super::BusKind::System)?;
            bus.call_wait(
                LOGIN,
                path,
                SESSION,
                "SetBrightness",
                &args,
                std::time::Duration::from_secs(2),
            )
            .map(|_| ())
        }
    }
}

/// Sets the system time zone through timedated on a connection of its
/// own and waits up to `timeout` for the answer, without asking for a
/// password: it succeeds where a polkit rule already allows it (the
/// first-run setup as root, the shell for the active local user).
pub fn set_timezone_unattended(zone: &str, timeout: std::time::Duration) -> io::Result<()> {
    let mut bus = Bus::open(super::BusKind::System)?;
    bus.call_wait(
        TIMEDATE,
        TIMEDATE_PATH,
        TIMEDATE,
        "SetTimezone",
        &[Value::str(zone), Value::Bool(false)],
        timeout,
    )
    .map(|_| ())
}

#[derive(Clone, Copy, Debug)]
enum Pending {
    Properties,
    Change(&'static str),
}

/// timedated's time zone and network-time switch. Changing them needs
/// administrator approval through polkit.
#[derive(Default)]
pub struct TimeDate {
    pub present: bool,
    pub timezone: String,
    pub ntp: bool,
    pub can_ntp: bool,
    pub error: Option<String>,
    pending: Vec<(u32, Pending)>,
}

impl std::fmt::Debug for TimeDate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimeDate")
            .field("present", &self.present)
            .field("timezone", &self.timezone)
            .field("ntp", &self.ntp)
            .field("can_ntp", &self.can_ntp)
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

impl TimeDate {
    pub fn start(&mut self, bus: &mut Bus) -> io::Result<()> {
        bus.add_match(&format!(
            "type='signal',sender='{TIMEDATE}',interface='{PROPERTIES}',path='{TIMEDATE_PATH}'"
        ))?;
        let serial = bus.get_all(TIMEDATE, TIMEDATE_PATH, TIMEDATE)?;
        self.pending.push((serial, Pending::Properties));
        Ok(())
    }

    pub fn set_timezone(&mut self, bus: &mut Bus, zone: &str) -> io::Result<()> {
        let serial = bus.call_interactive(
            TIMEDATE,
            TIMEDATE_PATH,
            TIMEDATE,
            "SetTimezone",
            &[Value::str(zone), Value::Bool(true)],
        )?;
        self.track(serial, Pending::Change("The time zone was not changed"));
        Ok(())
    }

    pub fn set_ntp(&mut self, bus: &mut Bus, on: bool) -> io::Result<()> {
        let serial = bus.call_interactive(
            TIMEDATE,
            TIMEDATE_PATH,
            TIMEDATE,
            "SetNTP",
            &[Value::Bool(on), Value::Bool(true)],
        )?;
        self.track(serial, Pending::Change("Network time was not changed"));
        Ok(())
    }

    fn track(&mut self, serial: u32, pending: Pending) {
        if self.pending.len() >= 16 {
            self.pending.remove(0);
        }
        self.pending.push((serial, pending));
    }

    fn apply(&mut self, properties: &Value) {
        if let Some(zone) = properties.get("Timezone").and_then(Value::as_str) {
            self.timezone = zone.chars().take(64).collect();
        }
        if let Some(ntp) = properties.get("NTP").and_then(Value::as_bool) {
            self.ntp = ntp;
        }
        if let Some(can) = properties.get("CanNTP").and_then(Value::as_bool) {
            self.can_ntp = can;
        }
    }

    pub fn handle(&mut self, message: &Message) -> bool {
        if message.kind == Some(Kind::Signal) {
            if message.path == TIMEDATE_PATH
                && message.member == "PropertiesChanged"
                && message.args.first().and_then(Value::as_str) == Some(TIMEDATE)
                && let Some(changed) = message.args.get(1)
            {
                self.apply(changed);
                return true;
            }
            return false;
        }
        let Some(index) = message
            .reply_serial
            .and_then(|serial| self.pending.iter().position(|(s, _)| *s == serial))
        else {
            return false;
        };
        let (_, pending) = self.pending.remove(index);
        match (pending, message.kind) {
            (Pending::Properties, Some(Kind::Return)) => {
                self.present = true;
                if let Some(properties) = message.args.first() {
                    self.apply(properties);
                }
            }
            (Pending::Properties, _) => self.error = Some(error_of(message).to_string()),
            (Pending::Change(context), Some(Kind::Error)) => {
                let error = error_of(message);
                self.error = Some(if error.kind() == io::ErrorKind::PermissionDenied {
                    format!(
                        "{context}: this needs administrator approval, and no polkit agent answered"
                    )
                } else {
                    format!("{context}: {error}")
                });
            }
            (Pending::Change(_), _) => self.error = None,
        }
        true
    }
}

const SYSTEMD: &str = "org.freedesktop.systemd1";
const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
const SYSTEMD_MANAGER: &str = "org.freedesktop.systemd1.Manager";

/// Sets and unsets variables in the session's activation environment, so
/// services D-Bus or systemd start from now on see them, and restarts
/// the portal frontend when `restart_portal` so the ProxyResolver portal
/// follows. Each step is best effort: without systemd only the D-Bus
/// daemon's environment changes.
pub fn update_session_environment(
    set: &[(String, String)],
    unset: &[String],
    restart_portal: bool,
) -> io::Result<()> {
    let timeout = std::time::Duration::from_secs(3);
    let mut bus = Bus::open(super::BusKind::Session)?;
    let strings = |items: Vec<String>| Value::Array {
        item: "s".into(),
        items: items.into_iter().map(Value::Str).collect(),
    };
    let systemd = bus.call_wait(
        SYSTEMD,
        SYSTEMD_PATH,
        SYSTEMD_MANAGER,
        "UnsetAndSetEnvironment",
        &[
            strings(unset.to_vec()),
            strings(
                set.iter()
                    .map(|(name, value)| format!("{name}={value}"))
                    .collect(),
            ),
        ],
        timeout,
    );
    // dbus-daemon cannot unset a variable; an empty value is the nearest.
    let entries = set
        .iter()
        .cloned()
        .chain(unset.iter().map(|name| (name.clone(), String::new())))
        .map(|(name, value)| (Value::Str(name), Value::Str(value)))
        .collect();
    let daemon = bus.call_wait(
        super::bus::DBUS,
        "/org/freedesktop/DBus",
        super::bus::DBUS,
        "UpdateActivationEnvironment",
        &[Value::Dict {
            key: "s".into(),
            value: "s".into(),
            entries,
        }],
        timeout,
    );
    if systemd.is_ok() && restart_portal {
        bus.call_wait(
            SYSTEMD,
            SYSTEMD_PATH,
            SYSTEMD_MANAGER,
            "TryRestartUnit",
            &[
                Value::str("xdg-desktop-portal.service"),
                Value::str("replace"),
            ],
            timeout,
        )?;
    }
    systemd.or(daemon).map(|_| ())
}
