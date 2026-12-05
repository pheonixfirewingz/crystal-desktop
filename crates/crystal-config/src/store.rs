//! Locating, loading, atomically saving, and watching `config.json`.

use crate::{Config, ConfigError};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Where the configuration lives: `$XDG_CONFIG_HOME/crystal/config.json`,
/// else `$HOME/.config/crystal/config.json`.
///
/// # Errors
///
/// [`ConfigError::Invalid`] when neither variable is set.
pub fn config_path() -> Result<PathBuf, ConfigError> {
    if let Some(directory) = std::env::var_os("XDG_CONFIG_HOME") {
        return Ok(PathBuf::from(directory).join("crystal/config.json"));
    }
    let home = std::env::var_os("HOME")
        .ok_or(ConfigError::Invalid("HOME and XDG_CONFIG_HOME are unset"))?;
    Ok(PathBuf::from(home).join(".config/crystal/config.json"))
}

/// The configuration file and the last valid [`Config`] read from or
/// written to it.
#[derive(Debug)]
pub struct ConfigStore {
    path: PathBuf,
    current: Config,
}

impl ConfigStore {
    /// Opens `path` like [`ConfigStore::open`], but a file that does not
    /// parse yields the locale's defaults plus the parse error, so the
    /// desktop still starts. The damaged file is left as it is.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Io`] when the file exists but cannot be read, or a
    /// missing file cannot be created.
    pub fn open_resilient(path: PathBuf) -> Result<(Self, Option<ConfigError>), ConfigError> {
        let (current, error) = match read_or_create(&path)? {
            Ok(current) => (current, None),
            Err(error) => (environment_defaults(), Some(error)),
        };
        Ok((Self { path, current }, error))
    }

    /// Opens `path`, writing the locale's defaults there first when it does
    /// not exist.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Io`] when the file cannot be read or created, and
    /// [`ConfigError::Json`] or [`ConfigError::Invalid`] when it does not
    /// parse.
    pub fn open(path: PathBuf) -> Result<Self, ConfigError> {
        let current = read_or_create(&path)??;
        Ok(Self { path, current })
    }

    /// The last valid configuration.
    pub fn current(&self) -> &Config {
        &self.current
    }

    /// The file this store reads and writes.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Validates `config` and writes it atomically unless it matches what
    /// is already saved. Afterwards [`current`](Self::current) is exactly
    /// what the file holds: serializing normalizes (invalid window rules
    /// are dropped, shortcuts take their canonical spelling).
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] when `config` breaks the schema, and
    /// [`ConfigError::Io`] when writing fails. `current` is unchanged on
    /// error, but the file may already have been replaced if syncing the
    /// parent directory fails.
    pub fn save(&mut self, config: Config) -> Result<(), ConfigError> {
        let (bytes, saved) = config.to_validated_json()?;
        if saved == self.current {
            return Ok(());
        }
        atomic_write(&self.path, &bytes)?;
        self.current = saved;
        Ok(())
    }

    /// Reloads the file and reports whether the configuration changed.
    ///
    /// # Errors
    ///
    /// Any read or parse error; the last valid configuration is kept.
    pub fn reload(&mut self) -> Result<bool, ConfigError> {
        let candidate = Config::parse(&std::fs::read(&self.path)?)?;
        if candidate == self.current {
            return Ok(false);
        }
        self.current = candidate;
        Ok(true)
    }
}

/// Reads and parses `path`, creating it with the locale's defaults when it
/// is missing. The outer error is I/O; the inner one is a parse failure.
fn read_or_create(path: &Path) -> Result<Result<Config, ConfigError>, ConfigError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Config::parse(&bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let config = environment_defaults();
            atomic_write(path, &config.to_pretty_json()?)?;
            Ok(Ok(config))
        }
        Err(error) => Err(error.into()),
    }
}

fn environment_defaults() -> Config {
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()));
    Config::defaults_for_locale(locale.as_deref())
}

/// Writes `bytes` to `path` atomically: creates a temporary sibling file,
/// syncs it, renames it into place, and syncs the parent directory. Removes
/// the temporary file on error.
///
/// # Errors
///
/// [`ConfigError::Invalid`] when `path` has no parent directory, and
/// [`ConfigError::Io`] when creating, writing, syncing, or renaming fails.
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

/// Inotify watcher on the configuration file's parent directory.
pub struct ConfigWatcher {
    watcher: crystal_sys::watch::DirectoryWatcher,
}

impl ConfigWatcher {
    /// Starts watching the parent directory of `path`, creating it if needed.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] when `path` has no parent or contains a NUL
    /// byte, and [`ConfigError::Io`] when creating the directory or inotify
    /// watch fails.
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

    /// Drains pending inotify events and reports whether the configuration
    /// directory changed since the last call.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Io`] when reading the inotify descriptor fails.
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
    fn save_keeps_what_the_file_holds() {
        let path = test_path("normalize/config.json");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let mut store = ConfigStore::open(path.clone()).unwrap();
        let mut changed = store.current().clone();
        changed.blur = 3;
        // No matcher: serializing drops it.
        changed.window_rules.push(crate::WindowRule::default());
        store.save(changed).unwrap();
        assert!(store.current().window_rules.is_empty());
        assert_eq!(store.current().blur, 3);
        assert!(!store.reload().unwrap());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn open_resilient_reports_a_damaged_file() {
        let path = test_path("resilient/config.json");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{ broken").unwrap();
        let (store, error) = ConfigStore::open_resilient(path.clone()).unwrap();
        assert!(matches!(error, Some(ConfigError::Json(_))));
        assert_eq!(store.current().schema_version, SCHEMA_VERSION);
        assert_eq!(std::fs::read(&path).unwrap(), b"{ broken");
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
