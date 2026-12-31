//! A fast hasher for small in-process maps.
//!
//! The standard one resists keys chosen to collide, which costs more than
//! the lookup itself for a glyph or a widget. Use this only for maps that
//! are small and bounded, where collisions can cost no more than a scan.

use std::hash::{BuildHasherDefault, Hasher};

/// Builds [`FastHasher`]s, for `HashMap::with_hasher`.
pub type FastHash = BuildHasherDefault<FastHasher>;

/// Folds each word into the state with one multiplication.
#[derive(Clone, Copy, Debug, Default)]
pub struct FastHasher(u64);

impl FastHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        // Folding the high half back in lets every input bit reach both the
        // low bits, which pick a bucket, and the high ones, which tag it.
        let product = u128::from(self.0 ^ word) * 0x9e37_79b9_7f4a_7c15;
        self.0 = ((product as u64) ^ ((product >> 64) as u64)).wrapping_add(0x2545_f491_4f6c_dd1d);
    }
}

impl Hasher for FastHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for &word in words {
            self.add(u64::from_le_bytes(word));
        }
        if !rest.is_empty() {
            let mut last = [0; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(last) ^ (rest.len() as u64) << 56);
        }
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_u16(&mut self, value: u16) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::hash::BuildHasher;

    #[test]
    fn keys_that_differ_little_spread_over_buckets_and_tags() {
        let build = FastHash::default();
        let mut hashes = HashSet::new();
        let (mut low, mut high) = (HashSet::new(), HashSet::new());
        for glyph in 0..64u16 {
            for size in 0..64u16 {
                let hash = build.hash_one((0u16, glyph, size, None::<u32>));
                hashes.insert(hash);
                low.insert(hash & 0xfff);
                high.insert(hash >> 57);
            }
        }
        assert_eq!(hashes.len(), 4096);
        // 4096 random values fill about 63% of 4096 buckets.
        assert!(low.len() > 2200, "{}", low.len());
        assert_eq!(high.len(), 128);
        for (a, b) in [("ab", "ab\0"), ("", "\0"), ("12345678", "12345679")] {
            assert_ne!(build.hash_one(a), build.hash_one(b));
        }
    }
}
