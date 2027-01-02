//! Damaged input: an error or a partial picture, but no panic, no hang, and
//! no allocation beyond what the pixel limit allows.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crystal_image::{decode_picture, decode_picture_to_cover, picture_size};

use crate::common::*;
use crate::vp8l_writer::*;

/// A debug build decodes any of these small files in milliseconds.
const SLOWEST: Duration = Duration::from_secs(5);

/// Runs every damaged version of a file on its own thread, so that a hang
/// fails the test instead of stopping it, and reports all kinds of failure.
fn survive_all(name: &str, versions: impl Iterator<Item = (String, Vec<u8>)> + Send + 'static) {
    let (send, receive) = mpsc::channel();
    let owned = name.to_owned();
    std::thread::spawn(move || {
        let mut failures = Vec::new();
        for (what, bytes) in versions {
            if send.send(Err(what.clone())).is_err() {
                return;
            }
            let start = Instant::now();
            let result = catch_unwind(AssertUnwindSafe(|| {
                check_survives(&what, &bytes);
                let _ = picture_size(&bytes);
                let _ = decode_picture_to_cover(&bytes, 4, 4, MAX_PIXELS, MAX_PIXELS);
            }));
            if result.is_err() {
                failures.push(format!("{what}: panicked"));
            }
            if start.elapsed() > SLOWEST {
                failures.push(format!("{what}: took {:?}", start.elapsed()));
            }
        }
        let _ = send.send(Ok(failures));
    });
    let mut current = String::from("the start");
    loop {
        match receive.recv_timeout(SLOWEST * 4) {
            Ok(Err(next)) => current = next,
            Ok(Ok(failures)) => {
                let shown = failures
                    .iter()
                    .take(8)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n  ");
                assert!(
                    failures.is_empty(),
                    "{owned}: {} failures\n  {shown}",
                    failures.len()
                );
                return;
            }
            Err(error) => panic!("{owned}: stuck at {current}: {error}"),
        }
    }
}

/// Small files that between them reach most of the decoders' code.
fn corpus() -> Vec<(&'static str, Vec<u8>)> {
    let names = [
        "lossy_17x33.webp",
        "lossy_4_partitions.webp",
        "vp8_segments_lf_deltas.webp",
        "vp8_tiny.webp",
        "alpha_c0_f2.webp",
        "alpha_c1_f1.webp",
        "lossless_fast.webp",
        "lossless_16_colours.webp",
        "lossless_100_colours.webp",
        "animated_lossless.webp",
        "gif_pattern.gif",
        "jpeg_17x9.jpg",
        "jpeg_restart.jpg",
        "jpeg_progressive_420.jpg",
        "jpeg_1x1.jpg",
        "lossy_3x5.png",
        "jpeg_scans_approximation_2x2.jpg",
        "jpeg_scans_luma_apart_2x2.jpg",
        "deflate_level9.png",
        "tiff_jpeg_ycbcr.tif",
    ];
    names
        .into_iter()
        .map(|name| (name, data(name)))
        .chain(built())
        .chain(crate::tiff::small_files())
        .chain(crate::ico::small_files())
        .chain(crate::jxl::small_files())
        .collect()
}

/// Files made here: formats without fixtures, and VP8L with every feature.
fn built() -> Vec<(&'static str, Vec<u8>)> {
    let image = Rgba::from_fn(20, 14, |x, y| {
        [(x * 9) as u8, (y * 11) as u8, (x * y) as u8, 255 - x as u8]
    });
    let mut out = Lossless::new(20, 14);
    let mut pixels = argb_pixels(&image);
    out.subtract_green(&mut pixels);
    out.predictor(&mut pixels, 2, |x, y| (x + y * 5) % 14);
    out.color(&mut pixels, 3, |x, y| [x as i8 * 40, 20, y as i8 * -50]);
    let mut cache = ColorCache::new(3);
    let tokens: Vec<Token> = pixels.iter().map(|&pixel| cache.token(pixel)).collect();
    let meta = Meta {
        prefix_bits: 3,
        groups: vec![0, 1, 2, 2, 1, 0],
    };
    let vp8l = lossless_file(&out.pixels(&tokens, 3, Some(&meta)));

    let mut qoi = b"qoif\0\0\0\x08\0\0\0\x08\x04\0".to_vec();
    qoi.extend([
        0xfe, 1, 2, 3, 0xff, 9, 8, 7, 6, 0x5b, 0x9f, 0x77, 0xc9, 0x05, 0xc0, 0xfe, 9, 9, 9, 0xfa,
    ]);
    qoi.extend([0, 0, 0, 0, 0, 0, 0, 1]);

    let gif = b"GIF89a\x04\0\x04\0\x91\0\0\0\0\0\xff\0\0\0\xff\0\0\0\xff\x21\xff\x0bNETSCAPE2.0\x03\x01\0\0\0\
        \x21\xf9\x04\x0d\x05\0\x02\0\x2c\0\0\0\0\x04\0\x04\0\x40\x02\x05\x84\x0f\xa1\xcb\x5a\0\
        \x21\xf9\x04\x09\x05\0\x02\0\x2c\x01\0\x01\0\x02\0\x02\0\0\x02\x03\x4c\x04\x05\0\x3b"
        .to_vec();

    let rle: Vec<u8> = [
        3, 4, 5, 6, 0, 3, 1, 2, 3, 0, 0, 0, 0, 2, 2, 1, 4, 7, 0, 0, 0, 1,
    ]
    .to_vec();
    let mut bmp =
        b"BM\0\0\0\0\0\0\0\0\x76\0\0\0\x28\0\0\0\x0c\0\0\0\x05\0\0\0\x01\0\x08\0\x01\0\0\0"
            .to_vec();
    bmp.extend((rle.len() as u32).to_le_bytes());
    bmp.extend([0, 0, 0, 0, 0, 0, 0, 0, 16, 0, 0, 0, 0, 0, 0, 0]);
    bmp.extend((0..64).map(|at| at * 3));
    bmp.extend(rle);
    vec![
        ("built vp8l", vp8l),
        ("built qoi", qoi),
        ("built gif", gif),
        ("built bmp", bmp),
        ("built pgm", b"P2\n# c\n4 3\n15\n1 2 3 4 5 6 7 8 9 10 11 12\n".to_vec()),
        ("built pbm", b"P4\n11 2\n\x55\xaa\x0f\xf0".to_vec()),
        (
            "built pam",
            b"P7\nWIDTH 2\nHEIGHT 2\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n0123456789abcdef".to_vec(),
        ),
    ]
}

#[test]
fn truncation_at_every_length() {
    for (name, bytes) in corpus() {
        // Every length of the small files, and the ends of the larger ones.
        let lengths: Vec<usize> = (0..bytes.len())
            .filter(|&at| bytes.len() < 1500 || at < 600 || at + 300 > bytes.len() || at % 37 == 0)
            .collect();
        survive_all(
            name,
            lengths
                .into_iter()
                .map(move |at| (format!("first {at} bytes"), bytes[..at].to_vec())),
        );
    }
}

#[test]
fn flipped_bytes() {
    for (seed, (name, bytes)) in corpus().into_iter().enumerate() {
        let mut random = Random::new(1000 + seed as u64);
        let versions = (0..400).map(move |round| {
            let mut damaged = bytes.clone();
            let mut what = format!("round {round}:");
            for _ in 0..=random.below(4) {
                // Half the damage goes to the headers.
                let reach = if random.below(2) == 0 {
                    damaged.len().min(80)
                } else {
                    damaged.len()
                };
                let at = random.below(reach as u32) as usize;
                damaged[at] = match random.below(4) {
                    0 => 0,
                    1 => 0xff,
                    2 => damaged[at] ^ 1 << random.below(8),
                    _ => random.byte(),
                };
                what += &format!(" [{at}] = {:#04x}", damaged[at]);
            }
            (what, damaged)
        });
        survive_all(name, versions);
    }
}

#[test]
fn random_data_behind_a_good_header() {
    let mut random = Random::new(2000);
    let mut versions = Vec::new();
    for round in 0..300 {
        let garbage: Vec<u8> = (0..400).map(|_| random.byte()).collect();
        let mut vp8l = Lossless::new(1 + random.below(300), 1 + random.below(300))
            .out
            .finish();
        vp8l.extend(&garbage);
        versions.push((format!("vp8l {round}"), lossless_file(&vp8l)));
        let mut vp8 = vec![
            0x10 | (random.below(8) as u8) << 5,
            5,
            0,
            0x9d,
            1,
            0x2a,
            random.byte(),
            0,
            random.byte(),
            0,
        ];
        vp8.extend(&garbage);
        versions.push((format!("vp8 {round}"), webp(&[chunk(b"VP8 ", &vp8)])));
        let mut gif = b"GIF89a\x40\0\x40\0\xf7\0\0".to_vec();
        gif.extend([7; 768]);
        gif.extend([
            0x2c,
            0,
            0,
            0,
            0,
            0x40,
            0,
            0x40,
            0,
            0,
            2 + random.below(7) as u8,
            255,
        ]);
        gif.extend(&garbage[..255]);
        gif.extend([0, 0x3b]);
        versions.push((format!("gif {round}"), gif));
        let mut qoi = b"qoif\0\0\0\x40\0\0\0\x40\x04\0".to_vec();
        qoi.extend(&garbage);
        versions.push((format!("qoi {round}"), qoi));
    }
    survive_all("random data", versions.into_iter());
}

#[test]
fn a_huge_picture_from_a_tiny_file_is_quick() {
    // The declared size alone must not cost time or memory beyond the limit.
    let vp8l = lossless_file(&Lossless::new(16384, 16384).finish(&[]));
    let mut canvas = vec![vp8x(VP8X_ANIMATION, 1 << 24, 255), chunk(b"ANIM", &[0; 6])];
    canvas.push(chunk(b"ANMF", &[0; 40]));
    let gif = b"GIF89a\xff\xff\xff\xff\x80\0\0\0\0\0\xff\xff\xff\x2c\0\0\0\0\xff\xff\xff\xff\0\x02\x01\x2c\0\x3b".to_vec();
    let mut qoi = b"qoif\0\x01\0\0\0\x01\0\0\x04\0".to_vec();
    qoi.extend([0; 8]);
    let mut png =
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\x7f\xff\xff\xff\x7f\xff\xff\xff\x08\x06\0\0\0".to_vec();
    png.extend([0; 12]);
    let bmp = b"BM\0\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\xff\xff\xff\x7f\xff\xff\xff\x7f\x01\0\x18\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0".to_vec();
    let mut jpeg = data("jpeg_1x1.jpg");
    let frame = jpeg
        .windows(2)
        .position(|pair| pair == [0xff, 0xc0])
        .unwrap();
    jpeg[frame + 5..frame + 9].fill(0xff);
    let mut progressive = data("jpeg_progressive_420.jpg");
    let frame = progressive
        .windows(2)
        .position(|pair| pair == [0xff, 0xc2])
        .unwrap();
    progressive[frame + 5..frame + 9].fill(0xff);
    let files = [
        ("bmp", bmp),
        ("jpeg", jpeg),
        ("progressive jpeg", progressive),
        ("netpbm", b"P5 1000000000 1000000000 255 a".to_vec()),
        ("plain netpbm", b"P1 1000000000 1000000000 1".to_vec()),
        (
            "pam",
            b"P7\nWIDTH 1000000\nHEIGHT 1000000\nDEPTH 4000000000\nMAXVAL 65535\nTUPLTYPE RGB\nENDHDR\n".to_vec(),
        ),
        ("tiff", crate::tiff::huge()),
        ("jxl", crate::jxl::huge()),
        ("webp", vp8l),
        ("animated webp", webp(&canvas)),
        ("gif", gif),
        ("qoi", qoi),
        ("png", png),
    ];
    for (name, bytes) in files {
        let start = Instant::now();
        assert!(
            decode_picture(&bytes, MAX_PIXELS).is_err(),
            "{name}: far more than max_pixels"
        );
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "{name}: took {:?}",
            start.elapsed()
        );
    }
}

#[test]
fn many_large_frames_from_a_small_file() {
    // Each tiny frame shows the whole canvas, so the pixels add up fast.
    let mut gif = b"GIF89a\0\x04\0\x04\x80\0\0\0\0\0\xff\xff\xff".to_vec();
    for _ in 0..20_000 {
        gif.extend(b"\x2c\0\0\0\0\x01\0\x01\0\0\x02\x02\x4c\x01\0");
    }
    gif.push(0x3b);
    let start = Instant::now();
    let picture = decode_picture(&gif, MAX_PIXELS).unwrap();
    assert_eq!(
        (picture.frames.len(), picture.loops),
        (1, 0),
        "20000 frames of a megapixel are too many"
    );
    assert!(start.elapsed() < SLOWEST * 2, "took {:?}", start.elapsed());
}
