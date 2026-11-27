//! Logical and physical geometry primitives, whole/quarter DPI scaling, and
//! bounded damage rectangle tracking.

/// Logical-to-physical scale factor restricted to whole and quarter steps
/// (`100%`, `125%`, `150%`, `175%`, `200%`, ..., `300%`), keeping glyph and
/// icon caches compact and reusable (`plan/ui_design_spec.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scale {
    quarters: u16,
}

impl Default for Scale {
    fn default() -> Self {
        Self::ONE
    }
}

impl Scale {
    pub const ONE: Self = Self { quarters: 4 };
    pub const ONE_25: Self = Self { quarters: 5 };
    pub const ONE_5: Self = Self { quarters: 6 };
    pub const ONE_75: Self = Self { quarters: 7 };
    pub const TWO: Self = Self { quarters: 8 };
    pub const THREE: Self = Self { quarters: 12 };

    /// Constructs a scale from a `wp_fractional_scale_v1` numerator
    /// (`120` = 1.0×, `150` = 1.25×, `180` = 1.5×, `210` = 1.75×, `240` = 2.0×),
    /// snapping to the nearest quarter step (`>= 1.0`).
    pub fn from_scale_120(scale_120: u32) -> Self {
        Self::from_f32(scale_120 as f32 / 120.0)
    }

    /// Encodes this quarter-step scale as a `wp_fractional_scale_v1` numerator
    /// (`120` = 1.0×). Every quarter step maps to an exact multiple of 30.
    #[inline]
    pub const fn to_scale_120(self) -> u32 {
        (self.quarters as u32) * 30
    }

    /// Constructs a scale from quarter increments (`quarters >= 4`).
    pub const fn from_quarters(quarters: u16) -> Self {
        let clamped = if quarters < 4 { 4 } else { quarters };
        Self { quarters: clamped }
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
            quarters: (clamped * 4) as u16,
        }
    }

    /// Snaps an arbitrary floating-point scale to the nearest quarter step
    /// (`>= 1.0`).
    pub fn from_f32(factor: f32) -> Self {
        if !factor.is_finite() || factor <= 1.0 {
            return Self::ONE;
        }
        let q = (factor * 4.0).round().clamp(4.0, 64.0) as u16;
        Self { quarters: q }
    }

    #[inline]
    pub const fn quarters(self) -> u16 {
        self.quarters
    }

    #[inline]
    pub fn factor(self) -> f32 {
        f32::from(self.quarters) * 0.25
    }

    #[inline]
    pub fn to_physical_f32(self, logical: f32) -> f32 {
        logical * self.factor()
    }

    #[inline]
    pub fn to_physical_i32(self, logical: f32) -> i32 {
        (logical * self.factor()).round() as i32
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
        let x0 = (rect.x * s).round() as i32;
        let y0 = (rect.y * s).round() as i32;
        let x1 = ((rect.x + rect.width.max(0.0)) * s).round() as i32;
        let y1 = ((rect.y + rect.height.max(0.0)) * s).round() as i32;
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

    pub const fn from_origin_size(origin: Point, size: Size) -> Self {
        Self {
            x: origin.x,
            y: origin.y,
            width: size.width,
            height: size.height,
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

    pub fn with_min(self, min: Size) -> Self {
        Self {
            min: Size::new(
                min.width.max(self.min.width).min(self.max.width),
                min.height.max(self.min.height).min(self.max.height),
            ),
            max: self.max,
        }
    }

    pub fn with_max(self, max: Size) -> Self {
        let mw = max.width.min(self.max.width);
        let mh = max.height.min(self.max.height);
        Self {
            min: Size::new(self.min.width.min(mw), self.min.height.min(mh)),
            max: Size::new(mw, mh),
        }
    }
}

/// Maximum rectangles stored in a [`DamageList`] before collapsing into a union.
pub const MAX_DAMAGE_RECTS: usize = 16;

/// Bounded list of physical-pixel damage rectangles with automatic coalescing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DamageList {
    rects: Vec<crystal_renderer::Rect>,
}

impl DamageList {
    pub fn new() -> Self {
        Self { rects: Vec::new() }
    }

    pub fn clear(&mut self) {
        self.rects.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.rects.is_empty()
    }

    pub fn as_slice(&self) -> &[crystal_renderer::Rect] {
        &self.rects
    }

    pub fn push(&mut self, rect: crystal_renderer::Rect) {
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        let mut merged = rect;
        let mut i = 0;
        while i < self.rects.len() {
            if rects_touch_or_intersect(merged, self.rects[i]) {
                merged = rect_union(merged, self.rects[i]);
                self.rects.swap_remove(i);
                i = 0;
            } else {
                i += 1;
            }
        }
        if self.rects.len() >= MAX_DAMAGE_RECTS {
            let mut total = merged;
            for existing in &self.rects {
                total = rect_union(total, *existing);
            }
            self.rects.clear();
            self.rects.push(total);
        } else {
            self.rects.push(merged);
        }
    }

    pub fn extend(&mut self, rects: impl IntoIterator<Item = crystal_renderer::Rect>) {
        for rect in rects {
            self.push(rect);
        }
    }

    pub fn clip_to(&mut self, bounds: crystal_renderer::Rect) {
        let mut i = 0;
        while i < self.rects.len() {
            if let Some(clipped) = self.rects[i].intersect(bounds) {
                self.rects[i] = clipped;
                i += 1;
            } else {
                self.rects.swap_remove(i);
            }
        }
    }
}

fn rects_touch_or_intersect(a: crystal_renderer::Rect, b: crystal_renderer::Rect) -> bool {
    let ax1 = i64::from(a.x) + i64::from(a.width);
    let ay1 = i64::from(a.y) + i64::from(a.height);
    let bx1 = i64::from(b.x) + i64::from(b.width);
    let by1 = i64::from(b.y) + i64::from(b.height);
    i64::from(a.x) <= bx1 && ax1 >= i64::from(b.x) && i64::from(a.y) <= by1 && ay1 >= i64::from(b.y)
}

fn rect_union(a: crystal_renderer::Rect, b: crystal_renderer::Rect) -> crystal_renderer::Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (i64::from(a.x) + i64::from(a.width)).max(i64::from(b.x) + i64::from(b.width));
    let y1 = (i64::from(a.y) + i64::from(a.height)).max(i64::from(b.y) + i64::from(b.height));
    crystal_renderer::Rect {
        x: x0,
        y: y0,
        width: (x1 - i64::from(x0)).max(0) as u32,
        height: (y1 - i64::from(y0)).max(0) as u32,
    }
}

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

    #[test]
    fn damage_list_coalesces_touching_and_bounds_at_cap() {
        let mut dmg = DamageList::new();
        dmg.push(crystal_renderer::Rect {
            x: 0,
            y: 0,
            width: 0,
            height: 10,
        });
        assert!(dmg.is_empty());

        dmg.push(crystal_renderer::Rect {
            x: 10,
            y: 10,
            width: 20,
            height: 20,
        });
        dmg.push(crystal_renderer::Rect {
            x: 30,
            y: 10,
            width: 15,
            height: 20,
        });
        assert_eq!(dmg.as_slice().len(), 1);
        assert_eq!(
            dmg.as_slice()[0],
            crystal_renderer::Rect {
                x: 10,
                y: 10,
                width: 35,
                height: 20,
            }
        );

        // Push MAX_DAMAGE_RECTS + 1 disjoint rects; collapses to 1 union rect.
        dmg.clear();
        for i in 0..=MAX_DAMAGE_RECTS as i32 {
            dmg.push(crystal_renderer::Rect {
                x: i * 10,
                y: 0,
                width: 4,
                height: 4,
            });
        }
        assert!(dmg.as_slice().len() <= MAX_DAMAGE_RECTS);
        assert_eq!(dmg.as_slice().len(), 1);
        assert_eq!(
            dmg.as_slice()[0],
            crystal_renderer::Rect {
                x: 0,
                y: 0,
                width: MAX_DAMAGE_RECTS as u32 * 10 + 4,
                height: 4,
            }
        );
    }
}
