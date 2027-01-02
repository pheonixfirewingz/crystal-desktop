//! Corners that the other files, which follow each specification from front to
//! back, leave out: every public function with every format, headers with
//! fields that contradict each other, and files that end at each boundary.

use std::path::Path;

use crystal_image::{
    PictureFormat, decode_icon, decode_icon_resource, decode_jpeg_reduced, decode_picture,
    decode_picture_to_cover, decode_png, encode_png, jpeg_size, picture_size, svg_size,
};

use crate::common::*;
use crate::deflate::packed;
use crate::png_apng::{GREY, GREY_ALPHA, PALETTE, RGB, RGBA, adler, ihdr, png, png_chunk, zlib};
use crate::vp8l_writer::{lossless_file, plain_lossless};

const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10"><rect width="20" height="10" fill="#0af"/></svg>"##;

type FormatSample = (PictureFormat, Vec<u8>, (u32, u32), &'static [&'static str]);

/// One plain picture of each format, with its size and usual endings.
fn one_of_each() -> Vec<FormatSample> {
    let file = |name: &str| {
        let bytes = data(name);
        let image = decode(name, &bytes);
        (bytes, (image.image().width, image.image().height))
    };
    let flat = Rgba::filled(20, 10, [0, 170, 255, 255]);
    let mut bmp = b"BM\0\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0".to_vec();
    bmp.extend([20, 0, 0, 0, 10, 0, 0, 0, 1, 0, 24, 0]);
    bmp.extend([0; 24]);
    bmp.extend([255, 170, 0].repeat(200));
    let mut qoi = b"qoif\0\0\0\x14\0\0\0\x0a\x04\0\xff\0\xaa\xff\xff".to_vec();
    qoi.extend([0xfd, 0xfd, 0xfd, 0xc0 | 12]); // runs of 62, 62, 62 and 13
    qoi.extend([0, 0, 0, 0, 0, 0, 0, 1]);
    let ppm = [b"P6 20 10 255\n".to_vec(), [0, 170, 255].repeat(200)].concat();
    let whole = png_file(&flat);
    let mut ico = vec![0, 0, 1, 0, 1, 0, 20, 10, 0, 0, 1, 0, 32, 0];
    ico.extend((whole.len() as u32).to_le_bytes());
    ico.extend(22u32.to_le_bytes());
    ico.extend(&whole);
    let (jpeg, jpeg_size) = file("jpeg_17x9.jpg");
    let (gif, gif_size) = file("gif_pattern.gif");
    let (jxl, jxl_size) = file("jxl_size_7x5.jxl");
    let flat_size = (20, 10);
    vec![
        (PictureFormat::Png, whole, flat_size, &["png"]),
        (PictureFormat::Jpeg, jpeg, jpeg_size, &["jpg", "jpeg"]),
        (PictureFormat::Bmp, bmp, flat_size, &["bmp"]),
        (
            PictureFormat::WebP,
            lossless_file(&plain_lossless(&flat)),
            flat_size,
            &["webp"],
        ),
        (PictureFormat::Gif, gif, gif_size, &["gif"]),
        (PictureFormat::Qoi, qoi, flat_size, &["qoi"]),
        (
            PictureFormat::Tiff,
            crate::tiff::oriented(&flat, 1),
            flat_size,
            &["tif", "tiff"],
        ),
        (PictureFormat::Ico, ico, flat_size, &["ico"]),
        (
            PictureFormat::Netpbm,
            ppm,
            flat_size,
            &["ppm", "pnm", "pgm", "pbm", "pam"],
        ),
        (PictureFormat::JpegXl, jxl, jxl_size, &["jxl"]),
        (PictureFormat::Svg, SVG.to_vec(), flat_size, &["svg"]),
    ]
}

/// Any picture as an RGBA PNG.
fn png_file(image: &Rgba) -> Vec<u8> {
    let rows: Vec<u8> = image
        .pixels
        .chunks(image.width as usize)
        .flat_map(|row| [vec![0], row.concat()].concat())
        .collect();
    png(&[
        ihdr(image.width, image.height, 8, RGBA, 0),
        png_chunk(b"IDAT", &zlib(&rows)),
    ])
}

#[test]
fn every_function_with_every_format() {
    let mut names = Vec::new();
    for (format, bytes, (width, height), endings) in one_of_each() {
        let name = format.name();
        assert!(!name.is_empty() && !names.contains(&name), "{name}");
        names.push(name);
        let sniffed = PictureFormat::sniff(&bytes[..bytes.len().min(512)], None);
        assert_eq!(sniffed.map(PictureFormat::name), Some(name));
        let extension = format.extension().unwrap();
        assert!(endings.contains(&extension), "{name}: {extension}");
        assert!(PictureFormat::has_extension(
            Path::new(&format!("/a.b/c.{}", extension.to_uppercase())),
            PictureFormat::EXTENSIONS
        ));

        let picture = decode(name, &bytes);
        let whole = picture.image();
        assert_eq!((whole.width, whole.height), (width, height), "{name}");
        assert!(!picture.is_animated(), "{name}");
        // Taken at its own size and larger, the picture is as it is...
        for cover in [(width, height), (1, height), (width, 1)] {
            let same = decode_picture_to_cover(&bytes, cover.0, cover.1, MAX_PIXELS, MAX_PIXELS);
            let same = same.unwrap_or_else(|error| panic!("{name} to cover {cover:?}: {error}"));
            assert_eq!((same.width, same.height), (width, height), "{name}");
            assert_eq!(same.pixels, whole.pixels, "{name} to cover {cover:?}");
        }
        // ...and declares its size before it is read whole.
        assert_eq!(picture_size(&bytes), Some((width, height)), "{name}");
        // Limits: exactly enough, and one too few.
        let count = (width * height) as usize;
        assert!(decode_picture(&bytes, count).is_ok(), "{name}");
        if !matches!(format, PictureFormat::Svg) {
            assert!(decode_picture(&bytes, count - 1).is_err(), "{name}");
        }
        // Reduced to fit max_pixels, whatever is to be covered.
        let small = decode_picture_to_cover(&bytes, width, height, count / 4 + 1, MAX_PIXELS)
            .unwrap_or_else(|error| panic!("{name} within a quarter: {error}"));
        assert!(small.pixels.len() <= count / 4 + 1, "{name}");
        assert_eq!(small.pixels.len(), (small.width * small.height) as usize);
        // Nothing of it, and only its signature.
        for length in [0, 1, 2, 3, 4, 8, 12, 16] {
            let start = &bytes[..length.min(bytes.len())];
            check_survives(name, start);
            let _ = picture_size(start);
            let _ = decode_picture_to_cover(start, 1, 1, MAX_PIXELS, MAX_PIXELS);
            let _ = PictureFormat::sniff(start, Some(extension));
        }
    }
    assert_eq!(names.len(), 11);
    for nothing in [&b""[..], b"hello", b"%PDF-1.7"] {
        assert!(picture_size(nothing).is_none());
        assert!(decode_picture(nothing, MAX_PIXELS).is_err());
        assert!(decode_picture_to_cover(nothing, 1, 1, MAX_PIXELS, MAX_PIXELS).is_err());
        assert!(jpeg_size(nothing).is_none());
        assert!(svg_size(nothing).is_none());
        assert!(decode_png(nothing).is_err());
        assert!(decode_icon(nothing, 16, MAX_PIXELS).is_err());
        assert!(decode_icon_resource(nothing, MAX_PIXELS).is_err());
        assert!(decode_jpeg_reduced(nothing, MAX_PIXELS, 1).is_err());
    }
}

#[test]
fn covering_nothing_or_within_nothing() {
    for (format, bytes, ..) in one_of_each() {
        let name = format.name();
        // An area of no size is covered by anything; a limit of no pixels
        // cannot be kept.
        for cover in [(0, 0), (0, 5), (u32::MAX, u32::MAX)] {
            if let Ok(image) =
                decode_picture_to_cover(&bytes, cover.0, cover.1, MAX_PIXELS, MAX_PIXELS)
            {
                assert!(!image.pixels.is_empty(), "{name}");
                assert_eq!(image.pixels.len(), (image.width * image.height) as usize);
            }
        }
        for limits in [(0, MAX_PIXELS), (MAX_PIXELS, 0), (0, 0)] {
            if let Ok(image) = decode_picture_to_cover(&bytes, 4, 4, limits.0, limits.1) {
                assert!(image.pixels.len() <= limits.0, "{name}: {limits:?}");
            }
        }
        assert!(decode_picture(&bytes, 0).is_err(), "{name}");
    }
}

#[test]
fn covering_with_every_kind_of_png() {
    // Shrinking row by row gives what shrinking the whole picture gives: the
    // average of each box, whatever the samples, filters and order of rows.
    let grey = |x: u32, y: u32| (x * 13 + y * 29) as u8;
    let (width, height) = (24u32, 16);
    let want = |alpha: bool| {
        Rgba::from_fn(width / 4, height / 4, |x, y| {
            let mut sum = 0;
            for (dx, dy) in (0..4).flat_map(|x| (0..4).map(move |y| (x, y))) {
                sum += u32::from(grey(x * 4 + dx, y * 4 + dy));
            }
            let v = ((sum + 8) / 16) as u8;
            [v, v, v, if alpha { 254 } else { 255 }]
        })
    };
    for (color, depth, interlace) in [
        (GREY, 8, 0),
        (GREY, 16, 0),
        (GREY, 8, 1),
        (RGB, 8, 0),
        (RGB, 16, 0),
        (RGB, 8, 1),
        (PALETTE, 8, 0),
        (PALETTE, 8, 1),
        (GREY_ALPHA, 8, 0),
        (RGBA, 8, 0),
    ] {
        let pixel = |x: u32, y: u32| -> Vec<u8> {
            let v = grey(x, y);
            match (color, depth) {
                (GREY | PALETTE, 8) => vec![v],
                (GREY, _) => vec![v; 2],
                (RGB, 8) => vec![v; 3],
                (RGB, _) => vec![v; 6],
                (GREY_ALPHA, _) => vec![v, 255],
                _ => vec![v, v, v, 255],
            }
        };
        // Section 8.1: the seven passes of Adam7, or one.
        let passes: &[[u32; 4]] = if interlace == 0 {
            &[[0, 0, 1, 1]]
        } else {
            &[
                [0, 0, 8, 8],
                [4, 0, 8, 8],
                [0, 4, 4, 8],
                [2, 0, 4, 4],
                [0, 2, 2, 4],
                [1, 0, 2, 2],
                [0, 1, 1, 2],
            ]
        };
        let mut rows = Vec::new();
        for &[left, top, across, down] in passes {
            for y in (top..height).step_by(down as usize) {
                rows.push(0);
                rows.extend(
                    (left..width)
                        .step_by(across as usize)
                        .flat_map(|x| pixel(x, y)),
                );
            }
        }
        let table: Vec<u8> = (0..=255).flat_map(|v| [v; 3]).collect();
        let bytes = png(&[
            ihdr(width, height, depth, color, interlace),
            png_chunk(b"PLTE", &table),
            png_chunk(b"IDAT", &zlib(&rows)),
        ]);
        // PLTE "shall not appear for colour types 0 and 4" (11.2.2).
        let bytes = if matches!(color, GREY | GREY_ALPHA) {
            png(&[
                ihdr(width, height, depth, color, interlace),
                png_chunk(b"IDAT", &zlib(&rows)),
            ])
        } else {
            bytes
        };
        let name = format!("png color {color} depth {depth} interlace {interlace} to cover");
        let small = decode_picture_to_cover(&bytes, 6, 4, MAX_PIXELS, MAX_PIXELS)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_image(&name, &small, &want(false), 1);
        // Cut short, or too large for the limit on sources.
        for length in [40, bytes.len() / 2, bytes.len() - 20] {
            let _ = decode_picture_to_cover(&bytes[..length], 6, 4, MAX_PIXELS, MAX_PIXELS);
        }
    }
}

#[test]
fn drawings_to_cover() {
    // "drawings (SVG) are drawn just as large as they are needed"
    for (cover, max_pixels) in [
        ((200, 50), MAX_PIXELS),
        ((40, 100), MAX_PIXELS),
        ((9, 9), 80),
    ] {
        let image = decode_picture_to_cover(SVG, cover.0, cover.1, max_pixels, MAX_PIXELS).unwrap();
        assert!(image.pixels.len() <= max_pixels);
        if max_pixels == MAX_PIXELS {
            assert!(image.width >= cover.0 && image.height >= cover.1);
        }
        let (at, pixels) = (image.pixels.len() / 2, &image.pixels);
        assert_eq!(pixels[at + image.width as usize / 2], 0xff00_aaff);
    }
    // As large as the limit lets it, and no size at all.
    let image = decode(
        "large drawing",
        br##"<svg xmlns="http://www.w3.org/2000/svg" width="1e5" height="1e5"><rect width="1e5" height="1e5" fill="#0af"/></svg>"##,
    );
    assert!(image.image().pixels.len() <= MAX_PIXELS);
    assert!(
        image
            .image()
            .pixels
            .iter()
            .all(|&pixel| pixel == 0xff00_aaff)
    );
    for broken in [
        &br#"<svg xmlns="http://www.w3.org/2000/svg" width="0" height="5"/>"#[..],
        b"<svg",
        b"<svg xmlns='http://www.w3.org/2000/svg'><g></svg>",
    ] {
        let _ = picture_size(broken);
        let _ = decode_picture_to_cover(broken, 5, 5, MAX_PIXELS, MAX_PIXELS);
        check_survives("broken drawing", broken);
    }
}

#[test]
fn bitmap_headers_that_contradict_themselves() {
    let file = |width: i32, height: i32, planes: u16, bits: u16, kind: u32, used: u32| {
        let mut out = b"BM\0\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0".to_vec();
        out.extend(width.to_le_bytes());
        out.extend(height.to_le_bytes());
        out.extend(planes.to_le_bytes());
        out.extend(bits.to_le_bytes());
        for field in [kind, 0, 0, 0, used, 0] {
            out.extend(field.to_le_bytes());
        }
        out.extend([0x55; 4096]);
        out
    };
    assert!(decode_picture(&file(5, 5, 1, 24, 0, 0), MAX_PIXELS).is_ok());
    for (name, bytes) in [
        // "biWidth: the width of the bitmap, in pixels"; "biBitCount: 0, 1,
        // 4, 8, 16, 24 or 32".
        ("no width", file(0, 5, 1, 24, 0, 0)),
        ("no height", file(5, 0, 1, 24, 0, 0)),
        ("width below zero", file(-5, 5, 1, 24, 0, 0)),
        ("3 bits", file(5, 5, 1, 3, 0, 0)),
        ("33 bits", file(5, 5, 1, 33, 0, 0)),
        ("compression 99", file(5, 5, 1, 24, 99, 0)),
        (
            "larger than any memory",
            file(i32::MAX, i32::MAX, 1, 32, 0, 0),
        ),
        ("the lowest height", file(i32::MAX, i32::MIN, 1, 32, 0, 0)),
        // RLE8 "for bitmaps with 8 bpp", RLE4 with 4, and the masks with 16
        // and 32.
        ("RLE8 of 4 bits", file(5, 5, 1, 4, 1, 0)),
        ("RLE4 of 8 bits", file(5, 5, 1, 8, 2, 0)),
        ("masks of 24 bits", file(5, 5, 1, 24, 3, 0)),
    ] {
        check_refused(&format!("bmp {name}"), &bytes);
        let _ = picture_size(&bytes);
    }
    for (name, bytes) in [
        ("0 bits: a PNG or JPEG", file(5, 5, 1, 0, 5, 0)),
        ("0 bits, no compression", file(5, 5, 1, 0, 0, 0)),
        // "If the bitmap is run length encoded, it cannot be top-down."
        ("RLE from the top", file(5, -5, 1, 8, 1, 0)),
        ("no planes", file(5, 5, 0, 24, 0, 0)),
        (
            "a table larger than the depth has",
            file(5, 5, 1, 1, 0, 256),
        ),
        (
            "a table larger than the file",
            file(5, 5, 1, 8, 0, u32::MAX),
        ),
        ("a table smaller than its indices", file(5, 5, 1, 8, 0, 2)),
        ("JPEG compression of a bitmap", file(5, 5, 1, 24, 4, 0)),
        ("alpha masks (6)", file(5, 5, 1, 32, 6, 0)),
    ] {
        check_survives(&format!("bmp {name}"), &bytes);
        let _ = picture_size(&bytes);
    }
    // Header sizes, and the offset to the pixels, of every wrong kind.
    let good = file(5, 5, 1, 24, 0, 0);
    for size in [
        0u32,
        11,
        12,
        13,
        16,
        39,
        41,
        52,
        56,
        64,
        108,
        124,
        125,
        5000,
        u32::MAX,
    ] {
        let mut bytes = good.clone();
        bytes[14..18].copy_from_slice(&size.to_le_bytes());
        check_survives(&format!("bmp header of {size}"), &bytes);
        let _ = picture_size(&bytes);
    }
    for offset in [0u32, 1, 14, 53, 4000, 4150, 5000, u32::MAX] {
        let mut bytes = good.clone();
        bytes[10..14].copy_from_slice(&offset.to_le_bytes());
        check_survives(&format!("bmp pixels at {offset}"), &bytes);
    }
    // Every length of the headers, in each kind of header.
    for size in [12u8, 40, 52, 56, 64, 108, 124] {
        for bits in [1, 8, 16, 24, 32] {
            let mut bytes = good.clone();
            bytes[14] = size;
            let at = if size == 12 { 24 } else { 28 };
            bytes[at] = bits;
            for length in (0..200).chain([1000]) {
                let _ = picture_size(&bytes[..length]);
                check_survives("bmp cut", &bytes[..length]);
            }
        }
    }
}

#[test]
fn bitmaps_of_equal_pixels_in_every_order_of_rows() {
    // Rows run up, or down if the height is negative, in the old header too.
    let image = noise(3, 4, 501);
    let rows: Vec<Vec<u8>> = image
        .pixels
        .chunks(3)
        .map(|row| {
            let mut out: Vec<u8> = row.iter().flat_map(|p| [p[2], p[1], p[0]]).collect();
            out.resize(12, 0);
            out
        })
        .collect();
    let mut opaque = image.clone();
    opaque.pixels.iter_mut().for_each(|pixel| pixel[3] = 255);
    let head = |height: i32| {
        let mut out = b"BM\0\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0\x03\0\0\0".to_vec();
        out.extend(height.to_le_bytes());
        out.extend([1, 0, 24, 0]);
        out.extend([0; 24]);
        out
    };
    let up = [head(4), rows.iter().rev().flatten().copied().collect()].concat();
    check_still("bmp up", &up, &opaque);
    let down = [head(-4), rows.concat()].concat();
    check_still("bmp down", &down, &opaque);
    assert_eq!(picture_size(&down), Some((3, 4)));
}

/// RFC 1952 section 2.3: a member with the given flags and fields.
fn gzip(flags: u8, fields: &[u8], data: &[u8]) -> Vec<u8> {
    let deflated = packed(data);
    let mut out = vec![0x1f, 0x8b, 8, flags, 1, 2, 3, 4, 0, 3];
    out.extend(fields);
    if flags & 2 != 0 {
        let check = crate::png_apng::crc(&out) as u16;
        out.extend(check.to_le_bytes());
    }
    out.extend(deflated);
    out.extend(crate::png_apng::crc(data).to_le_bytes());
    out.extend((data.len() as u32).to_le_bytes());
    out
}

#[test]
fn gzip_members() {
    // Bits of FLG: 0 FTEXT, 1 FHCRC, 2 FEXTRA, 3 FNAME, 4 FCOMMENT.
    let extra = &b"\x07\0ab\x03\0xyz"[..];
    let cases: &[(&str, u8, Vec<u8>)] = &[
        ("nothing", 0, vec![]),
        ("text", 1, vec![]),
        ("header check", 2, vec![]),
        ("extra", 4, extra.to_vec()),
        ("empty extra", 4, vec![0, 0]),
        ("name", 8, b"a.svg\0".to_vec()),
        ("comment", 16, b"a drawing\0".to_vec()),
        ("empty name and comment", 24, vec![0, 0]),
        ("all", 31, [extra, b"a.svg\0hello\0"].concat()),
    ];
    let want = decode("svg", SVG);
    for (name, flags, fields) in cases {
        let bytes = gzip(*flags, fields, SVG);
        let image = decode(&format!("svgz with {name}"), &bytes);
        assert_eq!(image.image().pixels, want.image().pixels, "{name}");
        assert_eq!(svg_size(&bytes), Some((20.0, 10.0)), "{name}");
        assert_eq!(picture_size(&bytes), Some((20, 10)), "{name}");
        for length in 0..bytes.len() {
            check_survives(name, &bytes[..length]);
            let _ = svg_size(&bytes[..length]);
        }
    }
    let good = gzip(0, &[], SVG);
    for (name, at, value) in [
        ("method 7", 2, 7u8),
        // "Reserved FLG bits must be zero"; "a compliant decompressor must
        // give an error indication if any reserved bit is non-zero".
        ("reserved flag 5", 3, 0x20),
        ("reserved flag 6", 3, 0x40),
        ("reserved flag 7", 3, 0x80),
        ("signature", 1, 0x8c),
    ] {
        let mut bytes = good.clone();
        bytes[at] = value;
        assert!(svg_size(&bytes).is_none(), "gzip {name}");
        check_refused(&format!("gzip {name}"), &bytes);
    }
    // Gzip of something else, and of nothing.
    check_refused("gzip of text", &gzip(0, &[], b"hello"));
    check_refused("gzip of nothing", &gzip(0, &[], b""));
    // "A gzip file consists of a series of members": the drawing in two.
    let (one, two) = SVG.split_at(60);
    let both = [gzip(0, &[], one), gzip(8, b"b\0", two)].concat();
    let image = decode("svgz of two members", &both);
    assert_eq!(image.image().pixels, want.image().pixels);
}

#[test]
fn png_chunks_out_of_place() {
    // Section 5.6 and table 7: order, and what may be there once only.
    let image = noise(6, 5, 502);
    let rows: Vec<u8> = image
        .pixels
        .chunks(6)
        .flat_map(|row| [vec![0], row.concat()].concat())
        .collect();
    let data = zlib(&rows);
    let idat = png_chunk(b"IDAT", &data);
    let head = ihdr(6, 5, 8, RGBA, 0);
    let cases: Vec<(&str, Vec<Vec<u8>>)> = vec![
        ("no header", vec![idat.clone()]),
        ("data before the header", vec![idat.clone(), head.clone()]),
        (
            "two headers",
            vec![head.clone(), head.clone(), idat.clone()],
        ),
        (
            "a header of 12 bytes",
            vec![png_chunk(b"IHDR", &head[8..20]), idat.clone()],
        ),
        (
            "a header of 14 bytes",
            vec![
                png_chunk(b"IHDR", &[&head[8..21], &[0]].concat()),
                idat.clone(),
            ],
        ),
        // Section 14.2: "ancillary bit 0: critical"; unknown critical chunks
        // "must indicate to the user that the image contains information that
        // cannot be safely interpreted".
        (
            "an unknown critical chunk",
            vec![head.clone(), png_chunk(b"ABCD", b"x"), idat.clone()],
        ),
    ];
    for (name, chunks) in &cases {
        check_refused(&format!("png {name}"), &png(chunks));
    }
    // Compression, filter and interlace methods nobody defined (11.2.1).
    for (at, value) in [(10, 1), (11, 1), (12, 2), (8, 7), (8, 0), (9, 1), (9, 7)] {
        let mut fields = head[8..21].to_vec();
        fields[at] = value;
        let bytes = png(&[png_chunk(b"IHDR", &fields), idat.clone()]);
        check_refused(&format!("png header byte {at} = {value}"), &bytes);
    }
    // "2^31-1" is the largest length and side (7.1).
    for (width, height) in [(1 << 31, 1), (1, 1 << 31), (u32::MAX, u32::MAX), (6, 0)] {
        let bytes = png(&[ihdr(width, height, 8, RGBA, 0), idat.clone()]);
        check_refused(&format!("png of {width}x{height}"), &bytes);
    }
    // Sections 5.3 and 13.2: errors in ancillary chunks need not stop it.
    let text = png_chunk(b"tEXt", b"Title\0x");
    let mut damaged = text.clone();
    damaged[9] ^= 1;
    for (name, chunks) in [
        ("text", vec![head.clone(), text.clone(), idat.clone()]),
        ("text after", vec![head.clone(), idat.clone(), text.clone()]),
        (
            "an empty data chunk",
            vec![head.clone(), png_chunk(b"IDAT", b""), idat.clone()],
        ),
        (
            "unknown chunks",
            vec![
                head.clone(),
                png_chunk(b"abCd", &[1; 9000]),
                png_chunk(b"zzZz", b""),
                idat.clone(),
            ],
        ),
    ] {
        let bytes = png(&chunks);
        check_still(&format!("png with {name}"), &bytes, &image);
        assert_eq!(decode_png(&bytes[..]).unwrap().width, 6, "{name}");
    }
    let bytes = png(&[head.clone(), damaged, idat.clone()]);
    check_survives("png with damaged text", &bytes);
    // Every length of a file, and every kind of length field.
    let bytes = png(&[head.clone(), text, idat.clone()]);
    for length in 0..bytes.len() {
        check_survives("png cut", &bytes[..length]);
        let _ = decode_png(&bytes[..length]);
        let _ = picture_size(&bytes[..length]);
        let _ = decode_picture_to_cover(&bytes[..length], 2, 2, MAX_PIXELS, MAX_PIXELS);
    }
    for length in [0u32, 1, 12, 14, 1 << 30, 1 << 31, u32::MAX] {
        for at in [8, 33] {
            let mut bytes = bytes.clone();
            bytes[at..at + 4].copy_from_slice(&length.to_be_bytes());
            check_survives("png chunk length", &bytes);
        }
    }
    // Filter types above 4 (9.2), and rows that end early.
    for kind in [5, 255] {
        let mut wrong = rows.clone();
        wrong[25] = kind;
        let bytes = png(&[head.clone(), png_chunk(b"IDAT", &zlib(&wrong))]);
        check_survives(&format!("png filter type {kind}"), &bytes);
        let mut wrong = rows.clone();
        wrong[0] = kind;
        let bytes = png(&[head.clone(), png_chunk(b"IDAT", &zlib(&wrong))]);
        assert!(decode_png(&bytes[..]).is_err(), "filter type {kind}");
    }
    let bytes = png(&[head, png_chunk(b"IDAT", &zlib(&rows[..60]))]);
    check_survives("png of too few rows", &bytes);
}

#[test]
fn png_palettes_and_transparency_out_of_place() {
    // 11.2.2: "divisible by 3", 1 to 256 entries, no more than the depth has,
    // before IDAT; 11.3.1.1: tRNS after PLTE, no more entries than it, not
    // with alpha channels, 2 or 6 bytes for the others.
    let rows: Vec<u8> = [[0u8, 0], [0, 1], [0, 2]].concat();
    let data = png_chunk(b"IDAT", &zlib(&rows));
    let head = |color, depth| ihdr(1, 3, depth, color, 0);
    let plte = |count: usize| png_chunk(b"PLTE", &vec![50; count]);
    let trns = |count: usize| png_chunk(b"tRNS", &vec![0; count]);
    let color = PALETTE;
    for (name, chunks) in [
        (
            "palette of 4 bytes",
            vec![head(color, 8), plte(4), data.clone()],
        ),
        ("empty palette", vec![head(color, 8), plte(0), data.clone()]),
        (
            "palette of 257",
            vec![head(color, 8), plte(771), data.clone()],
        ),
        (
            "palette too late",
            vec![head(color, 8), data.clone(), plte(9)],
        ),
        (
            "palette of 16 bits",
            vec![head(color, 16), plte(9), data.clone()],
        ),
    ] {
        check_refused(&format!("png {name}"), &png(&chunks));
    }
    for (name, chunks) in [
        (
            "palette for 1 bit of 3",
            vec![head(color, 1), plte(9), data.clone()],
        ),
        (
            "two palettes",
            vec![head(color, 8), plte(9), plte(9), data.clone()],
        ),
        (
            "transparency first",
            vec![head(color, 8), trns(1), plte(9), data.clone()],
        ),
        (
            "much transparency",
            vec![head(color, 8), plte(9), trns(4), data.clone()],
        ),
        (
            "no transparency",
            vec![head(color, 8), plte(9), trns(0), data.clone()],
        ),
        (
            "grey transparency of 1",
            vec![head(GREY, 8), trns(1), data.clone()],
        ),
        (
            "grey transparency of 3",
            vec![head(GREY, 8), trns(3), data.clone()],
        ),
        (
            "RGB transparency of 2",
            vec![head(RGB, 8), trns(2), data.clone()],
        ),
        (
            "alpha with transparency",
            vec![head(GREY_ALPHA, 8), trns(2), data.clone()],
        ),
        (
            "a palette with grey",
            vec![head(GREY, 8), plte(3), data.clone()],
        ),
        (
            "indices past the palette",
            vec![head(color, 8), plte(3), data.clone()],
        ),
    ] {
        check_survives(&format!("png {name}"), &png(&chunks));
    }
}

#[test]
fn png_animations_out_of_order() {
    // Section 13.? and 11.3.6: sequence numbers, areas inside the picture, and
    // counts that agree. What was read before the fault may be shown.
    let fctl = |sequence: u32, area: [u32; 4], dispose: u8, blend: u8| {
        let mut data = sequence.to_be_bytes().to_vec();
        data.extend(area.iter().flat_map(|v| v.to_be_bytes()));
        data.extend([0, 1, 0, 10, dispose, blend]);
        png_chunk(b"fcTL", &data)
    };
    let actl = |frames: u32| png_chunk(b"acTL", &[frames.to_be_bytes(), [0; 4]].concat());
    let rows = zlib(&[0, 9, 9, 9, 255].repeat(3));
    let idat = png_chunk(b"IDAT", &rows);
    let fdat =
        |sequence: u32, data: &[u8]| png_chunk(b"fdAT", &[&sequence.to_be_bytes(), data].concat());
    let head = ihdr(1, 3, 8, RGBA, 0);
    let whole = [1, 3, 0, 0];
    let first = |rest: Vec<Vec<u8>>| {
        let start = vec![head.clone(), actl(2), fctl(0, whole, 0, 0), idat.clone()];
        [start, rest].concat()
    };
    for (name, chunks) in [
        (
            "sequence gap",
            first(vec![fctl(2, whole, 0, 0), fdat(3, &rows)]),
        ),
        (
            "sequence twice",
            first(vec![fctl(0, whole, 0, 0), fdat(1, &rows)]),
        ),
        (
            "area outside",
            first(vec![fctl(1, [1, 3, 1, 0], 0, 0), fdat(2, &rows)]),
        ),
        (
            "area huge",
            first(vec![fctl(1, [u32::MAX; 4], 0, 0), fdat(2, &rows)]),
        ),
        (
            "area of nothing",
            first(vec![fctl(1, [0; 4], 0, 0), fdat(2, &rows)]),
        ),
        (
            "disposal 3",
            first(vec![fctl(1, whole, 3, 0), fdat(2, &rows)]),
        ),
        (
            "blending 2",
            first(vec![fctl(1, whole, 0, 2), fdat(2, &rows)]),
        ),
        ("frame without data", first(vec![fctl(1, whole, 0, 0)])),
        (
            "control twice",
            first(vec![
                fctl(1, whole, 0, 0),
                fctl(2, whole, 0, 0),
                fdat(3, &rows),
            ]),
        ),
        ("data without control", first(vec![fdat(1, &rows)])),
        (
            "frame data of 3 bytes",
            first(vec![fctl(1, whole, 0, 0), png_chunk(b"fdAT", &[0; 3])]),
        ),
        (
            "frame data cut",
            first(vec![fctl(1, whole, 0, 0), fdat(2, &rows[..9])]),
        ),
        ("fewer frames than told", first(vec![])),
        ("no frames", vec![head.clone(), actl(0), idat.clone()]),
        (
            "a control of 5 bytes",
            first(vec![png_chunk(b"fcTL", &[0; 5])]),
        ),
        (
            "an animation of 3 bytes",
            vec![head.clone(), png_chunk(b"acTL", &[0; 3]), idat.clone()],
        ),
        (
            "animation twice",
            [vec![head.clone(), actl(1)], first(vec![])[1..].to_vec()].concat(),
        ),
        (
            "animation late",
            vec![head.clone(), idat.clone(), actl(1), fctl(0, whole, 0, 0)],
        ),
        (
            "only the first of 4 billion",
            vec![
                head.clone(),
                actl(u32::MAX),
                fctl(0, whole, 0, 0),
                idat.clone(),
            ],
        ),
        (
            "no control, no frames",
            vec![head.clone(), actl(3), idat.clone()],
        ),
        (
            "first frame smaller",
            vec![
                head.clone(),
                actl(1),
                fctl(0, [1, 1, 0, 0], 0, 0),
                idat.clone(),
            ],
        ),
    ] {
        let bytes = png(&chunks);
        check_survives(&format!("png {name}"), &bytes);
        let _ = decode_png(&bytes[..]);
        let _ = decode_picture_to_cover(&bytes, 1, 1, MAX_PIXELS, MAX_PIXELS);
        for length in (0..bytes.len()).step_by(3) {
            check_survives("png animation cut", &bytes[..length]);
        }
    }
}

#[test]
fn encoding_every_shape_of_picture() {
    // What the compressor meets: nothing to match, everything the same, long
    // matches at every distance, and few or many different bytes.
    let mut random = Random::new(503);
    let count = 300 * 230;
    let mut lines: Vec<u32> = (0..300).map(|_| random.next() | 0xff00_0000).collect();
    lines = lines.repeat(230);
    // Sum of Fibonacci counts: the longest codes a block can ask for.
    let mut fibonacci = Vec::new();
    let (mut a, mut b) = (1usize, 1usize);
    for level in 0..22u32 {
        fibonacci.extend(vec![0xff00_0000 | (level * 0x01_0305); a]);
        (a, b) = (b, a + b);
    }
    fibonacci.resize(count, 0xff00_0000);
    for at in (1..count).rev() {
        fibonacci.swap(at, random.below(at as u32 + 1) as usize);
    }
    for (name, pixels) in [
        (
            "random",
            (0..count).map(|_| random.next() | 0xff00_0000).collect(),
        ),
        ("flat", vec![0xff12_3456; count]),
        ("clear", vec![0; count]),
        ("lines", lines),
        ("skewed", fibonacci),
        (
            "two",
            (0..count)
                .map(|_| {
                    if random.below(2) == 0 {
                        0xff00_0000
                    } else {
                        u32::MAX
                    }
                })
                .collect(),
        ),
        (
            "rare",
            (0..count)
                .map(|at| {
                    if at % 9001 == 0 {
                        u32::MAX
                    } else {
                        0xff00_0000
                    }
                })
                .collect::<Vec<u32>>(),
        ),
    ] {
        for (width, height) in [(300, 230), (count as u32, 1), (1, count as u32)] {
            let bytes = encode_png(width, height, &pixels).unwrap();
            let back = decode_png(&bytes[..]).unwrap();
            assert_eq!((back.width, back.height), (width, height), "{name}");
            assert!(back.pixels == pixels, "{name} {width}x{height}");
            // And by the png crate, whose checks are stricter.
            let mut reader = png_crate(&bytes);
            let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
            let info = reader.next_frame(&mut buffer).unwrap();
            assert_eq!((info.width, info.height), (width, height), "{name}");
        }
    }
    for (width, height) in [(1u32, 1u32), (1, 2), (2, 1), (3, 3)] {
        let pixels: Vec<u32> = (0..width * height)
            .map(|at| 0xff00_0000 | (at * 999))
            .collect();
        let bytes = encode_png(width, height, &pixels).unwrap();
        assert_eq!(decode_png(&bytes[..]).unwrap().pixels, pixels);
    }
}

fn png_crate(bytes: &[u8]) -> ::png::Reader<std::io::Cursor<&[u8]>> {
    ::png::Decoder::new(std::io::Cursor::new(bytes))
        .read_info()
        .unwrap()
}

#[test]
fn jpeg_segments_that_contradict_themselves() {
    // T.81 annex B, tables B.2 to B.6: the values each parameter may have.
    let good = data("jpeg_444.jpg");
    let find = |marker: u8| {
        let mut at = 2;
        while good[at + 1] != marker {
            at += 2 + usize::from(u16::from_be_bytes([good[at + 2], good[at + 3]]));
        }
        at
    };
    let (dqt, sof, dht, sos) = (find(0xdb), find(0xc0), find(0xc4), find(0xda));
    let refused = [
        ("precision 7", sof + 4, 7u8),
        ("no lines, and none given later", sof + 6, 0),
        ("no components", sof + 9, 0),
        ("sampling 0", sof + 11, 0),
        ("sampling 5x1", sof + 11, 0x51),
        ("sampling 1x5", sof + 11, 0x15),
        ("a scan of no components", sos + 4, 0),
        ("a scan of 5 components", sos + 4, 5),
        ("a component not in the frame", sos + 5, 99),
        ("a table that is not there", sos + 6, 0x33),
    ];
    for (name, at, value) in refused {
        let mut bytes = good.clone();
        bytes[at] = value;
        if name.starts_with("no lines") {
            bytes[at - 1] = 0;
        }
        check_refused(&format!("jpeg {name}"), &bytes);
    }
    // Everything else: any byte of any header to any extreme.
    for at in (dqt..dqt + 6)
        .chain(sof..sof + 20)
        .chain(dht..dht + 40)
        .chain(sos..sos + 14)
    {
        for value in [0, 1, 2, 3, 4, 0x0f, 0x10, 0x11, 0x44, 0x7f, 0x80, 0xff] {
            let mut bytes = good.clone();
            bytes[at] = value;
            check_survives(&format!("jpeg byte {at} = {value}"), &bytes);
            for reduce in [0, 1, 3, 8, 9] {
                let _ = decode_jpeg_reduced(&bytes, 10_000, reduce);
            }
        }
    }
}

#[test]
fn webp_chunks_that_contradict_themselves() {
    let good = lossless_file(&plain_lossless(&noise(5, 4, 504)));
    let vp8l = webp_chunk(&good, b"VP8L");
    let lossy = webp_chunk(&data("lossy_3x5.webp"), b"VP8 ");
    // RFC 9649 2.5 to 2.7: what must be there, and once.
    for (name, chunks) in [
        ("nothing", vec![]),
        ("only an unknown chunk", vec![chunk(b"ABCD", b"xyz")]),
        ("an extended header alone", vec![vp8x(0, 5, 4)]),
        (
            "a header cut",
            vec![chunk(b"VP8X", &[0; 9]), chunk(b"VP8L", &vp8l)],
        ),
        ("an empty picture", vec![chunk(b"VP8L", b"")]),
        ("an empty lossy picture", vec![chunk(b"VP8 ", b"")]),
        (
            "a wrong signature byte",
            vec![chunk(b"VP8L", &[&[0x2e], &vp8l[1..]].concat())],
        ),
        (
            "alpha alone",
            vec![vp8x(VP8X_ALPHA, 5, 4), chunk(b"ALPH", &[0; 21])],
        ),
        (
            "an animation of no frames",
            vec![vp8x(VP8X_ANIMATION, 5, 4), chunk(b"ANIM", &[0; 6])],
        ),
        (
            "an animation without its chunk",
            vec![vp8x(VP8X_ANIMATION, 5, 4)],
        ),
    ] {
        let bytes = webp(&chunks);
        check_refused(&format!("webp {name}"), &bytes);
        let _ = picture_size(&bytes);
    }
    // 2.7.1.1 "sizes must be equal"; frames beside or outside the canvas.
    let frame = |x: u8, y: u8, width: u8, height: u8, inside: Vec<u8>| {
        let head = [
            x,
            0,
            0,
            y,
            0,
            0,
            width - 1,
            0,
            0,
            height - 1,
            0,
            0,
            50,
            0,
            0,
            0,
        ];
        chunk(b"ANMF", &[&head[..], &inside].concat())
    };
    let anim = chunk(b"ANIM", &[0; 6]);
    for (name, chunks) in [
        ("another size", vec![vp8x(0, 6, 4), chunk(b"VP8L", &vp8l)]),
        (
            "another lossy size",
            vec![vp8x(0, 6, 4), chunk(b"VP8 ", &lossy)],
        ),
        (
            "two pictures",
            vec![chunk(b"VP8L", &vp8l), chunk(b"VP8L", &vp8l)],
        ),
        (
            "a frame outside",
            vec![
                vp8x(2, 5, 4),
                anim.clone(),
                frame(1, 0, 5, 4, chunk(b"VP8L", &vp8l)),
            ],
        ),
        (
            "a frame of another size",
            vec![
                vp8x(2, 5, 4),
                anim.clone(),
                frame(0, 0, 4, 4, chunk(b"VP8L", &vp8l)),
            ],
        ),
        (
            "a frame of nothing",
            vec![vp8x(2, 5, 4), anim.clone(), frame(0, 0, 5, 4, vec![])],
        ),
        (
            "a frame of 10 bytes",
            vec![vp8x(2, 5, 4), anim.clone(), chunk(b"ANMF", &[0; 10])],
        ),
        (
            "a short animation chunk",
            vec![
                vp8x(2, 5, 4),
                chunk(b"ANIM", &[0; 3]),
                frame(0, 0, 5, 4, chunk(b"VP8L", &vp8l)),
            ],
        ),
        (
            "a huge canvas",
            vec![
                vp8x(2, 1 << 24, 1 << 24),
                anim,
                frame(0, 0, 5, 4, chunk(b"VP8L", &vp8l)),
            ],
        ),
    ] {
        let bytes = webp(&chunks);
        check_survives(&format!("webp {name}"), &bytes);
        let _ = picture_size(&bytes);
    }
    for bytes in [good, data("lossy_3x5.webp"), data("animated_lossless.webp")] {
        for length in 0..bytes.len().min(400) {
            check_survives("webp cut", &bytes[..length]);
            let _ = picture_size(&bytes[..length]);
        }
        for size in [0u32, 1, 3, 4, 11, 12, u32::MAX, u32::MAX - 7] {
            for at in [4, 16] {
                let mut wrong = bytes.clone();
                wrong[at..at + 4].copy_from_slice(&size.to_le_bytes());
                check_survives("webp size", &wrong);
                let _ = picture_size(&wrong);
            }
        }
    }
}

#[test]
fn lossless_webp_header() {
    // RFC 9649 3.4: signature, 14 bits of width - 1 and height - 1, a hint for
    // alpha, and a version that "MUST be set to 0".
    let good = plain_lossless(&noise(5, 4, 505));
    for version in 1..8u8 {
        let mut bytes = good.clone();
        bytes[4] = bytes[4] & 0x1f | version << 5;
        check_refused(&format!("VP8L version {version}"), &lossless_file(&bytes));
    }
    let mut widest = Rgba::filled(16_384, 1, [1, 2, 3, 255]);
    widest.pixels[16_383] = [9, 8, 7, 255];
    check_still(
        "VP8L of 16384",
        &lossless_file(&plain_lossless(&widest)),
        &widest,
    );
    let highest = Rgba::new(1, 16_384, widest.pixels.clone());
    check_still(
        "VP8L of 16384 rows",
        &lossless_file(&plain_lossless(&highest)),
        &highest,
    );
}

#[test]
fn netpbm_headers_further() {
    // pam.txt: "#" comments, blank lines, the last of each field, more than
    // one TUPLTYPE joined, and tuple types that go by depth.
    let file = |head: &str, raster: &[u8]| [head.as_bytes(), raster].concat();
    let red = Rgba::filled(1, 1, [255, 0, 0, 255]);
    check_still(
        "pam comments",
        &file(
            "P7\n# one\n\nWIDTH 1\n#two\nHEIGHT 1\nDEPTH 3\nMAXVAL 255\nTUPLTYPE RGB\nENDHDR\n",
            &[255, 0, 0],
        ),
        &red,
    );
    check_still(
        "pam spaces",
        &file(
            "P7\nWIDTH   1\nHEIGHT\t1\nDEPTH 3\nMAXVAL 255\nTUPLTYPE  RGB\nENDHDR\n",
            &[255, 0, 0],
        ),
        &red,
    );
    for head in [
        "P7\nWIDTH x\nHEIGHT 1\nDEPTH 3\nMAXVAL 255\nENDHDR\n",
        "P7\nWIDTH\nHEIGHT 1\nDEPTH 3\nMAXVAL 255\nENDHDR\n",
        "P7\nWIDTH 99999999999\nHEIGHT 1\nDEPTH 3\nMAXVAL 255\nENDHDR\n",
        "P7\nWIDTH 0\nHEIGHT 1\nDEPTH 3\nMAXVAL 255\nENDHDR\n",
        "P7\nWIDTH 1\nHEIGHT 1\nDEPTH 3\nMAXVAL 0\nENDHDR\n",
        "P7\nENDHDR\n",
        "P7\n",
        "P8\n1 1\n255\n",
        "P0\n1 1\n255\n",
    ] {
        let bytes = file(head, &[255, 0, 0]);
        check_refused(&format!("{head:?}"), &bytes);
        assert_eq!(picture_size(&bytes), None, "{head:?}");
    }
    for head in [
        "P7\nWIDTH 1\nHEIGHT 1\nDEPTH 3\nMAXVAL 255\nENDHDR\n",
        "P7\nWIDTH 1\nHEIGHT 1\nDEPTH 1\nMAXVAL 255\nENDHDR\n",
        "P7\nWIDTH 1\nHEIGHT 1\nDEPTH 2\nMAXVAL 255\nENDHDR\n",
        "P7\nWIDTH 1\nHEIGHT 1\nDEPTH 5\nMAXVAL 255\nENDHDR\n",
        "P7\nWIDTH 1\nWIDTH 2\nHEIGHT 1\nDEPTH 3\nMAXVAL 255\nENDHDR\n",
        "P7\nWIDTH 1\nHEIGHT 1\nDEPTH 3\nMAXVAL 255\nCOLOR red\nENDHDR\n",
        "P7\nWIDTH 1\nHEIGHT 1\nDEPTH 3\nMAXVAL 255\nTUPLTYPE A\nTUPLTYPE B\nENDHDR\n",
        "P7 ENDHDR",
        "P6#c\n1 1 255\n",
        "P6 1 1 255#c\n",
        "P6 1 1#c\n#d\n255\n",
        "P61 1 255\n",
    ] {
        for length in 0..=head.len() {
            check_survives("pam cut", &file(&head[..length], &[]));
        }
        check_survives("pam", &file(head, &[1, 2, 3, 4, 5, 6]));
        let _ = picture_size(&file(head, &[]));
    }
}

#[test]
fn icons_further() {
    let entry = |offset: u32, size: u32| {
        let mut out = vec![16u8, 16, 0, 0, 1, 0, 32, 0];
        out.extend(size.to_le_bytes());
        out.extend(offset.to_le_bytes());
        out
    };
    let head = |count: u8| vec![0, 0, 1, 0, count, 0];
    let picture = png_file(&noise(16, 16, 506));
    let length = picture.len() as u32;
    let good = [head(1), entry(22, length), picture.clone()].concat();
    check_still("ico of a PNG", &good, &noise(16, 16, 506));
    // ICONDIR: "Reserved (must be 0)", the type 1, and pictures inside it.
    for (name, bytes) in [
        ("no entries", head(0)),
        (
            "type 3",
            [vec![0, 0, 3, 0, 1, 0], entry(22, length), picture.clone()].concat(),
        ),
        (
            "an entry past the end",
            [head(1), entry(5000, length), picture.clone()].concat(),
        ),
        (
            "an entry at the largest offset",
            [head(1), entry(u32::MAX, u32::MAX), picture.clone()].concat(),
        ),
        ("a list cut", [head(9), entry(22, length)].concat()),
        ("only a header", head(1)),
    ] {
        check_refused(&format!("ico {name}"), &bytes);
        let _ = picture_size(&bytes);
        assert!(decode_icon(&bytes, 16, MAX_PIXELS).is_err(), "{name}");
    }
    // Some writers leave dwBytesInRes 0; decoders may refuse or read to EOF.
    let zero_size = [head(1), entry(22, 0), picture.clone()].concat();
    check_survives("ico an entry of nothing", &zero_size);
    let _ = picture_size(&zero_size);
    let _ = decode_icon(&zero_size, 16, MAX_PIXELS);
    for side in [0, 1, 16, 17, u32::MAX] {
        assert_eq!(decode_icon(&good, side, MAX_PIXELS).unwrap().width, 16);
    }
    assert!(decode_icon(&good, 16, 255).is_err());
    assert!(decode_icon_resource(&picture, 255).is_err());
    assert_eq!(decode_icon_resource(&picture, 256).unwrap().width, 16);
    for length in 0..good.len().min(200) {
        check_survives("ico cut", &good[..length]);
        let _ = decode_icon(&good[..length], 16, MAX_PIXELS);
        let _ = decode_icon_resource(&picture[..length], MAX_PIXELS);
    }
}

#[test]
fn a_zlib_stream_cut_at_every_byte() {
    // Section 3.2 in each kind of block, seen through a PNG: rows before the
    // cut or an error, never anything else.
    let body: Vec<u8> = (0..600u32).map(|at| (at * at / 7) as u8).collect();
    let row = [vec![0], body].concat();
    let stored = zlib(&row);
    assert_eq!(stored[stored.len() - 4..], adler(&row).to_be_bytes());
    for stream in [stored, packed(&row), packed(&[0; 601])] {
        for length in 0..=stream.len() {
            let bytes = png(&[
                ihdr(600, 1, 8, GREY, 0),
                png_chunk(b"IDAT", &stream[..length]),
            ]);
            check_survives("zlib cut", &bytes);
        }
    }
}
