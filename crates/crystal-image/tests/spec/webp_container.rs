//! The WebP container, RFC 9649 section 2.

use crystal_image::picture_size;

use crate::common::*;
use crate::vp8l_writer::*;

fn sample() -> (Rgba, Vec<u8>) {
    let image = noise(7, 5, 50);
    let payload = plain_lossless(&image);
    (image, payload)
}

#[test]
fn extended_file_with_every_optional_chunk() {
    // 2.7: 'VP8X', 'ICCP', image data, 'EXIF', 'XMP ', unknown chunks. All the
    // optional payloads have odd sizes, so each needs its padding byte (2.3).
    let (image, payload) = sample();
    let file = webp(&[
        vp8x(VP8X_ICC | VP8X_ALPHA | VP8X_EXIF | VP8X_XMP, 7, 5),
        chunk(b"ICCP", &[1; 13]),
        chunk(b"VP8L", &payload),
        chunk(b"EXIF", b"not exif."),
        chunk(b"XMP ", b"<x>"),
        chunk(b"wxyz", &[0xff; 5]),
        chunk(b"ABCD", &[]),
    ]);
    check_still("webp all chunks", &file, &image);
    assert_eq!(picture_size(&file), Some((7, 5)));
}

#[test]
fn metadata_and_unknown_chunks_may_come_early() {
    // 2.7: "Metadata and unknown chunks MAY appear out of order."
    let (image, payload) = sample();
    let file = webp(&[
        vp8x(VP8X_ALPHA | VP8X_EXIF, 7, 5),
        chunk(b"what", &[3; 7]),
        chunk(b"EXIF", &[0; 3]),
        chunk(b"XMP ", &[0; 1]),
        chunk(b"VP8L", &payload),
    ]);
    check_still("webp early metadata", &file, &image);
}

#[test]
fn an_unknown_chunk_between_alpha_and_bitstream() {
    let vp8 = webp_chunk(&data("lossy_16x16.webp"), b"VP8 ");
    let mut image = expected("lossy_16x16.png");
    let alpha: Vec<u8> = (0..=255).collect();
    for (pixel, &alpha) in image.pixels.iter_mut().zip(&alpha) {
        pixel[3] = alpha;
    }
    let file = webp(&[
        vp8x(VP8X_ALPHA, 16, 16),
        chunk(b"ALPH", &[&[0][..], &alpha].concat()),
        chunk(b"junk", &[7; 9]),
        chunk(b"VP8 ", &vp8),
    ]);
    check_still("webp junk after alpha", &file, &image);
}

#[test]
fn reserved_bits_are_ignored() {
    // 2.7: "Readers MUST ignore this field", for both reserved fields.
    let (image, payload) = sample();
    let mut header = vp8x(VP8X_ALPHA | 0xc1, 7, 5);
    header[9..12].fill(0xff);
    check_still(
        "webp reserved bits",
        &webp(&[header, chunk(b"VP8L", &payload)]),
        &image,
    );
}

#[test]
fn an_extended_header_may_grow() {
    // 2.7: "Future specifications may add more fields. Unknown fields MUST be
    // ignored."
    let (image, payload) = sample();
    let mut fields = vp8x(VP8X_ALPHA, 7, 5)[8..].to_vec();
    fields.extend([1, 2, 3, 4]);
    let file = webp(&[chunk(b"VP8X", &fields), chunk(b"VP8L", &payload)]);
    check_still("webp longer VP8X", &file, &image);
}

#[test]
fn data_after_the_riff_size_is_ignored() {
    // 2.4: "Readers MAY parse such files, ignoring the trailing data."
    let (image, payload) = sample();
    let mut file = lossless_file(&payload);
    file.extend(b"trailing bytes");
    check_still("webp trailing data", &file, &image);
}

#[test]
fn an_animation_chunk_without_the_flag_is_ignored() {
    // 2.7.1.1: "If the Animation flag is not set and this chunk is present, it
    // MUST be ignored."
    let (image, payload) = sample();
    let file = webp(&[
        vp8x(VP8X_ALPHA, 7, 5),
        chunk(b"ANIM", &[9, 9, 9, 255, 4, 0]),
        chunk(b"VP8L", &payload),
    ]);
    check_still("webp stray ANIM", &file, &image);
}

#[test]
fn a_simple_file_may_have_trailing_chunks() {
    let (image, payload) = sample();
    check_still(
        "webp simple and more",
        &webp(&[chunk(b"VP8L", &payload), chunk(b"more", &[1])]),
        &image,
    );
}

#[test]
fn files_that_are_not_webp() {
    let (_, payload) = sample();
    let good = lossless_file(&payload);
    let mut not_riff = good.clone();
    not_riff[3] = b'X';
    let mut not_webp = good.clone();
    not_webp[8..12].copy_from_slice(b"WAVE");
    check_refused("webp not RIFF", &not_riff);
    check_refused("webp not WEBP", &not_webp);
    check_refused("webp without chunks", &webp(&[]));
    check_refused(
        "webp without a picture",
        &webp(&[vp8x(0, 7, 5), chunk(b"EXIF", &[1, 2])]),
    );
}

#[test]
fn declared_sizes() {
    assert_eq!(picture_size(&data("lossy_17x33.webp")), Some((17, 33)));
    assert_eq!(picture_size(&data("lossless_scene.webp")), Some((75, 61)));
    assert_eq!(
        picture_size(&data("animated_lossless.webp")),
        Some((56, 40))
    );
    // RFC 6386 section 9.1: the top two bits are the scale, not the size.
    assert_eq!(picture_size(&data("vp8_scale_bits.webp")), Some((40, 24)));
    // 3.4: the largest lossless size.
    let payload = Lossless::new(16384, 16384).finish(&[0]);
    assert_eq!(picture_size(&lossless_file(&payload)), Some((16384, 16384)));
}

#[test]
fn exif_orientation() {
    // 2.7.1.5: the 'EXIF' chunk holds Exif metadata; tag 0x0112 is the
    // orientation. Both byte orders of its TIFF header are valid.
    let (_, payload) = sample();
    let little = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
    let big = b"MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
    let want = crystal_image::Orientation::from_exif(6);
    for exif in [little.as_slice(), big] {
        let file = webp(&[
            vp8x(VP8X_EXIF | VP8X_ALPHA, 7, 5),
            chunk(b"VP8L", &payload),
            chunk(b"EXIF", exif),
        ]);
        let got = decode("webp exif", &file).orientation;
        assert_eq!(
            (got.quarter_turns, got.mirrored),
            (want.quarter_turns, want.mirrored)
        );
        assert_ne!(got.quarter_turns, 0);
    }
}
