//! Colours: from how they are stored to those of the picture's own colour
//! space, in which layers are mixed, and from there to sRGB.

use super::bits::Bits;
use super::invalid;
use std::io;

type Matrix = [[f32; 3]; 3];

/// How light becomes a stored value.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Transfer {
    Srgb,
    Linear,
    Bt709,
    /// The exponent that makes light of a value.
    Gamma(f32),
    /// Absolute brightness up to 10,000 cd/m² (SMPTE ST 2084).
    Pq,
    /// Hybrid log-gamma (BT.2100).
    Hlg,
}

/// The colours of the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ColorSpace {
    pub(super) grey: bool,
    transfer: Transfer,
    /// From its light to that of sRGB, unless they are the same.
    to_srgb: Option<Matrix>,
}

const D65: [f32; 2] = [0.3127, 0.329];
const SRGB_PRIMARIES: [[f32; 2]; 3] = [[0.64, 0.33], [0.3, 0.6], [0.15, 0.06]];

impl ColorSpace {
    pub(super) const SRGB: Self = Self {
        grey: false,
        transfer: Transfer::Srgb,
        to_srgb: None,
    };

    /// The space, and whether an ICC profile that follows says what it is.
    /// Profiles are taken to be sRGB, as in every other format.
    pub(super) fn read(bits: &mut Bits<'_>) -> io::Result<(Self, bool)> {
        if bits.bool() {
            return Ok((Self::SRGB, false));
        }
        let has_profile = bits.bool();
        let space = bits.enumeration();
        let mut color = Self {
            grey: space == 1,
            ..Self::SRGB
        };
        if space > 3 {
            return Err(invalid("a JPEG XL colour space is unknown"));
        }
        if has_profile {
            return Ok((color, true));
        }
        let xyb = space == 2;
        let point = |bits: &mut Bits<'_>| {
            [(); 2].map(|()| {
                let value = bits.u32([(0, 19), (524_288, 19), (1_048_576, 20), (2_097_152, 21)]);
                super::bits::signed(value) as f32 / 1e6
            })
        };
        let unknown = || invalid("a JPEG XL colour space is unknown");
        let mut white = D65;
        let mut primaries = SRGB_PRIMARIES;
        if !xyb {
            white = match bits.enumeration() {
                1 => D65,
                2 => point(bits),
                10 => [1.0 / 3.0; 2],
                11 => [0.314, 0.351],
                _ => return Err(unknown()),
            };
            if !color.grey {
                primaries = match bits.enumeration() {
                    1 => SRGB_PRIMARIES,
                    2 => [point(bits), point(bits), point(bits)],
                    9 => [[0.708, 0.292], [0.17, 0.797], [0.131, 0.046]],
                    11 => [[0.68, 0.32], [0.265, 0.69], [0.15, 0.06]],
                    _ => return Err(unknown()),
                };
            }
            color.transfer = if bits.bool() {
                let gamma = bits.bits(24);
                if gamma == 0 || gamma > 10_000_000 {
                    return Err(invalid("a JPEG XL gamma is wrong"));
                }
                Transfer::Gamma((1e7 / f64::from(gamma)) as f32)
            } else {
                match bits.enumeration() {
                    1 => Transfer::Bt709,
                    8 => Transfer::Linear,
                    2 | 13 => Transfer::Srgb,
                    16 => Transfer::Pq,
                    17 => Transfer::Gamma(2.6),
                    18 => Transfer::Hlg,
                    _ => return Err(unknown()),
                }
            };
        }
        // Which colours to give up where the screen cannot show them all.
        if bits.enumeration() > 3 {
            return Err(unknown());
        }
        if !color.grey && (white != D65 || primaries != SRGB_PRIMARIES) {
            let to_srgb = to_srgb(primaries, white);
            color.to_srgb = Some(to_srgb.ok_or_else(|| invalid("JPEG XL colours are wrong"))?);
        }
        Ok((color, false))
    }

    fn is_high_range(self) -> bool {
        matches!(self.transfer, Transfer::Pq | Transfer::Hlg)
    }

    /// Whether its values are those of sRGB.
    fn is_srgb(self) -> bool {
        self.transfer == Transfer::Srgb && self.to_srgb.is_none()
    }
}

fn multiply(a: &Matrix, b: &Matrix) -> Matrix {
    std::array::from_fn(|row| {
        std::array::from_fn(|column| (0..3).map(|at| a[row][at] * b[at][column]).sum())
    })
}

fn transform(m: &Matrix, v: [f32; 3]) -> [f32; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

fn inverse(m: &Matrix) -> Option<Matrix> {
    let m = m.map(|row| row.map(f64::from));
    let minor = |row: usize, column: usize| {
        let (r1, r2) = ((row + 1) % 3, (row + 2) % 3);
        let (c1, c2) = ((column + 1) % 3, (column + 2) % 3);
        m[r1][c1] * m[r2][c2] - m[r1][c2] * m[r2][c1]
    };
    let determinant: f64 = (0..3).map(|column| m[0][column] * minor(0, column)).sum();
    (determinant.abs() > 1e-9).then(|| {
        std::array::from_fn(|row| {
            std::array::from_fn(|column| (minor(column, row) / determinant) as f32)
        })
    })
}

fn xyz_of([x, y]: [f32; 2]) -> Option<[f32; 3]> {
    (y.abs() > 1e-6).then(|| [x / y, 1.0, (1.0 - x - y) / y])
}

/// The matrix from light in these primaries to CIE XYZ.
fn to_xyz(primaries: [[f32; 2]; 3], white: [f32; 2]) -> Option<Matrix> {
    let columns = primaries.map(|[x, y]| [x, y, 1.0 - x - y]);
    let base: Matrix = std::array::from_fn(|row| columns.map(|column| column[row]));
    let scale = transform(&inverse(&base)?, xyz_of(white)?);
    Some(base.map(|row| [row[0] * scale[0], row[1] * scale[1], row[2] * scale[2]]))
}

fn to_srgb(primaries: [[f32; 2]; 3], white: [f32; 2]) -> Option<Matrix> {
    // Bradford's: white must stay white.
    const EYES: Matrix = [
        [0.8951, 0.2664, -0.1614],
        [-0.7502, 1.7135, 0.0367],
        [0.0389, -0.0685, 1.0296],
    ];
    let from = transform(&EYES, xyz_of(white)?);
    let to = transform(&EYES, xyz_of(D65)?);
    let mut adapt = EYES;
    for (row, (from, to)) in adapt.iter_mut().zip(from.into_iter().zip(to)) {
        if from.abs() < 1e-6 {
            return None;
        }
        *row = row.map(|value| value * to / from);
    }
    let adapt = multiply(&inverse(&EYES)?, &adapt);
    let source = multiply(&adapt, &to_xyz(primaries, white)?);
    Some(multiply(&inverse(&to_xyz(SRGB_PRIMARIES, D65)?)?, &source))
}

/// How XYB becomes light.
#[derive(Clone, Copy, Debug)]
pub(super) struct Opsin {
    to_light: Matrix,
    bias: [f32; 3],
    /// What a coefficient of ±1 is taken for, and how others are drawn
    /// towards 0.
    pub(super) quant_bias: [f32; 3],
    pub(super) quant_bias_numerator: f32,
}

impl Default for Opsin {
    fn default() -> Self {
        Self {
            to_light: [
                [11.031_567, -9.866_944, -0.164_622_99],
                [-3.254_147_4, 4.418_770_3, -0.164_622_99],
                [-3.658_851_4, 2.712_923, 1.945_928_2],
            ],
            bias: [-0.003_793_073_3; 3],
            quant_bias: [1.0 - 0.054_650_073, 1.0 - 0.070_054_49, 1.0 - 0.049_935_103],
            quant_bias_numerator: 0.145,
        }
    }
}

impl Opsin {
    pub(super) fn read(bits: &mut Bits<'_>) -> io::Result<Self> {
        let mut opsin = Self::default();
        if bits.bool() {
            return Ok(opsin);
        }
        for value in opsin
            .to_light
            .iter_mut()
            .flatten()
            .chain(&mut opsin.bias)
            .chain(&mut opsin.quant_bias)
        {
            *value = bits.f16()?;
        }
        opsin.quant_bias_numerator = bits.f16()?;
        Ok(opsin)
    }
}

/// The sRGB curve as straight pieces, 64 for each doubling, which is far
/// faster than powers and good to 16 bits.
struct SrgbCurve {
    /// Values at the starts of pieces, and how much each rises.
    pieces: Vec<[f32; 2]>,
}

/// The least light with its own pieces; the curve is straight below it.
const CURVE_START: f32 = 1.0 / 512.0;
const PIECE_SHIFT: u32 = 23 - 6;

fn srgb_of(light: f32) -> f32 {
    if light <= 0.003_130_8 {
        light * 12.92
    } else {
        1.055 * light.powf(1.0 / 2.4) - 0.055
    }
}

impl SrgbCurve {
    fn new() -> Self {
        let first = CURVE_START.to_bits() >> PIECE_SHIFT;
        let last = 1f32.to_bits() >> PIECE_SHIFT;
        let value = |piece: u32| srgb_of(f32::from_bits(piece << PIECE_SHIFT));
        Self {
            pieces: (first..=last)
                .map(|piece| [value(piece), value(piece + 1) - value(piece)])
                .collect(),
        }
    }

    #[inline(always)]
    fn encode(&self, light: f32) -> f32 {
        let size = light.abs();
        // Light above 1 is kept, for layers that darken it.
        let value = if size < CURVE_START {
            size * 12.92
        } else if size < 1.0 {
            let bits = size.to_bits();
            let piece = (bits >> PIECE_SHIFT) - (CURVE_START.to_bits() >> PIECE_SHIFT);
            let [start, rise] = self.pieces[piece as usize];
            let part = (bits & ((1 << PIECE_SHIFT) - 1)) as f32 / (1 << PIECE_SHIFT) as f32;
            start + rise * part
        } else {
            srgb_of(size)
        };
        value.copysign(light)
    }
}

impl Transfer {
    /// The light of a stored value; for HLG, that of the scene.
    fn light(self, value: f32) -> f32 {
        let size = value.abs();
        let light = match self {
            Self::Srgb if size <= 0.040_45 => size / 12.92,
            Self::Srgb => ((size + 0.055) / 1.055).powf(2.4),
            Self::Linear => size,
            Self::Bt709 if size < 0.081 => size / 4.5,
            Self::Bt709 => ((size + 0.099) / 1.099).powf(1.0 / 0.45),
            Self::Gamma(exponent) => size.powf(exponent),
            Self::Pq => {
                let power = size.powf(1.0 / PQ_M2);
                ((power - PQ_C1).max(0.0) / (PQ_C2 - PQ_C3 * power)).powf(1.0 / PQ_M1)
            }
            Self::Hlg if size <= 0.5 => size * size / 3.0,
            Self::Hlg => (((size - 0.559_910_7) / 0.178_832_77).exp() + 0.284_668_92) / 12.0,
        };
        light.copysign(value)
    }

    fn value(self, light: f32, curve: &SrgbCurve) -> f32 {
        let size = light.abs();
        let value = match self {
            Self::Srgb | Self::Pq | Self::Hlg => return curve.encode(light),
            Self::Linear => size,
            Self::Bt709 if size < 0.018 => size * 4.5,
            Self::Bt709 => 1.099 * size.powf(0.45) - 0.099,
            Self::Gamma(exponent) => size.powf(1.0 / exponent),
        };
        value.copysign(light)
    }
}

const PQ_M1: f32 = 0.159_301_76;
const PQ_M2: f32 = 78.843_75;
const PQ_C1: f32 = 0.835_937_5;
const PQ_C2: f32 = 18.851_563;
const PQ_C3: f32 = 18.687_5;

/// 1.0 of light in cd/m², as XYB counts it. White on a usual screen.
const WHITE: f32 = 255.0;

/// Turns the colours of one picture.
pub(super) struct Colors {
    space: ColorSpace,
    opsin: Opsin,
    intensity: f32,
    /// Whether they were stored as XYB.
    xyb: bool,
    curve: SrgbCurve,
}

impl Colors {
    pub(super) fn new(space: ColorSpace, opsin: Opsin, intensity: f32, xyb: bool) -> Self {
        Self {
            space,
            opsin,
            intensity,
            xyb,
            curve: SrgbCurve::new(),
        }
    }

    /// Turns XYB into the picture's own colours. Those of high range stay
    /// light, for [`Self::finish`] to fit to the screen.
    pub(super) fn own_from_xyb(&self, x: &mut [f32], y: &mut [f32], b: &mut [f32]) {
        let bias = self.opsin.bias;
        let roots = bias.map(f32::cbrt);
        let high_range = self.space.is_high_range();
        let scale = if high_range {
            1.0
        } else {
            WHITE / self.intensity
        };
        let to_light = self
            .opsin
            .to_light
            .map(|row| row.map(|value| value * scale));
        let from_srgb = self.space.to_srgb.as_ref().and_then(inverse);
        let simple = self.space.is_srgb();
        for ((x, y), b) in x.iter_mut().zip(y).zip(b) {
            let cone = |value: f32, at: usize| {
                let root = value - roots[at];
                root * root * root + bias[at]
            };
            let cones = [cone(*y + *x, 0), cone(*y - *x, 1), cone(*b, 2)];
            let light = transform(&to_light, cones);
            [*x, *y, *b] = if simple {
                light.map(|light| self.curve.encode(light))
            } else if high_range {
                light
            } else {
                let light = from_srgb.map_or(light, |m| transform(&m, light));
                light.map(|light| self.space.transfer.value(light, &self.curve))
            };
        }
    }

    /// Whether [`Self::finish`] has anything to do.
    pub(super) fn needs_finish(&self) -> bool {
        !self.space.is_srgb()
    }

    /// One pixel of the picture's own colours in sRGB.
    pub(super) fn finish(&self, color: [f32; 3]) -> [f32; 3] {
        let transfer = self.space.transfer;
        let light = if !self.space.is_high_range() {
            let light = color.map(|value| transfer.light(value));
            self.space.to_srgb.map_or(light, |m| transform(&m, light))
        } else {
            let light = if self.xyb {
                color
            } else {
                let light = color.map(|value| transfer.light(value));
                let light = match transfer {
                    Transfer::Pq => light.map(|value| value * 10_000.0 / WHITE),
                    _ => self.shown_hlg(light),
                };
                self.space.to_srgb.map_or(light, |m| transform(&m, light))
            };
            self.fit_range(light)
        };
        light.map(|light| self.curve.encode(light))
    }

    /// HLG stores the light of the scene, which screens show with more
    /// contrast the brighter they are.
    fn shown_hlg(&self, scene: [f32; 3]) -> [f32; 3] {
        let gamma = 1.2 * 1.111f32.powf((self.intensity / 1000.0).log2());
        let brightness = 0.2627 * scene[0] + 0.678 * scene[1] + 0.0593 * scene[2];
        let scale = brightness.max(1e-6).powf(gamma - 1.0) * self.intensity / WHITE;
        scene.map(|value| value * scale)
    }

    /// Rolls off what is brighter than a usual screen, as BT.2390 does,
    /// keeping the hue.
    fn fit_range(&self, light: [f32; 3]) -> [f32; 3] {
        let pq = |light: f32| {
            let power = (light * WHITE / 10_000.0).max(0.0).powf(PQ_M1);
            ((PQ_C1 + PQ_C2 * power) / (1.0 + PQ_C3 * power)).powf(PQ_M2)
        };
        let brightest = light[0].max(light[1]).max(light[2]);
        let peak = self.intensity / WHITE;
        if peak <= 1.0 || brightest <= 0.0 {
            return light;
        }
        let top = pq(peak);
        let target = pq(1.0) / top;
        let knee = 1.5 * target - 0.5;
        let value = (pq(brightest) / top).min(1.0);
        if value <= knee {
            return light;
        }
        let t = (value - knee) / (1.0 - knee);
        let (t2, t3) = (t * t, t * t * t);
        let fitted = (2.0 * t3 - 3.0 * t2 + 1.0) * knee
            + (t3 - 2.0 * t2 + t) * (1.0 - knee)
            + (3.0 * t2 - 2.0 * t3) * target;
        let scale = Transfer::Pq.light(fitted * top) * 10_000.0 / WHITE / brightest;
        light.map(|value| value * scale)
    }
}

/// Turns the colours of a JPEG (Cb, Y, Cr) into red, green, and blue.
pub(super) fn from_ycbcr(cb: &mut [f32], y: &mut [f32], cr: &mut [f32]) {
    for ((cb, y), cr) in cb.iter_mut().zip(y).zip(cr) {
        let base = *y + 128.0 / 255.0;
        let red = base + 1.402 * *cr;
        let green = base - 0.344_136 * *cb - 0.714_136 * *cr;
        let blue = base + 1.772 * *cb;
        (*cb, *y, *cr) = (red, green, blue);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_curve_is_close_to_powers() {
        let curve = SrgbCurve::new();
        for at in 0..=100_000 {
            let light = at as f32 / 90_000.0;
            assert!(
                (curve.encode(light) - srgb_of(light)).abs() < 1e-5,
                "{light}"
            );
        }
    }

    #[test]
    fn white_stays_white() {
        let p3 = [[0.68, 0.32], [0.265, 0.69], [0.15, 0.06]];
        for white in [D65, [0.314, 0.351], [1.0 / 3.0; 2]] {
            let light = transform(&to_srgb(p3, white).unwrap(), [1.0; 3]);
            assert!(
                light.iter().all(|value| (value - 1.0).abs() < 1e-3),
                "{light:?}"
            );
        }
    }
}
