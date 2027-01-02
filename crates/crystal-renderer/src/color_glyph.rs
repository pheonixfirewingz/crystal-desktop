//! Software color glyph rasterizer supporting OpenType `COLR` (v0 & v1)
//! vector color glyphs and `CBDT`/`CBLC`/`sbix` color bitmap glyphs.

use crate::path::{AlphaMask, Path, PathFiller, Transform2D};
use crystal_image::decode_png;
use std::io::Cursor;
use std::sync::Arc;
use ttf_parser::colr::{
    ClipBox, ColorStop, CompositeMode, GradientExtend, LinearGradient, Paint, Painter,
    RadialGradient, SweepGradient,
};
use ttf_parser::{Face, GlyphId, OutlineBuilder, RasterImageFormat, RgbaColor, Transform};

/// Rasterized premultiplied ARGB color glyph ready for caching and blitting.
#[derive(Clone)]
pub struct ColorGlyphBitmap {
    pub width: u32,
    pub height: u32,
    pub left: i32,
    pub top: i32,
    /// Premultiplied `0xAARRGGBB` pixels, `width * height` entries.
    pub pixels: Arc<[u32]>,
    /// True when painting referenced (or matched) the caller's foreground color
    /// (OpenType COLR palette index `0xFFFF`), so the glyph cache must key it
    /// by foreground color.
    pub uses_foreground: bool,
}

const MAX_COLOR_GLYPH_DIM: u32 = 512;

/// Returns true if `face` has a color representation (`COLR` or `CBDT`/`sbix`)
/// for `glyph`.
pub fn is_color_glyph(face: &Face<'_>, glyph: GlyphId, pixel_size: u16) -> bool {
    face.is_color_glyph(glyph) || face.glyph_raster_image(glyph, pixel_size).is_some()
}

/// Attempts to rasterize `glyph` as a color bitmap (`COLR` v0/v1 first, then
/// `CBDT`/`CBLC`/`sbix`). Returns `None` if the glyph has no color data.
pub fn rasterize_color_glyph(
    face: &Face<'_>,
    glyph: GlyphId,
    pixel_size: u16,
    foreground: u32,
    filler: &mut PathFiller,
    mask_scratch: &mut AlphaMask,
) -> Option<ColorGlyphBitmap> {
    if pixel_size == 0 {
        return None;
    }
    if face.is_color_glyph(glyph)
        && let Some(bmp) = rasterize_colr(face, glyph, pixel_size, foreground, filler, mask_scratch)
    {
        return Some(bmp);
    }
    if let Some(bmp) = rasterize_bitmap_strike(face, glyph, pixel_size) {
        return Some(bmp);
    }
    None
}

// ---------------------------------------------------------------------------
// CBDT / CBLC / sbix color bitmap strikes
// ---------------------------------------------------------------------------

fn rasterize_bitmap_strike(
    face: &Face<'_>,
    glyph: GlyphId,
    pixel_size: u16,
) -> Option<ColorGlyphBitmap> {
    let strike = face.glyph_raster_image(glyph, pixel_size)?;
    if strike.format != RasterImageFormat::PNG {
        return None;
    }
    let decoded = decode_png(Cursor::new(strike.data)).ok()?;
    if decoded.width == 0 || decoded.height == 0 {
        return None;
    }

    let strike_ppem = f32::from(strike.pixels_per_em.max(1));
    let scale = f32::from(pixel_size) / strike_ppem;
    let dst_w = ((decoded.width as f32) * scale)
        .round()
        .clamp(1.0, MAX_COLOR_GLYPH_DIM as f32) as u32;
    let dst_h = ((decoded.height as f32) * scale)
        .round()
        .clamp(1.0, MAX_COLOR_GLYPH_DIM as f32) as u32;

    let pixels = if dst_w == decoded.width && dst_h == decoded.height {
        Arc::from(decoded.pixels)
    } else {
        Arc::from(resample_argb(
            &decoded.pixels,
            decoded.width,
            decoded.height,
            dst_w,
            dst_h,
        ))
    };

    let left = (f32::from(strike.x) * scale).round() as i32;
    // ttf-parser gives `y` as the image's bottom edge above the baseline
    // (CBDT bearingY minus height, sbix's origin), so the top is that plus
    // the height.
    let top = ((f32::from(strike.y) + f32::from(strike.height)) * scale).round() as i32;

    Some(ColorGlyphBitmap {
        width: dst_w,
        height: dst_h,
        left,
        top,
        pixels,
        uses_foreground: false,
    })
}

/// Area-averaging / bilinear resampler for premultiplied ARGB color bitmaps.
fn resample_argb(src: &[u32], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u32> {
    let mut out = vec![0u32; (dw as usize) * (dh as usize)];
    let x_ratio = sw as f32 / dw as f32;
    let y_ratio = sh as f32 / dh as f32;

    for dy in 0..dh {
        let sy0 = (dy as f32) * y_ratio;
        let sy1 = ((dy + 1) as f32) * y_ratio;
        let iy0 = (sy0.floor() as u32).min(sh - 1);
        let iy1 = (sy1.ceil() as u32).clamp(iy0 + 1, sh);

        for dx in 0..dw {
            let sx0 = (dx as f32) * x_ratio;
            let sx1 = ((dx + 1) as f32) * x_ratio;
            let ix0 = (sx0.floor() as u32).min(sw - 1);
            let ix1 = (sx1.ceil() as u32).clamp(ix0 + 1, sw);

            let mut sa = 0.0f32;
            let mut sr = 0.0f32;
            let mut sg = 0.0f32;
            let mut sb = 0.0f32;
            let mut weight_sum = 0.0f32;

            for sy in iy0..iy1 {
                let wy = ((sy + 1) as f32).min(sy1) - (sy as f32).max(sy0);
                let wy = wy.max(0.0);
                let row = (sy as usize) * (sw as usize);
                for sx in ix0..ix1 {
                    let wx = ((sx + 1) as f32).min(sx1) - (sx as f32).max(sx0);
                    let w = wx.max(0.0) * wy;
                    if w <= 0.0 {
                        continue;
                    }
                    let p = src[row + sx as usize];
                    sa += ((p >> 24) & 0xff) as f32 * w;
                    sr += ((p >> 16) & 0xff) as f32 * w;
                    sg += ((p >> 8) & 0xff) as f32 * w;
                    sb += (p & 0xff) as f32 * w;
                    weight_sum += w;
                }
            }

            if weight_sum > 0.0 {
                let inv = 1.0 / weight_sum;
                let a = (sa * inv).round().clamp(0.0, 255.0) as u32;
                let r = (sr * inv).round().clamp(0.0, 255.0) as u32;
                let g = (sg * inv).round().clamp(0.0, 255.0) as u32;
                let b = (sb * inv).round().clamp(0.0, 255.0) as u32;
                out[(dy as usize) * (dw as usize) + dx as usize] =
                    (a << 24) | (r << 16) | (g << 8) | b;
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// COLR v0 & v1 vector color glyph painter
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Affine {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    e: f32,
    f: f32,
}

impl Affine {
    const fn from_ttf(t: Transform) -> Self {
        Self {
            a: t.a,
            b: t.b,
            c: t.c,
            d: t.d,
            e: t.e,
            f: t.f,
        }
    }

    fn concat(self, rhs: Self) -> Self {
        Self {
            a: self.a * rhs.a + self.c * rhs.b,
            b: self.b * rhs.a + self.d * rhs.b,
            c: self.a * rhs.c + self.c * rhs.d,
            d: self.b * rhs.c + self.d * rhs.d,
            e: self.a * rhs.e + self.c * rhs.f + self.e,
            f: self.b * rhs.e + self.d * rhs.f + self.f,
        }
    }

    #[inline]
    fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    fn invert(self) -> Option<Self> {
        let det = self.a * self.d - self.b * self.c;
        if det.abs() < 1e-12 {
            return None;
        }
        let inv = 1.0 / det;
        Some(Self {
            a: self.d * inv,
            b: -self.b * inv,
            c: -self.c * inv,
            d: self.a * inv,
            e: (self.c * self.f - self.d * self.e) * inv,
            f: (self.b * self.e - self.a * self.f) * inv,
        })
    }
}

struct AffineOutline<'a> {
    path: &'a mut Path,
    xf: Affine,
}

impl OutlineBuilder for AffineOutline<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let (px, py) = self.xf.apply(x, y);
        self.path.move_to(px, py);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let (px, py) = self.xf.apply(x, y);
        self.path.line_to(px, py);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (p1x, p1y) = self.xf.apply(x1, y1);
        let (px, py) = self.xf.apply(x, y);
        self.path.quad_to(p1x, p1y, px, py);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        let (p1x, p1y) = self.xf.apply(x1, y1);
        let (p2x, p2y) = self.xf.apply(x2, y2);
        let (px, py) = self.xf.apply(x, y);
        self.path.cubic_to(p1x, p1y, p2x, p2y, px, py);
    }

    fn close(&mut self) {
        self.path.close();
    }
}

fn rasterize_colr(
    face: &Face<'_>,
    glyph: GlyphId,
    pixel_size: u16,
    foreground: u32,
    filler: &mut PathFiller,
    mask_scratch: &mut AlphaMask,
) -> Option<ColorGlyphBitmap> {
    let scale = f32::from(pixel_size) / f32::from(face.units_per_em().max(1));

    // Determine bounding box from COLR clip_box, glyph bbox, or font metrics.
    let (x_min, y_min, x_max, y_max) = if let Some(colr) = face.tables().colr
        && let Some(cb) = colr.clip_box(glyph, face.variation_coordinates())
    {
        (cb.x_min, cb.y_min, cb.x_max, cb.y_max)
    } else if let Some(bb) = face.glyph_bounding_box(glyph) {
        (
            f32::from(bb.x_min),
            f32::from(bb.y_min),
            f32::from(bb.x_max),
            f32::from(bb.y_max),
        )
    } else {
        let adv = f32::from(face.glyph_hor_advance(glyph).unwrap_or(face.units_per_em()));
        (
            0.0,
            f32::from(face.descender()),
            adv,
            f32::from(face.ascender()),
        )
    };

    let left = (x_min * scale).floor() as i32 - 1;
    let right = (x_max * scale).ceil() as i32 + 1;
    let bottom = (y_min * scale).floor() as i32 - 1;
    let top = (y_max * scale).ceil() as i32 + 1;
    let width = right
        .saturating_sub(left)
        .clamp(0, MAX_COLOR_GLYPH_DIM as i32) as u32;
    let height = top
        .saturating_sub(bottom)
        .clamp(0, MAX_COLOR_GLYPH_DIM as i32) as u32;
    if width == 0 || height == 0 {
        return None;
    }

    let base_xf = Affine {
        a: scale,
        b: 0.0,
        c: 0.0,
        d: -scale,
        e: -left as f32,
        f: top as f32,
    };

    let fg_a = ((foreground >> 24) & 0xff) as u8;
    let fg_color = if fg_a == 0 {
        RgbaColor::new(255, 255, 255, 255)
    } else {
        let unpre = |c: u32| ((c * 255 + u32::from(fg_a) / 2) / u32::from(fg_a)).min(255) as u8;
        RgbaColor::new(
            unpre((foreground >> 16) & 0xff),
            unpre((foreground >> 8) & 0xff),
            unpre(foreground & 0xff),
            fg_a,
        )
    };

    let mut painter = ColrPainter {
        face,
        width,
        height,
        filler,
        mask_scratch,
        fg_color,
        uses_foreground: false,
        current_path: Path::new(),
        transforms: vec![base_xf],
        clips: Vec::new(),
        clip_overflow: 0,
        layers: vec![Layer {
            pixels: vec![0u32; (width as usize) * (height as usize)],
            mode: CompositeMode::SourceOver,
        }],
    };

    face.paint_color_glyph(glyph, 0, fg_color, &mut painter)?;
    let uses_foreground = painter.uses_foreground;
    let root = painter.layers.into_iter().next()?;
    Some(ColorGlyphBitmap {
        width,
        height,
        left,
        top,
        pixels: Arc::from(root.pixels),
        uses_foreground,
    })
}

struct Layer {
    pixels: Vec<u32>,
    mode: CompositeMode,
}

struct ColrPainter<'a, 'b> {
    face: &'a Face<'a>,
    width: u32,
    height: u32,
    filler: &'b mut PathFiller,
    mask_scratch: &'b mut AlphaMask,
    fg_color: RgbaColor,
    uses_foreground: bool,
    current_path: Path,
    transforms: Vec<Affine>,
    /// At most [`MAX_CLIPS`] masks (each `width × height`, up to 256 KB).
    clips: Vec<Vec<u8>>,
    /// Clips pushed past [`MAX_CLIPS`]: while any are open, nothing paints.
    clip_overflow: usize,
    layers: Vec<Layer>,
}

/// Nested COLR clips kept as masks, so a hostile paint graph costs at most
/// `MAX_CLIPS` × 256 KB however deep it nests.
const MAX_CLIPS: usize = 16;

impl<'a> ColrPainter<'a, '_> {
    fn note_color(&mut self, color: RgbaColor) {
        if color.red == self.fg_color.red
            && color.green == self.fg_color.green
            && color.blue == self.fg_color.blue
        {
            self.uses_foreground = true;
        }
    }
    fn current_xf(&self) -> Affine {
        self.transforms
            .last()
            .copied()
            .expect("COLR transform stack keeps its base matrix")
    }

    fn rasterize_current_path(&mut self) -> Vec<u8> {
        self.mask_scratch.resize(self.width, self.height);
        self.filler.fill_mask_transformed(
            &self.current_path,
            Transform2D::IDENTITY,
            self.mask_scratch,
        );
        self.mask_scratch.pixels().to_vec()
    }

    fn combined_mask(&mut self) -> Vec<u8> {
        let mut mask = if self.current_path.is_empty() {
            vec![255u8; (self.width as usize) * (self.height as usize)]
        } else {
            self.rasterize_current_path()
        };
        for clip in &self.clips {
            for (m, &c) in mask.iter_mut().zip(clip.iter()) {
                *m = ((u16::from(*m) * u16::from(c) + 127) / 255) as u8;
            }
        }
        mask
    }
}

impl<'a> Painter<'a> for ColrPainter<'a, '_> {
    fn outline_glyph(&mut self, glyph_id: GlyphId) {
        self.current_path.clear();
        let xf = self.current_xf();
        let mut builder = AffineOutline {
            path: &mut self.current_path,
            xf,
        };
        let _ = self.face.outline_glyph(glyph_id, &mut builder);
    }

    fn paint(&mut self, paint: Paint<'a>) {
        if self.clip_overflow > 0 {
            return;
        }
        let mask = self.combined_mask();
        let xf = self.current_xf();
        let inv_xf = xf.invert();
        let w = self.width;
        let h = self.height;
        let Some(target) = self.layers.last_mut() else {
            return;
        };

        match paint {
            Paint::Solid(color) => {
                for (dst, &cov) in target.pixels.iter_mut().zip(mask.iter()) {
                    if cov == 0 {
                        continue;
                    }
                    let src = premultiply_rgba(color, cov);
                    *dst = crate::over(src, *dst);
                }
                self.note_color(color);
            }
            Paint::LinearGradient(grad) => {
                let stops = collect_stops(grad.stops(0, &[]));
                if stops.is_empty() {
                    return;
                }
                paint_linear_gradient(&mut target.pixels, &mask, w, h, inv_xf, &grad, &stops);
                for stop in &stops {
                    self.note_color(stop.color);
                }
            }
            Paint::RadialGradient(grad) => {
                let stops = collect_stops(grad.stops(0, &[]));
                if stops.is_empty() {
                    return;
                }
                paint_radial_gradient(&mut target.pixels, &mask, w, h, inv_xf, &grad, &stops);
                for stop in &stops {
                    self.note_color(stop.color);
                }
            }
            Paint::SweepGradient(grad) => {
                let stops = collect_stops(grad.stops(0, &[]));
                if stops.is_empty() {
                    return;
                }
                paint_sweep_gradient(&mut target.pixels, &mask, w, h, inv_xf, &grad, &stops);
                for stop in &stops {
                    self.note_color(stop.color);
                }
            }
        }
    }

    fn push_clip(&mut self) {
        if self.clips.len() >= MAX_CLIPS {
            self.clip_overflow += 1;
            return;
        }
        let mask = self.rasterize_current_path();
        self.clips.push(mask);
    }

    fn push_clip_box(&mut self, clipbox: ClipBox) {
        if self.clips.len() >= MAX_CLIPS {
            self.clip_overflow += 1;
            return;
        }
        let xf = self.current_xf();
        let corners = [
            xf.apply(clipbox.x_min, clipbox.y_min),
            xf.apply(clipbox.x_max, clipbox.y_min),
            xf.apply(clipbox.x_max, clipbox.y_max),
            xf.apply(clipbox.x_min, clipbox.y_max),
        ];
        let min_x = corners
            .iter()
            .map(|c| c.0)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .clamp(0.0, self.width as f32) as u32;
        let max_x = corners
            .iter()
            .map(|c| c.0)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .clamp(0.0, self.width as f32) as u32;
        let min_y = corners
            .iter()
            .map(|c| c.1)
            .fold(f32::INFINITY, f32::min)
            .floor()
            .clamp(0.0, self.height as f32) as u32;
        let max_y = corners
            .iter()
            .map(|c| c.1)
            .fold(f32::NEG_INFINITY, f32::max)
            .ceil()
            .clamp(0.0, self.height as f32) as u32;

        let mut mask = vec![0u8; (self.width as usize) * (self.height as usize)];
        for y in min_y..max_y {
            let row = (y as usize) * (self.width as usize);
            for x in min_x..max_x {
                mask[row + x as usize] = 255;
            }
        }
        self.clips.push(mask);
    }

    fn pop_clip(&mut self) {
        if self.clip_overflow > 0 {
            self.clip_overflow -= 1;
            return;
        }
        self.clips.pop();
    }

    fn push_layer(&mut self, mode: CompositeMode) {
        if self.layers.len() >= 16 {
            return;
        }
        self.layers.push(Layer {
            pixels: vec![0u32; (self.width as usize) * (self.height as usize)],
            mode,
        });
    }

    fn pop_layer(&mut self) {
        if self.layers.len() <= 1 {
            return;
        }
        let Some(top) = self.layers.pop() else {
            return;
        };
        let Some(dst) = self.layers.last_mut() else {
            return;
        };
        for (d, &s) in dst.pixels.iter_mut().zip(top.pixels.iter()) {
            *d = composite_pixel(s, *d, top.mode);
        }
    }

    fn push_transform(&mut self, transform: Transform) {
        let next = self.current_xf().concat(Affine::from_ttf(transform));
        self.transforms.push(next);
    }

    fn pop_transform(&mut self) {
        if self.transforms.len() > 1 {
            self.transforms.pop();
        }
    }
}

// ---------------------------------------------------------------------------
// Gradients & Compositing helpers
// ---------------------------------------------------------------------------

fn collect_stops(iter: impl Iterator<Item = ColorStop>) -> Vec<ColorStop> {
    let mut stops: Vec<ColorStop> = iter.collect();
    stops.sort_by(|a, b| a.stop_offset.total_cmp(&b.stop_offset));
    stops
}

fn extend_t(t: f32, extend: GradientExtend) -> f32 {
    match extend {
        GradientExtend::Pad => t.clamp(0.0, 1.0),
        GradientExtend::Repeat => t.rem_euclid(1.0),
        GradientExtend::Reflect => {
            let r = t.rem_euclid(2.0);
            if r > 1.0 { 2.0 - r } else { r }
        }
    }
}

fn sample_stops(stops: &[ColorStop], t: f32, extend: GradientExtend) -> RgbaColor {
    let [first, .., last] = stops else {
        return stops
            .first()
            .map_or(RgbaColor::new(0, 0, 0, 0), |stop| stop.color);
    };
    let min_o = first.stop_offset;
    let max_o = last.stop_offset;
    let span = max_o - min_o;
    if span.abs() < 1e-6 {
        return last.color;
    }
    let norm = extend_t((t - min_o) / span, extend);
    let target = min_o + norm * span;

    for pair in stops.windows(2) {
        if target <= pair[1].stop_offset {
            let seg = (pair[1].stop_offset - pair[0].stop_offset).max(1e-6);
            let f = ((target - pair[0].stop_offset) / seg).clamp(0.0, 1.0);
            return lerp_rgba(pair[0].color, pair[1].color, f);
        }
    }
    last.color
}

fn lerp_rgba(a: RgbaColor, b: RgbaColor, t: f32) -> RgbaColor {
    let inv = 1.0 - t;
    RgbaColor::new(
        (f32::from(a.red) * inv + f32::from(b.red) * t).round() as u8,
        (f32::from(a.green) * inv + f32::from(b.green) * t).round() as u8,
        (f32::from(a.blue) * inv + f32::from(b.blue) * t).round() as u8,
        (f32::from(a.alpha) * inv + f32::from(b.alpha) * t).round() as u8,
    )
}

fn premultiply_rgba(c: RgbaColor, cov: u8) -> u32 {
    let a = (u32::from(c.alpha) * u32::from(cov) + 127) / 255;
    if a == 0 {
        return 0;
    }
    let r = (u32::from(c.red) * a + 127) / 255;
    let g = (u32::from(c.green) * a + 127) / 255;
    let b = (u32::from(c.blue) * a + 127) / 255;
    (a << 24) | (r << 16) | (g << 8) | b
}

fn paint_linear_gradient(
    pixels: &mut [u32],
    mask: &[u8],
    w: u32,
    h: u32,
    inv_xf: Option<Affine>,
    grad: &LinearGradient<'_>,
    stops: &[ColorStop],
) {
    let Some(inv) = inv_xf else { return };
    // Project p0->p1 perpendicular to p0->p2 per COLRv1 spec.
    let dx = grad.x1 - grad.x0;
    let dy = grad.y1 - grad.y0;
    let len_sq = dx * dx + dy * dy;
    if len_sq < 1e-6 {
        return;
    }
    for y in 0..h {
        let row = (y as usize) * (w as usize);
        for x in 0..w {
            let cov = mask[row + x as usize];
            if cov == 0 {
                continue;
            }
            let (fx, fy) = inv.apply(x as f32 + 0.5, y as f32 + 0.5);
            let t = ((fx - grad.x0) * dx + (fy - grad.y0) * dy) / len_sq;
            let color = sample_stops(stops, t, grad.extend);
            let src = premultiply_rgba(color, cov);
            pixels[row + x as usize] = crate::over(src, pixels[row + x as usize]);
        }
    }
}

fn paint_radial_gradient(
    pixels: &mut [u32],
    mask: &[u8],
    w: u32,
    h: u32,
    inv_xf: Option<Affine>,
    grad: &RadialGradient<'_>,
    stops: &[ColorStop],
) {
    let Some(inv) = inv_xf else { return };
    let dx = grad.x1 - grad.x0;
    let dy = grad.y1 - grad.y0;
    let dr = grad.r1 - grad.r0;
    let a = dx * dx + dy * dy - dr * dr;

    for y in 0..h {
        let row = (y as usize) * (w as usize);
        for x in 0..w {
            let cov = mask[row + x as usize];
            if cov == 0 {
                continue;
            }
            let (fx, fy) = inv.apply(x as f32 + 0.5, y as f32 + 0.5);
            let px = fx - grad.x0;
            let py = fy - grad.y0;
            let b = -2.0 * (px * dx + py * dy + grad.r0 * dr);
            let c = px * px + py * py - grad.r0 * grad.r0;

            let t = if a.abs() < 1e-6 {
                if b.abs() < 1e-6 {
                    continue;
                }
                -c / b
            } else {
                let disc = b * b - 4.0 * a * c;
                if disc < 0.0 {
                    continue;
                }
                let root = disc.sqrt();
                let t1 = (-b + root) / (2.0 * a);
                let t2 = (-b - root) / (2.0 * a);
                if grad.r0 + t1 * dr >= 0.0 {
                    t1
                } else if grad.r0 + t2 * dr >= 0.0 {
                    t2
                } else {
                    continue;
                }
            };

            let color = sample_stops(stops, t, grad.extend);
            let src = premultiply_rgba(color, cov);
            pixels[row + x as usize] = crate::over(src, pixels[row + x as usize]);
        }
    }
}

fn paint_sweep_gradient(
    pixels: &mut [u32],
    mask: &[u8],
    w: u32,
    h: u32,
    inv_xf: Option<Affine>,
    grad: &SweepGradient<'_>,
    stops: &[ColorStop],
) {
    let Some(inv) = inv_xf else { return };
    let span = grad.end_angle - grad.start_angle;
    if span.abs() < 1e-6 {
        return;
    }
    for y in 0..h {
        let row = (y as usize) * (w as usize);
        for x in 0..w {
            let cov = mask[row + x as usize];
            if cov == 0 {
                continue;
            }
            let (fx, fy) = inv.apply(x as f32 + 0.5, y as f32 + 0.5);
            let angle = (fy - grad.center_y)
                .atan2(fx - grad.center_x)
                .to_degrees()
                .rem_euclid(360.0);
            let t = (angle - grad.start_angle) / span;
            let color = sample_stops(stops, t, grad.extend);
            let src = premultiply_rgba(color, cov);
            pixels[row + x as usize] = crate::over(src, pixels[row + x as usize]);
        }
    }
}

fn composite_pixel(src: u32, dst: u32, mode: CompositeMode) -> u32 {
    match mode {
        CompositeMode::Clear => 0,
        CompositeMode::Source => src,
        CompositeMode::Destination => dst,
        CompositeMode::SourceOver => crate::over(src, dst),
        CompositeMode::DestinationOver => crate::over(dst, src),
        CompositeMode::SourceIn => scale_pixel(src, (dst >> 24) & 0xff),
        CompositeMode::DestinationIn => scale_pixel(dst, (src >> 24) & 0xff),
        CompositeMode::SourceOut => scale_pixel(src, 255 - ((dst >> 24) & 0xff)),
        CompositeMode::DestinationOut => scale_pixel(dst, 255 - ((src >> 24) & 0xff)),
        CompositeMode::Plus => {
            let a = (((src >> 24) & 0xff) + ((dst >> 24) & 0xff)).min(255);
            let r = (((src >> 16) & 0xff) + ((dst >> 16) & 0xff)).min(255);
            let g = (((src >> 8) & 0xff) + ((dst >> 8) & 0xff)).min(255);
            let b = ((src & 0xff) + (dst & 0xff)).min(255);
            (a << 24) | (r << 16) | (g << 8) | b
        }
        CompositeMode::Multiply => blend_separable(src, dst, |s, d| s * d),
        CompositeMode::Screen => blend_separable(src, dst, |s, d| s + d - s * d),
        CompositeMode::Darken => blend_separable(src, dst, f32::min),
        CompositeMode::Lighten => blend_separable(src, dst, f32::max),
        CompositeMode::Difference => blend_separable(src, dst, |s, d| (s - d).abs()),
        CompositeMode::Exclusion => blend_separable(src, dst, |s, d| s + d - 2.0 * s * d),
        CompositeMode::Overlay => blend_separable(src, dst, |s, d| {
            if d < 0.5 {
                2.0 * s * d
            } else {
                1.0 - 2.0 * (1.0 - s) * (1.0 - d)
            }
        }),
        _ => crate::over(src, dst),
    }
}

fn scale_pixel(p: u32, alpha: u32) -> u32 {
    if alpha == 0 {
        return 0;
    }
    if alpha == 255 {
        return p;
    }
    let a = (((p >> 24) & 0xff) * alpha + 127) / 255;
    let r = (((p >> 16) & 0xff) * alpha + 127) / 255;
    let g = (((p >> 8) & 0xff) * alpha + 127) / 255;
    let b = ((p & 0xff) * alpha + 127) / 255;
    (a << 24) | (r << 16) | (g << 8) | b
}

fn blend_separable(src: u32, dst: u32, f: impl Fn(f32, f32) -> f32) -> u32 {
    let sa = ((src >> 24) & 0xff) as f32 / 255.0;
    let da = ((dst >> 24) & 0xff) as f32 / 255.0;
    if sa <= 0.0 {
        return dst;
    }
    if da <= 0.0 {
        return src;
    }
    let out_a = sa + da - sa * da;
    let chan = |shift: u32| -> u32 {
        let sc = ((src >> shift) & 0xff) as f32 / 255.0;
        let dc = ((dst >> shift) & 0xff) as f32 / 255.0;
        let blended = f(sc / sa, dc / da);
        let out = (1.0 - da) * sc + (1.0 - sa) * dc + sa * da * blended;
        (out * 255.0).round().clamp(0.0, 255.0) as u32
    };
    let a = (out_a * 255.0).round().clamp(0.0, 255.0) as u32;
    (a << 24) | (chan(16) << 16) | (chan(8) << 8) | chan(0)
}
