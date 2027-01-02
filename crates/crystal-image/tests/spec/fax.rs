//! A CCITT fax encoder for the bilevel compressions of TIFF.
//!
//! The run codes are those printed in TIFF 6.0 section 10 (tables 1/T.4 and
//! 2/T.4). The modes of two-dimensional coding are in ITU-T T.4 section 4.2 and
//! T.6 section 2, which TIFF refers to: pass 0001, horizontal 001, vertical 1,
//! 011, 000011, 0000011 (right of the row above) and 010, 000010, 0000010 (left).

/// Codes for runs of 0 to 63, then 64 to 1728 in steps of 64.
const WHITE: &str = "\
    00110101 000111 0111 1000 1011 1100 1110 1111 10011 10100 00111 01000 001000 000011 \
    110100 110101 101010 101011 0100111 0001100 0001000 0010111 0000011 0000100 0101000 \
    0101011 0010011 0100100 0011000 00000010 00000011 00011010 00011011 00010010 \
    00010011 00010100 00010101 00010110 00010111 00101000 00101001 00101010 00101011 \
    00101100 00101101 00000100 00000101 00001010 00001011 01010010 01010011 01010100 \
    01010101 00100100 00100101 01011000 01011001 01011010 01011011 01001010 01001011 \
    00110010 00110011 00110100 11011 10010 010111 0110111 00110110 00110111 01100100 \
    01100101 01101000 01100111 011001100 011001101 011010010 011010011 011010100 \
    011010101 011010110 011010111 011011000 011011001 011011010 011011011 010011000 \
    010011001 010011010 011000 010011011";
const BLACK: &str = "\
    0000110111 010 11 10 011 0011 0010 00011 000101 000100 0000100 0000101 0000111 \
    00000100 00000111 000011000 0000010111 0000011000 0000001000 00001100111 00001101000 \
    00001101100 00000110111 00000101000 00000010111 00000011000 000011001010 \
    000011001011 000011001100 000011001101 000001101000 000001101001 000001101010 \
    000001101011 000011010010 000011010011 000011010100 000011010101 000011010110 \
    000011010111 000001101100 000001101101 000011011010 000011011011 000001010100 \
    000001010101 000001010110 000001010111 000001100100 000001100101 000001010010 \
    000001010011 000000100100 000000110111 000000111000 000000100111 000000101000 \
    000001011000 000001011001 000000101011 000000101100 000001011010 000001100110 \
    000001100111 0000001111 000011001000 000011001001 000001011011 000000110011 \
    000000110100 000000110101 0000001101100 0000001101101 0000001001010 0000001001011 \
    0000001001100 0000001001101 0000001110010 0000001110011 0000001110100 0000001110101 \
    0000001110110 0000001110111 0000001010010 0000001010011 0000001010100 0000001010101 \
    0000001011010 0000001011011 0000001100100 0000001100101";
/// 1792 to 2560 in steps of 64, for both colours.
const EXTENDED: &str = "\
    00000001000 00000001100 00000001101 000000010010 000000010011 000000010100 \
    000000010101 000000010110 000000010111 000000011100 000000011101 000000011110 \
    000000011111";

const EOL: &str = "000000000001";

/// Bits from the most significant end of each byte (FillOrder 1).
#[derive(Default)]
pub struct MsbWriter {
    pub bytes: Vec<u8>,
    used: usize,
}

impl MsbWriter {
    pub fn put(&mut self, code: &str) {
        for bit in code.bytes() {
            if self.used.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= (bit - b'0') << (7 - self.used % 8);
            self.used += 1;
        }
    }

    pub fn number(&mut self, value: u32, bits: usize) {
        self.put(&format!("{value:0bits$b}"));
    }

    /// One bits up to the next byte, as JPEG pads (T.81 F.1.2.3).
    pub fn fill_with_ones(&mut self) {
        while !self.used.is_multiple_of(8) {
            self.put("1");
        }
    }

    pub fn align(&mut self) {
        self.used = self.bytes.len() * 8;
    }
}

/// A row of pixels, `true` for the runs the codes call black.
type Row = [bool];

fn run(out: &mut MsbWriter, black: bool, mut length: usize) {
    let codes: Vec<&str> = if black { BLACK } else { WHITE }.split(' ').collect();
    while length >= 2560 {
        out.put(EXTENDED.split(' ').next_back().unwrap());
        length -= 2560;
    }
    if length >= 1792 {
        out.put(EXTENDED.split(' ').nth(length / 64 - 28).unwrap());
    } else if length >= 64 {
        out.put(codes[63 + length / 64]);
    }
    out.put(codes[length % 64]);
}

/// The first place after `from` where a run of the colour other than `black`
/// starts or, on the current row, goes on.
fn run_end(row: &Row, from: usize, black: bool) -> usize {
    (from..row.len())
        .find(|&at| row[at] != black)
        .unwrap_or(row.len())
}

fn one_dimensional(out: &mut MsbWriter, row: &Row) {
    let (mut at, mut black) = (0, false);
    loop {
        let end = run_end(row, at, black);
        run(out, black, end - at);
        (at, black) = (end, !black);
        if at == row.len() {
            return;
        }
    }
}

fn two_dimensional(out: &mut MsbWriter, above: &Row, row: &Row) {
    let width = row.len();
    // `None` is the imaginary white pixel before the row.
    let (mut a0, mut black) = (None, false);
    loop {
        let from = a0.unwrap_or(0);
        let a1 = run_end(row, from, black);
        let first = a0.map_or(0, |at: usize| at + 1);
        let b1 = (first..width)
            .find(|&at| above[at] != black && (at > 0 && above[at - 1]) == black)
            .unwrap_or(width);
        let b2 = run_end(above, b1, !black);
        if b2 < a1 {
            out.put("0001");
            a0 = Some(b2);
            continue;
        }
        let vertical = match a1 as i64 - b1 as i64 {
            0 => "1",
            1 => "011",
            2 => "000011",
            3 => "0000011",
            -1 => "010",
            -2 => "000010",
            -3 => "0000010",
            _ => "",
        };
        let reached = if vertical.is_empty() {
            let a2 = run_end(row, a1, !black);
            out.put("001");
            run(out, black, a1 - from);
            run(out, !black, a2 - a1);
            a2
        } else {
            out.put(vertical);
            black = !black;
            a1
        };
        if reached == width {
            return;
        }
        a0 = Some(reached);
    }
}

/// Compression 2: "New rows always begin on the next available byte boundary."
pub fn huffman(rows: &[Vec<bool>]) -> Vec<u8> {
    let mut out = MsbWriter::default();
    for row in rows {
        one_dimensional(&mut out, row);
        out.align();
    }
    out.bytes
}

/// Compression 3 (T.4), with an EOL before every row. In two dimensions, each
/// EOL has a tag bit: 1 before a row coded in one dimension, which every
/// `k`th is.
pub fn group3(rows: &[Vec<bool>], k: Option<usize>, fill: bool, end: bool) -> Vec<u8> {
    let mut out = MsbWriter::default();
    let eol = |out: &mut MsbWriter| {
        while fill && out.used % 8 != 4 {
            out.put("0"); // so that the EOL ends on a byte boundary
        }
        out.put(EOL);
    };
    for (at, row) in rows.iter().enumerate() {
        eol(&mut out);
        match k {
            None => one_dimensional(&mut out, row),
            Some(k) if at.is_multiple_of(k) => {
                out.put("1");
                one_dimensional(&mut out, row);
            }
            Some(_) => {
                out.put("0");
                two_dimensional(&mut out, &rows[at - 1], row);
            }
        }
    }
    if end {
        for _ in 0..6 {
            out.put(EOL); // return to control
            out.put(if k.is_some() { "1" } else { "" });
        }
    }
    out.bytes
}

/// Compression 4 (T.6). The row before the first is white.
pub fn group4(rows: &[Vec<bool>], end: bool) -> Vec<u8> {
    let mut out = MsbWriter::default();
    let mut above = vec![false; rows[0].len()];
    for row in rows {
        two_dimensional(&mut out, &above, row);
        above.clone_from(row);
    }
    if end {
        out.put(EOL);
        out.put(EOL);
    }
    out.bytes
}
