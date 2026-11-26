//! Wayland drag-and-drop helpers (`text/uri-list` encoding/decoding,
//! `wl_data_device_manager` v3 DnD actions, and shell path quoting).

use crystal_sys::fs;
use std::path::{Path, PathBuf};

/// Standard MIME type for dragging files and folders between Wayland apps.
pub const MIME_URI_LIST: &str = "text/uri-list";
/// Fallback plain-text MIME type offered alongside `text/uri-list`.
pub const MIME_TEXT_PLAIN: &str = "text/plain;charset=utf-8";

/// `wl_data_device_manager.dnd_action` bitmask constants.
pub mod action {
    pub const NONE: u32 = 0;
    pub const COPY: u32 = 1;
    pub const MOVE: u32 = 2;
    pub const ASK: u32 = 4;
}

/// Encodes absolute paths as an RFC 2483 `text/uri-list` payload (`file://...`).
pub fn encode_uri_list(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for path in paths {
        if !path.is_absolute() {
            continue;
        }
        out.push_str("file://");
        percent_encode_path(path, &mut out);
        out.push_str("\r\n");
    }
    out
}

/// Encodes paths as newline-separated UTF-8 text for plain-text drop targets.
pub fn encode_plain_paths(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for (i, path) in paths.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&path.to_string_lossy());
    }
    out
}

/// Parses an RFC 2483 `text/uri-list` payload into absolute local [`PathBuf`]s.
///
/// Ignores comment lines (`#...`), blank lines, non-`file://` URIs, relative
/// paths, and paths containing NUL bytes.
pub fn decode_uri_list(data: &[u8]) -> Vec<PathBuf> {
    let Ok(text) = std::str::from_utf8(data) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(rest) = line.strip_prefix("file://") else {
            continue;
        };
        let encoded_path = if let Some(after_localhost) = rest.strip_prefix("localhost/") {
            format!("/{after_localhost}")
        } else if rest.starts_with('/') {
            rest.to_owned()
        } else {
            continue;
        };
        let Some(bytes) = percent_decode(&encoded_path) else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let path = fs::path_from_bytes(bytes);
        if path.is_absolute() {
            paths.push(path);
        }
    }
    paths
}

/// Formats file or folder paths for pasting into a POSIX shell (Onyx).
pub fn shell_quote_paths(paths: &[PathBuf]) -> String {
    let mut out = String::new();
    for (i, path) in paths.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        let text = path.to_string_lossy();
        if !text.is_empty()
            && text.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(b, b'/' | b'.' | b'-' | b'_' | b'+' | b':' | b'@')
            })
        {
            out.push_str(&text);
        } else {
            out.push('\'');
            for ch in text.chars() {
                if ch == '\'' {
                    out.push_str("'\\''");
                } else {
                    out.push(ch);
                }
            }
            out.push('\'');
        }
    }
    out
}

fn percent_encode_path(path: &Path, out: &mut String) {
    for &byte in path.as_os_str().as_encoded_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
}

fn percent_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len());
    let mut bytes = input.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let hi = (bytes.next()? as char).to_digit(16)?;
            let lo = (bytes.next()? as char).to_digit(16)?;
            out.push(((hi << 4) | lo) as u8);
        } else {
            out.push(byte);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_list_round_trips_spaces_unicode_and_ignores_comments() {
        let input = vec![
            PathBuf::from("/home/user/My Notes (1).txt"),
            PathBuf::from("/tmp/caf\u{00e9}/folder"),
        ];
        let encoded = encode_uri_list(&input);
        assert_eq!(
            encoded,
            "file:///home/user/My%20Notes%20%281%29.txt\r\nfile:///tmp/caf%C3%A9/folder\r\n"
        );
        let with_noise = format!(
            "# comment\r\n\r\n{encoded}file://localhost/var/log/test.log\nhttp://example.com/skip\nfile:///bad%00path\n"
        );
        assert_eq!(
            decode_uri_list(with_noise.as_bytes()),
            vec![
                PathBuf::from("/home/user/My Notes (1).txt"),
                PathBuf::from("/tmp/caf\u{00e9}/folder"),
                PathBuf::from("/var/log/test.log"),
            ]
        );
    }

    #[test]
    fn shell_quote_handles_plain_spaces_and_single_quotes() {
        assert_eq!(
            shell_quote_paths(&[
                PathBuf::from("/home/user/readme.md"),
                PathBuf::from("/home/user/my file.txt"),
                PathBuf::from("/tmp/it's here"),
            ]),
            "/home/user/readme.md '/home/user/my file.txt' '/tmp/it'\\''s here'"
        );
    }
}
