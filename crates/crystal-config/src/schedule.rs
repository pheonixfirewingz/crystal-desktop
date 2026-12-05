//! Time-based wallpaper scheduling: seasons, holidays, custom date ranges, and
//! time-of-day windows.
use crystal_sys::time::LocalTime;
use serde_json::{Value, json};
use std::path::Path;
use std::{error, fmt};

use crate::calendar;
use crate::{ConfigError, validate_wallpaper};

/// Most scheduled wallpaper rules a configuration may hold.
pub const MAX_WALLPAPER_RULES: usize = 32;

/// Meteorological seasons (Northern hemisphere, full-year coverage with no gaps).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Season {
    Spring,
    Summer,
    Autumn,
    Winter,
}

pub const SEASONS: [Season; 4] = [
    Season::Spring,
    Season::Summer,
    Season::Autumn,
    Season::Winter,
];

impl Season {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Spring => "spring",
            Self::Summer => "summer",
            Self::Autumn => "autumn",
            Self::Winter => "winter",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Spring => "Spring",
            Self::Summer => "Summer",
            Self::Autumn => "Autumn",
            Self::Winter => "Winter",
        }
    }

    pub const fn summary(self) -> &'static str {
        match self {
            Self::Spring => "Mar 1 – May 31",
            Self::Summer => "Jun 1 – Aug 31",
            Self::Autumn => "Sep 1 – Nov 30",
            Self::Winter => "Dec 1 – Feb 28",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "spring" => Some(Self::Spring),
            "summer" => Some(Self::Summer),
            "autumn" | "fall" => Some(Self::Autumn),
            "winter" => Some(Self::Winter),
            _ => None,
        }
    }

    /// Whether `month` (1–12) falls in this meteorological season.
    pub const fn matches(self, month: u8) -> bool {
        match self {
            Self::Spring => matches!(month, 3..=5),
            Self::Summer => matches!(month, 6..=8),
            Self::Autumn => matches!(month, 9..=11),
            Self::Winter => matches!(month, 12 | 1 | 2),
        }
    }
}

/// How long a holiday wallpaper rule stays active around its holiday.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HolidaySpan {
    /// Only the holiday itself.
    Day,
    /// Seven-day window around the holiday (5 days before through the day after).
    #[default]
    Week,
    /// The entire calendar month containing the holiday.
    Month,
    /// From the 1st of the holiday's month through the day after the holiday.
    MonthUntilDayAfter,
}

pub const HOLIDAY_SPANS: [HolidaySpan; 4] = [
    HolidaySpan::Day,
    HolidaySpan::Week,
    HolidaySpan::Month,
    HolidaySpan::MonthUntilDayAfter,
];

impl HolidaySpan {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::Week => "week",
            Self::Month => "month",
            Self::MonthUntilDayAfter => "month_until_day_after",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Day => "Day only",
            Self::Week => "That week",
            Self::Month => "That month",
            Self::MonthUntilDayAfter => "Month until day after",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "day" | "day_only" => Some(Self::Day),
            "week" | "that_week" => Some(Self::Week),
            "month" | "that_month" => Some(Self::Month),
            "month_until_day_after" | "month-until-day-after" | "until_day_after" => {
                Some(Self::MonthUntilDayAfter)
            }
            _ => None,
        }
    }
}

/// Built-in recurring holidays, including movable dates (Easter, Thanksgiving).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holiday {
    NewYear,
    Valentines,
    Easter,
    Halloween,
    Thanksgiving,
    Christmas,
}

pub const HOLIDAYS: [Holiday; 6] = [
    Holiday::NewYear,
    Holiday::Valentines,
    Holiday::Easter,
    Holiday::Halloween,
    Holiday::Thanksgiving,
    Holiday::Christmas,
];

impl Holiday {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NewYear => "new_year",
            Self::Valentines => "valentines",
            Self::Easter => "easter",
            Self::Halloween => "halloween",
            Self::Thanksgiving => "thanksgiving",
            Self::Christmas => "christmas",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::NewYear => "New Year",
            Self::Valentines => "Valentine’s Day",
            Self::Easter => "Easter",
            Self::Halloween => "Halloween",
            Self::Thanksgiving => "Thanksgiving",
            Self::Christmas => "Christmas",
        }
    }

    pub const fn summary(self) -> &'static str {
        self.summary_for_span(HolidaySpan::Week)
    }

    pub const fn summary_for_span(self, span: HolidaySpan) -> &'static str {
        match (self, span) {
            (Self::NewYear, HolidaySpan::Day) => "Jan 1",
            (Self::NewYear, HolidaySpan::Week) => "Dec 27 – Jan 2",
            (Self::NewYear, HolidaySpan::Month) => "All of Jan",
            (Self::NewYear, HolidaySpan::MonthUntilDayAfter) => "Jan 1 – Jan 2",
            (Self::Valentines, HolidaySpan::Day) => "Feb 14",
            (Self::Valentines, HolidaySpan::Week) => "Feb 9 – Feb 15",
            (Self::Valentines, HolidaySpan::Month) => "All of Feb",
            (Self::Valentines, HolidaySpan::MonthUntilDayAfter) => "Feb 1 – Feb 15",
            (Self::Easter, HolidaySpan::Day) => "Easter Sunday",
            (Self::Easter, HolidaySpan::Week) => "Week of Easter",
            (Self::Easter, HolidaySpan::Month) => "Month of Easter",
            (Self::Easter, HolidaySpan::MonthUntilDayAfter) => "1st of month – Easter Mon",
            (Self::Halloween, HolidaySpan::Day) => "Oct 31",
            (Self::Halloween, HolidaySpan::Week) => "Oct 26 – Nov 1",
            (Self::Halloween, HolidaySpan::Month) => "All of Oct",
            (Self::Halloween, HolidaySpan::MonthUntilDayAfter) => "Oct 1 – Nov 1",
            (Self::Thanksgiving, HolidaySpan::Day) => "4th Thu of Nov",
            (Self::Thanksgiving, HolidaySpan::Week) => "Week of Thanksgiving",
            (Self::Thanksgiving, HolidaySpan::Month) => "All of Nov",
            (Self::Thanksgiving, HolidaySpan::MonthUntilDayAfter) => "Nov 1 – day after",
            (Self::Christmas, HolidaySpan::Day) => "Dec 25",
            (Self::Christmas, HolidaySpan::Week) => "Dec 20 – Dec 26",
            (Self::Christmas, HolidaySpan::Month) => "All of Dec",
            (Self::Christmas, HolidaySpan::MonthUntilDayAfter) => "Dec 1 – Dec 26",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "new_year" | "new-year" | "newyear" => Some(Self::NewYear),
            "valentines" | "valentine" | "valentines_day" => Some(Self::Valentines),
            "easter" => Some(Self::Easter),
            "halloween" => Some(Self::Halloween),
            "thanksgiving" => Some(Self::Thanksgiving),
            "christmas" | "xmas" => Some(Self::Christmas),
            _ => None,
        }
    }

    /// Calendar `(month, day)` of the holiday in `year`.
    pub fn date(self, year: i32) -> (u8, u8) {
        match self {
            Self::NewYear => (1, 1),
            Self::Valentines => (2, 14),
            Self::Easter => easter_sunday(year),
            Self::Halloween => (10, 31),
            Self::Thanksgiving => (11, thanksgiving_day(year)),
            Self::Christmas => (12, 25),
        }
    }

    pub fn matches(self, year: i32, month: u8, day: u8, span: HolidaySpan) -> bool {
        let today = calendar::days_from_civil(year, u32::from(month), u32::from(day));
        match span {
            HolidaySpan::Day => {
                let (h_month, h_day) = self.date(year);
                month == h_month && day == h_day
            }
            HolidaySpan::Week => {
                // Check adjacent years so New Year (Jan 1) covers Dec 27–31 of the prior year.
                for check_year in [year - 1, year, year + 1] {
                    let (h_month, h_day) = self.date(check_year);
                    let target =
                        calendar::days_from_civil(check_year, u32::from(h_month), u32::from(h_day));
                    if today >= target - 5 && today <= target + 1 {
                        return true;
                    }
                }
                false
            }
            HolidaySpan::Month => {
                let (h_month, _) = self.date(year);
                month == h_month
            }
            HolidaySpan::MonthUntilDayAfter => {
                let (h_month, h_day) = self.date(year);
                let start = calendar::days_from_civil(year, u32::from(h_month), 1);
                let end = calendar::days_from_civil(year, u32::from(h_month), u32::from(h_day)) + 1;
                today >= start && today <= end
            }
        }
    }
}

/// When a [`WallpaperRule`] applies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WallpaperWindow {
    Season(Season),
    Holiday {
        holiday: Holiday,
        span: HolidaySpan,
    },
    /// Inclusive recurring calendar date range (wraps New Year when start > end).
    DateRange {
        start_month: u8,
        start_day: u8,
        end_month: u8,
        end_day: u8,
    },
    /// Daily wall-clock window `[start, end)` (wraps midnight when start > end).
    TimeRange {
        start_hour: u8,
        start_minute: u8,
        end_hour: u8,
        end_minute: u8,
    },
}

impl WallpaperWindow {
    /// Higher specificity wins when multiple rules match simultaneously:
    /// time-of-day > custom date range > holiday > season.
    pub const fn priority(self) -> u8 {
        match self {
            Self::Season(_) => 0,
            Self::Holiday { .. } => 1,
            Self::DateRange { .. } => 2,
            Self::TimeRange { .. } => 3,
        }
    }

    /// Whether two windows target the same slot (for upsert deduplication).
    pub fn same_slot(self, other: Self) -> bool {
        match (self, other) {
            (Self::Holiday { holiday: a, .. }, Self::Holiday { holiday: b, .. }) => a == b,
            _ => self == other,
        }
    }

    pub fn matches(self, now: LocalTime) -> bool {
        let month = u8::try_from(now.month).unwrap_or(0);
        let day = u8::try_from(now.day).unwrap_or(0);
        let hour = u8::try_from(now.hour).unwrap_or(0);
        let minute = u8::try_from(now.minute).unwrap_or(0);
        if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 {
            return false;
        }
        match self {
            Self::Season(season) => season.matches(month),
            Self::Holiday { holiday, span } => holiday.matches(now.year, month, day, span),
            Self::DateRange {
                start_month,
                start_day,
                end_month,
                end_day,
            } => date_in_range(month, day, start_month, start_day, end_month, end_day),
            Self::TimeRange {
                start_hour,
                start_minute,
                end_hour,
                end_minute,
            } => time_in_range(hour, minute, start_hour, start_minute, end_hour, end_minute),
        }
    }

    /// A default human-readable name for a rule with this window.
    pub fn default_name(self) -> String {
        match self {
            Self::Season(season) => season.label().into(),
            Self::Holiday { holiday, .. } => holiday.label().into(),
            Self::DateRange {
                start_month,
                start_day,
                end_month,
                end_day,
            } => format_date_range(start_month, start_day, end_month, end_day),
            Self::TimeRange {
                start_hour,
                start_minute,
                end_hour,
                end_minute,
            } => format_time_range(start_hour, start_minute, end_hour, end_minute),
        }
    }

    /// A short description of when this window is active.
    pub fn summary(self) -> String {
        match self {
            Self::Season(season) => season.summary().into(),
            Self::Holiday { holiday, span } => holiday.summary_for_span(span).into(),
            Self::DateRange {
                start_month,
                start_day,
                end_month,
                end_day,
            } => format_date_range(start_month, start_day, end_month, end_day),
            Self::TimeRange {
                start_hour,
                start_minute,
                end_hour,
                end_minute,
            } => format_time_range(start_hour, start_minute, end_hour, end_minute),
        }
    }

    /// Parses a CLI window specification such as `season:autumn`,
    /// `holiday:christmas`, `holiday:christmas:month_until_day_after`,
    /// `date:12-01..12-26`, or `time:20:00..06:00`.
    ///
    /// # Errors
    ///
    /// [`ParseWindowError`] describing the expected syntax when `spec` is malformed.
    pub fn parse_spec(spec: &str) -> Result<Self, ParseWindowError> {
        let spec = spec.trim();
        let (kind, rest) = spec.split_once(':').ok_or(ParseWindowError(
            "rule spec must start with season:, holiday:, date:, or time:",
        ))?;
        match kind.to_ascii_lowercase().as_str() {
            "season" => Season::parse(rest)
                .map(Self::Season)
                .ok_or(ParseWindowError(
                    "unknown season (expected spring, summer, autumn, or winter)",
                )),
            "holiday" => {
                let (holiday_part, span) = match rest.split_once(':') {
                    Some((name, span_str)) => (
                        name,
                        HolidaySpan::parse(span_str).ok_or(ParseWindowError("unknown holiday span (expected day, week, month, or month_until_day_after)"))?,
                    ),
                    None => (rest, HolidaySpan::default()),
                };
                Holiday::parse(holiday_part)
                    .map(|holiday| Self::Holiday { holiday, span })
                    .ok_or(ParseWindowError("unknown holiday (expected new_year, valentines, easter, halloween, thanksgiving, or christmas)"))
            }
            "date" => {
                let (start, end) = split_range(rest).unwrap_or((rest, rest));
                let (start_month, start_day) =
                    parse_month_day(start).ok_or(ParseWindowError("date must use MM-DD format"))?;
                let (end_month, end_day) =
                    parse_month_day(end).ok_or(ParseWindowError("date must use MM-DD format"))?;
                Ok(Self::DateRange {
                    start_month,
                    start_day,
                    end_month,
                    end_day,
                })
            }
            "time" => {
                let (start, end) = split_range(rest)
                    .ok_or(ParseWindowError("time range must use HH:MM..HH:MM format"))?;
                let (start_hour, start_minute) = parse_hour_minute(start)
                    .ok_or(ParseWindowError("time must use HH:MM format (00:00–23:59)"))?;
                let (end_hour, end_minute) = parse_hour_minute(end)
                    .ok_or(ParseWindowError("time must use HH:MM format (00:00–23:59)"))?;
                Ok(Self::TimeRange {
                    start_hour,
                    start_minute,
                    end_hour,
                    end_minute,
                })
            }
            _ => Err(ParseWindowError(
                "rule spec must start with season:, holiday:, date:, or time:",
            )),
        }
    }

    /// Parses a user-entered custom date range such as `"Birthday, 07-14"` or
    /// `"Holiday Season, 12-01 to 12-26"` or `"12-01 to 12-26"`.
    ///
    /// # Errors
    ///
    /// [`ParseWindowError`] when `input` does not contain a valid `MM-DD` date or range.
    pub fn parse_date_dialog(input: &str) -> Result<(String, Self), ParseWindowError> {
        let trimmed = input.trim();
        let (custom_name, range_part) = match trimmed.split_once(',') {
            Some((name, rest)) => (Some(name.trim()), rest.trim()),
            None => (None, trimmed),
        };
        let (start, end) = split_range(range_part).unwrap_or((range_part, range_part));
        let (start_month, start_day) = parse_month_day(start).ok_or(ParseWindowError(
            "Enter MM-DD or Name, MM-DD to MM-DD (e.g. 12-01 to 12-26).",
        ))?;
        let (end_month, end_day) = parse_month_day(end).ok_or(ParseWindowError(
            "Enter MM-DD or Name, MM-DD to MM-DD (e.g. 12-01 to 12-26).",
        ))?;
        let window = Self::DateRange {
            start_month,
            start_day,
            end_month,
            end_day,
        };
        let name = custom_name
            .filter(|name| !name.is_empty() && name.len() <= 64 && !name.contains('\0'))
            .map_or_else(|| window.default_name(), str::to_owned);
        Ok((name, window))
    }

    /// Parses a user-entered custom time range such as `"Night, 20:00 to 06:00"`
    /// or `"20:00 to 06:00"`.
    ///
    /// # Errors
    ///
    /// [`ParseWindowError`] when `input` does not contain a valid `HH:MM` time range.
    pub fn parse_time_dialog(input: &str) -> Result<(String, Self), ParseWindowError> {
        let trimmed = input.trim();
        let (custom_name, range_part) = match trimmed.split_once(',') {
            Some((name, rest)) => (Some(name.trim()), rest.trim()),
            None => (None, trimmed),
        };
        let (start, end) = split_range(range_part).ok_or(ParseWindowError(
            "Enter HH:MM to HH:MM or Name, HH:MM to HH:MM (e.g. Night, 20:00 to 06:00).",
        ))?;
        let (start_hour, start_minute) = parse_hour_minute(start).ok_or(ParseWindowError(
            "Use 24-hour HH:MM times from 00:00 to 23:59.",
        ))?;
        let (end_hour, end_minute) = parse_hour_minute(end).ok_or(ParseWindowError(
            "Use 24-hour HH:MM times from 00:00 to 23:59.",
        ))?;
        let window = Self::TimeRange {
            start_hour,
            start_minute,
            end_hour,
            end_minute,
        };
        let name = custom_name
            .filter(|name| !name.is_empty() && name.len() <= 64 && !name.contains('\0'))
            .map_or_else(|| window.default_name(), str::to_owned);
        Ok((name, window))
    }
}

/// Why a wallpaper window specification or dialog entry did not parse. The
/// message is a sentence for the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParseWindowError(&'static str);

impl fmt::Display for ParseWindowError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.0)
    }
}

impl error::Error for ParseWindowError {}

/// One scheduled wallpaper override.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WallpaperRule {
    pub name: String,
    pub when: WallpaperWindow,
    /// Built-in preset name or `.png` path (same format as `Config::wallpaper`).
    pub wallpaper: String,
    pub enabled: bool,
}

/// Time-based wallpaper schedule persisted in `config.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WallpaperSchedule {
    pub enabled: bool,
    pub rules: Vec<WallpaperRule>,
}

impl WallpaperSchedule {
    /// Returns the index and rule currently active for `now`, if the schedule
    /// is enabled and at least one enabled rule matches.
    pub fn active_rule(&self, now: LocalTime) -> Option<(usize, &WallpaperRule)> {
        if !self.enabled {
            return None;
        }
        let mut best: Option<(u8, usize, &WallpaperRule)> = None;
        for (index, rule) in self.rules.iter().enumerate() {
            if !rule.enabled || !rule.when.matches(now) {
                continue;
            }
            let priority = rule.when.priority();
            if best.is_none_or(|(best_priority, _, _)| priority > best_priority) {
                best = Some((priority, index, rule));
            }
        }
        best.map(|(_, index, rule)| (index, rule))
    }

    /// Returns the scheduled wallpaper value for `now`, or `None` when the
    /// default wallpaper should be used.
    pub fn resolve(&self, now: LocalTime) -> Option<&str> {
        self.active_rule(now)
            .map(|(_, rule)| rule.wallpaper.as_str())
    }

    /// Inserts or replaces a rule with the same [`WallpaperWindow`] slot. Returns
    /// `false` if the rule limit (`MAX_WALLPAPER_RULES`) would be exceeded.
    pub fn upsert_rule(&mut self, rule: WallpaperRule) -> bool {
        if let Some(existing) = self.rules.iter_mut().find(|r| r.when.same_slot(rule.when)) {
            *existing = rule;
            return true;
        }
        if self.rules.len() >= MAX_WALLPAPER_RULES {
            return false;
        }
        self.rules.push(rule);
        true
    }
}

/// Scans `dir` for `.png` files whose filename stem matches a built-in season
/// or holiday (e.g. `autumn.png`, `christmas.png`, `easter.png`,
/// `halloween.png`, `spring.png`, `summer.png`, `winter.png`) and returns
/// ready-to-use rules sorted in a deterministic order (holidays first, then
/// seasons).
pub fn discover_wallpapers_in_dir(dir: &Path) -> Vec<WallpaperRule> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<WallpaperRule> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let is_png = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png"));
        if !is_png {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let window = Holiday::parse(stem)
            .map(|holiday| WallpaperWindow::Holiday {
                holiday,
                span: HolidaySpan::default(),
            })
            .or_else(|| Season::parse(stem).map(WallpaperWindow::Season));
        let Some(when) = window else {
            continue;
        };
        let wallpaper = path.to_string_lossy().into_owned();
        if validate_wallpaper(&wallpaper).is_err() {
            continue;
        }
        if !found.iter().any(|rule| rule.when == when) {
            found.push(WallpaperRule {
                name: when.default_name(),
                when,
                wallpaper,
                enabled: true,
            });
        }
    }
    found.sort_by_key(|rule| match rule.when {
        WallpaperWindow::Holiday { holiday, .. } => (0u8, holiday as u8),
        WallpaperWindow::Season(s) => (1u8, s as u8),
        WallpaperWindow::DateRange { .. } => (2u8, 0),
        WallpaperWindow::TimeRange { .. } => (3u8, 0),
    });
    found
}

const INVALID_SCHEDULE: ConfigError = ConfigError::Invalid(
    "wallpaper_schedule must be an object with enabled (bool) and at most 32 valid rules",
);

pub(crate) fn parse_wallpaper_schedule(
    object: &serde_json::Map<String, Value>,
) -> Result<WallpaperSchedule, ConfigError> {
    let Some(value) = object.get("wallpaper_schedule") else {
        return Ok(WallpaperSchedule::default());
    };
    let schedule = value.as_object().ok_or(INVALID_SCHEDULE)?;
    let enabled = match schedule.get("enabled") {
        None => false,
        Some(Value::Bool(enabled)) => *enabled,
        Some(_) => return Err(INVALID_SCHEDULE),
    };
    let rules = match schedule.get("rules") {
        None => Vec::new(),
        Some(Value::Array(items)) if items.len() <= MAX_WALLPAPER_RULES => items
            .iter()
            .map(parse_rule)
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => return Err(INVALID_SCHEDULE),
    };
    Ok(WallpaperSchedule { enabled, rules })
}

fn parse_rule(value: &Value) -> Result<WallpaperRule, ConfigError> {
    let rule = value.as_object().ok_or(INVALID_SCHEDULE)?;
    let name = rule
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty() && name.len() <= 64 && !name.contains('\0'))
        .ok_or(INVALID_SCHEDULE)?
        .to_owned();
    let wallpaper = rule
        .get("wallpaper")
        .and_then(Value::as_str)
        .ok_or(INVALID_SCHEDULE)?;
    validate_wallpaper(wallpaper)?;
    let enabled = match rule.get("enabled") {
        None => true,
        Some(Value::Bool(enabled)) => *enabled,
        Some(_) => return Err(INVALID_SCHEDULE),
    };
    let when_obj = rule
        .get("when")
        .and_then(Value::as_object)
        .ok_or(INVALID_SCHEDULE)?;
    let kind = when_obj
        .get("kind")
        .and_then(Value::as_str)
        .ok_or(INVALID_SCHEDULE)?;
    let when = match kind {
        "season" => {
            let season = when_obj
                .get("season")
                .and_then(Value::as_str)
                .and_then(Season::parse)
                .ok_or(INVALID_SCHEDULE)?;
            WallpaperWindow::Season(season)
        }
        "holiday" => {
            let holiday = when_obj
                .get("holiday")
                .and_then(Value::as_str)
                .and_then(Holiday::parse)
                .ok_or(INVALID_SCHEDULE)?;
            let span = match when_obj.get("span") {
                None => HolidaySpan::default(),
                Some(value) => value
                    .as_str()
                    .and_then(HolidaySpan::parse)
                    .ok_or(INVALID_SCHEDULE)?,
            };
            WallpaperWindow::Holiday { holiday, span }
        }
        "date_range" => {
            let (start_month, start_day) = when_obj
                .get("start")
                .and_then(Value::as_str)
                .and_then(parse_month_day)
                .ok_or(INVALID_SCHEDULE)?;
            let (end_month, end_day) = when_obj
                .get("end")
                .and_then(Value::as_str)
                .and_then(parse_month_day)
                .ok_or(INVALID_SCHEDULE)?;
            WallpaperWindow::DateRange {
                start_month,
                start_day,
                end_month,
                end_day,
            }
        }
        "time_range" => {
            let (start_hour, start_minute) = when_obj
                .get("start")
                .and_then(Value::as_str)
                .and_then(parse_hour_minute)
                .ok_or(INVALID_SCHEDULE)?;
            let (end_hour, end_minute) = when_obj
                .get("end")
                .and_then(Value::as_str)
                .and_then(parse_hour_minute)
                .ok_or(INVALID_SCHEDULE)?;
            WallpaperWindow::TimeRange {
                start_hour,
                start_minute,
                end_hour,
                end_minute,
            }
        }
        _ => return Err(INVALID_SCHEDULE),
    };
    Ok(WallpaperRule {
        name,
        when,
        wallpaper: wallpaper.to_owned(),
        enabled,
    })
}

pub(crate) fn serialize_wallpaper_schedule(schedule: &WallpaperSchedule) -> Value {
    json!({
        "enabled": schedule.enabled,
        "rules": schedule.rules.iter().map(|rule| {
            let when = match rule.when {
                WallpaperWindow::Season(season) => json!({
                    "kind": "season",
                    "season": season.as_str(),
                }),
                WallpaperWindow::Holiday { holiday, span } => json!({
                    "kind": "holiday",
                    "holiday": holiday.as_str(),
                    "span": span.as_str(),
                }),
                WallpaperWindow::DateRange {
                    start_month,
                    start_day,
                    end_month,
                    end_day,
                } => json!({
                    "kind": "date_range",
                    "start": format!("{start_month:02}-{start_day:02}"),
                    "end": format!("{end_month:02}-{end_day:02}"),
                }),
                WallpaperWindow::TimeRange {
                    start_hour,
                    start_minute,
                    end_hour,
                    end_minute,
                } => json!({
                    "kind": "time_range",
                    "start": format!("{start_hour:02}:{start_minute:02}"),
                    "end": format!("{end_hour:02}:{end_minute:02}"),
                }),
            };
            json!({
                "name": rule.name,
                "when": when,
                "wallpaper": rule.wallpaper,
                "enabled": rule.enabled,
            })
        }).collect::<Vec<_>>(),
    })
}

fn split_range(value: &str) -> Option<(&str, &str)> {
    for sep in ["..", " to ", "–", " - "] {
        if let Some((a, b)) = value.split_once(sep) {
            return Some((a.trim(), b.trim()));
        }
    }
    None
}

fn parse_month_day(value: &str) -> Option<(u8, u8)> {
    let (month, day) = value
        .trim()
        .split_once('-')
        .or_else(|| value.trim().split_once('/'))?;
    let month: u8 = month.trim().parse().ok()?;
    let day: u8 = day.trim().parse().ok()?;
    if !(1..=12).contains(&month) || day == 0 || day > max_days_in_month(month) {
        return None;
    }
    Some((month, day))
}

fn parse_hour_minute(value: &str) -> Option<(u8, u8)> {
    let (hour, minute) = value.trim().split_once(':')?;
    let hour: u8 = hour.trim().parse().ok()?;
    let minute: u8 = minute.trim().parse().ok()?;
    if hour > 23 || minute > 59 {
        return None;
    }
    Some((hour, minute))
}

const fn max_days_in_month(month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 29,
        _ => 0,
    }
}

fn format_month_day(month: u8, day: u8) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let name = MONTHS
        .get(usize::from(month.saturating_sub(1)))
        .copied()
        .unwrap_or("?");
    format!("{name} {day}")
}

fn format_date_range(start_month: u8, start_day: u8, end_month: u8, end_day: u8) -> String {
    if (start_month, start_day) == (end_month, end_day) {
        format_month_day(start_month, start_day)
    } else {
        format!(
            "{} – {}",
            format_month_day(start_month, start_day),
            format_month_day(end_month, end_day)
        )
    }
}

fn format_time_range(start_hour: u8, start_minute: u8, end_hour: u8, end_minute: u8) -> String {
    format!("{start_hour:02}:{start_minute:02} – {end_hour:02}:{end_minute:02}")
}

const fn date_in_range(
    month: u8,
    day: u8,
    start_month: u8,
    start_day: u8,
    end_month: u8,
    end_day: u8,
) -> bool {
    let now = (month, day);
    let start = (start_month, start_day);
    let end = (end_month, end_day);
    if start.0 < end.0 || (start.0 == end.0 && start.1 <= end.1) {
        (now.0 > start.0 || (now.0 == start.0 && now.1 >= start.1))
            && (now.0 < end.0 || (now.0 == end.0 && now.1 <= end.1))
    } else {
        // Wraps across Dec 31 -> Jan 1.
        (now.0 > start.0 || (now.0 == start.0 && now.1 >= start.1))
            || (now.0 < end.0 || (now.0 == end.0 && now.1 <= end.1))
    }
}

const fn time_in_range(
    hour: u8,
    minute: u8,
    start_hour: u8,
    start_minute: u8,
    end_hour: u8,
    end_minute: u8,
) -> bool {
    let now = hour as u16 * 60 + minute as u16;
    let start = start_hour as u16 * 60 + start_minute as u16;
    let end = end_hour as u16 * 60 + end_minute as u16;
    if start == end {
        true
    } else if start < end {
        now >= start && now < end
    } else {
        // Wraps across midnight (e.g. 20:00 -> 06:00).
        now >= start || now < end
    }
}

/// Meeus/Jones/Butcher Gregorian Easter Sunday `(month, day)`.
pub fn easter_sunday(year: i32) -> (u8, u8) {
    let a = year.rem_euclid(19);
    let b = year.div_euclid(100);
    let c = year.rem_euclid(100);
    let d = b.div_euclid(4);
    let e = b.rem_euclid(4);
    let f = (b + 8).div_euclid(25);
    let g = (b - f + 1).div_euclid(3);
    let h = (19 * a + b - d - g + 15).rem_euclid(30);
    let i = c.div_euclid(4);
    let k = c.rem_euclid(4);
    let l = (32 + 2 * e + 2 * i - h - k).rem_euclid(7);
    let m = (a + 11 * h + 22 * l).div_euclid(451);
    let month = (h + l - 7 * m + 114).div_euclid(31) as u8;
    let day = ((h + l - 7 * m + 114).rem_euclid(31) + 1) as u8;
    (month, day)
}

/// Day of November for the 4th Thursday (US Thanksgiving).
pub fn thanksgiving_day(year: i32) -> u8 {
    // Sakamoto's algorithm: 0 = Sunday .. 4 = Thursday .. 6 = Saturday.
    // Month table: [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4]; November (index 10) = 2.
    let y = year;
    let t = 2;
    let nov1_dow = (y + y / 4 - y / 100 + y / 400 + t + 1).rem_euclid(7) as u8;
    let first_thursday = 1 + (4 + 7 - nov1_dow) % 7;
    first_thursday + 21
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Config;

    fn dt(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> LocalTime {
        LocalTime {
            year,
            month,
            day,
            hour,
            minute,
            second: 0,
        }
    }

    #[test]
    fn seasons_cover_entire_year_without_overlap() {
        for month in 1..=12u32 {
            let matching: Vec<_> = SEASONS
                .into_iter()
                .filter(|s| WallpaperWindow::Season(*s).matches(dt(2026, month, 15, 12, 0)))
                .collect();
            assert_eq!(matching.len(), 1, "month {month}");
        }
        assert!(Season::Winter.matches(12));
        assert!(Season::Winter.matches(2));
        assert!(Season::Spring.matches(3));
        assert!(Season::Summer.matches(7));
        assert!(Season::Autumn.matches(11));
    }

    #[test]
    fn easter_and_thanksgiving_dates_are_accurate() {
        assert_eq!(easter_sunday(2024), (3, 31));
        assert_eq!(easter_sunday(2025), (4, 20));
        assert_eq!(easter_sunday(2026), (4, 5));
        assert_eq!(easter_sunday(2027), (3, 28));

        // 2024 Easter is Mar 31.
        // Day only: Mar 31
        assert!(!Holiday::Easter.matches(2024, 3, 30, HolidaySpan::Day));
        assert!(Holiday::Easter.matches(2024, 3, 31, HolidaySpan::Day));
        assert!(!Holiday::Easter.matches(2024, 4, 1, HolidaySpan::Day));
        // Week (5 days before through day after): Mar 26 .. Apr 1
        assert!(!Holiday::Easter.matches(2024, 3, 25, HolidaySpan::Week));
        assert!(Holiday::Easter.matches(2024, 3, 26, HolidaySpan::Week));
        assert!(Holiday::Easter.matches(2024, 3, 31, HolidaySpan::Week));
        assert!(Holiday::Easter.matches(2024, 4, 1, HolidaySpan::Week));
        assert!(!Holiday::Easter.matches(2024, 4, 2, HolidaySpan::Week));
        // Month: all of March 2024
        assert!(Holiday::Easter.matches(2024, 3, 1, HolidaySpan::Month));
        assert!(Holiday::Easter.matches(2024, 3, 31, HolidaySpan::Month));
        assert!(!Holiday::Easter.matches(2024, 4, 1, HolidaySpan::Month));
        // Month until day after: Mar 1 .. Apr 1
        assert!(Holiday::Easter.matches(2024, 3, 1, HolidaySpan::MonthUntilDayAfter));
        assert!(Holiday::Easter.matches(2024, 4, 1, HolidaySpan::MonthUntilDayAfter));
        assert!(!Holiday::Easter.matches(2024, 4, 2, HolidaySpan::MonthUntilDayAfter));

        // Christmas spans:
        assert!(Holiday::Christmas.matches(2026, 12, 25, HolidaySpan::Day));
        assert!(!Holiday::Christmas.matches(2026, 12, 24, HolidaySpan::Day));
        assert!(Holiday::Christmas.matches(2026, 12, 20, HolidaySpan::Week));
        assert!(Holiday::Christmas.matches(2026, 12, 26, HolidaySpan::Week));
        assert!(!Holiday::Christmas.matches(2026, 12, 19, HolidaySpan::Week));
        assert!(!Holiday::Christmas.matches(2026, 12, 27, HolidaySpan::Week));
        assert!(Holiday::Christmas.matches(2026, 12, 1, HolidaySpan::Month));
        assert!(Holiday::Christmas.matches(2026, 12, 31, HolidaySpan::Month));
        assert!(Holiday::Christmas.matches(2026, 12, 1, HolidaySpan::MonthUntilDayAfter));
        assert!(Holiday::Christmas.matches(2026, 12, 26, HolidaySpan::MonthUntilDayAfter));
        assert!(!Holiday::Christmas.matches(2026, 12, 27, HolidaySpan::MonthUntilDayAfter));

        // Halloween month_until_day_after crosses into Nov 1; New Year week crosses into Dec 27.
        assert!(Holiday::Halloween.matches(2026, 10, 1, HolidaySpan::MonthUntilDayAfter));
        assert!(Holiday::Halloween.matches(2026, 11, 1, HolidaySpan::MonthUntilDayAfter));
        assert!(!Holiday::Halloween.matches(2026, 11, 2, HolidaySpan::MonthUntilDayAfter));
        assert!(Holiday::NewYear.matches(2026, 12, 27, HolidaySpan::Week));
        assert!(Holiday::NewYear.matches(2027, 1, 2, HolidaySpan::Week));
        assert!(!Holiday::NewYear.matches(2026, 12, 26, HolidaySpan::Week));

        // US Thanksgiving (4th Thursday of November).
        assert_eq!(thanksgiving_day(2024), 28);
        assert_eq!(thanksgiving_day(2025), 27);
        assert_eq!(thanksgiving_day(2026), 26);
        assert!(Holiday::Thanksgiving.matches(2026, 11, 26, HolidaySpan::Day));
        assert!(!Holiday::Thanksgiving.matches(2026, 11, 25, HolidaySpan::Day));
    }

    #[test]
    fn specificity_resolves_time_over_date_over_holiday_over_season() {
        let schedule = WallpaperSchedule {
            enabled: true,
            rules: vec![
                WallpaperRule {
                    name: "Winter".into(),
                    when: WallpaperWindow::Season(Season::Winter),
                    wallpaper: "/wallpapers/winter.png".into(),
                    enabled: true,
                },
                WallpaperRule {
                    name: "Christmas".into(),
                    when: WallpaperWindow::Holiday {
                        holiday: Holiday::Christmas,
                        span: HolidaySpan::Week,
                    },
                    wallpaper: "/wallpapers/christmas.png".into(),
                    enabled: true,
                },
                WallpaperRule {
                    name: "Christmas Eve Special".into(),
                    when: WallpaperWindow::DateRange {
                        start_month: 12,
                        start_day: 24,
                        end_month: 12,
                        end_day: 24,
                    },
                    wallpaper: "ember".into(),
                    enabled: true,
                },
                WallpaperRule {
                    name: "Night".into(),
                    when: WallpaperWindow::TimeRange {
                        start_hour: 22,
                        start_minute: 0,
                        end_hour: 6,
                        end_minute: 0,
                    },
                    wallpaper: "midnight".into(),
                    enabled: true,
                },
            ],
        };

        // Dec 10 midday -> Winter
        assert_eq!(
            schedule.resolve(dt(2026, 12, 10, 12, 0)),
            Some("/wallpapers/winter.png")
        );
        // Dec 25 midday -> Christmas overrides Winter even though Winter is listed first
        assert_eq!(
            schedule.resolve(dt(2026, 12, 25, 12, 0)),
            Some("/wallpapers/christmas.png")
        );
        // Dec 24 midday -> custom DateRange overrides Christmas
        assert_eq!(schedule.resolve(dt(2026, 12, 24, 12, 0)), Some("ember"));
        // Dec 24 23:30 -> Night TimeRange overrides DateRange (and wraps midnight)
        assert_eq!(schedule.resolve(dt(2026, 12, 24, 23, 30)), Some("midnight"));
        assert_eq!(schedule.resolve(dt(2026, 12, 25, 2, 15)), Some("midnight"));
        assert_eq!(
            schedule.resolve(dt(2026, 12, 25, 6, 0)),
            Some("/wallpapers/christmas.png")
        );
    }

    #[test]
    fn year_wrapping_date_ranges_and_specs_work() {
        let win = WallpaperWindow::parse_spec("date:12-28..01-04").unwrap();
        assert!(win.matches(dt(2026, 12, 28, 10, 0)));
        assert!(win.matches(dt(2026, 12, 31, 23, 59)));
        assert!(win.matches(dt(2027, 1, 1, 0, 0)));
        assert!(win.matches(dt(2027, 1, 4, 18, 0)));
        assert!(!win.matches(dt(2027, 1, 5, 0, 0)));

        let (name, parsed) = WallpaperWindow::parse_date_dialog("Holiday, 12-01 to 12-26").unwrap();
        assert_eq!(name, "Holiday");
        assert!(parsed.matches(dt(2026, 12, 15, 12, 0)));

        let (tname, tparsed) = WallpaperWindow::parse_time_dialog("Night, 20:00 to 06:00").unwrap();
        assert_eq!(tname, "Night");
        assert!(tparsed.matches(dt(2026, 6, 1, 21, 0)));
        assert!(!tparsed.matches(dt(2026, 6, 1, 12, 0)));
    }

    #[test]
    fn schedule_round_trips_through_config_json_and_validates() {
        let mut config = Config::default();
        config.wallpaper_schedule.enabled = true;
        config.wallpaper_schedule.rules = vec![
            WallpaperRule {
                name: "Autumn".into(),
                when: WallpaperWindow::Season(Season::Autumn),
                wallpaper: "~/Pictures/wallpapers/autumn.png".into(),
                enabled: true,
            },
            WallpaperRule {
                name: "Halloween".into(),
                when: WallpaperWindow::Holiday {
                    holiday: Holiday::Halloween,
                    span: HolidaySpan::MonthUntilDayAfter,
                },
                wallpaper: "~/Pictures/wallpapers/halloween.png".into(),
                enabled: true,
            },
            WallpaperRule {
                name: "Summer Break".into(),
                when: WallpaperWindow::DateRange {
                    start_month: 7,
                    start_day: 1,
                    end_month: 7,
                    end_day: 14,
                },
                wallpaper: "dusk".into(),
                enabled: false,
            },
            WallpaperRule {
                name: "Night".into(),
                when: WallpaperWindow::TimeRange {
                    start_hour: 21,
                    start_minute: 30,
                    end_hour: 6,
                    end_minute: 0,
                },
                wallpaper: "midnight".into(),
                enabled: true,
            },
        ];

        let json = config.to_pretty_json().unwrap();
        let parsed = Config::parse(&json).unwrap();
        assert_eq!(parsed.wallpaper_schedule, config.wallpaper_schedule);
        assert_eq!(
            parsed.effective_wallpaper(Some(dt(2026, 10, 31, 14, 0))),
            "~/Pictures/wallpapers/halloween.png"
        );
        assert_eq!(
            parsed.effective_wallpaper(Some(dt(2026, 11, 23, 14, 0))),
            "~/Pictures/wallpapers/autumn.png"
        );
        // When schedule is disabled, falls back to default wallpaper.
        let mut disabled = parsed;
        disabled.wallpaper_schedule.enabled = false;
        assert_eq!(
            disabled.effective_wallpaper(Some(dt(2026, 10, 31, 14, 0))),
            "aurora"
        );

        // Invalid rules are rejected.
        for bad in [
            r#"{"schema_version":1,"wallpaper_schedule":{"enabled":"yes"}}"#,
            r#"{"schema_version":1,"wallpaper_schedule":{"enabled":true,"rules":[{"name":"","when":{"kind":"season","season":"winter"},"wallpaper":"snow"}]}}"#,
            r#"{"schema_version":1,"wallpaper_schedule":{"enabled":true,"rules":[{"name":"X","when":{"kind":"season","season":"monsoon"},"wallpaper":"snow"}]}}"#,
            r#"{"schema_version":1,"wallpaper_schedule":{"enabled":true,"rules":[{"name":"X","when":{"kind":"date_range","start":"13-01","end":"12-31"},"wallpaper":"snow"}]}}"#,
            r#"{"schema_version":1,"wallpaper_schedule":{"enabled":true,"rules":[{"name":"X","when":{"kind":"time_range","start":"25:00","end":"06:00"},"wallpaper":"snow"}]}}"#,
            r#"{"schema_version":1,"wallpaper_schedule":{"enabled":true,"rules":[{"name":"X","when":{"kind":"holiday","holiday":"christmas"},"wallpaper":"/tmp/not-png.jpg"}]}}"#,
        ] {
            assert!(Config::parse(bad.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn discovers_holiday_and_season_pngs_in_directory() {
        let dir =
            std::env::temp_dir().join(format!("crystal-config-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for file in [
            "spring.png",
            "summer.png",
            "autumn.png",
            "winter.png",
            "christmas.png",
            "easter.png",
            "halloween.png",
            "random.png",
            "notes.txt",
        ] {
            std::fs::write(dir.join(file), b"").unwrap();
        }
        let discovered = discover_wallpapers_in_dir(&dir);
        assert_eq!(discovered.len(), 7);
        assert_eq!(
            discovered[0].when,
            WallpaperWindow::Holiday {
                holiday: Holiday::Easter,
                span: HolidaySpan::Week,
            }
        );
        assert_eq!(
            discovered[1].when,
            WallpaperWindow::Holiday {
                holiday: Holiday::Halloween,
                span: HolidaySpan::Week,
            }
        );
        assert_eq!(
            discovered[2].when,
            WallpaperWindow::Holiday {
                holiday: Holiday::Christmas,
                span: HolidaySpan::Week,
            }
        );
        assert_eq!(discovered[3].when, WallpaperWindow::Season(Season::Spring));
        assert_eq!(discovered[4].when, WallpaperWindow::Season(Season::Summer));
        assert_eq!(discovered[5].when, WallpaperWindow::Season(Season::Autumn));
        assert_eq!(discovered[6].when, WallpaperWindow::Season(Season::Winter));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
