//! A scrolling window's pixels as its last whole copy and what changed since.
//!
//! The GPU moves its own copy of a window that scrolls and is handed only
//! what the client drew, so the compositor's copy is a reserve nobody looks
//! at. Moving that along too would be most of a scrolled frame's work:
//! instead the changes are kept, and the copy is read again from the client
//! once there are too many.

use super::Buffer;
use super::buffer::{pixels_of, read_buffer_rows, read_packed, scrolled_damage};
use super::packed::HeldPixels;
use crate::desktop::DamageHistory;
use crystal_renderer::{Rect, ScrolledPixels};
use std::io;
use std::sync::Arc;

/// Moves kept before the window is read whole again: making it whole from
/// here repeats each of them.
const MAX_MOVES: usize = 16;
/// Changes kept, moves or not.
const MAX_PATCHES: usize = 64;

/// Changes the whole copy has already, kept for a renderer that is late.
const LATE_PATCHES: usize = 3;

/// One commit: how the pixels before it moved, and what was drawn.
#[derive(Debug)]
pub struct Patch {
    /// The surface's history before this commit.
    before: DamageHistory,
    pub(crate) scrolled: ScrolledPixels,
    /// The changed rectangles' pixels, one after the other.
    pixels: Box<[u32]>,
}

impl Patch {
    /// Each changed rectangle and its pixels.
    pub(crate) fn pieces(&self) -> impl Iterator<Item = (Rect, &[u32])> {
        let mut rest = &self.pixels[..];
        self.scrolled.changed.iter().map(move |&rect| {
            let (piece, after) = rest.split_at(rect.width as usize * rect.height as usize);
            rest = after;
            (rect, piece)
        })
    }

    fn moves(&self) -> bool {
        self.scrolled.by != (0, 0)
    }
}

/// See the module.
#[derive(Debug)]
pub struct PatchedPixels {
    /// The window as it was before the patches from `applied` on.
    whole: HeldPixels,
    applied: usize,
    patches: Vec<Arc<Patch>>,
    after: DamageHistory,
    size: (u32, u32),
}

impl PatchedPixels {
    /// The window after a commit of `buffer` that changed `held`, whose
    /// history is `history`, by `damage` or as `scrolled` says. `None` if
    /// keeping it whole is as good.
    pub(super) fn after_commit(
        buffer: &Buffer,
        origin: (usize, usize),
        size: (u32, u32),
        (held, history): (&HeldPixels, &DamageHistory),
        damage: Rect,
        scrolled: Option<ScrolledPixels>,
    ) -> io::Result<Option<(Arc<Self>, DamageHistory)>> {
        let (width, len) = (size.0 as usize, size.0 as usize * size.1 as usize);
        let previous = match held {
            HeldPixels::Patched(patched) => Some(patched),
            // Only a scroll is worth leaving the whole copy behind.
            HeldPixels::Whole(pixels) if scrolled.is_some() && pixels.len() == len => None,
            HeldPixels::Packed(_) if scrolled.is_some() => None,
            _ => return Ok(None),
        };
        let damage = scrolled
            .as_ref()
            .map_or(damage, |scrolled| scrolled_damage(damage, scrolled));
        let scrolled = scrolled.unwrap_or_else(|| ScrolledPixels {
            area: damage,
            by: (0, 0),
            changed: vec![damage],
            packed: None,
        });
        let drawn = pixels_of(&scrolled.changed);
        if drawn > len / 2 {
            return Ok(None);
        }
        let mut pixels = vec![0; drawn].into_boxed_slice();
        let packed = read_packed(buffer, &scrolled, &mut pixels)?;
        let mut rest = &mut pixels[pixels_of(&scrolled.changed[..packed])..];
        for rect in &scrolled.changed[packed..] {
            let (piece, after) = rest.split_at_mut(pixels_of(&[*rect]));
            rest = after;
            read_buffer_rows(
                buffer,
                piece,
                (
                    rect.width as usize,
                    (origin.0 + rect.x as usize, origin.1 + rect.y as usize),
                ),
                0..rect.height as usize,
                0..rect.width as usize,
            )?;
        }
        let patch = Arc::new(Patch {
            before: history.clone(),
            scrolled,
            pixels,
        });
        let after = history.after(damage);
        let mut next = Self {
            whole: previous.map_or_else(|| held.clone(), |previous| previous.whole.clone()),
            applied: previous.map_or(0, |previous| previous.applied),
            patches: previous
                .iter()
                .flat_map(|previous| previous.patches.iter().cloned())
                .chain(std::iter::once(patch))
                .collect(),
            after: after.clone(),
            size,
        };
        if next.is_long() {
            // The client's buffer has it all.
            let mut whole: Arc<[u32]> = vec![0; len].into();
            read_buffer_rows(
                buffer,
                Arc::get_mut(&mut whole).expect("new pixels are unique"),
                (width, origin),
                0..size.1 as usize,
                0..width,
            )?;
            next.whole = HeldPixels::Whole(whole);
            let late = next.patches.len().saturating_sub(LATE_PATCHES);
            next.patches.drain(..late);
            next.applied = next.patches.len();
        }
        Ok(Some((Arc::new(next), after)))
    }

    fn is_long(&self) -> bool {
        let patches = &self.patches[self.applied..];
        let pixels: usize = patches.iter().map(|patch| patch.pixels.len()).sum();
        patches.len() > MAX_PATCHES
            || patches.iter().filter(|patch| patch.moves()).count() > MAX_MOVES
            || pixels > self.len()
    }

    pub fn len(&self) -> usize {
        self.size.0 as usize * self.size.1 as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The window's size in buffer pixels.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The patches that lead from the contents at `history` to these.
    pub(crate) fn since(&self, history: &DamageHistory) -> Option<&[Arc<Patch>]> {
        if *history == self.after {
            return Some(&[]);
        }
        let first = self
            .patches
            .iter()
            .position(|patch| patch.before == *history)?;
        Some(&self.patches[first..])
    }

    /// A new copy of the pixels, whole.
    pub fn whole(&self) -> Arc<[u32]> {
        let mut pixels = match &self.whole {
            HeldPixels::Whole(pixels) => Arc::from(&pixels[..]),
            held => held.whole(),
        };
        let target = Arc::get_mut(&mut pixels).expect("new pixels are unique");
        let width = self.size.0 as usize;
        for patch in &self.patches[self.applied..] {
            patch.scrolled.move_in(target, width);
            for (rect, piece) in patch.pieces() {
                let rows = piece.chunks_exact(rect.width as usize);
                for (y, row) in (rect.y as usize..).zip(rows) {
                    let start = y * width + rect.x as usize;
                    target[start..start + row.len()].copy_from_slice(row);
                }
            }
        }
        pixels
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crystal_sys::fs::FileExt;

    fn random(state: &mut u32, below: u32) -> u32 {
        *state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (*state >> 8) % below
    }

    /// A client's window that scrolls and draws at random.
    pub(crate) struct Client {
        buffer: Buffer,
        size: (u32, u32),
        pub(crate) pixels: Vec<u32>,
        state: u32,
    }

    impl Client {
        pub(crate) fn new(size: (u32, u32), state: u32) -> Self {
            let len = size.0 as usize * size.1 as usize;
            let file = crystal_sys::shm::memfd("patched").unwrap();
            file.set_len(len as u64 * 8).unwrap();
            let mut client = Self {
                buffer: Buffer {
                    file: Arc::new(file),
                    offset: 0,
                    width: size.0,
                    height: size.1,
                    stride: size.0 as usize * 4,
                    size: len * 4,
                    argb: true,
                },
                size,
                pixels: vec![0; len],
                state,
            };
            let full = client.full();
            client.fill(full);
            client
        }

        pub(crate) fn full(&self) -> Rect {
            Rect {
                x: 0,
                y: 0,
                width: self.size.0,
                height: self.size.1,
            }
        }

        fn fill(&mut self, rect: Rect) {
            for y in rect.y as usize..rect.y as usize + rect.height as usize {
                for x in rect.x as usize..rect.x as usize + rect.width as usize {
                    self.pixels[y * self.size.0 as usize + x] =
                        0xff00_0000 | random(&mut self.state, 1 << 24);
                }
            }
        }

        /// Draws the next frame and commits it over `held`.
        pub(crate) fn commit(
            &mut self,
            held: &HeldPixels,
            history: &DamageHistory,
            scroll: bool,
        ) -> Option<(Arc<PatchedPixels>, DamageHistory)> {
            let (width, height) = self.size;
            let state = &mut self.state;
            let mut small = || {
                let (x, y) = (random(state, width - 4), random(state, height - 4));
                Rect {
                    x: x as i32,
                    y: y as i32,
                    width: 1 + random(state, 4),
                    height: 1 + random(state, 4),
                }
            };
            let mut changed = vec![small()];
            let scrolled = scroll.then(|| {
                let by = [(0, 1), (0, -2), (0, 7), (-3, 0), (2, -1)]
                    [random(&mut self.state, 5) as usize];
                let mut scrolled = ScrolledPixels {
                    area: Rect {
                        x: 2,
                        y: 3,
                        width: width - 5,
                        height: height - 4,
                    },
                    by,
                    changed: Vec::new(),
                    packed: None,
                };
                changed.extend(scrolled.uncovered());
                changed.retain(|rect| rect.width > 0 && rect.height > 0);
                scrolled.changed = changed.clone();
                scrolled.move_in(&mut self.pixels, width as usize);
                scrolled
            });
            for &rect in &changed {
                self.fill(rect);
            }
            let scrolled = scrolled.map(|mut scrolled| {
                if random(&mut self.state, 2) == 0 {
                    scrolled.narrow_first(width);
                    scrolled.packed = Some(self.pixels.len() as u32 * 4);
                }
                scrolled
            });
            let packed = scrolled.iter().flat_map(|scrolled| {
                scrolled.narrow(width).iter().flat_map(|rect| {
                    (rect.y as u32..rect.y as u32 + rect.height)
                        .flat_map(move |y| (0..rect.width).map(move |x| (rect.x as u32 + x, y)))
                })
            });
            let packed = packed.map(|(x, y)| self.pixels[(y * width + x) as usize]);
            let bytes: Vec<u8> = self
                .pixels
                .iter()
                .copied()
                .chain(packed)
                .flat_map(u32::to_ne_bytes)
                .collect();
            self.buffer.file.write_all_at(&bytes, 0).unwrap();
            PatchedPixels::after_commit(
                &self.buffer,
                (0, 0),
                self.size,
                (held, history),
                changed[0],
                scrolled,
            )
            .unwrap()
        }
    }

    #[test]
    fn patches_add_up_to_the_clients_pixels() {
        let mut client = Client::new((48, 36), 5);
        let mut held = HeldPixels::Whole(client.pixels.clone().into());
        let mut history = DamageHistory::default().after(client.full());
        assert!(client.commit(&held, &history, false).is_none());
        held = HeldPixels::Whole(client.pixels.clone().into());
        let mut read_whole = 0;
        for step in 0..200 {
            let before = history.clone();
            let (patched, next) = client.commit(&held, &history, step % 3 != 1).unwrap();
            assert!(patched.whole()[..] == client.pixels[..], "step {step}");
            assert_eq!(patched.since(&before).unwrap().len(), 1);
            assert!(patched.since(&next).unwrap().is_empty());
            assert!(patched.since(&DamageHistory::default()).is_none());
            assert!(!patched.is_long());
            assert!(patched.patches.len() <= MAX_PATCHES + LATE_PATCHES);
            read_whole += usize::from(patched.applied == patched.patches.len());
            held = HeldPixels::Patched(patched);
            history = next;
        }
        assert!((5..60).contains(&read_whole), "{read_whole}");
    }

    #[test]
    fn a_large_change_is_kept_whole() {
        let client = Client::new((48, 36), 5);
        let held = HeldPixels::Whole(client.pixels.clone().into());
        let history = DamageHistory::default().after(client.full());
        let scrolled = ScrolledPixels {
            area: client.full(),
            by: (0, 30),
            changed: vec![Rect {
                height: 30,
                ..client.full()
            }],
            packed: None,
        };
        let patched = PatchedPixels::after_commit(
            &client.buffer,
            (0, 0),
            client.size,
            (&held, &history),
            client.full(),
            Some(scrolled),
        );
        assert!(patched.unwrap().is_none());
    }
}
