//! The fax encodings of TIFF: sections 10 and 11 of the specification, and
//! the two-dimensional coding of CCITT T.4 and T.6 they refer to.

use super::{invalid, unsupported};
use std::io;

/// Section 10: the length of a white run, and the length and bits of its
/// code.
const WHITE: &[(u16, u8, u16)] = &[
    (0, 8, 0b00110101),
    (1, 6, 0b000111),
    (2, 4, 0b0111),
    (3, 4, 0b1000),
    (4, 4, 0b1011),
    (5, 4, 0b1100),
    (6, 4, 0b1110),
    (7, 4, 0b1111),
    (8, 5, 0b10011),
    (9, 5, 0b10100),
    (10, 5, 0b00111),
    (11, 5, 0b01000),
    (12, 6, 0b001000),
    (13, 6, 0b000011),
    (14, 6, 0b110100),
    (15, 6, 0b110101),
    (16, 6, 0b101010),
    (17, 6, 0b101011),
    (18, 7, 0b0100111),
    (19, 7, 0b0001100),
    (20, 7, 0b0001000),
    (21, 7, 0b0010111),
    (22, 7, 0b0000011),
    (23, 7, 0b0000100),
    (24, 7, 0b0101000),
    (25, 7, 0b0101011),
    (26, 7, 0b0010011),
    (27, 7, 0b0100100),
    (28, 7, 0b0011000),
    (29, 8, 0b00000010),
    (30, 8, 0b00000011),
    (31, 8, 0b00011010),
    (32, 8, 0b00011011),
    (33, 8, 0b00010010),
    (34, 8, 0b00010011),
    (35, 8, 0b00010100),
    (36, 8, 0b00010101),
    (37, 8, 0b00010110),
    (38, 8, 0b00010111),
    (39, 8, 0b00101000),
    (40, 8, 0b00101001),
    (41, 8, 0b00101010),
    (42, 8, 0b00101011),
    (43, 8, 0b00101100),
    (44, 8, 0b00101101),
    (45, 8, 0b00000100),
    (46, 8, 0b00000101),
    (47, 8, 0b00001010),
    (48, 8, 0b00001011),
    (49, 8, 0b01010010),
    (50, 8, 0b01010011),
    (51, 8, 0b01010100),
    (52, 8, 0b01010101),
    (53, 8, 0b00100100),
    (54, 8, 0b00100101),
    (55, 8, 0b01011000),
    (56, 8, 0b01011001),
    (57, 8, 0b01011010),
    (58, 8, 0b01011011),
    (59, 8, 0b01001010),
    (60, 8, 0b01001011),
    (61, 8, 0b00110010),
    (62, 8, 0b00110011),
    (63, 8, 0b00110100),
    (64, 5, 0b11011),
    (128, 5, 0b10010),
    (192, 6, 0b010111),
    (256, 7, 0b0110111),
    (320, 8, 0b00110110),
    (384, 8, 0b00110111),
    (448, 8, 0b01100100),
    (512, 8, 0b01100101),
    (576, 8, 0b01101000),
    (640, 8, 0b01100111),
    (704, 9, 0b011001100),
    (768, 9, 0b011001101),
    (832, 9, 0b011010010),
    (896, 9, 0b011010011),
    (960, 9, 0b011010100),
    (1024, 9, 0b011010101),
    (1088, 9, 0b011010110),
    (1152, 9, 0b011010111),
    (1216, 9, 0b011011000),
    (1280, 9, 0b011011001),
    (1344, 9, 0b011011010),
    (1408, 9, 0b011011011),
    (1472, 9, 0b010011000),
    (1536, 9, 0b010011001),
    (1600, 9, 0b010011010),
    (1664, 6, 0b011000),
    (1728, 9, 0b010011011),
];

/// The same for black runs.
const BLACK: &[(u16, u8, u16)] = &[
    (0, 10, 0b0000110111),
    (1, 3, 0b010),
    (2, 2, 0b11),
    (3, 2, 0b10),
    (4, 3, 0b011),
    (5, 4, 0b0011),
    (6, 4, 0b0010),
    (7, 5, 0b00011),
    (8, 6, 0b000101),
    (9, 6, 0b000100),
    (10, 7, 0b0000100),
    (11, 7, 0b0000101),
    (12, 7, 0b0000111),
    (13, 8, 0b00000100),
    (14, 8, 0b00000111),
    (15, 9, 0b000011000),
    (16, 10, 0b0000010111),
    (17, 10, 0b0000011000),
    (18, 10, 0b0000001000),
    (19, 11, 0b00001100111),
    (20, 11, 0b00001101000),
    (21, 11, 0b00001101100),
    (22, 11, 0b00000110111),
    (23, 11, 0b00000101000),
    (24, 11, 0b00000010111),
    (25, 11, 0b00000011000),
    (26, 12, 0b000011001010),
    (27, 12, 0b000011001011),
    (28, 12, 0b000011001100),
    (29, 12, 0b000011001101),
    (30, 12, 0b000001101000),
    (31, 12, 0b000001101001),
    (32, 12, 0b000001101010),
    (33, 12, 0b000001101011),
    (34, 12, 0b000011010010),
    (35, 12, 0b000011010011),
    (36, 12, 0b000011010100),
    (37, 12, 0b000011010101),
    (38, 12, 0b000011010110),
    (39, 12, 0b000011010111),
    (40, 12, 0b000001101100),
    (41, 12, 0b000001101101),
    (42, 12, 0b000011011010),
    (43, 12, 0b000011011011),
    (44, 12, 0b000001010100),
    (45, 12, 0b000001010101),
    (46, 12, 0b000001010110),
    (47, 12, 0b000001010111),
    (48, 12, 0b000001100100),
    (49, 12, 0b000001100101),
    (50, 12, 0b000001010010),
    (51, 12, 0b000001010011),
    (52, 12, 0b000000100100),
    (53, 12, 0b000000110111),
    (54, 12, 0b000000111000),
    (55, 12, 0b000000100111),
    (56, 12, 0b000000101000),
    (57, 12, 0b000001011000),
    (58, 12, 0b000001011001),
    (59, 12, 0b000000101011),
    (60, 12, 0b000000101100),
    (61, 12, 0b000001011010),
    (62, 12, 0b000001100110),
    (63, 12, 0b000001100111),
    (64, 10, 0b0000001111),
    (128, 12, 0b000011001000),
    (192, 12, 0b000011001001),
    (256, 12, 0b000001011011),
    (320, 12, 0b000000110011),
    (384, 12, 0b000000110100),
    (448, 12, 0b000000110101),
    (512, 13, 0b0000001101100),
    (576, 13, 0b0000001101101),
    (640, 13, 0b0000001001010),
    (704, 13, 0b0000001001011),
    (768, 13, 0b0000001001100),
    (832, 13, 0b0000001001101),
    (896, 13, 0b0000001110010),
    (960, 13, 0b0000001110011),
    (1024, 13, 0b0000001110100),
    (1088, 13, 0b0000001110101),
    (1152, 13, 0b0000001110110),
    (1216, 13, 0b0000001110111),
    (1280, 13, 0b0000001010010),
    (1344, 13, 0b0000001010011),
    (1408, 13, 0b0000001010100),
    (1472, 13, 0b0000001010101),
    (1536, 13, 0b0000001011010),
    (1600, 13, 0b0000001011011),
    (1664, 13, 0b0000001100100),
    (1728, 13, 0b0000001100101),
];

/// Codes of long runs of either colour.
const LONG: &[(u16, u8, u16)] = &[
    (1792, 11, 0b00000001000),
    (1856, 11, 0b00000001100),
    (1920, 11, 0b00000001101),
    (1984, 12, 0b000000010010),
    (2048, 12, 0b000000010011),
    (2112, 12, 0b000000010100),
    (2176, 12, 0b000000010101),
    (2240, 12, 0b000000010110),
    (2304, 12, 0b000000010111),
    (2368, 12, 0b000000011100),
    (2432, 12, 0b000000011101),
    (2496, 12, 0b000000011110),
    (2560, 12, 0b000000011111),
];

/// The longest run code, and the bits of a [`Runs`] table.
const RUN_BITS: u32 = 13;

/// A table of run codes, by the next [`RUN_BITS`] bits: `run << 4 | length`,
/// or 0.
struct Runs(Vec<u16>);

impl Runs {
    fn new(codes: &[(u16, u8, u16)]) -> Self {
        let mut table = vec![0; 1 << RUN_BITS];
        for &(run, length, code) in codes.iter().chain(LONG) {
            let free = RUN_BITS - u32::from(length);
            let start = usize::from(code) << free;
            table[start..start + (1 << free)].fill(run << 4 | u16::from(length));
        }
        Self(table)
    }
}

/// Bits from the most significant of each byte; zeros after the end.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn peek(&self, count: u32) -> u32 {
        let byte = self.at / 8;
        let mut word = 0u32;
        for index in byte..byte + 4 {
            word = word << 8 | u32::from(self.data.get(index).copied().unwrap_or(0));
        }
        word << (self.at % 8) >> (32 - count)
    }

    fn skip(&mut self, count: u32) -> io::Result<()> {
        self.at += count as usize;
        if self.at > self.data.len() * 8 {
            return Err(invalid("the TIFF fax data ends early"));
        }
        Ok(())
    }

    /// Skips an end-of-line code with the fill bits before it, if one is
    /// next. `None` at the end of the data.
    fn end_of_line(&mut self) -> Option<bool> {
        if self.peek(11) != 0 {
            return Some(false);
        }
        while self.at < self.data.len() * 8 {
            let bit = self.peek(1);
            self.at += 1;
            if bit == 1 {
                return Some(true);
            }
        }
        None
    }
}

/// Which fax encoding a picture has.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Coding {
    /// Section 10: each row alone, from a byte boundary.
    ModifiedHuffman,
    /// T.4, with end-of-line codes, and some rows in two dimensions.
    Group3 { two_dimensional: bool },
    /// T.6: every row in two dimensions.
    Group4,
}

/// Decodes `height` rows of `width` pixels, one bit each and 1 for black,
/// padded to bytes. Rows after an early end code are white.
pub(super) fn decode(
    data: &[u8],
    coding: Coding,
    width: usize,
    height: usize,
) -> io::Result<Vec<u8>> {
    let mut fax = Fax {
        bits: Bits { data, at: 0 },
        white: Runs::new(WHITE),
        black: Runs::new(BLACK),
        width,
    };
    let stride = width.div_ceil(8);
    let mut out = vec![0u8; stride * height];
    // Where the colour changes in the row above and in this one, from white.
    let (mut above, mut row) = (Vec::new(), Vec::new());
    for line in out.chunks_exact_mut(stride) {
        std::mem::swap(&mut above, &mut row);
        row.clear();
        let two_dimensional = match coding {
            Coding::ModifiedHuffman => {
                fax.bits.at = fax.bits.at.next_multiple_of(8);
                false
            }
            Coding::Group4 => {
                if fax.bits.peek(12) == 1 {
                    break;
                }
                true
            }
            Coding::Group3 { two_dimensional } => {
                let mut one = true;
                let mut ends = 0;
                loop {
                    match fax.bits.end_of_line() {
                        Some(false) => break,
                        Some(true) => ends += 1,
                        None => return Ok(out),
                    }
                    if two_dimensional {
                        one = fax.bits.peek(1) == 1;
                        fax.bits.skip(1)?;
                    }
                    // Several in a row end the page.
                    if ends == 2 {
                        return Ok(out);
                    }
                }
                !one
            }
        };
        if two_dimensional {
            fax.two_dimensional(&above, &mut row)?;
        } else {
            fax.one_dimensional(&mut row)?;
        }
        for black in row.chunks(2) {
            fill(line, black[0], black.get(1).copied().unwrap_or(width));
        }
    }
    Ok(out)
}

/// Sets the bits `from..to`.
fn fill(line: &mut [u8], from: usize, to: usize) {
    if from >= to {
        return;
    }
    let (first, last) = (from / 8, (to - 1) / 8);
    let head = 0xff >> (from % 8);
    let tail = 0xffu8 << (7 - (to - 1) % 8);
    if first == last {
        line[first] |= head & tail;
        return;
    }
    line[first] |= head;
    line[first + 1..last].fill(0xff);
    line[last] |= tail;
}

struct Fax<'a> {
    bits: Bits<'a>,
    white: Runs,
    black: Runs,
    width: usize,
}

impl Fax<'_> {
    /// The length of a run: any number of make-up codes and a last one.
    fn run(&mut self, black: bool) -> io::Result<usize> {
        let mut total = 0;
        loop {
            let table = if black { &self.black } else { &self.white };
            let entry = table.0[self.bits.peek(RUN_BITS) as usize];
            if entry == 0 {
                return Err(invalid("the TIFF fax data has an unknown code"));
            }
            self.bits.skip(u32::from(entry & 15))?;
            let run = usize::from(entry >> 4);
            total += run;
            if total > self.width {
                return Err(invalid("a TIFF fax row is too long"));
            }
            if run < 64 {
                return Ok(total);
            }
        }
    }

    fn one_dimensional(&mut self, row: &mut Vec<usize>) -> io::Result<()> {
        let (mut at, mut black) = (0, false);
        while at < self.width {
            at += self.run(black)?;
            self.change(row, at)?;
            black = !black;
        }
        Ok(())
    }

    /// Notes that the colour changes at `at`.
    fn change(&self, row: &mut Vec<usize>, at: usize) -> io::Result<()> {
        let backwards = row.last().is_some_and(|&last| at < last);
        // Runs of no pixels are allowed, but not without end.
        if backwards || at > self.width || row.len() > 2 * self.width + 2 {
            return Err(invalid("a TIFF fax row is damaged"));
        }
        row.push(at);
        Ok(())
    }

    /// T.4 section 4.2: a row by how its changes lie to those `above`.
    fn two_dimensional(&mut self, above: &[usize], row: &mut Vec<usize>) -> io::Result<()> {
        // `at` is where the coding stands (a0), which starts before the row.
        let (mut at, mut started, mut black) = (0, false, false);
        let mut index = 0;
        while at < self.width {
            // The first change above to the right of here (b1) of the
            // colour opposite to this one; it may move back by a little.
            index = usize::min(index, above.len());
            while index > 0 && above[index - 1] >= at {
                index -= 1;
            }
            while above
                .get(index)
                .is_some_and(|&change| change < at || change == at && started)
                || index % 2 != usize::from(black)
            {
                index += 1;
            }
            let change = above.get(index).copied().unwrap_or(self.width);
            let bits = self.bits.peek(7);
            let (length, offset) = match bits {
                0b100_0000.. => (1, 0isize),
                0b011_0000..=0b011_1111 => (3, 1),
                0b010_0000..=0b010_1111 => (3, -1),
                0b001_0000..=0b001_1111 => {
                    // Horizontal: this run and the next, in full.
                    self.bits.skip(3)?;
                    for black in [black, !black] {
                        at += self.run(black)?;
                        self.change(row, at)?;
                    }
                    started = true;
                    continue;
                }
                0b000_1000..=0b000_1111 => {
                    // Pass: the run goes on under the next change above.
                    self.bits.skip(4)?;
                    at = above.get(index + 1).copied().unwrap_or(self.width);
                    started = true;
                    continue;
                }
                0b000_0110 | 0b000_0111 => (6, 2),
                0b000_0100 | 0b000_0101 => (6, -2),
                0b000_0011 => (7, 3),
                0b000_0010 => (7, -3),
                1 => return Err(unsupported("uncompressed TIFF fax data is not supported")),
                _ => return Err(invalid("the TIFF fax data has an unknown code")),
            };
            self.bits.skip(length)?;
            let next = change
                .checked_add_signed(offset)
                .filter(|&next| next >= at)
                .ok_or_else(|| invalid("a TIFF fax row is damaged"))?;
            self.change(row, next)?;
            at = next;
            started = true;
            black = !black;
        }
        Ok(())
    }
}
