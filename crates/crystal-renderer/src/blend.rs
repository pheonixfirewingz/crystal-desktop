//! Premultiplied-ARGB pixel arithmetic.

use crate::vector;
use std::sync::OnceLock;

/// Premultiplies an RGB color with `alpha` (0–255).
pub const fn rgba(rgb: u32, alpha: u32) -> u32 {
    const fn channel(rgb: u32, alpha: u32, shift: u32) -> u32 {
        ((((rgb >> shift) & 255) * alpha + 127) / 255) << shift
    }
    (alpha << 24) | channel(rgb, alpha, 16) | channel(rgb, alpha, 8) | channel(rgb, alpha, 0)
}

const SRGB_LUT_SIZE: usize = 4096;

pub(crate) struct GammaLut {
    pub(crate) to_linear: [f32; 256],
    to_srgb: [u8; SRGB_LUT_SIZE],
}

impl GammaLut {
    fn build() -> Self {
        let mut to_linear = [0.0f32; 256];
        for (i, slot) in to_linear.iter_mut().enumerate() {
            let u = i as f32 / 255.0;
            *slot = if u <= 0.04045 {
                u / 12.92
            } else {
                ((u + 0.055) / 1.055).powf(2.4)
            };
        }
        let mut to_srgb = [0u8; SRGB_LUT_SIZE];
        for (i, slot) in to_srgb.iter_mut().enumerate() {
            let l = i as f32 / (SRGB_LUT_SIZE - 1) as f32;
            let s = if l <= 0.003_130_8 {
                l * 12.92
            } else {
                1.055 * l.powf(1.0 / 2.4) - 0.055
            };
            *slot = (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
        Self { to_linear, to_srgb }
    }

    #[inline]
    pub(crate) fn srgb(&self, linear: f32) -> u8 {
        let index = ((linear.clamp(0.0, 1.0) * (SRGB_LUT_SIZE - 1) as f32) + 0.5) as usize;
        self.to_srgb[index]
    }
}

pub(crate) fn gamma_lut() -> &'static GammaLut {
    static LUT: OnceLock<GammaLut> = OnceLock::new();
    LUT.get_or_init(GammaLut::build)
}

/// Scales every channel by `coverage / 255`, rounding to nearest.
#[inline]
pub(crate) fn scale_argb(color: u32, coverage: u8) -> u32 {
    let coverage = u32::from(coverage);
    div255_lanes((color & LANES) * coverage + HALF_LANES)
        | (div255_lanes(((color >> 8) & LANES) * coverage + HALF_LANES) << 8)
}

/// Linear mix of two pixels by `amount / 255`, rounding to nearest.
#[inline]
pub(crate) fn mix(from: u32, to: u32, amount: u8) -> u32 {
    let to_weight = u32::from(amount);
    let from_weight = 255 - to_weight;
    let lane_mix = |a: u32, b: u32| div255_lanes(a * from_weight + b * to_weight + HALF_LANES);
    lane_mix(from & LANES, to & LANES) | (lane_mix((from >> 8) & LANES, (to >> 8) & LANES) << 8)
}

pub(crate) fn interpolate_argb(start: u32, end: u32, position: u32, maximum: u32) -> u32 {
    if maximum == 0 {
        return start;
    }
    let channel = |shift: u32| {
        let from = (start >> shift) & 255;
        let to = (end >> shift) & 255;
        ((from * (maximum - position) + to * position + maximum / 2) / maximum) << shift
    };
    channel(24) | channel(16) | channel(8) | channel(0)
}

/// Samples `source` at `(x, y)` with bilinear filtering. Coordinates are
/// clamped to the image. Weights are 8-bit fixed point and two channels are
/// interpolated per integer operation: no float rounding per pixel, which
/// made this the hottest function in glass and scaled blits.
#[inline]
pub(crate) fn bilinear_sample(source: &[u32], width: u32, height: u32, x: f32, y: f32) -> u32 {
    let max_x = (width - 1) as i32;
    let max_y = (height - 1) as i32;
    let fixed_x = ((x * 256.0) as i32).clamp(0, max_x << 8);
    let fixed_y = ((y * 256.0) as i32).clamp(0, max_y << 8);
    let (x0, y0) = ((fixed_x >> 8) as u32, (fixed_y >> 8) as u32);
    let x1 = (x0 + 1).min(max_x as u32);
    let y1 = (y0 + 1).min(max_y as u32);
    let (fx, fy) = ((fixed_x & 255) as u32, (fixed_y & 255) as u32);
    let row0 = (y0 * width) as usize;
    let row1 = (y1 * width) as usize;
    bilinear_mix(
        [
            source[row0 + x0 as usize],
            source[row0 + x1 as usize],
            source[row1 + x0 as usize],
            source[row1 + x1 as usize],
        ],
        fx,
        fy,
    )
}

/// Mixes four ARGB pixels (top-left, top-right, bottom-left, bottom-right)
/// with 8-bit weights `fx` and `fy` (0 = left/top, 256 = right/bottom).
#[inline]
pub(crate) fn bilinear_mix(samples: [u32; 4], fx: u32, fy: u32) -> u32 {
    let [a, b, c, d] = samples;
    lerp_pixel(lerp_pixel(a, b, fx), lerp_pixel(c, d, fx), fy)
}

/// Interpolates two rows with weight `f` / 256 on `lower`. The blur and
/// glass upsamplers only produce weights that are multiples of 32 (for 4×)
/// or 64 (for 2×); those specialize to pure shifts and adds with no 32-bit
/// multiply, bit-identical to [`lerp_pixel`], so SSE2 vectorizes them at
/// full width.
#[inline]
pub(crate) fn lerp_row(dst: &mut [u32], upper: &[u32], lower: &[u32], f: u32) {
    let n = dst.len();
    let upper = &upper[..n];
    let lower = &lower[..n];
    let done = vector::lerp_row(dst, upper, lower, f);
    let (dst, upper, lower) = (&mut dst[done..], &upper[done..], &lower[done..]);
    macro_rules! shift_loop {
        ($expr:expr) => {{
            let combine = $expr;
            for ((out, &a), &b) in dst.iter_mut().zip(upper).zip(lower) {
                let rb = combine(a & LANES, b & LANES);
                let ag = combine((a >> 8) & LANES, (b >> 8) & LANES);
                *out = rb | (ag << 8);
            }
        }};
    }
    match f {
        0 => dst.copy_from_slice(upper),
        32 => shift_loop!(|a: u32, b: u32| (((a << 3) - a + b + 0x0004_0004) >> 3) & LANES),
        64 => shift_loop!(|a: u32, b: u32| (((a << 1) + a + b + 0x0002_0002) >> 2) & LANES),
        96 => {
            shift_loop!(|a: u32, b: u32| (((a << 2) + a + (b << 1) + b + 0x0004_0004) >> 3) & LANES)
        }
        128 => shift_loop!(|a: u32, b: u32| ((a + b + 0x0001_0001) >> 1) & LANES),
        160 => {
            shift_loop!(|a: u32, b: u32| (((a << 1) + a + (b << 2) + b + 0x0004_0004) >> 3) & LANES)
        }
        192 => shift_loop!(|a: u32, b: u32| ((a + (b << 1) + b + 0x0002_0002) >> 2) & LANES),
        224 => shift_loop!(|a: u32, b: u32| ((a + (b << 3) - b + 0x0004_0004) >> 3) & LANES),
        _ => {
            for ((out, &a), &b) in dst.iter_mut().zip(upper).zip(lower) {
                *out = lerp_pixel(a, b, f);
            }
        }
    }
}

/// Interpolates two pixels with weight `f` / 256 on the second, two channels
/// per integer operation. `bilinear_mix` is two of these across, then one down.
#[inline]
pub(crate) fn lerp_pixel(a: u32, b: u32, f: u32) -> u32 {
    // Each lane holds at most 255 × 256 plus the rounding half, so two
    // channels never carry into each other.
    let lerp = |a: u32, b: u32| ((a * (256 - f) + b * f + 0x0080_0080) >> 8) & LANES;
    lerp(a & LANES, b & LANES) | (lerp((a >> 8) & LANES, (b >> 8) & LANES) << 8)
}

thread_local! {
    static ROW_SCRATCH: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Largest row scratch kept between calls, in words.
const ROW_SCRATCH_MAX: usize = 3 * 8192;

/// Runs `f` with a zeroed per-thread buffer of `len` words, so per-row
/// tables cost no allocation once warm. Capacity beyond
/// [`ROW_SCRATCH_MAX`] is released afterwards.
pub(crate) fn with_row_scratch<R>(len: usize, f: impl FnOnce(&mut [u32]) -> R) -> R {
    ROW_SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(mut scratch) => {
            scratch.clear();
            scratch.resize(len, 0);
            let result = f(&mut scratch);
            if scratch.capacity() > ROW_SCRATCH_MAX {
                scratch.clear();
                scratch.shrink_to(ROW_SCRATCH_MAX);
            }
            result
        }
        Err(_) => f(&mut vec![0; len]),
    })
}

/// Rounded division by a fixed `count` as a multiply and shift: exactly
/// `(value + count / 2) / count` for every channel sum of up to 255
/// `count`s, without a hardware divide per channel. The multiplier fits 16
/// bits, so vector units without a wide multiply (SSE2) keep up.
#[derive(Clone, Copy)]
pub(crate) struct Divider {
    half: u32,
    multiplier: u16,
    shift: u32,
}

impl Divider {
    /// The largest count for which every sum divides exactly (see the test).
    pub(crate) const MAX: u32 = 185;

    pub(crate) fn new(count: u32) -> Self {
        debug_assert!((1..=Self::MAX).contains(&count));
        let shift = 16 + count.ilog2() - u32::from(count.is_power_of_two());
        Self {
            half: count / 2,
            multiplier: (1u32 << shift).div_ceil(count) as u16,
            shift,
        }
    }

    /// The same division on vectors; `count` is at least 3.
    #[inline]
    pub(crate) fn vector(self) -> vector::Average {
        vector::Average::new(self.half, self.multiplier, self.shift - 16)
    }

    #[inline]
    pub(crate) fn average(self, sum: u32) -> u32 {
        ((sum + self.half) * u32::from(self.multiplier)) >> self.shift
    }

    /// Packs the averages of channel sums held two per word, alpha/red
    /// and green/blue in the upper and lower 16 bits as `LANES` leaves them:
    /// `alpha_green` from `(pixel >> 8) & LANES`, `red_blue` from
    /// `pixel & LANES`.
    #[inline]
    pub(crate) fn pack(self, alpha_green: u32, red_blue: u32) -> u32 {
        (self.average(alpha_green >> 16) << 24)
            | (self.average(red_blue >> 16) << 16)
            | (self.average(alpha_green & 0xffff) << 8)
            | self.average(red_blue & 0xffff)
    }
}

/// Added to a small `f32`, leaves it rounded to the nearest whole number in
/// the lowest bits (1.5 × 2²³). Unlike an `as` cast, which must saturate and
/// catch NaN, it lets a pixel loop vectorize.
pub(crate) const ROUND: f32 = 12_582_912.0;

/// `value`, within `-0.5..255.5`, to the nearest whole number.
#[inline(always)]
pub(crate) fn round_byte(value: f32) -> u32 {
    (value + ROUND).to_bits() & 255
}

/// The red/blue (or alpha/green) channel pair of a pixel, one per 16-bit lane.
pub(crate) const LANES: u32 = 0x00ff_00ff;
/// The `+ 127` rounding term of the 8-bit products, in both lanes.
const HALF_LANES: u32 = 0x007f_007f;

/// `floor(v / 255)` in both 16-bit lanes of `v` at once. Exact for every lane
/// value up to `255 * 255 + 127`, the largest an 8-bit product plus its
/// rounding term reaches, and no lane carries into the other.
#[inline(always)]
pub(crate) const fn div255_lanes(v: u32) -> u32 {
    ((v + 0x0001_0001 + ((v >> 8) & LANES)) >> 8) & LANES
}

/// Premultiplied source-over. Two channels go through each integer
/// operation and there is no branch, so pixel loops vectorize; the result is
/// bit-identical to `src + (dst * (255 - src_alpha) + 127) / 255` per channel.
#[inline]
pub fn over(src: u32, dst: u32) -> u32 {
    let inv = 255 - (src >> 24);
    let red_blue = (src & LANES) + div255_lanes((dst & LANES) * inv + HALF_LANES);
    let alpha_green = ((src >> 8) & LANES) + div255_lanes(((dst >> 8) & LANES) * inv + HALF_LANES);
    red_blue | (alpha_green << 8)
}

/// Saturates each 16-bit lane (in `0..=510`) to `0..=255`.
#[inline(always)]
const fn saturate_lanes(v: u32) -> u32 {
    let overflow = v & 0x0100_0100;
    (v | (overflow - (overflow >> 8))) & LANES
}

/// Premultiplied source-over with per-channel saturation to 255, so
/// untrusted non-premultiplied client pixels (`RGB > A`) cannot carry
/// across packed 16-bit lanes.
#[inline]
pub(crate) fn over_saturating(src: u32, dst: u32) -> u32 {
    let inv = 255 - (src >> 24);
    let red_blue = saturate_lanes((src & LANES) + div255_lanes((dst & LANES) * inv + HALF_LANES));
    let alpha_green = saturate_lanes(
        ((src >> 8) & LANES) + div255_lanes(((dst >> 8) & LANES) * inv + HALF_LANES),
    );
    red_blue | (alpha_green << 8)
}

/// Pixels per span class in [`over_span`] and [`window_span`].
const SPAN_CHUNK: usize = 16;

/// What a chunk of source pixels does to the pixels beneath.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Span {
    /// Nothing: fully transparent.
    Skip,
    /// Replaces them: fully opaque.
    Copy,
    Blend,
}

/// Classes `source` chunk by chunk and calls `draw` on each run of one
/// class. Only translucent runs then pay for the blend, and as long loops
/// rather than eight pixels at a time, which the compiler unrolls to scalar
/// code instead of vectorizing.
#[inline(always)]
fn for_spans(
    destination: &mut [u32],
    source: &[u32],
    transparent: impl Fn(u32) -> bool,
    blend: impl Fn(&mut [u32], &[u32]),
) {
    let length = destination.len().min(source.len());
    let (destination, source) = (&mut destination[..length], &source[..length]);
    let class = |chunk: &[u32]| {
        let (any, all) = chunk.iter().fold((0u32, u32::MAX), |(any, all), &pixel| {
            (any | pixel, all & pixel)
        });
        if transparent(any) {
            Span::Skip
        } else if all >> 24 == 255 {
            Span::Copy
        } else {
            Span::Blend
        }
    };
    let mut draw = |span: Span, from: usize, to: usize| match span {
        Span::Skip => {}
        Span::Copy => destination[from..to].copy_from_slice(&source[from..to]),
        Span::Blend => blend(&mut destination[from..to], &source[from..to]),
    };
    let (chunks, rest) = source.as_chunks::<SPAN_CHUNK>();
    let (mut run, mut from) = (Span::Skip, 0);
    for (index, chunk) in chunks.iter().enumerate() {
        let next = class(chunk);
        if next != run {
            draw(run, from, index * SPAN_CHUNK);
            (run, from) = (next, index * SPAN_CHUNK);
        }
    }
    let end = chunks.len() * SPAN_CHUNK;
    draw(run, from, end);
    if !rest.is_empty() {
        draw(class(rest), end, length);
    }
}

/// `over` of each `source` pixel onto `destination`: transparent runs are
/// skipped and opaque runs copied, which is exactly what `over` produces for
/// them. Window content, icons, and panels are mostly one or the other.
#[inline]
pub(crate) fn over_span(destination: &mut [u32], source: &[u32]) {
    for_spans(destination, source, |any| any == 0, over_row);
}

/// `source` over `destination`, pixel by pixel. Channels stop at 255, so
/// untrusted pixels brighter than their alpha give the same result anywhere
/// in a row.
#[inline]
pub(crate) fn over_row(destination: &mut [u32], source: &[u32]) {
    let done = vector::over_row(destination, source);
    for (pixel, &source) in destination[done..].iter_mut().zip(&source[done..]) {
        *pixel = over_saturating(source, *pixel);
    }
}

/// One premultiplied `color` over `destination`.
#[inline]
pub(crate) fn over_color(destination: &mut [u32], color: u32) {
    let done = vector::over_color(destination, color);
    for pixel in &mut destination[done..] {
        *pixel = over(color, *pixel);
    }
}

/// Like [`over_span`] for ARGB window content, which leaves pixels with
/// zero alpha out entirely, whatever their colour channels hold.
#[inline]
pub(crate) fn window_span(destination: &mut [u32], source: &[u32]) {
    for_spans(
        destination,
        source,
        |any| any >> 24 == 0,
        |destination, source| {
            let done = vector::over_window_row(destination, source);
            for (pixel, &source) in destination[done..].iter_mut().zip(&source[done..]) {
                // Zero out RGB when alpha is 0 so `over_saturating(0, dst) == dst`
                // without a branch, letting the run vectorize.
                let masked = if source >> 24 == 0 { 0 } else { source };
                *pixel = over_saturating(masked, *pixel);
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Canvas;

    #[test]
    fn divider_matches_rounded_division() {
        for count in 1..=Divider::MAX {
            let divider = Divider::new(count);
            for sum in 0..=255 * count {
                assert_eq!(
                    divider.average(sum),
                    (sum + count / 2) / count,
                    "{sum}/{count}"
                );
            }
        }
    }

    /// The per-channel formulas the lane arithmetic replaced.
    fn reference_over(src: u32, dst: u32) -> u32 {
        let sa = src >> 24;
        if sa == 255 {
            return src;
        }
        let inv = 255 - sa;
        let channel = |shift: u32| {
            ((src >> shift) & 255) + ((((dst >> shift) & 255) * inv + 127) / 255).min(255)
        };
        (channel(24) << 24) | (channel(16) << 16) | (channel(8) << 8) | channel(0)
    }

    fn reference_mix(from: u32, to: u32, amount: u8) -> u32 {
        if amount == 255 {
            return to;
        }
        let amount = u32::from(amount);
        let channel = |shift: u32| {
            let a = (from >> shift) & 255;
            let b = (to >> shift) & 255;
            ((a * (255 - amount) + b * amount + 127) / 255) << shift
        };
        channel(24) | channel(16) | channel(8) | channel(0)
    }

    fn reference_scale(color: u32, coverage: u8) -> u32 {
        let coverage = u32::from(coverage);
        let scale = |channel: u32| (channel * coverage + 127) / 255;
        (scale((color >> 24) & 255) << 24)
            | (scale((color >> 16) & 255) << 16)
            | (scale((color >> 8) & 255) << 8)
            | scale(color & 255)
    }

    #[test]
    fn lane_arithmetic_is_bit_identical_to_per_channel_division() {
        // Every channel value against every weight, then pseudo-random
        // pixels, including non-premultiplied ones whose sums overflow.
        for value in 0..=255u32 {
            for weight in 0..=255u32 {
                let pixel = value * 0x0101_0101;
                let src = (weight << 24) | (value * 0x0001_0101);
                assert_eq!(over(src, pixel), reference_over(src, pixel));
                assert_eq!(
                    scale_argb(pixel, weight as u8),
                    reference_scale(pixel, weight as u8)
                );
                assert_eq!(
                    mix(pixel, !pixel, weight as u8),
                    reference_mix(pixel, !pixel, weight as u8)
                );
            }
        }
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u32
        };
        for _ in 0..2_000_000 {
            let (a, b, w) = (next(), next(), next() as u8);
            assert_eq!(over(a, b), reference_over(a, b), "over {a:08x} {b:08x}");
            assert_eq!(mix(a, b, w), reference_mix(a, b, w));
            assert_eq!(scale_argb(a, w), reference_scale(a, w));
        }
    }

    #[test]
    fn gamma_lut_round_trips_every_srgb_byte_and_blends_linearly() {
        let lut = gamma_lut();
        for c in 0..=255u8 {
            assert_eq!(lut.srgb(lut.to_linear[c as usize]), c, "byte {c}");
        }
        let mut pixels = vec![0xff00_0000; 4];
        let mut canvas = Canvas::new(&mut pixels, 2, 2);
        canvas.blit_mask(0, 0, 1, 1, &[128], 0xffff_ffff);
        canvas.blit_mask_gamma(1, 0, 1, 1, &[128], 0xffff_ffff);
        let linear_naive = pixels[0] & 255;
        let gamma_correct = pixels[1] & 255;
        assert_eq!(linear_naive, 128);
        assert!(
            (185..=190).contains(&gamma_correct),
            "gamma midpoint={gamma_correct}"
        );

        let mut on_white = vec![0xffff_ffff; 2];
        let mut c2 = Canvas::new(&mut on_white, 2, 1);
        c2.blit_mask_gamma(0, 0, 1, 1, &[128], 0xff00_0000);
        let black_on_white = on_white[0] & 255;
        assert!(
            (185..=190).contains(&black_on_white),
            "black-on-white midpoint={black_on_white}"
        );
    }

    #[test]
    fn window_span_saturates_untrusted_non_premultiplied_pixels() {
        // Test both the 8-pixel chunked path and the remainder path.
        let mut dst = vec![0xffff_ffff; SPAN_CHUNK + 2];
        let mut src = vec![0x80ff_ffff; SPAN_CHUNK + 2];
        src[0] = 0x00ff_ffff; // zero alpha must leave dst untouched
        window_span(&mut dst, &src);
        assert!(
            dst.iter().all(|&p| p == 0xffff_ffff),
            "non-premultiplied source must saturate cleanly without lane carry: {dst:08x?}"
        );

        // Single non-premultiplied channel overflowing into its neighbor lane.
        let mut dst_blue = [0xffff_ffff; SPAN_CHUNK + 1];
        let src_blue = [0x8000_00ff; SPAN_CHUNK + 1];
        window_span(&mut dst_blue, &src_blue);
        assert!(
            dst_blue.iter().all(|&p| p == 0xff7f_7fff),
            "blue overflow must not bleed into green: {dst_blue:08x?}"
        );
    }
}
