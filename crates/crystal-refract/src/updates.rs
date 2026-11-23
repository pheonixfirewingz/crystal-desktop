//! Live installed-package browser and system updater for Refract's Software
//! Update page.
//!
//! All package-manager subprocesses (`pacman`, `checkupdates`, `paru`/`yay`,
//! `apt`, `dnf`, `flatpak`, `pkexec`, or `crystal-onyx`) run on a single
//! worker thread and wake the UI through `crystal_sys::poll::Waker`. Every
//! child process is waited on and reaped.

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::Waker;
use std::collections::HashSet;
use std::io::{self, BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_OUTPUT_PACKAGES: usize = 5_000;

/// How long a cached pending-updates check (from the login runner or Refract)
/// is reused before automatically checking again (2 hours).
pub const UPDATES_CACHE_TTL_SECS: u64 = 2 * 60 * 60;

/// Supported native system package managers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageManager {
    Pacman,
    Apt,
    Dnf,
}

impl PackageManager {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pacman => "pacman",
            Self::Apt => "APT",
            Self::Dnf => "DNF",
        }
    }

    const fn as_id(self) -> &'static str {
        match self {
            Self::Pacman => "pacman",
            Self::Apt => "apt",
            Self::Dnf => "dnf",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        match id {
            "pacman" => Some(Self::Pacman),
            "apt" => Some(Self::Apt),
            "dnf" => Some(Self::Dnf),
            _ => None,
        }
    }
}

/// One available package update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingUpdate {
    pub name: String,
    pub current: String,
    pub available: String,
    /// `"System"`, `"AUR"`, or `"Flatpak"`.
    pub source: &'static str,
}

/// One installed package or app shown in the Installed list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPackage {
    pub name: String,
    /// Package identifier passed to the package manager when different from
    /// `name` (e.g. Flatpak application ID); empty for native packages where
    /// the identifier equals `name` to avoid duplicating up to 5,000 strings.
    pub id: String,
    pub version: String,
    /// `"System"`, `"AUR"`, or `"Flatpak"`.
    pub source: &'static str,
}

impl InstalledPackage {
    pub fn package_id(&self) -> &str {
        if self.id.is_empty() {
            &self.name
        } else {
            &self.id
        }
    }
}

/// Snapshot of detected package managers, pending updates, and installed apps.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateSnapshot {
    pub manager: Option<PackageManager>,
    pub aur_helper: Option<String>,
    pub has_flatpak: bool,
    pub pending: Vec<PendingUpdate>,
    pub installed: Vec<InstalledPackage>,
    pub total_installed: usize,
    pub checked_at: Option<u64>,
    pub error: Option<String>,
}

impl UpdateSnapshot {
    pub fn has_system_updates(&self) -> bool {
        self.pending.iter().any(|u| u.source == "System")
    }

    pub fn has_aur_updates(&self) -> bool {
        self.pending.iter().any(|u| u.source == "AUR")
    }

    pub fn has_flatpak_updates(&self) -> bool {
        self.pending.iter().any(|u| u.source == "Flatpak")
    }

    pub fn installed_source_counts(&self) -> (usize, usize, usize) {
        let (mut system, mut aur, mut flatpak) = (0, 0, 0);
        for pkg in &self.installed {
            match pkg.source {
                "System" => system += 1,
                "AUR" => aur += 1,
                "Flatpak" => flatpak += 1,
                _ => {}
            }
        }
        (system, aur, flatpak)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Idle,
    Checking,
    Updating,
    UpdatingInTerminal,
    Uninstalling,
}

/// A password buffer that overwrites its memory with zeroes when dropped and
/// never formats its contents in `Debug`.
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretString([redacted])")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        let mut bytes = std::mem::take(&mut self.0).into_bytes();
        bytes.iter_mut().for_each(|byte| *byte = 0);
        std::hint::black_box(&bytes);
    }
}

/// Returned when an operation needs an administrator password (either because
/// the entered password was rejected or a system Flatpak needed elevation).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthRetry {
    Update {
        count: usize,
        error: Option<String>,
    },
    Uninstall {
        name: String,
        id: String,
        source: &'static str,
        error: Option<String>,
    },
}

struct WorkerOutput {
    snapshot: Option<UpdateSnapshot>,
    installed_only: Option<(Vec<InstalledPackage>, usize)>,
    status: Option<String>,
    auth_retry: Option<AuthRetry>,
}

/// Live software-update state held only while the Software Update page is open.
pub struct Updates {
    pub snapshot: UpdateSnapshot,
    pub activity: Activity,
    /// Latest progress line from a running update (e.g. `"upgrading linux…"`).
    pub current_progress: Option<String>,
    auth_retry: Option<AuthRetry>,
    waker: Arc<Waker>,
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<Option<String>>>,
    result: Arc<Mutex<Option<WorkerOutput>>>,
}

impl Updates {
    pub fn open() -> Option<Self> {
        let waker = Arc::new(Waker::new().ok()?);
        let mut updates = Self {
            snapshot: UpdateSnapshot::default(),
            activity: Activity::Idle,
            current_progress: None,
            auth_retry: None,
            waker,
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(Mutex::new(None)),
            result: Arc::new(Mutex::new(None)),
        };
        let now = now_unix_secs();
        if let Some(cached) = updates_cache_path().and_then(|p| load_updates_cache(&p))
            && cached.checked_at.is_some_and(|t| is_cache_fresh(t, now))
        {
            let manager = cached.manager;
            let has_flatpak = cached.has_flatpak;
            updates.snapshot = cached;
            updates.start_job(
                Job::LoadInstalledOnly {
                    manager,
                    has_flatpak,
                },
                Activity::Idle,
            );
            return Some(updates);
        }
        updates.check();
        Some(updates)
    }

    /// Scans installed packages and checks for available updates.
    pub fn check(&mut self) {
        self.start_job(Job::Check, Activity::Checking);
    }

    /// Runs system/Flatpak updates using `sudo` when an administrator password
    /// is provided (falling back to `pkexec --disable-internal-agent` or Onyx
    /// terminal when `sudo` is unavailable or AUR updates are present).
    pub fn run_updates(&mut self, password: Option<SecretString>) {
        self.start_job(
            Job::Install {
                manager: self.snapshot.manager,
                aur_helper: self.snapshot.aur_helper.clone(),
                has_system: self.snapshot.has_system_updates(),
                has_aur: self.snapshot.has_aur_updates(),
                has_flatpak: self.snapshot.has_flatpak_updates(),
                count: self.snapshot.pending.len(),
                password,
            },
            Activity::Updating,
        );
    }

    /// Launches the interactive update command inside `crystal-onyx` and
    /// rescans once the terminal closes.
    pub fn run_updates_in_terminal(&mut self) {
        self.start_job(
            Job::InstallInTerminal {
                manager: self.snapshot.manager,
                aur_helper: self.snapshot.aur_helper.clone(),
                has_flatpak: self.snapshot.has_flatpak,
            },
            Activity::UpdatingInTerminal,
        );
    }

    /// Uninstalls one installed package or Flatpak app using `sudo` when an
    /// administrator password is provided (or `flatpak` directly for user apps),
    /// and rescans once finished.
    pub fn uninstall_package(
        &mut self,
        name: String,
        id: String,
        source: &'static str,
        password: Option<SecretString>,
    ) {
        self.start_job(
            Job::Uninstall {
                manager: self.snapshot.manager,
                name,
                id,
                source,
                password,
            },
            Activity::Uninstalling,
        );
    }

    pub fn take_auth_retry(&mut self) -> Option<AuthRetry> {
        self.auth_retry.take()
    }

    fn start_job(&mut self, job: Job, activity: Activity) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.current_progress = None;
        self.auth_retry = None;
        if let Ok(mut slot) = self.progress.lock() {
            *slot = None;
        }
        if let Ok(mut slot) = self.result.lock() {
            *slot = None;
        }
        self.activity = activity;
        let cancel = Arc::clone(&self.cancel);
        let waker = Arc::clone(&self.waker);
        let progress = Arc::clone(&self.progress);
        let result = Arc::clone(&self.result);
        let spawned = std::thread::Builder::new()
            .name("refract-updates".into())
            .spawn(move || {
                let output = match job {
                    Job::Check => {
                        let snapshot = collect_snapshot(&cancel);
                        if !cancel.load(Ordering::Relaxed)
                            && let Some(path) = updates_cache_path()
                        {
                            let _ = save_updates_cache(&path, &snapshot);
                        }
                        WorkerOutput {
                            snapshot: Some(snapshot),
                            installed_only: None,
                            status: None,
                            auth_retry: None,
                        }
                    }
                    Job::LoadInstalledOnly {
                        manager,
                        has_flatpak,
                    } => {
                        let (installed, total_installed) =
                            collect_installed(&cancel, manager, has_flatpak);
                        WorkerOutput {
                            snapshot: None,
                            installed_only: Some((installed, total_installed)),
                            status: None,
                            auth_retry: None,
                        }
                    }
                    Job::Install {
                        manager,
                        aur_helper,
                        has_system,
                        has_aur,
                        has_flatpak,
                        count,
                        password,
                    } => {
                        let outcome = execute_updates(
                            manager,
                            aur_helper.as_deref(),
                            has_system,
                            has_aur,
                            has_flatpak,
                            count,
                            password,
                            &progress,
                            &waker,
                        );
                        match outcome {
                            ExecOutcome::Done(status) => {
                                let snapshot = collect_snapshot(&cancel);
                                if !cancel.load(Ordering::Relaxed)
                                    && let Some(path) = updates_cache_path()
                                {
                                    let _ = save_updates_cache(&path, &snapshot);
                                }
                                WorkerOutput {
                                    snapshot: Some(snapshot),
                                    installed_only: None,
                                    status: Some(status),
                                    auth_retry: None,
                                }
                            }
                            ExecOutcome::NeedsAuth(retry) => WorkerOutput {
                                snapshot: None,
                                installed_only: None,
                                status: None,
                                auth_retry: Some(retry),
                            },
                        }
                    }
                    Job::InstallInTerminal {
                        manager,
                        aur_helper,
                        has_flatpak,
                    } => {
                        let status =
                            launch_terminal_update(manager, aur_helper.as_deref(), has_flatpak);
                        let snapshot = collect_snapshot(&cancel);
                        if !cancel.load(Ordering::Relaxed)
                            && let Some(path) = updates_cache_path()
                        {
                            let _ = save_updates_cache(&path, &snapshot);
                        }
                        WorkerOutput {
                            snapshot: Some(snapshot),
                            installed_only: None,
                            status: Some(status),
                            auth_retry: None,
                        }
                    }
                    Job::Uninstall {
                        manager,
                        name,
                        id,
                        source,
                        password,
                    } => {
                        let outcome = execute_uninstall(
                            manager, &name, &id, source, password, &progress, &waker,
                        );
                        match outcome {
                            ExecOutcome::Done(status) => {
                                let snapshot = collect_snapshot(&cancel);
                                if !cancel.load(Ordering::Relaxed)
                                    && let Some(path) = updates_cache_path()
                                {
                                    let _ = save_updates_cache(&path, &snapshot);
                                }
                                WorkerOutput {
                                    snapshot: Some(snapshot),
                                    installed_only: None,
                                    status: Some(status),
                                    auth_retry: None,
                                }
                            }
                            ExecOutcome::NeedsAuth(retry) => WorkerOutput {
                                snapshot: None,
                                installed_only: None,
                                status: None,
                                auth_retry: Some(retry),
                            },
                        }
                    }
                };
                if !cancel.load(Ordering::Relaxed) {
                    if let Ok(mut slot) = result.lock() {
                        *slot = Some(output);
                    }
                    waker.wake();
                }
            });
        if spawned.is_err() {
            self.activity = Activity::Idle;
        }
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.waker.as_fd()
    }

    /// Drains the waker and collects live progress or finished results,
    /// returning `(changed, optional_status_message)`.
    pub fn poll_ready(&mut self) -> (bool, Option<String>) {
        let _ = self.waker.drain();
        let mut changed = false;
        if let Some(line) = self.progress.lock().ok().and_then(|mut slot| slot.take())
            && self.current_progress.as_deref() != Some(line.as_str())
        {
            self.current_progress = Some(line);
            changed = true;
        }
        let next = self.result.lock().ok().and_then(|mut slot| slot.take());
        if let Some(output) = next {
            if let Some(snapshot) = output.snapshot {
                self.snapshot = snapshot;
            }
            if let Some((installed, total_installed)) = output.installed_only {
                self.snapshot.installed = installed;
                self.snapshot.total_installed = total_installed;
            }
            self.auth_retry = output.auth_retry;
            self.activity = Activity::Idle;
            self.current_progress = None;
            (true, output.status)
        } else {
            (changed, None)
        }
    }

    pub fn busy(&self) -> bool {
        self.activity != Activity::Idle
    }

    pub fn last_checked_age_secs(&self) -> Option<u64> {
        let checked_at = self.snapshot.checked_at?;
        Some(now_unix_secs().saturating_sub(checked_at))
    }
}

impl Drop for Updates {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

enum Job {
    Check,
    LoadInstalledOnly {
        manager: Option<PackageManager>,
        has_flatpak: bool,
    },
    Install {
        manager: Option<PackageManager>,
        aur_helper: Option<String>,
        has_system: bool,
        has_aur: bool,
        has_flatpak: bool,
        count: usize,
        password: Option<SecretString>,
    },
    InstallInTerminal {
        manager: Option<PackageManager>,
        aur_helper: Option<String>,
        has_flatpak: bool,
    },
    Uninstall {
        manager: Option<PackageManager>,
        name: String,
        id: String,
        source: &'static str,
        password: Option<SecretString>,
    },
}

enum ExecOutcome {
    Done(String),
    NeedsAuth(AuthRetry),
}

const TRUSTED_BIN_DIRS: &[&str] = &["/usr/bin", "/bin", "/usr/sbin", "/sbin"];

/// Resolves a privileged executable strictly from root-owned, non-writable
/// system binary directories so a user-controlled `$PATH` cannot hijack `sudo`,
/// `pkexec`, or package managers.
fn resolve_trusted_binary(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains('/') {
        return None;
    }
    for dir in TRUSTED_BIN_DIRS {
        let candidate = PathBuf::from(dir).join(name);
        if is_trusted_executable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_trusted_executable(path: &std::path::Path) -> bool {
    let Ok(canonical) = std::fs::canonicalize(path) else {
        return false;
    };
    let Ok(meta) = std::fs::metadata(&canonical) else {
        return false;
    };
    if !meta.is_file() || !crystal_sys::fs::is_executable(&meta) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != 0 || (meta.mode() & 0o022) != 0 {
            return false;
        }
        let Some(parent) = canonical.parent() else {
            return false;
        };
        let Ok(parent_meta) = std::fs::metadata(parent) else {
            return false;
        };
        if parent_meta.uid() != 0 || (parent_meta.mode() & 0o022) != 0 {
            return false;
        }
    }
    true
}

/// Returns `true` when a trusted, root-owned `sudo` binary is available.
pub fn has_sudo() -> bool {
    resolve_trusted_binary("sudo").is_some()
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn command_exists(program: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join(program);
        crystal_sys::fs::metadata(&candidate)
            .is_ok_and(|meta| meta.is_file() && crystal_sys::fs::is_executable(&meta))
    })
}

fn detect_manager() -> Option<PackageManager> {
    if command_exists("pacman") {
        Some(PackageManager::Pacman)
    } else if command_exists("apt-get") && command_exists("dpkg-query") {
        Some(PackageManager::Apt)
    } else if command_exists("dnf") {
        Some(PackageManager::Dnf)
    } else {
        None
    }
}

fn detect_aur_helper() -> Option<String> {
    if command_exists("paru") {
        Some("paru".into())
    } else if command_exists("yay") {
        Some("yay".into())
    } else {
        None
    }
}

/// Runs a command via `crystal_sys::process::spawn`, captures stdout/stderr,
/// and reaps the child process.
fn run_capture(program: &str, args: &[&str]) -> io::Result<(i32, String, String)> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = crystal_sys::process::spawn(&mut cmd)?;
    let output = child.wait_with_output()?;
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    Ok((code, stdout, stderr))
}

fn updates_cache_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state.join("crystal/updates-check.cache"))
}

pub fn is_cache_fresh(checked_at: u64, now: u64) -> bool {
    checked_at > 0
        && checked_at <= now.saturating_add(60)
        && now.saturating_sub(checked_at) < UPDATES_CACHE_TTL_SECS
}

fn sanitize_field(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ")
}

pub fn save_updates_cache(path: &std::path::Path, snapshot: &UpdateSnapshot) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        crystal_sys::fs::create_dir_all(parent)?;
    }
    let mut body = format!(
        "v=1\nchecked_at={}\nmanager={}\naur_helper={}\nhas_flatpak={}\n",
        snapshot.checked_at.unwrap_or_else(now_unix_secs),
        snapshot.manager.map_or("none", PackageManager::as_id),
        snapshot.aur_helper.as_deref().unwrap_or(""),
        u8::from(snapshot.has_flatpak),
    );
    for item in &snapshot.pending {
        body.push_str(&format!(
            "u={}\t{}\t{}\t{}\n",
            item.source,
            sanitize_field(&item.name),
            sanitize_field(&item.current),
            sanitize_field(&item.available),
        ));
    }
    let tmp = path.with_extension("cache.tmp");
    crystal_sys::fs::write(&tmp, body)?;
    crystal_sys::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn load_updates_cache(path: &std::path::Path) -> Option<UpdateSnapshot> {
    let text = crystal_sys::fs::read_to_string(path).ok()?;
    let mut snap = UpdateSnapshot::default();
    let mut version_ok = false;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("u=") {
            let mut parts = rest.splitn(4, '\t');
            let (Some(src), Some(name), Some(current), Some(available)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let source = match src {
                "System" => "System",
                "AUR" => "AUR",
                "Flatpak" => "Flatpak",
                _ => continue,
            };
            snap.pending.push(PendingUpdate {
                name: name.to_owned(),
                current: current.to_owned(),
                available: available.to_owned(),
                source,
            });
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k {
            "v" => version_ok = v == "1",
            "checked_at" => snap.checked_at = v.parse().ok(),
            "manager" => snap.manager = PackageManager::from_id(v),
            "aur_helper" => snap.aur_helper = (!v.is_empty()).then(|| v.to_owned()),
            "has_flatpak" => snap.has_flatpak = v == "1",
            _ => {}
        }
    }
    (version_ok && snap.checked_at.is_some_and(|t| t > 0)).then_some(snap)
}

/// Lightweight one-shot check for pending updates only (skips enumerating
/// installed packages). Used by `--check-updates-notify` on login.
pub fn check_pending_snapshot() -> UpdateSnapshot {
    let manager = detect_manager();
    let aur_helper = if manager == Some(PackageManager::Pacman) {
        detect_aur_helper()
    } else {
        None
    };
    let has_flatpak = command_exists("flatpak");
    let mut pending = Vec::new();
    match manager {
        Some(PackageManager::Pacman) => {
            let res = if command_exists("checkupdates") {
                run_capture("checkupdates", &[])
            } else {
                run_capture("pacman", &["-Qu"])
            };
            if let Ok((0, out, _)) = res {
                pending.extend(parse_pacman_updates(&out, "System"));
            }
            if let Some(helper) = &aur_helper
                && let Ok((0, out, _)) = run_capture(helper, &["-Qua"])
            {
                pending.extend(parse_pacman_updates(&out, "AUR"));
            }
        }
        Some(PackageManager::Apt) => {
            if let Ok((0, out, _)) = run_capture("apt", &["list", "--upgradable"]) {
                pending.extend(parse_apt_updates(&out));
            }
        }
        Some(PackageManager::Dnf) => {
            if let Ok((100, out, _)) = run_capture("dnf", &["check-update", "-q"]) {
                pending.extend(parse_dnf_updates(&out));
            }
        }
        None => {}
    }
    if has_flatpak
        && let Ok((0, out, _)) = run_capture(
            "flatpak",
            &["remote-ls", "--updates", "--columns=name,version"],
        )
    {
        pending.extend(parse_flatpak_updates(&out));
    }
    pending.sort_by_key(|a| a.name.to_lowercase());
    UpdateSnapshot {
        manager,
        aur_helper,
        has_flatpak,
        pending,
        installed: Vec::new(),
        total_installed: 0,
        checked_at: Some(now_unix_secs()),
        error: None,
    }
}

/// Formats a notification `(summary, body)` for pending updates, or `None`
/// when the system is up to date.
pub fn format_update_notification(pending: &[PendingUpdate]) -> Option<(String, String)> {
    let count = pending.len();
    if count == 0 {
        return None;
    }
    let summary = format!(
        "{count} {} available",
        if count == 1 { "update" } else { "updates" }
    );
    let preview: Vec<&str> = pending.iter().take(3).map(|u| u.name.as_str()).collect();
    let list = if count > 3 {
        format!("{} and {} more", preview.join(", "), count - 3)
    } else {
        preview.join(", ")
    };
    let body = format!("{list}. Open Software Update in Refract to install.");
    Some((summary, body))
}

/// One-shot login runner: runs at most once per login session (guarded by
/// `$XDG_RUNTIME_DIR/crystal-update-check-done`), checks for pending updates,
/// caches the results for Refract, sends a desktop notification if any exist,
/// and returns immediately so the process exits and frees all memory.
pub fn run_login_update_check(automatic_updates: bool) -> io::Result<()> {
    if !automatic_updates {
        return Ok(());
    }
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        let marker = PathBuf::from(runtime_dir).join("crystal-update-check-done");
        match crystal_sys::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)
        {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
            Err(_) => {}
        }
    }
    let snapshot = check_pending_snapshot();
    if let Some(path) = updates_cache_path() {
        let _ = save_updates_cache(&path, &snapshot);
    }
    if let Some((summary, body)) = format_update_notification(&snapshot.pending) {
        let _ = crystal_ui::dbus::send_notification("crystal.refract", &summary, &body);
    }
    Ok(())
}

/// Populates only the fast local installed-packages list without making any
/// network calls.
fn collect_installed(
    cancel: &AtomicBool,
    manager: Option<PackageManager>,
    has_flatpak: bool,
) -> (Vec<InstalledPackage>, usize) {
    let mut installed = Vec::new();
    let mut total_installed = 0;
    if cancel.load(Ordering::Relaxed) {
        return (installed, total_installed);
    }
    match manager {
        Some(PackageManager::Pacman) => {
            let foreign_out = run_capture("pacman", &["-Qqm"])
                .map(|(_, out, _)| out)
                .unwrap_or_default();
            let foreign: HashSet<&str> = foreign_out.lines().collect();
            if let Ok((0, out, _)) = run_capture("pacman", &["-Qe"]) {
                installed.extend(parse_pacman_installed(&out, &foreign));
            }
            if let Ok((0, out, _)) = run_capture("pacman", &["-Qq"]) {
                total_installed = out.lines().filter(|l| !l.is_empty()).count();
            }
        }
        Some(PackageManager::Apt) => {
            if let Ok((0, out, _)) =
                run_capture("dpkg-query", &["-W", "-f=${Package}\t${Version}\n"])
            {
                let manual_out = run_capture("apt-mark", &["showmanual"])
                    .ok()
                    .filter(|(code, _, _)| *code == 0)
                    .map(|(_, out, _)| out);
                let manual: Option<HashSet<&str>> =
                    manual_out.as_deref().map(|s| s.lines().collect());
                total_installed = out.lines().filter(|l| !l.trim().is_empty()).count();
                installed.extend(
                    parse_tab_installed_filtered(&out, "System", manual.as_ref())
                        .take(MAX_OUTPUT_PACKAGES),
                );
            }
        }
        Some(PackageManager::Dnf) => {
            if let Ok((0, out, _)) =
                run_capture("rpm", &["-qa", "--qf", "%{NAME}\t%{VERSION}-%{RELEASE}\n"])
            {
                total_installed = out.lines().filter(|l| !l.trim().is_empty()).count();
                installed.extend(
                    parse_tab_installed_filtered(&out, "System", None).take(MAX_OUTPUT_PACKAGES),
                );
            }
        }
        None => {}
    }
    if has_flatpak
        && !cancel.load(Ordering::Relaxed)
        && let Ok((0, out, _)) = run_capture(
            "flatpak",
            &["list", "--app", "--columns=name,version,application"],
        )
    {
        let flatpaks = parse_flatpak_installed(&out);
        total_installed = total_installed.saturating_add(flatpaks.len());
        installed.extend(flatpaks);
    }
    installed.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    installed.truncate(MAX_OUTPUT_PACKAGES);
    installed.shrink_to_fit();
    (installed, total_installed)
}

fn collect_snapshot(cancel: &AtomicBool) -> UpdateSnapshot {
    let manager = detect_manager();
    let aur_helper = if manager == Some(PackageManager::Pacman) {
        detect_aur_helper()
    } else {
        None
    };
    let has_flatpak = command_exists("flatpak");
    let mut snapshot = UpdateSnapshot {
        manager,
        aur_helper: aur_helper.clone(),
        has_flatpak,
        ..Default::default()
    };

    if cancel.load(Ordering::Relaxed) {
        return snapshot;
    }

    let (installed, total_installed) = collect_installed(cancel, manager, has_flatpak);
    snapshot.installed = installed;
    snapshot.total_installed = total_installed;

    if !cancel.load(Ordering::Relaxed) {
        match manager {
            Some(PackageManager::Pacman) => {
                let updates_res = if command_exists("checkupdates") {
                    run_capture("checkupdates", &[])
                } else {
                    run_capture("pacman", &["-Qu"])
                };
                match updates_res {
                    Ok((0, out, _)) => {
                        snapshot
                            .pending
                            .extend(parse_pacman_updates(&out, "System"));
                    }
                    Ok((2, _, _)) => {} // checkupdates exit 2 means no updates
                    Ok((1, out, _)) if out.trim().is_empty() => {} // pacman -Qu exit 1 means no updates
                    Ok((_, _, err)) => {
                        let msg = err.lines().next().unwrap_or("").trim();
                        if !msg.is_empty() {
                            snapshot.error = Some(msg.to_owned());
                        }
                    }
                    Err(e) => snapshot.error = Some(e.to_string()),
                }
                if let Some(helper) = &aur_helper
                    && !cancel.load(Ordering::Relaxed)
                    && let Ok((0, out, _)) = run_capture(helper, &["-Qua"])
                {
                    snapshot.pending.extend(parse_pacman_updates(&out, "AUR"));
                }
            }
            Some(PackageManager::Apt) => {
                if let Ok((0, out, _)) = run_capture("apt", &["list", "--upgradable"]) {
                    snapshot.pending.extend(parse_apt_updates(&out));
                }
            }
            Some(PackageManager::Dnf) => {
                if let Ok((100, out, _)) = run_capture("dnf", &["check-update", "-q"]) {
                    snapshot.pending.extend(parse_dnf_updates(&out));
                }
            }
            None => {}
        }
    }

    if has_flatpak
        && !cancel.load(Ordering::Relaxed)
        && let Ok((0, out, _)) = run_capture(
            "flatpak",
            &["remote-ls", "--updates", "--columns=name,version"],
        )
    {
        snapshot.pending.extend(parse_flatpak_updates(&out));
    }

    snapshot.pending.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    snapshot.pending.shrink_to_fit();
    snapshot.checked_at = Some(now_unix_secs());
    snapshot
}

/// Runs a prepared `Command` via `crystal_sys::process::spawn`, optionally
/// writing one line to stdin (e.g. a `sudo -S` password) before closing it,
/// streams stdout lines into `progress` (throttled to avoid repaint storms),
/// captures stderr, and reaps the child process.
fn run_command_streaming(
    cmd: &mut Command,
    stdin_line: Option<&str>,
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> io::Result<(i32, String)> {
    cmd.stdin(if stdin_line.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = crystal_sys::process::spawn(cmd)?;
    if let Some(line) = stdin_line
        && let Some(mut stdin) = child.stdin.take()
    {
        use std::io::Write;
        let _ = stdin.write_all(line.as_bytes());
        let _ = stdin.write_all(b"\n");
        let _ = stdin.flush();
    }
    let stderr_handle = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut buf = String::new();
            let _ = io::Read::read_to_string(&mut stderr, &mut buf);
            buf
        })
    });
    if let Some(stdout) = child.stdout.take() {
        let reader = BufReader::new(stdout);
        let mut last_wake = Instant::now() - Duration::from_secs(1);
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(mut slot) = progress.lock() {
                *slot = Some(trimmed.chars().take(120).collect());
            }
            if last_wake.elapsed() >= Duration::from_millis(200) {
                waker.wake();
                last_wake = Instant::now();
            }
        }
    }
    let status = child.wait()?;
    let stderr = stderr_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    Ok((status.code().unwrap_or(-1), stderr))
}

fn run_streaming(
    program: &str,
    args: &[&str],
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> io::Result<(i32, String)> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    run_command_streaming(&mut cmd, None, progress, waker)
}

fn is_sudo_auth_error(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    !lower.contains("sudoers")
        && (lower.contains("incorrect password")
            || lower.contains("sorry, try again")
            || lower.contains("a password is required")
            || lower.contains("no password was provided")
            || lower.contains("authentication failure"))
}

fn is_polkit_auth_error(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    lower.contains("not authorized")
        || lower.contains("polkit")
        || lower.contains("authorization failed")
        || lower.contains("permission denied")
}

/// Runs a trusted root-owned command through the trusted system `sudo` binary
/// with `-S -k -p ''`, sanitized environment, and password piped over stdin.
fn run_sudo_streaming(
    program: &str,
    args: &[&str],
    password: &SecretString,
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> io::Result<(i32, String)> {
    let pw = password.as_str();
    if pw.contains(['\n', '\r']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "password contains a newline",
        ));
    }
    let sudo = resolve_trusted_binary("sudo")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "trusted sudo binary not found"))?;
    let target = resolve_trusted_binary(program).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("trusted {program} binary not found"),
        )
    })?;
    let mut cmd = Command::new(sudo);
    cmd.args(["-S", "-k", "-p", "", "--"])
        .arg(target)
        .args(args)
        .env_remove("SUDO_ASKPASS")
        .env_remove("SUDO_EDITOR")
        .env("LC_MESSAGES", "C");
    run_command_streaming(&mut cmd, Some(pw), progress, waker)
}

fn run_pkexec_streaming(
    program: &str,
    args: &[&str],
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> io::Result<(i32, String)> {
    let pkexec = resolve_trusted_binary("pkexec").ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "trusted pkexec binary not found")
    })?;
    let target = resolve_trusted_binary(program).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("trusted {program} binary not found"),
        )
    })?;
    let mut cmd = Command::new(pkexec);
    cmd.arg("--disable-internal-agent")
        .arg(target)
        .args(args)
        .env("LC_MESSAGES", "C");
    run_command_streaming(&mut cmd, None, progress, waker)
}

#[allow(clippy::too_many_arguments)]
fn execute_updates(
    manager: Option<PackageManager>,
    aur_helper: Option<&str>,
    has_system: bool,
    has_aur: bool,
    has_flatpak: bool,
    count: usize,
    password: Option<SecretString>,
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> ExecOutcome {
    // AUR helpers (paru/yay) cannot run under sudo/root; use Onyx directly.
    if has_aur {
        drop(password);
        return ExecOutcome::Done(launch_terminal_update(manager, aur_helper, has_flatpak));
    }

    let mut messages = Vec::new();
    if has_system {
        let cmd: Option<(&str, &[&str])> = match manager {
            Some(PackageManager::Pacman) => Some(("pacman", &["-Syu", "--noconfirm"])),
            Some(PackageManager::Apt) => Some(("apt-get", &["upgrade", "-y"])),
            Some(PackageManager::Dnf) => Some(("dnf", &["upgrade", "-y"])),
            None => None,
        };
        if let Some((prog, args)) = cmd {
            if let Some(pw) = password.as_ref()
                && has_sudo()
            {
                if let Ok(mut slot) = progress.lock() {
                    *slot = Some("Installing system updates…".into());
                }
                waker.wake();
                match run_sudo_streaming(prog, args, pw, progress, waker) {
                    Ok((0, _)) => messages.push("System packages updated.".into()),
                    Ok((_, stderr)) if is_sudo_auth_error(&stderr) => {
                        return ExecOutcome::NeedsAuth(AuthRetry::Update {
                            count,
                            error: Some("Incorrect password. Please try again.".into()),
                        });
                    }
                    Ok((code, stderr)) => {
                        let detail = stderr.lines().last().unwrap_or("").trim();
                        return ExecOutcome::Done(if detail.is_empty() {
                            format!("System update failed (exit {code}).")
                        } else {
                            format!("System update failed: {detail}")
                        });
                    }
                    Err(error) => {
                        return ExecOutcome::Done(format!("Could not start sudo: {error}"));
                    }
                }
            } else if resolve_trusted_binary("pkexec").is_some() {
                if let Ok(mut slot) = progress.lock() {
                    *slot = Some("Waiting for administrator authorization…".into());
                }
                waker.wake();
                match run_pkexec_streaming(prog, args, progress, waker) {
                    Ok((0, _)) => messages.push("System packages updated.".into()),
                    Ok((126 | 127, stderr)) => {
                        let lower = stderr.to_lowercase();
                        if lower.contains("dismissed") || lower.contains("cancelled") {
                            return ExecOutcome::Done("Update cancelled.".into());
                        }
                        // No graphical polkit agent answered — hand off to Onyx.
                        return ExecOutcome::Done(launch_terminal_update(
                            manager,
                            aur_helper,
                            has_flatpak,
                        ));
                    }
                    Ok((code, stderr)) => {
                        let detail = stderr.lines().last().unwrap_or("").trim();
                        return ExecOutcome::Done(if detail.is_empty() {
                            format!("System update failed (exit {code}).")
                        } else {
                            format!("System update failed: {detail}")
                        });
                    }
                    Err(error) => {
                        return ExecOutcome::Done(format!("Could not start pkexec: {error}"));
                    }
                }
            } else {
                return ExecOutcome::Done(launch_terminal_update(manager, aur_helper, has_flatpak));
            }
        }
    }

    if has_flatpak {
        if let Ok(mut slot) = progress.lock() {
            *slot = Some("Updating Flatpak apps…".into());
        }
        waker.wake();
        let flatpak_args = ["update", "-y", "--noninteractive"];
        let res = if !has_system
            && let Some(pw) = password.as_ref()
            && has_sudo()
        {
            run_sudo_streaming("flatpak", &flatpak_args, pw, progress, waker)
        } else {
            run_streaming("flatpak", &flatpak_args, progress, waker)
        };
        match res {
            Ok((0, _)) => messages.push("Flatpak apps updated.".into()),
            Ok((_, stderr)) if password.is_some() && is_sudo_auth_error(&stderr) => {
                return ExecOutcome::NeedsAuth(AuthRetry::Update {
                    count,
                    error: Some("Incorrect password. Please try again.".into()),
                });
            }
            Ok((_, stderr)) if is_polkit_auth_error(&stderr) && has_sudo() => {
                if let Some(pw) = password.as_ref() {
                    match run_sudo_streaming("flatpak", &flatpak_args, pw, progress, waker) {
                        Ok((0, _)) => messages.push("Flatpak apps updated.".into()),
                        Ok((code, err)) => {
                            let detail = err.lines().last().unwrap_or("").trim();
                            messages.push(if detail.is_empty() {
                                format!("Flatpak update failed (exit {code}).")
                            } else {
                                format!("Flatpak update failed: {detail}")
                            });
                        }
                        Err(error) => messages.push(format!("Flatpak update failed: {error}")),
                    }
                } else {
                    return ExecOutcome::NeedsAuth(AuthRetry::Update { count, error: None });
                }
            }
            Ok((code, stderr)) => {
                let detail = stderr.lines().last().unwrap_or("").trim();
                messages.push(if detail.is_empty() {
                    format!("Flatpak update failed (exit {code}).")
                } else {
                    format!("Flatpak update failed: {detail}")
                });
            }
            Err(error) => messages.push(format!("Flatpak update failed: {error}")),
        }
    }

    ExecOutcome::Done(if messages.is_empty() {
        "Nothing to update.".into()
    } else {
        messages.join(" ")
    })
}

fn launch_terminal_update(
    manager: Option<PackageManager>,
    aur_helper: Option<&str>,
    has_flatpak: bool,
) -> String {
    let Some(script) = terminal_update_command(manager, aur_helper, has_flatpak) else {
        return "No supported package manager found.".into();
    };
    let full = format!("{script}; echo; printf 'Done. Press Enter to close… '; read _");
    let onyx = sibling_or_path("crystal-onyx");
    let mut cmd = Command::new(onyx);
    cmd.args(["--command", &full]);
    match crystal_sys::process::spawn(&mut cmd) {
        Ok(mut child) => {
            let _ = child.wait();
            "Update terminal closed. Refreshed package status.".into()
        }
        Err(error) => format!("Could not open Onyx terminal: {error}"),
    }
}

fn sibling_or_path(program: &str) -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        let sibling = exe.with_file_name(program);
        if crystal_sys::fs::metadata(&sibling).is_ok_and(|m| m.is_file()) {
            return sibling;
        }
    }
    PathBuf::from(program)
}

/// Builds the interactive shell command for updating in Onyx.
pub fn terminal_update_command(
    manager: Option<PackageManager>,
    aur_helper: Option<&str>,
    has_flatpak: bool,
) -> Option<String> {
    let mut parts = Vec::new();
    match manager {
        Some(PackageManager::Pacman) => {
            if let Some(helper) = aur_helper {
                parts.push(format!("{helper} -Syu"));
            } else {
                parts.push("sudo pacman -Syu".into());
            }
        }
        Some(PackageManager::Apt) => parts.push("sudo apt update && sudo apt upgrade".into()),
        Some(PackageManager::Dnf) => parts.push("sudo dnf upgrade".into()),
        None => {}
    }
    if has_flatpak {
        parts.push("flatpak update".into());
    }
    (!parts.is_empty()).then(|| parts.join(" && "))
}

/// Returns `true` when `id` is a safe package name or Flatpak application ID.
pub fn is_valid_package_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && !id.starts_with(['-', '.'])
        && !id.contains("..")
        && id.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'+' | b'-' | b':' | b'@')
        })
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Builds the interactive shell command for uninstalling one package in Onyx.
pub fn terminal_uninstall_command(
    manager: Option<PackageManager>,
    id: &str,
    source: &str,
) -> Option<String> {
    if !is_valid_package_id(id) {
        return None;
    }
    let quoted = shell_quote(id);
    if source == "Flatpak" {
        return Some(format!("flatpak uninstall {quoted}"));
    }
    match manager {
        Some(PackageManager::Pacman) => Some(format!("sudo pacman -Rs {quoted}")),
        Some(PackageManager::Apt) => Some(format!("sudo apt remove {quoted}")),
        Some(PackageManager::Dnf) => Some(format!("sudo dnf remove {quoted}")),
        None => None,
    }
}

fn launch_terminal_uninstall(
    manager: Option<PackageManager>,
    name: &str,
    id: &str,
    source: &str,
) -> String {
    let Some(script) = terminal_uninstall_command(manager, id, source) else {
        return "No supported package manager found.".into();
    };
    let full = format!("{script}; echo; printf 'Done. Press Enter to close… '; read _");
    let onyx = sibling_or_path("crystal-onyx");
    let mut cmd = Command::new(onyx);
    cmd.args(["--command", &full]);
    match crystal_sys::process::spawn(&mut cmd) {
        Ok(mut child) => {
            let _ = child.wait();
            format!("Uninstall terminal closed for {name}. Refreshed package status.")
        }
        Err(error) => format!("Could not open Onyx terminal: {error}"),
    }
}

fn execute_uninstall(
    manager: Option<PackageManager>,
    name: &str,
    id: &str,
    source: &'static str,
    password: Option<SecretString>,
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> ExecOutcome {
    if !is_valid_package_id(id) {
        return ExecOutcome::Done(format!("Invalid package identifier: {id}"));
    }

    if source == "Flatpak" {
        if let Ok(mut slot) = progress.lock() {
            *slot = Some(format!("Uninstalling {name}…"));
        }
        waker.wake();
        let flatpak_args = ["uninstall", "-y", "--noninteractive", "--", id];
        let res = if let Some(pw) = password.as_ref()
            && has_sudo()
        {
            run_sudo_streaming("flatpak", &flatpak_args, pw, progress, waker)
        } else {
            run_streaming("flatpak", &flatpak_args, progress, waker)
        };
        return match res {
            Ok((0, _)) => ExecOutcome::Done(format!("Uninstalled {name}.")),
            Ok((_, stderr)) if password.is_some() && is_sudo_auth_error(&stderr) => {
                ExecOutcome::NeedsAuth(AuthRetry::Uninstall {
                    name: name.to_owned(),
                    id: id.to_owned(),
                    source,
                    error: Some("Incorrect password. Please try again.".into()),
                })
            }
            Ok((_, stderr))
                if password.is_none() && is_polkit_auth_error(&stderr) && has_sudo() =>
            {
                ExecOutcome::NeedsAuth(AuthRetry::Uninstall {
                    name: name.to_owned(),
                    id: id.to_owned(),
                    source,
                    error: None,
                })
            }
            Ok((code, stderr)) => {
                let lower = stderr.to_lowercase();
                if lower.contains("dismissed") || lower.contains("cancelled") {
                    return ExecOutcome::Done("Uninstall cancelled.".into());
                }
                let detail = stderr.lines().last().unwrap_or("").trim();
                ExecOutcome::Done(if detail.is_empty() {
                    format!("Failed to uninstall {name} (exit {code}).")
                } else {
                    format!("Failed to uninstall {name}: {detail}")
                })
            }
            Err(error) => ExecOutcome::Done(format!("Failed to uninstall {name}: {error}")),
        };
    }

    let cmd: Option<(&str, Vec<&str>)> = match manager {
        Some(PackageManager::Pacman) => Some(("pacman", vec!["-Rs", "--noconfirm", "--", id])),
        Some(PackageManager::Apt) => Some(("apt-get", vec!["remove", "-y", "--", id])),
        Some(PackageManager::Dnf) => Some(("dnf", vec!["remove", "-y", "--", id])),
        None => None,
    };
    let Some((prog, args)) = cmd else {
        return ExecOutcome::Done("No supported package manager found.".into());
    };

    if let Some(pw) = password.as_ref()
        && has_sudo()
    {
        if let Ok(mut slot) = progress.lock() {
            *slot = Some(format!("Uninstalling {name}…"));
        }
        waker.wake();
        match run_sudo_streaming(prog, &args, pw, progress, waker) {
            Ok((0, _)) => ExecOutcome::Done(format!("Uninstalled {name}.")),
            Ok((_, stderr)) if is_sudo_auth_error(&stderr) => {
                ExecOutcome::NeedsAuth(AuthRetry::Uninstall {
                    name: name.to_owned(),
                    id: id.to_owned(),
                    source,
                    error: Some("Incorrect password. Please try again.".into()),
                })
            }
            Ok((code, stderr)) => {
                let detail = stderr.lines().last().unwrap_or("").trim();
                ExecOutcome::Done(if detail.is_empty() {
                    format!("Failed to uninstall {name} (exit {code}).")
                } else {
                    format!("Failed to uninstall {name}: {detail}")
                })
            }
            Err(error) => ExecOutcome::Done(format!("Could not start sudo: {error}")),
        }
    } else if resolve_trusted_binary("pkexec").is_some() {
        if let Ok(mut slot) = progress.lock() {
            *slot = Some("Waiting for administrator authorization…".into());
        }
        waker.wake();
        match run_pkexec_streaming(prog, &args, progress, waker) {
            Ok((0, _)) => ExecOutcome::Done(format!("Uninstalled {name}.")),
            Ok((126 | 127, stderr)) => {
                let lower = stderr.to_lowercase();
                if lower.contains("dismissed") || lower.contains("cancelled") {
                    return ExecOutcome::Done("Uninstall cancelled.".into());
                }
                ExecOutcome::Done(launch_terminal_uninstall(manager, name, id, source))
            }
            Ok((code, stderr)) => {
                let detail = stderr.lines().last().unwrap_or("").trim();
                ExecOutcome::Done(if detail.is_empty() {
                    format!("Failed to uninstall {name} (exit {code}).")
                } else {
                    format!("Failed to uninstall {name}: {detail}")
                })
            }
            Err(error) => ExecOutcome::Done(format!("Could not start pkexec: {error}")),
        }
    } else {
        ExecOutcome::Done(launch_terminal_uninstall(manager, name, id, source))
    }
}

/// Parses `pacman -Qe` lines (`name version`), tagging foreign packages as AUR.
pub fn parse_pacman_installed(output: &str, foreign: &HashSet<&str>) -> Vec<InstalledPackage> {
    output
        .lines()
        .filter_map(|line| {
            let (name, version) = line.split_once(' ')?;
            let name = name.trim();
            let version = version.trim();
            if name.is_empty() {
                return None;
            }
            Some(InstalledPackage {
                name: name.to_owned(),
                id: String::new(),
                version: version.to_owned(),
                source: if foreign.contains(name) {
                    "AUR"
                } else {
                    "System"
                },
            })
        })
        .take(MAX_OUTPUT_PACKAGES)
        .collect()
}

/// Parses `checkupdates`, `pacman -Qu`, and `paru -Qua` lines (`name old -> new`).
pub fn parse_pacman_updates(output: &str, source: &'static str) -> Vec<PendingUpdate> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let name = parts.next()?;
            let current = parts.next()?;
            let arrow = parts.next()?;
            let available = parts.next()?;
            if arrow != "->" {
                return None;
            }
            Some(PendingUpdate {
                name: name.to_owned(),
                current: current.to_owned(),
                available: available.to_owned(),
                source,
            })
        })
        .collect()
}

/// Parses `name\tversion` output from `dpkg-query` or `rpm`, optionally
/// filtering to a set of package names before allocating.
fn parse_tab_installed_filtered<'a>(
    output: &'a str,
    source: &'static str,
    allow: Option<&'a HashSet<&'a str>>,
) -> impl Iterator<Item = InstalledPackage> + 'a {
    output.lines().filter_map(move |line| {
        let mut parts = line.splitn(2, '\t');
        let name = parts.next()?.trim();
        let version = parts.next().unwrap_or("").trim();
        if name.is_empty() || allow.is_some_and(|set| !set.contains(name)) {
            return None;
        }
        Some(InstalledPackage {
            name: name.to_owned(),
            id: String::new(),
            version: version.to_owned(),
            source,
        })
    })
}

/// Parses `flatpak list --app --columns=name,version,application` lines.
pub fn parse_flatpak_installed(output: &str) -> Vec<InstalledPackage> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\t');
            let name = parts.next()?.trim();
            let version = parts.next().unwrap_or("").trim();
            let app_id = parts.next().unwrap_or("").trim();
            if name.is_empty() {
                return None;
            }
            let id = if app_id.is_empty() || app_id == name {
                String::new()
            } else {
                app_id.to_owned()
            };
            Some(InstalledPackage {
                name: name.to_owned(),
                id,
                version: version.to_owned(),
                source: "Flatpak",
            })
        })
        .collect()
}

/// Parses `apt list --upgradable` lines:
/// `pkg/suite new_ver arch [upgradable from: old_ver]`.
pub fn parse_apt_updates(output: &str) -> Vec<PendingUpdate> {
    output
        .lines()
        .filter_map(|line| {
            let (name, rest) = line.split_once('/')?;
            let mut parts = rest.split_whitespace();
            let _suite = parts.next()?;
            let available = parts.next()?;
            let current = line
                .split("upgradable from: ")
                .nth(1)
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or("installed");
            Some(PendingUpdate {
                name: name.trim().to_owned(),
                current: current.trim().to_owned(),
                available: available.trim().to_owned(),
                source: "System",
            })
        })
        .collect()
}

/// Parses `dnf check-update -q` lines (`pkg.arch version repo`).
pub fn parse_dnf_updates(output: &str) -> Vec<PendingUpdate> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let raw_name = parts.next()?;
            let available = parts.next()?;
            let _repo = parts.next()?;
            let name = raw_name.rsplit_once('.').map_or(raw_name, |(base, _)| base);
            Some(PendingUpdate {
                name: name.to_owned(),
                current: "installed".into(),
                available: available.to_owned(),
                source: "System",
            })
        })
        .collect()
}

/// Parses `flatpak remote-ls --updates --columns=name,version` lines.
pub fn parse_flatpak_updates(output: &str) -> Vec<PendingUpdate> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(2, '\t');
            let name = parts.next()?.trim();
            let available = parts.next().unwrap_or("").trim();
            if name.is_empty() {
                return None;
            }
            Some(PendingUpdate {
                name: name.to_owned(),
                current: "installed".into(),
                available: if available.is_empty() {
                    "update".into()
                } else {
                    available.to_owned()
                },
                source: "Flatpak",
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pacman_installed_and_updates() {
        let foreign = HashSet::from(["paru-bin"]);
        let installed = parse_pacman_installed("firefox 132.0-1\nparu-bin 2.0.4-1\n", &foreign);
        assert_eq!(installed.len(), 2);
        assert_eq!(installed[0].source, "System");
        assert_eq!(installed[1].source, "AUR");

        let updates = parse_pacman_updates("linux 6.11.5-1 -> 6.11.6-1\n", "System");
        assert_eq!(
            updates,
            vec![PendingUpdate {
                name: "linux".into(),
                current: "6.11.5-1".into(),
                available: "6.11.6-1".into(),
                source: "System",
            }]
        );
    }

    #[test]
    fn parses_apt_dnf_and_flatpak_updates() {
        let apt = parse_apt_updates(
            "Listing...\ncurl/noble-updates 8.5.0-2ubuntu10.6 amd64 [upgradable from: 8.5.0-2ubuntu10.5]\n",
        );
        assert_eq!(apt.len(), 1);
        assert_eq!(apt[0].name, "curl");
        assert_eq!(apt[0].current, "8.5.0-2ubuntu10.5");
        assert_eq!(apt[0].available, "8.5.0-2ubuntu10.6");

        let dnf = parse_dnf_updates("mesa-dri-drivers.x86_64 24.2.5-1.fc41 updates\n");
        assert_eq!(dnf.len(), 1);
        assert_eq!(dnf[0].name, "mesa-dri-drivers");
        assert_eq!(dnf[0].available, "24.2.5-1.fc41");

        let fp = parse_flatpak_updates("Firefox\t160.0.2\n");
        assert_eq!(fp.len(), 1);
        assert_eq!(fp[0].name, "Firefox");
        assert_eq!(fp[0].available, "160.0.2");
        assert_eq!(fp[0].source, "Flatpak");
    }

    #[test]
    fn builds_terminal_update_commands() {
        assert_eq!(
            terminal_update_command(Some(PackageManager::Pacman), Some("paru"), true).as_deref(),
            Some("paru -Syu && flatpak update")
        );
        assert_eq!(
            terminal_update_command(Some(PackageManager::Pacman), None, false).as_deref(),
            Some("sudo pacman -Syu")
        );
        assert_eq!(
            terminal_update_command(Some(PackageManager::Apt), None, false).as_deref(),
            Some("sudo apt update && sudo apt upgrade")
        );
    }

    #[test]
    fn parses_flatpak_installed_and_builds_uninstall_commands() {
        let fp = parse_flatpak_installed("Firefox\t160.0.2\torg.mozilla.firefox\n");
        assert_eq!(
            fp,
            vec![InstalledPackage {
                name: "Firefox".into(),
                id: "org.mozilla.firefox".into(),
                version: "160.0.2".into(),
                source: "Flatpak",
            }]
        );

        assert_eq!(
            terminal_uninstall_command(Some(PackageManager::Pacman), "firefox", "System")
                .as_deref(),
            Some("sudo pacman -Rs 'firefox'")
        );
        assert_eq!(
            terminal_uninstall_command(Some(PackageManager::Pacman), "paru-bin", "AUR").as_deref(),
            Some("sudo pacman -Rs 'paru-bin'")
        );
        assert_eq!(
            terminal_uninstall_command(Some(PackageManager::Apt), "curl", "System").as_deref(),
            Some("sudo apt remove 'curl'")
        );
        assert_eq!(
            terminal_uninstall_command(Some(PackageManager::Dnf), "htop", "System").as_deref(),
            Some("sudo dnf remove 'htop'")
        );
        assert_eq!(
            terminal_uninstall_command(None, "org.mozilla.firefox", "Flatpak").as_deref(),
            Some("flatpak uninstall 'org.mozilla.firefox'")
        );
        assert_eq!(
            terminal_uninstall_command(Some(PackageManager::Pacman), "--bad", "System"),
            None
        );
        assert_eq!(
            terminal_uninstall_command(Some(PackageManager::Pacman), "foo; rm -rf /", "System"),
            None
        );
    }

    #[test]
    fn classifies_sudo_and_polkit_auth_errors() {
        assert!(is_sudo_auth_error(
            "Sorry, try again.\nsudo: 1 incorrect password attempt\n"
        ));
        assert!(is_sudo_auth_error("sudo: a password is required\n"));
        assert!(!is_sudo_auth_error("user is not in the sudoers file.\n"));
        assert!(!is_sudo_auth_error(
            "error: failed to prepare transaction (could not satisfy dependencies)\n"
        ));
        assert!(is_polkit_auth_error(
            "Error: Not authorized to perform this action\n"
        ));
        assert!(!is_polkit_auth_error("error: No installed refs found\n"));
    }

    #[test]
    fn validates_package_ids_and_redacts_secrets() {
        assert!(is_valid_package_id("firefox"));
        assert!(is_valid_package_id("org.mozilla.firefox"));
        assert!(is_valid_package_id("libc6:amd64"));
        assert!(is_valid_package_id("g++"));
        assert!(!is_valid_package_id(""));
        assert!(!is_valid_package_id("-rf"));
        assert!(!is_valid_package_id(".hidden"));
        assert!(!is_valid_package_id("a..b"));
        assert!(!is_valid_package_id("foo/bar"));
        assert!(!is_valid_package_id("foo bar"));

        let secret = SecretString::new("hunter2".into());
        assert_eq!(format!("{secret:?}"), "SecretString([redacted])");

        // Temp files owned by the current non-root user must never pass as trusted binaries.
        let tmp =
            std::env::temp_dir().join(format!("crystal-refract-fake-sudo-{}", std::process::id()));
        let _ = std::fs::write(&tmp, "#!/bin/sh\n");
        assert!(!is_trusted_executable(&tmp));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn formats_login_update_notification() {
        assert_eq!(format_update_notification(&[]), None);
        let one = vec![PendingUpdate {
            name: "firefox".into(),
            current: "131.0".into(),
            available: "132.0".into(),
            source: "System",
        }];
        let (summary, body) = format_update_notification(&one).unwrap();
        assert_eq!(summary, "1 update available");
        assert!(body.starts_with("firefox."));

        let many: Vec<PendingUpdate> = ["a", "b", "c", "d", "e"]
            .into_iter()
            .map(|n| PendingUpdate {
                name: n.into(),
                current: "1".into(),
                available: "2".into(),
                source: "System",
            })
            .collect();
        let (summary, body) = format_update_notification(&many).unwrap();
        assert_eq!(summary, "5 updates available");
        assert!(body.starts_with("a, b, c and 2 more."));
    }

    #[test]
    fn updates_cache_round_trips_and_checks_freshness() {
        let root = std::env::temp_dir().join(format!(
            "crystal-refract-updates-cache-{}",
            std::process::id()
        ));
        let _ = crystal_sys::fs::remove_dir_all(&root);
        let path = root.join("updates-check.cache");
        let sample = UpdateSnapshot {
            manager: Some(PackageManager::Pacman),
            aur_helper: Some("paru".into()),
            has_flatpak: true,
            pending: vec![
                PendingUpdate {
                    name: "linux".into(),
                    current: "6.11.5-1".into(),
                    available: "6.11.6-1".into(),
                    source: "System",
                },
                PendingUpdate {
                    name: "Firefox".into(),
                    current: "installed".into(),
                    available: "160.0.2".into(),
                    source: "Flatpak",
                },
            ],
            installed: Vec::new(),
            total_installed: 0,
            checked_at: Some(1_700_000_000),
            error: None,
        };
        save_updates_cache(&path, &sample).unwrap();
        assert_eq!(load_updates_cache(&path), Some(sample));
        assert!(is_cache_fresh(1_700_000_000, 1_700_003_600));
        assert!(!is_cache_fresh(1_700_000_000, 1_700_007_200));
        assert!(!is_cache_fresh(1_700_000_500, 1_700_000_000));
        crystal_sys::fs::remove_dir_all(&root).unwrap();
    }
}
