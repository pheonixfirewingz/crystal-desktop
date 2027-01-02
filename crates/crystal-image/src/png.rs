//! Crystal's own PNG: every colour type and depth, interlacing, animation
//! (APNG), and writing, from the W3C's third edition. Colour space chunks
//! are skipped: pictures are taken as sRGB.

use crate::deflate::{Deflate, Inflate, crc32};
use crate::{ArgbImage, Frame, frame_delay, over, premultiply};
use std::io::{self, Read};
use std::time::Duration;

const MAX_DECODED_BYTES: usize = 64 * 1024 * 1024;
const SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// Compressed bytes gathered before they are written as an `IDAT` chunk.
const IDAT_BYTES: usize = 64 * 1024;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}

/// Decodes the still PNG in `reader`; an animated one is refused.
pub fn decode_png<R: Read>(reader: R) -> io::Result<ArgbImage> {
    // Little of a file is anything but pixels; one longer than its largest
    // picture ends early and is refused.
    let mut data = Vec::new();
    reader
        .take(MAX_DECODED_BYTES as u64 + (1 << 20))
        .read_to_end(&mut data)?;
    let png = Png::parse(&data)?;
    if png.animation.is_some() {
        return Err(invalid("animated PNG is not supported"));
    }
    png.still(MAX_DECODED_BYTES / 4)
}

pub fn open_png(path: &std::path::Path) -> io::Result<ArgbImage> {
    decode_png(std::fs::File::open(path)?)
}

/// Decodes a PNG and, for an animated one (APNG), every frame composited
/// over the previous ones, with the number of plays (0: forever). The
/// frames together may hold at most `max_pixels`; a longer animation comes
/// back as its first frame alone, as every one does with `first_only`.
pub(crate) fn decode(
    data: &[u8],
    max_pixels: usize,
    first_only: bool,
) -> io::Result<(Vec<Frame>, u32)> {
    let png = Png::parse(data)?;
    if let Some(animation) = &png.animation
        && !animation.damaged
        // Section 13.1: after any error, show the static image instead.
        && let Ok(frames) = png.frames(animation, max_pixels, first_only)
    {
        return Ok((frames, animation.plays));
    }
    let image = png.still(max_pixels)?;
    Ok((
        vec![Frame {
            image,
            delay: Duration::ZERO,
        }],
        0,
    ))
}

/// Decodes the static image of a PNG.
pub(crate) fn decode_still(data: &[u8], max_pixels: usize) -> io::Result<ArgbImage> {
    Png::parse(data)?.still(max_pixels)
}

/// What a sample means.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Color {
    Grey,
    Rgb,
    Indexed,
    GreyAlpha,
    Rgba,
}

impl Color {
    fn channels(self) -> usize {
        match self {
            Self::Grey | Self::Indexed => 1,
            Self::GreyAlpha => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }
}

/// An `fcTL` chunk: where a frame goes, how long it shows, and what
/// becomes of it.
#[derive(Clone, Copy)]
struct Control {
    width: u32,
    height: u32,
    x: u32,
    y: u32,
    delay: Duration,
    dispose: u8,
    blend: u8,
}

impl Control {
    fn parse(content: &[u8]) -> Option<Self> {
        let fields: &[u8; 26] = content.try_into().ok()?;
        let number = |at: usize| u32::from_be_bytes([0, 1, 2, 3].map(|i| fields[at + i]));
        let half = |at: usize| u64::from(u16::from_be_bytes([fields[at], fields[at + 1]]));
        let per_second = if half(22) == 0 { 100 } else { half(22) };
        (fields[24] <= 2 && fields[25] <= 1).then_some(Self {
            width: number(4),
            height: number(8),
            x: number(12),
            y: number(16),
            delay: frame_delay(half(20) * 1000 / per_second),
            dispose: fields[24],
            blend: fields[25],
        })
    }
}

/// The animation of an APNG: its frames, still packed.
struct Animation<'a> {
    count: u32,
    plays: u32,
    /// Chunks were missing, malformed, or out of order.
    damaged: bool,
    /// Whether the static image is the first frame.
    starts_with_still: bool,
    sequence: u32,
    frames: Vec<(Control, Vec<&'a [u8]>)>,
}

impl Animation<'_> {
    /// Whether an animation chunk carries the next sequence number.
    fn in_order(&mut self, content: &[u8]) -> bool {
        let expected = self.sequence.to_be_bytes();
        self.sequence += 1;
        content.starts_with(&expected)
    }
}

/// A PNG's header, colours, and still packed pixels.
pub(crate) struct Png<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    depth: u8,
    color: Color,
    interlaced: bool,
    /// What each sample of at most 8 grey or indexed bits shows.
    table: Vec<u32>,
    /// The sample values `tRNS` makes transparent.
    transparent: Option<[u16; 3]>,
    data: Vec<&'a [u8]>,
    animation: Option<Animation<'a>>,
}

impl<'a> Png<'a> {
    /// Reads the chunks of the PNG file in `data`.
    pub(crate) fn parse(data: &'a [u8]) -> io::Result<Self> {
        let mut rest = data
            .strip_prefix(SIGNATURE)
            .ok_or_else(|| invalid("not a PNG file"))?;
        let mut png: Option<Self> = None;
        let (mut palette, mut transparency) = (None, None);
        // Between `IDAT` chunks nothing else may come.
        let mut data_ended = false;
        // A file without its end chunk may still have all else.
        while let Some((head, after)) = rest.split_first_chunk::<8>() {
            let length = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
            let name = &head[4..];
            if name == b"IEND" {
                break;
            }
            let (content, after) = after
                .split_at_checked(length)
                .ok_or_else(|| invalid("the PNG file ends early"))?;
            let (sum, after) = after
                .split_first_chunk::<4>()
                .ok_or_else(|| invalid("the PNG file ends early"))?;
            let intact = crc32(crc32(0, name), content) == u32::from_be_bytes(*sum);
            rest = after;
            if name[0] & 0x20 == 0 && !intact {
                return Err(invalid("a PNG chunk fails its checksum"));
            }
            let Some(png) = &mut png else {
                if name != b"IHDR" {
                    return Err(invalid("the PNG file does not start with its header"));
                }
                png = Some(Self::header(content)?);
                continue;
            };
            if !png.data.is_empty() && name != b"IDAT" {
                data_ended = true;
            }
            match name {
                b"IHDR" => return Err(invalid("the PNG file has two headers")),
                b"IDAT" => {
                    if data_ended {
                        return Err(invalid("the PNG pixels are not together"));
                    }
                    if png.data.is_empty()
                        && let Some(animation) = &mut png.animation
                    {
                        animation.starts_with_still = !animation.frames.is_empty();
                    }
                    png.data.push(content);
                }
                b"PLTE" => {
                    let used = matches!(png.color, Color::Rgb | Color::Rgba | Color::Indexed);
                    let whole =
                        !content.is_empty() && content.len() % 3 == 0 && content.len() <= 256 * 3;
                    if used && png.data.is_empty() && palette.is_none() && whole {
                        palette = Some(content);
                    } else if png.color == Color::Indexed {
                        return Err(invalid("the PNG palette is damaged"));
                    }
                }
                b"tRNS" if intact && png.data.is_empty() => transparency = Some(content),
                b"acTL" if png.data.is_empty() && png.animation.is_none() => {
                    let number = |at: usize| {
                        let bytes = content.get(at..at + 4)?.try_into().ok()?;
                        Some(u32::from_be_bytes(bytes))
                    };
                    let (count, plays) = (number(0).unwrap_or(0), number(4).unwrap_or(0));
                    png.animation = Some(Animation {
                        count,
                        plays,
                        damaged: !intact || content.len() != 8 || count == 0,
                        starts_with_still: false,
                        sequence: 0,
                        frames: Vec::new(),
                    });
                }
                b"fcTL" => {
                    if let Some(animation) = &mut png.animation {
                        let in_order = intact && animation.in_order(content);
                        match Control::parse(content) {
                            Some(control) if in_order => {
                                animation.frames.push((control, Vec::new()));
                            }
                            _ => animation.damaged = true,
                        }
                    }
                }
                b"fdAT" => {
                    if let Some(animation) = &mut png.animation {
                        let in_order = intact && animation.in_order(content);
                        match (animation.frames.last_mut(), content.get(4..)) {
                            (Some((_, pieces)), Some(piece)) if in_order => pieces.push(piece),
                            _ => animation.damaged = true,
                        }
                    }
                }
                _ if name[0] & 0x20 == 0 => {
                    return Err(unsupported("the PNG file needs an unknown chunk"));
                }
                _ => {}
            }
        }
        let mut png = png.ok_or_else(|| invalid("the PNG file ends early"))?;
        if png.data.is_empty() {
            return Err(invalid("the PNG file has no pixels"));
        }
        png.colors(palette, transparency)?;
        if let Some(animation) = &mut png.animation {
            if animation.starts_with_still {
                animation.frames[0].1.clone_from(&png.data);
            }
            animation.damaged |= animation.frames.len() != animation.count as usize;
        }
        Ok(png)
    }

    fn header(content: &[u8]) -> io::Result<Self> {
        let &[
            w0,
            w1,
            w2,
            w3,
            h0,
            h1,
            h2,
            h3,
            depth,
            color,
            0,
            0,
            interlace @ 0..=1,
        ] = content
        else {
            return Err(invalid("the PNG header is damaged"));
        };
        let color = match (color, depth) {
            (0, 1 | 2 | 4 | 8 | 16) => Color::Grey,
            (2, 8 | 16) => Color::Rgb,
            (3, 1 | 2 | 4 | 8) => Color::Indexed,
            (4, 8 | 16) => Color::GreyAlpha,
            (6, 8 | 16) => Color::Rgba,
            _ => return Err(invalid("the PNG header names no pixel format")),
        };
        let width = u32::from_be_bytes([w0, w1, w2, w3]);
        let height = u32::from_be_bytes([h0, h1, h2, h3]);
        if width == 0 || height == 0 || width > i32::MAX as u32 || height > i32::MAX as u32 {
            return Err(invalid("the PNG picture has no valid size"));
        }
        Ok(Self {
            width,
            height,
            depth,
            color,
            interlaced: interlace == 1,
            table: Vec::new(),
            transparent: None,
            data: Vec::new(),
            animation: None,
        })
    }

    /// Takes in the `PLTE` and `tRNS` chunks.
    fn colors(&mut self, palette: Option<&[u8]>, transparency: Option<&[u8]>) -> io::Result<()> {
        if self.color == Color::Indexed {
            let palette = palette.ok_or_else(|| invalid("the PNG palette is missing"))?;
            let alpha = transparency.unwrap_or_default();
            // Section 13.1: indices past the palette show opaque black.
            self.table = vec![0xff00_0000; 256];
            let entries = palette.as_chunks::<3>().0.iter().enumerate();
            for (slot, (at, rgb)) in self.table.iter_mut().zip(entries) {
                let alpha = alpha.get(at).copied().unwrap_or(255);
                *slot = premultiply(rgb[0], rgb[1], rgb[2], alpha);
            }
            return Ok(());
        }
        self.transparent = transparency.and_then(|content| {
            let value = |at: usize| u16::from_be_bytes([content[at], content[at + 1]]);
            match (self.color, content.len()) {
                (Color::Grey, 2) => Some([value(0); 3]),
                (Color::Rgb, 6) => Some([value(0), value(2), value(4)]),
                _ => None,
            }
        });
        if self.color == Color::Grey && self.depth <= 8 {
            let most = (1u32 << self.depth) - 1;
            self.table = (0..=most)
                .map(|value| {
                    if self.transparent.is_some_and(|t| u32::from(t[0]) == value) {
                        return 0;
                    }
                    // Exact: 255 is a multiple of every such maximum.
                    let grey = (value * 255 / most) as u8;
                    premultiply(grey, grey, grey, 255)
                })
                .collect();
        }
        Ok(())
    }

    /// Whether [`Self::rows`] cannot give the picture from top to bottom.
    pub(crate) fn needs_all(&self) -> bool {
        self.interlaced || self.animation.is_some()
    }

    fn bits_per_pixel(&self) -> usize {
        self.color.channels() * usize::from(self.depth)
    }

    /// The static image.
    fn still(&self, max_pixels: usize) -> io::Result<ArgbImage> {
        if self.width as usize * self.height as usize > max_pixels {
            return Err(unsupported("PNG is larger than Crystal's image limit"));
        }
        Ok(ArgbImage {
            width: self.width,
            height: self.height,
            pixels: self.unpack(self.data.clone(), self.width, self.height)?,
        })
    }

    /// The pixels of a non-interlaced static image, row by row.
    pub(crate) fn rows(&self) -> io::Result<Rows<'a>> {
        let mut rows = self.open(self.data.clone(), self.width, self.height)?;
        rows.start(self.width)?;
        Ok(rows)
    }

    /// Unpacks the next row of `rows`, `out.len()` pixels.
    pub(crate) fn next_row(&self, rows: &mut Rows<'_>, out: &mut [u32]) -> io::Result<()> {
        self.convert(rows.next()?, out);
        Ok(())
    }

    fn open(&self, pieces: Vec<&'a [u8]>, width: u32, height: u32) -> io::Result<Rows<'a>> {
        // DEFLATE shrinks data by at most 1032 times: a file far too short
        // for its size is refused before anything is allocated for it.
        let packed: usize = pieces.iter().map(|piece| piece.len()).sum();
        let bits = u128::from(width) * u128::from(height) * self.bits_per_pixel() as u128;
        if bits / 8 > packed as u128 * 1032 {
            return Err(invalid("the PNG file ends early"));
        }
        Ok(Rows {
            inflate: Inflate::zlib(pieces)?,
            bits_per_pixel: self.bits_per_pixel(),
            above: Vec::new(),
            row: Vec::new(),
        })
    }

    /// Unpacks `width`×`height` pixels.
    fn unpack(&self, pieces: Vec<&'a [u8]>, width: u32, height: u32) -> io::Result<Vec<u32>> {
        let mut rows = self.open(pieces, width, height)?;
        let (w, h) = (width as usize, height as usize);
        let mut pixels = vec![0; w * h];
        if !self.interlaced {
            rows.start(width)?;
            for out in pixels.chunks_exact_mut(w) {
                self.convert(rows.next()?, out);
            }
            rows.inflate.finish()?;
            return Ok(pixels);
        }
        let mut line = vec![0; w];
        // Section 8.1: where each pass starts, and how far apart its
        // pixels are.
        for (x, y, dx, dy) in [
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ] {
            if x >= w || y >= h {
                continue;
            }
            let line = &mut line[..(w - x).div_ceil(dx)];
            rows.start(line.len() as u32)?;
            for out in pixels.chunks_exact_mut(w).skip(y).step_by(dy) {
                self.convert(rows.next()?, line);
                for (pixel, &value) in out[x..].iter_mut().step_by(dx).zip(line.iter()) {
                    *pixel = value;
                }
            }
        }
        rows.inflate.finish()?;
        Ok(pixels)
    }

    /// The samples of one row as premultiplied ARGB.
    fn convert(&self, row: &[u8], out: &mut [u32]) {
        let opaque = |[r, g, b]: [u8; 3]| u32::from_be_bytes([255, r, g, b]);
        match (self.color, self.depth) {
            (Color::Grey | Color::Indexed, 8) => {
                for (pixel, &sample) in out.iter_mut().zip(row) {
                    *pixel = self.table[usize::from(sample)];
                }
            }
            (Color::Grey | Color::Indexed, depth @ ..8) => {
                let depth = usize::from(depth);
                for (pixels, &byte) in out.chunks_mut(8 / depth).zip(row) {
                    for (at, pixel) in pixels.iter_mut().enumerate() {
                        // From the high bits down.
                        let sample = byte << (at * depth) >> (8 - depth);
                        *pixel = self.table[usize::from(sample)];
                    }
                }
            }
            (Color::Rgb, 8) => {
                let hidden = self.transparent.map(|t| t.map(u32::from));
                for (pixel, &rgb) in out.iter_mut().zip(row.as_chunks::<3>().0) {
                    *pixel = opaque(rgb);
                }
                if let Some([r, g, b]) = hidden
                    && r.max(g).max(b) <= 255
                {
                    let hidden = 0xff00_0000 | r << 16 | g << 8 | b;
                    for pixel in out {
                        if *pixel == hidden {
                            *pixel = 0;
                        }
                    }
                }
            }
            (Color::Rgba, 8) => {
                for (pixel, rgba) in out.iter_mut().zip(row.as_chunks::<4>().0) {
                    *pixel = premultiply(rgba[0], rgba[1], rgba[2], rgba[3]);
                }
            }
            (Color::GreyAlpha, 8) => {
                for (pixel, &[grey, alpha]) in out.iter_mut().zip(row.as_chunks::<2>().0) {
                    *pixel = premultiply(grey, grey, grey, alpha);
                }
            }
            // Sixteen bits.
            (color, _) => {
                let channels = color.channels();
                for (pixel, samples) in out.iter_mut().zip(row.chunks_exact(channels * 2)) {
                    let sample =
                        |at: usize| u16::from_be_bytes([samples[at * 2], samples[at * 2 + 1]]);
                    let byte = |at: usize| ((u32::from(sample(at)) * 255 + 32767) / 65535) as u8;
                    *pixel = match color {
                        Color::Grey | Color::Indexed
                            if self.transparent.is_some_and(|t| t[0] == sample(0)) =>
                        {
                            0
                        }
                        Color::Grey | Color::Indexed => opaque([byte(0); 3]),
                        Color::GreyAlpha => premultiply(byte(0), byte(0), byte(0), byte(1)),
                        Color::Rgb
                            if self.transparent == Some([sample(0), sample(1), sample(2)]) =>
                        {
                            0
                        }
                        Color::Rgb => opaque([byte(0), byte(1), byte(2)]),
                        Color::Rgba => premultiply(byte(0), byte(1), byte(2), byte(3)),
                    };
                }
            }
        }
    }

    /// Composites the animation's frames.
    fn frames(
        &self,
        animation: &Animation<'a>,
        max_pixels: usize,
        first_only: bool,
    ) -> io::Result<Vec<Frame>> {
        let (w, h) = (self.width as usize, self.height as usize);
        let area = w * h;
        if area > max_pixels {
            return Err(unsupported("PNG is larger than Crystal's image limit"));
        }
        // Too long to keep in memory: the first frame alone.
        let first_only = first_only || animation.frames.len().saturating_mul(area) > max_pixels;
        let count = if first_only {
            1
        } else {
            animation.frames.len()
        };
        let mut canvas = vec![0u32; area];
        let mut frames = Vec::with_capacity(count);
        for (index, (control, pieces)) in animation.frames.iter().take(count).enumerate() {
            let inside = |start: u32, size: u32, whole: u32| {
                size > 0 && start.checked_add(size).is_some_and(|end| end <= whole)
            };
            let still = index == 0 && animation.starts_with_still;
            if !inside(control.x, control.width, self.width)
                || !inside(control.y, control.height, self.height)
                || still && (control.width, control.height) != (self.width, self.height)
            {
                return Err(invalid("an APNG frame lies outside the picture"));
            }
            let pixels = self.unpack(pieces.clone(), control.width, control.height)?;
            let columns = control.x as usize..(control.x + control.width) as usize;
            let rows = control.y as usize..(control.y + control.height) as usize;
            // What the frame covers, as it was and must be again.
            let mut covered = Vec::new();
            if control.dispose == 2 && index > 0 {
                for row in canvas[rows.start * w..rows.end * w].chunks_exact(w) {
                    covered.extend_from_slice(&row[columns.clone()]);
                }
            }
            for (row, source) in canvas[rows.start * w..rows.end * w]
                .chunks_exact_mut(w)
                .zip(pixels.chunks_exact(columns.len()))
            {
                let row = &mut row[columns.clone()];
                if control.blend == 0 {
                    row.copy_from_slice(source);
                } else {
                    for (pixel, &source) in row.iter_mut().zip(source) {
                        *pixel = over(source, *pixel);
                    }
                }
            }
            let last = index + 1 == count;
            frames.push(Frame {
                image: ArgbImage {
                    width: self.width,
                    height: self.height,
                    pixels: if last {
                        std::mem::take(&mut canvas)
                    } else {
                        canvas.clone()
                    },
                },
                delay: control.delay,
            });
            if last || control.dispose == 0 {
                continue;
            }
            for (at, row) in canvas[rows.start * w..rows.end * w]
                .chunks_exact_mut(w)
                .enumerate()
            {
                let row = &mut row[columns.clone()];
                // The first frame has nothing before it but a clear canvas.
                match covered.get(at * columns.len()..(at + 1) * columns.len()) {
                    Some(before) => row.copy_from_slice(before),
                    None => row.fill(0),
                }
            }
        }
        Ok(frames)
    }
}

/// Rows of samples, unpacked and unfiltered one at a time.
pub(crate) struct Rows<'a> {
    inflate: Inflate<'a>,
    bits_per_pixel: usize,
    /// The previous row and the current one, each after its filter type.
    above: Vec<u8>,
    row: Vec<u8>,
}

impl Rows<'_> {
    /// Starts an image or an interlacing pass of `width` pixels a row.
    fn start(&mut self, width: u32) -> io::Result<()> {
        let bytes = (width as usize)
            .checked_mul(self.bits_per_pixel)
            .map(|bits| bits.div_ceil(8) + 1)
            .filter(|&bytes| bytes <= MAX_DECODED_BYTES)
            .ok_or_else(|| unsupported("PNG is larger than Crystal's image limit"))?;
        self.above.clear();
        self.above.resize(bytes, 0);
        self.row.resize(bytes, 0);
        Ok(())
    }

    fn next(&mut self) -> io::Result<&[u8]> {
        std::mem::swap(&mut self.above, &mut self.row);
        self.inflate.read_exact(&mut self.row)?;
        let (filter, row) = self.row.split_first_mut().expect("a row has a filter type");
        let above = &self.above[1..];
        match self.bits_per_pixel.div_ceil(8) {
            1 => unfilter::<1>(*filter, above, row)?,
            2 => unfilter::<2>(*filter, above, row)?,
            3 => unfilter::<3>(*filter, above, row)?,
            4 => unfilter::<4>(*filter, above, row)?,
            6 => unfilter::<6>(*filter, above, row)?,
            _ => unfilter::<8>(*filter, above, row)?,
        }
        Ok(row)
    }
}

/// Section 9.4: the Paeth predictor of the bytes to the left, above, and
/// above to the left.
#[inline]
fn paeth(left: u8, above: u8, corner: u8) -> u8 {
    let (a, b, c) = (i16::from(left), i16::from(above), i16::from(corner));
    let (to_left, to_above, to_corner) = ((b - c).abs(), (a - c).abs(), (a + b - 2 * c).abs());
    if to_left <= to_above && to_left <= to_corner {
        left
    } else if to_above <= to_corner {
        above
    } else {
        corner
    }
}

/// Section 9.2: adds the prediction back to a row of `N`-byte pixels.
fn unfilter<const N: usize>(filter: u8, above: &[u8], row: &mut [u8]) -> io::Result<()> {
    let pixels = row.as_chunks_mut::<N>().0;
    let above_pixels = above.as_chunks::<N>().0;
    let mut left = [0u8; N];
    match filter {
        0 => {}
        1 => {
            for pixel in pixels {
                for at in 0..N {
                    pixel[at] = pixel[at].wrapping_add(left[at]);
                }
                left = *pixel;
            }
        }
        2 => {
            for (byte, above) in row.iter_mut().zip(above) {
                *byte = byte.wrapping_add(*above);
            }
        }
        3 => {
            for (pixel, above) in pixels.iter_mut().zip(above_pixels) {
                for at in 0..N {
                    let average = u8::midpoint(left[at], above[at]);
                    pixel[at] = pixel[at].wrapping_add(average);
                }
                left = *pixel;
            }
        }
        4 => {
            let mut corner = [0u8; N];
            for (pixel, above) in pixels.iter_mut().zip(above_pixels) {
                for at in 0..N {
                    let predicted = paeth(left[at], above[at], corner[at]);
                    pixel[at] = pixel[at].wrapping_add(predicted);
                }
                (left, corner) = (*pixel, *above);
            }
        }
        _ => return Err(invalid("a PNG row has an unknown filter")),
    }
    Ok(())
}

fn write_chunk(out: &mut Vec<u8>, name: &[u8; 4], content: &[u8]) {
    out.extend_from_slice(&(content.len() as u32).to_be_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(content);
    out.extend_from_slice(&crc32(crc32(0, name), content).to_be_bytes());
}

/// Encodes premultiplied ARGB pixels (`0xAARRGGBB`) as a PNG: RGB when every
/// pixel is opaque, which is smaller and quicker, else straight-alpha RGBA.
pub fn encode_png(width: u32, height: u32, pixels: &[u32]) -> io::Result<Vec<u8>> {
    let count = (width as usize).checked_mul(height as usize);
    if width == 0 || height == 0 || count != Some(pixels.len()) || width.max(height) >> 31 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "PNG pixel buffer does not match dimensions",
        ));
    }
    let opaque = pixels.iter().all(|pixel| pixel >> 24 == 0xff);
    let mut out = SIGNATURE.to_vec();
    let mut header = [0; 13];
    header[..4].copy_from_slice(&width.to_be_bytes());
    header[4..8].copy_from_slice(&height.to_be_bytes());
    header[8] = 8;
    header[9] = if opaque { 2 } else { 6 };
    write_chunk(&mut out, b"IHDR", &header);
    let mut deflate = Deflate::zlib();
    let bytes = width as usize * if opaque { 3 } else { 4 };
    let (mut row, mut above) = (Vec::with_capacity(bytes), vec![0; bytes]);
    let mut filters = Filters::new(bytes);
    for line in pixels.chunks_exact(width as usize) {
        row.clear();
        if opaque {
            row.extend(line.iter().flat_map(|pixel| {
                let [_, r, g, b] = pixel.to_be_bytes();
                [r, g, b]
            }));
            deflate.write(filters.best::<3>(&row, &above));
        } else {
            row.extend(line.iter().flat_map(|&pixel| {
                let [a, r, g, b] = pixel.to_be_bytes();
                let unpremul = |c: u8| match a {
                    0 => 0,
                    255 => c,
                    _ => {
                        let a = u32::from(a);
                        ((u32::from(c) * 255 + a / 2) / a).min(255) as u8
                    }
                };
                [unpremul(r), unpremul(g), unpremul(b), a]
            }));
            deflate.write(filters.best::<4>(&row, &above));
        }
        std::mem::swap(&mut row, &mut above);
        if deflate.len() >= IDAT_BYTES {
            write_chunk(&mut out, b"IDAT", &deflate.take());
        }
    }
    write_chunk(&mut out, b"IDAT", &deflate.finish());
    write_chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

/// Room for a row under each filter, after its filter type.
struct Filters([Vec<u8>; 5]);

impl Filters {
    fn new(bytes: usize) -> Self {
        Self([0, 1, 2, 3, 4].map(|filter| {
            let mut row = vec![0; bytes + 1];
            row[0] = filter;
            row
        }))
    }

    /// `row` under the filter that leaves the least to pack, as section
    /// 12.7 suggests: the smallest sum of absolute differences.
    fn best<const N: usize>(&mut self, row: &[u8], above: &[u8]) -> &[u8] {
        let [none, sub, up, average, paeth_row] = &mut self.0;
        none[1..].copy_from_slice(row);
        let (first, later) = row.split_at(N);
        let (above_first, above_later) = above.split_at(N);
        let first = first.iter().zip(above_first).enumerate();
        for (at, (&byte, &above)) in first {
            sub[1 + at] = byte;
            up[1 + at] = byte.wrapping_sub(above);
            average[1 + at] = byte.wrapping_sub(above / 2);
            paeth_row[1 + at] = byte.wrapping_sub(above);
        }
        // One filter at a time: each loop is then a simple one.
        let count = later.len();
        let (left, corner) = (&row[..count], &above[..count]);
        let (later, above) = (&later[..count], &above_later[..count]);
        for (out, (&byte, &left)) in sub[1 + N..].iter_mut().zip(later.iter().zip(left)) {
            *out = byte.wrapping_sub(left);
        }
        for (out, (&byte, &above)) in up[1 + N..].iter_mut().zip(later.iter().zip(above)) {
            *out = byte.wrapping_sub(above);
        }
        let out = &mut average[1 + N..][..count];
        for at in 0..count {
            out[at] = later[at].wrapping_sub(u8::midpoint(left[at], above[at]));
        }
        let out = &mut paeth_row[1 + N..][..count];
        for at in 0..count {
            out[at] = later[at].wrapping_sub(paeth(left[at], above[at], corner[at]));
        }
        let cost = |row: &Vec<u8>| -> u64 {
            let sums = row[1..].chunks(1 << 16);
            sums.map(|part| {
                let sum = part
                    .iter()
                    .map(|&byte| u32::from(byte.cast_signed().unsigned_abs()));
                u64::from(sum.sum::<u32>())
            })
            .sum()
        };
        let best = self.0.iter().min_by_key(|row| cost(row));
        best.expect("there are five filters")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1×1 APNG: frames of straight RGBA with blend and dispose ops.
    fn apng(frames: &[([u8; 4], u8, u8)]) -> Vec<u8> {
        let mut out = SIGNATURE.to_vec();
        write_chunk(&mut out, b"IHDR", &[0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0]);
        let mut control = (frames.len() as u32).to_be_bytes().to_vec();
        control.extend_from_slice(&2u32.to_be_bytes());
        write_chunk(&mut out, b"acTL", &control);
        let mut sequence = 0u32;
        for (index, (rgba, blend, dispose)) in frames.iter().enumerate() {
            let mut control = sequence.to_be_bytes().to_vec();
            sequence += 1;
            for number in [1u32, 1, 0, 0] {
                control.extend_from_slice(&number.to_be_bytes());
            }
            control.extend_from_slice(&[0, 1, 0, 20, *dispose, *blend]);
            write_chunk(&mut out, b"fcTL", &control);
            let mut deflate = Deflate::zlib();
            deflate.write(&[0]);
            deflate.write(rgba);
            let packed = deflate.finish();
            if index == 0 {
                write_chunk(&mut out, b"IDAT", &packed);
            } else {
                let mut content = sequence.to_be_bytes().to_vec();
                sequence += 1;
                content.extend_from_slice(&packed);
                write_chunk(&mut out, b"fdAT", &content);
            }
        }
        write_chunk(&mut out, b"IEND", &[]);
        out
    }

    #[test]
    fn apng_frames_blend_over_and_dispose() {
        const SOURCE: u8 = 0;
        const OVER: u8 = 1;
        let data = apng(&[
            ([255, 0, 0, 128], SOURCE, 0),
            ([0, 0, 255, 128], OVER, 2),
            ([0, 255, 0, 255], OVER, 1),
            ([0, 0, 0, 0], OVER, 0),
        ]);
        let (frames, loops) = decode(&data, 16, false).unwrap();
        assert_eq!(loops, 2);
        let pixels: Vec<u32> = frames.iter().map(|f| f.image.pixels[0]).collect();
        // Red at half alpha; blue over it (Porter-Duff); back to red (the
        // blue frame disposed to previous) under opaque green; then
        // nothing over a cleared canvas.
        assert_eq!(pixels, [0x8080_0000, 0xc040_0080, 0xff00_ff00, 0x0000_0000]);
        assert_eq!(frames[0].delay, Duration::from_millis(50));
        // Too long for the pixel budget: the first frame alone.
        assert_eq!(decode(&data, 2, false).unwrap().0.len(), 1);
    }

    /// Opaque pictures and those with alpha come back as they were, to
    /// what 8-bit straight alpha can hold.
    #[test]
    fn encoded_pictures_decode_to_the_same_pixels() {
        let (width, height) = (37, 23);
        let opaque: Vec<u32> = (0..width * height)
            .map(|i: u32| 0xff00_0000 | i.wrapping_mul(2_654_435_761) >> 8)
            .collect();
        let mut clear = opaque.clone();
        clear[5] = 0;
        clear[6] = 0x8040_0020;
        for pixels in [opaque, clear] {
            let png = encode_png(width, height, &pixels).unwrap();
            let image = decode_png(png.as_slice()).unwrap();
            assert_eq!((image.width, image.height), (width, height));
            assert_eq!(image.pixels, pixels);
        }
    }
}
