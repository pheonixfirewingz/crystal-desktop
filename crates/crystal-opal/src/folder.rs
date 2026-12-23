//! The pictures beside the one on screen, for previous and next.

use crate::decode::is_picture_path;
pub use crystal_ui::format::basename as display_name;
use crystal_ui::format::natural_cmp;
use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// Pictures listed per folder at most.
pub const MAX_ENTRIES: usize = 10_000;

/// The pictures in `dir` in natural name order, skipping hidden files
/// and subdirectories.
pub fn pictures_in_dir(dir: &Path) -> Vec<PathBuf> {
    let mut entries = Vec::new();
    let target = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    if let Ok(read) = std::fs::read_dir(target) {
        for entry in read.flatten().take(MAX_ENTRIES * 4) {
            let candidate = entry.path();
            let hidden = candidate
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with('.'));
            if hidden || !is_picture_path(&candidate) {
                continue;
            }
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                continue;
            }
            entries.push(candidate);
            if entries.len() >= MAX_ENTRIES {
                break;
            }
        }
    }
    entries.sort_by(|a, b| natural_cmp(&file_name_lossy(a), &file_name_lossy(b)));
    entries
}

/// The pictures in `path`'s folder in name order, and `path`'s place
/// among them (it is included even when its extension is unusual).
pub fn siblings(path: &Path) -> (Vec<PathBuf>, usize) {
    let mut entries = path.parent().map(pictures_in_dir).unwrap_or_default();
    let file_name = path.file_name();
    if !entries.iter().any(|entry| entry.file_name() == file_name) {
        entries.push(path.to_path_buf());
        entries.sort_by(|a, b| natural_cmp(&file_name_lossy(a), &file_name_lossy(b)));
    }
    let index = entries
        .iter()
        .position(|entry| entry.file_name() == file_name)
        .unwrap_or(0);
    (entries, index)
}

fn file_name_lossy(path: &Path) -> Cow<'_, str> {
    path.file_name().map_or_else(
        || Cow::Owned(path.display().to_string()),
        |name| name.to_string_lossy(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_pictures_beside_a_file() {
        let dir = std::env::temp_dir().join(format!("crystal-opal-folder-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub.png")).unwrap();
        for name in ["2.jpg", "10.webp", "1.png", "notes.txt", ".hidden.png"] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let (entries, index) = siblings(&dir.join("2.jpg"));
        let names: Vec<String> = entries.iter().map(|p| display_name(p)).collect();
        assert_eq!(names, ["1.png", "2.jpg", "10.webp"]);
        assert_eq!(index, 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
