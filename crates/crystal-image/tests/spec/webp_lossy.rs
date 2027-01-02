//! WebP lossy: RFC 6386 key frames inside RFC 9649 'VP8 ' chunks.
//!
//! Each fixture's YUV planes were checked against the RFC's own reference
//! decoder (see `tests/data/generate.py`), and the reconstruction is bit-exact
//! by the RFC. The step to RGB is Crystal's stated choice: the same as
//! libwebp's default, so the comparison is exact too.

use crate::common::*;

#[track_caller]
fn check(name: &str) {
    check_still(
        name,
        &data(&format!("{name}.webp")),
        &expected(&format!("{name}.png")),
    );
}

/// One test a fixture, so that a run lists which features fail.
macro_rules! fixtures {
    ($($(#[$doc:meta])* $name:ident)*) => {
        $($(#[$doc])* #[test] fn $name() { check(stringify!($name)); })*
    };
}

fixtures! {
    // Sizes that end inside a macroblock, a subblock and a chroma sample.
    lossy_1x1
    lossy_2x1
    lossy_1x2
    lossy_3x5
    lossy_15x17
    lossy_16x16
    lossy_17x33
    lossy_50x7

    // Written by libwebp.
    lossy_q0
    lossy_q100
    lossy_method0
    lossy_no_filter
    lossy_simple_filter
    lossy_simple_filter_sharp
    lossy_normal_filter_sharp0
    lossy_normal_filter_sharp3
    lossy_normal_filter_sharp7
    lossy_segments
    lossy_2_partitions
    lossy_4_partitions
    lossy_8_partitions

    // Chosen headers with random modes and coefficients (sections 11 to 14).
    vp8_plain
    vp8_plain_mid_q
    vp8_max_q
    vp8_cropped
    vp8_tiny
    vp8_column
    vp8_row
    // Section 15.2, the simple filter: luma only.
    vp8_simple_loop
    vp8_simple_loop_sharp
    // Section 15.3 and 15.4: each high edge variance threshold.
    vp8_normal_loop_low
    vp8_normal_loop_mid
    vp8_normal_loop_high
    // Section 9.4 (called 9.6 in places): reference frame and B_PRED deltas.
    vp8_lf_deltas
    vp8_lf_deltas_clamped
    vp8_lf_deltas_simple
    // Section 9.6 and 14.1: a delta for each kind of coefficient, clamped
    // indices, and the limits of 8 (Y2 AC) and 132 (chroma DC).
    vp8_quant_deltas
    vp8_quant_deltas_low
    vp8_quant_deltas_high
    // Section 9.3 and 10.
    vp8_segments_absolute
    vp8_segments_delta
    vp8_segments_default_probs
    vp8_segments_no_map
    vp8_segments_lf_deltas
    // Section 9.5: rows take the partitions in turn.
    vp8_8_partitions
    vp8_more_partitions_than_rows
    // Section 9.1: the scale is for the viewer, the picture stays as coded.
    vp8_scale_bits
}

/// Replaces the 'VP8 ' payload's bytes from `at`.
fn with_bytes(at: usize, bytes: &[u8]) -> Vec<u8> {
    let mut payload = webp_chunk(&data("lossy_16x16.webp"), b"VP8 ");
    payload[at..at + bytes.len()].copy_from_slice(bytes);
    webp(&[chunk(b"VP8 ", &payload)])
}

#[test]
fn a_wrong_start_code_is_an_error() {
    // Section 9.1: the start code is 9d 01 2a.
    check_refused("vp8 start code", &with_bytes(3, &[0x9d, 0x01, 0x2b]));
}

#[test]
fn an_interframe_is_an_error() {
    // RFC 9649 section 2.5: the frame carries the picture's size, which only a
    // key frame does (RFC 6386 section 9.1). Bit 0 set means interframe.
    let first = webp_chunk(&data("lossy_16x16.webp"), b"VP8 ")[0];
    check_refused("vp8 interframe", &with_bytes(0, &[first | 1]));
}

#[test]
fn a_zero_size_is_an_error() {
    check_refused("vp8 zero width", &with_bytes(6, &[0, 0]));
    check_refused("vp8 zero height", &with_bytes(8, &[0, 0]));
}

#[test]
fn a_first_partition_longer_than_the_data_is_an_error() {
    // Section 9.1: first_part_size, 19 bits from bit 5.
    let first = webp_chunk(&data("lossy_16x16.webp"), b"VP8 ")[0];
    check_refused(
        "vp8 first partition",
        &with_bytes(0, &[first | 0xe0, 0xff, 0xff]),
    );
}
