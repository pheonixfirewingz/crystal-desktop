//! Window session persistence and `xx_session_manager_v1` (`xdg-session-management`)
//! state storage. Saves open window positions, sizes, workspaces, and flags on
//! logout/shutdown and restores them on the next login.

use crystal_renderer::Rect;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_SAVED_SESSIONS: usize = 64;
const MAX_WINDOWS_PER_SESSION: usize = 32;
const MAX_FALLBACK_WINDOWS: usize = 64;

/// Saved placement state for one window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedWindow {
    pub app_id: String,
    pub tag: String,
    pub workspace: u8,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub floating: bool,
    pub maximized: bool,
    pub always_on_top: bool,
}

impl SavedWindow {
    pub fn frame(&self) -> Rect {
        Rect {
            x: self.x,
            y: self.y,
            width: self.width.max(160),
            height: self.height.max(100),
        }
    }
}

/// Persisted session state across compositor restarts / logouts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionStore {
    /// Named `xx_session_v1` sessions: `session_id -> (toplevel_name -> SavedWindow)`.
    pub sessions: BTreeMap<String, BTreeMap<String, SavedWindow>>,
    /// Fallback windows saved for apps that do not speak `xx_session_manager_v1`.
    pub fallback_windows: Vec<SavedWindow>,
}

impl SessionStore {
    /// Default state file path (`$XDG_STATE_HOME/crystal/session-windows.json`
    /// or `~/.local/state/crystal/session-windows.json`).
    pub fn default_path() -> Option<PathBuf> {
        Some(crystal_sys::dirs::state_home()?.join("crystal/session-windows.json"))
    }

    pub fn load_default() -> Self {
        Self::default_path()
            .and_then(|path| Self::load_from(&path).ok())
            .unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> std::io::Result<Self> {
        let bytes = fs::read(path)?;
        Ok(Self::parse(&bytes).unwrap_or_default())
    }

    pub fn save_default(&self) {
        if let Some(path) = Self::default_path() {
            let _ = self.save_to(&path);
        }
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        let bytes = self.to_json_bytes();
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Consumes and returns the first matching fallback window for `(app_id, tag)`.
    pub fn take_fallback(&mut self, app_id: &str, tag: Option<&str>) -> Option<SavedWindow> {
        if app_id.is_empty() {
            return None;
        }
        let tag_str = tag.unwrap_or("");
        let pos = self
            .fallback_windows
            .iter()
            .position(|w| w.app_id.eq_ignore_ascii_case(app_id) && w.tag == tag_str)
            .or_else(|| {
                tag_str.is_empty().then(|| {
                    self.fallback_windows
                        .iter()
                        .position(|w| w.app_id.eq_ignore_ascii_case(app_id))
                })?
            })?;
        Some(self.fallback_windows.remove(pos))
    }

    /// Looks up a named toplevel inside an `xx_session_v1` session.
    pub fn get_session_toplevel(&self, session_id: &str, name: &str) -> Option<&SavedWindow> {
        self.sessions.get(session_id)?.get(name)
    }

    /// Starts an empty session, within the saved-session cap: an empty
    /// session gives way to it when the store is full, a saved window
    /// never does. Returns whether the session is held.
    pub fn add_session(&mut self, session_id: &str) -> bool {
        if self.sessions.contains_key(session_id) {
            return true;
        }
        if self.sessions.len() >= MAX_SAVED_SESSIONS {
            let Some(empty) = self
                .sessions
                .iter()
                .find(|(_, toplevels)| toplevels.is_empty())
                .map(|(id, _)| id.clone())
            else {
                return false;
            };
            self.sessions.remove(&empty);
        }
        self.sessions.insert(session_id.to_owned(), BTreeMap::new());
        true
    }

    /// Records or updates a named toplevel inside an `xx_session_v1` session.
    pub fn put_session_toplevel(&mut self, session_id: &str, name: &str, window: SavedWindow) {
        if !self.add_session(session_id) {
            return;
        }
        let entry = self.sessions.entry(session_id.to_owned()).or_default();
        if entry.len() >= MAX_WINDOWS_PER_SESSION && !entry.contains_key(name) {
            return;
        }
        entry.insert(name.to_owned(), window);
    }

    pub fn remove_session(&mut self, session_id: &str) {
        self.sessions.remove(session_id);
    }

    pub fn remove_session_toplevel(&mut self, session_id: &str, name: &str) {
        if let Some(entry) = self.sessions.get_mut(session_id) {
            entry.remove(name);
        }
    }

    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let root: Value = serde_json::from_slice(bytes).ok()?;
        let obj = root.as_object()?;
        let mut store = Self::default();
        if let Some(sessions) = obj.get("sessions").and_then(Value::as_object) {
            for (sid, s_val) in sessions.iter().take(MAX_SAVED_SESSIONS) {
                let Some(s_map) = s_val.as_object() else {
                    continue;
                };
                let mut toplevels = BTreeMap::new();
                for (name, w_val) in s_map.iter().take(MAX_WINDOWS_PER_SESSION) {
                    if let Some(win) = parse_saved_window(w_val) {
                        toplevels.insert(name.clone(), win);
                    }
                }
                store.sessions.insert(sid.clone(), toplevels);
            }
        }
        if let Some(fallback) = obj.get("fallback_windows").and_then(Value::as_array) {
            for w_val in fallback.iter().take(MAX_FALLBACK_WINDOWS) {
                if let Some(win) = parse_saved_window(w_val) {
                    store.fallback_windows.push(win);
                }
            }
        }
        Some(store)
    }

    pub fn to_json_bytes(&self) -> Vec<u8> {
        let mut sessions_map = Map::new();
        // An empty session has nothing to restore.
        let saved = self
            .sessions
            .iter()
            .filter(|(_, toplevels)| !toplevels.is_empty());
        for (sid, toplevels) in saved.take(MAX_SAVED_SESSIONS) {
            let mut tl_map = Map::new();
            for (name, win) in toplevels.iter().take(MAX_WINDOWS_PER_SESSION) {
                tl_map.insert(name.clone(), serialize_saved_window(win));
            }
            sessions_map.insert(sid.clone(), Value::Object(tl_map));
        }
        let fallback: Vec<Value> = self
            .fallback_windows
            .iter()
            .take(MAX_FALLBACK_WINDOWS)
            .map(serialize_saved_window)
            .collect();
        let root = json!({
            "version": 1,
            "sessions": Value::Object(sessions_map),
            "fallback_windows": fallback,
        });
        serde_json::to_vec_pretty(&root).unwrap_or_default()
    }
}

fn parse_saved_window(val: &Value) -> Option<SavedWindow> {
    let map = val.as_object()?;
    Some(SavedWindow {
        app_id: map.get("app_id")?.as_str()?.to_owned(),
        tag: map
            .get("tag")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        workspace: u8::try_from(map.get("workspace")?.as_u64()?).ok()?.min(8),
        x: i32::try_from(map.get("x")?.as_i64()?).ok()?,
        y: i32::try_from(map.get("y")?.as_i64()?).ok()?,
        width: u32::try_from(map.get("width")?.as_u64()?)
            .ok()?
            .clamp(160, 16384),
        height: u32::try_from(map.get("height")?.as_u64()?)
            .ok()?
            .clamp(100, 16384),
        floating: map
            .get("floating")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        maximized: map
            .get("maximized")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        always_on_top: map
            .get("always_on_top")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn serialize_saved_window(w: &SavedWindow) -> Value {
    json!({
        "app_id": w.app_id,
        "tag": w.tag,
        "workspace": w.workspace,
        "x": w.x,
        "y": w.y,
        "width": w.width,
        "height": w.height,
        "floating": w.floating,
        "maximized": w.maximized,
        "always_on_top": w.always_on_top,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_store_roundtrips_and_restores_fallback() {
        let mut store = SessionStore::default();
        let win = SavedWindow {
            app_id: "crystal.onyx".into(),
            tag: "main".into(),
            workspace: 2,
            x: 120,
            y: 80,
            width: 800,
            height: 600,
            floating: true,
            maximized: false,
            always_on_top: true,
        };
        store.put_session_toplevel("sess-1", "term-1", win.clone());
        store.fallback_windows.push(win.clone());

        let bytes = store.to_json_bytes();
        let mut parsed = SessionStore::parse(&bytes).expect("parse session json");
        assert_eq!(parsed.get_session_toplevel("sess-1", "term-1"), Some(&win));
        assert_eq!(
            parsed.take_fallback("crystal.onyx", Some("main")),
            Some(win)
        );
        assert_eq!(parsed.take_fallback("crystal.onyx", Some("main")), None);
    }

    #[test]
    fn empty_sessions_never_push_out_saved_windows() {
        let mut store = SessionStore::default();
        let win = SavedWindow {
            app_id: "crystal.onyx".into(),
            tag: String::new(),
            workspace: 1,
            x: 0,
            y: 0,
            width: 640,
            height: 480,
            floating: true,
            maximized: false,
            always_on_top: false,
        };
        // Sorted after every random-looking id below.
        store.put_session_toplevel("~saved", "main", win.clone());
        for n in 0..(MAX_SAVED_SESSIONS * 2) {
            store.add_session(&format!("crystal-{n:04}"));
        }
        assert_eq!(store.sessions.len(), MAX_SAVED_SESSIONS);
        // A window still finds room: an empty session gives way.
        store.put_session_toplevel("~second", "main", win.clone());
        assert_eq!(store.get_session_toplevel("~second", "main"), Some(&win));
        assert_eq!(store.sessions.len(), MAX_SAVED_SESSIONS);
        let parsed = SessionStore::parse(&store.to_json_bytes()).expect("parse");
        assert_eq!(parsed.get_session_toplevel("~saved", "main"), Some(&win));
        assert_eq!(parsed.get_session_toplevel("~second", "main"), Some(&win));
        assert_eq!(parsed.sessions.len(), 2, "empty sessions are not saved");
    }
}
