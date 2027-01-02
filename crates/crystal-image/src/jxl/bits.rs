//! The bit reader and the field encodings of the headers.

use super::invalid;
use std::io;

/// Reads bits, the lowest of each byte first. Past the end it gives zeros;
/// [`Bits::check`] tells whether that has happened, so that the loops over
/// pixels need not look at every read.
#[derive(Clone)]
pub(super) struct Bits<'a> {
    data: &'a [u8],
    /// The next byte to load, which may lie past the end.
    next: usize,
    loaded: u64,
    /// How many bits of `loaded` are counted as loaded.
    count: u32,
}

/// One of the four ways a [`Bits::u32`] field is stored: a value to add to
/// so many bits.
pub(super) type Choice = (u32, u32);

impl<'a> Bits<'a> {
    pub(super) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            next: 0,
            loaded: 0,
            count: 0,
        }
    }

    /// At least 56 bits loaded.
    #[inline(always)]
    fn refill(&mut self) {
        if let Some(bytes) = self.data.get(self.next..self.next + 8) {
            let word = u64::from_le_bytes(bytes.try_into().unwrap_or([0; 8]));
            self.loaded |= word << self.count;
            self.next += ((63 - self.count) >> 3) as usize;
            self.count |= 56;
        } else {
            self.refill_at_end();
        }
    }

    #[cold]
    fn refill_at_end(&mut self) {
        // Bits past `count` may be left from a whole-word load.
        self.loaded &= (1 << self.count) - 1;
        while self.count < 56 {
            let byte = self.data.get(self.next).copied().unwrap_or(0);
            self.loaded |= u64::from(byte) << self.count;
            self.next += 1;
            self.count += 8;
        }
    }

    /// The next bits without using them up: 32 or more.
    #[inline(always)]
    pub(super) fn peek(&mut self) -> u64 {
        if self.count < 32 {
            self.refill();
        }
        self.loaded
    }

    /// Uses up bits that were peeked.
    #[inline(always)]
    pub(super) fn skip(&mut self, bits: u32) {
        self.loaded >>= bits;
        self.count -= bits;
    }

    /// Up to 32 bits.
    #[inline(always)]
    pub(super) fn bits(&mut self, count: u32) -> u32 {
        let value = self.peek() & ((1 << count) - 1);
        self.skip(count);
        value as u32
    }

    #[inline]
    pub(super) fn bool(&mut self) -> bool {
        self.bits(1) == 1
    }

    /// How many bits have been read.
    pub(super) fn position(&self) -> usize {
        self.next * 8 - self.count as usize
    }

    /// An error if more was read than there is.
    pub(super) fn check(&self) -> io::Result<()> {
        if self.position() > self.data.len() * 8 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "JPEG XL data ends early",
            ));
        }
        Ok(())
    }

    /// Skips to the next whole byte. What is skipped must be zero.
    pub(super) fn align(&mut self) -> io::Result<()> {
        let rest = (8 - self.position() % 8) % 8;
        if self.bits(rest as u32) != 0 {
            return Err(invalid("JPEG XL padding is not zero"));
        }
        self.check()
    }

    /// What follows, from a whole byte on.
    pub(super) fn rest(&self) -> &'a [u8] {
        self.data.get(self.position() / 8..).unwrap_or(&[])
    }

    pub(super) fn u32(&mut self, choices: [Choice; 4]) -> u32 {
        let (base, bits) = choices[self.bits(2) as usize];
        base.wrapping_add(self.bits(bits))
    }

    pub(super) fn u64(&mut self) -> u64 {
        match self.bits(2) {
            0 => 0,
            1 => 1 + u64::from(self.bits(4)),
            2 => 17 + u64::from(self.bits(8)),
            _ => {
                let mut value = u64::from(self.bits(12));
                let mut shift = 12;
                while self.bool() {
                    if shift == 60 {
                        return value | u64::from(self.bits(4)) << shift;
                    }
                    value |= u64::from(self.bits(8)) << shift;
                    shift += 8;
                }
                value
            }
        }
    }

    pub(super) fn enumeration(&mut self) -> u32 {
        self.u32([(0, 0), (1, 0), (2, 4), (18, 6)])
    }

    /// A 16-bit floating-point number, which must be finite.
    pub(super) fn f16(&mut self) -> io::Result<f32> {
        let bits = self.bits(16);
        if bits >> 10 & 31 == 31 {
            return Err(invalid("a JPEG XL number is not finite"));
        }
        Ok(small_float(bits, 16, 5))
    }

    /// A name, which nothing here shows.
    pub(super) fn skip_name(&mut self) -> io::Result<()> {
        for _ in 0..self.u32([(0, 0), (0, 4), (16, 5), (48, 10)]) {
            self.bits(8);
        }
        self.check()
    }

    /// Extensions, none of which is defined yet.
    pub(super) fn skip_extensions(&mut self) -> io::Result<()> {
        let present = self.u64();
        let mut length = 0u64;
        for _ in 0..present.count_ones() {
            length = length.saturating_add(self.u64());
        }
        if length > (self.data.len() as u64) * 8 {
            return Err(invalid("a JPEG XL extension is longer than the file"));
        }
        while length > 0 {
            let part = length.min(32);
            self.bits(part as u32);
            length -= part;
        }
        self.check()
    }
}

/// The number zigzag coding put in `value`.
#[inline(always)]
pub(super) fn signed(value: u32) -> i32 {
    (value >> 1) as i32 ^ -((value & 1) as i32)
}

/// A binary floating-point number of `bits` bits, `exponent` of them for the
/// exponent.
pub(super) fn small_float(value: u32, bits: u32, exponent: u32) -> f32 {
    if bits == 32 && exponent == 8 {
        return f32::from_bits(value);
    }
    let mantissa_bits = bits - exponent - 1;
    let sign = value >> (bits - 1) & 1;
    let power = value >> mantissa_bits & ((1 << exponent) - 1);
    let mantissa = value & ((1 << mantissa_bits) - 1);
    let bias = (1i32 << (exponent - 1)) - 1;
    let one = f64::from(1u32 << mantissa_bits);
    let magnitude = if power == 0 {
        f64::from(mantissa) / one * f64::from(1 - bias).exp2()
    } else {
        (1.0 + f64::from(mantissa) / one) * f64::from(power as i32 - bias).exp2()
    };
    (if sign == 1 { -magnitude } else { magnitude }) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_bits_low_first_and_zeros_past_the_end() {
        let mut bits = Bits::new(&[0b1010_0110, 0xff, 1]);
        assert_eq!(bits.bits(3), 0b110);
        assert_eq!(bits.bits(9), 0b1111_10100);
        assert_eq!(bits.position(), 12);
        assert!(bits.check().is_ok());
        assert_eq!(bits.bits(12), 0x1f);
        assert!(bits.check().is_ok());
        assert_eq!(bits.bits(1), 0);
        assert!(bits.check().is_err());
    }

    #[test]
    fn whole_words_and_the_tail_agree() {
        let data: Vec<u8> = (0..40u8).map(|i| i.wrapping_mul(73) ^ 0x5a).collect();
        let mut bits = Bits::new(&data);
        let mut at = 0;
        for count in [1, 7, 31, 32, 3, 17, 32, 32, 29, 5, 32, 32, 13, 32, 21] {
            let want = (0..count).fold(0u64, |value, bit| {
                let place = at + bit;
                let set = data
                    .get(place / 8)
                    .map_or(0, |byte| byte >> (place % 8) & 1);
                value | u64::from(set) << bit
            });
            assert_eq!(u64::from(bits.bits(count as u32)), want);
            at += count;
        }
    }

    #[test]
    fn small_floats() {
        assert_eq!(small_float(0x3c00, 16, 5), 1.0);
        assert_eq!(small_float(0xc100, 16, 5), -2.5);
        assert_eq!(small_float(1, 16, 5), 2f32.powi(-24));
        assert_eq!(small_float(1.5f32.to_bits(), 32, 8), 1.5);
    }
}
