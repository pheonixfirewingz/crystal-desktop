//! Desktop-entry and `mimeapps.list` lookup for launching terminal and browser apps.

use crate::supervise::sibling_executable;
use crystal_config::desktop_entry::{self, DesktopEntry};
use std::path::PathBuf;
use std::process::Command;

pub(crate) fn terminal_command(configured_id: &str) -> Command {
    if !configured_id.is_empty()
        && configured_id != "crystal.onyx"
        && let Some(cmd) = command_for_desktop_id(configured_id)
    {
        return cmd;
    }
    Command::new(sibling_executable("crystal-onyx"))
}

pub(crate) fn browser_command(configured_id: &str) -> Command {
    if !configured_id.is_empty() {
        if let Some(cmd) = command_for_desktop_id(configured_id) {
            return cmd;
        }
        return Command::new(configured_id);
    }
    if let Some(desktop_id) = default_browser_from_mimeapps()
        && let Some(cmd) = command_for_desktop_id(&desktop_id)
    {
        return cmd;
    }
    if let Ok(browser) = std::env::var("BROWSER")
        && let Some(first) = browser.split(':').find(|s| !s.trim().is_empty())
    {
        return Command::new(first.trim());
    }
    if let Some(cmd) = first_web_browser_desktop_command() {
        return cmd;
    }
    let mut fallback = Command::new("xdg-open");
    fallback.arg("https://");
    fallback
}

fn desktop_app_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(data_home) = crystal_sys::dirs::data_home() {
        dirs.push(data_home.join("applications"));
    }
    if let Some(home) = crystal_sys::dirs::home() {
        dirs.push(home.join(".local/share/flatpak/exports/share/applications"));
    }
    for entry in crystal_sys::dirs::data_dirs() {
        dirs.push(entry.join("applications"));
    }
    dirs
}

fn command_for_desktop_id(desktop_id: &str) -> Option<Command> {
    let file_name = if desktop_id.ends_with(".desktop") {
        desktop_id.to_owned()
    } else {
        format!("{desktop_id}.desktop")
    };
    for dir in desktop_app_dirs() {
        let candidate = dir.join(&file_name);
        if let Ok(contents) = crystal_sys::fs::read_to_string(&candidate)
            && let Some(argv) = parse_desktop_exec(&contents)
        {
            return command_from_argv(&argv);
        }
    }
    None
}

/// Browsers looked up by id before any directory is read.
const KNOWN_BROWSERS: &[&str] = &[
    "firefox",
    "org.mozilla.firefox",
    "chromium",
    "org.chromium.Chromium",
    "google-chrome",
    "com.google.Chrome",
    "brave-browser",
    "com.brave.Browser",
    "org.gnome.Epiphany",
    "librewolf",
    "io.gitlab.librewolf-community",
    "vivaldi-stable",
    "microsoft-edge",
];
/// Entries read in all, across every directory, when no known browser is
/// installed: this runs on the compositor thread (Super+B).
const MAX_SCANNED_ENTRIES: usize = 256;

fn first_web_browser_desktop_command() -> Option<Command> {
    if let Some(cmd) = KNOWN_BROWSERS
        .iter()
        .find_map(|id| command_for_desktop_id(id))
    {
        return Some(cmd);
    }
    let mut budget = MAX_SCANNED_ENTRIES;
    for dir in desktop_app_dirs() {
        let Ok(entries) = crystal_sys::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            if budget == 0 {
                return None;
            }
            budget -= 1;
            let Ok(contents) = crystal_sys::fs::read_to_string(&path) else {
                continue;
            };
            if desktop_is_web_browser(&contents)
                && let Some(argv) = parse_desktop_exec(&contents)
                && let Some(cmd) = command_from_argv(&argv)
            {
                return Some(cmd);
            }
        }
    }
    None
}

fn default_browser_from_mimeapps() -> Option<String> {
    let mut paths = Vec::new();
    if let Some(config_home) = crystal_sys::dirs::config_home() {
        paths.push(config_home.join("mimeapps.list"));
    }
    for dir in desktop_app_dirs() {
        paths.push(dir.join("mimeapps.list"));
    }
    for path in paths {
        if let Ok(contents) = crystal_sys::fs::read_to_string(&path)
            && let Some(id) = desktop_entry::default_browser(&contents)
        {
            return Some(id);
        }
    }
    None
}

fn desktop_is_web_browser(contents: &str) -> bool {
    DesktopEntry::parse(contents).is_some_and(|entry| {
        !entry.is_hidden() && entry.categories.iter().any(|c| c == "WebBrowser")
    })
}

fn parse_desktop_exec(contents: &str) -> Option<Vec<String>> {
    DesktopEntry::parse(contents)?.command()
}

fn command_from_argv(argv: &[String]) -> Option<Command> {
    let (program, rest) = argv.split_first()?;
    let mut cmd = if program.starts_with("crystal-") {
        Command::new(sibling_executable(program))
    } else {
        Command::new(program)
    };
    cmd.args(rest);
    Some(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_exec_and_strips_field_codes() {
        let desktop = "\
[Desktop Entry]
Type=Application
Name=Firefox
Categories=Network;WebBrowser;
Exec=\"/usr/bin/firefox\" --new-window %u
";
        assert!(desktop_is_web_browser(desktop));
        assert_eq!(
            parse_desktop_exec(desktop),
            Some(vec!["/usr/bin/firefox".into(), "--new-window".into()])
        );
    }
}
