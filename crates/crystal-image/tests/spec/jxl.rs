//! JPEG XL: ISO/IEC 18181, whose final text is sold and not free.
//!
//! What the free sources settle is cited: the format overview by its authors
//! (references/image/jxl-format-overview.md) and, where the later format kept
//! it, the draft of 2019 (arXiv 1908.03565). All else is measured with the
//! reference implementation, libjxl. `tests/data/generate.py jxl` makes the
//! fixtures with it, each with one coding tool forced on or off, and
//! `tests/data/jxl.txt` lists them. A lossless file must give the picture it
//! was made from, exactly. For any other the expected picture is libjxl's, and
//! `tests/data/crosscheck_jxl.py` confirms it with a second decoder, jxl-oxide:
//! after rounding to 8 bits the two are never more than 2 apart, nor may
//! crystal-image be.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

use crystal_image::{
    Picture, PictureFormat, decode_picture, decode_picture_to_cover, picture_size,
};

use crate::common::*;
use crate::vp8l_writer::BitWriter;

const CLOSE: u8 = 2;

/// The largest fixtures hold a few million bytes of pixels; a debug build
/// decodes them well within this.
const SLOWEST: Duration = Duration::from_secs(20);

/// The lines of jxl.txt: the fixture and what it must show.
fn fixtures() -> Vec<(String, Vec<String>)> {
    String::from_utf8(data("jxl.txt"))
        .unwrap()
        .lines()
        .map(|line| {
            let mut words = line.split(' ').map(str::to_owned);
            (words.next().unwrap(), words.collect())
        })
        .collect()
}

/// The first frame turned as the file asks. Whether the decoder turns it, or
/// leaves that to `Picture::orientation`, is its own choice.
fn shown(picture: &Picture, frame: usize) -> crystal_image::ArgbImage {
    picture.orientation.apply(&picture.frames[frame].image)
}

fn check_fixture(name: &str, words: &[String]) {
    let bytes = data(&format!("{name}.jxl"));
    let start = Instant::now();
    let picture = decode(name, &bytes);
    assert!(
        start.elapsed() < SLOWEST,
        "{name}: took {:?}",
        start.elapsed()
    );
    if let [how, picture_file] = words
        && let Some(tolerance) = match how.as_str() {
            "exact" => Some(0),
            "close" => Some(CLOSE),
            _ => None,
        }
    {
        assert_eq!(
            (picture.frames.len(), picture.loops, picture.is_animated()),
            (1, 0, false),
            "{name}: a still picture"
        );
        assert_eq!(picture.frames[0].delay, Duration::ZERO, "{name}: delay");
        assert_image(
            name,
            &shown(&picture, 0),
            &expected(picture_file),
            tolerance,
        );
        return;
    }
    let loops: u32 = words[0].strip_prefix("loops=").unwrap().parse().unwrap();
    assert_eq!(picture.frames.len(), words.len() - 1, "{name}: frames");
    assert!(picture.is_animated(), "{name}: animated");
    assert_eq!(picture.loops, loops, "{name}: loops");
    for (at, word) in words[1..].iter().enumerate() {
        let name = format!("{name}, frame {at}");
        let (file, delay) = word.split_once(':').unwrap();
        let delay: f64 = delay.parse().unwrap();
        // plan/apps.md: 10 ms or less become 100 ms, for every animation.
        let delay = if delay <= 10.0 { 100.0 } else { delay };
        let got = picture.frames[at].delay.as_secs_f64() * 1000.0;
        assert!((got - delay).abs() <= 1.0, "{name}: {got} ms, not {delay}");
        assert_image(&name, &shown(&picture, at), &expected(file), CLOSE);
    }
}

/// Checks each fixture called `jxl_{group}` or `jxl_{group}_…` and reports all
/// that fail, not the first only.
#[track_caller]
fn check_group(group: &str) {
    let start = format!("jxl_{group}");
    let mut count = 0;
    let mut failures = Vec::new();
    for (name, words) in fixtures() {
        if name != start && !name.starts_with(&format!("{start}_")) {
            continue;
        }
        count += 1;
        if let Err(panic) = catch_unwind(AssertUnwindSafe(|| check_fixture(&name, &words))) {
            let message = panic
                .downcast_ref::<String>()
                .cloned()
                .unwrap_or_else(|| "panicked".to_owned());
            failures.push(message);
        }
    }
    assert!(count > 0, "no fixtures of {group}");
    assert!(
        failures.is_empty(),
        "{group}: {} of {count} fixtures fail:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

macro_rules! groups {
    ($($(#[$about:meta])* $test:ident: $($group:literal)*;)*) => {
        $($(#[$about])* #[test] fn $test() { $(check_group($group);)* })*

        #[test]
        fn every_fixture_has_a_test() {
            let groups = [$($($group),*),*];
            for (name, _) in fixtures() {
                let has = |group: &&str| {
                    name.strip_prefix(&format!("jxl_{group}"))
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with('_'))
                };
                assert_eq!(groups.iter().filter(|group| has(group)).count(), 1, "{name}");
            }
        }
    };
}

groups! {
    /// Modular coding with each predictor alone, 14 (best) and 15 (mixed).
    lossless_predictors: "predictor";
    /// All 42 reversible colour transforms: 7 kinds in 6 channel orders.
    lossless_color_transforms: "transform";
    /// Every effort of the encoder, which add decision trees, run lengths, ANS
    /// or prefix codes, palettes and the weighted predictor. 1 has its own path.
    lossless_efforts: "effort";
    /// Trees, previous channels, squeeze, palettes and lossy (delta) palettes.
    lossless_tools: "modular_no" "modular_all" "modular_previous" "modular_squeeze"
        "modular_palette" "modular_fast";
    delta_palettes: "modular_delta";
    /// Groups of 128 to 1024 pixels, in other orders, more than 2048 wide or tall.
    lossless_groups: "groups";
    /// The draft's A.4.2: ratios, multiples of 8, and sizes written out.
    sizes: "size";
    /// 1 to 16 bits, grey, alpha, and floating point.
    samples: "samples";
    premultiplied_alpha: "premultiplied";
    /// Depth, masks, thermal: not shown. Spot colours: shown.
    extra_channels: "extra";
    alpha_of_a_lower_resolution: "alpha";
    distances: "distance";
    lossy_efforts: "lossy_effort";
    /// Transforms from 8 x 8 parts to 256 x 256.
    lossy_blocks: "blocks";
    edge_preserving_filter: "edge";
    gaborish: "gaborish";
    /// The noise is part of the picture: its generator and seeds are specified.
    noise: "noise";
    dots_and_patches: "dots" "patches" "splines";
    preview: "preview";
    /// Frames of 1/2, 1/4 and 1/8 size, enlarged with usual and other weights.
    resampled: "resampled";
    /// Passes, and frames that hold the DC of another.
    progressive: "progressive";
    lossy_groups: "lossy_groups" "lossy_wide";
    lossy_faster_decoding: "lossy_fast";
    lossy_alpha: "lossy_alpha" "lossy_exact";
    lossy_modular: "modular_lossy";
    lossy_samples: "lossy_grey" "lossy_16" "lossy_float";
    /// JPEG coefficients: YCbCr with each chroma sampling, grey, and RGB.
    from_jpeg: "from";
    orientations: "orientation";
    /// Converted to sRGB, which is what crystal-image's pixels are.
    color_encodings: "color" "nits";
    /// Zero-duration frames are layers of one picture: each blend mode, inside
    /// the canvas and over its edges.
    layers: "layers";
    animations: "animation";
}

/// The codestream's first bytes: SizeHeader (draft A.4.2.2), then nothing but
/// "all default" metadata.
fn header(write: impl FnOnce(&mut BitWriter)) -> Vec<u8> {
    let mut bits = BitWriter::default();
    write(&mut bits);
    bits.put(1, 1);
    bits.put(1, 1);
    let mut file = vec![0xff, 0x0a];
    file.extend(bits.finish());
    // "Once at least 94 bits of the codestream are accessible".
    file.resize(16, 0);
    file
}

/// U32(Bits(9), Bits(13), Bits(18), Bits(30)) of `side - 1`.
fn put_side(bits: &mut BitWriter, side: u32, selector: u32) {
    bits.put(selector, 2);
    bits.put(side - 1, [9, 13, 18, 30][selector as usize]);
}

#[test]
fn declared_sizes() {
    let wide = |ratio: u32, height: u64| {
        let (over, under) =
            [(1, 1), (12, 10), (4, 3), (3, 2), (16, 9), (5, 4), (2, 1)][ratio as usize - 1];
        u32::try_from(height * over / under).unwrap()
    };
    for eighths in 1..=32 {
        for ratio in 1..=7 {
            let file = header(|bits| {
                bits.put(1, 1);
                bits.put(eighths - 1, 5);
                bits.put(ratio, 3);
            });
            let height = eighths * 8;
            let want = (wide(ratio, height.into()), height);
            assert_eq!(
                picture_size(&file),
                Some(want),
                "{eighths} x 8, ratio {ratio}"
            );
        }
        let file = header(|bits| {
            bits.put(1, 1);
            bits.put(eighths - 1, 5);
            bits.put(0, 3);
            bits.put(32 - eighths, 5);
        });
        let want = ((33 - eighths) * 8, eighths * 8);
        assert_eq!(picture_size(&file), Some(want));
    }
    // Any selector may hold any number that fits.
    let sides = [
        (1, 0),
        (1, 3),
        (512, 0),
        (513, 1),
        (8192, 1),
        (8193, 2),
        (65_535, 2),
        (262_144, 2),
        (300_000, 3),
    ];
    for (height, first) in sides {
        for (width, second) in sides {
            let file = header(|bits| {
                bits.put(0, 1);
                put_side(bits, height, first);
                bits.put(0, 3);
                put_side(bits, width, second);
            });
            assert_eq!(picture_size(&file), Some((width, height)));
        }
        for ratio in 1..=7 {
            let file = header(|bits| {
                bits.put(0, 1);
                put_side(bits, height, first);
                bits.put(ratio, 3);
            });
            let want = (wide(ratio, height.into()), height);
            if want.0 > 0 {
                assert_eq!(picture_size(&file), Some(want), "{height}, ratio {ratio}");
            }
        }
    }
}

#[test]
fn sizes_of_whole_files() {
    for (name, words) in fixtures() {
        let picture = expected(words[1].split(':').next().unwrap());
        // `picture_size` gives the size before any turn.
        let turned = [
            "jxl_orientation_5",
            "jxl_orientation_6",
            "jxl_orientation_7",
            "jxl_orientation_8",
            "jxl_animation_turned",
        ]
        .iter()
        .any(|start| name.starts_with(start));
        let size = if turned {
            (picture.height, picture.width)
        } else {
            (picture.width, picture.height)
        };
        assert_eq!(
            picture_size(&data(&format!("{name}.jxl"))),
            Some(size),
            "{name}"
        );
    }
}

/// A box of the container (ISO/IEC 14496-12, 4.2).
fn jxl_box(kind: &[u8; 4], content: &[u8]) -> Vec<u8> {
    let size = u32::try_from(content.len() + 8).unwrap();
    [&size.to_be_bytes(), &kind[..], content].concat()
}

/// The two boxes every container starts with, then `boxes`.
fn container(boxes: &[Vec<u8>]) -> Vec<u8> {
    let mut file = jxl_box(b"JXL ", b"\r\n\x87\n");
    file.extend(jxl_box(b"ftyp", b"jxl \0\0\0\0jxl "));
    file.extend(boxes.concat());
    file
}

/// `jxlp` boxes: a number, whose highest bit marks the last, and a part.
fn parts(codestream: &[u8], cuts: &[usize]) -> Vec<Vec<u8>> {
    let ends = cuts.iter().copied().chain([codestream.len()]);
    let mut from = 0;
    ends.enumerate()
        .map(|(at, end)| {
            let number = at as u32 | if at == cuts.len() { 1 << 31 } else { 0 };
            let part = [&number.to_be_bytes(), &codestream[from..end]].concat();
            from = end;
            jxl_box(b"jxlp", &part)
        })
        .collect()
}

/// Two small bare codestreams with their pictures, one lossless, one lossy.
fn bare() -> Vec<(&'static str, Vec<u8>, Rgba, u8)> {
    let list: BTreeMap<_, _> = fixtures().into_iter().collect();
    [("jxl_effort_3", 0), ("jxl_distance_1", CLOSE)]
        .into_iter()
        .map(|(name, tolerance)| {
            let file = data(&format!("{name}.jxl"));
            assert_eq!(file[..2], [0xff, 0x0a], "{name}: a bare codestream");
            (name, file, expected(&list[name][1]), tolerance)
        })
        .collect()
}

/// An Exif box: four bytes of offset, then TIFF saying orientation 6.
fn exif_box() -> Vec<u8> {
    let mut content = b"\0\0\0\0II*\0\x08\0\0\0\x01\0".to_vec();
    content.extend(b"\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0");
    jxl_box(b"Exif", &content)
}

#[test]
fn containers() {
    for (name, stream, want, tolerance) in bare() {
        let whole = jxl_box(b"jxlc", &stream);
        let text = jxl_box(b"xml ", b"<x/>");
        let mut open = whole.clone();
        open[..4].fill(0);
        let mut long = 1u32.to_be_bytes().to_vec();
        long.extend(b"jxlc");
        long.extend((stream.len() as u64 + 16).to_be_bytes());
        long.extend(&stream);
        let mut parted = parts(&stream, &[2, 50]);
        parted.insert(1, text.clone());
        parted.insert(1, exif_box());
        let every_9: Vec<usize> = (9..stream.len()).step_by(9).collect();
        let kinds = [
            ("plain", container(std::slice::from_ref(&whole))),
            (
                "level",
                container(&[jxl_box(b"jxll", &[10]), whole.clone()]),
            ),
            ("text first", container(&[text.clone(), whole.clone()])),
            ("text last", container(&[whole.clone(), text.clone()])),
            // "the information in the codestream takes precedence"
            ("exif", container(&[exif_box(), whole.clone()])),
            (
                "unknown",
                container(&[
                    jxl_box(b"abcd", &[7; 300]),
                    whole.clone(),
                    jxl_box(b"efgh", &[]),
                ]),
            ),
            // Brotli data nobody has to read (RFC 7932 has no such stream).
            (
                "compressed text",
                container(&[jxl_box(b"brob", b"xml \xff\xff\xff"), whole.clone()]),
            ),
            (
                "no jpeg to rebuild",
                container(&[jxl_box(b"jbrd", &[0xff; 9]), whole.clone()]),
            ),
            // 14496-12, 4.2: size 0 reaches to the end, 1 has 64 bits more.
            ("open end", container(&[text.clone(), open])),
            ("long size", container(&[long, text.clone()])),
            ("one part", container(&parts(&stream, &[]))),
            ("parts", container(&parted)),
            ("empty part", container(&parts(&stream, &[0, 0, 11, 11]))),
            ("many parts", container(&parts(&stream, &every_9))),
        ];
        for (kind, file) in kinds {
            let name = format!("jxl container {kind} {name}");
            assert_eq!(
                PictureFormat::sniff(&file[..file.len().min(512)], None),
                Some(PictureFormat::JpegXl),
                "{name}"
            );
            check_still_within(&name, &file, &want, tolerance);
            if kind != "unknown" {
                assert_eq!(
                    picture_size(&file),
                    Some((want.width, want.height)),
                    "{name}"
                );
            }
        }
    }
}

#[test]
fn containers_without_a_picture() {
    check_refused("no boxes", &container(&[]));
    check_refused("text only", &container(&[jxl_box(b"xml ", b"<x/>")]));
    check_refused("empty codestream", &container(&[jxl_box(b"jxlc", &[])]));
    check_refused(
        "no codestream in it",
        &container(&[jxl_box(b"jxlc", &[0; 40])]),
    );
    check_refused("signature only", &[0xff, 0x0a]);
    let (_, stream, ..) = bare().swap_remove(0);
    let mut late = parts(&stream, &[40, 200]);
    late.remove(0);
    check_refused("first part missing", &container(&late));
}

#[test]
fn damaged_containers_survive() {
    let (_, stream, ..) = bare().swap_remove(0);
    let whole = jxl_box(b"jxlc", &stream);
    let mut files = Vec::new();
    for size in [2u32, 7, 8, 9, 0x7fff_ffff, u32::MAX] {
        let mut wrong = whole.clone();
        wrong[..4].copy_from_slice(&size.to_be_bytes());
        files.push(container(&[wrong.clone()]));
        wrong[4..8].copy_from_slice(b"free");
        files.push(container(&[wrong, whole.clone()]));
    }
    for size in [0u64, 15, 16, u64::MAX, u64::MAX - 40] {
        let mut wrong = b"\0\0\0\x01free".to_vec();
        wrong.extend(size.to_be_bytes());
        files.push(container(&[wrong.clone(), whole.clone()]));
        wrong[4..8].copy_from_slice(b"jxlc");
        files.push(container(&[wrong, whole.clone()]));
    }
    let ordered = parts(&stream, &[40, 200]);
    files.push(container(&[
        ordered[1].clone(),
        ordered[0].clone(),
        ordered[2].clone(),
    ]));
    files.push(container(&ordered[..2]));
    files.push(container(&[
        ordered[0].clone(),
        ordered[0].clone(),
        ordered[2].clone(),
    ]));
    files.push(container(&[jxl_box(b"jxlp", &[0, 0]), whole.clone()]));
    files.push(container(&[whole.clone(), whole]));
    for (at, file) in files.iter().enumerate() {
        check_survives(&format!("container {at}"), file);
        let _ = picture_size(file);
    }
}

#[test]
fn junk_after_the_picture() {
    for (name, mut file, want, tolerance) in bare() {
        file.extend([0x55; 40]);
        check_still_within(&format!("jxl junk after {name}"), &file, &want, tolerance);
    }
}

#[test]
fn pixel_limit() {
    for name in [
        "jxl_effort_3",
        "jxl_distance_1",
        "jxl_from_jpeg_2x2",
        "jxl_animation",
    ] {
        let file = data(&format!("{name}.jxl"));
        let (width, height) = picture_size(&file).unwrap();
        let pixels = (width * height) as usize;
        assert!(
            decode_picture(&file, pixels - 1).is_err(),
            "{name}: one pixel too many"
        );
        let picture = decode_picture(&file, pixels)
            .unwrap_or_else(|error| panic!("{name}: just within the limit: {error}"));
        assert_eq!(picture.frames[0].image.pixels.len(), pixels, "{name}");
    }
}

#[test]
fn many_large_frames_from_a_small_file() {
    // 400 frames of a megapixel in a few kilobytes. How many are kept is the
    // decoder's choice, but not all: MAX_PIXELS is four megapixels.
    let start = Instant::now();
    if let Ok(picture) = decode_picture(&data("jxl_other_many_frames.jxl"), MAX_PIXELS) {
        assert!(
            picture.frames.len() < 100,
            "{} frames",
            picture.frames.len()
        );
    }
    assert!(start.elapsed() < SLOWEST, "took {:?}", start.elapsed());
}

#[test]
fn cmyk_is_refused() {
    // Not by the format, but by this project's plan (plan/apps.md).
    check_refused("cmyk", &data("jxl_other_cmyk.jxl"));
}

#[test]
fn high_dynamic_range() {
    // How to fit PQ and HLG to an sRGB screen is not part of the format. The
    // picture grows brighter to the right in red, whatever the curve.
    for name in [
        "jxl_other_pq",
        "jxl_other_hlg",
        "jxl_other_pq_lossless",
        "jxl_other_hlg_lossless",
    ] {
        let picture = decode(name, &data(&format!("{name}.jxl")));
        let image = picture.image();
        assert_eq!((image.width, image.height), (27, 19), "{name}");
        assert!(
            image.pixels.iter().all(|pixel| pixel >> 24 == 255),
            "{name}: opaque"
        );
        let red = |x: usize| image.pixels[9 * 27 + x] >> 16 & 255;
        assert!(
            red(2) < red(13) && red(13) <= red(26),
            "{name}: {} {} {}",
            red(2),
            red(13),
            red(26)
        );
    }
}

#[test]
fn shrunk_to_cover() {
    // Every format can be a wallpaper. 300 x 270 covers 100 x 90 at a third.
    let name = "jxl_groups_1";
    let list: BTreeMap<_, _> = fixtures().into_iter().collect();
    let whole = expected(&list[name][1]);
    let image = decode_picture_to_cover(
        &data(&format!("{name}.jxl")),
        100,
        90,
        MAX_PIXELS,
        MAX_PIXELS,
    )
    .unwrap();
    let want = Rgba::from_fn(100, 90, |x, y| {
        let sum = |channel: usize| -> u32 {
            (0..9)
                .map(|at| u32::from(whole.at(x * 3 + at % 3, y * 3 + at / 3)[channel]))
                .sum()
        };
        [0, 1, 2, 3].map(|channel| ((sum(channel) + 4) / 9) as u8)
    });
    assert_image("jxl cover", &image, &want, 1);
}

/// Small files for the robustness tests, between them with most coding tools.
pub fn small_files() -> Vec<(&'static str, Vec<u8>)> {
    [
        "jxl_effort_1",
        "jxl_effort_9",
        "jxl_modular_squeeze",
        "jxl_modular_delta_palette",
        "jxl_samples_float_16",
        "jxl_distance_4",
        "jxl_lossy_effort_8",
        "jxl_noise_photon",
        "jxl_patches",
        "jxl_progressive",
        "jxl_progressive_dc_1",
        "jxl_resampled_4",
        "jxl_from_jpeg_2x2",
        "jxl_layers_of_three",
        "jxl_animation_from_references",
        "jxl_color_gamma",
        "jxl_other_cmyk",
    ]
    .into_iter()
    .map(|name| (name, data(&format!("{name}.jxl"))))
    .collect()
}

/// A picture of 2^30 x 2^30 pixels in a few bytes.
pub fn huge() -> Vec<u8> {
    header(|bits| {
        bits.put(0, 1);
        put_side(bits, 1 << 30, 3);
        bits.put(1, 3);
    })
}
