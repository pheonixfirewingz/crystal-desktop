//! A scrolled frame told as the last one with a part of it moved.

use crate::Rect;

/// Rectangles drawn anew in one [`ScrolledPixels`].
pub const MAX_SCROLLED_PIECES: usize = 32;

/// How a frame differs from the one before it: the content of `area` moved
/// by `by`, clipped to the area, and `changed` was drawn on top. Everything
/// else is the same (`crystal_scroll_v1.scrolled`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrolledPixels {
    pub area: Rect,
    pub by: (i32, i32),
    pub changed: Vec<Rect>,
    /// Where in the buffer's pool, in bytes, the pixels of the narrow
    /// changed rectangles ([`Self::narrow`]) lie as well, one after the
    /// other: a tall column is otherwise a read for every row.
    pub packed: Option<u32>,
}

const NOTHING: Rect = Rect {
    x: 0,
    y: 0,
    width: 0,
    height: 0,
};

impl ScrolledPixels {
    /// Coordinates past any buffer a compositor takes.
    const MAX_COORDINATE: i32 = 1 << 16;
    const RECT_BYTES: usize = 16;

    /// The area, the distance, the packed pixels' place (-1: none), and the
    /// changed rectangles as native-endian 32-bit integers.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let rect = |r: Rect| [r.x, r.y, r.width as i32, r.height as i32];
        rect(self.area)
            .into_iter()
            .chain([self.by.0, self.by.1])
            .chain([self.packed.map_or(-1, |at| at as i32)])
            .chain(self.changed.iter().copied().flat_map(rect))
            .flat_map(i32::to_ne_bytes)
            .collect()
    }

    /// Reads what [`Self::encode`] wrote; `None` if a rectangle is empty or
    /// has a coordinate no buffer has, or there are too many.
    #[must_use]
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (area, rest) = bytes.split_at_checked(Self::RECT_BYTES)?;
        let (by, rest) = rest.split_at_checked(8)?;
        let (packed, changed) = rest.split_at_checked(4)?;
        let packed = i32::from_ne_bytes(packed.try_into().ok()?);
        if !changed.len().is_multiple_of(Self::RECT_BYTES)
            || changed.len() / Self::RECT_BYTES > MAX_SCROLLED_PIECES
        {
            return None;
        }
        let int = |bytes: &[u8], index: usize| {
            let value = bytes.get(index * 4..index * 4 + 4)?.try_into().ok()?;
            let value = i32::from_ne_bytes(value);
            (value.abs_diff(0) <= Self::MAX_COORDINATE as u32).then_some(value)
        };
        let rect = |bytes: &[u8]| {
            let (x, y) = (int(bytes, 0)?, int(bytes, 1)?);
            let (width, height) = (int(bytes, 2)?, int(bytes, 3)?);
            (x >= 0 && y >= 0 && width > 0 && height > 0).then_some(Rect {
                x,
                y,
                width: width as u32,
                height: height as u32,
            })
        };
        Some(Self {
            area: rect(area)?,
            by: (int(by, 0)?, int(by, 1)?),
            changed: changed
                .chunks_exact(Self::RECT_BYTES)
                .map(rect)
                .collect::<Option<_>>()?,
            packed: u32::try_from(packed).ok(),
        })
    }

    /// The same in a buffer cropped to `size` pixels at `origin`, unless the
    /// moved area reaches out of the crop.
    #[must_use]
    pub fn within(&self, origin: (u32, u32), size: (u32, u32)) -> Option<Self> {
        let full = Rect {
            x: 0,
            y: 0,
            width: size.0,
            height: size.1,
        };
        let local = |r: Rect| Rect {
            x: r.x.saturating_sub_unsigned(origin.0),
            y: r.y.saturating_sub_unsigned(origin.1),
            ..r
        };
        let area = local(self.area);
        (area.intersect(full) == Some(area)).then(|| Self {
            area,
            by: self.by,
            changed: self
                .changed
                .iter()
                .filter_map(|&rect| local(rect).intersect(full))
                .collect(),
            packed: self.packed.filter(|_| {
                let inside = |rect: Rect| rect.intersect(full) == Some(rect);
                self.changed.iter().all(|&rect| inside(local(rect)))
            }),
        })
    }

    /// Puts the narrow changed rectangles first.
    pub fn narrow_first(&mut self, buffer_width: u32) {
        self.changed
            .sort_by_key(|rect| !Self::is_narrow(rect, buffer_width));
    }

    /// The narrow changed rectangles, which come first, in a buffer of this
    /// width.
    #[must_use]
    pub fn narrow(&self, buffer_width: u32) -> &[Rect] {
        let count = self
            .changed
            .iter()
            .take_while(|rect| Self::is_narrow(rect, buffer_width))
            .count();
        &self.changed[..count]
    }

    fn is_narrow(rect: &Rect, buffer_width: u32) -> bool {
        rect.width < buffer_width / 4
    }

    /// Where the pixels that stay in the area end up.
    #[must_use]
    pub fn target(&self) -> Option<Rect> {
        self.area.intersect(Rect {
            x: self.area.x.saturating_add(self.by.0),
            y: self.area.y.saturating_add(self.by.1),
            ..self.area
        })
    }

    /// Moves the content in `pixels`, rows of `stride`.
    pub fn move_in(&self, pixels: &mut [u32], stride: usize) {
        self.rows(stride, |from, to| {
            let start = from.start;
            debug_assert_eq!(from.len(), to.len());
            pixels.copy_within(start..from.end, to.start);
        });
    }

    /// Copies the content from the last frame, `from`, to where it moved in
    /// `to`; both have rows of `stride`.
    pub fn copy(&self, from: &[u32], to: &mut [u32], stride: usize) {
        self.rows(stride, |source, target| {
            to[target].copy_from_slice(&from[source]);
        });
    }

    /// The parts of the area the move leaves as they were, some empty: all
    /// of it when it moved out of sight.
    #[must_use]
    pub fn uncovered(&self) -> [Rect; 4] {
        self.target()
            .map_or([self.area, NOTHING, NOTHING, NOTHING], |target| {
                self.area.around(target)
            })
    }

    /// Calls `copy` with the source and target of every row that moves,
    /// never with a target that is still to be a source.
    fn rows(
        &self,
        stride: usize,
        mut copy: impl FnMut(std::ops::Range<usize>, std::ops::Range<usize>),
    ) {
        let Some(to) = self.target() else {
            return;
        };
        let (dx, dy) = self.by;
        if (dx, dy) == (0, 0) {
            return;
        }
        let width = to.width as usize;
        let mut row = |y: i32| {
            let from = (y - dy) as usize * stride + (to.x - dx) as usize;
            let start = y as usize * stride + to.x as usize;
            copy(from..from + width, start..start + width);
        };
        let rows = to.y..to.y + to.height as i32;
        if dy > 0 {
            rows.rev().for_each(&mut row);
        } else {
            rows.for_each(&mut row);
        }
    }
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
    fn moving_in_place_and_copying_agree() {
        let stride = 20;
        let old: Vec<u32> = (0..20 * 16).collect();
        for by in [(0, 3), (0, -3), (4, 0), (-4, 0), (2, -5), (-1, 1), (0, 40)] {
            let scrolled = ScrolledPixels {
                area: rect(2, 1, 15, 12),
                by,
                changed: Vec::new(),
                packed: None,
            };
            let mut expected = old.clone();
            for y in 1..13 {
                for x in 2..17 {
                    let (fx, fy) = (x - by.0, y - by.1);
                    if (2..17).contains(&fx) && (1..13).contains(&fy) {
                        expected[(y * 20 + x) as usize] = old[(fy * 20 + fx) as usize];
                    }
                }
            }
            let mut moved = old.clone();
            scrolled.move_in(&mut moved, stride);
            assert_eq!(moved, expected, "{by:?}");
            let mut copied = old.clone();
            scrolled.copy(&old, &mut copied, stride);
            assert_eq!(copied, expected, "{by:?}");
        }
    }

    #[test]
    fn the_wire_form_round_trips_and_is_validated() {
        let scrolled = ScrolledPixels {
            area: rect(4, 8, 100, 200),
            by: (0, -24),
            changed: vec![rect(4, 184, 100, 24), rect(98, 8, 6, 200)],
            packed: Some(4096),
        };
        let bytes = scrolled.encode();
        assert_eq!(ScrolledPixels::decode(&bytes), Some(scrolled.clone()));
        assert_eq!(ScrolledPixels::decode(&bytes[..bytes.len() - 4]), None);
        assert_eq!(ScrolledPixels::decode(&[]), None);
        let with = |change: &dyn Fn(&mut ScrolledPixels)| {
            let mut scrolled = scrolled.clone();
            change(&mut scrolled);
            ScrolledPixels::decode(&scrolled.encode())
        };
        assert_eq!(with(&|s| s.area.width = 0), None);
        assert_eq!(with(&|s| s.area.x = -1), None);
        assert_eq!(with(&|s| s.changed[0].height = u32::MAX), None);
        assert_eq!(with(&|s| s.by.1 = i32::MIN), None);
        assert_eq!(with(&|s| s.changed = vec![rect(0, 0, 1, 1); 33]), None);
        assert!(with(&|s| s.changed.clear()).is_some());
    }

    #[test]
    fn a_crop_moves_the_area_or_refuses_it() {
        let scrolled = ScrolledPixels {
            area: rect(10, 10, 50, 50),
            by: (0, 5),
            changed: vec![rect(0, 0, 200, 15), rect(150, 150, 9, 9)],
            packed: Some(0),
        };
        let cropped = scrolled.within((10, 5), (60, 60)).unwrap();
        assert_eq!(cropped.area, rect(0, 5, 50, 50));
        assert_eq!(cropped.changed, [rect(0, 0, 60, 10)]);
        assert_eq!(cropped.packed, None);
        assert_eq!(scrolled.within((11, 5), (60, 60)), None);
        assert_eq!(scrolled.within((0, 0), (59, 100)), None);
    }

    #[test]
    fn narrow_pieces_come_first() {
        let mut scrolled = ScrolledPixels {
            area: rect(0, 0, 100, 100),
            by: (0, 1),
            changed: vec![rect(0, 0, 100, 1), rect(90, 1, 10, 99), rect(0, 1, 24, 9)],
            packed: None,
        };
        scrolled.narrow_first(100);
        assert_eq!(
            scrolled.narrow(100),
            [rect(90, 1, 10, 99), rect(0, 1, 24, 9)]
        );
        assert_eq!(scrolled.changed[2], rect(0, 0, 100, 1));
    }
}
