//! How finely each frequency of a block is stored.

use super::bits::Bits;
use super::dct::Transform;
use super::invalid;
use super::modular::{Shape, Stream};
use std::f32::consts::SQRT_2;
use std::io;
use std::rc::Rc;

/// Weights by distance from the lowest frequency: the first, then how each
/// next band changes.
type Bands = Vec<f32>;

#[derive(Clone)]
enum Weights {
    Hornuss([[f32; 3]; 3]),
    Pairs([[f32; 6]; 3]),
    Quarters([[f32; 2]; 3], [Bands; 3]),
    Halves([[f32; 1]; 3], [Bands; 3]),
    Corner([[f32; 9]; 3], [Bands; 3], [Bands; 3]),
    Bands([Bands; 3]),
    /// Every step written out.
    Raw([Vec<f32>; 3]),
}

const KINDS: usize = 17;
/// The sides of the weights of each kind, the longer first.
const SIZES: [(usize, usize); KINDS] = [
    (8, 8),
    (8, 8),
    (8, 8),
    (8, 8),
    (16, 16),
    (32, 32),
    (16, 8),
    (32, 8),
    (32, 16),
    (8, 8),
    (8, 8),
    (64, 64),
    (64, 32),
    (128, 128),
    (128, 64),
    (256, 256),
    (256, 128),
];

fn bands(values: [&[f32]; 3]) -> [Bands; 3] {
    values.map(<[f32]>::to_vec)
}

/// The bands of the largest blocks differ only in the first.
fn large_bands(first: [f32; 3]) -> Weights {
    const REST: [[f32; 7]; 3] = [
        [
            -1.025,
            -0.78,
            -0.65012,
            -0.190_415_74,
            -0.208_193_96,
            -0.421_064,
            -0.327_338_46,
        ],
        [
            -0.304_195_82,
            -0.363_303_63,
            -0.356_603_8,
            -0.344_307_45,
            -0.336_995_93,
            -0.301_808_66,
            -0.273_216_84,
        ],
        [-1.2, -1.2, -0.8, -0.7, -0.7, -0.4, -0.5],
    ];
    Weights::Bands(std::array::from_fn(|c| {
        std::iter::once(first[c]).chain(REST[c]).collect()
    }))
}

impl Weights {
    #[rustfmt::skip]
    fn usual(kind: usize) -> Self {
        let halves = || bands([
            &[2198.0505, -0.962_696_25, -0.761_942_5, -0.655_114_05],
            &[764.365_54, -0.926_302, -0.967_523, -0.278_452_9],
            &[527.107_54, -1.459_438_6, -1.450_082_1, -1.584_372_3],
        ]);
        let quarters = || bands([
            &[2200.0, 0.0, 0.0, 0.0],
            &[392.0, 0.0, 0.0, 0.0],
            &[112.0, -0.25, -0.25, -0.5],
        ]);
        Self::Bands(bands(match kind {
            0 => [
                &[3150.0, 0.0, -0.4, -0.4, -0.4, -2.0],
                &[560.0, 0.0, -0.3, -0.3, -0.3, -0.3],
                &[512.0, -2.0, -1.0, 0.0, -1.0, -2.0],
            ],
            1 => return Self::Hornuss([
                [280.0, 3160.0, 3160.0],
                [60.0, 864.0, 864.0],
                [18.0, 200.0, 200.0],
            ]),
            2 => return Self::Pairs([
                [3840.0, 2560.0, 1280.0, 640.0, 480.0, 300.0],
                [960.0, 640.0, 320.0, 180.0, 140.0, 120.0],
                [640.0, 320.0, 128.0, 64.0, 32.0, 16.0],
            ]),
            3 => return Self::Quarters([[1.0; 2]; 3], quarters()),
            4 => [
                &[8996.873, -1.300_077_8, -0.494_245_3, -0.439_093_77, -0.635_010_2, -0.901_772_6, -1.616_209_9],
                &[3191.4836, -0.674_245_83, -0.807_458_16, -0.449_258_4, -0.358_654_4, -0.313_223_9, -0.376_150_25],
                &[1157.504, -2.053_142_3, -1.4, -0.506_871_3, -0.427_087_3, -1.485_683_4, -4.920_914],
            ],
            5 => [
                &[15718.408, -1.025, -0.98, -0.9012, -0.4, -0.488_193_96, -0.421_064, -0.27],
                &[7305.7637, -0.804_195_8, -0.763_303_64, -0.556_603_8, -0.497_853_04, -0.436_995_92, -0.401_808_68, -0.273_216_84],
                &[3803.5317, -3.060_733_6, -2.041_327, -2.023_565, -0.549_538_97, -0.4, -0.4, -0.3],
            ],
            6 => [
                &[7240.7734, -0.7, -0.7, -0.2, -0.2, -0.2, -0.5],
                &[1448.1547, -0.5, -0.5, -0.5, -0.2, -0.2, -0.2],
                &[506.854_13, -1.4, -0.2, -0.5, -0.5, -1.5, -3.6],
            ],
            7 => [
                &[16283.249, -1.781_284_6, -1.630_905_9, -1.038_217_9, -0.85, -0.7, -0.9, -1.236_063_8],
                &[5089.1577, -0.320_049_4, -0.353_628_5, -0.3034, -0.61, -0.5, -0.5, -0.6],
                &[3397.7761, -0.321_327_36, -0.345_076_2, -0.7034, -0.9, -1.0, -1.0, -1.175_460_6],
            ],
            8 => [
                &[13844.971, -0.971_138, -0.658, -0.42026, -0.22712, -0.2206, -0.226, -0.6],
                &[4798.964, -0.611_253_1, -0.837_707_9, -0.790_148_6, -0.269_272_74, -0.382_727_68, -0.229_242_22, -0.207_190_99],
                &[1807.2369, -1.2, -1.2, -0.7, -0.7, -0.7, -0.4, -0.5],
            ],
            9 => return Self::Halves([[1.0]; 3], halves()),
            10 => return Self::Corner([
                [3072.0, 3072.0, 256.0, 256.0, 256.0, 414.0, 0.0, 0.0, 0.0],
                [1024.0, 1024.0, 50.0, 50.0, 50.0, 58.0, 0.0, 0.0, 0.0],
                [384.0, 384.0, 12.0, 12.0, 12.0, 22.0, -0.25, -0.25, -0.25],
            ], halves(), quarters()),
            11 => return large_bands([23966.166, 8380.191, 4493.024]),
            12 => return large_bands([15358.898, 5597.3604, 2919.9617]),
            13 => return large_bands([47932.332, 16760.383, 8986.048]),
            14 => return large_bands([30717.797, 11194.721, 5839.9233]),
            15 => return large_bands([95864.664, 33520.766, 17972.096]),
            _ => return large_bands([61435.594, 24209.441, 12979.847]),
        }))
    }

    fn read(bits: &mut Bits<'_>, kind: usize, stream: Stream<'_>) -> io::Result<Self> {
        let mode = bits.bits(3);
        if (1..=5).contains(&mode) && !matches!(kind, 0..=3 | 9 | 10) {
            return Err(invalid("JPEG XL weights are of a wrong kind"));
        }
        Ok(match mode {
            0 => Self::usual(kind),
            1 => Self::Hornuss(read_fixed(bits)?),
            2 => Self::Pairs(read_fixed(bits)?),
            3 => Self::Quarters(read_fixed(bits)?, read_bands(bits)?),
            4 => Self::Halves(read_fixed(bits)?, read_bands(bits)?),
            5 => {
                let mut fixed: [[f32; 9]; 3] = read_fixed(bits)?;
                for value in fixed.iter_mut().flat_map(|values| &mut values[..6]) {
                    *value *= 64.0;
                }
                Self::Corner(fixed, read_bands(bits)?, read_bands(bits)?)
            }
            6 => Self::Bands(read_bands(bits)?),
            _ => {
                let scale = bits.f16()?;
                let (width, height) = SIZES[kind];
                let shapes = vec![Shape::new(width, height); 3];
                let channels = stream.read(bits, shapes)?;
                let mut channels = channels.into_iter();
                Self::Raw([(); 3].map(|()| {
                    let data = channels.next().map(|channel| channel.data);
                    let data = data.unwrap_or_default().into_iter();
                    data.map(|value| value as f32 * scale).collect()
                }))
            }
        })
    }

    /// What to multiply each stored value by, in rows of the longer side.
    fn steps(&self, kind: usize, c: usize) -> io::Result<Vec<f32>> {
        let (width, height) = SIZES[kind];
        let mut out = vec![0f32; width * height];
        match self {
            Self::Raw(steps) => out.copy_from_slice(&steps[c]),
            Self::Bands(bands) => by_distance(&bands[c], width, height, &mut out)?,
            Self::Hornuss(fixed) => {
                let [rest, near, far] = fixed[c];
                out.fill(rest);
                out[0] = 1.0;
                out[1] = near;
                out[8] = near;
                out[9] = far;
            }
            Self::Pairs(fixed) => {
                out[0] = 1.0;
                for (at, &value) in fixed[c].iter().enumerate() {
                    let side = 1 << (at / 2);
                    for a in side..2 * side {
                        if at % 2 == 0 {
                            for b in 0..side {
                                out[b * 8 + a] = value;
                                out[a * 8 + b] = value;
                            }
                        } else {
                            out[a * 8 + side..][..side].fill(value);
                        }
                    }
                }
            }
            Self::Quarters(fixed, bands) => {
                let mut quarter = [0f32; 16];
                by_distance(&bands[c], 4, 4, &mut quarter)?;
                for (at, out) in out.iter_mut().enumerate() {
                    *out = quarter[at / 16 * 4 + at % 8 / 2];
                }
                out[1] /= fixed[c][0];
                out[8] /= fixed[c][0];
                out[9] /= fixed[c][1];
            }
            Self::Halves(fixed, bands) => {
                let mut half = [0f32; 32];
                by_distance(&bands[c], 8, 4, &mut half)?;
                for (at, out) in out.iter_mut().enumerate() {
                    *out = half[at / 16 * 8 + at % 8];
                }
                out[8] /= fixed[c][0];
            }
            Self::Corner(fixed, halves, quarters) => {
                corner(&fixed[c], &halves[c], &quarters[c], &mut out)?;
            }
        }
        if !matches!(self, Self::Raw(_)) {
            for value in &mut out {
                *value = 1.0 / *value;
            }
        }
        // Written so that what is not a number fails too.
        if !out.iter().all(|&value| value > 0.0 && value < 1e8) {
            return Err(invalid("a JPEG XL weight is out of range"));
        }
        Ok(out)
    }
}

fn read_fixed<const N: usize>(bits: &mut Bits<'_>) -> io::Result<[[f32; N]; 3]> {
    let mut out = [[0.0; N]; 3];
    for value in out.iter_mut().flatten() {
        *value = bits.f16()?;
    }
    Ok(out)
}

fn read_bands(bits: &mut Bits<'_>) -> io::Result<[Bands; 3]> {
    let count = bits.bits(4) as usize + 1;
    let mut out = [(); 3].map(|()| vec![0.0; count]);
    for bands in &mut out {
        for value in bands.iter_mut() {
            *value = bits.f16()?;
        }
        bands[0] *= 64.0;
    }
    Ok(out)
}

/// The bands themselves, from the first and how each next changes.
fn unfold(bands: &[f32]) -> io::Result<Vec<f32>> {
    let mut last = bands[0];
    let mut out = vec![last];
    for &change in &bands[1..] {
        last *= if change > 0.0 {
            1.0 + change
        } else {
            1.0 / (1.0 - change)
        };
        if last <= 0.0 {
            return Err(invalid("a JPEG XL weight is out of range"));
        }
        out.push(last);
    }
    Ok(out)
}

/// The value at `at` of 0 to 1 along the bands.
fn between(at: f32, bands: &[f32]) -> f32 {
    let [only] = bands else {
        let at = at * (bands.len() - 1) as f32;
        let below = (at as usize).min(bands.len() - 2);
        let (a, b) = (bands[below], bands[below + 1]);
        return a * (b / a).powf(at - below as f32);
    };
    *only
}

fn by_distance(bands: &[f32], width: usize, height: usize, out: &mut [f32]) -> io::Result<()> {
    let bands = unfold(bands)?;
    for (y, row) in out.chunks_exact_mut(width).enumerate() {
        let down = y as f32 / (height - 1) as f32;
        for (x, out) in row.iter_mut().enumerate() {
            let across = x as f32 / (width - 1) as f32;
            let distance = (across * across + down * down).sqrt();
            *out = between(distance / (SQRT_2 + 1e-6), &bands);
        }
    }
    Ok(())
}

fn corner(fixed: &[f32; 9], halves: &[f32], quarters: &[f32], out: &mut [f32]) -> io::Result<()> {
    /// The frequency of each part of the corner's basis.
    #[rustfmt::skip]
    const FREQUENCIES: [f32; 16] = [
        0.0, 0.0, 0.851_777_9, 5.377_784_3,
        0.0, 0.0, 4.734_748, 5.449_245_5,
        1.659_827, 4.0, 7.275_749, 10.423_227,
        2.662_932_4, 7.630_657_7, 8.962_389, 12.971_662,
    ];
    const LOWEST: f32 = FREQUENCIES[2];
    const HIGHEST: f32 = FREQUENCIES[15];
    let mut half = [0f32; 32];
    by_distance(halves, 8, 4, &mut half)?;
    let mut quarter = [0f32; 16];
    by_distance(quarters, 4, 4, &mut quarter)?;
    let bands = unfold(&fixed[5..])?;
    for y in 0..4 {
        for x in 0..4 {
            let frequency = FREQUENCIES[y * 4 + x] - LOWEST;
            out[y * 16 + x * 2] = match (x, y) {
                (0, 0) => 1.0,
                (0, 1) => fixed[2],
                (1, 0) => fixed[3],
                (1, 1) => fixed[4],
                _ => between(frequency / (HIGHEST - LOWEST + 1e-6), &bands),
            };
            out[y * 16 + x * 2 + 1] = quarter[y * 4 + x];
        }
        out[y * 16 + 8..][..8].copy_from_slice(&half[y * 8..][..8]);
    }
    out[1] = fixed[1];
    out[8] = fixed[0];
    Ok(())
}

/// The steps for the X, Y, and B coefficients of a block, in its rows.
pub(super) type Steps = Rc<[Vec<f32>; 3]>;

/// The weights of a frame. Steps are worked out for the kinds of blocks it
/// has.
pub(super) struct WeightSet {
    given: Vec<Weights>,
    steps: [Option<Steps>; Transform::COUNT],
}

impl WeightSet {
    /// `stream`: the first that may follow.
    pub(super) fn read(bits: &mut Bits<'_>, stream: Stream<'_>) -> io::Result<Self> {
        let usual = bits.bool();
        let read = |kind| {
            if usual {
                return Ok(Weights::usual(kind));
            }
            bits.check()?;
            Weights::read(bits, kind, stream.after(kind))
        };
        Ok(Self {
            given: (0..KINDS).map(read).collect::<io::Result<_>>()?,
            steps: [const { None }; Transform::COUNT],
        })
    }

    pub(super) fn steps(&mut self, kind: usize, transform: &Transform) -> io::Result<Steps> {
        if let Some(steps) = &self.steps[kind] {
            return Ok(Rc::clone(steps));
        }
        let mut all = [const { Vec::new() }; 3];
        for (c, steps) in all.iter_mut().enumerate() {
            *steps = self.given[transform.matrix].steps(transform.matrix, c)?;
            if transform.is_turned() {
                let (long, short) = SIZES[transform.matrix];
                let turned = (0..long * short).map(|at| steps[at % short * long + at / short]);
                *steps = turned.collect();
            }
        }
        let steps = Rc::new(all);
        self.steps[kind] = Some(Rc::clone(&steps));
        Ok(steps)
    }
}
