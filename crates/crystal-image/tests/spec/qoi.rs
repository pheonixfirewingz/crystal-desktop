//! The Quite OK Image Format, specification version 1.0.

use crystal_image::{decode_picture, picture_size};

use crate::common::*;

const END: [u8; 8] = [0, 0, 0, 0, 0, 0, 0, 1];

fn file(width: u32, height: u32, channels: u8, colorspace: u8, chunks: &[u8]) -> Vec<u8> {
    let mut out = b"qoif".to_vec();
    out.extend(width.to_be_bytes());
    out.extend(height.to_be_bytes());
    out.extend([channels, colorspace]);
    out.extend(chunks);
    out.extend(END);
    out
}

fn rgb(r: u8, g: u8, b: u8) -> [u8; 4] {
    [0xfe, r, g, b]
}

fn rgba(r: u8, g: u8, b: u8, a: u8) -> [u8; 5] {
    [0xff, r, g, b, a]
}

/// Differences are stored with a bias of 2.
fn diff(dr: i8, dg: i8, db: i8) -> [u8; 1] {
    [0x40 | ((dr + 2) as u8) << 4 | ((dg + 2) as u8) << 2 | (db + 2) as u8]
}

/// Green with a bias of 32, the others relative to green with a bias of 8.
fn luma(dg: i8, dr_dg: i8, db_dg: i8) -> [u8; 2] {
    [
        0x80 | (dg + 32) as u8,
        ((dr_dg + 8) as u8) << 4 | (db_dg + 8) as u8,
    ]
}

/// Stored with a bias of -1.
fn run(length: u8) -> [u8; 1] {
    assert!((1..=62).contains(&length));
    [0xc0 | (length - 1)]
}

fn slot([r, g, b, a]: [u8; 4]) -> u8 {
    let [r, g, b, a] = [r, g, b, a].map(u32::from);
    ((r * 3 + g * 5 + b * 7 + a * 11) % 64) as u8
}

#[track_caller]
fn check_row(name: &str, chunks: &[&[u8]], pixels: &[[u8; 4]]) {
    let width = pixels.len() as u32;
    check_still(
        name,
        &file(width, 1, 4, 0, &chunks.concat()),
        &Rgba::new(width, 1, pixels.to_vec()),
    );
}

#[test]
fn rgb_and_rgba() {
    // RGB leaves the alpha of the previous pixel, which starts at 255.
    check_row(
        "qoi rgb rgba",
        &[
            &rgb(1, 2, 3),
            &rgba(4, 5, 6, 77),
            &rgb(8, 9, 10),
            &rgba(255, 255, 255, 0),
            &rgb(9, 9, 9),
        ],
        &[
            [1, 2, 3, 255],
            [4, 5, 6, 77],
            [8, 9, 10, 77],
            [255, 255, 255, 0],
            [9, 9, 9, 0],
        ],
    );
}

#[test]
fn every_difference() {
    // -2..1 for each channel, from a pixel in the middle and one that wraps:
    // "1 - 2 will result in 255, while 255 + 1 will result in 0".
    for start in [[100, 100, 100, 90], [0, 255, 1, 255]] {
        let mut chunks = Vec::new();
        let mut pixels = Vec::new();
        for dr in -2..=1 {
            for dg in -2..=1 {
                for db in -2..=1 {
                    chunks.extend(rgba(start[0], start[1], start[2], start[3]));
                    chunks.extend(diff(dr, dg, db));
                    pixels.push(start);
                    let [r, g, b, a] = start;
                    pixels.push([
                        r.wrapping_add_signed(dr),
                        g.wrapping_add_signed(dg),
                        b.wrapping_add_signed(db),
                        a,
                    ]);
                }
            }
        }
        check_row(&format!("qoi diff from {start:?}"), &[&chunks], &pixels);
    }
}

#[test]
fn every_luma_difference() {
    // Green -32..31, red and blue -8..7 on top of green, wrapping: "10 - 13
    // will result in 253, while 250 + 7 will result in 1".
    let start = [250, 10, 130, 200];
    let mut chunks = Vec::new();
    let mut pixels = Vec::new();
    for dg in -32..=31 {
        for other in -8..=7 {
            chunks.extend(rgba(start[0], start[1], start[2], start[3]));
            chunks.extend(luma(dg, other, -1 - other));
            pixels.push(start);
            let [r, g, b, a] = start;
            let near = |value: u8, by: i8| value.wrapping_add_signed(dg).wrapping_add_signed(by);
            pixels.push([
                near(r, other),
                g.wrapping_add_signed(dg),
                near(b, -1 - other),
                a,
            ]);
        }
    }
    check_row("qoi luma", &[&chunks], &pixels);
}

#[test]
fn runs() {
    // 1..62, repeating the previous pixel, which starts as opaque black, and
    // going on over the end of a row.
    let black = [0, 0, 0, 255];
    for length in [1, 2, 61, 62] {
        check_row(
            &format!("qoi run {length} at the start"),
            &[&run(length)],
            &vec![black; usize::from(length)],
        );
    }
    let pixel = [3, 4, 5, 6];
    let mut pixels = vec![pixel; 1 + 62 + 62 + 3];
    pixels.push([1, 1, 1, 6]);
    let chunks = [
        &rgba(3, 4, 5, 6)[..],
        &run(62),
        &run(62),
        &run(3),
        &rgb(1, 1, 1),
    ]
    .concat();
    let pixels = Rgba::new(3, 43, pixels);
    check_still("qoi runs over rows", &file(3, 43, 4, 0, &chunks), &pixels);
}

#[test]
fn eight_bit_tags_come_first() {
    // "The 8-bit tags have precedence over the 2-bit tags": fe and ff are not
    // runs of 63 and 64.
    check_row(
        "qoi tags",
        &[
            &run(1),
            &[0xfe, 0xff, 0xfe, 0xff],
            &[0xff, 0xfe, 0xff, 0xfe, 0xff],
        ],
        &[
            [0, 0, 0, 255],
            [0xff, 0xfe, 0xff, 255],
            [0xfe, 0xff, 0xfe, 0xff],
        ],
    );
}

#[test]
fn index_after_every_kind_of_chunk() {
    // "Each pixel that is seen by the encoder and decoder is put into this
    // array" at (r * 3 + g * 5 + b * 7 + a * 11) % 64.
    let by_rgb = [10, 20, 30, 255];
    let by_rgba = [40, 50, 60, 70];
    let by_diff = [41, 48, 60, 70];
    let by_luma = [55, 65, 70, 70];
    let slots = [by_rgb, by_rgba, by_diff, by_luma].map(slot);
    for (at, one) in slots.iter().enumerate() {
        assert!(
            !slots[..at].contains(one),
            "the four pixels must not share a slot"
        );
    }
    check_row(
        "qoi index",
        &[
            &rgb(10, 20, 30),
            &rgba(40, 50, 60, 70),
            &diff(1, -2, 0),
            &luma(17, -3, -7),
            &[slot(by_rgb)],
            &[slot(by_diff)],
            &[slot(by_rgba)],
            &[slot(by_luma)],
        ],
        &[
            by_rgb, by_rgba, by_diff, by_luma, by_rgb, by_diff, by_rgba, by_luma,
        ],
    );
}

#[test]
fn the_index_starts_zeroed() {
    // Zero in every channel, so transparent; the alpha then carries on.
    check_row(
        "qoi empty index",
        &[&[17], &rgb(1, 2, 3), &[0]],
        &[[0; 4], [1, 2, 3, 0], [0; 4]],
    );
}

#[test]
fn a_run_puts_its_pixel_into_the_index() {
    // The only way opaque black can get there here: a run at the very start
    // repeats the initial pixel, which was "seen" for the first time.
    let black = [0, 0, 0, 255];
    check_row(
        "qoi index after a run",
        &[&run(2), &rgb(9, 9, 9), &[slot(black)]],
        &[black, black, [9, 9, 9, 255], black],
    );
}

#[test]
fn a_later_pixel_takes_over_a_slot() {
    let (first, second) = ([5, 0, 0, 255], [0, 3, 0, 255]);
    assert_eq!(slot(first), slot(second));
    check_row(
        "qoi shared slot",
        &[&rgb(5, 0, 0), &rgb(0, 3, 0), &rgb(9, 9, 9), &[slot(first)]],
        &[first, second, [9, 9, 9, 255], second],
    );
}

/// Encodes in the order the specification's encoder tries the chunks.
fn encode(image: &Rgba, channels: u8, colorspace: u8) -> Vec<u8> {
    let mut out = Vec::new();
    let mut seen = [[0u8; 4]; 64];
    let mut previous = [0, 0, 0, 255];
    let mut waiting = 0;
    for &pixel in &image.pixels {
        if pixel == previous {
            waiting += 1;
            if waiting == 62 {
                out.extend(run(62));
                waiting = 0;
            }
            seen[usize::from(slot(pixel))] = pixel;
            continue;
        }
        if waiting > 0 {
            out.extend(run(waiting));
            waiting = 0;
        }
        let at = slot(pixel);
        let [dr, dg, db] = [0, 1, 2].map(|c| pixel[c].wrapping_sub(previous[c]) as i8);
        let (dr_dg, db_dg) = (dr.wrapping_sub(dg), db.wrapping_sub(dg));
        if seen[usize::from(at)] == pixel {
            out.push(at);
        } else if pixel[3] != previous[3] {
            out.extend(rgba(pixel[0], pixel[1], pixel[2], pixel[3]));
        } else if [dr, dg, db].iter().all(|d| (-2..=1).contains(d)) {
            out.extend(diff(dr, dg, db));
        } else if (-32..=31).contains(&dg) && [dr_dg, db_dg].iter().all(|d| (-8..=7).contains(d)) {
            out.extend(luma(dg, dr_dg, db_dg));
        } else {
            out.extend(rgb(pixel[0], pixel[1], pixel[2]));
        }
        seen[usize::from(at)] = pixel;
        previous = pixel;
    }
    if waiting > 0 {
        out.extend(run(waiting));
    }
    file(image.width, image.height, channels, colorspace, &out)
}

#[test]
fn whole_pictures() {
    // A random walk with repeats uses all the chunks together.
    let mut random = Random::new(70);
    let mut pixel = [128u8, 128, 128, 255];
    let mut history = vec![pixel];
    let mut next = |with_alpha: bool| {
        match random.below(6) {
            0 | 1 => {}
            2 => pixel = history[random.below(history.len() as u32) as usize],
            3 => (0..3).for_each(|c| {
                pixel[c] = pixel[c].wrapping_add(random.below(4) as u8).wrapping_sub(2)
            }),
            4 => {
                let step = random.below(64) as u8;
                (0..3).for_each(|c| {
                    pixel[c] = pixel[c]
                        .wrapping_add(step + random.below(5) as u8)
                        .wrapping_sub(32)
                });
            }
            _ if with_alpha => pixel = random.pixel(),
            _ => pixel = [random.byte(), random.byte(), random.byte(), pixel[3]],
        }
        history.push(pixel);
        pixel
    };
    let opaque = Rgba::from_fn(61, 47, |_, _| next(false));
    let alpha = Rgba::from_fn(61, 47, |_, _| next(true));
    // "The colorspace and channel fields are purely informative."
    check_still("qoi 3 channels", &encode(&opaque, 3, 0), &opaque);
    check_still("qoi 3 channels linear", &encode(&opaque, 3, 1), &opaque);
    check_still("qoi 4 channels opaque", &encode(&opaque, 4, 0), &opaque);
    check_still("qoi 4 channels", &encode(&alpha, 4, 0), &alpha);
}

#[test]
fn declared_size_and_limit() {
    let bytes = file(300, 2, 3, 0, &[]);
    assert_eq!(picture_size(&bytes), Some((300, 2)));
    let image = noise(10, 10, 71);
    let bytes = encode(&image, 4, 0);
    assert!(decode_picture(&bytes, 100).is_ok());
    assert!(decode_picture(&bytes, 99).is_err());
}

#[test]
fn broken_files() {
    let pixel = rgb(1, 2, 3);
    check_refused("qoi empty size", &file(0, 0, 4, 0, &pixel));
    check_refused("qoi zero height", &file(4, 0, 4, 0, &pixel));
    check_refused("qoi header only", &file(1, 1, 4, 0, &pixel)[..10]);
    check_survives("qoi huge", &file(u32::MAX, u32::MAX, 4, 0, &pixel));
    check_survives("qoi too few pixels", &file(100, 100, 4, 0, &pixel));
    check_survives("qoi run too long", &file(2, 1, 4, 0, &run(62)));
    check_survives("qoi odd header", &file(1, 1, 9, 9, &pixel));
    // Everything is there but the end marker's last bytes.
    let whole = file(1, 1, 4, 0, &pixel);
    check_survives("qoi short end marker", &whole[..whole.len() - 3]);
}
