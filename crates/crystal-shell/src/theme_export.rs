//! Passes Crystal's adaptive look on to GTK, Qt, Electron, and X11 apps.
//!
//! Crystal has no light or dark mode: the glass follows the wallpaper. Apps
//! that only know light and dark get the side Crystal is on (smoked glass
//! is dark), the accent colour, the pointer theme and size, the text size,
//! and high contrast:
//!
//! - **`org.freedesktop.impl.portal.Settings`** on the session bus
//!   (`org.freedesktop.appearance`: `color-scheme`, `accent-color`,
//!   `contrast`), which libadwaita, Qt 6, Firefox, Chromium, and Electron read
//!   through `xdg-desktop-portal` and follow live, Flatpaks included; and
//!   GNOME's own `org.gnome.desktop.interface` (`cursor-theme`,
//!   `cursor-size`, `text-scaling-factor`), which GTK reads the same way.
//! - **Config files** for apps that read them at start-up: GTK 3/4
//!   `settings.ini` (dark preference, cursor, text size), a `crystal-colors.css`
//!   imported from `gtk.css` (accent), `kdeglobals` (Qt/KDE colour scheme and
//!   accent), and `~/.icons/default/index.theme` (the X cursor theme).
//!
//! Qt takes the sizes from its environment
//! (`Config::toolkit_environment`).
//!
//! Files are rewritten only when what Crystal manages in them changed, and
//! every other line in them is kept. The portal thread sleeps in `poll` on
//! the bus and a waker; nothing runs while the look stays the same.

use crystal_config::Config;
use crystal_renderer::{Side, Tokens};
use crystal_ui::dbus::Value;
use std::io;
use std::path::{Path, PathBuf};

pub const APPEARANCE: &str = "org.freedesktop.appearance";
pub const INTERFACE: &str = "org.gnome.desktop.interface";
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
    pub text_scale: f32,
}

impl Look {
    pub fn new(tokens: &Tokens, config: &Config) -> Self {
        Self {
            dark: tokens.side == Side::Dim,
            accent: tokens.accent & 0x00ff_ffff,
            contrast: config.preference("contrast", "off") == "on",
            cursor_theme: config.preference("cursor_theme", "Adwaita").to_owned(),
            cursor_size: crystal_config::pointer_size(config.preference("pointer_size", "Normal")),
            text_scale: crystal_config::text_scale(config.preference("text_size", "Default")),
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

    /// The text scale without the noise of widening it.
    fn text_factor(&self) -> f64 {
        (f64::from(self.text_scale) * 100.0).round() / 100.0
    }

    fn hex(&self) -> String {
        format!("#{:06x}", self.accent)
    }

    /// The portal's settings: namespace, key, and value.
    pub(crate) fn settings(&self) -> Vec<(&'static str, &'static str, Value)> {
        let (r, g, b) = self.rgb();
        vec![
            (
                APPEARANCE,
                "color-scheme",
                Value::U32(if self.dark { 1 } else { 2 }),
            ),
            (
                APPEARANCE,
                "accent-color",
                Value::Struct(vec![
                    Value::F64(f64::from(r) / 255.0),
                    Value::F64(f64::from(g) / 255.0),
                    Value::F64(f64::from(b) / 255.0),
                ]),
            ),
            (APPEARANCE, "contrast", Value::U32(u32::from(self.contrast))),
            (
                INTERFACE,
                "cursor-theme",
                Value::Str(self.cursor_theme.clone()),
            ),
            (
                INTERFACE,
                "cursor-size",
                Value::I32(self.cursor_size as i32),
            ),
            (
                INTERFACE,
                "text-scaling-factor",
                Value::F64(self.text_factor()),
            ),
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
                // 1024ths of a dot per inch.
                (
                    "gtk-xft-dpi",
                    format!("{:.0}", 96.0 * 1024.0 * look.text_factor()),
                ),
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
            cursor_size: 48,
            text_scale: 1.15,
        };
        let settings = look.settings();
        assert_eq!(settings[0], (APPEARANCE, "color-scheme", Value::U32(1)));
        assert_eq!(
            settings[1].2,
            Value::Struct(vec![Value::F64(1.0), Value::F64(0.0), Value::F64(0.0)])
        );
        assert!(settings.contains(&(INTERFACE, "cursor-size", Value::I32(48))));
        assert!(settings.contains(&(INTERFACE, "text-scaling-factor", Value::F64(1.15))));
        assert_eq!(look.on_accent(), "#ffffff");
        assert!(wants(&[], APPEARANCE));
        assert!(wants(&["org.freedesktop.*".into()], APPEARANCE));
        assert!(!wants(&["org.gnome.*".into()], APPEARANCE));
        assert!(gtk_css(&look, true).contains("@define-color accent_bg_color #ff0000;"));
    }
}
