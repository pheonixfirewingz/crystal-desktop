//! Notes library scanning, persistence, and safe atomic file I/O for Beryl.

use crystal_config::calendar;
use crystal_sys::fs::{self, write_atomic};
use crystal_ui::widgets::TextArea;
use std::collections::HashSet;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

pub(crate) const NOTE_LIMIT: usize = 1024 * 1024;
pub(crate) const MAX_TABS: usize = 16;
const MAX_NOTES: usize = 512;
const PREVIEW_BYTES: usize = 256;
const MAX_PREVIEW_CHARS: usize = 72;
const MAX_RECENT: usize = 16;
const MAX_PINNED: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NoteEntry {
    pub(crate) path: PathBuf,
    pub(crate) title: String,
    pub(crate) preview: String,
    pub(crate) modified: u64,
    pub(crate) size: u64,
    pub(crate) pinned: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct BerylState {
    pub(crate) pinned: Vec<PathBuf>,
    pub(crate) recent: Vec<PathBuf>,
}

impl BerylState {
    pub(crate) fn load(path: &Path) -> Self {
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(serde_json::Value::Object(map)) = serde_json::from_str::<serde_json::Value>(&text)
        else {
            return Self::default();
        };
        let read_paths = |key: &str, cap: usize| -> Vec<PathBuf> {
            map.get(key)
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .take(cap)
                        .map(PathBuf::from)
                        .collect()
                })
                .unwrap_or_default()
        };
        Self {
            pinned: read_paths("pinned", MAX_PINNED),
            recent: read_paths("recent", MAX_RECENT),
        }
    }

    pub(crate) fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let to_json = |paths: &[PathBuf]| -> Vec<serde_json::Value> {
            paths
                .iter()
                .filter_map(|p| p.to_str())
                .map(|s| serde_json::Value::String(s.to_owned()))
                .collect()
        };
        let mut map = serde_json::Map::new();
        map.insert(
            "pinned".into(),
            serde_json::Value::Array(to_json(&self.pinned)),
        );
        map.insert(
            "recent".into(),
            serde_json::Value::Array(to_json(&self.recent)),
        );
        let payload = serde_json::to_string_pretty(&serde_json::Value::Object(map))
            .map_err(io::Error::other)?;
        write_atomic(path, payload.as_bytes(), None)
    }

    pub(crate) fn is_pinned(&self, path: &Path) -> bool {
        self.pinned.iter().any(|p| p == path)
    }

    pub(crate) fn toggle_pin(&mut self, path: &Path) -> bool {
        if let Some(idx) = self.pinned.iter().position(|p| p == path) {
            self.pinned.remove(idx);
            false
        } else {
            if self.pinned.len() >= MAX_PINNED {
                self.pinned.pop();
            }
            self.pinned.insert(0, path.to_path_buf());
            true
        }
    }

    pub(crate) fn record_recent(&mut self, path: &Path) {
        self.recent.retain(|p| p != path);
        self.recent.insert(0, path.to_path_buf());
        self.recent.truncate(MAX_RECENT);
    }

    pub(crate) fn replace_path(&mut self, old: &Path, new: &Path) {
        for list in [&mut self.pinned, &mut self.recent] {
            for item in list.iter_mut() {
                if item == old {
                    *item = new.to_path_buf();
                }
            }
        }
    }

    pub(crate) fn remove_path(&mut self, target: &Path) {
        self.pinned.retain(|p| p != target);
        self.recent.retain(|p| p != target);
    }
}

pub(crate) fn home_dir() -> PathBuf {
    crystal_sys::dirs::home().unwrap_or_default()
}

pub(crate) fn notes_dir() -> PathBuf {
    home_dir().join("Notes")
}

pub(crate) fn default_note_path() -> PathBuf {
    home_dir().join("notes.txt")
}

/// Beryl's state lives in `$XDG_STATE_HOME/crystal/`, not beside
/// `config.json`, so its frequent writes do not wake the processes that
/// watch the configuration directory.
fn state_dir() -> PathBuf {
    crystal_sys::dirs::state_home()
        .unwrap_or_else(|| PathBuf::from(".local/state"))
        .join("crystal")
}

/// Where versions before the move kept the state.
fn old_state_dir() -> Option<PathBuf> {
    Some(crystal_sys::dirs::config_home()?.join("crystal"))
}

/// The state file and session directory, after moving them once from
/// `$XDG_CONFIG_HOME/crystal/` when only the old ones exist.
pub(crate) fn state_paths() -> (PathBuf, PathBuf) {
    let new = state_dir();
    if let Some(old) = old_state_dir() {
        migrate_state(&old, &new);
    }
    (new.join("beryl.json"), new.join("beryl-session"))
}

/// Moves `beryl.json` and `beryl-session` from `old` to `new`, each only
/// when `new` lacks it. A failed move (another disk, say) leaves the old
/// one in place; Beryl then starts with a fresh session.
pub(crate) fn migrate_state(old: &Path, new: &Path) {
    for name in ["beryl.json", "beryl-session"] {
        let (from, to) = (old.join(name), new.join(name));
        if fs::symlink_metadata(&from).is_err() || fs::symlink_metadata(&to).is_ok() {
            continue;
        }
        if fs::create_dir_all(new).is_ok() {
            let _ = crystal_sys::fs::rename_noreplace(&from, &to);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SessionTab {
    File(PathBuf),
    Scratch { id: u64, title: String },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SessionData {
    pub(crate) tabs: Vec<SessionTab>,
    pub(crate) active: usize,
    pub(crate) next_scratch_id: u64,
    /// Scratch ids no tab uses whose backups may still be on disk; removed
    /// on the next launch if this process stops before removing them.
    pub(crate) discarded: Vec<u64>,
}

/// The most discarded scratch ids an index records.
pub(crate) const MAX_DISCARDED: usize = 256;

pub(crate) fn scratch_backup_path(session_dir: &Path, id: u64) -> PathBuf {
    session_dir.join(format!("scratch-{id}.txt"))
}

pub(crate) fn save_scratch(session_dir: &Path, id: u64, text: &str) -> io::Result<()> {
    write_atomic(&scratch_backup_path(session_dir, id), text.as_bytes(), None)
}

pub(crate) fn load_scratch(session_dir: &Path, id: u64) -> Option<String> {
    let path = scratch_backup_path(session_dir, id);
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > NOTE_LIMIT as u64 {
        return None;
    }
    let mut text = String::new();
    fs::File::open(&path)
        .ok()?
        .take(NOTE_LIMIT as u64 + 1)
        .read_to_string(&mut text)
        .ok()?;
    (text.len() <= NOTE_LIMIT).then_some(text)
}

/// Claims scratch slot `id` by creating its empty backup file exclusively,
/// so neither an earlier draft nor another Beryl process holds it. `Ok(false)`
/// means the slot is taken; an error means it could not be determined.
pub(crate) fn reserve_scratch(session_dir: &Path, id: u64) -> io::Result<bool> {
    fs::create_dir_all(session_dir)?;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(scratch_backup_path(session_dir, id))
    {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e),
    }
}

/// Whether this process owns the session directory.
pub(crate) enum SessionLock {
    /// Held until the file is dropped or the process exits.
    Owned(fs::File),
    /// Another Beryl process owns the session.
    Held,
    /// The lock could not be taken (no directory, or a filesystem without
    /// locks); the session is used unlocked.
    Unavailable,
}

/// Takes the exclusive lock that lets one Beryl process own the session's
/// index and backups. The kernel drops it when the process exits.
pub(crate) fn lock_session(session_dir: &Path) -> SessionLock {
    let file = fs::create_dir_all(session_dir).and_then(|()| {
        fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(session_dir.join("lock"))
    });
    let Ok(file) = file else {
        return SessionLock::Unavailable;
    };
    match file.try_lock() {
        Ok(()) => SessionLock::Owned(file),
        Err(std::fs::TryLockError::WouldBlock) => SessionLock::Held,
        Err(std::fs::TryLockError::Error(_)) => SessionLock::Unavailable,
    }
}

/// The highest scratch id with a backup file in `session_dir`.
pub(crate) fn highest_scratch_backup(session_dir: &Path) -> Option<u64> {
    fs::read_dir(session_dir)
        .ok()?
        .filter_map(|entry| {
            let name = entry.ok()?.file_name();
            name.to_str()?
                .strip_prefix("scratch-")?
                .strip_suffix(".txt")?
                .parse::<u64>()
                .ok()
        })
        .max()
}

pub(crate) fn remove_scratch(session_dir: &Path, id: u64) -> io::Result<()> {
    delete_note(&scratch_backup_path(session_dir, id))
}

pub(crate) fn load_session(session_dir: &Path) -> Option<SessionData> {
    let text = fs::read_to_string(session_dir.join("session.json")).ok()?;
    let serde_json::Value::Object(map) = serde_json::from_str::<serde_json::Value>(&text).ok()?
    else {
        return None;
    };
    let active = map.get("active").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let next_scratch_id = map
        .get("next_scratch_id")
        .and_then(|v| v.as_u64())
        .unwrap_or(1)
        .max(1);
    let discarded: Vec<u64> = map
        .get("discarded")
        .and_then(|v| v.as_array())
        .map(|ids| {
            ids.iter()
                .filter_map(serde_json::Value::as_u64)
                .take(MAX_DISCARDED)
                .collect()
        })
        .unwrap_or_default();
    let mut tabs = Vec::new();
    if let Some(arr) = map.get("tabs").and_then(|v| v.as_array()) {
        for item in arr.iter().take(MAX_TABS) {
            let Some(obj) = item.as_object() else {
                continue;
            };
            match obj.get("kind").and_then(|v| v.as_str()) {
                Some("file") => {
                    if let Some(p) = obj.get("path").and_then(|v| v.as_str())
                        && !p.is_empty()
                    {
                        tabs.push(SessionTab::File(PathBuf::from(p)));
                    }
                }
                Some("scratch") => {
                    if let (Some(id), Some(title)) = (
                        obj.get("id").and_then(|v| v.as_u64()),
                        obj.get("title").and_then(|v| v.as_str()),
                    ) && !title.is_empty()
                    {
                        tabs.push(SessionTab::Scratch {
                            id,
                            title: title.to_owned(),
                        });
                    }
                }
                _ => {}
            }
        }
    }
    if tabs.is_empty() && discarded.is_empty() {
        return None;
    }
    Some(SessionData {
        active: active.min(tabs.len().saturating_sub(1)),
        tabs,
        next_scratch_id,
        discarded,
    })
}

pub(crate) fn save_session(session_dir: &Path, data: &SessionData) -> io::Result<()> {
    fs::create_dir_all(session_dir)?;
    let tabs: Vec<serde_json::Value> = data
        .tabs
        .iter()
        .take(MAX_TABS)
        .filter_map(|tab| {
            let mut obj = serde_json::Map::new();
            match tab {
                SessionTab::File(path) => {
                    obj.insert("kind".into(), serde_json::Value::String("file".into()));
                    obj.insert(
                        "path".into(),
                        serde_json::Value::String(path.to_str()?.to_owned()),
                    );
                }
                SessionTab::Scratch { id, title } => {
                    obj.insert("kind".into(), serde_json::Value::String("scratch".into()));
                    obj.insert("id".into(), serde_json::Value::from(*id));
                    obj.insert("title".into(), serde_json::Value::String(title.clone()));
                }
            }
            Some(serde_json::Value::Object(obj))
        })
        .collect();
    let mut map = serde_json::Map::new();
    map.insert("active".into(), serde_json::Value::from(data.active as u64));
    map.insert(
        "next_scratch_id".into(),
        serde_json::Value::from(data.next_scratch_id),
    );
    map.insert("tabs".into(), serde_json::Value::Array(tabs));
    if !data.discarded.is_empty() {
        let ids = data.discarded.iter().take(MAX_DISCARDED).copied();
        map.insert(
            "discarded".into(),
            ids.map(serde_json::Value::from).collect(),
        );
    }
    let payload =
        serde_json::to_string_pretty(&serde_json::Value::Object(map)).map_err(io::Error::other)?;
    write_atomic(&session_dir.join("session.json"), payload.as_bytes(), None)
}

pub(crate) use crystal_sys::time::now_unix_secs;
pub(crate) use crystal_ui::format::{basename as filename, format_bytes};

pub(crate) fn display_title(path: &Path) -> String {
    let name = filename(path);
    for ext in [".md", ".txt", ".markdown"] {
        if let Some(stem) = name.strip_suffix(ext)
            && !stem.is_empty()
        {
            return stem.to_owned();
        }
    }
    name
}

pub(crate) fn short_dir(path: &Path) -> String {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let home = home_dir();
    if !home.as_os_str().is_empty()
        && let Ok(rel) = parent.strip_prefix(&home)
    {
        if rel.as_os_str().is_empty() {
            return "~".into();
        }
        return format!("~/{}", rel.to_string_lossy());
    }
    parent.to_string_lossy().into_owned()
}

pub(crate) fn is_note_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("md")
                || ext.eq_ignore_ascii_case("txt")
                || ext.eq_ignore_ascii_case("markdown")
        })
}

fn read_preview(path: &Path) -> String {
    let Ok(file) = fs::File::open(path) else {
        return String::new();
    };
    let mut buf = [0u8; PREVIEW_BYTES];
    let Ok(n) = file.take(PREVIEW_BYTES as u64).read(&mut buf) else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&buf[..n]);
    extract_preview(&text)
}

pub(crate) fn extract_preview(text: &str) -> String {
    for raw in text.lines() {
        let trimmed = raw.trim().trim_start_matches('#').trim();
        if !trimmed.is_empty() {
            let mut out = String::new();
            for ch in trimmed.chars().take(MAX_PREVIEW_CHARS) {
                out.push(if ch == '\t' { ' ' } else { ch });
            }
            return out;
        }
    }
    String::new()
}

fn entry_from_path(path: PathBuf, pinned: bool, active_preview: Option<&str>) -> Option<NoteEntry> {
    let meta = fs::metadata(&path).ok();
    if let Some(meta) = &meta
        && !meta.is_file()
    {
        return None;
    }
    let (modified, size) = match &meta {
        Some(m) => (
            m.modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs()),
            m.len(),
        ),
        None => (now_unix_secs(), 0),
    };
    let preview = match active_preview {
        Some(p) => extract_preview(p),
        None if meta.is_some() => read_preview(&path),
        None => String::new(),
    };
    let title = display_title(&path);
    Some(NoteEntry {
        path,
        title,
        preview,
        modified,
        size,
        pinned,
    })
}

/// Scans `notes_dir`, `default_note`, pinned/recent paths, and the optional
/// active note without reading full files into memory.
pub(crate) fn scan_notes(
    notes_dir: &Path,
    default_note: &Path,
    active: Option<(&Path, &str)>,
    state: &BerylState,
) -> Vec<NoteEntry> {
    let mut seen = HashSet::new();
    let mut entries = Vec::new();

    let canonical_or_self =
        |p: &Path| -> PathBuf { fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()) };
    let active_key = active.map(|(p, _)| canonical_or_self(p));

    let mut push_path = |path: PathBuf, allow_missing: bool| {
        if entries.len() >= MAX_NOTES {
            return;
        }
        let key = canonical_or_self(&path);
        if !seen.insert(key.clone()) {
            return;
        }
        if !allow_missing && fs::metadata(&key).is_err() {
            return;
        }
        let is_active = active_key.as_ref().is_some_and(|ak| ak == &key);
        let pinned = state.is_pinned(&key) || state.is_pinned(&path);
        let preview = if is_active {
            active.map(|(_, text)| text)
        } else {
            None
        };
        if let Some(entry) = entry_from_path(key, pinned, preview) {
            entries.push(entry);
        }
    };

    // Always include the currently open note first if there is one.
    if let Some((active_path, _)) = active {
        push_path(active_path.to_path_buf(), true);
    }

    // Include ~/notes.txt if it exists.
    if fs::metadata(default_note).is_ok() {
        push_path(default_note.to_path_buf(), false);
    }

    // Include pinned and recent notes that still exist.
    for path in state.pinned.iter().chain(state.recent.iter()) {
        push_path(path.clone(), false);
    }

    // Scan ~/Notes for .md / .txt files.
    if let Ok(read_dir) = fs::read_dir(notes_dir) {
        for item in read_dir.flatten() {
            let path = item.path();
            if is_note_file(&path) {
                push_path(path, false);
            }
        }
    }

    sort_notes(&mut entries);
    entries
}

fn sort_notes(entries: &mut [NoteEntry]) {
    entries.sort_by(|a, b| {
        b.pinned
            .cmp(&a.pinned)
            .then_with(|| b.modified.cmp(&a.modified))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
}

/// Refreshes the one entry for `path` after it was saved with `text`,
/// adding it when the library lacks it, instead of rescanning every note.
pub(crate) fn update_note(
    entries: &mut Vec<NoteEntry>,
    path: &Path,
    text: &str,
    state: &BerylState,
) {
    let existing = entries.iter().position(|entry| entry.path == path);
    let pinned = existing.map_or_else(|| state.is_pinned(path), |at| entries[at].pinned);
    let Some(entry) = entry_from_path(path.to_path_buf(), pinned, Some(text)) else {
        return;
    };
    match existing {
        Some(at) => entries[at] = entry,
        None if entries.len() < MAX_NOTES => entries.push(entry),
        None => return,
    }
    sort_notes(entries);
}

pub(crate) fn open_note(path: &Path) -> io::Result<(PathBuf, TextArea)> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("expected a file path"))?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = fs::canonicalize(parent)?;
    let path = parent.join(name);
    let mut text = String::new();
    let destination = match fs::symlink_metadata(&path) {
        Ok(_) => {
            let resolved = fs::canonicalize(&path)?;
            let metadata = fs::metadata(&resolved)?;
            if !metadata.is_file() {
                return Err(io::Error::other("expected a regular file"));
            }
            if metadata.len() > NOTE_LIMIT as u64 {
                return Err(io::Error::other("note exceeds 1 MiB"));
            }
            text.reserve_exact(metadata.len() as usize);
            fs::File::open(&resolved)?
                .take(NOTE_LIMIT as u64 + 1)
                .read_to_string(&mut text)?;
            if text.len() > NOTE_LIMIT {
                return Err(io::Error::other("note exceeds 1 MiB"));
            }
            resolved
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => path,
        Err(error) => return Err(error),
    };
    Ok((destination, TextArea::new(text, NOTE_LIMIT)))
}

pub(crate) fn rename_note(old_path: &Path, new_name: &str) -> io::Result<PathBuf> {
    let trimmed = new_name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
    {
        return Err(io::Error::other("invalid file name"));
    }
    let parent = old_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let final_name = if Path::new(trimmed).extension().is_none() {
        if let Some(ext) = old_path.extension().and_then(|e| e.to_str()) {
            format!("{trimmed}.{ext}")
        } else {
            format!("{trimmed}.md")
        }
    } else {
        trimmed.to_owned()
    };
    let new_path = parent.join(final_name);
    if new_path == old_path {
        return Ok(new_path);
    }
    if fs::symlink_metadata(&new_path).is_ok() {
        return Err(io::Error::other("a file with that name already exists"));
    }
    if fs::symlink_metadata(old_path).is_ok() {
        // Never replace a file that appeared after the check above.
        fs::rename_noreplace(old_path, &new_path)?;
    }
    Ok(new_path)
}

pub(crate) fn delete_note(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub(crate) fn format_date(unix_secs: u64) -> String {
    let (y, m, d) = calendar::civil_from_days((unix_secs / 86_400) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// `now`, `5 min ago`, `2 h ago`, `3 d ago`, then the date after a week.
pub(crate) fn format_relative_time(modified_secs: u64, now_secs: u64) -> String {
    if modified_secs == 0 {
        return String::new();
    }
    let delta = now_secs.saturating_sub(modified_secs);
    if delta < 7 * 86_400 {
        calendar::relative_time(delta)
    } else {
        format_date(modified_secs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_moves_once_from_the_configuration_directory() {
        let base = std::env::temp_dir().join(format!("beryl-migrate-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (old, new) = (base.join("config/crystal"), base.join("state/crystal"));
        fs::create_dir_all(old.join("beryl-session")).unwrap();
        fs::write(old.join("beryl.json"), b"{}").unwrap();
        fs::write(old.join("beryl-session/scratch-1.txt"), b"draft").unwrap();
        migrate_state(&old, &new);
        assert_eq!(fs::read(new.join("beryl.json")).unwrap(), b"{}");
        assert_eq!(
            fs::read(new.join("beryl-session/scratch-1.txt")).unwrap(),
            b"draft"
        );
        assert!(!old.join("beryl.json").exists());
        fs::write(old.join("beryl.json"), b"old").unwrap();
        migrate_state(&old, &new);
        assert_eq!(fs::read(new.join("beryl.json")).unwrap(), b"{}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn update_note_refreshes_only_the_saved_entry() {
        let base = std::env::temp_dir().join(format!("beryl-update-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let path = base.join("a.md");
        fs::write(&path, b"# First").unwrap();
        let state = BerylState::default();
        let mut notes = scan_notes(&base, &base.join("none.txt"), None, &state);
        assert_eq!(notes[0].preview, "First");
        fs::write(&path, b"Second line").unwrap();
        update_note(&mut notes, &path, "Second line", &state);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].preview, "Second line");
        assert_eq!(notes[0].size, 11);
        let other = base.join("b.md");
        fs::write(&other, b"b").unwrap();
        update_note(&mut notes, &other, "b", &state);
        assert_eq!(notes.len(), 2);
        let _ = fs::remove_dir_all(&base);
    }
}
