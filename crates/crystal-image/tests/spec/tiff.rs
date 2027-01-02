//! TIFF 6.0, with Deflate (compressions 8 and 32946) and JPEG (7), which came
//! after it. Section numbers are those of the specification.

use std::collections::BTreeMap;

use crystal_image::{Orientation, decode_picture, picture_size};

use crate::common::*;
use crate::fax::{MsbWriter, group3, group4, huffman};
use crate::png_apng::zlib;

const WIDTH: u16 = 256;
const LENGTH: u16 = 257;
const BITS: u16 = 258;
const COMPRESSION: u16 = 259;
const PHOTOMETRIC: u16 = 262;
const FILL_ORDER: u16 = 266;
const STRIP_OFFSETS: u16 = 273;
const ORIENTATION: u16 = 274;
const SAMPLES: u16 = 277;
const ROWS_PER_STRIP: u16 = 278;
const STRIP_COUNTS: u16 = 279;
const PLANAR: u16 = 284;
const T4_OPTIONS: u16 = 292;
const T6_OPTIONS: u16 = 293;
const PREDICTOR: u16 = 317;
const COLOR_MAP: u16 = 320;
const TILE_WIDTH: u16 = 322;
const TILE_LENGTH: u16 = 323;
const TILE_OFFSETS: u16 = 324;
const TILE_COUNTS: u16 = 325;
const EXTRA_SAMPLES: u16 = 338;
const SAMPLE_FORMAT: u16 = 339;
const YCBCR_COEFFICIENTS: u16 = 529;
const YCBCR_SUBSAMPLING: u16 = 530;
const YCBCR_POSITIONING: u16 = 531;
const REFERENCE_BLACK_WHITE: u16 = 532;

const WHITE_IS_ZERO: u16 = 0;
const BLACK_IS_ZERO: u16 = 1;
const RGB: u16 = 2;
const PALETTE: u16 = 3;
const CMYK: u16 = 5;
const YCBCR: u16 = 6;
const LAB: u16 = 8;

/// Section 2, "Types".
#[derive(Clone)]
enum Value {
    Byte(Vec<u8>),
    Ascii(&'static str),
    Short(Vec<u16>),
    Long(Vec<u32>),
    Rational(Vec<(u32, u32)>),
}

fn short(value: u16) -> Value {
    Value::Short(vec![value])
}

type Tags = BTreeMap<u16, Value>;

/// Numbers in the byte order of the file.
#[derive(Clone, Copy)]
struct Order {
    big: bool,
}

impl Order {
    fn u16(self, value: u16) -> [u8; 2] {
        if self.big {
            value.to_be_bytes()
        } else {
            value.to_le_bytes()
        }
    }

    fn u32(self, value: u32) -> [u8; 4] {
        if self.big {
            value.to_be_bytes()
        } else {
            value.to_le_bytes()
        }
    }

    /// Type, count and bytes.
    fn field(self, value: &Value) -> (u16, u32, Vec<u8>) {
        match value {
            Value::Byte(v) => (1, v.len() as u32, v.clone()),
            Value::Ascii(v) => (2, v.len() as u32, v.as_bytes().to_vec()),
            Value::Short(v) => (
                3,
                v.len() as u32,
                v.iter().flat_map(|&v| self.u16(v)).collect(),
            ),
            Value::Long(v) => (
                4,
                v.len() as u32,
                v.iter().flat_map(|&v| self.u32(v)).collect(),
            ),
            Value::Rational(v) => (
                5,
                v.len() as u32,
                v.iter()
                    .flat_map(|&(a, b)| [self.u32(a), self.u32(b)].concat())
                    .collect(),
            ),
        }
    }
}

/// One image: its fields and its strips or tiles.
struct Page {
    tags: Tags,
    segments: Vec<Vec<u8>>,
}

/// Sections 2 and 3: header, then for each page its image data, the values
/// that do not fit into the entries, and the IFD.
fn file(order: Order, pages: &[Page]) -> Vec<u8> {
    let mut out = if order.big { b"MM" } else { b"II" }.to_vec();
    out.extend(order.u16(42));
    let mut link = out.len();
    out.extend([0; 4]);
    for page in pages {
        let mut tags = page.tags.clone();
        let offsets: Vec<u32> = page
            .segments
            .iter()
            .map(|segment| {
                let at = out.len() as u32;
                out.extend(segment);
                at
            })
            .collect();
        let counts = page.segments.iter().map(|s| s.len() as u32).collect();
        let tiled = tags.contains_key(&TILE_WIDTH);
        let names = if tiled {
            (TILE_OFFSETS, TILE_COUNTS)
        } else {
            (STRIP_OFFSETS, STRIP_COUNTS)
        };
        tags.entry(names.0).or_insert(Value::Long(offsets));
        tags.entry(names.1).or_insert(Value::Long(counts));

        let mut entries = order.u16(tags.len() as u16).to_vec();
        for (&tag, value) in &tags {
            let (kind, count, mut bytes) = order.field(value);
            entries.extend(order.u16(tag));
            entries.extend(order.u16(kind));
            entries.extend(order.u32(count));
            if bytes.len() <= 4 {
                // "left-justified within the 4-byte Value Offset"
                bytes.resize(4, 0);
                entries.extend(bytes);
            } else {
                out.resize(out.len().next_multiple_of(2), 0);
                entries.extend(order.u32(out.len() as u32));
                out.extend(bytes);
            }
        }
        out.resize(out.len().next_multiple_of(2), 0);
        let at = order.u32(out.len() as u32);
        out[link..link + 4].copy_from_slice(&at);
        out.extend(entries);
        link = out.len();
        out.extend([0; 4]);
    }
    out
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Packing {
    None,
    PackBits,
    Lzw,
    Deflate(u16),
    Huffman,
    Group3 { k: Option<usize>, fill: bool },
    Group4,
}

#[derive(Clone, Copy, Debug)]
struct Layout {
    big: bool,
    rows_per_strip: u32,
    tile: Option<(u32, u32)>,
    planar: bool,
    predictor: bool,
    packing: Packing,
    /// FillOrder 2: the bits of every byte turned round.
    reversed: bool,
}

const PLAIN: Layout = Layout {
    big: false,
    rows_per_strip: u32::MAX,
    tile: None,
    planar: false,
    predictor: false,
    packing: Packing::None,
    reversed: false,
};

/// Samples as they are stored, before any packing.
#[derive(Clone)]
struct Raw {
    width: u32,
    height: u32,
    channels: usize,
    bits: u16,
    samples: Vec<u16>,
}

impl Raw {
    fn random(width: u32, height: u32, channels: usize, bits: u16, seed: u64) -> Self {
        let mut random = Random::new(seed);
        let count = (width * height) as usize * channels;
        Self {
            width,
            height,
            channels,
            bits,
            samples: (0..count)
                .map(|_| (random.next() & ((1 << bits) - 1)) as u16)
                .collect(),
        }
    }

    /// The nearest of 256 levels: the darkest is 0 and the lightest
    /// 2**BitsPerSample - 1 (PhotometricInterpretation 1 and 2).
    fn level(&self, sample: u16) -> u8 {
        let max = (1u32 << self.bits) - 1;
        ((u32::from(sample) * 510 + max) / (2 * max)) as u8
    }

    fn picture(&self, pixel: impl Fn(&[u16]) -> [u8; 4]) -> Rgba {
        Rgba::new(
            self.width,
            self.height,
            self.samples.chunks(self.channels).map(pixel).collect(),
        )
    }

    fn grey(&self) -> Rgba {
        self.picture(|s| {
            let v = self.level(s[0]);
            [v, v, v, 255]
        })
    }

    fn rgb(&self) -> Rgba {
        self.picture(|s| [self.level(s[0]), self.level(s[1]), self.level(s[2]), 255])
    }

    /// Rows of the area at `(left, top)`, which may stick out of the picture;
    /// padding is a pattern that must never be seen.
    fn rows(
        &self,
        (left, top, width, height): (u32, u32, u32, u32),
        channels: std::ops::Range<usize>,
        layout: &Layout,
    ) -> Vec<Vec<u8>> {
        let mask = ((1u32 << self.bits) - 1) as u16;
        let step = channels.len();
        let row = |y: u32| {
            let mut samples: Vec<u16> = (left..left + width)
                .flat_map(|x| {
                    let inside = x < self.width && y < self.height;
                    let at = (y * self.width + x) as usize * self.channels;
                    channels.clone().map(move |c| {
                        if inside {
                            self.samples[at + c]
                        } else {
                            0x5a5a ^ x as u16 & mask
                        }
                    })
                })
                .collect();
            if layout.predictor {
                for at in (step..samples.len()).rev() {
                    samples[at] = samples[at].wrapping_sub(samples[at - step]) & mask;
                }
            }
            if self.bits == 16 {
                let order = Order { big: layout.big };
                return samples.iter().flat_map(|&s| order.u16(s)).collect();
            }
            let mut out = MsbWriter::default();
            for sample in samples {
                out.number(u32::from(sample & mask), usize::from(self.bits));
            }
            out.bytes
        };
        (top..top + height).map(row).collect()
    }

    fn segments(&self, layout: &Layout) -> Vec<Vec<u8>> {
        let rows = layout.rows_per_strip.min(self.height);
        let (width, height) = layout.tile.unwrap_or((self.width, rows));
        let planes = if layout.planar { self.channels } else { 1 };
        let mut out = Vec::new();
        for plane in 0..planes {
            let channels = if layout.planar {
                plane..plane + 1
            } else {
                0..self.channels
            };
            for top in (0..self.height).step_by(height as usize) {
                for left in (0..self.width).step_by(width as usize) {
                    // Only tiles are padded; the last strip is short.
                    let height = if layout.tile.is_some() {
                        height
                    } else {
                        height.min(self.height - top)
                    };
                    let area = (left, top, width, height);
                    out.push(pack(
                        &self.rows(area, channels.clone(), layout),
                        width,
                        layout,
                    ));
                }
            }
        }
        out
    }

    fn page(&self, photometric: u16, layout: &Layout, more: &[(u16, Value)]) -> Page {
        let mut tags = Tags::from([
            (WIDTH, Value::Long(vec![self.width])),
            (LENGTH, short(self.height as u16)),
            (BITS, Value::Short(vec![self.bits; self.channels])),
            (PHOTOMETRIC, short(photometric)),
            (SAMPLES, short(self.channels as u16)),
        ]);
        let compression = match layout.packing {
            Packing::None => 1,
            Packing::Huffman => 2,
            Packing::Group3 { k, fill } => {
                let options = u32::from(k.is_some()) | u32::from(fill) << 2;
                tags.insert(T4_OPTIONS, Value::Long(vec![options]));
                3
            }
            Packing::Group4 => {
                tags.insert(T6_OPTIONS, Value::Long(vec![0]));
                4
            }
            Packing::Lzw => 5,
            Packing::Deflate(number) => number,
            Packing::PackBits => 32_773,
        };
        tags.insert(COMPRESSION, short(compression));
        if let Some((width, height)) = layout.tile {
            tags.insert(TILE_WIDTH, short(width as u16));
            tags.insert(TILE_LENGTH, Value::Long(vec![height]));
        } else if layout.rows_per_strip != u32::MAX {
            // Otherwise the default, 2**32 - 1, is one strip.
            tags.insert(ROWS_PER_STRIP, Value::Long(vec![layout.rows_per_strip]));
        }
        if layout.planar {
            tags.insert(PLANAR, short(2));
        }
        if layout.predictor {
            tags.insert(PREDICTOR, short(2));
        }
        if layout.reversed {
            tags.insert(FILL_ORDER, short(2));
        }
        tags.extend(more.iter().cloned());
        Page {
            tags,
            segments: self.segments(layout),
        }
    }

    fn file(&self, photometric: u16, layout: &Layout, more: &[(u16, Value)]) -> Vec<u8> {
        let order = Order { big: layout.big };
        file(order, &[self.page(photometric, layout, more)])
    }
}

fn pack(rows: &[Vec<u8>], width: u32, layout: &Layout) -> Vec<u8> {
    let bits = || -> Vec<Vec<bool>> {
        rows.iter()
            .map(|row| {
                (0..width as usize)
                    .map(|x| row[x / 8] >> (7 - x % 8) & 1 == 1)
                    .collect()
            })
            .collect()
    };
    let mut out = match layout.packing {
        Packing::None => rows.concat(),
        Packing::PackBits => rows.iter().flat_map(|row| pack_bits(row)).collect(),
        Packing::Lzw => lzw(&rows.concat(), 4094),
        Packing::Deflate(_) => zlib(&rows.concat()),
        Packing::Huffman => huffman(&bits()),
        Packing::Group3 { k, fill } => group3(&bits(), k, fill, false),
        Packing::Group4 => group4(&bits(), true),
    };
    if layout.reversed {
        out.iter_mut().for_each(|byte| *byte = byte.reverse_bits());
    }
    out
}

/// Section 9.
fn pack_bits(row: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < row.len() {
        let run = |at: usize| row[at..].iter().take_while(|&&b| b == row[at]).count();
        let same = run(at).min(128);
        if same > 1 {
            out.extend([(1 - same as i32) as u8, row[at]]);
            at += same;
        } else {
            let mut end = at + 1;
            while end < row.len() && end - at < 128 && run(end) < 3 {
                end += 1;
            }
            out.push((end - at - 1) as u8);
            out.extend(&row[at..end]);
            at = end;
        }
    }
    out
}

/// Section 13. `last` is the table entry after which the table is cleared;
/// the specification has 4094.
fn lzw(data: &[u8], last: usize) -> Vec<u8> {
    const CLEAR: u32 = 256;
    const END: u32 = 257;
    let mut out = MsbWriter::default();
    let mut table: BTreeMap<(u32, u8), u32> = BTreeMap::new();
    let mut next = 258;
    let bits = |next: usize| match next {
        ..512 => 9,
        512..1024 => 10,
        1024..2048 => 11,
        _ => 12,
    };
    out.number(CLEAR, 9);
    let mut prefix: Option<u32> = None;
    for &byte in data {
        let Some(code) = prefix else {
            prefix = Some(u32::from(byte));
            continue;
        };
        if let Some(&longer) = table.get(&(code, byte)) {
            prefix = Some(longer);
            continue;
        }
        out.number(code, bits(next));
        table.insert((code, byte), next as u32);
        next += 1;
        prefix = Some(u32::from(byte));
        if next > last {
            out.number(CLEAR, bits(next));
            table.clear();
            next = 258;
        }
    }
    if let Some(code) = prefix {
        out.number(code, bits(next));
        next += 1; // "it counts toward the decision about bumping"
    }
    out.number(END, bits(next));
    out.bytes
}

#[track_caller]
fn check(name: &str, bytes: &[u8], want: &Rgba, tolerance: u8) {
    assert_eq!(
        picture_size(bytes),
        Some((want.width, want.height)),
        "{name}"
    );
    check_still_within(&format!("tiff {name}"), bytes, want, tolerance);
}

/// For what TIFF 6.0 leaves to the reader: refused, or shown right.
#[track_caller]
fn check_if_read(name: &str, bytes: &[u8], want: &Rgba, tolerance: u8) {
    if let Ok(picture) = decode_picture(bytes, MAX_PIXELS) {
        assert_image(name, picture.image(), want, tolerance);
    }
}

fn wide(bits: u16) -> u8 {
    // 16 bits to 8 by rounding or by dropping the low byte.
    u8::from(bits == 16)
}

/// Strips of several heights, tiles, and both planar configurations.
fn layouts() -> Vec<Layout> {
    let mut out = Vec::new();
    for big in [false, true] {
        for planar in [false, true] {
            for rows_per_strip in [1, 7, 23, 100, u32::MAX] {
                out.push(Layout {
                    big,
                    planar,
                    rows_per_strip,
                    ..PLAIN
                });
            }
            for tile in [(16, 16), (32, 16), (48, 64)] {
                out.push(Layout {
                    big,
                    planar,
                    tile: Some(tile),
                    ..PLAIN
                });
            }
        }
    }
    out
}

#[test]
fn grey_of_every_depth() {
    // Sections 3 and 4 (bilevel, 4 and 8 bits), and 2 and 16 bits by the same
    // rules: "Each row begins on a byte boundary", bits from the top.
    for bits in [1, 2, 4, 8, 16] {
        for width in [1, 3, 7, 8, 9, 37] {
            let raw = Raw::random(width, 23, 1, bits, u64::from(width));
            let want = raw.grey();
            let mut inverted = want.clone();
            for pixel in &mut inverted.pixels {
                *pixel = [255 - pixel[0], 255 - pixel[0], 255 - pixel[0], 255];
            }
            for big in [false, true] {
                let layout = Layout {
                    big,
                    rows_per_strip: 10,
                    ..PLAIN
                };
                let name = format!("grey {bits} bits width {width} big {big}");
                let bytes = raw.file(BLACK_IS_ZERO, &layout, &[]);
                check(&name, &bytes, &want, wide(bits));
                let bytes = raw.file(WHITE_IS_ZERO, &layout, &[]);
                check(&format!("{name} inverted"), &bytes, &inverted, wide(bits));
            }
        }
    }
}

#[test]
fn unusual_depths() {
    // BitsPerSample may be any number (section 8), with rows packed without
    // gaps; no reader has to know them all.
    for bits in [3, 5, 6, 7, 10, 12, 14] {
        let raw = Raw::random(13, 9, 1, bits, 30);
        let bytes = raw.file(BLACK_IS_ZERO, &PLAIN, &[]);
        check_if_read(&format!("tiff {bits} bits"), &bytes, &raw.grey(), 1);
        let raw = Raw::random(13, 9, 3, bits, 31);
        let bytes = raw.file(RGB, &PLAIN, &[]);
        check_if_read(&format!("tiff rgb {bits} bits"), &bytes, &raw.rgb(), 1);
    }
}

#[test]
fn rgb_in_every_layout() {
    // Section 6; section 8, PlanarConfiguration; section 15.
    for bits in [8, 16, 4, 2] {
        let raw = Raw::random(37, 23, 3, bits, 32);
        for layout in layouts() {
            let name = format!("rgb {bits} bits {layout:?}");
            check(&name, &raw.file(RGB, &layout, &[]), &raw.rgb(), wide(bits));
        }
    }
}

#[test]
fn grey_in_every_layout() {
    for bits in [1, 4, 8, 16] {
        let raw = Raw::random(37, 23, 1, bits, 33);
        for layout in layouts() {
            let name = format!("grey {bits} bits {layout:?}");
            let bytes = raw.file(BLACK_IS_ZERO, &layout, &[]);
            check(&name, &bytes, &raw.grey(), wide(bits));
        }
    }
}

fn color_map(bits: u16) -> (Value, Vec<[u8; 4]>) {
    let mut random = Random::new(34);
    let table: Vec<[u8; 4]> = (0..1 << bits)
        .map(|_| [random.byte(), random.byte(), random.byte(), 255])
        .collect();
    // "all the Red values come first, followed by the Green values, then the
    // Blue values"; 65535 is the brightest, so 257 v stands for v.
    let map = (0..3)
        .flat_map(|c| table.iter().map(move |color| u16::from(color[c]) * 257))
        .collect();
    (Value::Short(map), table)
}

#[test]
fn palettes() {
    // Section 5.
    for bits in [1, 2, 4, 8] {
        let raw = Raw::random(29, 19, 1, bits, 35);
        let (map, table) = color_map(bits);
        let want = raw.picture(|s| table[usize::from(s[0])]);
        for layout in [
            PLAIN,
            Layout {
                big: true,
                rows_per_strip: 4,
                ..PLAIN
            },
            Layout {
                tile: Some((16, 16)),
                packing: Packing::Lzw,
                ..PLAIN
            },
        ] {
            let more = [(COLOR_MAP, map.clone())];
            let name = format!("palette {bits} bits {layout:?}");
            check(&name, &raw.file(PALETTE, &layout, &more), &want, 0);
        }
    }
}

#[test]
fn packings() {
    // Sections 9 and 13, and Deflate (a zlib stream; 32946 is its older
    // number). Runs and noise, in whole rows, strips and tiles.
    let packings = [
        Packing::PackBits,
        Packing::Lzw,
        Packing::Deflate(8),
        Packing::Deflate(32_946),
    ];
    for bits in [1, 4, 8, 16] {
        for (channels, photometric) in [(1, BLACK_IS_ZERO), (3, RGB)] {
            if channels == 3 && bits == 1 {
                continue;
            }
            let mut raw = Raw::random(200, 40, channels, bits, 36);
            // Runs of every kind of length in the upper half.
            for at in 1..raw.samples.len() / 2 {
                if at % 97 > 9 {
                    raw.samples[at] = raw.samples[at - 1];
                }
            }
            let want = if channels == 1 { raw.grey() } else { raw.rgb() };
            for packing in packings {
                for layout in layouts() {
                    if layout.rows_per_strip == 1 {
                        continue;
                    }
                    let layout = Layout { packing, ..layout };
                    let name = format!("{channels}x{bits} bits {layout:?}");
                    let bytes = raw.file(photometric, &layout, &[]);
                    check(&name, &bytes, &want, wide(bits));
                }
            }
        }
    }
}

#[test]
fn predictor() {
    // Section 14: differences between neighbouring samples of one component,
    // without overflow bits, for packed and for 16-bit samples too.
    for packing in [Packing::Lzw, Packing::Deflate(8), Packing::Deflate(32_946)] {
        for (bits, channels) in [
            (8, 1),
            (8, 3),
            (8, 4),
            (16, 1),
            (16, 3),
            (4, 1),
            (2, 1),
            (1, 1),
        ] {
            let raw = Raw::random(37, 23, channels, bits, 37);
            let (photometric, more, want) = match channels {
                1 => (BLACK_IS_ZERO, vec![], raw.grey()),
                3 => (RGB, vec![], raw.rgb()),
                _ => (RGB, vec![(EXTRA_SAMPLES, short(0))], raw.rgb()),
            };
            for layout in layouts() {
                let layout = Layout {
                    packing,
                    predictor: true,
                    ..layout
                };
                let name = format!("predictor {channels}x{bits} bits {layout:?}");
                let bytes = raw.file(photometric, &layout, &more);
                if bits < 8 {
                    // "Suppose we have 4-bit components": the section covers
                    // them, but no writer in use does it (libtiff has 8, 16,
                    // 32 and 64 bits only), so refusing them is accepted.
                    check_if_read(&name, &bytes, &want, 0);
                } else {
                    check(&name, &bytes, &want, wide(bits));
                }
            }
        }
    }
}

#[test]
fn lzw_by_hand() {
    // The example of section 13: 7 7 7 8 8 7 7 6 6 becomes
    // <7><258><8><8><258><6><6>.
    let mut stream = MsbWriter::default();
    for code in [256, 7, 258, 8, 8, 258, 6, 6, 257] {
        stream.number(code, 9);
    }
    let data = [7, 7, 7, 8, 8, 7, 7, 6, 6];
    assert_eq!(lzw(&data, 4094), stream.bytes);
    let raw = Raw {
        width: 9,
        height: 1,
        channels: 1,
        bits: 8,
        samples: data.map(u16::from).to_vec(),
    };
    let layout = Layout {
        packing: Packing::Lzw,
        ..PLAIN
    };
    check(
        "lzw example",
        &raw.file(BLACK_IS_ZERO, &layout, &[]),
        &raw.grey(),
        0,
    );
}

#[test]
fn lzw_tables() {
    // Clearing early, at the last moment, and strings up to thousands long.
    let noise = Raw::random(150, 200, 1, 8, 38);
    let mut flat = noise.clone();
    flat.samples.fill(77);
    let mut mixed = noise.clone();
    for at in 1..mixed.samples.len() {
        if at % 1013 > 5 {
            mixed.samples[at] = mixed.samples[at - 1];
        }
    }
    let layout = Layout {
        packing: Packing::Lzw,
        ..PLAIN
    };
    for (name, raw) in [("noise", noise), ("flat", flat), ("mixed", mixed)] {
        for last in [
            258, 300, 510, 511, 512, 1022, 1023, 1024, 2046, 2047, 2048, 4093, 4094,
        ] {
            let mut page = raw.page(BLACK_IS_ZERO, &layout, &[]);
            let rows = raw.rows((0, 0, raw.width, raw.height), 0..1, &layout);
            page.segments = vec![lzw(&rows.concat(), last)];
            let bytes = file(Order { big: false }, &[page]);
            let name = format!("lzw {name} cleared after {last}");
            check(&name, &bytes, &raw.grey(), 0);
        }
    }
}

#[test]
fn pack_bits_by_hand() {
    // Apple's example, which section 9 follows, with the no-operation -128
    // put in, then literal and repeat runs of 128.
    let example = [
        0xfe, 0xaa, 0x02, 0x80, 0x00, 0x2a, 0x80, 0xfd, 0xaa, 0x03, 0x80, 0x00, 0x2a, 0x22, 0xf7,
        0xaa,
    ];
    let mut want = vec![
        0xaa, 0xaa, 0xaa, 0x80, 0x00, 0x2a, 0xaa, 0xaa, 0xaa, 0xaa, 0x80, 0x00, 0x2a, 0x22,
    ];
    want.extend([0xaa; 10]);
    let mut second = vec![127u8];
    second.extend(0..128);
    let long: Vec<u8> = (0..128).chain([9; 128]).collect();
    second.extend([0x81, 9]);
    for (name, packed, bytes) in [("example", example.to_vec(), want), ("runs", second, long)] {
        let raw = Raw {
            width: bytes.len() as u32,
            height: 1,
            channels: 1,
            bits: 8,
            samples: bytes.iter().map(|&byte| u16::from(byte)).collect(),
        };
        let layout = Layout {
            packing: Packing::PackBits,
            ..PLAIN
        };
        let mut page = raw.page(BLACK_IS_ZERO, &layout, &[]);
        page.segments = vec![packed];
        let file = file(Order { big: true }, &[page]);
        check(&format!("packbits {name}"), &file, &raw.grey(), 0);
    }
}

/// Bilevel rows made of runs, each related to the row above often enough for
/// every mode of two-dimensional coding to appear.
fn runs(width: u32, height: u32, seed: u64) -> Raw {
    let mut random = Random::new(seed);
    let mut raw = Raw::random(width, height, 1, 1, seed);
    let width = width as usize;
    for y in 0..height as usize {
        let mut black = random.below(4) == 0;
        let mut x = 0;
        let related = y > 0 && random.below(5) > 0;
        while x < width {
            if related {
                // The row above, its edges moved a little, some runs dropped.
                let shift = random.below(9) as usize;
                let from = (y - 1) * width + (x + shift).saturating_sub(4).min(width - 1);
                black = raw.samples[from] == 1 && random.below(30) > 0;
            } else {
                black = !black;
            }
            let longest = if random.below(6) == 0 { 90 } else { 12 };
            let run = 1 + random.below(longest) as usize;
            for x in x..(x + run).min(width) {
                raw.samples[y * width + x] = u16::from(black);
            }
            x += run;
        }
    }
    raw
}

const FAX: [Packing; 7] = [
    Packing::Huffman,
    Packing::Group3 {
        k: None,
        fill: false,
    },
    Packing::Group3 {
        k: None,
        fill: true,
    },
    Packing::Group3 {
        k: Some(2),
        fill: false,
    },
    Packing::Group3 {
        k: Some(4),
        fill: false,
    },
    Packing::Group3 {
        k: Some(4),
        fill: true,
    },
    Packing::Group4,
];

fn inverted_bits(raw: &Raw) -> Rgba {
    raw.picture(|s| [[255, 255, 255, 255], [0, 0, 0, 255]][usize::from(s[0])])
}

#[test]
fn fax_compressions() {
    // Sections 10 and 11. "The CCITT white runs are to be interpreted as
    // white" with WhiteIsZero; BlackIsZero turns them round, and there the
    // stored 1 is white as well.
    for packing in FAX {
        for (width, height) in [(1, 5), (7, 4), (8, 8), (64, 9), (301, 80), (1728, 12)] {
            let raw = runs(width, height, 39 + u64::from(width));
            for (rows_per_strip, big, reversed) in [
                (u32::MAX, false, false),
                (4, true, false),
                (8, false, true),
                (u32::MAX, true, true),
            ] {
                let layout = Layout {
                    packing,
                    rows_per_strip,
                    big,
                    reversed,
                    ..PLAIN
                };
                let name = format!("{width}x{height} {layout:?}");
                let bytes = raw.file(WHITE_IS_ZERO, &layout, &[]);
                check(&name, &bytes, &inverted_bits(&raw), 0);
                let bytes = raw.file(BLACK_IS_ZERO, &layout, &[]);
                check(&format!("{name} inverted"), &bytes, &raw.grey(), 0);
            }
        }
    }
}

#[test]
fn fax_in_tiles() {
    // "Individually encode each segment ... as if each segment is a separate
    // raster-graphic image."
    for packing in FAX {
        let raw = runs(77, 50, 40);
        let layout = Layout {
            packing,
            tile: Some((32, 16)),
            ..PLAIN
        };
        let name = format!("fax tiles {packing:?}");
        check(
            &name,
            &raw.file(WHITE_IS_ZERO, &layout, &[]),
            &inverted_bits(&raw),
            0,
        );
    }
}

#[test]
fn every_fax_run_length() {
    // Tables 1/T.4 and 2/T.4: each terminating and each make-up code of both
    // colours, and runs of 2560 and more, which need several make-up codes.
    let lengths: Vec<u32> = (0..64)
        .chain((1..=40).map(|n| n * 64))
        .chain((1..=40).map(|n| n * 64 + n))
        .chain([2623, 2624, 5119, 5120, 5200])
        .collect();
    let width = 5300;
    let raw = Raw {
        width,
        height: 2 * lengths.len() as u32,
        channels: 1,
        bits: 1,
        samples: lengths
            .iter()
            .flat_map(|&length| {
                let white = (0..width).map(move |x| u16::from(x >= length));
                let black = (0..width).map(move |x| u16::from(x < length));
                white.chain(black)
            })
            .collect(),
    };
    for packing in FAX {
        let layout = Layout { packing, ..PLAIN };
        let bytes = raw.file(WHITE_IS_ZERO, &layout, &[]);
        let name = format!("fax run lengths {packing:?}");
        check(&name, &bytes, &inverted_bits(&raw), 0);
    }
}

#[test]
fn fax_endings() {
    // Section 11: readers should cope with a missing or doubled end, a return
    // to control, and bytes after them.
    let raw = runs(100, 30, 41);
    let rows: Vec<Vec<bool>> = raw
        .samples
        .chunks(100)
        .map(|row| row.iter().map(|&s| s == 1).collect())
        .collect();
    let streams = [
        ("group 4 no end", Packing::Group4, group4(&rows, false)),
        (
            "group 4 padded",
            Packing::Group4,
            [group4(&rows, true), vec![0; 9]].concat(),
        ),
        (
            "group 3 return to control",
            FAX[1],
            group3(&rows, None, false, true),
        ),
        (
            "group 3 return to control, 2D",
            FAX[4],
            group3(&rows, Some(4), false, true),
        ),
    ];
    for (name, packing, stream) in streams {
        let layout = Layout { packing, ..PLAIN };
        let mut page = raw.page(WHITE_IS_ZERO, &layout, &[]);
        page.segments = vec![stream];
        let bytes = file(Order { big: false }, &[page]);
        check(name, &bytes, &inverted_bits(&raw), 0);
    }
}

#[test]
fn bits_in_reverse_order() {
    // Section 8, FillOrder 2, on uncompressed bilevel data.
    let raw = Raw::random(37, 9, 1, 1, 42);
    let layout = Layout {
        reversed: true,
        ..PLAIN
    };
    check(
        "fill order 2",
        &raw.file(BLACK_IS_ZERO, &layout, &[]),
        &raw.grey(),
        0,
    );
}

#[test]
fn alpha() {
    // Section 8, ExtraSamples 2, and section 18: 1 has the colours multiplied
    // already. The pixels asked for are the same.
    for bits in [8, 16] {
        for (channels, photometric) in [(4usize, RGB), (2, BLACK_IS_ZERO)] {
            let mut pixels = noise(33, 21, 43);
            for (at, pixel) in pixels.pixels.iter_mut().enumerate() {
                if channels == 2 {
                    *pixel = [pixel[0], pixel[0], pixel[0], pixel[3]];
                }
                match at % 7 {
                    0 => pixel[3] = 0,
                    1 => pixel[3] = 255,
                    _ => {}
                }
            }
            let raw = |multiplied: bool| {
                let wide = |v: u8| u16::from(v) * if bits == 16 { 257 } else { 1 };
                let samples = pixels.pixels.iter().flat_map(|&pixel| {
                    let [a, r, g, b] = if multiplied {
                        premultiply(pixel).to_be_bytes()
                    } else {
                        [pixel[3], pixel[0], pixel[1], pixel[2]]
                    };
                    let all = [r, g, b, a];
                    all[4 - channels..]
                        .iter()
                        .map(move |&v| wide(v))
                        .collect::<Vec<_>>()
                });
                Raw {
                    width: 33,
                    height: 21,
                    channels,
                    bits,
                    samples: samples.collect(),
                }
            };
            for layout in layouts() {
                for (kind, multiplied) in [(1, true), (2, false)] {
                    let more = [(EXTRA_SAMPLES, short(kind))];
                    let bytes = raw(multiplied).file(photometric, &layout, &more);
                    let name = format!("alpha {kind} {channels}x{bits} bits {layout:?}");
                    check(&name, &bytes, &pixels, 0);
                }
                // 0 is "unspecified data", which says nothing about opacity.
                let mut opaque = pixels.clone();
                opaque.pixels.iter_mut().for_each(|pixel| pixel[3] = 255);
                let more = [(EXTRA_SAMPLES, short(0))];
                let bytes = raw(false).file(photometric, &layout, &more);
                let name = format!("alpha unspecified {channels}x{bits} bits {layout:?}");
                check(&name, &bytes, &opaque, 0);
            }
        }
    }
}

#[test]
fn several_extra_samples() {
    // "one value for each extra sample": the opacity may stand at either place.
    let raw = Raw::random(17, 11, 5, 8, 44);
    for planar in [false, true] {
        for (kinds, alpha) in [([0, 2], 4), ([2, 0], 3)] {
            let want = raw.picture(|s| {
                let v = |at: usize| s[at] as u8;
                [v(0), v(1), v(2), v(alpha)]
            });
            let more = [(EXTRA_SAMPLES, Value::Short(kinds.to_vec()))];
            let layout = Layout { planar, ..PLAIN };
            let name = format!("extra samples {kinds:?} planar {planar}");
            check(&name, &raw.file(RGB, &layout, &more), &want, 0);
        }
    }
}

#[test]
fn separated_colors() {
    // Section 16: 0 is no ink and 255 full ink. How inks mix is left open, so
    // these pixels have either no black, only black, or full black.
    let mut random = Random::new(45);
    let mut samples = Vec::new();
    let mut want = Vec::new();
    for at in 0..20 * 9 {
        let [c, m, y, k] = random.pixel();
        let (ink, color) = match at % 3 {
            0 => ([c, m, y, 0], [255 - c, 255 - m, 255 - y]),
            1 => ([0, 0, 0, k], [255 - k; 3]),
            _ => ([c, m, y, 255], [0; 3]),
        };
        samples.extend(ink.map(u16::from));
        want.push([color[0], color[1], color[2], 255]);
    }
    let raw = Raw {
        width: 20,
        height: 9,
        channels: 4,
        bits: 8,
        samples,
    };
    let want = Rgba::new(20, 9, want);
    for layout in layouts() {
        for packing in [Packing::None, Packing::Lzw, Packing::PackBits] {
            let layout = Layout { packing, ..layout };
            let name = format!("cmyk {layout:?}");
            check(&name, &raw.file(CMYK, &layout, &[]), &want, 1);
        }
    }
    let more = [(332, short(1)), (334, short(4))];
    check("cmyk ink set", &raw.file(CMYK, &PLAIN, &more), &want, 1);
}

/// Section 21: chunky data units of `across * down` luma samples and two of
/// chroma, which is the same all over the picture's left and right halves.
fn ycbcr_units(
    width: u32,
    height: u32,
    (across, down): (u32, u32),
    luma: impl Fn(u32, u32) -> u8,
    chroma: impl Fn(u32, u32) -> [u8; 2],
) -> Vec<u8> {
    let mut out = Vec::new();
    for top in (0..height).step_by(down as usize) {
        for left in (0..width).step_by(across as usize) {
            for y in top..top + down {
                out.extend((left..left + across).map(|x| luma(x, y)));
            }
            out.extend(chroma(left, top));
        }
    }
    out
}

fn ycbcr_tags(subsampling: (u32, u32)) -> Vec<(u16, Value)> {
    let pairs = [0, 255, 128, 255, 128, 255];
    vec![
        (
            YCBCR_SUBSAMPLING,
            Value::Short(vec![subsampling.0 as u16, subsampling.1 as u16]),
        ),
        (
            REFERENCE_BLACK_WHITE,
            Value::Rational(pairs.map(|v| (v, 1)).to_vec()),
        ),
    ]
}

/// Section 21's formulas, with chroma already centred on 0.
fn from_ycbcr(y: f64, cb: f64, cr: f64, [red, green, blue]: [f64; 3]) -> [u8; 4] {
    let r = cr * (2.0 - 2.0 * red) + y;
    let b = cb * (2.0 - 2.0 * blue) + y;
    let g = (y - blue * b - red * r) / green;
    [r, g, b, 255.0].map(|v| v.round().clamp(0.0, 255.0) as u8)
}

const REC_601: [f64; 3] = [0.299, 0.587, 0.114];

#[test]
fn ycbcr() {
    let raw = Raw::random(24, 16, 3, 8, 46);
    let value = |v: u16| f64::from(v);
    let want = raw.picture(|s| {
        from_ycbcr(
            value(s[0]),
            value(s[1]) - 128.0,
            value(s[2]) - 128.0,
            REC_601,
        )
    });
    // Without subsampling, chunky data are Y Cb Cr for each pixel, and planar
    // data are three equal planes.
    for layout in layouts() {
        let bytes = raw.file(YCBCR, &layout, &ycbcr_tags((1, 1)));
        check(&format!("ycbcr 1x1 {layout:?}"), &bytes, &want, 1);
    }
    // YCbCrCoefficients of Recommendation 709.
    let mut more = ycbcr_tags((1, 1));
    more.push((
        YCBCR_COEFFICIENTS,
        Value::Rational(vec![(2125, 10_000), (7154, 10_000), (721, 10_000)]),
    ));
    let rec_709 = [0.2125, 0.7154, 0.0721];
    let want = raw.picture(|s| {
        from_ycbcr(
            value(s[0]),
            value(s[1]) - 128.0,
            value(s[2]) - 128.0,
            rec_709,
        )
    });
    check("ycbcr rec 709", &raw.file(YCBCR, &PLAIN, &more), &want, 1);
}

#[test]
fn ycbcr_reference_black_and_white() {
    // Section 20: Y from 16..235 to 0..255, chroma from 128..240 to 0..127.
    let mut raw = Raw::random(24, 16, 3, 8, 47);
    for pixel in raw.samples.chunks_mut(3) {
        pixel[0] = 16 + pixel[0] % 220;
        pixel[1] = 16 + pixel[1] % 225;
        pixel[2] = 16 + pixel[2] % 225;
    }
    let want = raw.picture(|s| {
        let y = (f64::from(s[0]) - 16.0) * 255.0 / 219.0;
        let chroma = |v: u16| (f64::from(v) - 128.0) * 127.0 / 112.0;
        from_ycbcr(y, chroma(s[1]), chroma(s[2]), REC_601)
    });
    let pairs = [16, 235, 128, 240, 128, 240];
    let more = [
        (YCBCR_SUBSAMPLING, Value::Short(vec![1, 1])),
        (
            REFERENCE_BLACK_WHITE,
            Value::Rational(pairs.map(|v| (v, 1)).to_vec()),
        ),
    ];
    // CodingRange 127 or, as is common, 127.5: up to one step more.
    let bytes = raw.file(YCBCR, &PLAIN, &more);
    check("ycbcr reference range", &bytes, &want, 2);
}

#[test]
fn ycbcr_subsampling() {
    // Data units "of ChromaSubsampleVert rows of ChromaSubsampleHoriz
    // samples". Chroma is the same everywhere, as enlarging it is left open.
    let (width, height) = (32, 16);
    let luma = |x: u32, y: u32| (x * 7 + y * 13 + x * y) as u8;
    let want = Rgba::from_fn(width, height, |x, y| {
        from_ycbcr(f64::from(luma(x, y)), -28.0, 45.0, REC_601)
    });
    for subsampling in [(1, 1), (2, 1), (2, 2), (4, 1), (4, 2), (4, 4)] {
        for positioning in [1, 2] {
            for (big, rows) in [(false, 16), (true, 8), (false, 4)] {
                let units = |top: u32, rows: u32| {
                    ycbcr_units(
                        width,
                        rows,
                        subsampling,
                        |x, y| luma(x, top + y),
                        |_, _| [100, 173],
                    )
                };
                let raw = Raw {
                    width,
                    height,
                    channels: 3,
                    bits: 8,
                    samples: vec![0; (width * height * 3) as usize],
                };
                let mut more = ycbcr_tags(subsampling);
                more.push((YCBCR_POSITIONING, short(positioning)));
                more.push((ROWS_PER_STRIP, Value::Long(vec![rows])));
                let mut page = raw.page(YCBCR, &PLAIN, &more);
                page.segments = (0..height / rows)
                    .map(|at| units(at * rows, rows))
                    .collect();
                let bytes = file(Order { big }, &[page]);
                let name = format!("ycbcr {subsampling:?} position {positioning} rows {rows}");
                check(&name, &bytes, &want, 1);
            }
        }
    }
}

#[test]
fn ycbcr_chroma_lands_on_its_own_pixels() {
    // Four corners of different chroma; pixels away from the borders show
    // theirs, however chroma is enlarged. [2, 2] is the default.
    let (width, height) = (64, 32);
    let color = |x: u32, y: u32| {
        [[60, 200], [190, 90], [128, 30], [220, 210]][(x / 32 + y / 16 * 2) as usize]
    };
    let units = ycbcr_units(width, height, (2, 2), |_, _| 120, color);
    let raw = Raw {
        width,
        height,
        channels: 3,
        bits: 8,
        samples: vec![0; (width * height * 3) as usize],
    };
    let more: Vec<_> = ycbcr_tags((2, 2))
        .into_iter()
        .filter(|(tag, _)| *tag != YCBCR_SUBSAMPLING)
        .collect();
    let mut page = raw.page(YCBCR, &PLAIN, &more);
    page.segments = vec![units];
    let picture = decode("tiff ycbcr corners", &file(Order { big: false }, &[page]));
    for (x, y) in (0..width).flat_map(|x| (0..height).map(move |y| (x, y))) {
        if x.abs_diff(32) < 5 || y.abs_diff(16) < 5 {
            continue;
        }
        let [cb, cr] = color(x, y).map(|v| f64::from(v) - 128.0);
        let want = premultiply(from_ycbcr(120.0, cb, cr, REC_601)).to_be_bytes();
        let got = picture.image().pixels[(y * width + x) as usize].to_be_bytes();
        let near = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1);
        assert!(near, "at ({x}, {y}): expected {want:?}, got {got:?}");
    }
}

#[test]
fn lab_greys() {
    // Section 23. Colours need a conversion the section leaves open; greys
    // (a* = b* = 0) only the lightness: Y = ((L + 16) / 116)^3, in sRGB.
    let raw = Raw {
        width: 64,
        height: 4,
        channels: 3,
        bits: 8,
        samples: (0..256).flat_map(|l| [l, 0, 0]).collect(),
    };
    let want = raw.picture(|s| {
        let l = f64::from(s[0]) * 100.0 / 255.0;
        let f = (l + 16.0) / 116.0;
        let y = if l > 8.0 { f.powi(3) } else { l / 903.3 };
        let v = if y <= 0.003_130_8 {
            12.92 * y
        } else {
            1.055 * y.powf(1.0 / 2.4) - 0.055
        };
        let v = (v * 255.0).round() as u8;
        [v, v, v, 255]
    });
    check_if_read("tiff lab greys", &raw.file(LAB, &PLAIN, &[]), &want, 2);
}

#[test]
fn defaults() {
    // Section 8: without the fields, Compression is 1, BitsPerSample 1,
    // SamplesPerPixel 1, RowsPerStrip 2**32 - 1, PlanarConfiguration 1.
    let raw = Raw::random(19, 7, 1, 1, 48);
    for big in [false, true] {
        let mut page = raw.page(BLACK_IS_ZERO, &Layout { big, ..PLAIN }, &[]);
        for tag in [BITS, COMPRESSION, SAMPLES] {
            page.tags.remove(&tag);
        }
        let bytes = file(Order { big }, &[page]);
        check("defaults", &bytes, &raw.grey(), 0);
    }
}

#[test]
fn field_types() {
    // Section 2: "TIFF readers should accept BYTE, SHORT, or LONG values for
    // any unsigned integer field."
    let raw = Raw::random(19, 7, 1, 8, 49);
    let kinds: [fn(u32) -> Value; 3] = [
        |v| Value::Byte(vec![v as u8]),
        |v| Value::Short(vec![v as u16]),
        |v| Value::Long(vec![v]),
    ];
    for big in [false, true] {
        for kind in kinds {
            let mut page = raw.page(BLACK_IS_ZERO, &Layout { big, ..PLAIN }, &[]);
            for (tag, value) in [
                (WIDTH, 19),
                (LENGTH, 7),
                (BITS, 8),
                (COMPRESSION, 1),
                (PHOTOMETRIC, 1),
                (SAMPLES, 1),
                (ROWS_PER_STRIP, 7),
                (STRIP_OFFSETS, 8),
                (STRIP_COUNTS, 133),
                (ORIENTATION, 1),
                (SAMPLE_FORMAT, 1),
            ] {
                page.tags.insert(tag, kind(value));
            }
            check("field types", &file(Order { big }, &[page]), &raw.grey(), 0);
        }
    }
}

#[test]
fn unknown_fields_are_skipped() {
    // Section 2: "Readers must skip over fields containing an unexpected field
    // type", and private or informational fields do not matter.
    let raw = Raw::random(19, 7, 1, 8, 50);
    let more = [
        (254, Value::Long(vec![0])),
        (269, Value::Ascii("a document\0")),
        (270, Value::Ascii("abc\0")),
        (282, Value::Rational(vec![(300, 1)])),
        (283, Value::Rational(vec![(0, 0)])),
        (296, short(2)),
        (34_675, Value::Byte(vec![7; 999])),
        (65_000, Value::Long(vec![1, 2, 3])),
        (65_001, Value::Short(vec![u16::MAX; 5])),
    ];
    let bytes = raw.file(BLACK_IS_ZERO, &PLAIN, &more);
    check("other fields", &bytes, &raw.grey(), 0);
    // The type of the private field 65001 becomes 99.
    let mut odd = bytes.clone();
    let at = odd
        .windows(4)
        .rposition(|entry| entry == [0xe9, 0xfd, 3, 0])
        .unwrap();
    odd[at + 2] = 99;
    check("unknown type", &odd, &raw.grey(), 0);
}

#[test]
fn directory_first() {
    // Section 2: the IFD "may be at any location in the file"; values and
    // strips may lie anywhere too, in any order.
    let raw = Raw::random(16, 6, 1, 8, 51);
    let order = Order { big: false };
    let entries: [(u16, u16, u32, u32); 9] = [
        (WIDTH, 3, 1, 16),
        (LENGTH, 3, 1, 6),
        (BITS, 3, 1, 8),
        (COMPRESSION, 3, 1, 1),
        (PHOTOMETRIC, 3, 1, 1),
        (STRIP_OFFSETS, 4, 3, 122),
        (SAMPLES, 3, 1, 1),
        (ROWS_PER_STRIP, 3, 1, 2),
        (STRIP_COUNTS, 4, 3, 134),
    ];
    let mut bytes = b"II\x2a\0\x08\0\0\0\x09\0".to_vec();
    for (tag, kind, count, value) in entries {
        bytes.extend(order.u16(tag));
        bytes.extend(order.u16(kind));
        bytes.extend(order.u32(count));
        bytes.extend(order.u32(value));
    }
    bytes.extend([0; 4]);
    assert_eq!(bytes.len(), 122);
    // The strips from the bottom up, with gaps between them.
    let places = [250u32, 200, 150];
    bytes.extend(places.iter().flat_map(|&at| order.u32(at)));
    bytes.extend([32u32; 3].iter().flat_map(|&count| order.u32(count)));
    bytes.resize(282, 0xee);
    for (strip, &at) in raw.samples.chunks(32).zip(&places) {
        for (offset, &sample) in strip.iter().enumerate() {
            bytes[at as usize + offset] = sample as u8;
        }
    }
    check("directory first", &bytes, &raw.grey(), 0);
}

#[test]
fn orientation() {
    // Section 8: the values are those Exif took over. The stored pixels stay
    // as they are.
    let raw = Raw::random(9, 5, 3, 8, 52);
    for value in 1..=8 {
        for big in [false, true] {
            let more = [(ORIENTATION, short(value))];
            let bytes = raw.file(RGB, &Layout { big, ..PLAIN }, &more);
            let picture = decode("tiff orientation", &bytes);
            assert_image("tiff orientation", picture.image(), &raw.rgb(), 0);
            let want = Orientation::from_exif(value as u8);
            let got = picture.orientation;
            assert_eq!(
                (got.quarter_turns, got.mirrored),
                (want.quarter_turns, want.mirrored),
                "orientation {value}"
            );
        }
    }
}

#[test]
fn first_page_of_several() {
    // Section 2: "There may be more than one IFD in a TIFF file. Each IFD
    // defines a subfile." The first is the one to show; no animation.
    let pages: Vec<Page> = (0..3)
        .map(|at| Raw::random(10 + at, 8, 3, 8, 53 + u64::from(at)).page(RGB, &PLAIN, &[]))
        .collect();
    let want = Raw::random(10, 8, 3, 8, 53).rgb();
    for big in [false, true] {
        check("pages", &file(Order { big }, &pages), &want, 0);
    }
}

#[test]
fn compressed_by_libtiff() {
    // Files of generate.py: libtiff's own encoders, big and small.
    for (want, tolerance, names) in [
        (
            "tiff_bilevel.png",
            0,
            &["g3_1d", "g3_2d", "g3_2d_fill", "g4", "g4_tiles", "g4_lsb"][..],
        ),
        (
            "tiff_rgb.png",
            0,
            &[
                "lzw",
                "lzw_predictor",
                "zip_predictor",
                "packbits",
                "separate_tiles",
            ],
        ),
        ("tiff_deep.png", 1, &["lzw_predictor16", "big_endian16"]),
    ] {
        for name in names {
            let bytes = data(&format!("tiff_{name}.tif"));
            check(name, &bytes, &expected(want), tolerance);
        }
    }
}

#[test]
fn jpeg_inside() {
    // Compression 7 (TIFF Technical Note 2): each strip or tile is a JPEG
    // stream, its tables usually in JPEGTables (347). The tolerances are those
    // of spec/jpeg.rs, whose notes explain them.
    for (name, tolerance) in [
        ("grey", 1),
        ("rgb", 3),
        ("ycbcr", 3),
        ("ycbcr_tiles", 3),
        ("ycbcr_420", 10),
        ("own_tables", 3),
    ] {
        let bytes = data(&format!("tiff_jpeg_{name}.tif"));
        let want = expected(&format!("tiff_jpeg_{name}.png"));
        check(&format!("jpeg {name}"), &bytes, &want, tolerance);
    }
}

#[test]
fn unsupported_kinds_are_refused() {
    // Not shown as noise: floating point samples (section 19), and
    // compressions nobody defined.
    let raw = Raw::random(9, 5, 1, 16, 54);
    for (name, more) in [
        ("float", vec![(SAMPLE_FORMAT, short(3))]),
        ("compression 99", vec![(COMPRESSION, short(99))]),
        ("photometric 77", vec![(PHOTOMETRIC, short(77))]),
    ] {
        check_refused(name, &raw.file(BLACK_IS_ZERO, &PLAIN, &more));
    }
}

#[test]
fn broken_files() {
    let raw = Raw::random(9, 5, 1, 8, 55);
    let good = raw.file(BLACK_IS_ZERO, &PLAIN, &[]);
    check("good", &good, &raw.grey(), 0);
    for (name, at, value) in [
        ("byte order", 0, b'X'),
        ("mixed byte order", 1, b'M'),
        ("magic", 2, 41),
        ("directory beyond the end", 5, 0xff),
    ] {
        let mut bytes = good.clone();
        bytes[at] = value;
        check_refused(&format!("tiff {name}"), &bytes);
    }
    let zero = Value::Long(vec![0]);
    let huge = Value::Long(vec![u32::MAX]);
    for (name, more) in [
        ("zero width", (WIDTH, zero.clone())),
        ("zero length", (LENGTH, zero.clone())),
        ("huge width", (WIDTH, huge.clone())),
        ("huge length", (LENGTH, huge.clone())),
        ("zero bits", (BITS, zero.clone())),
        ("many bits", (BITS, short(u16::MAX))),
        ("no samples", (SAMPLES, zero.clone())),
        ("palette without a map", (PHOTOMETRIC, short(PALETTE))),
    ] {
        let bytes = raw.file(BLACK_IS_ZERO, &PLAIN, &[more]);
        check_refused(&format!("tiff {name}"), &bytes);
    }
    for (name, more) in [
        ("no strips", (STRIP_OFFSETS, Value::Long(vec![]))),
        ("strip beyond the end", (STRIP_OFFSETS, huge.clone())),
        ("zero rows per strip", (ROWS_PER_STRIP, zero.clone())),
        ("one row per strip", (ROWS_PER_STRIP, short(1))),
        ("zero tile width", (TILE_WIDTH, zero.clone())),
        ("huge tile width", (TILE_WIDTH, huge.clone())),
        ("huge byte count", (STRIP_COUNTS, huge)),
        ("zero byte count", (STRIP_COUNTS, zero)),
        ("many samples", (SAMPLES, short(u16::MAX))),
        ("planar 9", (PLANAR, short(9))),
        ("predictor 9", (PREDICTOR, short(9))),
        ("fill order 9", (FILL_ORDER, short(9))),
        ("orientation 9", (ORIENTATION, short(9))),
        ("short map", (COLOR_MAP, short(1))),
        ("ycbcr of one sample", (PHOTOMETRIC, short(YCBCR))),
        ("cmyk of one sample", (PHOTOMETRIC, short(CMYK))),
        ("rgb of one sample", (PHOTOMETRIC, short(RGB))),
        ("jpeg of nothing", (COMPRESSION, short(7))),
        ("old jpeg", (COMPRESSION, short(6))),
        (
            "subsampling 0",
            (YCBCR_SUBSAMPLING, Value::Short(vec![0, 0])),
        ),
    ] {
        let bytes = raw.file(BLACK_IS_ZERO, &PLAIN, &[more]);
        check_survives(&format!("tiff {name}"), &bytes);
    }
    // A chain of directories that leads back to the first.
    let mut looped = good.clone();
    let first: [u8; 4] = good[4..8].try_into().unwrap();
    let end = looped.len();
    looped[end - 4..].copy_from_slice(&first);
    check("directory loop", &looped, &raw.grey(), 0);
}

#[test]
fn broken_strips() {
    // Streams cut short, of the wrong kind, or running on for ever.
    let raw = runs(64, 40, 56);
    let mut random = Random::new(57);
    for packing in [
        Packing::Huffman,
        FAX[1],
        FAX[4],
        Packing::Group4,
        Packing::Lzw,
        Packing::PackBits,
        Packing::Deflate(8),
    ] {
        let layout = Layout { packing, ..PLAIN };
        let whole = raw.segments(&layout)[0].clone();
        let mut streams: Vec<Vec<u8>> = (0..whole.len().min(80))
            .map(|at| whole[..at].to_vec())
            .collect();
        streams.extend([vec![0; 500], vec![0xff; 500], vec![0x55; 500]]);
        for _ in 0..60 {
            streams.push((0..200).map(|_| random.byte()).collect());
        }
        for stream in streams {
            let mut page = raw.page(WHITE_IS_ZERO, &layout, &[]);
            page.segments = vec![stream];
            let bytes = file(Order { big: false }, &[page]);
            check_survives(&format!("tiff broken {packing:?}"), &bytes);
        }
    }
}

/// An RGB file with an Orientation, for tests of what comes after decoding.
pub fn oriented(image: &Rgba, orientation: u16) -> Vec<u8> {
    let raw = Raw {
        width: image.width,
        height: image.height,
        channels: 3,
        bits: 8,
        samples: image
            .pixels
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]].map(u16::from))
            .collect(),
    };
    raw.file(RGB, &PLAIN, &[(ORIENTATION, short(orientation))])
}

/// Small files of every compression, for spec/robustness.rs.
pub fn small_files() -> Vec<(&'static str, Vec<u8>)> {
    let lines = runs(40, 12, 58);
    let colors = Raw::random(20, 18, 3, 8, 59);
    let tiled = Layout {
        tile: Some((16, 16)),
        planar: true,
        predictor: true,
        packing: Packing::Lzw,
        big: true,
        ..PLAIN
    };
    let strips = |packing| Layout {
        packing,
        rows_per_strip: 5,
        ..PLAIN
    };
    let (map, _) = color_map(4);
    vec![
        ("tiff plain", colors.file(RGB, &strips(Packing::None), &[])),
        ("tiff tiles", colors.file(RGB, &tiled, &[])),
        (
            "tiff deflate",
            colors.file(RGB, &strips(Packing::Deflate(8)), &[]),
        ),
        (
            "tiff packbits palette",
            Raw::random(20, 18, 1, 4, 60).file(
                PALETTE,
                &strips(Packing::PackBits),
                &[(COLOR_MAP, map)],
            ),
        ),
        (
            "tiff huffman",
            lines.file(WHITE_IS_ZERO, &strips(Packing::Huffman), &[]),
        ),
        (
            "tiff group 3",
            lines.file(WHITE_IS_ZERO, &strips(FAX[4]), &[]),
        ),
        (
            "tiff group 4",
            lines.file(WHITE_IS_ZERO, &strips(Packing::Group4), &[]),
        ),
        (
            "tiff ycbcr",
            colors.file(YCBCR, &PLAIN, &ycbcr_tags((2, 2))),
        ),
    ]
}

/// Hardly any data, and billions of pixels.
pub fn huge() -> Vec<u8> {
    let side = Value::Long(vec![1 << 30]);
    let raw = Raw::random(4, 4, 1, 1, 61);
    raw.file(
        BLACK_IS_ZERO,
        &PLAIN,
        &[(WIDTH, side.clone()), (LENGTH, side)],
    )
}
