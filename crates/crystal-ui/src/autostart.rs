//! XDG Autostart discovery, management, and launching (`~/.config/autostart`
//! and `/etc/xdg/autostart`).
//!
//! Follows the Desktop Application Autostart Specification:
//! - User entries in `$XDG_CONFIG_HOME/autostart` (default `~/.config/autostart`)
//!   shadow system entries of the same filename in `$XDG_CONFIG_DIRS/autostart`
//!   (default `/etc/xdg/autostart`).
//! - Respects `OnlyShowIn`, `NotShowIn`, `Hidden`, `X-GNOME-Autostart-enabled`,
//!   and `TryExec`.

use crate::apps::{AppEntry, launch};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Child;

const DESKTOP_NAME: &str = "Crystal";
const MAX_ENTRIES: usize = 256;
const MAX_FILE_BYTES: u64 = 64 * 1024;

/// Where an autostart entry originates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutostartSource {
    User,
    System,
}

/// One discovered XDG autostart entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutostartEntry {
    /// Filename without `.desktop`.
    pub id: String,
    pub name: String,
    pub comment: String,
    pub exec: String,
    pub command: Vec<String>,
    pub icon: Option<String>,
    pub terminal: bool,
    pub working_dir: Option<String>,
    pub source: AutostartSource,
    /// `true` when enabled for Crystal sessions (not hidden, not disabled,
    /// desktop filter matches, and `TryExec` resolves).
    pub enabled: bool,
    /// Raw `Hidden=true` or `X-GNOME-Autostart-enabled=false` flag state.
    pub hidden_or_disabled: bool,
    /// Whether `OnlyShowIn` / `NotShowIn` permits running under `Crystal`.
    pub matches_desktop: bool,
}

impl AutostartEntry {
    pub fn should_launch(&self) -> bool {
        self.enabled && !self.command.is_empty()
    }

    pub fn to_app_entry(&self) -> AppEntry {
        AppEntry {
            id: self.id.clone(),
            name: self.name.clone(),
            kind: "Startup".into(),
            command: self.command.clone(),
            icon: self.icon.clone(),
            terminal: self.terminal,
            working_dir: self.working_dir.clone(),
        }
    }
}

/// Returns the user autostart directory (`$XDG_CONFIG_HOME/autostart` or
/// `~/.config/autostart`).
pub fn user_autostart_dir() -> Option<PathBuf> {
    if let Some(cfg) = std::env::var_os("XDG_CONFIG_HOME")
        && !cfg.is_empty()
    {
        return Some(PathBuf::from(cfg).join("autostart"));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/autostart"))
}

/// Returns all XDG autostart directories in precedence order (user first, then
/// system).
pub fn autostart_directories() -> Vec<(PathBuf, AutostartSource)> {
    let mut dirs = Vec::new();
    if let Some(user) = user_autostart_dir() {
        dirs.push((user, AutostartSource::User));
    }
    let sys_dirs = std::env::var_os("XDG_CONFIG_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/etc/xdg".into());
    for dir in std::env::split_paths(&sys_dirs) {
        let candidate = dir.join("autostart");
        if !dirs.iter().any(|(d, _)| d == &candidate) {
            dirs.push((candidate, AutostartSource::System));
        }
    }
    dirs
}

/// Discovers all XDG autostart entries visible to this session, sorted by name.
pub fn discover() -> Vec<AutostartEntry> {
    discover_in(&autostart_directories())
}

/// Discovers autostart entries from an explicit list of `(directory, source)`
/// pairs in precedence order.
pub fn discover_in(dirs: &[(PathBuf, AutostartSource)]) -> Vec<AutostartEntry> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut entries = Vec::new();
    'dirs: for (dir, source) in dirs {
        let Ok(read_dir) = std::fs::read_dir(dir) else {
            continue;
        };
        for item in read_dir.flatten() {
            if entries.len() >= MAX_ENTRIES {
                break 'dirs;
            }
            let path = item.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let id = file_name.trim_end_matches(".desktop").to_owned();
            if !seen.insert(id.clone()) {
                continue;
            }
            let Ok(file) = std::fs::File::open(&path) else {
                continue;
            };
            use io::Read;
            let mut text = String::new();
            if file
                .take(MAX_FILE_BYTES + 1)
                .read_to_string(&mut text)
                .is_err()
                || text.len() as u64 > MAX_FILE_BYTES
            {
                continue;
            }
            if let Some(entry) = parse_desktop(&id, &text, *source) {
                entries.push(entry);
            }
        }
    }
    entries.sort_by_key(|a| a.name.to_lowercase());
    entries
}

/// Parses one XDG autostart `.desktop` file.
pub fn parse_desktop(id: &str, contents: &str, source: AutostartSource) -> Option<AutostartEntry> {
    let mut in_entry = false;
    let mut name: Option<String> = None;
    let mut comment = String::new();
    let mut exec: Option<String> = None;
    let mut try_exec: Option<String> = None;
    let mut icon: Option<String> = None;
    let mut terminal = false;
    let mut working_dir: Option<String> = None;
    let mut hidden = false;
    let mut gnome_enabled = true;
    let mut only_show_in: Vec<String> = Vec::new();
    let mut not_show_in: Vec<String> = Vec::new();
    let mut entry_type: Option<String> = None;

    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            in_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "Type" => entry_type = Some(val.to_owned()),
            "Name" if name.is_none() => name = Some(val.to_owned()),
            "Comment" if comment.is_empty() => comment = val.to_owned(),
            "Exec" => exec = Some(val.to_owned()),
            "TryExec" => try_exec = Some(val.to_owned()),
            "Icon" if !val.is_empty() => icon = Some(val.to_owned()),
            "Terminal" => terminal = val.eq_ignore_ascii_case("true"),
            "Path" if !val.is_empty() => working_dir = Some(val.to_owned()),
            "Hidden" => hidden = val.eq_ignore_ascii_case("true"),
            "X-GNOME-Autostart-enabled" => gnome_enabled = !val.eq_ignore_ascii_case("false"),
            "OnlyShowIn" => {
                only_show_in = val
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            "NotShowIn" => {
                not_show_in = val
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
            }
            _ => {}
        }
    }

    if let Some(ty) = entry_type.as_deref()
        && ty != "Application"
    {
        return None;
    }

    let exec_str = exec?;
    let command = parse_exec(&exec_str);
    if command.is_empty() {
        return None;
    }

    let matches_desktop = (only_show_in.is_empty()
        || only_show_in
            .iter()
            .any(|d| d.eq_ignore_ascii_case(DESKTOP_NAME)))
        && !not_show_in
            .iter()
            .any(|d| d.eq_ignore_ascii_case(DESKTOP_NAME));

    let try_exec_ok = try_exec.as_deref().is_none_or(executable_exists);

    let hidden_or_disabled = hidden || !gnome_enabled;
    let enabled = !hidden_or_disabled && matches_desktop && try_exec_ok;

    Some(AutostartEntry {
        id: id.to_owned(),
        name: name.unwrap_or_else(|| id.to_owned()),
        comment,
        exec: exec_str,
        command,
        icon,
        terminal,
        working_dir,
        source,
        enabled,
        hidden_or_disabled,
        matches_desktop,
    })
}

fn parse_exec(exec: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut chars = exec.chars();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) if ch == '\\' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            Some(_) => current.push(ch),
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch.is_whitespace() => {
                if !current.is_empty() {
                    parts.push(std::mem::take(&mut current));
                }
            }
            None => current.push(ch),
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    // Strip XDG field codes (%u, %U, %f, %F, %i, %c, %k, etc.).
    parts
        .into_iter()
        .filter(|arg| !(arg.starts_with('%') && arg.len() == 2 && arg != "%%"))
        .map(|arg| arg.replace("%%", "%"))
        .collect()
}

fn executable_exists(name: &str) -> bool {
    let path = Path::new(name);
    if path.is_absolute() {
        return path.is_file();
    }
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|dir| dir.join(name).is_file())
}

/// Enables or disables an autostart entry by writing a user override in
/// `$XDG_CONFIG_HOME/autostart/<id>.desktop`.
pub fn set_enabled(id: &str, enabled: bool) -> io::Result<()> {
    let dir = user_autostart_dir().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "autostart directory unavailable")
    })?;
    set_enabled_in(&dir, &autostart_directories(), id, enabled)
}

pub fn set_enabled_in(
    user_dir: &Path,
    all_dirs: &[(PathBuf, AutostartSource)],
    id: &str,
    enabled: bool,
) -> io::Result<()> {
    if id.is_empty() || id.contains('/') || id.contains("..") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid autostart id",
        ));
    }
    std::fs::create_dir_all(user_dir)?;
    let user_file = user_dir.join(format!("{id}.desktop"));
    let existing = if user_file.is_file() {
        std::fs::read_to_string(&user_file)?
    } else {
        // Copy the shadowed system entry as a base if present.
        all_dirs
            .iter()
            .find_map(|(d, _)| std::fs::read_to_string(d.join(format!("{id}.desktop"))).ok())
            .unwrap_or_else(|| format!("[Desktop Entry]\nType=Application\nName={id}\n"))
    };
    let updated = rewrite_autostart_flags(&existing, enabled);
    let tmp = user_file.with_extension("crystal-new");
    std::fs::write(&tmp, updated)?;
    std::fs::rename(tmp, user_file)
}

/// Writes or removes a user autostart `.desktop` entry (used by the
/// `org.freedesktop.impl.portal.Background` portal and Refract).
pub fn write_user_entry(
    id: &str,
    name: &str,
    command: &[String],
    enabled: bool,
) -> io::Result<PathBuf> {
    let dir = user_autostart_dir().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "autostart directory unavailable")
    })?;
    if id.is_empty() || id.contains('/') || id.contains("..") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid autostart id",
        ));
    }
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{id}.desktop"));
    let exec = command
        .iter()
        .map(|arg| {
            if arg.contains(char::is_whitespace) {
                format!("\"{}\"", arg.replace('"', "\\\""))
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let content = format!(
        "[Desktop Entry]\nType=Application\nName={name}\nExec={exec}\nHidden={}\nX-GNOME-Autostart-enabled={}\n",
        if enabled { "false" } else { "true" },
        if enabled { "true" } else { "false" },
    );
    let tmp = path.with_extension("crystal-new");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// Launches every enabled XDG autostart entry for Crystal and returns the
/// spawned children so the caller can reap them.
pub fn launch_all() -> Vec<Child> {
    let mut children = Vec::new();
    let mut launched_ids: HashMap<String, ()> = HashMap::new();
    for entry in discover() {
        if !entry.should_launch() || launched_ids.contains_key(&entry.id) {
            continue;
        }
        launched_ids.insert(entry.id.clone(), ());
        match launch(&entry.to_app_entry(), &[]) {
            Ok(child) => children.push(child),
            Err(error) => {
                eprintln!("crystal-shell: autostart '{}' failed: {error}", entry.id);
            }
        }
    }
    children
}

fn rewrite_autostart_flags(text: &str, enabled: bool) -> String {
    let mut out = Vec::new();
    let mut in_entry = false;
    let mut saw_entry = false;
    let mut wrote_flags = false;
    let push_flags = |out: &mut Vec<String>| {
        out.push(format!("Hidden={}", if enabled { "false" } else { "true" }));
        out.push(format!(
            "X-GNOME-Autostart-enabled={}",
            if enabled { "true" } else { "false" }
        ));
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_entry && !wrote_flags {
                push_flags(&mut out);
                wrote_flags = true;
            }
            in_entry = trimmed == "[Desktop Entry]";
            saw_entry |= in_entry;
            out.push(line.to_owned());
            continue;
        }
        if in_entry
            && let Some((key, _)) = trimmed.split_once('=')
            && matches!(key.trim(), "Hidden" | "X-GNOME-Autostart-enabled")
        {
            continue;
        }
        out.push(line.to_owned());
    }
    if in_entry && !wrote_flags {
        push_flags(&mut out);
    } else if !saw_entry {
        out.push("[Desktop Entry]".into());
        push_flags(&mut out);
    }
    let mut result = out.join("\n");
    result.push('\n');
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_filters_and_flags() {
        let enabled = parse_desktop(
            "sync",
            "[Desktop Entry]\nType=Application\nName=Sync\nExec=/usr/bin/sync-agent --tray %u\n",
            AutostartSource::User,
        )
        .unwrap();
        assert!(enabled.should_launch());
        assert_eq!(enabled.command, vec!["/usr/bin/sync-agent", "--tray"]);

        let gnome_only = parse_desktop(
            "gnome-thing",
            "[Desktop Entry]\nType=Application\nName=GNOME\nExec=foo\nOnlyShowIn=GNOME;\n",
            AutostartSource::System,
        )
        .unwrap();
        assert!(!gnome_only.matches_desktop);
        assert!(!gnome_only.should_launch());

        let not_crystal = parse_desktop(
            "skip-crystal",
            "[Desktop Entry]\nType=Application\nName=Skip\nExec=foo\nNotShowIn=Crystal;KDE;\n",
            AutostartSource::System,
        )
        .unwrap();
        assert!(!not_crystal.matches_desktop);
        assert!(!not_crystal.should_launch());

        let disabled = parse_desktop(
            "off",
            "[Desktop Entry]\nType=Application\nName=Off\nExec=foo\nX-GNOME-Autostart-enabled=false\n",
            AutostartSource::User,
        )
        .unwrap();
        assert!(disabled.hidden_or_disabled);
        assert!(!disabled.should_launch());
    }

    #[test]
    fn user_override_shadows_system_entry_and_toggles() {
        let base = std::env::temp_dir().join(format!("crystal-autostart-{}", std::process::id()));
        let user_dir = base.join("user");
        let sys_dir = base.join("sys");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::create_dir_all(&sys_dir).unwrap();

        std::fs::write(
            sys_dir.join("demo.desktop"),
            "[Desktop Entry]\nType=Application\nName=Demo\nExec=/bin/true\n",
        )
        .unwrap();

        let dirs = vec![
            (user_dir.clone(), AutostartSource::User),
            (sys_dir.clone(), AutostartSource::System),
        ];
        let found = discover_in(&dirs);
        assert_eq!(found.len(), 1);
        assert!(found[0].enabled);
        assert_eq!(found[0].source, AutostartSource::System);

        set_enabled_in(&user_dir, &dirs, "demo", false).unwrap();
        let found = discover_in(&dirs);
        assert_eq!(found.len(), 1);
        assert!(!found[0].enabled);
        assert_eq!(found[0].source, AutostartSource::User);

        set_enabled_in(&user_dir, &dirs, "demo", true).unwrap();
        let found = discover_in(&dirs);
        assert!(found[0].enabled);

        let _ = std::fs::remove_dir_all(&base);
    }
}
