//! Integer rectangles.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// The overlap of two rectangles. Edges are summed in 64 bits, since
    /// one side is often a client's (`set_window_geometry`, damage).
    #[must_use]
    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let far = |origin: i32, extent: u32| i64::from(origin) + i64::from(extent);
        let x1 = far(self.x, self.width).min(far(other.x, other.width));
        let y1 = far(self.y, self.height).min(far(other.y, other.height));
        (x1 > i64::from(x0) && y1 > i64::from(y0)).then(|| Self {
            x: x0,
            y: y0,
            width: (x1 - i64::from(x0)) as u32,
            height: (y1 - i64::from(y0)) as u32,
        })
    }

    /// The smallest rectangle holding both, its far edges clamped to `i32`.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let far = |origin: i32, extent: u32| i64::from(origin) + i64::from(extent);
        let x1 = far(self.x, self.width).max(far(other.x, other.width));
        let y1 = far(self.y, self.height).max(far(other.y, other.height));
        let extent =
            |near: i32, far: i64| (far - i64::from(near)).clamp(0, i64::from(u32::MAX)) as u32;
        Self {
            x: x0,
            y: y0,
            width: extent(x0, x1),
            height: extent(y0, y1),
        }
    }

    /// The parts of this rectangle outside `hole`: above, left, right, and
    /// below it, without overlaps. Some may be empty.
    #[must_use]
    pub fn around(self, hole: Self) -> [Self; 4] {
        let empty = Self {
            width: 0,
            height: 0,
            ..self
        };
        let Some(hole) = self.intersect(hole) else {
            return [self, empty, empty, empty];
        };
        let above = (hole.y - self.y) as u32;
        let left = (hole.x - self.x) as u32;
        let below = self.height - above - hole.height;
        let right = self.width - left - hole.width;
        [
            Self {
                height: above,
                ..self
            },
            Self {
                x: self.x,
                width: left,
                ..hole
            },
            Self {
                x: hole.x + hole.width as i32,
                width: right,
                ..hole
            },
            Self {
                y: hole.y + hole.height as i32,
                height: below,
                ..self
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_parts_around_a_hole_cover_the_rest_once() {
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let area = rect(2, 3, 9, 8);
        for hole in [
            rect(4, 5, 3, 2),
            rect(0, 0, 6, 20),
            rect(0, 0, 30, 30),
            rect(2, 3, 9, 1),
            rect(20, 20, 4, 4),
        ] {
            let parts = area.around(hole);
            for y in 0..30 {
                for x in 0..30 {
                    let at = rect(x, y, 1, 1);
                    let holds = |outer: Rect| usize::from(outer.intersect(at).is_some());
                    let expected = holds(area) * (1 - holds(hole));
                    let covered: usize = parts.iter().map(|&part| holds(part)).sum();
                    assert_eq!(covered, expected, "{hole:?} at {x},{y}");
                }
            }
        }
    }

    #[test]
    fn rect_intersection_survives_extreme_client_values() {
        let buffer = Rect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        };
        let far = Rect {
            x: 2_000_000_000,
            y: 2_000_000_000,
            width: 2_000_000_000,
            height: 2_000_000_000,
        };
        assert_eq!(far.intersect(buffer), None);
        let huge = Rect {
            x: -10,
            y: 20,
            width: u32::MAX,
            height: u32::MAX,
        };
        assert_eq!(
            huge.intersect(buffer),
            Some(Rect {
                x: 0,
                y: 20,
                width: 800,
                height: 580
            })
        );
    }
}
