//! Desktop-entry and `mimeapps.list` lookup for launching terminal and browser apps.

use crate::supervise::sibling_executable;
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
            && let Some(id) = parse_mimeapps_browser(&contents)
        {
            return Some(id);
        }
    }
    None
}

fn parse_mimeapps_browser(contents: &str) -> Option<String> {
    let mut in_default = false;
    let mut fallback = None;
    for raw in contents.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_default = line == "[Default Applications]";
            continue;
        }
        if !in_default {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let first = value
                .split(';')
                .map(str::trim)
                .find(|entry| !entry.is_empty());
            let Some(first) = first else {
                continue;
            };
            if key.trim() == "x-scheme-handler/https" {
                return Some(first.to_owned());
            }
            if matches!(key.trim(), "x-scheme-handler/http" | "text/html") && fallback.is_none() {
                fallback = Some(first.to_owned());
            }
        }
    }
    fallback
}

fn desktop_is_web_browser(contents: &str) -> bool {
    let mut in_entry = false;
    let mut has_browser = false;
    for raw in contents.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            if in_entry {
                break;
            }
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some((key, val)) = line.split_once('=') {
            match key.trim() {
                "NoDisplay" | "Hidden" if val.trim().eq_ignore_ascii_case("true") => {
                    return false;
                }
                "Categories" if val.split(';').any(|c| c.trim() == "WebBrowser") => {
                    has_browser = true;
                }
                _ => {}
            }
        }
    }
    has_browser
}

fn parse_desktop_exec(contents: &str) -> Option<Vec<String>> {
    let mut in_entry = false;
    for raw in contents.lines() {
        let line = raw.trim();
        if line.starts_with('[') && line.ends_with(']') {
            if in_entry {
                break;
            }
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some((key, val)) = line.split_once('=')
            && key.trim() == "Exec"
        {
            return split_desktop_exec(val.trim());
        }
    }
    None
}

fn split_desktop_exec(exec: &str) -> Option<Vec<String>> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut chars = exec.chars();
    while let Some(ch) = chars.next() {
        if in_quotes {
            match ch {
                '"' => in_quotes = false,
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                _ => current.push(ch),
            }
        } else {
            match ch {
                '"' => in_quotes = true,
                '\\' => {
                    if let Some(next) = chars.next() {
                        current.push(next);
                    }
                }
                c if c.is_ascii_whitespace() => {
                    if !current.is_empty() {
                        args.push(std::mem::take(&mut current));
                    }
                }
                _ => current.push(ch),
            }
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    let cleaned: Vec<String> = args
        .into_iter()
        .filter(|arg| {
            !matches!(
                arg.as_str(),
                "%f" | "%F"
                    | "%u"
                    | "%U"
                    | "%d"
                    | "%D"
                    | "%n"
                    | "%N"
                    | "%i"
                    | "%c"
                    | "%k"
                    | "%v"
                    | "%m"
            )
        })
        .map(|arg| arg.replace("%%", "%"))
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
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

    #[test]
    fn parses_default_browser_from_mimeapps() {
        let mimeapps = "\
[Default Applications]
x-scheme-handler/http=chromium.desktop;
x-scheme-handler/https=firefox.desktop;chromium.desktop;
";
        assert_eq!(
            parse_mimeapps_browser(mimeapps).as_deref(),
            Some("firefox.desktop")
        );
    }
}
