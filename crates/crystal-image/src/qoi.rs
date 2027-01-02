//! Crystal's own QOI ("Quite OK Image") decoder, from version 1.0 of its
//! specification.

use crate::{ArgbImage, premultiply};
use std::io;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// The width and height a QOI file declares.
pub(crate) fn size(data: &[u8]) -> Option<(u32, u32)> {
    let header = data.first_chunk::<14>()?;
    let number = |at: usize| {
        u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
    };
    header.starts_with(b"qoif").then(|| (number(4), number(8)))
}

/// Decodes a QOI file of at most `max_pixels`.
pub(crate) fn decode(data: &[u8], max_pixels: usize) -> io::Result<ArgbImage> {
    let (width, height) = size(data).ok_or_else(|| invalid("This is not a QOI picture."))?;
    let total = (width as usize).saturating_mul(height as usize);
    if total == 0 {
        return Err(invalid("The picture has no pixels."));
    }
    if total > max_pixels {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "The picture is too large.",
        ));
    }
    // The channel count only informs, but without alpha there is none.
    let opaque = data[12] == 3;
    let mut bytes = data[14..].iter().copied();
    let mut next = || {
        bytes
            .next()
            .ok_or_else(|| invalid("The QOI data ends early."))
    };
    let mut seen = [[0u8; 4]; 64];
    let [mut r, mut g, mut b, mut a] = [0, 0, 0, 255u8];
    let mut pixels = Vec::new();
    while pixels.len() < total {
        let tag = next()?;
        let mut run = 1;
        match (tag, tag >> 6) {
            (0xfe, _) => [r, g, b] = [next()?, next()?, next()?],
            (0xff, _) => [r, g, b, a] = [next()?, next()?, next()?, next()?],
            (_, 0) => [r, g, b, a] = seen[usize::from(tag)],
            (_, 1) => {
                let change = |shift: u8| (tag >> shift & 3).wrapping_sub(2);
                r = r.wrapping_add(change(4));
                g = g.wrapping_add(change(2));
                b = b.wrapping_add(change(0));
            }
            (_, 2) => {
                let green = (tag & 0x3f).wrapping_sub(32);
                let others = next()?;
                r = r.wrapping_add(green.wrapping_add(others >> 4).wrapping_sub(8));
                g = g.wrapping_add(green);
                b = b.wrapping_add(green.wrapping_add(others & 15).wrapping_sub(8));
            }
            _ => run = usize::from(tag & 0x3f) + 1,
        }
        let hash = [(r, 3), (g, 5), (b, 7), (a, 11)]
            .iter()
            .map(|&(channel, factor)| usize::from(channel) * factor)
            .sum::<usize>();
        seen[hash % 64] = [r, g, b, a];
        let pixel = premultiply(r, g, b, if opaque { 255 } else { a });
        // Grows with the data, so a tiny file cannot claim much memory.
        pixels.resize((pixels.len() + run).min(total), pixel);
    }
    Ok(ArgbImage {
        width,
        height,
        pixels,
    })
}
