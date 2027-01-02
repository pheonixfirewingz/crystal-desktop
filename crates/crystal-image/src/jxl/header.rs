//! The headers of the picture and of its frames.

use super::bits::Bits;
use super::color::{ColorSpace, Opsin};
use super::entropy::{Codes, Symbols};
use super::features::Kernels;
use super::{invalid, unsupported};
use std::io;

/// How a sample's bits are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Depth {
    pub(super) bits: u32,
    /// For floating point, the bits of the exponent; else 0.
    pub(super) exponent: u32,
}

impl Depth {
    const EIGHT: Self = Self {
        bits: 8,
        exponent: 0,
    };

    fn read(bits: &mut Bits<'_>) -> io::Result<Self> {
        let depth = if bits.bool() {
            Self {
                bits: bits.u32([(32, 0), (16, 0), (24, 0), (1, 6)]),
                exponent: 1 + bits.bits(4),
            }
        } else {
            Self {
                bits: bits.u32([(8, 0), (10, 0), (12, 0), (1, 6)]),
                exponent: 0,
            }
        };
        let right = if depth.exponent > 0 {
            (2..=8).contains(&depth.exponent)
                && (2..=23).contains(&(depth.bits as i32 - depth.exponent as i32 - 1))
        } else {
            (1..=31).contains(&depth.bits)
        };
        if right {
            Ok(depth)
        } else {
            Err(invalid("a JPEG XL sample depth is wrong"))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ExtraKind {
    Alpha {
        premultiplied: bool,
    },
    /// An ink: its colour, and how opaque it is where it is full.
    Spot([f32; 4]),
    /// The black of CMYK.
    Black,
    Other,
}

/// A channel besides the colours.
#[derive(Clone, Copy, Debug)]
pub(super) struct Extra {
    pub(super) kind: ExtraKind,
    pub(super) depth: Depth,
    /// How much coarser than the picture it is, as a power of two.
    pub(super) shift: u32,
}

impl Extra {
    fn read(bits: &mut Bits<'_>) -> io::Result<Self> {
        if bits.bool() {
            return Ok(Self {
                kind: ExtraKind::Alpha {
                    premultiplied: false,
                },
                depth: Depth::EIGHT,
                shift: 0,
            });
        }
        let kind = bits.enumeration();
        let depth = Depth::read(bits)?;
        let shift = bits.u32([(0, 0), (3, 0), (4, 0), (1, 3)]);
        if shift > 3 {
            return Err(invalid("a JPEG XL channel is too coarse"));
        }
        bits.skip_name()?;
        let kind = match kind {
            0 => ExtraKind::Alpha {
                premultiplied: bits.bool(),
            },
            2 => ExtraKind::Spot([bits.f16()?, bits.f16()?, bits.f16()?, bits.f16()?]),
            4 => ExtraKind::Black,
            5 => {
                bits.u32([(1, 0), (0, 2), (3, 4), (19, 8)]);
                ExtraKind::Other
            }
            1 | 3 | 6 | 15 | 16 => ExtraKind::Other,
            _ => return Err(invalid("a JPEG XL channel is of an unknown kind")),
        };
        Ok(Self { kind, depth, shift })
    }
}

pub(super) struct Animation {
    pub(super) ticks: u32,
    pub(super) seconds: u32,
    pub(super) loops: u32,
    timecodes: bool,
}

/// What holds for the whole picture.
pub(super) struct ImageHeader {
    pub(super) width: u32,
    pub(super) height: u32,
    /// As in EXIF.
    pub(super) orientation: u8,
    pub(super) preview: Option<(u32, u32)>,
    pub(super) animation: Option<Animation>,
    pub(super) depth: Depth,
    pub(super) extras: Vec<Extra>,
    /// Whether colours are stored as XYB, close to how eyes respond.
    pub(super) xyb: bool,
    pub(super) color: ColorSpace,
    has_profile: bool,
    /// The brightness of the brightest colour, in candelas per square metre.
    pub(super) intensity: f32,
    pub(super) opsin: Opsin,
    pub(super) kernels: Kernels,
}

/// A side given as a ratio of the height.
fn ratio_width(ratio: u32, height: u32) -> u32 {
    let (over, under) = match ratio {
        1 => (1, 1),
        2 => (12, 10),
        3 => (4, 3),
        4 => (3, 2),
        5 => (16, 9),
        6 => (5, 4),
        _ => (2, 1),
    };
    u32::try_from(u64::from(height) * over / under).unwrap_or(u32::MAX)
}

fn read_size(bits: &mut Bits<'_>) -> (u32, u32) {
    let small = bits.bool();
    let side = |bits: &mut Bits<'_>| {
        if small {
            (bits.bits(5) + 1) * 8
        } else {
            bits.u32([(1, 9), (1, 13), (1, 18), (1, 30)])
        }
    };
    let height = side(bits);
    let width = match bits.bits(3) {
        0 => side(bits),
        ratio => ratio_width(ratio, height),
    };
    (width, height)
}

fn read_preview_size(bits: &mut Bits<'_>) -> (u32, u32) {
    let small = bits.bool();
    let side = |bits: &mut Bits<'_>| {
        if small {
            bits.u32([(16, 0), (32, 0), (1, 5), (33, 9)]) * 8
        } else {
            bits.u32([(1, 6), (65, 8), (321, 10), (1345, 12)])
        }
    };
    let height = side(bits);
    let width = match bits.bits(3) {
        0 => side(bits),
        ratio => ratio_width(ratio, height),
    };
    (width, height)
}

/// The size a codestream declares, before any turn.
pub(super) fn size(codestream: &[u8]) -> Option<(u32, u32)> {
    let mut bits = Bits::new(codestream.strip_prefix(&[0xff, 0x0a])?);
    let size = read_size(&mut bits);
    bits.check().is_ok().then_some(size)
}

impl ImageHeader {
    pub(super) fn read(bits: &mut Bits<'_>) -> io::Result<Self> {
        let (width, height) = read_size(bits);
        let mut header = Self {
            width,
            height,
            orientation: 1,
            preview: None,
            animation: None,
            depth: Depth::EIGHT,
            extras: Vec::new(),
            xyb: true,
            color: ColorSpace::SRGB,
            has_profile: false,
            intensity: 255.0,
            opsin: Opsin::default(),
            kernels: Kernels::default(),
        };
        if !bits.bool() {
            header.read_metadata(bits)?;
        }
        if !bits.bool() {
            if header.xyb {
                header.opsin = Opsin::read(bits)?;
            }
            header.kernels = Kernels::read(bits)?;
        }
        bits.check()?;
        Ok(header)
    }

    fn read_metadata(&mut self, bits: &mut Bits<'_>) -> io::Result<()> {
        let more = bits.bool();
        if more {
            self.orientation = 1 + bits.bits(3) as u8;
            if bits.bool() {
                // The size it is best shown at.
                read_size(bits);
            }
            if bits.bool() {
                self.preview = Some(read_preview_size(bits));
            }
            if bits.bool() {
                self.animation = Some(Animation {
                    ticks: bits.u32([(100, 0), (1000, 0), (1, 10), (1, 30)]),
                    seconds: bits.u32([(1, 0), (1001, 0), (1, 8), (1, 10)]),
                    loops: bits.u32([(0, 0), (0, 3), (0, 16), (0, 32)]),
                    timecodes: bits.bool(),
                });
            }
        }
        self.depth = Depth::read(bits)?;
        // Whether 16 bits are enough while decoding.
        bits.bool();
        let extras = bits.u32([(0, 0), (1, 0), (2, 4), (1, 12)]);
        if extras > 256 {
            return Err(unsupported("too many JPEG XL channels"));
        }
        for _ in 0..extras {
            self.extras.push(Extra::read(bits)?);
            bits.check()?;
        }
        self.xyb = bits.bool();
        (self.color, self.has_profile) = ColorSpace::read(bits)?;
        if more && !bits.bool() {
            self.intensity = bits.f16()?;
            if self.intensity <= 0.0 {
                return Err(invalid("a JPEG XL picture has no brightness"));
            }
            let _darkest = bits.f16()?;
            let _relative = bits.bool();
            let _linear_below = bits.f16()?;
        }
        bits.skip_extensions()
    }

    /// Passes over an ICC profile, which stands before the frames.
    pub(super) fn skip_profile(&self, bits: &mut Bits<'_>) -> io::Result<()> {
        if !self.has_profile {
            return Ok(());
        }
        let length = bits.u64();
        if length > 1 << 28 {
            return Err(invalid("a JPEG XL colour profile is too large"));
        }
        let codes = Codes::read(bits, 41)?;
        let mut symbols = Symbols::new(&codes, bits);
        let (mut last, mut before) = (0u8, 0u8);
        for at in 0..length {
            let context = if at <= 128 {
                0
            } else {
                profile_context(last, before)
            };
            let byte = u8::try_from(symbols.read(bits, context))
                .map_err(|_| invalid("a JPEG XL colour profile is damaged"))?;
            (last, before) = (byte, last);
            if at % 1024 == 0 {
                bits.check()?;
            }
        }
        symbols.finish(bits)
    }

    pub(super) fn is_grey(&self) -> bool {
        self.color.grey
    }
}

fn profile_context(last: u8, before: u8) -> usize {
    let near = match last {
        b'a'..=b'z' | b'A'..=b'Z' => 0,
        b'0'..=b'9' | b'.' | b',' => 1,
        0 | 1 => 2 + usize::from(last),
        2..=15 => 4,
        241..=254 => 5,
        255 => 6,
        _ => 7,
    };
    let far = match before {
        b'a'..=b'z' | b'A'..=b'Z' => 0,
        b'0'..=b'9' | b'.' | b',' => 1,
        0..=15 => 2,
        241..=255 => 3,
        _ => 4,
    };
    1 + near + 8 * far
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrameKind {
    Regular,
    /// A picture of 1/8 size (or 1/64 …) that a later frame builds on.
    Low,
    /// Only for later frames to take from.
    Reference,
    SkipProgressive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BlendMode {
    Replace,
    Add,
    Blend,
    MultiplyAdd,
    Multiply,
}

/// How a channel goes on top of an earlier frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct Blending {
    pub(super) mode: BlendMode,
    /// Which extra channel is the alpha.
    pub(super) alpha: usize,
    pub(super) clamp: bool,
    /// Which saved frame is below.
    pub(super) source: usize,
}

impl Blending {
    const REPLACE: Self = Self {
        mode: BlendMode::Replace,
        alpha: 0,
        clamp: false,
        source: 0,
    };

    /// `whole`: whether the frame covers the whole picture. `color`: the mode
    /// of the colours, if this is for another channel.
    fn read(
        bits: &mut Bits<'_>,
        extras: usize,
        whole: bool,
        color: Option<BlendMode>,
    ) -> io::Result<Self> {
        let mode = match bits.u32([(0, 0), (1, 0), (2, 0), (3, 2)]) {
            0 => BlendMode::Replace,
            1 => BlendMode::Add,
            2 => BlendMode::Blend,
            3 => BlendMode::MultiplyAdd,
            4 => BlendMode::Multiply,
            _ => return Err(invalid("a JPEG XL blend mode is unknown")),
        };
        let mut blending = Self {
            mode,
            ..Self::REPLACE
        };
        let uses_alpha = extras > 0 && matches!(mode, BlendMode::Blend | BlendMode::MultiplyAdd);
        if uses_alpha {
            blending.alpha = bits.u32([(0, 0), (1, 0), (2, 0), (3, 3)]) as usize;
            if blending.alpha >= extras {
                return Err(invalid("a JPEG XL alpha channel is missing"));
            }
        }
        if uses_alpha || mode == BlendMode::Multiply {
            blending.clamp = bits.bool();
        }
        if !(whole && color.unwrap_or(mode) == BlendMode::Replace) {
            blending.source = bits.bits(2) as usize;
        }
        Ok(blending)
    }
}

pub(super) struct Passes {
    pub(super) count: usize,
    /// How far each pass's coefficients are shifted up.
    pub(super) shifts: Vec<u32>,
    /// For each pass, which shifts of modular channels it holds.
    pub(super) ranges: Vec<std::ops::Range<i32>>,
}

impl Passes {
    fn one() -> Self {
        Self {
            count: 1,
            shifts: vec![0],
            ranges: std::iter::once(0..3).collect(),
        }
    }

    fn read(bits: &mut Bits<'_>) -> io::Result<Self> {
        let count = bits.u32([(1, 0), (2, 0), (3, 0), (4, 3)]) as usize;
        if count == 1 {
            return Ok(Self::one());
        }
        let steps = bits.u32([(0, 0), (1, 0), (2, 0), (3, 1)]) as usize;
        if steps >= count {
            return Err(invalid("JPEG XL passes are wrong"));
        }
        let mut shifts: Vec<u32> = (1..count).map(|_| bits.bits(2)).collect();
        shifts.push(0);
        let downsampling: Vec<i32> = (0..steps).map(|_| bits.bits(2) as i32).collect();
        let last: Vec<usize> = (0..steps)
            .map(|_| bits.u32([(0, 0), (1, 0), (2, 0), (0, 3)]) as usize)
            .collect();
        let mut top = 3;
        let ranges = (0..count)
            .map(|pass| {
                let mut steps = last.iter().zip(&downsampling);
                let bottom = match steps.rfind(|step| *step.0 == pass) {
                    _ if pass + 1 == count => 0,
                    Some((_, &bottom)) => bottom.min(top),
                    None => top,
                };
                let range = bottom..top;
                top = bottom;
                range
            })
            .collect();
        Ok(Self {
            count,
            shifts,
            ranges,
        })
    }
}

/// The filters that smooth over the edges of blocks.
pub(super) struct Filters {
    /// For each channel, the weights of the four nearest and four next
    /// pixels.
    pub(super) gaborish: Option<[[f32; 2]; 3]>,
    /// How many times the edge-preserving filter runs, up to 3.
    pub(super) edge_steps: u32,
    pub(super) sharpness: [f32; 8],
    pub(super) channel_scale: [f32; 3],
    pub(super) sigma_scale: f32,
    pub(super) first_scale: f32,
    pub(super) last_scale: f32,
    pub(super) border_scale: f32,
    pub(super) modular_sigma: f32,
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            gaborish: Some([[0.115_169_525, 0.061_248_592]; 3]),
            edge_steps: 2,
            sharpness: std::array::from_fn(|at| at as f32 / 7.0),
            channel_scale: [40.0, 5.0, 3.5],
            sigma_scale: 0.46,
            first_scale: 0.9,
            last_scale: 6.5,
            border_scale: 2.0 / 3.0,
            modular_sigma: 1.0,
        }
    }
}

impl Filters {
    fn read(bits: &mut Bits<'_>, modular: bool) -> io::Result<Self> {
        let mut filters = Self::default();
        if bits.bool() {
            return Ok(filters);
        }
        filters.gaborish = None;
        if bits.bool() {
            let mut weights = [[0.115_169_525, 0.061_248_592]; 3];
            if bits.bool() {
                for weight in weights.iter_mut().flatten() {
                    *weight = bits.f16()?;
                }
                if weights
                    .iter()
                    .any(|[near, far]| (1.0 + (near + far) * 4.0).abs() < 1e-8)
                {
                    return Err(invalid("a JPEG XL filter is wrong"));
                }
            }
            filters.gaborish = Some(weights);
        }
        filters.edge_steps = bits.bits(2);
        if filters.edge_steps > 0 {
            if !modular && bits.bool() {
                for value in &mut filters.sharpness {
                    *value = bits.f16()?;
                }
            }
            if bits.bool() {
                for value in &mut filters.channel_scale {
                    *value = bits.f16()?;
                }
                bits.bits(32);
            }
            if bits.bool() {
                if !modular {
                    filters.sigma_scale = bits.f16()?;
                }
                filters.first_scale = bits.f16()?;
                filters.last_scale = bits.f16()?;
                filters.border_scale = bits.f16()?;
            }
            if modular {
                filters.modular_sigma = bits.f16()?;
            }
        }
        bits.skip_extensions()?;
        Ok(filters)
    }
}

pub(super) struct FrameHeader {
    pub(super) kind: FrameKind,
    pub(super) modular: bool,
    pub(super) noise: bool,
    pub(super) patches: bool,
    pub(super) splines: bool,
    /// Its low frequencies are in an earlier frame.
    pub(super) uses_low: bool,
    pub(super) smooths_low: bool,
    pub(super) ycbcr: bool,
    /// For Cb, Y, and Cr: whether columns and rows are halved.
    pub(super) halved: [(bool, bool); 3],
    /// How much is enlarged at the end: a power of two.
    pub(super) upsampling: u32,
    /// The same for extra channels, with what they are coarser on their own.
    pub(super) extra_upsampling: Vec<u32>,
    /// The side of a group.
    pub(super) group: usize,
    pub(super) x_scale: i32,
    pub(super) b_scale: i32,
    pub(super) passes: Passes,
    /// For [`FrameKind::Low`] 1 to 4: 1/8, 1/64, …
    pub(super) level: u32,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) blending: Blending,
    pub(super) extra_blending: Vec<Blending>,
    pub(super) duration: u32,
    pub(super) is_last: bool,
    pub(super) save_as: usize,
    /// Whether it is saved as it is stored, before its colours are changed.
    pub(super) saved_raw: bool,
    pub(super) filters: Filters,
}

impl FrameHeader {
    /// `size`: that of the picture (or of its preview).
    pub(super) fn read(
        bits: &mut Bits<'_>,
        image: &ImageHeader,
        size: (u32, u32),
    ) -> io::Result<Self> {
        let extras = image.extras.len();
        let mut header = Self {
            kind: FrameKind::Regular,
            modular: false,
            noise: false,
            patches: false,
            splines: false,
            uses_low: false,
            smooths_low: true,
            ycbcr: false,
            halved: [(false, false); 3],
            upsampling: 0,
            extra_upsampling: image.extras.iter().map(|extra| extra.shift).collect(),
            group: 256,
            x_scale: if image.xyb { 3 } else { 2 },
            b_scale: 2,
            passes: Passes::one(),
            level: 0,
            x: 0,
            y: 0,
            width: size.0,
            height: size.1,
            blending: Blending::REPLACE,
            extra_blending: vec![Blending::REPLACE; extras],
            duration: 0,
            is_last: true,
            save_as: 0,
            saved_raw: false,
            filters: Filters::default(),
        };
        if !bits.bool() {
            header.read_fields(bits, image, size)?;
        }
        bits.check()?;
        for shift in &header.extra_upsampling {
            if *shift < header.upsampling {
                return Err(invalid("a JPEG XL channel is finer than the colours"));
            }
        }
        if header.width == 0 || header.height == 0 {
            return Err(invalid("a JPEG XL frame is empty"));
        }
        Ok(header)
    }

    fn read_fields(
        &mut self,
        bits: &mut Bits<'_>,
        image: &ImageHeader,
        size: (u32, u32),
    ) -> io::Result<()> {
        let extras = image.extras.len();
        self.kind = match bits.bits(2) {
            0 => FrameKind::Regular,
            1 => FrameKind::Low,
            2 => FrameKind::Reference,
            _ => FrameKind::SkipProgressive,
        };
        self.modular = bits.bool();
        let flags = bits.u64();
        self.noise = flags & 1 != 0;
        self.patches = flags & 2 != 0;
        self.splines = flags & 0x10 != 0;
        self.uses_low = flags & 0x20 != 0;
        self.smooths_low = flags & 0x80 == 0;
        self.ycbcr = !image.xyb && bits.bool();
        if !self.uses_low {
            if self.ycbcr {
                self.read_sampling(bits);
            }
            self.upsampling = bits.bits(2);
            for (shift, extra) in self.extra_upsampling.iter_mut().zip(&image.extras) {
                *shift = bits.bits(2) + extra.shift;
            }
        }
        if self.modular {
            self.group = 128 << bits.bits(2);
        }
        self.x_scale = 2;
        if image.xyb && !self.modular {
            self.x_scale = bits.bits(3) as i32;
            self.b_scale = bits.bits(3) as i32;
        }
        if self.kind != FrameKind::Reference {
            self.passes = Passes::read(bits)?;
        }
        let mut whole = true;
        if self.kind == FrameKind::Low {
            self.level = 1 + bits.bits(2);
        } else if bits.bool() {
            let mut side = || bits.u32([(0, 8), (256, 11), (2304, 14), (18688, 30)]);
            if self.kind != FrameKind::Reference {
                self.x = super::bits::signed(side());
                self.y = super::bits::signed(side());
            }
            self.width = side();
            self.height = side();
            let covers = |start: i32, side: u32, of: u32| {
                start <= 0 && i64::from(start) + i64::from(side) >= i64::from(of)
            };
            whole = covers(self.x, self.width, size.0) && covers(self.y, self.height, size.1);
        }
        let normal = matches!(self.kind, FrameKind::Regular | FrameKind::SkipProgressive);
        self.is_last = self.kind == FrameKind::Regular;
        if normal {
            self.blending = Blending::read(bits, extras, whole, None)?;
            for blending in &mut self.extra_blending {
                *blending = Blending::read(bits, extras, whole, Some(self.blending.mode))?;
            }
            if let Some(animation) = &image.animation {
                self.duration = bits.u32([(0, 0), (1, 0), (0, 8), (0, 32)]);
                if animation.timecodes {
                    bits.bits(32);
                }
            }
            self.is_last = bits.bool();
        }
        if self.kind != FrameKind::Low && !self.is_last {
            self.save_as = bits.bits(2) as usize;
        }
        let resets = whole && self.blending.mode == BlendMode::Replace;
        self.saved_raw = !normal;
        if self.kind == FrameKind::Reference || normal && resets && self.can_be_reference() {
            self.saved_raw = bits.bool();
        }
        bits.skip_name()?;
        self.filters = Filters::read(bits, self.modular)?;
        bits.skip_extensions()
    }

    /// Which of a JPEG's channels have fewer columns or rows.
    fn read_sampling(&mut self, bits: &mut Bits<'_>) {
        let modes = [bits.bits(2), bits.bits(2), bits.bits(2)];
        let columns = modes.iter().any(|&mode| mode == 1 || mode == 2);
        let rows = modes.iter().any(|&mode| mode == 1 || mode == 3);
        self.halved = modes.map(|mode| {
            (
                columns && (mode == 0 || mode == 3),
                rows && (mode == 0 || mode == 2),
            )
        });
    }

    /// Whether it is shown, or a layer of what is.
    pub(super) fn is_normal(&self) -> bool {
        matches!(self.kind, FrameKind::Regular | FrameKind::SkipProgressive)
    }

    /// Whether it ends a picture to be shown.
    pub(super) fn is_shown(&self) -> bool {
        self.is_normal() && (self.is_last || self.duration != 0)
    }

    /// Whether it is kept for later frames.
    pub(super) fn can_be_reference(&self) -> bool {
        !self.is_last && (self.duration == 0 || self.save_as != 0) && self.kind != FrameKind::Low
    }

    /// The size the colours are stored at.
    pub(super) fn stored_size(&self) -> (usize, usize) {
        let side = |side: u32| {
            (side.div_ceil(1 << self.upsampling) as usize).div_ceil(1 << (3 * self.level))
        };
        (side(self.width), side(self.height))
    }

    /// Whether any channel has halved columns, and whether any has halved
    /// rows.
    pub(super) fn halves(&self) -> (bool, bool) {
        (
            self.halved.iter().any(|halved| halved.0),
            self.halved.iter().any(|halved| halved.1),
        )
    }

    /// The size of one colour channel, of a picture `width` × `height`.
    pub(super) fn channel_size(&self, c: usize, width: usize, height: usize) -> (usize, usize) {
        let any = self.halves();
        let side = |side: usize, halved: bool, any: bool| match (any, halved) {
            (false, _) => side,
            (true, true) => side.div_ceil(2),
            (true, false) => side.div_ceil(2) * 2,
        };
        (
            side(width, self.halved[c].0, any.0),
            side(height, self.halved[c].1, any.1),
        )
    }
}
