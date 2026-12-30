//! Display colour preferences: Night Light and its schedule, HDR, and the
//! display's ICC profile (Refract › Displays). All of them are stored as
//! string preferences so older Crystal versions keep the file valid.
//!
//! The schedule is evaluated by the compositor, which sleeps until the next
//! change: there is no polling. Sunset and sunrise come from the time
//! zone's coordinates in the tz database, so no location service or
//! network is involved.

use crate::Config;
use crystal_sys::time::LocalTime;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Refract › Displays › Night light › Schedule.
pub const NIGHT_LIGHT_SCHEDULES: [&str; 3] = ["Sunset to sunrise", "Custom", "Manual"];
/// Start times offered for a custom schedule (any `HH:MM` is accepted).
pub const NIGHT_LIGHT_FROM_CHOICES: [&str; 6] =
    ["18:00", "19:00", "20:00", "21:00", "22:00", "23:00"];
/// End times offered for a custom schedule.
pub const NIGHT_LIGHT_TO_CHOICES: [&str; 5] = ["05:00", "06:00", "07:00", "08:00", "09:00"];
/// Luminance of SDR content (the desktop) on an HDR display, cd/m².
pub const HDR_SDR_WHITE_CHOICES: [&str; 5] = ["120", "160", "203", "250", "300"];
pub const DEFAULT_NIGHT_LIGHT_WARMTH: u8 = 50;
const DEFAULT_FROM: u32 = 20 * 60;
const DEFAULT_TO: u32 = 7 * 60;
/// Night Light colour temperatures at warmth 0 and 100.
pub const NIGHT_LIGHT_COOLEST_KELVIN: u32 = 5500;
pub const NIGHT_LIGHT_WARMEST_KELVIN: u32 = 2000;
/// Used when the time zone has no coordinates (UTC, Etc/*): sunset and
/// sunrise fall back to this custom window.
const FALLBACK_WINDOW: (u32, u32) = (DEFAULT_FROM, DEFAULT_TO);

/// When Night Light warms the display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NightSchedule {
    /// From local sunset to sunrise.
    Sun,
    /// Every day from `from` to `to`, minutes after local midnight.
    Custom { from: u32, to: u32 },
    /// Whenever Night Light is switched on.
    Manual,
}

/// Night Light as the user configured it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NightLight {
    pub enabled: bool,
    /// 0 (barely warm) to 100 (warmest).
    pub warmth: u8,
    pub schedule: NightSchedule,
    /// Latitude and longitude in degrees, from `night_light_location` or
    /// the time zone.
    pub location: Option<(f64, f64)>,
}

/// Whether Night Light warms the display right now, and for how long that
/// holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NightState {
    /// The white point to show, in kelvin; `None` is the display's own.
    pub kelvin: Option<u32>,
    /// Time until the schedule changes `kelvin`; `None` never.
    pub next_change: Option<Duration>,
}

/// Parses `HH:MM` (24-hour) into minutes after midnight.
pub fn parse_clock(value: &str) -> Option<u32> {
    let (hour, minute) = value.trim().split_once(':')?;
    let (hour, minute) = (hour.parse::<u32>().ok()?, minute.parse::<u32>().ok()?);
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

/// Minutes after midnight as `HH:MM`.
pub fn format_clock(minutes: u32) -> String {
    let minutes = minutes % (24 * 60);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

impl NightLight {
    pub fn from_config(config: &Config) -> Self {
        let schedule = match config.preference("night_light_schedule", NIGHT_LIGHT_SCHEDULES[0]) {
            "Custom" => NightSchedule::Custom {
                from: parse_clock(config.preference("night_light_from", ""))
                    .unwrap_or(DEFAULT_FROM),
                to: parse_clock(config.preference("night_light_to", "")).unwrap_or(DEFAULT_TO),
            },
            "Manual" => NightSchedule::Manual,
            _ => NightSchedule::Sun,
        };
        let location =
            parse_location(config.preference("night_light_location", "")).or_else(|| {
                (schedule == NightSchedule::Sun)
                    .then(timezone_location)
                    .flatten()
            });
        Self {
            enabled: config.preference("night_light", "off") == "on",
            warmth: config
                .preference("night_light_warmth", "")
                .parse::<u8>()
                .unwrap_or(DEFAULT_NIGHT_LIGHT_WARMTH)
                .min(100),
            schedule,
            location,
        }
    }

    /// The colour temperature Night Light shows when active.
    pub fn kelvin(&self) -> u32 {
        let span = NIGHT_LIGHT_COOLEST_KELVIN - NIGHT_LIGHT_WARMEST_KELVIN;
        NIGHT_LIGHT_COOLEST_KELVIN - span * u32::from(self.warmth) / 100
    }

    /// The active window today as minutes after local midnight:
    /// `None` is all day, `Some((a, a))` never.
    fn window(&self, now: &LocalTime, utc_offset_minutes: i32) -> Option<(u32, u32)> {
        match self.schedule {
            NightSchedule::Manual => None,
            NightSchedule::Custom { from, to } => Some((from, to)),
            NightSchedule::Sun => match self.location {
                Some((latitude, longitude)) => {
                    match sun_times(now, latitude, longitude, utc_offset_minutes) {
                        SunTimes::Rises { sunrise, sunset } => Some((sunset, sunrise)),
                        SunTimes::AlwaysDown => None,
                        SunTimes::AlwaysUp => Some((0, 0)),
                    }
                }
                None => Some(FALLBACK_WINDOW),
            },
        }
    }

    /// Evaluates the schedule at local time `now`, `utc_offset_minutes`
    /// east of UTC.
    pub fn evaluate(&self, now: &LocalTime, utc_offset_minutes: i32) -> NightState {
        if !self.enabled {
            return NightState {
                kelvin: None,
                next_change: None,
            };
        }
        let kelvin = Some(self.kelvin());
        let Some((start, end)) = self.window(now, utc_offset_minutes) else {
            return NightState {
                kelvin,
                next_change: None,
            };
        };
        let minute = now.hour * 60 + now.minute;
        let active = if start == end {
            false
        } else if start < end {
            (start..end).contains(&minute)
        } else {
            minute >= start || minute < end
        };
        // Minutes to the next boundary; a boundary this minute is a day away.
        let until = |boundary: u32| match (boundary + 24 * 60 - minute) % (24 * 60) {
            0 => 24 * 60,
            minutes => minutes,
        };
        let next = if start == end {
            // Polar day: look again tomorrow.
            until(0)
        } else {
            until(start).min(until(end))
        };
        let seconds = u64::from(next) * 60 - u64::from(now.second.min(59));
        NightState {
            kelvin: active.then_some(self.kelvin()),
            next_change: Some(Duration::from_secs(seconds.max(1))),
        }
    }
}

/// HDR and colour-profile preferences for the display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisplayColor {
    /// Send an HDR (BT.2100 PQ) signal to the main display when it
    /// accepts one (`hdr`) and has no choice of its own.
    pub hdr: bool,
    /// Each display's own choice, by connector (`hdr:<connector>`).
    pub hdr_displays: Vec<(String, bool)>,
    /// Luminance of SDR white in HDR mode, cd/m².
    pub sdr_white_nits: u32,
    /// The display's ICC profile.
    pub icc_profile: Option<PathBuf>,
}

impl DisplayColor {
    /// Whether any display should get an HDR signal.
    pub fn any_hdr(&self) -> bool {
        self.hdr || self.hdr_displays.iter().any(|&(_, on)| on)
    }

    pub fn from_config(config: &Config) -> Self {
        let profile = config.preference("color_profile", "").trim();
        Self {
            hdr: config.preference("hdr", "off") == "on",
            hdr_displays: config
                .preferences
                .iter()
                .filter_map(|(key, value)| Some((key.strip_prefix("hdr:")?, value == "on")))
                .take(16)
                .map(|(connector, on)| (connector.to_owned(), on))
                .collect(),
            sdr_white_nits: config
                .preference("hdr_sdr_white", HDR_SDR_WHITE_CHOICES[2])
                .parse::<u32>()
                .map_or(203, |nits| nits.clamp(80, 480)),
            icc_profile: (!profile.is_empty() && Path::new(profile).is_absolute())
                .then(|| PathBuf::from(profile)),
        }
    }
}

/// Where ICC display profiles are installed, user directory first.
pub fn icc_profile_directories() -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Some(data) = crystal_sys::dirs::data_home() {
        directories.push(data.join("icc"));
    }
    directories.push(PathBuf::from("/usr/share/color/icc"));
    directories.push(PathBuf::from("/var/lib/colord/icc"));
    directories
}

/// ICC profiles in [`icc_profile_directories`] (one level of
/// subdirectories), sorted by file name, at most 64.
pub fn installed_icc_profiles() -> Vec<PathBuf> {
    let mut found = Vec::new();
    let is_profile = |path: &Path| {
        path.extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("icc") || extension.eq_ignore_ascii_case("icm")
            })
    };
    for directory in icc_profile_directories() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten().take(256) {
            let path = entry.path();
            if path.is_dir() {
                if let Ok(inner) = std::fs::read_dir(&path) {
                    found.extend(
                        inner
                            .flatten()
                            .take(256)
                            .map(|e| e.path())
                            .filter(|p| is_profile(p)),
                    );
                }
            } else if is_profile(&path) {
                found.push(path);
            }
        }
    }
    found.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    found.dedup_by(|a, b| a.file_name() == b.file_name());
    found.truncate(64);
    found
}

/// The sun's day at one place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SunTimes {
    /// Local minutes after midnight.
    Rises { sunrise: u32, sunset: u32 },
    /// Polar night.
    AlwaysDown,
    /// Midnight sun.
    AlwaysUp,
}

fn day_of_year(year: i32, month: u32, day: u32) -> u32 {
    const BEFORE: [u32; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let month = month.clamp(1, 12);
    BEFORE[month as usize - 1] + day + u32::from(leap && month > 2)
}

/// Sunrise and sunset on the local date `now` (NOAA's approximation,
/// accurate to a minute or two away from the poles).
pub fn sun_times(
    now: &LocalTime,
    latitude: f64,
    longitude: f64,
    utc_offset_minutes: i32,
) -> SunTimes {
    use std::f64::consts::PI;
    let n = f64::from(day_of_year(now.year, now.month, now.day));
    let g = 2.0 * PI / 365.0 * (n - 1.0);
    let equation = 229.18
        * (0.000_075 + 0.001_868 * g.cos()
            - 0.032_077 * g.sin()
            - 0.014_615 * (2.0 * g).cos()
            - 0.040_849 * (2.0 * g).sin());
    let declination = 0.006_918 - 0.399_912 * g.cos() + 0.070_257 * g.sin()
        - 0.006_758 * (2.0 * g).cos()
        + 0.000_907 * (2.0 * g).sin()
        - 0.002_697 * (3.0 * g).cos()
        + 0.001_48 * (3.0 * g).sin();
    let phi = latitude.clamp(-89.9, 89.9).to_radians();
    let cos_hour = (90.833f64.to_radians().cos() / (phi.cos() * declination.cos()))
        - phi.tan() * declination.tan();
    if cos_hour > 1.0 {
        return SunTimes::AlwaysDown;
    }
    if cos_hour < -1.0 {
        return SunTimes::AlwaysUp;
    }
    let hour_angle = cos_hour.acos().to_degrees();
    let local = |utc_minutes: f64| {
        let minutes = (utc_minutes + f64::from(utc_offset_minutes)).round() as i64;
        minutes.rem_euclid(24 * 60) as u32
    };
    SunTimes::Rises {
        sunrise: local(720.0 - 4.0 * (longitude + hour_angle) - equation),
        sunset: local(720.0 - 4.0 * (longitude - hour_angle) - equation),
    }
}

/// How far local time `now` is ahead of UTC, in minutes.
pub fn utc_offset_minutes(now: &LocalTime) -> i32 {
    let Ok(unix) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
        return 0;
    };
    let local = crate::calendar::days_from_civil(now.year, now.month, now.day) * 86_400
        + i64::from(now.hour) * 3600
        + i64::from(now.minute) * 60
        + i64::from(now.second);
    let offset = local - unix.as_secs() as i64;
    // The two clocks were read a moment apart: round to the minute.
    ((offset as f64) / 60.0)
        .round()
        .clamp(-24.0 * 60.0, 24.0 * 60.0) as i32
}

/// Parses `"LAT,LON"` in degrees.
pub fn parse_location(value: &str) -> Option<(f64, f64)> {
    let (latitude, longitude) = value.split_once(',')?;
    let latitude = latitude.trim().parse::<f64>().ok()?;
    let longitude = longitude.trim().parse::<f64>().ok()?;
    ((-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude))
        .then_some((latitude, longitude))
}

/// The local time zone's name (`Europe/Paris`), from `TZ` or the
/// `/etc/localtime` link.
pub fn timezone_name() -> Option<String> {
    if let Ok(tz) = std::env::var("TZ") {
        let name = tz.trim_start_matches(':');
        let name = name.rsplit_once("zoneinfo/").map_or(name, |(_, zone)| zone);
        if !name.is_empty() && !name.starts_with('/') {
            return Some(name.to_owned());
        }
    }
    let target = std::fs::read_link("/etc/localtime").ok()?;
    let text = target.to_str()?;
    text.rsplit_once("zoneinfo/")
        .map(|(_, zone)| zone.to_owned())
}

/// The coordinates the tz database lists for the local time zone.
pub fn timezone_location() -> Option<(f64, f64)> {
    let zone = timezone_name()?;
    [
        "/usr/share/zoneinfo/zone1970.tab",
        "/usr/share/zoneinfo/zone.tab",
    ]
    .into_iter()
    .find_map(|path| {
        let table = std::fs::read_to_string(path).ok()?;
        zone_coordinates(&table, &zone)
    })
}

/// Looks `zone` up in a `zone.tab`/`zone1970.tab` table.
pub fn zone_coordinates(table: &str, zone: &str) -> Option<(f64, f64)> {
    table
        .lines()
        .filter(|line| !line.starts_with('#'))
        .find_map(|line| {
            let mut fields = line.split('\t');
            let (_, coordinates, name) = (fields.next()?, fields.next()?, fields.next()?);
            (name.trim() == zone)
                .then(|| parse_iso6709(coordinates))
                .flatten()
        })
}

/// The time zone whose listed place is closest to a location, from a
/// `zone1970.tab`/`zone.tab` table. Used for the automatic time zone.
pub fn nearest_zone(table: &str, latitude: f64, longitude: f64) -> Option<String> {
    let (lat, lon) = (latitude.to_radians(), longitude.to_radians());
    table
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let (_, coordinates, name) = (fields.next()?, fields.next()?, fields.next()?);
            let (zlat, zlon) = parse_iso6709(coordinates)?;
            let (zlat, zlon) = (zlat.to_radians(), zlon.to_radians());
            // The haversine central angle; the radius does not matter.
            let a = ((zlat - lat) / 2.0).sin().powi(2)
                + lat.cos() * zlat.cos() * ((zlon - lon) / 2.0).sin().powi(2);
            Some((a, name.trim()))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, name)| name.to_owned())
}

/// The installed tz table [`nearest_zone`] reads.
pub fn zone_table() -> Option<String> {
    [
        "/usr/share/zoneinfo/zone1970.tab",
        "/usr/share/zoneinfo/zone.tab",
    ]
    .into_iter()
    .find_map(|path| std::fs::read_to_string(path).ok())
}

/// `±DDMM±DDDMM` or `±DDMMSS±DDDMMSS`.
fn parse_iso6709(value: &str) -> Option<(f64, f64)> {
    let split = value.get(1..)?.find(['+', '-'])? + 1;
    let (latitude, longitude) = value.split_at(split);
    let angle = |text: &str, degree_digits: usize| -> Option<f64> {
        let sign = match text.as_bytes().first()? {
            b'+' => 1.0,
            b'-' => -1.0,
            _ => return None,
        };
        let digits = text.get(1..)?;
        if !digits.bytes().all(|b| b.is_ascii_digit()) || digits.len() < degree_digits + 2 {
            return None;
        }
        let degrees = digits[..degree_digits].parse::<f64>().ok()?;
        let minutes = digits[degree_digits..degree_digits + 2]
            .parse::<f64>()
            .ok()?;
        let seconds = digits
            .get(degree_digits + 2..degree_digits + 4)
            .map_or(Some(0.0), |s| s.parse::<f64>().ok())?;
        Some(sign * (degrees + minutes / 60.0 + seconds / 3600.0))
    };
    Some((angle(latitude, 2)?, angle(longitude, 3)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(hour: u32, minute: u32) -> LocalTime {
        LocalTime {
            year: 2026,
            month: 6,
            day: 21,
            hour,
            minute,
            second: 0,
        }
    }

    fn config(entries: &[(&str, &str)]) -> Config {
        let mut config = Config::default();
        for (key, value) in entries {
            config.preferences.insert((*key).into(), (*value).into());
        }
        config
    }

    #[test]
    fn custom_schedules_wrap_midnight_and_report_the_next_change() {
        let off = NightLight::from_config(&config(&[]));
        assert!(!off.enabled);
        assert_eq!(
            off.evaluate(&at(23, 0), 0),
            NightState {
                kelvin: None,
                next_change: None
            }
        );

        let night = NightLight::from_config(&config(&[
            ("night_light", "on"),
            ("night_light_schedule", "Custom"),
            ("night_light_from", "21:30"),
            ("night_light_to", "06:00"),
            ("night_light_warmth", "100"),
        ]));
        assert_eq!(night.kelvin(), NIGHT_LIGHT_WARMEST_KELVIN);
        let evening = night.evaluate(&at(21, 0), 0);
        assert_eq!(evening.kelvin, None);
        assert_eq!(evening.next_change, Some(Duration::from_secs(30 * 60)));
        let night_time = night.evaluate(&at(23, 0), 0);
        assert_eq!(night_time.kelvin, Some(2000));
        assert_eq!(night_time.next_change, Some(Duration::from_secs(7 * 3600)));
        let dawn = night.evaluate(&at(5, 59), 0);
        assert_eq!(dawn.kelvin, Some(2000));
        assert_eq!(dawn.next_change, Some(Duration::from_secs(60)));
        assert_eq!(night.evaluate(&at(6, 0), 0).kelvin, None);

        let manual = NightLight::from_config(&config(&[
            ("night_light", "on"),
            ("night_light_schedule", "Manual"),
        ]));
        let state = manual.evaluate(&at(12, 0), 0);
        assert_eq!(state.kelvin, Some(manual.kelvin()));
        assert_eq!(state.next_change, None);
        assert!(
            (NIGHT_LIGHT_WARMEST_KELVIN..NIGHT_LIGHT_COOLEST_KELVIN).contains(&manual.kelvin())
        );
    }

    #[test]
    fn sunset_schedule_follows_the_location() {
        let night = NightLight::from_config(&config(&[
            ("night_light", "on"),
            ("night_light_location", "48.85,2.35"),
        ]));
        // Paris on the June solstice (UTC+2): sunrise ≈ 05:47, sunset ≈ 21:58.
        let SunTimes::Rises { sunrise, sunset } = sun_times(&at(12, 0), 48.85, 2.35, 120) else {
            panic!("the sun rises in Paris");
        };
        assert!(
            (5 * 60 + 40..5 * 60 + 55).contains(&sunrise),
            "{}",
            format_clock(sunrise)
        );
        assert!(
            (21 * 60 + 50..22 * 60 + 5).contains(&sunset),
            "{}",
            format_clock(sunset)
        );
        assert_eq!(night.evaluate(&at(15, 0), 120).kelvin, None);
        assert!(night.evaluate(&at(23, 30), 120).kelvin.is_some());
        // Tromsø has midnight sun in June and polar night in December.
        assert_eq!(sun_times(&at(12, 0), 69.65, 18.96, 120), SunTimes::AlwaysUp);
        let december = LocalTime {
            month: 12,
            ..at(12, 0)
        };
        assert_eq!(sun_times(&december, 69.65, 18.96, 60), SunTimes::AlwaysDown);
    }

    #[test]
    fn locations_pick_the_nearest_zone() {
        let table = "# c\nFR,MC\t+4852+00220\tEurope/Paris\nGB,GG\t+513030-0000731\tEurope/London\n\
                     US\t+404251-0740023\tAmerica/New_York\tEastern\n";
        let (lat, lon) = zone_coordinates(table, "Europe/Paris").unwrap();
        assert!((lat - 48.866).abs() < 0.01 && (lon - 2.333).abs() < 0.01);
        let (lat, lon) = zone_coordinates(table, "America/New_York").unwrap();
        assert!((lat - 40.714).abs() < 0.01 && (lon + 74.006).abs() < 0.01);
        assert_eq!(zone_coordinates(table, "Etc/UTC"), None);
        // Lyon, Manchester, Boston.
        assert_eq!(
            nearest_zone(table, 45.76, 4.84).as_deref(),
            Some("Europe/Paris")
        );
        assert_eq!(
            nearest_zone(table, 53.48, -2.24).as_deref(),
            Some("Europe/London")
        );
        assert_eq!(
            nearest_zone(table, 42.36, -71.06).as_deref(),
            Some("America/New_York")
        );
        assert_eq!(nearest_zone("", 0.0, 0.0), None);
    }

    #[test]
    fn damaged_zone_tables_do_not_panic() {
        for coordinates in ["", "+", "é+1", "+4852é", "+48+002", "-0000+00000"] {
            let table = format!("FR\t{coordinates}\tEurope/Paris\n");
            let _ = zone_coordinates(&table, "Europe/Paris");
            let _ = nearest_zone(&table, 48.0, 2.0);
        }
        assert_eq!(parse_iso6709("-0000+00000"), Some((0.0, 0.0)));
        assert_eq!(parse_iso6709("é+1"), None);
    }

    #[test]
    fn clocks_and_locations_parse_strictly() {
        assert_eq!(parse_clock("07:30"), Some(450));
        assert_eq!(parse_clock("24:00"), None);
        assert_eq!(parse_clock("7"), None);
        assert_eq!(format_clock(450), "07:30");
        assert_eq!(parse_location("91,0"), None);
        assert_eq!(parse_location(" -33.9 , 151.2 "), Some((-33.9, 151.2)));
    }

    #[test]
    fn utc_offset_is_whole_minutes_and_bounded() {
        let now = crystal_sys::time::local_time().unwrap();
        let offset = utc_offset_minutes(&now);
        assert!((-14 * 60..=14 * 60).contains(&offset), "{offset}");
    }

    #[test]
    fn hdr_and_profile_preferences_parse_with_safe_defaults() {
        let color = DisplayColor::from_config(&config(&[]));
        assert_eq!(
            color,
            DisplayColor {
                hdr: false,
                hdr_displays: Vec::new(),
                sdr_white_nits: 203,
                icc_profile: None
            }
        );
        let color = DisplayColor::from_config(&config(&[
            ("hdr", "on"),
            ("hdr_sdr_white", "9999"),
            ("color_profile", "relative.icc"),
        ]));
        assert!(color.hdr);
        assert_eq!(color.sdr_white_nits, 480);
        assert_eq!(color.icc_profile, None);
        assert!(color.hdr_displays.is_empty());
        let color =
            DisplayColor::from_config(&config(&[("hdr:HDMI-A-1", "on"), ("hdr:DP-1", "off")]));
        assert!(!color.hdr && color.any_hdr());
        assert_eq!(
            color.hdr_displays,
            [("DP-1".to_owned(), false), ("HDMI-A-1".to_owned(), true)]
        );
    }

    #[test]
    fn a_displays_own_setting_wins_over_the_main_ones() {
        let config = config(&[("display_scale", "150%"), ("display_scale:DP-1", "200%")]);
        let scale = |connector, main| config.display_preference("display_scale", connector, main);
        assert_eq!(scale("DP-1", true), Some("200%"));
        assert_eq!(scale("DP-1", false), Some("200%"));
        assert_eq!(scale("eDP-1", true), Some("150%"));
        assert_eq!(scale("eDP-1", false), None);
        assert_eq!(config.main_display(), None);
    }
}
