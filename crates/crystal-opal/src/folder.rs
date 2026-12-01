//! The pictures beside the one on screen, for previous and next.

use crate::decode::is_picture_path;
use std::cmp::Ordering;
use std::path::{Path, PathBuf};

/// Pictures listed per folder at most.
pub const MAX_ENTRIES: usize = 10_000;

/// The pictures in `path`'s folder in name order, and `path`'s place
/// among them (it is included even when its extension is unusual).
pub fn siblings(path: &Path) -> (Vec<PathBuf>, usize) {
    let mut entries = Vec::new();
    if let Some(dir) = path.parent()
        && let Ok(read) = std::fs::read_dir(if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        })
    {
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
    let file_name = path.file_name();
    if !entries.iter().any(|entry| entry.file_name() == file_name) {
        entries.push(path.to_path_buf());
    }
    entries.sort_by(|a, b| natural_order(&display_name(a), &display_name(b)));
    let index = entries
        .iter()
        .position(|entry| entry.file_name() == file_name)
        .unwrap_or(0);
    (entries, index)
}

pub fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Case-insensitive order with digit runs compared as numbers, so
/// `IMG_9` comes before `IMG_10`.
pub fn natural_order(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let take = |chars: &mut std::iter::Peekable<std::str::Chars<'_>>| {
                    let mut digits = String::new();
                    while let Some(&c) = chars.peek().filter(|c| c.is_ascii_digit()) {
                        digits.push(c);
                        chars.next();
                    }
                    digits
                };
                let (left, right) = (take(&mut a), take(&mut b));
                let (left_trim, right_trim) =
                    (left.trim_start_matches('0'), right.trim_start_matches('0'));
                let order = left_trim
                    .len()
                    .cmp(&right_trim.len())
                    .then_with(|| left_trim.cmp(right_trim))
                    .then_with(|| left.len().cmp(&right.len()));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(x), Some(y)) => {
                let order = x.to_lowercase().cmp(y.to_lowercase());
                if order != Ordering::Equal {
                    return order;
                }
                a.next();
                b.next();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_order_compares_numbers_and_ignores_case() {
        let mut names = vec!["img10.png", "IMG9.png", "img1.png", "b.png", "A.png"];
        names.sort_by(|a, b| natural_order(a, b));
        assert_eq!(
            names,
            ["A.png", "b.png", "img1.png", "IMG9.png", "img10.png"]
        );
    }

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
