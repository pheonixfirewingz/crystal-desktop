//! The WebP lossless bitstream (`VP8L`), RFC 9649 section 3: prefix-coded
//! ARGB with LZ77 references, a colour cache, and up to four transforms.
//! Also reads the headerless form that `ALPH` chunks use.

use super::{invalid, unsupported};
use std::io;

const LITERALS: usize = 256;
const LENGTH_CODES: usize = 24;
const DISTANCE_CODES: usize = 40;
/// Longest prefix code.
const MAX_CODE_LENGTH: usize = 15;
/// Codes up to this length are found with one table lookup.
const ROOT_BITS: u32 = 8;
/// Most prefix table entries one picture may build (32 MiB). A real picture
/// uses a few thousand; a crafted one could ask for 65536 groups.
const MAX_TABLE_ENTRIES: usize = 8 << 20;

/// Section 3.7.2.1.2: the order code length code lengths are stored in.
const CODE_LENGTH_ORDER: [usize; 19] = [
    17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
];

/// Section 3.6.2.2.1: the nearby pixels distance codes 1 to 120 stand for,
/// as (columns to the left, rows up).
const NEARBY: [(i32, i32); 120] = [
    (0, 1),
    (1, 0),
    (1, 1),
    (-1, 1),
    (0, 2),
    (2, 0),
    (1, 2),
    (-1, 2),
    (2, 1),
    (-2, 1),
    (2, 2),
    (-2, 2),
    (0, 3),
    (3, 0),
    (1, 3),
    (-1, 3),
    (3, 1),
    (-3, 1),
    (2, 3),
    (-2, 3),
    (3, 2),
    (-3, 2),
    (0, 4),
    (4, 0),
    (1, 4),
    (-1, 4),
    (4, 1),
    (-4, 1),
    (3, 3),
    (-3, 3),
    (2, 4),
    (-2, 4),
    (4, 2),
    (-4, 2),
    (0, 5),
    (3, 4),
    (-3, 4),
    (4, 3),
    (-4, 3),
    (5, 0),
    (1, 5),
    (-1, 5),
    (5, 1),
    (-5, 1),
    (2, 5),
    (-2, 5),
    (5, 2),
    (-5, 2),
    (4, 4),
    (-4, 4),
    (3, 5),
    (-3, 5),
    (5, 3),
    (-5, 3),
    (0, 6),
    (6, 0),
    (1, 6),
    (-1, 6),
    (6, 1),
    (-6, 1),
    (2, 6),
    (-2, 6),
    (6, 2),
    (-6, 2),
    (4, 5),
    (-4, 5),
    (5, 4),
    (-5, 4),
    (3, 6),
    (-3, 6),
    (6, 3),
    (-6, 3),
    (0, 7),
    (7, 0),
    (1, 7),
    (-1, 7),
    (5, 5),
    (-5, 5),
    (7, 1),
    (-7, 1),
    (4, 6),
    (-4, 6),
    (6, 4),
    (-6, 4),
    (2, 7),
    (-2, 7),
    (7, 2),
    (-7, 2),
    (3, 7),
    (-3, 7),
    (7, 3),
    (-7, 3),
    (5, 6),
    (-5, 6),
    (6, 5),
    (-6, 5),
    (8, 0),
    (4, 7),
    (-4, 7),
    (7, 4),
    (-7, 4),
    (8, 1),
    (8, 2),
    (6, 6),
    (-6, 6),
    (8, 3),
    (5, 7),
    (-5, 7),
    (7, 5),
    (-7, 5),
    (8, 4),
    (6, 7),
    (-6, 7),
    (7, 6),
    (-7, 6),
    (8, 5),
    (7, 7),
    (-7, 7),
    (8, 6),
    (8, 7),
];

/// Reads bits least significant first. Past the end it yields zeros and
/// remembers that it did, so the inner loop needs no error path.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    buffer: u64,
    count: u32,
    overrun: bool,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            at: 0,
            buffer: 0,
            count: 0,
            overrun: false,
        }
    }

    /// Makes at least 32 bits available to [`Self::peek`].
    fn refill(&mut self) {
        if self.count >= 32 {
            return;
        }
        if let Some(word) = self.data.get(self.at..self.at + 4) {
            let word = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
            self.buffer |= u64::from(word) << self.count;
            self.at += 4;
            self.count += 32;
            return;
        }
        while self.count < 32 {
            match self.data.get(self.at) {
                Some(&byte) => {
                    self.buffer |= u64::from(byte) << self.count;
                    self.at += 1;
                    self.count += 8;
                }
                None => break,
            }
        }
    }

    fn peek(&self) -> u32 {
        self.buffer as u32
    }

    fn skip(&mut self, bits: u32) {
        if bits > self.count {
            self.overrun = true;
            self.buffer = 0;
            self.count = 0;
        } else {
            self.buffer >>= bits;
            self.count -= bits;
        }
    }

    /// The next `bits` (at most 24) as a number.
    fn read(&mut self, bits: u32) -> u32 {
        self.refill();
        let value = self.peek() & ((1 << bits) - 1);
        self.skip(bits);
        value
    }

    fn check(&self) -> io::Result<()> {
        if self.overrun {
            Err(invalid("The WebP data ends early."))
        } else {
            Ok(())
        }
    }
}

/// A canonical prefix code as a lookup table. The first `1 << root` entries
/// are indexed by the next bits; codes longer than [`ROOT_BITS`] continue in
/// a second table. An entry holds the code length in its low byte and the
/// symbol above it, or [`Self::LINK`], the second table's index bits, and
/// its offset.
struct PrefixCode {
    root: u32,
    table: Vec<u32>,
}

impl PrefixCode {
    const LINK: u32 = 0x80;

    fn new(lengths: &[u8]) -> io::Result<Self> {
        let mut counts = [0u32; MAX_CODE_LENGTH + 1];
        for &length in lengths {
            counts[usize::from(length)] += 1;
        }
        counts[0] = 0;
        let used: u32 = counts.iter().sum();
        if used == 1 {
            // A single symbol takes no bits.
            let symbol = lengths.iter().position(|&length| length > 0).unwrap_or(0);
            return Ok(Self::single(symbol as u32));
        }
        let space: u32 = (1..=MAX_CODE_LENGTH)
            .map(|length| counts[length] << (MAX_CODE_LENGTH - length))
            .sum();
        if space != 1 << MAX_CODE_LENGTH {
            return Err(invalid("The WebP picture has a bad prefix code."));
        }
        let longest = (1..=MAX_CODE_LENGTH)
            .rev()
            .find(|&length| counts[length] > 0)
            .unwrap_or(1) as u32;
        let root = longest.min(ROOT_BITS);
        let mut next = [0u32; MAX_CODE_LENGTH + 2];
        for length in 1..=MAX_CODE_LENGTH {
            next[length + 1] = (next[length] + counts[length]) << 1;
        }
        // Each used symbol's length and code, first bit lowest.
        let codes: Vec<(u32, u32, u32)> = lengths
            .iter()
            .enumerate()
            .filter(|&(_, &length)| length > 0)
            .map(|(symbol, &length)| {
                let code = next[usize::from(length)];
                next[usize::from(length)] += 1;
                let length = u32::from(length);
                (symbol as u32, length, code.reverse_bits() >> (32 - length))
            })
            .collect();
        let mut table = vec![0u32; 1 << root];
        if longest > root {
            // How far past the root each second table must reach.
            let mut extra = vec![0u32; 1 << root];
            for &(_, length, code) in &codes {
                let slot = &mut extra[(code & ((1 << root) - 1)) as usize];
                *slot = (*slot).max(length.saturating_sub(root));
            }
            for (slot, &bits) in extra.iter().enumerate() {
                if bits > 0 {
                    table[slot] = (table.len() as u32) << 8 | Self::LINK | bits;
                    table.resize(table.len() + (1 << bits), 0);
                }
            }
        }
        for (symbol, length, code) in codes {
            let entry = symbol << 8 | length;
            if length <= root {
                for slot in (code as usize..1 << root).step_by(1 << length) {
                    table[slot] = entry;
                }
            } else {
                let link = table[(code & ((1 << root) - 1)) as usize];
                let (offset, bits) = ((link >> 8) as usize, link & 0x7f);
                for slot in ((code >> root) as usize..1 << bits).step_by(1 << (length - root)) {
                    table[offset + slot] = entry;
                }
            }
        }
        Ok(Self { root, table })
    }

    fn single(symbol: u32) -> Self {
        Self {
            root: 0,
            table: vec![symbol << 8],
        }
    }

    /// The next symbol. The caller has refilled `bits`.
    #[inline(always)]
    fn read(&self, bits: &mut Bits<'_>) -> u32 {
        let next = bits.peek();
        let mut entry = self.table[(next & ((1 << self.root) - 1)) as usize];
        if entry & Self::LINK != 0 {
            let slot = (next >> self.root) & ((1 << (entry & 0x7f)) - 1);
            entry = self.table[((entry >> 8) + slot) as usize];
        }
        bits.skip(entry & 0xff);
        entry >> 8
    }
}

/// Section 3.7.2.1: reads the code lengths of an `alphabet`-symbol code.
fn read_prefix_code(bits: &mut Bits<'_>, alphabet: usize) -> io::Result<PrefixCode> {
    if bits.read(1) == 1 {
        let two = bits.read(1) == 1;
        let wide = bits.read(1) == 1;
        let first = bits.read(if wide { 8 } else { 1 }) as usize;
        let mut lengths = [0u8; LITERALS];
        lengths[first] = 1;
        if two {
            lengths[bits.read(8) as usize] = 1;
        }
        // The distance alphabet is smaller than a stored symbol can say.
        if lengths.iter().skip(alphabet).any(|&length| length > 0) {
            return Err(invalid("The WebP picture has a bad prefix code."));
        }
        return PrefixCode::new(&lengths);
    }
    let stored = 4 + bits.read(4) as usize;
    let mut length_lengths = [0u8; 19];
    for &position in &CODE_LENGTH_ORDER[..stored] {
        length_lengths[position] = bits.read(3) as u8;
    }
    let length_code = PrefixCode::new(&length_lengths)?;
    let mut remaining = alphabet;
    if bits.read(1) == 1 {
        let width = 2 + 2 * bits.read(3);
        remaining = 2 + bits.read(width) as usize;
        if remaining > alphabet {
            return Err(invalid("The WebP picture has a bad prefix code."));
        }
    }
    let mut lengths = vec![0u8; alphabet];
    let mut at = 0;
    let mut previous = 8;
    while at < alphabet && remaining > 0 {
        remaining -= 1;
        bits.refill();
        let (length, repeat) = match length_code.read(bits) {
            16 => (previous, 3 + bits.read(2) as usize),
            17 => (0, 3 + bits.read(3) as usize),
            18 => (0, 11 + bits.read(7) as usize),
            length => {
                if length > 0 {
                    previous = length as u8;
                }
                (length as u8, 1)
            }
        };
        let run = lengths
            .get_mut(at..at + repeat)
            .ok_or_else(|| invalid("The WebP picture has a bad prefix code."))?;
        run.fill(length);
        at += repeat;
    }
    bits.check()?;
    PrefixCode::new(&lengths)
}

/// Section 3.7.2: the five codes one part of the picture is read with.
struct CodeGroup {
    /// Green, reference lengths, and colour cache indices.
    green: PrefixCode,
    red: PrefixCode,
    blue: PrefixCode,
    alpha: PrefixCode,
    distance: PrefixCode,
}

impl CodeGroup {
    fn read(bits: &mut Bits<'_>, cache_size: usize) -> io::Result<Self> {
        Ok(Self {
            green: read_prefix_code(bits, LITERALS + LENGTH_CODES + cache_size)?,
            red: read_prefix_code(bits, LITERALS)?,
            blue: read_prefix_code(bits, LITERALS)?,
            alpha: read_prefix_code(bits, LITERALS)?,
            distance: read_prefix_code(bits, DISTANCE_CODES)?,
        })
    }

    fn entries(&self) -> usize {
        [
            &self.green,
            &self.red,
            &self.blue,
            &self.alpha,
            &self.distance,
        ]
        .iter()
        .map(|code| code.table.len())
        .sum()
    }
}

/// Section 3.6.2.3: recently used colours, found by hash.
struct ColorCache {
    colors: Vec<u32>,
    shift: u32,
}

impl ColorCache {
    fn insert(&mut self, color: u32) {
        let slot = color.wrapping_mul(0x1e35_a7bd) >> self.shift;
        self.colors[slot as usize] = color;
    }
}

/// Section 3.6.2.2: a length or distance from its prefix code.
fn read_length(bits: &mut Bits<'_>, code: u32) -> usize {
    if code < 4 {
        return code as usize + 1;
    }
    let extra = (code - 2) >> 1;
    let offset = (2 + (code & 1)) << extra;
    (offset + bits.read(extra) + 1) as usize
}

/// How many `1 << bits` blocks cover `size`.
fn blocks(size: usize, bits: u32) -> usize {
    size.div_ceil(1 << bits)
}

/// Section 3.7: an entropy-coded image of `width`×`height` pixels. Only the
/// picture itself (`main`) may vary its codes across the image.
fn read_image(
    bits: &mut Bits<'_>,
    width: usize,
    height: usize,
    main: bool,
) -> io::Result<Vec<u32>> {
    let mut cache = None;
    if bits.read(1) == 1 {
        let size_bits = bits.read(4);
        if !(1..=11).contains(&size_bits) {
            return Err(invalid("The WebP picture has a bad colour cache."));
        }
        cache = Some(ColorCache {
            colors: vec![0; 1 << size_bits],
            shift: 32 - size_bits,
        });
    }
    let cache_size = cache.as_ref().map_or(0, |cache| cache.colors.len());

    // The group each block uses, as an index into `groups`.
    let mut block_bits = 0;
    let mut group_of_block = Vec::new();
    let mut groups = Vec::new();
    if main && bits.read(1) == 1 {
        block_bits = bits.read(3) + 2;
        group_of_block = read_image(
            bits,
            blocks(width, block_bits),
            blocks(height, block_bits),
            false,
        )?;
        for pixel in &mut group_of_block {
            *pixel = (*pixel >> 8) & 0xffff;
        }
        let stored = group_of_block.iter().max().map_or(1, |&max| max + 1);
        // Keep only the groups in use; the others are read and dropped.
        let mut kept = vec![None; stored as usize];
        for &group in &group_of_block {
            kept[group as usize] = Some(0u32);
        }
        let mut entries = 0;
        for slot in &mut kept {
            let group = CodeGroup::read(bits, cache_size)?;
            if let Some(index) = slot {
                *index = groups.len() as u32;
                entries += group.entries();
                if entries > MAX_TABLE_ENTRIES {
                    return Err(unsupported("The WebP picture uses too many prefix codes."));
                }
                groups.push(group);
            }
        }
        for group in &mut group_of_block {
            *group = kept[*group as usize].unwrap_or(0);
        }
    } else {
        groups.push(CodeGroup::read(bits, cache_size)?);
    }
    bits.check()?;

    let total = width * height;
    let blocks_wide = blocks(width, block_bits);
    let mut pixels: Vec<u32> = Vec::with_capacity(total);
    let mut group = &groups[0];
    // Where the current group must be looked up again.
    let mut group_end = 0;
    while pixels.len() < total {
        if pixels.len() >= group_end {
            bits.check()?;
            let (x, y) = (pixels.len() % width, pixels.len() / width);
            if group_of_block.is_empty() {
                group_end = (y + 1) * width;
            } else {
                let block = (y >> block_bits) * blocks_wide + (x >> block_bits);
                group = &groups[group_of_block[block] as usize];
                let end = ((x >> block_bits) + 1) << block_bits;
                group_end = y * width + end.min(width);
            }
        }
        bits.refill();
        let symbol = group.green.read(bits) as usize;
        if symbol < LITERALS {
            let red = group.red.read(bits);
            bits.refill();
            let blue = group.blue.read(bits);
            let alpha = group.alpha.read(bits);
            let color = alpha << 24 | red << 16 | (symbol as u32) << 8 | blue;
            if let Some(cache) = &mut cache {
                cache.insert(color);
            }
            pixels.push(color);
        } else if symbol < LITERALS + LENGTH_CODES {
            let length = read_length(bits, (symbol - LITERALS) as u32);
            bits.refill();
            let code = group.distance.read(bits);
            let code = read_length(bits, code);
            let distance = match code.checked_sub(NEARBY.len() + 1) {
                Some(past) => past + 1,
                None => {
                    let (left, up) = NEARBY[code - 1];
                    (left as isize + up as isize * width as isize).max(1) as usize
                }
            };
            let start = pixels
                .len()
                .checked_sub(distance)
                .filter(|_| length <= total - pixels.len())
                .ok_or_else(|| invalid("The WebP picture refers outside itself."))?;
            // The source may overlap what is being written.
            for at in start..start + length {
                let color = pixels[at];
                if let Some(cache) = &mut cache {
                    cache.insert(color);
                }
                pixels.push(color);
            }
        } else {
            // Symbols stop at the cache's size, so there is a cache here.
            let color = cache
                .as_ref()
                .and_then(|cache| cache.colors.get(symbol - LITERALS - LENGTH_CODES))
                .copied()
                .ok_or_else(|| invalid("The WebP picture has a bad colour cache."))?;
            if let Some(cache) = &mut cache {
                cache.insert(color);
            }
            pixels.push(color);
        }
    }
    bits.check()?;
    Ok(pixels)
}

/// Section 3.5: what was done to the picture before it was coded.
enum Transform {
    Predictor { bits: u32, modes: Vec<u32> },
    Color { bits: u32, elements: Vec<u32> },
    SubtractGreen,
    Palette { bits: u32, colors: Vec<u32> },
}

/// Adds two pixels channel by channel, each modulo 256.
#[inline(always)]
fn add(a: u32, b: u32) -> u32 {
    let alpha_green = (a & 0xff00_ff00).wrapping_add(b & 0xff00_ff00) & 0xff00_ff00;
    let red_blue = ((a & 0x00ff_00ff) + (b & 0x00ff_00ff)) & 0x00ff_00ff;
    alpha_green | red_blue
}

/// The average of two pixels channel by channel, rounded down.
#[inline(always)]
fn average(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xfefe_fefe) >> 1) + (a & b)
}

/// Applies `change` to each channel of three pixels.
#[inline(always)]
fn channels(a: u32, b: u32, c: u32, change: impl Fn(i32, i32, i32) -> i32) -> u32 {
    let (a, b, c) = (a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes());
    u32::from_le_bytes(std::array::from_fn(|i| {
        change(i32::from(a[i]), i32::from(b[i]), i32::from(c[i])).clamp(0, 255) as u8
    }))
}

/// The left or top pixel, whichever is nearer to `left + top - top_left`.
#[inline(always)]
fn select(left: u32, top: u32, top_left: u32) -> u32 {
    let (l, t, c) = (
        left.to_le_bytes(),
        top.to_le_bytes(),
        top_left.to_le_bytes(),
    );
    // |prediction - left| is |top - top_left|, and the other way round.
    let distance = |a: [u8; 4]| -> u32 { (0..4).map(|i| u32::from(a[i].abs_diff(c[i]))).sum() };
    if distance(t) < distance(l) { left } else { top }
}

/// Section 3.5.1: adds the prediction to pixels `start..end` of the row
/// beginning at `row`, which is neither the first row nor column 0.
fn predict(pixels: &mut [u32], width: usize, start: usize, end: usize, mode: u32) {
    #[inline(always)]
    fn run(
        pixels: &mut [u32],
        width: usize,
        start: usize,
        end: usize,
        // Left, top, top right, top left.
        prediction: impl Fn(u32, u32, u32, u32) -> u32,
    ) {
        let (above, current) = pixels.split_at_mut(start);
        // Runs on into this row, so the last column's top right is the
        // row's own first pixel, as the format defines.
        let above = &above[start - width - 1..];
        let mut left = above[width];
        for (at, pixel) in current[..end - start].iter_mut().enumerate() {
            left = add(
                *pixel,
                prediction(left, above[at + 1], above[at + 2], above[at]),
            );
            *pixel = left;
        }
    }
    match mode {
        1 => run(pixels, width, start, end, |l, _, _, _| l),
        2 => run(pixels, width, start, end, |_, t, _, _| t),
        3 => run(pixels, width, start, end, |_, _, tr, _| tr),
        4 => run(pixels, width, start, end, |_, _, _, tl| tl),
        5 => run(pixels, width, start, end, |l, t, tr, _| {
            average(average(l, tr), t)
        }),
        6 => run(pixels, width, start, end, |l, _, _, tl| average(l, tl)),
        7 => run(pixels, width, start, end, |l, t, _, _| average(l, t)),
        8 => run(pixels, width, start, end, |_, t, _, tl| average(tl, t)),
        9 => run(pixels, width, start, end, |_, t, tr, _| average(t, tr)),
        10 => run(pixels, width, start, end, |l, t, tr, tl| {
            average(average(l, tl), average(t, tr))
        }),
        11 => run(pixels, width, start, end, |l, t, _, tl| select(l, t, tl)),
        12 => run(pixels, width, start, end, |l, t, _, tl| {
            channels(l, t, tl, |l, t, tl| l + t - tl)
        }),
        13 => run(pixels, width, start, end, |l, t, _, tl| {
            channels(average(l, t), tl, 0, |a, tl, _| a + (a - tl) / 2)
        }),
        _ => run(pixels, width, start, end, |_, _, _, _| 0xff00_0000),
    }
}

impl Transform {
    /// Undoes the transform on a picture `width` pixels wide (its width
    /// before the transform; only a palette stores fewer).
    fn undo(self, mut pixels: Vec<u32>, width: usize, height: usize) -> Vec<u32> {
        match self {
            Self::SubtractGreen => {
                for pixel in &mut pixels {
                    let green = (*pixel >> 8) & 0xff;
                    *pixel = add(*pixel, green << 16 | green);
                }
                pixels
            }
            Self::Predictor { bits, modes } => {
                // The first row is predicted from the left, the first
                // column from above.
                let mut left = 0xff00_0000;
                for pixel in &mut pixels[..width] {
                    left = add(*pixel, left);
                    *pixel = left;
                }
                let blocks_wide = blocks(width, bits);
                for y in 1..height {
                    let row = y * width;
                    pixels[row] = add(pixels[row], pixels[row - width]);
                    for block in 0..blocks_wide {
                        let start = (block << bits).max(1);
                        let end = ((block + 1) << bits).min(width);
                        if start < end {
                            let mode = modes[(y >> bits) * blocks_wide + block] >> 8 & 0xf;
                            predict(&mut pixels, width, row + start, row + end, mode);
                        }
                    }
                }
                pixels
            }
            Self::Color { bits, elements } => {
                let blocks_wide = blocks(width, bits);
                let delta = |t: u8, c: u8| ((i32::from(t as i8) * i32::from(c as i8)) >> 5) as u8;
                for (y, row) in pixels.chunks_exact_mut(width).enumerate() {
                    let elements = &elements[(y >> bits) * blocks_wide..];
                    for (span, element) in row.chunks_mut(1 << bits).zip(elements) {
                        let [green_to_red, green_to_blue, red_to_blue, _] = element.to_le_bytes();
                        for pixel in span {
                            let [blue, green, red, alpha] = pixel.to_le_bytes();
                            let red = red.wrapping_add(delta(green_to_red, green));
                            let blue = blue
                                .wrapping_add(delta(green_to_blue, green))
                                .wrapping_add(delta(red_to_blue, red));
                            *pixel = u32::from_le_bytes([blue, green, red, alpha]);
                        }
                    }
                }
                pixels
            }
            Self::Palette { bits, mut colors } => {
                // An index past the palette is transparent black.
                colors.resize(LITERALS, 0);
                if bits == 0 {
                    for pixel in &mut pixels {
                        *pixel = colors[(*pixel >> 8 & 0xff) as usize];
                    }
                    return pixels;
                }
                let per_pixel = 8 >> bits;
                let mask = (1u32 << per_pixel) - 1;
                let mut out = Vec::with_capacity(width * height);
                for row in pixels.chunks_exact(blocks(width, bits)) {
                    out.extend((0..width).map(|x| {
                        let packed = row[x >> bits] >> 8;
                        let shift = (x & ((1 << bits) - 1)) as u32 * per_pixel;
                        colors[(packed >> shift & mask) as usize]
                    }));
                }
                out
            }
        }
    }
}

/// Section 3.8: the transforms, then the picture, as straight ARGB.
fn read_stream(bits: &mut Bits<'_>, width: usize, height: usize) -> io::Result<Vec<u32>> {
    // Each transform and the width it applies to.
    let mut transforms: Vec<(Transform, usize)> = Vec::new();
    let mut seen = [false; 4];
    let mut stored_width = width;
    while bits.read(1) == 1 {
        let kind = bits.read(2) as usize;
        if std::mem::replace(&mut seen[kind], true) {
            return Err(invalid("The WebP picture repeats a transform."));
        }
        let applies_to = stored_width;
        let transform = match kind {
            0 | 1 => {
                let block = bits.read(3) + 2;
                let data = read_image(
                    bits,
                    blocks(stored_width, block),
                    blocks(height, block),
                    false,
                )?;
                if kind == 0 {
                    Transform::Predictor {
                        bits: block,
                        modes: data,
                    }
                } else {
                    Transform::Color {
                        bits: block,
                        elements: data,
                    }
                }
            }
            2 => Transform::SubtractGreen,
            _ => {
                let size = bits.read(8) as usize + 1;
                let mut colors = read_image(bits, size, 1, false)?;
                // Colours are stored as differences.
                let mut previous = 0;
                for color in &mut colors {
                    previous = add(*color, previous);
                    *color = previous;
                }
                let pack = match size {
                    0..=2 => 3,
                    3..=4 => 2,
                    5..=16 => 1,
                    _ => 0,
                };
                stored_width = blocks(stored_width, pack);
                Transform::Palette { bits: pack, colors }
            }
        };
        transforms.push((transform, applies_to));
    }
    let mut pixels = read_image(bits, stored_width, height, true)?;
    while let Some((transform, width)) = transforms.pop() {
        pixels = transform.undo(pixels, width, height);
    }
    Ok(pixels)
}

/// Section 3.4: the width and height. Whether alpha is used is only a hint.
pub(super) fn header(data: &[u8]) -> io::Result<(u32, u32)> {
    let &[0x2f, a, b, c, d, ..] = data else {
        return Err(invalid("The WebP picture has a bad lossless header."));
    };
    let fields = u32::from_le_bytes([a, b, c, d]);
    if fields >> 29 != 0 {
        return Err(unsupported("The WebP picture uses an unknown version."));
    }
    Ok(((fields & 0x3fff) + 1, (fields >> 14 & 0x3fff) + 1))
}

/// A `VP8L` chunk as straight ARGB. The caller has checked the size
/// [`header`] gives.
pub(super) fn decode(data: &[u8]) -> io::Result<Vec<u32>> {
    let (width, height) = header(data)?;
    read_stream(&mut Bits::new(&data[5..]), width as usize, height as usize)
}

/// The compressed alpha of an `ALPH` chunk: a lossless picture without a
/// header, holding alpha in its green channel.
pub(super) fn decode_alpha(data: &[u8], width: usize, height: usize) -> io::Result<Vec<u8>> {
    let pixels = read_stream(&mut Bits::new(data), width, height)?;
    Ok(pixels.iter().map(|&pixel| (pixel >> 8) as u8).collect())
}
