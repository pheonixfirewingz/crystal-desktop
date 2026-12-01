//! Installed applications: XDG desktop-entry discovery, `Exec` parsing,
//! and launching.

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

/// The app a window belongs to, by app ID (case-insensitive, also
/// matching the last dotted component, e.g. `firefox` for
/// `org.mozilla.firefox`).
pub fn app_for_window<'a>(apps: &'a [AppEntry], app_id: &str) -> Option<&'a AppEntry> {
    if app_id.is_empty() {
        return None;
    }
    let app_id = app_id.to_lowercase();
    apps.iter().find(|app| {
        let id = app.id.to_lowercase();
        id == app_id || id.rsplit('.').next() == app_id.rsplit('.').next()
    })
}

fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b':' | b'=' | b'+')
        })
    {
        return arg.to_owned();
    }
    let mut quoted = String::with_capacity(arg.len() + 2);
    quoted.push('\'');
    for ch in arg.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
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
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        directories.push(std::path::PathBuf::from(data_home).join("applications"));
    } else if let Some(home) = &home {
        directories.push(home.join(".local/share/applications"));
    }
    if let Some(home) = &home {
        directories.push(home.join(".local/share/flatpak/exports/share/applications"));
    }
    let data_dirs =
        std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    directories.extend(std::env::split_paths(&data_dirs).map(|path| path.join("applications")));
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
    let mut in_entry = false;
    let mut name = None;
    let mut exec = None;
    let mut application = false;
    let mut hidden = false;
    let mut kind = None;
    let mut category = None;
    let mut fallback_category = None;
    let mut icon = None;
    let mut terminal = false;
    let mut working_dir = None;
    let mut try_exec = None;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry || line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((raw_key, raw_value)) = line.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        let value = raw_value.trim();
        match key {
            "Name" => name = Some(value.to_owned()),
            "Exec" => exec = Some(value),
            "TryExec" if !value.is_empty() => try_exec = Some(value),
            "Type" => application = value == "Application",
            "GenericName" if !value.is_empty() => kind = Some(value.to_owned()),
            "Icon" if !value.is_empty() => icon = Some(value.to_owned()),
            "Terminal" => terminal = value.eq_ignore_ascii_case("true"),
            "Path" if !value.is_empty() => working_dir = Some(value.to_owned()),
            "Categories" => {
                for item in value.split(';') {
                    match item {
                        "TerminalEmulator" => category = Some("Terminal"),
                        "FileManager" => category = Some("Files"),
                        "TextEditor" => category = Some("Text Editor"),
                        "WebBrowser" => category = Some("Web Browser"),
                        "Development" if fallback_category.is_none() => {
                            fallback_category = Some("Development")
                        }
                        "Graphics" if fallback_category.is_none() => {
                            fallback_category = Some("Graphics")
                        }
                        "AudioVideo" | "Audio" | "Video" if fallback_category.is_none() => {
                            fallback_category = Some("Media")
                        }
                        "Game" if fallback_category.is_none() => fallback_category = Some("Game"),
                        "Office" if fallback_category.is_none() => {
                            fallback_category = Some("Office")
                        }
                        "Network" if fallback_category.is_none() => {
                            fallback_category = Some("Internet")
                        }
                        "Settings" if fallback_category.is_none() => {
                            fallback_category = Some("Settings")
                        }
                        "System" if fallback_category.is_none() => {
                            fallback_category = Some("System")
                        }
                        "Utility" if fallback_category.is_none() => {
                            fallback_category = Some("Utility")
                        }
                        _ => {}
                    }
                }
            }
            "Hidden" | "NoDisplay" if value.eq_ignore_ascii_case("true") => hidden = true,
            _ => {}
        }
    }
    if let Some(target) = try_exec
        && target.starts_with('/')
        && !std::path::Path::new(target).exists()
    {
        return None;
    }
    let command = tokenize_exec(exec?)?;
    let name = name?;
    (application && !hidden).then_some(AppEntry {
        id: String::new(),
        name,
        kind: category
            .map(str::to_owned)
            .or(kind)
            .or_else(|| fallback_category.map(str::to_owned))
            .unwrap_or_else(|| "App".into()),
        command,
        icon,
        terminal,
        working_dir,
    })
}

fn tokenize_exec(exec: &str) -> Option<Vec<String>> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut escaped = false;
    for character in exec.chars() {
        if escaped {
            current.push(character);
            escaped = false;
        } else if character == '\\' {
            escaped = true;
        } else if quote == Some(character) {
            quote = None;
        } else if quote.is_none() && matches!(character, '\'' | '"') {
            quote = Some(character);
        } else if quote.is_none() && character.is_whitespace() {
            if !current.is_empty() {
                arguments.push(std::mem::take(&mut current));
            }
        } else {
            current.push(character);
        }
    }
    if quote.is_some() || escaped {
        return None;
    }
    if !current.is_empty() {
        arguments.push(current);
    }
    arguments = arguments
        .into_iter()
        .map(|argument| strip_exec_field_codes(&argument))
        .filter(|argument| !argument.is_empty())
        .collect();
    (!arguments.is_empty()).then_some(arguments)
}

fn strip_exec_field_codes(argument: &str) -> String {
    let mut output = String::new();
    let mut characters = argument.chars();
    while let Some(character) = characters.next() {
        if character != '%' {
            output.push(character);
            continue;
        }
        match characters.next() {
            Some('%') => output.push('%'),
            Some('f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'i' | 'c' | 'k' | 'v' | 'm') => {}
            Some(other) => {
                output.push('%');
                output.push(other);
            }
            None => output.push('%'),
        }
    }
    output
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
                "--name=",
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
