//! Entropy coding: integers in contexts, coded as prefix codes or with
//! asymmetric numeral systems (ANS), over optional LZ77.

use super::bits::{Bits, signed};
use super::invalid;
use std::io;

const MAX_PREFIX_BITS: usize = 15;
/// Bits of a prefix code looked up at once.
const TABLE_BITS: usize = 10;
/// The values LZ77 can copy from.
const WINDOW: usize = 1 << 20;
/// What the ANS state is before the first symbol is written, so what must
/// be left after the last is read.
const FINAL_STATE: u32 = 0x13_0000;

/// Distances coded as a step to a nearby pixel: columns and rows back.
#[rustfmt::skip]
const NEAR: [(i8, u8); 120] = [
    (0, 1), (1, 0), (1, 1), (-1, 1), (0, 2), (2, 0), (1, 2), (-1, 2), (2, 1), (-2, 1),
    (2, 2), (-2, 2), (0, 3), (3, 0), (1, 3), (-1, 3), (3, 1), (-3, 1), (2, 3), (-2, 3),
    (3, 2), (-3, 2), (0, 4), (4, 0), (1, 4), (-1, 4), (4, 1), (-4, 1), (3, 3), (-3, 3),
    (2, 4), (-2, 4), (4, 2), (-4, 2), (0, 5), (3, 4), (-3, 4), (4, 3), (-4, 3), (5, 0),
    (1, 5), (-1, 5), (5, 1), (-5, 1), (2, 5), (-2, 5), (5, 2), (-5, 2), (4, 4), (-4, 4),
    (3, 5), (-3, 5), (5, 3), (-5, 3), (0, 6), (6, 0), (1, 6), (-1, 6), (6, 1), (-6, 1),
    (2, 6), (-2, 6), (6, 2), (-6, 2), (4, 5), (-4, 5), (5, 4), (-5, 4), (3, 6), (-3, 6),
    (6, 3), (-6, 3), (0, 7), (7, 0), (1, 7), (-1, 7), (5, 5), (-5, 5), (7, 1), (-7, 1),
    (4, 6), (-4, 6), (6, 4), (-6, 4), (2, 7), (-2, 7), (7, 2), (-7, 2), (3, 7), (-3, 7),
    (7, 3), (-7, 3), (5, 6), (-5, 6), (6, 5), (-6, 5), (8, 0), (4, 7), (-4, 7), (7, 4),
    (-7, 4), (8, 1), (8, 2), (6, 6), (-6, 6), (8, 3), (5, 7), (-5, 7), (7, 5), (-7, 5),
    (8, 4), (6, 7), (-6, 7), (7, 6), (-7, 6), (8, 5), (7, 7), (-7, 7), (8, 6), (8, 7),
];

/// The bits `value` needs, that is, the logarithm of `value + 1` rounded up.
fn bits_for(value: u32) -> u32 {
    32 - value.leading_zeros()
}

/// How an integer is split into a symbol and plain bits.
#[derive(Clone, Copy)]
struct Hybrid {
    split_exponent: u32,
    high: u32,
    low: u32,
}

impl Hybrid {
    fn read(bits: &mut Bits<'_>, log_alphabet: u32) -> io::Result<Self> {
        let split_exponent = bits.bits(bits_for(log_alphabet));
        if split_exponent == log_alphabet {
            return Ok(Self {
                split_exponent,
                high: 0,
                low: 0,
            });
        }
        let high = bits.bits(bits_for(split_exponent));
        if high > split_exponent {
            return Err(invalid("a JPEG XL integer code is wrong"));
        }
        let low = bits.bits(bits_for(split_exponent - high));
        if high + low > split_exponent {
            return Err(invalid("a JPEG XL integer code is wrong"));
        }
        Ok(Self {
            split_exponent,
            high,
            low,
        })
    }

    #[inline(always)]
    fn value(self, bits: &mut Bits<'_>, symbol: u32) -> u32 {
        let split = 1 << self.split_exponent;
        if symbol < split {
            return symbol;
        }
        let inside = self.high + self.low;
        let extra = (self.split_exponent - inside + ((symbol - split) >> inside)) & 31;
        let rest = u64::from(bits.bits(extra));
        let low = symbol & ((1 << self.low) - 1);
        let high = symbol >> self.low & ((1 << self.high) - 1) | 1 << self.high;
        ((u64::from(high) << extra | rest) << self.low) as u32 | low
    }
}

/// A prefix code. An entry is `symbol << 16 | length`, or, for codes longer
/// than [`TABLE_BITS`], `second table << 16 | its bits << 8`.
struct Prefix {
    first_bits: u32,
    second_mask: usize,
    table: Vec<u32>,
}

impl Prefix {
    fn single(symbol: u32) -> Self {
        Self {
            first_bits: 0,
            second_mask: 0,
            table: vec![symbol << 16],
        }
    }

    fn from_lengths(lengths: &[u8]) -> io::Result<Self> {
        let mut counts = [0u32; MAX_PREFIX_BITS + 1];
        for &length in lengths {
            counts[usize::from(length)] += 1;
        }
        counts[0] = 0;
        let longest = counts.iter().rposition(|&count| count > 0).unwrap_or(0);
        // The first code of each length, as if all were as long as can be.
        let mut starts = [0u32; MAX_PREFIX_BITS + 2];
        for length in 1..=MAX_PREFIX_BITS {
            starts[length + 1] = starts[length] + (counts[length] << (MAX_PREFIX_BITS - length));
        }
        if starts[MAX_PREFIX_BITS + 1] != 1 << MAX_PREFIX_BITS {
            return Err(invalid("a JPEG XL prefix code is incomplete"));
        }
        let first_bits = longest.min(TABLE_BITS);
        let mut table = vec![0u32; 1 << first_bits];
        let second_bits = longest - first_bits;
        for (symbol, &length) in lengths.iter().enumerate() {
            let length = usize::from(length);
            if length == 0 {
                continue;
            }
            let start = starts[length];
            starts[length] += 1 << (MAX_PREFIX_BITS - length);
            let code = (start.reverse_bits() >> (32 - MAX_PREFIX_BITS)) as usize;
            let entry = (symbol as u32) << 16 | length as u32;
            if length <= first_bits {
                for slot in table[code..1 << first_bits].iter_mut().step_by(1 << length) {
                    *slot = entry;
                }
                continue;
            }
            let slot = code & ((1 << first_bits) - 1);
            if table[slot] == 0 {
                table[slot] = (table.len() as u32) << 8 | 0xff;
                table.resize(table.len() + (1 << second_bits), 0);
            }
            let second = (table[slot] >> 8) as usize;
            let tail = code >> first_bits;
            for slot in table[second + tail..second + (1 << second_bits)]
                .iter_mut()
                .step_by(1 << (length - first_bits))
            {
                *slot = entry;
            }
        }
        Ok(Self {
            first_bits: first_bits as u32,
            second_mask: (1 << second_bits) - 1,
            table,
        })
    }

    fn read(bits: &mut Bits<'_>, alphabet: u32) -> io::Result<Self> {
        if alphabet == 1 {
            return Ok(Self::single(0));
        }
        let skipped = bits.bits(2);
        if skipped != 1 {
            return Self::read_lengths(bits, alphabet, skipped as usize);
        }
        let count = bits.bits(2) as usize + 1;
        let width = bits_for(alphabet - 1);
        let mut symbols = [0; 4];
        for symbol in &mut symbols[..count] {
            *symbol = bits.bits(width);
            if *symbol >= alphabet {
                return Err(invalid("a JPEG XL prefix code is wrong"));
            }
        }
        let depths: &[u8] = match count {
            1 => return Ok(Self::single(symbols[0])),
            2 => &[1, 1],
            3 => &[1, 2, 2],
            _ if bits.bool() => &[1, 2, 3, 3],
            _ => &[2, 2, 2, 2],
        };
        let mut lengths = vec![0; alphabet as usize];
        for (&symbol, &depth) in symbols.iter().zip(depths) {
            lengths[symbol as usize] = depth;
        }
        Self::from_lengths(&lengths)
    }

    /// Code lengths that are themselves coded (RFC 7932, 3.5).
    fn read_lengths(bits: &mut Bits<'_>, alphabet: u32, skipped: usize) -> io::Result<Self> {
        const ORDER: [usize; 18] = [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];
        let mut code_lengths = [0u8; 18];
        let mut space = 32i32;
        let mut used = 0;
        let mut last = 0;
        for &place in &ORDER[skipped..] {
            let length = match bits.bits(2) {
                0 => 0,
                1 => 4,
                2 => 3,
                _ if !bits.bool() => 2,
                _ if !bits.bool() => 1,
                _ => 5,
            };
            code_lengths[place] = length;
            if length > 0 {
                used += 1;
                last = place;
                space -= 32 >> length;
                if space <= 0 {
                    break;
                }
            }
        }
        let codes = match (used, space) {
            (1, _) => Self::single(last as u32),
            (_, 0) => Self::from_lengths(&code_lengths)?,
            _ => return Err(invalid("a JPEG XL prefix code is wrong")),
        };
        let mut lengths = vec![0u8; alphabet as usize];
        let mut at = 0;
        let mut space = 1i64 << MAX_PREFIX_BITS;
        let mut previous = 8u8;
        // The repeated length, and how often it has been repeated so far.
        let mut run = (0u8, 0usize);
        while at < lengths.len() && space > 0 {
            let symbol = codes.symbol(bits) as u8;
            if symbol < 16 {
                run.1 = 0;
                lengths[at] = symbol;
                at += 1;
                if symbol > 0 {
                    previous = symbol;
                    space -= (1 << MAX_PREFIX_BITS) >> symbol;
                }
                continue;
            }
            let (value, extra) = if symbol == 16 { (previous, 2) } else { (0, 3) };
            if run.0 != value {
                run = (value, 0);
            }
            let before = run.1;
            if run.1 > 0 {
                run.1 = (run.1 - 2) << extra;
            }
            run.1 += bits.bits(extra) as usize + 3;
            let count = run.1 - before;
            if at + count > lengths.len() {
                return Err(invalid("a JPEG XL prefix code is too long"));
            }
            lengths[at..at + count].fill(value);
            at += count;
            if value > 0 {
                space -= (count as i64) << (MAX_PREFIX_BITS - usize::from(value));
            }
        }
        if space != 0 {
            return Err(invalid("a JPEG XL prefix code is incomplete"));
        }
        Self::from_lengths(&lengths)
    }

    #[inline(always)]
    fn symbol(&self, bits: &mut Bits<'_>) -> u32 {
        let next = bits.peek() as usize;
        let mut entry = self.table[next & ((1 << self.first_bits) - 1)];
        if entry & 0xff == 0xff {
            entry = self.long(next, entry);
        }
        bits.skip(entry & 0xff);
        entry >> 16
    }

    #[cold]
    fn long(&self, next: usize, entry: u32) -> u32 {
        self.table[(entry >> 8) as usize + (next >> self.first_bits & self.second_mask)]
    }

    fn only_symbol(&self) -> Option<u32> {
        (self.first_bits == 0).then(|| self.table[0] >> 16)
    }
}

/// One slot of an alias table: positions below `cutoff` mean the slot's own
/// symbol, the others `alias`.
#[derive(Clone, Copy, Default)]
struct Slot {
    cutoff: u16,
    alias: u16,
    /// The symbols' shares of 4096.
    own_share: u16,
    alias_share: u16,
    alias_offset: u16,
}

struct Ans {
    slots: Vec<Slot>,
    log_slot: u32,
}

const ANS_BITS: u32 = 12;
const ANS_SIZE: u16 = 1 << ANS_BITS;

impl Ans {
    fn read(bits: &mut Bits<'_>, log_alphabet: u32) -> io::Result<Self> {
        let size = 1usize << log_alphabet;
        let mut shares = vec![0u16; size];
        let alphabet = Self::read_shares(bits, &mut shares)?;
        Ok(Self::new(&shares, alphabet, ANS_BITS - log_alphabet))
    }

    fn read_shares(bits: &mut Bits<'_>, shares: &mut [u16]) -> io::Result<usize> {
        fn small(bits: &mut Bits<'_>) -> usize {
            if bits.bool() {
                let count = bits.bits(3);
                (1 << count) + bits.bits(count) as usize
            } else {
                0
            }
        }
        let wrong = || invalid("a JPEG XL symbol distribution is wrong");
        if bits.bool() {
            if !bits.bool() {
                let symbol = small(bits);
                *shares.get_mut(symbol).ok_or_else(wrong)? = ANS_SIZE;
                return Ok(symbol + 1);
            }
            let (first, second) = (small(bits), small(bits));
            if first == second || first.max(second) >= shares.len() {
                return Err(wrong());
            }
            let share = bits.bits(ANS_BITS) as u16;
            shares[first] = share;
            shares[second] = ANS_SIZE - share;
            return Ok(first.max(second) + 1);
        }
        if bits.bool() {
            let alphabet = small(bits) + 1;
            if alphabet > shares.len() {
                return Err(wrong());
            }
            let (each, over) = (
                usize::from(ANS_SIZE) / alphabet,
                usize::from(ANS_SIZE) % alphabet,
            );
            for (symbol, share) in shares[..alphabet].iter_mut().enumerate() {
                *share = (each + usize::from(symbol < over)) as u16;
            }
            return Ok(alphabet);
        }
        let mut length = 0;
        while length < 3 && bits.bool() {
            length += 1;
        }
        let shift = (bits.bits(length) + (1 << length) - 1) as i32;
        if shift > 13 {
            return Err(wrong());
        }
        let alphabet = small(bits) + 3;
        if alphabet > shares.len() {
            return Err(wrong());
        }
        // First the size class of every symbol, then the rest of its bits.
        const REPEAT: u16 = 13;
        let mut classes = vec![0u16; alphabet];
        let mut repeats = vec![0usize; alphabet];
        let mut omitted: Option<usize> = None;
        let mut symbol = 0;
        while symbol < alphabet {
            let class = read_class(bits);
            classes[symbol] = class;
            if class == REPEAT {
                let count = small(bits) + 4;
                if symbol + count > alphabet {
                    return Err(wrong());
                }
                repeats[symbol] = count;
                symbol += count;
                continue;
            }
            if omitted.is_none_or(|most| class > classes[most]) {
                omitted = Some(symbol);
            }
            symbol += 1;
        }
        let omitted = omitted.ok_or_else(wrong)?;
        if classes.get(omitted + 1) == Some(&REPEAT) {
            return Err(wrong());
        }
        let mut total = 0u32;
        let mut previous = 0;
        let mut symbol = 0;
        while symbol < alphabet {
            if repeats[symbol] > 0 {
                let count = repeats[symbol];
                shares[symbol..symbol + count].fill(previous);
                total += u32::from(previous) * count as u32;
                symbol += count;
                continue;
            }
            let class = i32::from(classes[symbol]);
            previous = if symbol == omitted || class == 0 {
                0
            } else if class == 1 {
                1
            } else {
                let zeros = class - 1;
                let precision = (shift - ((ANS_BITS as i32 - zeros) >> 1)).clamp(0, zeros);
                let more = bits.bits(precision as u32) << (zeros - precision);
                (1 << zeros) + more as u16
            };
            shares[symbol] = previous;
            total += u32::from(previous);
            symbol += 1;
        }
        if total >= u32::from(ANS_SIZE) {
            return Err(wrong());
        }
        shares[omitted] = ANS_SIZE - total as u16;
        Ok(alphabet)
    }

    fn new(shares: &[u16], alphabet: usize, log_slot: u32) -> Self {
        let slot_size = 1u16 << log_slot;
        if let Some(only) = shares.iter().position(|&share| share == ANS_SIZE) {
            let slots = (0..shares.len())
                .map(|slot| Slot {
                    cutoff: 0,
                    alias: only as u16,
                    own_share: 0,
                    alias_share: ANS_SIZE,
                    alias_offset: slot_size * slot as u16,
                })
                .collect();
            return Self { slots, log_slot };
        }
        let mut cutoffs = shares.to_vec();
        let mut aliases: Vec<usize> = (0..shares.len())
            .map(|symbol| if symbol < alphabet { symbol } else { 0 })
            .collect();
        let mut offsets = vec![0u16; shares.len()];
        let (mut under, mut over) = (Vec::new(), Vec::new());
        for (symbol, &share) in shares.iter().enumerate() {
            if share < slot_size {
                under.push(symbol);
            } else if share > slot_size {
                over.push(symbol);
            }
        }
        while let (Some(&large), Some(small)) = (over.last(), under.pop()) {
            over.pop();
            cutoffs[large] -= slot_size - cutoffs[small];
            aliases[small] = large;
            offsets[small] = cutoffs[large];
            if cutoffs[large] < slot_size {
                under.push(large);
            } else if cutoffs[large] > slot_size {
                over.push(large);
            }
        }
        let slots = (0..shares.len())
            .map(|slot| {
                let cutoff = cutoffs[slot];
                let alias = if cutoff == slot_size {
                    slot
                } else {
                    aliases[slot]
                };
                Slot {
                    cutoff,
                    alias: alias as u16,
                    own_share: shares[slot],
                    alias_share: shares[alias],
                    alias_offset: offsets[slot].wrapping_sub(cutoff),
                }
            })
            .collect();
        Self { slots, log_slot }
    }

    #[inline(always)]
    fn symbol(&self, bits: &mut Bits<'_>, state: &mut u32) -> u32 {
        let index = *state & u32::from(ANS_SIZE - 1);
        let at = (index >> self.log_slot) as usize;
        let place = (index & ((1 << self.log_slot) - 1)) as u16;
        let slot = self.slots[at];
        let (symbol, share, offset) = if place >= slot.cutoff {
            (
                u32::from(slot.alias),
                slot.alias_share,
                slot.alias_offset.wrapping_add(place),
            )
        } else {
            (at as u32, slot.own_share, place)
        };
        let next = (*state >> ANS_BITS)
            .wrapping_mul(u32::from(share))
            .wrapping_add(u32::from(offset));
        *state = if next < 1 << 16 {
            next << 16 | bits.bits(16)
        } else {
            next
        };
        symbol
    }

    fn only_symbol(&self) -> Option<u32> {
        let slot = self.slots[0];
        (slot.alias_share == ANS_SIZE).then_some(u32::from(slot.alias))
    }
}

/// The size class of a share, in a fixed prefix code.
fn read_class(bits: &mut Bits<'_>) -> u16 {
    match bits.bits(3) {
        0 => 10,
        1 => [4, 0, 11, 13]
            .into_iter()
            .find(|_| bits.bool())
            .unwrap_or(12),
        2 => 7,
        3 if bits.bool() => 1,
        3 => 3,
        4 => 6,
        5 => 8,
        6 => 9,
        _ if bits.bool() => 2,
        _ => 5,
    }
}

enum Coder {
    Prefix(Vec<Prefix>),
    Ans(Vec<Ans>),
}

#[derive(Clone, Copy)]
struct Lz77 {
    min_symbol: u32,
    min_length: u32,
    length: Hybrid,
}

/// The codes of a stream, which several streams may share.
pub(super) struct Codes {
    /// The code each context uses.
    clusters: Vec<u8>,
    hybrids: Vec<Hybrid>,
    coder: Coder,
    lz77: Option<Lz77>,
}

/// Which of a few codes each of `contexts` contexts uses, and how many codes
/// there are.
pub(super) fn read_clusters(bits: &mut Bits<'_>, contexts: usize) -> io::Result<(usize, Vec<u8>)> {
    if contexts == 1 {
        return Ok((1, vec![0]));
    }
    let mut clusters = Vec::with_capacity(contexts);
    if bits.bool() {
        let width = bits.bits(2);
        clusters.extend((0..contexts).map(|_| bits.bits(width) as u8));
    } else {
        let move_to_front = bits.bool();
        let codes = Codes::read_with(bits, 1, contexts > 2)?;
        let mut symbols = Symbols::new(&codes, bits);
        for _ in 0..contexts {
            let cluster = symbols.read(bits, 0);
            clusters.push(u8::try_from(cluster).map_err(|_| invalid("too many JPEG XL codes"))?);
        }
        symbols.finish(bits)?;
        if move_to_front {
            let mut recent: Vec<u8> = (0..=255).collect();
            for cluster in &mut clusters {
                let at = usize::from(*cluster);
                *cluster = recent[at];
                recent.copy_within(..at, 1);
                recent[0] = *cluster;
            }
        }
    }
    let count = clusters.iter().copied().max().map_or(0, usize::from) + 1;
    let mut used = [false; 256];
    for &cluster in &clusters {
        used[usize::from(cluster)] = true;
    }
    if used[..count].contains(&false) {
        return Err(invalid("a JPEG XL code is used nowhere"));
    }
    bits.check()?;
    Ok((count, clusters))
}

impl Codes {
    pub(super) fn read(bits: &mut Bits<'_>, contexts: usize) -> io::Result<Self> {
        Self::read_with(bits, contexts, true)
    }

    fn read_with(bits: &mut Bits<'_>, mut contexts: usize, may_copy: bool) -> io::Result<Self> {
        let mut lz77 = None;
        if bits.bool() {
            if !may_copy {
                return Err(invalid("JPEG XL copies where there may be none"));
            }
            lz77 = Some(Lz77 {
                min_symbol: bits.u32([(224, 0), (512, 0), (4096, 0), (8, 15)]),
                min_length: bits.u32([(3, 0), (4, 0), (5, 2), (9, 8)]),
                length: Hybrid::read(bits, 8)?,
            });
            // One more, for the distances.
            contexts += 1;
        }
        let (count, clusters) = read_clusters(bits, contexts)?;
        let prefix = bits.bool();
        let log_alphabet = if prefix {
            MAX_PREFIX_BITS as u32
        } else {
            5 + bits.bits(2)
        };
        let hybrids = (0..count)
            .map(|_| Hybrid::read(bits, log_alphabet))
            .collect::<io::Result<_>>()?;
        let coder = if prefix {
            let alphabets: Vec<u32> = (0..count)
                .map(|_| {
                    if bits.bool() {
                        let width = bits.bits(4);
                        1 + (1 << width) + bits.bits(width)
                    } else {
                        1
                    }
                })
                .collect();
            if alphabets.iter().any(|&size| size > 1 << MAX_PREFIX_BITS) {
                return Err(invalid("a JPEG XL alphabet is too large"));
            }
            let codes = alphabets.into_iter().map(|size| {
                bits.check()?;
                Prefix::read(bits, size)
            });
            Coder::Prefix(codes.collect::<io::Result<_>>()?)
        } else {
            let codes = (0..count).map(|_| Ans::read(bits, log_alphabet));
            Coder::Ans(codes.collect::<io::Result<_>>()?)
        };
        bits.check()?;
        Ok(Self {
            clusters,
            hybrids,
            coder,
            lz77,
        })
    }

    /// The code of a context.
    pub(super) fn cluster(&self, context: usize) -> u8 {
        self.clusters[context]
    }

    pub(super) fn clusters(&self) -> &[u8] {
        &self.clusters
    }

    /// The value a code always gives, reading nothing, if it has just one.
    pub(super) fn only_value(&self, cluster: u8) -> Option<u32> {
        if self.lz77.is_some() {
            return None;
        }
        let at = usize::from(cluster);
        let symbol = match &self.coder {
            Coder::Prefix(codes) => codes[at].only_symbol(),
            Coder::Ans(codes) => codes[at].only_symbol(),
        }?;
        (symbol < 1 << self.hybrids[at].split_exponent).then_some(symbol)
    }
}

/// A stream being read with some [`Codes`].
pub(super) struct Symbols<'c> {
    codes: &'c Codes,
    state: u32,
    window: Vec<u32>,
    /// Values still to copy, and from where.
    copying: u32,
    from: usize,
    decoded: usize,
}

impl<'c> Symbols<'c> {
    pub(super) fn new(codes: &'c Codes, bits: &mut Bits<'_>) -> Self {
        let state = match codes.coder {
            Coder::Prefix(_) => 0,
            Coder::Ans(_) => bits.bits(32),
        };
        Self {
            codes,
            state,
            window: Vec::new(),
            copying: 0,
            from: 0,
            decoded: 0,
        }
    }

    #[inline(always)]
    fn symbol(&mut self, bits: &mut Bits<'_>, cluster: u8) -> u32 {
        match &self.codes.coder {
            Coder::Prefix(codes) => codes[usize::from(cluster)].symbol(bits),
            Coder::Ans(codes) => codes[usize::from(cluster)].symbol(bits, &mut self.state),
        }
    }

    pub(super) fn read(&mut self, bits: &mut Bits<'_>, context: usize) -> u32 {
        self.read_cluster(bits, self.codes.clusters[context], 0)
    }

    pub(super) fn read_signed(&mut self, bits: &mut Bits<'_>, context: usize) -> i32 {
        signed(self.read(bits, context))
    }

    /// A value in a given code. `width` is that of the picture for
    /// distances to nearby pixels, or 0.
    #[inline(always)]
    pub(super) fn read_cluster(&mut self, bits: &mut Bits<'_>, cluster: u8, width: u32) -> u32 {
        if let Some(lz77) = self.codes.lz77 {
            return self.read_copied(bits, cluster, width, lz77);
        }
        let symbol = self.symbol(bits, cluster);
        self.codes.hybrids[usize::from(cluster)].value(bits, symbol)
    }

    fn read_copied(&mut self, bits: &mut Bits<'_>, cluster: u8, width: u32, lz77: Lz77) -> u32 {
        if self.copying == 0 {
            let symbol = self.symbol(bits, cluster);
            if symbol < lz77.min_symbol {
                let value = self.codes.hybrids[usize::from(cluster)].value(bits, symbol);
                return self.remember(value);
            }
            let length = lz77.length.value(bits, symbol - lz77.min_symbol);
            let cluster = self.codes.clusters[self.codes.clusters.len() - 1];
            let symbol = self.symbol(bits, cluster);
            let mut distance = self.codes.hybrids[usize::from(cluster)].value(bits, symbol);
            if width > 0 {
                distance = match NEAR.get(distance as usize) {
                    Some(&(columns, rows)) => {
                        let back = i64::from(columns) + i64::from(width) * i64::from(rows);
                        (back - 1).max(0) as u32
                    }
                    None => distance - NEAR.len() as u32,
                };
            }
            let distance = (distance as usize).min(WINDOW - 1) + 1;
            self.from = self.decoded - distance.min(self.decoded);
            self.copying = length.saturating_add(lz77.min_length).max(1);
            if self.decoded == 0 {
                // Before the first value there are zeros.
                self.window = vec![0; (self.copying as usize).min(WINDOW)];
            }
        }
        let value = self.window[self.from % WINDOW];
        self.from += 1;
        self.copying -= 1;
        self.remember(value)
    }

    #[inline(always)]
    fn remember(&mut self, value: u32) -> u32 {
        let at = self.decoded % WINDOW;
        if at < self.window.len() {
            self.window[at] = value;
        } else {
            self.window.push(value);
        }
        self.decoded += 1;
        value
    }

    /// To be called after the last value: whether all has been well.
    pub(super) fn finish(&self, bits: &Bits<'_>) -> io::Result<()> {
        bits.check()?;
        let ended = match self.codes.coder {
            Coder::Prefix(_) => true,
            Coder::Ans(_) => self.state == FINAL_STATE,
        };
        if !ended {
            return Err(invalid("a JPEG XL stream is damaged"));
        }
        Ok(())
    }
}

/// An order of `size` things, whose first `fixed` stay in place.
pub(super) fn read_permutation(
    bits: &mut Bits<'_>,
    symbols: &mut Symbols<'_>,
    size: usize,
    fixed: usize,
) -> io::Result<Vec<u32>> {
    let context = |value: u32| bits_for(value).min(7) as usize;
    let count = symbols.read(bits, context(size as u32)) as usize;
    if count > size - fixed {
        return Err(invalid("a JPEG XL order is wrong"));
    }
    let mut steps = Vec::with_capacity(count);
    let mut previous = 0;
    for at in 0..count {
        previous = symbols.read(bits, context(previous));
        if previous as usize >= size - fixed - at {
            return Err(invalid("a JPEG XL order is wrong"));
        }
        steps.push(previous as usize);
        if at % 1024 == 0 {
            bits.check()?;
        }
    }
    Ok(unrank(&steps, size, fixed))
}

/// The order in which each step picks one of those not picked yet. Counts of
/// what is left, in blocks, find it without moving the whole rest each time.
fn unrank(steps: &[usize], size: usize, fixed: usize) -> Vec<u32> {
    const BLOCK: usize = 256;
    let mut blocks: Vec<Vec<u32>> = (fixed..size)
        .collect::<Vec<_>>()
        .chunks(BLOCK)
        .map(|block| block.iter().map(|&value| value as u32).collect())
        .collect();
    let mut order: Vec<u32> = (0..fixed as u32).collect();
    order.reserve(size - fixed);
    for &step in steps {
        let mut step = step;
        for block in &mut blocks {
            if step < block.len() {
                order.push(block.remove(step));
                break;
            }
            step -= block.len();
        }
    }
    order.extend(blocks.into_iter().flatten());
    order
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_prefix_codes_are_found_in_second_tables() {
        // Lengths 1, 2, … 13, 13.
        let lengths: Vec<u8> = (1..=13).chain([13]).collect();
        let code = Prefix::from_lengths(&lengths).unwrap();
        for symbol in 0..14u32 {
            let ones = symbol.min(13);
            let value = (1u32 << ones) - 1;
            let bytes = value.to_le_bytes();
            let mut bits = Bits::new(&bytes);
            assert_eq!(code.symbol(&mut bits), symbol);
            assert_eq!(bits.position(), usize::from(lengths[symbol as usize]));
        }
        // Short codes that come after long ones.
        let lengths: Vec<u8> = [13].into_iter().chain((1..=13).rev()).collect();
        let code = Prefix::from_lengths(&lengths).unwrap();
        for symbol in 1..14u32 {
            let bytes = ((1u32 << (13 - symbol)) - 1).to_le_bytes();
            let expected = if symbol == 1 {
                [0, 1].as_slice()
            } else {
                &[symbol]
            };
            assert!(expected.contains(&code.symbol(&mut Bits::new(&bytes))));
        }
        assert!(Prefix::from_lengths(&[1, 2]).is_err());
        assert!(Prefix::from_lengths(&[1, 1, 1]).is_err());
    }

    #[test]
    fn alias_tables_keep_every_share() {
        let mut shares = vec![0u16; 32];
        shares[..5].copy_from_slice(&[1, 4000, 50, 0, 45]);
        let ans = Ans::new(&shares, 5, 7);
        let mut counts = vec![0u16; 32];
        let mut seen = vec![Vec::new(); 32];
        for index in 0..4096u32 {
            let mut state = 1 << 28 | index;
            let symbol = ans.symbol(&mut Bits::new(&[]), &mut state) as usize;
            counts[symbol] += 1;
            seen[symbol].push(state - (1 << 16) * u32::from(shares[symbol]));
        }
        assert_eq!(counts, shares);
        // Each symbol's offsets are 0, 1, 2, … in some order.
        for (symbol, offsets) in seen.iter_mut().enumerate() {
            offsets.sort_unstable();
            let want: Vec<u32> = (0..u32::from(shares[symbol])).collect();
            assert_eq!(*offsets, want);
        }
    }

    #[test]
    fn orders() {
        assert_eq!(unrank(&[], 5, 1), [0, 1, 2, 3, 4]);
        assert_eq!(unrank(&[2, 0, 1], 5, 1), [0, 3, 1, 4, 2]);
        let last_first: Vec<usize> = (0..1000).rev().collect();
        let order = unrank(&last_first, 1000, 0);
        assert!(order.iter().copied().eq((0..1000).rev()));
    }
}
