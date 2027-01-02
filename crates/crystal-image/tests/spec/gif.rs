//! GIF87a and GIF89a. Section numbers are the GIF89a specification's; its
//! appendix F describes the LZW coding and appendix E the interlacing.
//!
//! Crystal's own choices, which the specification leaves to the decoder: the
//! screen starts transparent and is restored to transparent instead of the
//! background colour, delays of 10 ms or less become 100 ms, and the Netscape
//! looping extension (not in the specification) counts repeats.

use crystal_image::{decode_picture, picture_size};

use crate::common::*;

/// How the encoder in `lzw` uses clear codes.
#[derive(Clone, Copy, PartialEq)]
enum Clearing {
    /// A clear code first, and another when the table is full.
    WhenFull,
    /// Never clears: codes stay 12 bits wide and the table stays as it is.
    Never,
    /// Clears after every so many codes.
    Every(u32),
}

struct Lzw {
    clearing: Clearing,
    leading_clear: bool,
    end_code: bool,
}

const USUAL: Lzw = Lzw {
    clearing: Clearing::WhenFull,
    leading_clear: true,
    end_code: true,
};

/// Appendix F: codes start `minimum + 1` bits wide, grow whenever a code needs
/// it, stop at 12 bits, and are packed from the least significant bit.
fn lzw(indices: &[u8], minimum: u32, options: &Lzw) -> Vec<u8> {
    let clear = 1u32 << minimum;
    let mut bytes = Vec::new();
    let (mut pending, mut held) = (0u32, 0);
    let mut put = |code: u32, width: u32| {
        pending |= code << held;
        held += width;
        while held >= 8 {
            bytes.push(pending as u8);
            pending >>= 8;
            held -= 8;
        }
        if code == clear + 1 {
            bytes.push(pending as u8);
        }
    };
    let mut width = minimum + 1;
    let mut table = std::collections::HashMap::new();
    let mut next = clear + 2;
    if options.leading_clear {
        put(clear, width);
    }
    let mut since_clear = 0;
    let mut current = u32::from(indices[0]);
    for &index in &indices[1..] {
        if let Some(&code) = table.get(&(current, index)) {
            current = code;
            continue;
        }
        put(current, width);
        since_clear += 1;
        if next < 4096 {
            table.insert((current, index), next);
            next += 1;
            // The entry just made may be the next code sent.
            if next > 1 << width && width < 12 {
                width += 1;
            }
        }
        let clear_now = match options.clearing {
            Clearing::WhenFull => next == 4096,
            Clearing::Never => false,
            Clearing::Every(codes) => since_clear == codes,
        };
        if clear_now {
            put(clear, width);
            table.clear();
            (width, next, since_clear) = (minimum + 1, clear + 2, 0);
        }
        current = u32::from(index);
    }
    put(current, width);
    if next < 4096 && next + 1 > 1 << width && width < 12 {
        width += 1;
    }
    if options.end_code {
        put(clear + 1, width);
    } else {
        put(0, 8); // flush the last bits
    }
    bytes
}

/// Data sub-blocks of at most `size` bytes and a terminator (section 15, 16).
fn sub_blocks(data: &[u8], size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for block in data.chunks(size) {
        out.push(block.len() as u8);
        out.extend(block);
    }
    out.push(0);
    out
}

type Table = Vec<[u8; 3]>;

/// 2^(n + 1) well separated colours.
fn table(size: usize, seed: u32) -> Table {
    (0..size as u32)
        .map(|i| {
            [
                (i * 97 + seed * 31) as u8,
                (i * 53 + seed * 77) as u8,
                (i * 19 + seed) as u8,
            ]
        })
        .collect()
}

fn size_field(table: &Table) -> u8 {
    assert!(table.len().is_power_of_two() && table.len() >= 2);
    table.len().ilog2() as u8 - 1
}

struct Gif(Vec<u8>);

impl Gif {
    fn new(version: &[u8; 3], width: u16, height: u16, global: Option<&Table>) -> Self {
        let mut out = b"GIF".to_vec();
        out.extend(version);
        out.extend(width.to_le_bytes());
        out.extend(height.to_le_bytes());
        out.push(global.map_or(0, |table| 0xf0 | size_field(table)));
        out.extend([1, 0]); // background index 1, which must not show
        out.extend(global.into_iter().flatten().flatten());
        Self(out)
    }

    fn raw(mut self, bytes: &[u8]) -> Self {
        self.0.extend(bytes);
        self
    }

    /// Section 23. `delay` is in hundredths of a second.
    fn control(self, disposal: u8, delay: u16, transparent: Option<u8>) -> Self {
        let [low, high] = delay.to_le_bytes();
        let flags = disposal << 2 | u8::from(transparent.is_some());
        self.raw(&[0x21, 0xf9, 4, flags, low, high, transparent.unwrap_or(0), 0])
    }

    /// The Netscape application extension.
    fn loops(self, count: u16) -> Self {
        let [low, high] = count.to_le_bytes();
        self.raw(b"\x21\xff\x0bNETSCAPE2.0")
            .raw(&[3, 1, low, high, 0])
    }

    /// Section 20. `flags` holds the interlace bit.
    fn descriptor(self, area: [u16; 4], flags: u8, local: Option<&Table>) -> Self {
        let mut out = vec![0x2c];
        out.extend(area.iter().flat_map(|field| field.to_le_bytes()));
        out.push(flags | local.map_or(0, |table| 0x80 | size_field(table)));
        out.extend(local.into_iter().flatten().flatten());
        self.raw(&out)
    }

    fn image(self, area: [u16; 4], local: Option<&Table>, minimum: u32, indices: &[u8]) -> Self {
        self.descriptor(area, 0, local)
            .data(minimum, &lzw(indices, minimum, &USUAL), 255)
    }

    fn data(self, minimum: u32, codes: &[u8], block: usize) -> Self {
        self.raw(&[minimum as u8]).raw(&sub_blocks(codes, block))
    }

    fn end(self) -> Vec<u8> {
        self.raw(&[0x3b]).0
    }
}

fn paint(width: u32, height: u32, table: &Table, indices: &[u8]) -> Rgba {
    let pixel = |&index: &u8| {
        let [r, g, b] = table[usize::from(index)];
        [r, g, b, 255]
    };
    Rgba::new(width, height, indices.iter().map(pixel).collect())
}

fn random_indices(count: u32, colors: u32, seed: u64) -> Vec<u8> {
    let mut random = Random::new(seed);
    (0..count).map(|_| random.below(colors) as u8).collect()
}

/// One picture that fills the screen, coded with `options`.
#[track_caller]
fn check_coding(name: &str, width: u16, minimum: u32, indices: &[u8], options: &Lzw, block: usize) {
    let table = table(1 << minimum, 3);
    let height = (indices.len() / usize::from(width)) as u16;
    let codes = lzw(indices, minimum, options);
    let file = Gif::new(b"89a", width, height, Some(&table))
        .descriptor([0, 0, width, height], 0, None)
        .data(minimum, &codes, block)
        .end();
    check_still(
        name,
        &file,
        &paint(u32::from(width), u32::from(height), &table, indices),
    );
}

#[test]
fn every_minimum_code_size() {
    // Appendix F: 2 to 8; the first codes are one bit wider.
    for minimum in 2..=8 {
        let indices = random_indices(50 * 31, 1 << minimum, u64::from(minimum));
        check_coding(
            &format!("gif code size {minimum}"),
            50,
            minimum,
            &indices,
            &USUAL,
            255,
        );
    }
}

#[test]
fn a_global_table_smaller_than_the_code_size() {
    // Appendix F: two colours still need a minimum code size of 2.
    let table = table(2, 9);
    let indices = random_indices(9 * 9, 2, 4);
    let file = Gif::new(b"87a", 9, 9, Some(&table))
        .image([0, 0, 9, 9], None, 2, &indices)
        .end();
    check_still("gif two colours", &file, &paint(9, 9, &table, &indices));
}

#[test]
fn code_table_full_with_a_clear() {
    let indices = random_indices(160 * 120, 256, 5);
    check_coding("gif full table, clear", 160, 8, &indices, &USUAL, 255);
}

#[test]
fn code_table_full_with_a_deferred_clear() {
    // Appendix F: codes go up to 12 bits, 4095. Nothing requires a clear code
    // when the table is full; until one comes, the table stays as it is.
    let noise = random_indices(160 * 120, 256, 6);
    let options = Lzw {
        clearing: Clearing::Never,
        ..USUAL
    };
    check_coding("gif deferred clear, noise", 160, 8, &noise, &options, 255);
    let pattern: Vec<u8> = (0..200 * 150u32)
        .map(|at| ((at % 200) * (at / 200) / 7 % 16) as u8)
        .collect();
    check_coding(
        "gif deferred clear, pattern",
        200,
        4,
        &pattern,
        &options,
        255,
    );
    let two: Vec<u8> = random_indices(300 * 300, 2, 7);
    check_coding("gif deferred clear, 2 bits", 300, 2, &two, &options, 255);
}

#[test]
fn clear_codes_anywhere() {
    // Appendix F: "The Clear code can appear at any point".
    let indices = random_indices(70 * 40, 16, 8);
    for codes in [1, 2, 13, 14, 15, 100, 1000] {
        let options = Lzw {
            clearing: Clearing::Every(codes),
            ..USUAL
        };
        check_coding(
            &format!("gif clear every {codes}"),
            70,
            4,
            &indices,
            &options,
            255,
        );
    }
    // Several in a row change nothing: clear, clear, 1, end, at 3 bits each.
    let codes = (0b101_001_100_100u16).to_le_bytes();
    let table = table(4, 1);
    let file = Gif::new(b"89a", 1, 1, Some(&table))
        .descriptor([0, 0, 1, 1], 0, None)
        .data(2, &codes, 255)
        .end();
    check_still("gif two clears", &file, &paint(1, 1, &table, &[1]));
}

#[test]
fn missing_first_clear_code() {
    // Appendix F: "Encoders should output a Clear code as the first code":
    // only should, so a stream may start without it.
    let options = Lzw {
        leading_clear: false,
        ..USUAL
    };
    check_coding(
        "gif no first clear",
        23,
        3,
        &random_indices(23 * 20, 8, 9),
        &options,
        255,
    );
}

#[test]
fn a_code_for_the_entry_being_made() {
    // Runs make the encoder send each code right after creating it, before the
    // decoder has the entry (the "KwKwK" case).
    for length in [2u32, 3, 4, 10, 1000, 40_000] {
        check_coding(
            &format!("gif run of {length}"),
            length as u16,
            2,
            &vec![3; length as usize],
            &USUAL,
            255,
        );
    }
}

#[test]
fn missing_end_code() {
    // The specification requires the end code, but the picture is complete.
    let options = Lzw {
        end_code: false,
        ..USUAL
    };
    check_coding(
        "gif no end code",
        20,
        4,
        &random_indices(20 * 20, 16, 10),
        &options,
        255,
    );
}

#[test]
fn sub_blocks_of_any_size() {
    // Section 15: 1 to 255 bytes; codes run across the blocks.
    let indices = random_indices(33 * 21, 64, 11);
    for size in [1, 2, 3, 100, 254, 255] {
        check_coding(
            &format!("gif blocks of {size}"),
            33,
            6,
            &indices,
            &USUAL,
            size,
        );
    }
}

#[test]
fn data_after_the_end_code_is_skipped() {
    // Appendix F: the block format lets a decoder "read past the actual image
    // data if necessary by reading block counts and then skipping over".
    let table = table(4, 2);
    let mut codes = lzw(&[1, 2, 3, 0], 2, &USUAL);
    codes.extend([0x2c; 700]);
    let file = Gif::new(b"89a", 2, 2, Some(&table))
        .descriptor([0, 0, 2, 2], 0, None)
        .data(2, &codes, 255);
    let file = file
        .control(0, 5, None)
        .image([0, 0, 2, 2], None, 2, &[3, 3, 3, 3])
        .loops(0)
        .end();
    let want = [
        paint(2, 2, &table, &[1, 2, 3, 0]),
        paint(2, 2, &table, &[3; 4]),
    ];
    let picture = decode("gif data after end code", &file);
    assert_eq!(picture.frames.len(), 2);
    for (frame, want) in picture.frames.iter().zip(&want) {
        assert_image("gif data after end code", &frame.image, want, 0);
    }
}

#[test]
fn interlacing() {
    // Appendix E: every 8th row from 0, every 8th from 4, every 4th from 2,
    // every 2nd from 1. Short pictures leave some passes empty.
    let table = table(64, 4);
    for height in (1..=17).chain([64, 101]) {
        let width = 5;
        let indices = random_indices(width * height, 64, u64::from(height));
        let rows = |start: usize, step: usize| (start..height as usize).step_by(step);
        let order = rows(0, 8)
            .chain(rows(4, 8))
            .chain(rows(2, 4))
            .chain(rows(1, 2));
        let sent: Vec<u8> = order
            .flat_map(|row| indices[row * 5..row * 5 + 5].to_vec())
            .collect();
        assert_eq!(sent.len(), indices.len());
        let area = [0, 0, width as u16, height as u16];
        let file = Gif::new(b"87a", area[2], area[3], Some(&table))
            .descriptor(area, 0x40, None)
            .data(6, &lzw(&sent, 6, &USUAL), 255)
            .end();
        check_still(
            &format!("gif interlaced {height}"),
            &file,
            &paint(width, height, &table, &indices),
        );
    }
}

#[test]
fn local_and_global_tables() {
    // Section 21: the local table serves its own image only.
    let (global, local) = (table(8, 5), table(32, 6));
    let first = random_indices(16, 32, 12);
    let second = random_indices(16, 8, 13);
    let file = Gif::new(b"89a", 4, 4, Some(&global))
        .control(0, 20, None)
        .image([0, 0, 4, 4], Some(&local), 5, &first)
        .control(0, 30, None)
        .image([0, 0, 4, 4], None, 3, &second)
        .end();
    let want = [
        (paint(4, 4, &local, &first), 200),
        (paint(4, 4, &global, &second), 300),
    ];
    check_animation("gif local then global", &file, 1, &want);
    // No global table at all.
    let file = Gif::new(b"87a", 4, 4, None)
        .image([0, 0, 4, 4], Some(&local), 5, &first)
        .end();
    check_still("gif only local table", &file, &paint(4, 4, &local, &first));
}

#[test]
fn part_of_the_screen() {
    // Section 20: the image's place on the logical screen; the rest of the
    // screen stays as it is, transparent.
    let table = table(16, 7);
    let indices = random_indices(12, 16, 14);
    let file = Gif::new(b"87a", 10, 8, Some(&table))
        .image([5, 3, 4, 3], None, 4, &indices)
        .end();
    let mut want = Rgba::transparent(10, 8);
    want.put(5, 3, &paint(4, 3, &table, &indices));
    check_still("gif part of the screen", &file, &want);
    assert_eq!(picture_size(&file), Some((10, 8)));
}

#[test]
fn transparent_index() {
    // Section 23: such a pixel "is not modified"; the index counts only when
    // the flag is set.
    let table = table(4, 8);
    let indices = [0, 1, 2, 3, 2, 1];
    let mut want = paint(3, 2, &table, &indices);
    want.pixels[2] = [0; 4];
    want.pixels[4] = [0; 4];
    let file = Gif::new(b"89a", 3, 2, Some(&table))
        .control(0, 0, Some(2))
        .image([0, 0, 3, 2], None, 2, &indices);
    check_still("gif transparent index", &file.end(), &want);
    // Flag off, index field 2.
    let file = Gif::new(b"89a", 3, 2, Some(&table))
        .raw(&[0x21, 0xf9, 4, 0, 0, 0, 2, 0])
        .image([0, 0, 3, 2], None, 2, &indices)
        .end();
    check_still(
        "gif transparency off",
        &file,
        &paint(3, 2, &table, &indices),
    );
    // The specification lets the index lie beyond the table's colours in use.
    let file = Gif::new(b"89a", 3, 2, Some(&table))
        .control(0, 0, Some(200))
        .image([0, 0, 3, 2], None, 2, &indices);
    check_still(
        "gif unused transparent index",
        &file.end(),
        &paint(3, 2, &table, &indices),
    );
}

#[test]
fn every_disposal_method() {
    // Section 23: 0 and 1 leave the graphic, 2 restores the area to the
    // background (transparent here), 3 restores what was there before.
    let table = table(8, 9);
    let solid = |index: u8| paint(3, 3, &table, &[index; 9]);
    let mut holed = [5u8; 9];
    holed[4] = 7; // transparent below
    for disposal in 0..4 {
        let file = Gif::new(b"89a", 6, 6, Some(&table))
            .loops(0)
            .control(1, 10, None)
            .image([0, 0, 6, 6], None, 3, &[1; 36])
            .control(1, 11, None)
            .image([1, 1, 3, 3], None, 3, &[2; 9])
            .control(disposal, 12, Some(7))
            .image([2, 2, 3, 3], None, 3, &holed)
            .control(1, 13, None)
            .image([5, 5, 1, 1], None, 3, &[3])
            .end();
        let first = paint(6, 6, &table, &[1; 36]);
        let mut second = first.clone();
        second.put(1, 1, &solid(2));
        let mut third = second.clone();
        third.put(2, 2, &solid(5));
        third.put(3, 3, &Rgba::filled(1, 1, second.at(3, 3)));
        let mut last = match disposal {
            0 | 1 => third.clone(),
            2 => {
                let mut cleared = third.clone();
                cleared.put(2, 2, &Rgba::transparent(3, 3));
                cleared
            }
            _ => second.clone(),
        };
        last.put(5, 5, &paint(1, 1, &table, &[3]));
        let want = [(first, 100), (second, 110), (third, 120), (last, 130)];
        check_animation(&format!("gif disposal {disposal}"), &file, 0, &want);
    }
}

#[test]
fn restoring_to_previous_more_than_once() {
    // What was there "prior to rendering the graphic", also for a first image
    // (the empty screen) and for one restore after another.
    let table = table(8, 10);
    let file = Gif::new(b"89a", 4, 1, Some(&table))
        .loops(0)
        .control(3, 10, None)
        .image([0, 0, 2, 1], None, 3, &[1; 2])
        .control(1, 10, None)
        .image([2, 0, 1, 1], None, 3, &[2])
        .control(3, 10, None)
        .image([1, 0, 3, 1], None, 3, &[3; 3])
        .control(3, 10, None)
        .image([0, 0, 1, 1], None, 3, &[4])
        .control(0, 10, None)
        .image([3, 0, 1, 1], None, 3, &[5])
        .end();
    let row = |cells: [Option<u8>; 4]| {
        let image =
            cells.map(|cell| cell.map_or([0; 4], |index| paint(1, 1, &table, &[index]).pixels[0]));
        (Rgba::new(4, 1, image.to_vec()), 100)
    };
    let want = [
        row([Some(1), Some(1), None, None]),
        row([None, None, Some(2), None]),
        row([None, Some(3), Some(3), Some(3)]),
        row([Some(4), None, Some(2), None]),
        row([None, None, Some(2), Some(5)]),
    ];
    check_animation("gif restore to previous", &file, 0, &want);
}

fn two_frames(start: impl FnOnce(Gif) -> Gif, delays: [u16; 2]) -> Vec<u8> {
    let file = start(Gif::new(b"89a", 1, 1, Some(&table(4, 11))));
    file.control(1, delays[0], None)
        .image([0, 0, 1, 1], None, 2, &[1])
        .control(1, delays[1], None)
        .image([0, 0, 1, 1], None, 2, &[2])
        .end()
}

#[test]
fn loop_extension() {
    // Without the extension the animation plays once. A stored count n means
    // n repeats after the first time, and 0 means forever.
    assert_eq!(
        decode("gif no loops", &two_frames(|gif| gif, [9, 9])).loops,
        1
    );
    for (stored, loops) in [(0, 0), (1, 2), (2, 3), (500, 501), (65535, 65536)] {
        let file = two_frames(|gif| gif.loops(stored), [9, 9]);
        assert_eq!(
            decode("gif loops", &file).loops,
            loops,
            "stored loop count {stored}"
        );
    }
}

#[test]
fn delays() {
    // Section 23: hundredths of a second. 10 ms or less becomes 100 ms.
    for (stored, delay) in [
        (0, 100),
        (1, 100),
        (2, 20),
        (3, 30),
        (100, 1000),
        (65535, 655_350),
    ] {
        let picture = decode("gif delay", &two_frames(|gif| gif, [stored, 7]));
        assert_eq!(
            picture.frames[0].delay.as_millis(),
            delay,
            "stored delay {stored}"
        );
        assert_eq!(picture.frames[1].delay.as_millis(), 70);
    }
}

#[test]
fn a_still_picture_has_no_delay_or_loops() {
    let table = table(4, 12);
    let file = Gif::new(b"89a", 1, 1, Some(&table))
        .loops(7)
        .control(2, 50, None)
        .image([0, 0, 1, 1], None, 2, &[3]);
    check_still(
        "gif still with animation blocks",
        &file.end(),
        &paint(1, 1, &table, &[3]),
    );
}

#[test]
fn other_extensions_are_skipped() {
    // Section 24 and 26: comments and unknown applications; an unknown label
    // still has the sub-block form (appendix D, "Extension Blocks"). Section
    // 23 d: other extensions may stand between a control block and its image.
    let table = table(4, 13);
    let file = Gif::new(b"89a", 2, 1, Some(&table))
        .raw(b"\x21\xfe")
        .raw(&sub_blocks(
            b"a comment, with bytes that look like blocks: \x2c \x3b \x21\xf9\x04",
            10,
        ))
        .raw(b"\x21\xff\x0bXMP DataXMP")
        .raw(&sub_blocks(&[0x3b; 600], 255))
        .control(0, 0, Some(1))
        .raw(b"\x21\xfe\x03abc\x00")
        .raw(b"\x21\xff\x0bICCRGBG1012\x02ab\x00")
        .raw(b"\x21\x77\x05abcde\x01x\x00")
        .image([0, 0, 2, 1], None, 2, &[1, 2])
        .raw(b"\x21\xfe\x00")
        .end();
    let mut want = paint(2, 1, &table, &[1, 2]);
    want.pixels[0] = [0; 4];
    check_still("gif other extensions", &file, &want);
}

#[test]
fn a_control_block_belongs_to_the_next_graphic_only() {
    // Section 23: "The scope of this extension is the first graphic rendering
    // block to follow", which a plain text block is too (section 25).
    let table = table(4, 14);
    let image = |gif: Gif| gif.image([0, 0, 2, 1], None, 2, &[1, 2]);
    let file = image(image(Gif::new(b"89a", 2, 1, Some(&table)).control(
        0,
        5,
        Some(1),
    )))
    .end();
    let picture = decode("gif control scope", &file);
    assert_image(
        "gif control scope",
        &picture.frames[1].image,
        &paint(2, 1, &table, &[1, 2]),
        0,
    );

    let mut text = b"\x21\x01\x0c".to_vec();
    text.extend([0, 0, 0, 0, 8, 0, 8, 0, 8, 8, 1, 0]);
    text.extend(b"\x01 \x00"); // one space
    let file = image(
        Gif::new(b"89a", 2, 1, Some(&table))
            .control(0, 5, Some(1))
            .raw(&text),
    )
    .end();
    let picture = decode("gif control for text", &file);
    let last = &picture.frames.last().unwrap().image;
    assert_image(
        "gif control for text",
        last,
        &paint(2, 1, &table, &[1, 2]),
        0,
    );
}

#[test]
fn a_missing_trailer() {
    let table = table(4, 15);
    let file = Gif::new(b"89a", 2, 2, Some(&table))
        .image([0, 0, 2, 2], None, 2, &[0, 1, 2, 3])
        .0;
    check_still("gif no trailer", &file, &paint(2, 2, &table, &[0, 1, 2, 3]));
}

#[test]
fn data_after_the_trailer_is_ignored() {
    // Section 27: the trailer ends the data stream.
    let table = table(4, 15);
    let file = Gif::new(b"89a", 1, 1, Some(&table))
        .image([0, 0, 1, 1], None, 2, &[2])
        .end();
    let file = Gif(file).image([0, 0, 1, 1], None, 2, &[1]).end();
    check_still("gif after the trailer", &file, &paint(1, 1, &table, &[2]));
}

#[test]
fn a_damaged_later_frame_keeps_the_earlier_ones() {
    let table = table(4, 16);
    let mut file = Gif::new(b"89a", 2, 1, Some(&table))
        .control(0, 5, None)
        .image([0, 0, 2, 1], None, 2, &[1, 2])
        .control(0, 5, None)
        .image([0, 0, 2, 1], None, 2, &[2, 1])
        .control(0, 5, None)
        .descriptor([0, 0, 2, 1], 0, None)
        .0;
    file.push(2); // the file ends before the third image's data
    let picture = decode("gif damaged frame", &file);
    assert!(picture.frames.len() >= 2);
    assert_image(
        "gif damaged frame, frame 0",
        &picture.frames[0].image,
        &paint(2, 1, &table, &[1, 2]),
        0,
    );
    assert_image(
        "gif damaged frame, frame 1",
        &picture.frames[1].image,
        &paint(2, 1, &table, &[2, 1]),
        0,
    );
}

#[test]
fn broken_files_do_not_panic() {
    let small = table(2, 17);
    let start = || Gif::new(b"89a", 3, 3, Some(&small));
    let image = |minimum: u32, codes: &[u8]| {
        start()
            .descriptor([0, 0, 3, 3], 0, None)
            .data(minimum, codes, 255)
            .end()
    };
    let good = lzw(&[0, 1, 0, 1, 1, 0, 0, 1, 1], 2, &USUAL);
    for (name, file) in [
        ("no image", start().end()),
        ("header only", b"GIF89a".to_vec()),
        ("index beyond the table", image(2, &lzw(&[3; 9], 2, &USUAL))),
        ("code size 0", image(0, &good)),
        ("code size 1", image(1, &good)),
        ("code size 12", image(12, &good)),
        ("code size 255", image(255, &good)),
        ("no data", image(2, &[])),
        ("end code only", image(2, &[0b101])),
        ("a code not made yet", image(2, &[0xff; 9])),
        ("too few pixels", image(2, &lzw(&[1; 4], 2, &USUAL))),
        ("too many pixels", image(2, &lzw(&[1; 40], 2, &USUAL))),
        (
            "empty image",
            start().image([0, 0, 0, 0], None, 2, &[1]).end(),
        ),
        (
            "empty screen",
            Gif::new(b"89a", 0, 0, Some(&small))
                .image([0, 0, 1, 1], None, 2, &[1])
                .end(),
        ),
        (
            "outside the screen",
            start().image([2, 2, 3, 3], None, 2, &[1; 9]).end(),
        ),
        (
            "far outside the screen",
            start().image([65535, 65535, 3, 3], None, 2, &[1; 9]).end(),
        ),
        (
            "no colour table",
            Gif::new(b"89a", 3, 3, None)
                .image([0, 0, 3, 3], None, 2, &[1; 9])
                .end(),
        ),
        ("unknown block", start().raw(&[0x99; 20]).end()),
    ] {
        check_survives(&format!("gif {name}"), &file);
    }
}

#[test]
fn too_many_pixels() {
    let table = table(4, 18);
    let file = Gif::new(b"89a", 10, 10, Some(&table))
        .loops(0)
        .image([0, 0, 10, 10], None, 2, &[1; 100])
        .image([0, 0, 1, 1], None, 2, &[2]) // small, but each frame is the whole canvas
        .end();
    assert_eq!(decode_picture(&file, 200).unwrap().frames.len(), 2);
    let first = decode_picture(&file, 199).unwrap();
    assert_eq!((first.frames.len(), first.loops), (1, 0));
    assert_image(
        "gif first frame only",
        first.image(),
        &paint(10, 10, &table, &[1; 100]),
        0,
    );
    assert!(decode_picture(&file, 99).is_err());
}

#[test]
fn pictures_from_pillow() {
    for name in ["gif_noise", "gif_pattern"] {
        check_still(
            name,
            &data(&format!("{name}.gif")),
            &expected(&format!("{name}.png")),
        );
    }
}
