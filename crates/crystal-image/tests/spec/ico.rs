//! ICO and CUR, by Microsoft's "Icons" (ico.html). PNG pictures came with
//! Windows Vista, alpha in 32-bit bitmaps with Windows XP; where the document
//! is silent on those, comments say what is common.

use crystal_image::{
    PictureFormat, decode_icon, decode_icon_resource, decode_picture, picture_size,
};

use crate::common::*;
use crate::png_apng::{RGBA, ihdr, png, png_chunk, zlib};

/// One picture of an icon file.
#[derive(Clone)]
struct Entry {
    width: u32,
    height: u32,
    bits: u16,
    data: Vec<u8>,
}

/// ICONDIR and its ICONDIRENTRY list, then the pictures. For cursors (type 2)
/// the planes and the bit count hold the hot spot instead.
fn file(kind: u16, entries: &[Entry]) -> Vec<u8> {
    let mut out = [0u16, kind, entries.len() as u16]
        .map(u16::to_le_bytes)
        .concat();
    let mut offset = 6 + 16 * entries.len();
    for entry in entries {
        // "Width, in pixels, of the image" in one byte: 256 is written as 0.
        out.extend([entry.width as u8, entry.height as u8]);
        let colors = if entry.bits < 8 { 1 << entry.bits } else { 0 };
        out.extend([colors, 0]);
        let fields = if kind == 2 { [3, 5] } else { [1, entry.bits] };
        out.extend(fields.map(u16::to_le_bytes).concat());
        out.extend((entry.data.len() as u32).to_le_bytes());
        out.extend((offset as u32).to_le_bytes());
        offset += entry.data.len();
    }
    entries
        .iter()
        .for_each(|entry| out.extend(entry.data.iter()));
    out
}

/// Rows from the bottom up, each filled up to four bytes.
fn padded(rows: impl DoubleEndedIterator<Item = Vec<u8>>) -> Vec<u8> {
    rows.rev()
        .flat_map(|mut row| {
            row.resize(row.len().next_multiple_of(4), 0);
            row
        })
        .collect()
}

fn pack(row: &[u32], bits: u32) -> Vec<u8> {
    row.chunks((8 / bits) as usize)
        .map(|group| {
            let packed = group.iter().fold(0, |sum, &index| sum << bits | index);
            (packed << (8 - bits * group.len() as u32)) as u8
        })
        .collect()
}

/// ICONIMAGE: "biHeight ... specifies the combined height of the XOR and AND
/// masks", the colour table, the XOR rows, and the AND rows with 1 bit each.
fn image(width: u32, height: u32, bits: u16, table: &[u8], xor: &[u8], and: &[bool]) -> Entry {
    let mut data = 40u32.to_le_bytes().to_vec();
    data.extend(width.to_le_bytes());
    data.extend((2 * height).to_le_bytes());
    data.extend(1u16.to_le_bytes());
    data.extend(bits.to_le_bytes());
    data.extend([0; 4]);
    data.extend((xor.len() as u32).to_le_bytes());
    data.extend([0; 16]);
    data.extend(table);
    data.extend(xor);
    let mask: Vec<u32> = and.iter().map(|&clear| u32::from(clear)).collect();
    data.extend(padded(mask.chunks(width as usize).map(|row| pack(row, 1))));
    Entry {
        width,
        height,
        bits,
        data,
    }
}

/// An icon with random colours and a random AND mask. Where the mask has a 1
/// the XOR colour is black, which leaves the screen as it is: transparent. (A
/// 1 with another colour inverts the screen, which no picture can hold.)
fn random_icon(width: u32, height: u32, bits: u16, seed: u64) -> (Entry, Rgba) {
    let mut random = Random::new(seed);
    let clear: Vec<bool> = (0..width * height).map(|_| random.below(3) == 0).collect();
    let columns = width as usize;
    let mut want = Rgba::transparent(width, height);
    if bits <= 8 {
        let mut table: Vec<[u8; 4]> = (0..1 << bits)
            .map(|_| [random.byte(), random.byte(), random.byte(), 255])
            .collect();
        table[0] = [0, 0, 0, 255];
        let indices: Vec<u32> = clear
            .iter()
            .map(|&clear| if clear { 0 } else { random.below(1 << bits) })
            .collect();
        for (at, pixel) in want.pixels.iter_mut().enumerate() {
            if !clear[at] {
                *pixel = table[indices[at] as usize];
            }
        }
        let quads: Vec<u8> = table.iter().flat_map(|c| [c[2], c[1], c[0], 0]).collect();
        let xor = padded(
            indices
                .chunks(columns)
                .map(|row| pack(row, u32::from(bits))),
        );
        return (image(width, height, bits, &quads, &xor, &clear), want);
    }
    let mut stored = Vec::new();
    for (at, pixel) in want.pixels.iter_mut().enumerate() {
        if !clear[at] {
            *pixel = random.pixel();
            // Fully clear pixels all have the mask.
            pixel[3] = if bits == 32 { pixel[3].max(1) } else { 255 };
        }
        let [r, g, b, a] = *pixel;
        stored.push(match bits {
            16 => {
                let five = |v: u8| u16::from(v >> 3);
                let widened = |v: u8| ((u32::from(v >> 3) * 510 + 31) / 62) as u8;
                if !clear[at] {
                    *pixel = [widened(r), widened(g), widened(b), 255];
                }
                (five(r) << 10 | five(g) << 5 | five(b))
                    .to_le_bytes()
                    .to_vec()
            }
            24 => vec![b, g, r],
            _ => vec![b, g, r, a],
        });
    }
    let xor = padded(stored.chunks(columns).map(|row| row.concat()));
    (image(width, height, bits, &[], &xor, &clear), want)
}

fn png_entry(image: &Rgba) -> Entry {
    let mut rows = Vec::new();
    for row in image.pixels.chunks(image.width as usize) {
        rows.push(0);
        rows.extend(row.iter().flatten());
    }
    Entry {
        width: image.width,
        height: image.height,
        bits: 32,
        data: png(&[
            ihdr(image.width, image.height, 8, RGBA, 0),
            png_chunk(b"IDAT", &zlib(&rows)),
        ]),
    }
}

#[track_caller]
fn check(name: &str, bytes: &[u8], want: &Rgba, tolerance: u8) {
    let format = PictureFormat::sniff(&bytes[..bytes.len().min(512)], None);
    assert!(matches!(format, Some(PictureFormat::Ico)), "{name}: sniff");
    let size = Some((want.width, want.height));
    assert_eq!(picture_size(bytes), size, "{name}");
    check_still_within(&format!("ico {name}"), bytes, want, tolerance);
    let icon = decode_icon(bytes, want.width, MAX_PIXELS).unwrap();
    assert_image(name, &icon, want, tolerance);
}

#[test]
fn every_depth() {
    for bits in [1, 4, 8, 16, 24, 32] {
        for (width, height) in [(16, 16), (32, 32), (48, 48), (20, 20), (1, 1), (33, 7)] {
            for kind in [1, 2] {
                let (entry, want) = random_icon(width, height, bits, 110 + u64::from(bits));
                let name = format!("{bits} bits {width}x{height} type {kind}");
                // Five bits to eight: rounding or repeating bits.
                let tolerance = u8::from(bits == 16);
                let bytes = file(kind, std::slice::from_ref(&entry));
                check(&name, &bytes, &want, tolerance);
                let resource = decode_icon_resource(&entry.data, MAX_PIXELS).unwrap();
                assert_image(&name, &resource, &want, tolerance);
            }
        }
    }
}

#[test]
fn largest_size() {
    // A width byte of 0 stands for 256.
    for bits in [4, 32] {
        let (entry, want) = random_icon(256, 256, bits, 111);
        check(
            &format!("256 with {bits} bits"),
            &file(1, &[entry]),
            &want,
            0,
        );
    }
    let want = noise(256, 256, 112);
    check("256 as PNG", &file(1, &[png_entry(&want)]), &want, 0);
}

#[test]
fn png_pictures() {
    for side in [16, 33, 64] {
        let want = noise(side, side, 113);
        let entry = png_entry(&want);
        let bytes = file(1, std::slice::from_ref(&entry));
        check(&format!("png {side}"), &bytes, &want, 0);
        let resource = decode_icon_resource(&entry.data, MAX_PIXELS).unwrap();
        assert_image("png resource", &resource, &want, 0);
    }
}

#[test]
fn thirty_two_bits_without_alpha() {
    // Programs from before Windows XP left the fourth byte 0 everywhere; then
    // the AND mask decides alone, as the document has it.
    let mut random = Random::new(114);
    let clear: Vec<bool> = (0..256).map(|_| random.below(2) == 0).collect();
    let mut want = Rgba::transparent(16, 16);
    let mut stored = Vec::new();
    for (pixel, &clear) in want.pixels.iter_mut().zip(&clear) {
        if !clear {
            let [r, g, b, _] = random.pixel();
            *pixel = [r, g, b, 255];
        }
        stored.push([pixel[2], pixel[1], pixel[0], 0]);
    }
    let xor = padded(stored.chunks(16).map(|row| row.concat()));
    let entry = image(16, 16, 32, &[], &xor, &clear);
    check("no alpha", &file(1, &[entry]), &want, 0);
}

#[test]
fn sloppy_entries() {
    // The bitmap's own header counts; many writers leave the entry's colour
    // count, planes and bit count 0.
    let (entry, want) = random_icon(24, 24, 8, 115);
    let mut bytes = file(1, &[entry]);
    bytes[8] = 0;
    bytes[10..14].fill(0);
    check("no bit count in the entry", &bytes, &want, 0);

    // biClrUsed and biSizeImage: "All other members must be 0", and the size
    // of an uncompressed bitmap may be 0 too.
    let (mut entry, want) = random_icon(24, 24, 4, 116);
    entry.data[20..24].fill(0);
    check("no size in the bitmap", &file(1, &[entry]), &want, 0);

    // The pictures in another order than their entries, with a gap.
    let (first, _) = random_icon(16, 16, 24, 117);
    let (second, want) = random_icon(32, 32, 24, 118);
    let mut bytes = file(1, &[first.clone(), second.clone()]);
    bytes.truncate(38);
    bytes.extend([0xee; 10]);
    bytes[34..38].copy_from_slice(&(48u32).to_le_bytes());
    bytes.extend(&second.data);
    let at = bytes.len() as u32;
    bytes[18..22].copy_from_slice(&at.to_le_bytes());
    bytes.extend(&first.data);
    let icon = decode_icon(&bytes, 32, MAX_PIXELS).unwrap();
    assert_image("ico out of order", &icon, &want, 0);
}

#[test]
fn choosing_a_size() {
    // "the smallest at least that large, else the largest"
    let sizes = [48u32, 16, 256, 32, 24];
    let icons: Vec<(Entry, Rgba)> = sizes
        .iter()
        .enumerate()
        .map(|(at, &side)| {
            if at % 2 == 0 {
                let want = noise(side, side, 119 + at as u64);
                (png_entry(&want), want)
            } else {
                random_icon(side, side, 32, 119 + at as u64)
            }
        })
        .collect();
    let entries: Vec<Entry> = icons.iter().map(|(entry, _)| entry.clone()).collect();
    for count in 1..=sizes.len() {
        let bytes = file(1, &entries[..count]);
        for side in [
            0, 1, 15, 16, 17, 24, 25, 32, 33, 47, 48, 49, 255, 256, 257, 1000,
        ] {
            let offered = &sizes[..count];
            let best = offered.iter().filter(|&&size| size >= side).min();
            let best = best.or_else(|| offered.iter().max()).unwrap();
            let at = sizes.iter().position(|size| size == best).unwrap();
            let icon = decode_icon(&bytes, side, MAX_PIXELS).unwrap();
            assert_image(
                &format!("side {side} of {offered:?}"),
                &icon,
                &icons[at].1,
                0,
            );
        }
        // As a picture, it is one of them, of the size told.
        let picture = decode_picture(&bytes, MAX_PIXELS).unwrap();
        assert_eq!((picture.frames.len(), picture.loops), (1, 0));
        let image = picture.image();
        assert_eq!(picture_size(&bytes), Some((image.width, image.height)));
        let at = sizes.iter().position(|&size| size == image.width).unwrap();
        assert_image("icon as a picture", image, &icons[at].1, 0);
    }
}

#[test]
fn one_broken_picture_among_good_ones() {
    // Asking for the good one works, whatever the other entry holds.
    let (good, want) = random_icon(16, 16, 32, 125);
    let mut broken = good.clone();
    (broken.width, broken.height) = (48, 48);
    broken.data = vec![0x33; 80];
    let bytes = file(1, &[broken, good]);
    let icon = decode_icon(&bytes, 16, MAX_PIXELS).unwrap();
    assert_image("ico good beside broken", &icon, &want, 0);
}

#[test]
fn limits() {
    let (entry, _) = random_icon(48, 48, 32, 126);
    let bytes = file(1, std::slice::from_ref(&entry));
    assert!(decode_icon(&bytes, 48, 48 * 48).is_ok());
    assert!(decode_icon(&bytes, 48, 48 * 48 - 1).is_err());
    assert!(decode_picture(&bytes, 48 * 48).is_ok());
    assert!(decode_picture(&bytes, 48 * 48 - 1).is_err());
    assert!(decode_icon_resource(&entry.data, 48 * 48).is_ok());
    assert!(decode_icon_resource(&entry.data, 48 * 48 - 1).is_err());
}

#[test]
fn broken_files() {
    let (entry, want) = random_icon(16, 16, 8, 127);
    let good = file(1, std::slice::from_ref(&entry));
    check("good", &good, &want, 0);
    check_refused("ico no entries", &file(1, &[]));
    check_refused("ico header only", &good[..6]);
    check_refused("ico entry cut", &good[..20]);
    let patched = |at: usize, bytes: &[u8]| {
        let mut out = good.clone();
        out[at..at + bytes.len()].copy_from_slice(bytes);
        out
    };
    let big = u32::MAX.to_le_bytes();
    check_refused("ico offset beyond the end", &patched(18, &big));
    for (name, bytes) in [
        ("huge count", patched(4, &[0xff, 0xff])),
        ("huge size", patched(14, &big)),
        ("zero size", patched(14, &[0; 4])),
        ("offset into the header", patched(18, &[0; 4])),
        ("header size", patched(22, &big)),
        ("zero header size", patched(22, &[0; 4])),
        ("width", patched(26, &big)),
        ("lowest height", patched(30, &i32::MIN.to_le_bytes())),
        ("odd height", patched(30, &[33, 0, 0, 0])),
        ("height of one", patched(30, &[1, 0, 0, 0])),
        ("negative height", patched(30, &(-32i32).to_le_bytes())),
        ("depth", patched(36, &[77, 0])),
        ("zero depth", patched(36, &[0, 0])),
        ("compression", patched(38, &[1, 0, 0, 0])),
        ("colours", patched(54, &big)),
    ] {
        check_survives(&format!("ico {name}"), &bytes);
        let _ = decode_icon(&bytes, 16, MAX_PIXELS);
        let _ = decode_icon_resource(&bytes[22..], MAX_PIXELS);
    }
    for length in 0..entry.data.len() {
        let _ = decode_icon_resource(&entry.data[..length], MAX_PIXELS);
    }
    assert!(decode_icon_resource(&[], MAX_PIXELS).is_err());
    assert!(decode_icon_resource(b"GIF89a\x01\0\x01\0\0\0\0;", MAX_PIXELS).is_err());
}

/// Small files, for spec/robustness.rs.
pub fn small_files() -> Vec<(&'static str, Vec<u8>)> {
    let entry = |bits| random_icon(9, 9, bits, 128).0;
    vec![
        (
            "ico of several",
            file(1, &[entry(4), entry(32), png_entry(&noise(5, 5, 129))]),
        ),
        ("cursor", file(2, &[entry(1)])),
    ]
}
