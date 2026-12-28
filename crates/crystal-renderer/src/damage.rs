//! Damage rectangles, merged the one way the compositor and the apps share.

use crate::Rect;

/// A list of damage rectangles holding at most `CAP` of them.
///
/// A pushed rectangle merges with every rectangle it overlaps, or that it
/// continues exactly along a whole edge (their union adds no pixel). The
/// merged rectangle is again checked against the rest, so no two stored
/// rectangles overlap. Rectangles that only touch at a corner or along part
/// of an edge stay apart: merging them would draw pixels nobody damaged.
/// When a push would exceed `CAP`, everything collapses into one bounding
/// rectangle, which bounds memory and the per-rectangle work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DamageList<const CAP: usize> {
    rects: Vec<Rect>,
}

impl<const CAP: usize> Default for DamageList<CAP> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const CAP: usize> DamageList<CAP> {
    #[must_use]
    pub const fn new() -> Self {
        Self { rects: Vec::new() }
    }

    pub fn clear(&mut self) {
        self.rects.clear();
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    #[must_use]
    pub fn as_slice(&self) -> &[Rect] {
        &self.rects
    }

    #[must_use]
    pub fn into_vec(self) -> Vec<Rect> {
        self.rects
    }

    pub fn push(&mut self, rect: Rect) {
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        let mut merged = rect;
        let mut index = 0;
        while index < self.rects.len() {
            if mergeable(merged, self.rects[index]) {
                merged = merged.union(self.rects.remove(index));
                index = 0;
            } else {
                index += 1;
            }
        }
        if self.rects.len() >= CAP {
            let total = self.rects.drain(..).fold(merged, Rect::union);
            self.rects.push(total);
        } else {
            self.rects.push(merged);
        }
    }

    /// Keeps only the parts inside `bounds`.
    pub fn clip_to(&mut self, bounds: Rect) {
        self.rects.retain_mut(|rect| match rect.intersect(bounds) {
            Some(clipped) => {
                *rect = clipped;
                true
            }
            None => false,
        });
    }
}

impl<const CAP: usize> Extend<Rect> for DamageList<CAP> {
    fn extend<I: IntoIterator<Item = Rect>>(&mut self, rects: I) {
        for rect in rects {
            self.push(rect);
        }
    }
}

/// `a` and `b` overlap, or share a whole edge so their union is exactly
/// both of them.
fn mergeable(a: Rect, b: Rect) -> bool {
    if a.intersect(b).is_some() {
        return true;
    }
    let far = |origin: i32, extent: u32| i64::from(origin) + i64::from(extent);
    let same_columns = a.x == b.x && a.width == b.width;
    let same_rows = a.y == b.y && a.height == b.height;
    (same_columns && (far(a.y, a.height) == i64::from(b.y) || far(b.y, b.height) == i64::from(a.y)))
        || (same_rows
            && (far(a.x, a.width) == i64::from(b.x) || far(b.x, b.width) == i64::from(a.x)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn merges_overlaps_and_whole_edges_only() {
        let mut damage = DamageList::<16>::new();
        damage.push(rect(0, 0, 0, 10));
        assert!(damage.is_empty());

        // Sharing a whole edge: one rectangle, no extra pixel.
        damage.push(rect(10, 10, 20, 20));
        damage.push(rect(30, 10, 15, 20));
        assert_eq!(damage.as_slice(), &[rect(10, 10, 35, 20)]);

        // Touching at a corner or along part of an edge stays apart.
        damage.push(rect(45, 30, 5, 5));
        damage.push(rect(0, 30, 20, 4));
        assert_eq!(damage.as_slice().len(), 3);

        // An overlap merges, and the result merges again with what it now
        // overlaps.
        damage.push(rect(15, 25, 40, 8));
        assert_eq!(damage.as_slice(), &[rect(0, 10, 55, 25)]);

        damage.clip_to(rect(20, 0, 10, 12));
        assert_eq!(damage.as_slice(), &[rect(20, 10, 10, 2)]);
        damage.clip_to(rect(100, 100, 1, 1));
        assert!(damage.is_empty());
    }

    #[test]
    fn collapses_into_one_rectangle_past_the_cap() {
        const CAP: usize = 16;
        let mut damage = DamageList::<CAP>::new();
        for i in 0..=CAP as i32 {
            damage.push(rect(i * 10, 0, 4, 4));
        }
        assert_eq!(damage.as_slice(), &[rect(0, 0, CAP as u32 * 10 + 4, 4)]);
    }
}
