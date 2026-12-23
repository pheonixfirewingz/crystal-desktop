//! The session configuration (`config.json`) as an app follows it.
//!
//! An app hands a [`Settings`] to the runner in [`crate::RunOptions::config`].
//! The runner watches the file, reloads it, applies the shared preferences
//! (text size, bold text, transparency, double-click time, and the
//! [`MotionPolicy`]) to every surface, and calls [`crate::App::on_config`].
//! Clones of a `Settings` share one store, so a save through any of them
//! is seen by the runner without waiting for the file watch.

use crate::anim::MotionPolicy;
use crystal_config::{Config, ConfigError, ConfigStore};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

/// Whether this process runs with animations turned off by the session:
/// `CRYSTAL_DISABLE_ANIMATIONS` is set or `--no-animations` was passed.
/// Read once; the only place either is read.
pub fn animations_disabled() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED.get_or_init(|| {
        std::env::var_os("CRYSTAL_DISABLE_ANIMATIONS").is_some()
            || std::env::args_os()
                .skip(1)
                .any(|arg| arg == "--no-animations")
    })
}

/// The motion policy `config` asks for, with the session's
/// [`animations_disabled`] applied. Without a configuration only the
/// session decides.
pub fn motion_policy(config: Option<&Config>) -> MotionPolicy {
    MotionPolicy {
        animations: !animations_disabled() && config.is_none_or(|config| config.animations),
        reduce_motion: false,
        power_saver: config.is_some_and(|config| config.quick.power_saver),
    }
}

struct Shared {
    store: ConfigStore,
    /// The store took a new configuration that the runner has not yet
    /// passed to the app.
    changed: bool,
    /// The file did not parse when last read (at open or reload) and has
    /// not been written since.
    damaged: bool,
}

/// A handle on the session configuration: the last valid [`Config`] it
/// saw, and the store it shares with its clones (and the runner).
#[derive(Clone)]
pub struct Settings {
    shared: Arc<Mutex<Shared>>,
    current: Arc<Config>,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings").finish_non_exhaustive()
    }
}

impl Settings {
    /// Opens `$XDG_CONFIG_HOME/crystal/config.json` like
    /// [`ConfigStore::open_resilient`]: a damaged file yields the defaults
    /// and its parse error.
    ///
    /// # Errors
    ///
    /// No configuration path, or the file cannot be read or created.
    pub fn open() -> Result<(Self, Option<ConfigError>), ConfigError> {
        Self::open_at(crystal_config::config_path()?)
    }

    /// [`Self::open`] for a given file.
    ///
    /// # Errors
    ///
    /// The file cannot be read or created.
    pub fn open_at(path: PathBuf) -> Result<(Self, Option<ConfigError>), ConfigError> {
        let (store, error) = ConfigStore::open_resilient(path)?;
        let settings = Self::new(store);
        settings.shared().damaged = error.is_some();
        Ok((settings, error))
    }

    pub fn new(store: ConfigStore) -> Self {
        let current = Arc::clone(store.shared());
        Self {
            shared: Arc::new(Mutex::new(Shared {
                store,
                changed: false,
                damaged: false,
            })),
            current,
        }
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        lock(&self.shared)
    }

    /// The last valid configuration this handle saw.
    pub fn current(&self) -> &Config {
        &self.current
    }

    /// [`motion_policy`] for [`Self::current`].
    pub fn motion_policy(&self) -> MotionPolicy {
        motion_policy(Some(&self.current))
    }

    /// Whether the file held a valid configuration when last read or
    /// written. While it does not, [`Self::current`] is the last valid
    /// one (the defaults if there never was one).
    pub fn file_is_valid(&self) -> bool {
        !self.shared().damaged
    }

    /// The file the store reads and writes.
    pub fn path(&self) -> PathBuf {
        self.shared().store.path().to_path_buf()
    }

    /// Validates and writes `config` (see [`ConfigStore::save`]). The
    /// runner passes a changed configuration to the app after the
    /// current callback.
    ///
    /// # Errors
    ///
    /// `config` breaks the schema, or writing fails; nothing changes.
    pub fn save(&mut self, config: Config) -> Result<(), ConfigError> {
        let mut shared = lock(&self.shared);
        shared.store.save(config)?;
        if std::mem::take(&mut shared.damaged) {
            shared.changed = true;
        }
        if !Arc::ptr_eq(shared.store.shared(), &self.current) {
            shared.changed = true;
            self.current = Arc::clone(shared.store.shared());
        }
        Ok(())
    }

    /// Reads the file again and reports whether the configuration differs
    /// from the one this handle last saw. A file that parses again after
    /// a damaged one counts as a change for the runner.
    ///
    /// # Errors
    ///
    /// Any read or parse error; the last valid configuration is kept.
    pub fn reload(&mut self) -> Result<bool, ConfigError> {
        let mut shared = lock(&self.shared);
        match shared.store.reload() {
            Ok(changed) => {
                if changed | std::mem::take(&mut shared.damaged) {
                    shared.changed = true;
                }
            }
            Err(error) => {
                shared.damaged = true;
                return Err(error);
            }
        }
        Ok(adopt(&mut self.current, &shared))
    }

    /// Takes the store's change flag, catching this handle up. The runner
    /// calls this once per turn of its loop.
    pub(crate) fn take_change(&mut self) -> bool {
        let mut shared = lock(&self.shared);
        let changed = std::mem::take(&mut shared.changed);
        adopt(&mut self.current, &shared);
        changed
    }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().expect("configuration lock poisoned")
}

/// Catches `current` up with the store; reports whether it differed.
fn adopt(current: &mut Arc<Config>, shared: &Shared) -> bool {
    let latest = shared.store.shared();
    if Arc::ptr_eq(latest, current) {
        return false;
    }
    let differs = **latest != **current;
    *current = Arc::clone(latest);
    differs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("crystal-ui-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("config.json")
    }

    #[test]
    fn clones_share_one_store_and_flag_changes_once() {
        let path = temp("share");
        let (mut runner, error) = Settings::open_at(path.clone()).unwrap();
        assert!(error.is_none());
        let mut app = runner.clone();
        assert!(!runner.take_change());

        let mut config = app.current().clone();
        config.animations = !config.animations;
        app.save(config.clone()).unwrap();
        assert!(Arc::ptr_eq(&app.current, runner.shared().store.shared()));
        assert!(runner.take_change());
        assert_eq!(runner.current(), &config);
        assert!(Arc::ptr_eq(&app.current, &runner.current));
        assert!(!runner.take_change());

        // Saving the same configuration again changes nothing.
        app.save(config).unwrap();
        assert!(!runner.take_change());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn reload_reports_changes_this_handle_has_not_seen() {
        let path = temp("reload");
        let (mut app, _) = Settings::open_at(path.clone()).unwrap();
        let mut runner = app.clone();
        let mut config = app.current().clone();
        config.blur = 3;
        std::fs::write(&path, config.to_pretty_json().unwrap()).unwrap();
        assert!(runner.reload().unwrap());
        // The store already holds it, but this handle had not seen it.
        assert!(app.reload().unwrap());
        assert!(!app.reload().unwrap());
        assert!(runner.take_change());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_damaged_file_is_reported_until_it_parses_again() {
        let path = temp("damaged");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ not json").unwrap();
        let (mut runner, error) = Settings::open_at(path.clone()).unwrap();
        assert!(error.is_some());
        let app = runner.clone();
        assert!(!app.file_is_valid());
        assert!(!runner.take_change());

        // Fixed by hand to the very defaults: no new values, but a change.
        std::fs::write(&path, Config::default().to_pretty_json().unwrap()).unwrap();
        assert!(!runner.reload().unwrap());
        assert!(app.file_is_valid());
        assert!(runner.take_change());

        std::fs::write(&path, "[]").unwrap();
        assert!(runner.reload().is_err());
        assert!(!app.file_is_valid());
        assert!(!runner.take_change());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn the_session_switch_and_the_file_both_stop_motion() {
        let mut config = Config::default();
        assert_eq!(
            motion_policy(Some(&config)).enabled(),
            !animations_disabled()
        );
        config.animations = false;
        assert!(!motion_policy(Some(&config)).enabled());
        config.animations = true;
        config.quick.power_saver = true;
        let policy = motion_policy(Some(&config));
        assert!(!policy.enabled() && policy.power_saver);
    }
}
