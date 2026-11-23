//! Crystal's validated schema-v1 configuration and atomic persistence.
mod schedule;
pub use schedule::*;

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
    pub keyboard_layout: String,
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
            quick: QuickSettings::default(),
            notifications: NotificationSettings::default(),
            taskbar_pins: DEFAULT_TASKBAR_PINS.map(str::to_owned).to_vec(),
            runners: Vec::new(),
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
        if !matches!(keyboard_layout.as_str(), "us" | "gb") {
            return Err(ConfigError::Invalid("keyboard_layout must be us or gb"));
        }
        let quick = parse_quick(object)?;
        let notifications = parse_notifications(object)?;
        let taskbar_pins = parse_taskbar_pins(object)?;
        let runners = parse_runners(object)?;
        let wallpaper_schedule = schedule::parse_wallpaper_schedule(object)?;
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
            quick,
            notifications,
            taskbar_pins,
            runners,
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
            "preferences": self.preferences,
        });
        let mut bytes = serde_json::to_vec_pretty(&value)?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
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

impl Config {
    pub fn preference<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.preferences.get(key).map_or(default, String::as_str)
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
}
