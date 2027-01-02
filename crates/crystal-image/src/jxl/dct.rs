//! The cosine transforms of the blocks, from 4×4 to 256×256, and the special
//! ones for 8×8 blocks.

use std::f32::consts::{PI, SQRT_2};
use std::sync::OnceLock;

/// `1 / 2cos((k + ½)π / n)`, for each power of two `n` from place `n / 2` on.
fn halves() -> &'static [f32; 256] {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|at| {
            let half = (at.max(1) + 1).next_power_of_two() / 2;
            let angle = (at - half.min(at)) as f64 + 0.5;
            (0.5 / (angle * std::f64::consts::PI / (2 * half) as f64).cos()) as f32
        })
    })
}

/// Undoes a cosine transform of `values`, in `L` lanes at once.
fn inverse<const L: usize>(values: &mut [[f32; L]], scratch: &mut [[f32; L]], halves: &[f32]) {
    let n = values.len();
    match n {
        1 => {}
        2 => {
            if let [a, b] = values {
                for (a, b) in a.iter_mut().zip(b) {
                    (*a, *b) = (*a + *b, *a - *b);
                }
            }
        }
        4 => {
            const NEAR: f32 = 0.541_196_1;
            const FAR: f32 = 1.306_563;
            let Ok([a, b, c, d]) = <&mut [[f32; L]; 4]>::try_from(values) else {
                return;
            };
            for lane in 0..L {
                let (sum, difference) = (a[lane] + c[lane], a[lane] - c[lane]);
                let (first, both) = (b[lane] * SQRT_2, b[lane] + d[lane]);
                let near = (first + both) * NEAR;
                let far = (first - both) * FAR;
                a[lane] = sum + near;
                b[lane] = difference + far;
                c[lane] = difference - far;
                d[lane] = sum - near;
            }
        }
        _ => {
            let half = n / 2;
            let scratch = &mut scratch[..n];
            let (even, odd) = scratch.split_at_mut(half);
            for (pair, (even, odd)) in values.chunks_exact(2).zip(even.iter_mut().zip(&mut *odd)) {
                *even = pair[0];
                *odd = pair[1];
            }
            for at in (1..half).rev() {
                let before = odd[at - 1];
                for lane in 0..L {
                    odd[at][lane] += before[lane];
                }
            }
            for value in &mut odd[0] {
                *value *= SQRT_2;
            }
            // `values` is free to work in now.
            inverse(even, values, halves);
            inverse(odd, values, halves);
            let (front, back) = values.split_at_mut(half);
            let halves = &halves[half..half * 2];
            let sums = front.iter_mut().zip(back.iter_mut().rev());
            for (((front, back), &scale), (even, odd)) in
                sums.zip(halves).zip(even.iter().zip(&*odd))
            {
                for lane in 0..L {
                    let odd = odd[lane] * scale;
                    front[lane] = even[lane] + odd;
                    back[lane] = even[lane] - odd;
                }
            }
        }
    }
}

/// Room to work in for [`Transform::undo`].
pub(super) struct Room {
    columns: Vec<[f32; 8]>,
    scratch: Vec<[f32; 8]>,
}

impl Room {
    pub(super) fn new() -> Self {
        Self {
            columns: vec![[0.0; 8]; 256],
            scratch: vec![[0.0; 8]; 256],
        }
    }
}

/// Undoes the transform of a block whose sides are at least 8, into `out`,
/// whose rows are `stride` long.
fn undo_large(
    block: &mut [f32],
    width: usize,
    height: usize,
    room: &mut Room,
    out: &mut [f32],
    stride: usize,
) {
    let halves = halves();
    for left in (0..width).step_by(8) {
        let columns = &mut room.columns[..height];
        for (column, row) in columns.iter_mut().zip(block.chunks_exact(width)) {
            column.copy_from_slice(&row[left..left + 8]);
        }
        inverse(columns, &mut room.scratch, halves);
        for (column, row) in columns.iter().zip(block.chunks_exact_mut(width)) {
            row[left..left + 8].copy_from_slice(column);
        }
    }
    for (rows, out) in block
        .chunks_exact(width * 8)
        .zip(out.chunks_mut(stride * 8))
    {
        let columns = &mut room.columns[..width];
        for (y, row) in rows.chunks_exact(width).enumerate() {
            for (column, &value) in columns.iter_mut().zip(row) {
                column[y] = value;
            }
        }
        inverse(columns, &mut room.scratch, halves);
        for (y, row) in out.chunks_mut(stride).enumerate() {
            for (value, column) in row[..width].iter_mut().zip(&*columns) {
                *value = column[y];
            }
        }
    }
}

/// Undoes a 4×4 or 8×4 transform in place.
fn undo_small<const W: usize>(block: &mut [[f32; W]; 4]) {
    let halves = halves();
    let mut scratch = [[0.0; W]; 4];
    inverse(block, &mut scratch, halves);
    let mut columns: [[f32; 4]; W] = std::array::from_fn(|x| std::array::from_fn(|y| block[y][x]));
    let mut scratch = [[0.0; 4]; W];
    inverse(&mut columns, &mut scratch, halves);
    *block = std::array::from_fn(|y| std::array::from_fn(|x| columns[x][y]));
}

/// The lowest `N` frequencies of a transform of 8N from the means of its
/// eighths.
struct LowMatrices([Vec<f32>; 6]);

fn low_matrices() -> &'static LowMatrices {
    static MATRICES: OnceLock<LowMatrices> = OnceLock::new();
    MATRICES.get_or_init(|| {
        LowMatrices(std::array::from_fn(|log| {
            let n = 1 << log;
            let mut matrix = Vec::with_capacity(n * n);
            for k in 0..n {
                let step = PI * (k * 32 / n) as f32;
                let mean = (step / 512.0).cos() * (step / 256.0).cos() * (step / 128.0).cos();
                let scale = if k == 0 { 1.0 } else { SQRT_2 } / n as f32 / mean;
                matrix.extend((0..n).map(|at| {
                    let angle = PI * (k * (2 * at + 1)) as f32 / (2 * n) as f32;
                    angle.cos() * scale
                }));
            }
            matrix
        }))
    })
}

/// Puts the low frequencies of a block, from the picture of 1/8 size `low`,
/// into its corner. `across` and `down`: its size in 8×8 blocks.
fn place_low(block: &mut [f32], low: &[f32], stride: usize, across: usize, down: usize) {
    let matrices = &low_matrices().0;
    let rows = &matrices[across.trailing_zeros() as usize];
    let columns = &matrices[down.trailing_zeros() as usize];
    let mut half_done = [[0f32; 32]; 32];
    for (done, low) in half_done[..down].iter_mut().zip(low.chunks(stride)) {
        for (done, weights) in done.iter_mut().zip(rows.chunks_exact(across)) {
            *done = weights.iter().zip(low).map(|(a, b)| a * b).sum();
        }
    }
    for (out, weights) in block
        .chunks_exact_mut(across * 8)
        .zip(columns.chunks_exact(down))
    {
        let mut sums = [0f32; 32];
        for (weight, done) in weights.iter().zip(&half_done) {
            for (sum, done) in sums[..across].iter_mut().zip(done) {
                *sum += weight * done;
            }
        }
        out[..across].copy_from_slice(&sums[..across]);
    }
}

/// How a block was transformed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Method {
    Cosines,
    /// Differences to a pixel in the middle of each quarter.
    Hornuss,
    /// Sums and differences of 2×2, three times over.
    Pairs,
    Quarters,
    /// Two halves, the upper and the lower.
    Rows,
    /// Two halves, the left and the right.
    Columns,
    /// One corner on its own: `right`, `lower`.
    Corner(bool, bool),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Transform {
    pub(super) method: Method,
    /// The block's size in 8×8 blocks.
    pub(super) across: usize,
    pub(super) down: usize,
    /// Which weights it takes.
    pub(super) matrix: usize,
    /// Which order its coefficients are in.
    pub(super) order: usize,
}

impl Transform {
    pub(super) const COUNT: usize = 27;

    pub(super) fn new(kind: usize) -> Option<Self> {
        use Method::*;
        const fn cosines(across: usize, down: usize, matrix: usize, order: usize) -> Transform {
            Transform {
                method: Cosines,
                across,
                down,
                matrix,
                order,
            }
        }
        const fn small(method: Method, matrix: usize) -> Transform {
            Transform {
                method,
                across: 1,
                down: 1,
                matrix,
                order: 1,
            }
        }
        const KINDS: [Transform; Transform::COUNT] = [
            cosines(1, 1, 0, 0),
            small(Hornuss, 1),
            small(Pairs, 2),
            small(Quarters, 3),
            cosines(2, 2, 4, 2),
            cosines(4, 4, 5, 3),
            cosines(1, 2, 6, 4),
            cosines(2, 1, 6, 4),
            cosines(1, 4, 7, 5),
            cosines(4, 1, 7, 5),
            cosines(2, 4, 8, 6),
            cosines(4, 2, 8, 6),
            small(Rows, 9),
            small(Columns, 9),
            small(Corner(false, false), 10),
            small(Corner(true, false), 10),
            small(Corner(false, true), 10),
            small(Corner(true, true), 10),
            cosines(8, 8, 11, 7),
            cosines(4, 8, 12, 8),
            cosines(8, 4, 12, 8),
            cosines(16, 16, 13, 9),
            cosines(8, 16, 14, 10),
            cosines(16, 8, 14, 10),
            cosines(32, 32, 15, 11),
            cosines(16, 32, 16, 12),
            cosines(32, 16, 16, 12),
        ];
        KINDS.get(kind).copied()
    }

    /// Whether orders and weights, given for blocks at least as wide as
    /// high, apply with rows and columns swapped.
    pub(super) fn is_turned(&self) -> bool {
        self.method == Method::Cosines && self.down >= self.across
    }

    /// Turns a block's coefficients and its part of the picture of 1/8 size
    /// (`low`, with rows of `low_stride`) into pixels.
    pub(super) fn undo(
        &self,
        block: &mut [f32],
        (low, low_stride): (&[f32], usize),
        room: &mut Room,
        out: &mut [f32],
        stride: usize,
    ) {
        if self.method == Method::Cosines {
            place_low(block, low, low_stride, self.across, self.down);
            undo_large(block, self.across * 8, self.down * 8, room, out, stride);
            return;
        }
        block[0] = low[0];
        let mut small = [[0f32; 8]; 8];
        for (row, block) in small.iter_mut().zip(block.chunks_exact(8)) {
            row.copy_from_slice(block);
        }
        let pixels = match self.method {
            Method::Hornuss => undo_hornuss(small),
            Method::Pairs => undo_pairs(undo_pairs(undo_pairs(small, 1), 2), 4),
            Method::Quarters => undo_quarters(small),
            Method::Corner(right, lower) => undo_corner(small, right, lower),
            _ => undo_halves(small, self.method == Method::Columns),
        };
        for (row, out) in pixels.iter().zip(out.chunks_mut(stride)) {
            out[..8].copy_from_slice(row);
        }
    }
}

type Small = [[f32; 8]; 8];

/// Turns the upper left `size`×`size` sums and the differences beside them
/// into values of twice the size.
fn undo_pairs(block: Small, size: usize) -> Small {
    let mut out = block;
    for y in 0..size {
        for x in 0..size {
            let (a, b) = (block[y][x], block[y][x + size]);
            let (c, d) = (block[y + size][x], block[y + size][x + size]);
            out[2 * y][2 * x] = a + b + c + d;
            out[2 * y][2 * x + 1] = a + b - c - d;
            out[2 * y + 1][2 * x] = a - b + c - d;
            out[2 * y + 1][2 * x + 1] = a - b - c + d;
        }
    }
    out
}

fn undo_quarters(block: Small) -> Small {
    let block = undo_pairs(block, 1);
    let mut out = block;
    for (y, x) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        // Stored with rows and columns swapped.
        let mut quarter: [[f32; 4]; 4] =
            std::array::from_fn(|a| std::array::from_fn(|b| block[y + 2 * b][x + 2 * a]));
        undo_small(&mut quarter);
        for (row, quarter) in out[y * 4..].iter_mut().zip(quarter) {
            row[x * 4..][..4].copy_from_slice(&quarter);
        }
    }
    out
}

fn undo_hornuss(block: Small) -> Small {
    let block = undo_pairs(block, 1);
    let mut out = block;
    for (y, x) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
        let mut quarter: [[f32; 4]; 4] =
            std::array::from_fn(|a| std::array::from_fn(|b| block[y + 2 * a][x + 2 * b]));
        let all: f32 = quarter.iter().flatten().sum();
        let middle = quarter[0][0] - (all - quarter[0][0]) / 16.0;
        quarter[0][0] = quarter[1][1];
        quarter[1][1] = 0.0;
        for (row, quarter) in out[y * 4..].iter_mut().zip(quarter) {
            for (out, value) in row[x * 4..].iter_mut().zip(quarter) {
                *out = value + middle;
            }
        }
    }
    out
}

fn undo_halves(mut block: Small, turned: bool) -> Small {
    let (sum, difference) = (block[0][0], block[1][0]);
    block[0][0] = sum + difference;
    block[1][0] = sum - difference;
    let mut out = block;
    for at in 0..2 {
        let mut half: [[f32; 8]; 4] = std::array::from_fn(|y| block[2 * y + at]);
        undo_small(&mut half);
        for (y, row) in half.iter().enumerate() {
            for (x, &value) in row.iter().enumerate() {
                if turned {
                    out[x][at * 4 + y] = value;
                } else {
                    out[at * 4 + y][x] = value;
                }
            }
        }
    }
    out
}

/// One quarter, with a corner cut off, in a basis of its own; the one beside
/// it as 4×4; and the half above or below as 8×4.
fn undo_corner(block: Small, right: bool, lower: bool) -> Small {
    let (sum, across, down) = (block[0][0], block[0][1], block[1][0]);
    let mut corner = [[0f32; 4]; 4];
    for (at, basis) in CORNER.iter().enumerate() {
        let weight = if at == 0 {
            (sum + across + down) * 4.0
        } else {
            block[at / 4 * 2][at % 4 * 2]
        };
        for (out, basis) in corner.iter_mut().flatten().zip(basis) {
            *out += weight * basis;
        }
    }
    let mut beside: [[f32; 4]; 4] =
        std::array::from_fn(|a| std::array::from_fn(|b| block[2 * b][2 * a + 1]));
    beside[0][0] = sum - across + down;
    undo_small(&mut beside);
    let mut half: [[f32; 8]; 4] = std::array::from_fn(|y| block[2 * y + 1]);
    half[0][0] = sum - down;
    undo_small(&mut half);

    let mut out = [[0f32; 8]; 8];
    let (upper, other) = if lower { (4, 0) } else { (0, 4) };
    let (left, next) = if right { (4, 0) } else { (0, 4) };
    for y in 0..4 {
        for x in 0..4 {
            let from = if lower { 3 - y } else { y };
            out[upper + y][left + x] = corner[from][if right { 3 - x } else { x }];
        }
        out[upper + y][next..next + 4].copy_from_slice(&beside[y]);
        out[other + y] = half[y];
    }
    out
}

/// The basis of the corner transform, a frequency in each row.
#[rustfmt::skip]
const CORNER: [[f32; 16]; 16] = [
    [
        0.25, 0.25, 0.25, 0.25,
        0.25, 0.25, 0.25, 0.25,
        0.25, 0.25, 0.25, 0.25,
        0.25, 0.25, 0.25, 0.25,
    ],
    [
        0.876_902_93, 0.220_651_8, -0.101_400_5, -0.101_400_5,
        0.220_651_8, -0.101_400_5, -0.101_400_5, -0.101_400_5,
        -0.101_400_5, -0.101_400_5, -0.101_400_5, -0.101_400_5,
        -0.101_400_5, -0.101_400_5, -0.101_400_5, -0.101_400_5,
    ],
    [
        0.0, 0.0, 0.406_700_76, 0.444_448_17,
        0.0, 0.0, 0.195_744, 0.292_91,
        -0.406_700_76, -0.195_744, 0.0, 0.113_790_74,
        -0.444_448_17, -0.292_91, -0.113_790_74, 0.0,
    ],
    [
        0.0, 0.0, -0.212_557_48, 0.308_549_7,
        0.0, 0.470_670_23, -0.162_120_52, 0.0,
        -0.212_557_48, -0.162_120_52, -0.470_670_23, -0.146_429_2,
        0.308_549_7, 0.0, -0.146_429_2, 0.425_114_96,
    ],
    [
        0.0, -std::f32::consts::FRAC_1_SQRT_2, 0.0, 0.0,
        std::f32::consts::FRAC_1_SQRT_2, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
    ],
    [
        -0.410_537_76, 0.623_548_54, -0.064_350_72, -0.064_350_72,
        0.623_548_54, -0.064_350_72, -0.064_350_72, -0.064_350_72,
        -0.064_350_72, -0.064_350_72, -0.064_350_72, -0.064_350_72,
        -0.064_350_72, -0.064_350_72, -0.064_350_72, -0.064_350_72,
    ],
    [
        0.0, 0.0, -0.451_755_66, 0.158_545_04,
        0.0, -0.040_385_15, 0.007_418_23, 0.393_510_34,
        -0.451_755_66, 0.007_418_23, 0.110_741_66, 0.082_981_63,
        0.158_545_04, 0.393_510_34, 0.082_981_63, -0.451_755_66,
    ],
    [
        0.0, 0.0, -0.304_684_75, 0.511_261_6,
        0.0, 0.0, -0.290_480_13, -0.065_787_02,
        0.304_684_75, 0.290_480_13, 0.0, -0.238_897_74,
        -0.511_261_6, 0.065_787_02, 0.238_897_74, 0.0,
    ],
    [
        0.0, 0.0, 0.301_792_95, 0.257_923_63,
        0.0, 0.162_723_4, 0.095_200_23, 0.0,
        0.301_792_95, 0.095_200_23, -0.162_723_4, -0.353_123_85,
        0.257_923_63, 0.0, -0.353_123_85, -0.603_585_9,
    ],
    [
        0.0, 0.0, 0.408_248_29, 0.0,
        0.0, 0.0, 0.0, -0.408_248_29,
        -0.408_248_29, 0.0, 0.0, -0.408_248_29,
        0.0, 0.408_248_29, 0.408_248_29, 0.0,
    ],
    [
        0.0, 0.0, 0.174_786_7, 0.081_261_12,
        0.0, 0.0, -0.367_539_8, -0.307_882_21,
        -0.174_786_7, 0.367_539_8, 0.0, 0.482_668_9,
        -0.081_261_12, 0.307_882_21, -0.482_668_9, 0.0,
    ],
    [
        0.0, 0.0, -0.211_056_01, 0.185_671_8,
        0.0, 0.0, 0.492_158_6, -0.385_250_14,
        0.211_056_01, -0.492_158_6, 0.0, 0.174_194_13,
        -0.185_671_8, 0.385_250_14, -0.174_194_13, 0.0,
    ],
    [
        0.0, 0.0, -0.142_660_85, -0.341_644_68,
        0.0, 0.736_749_75, 0.246_271_08, -0.085_740_19,
        -0.142_660_85, 0.246_271_08, 0.148_833_99, -0.047_686_8,
        -0.341_644_68, -0.085_740_19, -0.047_686_8, -0.142_660_85,
    ],
    [
        0.0, 0.0, -0.138_135_4, 0.330_228_26,
        0.0, 0.087_551_15, -0.079_467_07, -0.461_337_49,
        -0.138_135_4, -0.079_467_07, 0.497_246_47, 0.125_380_59,
        0.330_228_26, -0.461_337_49, 0.125_380_59, -0.138_135_4,
    ],
    [
        0.0, 0.0, -0.174_376_03, 0.070_279_07,
        0.0, -0.292_102_66, 0.362_381_73, 0.0,
        -0.174_376_03, 0.362_381_73, 0.292_102_66, -0.432_660_8,
        0.070_279_07, 0.0, -0.432_660_8, 0.348_752_05,
    ],
    [
        0.0, 0.0, 0.113_549_87, -0.074_175_05,
        0.0, 0.194_028_93, -0.435_190_5, 0.219_186_85,
        0.113_549_87, -0.435_190_5, 0.555_044_38, -0.254_682_77,
        -0.074_175_05, 0.219_186_85, -0.254_682_77, 0.113_549_87,
    ],
];

#[cfg(test)]
mod tests {
    use super::*;

    /// The definition, for comparison.
    fn slow(block: &[f32], width: usize, height: usize) -> Vec<f32> {
        let wave = |k: usize, at: usize, n: usize| {
            let scale = if k == 0 {
                1.0
            } else {
                std::f64::consts::SQRT_2
            };
            let angle = (k * (2 * at + 1)) as f64 / (2 * n) as f64;
            (angle * std::f64::consts::PI).cos() * scale
        };
        let mut out = Vec::new();
        let given = block.iter().enumerate().filter(|(_, value)| **value != 0.0);
        let given: Vec<_> = given.collect();
        for y in 0..height {
            for x in 0..width {
                let mut sum = 0.0;
                for &(at, value) in &given {
                    let (v, u) = (at / width, at % width);
                    sum += f64::from(*value) * wave(v, y, height) * wave(u, x, width);
                }
                out.push(sum as f32);
            }
        }
        out
    }

    #[test]
    fn cosines_match_their_definition() {
        let mut room = Room::new();
        for (width, height) in [(8, 8), (16, 8), (8, 32), (64, 64), (128, 256)] {
            let mut block = vec![0.0; width * height];
            for at in 0..12 {
                block[at * 7919 % (width * height)] = at as f32 - 5.5;
            }
            let expected = slow(&block, width, height);
            let mut out = vec![0.0; width * height];
            undo_large(&mut block, width, height, &mut room, &mut out, width);
            for (got, expected) in out.iter().zip(expected) {
                assert!((got - expected).abs() < 1e-3, "{width}x{height}");
            }
        }
    }

    #[test]
    fn a_smooth_low_picture_gives_its_means() {
        let transform = Transform::new(5).unwrap();
        let low: Vec<f32> = (0..16)
            .map(|at| (at % 4) as f32 + (at / 4) as f32)
            .collect();
        let mut block = vec![0.0; 32 * 32];
        let mut out = vec![0.0; 32 * 32];
        transform.undo(&mut block, (&low, 4), &mut Room::new(), &mut out, 32);
        for (at, low) in low.iter().enumerate() {
            let (left, top) = (at % 4 * 8, at / 4 * 8);
            let sum: f32 = (0..64)
                .map(|i| out[(top + i / 8) * 32 + left + i % 8])
                .sum();
            assert!((sum / 64.0 - low).abs() < 1e-3, "{sum} {low}");
        }
    }
}
