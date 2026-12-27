//! Locating, loading, atomically saving, and watching `config.json`.

use crate::{Config, ConfigError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where the configuration lives: `$XDG_CONFIG_HOME/crystal/config.json`,
/// else `$HOME/.config/crystal/config.json`.
///
/// # Errors
///
/// [`ConfigError::Invalid`] when neither variable is set
/// ([`crystal_sys::dirs::config_home`]).
pub fn config_path() -> Result<PathBuf, ConfigError> {
    crystal_sys::dirs::config_home()
        .map(|directory| directory.join("crystal/config.json"))
        .ok_or(ConfigError::Invalid("HOME and XDG_CONFIG_HOME are unset"))
}

/// The configuration file and the last valid [`Config`] read from or
/// written to it.
#[derive(Debug)]
pub struct ConfigStore {
    path: PathBuf,
    current: Arc<Config>,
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
        Ok((
            Self {
                path,
                current: Arc::new(current),
            },
            error,
        ))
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
        Ok(Self {
            path,
            current: Arc::new(current),
        })
    }

    /// The last valid configuration.
    pub fn current(&self) -> &Config {
        &self.current
    }

    /// The last valid configuration, shared rather than copied.
    pub fn shared(&self) -> &Arc<Config> {
        &self.current
    }

    /// The file this store reads and writes.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Validates `config` and writes it atomically unless it equals
    /// [`current`](Self::current).
    ///
    /// Saves from several processes are serialised by an advisory lock on
    /// a hidden sibling file. When another process saved since this store
    /// last read the file, the two are merged: each top-level field (each
    /// key of `preferences`) that `config` changed from
    /// [`current`](Self::current) is taken from `config`, and every other
    /// field from the file, so neither save loses the other's change.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Invalid`] when `config` breaks the schema, and
    /// [`ConfigError::Io`] when writing fails. `current` is unchanged on
    /// error; if syncing the parent directory fails after `rename`, the file
    /// on disk may already have been replaced.
    pub fn save(&mut self, config: Config) -> Result<(), ConfigError> {
        let mut bytes = config.to_validated_json()?;
        if config == *self.current {
            return Ok(());
        }
        let _lock = SaveLock::take(&self.path)?;
        let mut config = config;
        let on_disk = read_capped(&self.path)
            .ok()
            .and_then(|bytes| Config::parse(&bytes).ok());
        if let Some(theirs) = on_disk.filter(|theirs| *theirs != *self.current)
            && let Some(merged) = merge(&self.current, &config, &theirs)
        {
            bytes = merged.to_validated_json()?;
            config = merged;
        }
        atomic_write(&self.path, &bytes)?;
        self.current = Arc::new(config);
        Ok(())
    }

    /// Reloads the file and reports whether the configuration changed.
    ///
    /// # Errors
    ///
    /// Any read or parse error; the last valid configuration is kept.
    pub fn reload(&mut self) -> Result<bool, ConfigError> {
        let candidate = Config::parse(&read_capped(&self.path)?)?;
        if candidate == *self.current {
            return Ok(false);
        }
        self.current = Arc::new(candidate);
        Ok(true)
    }
}

/// Reads and parses `path`, creating it with the locale's defaults when it
/// is missing. The outer error is I/O; the inner one is a parse failure.
fn read_or_create(path: &Path) -> Result<Result<Config, ConfigError>, ConfigError> {
    match read_capped(path) {
        Ok(bytes) => Ok(Config::parse(&bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let config = environment_defaults();
            atomic_write(path, &config.to_pretty_json()?)?;
            Ok(Ok(config))
        }
        Err(error) => Err(error.into()),
    }
}

/// The largest `config.json` read. Every list and string in the schema is
/// capped, so a valid file stays well below this even fully escaped.
const MAX_CONFIG_BYTES: u64 = 4 << 20;

/// Reads `path`, refusing a file over [`MAX_CONFIG_BYTES`] rather than
/// reading it whole.
fn read_capped(path: &Path) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the configuration file is larger than 4 MiB",
        ));
    }
    Ok(bytes)
}

/// An exclusive advisory lock on `.<name>.lock` beside the configuration
/// file, held for one read-merge-write. The kernel drops it when the
/// file closes, so a crashed process leaves no stale lock.
struct SaveLock {
    _held: std::fs::File,
}

impl SaveLock {
    fn take(path: &Path) -> Result<Self, ConfigError> {
        let name = path
            .file_name()
            .ok_or(ConfigError::Invalid("configuration path names no file"))?;
        let mut lock_name = std::ffi::OsString::from(".");
        lock_name.push(name);
        lock_name.push(".lock");
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_file_name(lock_name))?;
        file.lock()?;
        Ok(Self { _held: file })
    }
}

/// A three-way merge of `ours` (what this process saves) and `theirs`
/// (what another process saved) over `base` (what both started from), by
/// top-level field, and by key inside `preferences`. `None` when the
/// result does not parse, in which case `ours` is written as it is.
fn merge(base: &Config, ours: &Config, theirs: &Config) -> Option<Config> {
    use serde_json::Value;
    let object = |config: &Config| match serde_json::from_slice(&config.to_pretty_json().ok()?) {
        Ok(Value::Object(object)) => Some(object),
        _ => None,
    };
    let (base, ours, mut merged) = (object(base)?, object(ours)?, object(theirs)?);
    for (key, value) in &ours {
        if base.get(key) == Some(value) {
            continue;
        }
        match (key.as_str(), base.get(key), value, merged.get_mut(key)) {
            (
                "preferences",
                Some(Value::Object(base)),
                Value::Object(ours),
                Some(Value::Object(theirs)),
            ) => {
                for (name, value) in ours {
                    if base.get(name) != Some(value) {
                        theirs.insert(name.clone(), value.clone());
                    }
                }
                for name in base.keys().filter(|name| !ours.contains_key(*name)) {
                    theirs.remove(name);
                }
            }
            _ => {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    let bytes = serde_json::to_vec(&Value::Object(merged)).ok()?;
    Config::parse(&bytes).ok()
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
///
/// A symbolic link at `path` (a dotfiles checkout, say) is followed, so the
/// link stays and its target is replaced. The file belongs to the user, so
/// following the link gives them nothing they could not write already.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    if path.parent().is_none() {
        return Err(ConfigError::Invalid("configuration path has no parent"));
    }
    let target = match crystal_sys::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            crystal_sys::fs::canonicalize(path).map_err(ConfigError::Io)?
        }
        _ => path.to_path_buf(),
    };
    crystal_sys::fs::write_atomic(&target, bytes, None).map_err(ConfigError::Io)
}

/// Inotify watcher on the configuration file's parent directory that
/// reports only changes to the configuration file itself. Other files in
/// the directory still make its descriptor readable, but
/// [`changed`](Self::changed) then reports `false`, so nobody re-reads
/// the configuration for them.
pub struct ConfigWatcher {
    watcher: crystal_sys::watch::DirectoryWatcher,
    name: std::ffi::OsString,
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
        let name = path
            .file_name()
            .ok_or(ConfigError::Invalid("configuration path names no file"))?
            .to_owned();
        let watcher = crystal_sys::watch::DirectoryWatcher::new(parent)?;
        Ok(Self { watcher, name })
    }

    /// Drains pending inotify events and reports whether the configuration
    /// file (or the directory itself) changed since the last call. A save
    /// renames over the file, so it always ends in an event for its name.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Io`] when reading the inotify descriptor fails.
    pub fn changed(&mut self) -> Result<bool, ConfigError> {
        Ok(self.watcher.changed_named(&self.name)?)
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
    fn save_keeps_a_symlinked_config() {
        let dir = test_path("symlink");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("dotfiles")).unwrap();
        let real = dir.join("dotfiles/config.json");
        let link = dir.join("config.json");
        ConfigStore::open(real.clone()).unwrap();
        crystal_sys::fs::symlink(&real, &link).unwrap();
        let mut store = ConfigStore::open(link.clone()).unwrap();
        let mut changed = store.current().clone();
        changed.wallpaper = "midnight".into();
        store.save(changed.clone()).unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(ConfigStore::open(real).unwrap().current(), &changed);
        let _ = std::fs::remove_dir_all(&dir);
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
    fn concurrent_saves_merge_instead_of_losing_a_change() {
        let path = test_path("merge/config.json");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let mut one = ConfigStore::open(path.clone()).unwrap();
        let mut two = ConfigStore::open(path.clone()).unwrap();
        let mut first = one.current().clone();
        first.wallpaper = "midnight".into();
        first.preferences.insert("one".into(), "1".into());
        one.save(first).unwrap();
        let mut second = two.current().clone();
        second.blur = 0;
        second.preferences.insert("two".into(), "2".into());
        two.save(second).unwrap();
        let saved = ConfigStore::open(path.clone()).unwrap();
        let saved = saved.current();
        assert_eq!(saved.wallpaper, "midnight");
        assert_eq!(saved.blur, 0);
        assert_eq!(saved.preferences.get("one").map(String::as_str), Some("1"));
        assert_eq!(saved.preferences.get("two").map(String::as_str), Some("2"));
        assert_eq!(two.current(), saved);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn reload_refuses_an_oversized_file() {
        let path = test_path("oversized/config.json");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let mut store = ConfigStore::open(path.clone()).unwrap();
        std::fs::write(&path, vec![b' '; MAX_CONFIG_BYTES as usize + 1]).unwrap();
        assert!(matches!(store.reload(), Err(ConfigError::Io(_))));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn watcher_ignores_other_files_in_the_directory() {
        let path = test_path("watch-other/config.json");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let _store = ConfigStore::open(path.clone()).unwrap();
        let mut watcher = ConfigWatcher::new(&path).unwrap();
        crystal_sys::fs::write_atomic(&path.with_file_name("beryl.json"), b"{}", None).unwrap();
        assert!(!watcher.changed().unwrap());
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
