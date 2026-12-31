//! Anti-aliased coverage and distance for rounded rectangles.

use crate::{CornerRadii, Rect};

const COVERAGE_SAMPLES: [(f32, f32); 4] = [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)];

pub(crate) fn rounded_coverage(rect: Rect, radius: u32, x: i32, y: i32) -> u8 {
    let r = radius.min(rect.width / 2).min(rect.height / 2) as i32;
    if let Some(coverage) = trivial_coverage(rect, [r; 4], x, y) {
        return coverage;
    }
    let covered = COVERAGE_SAMPLES
        .iter()
        .filter(|(sample_x, sample_y)| {
            rounded_distance(rect, radius, x as f32 + sample_x, y as f32 + sample_y) <= 0.0
        })
        .count();
    ((covered * 255 + 2) / 4) as u8
}

/// Anti-aliased coverage of a rounded rectangle with per-corner radii,
/// prepared once per shape so the per-pixel cost is a few comparisons away
/// from the corners.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CornerMask {
    rect: Rect,
    radii: CornerRadii,
    pub(crate) corners: [i32; 4],
}

impl CornerMask {
    pub(crate) fn new(rect: Rect, radii: CornerRadii) -> Self {
        let radii = radii.clamp_to(rect.width as f32, rect.height as f32);
        let corners = [
            radii.top_left,
            radii.top_right,
            radii.bottom_right,
            radii.bottom_left,
        ]
        .map(|radius| radius.ceil() as i32);
        Self {
            rect,
            radii,
            corners,
        }
    }

    /// See [`full_span`].
    #[inline]
    pub(crate) fn full_span(&self, y: i32) -> (i32, i32) {
        full_span(self.rect, self.corners, y)
    }

    #[inline]
    pub(crate) fn coverage(&self, x: i32, y: i32) -> u8 {
        if let Some(coverage) = trivial_coverage(self.rect, self.corners, x, y) {
            return coverage;
        }
        let covered = COVERAGE_SAMPLES
            .iter()
            .filter(|(sample_x, sample_y)| {
                clamped_distance_corners(
                    self.rect,
                    self.radii,
                    x as f32 + sample_x,
                    y as f32 + sample_y,
                ) <= 0.0
            })
            .count();
        ((covered * 255 + 2) / 4) as u8
    }
}

/// Coverage of pixel `(x, y)` when it needs no sampling: 0 wholly outside
/// `rect`, 255 wholly inside it and clear of the corner squares
/// (`[top_left, top_right, bottom_right, bottom_left]`, whole pixels).
/// Only pixels in a corner square or on the boundary are sampled, so
/// large rounded areas cost one comparison per pixel.
#[inline]
pub(crate) fn trivial_coverage(rect: Rect, corners: [i32; 4], x: i32, y: i32) -> Option<u8> {
    let (x0, y0) = (i64::from(rect.x), i64::from(rect.y));
    let (x1, y1) = (x0 + i64::from(rect.width), y0 + i64::from(rect.height));
    let (x, y) = (i64::from(x), i64::from(y));
    if x >= x1 || y >= y1 || x < x0 || y < y0 {
        return Some(0);
    }
    let [tl, tr, br, bl] = corners.map(i64::from);
    let in_row_band = y >= y0 + tl.max(tr) && y < y1 - br.max(bl);
    let in_column_band = x >= x0 + tl.max(bl) && x < x1 - tr.max(br);
    (in_row_band || in_column_band).then_some(255)
}

/// The columns `[start, end)` of row `y` that [`trivial_coverage`] reports
/// as 255, so pixel loops can skip the coverage test there.
#[inline]
pub(crate) fn full_span(rect: Rect, corners: [i32; 4], y: i32) -> (i32, i32) {
    let (x0, y0) = (i64::from(rect.x), i64::from(rect.y));
    let (x1, y1) = (x0 + i64::from(rect.width), y0 + i64::from(rect.height));
    let y = i64::from(y);
    if y < y0 || y >= y1 {
        return (0, 0);
    }
    let [tl, tr, br, bl] = corners.map(i64::from);
    let clamp = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    if y >= y0 + tl.max(tr) && y < y1 - br.max(bl) {
        (clamp(x0), clamp(x1))
    } else {
        (clamp(x0 + tl.max(bl)), clamp(x1 - tr.max(br)))
    }
}

/// The per-axis terms of [`rounded_distance`] for one shape. With `qx <= 0`
/// the distance does not depend on `x` (and likewise for `y`), because
/// `sqrt(q * q) == q` exactly in IEEE arithmetic: a row's straight-edge
/// distance can be computed once at `center_x` and reused bit for bit.
pub(crate) struct RoundedAxes {
    pub(crate) center_x: f32,
    pub(crate) center_y: f32,
    pub(crate) inset_x: f32,
    pub(crate) inset_y: f32,
}

impl RoundedAxes {
    pub(crate) fn new(rect: Rect, radius: u32) -> Self {
        let half_width = rect.width as f32 / 2.0;
        let half_height = rect.height as f32 / 2.0;
        let radius = radius.min(rect.width / 2).min(rect.height / 2) as f32;
        Self {
            center_x: rect.x as f32 + half_width,
            center_y: rect.y as f32 + half_height,
            inset_x: half_width - radius,
            inset_y: half_height - radius,
        }
    }

    #[inline]
    pub(crate) fn qx(&self, x: f32) -> f32 {
        (x - self.center_x).abs() - self.inset_x
    }

    #[inline]
    pub(crate) fn qy(&self, y: f32) -> f32 {
        (y - self.center_y).abs() - self.inset_y
    }
}

pub(crate) fn rounded_distance(rect: Rect, radius: u32, x: f32, y: f32) -> f32 {
    if rect.width == 0 || rect.height == 0 {
        return f32::INFINITY;
    }
    let half_width = rect.width as f32 / 2.0;
    let half_height = rect.height as f32 / 2.0;
    let radius = radius.min(rect.width / 2).min(rect.height / 2) as f32;
    let center_x = rect.x as f32 + half_width;
    let center_y = rect.y as f32 + half_height;
    let qx = (x - center_x).abs() - (half_width - radius);
    let qy = (y - center_y).abs() - (half_height - radius);
    len2(qx.max(0.0), qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}

#[cfg(test)]
pub(crate) fn rounded_distance_corners(rect: Rect, radii: CornerRadii, x: f32, y: f32) -> f32 {
    clamped_distance_corners(
        rect,
        radii.clamp_to(rect.width as f32, rect.height as f32),
        x,
        y,
    )
}

/// [`rounded_distance_corners`] for radii already clamped to `rect`.
pub(crate) fn clamped_distance_corners(rect: Rect, r: CornerRadii, x: f32, y: f32) -> f32 {
    if rect.width == 0 || rect.height == 0 {
        return f32::INFINITY;
    }
    let x0 = rect.x as f32;
    let y0 = rect.y as f32;
    let x1 = x0 + rect.width as f32;
    let y1 = y0 + rect.height as f32;

    let dx = (x0 - x).max(x - x1);
    let dy = (y0 - y).max(y - y1);
    let d_box = len2(dx.max(0.0), dy.max(0.0)) + dx.max(dy).min(0.0);

    let tl = r.top_left;
    if tl > 0.0 && x < x0 + tl && y < y0 + tl {
        return d_box.max(len2(x - (x0 + tl), y - (y0 + tl)) - tl);
    }
    let tr = r.top_right;
    if tr > 0.0 && x > x1 - tr && y < y0 + tr {
        return d_box.max(len2(x - (x1 - tr), y - (y0 + tr)) - tr);
    }
    let br = r.bottom_right;
    if br > 0.0 && x > x1 - br && y > y1 - br {
        return d_box.max(len2(x - (x1 - br), y - (y1 - br)) - br);
    }
    let bl = r.bottom_left;
    if bl > 0.0 && x < x0 + bl && y > y1 - bl {
        return d_box.max(len2(x - (x0 + bl), y - (y1 - bl)) - bl);
    }
    d_box
}

/// `hypot` without its overflow handling, which costs several times more
/// and is never needed for pixel distances.
#[inline]
pub(crate) fn len2(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

/// Complementary error function approximation (Abramowitz & Stegun 7.1.26).
pub(crate) fn erfc_approx(x: f32) -> f32 {
    let ax = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * ax);
    let poly = t
        * (0.254_829_6
            + t * (-0.284_496_74 + t * (1.421_413_7 + t * (-1.453_152 + t * 1.061_405_4))));
    let res = poly * (-ax * ax).exp();
    if x < 0.0 { 2.0 - res } else { res }
}
