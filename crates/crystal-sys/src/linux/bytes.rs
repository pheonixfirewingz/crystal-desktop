//! Native-endian integer reads from kernel records (netlink, DRM events,
//! format blobs). Each returns `None` when the record is too short, so a
//! truncated or hostile record cannot panic the reader.

fn array_at<const N: usize>(bytes: &[u8], offset: usize) -> Option<[u8; N]> {
    bytes.get(offset..)?.first_chunk().copied()
}

pub(super) fn u16_at(bytes: &[u8], offset: usize) -> Option<u16> {
    array_at(bytes, offset).map(u16::from_ne_bytes)
}

pub(super) fn u32_at(bytes: &[u8], offset: usize) -> Option<u32> {
    array_at(bytes, offset).map(u32::from_ne_bytes)
}

pub(super) fn i32_at(bytes: &[u8], offset: usize) -> Option<i32> {
    array_at(bytes, offset).map(i32::from_ne_bytes)
}

pub(super) fn u64_at(bytes: &[u8], offset: usize) -> Option<u64> {
    array_at(bytes, offset).map(u64::from_ne_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_in_bounds_and_refuses_short_records() {
        let record = 0x0102_0304_u32.to_ne_bytes();
        assert_eq!(u32_at(&record, 0), Some(0x0102_0304));
        assert_eq!(
            u16_at(&record, 2),
            Some(u16::from_ne_bytes([record[2], record[3]]))
        );
        assert_eq!(u32_at(&record, 1), None);
        assert_eq!(u64_at(&record, 0), None);
        assert_eq!(i32_at(&record, usize::MAX), None);
    }
}
