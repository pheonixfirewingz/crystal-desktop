//! Civil-calendar arithmetic and the date and time words every Crystal
//! program shows: the one home for days-from-civil, weekdays, month and
//! weekday names, the 12/24-hour clock, and relative times ("5 min ago").

/// Full month names, January first.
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

/// Short month names, January first.
pub const MONTHS_SHORT: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// Full weekday names, Monday first (the order [`weekday`] counts in).
pub const WEEKDAYS: [&str; 7] = [
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
    "Sunday",
];

/// Short weekday names, Monday first.
pub const WEEKDAYS_SHORT: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

/// Days from 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`). `month` is 1–12.
pub const fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let year = year as i64 - if month <= 2 { 1 } else { 0 };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month = month as i64;
    let day_of_year =
        (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The `(year, month, day)` of `days` since 1970-01-01 (Howard Hinnant's
/// `civil_from_days`). `month` is 1–12.
pub const fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * shifted_month + 2) / 5 + 1) as u32;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    } as u32;
    let year = year_of_era + era * 400 + if month <= 2 { 1 } else { 0 };
    (year as i32, month, day)
}

/// The weekday of `days` since 1970-01-01: 0 Monday through 6 Sunday.
pub const fn weekday(days: i64) -> u32 {
    // 1970-01-01 was a Thursday.
    (days + 3).rem_euclid(7) as u32
}

/// The weekday of a civil date: 0 Monday through 6 Sunday.
pub const fn weekday_of(year: i32, month: u32, day: u32) -> u32 {
    weekday(days_from_civil(year, month, day))
}

/// Days in `month` (1–12) of `year`.
pub const fn days_in_month(year: i32, month: u32) -> u32 {
    let next = if month >= 12 {
        days_from_civil(year + 1, 1, 1)
    } else {
        days_from_civil(year, month + 1, 1)
    };
    (next - days_from_civil(year, month, 1)) as u32
}

/// The full name of `month` (1–12; out-of-range values clamp).
pub const fn month_name(month: u32) -> &'static str {
    MONTHS[month_index(month)]
}

/// The short name of `month` (1–12; out-of-range values clamp).
pub const fn month_short(month: u32) -> &'static str {
    MONTHS_SHORT[month_index(month)]
}

/// The full name of weekday `index` (0 Monday; wraps).
pub const fn weekday_name(index: u32) -> &'static str {
    WEEKDAYS[(index % 7) as usize]
}

/// The short name of weekday `index` (0 Monday; wraps).
pub const fn weekday_short(index: u32) -> &'static str {
    WEEKDAYS_SHORT[(index % 7) as usize]
}

const fn month_index(month: u32) -> usize {
    match month {
        0 => 0,
        13.. => 11,
        _ => month as usize - 1,
    }
}

/// The time of day as the clock shows it: `14:05`, or `2:05 PM` on the
/// 12-hour clock.
pub fn clock_text(hour: u32, minute: u32, h24: bool) -> String {
    let hour = hour % 24;
    if h24 {
        format!("{hour:02}:{minute:02}")
    } else {
        let ampm = if hour < 12 { "AM" } else { "PM" };
        format!("{}:{minute:02} {ampm}", (hour + 11) % 12 + 1)
    }
}

/// How long ago something happened, in the spec's words: `now`,
/// `5 min ago`, `2 h ago`, `3 d ago`.
pub fn relative_time(elapsed_secs: u64) -> String {
    match elapsed_secs {
        0..60 => "now".into(),
        60..3600 => format!("{} min ago", elapsed_secs / 60),
        3600..86_400 => format!("{} h ago", elapsed_secs / 3600),
        _ => format!("{} d ago", elapsed_secs / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_days_from_the_unix_epoch() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(days_from_civil(1969, 12, 31), -1);
        assert_eq!(
            days_from_civil(2024, 12, 31) - days_from_civil(2024, 1, 1),
            365
        );
    }

    #[test]
    fn civil_from_days_inverts_days_from_civil() {
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        for days in -800_000..800_000 {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
    }

    #[test]
    fn weekdays_count_from_monday() {
        assert_eq!(weekday_of(1970, 1, 1), 3, "a Thursday");
        assert_eq!(weekday_of(2026, 11, 30), 0, "a Monday");
        assert_eq!(weekday_of(2026, 11, 29), 6, "a Sunday");
        assert_eq!(weekday_of(2000, 1, 1), 5, "a Saturday");
        assert_eq!(weekday_of(1969, 12, 31), 2, "a Wednesday");
        assert_eq!(weekday_name(weekday_of(2026, 11, 19)), "Thursday");
        assert_eq!(weekday_short(weekday_of(2000, 2, 29)), "Tue");
    }

    #[test]
    fn months_have_their_lengths_and_names() {
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2100, 2), 28);
        assert_eq!(days_in_month(2026, 12), 31);
        assert_eq!(days_in_month(2026, 4), 30);
        assert_eq!(month_name(1), "January");
        assert_eq!(month_name(0), "January");
        assert_eq!(month_name(99), "December");
        assert_eq!(month_short(9), "Sep");
    }

    #[test]
    fn clock_reads_both_ways() {
        assert_eq!(clock_text(0, 5, true), "00:05");
        assert_eq!(clock_text(0, 5, false), "12:05 AM");
        assert_eq!(clock_text(12, 30, false), "12:30 PM");
        assert_eq!(clock_text(22, 45, false), "10:45 PM");
        assert_eq!(clock_text(22, 45, true), "22:45");
        assert_eq!(clock_text(9, 0, false), "9:00 AM");
    }

    #[test]
    fn relative_times_read_like_the_spec() {
        assert_eq!(relative_time(0), "now");
        assert_eq!(relative_time(59), "now");
        assert_eq!(relative_time(300), "5 min ago");
        assert_eq!(relative_time(7300), "2 h ago");
        assert_eq!(relative_time(3 * 86_400 + 5), "3 d ago");
    }
}
