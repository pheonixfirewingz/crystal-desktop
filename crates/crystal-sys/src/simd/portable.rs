//! The operations in plain Rust: what the vector ones must equal.

/// [`Self::COUNT`] packed ARGB pixels.
#[derive(Clone, Copy)]
pub struct Pixels([u32; 4]);

impl Pixels {
    /// Pixels in a vector.
    pub const COUNT: usize = 4;

    #[inline(always)]
    fn zip(self, other: Self, f: impl Fn(u32, u32) -> u32) -> Self {
        Self(std::array::from_fn(|i| f(self.0[i], other.0[i])))
    }

    #[inline(always)]
    fn zip16(self, other: Self, f: impl Fn(u16, u16) -> u16) -> Self {
        self.zip(other, |a, b| {
            let high = f((a >> 16) as u16, (b >> 16) as u16);
            u32::from(high) << 16 | u32::from(f(a as u16, b as u16))
        })
    }

    #[inline(always)]
    fn zip8(self, other: Self, f: impl Fn(u8, u8) -> u8) -> Self {
        self.zip(other, |a, b| {
            let (a, b) = (a.to_ne_bytes(), b.to_ne_bytes());
            u32::from_ne_bytes(std::array::from_fn(|i| f(a[i], b[i])))
        })
    }

    #[inline(always)]
    pub fn load(pixels: &[u32; Self::COUNT]) -> Self {
        Self(*pixels)
    }

    #[inline(always)]
    pub fn store(self, pixels: &mut [u32; Self::COUNT]) {
        *pixels = self.0;
    }

    /// `pixel` in every place.
    #[inline(always)]
    pub fn splat(pixel: u32) -> Self {
        Self([pixel; Self::COUNT])
    }

    #[inline(always)]
    pub fn and(self, other: Self) -> Self {
        self.zip(other, |a, b| a & b)
    }

    #[inline(always)]
    pub fn or(self, other: Self) -> Self {
        self.zip(other, |a, b| a | b)
    }

    /// Wrapping sum.
    #[inline(always)]
    pub fn add16(self, other: Self) -> Self {
        self.zip16(other, u16::wrapping_add)
    }

    /// Wrapping difference.
    #[inline(always)]
    pub fn sub16(self, other: Self) -> Self {
        self.zip16(other, u16::wrapping_sub)
    }

    /// The low half of the product.
    #[inline(always)]
    pub fn multiply16(self, other: Self) -> Self {
        self.zip16(other, u16::wrapping_mul)
    }

    /// The high half of the unsigned product.
    #[inline(always)]
    pub fn multiply_high16(self, other: Self) -> Self {
        self.zip16(other, |a, b| ((u32::from(a) * u32::from(b)) >> 16) as u16)
    }

    #[inline(always)]
    pub fn shift_right16<const BITS: i32>(self) -> Self {
        self.zip16(self, |a, _| a >> BITS)
    }

    #[inline(always)]
    pub fn shift_left16<const BITS: i32>(self) -> Self {
        self.zip16(self, |a, _| a << BITS)
    }

    /// `bits` is below 16.
    #[inline(always)]
    pub fn shift_right16_by(self, bits: u32) -> Self {
        self.zip16(self, |a, _| a >> bits)
    }

    /// Adds the four channels, each stopping at 255.
    #[inline(always)]
    pub fn add_channels(self, other: Self) -> Self {
        self.zip8(other, u8::saturating_add)
    }

    /// Each pixel's alpha, in both of its lanes.
    #[inline(always)]
    pub fn alpha16(self) -> Self {
        self.zip(self, |a, _| (a >> 24) * 0x0001_0001)
    }

    /// Zeroes pixels whose alpha is 0.
    #[inline(always)]
    pub fn without_transparent(self) -> Self {
        self.zip(self, |a, _| if a >> 24 == 0 { 0 } else { a })
    }

    /// The mean of each channel, halves rounded up.
    #[inline(always)]
    pub fn average(self, other: Self) -> Self {
        self.zip8(other, |a, b| ((u16::from(a) + u16::from(b) + 1) >> 1) as u8)
    }

    /// Mixes each channel with weight `weight` / 256 on `other`, rounding to
    /// nearest. `weight` is even and within `2..=254`.
    #[inline(always)]
    pub fn mix(self, other: Self, weight: u32) -> Self {
        self.zip8(other, |a, b| {
            ((u32::from(a) * (256 - weight) + u32::from(b) * weight + 128) >> 8) as u8
        })
    }
}
