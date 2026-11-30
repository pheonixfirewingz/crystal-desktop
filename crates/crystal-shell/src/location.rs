//! Where the computer is, from GeoClue, for the automatic time zone and the
//! Night Light sunset schedule.
//!
//! Only with Location services on (Refract › Privacy & Security). The shell
//! asks once when the network connection changes (travel means a new
//! network), at most every [`MIN_INTERVAL`], on a short-lived thread: it
//! starts a city-accuracy GeoClue client, waits for the first fix, and
//! stops it, so GeoClue does not keep scanning. Nothing runs while idle.
//! The shell is also GeoClue's agent ([`crate::geo_agent`]), so this
//! request is approved by the shell itself.
//!
//! The fix, rounded to 0.1° (about 10 km), becomes `night_light_location`.
//! With "Set time zone automatically" on, the nearest tz database zone is
//! handed to timedated (`session/50-crystal-timezone.rules` lets the active
//! local user do so without a password).

use crystal_sys::fd::BorrowedFd;
use crystal_sys::poll::PollFd;
use crystal_ui::dbus::{Bus, BusKind, Value};
use crystal_ui::task::Task;
use std::io;
use std::time::{Duration, Instant};

const GEOCLUE: &str = "org.freedesktop.GeoClue2";
const MANAGER_PATH: &str = "/org/freedesktop/GeoClue2/Manager";
const MANAGER: &str = "org.freedesktop.GeoClue2.Manager";
const CLIENT: &str = "org.freedesktop.GeoClue2.Client";
const LOCATION: &str = "org.freedesktop.GeoClue2.Location";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// `GCLUE_ACCURACY_LEVEL_CITY`: enough for a time zone and the sun.
const ACCURACY_CITY: u32 = 4;
const TIMEOUT: Duration = Duration::from_secs(5);
/// How long to wait for the first fix.
const FIX_TIMEOUT: Duration = Duration::from_secs(30);
/// Fewest minutes between two lookups.
const MIN_INTERVAL: Duration = Duration::from_secs(15 * 60);

#[derive(Default)]
pub struct Locator {
    task: Option<Task<Option<(f64, f64)>>>,
    last: Option<Instant>,
}

impl Locator {
    /// Starts a lookup unless one runs or ran recently.
    pub fn request(&mut self) {
        if self.task.is_some() || self.last.is_some_and(|at| at.elapsed() < MIN_INTERVAL) {
            return;
        }
        self.last = Some(Instant::now());
        self.task = Task::spawn("crystal-geoclue", || locate().ok()).ok();
    }

    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.task.as_ref().map(Task::as_fd)
    }

    /// The finished lookup: `Some(None)` when GeoClue gave nothing.
    pub fn take(&mut self) -> Option<Option<(f64, f64)>> {
        let result = self.task.as_ref()?.take()?;
        self.task = None;
        Some(result)
    }
}

/// `LAT,LON` rounded to 0.1°.
pub fn rounded(latitude: f64, longitude: f64) -> String {
    format!("{latitude:.1},{longitude:.1}")
}

fn property(bus: &mut Bus, path: &str, interface: &str, name: &str) -> Option<Value> {
    bus.call_wait(
        GEOCLUE,
        path,
        PROPERTIES,
        "Get",
        &[Value::str(interface), Value::str(name)],
        TIMEOUT,
    )
    .ok()?
    .args
    .into_iter()
    .next()
}

fn set(bus: &mut Bus, path: &str, name: &str, value: Value) -> io::Result<()> {
    bus.call_wait(
        GEOCLUE,
        path,
        PROPERTIES,
        "Set",
        &[Value::str(CLIENT), Value::str(name), Value::variant(value)],
        TIMEOUT,
    )
    .map(|_| ())
}

fn locate() -> io::Result<(f64, f64)> {
    let mut bus = Bus::open(BusKind::System)?;
    let reply = bus.call_wait(GEOCLUE, MANAGER_PATH, MANAGER, "GetClient", &[], TIMEOUT)?;
    let client = reply
        .args
        .first()
        .and_then(Value::as_str)
        .ok_or_else(|| io::Error::other("GeoClue sent no client"))?
        .to_owned();
    set(&mut bus, &client, "DesktopId", Value::str("crystal-shell"))?;
    set(
        &mut bus,
        &client,
        "RequestedAccuracyLevel",
        Value::U32(ACCURACY_CITY),
    )?;
    bus.add_match(&format!(
        "type='signal',sender='{GEOCLUE}',interface='{CLIENT}',member='LocationUpdated',path='{client}'"
    ))?;
    bus.call_wait(GEOCLUE, &client, CLIENT, "Start", &[], TIMEOUT)?;
    let fix = wait_for_fix(&mut bus);
    let _ = bus.call_wait(GEOCLUE, &client, CLIENT, "Stop", &[], TIMEOUT);
    let location = fix?;
    let coordinate = |bus: &mut Bus, name| {
        property(bus, &location, LOCATION, name).and_then(|value| match value.unvariant() {
            Value::F64(degrees) => Some(*degrees),
            _ => None,
        })
    };
    match (
        coordinate(&mut bus, "Latitude"),
        coordinate(&mut bus, "Longitude"),
    ) {
        (Some(latitude), Some(longitude))
            if (-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude) =>
        {
            Ok((latitude, longitude))
        }
        _ => Err(io::Error::other("GeoClue sent no coordinates")),
    }
}

/// The new location object's path from the first `LocationUpdated`.
fn wait_for_fix(bus: &mut Bus) -> io::Result<String> {
    let deadline = Instant::now() + FIX_TIMEOUT;
    loop {
        for message in bus.receive()? {
            if message.is_signal(CLIENT, "LocationUpdated")
                && let Some(path) = message.args.get(1).and_then(Value::as_str)
            {
                return Ok(path.to_owned());
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "no location fix"));
        }
        let mut fds = [PollFd::readable(crystal_sys::fd::AsFd::as_fd(&*bus))];
        crystal_sys::poll::wait(&mut fds, Some(remaining))?;
    }
}

/// Sets the system time zone through timedated, without asking for a
/// password (the shipped Polkit rule allows the active local user).
pub fn set_timezone(zone: String) {
    let _ = std::thread::Builder::new()
        .name("crystal-timezone".into())
        .spawn(move || {
            if let Ok(mut bus) = Bus::open(BusKind::System) {
                let _ = bus.call_wait(
                    "org.freedesktop.timedate1",
                    "/org/freedesktop/timedate1",
                    "org.freedesktop.timedate1",
                    "SetTimezone",
                    &[Value::str(zone), Value::Bool(false)],
                    TIMEOUT,
                );
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locations_are_rounded_to_a_tenth_of_a_degree() {
        assert_eq!(rounded(48.8566, 2.3522), "48.9,2.4");
        assert_eq!(rounded(-33.8688, 151.2093), "-33.9,151.2");
        assert_eq!(
            crystal_config::parse_location(&rounded(51.5, -0.12)),
            Some((51.5, -0.1))
        );
    }
}
