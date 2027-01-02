//! PNG, third edition, with its animation chunks. Files are assembled here
//! with stored (uncompressed) deflate blocks, so every sample is chosen.

use crystal_image::{decode_picture, decode_png, encode_png, picture_size};

use crate::common::*;

pub const GREY: u8 = 0;
pub const RGB: u8 = 2;
pub const PALETTE: u8 = 3;
pub const GREY_ALPHA: u8 = 4;
pub const RGBA: u8 = 6;

/// Section 5.5 and annex D.
pub fn crc(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(u32::MAX, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            if crc & 1 == 1 {
                0xedb8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            }
        })
    })
}

pub fn png_chunk(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    out.extend(tag);
    out.extend(data);
    out.extend(crc(&out[4..]).to_be_bytes());
    out
}

/// A zlib stream (RFC 1950) of stored deflate blocks (RFC 1951, 3.2.4).
pub fn zlib(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = data.chunks(65_535).collect();
    for (at, block) in blocks.iter().enumerate() {
        out.push(u8::from(at + 1 == blocks.len()));
        out.extend((block.len() as u16).to_le_bytes());
        out.extend((!(block.len() as u16)).to_le_bytes());
        out.extend(*block);
    }
    out.extend(adler(data).to_be_bytes());
    out
}

/// Adler-32 (RFC 1950 section 9).
pub fn adler(data: &[u8]) -> u32 {
    let (a, b) = data.iter().fold((1u32, 0u32), |(a, b), &byte| {
        let a = (a + u32::from(byte)) % 65_521;
        (a, (b + a) % 65_521)
    });
    b << 16 | a
}

pub fn ihdr(width: u32, height: u32, depth: u8, color: u8, interlace: u8) -> Vec<u8> {
    let mut data = [width.to_be_bytes(), height.to_be_bytes()].concat();
    data.extend([depth, color, 0, 0, interlace]);
    png_chunk(b"IHDR", &data)
}

pub fn png(chunks: &[Vec<u8>]) -> Vec<u8> {
    [
        b"\x89PNG\r\n\x1a\n".to_vec(),
        chunks.concat(),
        png_chunk(b"IEND", &[]),
    ]
    .concat()
}

/// Raw samples of a picture, for any colour type and depth.
struct Raw {
    width: u32,
    height: u32,
    depth: u8,
    color: u8,
    /// Channel by channel, pixel by pixel.
    samples: Vec<u16>,
}

fn channels(color: u8) -> usize {
    match color {
        GREY | PALETTE => 1,
        GREY_ALPHA => 2,
        RGB => 3,
        _ => 4,
    }
}

impl Raw {
    fn random(width: u32, height: u32, depth: u8, color: u8, seed: u64) -> Self {
        let mut random = Random::new(seed);
        let count = (width * height) as usize * channels(color);
        let samples = (0..count)
            .map(|_| (random.next() & ((1 << depth) - 1)) as u16)
            .collect();
        Self {
            width,
            height,
            depth,
            color,
            samples,
        }
    }

    /// Section 7.2: the scanlines of the pixels `(x, y)` in `columns` and
    /// `rows`, packed from the most significant bit, each with a filter of
    /// section 9 chosen by `filter(row)`.
    fn scanlines(&self, columns: &[u32], rows: &[u32], filter: &dyn Fn(usize) -> u8) -> Vec<u8> {
        let per_pixel = channels(self.color);
        if columns.is_empty() {
            return Vec::new(); // an empty pass has no filter bytes either (8.1)
        }
        let step = (per_pixel * usize::from(self.depth) / 8).max(1);
        let mut out = Vec::new();
        let mut above = Vec::new();
        for (row, &y) in rows.iter().enumerate() {
            let mut line = Vec::new();
            let (mut held, mut bits) = (0u32, 0);
            for &x in columns {
                let at = (y * self.width + x) as usize * per_pixel;
                for &sample in &self.samples[at..at + per_pixel] {
                    held = held << self.depth | u32::from(sample);
                    bits += self.depth;
                    while bits >= 8 {
                        bits -= 8;
                        line.push((held >> bits) as u8);
                    }
                }
            }
            if bits > 0 {
                line.push((held << (8 - bits)) as u8);
            }
            above.resize(line.len(), 0);
            let kind = filter(row);
            out.push(kind);
            for at in 0..line.len() {
                let a = if at >= step {
                    i32::from(line[at - step])
                } else {
                    0
                };
                let b = i32::from(above[at]);
                let c = if at >= step {
                    i32::from(above[at - step])
                } else {
                    0
                };
                let predicted = match kind {
                    0 => 0,
                    1 => a,
                    2 => b,
                    3 => (a + b) / 2,
                    _ => {
                        let p = a + b - c;
                        let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
                        if pa <= pb && pa <= pc {
                            a
                        } else if pb <= pc {
                            b
                        } else {
                            c
                        }
                    }
                };
                out.push(line[at].wrapping_sub(predicted as u8));
            }
            above = line;
        }
        out
    }

    fn whole(&self, filter: &dyn Fn(usize) -> u8) -> Vec<u8> {
        let (columns, rows): (Vec<_>, Vec<_>) =
            ((0..self.width).collect(), (0..self.height).collect());
        self.scanlines(&columns, &rows, filter)
    }

    /// Section 8.1, Adam7.
    fn interlaced(&self) -> Vec<u8> {
        [
            (0, 0, 8, 8),
            (4, 0, 8, 8),
            (0, 4, 4, 8),
            (2, 0, 4, 4),
            (0, 2, 2, 4),
            (1, 0, 2, 2),
            (0, 1, 1, 2),
        ]
        .into_iter()
        .flat_map(|(x, y, dx, dy)| {
            let columns: Vec<u32> = (x..self.width).step_by(dx).collect();
            let rows: Vec<u32> = (y..self.height).step_by(dy).collect();
            self.scanlines(&columns, &rows, &|row| (row % 5) as u8)
        })
        .collect()
    }

    /// Section 13.12: `floor(sample * 255 / max + 0.5)`.
    fn to_8_bits(&self, sample: u16) -> u8 {
        let max = (1u32 << self.depth) - 1;
        ((u32::from(sample) * 510 + max) / (2 * max)) as u8
    }

    fn picture(&self, palette: &[[u8; 4]]) -> Rgba {
        let pixel = |samples: &[u16]| {
            if self.color == PALETTE {
                return palette[usize::from(samples[0])];
            }
            let v: Vec<u8> = samples
                .iter()
                .map(|&sample| self.to_8_bits(sample))
                .collect();
            match self.color {
                GREY => [v[0], v[0], v[0], 255],
                GREY_ALPHA => [v[0], v[0], v[0], v[1]],
                RGB => [v[0], v[1], v[2], 255],
                _ => [v[0], v[1], v[2], v[3]],
            }
        };
        Rgba::new(
            self.width,
            self.height,
            self.samples
                .chunks(channels(self.color))
                .map(pixel)
                .collect(),
        )
    }

    fn header(&self, interlace: u8) -> Vec<u8> {
        ihdr(self.width, self.height, self.depth, self.color, interlace)
    }
}

const KINDS: [(u8, u8); 15] = [
    (GREY, 1),
    (GREY, 2),
    (GREY, 4),
    (GREY, 8),
    (GREY, 16),
    (RGB, 8),
    (RGB, 16),
    (PALETTE, 1),
    (PALETTE, 2),
    (PALETTE, 4),
    (PALETTE, 8),
    (GREY_ALPHA, 8),
    (GREY_ALPHA, 16),
    (RGBA, 8),
    (RGBA, 16),
];

fn palette(colors: usize) -> (Vec<u8>, Vec<[u8; 4]>) {
    let mut random = Random::new(80);
    let table: Vec<[u8; 4]> = (0..colors)
        .map(|_| [random.byte(), random.byte(), random.byte(), 255])
        .collect();
    (
        png_chunk(
            b"PLTE",
            &table
                .iter()
                .flat_map(|c| [c[0], c[1], c[2]])
                .collect::<Vec<_>>(),
        ),
        table,
    )
}

/// 16-bit samples may be brought to 8 bits by the exact formula or by dropping
/// the low byte (13.12 allows both), which differ by at most one.
fn tolerance(depth: u8) -> u8 {
    // One step in a colour and one in the alpha can add up after premultiplying.
    if depth == 16 { 2 } else { 0 }
}

#[test]
fn every_color_type_depth_and_filter() {
    // Section 11.2.1, table 11 and section 9.2.
    for (color, depth) in KINDS {
        let raw = Raw::random(
            23,
            11,
            depth,
            color,
            u64::from(color) * 100 + u64::from(depth),
        );
        let (plte, table) = palette(1 << depth.min(8));
        for filter in 0..6 {
            // Filter 5 stands for a different one on each row.
            let lines = raw.whole(&|row| if filter == 5 { (row % 5) as u8 } else { filter });
            let mut chunks = vec![raw.header(0)];
            if color == PALETTE {
                chunks.push(plte.clone());
            }
            chunks.push(png_chunk(b"IDAT", &zlib(&lines)));
            let name = format!("png color {color} depth {depth} filter {filter}");
            check_still_within(&name, &png(&chunks), &raw.picture(&table), tolerance(depth));
        }
    }
}

#[test]
fn interlaced_of_every_small_size() {
    // Section 8.1: small pictures leave some passes empty.
    for (color, depth) in [(GREY, 1), (PALETTE, 4), (RGB, 8), (RGBA, 8), (RGB, 16)] {
        let (plte, table) = palette(16);
        for (width, height) in (1..=9)
            .flat_map(|w| (1..=9).map(move |h| (w, h)))
            .chain([(33, 20)])
        {
            let raw = Raw::random(width, height, depth, color, 81);
            let mut chunks = vec![raw.header(1)];
            if color == PALETTE {
                chunks.push(plte.clone());
            }
            chunks.push(png_chunk(b"IDAT", &zlib(&raw.interlaced())));
            let name = format!("png interlaced color {color} depth {depth} {width}x{height}");
            check_still_within(&name, &png(&chunks), &raw.picture(&table), tolerance(depth));
        }
    }
}

#[test]
fn transparency_chunk() {
    // Section 11.3.1.1: one sample for grey, three for truecolour, one byte
    // for each palette entry, with 255 for the entries left out.
    for depth in [1, 2, 4, 8, 16] {
        let mut raw = Raw::random(9, 9, depth, GREY, 82);
        let clear = raw.samples[0];
        raw.samples[7] = clear;
        let file = png(&[
            raw.header(0),
            png_chunk(b"tRNS", &clear.to_be_bytes()),
            png_chunk(b"IDAT", &zlib(&raw.whole(&|_| 0))),
        ]);
        let mut want = raw.picture(&[]);
        for (pixel, &sample) in want.pixels.iter_mut().zip(&raw.samples) {
            if sample == clear {
                *pixel = [0; 4];
            }
        }
        check_still_within(
            &format!("png grey tRNS depth {depth}"),
            &file,
            &want,
            tolerance(depth),
        );
    }
    for depth in [8, 16] {
        // 16-bit samples that differ only in the low byte are not transparent:
        // "Decoders have to postpone any sample depth rescaling until after"
        // the comparison.
        let mut raw = Raw::random(5, 1, depth, RGB, 83);
        let clear = [raw.samples[0], raw.samples[1], raw.samples[2]];
        raw.samples[6] = clear[0];
        raw.samples[7] = clear[1];
        raw.samples[8] = clear[2] ^ 1;
        raw.samples[9..12].copy_from_slice(&clear);
        let file = png(&[
            raw.header(0),
            png_chunk(
                b"tRNS",
                &clear
                    .iter()
                    .flat_map(|sample| sample.to_be_bytes())
                    .collect::<Vec<_>>(),
            ),
            png_chunk(b"IDAT", &zlib(&raw.whole(&|_| 1))),
        ]);
        let mut want = raw.picture(&[]);
        want.pixels[0] = [0; 4];
        want.pixels[3] = [0; 4];
        check_still_within(
            &format!("png rgb tRNS depth {depth}"),
            &file,
            &want,
            tolerance(depth),
        );
    }
    for depth in [1, 2, 4, 8] {
        let raw = Raw::random(17, 5, depth, PALETTE, 84);
        let (plte, mut table) = palette(1 << depth);
        let alphas = [0, 128, 7];
        let given = &alphas[..alphas.len().min(table.len())];
        for (color, &alpha) in table.iter_mut().zip(given) {
            color[3] = alpha;
        }
        let file = png(&[
            raw.header(0),
            plte,
            png_chunk(b"tRNS", given),
            png_chunk(b"IDAT", &zlib(&raw.whole(&|_| 0))),
        ]);
        check_still(
            &format!("png palette tRNS depth {depth}"),
            &file,
            &raw.picture(&table),
        );
    }
}

#[test]
fn split_data_and_ancillary_chunks() {
    // Section 11.2.3: the IDAT chunks are one stream, cut anywhere, even into
    // empty pieces. Unknown ancillary chunks are skipped (5.4, 13.2).
    let raw = Raw::random(12, 9, 8, RGB, 85);
    let stream = zlib(&raw.whole(&|row| (row % 5) as u8));
    let mut chunks = vec![
        raw.header(0),
        png_chunk(b"tEXt", b"Title\0x"),
        png_chunk(b"quUx", &[1, 2, 3]),
    ];
    for piece in [
        &stream[..1],
        &[],
        &stream[1..5],
        &stream[5..200],
        &stream[200..],
    ] {
        chunks.push(png_chunk(b"IDAT", piece));
    }
    chunks.push(png_chunk(b"zzZz", &[]));
    check_still("png split IDAT", &png(&chunks), &raw.picture(&[]));
}

/// 11.3.6.2. `area` is width, height, x, y; `delay` a numerator and denominator.
fn fctl(sequence: u32, area: [u32; 4], delay: (u16, u16), dispose: u8, blend: u8) -> Vec<u8> {
    let mut data = sequence.to_be_bytes().to_vec();
    data.extend(area.iter().flat_map(|field| field.to_be_bytes()));
    data.extend(delay.0.to_be_bytes());
    data.extend(delay.1.to_be_bytes());
    data.extend([dispose, blend]);
    png_chunk(b"fcTL", &data)
}

fn actl(frames: u32, plays: u32) -> Vec<u8> {
    png_chunk(
        b"acTL",
        &[frames.to_be_bytes(), plays.to_be_bytes()].concat(),
    )
}

fn compressed(image: &Rgba) -> Vec<u8> {
    let samples = image
        .pixels
        .iter()
        .flatten()
        .map(|&sample| u16::from(sample))
        .collect();
    let raw = Raw {
        width: image.width,
        height: image.height,
        depth: 8,
        color: RGBA,
        samples,
    };
    zlib(&raw.whole(&|row| (row % 5) as u8))
}

fn idat(image: &Rgba) -> Vec<u8> {
    png_chunk(b"IDAT", &compressed(image))
}

fn fdat(sequence: u32, image: &Rgba) -> Vec<u8> {
    png_chunk(
        b"fdAT",
        &[sequence.to_be_bytes().to_vec(), compressed(image)].concat(),
    )
}

#[test]
fn animation_disposal_and_blending() {
    // Section 11.3.6.2. The second frame of the four is disposed in each way.
    let base = Rgba::from_fn(5, 4, |x, y| [x as u8 * 50, y as u8 * 60, 30, 255]);
    let mut patch = Rgba::filled(3, 2, [9, 200, 100, 255]);
    patch.pixels[1] = [0; 4];
    let dot = Rgba::filled(1, 1, [255, 255, 0, 255]);
    for dispose in 0..3 {
        for blend in 0..2 {
            let file = png(&[
                ihdr(5, 4, 8, RGBA, 0),
                actl(3, 0),
                fctl(0, [5, 4, 0, 0], (1, 10), 0, 0),
                idat(&base),
                fctl(1, [3, 2, 1, 1], (2, 10), dispose, blend),
                fdat(2, &patch),
                fctl(3, [1, 1, 4, 3], (3, 10), 0, 1),
                fdat(4, &dot),
            ]);
            let mut second = base.clone();
            second.put(1, 1, &patch);
            if blend == 1 {
                second.put(2, 1, &Rgba::filled(1, 1, base.at(2, 1)));
            }
            let mut third = match dispose {
                0 => second.clone(),
                1 => {
                    let mut cleared = second.clone();
                    cleared.put(1, 1, &Rgba::transparent(3, 2));
                    cleared
                }
                _ => base.clone(),
            };
            third.put(4, 3, &dot);
            let want = [(base.clone(), 100), (second, 200), (third, 300)];
            check_animation(
                &format!("apng dispose {dispose} blend {blend}"),
                &file,
                0,
                &want,
            );
        }
    }
}

#[test]
fn a_static_image_outside_the_animation() {
    // Section 4.9.1: without an fcTL before IDAT, the static image is not a
    // frame. Section 11.3.6.2: a first frame disposed to "previous" counts as
    // disposed to background.
    let still = Rgba::filled(4, 4, [1, 1, 1, 255]);
    let first = Rgba::filled(2, 2, [200, 0, 0, 255]);
    let second = Rgba::filled(4, 1, [0, 0, 200, 255]);
    let file = png(&[
        ihdr(4, 4, 8, RGBA, 0),
        actl(2, 5),
        idat(&still),
        fctl(0, [2, 2, 1, 2], (50, 1000), 2, 0),
        fdat(1, &first),
        fctl(2, [4, 1, 0, 0], (7, 0), 0, 1),
        fdat(3, &second),
    ]);
    let mut one = Rgba::transparent(4, 4);
    one.put(1, 2, &first);
    let mut two = Rgba::transparent(4, 4);
    two.put(0, 0, &second);
    // "If the denominator is 0, it is to be treated as if it were 100."
    check_animation("apng static image apart", &file, 5, &[(one, 50), (two, 70)]);
}

#[test]
fn animation_plays_and_delays() {
    let one = Rgba::filled(1, 1, [1, 2, 3, 255]);
    for (delay, millis) in [
        ((0, 100), 100),
        ((1, 100), 100),
        ((11, 1000), 11),
        ((1, 2), 500),
        ((3, 1), 3000),
    ] {
        for plays in [0, 1, 9] {
            let file = png(&[
                ihdr(1, 1, 8, RGBA, 0),
                actl(2, plays),
                fctl(0, [1, 1, 0, 0], delay, 0, 0),
                idat(&one),
                fctl(1, [1, 1, 0, 0], delay, 0, 0),
                fdat(2, &one),
            ]);
            let want = [(one.clone(), millis), (one.clone(), millis)];
            check_animation(
                &format!("apng {plays} plays, delay {delay:?}"),
                &file,
                plays,
                &want,
            );
        }
    }
}

#[test]
fn errors() {
    // Section 5.2, 11.2.1 and 13.1.
    let image = noise(3, 3, 86);
    let good = png(&[ihdr(3, 3, 8, RGBA, 0), idat(&image)]);
    check_still("png good", &good, &image);
    let mut damaged = good.clone();
    damaged[1] = b'Q';
    check_refused("png signature", &damaged);
    let mut damaged = good.clone();
    damaged[20] ^= 1; // the IHDR no longer matches its CRC
    check_refused("png header checksum", &damaged);
    check_refused(
        "png zero width",
        &png(&[ihdr(0, 3, 8, RGBA, 0), idat(&image)]),
    );
    check_refused(
        "png RGB of 4 bits",
        &png(&[ihdr(3, 3, 4, RGB, 0), idat(&image)]),
    );
    check_refused(
        "png color type 5",
        &png(&[ihdr(3, 3, 8, 5, 0), idat(&image)]),
    );
    check_refused(
        "png no palette",
        &png(&[ihdr(3, 3, 8, PALETTE, 0), idat(&image)]),
    );
    check_refused("png no data", &png(&[ihdr(3, 3, 8, RGBA, 0)]));
    assert_eq!(picture_size(&good), Some((3, 3)));
    assert!(decode_picture(&good, 9).is_ok());
    assert!(decode_picture(&good, 8).is_err());
}

#[test]
fn encoding_gives_the_same_pixels_back() {
    // PNG is lossless and holds unpremultiplied samples. Of all of those that
    // premultiply to a given value c', round(c' * 255 / a) is one, so no
    // premultiplied pixel needs to change in a round trip.
    let mut pixels: Vec<u32> = (0..=255u32)
        .flat_map(|alpha| {
            (0..=alpha).map(move |c| alpha << 24 | c << 16 | (alpha - c) << 8 | (c / 2))
        })
        .collect();
    pixels[0] = 0;
    let (width, height) = (257, 128);
    assert_eq!(pixels.len(), width as usize * height as usize);
    let bytes = encode_png(width, height, &pixels).unwrap();
    for image in [
        decode_png(std::io::Cursor::new(&bytes)).unwrap(),
        decode("png round trip", &bytes).frames.remove(0).image,
    ] {
        assert_eq!((image.width, image.height), (width, height));
        let wrong = image
            .pixels
            .iter()
            .zip(&pixels)
            .position(|(got, want)| got != want);
        assert_eq!(
            wrong.map(|at| (image.pixels[at], pixels[at])),
            None,
            "(got, want)"
        );
    }
    // What was written must also be right for other programs.
    let mut reader = png::Decoder::new(std::io::Cursor::new(&bytes))
        .read_info()
        .unwrap();
    let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buffer).unwrap();
    assert_eq!(
        (info.width, info.height, info.color_type),
        (width, height, png::ColorType::Rgba)
    );
    for (rgba, &want) in buffer.chunks_exact(4).zip(&pixels) {
        assert_eq!(premultiply([rgba[0], rgba[1], rgba[2], rgba[3]]), want);
    }
}

/// A small animation, for spec/api.rs.
pub fn two_frames() -> Vec<u8> {
    let one = Rgba::filled(3, 2, [1, 2, 3, 255]);
    png(&[
        ihdr(3, 2, 8, RGBA, 0),
        actl(2, 0),
        fctl(0, [3, 2, 0, 0], (1, 5), 0, 0),
        idat(&one),
        fctl(1, [3, 2, 0, 0], (1, 5), 0, 0),
        fdat(2, &Rgba::filled(3, 2, [9, 9, 9, 255])),
    ])
}

#[test]
fn animation_in_every_color_type() {
    // Section 11.3.6.3: frames have the bit depth, colour type, compression,
    // filter and interlace methods of IHDR, and use PLTE and tRNS.
    for (color, depth) in KINDS {
        let (plte, table) = palette(1 << depth.min(8));
        for interlace in [0, 1] {
            let packed = |raw: &Raw| {
                zlib(&if interlace == 1 {
                    raw.interlaced()
                } else {
                    raw.whole(&|row| (row % 5) as u8)
                })
            };
            let whole = Raw::random(11, 9, depth, color, 86);
            let part = Raw::random(5, 6, depth, color, 87);
            let stream = packed(&part);
            let (left, right) = stream.split_at(stream.len() / 2);
            let mut chunks = vec![whole.header(interlace), actl(2, 0)];
            if color == PALETTE {
                chunks.push(plte.clone());
            }
            chunks.extend([
                fctl(0, [11, 9, 0, 0], (1, 5), 0, 0),
                png_chunk(b"IDAT", &packed(&whole)),
                fctl(1, [5, 6, 4, 2], (1, 5), 0, 0),
                // A frame's data may be cut into several chunks.
                png_chunk(b"fdAT", &[&2u32.to_be_bytes(), left].concat()),
                png_chunk(b"fdAT", &[&3u32.to_be_bytes(), right].concat()),
            ]);
            let first = whole.picture(&table);
            let mut second = first.clone();
            second.put(4, 2, &part.picture(&table));
            let name = format!("apng color {color} depth {depth} interlace {interlace}");
            let picture = decode(&name, &png(&chunks));
            assert_eq!(picture.frames.len(), 2, "{name}");
            for (frame, want) in picture.frames.iter().zip([first, second]) {
                assert_image(&name, &frame.image, &want, tolerance(depth));
            }
        }
    }
}
