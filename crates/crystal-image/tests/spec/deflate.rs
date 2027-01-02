//! Deflate (RFC 1951) in its zlib wrapper (RFC 1950), as PNG, TIFF and SVGZ
//! carry it.
//!
//! The streams are written symbol by symbol, so the bytes they stand for are
//! known without a decompressor. They are seen through a PNG one pixel high of
//! 8-bit grey: its pixels are the bytes of the stream after the first, which
//! is the row's filter type, 0.

use std::fs;

use crystal_image::decode_picture;

use crate::common::*;
use crate::png_apng::{GREY, adler, ihdr, png, png_chunk};
use crate::vp8l_writer::{BitWriter, PrefixCode, code_lengths};

#[derive(Clone, Copy)]
enum Symbol {
    Byte(u8),
    Match {
        length: u32,
        distance: u32,
    },
    /// A literal/length code as it is, with nothing after it.
    Raw(usize),
    /// A length code for 3 bytes and then this distance code.
    RawDistance(usize),
}
use Symbol::{Byte, Match, Raw, RawDistance};

/// Code, extra bits and their value (section 3.2.5). `255 + 3` has a code of
/// its own, 285.
fn length_code(length: u32) -> (usize, u32, u32) {
    if length == 258 {
        return (285, 0, 0);
    }
    split(length - 3, 4, 257)
}

fn distance_code(distance: u32) -> (usize, u32, u32) {
    split(distance - 1, 2, 0)
}

/// Both tables follow one rule: the first codes count one by one, then every
/// `group` codes have one more extra bit.
fn split(value: u32, group: u32, first: usize) -> (usize, u32, u32) {
    let direct = 2 * group;
    if value < direct {
        return (first + value as usize, 0, 0);
    }
    let bits = value.ilog2() - group.ilog2();
    let code = bits * group + (value >> bits);
    (first + code as usize, bits, value & ((1 << bits) - 1))
}

/// How a dynamic block writes its code lengths (section 3.2.7).
#[derive(Clone, Copy, PartialEq)]
enum Lengths {
    /// Every length by itself.
    Plain,
    /// Codes 16, 17 and 18 as long as possible, running on from the
    /// literal/length lengths into the distance lengths.
    Runs,
}

struct Deflate {
    out: BitWriter,
    /// What the blocks so far stand for.
    bytes: Vec<u8>,
}

/// Section 3.2.6.
fn fixed_codes() -> (PrefixCode, PrefixCode) {
    let literals = [[8; 144].as_slice(), &[9; 112], &[7; 24], &[8; 8]].concat();
    (PrefixCode::new(literals), PrefixCode::new(vec![5; 32]))
}

impl Deflate {
    fn new() -> Self {
        Self {
            out: BitWriter::default(),
            bytes: Vec::new(),
        }
    }

    /// A stream that already gave the filter byte.
    fn started() -> Self {
        let mut out = Self::new();
        out.fixed(false, &[Byte(0)]);
        out
    }

    fn stored(&mut self, last: bool, data: &[u8]) {
        self.out.put(u32::from(last), 3);
        self.out.align();
        self.out.put(data.len() as u32, 16);
        self.out.put(!data.len() as u32 & 0xffff, 16);
        for &byte in data {
            self.out.put(u32::from(byte), 8);
        }
        self.bytes.extend(data);
    }

    fn symbols(&mut self, literals: &PrefixCode, distances: &PrefixCode, symbols: &[Symbol]) {
        for &symbol in symbols {
            let put = |out: &mut BitWriter, code: &PrefixCode, at: usize| {
                assert_ne!(code.lengths[at], 0, "no code for {at}");
                out.put(code.codes[at], code.lengths[at]);
            };
            match symbol {
                Byte(byte) => {
                    put(&mut self.out, literals, usize::from(byte));
                    self.bytes.push(byte);
                }
                Match { length, distance } => {
                    let (code, bits, extra) = length_code(length);
                    put(&mut self.out, literals, code);
                    self.out.put(extra, bits);
                    let (code, bits, extra) = distance_code(distance);
                    put(&mut self.out, distances, code);
                    self.out.put(extra, bits);
                    for _ in 0..length {
                        let from = self.bytes.len().checked_sub(distance as usize);
                        self.bytes.push(from.map_or(0, |from| self.bytes[from]));
                    }
                }
                Raw(code) => put(&mut self.out, literals, code),
                RawDistance(code) => {
                    put(&mut self.out, literals, 257);
                    put(&mut self.out, distances, code);
                }
            }
        }
    }

    fn fixed(&mut self, last: bool, symbols: &[Symbol]) {
        self.out.put(u32::from(last) | 1 << 1, 3);
        let (literals, distances) = fixed_codes();
        self.symbols(&literals, &distances, symbols);
        self.out.put(literals.codes[256], literals.lengths[256]);
    }

    /// Only the description of a dynamic block.
    fn header(&mut self, last: bool, literals: &[u32], distances: &[u32], style: Lengths) {
        self.out.put(u32::from(last) | 2 << 1, 3);
        let all = [literals, distances].concat();
        let mut codes: Vec<(usize, u32, u32)> = Vec::new();
        let mut at = 0;
        while at < all.len() {
            let value = all[at];
            let run = all[at..].iter().take_while(|&&next| next == value).count();
            let step = match (value, run) {
                _ if style == Lengths::Plain => 1,
                (0, 11..) => run.min(138),
                (0, 3..) => run,
                (1.., 3..) if at > 0 && all[at - 1] == value => run.min(6),
                _ => 1,
            };
            codes.push(match (step, value) {
                (1 | 2, _) => (value as usize, 0, 0),
                (11.., 0) => (18, step as u32 - 11, 7),
                (_, 0) => (17, step as u32 - 3, 3),
                _ => (16, step as u32 - 3, 2),
            });
            at += step;
        }
        let mut counts = vec![0; 19];
        codes.iter().for_each(|&(code, ..)| counts[code] += 1);
        let mut lengths = code_lengths(&counts, 7);
        if codes.iter().all(|&(code, ..)| code == codes[0].0) {
            // A complete code needs a second symbol.
            lengths[if codes[0].0 == 0 { 1 } else { 0 }] = 1;
        }
        let order = [
            16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
        ];
        let used = order
            .iter()
            .rposition(|&code: &usize| lengths[code] > 0)
            .unwrap()
            .max(3)
            + 1;
        self.out.put(literals.len() as u32 - 257, 5);
        self.out.put(distances.len() as u32 - 1, 5);
        self.out.put(used as u32 - 4, 4);
        for &code in &order[..used] {
            self.out.put(lengths[code], 3);
        }
        let code = PrefixCode::new(lengths);
        for (symbol, extra, bits) in codes {
            self.out.put(code.codes[symbol], code.lengths[symbol]);
            self.out.put(extra, bits);
        }
    }

    fn with_lengths(
        &mut self,
        last: bool,
        symbols: &[Symbol],
        literals: Vec<u32>,
        distances: Vec<u32>,
        style: Lengths,
    ) {
        self.header(last, &literals, &distances, style);
        let (literals, distances) = (PrefixCode::new(literals), PrefixCode::new(distances));
        self.symbols(&literals, &distances, symbols);
        self.out.put(literals.codes[256], literals.lengths[256]);
    }

    fn dynamic(&mut self, last: bool, symbols: &[Symbol], style: Lengths) {
        let mut literals = vec![0; 286];
        let mut distances = vec![0; 30];
        literals[256] = 1;
        for symbol in symbols {
            match *symbol {
                Byte(byte) => literals[usize::from(byte)] += 1,
                Match { length, distance } => {
                    literals[length_code(length).0] += 1;
                    distances[distance_code(distance).0] += 1;
                }
                Raw(_) | RawDistance(_) => panic!("use with_lengths"),
            }
        }
        let trim = |counts: &[u32], least: usize| {
            let used = counts.iter().rposition(|&count| count > 0);
            let mut lengths = code_lengths(counts, 15);
            lengths.truncate(used.map_or(least, |last| least.max(last + 1)));
            lengths
        };
        let distances = if distances.iter().all(|&count| count == 0) {
            vec![0] // "One distance code of zero bits"
        } else {
            trim(&distances, 1)
        };
        self.with_lengths(last, symbols, trim(&literals, 257), distances, style);
    }

    fn zlib(self) -> (Vec<u8>, Vec<u8>) {
        let mut stream = vec![0x78, 0x9c];
        stream.extend(self.out.finish());
        stream.extend(adler(&self.bytes).to_be_bytes());
        (stream, self.bytes)
    }

    #[track_caller]
    fn check(self, name: &str) {
        let (stream, bytes) = self.zlib();
        assert_eq!(bytes[0], 0, "the filter byte");
        check_still(
            &format!("deflate {name}"),
            &strip(&stream, bytes.len() - 1),
            &grey(&bytes[1..]),
        );
    }
}

/// A PNG of one row, whose compressed data is `stream`.
fn strip(stream: &[u8], width: usize) -> Vec<u8> {
    png(&[
        ihdr(width as u32, 1, 8, GREY, 0),
        png_chunk(b"IDAT", stream),
    ])
}

fn grey(bytes: &[u8]) -> Rgba {
    let pixels = bytes.iter().map(|&v| [v, v, v, 255]).collect();
    Rgba::new(bytes.len() as u32, 1, pixels)
}

fn random_bytes(count: usize, seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    (0..count).map(|_| random.byte()).collect()
}

fn literals(bytes: &[u8]) -> Vec<Symbol> {
    bytes.iter().map(|&byte| Byte(byte)).collect()
}

/// Every kind of block, for a list of symbols.
#[track_caller]
fn check_blocks(name: &str, before: &[u8], symbols: &[Symbol]) {
    for kind in ["fixed", "dynamic", "dynamic runs"] {
        let mut out = Deflate::started();
        if !before.is_empty() {
            out.stored(false, before);
        }
        match kind {
            "fixed" => out.fixed(true, symbols),
            "dynamic" => out.dynamic(true, symbols, Lengths::Plain),
            _ => out.dynamic(true, symbols, Lengths::Runs),
        }
        out.check(&format!("{name}, {kind}"));
    }
}

#[test]
fn stored_blocks() {
    // Section 3.2.4: LEN is 0 to 65535; the bits up to the byte boundary are
    // ignored, whatever they are.
    for sizes in [
        &[1usize, 1][..],
        &[2],
        &[1, 0, 5],
        &[65_535, 1],
        &[3, 0, 0, 65_535, 0],
    ] {
        let mut out = Deflate::new();
        let mut first = true;
        for (at, &size) in sizes.iter().enumerate() {
            let mut data = random_bytes(size, at as u64);
            if first {
                data[0] = 0;
                first = false;
            }
            out.stored(at + 1 == sizes.len(), &data);
        }
        out.check(&format!("stored {sizes:?}"));
    }
    let mut out = Deflate::new();
    out.out.put(1 | 0b11111 << 3, 8);
    out.out.put(4 | (!4u32 & 0xffff) << 16, 32);
    for byte in [0, 50, 60, 70] {
        out.out.put(byte, 8);
        out.bytes.push(byte as u8);
    }
    out.check("stored after nonzero padding");
}

#[test]
fn every_literal() {
    // Section 3.2.6: 0 to 143 have 8 bits, 144 to 255 have 9.
    let bytes: Vec<u8> = (0..=255).chain((0..=255).rev()).collect();
    check_blocks("every literal", &[], &literals(&bytes));
}

#[test]
fn every_length() {
    // Section 3.2.5: 3 to 258.
    let symbols: Vec<Symbol> = (3..=258)
        .flat_map(|length| {
            [
                Byte(length as u8),
                Match {
                    length,
                    distance: 40,
                },
            ]
        })
        .collect();
    check_blocks("every length", &random_bytes(64, 1), &symbols);
}

#[test]
fn every_distance_code() {
    // Section 3.2.5: the ends of every distance code's range, and between.
    let mut random = Random::new(2);
    let mut distances = Vec::new();
    for code in 0..30u32 {
        let bits = (code / 2).saturating_sub(1);
        let base = if code < 4 {
            code + 1
        } else {
            1 + ((2 + code % 2) << bits)
        };
        distances.extend([base, base + random.below(1 << bits), base + (1 << bits) - 1]);
    }
    assert_eq!(distances.last(), Some(&32_768));
    let symbols: Vec<Symbol> = distances
        .iter()
        .flat_map(|&distance| {
            let length = 3 + distance % 11;
            [Match { length, distance }, Byte(distance as u8)]
        })
        .collect();
    check_blocks("every distance", &random_bytes(32_768, 3), &symbols);
}

#[test]
fn overlapping_copies() {
    // "The referenced string may overlap the current position."
    for distance in 1..=17 {
        let mut symbols = literals(&random_bytes(distance as usize, 4));
        for length in [3, 4, 7, 8, 9, 15, 16, 17, 31, 33, 64, 257, 258] {
            symbols.extend([Match { length, distance }, Byte(length as u8 ^ 0xa5)]);
        }
        check_blocks(&format!("overlap at {distance}"), &[], &symbols);
    }
}

#[test]
fn the_window_runs_across_blocks() {
    // Section 3.2: a distance may reach back over earlier blocks, of any kind.
    let mut out = Deflate::started();
    out.fixed(false, &literals(b"first block"));
    out.dynamic(
        false,
        &[
            Match {
                length: 11,
                distance: 11,
            },
            Byte(7),
        ],
        Lengths::Runs,
    );
    out.stored(false, b"stored bytes");
    out.fixed(
        false,
        &[
            Match {
                length: 30,
                distance: 35,
            },
            Byte(9),
        ],
    );
    out.fixed(false, &[]);
    out.dynamic(false, &[], Lengths::Plain);
    out.dynamic(false, &literals(b"more"), Lengths::Plain);
    out.stored(false, &[]);
    out.fixed(
        true,
        &[Match {
            length: 60,
            distance: 67,
        }],
    );
    out.check("window across blocks");

    // The first byte is still in reach at 32768, many blocks later.
    let mut out = Deflate::started();
    for seed in 0..5 {
        out.stored(false, &random_bytes(8_000, seed));
        out.fixed(
            false,
            &[Match {
                length: 258,
                distance: (out.bytes.len() as u32 - 1) % 32_768 + 1,
            }],
        );
        out.dynamic(
            false,
            &[Match {
                length: 258,
                distance: (out.bytes.len() as u32).min(32_768),
            }],
            Lengths::Runs,
        );
    }
    out.stored(true, &[1]);
    out.check("full window");
}

#[test]
fn long_streams() {
    // Longer than any buffer a decoder is likely to use, ending in every
    // alignment.
    for extra in 0..8 {
        let mut random = Random::new(5 + extra);
        let mut out = Deflate::started();
        for block in 0..12 {
            let mut symbols = Vec::new();
            let mut length_so_far = out.bytes.len() as u32;
            for _ in 0..1_500 + extra {
                if random.below(3) == 0 {
                    symbols.push(Byte(random.byte()));
                    length_so_far += 1;
                } else {
                    let longest = 1 + random.below(256);
                    let length = 3 + random.below(longest);
                    let reach = length_so_far.min(1 << random.below(16));
                    let distance = 1 + random.below(reach);
                    symbols.push(Match { length, distance });
                    length_so_far += length;
                }
            }
            match block % 3 {
                0 => out.dynamic(block == 11, &symbols, Lengths::Runs),
                1 => out.fixed(block == 11, &symbols),
                _ => out.dynamic(block == 11, &symbols, Lengths::Plain),
            }
        }
        out.check(&format!("long {extra}"));
    }
}

#[test]
fn fifteen_bit_codes() {
    // Section 3.2.7: up to 15 bits for both codes. Lengths 1, 2, ... 14, 15,
    // 15 make a complete code.
    let mut lengths = vec![0; 286];
    for (at, symbol) in [
        65usize, 256, 66, 67, 257, 68, 258, 69, 285, 70, 0, 71, 255, 72, 284, 73,
    ]
    .into_iter()
    .enumerate()
    {
        lengths[symbol] = (at as u32 + 1).min(15);
    }
    let mut distances = vec![0; 30];
    for (at, code) in [3usize, 5, 7, 9, 11, 13, 15, 17, 1, 0, 2, 4, 6, 8, 10, 12]
        .into_iter()
        .enumerate()
    {
        distances[code] = (at as u32 + 1).min(15);
    }
    let mut symbols = Vec::new();
    for byte in [65, 66, 67, 68, 69, 70, 0, 71, 255, 72, 73] {
        symbols.push(Byte(byte));
        for (code, length) in [(0, 258), (10, 3), (12, 4), (17, 230), (8, 257)] {
            let distance = [
                1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385,
            ][code];
            symbols.push(Match { length, distance });
        }
    }
    for style in [Lengths::Plain, Lengths::Runs] {
        let mut out = Deflate::started();
        out.stored(false, &random_bytes(500, 6));
        out.with_lengths(true, &symbols, lengths.clone(), distances.clone(), style);
        out.check("15 bit codes");
    }
}

#[test]
fn all_symbols_in_use() {
    // HLIT and HDIST at their greatest, and at their least.
    let mut symbols = literals(&(0..=255).collect::<Vec<u8>>());
    for length in 3..=258 {
        let distance = 1 + (length * 128) % 32_768;
        symbols.push(Match { length, distance });
    }
    symbols.push(Match {
        length: 258,
        distance: 32_768,
    });
    check_blocks("all symbols", &random_bytes(33_000, 7), &symbols);
    check_blocks("few symbols", &[], &literals(&[0, 0, 1]));
}

#[test]
fn incomplete_distance_codes() {
    // Section 3.2.7: "If only one distance code is used, it is encoded using
    // one bit, not zero bits; in this case there is a single code length of
    // one, with one unused code. One distance code of zero bits means that
    // there are no distance codes used at all."
    for distance in [1, 2, 4, 30] {
        let copies = [
            Match {
                length: 5,
                distance,
            },
            Match {
                length: 9,
                distance,
            },
        ];
        check_blocks(
            &format!("single distance {distance}"),
            &[
                1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
                24, 25, 26, 27, 28, 29, 30,
            ],
            &copies,
        );
    }
    check_blocks("no distance", &[], &literals(b"only literals"));
}

#[test]
fn repeats_run_from_literal_into_distance_lengths() {
    // "The code length repeat codes can cross from HLIT + 257 to the HDIST + 1
    // code lengths."
    let mut lengths = vec![0; 257];
    lengths[0] = 1;
    lengths[1] = 2;
    lengths[255] = 3;
    lengths[256] = 3;
    let distances = vec![3; 8];
    let mut symbols = literals(&[1, 0, 255, 1]);
    symbols.extend([Byte(0), Byte(255)]);
    let mut out = Deflate::started();
    out.with_lengths(true, &symbols, lengths, distances, Lengths::Runs);
    out.check("repeat 16 across");

    // Code 17 or 18 across: zeros end one table and begin the other.
    for (gap, unused) in [(20, 5), (3, 1)] {
        let mut lengths = vec![0; 257 + gap];
        lengths[7] = 1;
        lengths[256] = 1;
        let mut distances = vec![0; unused];
        distances.extend([1, 1]);
        let mut out = Deflate::started();
        out.with_lengths(true, &literals(&[7; 9]), lengths, distances, Lengths::Runs);
        out.check(&format!("zeros across {gap}"));
    }
}

#[test]
fn window_sizes_in_the_header() {
    // RFC 1950 section 2.2: CINFO 0 to 7 for windows of 256 to 32768 bytes,
    // and any FLEVEL. FCHECK makes the two bytes a multiple of 31.
    for info in 0..=7u32 {
        for level in 0..4u32 {
            let mut out = Deflate::started();
            out.fixed(
                true,
                &[
                    Byte(3),
                    Match {
                        length: 200,
                        distance: 1,
                    },
                ],
            );
            let (mut stream, bytes) = out.zlib();
            let header = info << 12 | 8 << 8 | level << 6;
            let header = header.next_multiple_of(31) as u16;
            stream[..2].copy_from_slice(&header.to_be_bytes());
            check_still(
                &format!("deflate window {info} level {level}"),
                &strip(&stream, bytes.len() - 1),
                &grey(&bytes[1..]),
            );
        }
    }
}

/// The stream breaks after `good` bytes: an error, or a picture that has
/// nothing where the stream gave nothing.
#[track_caller]
fn check_broken(name: &str, stream: &[u8], good: usize) {
    let width = 300;
    if let Ok(picture) = decode_picture(&strip(stream, width), MAX_PIXELS) {
        let invented = picture.image().pixels[good..]
            .iter()
            .filter(|&&pixel| pixel != 0)
            .count();
        assert_eq!(
            invented, 0,
            "{name}: pixels shown that the broken stream does not hold"
        );
    }
}

#[test]
fn broken_blocks() {
    let good = [Byte(9), Byte(8), Byte(7)];
    let mut cases: Vec<(&str, Deflate)> = Vec::new();
    let mut add = |name, build: &dyn Fn(&mut Deflate)| {
        let mut out = Deflate::started();
        out.fixed(false, &good);
        build(&mut out);
        // Bytes that would fill the picture if the error went unseen.
        out.stored(true, &[0x55; 400]);
        cases.push((name, out));
    };
    // "11 - reserved (error)" (section 3.2.3).
    add("block type 3", &|out| out.out.put(3 << 1, 3));
    // NLEN is the one's complement of LEN (3.2.4).
    add("wrong NLEN", &|out| {
        out.out.put(0, 3);
        out.out.align();
        out.out.put(400 | 400 << 16, 32);
        (0..400).for_each(|_| out.out.put(0x55, 8));
    });
    // "Literal/length values 286-287 will never actually occur" and "distance
    // codes 30-31 will never actually occur" (3.2.6).
    for code in [286, 287] {
        add("length code 286 or 287", &move |out| {
            out.fixed(false, &[Raw(code)]);
        });
    }
    for code in [30, 31] {
        add("distance code 30 or 31", &move |out| {
            out.fixed(false, &[RawDistance(code)]);
        });
    }
    // "The distance ... cannot refer past the beginning of the output stream."
    for distance in [5, 100, 32_768] {
        add("distance too far back", &move |out| {
            out.fixed(
                false,
                &[Match {
                    length: 258,
                    distance,
                }],
            );
        });
    }
    let lengths = |given: &[(usize, u32)]| {
        let mut lengths = vec![0; 286];
        given.iter().for_each(|&(at, length)| lengths[at] = length);
        lengths
    };
    // Prefix codes that are over-subscribed or incomplete (3.2.2 defines only
    // complete ones; 3.2.7 excepts the single distance code).
    let over = lengths(&[(85, 1), (86, 1), (256, 1)]);
    let gap = lengths(&[(85, 2), (256, 2)]);
    let no_end = lengths(&[(85, 1), (86, 1)]);
    let fine = lengths(&[(85, 1), (256, 2), (285, 2)]);
    add("over-subscribed literals", &|out| {
        out.header(false, &over, &[0], Lengths::Plain);
    });
    add("incomplete literals", &|out| {
        out.header(false, &gap, &[0], Lengths::Plain);
    });
    add("no end of block code", &|out| {
        out.header(false, &no_end, &[0], Lengths::Plain);
        (0..400).for_each(|_| out.out.put(0, 1));
    });
    add("over-subscribed distances", &|out| {
        out.header(false, &fine, &[1, 1, 1], Lengths::Plain);
    });
    add("incomplete distances", &|out| {
        out.header(false, &fine, &[2, 2, 2], Lengths::Plain);
    });
    // A length without any distance code to go with it.
    add("distance without codes", &|out| {
        out.header(false, &fine, &[0], Lengths::Plain);
        out.out.put(0b11, 2);
    });
    // The unused half of a single distance code.
    add("unused distance code", &|out| {
        out.header(false, &fine, &[1], Lengths::Plain);
        out.out.put(0b111, 3);
    });
    // Code 16 with no length before it.
    add("repeat of nothing", &|out| {
        out.out.put(2 << 1, 3);
        out.out.put(0, 10);
        out.out.put(0, 4);
        for length in [1, 0, 0, 1] {
            out.out.put(length, 3);
        }
        out.out.put(1, 1);
        out.out.put(0, 2);
    });
    // Repeats past the last length: 257 + 1 are wanted, 2 * 138 given.
    add("repeat past the end", &|out| {
        out.out.put(2 << 1, 3);
        out.out.put(0, 10);
        out.out.put(0, 4);
        for length in [0, 0, 1, 1] {
            out.out.put(length, 3);
        }
        for _ in 0..2 {
            out.out.put(1, 1);
            out.out.put(127, 7);
        }
    });
    // Code length codes that are over-subscribed, incomplete, or absent.
    for given in [[1, 1, 1, 1], [2, 2, 2, 0], [0, 0, 0, 0]] {
        add("broken code length code", &move |out| {
            out.out.put(2 << 1, 3);
            out.out.put(0, 14);
            given.iter().for_each(|&length| out.out.put(length, 3));
        });
    }
    for (name, out) in cases {
        let (stream, _) = out.zlib();
        check_broken(name, &stream, 3);
    }
}

#[test]
fn broken_zlib_headers() {
    // RFC 1950 section 2.3: "A compliant decompressor must check CMF, FLG ...
    // and provide an error indication if any have incorrect values". PNG 10.1
    // asks for method 8, windows up to 32768 and no preset dictionary.
    let mut out = Deflate::started();
    out.fixed(true, &[Byte(0x55); 300]);
    let (good, _) = out.zlib();
    check_still("deflate good", &strip(&good, 300), &grey(&[0x55; 300]));
    for (name, header) in [
        ("method 7", (0x7700u16).next_multiple_of(31)),
        ("method 15", (0x7f00u16).next_multiple_of(31)),
        ("window of 64 KiB", (0x8800u16).next_multiple_of(31)),
        ("check bits", 0x789d),
        ("dictionary", (0x7820u16).next_multiple_of(31)),
    ] {
        let mut stream = good.clone();
        stream[..2].copy_from_slice(&header.to_be_bytes());
        check_refused(&format!("deflate {name}"), &strip(&stream, 300));
    }
}

#[test]
fn trailing_and_missing_ends() {
    let mut out = Deflate::started();
    out.fixed(true, &[Byte(0x55); 300]);
    let (good, _) = out.zlib();
    // All pixels are there; PNG calls the check value "a cross-check" (10.1),
    // so a wrong or missing one may be refused or let pass.
    let mut wrong = good.clone();
    *wrong.last_mut().unwrap() ^= 1;
    check_survives("deflate wrong check value", &strip(&wrong, 300));
    check_survives(
        "deflate no check value",
        &strip(&good[..good.len() - 4], 300),
    );
    // More than the picture needs, in the stream or after it.
    let mut long = Deflate::started();
    long.fixed(true, &[Byte(0x55); 900]);
    check_survives("deflate too much", &strip(&long.zlib().0, 300));
    // Too little, although the stream ends well.
    let mut short = Deflate::started();
    short.fixed(true, &[Byte(0x55); 100]);
    check_broken("deflate too little", &short.zlib().0, 100);
}

#[test]
fn cut_into_pieces_anywhere() {
    // PNG 10.1: IDAT boundaries "can fall anywhere in the zlib datastream".
    let mut out = Deflate::started();
    out.stored(false, &random_bytes(20, 8));
    out.dynamic(
        false,
        &[
            Byte(1),
            Match {
                length: 100,
                distance: 21,
            },
            Byte(200),
        ],
        Lengths::Runs,
    );
    out.fixed(
        true,
        &[
            Match {
                length: 77,
                distance: 90,
            },
            Byte(4),
        ],
    );
    let (stream, bytes) = out.zlib();
    let want = grey(&bytes[1..]);
    let header = ihdr(want.width, 1, 8, GREY, 0);
    for cut in 0..=stream.len() {
        let (left, right) = stream.split_at(cut);
        let file = png(&[
            header.clone(),
            png_chunk(b"IDAT", left),
            png_chunk(b"IDAT", right),
        ]);
        check_still(&format!("deflate cut at {cut}"), &file, &want);
    }
    let mut chunks = vec![header];
    chunks.extend(stream.iter().map(|&byte| png_chunk(b"IDAT", &[byte])));
    check_still("deflate byte by byte", &png(&chunks), &want);
}

#[test]
fn compressed_by_zlib_and_others() {
    // Every PNG fixture: those of generate.py's `deflate` were packed by zlib
    // at each level, strategy, window and memory size; the rest by Pillow.
    let directory = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data");
    let mut count = 0;
    for entry in fs::read_dir(directory).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        if name.ends_with(".png") {
            let picture = decode(&name, &data(&name));
            assert_image(&name, picture.image(), &expected(&name), 0);
            count += 1;
        }
    }
    assert!(count > 60);
}

/// `data` as a bare deflate stream with copies, for spec/svg.rs.
pub fn packed(data: &[u8]) -> Vec<u8> {
    let mut symbols = Vec::new();
    let mut at = 0;
    while at < data.len() {
        // The longest match among the last few places with the same start.
        let best = (at.saturating_sub(4_000)..at)
            .map(|from| {
                let length = data[from..]
                    .iter()
                    .zip(&data[at..])
                    .take(258)
                    .take_while(|(a, b)| a == b)
                    .count();
                (length, at - from)
            })
            .max();
        match best {
            Some((length @ 3.., distance)) => {
                symbols.push(Match {
                    length: length as u32,
                    distance: distance as u32,
                });
                at += length;
            }
            _ => {
                symbols.push(Byte(data[at]));
                at += 1;
            }
        }
    }
    let mut out = Deflate::new();
    out.dynamic(true, &symbols, Lengths::Runs);
    assert_eq!(out.bytes, data);
    out.out.finish()
}

/// A hundred megabytes of spaces.
pub fn bomb() -> Vec<u8> {
    let mut lengths = vec![0; 286];
    lengths[32] = 2;
    lengths[256] = 2;
    lengths[285] = 1;
    let mut out = Deflate::new();
    out.fixed(false, &[Byte(b' ')]);
    out.header(true, &lengths, &[1], Lengths::Runs);
    for _ in 0..400_000 {
        out.out.put(0, 2); // 258 bytes from one back
    }
    out.out.put(0b11, 2);
    out.out.finish()
}
