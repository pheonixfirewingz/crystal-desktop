//! Crystal's validated schema-v1 configuration and atomic persistence.
//!
//! [`Config`] is the parsed `config.json`; [`ConfigStore`] loads and saves
//! it atomically and [`ConfigWatcher`] reports changes through inotify.
//! The other modules turn individual preferences into the values their
//! consumers need.

mod avatar;
pub mod calendar;
mod choices;
pub mod desktop_entry;
mod display_color;
mod error;
mod proxy;
mod schedule;
mod store;
mod wm;
mod xkb;

pub use avatar::{
    avatar_candidates, avatar_path, current_user_avatar_path, parse_accounts_service_icon,
};
pub use choices::{
    COLOR_FILTER_CHOICES, DEFAULT_DOUBLE_CLICK, DEFAULT_REPEAT_DELAY, DEFAULT_REPEAT_RATE,
    DISPLAY_SCALE_CHOICES, DWELL_CHOICES, KEY_DELAY_CHOICES, MAGNIFICATION_CHOICES,
    MAGNIFIER_CHOICES, READER_ECHO_CHOICES, READER_RATE_CHOICES, READER_VOICE_CHOICES,
    RENDERER_CHOICES, SCREEN_LOCK_CHOICES, SCREEN_LOCK_DEFAULT, TEXT_SIZE_CHOICES, aid_delay,
    default_scale_120_for_resolution, display_scale_120, double_click, double_click_ms,
    format_scale_120, magnification, pointer_size, pointer_speed, reader_rate, repeat_delay_ms,
    repeat_rate_hz, screen_lock, screen_off, text_scale,
};
pub use display_color::{
    DEFAULT_NIGHT_LIGHT_WARMTH, DisplayColor, HDR_SDR_WHITE_CHOICES, NIGHT_LIGHT_COOLEST_KELVIN,
    NIGHT_LIGHT_FROM_CHOICES, NIGHT_LIGHT_SCHEDULES, NIGHT_LIGHT_TO_CHOICES,
    NIGHT_LIGHT_WARMEST_KELVIN, NightLight, NightSchedule, NightState, SunTimes, format_clock,
    icc_profile_directories, installed_icc_profiles, nearest_zone, parse_clock, parse_location,
    sun_times, timezone_location, timezone_name, utc_offset_minutes, zone_coordinates, zone_table,
};
pub use error::ConfigError;
pub use proxy::{DEFAULT_PROXY_IGNORE, PROXY_VARIABLES, ProxyMode};
pub use schedule::{
    HOLIDAY_SPANS, HOLIDAYS, Holiday, HolidaySpan, MAX_WALLPAPER_RULES, ParseWindowError, SEASONS,
    Season, WallpaperRule, WallpaperSchedule, WallpaperWindow, discover_wallpapers_in_dir,
    easter_sunday, thanksgiving_day,
};
pub use store::{ConfigStore, ConfigWatcher, atomic_write, config_path};
pub use wm::{
    HOT_CORNER_ACTIONS, HotCornerAction, HotCorners, KeyCombo, MAX_RULE_MATCH_BYTES,
    MAX_WINDOW_RULES, MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_SUPER, SHORTCUT_ACTIONS, ShortcutAction,
    WindowRule, effective_shortcut, evdev_key_name, parse_evdev_key, shortcut_action_for,
    shortcut_conflicts,
};
pub use xkb::{
    SystemKeyboard, XkbCatalog, XkbLayoutInfo, XkbVariantInfo, parse_system_keyboard,
    system_keyboard, validate_xkb_layouts, validate_xkb_model, validate_xkb_options,
    validate_xkb_variants,
};

use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Whether `CRYSTAL_DETERMINISTIC` is set: acceptance runs, where nothing
/// shown may depend on the host (its hardware, clock, user, or files).
pub fn deterministic() -> bool {
    std::env::var_os("CRYSTAL_DETERMINISTIC").is_some()
}

/// Supported `config.json` schema version.
pub const SCHEMA_VERSION: u64 = 1;
/// Default glass blur radius in pixels.
pub const DEFAULT_BLUR: u8 = 28;
/// Maximum glass blur radius in pixels.
pub const MAX_BLUR: u8 = 64;

/// Built-in wallpaper presets from `plan/ui_design_spec.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WallpaperPreset {
    /// Bright cool sky gradient (default).
    Aurora,
    /// Deep navy night gradient.
    Midnight,
    /// Warm bright twilight gradient.
    Dusk,
    /// Dark amber ember gradient.
    Ember,
    /// Bright pale snow gradient.
    Snow,
    /// Deep violet nebula gradient.
    Nebula,
}

/// All built-in wallpaper presets in display order.
pub const WALLPAPER_PRESETS: [WallpaperPreset; 6] = [
    WallpaperPreset::Aurora,
    WallpaperPreset::Midnight,
    WallpaperPreset::Dusk,
    WallpaperPreset::Ember,
    WallpaperPreset::Snow,
    WallpaperPreset::Nebula,
];

impl WallpaperPreset {
    /// Serialization key used in `config.json`.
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

    /// Parses a preset name from `config.json`.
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

/// Validated schema-v1 desktop configuration (`config.json`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Schema version (must equal [`SCHEMA_VERSION`]).
    pub schema_version: u64,
    /// `"system"` for the adaptive accent, or `"#RRGGBB"`.
    pub accent: String,
    /// Built-in [`WallpaperPreset`] name or path to a PNG, JPEG, or BMP
    /// wallpaper (see [`WALLPAPER_EXTENSIONS`]).
    pub wallpaper: String,
    /// Optional time/date/holiday/season wallpaper overrides.
    pub wallpaper_schedule: WallpaperSchedule,
    /// Glass blur radius in pixels (`0..=MAX_BLUR`).
    pub blur: u8,
    /// Whether desktop and app animations are enabled.
    pub animations: bool,
    /// Whether desktop windows deform elastically while moving.
    pub jelly_windows: bool,
    /// Whether desktop icons snap to a grid.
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
    pub shortcuts: BTreeMap<String, String>,
    /// Restore window positions and workspaces after logout.
    pub session_restore: bool,
    /// Additional settings whose consumers can be implemented independently.
    pub preferences: BTreeMap<String, String>,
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
    /// Display name shown in Refract and confirmation prompts.
    pub name: String,
    /// Lower-case file extensions without the dot.
    pub extensions: Vec<String>,
    /// Command and arguments; `%f` is substituted with the file path.
    pub command: Vec<String>,
    /// Whether to ask the user before a file's first run.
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
    /// Banner display duration derived from [`Self::banner_seconds`].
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

    /// Whether notifications from `app` are allowed (not in [`Self::muted_apps`]).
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
    /// Serialization key used in `config.json`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OnRequest => "on_request",
            Self::Ambient => "ambient",
        }
    }

    /// Parses an assistant level from `config.json`.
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

/// Minimum backlight percentage allowed in [`QuickSettings::brightness`].
pub const MIN_BRIGHTNESS: u8 = 5;

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            accent: "system".into(),
            wallpaper: WallpaperPreset::Aurora.as_str().into(),
            wallpaper_schedule: WallpaperSchedule::default(),
            blur: DEFAULT_BLUR,
            animations: true,
            jelly_windows: false,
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
    /// Returns the default configuration with a keyboard layout chosen from a
    /// POSIX locale string (`C`, `POSIX`, and `en_US*` use `"us"`; others use `"gb"`).
    pub fn defaults_for_locale(locale: Option<&str>) -> Self {
        let mut config = Self::default();
        if locale.is_some_and(|locale| {
            locale.eq_ignore_ascii_case("C")
                || locale.eq_ignore_ascii_case("POSIX")
                || (locale.len() >= 5 && locale.as_bytes()[..5].eq_ignore_ascii_case(b"en_us"))
        }) {
            config.keyboard_layout = "us".into();
        }
        config
    }

    /// Parses and validates a schema-v1 `config.json` document.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Json`] when `bytes` is not valid JSON, and
    /// [`ConfigError::Invalid`] when any field breaks the schema.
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
        let wallpaper = optional_string(
            object,
            "wallpaper",
            WallpaperPreset::Aurora.as_str(),
            validate_wallpaper,
            "wallpaper must be a preset name, a .png, .jpg, .jpeg, or .bmp path, or null",
        )?;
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
        let jelly_windows = strict_bool(
            object,
            "jelly_windows",
            false,
            "jelly_windows must be true or false",
        )?;
        let desktop_snap_to_grid = strict_bool(
            object,
            "desktop_snap_to_grid",
            false,
            "desktop_snap_to_grid must be true or false",
        )?;
        let keyboard_layout = object
            .get("keyboard_layout")
            .and_then(Value::as_str)
            .unwrap_or("gb")
            .to_owned();
        validate_xkb_layouts(&keyboard_layout)?;
        let keyboard_variant = optional_string(
            object,
            "keyboard_variant",
            "",
            validate_xkb_variants,
            "keyboard_variant must be a string",
        )?;
        let keyboard_options = optional_string(
            object,
            "keyboard_options",
            "",
            validate_xkb_options,
            "keyboard_options must be a string",
        )?;
        let keyboard_model = optional_string(
            object,
            "keyboard_model",
            "",
            validate_xkb_model,
            "keyboard_model must be a string",
        )?;
        let keyboard_per_window = strict_bool(
            object,
            "keyboard_per_window",
            false,
            "keyboard_per_window must be true or false",
        )?;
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
            Some(Value::Object(values)) if values.len() <= MAX_PREFERENCES => values
                .iter()
                .map(|(key, value)| {
                    let value = value
                        .as_str()
                        .filter(|value| value.len() <= MAX_PREFERENCE_VALUE_BYTES)
                        .ok_or(ConfigError::Invalid("invalid preference value"))?;
                    if key.is_empty() || key.len() > MAX_PREFERENCE_KEY_BYTES {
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
            jelly_windows,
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

    /// Serializes this configuration as pretty-printed JSON with a trailing newline.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Json`] if serialization fails.
    pub fn to_pretty_json(&self) -> Result<Vec<u8>, ConfigError> {
        let value = json!({
            "schema_version": self.schema_version,
            "accent": self.accent,
            "wallpaper": self.wallpaper,
            "wallpaper_schedule": schedule::serialize_wallpaper_schedule(&self.wallpaper_schedule),
            "blur": self.blur,
            "animations": self.animations,
            "jelly_windows": self.jelly_windows,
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

    /// Checks that `self` would survive a save and reload unchanged in
    /// meaning.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] naming the first field out of bounds.
    #[must_use = "validation result must be checked"]
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.to_validated_json().map(|_| ())
    }

    /// The validated JSON bytes to save.
    pub(crate) fn to_validated_json(&self) -> Result<Vec<u8>, ConfigError> {
        // Parsing turns an invalid assistant section off rather than failing,
        // so refuse to save one here instead of silently changing it.
        if !self.assistant.is_valid() {
            return Err(ConfigError::Invalid(
                "allow_apps and deny_apps must hold at most 256 app ids of 1–255 bytes",
            ));
        }
        let bytes = self.to_pretty_json()?;
        let _ = Self::parse(&bytes)?;
        Ok(bytes)
    }
}

const MAX_PREFERENCES: usize = 128;
const MAX_PREFERENCE_KEY_BYTES: usize = 64;
const MAX_PREFERENCE_VALUE_BYTES: usize = 512;
const MAX_MUTED_APP_BYTES: usize = 128;
const MAX_TASKBAR_PIN_BYTES: usize = 4096;
const MAX_RUNNER_NAME_BYTES: usize = 64;
const MAX_RUNNER_EXTENSIONS: usize = 16;
const MAX_RUNNER_EXTENSION_BYTES: usize = 16;
const MAX_RUNNER_ARGS: usize = 32;
const MAX_RUNNER_ARG_BYTES: usize = 512;

fn strict_bool(
    object: &serde_json::Map<String, Value>,
    key: &str,
    default: bool,
    message: &'static str,
) -> Result<bool, ConfigError> {
    match object.get(key) {
        None => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(ConfigError::Invalid(message)),
    }
}

fn optional_string(
    object: &serde_json::Map<String, Value>,
    key: &str,
    default: &str,
    validate: fn(&str) -> Result<(), ConfigError>,
    type_message: &'static str,
) -> Result<String, ConfigError> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(default.to_owned()),
        Some(Value::String(value)) => {
            validate(value)?;
            Ok(value.clone())
        }
        Some(_) => Err(ConfigError::Invalid(type_message)),
    }
}

fn parse_quick(object: &serde_json::Map<String, Value>) -> Result<QuickSettings, ConfigError> {
    const BOOL_MSG: &str =
        "wifi, bluetooth, do_not_disturb, power_saver, and block_sleep must be true or false";
    let defaults = QuickSettings::default();
    let flag = |key: &str, default: bool| strict_bool(object, key, default, BOOL_MSG);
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
                    .filter(|app| !app.is_empty() && app.len() <= MAX_MUTED_APP_BYTES)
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
            .filter(|pin| {
                !pin.is_empty() && pin.len() <= MAX_TASKBAR_PIN_BYTES && !pin.contains('\0')
            })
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
                .filter(|name| !name.is_empty() && name.len() <= MAX_RUNNER_NAME_BYTES)
                .ok_or(INVALID)?
                .to_owned();
            let extensions = strings("extensions", MAX_RUNNER_EXTENSIONS, &|ext| {
                !ext.is_empty()
                    && ext.len() <= MAX_RUNNER_EXTENSION_BYTES
                    && ext
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            })?;
            let command = strings("command", MAX_RUNNER_ARGS, &|arg| {
                !arg.is_empty() && arg.len() <= MAX_RUNNER_ARG_BYTES && !arg.contains('\0')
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

/// The file extensions a custom wallpaper may have: the formats the
/// wallpaper decoder reads (it sniffs the content, not the name).
pub const WALLPAPER_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "bmp"];

/// Whether `path` names a file with one of [`WALLPAPER_EXTENSIONS`].
pub fn is_wallpaper_file(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            WALLPAPER_EXTENSIONS
                .iter()
                .any(|known| known.eq_ignore_ascii_case(ext))
        })
}

fn validate_wallpaper(wallpaper: &str) -> Result<(), ConfigError> {
    if WallpaperPreset::parse(wallpaper).is_some() {
        return Ok(());
    }
    if !wallpaper.contains('\0') && is_wallpaper_file(wallpaper) {
        Ok(())
    } else {
        Err(ConfigError::Invalid(
            "wallpaper must be aurora, midnight, dusk, ember, snow, nebula, or a .png, .jpg, .jpeg, or .bmp path",
        ))
    }
}

impl Config {
    /// Looks up a string preference by `key`, returning `default` if unset.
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

    /// Sets whether Lattice shows hidden dotfiles and dot-directories.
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

    /// The blur actually applied: none while Power saver or Increase
    /// contrast is on, so every surface is solid.
    pub fn effective_blur_radius(&self) -> u32 {
        if self.quick.power_saver || self.high_contrast() {
            0
        } else {
            self.blur_radius()
        }
    }

    /// Refract › Accessibility › Increase contrast.
    pub fn high_contrast(&self) -> bool {
        self.preference("contrast", "off") == "on"
    }

    /// Whether motion runs: `animations`, and not while Power saver is on.
    pub fn motion_enabled(&self) -> bool {
        self.animations && !self.quick.power_saver
    }

    /// Whether desktop jelly-window deformation is active. Requires motion to
    /// be enabled, so Power saver and `animations = false` turn it off.
    pub fn jelly_windows_enabled(&self) -> bool {
        self.jelly_windows && self.motion_enabled()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn increase_contrast_turns_the_blur_off() {
        let mut config = Config::default();
        assert!(config.effective_blur_radius() > 0);
        config.preferences.insert("contrast".into(), "on".into());
        assert!(config.high_contrast());
        assert_eq!(config.effective_blur_radius(), 0);
        assert_eq!(crate::text_scale("Double"), 2.0);
    }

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
        assert!(!defaults.jelly_windows);
        assert!(!defaults.jelly_windows_enabled());
        let jelly_on = Config::parse(br#"{"schema_version": 1, "jelly_windows": true}"#).unwrap();
        assert!(jelly_on.jelly_windows);
        assert!(jelly_on.jelly_windows_enabled());
        assert!(
            Config::parse(&jelly_on.to_pretty_json().unwrap())
                .unwrap()
                .jelly_windows
        );
        let jelly_no_motion =
            Config::parse(br#"{"schema_version": 1, "jelly_windows": true, "animations": false}"#)
                .unwrap();
        assert!(jelly_no_motion.jelly_windows);
        assert!(!jelly_no_motion.jelly_windows_enabled());
        assert!(Config::parse(br#"{"schema_version": 1, "jelly_windows": "yes"}"#).is_err());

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
    fn wallpaper_and_blur_validation_cover_presets_and_picture_paths() {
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
        for custom in ["/w/a.jpg", "/w/b.JPEG", "/w/c.bmp"] {
            let json = format!(r#"{{"schema_version":1,"wallpaper":"{custom}"}}"#);
            assert_eq!(Config::parse(json.as_bytes()).unwrap().wallpaper, custom);
        }

        for invalid_wall in [
            "\"\"",
            "\"unknown\"",
            "\"/tmp/wall.webp\"",
            "\".png\"",
            "123",
        ] {
            let json = format!(r#"{{"schema_version":1,"wallpaper":{invalid_wall}}}"#);
            assert!(Config::parse(json.as_bytes()).is_err(), "{invalid_wall}");
        }
        assert!(Config::parse(br#"{"schema_version":1,"blur":65}"#).is_err());
        assert!(Config::parse(br#"{"schema_version":1,"blur":"28"}"#).is_err());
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
}
