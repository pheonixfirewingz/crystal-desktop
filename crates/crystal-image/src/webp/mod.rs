//! Crystal's own WebP decoder: lossy and lossless pictures, separate alpha,
//! and animations, from RFC 9649 (the container and the lossless
//! bitstream) and RFC 6386 (VP8, the lossy one). Of the metadata only the
//! EXIF orientation is read, and pictures are taken as sRGB.

mod lossless;
mod lossy;
mod tables;

use crate::{ArgbImage, Frame, frame_delay, over, premultiply};
use std::io;
use std::time::Duration;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}

/// The chunks of a RIFF list: four-letter names and their contents. Ends at
/// the first chunk that runs past the data.
struct Chunks<'a>(&'a [u8]);

impl<'a> Iterator for Chunks<'a> {
    type Item = (&'a [u8; 4], &'a [u8]);

    fn next(&mut self) -> Option<Self::Item> {
        let (name, rest) = self.0.split_first_chunk::<4>()?;
        let (size, rest) = rest.split_first_chunk::<4>()?;
        let size = u32::from_le_bytes(*size) as usize;
        let (content, rest) = rest.split_at_checked(size)?;
        // Odd sizes are followed by a padding byte.
        self.0 = rest.get(size % 2..).unwrap_or_default();
        Some((name, content))
    }
}

/// The chunks of a WebP file.
fn chunks(data: &[u8]) -> io::Result<Chunks<'_>> {
    match data.split_at_checked(12) {
        Some((head, rest)) if head.starts_with(b"RIFF") && head.ends_with(b"WEBP") => {
            Ok(Chunks(rest))
        }
        _ => Err(invalid("This is not a WebP picture.")),
    }
}

fn number24(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0])
}

/// The width and height a `VP8X` chunk gives the canvas, and whether the
/// file is an animation.
fn canvas(chunk: &[u8]) -> io::Result<(u32, u32, bool)> {
    if chunk.len() < 10 {
        return Err(invalid("The WebP picture has a bad header."));
    }
    Ok((
        number24(&chunk[4..]) + 1,
        number24(&chunk[7..]) + 1,
        chunk[0] & 0x02 != 0,
    ))
}

/// The width and height of a WebP file, without decoding it.
pub(crate) fn size(data: &[u8]) -> Option<(u32, u32)> {
    // A file cut short after its header still says its size.
    let (name, rest) = data.get(12..)?.split_first_chunk::<4>()?;
    let content = rest.get(4..)?;
    match name {
        b"VP8X" => canvas(content)
            .ok()
            .map(|(width, height, _)| (width, height)),
        b"VP8 " => lossy::header(content).ok(),
        b"VP8L" => lossless::header(content).ok(),
        _ => None,
    }
}

fn check_size(width: u32, height: u32, max_pixels: usize) -> io::Result<()> {
    let pixels = (width as usize).saturating_mul(height as usize);
    if pixels == 0 {
        return Err(invalid("The picture has no pixels."));
    }
    if pixels > max_pixels {
        return Err(unsupported("The picture is too large."));
    }
    Ok(())
}

/// Decodes one picture from the chunks around it: `VP8L` alone, or `VP8 `
/// with an optional `ALPH` before it.
fn decode_still(chunks: Chunks<'_>, max_pixels: usize) -> io::Result<ArgbImage> {
    let mut alpha = None;
    for (name, content) in chunks {
        match name {
            b"ALPH" => alpha = Some(content),
            b"VP8L" => {
                let (width, height) = lossless::header(content)?;
                check_size(width, height, max_pixels)?;
                let mut pixels = lossless::decode(content)?;
                for pixel in &mut pixels {
                    let [b, g, r, a] = pixel.to_le_bytes();
                    *pixel = premultiply(r, g, b, a);
                }
                return Ok(ArgbImage {
                    width,
                    height,
                    pixels,
                });
            }
            b"VP8 " => {
                let (width, height) = lossy::header(content)?;
                check_size(width, height, max_pixels)?;
                let mut pixels = lossy::decode(content)?.to_argb();
                if let Some(alpha) = alpha {
                    let alpha = decode_alpha(alpha, width as usize, height as usize)?;
                    for (pixel, alpha) in pixels.iter_mut().zip(alpha) {
                        let [b, g, r, _] = pixel.to_le_bytes();
                        *pixel = premultiply(r, g, b, alpha);
                    }
                }
                return Ok(ArgbImage {
                    width,
                    height,
                    pixels,
                });
            }
            _ => {}
        }
    }
    Err(invalid("The WebP file holds no picture."))
}

/// RFC 9649 section 2.7.1.2: the alpha of a lossy picture, one byte per
/// pixel.
fn decode_alpha(chunk: &[u8], width: usize, height: usize) -> io::Result<Vec<u8>> {
    let (&info, data) = chunk
        .split_first()
        .ok_or_else(|| invalid("The WebP data ends early."))?;
    let mut alpha = match info & 3 {
        0 => data
            .get(..width * height)
            .ok_or_else(|| invalid("The WebP data ends early."))?
            .to_vec(),
        1 => lossless::decode_alpha(data, width, height)?,
        _ => return Err(unsupported("The WebP picture uses unknown alpha.")),
    };
    let filter = info >> 2 & 3;
    if filter == 0 {
        return Ok(alpha);
    }
    // The first row is predicted from the left, the first column from above.
    for x in 1..width {
        alpha[x] = alpha[x].wrapping_add(alpha[x - 1]);
    }
    for y in 1..height {
        let (above, current) = alpha.split_at_mut(y * width);
        let above = &above[(y - 1) * width..];
        let row = &mut current[..width];
        row[0] = row[0].wrapping_add(above[0]);
        for x in 1..width {
            let predicted = match filter {
                1 => row[x - 1],
                2 => above[x],
                _ => {
                    let value =
                        i32::from(row[x - 1]) + i32::from(above[x]) - i32::from(above[x - 1]);
                    value.clamp(0, 255) as u8
                }
            };
            row[x] = row[x].wrapping_add(predicted);
        }
    }
    Ok(alpha)
}

/// The EXIF orientation (1–8) of a WebP file; 1 when it gives none.
pub(crate) fn orientation(data: &[u8]) -> u8 {
    let exif = chunks(data)
        .ok()
        .and_then(|mut chunks| chunks.find(|(name, _)| *name == b"EXIF"));
    // Some writers keep the prefix JPEG files need.
    exif.map(|(_, content)| content.strip_prefix(b"Exif\0\0").unwrap_or(content))
        .and_then(crate::jpeg::exif_orientation)
        .unwrap_or(1)
}

/// Decodes a WebP file: its picture, or an animation's frames, composited,
/// and how often it plays (0: forever). The frames together hold at most
/// `max_pixels`; of a longer animation, or with `first_only`, only the
/// first frame is returned.
pub(crate) fn decode(
    data: &[u8],
    max_pixels: usize,
    first_only: bool,
) -> io::Result<(Vec<Frame>, u32)> {
    let still = |chunks| -> io::Result<(Vec<Frame>, u32)> {
        let image = decode_still(chunks, max_pixels)?;
        Ok((
            vec![Frame {
                image,
                delay: Duration::ZERO,
            }],
            0,
        ))
    };
    let mut list = chunks(data)?;
    let Some((b"VP8X", header)) = list.next() else {
        return still(chunks(data)?);
    };
    let (width, height, animated) = canvas(header)?;
    check_size(width, height, max_pixels)?;
    if !animated {
        return still(list);
    }

    let (w, h) = (width as usize, height as usize);
    // The background colour is only a hint, and like browsers Crystal
    // leaves the canvas clear instead.
    let mut canvas = vec![0u32; w * h];
    let mut frames: Vec<Frame> = Vec::new();
    let mut loops = 0;
    for (name, content) in list {
        if name == b"ANIM" && content.len() >= 6 {
            loops = u32::from(u16::from_le_bytes([content[4], content[5]]));
        }
        if name != b"ANMF" {
            continue;
        }
        if (frames.len() + 1).saturating_mul(w * h) > max_pixels {
            // Too long to keep in memory: the first frame alone.
            frames.truncate(1);
            return Ok((frames, 0));
        }
        let frame = match read_frame(content, &mut canvas, width, height) {
            Ok(frame) => frame,
            // A damaged later frame ends the animation early.
            Err(_) if !frames.is_empty() => break,
            Err(error) => return Err(error),
        };
        frames.push(frame);
        if first_only {
            break;
        }
    }
    if frames.is_empty() {
        return Err(invalid("The WebP animation has no frames."));
    }
    Ok((frames, loops))
}

/// RFC 9649 section 2.7.1.1: draws an `ANMF` frame onto the canvas, and
/// returns what the canvas then shows. Afterwards the canvas is ready for
/// the next frame.
fn read_frame(chunk: &[u8], canvas: &mut [u32], width: u32, height: u32) -> io::Result<Frame> {
    let (header, content) = chunk
        .split_at_checked(16)
        .ok_or_else(|| invalid("The WebP data ends early."))?;
    let (x, y) = (number24(header) * 2, number24(&header[3..]) * 2);
    let size = (number24(&header[6..]) + 1, number24(&header[9..]) + 1);
    if x + size.0 > width || y + size.1 > height {
        return Err(invalid("A WebP frame lies outside the picture."));
    }
    let image = decode_still(Chunks(content), size.0 as usize * size.1 as usize)?;
    if (image.width, image.height) != size {
        return Err(invalid("A WebP frame has the wrong size."));
    }
    let (replace, clear) = (header[15] & 2 != 0, header[15] & 1 != 0);
    let (x, columns) = (x as usize, size.0 as usize);
    let rows = (y as usize..).take(size.1 as usize).map(|row| {
        let start = row * width as usize + x;
        start..start + columns
    });
    for (row, source) in rows.clone().zip(image.pixels.chunks_exact(columns)) {
        if replace {
            canvas[row].copy_from_slice(source);
        } else {
            for (pixel, &source) in canvas[row].iter_mut().zip(source) {
                *pixel = over(source, *pixel);
            }
        }
    }
    let shown = canvas.to_vec();
    if clear {
        for row in rows {
            canvas[row].fill(0);
        }
    }
    Ok(Frame {
        image: ArgbImage {
            width,
            height,
            pixels: shown,
        },
        delay: frame_delay(u64::from(number24(&header[12..]))),
    })
}
