//! Recently opened files for Start: the freedesktop `recently-used.xbel`
//! list, read only when Start opens and bounded to the newest few entries.

use crystal_ui::icon::IconName;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

/// Most entries Start lists (a 2-column list of two rows).
pub const MAX_RECENT: usize = 4;
/// Largest list file read.
const MAX_FILE: u64 = 1 << 20;

struct RecentCache {
    path: PathBuf,
    modified: Option<SystemTime>,
    len: u64,
    entries: Vec<RecentFile>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecentFile {
    pub name: String,
    /// The folder it is in, as shown under the name ("Home", "Documents").
    pub folder: String,
    pub path: PathBuf,
    pub directory: bool,
}

impl RecentFile {
    /// The file-type glyph.
    pub fn icon(&self) -> IconName {
        if self.directory {
            return IconName::Folder;
        }
        let extension = self
            .path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match extension.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" => IconName::Image,
            "txt" | "md" | "rs" | "toml" | "json" | "log" | "conf" => IconName::FileLines,
            "zip" | "tar" | "gz" | "xz" | "zst" => IconName::FileZipper,
            _ => IconName::File,
        }
    }

    /// The folder to open in Lattice: the entry itself, or its parent.
    pub fn folder_path(&self) -> &Path {
        if self.directory {
            &self.path
        } else {
            self.path.parent().unwrap_or(&self.path)
        }
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// The folder name shown under a file ("Home", "Documents").
pub fn folder_label(path: &Path) -> String {
    let home = home();
    match path.parent() {
        Some(parent) if Some(parent) == home.as_deref() => "Home".to_owned(),
        Some(parent) => parent.file_name().map_or_else(
            || "/".to_owned(),
            |name| name.to_string_lossy().into_owned(),
        ),
        None => String::new(),
    }
}

fn entry(path: PathBuf, directory: bool) -> RecentFile {
    let folder = folder_label(&path);
    RecentFile {
        name: path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned()),
        folder,
        path,
        directory,
    }
}

/// The newest recent files that still exist, newest first.
pub fn recent_files() -> Vec<RecentFile> {
    if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
        let home = home().unwrap_or_else(|| PathBuf::from("/home/crystal"));
        return vec![
            entry(home.join("notes.txt"), false),
            entry(home.join("Projects"), true),
            entry(home.join("Documents/plan.md"), false),
            entry(home.join("Pictures/aurora.png"), false),
        ];
    }
    let Some(list) = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| home().map(|home| home.join(".local/share")))
        .map(|data| data.join("recently-used.xbel"))
    else {
        return Vec::new();
    };
    let Ok(meta) = std::fs::metadata(&list) else {
        return Vec::new();
    };
    let modified = meta.modified().ok();
    let len = meta.len();
    static CACHE: OnceLock<Mutex<Option<RecentCache>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some(cached) = guard.as_ref()
        && cached.path == list
        && cached.modified == modified
        && cached.len == len
    {
        return cached.entries.clone();
    }
    let Ok(file) = std::fs::File::open(&list) else {
        return Vec::new();
    };
    // Bytes, then lossy: the size cap may cut a multi-byte character.
    let mut bytes = Vec::new();
    if std::io::Read::read_to_end(&mut std::io::Read::take(file, MAX_FILE), &mut bytes).is_err() {
        return Vec::new();
    }
    let contents = String::from_utf8_lossy(&bytes);
    let entries: Vec<RecentFile> = parse_xbel(&contents)
        .into_iter()
        .filter_map(|path| {
            let metadata = std::fs::metadata(&path).ok()?;
            Some(entry(path, metadata.is_dir()))
        })
        .take(MAX_RECENT)
        .collect();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(RecentCache {
            path: list,
            modified,
            len,
            entries: entries.clone(),
        });
    }
    entries
}

/// Local paths in an XBEL bookmark list, newest `modified` first, deduplicated.
fn parse_xbel(contents: &str) -> Vec<PathBuf> {
    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    for bookmark in contents.split("<bookmark ").skip(1) {
        let header = bookmark.split('>').next().unwrap_or("");
        let attribute = |name: &str| {
            let start = header.find(&format!("{name}=\""))? + name.len() + 2;
            let end = header[start..].find('"')? + start;
            Some(header[start..end].to_owned())
        };
        let Some(path) = attribute("href").and_then(|href| {
            unescape_xml(&href)
                .strip_prefix("file://")
                .map(percent_decode)
        }) else {
            continue;
        };
        let modified = attribute("modified").unwrap_or_default();
        let path = PathBuf::from(path);
        if let Some(existing) = entries.iter_mut().find(|(_, known)| *known == path) {
            existing.0 = existing.0.clone().max(modified);
        } else {
            entries.push((modified, path));
        }
    }
    entries.sort_by(|a, b| b.0.cmp(&a.0));
    entries.into_iter().map(|(_, path)| path).collect()
}

/// An XML attribute value with its predefined entities replaced (`&` and
/// `'` stay literal in file URIs and are escaped in the file).
fn unescape_xml(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(byte) = value
                .get(index + 1..index + 3)
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        {
            out.push(byte);
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xbel_entries_sort_newest_first_and_decode() {
        let xbel = r#"<xbel>
<bookmark href="file:///home/a/old.txt" modified="2026-01-01T00:00:00Z"></bookmark>
<bookmark href="file:///home/a/My%20Notes.md" modified="2026-03-01T00:00:00Z"></bookmark>
<bookmark href="https://example.org/" modified="2026-04-01T00:00:00Z"></bookmark>
<bookmark href="file:///home/a/old.txt" modified="2026-02-01T00:00:00Z"></bookmark>
<bookmark href="file:///home/a/Tom%20&amp;%20Jerry&apos;s.txt" modified="2026-02-15T00:00:00Z"></bookmark>
</xbel>"#;
        assert_eq!(
            parse_xbel(xbel),
            [
                PathBuf::from("/home/a/My Notes.md"),
                PathBuf::from("/home/a/Tom & Jerry's.txt"),
                PathBuf::from("/home/a/old.txt")
            ]
        );
    }

    #[test]
    fn icons_follow_the_file_type() {
        let file = entry(PathBuf::from("/x/aurora.png"), false);
        assert_eq!(file.icon(), IconName::Image);
        assert_eq!(file.folder, "x");
        assert_eq!(file.folder_path(), Path::new("/x"));
        assert_eq!(entry(PathBuf::from("/x/y"), true).icon(), IconName::Folder);
    }
}
