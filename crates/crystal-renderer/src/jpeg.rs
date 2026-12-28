//! Crystal's own JPEG decoder: baseline and progressive Huffman-coded
//! JPEG (SOF0, SOF1, SOF2) with 8-bit samples, any chroma subsampling,
//! restart intervals, greyscale, YCbCr, RGB, CMYK and YCCK, and the EXIF
//! orientation tag. Arithmetic coding, lossless, and 12-bit JPEG are
//! refused.
//!
//! Memory: a single-scan baseline file is decoded one MCU row at a time,
//! so besides the output only one row of blocks is held. Progressive and
//! multi-scan files keep their coefficients (two bytes per sample) until
//! the last scan. Reduced (DCT-scaled) they keep only the low frequencies
//! the smaller output can show, plus one bit per other coefficient saying
//! whether it is non-zero, which progressive refinement needs to parse:
//! at 1/8 a quarter to a twelfth of the full-size store.

use crate::image::ArgbImage;
use std::io;

/// Natural (row-major) index of each zig-zag coefficient position.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// A decoded JPEG and its EXIF orientation (1–8; 1 when absent).
#[derive(Debug)]
pub struct JpegImage {
    pub image: ArgbImage,
    pub orientation: u8,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn unsupported(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, message)
}

/// Decodes a JPEG file held in `data`, refusing images of more than
/// `max_pixels` pixels.
pub fn decode_jpeg(data: &[u8], max_pixels: usize) -> io::Result<JpegImage> {
    Decoder::new(data, max_pixels, 1).decode()
}

/// Like [`decode_jpeg`], but the picture comes out `1 / reduce` of its
/// size on each side (rounded up), each pixel the average of the
/// `reduce`×`reduce` pixels it stands for (of the picture's frequencies
/// the output can show, for progressive and multi-scan files). `reduce` is
/// 1, 2, 4 or 8 (other values are taken as the next lower one).
/// `max_pixels` still bounds the full size. The output, and the
/// coefficients a progressive file keeps, shrink by about `reduce²`.
pub fn decode_jpeg_reduced(data: &[u8], max_pixels: usize, reduce: u32) -> io::Result<JpegImage> {
    let reduce = match reduce {
        8.. => 8,
        4..=7 => 4,
        2 | 3 => 2,
        _ => 1,
    };
    Decoder::new(data, max_pixels, reduce).decode()
}

/// The width and height a JPEG's frame header gives, without decoding.
pub fn jpeg_size(data: &[u8]) -> Option<(u32, u32)> {
    if data.get(..2) != Some(&[0xff, 0xd8]) {
        return None;
    }
    let mut pos = 2;
    while pos + 4 <= data.len() {
        if data[pos] != 0xff {
            pos += 1;
            continue;
        }
        let marker = data[pos + 1];
        if marker == 0xff || marker == 0x00 || marker == 0x01 || (0xd0..=0xd8).contains(&marker) {
            pos += if marker == 0xff { 1 } else { 2 };
            continue;
        }
        let length = usize::from(data[pos + 2]) << 8 | usize::from(data[pos + 3]);
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let header = data.get(pos + 4..pos + 9)?;
            let height = u32::from(header[1]) << 8 | u32::from(header[2]);
            let width = u32::from(header[3]) << 8 | u32::from(header[4]);
            return (width > 0 && height > 0).then_some((width, height));
        }
        if marker == 0xd9 || marker == 0xda || length < 2 {
            return None;
        }
        pos += 2 + length;
    }
    None
}

#[derive(Clone)]
struct Huffman {
    /// `(length << 8) | value` for codes of up to [`FAST_BITS`] bits, 0
    /// when the prefix needs the slow path.
    fast: Vec<u16>,
    max_code: [i32; 18],
    val_offset: [i32; 17],
    values: Vec<u8>,
}

const FAST_BITS: u32 = 9;

impl Huffman {
    fn new(counts: &[u8; 16], values: &[u8]) -> io::Result<Self> {
        let mut fast = vec![0u16; 1 << FAST_BITS];
        let mut max_code = [-1i32; 18];
        let mut val_offset = [0i32; 17];
        let mut code = 0i32;
        let mut k = 0usize;
        for length in 1..=16usize {
            let count = counts[length - 1] as usize;
            val_offset[length] = k as i32 - code;
            for _ in 0..count {
                if length as u32 <= FAST_BITS {
                    let shift = FAST_BITS - length as u32;
                    let first = (code as usize) << shift;
                    for entry in fast.iter_mut().skip(first).take(1 << shift) {
                        *entry = (length as u16) << 8 | u16::from(values[k]);
                    }
                }
                code += 1;
                k += 1;
            }
            if count > 0 {
                max_code[length] = code - 1;
            }
            if code > 1 << length {
                return Err(invalid("JPEG Huffman table is over-subscribed"));
            }
            code <<= 1;
        }
        max_code[17] = i32::MAX;
        Ok(Self {
            fast,
            max_code,
            val_offset,
            values: values.to_vec(),
        })
    }
}

/// Entropy-coded bits of one scan, with byte stuffing removed. A marker
/// (or the end of data) reads as zero bits.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u64,
    count: u32,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            acc: 0,
            count: 0,
        }
    }

    fn fill(&mut self) {
        while self.count <= 56 {
            let mut byte = 0u8;
            if let Some(&value) = self.data.get(self.pos) {
                if value != 0xff {
                    byte = value;
                    self.pos += 1;
                } else if self.data.get(self.pos + 1) == Some(&0) {
                    byte = 0xff;
                    self.pos += 2;
                }
                // Otherwise a marker: stay on it and feed zeros.
            }
            self.acc |= u64::from(byte) << (56 - self.count);
            self.count += 8;
        }
    }

    fn bits(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        if self.count < n {
            self.fill();
        }
        let value = (self.acc >> (64 - n)) as u32;
        self.acc <<= n;
        self.count -= n;
        value
    }

    fn bit(&mut self) -> bool {
        self.bits(1) != 0
    }

    /// Reads `n` bits as a signed JPEG magnitude (`EXTEND`).
    fn extend(&mut self, n: u32) -> i32 {
        if n == 0 {
            return 0;
        }
        if n > 16 {
            // Corrupt data; the value is meaningless but harmless.
            return 0;
        }
        let value = self.bits(n) as i32;
        if value < 1 << (n - 1) {
            value - (1 << n) + 1
        } else {
            value
        }
    }

    fn decode(&mut self, table: &Huffman) -> io::Result<u8> {
        if self.count < 16 {
            self.fill();
        }
        let entry = table.fast[(self.acc >> (64 - FAST_BITS)) as usize];
        if entry != 0 {
            let length = u32::from(entry >> 8);
            self.acc <<= length;
            self.count -= length;
            return Ok(entry as u8);
        }
        for length in FAST_BITS + 1..=16 {
            let code = (self.acc >> (64 - length)) as i32;
            if code <= table.max_code[length as usize] {
                self.acc <<= length;
                self.count -= length;
                let index = (table.val_offset[length as usize] + code) as usize;
                return table
                    .values
                    .get(index)
                    .copied()
                    .ok_or_else(|| invalid("JPEG Huffman code out of range"));
            }
        }
        Err(invalid("JPEG has a bad Huffman code"))
    }

    /// Skips to just past the next RSTn marker and clears the bit buffer.
    fn restart(&mut self) {
        self.acc = 0;
        self.count = 0;
        while self.pos + 1 < self.data.len() {
            if self.data[self.pos] == 0xff && (0xd0..=0xd7).contains(&self.data[self.pos + 1]) {
                self.pos += 2;
                return;
            }
            self.pos += 1;
        }
        self.pos = self.data.len();
    }
}

#[derive(Clone, Debug, Default)]
struct Component {
    id: u8,
    h: usize,
    v: usize,
    quant: usize,
    /// Blocks across and down that carry image data.
    blocks_w: usize,
    blocks_h: usize,
    /// Blocks across and down in the MCU-padded grid.
    padded_w: usize,
    padded_h: usize,
    dc_table: usize,
    ac_table: usize,
    dc_pred: i32,
    /// For each output column, the column of this component's samples.
    x_map: Vec<u32>,
    /// Coefficients in natural order, `keep²` per block (the top-left
    /// `keep`×`keep` of the 8×8). Holds either every block row
    /// (progressive, multi-scan) or one MCU row (streaming, `keep` 8).
    coefs: Vec<i16>,
    /// Frequencies kept per side: 8, or fewer in a reduced
    /// progressive or multi-scan decode.
    keep: usize,
    /// With `keep` below 8, a bit per natural position of each block:
    /// set when that dropped coefficient is non-zero.
    nonzero: Vec<u64>,
}

impl Component {
    /// Block `index` of a reduced store as 64 natural-order coefficients,
    /// the dropped ones 0. `false` when out of range.
    fn load(&self, index: usize, out: &mut [i16; 64]) -> bool {
        let keep = self.keep;
        let Some(kept) = self
            .coefs
            .get(index * keep * keep..(index + 1) * keep * keep)
        else {
            return false;
        };
        out.fill(0);
        for (row, line) in kept.chunks_exact(keep).enumerate() {
            out[row * 8..row * 8 + keep].copy_from_slice(line);
        }
        true
    }
}

/// One block's coefficients as a scan decodes them, by natural position.
trait Coefficients {
    fn get(&self, position: usize) -> i16;
    fn set(&mut self, position: usize, value: i16);
}

/// All 64 coefficients.
struct FullBlock<'a>(&'a mut [i16]);

impl Coefficients for FullBlock<'_> {
    fn get(&self, position: usize) -> i16 {
        self.0[position]
    }

    fn set(&mut self, position: usize, value: i16) {
        self.0[position] = value;
    }
}

/// The top-left `keep`×`keep` coefficients, and of the rest only whether
/// each is non-zero (all progressive refinement needs to parse; a dropped
/// non-zero coefficient reads as 1).
struct ReducedBlock<'a> {
    kept: &'a mut [i16],
    keep: usize,
    nonzero: &'a mut u64,
}

impl Coefficients for ReducedBlock<'_> {
    fn get(&self, position: usize) -> i16 {
        let (row, column) = (position / 8, position % 8);
        if row < self.keep && column < self.keep {
            self.kept[row * self.keep + column]
        } else {
            i16::from(*self.nonzero >> position & 1 == 1)
        }
    }

    fn set(&mut self, position: usize, value: i16) {
        let (row, column) = (position / 8, position % 8);
        if row < self.keep && column < self.keep {
            self.kept[row * self.keep + column] = value;
        } else if value != 0 {
            *self.nonzero |= 1 << position;
        } else {
            *self.nonzero &= !(1 << position);
        }
    }
}

/// The frequencies per side a component needs when its output is
/// `reduce` times smaller: one output pixel spans
/// `reduce · h / h_max` of its samples across (and likewise down), so
/// `8 / span` of a block's frequencies show.
fn kept_frequencies(
    reduce: usize,
    (h, h_max): (usize, usize),
    (v, v_max): (usize, usize),
) -> usize {
    let across = (8 * h_max).div_ceil(reduce * h);
    let down = (8 * v_max).div_ceil(reduce * v);
    across.max(down).clamp(1, 8)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ColorTransform {
    Grey,
    YCbCr,
    Rgb,
    Cmyk,
    Ycck,
}

struct Frame {
    width: usize,
    height: usize,
    progressive: bool,
    components: Vec<Component>,
    v_max: usize,
    mcus_x: usize,
    mcus_y: usize,
    /// Coefficients held for one MCU row only.
    streaming: bool,
    /// Output pixels per side of each `reduce`×`reduce` box of the image.
    reduce: usize,
}

/// Rows for a reduced decode: one full-size row, and the box sums of the
/// output row being built.
#[derive(Default)]
struct Reduction {
    row: Vec<u32>,
    sums: Vec<u32>,
}

struct Decoder<'a> {
    data: &'a [u8],
    max_pixels: usize,
    pos: usize,
    quant: [[u16; 64]; 4],
    dc: [Option<Huffman>; 4],
    ac: [Option<Huffman>; 4],
    restart_interval: usize,
    frame: Option<Frame>,
    adobe: Option<u8>,
    jfif: bool,
    orientation: u8,
    eob_run: u32,
    planes: [Vec<u8>; 4],
    output: Vec<u32>,
    scans: usize,
    reduce: usize,
    reduction: Reduction,
}

impl<'a> Decoder<'a> {
    fn new(data: &'a [u8], max_pixels: usize, reduce: u32) -> Self {
        Self {
            data,
            max_pixels,
            pos: 0,
            quant: [[1; 64]; 4],
            dc: [None, None, None, None],
            ac: [None, None, None, None],
            restart_interval: 0,
            frame: None,
            adobe: None,
            jfif: false,
            orientation: 1,
            eob_run: 0,
            planes: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
            output: Vec::new(),
            scans: 0,
            reduce: reduce as usize,
            reduction: Reduction::default(),
        }
    }

    fn u8(&mut self) -> io::Result<u8> {
        let value = *self
            .data
            .get(self.pos)
            .ok_or_else(|| invalid("JPEG ends early"))?;
        self.pos += 1;
        Ok(value)
    }

    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from(self.u8()?) << 8 | u16::from(self.u8()?))
    }

    /// The payload of the marker segment at `pos`, advancing past it.
    fn segment(&mut self) -> io::Result<&'a [u8]> {
        let length = self.u16()? as usize;
        if length < 2 || self.pos + length - 2 > self.data.len() {
            return Err(invalid("JPEG segment overruns the file"));
        }
        let segment = &self.data[self.pos..self.pos + length - 2];
        self.pos += length - 2;
        Ok(segment)
    }

    fn decode(mut self) -> io::Result<JpegImage> {
        if self.data.get(..2) != Some(&[0xff, 0xd8]) {
            return Err(invalid("not a JPEG file"));
        }
        self.pos = 2;
        // Find each marker, tolerating fill bytes and junk.
        while let Some(offset) = self.data[self.pos..].iter().position(|&b| b == 0xff) {
            self.pos += offset;
            while self.data.get(self.pos) == Some(&0xff) {
                self.pos += 1;
            }
            let Ok(marker) = self.u8() else {
                break;
            };
            match marker {
                0x00 | 0x01 | 0xd8 | 0xd0..=0xd7 => {}
                0xd9 => break,
                0xc0..=0xc2 => {
                    let segment = self.segment()?;
                    self.start_frame(segment, marker == 0xc2)?;
                }
                0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf => {
                    return Err(unsupported(
                        "lossless, hierarchical, and arithmetic-coded JPEG are not supported",
                    ));
                }
                0xc4 => {
                    let segment = self.segment()?;
                    self.define_huffman(segment)?;
                }
                0xdb => {
                    let segment = self.segment()?;
                    self.define_quant(segment)?;
                }
                0xdd => {
                    let segment = self.segment()?;
                    if segment.len() < 2 {
                        return Err(invalid("JPEG DRI segment is short"));
                    }
                    self.restart_interval = usize::from(segment[0]) << 8 | usize::from(segment[1]);
                }
                0xda => {
                    let segment = self.segment()?;
                    self.scan(segment)?;
                }
                0xe0 => {
                    let segment = self.segment()?;
                    self.jfif |= segment.starts_with(b"JFIF\0");
                }
                0xe1 => {
                    let segment = self.segment()?;
                    if let Some(exif) = segment.strip_prefix(b"Exif\0\0") {
                        self.orientation = exif_orientation(exif).unwrap_or(1);
                    }
                }
                0xee => {
                    let segment = self.segment()?;
                    if segment.len() >= 12 && segment.starts_with(b"Adobe") {
                        self.adobe = Some(segment[11]);
                    }
                }
                _ => {
                    self.segment()?;
                }
            }
        }
        // Emit whatever the scans produced, so a truncated file still
        // shows its top part.
        let frame = self
            .frame
            .as_ref()
            .ok_or_else(|| invalid("JPEG has no frame"))?;
        if self.scans == 0 {
            return Err(invalid("JPEG has no image data"));
        }
        if !frame.streaming {
            for row in 0..frame.mcus_y {
                self.emit_row(row);
            }
        }
        let frame = self.frame.take().expect("frame checked above");
        Ok(JpegImage {
            image: ArgbImage {
                width: frame.width.div_ceil(frame.reduce) as u32,
                height: frame.height.div_ceil(frame.reduce) as u32,
                pixels: self.output,
            },
            orientation: self.orientation,
        })
    }

    fn define_quant(&mut self, mut segment: &[u8]) -> io::Result<()> {
        while let Some((&info, rest)) = segment.split_first() {
            let precision = info >> 4;
            let id = usize::from(info & 15);
            if id > 3 {
                return Err(invalid("JPEG quantization table id is out of range"));
            }
            let size = if precision == 0 { 64 } else { 128 };
            if rest.len() < size {
                return Err(invalid("JPEG quantization table is short"));
            }
            for (k, &natural) in ZIGZAG.iter().enumerate() {
                self.quant[id][natural] = if precision == 0 {
                    u16::from(rest[k])
                } else {
                    u16::from(rest[2 * k]) << 8 | u16::from(rest[2 * k + 1])
                };
            }
            segment = &rest[size..];
        }
        Ok(())
    }

    fn define_huffman(&mut self, mut segment: &[u8]) -> io::Result<()> {
        while segment.len() >= 17 {
            let class = segment[0] >> 4;
            let id = usize::from(segment[0] & 15);
            if class > 1 || id > 3 {
                return Err(invalid("JPEG Huffman table id is out of range"));
            }
            let counts: [u8; 16] = segment[1..17].try_into().expect("16 bytes");
            let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
            if total > 256 || segment.len() < 17 + total {
                return Err(invalid("JPEG Huffman table is short"));
            }
            let table = Huffman::new(&counts, &segment[17..17 + total])?;
            if class == 0 {
                self.dc[id] = Some(table);
            } else {
                self.ac[id] = Some(table);
            }
            segment = &segment[17 + total..];
        }
        Ok(())
    }

    fn start_frame(&mut self, segment: &[u8], progressive: bool) -> io::Result<()> {
        if self.frame.is_some() {
            return Err(unsupported("JPEG with several frames is not supported"));
        }
        if segment.len() < 6 {
            return Err(invalid("JPEG frame header is short"));
        }
        if segment[0] != 8 {
            return Err(unsupported("only 8-bit JPEG is supported"));
        }
        let height = usize::from(segment[1]) << 8 | usize::from(segment[2]);
        let width = usize::from(segment[3]) << 8 | usize::from(segment[4]);
        let count = usize::from(segment[5]);
        if width == 0 || height == 0 {
            return Err(unsupported(
                "JPEG without a height in its frame is not supported",
            ));
        }
        if width.saturating_mul(height) > self.max_pixels {
            return Err(unsupported("JPEG is larger than Crystal's image limit"));
        }
        if !matches!(count, 1 | 3 | 4) || segment.len() < 6 + count * 3 {
            return Err(invalid("JPEG has an unsupported component count"));
        }
        let mut components = Vec::with_capacity(count);
        for c in 0..count {
            let base = 6 + c * 3;
            let h = usize::from(segment[base + 1] >> 4);
            let v = usize::from(segment[base + 1] & 15);
            let quant = usize::from(segment[base + 2]);
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) || quant > 3 {
                return Err(invalid("JPEG component header is out of range"));
            }
            components.push(Component {
                id: segment[base],
                h,
                v,
                quant,
                keep: 8,
                ..Component::default()
            });
        }
        if count == 1 {
            // A single component is never subsampled against anything.
            components[0].h = 1;
            components[0].v = 1;
        }
        let h_max = components.iter().map(|c| c.h).max().unwrap_or(1);
        let v_max = components.iter().map(|c| c.v).max().unwrap_or(1);
        let mcus_x = width.div_ceil(8 * h_max);
        let mcus_y = height.div_ceil(8 * v_max);
        for component in &mut components {
            component.blocks_w = (width * component.h).div_ceil(h_max).div_ceil(8);
            component.blocks_h = (height * component.v).div_ceil(v_max).div_ceil(8);
            component.padded_w = mcus_x * component.h;
            component.padded_h = mcus_y * component.v;
            component.x_map = (0..width)
                .map(|x| (x * component.h / h_max) as u32)
                .collect();
        }
        for (plane, component) in self.planes.iter_mut().zip(&components) {
            plane.resize(component.padded_w * 8 * component.v * 8, 0);
        }
        let reduce = self.reduce.max(1);
        self.output = vec![0xff00_0000; width.div_ceil(reduce) * height.div_ceil(reduce)];
        if reduce > 1 {
            self.reduction.row = vec![0; width];
            self.reduction.sums = vec![0; width.div_ceil(reduce) * 3];
        }
        self.frame = Some(Frame {
            width,
            height,
            progressive,
            components,
            v_max,
            mcus_x,
            mcus_y,
            streaming: false,
            reduce,
        });
        Ok(())
    }

    fn color_transform(&self, frame: &Frame) -> ColorTransform {
        match frame.components.len() {
            1 => ColorTransform::Grey,
            3 => {
                let ids: Vec<u8> = frame.components.iter().map(|c| c.id).collect();
                match self.adobe {
                    Some(0) => ColorTransform::Rgb,
                    Some(_) => ColorTransform::YCbCr,
                    None if !self.jfif && ids == b"RGB" => ColorTransform::Rgb,
                    None => ColorTransform::YCbCr,
                }
            }
            _ => match self.adobe {
                Some(2) => ColorTransform::Ycck,
                _ => ColorTransform::Cmyk,
            },
        }
    }

    fn scan(&mut self, segment: &[u8]) -> io::Result<()> {
        let mut frame = self
            .frame
            .take()
            .ok_or_else(|| invalid("JPEG scan before its frame"))?;
        let result = self.scan_frame(&mut frame, segment);
        self.frame = Some(frame);
        result
    }

    fn scan_frame(&mut self, frame: &mut Frame, segment: &[u8]) -> io::Result<()> {
        let count = usize::from(
            *segment
                .first()
                .ok_or_else(|| invalid("JPEG scan is empty"))?,
        );
        if count == 0 || count > 4 || segment.len() < 1 + count * 2 + 3 {
            return Err(invalid("JPEG scan header is malformed"));
        }
        let mut members = Vec::with_capacity(count);
        for i in 0..count {
            let id = segment[1 + i * 2];
            let tables = segment[2 + i * 2];
            let index = frame
                .components
                .iter()
                .position(|c| c.id == id)
                .ok_or_else(|| invalid("JPEG scan names an unknown component"))?;
            frame.components[index].dc_table = usize::from(tables >> 4) & 3;
            frame.components[index].ac_table = usize::from(tables & 15) & 3;
            members.push(index);
        }
        let tail = &segment[1 + count * 2..];
        let (ss, se, ah, al) = (
            usize::from(tail[0]),
            usize::from(tail[1]),
            u32::from(tail[2] >> 4),
            u32::from(tail[2] & 15),
        );
        if frame.progressive
            && (ss > se || se > 63 || (ss == 0 && se != 0) || (ss > 0 && count != 1) || al > 13)
        {
            return Err(invalid("JPEG progressive scan parameters are invalid"));
        }
        // A sequential scan always covers every coefficient, whatever its
        // header says (as libjpeg tolerates).

        // Allocate coefficient storage on the first scan.
        if self.scans == 0 {
            frame.streaming = !frame.progressive && count == frame.components.len();
            let h_max = frame.components.iter().map(|c| c.h).max().unwrap_or(1);
            for component in &mut frame.components {
                let rows = if frame.streaming {
                    component.v
                } else {
                    component.padded_h
                };
                if !frame.streaming && frame.reduce > 1 {
                    component.keep = kept_frequencies(
                        frame.reduce,
                        (component.h, h_max),
                        (component.v, frame.v_max),
                    );
                }
                let blocks = component.padded_w * rows;
                component.coefs = vec![0; blocks * component.keep * component.keep];
                if component.keep < 8 {
                    component.nonzero = vec![0; blocks];
                }
            }
        }
        self.scans += 1;
        for component in &mut frame.components {
            component.dc_pred = 0;
        }
        self.eob_run = 0;

        // The entropy-coded data runs to the next marker other than RSTn.
        let data: &'a [u8] = self.data;
        let start = self.pos;
        let mut end = start;
        while end + 1 < data.len() {
            if data[end] == 0xff {
                let next = data[end + 1];
                if next != 0 && !(0xd0..=0xd7).contains(&next) {
                    break;
                }
            }
            end += 1;
        }
        if end + 1 >= data.len() {
            end = data.len();
        }
        self.pos = end;
        let mut bits = Bits::new(&data[start..end]);

        let single = count == 1;
        let (units_x, units_y) = if single {
            let c = &frame.components[members[0]];
            (c.blocks_w, c.blocks_h)
        } else {
            (frame.mcus_x, frame.mcus_y)
        };
        let interval = self.restart_interval;
        let mut until_restart = interval;
        let transform = self.color_transform(frame);
        for unit_y in 0..units_y {
            for unit_x in 0..units_x {
                if interval > 0 {
                    if until_restart == 0 {
                        bits.restart();
                        for component in &mut frame.components {
                            component.dc_pred = 0;
                        }
                        self.eob_run = 0;
                        until_restart = interval;
                    }
                    until_restart -= 1;
                }
                if single {
                    let index = members[0];
                    self.decode_block(frame, index, unit_x, unit_y, &mut bits, ss, se, ah, al)?;
                } else {
                    for &index in &members {
                        let (h, v) = (frame.components[index].h, frame.components[index].v);
                        for by in 0..v {
                            for bx in 0..h {
                                self.decode_block(
                                    frame,
                                    index,
                                    unit_x * h + bx,
                                    unit_y * v + by,
                                    &mut bits,
                                    ss,
                                    se,
                                    ah,
                                    al,
                                )?;
                            }
                        }
                    }
                }
            }
            if frame.streaming {
                emit_row(
                    frame,
                    transform,
                    &self.quant,
                    &mut self.planes,
                    &mut self.output,
                    &mut self.reduction,
                    unit_y,
                );
                for component in &mut frame.components {
                    component.coefs.fill(0);
                }
            }
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "JPEG scan decoder inner loop passes component and MCU geometry directly"
    )]
    fn decode_block(
        &mut self,
        frame: &mut Frame,
        index: usize,
        bx: usize,
        by: usize,
        bits: &mut Bits<'_>,
        ss: usize,
        se: usize,
        ah: u32,
        al: u32,
    ) -> io::Result<()> {
        let progressive = frame.progressive;
        let streaming = frame.streaming;
        let component = &mut frame.components[index];
        let row = if streaming { by % component.v } else { by };
        let block_index = row * component.padded_w + bx;
        let tables = (component.dc_table, component.ac_table);
        if component.keep == 8 {
            let offset = block_index * 64;
            let Some(block) = component.coefs.get_mut(offset..offset + 64) else {
                return Err(invalid("JPEG block lies outside its component"));
            };
            return self.decode_coefficients(
                tables,
                progressive,
                &mut component.dc_pred,
                &mut FullBlock(block),
                bits,
                (ss, se, ah, al),
            );
        }
        let keep = component.keep;
        let (Some(kept), Some(nonzero)) = (
            component
                .coefs
                .get_mut(block_index * keep * keep..(block_index + 1) * keep * keep),
            component.nonzero.get_mut(block_index),
        ) else {
            return Err(invalid("JPEG block lies outside its component"));
        };
        self.decode_coefficients(
            tables,
            progressive,
            &mut component.dc_pred,
            &mut ReducedBlock {
                kept,
                keep,
                nonzero,
            },
            bits,
            (ss, se, ah, al),
        )
    }

    /// Decodes one block's part of a scan into `block` (64 coefficients in
    /// natural order), `(ss, se, ah, al)` being the scan's spectral range
    /// and successive approximation.
    fn decode_coefficients(
        &mut self,
        (dc_table, ac_table): (usize, usize),
        progressive: bool,
        dc_pred: &mut i32,
        block: &mut impl Coefficients,
        bits: &mut Bits<'_>,
        (ss, se, ah, al): (usize, usize, u32, u32),
    ) -> io::Result<()> {
        if !progressive {
            let dc = self.dc[dc_table]
                .as_ref()
                .ok_or_else(|| invalid("JPEG uses a missing DC table"))?;
            let ac = self.ac[ac_table]
                .as_ref()
                .ok_or_else(|| invalid("JPEG uses a missing AC table"))?;
            let size = bits.decode(dc)?;
            *dc_pred = dc_pred.wrapping_add(bits.extend(u32::from(size)));
            block.set(0, *dc_pred as i16);
            let mut k = 1;
            while k < 64 {
                let rs = bits.decode(ac)?;
                let (run, size) = (usize::from(rs >> 4), u32::from(rs & 15));
                if size == 0 {
                    if run != 15 {
                        break;
                    }
                    k += 16;
                    continue;
                }
                k += run;
                if k > 63 {
                    break;
                }
                block.set(ZIGZAG[k], bits.extend(size) as i16);
                k += 1;
            }
            return Ok(());
        }
        if ss == 0 {
            // DC scan.
            if ah == 0 {
                let dc = self.dc[dc_table]
                    .as_ref()
                    .ok_or_else(|| invalid("JPEG uses a missing DC table"))?;
                let size = bits.decode(dc)?;
                *dc_pred = dc_pred.wrapping_add(bits.extend(u32::from(size)));
                block.set(0, dc_pred.wrapping_shl(al) as i16);
            } else if bits.bit() {
                block.set(0, block.get(0) | 1 << al);
            }
            return Ok(());
        }
        let ac = self.ac[ac_table]
            .as_ref()
            .ok_or_else(|| invalid("JPEG uses a missing AC table"))?;
        if ah == 0 {
            // AC first pass.
            if self.eob_run > 0 {
                self.eob_run -= 1;
                return Ok(());
            }
            let mut k = ss;
            while k <= se {
                let rs = bits.decode(ac)?;
                let (run, size) = (u32::from(rs >> 4), u32::from(rs & 15));
                if size == 0 {
                    if run < 15 {
                        self.eob_run = (1 << run) - 1;
                        if run > 0 {
                            self.eob_run += bits.bits(run);
                        }
                        break;
                    }
                    k += 16;
                    continue;
                }
                k += run as usize;
                if k > 63 {
                    break;
                }
                block.set(ZIGZAG[k], (bits.extend(size) * (1 << al)) as i16);
                k += 1;
            }
            return Ok(());
        }
        // AC refinement.
        let p1 = 1i16 << al;
        let m1 = -1i16 << al;
        let mut k = ss;
        if self.eob_run == 0 {
            while k <= se {
                let rs = bits.decode(ac)?;
                let mut run = i32::from(rs >> 4);
                let size = rs & 15;
                let mut value = 0i16;
                if size != 0 {
                    value = if bits.bit() { p1 } else { m1 };
                } else if run != 15 {
                    self.eob_run = 1 << run;
                    if run > 0 {
                        self.eob_run += bits.bits(run as u32);
                    }
                    break;
                }
                while k <= se {
                    let coef = block.get(ZIGZAG[k]);
                    if coef != 0 {
                        if bits.bit() && coef & p1 == 0 {
                            let step = if coef >= 0 { p1 } else { m1 };
                            block.set(ZIGZAG[k], coef.wrapping_add(step));
                        }
                    } else {
                        if run == 0 {
                            break;
                        }
                        run -= 1;
                    }
                    k += 1;
                }
                if value != 0 && k <= 63 {
                    block.set(ZIGZAG[k], value);
                }
                k += 1;
            }
        }
        if self.eob_run > 0 {
            while k <= se {
                let coef = block.get(ZIGZAG[k]);
                if coef != 0 && bits.bit() && coef & p1 == 0 {
                    let step = if coef >= 0 { p1 } else { m1 };
                    block.set(ZIGZAG[k], coef.wrapping_add(step));
                }
                k += 1;
            }
            self.eob_run -= 1;
        }
        Ok(())
    }

    fn emit_row(&mut self, row: usize) {
        let Some(frame) = self.frame.as_ref() else {
            return;
        };
        let transform = self.color_transform(frame);
        emit_row(
            frame,
            transform,
            &self.quant,
            &mut self.planes,
            &mut self.output,
            &mut self.reduction,
            row,
        );
    }
}

/// Inverse-transforms MCU row `row` and writes its pixels to `output`
/// (box-averaged through `reduction` when the frame is reduced).
fn emit_row(
    frame: &Frame,
    transform: ColorTransform,
    quant: &[[u16; 64]; 4],
    planes: &mut [Vec<u8>; 4],
    output: &mut [u32],
    reduction: &mut Reduction,
    row: usize,
) {
    let mcu_height = 8 * frame.v_max;
    let top = row * mcu_height;
    if top >= frame.height {
        return;
    }
    let rows = mcu_height.min(frame.height - top);
    // One plane per component covering this MCU row, reusing `planes` across rows.
    for (component, plane) in frame.components.iter().zip(planes.iter_mut()) {
        let stride = component.padded_w * 8;
        let needed = stride * component.v * 8;
        if plane.len() < needed {
            plane.resize(needed, 0);
        }
        let q = &quant[component.quant];
        for by in 0..component.v {
            let stored = if frame.streaming {
                by
            } else {
                row * component.v + by
            };
            for bx in 0..component.padded_w {
                let index = stored * component.padded_w + bx;
                let mut expanded = [0i16; 64];
                let block = if component.keep == 8 {
                    let Some(block) = component.coefs.get(index * 64..(index + 1) * 64) else {
                        continue;
                    };
                    block
                } else {
                    // The dropped frequencies are left out of the picture.
                    if !component.load(index, &mut expanded) {
                        continue;
                    }
                    &expanded[..]
                };
                idct_block(block, q, &mut plane[by * 8 * stride + bx * 8..], stride);
            }
        }
    }
    let width = frame.width;
    for y in 0..rows {
        // Each component's samples for this output row, and which of them
        // each output column takes (nearest upsampling).
        let mut lines: [&[u8]; 4] = [&[]; 4];
        for (c, component) in frame.components.iter().enumerate() {
            let stride = component.padded_w * 8;
            let sy = y * component.v / frame.v_max;
            lines[c] = &planes[c][sy * stride..(sy + 1) * stride];
        }
        let at = |c: usize, x: usize| i32::from(lines[c][frame.components[c].x_map[x] as usize]);
        let out = if frame.reduce == 1 {
            &mut output[(top + y) * width..(top + y + 1) * width]
        } else {
            &mut reduction.row[..width]
        };
        match transform {
            ColorTransform::Grey => {
                for (pixel, &g) in out.iter_mut().zip(lines[0]) {
                    let g = u32::from(g);
                    *pixel = 0xff00_0000 | g << 16 | g << 8 | g;
                }
            }
            ColorTransform::Rgb => {
                for (x, pixel) in out.iter_mut().enumerate() {
                    *pixel = pack(at(0, x), at(1, x), at(2, x));
                }
            }
            ColorTransform::YCbCr => {
                for (x, pixel) in out.iter_mut().enumerate() {
                    let (r, g, b) = ycc_to_rgb(at(0, x), at(1, x), at(2, x));
                    *pixel = pack(r, g, b);
                }
            }
            ColorTransform::Cmyk => {
                for (x, pixel) in out.iter_mut().enumerate() {
                    let k = at(3, x);
                    *pixel = pack(at(0, x) * k / 255, at(1, x) * k / 255, at(2, x) * k / 255);
                }
            }
            ColorTransform::Ycck => {
                for (x, pixel) in out.iter_mut().enumerate() {
                    let (r, g, b) = ycc_to_rgb(at(0, x), at(1, x), at(2, x));
                    let k = at(3, x);
                    *pixel = pack(
                        (255 - r) * k / 255,
                        (255 - g) * k / 255,
                        (255 - b) * k / 255,
                    );
                }
            }
        }
        if frame.reduce > 1 {
            reduce_row(frame, reduction, output, top + y);
        }
    }
}

/// Adds full-size row `y` (in `reduction.row`) to the box sums, and writes
/// the output row once its last source row is in.
fn reduce_row(frame: &Frame, reduction: &mut Reduction, output: &mut [u32], y: usize) {
    let d = frame.reduce;
    let Reduction { row, sums } = reduction;
    for (x, &pixel) in row.iter().enumerate() {
        let sum = &mut sums[x / d * 3..x / d * 3 + 3];
        sum[0] += pixel >> 16 & 0xff;
        sum[1] += pixel >> 8 & 0xff;
        sum[2] += pixel & 0xff;
    }
    if !(y + 1).is_multiple_of(d) && y + 1 != frame.height {
        return;
    }
    let rows = y % d + 1;
    let out_width = frame.width.div_ceil(d);
    let line = &mut output[y / d * out_width..(y / d + 1) * out_width];
    for (ox, (pixel, sum)) in line.iter_mut().zip(sums.chunks_exact_mut(3)).enumerate() {
        let count = (d.min(frame.width - ox * d) * rows) as u32;
        let half = count / 2;
        *pixel = 0xff00_0000
            | ((sum[0] + half) / count) << 16
            | ((sum[1] + half) / count) << 8
            | ((sum[2] + half) / count);
        sum.fill(0);
    }
}

fn pack(r: i32, g: i32, b: i32) -> u32 {
    let c = |v: i32| v.clamp(0, 255) as u32;
    0xff00_0000 | c(r) << 16 | c(g) << 8 | c(b)
}

/// JFIF YCbCr to RGB in 16.16 fixed point.
fn ycc_to_rgb(y: i32, cb: i32, cr: i32) -> (i32, i32, i32) {
    let (cb, cr) = (cb - 128, cr - 128);
    let y = (y << 16) + (1 << 15);
    (
        (y + 91_881 * cr) >> 16,
        (y - 22_554 * cb - 46_802 * cr) >> 16,
        (y + 116_130 * cb) >> 16,
    )
}

/// Dequantizes `block` (natural order) with `q` and writes its 8×8 inverse
/// DCT to `out` with row `stride`. Separable integer IDCT (the
/// Loeffler–Ligtenberg–Moschytz factorization with 12-bit constants).
fn idct_block(block: &[i16], q: &[u16; 64], out: &mut [u8], stride: usize) {
    // Valid 8-bit data dequantizes to within ±2048; clamping keeps
    // corrupt files from overflowing the fixed-point math.
    let mut input = [0i32; 64];
    for (i, value) in input.iter_mut().enumerate() {
        *value = (i32::from(block[i]) * i32::from(q[i])).clamp(-2048, 2047);
    }
    let mut work = [0i32; 64];
    for column in 0..8 {
        let s: [i32; 8] = std::array::from_fn(|r| input[r * 8 + column]);
        if s[1..].iter().all(|&v| v == 0) {
            let dc = s[0] * 4;
            for r in 0..8 {
                work[r * 8 + column] = dc;
            }
            continue;
        }
        let o = idct_1d(s, 512, 10);
        for r in 0..8 {
            work[r * 8 + column] = o[r];
        }
    }
    for row in 0..8 {
        let s: [i32; 8] = std::array::from_fn(|c| work[row * 8 + c]);
        let o = idct_1d(s, 65_536 + (128 << 17), 17);
        let line = &mut out[row * stride..row * stride + 8];
        for (pixel, value) in line.iter_mut().zip(o) {
            *pixel = value.clamp(0, 255) as u8;
        }
    }
}

const fn fix(x: f64) -> i32 {
    let scaled = x * 4096.0;
    if scaled >= 0.0 {
        (scaled + 0.5) as i32
    } else {
        (scaled - 0.5) as i32
    }
}

fn idct_1d(s: [i32; 8], bias: i32, shift: u32) -> [i32; 8] {
    let p1 = (s[2] + s[6]) * fix(0.541_196_1);
    let t2 = p1 + s[6] * fix(-1.847_759_065);
    let t3 = p1 + s[2] * fix(0.765_366_865);
    let t0 = (s[0] + s[4]) * 4096;
    let t1 = (s[0] - s[4]) * 4096;
    let x0 = t0 + t3 + bias;
    let x3 = t0 - t3 + bias;
    let x1 = t1 + t2 + bias;
    let x2 = t1 - t2 + bias;

    let (mut e0, mut e1, mut e2, mut e3) = (s[7], s[5], s[3], s[1]);
    let p3 = e0 + e2;
    let p4 = e1 + e3;
    let p1 = e0 + e3;
    let p2 = e1 + e2;
    let p5 = (p3 + p4) * fix(1.175_875_602);
    e0 *= fix(0.298_631_336);
    e1 *= fix(2.053_119_869);
    e2 *= fix(3.072_711_026);
    e3 *= fix(1.501_321_110);
    let p1 = p5 + p1 * fix(-0.899_976_223);
    let p2 = p5 + p2 * fix(-2.562_915_447);
    let p3 = p3 * fix(-1.961_570_560);
    let p4 = p4 * fix(-0.390_180_644);
    e3 += p1 + p4;
    e2 += p2 + p3;
    e1 += p2 + p4;
    e0 += p1 + p3;
    [
        (x0 + e3) >> shift,
        (x1 + e2) >> shift,
        (x2 + e1) >> shift,
        (x3 + e0) >> shift,
        (x3 - e0) >> shift,
        (x2 - e1) >> shift,
        (x1 - e2) >> shift,
        (x0 - e3) >> shift,
    ]
}

/// The orientation tag (0x0112) from an EXIF TIFF block.
fn exif_orientation(tiff: &[u8]) -> Option<u8> {
    let little = match tiff.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |offset: usize| -> Option<u16> {
        let bytes: [u8; 2] = tiff.get(offset..offset + 2)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let u32_at = |offset: usize| -> Option<u32> {
        let bytes: [u8; 4] = tiff.get(offset..offset + 4)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    let ifd = u32_at(4)? as usize;
    let entries = usize::from(u16_at(ifd)?);
    for i in 0..entries.min(256) {
        let entry = ifd + 2 + i * 12;
        if u16_at(entry)? == 0x0112 {
            let value = u16_at(entry + 8)?;
            return (1..=8).contains(&value).then_some(value as u8);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idct_of_a_dc_only_block_is_flat() {
        let mut block = [0i16; 64];
        block[0] = 8; // (8 × q 8) / 8 = +8 above mid grey.
        let q = [8u16; 64];
        let mut out = [0u8; 64];
        idct_block(&block, &q, &mut out, 8);
        assert!(out.iter().all(|&v| v == 136), "{out:?}");
    }

    #[test]
    fn huffman_decodes_canonical_codes() {
        // Two 2-bit codes (00 → 5, 01 → 7) and one 3-bit code (100 → 9).
        let mut counts = [0u8; 16];
        counts[1] = 2;
        counts[2] = 1;
        let table = Huffman::new(&counts, &[5, 7, 9]).unwrap();
        // Bits: 01 100 00 + padding.
        let data = [0b0110_0000u8, 0x00];
        let mut bits = Bits::new(&data);
        assert_eq!(bits.decode(&table).unwrap(), 7);
        assert_eq!(bits.decode(&table).unwrap(), 9);
        assert_eq!(bits.decode(&table).unwrap(), 5);
    }

    #[test]
    fn byte_stuffing_and_markers_read_correctly() {
        let data = [0xff, 0x00, 0x80, 0xff, 0xd9];
        let mut bits = Bits::new(&data);
        assert_eq!(bits.bits(8), 0xff);
        assert_eq!(bits.bits(8), 0x80);
        // The EOI marker reads as zeros.
        assert_eq!(bits.bits(16), 0);
    }

    #[test]
    fn reads_exif_orientation_in_both_byte_orders() {
        let mut little = b"II*\0\x08\0\0\0\x01\0".to_vec();
        little.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0]);
        assert_eq!(exif_orientation(&little), Some(6));
        let mut big = b"MM\0*\0\0\0\x08\0\x01".to_vec();
        big.extend_from_slice(&[0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 8, 0, 0]);
        assert_eq!(exif_orientation(&big), Some(8));
    }

    #[test]
    fn reduced_decodes_average_the_full_picture() {
        // A progressive file keeps only the frequencies the output shows,
        // so it is the average of a slightly smoothed picture.
        for (data, tolerance) in [
            (&include_bytes!("../testdata/gradient-baseline.jpg")[..], 1),
            (
                &include_bytes!("../testdata/gradient-progressive.jpg")[..],
                10,
            ),
        ] {
            let (mut total_diff, mut samples) = (0u32, 0u32);
            assert_eq!(jpeg_size(data), Some((37, 21)));
            let full = decode_jpeg(data, 1 << 20).unwrap().image;
            for reduce in [2, 4, 8] {
                let small = decode_jpeg_reduced(data, 1 << 20, reduce).unwrap().image;
                let d = reduce as usize;
                assert_eq!(
                    (small.width, small.height),
                    (37u32.div_ceil(reduce), 21u32.div_ceil(reduce))
                );
                for oy in 0..small.height as usize {
                    for ox in 0..small.width as usize {
                        let mut sum = [0u32; 3];
                        let mut count = 0;
                        for y in oy * d..((oy + 1) * d).min(21) {
                            for x in ox * d..((ox + 1) * d).min(37) {
                                let pixel = full.pixels[y * 37 + x];
                                sum[0] += pixel >> 16 & 0xff;
                                sum[1] += pixel >> 8 & 0xff;
                                sum[2] += pixel & 0xff;
                                count += 1;
                            }
                        }
                        let pixel = small.pixels[oy * small.width as usize + ox];
                        let got = [pixel >> 16 & 0xff, pixel >> 8 & 0xff, pixel & 0xff];
                        for c in 0..3 {
                            let want = (sum[c] + count / 2) / count;
                            let diff = got[c].abs_diff(want);
                            assert!(diff <= tolerance, "{reduce}: {got:?} {want}");
                            total_diff += diff;
                            samples += 1;
                        }
                    }
                }
            }
            assert!(total_diff <= samples, "mean error above 1");
        }
    }

    #[test]
    fn reduced_progressive_files_keep_fewer_coefficients() {
        // 4:2:0 (h_max = v_max = 2): luma spans `reduce` samples per output
        // pixel, chroma half as many.
        assert_eq!(kept_frequencies(2, (2, 2), (2, 2)), 4);
        assert_eq!(kept_frequencies(2, (1, 2), (1, 2)), 8);
        assert_eq!(kept_frequencies(8, (2, 2), (2, 2)), 1);
        assert_eq!(kept_frequencies(8, (1, 2), (1, 2)), 2);
        // 4:2:2 keeps what the less subsampled direction needs.
        assert_eq!(kept_frequencies(4, (1, 2), (1, 1)), 4);

        let data = include_bytes!("../testdata/gradient-progressive.jpg");
        let mut decoder = Decoder::new(data, 1 << 20, 8);
        let mut stored = None;
        // Stop after the first scan and look at what is stored.
        decoder.pos = 2;
        while stored.is_none() {
            let offset = decoder.data[decoder.pos..]
                .iter()
                .position(|&b| b == 0xff)
                .unwrap();
            decoder.pos += offset + 1;
            let marker = decoder.u8().unwrap();
            match marker {
                0xc2 => {
                    let segment = decoder.segment().unwrap();
                    decoder.start_frame(segment, true).unwrap();
                }
                0xc4 => {
                    let segment = decoder.segment().unwrap();
                    decoder.define_huffman(segment).unwrap();
                }
                0xdb => {
                    let segment = decoder.segment().unwrap();
                    decoder.define_quant(segment).unwrap();
                }
                0xda => {
                    let segment = decoder.segment().unwrap();
                    decoder.scan(segment).unwrap();
                    let frame = decoder.frame.as_ref().unwrap();
                    stored = Some(
                        frame
                            .components
                            .iter()
                            .map(|c| (c.keep, c.coefs.len(), c.padded_w * c.padded_h))
                            .collect::<Vec<_>>(),
                    );
                }
                0xd8 | 0x00 => {}
                _ => {
                    decoder.segment().unwrap();
                }
            }
        }
        for (keep, len, blocks) in stored.unwrap() {
            assert!(keep < 8);
            assert_eq!(len, blocks * keep * keep);
        }
    }

    #[test]
    fn refuses_garbage_and_oversized_frames() {
        assert!(decode_jpeg(b"not a jpeg", 1 << 20).is_err());
        // SOI, then SOF0 for a 4096×4096 image against a 1-pixel limit.
        let mut data = vec![0xff, 0xd8, 0xff, 0xc0, 0, 11, 8, 0x10, 0, 0x10, 0, 1];
        data.extend_from_slice(&[1, 0x11, 0]);
        let error = decode_jpeg(&data, 1).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    }
}
