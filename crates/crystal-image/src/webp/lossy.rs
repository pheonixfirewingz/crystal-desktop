//! The lossy WebP bitstream (`VP8 `): one VP8 key frame, RFC 6386. Section
//! numbers below are that document's. Arithmetic follows the reference
//! exactly, since each block predicts from the ones before it.

use super::tables::{
    AC_STEPS, BLOCK_MODE_PROBABILITIES, DC_STEPS, DEFAULT_TOKEN_PROBABILITIES,
    TOKEN_UPDATE_PROBABILITIES, TokenProbabilities,
};
use super::{invalid, unsupported};
use std::io;

/// Section 13: the raster position of each stored coefficient.
const ZIGZAG: [usize; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
/// Section 13.3: the probability band of each coefficient, and one more so
/// the band after the last can be looked up.
const BANDS: [usize; 17] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7, 0];

/// How many bytes a partition may be read past its end. An encoder may
/// drop trailing zeros; more than this and the file is cut short.
const MAX_OVERRUN: usize = 8;

/// Section 7: the boolean entropy decoder.
struct Bool<'a> {
    data: &'a [u8],
    at: usize,
    value: u64,
    /// Bits in `value` below the 8 being compared.
    bits: i32,
    range: u32,
}

impl<'a> Bool<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            at: 0,
            value: 0,
            bits: -8,
            range: 255,
        }
    }

    #[inline(always)]
    fn read(&mut self, probability: u8) -> bool {
        if self.bits < 0 {
            self.refill();
        }
        let split = 1 + (((self.range - 1) * u32::from(probability)) >> 8);
        let big_split = u64::from(split) << self.bits;
        let bit = self.value >= big_split;
        if bit {
            self.range -= split;
            self.value -= big_split;
        } else {
            self.range = split;
        }
        let shift = self.range.leading_zeros() as i32 - 24;
        self.range <<= shift;
        self.bits -= shift;
        bit
    }

    /// Appends whole bytes, zeros past the end.
    fn refill(&mut self) {
        while self.bits < 40 {
            let byte = self.data.get(self.at).copied().unwrap_or(0);
            self.at += 1;
            self.value = self.value << 8 | u64::from(byte);
            self.bits += 8;
        }
    }

    fn flag(&mut self) -> bool {
        self.read(128)
    }

    /// An unsigned number of `bits`, highest first.
    fn number(&mut self, bits: u32) -> i32 {
        (0..bits).fold(0, |value, _| value << 1 | i32::from(self.flag()))
    }

    /// A number of `bits` followed by its sign.
    fn signed(&mut self, bits: u32) -> i32 {
        let value = self.number(bits);
        if self.flag() { -value } else { value }
    }

    /// A flag, then if it is set a [`Self::signed`] number.
    fn optional(&mut self, bits: u32) -> Option<i32> {
        self.flag().then(|| self.signed(bits))
    }

    fn check(&self) -> io::Result<()> {
        // Bytes loaded but not yet used do not count as read.
        let used = self.at.saturating_sub((self.bits.max(0) / 8) as usize);
        if used > self.data.len() + MAX_OVERRUN {
            Err(invalid("The WebP data ends early."))
        } else {
            Ok(())
        }
    }
}

/// How a block is predicted. The first four apply to whole planes too.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Average of the neighbours.
    Dc,
    /// Left plus above minus corner ("TrueMotion").
    Tm,
    Vertical,
    Horizontal,
    LeftDown,
    RightDown,
    VerticalRight,
    VerticalLeft,
    HorizontalDown,
    HorizontalUp,
}

/// Section 11.2: the luma mode of one 4×4 block.
fn read_block_mode(bits: &mut Bool<'_>, above: Mode, left: Mode) -> Mode {
    let p = &BLOCK_MODE_PROBABILITIES[above as usize][left as usize];
    if !bits.read(p[0]) {
        Mode::Dc
    } else if !bits.read(p[1]) {
        Mode::Tm
    } else if !bits.read(p[2]) {
        Mode::Vertical
    } else if !bits.read(p[3]) {
        if !bits.read(p[4]) {
            Mode::Horizontal
        } else if !bits.read(p[5]) {
            Mode::RightDown
        } else {
            Mode::VerticalRight
        }
    } else if !bits.read(p[6]) {
        Mode::LeftDown
    } else if !bits.read(p[7]) {
        Mode::VerticalLeft
    } else if !bits.read(p[8]) {
        Mode::HorizontalDown
    } else {
        Mode::HorizontalUp
    }
}

/// Section 9.6: the DC and AC steps of each kind of block.
#[derive(Clone, Copy, Default)]
struct Steps {
    luma: [i32; 2],
    /// The second-order luma block.
    second: [i32; 2],
    chroma: [i32; 2],
}

/// Section 15.2: how strongly a macroblock's edges are smoothed.
#[derive(Clone, Copy, Default)]
struct Smoothing {
    level: i32,
    /// Whether the edges inside the macroblock are smoothed too.
    inner: bool,
}

/// One colour plane, padded to whole macroblocks.
struct Plane {
    pixels: Vec<u8>,
    stride: usize,
}

impl Plane {
    fn new(stride: usize, height: usize) -> Self {
        Self {
            pixels: vec![0; stride * height],
            stride,
        }
    }
}

/// Section 9.3: per-segment changes to the quantiser and filter level.
#[derive(Default)]
struct Segments {
    enabled: bool,
    update_map: bool,
    absolute: bool,
    quantizer: [i32; 4],
    level: [i32; 4],
    probabilities: [u8; 3],
}

impl Segments {
    fn read(bits: &mut Bool<'_>) -> Self {
        let mut segments = Self {
            enabled: bits.flag(),
            probabilities: [255; 3],
            ..Self::default()
        };
        if !segments.enabled {
            return segments;
        }
        segments.update_map = bits.flag();
        if bits.flag() {
            segments.absolute = bits.flag();
            segments.quantizer = std::array::from_fn(|_| bits.optional(7).unwrap_or(0));
            segments.level = std::array::from_fn(|_| bits.optional(6).unwrap_or(0));
        }
        if segments.update_map {
            for probability in &mut segments.probabilities {
                if bits.flag() {
                    *probability = bits.number(8) as u8;
                }
            }
        }
        segments
    }

    /// `base` as changed by `segment`'s entry of `values`.
    fn apply(&self, base: i32, values: &[i32; 4], segment: usize) -> i32 {
        match (self.enabled, self.absolute) {
            (false, _) => base,
            (true, true) => values[segment],
            (true, false) => base + values[segment],
        }
    }
}

/// Whether the blocks next to the current macroblock had coefficients
/// (section 13.3): luma, U, V, and second-order.
#[derive(Clone, Copy, Default)]
struct Filled {
    luma: [bool; 4],
    chroma: [[bool; 2]; 2],
    second: bool,
}

struct Decoder<'a> {
    header: Bool<'a>,
    /// Section 9.5: coefficient data, split by macroblock row.
    partitions: Vec<Bool<'a>>,
    segments: Segments,
    steps: [Steps; 4],
    tokens: TokenProbabilities,
    /// The chance a macroblock has coefficients, if any may have none.
    skip_probability: Option<u8>,
    simple_filter: bool,
    level: i32,
    sharpness: i32,
    /// Section 9.4: level changes for key frames and for 4×4 prediction.
    level_changes: Option<(i32, i32)>,
    columns: usize,
    rows: usize,
    luma: Plane,
    chroma: [Plane; 2],
    smoothing: Vec<Smoothing>,
}

/// The size a `VP8 ` chunk gives.
pub(super) fn header(data: &[u8]) -> io::Result<(u32, u32)> {
    let &[tag, _, _, 0x9d, 0x01, 0x2a, a, b, c, d, ..] = data else {
        return Err(invalid("The WebP picture has a bad lossy header."));
    };
    if tag & 1 != 0 {
        return Err(invalid("The WebP picture is not a key frame."));
    }
    let size = |low, high| u32::from(u16::from_le_bytes([low, high]) & 0x3fff);
    Ok((size(a, b), size(c, d)))
}

/// A decoded frame. The chroma planes are half size in each direction,
/// rounded up.
pub(super) struct YuvFrame {
    width: usize,
    height: usize,
    luma: Plane,
    chroma: [Plane; 2],
}

/// Decodes a `VP8 ` chunk. The caller has checked the size [`header`]
/// gives.
pub(super) fn decode(data: &[u8]) -> io::Result<YuvFrame> {
    let (width, height) = header(data)?;
    let (width, height) = (width as usize, height as usize);
    let mut decoder = Decoder::new(data, width.div_ceil(16), height.div_ceil(16))?;
    decoder.read_macroblocks()?;
    decoder.smooth();
    Ok(YuvFrame {
        width,
        height,
        luma: decoder.luma,
        chroma: decoder.chroma,
    })
}

impl<'a> Decoder<'a> {
    /// Section 9: the frame header.
    fn new(data: &'a [u8], columns: usize, rows: usize) -> io::Result<Self> {
        let tag = u32::from_le_bytes([data[0], data[1], data[2], 0]);
        if tag >> 1 & 7 > 3 {
            return Err(unsupported("The WebP picture uses an unknown version."));
        }
        let first_size = (tag >> 5) as usize;
        let early = || invalid("The WebP data ends early.");
        let body = &data[10..];
        let (first, rest) = body.split_at_checked(first_size).ok_or_else(early)?;
        let mut bits = Bool::new(first);
        // The colour space, and whether clamping may be left out.
        bits.number(2);
        let segments = Segments::read(&mut bits);
        let simple_filter = bits.flag();
        let level = bits.number(6);
        let sharpness = bits.number(3);
        let level_changes = bits.flag().then(|| {
            let mut changes = (0, 0);
            if bits.flag() {
                let mut reference = [0; 4];
                let mut mode = [0; 4];
                for change in reference.iter_mut().chain(&mut mode) {
                    *change = bits.optional(6).unwrap_or(0);
                }
                changes = (reference[0], mode[0]);
            }
            changes
        });

        let count = 1usize << bits.number(2);
        let (sizes, mut rest) = rest.split_at_checked(3 * (count - 1)).ok_or_else(early)?;
        let mut partitions = Vec::with_capacity(count);
        for size in sizes.as_chunks::<3>().0 {
            let size = u32::from_le_bytes([size[0], size[1], size[2], 0]) as usize;
            let (partition, after) = rest.split_at_checked(size).ok_or_else(early)?;
            partitions.push(Bool::new(partition));
            rest = after;
        }
        partitions.push(Bool::new(rest));

        let base = bits.number(7);
        let mut change = || bits.optional(4).unwrap_or(0);
        let (luma_dc, second_dc, second_ac) = (change(), change(), change());
        let (chroma_dc, chroma_ac) = (change(), change());
        let steps = std::array::from_fn(|segment| {
            let base = segments.apply(base, &segments.quantizer, segment);
            let dc = |change: i32| DC_STEPS[(base + change).clamp(0, 127) as usize];
            let ac = |change: i32| AC_STEPS[(base + change).clamp(0, 127) as usize];
            Steps {
                luma: [dc(luma_dc), ac(0)],
                second: [dc(second_dc) * 2, (ac(second_ac) * 155 / 100).max(8)],
                chroma: [dc(chroma_dc).min(132), ac(chroma_ac)],
            }
        });
        // Whether to keep the probabilities for the next frame.
        bits.flag();
        let mut tokens = DEFAULT_TOKEN_PROBABILITIES;
        let updates = TOKEN_UPDATE_PROBABILITIES.as_flattened().as_flattened();
        for (values, updates) in tokens
            .as_flattened_mut()
            .as_flattened_mut()
            .iter_mut()
            .zip(updates)
        {
            for (value, &update) in values.iter_mut().zip(updates) {
                if bits.read(update) {
                    *value = bits.number(8) as u8;
                }
            }
        }
        let skip_probability = bits.flag().then(|| bits.number(8) as u8);
        bits.check()?;
        Ok(Self {
            header: bits,
            partitions,
            segments,
            steps,
            tokens,
            skip_probability,
            simple_filter,
            level,
            sharpness,
            level_changes,
            columns,
            rows,
            luma: Plane::new(columns * 16, rows * 16),
            chroma: std::array::from_fn(|_| Plane::new(columns * 8, rows * 8)),
            smoothing: vec![Smoothing::default(); columns * rows],
        })
    }

    /// Reads and reconstructs every macroblock, unsmoothed.
    fn read_macroblocks(&mut self) -> io::Result<()> {
        // Modes and filled blocks along the bottom of the row above.
        let mut modes_above = vec![[Mode::Dc; 4]; self.columns];
        let mut filled_above = vec![Filled::default(); self.columns];
        for row in 0..self.rows {
            let partition = row % self.partitions.len();
            let mut modes_left = [Mode::Dc; 4];
            let mut filled_left = Filled::default();
            for column in 0..self.columns {
                let bits = &mut self.header;
                let mut segment = 0;
                if self.segments.update_map {
                    let p = self.segments.probabilities;
                    segment = if bits.read(p[0]) {
                        2 + usize::from(bits.read(p[2]))
                    } else {
                        usize::from(bits.read(p[1]))
                    };
                }
                let skipped = self.skip_probability.is_some_and(|p| bits.read(p));
                // Section 11.2; `None` predicts each 4×4 block by itself.
                let luma_mode = bits.read(145).then(|| {
                    if bits.read(156) {
                        if bits.read(128) {
                            Mode::Tm
                        } else {
                            Mode::Horizontal
                        }
                    } else if bits.read(163) {
                        Mode::Vertical
                    } else {
                        Mode::Dc
                    }
                });
                let mut block_modes = [Mode::Dc; 16];
                match luma_mode {
                    Some(mode) => {
                        modes_above[column] = [mode; 4];
                        modes_left = [mode; 4];
                    }
                    None => {
                        for (block, stored) in block_modes.iter_mut().enumerate() {
                            let (x, y) = (block % 4, block / 4);
                            let mode = read_block_mode(bits, modes_above[column][x], modes_left[y]);
                            modes_above[column][x] = mode;
                            modes_left[y] = mode;
                            *stored = mode;
                        }
                    }
                }
                let chroma_mode = if !bits.read(142) {
                    Mode::Dc
                } else if !bits.read(114) {
                    Mode::Vertical
                } else if !bits.read(183) {
                    Mode::Horizontal
                } else {
                    Mode::Tm
                };

                let mut coefficients = [[0i16; 16]; 24];
                let above = &mut filled_above[column];
                let any = if skipped {
                    // The second-order state outlives macroblocks that
                    // have no such block.
                    let second = |filled: &Filled| luma_mode.is_none() && filled.second;
                    *above = Filled {
                        second: second(above),
                        ..Filled::default()
                    };
                    filled_left = Filled {
                        second: second(&filled_left),
                        ..Filled::default()
                    };
                    false
                } else {
                    read_residue(
                        &mut self.partitions[partition],
                        &self.tokens,
                        &self.steps[segment],
                        luma_mode.is_some(),
                        above,
                        &mut filled_left,
                        &mut coefficients,
                    )
                };

                let (luma, chroma) = coefficients.split_at(16);
                match luma_mode {
                    Some(mode) => {
                        predict_plane::<16>(&mut self.luma, column, row, mode);
                        for (block, coefficients) in luma.iter().enumerate() {
                            let at = (row * 16 + block / 4 * 4) * self.luma.stride
                                + column * 16
                                + block % 4 * 4;
                            add_residue(&mut self.luma, at, coefficients);
                        }
                    }
                    None => {
                        self.predict_blocks(column, row, &block_modes, luma);
                    }
                }
                for (plane, coefficients) in self.chroma.iter_mut().zip(chroma.chunks_exact(4)) {
                    predict_plane::<8>(plane, column, row, chroma_mode);
                    for (block, coefficients) in coefficients.iter().enumerate() {
                        let at =
                            (row * 8 + block / 2 * 4) * plane.stride + column * 8 + block % 2 * 4;
                        add_residue(plane, at, coefficients);
                    }
                }

                let level = self
                    .segments
                    .apply(self.level, &self.segments.level, segment)
                    .clamp(0, 63);
                let level = self.level_changes.map_or(level, |(reference, blocks)| {
                    let blocks = if luma_mode.is_none() { blocks } else { 0 };
                    (level + reference + blocks).clamp(0, 63)
                });
                self.smoothing[row * self.columns + column] = Smoothing {
                    level,
                    inner: any || luma_mode.is_none(),
                };
            }
            self.header.check()?;
            self.partitions[partition].check()?;
        }
        Ok(())
    }

    /// Section 12.3: predicts and completes the 16 luma blocks one by one,
    /// each from its finished neighbours.
    fn predict_blocks(
        &mut self,
        column: usize,
        row: usize,
        modes: &[Mode; 16],
        coefficients: &[[i16; 16]],
    ) {
        let stride = self.luma.stride;
        let origin = row * 16 * stride + column * 16;
        // The pixels above and to the right of the macroblock serve all
        // four rows of its last column.
        let mut corner = [127u8; 4];
        if row > 0 {
            let above = origin - stride;
            if column + 1 < self.columns {
                corner.copy_from_slice(&self.luma.pixels[above + 16..above + 20]);
            } else {
                corner = [self.luma.pixels[above + 15]; 4];
            }
        }
        for (block, (&mode, coefficients)) in modes.iter().zip(coefficients).enumerate() {
            let (x, y) = (block % 4, block / 4);
            let at = origin + y * 4 * stride + x * 4;
            let pixels = &mut self.luma.pixels;
            // The neighbours from the bottom left, up to the corner, then
            // along the top: the document's array `E`, extended by `A`.
            let mut edge = [0u8; 13];
            for (i, pixel) in edge[..4].iter_mut().enumerate() {
                *pixel = if column + x > 0 {
                    pixels[at + (3 - i) * stride - 1]
                } else {
                    129
                };
            }
            if row + y > 0 {
                let above = at - stride;
                edge[4] = if column + x > 0 {
                    pixels[above - 1]
                } else {
                    129
                };
                edge[5..9].copy_from_slice(&pixels[above..above + 4]);
                if x < 3 {
                    edge[9..].copy_from_slice(&pixels[above + 4..above + 8]);
                } else {
                    edge[9..].copy_from_slice(&corner);
                }
            } else {
                edge[4..].fill(127);
            }
            let predicted = predict_block(mode, &edge);
            for (y, line) in predicted.iter().enumerate() {
                pixels[at + y * stride..at + y * stride + 4].copy_from_slice(line);
            }
            add_residue(&mut self.luma, at, coefficients);
        }
    }
}

/// Section 13: reads one macroblock's coefficients, dequantised and with
/// the second-order block already spread over the luma blocks. Returns
/// whether there were any.
fn read_residue(
    bits: &mut Bool<'_>,
    tokens: &TokenProbabilities,
    steps: &Steps,
    second_order: bool,
    above: &mut Filled,
    left: &mut Filled,
    coefficients: &mut [[i16; 16]; 24],
) -> bool {
    let mut any = false;
    let mut read = |kind: usize,
                    first: usize,
                    steps: [i32; 2],
                    above: &mut bool,
                    left: &mut bool,
                    out: &mut [i16; 16]| {
        let context = usize::from(*above) + usize::from(*left);
        let end = read_block(bits, &tokens[kind], context, first, steps, out);
        *above = end > first;
        *left = *above;
        any |= *above;
    };
    let mut first = 0;
    let mut kind = 3;
    if second_order {
        let mut second = [0i16; 16];
        read(
            1,
            0,
            steps.second,
            &mut above.second,
            &mut left.second,
            &mut second,
        );
        for (block, dc) in coefficients.iter_mut().zip(undo_walsh(&second)) {
            block[0] = dc;
        }
        first = 1;
        kind = 0;
    }
    let (luma, chroma) = coefficients.split_at_mut(16);
    for (block, out) in luma.iter_mut().enumerate() {
        let (x, y) = (block % 4, block / 4);
        read(
            kind,
            first,
            steps.luma,
            &mut above.luma[x],
            &mut left.luma[y],
            out,
        );
    }
    for (block, out) in chroma.iter_mut().enumerate() {
        let (plane, x, y) = (block / 4, block % 2, block / 2 % 2);
        read(
            2,
            0,
            steps.chroma,
            &mut above.chroma[plane][x],
            &mut left.chroma[plane][y],
            out,
        );
    }
    any
}

/// Section 13.2: one block's coefficients from position `first`. Returns
/// the position after the last one stored.
fn read_block(
    bits: &mut Bool<'_>,
    tokens: &[[[u8; 11]; 3]; 8],
    context: usize,
    first: usize,
    steps: [i32; 2],
    out: &mut [i16; 16],
) -> usize {
    let mut p = &tokens[BANDS[first]][context];
    let mut at = first;
    while at < 16 {
        if !bits.read(p[0]) {
            return at;
        }
        // The block cannot end right after a zero.
        while !bits.read(p[1]) {
            at += 1;
            if at == 16 {
                return 16;
            }
            p = &tokens[BANDS[at]][0];
        }
        let value = if bits.read(p[2]) {
            read_large(bits, p)
        } else {
            1
        };
        p = &tokens[BANDS[at + 1]][if value == 1 { 1 } else { 2 }];
        let value = if bits.flag() { -value } else { value };
        // The reference keeps 16 bits.
        out[ZIGZAG[at]] = (value * steps[usize::from(at > 0)]) as i16;
        at += 1;
    }
    16
}

/// Section 13.2: a coefficient known to be 2 or more.
fn read_large(bits: &mut Bool<'_>, p: &[u8; 11]) -> i32 {
    if !bits.read(p[3]) {
        return if !bits.read(p[4]) {
            2
        } else {
            3 + i32::from(bits.read(p[5]))
        };
    }
    let (base, extra): (i32, &[u8]) = if !bits.read(p[6]) {
        if !bits.read(p[7]) {
            (5, &[159])
        } else {
            (7, &[165, 145])
        }
    } else if !bits.read(p[8]) {
        if !bits.read(p[9]) {
            (11, &[173, 148, 140])
        } else {
            (19, &[176, 155, 140, 135])
        }
    } else if !bits.read(p[10]) {
        (35, &[180, 157, 141, 134, 130])
    } else {
        (67, &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129])
    };
    base + extra
        .iter()
        .fold(0, |value, &p| value << 1 | i32::from(bits.read(p)))
}

/// Section 14.3: the luma DC values a second-order block stands for.
fn undo_walsh(input: &[i16; 16]) -> [i16; 16] {
    let mut middle = [0i32; 16];
    for i in 0..4 {
        let [i0, i1, i2, i3] = [0, 4, 8, 12].map(|row| i32::from(input[row + i]));
        let (a, b, c, d) = (i0 + i3, i1 + i2, i1 - i2, i0 - i3);
        for (row, value) in [a + b, c + d, a - b, d - c].into_iter().enumerate() {
            middle[row * 4 + i] = i32::from(value as i16);
        }
    }
    let mut out = [0i16; 16];
    for (out, row) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(middle.as_chunks::<4>().0)
    {
        let (a, b) = (row[0] + row[3], row[1] + row[2]);
        let (c, d) = (row[1] - row[2], row[0] - row[3]);
        *out = [a + b, c + d, a - b, d - c].map(|value| ((value + 3) >> 3) as i16);
    }
    out
}

/// Section 14.4: one pass of the inverse DCT over four values.
#[inline(always)]
fn undo_dct([i0, i1, i2, i3]: [i32; 4]) -> [i32; 4] {
    // sqrt(2) cos(pi/8), without its whole part, and sqrt(2) sin(pi/8).
    let cosine = |value: i32| value + ((value * 20091) >> 16);
    let sine = |value: i32| (value * 35468) >> 16;
    let (a, b) = (i0 + i2, i0 - i2);
    let (c, d) = (sine(i1) - cosine(i3), cosine(i1) + sine(i3));
    [a + d, b + c, b - c, a - d]
}

/// Section 14.5: adds a block's residue to the prediction at `at`.
fn add_residue(plane: &mut Plane, at: usize, coefficients: &[i16; 16]) {
    let mut add = |x: usize, y: usize, value: i32| {
        let pixel = &mut plane.pixels[at + y * plane.stride + x];
        *pixel = (i32::from(*pixel) + value).clamp(0, 255) as u8;
    };
    if coefficients[1..].iter().all(|&value| value == 0) {
        let value = (i32::from(coefficients[0]) + 4) >> 3;
        if value != 0 {
            for i in 0..16 {
                add(i % 4, i / 4, value);
            }
        }
        return;
    }
    let mut middle = [0i32; 16];
    for i in 0..4 {
        let column = [0, 4, 8, 12].map(|row| i32::from(coefficients[row + i]));
        for (row, value) in undo_dct(column).into_iter().enumerate() {
            middle[row * 4 + i] = i32::from(value as i16);
        }
    }
    for (y, row) in middle.as_chunks::<4>().0.iter().enumerate() {
        for (x, value) in undo_dct(*row).into_iter().enumerate() {
            add(x, y, (value + 4) >> 3);
        }
    }
}

/// Sections 12.2 and 12.3: predicts a whole `N`×`N` block of a plane from
/// the row above and the column to the left. Outside the picture those are
/// 127 and 129.
fn predict_plane<const N: usize>(plane: &mut Plane, column: usize, row: usize, mode: Mode) {
    let stride = plane.stride;
    let origin = row * N * stride + column * N;
    let mut above = [127u8; N];
    let mut left = [129u8; N];
    if row > 0 {
        above.copy_from_slice(&plane.pixels[origin - stride..origin - stride + N]);
    }
    if column > 0 {
        for (y, pixel) in left.iter_mut().enumerate() {
            *pixel = plane.pixels[origin + y * stride - 1];
        }
    }
    let corner = i32::from(match (row, column) {
        (0, _) => 127,
        (_, 0) => 129,
        _ => plane.pixels[origin - stride - 1],
    });
    let average = {
        let sum = |edge: &[u8; N]| edge.iter().map(|&pixel| u32::from(pixel)).sum::<u32>();
        let (mut total, mut count) = (0, 0);
        if row > 0 {
            total += sum(&above);
            count += N as u32;
        }
        if column > 0 {
            total += sum(&left);
            count += N as u32;
        }
        (total + count / 2).checked_div(count).unwrap_or(128) as u8
    };
    for (y, &left) in left.iter().enumerate() {
        let line = &mut plane.pixels[origin + y * stride..origin + y * stride + N];
        match mode {
            Mode::Vertical => line.copy_from_slice(&above),
            Mode::Horizontal => line.fill(left),
            Mode::Tm => {
                for (pixel, &above) in line.iter_mut().zip(&above) {
                    let value = i32::from(left) + i32::from(above) - corner;
                    *pixel = value.clamp(0, 255) as u8;
                }
            }
            // The directional modes are never read for a whole block.
            _ => line.fill(average),
        }
    }
}

/// Section 12.3: predicts a 4×4 luma block from its `edge`: the left column
/// bottom to top, the corner, and eight pixels along the top.
fn predict_block(mode: Mode, edge: &[u8; 13]) -> [[u8; 4]; 4] {
    let e = |i: usize| u32::from(edge[i]);
    // Averages of two pixels from `i`, and of three around it.
    let two = |i: usize| ((e(i) + e(i + 1) + 1) >> 1) as u8;
    let three = |i: usize| ((e(i - 1) + 2 * e(i) + e(i + 1) + 2) >> 2) as u8;
    let block = |pixel: &dyn Fn(usize, usize) -> u8| -> [[u8; 4]; 4] {
        std::array::from_fn(|y| std::array::from_fn(|x| pixel(x, y)))
    };
    match mode {
        Mode::Dc => {
            let sum: u32 = (0..4).chain(5..9).map(e).sum();
            [[((sum + 4) >> 3) as u8; 4]; 4]
        }
        Mode::Tm => block(&|x, y| {
            let value = e(3 - y) as i32 + e(5 + x) as i32 - e(4) as i32;
            value.clamp(0, 255) as u8
        }),
        Mode::Vertical => block(&|x, _| three(5 + x)),
        Mode::Horizontal => {
            // The last row has no pixel below it to average with.
            let last = ((e(1) + 3 * e(0) + 2) >> 2) as u8;
            [[three(3); 4], [three(2); 4], [three(1); 4], [last; 4]]
        }
        Mode::LeftDown => {
            let last = ((e(11) + 3 * e(12) + 2) >> 2) as u8;
            block(&|x, y| if x + y == 6 { last } else { three(6 + x + y) })
        }
        Mode::RightDown => block(&|x, y| three(4 + x - y)),
        Mode::VerticalRight => {
            let (a, b, c, d) = (two(4), two(5), two(6), two(7));
            let (f, g, h, i) = (three(4), three(5), three(6), three(7));
            [
                [a, b, c, d],
                [f, g, h, i],
                [three(3), a, b, c],
                [three(2), f, g, h],
            ]
        }
        Mode::VerticalLeft => {
            let (b, c, d) = (two(6), two(7), two(8));
            let (g, h, i) = (three(7), three(8), three(9));
            [
                [two(5), b, c, d],
                [three(6), g, h, i],
                [b, c, d, three(10)],
                [g, h, i, three(11)],
            ]
        }
        Mode::HorizontalDown => {
            let (a, b) = (two(0), three(1));
            let (c, d) = (two(1), three(2));
            let (f, g) = (two(2), three(3));
            [
                [two(3), three(4), three(5), three(6)],
                [f, g, two(3), three(4)],
                [c, d, f, g],
                [a, b, c, d],
            ]
        }
        Mode::HorizontalUp => {
            let (b, c) = (two(1), three(1));
            let (d, f) = (two(0), ((e(1) + 3 * e(0) + 2) >> 2) as u8);
            let last = edge[0];
            [
                [two(2), three(2), b, c],
                [b, c, d, f],
                [d, f, last, last],
                [last; 4],
            ]
        }
    }
}

/// Section 15.2: a pixel as a signed number, and back with clamping.
#[inline(always)]
fn signed(pixel: u8) -> i32 {
    i32::from(pixel) - 128
}

#[inline(always)]
fn clamp(value: i32) -> i32 {
    value.clamp(-128, 127)
}

#[inline(always)]
fn unsigned(value: i32) -> u8 {
    (clamp(value) + 128) as u8
}

/// The limits an edge is smoothed under (section 15.4).
#[derive(Clone, Copy)]
struct Limits {
    edge: i32,
    interior: i32,
    variance: i32,
}

/// The `length` places along an edge: the first pixel after the edge, the
/// step to the next place, and the step across the edge.
#[derive(Clone, Copy)]
struct Edge {
    at: usize,
    along: usize,
    across: usize,
    length: usize,
}

/// Section 15.2: moves the two pixels at the edge towards each other.
/// Returns how far the one after it moved.
#[inline(always)]
fn adjust(pixels: &mut [u8], at: usize, step: usize, outer: bool) -> i32 {
    let (p1, p0) = (signed(pixels[at - 2 * step]), signed(pixels[at - step]));
    let (q0, q1) = (signed(pixels[at]), signed(pixels[at + step]));
    let a = clamp(if outer { clamp(p1 - q1) } else { 0 } + 3 * (q0 - p0));
    let b = clamp(a + 3) >> 3;
    let a = clamp(a + 4) >> 3;
    pixels[at] = unsigned(q0 - a);
    pixels[at - step] = unsigned(p0 + b);
    a
}

/// Whether the step at the edge is small enough to be a coding artefact.
#[inline(always)]
fn within_edge_limit(pixels: &[u8], at: usize, step: usize, limit: i32) -> bool {
    let gap = |a: usize, b: usize| i32::from(pixels[a].abs_diff(pixels[b]));
    gap(at - step, at) * 2 + gap(at - 2 * step, at + step) / 2 <= limit
}

fn smooth_simple(pixels: &mut [u8], edge: Edge, limit: i32) {
    for at in (0..edge.length).map(|i| edge.at + i * edge.along) {
        if within_edge_limit(pixels, at, edge.across, limit) {
            adjust(pixels, at, edge.across, true);
        }
    }
}

/// Section 15.3: the normal filter. `outer` edges, between macroblocks,
/// are smoothed three pixels deep; inner ones two.
fn smooth_normal(pixels: &mut [u8], edge: Edge, limits: Limits, outer: bool) {
    let step = edge.across;
    for at in (0..edge.length).map(|i| edge.at + i * edge.along) {
        let gap = |a: usize, b: usize| i32::from(pixels[a].abs_diff(pixels[b]));
        let first = at - 4 * step;
        let calm = within_edge_limit(pixels, at, step, limits.edge)
            && [0, 1, 2, 4, 5, 6]
                .iter()
                .all(|i| gap(first + i * step, first + (i + 1) * step) <= limits.interior);
        if !calm {
            continue;
        }
        let varied =
            gap(at - 2 * step, at - step) > limits.variance || gap(at + step, at) > limits.variance;
        if varied {
            adjust(pixels, at, step, true);
        } else if outer {
            let p: [i32; 3] = std::array::from_fn(|i| signed(pixels[at - (i + 1) * step]));
            let q: [i32; 3] = std::array::from_fn(|i| signed(pixels[at + i * step]));
            let w = clamp(clamp(p[1] - q[1]) + 3 * (q[0] - p[0]));
            for (i, weight) in [27, 18, 9].into_iter().enumerate() {
                let a = clamp((weight * w + 63) >> 7);
                pixels[at + i * step] = unsigned(q[i] - a);
                pixels[at - (i + 1) * step] = unsigned(p[i] + a);
            }
        } else {
            let (p1, q1) = (signed(pixels[at - 2 * step]), signed(pixels[at + step]));
            let a = (adjust(pixels, at, step, false) + 1) >> 1;
            pixels[at + step] = unsigned(q1 - a);
            pixels[at - 2 * step] = unsigned(p1 + a);
        }
    }
}

impl Decoder<'_> {
    /// Section 15: smooths block edges over the whole frame.
    fn smooth(&mut self) {
        for (index, smoothing) in self.smoothing.iter().enumerate() {
            let level = smoothing.level;
            if level == 0 {
                continue;
            }
            let (column, row) = (index % self.columns, index / self.columns);
            let mut interior = level;
            if self.sharpness > 0 {
                interior >>= if self.sharpness > 4 { 2 } else { 1 };
                interior = interior.min(9 - self.sharpness);
            }
            let interior = interior.max(1);
            let inner = Limits {
                edge: level * 2 + interior,
                interior,
                variance: match level {
                    40.. => 2,
                    15.. => 1,
                    _ => 0,
                },
            };
            let outer = Limits {
                edge: inner.edge + 4,
                ..inner
            };
            // Vertical edges first, then horizontal ones; the outer edge of
            // each before the inner ones.
            for vertical in [true, false] {
                let plane_edges = |plane: &mut Plane, size: usize| {
                    let stride = plane.stride;
                    let origin = row * size * stride + column * size;
                    let (along, across) = if vertical { (stride, 1) } else { (1, stride) };
                    let has_outer = if vertical { column > 0 } else { row > 0 };
                    let end = if smoothing.inner { size } else { 1 };
                    for offset in (0..end).step_by(4) {
                        if offset == 0 && !has_outer {
                            continue;
                        }
                        let edge = Edge {
                            at: origin + offset * across,
                            along,
                            across,
                            length: size,
                        };
                        let limits = if offset == 0 { outer } else { inner };
                        if self.simple_filter {
                            smooth_simple(&mut plane.pixels, edge, limits.edge);
                        } else {
                            smooth_normal(&mut plane.pixels, edge, limits, offset == 0);
                        }
                    }
                };
                plane_edges(&mut self.luma, 16);
                if !self.simple_filter {
                    for plane in &mut self.chroma {
                        plane_edges(plane, 8);
                    }
                }
            }
        }
    }
}

impl YuvFrame {
    /// The frame as opaque ARGB. Chroma is interpolated between its
    /// samples, and colours follow BT.601 in limited range (RFC 6386
    /// section 9.2), both rounded as libwebp rounds them.
    pub(super) fn to_argb(&self) -> Vec<u32> {
        let (half_width, half_height) = (self.width.div_ceil(2), self.height.div_ceil(2));
        // The chroma sample a pixel lies in, and the next nearest one.
        let samples = |at: usize, count: usize| {
            let near = at / 2;
            let far = if at % 2 == 1 {
                (near + 1).min(count - 1)
            } else {
                near.saturating_sub(1)
            };
            (near, far)
        };
        let mut out = Vec::with_capacity(self.width * self.height);
        for y in 0..self.height {
            let luma = &self.luma.pixels[y * self.luma.stride..][..self.width];
            let (near, far) = samples(y, half_height);
            let [u, v] = &self.chroma;
            let line = |plane: &'_ Plane, y: usize| y * plane.stride..y * plane.stride + half_width;
            let (u_near, u_far) = (&u.pixels[line(u, near)], &u.pixels[line(u, far)]);
            let (v_near, v_far) = (&v.pixels[line(v, near)], &v.pixels[line(v, far)]);
            out.extend(luma.iter().enumerate().map(|(x, &luma)| {
                let (near, far) = samples(x, half_width);
                // Weights 9, 3, 3 and 1 of 16, by distance.
                let blend = |near_line: &[u8], far_line: &[u8]| {
                    let corner = i32::from(near_line[near]);
                    let sides = i32::from(near_line[far]) + i32::from(far_line[near]);
                    let sum = corner + sides + i32::from(far_line[far]) + 8;
                    (((sum + 2 * sides) >> 3) + corner) >> 1
                };
                argb(luma, blend(u_near, u_far), blend(v_near, v_far))
            }));
        }
        out
    }
}

/// One pixel from limited-range YUV.
#[inline(always)]
fn argb(luma: u8, u: i32, v: i32) -> u32 {
    let scale = |value: i32, factor: i32| (value * factor) >> 8;
    let luma = scale(i32::from(luma), 19077);
    let channel = |value: i32| (value >> 6).clamp(0, 255) as u32;
    let red = channel(luma + scale(v, 26149) - 14234);
    let green = channel(luma - scale(u, 6419) - scale(v, 13320) + 8708);
    let blue = channel(luma + scale(u, 33050) - 17685);
    0xff00_0000 | red << 16 | green << 8 | blue
}
