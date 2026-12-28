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
}

#[cfg(test)]
mod tests {
    use super::*;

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
