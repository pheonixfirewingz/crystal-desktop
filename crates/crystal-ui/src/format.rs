//! Text every app shows the same way: byte sizes, file names, and the order
//! of names in a folder.

use std::cmp::Ordering;
use std::path::Path;

/// A byte count in IEC units (powers of 1024): `512 B`, `1.5 KiB`,
/// `48.2 GiB`, `340 MiB`. One decimal below 100 (dropped when it is `.0`),
/// whole numbers from 100.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    let unit = UNITS[unit];
    if value >= 100.0 {
        format!("{value:.0} {unit}")
    } else {
        let text = format!("{value:.1}");
        let trimmed = text.strip_suffix(".0").unwrap_or(&text);
        format!("{trimmed} {unit}")
    }
}

/// The last component of `path` (the whole path when it has none, as for
/// `/`), with invalid UTF-8 replaced.
pub fn basename(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn split_digits(s: &str) -> (&str, &str) {
    let end = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
    s.split_at(end)
}

/// Case-insensitive name order with digit runs compared as numbers, so
/// `IMG_9` comes before `IMG_10`.
pub fn natural_cmp(mut a: &str, mut b: &str) -> Ordering {
    loop {
        match (a.chars().next(), b.chars().next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let (left, rest_a) = split_digits(a);
                let (right, rest_b) = split_digits(b);
                a = rest_a;
                b = rest_b;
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
                a = &a[x.len_utf8()..];
                b = &b[y.len_utf8()..];
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bytes_use_binary_units_and_three_figures() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1024), "1 KiB");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(12 * 1024 * 1024), "12 MiB");
        assert_eq!(format_bytes(340 * 1024 * 1024), "340 MiB");
        assert_eq!(format_bytes(1536 * 1024 * 1024), "1.5 GiB");
        assert_eq!(format_bytes(16 * 1024 * 1024 * 1024), "16 GiB");
        assert_eq!(format_bytes(2 << 40), "2 TiB");
        assert_eq!(format_bytes(u64::MAX), "16 EiB");
    }

    #[test]
    fn basename_falls_back_to_the_whole_path() {
        assert_eq!(basename(Path::new("/home/a/notes.md")), "notes.md");
        assert_eq!(basename(Path::new("/")), "/");
    }

    #[test]
    fn natural_order_compares_numbers_and_ignores_case() {
        let mut names = vec!["img10.png", "IMG9.png", "img1.png", "b.png", "A.png"];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            ["A.png", "b.png", "img1.png", "IMG9.png", "img10.png"]
        );
        assert_eq!(natural_cmp("file2", "file10"), Ordering::Less);
        assert_eq!(natural_cmp("a01", "a1"), Ordering::Greater);
    }
}
