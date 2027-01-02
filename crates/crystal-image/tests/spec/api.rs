//! What the public functions promise beyond any one format.

use std::fs;
use std::path::Path;
use std::time::Duration;

use crystal_image::{
    Orientation, PictureFormat, decode_picture, decode_picture_to_cover, decode_png, encode_png,
    frame_delay, open_png, picture_size,
};

use crate::common::*;
use crate::vp8l_writer::{lossless_file, plain_lossless};

#[test]
fn sniffing_by_content() {
    // Each format's own signature: PNG 5.2, T.81 B.2.1, "BM", RFC 9649 2.4,
    // GIF89a section 17, QOI header, and for JPEG XL the bare codestream
    // (ff 0a) and the container's signature box.
    let sniff = |head: &[u8]| PictureFormat::sniff(head, None);
    assert!(matches!(
        sniff(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"),
        Some(PictureFormat::Png)
    ));
    assert!(matches!(
        sniff(b"\xff\xd8\xff\xe0\0\x10JFIF\0"),
        Some(PictureFormat::Jpeg)
    ));
    assert!(matches!(
        sniff(&[b"BM".as_slice(), &[0; 30]].concat()),
        Some(PictureFormat::Bmp)
    ));
    assert!(matches!(
        sniff(b"RIFF\x10\0\0\0WEBPVP8 "),
        Some(PictureFormat::WebP)
    ));
    assert!(matches!(
        sniff(b"GIF87a\x01\0\x01\0\0\0\0"),
        Some(PictureFormat::Gif)
    ));
    assert!(matches!(
        sniff(b"GIF89a\x01\0\x01\0\0\0\0"),
        Some(PictureFormat::Gif)
    ));
    assert!(matches!(
        sniff(b"qoif\0\0\0\x01\0\0\0\x01\x04\0"),
        Some(PictureFormat::Qoi)
    ));
    assert!(matches!(
        sniff(b"\xff\x0a\0\0\0\0\0\0\0\0\0\0"),
        Some(PictureFormat::JpegXl)
    ));
    assert!(matches!(
        sniff(b"\0\0\0\x0cJXL \r\n\x87\n\0\0\0\x14ftypjxl "),
        Some(PictureFormat::JpegXl)
    ));
    // SVG: the root element, after whatever XML allows before it.
    for text in [
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>",
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<svg/>",
        "\u{feff}<?xml version=\"1.0\"?>\n<!-- a drawing -->\n<svg width=\"1\"/>",
        "<!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"x\">\n\n  <svg\n  id=\"a\"/>",
    ] {
        assert!(
            matches!(sniff(text.as_bytes()), Some(PictureFormat::Svg)),
            "{text}"
        );
    }
    // Compressed, by the name only: gzip holds anything.
    let gzip = b"\x1f\x8b\x08\0\0\0\0\0\0\x03";
    let named = |name| PictureFormat::sniff(gzip, Some(name));
    assert!(matches!(named("svgz"), Some(PictureFormat::Svg)));
    assert!(named("gz").is_none());
    assert!(sniff(gzip).is_none());
    // TIFF section 2, ICONDIR, and Netpbm's seven magic numbers.
    for head in [b"II\x2a\0\x08\0\0\0", b"MM\0\x2a\0\0\0\x08"] {
        assert!(matches!(sniff(head), Some(PictureFormat::Tiff)));
    }
    for kind in [1, 2] {
        let mut head = vec![0, 0, kind, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0];
        head.extend([0x68, 4, 0, 0, 22, 0, 0, 0]);
        assert!(matches!(sniff(&head), Some(PictureFormat::Ico)), "{kind}");
    }
    for digit in 1..=7 {
        let head = format!("P{digit}\n1 1\n1\n");
        assert!(
            matches!(sniff(head.as_bytes()), Some(PictureFormat::Netpbm)),
            "{head}"
        );
    }
}

#[test]
fn sniffing_other_files() {
    for head in [
        b"".as_slice(),
        b"R",
        b"RIFF\x10\0\0\0WAVEfmt ",
        b"%PDF-1.7\n",
        b"\x7fELF\x02\x01\x01\0",
        b"plain text\n",
    ] {
        assert!(PictureFormat::sniff(head, None).is_none(), "{head:?}");
    }
    // The content decides, not a wrong name.
    let png = PictureFormat::sniff(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", Some("jpg"));
    assert!(matches!(png, Some(PictureFormat::Png)));
}

#[test]
fn sniffing_agrees_with_every_fixture() {
    let directory = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/data");
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        let Some(extension) = path.extension().and_then(|extension| extension.to_str()) else {
            continue;
        };
        if !["png", "jpg", "gif", "webp", "tif"].contains(&extension) {
            continue;
        }
        if path.to_string_lossy().contains("jpeg_no_") {
            continue; // refused on purpose, see spec/jpeg_kinds.rs
        }
        let bytes = fs::read(&path).unwrap();
        let format = PictureFormat::sniff(&bytes, None);
        let right = match extension {
            "png" => matches!(format, Some(PictureFormat::Png)),
            "jpg" => matches!(format, Some(PictureFormat::Jpeg)),
            "gif" => matches!(format, Some(PictureFormat::Gif)),
            "tif" => matches!(format, Some(PictureFormat::Tiff)),
            _ => matches!(format, Some(PictureFormat::WebP)),
        };
        assert!(right, "{}", path.display());
        // The declared size is the size of what comes out.
        let picture = decode(&path.display().to_string(), &bytes);
        let size = (picture.image().width, picture.image().height);
        assert_eq!(picture_size(&bytes), Some(size), "{}", path.display());
    }
}

/// Where the pixel shown at `(x, y)` is stored, by the definitions of Exif tag
/// 0x0112 and TIFF 6.0 section 8, Orientation: which visual sides the 0th row
/// and the 0th column are.
fn stored_at(value: u8, x: u32, y: u32, (width, height): (u32, u32)) -> (u32, u32) {
    match value {
        1 => (x, y),                          // top, left
        2 => (width - 1 - x, y),              // top, right
        3 => (width - 1 - x, height - 1 - y), // bottom, right
        4 => (x, height - 1 - y),             // bottom, left
        5 => (y, x),                          // left, top
        6 => (y, height - 1 - x),             // right, top
        7 => (width - 1 - y, height - 1 - x), // right, bottom
        _ => (width - 1 - y, x),              // left, bottom
    }
}

fn shown(value: u8, image: &Rgba) -> Rgba {
    let (width, height) = if value >= 5 {
        (image.height, image.width)
    } else {
        (image.width, image.height)
    };
    Rgba::from_fn(width, height, |x, y| {
        let (x, y) = stored_at(value, x, y, (image.width, image.height));
        image.at(x, y)
    })
}

#[test]
fn orientations() {
    // "a mirror across the vertical axis (applied first), then quarter_turns
    // clockwise"
    let expected = [
        (1, 0, false),
        (2, 0, true),
        (3, 2, false),
        (4, 2, true),
        (5, 3, true),
        (6, 1, false),
        (7, 1, true),
        (8, 3, false),
    ];
    let image = noise(5, 3, 130);
    let stored = decode("stored", &lossless_file(&plain_lossless(&image)));
    for (value, turns, mirrored) in expected {
        let orientation = Orientation::from_exif(value);
        assert_eq!(
            (orientation.quarter_turns, orientation.mirrored),
            (turns, mirrored),
            "{value}"
        );
        let want = shown(value, &image);
        let name = format!("orientation {value}");
        assert_image(&name, &orientation.apply(stored.image()), &want, 0);
        assert_eq!(orientation.size(5, 3), (want.width, want.height), "{name}");
        assert_eq!(orientation.swaps_axes(), value >= 5, "{name}");

        // One more turn of what is shown: 6 is a turn clockwise, 8 the other way.
        let turned = orientation.rotated_clockwise().apply(stored.image());
        assert_image(&name, &turned, &shown(6, &want), 0);
        let turned = orientation.rotated_counterclockwise().apply(stored.image());
        assert_image(&name, &turned, &shown(8, &want), 0);
    }
    for reserved in [0, 9, 255] {
        let orientation = Orientation::from_exif(reserved);
        assert_eq!(
            (orientation.quarter_turns, orientation.mirrored),
            (0, false)
        );
    }
}

#[test]
fn small_functions() {
    // "10 ms or less ... plays at 100 ms."
    for (given, shown) in [
        (0, 100),
        (1, 100),
        (10, 100),
        (11, 11),
        (20, 20),
        (65_535, 65_535),
    ] {
        assert_eq!(frame_delay(given), Duration::from_millis(shown));
    }
    for alpha in 0..=255 {
        for color in 0..=255 {
            let pixel = [color, 255 - color, color ^ 0x55, alpha];
            let [r, g, b, a] = pixel;
            assert_eq!(crystal_image::premultiply(r, g, b, a), premultiply(pixel));
        }
    }
    let path = Path::new("/a/Photo.TIFF");
    assert!(PictureFormat::has_extension(
        path,
        PictureFormat::EXTENSIONS
    ));
    assert!(PictureFormat::has_extension(
        path,
        PictureFormat::OPAL_EXTENSIONS
    ));
    for other in ["/a/tiff", "/a/photo.tiff.txt", "/a/photo", "/png"] {
        let other = Path::new(other);
        assert!(!PictureFormat::has_extension(
            other,
            PictureFormat::EXTENSIONS
        ));
    }
    for extension in [
        "png", "jpg", "jpeg", "gif", "webp", "bmp", "qoi", "tif", "tiff", "ico", "ppm", "pgm",
        "pbm", "pam",
    ] {
        assert!(
            PictureFormat::EXTENSIONS.contains(&extension),
            "{extension}"
        );
    }
}

#[test]
fn transparent_pixels_are_zero() {
    // The contract: a pixel with no alpha is 0, whatever colour the file has.
    let image = Rgba::filled(3, 3, [255, 1, 128, 0]);
    let picture = decode("zero alpha", &lossless_file(&plain_lossless(&image)));
    assert!(picture.image().pixels.iter().all(|&pixel| pixel == 0));
}

#[test]
fn premultiplying_rounds_to_nearest() {
    // All colours under all alphas: 256x256 is every pair.
    let image = Rgba::from_fn(256, 256, |x, y| {
        [x as u8, 255 - x as u8, (x ^ 0x55) as u8, y as u8]
    });
    check_still(
        "premultiplying",
        &lossless_file(&plain_lossless(&image)),
        &image,
    );
}

#[test]
fn limit_on_pixels() {
    let bytes = data("lossy_50x7.webp");
    assert!(decode_picture(&bytes, 350).is_ok());
    assert!(decode_picture(&bytes, 349).is_err());
    let bytes = data("jpeg_444.jpg");
    assert!(decode_picture(&bytes, 75 * 61).is_ok());
    assert!(decode_picture(&bytes, 75 * 61 - 1).is_err());
}

#[test]
fn covering_an_area() {
    // One smooth picture in several formats: the result covers the area asked
    // for, is no larger than the source, and keeps the proportions.
    for name in [
        "lossless_smooth.webp",
        "jpeg_420.jpg",
        "jpeg_progressive_444.jpg",
        "lossy_q100.webp",
        "lossless_smooth.png",
    ] {
        let bytes = data(name);
        let (width, height) = picture_size(&bytes).unwrap();
        for (cover_width, cover_height) in [(16, 16), (30, 9), (5, 28), (width, height), (1, 1)] {
            let image =
                decode_picture_to_cover(&bytes, cover_width, cover_height, MAX_PIXELS, MAX_PIXELS)
                    .unwrap_or_else(|error| {
                        panic!("{name} to cover {cover_width}x{cover_height}: {error}")
                    });
            let what = format!(
                "{name} to cover {cover_width}x{cover_height}: {}x{}",
                image.width, image.height
            );
            assert_eq!(
                image.pixels.len(),
                (image.width * image.height) as usize,
                "{what}"
            );
            assert!(
                image.width >= cover_width && image.height >= cover_height,
                "{what}"
            );
            assert!(image.width <= width && image.height <= height, "{what}");
            // Within one pixel of the source's proportions on either side.
            let skew = (i64::from(image.width) * i64::from(height)
                - i64::from(image.height) * i64::from(width))
            .abs();
            assert!(skew <= i64::from(width.max(height)), "{what}");
        }
    }
}

/// The average of every `factor` x `factor` box, of premultiplied pixels: the
/// colour of a clear pixel must not show through.
fn box_averaged(image: &Rgba, factor: u32) -> Vec<[f64; 4]> {
    let (width, height) = (image.width / factor, image.height / factor);
    (0..width * height)
        .map(|at| {
            let (left, top) = (at % width * factor, at / width * factor);
            let mut sums = [0.0; 4];
            for (x, y) in (0..factor).flat_map(|x| (0..factor).map(move |y| (left + x, top + y))) {
                let pixel = premultiply(image.at(x, y)).to_be_bytes();
                (0..4).for_each(|c| sums[c] += f64::from(pixel[c]));
            }
            sums.map(|sum| sum / f64::from(factor * factor))
        })
        .collect()
}

#[test]
fn covering_by_whole_factors() {
    // "shrunk by a whole factor (box-averaged) to the smallest size that still
    // covers cover_width x cover_height, and to at most max_pixels"
    let image = noise(64, 48, 131);
    let mut opaque = image.clone();
    opaque.pixels.iter_mut().for_each(|pixel| pixel[3] = 255);
    let argb: Vec<u32> = image
        .pixels
        .iter()
        .map(|&pixel| premultiply(pixel))
        .collect();
    let solid: Vec<u32> = opaque
        .pixels
        .iter()
        .map(|&pixel| premultiply(pixel))
        .collect();
    let files = [
        ("webp", lossless_file(&plain_lossless(&image)), &image),
        ("png with alpha", encode_png(64, 48, &argb).unwrap(), &image),
        ("png", encode_png(64, 48, &solid).unwrap(), &opaque),
    ];
    for (name, bytes, image) in &files {
        for (cover, max_pixels, factor) in [
            ((64, 48), MAX_PIXELS, 1),
            ((1000, 1000), MAX_PIXELS, 1),
            ((33, 1), MAX_PIXELS, 1),
            ((1, 25), MAX_PIXELS, 1),
            ((32, 24), MAX_PIXELS, 2),
            ((32, 13), MAX_PIXELS, 2),
            ((16, 12), MAX_PIXELS, 4),
            ((13, 12), MAX_PIXELS, 4),
            ((8, 6), MAX_PIXELS, 8),
            ((4, 3), MAX_PIXELS, 16),
            // The limit wins over covering.
            ((64, 48), 32 * 24, 2),
            ((64, 48), 16 * 12, 4),
        ] {
            let what = format!("{name} to cover {cover:?} within {max_pixels}");
            let small = decode_picture_to_cover(bytes, cover.0, cover.1, max_pixels, MAX_PIXELS)
                .unwrap_or_else(|error| panic!("{what}: {error}"));
            assert_eq!(
                (small.width, small.height),
                (64 / factor, 48 / factor),
                "{what}"
            );
            for (at, (got, want)) in small
                .pixels
                .iter()
                .zip(box_averaged(image, factor))
                .enumerate()
            {
                let near = got
                    .to_be_bytes()
                    .iter()
                    .zip(want)
                    .all(|(&got, want)| (f64::from(got) - want).abs() <= 1.0);
                assert!(near, "{what}: pixel {at}: expected {want:?}, got {got:08x}");
            }
        }
    }
}

#[test]
fn covering_when_the_factor_leaves_a_rest() {
    // 100 x 75 to cover 30 x 20 is a third: 33.3 by 25. A cut-off rest or a
    // narrower last box are both sensible.
    let image = noise(100, 75, 132);
    let bytes = lossless_file(&plain_lossless(&image));
    for (cover, factor) in [((30, 20), 3), ((15, 2), 6), ((20, 15), 5), ((50, 1), 2)] {
        let small =
            decode_picture_to_cover(&bytes, cover.0, cover.1, MAX_PIXELS, MAX_PIXELS).unwrap();
        for (got, whole) in [(small.width, 100u32), (small.height, 75)] {
            assert!(
                got == whole / factor || got == whole.div_ceil(factor),
                "{cover:?}: {}x{}",
                small.width,
                small.height
            );
        }
    }
}

#[test]
fn covering_applies_the_orientation() {
    // Of a photo and of a TIFF. The area to cover is the one on screen.
    let image = Rgba::from_fn(64, 32, |x, y| {
        [(x / 8 * 30) as u8, (y / 8 * 80) as u8, 90, 255]
    });
    for value in 1..=8 {
        let bytes = crate::tiff::oriented(&image, u16::from(value));
        let turned = shown(value, &image);
        for factor in [1, 2, 4] {
            let (width, height) = (turned.width / factor, turned.height / factor);
            let small =
                decode_picture_to_cover(&bytes, width, height, MAX_PIXELS, MAX_PIXELS).unwrap();
            let want = Rgba::from_fn(width, height, |x, y| turned.at(x * factor, y * factor));
            assert_image(
                &format!("tiff {value} covering 1/{factor}"),
                &small,
                &want,
                0,
            );
        }
    }
    let photo = decode_picture_to_cover(
        &data("jpeg_exif_orientation6.jpg"),
        16,
        24,
        MAX_PIXELS,
        MAX_PIXELS,
    )
    .unwrap();
    assert_eq!((photo.width, photo.height), (16, 24));
    let want = shown(6, &expected("jpeg_exif_orientation6.png"));
    assert_image("photo on its side", &photo, &want, 10);
}

#[test]
fn covering_takes_the_first_frame() {
    let frames = decode("frames", &data("animated_lossless.webp"));
    let first = frames.image();
    let whole = decode_picture_to_cover(
        &data("animated_lossless.webp"),
        first.width,
        first.height,
        MAX_PIXELS,
        MAX_PIXELS,
    )
    .unwrap();
    assert_eq!(whole.pixels, first.pixels);
}

#[test]
fn reading_and_writing_png_files() {
    let image = noise(9, 7, 133);
    let mut pixels: Vec<u32> = image
        .pixels
        .iter()
        .map(|&pixel| premultiply(pixel))
        .collect();
    let color_type = |bytes: &[u8]| bytes[25];
    let bytes = encode_png(9, 7, &pixels).unwrap();
    assert_eq!(color_type(&bytes), 6, "RGBA");
    // "RGB when every pixel is opaque"
    pixels.iter_mut().for_each(|pixel| *pixel |= 0xff00_0000);
    let bytes = encode_png(9, 7, &pixels).unwrap();
    assert_eq!(color_type(&bytes), 2, "RGB");
    let path = std::env::temp_dir().join(format!("crystal-image-{}.png", std::process::id()));
    fs::write(&path, &bytes).unwrap();
    let opened = open_png(&path).map(|image| image.pixels);
    fs::remove_file(&path).unwrap();
    assert_eq!(opened.unwrap(), pixels);
    assert!(open_png(&path).is_err(), "no file");

    // Sizes that do not go with the pixels, and nothing at all.
    for (width, height, count) in [
        (9, 7, 62),
        (9, 7, 64),
        (0, 0, 0),
        (0, 5, 0),
        (u32::MAX, u32::MAX, 1),
    ] {
        assert!(
            encode_png(width, height, &vec![0; count]).is_err(),
            "{width}x{height} of {count} pixels"
        );
    }
    // "an animated one is refused"
    let still = decode_png(&data("lossy_3x5.png")[..]).unwrap();
    assert_eq!((still.width, still.height), (3, 5));
    assert!(decode_png(&crate::png_apng::two_frames()[..]).is_err());
    assert!(decode_png(&data("jpeg_1x1.jpg")[..]).is_err());
}

#[test]
fn covering_keeps_flat_colours_and_limits_the_source() {
    let image = Rgba::filled(64, 48, [10, 200, 90, 255]);
    let bytes = lossless_file(&plain_lossless(&image));
    let small = decode_picture_to_cover(&bytes, 8, 6, MAX_PIXELS, MAX_PIXELS).unwrap();
    assert!(
        small
            .pixels
            .iter()
            .all(|&pixel| pixel == premultiply([10, 200, 90, 255]))
    );
    assert!(
        decode_picture_to_cover(&bytes, 8, 6, MAX_PIXELS, 64 * 48 - 1).is_err(),
        "source over its limit"
    );
}
