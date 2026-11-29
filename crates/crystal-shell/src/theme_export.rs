//! Passes Crystal's adaptive look on to GTK, Qt, Electron, and X11 apps.
//!
//! Crystal has no light or dark mode: the glass follows the wallpaper. Apps
//! that only know light and dark get the side Crystal is on (smoked glass
//! is dark), the accent colour, the pointer theme and size, and high
//! contrast:
//!
//! - **`org.freedesktop.impl.portal.Settings`** on the session bus
//!   (`org.freedesktop.appearance`: `color-scheme`, `accent-color`,
//!   `contrast`), which libadwaita, Qt 6, Firefox, Chromium, and Electron read
//!   through `xdg-desktop-portal` and follow live, Flatpaks included.
//! - **Config files** for apps that read them at start-up: GTK 3/4
//!   `settings.ini` (dark preference, cursor), a `crystal-colors.css`
//!   imported from `gtk.css` (accent), `kdeglobals` (Qt/KDE colour scheme and
//!   accent), and `~/.icons/default/index.theme` (the X cursor theme).
//!
//! Files are rewritten only when what Crystal manages in them changed, and
//! every other line in them is kept. The portal thread sleeps in `poll` on
//! the bus and a waker; nothing runs while the look stays the same.

use crystal_config::Config;
use crystal_renderer::{Side, Tokens};
use crystal_sys::fd::AsFd;
use crystal_sys::poll::{PollFd, Waker};
use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const PORTAL_NAME: &str = "org.freedesktop.impl.portal.desktop.crystal";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SETTINGS: &str = "org.freedesktop.impl.portal.Settings";
const APPEARANCE: &str = "org.freedesktop.appearance";
const MARKER: &str = "# Managed by Crystal (crystal-shell theme export).";

/// What apps are told about Crystal's look.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub dark: bool,
    /// `0xRRGGBB`.
    pub accent: u32,
    pub contrast: bool,
    pub cursor_theme: String,
    pub cursor_size: u32,
}

impl Look {
    pub fn new(tokens: &Tokens, config: &Config) -> Self {
        Self {
            dark: tokens.side == Side::Dim,
            accent: tokens.accent & 0x00ff_ffff,
            contrast: config.preference("contrast", "off") == "on",
            cursor_theme: config.preference("cursor_theme", "Adwaita").to_owned(),
            cursor_size: match config.preference("pointer_size", "Normal") {
                "Large" => 32,
                "Extra large" => 48,
                _ => 24,
            },
        }
    }

    fn rgb(&self) -> (u8, u8, u8) {
        (
            (self.accent >> 16) as u8,
            (self.accent >> 8) as u8,
            self.accent as u8,
        )
    }

    /// Black or white text on the accent, whichever reads better.
    fn on_accent(&self) -> &'static str {
        let (r, g, b) = self.rgb();
        let luma = 0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b);
        if luma > 150.0 { "#000000" } else { "#ffffff" }
    }

    fn hex(&self) -> String {
        format!("#{:06x}", self.accent)
    }

    /// The portal's `org.freedesktop.appearance` values.
    fn appearance(&self) -> Vec<(&'static str, Value)> {
        let (r, g, b) = self.rgb();
        vec![
            ("color-scheme", Value::U32(if self.dark { 1 } else { 2 })),
            (
                "accent-color",
                Value::Struct(vec![
                    Value::F64(f64::from(r) / 255.0),
                    Value::F64(f64::from(g) / 255.0),
                    Value::F64(f64::from(b) / 255.0),
                ]),
            ),
            ("contrast", Value::U32(u32::from(self.contrast))),
        ]
    }
}

/// Sets `key=value` in `[section]` of INI text, keeping everything else.
pub fn set_ini(text: &str, section: &str, values: &[(&str, String)]) -> String {
    let header = format!("[{section}]");
    let mut out: Vec<String> = Vec::new();
    let mut in_section = false;
    let mut seen_section = false;
    let mut written = false;
    let flush = |out: &mut Vec<String>| {
        while out.last().is_some_and(|line| line.trim().is_empty()) {
            out.pop();
        }
        out.extend(values.iter().map(|(key, value)| format!("{key}={value}")));
        out.push(String::new());
    };
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_section && !written {
                flush(&mut out);
                written = true;
            }
            in_section = trimmed == header;
            seen_section |= in_section;
        } else if in_section
            && let Some((key, _)) = trimmed.split_once('=')
            && values.iter().any(|(name, _)| *name == key.trim())
        {
            continue;
        }
        out.push(line.to_owned());
    }
    if in_section && !written {
        flush(&mut out);
    } else if !seen_section {
        if out.last().is_some_and(|line| !line.trim().is_empty()) {
            out.push(String::new());
        }
        out.push(header);
        flush(&mut out);
    }
    while out.last().is_some_and(|line| line.trim().is_empty()) {
        out.pop();
    }
    let mut text = out.join("\n");
    text.push('\n');
    text
}

fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
}

/// Writes `content` to `path` if it differs, atomically.
fn write_if_changed(path: &Path, content: &str) -> io::Result<()> {
    if std::fs::read_to_string(path).is_ok_and(|old| old == content) {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let staging = path.with_extension("crystal-new");
    std::fs::write(&staging, content)?;
    std::fs::rename(staging, path)
}

fn gtk_css(look: &Look, gtk4: bool) -> String {
    let accent = look.hex();
    let on = look.on_accent();
    if gtk4 {
        format!(
            "/* {MARKER} */\n@define-color accent_color {accent};\n\
             @define-color accent_bg_color {accent};\n@define-color accent_fg_color {on};\n"
        )
    } else {
        format!(
            "/* {MARKER} */\n@define-color theme_selected_bg_color {accent};\n\
             @define-color theme_selected_fg_color {on};\n"
        )
    }
}

/// `gtk.css` importing Crystal's colours first, so the user's own rules win.
pub fn with_import(css: &str) -> String {
    let import = "@import url(\"crystal-colors.css\");";
    if css.contains(import) {
        return css.to_owned();
    }
    format!("{import}\n{css}")
}

/// Writes the config files apps read at start-up.
pub fn export_files(look: &Look) -> io::Result<()> {
    let Some(config) = config_home() else {
        return Ok(());
    };
    let read = |path: &Path| std::fs::read_to_string(path).unwrap_or_default();
    for (dir, gtk4) in [("gtk-3.0", false), ("gtk-4.0", true)] {
        let settings = config.join(dir).join("settings.ini");
        let updated = set_ini(
            &read(&settings),
            "Settings",
            &[
                (
                    "gtk-application-prefer-dark-theme",
                    if look.dark { "1" } else { "0" }.into(),
                ),
                ("gtk-cursor-theme-name", look.cursor_theme.clone()),
                ("gtk-cursor-theme-size", look.cursor_size.to_string()),
            ],
        );
        write_if_changed(&settings, &updated)?;
        write_if_changed(
            &config.join(dir).join("crystal-colors.css"),
            &gtk_css(look, gtk4),
        )?;
        let css = config.join(dir).join("gtk.css");
        write_if_changed(&css, &with_import(&read(&css)))?;
    }
    let (r, g, b) = look.rgb();
    let kdeglobals = config.join("kdeglobals");
    let updated = set_ini(
        &read(&kdeglobals),
        "General",
        &[
            (
                "ColorScheme",
                if look.dark {
                    "BreezeDark"
                } else {
                    "BreezeLight"
                }
                .into(),
            ),
            ("AccentColor", format!("{r},{g},{b}")),
        ],
    );
    write_if_changed(&kdeglobals, &updated)?;
    // The X cursor default, unless the user set their own.
    if let Some(home) = std::env::var_os("HOME") {
        let index = PathBuf::from(home).join(".icons/default/index.theme");
        let existing = read(&index);
        if existing.is_empty() || existing.starts_with(MARKER) {
            write_if_changed(
                &index,
                &format!(
                    "{MARKER}\n[Icon Theme]\nName=Default\nInherits={}\n",
                    look.cursor_theme
                ),
            )?;
        }
    }
    Ok(())
}

/// Picks the settings a `ReadAll` namespace list asks for (`*` suffixes
/// are globs; an empty list means all).
pub fn wants(namespaces: &[String], namespace: &str) -> bool {
    namespaces.is_empty()
        || namespaces
            .iter()
            .any(|pattern| match pattern.strip_suffix('*') {
                Some(prefix) => namespace.starts_with(prefix),
                None => pattern == namespace || pattern.is_empty(),
            })
}

fn answer(bus: &mut Bus, call: &Message, look: &Look) -> io::Result<()> {
    if call.path != PORTAL_PATH {
        return bus.reply_error(
            call,
            "org.freedesktop.DBus.Error.UnknownObject",
            "No such object",
        );
    }
    match (call.interface.as_str(), call.member.as_str()) {
        (SETTINGS, "ReadAll") => {
            let namespaces: Vec<String> = call
                .args
                .first()
                .map(|list| {
                    list.items()
                        .iter()
                        .filter_map(|item| item.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let mut entries = Vec::new();
            if wants(&namespaces, APPEARANCE) {
                entries.push((Value::str(APPEARANCE), Value::properties(look.appearance())));
            }
            bus.reply(
                call,
                &[Value::Dict {
                    key: "s".into(),
                    value: "a{sv}".into(),
                    entries,
                }],
            )
        }
        (SETTINGS, "Read") => {
            let namespace = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default();
            let key = call.args.get(1).and_then(Value::as_str).unwrap_or_default();
            match look
                .appearance()
                .into_iter()
                .find(|(name, _)| namespace == APPEARANCE && *name == key)
            {
                Some((_, value)) => bus.reply(call, &[Value::variant(value)]),
                None => bus.reply_error(
                    call,
                    "org.freedesktop.portal.Error.NotFound",
                    "Requested setting not found",
                ),
            }
        }
        ("org.freedesktop.DBus.Properties", "Get") => {
            bus.reply(call, &[Value::variant(Value::U32(1))])
        }
        ("org.freedesktop.DBus.Peer", "Ping") => bus.reply(call, &[]),
        _ => bus.reply_error(
            call,
            "org.freedesktop.DBus.Error.UnknownMethod",
            "Unknown method",
        ),
    }
}

/// The settings portal backend, on its own thread.
pub struct Portal {
    look: Arc<Mutex<Option<Look>>>,
    waker: Arc<Waker>,
}

impl Portal {
    /// Takes the backend's bus name and serves it until the shell exits.
    pub fn start() -> Option<Self> {
        let look = Arc::new(Mutex::new(None::<Look>));
        let waker = Arc::new(Waker::new().ok()?);
        let (shared, wake) = (Arc::clone(&look), Arc::clone(&waker));
        std::thread::Builder::new()
            .name("shell-settings-portal".into())
            .spawn(move || {
                let Ok(mut bus) = Bus::open(BusKind::Session) else {
                    return;
                };
                // Replace a stale owner (a crashed shell's), never queue.
                if bus.request_name(PORTAL_NAME, 0x2 | 0x4).is_err() {
                    return;
                }
                let mut sent: Option<Look> = None;
                loop {
                    let (bus_ready, woken) = {
                        let mut fds = [
                            PollFd::readable(bus.as_fd()),
                            PollFd::readable(wake.as_fd()),
                        ];
                        if crystal_sys::poll::wait(&mut fds, None).is_err() {
                            return;
                        }
                        (fds[0].is_ready(), fds[1].is_ready())
                    };
                    let current = shared.lock().ok().and_then(|look| look.clone());
                    if woken {
                        let _ = wake.drain();
                        if let Some(look) = &current
                            && sent.as_ref() != Some(look)
                        {
                            let old = sent.as_ref().map(Look::appearance).unwrap_or_default();
                            for (key, value) in look.appearance() {
                                if old.iter().any(|(k, v)| *k == key && *v == value) {
                                    continue;
                                }
                                let _ = bus.signal(
                                    PORTAL_PATH,
                                    SETTINGS,
                                    "SettingChanged",
                                    &[
                                        Value::str(APPEARANCE),
                                        Value::str(key),
                                        Value::variant(value),
                                    ],
                                );
                            }
                            sent = Some(look.clone());
                        }
                    }
                    if bus_ready {
                        let Ok(messages) = bus.receive() else {
                            return;
                        };
                        let look = current.unwrap_or(Look {
                            dark: false,
                            accent: 0x2f7cf0,
                            contrast: false,
                            cursor_theme: "Adwaita".into(),
                            cursor_size: 24,
                        });
                        for message in messages {
                            if message.kind == Some(Kind::Call) {
                                let _ = answer(&mut bus, &message, &look);
                            }
                        }
                    }
                }
            })
            .ok()?;
        Some(Self { look, waker })
    }

    pub fn update(&self, look: &Look) {
        if let Ok(mut slot) = self.look.lock()
            && slot.as_ref() != Some(look)
        {
            *slot = Some(look.clone());
            self.waker.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_ini_sections_in_place() {
        let text = "[Settings]\ngtk-theme-name=Adwaita\ngtk-application-prefer-dark-theme=0\n\n[Other]\nx=1\n";
        let out = set_ini(
            text,
            "Settings",
            &[("gtk-application-prefer-dark-theme", "1".into())],
        );
        assert_eq!(
            out,
            "[Settings]\ngtk-theme-name=Adwaita\ngtk-application-prefer-dark-theme=1\n\n[Other]\nx=1\n"
        );
        assert_eq!(
            set_ini("", "General", &[("AccentColor", "1,2,3".into())]),
            "[General]\nAccentColor=1,2,3\n"
        );
        assert_eq!(
            set_ini("[A]\nk=v\n", "General", &[("x", "y".into())]),
            "[A]\nk=v\n\n[General]\nx=y\n"
        );
        // Idempotent.
        let once = set_ini(text, "Settings", &[("a", "b".into())]);
        assert_eq!(set_ini(&once, "Settings", &[("a", "b".into())]), once);
    }

    #[test]
    fn imports_crystal_colours_once() {
        let css = with_import("window { color: red; }\n");
        assert!(css.starts_with("@import url(\"crystal-colors.css\");\n"));
        assert_eq!(with_import(&css), css);
    }

    #[test]
    fn describes_the_look_to_the_portal() {
        let look = Look {
            dark: true,
            accent: 0xff_0000,
            contrast: false,
            cursor_theme: "Adwaita".into(),
            cursor_size: 24,
        };
        let appearance = look.appearance();
        assert_eq!(appearance[0], ("color-scheme", Value::U32(1)));
        assert_eq!(
            appearance[1].1,
            Value::Struct(vec![Value::F64(1.0), Value::F64(0.0), Value::F64(0.0)])
        );
        assert_eq!(look.on_accent(), "#ffffff");
        assert!(wants(&[], APPEARANCE));
        assert!(wants(&["org.freedesktop.*".into()], APPEARANCE));
        assert!(!wants(&["org.gnome.*".into()], APPEARANCE));
        assert!(gtk_css(&look, true).contains("@define-color accent_bg_color #ff0000;"));
    }
}
