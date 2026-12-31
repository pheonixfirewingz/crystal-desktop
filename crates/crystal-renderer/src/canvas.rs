//! The software canvas: clipped drawing into a pixel buffer.

use crate::blend::{
    GammaLut, bilinear_mix, bilinear_sample, gamma_lut, over_saturating, window_span,
};
use crate::coverage::{
    CornerMask, RoundedAxes, clamped_distance_corners, erfc_approx, len2, rounded_coverage,
};
use crate::path::{self, CornerRadii, InnerStroke, Path, Transform2D};
use crate::pixels::Pixels;
use crate::{
    BlurCache, Rect, image, over, over_color, over_row, over_span, round_byte, scale_argb,
    with_row_scratch,
};

/// Pairs of text colour and backdrop a [`GlyphBlend`] remembers.
const GLYPH_TABLES: usize = 8;
/// No blended pixel: a channel cannot exceed the alpha.
const UNKNOWN: u32 = 0x00ff_ffff;

/// Linear-light blending of text, remembering its results: a line's glyphs
/// have the same few hundred coverages over one flat backdrop, and working
/// one out takes a dozen float operations.
struct GlyphBlend {
    /// The colour and backdrop of each table.
    keys: [(u32, u32); GLYPH_TABLES],
    /// Per table, the blended pixel at each coverage, or [`UNKNOWN`]. Empty
    /// until text is first drawn.
    tables: Vec<[u32; 256]>,
    last: usize,
    /// The table the next new pair replaces.
    next: usize,
}

thread_local! {
    static GLYPH_BLEND: std::cell::RefCell<GlyphBlend> = const {
        std::cell::RefCell::new(GlyphBlend {
            keys: [(0, 0); GLYPH_TABLES],
            tables: Vec::new(),
            last: 0,
            next: 0,
        })
    };
}

impl GlyphBlend {
    /// The table of `color` over `under`.
    fn table(&mut self, color: u32, under: u32) -> &mut [u32; 256] {
        if self.tables.is_empty() {
            self.tables.resize(GLYPH_TABLES, [UNKNOWN; 256]);
        }
        let key = (color, under);
        if self.keys[self.last] != key {
            self.last = self
                .keys
                .iter()
                .position(|&kept| kept == key)
                .unwrap_or_else(|| {
                    let slot = self.next;
                    self.next = (slot + 1) % GLYPH_TABLES;
                    self.keys[slot] = key;
                    self.tables[slot] = [UNKNOWN; 256];
                    slot
                });
        }
        &mut self.tables[self.last]
    }
}

/// A premultiplied text colour, ready to blend in linear light.
struct Ink {
    lut: &'static GammaLut,
    color: u32,
    linear: [f32; 3],
    alpha: f32,
}

/// The channels of `pixel` before they were multiplied by `alpha`.
#[inline]
fn unpremultiply(pixel: u32, alpha: u32) -> [usize; 3] {
    [16, 8, 0].map(|shift| {
        let channel = (pixel >> shift) & 255;
        if alpha == 255 {
            channel as usize
        } else {
            ((channel * 255 + alpha / 2) / alpha).min(255) as usize
        }
    })
}

impl Ink {
    /// `None` for a transparent colour.
    fn new(color: u32) -> Option<Self> {
        let alpha = color >> 24;
        let lut = gamma_lut();
        (alpha != 0).then(|| Self {
            lut,
            color,
            linear: unpremultiply(color, alpha).map(|channel| lut.to_linear[channel]),
            alpha: alpha as f32 / 255.0,
        })
    }

    /// The colour at `coverage` over `under`, exactly either at the ends.
    #[inline]
    fn over(&self, under: u32, coverage: u8) -> u32 {
        if coverage == 0 {
            return under;
        }
        if coverage == 255 && self.color >> 24 == 255 {
            return self.color;
        }
        self.blend(under, coverage)
    }

    #[inline]
    fn blend(&self, under: u32, coverage: u8) -> u32 {
        let premultiply = |[red, green, blue]: [u32; 3], alpha: u32| {
            let channel = |value: u32| (value * alpha + 127) / 255;
            (alpha << 24) | (channel(red) << 16) | (channel(green) << 8) | channel(blue)
        };
        let alpha = (f32::from(coverage) / 255.0) * self.alpha;
        let da = under >> 24;
        if da == 0 {
            let source = unpremultiply(self.color, self.color >> 24).map(|channel| channel as u32);
            return premultiply(source, (alpha * 255.0 + 0.5).clamp(0.0, 255.0) as u32);
        }
        let from = unpremultiply(under, da).map(|channel| self.lut.to_linear[channel]);
        let to = self.linear;
        let inv = 1.0 - alpha;
        if da == 255 {
            let [red, green, blue] =
                [0, 1, 2].map(|i| u32::from(self.lut.srgb(to[i] * alpha + from[i] * inv)));
            return 0xff00_0000 | (red << 16) | (green << 8) | blue;
        }
        let da = da as f32 / 255.0;
        let out_alpha = alpha + da * inv;
        if out_alpha <= 0.0 {
            return 0;
        }
        let inv_out = 1.0 / out_alpha;
        let rgb = [0, 1, 2].map(|i| {
            u32::from(
                self.lut
                    .srgb((to[i] * alpha + from[i] * da * inv) * inv_out),
            )
        });
        premultiply(rgb, (out_alpha * 255.0 + 0.5).clamp(0.0, 255.0) as u32)
    }
}

/// Shapes with fewer rows or columns than this between their corners are
/// drawn in one piece.
const MIN_SPLIT_ROWS: u32 = 16;
/// How far into a shape its 1px inner stroke can reach along a straight side.
const STROKE_REACH: u32 = 2;

/// Splits `rect` into the rows holding its top corners, the rows between,
/// which have straight sides, and the rows holding its bottom corners. The
/// outer bands keep a pixel of margin for the ends of an inner stroke.
fn corner_bands(rect: Rect, radii: CornerRadii) -> (Rect, Rect, Rect) {
    let radii = radii.clamp_to(rect.width as f32, rect.height as f32);
    let rows = |a: f32, b: f32| a.max(b).ceil() as u32 + STROKE_REACH;
    let top = rows(radii.top_left, radii.top_right).min(rect.height);
    let bottom = rows(radii.bottom_left, radii.bottom_right).min(rect.height - top);
    let band = |from: u32, height: u32| Rect {
        y: rect.y.saturating_add(from as i32),
        height,
        ..rect
    };
    (
        band(0, top),
        band(top, rect.height - top - bottom),
        band(rect.height - bottom, bottom),
    )
}

pub struct Canvas<'a> {
    pub(crate) pixels: Pixels<'a>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) clip: Rect,
    /// Multiplies the image blits (`blit_xrgb`, `blit_argb`,
    /// `blit_window_buffer`, and the scaled and resampled blits); 255
    /// draws them as they are. Fills, shapes, glass, and text ignore it.
    pub(crate) opacity: u8,
    /// When set, `glass_backdrop` and `glass_backdrop_from_cache` clamp
    /// opposing-brightness backdrop pixels so text on this [`crate::Side`]
    /// stays WCAG AA legible over any underlying window.
    pub(crate) glass_side: Option<crate::Side>,
}

impl std::fmt::Debug for Canvas<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Canvas")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("clip", &self.clip)
            .field("opacity", &self.opacity)
            .finish()
    }
}

impl<'a> Canvas<'a> {
    /// Creates a canvas backed by `pixels` with dimensions `width × height`.
    ///
    /// # Panics
    ///
    /// Panics if `pixels.len() != width as usize * height as usize`.
    #[must_use]
    pub fn new(pixels: &'a mut [u32], width: u32, height: u32) -> Self {
        let expected = width as usize * height as usize;
        assert_eq!(
            pixels.len(),
            expected,
            "canvas buffer length {} does not match {width}x{height} ({expected} pixels)",
            pixels.len(),
        );
        Self {
            pixels: Pixels::new(pixels, width),
            width,
            height,
            clip: Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            opacity: 255,
            glass_side: None,
        }
    }
    /// Restricts every following operation to `rect` (within the canvas).
    /// Compositors redraw only damaged regions this way.
    pub fn set_clip(&mut self, rect: Rect) {
        self.clip = rect.intersect(self.bounds()).unwrap_or(Rect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        });
    }
    pub fn clip(&self) -> Rect {
        self.clip
    }
    /// The part of the `width × height` rectangle at `(x, y)` inside the
    /// clip, or `None` when nothing of it is drawn.
    fn clipped(&self, x: i32, y: i32, width: u32, height: u32) -> Option<Rect> {
        Rect {
            x,
            y,
            width,
            height,
        }
        .intersect(self.clip)
    }
    /// Sets the opacity the following image blits are drawn with (see
    /// the `opacity` field); callers reset it to 255 when done.
    pub fn set_opacity(&mut self, opacity: u8) {
        self.opacity = opacity;
    }

    /// Sets the adaptive [`crate::Side`] for per-pixel glass backdrop contrast
    /// clamping (`None` disables clamping).
    pub fn set_glass_side(&mut self, side: Option<crate::Side>) {
        self.glass_side = side;
    }
    pub fn opacity(&self) -> u8 {
        self.opacity
    }
    /// `source` multiplied by the opacity, over the canvas; XRGB sources
    /// are opaque before the multiply.
    fn blit_faded(&mut self, x: i32, y: i32, width: u32, height: u32, source: &[u32], argb: bool) {
        let Some(target) = self.clipped(x, y, width, height) else {
            return;
        };
        let opacity = self.opacity;
        if opacity == 0 {
            return;
        }
        let opaque = if argb { 0 } else { 0xff00_0000 };
        let source_x = (i64::from(target.x) - i64::from(x)) as usize;
        let source_y = (i64::from(target.y) - i64::from(y)) as usize;
        let span = target.width as usize;
        let pixels = self.pixels.area(target);
        for row in 0..target.height as usize {
            let src = (source_y + row) * width as usize + source_x;
            let dst = (target.y as usize + row) * self.width as usize + target.x as usize;
            for (pixel, &source) in pixels[dst..dst + span]
                .iter_mut()
                .zip(&source[src..src + span])
            {
                *pixel = over(scale_argb(source | opaque, opacity), *pixel);
            }
        }
    }
    /// The canvas size in pixels.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    /// The pixels, for drawing code that takes a raw buffer (text).
    pub fn pixels_mut(&mut self) -> &mut [u32] {
        self.pixels.area(self.bounds())
    }
    pub(crate) fn bounds(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }
    }
    /// Draws on `pixels`, whose clip is `area` cleared to `color` first.
    ///
    /// The clear is not written on its own: flat layers over all or part of
    /// it are combined first, so a window's background costs one write per
    /// pixel however many layers it has.
    ///
    /// # Panics
    ///
    /// Panics if `pixels.len() != width as usize * height as usize`.
    pub fn draw_over(
        pixels: &'a mut [u32],
        (width, height): (u32, u32),
        area: Rect,
        color: u32,
        draw: impl FnOnce(&mut Self),
    ) {
        let mut canvas = Self::new(pixels, width, height);
        canvas.set_clip(area);
        if canvas.clip.width > 0 && canvas.clip.height > 0 {
            canvas.pixels.set(canvas.clip, color);
        }
        draw(&mut canvas);
        canvas.pixels.finish();
    }
    pub fn fill(&mut self, rect: Rect, argb: u32) {
        let Some(r) = rect.intersect(self.clip) else {
            return;
        };
        self.fill_area(r, argb);
    }
    /// Evaluates a built-in procedural wallpaper mapped over `bounds` directly
    /// into the clipped damage area without requiring a full-screen pixel
    /// buffer.
    pub fn procedural_wallpaper(&mut self, preset: crate::ProceduralWallpaper, bounds: Rect) {
        let Some(target) = self.clipped(bounds.x, bounds.y, bounds.width, bounds.height) else {
            return;
        };
        preset.fill_rect(self.pixels.area(target), self.width, bounds, target);
    }

    /// Fills `area` (inside the clip).
    fn fill_area(&mut self, area: Rect, argb: u32) {
        if self.pixels.take_pending(area).is_some() {
            self.pixels.set(area, argb);
            return;
        }
        let stride = self.width as usize;
        let pixels = self.pixels.area(area);
        for y in area.y as usize..area.y as usize + area.height as usize {
            let start = y * stride + area.x as usize;
            pixels[start..start + area.width as usize].fill(argb);
        }
    }
    pub fn blend(&mut self, rect: Rect, src: u32) {
        let Some(r) = rect.intersect(self.clip) else {
            return;
        };
        self.blend_area(r, src);
    }
    /// Blends `src` over `area` (inside the clip).
    fn blend_area(&mut self, area: Rect, src: u32) {
        match src >> 24 {
            0 => {}
            255 => self.fill_area(area, src),
            _ => {
                let stride = self.width as usize;
                for &part in self.pixels.blend_pending(area, src).as_slice() {
                    let pixels = self.pixels.area(part);
                    for y in part.y as usize..part.y as usize + part.height as usize {
                        let start = y * stride + part.x as usize;
                        over_color(&mut pixels[start..start + part.width as usize], src);
                    }
                }
            }
        }
    }
    /// Runs `draw` with the clip narrowed to `band`, unless they are apart.
    fn within(&mut self, band: Rect, draw: impl FnOnce(&mut Self)) {
        let clip = self.clip;
        if let Some(narrowed) = clip.intersect(band) {
            self.clip = narrowed;
            draw(self);
            self.clip = clip;
        }
    }
    /// Fills a rounded rectangle whose row `y` has the colour `row_color(y)`,
    /// `None` meaning `color` throughout. Only the rows with a corner need
    /// coverage; the rows between are plain spans.
    pub(crate) fn fill_rounded(
        &mut self,
        rect: Rect,
        radii: CornerRadii,
        color: u32,
        row_color: Option<&dyn Fn(i32) -> u32>,
    ) {
        if rect.intersect(self.clip).is_none() {
            return;
        }
        let (top, middle, bottom) = corner_bands(rect, radii);
        let path_band = |canvas: &mut Self| {
            path::with_scratch(|path, filler| {
                path.push_rounded_rect(rect, radii);
                match row_color {
                    Some(row_color) => {
                        filler.fill_canvas_rows(path, Transform2D::IDENTITY, canvas, row_color);
                    }
                    None => filler.fill_canvas(path, canvas, color),
                }
            });
        };
        if let Some(middle) = middle.intersect(self.clip) {
            match row_color {
                None => self.blend_area(middle, color),
                Some(row_color) => self.blend_rows(middle, row_color),
            }
        }
        self.within(top, path_band);
        self.within(bottom, path_band);
    }
    /// Blends `row_color(y)` over each row of `area` (inside the clip).
    fn blend_rows(&mut self, area: Rect, row_color: impl Fn(i32) -> u32) {
        let stride = self.width as usize;
        let under = self.pixels.take_pending(area);
        let pixels = self.pixels.area(area);
        for y in area.y..area.y + area.height as i32 {
            let start = y as usize * stride + area.x as usize;
            let row = &mut pixels[start..start + area.width as usize];
            let color = row_color(y);
            if let Some(under) = under {
                row.fill(over(color, under));
            } else if color >> 24 == 255 {
                row.fill(color);
            } else {
                over_color(row, color);
            }
        }
    }
    /// Blurs `rect` in place. Blur reads its whole source region, so it
    /// runs only when `rect` touches the clip, and then on the full `rect`:
    /// callers must make clip regions cover any blur region they touch.
    pub fn blur(&mut self, rect: Rect, radius: u32, cache: &mut BlurCache) {
        if rect.intersect(self.clip).is_none() {
            return;
        }
        let Some(target) = rect.intersect(self.bounds()) else {
            return;
        };
        if radius == 0 {
            return;
        }
        let pixels = self.pixels.area(target);
        let key = cache.blurred(pixels, self.width, target, radius.min(64), 0);
        let BlurCache {
            entries,
            columns,
            lines,
            ..
        } = cache;
        entries[&key].upsample_into(pixels, self.width, target, columns, lines);
    }
    /// Fills `path` using non-zero winding and analytical scanline coverage,
    /// clipped to the current damage clip.
    pub fn fill_path(&mut self, path: &Path, color: u32) {
        path::with_scratch(|_, filler| filler.fill_canvas(path, self, color));
    }
    pub fn rounded_fill(&mut self, rect: Rect, radius: u32, color: u32) {
        self.rounded_fill_corners(rect, CornerRadii::uniform(radius as f32), color);
    }
    pub fn rounded_fill_corners(&mut self, rect: Rect, radii: CornerRadii, color: u32) {
        if radii.top_left <= 0.0
            && radii.top_right <= 0.0
            && radii.bottom_right <= 0.0
            && radii.bottom_left <= 0.0
        {
            self.blend(rect, color);
            return;
        }
        self.fill_rounded(rect, radii, color, None);
    }
    /// Makes the pixels inside the rounded rectangle transparent, with
    /// antialiased corners, so whatever lies under this canvas shows there.
    pub fn rounded_erase(&mut self, rect: Rect, radii: CornerRadii) {
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        path::with_scratch(|path, filler| {
            path.push_rounded_rect(rect, radii);
            filler.erase_canvas(path, self);
        });
    }
    pub fn rounded_border(&mut self, rect: Rect, radius: u32, thickness: u32, color: u32) {
        if thickness > 0 {
            self.rounded_border_corners(
                rect,
                CornerRadii::uniform(radius as f32),
                thickness as f32,
                color,
            );
        }
    }
    pub fn rounded_border_corners(
        &mut self,
        rect: Rect,
        radii: CornerRadii,
        thickness: f32,
        color: u32,
    ) {
        if thickness <= 0.0 {
            return;
        }
        path::with_scratch(|path, filler| {
            path.push_rounded_border(rect, radii, thickness);
            filler.fill_canvas(path, self, color);
        });
    }
    /// Strokes a 1px inner edge (`Top`, `Bottom`, or `Full` ring) inside
    /// `rect` following `radii`.
    pub fn inner_stroke(&mut self, rect: Rect, radii: CornerRadii, edge: InnerStroke, color: u32) {
        if rect.intersect(self.clip).is_none() {
            return;
        }
        let stroke = |canvas: &mut Self| {
            path::with_scratch(|path, filler| {
                path.push_inner_stroke(rect, radii, edge);
                filler.fill_canvas(path, canvas, color);
            });
        };
        let (top, middle, bottom) = corner_bands(rect, radii);
        if middle.height < MIN_SPLIT_ROWS || rect.width < MIN_SPLIT_ROWS {
            return stroke(self);
        }
        // Between the corners the stroke is only the two sides, so the
        // window inside it is neither scanned nor written.
        let inside = Rect {
            x: middle.x + STROKE_REACH as i32,
            width: middle.width - 2 * STROKE_REACH,
            ..middle
        };
        let side = |x| Rect {
            x,
            width: STROKE_REACH,
            ..middle
        };
        self.pixels.settle_ring(rect, inside);
        self.within(top, stroke);
        self.within(bottom, stroke);
        if edge == InnerStroke::Full {
            self.within(side(middle.x), stroke);
            self.within(side(inside.x + inside.width as i32), stroke);
        }
    }
    pub fn shadow(&mut self, rect: Rect, radius: u32, blur: u32, offset: (i32, i32), color: u32) {
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        let blur = blur.clamp(1, 64);
        let shape_x = i64::from(rect.x) + i64::from(offset.0);
        let shape_y = i64::from(rect.y) + i64::from(offset.1);
        let blur_i64 = i64::from(blur);
        let Some(target) = intersect_i64(
            shape_x - blur_i64,
            shape_y - blur_i64,
            shape_x + i64::from(rect.width) + blur_i64,
            shape_y + i64::from(rect.height) + blur_i64,
            self.clip,
        ) else {
            return;
        };
        let shape = Rect {
            x: shape_x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            y: shape_y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            ..rect
        };
        let stride = self.width as usize;
        let (target_left, target_right) = (target.x, target.x + target.width as i32);
        let axes = RoundedAxes::new(shape, radius);
        let radius = radius.min(rect.width / 2).min(rect.height / 2) as f32;
        // The shadow's colour at a pixel `across` and `down` from the
        // straight part of the shape (zero inside it): full within the
        // rounded edge, fading out over `blur` pixels. Free of branches and
        // library calls, so the corner loop vectorizes.
        let blur = blur as f32;
        let shade = |across: f32, down: f32| {
            let distance: f32 = len2(across, down) - radius;
            let remaining = (1.0 - distance / blur).clamp(0.0, 1.0);
            scale_argb(color, round_byte(remaining * remaining * 255.0) as u8)
        };
        let count = (target_right - target_left) as usize;
        let pixels = self.pixels.area(target);
        with_row_scratch(count * 3, |scratch| {
            // Per column: `qx` (as bits), the middle rows' colour, and the
            // colour of the row being drawn beyond them.
            let (qxs, rest) = scratch.split_at_mut(count);
            let (middle, outer) = rest.split_at_mut(count);
            for ((qx_bits, color), x) in qxs.iter_mut().zip(middle.iter_mut()).zip(target_left..) {
                let qx = axes.qx(x as f32 + 0.5).max(0.0);
                *qx_bits = qx.to_bits();
                *color = shade(qx, 0.0);
            }
            // Between the corners a row has one colour.
            let is_corner = |bits: &u32| f32::from_bits(*bits) > 0.0;
            let left = qxs.iter().take_while(|bits| is_corner(bits)).count();
            let right = count
                - qxs[left..]
                    .iter()
                    .rev()
                    .take_while(|bits| is_corner(bits))
                    .count();
            for y in target.y..target.y + target.height as i32 {
                let qy = axes.qy(y as f32 + 0.5);
                let row = y as usize * stride;
                let line = &mut pixels[row + target_left as usize..row + target_right as usize];
                let colors: &[u32] = if qy > 0.0 {
                    for corner in [0..left, right..count] {
                        for (slot, bits) in outer[corner.clone()].iter_mut().zip(&qxs[corner]) {
                            *slot = shade(f32::from_bits(*bits), qy);
                        }
                    }
                    outer[left..right].fill(shade(0.0, qy));
                    outer
                } else {
                    middle
                };
                // `over(0, p) == p` where the shadow does not reach.
                over_row(line, colors);
            }
        });
    }
    /// Draws a Gaussian drop shadow with per-corner `radii`, `blur`, `spread`,
    /// and `offset` outside `rect`, leaving the interior of `rect` untouched.
    pub fn shadow_spread(
        &mut self,
        rect: Rect,
        radii: CornerRadii,
        blur: u32,
        spread: i32,
        offset: (i32, i32),
        color: u32,
    ) {
        if (color >> 24) == 0 || rect.width == 0 || rect.height == 0 {
            return;
        }
        let w_s = i64::from(rect.width) + i64::from(spread) * 2;
        let h_s = i64::from(rect.height) + i64::from(spread) * 2;
        if w_s <= 0 || h_s <= 0 {
            return;
        }
        let shape_x = i64::from(rect.x) + i64::from(offset.0) - i64::from(spread);
        let shape_y = i64::from(rect.y) + i64::from(offset.1) - i64::from(spread);
        let blur = blur.clamp(1, 64);
        let blur_i64 = i64::from(blur);
        let Some(target) = intersect_i64(
            shape_x - blur_i64,
            shape_y - blur_i64,
            shape_x + w_s + blur_i64,
            shape_y + h_s + blur_i64,
            self.clip,
        ) else {
            return;
        };
        let shape = Rect {
            x: shape_x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            y: shape_y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            width: w_s.min(i64::from(u32::MAX)) as u32,
            height: h_s.min(i64::from(u32::MAX)) as u32,
        };
        let rect_radii = radii.clamp_to(rect.width as f32, rect.height as f32);
        let shape_radii = if spread < 0 {
            rect_radii.inset((-spread) as f32)
        } else if spread > 0 {
            let s = spread as f32;
            CornerRadii::new(
                if rect_radii.top_left > 0.0 {
                    rect_radii.top_left + s
                } else {
                    0.0
                },
                if rect_radii.top_right > 0.0 {
                    rect_radii.top_right + s
                } else {
                    0.0
                },
                if rect_radii.bottom_right > 0.0 {
                    rect_radii.bottom_right + s
                } else {
                    0.0
                },
                if rect_radii.bottom_left > 0.0 {
                    rect_radii.bottom_left + s
                } else {
                    0.0
                },
            )
        } else {
            rect_radii
        }
        .clamp_to(shape.width as f32, shape.height as f32);

        let sigma = blur as f32 * 0.5;
        let inv_sigma_sqrt2 = 1.0 / (sigma * std::f32::consts::SQRT_2);
        let tail = 0.5 * erfc_approx(blur as f32 * inv_sigma_sqrt2);
        let inv_norm = 1.0 / (1.0 - tail);

        // Coverage of one pixel; 0 leaves it alone.
        let coverage_at = |x: i32, y: i32| -> u8 {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let d_rect = clamped_distance_corners(rect, rect_radii, px, py);
            let outside = (d_rect + 0.5).clamp(0.0, 1.0);
            if outside <= 0.0 {
                return 0;
            }
            let d_shape = clamped_distance_corners(shape, shape_radii, px, py);
            if d_shape >= blur as f32 {
                return 0;
            }
            let raw = 0.5 * erfc_approx(d_shape * inv_sigma_sqrt2);
            let strength = ((raw - tail) * inv_norm).clamp(0.0, 1.0) * outside;
            (strength * 255.0 + 0.5) as u8
        };
        // Pixels at least half a pixel inside `rect` and clear of its
        // corner squares have `outside == 0`: skipped without computing
        // distances (the shadow never shows under its own surface).
        let inside = CornerMask::new(rect, rect_radii);
        // Away from both shapes' corners, a pixel beside them has distances
        // that depend on its column alone, and one above or below them on
        // its row alone: the box distance is then exactly `dx` (or `dy`),
        // because `sqrt(d * d) == d` in IEEE arithmetic. Those coverages
        // are computed once and reused, bit for bit.
        let outer = CornerMask::new(shape, shape_radii);
        let [rect_tl, rect_tr, rect_br, rect_bl] = inside.corners;
        let [shape_tl, shape_tr, shape_br, shape_bl] = outer.corners;
        let bottom = |r: Rect| {
            (i64::from(r.y) + i64::from(r.height)).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                as i32
        };
        let right = |r: Rect| {
            (i64::from(r.x) + i64::from(r.width)).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                as i32
        };
        let row_band = (rect.y + rect_tl.max(rect_tr)).max(shape.y + shape_tl.max(shape_tr))
            ..(bottom(rect) - rect_br.max(rect_bl)).min(bottom(shape) - shape_br.max(shape_bl));
        let column_band = (rect.x + rect_tl.max(rect_bl)).max(shape.x + shape_tl.max(shape_bl))
            ..(right(rect) - rect_tr.max(rect_br)).min(right(shape) - shape_tr.max(shape_br));
        let beside =
            |x: i32| (x < rect.x || x >= right(rect)) && (x < shape.x || x >= right(shape));
        let beyond =
            |y: i32| (y < rect.y || y >= bottom(rect)) && (y < shape.y || y >= bottom(shape));
        // Column coverages beside the shapes, `UNCOUNTED` until first needed.
        const UNCOUNTED: u32 = u32::MAX;
        // With the same corners left and right and no sideways offset, a row
        // reads the same from both ends.
        let mirrored = offset.0 == 0
            && [rect_radii, shape_radii]
                .iter()
                .all(|r| r.top_left == r.top_right && r.bottom_left == r.bottom_right);
        let mirror = i64::from(rect.x) * 2 + i64::from(rect.width) - 1;
        let target_left = target.x;
        let target_right = target.x + target.width as i32;
        let pixels = self.pixels.area(target);
        with_row_scratch(target.width as usize * 2, |by_column| {
            by_column.fill(UNCOUNTED);
            let (by_column, this_row) = by_column.split_at_mut(target.width as usize);
            for y in target.y..target.y + target.height as i32 {
                let row = y as usize * self.width as usize;
                let (raw_skip_start, raw_skip_end) = inside.full_span(y);
                let skip_start = raw_skip_start.clamp(target_left, target_right);
                let skip_end = raw_skip_end.clamp(skip_start, target_right);
                let in_row_band = row_band.contains(&y);
                let row_coverage = (beyond(y) && !column_band.is_empty())
                    .then(|| coverage_at(column_band.start, y));

                let mut coverage_in_row = |x: i32| {
                    if !mirrored {
                        return coverage_at(x, y);
                    }
                    let twin = mirror - i64::from(x);
                    let coverage = if (i64::from(target_left)..i64::from(x)).contains(&twin) {
                        this_row[(twin - i64::from(target_left)) as usize] as u8
                    } else {
                        coverage_at(x, y)
                    };
                    this_row[(x - target_left) as usize] = u32::from(coverage);
                    coverage
                };

                // Split each row around `[skip_start, skip_end)` so the interior
                // of `rect` costs zero iterations.
                let segments = [(target_left, skip_start), (skip_end, target_right)];
                for (seg_start, seg_end) in segments {
                    if seg_start >= seg_end {
                        continue;
                    }
                    if let Some(cov) = row_coverage {
                        let band_start = column_band.start.clamp(seg_start, seg_end);
                        let band_end = column_band.end.clamp(band_start, seg_end);
                        for x in seg_start..band_start {
                            let c = coverage_in_row(x);
                            if c != 0 {
                                let index = row + x as usize;
                                pixels[index] = over(scale_argb(color, c), pixels[index]);
                            }
                        }
                        if cov != 0 && band_start < band_end {
                            let src = scale_argb(color, cov);
                            let line =
                                &mut pixels[row + band_start as usize..row + band_end as usize];
                            over_color(line, src);
                        }
                        for x in band_end..seg_end {
                            let c = coverage_in_row(x);
                            if c != 0 {
                                let index = row + x as usize;
                                pixels[index] = over(scale_argb(color, c), pixels[index]);
                            }
                        }
                    } else if in_row_band {
                        for x in seg_start..seg_end {
                            let coverage = if beside(x) {
                                let slot = &mut by_column[(x - target_left) as usize];
                                if *slot == UNCOUNTED {
                                    *slot = u32::from(coverage_at(x, y));
                                }
                                *slot as u8
                            } else {
                                coverage_in_row(x)
                            };
                            if coverage != 0 {
                                let index = row + x as usize;
                                pixels[index] = over(scale_argb(color, coverage), pixels[index]);
                            }
                        }
                    } else {
                        for x in seg_start..seg_end {
                            let coverage = coverage_in_row(x);
                            if coverage != 0 {
                                let index = row + x as usize;
                                pixels[index] = over(scale_argb(color, coverage), pixels[index]);
                            }
                        }
                    }
                }
            }
        });
    }
    /// Blends an 8-bit coverage `mask` (`width`×`height`) at `(x, y)` with a
    /// premultiplied ARGB `color`, clipped to the current damage clip.
    pub fn blit_mask(&mut self, x: i32, y: i32, width: u32, height: u32, mask: &[u8], color: u32) {
        if width == 0 || height == 0 || mask.len() != width as usize * height as usize {
            return;
        }
        let Some(target) = self.clipped(x, y, width, height) else {
            return;
        };
        let src_x = (i64::from(target.x) - i64::from(x)) as usize;
        let src_y = (i64::from(target.y) - i64::from(y)) as usize;
        let stride = self.width as usize;
        let span = target.width as usize;
        let pixels = self.pixels.area(target);
        for row in 0..target.height as usize {
            let m_row = (src_y + row) * width as usize + src_x;
            let p_row = (target.y as usize + row) * stride + target.x as usize;
            // No branches: no coverage leaves the pixel and full coverage of
            // an opaque colour replaces it, exactly, and the loop vectorizes.
            for (pixel, &coverage) in pixels[p_row..p_row + span]
                .iter_mut()
                .zip(&mask[m_row..m_row + span])
            {
                *pixel = over(scale_argb(color, coverage), *pixel);
            }
        }
    }
    /// Blends an 8-bit coverage `mask` (`width`×`height`) at `(x, y)` with
    /// premultiplied ARGB `color` using gamma-correct linear-light blending,
    /// clipped to the current damage clip.
    pub fn blit_mask_gamma(
        &mut self,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        mask: &[u8],
        color: u32,
    ) {
        if width == 0 || height == 0 || mask.len() != width as usize * height as usize {
            return;
        }
        let Some(ink) = Ink::new(color) else {
            return;
        };
        let Some(target) = self.clipped(x, y, width, height) else {
            return;
        };
        let src_x = (i64::from(target.x) - i64::from(x)) as usize;
        let src_y = (i64::from(target.y) - i64::from(y)) as usize;
        let stride = self.width as usize;
        let pixels = self.pixels.area(target);
        let span = target.width as usize;
        // A glyph's corner is backdrop, and nearly always all of it is.
        let under = pixels[target.y as usize * stride + target.x as usize];
        GLYPH_BLEND.with_borrow_mut(|blend| {
            let table = blend.table(color, under);
            for row in 0..target.height as usize {
                let m_row = (src_y + row) * width as usize + src_x;
                let p_row = (target.y as usize + row) * stride + target.x as usize;
                // No tests for the coverages 0 and 255: they would be
                // mispredicted at the edges of every stem.
                for (pixel, &coverage) in pixels[p_row..p_row + span]
                    .iter_mut()
                    .zip(&mask[m_row..m_row + span])
                {
                    let known = &mut table[usize::from(coverage)];
                    if *pixel != under {
                        if coverage != 0 {
                            *pixel = ink.over(*pixel, coverage);
                        }
                    } else if *known != UNKNOWN {
                        *pixel = *known;
                    } else {
                        *known = ink.over(under, coverage);
                        *pixel = *known;
                    }
                }
            }
        });
    }
    pub fn blit_xrgb(&mut self, x: i32, y: i32, width: u32, height: u32, source: &[u32]) {
        if source.len() != width as usize * height as usize {
            return;
        }
        if self.opacity < 255 {
            return self.blit_faded(x, y, width, height, source, false);
        }
        let Some(target) = self.clipped(x, y, width, height) else {
            return;
        };
        let source_x = (i64::from(target.x) - i64::from(x)) as usize;
        let source_y = (i64::from(target.y) - i64::from(y)) as usize;
        let span = target.width as usize;
        let pixels = self.pixels.area(target);
        for row in 0..target.height as usize {
            let src = (source_y + row) * width as usize + source_x;
            let dst = (target.y as usize + row) * self.width as usize + target.x as usize;
            for (pixel, &source) in pixels[dst..dst + span]
                .iter_mut()
                .zip(&source[src..src + span])
            {
                *pixel = source | 0xff00_0000;
            }
        }
    }
    /// Blits window content of `buffer_width × buffer_height` into a frame content
    /// area of `width × height` (used while a window glides before its buffer
    /// re-commits at the new size, filling any uncovered area with `fallback_color`).
    #[expect(
        clippy::too_many_arguments,
        reason = "hot blit path: flat scalar arguments avoid a per-call descriptor struct"
    )]
    pub fn blit_window_buffer(
        &mut self,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        buffer_width: u32,
        buffer_height: u32,
        source: &[u32],
        argb: bool,
        radius: u32,
        fallback_color: u32,
    ) {
        if width == 0
            || height == 0
            || buffer_width == 0
            || buffer_height == 0
            || source.len() != buffer_width as usize * buffer_height as usize
        {
            return;
        }
        let Some(target) = self.clipped(x, y, width, height) else {
            return;
        };
        let radius = radius.min(width / 2).min(height / 2);
        // The rounded shape extends above the content so only the bottom
        // corners curve.
        let shape = Rect {
            x,
            y: y.saturating_sub(radius as i32),
            width,
            height: height.saturating_add(radius),
        };
        let corner_top = i64::from(y) + i64::from(height) - i64::from(radius);
        let stride = self.width as usize;
        let opaque = if argb { 0 } else { 0xff00_0000 };
        let opacity = self.opacity;
        if opacity == 0 {
            return;
        }
        let fallback_color = scale_argb(fallback_color, opacity);
        // Columns that read the buffer; the rest show `fallback_color`.
        let buffer_end = (i64::from(x) + i64::from(buffer_width.min(width))).clamp(
            i64::from(target.x),
            i64::from(target.x) + i64::from(target.width),
        ) as i32;
        let pixels = self.pixels.area(target);
        for row in target.y..target.y + target.height as i32 {
            let local_y = (i64::from(row) - i64::from(y)) as u32;
            let destination_row = row as usize * stride;
            if i64::from(row) < corner_top || radius == 0 {
                // No rounded corner on this row: straight spans.
                let (read_start, read_end) = if local_y < buffer_height {
                    (target.x, buffer_end)
                } else {
                    (target.x, target.x)
                };
                if read_end > read_start {
                    let source_start = local_y as usize * buffer_width as usize
                        + (i64::from(read_start) - i64::from(x)) as usize;
                    let count = (read_end - read_start) as usize;
                    let start = destination_row + read_start as usize;
                    let destination = &mut pixels[start..start + count];
                    let source = &source[source_start..source_start + count];
                    if opacity < 255 {
                        if argb {
                            for (pixel, &source) in destination.iter_mut().zip(source) {
                                // Untrusted ARGB: zero alpha leaves the destination untouched,
                                // and saturating blend prevents non-premultiplied RGB > A from
                                // carrying across packed lanes.
                                let masked = if source >> 24 == 0 { 0 } else { source };
                                *pixel = over_saturating(scale_argb(masked, opacity), *pixel);
                            }
                        } else {
                            for (pixel, &source) in destination.iter_mut().zip(source) {
                                *pixel = over(scale_argb(source | 0xff00_0000, opacity), *pixel);
                            }
                        }
                    } else if argb {
                        window_span(destination, source);
                    } else {
                        for (pixel, source) in destination.iter_mut().zip(source) {
                            *pixel = *source | 0xff00_0000;
                        }
                    }
                }
                let start = destination_row + read_end as usize;
                let end = destination_row + (target.x + target.width as i32) as usize;
                if fallback_color >> 24 == 255 {
                    pixels[start..end].fill(fallback_color);
                } else if fallback_color >> 24 != 0 {
                    over_color(&mut pixels[start..end], fallback_color);
                }
                continue;
            }
            for column in target.x..target.x + target.width as i32 {
                let local_x = (i64::from(column) - i64::from(x)) as u32;
                let from_buffer = local_x < buffer_width && local_y < buffer_height;
                let mut pixel = if from_buffer {
                    let raw = source[local_y as usize * buffer_width as usize + local_x as usize];
                    if argb && raw >> 24 == 0 {
                        continue;
                    }
                    scale_argb(raw | opaque, opacity)
                } else {
                    fallback_color
                };
                if pixel >> 24 == 0 {
                    continue;
                }
                let in_corner = i64::from(column) < i64::from(x) + i64::from(radius)
                    || i64::from(column) >= i64::from(x) + i64::from(width - radius);
                if in_corner {
                    let coverage = rounded_coverage(shape, radius, column, row);
                    if coverage == 0 {
                        continue;
                    }
                    pixel = scale_argb(pixel, coverage);
                }
                let index = destination_row + column as usize;
                pixels[index] = if argb && from_buffer {
                    over_saturating(pixel, pixels[index])
                } else {
                    over(pixel, pixels[index])
                };
            }
        }
    }
    pub fn blit_argb(&mut self, x: i32, y: i32, width: u32, height: u32, source: &[u32]) {
        if source.len() != width as usize * height as usize {
            return;
        }
        if self.opacity < 255 {
            return self.blit_faded(x, y, width, height, source, true);
        }
        let Some(target) = self.clipped(x, y, width, height) else {
            return;
        };
        let source_x = (i64::from(target.x) - i64::from(x)) as usize;
        let source_y = (i64::from(target.y) - i64::from(y)) as usize;
        let span = target.width as usize;
        let pixels = self.pixels.area(target);
        for row in 0..target.height as usize {
            let src = (source_y + row) * width as usize + source_x;
            let dst = (target.y as usize + row) * self.width as usize + target.x as usize;
            over_span(&mut pixels[dst..dst + span], &source[src..src + span]);
        }
    }

    /// Draws premultiplied ARGB `source` into the `target_width`×
    /// `target_height` rectangle at `(x, y)`: box-averaged when it shrinks
    /// (icons), bilinear when it grows.
    #[expect(
        clippy::too_many_arguments,
        reason = "hot blit path: flat scalar arguments avoid a per-call descriptor struct"
    )]
    pub fn blit_resampled_argb(
        &mut self,
        x: i32,
        y: i32,
        target_width: u32,
        target_height: u32,
        source_width: u32,
        source_height: u32,
        source: &[u32],
    ) {
        if target_width >= source_width || target_height >= source_height {
            return self.blit_scaled_argb(
                x,
                y,
                target_width,
                target_height,
                source_width,
                source_height,
                source,
            );
        }
        if source.len() != source_width as usize * source_height as usize || target_width == 0 {
            return;
        }
        let Some(target) = self.clipped(x, y, target_width, target_height) else {
            return;
        };
        let pixels = self.pixels.area(target);
        for destination_y in target.y..target.y + target.height as i32 {
            for destination_x in target.x..target.x + target.width as i32 {
                let sampled = image::box_sample(
                    source,
                    source_width,
                    source_height,
                    target_width,
                    target_height,
                    (destination_x - x) as u32,
                    (destination_y - y) as u32,
                );
                let sampled = scale_argb(sampled, self.opacity);
                let index = destination_y as usize * self.width as usize + destination_x as usize;
                pixels[index] = over(sampled, pixels[index]);
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "hot blit path: flat scalar arguments avoid a per-call descriptor struct"
    )]
    pub fn blit_scaled_argb(
        &mut self,
        x: i32,
        y: i32,
        target_width: u32,
        target_height: u32,
        source_width: u32,
        source_height: u32,
        source: &[u32],
    ) {
        if source.len() != source_width as usize * source_height as usize
            || source_width == 0
            || source_height == 0
            || target_width == 0
            || target_height == 0
        {
            return;
        }
        let Some(target) = self.clipped(x, y, target_width, target_height) else {
            return;
        };
        let pixels = self.pixels.area(target);
        for destination_y in target.y..target.y + target.height as i32 {
            for destination_x in target.x..target.x + target.width as i32 {
                let local_x = (destination_x - x) as u32;
                let local_y = (destination_y - y) as u32;
                let source_x = if target_width == 1 {
                    0.0
                } else {
                    local_x as f32 * (source_width - 1) as f32 / (target_width - 1) as f32
                };
                let source_y = if target_height == 1 {
                    0.0
                } else {
                    local_y as f32 * (source_height - 1) as f32 / (target_height - 1) as f32
                };
                let sampled = scale_argb(
                    bilinear_sample(source, source_width, source_height, source_x, source_y),
                    self.opacity,
                );
                let index = destination_y as usize * self.width as usize + destination_x as usize;
                pixels[index] = over(sampled, pixels[index]);
            }
        }
    }

    /// Draws `source` (`source_width`×`source_height`) scaled into the
    /// `target_width`×`target_height` rectangle at `(x, y)` with bilinear
    /// sampling and the `corners` rounded by `radius`. Opaque (XRGB)
    /// sources are drawn solid; translucent (ARGB) sources composite over
    /// `backdrop` when given. At equal sizes the copy is exact.
    #[expect(
        clippy::too_many_arguments,
        reason = "hot blit path: flat scalar arguments avoid a per-call descriptor struct"
    )]
    pub fn blit_scaled(
        &mut self,
        x: i32,
        y: i32,
        target_width: u32,
        target_height: u32,
        source_width: u32,
        source_height: u32,
        source: &[u32],
        argb: bool,
        radius: u32,
        corners: RoundCorners,
        backdrop: Option<u32>,
    ) {
        if source.len() != source_width as usize * source_height as usize
            || source_width == 0
            || source_height == 0
            || target_width == 0
            || target_height == 0
        {
            return;
        }
        let shape = Rect {
            x,
            y,
            width: target_width,
            height: target_height,
        };
        let Some(target) = shape.intersect(self.clip) else {
            return;
        };
        let radius = radius.min(target_width / 2).min(target_height / 2) as i32;
        let right = i64::from(x) + i64::from(target_width);
        let bottom = i64::from(y) + i64::from(target_height);
        let opacity = self.opacity;
        if opacity == 0 {
            return;
        }
        let step_x = if target_width > 1 {
            (source_width - 1) as f32 / (target_width - 1) as f32
        } else {
            0.0
        };
        let step_y = if target_height > 1 {
            (source_height - 1) as f32 / (target_height - 1) as f32
        } else {
            0.0
        };
        let exact = step_x == 1.0 && step_y == 1.0;
        let max_x = (source_width - 1) as i32;
        let max_y = (source_height - 1) as i32;
        let opaque_interior = !argb && opacity == 255;
        let stride = self.width as usize;
        let target_left = target.x;
        let target_right = target.x + target.width as i32;
        let pixels = self.pixels.area(target);
        for row in target.y..target.y + target.height as i32 {
            let local_y = (i64::from(row) - i64::from(y)) as f32 * step_y;
            let fixed_y = ((local_y * 256.0) as i32).clamp(0, max_y << 8);
            let y0 = (fixed_y >> 8) as u32;
            let y1 = (y0 + 1).min(max_y as u32);
            let fy = (fixed_y & 255) as u32;
            let src_row0 = &source[(y0 * source_width) as usize..][..source_width as usize];
            let src_row1 = &source[(y1 * source_width) as usize..][..source_width as usize];
            let exact_row = if exact {
                &source[local_y as usize * source_width as usize..][..source_width as usize]
            } else {
                src_row0
            };
            let sample_at = |column: i32| -> u32 {
                let local_x = (i64::from(column) - i64::from(x)) as f32 * step_x;
                if exact {
                    exact_row[local_x as usize]
                } else {
                    let fixed_x = ((local_x * 256.0) as i32).clamp(0, max_x << 8);
                    let x0 = (fixed_x >> 8) as usize;
                    let x1 = (x0 + 1).min(max_x as usize);
                    let fx = (fixed_x & 255) as u32;
                    bilinear_mix(
                        [src_row0[x0], src_row0[x1], src_row1[x0], src_row1[x1]],
                        fx,
                        fy,
                    )
                }
            };
            let vertical_corner = match corners {
                RoundCorners::All => {
                    i64::from(row) < i64::from(y) + i64::from(radius)
                        || i64::from(row) >= bottom - i64::from(radius)
                }
                RoundCorners::Bottom => i64::from(row) >= bottom - i64::from(radius),
            };
            let (inner_start, inner_end) = if vertical_corner && radius > 0 {
                let s = (i64::from(x) + i64::from(radius))
                    .clamp(i64::from(target_left), i64::from(target_right))
                    as i32;
                let e =
                    (right - i64::from(radius)).clamp(i64::from(s), i64::from(target_right)) as i32;
                (s, e)
            } else {
                (target_left, target_right)
            };
            let dst_row = &mut pixels[row as usize * stride..];
            let draw_corner = |dst_row: &mut [u32], range: std::ops::Range<i32>| {
                for column in range {
                    let coverage = rounded_coverage(shape, radius as u32, column, row);
                    if coverage == 0 {
                        continue;
                    }
                    let mut pixel = sample_at(column);
                    if !argb {
                        pixel |= 0xff00_0000;
                    } else if let Some(bg) = backdrop {
                        pixel = over(pixel, bg);
                    }
                    if opacity < 255 {
                        pixel = scale_argb(pixel, opacity);
                    }
                    pixel = scale_argb(pixel, coverage);
                    let idx = column as usize;
                    dst_row[idx] = over(pixel, dst_row[idx]);
                }
            };
            draw_corner(dst_row, target_left..inner_start);
            if opaque_interior {
                for column in inner_start..inner_end {
                    dst_row[column as usize] = sample_at(column) | 0xff00_0000;
                }
            } else {
                for column in inner_start..inner_end {
                    let mut pixel = sample_at(column);
                    if !argb {
                        pixel |= 0xff00_0000;
                    } else if let Some(bg) = backdrop {
                        pixel = over(pixel, bg);
                    }
                    if opacity < 255 {
                        pixel = scale_argb(pixel, opacity);
                    }
                    let idx = column as usize;
                    dst_row[idx] = over(pixel, dst_row[idx]);
                }
            }
            draw_corner(dst_row, inner_end..target_right);
        }
    }
}

/// Which corners of a scaled blit ([`Canvas::blit_scaled`]) are rounded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoundCorners {
    All,
    /// Window content: the title bar above covers the top corners.
    Bottom,
}

fn intersect_i64(x0: i64, y0: i64, x1: i64, y1: i64, clip: Rect) -> Option<Rect> {
    let cx0 = i64::from(clip.x);
    let cy0 = i64::from(clip.y);
    let cx1 = cx0 + i64::from(clip.width);
    let cy1 = cy0 + i64::from(clip.height);
    let ix0 = x0.max(cx0);
    let iy0 = y0.max(cy0);
    let ix1 = x1.min(cx1);
    let iy1 = y1.min(cy1);
    (ix1 > ix0 && iy1 > iy0).then(|| Rect {
        x: ix0 as i32,
        y: iy0 as i32,
        width: (ix1 - ix0) as u32,
        height: (iy1 - iy0) as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::coverage::{rounded_distance, rounded_distance_corners};

    /// Remembered blends are the ones that would be worked out again, also
    /// when backdrops change under a glyph and colours alternate.
    #[test]
    fn remembered_glyph_blends_match_fresh_ones() {
        let unders = [
            0,
            0xff10_2030,
            0xff10_2031,
            0x8010_2030,
            0x0100_0000,
            0xffff_ffff,
        ];
        let mask: Vec<u8> = (0..=255).collect();
        for color in [0xffff_ffff, 0xff00_0000, 0x8040_2010, 0xffff_ffff] {
            for (first, &under) in unders.iter().enumerate() {
                for mixed in [false, true] {
                    let backdrop: Vec<u32> = (0..256usize)
                        .map(|i| {
                            if mixed {
                                unders[(first + i / 3) % unders.len()]
                            } else {
                                under
                            }
                        })
                        .collect();
                    for round in 0..2 {
                        let mut pixels = backdrop.clone();
                        Canvas::new(&mut pixels, 16, 16)
                            .blit_mask_gamma(0, 0, 16, 16, &mask, color);
                        for (i, (&drawn, &under)) in pixels.iter().zip(&backdrop).enumerate() {
                            let expected = match i {
                                0 => under,
                                255 if color >> 24 == 255 => color,
                                _ => Ink::new(color).unwrap().blend(under, i as u8),
                            };
                            assert_eq!(
                                drawn, expected,
                                "{color:#x} over {under:#x} at {i}, round {round}"
                            );
                        }
                    }
                }
            }
        }
    }

    /// Every layer of a window drawn over a clear that is put off gives the
    /// pixels it gives over one written at once.
    #[test]
    fn a_deferred_clear_changes_no_pixel() {
        const SIZE: (u32, u32) = (240, 180);
        let mut seed = 7u32;
        let mut next = move |below: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % below
        };
        let mut deferred_flat = 0;
        for round in 0..400 {
            let area = Rect {
                x: next(30) as i32,
                y: next(30) as i32,
                width: 100 + next(110),
                height: 80 + next(70),
            };
            let clear = [0, 0xff20_3040, 0x8010_2030][round % 3];
            let mut ops = Vec::new();
            for _ in 0..1 + next(12) {
                // Often the window's own area, as real layers are.
                let rect = if next(3) == 0 {
                    area
                } else {
                    Rect {
                        x: next(160) as i32 - 10,
                        y: next(120) as i32 - 10,
                        width: 1 + next(220),
                        height: 1 + next(180),
                    }
                };
                let alpha = [0, 60, 130, 255][next(4) as usize];
                let color = crate::rgba(next(1 << 24), alpha);
                ops.push((next(9), rect, next(14) as f32, color));
            }
            let draw = |canvas: &mut Canvas<'_>| {
                for &(op, rect, radius, color) in &ops {
                    let radii = CornerRadii::uniform(radius);
                    match op {
                        0 => canvas.fill(rect, color),
                        1 | 2 => canvas.blend(rect, color),
                        3 | 4 => canvas.rounded_fill_corners(rect, radii, color),
                        5 => canvas.inner_stroke(rect, radii, InnerStroke::Full, color),
                        6 => canvas.inner_stroke(rect, radii, InnerStroke::Top, color),
                        7 => canvas.rounded_erase(rect, radii),
                        _ => canvas.glass_tint(
                            rect,
                            radii,
                            crate::GlassColors {
                                glass_hi: color,
                                glass: crate::rgba(0x40_5060, 90),
                                rim: 0x4040_4040,
                                shade: 0x2000_0000,
                                edge: 0x1010_1010,
                                shadow: None,
                            },
                        ),
                    }
                }
            };
            let old = 0x1234_5678;
            let mut written = vec![old; (SIZE.0 * SIZE.1) as usize];
            let mut canvas = Canvas::new(&mut written, SIZE.0, SIZE.1);
            canvas.fill(area, clear);
            canvas.set_clip(area);
            draw(&mut canvas);
            let mut deferred = vec![old; (SIZE.0 * SIZE.1) as usize];
            Canvas::draw_over(&mut deferred, SIZE, area, clear, |canvas| {
                draw(canvas);
                deferred_flat += u32::from(canvas.pixels.is_deferred());
            });
            assert!(written == deferred, "round {round}: {ops:?} over {area:?}");
        }
        assert!(
            deferred_flat > 40,
            "layers were combined {deferred_flat} times"
        );
    }

    /// Drawing a shape's straight rows as plain spans matches sweeping the
    /// whole outline.
    #[test]
    fn splitting_a_rounded_shape_changes_no_pixel() {
        let (width, height) = (140u32, 120u32);
        let rect = Rect {
            x: 7,
            y: 5,
            width: 120,
            height: 101,
        };
        let radii = CornerRadii {
            top_left: 11.5,
            top_right: 3.0,
            bottom_right: 0.0,
            bottom_left: 24.0,
        };
        let color = crate::rgba(0x30_a0f0, 150);
        let under: Vec<u32> = (0..width * height)
            .map(|index| crate::rgba(index.wrapping_mul(7919) & 0xff_ffff, index % 256))
            .collect();
        for clip in [
            rect,
            Rect {
                x: 20,
                y: 40,
                width: 90,
                height: 30,
            },
        ] {
            for edge in [
                None,
                Some(InnerStroke::Top),
                Some(InnerStroke::Full),
                Some(InnerStroke::Bottom),
            ] {
                let mut split = under.clone();
                let mut canvas = Canvas::new(&mut split, width, height);
                canvas.set_clip(clip);
                let mut path = Path::new();
                match edge {
                    None => {
                        canvas.rounded_fill_corners(rect, radii, color);
                        path.push_rounded_rect(rect, radii);
                    }
                    Some(edge) => {
                        canvas.inner_stroke(rect, radii, edge, color);
                        path.push_inner_stroke(rect, radii, edge);
                    }
                }
                let mut whole = under.clone();
                let mut canvas = Canvas::new(&mut whole, width, height);
                canvas.set_clip(clip);
                canvas.fill_path(&path, color);
                assert!(split == whole, "{edge:?} clipped to {clip:?}");
            }
        }
    }

    #[test]
    fn rounded_erase_clears_inside_keeps_outside_and_softens_corners() {
        let mut pixels = vec![0xff40_6080; 40 * 40];
        let mut canvas = Canvas::new(&mut pixels, 40, 40);
        let rect = Rect {
            x: 5,
            y: 5,
            width: 30,
            height: 30,
        };
        canvas.rounded_erase(rect, CornerRadii::uniform(8.0));
        let at = |x: usize, y: usize| pixels[y * 40 + x];
        assert_eq!(at(20, 20), 0, "inside is transparent");
        assert_eq!(at(2, 20), 0xff40_6080, "outside is kept");
        assert_eq!(
            at(5, 5),
            0xff40_6080,
            "the rounded corner keeps its outside"
        );
        let edge = at(6, 7) >> 24;
        assert!(edge > 0 && edge < 255, "the arc is antialiased: {edge}");
    }

    /// Every blit, under several clips and opacities, hashed against the
    /// output recorded before the blits shared their clip and corner code.
    #[test]
    fn blits_match_recorded_output() {
        fn hash(pixels: &[u32]) -> u64 {
            pixels.iter().fold(0xcbf2_9ce4_8422_2325, |h, &p| {
                (h ^ u64::from(p)).wrapping_mul(0x0000_0100_0000_01b3)
            })
        }
        let source: Vec<u32> = (0..13 * 9)
            .map(|i: u32| {
                let a = (i * 37 % 256) | 0x40;
                let c = (i * 91) % (a + 1);
                (a << 24) | (c << 16) | ((c / 2) << 8) | (c / 3)
            })
            .collect();
        let mask: Vec<u8> = (0..13 * 9).map(|i: u32| (i * 53 % 256) as u8).collect();
        let clips = [
            Rect {
                x: 0,
                y: 0,
                width: 40,
                height: 30,
            },
            Rect {
                x: 5,
                y: 3,
                width: 17,
                height: 11,
            },
            Rect {
                x: 30,
                y: 20,
                width: 10,
                height: 10,
            },
        ];
        let mut hashes = Vec::new();
        for clip in clips {
            for opacity in [255u8, 160, 0] {
                for (x, y) in [(2, 1), (-4, -3), (29, 22)] {
                    for case in 0..12 {
                        let mut pixels: Vec<u32> = (0..40 * 30)
                            .map(|i: u32| 0xff00_0000 | i.wrapping_mul(2_654_435_761) >> 8)
                            .collect();
                        let mut canvas = Canvas::new(&mut pixels, 40, 30);
                        canvas.set_clip(clip);
                        canvas.set_opacity(opacity);
                        match case {
                            0 => canvas.blit_mask(x, y, 13, 9, &mask, 0xc0_60_30_10),
                            1 => canvas.blit_mask_gamma(x, y, 13, 9, &mask, 0xff_20_80_c0),
                            2 => canvas.blit_xrgb(x, y, 13, 9, &source),
                            3 => canvas.blit_argb(x, y, 13, 9, &source),
                            4 => canvas.blit_window_buffer(
                                x,
                                y,
                                17,
                                12,
                                13,
                                9,
                                &source,
                                true,
                                4,
                                0xff_10_20_30,
                            ),
                            5 => {
                                canvas.blit_window_buffer(x, y, 13, 9, 13, 9, &source, false, 3, 0)
                            }
                            6 => canvas.blit_resampled_argb(x, y, 7, 5, 13, 9, &source),
                            7 => canvas.blit_scaled_argb(x, y, 21, 15, 13, 9, &source),
                            8 => canvas.blit_scaled(
                                x,
                                y,
                                21,
                                15,
                                13,
                                9,
                                &source,
                                true,
                                5,
                                RoundCorners::All,
                                Some(0xff_ff_ff_ff),
                            ),
                            9 => canvas.blit_scaled(
                                x,
                                y,
                                13,
                                9,
                                13,
                                9,
                                &source,
                                false,
                                4,
                                RoundCorners::All,
                                None,
                            ),
                            10 => canvas.blit_scaled(
                                x,
                                y,
                                21,
                                15,
                                13,
                                9,
                                &source,
                                true,
                                5,
                                RoundCorners::Bottom,
                                None,
                            ),
                            _ => canvas.blit_scaled(
                                x,
                                y,
                                9,
                                7,
                                13,
                                9,
                                &source,
                                false,
                                3,
                                RoundCorners::Bottom,
                                Some(0x80_40_40_40),
                            ),
                        }
                        hashes.push(hash(&pixels));
                    }
                }
            }
        }
        let mut digest = 0u64;
        for h in &hashes {
            digest = digest.rotate_left(7) ^ h;
        }
        assert_eq!(hashes.len(), 324);
        assert_eq!(digest, 0xe4b4_1da2_2bcf_5395);
    }

    #[test]
    fn fill_is_clipped() {
        let mut p = vec![0; 16];
        let mut c = Canvas::new(&mut p, 4, 4);
        c.fill(
            Rect {
                x: -2,
                y: 1,
                width: 4,
                height: 2,
            },
            0xff010203,
        );
        assert_eq!(p.iter().filter(|p| **p != 0).count(), 4);
    }

    #[test]
    fn opacity_fades_image_blits_and_255_changes_nothing() {
        assert_eq!(scale_argb(0x8040_2010, 255), 0x8040_2010);
        // XRGB content at half opacity over black: half the colour.
        let mut pixels = vec![0xff00_0000; 4];
        let mut canvas = Canvas::new(&mut pixels, 4, 1);
        canvas.set_opacity(128);
        canvas.blit_xrgb(0, 0, 1, 1, &[0x00ff_ffff]);
        canvas.blit_argb(1, 0, 1, 1, &[0xffff_ffff]);
        canvas.blit_window_buffer(2, 0, 2, 1, 1, 1, &[0x00ff_ffff], false, 0, 0xffff_ffff);
        canvas.set_opacity(0);
        canvas.blit_xrgb(0, 0, 4, 1, &[0x00ff_ffff; 4]);
        assert_eq!(pixels, [0xff80_8080; 4]);
        // Full opacity is the plain blit.
        let mut pixels = vec![0xff00_0000; 2];
        let mut canvas = Canvas::new(&mut pixels, 2, 1);
        canvas.blit_window_buffer(0, 0, 2, 1, 1, 1, &[0x0012_3456], false, 0, 0xffff_ffff);
        assert_eq!(pixels, [0xff12_3456, 0xffff_ffff]);
    }

    #[test]
    fn faded_window_buffer_masks_zero_alpha_and_saturates_untrusted_argb() {
        // Untrusted client pixels: zero-alpha with bright RGB, and non-premultiplied
        // RGB > A that would carry across packed lanes without saturation.
        let src = [
            0x00ff_ffff,
            0x80ff_ffff,
            0x8000_00ff,
            0x00ff_ffff,
            0x80ff_ffff,
            0x8000_00ff,
        ];
        // Straight span (radius = 0) at half opacity.
        let mut pixels = vec![0xffff_ffff; 6];
        let mut canvas = Canvas::new(&mut pixels, 3, 2);
        canvas.set_opacity(128);
        canvas.blit_window_buffer(0, 0, 3, 2, 3, 2, &src, true, 0, 0);
        assert_eq!(pixels[0], 0xffff_ffff, "zero-alpha leaves dst unchanged");
        assert_eq!(pixels[1], 0xffff_ffff, "non-premultiplied white saturates");
        assert_eq!(
            pixels[2] & 0x00ff_ff00,
            0x00bf_bf00,
            "blue overflow must not bleed into green: {:08x}",
            pixels[2]
        );
        assert_eq!(pixels[2] & 0xff, 0xff, "blue channel saturates at 255");

        // Rounded corner row (radius = 1) at half opacity: column 1 is interior
        // (full coverage) and column 2 is in the rounded corner.
        let mut corner_pixels = vec![0xffff_ffff; 6];
        let mut canvas = Canvas::new(&mut corner_pixels, 3, 2);
        canvas.set_opacity(128);
        canvas.blit_window_buffer(0, 0, 3, 2, 3, 2, &src, true, 1, 0);
        assert_eq!(
            corner_pixels[3], 0xffff_ffff,
            "zero-alpha in corner row leaves dst unchanged"
        );
        assert_eq!(
            corner_pixels[4], 0xffff_ffff,
            "non-premultiplied white in corner row saturates cleanly"
        );
        let r = (corner_pixels[5] >> 16) & 0xff;
        let g = (corner_pixels[5] >> 8) & 0xff;
        assert_eq!(
            r, g,
            "corner blue overflow must not bleed into green: {:08x}",
            corner_pixels[5]
        );
    }

    #[test]
    fn blur_is_cached_and_invalidated_by_underlying_pixels() {
        let mut pixels = vec![0xff000000; 16 * 8];
        pixels[3 * 16 + 7] = 0xffffffff;
        let original = pixels.clone();
        let mut cache = BlurCache::default();
        {
            let mut canvas = Canvas::new(&mut pixels, 16, 8);
            canvas.blur(
                Rect {
                    x: 0,
                    y: 0,
                    width: 16,
                    height: 8,
                },
                4,
                &mut cache,
            );
        }
        assert_ne!(pixels, original);
        let blurred = pixels.clone();
        pixels.clone_from(&original);
        {
            let mut canvas = Canvas::new(&mut pixels, 16, 8);
            canvas.blur(
                Rect {
                    x: 0,
                    y: 0,
                    width: 16,
                    height: 8,
                },
                4,
                &mut cache,
            );
        }
        assert_eq!(pixels, blurred);
        assert_eq!(cache.hits(), 1);
        pixels[0] = 0xff00ff00;
        let mut canvas = Canvas::new(&mut pixels, 16, 8);
        canvas.blur(
            Rect {
                x: 0,
                y: 0,
                width: 16,
                height: 8,
            },
            4,
            &mut cache,
        );
        assert_eq!(cache.hits(), 1);
    }

    /// A small deterministic generator for the fast-path equivalence tests.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as u32
        }

        fn below(&mut self, limit: u32) -> u32 {
            self.next() % limit
        }

        /// A premultiplied pixel: runs of transparent, opaque, and
        /// translucent pixels like real surfaces have.
        fn pixel(&mut self) -> u32 {
            let alpha = match self.below(4) {
                0 => 0,
                1 => 255,
                _ => self.below(256),
            };
            let channel = |random: &mut Self| random.below(256) * alpha / 255;
            (alpha << 24) | (channel(self) << 16) | (channel(self) << 8) | channel(self)
        }
    }

    #[test]
    fn span_blits_match_per_pixel_over() {
        let mut random = Lcg(7);
        for _ in 0..200 {
            let length = random.below(70) as usize;
            let run = 1 + random.below(20) as usize;
            let mut source = Vec::with_capacity(length);
            while source.len() < length {
                let pixel = random.pixel();
                source.extend(std::iter::repeat_n(pixel, run.min(length - source.len())));
            }
            let destination: Vec<u32> = (0..length).map(|_| random.next()).collect();
            let mut fast = destination.clone();
            over_span(&mut fast, &source);
            let expected: Vec<u32> = destination
                .iter()
                .zip(&source)
                .map(|(d, s)| over(*s, *d))
                .collect();
            assert_eq!(fast, expected);
            // Window content also skips zero-alpha pixels with colour bits.
            let source: Vec<u32> = source
                .iter()
                .map(|p| {
                    if *p >> 24 == 0 {
                        *p | random.below(2)
                    } else {
                        *p
                    }
                })
                .collect();
            let mut fast = destination.clone();
            window_span(&mut fast, &source);
            let expected: Vec<u32> = destination
                .iter()
                .zip(&source)
                .map(|(d, s)| if *s >> 24 == 0 { *d } else { over(*s, *d) })
                .collect();
            assert_eq!(fast, expected);
        }
    }

    /// The per-pixel loop `shadow_spread` replaced.
    #[expect(
        clippy::too_many_arguments,
        reason = "hot blit path: flat scalar arguments avoid a per-call descriptor struct"
    )]
    fn reference_shadow_spread(
        pixels: &mut [u32],
        width: u32,
        clip: Rect,
        rect: Rect,
        radii: CornerRadii,
        blur: u32,
        spread: i32,
        offset: (i32, i32),
        color: u32,
    ) {
        let shape = Rect {
            x: rect.x + offset.0 - spread,
            y: rect.y + offset.1 - spread,
            width: (rect.width as i64 + i64::from(spread) * 2) as u32,
            height: (rect.height as i64 + i64::from(spread) * 2) as u32,
        };
        let rect_radii = radii.clamp_to(rect.width as f32, rect.height as f32);
        let grow = |r: f32| if r > 0.0 { r + spread as f32 } else { 0.0 };
        let shape_radii = if spread < 0 {
            rect_radii.inset((-spread) as f32)
        } else if spread > 0 {
            CornerRadii::new(
                grow(rect_radii.top_left),
                grow(rect_radii.top_right),
                grow(rect_radii.bottom_right),
                grow(rect_radii.bottom_left),
            )
        } else {
            rect_radii
        }
        .clamp_to(shape.width as f32, shape.height as f32);
        let blur = blur.clamp(1, 64);
        let expanded = Rect {
            x: shape.x - blur as i32,
            y: shape.y - blur as i32,
            width: shape.width + blur * 2,
            height: shape.height + blur * 2,
        };
        let Some(target) = expanded.intersect(clip) else {
            return;
        };
        let sigma = blur as f32 * 0.5;
        let inv_sigma_sqrt2 = 1.0 / (sigma * std::f32::consts::SQRT_2);
        let tail = 0.5 * erfc_approx(blur as f32 * inv_sigma_sqrt2);
        let inv_norm = 1.0 / (1.0 - tail);
        for y in target.y..target.y + target.height as i32 {
            for x in target.x..target.x + target.width as i32 {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                let d_rect = rounded_distance_corners(rect, rect_radii, px, py);
                let outside = (d_rect + 0.5).clamp(0.0, 1.0);
                if outside <= 0.0 {
                    continue;
                }
                let d_shape = rounded_distance_corners(shape, shape_radii, px, py);
                if d_shape >= blur as f32 {
                    continue;
                }
                let raw = 0.5 * erfc_approx(d_shape * inv_sigma_sqrt2);
                let strength = ((raw - tail) * inv_norm).clamp(0.0, 1.0) * outside;
                let coverage = (strength * 255.0 + 0.5) as u8;
                if coverage != 0 {
                    let index = y as usize * width as usize + x as usize;
                    pixels[index] = over(scale_argb(color, coverage), pixels[index]);
                }
            }
        }
    }

    #[test]
    fn shadow_spread_matches_the_per_pixel_reference() {
        let mut random = Lcg(11);
        let (width, height) = (96u32, 80u32);
        for round in 0..300 {
            let rect = Rect {
                x: random.below(60) as i32 - 10,
                y: random.below(50) as i32 - 10,
                width: 1 + random.below(60),
                height: 1 + random.below(50),
            };
            let mut radius = || match random.below(3) {
                0 => 0.0,
                1 => random.below(30) as f32,
                _ => random.below(80) as f32 / 4.0,
            };
            let mut radii = CornerRadii::new(radius(), radius(), radius(), radius());
            let blur = 1 + random.below(40);
            let spread = random.below(25) as i32 - 12;
            let mut offset = (random.below(21) as i32 - 10, random.below(21) as i32 - 10);
            if round % 2 == 0 {
                // The same left and right: drawn from one half.
                radii.top_right = radii.top_left;
                radii.bottom_right = radii.bottom_left;
                offset.0 = 0;
            }
            let clip = Rect {
                x: random.below(40) as i32,
                y: random.below(40) as i32,
                width: 1 + random.below(96),
                height: 1 + random.below(80),
            };
            let background: Vec<u32> = (0..width * height).map(|_| random.pixel()).collect();
            let mut fast = background.clone();
            let mut canvas = Canvas::new(&mut fast, width, height);
            canvas.set_clip(clip);
            canvas.shadow_spread(rect, radii, blur, spread, offset, 0x5a10_1830);
            let mut expected = background;
            if rect.width as i64 + i64::from(spread) * 2 > 0
                && rect.height as i64 + i64::from(spread) * 2 > 0
            {
                reference_shadow_spread(
                    &mut expected,
                    width,
                    clip.intersect(Rect {
                        x: 0,
                        y: 0,
                        width,
                        height,
                    })
                    .unwrap(),
                    rect,
                    radii,
                    blur,
                    spread,
                    offset,
                    0x5a10_1830,
                );
            }
            assert!(
                fast == expected,
                "{rect:?} {radii:?} blur {blur} spread {spread} offset {offset:?} clip {clip:?}"
            );
        }
    }

    /// The per-pixel loop `shadow` replaced.
    #[expect(
        clippy::too_many_arguments,
        reason = "hot blit path: flat scalar arguments avoid a per-call descriptor struct"
    )]
    fn reference_shadow(
        pixels: &mut [u32],
        width: u32,
        clip: Rect,
        rect: Rect,
        radius: u32,
        blur: u32,
        offset: (i32, i32),
        color: u32,
    ) {
        let blur = blur.clamp(1, 64);
        let shape = Rect {
            x: rect.x + offset.0,
            y: rect.y + offset.1,
            ..rect
        };
        let expanded = Rect {
            x: shape.x - blur as i32,
            y: shape.y - blur as i32,
            width: shape.width + blur * 2,
            height: shape.height + blur * 2,
        };
        let Some(target) = expanded.intersect(clip) else {
            return;
        };
        for y in target.y..target.y + target.height as i32 {
            for x in target.x..target.x + target.width as i32 {
                let distance = rounded_distance(shape, radius, x as f32 + 0.5, y as f32 + 0.5);
                if distance >= blur as f32 {
                    continue;
                }
                let strength = if distance <= 0.0 {
                    1.0
                } else {
                    let remaining = 1.0 - distance / blur as f32;
                    remaining * remaining
                };
                let coverage = (strength * 255.0).round() as u8;
                let index = y as usize * width as usize + x as usize;
                if coverage == 255 {
                    pixels[index] = over(color, pixels[index]);
                } else if coverage != 0 {
                    pixels[index] = over(scale_argb(color, coverage), pixels[index]);
                }
            }
        }
    }

    #[test]
    fn shadow_matches_the_per_pixel_reference() {
        let mut random = Lcg(5);
        let (width, height) = (90u32, 70u32);
        for _ in 0..150 {
            let rect = Rect {
                x: random.below(60) as i32 - 10,
                y: random.below(50) as i32 - 10,
                width: 1 + random.below(60),
                height: 1 + random.below(50),
            };
            let radius = random.below(30);
            let blur = 1 + random.below(30);
            let offset = (random.below(11) as i32 - 5, random.below(21) as i32 - 5);
            let clip = Rect {
                x: random.below(40) as i32,
                y: random.below(40) as i32,
                width: 1 + random.below(90),
                height: 1 + random.below(70),
            };
            let background: Vec<u32> = (0..width * height).map(|_| random.pixel()).collect();
            let mut fast = background.clone();
            let mut canvas = Canvas::new(&mut fast, width, height);
            canvas.set_clip(clip);
            canvas.shadow(rect, radius, blur, offset, 0x6020_1008);
            let mut expected = background;
            reference_shadow(
                &mut expected,
                width,
                clip.intersect(Rect {
                    x: 0,
                    y: 0,
                    width,
                    height,
                })
                .unwrap(),
                rect,
                radius,
                blur,
                offset,
                0x6020_1008,
            );
            assert!(
                fast == expected,
                "{rect:?} r {radius} blur {blur} {offset:?} {clip:?}"
            );
        }
    }

    #[test]
    fn blits_survive_extreme_coordinates_without_overflow() {
        let mut pixels = vec![0xff00_0000; 16 * 16];
        let src = vec![0xff11_2233; 4 * 4];
        let mut canvas = Canvas::new(&mut pixels, 16, 16);
        canvas.blit_scaled(
            -10,
            -10,
            u32::MAX,
            u32::MAX,
            4,
            4,
            &src,
            false,
            8,
            RoundCorners::All,
            None,
        );
        canvas.blit_window_buffer(
            -10,
            -10,
            u32::MAX,
            u32::MAX,
            4,
            4,
            &src,
            false,
            8,
            0xff44_5566,
        );
        assert_ne!(pixels[0], 0xff00_0000);
    }
}

#[cfg(test)]
mod clip_tests {
    use super::*;

    /// Damage is drawn in pieces, so a clip must not change what is inside.
    #[test]
    fn a_clip_changes_no_pixel_inside_it() {
        let mut seed = 7u64;
        let mut below = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n) as u32
        };
        let size = (300, 120);
        let tint = crate::GlassColors {
            glass_hi: 0x8880_7060,
            glass: 0x6050_4030,
            rim: 0x40ff_ffff,
            edge: 0x30ff_ffff,
            shade: 0x3000_0000,
            shadow: Some(0x6000_0000),
        };
        let whole = Rect {
            x: 0,
            y: 0,
            width: size.0,
            height: size.1,
        };
        for round in 0..2000 {
            let rect = Rect {
                x: below(40) as i32 - 10,
                y: below(40) as i32 - 10,
                width: 20 + below(270),
                height: 16 + below(90),
            };
            let radii = CornerRadii::uniform([0.0, 7.0, 9.5, 16.0][below(4) as usize]);
            let narrow = below(2) == 0;
            let clip = Rect {
                x: below(290) as i32,
                y: below(110) as i32,
                width: 1 + below(if narrow { 9 } else { 200 }),
                height: 1 + below(if narrow { 60 } else { 9 }),
            }
            .intersect(whole)
            .unwrap();
            let shape = below(7);
            let background = [0, 0xfff5_f6fa][below(2) as usize];
            let draw = |clip: Rect| {
                let mut pixels = vec![0; (size.0 * size.1) as usize];
                Canvas::draw_over(&mut pixels, size, clip, background, |canvas| {
                    canvas.set_clip(clip);
                    match shape {
                        0 => canvas.glass_tint(rect, radii, tint),
                        1 => canvas.rounded_fill_corners(rect, radii, 0x8080_4020),
                        2 => canvas.inner_stroke(rect, radii, InnerStroke::Full, 0x4040_2020),
                        3 => canvas.rounded_border_corners(rect, radii, 1.5, 0xff40_80ff),
                        4 => canvas.shadow(rect, 8, 24, (0, 8), 0x6000_0000),
                        5 => {
                            canvas.rounded_fill_corners(rect, radii, 0xffc0_4020);
                            canvas.rounded_erase(rect, radii);
                        }
                        _ => canvas.rounded_fill(rect, 11, 0xff80_4020),
                    }
                });
                pixels
            };
            let (all, part) = (draw(whole), draw(clip));
            for y in clip.y as usize..clip.y as usize + clip.height as usize {
                let row = y * size.0 as usize + clip.x as usize;
                let row = row..row + clip.width as usize;
                for (all, part) in all[row.clone()].iter().zip(&part[row]) {
                    // A path's coverage may round the other way.
                    let same = (all.to_le_bytes().iter())
                        .zip(part.to_le_bytes())
                        .all(|(all, part)| all.abs_diff(part) <= 1);
                    assert!(same, "round {round} shape {shape}: {all:x} {part:x}");
                }
            }
        }
    }
}
