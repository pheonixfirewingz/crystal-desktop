//! Live storage capacity, mounted volumes, category usage, and cleanup
//! (Trash and user cache) for Refract's Storage page.
//!
//! Filesystem capacity (`statvfs`) and mounted volumes (`/proc/mounts`) are
//! read synchronously when the page opens. Directory walks run on a single
//! cancellable worker thread, cache their result for two hours in
//! `$XDG_STATE_HOME/crystal/storage-scan.cache`, and wake the UI through
//! `crystal_sys::poll::Waker`, so the page avoids repeated disk walks and makes
//! zero wakeups while idle.

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::fs::{self, FsSpace};
use crystal_sys::poll::Waker;
use crystal_ui::userdirs::{self, UserDir};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_WALK_DEPTH: usize = 32;
const MAX_WALK_ENTRIES: usize = 200_000;

/// How long a completed category scan is reused before recalculating (2 hours).
pub const CACHE_TTL_SECS: u64 = 2 * 60 * 60;

/// Minimum age of a cached file before Temporary files cleanup will remove it
/// (24 hours), avoiding active caches of running apps.
const TEMP_MIN_AGE_SECS: u64 = 24 * 60 * 60;

/// Top-level directories inside `$XDG_CACHE_HOME` that hold live GPU/system
/// runtime caches and are never deleted by automatic cleanup.
const PROTECTED_CACHE_DIRS: &[&str] = &[
    "dconf",
    "fontconfig",
    "gstreamer-1.0",
    "mesa_shader_cache",
    "mesa_shader_cache_db",
    "mesa_shader_cache_sf",
    "nvidia",
    "pipewire",
    "radv_builtin_shaders64",
    "wireplumber",
];

/// One real mounted volume shown on the Storage page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub mount_point: String,
    pub device: String,
    pub fs_type: String,
    pub space: FsSpace,
}

/// FreeDesktop Trash summary (`$XDG_DATA_HOME/Trash/files`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrashSummary {
    pub items: usize,
    pub bytes: u64,
}

/// Per-category byte totals computed by the background scanner.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StorageBreakdown {
    pub apps_bytes: u64,
    pub documents_bytes: u64,
    pub pictures_bytes: u64,
    pub downloads_bytes: u64,
    pub trash: TrashSummary,
    pub temp_bytes: u64,
    /// True if any directory walk hit the entry or depth cap.
    pub truncated: bool,
    /// Unix timestamp (seconds) when this breakdown was calculated.
    pub scanned_at: u64,
}

struct WorkerOutput {
    breakdown: StorageBreakdown,
    status: Option<String>,
}

/// Live storage state held only while the Storage page is open.
pub struct Storage {
    /// Capacity of the primary filesystem (backing `$HOME`, or `/` as fallback).
    pub primary: Option<FsSpace>,
    /// Mount point label for the primary filesystem.
    pub primary_mount: String,
    /// Real mounted volumes from `/proc/mounts`, deduplicated by device.
    pub volumes: Vec<Volume>,
    /// Category breakdown, Trash summary, and cache size once scanned or cached.
    pub breakdown: Option<StorageBreakdown>,
    /// Whether a background scan or cleanup is currently running.
    pub scanning: bool,
    /// Monotonic deadline when the current cached breakdown expires (2 hours
    /// after `scanned_at`). `None` while scanning or when no cache is present.
    next_refresh: Option<Instant>,
    waker: Arc<Waker>,
    cancel: Arc<AtomicBool>,
    result: Arc<Mutex<Option<WorkerOutput>>>,
}

impl Storage {
    pub fn open() -> Option<Self> {
        let waker = Arc::new(Waker::new().ok()?);
        let mut storage = Self {
            primary: None,
            primary_mount: "/".into(),
            volumes: Vec::new(),
            breakdown: None,
            scanning: false,
            next_refresh: None,
            waker,
            cancel: Arc::new(AtomicBool::new(false)),
            result: Arc::new(Mutex::new(None)),
        };
        storage.read_volumes();
        let now = now_unix_secs();
        if let Some(cached) = cache_path().and_then(|p| load_cache(&p)) {
            let remaining = cache_remaining_secs(cached.scanned_at, now);
            storage.breakdown = Some(cached);
            if remaining > 0 {
                storage.next_refresh = Some(Instant::now() + Duration::from_secs(remaining));
                return Some(storage);
            }
        }
        storage.spawn_job(None);
        Some(storage)
    }

    /// Re-reads filesystem capacity and mounted volumes immediately, then
    /// starts a fresh bounded background scan of user categories, Trash, and
    /// temporary cache files (bypassing the 2-hour cache).
    pub fn refresh(&mut self) {
        self.start_job(None);
    }

    /// Empties the Trash on the background worker thread and rescans.
    pub fn start_empty_trash(&mut self) {
        self.start_job(Some(CleanupAction::EmptyTrash));
    }

    /// Cleans stale, unused temporary cache files on the background worker
    /// thread and rescans.
    pub fn start_clean_temp(&mut self) {
        self.start_job(Some(CleanupAction::CleanTemp));
    }

    fn start_job(&mut self, action: Option<CleanupAction>) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        self.next_refresh = None;
        if let Ok(mut slot) = self.result.lock() {
            *slot = None;
        }
        self.read_volumes();
        self.spawn_job(action);
    }

    /// Monotonic deadline for the next automatic 2-hour recalculation.
    pub fn next_deadline(&self) -> Option<Instant> {
        self.next_refresh
    }

    /// Age of the current breakdown in seconds, if one is loaded.
    pub fn cache_age_secs(&self) -> Option<u64> {
        let scanned_at = self.breakdown.as_ref()?.scanned_at;
        Some(now_unix_secs().saturating_sub(scanned_at))
    }

    fn read_volumes(&mut self) {
        let home = home_dir();
        let probe = home.as_deref().unwrap_or_else(|| Path::new("/"));
        self.primary = fs::statvfs(probe)
            .ok()
            .or_else(|| fs::statvfs(Path::new("/")).ok());

        let mounts = std::fs::read_to_string("/proc/mounts")
            .map(|text| parse_mounts(&text))
            .unwrap_or_default();
        self.volumes = mounts
            .into_iter()
            .filter_map(|(device, mount_point, fs_type)| {
                let space = fs::statvfs(Path::new(&mount_point)).ok()?;
                (space.total_bytes > 0).then_some(Volume {
                    mount_point,
                    device,
                    fs_type,
                    space,
                })
            })
            .collect();

        // Pick the longest matching mount point for `$HOME` (or `/`).
        let probe_str = probe.to_string_lossy();
        self.primary_mount = self
            .volumes
            .iter()
            .filter(|v| {
                v.mount_point == "/"
                    || probe_str == v.mount_point
                    || probe_str.starts_with(&format!("{}/", v.mount_point))
            })
            .max_by_key(|v| v.mount_point.len())
            .map_or_else(|| "/".into(), |v| v.mount_point.clone());
    }

    fn spawn_job(&mut self, action: Option<CleanupAction>) {
        self.scanning = true;
        let cancel = Arc::clone(&self.cancel);
        let waker = Arc::clone(&self.waker);
        let result = Arc::clone(&self.result);
        let spawned = std::thread::Builder::new()
            .name("refract-storage".into())
            .spawn(move || {
                let status = action.map(|action| match action {
                    CleanupAction::EmptyTrash => match empty_trash() {
                        Ok((items, bytes)) => format!(
                            "Emptied Trash ({items} {}, {} freed).",
                            if items == 1 { "item" } else { "items" },
                            format_bytes(bytes)
                        ),
                        Err(error) => error.to_string(),
                    },
                    CleanupAction::CleanTemp => match clean_temp() {
                        Ok((_, bytes)) => {
                            format!("Cleaned temporary files ({} freed).", format_bytes(bytes))
                        }
                        Err(error) => error.to_string(),
                    },
                });
                let breakdown = scan_breakdown(&cancel);
                if !cancel.load(Ordering::Relaxed) {
                    if let Ok(mut slot) = result.lock() {
                        *slot = Some(WorkerOutput { breakdown, status });
                    }
                    waker.wake();
                }
            });
        if spawned.is_err() {
            self.scanning = false;
        }
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.waker.as_fd()
    }

    /// Drains the waker and collects a finished scan/cleanup, returning
    /// `(changed, optional_status_message)`.
    pub fn poll_ready(&mut self) -> (bool, Option<String>) {
        let _ = self.waker.drain();
        let next = self.result.lock().ok().and_then(|mut slot| slot.take());
        if let Some(output) = next {
            if let Some(path) = cache_path() {
                let _ = save_cache(&path, &output.breakdown);
            }
            self.read_volumes();
            self.breakdown = Some(output.breakdown);
            self.scanning = false;
            self.next_refresh = Some(Instant::now() + Duration::from_secs(CACHE_TTL_SECS));
            (true, output.status)
        } else {
            (false, None)
        }
    }
}

#[derive(Clone, Copy)]
enum CleanupAction {
    EmptyTrash,
    CleanTemp,
}

impl Drop for Storage {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// Formats raw bytes as `1.2 TB`, `48.2 GB`, `340 MB`, `12 KB`, or `0 B`.
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const TIB: f64 = 1024.0 * 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format_unit(b / TIB, "TB")
    } else if b >= GIB {
        format_unit(b / GIB, "GB")
    } else if b >= MIB {
        format_unit(b / MIB, "MB")
    } else if b >= KIB {
        format!("{:.0} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn format_unit(value: f64, unit: &str) -> String {
    if value >= 100.0 {
        format!("{value:.0} {unit}")
    } else {
        let text = format!("{value:.1}");
        let trimmed = text.strip_suffix(".0").unwrap_or(&text);
        format!("{trimmed} {unit}")
    }
}

/// Parses `/proc/mounts` into deduplicated real `(device, mount_point, fs_type)`
/// entries, sorted with `/` first, then `/home`, then alphabetically.
pub fn parse_mounts(contents: &str) -> Vec<(String, String, String)> {
    const IGNORED_FS: &[&str] = &[
        "autofs",
        "binfmt_misc",
        "bpf",
        "cgroup",
        "cgroup2",
        "configfs",
        "debugfs",
        "devpts",
        "devtmpfs",
        "efivarfs",
        "fuse.gvfsd-fuse",
        "fuse.portal",
        "fuse.rclone",
        "fusectl",
        "hugetlbfs",
        "mqueue",
        "nsfs",
        "overlay",
        "proc",
        "pstore",
        "ramfs",
        "rpc_pipefs",
        "securityfs",
        "squashfs",
        "sysfs",
        "tmpfs",
        "tracefs",
    ];
    let mut seen_devices: HashSet<&str> = HashSet::new();
    let mut seen_mounts = HashSet::new();
    let mut mounts = Vec::new();
    for line in contents.lines() {
        let mut fields = line.split_whitespace();
        let (Some(device), Some(raw_mount), Some(fs_type)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if IGNORED_FS.contains(&fs_type) {
            continue;
        }
        if !device.starts_with('/') && !fs_type.starts_with("nfs") && fs_type != "cifs" {
            continue;
        }
        let mount = unescape_mount_path(raw_mount);
        if mount.starts_with("/snap/") || mount.starts_with("/var/lib/docker/") {
            continue;
        }
        if !seen_devices.insert(device) || !seen_mounts.insert(mount.clone()) {
            continue;
        }
        mounts.push((device.to_owned(), mount, fs_type.to_owned()));
    }
    mounts.sort_by(|a, b| {
        let rank = |m: &str| match m {
            "/" => 0,
            "/home" => 1,
            _ => 2,
        };
        rank(&a.1).cmp(&rank(&b.1)).then_with(|| a.1.cmp(&b.1))
    });
    mounts
}

fn unescape_mount_path(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 3 < bytes.len() {
            let oct = &raw[i + 1..i + 4];
            if let Ok(val) = u8::from_str_radix(oct, 8) {
                out.push(val as char);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn data_home() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".local/share")))
}

fn cache_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".cache")))
}

fn state_home() -> Option<PathBuf> {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".local/state")))
}

fn cache_path() -> Option<PathBuf> {
    Some(state_home()?.join("crystal/storage-scan.cache"))
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

/// Seconds left before a scan taken at `scanned_at` expires, or 0 if stale
/// (including clock jumps into the future).
pub fn cache_remaining_secs(scanned_at: u64, now: u64) -> u64 {
    if scanned_at == 0 || scanned_at > now.saturating_add(60) {
        return 0;
    }
    CACHE_TTL_SECS.saturating_sub(now.saturating_sub(scanned_at))
}

/// Formats a cache age in seconds as `Just now`, `14 min ago`, or `1 h 20 min ago`.
pub fn format_age(age_secs: u64) -> String {
    if age_secs < 60 {
        "Just now".into()
    } else if age_secs < 3600 {
        format!("{} min ago", age_secs / 60)
    } else {
        let hours = age_secs / 3600;
        let mins = (age_secs % 3600) / 60;
        if mins == 0 {
            format!("{hours} h ago")
        } else {
            format!("{hours} h {mins} min ago")
        }
    }
}

pub fn save_cache(path: &Path, breakdown: &StorageBreakdown) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let body = format!(
        "v=1\nscanned_at={}\napps={}\ndocuments={}\npictures={}\ndownloads={}\ntrash_items={}\ntrash_bytes={}\ntemp={}\ntruncated={}\n",
        breakdown.scanned_at,
        breakdown.apps_bytes,
        breakdown.documents_bytes,
        breakdown.pictures_bytes,
        breakdown.downloads_bytes,
        breakdown.trash.items,
        breakdown.trash.bytes,
        breakdown.temp_bytes,
        u8::from(breakdown.truncated),
    );
    let tmp = path.with_extension("cache.tmp");
    fs::write(&tmp, body)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn load_cache(path: &Path) -> Option<StorageBreakdown> {
    let text = fs::read_to_string(path).ok()?;
    let mut b = StorageBreakdown::default();
    let mut version_ok = false;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k {
            "v" => version_ok = v == "1",
            "scanned_at" => b.scanned_at = v.parse().ok()?,
            "apps" => b.apps_bytes = v.parse().ok()?,
            "documents" => b.documents_bytes = v.parse().ok()?,
            "pictures" => b.pictures_bytes = v.parse().ok()?,
            "downloads" => b.downloads_bytes = v.parse().ok()?,
            "trash_items" => b.trash.items = v.parse().ok()?,
            "trash_bytes" => b.trash.bytes = v.parse().ok()?,
            "temp" => b.temp_bytes = v.parse().ok()?,
            "truncated" => b.truncated = v == "1",
            _ => {}
        }
    }
    (version_ok && b.scanned_at > 0).then_some(b)
}

fn scan_breakdown(cancel: &AtomicBool) -> StorageBreakdown {
    let mut breakdown = StorageBreakdown::default();
    let mut visited_roots = HashSet::new();

    let mut measure_paths = |paths: &[PathBuf]| -> u64 {
        let mut total = 0u64;
        for path in paths {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let Ok(canonical) = fs::canonicalize(path) else {
                continue;
            };
            if !visited_roots.insert(canonical.clone()) {
                continue;
            }
            let (bytes, truncated) = dir_size(&canonical, cancel, MAX_WALK_DEPTH, MAX_WALK_ENTRIES);
            total = total.saturating_add(bytes);
            breakdown.truncated |= truncated;
        }
        total
    };

    if let Some(home) = home_dir() {
        let xdg = userdirs::load(&home);
        let dir_for = |target: UserDir| {
            xdg.iter()
                .find(|(d, _)| *d == target)
                .map(|(_, p)| p.clone())
        };

        let mut app_dirs = vec![
            home.join("Applications"),
            home.join(".local/bin"),
            home.join(".local/opt"),
            home.join(".local/share/flatpak"),
            home.join(".local/share/applications"),
        ];
        if Path::new("/opt").is_dir() {
            app_dirs.push(PathBuf::from("/opt"));
        }
        breakdown.apps_bytes = measure_paths(&app_dirs);

        let doc_dirs: Vec<PathBuf> = [
            UserDir::Documents,
            UserDir::Desktop,
            UserDir::Projects,
            UserDir::Templates,
        ]
        .into_iter()
        .filter_map(&dir_for)
        .collect();
        breakdown.documents_bytes = measure_paths(&doc_dirs);

        let pic_dirs: Vec<PathBuf> = [UserDir::Pictures, UserDir::Videos, UserDir::Music]
            .into_iter()
            .filter_map(&dir_for)
            .collect();
        breakdown.pictures_bytes = measure_paths(&pic_dirs);

        let dl_dirs: Vec<PathBuf> = dir_for(UserDir::Downloads).into_iter().collect();
        breakdown.downloads_bytes = measure_paths(&dl_dirs);
    }

    if let Some(data) = data_home() {
        let trash_files = data.join("Trash/files");
        if trash_files.is_dir() && !cancel.load(Ordering::Relaxed) {
            let items = fs::read_dir(&trash_files)
                .map(|entries| entries.flatten().count())
                .unwrap_or(0);
            let (bytes, truncated) =
                dir_size(&trash_files, cancel, MAX_WALK_DEPTH, MAX_WALK_ENTRIES);
            breakdown.trash = TrashSummary { items, bytes };
            breakdown.truncated |= truncated;
        }
    }

    if let Some(cache) = cache_home()
        && cache.is_dir()
        && !cancel.load(Ordering::Relaxed)
    {
        let (bytes, truncated) = scan_cleanable_temp(&cache, cancel, SystemTime::now());
        breakdown.temp_bytes = bytes;
        breakdown.truncated |= truncated;
    }

    breakdown.scanned_at = now_unix_secs();
    breakdown
}

/// Sums regular file sizes under `root` without following symlinks.
/// Returns `(bytes, truncated)`.
pub fn dir_size(
    root: &Path,
    cancel: &AtomicBool,
    max_depth: usize,
    max_entries: usize,
) -> (u64, bool) {
    let mut total = 0u64;
    let mut visited = 0usize;
    let mut truncated = false;
    let mut stack = vec![(root.to_path_buf(), 0usize)];

    while let Some((path, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return (total, true);
        }
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return (total, true);
            }
            visited += 1;
            if visited > max_entries {
                truncated = true;
                return (total, truncated);
            }
            if let Ok(ft) = entry.file_type() {
                if ft.is_symlink() {
                    continue;
                }
                if ft.is_dir() {
                    if depth < max_depth {
                        stack.push((entry.path(), depth + 1));
                    } else {
                        truncated = true;
                    }
                    continue;
                }
                if ft.is_file() {
                    if let Ok(meta) = entry.metadata() {
                        total = total.saturating_add(meta.len());
                    }
                    continue;
                }
                continue;
            }
            let entry_path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&entry_path) else {
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_file() {
                total = total.saturating_add(meta.len());
            } else if ft.is_dir() {
                if depth < max_depth {
                    stack.push((entry_path, depth + 1));
                } else {
                    truncated = true;
                }
            }
        }
    }
    (total, truncated)
}

/// Permanently removes every item in the user's FreeDesktop Trash.
/// Returns `(items_removed, bytes_freed)`.
pub fn empty_trash() -> io::Result<(usize, u64)> {
    let data = data_home()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No XDG data directory"))?;
    empty_trash_at(&data.join("Trash"))
}

pub fn empty_trash_at(trash_root: &Path) -> io::Result<(usize, u64)> {
    let files = trash_root.join("files");
    let info = trash_root.join("info");
    let (items, bytes) = if files.is_dir() {
        clean_dir_contents(&files)?
    } else {
        (0, 0)
    };
    if info.is_dir() {
        let _ = clean_dir_contents(&info);
    }
    Ok((items, bytes))
}

/// Removes stale, unused cached files inside `$XDG_CACHE_HOME` (`~/.cache`),
/// skipping protected GPU/system runtime caches, files modified within the last
/// 24 hours, and any file currently open or memory-mapped by a running process.
/// Returns `(files_removed, bytes_freed)`.
pub fn clean_temp() -> io::Result<(usize, u64)> {
    let cache = cache_home()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "No user cache directory"))?;
    let canonical = fs::canonicalize(&cache)?;
    if canonical == Path::new("/")
        || home_dir()
            .and_then(|h| fs::canonicalize(h).ok())
            .is_some_and(|h| h == canonical)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Refusing to clean unsafe cache path",
        ));
    }
    clean_stale_temp_at(
        &canonical,
        SystemTime::now(),
        &in_use_paths_under(&canonical),
    )
}

fn is_protected_cache_entry(name: &std::ffi::OsStr) -> bool {
    name.to_str()
        .is_some_and(|name| PROTECTED_CACHE_DIRS.contains(&name))
}

/// Collects file paths under `prefix` that are currently open or memory-mapped
/// by any readable process in `/proc`, so cleanup never unlinks active mmap
/// backing files (which would cause `SIGBUS` in running apps).
fn in_use_paths_under(prefix: &Path) -> HashSet<PathBuf> {
    let mut in_use = HashSet::new();
    let Ok(prefix_str) = prefix.to_str().ok_or(()) else {
        return in_use;
    };
    let Ok(proc_entries) = fs::read_dir("/proc") else {
        return in_use;
    };
    for entry in proc_entries.flatten().take(4096) {
        let is_pid = entry
            .file_name()
            .to_str()
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
        if !is_pid {
            continue;
        }
        let proc_dir = entry.path();
        if let Ok(file) = fs::File::open(proc_dir.join("maps")) {
            use std::io::BufRead;
            let mut reader = io::BufReader::new(file);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                let trimmed = line.trim_end_matches(['\n', '\r']);
                if let Some(pos) = trimmed.find('/') {
                    let path = trimmed[pos..].trim_end_matches(" (deleted)");
                    if path.starts_with(prefix_str) {
                        in_use.insert(PathBuf::from(path));
                    }
                }
                line.clear();
            }
        }
        if let Ok(fds) = fs::read_dir(proc_dir.join("fd")) {
            for fd in fds.flatten().take(1024) {
                if let Ok(target) = std::fs::read_link(fd.path())
                    && target.starts_with(prefix)
                {
                    in_use.insert(target);
                }
            }
        }
    }
    in_use
}

fn is_stale_file(meta: &fs::Metadata, now: SystemTime) -> bool {
    let Ok(modified) = meta.modified() else {
        return false;
    };
    now.duration_since(modified)
        .is_ok_and(|age| age.as_secs() >= TEMP_MIN_AGE_SECS)
}

/// Measures cleanable stale cache bytes under `cache_root` using the same rules
/// as [`clean_temp`].
pub fn scan_cleanable_temp(cache_root: &Path, cancel: &AtomicBool, now: SystemTime) -> (u64, bool) {
    let canonical = fs::canonicalize(cache_root).unwrap_or_else(|_| cache_root.to_path_buf());
    let in_use = in_use_paths_under(&canonical);
    let mut total = 0u64;
    let mut visited = 0usize;
    let mut truncated = false;
    let mut stack = Vec::new();

    let Ok(top_entries) = fs::read_dir(&canonical) else {
        return (0, false);
    };
    for entry in top_entries.flatten() {
        if is_protected_cache_entry(&entry.file_name()) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_file() {
            if is_stale_file(&meta, now) && !in_use.contains(&path) {
                total = total.saturating_add(meta.len());
            }
        } else if ft.is_dir() {
            stack.push((path, 1usize));
        }
    }

    while let Some((dir, depth)) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return (total, true);
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return (total, true);
            }
            visited += 1;
            if visited > MAX_WALK_ENTRIES {
                truncated = true;
                return (total, truncated);
            }
            if let Ok(ft) = entry.file_type() {
                if ft.is_symlink() {
                    continue;
                }
                if ft.is_dir() {
                    if depth < MAX_WALK_DEPTH {
                        stack.push((entry.path(), depth + 1));
                    } else {
                        truncated = true;
                    }
                    continue;
                }
                if !ft.is_file() {
                    continue;
                }
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_file() {
                if is_stale_file(&meta, now) && !in_use.contains(&path) {
                    total = total.saturating_add(meta.len());
                }
            } else if ft.is_dir() {
                if depth < MAX_WALK_DEPTH {
                    stack.push((path, depth + 1));
                } else {
                    truncated = true;
                }
            }
        }
    }
    (total, truncated)
}

/// Removes stale, unused regular files under `cache_root` and prunes empty
/// subdirectories without deleting active/protected app caches.
pub fn clean_stale_temp_at(
    cache_root: &Path,
    now: SystemTime,
    in_use: &HashSet<PathBuf>,
) -> io::Result<(usize, u64)> {
    let mut removed = 0usize;
    let mut freed = 0u64;
    let mut dirs_to_prune = Vec::new();
    let mut stack = Vec::new();

    for entry in fs::read_dir(cache_root)? {
        let Ok(entry) = entry else {
            continue;
        };
        if is_protected_cache_entry(&entry.file_name()) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let ft = meta.file_type();
        if ft.is_symlink() {
            continue;
        }
        if ft.is_file() {
            if is_stale_file(&meta, now)
                && !in_use.contains(&path)
                && fs::remove_file(&path).is_ok()
            {
                removed += 1;
                freed = freed.saturating_add(meta.len());
            }
        } else if ft.is_dir() {
            stack.push((path.clone(), 1usize));
            dirs_to_prune.push(path);
        }
    }

    let mut visited = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_WALK_ENTRIES {
                break;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let ft = meta.file_type();
            if ft.is_symlink() {
                continue;
            }
            if ft.is_file() {
                if is_stale_file(&meta, now)
                    && !in_use.contains(&path)
                    && fs::remove_file(&path).is_ok()
                {
                    removed += 1;
                    freed = freed.saturating_add(meta.len());
                }
            } else if ft.is_dir() && depth < MAX_WALK_DEPTH {
                stack.push((path.clone(), depth + 1));
                dirs_to_prune.push(path);
            }
        }
    }

    // Remove now-empty subdirectories bottom-up (`remove_dir` fails harmlessly
    // if any live/recent file remains inside).
    for dir in dirs_to_prune.into_iter().rev() {
        let _ = std::fs::remove_dir(&dir);
    }
    Ok((removed, freed))
}

/// Deletes all direct children of `dir` without following symlinks, skipping
/// entries that fail to delete. Returns `(removed_entries, freed_bytes)`.
pub fn clean_dir_contents(dir: &Path) -> io::Result<(usize, u64)> {
    let cancel = AtomicBool::new(false);
    let mut removed = 0usize;
    let mut freed = 0u64;
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let ft = meta.file_type();
        let size = if ft.is_file() {
            meta.len()
        } else if ft.is_dir() {
            dir_size(&path, &cancel, MAX_WALK_DEPTH, MAX_WALK_ENTRIES).0
        } else {
            0
        };
        let result = if ft.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        if result.is_ok() {
            removed += 1;
            freed = freed.saturating_add(size);
        }
    }
    Ok((removed, freed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bytes_cleanly() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(4 * 1024), "4 KB");
        assert_eq!(format_bytes(12 * 1024 * 1024), "12 MB");
        assert_eq!(format_bytes(1_536 * 1024 * 1024), "1.5 GB");
        assert_eq!(format_bytes(256 * 1024 * 1024 * 1024), "256 GB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024 * 1024), "2 TB");
    }

    #[test]
    fn parses_and_deduplicates_real_mounts() {
        let sample = "\
proc /proc proc rw,nosuid,nodev,noexec,relatime 0 0
tmpfs /run tmpfs rw,nosuid,nodev 0 0
/dev/nvme0n1p2 / ext4 rw,relatime 0 0
/dev/nvme0n1p2 /var/tmp ext4 rw,relatime 0 0
/dev/nvme0n1p3 /home btrfs rw,relatime 0 0
/dev/sda1 /media/user/My\\040Drive exfat rw 0 0
/dev/loop0 /snap/core/1 squashfs ro 0 0
";
        let mounts = parse_mounts(sample);
        assert_eq!(
            mounts,
            vec![
                ("/dev/nvme0n1p2".into(), "/".into(), "ext4".into()),
                ("/dev/nvme0n1p3".into(), "/home".into(), "btrfs".into()),
                (
                    "/dev/sda1".into(),
                    "/media/user/My Drive".into(),
                    "exfat".into()
                ),
            ]
        );
    }

    #[test]
    fn dir_size_and_cleanup_work_on_temp_tree() {
        let root =
            std::env::temp_dir().join(format!("crystal-refract-storage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let trash = root.join("Trash");
        let files = trash.join("files");
        let info = trash.join("info");
        fs::create_dir_all(files.join("folder")).unwrap();
        fs::create_dir_all(&info).unwrap();
        fs::write(files.join("a.txt"), vec![0u8; 100]).unwrap();
        fs::write(files.join("folder/b.txt"), vec![0u8; 250]).unwrap();
        fs::write(info.join("a.txt.trashinfo"), b"[Trash Info]\n").unwrap();

        let cancel = AtomicBool::new(false);
        let (bytes, truncated) = dir_size(&files, &cancel, 8, 100);
        assert_eq!(bytes, 350);
        assert!(!truncated);

        let (removed, freed) = empty_trash_at(&trash).unwrap();
        assert_eq!(removed, 2);
        assert_eq!(freed, 350);
        assert_eq!(fs::read_dir(&files).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&info).unwrap().count(), 0);

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn cache_round_trips_and_enforces_two_hour_ttl() {
        let root =
            std::env::temp_dir().join(format!("crystal-refract-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let path = root.join("storage-scan.cache");
        let sample = StorageBreakdown {
            apps_bytes: 1_000,
            documents_bytes: 2_000,
            pictures_bytes: 3_000,
            downloads_bytes: 4_000,
            trash: TrashSummary {
                items: 5,
                bytes: 500,
            },
            temp_bytes: 6_000,
            truncated: true,
            scanned_at: 1_700_000_000,
        };
        save_cache(&path, &sample).unwrap();
        assert_eq!(load_cache(&path), Some(sample));

        assert_eq!(
            cache_remaining_secs(1_700_000_000, 1_700_000_000),
            CACHE_TTL_SECS
        );
        assert_eq!(cache_remaining_secs(1_700_000_000, 1_700_003_600), 3600);
        assert_eq!(cache_remaining_secs(1_700_000_000, 1_700_007_200), 0);
        assert_eq!(cache_remaining_secs(1_700_000_500, 1_700_000_000), 0);
        assert_eq!(format_age(10), "Just now");
        assert_eq!(format_age(900), "15 min ago");
        assert_eq!(format_age(3600), "1 h ago");
        assert_eq!(format_age(4500), "1 h 15 min ago");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn clean_stale_temp_skips_protected_recent_and_in_use_files() {
        let root =
            std::env::temp_dir().join(format!("crystal-refract-temp-clean-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("mesa_shader_cache")).unwrap();
        fs::create_dir_all(root.join("app_cache")).unwrap();
        let protected = root.join("mesa_shader_cache/index");
        let in_use_file = root.join("app_cache/mapped.bin");
        let stale_file = root.join("app_cache/old.tmp");
        fs::write(&protected, vec![0u8; 500]).unwrap();
        fs::write(&in_use_file, vec![0u8; 300]).unwrap();
        fs::write(&stale_file, vec![0u8; 200]).unwrap();

        let in_use = HashSet::from([in_use_file.clone()]);
        // At "now", all files are fresh (< 24h), so nothing is removed.
        let (removed, freed) = clean_stale_temp_at(&root, SystemTime::now(), &in_use).unwrap();
        assert_eq!((removed, freed), (0, 0));

        // 48 hours later, only the unmapped file outside protected dirs is removed.
        let future = SystemTime::now() + Duration::from_secs(48 * 60 * 60);
        let (removed, freed) = clean_stale_temp_at(&root, future, &in_use).unwrap();
        assert_eq!((removed, freed), (1, 200));
        assert!(protected.exists());
        assert!(in_use_file.exists());
        assert!(!stale_file.exists());

        fs::remove_dir_all(&root).unwrap();
    }
}
