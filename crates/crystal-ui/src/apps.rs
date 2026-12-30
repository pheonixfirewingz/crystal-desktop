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

/// Chromium-based browsers, by executable name and by Flatpak id. Their
/// pages reach the accessibility bus only when started with
/// [`WEB_ACCESSIBILITY_ARG`]: Chromium otherwise exposes web content only
/// to a process named Orca, which Crystal does not run.
const CHROMIUM_PROGRAMS: &[&str] = &[
    "chromium",
    "chromium-browser",
    "google-chrome",
    "google-chrome-stable",
    "google-chrome-beta",
    "google-chrome-unstable",
    "brave",
    "brave-browser",
    "brave-browser-stable",
    "brave-browser-beta",
    "brave-browser-nightly",
    "brave-origin",
    "microsoft-edge",
    "microsoft-edge-stable",
    "microsoft-edge-beta",
    "microsoft-edge-dev",
    "vivaldi",
    "vivaldi-stable",
    "opera",
    "thorium-browser",
    "ungoogled-chromium",
];
const CHROMIUM_FLATPAKS: &[&str] = &[
    "org.chromium.Chromium",
    "com.google.Chrome",
    "com.brave.Browser",
    "com.microsoft.Edge",
    "com.vivaldi.Vivaldi",
    "com.opera.Opera",
    "io.github.ungoogled_software.ungoogled_chromium",
];

/// Makes a Chromium-based browser expose its pages, not just its frame.
pub const WEB_ACCESSIBILITY_ARG: &str = "--force-renderer-accessibility";

/// Whether `command` (an `Exec` split into words) starts a Chromium-based
/// browser, directly or through `flatpak run`.
pub fn is_chromium_command(command: &[String]) -> bool {
    let Some(program) = command.first() else {
        return false;
    };
    let name = std::path::Path::new(program)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(program);
    if CHROMIUM_PROGRAMS.contains(&name) {
        return true;
    }
    name == "flatpak" && command[1..].iter().any(|word| is_chromium_flatpak(word))
}

/// Whether `app_id` is a Chromium-based browser's Flatpak id.
pub fn is_chromium_flatpak(app_id: &str) -> bool {
    CHROMIUM_FLATPAKS.contains(&app_id)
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

/// Most apps listed. Past this the rest (by name) are left out and
/// [`Discovery::omitted`] says how many.
pub const MAX_APPS: usize = 512;
/// Desktop files looked at over every directory.
const MAX_DESKTOP_FILES: usize = 4096;
/// Subdirectory levels searched below an applications directory
/// (`kde4/foo.desktop` is the desktop id `kde4-foo`).
const MAX_DEPTH: usize = 3;

/// The installed apps, and how many did not fit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Discovery {
    pub apps: Vec<AppEntry>,
    /// Apps left out past [`MAX_APPS`] (or desktop files past the scan
    /// limit), so Start can say that some are missing.
    pub omitted: usize,
}

/// [`discover`]'s apps alone.
pub fn discover_apps() -> Vec<AppEntry> {
    discover().apps
}

/// Crystal's own apps, then the installed desktop entries sorted by name.
/// The first directory in [`application_directories`] that has a desktop
/// id wins. Entries are sorted before the list is cut at [`MAX_APPS`], so
/// it is the same apps that are left out every time.
pub fn discover() -> Discovery {
    let mut apps = builtin_apps();
    if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
        return Discovery { apps, omitted: 0 };
    }
    // Listed only when installed beside the shell, like the other apps.
    for (id, name, kind, binary) in [
        ("crystal.quartz", "Quartz", "Task Manager", "crystal-quartz"),
        ("crystal.opal", "Opal", "Image Viewer", "crystal-opal"),
    ] {
        if sibling(binary).is_some() {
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
    }
    let builtin = apps.len();
    let mut files = Vec::new();
    let mut skipped = 0;
    for directory in application_directories() {
        skipped += desktop_files(&directory, "", 0, &mut files);
    }
    let mut seen = std::collections::HashSet::new();
    for (id, path) in files {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(contents) = read_desktop_file(&path) else {
            continue;
        };
        if let Some(mut app) = parse_desktop_entry(&contents) {
            app.id = id;
            if !apps[..builtin].iter().any(|known| known.id == app.id) {
                apps.push(app);
            }
        }
    }
    apps[builtin..].sort_by_cached_key(|app| (app.name.to_lowercase(), app.id.clone()));
    let omitted = apps.len().saturating_sub(MAX_APPS) + skipped;
    apps.truncate(MAX_APPS);
    Discovery { apps, omitted }
}

/// Adds the `.desktop` files under `directory` to `files` as
/// `(desktop id, path)`; `prefix` is the id prefix of the subdirectory
/// (`kde4-`). Answers how many were left unread past
/// [`MAX_DESKTOP_FILES`].
fn desktop_files(
    directory: &std::path::Path,
    prefix: &str,
    depth: usize,
    files: &mut Vec<(String, std::path::PathBuf)>,
) -> usize {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return 0;
    };
    // Sorted, so the files kept at the limit do not depend on readdir.
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    let mut skipped = 0;
    for entry in entries {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = entry.path();
        if let Some(stem) = name.strip_suffix(".desktop") {
            if files.len() >= MAX_DESKTOP_FILES {
                skipped += 1;
                continue;
            }
            files.push((format!("{prefix}{stem}"), path));
        } else if depth < MAX_DEPTH
            && !name.starts_with('.')
            && entry.file_type().is_ok_and(|kind| kind.is_dir())
        {
            skipped += desktop_files(&path, &format!("{prefix}{name}-"), depth + 1, files);
        }
    }
    skipped
}

fn read_desktop_file(path: &std::path::Path) -> Option<String> {
    use std::io::Read;
    const MAX_DESKTOP_FILE: u64 = crystal_config::desktop_entry::MAX_FILE_BYTES;
    let file = std::fs::File::open(path).ok()?;
    let mut contents = String::new();
    file.take(MAX_DESKTOP_FILE + 1)
        .read_to_string(&mut contents)
        .ok()?;
    (contents.len() as u64 <= MAX_DESKTOP_FILE).then_some(contents)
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
    fn chromium_browsers_are_found_directly_and_through_flatpak() {
        let words = |line: &str| line.split(' ').map(String::from).collect::<Vec<_>>();
        assert!(is_chromium_command(&words("/usr/bin/brave %U")));
        assert!(is_chromium_command(&words("google-chrome-stable")));
        assert!(is_chromium_command(&words(
            "/usr/bin/flatpak run --branch=stable --command=brave com.brave.Browser"
        )));
        assert!(!is_chromium_command(&words("firefox")));
        assert!(!is_chromium_command(&words(
            "flatpak run org.mozilla.firefox"
        )));
        assert!(!is_chromium_command(&[]));
        assert!(is_chromium_flatpak("org.chromium.Chromium"));
    }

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
        // `%f` inside an argument expands (to nothing without a target)
        // instead of dropping the argument.
        let inline_code = parse_desktop_entry(
            "[Desktop Entry]\nType=Application\nName=T\nExec=viewer --open=%f 'two words'\n",
        )
        .unwrap();
        assert_eq!(inline_code.command, ["viewer", "--open=", "two words"]);
    }

    #[test]
    fn desktop_ids_include_subdirectories_and_files_are_found_in_order() {
        let dir = std::env::temp_dir().join(format!("crystal-apps-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("kde4/sub")).unwrap();
        for name in [
            "b.desktop",
            "a.desktop",
            "kde4/foo.desktop",
            "kde4/sub/bar.desktop",
        ] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        std::fs::write(dir.join("notes.txt"), "").unwrap();
        let mut files = Vec::new();
        assert_eq!(desktop_files(&dir, "", 0, &mut files), 0);
        let ids: Vec<_> = files.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["a", "b", "kde4-foo", "kde4-sub-bar"]);
        std::fs::remove_dir_all(dir).unwrap();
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
