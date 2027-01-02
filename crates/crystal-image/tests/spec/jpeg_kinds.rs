//! The less common kinds of JPEG: every sampling, scan order, colour layout
//! and header T.81 allows, and decoding at a reduced size. spec/jpeg.rs has the
//! usual ones, and explains the tolerances.

use crystal_image::{Orientation, decode_jpeg_reduced, decode_picture, jpeg_size, picture_size};

use crate::common::*;
use crate::fax::MsbWriter;

/// A component whose 8x8 blocks each have one level.
struct Component<'a> {
    id: u8,
    sampling: (u32, u32),
    /// Quantisation table 0 to 3.
    table: u8,
    /// The level of the block in a column and row.
    level: &'a dyn Fn(u32, u32) -> u8,
}

/// Steps of the four tables; the DC coefficient is eight times the level.
const STEPS: [u16; 4] = [8, 4, 2, 1];

struct Flat<'a> {
    width: u32,
    height: u32,
    /// SOF0 or, for more tables and larger steps, SOF1.
    frame: u8,
    components: Vec<Component<'a>>,
    /// Indices of the components in each scan.
    scans: Vec<Vec<usize>>,
    restart: u16,
    /// Segments right after the start of image.
    segments: Vec<u8>,
    /// B.2.5: the frame header says 0 lines, and a DNL segment after the first
    /// scan tells the number.
    late_height: bool,
}

impl<'a> Flat<'a> {
    fn new(width: u32, height: u32, components: Vec<Component<'a>>) -> Self {
        let all = (0..components.len()).collect();
        Self {
            width,
            height,
            frame: 0xc0,
            components,
            scans: vec![all],
            restart: 0,
            segments: Vec::new(),
            late_height: false,
        }
    }

    fn file(&self) -> Vec<u8> {
        let mut out = vec![0xff, 0xd8];
        out.extend(&self.segments);
        for (id, step) in STEPS.iter().enumerate() {
            // Two tables of bytes, and (B.2.4.1) in SOF1 two of 16-bit words.
            let wide = self.frame == 0xc1 && id >= 2;
            out.extend([0xff, 0xdb, 0, if wide { 131 } else { 67 }]);
            out.push(u8::from(wide) << 4 | id as u8);
            for _ in 0..64 {
                out.extend(&step.to_be_bytes()[usize::from(!wide)..]);
            }
        }
        let declared = if self.late_height { 0 } else { self.height };
        let count = self.components.len() as u8;
        out.extend([0xff, self.frame, 0, 8 + 3 * count, 8]);
        out.extend((declared as u16).to_be_bytes());
        out.extend((self.width as u16).to_be_bytes());
        out.push(count);
        for component in &self.components {
            let (h, v) = component.sampling;
            out.extend([component.id, (h << 4 | v) as u8, component.table]);
        }
        // DC categories 0 to 11 are their own 4-bit codes; AC has only the end
        // of block, one bit. Both tables in one segment, under two numbers.
        let table = if self.frame == 0xc1 { 3 } else { 1 };
        for id in [0, table] {
            out.extend([0xff, 0xc4, 0, 2 + 17 + 12 + 17 + 1, id]);
            out.extend([0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend(0..12);
            out.push(0x10 | id);
            out.extend([1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        }
        if self.restart > 0 {
            out.extend([0xff, 0xdd, 0, 4]);
            out.extend(self.restart.to_be_bytes());
        }
        for (number, scan) in self.scans.iter().enumerate() {
            out.extend([0xff, 0xda, 0, 6 + 2 * scan.len() as u8, scan.len() as u8]);
            for &at in scan {
                let table = if at == 0 { 0 } else { table };
                out.extend([self.components[at].id, table << 4 | table]);
            }
            out.extend([0, 63, 0]);
            self.scan(&mut out, scan);
            if number == 0 && self.late_height {
                out.extend([0xff, 0xdc, 0, 4]);
                out.extend((self.height as u16).to_be_bytes());
            }
        }
        out.extend([0xff, 0xd9]);
        out
    }

    /// Section A.2: with several components, a unit has h x v blocks of each;
    /// with one, it is a single block, and only blocks the component needs.
    fn scan(&self, out: &mut Vec<u8>, scan: &[usize]) {
        let largest = |pick: fn((u32, u32)) -> u32| {
            self.components
                .iter()
                .map(|c| pick(c.sampling))
                .max()
                .unwrap()
        };
        let (h_max, v_max) = (largest(|s| s.0), largest(|s| s.1));
        let mut units: Vec<Vec<(usize, u32, u32)>> = Vec::new();
        if let [only] = *scan {
            let (h, v) = self.components[only].sampling;
            let across = (self.width * h).div_ceil(h_max).div_ceil(8);
            let down = (self.height * v).div_ceil(v_max).div_ceil(8);
            for y in 0..down {
                units.extend((0..across).map(|x| vec![(only, x, y)]));
            }
        } else {
            for y in 0..self.height.div_ceil(8 * v_max) {
                for x in 0..self.width.div_ceil(8 * h_max) {
                    let mut unit = Vec::new();
                    for &at in scan {
                        let (h, v) = self.components[at].sampling;
                        for row in 0..v {
                            unit.extend((0..h).map(|column| (at, x * h + column, y * v + row)));
                        }
                    }
                    units.push(unit);
                }
            }
        }
        let mut bits = MsbWriter::default();
        let mut previous = [0; 4];
        let flush = |bits: &mut MsbWriter, out: &mut Vec<u8>| {
            bits.fill_with_ones();
            for byte in std::mem::take(&mut bits.bytes) {
                out.push(byte);
                if byte == 0xff {
                    out.push(0);
                }
            }
            *bits = MsbWriter::default();
        };
        for (number, unit) in units.iter().enumerate() {
            let interval = usize::from(self.restart);
            if interval > 0 && number > 0 && number % interval == 0 {
                flush(&mut bits, out);
                out.extend([0xff, 0xd0 + ((number / interval - 1) % 8) as u8]);
                previous = [0; 4];
            }
            for &(at, x, y) in unit {
                let component = &self.components[at];
                let step = i32::from(STEPS[usize::from(component.table)]);
                let level = i32::from((component.level)(x, y));
                let coefficient = (level - 128) * 8 / step;
                let difference = coefficient - previous[at];
                previous[at] = coefficient;
                let category = 32 - difference.unsigned_abs().leading_zeros();
                bits.number(category, 4);
                if category > 0 {
                    let value = difference - i32::from(difference < 0);
                    bits.number(value as u32 & ((1 << category) - 1), category as usize);
                }
                bits.put("0");
            }
        }
        flush(&mut bits, out);
    }
}

/// Levels that differ from block to block; blocks beyond the picture too.
fn varied(seed: u32) -> impl Fn(u32, u32) -> u8 {
    move |x, y| ((x * 67 + y * 41 + seed * 29) % 256) as u8
}

/// JFIF 1.02: "Conversion to and from RGB".
fn rgb(y: u8, cb: u8, cr: u8) -> [u8; 4] {
    let (y, cb, cr) = (f64::from(y), f64::from(cb) - 128.0, f64::from(cr) - 128.0);
    [
        y + 1.402 * cr,
        y - 0.344_136 * cb - 0.714_136 * cr,
        y + 1.772 * cb,
        255.0,
    ]
    .map(|v| v.round().clamp(0.0, 255.0) as u8)
}

fn adobe(transform: u8) -> Vec<u8> {
    // T.872 6.5.3: "Adobe", version 100, two flags words, the transform.
    let mut out = vec![0xff, 0xee, 0, 14];
    out.extend(b"Adobe\0\x64\0\0\0\0");
    out.push(transform);
    out
}

#[test]
fn every_combination_of_sampling_factors() {
    // T.81 A.1.1: factors 1 to 4 on each side, for each component by itself;
    // a component has ceil(X * H / Hmax) samples across. An interleaved unit
    // has at most ten blocks (B.2.3). Components that are enlarged have one
    // level all over, since the way of enlarging them is not specified.
    let factors: Vec<(u32, u32)> = (1..=4).flat_map(|h| (1..=4).map(move |v| (h, v))).collect();
    let mut failures = Vec::new();
    let mut count = 0;
    for &first in &factors {
        for &second in &factors {
            for &third in &factors {
                let all = [first, second, third];
                let blocks: u32 = all.iter().map(|(h, v)| h * v).sum();
                if blocks > 10 {
                    continue;
                }
                count += 1;
                let h_max = all.iter().map(|s| s.0).max().unwrap();
                let v_max = all.iter().map(|s| s.1).max().unwrap();
                let level = |at: usize| {
                    let full = all[at] == (h_max, v_max);
                    move |x: u32, y: u32| {
                        if full {
                            varied(at as u32)(x, y)
                        } else {
                            [90, 150, 100][at]
                        }
                    }
                };
                let levels = [level(0), level(1), level(2)];
                let (width, height) = (h_max * 8 + 5, v_max * 8 + 3);
                let components = (0..3)
                    .map(|at| Component {
                        id: at as u8 + 1,
                        sampling: all[at],
                        table: 0,
                        level: &levels[at],
                    })
                    .collect();
                let want = Rgba::from_fn(width, height, |x, y| {
                    let v = |at: usize| levels[at](x / 8, y / 8);
                    rgb(v(0), v(1), v(2))
                });
                let bytes = Flat::new(width, height, components).file();
                let result = std::panic::catch_unwind(|| {
                    check_still_within(&format!("jpeg sampling {all:?}"), &bytes, &want, 1);
                });
                if result.is_err() {
                    failures.push(all);
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {count} combinations: {:?}",
        failures.len(),
        &failures[..failures.len().min(12)]
    );
}

#[test]
fn scans_apart() {
    // A.2.2: in a scan of one component its sampling factors do not count,
    // and it has no padding blocks beyond ceil(samples / 8).
    let levels = [varied(3), varied(4), varied(5)];
    let component = |at: usize, sampling| Component {
        id: [7, 0, 255][at], // any numbers (B.2.2)
        sampling,
        table: at as u8,
        level: &levels[at],
    };
    let full = Rgba::from_fn(43, 27, |x, y| {
        let v = |at: usize| levels[at](x / 8, y / 8);
        rgb(v(0), v(1), v(2))
    });
    for scans in [
        vec![vec![0], vec![1], vec![2]],
        vec![vec![0], vec![1, 2]],
        vec![vec![0, 1], vec![2]],
        vec![vec![0, 1, 2]],
        vec![vec![2], vec![0], vec![1]],
    ] {
        for restart in [0, 1, 4] {
            for sampling in [(1, 1), (2, 1)] {
                let components = (0..3).map(|at| component(at, sampling)).collect();
                let mut flat = Flat::new(43, 27, components);
                // All factors alike, so nothing is subsampled; but then a
                // scan of several components orders its blocks by units.
                flat.scans.clone_from(&scans);
                flat.restart = restart;
                let name = format!("jpeg scans {scans:?} restart {restart} {sampling:?}");
                check_still_within(&name, &flat.file(), &full, 1);
            }
        }
    }
    // One grey component with factors of its own.
    for sampling in [(1, 1), (2, 2), (4, 1), (3, 4)] {
        let flat = Flat::new(43, 27, vec![component(0, sampling)]);
        let want = Rgba::from_fn(43, 27, |x, y| {
            let v = levels[0](x / 8, y / 8);
            [v, v, v, 255]
        });
        check_still(&format!("jpeg grey {sampling:?}"), &flat.file(), &want);
    }
}

#[test]
fn extended_sequential() {
    // SOF1 with 8 bits: up to four tables of each kind, and 16-bit steps.
    let levels = [varied(6), varied(7), varied(8)];
    let components = (0..3)
        .map(|at| Component {
            id: at as u8 + 1,
            sampling: (1, 1),
            table: at as u8 + 1,
            level: &levels[at],
        })
        .collect();
    let mut flat = Flat::new(30, 30, components);
    flat.frame = 0xc1;
    let want = Rgba::from_fn(30, 30, |x, y| {
        let v = |at: usize| levels[at](x / 8, y / 8);
        rgb(v(0), v(1), v(2))
    });
    check_still_within("jpeg extended", &flat.file(), &want, 1);
}

#[test]
fn extreme_sizes() {
    // B.2.2: 1 to 65535 on each side.
    let level = varied(9);
    for (width, height) in [(65_535, 1), (1, 65_535), (1, 1), (8, 8), (9, 8), (8, 9)] {
        let component = Component {
            id: 1,
            sampling: (1, 1),
            table: 0,
            level: &level,
        };
        let want = Rgba::from_fn(width, height, |x, y| {
            let v = level(x / 8, y / 8);
            [v, v, v, 255]
        });
        let bytes = Flat::new(width, height, vec![component]).file();
        check_still(&format!("jpeg {width}x{height}"), &bytes, &want);
        assert_eq!(picture_size(&bytes), Some((width, height)));
        assert_eq!(jpeg_size(&bytes), Some((width, height)));
    }
}

#[test]
fn number_of_lines_given_later() {
    // B.2.5. Few decoders read this; whichever does has to do it right.
    let level = varied(10);
    let component = Component {
        id: 1,
        sampling: (1, 1),
        table: 0,
        level: &level,
    };
    let mut flat = Flat::new(20, 20, vec![component]);
    flat.late_height = true;
    if let Ok(picture) = decode_picture(&flat.file(), MAX_PIXELS) {
        let want = Rgba::from_fn(20, 20, |x, y| {
            let v = level(x / 8, y / 8);
            [v, v, v, 255]
        });
        assert_image("jpeg DNL", picture.image(), &want, 0);
    }
}

#[test]
fn colors_told_by_the_adobe_marker() {
    // T.872: transform 0 is RGB or CMYK as they are, 1 is YCbCr, 2 is YCCK.
    // Adobe programs store CMYK inverted, 255 for no ink. For YCCK, T.872
    // takes R = 255 - C and so on before converting to YCbCr, and leaves K:
    // so YCbCr gives 255 less the stored C, M and Y.
    let levels = [varied(11), varied(12), varied(13)];
    let three = |transform| {
        let components = (0..3)
            .map(|at| Component {
                id: at as u8 + 1,
                sampling: (1, 1),
                table: 0,
                level: &levels[at],
            })
            .collect();
        let mut flat = Flat::new(50, 40, components);
        flat.segments = adobe(transform);
        flat.file()
    };
    let at = |x: u32, y: u32| [0, 1, 2].map(|c: usize| levels[c](x / 8, y / 8));
    let plain = Rgba::from_fn(50, 40, |x, y| {
        let [r, g, b] = at(x, y);
        [r, g, b, 255]
    });
    check_still_within("jpeg adobe rgb", &three(0), &plain, 0);
    let converted = Rgba::from_fn(50, 40, |x, y| {
        let [a, b, c] = at(x, y);
        rgb(a, b, c)
    });
    check_still_within("jpeg adobe ycbcr", &three(1), &converted, 1);

    // Four components. How inks mix is left open, so black is none or full,
    // or (CMYK) alone.
    for transform in [0, 2] {
        let black = |x: u32, y: u32| match (x + y) % 3 {
            0 => 0,
            1 => 255,
            _ => 60 + (y * 20) as u8,
        };
        let ink = |channel: usize| {
            let levels = &levels;
            move |x: u32, y: u32| match ((x + y) % 3, transform, channel) {
                // No ink but black: 255 stored, so 0 before YCbCr.
                (2, 2, 0) => 0,
                (2, 2, _) => 128,
                (2, _, _) => 255,
                _ => levels[channel](x, y),
            }
        };
        let inks = [ink(0), ink(1), ink(2)];
        let mut components: Vec<Component> = (0..3)
            .map(|at| Component {
                id: at as u8 + 1,
                sampling: (1, 1),
                table: 0,
                level: &inks[at],
            })
            .collect();
        components.push(Component {
            id: 4,
            sampling: (1, 1),
            table: 0,
            level: &black,
        });
        let mut flat = Flat::new(50, 40, components);
        flat.segments = adobe(transform);
        let want = Rgba::from_fn(50, 40, |x, y| {
            let (x, y) = (x / 8, y / 8);
            let k = black(x, y);
            let [r, g, b, _] = match (k, transform) {
                (0, _) => [0; 4],
                (_, 0) => [inks[0](x, y), inks[1](x, y), inks[2](x, y), 255],
                _ => rgb(inks[0](x, y), inks[1](x, y), inks[2](x, y)).map(|v| 255 - v),
            };
            if k == 0 || k == 255 {
                [r, g, b, 255]
            } else {
                [k, k, k, 255]
            }
        });
        check_still_within(
            &format!("jpeg four components, transform {transform}"),
            &flat.file(),
            &want,
            1,
        );
    }
}

/// An APP1 segment with an Exif block of one directory.
fn exif(big: bool, orientation: u16, first: u32) -> Vec<u8> {
    let short = |v: u16| {
        if big {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    };
    let long = |v: u32| {
        if big {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    };
    let mut tiff = if big { b"MM" } else { b"II" }.to_vec();
    tiff.extend(short(42));
    tiff.extend(long(first));
    tiff.resize(first as usize, 0xee);
    // ImageDescription, Orientation, ResolutionUnit.
    tiff.extend(short(3));
    for (tag, kind, count, value) in [
        (0x010e, 2, 3, [b'a', b'b', 0, 0]),
        (0x0112, 3, 1, {
            let [a, b] = short(orientation);
            [a, b, 0, 0]
        }),
        (0x0128, 3, 1, {
            let [a, b] = short(2);
            [a, b, 0, 0]
        }),
    ] {
        tiff.extend(short(tag));
        tiff.extend(short(kind));
        tiff.extend(long(count));
        tiff.extend(value);
    }
    tiff.extend(long(0));
    let mut out = vec![0xff, 0xe1];
    out.extend((tiff.len() as u16 + 8).to_be_bytes());
    out.extend(b"Exif\0\0");
    out.extend(tiff);
    out
}

#[test]
fn exif_orientations() {
    let level = varied(14);
    let file = |segments: Vec<u8>| {
        let component = Component {
            id: 1,
            sampling: (1, 1),
            table: 0,
            level: &level,
        };
        let mut flat = Flat::new(30, 20, vec![component]);
        flat.segments = segments;
        flat.file()
    };
    let jfif = b"\xff\xe0\0\x10JFIF\0\x01\x02\0\0\x01\0\x01\0\0".to_vec();
    let mut xmp = vec![0xff, 0xe1, 0, 38];
    xmp.extend(b"http://ns.adobe.com/xap/1.0/\0<x:x/>\0");
    for value in 0..=9u16 {
        // Values outside 1 to 8 are reserved: upright.
        let valid = if (1..=8).contains(&value) {
            value as u8
        } else {
            1
        };
        for big in [false, true] {
            for (first, before) in [
                (8, vec![]),
                (26, vec![]),
                (8, jfif.clone()),
                (8, xmp.clone()),
            ] {
                let bytes = file([before, exif(big, value, first)].concat());
                let picture = decode("jpeg exif", &bytes);
                let want = Orientation::from_exif(valid);
                assert_eq!(
                    (
                        picture.orientation.quarter_turns,
                        picture.orientation.mirrored
                    ),
                    (want.quarter_turns, want.mirrored),
                    "orientation {value}, big {big}, directory at {first}"
                );
                assert_eq!(picture_size(&bytes), Some((30, 20)));
                let reduced = decode_jpeg_reduced(&bytes, MAX_PIXELS, 1).unwrap();
                assert_eq!(reduced.orientation, valid, "orientation {value}");
            }
        }
    }
    let plain = decode_jpeg_reduced(&file(jfif), MAX_PIXELS, 1).unwrap();
    assert_eq!(plain.orientation, 1, "no Exif");
    // Damaged Exif does not take the picture away.
    let whole = exif(true, 6, 8);
    for at in 4..whole.len() {
        let mut damaged = whole.clone();
        damaged[at] = 0xff;
        assert!(decode_picture(&file(damaged), MAX_PIXELS).is_ok(), "{at}");
        let mut short = whole[..at].to_vec();
        short[2..4].copy_from_slice(&(at as u16 - 2).to_be_bytes());
        assert!(decode_picture(&file(short), MAX_PIXELS).is_ok(), "{at}");
    }
}

#[test]
fn sampling_of_real_files() {
    // Four quadrants of different chroma under one luma pattern. Compared
    // where the way of enlarging chroma makes no difference: 5 pixels off the
    // borders between them.
    for name in [
        "2x1",
        "1x2",
        "2x2",
        "4x1",
        "1x4",
        "4x2",
        "2x4",
        "2x2_2x1_1x2",
        "4x1_2x1_1x1",
        "2x2_1x1_2x2",
    ] {
        let name = format!("jpeg_sample_{name}");
        let want = expected(&format!("{name}.png"));
        let picture = decode(&name, &data(&format!("{name}.jpg")));
        let image = picture.image();
        assert_eq!((image.width, image.height), (want.width, want.height));
        let mut worst = 0;
        for (at, (got, want)) in image.pixels.iter().zip(&want.pixels).enumerate() {
            let (x, y) = (at as u32 % image.width, at as u32 / image.width);
            if x.abs_diff(64) > 5 && y.abs_diff(32) > 5 {
                let want = premultiply(*want).to_be_bytes();
                let off = got
                    .to_be_bytes()
                    .iter()
                    .zip(want)
                    .map(|(&a, b)| a.abs_diff(b))
                    .max();
                worst = worst.max(off.unwrap());
            }
        }
        // Within the quadrants chroma is flat but for its rounding, which
        // interpolation spreads: one step more than without subsampling.
        assert!(worst <= 4, "{name}: off by {worst}");
    }
}

#[track_caller]
fn check_fixture(name: &str, want: &str, tolerance: u8) {
    let want = expected(&format!("{want}.png"));
    let bytes = data(&format!("{name}.jpg"));
    assert_eq!(picture_size(&bytes), Some((want.width, want.height)));
    let picture = decode(name, &bytes);
    assert_image(name, picture.image(), &want, tolerance);
}

#[test]
fn other_real_files() {
    check_fixture("jpeg_wide_steps", "jpeg_wide_steps", 3);
    check_fixture("jpeg_optimized", "jpeg_optimized", 3);
    check_fixture("jpeg_grey_sample_2x2", "jpeg_grey_sample_2x2", 1);
    check_fixture("jpeg_rgb", "jpeg_rgb", 1);
}

#[test]
fn scan_scripts() {
    // Sequential scans one component at a time; progressive ones (annex G) by
    // spectral selection, by up to four steps of successive approximation, and
    // a file whose later scans never came: what is missing is zero.
    for name in ["separate", "luma_apart", "spectral", "approximation"] {
        check_fixture(&format!("jpeg_scans_{name}_1x1"), "jpeg_scans_1x1", 3);
        check_fixture(&format!("jpeg_scans_{name}_2x2"), "jpeg_scans_2x2", 40);
    }
    check_fixture("jpeg_scans_unfinished_1x1", "jpeg_scans_unfinished_1x1", 3);
}

#[test]
fn processes_not_read_are_refused() {
    // Arithmetic coding, lossless, and 12-bit files are out of scope: an
    // error, not noise.
    for name in [
        "arithmetic",
        "arithmetic_progressive",
        "lossless",
        "12_bits",
    ] {
        check_refused(name, &data(&format!("jpeg_no_{name}.jpg")));
    }
    // Frame types of T.81 table B.1 besides SOF0, 1 and 2.
    let level = varied(15);
    let component = Component {
        id: 1,
        sampling: (1, 1),
        table: 0,
        level: &level,
    };
    let mut flat = Flat::new(20, 20, vec![component]);
    for frame in [0xc3, 0xc5, 0xc6, 0xc7, 0xc9, 0xca, 0xcb, 0xcd, 0xce, 0xcf] {
        flat.frame = frame;
        check_refused(&format!("jpeg frame {frame:#x}"), &flat.file());
    }
}

/// Each pixel the average of the `reduce` x `reduce` pixels it stands for,
/// fewer at the right and bottom edges.
fn averaged(image: &Rgba, reduce: u32) -> Rgba {
    Rgba::from_fn(
        image.width.div_ceil(reduce),
        image.height.div_ceil(reduce),
        |x, y| {
            let mut sums = [0u32; 4];
            let mut count = 0;
            for y in (y * reduce..(y + 1) * reduce).filter(|&y| y < image.height) {
                for x in (x * reduce..(x + 1) * reduce).filter(|&x| x < image.width) {
                    let pixel = image.at(x, y);
                    (0..4).for_each(|c| sums[c] += u32::from(pixel[c]));
                    count += 1;
                }
            }
            sums.map(|sum| ((sum + count / 2) / count) as u8)
        },
    )
}

#[test]
fn reduced_flat_blocks() {
    // Exact, whatever way the average is taken: an eighth is one pixel for
    // each block.
    let levels = [varied(16), varied(17), varied(18)];
    let components = || {
        (0..3)
            .map(|at| Component {
                id: at as u8 + 1,
                sampling: (1, 1),
                table: 0,
                level: &levels[at],
            })
            .collect()
    };
    for (width, height) in [(64, 48), (61, 43), (1, 1), (9, 17), (8, 7)] {
        let want = Rgba::from_fn(width, height, |x, y| {
            let v = |at: usize| levels[at](x / 8, y / 8);
            rgb(v(0), v(1), v(2))
        });
        let mut flat = Flat::new(width, height, components());
        for scans in [vec![vec![0, 1, 2]], vec![vec![0], vec![1], vec![2]]] {
            flat.scans = scans;
            let bytes = flat.file();
            // "other values are taken as the next lower one"
            for (reduce, taken) in [
                (1, 1),
                (2, 2),
                (3, 2),
                (4, 4),
                (5, 4),
                (7, 4),
                (8, 8),
                (9, 8),
                (1000, 8),
            ] {
                let name = format!("jpeg {width}x{height} reduced by {reduce}");
                let small = decode_jpeg_reduced(&bytes, MAX_PIXELS, reduce)
                    .unwrap_or_else(|error| panic!("{name}: {error}"));
                assert_image(&name, &small.image, &averaged(&want, taken), 1);
                assert_eq!(small.orientation, 1);
                // "max_pixels still bounds the full size."
                let size = (width * height) as usize;
                assert!(decode_jpeg_reduced(&bytes, size, reduce).is_ok(), "{name}");
                assert!(
                    decode_jpeg_reduced(&bytes, size - 1, reduce).is_err(),
                    "{name}"
                );
            }
        }
    }
}

#[test]
fn reduced_real_files() {
    for (name, tolerance) in [
        ("jpeg_444", 3),
        ("jpeg_grey", 2),
        ("jpeg_restart", 3),
        ("jpeg_optimized", 3),
        ("jpeg_rgb", 3),
        ("jpeg_420", 6),
        ("jpeg_422", 6),
    ] {
        let want = expected(&format!("{name}.png"));
        for reduce in [2, 4, 8] {
            let what = format!("{name} reduced by {reduce}");
            let small =
                decode_jpeg_reduced(&data(&format!("{name}.jpg")), MAX_PIXELS, reduce).unwrap();
            assert_image(&what, &small.image, &averaged(&want, reduce), tolerance);
        }
    }
    // "of the picture's frequencies the output can show, for progressive and
    // multi-scan files": the block without its higher frequencies, averaged.
    for (name, tolerance) in [("jpeg_progressive_grey", 2), ("jpeg_progressive_444", 255)] {
        let want = expected(&format!("{name}.png"));
        for reduce in [2, 4, 8] {
            let what = format!("{name} reduced by {reduce}");
            let mut small =
                decode_jpeg_reduced(&data(&format!("{name}.jpg")), MAX_PIXELS, reduce).unwrap();
            let image = &mut small.image;
            let size = (want.width.div_ceil(reduce), want.height.div_ceil(reduce));
            assert_eq!((image.width, image.height), size, "{what}");
            let mut want = averaged(&without_high_frequencies(&want, 8 / reduce), reduce);
            // Blocks that stick out of the picture hold pixels nobody sees.
            let (right, bottom) = (75 / 8 * 8 / reduce, 61 / 8 * 8 / reduce);
            for (at, pixel) in want.pixels.iter_mut().enumerate() {
                let at = at as u32;
                if at % size.0 >= right || at / size.0 >= bottom {
                    *pixel = [0; 4];
                    image.pixels[at as usize] = 0;
                }
            }
            assert_image(&what, image, &want, tolerance);
            // Colours that were cut off at 0 or 255 cannot be taken apart
            // again, so the colour picture is held to its mean.
            let off: u64 = image
                .pixels
                .iter()
                .zip(&want.pixels)
                .flat_map(|(got, want)| {
                    let want = premultiply(*want).to_be_bytes();
                    let got = got.to_be_bytes();
                    (0..4).map(move |c| u64::from(got[c].abs_diff(want[c])))
                })
                .sum();
            let mean = off as f64 / (3 * want.pixels.len()) as f64;
            assert!(mean < 1.5, "{what}: mean {mean}");
        }
    }
}

/// Sets all but the lowest `keep` x `keep` DCT coefficients (T.81 A.3.3) of
/// every whole block to zero.
fn without_high_frequencies(image: &Rgba, keep: u32) -> Rgba {
    let wave = |at: u32, frequency: u32| {
        let scale: f64 = if frequency == 0 { 0.125 } else { 0.25 };
        let angle = f64::from((2 * at + 1) * frequency) * std::f64::consts::PI / 16.0;
        scale.sqrt() * angle.cos()
    };
    let mut out = image.clone();
    for (left, top) in
        (0..image.width / 8).flat_map(|x| (0..image.height / 8).map(move |y| (x * 8, y * 8)))
    {
        for channel in 0..3 {
            let mut sums = [0.0; 64];
            for (u, v) in (0..keep).flat_map(|u| (0..keep).map(move |v| (u, v))) {
                let mut coefficient = 0.0;
                for (x, y) in (0..8).flat_map(|x| (0..8).map(move |y| (x, y))) {
                    let sample = f64::from(image.at(left + x, top + y)[channel]);
                    coefficient += sample * wave(x, u) * wave(y, v);
                }
                for (at, sum) in sums.iter_mut().enumerate() {
                    *sum += coefficient * wave(at as u32 % 8, u) * wave(at as u32 / 8, v);
                }
            }
            for (at, sum) in sums.iter().enumerate() {
                let (x, y) = (left + at as u32 % 8, top + at as u32 / 8);
                let pixel = &mut out.pixels[(y * image.width + x) as usize];
                pixel[channel] = sum.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

#[test]
fn sizes_without_decoding() {
    let level = varied(19);
    let component = Component {
        id: 1,
        sampling: (1, 1),
        table: 0,
        level: &level,
    };
    let bytes = Flat::new(300, 200, vec![component]).file();
    assert_eq!(jpeg_size(&bytes), Some((300, 200)));
    let frame = bytes
        .windows(2)
        .position(|pair| pair == [0xff, 0xc0])
        .unwrap();
    assert_eq!(jpeg_size(&bytes[..frame]), None, "no frame header yet");
    assert_eq!(jpeg_size(&bytes[..frame + 19]), Some((300, 200)));
    assert_eq!(jpeg_size(b""), None);
    assert_eq!(jpeg_size(b"\x89PNG\r\n\x1a\n"), None);
    assert_eq!(jpeg_size(&data("jpeg_progressive_420.jpg")), Some((75, 61)));
}

#[test]
fn ends_of_files() {
    let level = varied(20);
    let component = Component {
        id: 1,
        sampling: (1, 1),
        table: 0,
        level: &level,
    };
    let want = Rgba::from_fn(30, 20, |x, y| {
        let v = level(x / 8, y / 8);
        [v, v, v, 255]
    });
    let bytes = Flat::new(30, 20, vec![component]).file();
    // Cameras append previews and more after the end of image.
    let longer = [&bytes[..], b"\xff\xd8\xff trailing \xff\xd9"].concat();
    check_still("jpeg with more after its end", &longer, &want);
    // All the data without the end marker: nothing is missing.
    let picture = decode("jpeg without its end", &bytes[..bytes.len() - 2]);
    assert_image("jpeg without its end", picture.image(), &want, 0);
}
