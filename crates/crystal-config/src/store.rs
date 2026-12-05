//! Locating, loading, atomically saving, and watching `config.json`.

use crate::{Config, ConfigError};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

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
    use crate::SCHEMA_VERSION;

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
}
