//! Netpbm: the plain and raw forms of PBM, PGM and PPM, and PAM, by the
//! format descriptions of the Netpbm project (pbm.txt, pgm.txt, ppm.txt,
//! pam.txt).

use crystal_image::{PictureFormat, decode_picture, picture_size};

use crate::common::*;

/// `sample / maxval` as the nearest of 256 levels.
fn level(sample: u32, maxval: u32) -> u8 {
    ((sample * 510 + maxval) / (2 * maxval)) as u8
}

fn samples(count: u32, maxval: u32, seed: u64) -> Vec<u32> {
    let mut random = Random::new(seed);
    // Both ends are always there.
    (0..count)
        .map(|at| match at {
            0 => 0,
            1 => maxval,
            _ => random.next() % (maxval + 1),
        })
        .collect()
}

/// "If the Maxval is less than 256, it is 1 byte. Otherwise, it is 2 bytes.
/// The most significant byte is first."
fn raw(samples: &[u32], maxval: u32) -> Vec<u8> {
    samples
        .iter()
        .flat_map(|&sample| {
            let [_, _, high, low] = sample.to_be_bytes();
            if maxval < 256 {
                vec![low]
            } else {
                vec![high, low]
            }
        })
        .collect()
}

fn picture(width: u32, samples: &[u32], maxval: u32, kind: &str) -> Rgba {
    let depth = match kind {
        "grey" => 1,
        "grey alpha" => 2,
        "rgb" => 3,
        _ => 4,
    };
    let pixels: Vec<[u8; 4]> = samples
        .chunks(depth)
        .map(|s| {
            let v = |at: usize| level(s[at], maxval);
            match depth {
                1 => [v(0), v(0), v(0), 255],
                2 => [v(0), v(0), v(0), v(1)],
                3 => [v(0), v(1), v(2), 255],
                _ => [v(0), v(1), v(2), v(3)],
            }
        })
        .collect();
    Rgba::new(width, pixels.len() as u32 / width, pixels)
}

#[track_caller]
fn check(name: &str, bytes: &[u8], want: &Rgba) {
    let format = PictureFormat::sniff(&bytes[..bytes.len().min(512)], None);
    assert!(matches!(format, Some(PictureFormat::Netpbm)), "{name}");
    assert_eq!(
        picture_size(bytes),
        Some((want.width, want.height)),
        "{name}"
    );
    check_still(&format!("netpbm {name}"), bytes, want);
}

/// For what a lenient reader would accept but need not.
#[track_caller]
fn check_if_read(name: &str, bytes: &[u8], want: &Rgba) {
    if let Ok(picture) = decode_picture(bytes, MAX_PIXELS) {
        assert_image(name, picture.image(), want, 0);
    }
}

fn file(header: &str, raster: &[u8]) -> Vec<u8> {
    [header.as_bytes(), raster].concat()
}

const MAXVALS: [u32; 14] = [
    1, 2, 3, 7, 15, 31, 100, 254, 255, 256, 1000, 1023, 65_534, 65_535,
];

#[test]
fn bitmaps() {
    // "1 is black, 0 is white", from the most significant bit, with rows
    // filled up to a whole byte by "don't care bits".
    for width in [1, 2, 7, 8, 9, 16, 21] {
        let height = 6;
        let mut random = Random::new(100 + u64::from(width));
        let bits: Vec<u32> = (0..width * height).map(|_| random.below(2)).collect();
        let inverted: Vec<u32> = bits.iter().map(|bit| 1 - bit).collect();
        let want = picture(width, &inverted, 1, "grey");
        for fill in [0u8, 0xff] {
            let raster: Vec<u8> = bits
                .chunks(width as usize)
                .flat_map(|row| {
                    row.chunks(8).map(move |group| {
                        let packed =
                            group.iter().fold(0u32, |sum, bit| sum << 1 | bit) << (8 - group.len());
                        packed as u8 | (0xffu32 >> group.len()) as u8 & fill
                    })
                })
                .collect();
            let bytes = file(&format!("P4\n{width} {height}\n"), &raster);
            check(&format!("P4 width {width} fill {fill}"), &bytes, &want);
        }
        for separator in ["", " ", "\n", " \t\r\n"] {
            let raster: String = bits.iter().map(|bit| format!("{bit}{separator}")).collect();
            let bytes = file(&format!("P1\n{width} {height}\n"), raster.as_bytes());
            check(&format!("P1 width {width} {separator:?}"), &bytes, &want);
        }
    }
}

#[test]
fn every_maxval() {
    for maxval in MAXVALS {
        for (raw_kind, plain_kind, kind, depth) in [("P5", "P2", "grey", 1), ("P6", "P3", "rgb", 3)]
        {
            let values = samples(11 * 7 * depth, maxval, u64::from(maxval));
            let want = picture(11, &values, maxval, kind);
            let header = format!("11 7\n{maxval}\n");
            let bytes = file(&format!("{raw_kind}\n{header}"), &raw(&values, maxval));
            check(&format!("{raw_kind} maxval {maxval}"), &bytes, &want);
            let text: Vec<String> = values.iter().map(u32::to_string).collect();
            for separator in [" ", "\n", "  \r\n\t"] {
                let bytes = file(
                    &format!("{plain_kind}\n{header}"),
                    text.join(separator).as_bytes(),
                );
                let name = format!("{plain_kind} maxval {maxval} {separator:?}");
                check(&name, &bytes, &want);
            }
        }
    }
}

#[test]
fn the_examples_of_the_documents() {
    let feep = "24 7
0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0
0 1 1 1 1 0 0 1 1 1 1 0 0 1 1 1 1 0 0 1 1 1 1 0
0 1 0 0 0 0 0 1 0 0 0 0 0 1 0 0 0 0 0 1 0 0 1 0
0 1 1 1 0 0 0 1 1 1 0 0 0 1 1 1 0 0 0 1 1 1 1 0
0 1 0 0 0 0 0 1 0 0 0 0 0 1 0 0 0 0 0 1 0 0 0 0
0 1 0 0 0 0 0 1 1 1 1 0 0 1 1 1 1 0 0 1 0 0 0 0
0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0
";
    let bits: Vec<u32> = feep
        .split_whitespace()
        .skip(2)
        .map(|bit| 1 - bit.parse::<u32>().unwrap())
        .collect();
    check(
        "feep.pbm",
        format!("P1\n# feep.pbm\n{feep}").as_bytes(),
        &picture(24, &bits, 1, "grey"),
    );
    let ppm = "P3
# feep.ppm
4 4
15
 0  0  0    0  0  0    0  0  0   15  0 15
 0  0  0    0 15  7    0  0  0    0  0  0
 0  0  0    0  0  0    0 15  7    0  0  0
15  0 15    0  0  0    0  0  0    0  0  0
";
    let mut want = Rgba::filled(4, 4, [0, 0, 0, 255]);
    for (at, pixel) in [
        (3, [255, 0, 255, 255]),
        (5, [0, 255, 119, 255]),
        (10, [0, 255, 119, 255]),
        (12, [255, 0, 255, 255]),
    ] {
        want.pixels[at] = pixel;
    }
    check("feep.ppm", ppm.as_bytes(), &want);
}

#[test]
fn whitespace_and_comments_in_the_header() {
    // White space is "space, CR, LF, TAB, VT, or FF"; "#" starts a comment
    // that goes up to, but does not include, the next CR or LF.
    let values = samples(6, 255, 101);
    let want = picture(3, &values, 255, "grey");
    let raster = raw(&values, 255);
    for header in [
        "P5 3 2 255\n",
        "P5\t3\r2\x0b255\x0c",
        "P5\n\n  3 \n\t 2\r\n255 ",
        "P5\n#\n3 2\n255\n",
        "P5\n# made by # hand 9 9 9\n3 # wide\n2\n#a\n#b\n255\n",
        "P5#c\n3#c\r2#c\n255\n",
        // The LF that ends the comment is the one that ends the header.
        "P5\n3 2\n255# the last\n",
    ] {
        check(&format!("header {header:?}"), &file(header, &raster), &want);
    }
    let bits = [1, 0, 0, 1, 1, 1];
    let want = picture(3, &bits.map(|bit| 1 - bit), 1, "grey");
    for header in ["P4 3 2\n", "P4\n# x\n3 2 ", "P4\n3 2# x\n"] {
        let bytes = file(header, &[0b1000_0000, 0b1110_0000]);
        check(&format!("header {header:?}"), &bytes, &want);
    }
}

#[test]
fn rasters_that_look_like_text() {
    // After the maxval stands "a single whitespace character": what follows is
    // the raster, even if it looks like white space or a comment.
    for raster in [*b"\n\n \t\r\n", *b"#abc\nx", *b"\r\n#\n12", *b"P5\n3 2"] {
        let values = raster.map(u32::from);
        let want = picture(3, &values, 255, "grey");
        for end in ["\n", " ", "\r", "\t"] {
            let bytes = file(&format!("P5\n3 2\n255{end}"), &raster);
            check(&format!("raster {raster:?} after {end:?}"), &bytes, &want);
        }
    }
}

#[test]
fn only_the_first_of_several_pictures() {
    // "A PGM file consists of a sequence of one or more PGM images."
    let values = samples(6, 255, 102);
    let one = file("P5\n3 2\n255\n", &raw(&values, 255));
    let other = file("P6\n1 1\n255\n", &[1, 2, 3]);
    let want = picture(3, &values, 255, "grey");
    check("two pictures", &[one.clone(), other].concat(), &want);
    check(
        "junk after the raster",
        &[&one[..], b"junk"].concat(),
        &want,
    );
    // Plain PBM: "You can put any junk you want after the raster, if it starts
    // with a white space character."
    check(
        "junk after a plain raster",
        b"P1\n2 1\n10\nany junk 1 1 0",
        &picture(2, &[0, 1], 1, "grey"),
    );
}

fn pam(width: u32, height: u32, depth: u32, maxval: u32, kind: &str) -> String {
    format!(
        "P7\nWIDTH {width}\nHEIGHT {height}\nDEPTH {depth}\nMAXVAL {maxval}\nTUPLTYPE {kind}\nENDHDR\n"
    )
}

#[test]
fn arbitrary_maps() {
    for maxval in MAXVALS {
        for (kind, tuple, depth) in [
            ("grey", "GRAYSCALE", 1),
            ("grey alpha", "GRAYSCALE_ALPHA", 2),
            ("rgb", "RGB", 3),
            ("rgb alpha", "RGB_ALPHA", 4),
        ] {
            let values = samples(9 * 5 * depth, maxval, 103 + u64::from(maxval));
            let want = picture(9, &values, maxval, kind);
            let bytes = file(&pam(9, 5, depth, maxval, tuple), &raw(&values, maxval));
            check(&format!("P7 {tuple} maxval {maxval}"), &bytes, &want);
        }
    }
    // "in the PBM format, a sample value of zero means white, but in PAM, zero
    // means black", one byte a sample.
    let values = samples(45, 1, 104);
    let bytes = file(&pam(9, 5, 1, 1, "BLACKANDWHITE"), &raw(&values, 1));
    check("P7 BLACKANDWHITE", &bytes, &picture(9, &values, 1, "grey"));
    let values = samples(90, 1, 105);
    let bytes = file(&pam(9, 5, 2, 1, "BLACKANDWHITE_ALPHA"), &raw(&values, 1));
    check(
        "P7 BLACKANDWHITE_ALPHA",
        &bytes,
        &picture(9, &values, 1, "grey alpha"),
    );
}

#[test]
fn arbitrary_map_headers() {
    // Lines in any order, comment lines, empty lines, tokens "delimited by
    // white space", and white space around the tuple type.
    let values = samples(2 * 3 * 4, 255, 106);
    let raster = raw(&values, 255);
    let want = picture(2, &values, 255, "rgb alpha");
    for header in [
        "P7\nTUPLTYPE RGB_ALPHA\nMAXVAL 255\nDEPTH 4\nHEIGHT 3\nWIDTH 2\nENDHDR\n",
        "P7\n# WIDTH 9\nWIDTH 2\n\n#\nHEIGHT 3\n  \nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n",
        "P7\nWIDTH   2\nHEIGHT\t3\n DEPTH 4 \nMAXVAL 255\nTUPLTYPE   RGB_ALPHA  \nENDHDR\n",
    ] {
        check(&format!("header {header:?}"), &file(header, &raster), &want);
    }
    // The raster starts right after the newline.
    let raster = *b"\n#ENDHDR\n P7";
    let want = picture(4, &raster.map(u32::from), 255, "rgb");
    let bytes = file(&pam(4, 1, 3, 255, "RGB"), &raster);
    check("P7 raster like text", &bytes, &want);

    // "it is good practice to accept a depth that is too great and just ignore
    // the higher numbered planes."
    let values = samples(7 * 2 * 6, 255, 107);
    let bytes = file(&pam(7, 2, 6, 255, "RGB"), &raw(&values, 255));
    let colors: Vec<u32> = values.chunks(6).flat_map(|s| [s[0], s[1], s[2]]).collect();
    check_if_read("RGB with depth 6", &bytes, &picture(7, &colors, 255, "rgb"));
    // No tuple type is "the null string", which gives the planes no meaning;
    // one and three can only be guessed as grey and RGB.
    for (depth, kind) in [(1, "grey"), (3, "rgb")] {
        let values = samples(6 * depth, 255, 108);
        let header = format!("P7\nWIDTH 3\nHEIGHT 2\nDEPTH {depth}\nMAXVAL 255\nENDHDR\n");
        let bytes = file(&header, &raw(&values, 255));
        check_if_read("no tuple type", &bytes, &picture(3, &values, 255, kind));
    }
}

#[test]
fn broken_files() {
    for bytes in [
        &b"P5\n0 2\n255\n"[..],
        b"P5\n2 0\n255\n",
        b"P5\n-3 2\n255\nabcdef",
        b"P5\n3 2\n0\nabcdef",
        b"P5\n3 2\n65536\nabcdefabcdef",
        b"P5\nthree 2\n255\nabcdef",
        b"P5\n3 2\n",
        b"P5\n",
        b"P5",
        b"P5\n99999999999999999999 2\n255\nabcdef",
        b"P5\n4294967295 4294967295\n255\nabcdef",
        b"P5\n4294967297 1\n255\nabcdef",
        b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 1\nMAXVAL 255\nTUPLTYPE GRAYSCALE\n\x05",
        b"P7\nHEIGHT 1\nDEPTH 1\nMAXVAL 255\nTUPLTYPE GRAYSCALE\nENDHDR\n\x05",
        b"P7\nWIDTH 1\nDEPTH 1\nMAXVAL 255\nTUPLTYPE GRAYSCALE\nENDHDR\n\x05",
        b"P7\nWIDTH 1\nHEIGHT 1\nMAXVAL 255\nTUPLTYPE GRAYSCALE\nENDHDR\n\x05",
        b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 1\nTUPLTYPE GRAYSCALE\nENDHDR\n\x05",
        b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 0\nMAXVAL 255\nTUPLTYPE GRAYSCALE\nENDHDR\n\x05",
        b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 1\nMAXVAL 65536\nTUPLTYPE GRAYSCALE\nENDHDR\n\x05\x05",
        // Fewer planes than the tuple type needs.
        b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 2\nMAXVAL 255\nTUPLTYPE RGB\nENDHDR\n\x05\x05",
    ] {
        let name = String::from_utf8_lossy(bytes).into_owned();
        check_refused(&format!("netpbm {name:?}"), bytes);
    }
    // Samples above the maxval, junk in plain rasters, rasters cut short, and
    // an unknown tuple type.
    for bytes in [
        &b"P5\n3 2\n7\n\xff\x09\x08\x07\x00\xff"[..],
        b"P5\n2 1\n300\n\xff\xff\x00\x01",
        b"P2\n3 2\n15\n1 2 3 4 5 99999999999999999999",
        b"P2\n3 2\n15\n1 2 x 4 5 6",
        b"P2\n3 2\n15\n1 -2 3 4 5 6",
        b"P2\n3 2\n15\n1 2 3",
        b"P1\n3 2\n1 2 1 0 1 1",
        b"P1\n3 2\n10",
        b"P4\n9 2\n\x01",
        b"P6\n3 2\n255\nab",
        b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 1\nMAXVAL 255\nTUPLTYPE stars\nENDHDR\n\x05",
        b"P7\nWIDTH 1\nHEIGHT 1\nDEPTH 4000000000\nMAXVAL 65535\nTUPLTYPE RGB\nENDHDR\n\x05",
        // A thumbnail of xv, which shares the "P7".
        b"P7 332\n#XVVERSION:Version 2.28\n#END_OF_COMMENTS\n2 1 255\n\x05\x06",
    ] {
        let name = String::from_utf8_lossy(bytes).into_owned();
        check_survives(&format!("netpbm {name:?}"), bytes);
    }
}
