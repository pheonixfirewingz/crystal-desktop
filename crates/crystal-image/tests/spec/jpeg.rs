//! JPEG: ITU-T T.81 with JFIF 1.02 colours.
//!
//! Decoders are not bit-exact: T.81 leaves the arithmetic of the inverse DCT
//! open (annex A.3.3, with accuracy limits in T.83), so a sample may be one
//! step off, and converting YCbCr to RGB (JFIF: B = Y + 1.772 Cb) carries steps
//! in two components over to one channel. Hence a tolerance of 3 where chroma
//! is not subsampled. How to enlarge subsampled chroma is not specified at
//! all; those fixtures are smooth, so that any sensible way comes close, and
//! allow 10, with a mean of 2: repeating each sample over the pixels it is
//! centred on (JFIF 1.02, "Spatial Relationship of Components") comes to at
//! most 9 and 1.9 on them. Chroma put half a pixel aside would come to more.

use crystal_image::picture_size;

use crate::common::*;

#[track_caller]
fn check(name: &str, tolerance: u8) {
    let want = expected(&format!("{name}.png"));
    let bytes = data(&format!("{name}.jpg"));
    assert_eq!(picture_size(&bytes), Some((want.width, want.height)));
    let picture = decode(name, &bytes);
    assert_eq!((picture.frames.len(), picture.loops), (1, 0));
    assert_image(name, picture.image(), &want, tolerance);
    let total: u64 = picture
        .image()
        .pixels
        .iter()
        .zip(&want.pixels)
        .flat_map(|(got, want)| {
            got.to_be_bytes()
                .into_iter()
                .zip(premultiply(*want).to_be_bytes())
                .map(|(a, b)| u64::from(a.abs_diff(b)))
        })
        .sum();
    let mean = total as f64 / (3 * want.pixels.len()) as f64;
    let limit = if tolerance > 3 { 2.0 } else { 1.0 };
    assert!(mean < limit, "{name}: mean difference {mean}");
}

#[test]
fn baseline() {
    check("jpeg_444", 3);
    check("jpeg_444_low_quality", 3);
    check("jpeg_grey", 1);
    check("jpeg_1x1", 3);
}

#[test]
fn restart_intervals() {
    // T.81 section E.1.4 and B.2.4.4.
    check("jpeg_restart", 3);
}

#[test]
fn progressive() {
    // T.81 annex G.
    check("jpeg_progressive_444", 3);
    check("jpeg_progressive_grey", 1);
}

#[test]
fn subsampled_chroma() {
    // T.81 section A.1.1 and A.2: sampling factors and odd sizes.
    check("jpeg_422", 10);
    check("jpeg_420", 10);
    check("jpeg_progressive_420", 10);
    check("jpeg_17x9", 10);
}

/// A baseline picture of one component made by hand, each block one flat grey
/// level. `scan` gives the DC differences (T.81 annex F.1.2.1).
fn flat_blocks(
    width: u16,
    height: u16,
    differences: &[i32],
    restart: u16,
    extra: &[u8],
) -> Vec<u8> {
    let mut out = vec![0xff, 0xd8];
    out.extend(extra);
    // DQT: every step is 8, so that a DC of n means a level of 128 + n (A.3.3:
    // the DC coefficient is eight times the mean).
    out.extend([0xff, 0xdb, 0, 67, 0]);
    out.extend([8; 64]);
    out.extend([0xff, 0xc0, 0, 11, 8]);
    out.extend(height.to_be_bytes());
    out.extend(width.to_be_bytes());
    out.extend([1, 1, 0x11, 0]);
    // DHT, class 0: 4-bit codes for the categories 0 to 8 are the category
    // itself, and leave the all-ones code free as annex C asks.
    out.extend([
        0xff, 0xc4, 0, 28, 0x00, 0, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5,
        6, 7, 8,
    ]);
    // Class 1: one 1-bit code, "0", for end of block.
    out.extend([
        0xff, 0xc4, 0, 20, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ]);
    if restart > 0 {
        out.extend([0xff, 0xdd, 0, 4]);
        out.extend(restart.to_be_bytes());
    }
    out.extend([0xff, 0xda, 0, 8, 1, 1, 0x00, 0, 63, 0]);
    let (mut bits, mut count) = (0u64, 0);
    let flush = |bits: &mut u64, count: &mut u32, out: &mut Vec<u8>| {
        while !count.is_multiple_of(8) {
            *bits = *bits << 1 | 1; // padded with ones (F.1.2.3)
            *count += 1;
        }
        while *count > 0 {
            *count -= 8;
            let byte = (*bits >> *count) as u8;
            out.push(byte);
            if byte == 0xff {
                out.push(0); // byte stuffing (F.1.2.3)
            }
        }
        *bits = 0;
    };
    for (at, &difference) in differences.iter().enumerate() {
        if restart > 0 && at > 0 && at.is_multiple_of(usize::from(restart)) {
            flush(&mut bits, &mut count, &mut out);
            out.extend([0xff, 0xd0 + ((at / usize::from(restart) - 1) % 8) as u8]);
        }
        let category = 32 - difference.unsigned_abs().leading_zeros();
        bits = bits << 4 | u64::from(category);
        // Negative values are stored minus one, in the low bits.
        let value = if difference < 0 {
            difference - 1
        } else {
            difference
        };
        bits = bits << category | (value as u64 & ((1 << category) - 1));
        bits <<= 1; // end of block
        count += 5 + category;
        while count >= 32 {
            count -= 8;
            let byte = (bits >> count) as u8;
            out.push(byte);
            if byte == 0xff {
                out.push(0);
            }
            bits &= (1 << count) - 1;
        }
    }
    flush(&mut bits, &mut count, &mut out);
    out.extend([0xff, 0xd9]);
    out
}

fn flat_picture(width: u32, height: u32, levels: &[i32]) -> Rgba {
    let across = width.div_ceil(8);
    Rgba::from_fn(width, height, |x, y| {
        let level = levels[(y / 8 * across + x / 8) as usize] as u8;
        [level, level, level, 255]
    })
}

#[test]
fn flat_blocks_by_hand() {
    // Exact: a block with only a DC coefficient has one value everywhere.
    let levels = [128, 200, 3, 255, 0, 129, 127, 60];
    let want = flat_picture(30, 13, &levels);
    // B.2.4.4 and F.1.1.5.1: the DC prediction starts over at each restart.
    for restart in [0, 1, 2, 3, 5] {
        let starts_over = |at: usize| {
            if restart == 0 {
                at == 0
            } else {
                at.is_multiple_of(restart)
            }
        };
        let differences: Vec<i32> = (0..levels.len())
            .map(|at| levels[at] - if starts_over(at) { 128 } else { levels[at - 1] })
            .collect();
        let bytes = flat_blocks(30, 13, &differences, restart as u16, &[]);
        check_still(&format!("jpeg flat, restart {restart}"), &bytes, &want);
    }
}

#[test]
fn application_and_comment_segments() {
    // B.2.4.5 and B.2.4.6 are skipped by length; B.1.1.2 allows fill bytes.
    let extra = [
        &[0xff, 0xfe, 0, 6, 0xff, 0xd8, 0xff, 0xd9][..],
        &[0xff, 0xec, 0, 2],
        &[0xff, 0xff, 0xff, 0xfe, 0, 3, 1],
    ]
    .concat();
    check_still(
        "jpeg segments",
        &flat_blocks(8, 8, &[70], 0, &extra),
        &flat_picture(8, 8, &[198]),
    );
}

#[test]
fn exif_orientation() {
    let picture = decode("jpeg exif", &data("jpeg_exif_orientation6.jpg"));
    let want = crystal_image::Orientation::from_exif(6);
    assert_eq!(
        (
            picture.orientation.quarter_turns,
            picture.orientation.mirrored
        ),
        (want.quarter_turns, want.mirrored)
    );
    // The pixels stay as stored; the orientation is for whoever shows them.
    assert_eq!((picture.image().width, picture.image().height), (24, 16));
}

#[test]
fn broken_files() {
    let good = flat_blocks(8, 8, &[70], 0, &[]);
    check_refused("jpeg magic", &good[1..]);
    check_refused("jpeg start of image only", &good[..2]);
    let frame = good
        .windows(2)
        .position(|pair| pair == [0xff, 0xc0])
        .unwrap();
    let patched = |at: usize, value: u8| {
        let mut bytes = good.clone();
        bytes[frame + at] = value;
        bytes
    };
    // B.2.2: the width is 1 to 65535, sampling factors 1 to 4, T.81 baseline
    // has 8 bits.
    check_refused("jpeg zero width", &patched(8, 0));
    check_survives("jpeg zero sampling", &patched(11, 0));
    check_survives("jpeg wild sampling", &patched(11, 0xff));
    check_survives("jpeg missing table", &patched(12, 3));
    check_survives("jpeg precision", &patched(4, 99));
    check_survives("jpeg no components", &patched(9, 0));
}
