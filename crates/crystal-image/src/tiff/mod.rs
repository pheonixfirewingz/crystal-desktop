//! Crystal's own TIFF decoder, from the TIFF 6.0 specification: strips and
//! tiles, every compression it defines but the first kind of JPEG, and
//! Deflate and the later kind of JPEG, which came after it. The first
//! picture of a file is taken.

mod fax;

use crate::deflate::Inflate;
use crate::{ArgbImage, premultiply};
use fax::Coding;
use std::io;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}

/// Samples per pixel at most: colours, alpha, and some more.
const MAX_SAMPLES: usize = 16;

/// Whether a file starting with `head` is a TIFF.
pub(crate) fn is_tiff(head: &[u8]) -> bool {
    head.starts_with(b"II\x2a\0") || head.starts_with(b"MM\0\x2a")
}

/// Fields of the first image file directory.
struct Fields<'a> {
    data: &'a [u8],
    little: bool,
    entries: &'a [[u8; 12]],
}

impl<'a> Fields<'a> {
    fn read(data: &'a [u8]) -> io::Result<Self> {
        if !is_tiff(data) {
            return Err(invalid("not a TIFF file"));
        }
        let mut fields = Self {
            data,
            little: data[0] == b'I',
            entries: &[],
        };
        let directory = data
            .get(4..8)
            .and_then(|offset| data.get(fields.long(offset) as usize..))
            .and_then(|directory| {
                let (count, entries) = directory.split_at_checked(2)?;
                let count = usize::from(fields.short(count));
                Some((count, entries.as_chunks::<12>().0))
            });
        let (count, entries) = directory.ok_or_else(|| invalid("the TIFF file ends early"))?;
        fields.entries = &entries[..count.min(entries.len())];
        Ok(fields)
    }

    fn short(&self, bytes: &[u8]) -> u16 {
        let bytes = [bytes[0], bytes[1]];
        if self.little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        }
    }

    fn long(&self, bytes: &[u8]) -> u32 {
        let bytes = [bytes[0], bytes[1], bytes[2], bytes[3]];
        if self.little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    }

    /// A field's type and its bytes.
    fn raw(&self, tag: u16) -> Option<(u16, &'a [u8])> {
        let entry = self.entries.iter().find(|e| self.short(&e[..]) == tag)?;
        let kind = self.short(&entry[2..]);
        let size = match kind {
            1 | 2 | 6 | 7 => 1,
            3 | 8 => 2,
            4 | 9 => 4,
            5 | 10 => 8,
            _ => return None,
        };
        let length = (self.long(&entry[4..]) as usize).checked_mul(size)?;
        // Values of up to four bytes stand in place of their offset.
        let bytes = if length <= 4 {
            &entry[8..8 + length]
        } else {
            let offset = self.long(&entry[8..]) as usize;
            self.data.get(offset..offset.checked_add(length)?)?
        };
        Some((kind, bytes))
    }

    /// A field's whole numbers; none if it is missing.
    fn numbers(&self, tag: u16) -> Vec<u32> {
        match self.raw(tag) {
            Some((1, bytes)) => bytes.iter().copied().map(u32::from).collect(),
            Some((3, bytes)) => {
                let shorts = bytes.chunks_exact(2);
                shorts.map(|bytes| u32::from(self.short(bytes))).collect()
            }
            Some((4, bytes)) => bytes.chunks_exact(4).map(|b| self.long(b)).collect(),
            _ => Vec::new(),
        }
    }

    fn number(&self, tag: u16) -> Option<u32> {
        self.numbers(tag).first().copied()
    }

    fn rationals<const N: usize>(&self, tag: u16) -> Option<[f32; N]> {
        let (5, bytes) = self.raw(tag)? else {
            return None;
        };
        let mut values = [0.0; N];
        let pairs = bytes.as_chunks::<8>().0;
        if pairs.len() < N {
            return None;
        }
        for (value, pair) in values.iter_mut().zip(pairs) {
            let below = self.long(&pair[4..]);
            if below == 0 {
                return None;
            }
            *value = self.long(pair) as f32 / below as f32;
        }
        Some(values)
    }
}

/// The width and height of a TIFF picture, without decoding it.
pub(crate) fn size(data: &[u8]) -> Option<(u32, u32)> {
    let fields = Fields::read(data).ok()?;
    Some((fields.number(256)?, fields.number(257)?))
}

/// What the samples mean.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Color {
    WhiteIsZero,
    BlackIsZero,
    Rgb,
    Palette,
    Cmyk,
    YCbCr,
    Lab,
}

/// Which sample is the opacity, if any.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Alpha {
    None,
    /// The colours are already multiplied by it.
    Associated(usize),
    Unassociated(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Compression {
    None,
    Fax(Coding),
    Lzw,
    Jpeg,
    Deflate,
    PackBits,
}

/// How a picture is stored.
struct Layout<'a> {
    width: usize,
    height: usize,
    compression: Compression,
    color: Color,
    alpha: Alpha,
    bits: usize,
    samples: usize,
    /// Samples together in one strip or tile: all, or one if each has its
    /// own.
    together: usize,
    differenced: bool,
    reversed: bool,
    little: bool,
    /// Pixels of a strip or tile.
    piece: (usize, usize),
    tiled: bool,
    offsets: Vec<u32>,
    lengths: Vec<u32>,
    /// Chrominance samples stand for this many pixels across and down.
    subsampling: (usize, usize),
    palette: Vec<u32>,
    luma: [f32; 3],
    reference: [f32; 6],
    jpeg_tables: &'a [u8],
}

impl<'a> Layout<'a> {
    fn read(fields: &Fields<'a>, max_pixels: usize) -> io::Result<Self> {
        let number = |tag, default| fields.number(tag).unwrap_or(default) as usize;
        let (width, height) = (number(256, 0), number(257, 0));
        if width == 0 || height == 0 {
            return Err(invalid("the TIFF picture has no pixels"));
        }
        if width.saturating_mul(height) > max_pixels {
            return Err(unsupported("the TIFF picture is too large"));
        }
        let samples = number(277, 1);
        if !(1..=MAX_SAMPLES).contains(&samples) {
            return Err(unsupported("the TIFF picture has too many samples"));
        }
        let depths = fields.numbers(258);
        let bits = depths.first().map_or(1, |&bits| bits as usize);
        if !(1..=16).contains(&bits) || depths.iter().any(|&other| other as usize != bits) {
            return Err(unsupported("the TIFF sample size is not supported"));
        }
        if fields
            .numbers(339)
            .iter()
            .any(|&format| format != 1 && format != 4)
        {
            return Err(unsupported("the TIFF sample format is not supported"));
        }
        let compression = match number(259, 1) {
            1 => Compression::None,
            2 => Compression::Fax(Coding::ModifiedHuffman),
            3 => {
                let options = number(292, 0);
                if options & 2 != 0 {
                    return Err(unsupported("uncompressed TIFF fax data is not supported"));
                }
                let two_dimensional = options & 1 != 0;
                Compression::Fax(Coding::Group3 { two_dimensional })
            }
            4 => Compression::Fax(Coding::Group4),
            5 => Compression::Lzw,
            7 => Compression::Jpeg,
            8 | 32946 => Compression::Deflate,
            32773 => Compression::PackBits,
            _ => return Err(unsupported("the TIFF compression is not supported")),
        };
        let (color, colors) = match number(262, 1) {
            0 => (Color::WhiteIsZero, 1),
            1 => (Color::BlackIsZero, 1),
            2 => (Color::Rgb, 3),
            3 => (Color::Palette, 1),
            5 => (Color::Cmyk, 4),
            6 => (Color::YCbCr, 3),
            8 if samples < 3 => (Color::BlackIsZero, 1),
            8 => (Color::Lab, 3),
            _ => return Err(unsupported("the TIFF colours are not supported")),
        };
        if samples < colors {
            return Err(invalid("the TIFF picture has too few samples"));
        }
        if matches!(compression, Compression::Fax(_)) && (bits, samples) != (1, 1) {
            return Err(invalid("a TIFF fax picture has more than one bit"));
        }
        // The opacity may stand behind samples of another kind.
        let alpha = (fields.numbers(338).iter().zip(colors..samples))
            .find_map(|(kind, at)| match kind {
                1 => Some(Alpha::Associated(at)),
                2 => Some(Alpha::Unassociated(at)),
                _ => None,
            })
            .unwrap_or(Alpha::None);
        let together = if number(284, 1) == 2 { 1 } else { samples };
        let subsampled = color == Color::YCbCr && compression != Compression::Jpeg;
        let subsampling = if subsampled {
            let factors = fields.numbers(530);
            let factor = |at: usize| factors.get(at).copied().unwrap_or(2) as usize;
            (factor(0), factor(1))
        } else {
            (1, 1)
        };
        if ![1, 2, 4].contains(&subsampling.0) || ![1, 2, 4].contains(&subsampling.1) {
            return Err(invalid("the TIFF subsampling is not valid"));
        }
        if subsampling != (1, 1) && (bits != 8 || samples != 3 || together != 3) {
            return Err(unsupported("the TIFF subsampling is not supported"));
        }
        let differenced = match number(317, 1) {
            1 => false,
            _ if !matches!(compression, Compression::Lzw | Compression::Deflate) => false,
            2 if bits == 8 || bits == 16 => true,
            _ => return Err(unsupported("the TIFF predictor is not supported")),
        };
        let tiled = fields.number(322).is_some();
        let (piece, offsets, lengths) = if tiled {
            let size = (number(322, 0), number(323, 0));
            (size, fields.numbers(324), fields.numbers(325))
        } else {
            let rows = number(278, u32::MAX).min(height);
            ((width, rows), fields.numbers(273), fields.numbers(279))
        };
        // A small picture may still lie in a large tile.
        let largest = max_pixels.max(1 << 20);
        if piece.0 == 0 || piece.1 == 0 || piece.0.saturating_mul(piece.1) > largest {
            return Err(invalid("the TIFF picture is cut into bad pieces"));
        }
        let mut palette = Vec::new();
        if color == Color::Palette {
            let count = 1 << bits;
            let map = fields.numbers(320);
            if map.len() < 3 * count {
                return Err(invalid("the TIFF palette is missing"));
            }
            // Writers scale 8 bits to 16 by 256 or by 257: the high byte is
            // right for both. Some store 8-bit colours as they are.
            let narrow = map.iter().all(|&value| value < 256);
            let byte = |value: u32| (if narrow { value } else { value >> 8 }) as u8;
            palette = (0..count)
                .map(|at| {
                    let [r, g, b] = [0, 1, 2].map(|plane| byte(map[plane * count + at]));
                    premultiply(r, g, b, 255)
                })
                .collect();
        }
        Ok(Self {
            width,
            height,
            compression,
            color,
            alpha,
            bits,
            samples,
            together,
            differenced,
            reversed: number(266, 1) == 2,
            little: fields.little,
            piece,
            tiled,
            offsets,
            lengths,
            subsampling,
            palette,
            luma: fields.rationals(529).unwrap_or([0.299, 0.587, 0.114]),
            reference: fields
                .rationals(532)
                .unwrap_or([0.0, 255.0, 128.0, 255.0, 128.0, 255.0]),
            jpeg_tables: fields.raw(347).map_or(&[], |(_, bytes)| bytes),
        })
    }

    /// Bytes from one row of a piece to the next (or, with subsampled
    /// colours, from one row of blocks).
    fn stride(&self) -> usize {
        let (across, down) = self.subsampling;
        if self.subsampling == (1, 1) {
            (self.piece.0 * self.together * self.bits).div_ceil(8)
        } else {
            self.piece.0.div_ceil(across) * (across * down + 2)
        }
    }

    /// The unpacked bytes of piece `index`, which has `rows` rows.
    fn unpack(&self, data: &[u8], index: usize, rows: usize) -> io::Result<Vec<u8>> {
        let short = || invalid("the TIFF file ends early");
        let stored = self.stored(data, index)?;
        let mut reversed = Vec::new();
        let stored = if self.reversed {
            reversed.extend(stored.iter().map(|byte| byte.reverse_bits()));
            &reversed
        } else {
            stored
        };
        let stride = self.stride();
        let length = stride * rows.div_ceil(self.subsampling.1);
        let mut out = match self.compression {
            Compression::None => stored.get(..length).ok_or_else(short)?.to_vec(),
            Compression::Fax(coding) => fax::decode(stored, coding, self.piece.0, rows)?,
            Compression::Lzw => lzw(stored, length)?,
            Compression::PackBits => pack_bits(stored, length)?,
            Compression::Deflate => {
                let mut inflate = Inflate::zlib(vec![stored])?;
                let mut out = vec![0; length];
                inflate.read_exact(&mut out)?;
                out
            }
            Compression::Jpeg => return Err(invalid("a JPEG piece has no samples")),
        };
        if out.len() < length {
            return Err(short());
        }
        if self.differenced {
            for row in out.chunks_exact_mut(stride) {
                self.undo_differences(row);
            }
        }
        Ok(out)
    }

    fn stored<'d>(&self, data: &'d [u8], index: usize) -> io::Result<&'d [u8]> {
        let missing = || invalid("part of the TIFF picture is missing");
        let start = *self.offsets.get(index).ok_or_else(missing)? as usize;
        let rest = data.get(start..).ok_or_else(missing)?;
        // Early writers left the lengths out.
        let length = self.lengths.get(index).copied().unwrap_or(u32::MAX);
        Ok(&rest[..rest.len().min(length as usize)])
    }

    /// Section 14: each sample was stored as its difference to the one to
    /// its left.
    fn undo_differences(&self, row: &mut [u8]) {
        let apart = self.together * self.bits / 8;
        if self.bits == 8 {
            for at in apart..row.len() {
                row[at] = row[at].wrapping_add(row[at - apart]);
            }
            return;
        }
        for at in (apart..row.len().saturating_sub(1)).step_by(2) {
            let read = |row: &[u8], at: usize| {
                let bytes = [row[at], row[at + 1]];
                if self.little {
                    u16::from_le_bytes(bytes)
                } else {
                    u16::from_be_bytes(bytes)
                }
            };
            let sum = read(row, at).wrapping_add(read(row, at - apart));
            let bytes = if self.little {
                sum.to_le_bytes()
            } else {
                sum.to_be_bytes()
            };
            row[at..at + 2].copy_from_slice(&bytes);
        }
    }

    /// Spreads the samples of a stored row out, every `apart`th.
    fn samples(&self, row: &[u8], out: &mut [u16], apart: usize) {
        let out = out.iter_mut().step_by(apart);
        match self.bits {
            8 => {
                for (sample, &byte) in out.zip(row) {
                    *sample = u16::from(byte);
                }
            }
            16 => {
                for (sample, &bytes) in out.zip(row.as_chunks::<2>().0) {
                    *sample = if self.little {
                        u16::from_le_bytes(bytes)
                    } else {
                        u16::from_be_bytes(bytes)
                    };
                }
            }
            bits => {
                for (at, sample) in out.enumerate() {
                    // At most 15 bits lie in at most 3 bytes.
                    let start = at * bits;
                    let byte = |at: usize| u32::from(row.get(at).copied().unwrap_or(0));
                    let first = start / 8;
                    let word = byte(first) << 16 | byte(first + 1) << 8 | byte(first + 2);
                    let word = word >> (24 - start % 8 - bits);
                    *sample = (word & ((1 << bits) - 1)) as u16;
                }
            }
        }
    }

    /// The colour of one pixel's samples.
    fn pixel(&self, samples: &[u16]) -> u32 {
        let most = (1u32 << self.bits) - 1;
        let byte = |at: usize| to_byte(u32::from(samples[at]), most);
        let rgb = match self.color {
            Color::WhiteIsZero => [255 - byte(0); 3],
            Color::BlackIsZero => [byte(0); 3],
            Color::Rgb => [byte(0), byte(1), byte(2)],
            Color::Palette => {
                let [_, r, g, b] = self.palette[usize::from(samples[0])].to_be_bytes();
                [r, g, b]
            }
            Color::Cmyk => {
                let black = 255 - u32::from(byte(3));
                let ink = |at: usize| (((255 - u32::from(byte(at))) * black + 127) / 255) as u8;
                [ink(0), ink(1), ink(2)]
            }
            Color::YCbCr => self.ycbcr([byte(0), byte(1), byte(2)]),
            Color::Lab => {
                // The last two are signed.
                let signed = |at: usize| {
                    let value = samples[at] << (16 - self.bits);
                    f32::from(value.cast_signed()) / 256.0
                };
                let lightness = f32::from(samples[0]) * 100.0 / most as f32;
                lab(lightness, signed(1), signed(2))
            }
        };
        let [r, g, b] = rgb;
        match self.alpha {
            Alpha::None => premultiply(r, g, b, 255),
            Alpha::Unassociated(at) => premultiply(r, g, b, byte(at)),
            Alpha::Associated(at) => {
                let alpha = byte(at);
                u32::from_be_bytes([alpha, r.min(alpha), g.min(alpha), b.min(alpha)])
            }
        }
    }

    /// Section 21: luminance and chrominance as red, green, and blue.
    fn ycbcr(&self, codes: [u8; 3]) -> [u8; 3] {
        let reference = &self.reference;
        let range = |at: usize, full: f32| {
            let (black, white) = (reference[at * 2], reference[at * 2 + 1]);
            let width = if white == black { 255.0 } else { white - black };
            (f32::from(codes[at]) - black) * full / width
        };
        let (y, cb, cr) = (range(0, 255.0), range(1, 127.0), range(2, 127.0));
        let [red, green, blue] = self.luma;
        let r = cr * (2.0 - 2.0 * red) + y;
        let b = cb * (2.0 - 2.0 * blue) + y;
        let g = (y - blue * b - red * r) / green;
        // The conversion takes care of values outside a byte.
        [r, g, b].map(|value| value.round() as u8)
    }
}

/// `value` of `most` as one of 255.
fn to_byte(value: u32, most: u32) -> u8 {
    ((value * 255 + most / 2) / most) as u8
}

/// CIE L*a*b* (relative to its white) as sRGB.
fn lab(lightness: f32, a: f32, b: f32) -> [u8; 3] {
    let y = (lightness + 16.0) / 116.0;
    let linear = |t: f32| {
        if t > 6.0 / 29.0 {
            t * t * t
        } else {
            (t - 4.0 / 29.0) * 108.0 / 841.0
        }
    };
    // The white of D65.
    let x = linear(y + a / 500.0) * 0.950_456;
    let z = linear(y - b / 200.0) * 1.089_058;
    let y = linear(y);
    [
        3.240_479 * x - 1.537_15 * y - 0.498_535 * z,
        -0.969_256 * x + 1.875_992 * y + 0.041_556 * z,
        0.055_648 * x - 0.204_043 * y + 1.057_311 * z,
    ]
    .map(|value| {
        let curved = if value <= 0.003_130_8 {
            value * 12.92
        } else {
            1.055 * value.powf(1.0 / 2.4) - 0.055
        };
        (curved * 255.0).round() as u8
    })
}

/// Section 9: runs of repeated and of literal bytes.
fn pack_bits(mut data: &[u8], length: usize) -> io::Result<Vec<u8>> {
    let short = || invalid("the TIFF file ends early");
    let mut out = Vec::with_capacity(length.min(data.len().saturating_mul(64)));
    while out.len() < length {
        let (&count, rest) = data.split_first().ok_or_else(short)?;
        data = rest;
        match count.cast_signed() {
            count @ 0.. => {
                let (literal, rest) = data
                    .split_at_checked(count as usize + 1)
                    .ok_or_else(short)?;
                out.extend_from_slice(literal);
                data = rest;
            }
            -128 => {}
            count => {
                let (&byte, rest) = data.split_first().ok_or_else(short)?;
                out.resize(out.len() + 1 + usize::from(count.unsigned_abs()), byte);
                data = rest;
            }
        }
    }
    Ok(out)
}

/// Section 13: codes of 9 to 12 bits, from the most significant.
fn lzw(data: &[u8], length: usize) -> io::Result<Vec<u8>> {
    const CLEAR: usize = 256;
    const END: usize = 257;
    // Every string in the table is a stretch of what has been written: the
    // one before it, and the byte after.
    let mut table = [(0u32, 0u32); 4096];
    let mut next = END + 1;
    let mut previous: Option<(usize, usize)> = None;
    let mut out: Vec<u8> = Vec::new();
    let (mut buffer, mut held) = (0u32, 0);
    let mut width = 9;
    let mut bytes = data.iter();
    while out.len() < length {
        while held < width {
            let byte = bytes.next();
            let byte = byte.ok_or_else(|| invalid("the TIFF file ends early"))?;
            buffer = buffer << 8 | u32::from(*byte);
            held += 8;
        }
        held -= width;
        let code = (buffer >> held) as usize & ((1 << width) - 1);
        match code {
            CLEAR => {
                (next, width, previous) = (END + 1, 9, None);
                continue;
            }
            END => break,
            _ => {}
        }
        let start = out.len();
        if code < CLEAR {
            out.push(code as u8);
        } else {
            let known = if code < next {
                let (from, count) = table[code];
                Some((from as usize, count as usize))
            } else if code == next {
                // The string about to be added: the last with its first
                // byte again.
                previous.map(|(from, count)| (from, count + 1))
            } else {
                None
            };
            let (from, count) = known.ok_or_else(|| invalid("the TIFF data is damaged"))?;
            // It may run into what it writes, by one byte.
            if from + count <= start {
                out.extend_from_within(from..from + count);
            } else {
                out.extend_from_within(from..start);
                let first = out[from];
                out.push(first);
            }
        }
        if let Some((from, count)) = previous
            && next < 4096
        {
            table[next] = (from as u32, count as u32 + 1);
            next += 1;
            // One code early, as the specification has it.
            if next + 1 >= 1 << width && width < 12 {
                width += 1;
            }
        }
        previous = Some((start, out.len() - start));
    }
    Ok(out)
}

/// Decodes the first picture of a TIFF file, and its orientation (1–8).
pub(crate) fn decode(data: &[u8], max_pixels: usize) -> io::Result<(ArgbImage, u8)> {
    let fields = Fields::read(data)?;
    let layout = Layout::read(&fields, max_pixels)?;
    let orientation = fields.number(274).unwrap_or(1) as u8;
    let (width, height) = (layout.width, layout.height);
    let (across, down) = layout.piece;
    let (columns, rows) = (width.div_ceil(across), height.div_ceil(down));
    let planes = layout.samples / layout.together;
    let count = columns.saturating_mul(rows);
    if layout.offsets.len() < count.saturating_mul(planes) {
        return Err(invalid("part of the TIFF picture is missing"));
    }
    let mut pixels = vec![0u32; width * height];
    let mut samples = vec![0u16; across * layout.samples];
    for index in 0..count {
        let (left, top) = (index % columns * across, index / columns * down);
        // Tiles are stored whole, a last strip only as far as it goes.
        let stored_rows = if layout.tiled {
            down
        } else {
            down.min(height - top)
        };
        let shown = (across.min(width - left), down.min(height - top));
        let mut lines = pixels[top * width..(top + shown.1) * width]
            .chunks_exact_mut(width)
            .map(|line| &mut line[left..left + shown.0]);
        if layout.compression == Compression::Jpeg {
            let image = jpeg_piece(&layout, data, index)?;
            if (image.width as usize) < shown.0 || (image.height as usize) < shown.1 {
                return Err(invalid("a JPEG piece of the TIFF picture is too small"));
            }
            for (line, row) in lines.zip(image.pixels.chunks_exact(image.width as usize)) {
                line.copy_from_slice(&row[..shown.0]);
            }
            continue;
        }
        let stride = layout.stride();
        if layout.subsampling != (1, 1) {
            let (wide, high) = layout.subsampling;
            let bytes = layout.unpack(data, index, stored_rows)?;
            for blocks in bytes.chunks_exact(stride) {
                for y in 0..high {
                    let Some(line) = lines.next() else { break };
                    for (pixels, block) in line
                        .chunks_mut(wide)
                        .zip(blocks.chunks_exact(wide * high + 2))
                    {
                        let (cb, cr) = (block[wide * high], block[wide * high + 1]);
                        for (pixel, &luma) in pixels.iter_mut().zip(&block[y * wide..]) {
                            let [r, g, b] = layout.ycbcr([luma, cb, cr]);
                            *pixel = premultiply(r, g, b, 255);
                        }
                    }
                }
            }
            continue;
        }
        let pieces = (0..planes)
            .map(|plane| layout.unpack(data, plane * count + index, stored_rows))
            .collect::<io::Result<Vec<_>>>()?;
        for (y, line) in lines.enumerate() {
            for (plane, bytes) in pieces.iter().enumerate() {
                let row = &bytes[y * stride..(y + 1) * stride];
                layout.samples(row, &mut samples[plane..], planes);
            }
            for (pixel, samples) in line.iter_mut().zip(samples.chunks_exact(layout.samples)) {
                *pixel = layout.pixel(samples);
            }
        }
    }
    let image = ArgbImage {
        width: width as u32,
        height: height as u32,
        pixels,
    };
    Ok((image, orientation))
}

/// Decodes a piece stored as a JPEG file, whose tables may be shared with
/// the others (TIFF Technical Note 2).
fn jpeg_piece(layout: &Layout<'_>, data: &[u8], index: usize) -> io::Result<ArgbImage> {
    let stored = layout.stored(data, index)?;
    let body = stored
        .strip_prefix(&[0xff, 0xd8])
        .ok_or_else(|| invalid("a JPEG piece of the TIFF picture is damaged"))?;
    // The TIFF says what the components are: so does an Adobe marker.
    let transform = match (layout.color, layout.samples) {
        (Color::YCbCr, 3) => 1,
        (Color::Rgb, 3) | (Color::BlackIsZero | Color::WhiteIsZero, 1) => 0,
        _ => return Err(unsupported("the TIFF colours are not supported as JPEG")),
    };
    if layout.together != layout.samples || layout.bits != 8 {
        return Err(unsupported(
            "the TIFF picture's JPEG layout is not supported",
        ));
    }
    let mut file = b"\xff\xd8\xff\xee\0\x0eAdobe\0\x64\0\0\0\0".to_vec();
    file.push(transform);
    let tables = layout.jpeg_tables;
    if let Some(tables) = tables.strip_prefix(&[0xff, 0xd8]) {
        file.extend_from_slice(tables.strip_suffix(&[0xff, 0xd9]).unwrap_or(tables));
    }
    file.extend_from_slice(body);
    let mut image = crate::jpeg::decode_jpeg(&file, layout.piece.0 * layout.piece.1)?.image;
    if layout.color == Color::WhiteIsZero {
        for pixel in &mut image.pixels {
            *pixel ^= 0x00ff_ffff;
        }
    }
    Ok(image)
}
