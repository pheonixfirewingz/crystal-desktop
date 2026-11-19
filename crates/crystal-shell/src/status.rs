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

use crystal_sys::power::{Battery, battery, brightness};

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
        status.refresh_clock(true);
        status.refresh_power();
        status.refresh_backlight();
        status.refresh_network(None);
        status.refresh_sink();
        status
    }

    pub fn refresh_clock(&mut self, h24: bool) -> bool {
        let (clock, date) = if deterministic() {
            ("09:41".to_owned(), "Thu 19 Nov".to_owned())
        } else {
            (local_clock(h24), local_date())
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
                health_percent: Some(96),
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

    pub fn refresh_network(&mut self, ssid: Option<&str>) -> bool {
        let network = if deterministic() {
            Some("crystal-home".to_owned())
        } else {
            ssid.map(str::to_owned).or_else(|| {
                crystal_sys::route::links()
                    .ok()?
                    .iter()
                    .any(|link| link.ethernet && link.up)
                    .then(|| "Wired".to_owned())
            })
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

fn local_clock(h24: bool) -> String {
    let Some(local) = crystal_sys::time::local_time() else {
        return "--:--".into();
    };
    if h24 {
        format!("{:02}:{:02}", local.hour, local.minute)
    } else {
        format!(
            "{}:{:02} {}",
            (local.hour + 11) % 12 + 1,
            local.minute,
            if local.hour < 12 { "AM" } else { "PM" }
        )
    }
}

pub fn set_brightness(percent: u8) -> std::io::Result<()> {
    if deterministic() {
        Ok(())
    } else {
        crystal_sys::power::set_brightness(percent)
    }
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
                health_percent: Some(96),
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
            health_percent: None,
        });
        assert_eq!(status.battery_line().as_deref(), Some("40% · charging"));
    }

    #[test]
    fn local_clock_is_always_a_fixed_width_value() {
        let clock = local_clock(true);
        assert_eq!(clock.len(), 5);
        assert_eq!(clock.as_bytes()[2], b':');
    }

    #[test]
    fn reads_connected_ssid_from_wpa_status() {
        assert_eq!(
            crystal_ui::wifi::connected_ssid(
                "bssid=00:11\nssid=Crystal Lab\nwpa_state=COMPLETED\n"
            ),
            Some("Crystal Lab".into())
        );
        assert_eq!(
            crystal_ui::wifi::connected_ssid("wpa_state=SCANNING\n"),
            None
        );
    }
}
