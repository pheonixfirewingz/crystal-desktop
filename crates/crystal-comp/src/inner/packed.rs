//! Lossless packing of a window's pixels while it draws nothing.
//!
//! The GPU draws an idle window from its own copy, so the compositor's is
//! only a reserve: for the next commit (which changes part of it), the
//! overview's thumbnails, and a GPU that lost its copy. App windows are
//! mostly flat colour and repeat from row to row, so the reserve shrinks to
//! about a tenth.

use super::patched::PatchedPixels;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a window must draw nothing before its pixels are packed. Longer
/// than a clock's second or a pause in typing, so work never waits for it.
const IDLE: Duration = Duration::from_secs(10);
/// Smaller windows are not worth waking for (1 MiB).
pub(super) const MIN_PIXELS: usize = 1 << 18;

/// The top two bits of a code word say what follows; the rest count pixels.
const COUNT: u32 = (1 << 30) - 1;
/// So many pixels, as they are.
const LITERAL: u32 = 0;
/// One pixel, repeated.
const RUN: u32 = 1 << 30;
/// The same pixels as in the row above.
const ABOVE: u32 = 2 << 30;
/// Shorter repeats are kept as literals.
const MIN_REPEAT: usize = 4;

/// A window's packed pixels.
#[derive(Debug, PartialEq, Eq)]
pub struct PackedPixels {
    code: Box<[u32]>,
    width: usize,
    len: usize,
}

impl PackedPixels {
    /// Packs `pixels`, rows of `width`. `None` when that saves less than
    /// half (photos and video).
    pub(super) fn new(pixels: &[u32], width: usize) -> Option<Self> {
        Some(Self {
            code: pack(pixels, width, pixels.len() / 2)?.into(),
            width,
            len: pixels.len(),
        })
    }

    /// A new copy of the pixels.
    pub fn unpack(&self) -> Arc<[u32]> {
        let mut pixels: Arc<[u32]> = vec![0; self.len].into();
        let target = Arc::get_mut(&mut pixels).expect("new pixels are unique");
        unpack(&self.code, self.width, target);
        pixels
    }
}

/// A window's pixels as the compositor holds them.
#[derive(Clone, Debug)]
pub enum HeldPixels {
    Whole(Arc<[u32]>),
    Packed(Arc<PackedPixels>),
    /// While the window scrolls.
    Patched(Arc<PatchedPixels>),
}

impl HeldPixels {
    /// The pixels, made whole for the caller alone when they are not.
    pub fn whole(&self) -> Arc<[u32]> {
        match self {
            Self::Whole(pixels) => Arc::clone(pixels),
            Self::Packed(packed) => packed.unpack(),
            Self::Patched(patched) => patched.whole(),
        }
    }

    pub fn patched(&self) -> Option<Arc<PatchedPixels>> {
        match self {
            Self::Patched(patched) => Some(Arc::clone(patched)),
            Self::Whole(_) | Self::Packed(_) => None,
        }
    }

    /// Whether both are the same held copy, so nothing was drawn between.
    pub fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Whole(a), Self::Whole(b)) => Arc::ptr_eq(a, b),
            (Self::Packed(a), Self::Packed(b)) => Arc::ptr_eq(a, b),
            (Self::Patched(a), Self::Patched(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl PartialEq for HeldPixels {
    /// See [`Self::same`].
    fn eq(&self, other: &Self) -> bool {
        self.same(other)
    }
}

impl Eq for HeldPixels {}

/// `pixels` as code words, or `None` once they take `limit` or more.
fn pack(pixels: &[u32], width: usize, limit: usize) -> Option<Vec<u32>> {
    let mut code = Vec::new();
    let mut literal = 0;
    let mut at = 0;
    while at < pixels.len() {
        let rest = &pixels[at..];
        let above = match at.checked_sub(width) {
            Some(above) if width > 0 => common_prefix(rest, &pixels[above..]),
            _ => 0,
        };
        // Nearly every long repeat is one from the row above: only look for
        // the other kind when that one is short.
        let run = if above < 64 {
            rest.iter().take_while(|&&pixel| pixel == rest[0]).count()
        } else {
            0
        };
        let count = above.max(run).min(COUNT as usize);
        if count < MIN_REPEAT {
            at += 1;
            continue;
        }
        push_literal(&mut code, &pixels[literal..at]);
        if above >= run {
            code.push(ABOVE | count as u32);
        } else {
            code.extend([RUN | count as u32, rest[0]]);
        }
        at += count;
        literal = at;
        if code.len() >= limit {
            return None;
        }
    }
    push_literal(&mut code, &pixels[literal..]);
    (code.len() < limit).then_some(code)
}

fn push_literal(code: &mut Vec<u32>, pixels: &[u32]) {
    for part in pixels.chunks(COUNT as usize) {
        code.push(LITERAL | part.len() as u32);
        code.extend_from_slice(part);
    }
}

/// How many pixels `a` and `b` start with in common.
fn common_prefix(a: &[u32], b: &[u32]) -> usize {
    const BLOCK: usize = 16;
    let blocks = a
        .chunks_exact(BLOCK)
        .zip(b.chunks_exact(BLOCK))
        .take_while(|(a, b)| a == b)
        .count()
        * BLOCK;
    let rest = a[blocks..].iter().zip(&b[blocks..]);
    blocks + rest.take_while(|(a, b)| a == b).count()
}

/// Fills `pixels` from what [`pack`] made of them.
fn unpack(code: &[u32], width: usize, pixels: &mut [u32]) {
    let (mut read, mut at) = (0, 0);
    while let Some(&word) = code.get(read) {
        read += 1;
        let count = (word & COUNT) as usize;
        let end = at + count;
        match word & !COUNT {
            RUN => {
                pixels[at..end].fill(code[read]);
                read += 1;
            }
            ABOVE => {
                // A row at a time: the later ones repeat the first.
                while at < end {
                    let part = width.min(end - at);
                    pixels.copy_within(at - width..at - width + part, at);
                    at += part;
                }
            }
            _ => {
                pixels[at..end].copy_from_slice(&code[read..read + count]);
                read += count;
            }
        }
        at = end;
    }
}

/// A client's windows that drew lately, and when.
#[derive(Default)]
pub(super) struct IdleWindows(HashMap<u32, Instant>);

impl IdleWindows {
    /// `surface` committed `pixels` pixels the compositor holds (0: none).
    pub(super) fn drew(&mut self, surface: u32, pixels: usize, now: Instant) {
        if pixels >= MIN_PIXELS {
            self.0.insert(surface, now);
        } else {
            self.0.remove(&surface);
        }
    }

    /// Takes a window that has been idle long enough.
    pub(super) fn take_idle(&mut self, now: Instant) -> Option<u32> {
        let (&surface, _) = self
            .0
            .iter()
            .find(|(_, at)| now.saturating_duration_since(**at) >= IDLE)?;
        self.0.remove(&surface);
        Some(surface)
    }

    /// When the next window has been idle long enough: one wakeup after it
    /// stops drawing, and none after that.
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.0.values().min().map(|&at| at + IDLE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random(state: &mut u32) -> u32 {
        *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *state >> 8
    }

    #[test]
    fn packing_loses_nothing() {
        let mut state = 7;
        for round in 0..300 {
            let width = 1 + random(&mut state) as usize % 90;
            let height = 1 + random(&mut state) as usize % 40;
            // From flat colour to noise, with rows repeated now and then.
            let colors = 1 + round % 7 * 40;
            let mut pixels: Vec<u32> = Vec::new();
            for row in 0..height {
                if row > 0 && random(&mut state).is_multiple_of(3) {
                    pixels.extend_from_within((row - 1) * width..);
                    continue;
                }
                while pixels.len() < (row + 1) * width {
                    let left = (row + 1) * width - pixels.len();
                    let run = (1 + random(&mut state) as usize % 30).min(left);
                    let color = random(&mut state) % colors;
                    pixels.extend(std::iter::repeat_n(color, run));
                }
            }
            let code = pack(&pixels, width, usize::MAX).unwrap();
            let mut unpacked = vec![0; pixels.len()];
            unpack(&code, width, &mut unpacked);
            assert!(unpacked == pixels, "round {round}, {width}x{height}");
        }
    }

    #[test]
    fn flat_windows_shrink_and_noise_is_left_alone() {
        let mut state = 1;
        let flat: Arc<[u32]> = vec![0x8012_3456; 640 * 480].into();
        let packed = PackedPixels::new(&flat, 640).unwrap();
        assert!(packed.code.len() < 8);
        // Unpacked, it may be changed in place: nothing else refers to it.
        let mut whole = HeldPixels::Packed(Arc::new(packed)).whole();
        assert!(whole == flat);
        assert!(Arc::get_mut(&mut whole).is_some());
        let noise: Arc<[u32]> = (0..640 * 480).map(|_| random(&mut state)).collect();
        assert!(PackedPixels::new(&noise, 640).is_none());
    }

    #[test]
    fn a_window_is_packed_once_after_it_stops_drawing() {
        let start = Instant::now();
        let mut idle = IdleWindows::default();
        idle.drew(1, MIN_PIXELS - 1, start);
        assert_eq!(idle.deadline(), None);
        idle.drew(1, MIN_PIXELS, start);
        let later = start + Duration::from_secs(4);
        idle.drew(1, MIN_PIXELS, later);
        assert_eq!(idle.deadline(), Some(later + IDLE));
        assert_eq!(idle.take_idle(start + IDLE), None);
        assert_eq!(idle.take_idle(later + IDLE), Some(1));
        assert_eq!(idle.deadline(), None);
        // A window that went over to dma-bufs is forgotten.
        idle.drew(2, MIN_PIXELS, start);
        idle.drew(2, 0, start);
        assert_eq!(idle.deadline(), None);
    }
}
