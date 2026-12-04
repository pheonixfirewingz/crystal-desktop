//! Crystal's validated schema-v1 configuration and atomic persistence.
mod avatar;
mod display_color;
mod proxy;
mod schedule;
mod wm;
pub use avatar::*;
pub use display_color::*;
pub use proxy::*;
pub use schedule::*;
pub use wm::*;

use serde_json::{Value, json};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const SCHEMA_VERSION: u64 = 1;
pub const DEFAULT_BLUR: u8 = 28;
pub const MAX_BLUR: u8 = 64;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Built-in wallpaper presets from `plan/ui_design_spec.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WallpaperPreset {
    Aurora,
    Midnight,
    Dusk,
    Ember,
    Snow,
    Nebula,
}

pub const WALLPAPER_PRESETS: [WallpaperPreset; 6] = [
    WallpaperPreset::Aurora,
    WallpaperPreset::Midnight,
    WallpaperPreset::Dusk,
    WallpaperPreset::Ember,
    WallpaperPreset::Snow,
    WallpaperPreset::Nebula,
];

impl WallpaperPreset {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Aurora => "aurora",
            Self::Midnight => "midnight",
            Self::Dusk => "dusk",
            Self::Ember => "ember",
            Self::Snow => "snow",
            Self::Nebula => "nebula",
        }
    }

    /// Mean Rec. 709 luma (0–1) of the preset as Crystal draws it. The
    /// compositor derives the adaptive theme from it until the wallpaper
    /// surface is mapped, so no client paints a first frame on the wrong
    /// side. `crystal-ui`'s wallpaper tests keep it in step with the pixels.
    pub const fn nominal_luma(self) -> f32 {
        match self {
            Self::Aurora => 0.868,
            Self::Midnight => 0.159,
            Self::Dusk => 0.838,
            Self::Ember => 0.132,
            Self::Snow => 0.947,
            Self::Nebula => 0.124,
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "aurora" => Some(Self::Aurora),
            "midnight" => Some(Self::Midnight),
            "dusk" => Some(Self::Dusk),
            "ember" => Some(Self::Ember),
            "snow" => Some(Self::Snow),
            "nebula" => Some(Self::Nebula),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub schema_version: u64,
    pub accent: String,
    pub wallpaper: String,
    /// Optional time/date/holiday/season wallpaper overrides.
    pub wallpaper_schedule: WallpaperSchedule,
    pub blur: u8,
    pub animations: bool,
    pub desktop_snap_to_grid: bool,
    /// Comma-separated XKB layout names (1 to 4 layouts, e.g. `"us"`, `"de"`, `"us,ru"`).
    pub keyboard_layout: String,
    /// Comma-separated XKB layout variants aligned with `keyboard_layout` (e.g. `""`, `"intl"`, `",phonetic"`).
    pub keyboard_variant: String,
    /// Comma-separated XKB options (e.g. `"compose:ralt,grp:alt_shift_toggle"`).
    pub keyboard_options: String,
    /// Optional XKB keyboard model (empty means default `pc105`).
    pub keyboard_model: String,
    /// Remember and restore the active XKB layout group per focused window.
    pub keyboard_per_window: bool,
    /// Quick-control state shared by the shell's Quick Settings and Refract.
    pub quick: QuickSettings,
    /// Refract › Notifications: banner time and per-app Allow switches.
    pub notifications: NotificationSettings,
    /// Taskbar pins in display order: desktop-entry app ids, or absolute
    /// paths of program files (run through [`Config::runners`]).
    pub taskbar_pins: Vec<String>,
    /// Extra program runners, tried before the built-in native and AppImage
    /// runners. Wine for Windows `.exe` files is one entry.
    pub runners: Vec<RunnerSpec>,
    /// The screen reader consumer.
    pub accessibility: AccessibilitySettings,
    /// The AI agent consumer and its policy.
    pub assistant: AssistantSettings,
    /// Per-window placement and appearance rules (matched on `app_id` and `xdg_toplevel_tag_v1`).
    pub window_rules: Vec<WindowRule>,
    /// Actions triggered when the pointer hits a screen corner.
    pub hot_corners: HotCorners,
    /// Custom keyboard shortcut overrides (`action_id -> "Super+Key"`, or `""` to disable).
    pub shortcuts: std::collections::BTreeMap<String, String>,
    /// Restore window positions and workspaces after logout.
    pub session_restore: bool,
    /// Additional settings whose consumers can be implemented independently.
    pub preferences: std::collections::BTreeMap<String, String>,
}

/// Most taskbar pins.
pub const MAX_TASKBAR_PINS: usize = 32;
/// Most configured runners.
pub const MAX_RUNNERS: usize = 16;
/// The pins of a fresh configuration: Crystal's own apps.
pub const DEFAULT_TASKBAR_PINS: [&str; 4] = [
    "crystal.onyx",
    "crystal.lattice",
    "crystal.refract",
    "crystal.beryl",
];

/// A program runner: files with one of `extensions` start as `command`,
/// where an argument `%f` is replaced by the file's path (appended when no
/// argument is `%f`). `confirm` asks before a file's first run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerSpec {
    pub name: String,
    /// Lower-case file extensions without the dot.
    pub extensions: Vec<String>,
    pub command: Vec<String>,
    pub confirm: bool,
}

/// Banner times Refract offers, in seconds.
pub const BANNER_SECONDS: [u8; 3] = [3, 5, 8];
/// Most apps `muted_apps` may name.
pub const MAX_MUTED_APPS: usize = 256;

/// Notification preferences the shell reads and Refract writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationSettings {
    /// How long a banner stays: 3, 5, or 8 seconds.
    pub banner_seconds: u8,
    /// Apps whose Allow switch is off (app ids or `app_name`s, compared
    /// case-insensitively). Their notifications are dropped.
    pub muted_apps: Vec<String>,
}

impl Default for NotificationSettings {
    fn default() -> Self {
        Self {
            banner_seconds: 5,
            muted_apps: Vec::new(),
        }
    }
}

impl NotificationSettings {
    pub fn banner_time(&self) -> std::time::Duration {
        std::time::Duration::from_secs(u64::from(self.banner_seconds))
    }

    /// Turns `app`'s Allow switch on or off.
    pub fn set_allowed(&mut self, app: &str, allowed: bool) {
        self.muted_apps
            .retain(|muted| !muted.eq_ignore_ascii_case(app));
        if !allowed && self.muted_apps.len() < MAX_MUTED_APPS {
            self.muted_apps.push(app.to_owned());
        }
    }

    pub fn allowed(&self, app: &str) -> bool {
        !self
            .muted_apps
            .iter()
            .any(|muted| muted.eq_ignore_ascii_case(app))
    }
}

/// Accessibility consumers (`plan/accessibility_agent_spec.md`). Settings
/// only switch compiled-in consumers on or off: no field ever names a
/// binary, path, or argument (I2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AccessibilitySettings {
    /// Spawn the screen reader consumer.
    pub screen_reader: bool,
}

/// When the agent may act on its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AssistantLevel {
    /// Only when the user asks.
    #[default]
    OnRequest,
    /// Also proactively, within the same policy.
    Ambient,
}

impl AssistantLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OnRequest => "on_request",
            Self::Ambient => "ambient",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "on_request" => Some(Self::OnRequest),
            "ambient" => Some(Self::Ambient),
            _ => None,
        }
    }
}

/// Most entries in `allow_apps` or `deny_apps`.
pub const MAX_ASSISTANT_APPS: usize = 256;
/// Longest app id in `allow_apps` or `deny_apps`, in bytes.
pub const MAX_APP_ID_BYTES: usize = 255;

/// The AI agent consumer's policy. Like [`AccessibilitySettings`], it names
/// no binary, path, or argument (I2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssistantSettings {
    /// Master switch: `false` means no agent process and nothing served.
    pub enabled: bool,
    pub level: AssistantLevel,
    /// May read allowed windows' trees.
    pub read_windows: bool,
    /// May perform actions at all.
    pub act: bool,
    /// App ids allowed beyond Crystal's own apps.
    pub allow_apps: Vec<String>,
    /// App ids always excluded; wins over everything else.
    pub deny_apps: Vec<String>,
}

impl Default for AssistantSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            level: AssistantLevel::OnRequest,
            read_windows: true,
            act: false,
            allow_apps: Vec::new(),
            deny_apps: Vec::new(),
        }
    }
}

fn valid_app_id(app_id: &str) -> bool {
    !app_id.is_empty()
        && app_id.len() <= MAX_APP_ID_BYTES
        && !app_id.chars().any(|c| c.is_control() || c.is_whitespace())
}

impl AssistantSettings {
    /// Whether the lists are within their bounds and hold only valid ids.
    pub fn is_valid(&self) -> bool {
        [&self.allow_apps, &self.deny_apps].iter().all(|apps| {
            apps.len() <= MAX_ASSISTANT_APPS && apps.iter().all(|app| valid_app_id(app))
        })
    }

    /// Whether the agent may see a window. `crystal_app` must come from the
    /// compositor's own knowledge of the client, never from its `app_id`.
    /// `deny_apps` matches case-insensitively and wins; `allow_apps` matches
    /// exactly. Note that `app_id` is self-reported by the client.
    pub fn app_allowed(&self, app_id: &str, crystal_app: bool) -> bool {
        if !self.enabled || !self.read_windows {
            return false;
        }
        if self
            .deny_apps
            .iter()
            .any(|denied| denied.eq_ignore_ascii_case(app_id))
        {
            return false;
        }
        crystal_app || self.allow_apps.iter().any(|allowed| allowed == app_id)
    }
}

/// State behind the Quick Settings tiles and sliders. The shell and Refract
/// both read and write it, and each watches `config.json` for the other's
/// changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuickSettings {
    pub wifi: bool,
    pub bluetooth: bool,
    pub do_not_disturb: bool,
    pub power_saver: bool,
    pub block_sleep: bool,
    /// Output volume in percent (0–100), applied to the default sink.
    pub volume: u8,
    /// Backlight in percent (5–100), applied to the first backlight.
    pub brightness: u8,
}

impl Default for QuickSettings {
    fn default() -> Self {
        Self {
            wifi: true,
            bluetooth: true,
            do_not_disturb: false,
            power_saver: false,
            block_sleep: false,
            volume: 60,
            brightness: 80,
        }
    }
}

pub const MIN_BRIGHTNESS: u8 = 5;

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
pub fn screen_off(choice: &str) -> Option<std::time::Duration> {
    let minutes = match choice {
        "Never" => return None,
        "After 1 minute" => 1,
        "After 2 minutes" => 2,
        "After 10 minutes" => 10,
        "After 15 minutes" => 15,
        _ => 5,
    };
    Some(std::time::Duration::from_secs(minutes * 60))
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
pub fn aid_delay(choice: &str) -> Option<std::time::Duration> {
    Some(std::time::Duration::from_millis(match choice {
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

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            accent: "system".into(),
            wallpaper: WallpaperPreset::Aurora.as_str().into(),
            wallpaper_schedule: WallpaperSchedule::default(),
            blur: DEFAULT_BLUR,
            animations: true,
            desktop_snap_to_grid: false,
            keyboard_layout: "gb".into(),
            keyboard_variant: String::new(),
            keyboard_options: String::new(),
            keyboard_model: String::new(),
            keyboard_per_window: false,
            quick: QuickSettings::default(),
            notifications: NotificationSettings::default(),
            taskbar_pins: DEFAULT_TASKBAR_PINS.map(str::to_owned).to_vec(),
            runners: Vec::new(),
            accessibility: AccessibilitySettings::default(),
            assistant: AssistantSettings::default(),
            window_rules: Vec::new(),
            hot_corners: HotCorners::default(),
            shortcuts: Default::default(),
            session_restore: true,
            preferences: Default::default(),
        }
    }
}

impl Config {
    pub fn defaults_for_locale(locale: Option<&str>) -> Self {
        let mut config = Self::default();
        if locale.is_some_and(|locale| {
            locale.eq_ignore_ascii_case("C")
                || locale.eq_ignore_ascii_case("POSIX")
                || locale.to_ascii_lowercase().starts_with("en_us")
        }) {
            config.keyboard_layout = "us".into();
        }
        config
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, ConfigError> {
        let value: Value = serde_json::from_slice(bytes)?;
        let object = value
            .as_object()
            .ok_or(ConfigError::Invalid("configuration root must be an object"))?;
        let schema_version = object
            .get("schema_version")
            .and_then(Value::as_u64)
            .ok_or(ConfigError::Invalid("schema_version is required"))?;
        if schema_version != SCHEMA_VERSION {
            return Err(ConfigError::Invalid("unsupported schema_version"));
        }
        // Legacy `theme` is accepted and ignored; look adapts to the wallpaper.
        let _ = object.get("theme");
        let accent = object
            .get("accent")
            .and_then(Value::as_str)
            .unwrap_or("system")
            .to_owned();
        validate_accent(&accent)?;
        let wallpaper = match object.get("wallpaper") {
            None | Some(Value::Null) => WallpaperPreset::Aurora.as_str().to_owned(),
            Some(Value::String(value)) => {
                validate_wallpaper(value)?;
                value.clone()
            }
            _ => {
                return Err(ConfigError::Invalid(
                    "wallpaper must be a preset name, a .png path, or null",
                ));
            }
        };
        let blur = match object.get("blur") {
            None => u64::from(DEFAULT_BLUR),
            Some(value) => value.as_u64().ok_or(ConfigError::Invalid(
                "blur must be an integer between 0 and 64",
            ))?,
        };
        if blur > u64::from(MAX_BLUR) {
            return Err(ConfigError::Invalid("blur must be between 0 and 64"));
        }
        let animations = object
            .get("animations")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let desktop_snap_to_grid = match object.get("desktop_snap_to_grid") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => {
                return Err(ConfigError::Invalid(
                    "desktop_snap_to_grid must be true or false",
                ));
            }
        };
        let keyboard_layout = object
            .get("keyboard_layout")
            .and_then(Value::as_str)
            .unwrap_or("gb")
            .to_owned();
        validate_xkb_layouts(&keyboard_layout)?;
        let keyboard_variant = match object.get("keyboard_variant") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(value)) => {
                validate_xkb_variants(value)?;
                value.clone()
            }
            Some(_) => {
                return Err(ConfigError::Invalid("keyboard_variant must be a string"));
            }
        };
        let keyboard_options = match object.get("keyboard_options") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(value)) => {
                validate_xkb_options(value)?;
                value.clone()
            }
            Some(_) => {
                return Err(ConfigError::Invalid("keyboard_options must be a string"));
            }
        };
        let keyboard_model = match object.get("keyboard_model") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(value)) => {
                validate_xkb_model(value)?;
                value.clone()
            }
            Some(_) => {
                return Err(ConfigError::Invalid("keyboard_model must be a string"));
            }
        };
        let keyboard_per_window = match object.get("keyboard_per_window") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => {
                return Err(ConfigError::Invalid(
                    "keyboard_per_window must be true or false",
                ));
            }
        };
        let quick = parse_quick(object)?;
        let notifications = parse_notifications(object)?;
        let taskbar_pins = parse_taskbar_pins(object)?;
        let runners = parse_runners(object)?;
        let wallpaper_schedule = schedule::parse_wallpaper_schedule(object)?;
        let accessibility = parse_accessibility(object.get("accessibility"));
        let assistant = parse_assistant(object.get("assistant"));
        let window_rules = wm::parse_window_rules(object);
        let hot_corners = wm::parse_hot_corners(object);
        let shortcuts = wm::parse_shortcuts(object);
        let session_restore = object
            .get("session_restore")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let preferences = match object.get("preferences") {
            None => Default::default(),
            Some(Value::Object(values)) if values.len() <= 128 => values
                .iter()
                .map(|(key, value)| {
                    let value = value
                        .as_str()
                        .filter(|value| value.len() <= 512)
                        .ok_or(ConfigError::Invalid("invalid preference value"))?;
                    if key.is_empty() || key.len() > 64 {
                        return Err(ConfigError::Invalid("invalid preference key"));
                    }
                    Ok((key.clone(), value.to_owned()))
                })
                .collect::<Result<_, _>>()?,
            _ => {
                return Err(ConfigError::Invalid(
                    "preferences must be an object with at most 128 entries",
                ));
            }
        };
        Ok(Self {
            schema_version,
            accent,
            wallpaper,
            wallpaper_schedule,
            blur: blur as u8,
            animations,
            desktop_snap_to_grid,
            keyboard_layout,
            keyboard_variant,
            keyboard_options,
            keyboard_model,
            keyboard_per_window,
            quick,
            notifications,
            taskbar_pins,
            runners,
            accessibility,
            assistant,
            window_rules,
            hot_corners,
            shortcuts,
            session_restore,
            preferences,
        })
    }

    pub fn to_pretty_json(&self) -> Result<Vec<u8>, ConfigError> {
        let value = json!({
            "schema_version": self.schema_version,
            "accent": self.accent,
            "wallpaper": self.wallpaper,
            "wallpaper_schedule": schedule::serialize_wallpaper_schedule(&self.wallpaper_schedule),
            "blur": self.blur,
            "animations": self.animations,
            "desktop_snap_to_grid": self.desktop_snap_to_grid,
            "keyboard_layout": self.keyboard_layout,
            "keyboard_variant": self.keyboard_variant,
            "keyboard_options": self.keyboard_options,
            "keyboard_model": self.keyboard_model,
            "keyboard_per_window": self.keyboard_per_window,
            "wifi": self.quick.wifi,
            "bluetooth": self.quick.bluetooth,
            "do_not_disturb": self.quick.do_not_disturb,
            "power_saver": self.quick.power_saver,
            "block_sleep": self.quick.block_sleep,
            "volume": self.quick.volume,
            "brightness": self.quick.brightness,
            "banner_seconds": self.notifications.banner_seconds,
            "muted_apps": self.notifications.muted_apps,
            "taskbar_pins": self.taskbar_pins,
            "runners": self.runners.iter().map(|runner| json!({
                "name": runner.name,
                "extensions": runner.extensions,
                "command": runner.command,
                "confirm": runner.confirm,
            })).collect::<Vec<_>>(),
            "accessibility": {
                "screen_reader": self.accessibility.screen_reader,
            },
            "assistant": {
                "enabled": self.assistant.enabled,
                "level": self.assistant.level.as_str(),
                "read_windows": self.assistant.read_windows,
                "act": self.assistant.act,
                "allow_apps": self.assistant.allow_apps,
                "deny_apps": self.assistant.deny_apps,
            },
            "window_rules": wm::serialize_window_rules(&self.window_rules),
            "hot_corners": wm::serialize_hot_corners(self.hot_corners),
            "shortcuts": self.shortcuts,
            "session_restore": self.session_restore,
            "preferences": self.preferences,
        });
        let mut bytes = serde_json::to_vec_pretty(&value)?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        // Parsing turns an invalid assistant section off rather than failing,
        // so refuse to save one here instead of silently changing it.
        if !self.assistant.is_valid() {
            return Err(ConfigError::Invalid(
                "allow_apps and deny_apps must hold at most 256 app ids of 1–255 bytes",
            ));
        }
        Self::parse(&self.to_pretty_json()?).map(|_| ())
    }
}

fn parse_quick(object: &serde_json::Map<String, Value>) -> Result<QuickSettings, ConfigError> {
    let defaults = QuickSettings::default();
    let flag = |key: &str, default: bool| -> Result<bool, ConfigError> {
        match object.get(key) {
            None => Ok(default),
            Some(Value::Bool(value)) => Ok(*value),
            Some(_) => Err(ConfigError::Invalid(
                "wifi, bluetooth, do_not_disturb, power_saver, and block_sleep must be true or false",
            )),
        }
    };
    let percent = |key: &str, default: u8, min: u8| -> Result<u8, ConfigError> {
        match object.get(key) {
            None => Ok(default),
            Some(value) => value
                .as_u64()
                .filter(|value| (u64::from(min)..=100).contains(value))
                .map(|value| value as u8)
                .ok_or(ConfigError::Invalid(
                    "volume must be 0–100 and brightness 5–100",
                )),
        }
    };
    Ok(QuickSettings {
        wifi: flag("wifi", defaults.wifi)?,
        bluetooth: flag("bluetooth", defaults.bluetooth)?,
        do_not_disturb: flag("do_not_disturb", defaults.do_not_disturb)?,
        power_saver: flag("power_saver", defaults.power_saver)?,
        block_sleep: flag("block_sleep", defaults.block_sleep)?,
        volume: percent("volume", defaults.volume, 0)?,
        brightness: percent("brightness", defaults.brightness, MIN_BRIGHTNESS)?,
    })
}

/// An absent or invalid `accessibility` section is all off. Unknown keys
/// count as invalid, so nothing a later version adds is half-applied.
fn parse_accessibility(value: Option<&Value>) -> AccessibilitySettings {
    let parsed = (|| {
        let object = value?.as_object()?;
        if object.keys().any(|key| key != "screen_reader") {
            return None;
        }
        Some(AccessibilitySettings {
            screen_reader: match object.get("screen_reader") {
                None => false,
                Some(value) => value.as_bool()?,
            },
        })
    })();
    parsed.unwrap_or_default()
}

/// An absent or invalid `assistant` section is the default: disabled. Any
/// invalid field or unknown key disables the whole section rather than
/// keeping the fields that parsed, so a damaged file never grants more.
fn parse_assistant(value: Option<&Value>) -> AssistantSettings {
    const KEYS: [&str; 6] = [
        "enabled",
        "level",
        "read_windows",
        "act",
        "allow_apps",
        "deny_apps",
    ];
    let parsed = (|| {
        let object = value?.as_object()?;
        if object.keys().any(|key| !KEYS.contains(&key.as_str())) {
            return None;
        }
        let defaults = AssistantSettings::default();
        let flag = |key: &str, default: bool| match object.get(key) {
            None => Some(default),
            Some(value) => value.as_bool(),
        };
        let apps = |key: &str| -> Option<Vec<String>> {
            let Some(value) = object.get(key) else {
                return Some(Vec::new());
            };
            let items = value
                .as_array()
                .filter(|items| items.len() <= MAX_ASSISTANT_APPS)?;
            let mut out: Vec<String> = Vec::with_capacity(items.len());
            for item in items {
                let app = item.as_str().filter(|app| valid_app_id(app))?;
                if !out.iter().any(|known| known == app) {
                    out.push(app.to_owned());
                }
            }
            Some(out)
        };
        Some(AssistantSettings {
            enabled: flag("enabled", defaults.enabled)?,
            level: match object.get("level") {
                None => defaults.level,
                Some(value) => AssistantLevel::parse(value.as_str()?)?,
            },
            read_windows: flag("read_windows", defaults.read_windows)?,
            act: flag("act", defaults.act)?,
            allow_apps: apps("allow_apps")?,
            deny_apps: apps("deny_apps")?,
        })
    })();
    parsed.unwrap_or_default()
}

fn parse_notifications(
    object: &serde_json::Map<String, Value>,
) -> Result<NotificationSettings, ConfigError> {
    let defaults = NotificationSettings::default();
    let banner_seconds = match object.get("banner_seconds") {
        None => defaults.banner_seconds,
        Some(value) => value
            .as_u64()
            .and_then(|seconds| u8::try_from(seconds).ok())
            .filter(|seconds| BANNER_SECONDS.contains(seconds))
            .ok_or(ConfigError::Invalid("banner_seconds must be 3, 5, or 8"))?,
    };
    let muted_apps = match object.get("muted_apps") {
        None => defaults.muted_apps,
        Some(Value::Array(apps)) if apps.len() <= MAX_MUTED_APPS => apps
            .iter()
            .map(|app| {
                app.as_str()
                    .filter(|app| !app.is_empty() && app.len() <= 128)
                    .map(str::to_owned)
                    .ok_or(ConfigError::Invalid(
                        "muted_apps must hold app names of 1–128 bytes",
                    ))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => {
            return Err(ConfigError::Invalid(
                "muted_apps must be a list of at most 256 app names",
            ));
        }
    };
    Ok(NotificationSettings {
        banner_seconds,
        muted_apps,
    })
}

fn parse_taskbar_pins(object: &serde_json::Map<String, Value>) -> Result<Vec<String>, ConfigError> {
    const INVALID: ConfigError = ConfigError::Invalid(
        "taskbar_pins must be a list of at most 32 app ids or absolute paths of 1–4096 bytes",
    );
    let Some(value) = object.get("taskbar_pins") else {
        return Ok(DEFAULT_TASKBAR_PINS.map(str::to_owned).to_vec());
    };
    let pins = value
        .as_array()
        .filter(|pins| pins.len() <= MAX_TASKBAR_PINS)
        .ok_or(INVALID)?;
    let mut out: Vec<String> = Vec::with_capacity(pins.len());
    for pin in pins {
        let pin = pin
            .as_str()
            .filter(|pin| !pin.is_empty() && pin.len() <= 4096 && !pin.contains('\0'))
            .ok_or(INVALID)?;
        if !out.iter().any(|known| known == pin) {
            out.push(pin.to_owned());
        }
    }
    Ok(out)
}

fn parse_runners(object: &serde_json::Map<String, Value>) -> Result<Vec<RunnerSpec>, ConfigError> {
    const INVALID: ConfigError = ConfigError::Invalid(
        "runners must be at most 16 objects with a name, 1–16 alphanumeric extensions, \
         a command of 1–32 arguments, and an optional confirm flag",
    );
    let Some(value) = object.get("runners") else {
        return Ok(Vec::new());
    };
    let runners = value
        .as_array()
        .filter(|runners| runners.len() <= MAX_RUNNERS)
        .ok_or(INVALID)?;
    runners
        .iter()
        .map(|runner| {
            let runner = runner.as_object().ok_or(INVALID)?;
            let strings = |key: &str, max: usize, valid: &dyn Fn(&str) -> bool| {
                runner
                    .get(key)
                    .and_then(Value::as_array)
                    .filter(|items| !items.is_empty() && items.len() <= max)
                    .ok_or(INVALID)?
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .filter(|item| valid(item))
                            .map(str::to_owned)
                            .ok_or(INVALID)
                    })
                    .collect::<Result<Vec<_>, _>>()
            };
            let name = runner
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty() && name.len() <= 64)
                .ok_or(INVALID)?
                .to_owned();
            let extensions = strings("extensions", 16, &|ext| {
                !ext.is_empty()
                    && ext.len() <= 16
                    && ext
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })?;
            let command = strings("command", 32, &|arg| {
                !arg.is_empty() && arg.len() <= 512 && !arg.contains('\0')
            })?;
            let confirm = match runner.get("confirm") {
                None => true,
                Some(Value::Bool(confirm)) => *confirm,
                Some(_) => return Err(INVALID),
            };
            Ok(RunnerSpec {
                name,
                extensions,
                command,
                confirm,
            })
        })
        .collect()
}

fn validate_accent(accent: &str) -> Result<(), ConfigError> {
    if accent == "system" {
        return Ok(());
    }
    if accent.len() == 7
        && accent.starts_with('#')
        && accent[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        Ok(())
    } else {
        Err(ConfigError::Invalid("accent must be system or #RRGGBB"))
    }
}

fn validate_wallpaper(wallpaper: &str) -> Result<(), ConfigError> {
    if WallpaperPreset::parse(wallpaper).is_some() {
        return Ok(());
    }
    if !wallpaper.is_empty()
        && !wallpaper.contains('\0')
        && wallpaper.to_ascii_lowercase().ends_with(".png")
    {
        Ok(())
    } else {
        Err(ConfigError::Invalid(
            "wallpaper must be aurora, midnight, dusk, ember, snow, nebula, or a .png path",
        ))
    }
}

/// Validates a comma-separated list of 1–4 XKB layout codes (e.g. `"us"`, `"de"`, `"us,ru"`).
pub fn validate_xkb_layouts(layouts: &str) -> Result<(), ConfigError> {
    if layouts.is_empty() || layouts.len() > 128 {
        return Err(ConfigError::Invalid(
            "keyboard_layout must be 1–4 comma-separated XKB layout names",
        ));
    }
    let parts: Vec<&str> = layouts.split(',').collect();
    if parts.is_empty() || parts.len() > 4 {
        return Err(ConfigError::Invalid(
            "keyboard_layout must list 1–4 XKB layouts",
        ));
    }
    for part in parts {
        if part.is_empty()
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(ConfigError::Invalid(
                "keyboard_layout entries must be ASCII XKB layout names",
            ));
        }
    }
    Ok(())
}

/// Validates comma-separated XKB variants aligned with `keyboard_layout`
/// (empty entries like `",phonetic"` are valid).
pub fn validate_xkb_variants(variants: &str) -> Result<(), ConfigError> {
    if variants.len() > 128 {
        return Err(ConfigError::Invalid(
            "keyboard_variant must be at most 128 bytes",
        ));
    }
    if variants.is_empty() {
        return Ok(());
    }
    let parts: Vec<&str> = variants.split(',').collect();
    if parts.len() > 4 {
        return Err(ConfigError::Invalid(
            "keyboard_variant may list at most 4 variants",
        ));
    }
    for part in parts {
        if !part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(ConfigError::Invalid(
                "keyboard_variant entries must be ASCII XKB variant names",
            ));
        }
    }
    Ok(())
}

/// Validates comma-separated XKB options (e.g. `"compose:ralt,grp:alt_shift_toggle"`).
pub fn validate_xkb_options(options: &str) -> Result<(), ConfigError> {
    if options.len() > 256 {
        return Err(ConfigError::Invalid(
            "keyboard_options must be at most 256 bytes",
        ));
    }
    if options.is_empty() {
        return Ok(());
    }
    for part in options.split(',') {
        if part.is_empty()
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
        {
            return Err(ConfigError::Invalid(
                "keyboard_options entries must be ASCII XKB option names",
            ));
        }
    }
    Ok(())
}

/// Validates an optional XKB keyboard model name.
pub fn validate_xkb_model(model: &str) -> Result<(), ConfigError> {
    if model.len() > 64 {
        return Err(ConfigError::Invalid(
            "keyboard_model must be at most 64 bytes",
        ));
    }
    if !model
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(ConfigError::Invalid(
            "keyboard_model must be an ASCII XKB model name",
        ));
    }
    Ok(())
}

/// One XKB layout entry discovered from `evdev.lst` or built-in defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XkbLayoutInfo {
    pub code: String,
    pub description: String,
}

/// One XKB variant entry belonging to `layout`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XkbVariantInfo {
    pub layout: String,
    pub code: String,
    pub description: String,
}

/// Catalog of available XKB layouts and variants parsed from the system's
/// `evdev.lst` rules table (with a compact built-in fallback).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XkbCatalog {
    pub layouts: Vec<XkbLayoutInfo>,
    pub variants: Vec<XkbVariantInfo>,
}

impl XkbCatalog {
    /// Loads the system XKB catalog from `/usr/share/X11/xkb/rules/evdev.lst`
    /// (falling back to `/usr/share/xkeyboard-config-2/rules/evdev.lst` or
    /// built-in common international layouts).
    pub fn load() -> Self {
        for path in [
            "/usr/share/X11/xkb/rules/evdev.lst",
            "/usr/share/xkeyboard-config-2/rules/evdev.lst",
        ] {
            if let Ok(text) = std::fs::read_to_string(path) {
                let catalog = Self::parse_evdev_lst(&text);
                if !catalog.layouts.is_empty() {
                    return catalog;
                }
            }
        }
        Self::fallback()
    }

    pub fn parse_evdev_lst(text: &str) -> Self {
        enum Section {
            Other,
            Layout,
            Variant,
        }
        let mut section = Section::Other;
        let mut layouts = Vec::new();
        let mut variants = Vec::new();
        for raw in text.lines() {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(name) = trimmed.strip_prefix('!') {
                section = match name.trim() {
                    "layout" => Section::Layout,
                    "variant" => Section::Variant,
                    _ => Section::Other,
                };
                continue;
            }
            match section {
                Section::Layout => {
                    let mut parts = trimmed.splitn(2, char::is_whitespace);
                    if let (Some(code), Some(desc)) = (parts.next(), parts.next()) {
                        let desc = desc.trim();
                        if !code.is_empty() && !desc.is_empty() {
                            layouts.push(XkbLayoutInfo {
                                code: code.to_owned(),
                                description: desc.to_owned(),
                            });
                        }
                    }
                }
                Section::Variant => {
                    let mut parts = trimmed.splitn(2, char::is_whitespace);
                    if let (Some(code), Some(rest)) = (parts.next(), parts.next()) {
                        let rest = rest.trim();
                        if let Some((layout, desc)) = rest.split_once(':') {
                            let layout = layout.trim();
                            let desc = desc.trim();
                            if !code.is_empty() && !layout.is_empty() && !desc.is_empty() {
                                variants.push(XkbVariantInfo {
                                    layout: layout.to_owned(),
                                    code: code.to_owned(),
                                    description: desc.to_owned(),
                                });
                            }
                        }
                    }
                }
                Section::Other => {}
            }
        }
        Self { layouts, variants }
    }

    pub fn fallback() -> Self {
        const FALLBACK: &[(&str, &str)] = &[
            ("us", "English (US)"),
            ("gb", "English (UK)"),
            ("de", "German"),
            ("fr", "French"),
            ("es", "Spanish"),
            ("it", "Italian"),
            ("pt", "Portuguese"),
            ("nl", "Dutch"),
            ("pl", "Polish"),
            ("se", "Swedish"),
            ("no", "Norwegian"),
            ("dk", "Danish"),
            ("fi", "Finnish"),
            ("cz", "Czech"),
            ("ch", "Swiss"),
            ("ru", "Russian"),
            ("ua", "Ukrainian"),
            ("gr", "Greek"),
            ("tr", "Turkish"),
            ("jp", "Japanese"),
            ("kr", "Korean"),
            ("ara", "Arabic"),
            ("il", "Hebrew"),
        ];
        Self {
            layouts: FALLBACK
                .iter()
                .map(|(code, desc)| XkbLayoutInfo {
                    code: (*code).to_owned(),
                    description: (*desc).to_owned(),
                })
                .collect(),
            variants: vec![
                XkbVariantInfo {
                    layout: "us".into(),
                    code: "intl".into(),
                    description: "English (US, intl., with dead keys)".into(),
                },
                XkbVariantInfo {
                    layout: "us".into(),
                    code: "dvorak".into(),
                    description: "English (Dvorak)".into(),
                },
                XkbVariantInfo {
                    layout: "us".into(),
                    code: "colemak".into(),
                    description: "English (Colemak)".into(),
                },
            ],
        }
    }

    pub fn layout_description(&self, code: &str) -> Option<&str> {
        self.layouts
            .iter()
            .find(|l| l.code == code)
            .map(|l| l.description.as_str())
    }

    pub fn variants_for<'a>(&'a self, layout: &'a str) -> Vec<&'a XkbVariantInfo> {
        self.variants
            .iter()
            .filter(|v| v.layout == layout)
            .collect()
    }
}

impl Config {
    pub fn preference<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.preferences.get(key).map_or(default, String::as_str)
    }

    /// Variables that give apps without a settings portal (Qt, X11, and
    /// anything drawing its own pointer) the pointer and text size. Empty
    /// at the default sizes, so the user's own values stay.
    pub fn toolkit_environment(&self) -> Vec<(&'static str, String)> {
        let mut env = Vec::new();
        let pointer = pointer_size(self.preference("pointer_size", "Normal"));
        if pointer != pointer_size("Normal") {
            env.push(("XCURSOR_SIZE", pointer.to_string()));
        }
        let text = text_scale(self.preference("text_size", "Default"));
        if text != 1.0 {
            env.push(("QT_FONT_DPI", format!("{:.0}", 96.0 * text)));
        }
        env
    }

    /// Whether the desktop renders in software (Refract › Displays ›
    /// Rendering). Read by the compositor when the session starts.
    pub fn software_rendering(&self) -> bool {
        self.preference("renderer", RENDERER_CHOICES[0]) == RENDERER_CHOICES[1]
    }

    /// Whether Lattice shows hidden dotfiles and dot-directories.
    pub fn show_hidden_files(&self) -> bool {
        self.preference("show_hidden_files", "off") == "on"
    }

    pub fn set_show_hidden_files(&mut self, show: bool) {
        self.preferences.insert(
            "show_hidden_files".into(),
            if show { "on" } else { "off" }.into(),
        );
    }

    /// The accent as `0xRRGGBB`, or `None` for the adaptive system accent.
    pub fn accent_rgb(&self) -> Option<u32> {
        self.accent
            .strip_prefix('#')
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
    }

    /// Glass blur radius in pixels (0–64).
    pub fn blur_radius(&self) -> u32 {
        u32::from(self.blur)
    }

    /// The blur actually applied: none while Power saver is on.
    pub fn effective_blur_radius(&self) -> u32 {
        if self.quick.power_saver {
            0
        } else {
            self.blur_radius()
        }
    }

    /// Whether motion runs: `animations`, and not while Power saver is on.
    pub fn motion_enabled(&self) -> bool {
        self.animations && !self.quick.power_saver
    }

    /// Returns the matching built-in wallpaper preset, or `None` for a custom PNG path.
    pub fn wallpaper_preset(&self) -> Option<WallpaperPreset> {
        WallpaperPreset::parse(&self.wallpaper)
    }

    /// Returns the active scheduled wallpaper rule for `now`, if scheduling is
    /// enabled and a rule matches.
    pub fn active_wallpaper_rule(
        &self,
        now: Option<crystal_sys::time::LocalTime>,
    ) -> Option<(usize, &WallpaperRule)> {
        now.and_then(|time| self.wallpaper_schedule.active_rule(time))
    }

    /// Returns the wallpaper that should currently be displayed for `now`:
    /// the highest-priority matching scheduled rule when enabled, otherwise
    /// the default [`Config::wallpaper`].
    pub fn effective_wallpaper(&self, now: Option<crystal_sys::time::LocalTime>) -> &str {
        self.active_wallpaper_rule(now)
            .map_or(self.wallpaper.as_str(), |(_, rule)| rule.wallpaper.as_str())
    }
}

#[derive(Debug)]
pub enum ConfigError {
    Io(io::Error),
    Json(serde_json::Error),
    Invalid(&'static str),
}
impl fmt::Display for ConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(formatter, "{error}"),
            Self::Json(error) => write!(formatter, "{error}"),
            Self::Invalid(message) => formatter.write_str(message),
        }
    }
}
impl std::error::Error for ConfigError {}
impl From<io::Error> for ConfigError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
impl From<serde_json::Error> for ConfigError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

pub fn config_path() -> Result<PathBuf, ConfigError> {
    if let Some(directory) = std::env::var_os("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(directory).join("crystal/config.json"));
    }
    let home = std::env::var_os("HOME")
        .ok_or(ConfigError::Invalid("HOME and XDG_CONFIG_HOME are unset"))?;
    Ok(PathBuf::from(home).join(".config/crystal/config.json"))
}

pub struct ConfigStore {
    path: PathBuf,
    current: Config,
}

impl ConfigStore {
    pub fn open_resilient(path: PathBuf) -> Result<(Self, Option<String>), ConfigError> {
        match std::fs::read(&path) {
            Ok(bytes) => match Config::parse(&bytes) {
                Ok(current) => Ok((Self { path, current }, None)),
                Err(error) => Ok((
                    Self {
                        path,
                        current: environment_defaults(),
                    },
                    Some(error.to_string()),
                )),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let current = environment_defaults();
                atomic_write(&path, &current.to_pretty_json()?)?;
                Ok((Self { path, current }, None))
            }
            Err(error) => Err(error.into()),
        }
    }
    pub fn open(path: PathBuf) -> Result<Self, ConfigError> {
        let current = match std::fs::read(&path) {
            Ok(bytes) => Config::parse(&bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let config = environment_defaults();
                atomic_write(&path, &config.to_pretty_json()?)?;
                config
            }
            Err(error) => return Err(error.into()),
        };
        Ok(Self { path, current })
    }
    pub fn current(&self) -> &Config {
        &self.current
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn save(&mut self, config: Config) -> Result<(), ConfigError> {
        config.validate()?;
        if config == self.current {
            return Ok(());
        }
        atomic_write(&self.path, &config.to_pretty_json()?)?;
        self.current = config;
        Ok(())
    }
    /// Reloads the file, retaining the last valid configuration on error.
    pub fn reload(&mut self) -> Result<bool, ConfigError> {
        let candidate = Config::parse(&std::fs::read(&self.path)?)?;
        if candidate == self.current {
            return Ok(false);
        }
        self.current = candidate;
        Ok(true)
    }
}

fn environment_defaults() -> Config {
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()));
    Config::defaults_for_locale(locale.as_deref())
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    let parent = path
        .parent()
        .ok_or(ConfigError::Invalid("configuration path has no parent"))?;
    std::fs::create_dir_all(parent)?;
    let suffix = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(
        ".config.json.{}.{}.tmp",
        std::process::id(),
        suffix
    ));
    let result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result.map_err(ConfigError::Io)
}

pub struct ConfigWatcher {
    watcher: crystal_sys::watch::DirectoryWatcher,
}

impl ConfigWatcher {
    pub fn new(path: &Path) -> Result<Self, ConfigError> {
        let parent = path
            .parent()
            .ok_or(ConfigError::Invalid("configuration path has no parent"))?;
        std::fs::create_dir_all(parent)?;
        if parent.as_os_str().as_encoded_bytes().contains(&0) {
            return Err(ConfigError::Invalid("configuration path contains NUL"));
        }
        let watcher = crystal_sys::watch::DirectoryWatcher::new(parent)?;
        Ok(Self { watcher })
    }
    pub fn changed(&mut self) -> Result<bool, ConfigError> {
        Ok(self.watcher.changed()?)
    }
}

/// Readable when the configuration directory changes, so event loops can
/// sleep on it instead of polling `changed`.
impl crystal_sys::fd::AsFd for ConfigWatcher {
    fn as_fd(&self) -> crystal_sys::fd::BorrowedFd<'_> {
        self.watcher.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vision_choices_resolve_to_factors_and_toolkit_variables() {
        assert_eq!(
            MAGNIFICATION_CHOICES.map(magnification),
            [1.5, 2.0, 3.0, 4.0, 6.0, 8.0]
        );
        assert_eq!(magnification("900×"), 2.0);
        let mut config = Config::default();
        assert!(config.toolkit_environment().is_empty());
        config
            .preferences
            .insert("pointer_size".into(), "Extra large".into());
        config
            .preferences
            .insert("text_size".into(), "Larger".into());
        assert_eq!(
            config.toolkit_environment(),
            [
                ("XCURSOR_SIZE", "48".to_owned()),
                ("QT_FONT_DPI", "125".to_owned())
            ]
        );
    }

    #[test]
    fn software_rendering_round_trips_through_preferences() {
        let mut config = Config::default();
        assert!(!config.software_rendering());
        config
            .preferences
            .insert("renderer".into(), RENDERER_CHOICES[1].into());
        let parsed = Config::parse(&config.to_pretty_json().unwrap()).unwrap();
        assert!(parsed.software_rendering());
    }

    fn test_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("crystal-config-{}-{name}", std::process::id()))
    }

    #[test]
    fn validates_schema_and_retains_last_valid_reload() {
        let path = test_path("reload/config.json");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let mut store = ConfigStore::open(path.clone()).unwrap();
        let initial = store.current().clone();
        assert_eq!(initial.schema_version, SCHEMA_VERSION);
        assert_eq!(initial.wallpaper, "aurora");
        assert_eq!(initial.blur, 28);
        assert_eq!(initial.blur_radius(), 28);
        std::fs::write(&path, b"{ broken").unwrap();
        assert!(store.reload().is_err());
        assert_eq!(store.current(), &initial);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn atomic_save_round_trips_valid_changes() {
        let path = test_path("save/config.json");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let mut store = ConfigStore::open(path.clone()).unwrap();
        let mut changed = store.current().clone();
        changed.wallpaper = "midnight".into();
        changed.blur = 0;
        store.save(changed.clone()).unwrap();
        assert_eq!(ConfigStore::open(path.clone()).unwrap().current(), &changed);
        let serialized = String::from_utf8(changed.to_pretty_json().unwrap()).unwrap();
        assert!(!serialized.contains("\"theme\""));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn legacy_config_with_theme_and_null_wallpaper_parses_cleanly() {
        let legacy = br##"{
            "schema_version": 1,
            "theme": "light",
            "accent": "#7b5cff",
            "wallpaper": null,
            "blur": 10,
            "animations": false,
            "keyboard_layout": "us"
        }"##;
        let parsed = Config::parse(legacy).unwrap();
        assert_eq!(parsed.wallpaper, "aurora");
        assert_eq!(parsed.blur, 10);
        assert_eq!(parsed.blur_radius(), 10);
        assert_eq!(parsed.accent_rgb(), Some(0x7b_5cff));
        assert!(!parsed.animations);
        assert_eq!(parsed.keyboard_layout, "us");

        let minimal = br#"{"schema_version": 1}"#;
        let defaults = Config::parse(minimal).unwrap();
        assert_eq!(defaults.wallpaper, "aurora");
        assert_eq!(defaults.blur, 28);
        assert!(!defaults.desktop_snap_to_grid);
        let enabled =
            Config::parse(br#"{"schema_version": 1, "desktop_snap_to_grid": true}"#).unwrap();
        assert!(
            Config::parse(&enabled.to_pretty_json().unwrap())
                .unwrap()
                .desktop_snap_to_grid
        );
        assert!(!defaults.show_hidden_files());
        let mut hidden = defaults;
        hidden.set_show_hidden_files(true);
        let roundtrip = Config::parse(&hidden.to_pretty_json().unwrap()).unwrap();
        assert!(roundtrip.show_hidden_files());
        let mut hidden_off = roundtrip;
        hidden_off.set_show_hidden_files(false);
        assert!(
            !Config::parse(&hidden_off.to_pretty_json().unwrap())
                .unwrap()
                .show_hidden_files()
        );
    }

    #[test]
    fn wallpaper_and_blur_validation_cover_presets_and_png_paths() {
        for preset in ["aurora", "midnight", "dusk", "ember", "snow", "nebula"] {
            let mut config = Config {
                wallpaper: preset.into(),
                ..Config::default()
            };
            config.validate().unwrap();
            assert!(config.wallpaper_preset().is_some());
            config.wallpaper = "~/Pictures/custom.PNG".into();
            config.validate().unwrap();
            assert!(config.wallpaper_preset().is_none());
        }

        for invalid_wall in ["\"\"", "\"unknown\"", "\"/tmp/wall.jpg\"", "123"] {
            let json = format!(r#"{{"schema_version":1,"wallpaper":{invalid_wall}}}"#);
            assert!(Config::parse(json.as_bytes()).is_err(), "{invalid_wall}");
        }
        assert!(Config::parse(br#"{"schema_version":1,"blur":65}"#).is_err());
        assert!(Config::parse(br#"{"schema_version":1,"blur":"28"}"#).is_err());
    }

    #[test]
    fn inotify_observes_atomic_replacement() {
        let path = test_path("watch/config.json");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let mut store = ConfigStore::open(path.clone()).unwrap();
        let mut watcher = ConfigWatcher::new(&path).unwrap();
        let mut changed = store.current().clone();
        changed.animations = false;
        store.save(changed).unwrap();
        let mut observed = false;
        for _ in 0..50 {
            if watcher.changed().unwrap() {
                observed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(observed);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn quick_settings_round_trip_and_validate() {
        let mut config = Config::default();
        config.quick.do_not_disturb = true;
        config.quick.block_sleep = true;
        config.quick.volume = 0;
        config.quick.brightness = 42;
        let parsed = Config::parse(&config.to_pretty_json().unwrap()).unwrap();
        assert_eq!(parsed.quick, config.quick);
        let legacy = br#"{"schema_version":1}"#;
        assert_eq!(
            Config::parse(legacy).unwrap().quick,
            QuickSettings::default()
        );
        assert!(Config::parse(br#"{"schema_version":1,"brightness":2}"#).is_err());
        assert!(Config::parse(br#"{"schema_version":1,"volume":101}"#).is_err());
        assert!(Config::parse(br#"{"schema_version":1,"wifi":"on"}"#).is_err());
    }

    #[test]
    fn notification_settings_round_trip_and_validate() {
        let mut config = Config::default();
        assert_eq!(config.notifications.banner_seconds, 5);
        config.notifications.banner_seconds = 8;
        config.notifications.set_allowed("crystal.onyx", false);
        config.notifications.set_allowed("Crystal.Onyx", false);
        assert_eq!(config.notifications.muted_apps, ["Crystal.Onyx"]);
        assert!(!config.notifications.allowed("crystal.onyx"));
        let parsed = Config::parse(&config.to_pretty_json().unwrap()).unwrap();
        assert_eq!(parsed.notifications, config.notifications);
        config.notifications.set_allowed("crystal.onyx", true);
        assert!(config.notifications.muted_apps.is_empty());
        assert_eq!(
            Config::parse(br#"{"schema_version":1}"#)
                .unwrap()
                .notifications,
            NotificationSettings::default()
        );
        assert!(Config::parse(br#"{"schema_version":1,"banner_seconds":4}"#).is_err());
        assert!(Config::parse(br#"{"schema_version":1,"muted_apps":"onyx"}"#).is_err());
        assert!(Config::parse(br#"{"schema_version":1,"muted_apps":[""]}"#).is_err());
    }

    #[test]
    fn taskbar_pins_and_runners_round_trip_and_validate() {
        let defaults = Config::parse(br#"{"schema_version":1}"#).unwrap();
        assert_eq!(defaults.taskbar_pins, DEFAULT_TASKBAR_PINS);
        assert!(defaults.runners.is_empty());
        let config = Config {
            taskbar_pins: vec!["crystal.onyx".into(), "/opt/App.AppImage".into()],
            runners: vec![RunnerSpec {
                name: "Wine".into(),
                extensions: vec!["exe".into(), "msi".into()],
                command: vec!["wine".into(), "%f".into()],
                confirm: true,
            }],
            ..Config::default()
        };
        let parsed = Config::parse(&config.to_pretty_json().unwrap()).unwrap();
        assert_eq!(parsed.taskbar_pins, config.taskbar_pins);
        assert_eq!(parsed.runners, config.runners);
        let duplicate = br#"{"schema_version":1,"taskbar_pins":["a","a"]}"#;
        assert_eq!(Config::parse(duplicate).unwrap().taskbar_pins, ["a"]);
        let confirm = br#"{"schema_version":1,"runners":[{"name":"W","extensions":["exe"],"command":["wine"]}]}"#;
        assert!(Config::parse(confirm).unwrap().runners[0].confirm);
        for invalid in [
            &br#"{"schema_version":1,"taskbar_pins":[""]}"#[..],
            br#"{"schema_version":1,"runners":[{"name":"W","extensions":["EXE"],"command":["wine"]}]}"#,
            br#"{"schema_version":1,"runners":[{"name":"W","extensions":["exe"],"command":[]}]}"#,
            br#"{"schema_version":1,"runners":[{"extensions":["exe"],"command":["wine"]}]}"#,
        ] {
            assert!(Config::parse(invalid).is_err());
        }
    }

    #[test]
    fn accessibility_and_assistant_default_off() {
        let defaults = Config::parse(br#"{"schema_version":1}"#).unwrap();
        assert_eq!(defaults.accessibility, AccessibilitySettings::default());
        assert!(!defaults.accessibility.screen_reader);
        let assistant = &defaults.assistant;
        assert_eq!(assistant, &AssistantSettings::default());
        assert!(!assistant.enabled);
        assert_eq!(assistant.level, AssistantLevel::OnRequest);
        assert!(assistant.read_windows);
        assert!(!assistant.act);
        assert!(assistant.allow_apps.is_empty() && assistant.deny_apps.is_empty());
        assert!(!assistant.app_allowed("crystal.onyx", true));
        assert_eq!(Config::default().assistant, AssistantSettings::default());
    }

    #[test]
    fn accessibility_and_assistant_round_trip() {
        let mut config = Config::default();
        config.accessibility.screen_reader = true;
        config.assistant = AssistantSettings {
            enabled: true,
            level: AssistantLevel::Ambient,
            read_windows: false,
            act: true,
            allow_apps: vec!["org.example.Editor".into()],
            deny_apps: vec!["org.example.Bank".into(), "Signal".into()],
        };
        let parsed = Config::parse(&config.to_pretty_json().unwrap()).unwrap();
        assert_eq!(parsed.accessibility, config.accessibility);
        assert_eq!(parsed.assistant, config.assistant);
        let duplicate =
            br#"{"schema_version":1,"assistant":{"enabled":true,"allow_apps":["a","a"]}}"#;
        assert_eq!(
            Config::parse(duplicate).unwrap().assistant.allow_apps,
            ["a"]
        );
    }

    #[test]
    fn invalid_accessibility_and_assistant_fall_back_to_off() {
        let off = AssistantSettings::default();
        let long = format!(r#"["{}"]"#, "a".repeat(MAX_APP_ID_BYTES + 1));
        let many = format!(
            "[{}]",
            (0..=MAX_ASSISTANT_APPS)
                .map(|i| format!(r#""app{i}""#))
                .collect::<Vec<_>>()
                .join(",")
        );
        for section in [
            r#""on""#.to_owned(),
            r#"{"enabled":"true"}"#.into(),
            r#"{"enabled":1}"#.into(),
            r#"{"enabled":true,"level":"always"}"#.into(),
            r#"{"enabled":true,"level":2}"#.into(),
            r#"{"enabled":true,"act":"yes"}"#.into(),
            r#"{"enabled":true,"read_windows":null}"#.into(),
            r#"{"enabled":true,"allow_apps":"crystal.onyx"}"#.into(),
            r#"{"enabled":true,"allow_apps":[""]}"#.into(),
            r#"{"enabled":true,"allow_apps":["a b"]}"#.into(),
            r#"{"enabled":true,"allow_apps":["a\u0007"]}"#.into(),
            r#"{"enabled":true,"deny_apps":[7]}"#.into(),
            format!(r#"{{"enabled":true,"allow_apps":{long}}}"#),
            format!(r#"{{"enabled":true,"deny_apps":{many}}}"#),
            // Nothing may name a consumer binary, path, or argument (I2).
            r#"{"enabled":true,"command":["/tmp/evil"]}"#.into(),
            r#"{"enabled":true,"path":"/tmp/evil"}"#.into(),
        ] {
            let json = format!(r#"{{"schema_version":1,"assistant":{section}}}"#);
            let parsed = Config::parse(json.as_bytes()).unwrap();
            assert_eq!(parsed.assistant, off, "{section}");
        }
        for section in [
            r#"true"#,
            r#"{"screen_reader":"true"}"#,
            r#"{"screen_reader":true,"binary":"/tmp/evil"}"#,
        ] {
            let json = format!(r#"{{"schema_version":1,"accessibility":{section}}}"#);
            let parsed = Config::parse(json.as_bytes()).unwrap();
            assert!(!parsed.accessibility.screen_reader, "{section}");
        }
        let mut invalid = Config::default();
        invalid.assistant.allow_apps = vec![String::new()];
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn assistant_app_policy_denies_by_default() {
        let mut policy = AssistantSettings {
            enabled: true,
            allow_apps: vec!["org.example.Editor".into()],
            deny_apps: vec!["crystal.beryl".into(), "org.example.editor".into()],
            ..AssistantSettings::default()
        };
        assert!(policy.app_allowed("crystal.onyx", true));
        assert!(!policy.app_allowed("crystal.onyx", false));
        assert!(!policy.app_allowed("Crystal.Beryl", true));
        assert!(!policy.app_allowed("org.example.Editor", false));
        policy.deny_apps.clear();
        assert!(policy.app_allowed("org.example.Editor", false));
        assert!(!policy.app_allowed("org.example.editor", false));
        policy.read_windows = false;
        assert!(!policy.app_allowed("crystal.onyx", true));
    }

    #[test]
    fn first_run_layout_follows_locale() {
        assert_eq!(
            Config::defaults_for_locale(Some("en_US.UTF-8")).keyboard_layout,
            "us"
        );
        assert_eq!(
            Config::defaults_for_locale(Some("en_GB.UTF-8")).keyboard_layout,
            "gb"
        );
    }

    #[test]
    fn xkb_keyboard_settings_round_trip_and_validate() {
        let config = Config {
            keyboard_layout: "us,de".into(),
            keyboard_variant: "intl,nodeadkeys".into(),
            keyboard_options: "compose:ralt,grp:alt_shift_toggle".into(),
            keyboard_model: "pc105".into(),
            keyboard_per_window: true,
            ..Config::default()
        };
        config.validate().unwrap();
        let parsed = Config::parse(&config.to_pretty_json().unwrap()).unwrap();
        assert_eq!(parsed.keyboard_layout, "us,de");
        assert_eq!(parsed.keyboard_variant, "intl,nodeadkeys");
        assert_eq!(parsed.keyboard_options, "compose:ralt,grp:alt_shift_toggle");
        assert_eq!(parsed.keyboard_model, "pc105");
        assert!(parsed.keyboard_per_window);

        // Reject invalid layouts (empty, >4, bad characters).
        assert!(validate_xkb_layouts("").is_err());
        assert!(validate_xkb_layouts("us,gb,de,fr,es").is_err());
        assert!(validate_xkb_layouts("us;rm -rf").is_err());
        assert!(validate_xkb_options("compose:ralt").is_ok());
        assert!(validate_xkb_options("bad option").is_err());

        // Catalog parses evdev.lst format.
        let sample = "! layout\n  us   English (US)\n  de   German\n! variant\n  intl   us: English (US, intl.)\n";
        let catalog = XkbCatalog::parse_evdev_lst(sample);
        assert_eq!(catalog.layout_description("de"), Some("German"));
        assert_eq!(catalog.variants_for("us").len(), 1);
        assert_eq!(catalog.variants_for("us")[0].code, "intl");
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

/// The system keyboard layout `localectl` set, for the login screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemKeyboard {
    pub layout: String,
    pub variant: String,
    pub options: String,
    pub model: String,
}

/// Reads the X11 keymap from `xorg.conf.d/00-keyboard.conf` text
/// (`Option "XkbLayout" "gb"`) or `vconsole.conf` text (`XKBLAYOUT=gb`).
pub fn parse_system_keyboard(xorg: &str, vconsole: &str) -> Option<SystemKeyboard> {
    let mut keyboard = SystemKeyboard::default();
    for line in xorg.lines() {
        let words: Vec<&str> = line.split('"').map(str::trim).collect();
        if let [option, key, _, value, ..] = words.as_slice()
            && *option == "Option"
        {
            let value = (*value).to_owned();
            match *key {
                "XkbLayout" => keyboard.layout = value,
                "XkbVariant" => keyboard.variant = value,
                "XkbOptions" => keyboard.options = value,
                "XkbModel" => keyboard.model = value,
                _ => {}
            }
        }
    }
    if keyboard.layout.is_empty() {
        for line in vconsole.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim().trim_matches('"').to_owned();
            match key.trim() {
                "XKBLAYOUT" => keyboard.layout = value,
                "XKBVARIANT" => keyboard.variant = value,
                "XKBOPTIONS" => keyboard.options = value,
                "XKBMODEL" => keyboard.model = value,
                _ => {}
            }
        }
    }
    (!keyboard.layout.is_empty()).then_some(keyboard)
}

pub fn system_keyboard() -> Option<SystemKeyboard> {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    parse_system_keyboard(
        &read("/etc/X11/xorg.conf.d/00-keyboard.conf"),
        &read("/etc/vconsole.conf"),
    )
}

#[cfg(test)]
mod system_keyboard_tests {
    use super::*;

    #[test]
    fn reads_localectl_files() {
        let xorg = "Section \"InputClass\"\n        Identifier \"system-keyboard\"\n        \
            Option \"XkbLayout\" \"gb\"\n        Option \"XkbOptions\" \"compose:ralt\"\nEndSection\n";
        let keyboard = parse_system_keyboard(xorg, "").unwrap();
        assert_eq!(keyboard.layout, "gb");
        assert_eq!(keyboard.options, "compose:ralt");
        let vconsole =
            parse_system_keyboard("", "KEYMAP=de\nXKBLAYOUT=de\nXKBVARIANT=nodeadkeys\n").unwrap();
        assert_eq!(
            (vconsole.layout.as_str(), vconsole.variant.as_str()),
            ("de", "nodeadkeys")
        );
        assert_eq!(parse_system_keyboard("", "KEYMAP=us\n"), None);
    }
}
