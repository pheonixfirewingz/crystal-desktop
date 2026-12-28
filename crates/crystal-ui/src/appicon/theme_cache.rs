//! Reads GTK's `icon-theme.cache` (written by `gtk-update-icon-cache`), so
//! finding an icon costs a few small reads instead of a `stat` for every
//! size and category. The file is read with positioned reads, never mapped
//! or loaded whole, and every count and walk in it is bounded.
//!
//! Layout (all big-endian): a header `major u16, minor u16, hash u32,
//! directories u32`; the hash is `buckets u32` then one icon offset a
//! bucket; an icon is `chain u32, name u32, images u32`; an image list is
//! `count u32` then `(directory u16, flags u16, data u32)` each; the
//! directory list is `count u32` then one string offset each.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

pub(super) const HAS_SUFFIX_SVG: u16 = 2;
pub(super) const HAS_SUFFIX_PNG: u16 = 4;

/// Walks and counts in the file are capped, so a corrupt or hostile cache
/// costs at most a few hundred reads.
const MAX_CHAIN: usize = 256;
const MAX_IMAGES: u32 = 256;
const MAX_DIRECTORIES: u32 = 4096;
const MAX_STRING: usize = 256;

/// The directories under `theme` (relative, such as `48x48/apps`) that hold
/// an icon named `name`, each with its suffix flags. `None` when the theme
/// has no usable cache: missing, older than the theme directory (GTK's own
/// rule), or malformed. `Some` with no entries means the cache says the
/// icon is not there.
pub(super) fn lookup(theme: &Path, name: &str) -> Option<Vec<(String, u16)>> {
    let mut file = File::open(theme.join("icon-theme.cache")).ok()?;
    let cache_time = file.metadata().ok()?.modified().ok()?;
    let dir_time = std::fs::metadata(theme).ok()?.modified().ok()?;
    if cache_time < dir_time {
        return None;
    }
    let mut cache = Cache { file: &mut file };
    cache.lookup(name)
}

struct Cache<'a> {
    file: &'a mut File,
}

impl Cache<'_> {
    fn bytes<const N: usize>(&mut self, offset: u32) -> Option<[u8; N]> {
        let mut buf = [0u8; N];
        self.file.seek(SeekFrom::Start(u64::from(offset))).ok()?;
        self.file.read_exact(&mut buf).ok()?;
        Some(buf)
    }

    fn u16(&mut self, offset: u32) -> Option<u16> {
        self.bytes::<2>(offset).map(u16::from_be_bytes)
    }

    fn u32(&mut self, offset: u32) -> Option<u32> {
        self.bytes::<4>(offset).map(u32::from_be_bytes)
    }

    /// A NUL-terminated string of at most [`MAX_STRING`] bytes.
    fn string(&mut self, offset: u32) -> Option<String> {
        let mut buf = [0u8; MAX_STRING];
        self.file.seek(SeekFrom::Start(u64::from(offset))).ok()?;
        let mut len = 0;
        while len < buf.len() {
            let n = self.file.read(&mut buf[len..]).ok()?;
            if n == 0 {
                break;
            }
            if let Some(end) = buf[len..len + n].iter().position(|&b| b == 0) {
                return String::from_utf8(buf[..len + end].to_vec()).ok();
            }
            len += n;
        }
        None
    }

    fn lookup(&mut self, name: &str) -> Option<Vec<(String, u16)>> {
        if self.u16(0)? != 1 {
            return None;
        }
        let hash_offset = self.u32(4)?;
        let directories = self.u32(8)?;
        let buckets = self.u32(hash_offset)?;
        if buckets == 0 {
            return Some(Vec::new());
        }
        let bucket = icon_name_hash(name) % buckets;
        let mut icon = self.u32(
            hash_offset
                .checked_add(4)?
                .checked_add(bucket.checked_mul(4)?)?,
        )?;
        let mut steps = 0;
        while icon != u32::MAX {
            steps += 1;
            if steps > MAX_CHAIN {
                return None;
            }
            let [chain, name_at, images] = {
                let raw = self.bytes::<12>(icon)?;
                let word =
                    |i: usize| u32::from_be_bytes([raw[i], raw[i + 1], raw[i + 2], raw[i + 3]]);
                [word(0), word(4), word(8)]
            };
            if self.string(name_at)?.as_str() == name {
                return self.images(images, directories);
            }
            icon = chain;
        }
        Some(Vec::new())
    }

    fn images(&mut self, list: u32, directories: u32) -> Option<Vec<(String, u16)>> {
        let count = self.u32(list)?.min(MAX_IMAGES);
        let dir_count = self.u32(directories)?;
        if dir_count > MAX_DIRECTORIES {
            return None;
        }
        let mut out = Vec::with_capacity(count as usize);
        for i in 0..count {
            let raw = self.bytes::<4>(list.checked_add(4 + i * 8)?)?;
            let dir = u32::from(u16::from_be_bytes([raw[0], raw[1]]));
            let flags = u16::from_be_bytes([raw[2], raw[3]]);
            if dir >= dir_count {
                continue;
            }
            let at = self.u32(directories.checked_add(4 + dir * 4)?)?;
            out.push((self.string(at)?, flags));
        }
        Some(out)
    }
}

/// GTK's `icon_name_hash`: bytes are signed chars.
fn icon_name_hash(name: &str) -> u32 {
    let mut bytes = name.bytes().map(|b| b as i8 as i32 as u32);
    let Some(first) = bytes.next() else {
        return 0;
    };
    bytes.fold(first, |h, c| (h << 5).wrapping_sub(h).wrapping_add(c))
}

/// Writes a cache in the same format, for tests.
#[cfg(test)]
pub(super) fn build(entries: &[(&str, &[(&str, u16)])]) -> Vec<u8> {
    let mut dirs: Vec<&str> = Vec::new();
    for (_, images) in entries {
        for (dir, _) in *images {
            if !dirs.contains(dir) {
                dirs.push(dir);
            }
        }
    }
    let buckets = 7u32;
    let mut out = vec![0u8; 12];
    let hash_at = out.len() as u32;
    out.extend(buckets.to_be_bytes());
    let table = out.len();
    out.extend(std::iter::repeat_n(0xFF, buckets as usize * 4));
    let put_string = |out: &mut Vec<u8>, s: &str| {
        let at = out.len() as u32;
        out.extend(s.as_bytes());
        out.push(0);
        at
    };
    let dir_list = out.len() as u32;
    out.extend((dirs.len() as u32).to_be_bytes());
    let dir_slots = out.len();
    out.extend(std::iter::repeat_n(0, dirs.len() * 4));
    for (i, dir) in dirs.iter().enumerate() {
        let at = put_string(&mut out, dir);
        out[dir_slots + i * 4..dir_slots + i * 4 + 4].copy_from_slice(&at.to_be_bytes());
    }
    for (name, images) in entries {
        let name_at = put_string(&mut out, name);
        let list_at = out.len() as u32;
        out.extend((images.len() as u32).to_be_bytes());
        for (dir, flags) in *images {
            let index = dirs.iter().position(|d| d == dir).unwrap() as u16;
            out.extend(index.to_be_bytes());
            out.extend(flags.to_be_bytes());
            out.extend(0u32.to_be_bytes());
        }
        let bucket = (icon_name_hash(name) % buckets) as usize;
        let slot = table + bucket * 4;
        let chain = u32::from_be_bytes(out[slot..slot + 4].try_into().unwrap());
        let icon_at = out.len() as u32;
        out.extend(chain.to_be_bytes());
        out.extend(name_at.to_be_bytes());
        out.extend(list_at.to_be_bytes());
        out[slot..slot + 4].copy_from_slice(&icon_at.to_be_bytes());
    }
    out[0..2].copy_from_slice(&1u16.to_be_bytes());
    out[4..8].copy_from_slice(&hash_at.to_be_bytes());
    out[8..12].copy_from_slice(&dir_list.to_be_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_matches_gtk() {
        // h = 'a'; h = h*31 + 'b'.
        assert_eq!(icon_name_hash("ab"), 97 * 31 + 98);
        assert_eq!(icon_name_hash(""), 0);
        // Bytes above 0x7F are negative signed chars.
        assert_eq!(
            icon_name_hash("é"),
            (0xC3u8 as i8 as i32 as u32)
                .wrapping_mul(31)
                .wrapping_add(0xA9u8 as i8 as i32 as u32)
        );
    }

    #[test]
    fn reads_the_installed_hicolor_cache() {
        let theme = Path::new("/usr/share/icons/hicolor");
        let Ok(entries) = std::fs::read_dir(theme.join("48x48/apps")) else {
            return;
        };
        let Some(name) = entries.flatten().find_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.strip_suffix(".png").map(str::to_owned)
        }) else {
            return;
        };
        let Some(hits) = lookup(theme, &name) else {
            return; // No cache, or a stale one.
        };
        assert!(
            hits.iter()
                .any(|(dir, flags)| dir == "48x48/apps" && flags & HAS_SUFFIX_PNG != 0),
            "{name}: {hits:?}"
        );
    }
}
