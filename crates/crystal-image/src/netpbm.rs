//! Crystal's own Netpbm reader: PBM, PGM, and PPM, plain and raw, and PAM.
//! The first picture of a file is taken, and its samples as sRGB.

use crate::{ArgbImage, premultiply};
use std::io;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// White space as the format defines it: with vertical tabs.
fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t'..=b'\r')
}

/// Whether a file starting with `head` is a Netpbm picture.
pub(crate) fn is_netpbm(head: &[u8]) -> bool {
    match *head {
        [b'P', b'1'..=b'6', next, after, ..] => {
            (is_space(next) || next == b'#')
                && (is_space(after) || after == b'#' || after.is_ascii_digit() || next == b'#')
        }
        [b'P', b'7', b'\n', ..] => true,
        _ => false,
    }
}

/// How the samples are written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Raster {
    /// Decimal numbers; a bitmap's are single digits.
    Plain,
    /// Eight pixels a byte.
    Bits,
    /// One byte a sample, or two past 255.
    Bytes,
}

struct Header<'a> {
    width: u32,
    height: u32,
    /// Samples per pixel, and how many of them are its colour (1 or 3) and
    /// whether one more is its alpha.
    depth: usize,
    colors: usize,
    alpha: bool,
    most: u32,
    /// Zero is white.
    inverted: bool,
    raster: Raster,
    rest: &'a [u8],
}

struct Text<'a>(&'a [u8]);

impl<'a> Text<'a> {
    /// Skips a comment, up to its line end.
    fn skip_comment(&mut self) {
        if self.0.starts_with(b"#") {
            let end = self.0.iter().position(|byte| matches!(byte, b'\r' | b'\n'));
            self.0 = &self.0[end.unwrap_or(self.0.len())..];
        }
    }

    fn skip_space(&mut self) {
        loop {
            match self.0 {
                [b'#', ..] => self.skip_comment(),
                [byte, rest @ ..] if is_space(*byte) => self.0 = rest,
                _ => return,
            }
        }
    }

    /// The next decimal number.
    fn number(&mut self) -> io::Result<u32> {
        self.skip_space();
        let digits = self.0.iter().take_while(|byte| byte.is_ascii_digit());
        let digits = digits.count();
        let (number, rest) = self.0.split_at(digits);
        self.0 = rest;
        if digits == 0 {
            return Err(invalid("a Netpbm number is missing"));
        }
        number.iter().try_fold(0u32, |value, digit| {
            value
                .checked_mul(10)
                .and_then(|value| value.checked_add(u32::from(digit - b'0')))
                .ok_or_else(|| invalid("a Netpbm number is too large"))
        })
    }

    fn line(&mut self) -> Option<&'a [u8]> {
        let end = self.0.iter().position(|&byte| byte == b'\n')?;
        let line = &self.0[..end];
        self.0 = &self.0[end + 1..];
        Some(line.trim_ascii())
    }
}

fn header(data: &[u8]) -> io::Result<Header<'_>> {
    if !is_netpbm(data) {
        return Err(invalid("not a Netpbm file"));
    }
    let kind = data[1];
    let header = if kind == b'7' {
        pam_header(&data[3..])?
    } else {
        let mut text = Text(&data[2..]);
        let (width, height) = (text.number()?, text.number()?);
        let bitmap = matches!(kind, b'1' | b'4');
        let most = if bitmap { 1 } else { text.number()? };
        if kind >= b'4' {
            // One white space, after which the raster starts.
            text.skip_comment();
            match text.0 {
                [byte, rest @ ..] if is_space(*byte) => text.0 = rest,
                _ => return Err(invalid("the Netpbm header has no end")),
            }
        }
        let depth = if matches!(kind, b'3' | b'6') { 3 } else { 1 };
        Header {
            width,
            height,
            depth,
            colors: depth,
            alpha: false,
            most,
            inverted: bitmap,
            raster: match kind {
                b'1'..=b'3' => Raster::Plain,
                b'4' => Raster::Bits,
                _ => Raster::Bytes,
            },
            rest: text.0,
        }
    };
    if header.width == 0 || header.height == 0 || header.depth == 0 {
        return Err(invalid("the Netpbm picture has no pixels"));
    }
    if !(1..=65535).contains(&header.most) {
        return Err(invalid("the Netpbm header has no valid maximum"));
    }
    if header.colors + usize::from(header.alpha) > header.depth {
        return Err(invalid("the Netpbm picture has too few planes"));
    }
    Ok(header)
}

fn pam_header(data: &[u8]) -> io::Result<Header<'_>> {
    let mut text = Text(data);
    let (mut width, mut height, mut depth, mut most) = (0, 0, 0, 0);
    let mut kind: Vec<u8> = Vec::new();
    loop {
        let line = text
            .line()
            .ok_or_else(|| invalid("the PAM header has no end"))?;
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        let end = line.iter().position(|&byte| is_space(byte));
        let (name, value) = line.split_at(end.unwrap_or(line.len()));
        let mut value = Text(value);
        match name {
            b"ENDHDR" => break,
            b"WIDTH" => width = value.number()?,
            b"HEIGHT" => height = value.number()?,
            b"DEPTH" => depth = value.number()? as usize,
            b"MAXVAL" => most = value.number()?,
            b"TUPLTYPE" => {
                if !kind.is_empty() {
                    kind.push(b' ');
                }
                kind.extend_from_slice(value.0.trim_ascii());
            }
            _ => return Err(invalid("the PAM header has an unknown line")),
        }
    }
    let (name, alpha) = match kind.strip_suffix(b"_ALPHA") {
        Some(name) => (name, true),
        None => (kind.as_slice(), false),
    };
    let (colors, alpha) = match name {
        b"BLACKANDWHITE" | b"GRAYSCALE" => (1, alpha),
        b"RGB" => (3, alpha),
        // Unnamed: what the number of planes usually means.
        _ => (if depth < 3 { 1 } else { 3 }, matches!(depth, 2 | 4)),
    };
    Ok(Header {
        width,
        height,
        depth,
        colors,
        alpha,
        most,
        inverted: false,
        raster: Raster::Bytes,
        rest: text.0,
    })
}

/// The width and height of a Netpbm picture, without decoding it.
pub(crate) fn size(data: &[u8]) -> Option<(u32, u32)> {
    let header = header(data).ok()?;
    Some((header.width, header.height))
}

/// Decodes the first picture of a Netpbm file.
pub(crate) fn decode(data: &[u8], max_pixels: usize) -> io::Result<ArgbImage> {
    let header = header(data)?;
    let (width, height) = (header.width as usize, header.height as usize);
    let count = width.saturating_mul(height);
    if count > max_pixels {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "the Netpbm picture is too large",
        ));
    }
    let short = || invalid("the Netpbm picture ends early");
    let byte = |sample: u32| {
        let most = header.most;
        ((sample.min(most) * 255 + most / 2) / most) as u8
    };
    let black_and_white = |bit: bool| if bit { 0xff00_0000 } else { 0xffff_ffff };
    let pixel = |samples: &[u32]| {
        let alpha = if header.alpha {
            byte(samples[header.colors])
        } else {
            255
        };
        let [r, g, b] = if header.colors == 1 {
            [byte(samples[0]); 3]
        } else {
            [byte(samples[0]), byte(samples[1]), byte(samples[2])]
        };
        premultiply(r, g, b, alpha)
    };
    // Every sample takes at least a byte, or a bit.
    let stride = match header.raster {
        Raster::Bits => width.div_ceil(8),
        Raster::Plain => width * header.depth,
        Raster::Bytes => width
            .saturating_mul(header.depth)
            .saturating_mul(if header.most > 255 { 2 } else { 1 }),
    };
    if header.rest.len() < stride.saturating_mul(height) {
        return Err(short());
    }
    let mut pixels = Vec::with_capacity(count);
    match header.raster {
        Raster::Bits => {
            for row in header.rest.chunks_exact(stride).take(height) {
                pixels.extend(
                    (0..width).map(|x| black_and_white(row[x / 8] >> (7 - x % 8) & 1 == 1)),
                );
            }
        }
        Raster::Plain if header.inverted => {
            let mut text = Text(header.rest);
            for _ in 0..count {
                text.skip_space();
                // Digits need nothing between them.
                let (&digit, rest) = text.0.split_first().ok_or_else(short)?;
                if !matches!(digit, b'0' | b'1') {
                    return Err(invalid("a plain PBM pixel is neither 0 nor 1"));
                }
                pixels.push(black_and_white(digit == b'1'));
                text.0 = rest;
            }
        }
        Raster::Plain => {
            let mut text = Text(header.rest);
            let mut samples = [0; 3];
            for _ in 0..count {
                for sample in &mut samples[..header.depth] {
                    *sample = text.number()?;
                }
                pixels.push(pixel(&samples));
            }
        }
        Raster::Bytes => {
            let wide = header.most > 255;
            let tuple = stride / width;
            let mut samples = [0; 4];
            for bytes in header.rest.chunks_exact(tuple).take(count) {
                if wide {
                    for (sample, bytes) in samples.iter_mut().zip(bytes.as_chunks::<2>().0) {
                        *sample = u32::from(u16::from_be_bytes(*bytes));
                    }
                } else {
                    for (sample, &byte) in samples.iter_mut().zip(bytes) {
                        *sample = u32::from(byte);
                    }
                }
                pixels.push(pixel(&samples));
            }
        }
    }
    Ok(ArgbImage {
        width: header.width,
        height: header.height,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE: u32 = 0xffff_ffff;
    const BLACK: u32 = 0xff00_0000;

    #[test]
    fn plain_and_raw_pictures_agree() {
        for data in [
            &b"P1\n# a comment\n3 2\n101 0\n1 0"[..],
            b"P4 3 2\n\xa0\x40",
            b"P2 3 2 15\n0 15 0 15 0 15\n",
            b"P5 #x\n3 2 255\n\x00\xff\x00\xff\x00\xff",
            b"P5\n3 2\n65535\n\0\0\xff\xff\0\0\xff\xff\0\0\xff\xff",
        ] {
            let image = decode(data, 6).unwrap();
            assert_eq!((image.width, image.height), (3, 2));
            assert_eq!(image.pixels, [BLACK, WHITE, BLACK, WHITE, BLACK, WHITE]);
            assert!(decode(data, 5).is_err());
        }
    }

    #[test]
    fn pam_planes_follow_the_tuple_type() {
        let header = |kind: &str, depth| {
            format!("P7\nWIDTH 1\nHEIGHT 1\nDEPTH {depth}\nMAXVAL 255\n{kind}ENDHDR\n").into_bytes()
        };
        let mut data = header("TUPLTYPE RGB_ALPHA\n", 4);
        data.extend_from_slice(&[255, 0, 0, 128]);
        assert_eq!(decode(&data, 1).unwrap().pixels, [0x8080_0000]);
        let mut data = header("", 2);
        data.extend_from_slice(&[255, 0]);
        assert_eq!(decode(&data, 1).unwrap().pixels, [0]);
        assert!(decode(&header("TUPLTYPE RGB\n", 1), 1).is_err());
    }
}
