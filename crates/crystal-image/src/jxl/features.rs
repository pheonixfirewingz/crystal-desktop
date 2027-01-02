//! What is drawn over a frame once it is decoded: patches from earlier
//! frames, splines, and noise; and the enlarging of frames stored smaller.

use super::bits::{Bits, signed};
use super::entropy::{Codes, Symbols};
use super::header::{FrameHeader, ImageHeader};
use super::invalid;
use super::plane::{Plane, mirror};
use std::io;

/// The weights for enlarging twice.
#[rustfmt::skip]
const DOUBLE: [f32; 15] = [
    -0.017_162, -0.034_523_03, -0.040_221_74, -0.029_210_14, -0.006_246_45,
    0.141_110_91, 0.288_967_55, 0.002_787_18, -0.016_102_67, 0.566_615_5,
    0.037_776_07, -0.019_866_94, -0.031_447_31, -0.011_850_68, -0.002_135_39,
];

/// The weights for enlarging four times.
#[rustfmt::skip]
const FOURFOLD: [f32; 55] = [
    -0.024_190_67, -0.034_919_87, -0.036_933_51, -0.030_942_85, -0.005_297_85,
    -0.016_634_32, -0.035_568_63, -0.038_889_05, -0.035_168_5, -0.009_894_69,
    0.236_519_58, 0.333_929_45, -0.010_735_43, -0.013_131_81, -0.035_566_94,
    0.130_481_75, 0.401_030_25, 0.039_511_5, -0.020_775_84, 0.469_142,
    -0.002_092_7, -0.014_845_89, -0.040_648_06, 0.189_425_3, 0.562_798_9,
    0.066_744, -0.023_354_94, -0.035_516_82, -0.007_548_3, -0.022_679_19,
    -0.023_635_78, 0.003_158_04, -0.033_990_98, -0.013_595_19, -0.000_916_53,
    -0.003_354_67, -0.011_632_94, -0.016_102_94, -0.009_740_88, -0.001_916_22,
    -0.010_954_46, -0.031_984_64, -0.044_551_21, -0.027_997_9, -0.006_459_12,
    0.063_905_99, 0.229_638_88, 0.006_309_81, -0.018_973_49, 0.675_372_68,
    0.084_833_69, -0.025_349_94, -0.022_051_97, -0.016_679_99, -0.003_844_43,
];

/// The weights for enlarging eight times.
#[rustfmt::skip]
const EIGHTFOLD: [f32; 210] = [
    -0.029_286_13, -0.037_063_53, -0.037_838_12, -0.033_245_58, -0.004_476_32,
    -0.025_194_06, -0.037_526_01, -0.039_015_08, -0.036_632_85, -0.006_466_49,
    -0.020_664_07, -0.038_386_33, -0.040_021_01, -0.039_000_35, -0.009_019_73,
    -0.016_263_93, -0.039_541_48, -0.040_466_2, -0.039_796_21, -0.012_244_85,
    0.298_953_3, 0.357_577_1, -0.024_475_52, -0.010_817_48, -0.043_145_94,
    0.239_032_2, 0.411_193, -0.005_730_46, -0.014_502_39, -0.042_468_45,
    0.175_676_18, 0.452_206_43, 0.022_877_57, -0.019_367_83, -0.035_832_55,
    0.115_724_72, 0.474_167_33, 0.062_844_4, -0.026_850_66, 0.427_200_5,
    -0.022_489_39, -0.011_552_73, -0.045_627_55, 0.286_894_96, 0.490_938_7,
    -0.000_078_91, -0.015_459_26, -0.045_626_59, 0.212_389_2, 0.539_809_34,
    0.033_694_74, -0.020_702_11, -0.038_669_88, 0.142_295_5, 0.565_934,
    0.080_451_81, -0.028_882_98, -0.036_809_18, -0.005_422_29, -0.029_204_77,
    -0.027_885_74, -0.021_181_8, -0.039_424_02, -0.007_755_47, -0.024_336_14,
    -0.031_939_43, -0.020_308_28, -0.040_440_14, -0.010_740_16, -0.019_308_22,
    -0.036_203_99, -0.019_741_25, -0.039_195_45, -0.014_560_93, -0.000_450_72,
    -0.003_601_1, -0.010_202_07, -0.012_319_07, -0.006_389_88, -0.000_715_92,
    -0.002_791_22, -0.009_571_15, -0.012_883_27, -0.007_309_37, -0.001_077_83,
    -0.002_101_56, -0.008_907_05, -0.013_176_68, -0.008_138_95, -0.001_534_91,
    -0.021_284_81, -0.041_730_44, -0.048_314_87, -0.032_931_9, -0.005_252_6,
    -0.017_203_22, -0.040_527_36, -0.050_457_06, -0.036_073_17, -0.007_380_3,
    -0.013_417_64, -0.039_656_29, -0.051_516_16, -0.038_148_86, -0.010_058_19,
    0.189_682_73, 0.330_636_84, -0.013_001_05, -0.013_729_5, -0.040_174_65,
    0.137_278_32, 0.364_022_34, 0.010_278_9, -0.018_321_07, -0.033_650_72,
    0.087_345_06, 0.381_942_95, 0.043_382_28, -0.025_259_93, 0.564_081_26,
    0.004_583_52, -0.016_482_27, -0.048_878_68, 0.245_855_2, 0.620_261_4,
    0.043_148_07, -0.022_137_37, -0.041_580_14, 0.166_372_9, 0.650_270_2,
    0.096_216_36, -0.031_013_88, -0.040_827_42, -0.009_045_19, -0.027_909_22,
    -0.021_178_18, 0.007_986_62, -0.039_957_11, -0.012_434_27, -0.022_317_05,
    -0.029_462_66, 0.009_920_55, -0.036_002_83, -0.016_849_2, -0.001_116_84,
    -0.004_112_04, -0.012_971_3, -0.017_237_25, -0.010_225_45, -0.001_653_06,
    -0.003_131_1, -0.012_180_16, -0.017_632_66, -0.011_256_2, -0.002_316_63,
    -0.013_741_49, -0.037_976_2, -0.051_429_37, -0.031_173_07, -0.005_819_14,
    -0.010_640_03, -0.036_080_89, -0.052_721_68, -0.033_756_7, -0.007_955_86,
    0.096_281_04, 0.271_299_9, -0.003_537_79, -0.017_341_51, -0.031_539_81,
    0.056_862_3, 0.285_009_98, 0.022_305_94, -0.023_749_55, 0.682_143_3,
    0.050_180_48, -0.023_208_52, -0.043_836_16, 0.184_594_74, 0.715_179_75,
    0.108_056_13, -0.032_636_77, -0.036_376_39, -0.013_943_73, -0.025_112_03,
    -0.017_286_36, 0.054_073_31, -0.028_675_68, -0.018_931_31, -0.002_408_54,
    -0.004_465_11, -0.016_361_87, -0.023_770_53, -0.015_228_48, -0.003_333_34,
    -0.008_199_75, -0.029_641_69, -0.044_992_87, -0.027_453_5, -0.006_124_08,
    0.027_274_16, 0.194_466, 0.001_598_32, -0.022_324_73, 0.749_825_06,
    0.114_526_2, -0.033_480_48, -0.016_056_81, -0.020_703_39, -0.004_582_23,
];

/// The weights for enlarging, by how many times.
#[derive(Clone)]
pub(super) struct Kernels {
    double: Vec<f32>,
    fourfold: Vec<f32>,
    eightfold: Vec<f32>,
}

impl Default for Kernels {
    fn default() -> Self {
        Self {
            double: DOUBLE.to_vec(),
            fourfold: FOURFOLD.to_vec(),
            eightfold: EIGHTFOLD.to_vec(),
        }
    }
}

impl Kernels {
    pub(super) fn read(bits: &mut Bits<'_>) -> io::Result<Self> {
        let mut kernels = Self::default();
        let given = bits.bits(3);
        let sets = [
            &mut kernels.double,
            &mut kernels.fourfold,
            &mut kernels.eightfold,
        ];
        for (at, weights) in sets.into_iter().enumerate() {
            if given >> at & 1 == 1 {
                for weight in weights {
                    *weight = bits.f16()?;
                }
            }
        }
        Ok(kernels)
    }

    /// Enlarges `plane` by `1 << shift`, then crops it.
    pub(super) fn enlarge(&self, plane: Plane, shift: u32, width: usize, height: usize) -> Plane {
        let mut plane = plane;
        let mut left = shift;
        while left > 0 {
            let step = left.min(3);
            left -= step;
            let (columns, rows) = (width.div_ceil(1 << left), height.div_ceil(1 << left));
            let weights = match step {
                1 => &self.double,
                2 => &self.fourfold,
                _ => &self.eightfold,
            };
            plane = enlarge(&plane, 1 << step, weights, columns, rows);
        }
        plane
    }
}

/// Each new pixel is a weighted sum of the 5×5 old ones around, but no
/// darker or brighter than all of them.
fn enlarge(plane: &Plane, times: usize, weights: &[f32], width: usize, height: usize) -> Plane {
    // The weights are given for the upper left quarter of the new pixels, of
    // a matrix that is symmetric.
    let half = times / 2;
    let mut kernels = vec![[0f32; 25]; times * times];
    let mut weights = weights.iter();
    for a in 0..5 * half {
        for b in a..5 * half {
            let weight = weights.next().copied().unwrap_or(0.0);
            for (row, column) in [(a, b), (b, a)] {
                let (y, ky) = (row / 5, row % 5);
                let (x, kx) = (column / 5, column % 5);
                for (y, ky) in [(y, ky), (times - 1 - y, 4 - ky)] {
                    for (x, kx) in [(x, kx), (times - 1 - x, 4 - kx)] {
                        kernels[y * times + x][ky * 5 + kx] = weight;
                    }
                }
            }
        }
    }
    let mut out = Plane::new(width, height);
    let mut rows: [Vec<f32>; 5] = Default::default();
    for (y, out) in out.data.chunks_exact_mut(width).enumerate() {
        let at = y / times;
        if y % times == 0 {
            for (step, row) in rows.iter_mut().enumerate() {
                plane.padded_row(at as isize + step as isize - 2, 2, row);
            }
        }
        let kernels = &kernels[y % times * times..][..times];
        for (x, out) in out.chunks_mut(times).enumerate() {
            let mut near = [0f32; 25];
            for (near, row) in near.chunks_exact_mut(5).zip(&rows) {
                near.copy_from_slice(&row[x..x + 5]);
            }
            let low = near.iter().copied().fold(f32::INFINITY, f32::min);
            let high = near.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            for (out, kernel) in out.iter_mut().zip(kernels) {
                let sum: f32 = kernel.iter().zip(&near).map(|(a, b)| a * b).sum();
                *out = sum.max(low).min(high);
            }
        }
    }
    out
}

/// How a patch goes on the frame, or a frame on an earlier one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mix {
    Nothing,
    Replace,
    Add,
    Multiply,
    /// By alpha, the patch above the frame or below it.
    Blend {
        below: bool,
    },
    MultiplyAdd {
        below: bool,
    },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Mixing {
    pub(super) mode: Mix,
    pub(super) alpha: usize,
    pub(super) clamp: bool,
}

/// Part of a saved frame and where it goes.
pub(super) struct Patch {
    pub(super) source: usize,
    pub(super) left: usize,
    pub(super) top: usize,
    pub(super) width: usize,
    pub(super) height: usize,
    /// Its places, with a blending for the colours and each extra channel.
    pub(super) places: Vec<(i32, i32, Vec<Mixing>)>,
}

pub(super) fn read_patches(
    bits: &mut Bits<'_>,
    image: &ImageHeader,
    frame: &FrameHeader,
) -> io::Result<Vec<Patch>> {
    use super::header::ExtraKind;
    let wrong = || invalid("a JPEG XL patch is wrong");
    let alphas: Vec<usize> = (0..image.extras.len())
        .filter(|&at| matches!(image.extras[at].kind, ExtraKind::Alpha { .. }))
        .collect();
    let codes = Codes::read(bits, 10)?;
    let mut symbols = Symbols::new(&codes, bits);
    let pixels = frame.width as usize * frame.height as usize;
    let most = (pixels / 16).min(1 << 24);
    let count = symbols.read(bits, 0) as usize;
    if count > most {
        return Err(invalid("too many JPEG XL patches"));
    }
    let mut places_left = most * 4;
    let mut patches = Vec::new();
    for _ in 0..count {
        let source = symbols.read(bits, 1) as usize;
        if source > 3 {
            return Err(wrong());
        }
        let [left, top] = [(); 2].map(|()| symbols.read(bits, 3) as usize);
        let [width, height] = [(); 2].map(|()| symbols.read(bits, 2) as usize + 1);
        let count = symbols.read(bits, 7) as usize + 1;
        places_left = places_left
            .checked_sub(count)
            .ok_or_else(|| invalid("too many JPEG XL patches"))?;
        bits.check()?;
        let mut places: Vec<(i32, i32, Vec<Mixing>)> = Vec::new();
        for _ in 0..count {
            let (x, y) = match places.last() {
                None => {
                    let [x, y] = [(); 2].map(|()| i32::try_from(symbols.read(bits, 4)));
                    (x.map_err(|_| wrong())?, y.map_err(|_| wrong())?)
                }
                Some(&(x, y, _)) => {
                    let [dx, dy] = [(); 2].map(|()| symbols.read_signed(bits, 6));
                    (
                        x.checked_add(dx).ok_or_else(wrong)?,
                        y.checked_add(dy).ok_or_else(wrong)?,
                    )
                }
            };
            let mut blendings = Vec::with_capacity(image.extras.len() + 1);
            for _ in 0..=image.extras.len() {
                let raw = symbols.read(bits, 5);
                let mode = match raw {
                    0 => Mix::Nothing,
                    1 => Mix::Replace,
                    2 => Mix::Add,
                    3 => Mix::Multiply,
                    4 | 5 => Mix::Blend { below: raw == 5 },
                    6 | 7 => Mix::MultiplyAdd { below: raw == 7 },
                    _ => return Err(wrong()),
                };
                let alpha = if raw >= 4 && alphas.len() > 1 {
                    symbols.read(bits, 8) as usize
                } else {
                    alphas.first().copied().unwrap_or(0)
                };
                let clamp = raw >= 3 && symbols.read(bits, 9) != 0;
                if raw >= 4 && alpha >= image.extras.len() {
                    return Err(wrong());
                }
                blendings.push(Mixing { mode, alpha, clamp });
            }
            places.push((x, y, blendings));
            bits.check()?;
        }
        patches.push(Patch {
            source,
            left,
            top,
            width,
            height,
            places,
        });
    }
    symbols.finish(bits)?;
    Ok(patches)
}

/// A curve with a colour and a thickness that change along it.
struct Spline {
    points: Vec<[f32; 2]>,
    /// The cosine coefficients of X, Y, B, and the thickness.
    along: [[f32; 32]; 4],
}

pub(super) struct Splines(Vec<Spline>);

impl Splines {
    pub(super) fn read(bits: &mut Bits<'_>, frame: &FrameHeader) -> io::Result<(Self, i32)> {
        let codes = Codes::read(bits, 6)?;
        let mut symbols = Symbols::new(&codes, bits);
        let pixels = frame.width as usize * frame.height as usize;
        let count = symbols.read(bits, 2) as usize;
        if count >= (pixels / 4).min(1 << 24) {
            return Err(invalid("too many JPEG XL splines"));
        }
        let wrong = || invalid("a JPEG XL spline is wrong");
        // Beyond this no curve comes near a picture.
        let place = |value: i64| {
            if value.abs() < 1 << 23 {
                Ok(value)
            } else {
                Err(wrong())
            }
        };
        let mut starts: Vec<[i64; 2]> = Vec::new();
        for at in 0..=count {
            let mut start = [0; 2];
            for (axis, value) in start.iter_mut().enumerate() {
                let raw = symbols.read(bits, 1);
                *value = place(match at.checked_sub(1) {
                    None => i64::from(raw),
                    Some(before) => starts[before][axis] + i64::from(signed(raw)),
                })?;
            }
            starts.push(start);
            bits.check()?;
        }
        let adjust = symbols.read_signed(bits, 0);
        let mut points_left = (pixels / 2).min(1 << 20);
        let mut splines = Vec::new();
        for start in starts {
            let count = symbols.read(bits, 3) as usize;
            points_left = points_left.checked_sub(count).ok_or_else(wrong)?;
            let mut points = vec![start.map(|value| value as f32)];
            let (mut at, mut step) = (start, [0i64; 2]);
            for _ in 0..count {
                for axis in 0..2 {
                    step[axis] = place(step[axis] + i64::from(symbols.read_signed(bits, 4)))?;
                    at[axis] = place(at[axis] + step[axis])?;
                }
                if step == [0; 2] {
                    return Err(wrong());
                }
                points.push(at.map(|value| value as f32));
            }
            let mut along = [[0f32; 32]; 4];
            for value in along.iter_mut().flatten() {
                *value = symbols.read_signed(bits, 5) as f32;
            }
            bits.check()?;
            splines.push(Spline { points, along });
        }
        symbols.finish(bits)?;
        Ok((Self(splines), adjust))
    }

    /// Scales the coefficients. `correlation`: how much of Y is in X and B.
    pub(super) fn dequantize(&mut self, adjust: i32, correlation: [f32; 2]) {
        let adjust = adjust as f32 / 8.0;
        let scale = if adjust >= 0.0 {
            1.0 / (1.0 + adjust)
        } else {
            1.0 - adjust
        };
        for spline in &mut self.0 {
            for (values, weight) in spline.along.iter_mut().zip([0.0042, 0.075, 0.07, 0.3333]) {
                for value in values {
                    *value *= weight * scale;
                }
            }
            let [x, y, b, _] = &mut spline.along;
            for ((x, y), b) in x.iter_mut().zip(y).zip(b) {
                *x += correlation[0] * *y;
                *b += correlation[1] * *y;
            }
        }
    }

    /// Adds the splines to a frame. An error if that takes unreasonably long.
    pub(super) fn draw(&self, planes: &mut [Plane; 3]) -> io::Result<()> {
        let (width, height) = (planes[0].width, planes[0].height);
        let mut work = 1024 * (width * height) as u64 + (1 << 28);
        for spline in &self.0 {
            let dots = dots(&smooth_curve(&spline.points), &mut work)?;
            let length = dots.len() as f32 - 2.0 + dots.last().map_or(0.0, |dot| dot.2);
            for (at, &(x, y, share)) in dots.iter().enumerate() {
                let t = 31.0 * (at as f32 / length).min(1.0);
                let [cx, cy, cb, sigma] = spline.along.map(|values| cosines(&values, t));
                let color = [cx, cy, cb].map(|value| value * share);
                if !sigma.is_finite() || sigma == 0.0 {
                    continue;
                }
                let brightest = color.into_iter().fold(0.01, f32::max);
                let reach = (2.0 * (10f32.ln() * 3.0 + brightest)).sqrt() * sigma.abs();
                let range = |center: f32, side: usize| {
                    let from = (center - reach + 0.5).floor().max(0.0) as usize;
                    from..((center + reach + 1.5).floor().max(0.0) as usize).min(side)
                };
                let (columns, rows) = (range(x, width), range(y, height));
                let area = columns.len() as u64 * rows.len() as u64;
                work = work.checked_sub(area + 64).ok_or_else(too_long)?;
                for row in rows {
                    for column in columns.clone() {
                        let (dx, dy) = (column as f32 - x, row as f32 - y);
                        let half = 0.5 * (dx * dx + dy * dy).sqrt();
                        const STEP: f32 = 0.353_553_4;
                        let ring = erf((half + STEP) / sigma) - erf((half - STEP) / sigma);
                        let strength = 0.25 * sigma * ring * ring;
                        for (plane, color) in planes.iter_mut().zip(color) {
                            plane.row_mut(row)[column] += color * strength;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn too_long() -> io::Error {
    invalid("JPEG XL splines are too long")
}

/// A centripetal Catmull-Rom curve through the points, 16 steps between two.
fn smooth_curve(points: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let &[first, .., last] = points else {
        return points.to_vec();
    };
    let mirrored = |end: [f32; 2], next: [f32; 2]| [2.0 * end[0] - next[0], 2.0 * end[1] - next[1]];
    let mut all = vec![mirrored(first, points[1])];
    all.extend_from_slice(points);
    all.push(mirrored(last, points[points.len() - 2]));
    let mix =
        |a: [f32; 2], b: [f32; 2], t: f32| [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
    let mut curve = Vec::with_capacity(points.len() * 16);
    for near in all.windows(4) {
        curve.push(near[1]);
        let mut knots = [0f32; 4];
        for at in 1..4 {
            let (dx, dy) = (near[at][0] - near[at - 1][0], near[at][1] - near[at - 1][1]);
            knots[at] = knots[at - 1] + (dx * dx + dy * dy).powf(0.25);
        }
        for step in 1..16 {
            let t = knots[1] + step as f32 / 16.0 * (knots[2] - knots[1]);
            let part = |from: usize, to: usize| (t - knots[from]) / (knots[to] - knots[from]);
            let a = [0, 1, 2].map(|at| mix(near[at], near[at + 1], part(at, at + 1)));
            let b = [0, 1].map(|at| mix(a[at], a[at + 1], part(at, at + 2)));
            curve.push(mix(b[0], b[1], part(1, 2)));
        }
    }
    curve.push(last);
    curve
}

/// Points one pixel apart along a line, each with how much of a pixel it
/// stands for: 1 but for the last.
fn dots(line: &[[f32; 2]], work: &mut u64) -> io::Result<Vec<(f32, f32, f32)>> {
    let mut at = line[0];
    let mut dots = vec![(at[0], at[1], 1.0)];
    let mut next = 0;
    while next < line.len() {
        let mut from = at;
        let mut covered = 0.0;
        loop {
            let Some(&to) = line.get(next) else {
                dots.push((from[0], from[1], covered));
                break;
            };
            let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
            let distance = (dx * dx + dy * dy).sqrt();
            if covered + distance >= 1.0 {
                let part = (1.0 - covered) / distance;
                at = [from[0] + dx * part, from[1] + dy * part];
                dots.push((at[0], at[1], 1.0));
                break;
            }
            covered += distance;
            from = to;
            next += 1;
        }
        *work = work.checked_sub(64).ok_or_else(too_long)?;
    }
    Ok(dots)
}

fn cosines(values: &[f32; 32], t: f32) -> f32 {
    let step = std::f32::consts::PI / 32.0 * (t + 0.5);
    let waves = values.iter().enumerate().skip(1);
    waves.fold(values[0], |sum, (at, value)| {
        sum + std::f32::consts::SQRT_2 * value * (at as f32 * step).cos()
    })
}

/// The error function, to about 0.0007.
fn erf(x: f32) -> f32 {
    let size = x.abs();
    let sum = ((size * 0.077_739_44 + 0.000_205_26) * size + 0.232_120_22) * size + 0.277_820_8;
    let power = (sum * size + 1.0).powi(4);
    (1.0 - 1.0 / power).copysign(x)
}

/// How strong noise is, by brightness.
pub(super) type NoiseLevels = [f32; 8];

pub(super) fn read_noise(bits: &mut Bits<'_>) -> NoiseLevels {
    std::array::from_fn(|_| bits.bits(10) as f32 / 1024.0)
}

/// Adds noise to a frame in XYB. `seed`: how many frames were shown before,
/// and how many not shown since.
pub(super) fn add_noise(
    planes: &mut [Plane; 3],
    levels: &NoiseLevels,
    correlation: [f32; 2],
    seed: (u32, u32),
    group: usize,
) {
    let (width, height) = (planes[0].width, planes[0].height);
    let mut noise = [(); 3].map(|()| Plane::new(width, height));
    for top in (0..height).step_by(group) {
        for left in (0..width).step_by(group) {
            let mut random = Random::new(
                u64::from(seed.0) << 32 | u64::from(seed.1),
                (left as u64) << 32 | top as u64,
            );
            let columns = group.min(width - left);
            for plane in &mut noise {
                for y in top..(top + group).min(height) {
                    for part in plane.row_mut(y)[left..left + columns].chunks_mut(16) {
                        let values = random.next();
                        part.copy_from_slice(&values[..part.len()]);
                    }
                }
            }
        }
    }
    for plane in &mut noise {
        keep_fine(plane);
    }
    let strength = |light: f32| {
        let at = (light * 3.0).max(0.0);
        let below = (at as usize).min(7);
        let above = levels[(below + 1).min(7)];
        (above - levels[below]) * (at - below as f32) + levels[below]
    };
    let [red, green, shared] = &noise;
    let [x, y, b] = planes;
    let colors = x.data.iter_mut().zip(&mut y.data).zip(&mut b.data);
    let noise = red.data.iter().zip(&green.data).zip(&shared.data);
    for (((x, y), b), ((red, green), shared)) in colors.zip(noise) {
        let mixed = |own: f32| 0.22 * (own / 128.0 + shared * (127.0 / 128.0));
        let red = strength(*y + *x) * mixed(*red);
        let green = strength(*y - *x) * mixed(*green);
        *x += correlation[0] * (red + green) + red - green;
        *y += red + green;
        *b += correlation[1] * (red + green);
    }
}

/// Takes from each value the mean around it, times four.
fn keep_fine(plane: &mut Plane) {
    let width = plane.width;
    // Sums of five columns, for the rows two above to two below.
    let mut sums: [Vec<f32>; 5] = Default::default();
    let mut padded = Vec::new();
    let mut sum_row = |plane: &Plane, y: isize, out: &mut Vec<f32>| {
        plane.padded_row(mirror(y, plane.height) as isize, 2, &mut padded);
        out.clear();
        out.extend(padded.windows(5).map(|near| near.iter().sum::<f32>()));
    };
    let source = plane.clone();
    for (step, sums) in sums.iter_mut().enumerate().skip(1) {
        sum_row(&source, step as isize - 3, sums);
    }
    for y in 0..source.height {
        sums.rotate_left(1);
        let [a, b, c, d, e] = &mut sums;
        sum_row(&source, y as isize + 2, e);
        for x in 0..width {
            let sum = a[x] + b[x] + c[x] + d[x] + e[x];
            plane.data[y * width + x] = sum * 0.16 - source.data[y * width + x] * 4.0;
        }
    }
}

/// Eight xorshift128+ generators side by side.
struct Random {
    first: [u64; 8],
    second: [u64; 8],
}

impl Random {
    fn new(seed0: u64, seed1: u64) -> Self {
        // SplitMix64.
        let fill = |seed: u64| {
            let mut state = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            [(); 8].map(|()| {
                state = (state ^ (state >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                state = (state ^ (state >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                state ^= state >> 31;
                state
            })
        };
        Self {
            first: fill(seed0),
            second: fill(seed1),
        }
    }

    /// Sixteen numbers from 1 up to 2.
    fn next(&mut self) -> [f32; 16] {
        let mut out = [0.0; 16];
        let lanes = self.first.iter_mut().zip(&mut self.second);
        for (pair, (first, second)) in out.chunks_exact_mut(2).zip(lanes) {
            let value = first.wrapping_add(*second);
            let mut next = *first;
            *first = *second;
            next ^= next << 23;
            *second = next ^ *first ^ (next >> 18) ^ (*first >> 5);
            let float = |bits: u32| f32::from_bits(bits >> 9 | 0x3f80_0000);
            pair.copy_from_slice(&[float(value as u32), float((value >> 32) as u32)]);
        }
        out
    }
}
