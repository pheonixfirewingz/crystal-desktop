//! Installed applications: XDG desktop-entry discovery and launching.
//! Desktop files are read by `crystal_config::desktop_entry`.

use crystal_config::desktop_entry::DesktopEntry;

use crate::dnd::shell_quote;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEntry {
    /// Desktop-file ID without `.desktop`; matched against window app IDs.
    pub id: String,
    pub name: String,
    /// What it is ("Terminal", "Files"…), shown in Start search results.
    pub kind: String,
    pub command: Vec<String>,
    /// The desktop entry's `Icon=`: a theme icon name or an absolute path
    /// (`crate::appicon` finds its logo). Crystal's own apps have none.
    pub icon: Option<String>,
    /// Whether the desktop entry requests running inside a terminal (`Terminal=true`).
    pub terminal: bool,
    /// Optional working directory (`Path=` in the desktop entry).
    pub working_dir: Option<String>,
}

/// Crystal's own apps, pinned to the taskbar and Start in the spec's order
/// (Onyx, Lattice, Refract, Beryl). Their binaries are found beside
/// the running Crystal program, so development builds work without desktop
/// files.
pub fn builtin_apps() -> Vec<AppEntry> {
    [
        ("crystal.onyx", "Onyx", "Terminal", "crystal-onyx"),
        ("crystal.lattice", "Lattice", "Files", "crystal-lattice"),
        ("crystal.refract", "Refract", "Settings", "crystal-refract"),
        ("crystal.beryl", "Beryl", "Notes", "crystal-beryl"),
    ]
    .into_iter()
    .map(|(id, name, kind, binary)| AppEntry {
        id: id.into(),
        name: name.into(),
        kind: kind.into(),
        command: vec![binary.into()],
        icon: None,
        terminal: false,
        working_dir: None,
    })
    .collect()
}

/// A Crystal binary installed beside the running program.
fn sibling(binary: &str) -> Option<std::path::PathBuf> {
    let mut path = std::env::current_exe().ok()?;
    path.set_file_name(binary);
    path.exists().then_some(path)
}

/// The app a window belongs to, by app ID (case-insensitive). An exact
/// match wins. Otherwise an undotted ID matches the last dotted component
/// of the other (`firefox` for `org.mozilla.firefox`, and back), but only
/// when exactly one app matches: two dotted IDs never match by their last
/// component alone (`org.gnome.Files` is not `com.example.Files`).
pub fn app_for_window<'a>(apps: &'a [AppEntry], app_id: &str) -> Option<&'a AppEntry> {
    if app_id.is_empty() {
        return None;
    }
    if let Some(app) = apps.iter().find(|app| app.id.eq_ignore_ascii_case(app_id)) {
        return Some(app);
    }
    fn last(id: &str) -> &str {
        id.rsplit('.').next().unwrap_or(id)
    }
    let window_dotted = app_id.contains('.');
    let mut found = apps.iter().filter(|app| {
        let app_dotted = app.id.contains('.');
        match (window_dotted, app_dotted) {
            (false, true) => last(&app.id).eq_ignore_ascii_case(app_id),
            (true, false) => last(app_id).eq_ignore_ascii_case(&app.id),
            _ => false,
        }
    });
    let first = found.next()?;
    found.next().is_none().then_some(first)
}

/// Starts `app` with `extra` arguments appended. Crystal binaries resolve
/// beside the running shell; `Terminal=true` apps run inside Onyx.
pub fn launch(app: &AppEntry, extra: &[&std::ffi::OsStr]) -> std::io::Result<std::process::Child> {
    let (program, arguments) = app
        .command
        .split_first()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty Exec"))?;
    let mut command = if app.terminal {
        let onyx =
            sibling("crystal-onyx").unwrap_or_else(|| std::path::PathBuf::from("crystal-onyx"));
        let mut parts = Vec::with_capacity(app.command.len() + extra.len());
        parts.push(shell_quote(program));
        for arg in arguments {
            parts.push(shell_quote(arg));
        }
        for arg in extra {
            parts.push(shell_quote(&arg.to_string_lossy()));
        }
        let mut cmd = std::process::Command::new(onyx);
        cmd.arg("--command").arg(parts.join(" "));
        cmd
    } else {
        let path = program
            .starts_with("crystal-")
            .then(|| sibling(program))
            .flatten()
            .unwrap_or_else(|| std::path::PathBuf::from(program));
        let mut cmd = std::process::Command::new(path);
        cmd.args(arguments).args(extra);
        cmd
    };
    if let Some(dir) = app.working_dir.as_deref()
        && std::path::Path::new(dir).is_dir()
    {
        command.current_dir(dir);
    }
    crystal_sys::process::spawn(&mut command)
}

/// Indices of the apps whose name, kind, desktop id, or binary matches
/// `query` (case-insensitive), ordered with name-prefix matches first.
pub fn matching_apps(apps: &[AppEntry], query: &str) -> Vec<usize> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return (0..apps.len()).collect();
    }
    let mut scored: Vec<(u8, usize)> = apps
        .iter()
        .enumerate()
        .filter_map(|(index, app)| {
            let name = app.name.to_lowercase();
            let kind = app.kind.to_lowercase();
            if name.starts_with(&query) {
                return Some((0, index));
            }
            if name.contains(&query) || kind.contains(&query) {
                return Some((1, index));
            }
            let id = app.id.to_lowercase();
            let bin = app
                .command
                .first()
                .and_then(|cmd| std::path::Path::new(cmd).file_name())
                .and_then(|name| name.to_str())
                .unwrap_or("")
                .to_lowercase();
            (id.contains(&query) || bin.contains(&query)).then_some((2, index))
        })
        .collect();
    scored.sort_by_key(|&(rank, _)| rank);
    scored.into_iter().map(|(_, index)| index).collect()
}

/// Directories scanned for `.desktop` application entries, in XDG precedence order
/// (including user and system Flatpak export directories).
pub fn application_directories() -> Vec<std::path::PathBuf> {
    let mut directories = Vec::new();
    if let Some(data_home) = crystal_sys::dirs::data_home() {
        directories.push(data_home.join("applications"));
    }
    if let Some(home) = crystal_sys::dirs::home() {
        directories.push(home.join(".local/share/flatpak/exports/share/applications"));
    }
    directories.extend(
        crystal_sys::dirs::data_dirs()
            .into_iter()
            .map(|path| path.join("applications")),
    );
    for extra in [
        "/var/lib/flatpak/exports/share/applications",
        "/var/lib/snapd/desktop/applications",
    ] {
        let path = std::path::PathBuf::from(extra);
        if !directories.contains(&path) {
            directories.push(path);
        }
    }
    directories
}

pub fn discover_apps() -> Vec<AppEntry> {
    const MAX_APPS: usize = 256;
    const MAX_ENTRIES: usize = 4096;
    const MAX_DESKTOP_FILE: u64 = 64 * 1024;
    let mut apps = builtin_apps();
    if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
        return apps;
    }
    for (id, name, kind, binary) in [
        ("crystal.quartz", "Quartz", "Task Manager", "crystal-quartz"),
        ("crystal.opal", "Opal", "Image Viewer", "crystal-opal"),
    ] {
        apps.push(AppEntry {
            id: id.into(),
            name: name.into(),
            kind: kind.into(),
            command: vec![binary.into()],
            icon: None,
            terminal: false,
            working_dir: None,
        });
    }
    let directories = application_directories();

    let mut seen = std::collections::HashSet::new();
    let builtin = apps.len();
    'directories: for directory in directories {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            if apps.len() >= MAX_APPS || seen.len() >= MAX_ENTRIES {
                break 'directories;
            }
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("desktop") {
                continue;
            }
            let Some(id) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            if !seen.insert(id.to_owned()) {
                continue;
            }
            use std::io::Read;
            let Ok(file) = std::fs::File::open(&path) else {
                continue;
            };
            let mut contents = String::new();
            if file
                .take(MAX_DESKTOP_FILE + 1)
                .read_to_string(&mut contents)
                .is_err()
                || contents.len() as u64 > MAX_DESKTOP_FILE
            {
                continue;
            }
            if let Some(mut app) = parse_desktop_entry(&contents) {
                app.id = id.trim_end_matches(".desktop").to_owned();
                if !apps[..builtin].iter().any(|known| known.id == app.id) {
                    apps.push(app);
                }
            }
        }
    }
    apps[builtin..].sort_by_key(|app| app.name.to_lowercase());
    apps
}

pub fn parse_desktop_entry(contents: &str) -> Option<AppEntry> {
    let entry = DesktopEntry::parse(contents)?;
    if let Some(target) = entry.try_exec.as_deref()
        && target.starts_with('/')
        && !std::path::Path::new(target).exists()
    {
        return None;
    }
    if entry.kind.as_deref() != Some("Application") || entry.is_hidden() {
        return None;
    }
    let command = entry.command()?;
    let mut category = None;
    let mut fallback_category = None;
    for item in &entry.categories {
        match item.as_str() {
            "TerminalEmulator" => category = Some("Terminal"),
            "FileManager" => category = Some("Files"),
            "TextEditor" => category = Some("Text Editor"),
            "WebBrowser" => category = Some("Web Browser"),
            other => {
                let fallback = match other {
                    "Development" => "Development",
                    "Graphics" => "Graphics",
                    "AudioVideo" | "Audio" | "Video" => "Media",
                    "Game" => "Game",
                    "Office" => "Office",
                    "Network" => "Internet",
                    "Settings" => "Settings",
                    "System" => "System",
                    "Utility" => "Utility",
                    _ => continue,
                };
                fallback_category.get_or_insert(fallback);
            }
        }
    }
    Some(AppEntry {
        id: String::new(),
        name: entry.name?,
        kind: category
            .map(str::to_owned)
            .or(entry.generic_name)
            .or_else(|| fallback_category.map(str::to_owned))
            .unwrap_or_else(|| "App".into()),
        command,
        icon: entry.icon,
        terminal: entry.terminal,
        working_dir: entry.path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_visible_desktop_entries_and_exec_quoting() {
        let app = parse_desktop_entry(
            "[Desktop Entry]\nType=Application\nName=Crystal Test\nGenericName=Tester\nExec=/usr/bin/test-app --title 'hello world' --name=%c %% %U\nIcon=crystal-test\n",
        )
        .unwrap();
        assert_eq!(app.name, "Crystal Test");
        assert_eq!(app.kind, "Tester");
        assert_eq!(app.icon.as_deref(), Some("crystal-test"));
        assert_eq!(
            app.command,
            [
                "/usr/bin/test-app",
                "--title",
                "hello world",
                "--name=Crystal Test",
                "%"
            ]
        );
        assert!(
            parse_desktop_entry(
                "[Desktop Entry]\nType=Application\nName=Hidden\nExec=hidden\nNoDisplay=true\n"
            )
            .is_none()
        );
    }

    #[test]
    fn filters_apps_case_insensitively_and_matches_windows() {
        let apps = builtin_apps();
        assert_eq!(apps[matching_apps(&apps, "TERM")[0]].name, "Onyx");
        assert_eq!(apps[matching_apps(&apps, "latt")[0]].kind, "Files");
        assert_eq!(
            app_for_window(&apps, "crystal.lattice").unwrap().name,
            "Lattice"
        );
        assert!(app_for_window(&apps, "").is_none());
        assert_eq!(app_for_window(&apps, "Onyx").unwrap().name, "Onyx");
        assert!(app_for_window(&apps, "org.example.onyx").is_none());
        let mut twins = apps.clone();
        twins[1].id = "other.onyx".into();
        assert!(app_for_window(&twins, "onyx").is_none());
        assert_eq!(
            app_for_window(&twins, "other.onyx").unwrap().name,
            "Lattice"
        );
    }

    #[test]
    fn parses_terminal_path_try_exec_and_matches_by_id_or_binary() {
        let htop = parse_desktop_entry(
            "[Desktop Entry]\nType=Application\nName=Htop\nExec=htop\nTerminal=true\nPath=/tmp\n",
        )
        .unwrap();
        assert!(htop.terminal);
        assert_eq!(htop.working_dir.as_deref(), Some("/tmp"));

        let missing = parse_desktop_entry(
            "[Desktop Entry]\nType=Application\nName=Missing\nTryExec=/nonexistent/crystal-test-bin\nExec=/nonexistent/crystal-test-bin\n",
        );
        assert!(missing.is_none());

        let mut apps = builtin_apps();
        apps.push(AppEntry {
            id: "com.example.BraveBrowser".into(),
            name: "Web Browser".into(),
            kind: "Internet".into(),
            command: vec!["/usr/bin/brave-origin".into()],
            icon: Some("brave-origin".into()),
            terminal: false,
            working_dir: None,
        });
        let hits = matching_apps(&apps, "brave");
        assert_eq!(hits.len(), 1);
        assert_eq!(apps[hits[0]].id, "com.example.BraveBrowser");
    }
}
