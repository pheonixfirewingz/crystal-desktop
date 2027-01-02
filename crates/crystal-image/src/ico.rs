//! Crystal's own reader for Windows icons and cursors: the largest of the
//! pictures in the file, each a PNG or a bitmap with a mask.

use crate::ArgbImage;
use std::io;

/// Pictures looked at: no real icon has more.
const MAX_ENTRIES: usize = 256;

/// Whether a file starting with `head` is an icon or a cursor.
pub(crate) fn is_icon(head: &[u8]) -> bool {
    matches!(head, [0, 0, 1 | 2, 0, low, high, ..] if (*low, *high) != (0, 0))
}

/// The pictures in the file with their sizes, best first.
fn pictures(data: &[u8]) -> Vec<((u32, u32), u16, &[u8])> {
    if !is_icon(data) {
        return Vec::new();
    }
    let count = usize::from(u16::from_le_bytes([data[4], data[5]]));
    let entries = data[6..].as_chunks::<16>().0;
    let mut pictures: Vec<_> = entries
        .iter()
        .take(count.min(MAX_ENTRIES))
        .filter_map(|entry| {
            let number = |at: usize| u32::from_le_bytes([0, 1, 2, 3].map(|i| entry[at + i]));
            if number(8) == 0 {
                return None;
            }
            let start = number(12) as usize;
            // Some writers get the length wrong; the pictures say
            // themselves where they end.
            let picture = data.get(start..)?;
            let (size, depth) = if picture.starts_with(b"\x89PNG") {
                (crate::picture_size(picture)?, 32)
            } else {
                let depth = picture.get(14..16)?;
                (
                    crate::bmp::icon_size(picture)?,
                    u16::from_le_bytes([depth[0], depth[1]]),
                )
            };
            Some((size, depth, picture))
        })
        .collect();
    pictures.sort_by_key(|&((width, height), depth, _)| {
        std::cmp::Reverse((u64::from(width) * u64::from(height), depth))
    });
    pictures
}

/// The size of the picture [`decode`] gives.
pub(crate) fn size(data: &[u8]) -> Option<(u32, u32)> {
    pictures(data).first().map(|&(size, _, _)| size)
}

/// Decodes the largest picture, or the next one if it is damaged.
pub(crate) fn decode(data: &[u8], max_pixels: usize) -> io::Result<ArgbImage> {
    first_intact(&pictures(data), max_pixels)
}

/// Decodes the picture of the icon file in `data` that is best shown at
/// `side` pixels: the smallest at least that large, else the largest.
pub fn decode_icon(data: &[u8], side: u32, max_pixels: usize) -> io::Result<ArgbImage> {
    let mut pictures = pictures(data);
    // The larger ones, smallest first, then the others, largest first; the
    // sort keeps deeper colours before others of their size.
    pictures.sort_by_key(|&((width, height), _, _)| {
        let longest = width.max(height);
        if longest >= side {
            (0, longest)
        } else {
            (1, u32::MAX - longest)
        }
    });
    first_intact(&pictures, max_pixels)
}

/// Decodes one picture as icon files and Windows programs hold it: a PNG,
/// or a bitmap with a mask.
pub fn decode_icon_resource(picture: &[u8], max_pixels: usize) -> io::Result<ArgbImage> {
    if picture.starts_with(b"\x89PNG") {
        crate::png::decode_still(picture, max_pixels)
    } else {
        crate::bmp::decode_icon(picture, max_pixels)
    }
}

fn first_intact(pictures: &[((u32, u32), u16, &[u8])], max_pixels: usize) -> io::Result<ArgbImage> {
    let mut first_error = None;
    for (_, _, picture) in pictures {
        match decode_icon_resource(picture, max_pixels) {
            Ok(image) => return Ok(image),
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    Err(first_error.unwrap_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "the icon holds no pictures")
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_best_picture_for_a_size_is_chosen() {
        let sides = [16u32, 64, 32];
        let mut file = vec![0, 0, 1, 0, sides.len() as u8, 0];
        let mut pictures = Vec::new();
        for side in sides {
            let count = (side * side) as usize;
            let png = crate::encode_png(side, side, &vec![0xff00_0000; count]).unwrap();
            file.extend_from_slice(&[side as u8, side as u8, 0, 0, 1, 0, 32, 0]);
            file.extend_from_slice(&(png.len() as u32).to_le_bytes());
            let start = 6 + 16 * sides.len() + pictures.len();
            file.extend_from_slice(&(start as u32).to_le_bytes());
            pictures.extend_from_slice(&png);
        }
        file.extend_from_slice(&pictures);
        assert_eq!(size(&file), Some((64, 64)));
        assert_eq!(decode(&file, 1 << 20).unwrap().width, 64);
        for (wanted, given) in [(10, 16), (20, 32), (32, 32), (33, 64), (200, 64)] {
            assert_eq!(decode_icon(&file, wanted, 1 << 20).unwrap().width, given);
        }
    }
}
