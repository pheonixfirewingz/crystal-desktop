//! Vectors of packed ARGB pixels, for the software renderer's hottest loops.
//!
//! The build flags choose the implementation, so a program carries only one
//! and never tests the CPU while drawing:
//!
//! | Build | Pixels at once |
//! |---|---|
//! | `-C target-cpu=x86-64-v3` or newer (AVX2) | 8 |
//! | `-C target-cpu=x86-64-v2` (SSSE3) | 4 |
//! | any other x86-64 (SSE2) | 4 |
//! | other CPUs, or `--cfg crystal_portable` | plain Rust, [`ACCELERATED`] is false |
//!
//! Every implementation gives the same bits. To add a CPU, write a file like
//! `x86.rs` with the operations of `portable.rs` and select it below; the
//! test compares each operation with the portable one.
//!
//! An operation named `…16` treats a vector as 16-bit lanes, two to a pixel.

#[cfg(any(test, crystal_portable, not(target_arch = "x86_64")))]
mod portable;
#[cfg(any(crystal_portable, not(target_arch = "x86_64")))]
pub use portable::Pixels;

#[cfg(all(target_arch = "x86_64", not(crystal_portable)))]
mod x86;
#[cfg(all(target_arch = "x86_64", not(crystal_portable)))]
pub use x86::Pixels;

/// Whether [`Pixels`] uses vector instructions. Without them, loops the
/// compiler vectorizes itself are the better choice.
pub const ACCELERATED: bool = cfg!(all(target_arch = "x86_64", not(crystal_portable)));

#[cfg(test)]
mod tests {
    use super::{Pixels, portable};

    /// Runs `$body` on the build's vectors and on the portable ones, with
    /// the inputs `$a` and `$b`, and compares the results.
    macro_rules! same {
        ($a:expr, $b:expr, |$x:ident, $y:ident| $body:expr) => {{
            let (a, b): (&[u32], &[u32]) = (&$a, &$b);
            let mut fast = [0u32; 8];
            for (out, (a, b)) in fast
                .as_chunks_mut::<{ Pixels::COUNT }>()
                .0
                .iter_mut()
                .zip(a.as_chunks().0.iter().zip(b.as_chunks().0))
            {
                let ($x, $y) = (Pixels::load(a), Pixels::load(b));
                $body.store(out);
            }
            let mut expected = [0u32; 8];
            for (out, (a, b)) in expected
                .as_chunks_mut::<{ portable::Pixels::COUNT }>()
                .0
                .iter_mut()
                .zip(a.as_chunks().0.iter().zip(b.as_chunks().0))
            {
                let ($x, $y) = (portable::Pixels::load(a), portable::Pixels::load(b));
                $body.store(out);
            }
            assert_eq!(fast, expected, "{} of {a:x?}, {b:x?}", stringify!($body));
        }};
    }

    fn splat(pixel: u32) -> [u32; Pixels::COUNT] {
        let mut out = [0; Pixels::COUNT];
        Pixels::splat(pixel).store(&mut out);
        let mut portable = [0; portable::Pixels::COUNT];
        portable::Pixels::splat(pixel).store(&mut portable);
        assert_eq!(out[..4], portable);
        out
    }

    #[test]
    fn every_operation_matches_the_portable_one() {
        let mut state = 0x9e37_79b9u32;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            // Zero and full lanes are the interesting ones.
            match state % 7 {
                0 => 0,
                1 => u32::MAX,
                2 => state & 0xff00_ffff,
                _ => state,
            }
        };
        for round in 0..2000u32 {
            let a: [u32; 8] = std::array::from_fn(|_| next());
            let b: [u32; 8] = std::array::from_fn(|_| next());
            for pixel in a {
                assert_eq!(splat(pixel), [pixel; Pixels::COUNT]);
            }
            same!(a, b, |x, y| x.and(y));
            same!(a, b, |x, y| x.or(y));
            same!(a, b, |x, y| x.add16(y));
            same!(a, b, |x, y| x.sub16(y));
            same!(a, b, |x, y| x.multiply16(y));
            same!(a, b, |x, y| x.multiply_high16(y));
            same!(a, b, |x, y| x.add_channels(y));
            same!(a, b, |x, y| x.or(y).shift_right16::<8>());
            same!(a, b, |x, y| x.or(y).shift_left16::<8>());
            same!(a, b, |x, y| x.or(y).shift_right16_by(round % 8));
            same!(a, b, |x, y| x.or(y).alpha16());
            same!(a, b, |x, y| x.and(y).without_transparent());
            same!(a, b, |x, y| x.average(y));
            same!(a, b, |x, y| x.mix(y, 2 + round % 127 * 2));
        }
    }
}
