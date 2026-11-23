//! Live storage capacity, mounted volumes, category usage, and cleanup
//! (Trash and user cache) for Refract's Storage page.
//!
//! Filesystem capacity (`statvfs`) and mounted volumes (`/proc/mounts`) are
//! read synchronously when the page opens. Directory walks run once on a single
//! cancellable worker thread and wake the UI through `crystal_sys::poll::Waker`,
//! so the page makes zero wakeups while idle and leaves no background work
//! behind when closed.

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::fs::{self, FsSpace};
use crystal_sys::poll::Waker;
use crystal_ui::userdirs::{self, UserDir};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const MAX_WALK_DEPTH: usize = 32;
const MAX_WALK_ENTRIES: usize = 200_000;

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
}

/// Live storage state held only while the Storage page is open.
pub struct Storage {
    /// Capacity of the primary filesystem (backing `$HOME`, or `/` as fallback).
    pub primary: Option<FsSpace>,
    /// Mount point label for the primary filesystem.
    pub primary_mount: String,
    /// Real mounted volumes from `/proc/mounts`, deduplicated by device.
    pub volumes: Vec<Volume>,
    /// Category breakdown, Trash summary, and cache size once scanned.
    pub breakdown: Option<StorageBreakdown>,
    /// Whether a background scan is currently running.
    pub scanning: bool,
    waker: Arc<Waker>,
    cancel: Arc<AtomicBool>,
    result: Arc<Mutex<Option<StorageBreakdown>>>,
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
            waker,
            cancel: Arc::new(AtomicBool::new(false)),
            result: Arc::new(Mutex::new(None)),
        };
        storage.refresh();
        Some(storage)
    }

    /// Re-reads filesystem capacity and mounted volumes immediately, then
    /// starts a fresh bounded background scan of user categories, Trash, and
    /// temporary cache files.
    pub fn refresh(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut slot) = self.result.lock() {
            *slot = None;
        }
        self.read_volumes();
        self.spawn_scan();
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

    fn spawn_scan(&mut self) {
        self.scanning = true;
        let cancel = Arc::clone(&self.cancel);
        let waker = Arc::clone(&self.waker);
        let result = Arc::clone(&self.result);
        let spawned = std::thread::Builder::new()
            .name("refract-storage".into())
            .spawn(move || {
                let breakdown = scan_breakdown(&cancel);
                if !cancel.load(Ordering::Relaxed) {
                    if let Ok(mut slot) = result.lock() {
                        *slot = Some(breakdown);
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

    /// Drains the waker and collects a finished scan, returning whether the
    /// view should repaint.
    pub fn poll_ready(&mut self) -> bool {
        let _ = self.waker.drain();
        let next = self.result.lock().ok().and_then(|mut slot| slot.take());
        if let Some(breakdown) = next {
            self.breakdown = Some(breakdown);
            self.scanning = false;
            true
        } else {
            false
        }
    }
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
    let mut seen_devices = HashSet::new();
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
        if !seen_devices.insert(device.to_owned()) || !seen_mounts.insert(mount.clone()) {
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
        let (bytes, truncated) = dir_size(&cache, cancel, MAX_WALK_DEPTH, MAX_WALK_ENTRIES);
        breakdown.temp_bytes = bytes;
        breakdown.truncated |= truncated;
    }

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

/// Removes cached files inside `$XDG_CACHE_HOME` (`~/.cache`), skipping busy
/// or unwritable entries. Returns `(entries_removed, bytes_freed)`.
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
    clean_dir_contents(&canonical)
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
}
