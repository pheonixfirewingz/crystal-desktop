//! Refract choice lists and the values they stand for.

use std::time::Duration;

/// Refract › Keyboard slider defaults (percent), matching 25 keys a second
/// after 600 ms.
pub const DEFAULT_REPEAT_RATE: &str = "44";
pub const DEFAULT_REPEAT_DELAY: &str = "50";

/// Key repeat rate for the `repeat_rate` slider: 5 to 50 keys a second.
pub fn repeat_rate_hz(percent: u8) -> u32 {
    5 + (u32::from(percent.min(100)) * 45 + 50) / 100
}

/// Delay before repeat for the `repeat_delay` slider: 1000 down to 200 ms.
pub fn repeat_delay_ms(percent: u8) -> u32 {
    1000 - u32::from(percent.min(100)) * 8
}

/// Refract › Mouse default for `double_click` (percent): 600 ms.
pub const DEFAULT_DOUBLE_CLICK: &str = "50";

/// Longest gap between the two clicks of a double click, for the
/// `double_click` slider: 1000 down to 200 ms.
pub fn double_click_ms(percent: u8) -> u32 {
    1000 - u32::from(percent.min(100)) * 8
}

/// The double-click time `config` asks for.
pub fn double_click(config: &crate::Config) -> Duration {
    let percent = config
        .preference("double_click", DEFAULT_DOUBLE_CLICK)
        .parse()
        .unwrap_or(50);
    Duration::from_millis(u64::from(double_click_ms(percent)))
}

/// Pointer speed multiplier for the `pointer_speed` slider: half to double
/// speed, 1.0 at the middle.
pub fn pointer_speed(percent: u8) -> f64 {
    2f64.powf((f64::from(percent.min(100)) - 50.0) / 50.0)
}

/// Refract › Displays › Rendering, stored as the `renderer` preference.
/// Software composes the whole desktop on the CPU: the compositor loads no
/// GPU driver and offers no GPU buffers, so apps draw into shared memory.
pub const RENDERER_CHOICES: [&str; 2] = ["Automatic", "Software"];

/// Refract › Displays › Scale, stored as the `display_scale` preference.
/// Quarter-step percentages match `plan/ui_design_spec.md` and keep glyph and
/// icon caches compact and reusable.
pub const DISPLAY_SCALE_CHOICES: [&str; 6] = ["Auto", "100%", "125%", "150%", "175%", "200%"];

/// Parses a `display_scale` preference into a `wp_fractional_scale_v1`
/// numerator (120 = 1.0×). Returns `None` for `"Auto"` or unrecognized values.
pub fn display_scale_120(choice: &str) -> Option<u32> {
    match choice.trim() {
        "100%" => Some(120),
        "125%" => Some(150),
        "150%" => Some(180),
        "175%" => Some(210),
        "200%" => Some(240),
        "300%" => Some(360),
        _ => None,
    }
}

/// Default scale numerator (in 1/120ths) for a physical display resolution
/// when `display_scale` is `"Auto"`, matching `plan/ui_design_spec.md`.
pub const fn default_scale_120_for_resolution(phys_w: u32, _phys_h: u32) -> u32 {
    if phys_w >= 3840 {
        240 // 200% for 4K
    } else if phys_w >= 2560 {
        150 // 125% for 1440p
    } else {
        120 // 100% for 1080p / 720p
    }
}

/// Formats a `wp_fractional_scale_v1` numerator (120 = 1.0×) as a percentage.
pub fn format_scale_120(scale_120: u32) -> String {
    let pct = (u64::from(scale_120.max(120)) * 100 + 60) / 120;
    format!("{pct}%")
}

/// Idle time before the screen turns off for the `screen_off` choice;
/// `None` for Never.
pub fn screen_off(choice: &str) -> Option<Duration> {
    let minutes = match choice {
        "Never" => return None,
        "After 1 minute" => 1,
        "After 2 minutes" => 2,
        "After 10 minutes" => 10,
        "After 15 minutes" => 15,
        _ => 5,
    };
    Some(Duration::from_secs(minutes * 60))
}

/// Refract › Privacy & Security › Screen lock, stored as `screen_lock`.
pub const SCREEN_LOCK_CHOICES: [&str; 4] = [
    "After 1 minute",
    "After 5 minutes",
    "After 15 minutes",
    "Never",
];
/// The `screen_lock` choice when none is saved.
pub const SCREEN_LOCK_DEFAULT: &str = "After 5 minutes";

/// Idle time before the session locks for the `screen_lock` choice;
/// `None` for Never. Unknown values keep the default, so a damaged file
/// never turns locking off.
pub fn screen_lock(choice: &str) -> Option<Duration> {
    let minutes = match choice {
        "Never" => return None,
        "After 1 minute" => 1,
        "After 15 minutes" => 15,
        _ => 5,
    };
    Some(Duration::from_secs(minutes * 60))
}

/// Refract › Accessibility choices for slow and bounce keys.
pub const KEY_DELAY_CHOICES: [&str; 5] = [
    "Off",
    "0.2 seconds",
    "0.5 seconds",
    "1 second",
    "1.5 seconds",
];
/// Refract › Accessibility choices for dwell click.
pub const DWELL_CHOICES: [&str; 5] = ["Off", "0.5 seconds", "1 second", "1.5 seconds", "2 seconds"];

/// The delay behind a [`KEY_DELAY_CHOICES`] or [`DWELL_CHOICES`] choice;
/// `None` for Off and anything else.
pub fn aid_delay(choice: &str) -> Option<Duration> {
    Some(Duration::from_millis(match choice {
        "0.2 seconds" => 200,
        "0.5 seconds" => 500,
        "1 second" => 1000,
        "1.5 seconds" => 1500,
        "2 seconds" => 2000,
        _ => return None,
    }))
}

/// Refract › Accessibility choices for the magnifier.
pub const MAGNIFIER_CHOICES: [&str; 3] = ["Off", "Full screen", "Lens"];
/// Refract › Accessibility choices for how much the magnifier enlarges.
pub const MAGNIFICATION_CHOICES: [&str; 6] = ["1.5×", "2×", "3×", "4×", "6×", "8×"];
/// Refract › Accessibility choices for the screen-wide colour filter.
pub const COLOR_FILTER_CHOICES: [&str; 7] = [
    "Off",
    "Greyscale",
    "Inverted",
    "Greyscale inverted",
    "Red-weak (protanopia)",
    "Green-weak (deuteranopia)",
    "Blue-weak (tritanopia)",
];

/// Refract › Accessibility choices for the screen reader's speed
/// (`reader_rate`). The first is the default.
pub const READER_RATE_CHOICES: [&str; 5] = ["Normal", "Slowest", "Slow", "Fast", "Fastest"];
/// Choices for the screen reader's voice (`reader_voice`).
pub const READER_VOICE_CHOICES: [&str; 3] = ["Default", "Female", "Male"];
/// Choices for what the screen reader says while you type
/// (`reader_echo`).
pub const READER_ECHO_CHOICES: [&str; 4] = ["Characters", "Words", "Characters and words", "Off"];

/// SSIP's speech rate (-100 to 100) for a [`READER_RATE_CHOICES`] choice
/// (0 for anything else).
pub fn reader_rate(choice: &str) -> i32 {
    match choice {
        "Slowest" => -60,
        "Slow" => -30,
        "Fast" => 40,
        "Fastest" => 80,
        _ => 0,
    }
}

/// The factor behind a [`MAGNIFICATION_CHOICES`] choice (2 for anything
/// else).
pub fn magnification(choice: &str) -> f64 {
    choice
        .strip_suffix('×')
        .filter(|_| MAGNIFICATION_CHOICES.contains(&choice))
        .and_then(|factor| factor.parse().ok())
        .unwrap_or(2.0)
}

/// How much larger text is (Refract › Accessibility › Text size).
pub fn text_scale(choice: &str) -> f32 {
    match choice {
        "Large" => 1.15,
        "Larger" => 1.30,
        _ => 1.0,
    }
}

/// The pointer's size in pixels at scale 1 (Refract › Accessibility ›
/// Pointer size).
pub fn pointer_size(choice: &str) -> u32 {
    match choice {
        "Large" => 32,
        "Extra large" => 48,
        _ => 24,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_lock_choices_map_to_delays() {
        let minutes = |choice| screen_lock(choice).map(|delay| delay.as_secs() / 60);
        assert_eq!(
            SCREEN_LOCK_CHOICES.map(minutes),
            [Some(1), Some(5), Some(15), None]
        );
        assert_eq!(minutes(SCREEN_LOCK_DEFAULT), Some(5));
        assert_eq!(minutes("garbage"), Some(5));
    }

    #[test]
    fn display_scale_helpers_cover_spec_quarter_steps_and_defaults() {
        assert_eq!(display_scale_120("Auto"), None);
        assert_eq!(display_scale_120("100%"), Some(120));
        assert_eq!(display_scale_120("125%"), Some(150));
        assert_eq!(display_scale_120("150%"), Some(180));
        assert_eq!(display_scale_120("175%"), Some(210));
        assert_eq!(display_scale_120("200%"), Some(240));
        assert_eq!(display_scale_120("300%"), Some(360));
        assert_eq!(format_scale_120(120), "100%");
        assert_eq!(format_scale_120(150), "125%");
        assert_eq!(format_scale_120(180), "150%");
        assert_eq!(format_scale_120(210), "175%");
        assert_eq!(format_scale_120(240), "200%");
        assert_eq!(default_scale_120_for_resolution(1920, 1080), 120);
        assert_eq!(default_scale_120_for_resolution(2560, 1440), 150);
        assert_eq!(default_scale_120_for_resolution(3840, 2160), 240);
    }
}
