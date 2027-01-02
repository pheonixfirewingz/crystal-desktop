//! BMP, as Microsoft documents BITMAPFILEHEADER, BITMAPCOREHEADER,
//! BITMAPINFOHEADER, BITMAPV4HEADER, BITMAPV5HEADER and "Bitmap Compression".

use crystal_image::picture_size;

use crate::common::*;

const RGB: u32 = 0;
const RLE8: u32 = 1;
const RLE4: u32 = 2;
const BITFIELDS: u32 = 3;

/// The file header, a DIB header, whatever stands between that and the pixels
/// (masks, colour table), and the pixels.
fn file(dib: &[u8], between: &[u8], pixels: &[u8]) -> Vec<u8> {
    let offset = 14 + dib.len() + between.len();
    let mut out = b"BM".to_vec();
    out.extend(((offset + pixels.len()) as u32).to_le_bytes());
    out.extend([0; 4]);
    out.extend((offset as u32).to_le_bytes());
    [&out, dib, between, pixels].concat()
}

/// BITMAPINFOHEADER.
fn info(
    width: i32,
    height: i32,
    bits: u16,
    compression: u32,
    size: usize,
    colors: usize,
) -> Vec<u8> {
    let mut out = 40u32.to_le_bytes().to_vec();
    out.extend(width.to_le_bytes());
    out.extend(height.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(bits.to_le_bytes());
    for field in [compression, size as u32, 2835, 2835, colors as u32, 0] {
        out.extend(field.to_le_bytes());
    }
    out
}

/// Pads each row to a multiple of four bytes; `rows` come in stored order.
fn padded(rows: impl Iterator<Item = Vec<u8>>) -> Vec<u8> {
    rows.flat_map(|mut row| {
        row.resize(row.len().next_multiple_of(4), 0);
        row
    })
    .collect()
}

fn table(colors: usize) -> Vec<[u8; 4]> {
    (0..colors as u32)
        .map(|i| {
            [
                (i * 83 + 9) as u8,
                (i * 47) as u8,
                (i * 29 + 100) as u8,
                255,
            ]
        })
        .collect()
}

/// RGBQUAD entries: blue, green, red, and a reserved byte.
fn quads(table: &[[u8; 4]]) -> Vec<u8> {
    table
        .iter()
        .flat_map(|&[r, g, b, _]| [b, g, r, 0])
        .collect()
}

fn indexed(width: u32, height: u32, colors: u32, seed: u64) -> (Vec<u8>, Rgba) {
    let mut random = Random::new(seed);
    let indices: Vec<u8> = (0..width * height)
        .map(|_| random.below(colors) as u8)
        .collect();
    let table = table(colors as usize);
    let image = Rgba::new(
        width,
        height,
        indices
            .iter()
            .map(|&index| table[usize::from(index)])
            .collect(),
    );
    (indices, image)
}

#[test]
fn palettes() {
    // 1, 4 and 8 bits, the leftmost pixel in the highest bits; rows bottom up,
    // or top down when the height is negative.
    for (bits, colors) in [(1, 2), (4, 16), (4, 5), (8, 256), (8, 31)] {
        for width in [1, 7, 8, 9, 33] {
            let (indices, image) = indexed(width, 6, colors, 90);
            let rows: Vec<Vec<u8>> = indices
                .chunks(width as usize)
                .map(|row| {
                    let per_byte = 8 / usize::from(bits);
                    let pack = |group: &[u8]| {
                        let packed = group
                            .iter()
                            .fold(0u32, |sum, &index| sum << bits | u32::from(index));
                        (packed << ((per_byte - group.len()) * usize::from(bits))) as u8
                    };
                    row.chunks(per_byte).map(pack).collect()
                })
                .collect();
            let quads = quads(&table(colors as usize));
            // biClrUsed 0 means a full table.
            let used = if colors == 1 << bits {
                0
            } else {
                colors as usize
            };
            let name = format!("bmp {bits} bits {colors} colors width {width}");
            let up = padded(rows.iter().rev().cloned());
            let dib = info(width as i32, 6, bits, RGB, up.len(), used);
            check_still(&name, &file(&dib, &quads, &up), &image);
            let down = padded(rows.into_iter());
            let dib = info(width as i32, -6, bits, RGB, 0, used);
            check_still(
                &format!("{name} top down"),
                &file(&dib, &quads, &down),
                &image,
            );
        }
    }
}

fn opaque_noise(width: u32, height: u32) -> Rgba {
    let mut image = noise(width, height, 91);
    image.pixels.iter_mut().for_each(|pixel| pixel[3] = 255);
    image
}

fn stored(image: &Rgba, pixel: impl Fn([u8; 4]) -> Vec<u8>) -> Vec<u8> {
    padded(
        image
            .pixels
            .chunks(image.width as usize)
            .rev()
            .map(|row| row.iter().flat_map(|&p| pixel(p)).collect()),
    )
}

#[test]
fn truecolor() {
    for width in 1..=5 {
        let image = opaque_noise(width, 3);
        let pixels = stored(&image, |[r, g, b, _]| vec![b, g, r]);
        check_still(
            &format!("bmp 24 bits width {width}"),
            &file(&info(width as i32, 3, 24, RGB, 0, 0), &[], &pixels),
            &image,
        );
        // "The high byte in each DWORD is not used", so it is no alpha.
        for high in [0, 123] {
            let pixels = stored(&image, |[r, g, b, _]| vec![b, g, r, high]);
            let name = format!("bmp 32 bits width {width} high byte {high}");
            check_still(
                &name,
                &file(&info(width as i32, 3, 32, RGB, 0, 0), &[], &pixels),
                &image,
            );
        }
    }
}

#[test]
fn sixteen_bits() {
    // Five bits a channel with BI_RGB; masks say otherwise. Widening 5 or 6
    // bits to 8 is not specified: v * 255 / max rounded, or repeating the high
    // bits, differ by one step.
    let widen = |value: u32, max: u32| ((value * 510 + max) / (2 * max)) as u8;
    let mut random = Random::new(92);
    for width in [1, 2, 3, 8] {
        let words: Vec<u16> = (0..width * 4).map(|_| random.next() as u16).collect();
        let picture = |masks: [(u32, u32); 3]| {
            let pixels = words.iter().map(|&word| {
                let [r, g, b] =
                    masks.map(|(shift, max)| widen(u32::from(word) >> shift & max, max));
                [r, g, b, 255]
            });
            Rgba::new(width, 4, pixels.collect())
        };
        let rows = padded(
            words
                .chunks(width as usize)
                .rev()
                .map(|row| row.iter().flat_map(|w| w.to_le_bytes()).collect()),
        );
        let five = [(10, 31), (5, 31), (0, 31)];
        let six = [(11, 31), (5, 63), (0, 31)];
        let masks = |masks: [u32; 3]| {
            masks
                .iter()
                .flat_map(|mask| mask.to_le_bytes())
                .collect::<Vec<u8>>()
        };
        let plain = info(width as i32, 4, 16, RGB, 0, 0);
        let fields = info(width as i32, 4, 16, BITFIELDS, 0, 0);
        check_still_within("bmp 16 bits", &file(&plain, &[], &rows), &picture(five), 1);
        check_still_within(
            "bmp 555 masks",
            &file(&fields, &masks([0x7c00, 0x3e0, 0x1f]), &rows),
            &picture(five),
            1,
        );
        check_still_within(
            "bmp 565 masks",
            &file(&fields, &masks([0xf800, 0x7e0, 0x1f]), &rows),
            &picture(six),
            1,
        );
    }
}

#[test]
fn thirty_two_bit_masks() {
    // Any contiguous masks: here red lowest, with a gap below green.
    let image = opaque_noise(5, 4);
    let pixels = stored(&image, |[r, g, b, _]| vec![r, 0xff, g, b]);
    let masks: Vec<u8> = [0xffu32, 0xff_0000, 0xff00_0000]
        .iter()
        .flat_map(|mask| mask.to_le_bytes())
        .collect();
    check_still(
        "bmp 32 bit masks",
        &file(&info(5, 4, 32, BITFIELDS, 0, 0), &masks, &pixels),
        &image,
    );
}

#[test]
fn alpha_mask_of_the_v4_and_v5_headers() {
    // bV5AlphaMask: "Color mask that specifies the alpha component of each
    // pixel." The masks are part of these headers.
    let image = noise(6, 5, 93);
    let pixels = stored(&image, |[r, g, b, a]| vec![b, g, r, a]);
    for size in [108usize, 124] {
        let mut dib = info(6, 5, 32, BITFIELDS, 0, 0);
        dib[0] = size as u8;
        for mask in [0xff_0000u32, 0xff00, 0xff, 0xff00_0000] {
            dib.extend(mask.to_le_bytes());
        }
        dib.extend(b"BGRs"); // LCS_sRGB
        dib.resize(size, 0);
        check_still(
            &format!("bmp alpha, {size} byte header"),
            &file(&dib, &[], &pixels),
            &image,
        );
    }
}

#[test]
fn core_header() {
    // BITMAPCOREHEADER: 12 bytes, 16-bit sizes, three-byte table entries.
    let (indices, image) = indexed(5, 4, 16, 94);
    let dib = [&12u32.to_le_bytes()[..], &[5, 0, 4, 0, 1, 0, 4, 0]].concat();
    let triples: Vec<u8> = table(16)
        .iter()
        .flat_map(|&[r, g, b, _]| [b, g, r])
        .collect();
    let rows = indices
        .chunks(5)
        .rev()
        .map(|row| vec![row[0] << 4 | row[1], row[2] << 4 | row[3], row[4] << 4]);
    let bytes = file(&dib, &triples, &padded(rows));
    check_still("bmp core header", &bytes, &image);
    assert_eq!(picture_size(&bytes), Some((5, 4)));
}

/// Checks a run-length picture; `None` marks pixels the stream leaves out,
/// whose colour is not specified.
#[track_caller]
fn check_rle(name: &str, compression: u32, width: u32, rows: &[Vec<Option<u8>>], stream: &[u8]) {
    let bits = if compression == RLE8 { 8 } else { 4 };
    let colors = table(1 << bits);
    let dib = info(
        width as i32,
        rows.len() as i32,
        bits,
        compression,
        stream.len(),
        0,
    );
    let picture = decode(name, &file(&dib, &quads(&colors), stream));
    let image = picture.image();
    assert_eq!(
        (image.width, image.height),
        (width, rows.len() as u32),
        "{name}"
    );
    for (y, row) in rows.iter().enumerate() {
        for (x, cell) in row.iter().enumerate() {
            if let Some(index) = cell {
                let got = image.pixels[y * width as usize + x];
                assert_eq!(
                    got,
                    premultiply(colors[usize::from(*index)]),
                    "{name} at ({x}, {y})"
                );
            }
        }
    }
}

fn cells(indices: &[u8]) -> Vec<Option<u8>> {
    indices.iter().map(|&index| Some(index)).collect()
}

#[test]
fn run_length_8() {
    // The example of "Bitmap Compression", completed to a 14x3 picture. The
    // stream starts at the bottom row; the delta moves 5 right and 1 up.
    let stream = [
        3, 4, 5, 6, 0, 3, 0x45, 0x56, 0x67, 0, 2, 0x78, 0, 2, 5, 1, 2, 0x78, 0, 0, 9, 0x1e, 0, 1,
    ];
    let bottom = [&[4, 4, 4, 6, 6, 6, 6, 6, 0x45, 0x56, 0x67, 0x78, 0x78][..]].concat();
    let mut bottom = cells(&bottom);
    bottom.resize(20, None);
    let mut middle = vec![None; 18];
    middle.extend(cells(&[0x78, 0x78]));
    let mut top = cells(&[0x1e; 9]);
    top.resize(20, None);
    check_rle(
        "bmp rle8 example",
        RLE8,
        20,
        &[top, middle, bottom],
        &stream,
    );

    // Absolute runs of odd and even length, padded to 16 bits.
    let stream = [
        0, 5, 1, 2, 3, 4, 5, 0, 0, 4, 9, 8, 7, 6, 0, 0, 9, 200, 0, 0, 0, 1,
    ];
    let rows = [cells(&[200; 9]), cells(&[1, 2, 3, 4, 5, 9, 8, 7, 6])];
    check_rle("bmp rle8 absolute", RLE8, 9, &rows, &stream);
}

#[test]
fn run_length_4() {
    // The document's example; an odd run ends in the middle of a byte.
    let stream = [
        3, 4, 5, 6, 0, 6, 0x45, 0x56, 0x67, 0, 4, 0x78, 0, 2, 5, 1, 4, 0x78, 0, 0, 9, 0x1e, 0, 1,
    ];
    let mut bottom = cells(&[0, 4, 0, 0, 6, 0, 6, 0, 4, 5, 5, 6, 6, 7, 7, 8, 7, 8]);
    bottom.resize(27, None);
    let mut middle = vec![None; 23];
    middle.extend(cells(&[7, 8, 7, 8]));
    let mut top = cells(&[1, 14, 1, 14, 1, 14, 1, 14, 1]);
    top.resize(27, None);
    check_rle(
        "bmp rle4 example",
        RLE4,
        27,
        &[top, middle, bottom],
        &stream,
    );
}

#[test]
fn broken_files() {
    let (_, image) = indexed(4, 4, 16, 95);
    let pixels = stored(&image, |[r, g, b, _]| vec![b, g, r]);
    let good = file(&info(4, 4, 24, RGB, 0, 0), &[], &pixels);
    check_still("bmp good", &good, &image);
    assert_eq!(picture_size(&good), Some((4, 4)));
    assert_eq!(
        picture_size(&file(&info(4, -4, 24, RGB, 0, 0), &[], &pixels)),
        Some((4, 4))
    );
    let mut wrong = good.clone();
    wrong[0] = b'X';
    check_refused("bmp magic", &wrong);
    check_refused(
        "bmp zero width",
        &file(&info(0, 4, 24, RGB, 0, 0), &[], &pixels),
    );
    for (name, dib) in [
        ("negative width", info(-4, 4, 24, RGB, 0, 0)),
        ("lowest height", info(4, i32::MIN, 24, RGB, 0, 0)),
        ("huge", info(i32::MAX, i32::MAX, 32, RGB, 0, 0)),
        ("odd depth", info(4, 4, 23, RGB, 0, 0)),
        ("unknown compression", info(4, 4, 24, 77, 0, 0)),
        ("many colours", info(4, 4, 8, RGB, 0, usize::MAX)),
        ("no colours", info(4, 4, 8, RLE8, 48, 0)),
        ("top down runs", info(4, -4, 8, RLE8, 48, 0)),
    ] {
        check_survives(&format!("bmp {name}"), &file(&dib, &[], &pixels));
    }
    // Runs and deltas that leave the picture.
    let quads = quads(&table(256));
    for stream in [
        vec![255, 1, 255, 1, 0, 1],
        vec![0, 2, 200, 200, 9, 9, 0, 1],
        vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 5],
        vec![0, 200, 1],
    ] {
        check_survives(
            "bmp wild runs",
            &file(&info(4, 4, 8, RLE8, stream.len(), 0), &quads, &stream),
        );
    }
}

/// Scales `value` of a field with the greatest value `max` to 8 bits.
fn widened(value: u32, max: u32) -> u8 {
    ((u64::from(value) * 510 + u64::from(max)) / (2 * u64::from(max))) as u8
}

/// BITMAPV4HEADER (108) or BITMAPV5HEADER (124) with masks for red, green,
/// blue and alpha.
fn long_header(size: usize, mut dib: Vec<u8>, masks: [u32; 4]) -> Vec<u8> {
    dib[0] = size as u8;
    dib.extend(masks.iter().flat_map(|mask| mask.to_le_bytes()));
    dib.extend(b"BGRs");
    dib.resize(size, 0);
    dib
}

#[test]
fn masks_of_every_width_and_place() {
    // "bits set in each DWORD mask must be contiguous and should not overlap
    // the bits of another mask. All the bits in the pixel do not need to be
    // used." So any width and order goes. Widening to 8 bits is one step apart
    // at most between scaling and repeating the bits.
    let layouts: [(u16, [u32; 4]); 12] = [
        (16, [0x0f00, 0x00f0, 0x000f, 0xf000]),
        (16, [0xf000, 0x0f00, 0x00f0, 0x000f]),
        (16, [0x7c00, 0x03e0, 0x001f, 0x8000]),
        (16, [0xf800, 0x07c0, 0x003e, 0x0001]),
        (16, [0x0007, 0x0038, 0x01c0, 0x7e00]),
        (16, [0x0001, 0x0002, 0x0004, 0]),
        (16, [0xe000, 0x1c00, 0x0300, 0x00ff]),
        (32, [0x3ff0_0000, 0x000f_fc00, 0x0000_03ff, 0xc000_0000]),
        (32, [0x0000_03ff, 0x000f_fc00, 0x3ff0_0000, 0xc000_0000]),
        (32, [0xff00_0000, 0x00ff_0000, 0x0000_ff00, 0x0000_00ff]),
        (32, [0x0000_f800, 0x0000_07e0, 0x0000_001f, 0xffff_0000]),
        (32, [0x7f80_0000, 0x003f_c000, 0x0000_0ff0, 0]),
    ];
    let mut random = Random::new(96);
    for (bits, masks) in layouts {
        let words: Vec<u32> = (0..7 * 5).map(|_| random.next()).collect();
        let field = |word: u32, mask: u32| {
            let shift = mask.trailing_zeros();
            widened((word & mask) >> shift, mask >> shift)
        };
        let rows = |unused: u32| {
            padded(words.chunks(7).rev().map(|row| {
                row.iter()
                    .flat_map(|word| {
                        let bytes = (word | unused).to_le_bytes();
                        bytes[..usize::from(bits) / 8].to_vec()
                    })
                    .collect()
            }))
        };
        let picture = |alpha: bool| {
            let pixels = words.iter().map(|&word| {
                let a = if alpha && masks[3] != 0 {
                    field(word, masks[3])
                } else {
                    255
                };
                [
                    field(word, masks[0]),
                    field(word, masks[1]),
                    field(word, masks[2]),
                    a,
                ]
            });
            Rgba::new(7, 5, pixels.collect())
        };
        let name = format!("bmp masks {bits} {masks:x?}");
        let dib = info(7, 5, bits, BITFIELDS, 0, 0);
        let three: Vec<u8> = masks[..3]
            .iter()
            .flat_map(|mask| mask.to_le_bytes())
            .collect();
        // Three masks give no alpha: the other bits mean nothing.
        let unused = !(masks[0] | masks[1] | masks[2]);
        let bytes = file(&dib, &three, &rows(unused));
        check_still_within(&name, &bytes, &picture(false), 1);
        for size in [108, 124] {
            let dib = long_header(size, dib.clone(), masks);
            let bytes = file(&dib, &[], &rows(0));
            // One step in a colour and one in alpha can add up.
            check_still_within(&format!("{name} {size}"), &bytes, &picture(true), 2);
        }
    }
}

#[test]
fn long_headers_with_other_depths() {
    // V4 and V5 headers with palettes, runs, and 24 bits. Color tables follow
    // the whole header.
    let (indices, image) = indexed(9, 4, 16, 97);
    let quads = quads(&table(16));
    let rows = || indices.chunks(9).rev();
    let eight = padded(rows().map(<[u8]>::to_vec));
    let four = padded(rows().map(|row| {
        row.chunks(2)
            .map(|pair| pair[0] << 4 | pair.get(1).copied().unwrap_or(0))
            .collect()
    }));
    let runs: Vec<u8> = rows()
        .flat_map(|row| {
            let runs = row.iter().flat_map(|&index| [1, index]);
            runs.chain([0, 0]).collect::<Vec<u8>>()
        })
        .chain([0, 1])
        .collect();
    let plain = stored(&image, |[r, g, b, _]| vec![b, g, r]);
    for size in [108, 124] {
        for (name, dib, between, pixels) in [
            ("8 bits", info(9, 4, 8, RGB, 0, 16), &quads[..], &eight),
            ("4 bits", info(9, 4, 4, RGB, 0, 0), &quads, &four),
            ("rle8", info(9, 4, 8, RLE8, runs.len(), 16), &quads, &runs),
            ("24 bits", info(9, 4, 24, RGB, 0, 0), &[], &plain),
        ] {
            let dib = long_header(size, dib, [0; 4]);
            let mut bytes = file(&dib, between, pixels);
            if size == 124 {
                // A colour profile after the pixels (bV5ProfileData).
                bytes.extend([0xaa; 50]);
            }
            check_still(&format!("bmp {name}, {size} byte header"), &bytes, &image);
        }
    }
}

#[test]
fn core_header_depths() {
    // BITMAPCOREINFO: tables of three-byte entries, always full, for 1, 4 and
    // 8 bits; and 24 bits without one.
    for (bits, colors) in [(1u16, 2u32), (4, 16), (8, 256)] {
        let (indices, image) = indexed(13, 5, colors, 98);
        let per_byte = 8 / usize::from(bits);
        let rows = padded(indices.chunks(13).rev().map(|row| {
            row.chunks(per_byte)
                .map(|group| {
                    let packed = group
                        .iter()
                        .fold(0u32, |sum, &i| sum << bits | u32::from(i));
                    (packed << ((per_byte - group.len()) * usize::from(bits))) as u8
                })
                .collect()
        }));
        let dib = [
            &12u32.to_le_bytes()[..],
            &[13, 0, 5, 0, 1, 0, bits as u8, 0],
        ]
        .concat();
        let triples: Vec<u8> = table(colors as usize)
            .iter()
            .flat_map(|&[r, g, b, _]| [b, g, r])
            .collect();
        check_still(
            &format!("bmp core header {bits} bits"),
            &file(&dib, &triples, &rows),
            &image,
        );
    }
    let image = opaque_noise(6, 3);
    let dib = [&12u32.to_le_bytes()[..], &[6, 0, 3, 0, 1, 0, 24, 0]].concat();
    let pixels = stored(&image, |[r, g, b, _]| vec![b, g, r]);
    check_still("bmp core header 24 bits", &file(&dib, &[], &pixels), &image);
}

#[test]
fn where_the_pixels_are() {
    // bfOffBits: "The offset, in bytes, from the beginning of the
    // BITMAPFILEHEADER structure to the bitmap bits." Whatever lies between is
    // skipped, such as the optional table of a 24-bit bitmap.
    let image = opaque_noise(5, 5);
    let pixels = stored(&image, |[r, g, b, _]| vec![b, g, r]);
    let dib = info(5, 5, 24, RGB, 0, 3);
    let bytes = file(&dib, &quads(&table(3)), &pixels);
    check_still("bmp table of a 24 bit bitmap", &bytes, &image);
    let bytes = file(&info(5, 5, 24, RGB, 0, 0), &[0xee; 77], &pixels);
    check_still("bmp gap before the pixels", &bytes, &image);
    let (indices, indexed) = indexed(8, 5, 256, 99);
    let rows = padded(indices.chunks(8).rev().map(<[u8]>::to_vec));
    let between = [quads(&table(256)), vec![0xee; 10]].concat();
    let bytes = file(&info(8, 5, 8, RGB, 0, 0), &between, &rows);
    check_still("bmp gap after the table", &bytes, &indexed);
    // bfSize is often wrong, and biPlanes and the resolution change nothing.
    let mut bytes = file(&info(5, 5, 24, RGB, 0, 0), &[], &pixels);
    bytes[2..6].fill(0);
    check_still("bmp no file size", &bytes, &image);
    bytes[38..46].fill(0);
    check_still("bmp no resolution", &bytes, &image);
}

#[test]
fn run_length_modes() {
    // Every count of the encoded mode and of the absolute mode, which is
    // "zero-padded to end on a 16-bit word boundary".
    for (compression, width) in [(RLE8, 255usize), (RLE4, 255)] {
        let mut rows = Vec::new();
        let mut stream = Vec::new();
        for count in 1..=255usize {
            let mut row = Vec::new();
            let pair = [(count % 16) as u8, (count * 7 % 16) as u8];
            let both = pair[0] << 4 | pair[1];
            let absolute = width - count;
            if compression == RLE8 {
                stream.extend([count as u8, both]);
                row.extend(vec![both; count]);
            } else {
                stream.extend([count as u8, both]);
                row.extend((0..count).map(|at| pair[at % 2]));
            }
            if absolute < 3 {
                stream.extend([absolute as u8, 0x33].repeat(usize::from(absolute > 0)));
                let index = if compression == RLE8 { 0x33 } else { 3 };
                row.extend(vec![index; absolute]);
            } else {
                stream.extend([0, absolute as u8]);
                let limit = if compression == RLE8 { 256 } else { 16 };
                let indices: Vec<u8> = (0..absolute).map(|at| (at * 5 % limit) as u8).collect();
                let mut packed: Vec<u8> = if compression == RLE8 {
                    indices.clone()
                } else {
                    indices
                        .chunks(2)
                        .map(|two| two[0] << 4 | two.get(1).copied().unwrap_or(0))
                        .collect()
                };
                packed.resize(packed.len().next_multiple_of(2), 0);
                stream.extend(packed);
                row.extend(indices);
            }
            stream.extend([0, 0]);
            rows.insert(0, cells(&row));
        }
        // The last end of line is not needed before the end of bitmap.
        stream.truncate(stream.len() - 2);
        stream.extend([0, 1]);
        let name = format!("bmp rle {compression} counts");
        check_rle(&name, compression, width as u32, &rows, &stream);
    }
}

#[test]
fn run_length_deltas_and_early_ends() {
    // A delta over whole rows, one of nothing, and an end of bitmap before the
    // top.
    let blank = |width: usize| vec![None; width];
    let mut second = vec![None; 6];
    second.extend(cells(&[9, 9]));
    let mut first = cells(&[5, 5, 5]);
    first.resize(8, None);
    let rows = [blank(8), second, blank(8), first];
    let stream = [3, 5, 0, 2, 3, 2, 0, 2, 0, 0, 2, 9, 0, 1];
    check_rle("bmp rle8 deltas", RLE8, 8, &rows, &stream);
    // Without the end of bitmap the file is broken: refused or shown so far.
    let stopped = &stream[..stream.len() - 2];
    let dib = info(8, 4, 8, RLE8, stopped.len(), 0);
    check_survives(
        "bmp rle8 without an end",
        &file(&dib, &quads(&table(256)), stopped),
    );
    // A full row and then an end of line: only one row further.
    let rows = [cells(&[2; 4]), cells(&[1; 4])];
    check_rle(
        "bmp rle8 full rows",
        RLE8,
        4,
        &rows,
        &[4, 1, 0, 0, 4, 2, 0, 0, 0, 1],
    );
}

#[test]
fn headers_the_documents_do_not_have() {
    // 52 and 56 bytes (masks in the header, seen in files of Adobe programs)
    // and OS/2 2.x (64): read right or refused.
    let image = noise(6, 5, 100);
    let mut opaque = image.clone();
    opaque.pixels.iter_mut().for_each(|pixel| pixel[3] = 255);
    let pixels = stored(&image, |[r, g, b, a]| vec![b, g, r, a]);
    let masks = [0xff_0000u32, 0xff00, 0xff, 0xff00_0000]
        .map(u32::to_le_bytes)
        .concat();
    let opaque_pixels = stored(&image, |[r, g, b, _]| vec![b, g, r]);
    for (size, bits, compression, extra, pixels, want) in [
        (52u8, 32, BITFIELDS, masks[..12].to_vec(), &pixels, &opaque),
        (56, 32, BITFIELDS, masks.clone(), &pixels, &image),
        (64, 24, RGB, vec![0; 24], &opaque_pixels, &opaque),
    ] {
        let mut dib = info(6, 5, bits, compression, 0, 0);
        dib[0] = size;
        dib.extend(extra);
        if let Ok(picture) = crystal_image::decode_picture(&file(&dib, &[], pixels), MAX_PIXELS) {
            assert_image(&format!("bmp {size} byte header"), picture.image(), want, 0);
        }
    }
}
