//! Logical and physical geometry primitives, whole/quarter DPI scaling, and
//! bounded damage rectangle tracking.

/// Logical-to-physical scale factor in 120ths, as `wp_fractional_scale_v1`
/// sends it. Crystal itself picks whole and quarter steps (`100%`, `125%`,
/// `150%`, `175%`, `200%`, ..., `300%`) to keep glyph and icon caches
/// compact (`plan/design.md`); a compositor's other steps (`1.2`)
/// are kept exact, so the buffer is never resampled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scale {
    n120: u16,
}

impl Default for Scale {
    fn default() -> Self {
        Self::ONE
    }
}

impl Scale {
    pub const ONE: Self = Self { n120: 120 };
    pub const ONE_25: Self = Self { n120: 150 };
    pub const ONE_5: Self = Self { n120: 180 };
    pub const ONE_75: Self = Self { n120: 210 };
    pub const TWO: Self = Self { n120: 240 };
    pub const THREE: Self = Self { n120: 360 };

    /// Constructs a scale from a `wp_fractional_scale_v1` numerator
    /// (`120` = 1.0×, `144` = 1.2×, `150` = 1.25×), exactly (`>= 1.0`,
    /// at most 16×).
    pub fn from_scale_120(scale_120: u32) -> Self {
        Self {
            n120: scale_120.clamp(120, 16 * 120) as u16,
        }
    }

    /// This scale as a `wp_fractional_scale_v1` numerator (`120` = 1.0×).
    #[inline]
    pub const fn to_scale_120(self) -> u32 {
        self.n120 as u32
    }

    /// Constructs an integer scale factor (`1` => `100%`, `2` => `200%`, etc.).
    pub const fn from_integer(scale: u32) -> Self {
        let clamped = if scale < 1 {
            1
        } else if scale > 16 {
            16
        } else {
            scale
        };
        Self {
            n120: (clamped * 120) as u16,
        }
    }

    /// Snaps an arbitrary floating-point scale to the nearest quarter step
    /// (`>= 1.0`): the steps Crystal itself chooses.
    pub fn from_f32(factor: f32) -> Self {
        if !factor.is_finite() || factor <= 1.0 {
            return Self::ONE;
        }
        let q = (factor * 4.0).round().clamp(4.0, 64.0) as u16;
        Self { n120: q * 30 }
    }

    /// Whether this is a whole scale (`wl_surface.set_buffer_scale` can
    /// express it).
    #[inline]
    pub const fn integer(self) -> Option<u32> {
        if self.n120.is_multiple_of(120) {
            Some(self.n120 as u32 / 120)
        } else {
            None
        }
    }

    #[inline]
    pub fn factor(self) -> f32 {
        f32::from(self.n120) / 120.0
    }

    /// A whole number of physical pixels as a logical distance.
    #[inline]
    pub(crate) fn to_logical_shift(self, (x, y): (i32, i32)) -> (f32, f32) {
        (x as f32 / self.factor(), y as f32 / self.factor())
    }

    #[inline]
    pub fn to_physical_f32(self, logical: f32) -> f32 {
        logical * self.factor()
    }

    #[inline]
    pub fn to_physical_i32(self, logical: f32) -> i32 {
        round_steady(logical * self.factor())
    }

    #[inline]
    pub fn to_physical_u32(self, logical: f32) -> u32 {
        (logical * self.factor()).round().max(0.0) as u32
    }

    #[inline]
    pub fn to_physical_ceil_u32(self, logical: f32) -> u32 {
        (logical * self.factor()).ceil().max(0.0) as u32
    }

    /// Converts a logical rectangle to pixel-aligned physical coordinates using
    /// edge rounding (`round(x*s)` to `round((x+w)*s)`), so adjacent widgets
    /// never leave 1px seams or overlaps at fractional quarter scales like 1.25x.
    pub fn to_physical_rect(self, rect: Rect) -> crystal_renderer::Rect {
        let s = self.factor();
        let x0 = round_steady(rect.x * s);
        let y0 = round_steady(rect.y * s);
        let x1 = round_steady((rect.x + rect.width.max(0.0)) * s);
        let y1 = round_steady((rect.y + rect.height.max(0.0)) * s);
        crystal_renderer::Rect {
            x: x0,
            y: y0,
            width: x1.saturating_sub(x0).max(0) as u32,
            height: y1.saturating_sub(y0).max(0) as u32,
        }
    }

    #[inline]
    pub fn to_logical_f32(self, physical: f32) -> f32 {
        physical / self.factor()
    }

    #[cfg(test)]
    #[inline]
    pub fn to_logical_point(self, px: f32, py: f32) -> Point {
        let inv = 1.0 / self.factor();
        Point::new(px * inv, py * inv)
    }
}

/// 2D point in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn distance_to(self, other: Self) -> f32 {
        (self.x - other.x).hypot(self.y - other.y)
    }

    pub fn offset(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
        }
    }
}

/// 2D size in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub width: f32,
    pub height: f32,
}

impl Size {
    pub const ZERO: Self = Self {
        width: 0.0,
        height: 0.0,
    };

    pub const fn new(width: f32, height: f32) -> Self {
        Self { width, height }
    }

    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    pub fn clamp(self, min: Self, max: Self) -> Self {
        Self {
            width: self.width.clamp(min.width, max.width.max(min.width)),
            height: self.height.clamp(min.height, max.height.max(min.height)),
        }
    }
}

/// Edge padding/margin insets in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Insets {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Insets {
    pub const ZERO: Self = Self {
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
        left: 0.0,
    };

    pub const fn all(value: f32) -> Self {
        Self {
            top: value,
            right: value,
            bottom: value,
            left: value,
        }
    }

    pub const fn xy(horizontal: f32, vertical: f32) -> Self {
        Self {
            top: vertical,
            right: horizontal,
            bottom: vertical,
            left: horizontal,
        }
    }

    pub const fn new(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
        }
    }

    pub fn horizontal(self) -> f32 {
        self.left + self.right
    }

    pub fn vertical(self) -> f32 {
        self.top + self.bottom
    }
}

/// Rectangle in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Rounds to the nearest integer the same way after moving by whole pixels,
/// also past zero. The limit is a little under one half: many coordinates
/// lie on halves and quarters, and there the error of a sum would decide.
#[inline]
fn round_steady(value: f32) -> i32 {
    (value + (0.5 + 1.0 / 240.0)).floor() as i32
}

impl Rect {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        width: 0.0,
        height: 0.0,
    };

    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(self) -> f32 {
        self.x + self.width
    }

    pub fn bottom(self) -> f32 {
        self.y + self.height
    }

    pub fn origin(self) -> Point {
        Point::new(self.x, self.y)
    }

    pub fn size(self) -> Size {
        Size::new(self.width, self.height)
    }

    pub fn center(self) -> Point {
        Point::new(self.x + self.width * 0.5, self.y + self.height * 0.5)
    }

    pub fn is_empty(self) -> bool {
        self.width <= 0.0 || self.height <= 0.0
    }

    pub fn contains(self, point: Point) -> bool {
        !self.is_empty()
            && point.x >= self.x
            && point.y >= self.y
            && point.x < self.x + self.width
            && point.y < self.y + self.height
    }

    pub fn inset(self, insets: Insets) -> Self {
        Self {
            x: self.x + insets.left,
            y: self.y + insets.top,
            width: (self.width - insets.horizontal()).max(0.0),
            height: (self.height - insets.vertical()).max(0.0),
        }
    }

    pub fn outset(self, amount: f32) -> Self {
        Self {
            x: self.x - amount,
            y: self.y - amount,
            width: (self.width + amount * 2.0).max(0.0),
            height: (self.height + amount * 2.0).max(0.0),
        }
    }

    pub fn translate(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            ..self
        }
    }

    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        (x1 > x0 && y1 > y0).then_some(Self {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    pub fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let x0 = self.x.min(other.x);
        let y0 = self.y.min(other.y);
        let x1 = self.right().max(other.right());
        let y1 = self.bottom().max(other.bottom());
        Self {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        }
    }
}

/// Per-corner border radii in logical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Radii {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

impl Radii {
    pub const ZERO: Self = Self {
        top_left: 0.0,
        top_right: 0.0,
        bottom_right: 0.0,
        bottom_left: 0.0,
    };

    pub const fn new(top_left: f32, top_right: f32, bottom_right: f32, bottom_left: f32) -> Self {
        Self {
            top_left,
            top_right,
            bottom_right,
            bottom_left,
        }
    }

    pub const fn uniform(radius: f32) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    pub const fn top(radius: f32) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: 0.0,
            bottom_left: 0.0,
        }
    }

    pub const fn bottom(radius: f32) -> Self {
        Self {
            top_left: 0.0,
            top_right: 0.0,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    pub fn to_physical(self, scale: Scale) -> crystal_renderer::CornerRadii {
        let s = scale.factor();
        crystal_renderer::CornerRadii::new(
            (self.top_left * s).max(0.0),
            (self.top_right * s).max(0.0),
            (self.bottom_right * s).max(0.0),
            (self.bottom_left * s).max(0.0),
        )
    }

    pub fn max_radius(self) -> f32 {
        self.top_left
            .max(self.top_right)
            .max(self.bottom_right)
            .max(self.bottom_left)
    }
}

/// Layout size constraints in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Constraints {
    pub min: Size,
    pub max: Size,
}

impl Default for Constraints {
    fn default() -> Self {
        Self::unbounded()
    }
}

impl Constraints {
    pub const fn new(min: Size, max: Size) -> Self {
        Self { min, max }
    }

    pub const fn tight(size: Size) -> Self {
        Self {
            min: size,
            max: size,
        }
    }

    pub const fn loose(size: Size) -> Self {
        Self {
            min: Size::ZERO,
            max: size,
        }
    }

    pub const fn unbounded() -> Self {
        Self {
            min: Size::ZERO,
            max: Size::new(f32::INFINITY, f32::INFINITY),
        }
    }

    pub fn constrain(self, size: Size) -> Size {
        Size {
            width: size
                .width
                .clamp(self.min.width, self.max.width.max(self.min.width)),
            height: size
                .height
                .clamp(self.min.height, self.max.height.max(self.min.height)),
        }
    }

    pub fn deflate(self, insets: Insets) -> Self {
        let dw = insets.horizontal();
        let dh = insets.vertical();
        let max_w = if self.max.width.is_finite() {
            (self.max.width - dw).max(0.0)
        } else {
            f32::INFINITY
        };
        let max_h = if self.max.height.is_finite() {
            (self.max.height - dh).max(0.0)
        } else {
            f32::INFINITY
        };
        Self {
            min: Size::new(
                (self.min.width - dw).max(0.0).min(max_w),
                (self.min.height - dh).max(0.0).min(max_h),
            ),
            max: Size::new(max_w, max_h),
        }
    }
}

/// Maximum rectangles stored in a [`DamageList`] before collapsing into a union.
pub const MAX_DAMAGE_RECTS: usize = 16;

/// Physical-pixel damage of one surface, merged like the compositor's
/// ([`crystal_renderer::DamageList`]) and bounded at [`MAX_DAMAGE_RECTS`].
pub type DamageList = crystal_renderer::DamageList<MAX_DAMAGE_RECTS>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_snaps_to_whole_and_quarter_steps_and_aligns_adjacent_edges() {
        assert_eq!(Scale::from_f32(0.5), Scale::ONE);
        assert_eq!(Scale::from_f32(1.24), Scale::ONE_25);
        assert_eq!(Scale::from_f32(1.52), Scale::ONE_5);
        assert_eq!(Scale::from_f32(2.0), Scale::TWO);
        assert_eq!(Scale::from_f32(3.0), Scale::THREE);
        assert!((Scale::ONE_25.factor() - 1.25).abs() < 1e-6);

        // Adjacent logical rects at 1.25x share the exact same physical boundary.
        let left = Scale::ONE_25.to_physical_rect(Rect::new(0.0, 0.0, 10.0, 20.0));
        let right = Scale::ONE_25.to_physical_rect(Rect::new(10.0, 0.0, 10.0, 20.0));
        assert_eq!(left.x + left.width as i32, right.x);
        assert_eq!(left.width + right.width, 25);

        let pt = Scale::THREE.to_logical_point(300.0, 150.0);
        assert_eq!(pt, Point::new(100.0, 50.0));

        for (scale_120, expected) in [
            (120, Scale::ONE),
            (150, Scale::ONE_25),
            (180, Scale::ONE_5),
            (210, Scale::ONE_75),
            (240, Scale::TWO),
            (360, Scale::THREE),
        ] {
            assert_eq!(Scale::from_scale_120(scale_120), expected);
            assert_eq!(expected.to_scale_120(), scale_120);
        }
        // Other compositor steps are kept exactly, not snapped to 1.25.
        let odd = Scale::from_scale_120(144);
        assert_eq!(odd.to_scale_120(), 144);
        assert!((odd.factor() - 1.2).abs() < 1e-6);
        assert_eq!(odd.integer(), None);
        assert_eq!(Scale::TWO.integer(), Some(2));
        assert_eq!(Scale::from_f32(1.2), Scale::ONE_25);
    }

    #[test]
    fn rect_and_constraints_operations_behave_accurately() {
        let r = Rect::new(10.0, 20.0, 100.0, 50.0);
        assert!(r.contains(Point::new(10.0, 20.0)));
        assert!(!r.contains(Point::new(110.0, 20.0)));
        let inset = r.inset(Insets::xy(10.0, 5.0));
        assert_eq!(inset, Rect::new(20.0, 25.0, 80.0, 40.0));
        let outset = inset.outset(5.0);
        assert_eq!(outset, Rect::new(15.0, 20.0, 90.0, 50.0));

        let c = Constraints::new(Size::new(20.0, 10.0), Size::new(200.0, 100.0))
            .deflate(Insets::all(10.0));
        assert_eq!(c.min, Size::new(0.0, 0.0));
        assert_eq!(c.max, Size::new(180.0, 80.0));
        assert_eq!(c.constrain(Size::new(500.0, 5.0)), Size::new(180.0, 5.0));
    }
}
