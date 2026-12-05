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
use std::fmt::Write as _;
use std::io::{self, BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Least time between progress wakes while a command streams output, so a
/// chatty package manager cannot cause a repaint storm.
const PROGRESS_WAKE_INTERVAL: Duration = Duration::from_millis(200);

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

/// Where a package or update comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageSource {
    System,
    Aur,
    Flatpak,
}

impl PackageSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Aur => "AUR",
            Self::Flatpak => "Flatpak",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "System" => Some(Self::System),
            "AUR" => Some(Self::Aur),
            "Flatpak" => Some(Self::Flatpak),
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
    pub source: PackageSource,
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
    pub source: PackageSource,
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
        self.pending
            .iter()
            .any(|u| u.source == PackageSource::System)
    }

    pub fn has_aur_updates(&self) -> bool {
        self.pending.iter().any(|u| u.source == PackageSource::Aur)
    }

    pub fn has_flatpak_updates(&self) -> bool {
        self.pending
            .iter()
            .any(|u| u.source == PackageSource::Flatpak)
    }

    pub fn installed_source_counts(&self) -> (usize, usize, usize) {
        let (mut system, mut aur, mut flatpak) = (0, 0, 0);
        for pkg in &self.installed {
            match pkg.source {
                PackageSource::System => system += 1,
                PackageSource::Aur => aur += 1,
                PackageSource::Flatpak => flatpak += 1,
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

use crate::admin::{self, Outcome};
#[cfg(test)]
use crate::admin::{SecretString, is_trusted_executable};

struct WorkerOutput {
    snapshot: Option<UpdateSnapshot>,
    installed_only: Option<(Vec<InstalledPackage>, usize)>,
    status: Option<String>,
}

/// Live software-update state held only while the Software Update page is open.
pub struct Updates {
    pub snapshot: UpdateSnapshot,
    pub activity: Activity,
    /// Latest progress line from a running update (e.g. `"upgrading linux…"`).
    pub current_progress: Option<String>,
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

    /// Runs system updates through Crystal's root helper (Polkit asks for an
    /// administrator) and Flatpak updates directly; AUR updates, or a system
    /// without the helper, go to an Onyx terminal.
    pub fn run_updates(&mut self) {
        self.start_job(
            Job::Install {
                manager: self.snapshot.manager,
                aur_helper: self.snapshot.aur_helper.clone(),
                has_system: self.snapshot.has_system_updates(),
                has_aur: self.snapshot.has_aur_updates(),
                has_flatpak: self.snapshot.has_flatpak_updates(),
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

    /// Uninstalls one installed package (through Crystal's root helper) or
    /// Flatpak app (`flatpak`, which asks Polkit itself for system apps), and
    /// rescans once finished.
    pub fn uninstall_package(&mut self, name: String, id: String, source: PackageSource) {
        self.start_job(
            Job::Uninstall {
                manager: self.snapshot.manager,
                name,
                id,
                source,
            },
            Activity::Uninstalling,
        );
    }

    fn start_job(&mut self, job: Job, activity: Activity) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.current_progress = None;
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
                        }
                    }
                    Job::Install {
                        manager,
                        aur_helper,
                        has_system,
                        has_aur,
                        has_flatpak,
                    } => {
                        let status = execute_updates(
                            manager,
                            aur_helper.as_deref(),
                            has_system,
                            has_aur,
                            has_flatpak,
                            &progress,
                            &waker,
                        );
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
                        }
                    }
                    Job::Uninstall {
                        manager,
                        name,
                        id,
                        source,
                    } => {
                        let status =
                            execute_uninstall(manager, &name, &id, source, &progress, &waker);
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
        source: PackageSource,
    },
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
        let _ = writeln!(
            body,
            "u={}\t{}\t{}\t{}",
            item.source.label(),
            sanitize_field(&item.name),
            sanitize_field(&item.current),
            sanitize_field(&item.available),
        );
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
            let Some(source) = PackageSource::from_label(src) else {
                continue;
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
                pending.extend(parse_pacman_updates(&out, PackageSource::System));
            }
            if let Some(helper) = &aur_helper
                && let Ok((0, out, _)) = run_capture(helper, &["-Qua"])
            {
                pending.extend(parse_pacman_updates(&out, PackageSource::Aur));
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
pub fn run_login_update_check(automatic_updates: bool) {
    if !automatic_updates {
        return;
    }
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        let marker = PathBuf::from(runtime_dir).join("crystal-update-check-done");
        let marked = crystal_sys::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker);
        if marked.is_err_and(|e| e.kind() == io::ErrorKind::AlreadyExists) {
            return;
        }
    }
    let snapshot = check_pending_snapshot();
    if let Some(path) = updates_cache_path() {
        let _ = save_updates_cache(&path, &snapshot);
    }
    if let Some((summary, body)) = format_update_notification(&snapshot.pending) {
        let _ = crystal_ui::dbus::send_notification("crystal.refract", &summary, &body);
    }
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
                    parse_tab_installed_filtered(&out, PackageSource::System, manual.as_ref())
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
                    parse_tab_installed_filtered(&out, PackageSource::System, None)
                        .take(MAX_OUTPUT_PACKAGES),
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
                            .extend(parse_pacman_updates(&out, PackageSource::System));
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
                    snapshot
                        .pending
                        .extend(parse_pacman_updates(&out, PackageSource::Aur));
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
        let mut last_wake: Option<Instant> = None;
        for line in reader.lines().map_while(Result::ok) {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Ok(mut slot) = progress.lock() {
                *slot = Some(trimmed.chars().take(120).collect());
            }
            if last_wake.is_none_or(|woke| woke.elapsed() >= PROGRESS_WAKE_INTERVAL) {
                waker.wake();
                last_wake = Some(Instant::now());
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

/// Runs a helper action as root (Polkit asks for an administrator),
/// streaming its output into `progress`.
fn run_elevated_streaming(
    action: &str,
    args: &[&str],
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> io::Result<Outcome> {
    let mut cmd = admin::elevated(action, args)?;
    let (code, stderr) = run_command_streaming(&mut cmd, None, progress, waker)?;
    Ok(Outcome::from_exit(code, &stderr))
}

/// One finished step's message: `done` on success, nothing when the
/// authentication dialog was dismissed, else `failed` and the reason.
fn step_message(result: io::Result<Outcome>, done: &str, failed: &str) -> Option<String> {
    match result {
        Ok(Outcome::Done) => Some(done.to_owned()),
        Ok(Outcome::Cancelled) => None,
        Ok(Outcome::Failed(reason)) => Some(format!("{failed}: {reason}")),
        Err(error) => Some(format!("{failed}: {error}")),
    }
}

fn flatpak_message(result: io::Result<(i32, String)>, done: &str, failed: &str) -> String {
    match result {
        Ok((0, _)) => done.to_owned(),
        Ok((code, stderr)) => {
            let detail = stderr.lines().last().unwrap_or("").trim();
            if detail.is_empty() {
                format!("{failed} (exit {code}).")
            } else {
                format!("{failed}: {detail}")
            }
        }
        Err(error) => format!("{failed}: {error}"),
    }
}

fn execute_updates(
    manager: Option<PackageManager>,
    aur_helper: Option<&str>,
    has_system: bool,
    has_aur: bool,
    has_flatpak: bool,
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> String {
    // AUR helpers (paru/yay) cannot run as root, and without the helper
    // there is no Polkit action: both go to an Onyx terminal.
    if has_aur || (has_system && manager.is_some() && !admin::can_elevate()) {
        return launch_terminal_update(manager, aur_helper, has_flatpak);
    }
    let mut messages = Vec::new();
    if has_system && manager.is_some() {
        if let Ok(mut slot) = progress.lock() {
            *slot = Some("Waiting for administrator authorization…".into());
        }
        waker.wake();
        match step_message(
            run_elevated_streaming("system-upgrade", &[], progress, waker),
            "System packages updated.",
            "System update failed",
        ) {
            Some(message) => messages.push(message),
            None => return "Update cancelled.".into(),
        }
    }
    if has_flatpak {
        if let Ok(mut slot) = progress.lock() {
            *slot = Some("Updating Flatpak apps…".into());
        }
        waker.wake();
        // flatpak asks Polkit itself for system-wide apps.
        messages.push(flatpak_message(
            run_streaming(
                "flatpak",
                &["update", "-y", "--noninteractive"],
                progress,
                waker,
            ),
            "Flatpak apps updated.",
            "Flatpak update failed",
        ));
    }
    if messages.is_empty() {
        "Nothing to update.".into()
    } else {
        messages.join(" ")
    }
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
    source: PackageSource,
) -> Option<String> {
    if !is_valid_package_id(id) {
        return None;
    }
    let quoted = shell_quote(id);
    if source == PackageSource::Flatpak {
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
    source: PackageSource,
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
    source: PackageSource,
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> String {
    if !is_valid_package_id(id) {
        return format!("Invalid package identifier: {id}");
    }
    if let Ok(mut slot) = progress.lock() {
        *slot = Some(format!("Uninstalling {name}…"));
    }
    waker.wake();
    let done = format!("Uninstalled {name}.");
    let failed = format!("Failed to uninstall {name}");
    if source == PackageSource::Flatpak {
        let result = run_streaming(
            "flatpak",
            &["uninstall", "-y", "--noninteractive", "--", id],
            progress,
            waker,
        );
        if let Ok((_, stderr)) = &result {
            let lower = stderr.to_lowercase();
            if lower.contains("dismissed") || lower.contains("cancelled") {
                return "Uninstall cancelled.".into();
            }
        }
        return flatpak_message(result, &done, &failed);
    }
    if manager.is_none() {
        return "No supported package manager found.".into();
    }
    if !admin::can_elevate() {
        return launch_terminal_uninstall(manager, name, id, source);
    }
    step_message(
        run_elevated_streaming("remove-package", &[id], progress, waker),
        &done,
        &failed,
    )
    .unwrap_or_else(|| "Uninstall cancelled.".into())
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
                    PackageSource::Aur
                } else {
                    PackageSource::System
                },
            })
        })
        .take(MAX_OUTPUT_PACKAGES)
        .collect()
}

/// Parses `checkupdates`, `pacman -Qu`, and `paru -Qua` lines (`name old -> new`).
pub fn parse_pacman_updates(output: &str, source: PackageSource) -> Vec<PendingUpdate> {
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
    source: PackageSource,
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
                source: PackageSource::Flatpak,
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
                source: PackageSource::System,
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
                source: PackageSource::System,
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
                source: PackageSource::Flatpak,
            })
        })
        .collect()
}

#[cfg(test)]
impl Updates {
    pub(crate) fn with_test_snapshot(snapshot: UpdateSnapshot) -> Self {
        Self {
            snapshot,
            activity: Activity::Idle,
            current_progress: None,
            waker: Arc::new(Waker::new().unwrap()),
            cancel: Arc::default(),
            progress: Arc::default(),
            result: Arc::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_update_cache_preserves_all_known_sources_and_skips_unknown_ones() {
        let root = std::env::temp_dir().join(format!(
            "crystal-refract-legacy-updates-cache-{}",
            std::process::id()
        ));
        let path = root.join("updates-check.cache");
        crystal_sys::fs::create_dir_all(&root).unwrap();
        let legacy = "v=1\nchecked_at=1700000000\nmanager=pacman\naur_helper=paru\nhas_flatpak=1\n\
                      u=System\tlinux\t6.1\t6.2\n\
                      u=All\tunknown\t1\t2\n\
                      u=AUR\tparu-bin\t1\t2\n\
                      u=Flatpak\tFirefox\t159\t160\n";
        crystal_sys::fs::write(&path, legacy).unwrap();
        let snapshot = load_updates_cache(&path).unwrap();
        save_updates_cache(&path, &snapshot).unwrap();
        let rewritten = crystal_sys::fs::read_to_string(&path).unwrap();
        crystal_sys::fs::remove_dir_all(root).unwrap();

        assert_eq!(rewritten, legacy.replace("u=All\tunknown\t1\t2\n", ""));
        assert_eq!(
            snapshot
                .pending
                .iter()
                .map(|item| item.source)
                .collect::<Vec<_>>(),
            [
                PackageSource::System,
                PackageSource::Aur,
                PackageSource::Flatpak
            ]
        );
    }

    #[test]
    fn pending_updates_only_enable_actions_for_their_own_source() {
        for (pending, expected) in [
            (Vec::new(), [false, false, false]),
            (
                parse_apt_updates("curl/stable 2 amd64 [upgradable from: 1]\n"),
                [true, false, false],
            ),
            (
                parse_pacman_updates("paru-bin 1 -> 2\n", PackageSource::Aur),
                [false, true, false],
            ),
            (
                parse_flatpak_updates("Firefox\t160\n"),
                [false, false, true],
            ),
        ] {
            let snapshot = UpdateSnapshot {
                pending,
                ..UpdateSnapshot::default()
            };
            assert_eq!(
                [
                    snapshot.has_system_updates(),
                    snapshot.has_aur_updates(),
                    snapshot.has_flatpak_updates()
                ],
                expected
            );
        }
    }

    #[test]
    fn streaming_wakes_for_the_first_progress_line_but_not_for_blank_output() {
        for (output, expected) in [
            (
                "  preparing transaction  \n\n",
                Some("preparing transaction"),
            ),
            (" \n\t\n", None),
        ] {
            let waker = Arc::new(Waker::new().unwrap());
            let progress = Arc::new(Mutex::new(None));
            let result = run_streaming(
                "/bin/sh",
                &[
                    "-c",
                    "printf '%s' \"$1\"; printf '%s' diagnostic >&2; exit 7",
                    "sh",
                    output,
                ],
                &progress,
                &waker,
            )
            .unwrap();

            assert_eq!(result, (7, "diagnostic".to_owned()));
            assert_eq!(progress.lock().unwrap().as_deref(), expected);
            assert_eq!(waker.drain(), expected.is_some());
        }
    }

    #[test]
    fn parses_pacman_installed_and_updates() {
        let foreign = HashSet::from(["paru-bin"]);
        let installed = parse_pacman_installed("firefox 132.0-1\nparu-bin 2.0.4-1\n", &foreign);
        assert_eq!(installed.len(), 2);
        assert_eq!(installed[0].source, PackageSource::System);
        assert_eq!(installed[1].source, PackageSource::Aur);

        let updates = parse_pacman_updates("linux 6.11.5-1 -> 6.11.6-1\n", PackageSource::System);
        assert_eq!(
            updates,
            vec![PendingUpdate {
                name: "linux".into(),
                current: "6.11.5-1".into(),
                available: "6.11.6-1".into(),
                source: PackageSource::System,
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
        assert_eq!(fp[0].source, PackageSource::Flatpak);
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
                source: PackageSource::Flatpak,
            }]
        );

        assert_eq!(
            terminal_uninstall_command(
                Some(PackageManager::Pacman),
                "firefox",
                PackageSource::System
            )
            .as_deref(),
            Some("sudo pacman -Rs 'firefox'")
        );
        assert_eq!(
            terminal_uninstall_command(
                Some(PackageManager::Pacman),
                "paru-bin",
                PackageSource::Aur
            )
            .as_deref(),
            Some("sudo pacman -Rs 'paru-bin'")
        );
        assert_eq!(
            terminal_uninstall_command(Some(PackageManager::Apt), "curl", PackageSource::System)
                .as_deref(),
            Some("sudo apt remove 'curl'")
        );
        assert_eq!(
            terminal_uninstall_command(Some(PackageManager::Dnf), "htop", PackageSource::System)
                .as_deref(),
            Some("sudo dnf remove 'htop'")
        );
        assert_eq!(
            terminal_uninstall_command(None, "org.mozilla.firefox", PackageSource::Flatpak)
                .as_deref(),
            Some("flatpak uninstall 'org.mozilla.firefox'")
        );
        assert_eq!(
            terminal_uninstall_command(
                Some(PackageManager::Pacman),
                "--bad",
                PackageSource::System
            ),
            None
        );
        assert_eq!(
            terminal_uninstall_command(
                Some(PackageManager::Pacman),
                "foo; rm -rf /",
                PackageSource::System
            ),
            None
        );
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
            source: PackageSource::System,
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
                source: PackageSource::System,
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
                    source: PackageSource::System,
                },
                PendingUpdate {
                    name: "Firefox".into(),
                    current: "installed".into(),
                    available: "160.0.2".into(),
                    source: PackageSource::Flatpak,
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
