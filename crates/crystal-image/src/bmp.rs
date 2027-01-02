//! Crystal's own BMP decoder: Windows and OS/2 bitmaps of every depth,
//! plain, with colour masks, run-length encoded, or wrapping a JPEG or PNG,
//! stored bottom-up or top-down. Icons ([`crate::ico`]) hold the same
//! bitmaps without the file header.

use crate::{ArgbImage, premultiply};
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

// Values of the header's `biCompression`.
const RGB: u32 = 0;
const RLE8: u32 = 1;
const RLE4: u32 = 2;
const BITFIELDS: u32 = 3;
const JPEG: u32 = 4;
const PNG: u32 = 5;
const ALPHABITFIELDS: u32 = 6;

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

/// The size a bitmap's info header declares; `None` if it is cut short.
fn declared_size(dib: &[u8]) -> io::Result<(i64, i64)> {
    Ok(if u32_at(dib, 0)? == 12 {
        // An OS/2 core header.
        (i64::from(u16_at(dib, 4)?), i64::from(u16_at(dib, 6)?))
    } else {
        // A negative height means rows from the top down.
        (
            i64::from(u32_at(dib, 4)?.cast_signed()),
            i64::from(u32_at(dib, 8)?.cast_signed()),
        )
    })
}

/// The width and height of a BMP file, without decoding it.
pub(crate) fn size(data: &[u8]) -> Option<(u32, u32)> {
    let (width, height) = declared_size(data.get(14..)?).ok()?;
    Some((
        width.unsigned_abs().try_into().ok()?,
        height.unsigned_abs().try_into().ok()?,
    ))
}

/// The width and height of an icon's bitmap, whose header counts the rows
/// of its colours and of its mask.
pub(crate) fn icon_size(dib: &[u8]) -> Option<(u32, u32)> {
    let (width, height) = declared_size(dib).ok()?;
    Some((
        width.unsigned_abs().try_into().ok()?,
        (height.unsigned_abs() / 2).try_into().ok()?,
    ))
}

/// Decodes a BMP file held in `data`, refusing images of more than
/// `max_pixels` pixels.
pub fn decode_bmp(data: &[u8], max_pixels: usize) -> io::Result<ArgbImage> {
    if data.get(..2) != Some(b"BM") {
        return Err(invalid("not a BMP file"));
    }
    let pixel_offset = u32_at(data, 10)? as usize;
    let dib = &data[14..];
    let bits = data.get(pixel_offset..).unwrap_or_default();
    let bitmap = Bitmap::parse(dib, declared_size(dib)?, max_pixels, false)?;
    if matches!(bitmap.compression, JPEG | PNG) {
        let image = if bitmap.compression == JPEG {
            crate::jpeg::decode_jpeg(bits, max_pixels)?.image
        } else {
            crate::png::decode_still(bits, max_pixels)?
        };
        if (image.width as usize, image.height as usize) != (bitmap.width, bitmap.height) {
            return Err(invalid("the picture in the BMP has another size"));
        }
        return Ok(image);
    }
    let mut pixels = bitmap.pixels(bits)?;
    if bitmap.alpha_is_unused(&pixels) {
        bitmap.make_opaque(bits, &mut pixels);
    }
    Ok(bitmap.image(pixels))
}

/// Decodes an icon's bitmap: its colours, then a mask of one bit per pixel
/// that is set where nothing shows.
pub(crate) fn decode_icon(dib: &[u8], max_pixels: usize) -> io::Result<ArgbImage> {
    let (width, height) = declared_size(dib)?;
    let bitmap = Bitmap::parse(dib, (width, height / 2), max_pixels, true)?;
    if matches!(bitmap.compression, JPEG | PNG | RLE4 | RLE8) {
        return Err(unsupported("the icon's bitmap format is not supported"));
    }
    let bits = dib.get(bitmap.headers..).unwrap_or_default();
    let mut pixels = bitmap.pixels(bits)?;
    // A 32-bit icon has real alpha, unless it is all zero.
    let unused = bitmap.alpha_is_unused(&pixels);
    if unused {
        bitmap.make_opaque(bits, &mut pixels);
    }
    if unused || bitmap.bpp != 32 {
        let mask = bits.get(bitmap.stride() * bitmap.height..);
        let stride = bitmap.width.div_ceil(32) * 4;
        for (row, bits) in mask.unwrap_or_default().chunks_exact(stride).enumerate() {
            let Some(out) = bitmap.row(&mut pixels, row) else {
                break;
            };
            for (x, pixel) in out.iter_mut().enumerate() {
                if bits[x / 8] >> (7 - x % 8) & 1 == 1 {
                    *pixel = 0;
                }
            }
        }
    }
    Ok(bitmap.image(pixels))
}

/// A device-independent bitmap's headers.
struct Bitmap {
    width: usize,
    height: usize,
    top_down: bool,
    bpp: u16,
    compression: u32,
    /// Red, green, blue, and alpha, for 16 and 32 bits per pixel.
    channels: Option<[Channel; 4]>,
    palette: Vec<u32>,
    /// The length of the headers with their masks and palette.
    headers: usize,
}

impl Bitmap {
    fn parse(
        dib: &[u8],
        (width, height): (i64, i64),
        max_pixels: usize,
        icon: bool,
    ) -> io::Result<Self> {
        let header_size = u32_at(dib, 0)? as usize;
        let (bpp, compression, colors_used) = match header_size {
            12 => (u16_at(dib, 10)?, RGB, 0),
            40.. => (
                u16_at(dib, 14)?,
                u32_at(dib, 16)?,
                u32_at(dib, 32)? as usize,
            ),
            _ => return Err(unsupported("BMP header version is not supported")),
        };
        let top_down = height < 0;
        let width = usize::try_from(width).map_err(|_| invalid("BMP has a negative width"))?;
        let height = height.unsigned_abs() as usize;
        if width == 0 || height == 0 {
            return Err(invalid("BMP has no pixels"));
        }
        if width.saturating_mul(height) > max_pixels {
            return Err(unsupported("BMP is larger than Crystal's image limit"));
        }
        let mut headers = header_size;
        let masks = match (compression, bpp) {
            (RGB, 16) => Some([0x7c00, 0x03e0, 0x001f, 0]),
            (RGB, 32) => {
                // The fourth byte is spare, except in icons.
                let alpha = if icon { 0xff00_0000 } else { 0 };
                Some([0x00ff_0000, 0x0000_ff00, 0x0000_00ff, alpha])
            }
            (BITFIELDS | ALPHABITFIELDS, 16 | 32) => {
                // Inside a version 2 or later header, or after a first one.
                let has_alpha = compression == ALPHABITFIELDS || header_size >= 56;
                if header_size < 52 {
                    headers += if has_alpha { 16 } else { 12 };
                }
                let alpha = if has_alpha { u32_at(dib, 52)? } else { 0 };
                Some([u32_at(dib, 40)?, u32_at(dib, 44)?, u32_at(dib, 48)?, alpha])
            }
            (RGB, 1 | 4 | 8 | 24) | (JPEG | PNG, _) => None,
            (RLE8, 8) | (RLE4, 4) if !top_down => None,
            _ => return Err(unsupported("BMP pixel format is not supported")),
        };
        let mut palette = Vec::new();
        if matches!(bpp, 1..=8) {
            let entry_size = if header_size == 12 { 3 } else { 4 };
            let all = 1usize << bpp;
            let count = if colors_used == 0 {
                all
            } else {
                colors_used.min(all)
            };
            palette = (0..count)
                .map(|i| {
                    let at = headers + i * entry_size;
                    dib.get(at..at + 3)
                        .map_or(0xff00_0000, |bgr| premultiply(bgr[2], bgr[1], bgr[0], 255))
                })
                .collect();
            headers += count * entry_size;
        }
        Ok(Self {
            width,
            height,
            top_down,
            bpp,
            compression,
            channels: masks.map(|masks| masks.map(Channel::from_mask)),
            palette,
            headers,
        })
    }

    fn image(&self, pixels: Vec<u32>) -> ArgbImage {
        ArgbImage {
            width: self.width as u32,
            height: self.height as u32,
            pixels,
        }
    }

    /// Bytes from one stored row to the next.
    fn stride(&self) -> usize {
        (self.width * usize::from(self.bpp)).div_ceil(32) * 4
    }

    /// The pixels the stored row `row` goes to.
    fn row<'p>(&self, pixels: &'p mut [u32], row: usize) -> Option<&'p mut [u32]> {
        let y = if self.top_down {
            row
        } else {
            self.height.checked_sub(row + 1)?
        };
        pixels.get_mut(y * self.width..(y + 1) * self.width)
    }

    fn color(&self, index: u8) -> u32 {
        let color = self.palette.get(usize::from(index));
        color.copied().unwrap_or(0xff00_0000)
    }

    /// The value of a 16- or 32-bit pixel.
    fn value(raw: &[u8]) -> u32 {
        match *raw {
            [a, b] => u32::from(u16::from_le_bytes([a, b])),
            _ => u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
        }
    }

    /// Whether the alpha channel is all zero, as many writers leave it: the
    /// bitmap is opaque then.
    fn alpha_is_unused(&self, pixels: &[u32]) -> bool {
        self.channels.is_some_and(|channels| channels[3].bits > 0)
            && pixels.iter().all(|pixel| pixel >> 24 == 0)
    }

    /// Reads the colours again, without the alpha channel.
    fn make_opaque(&self, bits: &[u8], pixels: &mut [u32]) {
        if let Some(mut channels) = self.channels {
            channels[3] = Channel::from_mask(0);
            self.masked(channels, bits, pixels);
        }
    }

    fn masked(&self, channels: [Channel; 4], bits: &[u8], pixels: &mut [u32]) {
        for (row, source) in bits.chunks_exact(self.stride()).enumerate() {
            let Some(out) = self.row(pixels, row) else {
                break;
            };
            let raw = source.chunks_exact(usize::from(self.bpp) / 8);
            for (pixel, raw) in out.iter_mut().zip(raw) {
                let value = Self::value(raw);
                let [r, g, b] = [0, 1, 2].map(|at| channels[at].read(value, 0) as u8);
                *pixel = premultiply(r, g, b, channels[3].read(value, 255) as u8);
            }
        }
    }

    /// Decodes the pixels stored in `bits`.
    fn pixels(&self, bits: &[u8]) -> io::Result<Vec<u32>> {
        if matches!(self.compression, RLE4 | RLE8) {
            return self.runs(bits);
        }
        let needed = self.stride().checked_mul(self.height);
        if needed.is_none_or(|needed| bits.len() < needed) {
            return Err(invalid("BMP pixel data is short"));
        }
        let mut pixels = vec![0u32; self.width * self.height];
        if let Some(channels) = self.channels {
            self.masked(channels, bits, &mut pixels);
            return Ok(pixels);
        }
        let bpp = usize::from(self.bpp);
        for (row, source) in bits.chunks_exact(self.stride()).enumerate() {
            let Some(out) = self.row(&mut pixels, row) else {
                break;
            };
            if bpp == 24 {
                for (pixel, bgr) in out.iter_mut().zip(source.as_chunks::<3>().0) {
                    *pixel = u32::from_be_bytes([255, bgr[2], bgr[1], bgr[0]]);
                }
                continue;
            }
            for (pixels, &byte) in out.chunks_mut(8 / bpp).zip(source) {
                for (at, pixel) in pixels.iter_mut().enumerate() {
                    *pixel = self.color(byte << (at * bpp) >> (8 - bpp));
                }
            }
        }
        Ok(pixels)
    }

    /// Decodes run-length encoded pixels. Those a delta or an early end
    /// skips stay clear, and those past the picture's edges are dropped.
    fn runs(&self, bits: &[u8]) -> io::Result<Vec<u32>> {
        let mut pixels = vec![0u32; self.width * self.height];
        let (mut x, mut row) = (0usize, 0usize);
        let mut rest = bits;
        let ended = || invalid("BMP pixel data is short");
        // Index `at` of a run of packed indices.
        let index = |bytes: &[u8], at: usize| match self.compression {
            RLE8 => bytes[at],
            _ => bytes[at / 2] >> (4 * (1 - at % 2)) & 15,
        };
        while row < self.height {
            let (&[first, second], after) = rest.split_first_chunk().ok_or_else(ended)?;
            rest = after;
            let (count, repeated) = (usize::from(first), [second; 1]);
            let (count, bytes) = match (first, second) {
                (0, 0) => {
                    (x, row) = (0, row + 1);
                    continue;
                }
                (0, 1) => break,
                (0, 2) => {
                    let (&[right, up], after) = rest.split_first_chunk().ok_or_else(ended)?;
                    rest = after;
                    x += usize::from(right);
                    row += usize::from(up);
                    continue;
                }
                (0, _) => {
                    let count = usize::from(second);
                    let bytes = if self.compression == RLE8 {
                        count
                    } else {
                        count.div_ceil(2)
                    };
                    let run = rest.get(..bytes).ok_or_else(ended)?;
                    // Padded to 16 bits.
                    rest = rest.get(bytes.next_multiple_of(2)..).unwrap_or_default();
                    (count, run)
                }
                _ => (count, &repeated[..]),
            };
            let out = self.row(&mut pixels, row).unwrap_or_default();
            for (at, pixel) in out.iter_mut().skip(x).take(count).enumerate() {
                let at = if first == 0 {
                    at
                } else if self.compression == RLE8 {
                    0
                } else {
                    at % 2
                };
                *pixel = self.color(index(bytes, at));
            }
            x += count;
        }
        Ok(pixels)
    }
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
    fn decodes_24_bit_palette_and_32_bit_bitfields() {
        // Bottom-up 24-bit 2×2: bottom row blue, red; top row green, white. Rows pad to 8.
        let rows = [
            255, 0, 0, 0, 0, 255, 0, 0, //
            0, 255, 0, 255, 255, 255, 0, 0,
        ];
        let image = decode_bmp(&bmp(2, 2, 24, 0, &[], &rows), 16).unwrap();
        assert_eq!(
            image.pixels,
            [0xff00ff00, 0xffffffff, 0xff0000ff, 0xffff0000]
        );

        // Top-down 1-bpp palette, 3 pixels wide: 1 0 1.
        let palette = [0, 0, 0, 0, 255, 255, 255, 0];
        let rows = [0b1010_0000, 0, 0, 0];
        let image = decode_bmp(&bmp(3, -1, 1, 0, &palette, &rows), 16).unwrap();
        assert_eq!(image.pixels, [0xffffffff, 0xff000000, 0xffffffff]);

        // Zero-alpha 32-bit is opaque, and bitfields premultiply.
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
    fn decodes_runs_and_wrapped_pictures() {
        // Two rows of 8-bit runs, the second starting one pixel in.
        let palette = [0, 0, 0, 0, 0, 0, 255, 0];
        let mut header = bmp(3, 2, 8, 1, &[], &[]);
        header[46] = 2;
        header.truncate(54);
        header[10] = 62;
        header.extend_from_slice(&palette);
        header.extend_from_slice(&[3, 1, 0, 0, 0, 2, 1, 0, 1, 0, 0, 1]);
        let image = decode_bmp(&header, 16).unwrap();
        let red = 0xffff_0000;
        assert_eq!(image.pixels, [0, 0xff00_0000, 0, red, red, red]);

        let png = crate::encode_png(1, 1, &[red]).unwrap();
        let image = decode_bmp(&bmp(1, 1, 0, 5, &[], &png), 16).unwrap();
        assert_eq!(image.pixels, [red]);
    }

    #[test]
    fn refuses_oversized() {
        assert_eq!(
            decode_bmp(&bmp(64, 64, 24, 0, &[], &[]), 16)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Unsupported
        );
    }
}
