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
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(data_home).join("applications"));
    } else if let Some(home) = &home {
        dirs.push(home.join(".local/share/applications"));
    }
    if let Some(home) = &home {
        dirs.push(home.join(".local/share/flatpak/exports/share/applications"));
    }
    let data_dirs =
        std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    for entry in std::env::split_paths(&data_dirs) {
        if !entry.as_os_str().is_empty() {
            dirs.push(entry.join("applications"));
        }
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

fn first_web_browser_desktop_command() -> Option<Command> {
    for dir in desktop_app_dirs() {
        let Ok(entries) = crystal_sys::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten().take(512) {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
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
    if let Some(config_home) = std::env::var_os("XDG_CONFIG_HOME") {
        paths.push(PathBuf::from(config_home).join("mimeapps.list"));
    } else if let Some(home) = std::env::var_os("HOME") {
        paths.push(PathBuf::from(home).join(".config/mimeapps.list"));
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
