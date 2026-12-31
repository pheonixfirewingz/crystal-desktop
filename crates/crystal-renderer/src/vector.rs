//! Row loops on [`crystal_sys::simd`] vectors.
//!
//! Each does the longest run of whole vectors from the start of its rows and
//! returns how many pixels that was; the caller's plain loop finishes the
//! row with the same arithmetic. Where the build has no vector instructions
//! they do nothing, and the plain loops, which the compiler vectorizes as
//! well as it can, do everything.

use crate::LANES;
use crystal_sys::simd::{ACCELERATED, Pixels};

const COUNT: usize = Pixels::COUNT;

/// 128 in both lanes.
const HALF: u32 = 0x0080_0080;

/// `source + destination * (255 - source alpha) / 255`, rounded to nearest
/// and stopping at 255: [`crate::over_saturating`].
#[inline(always)]
fn over(source: Pixels, destination: Pixels) -> Pixels {
    let (lanes, half) = (Pixels::splat(LANES), Pixels::splat(HALF));
    let keep = lanes.sub16(source.alpha16());
    // (v + 128 + (v + 128) / 256) / 256 is v / 255 to the nearest.
    let scale = |channels: Pixels| {
        let product = channels.multiply16(keep).add16(half);
        product.add16(product.shift_right16::<8>())
    };
    let red_blue = scale(destination.and(lanes)).shift_right16::<8>();
    let alpha_green = scale(destination.shift_right16::<8>()).and(Pixels::splat(!LANES));
    source.add_channels(red_blue.or(alpha_green))
}

#[inline(always)]
fn combine(destination: &mut [u32], source: &[u32], f: impl Fn(Pixels, Pixels) -> Pixels) -> usize {
    if !ACCELERATED {
        return 0;
    }
    let (output, _) = destination.as_chunks_mut::<COUNT>();
    let (input, _) = source.as_chunks::<COUNT>();
    for (output, input) in output.iter_mut().zip(input) {
        f(Pixels::load(input), Pixels::load(output)).store(output);
    }
    output.len().min(input.len()) * COUNT
}

/// `source` over `destination`.
#[inline]
pub(crate) fn over_row(destination: &mut [u32], source: &[u32]) -> usize {
    combine(destination, source, over)
}

/// [`over_row`], with zero-alpha pixels left out whatever their colour.
#[inline]
pub(crate) fn over_window_row(destination: &mut [u32], source: &[u32]) -> usize {
    combine(destination, source, |source, destination| {
        over(source.without_transparent(), destination)
    })
}

/// One `color` over `destination`.
#[inline]
pub(crate) fn over_color(destination: &mut [u32], color: u32) -> usize {
    if !ACCELERATED {
        return 0;
    }
    let color = Pixels::splat(color);
    let (output, _) = destination.as_chunks_mut::<COUNT>();
    for output in output.iter_mut() {
        over(color, Pixels::load(output)).store(output);
    }
    output.len() * COUNT
}

/// `upper` and `lower` mixed with an even weight of `weight` / 256 on `lower`.
#[inline]
pub(crate) fn lerp_row(output: &mut [u32], upper: &[u32], lower: &[u32], weight: u32) -> usize {
    if !ACCELERATED || weight == 0 || !weight.is_multiple_of(2) {
        return 0;
    }
    #[inline(always)]
    fn rows(
        output: &mut [u32],
        upper: &[u32],
        lower: &[u32],
        f: impl Fn(Pixels, Pixels) -> Pixels,
    ) -> usize {
        let (output, _) = output.as_chunks_mut::<COUNT>();
        let (upper, _) = upper.as_chunks::<COUNT>();
        let (lower, _) = lower.as_chunks::<COUNT>();
        for ((output, upper), lower) in output.iter_mut().zip(upper).zip(lower) {
            f(Pixels::load(upper), Pixels::load(lower)).store(output);
        }
        output.len() * COUNT
    }
    if weight == 128 {
        rows(output, upper, lower, |upper, lower| upper.average(lower))
    } else {
        rows(output, upper, lower, |upper, lower| {
            upper.mix(lower, weight)
        })
    }
}

/// [`crate::Divider`] on 16-bit lanes.
#[derive(Clone, Copy)]
pub(crate) struct Average {
    half: Pixels,
    multiplier: Pixels,
    shift: u32,
}

impl Average {
    /// Divides by multiplying with `multiplier` and shifting right by 16
    /// and then `shift` bits, after adding `half`.
    #[inline]
    pub(crate) fn new(half: u32, multiplier: u16, shift: u32) -> Self {
        Self {
            half: Pixels::splat(half * 0x0001_0001),
            multiplier: Pixels::splat(u32::from(multiplier) * 0x0001_0001),
            shift,
        }
    }

    #[inline(always)]
    fn pack(self, red_blue: Pixels, alpha_green: Pixels) -> Pixels {
        let average = |sums: Pixels| {
            sums.add16(self.half)
                .multiply_high16(self.multiplier)
                .shift_right16_by(self.shift)
        };
        average(red_blue).or(average(alpha_green).shift_left16::<8>())
    }
}

/// Writes the averages of the running sums and moves the sums on by one
/// pixel: `entering` comes in and `leaving` goes out.
#[inline]
pub(crate) fn box_row(
    output: &mut [u32],
    (red_blue, alpha_green): (&mut [u32], &mut [u32]),
    entering: &[u32],
    leaving: &[u32],
    average: Average,
) -> usize {
    if !ACCELERATED {
        return 0;
    }
    let lanes = Pixels::splat(LANES);
    let (output, _) = output.as_chunks_mut::<COUNT>();
    let (red_blue, _) = red_blue.as_chunks_mut::<COUNT>();
    let (alpha_green, _) = alpha_green.as_chunks_mut::<COUNT>();
    let (entering, _) = entering.as_chunks::<COUNT>();
    let (leaving, _) = leaving.as_chunks::<COUNT>();
    let sums = red_blue.iter_mut().zip(alpha_green);
    for (((output, (red_blue, alpha_green)), entering), leaving) in
        output.iter_mut().zip(sums).zip(entering).zip(leaving)
    {
        let (rb, ag) = (Pixels::load(red_blue), Pixels::load(alpha_green));
        average.pack(rb, ag).store(output);
        let (entering, leaving) = (Pixels::load(entering), Pixels::load(leaving));
        rb.add16(entering.and(lanes))
            .sub16(leaving.and(lanes))
            .store(red_blue);
        ag.add16(entering.shift_right16::<8>())
            .sub16(leaving.shift_right16::<8>())
            .store(alpha_green);
    }
    output.len() * COUNT
}
