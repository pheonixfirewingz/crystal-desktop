//! The canvas's pixel buffer, which puts off writing flat areas.
//!
//! A window is drawn in layers that each cover much of it: cleared, then the
//! frame's tint, then a sidebar's and a page's. Written one by one, every
//! layer reads and writes the whole window, far more memory than the caches
//! hold. Instead the buffer remembers a few rectangles that are each a single
//! colour throughout; a flat layer over one only changes that colour, and it
//! is written once, when something else is drawn there.

use crate::{Rect, over};

/// Flat pieces remembered at once; the smallest are written beyond this.
const MAX_PIECES: usize = 8;
/// A layer of fewer pixels than this is drawn at once instead of splitting
/// the pieces under it.
const MIN_LAYER: u64 = 4096;
/// Pending pieces are written in bands of rows this high, so that a line of
/// text costs the rows it is on and not the page.
const BAND_ROWS: i32 = 16;
/// Rectangles a layer may be left with around the pieces under it.
const MAX_PARTS: usize = 32;

/// The parts of a layer that are to be drawn in the buffer.
pub(crate) struct Parts {
    rects: [Rect; MAX_PARTS],
    len: usize,
}

impl Parts {
    fn one(rect: Rect) -> Self {
        Self {
            rects: [rect; MAX_PARTS],
            len: 1,
        }
    }

    pub(crate) fn as_slice(&self) -> &[Rect] {
        &self.rects[..self.len]
    }

    /// Takes `hole` out of every part. Returns whether they still fit.
    fn cut(&mut self, hole: Rect) -> bool {
        let before = self.rects;
        let len = std::mem::take(&mut self.len);
        for part in &before[..len] {
            for rect in part.around(hole) {
                if area_of(rect) == 0 {
                    continue;
                }
                if self.len == MAX_PARTS {
                    return false;
                }
                self.rects[self.len] = rect;
                self.len += 1;
            }
        }
        true
    }
}

#[derive(Clone, Copy)]
struct Piece {
    rect: Rect,
    color: u32,
}

pub(crate) struct Pixels<'a> {
    /// Reached only through [`Pixels::area`], which writes out what is
    /// pending there first.
    buffer: &'a mut [u32],
    stride: usize,
    /// Disjoint areas, inside the buffer, whose pixels all have one colour
    /// but have not been written yet.
    pieces: [Piece; MAX_PIECES],
    len: usize,
}

fn area_of(rect: Rect) -> u64 {
    u64::from(rect.width) * u64::from(rect.height)
}

impl<'a> Pixels<'a> {
    pub(crate) fn new(buffer: &'a mut [u32], width: u32) -> Self {
        let none = Piece {
            rect: Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
            color: 0,
        };
        Self {
            buffer,
            stride: width as usize,
            pieces: [none; MAX_PIECES],
            len: 0,
        }
    }

    /// The whole buffer, of which the caller may read and write `area`.
    #[inline]
    pub(crate) fn area(&mut self, area: Rect) -> &mut [u32] {
        if self.len > 0 {
            self.settle(area);
        }
        self.buffer
    }

    /// Writes out every pending piece.
    pub(crate) fn finish(&mut self) {
        for index in 0..self.len {
            self.write(self.pieces[index]);
        }
        self.len = 0;
    }

    /// Makes `rect`, which is inside the buffer and apart from any pending
    /// piece, one `color`.
    pub(crate) fn set(&mut self, rect: Rect, color: u32) {
        self.push(Piece { rect, color });
    }

    /// Blends `color` over what is pending in `rect` without writing it.
    /// Returns the other parts of `rect`, for the caller to blend over.
    pub(crate) fn blend_pending(&mut self, rect: Rect, color: u32) -> Parts {
        let mut parts = Parts::one(rect);
        if self.len == 0 {
            return parts;
        }
        let fits = area_of(rect) >= MIN_LAYER
            && self.pieces[..self.len]
                .iter()
                .filter(|piece| piece.rect.intersect(rect).is_some())
                .all(|piece| parts.cut(piece.rect));
        if !fits {
            self.settle(rect);
            return Parts::one(rect);
        }
        self.split(rect, |pixels, inside| {
            pixels.push(Piece {
                rect: inside.rect,
                color: over(color, inside.color),
            });
        });
        parts
    }

    /// Forgets what is pending in `rect`, if that is all of it: the caller
    /// then gives every pixel of it a value. Returns its colour if it has
    /// just one, otherwise `None` with nothing forgotten.
    pub(crate) fn take_pending(&mut self, rect: Rect) -> Option<u32> {
        if !self.is_pending(rect) {
            return None;
        }
        let mut colors = self.pieces[..self.len]
            .iter()
            .filter(|piece| piece.rect.intersect(rect).is_some())
            .map(|piece| piece.color);
        let color = colors.next()?;
        if colors.any(|other| other != color) {
            return None;
        }
        self.split(rect, |_, _| {});
        Some(color)
    }

    /// Writes out what is pending in `outer` but outside `inner`.
    pub(crate) fn settle_ring(&mut self, outer: Rect, inner: Rect) {
        self.split(outer, |pixels, piece| {
            for rect in piece.rect.around(inner) {
                pixels.write(Piece { rect, ..piece });
            }
            if let Some(rect) = piece.rect.intersect(inner) {
                pixels.push(Piece { rect, ..piece });
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn is_deferred(&self) -> bool {
        self.len > 0
    }

    /// Whether all of `rect` is pending and it is large enough to keep so.
    fn is_pending(&self, rect: Rect) -> bool {
        let covered: u64 = self.pieces[..self.len]
            .iter()
            .filter_map(|piece| piece.rect.intersect(rect))
            .map(area_of)
            .sum();
        covered == area_of(rect) && covered >= MIN_LAYER
    }

    /// Cuts `rect` out of every pending piece it touches and hands the parts
    /// inside it to `inside`, which may add pieces in their place.
    fn split(&mut self, rect: Rect, mut inside: impl FnMut(&mut Self, Piece)) {
        let (before, len) = (self.pieces, self.len);
        self.len = 0;
        for &piece in &before[..len] {
            let Some(shared) = piece.rect.intersect(rect) else {
                self.push(piece);
                continue;
            };
            for rect in piece.rect.around(rect) {
                self.push(Piece { rect, ..piece });
            }
            inside(
                self,
                Piece {
                    rect: shared,
                    ..piece
                },
            );
        }
    }

    /// Writes out the rows of the pieces that `area` touches.
    fn settle(&mut self, area: Rect) {
        if !self.pieces[..self.len]
            .iter()
            .any(|piece| piece.rect.intersect(area).is_some())
        {
            return;
        }
        let top = area.y.max(0) / BAND_ROWS * BAND_ROWS;
        let bottom = i64::from(area.y) + i64::from(area.height);
        let rows = (bottom - i64::from(top)).max(0) as u64;
        let height = rows.next_multiple_of(BAND_ROWS as u64) as u32;
        let (before, len) = (self.pieces, self.len);
        self.len = 0;
        for &piece in &before[..len] {
            if piece.rect.intersect(area).is_none() {
                self.push(piece);
                continue;
            }
            let band = Rect {
                y: top,
                height,
                ..piece.rect
            };
            for rect in piece.rect.around(band) {
                self.push(Piece { rect, ..piece });
            }
            if let Some(rect) = piece.rect.intersect(band) {
                self.write(Piece { rect, ..piece });
            }
        }
    }

    /// Remembers `piece`, or writes out the smallest when there are too many.
    fn push(&mut self, mut piece: Piece) {
        if area_of(piece.rect) == 0 {
            return;
        }
        if self.len < MAX_PIECES {
            self.pieces[self.len] = piece;
            self.len += 1;
            return;
        }
        if let Some(smallest) = self
            .pieces
            .iter_mut()
            .min_by_key(|kept| area_of(kept.rect))
            .filter(|kept| area_of(kept.rect) < area_of(piece.rect))
        {
            std::mem::swap(smallest, &mut piece);
        }
        self.write(piece);
    }

    fn write(&mut self, piece: Piece) {
        let rect = piece.rect;
        if area_of(rect) == 0 {
            return;
        }
        for y in rect.y as usize..rect.y as usize + rect.height as usize {
            let start = y * self.stride + rect.x as usize;
            self.buffer[start..start + rect.width as usize].fill(piece.color);
        }
    }
}
