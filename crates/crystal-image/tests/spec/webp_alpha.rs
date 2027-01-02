//! The 'ALPH' chunk, RFC 9649 section 2.7.1.2.

use crate::common::*;
use crate::vp8l_writer::*;

const WIDTH: u32 = 15;
const HEIGHT: u32 = 17;

/// A lossy file with this alpha chunk, and what it must show: the colours of
/// the opaque fixture under the given alpha.
fn with_alpha(alph: &[u8], alpha: &[u8]) -> (Vec<u8>, Rgba) {
    let vp8 = webp_chunk(&data("lossy_15x17.webp"), b"VP8 ");
    let mut image = expected("lossy_15x17.png");
    for (pixel, &alpha) in image.pixels.iter_mut().zip(alpha) {
        pixel[3] = alpha;
    }
    let file = webp(&[
        vp8x(VP8X_ALPHA, WIDTH, HEIGHT),
        chunk(b"ALPH", alph),
        chunk(b"VP8 ", &vp8),
    ]);
    (file, image)
}

/// Alpha planes with ramps, jumps and noise, which make every filter wrap
/// around 255 and make the gradient filter clip at both ends.
fn planes() -> Vec<(&'static str, Vec<u8>)> {
    fn plane(mut value: impl FnMut(u32, u32) -> u8) -> Vec<u8> {
        (0..WIDTH * HEIGHT)
            .map(|at| value(at % WIDTH, at / WIDTH))
            .collect()
    }
    let mut random = Random::new(40);
    vec![
        ("ramp", plane(|x, y| (x * 16 + y * 9) as u8)),
        ("noise", plane(|_, _| random.byte())),
        (
            "steps",
            plane(|x, y| if (x / 4 + y / 3) % 2 == 0 { 255 } else { 0 }),
        ),
        ("clear", plane(|_, _| 0)),
    ]
}

/// The forward filter: what is stored is the value minus its predictor.
fn filter(alpha: &[u8], method: u8) -> Vec<u8> {
    let width = WIDTH as usize;
    let predictor = |at: usize| -> u8 {
        let (x, y) = (at % width, at / width);
        // "The top-left value at location (0, 0) uses 0"; the left column of
        // the horizontal and gradient filters uses the value above; the top
        // row of the vertical and gradient filters uses the value to the left.
        match (method, x, y) {
            (0, _, _) | (_, 0, 0) => 0,
            (1, 0, _) | (3, 0, _) => alpha[at - width],
            (2, _, 0) | (3, _, 0) => alpha[at - 1],
            (1, _, _) => alpha[at - 1],
            (2, _, _) => alpha[at - width],
            _ => {
                let [a, b, c] = [at - 1, at - width, at - width - 1].map(|at| i32::from(alpha[at]));
                (a + b - c).clamp(0, 255) as u8
            }
        }
    };
    (0..alpha.len())
        .map(|at| alpha[at].wrapping_sub(predictor(at)))
        .collect()
}

/// The chunk's first byte: reserved, preprocessing, filter, compression.
fn header(preprocessing: u8, filter: u8, compression: u8) -> u8 {
    preprocessing << 4 | filter << 2 | compression
}

#[test]
fn raw_with_every_filter() {
    for (name, alpha) in planes() {
        for method in 0..4 {
            let mut alph = vec![header(0, method, 0)];
            alph.extend(filter(&alpha, method));
            let (file, image) = with_alpha(&alph, &alpha);
            check_still(&format!("alph raw {name} filter {method}"), &file, &image);
        }
    }
}

#[test]
fn compressed_with_every_filter() {
    for (name, alpha) in planes() {
        for method in 0..4 {
            // The alpha is in green; the other channels mean nothing.
            let pixels: Vec<u32> = filter(&alpha, method)
                .iter()
                .enumerate()
                .map(|(at, &value)| 0x4000_0000 | (at as u32 % 7) << 16 | u32::from(value) << 8 | 9)
                .collect();
            let mut alph = vec![header(0, method, 1)];
            alph.extend(Lossless::headerless(WIDTH, HEIGHT).finish(&pixels));
            let (file, image) = with_alpha(&alph, &alpha);
            check_still(
                &format!("alph compressed {name} filter {method}"),
                &file,
                &image,
            );
        }
    }
}

#[test]
fn compressed_with_transforms_and_references() {
    // Everything of section 3 may appear in the alpha stream.
    let alpha: Vec<u8> = (0..WIDTH * HEIGHT)
        .map(|at| ((at % WIDTH) * 9 + (at / WIDTH) * 5) as u8)
        .collect();
    let mut pixels: Vec<u32> = alpha
        .iter()
        .map(|&value| 0xff00_0000 | u32::from(value) << 8)
        .collect();
    let mut out = Lossless::headerless(WIDTH, HEIGHT);
    out.predictor(&mut pixels, 2, |x, y| (x + y * 4) % 14);
    out.subtract_green(&mut pixels);
    let mut cache = ColorCache::new(4);
    let tokens: Vec<Token> = pixels.iter().map(|&pixel| cache.token(pixel)).collect();
    let meta = Meta {
        prefix_bits: 3,
        groups: vec![0, 1, 2, 0, 1, 2],
    };
    let mut alph = vec![header(0, 0, 1)];
    alph.extend(out.pixels(&tokens, 4, Some(&meta)));
    let (file, image) = with_alpha(&alph, &alpha);
    check_still("alph transforms", &file, &image);
}

#[test]
fn compressed_with_palettes() {
    // Bundled pixels inside the alpha stream, with and without a filter.
    for size in [1, 2, 3, 4, 7, 16, 60] {
        for method in [0, 1, 2, 3] {
            let table: Vec<u32> = (0..size)
                .map(|index| 0xff00_0000 | ((index * 83 + 20) % 256) << 8)
                .collect();
            let mut random = Random::new(41);
            let indices: Vec<u8> = (0..WIDTH * HEIGHT)
                .map(|_| random.below(size) as u8)
                .collect();
            let stored: Vec<u8> = indices
                .iter()
                .map(|&index| (table[usize::from(index)] >> 8) as u8)
                .collect();
            // Undo the filter by hand, with the same rules as `filter`.
            let mut alpha = vec![0u8; stored.len()];
            for at in 0..stored.len() {
                alpha[at] = 0;
                let predictor = 0u8.wrapping_sub(filter(&alpha, method)[at]);
                alpha[at] = stored[at].wrapping_add(predictor);
            }
            let mut out = Lossless::headerless(WIDTH, HEIGHT);
            let bundled = out.palette(&table, &indices);
            let mut alph = vec![header(0, method, 1)];
            alph.extend(out.finish(&bundled));
            let (file, image) = with_alpha(&alph, &alpha);
            check_still(
                &format!("alph palette {size} filter {method}"),
                &file,
                &image,
            );
        }
    }
}

#[test]
fn reserved_and_preprocessing_bits_do_not_matter() {
    // "Reserved (Rsv): MUST be 0. Readers MUST ignore this field."
    // Level reduction (P = 1) is only information.
    let alpha: Vec<u8> = (0..WIDTH * HEIGHT).map(|at| at as u8).collect();
    for first in [0xc0, header(1, 0, 0), 0xc0 | header(1, 0, 0)] {
        let mut alph = vec![first];
        alph.extend(&alpha);
        let (file, image) = with_alpha(&alph, &alpha);
        check_still(&format!("alph first byte {first:02x}"), &file, &image);
    }
}

#[test]
fn broken_alpha_is_no_panic() {
    let alpha: Vec<u8> = (0..WIDTH * HEIGHT).map(|at| at as u8).collect();
    let mut raw = vec![0];
    raw.extend(&alpha);
    for (name, alph) in [
        ("empty", vec![]),
        ("only the first byte", vec![1]),
        ("short raw", raw[..100].to_vec()),
        ("undefined compression", [&[2][..], &alpha].concat()),
        ("random stream", [&[1][..], &alpha].concat()),
    ] {
        check_survives(&format!("alph {name}"), &with_alpha(&alph, &alpha).0);
    }
}

#[test]
fn pictures_from_libwebp() {
    for name in [
        "alpha_c0_f0",
        "alpha_c0_f1",
        "alpha_c0_f2",
        "alpha_c1_f0",
        "alpha_c1_f1",
        "alpha_c1_f2",
        "alpha_quantised",
    ] {
        check_still(
            name,
            &data(&format!("{name}.webp")),
            &expected(&format!("{name}.png")),
        );
    }
}
