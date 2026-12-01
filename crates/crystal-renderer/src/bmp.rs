//! Crystal's own BMP decoder: Windows and OS/2 bitmaps with 1, 4, 8, 16,
//! 24, or 32 bits per pixel, uncompressed or with bit-field masks, stored
//! bottom-up or top-down. RLE-compressed and embedded JPEG/PNG bitmaps are
//! refused.

use crate::image::ArgbImage;
use std::io;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}

fn u16_at(data: &[u8], offset: usize) -> io::Result<u16> {
    data.get(offset..offset + 2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .ok_or_else(|| invalid("BMP header is short"))
}

fn u32_at(data: &[u8], offset: usize) -> io::Result<u32> {
    data.get(offset..offset + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| invalid("BMP header is short"))
}

/// One channel described by a bit mask: where it starts and how wide it is.
#[derive(Clone, Copy)]
struct Channel {
    shift: u32,
    bits: u32,
}

impl Channel {
    fn from_mask(mask: u32) -> Self {
        if mask == 0 {
            return Self { shift: 0, bits: 0 };
        }
        let shift = mask.trailing_zeros();
        let bits = (mask >> shift).trailing_ones().min(16);
        Self { shift, bits }
    }

    /// The channel of `value` scaled to 0–255; `default` if absent.
    fn read(self, value: u32, default: u32) -> u32 {
        if self.bits == 0 {
            return default;
        }
        let raw = (value >> self.shift) & ((1 << self.bits) - 1);
        let max = (1 << self.bits) - 1;
        (raw * 255 + max / 2) / max
    }
}

/// Decodes a BMP file held in `data`, refusing images of more than
/// `max_pixels` pixels.
pub fn decode_bmp(data: &[u8], max_pixels: usize) -> io::Result<ArgbImage> {
    if data.get(..2) != Some(b"BM") {
        return Err(invalid("not a BMP file"));
    }
    let pixel_offset = u32_at(data, 10)? as usize;
    let header_size = u32_at(data, 14)? as usize;
    let (width, height, bpp, compression) = if header_size == 12 {
        (
            i64::from(u16_at(data, 18)?),
            i64::from(u16_at(data, 20)?),
            u16_at(data, 24)?,
            0,
        )
    } else if header_size >= 40 {
        (
            i64::from(u32_at(data, 18)? as i32),
            i64::from(u32_at(data, 22)? as i32),
            u16_at(data, 28)?,
            u32_at(data, 30)?,
        )
    } else {
        return Err(unsupported("BMP header version is not supported"));
    };
    let top_down = height < 0;
    let (width, height) = (
        width.unsigned_abs() as usize,
        height.unsigned_abs() as usize,
    );
    if width == 0 || height == 0 {
        return Err(invalid("BMP has no pixels"));
    }
    if width.saturating_mul(height) > max_pixels {
        return Err(unsupported("BMP is larger than Crystal's image limit"));
    }

    // Masks: from the V2+ header, or after a 40-byte header for
    // BI_BITFIELDS (3) and BI_ALPHABITFIELDS (6).
    let masks = match (compression, bpp) {
        (0, 16) => Some([0x7c00, 0x03e0, 0x001f, 0]),
        (0, 32) => Some([0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0]),
        (3 | 6, 16 | 32) => {
            let base = 14 + 40;
            let alpha = if compression == 6 || header_size >= 56 {
                u32_at(data, base + 12).unwrap_or(0)
            } else {
                0
            };
            Some([
                u32_at(data, base)?,
                u32_at(data, base + 4)?,
                u32_at(data, base + 8)?,
                alpha,
            ])
        }
        (0, 1 | 4 | 8 | 24) => None,
        (1 | 2, _) => return Err(unsupported("RLE-compressed BMP is not supported")),
        (4 | 5, _) => {
            return Err(unsupported(
                "BMP with embedded JPEG or PNG is not supported",
            ));
        }
        _ => return Err(unsupported("BMP pixel format is not supported")),
    };

    let palette = if bpp <= 8 {
        let entry_size = if header_size == 12 { 3 } else { 4 };
        let colors_used = if header_size >= 40 {
            u32_at(data, 46)? as usize
        } else {
            0
        };
        let count = if colors_used == 0 || colors_used > 1 << bpp {
            1 << bpp
        } else {
            colors_used
        };
        let start = 14 + header_size;
        (0..count)
            .map(|i| {
                let at = start + i * entry_size;
                data.get(at..at + 3).map_or(0xff00_0000, |bgr| {
                    0xff00_0000
                        | u32::from(bgr[2]) << 16
                        | u32::from(bgr[1]) << 8
                        | u32::from(bgr[0])
                })
            })
            .collect::<Vec<u32>>()
    } else {
        Vec::new()
    };

    let stride = (width * usize::from(bpp)).div_ceil(32) * 4;
    let needed = stride
        .checked_mul(height)
        .and_then(|size| size.checked_add(pixel_offset))
        .ok_or_else(|| invalid("BMP size overflows"))?;
    if data.len() < needed {
        return Err(invalid("BMP pixel data is short"));
    }
    let channels = masks.map(|m| m.map(Channel::from_mask));
    let has_alpha = channels.is_some_and(|c| c[3].bits > 0);
    let mut pixels = vec![0u32; width * height];
    let mut any_alpha = false;
    for row in 0..height {
        let source = &data[pixel_offset + row * stride..pixel_offset + (row + 1) * stride];
        let y = if top_down { row } else { height - 1 - row };
        let out = &mut pixels[y * width..(y + 1) * width];
        match bpp {
            1 | 4 | 8 => {
                let per_byte = 8 / usize::from(bpp);
                let mask = ((1u16 << bpp) - 1) as u8;
                for (x, pixel) in out.iter_mut().enumerate() {
                    let byte = source[x / per_byte];
                    let shift = 8 - usize::from(bpp) * (x % per_byte + 1);
                    let index = usize::from((byte >> shift) & mask);
                    *pixel = palette.get(index).copied().unwrap_or(0xff00_0000);
                }
            }
            24 => {
                for (pixel, bgr) in out.iter_mut().zip(source.chunks_exact(3)) {
                    *pixel = 0xff00_0000
                        | u32::from(bgr[2]) << 16
                        | u32::from(bgr[1]) << 8
                        | u32::from(bgr[0]);
                }
            }
            _ => {
                let channels = channels.expect("masks exist for 16 and 32 bpp");
                let bytes = usize::from(bpp) / 8;
                for (pixel, raw) in out.iter_mut().zip(source.chunks_exact(bytes)) {
                    let value = if bytes == 2 {
                        u32::from(u16::from_le_bytes([raw[0], raw[1]]))
                    } else {
                        u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]])
                    };
                    let a = channels[3].read(value, 255);
                    any_alpha |= a != 0;
                    let (r, g, b) = (
                        channels[0].read(value, 0),
                        channels[1].read(value, 0),
                        channels[2].read(value, 0),
                    );
                    let scale = |c: u32| (c * a + 127) / 255;
                    *pixel = a << 24 | scale(r) << 16 | scale(g) << 8 | scale(b);
                }
            }
        }
    }
    // Many writers leave the alpha channel zero: such a bitmap is opaque.
    if has_alpha && !any_alpha {
        let channels = channels.expect("alpha implies masks");
        for (row, chunk) in (0..height).map(|row| {
            let y = if top_down { row } else { height - 1 - row };
            (
                y,
                &data[pixel_offset + row * stride..pixel_offset + (row + 1) * stride],
            )
        }) {
            let bytes = usize::from(bpp) / 8;
            for (pixel, raw) in pixels[row * width..(row + 1) * width]
                .iter_mut()
                .zip(chunk.chunks_exact(bytes))
            {
                let value = if bytes == 2 {
                    u32::from(u16::from_le_bytes([raw[0], raw[1]]))
                } else {
                    u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]])
                };
                *pixel = 0xff00_0000
                    | channels[0].read(value, 0) << 16
                    | channels[1].read(value, 0) << 8
                    | channels[2].read(value, 0);
            }
        }
    }
    Ok(ArgbImage {
        width: width as u32,
        height: height as u32,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bmp(
        width: i32,
        height: i32,
        bpp: u16,
        compression: u32,
        extra: &[u8],
        rows: &[u8],
    ) -> Vec<u8> {
        let offset = 14 + 40 + extra.len();
        let mut data = b"BM".to_vec();
        data.extend_from_slice(&((offset + rows.len()) as u32).to_le_bytes());
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(&(offset as u32).to_le_bytes());
        data.extend_from_slice(&40u32.to_le_bytes());
        data.extend_from_slice(&width.to_le_bytes());
        data.extend_from_slice(&height.to_le_bytes());
        data.extend_from_slice(&1u16.to_le_bytes());
        data.extend_from_slice(&bpp.to_le_bytes());
        data.extend_from_slice(&compression.to_le_bytes());
        data.extend_from_slice(&[0; 20]);
        data.extend_from_slice(extra);
        data.extend_from_slice(rows);
        data
    }

    #[test]
    fn decodes_bottom_up_24_bit() {
        // 2×2: bottom row blue, red; top row green, white. Rows pad to 8.
        let rows = [
            255, 0, 0, 0, 0, 255, 0, 0, //
            0, 255, 0, 255, 255, 255, 0, 0,
        ];
        let image = decode_bmp(&bmp(2, 2, 24, 0, &[], &rows), 16).unwrap();
        assert_eq!(
            image.pixels,
            [0xff00ff00, 0xffffffff, 0xff0000ff, 0xffff0000]
        );
    }

    #[test]
    fn decodes_palette_and_top_down() {
        let palette = [0, 0, 0, 0, 255, 255, 255, 0];
        // 1 bpp, 3 pixels wide: 1 0 1, top-down, one row.
        let rows = [0b1010_0000, 0, 0, 0];
        let image = decode_bmp(&bmp(3, -1, 1, 0, &palette, &rows), 16).unwrap();
        assert_eq!(image.pixels, [0xffffffff, 0xff000000, 0xffffffff]);
    }

    #[test]
    fn zero_alpha_32_bit_is_opaque_and_bitfields_premultiply() {
        let rows = [0x10, 0x20, 0x30, 0x00];
        let image = decode_bmp(&bmp(1, 1, 32, 0, &[], &rows), 16).unwrap();
        assert_eq!(image.pixels, [0xff302010]);
        let masks: Vec<u8> = [0x00ff_0000u32, 0xff00, 0xff, 0xff00_0000]
            .iter()
            .flat_map(|m| m.to_le_bytes())
            .collect();
        let rows = [0, 0, 255, 128, 0, 0, 0, 0];
        let image = decode_bmp(&bmp(2, 1, 32, 6, &masks, &rows), 16).unwrap();
        assert_eq!(image.pixels[0], 0x8080_0000);
    }

    #[test]
    fn refuses_rle_and_oversized() {
        assert!(decode_bmp(&bmp(1, 1, 8, 1, &[], &[0; 4]), 16).is_err());
        assert_eq!(
            decode_bmp(&bmp(64, 64, 24, 0, &[], &[]), 16)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );
    }
}
