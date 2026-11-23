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
    pub version: String,
    /// `"System"`, `"AUR"`, or `"Flatpak"`.
    pub source: &'static str,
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

    pub fn count_installed_source(&self, source: &str) -> usize {
        self.installed.iter().filter(|p| p.source == source).count()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Idle,
    Checking,
    Updating,
    UpdatingInTerminal,
}

struct WorkerOutput {
    snapshot: UpdateSnapshot,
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
        updates.check();
        Some(updates)
    }

    /// Scans installed packages and checks for available updates.
    pub fn check(&mut self) {
        self.start_job(Job::Check, Activity::Checking);
    }

    /// Runs system/Flatpak updates via `pkexec` (falling back to Onyx terminal
    /// when no graphical polkit agent is available or AUR updates are present).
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
                    Job::Check => WorkerOutput {
                        snapshot: collect_snapshot(&cancel),
                        status: None,
                    },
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
                        WorkerOutput {
                            snapshot: collect_snapshot(&cancel),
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
                        WorkerOutput {
                            snapshot: collect_snapshot(&cancel),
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
            self.snapshot = output.snapshot;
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

/// Lightweight one-shot check for pending updates only (skips enumerating
/// installed packages). Used by `--check-updates-notify` on login.
pub fn check_pending_only() -> Vec<PendingUpdate> {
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
    pending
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
/// sends a desktop notification if any exist, and returns immediately so the
/// process exits and frees all memory.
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
    let pending = check_pending_only();
    if let Some((summary, body)) = format_update_notification(&pending) {
        let _ = crystal_ui::dbus::send_notification("crystal.refract", &summary, &body);
    }
    Ok(())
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

    match manager {
        Some(PackageManager::Pacman) => {
            let foreign: HashSet<String> = run_capture("pacman", &["-Qqm"])
                .map(|(_, out, _)| out.lines().map(str::to_owned).collect())
                .unwrap_or_default();
            if let Ok((0, out, _)) = run_capture("pacman", &["-Qe"]) {
                snapshot
                    .installed
                    .extend(parse_pacman_installed(&out, &foreign));
            }
            if let Ok((0, out, _)) = run_capture("pacman", &["-Qq"]) {
                snapshot.total_installed = out.lines().filter(|l| !l.is_empty()).count();
            }
            if !cancel.load(Ordering::Relaxed) {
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
            }
            if let Some(helper) = &aur_helper
                && !cancel.load(Ordering::Relaxed)
                && let Ok((0, out, _)) = run_capture(helper, &["-Qua"])
            {
                snapshot.pending.extend(parse_pacman_updates(&out, "AUR"));
            }
        }
        Some(PackageManager::Apt) => {
            if let Ok((0, out, _)) =
                run_capture("dpkg-query", &["-W", "-f=${Package}\t${Version}\n"])
            {
                let mut all = parse_tab_installed(&out, "System");
                snapshot.total_installed = all.len();
                if let Ok((0, manual_out, _)) = run_capture("apt-mark", &["showmanual"]) {
                    let manual: HashSet<&str> = manual_out.lines().collect();
                    all.retain(|p| manual.contains(p.name.as_str()));
                }
                all.truncate(MAX_OUTPUT_PACKAGES);
                snapshot.installed.extend(all);
            }
            if !cancel.load(Ordering::Relaxed)
                && let Ok((0, out, _)) = run_capture("apt", &["list", "--upgradable"])
            {
                snapshot.pending.extend(parse_apt_updates(&out));
            }
        }
        Some(PackageManager::Dnf) => {
            if let Ok((0, out, _)) =
                run_capture("rpm", &["-qa", "--qf", "%{NAME}\t%{VERSION}-%{RELEASE}\n"])
            {
                let mut all = parse_tab_installed(&out, "System");
                snapshot.total_installed = all.len();
                all.truncate(MAX_OUTPUT_PACKAGES);
                snapshot.installed.extend(all);
            }
            if !cancel.load(Ordering::Relaxed)
                && let Ok((100, out, _)) = run_capture("dnf", &["check-update", "-q"])
            {
                snapshot.pending.extend(parse_dnf_updates(&out));
            }
        }
        None => {}
    }

    if has_flatpak && !cancel.load(Ordering::Relaxed) {
        if let Ok((0, out, _)) =
            run_capture("flatpak", &["list", "--app", "--columns=name,version"])
        {
            let flatpaks = parse_tab_installed(&out, "Flatpak");
            snapshot.total_installed = snapshot.total_installed.saturating_add(flatpaks.len());
            snapshot.installed.extend(flatpaks);
        }
        if let Ok((0, out, _)) = run_capture(
            "flatpak",
            &["remote-ls", "--updates", "--columns=name,version"],
        ) {
            snapshot.pending.extend(parse_flatpak_updates(&out));
        }
    }

    snapshot.installed.sort_by_key(|a| a.name.to_lowercase());
    snapshot.installed.truncate(MAX_OUTPUT_PACKAGES);
    snapshot.pending.sort_by_key(|a| a.name.to_lowercase());
    snapshot.checked_at = Some(now_unix_secs());
    snapshot
}

/// Runs a command via `crystal_sys::process::spawn`, streams stdout lines into
/// `progress` (throttled to avoid repaint storms), captures stderr, and reaps
/// the child process.
fn run_streaming(
    program: &str,
    args: &[&str],
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> io::Result<(i32, String)> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = crystal_sys::process::spawn(&mut cmd)?;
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

fn execute_updates(
    manager: Option<PackageManager>,
    aur_helper: Option<&str>,
    has_system: bool,
    has_aur: bool,
    has_flatpak: bool,
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> String {
    // AUR helpers (paru/yay) cannot run under pkexec/root; use Onyx directly.
    if has_aur {
        return launch_terminal_update(manager, aur_helper, has_flatpak);
    }

    let mut messages = Vec::new();
    if has_system {
        let args: Option<Vec<&str>> = match manager {
            Some(PackageManager::Pacman) => Some(vec!["pacman", "-Syu", "--noconfirm"]),
            Some(PackageManager::Apt) => Some(vec!["apt-get", "upgrade", "-y"]),
            Some(PackageManager::Dnf) => Some(vec!["dnf", "upgrade", "-y"]),
            None => None,
        };
        if let Some(args) = args {
            if command_exists("pkexec") {
                if let Ok(mut slot) = progress.lock() {
                    *slot = Some("Waiting for administrator authorization…".into());
                }
                waker.wake();
                match run_streaming("pkexec", &args, progress, waker) {
                    Ok((0, _)) => messages.push("System packages updated.".into()),
                    Ok((126 | 127, stderr)) => {
                        let lower = stderr.to_lowercase();
                        if lower.contains("dismissed") || lower.contains("cancelled") {
                            return "Update cancelled.".into();
                        }
                        // No graphical polkit agent answered — hand off to Onyx.
                        return launch_terminal_update(manager, aur_helper, has_flatpak);
                    }
                    Ok((code, stderr)) => {
                        let detail = stderr.lines().last().unwrap_or("").trim();
                        return if detail.is_empty() {
                            format!("System update failed (exit {code}).")
                        } else {
                            format!("System update failed: {detail}")
                        };
                    }
                    Err(error) => return format!("Could not start pkexec: {error}"),
                }
            } else {
                return launch_terminal_update(manager, aur_helper, has_flatpak);
            }
        }
    }

    if has_flatpak {
        if let Ok(mut slot) = progress.lock() {
            *slot = Some("Updating Flatpak apps…".into());
        }
        waker.wake();
        match run_streaming(
            "flatpak",
            &["update", "-y", "--noninteractive"],
            progress,
            waker,
        ) {
            Ok((0, _)) => messages.push("Flatpak apps updated.".into()),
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

/// Parses `pacman -Qe` lines (`name version`), tagging foreign packages as AUR.
pub fn parse_pacman_installed(output: &str, foreign: &HashSet<String>) -> Vec<InstalledPackage> {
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

/// Parses `name\tversion` output from `dpkg-query`, `rpm`, or `flatpak list`.
pub fn parse_tab_installed(output: &str, source: &'static str) -> Vec<InstalledPackage> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(2, '\t');
            let name = parts.next()?.trim();
            let version = parts.next().unwrap_or("").trim();
            if name.is_empty() {
                return None;
            }
            Some(InstalledPackage {
                name: name.to_owned(),
                version: version.to_owned(),
                source,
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
        let foreign = HashSet::from(["paru-bin".into()]);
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
}
