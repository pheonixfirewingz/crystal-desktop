//! XDG user directories (`~/.config/user-dirs.dirs`): Desktop, Documents,
//! Downloads, and the rest, each with the glyph Crystal draws on its folder.
//! Only directories that exist are returned. An entry that points at the
//! home directory itself means "unset" (what `xdg-user-dirs-update` writes
//! for a disabled directory) and is skipped.

use crate::icon::IconName;
use std::path::{Path, PathBuf};

/// One XDG user directory, in the order Places lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UserDir {
    Desktop,
    Documents,
    Downloads,
    Music,
    Pictures,
    Videos,
    Projects,
    Templates,
    Public,
}

impl UserDir {
    pub const ALL: [Self; 9] = [
        Self::Desktop,
        Self::Documents,
        Self::Downloads,
        Self::Music,
        Self::Pictures,
        Self::Videos,
        Self::Projects,
        Self::Templates,
        Self::Public,
    ];

    /// The `XDG_<KEY>_DIR` name in `user-dirs.dirs`.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Desktop => "XDG_DESKTOP_DIR",
            Self::Documents => "XDG_DOCUMENTS_DIR",
            Self::Downloads => "XDG_DOWNLOAD_DIR",
            Self::Music => "XDG_MUSIC_DIR",
            Self::Pictures => "XDG_PICTURES_DIR",
            Self::Videos => "XDG_VIDEOS_DIR",
            // Not in the XDG list, but xdg-user-dirs writes it.
            Self::Projects => "XDG_PROJECTS_DIR",
            Self::Templates => "XDG_TEMPLATES_DIR",
            Self::Public => "XDG_PUBLICSHARE_DIR",
        }
    }

    /// The directory under home when there is no `user-dirs.dirs`.
    pub const fn default_name(self) -> Option<&'static str> {
        match self {
            Self::Desktop => Some("Desktop"),
            Self::Documents => Some("Documents"),
            Self::Downloads => Some("Downloads"),
            Self::Music => Some("Music"),
            Self::Pictures => Some("Pictures"),
            Self::Videos => Some("Videos"),
            Self::Projects => None,
            Self::Templates => Some("Templates"),
            Self::Public => Some("Public"),
        }
    }

    /// The glyph drawn on (or in place of) the folder.
    pub const fn glyph(self) -> IconName {
        match self {
            Self::Desktop => IconName::Display,
            Self::Documents => IconName::FileLines,
            Self::Downloads => IconName::Download,
            Self::Music => IconName::Music,
            Self::Pictures => IconName::Image,
            Self::Videos => IconName::Film,
            Self::Projects => IconName::Code,
            Self::Templates => IconName::LayerGroup,
            Self::Public => IconName::ShareNodes,
        }
    }
}

/// The user directories set in `contents` (a `user-dirs.dirs` file), in
/// [`UserDir::ALL`] order. Paths are `"$HOME/…"` or absolute; entries for
/// home itself and malformed lines are skipped. Existence is not checked.
pub fn parse(contents: &str, home: &Path) -> Vec<(UserDir, PathBuf)> {
    let mut found = Vec::new();
    for line in contents.lines() {
        let Some((key, value)) = line.trim().split_once('=') else {
            continue;
        };
        let Some(dir) = UserDir::ALL.into_iter().find(|d| d.key() == key.trim()) else {
            continue;
        };
        let Some(value) = value
            .trim()
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
        else {
            continue;
        };
        // The format escapes `"`, `\`, `$` and backquote with a backslash.
        let mut unescaped = String::with_capacity(value.len());
        let mut chars = value.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                unescaped.extend(chars.next());
            } else {
                unescaped.push(c);
            }
        }
        // `$HOME` is never escaped, so it survives unescaping unchanged.
        let path = if let Some(rest) = unescaped.strip_prefix("$HOME") {
            home.join(rest.trim_start_matches('/'))
        } else if unescaped.starts_with('/') {
            PathBuf::from(unescaped)
        } else {
            continue;
        };
        if path.components().eq(home.components()) {
            continue;
        }
        found.retain(|(d, _)| *d != dir);
        found.push((dir, path));
    }
    found.sort_by_key(|(dir, _)| UserDir::ALL.iter().position(|d| d == dir));
    found
}

/// The user directories that exist, canonicalized, read from
/// `$XDG_CONFIG_HOME/user-dirs.dirs` or the defaults under `home`.
pub fn load(home: &Path) -> Vec<(UserDir, PathBuf)> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    let dirs = match std::fs::read_to_string(config.join("user-dirs.dirs")) {
        Ok(contents) => parse(&contents, home),
        Err(_) => UserDir::ALL
            .into_iter()
            .filter_map(|dir| Some((dir, home.join(dir.default_name()?))))
            .collect(),
    };
    let home = std::fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf());
    dirs.into_iter()
        .filter_map(|(dir, path)| {
            let path = std::fs::canonicalize(path).ok()?;
            (path != home && std::fs::metadata(&path).ok()?.is_dir()).then_some((dir, path))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_set_directories_and_skips_home_and_junk() {
        let home = Path::new("/home/me");
        let contents = r#"# written by xdg-user-dirs-update
XDG_DESKTOP_DIR="$HOME/Desktop"
XDG_DOWNLOAD_DIR="$HOME/Downloads"
XDG_TEMPLATES_DIR="$HOME/"
XDG_MUSIC_DIR="$HOME"
XDG_PICTURES_DIR="/data/My \"Pics\""
XDG_DOCUMENTS_DIR=$HOME/NoQuotes
XDG_VIDEOS_DIR="relative/videos"
XDG_UNKNOWN_DIR="$HOME/Other"
"#;
        assert_eq!(
            parse(contents, home),
            [
                (UserDir::Desktop, PathBuf::from("/home/me/Desktop")),
                (UserDir::Downloads, PathBuf::from("/home/me/Downloads")),
                (UserDir::Pictures, PathBuf::from("/data/My \"Pics\"")),
            ]
        );
    }

    #[test]
    fn every_directory_has_its_own_glyph() {
        let mut glyphs: Vec<_> = UserDir::ALL.iter().map(|d| d.glyph()).collect();
        glyphs.sort_by_key(|g| g.as_str());
        glyphs.dedup();
        assert_eq!(glyphs.len(), UserDir::ALL.len());
    }
}
