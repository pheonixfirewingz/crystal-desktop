//! The "Today" side of the notification centre (opened from the clock):
//! a month calendar, the week's agenda, world clocks, the weather, and a
//! timer and alarm.
//!
//! Nothing here polls. The agenda is read from Evolution Data Server (the
//! store GNOME Calendar, Evolution, and CalDAV accounts share), or from its
//! local `.ics` files, on a worker thread when the Today view opens, and
//! kept for five minutes. The weather is off until the user turns it on in
//! Refract (it sends the rounded location to Open-Meteo) and is kept for
//! half an hour. World clocks are worked out from the system's zoneinfo
//! when drawn. The timer is one deadline; the alarm is checked on the
//! minute tick the shell already has.

use crystal_sys::poll::Waker;
use crystal_ui::dbus::{Bus, BusKind, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Days of agenda shown, today included.
pub const AGENDA_DAYS: i64 = 7;
/// Events kept for the agenda.
const MAX_EVENTS: usize = 40;
/// World clocks shown.
pub const MAX_CLOCKS: usize = 4;
/// How long a read agenda and weather stay fresh.
const AGENDA_FRESH: Duration = Duration::from_secs(5 * 60);
const WEATHER_FRESH: Duration = Duration::from_secs(30 * 60);
/// Largest `.ics` and zoneinfo file read.
const MAX_FILE: u64 = 4 * 1024 * 1024;
/// Recurrences expanded per event before giving up.
const MAX_OCCURRENCES: usize = 2000;

// ── Dates ───────────────────────────────────────────────────────────────

/// Days since 1970-01-01 for a proleptic Gregorian date.
pub fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let year = i64::from(year) - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let month = i64::from(month);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The date of `days` since 1970-01-01.
pub fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year as i32, month, day)
}

/// 0 Monday through 6 Sunday.
pub fn weekday(days: i64) -> u32 {
    (days + 3).rem_euclid(7) as u32
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let next = if month == 12 {
        days_from_civil(year + 1, 1, 1)
    } else {
        days_from_civil(year, month + 1, 1)
    };
    (next - days_from_civil(year, month, 1)) as u32
}

pub const MONTHS: [&str; 12] = [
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
pub const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// Today as days since the epoch, from the local clock.
pub fn today() -> i64 {
    crystal_sys::time::local_time()
        .map(|t| days_from_civil(t.year, t.month, t.day))
        .unwrap_or_else(|| unix_now() / 86_400)
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The local zone's offset from UTC now, in seconds.
pub fn local_offset() -> i64 {
    let Some(t) = crystal_sys::time::local_time() else {
        return 0;
    };
    let local = days_from_civil(t.year, t.month, t.day) * 86_400
        + i64::from(t.hour * 3600 + t.minute * 60 + t.second);
    // Round to the minute: the two clocks were read a moment apart.
    ((local - unix_now()) as f64 / 60.0).round() as i64 * 60
}

// ── World clocks (zoneinfo) ─────────────────────────────────────────────

/// The UTC offset of `zone` at `unix` seconds, from its TZif file.
pub fn zone_offset(zone: &str, unix: i64) -> Option<i64> {
    if zone.is_empty() || zone.contains("..") || zone.starts_with('/') {
        return None;
    }
    let path = Path::new("/usr/share/zoneinfo").join(zone);
    if std::fs::metadata(&path).ok()?.len() > MAX_FILE {
        return None;
    }
    tzif_offset(&std::fs::read(path).ok()?, unix)
}

/// Reads a TZif file (version 1 data, or the 64-bit block of version 2+)
/// and returns the offset in effect at `unix`.
pub fn tzif_offset(data: &[u8], unix: i64) -> Option<i64> {
    let header = |at: usize| -> Option<[usize; 6]> {
        if data.get(at..at + 4)? != b"TZif" {
            return None;
        }
        let mut counts = [0usize; 6];
        for (index, count) in counts.iter_mut().enumerate() {
            let start = at + 20 + index * 4;
            *count = u32::from_be_bytes(data.get(start..start + 4)?.try_into().ok()?) as usize;
        }
        Some(counts)
    };
    let counts = header(0)?;
    let v1_len = |c: [usize; 6], time: usize| {
        let [isutc, isstd, leap, timecnt, typecnt, charcnt] = c;
        timecnt * time + timecnt + typecnt * 6 + charcnt + leap * (time + 4) + isstd + isutc
    };
    let (start, counts, time_size) = if data.get(4).is_some_and(|v| *v >= b'2') {
        let second = 44 + v1_len(counts, 4);
        (second + 44, header(second)?, 8)
    } else {
        (44, counts, 4)
    };
    let [_, _, _, timecnt, typecnt, _] = counts;
    if typecnt == 0 {
        return None;
    }
    let times = start;
    let indices = times + timecnt * time_size;
    let types = indices + timecnt;
    let read_time = |index: usize| -> Option<i64> {
        let at = times + index * time_size;
        Some(if time_size == 8 {
            i64::from_be_bytes(data.get(at..at + 8)?.try_into().ok()?)
        } else {
            i64::from(i32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
        })
    };
    let offset_of = |type_index: usize| -> Option<i64> {
        let at = types + type_index * 6;
        Some(i64::from(i32::from_be_bytes(
            data.get(at..at + 4)?.try_into().ok()?,
        )))
    };
    // The last transition at or before `unix`; before the first, type 0.
    let mut found = None;
    for index in 0..timecnt {
        if read_time(index)? <= unix {
            found = Some(index);
        } else {
            break;
        }
    }
    match found {
        Some(index) => offset_of(usize::from(*data.get(indices + index)?)),
        None => offset_of(0),
    }
}

/// "14:05" (or "2:05 PM") for `unix` at `offset`.
pub fn clock_text(unix: i64, offset: i64, h24: bool) -> String {
    let seconds = (unix + offset).rem_euclid(86_400);
    let (hour, minute) = (seconds / 3600, seconds % 3600 / 60);
    if h24 {
        format!("{hour:02}:{minute:02}")
    } else {
        let h = if hour % 12 == 0 { 12 } else { hour % 12 };
        let ampm = if hour < 12 { "AM" } else { "PM" };
        format!("{h}:{minute:02} {ampm}")
    }
}

/// A world clock row: the city, its time, and how far it is from here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorldClock {
    pub city: String,
    pub time: String,
    /// "+5 h", "−1:30", "Today", or "Tomorrow".
    pub difference: String,
}

/// World clocks for the zones in `zones` (`Europe/Paris,Asia/Tokyo`).
pub fn world_clocks(zones: &str, h24: bool) -> Vec<WorldClock> {
    let now = unix_now();
    let here = local_offset();
    zones
        .split(',')
        .map(str::trim)
        .filter(|zone| !zone.is_empty())
        .take(MAX_CLOCKS)
        .filter_map(|zone| {
            let offset = zone_offset(zone, now)?;
            let city = zone.rsplit('/').next().unwrap_or(zone).replace('_', " ");
            let delta = offset - here;
            let sign = if delta < 0 { "−" } else { "+" };
            let (hours, minutes) = (delta.abs() / 3600, delta.abs() % 3600 / 60);
            let difference = match (delta, minutes) {
                (0, _) => "Same time".to_owned(),
                (_, 0) => format!("{sign}{hours} h"),
                _ => format!("{sign}{hours}:{minutes:02}"),
            };
            Some(WorldClock {
                city,
                time: clock_text(now, offset, h24),
                difference,
            })
        })
        .collect()
}

// ── Agenda (iCalendar) ──────────────────────────────────────────────────

/// One occurrence in the agenda.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Event {
    /// Local days since the epoch.
    pub day: i64,
    /// Local minutes after midnight; `None` for all-day events.
    pub minute: Option<u32>,
    pub summary: String,
}

/// A parsed `DTSTART`: local day and minute.
fn parse_when(value: &str, utc_offset: i64) -> Option<(i64, Option<u32>)> {
    let digits = |range: std::ops::Range<usize>| value.get(range)?.parse::<u32>().ok();
    let (year, month, day) = (digits(0..4)? as i32, digits(4..6)?, digits(6..8)?);
    let days = days_from_civil(year, month, day);
    if value.len() < 15 || value.as_bytes().get(8) != Some(&b'T') {
        return Some((days, None));
    }
    let (hour, minute) = (digits(9..11)?, digits(11..13)?);
    let mut seconds = days * 86_400 + i64::from(hour * 3600 + minute * 60);
    if value.ends_with('Z') {
        seconds += utc_offset;
    }
    Some((
        seconds.div_euclid(86_400),
        Some((seconds.rem_euclid(86_400) / 60) as u32),
    ))
}

/// The `RRULE` parts Crystal expands.
struct Rule {
    freq: String,
    interval: i64,
    until: Option<i64>,
    count: Option<usize>,
}

fn parse_rule(value: &str, utc_offset: i64) -> Option<Rule> {
    let mut rule = Rule {
        freq: String::new(),
        interval: 1,
        until: None,
        count: None,
    };
    for part in value.split(';') {
        let (key, v) = part.split_once('=')?;
        match key {
            "FREQ" => rule.freq = v.to_owned(),
            "INTERVAL" => rule.interval = v.parse().ok().filter(|n: &i64| *n > 0)?,
            "UNTIL" => rule.until = parse_when(v, utc_offset).map(|(day, _)| day),
            "COUNT" => rule.count = v.parse().ok(),
            // BYDAY and friends change the pattern; not expanded.
            "BYDAY" | "BYMONTHDAY" | "BYMONTH" | "BYSETPOS" | "BYYEARDAY" | "BYWEEKNO" => {
                return None;
            }
            _ => {}
        }
    }
    (!rule.freq.is_empty()).then_some(rule)
}

/// The day of the `n`th repeat of `start` under `rule`.
fn nth(start: i64, rule: &Rule, n: i64) -> Option<i64> {
    let step = n * rule.interval;
    match rule.freq.as_str() {
        "DAILY" => Some(start + step),
        "WEEKLY" => Some(start + 7 * step),
        "MONTHLY" | "YEARLY" => {
            let (year, month, day) = civil_from_days(start);
            let months = if rule.freq == "MONTHLY" {
                step
            } else {
                step * 12
            };
            let total = i64::from(year) * 12 + i64::from(month - 1) + months;
            let (y, m) = (total.div_euclid(12) as i32, total.rem_euclid(12) as u32 + 1);
            // Skipped where the day does not exist (31st, 29 February).
            (day <= days_in_month(y, m)).then(|| days_from_civil(y, m, day))
        }
        _ => None,
    }
}

/// Unfolds iCalendar content lines (a leading space continues a line).
fn unfold(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if let Some(rest) = raw.strip_prefix([' ', '\t'])
            && let Some(last) = lines.last_mut()
        {
            last.push_str(rest);
        } else {
            lines.push(raw.to_owned());
        }
    }
    lines
}

fn unescape(text: &str) -> String {
    text.replace("\\n", " ")
        .replace("\\N", " ")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
}

/// Events in `ics` occurring from day `from` for `days` days.
pub fn events_in(ics: &str, from: i64, days: i64, utc_offset: i64) -> Vec<Event> {
    let mut out = Vec::new();
    let mut inside = false;
    let (mut summary, mut start, mut rule, mut exdates) =
        (String::new(), None, None::<String>, Vec::<i64>::new());
    for line in unfold(ics) {
        let Some((name_params, value)) = line.split_once(':') else {
            continue;
        };
        let name = name_params.split(';').next().unwrap_or("");
        match (name, value) {
            ("BEGIN", "VEVENT") => {
                inside = true;
                summary.clear();
                start = None;
                rule = None;
                exdates.clear();
            }
            ("END", "VEVENT") if inside => {
                inside = false;
                let Some((day, minute)) = start else {
                    continue;
                };
                let summary = if summary.trim().is_empty() {
                    "Untitled event".to_owned()
                } else {
                    unescape(summary.trim()).chars().take(120).collect()
                };
                let mut push = |day: i64| {
                    if day >= from && day < from + days && !exdates.contains(&day) {
                        out.push(Event {
                            day,
                            minute,
                            summary: summary.clone(),
                        });
                    }
                };
                match rule.as_deref().and_then(|r| parse_rule(r, utc_offset)) {
                    None => push(day),
                    Some(rule) => {
                        for n in 0..MAX_OCCURRENCES as i64 {
                            if rule.count.is_some_and(|count| n as usize >= count) {
                                break;
                            }
                            let Some(next) = nth(day, &rule, n) else {
                                continue;
                            };
                            if next >= from + days || rule.until.is_some_and(|u| next > u) {
                                break;
                            }
                            push(next);
                        }
                    }
                }
            }
            ("SUMMARY", _) if inside => summary = value.to_owned(),
            ("DTSTART", _) if inside => start = parse_when(value, utc_offset),
            ("RRULE", _) if inside => rule = Some(value.to_owned()),
            ("EXDATE", _) if inside => {
                exdates.extend(
                    value
                        .split(',')
                        .filter_map(|v| parse_when(v, utc_offset).map(|(d, _)| d)),
                );
            }
            _ => {}
        }
    }
    out
}

/// The `.ics` objects of every enabled Evolution Data Server calendar, or
/// `None` when the service is not there.
fn eds_objects(from: i64, days: i64) -> Option<Vec<String>> {
    let timeout = Duration::from_secs(3);
    let mut bus = Bus::open(BusKind::Session).ok()?;
    let sources = bus
        .call_wait(
            "org.gnome.evolution.dataserver.Sources5",
            "/org/gnome/evolution/dataserver/SourceManager",
            "org.freedesktop.DBus.ObjectManager",
            "GetManagedObjects",
            &[],
            timeout,
        )
        .ok()?;
    let mut uids = Vec::new();
    for (_, interfaces) in sources.args.first()?.entries() {
        let Some(source) = interfaces.get("org.gnome.evolution.dataserver.Source") else {
            continue;
        };
        let uid = source.get("UID").and_then(|v| v.unvariant().as_str());
        let data = source
            .get("Data")
            .and_then(|v| v.unvariant().as_str())
            .unwrap_or("");
        let enabled = !data.lines().any(|l| l.trim() == "Enabled=false");
        if let Some(uid) = uid
            && enabled
            && data.lines().any(|l| l.trim() == "[Calendar]")
        {
            uids.push(uid.to_owned());
        }
    }
    let (from_y, from_m, from_d) = civil_from_days(from - 1);
    let (to_y, to_m, to_d) = civil_from_days(from + days + 1);
    let query = format!(
        "(occur-in-time-range? (make-time \"{from_y:04}{from_m:02}{from_d:02}T000000Z\") \
         (make-time \"{to_y:04}{to_m:02}{to_d:02}T000000Z\"))"
    );
    let mut objects = Vec::new();
    for uid in uids.iter().take(16) {
        let opened = ["Calendar8", "Calendar7"].into_iter().find_map(|service| {
            bus.call_wait(
                &format!("org.gnome.evolution.dataserver.{service}"),
                "/org/gnome/evolution/dataserver/CalendarFactory",
                "org.gnome.evolution.dataserver.CalendarFactory",
                "OpenCalendar",
                &[Value::str(uid.clone())],
                timeout,
            )
            .ok()
        });
        let Some(opened) = opened else {
            continue;
        };
        let (Some(path), Some(name)) = (
            opened.args.first().and_then(Value::as_str),
            opened.args.get(1).and_then(Value::as_str),
        ) else {
            continue;
        };
        let (path, name) = (path.to_owned(), name.to_owned());
        const IFACE: &str = "org.gnome.evolution.dataserver.Calendar";
        let _ = bus.call_wait(&name, &path, IFACE, "Open", &[], timeout);
        if let Ok(list) = bus.call_wait(
            &name,
            &path,
            IFACE,
            "GetObjectList",
            &[Value::str(query.clone())],
            timeout,
        ) {
            objects.extend(
                list.args
                    .first()
                    .map(|v| {
                        v.items()
                            .iter()
                            .filter_map(|o| o.as_str().map(str::to_owned))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default(),
            );
        }
        let _ = bus.call_no_reply(&name, &path, IFACE, "Close", &[]);
    }
    Some(objects)
}

/// Evolution's local calendar files, read when the service is missing.
fn local_ics_files() -> Vec<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let Some(dir) = base.map(|b| b.join("evolution/calendar")) else {
        return Vec::new();
    };
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path().join("calendar.ics"))
                .filter(|path| {
                    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE)
                })
                .take(16)
                .collect()
        })
        .unwrap_or_default()
}

/// Reads the agenda from `from` for [`AGENDA_DAYS`] (blocking).
pub fn read_agenda(from: i64) -> Vec<Event> {
    let offset = local_offset();
    let texts = eds_objects(from, AGENDA_DAYS).unwrap_or_else(|| {
        local_ics_files()
            .iter()
            .filter_map(|path| std::fs::read_to_string(path).ok())
            .collect()
    });
    let mut events: Vec<Event> = texts
        .iter()
        .flat_map(|text| events_in(text, from, AGENDA_DAYS, offset))
        .collect();
    events.sort();
    events.dedup();
    events.truncate(MAX_EVENTS);
    events
}

// ── Weather ─────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq)]
pub struct Weather {
    pub celsius: f64,
    pub summary: &'static str,
}

/// WMO weather interpretation codes, as Open-Meteo reports them.
pub fn weather_summary(code: u64) -> &'static str {
    match code {
        0 => "Clear",
        1 | 2 => "Partly cloudy",
        3 => "Overcast",
        45 | 48 => "Fog",
        51..=57 => "Drizzle",
        61..=67 => "Rain",
        71..=77 => "Snow",
        80..=82 => "Showers",
        85 | 86 => "Snow showers",
        95..=99 => "Thunderstorm",
        _ => "Unknown",
    }
}

pub fn parse_weather(json: &str) -> Option<Weather> {
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    let current = value.get("current")?;
    Some(Weather {
        celsius: current.get("temperature_2m")?.as_f64()?,
        summary: weather_summary(current.get("weather_code")?.as_u64()?),
    })
}

/// Asks Open-Meteo for the weather at `place` ("48.9,2.3") through `curl`
/// (Crystal has no TLS of its own). Blocking; at most ten seconds.
fn read_weather(place: &str) -> Option<Weather> {
    let (lat, lon) = place.split_once(',')?;
    let (lat, lon): (f64, f64) = (lat.trim().parse().ok()?, lon.trim().parse().ok()?);
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat:.1}&longitude={lon:.1}\
         &current=temperature_2m,weather_code"
    );
    let mut curl = std::process::Command::new("curl");
    // The weather follows the system proxy like the apps do.
    crystal_sys::process::apply_child_environment(&mut curl);
    let output = curl
        .args([
            "--silent",
            "--fail",
            "--max-time",
            "10",
            "--proto",
            "=https",
            &url,
        ])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| parse_weather(&String::from_utf8_lossy(&output.stdout)))
        .flatten()
}

// ── State ───────────────────────────────────────────────────────────────

/// What the worker threads hand back.
#[derive(Default)]
struct Results {
    agenda: Option<(i64, Vec<Event>)>,
    weather: Option<Option<Weather>>,
}

/// Direction to step the Today calendar's displayed month.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonthStep {
    Previous,
    Next,
}

/// The Today view's state.
pub struct Today {
    /// The month shown: year and month.
    pub shown: (i32, u32),
    pub agenda: Vec<Event>,
    agenda_at: Option<(Instant, i64)>,
    agenda_busy: bool,
    pub weather: Option<Weather>,
    weather_at: Option<Instant>,
    weather_busy: bool,
    /// When the timer ends, and its length in minutes.
    pub timer: Option<(Instant, u32)>,
    results: Arc<Mutex<Results>>,
    waker: Arc<Waker>,
}

impl Today {
    pub fn new() -> std::io::Result<Self> {
        let (year, month, _) = civil_from_days(today());
        Ok(Self {
            shown: (year, month),
            agenda: Vec::new(),
            agenda_at: None,
            agenda_busy: false,
            weather: None,
            weather_at: None,
            weather_busy: false,
            timer: None,
            results: Arc::new(Mutex::new(Results::default())),
            waker: Arc::new(Waker::new()?),
        })
    }

    pub fn fd(&self) -> crystal_sys::fd::BorrowedFd<'_> {
        use crystal_sys::fd::AsFd;
        self.waker.as_fd()
    }

    /// Shows this month again.
    pub fn reset_month(&mut self) {
        let (year, month, _) = civil_from_days(today());
        self.shown = (year, month);
    }

    pub fn step_month(&mut self, step: MonthStep) {
        let (year, month) = self.shown;
        self.shown = match (step, month) {
            (MonthStep::Next, 12) => (year + 1, 1),
            (MonthStep::Next, m) => (year, m + 1),
            (MonthStep::Previous, 1) => (year - 1, 12),
            (MonthStep::Previous, m) => (year, m - 1),
        };
    }

    /// Starts reading the agenda (and the weather, at `place`, when on)
    /// unless what is held is fresh.
    pub fn refresh(&mut self, weather_place: Option<String>) {
        let now = Instant::now();
        let day = today();
        let agenda_stale = self
            .agenda_at
            .is_none_or(|(at, d)| d != day || now.duration_since(at) > AGENDA_FRESH);
        if agenda_stale && !self.agenda_busy {
            self.agenda_busy = true;
            let (results, waker) = (Arc::clone(&self.results), Arc::clone(&self.waker));
            let _ = std::thread::Builder::new()
                .name("shell-agenda".into())
                .spawn(move || {
                    let events = read_agenda(day);
                    if let Ok(mut results) = results.lock() {
                        results.agenda = Some((day, events));
                    }
                    waker.wake();
                });
        }
        let Some(place) = weather_place else {
            self.weather = None;
            self.weather_at = None;
            return;
        };
        let weather_stale = self
            .weather_at
            .is_none_or(|at| now.duration_since(at) > WEATHER_FRESH);
        if weather_stale && !self.weather_busy {
            self.weather_busy = true;
            let (results, waker) = (Arc::clone(&self.results), Arc::clone(&self.waker));
            let _ = std::thread::Builder::new()
                .name("shell-weather".into())
                .spawn(move || {
                    let weather = read_weather(&place);
                    if let Ok(mut results) = results.lock() {
                        results.weather = Some(weather);
                    }
                    waker.wake();
                });
        }
    }

    /// Takes what the workers found; returns whether anything changed.
    pub fn collect(&mut self) -> bool {
        let _ = self.waker.drain();
        let Ok(mut results) = self.results.lock() else {
            return false;
        };
        let mut changed = false;
        if let Some((day, events)) = results.agenda.take() {
            self.agenda_busy = false;
            self.agenda_at = Some((Instant::now(), day));
            changed |= self.agenda != events;
            self.agenda = events;
        }
        if let Some(weather) = results.weather.take() {
            self.weather_busy = false;
            self.weather_at = Some(Instant::now());
            changed |= self.weather != weather;
            self.weather = weather;
        }
        changed
    }

    pub fn start_timer(&mut self, minutes: u32) {
        self.timer = Some((
            Instant::now() + Duration::from_secs(u64::from(minutes) * 60),
            minutes,
        ));
    }

    pub fn timer_due(&self, now: Instant) -> bool {
        self.timer.is_some_and(|(at, _)| now >= at)
    }
}

/// "Today", "Tomorrow", or "Wednesday 3".
pub fn day_label(day: i64, today: i64) -> String {
    match day - today {
        0 => "Today".into(),
        1 => "Tomorrow".into(),
        _ => {
            let (_, _, d) = civil_from_days(day);
            let name = [
                "Monday",
                "Tuesday",
                "Wednesday",
                "Thursday",
                "Friday",
                "Saturday",
                "Sunday",
            ][weekday(day) as usize];
            format!("{name} {d}")
        }
    }
}

/// An alarm time in the `alarm` preference ("07:30"), or `None` when off.
pub fn parse_alarm(text: &str) -> Option<(u32, u32)> {
    let (hour, minute) = text.split_once(':')?;
    let (hour, minute) = (hour.parse().ok()?, minute.parse().ok()?);
    (hour < 24 && minute < 60).then_some((hour, minute))
}

// ── View ────────────────────────────────────────────────────────────────

use crate::{Msg, Shell};
use crystal_ui::geom::Insets;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Justify, Row};
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{Icon, Label, MonthDay, month_grid, pill_button};

/// Timer lengths offered, in minutes.
pub const TIMER_PRESETS: [u32; 4] = [1, 5, 10, 25];

fn section(title: &str) -> Node<Msg> {
    Node::label(
        Label::new(title)
            .with_style(
                TextStyle::caption()
                    .with_size(12.0)
                    .with_weight(FontWeight::Semibold),
            )
            .secondary(),
    )
}

fn line(left: String, right: String) -> Node<Msg> {
    Node::row(
        Row::new(vec![
            Node::label(
                Label::new(left).with_style(TextStyle::body().with_size(13.0).with_ellipsis(true)),
            )
            .grow(1.0),
            Node::label(
                Label::new(right)
                    .with_style(TextStyle::caption().with_size(12.0).with_tabular(true))
                    .secondary(),
            ),
        ])
        .with_gap(8.0)
        .with_align(Align::Center),
    )
    .fill_width()
}

/// The month calendar's weeks for `year`/`month`, marking `today` and days
/// with events.
pub fn weeks(year: i32, month: u32, today: i64, events: &[Event]) -> Vec<[Option<MonthDay>; 7]> {
    let first = days_from_civil(year, month, 1);
    let lead = weekday(first) as i64;
    let count = i64::from(days_in_month(year, month));
    let mut weeks = Vec::new();
    for week in 0..6 {
        let mut row = [None; 7];
        for (column, slot) in row.iter_mut().enumerate() {
            let index = week * 7 + column as i64 - lead;
            if (0..count).contains(&index) {
                let day = first + index;
                *slot = Some(MonthDay {
                    day: index as u32 + 1,
                    today: day == today,
                    marked: events.iter().any(|e| e.day == day),
                });
            }
        }
        if row.iter().any(Option::is_some) {
            weeks.push(row);
        }
    }
    weeks
}

/// The Today view: calendar, agenda, world clocks, weather, timer, alarm.
pub fn today_view(shell: &Shell) -> Node<Msg> {
    let config = shell.config.current();
    let h24 = config.preference("clock_24h", "on") == "on";
    let today = today();
    let mut rows = Vec::new();
    let empty = Vec::new();
    let (events, shown) = match &shell.today {
        Some(state) => (&state.agenda, state.shown),
        None => {
            let (y, m, _) = civil_from_days(today);
            (&empty, (y, m))
        }
    };
    rows.push(month_grid(
        &format!("{} {}", MONTHS[(shown.1 - 1) as usize], shown.0),
        WEEKDAYS,
        weeks(shown.0, shown.1, today, events),
        Msg::MonthStep(MonthStep::Previous),
        Msg::MonthStep(MonthStep::Next),
    ));

    rows.push(section("Agenda"));
    if events.is_empty() {
        rows.push(
            Node::label(
                Label::new("No events this week")
                    .with_style(TextStyle::caption().with_size(12.0))
                    .muted(),
            )
            .fill_width(),
        );
    } else {
        for event in events.iter().take(8) {
            let when = match event.minute {
                Some(minute) => clock_text(i64::from(minute) * 60, 0, h24),
                None => "All day".to_owned(),
            };
            rows.push(line(
                event.summary.clone(),
                format!("{} · {when}", day_label(event.day, today)),
            ));
        }
    }

    let clocks = world_clocks(config.preference("world_clocks", ""), h24);
    if !clocks.is_empty() {
        rows.push(section("World clocks"));
        for clock in clocks {
            rows.push(line(
                clock.city,
                format!("{} · {}", clock.time, clock.difference),
            ));
        }
    }

    if config.preference("weather", "off") == "on" {
        rows.push(section("Weather"));
        let text = match shell.today.as_ref().and_then(|t| t.weather.as_ref()) {
            Some(weather) => format!("{:.0} °C · {}", weather.celsius, weather.summary),
            None => "Not available".to_owned(),
        };
        rows.push(
            Node::row(
                Row::new(vec![
                    Node::icon(
                        Icon::new(IconName::Sun)
                            .with_size(14.0)
                            .with_box_size(16.0)
                            .with_color(ColorToken::Text2),
                    ),
                    Node::label(Label::new(text).with_style(TextStyle::body().with_size(13.0))),
                ])
                .with_gap(8.0)
                .with_align(Align::Center),
            )
            .fill_width(),
        );
    }

    rows.push(section("Timer"));
    let timer = shell.today.as_ref().and_then(|t| t.timer);
    let timer_row = match timer {
        Some((at, minutes)) => {
            // The end time, not a countdown: no redraw per second.
            let left = at.saturating_duration_since(Instant::now()).as_secs() as i64;
            let ends = clock_text(unix_now() + left + local_offset(), 0, h24);
            vec![
                Node::label(
                    Label::new(format!("{minutes} min · ends at {ends}"))
                        .with_style(TextStyle::body().with_size(13.0)),
                )
                .grow(1.0),
                pill_button(None, "Cancel", false, Msg::Timer(None)),
            ]
        }
        None => TIMER_PRESETS
            .iter()
            .map(|&minutes| {
                pill_button(
                    Some(IconName::Clock),
                    &format!("{minutes} min"),
                    false,
                    Msg::Timer(Some(minutes)),
                )
            })
            .collect(),
    };
    rows.push(
        Node::row(
            Row::new(timer_row)
                .with_gap(6.0)
                .with_align(Align::Center)
                .with_justify(Justify::Start),
        )
        .fill_width(),
    );

    rows.push(section("Alarm"));
    let alarm_on = config.preference("alarm", "off") == "on";
    let alarm_time = parse_alarm(config.preference("alarm_time", "07:00")).unwrap_or((7, 0));
    let alarm_text = clock_text(i64::from(alarm_time.0 * 3600 + alarm_time.1 * 60), 0, h24);
    rows.push(
        Node::row(
            Row::new(vec![
                pill_button(None, "−15", false, Msg::Alarm(Some(-15))),
                Node::label(
                    Label::new(alarm_text).with_style(
                        TextStyle::body()
                            .with_size(15.0)
                            .with_weight(FontWeight::Semibold)
                            .with_tabular(true),
                    ),
                ),
                pill_button(None, "+15", false, Msg::Alarm(Some(15))),
                Node::column(Column::new(Vec::new())).grow(1.0),
                pill_button(
                    Some(IconName::Bell),
                    if alarm_on { "On" } else { "Off" },
                    alarm_on,
                    Msg::Alarm(None),
                ),
            ])
            .with_gap(8.0)
            .with_align(Align::Center),
        )
        .fill_width(),
    );

    Node::column(
        Column::new(rows)
            .with_gap(8.0)
            .with_padding(Insets::xy(4.0, 0.0)),
    )
    .fill_width()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_round_trip_and_know_weekdays() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(
            civil_from_days(days_from_civil(2026, 11, 30)),
            (2026, 11, 30)
        );
        assert_eq!(weekday(days_from_civil(2026, 11, 30)), 0, "a Monday");
        assert_eq!(days_in_month(2028, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
    }

    #[test]
    fn expands_events_and_simple_recurrences() {
        let from = days_from_civil(2026, 11, 30);
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:Stand\r\n -up\r\n\
                   DTSTART;TZID=Europe/Paris:20261102T093000\r\nRRULE:FREQ=WEEKLY\r\n\
                   EXDATE:20261207T093000\r\nEND:VEVENT\r\n\
                   BEGIN:VEVENT\r\nSUMMARY:Holiday\\, all day\r\nDTSTART;VALUE=DATE:20261201\r\n\
                   END:VEVENT\r\nBEGIN:VEVENT\r\nSUMMARY:Later\r\nDTSTART:20270101T100000Z\r\n\
                   END:VEVENT\r\nEND:VCALENDAR\r\n";
        let mut events = events_in(ics, from, 7, 3600);
        events.sort();
        assert_eq!(
            events,
            vec![
                Event {
                    day: from,
                    minute: Some(9 * 60 + 30),
                    summary: "Stand-up".into()
                },
                Event {
                    day: from + 1,
                    minute: None,
                    summary: "Holiday, all day".into()
                },
            ]
        );
        // Monthly on the 31st skips short months.
        let ics = "BEGIN:VEVENT\nDTSTART;VALUE=DATE:20260131\nRRULE:FREQ=MONTHLY\nEND:VEVENT\n";
        let feb = days_from_civil(2026, 2, 1);
        assert!(events_in(ics, feb, 28, 0).is_empty());
        assert_eq!(events_in(ics, days_from_civil(2026, 3, 31), 1, 0).len(), 1);
    }

    #[test]
    fn reads_tzif_offsets() {
        // A hand-made version 1 file: one transition at 1000 to type 1.
        let mut data = b"TZif".to_vec();
        data.extend([0u8; 16]);
        for count in [0u32, 0, 0, 1, 2, 4] {
            data.extend(count.to_be_bytes());
        }
        data.extend(1000i32.to_be_bytes());
        data.push(1);
        data.extend(3600i32.to_be_bytes());
        data.extend([0, 0]);
        data.extend(7200i32.to_be_bytes());
        data.extend([1, 0]);
        data.extend(b"A\0B\0");
        assert_eq!(tzif_offset(&data, 999), Some(3600));
        assert_eq!(tzif_offset(&data, 1000), Some(7200));
        assert_eq!(clock_text(0, 7200, true), "02:00");
        assert_eq!(clock_text(13 * 3600, 0, false), "1:00 PM");
    }

    #[test]
    fn parses_weather_and_alarms() {
        let w = parse_weather(r#"{"current":{"temperature_2m":12.5,"weather_code":61}}"#);
        assert_eq!(
            w,
            Some(Weather {
                celsius: 12.5,
                summary: "Rain"
            })
        );
        assert_eq!(parse_alarm("07:30"), Some((7, 30)));
        assert_eq!(parse_alarm("off"), None);
        assert_eq!(day_label(5, 5), "Today");
    }
}
