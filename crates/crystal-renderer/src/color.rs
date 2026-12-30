//! Colour science for the display pipeline: Night Light white points,
//! transfer functions (sRGB, PQ), CRTC gamma ramps, and the two display
//! descriptions Crystal reads, ICC profiles and EDID.
//!
//! Everything here is pure arithmetic over bytes the caller supplies: the
//! compositor loads the files and programs the hardware.

/// A CIE 1931 xy chromaticity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chromaticity {
    pub x: f64,
    pub y: f64,
}

impl Chromaticity {
    pub const D50: Self = Self {
        x: 0.3457,
        y: 0.3585,
    };
    pub const D65: Self = Self {
        x: 0.3127,
        y: 0.3290,
    };

    fn from_xyz([x, y, z]: [f64; 3]) -> Option<Self> {
        let sum = x + y + z;
        (sum > 1e-9 && sum.is_finite()).then(|| Self {
            x: x / sum,
            y: y / sum,
        })
    }

    fn to_xyz(self) -> [f64; 3] {
        let y = self.y.max(1e-9);
        [self.x / y, 1.0, (1.0 - self.x - self.y) / y]
    }
}

/// Red, green, and blue primaries with the white they mix to.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Primaries {
    pub red: Chromaticity,
    pub green: Chromaticity,
    pub blue: Chromaticity,
    pub white: Chromaticity,
}

const fn xy(x: f64, y: f64) -> Chromaticity {
    Chromaticity { x, y }
}

impl Primaries {
    /// sRGB and BT.709.
    pub const SRGB: Self = Self {
        red: xy(0.64, 0.33),
        green: xy(0.30, 0.60),
        blue: xy(0.15, 0.06),
        white: Chromaticity::D65,
    };
    /// BT.2020 and BT.2100, the HDR signalling gamut.
    pub const BT2020: Self = Self {
        red: xy(0.708, 0.292),
        green: xy(0.170, 0.797),
        blue: xy(0.131, 0.046),
        white: Chromaticity::D65,
    };
    /// Display P3 (SMPTE EG 432-1, D65 white).
    pub const DISPLAY_P3: Self = Self {
        red: xy(0.680, 0.320),
        green: xy(0.265, 0.690),
        blue: xy(0.150, 0.060),
        white: Chromaticity::D65,
    };
    /// DCI-P3 (SMPTE RP 431-2, DCI theatrical white).
    pub const DCI_P3: Self = Self {
        red: xy(0.680, 0.320),
        green: xy(0.265, 0.690),
        blue: xy(0.150, 0.060),
        white: xy(0.314, 0.351),
    };
    /// Adobe RGB (ISO 12640-4, D65 white).
    pub const ADOBE_RGB: Self = Self {
        red: xy(0.640, 0.330),
        green: xy(0.210, 0.710),
        blue: xy(0.150, 0.060),
        white: Chromaticity::D65,
    };

    /// The matrix from linear RGB in these primaries to CIE XYZ.
    pub fn to_xyz(&self) -> [[f64; 3]; 3] {
        let [r, g, b] = [self.red, self.green, self.blue].map(Chromaticity::to_xyz);
        let columns = [[r[0], g[0], b[0]], [r[1], g[1], b[1]], [r[2], g[2], b[2]]];
        let scale = mul_vec(invert(columns), self.white.to_xyz());
        let mut matrix = columns;
        for row in &mut matrix {
            for (value, s) in row.iter_mut().zip(scale) {
                *value *= s;
            }
        }
        matrix
    }

    /// The matrix converting linear RGB in `self` to linear RGB in `to`
    /// (no white adaptation: Crystal's gamuts share D65).
    pub fn conversion_to(&self, to: &Self) -> [[f64; 3]; 3] {
        mul(invert(to.to_xyz()), self.to_xyz())
    }
}

fn mul(a: [[f64; 3]; 3], b: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let mut out = [[0.0; 3]; 3];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, value) in row.iter_mut().enumerate() {
            *value = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn mul_vec(m: [[f64; 3]; 3], v: [f64; 3]) -> [f64; 3] {
    m.map(|row| row[0] * v[0] + row[1] * v[1] + row[2] * v[2])
}

fn invert(m: [[f64; 3]; 3]) -> [[f64; 3]; 3] {
    let [[a, b, c], [d, e, f], [g, h, i]] = m;
    let det = a * (e * i - f * h) - b * (d * i - f * g) + c * (d * h - e * g);
    if det.abs() < 1e-12 {
        return [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    }
    let inv = 1.0 / det;
    [
        [
            (e * i - f * h) * inv,
            (c * h - b * i) * inv,
            (b * f - c * e) * inv,
        ],
        [
            (f * g - d * i) * inv,
            (a * i - c * g) * inv,
            (c * d - a * f) * inv,
        ],
        [
            (d * h - e * g) * inv,
            (b * g - a * h) * inv,
            (a * e - b * d) * inv,
        ],
    ]
}

/// Luminance of SDR white inside an HDR signal when the user picked none
/// (ITU-R BT.2408 reference white).
pub const DEFAULT_SDR_WHITE_NITS: u32 = 203;
/// The brightest level a PQ signal encodes.
pub const PQ_MAX_NITS: f64 = 10_000.0;

/// sRGB-encoded value to linear light (both 0–1).
#[cfg(test)]
pub fn srgb_to_linear(value: f64) -> f64 {
    if value <= 0.040_45 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// Linear light to an sRGB-encoded value (both 0–1).
pub fn linear_to_srgb(value: f64) -> f64 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

const PQ_M1: f64 = 2610.0 / 16384.0;
const PQ_M2: f64 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f64 = 3424.0 / 4096.0;
const PQ_C2: f64 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f64 = 2392.0 / 4096.0 * 32.0;

/// A PQ (SMPTE ST 2084) signal value (0–1) to luminance in cd/m².
pub fn pq_to_nits(signal: f64) -> f64 {
    let p = signal.clamp(0.0, 1.0).powf(1.0 / PQ_M2);
    let value = ((p - PQ_C1).max(0.0) / (PQ_C2 - PQ_C3 * p)).powf(1.0 / PQ_M1);
    value * PQ_MAX_NITS
}

/// Night Light's coolest setting: the display's own white.
pub const NEUTRAL_KELVIN: u32 = 6500;
/// The warmest white Crystal produces.
pub const WARMEST_KELVIN: u32 = 1900;

/// The chromaticity of a black body at `kelvin` (Kim et al. cubic spline,
/// valid from 1667 K to 25000 K).
pub fn planckian(kelvin: u32) -> Chromaticity {
    let t = f64::from(kelvin.clamp(1667, 25_000));
    let (t2, t3) = (t * t, t * t * t);
    let x = if t <= 4000.0 {
        -0.266_123_9e9 / t3 - 0.234_358_9e6 / t2 + 0.877_695_6e3 / t + 0.179_910
    } else {
        -3.025_846_9e9 / t3 + 2.107_037_9e6 / t2 + 0.222_634_7e3 / t + 0.240_390
    };
    let (x2, x3) = (x * x, x * x * x);
    let y = if t <= 2222.0 {
        -1.106_381_4 * x3 - 1.348_110_20 * x2 + 2.185_558_32 * x - 0.202_196_83
    } else if t <= 4000.0 {
        -0.954_947_6 * x3 - 1.374_185_93 * x2 + 2.091_370_15 * x - 0.167_488_67
    } else {
        3.081_758_0 * x3 - 5.873_386_70 * x2 + 3.751_129_97 * x - 0.370_014_83
    };
    Chromaticity { x, y }
}

fn planckian_rgb(kelvin: u32) -> [f64; 3] {
    let to_rgb = invert(Primaries::SRGB.to_xyz());
    mul_vec(to_rgb, planckian(kelvin).to_xyz())
}

/// XYZ to Bradford cone-response (LMS) space, for chromatic adaptation.
const XYZ_TO_BRADFORD_LMS: [[f64; 3]; 3] = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

/// Linear-light channel gains that turn an sRGB display's white into a black
/// body at `kelvin`: `[1, 1, 1]` at [`NEUTRAL_KELVIN`] and above, warmer
/// (less blue, then less green) below it. The brightest channel stays 1.
pub fn white_balance(kelvin: u32) -> [f64; 3] {
    if kelvin >= NEUTRAL_KELVIN {
        return [1.0; 3];
    }
    let neutral = planckian_rgb(NEUTRAL_KELVIN);
    let warm = planckian_rgb(kelvin.max(WARMEST_KELVIN));
    let gains = [0, 1, 2].map(|c| (warm[c] / neutral[c]).max(0.0));
    let peak = gains.iter().copied().fold(f64::MIN, f64::max).max(1e-9);
    gains.map(|gain| (gain / peak).clamp(0.0, 1.0))
}

/// Bradford cone-response (LMS) gains for HDR-aware Night Light in BT.2020
/// linear light: `[1, 1, 1]` at [`NEUTRAL_KELVIN`] and above, warmer below it.
///
/// Applying sRGB `white_balance` gains directly to BT.2020 channels shifts
/// white far too red because BT.2020's primaries are much wider than sRGB.
/// Scaling in Bradford LMS space instead performs perceptual chromatic
/// adaptation to `planckian(kelvin)` while preserving hue relationships across
/// sRGB, Display P3, and BT.2020 content; normalized so BT.2020 white's
/// brightest channel stays at `1.0` without clipping HDR highlights.
pub fn white_balance_lms(kelvin: u32) -> [f64; 3] {
    if kelvin >= NEUTRAL_KELVIN {
        return [1.0; 3];
    }
    let neutral = mul_vec(XYZ_TO_BRADFORD_LMS, planckian(NEUTRAL_KELVIN).to_xyz());
    let warm = mul_vec(
        XYZ_TO_BRADFORD_LMS,
        planckian(kelvin.max(WARMEST_KELVIN)).to_xyz(),
    );
    let ratio = [0, 1, 2].map(|c| (warm[c] / neutral[c]).max(0.0));
    let bt2020_to_xyz = Primaries::BT2020.to_xyz();
    let bt2020_to_lms = mul(XYZ_TO_BRADFORD_LMS, bt2020_to_xyz);
    let lms_to_bt2020 = invert(bt2020_to_lms);
    let white_lms = mul_vec(bt2020_to_lms, [1.0, 1.0, 1.0]);
    let adapted_white = mul_vec(lms_to_bt2020, [0, 1, 2].map(|c| white_lms[c] * ratio[c]));
    let peak = adapted_white
        .iter()
        .copied()
        .fold(f64::MIN, f64::max)
        .max(1e-9);
    ratio.map(|gain| (gain / peak).max(0.0))
}

/// A CRTC gamma lookup table, one 16-bit curve per channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GammaRamp {
    pub red: Vec<u16>,
    pub green: Vec<u16>,
    pub blue: Vec<u16>,
}

impl GammaRamp {
    /// The `size`-entry ramp that applies `calibration` (an ICC profile's
    /// video card gamma table) and then the linear-light `gains` (Night
    /// Light). The ramp acts on encoded values, so the gains are taken to
    /// the display's 2.2 encoding power.
    pub fn new(size: usize, calibration: Option<&Vcgt>, gains: [f64; 3]) -> Self {
        Self::with_inversion(size, calibration, gains, false)
    }

    /// [`Self::new`], with the picture inverted first (see
    /// [`ColorFilter::inverts`]).
    pub fn with_inversion(
        size: usize,
        calibration: Option<&Vcgt>,
        gains: [f64; 3],
        invert: bool,
    ) -> Self {
        let encoded = gains.map(|gain| gain.clamp(0.0, 1.0).powf(1.0 / 2.2));
        let curve = |channel: usize| -> Vec<u16> {
            (0..size)
                .map(|index| {
                    let x = if size > 1 {
                        index as f64 / (size - 1) as f64
                    } else {
                        0.0
                    };
                    let x = if invert { 1.0 - x } else { x };
                    let calibrated = calibration.map_or(x, |vcgt| vcgt.eval(channel, x));
                    (calibrated.clamp(0.0, 1.0) * encoded[channel] * 65535.0).round() as u16
                })
                .collect()
        };
        Self {
            red: curve(0),
            green: curve(1),
            blue: curve(2),
        }
    }

    /// Passes every value through unchanged.
    pub fn is_identity(&self) -> bool {
        *self == Self::new(self.red.len(), None, [1.0; 3])
    }
}

/// A screen-wide colour filter (Refract › Accessibility). It acts on
/// encoded sRGB values: [`Self::matrix`], then inversion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColorFilter {
    #[default]
    Off,
    Greyscale,
    Inverted,
    InvertedGreyscale,
    /// Correction for red-weak sight.
    Protanopia,
    /// Correction for green-weak sight.
    Deuteranopia,
    /// Correction for blue-weak sight.
    Tritanopia,
}

impl ColorFilter {
    /// Rows give red, green, and blue out of red, green, and blue in.
    ///
    /// The corrections shift what the eye misses (the difference from the
    /// simulated view of Machado et al. 2009) into channels it can see.
    /// Greys are kept.
    pub fn matrix(self) -> [[f64; 3]; 3] {
        const IDENTITY: [[f64; 3]; 3] = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        const LUMA: [f64; 3] = [0.2126, 0.7152, 0.0722];
        const TO_GREEN_BLUE: [[f64; 3]; 3] = [[0.0, 0.0, 0.0], [0.7, 1.0, 0.0], [0.7, 0.0, 1.0]];
        const TO_RED_GREEN: [[f64; 3]; 3] = [[1.0, 0.0, 0.7], [0.0, 1.0, 0.7], [0.0, 0.0, 0.0]];
        let correct = |seen: [[f64; 3]; 3], shift: [[f64; 3]; 3]| {
            let missed: [[f64; 3]; 3] = std::array::from_fn(|row| {
                std::array::from_fn(|column| IDENTITY[row][column] - seen[row][column])
            });
            let shifted = mul(shift, missed);
            std::array::from_fn(|row| {
                std::array::from_fn(|column| IDENTITY[row][column] + shifted[row][column])
            })
        };
        match self {
            Self::Off | Self::Inverted => IDENTITY,
            Self::Greyscale | Self::InvertedGreyscale => [LUMA; 3],
            Self::Protanopia => correct(
                [
                    [0.152286, 1.052583, -0.204868],
                    [0.114503, 0.786281, 0.099216],
                    [-0.003882, -0.048116, 1.051998],
                ],
                TO_GREEN_BLUE,
            ),
            Self::Deuteranopia => correct(
                [
                    [0.367322, 0.860646, -0.227968],
                    [0.280085, 0.672501, 0.047413],
                    [-0.011820, 0.042940, 0.968881],
                ],
                TO_GREEN_BLUE,
            ),
            Self::Tritanopia => correct(
                [
                    [1.255528, -0.076749, -0.178779],
                    [-0.078411, 0.930809, 0.147602],
                    [0.004733, 0.691367, 0.303900],
                ],
                TO_RED_GREEN,
            ),
        }
    }

    /// Whether the result of [`Self::matrix`] is inverted.
    pub fn inverts(self) -> bool {
        matches!(self, Self::Inverted | Self::InvertedGreyscale)
    }

    /// Filters `pixels` (premultiplied ARGB) in place.
    pub fn apply(self, pixels: &mut [u32]) {
        if self == Self::Off {
            return;
        }
        // 12-bit fixed point; the rows sum to one, so no overflow.
        let matrix = self
            .matrix()
            .map(|row| row.map(|value| (value * 4096.0).round() as i32));
        let invert = self.inverts();
        for pixel in pixels {
            let alpha = (*pixel >> 24) as i32;
            let channels = [16, 8, 0].map(|shift| ((*pixel >> shift) & 255) as i32);
            let [r, g, b] = matrix.map(|row| {
                let sum = row[0] * channels[0] + row[1] * channels[1] + row[2] * channels[2];
                let value = ((sum + 2048) >> 12).clamp(0, alpha);
                (if invert { alpha - value } else { value }) as u32
            });
            *pixel = (*pixel & 0xff00_0000) | (r << 16) | (g << 8) | b;
        }
    }
}

/// An ICC profile's `vcgt` tag: the curves a calibration tool measured
/// for the graphics card's gamma table.
#[derive(Clone, Debug, PartialEq)]
pub enum Vcgt {
    /// Sampled curves, one per channel, 0–65535.
    Table([Vec<u16>; 3]),
    /// `min + (max - min) * x^gamma` per channel.
    Formula {
        gamma: [f64; 3],
        min: [f64; 3],
        max: [f64; 3],
    },
}

impl Vcgt {
    /// The calibrated value of `x` (0–1) on `channel` (0 red, 1 green, 2 blue).
    pub fn eval(&self, channel: usize, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Self::Table(curves) => {
                let curve = &curves[channel.min(2)];
                match curve.len() {
                    0 => x,
                    1 => f64::from(curve[0]) / 65535.0,
                    len => {
                        let position = x * (len - 1) as f64;
                        let low = position.floor() as usize;
                        let high = (low + 1).min(len - 1);
                        let t = position - low as f64;
                        let value = f64::from(curve[low]) * (1.0 - t) + f64::from(curve[high]) * t;
                        value / 65535.0
                    }
                }
            }
            Self::Formula { gamma, min, max } => {
                let c = channel.min(2);
                min[c] + (max[c] - min[c]) * x.powf(gamma[c])
            }
        }
    }
}

/// What Crystal uses from a display's ICC profile.
#[derive(Clone, Debug, PartialEq)]
pub struct IccProfile {
    /// The profile's description (`desc`), for Settings.
    pub description: String,
    /// The display's primaries, from the colorant tags.
    pub primaries: Option<Primaries>,
    /// The power that best fits the tone curves at mid-grey.
    pub gamma: Option<f64>,
    /// Calibration curves for the CRTC gamma table.
    pub vcgt: Option<Vcgt>,
}

/// Largest ICC profile Crystal reads (display profiles are a few KiB;
/// big LUT-based ones stay well under this).
pub const MAX_ICC_BYTES: usize = 4 << 20;

fn be_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

fn s15f16(bytes: &[u8], at: usize) -> Option<f64> {
    Some(f64::from(be_u32(bytes, at)? as i32) / 65536.0)
}

/// Failure while parsing an ICC display profile with [`parse_icc`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ParseIccError {
    /// Input is smaller than an ICC header or larger than [`MAX_ICC_BYTES`].
    BadSize,
    /// Input lacks the `acsp` signature at byte offset 36.
    MissingSignature,
    /// Input ended before the profile header completed.
    TruncatedHeader,
    /// Input is shorter than the profile's declared size.
    TruncatedProfile,
    /// Profile color space is not `RGB `.
    NotRgbDisplay,
    /// Tag table is shorter than its declared entry count.
    TruncatedTagTable,
    /// Profile declares more than the supported tag limit.
    TooManyTags,
    /// A tag's offset or length falls outside the profile.
    TagOutOfRange,
    /// The `vcgt` calibration tag is malformed.
    MalformedVcgt,
}

impl std::fmt::Display for ParseIccError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::BadSize => "not an ICC profile (bad size)",
            Self::MissingSignature => "not an ICC profile (no acsp signature)",
            Self::TruncatedHeader => "truncated header",
            Self::TruncatedProfile => "ICC profile is truncated",
            Self::NotRgbDisplay => "ICC profile is not for an RGB display",
            Self::TruncatedTagTable => "truncated tag table",
            Self::TooManyTags => "ICC profile has too many tags",
            Self::TagOutOfRange => "tag out of range",
            Self::MalformedVcgt => "malformed vcgt tag",
        })
    }
}

impl std::error::Error for ParseIccError {}

/// Parses the parts of an ICC v2 or v4 display profile Crystal uses.
///
/// # Errors
///
/// Returns [`ParseIccError`] if `bytes` is not a well-formed RGB display
/// profile within [`MAX_ICC_BYTES`].
pub fn parse_icc(bytes: &[u8]) -> Result<IccProfile, ParseIccError> {
    if bytes.len() < 132 || bytes.len() > MAX_ICC_BYTES {
        return Err(ParseIccError::BadSize);
    }
    if bytes.get(36..40) != Some(b"acsp") {
        return Err(ParseIccError::MissingSignature);
    }
    let declared = be_u32(bytes, 0).ok_or(ParseIccError::TruncatedHeader)? as usize;
    if declared > bytes.len() || declared < 132 {
        return Err(ParseIccError::TruncatedProfile);
    }
    if bytes.get(16..20) != Some(b"RGB ") {
        return Err(ParseIccError::NotRgbDisplay);
    }
    let bytes = &bytes[..declared];
    let count = be_u32(bytes, 128).ok_or(ParseIccError::TruncatedTagTable)? as usize;
    if count > 1024 {
        return Err(ParseIccError::TooManyTags);
    }
    let mut tags = Vec::with_capacity(count);
    for index in 0..count {
        let at = 132 + index * 12;
        let signature: [u8; 4] = bytes
            .get(at..at + 4)
            .ok_or(ParseIccError::TruncatedTagTable)?
            .try_into()
            .map_err(|_| ParseIccError::TruncatedTagTable)?;
        let offset = be_u32(bytes, at + 4).ok_or(ParseIccError::TruncatedTagTable)? as usize;
        let size = be_u32(bytes, at + 8).ok_or(ParseIccError::TruncatedTagTable)? as usize;
        let end = offset
            .checked_add(size)
            .ok_or(ParseIccError::TagOutOfRange)?;
        if size < 8 || end > bytes.len() {
            return Err(ParseIccError::TagOutOfRange);
        }
        tags.push((signature, &bytes[offset..end]));
    }
    let tag = |signature: &[u8; 4]| {
        tags.iter()
            .find(|(sig, _)| sig == signature)
            .map(|(_, data)| *data)
    };
    let description = tag(b"desc").and_then(parse_text).unwrap_or_default();
    let xyz = |signature| tag(signature).and_then(parse_xyz);
    let chad = tag(b"chad").and_then(parse_matrix);
    let primaries = match (xyz(b"rXYZ"), xyz(b"gXYZ"), xyz(b"bXYZ")) {
        (Some(r), Some(g), Some(b)) => {
            // Colorants are adapted to the D50 connection space; undo the
            // profile's adaptation (or assume Bradford to D65).
            let undo = chad.map_or_else(|| invert(BRADFORD_D65_TO_D50), invert);
            let [r, g, b] = [r, g, b].map(|value| mul_vec(undo, value));
            let white = [0, 1, 2].map(|c| r[c] + g[c] + b[c]);
            match (
                Chromaticity::from_xyz(r),
                Chromaticity::from_xyz(g),
                Chromaticity::from_xyz(b),
                Chromaticity::from_xyz(white),
            ) {
                (Some(red), Some(green), Some(blue), Some(white)) => Some(Primaries {
                    red,
                    green,
                    blue,
                    white,
                }),
                _ => None,
            }
        }
        _ => None,
    };
    let gamma = [b"rTRC", b"gTRC", b"bTRC"]
        .into_iter()
        .filter_map(|signature| tag(signature).and_then(parse_gamma))
        .reduce(|a, b| (a + b) / 2.0)
        .or_else(|| tag(b"kTRC").and_then(parse_gamma));
    let vcgt = tag(b"vcgt").map(parse_vcgt).transpose()?;
    Ok(IccProfile {
        description,
        primaries,
        gamma,
        vcgt,
    })
}

/// Bradford chromatic adaptation from D65 to D50 (the ICC connection space).
const BRADFORD_D65_TO_D50: [[f64; 3]; 3] = [
    [1.047_811_2, 0.022_886_6, -0.050_127],
    [0.029_542_4, 0.990_484_5, -0.017_049],
    [-0.009_234_5, 0.015_043_6, 0.752_131_6],
];

fn parse_text(data: &[u8]) -> Option<String> {
    let text = match data.get(0..4)? {
        b"desc" => {
            let length = be_u32(data, 8)? as usize;
            let ascii = data.get(12..12 + length.min(data.len().saturating_sub(12)))?;
            String::from_utf8_lossy(ascii)
                .trim_end_matches('\0')
                .to_owned()
        }
        b"mluc" => {
            let records = be_u32(data, 8)? as usize;
            let record_size = be_u32(data, 12)? as usize;
            if records == 0 || record_size < 12 {
                return None;
            }
            // The first record, preferring English when there is one.
            let pick = (0..records.min(64))
                .find(|index| {
                    data.get(16 + index * record_size..18 + index * record_size) == Some(b"en")
                })
                .unwrap_or(0);
            let at = 16 + pick * record_size;
            let length = be_u32(data, at + 4)? as usize;
            let offset = be_u32(data, at + 8)? as usize;
            let units = data
                .get(offset..offset.checked_add(length)?)?
                .chunks_exact(2)
                .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                .collect::<Vec<_>>();
            String::from_utf16_lossy(&units)
                .trim_end_matches('\0')
                .to_owned()
        }
        _ => return None,
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.chars().take(128).collect())
}

fn parse_xyz(data: &[u8]) -> Option<[f64; 3]> {
    (data.get(0..4)? == b"XYZ ").then_some(())?;
    Some([s15f16(data, 8)?, s15f16(data, 12)?, s15f16(data, 16)?])
}

fn parse_matrix(data: &[u8]) -> Option<[[f64; 3]; 3]> {
    (data.get(0..4)? == b"sf32").then_some(())?;
    let value = |index: usize| s15f16(data, 8 + index * 4);
    Some([
        [value(0)?, value(1)?, value(2)?],
        [value(3)?, value(4)?, value(5)?],
        [value(6)?, value(7)?, value(8)?],
    ])
}

/// The power law that matches a tone curve at mid-grey.
fn parse_gamma(data: &[u8]) -> Option<f64> {
    let at_half = match data.get(0..4)? {
        b"curv" => {
            let count = be_u32(data, 8)? as usize;
            match count {
                0 => return Some(1.0),
                1 => {
                    return Some(f64::from(be_u16(data, 12)?) / 256.0)
                        .filter(|gamma| (0.3..=5.0).contains(gamma));
                }
                _ => {
                    let mid = (count - 1) / 2;
                    let value = f64::from(be_u16(data, 12 + mid * 2)?) / 65535.0;
                    let x = mid as f64 / (count - 1) as f64;
                    return (value > 0.0 && value < 1.0 && x > 0.0)
                        .then(|| value.ln() / x.ln())
                        .filter(|gamma| (0.3..=5.0).contains(gamma));
                }
            }
        }
        b"para" => {
            let kind = be_u16(data, 8)?;
            let g = s15f16(data, 12)?;
            if kind == 0 {
                return Some(g).filter(|gamma| (0.3..=5.0).contains(gamma));
            }
            // Parametric types 1–4: evaluate at 0.5 (ignoring the linear toe).
            let a = s15f16(data, 16)?;
            let b = s15f16(data, 20)?;
            (a * 0.5 + b).max(0.0).powf(g)
        }
        _ => return None,
    };
    (at_half > 0.0 && at_half < 1.0)
        .then(|| at_half.ln() / 0.5f64.ln())
        .filter(|gamma| (0.3..=5.0).contains(gamma))
}

fn parse_vcgt(data: &[u8]) -> Result<Vcgt, ParseIccError> {
    const BAD: ParseIccError = ParseIccError::MalformedVcgt;
    if data.get(0..4) != Some(b"vcgt") {
        return Err(BAD);
    }
    match be_u32(data, 8).ok_or(BAD)? {
        0 => {
            let channels = be_u16(data, 12).ok_or(BAD)? as usize;
            let entries = be_u16(data, 14).ok_or(BAD)? as usize;
            let size = be_u16(data, 16).ok_or(BAD)? as usize;
            if !(channels == 1 || channels == 3) || !(size == 1 || size == 2) || entries > 65536 {
                return Err(BAD);
            }
            let read = |channel: usize| -> Result<Vec<u16>, ParseIccError> {
                (0..entries)
                    .map(|index| {
                        let at = 18 + (channel * entries + index) * size;
                        if size == 1 {
                            data.get(at).map(|&value| u16::from(value) * 257)
                        } else {
                            be_u16(data, at)
                        }
                        .ok_or(BAD)
                    })
                    .collect()
            };
            let red = read(0)?;
            let (green, blue) = if channels == 3 {
                (read(1)?, read(2)?)
            } else {
                (red.clone(), red.clone())
            };
            Ok(Vcgt::Table([red, green, blue]))
        }
        1 => {
            let value = |index: usize| s15f16(data, 12 + index * 4).ok_or(BAD);
            Ok(Vcgt::Formula {
                gamma: [value(0)?, value(3)?, value(6)?],
                min: [value(1)?, value(4)?, value(7)?],
                max: [value(2)?, value(5)?, value(8)?],
            })
        }
        _ => Err(BAD),
    }
}

/// HDR support a display declares in its EDID (CTA-861 HDR static
/// metadata data block).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HdrCapabilities {
    /// Accepts SMPTE ST 2084 (PQ) signals.
    pub pq: bool,
    /// Accepts hybrid log-gamma signals.
    pub hlg: bool,
    /// Desired content maximum luminance, cd/m².
    pub max_nits: Option<f64>,
    /// Desired content maximum frame-average luminance, cd/m².
    pub max_frame_average_nits: Option<f64>,
    /// Desired content minimum luminance, cd/m².
    pub min_nits: Option<f64>,
}

/// What Crystal reads from a display's EDID.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EdidInfo {
    /// The monitor name descriptor.
    pub name: Option<String>,
    /// The panel's native primaries.
    pub primaries: Option<Primaries>,
    /// The CTA colorimetry block lists BT.2020 RGB.
    pub bt2020: bool,
    pub hdr: Option<HdrCapabilities>,
}

impl EdidInfo {
    /// The display accepts the HDR signal Crystal sends (BT.2020 PQ).
    pub fn supports_pq(&self) -> bool {
        self.hdr.is_some_and(|hdr| hdr.pq)
    }
}

/// Parses an EDID base block and its CTA-861 extensions.
pub fn parse_edid(bytes: &[u8]) -> Option<EdidInfo> {
    const HEADER: [u8; 8] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];
    if bytes.len() < 128 || bytes[..8] != HEADER {
        return None;
    }
    let mut info = EdidInfo::default();
    let coordinate =
        |high: u8, low: u8| f64::from((u16::from(high) << 2) | u16::from(low & 3)) / 1024.0;
    let (lo1, lo2) = (bytes[25], bytes[26]);
    let primaries = Primaries {
        red: xy(
            coordinate(bytes[27], lo1 >> 6),
            coordinate(bytes[28], lo1 >> 4),
        ),
        green: xy(coordinate(bytes[29], lo1 >> 2), coordinate(bytes[30], lo1)),
        blue: xy(
            coordinate(bytes[31], lo2 >> 6),
            coordinate(bytes[32], lo2 >> 4),
        ),
        white: xy(coordinate(bytes[33], lo2 >> 2), coordinate(bytes[34], lo2)),
    };
    let valid = [
        primaries.red,
        primaries.green,
        primaries.blue,
        primaries.white,
    ]
    .iter()
    .all(|c| c.x > 0.0 && c.y > 0.0 && c.x + c.y <= 1.0);
    info.primaries = valid.then_some(primaries);
    for descriptor in bytes[54..126].chunks_exact(18) {
        if descriptor[..3] == [0, 0, 0] && descriptor[3] == 0xfc {
            let name = descriptor[5..18]
                .iter()
                .take_while(|&&byte| byte != b'\n' && byte != 0)
                .map(|&byte| {
                    if byte.is_ascii_graphic() || byte == b' ' {
                        byte as char
                    } else {
                        '?'
                    }
                })
                .collect::<String>();
            let name = name.trim();
            if !name.is_empty() {
                info.name = Some(name.to_owned());
            }
        }
    }
    let extensions = usize::from(bytes[126]);
    for block in bytes[128..].chunks_exact(128).take(extensions) {
        if block[0] != 0x02 {
            continue;
        }
        let end = usize::from(block[2]).clamp(4, 127);
        let mut at = 4;
        while at < end {
            let header = block[at];
            let length = usize::from(header & 31);
            let data = &block[(at + 1).min(end)..(at + 1 + length).min(end)];
            at += 1 + length;
            if header >> 5 != 7 || data.is_empty() {
                continue;
            }
            match data[0] {
                // Colorimetry data block: bit 7 is BT.2020 RGB.
                5 if data.len() >= 2 => info.bt2020 = data[1] & 0x80 != 0,
                // HDR static metadata data block.
                6 if data.len() >= 3 => {
                    let luminance = |code: u8| 50.0 * 2f64.powf(f64::from(code) / 32.0);
                    let max_nits = data
                        .get(3)
                        .filter(|&&code| code != 0)
                        .map(|&code| luminance(code));
                    let max_frame_average_nits = data
                        .get(4)
                        .filter(|&&code| code != 0)
                        .map(|&code| luminance(code));
                    let min_nits = match (max_nits, data.get(5)) {
                        (Some(max), Some(&code)) => {
                            Some(max * (f64::from(code) / 255.0).powi(2) / 100.0)
                        }
                        _ => None,
                    };
                    info.hdr = Some(HdrCapabilities {
                        pq: data[1] & 0x04 != 0,
                        hlg: data[1] & 0x08 != 0,
                        max_nits,
                        max_frame_average_nits,
                        min_nits,
                    });
                }
                _ => {}
            }
        }
    }
    Some(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64, tolerance: f64) -> bool {
        (a - b).abs() <= tolerance
    }

    #[test]
    fn white_balance_is_neutral_at_6500k_and_warm_below() {
        assert_eq!(white_balance(6500), [1.0; 3]);
        assert_eq!(white_balance(9000), [1.0; 3]);
        let warm = white_balance(3400);
        assert!(close(warm[0], 1.0, 1e-9));
        assert!(warm[1] < 1.0 && warm[2] < warm[1], "{warm:?}");
        let warmer = white_balance(2000);
        assert!(warmer[2] < warm[2] && warmer[1] < warm[1], "{warmer:?}");
        // Continuous at the neutral end.
        let nearly = white_balance(6400);
        assert!(nearly.iter().all(|&gain| gain > 0.95), "{nearly:?}");
    }

    #[test]
    fn hdr_white_balance_lms_matches_sdr_white_point_without_clipping() {
        assert_eq!(white_balance_lms(6500), [1.0; 3]);
        assert_eq!(white_balance_lms(9000), [1.0; 3]);
        let nearly = white_balance_lms(6400);
        assert!(nearly.iter().all(|&gain| gain > 0.95), "{nearly:?}");

        let srgb_to_xyz = Primaries::SRGB.to_xyz();
        let bt2020_to_xyz = Primaries::BT2020.to_xyz();
        let bt2020_to_lms = mul(XYZ_TO_BRADFORD_LMS, bt2020_to_xyz);
        let lms_to_bt2020 = invert(bt2020_to_lms);
        for kelvin in [4500, 3400, 2700, 2000] {
            let sdr_xyz = mul_vec(srgb_to_xyz, white_balance(kelvin));
            let sdr_sum = sdr_xyz[0] + sdr_xyz[1] + sdr_xyz[2];
            let (sx, sy) = (sdr_xyz[0] / sdr_sum, sdr_xyz[1] / sdr_sum);

            let lms_gains = white_balance_lms(kelvin);
            let white_lms = mul_vec(bt2020_to_lms, [1.0, 1.0, 1.0]);
            let hdr_bt2020 = mul_vec(
                lms_to_bt2020,
                [0, 1, 2].map(|c| white_lms[c] * lms_gains[c]),
            );
            let peak = hdr_bt2020.iter().copied().fold(f64::MIN, f64::max);
            assert!(
                (peak - 1.0).abs() < 1e-6,
                "{kelvin}K HDR white peak should be 1.0, got {peak}"
            );
            let hdr_xyz = mul_vec(bt2020_to_xyz, hdr_bt2020.map(|v| v.max(0.0)));
            let hdr_sum = hdr_xyz[0] + hdr_xyz[1] + hdr_xyz[2];
            let (hx, hy) = (hdr_xyz[0] / hdr_sum, hdr_xyz[1] / hdr_sum);
            let dist = (sx - hx).hypot(sy - hy);
            assert!(
                dist < 0.003,
                "{kelvin}K HDR white ({hx:.4},{hy:.4}) diverged from SDR ({sx:.4},{sy:.4}) by {dist:.5}"
            );
        }
    }

    /// Luminance in cd/m² to a PQ signal value (0–1): the inverse of
    /// [`pq_to_nits`]. Production encodes PQ on the GPU (`encode.frag`).
    fn nits_to_pq(nits: f64) -> f64 {
        let y = (nits / PQ_MAX_NITS).clamp(0.0, 1.0).powf(PQ_M1);
        ((PQ_C1 + PQ_C2 * y) / (1.0 + PQ_C3 * y)).powf(PQ_M2)
    }

    #[test]
    fn transfer_functions_round_trip() {
        for step in 0..=20 {
            let value = f64::from(step) / 20.0;
            assert!(close(linear_to_srgb(srgb_to_linear(value)), value, 1e-9));
            assert!(close(nits_to_pq(pq_to_nits(value)), value, 1e-6));
        }
        assert!(close(pq_to_nits(1.0), 10_000.0, 1e-6));
        // 203 cd/m² reference white sits at 58% of the PQ signal.
        assert!(close(nits_to_pq(203.0), 0.58, 0.01));
    }

    #[test]
    fn bt709_to_bt2020_matches_bt2087() {
        let m = Primaries::SRGB.conversion_to(&Primaries::BT2020);
        let expected = [
            [0.6274, 0.3293, 0.0433],
            [0.0691, 0.9195, 0.0114],
            [0.0164, 0.0880, 0.8956],
        ];
        for (row, want) in m.iter().zip(expected) {
            for (value, want) in row.iter().zip(want) {
                assert!(close(*value, want, 2e-3), "{m:?}");
            }
        }
    }

    #[test]
    fn gamma_ramps_scale_and_calibrate() {
        let identity = GammaRamp::new(256, None, [1.0; 3]);
        assert!(identity.is_identity());
        assert_eq!(identity.red[255], 65535);
        assert_eq!(identity.red[0], 0);
        let warm = GammaRamp::new(256, None, white_balance(3000));
        assert_eq!(warm.red[255], 65535);
        assert!(warm.blue[255] < warm.green[255] && warm.green[255] < 65535);
        let curve = Vcgt::Formula {
            gamma: [1.0, 1.0, 2.0],
            min: [0.0; 3],
            max: [0.5, 1.0, 1.0],
        };
        let calibrated = GammaRamp::new(3, Some(&curve), [1.0; 3]);
        assert_eq!(calibrated.red, vec![0, 16384, 32768]);
        assert_eq!(calibrated.green, vec![0, 32768, 65535]);
        assert_eq!(calibrated.blue, vec![0, 16384, 65535]);
        let inverted = GammaRamp::with_inversion(3, None, [1.0; 3], true);
        assert_eq!(inverted.red, vec![65535, 32768, 0]);
    }

    #[test]
    fn colour_filters_keep_greys_and_change_colours() {
        let filtered = |filter: ColorFilter, pixel: u32| {
            let mut pixels = [pixel];
            filter.apply(&mut pixels);
            pixels[0]
        };
        assert_eq!(filtered(ColorFilter::Off, 0xff12_3456), 0xff12_3456);
        assert_eq!(filtered(ColorFilter::Inverted, 0xff12_3456), 0xffed_cba9);
        assert_eq!(filtered(ColorFilter::Greyscale, 0xffff_0000), 0xff36_3636);
        assert_eq!(
            filtered(ColorFilter::InvertedGreyscale, 0xffff_ffff),
            0xff00_0000
        );
        // Premultiplied: transparent stays transparent.
        assert_eq!(filtered(ColorFilter::Inverted, 0), 0);
        assert_eq!(filtered(ColorFilter::Inverted, 0x8000_0000), 0x8080_8080);
        for filter in [
            ColorFilter::Protanopia,
            ColorFilter::Deuteranopia,
            ColorFilter::Tritanopia,
        ] {
            for grey in [0xff00_0000, 0xff80_8080, 0xffff_ffff] {
                assert_eq!(filtered(filter, grey), grey, "{filter:?}");
            }
        }
        // Red and green of one brightness, which red-green colour-blind
        // sight confuses, differ in blue afterwards.
        for filter in [ColorFilter::Protanopia, ColorFilter::Deuteranopia] {
            let red = filtered(filter, 0xffc0_4040) & 255;
            let green = filtered(filter, 0xff40_8040) & 255;
            assert!(red.abs_diff(green) > 24, "{filter:?}: {red} {green}");
        }
    }

    /// A small v2 display profile: sRGB colorants, gamma 2.2, a vcgt table.
    pub(crate) fn sample_icc() -> Vec<u8> {
        let mut tags: Vec<([u8; 4], Vec<u8>)> = Vec::new();
        let mut desc = b"desc\0\0\0\0".to_vec();
        let text = b"Studio Display\0";
        desc.extend_from_slice(&(text.len() as u32).to_be_bytes());
        desc.extend_from_slice(text);
        tags.push((*b"desc", desc));
        let fixed = |value: f64| ((value * 65536.0).round() as i32).to_be_bytes();
        let d50 = mul(BRADFORD_D65_TO_D50, Primaries::SRGB.to_xyz());
        for (index, signature) in [b"rXYZ", b"gXYZ", b"bXYZ"].into_iter().enumerate() {
            let mut data = b"XYZ \0\0\0\0".to_vec();
            for row in d50 {
                data.extend_from_slice(&fixed(row[index]));
            }
            tags.push((*signature, data));
        }
        for signature in [b"rTRC", b"gTRC", b"bTRC"] {
            let mut data = b"curv\0\0\0\0".to_vec();
            data.extend_from_slice(&1u32.to_be_bytes());
            data.extend_from_slice(&((2.2 * 256.0) as u16).to_be_bytes());
            data.extend_from_slice(&[0, 0]);
            tags.push((*signature, data));
        }
        let mut vcgt = b"vcgt\0\0\0\0".to_vec();
        vcgt.extend_from_slice(&0u32.to_be_bytes());
        vcgt.extend_from_slice(&3u16.to_be_bytes());
        vcgt.extend_from_slice(&2u16.to_be_bytes());
        vcgt.extend_from_slice(&2u16.to_be_bytes());
        for value in [0u16, 65535, 0, 60000, 0, 50000] {
            vcgt.extend_from_slice(&value.to_be_bytes());
        }
        tags.push((*b"vcgt", vcgt));
        let mut table = Vec::new();
        let mut data = Vec::new();
        let start = 132 + tags.len() * 12;
        for (signature, body) in &tags {
            table.extend_from_slice(signature);
            table.extend_from_slice(&((start + data.len()) as u32).to_be_bytes());
            table.extend_from_slice(&(body.len() as u32).to_be_bytes());
            data.extend_from_slice(body);
            while data.len() % 4 != 0 {
                data.push(0);
            }
        }
        let mut profile = vec![0u8; 128];
        profile[12..16].copy_from_slice(b"mntr");
        profile[16..20].copy_from_slice(b"RGB ");
        profile[20..24].copy_from_slice(b"XYZ ");
        profile[36..40].copy_from_slice(b"acsp");
        profile.extend_from_slice(&(tags.len() as u32).to_be_bytes());
        profile.extend_from_slice(&table);
        profile.extend_from_slice(&data);
        let size = profile.len() as u32;
        profile[0..4].copy_from_slice(&size.to_be_bytes());
        profile
    }

    #[test]
    fn icc_profiles_yield_description_primaries_gamma_and_vcgt() {
        let profile = parse_icc(&sample_icc()).unwrap();
        assert_eq!(profile.description, "Studio Display");
        let primaries = profile.primaries.unwrap();
        assert!(close(primaries.red.x, 0.64, 2e-3), "{primaries:?}");
        assert!(close(primaries.green.y, 0.60, 2e-3), "{primaries:?}");
        assert!(close(primaries.white.x, 0.3127, 2e-3), "{primaries:?}");
        assert!(close(profile.gamma.unwrap(), 2.2, 0.01));
        let vcgt = profile.vcgt.unwrap();
        assert!(close(vcgt.eval(1, 1.0), 60000.0 / 65535.0, 1e-9));
        assert!(close(vcgt.eval(2, 0.5), 25000.0 / 65535.0, 1e-9));

        // Malformed profiles are rejected.
        assert_eq!(parse_icc(b"not a profile"), Err(ParseIccError::BadSize));
        let mut truncated = sample_icc();
        truncated.truncate(200);
        assert_eq!(parse_icc(&truncated), Err(ParseIccError::TruncatedProfile));
        let mut bad_tag = sample_icc();
        bad_tag[136..140].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(parse_icc(&bad_tag), Err(ParseIccError::TagOutOfRange));
    }

    /// Seeds for [`fuzz_icc`]: the profiles in `CRYSTAL_ICC_SEEDS` or
    /// `/usr/share/color/icc` (at most 64, each within the size limit),
    /// then the built sample and variants of it with each tag kind the
    /// parser reads.
    fn icc_seeds() -> Vec<Vec<u8>> {
        let directory = std::env::var_os("CRYSTAL_ICC_SEEDS")
            .map_or_else(|| "/usr/share/color/icc".into(), std::path::PathBuf::from);
        let mut seeds: Vec<Vec<u8>> = std::fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| std::fs::read(entry.path()).ok())
            .filter(|bytes| bytes.len() <= MAX_ICC_BYTES)
            .take(64)
            .collect();
        let sample = sample_icc();
        seeds.push(sample.clone());
        // An mluc description, a chad matrix, para curves and a vcgt
        // formula, swapped in for the sample's tags of the same size or
        // appended at the end of the profile.
        let mut extended = sample;
        let mut extra: Vec<([u8; 4], Vec<u8>)> = Vec::new();
        let mut mluc = b"mluc\0\0\0\0".to_vec();
        for value in [1u32, 12] {
            mluc.extend_from_slice(&value.to_be_bytes());
        }
        mluc.extend_from_slice(b"enUS");
        mluc.extend_from_slice(&8u32.to_be_bytes());
        mluc.extend_from_slice(&28u32.to_be_bytes());
        mluc.extend_from_slice(&[0, b'L', 0, b'C', 0, b'D', 0, 0]);
        extra.push((*b"desc", mluc));
        let mut chad = b"sf32\0\0\0\0".to_vec();
        for row in BRADFORD_D65_TO_D50 {
            for value in row {
                chad.extend_from_slice(&(((value * 65536.0).round()) as i32).to_be_bytes());
            }
        }
        extra.push((*b"chad", chad));
        let mut para = b"para\0\0\0\0".to_vec();
        para.extend_from_slice(&3u16.to_be_bytes());
        para.extend_from_slice(&[0, 0]);
        for value in [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045] {
            para.extend_from_slice(&((value * 65536.0f64).round() as i32).to_be_bytes());
        }
        extra.push((*b"rTRC", para));
        let mut formula = b"vcgt\0\0\0\0".to_vec();
        formula.extend_from_slice(&1u32.to_be_bytes());
        for _ in 0..3 {
            for value in [1.0f64, 0.0, 1.0] {
                formula.extend_from_slice(&(((value * 65536.0).round()) as i32).to_be_bytes());
            }
        }
        extra.push((*b"vcgt", formula));
        // Point existing table entries at the new data, appended.
        let count = be_u32(&extended, 128).unwrap() as usize;
        for (signature, body) in extra {
            let offset = extended.len() as u32;
            extended.extend_from_slice(&body);
            if let Some(index) =
                (0..count).find(|index| extended[132 + index * 12..136 + index * 12] == signature)
            {
                let at = 132 + index * 12;
                extended[at + 4..at + 8].copy_from_slice(&offset.to_be_bytes());
                extended[at + 8..at + 12].copy_from_slice(&(body.len() as u32).to_be_bytes());
            }
        }
        let size = extended.len() as u32;
        extended[0..4].copy_from_slice(&size.to_be_bytes());
        assert!(parse_icc(&extended).is_ok(), "the extended seed parses");
        seeds.push(extended);
        seeds
    }

    /// One mutation of `bytes`: a byte or a big-endian word set to an edge
    /// value (word offsets favour the header and tag table), bytes
    /// inserted, removed or the input cut.
    fn mutate(bytes: &mut Vec<u8>, random: &mut impl FnMut() -> u64) {
        const WORDS: [u32; 10] = [
            0,
            1,
            2,
            8,
            12,
            0x7f,
            0xffff,
            0x7fff_ffff,
            0x8000_0000,
            u32::MAX,
        ];
        if bytes.is_empty() {
            bytes.push(0);
        }
        let len = bytes.len();
        match random() % 8 {
            0 | 1 => {
                let at = random() as usize % len;
                bytes[at] = random() as u8;
            }
            2 | 3 => {
                // Header and tag table, or anywhere.
                let span = if random().is_multiple_of(2) {
                    len.min(132 + 12 * 16)
                } else {
                    len
                };
                let at = (random() as usize % span) & !3;
                let word = match random() % 3 {
                    0 => WORDS[random() as usize % WORDS.len()],
                    1 => (len as u32).wrapping_sub((random() % 16) as u32),
                    _ => random() as u32,
                };
                if let Some(target) = bytes.get_mut(at..at + 4) {
                    target.copy_from_slice(&word.to_be_bytes());
                }
            }
            4 => bytes.truncate(random() as usize % len),
            5 => {
                let at = random() as usize % len;
                let count = 1 + random() as usize % 16;
                bytes.splice(at..at, std::iter::repeat_n(random() as u8, count));
            }
            6 => {
                let at = random() as usize % len;
                let end = (at + 1 + random() as usize % 16).min(len);
                bytes.drain(at..end);
            }
            _ => {
                // Keep the declared size in step, so the tags are reached.
                let size = len as u32;
                if len >= 4 {
                    bytes[0..4].copy_from_slice(&size.to_be_bytes());
                }
            }
        }
    }

    /// Runs `iterations` mutated profiles through the parser and what the
    /// compositor does with a profile: no panic, no slow input, and
    /// finite results.
    fn fuzz_icc(iterations: u64) {
        let seeds = icc_seeds();
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut slowest = std::time::Duration::ZERO;
        for iteration in 0..iterations {
            let mut bytes = seeds[(iteration % seeds.len() as u64) as usize].clone();
            for _ in 0..1 + random() % 6 {
                mutate(&mut bytes, &mut random);
            }
            let start = std::time::Instant::now();
            let parsed = parse_icc(&bytes);
            if let Ok(profile) = &parsed {
                if let Some(primaries) = profile.primaries {
                    for c in [
                        primaries.red,
                        primaries.green,
                        primaries.blue,
                        primaries.white,
                    ] {
                        assert!(c.x.is_finite() && c.y.is_finite(), "{iteration}: {c:?}");
                    }
                    let matrix = primaries.conversion_to(&Primaries::SRGB);
                    assert!(matrix.iter().flatten().all(|v| !v.is_nan()), "{iteration}");
                }
                if let Some(gamma) = profile.gamma {
                    assert!((0.3..=5.0).contains(&gamma), "{iteration}: gamma {gamma}");
                }
                let _ = GammaRamp::new(256, profile.vcgt.as_ref(), [1.0, 0.9, 0.7]);
            }
            slowest = slowest.max(start.elapsed());
        }
        assert!(
            slowest < std::time::Duration::from_millis(250),
            "slowest input took {slowest:?}"
        );
    }

    #[test]
    fn mutated_icc_profiles_parse_without_panics() {
        fuzz_icc(20_000);
    }

    /// The long run: `cargo test --release -p crystal-renderer
    /// mutated_icc_profiles_long -- --ignored`, with `CRYSTAL_ICC_SEEDS`
    /// naming a directory of real profiles where `/usr/share/color/icc` has
    /// none.
    #[test]
    #[ignore = "long fuzz run"]
    fn mutated_icc_profiles_long() {
        fuzz_icc(5_000_000);
    }

    pub(crate) fn sample_edid(hdr: bool) -> Vec<u8> {
        let mut edid = vec![0u8; 256];
        edid[..8].copy_from_slice(&[0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00]);
        // sRGB-like primaries (high 8 bits only).
        for (at, value) in [
            (27, 0.64),
            (28, 0.33),
            (29, 0.30),
            (30, 0.60),
            (31, 0.15),
            (32, 0.06),
            (33, 0.3127),
            (34, 0.329),
        ] {
            edid[at] = ((value * 1024.0) as u16 >> 2) as u8;
        }
        edid[54..59].copy_from_slice(&[0, 0, 0, 0xfc, 0]);
        edid[59..72].copy_from_slice(b"Crystal HDR\n ");
        edid[126] = 1;
        let cta = &mut edid[128..];
        cta[0] = 0x02;
        cta[1] = 3;
        let mut blocks = vec![0xe3, 5, 0xc0, 0x00];
        if hdr {
            blocks.extend_from_slice(&[0xe6, 6, 0x05, 0x01, 120, 100, 50]);
        }
        cta[2] = (4 + blocks.len()) as u8;
        cta[4..4 + blocks.len()].copy_from_slice(&blocks);
        edid
    }

    #[test]
    fn edid_reports_name_primaries_and_hdr_metadata() {
        let info = parse_edid(&sample_edid(true)).unwrap();
        assert_eq!(info.name.as_deref(), Some("Crystal HDR"));
        assert!(info.bt2020);
        assert!(info.supports_pq());
        let hdr = info.hdr.unwrap();
        assert!(!hdr.hlg);
        assert!(close(
            hdr.max_nits.unwrap(),
            50.0 * 2f64.powf(120.0 / 32.0),
            1e-6
        ));
        let primaries = info.primaries.unwrap();
        assert!(close(primaries.red.x, 0.64, 0.01));
        let sdr = parse_edid(&sample_edid(false)).unwrap();
        assert!(!sdr.supports_pq());
        assert!(parse_edid(&[0; 64]).is_none());
    }
}
