//! Small system-bus services: the backlight and sleep inhibitors through
//! logind, and the time zone and network time through timedated.
use super::bus::{Bus, Kind, Message, PROPERTIES, error_of};
use super::value::Value;
use crystal_sys::fd::OwnedFd;
use std::io;

const LOGIN: &str = "org.freedesktop.login1";
const LOGIN_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
const TIMEDATE: &str = "org.freedesktop.timedate1";
const TIMEDATE_PATH: &str = "/org/freedesktop/timedate1";

/// Acquires a systemd-logind block inhibitor for idle and system sleep.
/// Keeping the returned descriptor open holds the lock with zero wakeups;
/// dropping it releases the lock immediately.
pub fn inhibit_sleep(who: &str, why: &str) -> io::Result<OwnedFd> {
    let mut bus = Bus::open_with_fds(super::BusKind::System)?;
    let args = [
        Value::str("idle:sleep"),
        Value::str(who),
        Value::str(why),
        Value::str("block"),
    ];
    let (reply, mut fds) = bus.call_wait_with_fds(
        LOGIN,
        LOGIN_PATH,
        MANAGER,
        "Inhibit",
        &args,
        std::time::Duration::from_secs(2),
    )?;
    let index = match reply.args.first() {
        Some(Value::Fd(index)) => *index as usize,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "logind Inhibit did not return a file descriptor",
            ));
        }
    };
    if index >= fds.len() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "logind Inhibit descriptor index out of range",
        ));
    }
    Ok(fds.swap_remove(index))
}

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
