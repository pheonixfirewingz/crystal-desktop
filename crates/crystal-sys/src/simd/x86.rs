//! x86-64: AVX2 when the build targets it, else SSE2 (every x86-64 CPU has
//! it), with SSSE3's byte multiply when the build targets that.

use core::arch::x86_64::*;

/// Defines [`Pixels`] on one register width from the intrinsic names.
macro_rules! pixels {
    (
        $register:ty, $count:literal,
        $load:ident, $store:ident, $splat32:ident, $splat16:ident, $zero:ident,
        $and:ident, $or:ident, $and_not:ident, $add16:ident, $sub16:ident,
        $low16:ident, $high16:ident, $right16:ident, $left16:ident, $right16_by:ident,
        $right32:ident, $left32:ident, $add8:ident, $average8:ident, $equal32:ident,
        $low8:ident, $high8:ident, $pack:ident, $multiply_add8:ident
    ) => {
        /// [`Self::COUNT`] packed ARGB pixels.
        #[derive(Clone, Copy)]
        pub struct Pixels($register);

        // SAFETY (every block here): the build targets the instruction set
        // the intrinsic needs, so any CPU that may run this code has it.
        // Loads and stores go through references to exactly one register of
        // pixels and need no alignment.
        #[allow(unused_unsafe)]
        impl Pixels {
            /// Pixels in a vector.
            pub const COUNT: usize = $count;

            #[inline(always)]
            pub fn load(pixels: &[u32; Self::COUNT]) -> Self {
                Self(unsafe { $load(pixels.as_ptr().cast()) })
            }

            #[inline(always)]
            pub fn store(self, pixels: &mut [u32; Self::COUNT]) {
                unsafe { $store(pixels.as_mut_ptr().cast(), self.0) }
            }

            /// `pixel` in every place.
            #[inline(always)]
            pub fn splat(pixel: u32) -> Self {
                Self(unsafe { $splat32(pixel as i32) })
            }

            #[inline(always)]
            pub fn and(self, other: Self) -> Self {
                Self(unsafe { $and(self.0, other.0) })
            }

            #[inline(always)]
            pub fn or(self, other: Self) -> Self {
                Self(unsafe { $or(self.0, other.0) })
            }

            /// Wrapping sum.
            #[inline(always)]
            pub fn add16(self, other: Self) -> Self {
                Self(unsafe { $add16(self.0, other.0) })
            }

            /// Wrapping difference.
            #[inline(always)]
            pub fn sub16(self, other: Self) -> Self {
                Self(unsafe { $sub16(self.0, other.0) })
            }

            /// The low half of the product.
            #[inline(always)]
            pub fn multiply16(self, other: Self) -> Self {
                Self(unsafe { $low16(self.0, other.0) })
            }

            /// The high half of the unsigned product.
            #[inline(always)]
            pub fn multiply_high16(self, other: Self) -> Self {
                Self(unsafe { $high16(self.0, other.0) })
            }

            #[inline(always)]
            pub fn shift_right16<const BITS: i32>(self) -> Self {
                Self(unsafe { $right16::<BITS>(self.0) })
            }

            #[inline(always)]
            pub fn shift_left16<const BITS: i32>(self) -> Self {
                Self(unsafe { $left16::<BITS>(self.0) })
            }

            /// `bits` is below 16.
            #[inline(always)]
            pub fn shift_right16_by(self, bits: u32) -> Self {
                Self(unsafe { $right16_by(self.0, _mm_cvtsi32_si128(bits as i32)) })
            }

            /// Adds the four channels, each stopping at 255.
            #[inline(always)]
            pub fn add_channels(self, other: Self) -> Self {
                Self(unsafe { $add8(self.0, other.0) })
            }

            /// Each pixel's alpha, in both of its lanes.
            #[inline(always)]
            pub fn alpha16(self) -> Self {
                Self(unsafe {
                    let alpha = $right32::<24>(self.0);
                    $or(alpha, $left32::<16>(alpha))
                })
            }

            /// Zeroes pixels whose alpha is 0.
            #[inline(always)]
            pub fn without_transparent(self) -> Self {
                Self(unsafe {
                    let transparent = $equal32($right32::<24>(self.0), $zero());
                    $and_not(transparent, self.0)
                })
            }

            /// The mean of each channel, halves rounded up.
            #[inline(always)]
            pub fn average(self, other: Self) -> Self {
                Self(unsafe { $average8(self.0, other.0) })
            }

            /// Mixes each channel with weight `weight` / 256 on `other`,
            /// rounding to nearest. `weight` is even and within `2..=254`.
            #[cfg(target_feature = "ssse3")]
            #[inline(always)]
            pub fn mix(self, other: Self, weight: u32) -> Self {
                debug_assert!(weight % 2 == 0 && (2..=254).contains(&weight));
                // Half of each weight fits a signed byte, and the halved sum
                // a signed 16-bit lane.
                let half = (weight / 2) as i16;
                Self(unsafe {
                    let weights = $splat16(half << 8 | (128 - half));
                    let mix = |pairs| {
                        let sum = $multiply_add8(pairs, weights);
                        $right16::<7>($add16(sum, $splat16(64)))
                    };
                    $pack(mix($low8(self.0, other.0)), mix($high8(self.0, other.0)))
                })
            }

            /// Mixes each channel with weight `weight` / 256 on `other`,
            /// rounding to nearest. `weight` is even and within `2..=254`.
            #[cfg(not(target_feature = "ssse3"))]
            #[inline(always)]
            pub fn mix(self, other: Self, weight: u32) -> Self {
                debug_assert!(weight % 2 == 0 && (2..=254).contains(&weight));
                let lanes = Self::splat(0x00ff_00ff);
                let (from, to) = (256 - weight, weight);
                let (from, to) = (
                    Self::splat(from * 0x0001_0001),
                    Self::splat(to * 0x0001_0001),
                );
                let mix = |a: Self, b: Self| {
                    a.multiply16(from)
                        .add16(b.multiply16(to))
                        .add16(Self::splat(0x0080_0080))
                };
                let red_blue = mix(self.and(lanes), other.and(lanes)).shift_right16::<8>();
                let alpha_green = mix(self.shift_right16::<8>(), other.shift_right16::<8>());
                red_blue.or(alpha_green.and(Self::splat(0xff00_ff00)))
            }
        }
    };
}

#[cfg(target_feature = "avx2")]
pixels!(
    __m256i,
    8,
    _mm256_loadu_si256,
    _mm256_storeu_si256,
    _mm256_set1_epi32,
    _mm256_set1_epi16,
    _mm256_setzero_si256,
    _mm256_and_si256,
    _mm256_or_si256,
    _mm256_andnot_si256,
    _mm256_add_epi16,
    _mm256_sub_epi16,
    _mm256_mullo_epi16,
    _mm256_mulhi_epu16,
    _mm256_srli_epi16,
    _mm256_slli_epi16,
    _mm256_srl_epi16,
    _mm256_srli_epi32,
    _mm256_slli_epi32,
    _mm256_adds_epu8,
    _mm256_avg_epu8,
    _mm256_cmpeq_epi32,
    _mm256_unpacklo_epi8,
    _mm256_unpackhi_epi8,
    _mm256_packus_epi16,
    _mm256_maddubs_epi16
);

#[cfg(not(target_feature = "avx2"))]
pixels!(
    __m128i,
    4,
    _mm_loadu_si128,
    _mm_storeu_si128,
    _mm_set1_epi32,
    _mm_set1_epi16,
    _mm_setzero_si128,
    _mm_and_si128,
    _mm_or_si128,
    _mm_andnot_si128,
    _mm_add_epi16,
    _mm_sub_epi16,
    _mm_mullo_epi16,
    _mm_mulhi_epu16,
    _mm_srli_epi16,
    _mm_slli_epi16,
    _mm_srl_epi16,
    _mm_srli_epi32,
    _mm_slli_epi32,
    _mm_adds_epu8,
    _mm_avg_epu8,
    _mm_cmpeq_epi32,
    _mm_unpacklo_epi8,
    _mm_unpackhi_epi8,
    _mm_packus_epi16,
    _mm_maddubs_epi16
);
