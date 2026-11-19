//! Installed applications: XDG desktop-entry discovery, `Exec` parsing,
//! PNG icon lookup, and launching.

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEntry {
    /// Desktop-file ID without `.desktop`; matched against window app IDs.
    pub id: String,
    pub name: String,
    pub command: Vec<String>,
    pub icon: Option<String>,
}

/// Crystal's own apps, always available and pinned to the dock. Their
/// binaries are found beside `crystal-shell`, so development builds work
/// without installed desktop files.
pub fn builtin_apps() -> Vec<AppEntry> {
    [
        ("crystal.lattice", "Files", "crystal-lattice"),
        ("crystal.onyx", "Terminal", "crystal-onyx"),
        ("crystal.refract", "Settings", "crystal-refract"),
    ]
    .into_iter()
    .map(|(id, name, binary)| AppEntry {
        id: id.into(),
        name: name.into(),
        command: vec![binary.into()],
        icon: None,
    })
    .collect()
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

/// Starts `app`. Crystal binaries resolve beside the running shell.
pub fn launch(app: &AppEntry) -> std::io::Result<std::process::Child> {
    let (program, arguments) = app
        .command
        .split_first()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty Exec"))?;
    let mut path = std::path::PathBuf::from(program);
    if program.starts_with("crystal-")
        && let Ok(mut sibling) = std::env::current_exe()
    {
        sibling.set_file_name(program);
        if sibling.exists() {
            path = sibling;
        }
    }
    std::process::Command::new(path).args(arguments).spawn()
}

pub fn app_icon(name: &str) -> Option<std::sync::Arc<crystal_renderer::ArgbImage>> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};

    static ICONS: OnceLock<Mutex<HashMap<String, Option<Arc<crystal_renderer::ArgbImage>>>>> =
        OnceLock::new();
    let icons = ICONS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(icon) = icons.lock().ok()?.get(name).cloned() {
        return icon;
    }
    let icon = load_app_icon(name).map(Arc::new);
    if let Ok(mut cache) = icons.lock() {
        cache.insert(name.to_owned(), icon.clone());
    }
    icon
}

fn load_app_icon(name: &str) -> Option<crystal_renderer::ArgbImage> {
    let requested = std::path::Path::new(name);
    if requested.is_absolute() {
        return (requested.extension().and_then(|value| value.to_str()) == Some("png"))
            .then(|| crystal_renderer::open_png(requested).ok())
            .flatten();
    }
    if requested.components().count() != 1 {
        return None;
    }
    let filename = if requested.extension().is_some() {
        name.to_owned()
    } else {
        format!("{name}.png")
    };
    let mut roots = Vec::new();
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        roots.push(std::path::PathBuf::from(data_home));
    } else if let Some(home) = std::env::var_os("HOME") {
        roots.push(std::path::PathBuf::from(home).join(".local/share"));
    }
    let data_dirs =
        std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    roots.extend(std::env::split_paths(&data_dirs));
    const SIZES: [&str; 8] = [
        "64x64", "48x48", "128x128", "32x32", "256x256", "24x24", "16x16", "scalable",
    ];
    for root in roots {
        let icons = root.join("icons");
        let mut themes = vec![icons.join("hicolor")];
        if let Ok(entries) = std::fs::read_dir(&icons) {
            themes.extend(
                entries
                    .flatten()
                    .take(32)
                    .map(|entry| entry.path())
                    .filter(|path| path.is_dir()),
            );
        }
        for theme in themes {
            for size in SIZES {
                let candidate = theme.join(size).join("apps").join(&filename);
                if let Ok(icon) = crystal_renderer::open_png(&candidate) {
                    return Some(icon);
                }
            }
        }
        if let Ok(icon) = crystal_renderer::open_png(&root.join("pixmaps").join(&filename)) {
            return Some(icon);
        }
    }
    None
}

pub fn matching_apps<'a>(apps: &'a [AppEntry], query: &str) -> Vec<&'a AppEntry> {
    let query = query.trim().to_lowercase();
    apps.iter()
        .filter(|app| query.is_empty() || app.name.to_lowercase().contains(&query))
        .collect()
}

pub fn discover_apps() -> Vec<AppEntry> {
    let mut apps = builtin_apps();
    if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
        return apps;
    }
    let mut directories = Vec::new();
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        directories.push(std::path::PathBuf::from(data_home).join("applications"));
    } else if let Some(home) = std::env::var_os("HOME") {
        directories.push(std::path::PathBuf::from(home).join(".local/share/applications"));
    }
    let data_dirs =
        std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    directories.extend(std::env::split_paths(&data_dirs).map(|path| path.join("applications")));

    let mut seen = std::collections::HashSet::new();
    let builtin = apps.len();
    for directory in directories {
        let Ok(entries) = std::fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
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
            let Ok(contents) = std::fs::read_to_string(&path) else {
                continue;
            };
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
    let mut icon = None;
    for line in contents.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry || line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match key {
            "Name" => name = Some(value.to_owned()),
            "Exec" => exec = Some(value),
            "Type" => application = value == "Application",
            "Icon" => icon = Some(value.to_owned()),
            "Hidden" | "NoDisplay" if value.eq_ignore_ascii_case("true") => hidden = true,
            _ => {}
        }
    }
    let command = tokenize_exec(exec?)?;
    let name = name?;
    (application && !hidden).then_some(AppEntry {
        id: String::new(),
        name,
        command,
        icon,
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
            "[Desktop Entry]\nType=Application\nName=Crystal Test\nExec=/usr/bin/test-app --title 'hello world' --name=%c %% %U\nIcon=crystal-test\n",
        )
        .unwrap();
        assert_eq!(app.name, "Crystal Test");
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
        assert_eq!(matching_apps(&apps, "TERM")[0].name, "Terminal");
        assert_eq!(
            app_for_window(&apps, "crystal.lattice").unwrap().name,
            "Files"
        );
        assert!(app_for_window(&apps, "").is_none());
    }
}
