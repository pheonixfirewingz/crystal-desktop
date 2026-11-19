//! Panel status sources: clock, battery, network, and audio. Each source
//! degrades to `None` when its service or sysfs path is unavailable.

use crate::pulse;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelStatus {
    /// Connected Wi-Fi SSID, `"Wired"`, or `None` when offline.
    pub network: Option<String>,
    pub audio: Option<pulse::SinkState>,
    pub battery: Option<Battery>,
    pub clock: String,
    pub date: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Battery {
    pub percent: u8,
    pub charging: bool,
}

impl PanelStatus {
    pub fn read() -> Self {
        if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
            return Self {
                network: Some("Crystal Lab".into()),
                audio: Some(pulse::SinkState {
                    index: 0,
                    name: "crystal.deterministic".into(),
                    volumes: vec![42_598, 42_598],
                    muted: false,
                }),
                battery: Some(Battery {
                    percent: 87,
                    charging: false,
                }),
                clock: "09:41".into(),
                date: "Tue 21 Jul".into(),
            };
        }
        Self {
            network: network_status(),
            audio: pulse::read_default_sink().ok(),
            battery: battery(),
            clock: local_clock(),
            date: local_date(),
        }
    }

    /// Wi-Fi strength bars shown in the top bar (no signal data yet).
    pub fn network_bars(&self) -> u8 {
        if self.network.is_some() { 3 } else { 0 }
    }

    /// Volume as 0–2 speaker waves.
    pub fn volume_level(&self) -> u8 {
        match self.audio.as_ref().map(|audio| audio.percent()) {
            None | Some(0) => 0,
            Some(1..=50) => 1,
            Some(_) => 2,
        }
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
            if read("type")?.trim() != "Battery" {
                return None;
            }
            let percent = read("capacity")?.trim().parse::<u8>().ok()?.min(100);
            let charging = read("status").is_some_and(|status| {
                matches!(status.trim(), "Charging" | "Full" | "Not charging")
            });
            Some(Battery { percent, charging })
        })
}

fn local_clock() -> String {
    if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
        return "09:41".into();
    }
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
pub fn brightness() -> Option<u8> {
    if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
        return Some(70);
    }
    let (_, current, max) = backlight_device()?;
    Some((u64::from(current) * 100 / u64::from(max)) as u8)
}

/// Sets the backlight. Writing needs permission on the sysfs node (for
/// example a udev rule granting the `video` group); failures are returned.
pub fn set_brightness(percent: u8) -> std::io::Result<()> {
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

/// `Tue 27 Oct`. The weekday comes from the civil date (Monday = 0).
fn format_date(year: i32, month: u32, day: u32) -> String {
    const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month_index = month.clamp(1, 12);
    // Days since 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = i64::from(year) - i64::from(month_index <= 2);
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let shifted_month = (i64::from(month_index) + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    // 1970-01-01 was a Thursday.
    let weekday = (days + 3).rem_euclid(7) as usize;
    format!(
        "{} {} {}",
        WEEKDAYS[weekday],
        day,
        MONTHS[month_index as usize - 1]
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
