//! Default Apps: which installed app opens each kind of file, and
//! Crystal's recommended apps for the jobs it does not do natively.
//!
//! Crystal's own image viewer, Opal, reads PNG, JPEG, BMP, WebP, JPEG XL,
//! and SVG; its desktop file lists only those, so choosing it for Images
//! leaves GIF, HEIF, AVIF, and TIFF with the apps that read them. Crystal
//! 1.0 ships no document viewer, media player, calculator, calendar, or
//! mail app of its own: well-maintained GNOME apps from Flathub do these
//! jobs, cost nothing until opened, and Bazaar (the distribution's store)
//! keeps them updated. Writing them natively would mean PDF and video
//! decoders that the closed dependency allowlist cannot provide. Refract offers each one with a single Install
//! button (`flatpak install --user`, no administrator needed) and sets it as
//! the default when it arrives.
//!
//! Defaults are written to `$XDG_CONFIG_HOME/mimeapps.list`, the file every
//! toolkit and `xdg-open` (and so Lattice) read.

use crate::admin::{self, Task};
use crystal_sys::fd::BorrowedFd;
use std::path::{Path, PathBuf};

/// Desktop files read at most.
const MAX_HANDLERS: usize = 256;
const FLATHUB: &str = "https://dl.flathub.org/repo/flathub.flatpakrepo";

/// A kind of file and the app recommended for it.
pub struct Role {
    /// The Default Apps picker that chooses it.
    pub key: &'static str,
    pub label: &'static str,
    /// The MIME types this role sets; the first decides which apps are
    /// offered.
    pub mime_types: &'static [&'static str],
    /// The Flathub app Crystal recommends, and its name.
    pub recommended: (&'static str, &'static str),
}

pub const ROLES: [Role; 7] = [
    Role {
        key: "role_images",
        label: "Images",
        mime_types: &[
            "image/png",
            "image/jpeg",
            "image/webp",
            "image/gif",
            "image/heif",
            "image/avif",
            "image/svg+xml",
            "image/tiff",
            "image/bmp",
            "image/jxl",
        ],
        recommended: ("org.gnome.Loupe", "Loupe"),
    },
    Role {
        key: "role_documents",
        label: "PDF documents",
        mime_types: &["application/pdf", "application/epub+zip"],
        recommended: ("org.gnome.Papers", "Papers"),
    },
    Role {
        key: "role_video",
        label: "Video",
        mime_types: &[
            "video/mp4",
            "video/x-matroska",
            "video/webm",
            "video/quicktime",
            "video/x-msvideo",
            "video/mpeg",
            "video/ogg",
        ],
        recommended: ("org.gnome.Showtime", "Showtime"),
    },
    Role {
        key: "role_music",
        label: "Music",
        mime_types: &[
            "audio/mpeg",
            "audio/flac",
            "audio/ogg",
            "audio/x-wav",
            "audio/mp4",
            "audio/x-opus+ogg",
            "audio/aac",
        ],
        recommended: ("org.gnome.Decibels", "Decibels"),
    },
    Role {
        key: "role_mail",
        label: "Mail",
        mime_types: &["x-scheme-handler/mailto", "message/rfc822"],
        recommended: ("org.mozilla.Thunderbird", "Thunderbird"),
    },
    Role {
        key: "role_calendar",
        label: "Calendar",
        mime_types: &["text/calendar", "x-scheme-handler/webcal"],
        recommended: ("org.gnome.Calendar", "Calendar"),
    },
    Role {
        key: "role_calculator",
        label: "Calculator",
        mime_types: &[],
        recommended: ("org.gnome.Calculator", "Calculator"),
    },
];

/// An installed app that can open some MIME types.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handler {
    /// Desktop file ID with `.desktop`.
    pub id: String,
    pub name: String,
    pub mime_types: Vec<String>,
}

/// `Name` and `MimeType` of a desktop entry that is shown.
pub fn parse_handler(id: &str, text: &str) -> Option<Handler> {
    let (mut name, mut mime, mut in_entry, mut hidden) = (None, Vec::new(), false, false);
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some(value) = line.strip_prefix("Name=") {
            name.get_or_insert_with(|| value.to_owned());
        } else if let Some(value) = line.strip_prefix("MimeType=") {
            mime = value
                .split(';')
                .filter(|m| !m.is_empty())
                .take(256)
                .map(str::to_owned)
                .collect();
        } else if line == "NoDisplay=true" || line == "Hidden=true" {
            hidden = true;
        }
    }
    (!hidden).then_some(Handler {
        id: id.to_owned(),
        name: name?,
        mime_types: mime,
    })
}

fn application_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(data) = std::env::var_os("XDG_DATA_HOME") {
        dirs.push(PathBuf::from(data).join("applications"));
    } else if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/applications"));
    }
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join(".local/share/flatpak/exports/share/applications"));
    }
    let system =
        std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    dirs.extend(
        system
            .split(':')
            .filter(|d| !d.is_empty())
            .map(|d| Path::new(d).join("applications")),
    );
    let flatpak = PathBuf::from("/var/lib/flatpak/exports/share/applications");
    if !dirs.contains(&flatpak) {
        dirs.push(flatpak);
    }
    dirs
}

fn read_handlers() -> Vec<Handler> {
    let mut seen = std::collections::HashSet::new();
    let mut handlers = Vec::new();
    for dir in application_dirs() {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !id.ends_with(".desktop") || !seen.insert(id.clone()) {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(entry.path())
                && let Some(handler) = parse_handler(&id, &text)
                && !handler.mime_types.is_empty()
            {
                handlers.push(handler);
                if handlers.len() >= MAX_HANDLERS {
                    return handlers;
                }
            }
        }
    }
    handlers.sort_by_key(|handler| handler.name.to_lowercase());
    handlers
}

pub fn mimeapps_path() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|config| config.join("mimeapps.list"))
}

/// The `[Default Applications]` choice for `mime` in a mimeapps.list.
pub fn default_for(text: &str, mime: &str) -> Option<String> {
    let mut in_defaults = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_defaults = line == "[Default Applications]";
            continue;
        }
        if in_defaults
            && let Some((key, value)) = line.split_once('=')
            && key.trim() == mime
        {
            return value
                .split(';')
                .map(str::trim)
                .find(|id| !id.is_empty())
                .map(str::to_owned);
        }
    }
    None
}

/// mimeapps.list with `app` as the default for each of `mime_types`,
/// keeping every other line.
pub fn set_defaults(text: &str, mime_types: &[&str], app: &str) -> String {
    let mut out = Vec::new();
    let mut in_defaults = false;
    let mut found_section = false;
    let mut written = false;
    let new_lines = || mime_types.iter().map(|mime| format!("{mime}={app};"));
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_defaults && !written {
                out.extend(new_lines());
                written = true;
            }
            in_defaults = trimmed == "[Default Applications]";
            found_section |= in_defaults;
            out.push(line.to_owned());
            continue;
        }
        if in_defaults
            && let Some((key, _)) = trimmed.split_once('=')
            && mime_types.contains(&key.trim())
        {
            continue;
        }
        out.push(line.to_owned());
    }
    if in_defaults && !written {
        // Drop trailing blank lines inside the section before appending.
        while out.last().is_some_and(|line| line.trim().is_empty()) {
            out.pop();
        }
        out.extend(new_lines());
    } else if !found_section {
        if out.last().is_some_and(|line| !line.trim().is_empty()) {
            out.push(String::new());
        }
        out.push("[Default Applications]".into());
        out.extend(new_lines());
    }
    let mut text = out.join("\n");
    text.push('\n');
    text
}

pub struct Snapshot {
    pub handlers: Vec<Handler>,
    pub mimeapps: String,
}

impl Snapshot {
    /// Apps that open the role's main type.
    pub fn handlers_for<'a>(&'a self, role: &'a Role) -> impl Iterator<Item = &'a Handler> {
        self.handlers.iter().filter(move |handler| {
            role.mime_types
                .first()
                .is_some_and(|mime| handler.mime_types.iter().any(|m| m == mime))
        })
    }

    pub fn current(&self, role: &Role) -> Option<&Handler> {
        let id = default_for(&self.mimeapps, role.mime_types.first()?)?;
        self.handlers.iter().find(|handler| handler.id == id)
    }

    /// Whether the role's recommended app is installed.
    pub fn has_recommended(&self, role: &Role) -> bool {
        let id = format!("{}.desktop", role.recommended.0);
        self.handlers.iter().any(|handler| handler.id == id)
            || application_dirs().iter().any(|dir| dir.join(&id).is_file())
    }
}

fn read_snapshot() -> Snapshot {
    Snapshot {
        handlers: read_handlers(),
        mimeapps: mimeapps_path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default(),
    }
}

/// The role's types `app` takes: those its desktop file lists, or all of
/// them when it lists none (or is not known), so choosing a viewer that
/// reads only some image formats leaves the others with their own apps.
pub fn types_for<'a>(role: &'a Role, handler: Option<&Handler>) -> Vec<&'a str> {
    match handler {
        Some(handler) if !handler.mime_types.is_empty() => role
            .mime_types
            .iter()
            .copied()
            .filter(|mime| handler.mime_types.iter().any(|m| m == mime))
            .collect(),
        _ => role.mime_types.to_vec(),
    }
}

pub fn write_default(app: &str, mime_types: &[&str]) -> std::io::Result<()> {
    let path = mimeapps_path().ok_or_else(|| std::io::Error::other("No config folder"))?;
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let updated = set_defaults(&text, mime_types, app);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let staging = path.with_extension("list.crystal-new");
    std::fs::write(&staging, updated)?;
    std::fs::rename(staging, path)
}

/// Installs a Flathub app for this user and makes it the role's default.
fn install(role: usize) -> Result<String, String> {
    let role = &ROLES[role];
    let (id, name) = role.recommended;
    let flatpak = |args: &[&str]| admin::run("flatpak", args);
    match flatpak(&[
        "remote-add",
        "--user",
        "--if-not-exists",
        "flathub",
        FLATHUB,
    ]) {
        Ok((0, _, _)) => {}
        Ok((_, _, error)) => return Err(error),
        Err(_) => return Err("Install Flatpak to get recommended apps".into()),
    }
    match flatpak(&["install", "--user", "--noninteractive", "-y", "flathub", id]) {
        Ok((0, _, _)) => {}
        Ok((_, _, error)) => {
            return Err(if error.is_empty() {
                format!("Could not install {name}")
            } else {
                error
            });
        }
        Err(error) => return Err(error.to_string()),
    }
    if !role.mime_types.is_empty() {
        write_default(&format!("{id}.desktop"), role.mime_types).map_err(|e| e.to_string())?;
    }
    Ok(format!("Installed {name}."))
}

/// The Default Apps page's live state.
pub struct Defaults {
    pub snapshot: Option<Snapshot>,
    loader: Option<Task<Snapshot>>,
    job: Option<Task<Result<String, String>>>,
    /// The role being installed.
    pub installing: Option<usize>,
    pub status: Option<String>,
}

impl Defaults {
    pub fn open() -> Self {
        let mut this = Self {
            snapshot: None,
            loader: None,
            job: None,
            installing: None,
            status: None,
        };
        this.reload();
        this
    }

    fn reload(&mut self) {
        self.loader = Task::spawn("refract-defaults", read_snapshot).ok();
    }

    pub fn set(&mut self, role: usize, app: &str) {
        let Some(role) = ROLES.get(role) else {
            return;
        };
        let handler = self
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.handlers.iter().find(|handler| handler.id == app));
        match write_default(app, &types_for(role, handler)) {
            Ok(()) => self.reload(),
            Err(error) => self.status = Some(error.to_string()),
        }
    }

    pub fn install(&mut self, role: usize) {
        if self.job.is_some() || role >= ROLES.len() {
            return;
        }
        self.installing = Some(role);
        self.status = Some(format!("Installing {}…", ROLES[role].recommended.1));
        self.job = Task::spawn("refract-install", move || install(role)).ok();
    }

    pub fn fds(&self) -> (Option<BorrowedFd<'_>>, Option<BorrowedFd<'_>>) {
        (
            self.loader.as_ref().map(Task::as_fd),
            self.job.as_ref().map(Task::as_fd),
        )
    }

    pub fn ready(&mut self) -> bool {
        let mut changed = false;
        if let Some(snapshot) = self.loader.as_ref().and_then(Task::take) {
            self.snapshot = Some(snapshot);
            self.loader = None;
            changed = true;
        }
        if let Some(result) = self.job.as_ref().and_then(Task::take) {
            self.job = None;
            self.installing = None;
            changed = true;
            self.status = Some(match result {
                Ok(message) => message,
                Err(message) => message,
            });
            self.reload();
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_viewer_takes_only_the_types_it_reads() {
        let viewer = parse_handler(
            "crystal.opal.desktop",
            "[Desktop Entry]\nName=Opal\nMimeType=image/png;image/jpeg;image/webp;\n",
        )
        .unwrap();
        assert_eq!(
            types_for(&ROLES[0], Some(&viewer)),
            ["image/png", "image/jpeg", "image/webp"]
        );
        assert_eq!(types_for(&ROLES[0], None).len(), ROLES[0].mime_types.len());
    }

    #[test]
    fn reads_handlers_from_desktop_files() {
        let handler = parse_handler(
            "org.gnome.Loupe.desktop",
            "[Desktop Entry]\nName=Image Viewer\nName[de]=Bildbetrachter\n\
             MimeType=image/png;image/jpeg;\n[Desktop Action new]\nName=New\n",
        )
        .unwrap();
        assert_eq!(handler.name, "Image Viewer");
        assert_eq!(handler.mime_types, ["image/png", "image/jpeg"]);
        assert!(parse_handler("x.desktop", "[Desktop Entry]\nName=X\nNoDisplay=true\n").is_none());
    }

    #[test]
    fn edits_mimeapps_lists_in_place() {
        let text = "[Added Associations]\nimage/png=gimp.desktop;\n\n\
            [Default Applications]\ntext/html=firefox.desktop;\nimage/png=old.desktop;\n";
        let updated = set_defaults(
            text,
            &["image/png", "image/jpeg"],
            "org.gnome.Loupe.desktop",
        );
        assert_eq!(
            default_for(&updated, "image/png").as_deref(),
            Some("org.gnome.Loupe.desktop")
        );
        assert_eq!(
            default_for(&updated, "image/jpeg").as_deref(),
            Some("org.gnome.Loupe.desktop")
        );
        assert_eq!(
            default_for(&updated, "text/html").as_deref(),
            Some("firefox.desktop")
        );
        // The association outside the defaults section is untouched.
        assert!(updated.contains("[Added Associations]\nimage/png=gimp.desktop;"));
        assert_eq!(
            updated
                .matches("image/png=org.gnome.Loupe.desktop;")
                .count(),
            1
        );
        let fresh = set_defaults("", &["application/pdf"], "org.gnome.Papers.desktop");
        assert_eq!(
            fresh,
            "[Default Applications]\napplication/pdf=org.gnome.Papers.desktop;\n"
        );
        let later = set_defaults(
            "[Default Applications]\na=b;\n\n[Other]\nx=y\n",
            &["c"],
            "d.desktop",
        );
        assert_eq!(
            later,
            "[Default Applications]\na=b;\n\nc=d.desktop;\n[Other]\nx=y\n"
        );
    }
}
