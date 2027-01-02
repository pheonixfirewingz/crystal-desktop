//! DEFLATE (RFC 1951) with its zlib (RFC 1950) and gzip (RFC 1952)
//! wrappers: reading for PNG, TIFF, and SVGZ, writing for PNG.
//!
//! Both directions stream. [`Inflate`] keeps one 32 KiB window and hands
//! out as many bytes as its caller has room for, so a picture never needs a
//! second copy of its unpacked data; [`Deflate`] does the same in reverse.

use std::io;

/// How far back a match may reach.
const WINDOW: usize = 32 * 1024;
const MAX_MATCH: usize = 258;
/// The length of a length or distance code at most.
const MAX_BITS: usize = 15;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn ended() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "compressed data ends early")
}

/// The base value and extra bits of length codes 257–285.
const LENGTHS: [(u16, u8); 29] = [
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 1),
    (13, 1),
    (15, 1),
    (17, 1),
    (19, 2),
    (23, 2),
    (27, 2),
    (31, 2),
    (35, 3),
    (43, 3),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 4),
    (115, 4),
    (131, 5),
    (163, 5),
    (195, 5),
    (227, 5),
    (258, 0),
];

/// The base value and extra bits of distance codes 0–29.
const DISTANCES: [(u16, u8); 30] = [
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 1),
    (7, 1),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 4),
    (49, 4),
    (65, 5),
    (97, 5),
    (129, 6),
    (193, 6),
    (257, 7),
    (385, 7),
    (513, 8),
    (769, 8),
    (1025, 9),
    (1537, 9),
    (2049, 10),
    (3073, 10),
    (4097, 11),
    (6145, 11),
    (8193, 12),
    (12289, 12),
    (16385, 13),
    (24577, 13),
];

/// The order code length code lengths are stored in.
const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

fn fixed_lengths() -> ([u8; 288], [u8; 32]) {
    let mut literals = [8; 288];
    literals[144..256].fill(9);
    literals[256..280].fill(7);
    (literals, [5; 32])
}

/// Bits of a decoding table looked up at once; longer codes are rare.
const TABLE_BITS: usize = 10;

/// A decoded symbol: `value << 16 | extra bits << 8 | kind | code length`.
/// Zero is no code.
type Entry = u32;
const LITERAL: Entry = 0x80;
const END: Entry = 0x40;
/// The code is longer than the table: walk the lengths.
const LONG: Entry = 0x20;

fn literal_entry(symbol: usize) -> Entry {
    match symbol {
        0..=255 => (symbol as u32) << 16 | LITERAL,
        256 => END,
        257..=285 => {
            let (base, extra) = LENGTHS[symbol - 257];
            u32::from(base) << 16 | u32::from(extra) << 8
        }
        _ => 0,
    }
}

fn distance_entry(symbol: usize) -> Entry {
    DISTANCES.get(symbol).map_or(0, |&(base, extra)| {
        u32::from(base) << 16 | u32::from(extra) << 8
    })
}

/// A Huffman decoding table.
struct Codes {
    table: Vec<Entry>,
    /// Entries in code order, for codes past [`TABLE_BITS`].
    sorted: Vec<Entry>,
    counts: [u16; MAX_BITS + 1],
}

impl Codes {
    fn new() -> Self {
        Self {
            table: vec![0; 1 << TABLE_BITS],
            sorted: Vec::new(),
            counts: [0; MAX_BITS + 1],
        }
    }

    /// Rebuilds the table for code `lengths` (0: unused).
    fn build(&mut self, lengths: &[u8], entry: fn(usize) -> Entry) -> io::Result<()> {
        self.counts = [0; MAX_BITS + 1];
        for &length in lengths {
            self.counts[usize::from(length)] += 1;
        }
        let used = lengths.len() - usize::from(self.counts[0]);
        self.counts[0] = 0;
        let mut left = 1i32;
        for &count in &self.counts[1..] {
            left = left * 2 - i32::from(count);
            if left < 0 {
                return Err(invalid("a Huffman code is over-full"));
            }
        }
        // Only a code of no or one symbol may leave patterns unused.
        if left > 0 && used > 1 {
            return Err(invalid("a Huffman code is incomplete"));
        }
        let mut offsets = [0u16; MAX_BITS + 2];
        let mut next = [0u32; MAX_BITS + 2];
        for bits in 1..=MAX_BITS {
            offsets[bits + 1] = offsets[bits] + self.counts[bits];
            next[bits + 1] = (next[bits] + u32::from(self.counts[bits])) << 1;
        }
        self.table.fill(0);
        self.sorted.clear();
        self.sorted.resize(used, 0);
        for (symbol, &length) in lengths.iter().enumerate() {
            if length == 0 {
                continue;
            }
            let bits = usize::from(length);
            let value = entry(symbol);
            let value = if value == 0 {
                0
            } else {
                value | u32::from(length)
            };
            self.sorted[usize::from(offsets[bits])] = value;
            offsets[bits] += 1;
            let code = next[bits];
            next[bits] += 1;
            // Codes are stored from their most significant bit.
            let reversed = (code.reverse_bits() >> (32 - bits)) as usize;
            if bits <= TABLE_BITS {
                for slot in self.table[reversed..].iter_mut().step_by(1 << bits) {
                    *slot = value;
                }
            } else {
                self.table[reversed & ((1 << TABLE_BITS) - 1)] = LONG;
            }
        }
        Ok(())
    }

    /// The symbol the low bits of `bits` start with.
    #[inline]
    fn lookup(&self, bits: u64) -> io::Result<Entry> {
        let entry = self.table[bits as usize & ((1 << TABLE_BITS) - 1)];
        if entry & 0x1f != 0 {
            return Ok(entry);
        }
        self.lookup_long(bits)
    }

    #[cold]
    fn lookup_long(&self, mut bits: u64) -> io::Result<Entry> {
        let (mut code, mut first, mut index) = (0u32, 0u32, 0u32);
        for &count in &self.counts[1..] {
            code |= (bits & 1) as u32;
            bits >>= 1;
            let count = u32::from(count);
            if code < first + count {
                return match self.sorted[(index + code - first) as usize] {
                    0 => Err(invalid("compressed data uses a reserved code")),
                    entry => Ok(entry),
                };
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(invalid("compressed data uses a missing code"))
    }
}

/// Compressed input in pieces (a PNG's `IDAT` chunks), read as bits from
/// the least significant.
struct Bits<'a> {
    current: &'a [u8],
    rest: std::vec::IntoIter<&'a [u8]>,
    buffer: u64,
    count: u32,
}

impl Bits<'_> {
    /// Tops the buffer up to at least 56 bits, or to all that is left.
    #[inline]
    fn refill(&mut self) {
        if let Some(word) = self.current.first_chunk::<8>() {
            self.buffer |= u64::from_le_bytes(*word) << self.count;
            let taken = (63 - self.count) / 8;
            self.current = &self.current[taken as usize..];
            self.count += taken * 8;
            // Bits past `count` come round again with the next refill.
            self.buffer &= u64::MAX >> (64 - self.count);
        } else {
            self.refill_slowly();
        }
    }

    #[cold]
    fn refill_slowly(&mut self) {
        while self.count <= 56 {
            let Some((&byte, rest)) = self.current.split_first() else {
                match self.rest.next() {
                    Some(piece) => self.current = piece,
                    None => return,
                }
                continue;
            };
            self.buffer |= u64::from(byte) << self.count;
            self.count += 8;
            self.current = rest;
        }
    }

    #[inline]
    fn consume(&mut self, bits: u32) -> io::Result<()> {
        if bits > self.count {
            return Err(ended());
        }
        self.buffer >>= bits;
        self.count -= bits;
        Ok(())
    }

    /// The next `bits` (at most 32).
    #[inline]
    fn take(&mut self, bits: u32) -> io::Result<u32> {
        if self.count < bits {
            self.refill();
        }
        let value = (self.buffer & ((1u64 << bits) - 1)) as u32;
        self.consume(bits)?;
        Ok(value)
    }

    fn align(&mut self) {
        let odd = self.count % 8;
        self.buffer >>= odd;
        self.count -= odd;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Block {
    /// A block header comes next.
    Header,
    Stored(usize),
    Coded,
    /// The last block has ended.
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Wrapper {
    Zlib,
    Gzip,
}

/// How much [`Inflate`] unpacks at a time, beyond its window.
const STEP: usize = 32 * 1024;

/// Unpacks a zlib or gzip stream.
pub(crate) struct Inflate<'a> {
    bits: Bits<'a>,
    wrapper: Wrapper,
    block: Block,
    last: bool,
    literals: Codes,
    distances: Codes,
    /// The window and what has been unpacked but not yet read, which is
    /// `output[start..end]`.
    output: Vec<u8>,
    start: usize,
    end: usize,
    sum: u32,
    total: u32,
    checked: bool,
}

impl<'a> Inflate<'a> {
    /// Unpacks the zlib stream in `pieces`, joined.
    pub(crate) fn zlib(pieces: Vec<&'a [u8]>) -> io::Result<Self> {
        let mut inflate = Self::new(pieces, Wrapper::Zlib);
        let method = inflate.bits.take(8)?;
        let flags = inflate.bits.take(8)?;
        if method & 15 != 8 || method >> 4 > 7 || (method << 8 | flags) % 31 != 0 {
            return Err(invalid("not a zlib stream"));
        }
        if flags & 0x20 != 0 {
            return Err(invalid("the zlib stream needs a preset dictionary"));
        }
        inflate.sum = 1;
        Ok(inflate)
    }

    /// Unpacks the gzip file in `data` (one or more concatenated members).
    pub(crate) fn gzip(data: &'a [u8]) -> io::Result<Self> {
        let mut inflate = Self::new(vec![data], Wrapper::Gzip);
        if !inflate.gzip_header()? {
            return Err(invalid("not a gzip file"));
        }
        Ok(inflate)
    }

    /// Reads the next gzip member header from `self.bits`. Returns `Ok(false)`
    /// at a clean end of input between members.
    fn gzip_header(&mut self) -> io::Result<bool> {
        self.bits.refill();
        if self.bits.count == 0 {
            return Ok(false);
        }
        let id1 = self.bits.take(8)?;
        let id2 = self.bits.take(8)?;
        let method = self.bits.take(8)?;
        let flags = self.bits.take(8)?;
        if id1 != 0x1f || id2 != 0x8b || method != 8 || flags & 0xe0 != 0 {
            return Err(invalid("not a gzip file"));
        }
        for _ in 0..6 {
            self.bits.take(8)?;
        }
        if flags & 4 != 0 {
            let length = self.bits.take(16)?;
            for _ in 0..length {
                self.bits.take(8)?;
            }
        }
        // The file name and the comment, each ending in a zero byte.
        for flag in [8, 16] {
            if flags & flag != 0 {
                while self.bits.take(8)? != 0 {}
            }
        }
        if flags & 2 != 0 {
            self.bits.take(16)?;
        }
        Ok(true)
    }

    fn new(pieces: Vec<&'a [u8]>, wrapper: Wrapper) -> Self {
        Self {
            bits: Bits {
                current: &[],
                rest: pieces.into_iter(),
                buffer: 0,
                count: 0,
            },
            wrapper,
            block: Block::Header,
            last: false,
            literals: Codes::new(),
            distances: Codes::new(),
            output: vec![0; WINDOW + STEP + MAX_MATCH],
            start: 0,
            end: 0,
            sum: 0,
            total: 0,
            checked: false,
        }
    }

    /// Fills `out`, which must not pass the end of the data.
    pub(crate) fn read_exact(&mut self, mut out: &mut [u8]) -> io::Result<()> {
        while !out.is_empty() {
            let count = self.read(out)?;
            if count == 0 {
                return Err(ended());
            }
            out = &mut out[count..];
        }
        Ok(())
    }

    /// Reads up to `out.len()` bytes; 0 at the end of the data, whose
    /// checksum has then been compared.
    pub(crate) fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.start == self.end && !out.is_empty() {
            self.fill()?;
        }
        let count = out.len().min(self.end - self.start);
        out[..count].copy_from_slice(&self.output[self.start..self.start + count]);
        self.start += count;
        Ok(count)
    }

    /// Everything that is left, if it is at most `limit` bytes.
    pub(crate) fn read_all(&mut self, limit: usize) -> io::Result<Vec<u8>> {
        let mut all = Vec::new();
        loop {
            if self.start == self.end {
                self.fill()?;
                if self.start == self.end {
                    return Ok(all);
                }
            }
            if self.end - self.start > limit - all.len() {
                return Err(invalid("compressed data unpacks to too much"));
            }
            all.extend_from_slice(&self.output[self.start..self.end]);
            self.start = self.end;
        }
    }

    /// Checks the end of the stream once its reader has all it wants:
    /// data past that is ignored.
    pub(crate) fn finish(&mut self) -> io::Result<()> {
        if self.start == self.end {
            self.fill()?;
        }
        Ok(())
    }

    /// Unpacks more, everything before having been read.
    fn fill(&mut self) -> io::Result<()> {
        if self.end > WINDOW {
            self.output.copy_within(self.end - WINDOW..self.end, 0);
            self.end = WINDOW;
        }
        self.start = self.end;
        while self.end < WINDOW + STEP && self.block != Block::Done {
            match self.block {
                Block::Header => self.block_header()?,
                Block::Stored(left) => self.stored(left)?,
                Block::Coded => self.coded()?,
                Block::Done => {}
            }
            if self.block == Block::Header && self.last {
                self.block = Block::Done;
            }
        }
        let new = &self.output[self.start..self.end];
        self.total = self.total.wrapping_add(new.len() as u32);
        self.sum = match self.wrapper {
            Wrapper::Zlib => adler32(self.sum, new),
            Wrapper::Gzip => crc32(self.sum, new),
        };
        if self.block == Block::Done && !self.checked {
            self.checked = true;
            self.bits.align();
            let stored = self.bits.take(32)?;
            let matches = match self.wrapper {
                Wrapper::Zlib => stored.swap_bytes() == self.sum,
                Wrapper::Gzip => stored == self.sum && self.bits.take(32)? == self.total,
            };
            if !matches {
                return Err(invalid("compressed data fails its checksum"));
            }
            if self.wrapper == Wrapper::Gzip && self.gzip_header()? {
                self.block = Block::Header;
                self.last = false;
                self.sum = 0;
                self.total = 0;
                self.checked = false;
            }
        }
        Ok(())
    }

    fn block_header(&mut self) -> io::Result<()> {
        self.last = self.bits.take(1)? == 1;
        self.block = match self.bits.take(2)? {
            0 => {
                self.bits.align();
                let length = self.bits.take(16)?;
                if self.bits.take(16)? != length ^ 0xffff {
                    return Err(invalid("a stored block's length is damaged"));
                }
                if length == 0 {
                    Block::Header
                } else {
                    Block::Stored(length as usize)
                }
            }
            1 => {
                let (literals, distances) = fixed_lengths();
                self.literals.build(&literals, literal_entry)?;
                self.distances.build(&distances, distance_entry)?;
                Block::Coded
            }
            2 => {
                self.dynamic_codes()?;
                Block::Coded
            }
            _ => return Err(invalid("compressed data has an unknown block type")),
        };
        Ok(())
    }

    fn dynamic_codes(&mut self) -> io::Result<()> {
        let literals = self.bits.take(5)? as usize + 257;
        let distances = self.bits.take(5)? as usize + 1;
        let stored = self.bits.take(4)? as usize + 4;
        if literals > 286 || distances > 30 {
            return Err(invalid("a block declares too many codes"));
        }
        let mut code_lengths = [0u8; 19];
        for &symbol in &CODE_LENGTH_ORDER[..stored] {
            code_lengths[symbol] = self.bits.take(3)? as u8;
        }
        // The symbol itself, marked so that 0 is not "no code".
        self.distances
            .build(&code_lengths, |symbol| (symbol as u32) << 16 | LITERAL)?;
        let mut lengths = [0u8; 286 + 30];
        let mut at = 0;
        while at < literals + distances {
            self.bits.refill();
            let entry = self.distances.lookup(self.bits.buffer)?;
            self.bits.consume(entry & 15)?;
            let (value, repeat) = match entry >> 16 {
                16 => {
                    let previous = at.checked_sub(1).map(|at| lengths[at]);
                    let previous =
                        previous.ok_or_else(|| invalid("a block repeats no code length"))?;
                    (previous, 3 + self.bits.take(2)?)
                }
                17 => (0, 3 + self.bits.take(3)?),
                18 => (0, 11 + self.bits.take(7)?),
                length => (length as u8, 1),
            };
            let end = at + repeat as usize;
            if end > literals + distances {
                return Err(invalid("a block has too many code lengths"));
            }
            lengths[at..end].fill(value);
            at = end;
        }
        if lengths[256] == 0 {
            return Err(invalid("a block has no end code"));
        }
        self.literals.build(&lengths[..literals], literal_entry)?;
        self.distances
            .build(&lengths[literals..literals + distances], distance_entry)
    }

    fn stored(&mut self, left: usize) -> io::Result<()> {
        let mut count = left.min(self.output.len() - self.end);
        let more = left - count;
        while count > 0 && self.bits.count > 0 {
            self.output[self.end] = self.bits.take(8)? as u8;
            self.end += 1;
            count -= 1;
        }
        while count > 0 {
            if self.bits.current.is_empty() {
                self.bits.current = self.bits.rest.next().ok_or_else(ended)?;
                continue;
            }
            let (piece, rest) = self
                .bits
                .current
                .split_at(count.min(self.bits.current.len()));
            self.output[self.end..self.end + piece.len()].copy_from_slice(piece);
            self.end += piece.len();
            count -= piece.len();
            self.bits.current = rest;
        }
        self.block = if more == 0 {
            Block::Header
        } else {
            Block::Stored(more)
        };
        Ok(())
    }

    /// Unpacks codes to the end of the block or of the output buffer.
    fn coded(&mut self) -> io::Result<()> {
        let output = self.output.as_mut_slice();
        let mut end = self.end;
        while end < WINDOW + STEP {
            // 56 bits hold the longest length and distance with their extra
            // bits (48).
            self.bits.refill();
            let mut entry = self.literals.lookup(self.bits.buffer)?;
            self.bits.consume(entry & 15)?;
            if entry & LITERAL != 0 {
                output[end] = (entry >> 16) as u8;
                end += 1;
                // Often followed by another; still enough bits for it.
                entry = self.literals.lookup(self.bits.buffer)?;
                if entry & LITERAL == 0 {
                    continue;
                }
                self.bits.consume(entry & 15)?;
                output[end] = (entry >> 16) as u8;
                end += 1;
                continue;
            }
            if entry & END != 0 {
                self.end = end;
                self.block = Block::Header;
                return Ok(());
            }
            let length = (entry >> 16) as usize + self.bits.take(entry >> 8 & 0xff)? as usize;
            let entry = self.distances.lookup(self.bits.buffer)?;
            self.bits.consume(entry & 15)?;
            let distance = (entry >> 16) as usize + self.bits.take(entry >> 8 & 0xff)? as usize;
            if distance > end {
                return Err(invalid("compressed data reaches before its start"));
            }
            copy_match(output, end, distance, length);
            end += length;
        }
        self.end = end;
        Ok(())
    }
}

/// Repeats the `length` bytes starting `distance` before `end`, which may
/// run into themselves.
#[inline]
fn copy_match(output: &mut [u8], end: usize, distance: usize, length: usize) {
    let from = end - distance;
    if distance >= length {
        output.copy_within(from..from + length, end);
    } else if distance == 1 {
        let byte = output[from];
        output[end..end + length].fill(byte);
    } else {
        // Each copy doubles the run there is to copy from.
        let mut done = 0;
        while done < length {
            let count = (distance + done).min(length - done);
            output.copy_within(from..from + count, end + done);
            done += count;
        }
    }
}

/// Continues an Adler-32 checksum (which starts at 1) over `data`.
pub(crate) fn adler32(sum: u32, data: &[u8]) -> u32 {
    let (mut a, mut b) = (sum & 0xffff, sum >> 16);
    // The most bytes whose sums cannot overflow, in whole groups of 16.
    for chunk in data.chunks(5552) {
        let groups = chunk.chunks_exact(16);
        let rest = groups.remainder();
        for group in groups {
            let (mut plain, mut weighted) = (0, 0);
            for (at, &byte) in group.iter().enumerate() {
                plain += u32::from(byte);
                weighted += (16 - at as u32) * u32::from(byte);
            }
            b += a * 16 + weighted;
            a += plain;
        }
        for &byte in rest {
            a += u32::from(byte);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    b << 16 | a
}

static CRC_TABLES: [[u32; 256]; 8] = crc_tables();

const fn crc_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0; 256]; 8];
    let mut byte = 0;
    while byte < 256 {
        let mut value = byte as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 == 1 {
                value >> 1 ^ 0xedb8_8320
            } else {
                value >> 1
            };
            bit += 1;
        }
        tables[0][byte] = value;
        byte += 1;
    }
    let mut table = 1;
    while table < 8 {
        let mut byte = 0;
        while byte < 256 {
            let previous = tables[table - 1][byte];
            tables[table][byte] = previous >> 8 ^ tables[0][(previous & 0xff) as usize];
            byte += 1;
        }
        table += 1;
    }
    tables
}

/// Continues a CRC-32 checksum (which starts at 0) over `data`.
pub(crate) fn crc32(sum: u32, data: &[u8]) -> u32 {
    let mut crc = !sum;
    let (words, rest) = data.as_chunks::<8>();
    for word in words {
        let low = crc ^ u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        let [a, b, c, d] = low.to_le_bytes();
        crc = CRC_TABLES[7][usize::from(a)]
            ^ CRC_TABLES[6][usize::from(b)]
            ^ CRC_TABLES[5][usize::from(c)]
            ^ CRC_TABLES[4][usize::from(d)]
            ^ CRC_TABLES[3][usize::from(word[4])]
            ^ CRC_TABLES[2][usize::from(word[5])]
            ^ CRC_TABLES[1][usize::from(word[6])]
            ^ CRC_TABLES[0][usize::from(word[7])];
    }
    for &byte in rest {
        crc = crc >> 8 ^ CRC_TABLES[0][usize::from(crc as u8 ^ byte)];
    }
    !crc
}

/// Symbols gathered before a block is written.
const BLOCK_TOKENS: usize = 32 * 1024;
const HASH_BITS: u32 = 15;
/// How many earlier places are tried for a match.
const CHAIN: usize = 24;
/// A match this long is taken without looking for a better one.
const GOOD_MATCH: usize = 32;
/// Input held before it is packed: the window, and enough beyond it that
/// it seldom has to move.
const HELD: usize = 4 * WINDOW;

/// Packs data into a zlib stream: hash chains, lazy matching, and a
/// Huffman code for each block.
pub(crate) struct Deflate {
    /// Bytes not yet packed, after at most a window of those that are.
    held: Vec<u8>,
    at: usize,
    /// The stream position of `held[0]`. It may wrap: matches are always
    /// compared byte for byte.
    base: u32,
    heads: Vec<u32>,
    previous: Vec<u32>,
    /// A literal, or `length << 16 | distance`.
    tokens: Vec<u32>,
    out: Vec<u8>,
    bits: u64,
    count: u32,
    sum: u32,
}

impl Deflate {
    pub(crate) fn zlib() -> Self {
        Self {
            held: Vec::with_capacity(HELD),
            at: 0,
            base: 0,
            heads: vec![0; 1 << HASH_BITS],
            previous: vec![0; WINDOW],
            tokens: Vec::with_capacity(BLOCK_TOKENS),
            // 32 KiB window, "default" compression.
            out: vec![0x78, 0x9c],
            bits: 0,
            count: 0,
            sum: 1,
        }
    }

    pub(crate) fn write(&mut self, mut data: &[u8]) {
        self.sum = adler32(self.sum, data);
        while !data.is_empty() {
            let (now, later) = data.split_at(data.len().min(HELD - self.held.len()));
            self.held.extend_from_slice(now);
            data = later;
            if self.held.len() == HELD {
                self.pack(HELD - MAX_MATCH - 1);
                let gone = self.at.saturating_sub(WINDOW);
                self.held.drain(..gone);
                self.at -= gone;
                self.base = self.base.wrapping_add(gone as u32);
            }
        }
    }

    /// What has been packed so far, taken out.
    pub(crate) fn take(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    pub(crate) fn len(&self) -> usize {
        self.out.len()
    }

    /// Ends the stream and returns what [`Self::take`] has not.
    pub(crate) fn finish(mut self) -> Vec<u8> {
        self.pack(self.held.len());
        self.block(true);
        if !self.count.is_multiple_of(8) {
            self.put(0, 8 - self.count % 8);
        }
        while self.count > 0 {
            self.out.push(self.bits as u8);
            self.bits >>= 8;
            self.count -= 8;
        }
        self.out.extend_from_slice(&self.sum.to_be_bytes());
        self.out
    }

    /// Remembers the place `at` and returns the last one that may match.
    #[inline]
    fn insert(&mut self, at: usize) -> u32 {
        let Some(word) = self.held[at..].first_chunk::<4>() else {
            return self.base.wrapping_add(at as u32);
        };
        let hash = u32::from_le_bytes(*word).wrapping_mul(0x9e37_79b1) >> (32 - HASH_BITS);
        let position = self.base.wrapping_add(at as u32);
        let head = std::mem::replace(&mut self.heads[hash as usize], position);
        self.previous[position as usize % WINDOW] = head;
        head
    }

    /// The longest match for the bytes at `at` longer than `least`, among
    /// the places chained from `candidate`.
    fn longest(&self, at: usize, mut candidate: u32, least: usize) -> (usize, usize) {
        let position = self.base.wrapping_add(at as u32);
        let limit = MAX_MATCH.min(self.held.len() - at);
        let target = &self.held[at..at + limit];
        let mut best = (least, 0);
        let mut nearest = 0;
        if limit <= least {
            return best;
        }
        for _ in 0..CHAIN {
            let distance = position.wrapping_sub(candidate) as usize;
            // Chains run ever further back; anything else is a stale link.
            if distance <= nearest || distance > WINDOW || distance > at {
                break;
            }
            nearest = distance;
            let source = &self.held[at - distance..at - distance + limit];
            if source[best.0] == target[best.0] {
                let length = common_prefix(source, target);
                if length > best.0 {
                    best = (length, distance);
                    if length >= limit || length >= 128 {
                        break;
                    }
                }
            }
            candidate = self.previous[candidate as usize % WINDOW];
        }
        best
    }

    /// Packs the bytes before `end`.
    fn pack(&mut self, end: usize) {
        while self.at < end {
            let at = self.at;
            let candidate = self.insert(at);
            let (mut length, mut distance) = self.longest(at, candidate, 3);
            if distance == 0 {
                self.token(u32::from(self.held[at]));
                self.at += 1;
                continue;
            }
            let mut start = at;
            // A longer match one byte on is worth a literal.
            while length < GOOD_MATCH && start + 1 < end {
                let candidate = self.insert(start + 1);
                let (next, further) = self.longest(start + 1, candidate, length);
                if further == 0 {
                    break;
                }
                self.token(u32::from(self.held[start]));
                start += 1;
                (length, distance) = (next, further);
            }
            self.token((length as u32) << 16 | distance as u32);
            // Inside a long run, one place in a few finds it again.
            let step = if length > 64 { 7 } else { 1 };
            for inside in (start + 1..start + length).step_by(step) {
                if inside + 4 <= self.held.len() && self.is_new(inside) {
                    self.insert(inside);
                }
            }
            self.at = start + length;
        }
    }

    /// Whether `at` has not been inserted (the lazy search may have).
    #[inline]
    fn is_new(&self, at: usize) -> bool {
        let word = self.held[at..]
            .first_chunk::<4>()
            .map_or(0, |word| u32::from_le_bytes(*word));
        let hash = word.wrapping_mul(0x9e37_79b1) >> (32 - HASH_BITS);
        self.heads[hash as usize] != self.base.wrapping_add(at as u32)
    }

    #[inline]
    fn token(&mut self, token: u32) {
        self.tokens.push(token);
        if self.tokens.len() == BLOCK_TOKENS {
            self.block(false);
        }
    }

    #[inline]
    fn put(&mut self, value: u32, bits: u32) {
        self.bits |= u64::from(value) << self.count;
        self.count += bits;
        if self.count >= 32 {
            self.out
                .extend_from_slice(&(self.bits as u32).to_le_bytes());
            self.bits >>= 32;
            self.count -= 32;
        }
    }

    /// Writes the gathered symbols as one block.
    fn block(&mut self, last: bool) {
        let mut literals = [0u32; 286];
        let mut distances = [0u32; 30];
        literals[256] = 1;
        for &token in &self.tokens {
            if token >> 16 == 0 {
                literals[token as usize] += 1;
            } else {
                literals[length_code(token >> 16)] += 1;
                distances[distance_code(token & 0xffff)] += 1;
            }
        }
        let literal_lengths = code_lengths(&literals, MAX_BITS);
        let distance_lengths = code_lengths(&distances, MAX_BITS);
        let used = |lengths: &[u8], least: usize| {
            let last = lengths.iter().rposition(|&length| length != 0);
            last.map_or(least, |at| (at + 1).max(least))
        };
        let (literal_count, distance_count) =
            (used(&literal_lengths, 257), used(&distance_lengths, 1));
        let mut lengths = literal_lengths[..literal_count].to_vec();
        lengths.extend_from_slice(&distance_lengths[..distance_count]);
        let runs = length_runs(&lengths);
        let mut frequencies = [0u32; 19];
        for &(symbol, _, _) in &runs {
            frequencies[usize::from(symbol)] += 1;
        }
        let run_lengths = code_lengths(&frequencies, 7);
        let stored = CODE_LENGTH_ORDER
            .iter()
            .rposition(|&symbol| run_lengths[symbol] != 0)
            .map_or(4, |at| (at + 1).max(4));

        let (fixed_literals, fixed_distances) = fixed_lengths();
        let cost = |literal_code: &[u8], distance_code: &[u8]| -> u64 {
            let sum = |counts: &[u32], code: &[u8]| -> u64 {
                let pairs = counts.iter().zip(code);
                pairs.map(|(&n, &l)| u64::from(n) * u64::from(l)).sum()
            };
            sum(&literals, literal_code) + sum(&distances, distance_code)
        };
        let header: u64 = 14
            + 3 * stored as u64
            + runs
                .iter()
                .map(|&(symbol, _, bits)| u64::from(run_lengths[usize::from(symbol)] + bits))
                .sum::<u64>();
        self.put(u32::from(last), 1);
        let (literal_lengths, distance_lengths) = if cost(&fixed_literals, &fixed_distances)
            <= header + cost(&literal_lengths, &distance_lengths)
        {
            self.put(1, 2);
            (&fixed_literals[..], &fixed_distances[..])
        } else {
            self.put(2, 2);
            self.put(literal_count as u32 - 257, 5);
            self.put(distance_count as u32 - 1, 5);
            self.put(stored as u32 - 4, 4);
            for &symbol in &CODE_LENGTH_ORDER[..stored] {
                self.put(u32::from(run_lengths[symbol]), 3);
            }
            let codes = canonical(&run_lengths);
            for &(symbol, extra, bits) in &runs {
                let symbol = usize::from(symbol);
                self.put(u32::from(codes[symbol]), u32::from(run_lengths[symbol]));
                self.put(u32::from(extra), u32::from(bits));
            }
            (&literal_lengths[..], &distance_lengths[..])
        };
        let (literal_codes, distance_codes) =
            (canonical(literal_lengths), canonical(distance_lengths));
        let tokens = std::mem::take(&mut self.tokens);
        for &token in &tokens {
            let length = token >> 16;
            if length == 0 {
                let symbol = token as usize;
                self.put(
                    u32::from(literal_codes[symbol]),
                    u32::from(literal_lengths[symbol]),
                );
                continue;
            }
            let symbol = length_code(length);
            let (base, extra) = LENGTHS[symbol - 257];
            let bits = u32::from(literal_lengths[symbol]);
            self.put(
                u32::from(literal_codes[symbol]) | (length - u32::from(base)) << bits,
                bits + u32::from(extra),
            );
            let distance = token & 0xffff;
            let symbol = distance_code(distance);
            let (base, extra) = DISTANCES[symbol];
            let bits = u32::from(distance_lengths[symbol]);
            self.put(
                u32::from(distance_codes[symbol]) | (distance - u32::from(base)) << bits,
                bits + u32::from(extra),
            );
        }
        self.put(
            u32::from(literal_codes[256]),
            u32::from(literal_lengths[256]),
        );
        self.tokens = tokens;
        self.tokens.clear();
    }
}

/// How many leading bytes `a` and `b`, of one length, share.
#[inline]
fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let ((words_a, rest_a), (words_b, rest_b)) = (a.as_chunks::<8>(), b.as_chunks::<8>());
    for (at, (x, y)) in words_a.iter().zip(words_b).enumerate() {
        let different = u64::from_le_bytes(*x) ^ u64::from_le_bytes(*y);
        if different != 0 {
            return at * 8 + different.trailing_zeros() as usize / 8;
        }
    }
    let same = rest_a.iter().zip(rest_b).take_while(|(x, y)| x == y);
    words_a.len() * 8 + same.count()
}

fn length_code(length: u32) -> usize {
    if length == 258 {
        return 285;
    }
    let value = length - 3;
    if value < 8 {
        return 257 + value as usize;
    }
    // Four codes for each power of two.
    let extra = value.ilog2() - 2;
    (257 + 4 * extra + (value >> extra)) as usize
}

fn distance_code(distance: u32) -> usize {
    let value = distance - 1;
    if value < 4 {
        return value as usize;
    }
    let extra = value.ilog2() - 1;
    (2 * extra + (value >> extra)) as usize
}

/// Code lengths, none over `limit`, for symbols of these frequencies. At
/// least two symbols get a code, which every decoder accepts.
fn code_lengths(frequencies: &[u32], limit: usize) -> Vec<u8> {
    let mut symbols: Vec<(u32, usize)> = frequencies
        .iter()
        .enumerate()
        .filter(|&(_, &frequency)| frequency > 0)
        .map(|(symbol, &frequency)| (frequency, symbol))
        .collect();
    for symbol in 0..2 {
        if symbols.len() < 2 && symbols.iter().all(|&(_, used)| used != symbol) {
            symbols.push((1, symbol));
        }
    }
    symbols.sort_unstable();
    // Huffman's algorithm with two queues: leaves, and joined nodes, which
    // come out in order.
    let count = symbols.len();
    let mut weights: Vec<u32> = symbols.iter().map(|&(frequency, _)| frequency).collect();
    let mut parents = vec![0; 2 * count - 1];
    let (mut leaf, mut node) = (0, count);
    for joined in count..2 * count - 1 {
        let mut weight = 0;
        for _ in 0..2 {
            let next = if leaf < count && (node >= joined || weights[leaf] <= weights[node]) {
                leaf += 1;
                leaf - 1
            } else {
                node += 1;
                node - 1
            };
            weight += weights[next];
            parents[next] = joined;
        }
        weights.push(weight);
    }
    let mut depths = vec![0usize; 2 * count - 1];
    let mut counts = vec![0u32; limit + 1];
    for at in (0..2 * count - 2).rev() {
        depths[at] = depths[parents[at]] + 1;
        if at < count {
            counts[depths[at].min(limit)] += 1;
        }
    }
    // Cutting long codes short over-fills the code: lengthen others.
    let mut total: u32 = (1..=limit).map(|bits| counts[bits] << (limit - bits)).sum();
    while total > 1 << limit {
        counts[limit] -= 1;
        for bits in (1..limit).rev() {
            if counts[bits] > 0 {
                counts[bits] -= 1;
                counts[bits + 1] += 2;
                break;
            }
        }
        total -= 1;
    }
    let mut lengths = vec![0; frequencies.len()];
    let mut rarest = symbols.iter();
    for bits in (1..=limit).rev() {
        for &(_, symbol) in rarest.by_ref().take(counts[bits] as usize) {
            lengths[symbol] = bits as u8;
        }
    }
    lengths
}

/// The canonical codes for `lengths`, bit-reversed for writing.
fn canonical(lengths: &[u8]) -> Vec<u16> {
    let mut next = [0u16; MAX_BITS + 2];
    for bits in 1..=MAX_BITS {
        let count = lengths.iter().filter(|&&l| usize::from(l) == bits).count();
        next[bits + 1] = (next[bits] + count as u16) << 1;
    }
    lengths
        .iter()
        .map(|&length| {
            if length == 0 {
                return 0;
            }
            let code = next[usize::from(length)];
            next[usize::from(length)] += 1;
            code.reverse_bits() >> (16 - length)
        })
        .collect()
}

/// Code lengths as code length symbols with their extra bits: `(symbol,
/// extra, number of extra bits)`.
fn length_runs(lengths: &[u8]) -> Vec<(u8, u8, u8)> {
    let mut runs = Vec::new();
    for run in lengths.chunk_by(|a, b| a == b) {
        let (value, mut left) = (run[0], run.len());
        if value == 0 {
            while left >= 11 {
                let count = left.min(138);
                runs.push((18, (count - 11) as u8, 7));
                left -= count;
            }
            if left >= 3 {
                runs.push((17, (left - 3) as u8, 3));
                left = 0;
            }
        } else {
            runs.push((value, 0, 0));
            left -= 1;
            while left >= 3 {
                let count = left.min(6);
                runs.push((16, (count - 3) as u8, 2));
                left -= count;
            }
        }
        runs.extend(std::iter::repeat_n((value, 0, 0), left));
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pack(data: &[u8]) -> Vec<u8> {
        let mut deflate = Deflate::zlib();
        for piece in data.chunks(10_007) {
            deflate.write(piece);
        }
        deflate.finish()
    }

    #[test]
    fn packed_data_unpacks_to_itself() {
        let mut state = 1u32;
        let mut random = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            state >> 24
        };
        let noise: Vec<u8> = (0..300_000).map(|_| random() as u8).collect();
        let few: Vec<u8> = noise.iter().map(|byte| byte % 3).collect();
        // Frequencies far enough apart to need the length limit.
        let skewed: Vec<u8> = (0..24u8)
            .flat_map(|at| std::iter::repeat_n(at.wrapping_mul(37), 1 << at.min(17)))
            .collect();
        let period: Vec<u8> = (0..200_000).map(|at| (at % 251) as u8).collect();
        for data in [&[][..], &[7], &[0; 500_000], &noise, &few, &skewed, &period] {
            let packed = pack(data);
            let pieces = packed.chunks(4099).collect();
            let mut inflate = Inflate::zlib(pieces).unwrap();
            assert!(inflate.read_all(data.len()).unwrap() == data);
            assert!(Inflate::zlib(vec![&packed]).unwrap().read_all(0).is_err() || data.is_empty());
        }
        assert!(pack(&[0; 500_000]).len() < 1000);
        assert!(pack(&noise).len() < 301_000);
    }

    #[test]
    fn checksums_match_their_published_values() {
        assert_eq!(crc32(0, b"123456789"), 0xcbf4_3926);
        assert_eq!(adler32(1, b"Wikipedia"), 0x11e6_0398);
        let long = [0xff; 100_000];
        assert_eq!(
            adler32(1, &long),
            adler32(adler32(1, &long[..33]), &long[33..])
        );
    }

    #[test]
    fn every_length_and_distance_has_its_code() {
        for length in 3..=258 {
            let (base, extra) = LENGTHS[length_code(length) - 257];
            assert!((u32::from(base)..u32::from(base) + (1 << extra)).contains(&length));
        }
        for distance in 1..=32768 {
            let (base, extra) = DISTANCES[distance_code(distance)];
            assert!((u32::from(base)..u32::from(base) + (1 << extra)).contains(&distance));
        }
    }

    #[test]
    fn damaged_data_is_refused() {
        let packed = pack(b"some text, some text, some more text");
        for end in 0..packed.len() {
            let result = Inflate::zlib(vec![&packed[..end]]).and_then(|mut i| i.read_all(100));
            assert!(result.is_err());
        }
        let mut damaged = packed.clone();
        *damaged.last_mut().unwrap() ^= 1;
        let mut inflate = Inflate::zlib(vec![&damaged]).unwrap();
        assert!(inflate.read_all(100).is_err());
    }
}
