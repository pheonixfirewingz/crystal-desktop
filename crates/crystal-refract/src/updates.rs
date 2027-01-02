//! Live installed-package browser and system updater for Refract's Software
//! Update page.
//!
//! Image-based systems (Crystal Linux, rpm-ostree) are in [`image`].
//!
//! All package-manager subprocesses (`pacman`, `checkupdates`, `paru`/`yay`,
//! `apt`, `dnf`, `rpm-ostree`, `curl`, `flatpak`, `pkexec`, or
//! `crystal-onyx`) run on a single
//! worker thread and wake the UI through `crystal_sys::poll::Waker`. Every
//! child process is waited on and reaped.

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::{PollFd, Waker};
use crystal_sys::time::now_unix_secs;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod image;
pub use image::{ImageStatus, ImageVersion, LastUpdateRun};

/// Least time between progress wakes while a command streams output, so a
/// chatty package manager cannot cause a repaint storm.
const PROGRESS_WAKE_INTERVAL: Duration = Duration::from_millis(200);

const MAX_OUTPUT_PACKAGES: usize = 5_000;

/// How long a cached pending-updates check (from the login runner or Refract)
/// is reused before automatically checking again (2 hours).
pub const UPDATES_CACHE_TTL_SECS: u64 = 2 * 60 * 60;

/// How the system's own software is installed and updated: a package
/// manager, or a read-only image that updates whole (see [`image`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackageManager {
    Pacman,
    Apt,
    Dnf,
    /// Crystal Linux: `crystal-update` rebuilds the image.
    CrystalLinux,
    /// Fedora Atomic desktops and other rpm-ostree systems.
    RpmOstree,
}

impl PackageManager {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pacman => "pacman",
            Self::Apt => "APT",
            Self::Dnf => "DNF",
            Self::CrystalLinux => "Crystal Linux image",
            Self::RpmOstree => "rpm-ostree",
        }
    }

    const fn as_id(self) -> &'static str {
        match self {
            Self::Pacman => "pacman",
            Self::Apt => "apt",
            Self::Dnf => "dnf",
            Self::CrystalLinux => "crystal-linux",
            Self::RpmOstree => "rpm-ostree",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        match id {
            "pacman" => Some(Self::Pacman),
            "apt" => Some(Self::Apt),
            "dnf" => Some(Self::Dnf),
            "crystal-linux" => Some(Self::CrystalLinux),
            "rpm-ostree" => Some(Self::RpmOstree),
            _ => None,
        }
    }

    /// A read-only system image: its packages cannot be removed one by one,
    /// and an update starts at the next boot.
    pub const fn is_image(self) -> bool {
        matches!(self, Self::CrystalLinux | Self::RpmOstree)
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

/// Which Flatpak installation a ref lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlatpakScope {
    /// `~/.local/share/flatpak`: only this account.
    User,
    /// `/var/lib/flatpak`: every account (Flatpak asks Polkit itself).
    System,
}

impl FlatpakScope {
    pub const ALL: [Self; 2] = [Self::User, Self::System];

    /// The `flatpak` option selecting this installation.
    pub const fn flag(self) -> &'static str {
        match self {
            Self::User => "--user",
            Self::System => "--system",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::System => "system",
        }
    }

    pub fn from_label(label: &str) -> Option<Self> {
        match label {
            "user" => Some(Self::User),
            "system" => Some(Self::System),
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
    /// Full Flatpak ref (`app/ID/ARCH/BRANCH`); empty for native packages,
    /// which update only as a whole system.
    pub id: String,
    /// Installation of a Flatpak ref; `None` for native packages.
    pub scope: Option<FlatpakScope>,
}

/// One installed package or app shown in the Installed list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPackage {
    pub name: String,
    /// Package identifier passed to the package manager when different from
    /// `name` (the full Flatpak ref); empty for native packages where the
    /// identifier equals `name` to avoid duplicating up to 5,000 strings.
    pub id: String,
    pub version: String,
    pub source: PackageSource,
    /// Installation of a Flatpak app; `None` for native packages.
    pub scope: Option<FlatpakScope>,
}

impl InstalledPackage {
    pub fn package_id(&self) -> &str {
        if self.id.is_empty() {
            &self.name
        } else {
            &self.id
        }
    }

    /// Where the package comes from, naming a Flatpak's installation.
    pub fn source_label(&self) -> &'static str {
        match self.scope {
            Some(FlatpakScope::User) => "Flatpak · user",
            Some(FlatpakScope::System) => "Flatpak · system",
            None => self.source.label(),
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
    /// On an image-based system, an update is installed and starts at the
    /// next boot: the new image's version, empty when unknown.
    pub staged: Option<String>,
    /// The system image's packages could not be listed (a Crystal Linux
    /// image built before it carried a list), so updates cannot be counted;
    /// updating stays possible.
    pub system_unlisted: bool,
    /// On Crystal Linux, running/installed/pending image versions from
    /// `systemd-sysupdate list` and the last `crystal-update` run.
    pub image_status: Option<ImageStatus>,
}

impl UpdateSnapshot {
    /// Whether "Update now" has system work to do.
    pub fn can_update_system(&self) -> bool {
        self.has_system_updates() || self.system_unlisted
    }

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
                has_system: self.snapshot.can_update_system(),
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
    pub fn uninstall_package(
        &mut self,
        name: String,
        id: String,
        source: PackageSource,
        scope: Option<FlatpakScope>,
    ) {
        self.start_job(
            Job::Uninstall {
                manager: self.snapshot.manager,
                name,
                id,
                source,
                scope,
            },
            Activity::Uninstalling,
        );
    }

    /// Updates one Flatpak ref on its own, like any other package, and
    /// rescans once finished. Native packages only update as a whole system.
    pub fn update_flatpak(&mut self, name: String, id: String, scope: FlatpakScope) {
        self.start_job(Job::UpdateFlatpak { name, id, scope }, Activity::Updating);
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
                        scope,
                    } => {
                        let status = execute_uninstall(
                            manager, &name, &id, source, scope, &progress, &waker,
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
                    Job::UpdateFlatpak { name, id, scope } => {
                        let status = execute_flatpak_update(&name, &id, scope, &progress, &waker);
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
        scope: Option<FlatpakScope>,
    },
    UpdateFlatpak {
        name: String,
        id: String,
        scope: FlatpakScope,
    },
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
    if let Some(kind) = image::detect(command_exists) {
        Some(match kind {
            image::Kind::CrystalLinux => PackageManager::CrystalLinux,
            image::Kind::RpmOstree => PackageManager::RpmOstree,
        })
    } else if command_exists("pacman") {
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
    cmd.args(args);
    capture(&mut cmd)
}

/// Runs a prepared command with no input, captures its output, and reaps it.
fn capture(cmd: &mut Command) -> io::Result<(i32, String, String)> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let child = crystal_sys::process::spawn(cmd)?;
    let output = child.wait_with_output()?;
    let code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    Ok((code, stdout, stderr))
}

fn updates_cache_path() -> Option<PathBuf> {
    Some(crystal_sys::dirs::state_home()?.join("crystal/updates-check.cache"))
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
    if let Some(staged) = &snapshot.staged {
        let _ = writeln!(body, "staged={}", sanitize_field(staged));
    }
    if snapshot.system_unlisted {
        body.push_str("unlisted=1\n");
    }
    if let Some(status) = &snapshot.image_status {
        if let Some(ver) = &status.running_version {
            let _ = writeln!(body, "img_running={}", sanitize_field(ver));
        }
        if let Some(ver) = &status.pending_version {
            let _ = writeln!(body, "img_pending={}", sanitize_field(ver));
        }
        if let Some(run) = &status.last_run {
            let _ = writeln!(
                body,
                "img_last_run={}\t{}",
                sanitize_field(&run.result),
                sanitize_field(&run.timestamp)
            );
        }
        for ver in &status.versions {
            let _ = writeln!(
                body,
                "img_ver={}\t{}\t{}\t{}\t{}",
                sanitize_field(&ver.version),
                u8::from(ver.installed),
                u8::from(ver.running),
                u8::from(ver.pending),
                u8::from(ver.available),
            );
        }
    }
    for item in &snapshot.pending {
        let _ = writeln!(
            body,
            "u={}\t{}\t{}\t{}\t{}\t{}",
            item.source.label(),
            sanitize_field(&item.name),
            sanitize_field(&item.current),
            sanitize_field(&item.available),
            sanitize_field(&item.id),
            item.scope.map_or("", FlatpakScope::label),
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
            let mut parts = rest.splitn(6, '\t');
            let (Some(src), Some(name), Some(current), Some(available)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let Some(source) = PackageSource::from_label(src) else {
                continue;
            };
            // Ref and installation were added later; older caches lack them.
            let id = parts.next().unwrap_or("");
            let scope = parts.next().and_then(FlatpakScope::from_label);
            snap.pending.push(PendingUpdate {
                name: name.to_owned(),
                current: current.to_owned(),
                available: available.to_owned(),
                source,
                id: id.to_owned(),
                scope,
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
            "staged" => snap.staged = Some(v.to_owned()),
            "unlisted" => snap.system_unlisted = v == "1",
            "img_running" if !v.is_empty() => {
                snap.image_status
                    .get_or_insert_with(ImageStatus::default)
                    .running_version = Some(v.to_owned());
            }
            "img_pending" if !v.is_empty() => {
                snap.image_status
                    .get_or_insert_with(ImageStatus::default)
                    .pending_version = Some(v.to_owned());
            }
            "img_last_run" => {
                if let Some((result, timestamp)) = v.split_once('\t')
                    && !result.is_empty()
                {
                    snap.image_status
                        .get_or_insert_with(ImageStatus::default)
                        .last_run = Some(LastUpdateRun {
                        result: result.to_owned(),
                        timestamp: timestamp.to_owned(),
                    });
                }
            }
            "img_ver" => {
                let mut parts = v.splitn(5, '\t');
                if let (
                    Some(version),
                    Some(installed),
                    Some(running),
                    Some(pending),
                    Some(available),
                ) = (
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                ) && !version.is_empty()
                {
                    snap.image_status
                        .get_or_insert_with(ImageStatus::default)
                        .versions
                        .push(ImageVersion {
                            version: version.to_owned(),
                            installed: installed == "1",
                            running: running == "1",
                            pending: pending == "1",
                            available: available == "1",
                        });
                }
            }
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
    let cancel = AtomicBool::new(false);
    let flatpaks = has_flatpak.then(flatpak_installed_refs);
    let (pending, error) =
        collect_pending(&cancel, manager, aur_helper.as_deref(), flatpaks.as_deref());
    let image_status =
        (manager == Some(PackageManager::CrystalLinux)).then(image::crystal_image_status);
    let staged = collect_staged(manager).or_else(|| {
        image_status
            .as_ref()
            .and_then(|s| s.pending_version.clone())
    });
    UpdateSnapshot {
        manager,
        aur_helper,
        has_flatpak,
        pending,
        installed: Vec::new(),
        total_installed: 0,
        checked_at: Some(now_unix_secs()),
        error,
        staged,
        system_unlisted: manager == Some(PackageManager::CrystalLinux)
            && !image::crystal_has_package_list(),
        image_status,
    }
}

/// The new image an image-based system starts at the next boot, if any.
fn collect_staged(manager: Option<PackageManager>) -> Option<String> {
    match manager {
        Some(PackageManager::CrystalLinux) => {
            image::crystal_staged().map(|s| s.version.unwrap_or_default())
        }
        Some(PackageManager::RpmOstree) => image::ostree_staged().then(String::new),
        _ => None,
    }
}

/// Available updates from the system's package manager or image, the AUR
/// helper, and Flatpak (given its installed refs, or `None` without
/// Flatpak), sorted by name, with the first check's error.
fn collect_pending(
    cancel: &AtomicBool,
    manager: Option<PackageManager>,
    aur_helper: Option<&str>,
    flatpaks: Option<&[FlatpakInstalled]>,
) -> (Vec<PendingUpdate>, Option<String>) {
    let mut pending = Vec::new();
    let mut error = None;
    match manager {
        Some(PackageManager::Pacman) => {
            let updates_res = if command_exists("checkupdates") {
                run_capture("checkupdates", &[])
            } else {
                run_capture("pacman", &["-Qu"])
            };
            match updates_res {
                Ok((0, out, _)) => {
                    pending.extend(parse_pacman_updates(&out, PackageSource::System));
                }
                Ok((2, _, _)) => {} // checkupdates exit 2 means no updates
                Ok((1, out, _)) if out.trim().is_empty() => {} // pacman -Qu exit 1 means no updates
                Ok((_, _, err)) => {
                    let msg = err.lines().next().unwrap_or("").trim();
                    if !msg.is_empty() {
                        error = Some(msg.to_owned());
                    }
                }
                Err(e) => error = Some(e.to_string()),
            }
            if let Some(helper) = aur_helper
                && !cancel.load(Ordering::Relaxed)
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
        Some(PackageManager::CrystalLinux) => match image::crystal_pending(cancel) {
            Ok(found) => pending.extend(found),
            Err(message) => error = Some(message),
        },
        Some(PackageManager::RpmOstree) => match image::ostree_pending() {
            Ok(found) => pending.extend(found),
            Err(message) => error = Some(message),
        },
        None => {}
    }
    if let Some(flatpaks) = flatpaks
        && !cancel.load(Ordering::Relaxed)
    {
        pending.extend(flatpak_pending(flatpaks, &mut error));
    }
    pending.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    pending.shrink_to_fit();
    (pending, error)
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
    if let Some(runtime_dir) = crystal_sys::dirs::runtime_dir() {
        let marker = runtime_dir.join("crystal-update-check-done");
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
    let flatpaks = if has_flatpak && !cancel.load(Ordering::Relaxed) {
        flatpak_installed_refs()
    } else {
        Vec::new()
    };
    collect_installed_from(cancel, manager, &flatpaks)
}

/// The installed list from native packages and the given Flatpak refs (of
/// which only apps are listed: runtimes are dependencies).
fn collect_installed_from(
    cancel: &AtomicBool,
    manager: Option<PackageManager>,
    flatpaks: &[FlatpakInstalled],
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
        Some(PackageManager::CrystalLinux) => {
            if let Some(list) = image::crystal_running_packages() {
                total_installed = list.packages.len();
                installed.extend(
                    list.packages
                        .into_iter()
                        .filter(|pkg| pkg.explicit)
                        .map(|pkg| InstalledPackage {
                            name: pkg.name,
                            id: String::new(),
                            version: pkg.version,
                            source: PackageSource::System,
                            scope: None,
                        })
                        .take(MAX_OUTPUT_PACKAGES),
                );
            }
        }
        Some(PackageManager::Dnf | PackageManager::RpmOstree) => {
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
    let before = installed.len();
    installed.extend(
        flatpaks
            .iter()
            .filter(|r| r.is_app())
            .map(FlatpakInstalled::to_package),
    );
    total_installed = total_installed.saturating_add(installed.len() - before);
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

    let flatpaks = if has_flatpak {
        flatpak_installed_refs()
    } else {
        Vec::new()
    };
    let (installed, total_installed) = collect_installed_from(cancel, manager, &flatpaks);
    snapshot.installed = installed;
    snapshot.total_installed = total_installed;
    snapshot.system_unlisted =
        manager == Some(PackageManager::CrystalLinux) && !image::crystal_has_package_list();

    if !cancel.load(Ordering::Relaxed) {
        let (pending, error) = collect_pending(
            cancel,
            manager,
            aur_helper.as_deref(),
            has_flatpak.then_some(flatpaks.as_slice()),
        );
        snapshot.pending = pending;
        snapshot.error = error;
        snapshot.staged = collect_staged(manager);
        if manager == Some(PackageManager::CrystalLinux) {
            let status = image::crystal_image_status();
            if snapshot.staged.is_none()
                && let Some(pending_ver) = status.pending_version.clone()
            {
                snapshot.staged = Some(pending_ver);
            }
            snapshot.image_status = Some(status);
        }
    }
    snapshot.checked_at = Some(now_unix_secs());
    snapshot
}

/// Most of a command's stderr kept: its tail, where the error is.
const MAX_STDERR_BYTES: usize = 64 * 1024;
/// Longest stdout line kept for the progress text; the rest is dropped.
const MAX_PROGRESS_LINE_BYTES: usize = 4096;

/// Runs a prepared `Command` via `crystal_sys::process::spawn`, optionally
/// writing one line to stdin (e.g. a `sudo -S` password) before closing it,
/// streams stdout lines into `progress` (throttled to avoid repaint storms),
/// captures the tail of stderr, and reaps the child process. Both pipes are
/// read on this worker, waiting on them together.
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
    let mut stdout = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let mut stderr = Vec::new();
    let mut line = Vec::new();
    let mut buffer = vec![0u8; 8192];
    let mut last_wake: Option<Instant> = None;
    let mut show = |line: &[u8]| {
        let line = String::from_utf8_lossy(line);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Ok(mut slot) = progress.lock() {
            *slot = Some(trimmed.chars().take(120).collect());
        }
        if last_wake.is_none_or(|woke| woke.elapsed() >= PROGRESS_WAKE_INTERVAL) {
            waker.wake();
            last_wake = Some(Instant::now());
        }
    };
    while stdout.is_some() || stderr_pipe.is_some() {
        let (out_ready, err_ready) = {
            let mut fds = Vec::with_capacity(2);
            fds.extend(stdout.as_ref().map(|pipe| PollFd::readable(pipe.as_fd())));
            fds.extend(
                stderr_pipe
                    .as_ref()
                    .map(|pipe| PollFd::readable(pipe.as_fd())),
            );
            crystal_sys::poll::wait(&mut fds, None)?;
            let mut ready = fds.iter().map(PollFd::is_ready);
            (
                stdout.is_some() && ready.next() == Some(true),
                stderr_pipe.is_some() && ready.next() == Some(true),
            )
        };
        if out_ready && let Some(pipe) = &mut stdout {
            match read_some(pipe, &mut buffer) {
                Some(0) | None => {
                    show(&line);
                    stdout = None;
                }
                Some(n) => {
                    for &byte in &buffer[..n] {
                        if byte == b'\n' {
                            show(&line);
                            line.clear();
                        } else if line.len() < MAX_PROGRESS_LINE_BYTES {
                            line.push(byte);
                        }
                    }
                }
            }
        }
        if err_ready && let Some(pipe) = &mut stderr_pipe {
            match read_some(pipe, &mut buffer) {
                Some(0) | None => stderr_pipe = None,
                Some(n) => {
                    stderr.extend_from_slice(&buffer[..n]);
                    let excess = stderr.len().saturating_sub(MAX_STDERR_BYTES);
                    stderr.drain(..excess);
                }
            }
        }
    }
    let status = child.wait()?;
    let stderr = String::from_utf8_lossy(&stderr).into_owned();
    Ok((status.code().unwrap_or(-1), stderr))
}

/// One read from a pipe poll found ready: the byte count (0 at its end),
/// or `None` once it failed.
fn read_some(pipe: &mut impl io::Read, buffer: &mut [u8]) -> Option<usize> {
    loop {
        match pipe.read(buffer) {
            Ok(n) => return Some(n),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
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
    if has_system && let Some(kind) = manager.filter(|m| m.is_image()) {
        match update_image(kind, progress, waker) {
            Some(message) => messages.push(message),
            None => return "Update cancelled.".into(),
        }
    } else if has_system && manager.is_some() {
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

/// Installs the next system image; it starts at the next boot. `None` when
/// the authentication dialog was dismissed.
fn update_image(
    kind: PackageManager,
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> Option<String> {
    let set_progress = |line: &str| {
        if let Ok(mut slot) = progress.lock() {
            *slot = Some(line.to_owned());
        }
        waker.wake();
    };
    if kind == PackageManager::RpmOstree {
        // rpm-ostree asks Polkit itself.
        set_progress("Downloading the new system image…");
        return Some(
            match run_streaming("rpm-ostree", &["upgrade"], progress, waker) {
                Ok((0, _)) => "The update is installed. Restart to use it.".to_owned(),
                Ok((_, stderr)) if is_dismissed(&stderr) => return None,
                Ok((code, stderr)) => {
                    format!("System update failed: {}", image_error(&stderr, code))
                }
                Err(error) => format!("System update failed: {error}"),
            },
        );
    }
    // crystal-admin starts crystal-update.service and waits for it.
    set_progress("Building the next system image. This takes several minutes…");
    let result = run_elevated_streaming("system-upgrade", &[], progress, waker);
    // The staged version is known once the build has finished.
    let done = image::crystal_staged()
        .and_then(|staged| staged.version)
        .map_or_else(
            || "The update is installed. Restart to use it.".to_owned(),
            |version| format!("Crystal Linux {version} is installed. Restart to use it."),
        );
    step_message(result, &done, "System update failed")
}

fn is_dismissed(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    lower.contains("dismissed") || lower.contains("not authorized")
}

fn image_error(stderr: &str, code: i32) -> String {
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(|| format!("exit {code}"), str::to_owned)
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
        // Crystal Linux has no sudo.
        Some(PackageManager::CrystalLinux) => parts.push("run0 crystal-update".into()),
        Some(PackageManager::RpmOstree) => parts.push("rpm-ostree upgrade".into()),
        None => {}
    }
    if has_flatpak {
        parts.push("flatpak update".into());
    }
    (!parts.is_empty()).then(|| parts.join(" && "))
}

/// Builds the interactive shell command for uninstalling one package in Onyx.
pub fn terminal_uninstall_command(
    manager: Option<PackageManager>,
    id: &str,
    source: PackageSource,
) -> Option<String> {
    if !crystal_sys::packages::valid_name(id) {
        return None;
    }
    let quoted = crystal_ui::dnd::shell_quote(id);
    if source == PackageSource::Flatpak {
        return Some(format!("flatpak uninstall {quoted}"));
    }
    match manager {
        Some(PackageManager::Pacman) => Some(format!("sudo pacman -Rs {quoted}")),
        Some(PackageManager::Apt) => Some(format!("sudo apt remove {quoted}")),
        Some(PackageManager::Dnf) => Some(format!("sudo dnf remove {quoted}")),
        // Part of the read-only image.
        Some(PackageManager::CrystalLinux | PackageManager::RpmOstree) | None => None,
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

/// Whether `flatpak` failed because the Polkit dialog was dismissed.
fn flatpak_cancelled(result: &io::Result<(i32, String)>) -> bool {
    result.as_ref().is_ok_and(|(code, stderr)| {
        let lower = stderr.to_lowercase();
        *code != 0 && (lower.contains("dismissed") || lower.contains("cancelled"))
    })
}

fn set_progress(progress: &Arc<Mutex<Option<String>>>, waker: &Arc<Waker>, line: String) {
    if let Ok(mut slot) = progress.lock() {
        *slot = Some(line);
    }
    waker.wake();
}

/// Updates one Flatpak ref (and its related locale and extension refs) in
/// its own installation.
fn execute_flatpak_update(
    name: &str,
    id: &str,
    scope: FlatpakScope,
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> String {
    if !is_valid_flatpak_ref(id) {
        return format!("Invalid Flatpak ref: {id}");
    }
    set_progress(progress, waker, format!("Updating {name}…"));
    let result = run_streaming(
        "flatpak",
        &["update", scope.flag(), "-y", "--noninteractive", "--", id],
        progress,
        waker,
    );
    if flatpak_cancelled(&result) {
        return "Update cancelled.".into();
    }
    flatpak_message(
        result,
        &format!("Updated {name}."),
        &format!("Failed to update {name}"),
    )
}

/// Uninstalls one Flatpak app, then the runtimes and extensions no other
/// app needs any more (as `pacman -Rs` removes unused dependencies). Pinned
/// runtimes stay; the app's data in `~/.var/app` is kept.
///
/// Passes `--no-related` to `--unused` and checks remaining runtimes'
/// declared extensions afterward: Flatpak's `autodelete` pass can otherwise
/// remove shared extensions such as `org.freedesktop.Platform.codecs-extra`
/// that another installed runtime still needs (flatpak#6820).
fn execute_flatpak_uninstall(
    name: &str,
    id: &str,
    scope: FlatpakScope,
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> String {
    let result = run_streaming(
        "flatpak",
        &[
            "uninstall",
            scope.flag(),
            "-y",
            "--noninteractive",
            "--",
            id,
        ],
        progress,
        waker,
    );
    if flatpak_cancelled(&result) {
        return "Uninstall cancelled.".into();
    }
    let done = format!("Uninstalled {name}.");
    if !matches!(result, Ok((0, _))) {
        return flatpak_message(result, &done, &format!("Failed to uninstall {name}"));
    }
    let runtimes_before = flatpak_runtime_refs(scope);
    set_progress(progress, waker, "Removing unused runtimes…".into());
    match run_streaming(
        "flatpak",
        &[
            "uninstall",
            scope.flag(),
            "--unused",
            "--no-related",
            "-y",
            "--noninteractive",
        ],
        progress,
        waker,
    ) {
        Ok((0, _)) => {
            let remaining: HashSet<String> = flatpak_runtime_refs(scope)
                .into_iter()
                .map(|r| r.ref_)
                .collect();
            let lost = shared_extensions_removed(&runtimes_before, &remaining, |ref_| {
                flatpak_runtime_metadata(scope, ref_)
            });
            if lost.is_empty() {
                return format!("Uninstalled {name} and the runtimes only it used.");
            }
            set_progress(
                progress,
                waker,
                "Restoring shared runtime extensions…".into(),
            );
            let mut failed = false;
            for ext in &lost {
                if !matches!(
                    run_streaming(
                        "flatpak",
                        &[
                            "install",
                            scope.flag(),
                            "-y",
                            "--noninteractive",
                            "--",
                            &ext.origin,
                            &ext.ref_,
                        ],
                        progress,
                        waker,
                    ),
                    Ok((0, _))
                ) {
                    failed = true;
                }
            }
            if failed {
                format!(
                    "Uninstalled {name}, but a shared runtime extension could not be restored; \
                     run a Flatpak update to repair it."
                )
            } else {
                format!("Uninstalled {name} and the runtimes only it used.")
            }
        }
        // The app is gone; leftover runtimes go with the next uninstall.
        _ => format!("{done} Unused runtimes were kept."),
    }
}

/// One installed Flatpak runtime ref and the remote it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FlatpakRuntimeRef {
    ref_: String,
    origin: String,
}

/// One `[Extension ...]` declaration inside a Flatpak runtime's metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FlatpakExtension {
    id: String,
    arch: Option<String>,
    versions: Vec<String>,
    subdirectories: bool,
}

fn flatpak_runtime_refs(scope: FlatpakScope) -> Vec<FlatpakRuntimeRef> {
    match run_capture(
        "flatpak",
        &["list", scope.flag(), "--runtime", "--columns=ref,origin"],
    ) {
        Ok((0, out, _)) => parse_flatpak_runtime_refs(&out),
        _ => Vec::new(),
    }
}

fn flatpak_runtime_metadata(scope: FlatpakScope, ref_: &str) -> Option<String> {
    match run_capture(
        "flatpak",
        &["info", scope.flag(), "--show-metadata", "--", ref_],
    ) {
        Ok((0, out, _)) => Some(out),
        _ => None,
    }
}

/// Parses `flatpak list --runtime --columns=ref,origin`.
fn parse_flatpak_runtime_refs(output: &str) -> Vec<FlatpakRuntimeRef> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let raw_ref = parts.next()?.trim();
            let origin = parts.next().unwrap_or("").trim();
            let ref_ = format!("runtime/{raw_ref}");
            if !is_valid_flatpak_ref(&ref_) {
                return None;
            }
            Some(FlatpakRuntimeRef {
                ref_,
                origin: origin.to_owned(),
            })
        })
        .take(MAX_OUTPUT_PACKAGES)
        .collect()
}

fn is_valid_flatpak_origin(origin: &str) -> bool {
    !origin.is_empty()
        && !origin.starts_with('-')
        && origin
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Splits `runtime/ID/ARCH/BRANCH` into `(id, arch, branch)`.
fn split_runtime_ref(ref_: &str) -> Option<(&str, &str, &str)> {
    let mut parts = ref_.split('/');
    let (Some("runtime"), Some(id), Some(arch), Some(branch), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return None;
    };
    Some((id, arch, branch))
}

/// Parses `[Extension ...]` blocks from `flatpak info --show-metadata`.
fn parse_flatpak_runtime_extensions(metadata: &str, default_branch: &str) -> Vec<FlatpakExtension> {
    let mut extensions = Vec::new();
    let mut current: Option<FlatpakExtension> = None;

    let flush = |slot: &mut Option<FlatpakExtension>, out: &mut Vec<FlatpakExtension>| {
        if let Some(mut ext) = slot.take() {
            if ext.versions.is_empty() {
                ext.versions.push(default_branch.to_owned());
            }
            out.push(ext);
        }
    };

    for raw_line in metadata.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            flush(&mut current, &mut extensions);
            if let Some(name) = header.strip_prefix("Extension ") {
                let name = name.trim();
                if !name.is_empty() {
                    let (id, arch) = match name.split_once('@') {
                        Some((id, arch)) if !id.is_empty() && !arch.is_empty() => {
                            (id.to_owned(), Some(arch.to_owned()))
                        }
                        _ => (name.to_owned(), None),
                    };
                    current = Some(FlatpakExtension {
                        id,
                        arch,
                        versions: Vec::new(),
                        subdirectories: false,
                    });
                }
            }
            continue;
        }
        let Some(ext) = current.as_mut() else {
            continue;
        };
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "version" => {
                if !value.is_empty() && !ext.versions.iter().any(|v| v == value) {
                    ext.versions.push(value.to_owned());
                }
            }
            "versions" => {
                for version in value.split(';').map(str::trim).filter(|v| !v.is_empty()) {
                    if !ext.versions.iter().any(|v| v == version) {
                        ext.versions.push(version.to_owned());
                    }
                }
            }
            "subdirectories" => {
                ext.subdirectories = value == "true";
            }
            _ => {}
        }
    }
    flush(&mut current, &mut extensions);
    extensions
}

/// Previously-installed extensions that disappeared during `--unused` even
/// though a remaining installed runtime still declares them.
fn shared_extensions_removed(
    before: &[FlatpakRuntimeRef],
    remaining: &HashSet<String>,
    metadata_for: impl Fn(&str) -> Option<String>,
) -> Vec<FlatpakRuntimeRef> {
    if remaining.is_empty() {
        return Vec::new();
    }
    let removed: Vec<&FlatpakRuntimeRef> = before
        .iter()
        .filter(|rt| !remaining.contains(&rt.ref_) && is_valid_flatpak_origin(&rt.origin))
        .collect();
    if removed.is_empty() {
        return Vec::new();
    }
    let mut declared: Vec<(String, FlatpakExtension)> = Vec::new();
    for ref_ in remaining {
        let Some((_, arch, branch)) = split_runtime_ref(ref_) else {
            continue;
        };
        let Some(metadata) = metadata_for(ref_) else {
            continue;
        };
        for ext in parse_flatpak_runtime_extensions(&metadata, branch) {
            let ext_arch = ext.arch.clone().unwrap_or_else(|| arch.to_owned());
            declared.push((ext_arch, ext));
        }
    }
    removed
        .into_iter()
        .filter(|rt| {
            let Some((rid, rarch, rbranch)) = split_runtime_ref(&rt.ref_) else {
                return false;
            };
            declared.iter().any(|(ext_arch, ext)| {
                ext_arch == rarch
                    && ext.versions.iter().any(|v| v == rbranch)
                    && (rid == ext.id
                        || (ext.subdirectories
                            && rid
                                .strip_prefix(&ext.id)
                                .is_some_and(|rest| rest.starts_with('.'))))
            })
        })
        .cloned()
        .collect()
}

fn execute_uninstall(
    manager: Option<PackageManager>,
    name: &str,
    id: &str,
    source: PackageSource,
    scope: Option<FlatpakScope>,
    progress: &Arc<Mutex<Option<String>>>,
    waker: &Arc<Waker>,
) -> String {
    if source == PackageSource::Flatpak {
        let Some(scope) = scope.filter(|_| is_valid_flatpak_ref(id)) else {
            return format!("Invalid Flatpak ref: {id}");
        };
        set_progress(progress, waker, format!("Uninstalling {name}…"));
        return execute_flatpak_uninstall(name, id, scope, progress, waker);
    }
    if !crystal_sys::packages::valid_name(id) {
        return format!("Invalid package identifier: {id}");
    }
    set_progress(progress, waker, format!("Uninstalling {name}…"));
    let done = format!("Uninstalled {name}.");
    let failed = format!("Failed to uninstall {name}");
    if manager.is_none() {
        return "No supported package manager found.".into();
    }
    if manager.is_some_and(PackageManager::is_image) {
        return format!("{name} is part of the read-only system image.");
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
                scope: None,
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
                id: String::new(),
                scope: None,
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
            scope: None,
        })
    })
}

/// One installed Flatpak ref, app or runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlatpakInstalled {
    /// Full ref, `app/ID/ARCH/BRANCH` or `runtime/ID/ARCH/BRANCH`.
    pub ref_: String,
    pub name: String,
    pub version: String,
    pub scope: FlatpakScope,
}

impl FlatpakInstalled {
    pub fn is_app(&self) -> bool {
        self.ref_.starts_with("app/")
    }

    fn to_package(&self) -> InstalledPackage {
        InstalledPackage {
            name: self.name.clone(),
            id: self.ref_.clone(),
            version: self.version.clone(),
            source: PackageSource::Flatpak,
            scope: Some(self.scope),
        }
    }
}

/// Every installed Flatpak ref in the user and system installations.
fn flatpak_installed_refs() -> Vec<FlatpakInstalled> {
    match run_capture(
        "flatpak",
        &["list", "--columns=ref,name,version,installation,options"],
    ) {
        Ok((0, out, _)) => parse_flatpak_list(&out),
        _ => Vec::new(),
    }
}

/// Parses `flatpak list --columns=ref,name,version,installation,options`.
/// The listed ref has no kind; `options` names runtimes. Refs in custom
/// installations (neither user nor system) are skipped.
pub fn parse_flatpak_list(output: &str) -> Vec<FlatpakInstalled> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let ref_ = parts.next()?.trim();
            let name = parts.next().unwrap_or("").trim();
            let version = parts.next().unwrap_or("").trim();
            let scope = FlatpakScope::from_label(parts.next().unwrap_or("").trim())?;
            let runtime = parts
                .next()
                .unwrap_or("")
                .split(',')
                .any(|o| o.trim() == "runtime");
            let kind = if runtime { "runtime" } else { "app" };
            let ref_ = format!("{kind}/{ref_}");
            if !is_valid_flatpak_ref(&ref_) {
                return None;
            }
            let name = if name.is_empty() {
                flatpak_ref_id(&ref_).to_owned()
            } else {
                name.to_owned()
            };
            Some(FlatpakInstalled {
                ref_,
                name,
                version: version.to_owned(),
                scope,
            })
        })
        .take(MAX_OUTPUT_PACKAGES)
        .collect()
}

/// Pending Flatpak updates across both installations. Each remote is asked
/// on its own, so an unreachable or broken remote costs only its own
/// updates (noted in `error`) instead of hiding every update. Disabled
/// remotes are skipped and masked refs (`flatpak mask`), which `flatpak
/// update` never touches, are left out.
fn flatpak_pending(
    installed: &[FlatpakInstalled],
    error: &mut Option<String>,
) -> Vec<PendingUpdate> {
    let mut pending = Vec::new();
    for scope in FlatpakScope::ALL {
        let Ok((0, remotes, _)) = run_capture(
            "flatpak",
            &["remotes", scope.flag(), "--columns=name,options"],
        ) else {
            continue;
        };
        let masks = match run_capture("flatpak", &["mask", scope.flag()]) {
            Ok((0, out, _)) => out,
            _ => String::new(),
        };
        let masks: Vec<&str> = masks
            .lines()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .collect();
        for remote in parse_flatpak_remotes(&remotes) {
            match run_capture(
                "flatpak",
                &[
                    "remote-ls",
                    "--updates",
                    scope.flag(),
                    "--columns=ref,name,version",
                    "--",
                    remote,
                ],
            ) {
                Ok((0, out, _)) => pending.extend(
                    parse_flatpak_updates(&out, scope, installed)
                        .into_iter()
                        .filter(|u| !masks.iter().any(|m| flatpak_mask_matches(m, &u.id))),
                ),
                Ok((_, _, stderr)) => {
                    let detail = stderr
                        .lines()
                        .rev()
                        .map(|l| l.trim().trim_start_matches("error:").trim())
                        .find(|l| !l.is_empty())
                        .unwrap_or("no answer");
                    error.get_or_insert_with(|| {
                        format!("Could not check Flatpak remote “{remote}”: {detail}")
                    });
                }
                Err(e) => {
                    error.get_or_insert_with(|| {
                        format!("Could not check Flatpak remote “{remote}”: {e}")
                    });
                }
            }
        }
    }
    pending
}

/// Enabled remote names from `flatpak remotes --columns=name,options`
/// (disabled remotes are already hidden without `--show-disabled`).
pub fn parse_flatpak_remotes(output: &str) -> Vec<&str> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let name = parts.next()?.trim();
            let disabled = parts
                .next()
                .unwrap_or("")
                .split(',')
                .any(|o| o.trim() == "disabled");
            (!name.is_empty() && !disabled && !name.starts_with('-')).then_some(name)
        })
        .collect()
}

/// Whether a `flatpak mask` pattern covers `ref_` (`KIND/ID/ARCH/BRANCH`).
/// A pattern is `[app/|runtime/]ID[/ARCH[/BRANCH]]`; missing or empty parts
/// match anything and `*` matches any run of characters.
pub fn flatpak_mask_matches(pattern: &str, ref_: &str) -> bool {
    let mut parts = ref_.splitn(4, '/');
    let (Some(kind), Some(id), Some(arch), Some(branch)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let (kind_pattern, rest) = if let Some(rest) = pattern.strip_prefix("app/") {
        (Some("app"), rest)
    } else if let Some(rest) = pattern.strip_prefix("runtime/") {
        (Some("runtime"), rest)
    } else {
        (None, pattern)
    };
    if kind_pattern.is_some_and(|k| k != kind) {
        return false;
    }
    let mut pats = rest.splitn(3, '/');
    let any =
        |p: Option<&str>, value: &str| p.is_none_or(|p| p.is_empty() || glob_matches(p, value));
    let id_pattern = pats.next().unwrap_or("");
    !id_pattern.is_empty()
        && glob_matches(id_pattern, id)
        && any(pats.next(), arch)
        && any(pats.next(), branch)
}

/// `*`-only glob match.
fn glob_matches(pattern: &str, value: &str) -> bool {
    let mut pieces = pattern.split('*');
    let first = pieces.next().unwrap_or("");
    let Some(mut rest) = value.strip_prefix(first) else {
        return false;
    };
    let pieces: Vec<&str> = pieces.collect();
    let Some((last, middle)) = pieces.split_last() else {
        return rest.is_empty();
    };
    for piece in middle {
        match rest.find(piece) {
            Some(at) => rest = &rest[at + piece.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// The ID part of a `KIND/ID/ARCH/BRANCH` ref.
fn flatpak_ref_id(ref_: &str) -> &str {
    ref_.split('/').nth(1).unwrap_or(ref_)
}

/// Returns `true` for a well-formed `app/` or `runtime/` ref
/// (`KIND/ID/ARCH/BRANCH`), safe to pass to `flatpak`.
pub fn is_valid_flatpak_ref(ref_: &str) -> bool {
    let mut parts = ref_.split('/');
    let (Some(kind), Some(id), Some(arch), Some(branch), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    let part_ok = |p: &str| {
        !p.is_empty()
            && p.len() <= 255
            && !p.starts_with(['-', '.'])
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    };
    matches!(kind, "app" | "runtime")
        && part_ok(id)
        && id.contains('.')
        && part_ok(arch)
        && part_ok(branch)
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
                id: String::new(),
                scope: None,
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
                id: String::new(),
                scope: None,
            })
        })
        .collect()
}

/// Parses `flatpak remote-ls --updates --columns=ref,name,version` for one
/// installation, taking current versions from `installed`. Runtimes get
/// their branch in the name, since several branches are often installed.
pub fn parse_flatpak_updates(
    output: &str,
    scope: FlatpakScope,
    installed: &[FlatpakInstalled],
) -> Vec<PendingUpdate> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let ref_ = parts.next()?.trim();
            if !is_valid_flatpak_ref(ref_) {
                return None;
            }
            let name = parts.next().unwrap_or("").trim();
            let available = parts.next().unwrap_or("").trim();
            let current = installed
                .iter()
                .find(|r| r.scope == scope && r.ref_ == ref_)
                .map(|r| r.version.as_str())
                .filter(|v| !v.is_empty());
            let mut name = if name.is_empty() {
                flatpak_ref_id(ref_).to_owned()
            } else {
                name.to_owned()
            };
            if ref_.starts_with("runtime/")
                && let Some(branch) = ref_.rsplit('/').next()
            {
                name = format!("{name} {branch}");
            }
            Some(PendingUpdate {
                name,
                current: current.unwrap_or("installed").to_owned(),
                available: if available.is_empty() || Some(available) == current {
                    "newer build".into()
                } else {
                    available.to_owned()
                },
                source: PackageSource::Flatpak,
                id: ref_.to_owned(),
                scope: Some(scope),
            })
        })
        .take(MAX_OUTPUT_PACKAGES)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_stdout_and_keeps_the_tail_of_stderr() {
        let progress = Arc::new(Mutex::new(None));
        let waker = Arc::new(Waker::new().unwrap());
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            "head -c 70000 /dev/zero | tr '\\0' x >&2; echo first; \
             echo ' last ' ; echo done >&2; exit 3",
        ]);
        let (code, stderr) = run_command_streaming(&mut command, None, &progress, &waker).unwrap();
        assert_eq!(code, 3);
        assert_eq!(stderr.len(), MAX_STDERR_BYTES);
        assert!(stderr.ends_with("xxdone\n"));
        assert_eq!(progress.lock().unwrap().as_deref(), Some("last"));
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
                id: String::new(),
                scope: None,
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

        let installed = parse_flatpak_list(
            "org.mozilla.firefox/x86_64/stable\tFirefox\t159.0\tuser\tuser,current\n\
             org.kde.Platform/x86_64/6.11\tKDE Application Platform\t\tsystem\tsystem,runtime\n",
        );
        let fp = parse_flatpak_updates(
            "app/org.mozilla.firefox/x86_64/stable\tFirefox\t160.0.2\n\
             runtime/org.kde.Platform/x86_64/6.11\tKDE Application Platform\t\n\
             not a ref\tJunk\t1\n",
            FlatpakScope::User,
            &installed,
        );
        assert_eq!(
            fp[0],
            PendingUpdate {
                name: "Firefox".into(),
                current: "159.0".into(),
                available: "160.0.2".into(),
                source: PackageSource::Flatpak,
                id: "app/org.mozilla.firefox/x86_64/stable".into(),
                scope: Some(FlatpakScope::User),
            }
        );
        // The runtime is installed system-wide, not for this user.
        assert_eq!(fp[1].name, "KDE Application Platform 6.11");
        assert_eq!(fp[1].current, "installed");
        assert_eq!(fp[1].available, "newer build");
        assert_eq!(fp.len(), 2);
    }

    #[test]
    fn lists_flatpak_refs_remotes_and_masks() {
        let refs = parse_flatpak_list(
            "org.blender.Blender/x86_64/stable\tBlender\t5.3\tsystem\tsystem,current\n\
             org.blender.Blender.Codecs/x86_64/stable\tCodecs\t\tsystem\tsystem,runtime\n\
             org.example.Odd/x86_64/stable\tOdd\t1\tcustom\tcurrent\n\
             org.flatpak.Builder/x86_64/stable\t\t1.4\tuser\tuser,current\n",
        );
        assert_eq!(refs.len(), 3);
        assert!(refs[0].is_app());
        assert_eq!(
            refs[1].ref_,
            "runtime/org.blender.Blender.Codecs/x86_64/stable"
        );
        assert!(!refs[1].is_app());
        assert_eq!(refs[2].name, "org.flatpak.Builder");
        assert_eq!(refs[2].scope, FlatpakScope::User);

        assert_eq!(
            parse_flatpak_remotes("flathub\t\npheonix\tdisabled\n--bad\t\nlan\tno-gpg-verify\n"),
            vec!["flathub", "lan"]
        );

        let kde = "runtime/org.kde.Platform/x86_64/6.11";
        assert!(flatpak_mask_matches(kde, kde));
        assert!(flatpak_mask_matches("org.kde.Platform", kde));
        assert!(flatpak_mask_matches("org.kde.*", kde));
        assert!(flatpak_mask_matches("org.kde.Platform//6.11", kde));
        assert!(flatpak_mask_matches("runtime/org.kde.Platform/x86_64", kde));
        assert!(!flatpak_mask_matches("app/org.kde.Platform", kde));
        assert!(!flatpak_mask_matches("org.kde.Platform//6.10", kde));
        assert!(!flatpak_mask_matches("org.gnome.*", kde));
        assert!(!flatpak_mask_matches("org.kde", kde));
        assert!(!flatpak_mask_matches("", kde));
    }

    #[test]
    fn validates_flatpak_refs() {
        assert!(is_valid_flatpak_ref(
            "app/org.mozilla.firefox/x86_64/stable"
        ));
        assert!(is_valid_flatpak_ref(
            "runtime/org.kde.Platform/x86_64/5.15-25.08"
        ));
        assert!(!is_valid_flatpak_ref("org.mozilla.firefox/x86_64/stable"));
        assert!(!is_valid_flatpak_ref("app/org.mozilla.firefox"));
        assert!(!is_valid_flatpak_ref("app/firefox/x86_64/stable"));
        assert!(!is_valid_flatpak_ref("app/--help.x/x86_64/stable"));
        assert!(!is_valid_flatpak_ref("app/org.x/x86_64/stable/extra"));
        assert!(!is_valid_flatpak_ref("app/org.x y/x86_64/stable"));
        assert!(!is_valid_flatpak_ref("bundle/org.x/x86_64/stable"));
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
        assert_eq!(
            terminal_update_command(Some(PackageManager::CrystalLinux), None, true).as_deref(),
            Some("run0 crystal-update && flatpak update")
        );
        assert_eq!(
            terminal_update_command(Some(PackageManager::RpmOstree), None, false).as_deref(),
            Some("rpm-ostree upgrade")
        );
        for image in [PackageManager::CrystalLinux, PackageManager::RpmOstree] {
            assert!(image.is_image());
            assert_eq!(PackageManager::from_id(image.as_id()), Some(image));
            assert_eq!(
                terminal_uninstall_command(Some(image), "bash", PackageSource::System),
                None
            );
            assert_eq!(
                terminal_uninstall_command(Some(image), "org.app.Id", PackageSource::Flatpak)
                    .as_deref(),
                Some("flatpak uninstall org.app.Id")
            );
        }

        let fp: Vec<InstalledPackage> = parse_flatpak_list(
            "org.mozilla.firefox/x86_64/stable\tFirefox\t160.0.2\tuser\tuser,current\n",
        )
        .iter()
        .map(FlatpakInstalled::to_package)
        .collect();
        assert_eq!(
            fp,
            vec![InstalledPackage {
                name: "Firefox".into(),
                id: "app/org.mozilla.firefox/x86_64/stable".into(),
                version: "160.0.2".into(),
                source: PackageSource::Flatpak,
                scope: Some(FlatpakScope::User),
            }]
        );
        assert_eq!(fp[0].source_label(), "Flatpak · user");

        assert_eq!(
            terminal_uninstall_command(
                Some(PackageManager::Pacman),
                "firefox",
                PackageSource::System
            )
            .as_deref(),
            Some("sudo pacman -Rs firefox")
        );
        assert_eq!(
            terminal_uninstall_command(
                Some(PackageManager::Pacman),
                "paru-bin",
                PackageSource::Aur
            )
            .as_deref(),
            Some("sudo pacman -Rs paru-bin")
        );
        assert_eq!(
            terminal_uninstall_command(Some(PackageManager::Apt), "curl", PackageSource::System)
                .as_deref(),
            Some("sudo apt remove curl")
        );
        assert_eq!(
            terminal_uninstall_command(Some(PackageManager::Dnf), "htop", PackageSource::System)
                .as_deref(),
            Some("sudo dnf remove htop")
        );
        assert_eq!(
            terminal_uninstall_command(None, "org.mozilla.firefox", PackageSource::Flatpak)
                .as_deref(),
            Some("flatpak uninstall org.mozilla.firefox")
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
    fn redacts_secrets() {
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
                    id: String::new(),
                    scope: None,
                },
                PendingUpdate {
                    name: "Firefox".into(),
                    current: "159.0".into(),
                    available: "160.0.2".into(),
                    source: PackageSource::Flatpak,
                    id: "app/org.mozilla.firefox/x86_64/stable".into(),
                    scope: Some(FlatpakScope::User),
                },
            ],
            installed: Vec::new(),
            total_installed: 0,
            checked_at: Some(1_700_000_000),
            error: None,
            staged: None,
            system_unlisted: false,
            image_status: None,
        };
        save_updates_cache(&path, &sample).unwrap();
        assert_eq!(load_updates_cache(&path), Some(sample));
        let image = UpdateSnapshot {
            manager: Some(PackageManager::CrystalLinux),
            staged: Some("261227.1200".into()),
            system_unlisted: true,
            checked_at: Some(1_700_000_000),
            image_status: Some(ImageStatus {
                running_version: Some("261226.0800".into()),
                pending_version: Some("261227.1200".into()),
                versions: vec![
                    ImageVersion {
                        version: "261227.1200".into(),
                        installed: true,
                        running: false,
                        pending: true,
                        available: false,
                    },
                    ImageVersion {
                        version: "261226.0800".into(),
                        installed: true,
                        running: true,
                        pending: false,
                        available: false,
                    },
                ],
                last_run: Some(LastUpdateRun {
                    result: "Succeeded".into(),
                    timestamp: "Sun 2026-12-27 12:00:00 UTC".into(),
                }),
            }),
            ..UpdateSnapshot::default()
        };
        save_updates_cache(&path, &image).unwrap();
        assert_eq!(load_updates_cache(&path), Some(image));

        // Caches written before refs were recorded still load.
        crystal_sys::fs::write(
            &path,
            "v=1\nchecked_at=1700000000\nmanager=pacman\naur_helper=\nhas_flatpak=1\nu=Flatpak\tFirefox\tinstalled\t160.0.2\n",
        )
        .unwrap();
        let old = load_updates_cache(&path).unwrap();
        assert_eq!(old.pending[0].id, "");
        assert_eq!(old.pending[0].scope, None);
        assert!(is_cache_fresh(1_700_000_000, 1_700_003_600));
        assert!(!is_cache_fresh(1_700_000_000, 1_700_007_200));
        assert!(!is_cache_fresh(1_700_000_500, 1_700_000_000));
        crystal_sys::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn detects_shared_flatpak_extensions_removed_by_unused() {
        let before = parse_flatpak_runtime_refs(
            "org.kde.Platform/x86_64/6.10\tflathub\n\
             org.kde.Platform.Locale/x86_64/6.10\tflathub\n\
             org.kde.Platform/x86_64/6.11\tflathub\n\
             org.kde.Platform.Locale/x86_64/6.11\tflathub\n\
             org.freedesktop.Platform.codecs-extra/x86_64/25.08-extra\tflathub\n\
             org.freedesktop.Platform.GL.default/x86_64/25.08-extra\tflathub\n\
             org.freedesktop.Platform.codecs-extra/x86_64/26.08-extra\tflathub\n",
        );
        // Removing 6.10 accidentally took 25.08-extra codecs and GL.default
        // even though 6.11 still declares both; 6.10's locale and 26.08-extra
        // are genuinely unused.
        let remaining = HashSet::from([
            "runtime/org.kde.Platform/x86_64/6.11".into(),
            "runtime/org.kde.Platform.Locale/x86_64/6.11".into(),
        ]);
        let kde_611_meta = "\
[Runtime]
name = org.kde.Platform

[Extension org.kde.Platform.Locale]
directory = share/runtime/locale
autodelete = true

[Extension org.freedesktop.Platform.GL]
versions = 25.08;25.08-extra;1.4
version = 1.4
subdirectories = true
autodelete = false

[Extension org.freedesktop.Platform.codecs-extra]
directory = lib/x86_64-linux-gnu/codecs-extra
version = 25.08-extra
autodelete = true
";
        let lost = shared_extensions_removed(&before, &remaining, |ref_| {
            (ref_ == "runtime/org.kde.Platform/x86_64/6.11").then(|| kde_611_meta.to_owned())
        });
        assert_eq!(
            lost,
            vec![
                FlatpakRuntimeRef {
                    ref_: "runtime/org.freedesktop.Platform.codecs-extra/x86_64/25.08-extra".into(),
                    origin: "flathub".into(),
                },
                FlatpakRuntimeRef {
                    ref_: "runtime/org.freedesktop.Platform.GL.default/x86_64/25.08-extra".into(),
                    origin: "flathub".into(),
                },
            ]
        );
    }
}
