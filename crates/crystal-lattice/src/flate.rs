//! DEFLATE (RFC 1951) and gzip (RFC 1952), streaming, for compressed ZIP
//! entries and `.tar.gz`.
//!
//! The compressor uses LZ77 with hash chains over the 32 KiB window and
//! fixed Huffman codes: within about 10% of zlib's default ratio on text and
//! code, at a fraction of the CPU, which suits a laptop. The decompressor
//! reads stored, fixed, and dynamic blocks. Both keep only the window (and
//! the compressor's hash tables) in memory, whatever the input size.

use std::io::{self, BufRead, Read, Write};

const WINDOW: usize = 32 * 1024;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const HASH_BITS: u32 = 15;
const MAX_CHAIN: usize = 48;
/// Input gathered before each fixed-Huffman block is written.
const BLOCK_INPUT: usize = 64 * 1024;
/// Rebase hash-chain positions before 32-bit positions can wrap (exact multiple of `WINDOW`).
const REBASE_THRESHOLD: usize = 1 << 30;
/// Maximum length of a gzip header `FNAME` or `FCOMMENT` C-string (including NUL).
const MAX_GZIP_HEADER_STRING: usize = 64 * 1024;

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < table.len() {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// A running CRC-32 (ISO-HDLC, as ZIP and gzip use).
#[derive(Clone, Copy)]
pub(crate) struct Crc(u32);

impl Default for Crc {
    fn default() -> Self {
        Self(!0)
    }
}

impl Crc {
    pub(crate) fn update(&mut self, data: &[u8]) {
        for &byte in data {
            self.0 = (self.0 >> 8) ^ CRC_TABLE[((self.0 as u8) ^ byte) as usize];
        }
    }

    pub(crate) fn value(self) -> u32 {
        !self.0
    }
}

fn corrupt() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "The compressed data is damaged")
}

// ---------------------------------------------------------------- inflate

struct BitReader<R> {
    inner: R,
    bits: u64,
    count: u32,
}

impl<R: BufRead> BitReader<R> {
    fn need(&mut self, n: u32) -> io::Result<()> {
        while self.count < n {
            let buf = self.inner.fill_buf()?;
            let Some(&byte) = buf.first() else {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "The compressed data ends early",
                ));
            };
            self.inner.consume(1);
            self.bits |= u64::from(byte) << self.count;
            self.count += 8;
        }
        Ok(())
    }

    fn bits(&mut self, n: u32) -> io::Result<u32> {
        if n == 0 {
            return Ok(0);
        }
        self.need(n)?;
        let value = (self.bits & ((1u64 << n) - 1)) as u32;
        self.bits >>= n;
        self.count -= n;
        Ok(value)
    }

    fn align(&mut self) {
        let drop = self.count % 8;
        self.bits >>= drop;
        self.count -= drop;
    }
}

/// A canonical Huffman decoding table.
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Self {
        let mut counts = [0u16; 16];
        for &len in lengths {
            counts[usize::from(len)] += 1;
        }
        counts[0] = 0;
        let mut offsets = [0u16; 16];
        for len in 1..16 {
            offsets[len] = offsets[len - 1] + counts[len - 1];
        }
        let mut symbols = vec![0u16; lengths.len()];
        for (symbol, &len) in lengths.iter().enumerate() {
            if len != 0 {
                symbols[usize::from(offsets[usize::from(len)])] = symbol as u16;
                offsets[usize::from(len)] += 1;
            }
        }
        Self { counts, symbols }
    }

    fn decode<R: BufRead>(&self, reader: &mut BitReader<R>) -> io::Result<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= reader.bits(1)? as i32;
            let count = i32::from(self.counts[len]);
            if code - count < first {
                return self
                    .symbols
                    .get((index + (code - first)) as usize)
                    .copied()
                    .ok_or_else(corrupt);
            }
            index += count;
            first += count;
            first <<= 1;
            code <<= 1;
        }
        Err(corrupt())
    }
}

fn fixed_tables() -> io::Result<(Huffman, Huffman)> {
    let mut lengths = [0u8; 288];
    lengths[..144].fill(8);
    lengths[144..256].fill(9);
    lengths[256..280].fill(7);
    lengths[280..].fill(8);
    Ok((Huffman::new(&lengths), Huffman::new(&[5; 30])))
}

/// Decompresses one DEFLATE stream from `input` into `output`, returning
/// the decompressed size. `limit` bounds the output (a ZIP bomb stops with
/// an error instead of filling the disk).
pub fn inflate<R: BufRead, W: Write>(input: R, output: &mut W, limit: u64) -> io::Result<u64> {
    let mut reader = BitReader {
        inner: input,
        bits: 0,
        count: 0,
    };
    let mut window = vec![0u8; WINDOW];
    let mut pos = 0usize;
    let mut total = 0u64;
    let mut pending = Vec::with_capacity(16 * 1024);
    let emit = |byte: u8, window: &mut [u8], pos: &mut usize, pending: &mut Vec<u8>| {
        window[*pos % WINDOW] = byte;
        *pos += 1;
        pending.push(byte);
    };
    loop {
        let last = reader.bits(1)? == 1;
        match reader.bits(2)? {
            0 => {
                reader.align();
                let len = reader.bits(16)?;
                let nlen = reader.bits(16)?;
                if len != !nlen & 0xffff {
                    return Err(corrupt());
                }
                for _ in 0..len {
                    let byte = reader.bits(8)? as u8;
                    emit(byte, &mut window, &mut pos, &mut pending);
                }
            }
            kind @ (1 | 2) => {
                let (lit, dist) = if kind == 1 {
                    fixed_tables()?
                } else {
                    let hlit = reader.bits(5)? as usize + 257;
                    let hdist = reader.bits(5)? as usize + 1;
                    let hclen = reader.bits(4)? as usize + 4;
                    let mut code_lengths = [0u8; 19];
                    for &index in &CODE_LENGTH_ORDER[..hclen] {
                        code_lengths[index] = reader.bits(3)? as u8;
                    }
                    let code_table = Huffman::new(&code_lengths);
                    let mut lengths = vec![0u8; hlit + hdist];
                    let mut i = 0;
                    while i < lengths.len() {
                        let symbol = code_table.decode(&mut reader)?;
                        let (value, repeat) = match symbol {
                            0..=15 => (symbol as u8, 1),
                            16 => (
                                *lengths.get(i.wrapping_sub(1)).ok_or_else(corrupt)?,
                                3 + reader.bits(2)? as usize,
                            ),
                            17 => (0, 3 + reader.bits(3)? as usize),
                            18 => (0, 11 + reader.bits(7)? as usize),
                            _ => return Err(corrupt()),
                        };
                        if i + repeat > lengths.len() {
                            return Err(corrupt());
                        }
                        lengths[i..i + repeat].fill(value);
                        i += repeat;
                    }
                    (
                        Huffman::new(&lengths[..hlit]),
                        Huffman::new(&lengths[hlit..]),
                    )
                };
                loop {
                    let symbol = lit.decode(&mut reader)?;
                    match symbol {
                        0..=255 => emit(symbol as u8, &mut window, &mut pos, &mut pending),
                        256 => break,
                        257..=285 => {
                            let index = usize::from(symbol - 257);
                            let length = usize::from(LENGTH_BASE[index])
                                + reader.bits(u32::from(LENGTH_EXTRA[index]))? as usize;
                            let dsym = usize::from(dist.decode(&mut reader)?);
                            if dsym >= 30 {
                                return Err(corrupt());
                            }
                            let distance = usize::from(DIST_BASE[dsym])
                                + reader.bits(u32::from(DIST_EXTRA[dsym]))? as usize;
                            if distance > pos || distance > WINDOW {
                                return Err(corrupt());
                            }
                            for _ in 0..length {
                                let byte = window[(pos - distance) % WINDOW];
                                emit(byte, &mut window, &mut pos, &mut pending);
                            }
                        }
                        _ => return Err(corrupt()),
                    }
                    if pending.len() >= 16 * 1024 {
                        total += pending.len() as u64;
                        if total > limit {
                            return Err(too_big());
                        }
                        output.write_all(&pending)?;
                        pending.clear();
                    }
                }
            }
            _ => return Err(corrupt()),
        }
        total += pending.len() as u64;
        if total > limit {
            return Err(too_big());
        }
        output.write_all(&pending)?;
        pending.clear();
        if last {
            // Give back whole bytes read ahead (none: `need` reads bytewise).
            return Ok(total);
        }
    }
}

fn too_big() -> io::Error {
    io::Error::new(
        io::ErrorKind::OutOfMemory,
        "The archive expands to more than the free disk space",
    )
}

// ---------------------------------------------------------------- deflate

struct BitWriter<W> {
    inner: W,
    bits: u64,
    count: u32,
}

impl<W: Write> BitWriter<W> {
    fn put(&mut self, value: u32, n: u32) -> io::Result<()> {
        self.bits |= u64::from(value) << self.count;
        self.count += n;
        while self.count >= 8 {
            self.inner.write_all(&[self.bits as u8])?;
            self.bits >>= 8;
            self.count -= 8;
        }
        Ok(())
    }

    /// Writes a Huffman code, which is sent most significant bit first.
    fn code(&mut self, code: u32, len: u32) -> io::Result<()> {
        let mut reversed = 0;
        for i in 0..len {
            reversed |= ((code >> i) & 1) << (len - 1 - i);
        }
        self.put(reversed, len)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.count > 0 {
            self.inner.write_all(&[self.bits as u8])?;
            self.bits = 0;
            self.count = 0;
        }
        Ok(())
    }
}

fn fixed_literal(symbol: u16) -> (u32, u32) {
    let symbol = u32::from(symbol);
    match symbol {
        0..=143 => (0x30 + symbol, 8),
        144..=255 => (0x190 + symbol - 144, 9),
        256..=279 => (symbol - 256, 7),
        _ => (0xc0 + symbol - 280, 8),
    }
}

/// A streaming DEFLATE compressor writing to `W`.
pub struct Deflater<W: Write> {
    out: BitWriter<W>,
    /// The last [`WINDOW`] bytes, then the input not yet compressed.
    buffer: Vec<u8>,
    /// Where uncompressed input starts in `buffer`.
    start: usize,
    head: Vec<u32>,
    prev: Vec<u32>,
    /// Absolute position of `buffer[0]`.
    base: usize,
}

impl<W: Write> Deflater<W> {
    pub fn new(output: W) -> Self {
        Self {
            out: BitWriter {
                inner: output,
                bits: 0,
                count: 0,
            },
            buffer: Vec::with_capacity(WINDOW + BLOCK_INPUT + MAX_MATCH),
            start: 0,
            head: vec![u32::MAX; 1 << HASH_BITS],
            prev: vec![u32::MAX; WINDOW],
            base: 0,
        }
    }

    fn hash(bytes: &[u8]) -> usize {
        let value = (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]);
        (value.wrapping_mul(0x9e37_79b1) >> (32 - HASH_BITS)) as usize
    }

    fn insert(&mut self, at: usize) {
        if at + MIN_MATCH > self.buffer.len() {
            return;
        }
        let hash = Self::hash(&self.buffer[at..]);
        let absolute = self.base + at;
        self.prev[absolute % WINDOW] = self.head[hash];
        self.head[hash] = absolute as u32;
    }

    fn longest_match(&self, at: usize) -> (usize, usize) {
        if at + MIN_MATCH > self.buffer.len() {
            return (0, 0);
        }
        let absolute = self.base + at;
        let limit = (self.buffer.len() - at).min(MAX_MATCH);
        let mut candidate = self.head[Self::hash(&self.buffer[at..])];
        let (mut best_len, mut best_dist) = (0, 0);
        for _ in 0..MAX_CHAIN {
            if candidate == u32::MAX {
                break;
            }
            let candidate_abs = candidate as usize;
            if candidate_abs >= absolute
                || absolute - candidate_abs > WINDOW
                || candidate_abs < self.base
            {
                break;
            }
            let from = candidate_abs - self.base;
            let len = self.buffer[from..]
                .iter()
                .zip(&self.buffer[at..at + limit])
                .take_while(|(a, b)| a == b)
                .count();
            if len > best_len {
                best_len = len;
                best_dist = absolute - candidate_abs;
                if len == limit {
                    break;
                }
            }
            candidate = self.prev[candidate_abs % WINDOW];
        }
        if best_len >= MIN_MATCH {
            (best_len, best_dist)
        } else {
            (0, 0)
        }
    }

    /// Compresses the buffered input as one fixed-Huffman block.
    fn block(&mut self, last: bool) -> io::Result<()> {
        self.out.put(u32::from(last), 1)?;
        self.out.put(1, 2)?;
        let end = self.buffer.len();
        let mut at = self.start;
        while at < end {
            let (len, dist) = self.longest_match(at);
            if len >= MIN_MATCH {
                let index = LENGTH_BASE
                    .iter()
                    .rposition(|&b| usize::from(b) <= len)
                    .unwrap_or(0);
                let (code, bits) = fixed_literal(257 + index as u16);
                self.out.code(code, bits)?;
                self.out.put(
                    (len - usize::from(LENGTH_BASE[index])) as u32,
                    u32::from(LENGTH_EXTRA[index]),
                )?;
                let dindex = DIST_BASE
                    .iter()
                    .rposition(|&b| usize::from(b) <= dist)
                    .unwrap_or(0);
                self.out.code(dindex as u32, 5)?;
                self.out.put(
                    (dist - usize::from(DIST_BASE[dindex])) as u32,
                    u32::from(DIST_EXTRA[dindex]),
                )?;
                for i in at..at + len {
                    self.insert(i);
                }
                at += len;
            } else {
                let (code, bits) = fixed_literal(u16::from(self.buffer[at]));
                self.out.code(code, bits)?;
                self.insert(at);
                at += 1;
            }
        }
        let (code, bits) = fixed_literal(256);
        self.out.code(code, bits)?;
        // Keep only the window for the next block.
        if self.buffer.len() > WINDOW {
            let drop = self.buffer.len() - WINDOW;
            self.buffer.drain(..drop);
            self.base += drop;
            if self.base >= REBASE_THRESHOLD {
                // Shift by a multiple of WINDOW so `pos % WINDOW` stays invariant.
                let shift = self.base & !(WINDOW - 1);
                let shift32 = shift as u32;
                self.base -= shift;
                for entry in self.head.iter_mut().chain(self.prev.iter_mut()) {
                    if *entry != u32::MAX {
                        *entry = entry.checked_sub(shift32).unwrap_or(u32::MAX);
                    }
                }
            }
        }
        self.start = self.buffer.len();
        Ok(())
    }

    /// Finishes the stream and returns the writer.
    pub fn finish(mut self) -> io::Result<W> {
        self.block(true)?;
        self.out.flush()?;
        Ok(self.out.inner)
    }
}

impl<W: Write> Write for Deflater<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let room = (self.start + BLOCK_INPUT).saturating_sub(self.buffer.len());
        let take = data.len().min(room.max(1));
        self.buffer.extend_from_slice(&data[..take]);
        if self.buffer.len() >= self.start + BLOCK_INPUT {
            self.block(false)?;
        }
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------- gzip

/// Writes a gzip member around a [`Deflater`].
pub struct GzipWriter<W: Write> {
    deflater: Deflater<W>,
    crc: Crc,
    size: u32,
}

impl<W: Write> GzipWriter<W> {
    pub fn new(mut output: W) -> io::Result<Self> {
        // ID, CM=deflate, no flags, no mtime, XFL=0, OS=unix.
        output.write_all(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3])?;
        Ok(Self {
            deflater: Deflater::new(output),
            crc: Crc::default(),
            size: 0,
        })
    }

    pub fn finish(self) -> io::Result<W> {
        let mut output = self.deflater.finish()?;
        output.write_all(&self.crc.value().to_le_bytes())?;
        output.write_all(&self.size.to_le_bytes())?;
        Ok(output)
    }
}

impl<W: Write> Write for GzipWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let written = self.deflater.write(data)?;
        self.crc.update(&data[..written]);
        self.size = self.size.wrapping_add(written as u32);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Decompresses a gzip file (one or more members) into `output`.
pub fn gunzip<R: BufRead, W: Write>(mut input: R, output: &mut W, limit: u64) -> io::Result<u64> {
    let mut total = 0;
    loop {
        if input.fill_buf()?.is_empty() {
            return Ok(total);
        }
        let mut header = [0u8; 10];
        input.read_exact(&mut header)?;
        if header[..3] != [0x1f, 0x8b, 8] {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Not a gzip file",
            ));
        }
        let flags = header[3];
        if flags & 4 != 0 {
            let mut len = [0u8; 2];
            input.read_exact(&mut len)?;
            io::copy(
                &mut (&mut input).take(u64::from(u16::from_le_bytes(len))),
                &mut io::sink(),
            )?;
        }
        for flag in [8, 16] {
            if flags & flag != 0 {
                skip_cstr(&mut input, MAX_GZIP_HEADER_STRING)?;
            }
        }
        if flags & 2 != 0 {
            input.read_exact(&mut [0u8; 2])?;
        }
        let mut checked = CrcWriter {
            inner: &mut *output,
            crc: Crc::default(),
        };
        let size = inflate(&mut input, &mut checked, limit.saturating_sub(total))?;
        let crc = checked.crc.value();
        let mut trailer = [0u8; 8];
        input.read_exact(&mut trailer)?;
        if u32::from_le_bytes(trailer[..4].try_into().unwrap()) != crc {
            return Err(corrupt());
        }
        total += size;
    }
}

/// Skips a NUL-terminated string in a gzip header without unbounded buffering.
fn skip_cstr<R: BufRead>(input: &mut R, max: usize) -> io::Result<()> {
    let mut seen = 0usize;
    loop {
        let buf = input.fill_buf()?;
        if buf.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "The gzip header ends early",
            ));
        }
        if let Some(pos) = buf.iter().position(|&b| b == 0) {
            if seen.saturating_add(pos + 1) > max {
                return Err(corrupt());
            }
            input.consume(pos + 1);
            return Ok(());
        }
        let len = buf.len();
        seen = seen.saturating_add(len);
        if seen > max {
            return Err(corrupt());
        }
        input.consume(len);
    }
}

/// Passes writes through while computing their CRC-32.
pub struct CrcWriter<W> {
    pub inner: W,
    pub crc: Crc,
}

impl<W: Write> Write for CrcWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(data)?;
        self.crc.update(&data[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut data = Vec::new();
        for i in 0..20_000u32 {
            data.extend_from_slice(
                format!("line {} of the sample text, value {}\n", i, i % 97).as_bytes(),
            );
        }
        // Some incompressible bytes too.
        let mut x = 0x1234_5678u32;
        for _ in 0..70_000 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            data.push(x as u8);
        }
        data
    }

    #[test]
    fn round_trips_through_deflate() {
        for data in [
            Vec::new(),
            b"a".to_vec(),
            b"abcabcabcabcabc".to_vec(),
            sample(),
        ] {
            let mut deflater = Deflater::new(Vec::new());
            deflater.write_all(&data).unwrap();
            let compressed = deflater.finish().unwrap();
            let mut out = Vec::new();
            let size = inflate(&compressed[..], &mut out, u64::MAX).unwrap();
            assert_eq!(size as usize, data.len());
            assert_eq!(out, data);
        }
        let data = sample();
        let mut deflater = Deflater::new(Vec::new());
        deflater.write_all(&data).unwrap();
        let compressed = deflater.finish().unwrap();
        assert!(
            compressed.len() < data.len() * 2 / 3,
            "{}",
            compressed.len()
        );
    }

    #[test]
    fn interoperates_with_the_system_gzip() {
        let data = sample();
        let dir = std::env::temp_dir().join(format!("lattice-flate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Ours → gzip -d.
        let mut writer = GzipWriter::new(Vec::new()).unwrap();
        writer.write_all(&data).unwrap();
        let ours = writer.finish().unwrap();
        let file = dir.join("ours.gz");
        std::fs::write(&file, &ours).unwrap();
        if let Ok(output) = std::process::Command::new("gzip")
            .arg("-dc")
            .arg(&file)
            .output()
        {
            assert!(output.status.success());
            assert_eq!(output.stdout, data);
            // gzip -9 (dynamic Huffman blocks) → ours.
            let plain = dir.join("plain");
            std::fs::write(&plain, &data).unwrap();
            let theirs = std::process::Command::new("gzip")
                .args(["-9c"])
                .arg(&plain)
                .output()
                .unwrap()
                .stdout;
            let mut out = Vec::new();
            gunzip(&theirs[..], &mut out, u64::MAX).unwrap();
            assert_eq!(out, data);
        }
        let mut out = Vec::new();
        gunzip(&ours[..], &mut out, u64::MAX).unwrap();
        assert_eq!(out, data);
        // Limits stop expansion.
        assert!(gunzip(&ours[..], &mut Vec::new(), 1000).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_damaged_streams() {
        assert!(inflate(&[0xff, 0xff, 0xff][..], &mut Vec::new(), u64::MAX).is_err());
        assert!(inflate(&[][..], &mut Vec::new(), u64::MAX).is_err());
        let mut crc = Crc::default();
        crc.update(b"123456789");
        assert_eq!(crc.value(), 0xcbf4_3926);
    }

    #[test]
    fn gunzip_caps_header_strings_and_requires_nul() {
        // Missing NUL (EOF) in FNAME.
        let mut missing_nul = vec![0x1f, 0x8b, 8, 8, 0, 0, 0, 0, 0, 3];
        missing_nul.extend_from_slice(b"no-terminator");
        assert!(gunzip(&missing_nul[..], &mut Vec::new(), u64::MAX).is_err());

        // Oversized FCOMMENT (> 64 KiB) before NUL.
        let mut oversized = vec![0x1f, 0x8b, 8, 16, 0, 0, 0, 0, 0, 3];
        oversized.resize(oversized.len() + MAX_GZIP_HEADER_STRING + 1, b'a');
        oversized.push(0);
        assert!(gunzip(&oversized[..], &mut Vec::new(), u64::MAX).is_err());
    }

    #[test]
    fn deflater_rebases_positions_across_threshold() {
        let mut deflater = Deflater::new(Vec::new());
        // Simulate having already compressed nearly REBASE_THRESHOLD bytes.
        deflater.base = REBASE_THRESHOLD - WINDOW;
        let data = b"Crystal desktop compression test repeated text! ".repeat(3000);
        deflater.write_all(&data).unwrap();
        let compressed = deflater.finish().unwrap();
        assert!(compressed.len() < data.len() / 2);
        let mut out = Vec::new();
        inflate(&compressed[..], &mut out, u64::MAX).unwrap();
        assert_eq!(out, data);
    }
}
