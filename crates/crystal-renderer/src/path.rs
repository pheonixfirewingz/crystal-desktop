//! Analytical anti-aliased path filler using non-zero winding and signed-area
//! scanline coverage.

use crate::{Canvas, Rect, over, scale_argb};
use std::cell::RefCell;

/// Maximum chordal deviation (in destination pixels) allowed when flattening
/// quadratic and cubic Bézier curves.
pub const FLATTEN_TOLERANCE: f32 = 0.2;

const KAPPA: f32 = 0.552_284_8;
const MAX_FLATTEN_STEPS: usize = 512;
const SCRATCH_MAX_EDGES: usize = 16_384;
const SCRATCH_MAX_ACCUM: usize = 8_192;

/// Per-corner radii in pixels: top-left, top-right, bottom-right, bottom-left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CornerRadii {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

impl CornerRadii {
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

    /// Clamps radii to non-negative values and applies CSS `border-radius`
    /// proportional scaling so adjacent corners never overlap.
    pub fn clamp_to(self, width: f32, height: f32) -> Self {
        if width <= 0.0 || height <= 0.0 {
            return Self::ZERO;
        }
        let tl = self.top_left.max(0.0);
        let tr = self.top_right.max(0.0);
        let br = self.bottom_right.max(0.0);
        let bl = self.bottom_left.max(0.0);
        let mut factor = 1.0f32;
        for (sum, limit) in [
            (tl + tr, width),
            (bl + br, width),
            (tl + bl, height),
            (tr + br, height),
        ] {
            if sum > limit && sum > 0.0 {
                factor = factor.min(limit / sum);
            }
        }
        Self {
            top_left: tl * factor,
            top_right: tr * factor,
            bottom_right: br * factor,
            bottom_left: bl * factor,
        }
    }

    pub fn inset(self, amount: f32) -> Self {
        Self {
            top_left: (self.top_left - amount).max(0.0),
            top_right: (self.top_right - amount).max(0.0),
            bottom_right: (self.bottom_right - amount).max(0.0),
            bottom_left: (self.bottom_left - amount).max(0.0),
        }
    }

    pub fn is_zero(self) -> bool {
        self.top_left <= 0.0
            && self.top_right <= 0.0
            && self.bottom_right <= 0.0
            && self.bottom_left <= 0.0
    }
}

/// Which 1px inner edge of a rounded rectangle to stroke.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InnerStroke {
    Top,
    Bottom,
    Full,
}

/// 2D scale-and-translate transform applied to path coordinates before
/// flattening.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform2D {
    pub sx: f32,
    pub sy: f32,
    pub tx: f32,
    pub ty: f32,
}

impl Transform2D {
    pub const IDENTITY: Self = Self {
        sx: 1.0,
        sy: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    pub const fn scale(s: f32) -> Self {
        Self {
            sx: s,
            sy: s,
            tx: 0.0,
            ty: 0.0,
        }
    }

    pub const fn scale_translate(sx: f32, sy: f32, tx: f32, ty: f32) -> Self {
        Self { sx, sy, tx, ty }
    }

    #[inline]
    pub fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (x * self.sx + self.tx, y * self.sy + self.ty)
    }
}

/// Reusable 8-bit coverage mask for path and glyph rasterization.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AlphaMask {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl AlphaMask {
    pub fn new(width: u32, height: u32) -> Self {
        let len = width as usize * height as usize;
        Self {
            width,
            height,
            pixels: vec![0; len],
        }
    }

    /// Resizes the mask to `width`×`height` and zeroes its contents, reusing the
    /// existing allocation when large enough.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        let len = width as usize * height as usize;
        self.pixels.clear();
        self.pixels.resize(len, 0);
    }

    pub fn clear(&mut self) {
        self.pixels.fill(0);
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    pub fn pixels_mut(&mut self) -> &mut [u8] {
        &mut self.pixels
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verb {
    MoveTo,
    LineTo,
    QuadTo,
    CubicTo,
    Close,
}

/// Reusable 2D vector path composed of lines, quadratic Béziers, and cubic
/// Béziers.
#[derive(Clone, Debug, Default)]
pub struct Path {
    verbs: Vec<Verb>,
    points: Vec<(f32, f32)>,
    contour_start: Option<(f32, f32)>,
    cursor: (f32, f32),
}

impl Path {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.verbs.clear();
        self.points.clear();
        self.contour_start = None;
        self.cursor = (0.0, 0.0);
    }

    pub fn is_empty(&self) -> bool {
        self.verbs.is_empty()
    }

    pub fn move_to(&mut self, x: f32, y: f32) {
        self.verbs.push(Verb::MoveTo);
        self.points.push((x, y));
        self.contour_start = Some((x, y));
        self.cursor = (x, y);
    }

    pub fn line_to(&mut self, x: f32, y: f32) {
        if self.contour_start.is_none() {
            self.move_to(x, y);
            return;
        }
        self.verbs.push(Verb::LineTo);
        self.points.push((x, y));
        self.cursor = (x, y);
    }

    pub fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        if self.contour_start.is_none() {
            self.move_to(cx, cy);
        }
        self.verbs.push(Verb::QuadTo);
        self.points.push((cx, cy));
        self.points.push((x, y));
        self.cursor = (x, y);
    }

    pub fn cubic_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        if self.contour_start.is_none() {
            self.move_to(c1x, c1y);
        }
        self.verbs.push(Verb::CubicTo);
        self.points.push((c1x, c1y));
        self.points.push((c2x, c2y));
        self.points.push((x, y));
        self.cursor = (x, y);
    }

    pub fn close(&mut self) {
        if let Some(start) = self.contour_start {
            self.verbs.push(Verb::Close);
            self.cursor = start;
        }
    }

    pub fn push_rounded_rect(&mut self, rect: Rect, radii: CornerRadii) {
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        let x0 = rect.x as f32;
        let y0 = rect.y as f32;
        let w = rect.width as f32;
        let h = rect.height as f32;
        self.push_rounded_rect_bounds(x0, y0, x0 + w, y0 + h, radii, false);
    }

    #[cfg(test)]
    pub fn push_rounded_rect_ccw(&mut self, rect: Rect, radii: CornerRadii) {
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        let x0 = rect.x as f32;
        let y0 = rect.y as f32;
        let w = rect.width as f32;
        let h = rect.height as f32;
        self.push_rounded_rect_bounds(x0, y0, x0 + w, y0 + h, radii, true);
    }

    fn push_rounded_rect_bounds(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        radii: CornerRadii,
        ccw: bool,
    ) {
        let w = x1 - x0;
        let h = y1 - y0;
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let r = radii.clamp_to(w, h);
        if r.is_zero() {
            if ccw {
                self.move_to(x0, y0);
                self.line_to(x0, y1);
                self.line_to(x1, y1);
                self.line_to(x1, y0);
                self.close();
            } else {
                self.move_to(x0, y0);
                self.line_to(x1, y0);
                self.line_to(x1, y1);
                self.line_to(x0, y1);
                self.close();
            }
            return;
        }

        let tl = r.top_left;
        let tr = r.top_right;
        let br = r.bottom_right;
        let bl = r.bottom_left;

        if !ccw {
            self.move_to(x0 + tl, y0);
            if x1 - tr > x0 + tl {
                self.line_to(x1 - tr, y0);
            }
            if tr > 0.0 {
                let k = tr * KAPPA;
                self.cubic_to(x1 - tr + k, y0, x1, y0 + tr - k, x1, y0 + tr);
            }
            if y1 - br > y0 + tr {
                self.line_to(x1, y1 - br);
            }
            if br > 0.0 {
                let k = br * KAPPA;
                self.cubic_to(x1, y1 - br + k, x1 - br + k, y1, x1 - br, y1);
            }
            if x1 - br > x0 + bl {
                self.line_to(x0 + bl, y1);
            }
            if bl > 0.0 {
                let k = bl * KAPPA;
                self.cubic_to(x0 + bl - k, y1, x0, y1 - bl + k, x0, y1 - bl);
            }
            if y1 - bl > y0 + tl {
                self.line_to(x0, y0 + tl);
            }
            if tl > 0.0 {
                let k = tl * KAPPA;
                self.cubic_to(x0, y0 + tl - k, x0 + tl - k, y0, x0 + tl, y0);
            }
            self.close();
        } else {
            self.move_to(x0 + tl, y0);
            if tl > 0.0 {
                let k = tl * KAPPA;
                self.cubic_to(x0 + tl - k, y0, x0, y0 + tl - k, x0, y0 + tl);
            }
            if y1 - bl > y0 + tl {
                self.line_to(x0, y1 - bl);
            }
            if bl > 0.0 {
                let k = bl * KAPPA;
                self.cubic_to(x0, y1 - bl + k, x0 + bl - k, y1, x0 + bl, y1);
            }
            if x1 - br > x0 + bl {
                self.line_to(x1 - br, y1);
            }
            if br > 0.0 {
                let k = br * KAPPA;
                self.cubic_to(x1 - br + k, y1, x1, y1 - br + k, x1, y1 - br);
            }
            if y1 - br > y0 + tr {
                self.line_to(x1, y0 + tr);
            }
            if tr > 0.0 {
                let k = tr * KAPPA;
                self.cubic_to(x1, y0 + tr - k, x1 - tr + k, y0, x1 - tr, y0);
            }
            if x1 - tr > x0 + tl {
                self.line_to(x0 + tl, y0);
            }
            self.close();
        }
    }

    pub fn push_rounded_border(&mut self, rect: Rect, radii: CornerRadii, thickness: f32) {
        if rect.width == 0 || rect.height == 0 || thickness <= 0.0 {
            return;
        }
        let x0 = rect.x as f32;
        let y0 = rect.y as f32;
        let w = rect.width as f32;
        let h = rect.height as f32;
        let clamped = radii.clamp_to(w, h);
        self.push_rounded_rect_bounds(x0, y0, x0 + w, y0 + h, clamped, false);
        if thickness * 2.0 < w && thickness * 2.0 < h {
            self.push_rounded_rect_bounds(
                x0 + thickness,
                y0 + thickness,
                x0 + w - thickness,
                y0 + h - thickness,
                clamped.inset(thickness),
                true,
            );
        }
    }

    pub fn push_inner_stroke(&mut self, rect: Rect, radii: CornerRadii, edge: InnerStroke) {
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        match edge {
            InnerStroke::Full => self.push_rounded_border(rect, radii, 1.0),
            InnerStroke::Top => {
                if rect.height <= 1 {
                    self.push_rounded_rect(rect, radii);
                    return;
                }
                let x0 = rect.x as f32;
                let y0 = rect.y as f32;
                let w = rect.width as f32;
                let h = rect.height as f32;
                let x1 = x0 + w;
                let r = radii.clamp_to(w, h);
                let tl = r.top_left;
                let tr = r.top_right;
                let drop_l = tl.max(1.0).min(h);
                let drop_r = tr.max(1.0).min(h);

                self.move_to(x0, y0 + drop_l);
                if tl < drop_l {
                    self.line_to(x0, y0 + tl);
                }
                if tl > 0.0 {
                    let k = tl * KAPPA;
                    self.cubic_to(x0, y0 + tl - k, x0 + tl - k, y0, x0 + tl, y0);
                }
                if x1 - tr > x0 + tl {
                    self.line_to(x1 - tr, y0);
                }
                if tr > 0.0 {
                    let k = tr * KAPPA;
                    self.cubic_to(x1 - tr + k, y0, x1, y0 + tr - k, x1, y0 + tr);
                }
                if tr < drop_r {
                    self.line_to(x1, y0 + drop_r);
                }

                let in_ry_r = (drop_r - 1.0).max(0.0);
                if tr > 0.0 {
                    if in_ry_r == 0.0 {
                        self.line_to(x1 - tr, y0 + 1.0);
                    } else {
                        self.cubic_to(
                            x1,
                            y0 + drop_r - in_ry_r * KAPPA,
                            x1 - tr + tr * KAPPA,
                            y0 + 1.0,
                            x1 - tr,
                            y0 + 1.0,
                        );
                    }
                }
                if x1 - tr > x0 + tl {
                    self.line_to(x0 + tl, y0 + 1.0);
                }
                let in_ry_l = (drop_l - 1.0).max(0.0);
                if tl > 0.0 {
                    if in_ry_l == 0.0 {
                        self.line_to(x0, y0 + drop_l);
                    } else {
                        self.cubic_to(
                            x0 + tl - tl * KAPPA,
                            y0 + 1.0,
                            x0,
                            y0 + drop_l - in_ry_l * KAPPA,
                            x0,
                            y0 + drop_l,
                        );
                    }
                }
                self.close();
            }
            InnerStroke::Bottom => {
                if rect.height <= 1 {
                    self.push_rounded_rect(rect, radii);
                    return;
                }
                let x0 = rect.x as f32;
                let y0 = rect.y as f32;
                let w = rect.width as f32;
                let h = rect.height as f32;
                let x1 = x0 + w;
                let y1 = y0 + h;
                let r = radii.clamp_to(w, h);
                let bl = r.bottom_left;
                let br = r.bottom_right;
                let drop_l = bl.max(1.0).min(h);
                let drop_r = br.max(1.0).min(h);

                self.move_to(x1, y1 - drop_r);
                if br < drop_r {
                    self.line_to(x1, y1 - br);
                }
                if br > 0.0 {
                    let k = br * KAPPA;
                    self.cubic_to(x1, y1 - br + k, x1 - br + k, y1, x1 - br, y1);
                }
                if x1 - br > x0 + bl {
                    self.line_to(x0 + bl, y1);
                }
                if bl > 0.0 {
                    let k = bl * KAPPA;
                    self.cubic_to(x0 + bl - k, y1, x0, y1 - bl + k, x0, y1 - bl);
                }
                if bl < drop_l {
                    self.line_to(x0, y1 - drop_l);
                }

                let in_ry_l = (drop_l - 1.0).max(0.0);
                if bl > 0.0 {
                    if in_ry_l == 0.0 {
                        self.line_to(x0 + bl, y1 - 1.0);
                    } else {
                        self.cubic_to(
                            x0,
                            y1 - drop_l + in_ry_l * KAPPA,
                            x0 + bl - bl * KAPPA,
                            y1 - 1.0,
                            x0 + bl,
                            y1 - 1.0,
                        );
                    }
                }
                if x1 - br > x0 + bl {
                    self.line_to(x1 - br, y1 - 1.0);
                }
                let in_ry_r = (drop_r - 1.0).max(0.0);
                if br > 0.0 {
                    if in_ry_r == 0.0 {
                        self.line_to(x1, y1 - drop_r);
                    } else {
                        self.cubic_to(
                            x1 - br + br * KAPPA,
                            y1 - 1.0,
                            x1,
                            y1 - drop_r + in_ry_r * KAPPA,
                            x1,
                            y1 - drop_r,
                        );
                    }
                }
                self.close();
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Edge {
    y0: f32,
    y1: f32,
    x0: f32,
    x1: f32,
    inv_dy: f32,
    dir: f32,
}

#[derive(Clone, Copy)]
struct PathBounds {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
}

impl Default for PathBounds {
    fn default() -> Self {
        Self {
            min_x: f32::INFINITY,
            min_y: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            max_y: f32::NEG_INFINITY,
        }
    }
}

impl PathBounds {
    #[inline]
    fn include(&mut self, x: f32, y: f32) {
        self.min_x = self.min_x.min(x);
        self.min_y = self.min_y.min(y);
        self.max_x = self.max_x.max(x);
        self.max_y = self.max_y.max(y);
    }
}

/// Reusable scanline path rasterizer. Allocates scratch storage once and
/// reuses it across fills with zero allocations after warm-up.
#[derive(Default)]
pub struct PathFiller {
    edges: Vec<Edge>,
    active: Vec<Edge>,
    accum: Vec<f32>,
}

impl std::fmt::Debug for PathFiller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PathFiller")
            .field("edges_capacity", &self.edges.capacity())
            .field("active_capacity", &self.active.capacity())
            .field("accum_capacity", &self.accum.capacity())
            .finish()
    }
}

impl PathFiller {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn fill_mask_transformed(
        &mut self,
        path: &Path,
        transform: Transform2D,
        mask: &mut AlphaMask,
    ) {
        mask.clear();
        let width = mask.width();
        let height = mask.height();
        if width == 0 || height == 0 || path.is_empty() {
            return;
        }
        let clip = Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let Some((x_start, x_end, y_start, y_end)) = self.prepare(path, transform, clip) else {
            return;
        };
        let dst = mask.pixels_mut();
        let stride = width as usize;
        let sweep_cols = (x_end - clip.x) as usize;
        let write_start = (x_start - clip.x) as usize;
        self.sweep(clip, y_start, y_end, sweep_cols, |y, accum| {
            let row = (y - clip.y) as usize * stride;
            drain_row(accum, sweep_cols, |start, end, acc| {
                let coverage = coverage_of(acc);
                let start = start.max(write_start);
                if coverage > 0 && start < end {
                    dst[row + start..row + end].fill(coverage);
                }
            });
        });
    }

    pub fn fill_canvas(&mut self, path: &Path, canvas: &mut Canvas<'_>, color: u32) {
        self.fill_canvas_transformed(path, Transform2D::IDENTITY, canvas, color);
    }

    pub fn fill_canvas_transformed(
        &mut self,
        path: &Path,
        transform: Transform2D,
        canvas: &mut Canvas<'_>,
        color: u32,
    ) {
        self.fill_canvas_rows(path, transform, canvas, |_| color);
    }

    pub(crate) fn fill_canvas_rows(
        &mut self,
        path: &Path,
        transform: Transform2D,
        canvas: &mut Canvas<'_>,
        row_color: impl Fn(i32) -> u32,
    ) {
        let clip = canvas.clip();
        if clip.width == 0 || clip.height == 0 || path.is_empty() {
            return;
        }
        let Some((x_start, x_end, y_start, y_end)) = self.prepare(path, transform, clip) else {
            return;
        };
        let stride = canvas.width as usize;
        let sweep_cols = (x_end - clip.x) as usize;
        let write_start = (x_start - clip.x) as usize;
        let bounds = Rect {
            x: x_start,
            y: y_start,
            width: (x_end - x_start) as u32,
            height: (y_end - y_start) as u32,
        };
        let pixels = canvas.pixels.area(bounds);
        self.sweep(clip, y_start, y_end, sweep_cols, |y, accum| {
            let color = row_color(y);
            let opaque_src = (color >> 24) == 255;
            let row = y as usize * stride + clip.x as usize;
            drain_row(accum, sweep_cols, |start, end, acc| {
                let coverage = coverage_of(acc);
                let start = start.max(write_start);
                if coverage == 0 || start >= end {
                    return;
                }
                let span = &mut pixels[row + start..row + end];
                if coverage == 255 && opaque_src {
                    span.fill(color);
                } else {
                    let source = scale_argb(color, coverage);
                    for pixel in span {
                        *pixel = over(source, *pixel);
                    }
                }
            });
        });
        canvas.push_damage(bounds);
    }

    /// Makes the pixels inside `path` transparent (`destination-out`):
    /// each pixel keeps only the part of it outside the path's coverage.
    pub fn erase_canvas(&mut self, path: &Path, canvas: &mut Canvas<'_>) {
        let clip = canvas.clip();
        if clip.width == 0 || clip.height == 0 || path.is_empty() {
            return;
        }
        let Some((x_start, x_end, y_start, y_end)) =
            self.prepare(path, Transform2D::IDENTITY, clip)
        else {
            return;
        };
        let stride = canvas.width as usize;
        let sweep_cols = (x_end - clip.x) as usize;
        let write_start = (x_start - clip.x) as usize;
        let bounds = Rect {
            x: x_start,
            y: y_start,
            width: (x_end - x_start) as u32,
            height: (y_end - y_start) as u32,
        };
        let pixels = canvas.pixels.area(bounds);
        self.sweep(clip, y_start, y_end, sweep_cols, |y, accum| {
            let row = y as usize * stride + clip.x as usize;
            drain_row(accum, sweep_cols, |start, end, acc| {
                let coverage = coverage_of(acc);
                let start = start.max(write_start);
                if coverage == 0 || start >= end {
                    return;
                }
                let span = &mut pixels[row + start..row + end];
                if coverage == 255 {
                    span.fill(0);
                } else {
                    for pixel in span {
                        *pixel = scale_argb(*pixel, 255 - coverage);
                    }
                }
            });
        });
        canvas.push_damage(bounds);
    }

    fn prepare(
        &mut self,
        path: &Path,
        transform: Transform2D,
        clip: Rect,
    ) -> Option<(i32, i32, i32, i32)> {
        let bounds = self.collect_edges(path, transform, clip);
        if self.edges.is_empty() {
            return None;
        }
        let x_start = (bounds.min_x.floor() as i32).max(clip.x);
        let x_end = (bounds.max_x.ceil() as i32).min(clip.x + clip.width as i32);
        let y_start = (bounds.min_y.floor() as i32).max(clip.y);
        let y_end = (bounds.max_y.ceil() as i32).min(clip.y + clip.height as i32);
        if x_end <= x_start || y_end <= y_start {
            return None;
        }
        // `sort_unstable_by` never allocates a scratch merge buffer.
        self.edges.sort_unstable_by(|a, b| a.y0.total_cmp(&b.y0));
        Some((x_start, x_end, y_start, y_end))
    }

    fn collect_edges(&mut self, path: &Path, transform: Transform2D, clip: Rect) -> PathBounds {
        self.edges.clear();
        let mut bounds = PathBounds::default();
        let clip_y0 = clip.y as f32;
        let clip_x1 = (clip.x + clip.width as i32) as f32;
        let clip_y1 = (clip.y + clip.height as i32) as f32;

        let mut cursor = (0.0f32, 0.0f32);
        let mut start = (0.0f32, 0.0f32);
        let mut has_segments = false;
        let mut has_contour = false;
        let mut pt_index = 0usize;

        for &verb in &path.verbs {
            match verb {
                Verb::MoveTo => {
                    if has_segments {
                        self.push_segment(cursor, start, clip_y0, clip_x1, clip_y1, &mut bounds);
                    }
                    let p = path.points[pt_index];
                    pt_index += 1;
                    let tp = transform.apply(p.0, p.1);
                    start = tp;
                    cursor = tp;
                    has_contour = true;
                    has_segments = false;
                }
                Verb::LineTo => {
                    let p = path.points[pt_index];
                    pt_index += 1;
                    let tp = transform.apply(p.0, p.1);
                    if has_contour {
                        self.push_segment(cursor, tp, clip_y0, clip_x1, clip_y1, &mut bounds);
                        has_segments = true;
                    } else {
                        start = tp;
                        has_contour = true;
                    }
                    cursor = tp;
                }
                Verb::QuadTo => {
                    let c = transform.apply(path.points[pt_index].0, path.points[pt_index].1);
                    let p =
                        transform.apply(path.points[pt_index + 1].0, path.points[pt_index + 1].1);
                    pt_index += 2;
                    if !has_contour {
                        start = c;
                        cursor = c;
                        has_contour = true;
                    }
                    let ddx = cursor.0 - 2.0 * c.0 + p.0;
                    let ddy = cursor.1 - 2.0 * c.1 + p.1;
                    let steps = if ddx.is_finite() && ddy.is_finite() {
                        ((ddx.hypot(ddy) / (4.0 * FLATTEN_TOLERANCE)).sqrt().ceil() as usize)
                            .clamp(1, MAX_FLATTEN_STEPS)
                    } else {
                        1
                    };
                    let mut prev = cursor;
                    for step in 1..=steps {
                        let t = step as f32 / steps as f32;
                        let next = if step == steps {
                            p
                        } else {
                            let inv = 1.0 - t;
                            (
                                inv * inv * cursor.0 + 2.0 * inv * t * c.0 + t * t * p.0,
                                inv * inv * cursor.1 + 2.0 * inv * t * c.1 + t * t * p.1,
                            )
                        };
                        self.push_segment(prev, next, clip_y0, clip_x1, clip_y1, &mut bounds);
                        prev = next;
                    }
                    cursor = p;
                    has_segments = true;
                }
                Verb::CubicTo => {
                    let c1 = transform.apply(path.points[pt_index].0, path.points[pt_index].1);
                    let c2 =
                        transform.apply(path.points[pt_index + 1].0, path.points[pt_index + 1].1);
                    let p =
                        transform.apply(path.points[pt_index + 2].0, path.points[pt_index + 2].1);
                    pt_index += 3;
                    if !has_contour {
                        start = c1;
                        cursor = c1;
                        has_contour = true;
                    }
                    let m1 = (cursor.0 - 2.0 * c1.0 + c2.0).hypot(cursor.1 - 2.0 * c1.1 + c2.1);
                    let m2 = (c1.0 - 2.0 * c2.0 + p.0).hypot(c1.1 - 2.0 * c2.1 + p.1);
                    let err = m1.max(m2);
                    let steps = if err.is_finite() {
                        (((0.75 * err) / FLATTEN_TOLERANCE).sqrt().ceil() as usize)
                            .clamp(1, MAX_FLATTEN_STEPS)
                    } else {
                        1
                    };
                    let mut prev = cursor;
                    for step in 1..=steps {
                        let t = step as f32 / steps as f32;
                        let next = if step == steps {
                            p
                        } else {
                            let inv = 1.0 - t;
                            let inv2 = inv * inv;
                            let t2 = t * t;
                            (
                                inv2 * inv * cursor.0
                                    + 3.0 * inv2 * t * c1.0
                                    + 3.0 * inv * t2 * c2.0
                                    + t2 * t * p.0,
                                inv2 * inv * cursor.1
                                    + 3.0 * inv2 * t * c1.1
                                    + 3.0 * inv * t2 * c2.1
                                    + t2 * t * p.1,
                            )
                        };
                        self.push_segment(prev, next, clip_y0, clip_x1, clip_y1, &mut bounds);
                        prev = next;
                    }
                    cursor = p;
                    has_segments = true;
                }
                Verb::Close => {
                    if has_segments {
                        self.push_segment(cursor, start, clip_y0, clip_x1, clip_y1, &mut bounds);
                    }
                    cursor = start;
                    has_segments = false;
                }
            }
        }
        if has_segments {
            self.push_segment(cursor, start, clip_y0, clip_x1, clip_y1, &mut bounds);
        }
        bounds
    }

    fn push_segment(
        &mut self,
        a: (f32, f32),
        b: (f32, f32),
        clip_y0: f32,
        clip_x1: f32,
        clip_y1: f32,
        bounds: &mut PathBounds,
    ) {
        if !a.0.is_finite() || !a.1.is_finite() || !b.0.is_finite() || !b.1.is_finite() {
            return;
        }
        if a.1 == b.1 {
            return;
        }
        bounds.include(a.0, a.1);
        bounds.include(b.0, b.1);

        let (x0, y0, x1, y1, dir) = if b.1 > a.1 {
            (a.0, a.1, b.0, b.1, 1.0f32)
        } else {
            (b.0, b.1, a.0, a.1, -1.0f32)
        };
        if y1 <= clip_y0 || y0 >= clip_y1 {
            return;
        }
        // Edges strictly to the right of the clip cannot affect coverage inside
        // it, whereas edges to the left carry winding into column 0.
        if x0 >= clip_x1 && x1 >= clip_x1 {
            return;
        }
        self.edges.push(Edge {
            y0,
            y1,
            x0,
            x1,
            inv_dy: (x1 - x0) / (y1 - y0),
            dir,
        });
    }

    fn sweep(
        &mut self,
        clip: Rect,
        y_start: i32,
        y_end: i32,
        sweep_cols: usize,
        mut emit_row: impl FnMut(i32, &mut [f32]),
    ) {
        if sweep_cols == 0 || y_start >= y_end {
            return;
        }
        if self.accum.len() < sweep_cols + 1 {
            self.accum.resize(sweep_cols + 1, 0.0);
        }
        self.active.clear();

        let clip_x0 = clip.x as f32;
        let clip_x1 = (clip.x + sweep_cols as i32) as f32;
        let mut next_edge = 0usize;

        while next_edge < self.edges.len() && self.edges[next_edge].y1 <= y_start as f32 {
            next_edge += 1;
        }

        for y in y_start..y_end {
            let yf = y as f32;
            let yf1 = (y + 1) as f32;
            while next_edge < self.edges.len() && self.edges[next_edge].y0 < yf1 {
                let edge = self.edges[next_edge];
                next_edge += 1;
                if edge.y1 > yf {
                    self.active.push(edge);
                }
            }

            // Every row's `emit_row` drains what it reads back to zero
            // (see `drain_row`), so the buffer starts each row clear.
            let accum = &mut self.accum[..=sweep_cols];

            for edge in &self.active {
                let y_top = edge.y0.max(yf);
                let y_bot = edge.y1.min(yf1);
                let dy = y_bot - y_top;
                if dy <= 0.0 {
                    continue;
                }
                let x_top = if y_top == edge.y0 {
                    edge.x0
                } else {
                    edge.x0 + (y_top - edge.y0) * edge.inv_dy
                };
                let x_bot = if y_bot == edge.y1 {
                    edge.x1
                } else {
                    edge.x0 + (y_bot - edge.y0) * edge.inv_dy
                };
                let (mut x_lo, x_hi) = if x_top <= x_bot {
                    (x_top, x_bot)
                } else {
                    (x_bot, x_top)
                };

                if x_hi <= clip_x0 {
                    accum[0] += edge.dir * dy;
                    continue;
                }
                if x_lo >= clip_x1 {
                    continue;
                }

                let span = x_hi - x_lo;
                if span <= 1e-6 {
                    let col =
                        (x_lo.floor() as i32 - clip.x).clamp(0, sweep_cols as i32 - 1) as usize;
                    let m = (x_lo - (clip.x + col as i32) as f32).clamp(0.0, 1.0);
                    let d = edge.dir * dy;
                    let dm = d * m;
                    accum[col] += d - dm;
                    accum[col + 1] += dm;
                    continue;
                }

                let dydx = dy / span;
                let mut used_dy = 0.0f32;
                if x_lo < clip_x0 {
                    let left_h = (clip_x0 - x_lo) * dydx;
                    accum[0] += edge.dir * left_h;
                    used_dy += left_h;
                    x_lo = clip_x0;
                }
                let right_clipped = x_hi > clip_x1;
                let x_end = x_hi.min(clip_x1);
                let mut col = (x_lo.floor() as i32 - clip.x).max(0) as usize;
                let mut x_cur = x_lo;
                while x_cur < x_end && col < sweep_cols {
                    let next_px = (clip.x + col as i32 + 1) as f32;
                    let x_next = x_end.min(next_px);
                    let h = if !right_clipped && x_next >= x_end {
                        (dy - used_dy).max(0.0)
                    } else {
                        let step_h = (x_next - x_cur) * dydx;
                        used_dy += step_h;
                        step_h
                    };
                    let m = ((x_cur + x_next) * 0.5 - (clip.x + col as i32) as f32).clamp(0.0, 1.0);
                    let d = edge.dir * h;
                    let dm = d * m;
                    accum[col] += d - dm;
                    accum[col + 1] += dm;
                    x_cur = x_next;
                    col += 1;
                }
            }

            self.active.retain(|edge| edge.y1 > yf1);
            emit_row(y, &mut accum[..sweep_cols]);
            accum[sweep_cols] = 0.0;
        }
    }

    fn shrink_if_oversized(&mut self) {
        if self.edges.capacity() > SCRATCH_MAX_EDGES {
            self.edges.clear();
            self.edges.shrink_to(SCRATCH_MAX_EDGES);
        }
        if self.active.capacity() > SCRATCH_MAX_EDGES {
            self.active.clear();
            self.active.shrink_to(SCRATCH_MAX_EDGES);
        }
        if self.accum.capacity() > SCRATCH_MAX_ACCUM {
            self.accum.clear();
            self.accum.shrink_to(SCRATCH_MAX_ACCUM);
        }
    }
}

/// 8-bit coverage of an accumulated signed area.
#[inline]
fn coverage_of(acc: f32) -> u8 {
    (acc.abs().min(1.0) * 255.0 + 0.5) as u8
}

/// Runs the prefix sum over one row of area deltas and zeroes them.
/// Calls `run(start, end, acc)` for each span of columns that share one
/// accumulated value: a span starts at every non-zero delta and continues
/// through the zero deltas after it, which leave the sum unchanged bit for
/// bit. Shape interiors and exteriors are long zero runs, skipped eight
/// columns at a time, so a row costs little more than its edge crossings.
#[inline]
fn drain_row(accum: &mut [f32], columns: usize, mut run: impl FnMut(usize, usize, f32)) {
    const CHUNK: usize = 8;
    let accum = &mut accum[..columns];
    let mut acc = 0.0f32;
    let mut start = 0;
    let mut column = 0;
    while column < columns {
        // Skip zero deltas (`to_bits` treats -0.0 as a change, which is
        // only a shorter run).
        while column + CHUNK <= columns
            && accum[column..column + CHUNK]
                .iter()
                .fold(0, |any, delta| any | delta.to_bits())
                == 0
        {
            column += CHUNK;
        }
        while column < columns && accum[column].to_bits() == 0 {
            column += 1;
        }
        if column == columns {
            break;
        }
        if column > start {
            run(start, column, acc);
        }
        acc += accum[column];
        accum[column] = 0.0;
        start = column;
        column += 1;
    }
    if columns > start {
        run(start, columns, acc);
    }
}

#[derive(Default)]
struct PathScratch {
    path: Path,
    filler: PathFiller,
}

thread_local! {
    static SCRATCH: RefCell<PathScratch> = RefCell::new(PathScratch::default());
}

/// Runs `f` with a reusable thread-local `Path` and `PathFiller`, avoiding
/// per-frame heap allocations while bounding peak scratch capacity.
pub(crate) fn with_scratch<R>(f: impl FnOnce(&mut Path, &mut PathFiller) -> R) -> R {
    SCRATCH.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            let scratch = &mut *guard;
            scratch.path.clear();
            let out = f(&mut scratch.path, &mut scratch.filler);
            if scratch.path.verbs.capacity() > SCRATCH_MAX_ACCUM {
                scratch.path.verbs.clear();
                scratch.path.verbs.shrink_to(SCRATCH_MAX_ACCUM);
            }
            if scratch.path.points.capacity() > SCRATCH_MAX_EDGES {
                scratch.path.points.clear();
                scratch.path.points.shrink_to(SCRATCH_MAX_EDGES);
            }
            scratch.filler.shrink_if_oversized();
            out
        } else {
            let mut local = PathScratch::default();
            f(&mut local.path, &mut local.filler)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corner_radii_clamp_follows_css_proportional_scaling() {
        let clamped = CornerRadii::new(40.0, 40.0, 20.0, 20.0).clamp_to(40.0, 30.0);
        // Horizontal sum 80 > 40 gives factor 0.5; vertical sum 60 > 30 also 0.5.
        assert_eq!(clamped, CornerRadii::new(20.0, 20.0, 10.0, 10.0));
        assert_eq!(
            CornerRadii::new(-5.0, 10.0, 10.0, 10.0).clamp_to(100.0, 100.0),
            CornerRadii::new(0.0, 10.0, 10.0, 10.0)
        );
    }

    #[test]
    fn non_zero_winding_supports_inner_holes() {
        let mut path = Path::new();
        path.push_rounded_rect(
            Rect {
                x: 2,
                y: 2,
                width: 20,
                height: 20,
            },
            CornerRadii::ZERO,
        );
        path.push_rounded_rect_ccw(
            Rect {
                x: 6,
                y: 6,
                width: 12,
                height: 12,
            },
            CornerRadii::ZERO,
        );
        let mut mask = AlphaMask::new(24, 24);
        PathFiller::new().fill_mask_transformed(&path, Transform2D::IDENTITY, &mut mask);
        assert_eq!(mask.pixels()[0], 0);
        assert_eq!(mask.pixels()[4 * 24 + 4], 255);
        assert_eq!(mask.pixels()[12 * 24 + 12], 0);
    }

    #[test]
    fn quadratic_and_cubic_flattening_stays_within_tolerance_and_fills_curves() {
        let mut path = Path::new();
        path.move_to(2.0, 20.0);
        path.quad_to(16.0, 2.0, 30.0, 20.0);
        path.cubic_to(30.0, 30.0, 2.0, 30.0, 2.0, 20.0);
        path.close();

        let mut filler = PathFiller::new();
        let mut mask = AlphaMask::new(32, 32);
        filler.fill_mask_transformed(&path, Transform2D::IDENTITY, &mut mask);
        assert_eq!(mask.pixels()[20 * 32 + 16], 255);
        assert_eq!(mask.pixels()[2 * 32 + 16], 0);
        assert!(mask.pixels().iter().any(|&alpha| alpha > 0 && alpha < 255));
    }

    #[test]
    fn canvas_clipping_matches_crop_of_unclipped_render() {
        let mut full = vec![0xff10_2030; 64 * 64];
        let mut clipped = vec![0xff10_2030; 64 * 64];
        let mut path = Path::new();
        path.push_rounded_rect(
            Rect {
                x: 4,
                y: 6,
                width: 52,
                height: 44,
            },
            CornerRadii::new(16.0, 8.0, 12.0, 4.0),
        );

        let mut filler = PathFiller::new();
        {
            let mut canvas = Canvas::new(&mut full, 64, 64);
            filler.fill_canvas(&path, &mut canvas, 0x80ff_4080);
        }
        let clip = Rect {
            x: 10,
            y: 12,
            width: 34,
            height: 28,
        };
        {
            let mut canvas = Canvas::new(&mut clipped, 64, 64);
            canvas.set_clip(clip);
            filler.fill_canvas(&path, &mut canvas, 0x80ff_4080);
        }

        for y in 0..64 {
            for x in 0..64 {
                let idx = y * 64 + x;
                let inside = (clip.x..clip.x + clip.width as i32).contains(&(x as i32))
                    && (clip.y..clip.y + clip.height as i32).contains(&(y as i32));
                if inside {
                    assert_eq!(
                        clipped[idx], full[idx],
                        "mismatch inside clip at ({x}, {y})"
                    );
                } else {
                    assert_eq!(
                        clipped[idx], 0xff10_2030,
                        "leaked outside clip at ({x}, {y})"
                    );
                }
            }
        }
    }

    #[test]
    fn inner_stroke_edges_paint_top_bottom_and_ring_only() {
        let rect = Rect {
            x: 2,
            y: 2,
            width: 28,
            height: 20,
        };
        let radii = CornerRadii::uniform(8.0);
        let mut filler = PathFiller::new();

        let mut top_mask = AlphaMask::new(32, 24);
        let mut p_top = Path::new();
        p_top.push_inner_stroke(rect, radii, InnerStroke::Top);
        filler.fill_mask_transformed(&p_top, Transform2D::IDENTITY, &mut top_mask);
        // Top middle row y=2 is lit; row y=3 and bottom row y=21 are empty.
        assert_eq!(top_mask.pixels()[2 * 32 + 16], 255);
        assert_eq!(top_mask.pixels()[3 * 32 + 16], 0);
        assert_eq!(top_mask.pixels()[21 * 32 + 16], 0);

        let mut bot_mask = AlphaMask::new(32, 24);
        let mut p_bot = Path::new();
        p_bot.push_inner_stroke(rect, radii, InnerStroke::Bottom);
        filler.fill_mask_transformed(&p_bot, Transform2D::IDENTITY, &mut bot_mask);
        assert_eq!(bot_mask.pixels()[21 * 32 + 16], 255);
        assert_eq!(bot_mask.pixels()[20 * 32 + 16], 0);
        assert_eq!(bot_mask.pixels()[2 * 32 + 16], 0);

        let mut ring_mask = AlphaMask::new(32, 24);
        let mut p_ring = Path::new();
        p_ring.push_inner_stroke(rect, radii, InnerStroke::Full);
        filler.fill_mask_transformed(&p_ring, Transform2D::IDENTITY, &mut ring_mask);
        assert_eq!(ring_mask.pixels()[2 * 32 + 16], 255);
        assert_eq!(ring_mask.pixels()[21 * 32 + 16], 255);
        assert_eq!(ring_mask.pixels()[12 * 32 + 2], 255);
        assert_eq!(ring_mask.pixels()[12 * 32 + 29], 255);
        assert_eq!(ring_mask.pixels()[12 * 32 + 16], 0);
    }

    #[test]
    fn row_drain_matches_the_prefix_sum_and_clears() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..500 {
            let columns = (next() % 90) as usize;
            let mut accum = vec![0.0f32; columns + 1];
            for _ in 0..next() % 8 {
                if columns > 0 {
                    let column = (next() % columns as u64) as usize;
                    accum[column] = match next() % 4 {
                        0 => -0.0,
                        1 => 1.0,
                        2 => -0.75,
                        _ => (next() % 1000) as f32 / 997.0 - 0.5,
                    };
                }
            }
            let mut expected = Vec::with_capacity(columns);
            let mut acc = 0.0f32;
            for delta in &accum[..columns] {
                acc += delta;
                expected.push(acc.to_bits());
            }
            let mut drained = vec![u32::MAX; columns];
            drain_row(&mut accum, columns, |start, end, acc| {
                drained[start..end].fill(acc.to_bits());
            });
            assert_eq!(drained, expected);
            assert!(accum.iter().all(|delta| *delta == 0.0));
        }
    }
}
