//! Crystal's validated schema-v1 configuration and atomic persistence.
use serde_json::{Value, json};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const SCHEMA_VERSION: u64 = 1;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Theme {
    Dark,
    Light,
    System,
}

impl Theme {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::System => "system",
        }
    }
}

impl std::str::FromStr for Theme {
    type Err = ConfigError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "dark" => Ok(Self::Dark),
            "light" => Ok(Self::Light),
            "system" => Ok(Self::System),
            _ => Err(ConfigError::Invalid("theme must be dark, light, or system")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub schema_version: u64,
    pub theme: Theme,
    pub accent: String,
    pub wallpaper: Option<String>,
    pub blur: u8,
    pub animations: bool,
    pub keyboard_layout: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            theme: Theme::Dark,
            accent: "#36cff5".into(),
            wallpaper: None,
            blur: 8,
            animations: true,
            keyboard_layout: "gb".into(),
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
        let theme = object
            .get("theme")
            .and_then(Value::as_str)
            .unwrap_or("dark")
            .parse()?;
        let accent = object
            .get("accent")
            .and_then(Value::as_str)
            .unwrap_or("#36cff5")
            .to_owned();
        validate_accent(&accent)?;
        let wallpaper = match object.get("wallpaper") {
            None | Some(Value::Null) => None,
            Some(Value::String(path)) if !path.is_empty() => Some(path.clone()),
            _ => return Err(ConfigError::Invalid("wallpaper must be a path or null")),
        };
        let blur = object.get("blur").and_then(Value::as_u64).unwrap_or(8);
        if blur > 20 {
            return Err(ConfigError::Invalid("blur must be between 0 and 20"));
        }
        let animations = object
            .get("animations")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let keyboard_layout = object
            .get("keyboard_layout")
            .and_then(Value::as_str)
            .unwrap_or("gb")
            .to_owned();
        if !matches!(keyboard_layout.as_str(), "us" | "gb") {
            return Err(ConfigError::Invalid("keyboard_layout must be us or gb"));
        }
        Ok(Self {
            schema_version,
            theme,
            accent,
            wallpaper,
            blur: blur as u8,
            animations,
            keyboard_layout,
        })
    }

    pub fn to_pretty_json(&self) -> Result<Vec<u8>, ConfigError> {
        let value = json!({
            "schema_version": self.schema_version,
            "theme": self.theme.as_str(),
            "accent": self.accent,
            "wallpaper": self.wallpaper,
            "blur": self.blur,
            "animations": self.animations,
            "keyboard_layout": self.keyboard_layout,
        });
        let mut bytes = serde_json::to_vec_pretty(&value)?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        Self::parse(&self.to_pretty_json()?).map(|_| ())
    }
}

fn validate_accent(accent: &str) -> Result<(), ConfigError> {
    if accent.len() == 7
        && accent.starts_with('#')
        && accent[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        Ok(())
    } else {
        Err(ConfigError::Invalid("accent must be #RRGGBB"))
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
        changed.theme = Theme::Light;
        changed.blur = 0;
        store.save(changed.clone()).unwrap();
        assert_eq!(ConfigStore::open(path.clone()).unwrap().current(), &changed);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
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
