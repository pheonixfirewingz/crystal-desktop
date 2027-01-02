//! A WebP lossless encoder that does what a test tells it to.
//!
//! Real encoders choose the transforms, codes and references themselves. This
//! one, written from RFC 9649 section 3, lets a test pick each of them, so the
//! rarely used parts of the format get tested too.

use crate::common::{Rgba, argb, chunk, webp};

/// Bits go into each byte from the least significant end (section 3.3,
/// `ReadBits`).
#[derive(Default)]
pub struct BitWriter {
    bytes: Vec<u8>,
    used: u32,
}

impl BitWriter {
    pub fn put(&mut self, value: u32, bits: u32) {
        for bit in 0..bits {
            if self.used.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= ((value >> bit & 1) as u8) << (self.used % 8);
            self.used += 1;
        }
    }

    /// Zero bits up to the next byte.
    pub fn align(&mut self) {
        self.used = self.used.next_multiple_of(8);
    }

    pub fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

/// One symbol of the pixel stream (section 3.7.2.3).
#[derive(Clone, Copy)]
pub enum Token {
    Literal(u32),
    /// A back-reference. The distance *code*, not the distance (3.6.2.2.1).
    Copy {
        length: u32,
        distance_code: u32,
    },
    Cache(u32),
}

/// How prefix codes are described (section 3.7.2.1).
#[derive(Clone, Copy, PartialEq)]
pub enum Codes {
    /// The simple form for one or two symbols, the normal form with run
    /// lengths otherwise, as encoders do.
    Usual,
    /// As `Usual`, but the two symbols of a simple code in falling order.
    SimpleSwapped,
    /// Always the normal form, every length written out.
    Plain,
    /// `Plain`, with `max_symbol` cutting off the trailing zeros.
    Counted,
    /// The normal form with repeat codes 16, 17 and 18.
    Runs,
}

/// Code lengths of a complete prefix code. A single symbol gets length 1.
pub fn code_lengths(counts: &[u32], limit: u32) -> Vec<u32> {
    let mut counts = counts.to_vec();
    loop {
        // Plain Huffman; `parent` links make depths easy to read off.
        let mut nodes: Vec<(u64, usize)> = counts
            .iter()
            .enumerate()
            .filter(|&(_, &n)| n > 0)
            .map(|(i, &n)| (u64::from(n), i))
            .collect();
        let mut lengths = vec![0; counts.len()];
        if nodes.len() == 1 {
            lengths[nodes[0].1] = 1;
            return lengths;
        }
        let mut groups: Vec<Vec<usize>> = Vec::new();
        while nodes.len() > 1 {
            nodes.sort_by_key(|&(weight, id)| (std::cmp::Reverse(weight), id));
            let mut merged = Vec::new();
            let mut weight = 0;
            for _ in 0..2 {
                let (w, id) = nodes.pop().unwrap();
                weight += w;
                if id < counts.len() {
                    merged.push(id);
                } else {
                    merged.append(&mut groups[id - counts.len()]);
                }
            }
            for &leaf in &merged {
                lengths[leaf] += 1;
            }
            nodes.push((weight, counts.len() + groups.len()));
            groups.push(merged);
        }
        if lengths.iter().all(|&length| length <= limit) {
            return lengths;
        }
        for count in counts.iter_mut().filter(|count| **count > 0) {
            *count = *count / 2 + 1;
        }
    }
}

/// Canonical codes for `lengths`, bit-reversed for writing: codes are read
/// from their most significant bit.
pub struct PrefixCode {
    pub lengths: Vec<u32>,
    pub codes: Vec<u32>,
}

impl PrefixCode {
    pub fn new(lengths: Vec<u32>) -> Self {
        let mut codes = vec![0; lengths.len()];
        let mut next = 0;
        for length in 1..=15 {
            for symbol in 0..lengths.len() {
                if lengths[symbol] == length {
                    codes[symbol] = u32::reverse_bits(next) >> (32 - length);
                    next += 1;
                }
            }
            next <<= 1;
        }
        Self { lengths, codes }
    }

    fn put(&self, out: &mut BitWriter, symbol: usize) {
        assert_ne!(self.lengths[symbol], 0, "symbol {symbol} has no code");
        // "No bits are consumed when that single leaf node tree is used."
        if self.lengths.iter().filter(|&&length| length > 0).count() > 1 {
            out.put(self.codes[symbol], self.lengths[symbol]);
        }
    }
}

const CODE_LENGTH_ORDER: [usize; 19] = [
    17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
];

/// Writes the normal description of `lengths` (section 3.7.2.1.2). The lengths
/// need not form a valid code, so that tests can write broken ones.
pub fn write_normal_code(out: &mut BitWriter, lengths: &[u32], style: Codes) {
    // (code length symbol, extra bits, how many extra bits)
    let mut symbols: Vec<(usize, u32, u32)> = Vec::new();
    let used = lengths
        .iter()
        .rposition(|&length| length > 0)
        .map_or(0, |last| last + 1)
        .max(2);
    if matches!(style, Codes::Plain | Codes::Counted) {
        let count = if style == Codes::Counted {
            used
        } else {
            lengths.len()
        };
        symbols.extend(
            lengths[..count]
                .iter()
                .map(|&length| (length as usize, 0, 0)),
        );
    } else {
        let mut at = 0;
        let mut previous = 8; // what code 16 repeats before any nonzero length
        while at < lengths.len() {
            let value = lengths[at];
            let run = lengths[at..]
                .iter()
                .take_while(|&&length| length == value)
                .count();
            let step = match (value, run) {
                (0, 11..) => {
                    symbols.push((18, run.min(138) as u32 - 11, 7));
                    run.min(138)
                }
                (0, 3..) => {
                    symbols.push((17, run as u32 - 3, 3));
                    run
                }
                (1.., 3..) if value == previous => {
                    symbols.push((16, run.min(6) as u32 - 3, 2));
                    run.min(6)
                }
                _ => {
                    symbols.push((value as usize, 0, 0));
                    1
                }
            };
            if value > 0 {
                previous = value;
            }
            at += step;
        }
    }
    let mut counts = [0; 19];
    for &(symbol, _, _) in &symbols {
        counts[symbol] += 1;
    }
    let code = PrefixCode::new(code_lengths(&counts, 7));
    out.put(0, 1); // normal code length code
    let listed = CODE_LENGTH_ORDER
        .iter()
        .rposition(|&symbol| code.lengths[symbol] > 0)
        .unwrap()
        + 1;
    let listed = listed.max(4);
    out.put(listed as u32 - 4, 4);
    for &symbol in &CODE_LENGTH_ORDER[..listed] {
        out.put(code.lengths[symbol], 3);
    }
    if style == Codes::Counted {
        out.put(1, 1);
        let bits = (used as u32 - 2).max(1).ilog2() + 1;
        let chosen = bits.div_ceil(2).max(1) * 2;
        out.put((chosen - 2) / 2, 3); // length_nbits = 2 + 2 * ReadBits(3)
        out.put(used as u32 - 2, chosen); // max_symbol = 2 + ReadBits(length_nbits)
    } else {
        out.put(0, 1);
    }
    for &(symbol, extra, extra_bits) in &symbols {
        code.put(out, symbol);
        out.put(extra, extra_bits);
    }
}

fn write_code(out: &mut BitWriter, counts: &[u32], style: Codes) -> PrefixCode {
    let mut counts = counts.to_vec();
    if counts.iter().all(|&count| count == 0) {
        counts[0] = 1; // "coded as those containing a single symbol 0"
    }
    let used: Vec<usize> = (0..counts.len())
        .filter(|&symbol| counts[symbol] > 0)
        .collect();
    let simple = matches!(style, Codes::Usual | Codes::SimpleSwapped);
    if simple && used.len() <= 2 && used.iter().all(|&symbol| symbol < 256) {
        let mut listed = used.clone();
        if style == Codes::SimpleSwapped {
            listed.reverse();
        }
        out.put(1, 1); // simple code length code
        out.put(listed.len() as u32 - 1, 1);
        let wide = listed[0] > 1;
        out.put(u32::from(wide), 1);
        out.put(listed[0] as u32, if wide { 8 } else { 1 });
        if let Some(&second) = listed.get(1) {
            out.put(second as u32, 8);
        }
        let mut lengths = vec![0; counts.len()];
        for symbol in used {
            lengths[symbol] = 1;
        }
        return PrefixCode::new(lengths);
    }
    let lengths = code_lengths(&counts, 15);
    write_normal_code(out, &lengths, style);
    PrefixCode::new(lengths)
}

/// `(prefix code, extra bits value, number of extra bits)` for a length or a
/// distance code: the inverse of the pseudocode in section 3.6.2.2.
fn lz77_prefix(value: u32) -> (usize, u32, u32) {
    if value <= 4 {
        return (value as usize - 1, 0, 0);
    }
    let rest = value - 1;
    let high = rest.ilog2();
    let second = rest >> (high - 1) & 1;
    let extra_bits = high - 1;
    (
        (2 * high + second) as usize,
        rest & ((1 << extra_bits) - 1),
        extra_bits,
    )
}

/// Meta prefix codes (section 3.7.2.2): which code group each block uses.
pub struct Meta {
    pub prefix_bits: u32,
    pub groups: Vec<u32>,
}

/// Writes `color-cache-info [meta-prefix] data` (section 3.8.3). `main` is
/// false for the sub-images, which have no meta prefix bit.
fn write_pixels(
    out: &mut BitWriter,
    width: u32,
    tokens: &[Token],
    cache_bits: u32,
    meta: Option<&Meta>,
    main: bool,
    codes: Codes,
) {
    out.put(u32::from(cache_bits > 0), 1);
    if cache_bits > 0 {
        out.put(cache_bits, 4);
    }
    if main {
        out.put(u32::from(meta.is_some()), 1);
        if let Some(meta) = meta {
            out.put(meta.prefix_bits - 2, 3);
            // The group's low byte is in green, its high byte in red.
            let entropy: Vec<Token> = meta
                .groups
                .iter()
                .map(|&group| Token::Literal(0xff00_0000 | group << 8))
                .collect();
            write_pixels(
                out,
                width.div_ceil(1 << meta.prefix_bits),
                &entropy,
                0,
                None,
                false,
                codes,
            );
        }
    }
    let group_at = |position: u32| match meta {
        None => 0,
        Some(meta) => {
            let (x, y) = (position % width, position / width);
            let columns = width.div_ceil(1 << meta.prefix_bits);
            meta.groups[((y >> meta.prefix_bits) * columns + (x >> meta.prefix_bits)) as usize]
                as usize
        }
    };
    let groups = meta.map_or(0, |meta| *meta.groups.iter().max().unwrap()) as usize + 1;
    let green_size = 256 + 24 + if cache_bits > 0 { 1 << cache_bits } else { 0 };
    let mut counts: Vec<[Vec<u32>; 5]> = (0..groups)
        .map(|_| [green_size, 256, 256, 256, 40].map(|size| vec![0; size]))
        .collect();
    let mut position = 0;
    for token in tokens {
        let count = &mut counts[group_at(position)];
        match *token {
            Token::Literal(pixel) => {
                let [a, r, g, b] = pixel.to_be_bytes();
                for (code, value) in [g, r, b, a].into_iter().enumerate() {
                    count[code][usize::from(value)] += 1;
                }
                position += 1;
            }
            Token::Copy {
                length,
                distance_code,
            } => {
                count[0][256 + lz77_prefix(length).0] += 1;
                count[4][lz77_prefix(distance_code).0] += 1;
                position += length;
            }
            Token::Cache(index) => {
                count[0][256 + 24 + index as usize] += 1;
                position += 1;
            }
        }
    }
    let written: Vec<[PrefixCode; 5]> = counts
        .iter()
        .map(|group| std::array::from_fn(|code| write_code(out, &group[code], codes)))
        .collect();
    position = 0;
    for token in tokens {
        let group = &written[group_at(position)];
        match *token {
            Token::Literal(pixel) => {
                let [a, r, g, b] = pixel.to_be_bytes();
                for (code, value) in [g, r, b, a].into_iter().enumerate() {
                    group[code].put(out, usize::from(value));
                }
                position += 1;
            }
            Token::Copy {
                length,
                distance_code,
            } => {
                let (symbol, extra, bits) = lz77_prefix(length);
                group[0].put(out, 256 + symbol);
                out.put(extra, bits);
                let (symbol, extra, bits) = lz77_prefix(distance_code);
                group[4].put(out, symbol);
                out.put(extra, bits);
                position += length;
            }
            Token::Cache(index) => {
                group[0].put(out, 256 + 24 + index as usize);
                position += 1;
            }
        }
    }
}

pub fn literals(pixels: &[u32]) -> Vec<Token> {
    pixels.iter().map(|&pixel| Token::Literal(pixel)).collect()
}

/// The colour cache of section 3.6.2.3.
pub struct ColorCache {
    bits: u32,
    colors: Vec<u32>,
}

impl ColorCache {
    pub fn new(bits: u32) -> Self {
        Self {
            bits,
            colors: vec![0; 1 << bits],
        }
    }

    pub fn index(&self, color: u32) -> u32 {
        color.wrapping_mul(0x1e35_a7bd) >> (32 - self.bits)
    }

    /// The token for `color`: a cache code if the cache holds it.
    pub fn token(&mut self, color: u32) -> Token {
        let index = self.index(color);
        let hit = self.colors[index as usize] == color;
        self.colors[index as usize] = color;
        if hit {
            Token::Cache(index)
        } else {
            Token::Literal(color)
        }
    }
}

/// A lossless picture under construction. The caller applies the forward
/// transforms to its pixels and calls the matching method for each, in the
/// order applied, then writes the pixels.
pub struct Lossless {
    pub out: BitWriter,
    /// Current width: a palette with pixel bundling narrows it (3.5.4).
    pub width: u32,
    pub height: u32,
    pub codes: Codes,
}

impl Lossless {
    pub fn new(width: u32, height: u32) -> Self {
        Self::with_header(width, height, 1, 0)
    }

    /// The image header (section 3.4) after the signature byte.
    pub fn with_header(width: u32, height: u32, alpha_is_used: u32, version: u32) -> Self {
        let mut this = Self::headerless(width, height);
        this.out.put(0x2f, 8);
        this.out.put(width - 1, 14);
        this.out.put(height - 1, 14);
        this.out.put(alpha_is_used, 1);
        this.out.put(version, 3);
        this
    }

    /// An image stream without a header, as 'ALPH' holds it (2.7.1.2).
    pub fn headerless(width: u32, height: u32) -> Self {
        Self {
            out: BitWriter::default(),
            width,
            height,
            codes: Codes::Usual,
        }
    }

    pub fn codes(mut self, codes: Codes) -> Self {
        self.codes = codes;
        self
    }

    fn sub_image(&mut self, width: u32, pixels: &[u32]) {
        write_pixels(
            &mut self.out,
            width,
            &literals(pixels),
            0,
            None,
            false,
            self.codes,
        );
    }

    fn blocks(&self, size_bits: u32) -> (u32, u32) {
        (
            self.width.div_ceil(1 << size_bits),
            self.height.div_ceil(1 << size_bits),
        )
    }

    /// Writes a predictor transform and turns `pixels` into its residuals.
    /// `mode` gives the prediction mode of each block column and row.
    pub fn predictor(
        &mut self,
        pixels: &mut [u32],
        size_bits: u32,
        mode: impl Fn(u32, u32) -> u32,
    ) {
        let (columns, rows) = self.blocks(size_bits);
        self.out.put(1, 1);
        self.out.put(0, 2);
        self.out.put(size_bits - 2, 3);
        // Only green matters; the rest is filled to check that.
        let modes: Vec<u32> = (0..rows)
            .flat_map(|y| (0..columns).map(move |x| (x, y)))
            .map(|(x, y)| 0xff00_0000 | (x * 3 % 256) << 16 | mode(x, y) << 8 | (y & 255))
            .collect();
        self.sub_image(columns, &modes);
        let source = pixels.to_vec();
        for (at, residual) in pixels.iter_mut().enumerate() {
            let (x, y) = (at as u32 % self.width, at as u32 / self.width);
            let predicted = predict(
                &source,
                self.width,
                x,
                y,
                mode(x >> size_bits, y >> size_bits),
            );
            *residual = per_channel([source[at], predicted], |[p, q]| p - q);
        }
    }

    /// Writes a colour transform and applies it. `element` gives each block's
    /// `[green_to_red, green_to_blue, red_to_blue]`.
    pub fn color(
        &mut self,
        pixels: &mut [u32],
        size_bits: u32,
        element: impl Fn(u32, u32) -> [i8; 3],
    ) {
        let (columns, rows) = self.blocks(size_bits);
        self.out.put(1, 1);
        self.out.put(1, 2);
        self.out.put(size_bits - 2, 3);
        let elements: Vec<u32> = (0..rows)
            .flat_map(|y| (0..columns).map(move |x| (x, y)))
            .map(|(x, y)| {
                let [green_to_red, green_to_blue, red_to_blue] = element(x, y).map(|v| v as u8);
                u32::from_be_bytes([255, red_to_blue, green_to_blue, green_to_red])
            })
            .collect();
        self.sub_image(columns, &elements);
        for (at, pixel) in pixels.iter_mut().enumerate() {
            let (x, y) = (at as u32 % self.width, at as u32 / self.width);
            let [green_to_red, green_to_blue, red_to_blue] =
                element(x >> size_bits, y >> size_bits);
            let [a, r, g, b] = pixel.to_be_bytes();
            let delta = |t: i8, c: u8| (i32::from(t) * i32::from(c as i8)) >> 5;
            let new_red = i32::from(r) - delta(green_to_red, g);
            // Blue uses the red from before the transform.
            let new_blue = i32::from(b) - delta(green_to_blue, g) - delta(red_to_blue, r);
            *pixel = u32::from_be_bytes([a, new_red as u8, g, new_blue as u8]);
        }
    }

    pub fn subtract_green(&mut self, pixels: &mut [u32]) {
        self.out.put(1, 1);
        self.out.put(2, 2);
        for pixel in pixels {
            let [a, r, g, b] = pixel.to_be_bytes();
            *pixel = u32::from_be_bytes([a, r.wrapping_sub(g), g, b.wrapping_sub(g)]);
        }
    }

    /// Writes a colour indexing transform with `table` and packs `indices`,
    /// returning the bundled pixels and narrowing the picture (section 3.5.4).
    pub fn palette(&mut self, table: &[u32], indices: &[u8]) -> Vec<u32> {
        self.out.put(1, 1);
        self.out.put(3, 2);
        self.out.put(table.len() as u32 - 1, 8);
        let mut previous = 0;
        let mut deltas = Vec::new();
        for &color in table {
            deltas.push(per_channel([color, previous], |[p, q]| p - q));
            previous = color;
        }
        self.sub_image(table.len() as u32, &deltas);
        let width_bits = match table.len() {
            1..=2 => 3,
            3..=4 => 2,
            5..=16 => 1,
            _ => 0,
        };
        let bits_per_index = 8 >> width_bits;
        let bundled = indices
            .chunks(self.width as usize)
            .flat_map(|row| row.chunks(1 << width_bits))
            .map(|group| {
                let green = group
                    .iter()
                    .rev()
                    .fold(0, |sum, &index| sum << bits_per_index | u32::from(index));
                0xff00_0000 | green << 8
            })
            .collect();
        self.width = self.width.div_ceil(1 << width_bits);
        bundled
    }

    /// Ends the transforms and writes the pixels.
    pub fn pixels(mut self, tokens: &[Token], cache_bits: u32, meta: Option<&Meta>) -> Vec<u8> {
        self.out.put(0, 1);
        write_pixels(
            &mut self.out,
            self.width,
            tokens,
            cache_bits,
            meta,
            true,
            self.codes,
        );
        self.out.finish()
    }

    pub fn finish(self, pixels: &[u32]) -> Vec<u8> {
        self.pixels(&literals(pixels), 0, None)
    }
}

/// A complete file around a 'VP8L' payload.
pub fn lossless_file(payload: &[u8]) -> Vec<u8> {
    webp(&[chunk(b"VP8L", payload)])
}

/// `image` as a 'VP8L' payload without any transform.
pub fn plain_lossless(image: &Rgba) -> Vec<u8> {
    Lossless::new(image.width, image.height).finish(&argb_pixels(image))
}

pub fn argb_pixels(image: &Rgba) -> Vec<u32> {
    image.pixels.iter().map(|&pixel| argb(pixel)).collect()
}

/// Applies `f` to each channel; the result wraps to 8 bits.
fn per_channel<const N: usize>(pixels: [u32; N], f: impl Fn([i32; N]) -> i32) -> u32 {
    let bytes = pixels.map(u32::to_be_bytes);
    u32::from_be_bytes(std::array::from_fn(|channel| {
        f(bytes.map(|b| i32::from(b[channel]))) as u8
    }))
}

/// The predicted value of a pixel (section 3.5.1, table 2 and the border
/// rules after it), from the picture's true pixels.
fn predict(pixels: &[u32], width: u32, x: u32, y: u32, mode: u32) -> u32 {
    let at = (y * width + x) as usize;
    let row = width as usize;
    match (x, y) {
        (0, 0) => return 0xff00_0000,
        (_, 0) => return pixels[at - 1],
        (0, _) => return pixels[at - row],
        _ => {}
    }
    let left = pixels[at - 1];
    let top = pixels[at - row];
    let top_left = pixels[at - row - 1];
    // "The leftmost pixel on the same row as the current pixel is instead used
    // as the TR-pixel" on the rightmost column.
    let top_right = if x == width - 1 {
        pixels[(y * width) as usize]
    } else {
        pixels[at - row + 1]
    };
    let average = |a, b| per_channel([a, b], |[a, b]| (a + b) / 2);
    match mode {
        0 => 0xff00_0000,
        1 => left,
        2 => top,
        3 => top_right,
        4 => top_left,
        5 => average(average(left, top_right), top),
        6 => average(left, top_left),
        7 => average(left, top),
        8 => average(top_left, top),
        9 => average(top, top_right),
        10 => average(average(left, top_left), average(top, top_right)),
        11 => {
            let distance = |to: u32| -> i32 {
                (0..4)
                    .map(|channel| {
                        let part = |pixel: u32| i32::from(pixel.to_be_bytes()[channel]);
                        (part(left) + part(top) - part(top_left) - part(to)).abs()
                    })
                    .sum()
            };
            if distance(left) < distance(top) {
                left
            } else {
                top
            }
        }
        12 => per_channel([left, top, top_left], |[l, t, tl]| {
            (l + t - tl).clamp(0, 255)
        }),
        13 => per_channel([average(left, top), top_left], |[a, b]| {
            (a + (a - b) / 2).clamp(0, 255)
        }),
        _ => unreachable!("mode {mode} is not defined"),
    }
}

/// Distance codes 1 to 120 as `(xi, yi)`: that many columns to the left and
/// rows up (figure 20, copied from the RFC's text by a script).
#[rustfmt::skip]
pub const DISTANCE_MAP: [(i32, i32); 120] = [
    (0, 1), (1, 0), (1, 1), (-1, 1), (0, 2), (2, 0), (1, 2), (-1, 2), (2, 1), (-2, 1),
    (2, 2), (-2, 2), (0, 3), (3, 0), (1, 3), (-1, 3), (3, 1), (-3, 1), (2, 3), (-2, 3),
    (3, 2), (-3, 2), (0, 4), (4, 0), (1, 4), (-1, 4), (4, 1), (-4, 1), (3, 3), (-3, 3),
    (2, 4), (-2, 4), (4, 2), (-4, 2), (0, 5), (3, 4), (-3, 4), (4, 3), (-4, 3), (5, 0),
    (1, 5), (-1, 5), (5, 1), (-5, 1), (2, 5), (-2, 5), (5, 2), (-5, 2), (4, 4), (-4, 4),
    (3, 5), (-3, 5), (5, 3), (-5, 3), (0, 6), (6, 0), (1, 6), (-1, 6), (6, 1), (-6, 1),
    (2, 6), (-2, 6), (6, 2), (-6, 2), (4, 5), (-4, 5), (5, 4), (-5, 4), (3, 6), (-3, 6),
    (6, 3), (-6, 3), (0, 7), (7, 0), (1, 7), (-1, 7), (5, 5), (-5, 5), (7, 1), (-7, 1),
    (4, 6), (-4, 6), (6, 4), (-6, 4), (2, 7), (-2, 7), (7, 2), (-7, 2), (3, 7), (-3, 7),
    (7, 3), (-7, 3), (5, 6), (-5, 6), (6, 5), (-6, 5), (8, 0), (4, 7), (-4, 7), (7, 4),
    (-7, 4), (8, 1), (8, 2), (6, 6), (-6, 6), (8, 3), (5, 7), (-5, 7), (7, 5), (-7, 5),
    (8, 4), (6, 7), (-6, 7), (7, 6), (-7, 6), (8, 5), (7, 7), (-7, 7), (8, 6), (8, 7),
];
