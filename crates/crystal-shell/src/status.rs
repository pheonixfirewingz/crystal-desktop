//! Status values shown by the taskbar's status button and Quick Settings:
//! clock, battery, backlight, network, and the default audio sink.
//!
//! Each value has its own refresh, called by its event source: kernel
//! uevents (`power_supply`, `backlight`), PulseAudio subscribe events, and
//! the clock's minute deadline, which also samples whatever has no event
//! source. Every refresh reports whether anything visible changed.

use crystal_ui::pulse;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// Connected Wi-Fi SSID, `"Wired"`, or `None` when offline.
    pub network: Option<String>,
    pub sink: Option<pulse::SinkState>,
    pub battery: Option<Battery>,
    /// Backlight in percent, when the panel has one.
    pub brightness: Option<u8>,
    /// `12:57`.
    pub clock: String,
    /// `Thu 19 Nov`.
    pub date: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
    /// Estimated minutes until empty while discharging.
    pub minutes_left: Option<u32>,
}

fn deterministic() -> bool {
    std::env::var_os("CRYSTAL_DETERMINISTIC").is_some()
}

impl Status {
    /// Reads every source once.
    pub fn read() -> Self {
        let mut status = Self {
            network: None,
            sink: None,
            battery: None,
            brightness: None,
            clock: String::new(),
            date: String::new(),
        };
        status.refresh_clock();
        status.refresh_power();
        status.refresh_backlight();
        status.refresh_network();
        status.refresh_sink();
        status
    }

    pub fn refresh_clock(&mut self) -> bool {
        let (clock, date) = if deterministic() {
            ("09:41".to_owned(), "Thu 19 Nov".to_owned())
        } else {
            (local_clock(), local_date())
        };
        let changed = clock != self.clock || date != self.date;
        self.clock = clock;
        self.date = date;
        changed
    }

    pub fn refresh_power(&mut self) -> bool {
        let battery = if deterministic() {
            Some(Battery {
                percent: 84,
                charging: false,
                minutes_left: Some(370),
            })
        } else {
            battery()
        };
        std::mem::replace(&mut self.battery, battery) != self.battery
    }

    pub fn refresh_backlight(&mut self) -> bool {
        let brightness = if deterministic() {
            Some(80)
        } else {
            brightness()
        };
        std::mem::replace(&mut self.brightness, brightness) != self.brightness
    }

    pub fn refresh_network(&mut self) -> bool {
        let network = if deterministic() {
            Some("crystal-home".to_owned())
        } else {
            network_status()
        };
        std::mem::replace(&mut self.network, network) != self.network
    }

    pub fn refresh_sink(&mut self) -> bool {
        let sink = if deterministic() {
            Some(pulse::SinkState {
                index: 0,
                name: "crystal.deterministic".into(),
                volumes: vec![39_322, 39_322],
                muted: false,
            })
        } else {
            pulse::read_default_sink().ok()
        };
        std::mem::replace(&mut self.sink, sink) != self.sink
    }

    /// Volume in percent (0–100), or `None` without an audio server.
    pub fn volume(&self) -> Option<u8> {
        self.sink.as_ref().map(|sink| sink.percent().min(100) as u8)
    }

    pub fn muted(&self) -> bool {
        self.sink.as_ref().is_some_and(|sink| sink.muted) || self.volume() == Some(0)
    }

    /// The footer line: `84% · about 6 h 10 min left`.
    pub fn battery_line(&self) -> Option<String> {
        let battery = self.battery?;
        let detail = if battery.charging {
            Some("charging".to_owned())
        } else {
            battery
                .minutes_left
                .map(|minutes| match (minutes / 60, minutes % 60) {
                    (0, m) => format!("about {m} min left"),
                    (h, 0) => format!("about {h} h left"),
                    (h, m) => format!("about {h} h {m} min left"),
                })
        };
        Some(match detail {
            Some(detail) => format!("{}% · {detail}", battery.percent),
            None => format!("{}%", battery.percent),
        })
    }
}

fn network_status() -> Option<String> {
    wpa_supplicant_status().or_else(|| network_link_up().then(|| "Wired".into()))
}

fn network_link_up() -> bool {
    std::fs::read_dir("/sys/class/net")
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name() != "lo")
        .any(|entry| {
            std::fs::read_to_string(entry.path().join("operstate"))
                .is_ok_and(|state| state.trim() == "up")
        })
}

fn wpa_supplicant_status() -> Option<String> {
    let control_directory = std::env::var_os("CRYSTAL_WPA_CTRL")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/run/wpa_supplicant"));
    wpa_supplicant_status_in(&control_directory)
}

fn wpa_supplicant_status_in(control_directory: &std::path::Path) -> Option<String> {
    use crystal_sys::net::UnixDatagram;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SOCKET_SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let interfaces = std::fs::read_dir(control_directory).ok()?;
    for interface in interfaces.filter_map(Result::ok) {
        if !interface
            .file_type()
            .is_ok_and(|kind| crystal_sys::fs::is_socket(&kind))
        {
            continue;
        }
        let control = interface.path();
        let sequence = SOCKET_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let local = std::env::temp_dir().join(format!(
            "crystal-wpa-{}-{sequence}.sock",
            std::process::id()
        ));
        let socket = match UnixDatagram::bind(&local) {
            Ok(socket) => socket,
            Err(_) => continue,
        };
        let _cleanup = SocketCleanup(local);
        socket
            .set_read_timeout(Some(std::time::Duration::from_millis(40)))
            .ok()?;
        if socket.connect(&control).is_err() || socket.send(b"STATUS").is_err() {
            continue;
        }
        let mut response = [0u8; 4096];
        let Ok(length) = socket.recv(&mut response) else {
            continue;
        };
        if let Some(status) = std::str::from_utf8(&response[..length])
            .ok()
            .and_then(parse_wpa_status)
        {
            return Some(status);
        }
    }
    None
}

fn parse_wpa_status(status: &str) -> Option<String> {
    status
        .lines()
        .any(|line| line == "wpa_state=COMPLETED")
        .then(|| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("ssid="))
                .filter(|ssid| !ssid.is_empty())
                .map_or_else(|| "Wi-Fi".into(), str::to_owned)
        })
}

struct SocketCleanup(std::path::PathBuf);

impl Drop for SocketCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn battery() -> Option<Battery> {
    std::fs::read_dir("/sys/class/power_supply")
        .ok()?
        .filter_map(Result::ok)
        .find_map(|entry| {
            let read = |name: &str| std::fs::read_to_string(entry.path().join(name)).ok();
            let number = |name: &str| read(name)?.trim().parse::<u64>().ok();
            if read("type")?.trim() != "Battery" {
                return None;
            }
            let percent = read("capacity")?.trim().parse::<u8>().ok()?.min(100);
            let charging = read("status").is_some_and(|status| {
                matches!(status.trim(), "Charging" | "Full" | "Not charging")
            });
            // Energy (µWh / µW) or charge (µAh / µA) over the present rate.
            let minutes_left = (!charging)
                .then(|| {
                    let (amount, rate) = number("energy_now")
                        .zip(number("power_now"))
                        .or_else(|| number("charge_now").zip(number("current_now")))?;
                    (rate > 0).then(|| (amount * 60 / rate) as u32)
                })
                .flatten();
            Some(Battery {
                percent,
                charging,
                minutes_left,
            })
        })
}

fn local_clock() -> String {
    let Some(local) = crystal_sys::time::local_time() else {
        return "--:--".into();
    };
    format!("{:02}:{:02}", local.hour, local.minute)
}

/// The first `/sys/class/backlight` device: `(directory, brightness, max)`.
fn backlight_device() -> Option<(std::path::PathBuf, u32, u32)> {
    let entry = std::fs::read_dir("/sys/class/backlight")
        .ok()?
        .filter_map(Result::ok)
        .next()?;
    let read = |name: &str| -> Option<u32> {
        std::fs::read_to_string(entry.path().join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    let max = read("max_brightness")?.max(1);
    Some((entry.path(), read("brightness")?.min(max), max))
}

/// Screen brightness in percent, when a backlight is present.
fn brightness() -> Option<u8> {
    let (_, current, max) = backlight_device()?;
    Some((u64::from(current) * 100 / u64::from(max)) as u8)
}

/// Sets the backlight. Writing needs permission on the sysfs node (for
/// example a udev rule granting the `video` group); failures are returned.
pub fn set_brightness(percent: u8) -> std::io::Result<()> {
    if deterministic() {
        return Ok(());
    }
    let (path, _, max) = backlight_device()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no backlight"))?;
    // Never switch the panel fully off from a slider.
    let value = (u64::from(max) * u64::from(percent.clamp(1, 100)) / 100).max(1);
    std::fs::write(path.join("brightness"), value.to_string())
}

fn local_date() -> String {
    let Some(local) = crystal_sys::time::local_time() else {
        return String::new();
    };
    format_date(local.year, local.month, local.day)
}

/// The full date for the notification centre: `Thursday 19 November`.
pub fn long_date() -> String {
    if deterministic() {
        return "Thursday 19 November".into();
    }
    crystal_sys::time::local_time().map_or_else(String::new, |local| {
        format_long_date(local.year, local.month, local.day)
    })
}

const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];
const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

/// Monday = 0, from the civil date.
fn weekday(year: i32, month: u32, day: u32) -> usize {
    let month = month.clamp(1, 12);
    // Days since 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let shifted_month = (i64::from(month) + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    // 1970-01-01 was a Thursday.
    (days + 3).rem_euclid(7) as usize
}

/// `Tue 27 Oct`.
fn format_date(year: i32, month: u32, day: u32) -> String {
    format!(
        "{} {} {}",
        &WEEKDAYS[weekday(year, month, day)][..3],
        day,
        &MONTHS[month.clamp(1, 12) as usize - 1][..3]
    )
}

/// `Tuesday 27 October`.
fn format_long_date(year: i32, month: u32, day: u32) -> String {
    format!(
        "{} {} {}",
        WEEKDAYS[weekday(year, month, day)],
        day,
        MONTHS[month.clamp(1, 12) as usize - 1]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_carry_the_right_weekday() {
        assert_eq!(format_date(2026, 10, 27), "Tue 27 Oct");
        assert_eq!(format_date(2000, 2, 29), "Tue 29 Feb");
        assert_eq!(format_date(1970, 1, 1), "Thu 1 Jan");
        assert_eq!(format_long_date(2026, 11, 19), "Thursday 19 November");
        assert_eq!(format_long_date(2000, 2, 29), "Tuesday 29 February");
    }

    #[test]
    fn battery_line_reads_like_the_spec() {
        let mut status = Status {
            network: None,
            sink: None,
            battery: Some(Battery {
                percent: 84,
                charging: false,
                minutes_left: Some(370),
            }),
            brightness: None,
            clock: String::new(),
            date: String::new(),
        };
        assert_eq!(
            status.battery_line().as_deref(),
            Some("84% · about 6 h 10 min left")
        );
        status.battery = Some(Battery {
            percent: 40,
            charging: true,
            minutes_left: None,
        });
        assert_eq!(status.battery_line().as_deref(), Some("40% · charging"));
    }

    #[test]
    fn local_clock_is_always_a_fixed_width_value() {
        let clock = local_clock();
        assert_eq!(clock.len(), 5);
        assert_eq!(clock.as_bytes()[2], b':');
    }

    #[test]
    fn reads_connected_ssid_from_wpa_status() {
        assert_eq!(
            parse_wpa_status("bssid=00:11\nssid=Crystal Lab\nwpa_state=COMPLETED\n"),
            Some("Crystal Lab".into())
        );
        assert_eq!(parse_wpa_status("wpa_state=SCANNING\n"), None);
    }
}
