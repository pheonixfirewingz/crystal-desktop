//! Deterministic premultiplied-ARGB software rendering.

pub mod bidi;
mod bmp;
pub mod color;
mod color_glyph;
mod font;
mod glass;
mod image;
mod jpeg;
mod path;
mod picture;
mod shape;
pub mod shaper;
mod theme;
pub use bidi::{BaseDirection, BidiInfo, VisualRun};
pub use bmp::decode_bmp;
pub use font::{
    FontBytes, FontFace, FontMeasure, FontMetrics, GLYPH_CACHE_BUDGET, PositionedGlyph,
    SoftwareFont, TextRun, default_fallback_font_paths, default_font_path, default_mono_font_path,
};
pub use glass::{
    DEFAULT_BLUR_RADIUS, DEFAULT_SATURATION, GLASS_SHADOW_BLUR, GLASS_SHADOW_OFFSET,
    GLASS_SHADOW_SPREAD, GlassCache, GlassColors, GlassKind, GlassMask, GlassRegion,
    MAX_GLASS_REGIONS,
};
pub use image::{
    ArgbImage, Frame, decode_png, decode_png_frames, decode_png_limited, downscale_argb_box,
    encode_png, frame_delay, open_png, scale_argb_contain, scale_argb_cover, scale_pixels,
};
pub use jpeg::{JpegImage, decode_jpeg};
pub use path::{
    AlphaMask, CornerRadii, FLATTEN_TOLERANCE, InnerStroke, Path, PathFiller, Transform2D,
};
pub use picture::{Orientation, Picture, PictureFormat, Placement, decode_picture};
pub use shape::icon;
pub use shaper::Script;
use std::collections::HashMap;
use std::sync::OnceLock;
pub use theme::{
    ACCENT_PRESETS, AccentPreset, SIDE_HYSTERESIS, SIDE_THRESHOLD, Side, THEME_FLAG_CUSTOM_ACCENT,
    THEME_FLAG_GLASS, THEME_SCALE, ThemeWire, Tokens, middle_factor, pick_side, rgb_luma,
};

/// Geometry, blur, and animation constants shared by the compositor chrome,
/// the shell, and `crystal-ui`. Adaptive color tokens live in [`Tokens`].
pub struct Theme;

/// Premultiplies an RGB color with `alpha` (0–255).
pub const fn rgba(rgb: u32, alpha: u32) -> u32 {
    const fn channel(rgb: u32, alpha: u32, shift: u32) -> u32 {
        ((((rgb >> shift) & 255) * alpha + 127) / 255) << shift
    }
    (alpha << 24) | channel(rgb, alpha, 16) | channel(rgb, alpha, 8) | channel(rgb, alpha, 0)
}

impl Theme {
    pub const SPACING: u32 = 4;
    pub const WINDOW_RADIUS: u32 = 12;
    pub const MENU_RADIUS: u32 = 14;
    pub const POPOVER_RADIUS: u32 = 18;
    pub const TASKBAR_RADIUS: u32 = 16;
    pub const TASKBAR_HEIGHT: u32 = 48;
    pub const TASKBAR_MARGIN: u32 = 8;
    pub const TASKBAR_RESERVE: u32 = Self::TASKBAR_HEIGHT + Self::TASKBAR_MARGIN * 2;
    pub const TILING_GAP: u32 = 10;
    pub const CONTROL_RADIUS: u32 = 10;
    pub const TITLEBAR_HEIGHT: u32 = 30;
    pub const CONTROL_WIDTH: u32 = 40;
    /// Start menu width and its gap above the taskbar.
    pub const START_WIDTH: u32 = 600;
    pub const PANEL_GAP: u32 = 8;
    /// Quick Settings width.
    pub const QUICK_SETTINGS_WIDTH: u32 = 360;
    /// Phone taskbar (home-screen dock) height and radius.
    pub const PHONE_TASKBAR_HEIGHT: u32 = 56;
    pub const PHONE_TASKBAR_RADIUS: u32 = 22;
    /// Phone dock reserve: the 56px dock 8px above the bottom edge, plus
    /// the 8px gap Start keeps above it.
    pub const PHONE_TASKBAR_RESERVE: u32 = Self::PHONE_TASKBAR_HEIGHT + Self::TASKBAR_MARGIN * 2;
    /// Phone status strip at the top edge.
    pub const PHONE_STATUS_HEIGHT: u32 = 36;
    /// Phone home bar: a 134×5 pill centred in a 24px strip at the bottom.
    pub const PHONE_HOME_BAR_HEIGHT: u32 = 24;
    pub const PHONE_HOME_BAR_PILL: (u32, u32) = (134, 5);
    /// App switcher cards: 66% of the screen width, 22px radius.
    pub const PHONE_CARD_WIDTH_PERCENT: u32 = 66;
    pub const PHONE_CARD_RADIUS: u32 = 22;
    pub const PHONE_CARD_GAP: u32 = 14;
    /// Logical widths below this use the phone layout.
    pub const PHONE_MAX_WIDTH: u32 = 640;
    pub const BLUR_RADIUS: u32 = glass::DEFAULT_BLUR_RADIUS;
    pub const SATURATION: f32 = glass::DEFAULT_SATURATION;
    pub const ANIMATION_FAST_MS: u64 = 120;
    pub const ANIMATION_BASE_MS: u64 = 160;
    pub const ANIMATION_TILING_MS: u64 = 200;
    pub const ANIMATION_WORKSPACE_MS: u64 = 240;
    pub const OSD_DURATION_MS: u64 = 1100;
    /// Phone dock hide and show.
    pub const ANIMATION_DOCK_MS: u64 = 220;
    /// Switcher card closing (fly up).
    pub const ANIMATION_CARD_CLOSE_MS: u64 = 200;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecorationControl {
    Minimize,
    Maximize,
    Close,
}

/// Exact server-decoration geometry. Rendering and input routing consume this API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecorationLayout {
    pub frame: Rect,
    pub titlebar: Rect,
    pub minimize: Rect,
    pub maximize: Rect,
    pub close: Rect,
    pub tiled: bool,
}

impl DecorationLayout {
    pub fn new(content: Rect, maximized: bool) -> Self {
        Self::for_window(content, maximized, false)
    }

    pub fn for_window(content: Rect, maximized: bool, tiled: bool) -> Self {
        Self::for_window_scaled(content, maximized, tiled, 120)
    }

    /// Server-decoration geometry in physical pixels at `scale_120` (where
    /// `120` is 1.0×, `150` is 1.25×, `180` is 1.5×, `240` is 2.0×).
    /// At `scale_120 == 120`, this is identical to `for_window`.
    pub fn for_window_scaled(content: Rect, maximized: bool, tiled: bool, scale_120: u32) -> Self {
        let s = scale_120.max(120);
        let scale_u = |v: u32| {
            if s == 120 {
                v
            } else {
                ((u64::from(v) * u64::from(s) + 60) / 120).max(1) as u32
            }
        };
        let border = if maximized { 0 } else { scale_u(1) as i32 };
        let title_height = scale_u(Theme::TITLEBAR_HEIGHT);
        let control_width = scale_u(Theme::CONTROL_WIDTH);
        let frame = Rect {
            x: content.x - border,
            y: content.y - title_height as i32 - border,
            width: content.width + border as u32 * 2,
            height: content.height + title_height + border as u32 * 2,
        };
        let titlebar = Rect {
            x: frame.x,
            y: frame.y,
            width: frame.width,
            height: title_height + border as u32,
        };
        let zone = |index: i32| Rect {
            x: frame.x + frame.width as i32 - control_width as i32 * index,
            y: frame.y,
            width: control_width,
            height: title_height,
        };
        Self {
            frame,
            titlebar,
            minimize: zone(3),
            maximize: zone(2),
            close: zone(1),
            tiled,
        }
    }

    /// Converts an outer window frame rectangle (including title bar and 1px
    /// border) into the client surface content rectangle.
    pub fn content_for_frame(frame: Rect, maximized: bool, fullscreen: bool) -> Rect {
        if fullscreen {
            return frame;
        }
        let border = if maximized { 0 } else { 1 };
        let title_height = Theme::TITLEBAR_HEIGHT;
        Rect {
            x: frame.x + border,
            y: frame.y + title_height as i32 + border,
            width: frame.width.saturating_sub(border as u32 * 2).max(1),
            height: frame
                .height
                .saturating_sub(title_height + border as u32 * 2)
                .max(1),
        }
    }

    /// Computes the outer frame rectangle for a client surface content rectangle.
    pub fn frame_for_content(content: Rect, maximized: bool, fullscreen: bool) -> Rect {
        if fullscreen {
            return content;
        }
        Self::new(content, maximized).frame
    }

    pub fn control_at(self, x: i32, y: i32) -> Option<DecorationControl> {
        let contains =
            |r: Rect| x >= r.x && y >= r.y && x < r.x + r.width as i32 && y < r.y + r.height as i32;
        if contains(self.close) {
            Some(DecorationControl::Close)
        } else if !self.tiled && contains(self.maximize) {
            Some(DecorationControl::Maximize)
        } else if !self.tiled && contains(self.minimize) {
            Some(DecorationControl::Minimize)
        } else {
            None
        }
    }

    pub fn draggable_at(self, x: i32, y: i32) -> bool {
        x >= self.titlebar.x
            && y >= self.titlebar.y
            && x < self.titlebar.x + self.titlebar.width as i32
            && y < self.titlebar.y + self.titlebar.height as i32
            && self.control_at(x, y).is_none()
    }
}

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
}

const INLINE_DAMAGE_CAP: usize = 16;
const EMPTY_RECT: Rect = Rect {
    x: 0,
    y: 0,
    width: 0,
    height: 0,
};

pub struct Canvas<'a> {
    pixels: &'a mut [u32],
    width: u32,
    height: u32,
    clip: Rect,
    /// Multiplies the image blits (`blit_xrgb`, `blit_argb`,
    /// `blit_window_buffer`, and the scaled and resampled blits); 255
    /// draws them as they are. Fills, shapes, glass, and text ignore it.
    opacity: u8,
    damage_inline: [Rect; INLINE_DAMAGE_CAP],
    damage_len: usize,
    damage_overflow: Vec<Rect>,
}

pub(crate) const MAX_BLUR_CACHE_ENTRIES: usize = 16;
/// Entries a frame may add beyond [`MAX_BLUR_CACHE_ENTRIES`] before the
/// cache is cleared outright (callers that never call
/// [`BlurCache::end_frame`]).
pub(crate) const HARD_BLUR_CACHE_ENTRIES: usize = 64;

/// Recent live blurs, kept at their reduced scale, plus the scratch the
/// blur passes reuse so a frame allocates nothing once warm.
#[derive(Default)]
pub struct BlurCache {
    entries: HashMap<(i32, i32, u32, u32, u32), glass::SmallBlur>,
    hits: u64,
    partial_updates: u64,
    /// Counts blur uses; entries remember theirs for least-recently-used
    /// eviction, and uses at or after `frame_start` belong to this frame.
    tick: u64,
    frame_start: u64,
    scratch: Vec<u32>,
    window: Vec<u32>,
    columns: Vec<glass::Tap>,
    lines: glass::RowLines,
}

impl BlurCache {
    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// Glass regions updated only where damage touched them.
    pub fn partial_updates(&self) -> u64 {
        self.partial_updates
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// The part of live glass `region` (at `radius`) to redraw when the
    /// pixels beneath it changed inside `changed`: `changed` grown by how
    /// far the blur spreads a change, aligned to the reduced-scale grid,
    /// within `region`. Redrawing it from the layers beneath and calling
    /// [`Canvas::glass_backdrop`] with it as the clip gives the same pixels
    /// as recomposing the whole region.
    pub fn live_area(region: Rect, radius: u32, changed: Rect) -> Option<Rect> {
        let (_, reach) = glass::live_grid(radius);
        let grown = Rect {
            x: changed.x - reach as i32,
            y: changed.y - reach as i32,
            width: changed.width + 2 * reach,
            height: changed.height + 2 * reach,
        };
        Self::align_live(region, radius, grown)
    }

    /// `rect` within live glass `region`, grown outward to whole blocks of
    /// its reduced-scale grid.
    pub fn align_live(region: Rect, radius: u32, rect: Rect) -> Option<Rect> {
        let (factor, _) = glass::live_grid(radius);
        let inside = rect.intersect(region)?;
        let factor = factor as i32;
        let (x0, y0) = (inside.x - region.x, inside.y - region.y);
        let (x1, y1) = (x0 + inside.width as i32, y0 + inside.height as i32);
        let down = |value: i32| value.div_euclid(factor) * factor;
        let up = |value: i32, limit: u32| {
            ((value + factor - 1).div_euclid(factor) * factor).min(limit as i32)
        };
        let (x0, y0) = (down(x0), down(y0));
        let (x1, y1) = (up(x1, region.width), up(y1, region.height));
        Some(Rect {
            x: region.x + x0,
            y: region.y + y0,
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        })
    }

    /// Whether [`Canvas::glass_backdrop`] can update `rect` (clipped to the
    /// canvas) at `radius` from the cache where damage touches it, instead
    /// of recomposing it whole. True while the cache holds the region's
    /// source as of the last frame.
    pub fn holds_glass(&self, rect: Rect, radius: u32) -> bool {
        self.entries
            .get(&(rect.x, rect.y, rect.width, rect.height, radius))
            .is_some_and(glass::SmallBlur::is_glass)
    }

    /// Ends a frame that composed `damage`. Drops entries whose region was
    /// damaged but not blurred again (drawn from another source this frame,
    /// so their source is stale), then keeps the most recently used
    /// [`MAX_BLUR_CACHE_ENTRIES`].
    pub fn end_frame(&mut self, damage: &[Rect]) {
        let frame_start = self.frame_start;
        self.entries.retain(|&(x, y, width, height, _), entry| {
            let region = Rect {
                x,
                y,
                width,
                height,
            };
            entry.last_used >= frame_start
                || !damage.iter().any(|rect| rect.intersect(region).is_some())
        });
        while self.entries.len() > MAX_BLUR_CACHE_ENTRIES {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| *key);
            if let Some(key) = oldest {
                self.entries.remove(&key);
            }
        }
        self.frame_start = self.tick;
    }
}

impl<'a> Canvas<'a> {
    pub fn new(pixels: &'a mut [u32], width: u32, height: u32) -> Self {
        assert_eq!(pixels.len(), width as usize * height as usize);
        Self {
            pixels,
            width,
            height,
            clip: Rect {
                x: 0,
                y: 0,
                width,
                height,
            },
            opacity: 255,
            damage_inline: [EMPTY_RECT; INLINE_DAMAGE_CAP],
            damage_len: 0,
            damage_overflow: Vec::new(),
        }
    }
    pub(crate) fn push_damage(&mut self, rect: Rect) {
        if self.damage_overflow.is_empty() {
            if self.damage_len < INLINE_DAMAGE_CAP {
                self.damage_inline[self.damage_len] = rect;
                self.damage_len += 1;
            } else {
                self.damage_overflow.reserve(INLINE_DAMAGE_CAP * 2);
                self.damage_overflow.extend_from_slice(&self.damage_inline);
                self.damage_overflow.push(rect);
            }
        } else {
            self.damage_overflow.push(rect);
        }
    }
    pub fn clear_damage(&mut self) {
        self.damage_len = 0;
        self.damage_overflow.clear();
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
    /// Sets the opacity the following image blits are drawn with (see
    /// the `opacity` field); callers reset it to 255 when done.
    pub fn set_opacity(&mut self, opacity: u8) {
        self.opacity = opacity;
    }
    pub fn opacity(&self) -> u8 {
        self.opacity
    }
    /// `source` multiplied by the opacity, over the canvas; XRGB sources
    /// are opaque before the multiply.
    fn blit_faded(&mut self, x: i32, y: i32, width: u32, height: u32, source: &[u32], argb: bool) {
        let Some(target) = (Rect {
            x,
            y,
            width,
            height,
        })
        .intersect(self.clip) else {
            return;
        };
        let opacity = self.opacity;
        if opacity == 0 {
            return;
        }
        let opaque = if argb { 0 } else { 0xff00_0000 };
        let source_x = (target.x - x) as usize;
        let source_y = (target.y - y) as usize;
        let span = target.width as usize;
        for row in 0..target.height as usize {
            let src = (source_y + row) * width as usize + source_x;
            let dst = (target.y as usize + row) * self.width as usize + target.x as usize;
            for (pixel, &source) in self.pixels[dst..dst + span]
                .iter_mut()
                .zip(&source[src..src + span])
            {
                *pixel = over(scale_argb(source | opaque, opacity), *pixel);
            }
        }
        self.push_damage(target);
    }
    /// The canvas size in pixels.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    /// The pixels, for drawing code that takes a raw buffer (text).
    pub fn pixels_mut(&mut self) -> &mut [u32] {
        self.pixels
    }
    fn bounds(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }
    }
    pub fn fill(&mut self, rect: Rect, argb: u32) {
        let Some(r) = rect.intersect(self.clip) else {
            return;
        };
        for y in r.y as usize..(r.y as usize + r.height as usize) {
            let row = y * self.width as usize;
            self.pixels[row + r.x as usize..row + r.x as usize + r.width as usize].fill(argb);
        }
        self.push_damage(r);
    }
    pub fn blend(&mut self, rect: Rect, src: u32) {
        let Some(r) = rect.intersect(self.clip) else {
            return;
        };
        let alpha = src >> 24;
        if alpha == 255 {
            self.fill(r, src);
            return;
        }
        if alpha != 0 {
            let stride = self.width as usize;
            for y in r.y as usize..r.y as usize + r.height as usize {
                let start = y * stride + r.x as usize;
                for pixel in &mut self.pixels[start..start + r.width as usize] {
                    *pixel = over(src, *pixel);
                }
            }
        }
        self.push_damage(r);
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
        let key = cache.blurred(self.pixels, self.width, target, radius.min(64), 0);
        let BlurCache {
            entries,
            columns,
            lines,
            ..
        } = cache;
        entries[&key].upsample_into(self.pixels, self.width, target, columns, lines);
        self.push_damage(target);
    }
    pub fn linear_gradient(&mut self, rect: Rect, start: u32, end: u32, vertical: bool) {
        let Some(target) = rect.intersect(self.clip) else {
            return;
        };
        let span = if vertical { rect.height } else { rect.width }.max(1);
        for y in target.y..target.y + target.height as i32 {
            for x in target.x..target.x + target.width as i32 {
                let position = if vertical { y - rect.y } else { x - rect.x }.max(0) as u32;
                let color = interpolate_argb(start, end, position.min(span - 1), span - 1);
                self.pixels[y as usize * self.width as usize + x as usize] = color;
            }
        }
        self.push_damage(target);
    }
    /// Fills `path` using non-zero winding and analytical scanline coverage,
    /// clipped to the current damage clip.
    pub fn fill_path(&mut self, path: &Path, color: u32) {
        path::with_scratch(|_, filler| filler.fill_canvas(path, self, color));
    }
    /// Fills `path` after applying `transform` before flattening, clipped to
    /// the current damage clip.
    pub fn fill_path_transformed(&mut self, path: &Path, transform: Transform2D, color: u32) {
        path::with_scratch(|_, filler| {
            filler.fill_canvas_transformed(path, transform, self, color)
        });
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
        path::with_scratch(|path, filler| {
            path.push_rounded_rect(rect, radii);
            filler.fill_canvas(path, self, color);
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
        path::with_scratch(|path, filler| {
            path.push_inner_stroke(rect, radii, edge);
            filler.fill_canvas(path, self, color);
        });
    }
    pub fn shadow(&mut self, rect: Rect, radius: u32, blur: u32, offset: (i32, i32), color: u32) {
        let blur = blur.clamp(1, 64);
        let shape = Rect {
            x: rect.x + offset.0,
            y: rect.y + offset.1,
            ..rect
        };
        let expanded = Rect {
            x: shape.x - blur as i32,
            y: shape.y - blur as i32,
            width: shape.width.saturating_add(blur * 2),
            height: shape.height.saturating_add(blur * 2),
        };
        let Some(target) = expanded.intersect(self.clip) else {
            return;
        };
        let stride = self.width as usize;
        let (target_left, target_right) = (target.x, target.x + target.width as i32);
        let coverage_at = |distance: f32| -> u8 {
            if distance >= blur as f32 {
                return 0;
            }
            let strength = if distance <= 0.0 {
                1.0
            } else {
                let remaining = 1.0 - distance / blur as f32;
                remaining * remaining
            };
            (strength * 255.0).round() as u8
        };
        // Away from the corner squares the distance to the rounded shape
        // depends on one axis only (see `RoundedAxes`), so the ring costs one
        // distance per row and column; only corner pixels need their own.
        let axes = RoundedAxes::new(shape, radius);
        // Each pixel becomes `over(colors[i], pixel)`, with a transparent
        // colour where the shadow does not reach: `over(0, p) == p`, so the
        // row loops have no branch and vectorize.
        let scaled = |coverage: u8| match coverage {
            255 => color,
            0 => 0,
            _ => scale_argb(color, coverage),
        };
        let count = (target_right - target_left) as usize;
        with_row_scratch(count * 3, |scratch| {
            // Per column: `qx` (as bits), the middle rows' colour, and the
            // colour of the corner row being drawn.
            let (qxs, rest) = scratch.split_at_mut(count);
            let (middle, corner_row) = rest.split_at_mut(count);
            for ((qx_bits, color), x) in qxs.iter_mut().zip(middle.iter_mut()).zip(target_left..) {
                let qx = axes.qx(x as f32 + 0.5);
                let coverage = if qx > 0.0 {
                    coverage_at(rounded_distance(
                        shape,
                        radius,
                        x as f32 + 0.5,
                        axes.center_y,
                    ))
                } else {
                    255
                };
                *qx_bits = qx.to_bits();
                *color = scaled(coverage);
            }
            let qx = |bits: &u32| f32::from_bits(*bits);
            for y in target.y..target.y + target.height as i32 {
                let qy = axes.qy(y as f32 + 0.5);
                let row = y as usize * stride;
                let line =
                    &mut self.pixels[row + target_left as usize..row + target_right as usize];
                let colors: &[u32] = if qy > 0.0 {
                    let edge = coverage_at(rounded_distance(
                        shape,
                        radius,
                        axes.center_x,
                        y as f32 + 0.5,
                    ));
                    if edge == 0 && qxs.iter().all(|bits| qx(bits) <= 0.0) {
                        continue;
                    }
                    let edge_color = scaled(edge);
                    for ((slot, bits), x) in
                        corner_row.iter_mut().zip(qxs.iter()).zip(target_left..)
                    {
                        *slot = if qx(bits) > 0.0 {
                            scaled(coverage_at(rounded_distance(
                                shape,
                                radius,
                                x as f32 + 0.5,
                                y as f32 + 0.5,
                            )))
                        } else {
                            edge_color
                        };
                    }
                    corner_row
                } else {
                    middle
                };
                for (pixel, color) in line.iter_mut().zip(colors) {
                    *pixel = over(*color, *pixel);
                }
            }
        });
        self.push_damage(target);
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
        let w_s = rect.width as i64 + i64::from(spread) * 2;
        let h_s = rect.height as i64 + i64::from(spread) * 2;
        if w_s <= 0 || h_s <= 0 {
            return;
        }
        let shape = Rect {
            x: rect.x + offset.0 - spread,
            y: rect.y + offset.1 - spread,
            width: w_s as u32,
            height: h_s as u32,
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

        let blur = blur.clamp(1, 64);
        let expanded = Rect {
            x: shape.x - blur as i32,
            y: shape.y - blur as i32,
            width: shape.width.saturating_add(blur * 2),
            height: shape.height.saturating_add(blur * 2),
        };
        let Some(target) = expanded.intersect(self.clip) else {
            return;
        };

        let sigma = blur as f32 * 0.5;
        let inv_sigma_sqrt2 = 1.0 / (sigma * std::f32::consts::SQRT_2);
        let tail = 0.5 * erfc_approx(blur as f32 * inv_sigma_sqrt2);
        let inv_norm = 1.0 / (1.0 - tail);

        // Coverage of one pixel; 0 leaves it alone.
        let coverage_at = |x: i32, y: i32| -> u8 {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let d_rect = rounded_distance_corners(rect, rect_radii, px, py);
            let outside = (d_rect + 0.5).clamp(0.0, 1.0);
            if outside <= 0.0 {
                return 0;
            }
            let d_shape = rounded_distance_corners(shape, shape_radii, px, py);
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
        let bottom = |r: Rect| r.y + r.height as i32;
        let right = |r: Rect| r.x + r.width as i32;
        let row_band = (rect.y + rect_tl.max(rect_tr)).max(shape.y + shape_tl.max(shape_tr))
            ..(bottom(rect) - rect_br.max(rect_bl)).min(bottom(shape) - shape_br.max(shape_bl));
        let column_band = (rect.x + rect_tl.max(rect_bl)).max(shape.x + shape_tl.max(shape_bl))
            ..(right(rect) - rect_tr.max(rect_br)).min(right(shape) - shape_tr.max(shape_br));
        let beside =
            |x: i32| (x < rect.x || x >= right(rect)) && (x < shape.x || x >= right(shape));
        let beyond =
            |y: i32| (y < rect.y || y >= bottom(rect)) && (y < shape.y || y >= bottom(shape));
        // Column coverages beside the shapes, `UNKNOWN` until first needed.
        const UNKNOWN: u32 = u32::MAX;
        let target_left = target.x;
        let target_right = target.x + target.width as i32;
        with_row_scratch(target.width as usize, |by_column| {
            by_column.fill(UNKNOWN);
            for y in target.y..target.y + target.height as i32 {
                let row = y as usize * self.width as usize;
                let (raw_skip_start, raw_skip_end) = inside.full_span(y);
                let skip_start = raw_skip_start.clamp(target_left, target_right);
                let skip_end = raw_skip_end.clamp(skip_start, target_right);
                let in_row_band = row_band.contains(&y);
                let row_coverage = (beyond(y) && !column_band.is_empty())
                    .then(|| coverage_at(column_band.start, y));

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
                            let c = coverage_at(x, y);
                            if c != 0 {
                                let index = row + x as usize;
                                self.pixels[index] = over(scale_argb(color, c), self.pixels[index]);
                            }
                        }
                        if cov != 0 && band_start < band_end {
                            let src = scale_argb(color, cov);
                            let line = &mut self.pixels
                                [row + band_start as usize..row + band_end as usize];
                            for pixel in line {
                                *pixel = over(src, *pixel);
                            }
                        }
                        for x in band_end..seg_end {
                            let c = coverage_at(x, y);
                            if c != 0 {
                                let index = row + x as usize;
                                self.pixels[index] = over(scale_argb(color, c), self.pixels[index]);
                            }
                        }
                    } else if in_row_band {
                        for x in seg_start..seg_end {
                            let coverage = if beside(x) {
                                let slot = &mut by_column[(x - target_left) as usize];
                                if *slot == UNKNOWN {
                                    *slot = u32::from(coverage_at(x, y));
                                }
                                *slot as u8
                            } else {
                                coverage_at(x, y)
                            };
                            if coverage != 0 {
                                let index = row + x as usize;
                                self.pixels[index] =
                                    over(scale_argb(color, coverage), self.pixels[index]);
                            }
                        }
                    } else {
                        for x in seg_start..seg_end {
                            let coverage = coverage_at(x, y);
                            if coverage != 0 {
                                let index = row + x as usize;
                                self.pixels[index] =
                                    over(scale_argb(color, coverage), self.pixels[index]);
                            }
                        }
                    }
                }
            }
        });
        self.push_damage(target);
    }
    pub fn damage(&self) -> &[Rect] {
        if self.damage_overflow.is_empty() {
            &self.damage_inline[..self.damage_len]
        } else {
            &self.damage_overflow
        }
    }
    /// Blends an 8-bit coverage `mask` (`width`×`height`) at `(x, y)` with a
    /// premultiplied ARGB `color`, clipped to the current damage clip.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_mask(&mut self, x: i32, y: i32, width: u32, height: u32, mask: &[u8], color: u32) {
        if width == 0 || height == 0 || mask.len() != width as usize * height as usize {
            return;
        }
        let Some(target) = (Rect {
            x,
            y,
            width,
            height,
        })
        .intersect(self.clip) else {
            return;
        };
        let opaque_src = (color >> 24) == 255;
        let src_x = (target.x - x) as usize;
        let src_y = (target.y - y) as usize;
        for row in 0..target.height as usize {
            let m_row = (src_y + row) * width as usize + src_x;
            let p_row = (target.y as usize + row) * self.width as usize + target.x as usize;
            for column in 0..target.width as usize {
                let coverage = mask[m_row + column];
                if coverage == 0 {
                    continue;
                }
                let idx = p_row + column;
                self.pixels[idx] = if coverage == 255 && opaque_src {
                    color
                } else {
                    over(scale_argb(color, coverage), self.pixels[idx])
                };
            }
        }
        self.push_damage(target);
    }
    pub fn blit_alpha_mask(&mut self, x: i32, y: i32, mask: &AlphaMask, color: u32) {
        self.blit_mask(x, y, mask.width(), mask.height(), mask.pixels(), color);
    }
    /// Blends an 8-bit coverage `mask` (`width`×`height`) at `(x, y)` with
    /// premultiplied ARGB `color` using gamma-correct linear-light blending,
    /// clipped to the current damage clip.
    #[allow(clippy::too_many_arguments)]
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
        let sa = (color >> 24) & 255;
        if sa == 0 {
            return;
        }
        let Some(target) = (Rect {
            x,
            y,
            width,
            height,
        })
        .intersect(self.clip) else {
            return;
        };
        let lut = gamma_lut();
        let (sr, sg, sb) = if sa == 255 {
            (
                ((color >> 16) & 255) as u8,
                ((color >> 8) & 255) as u8,
                (color & 255) as u8,
            )
        } else {
            let unpremul = |c: u32| ((c * 255 + sa / 2) / sa).min(255) as u8;
            (
                unpremul((color >> 16) & 255),
                unpremul((color >> 8) & 255),
                unpremul(color & 255),
            )
        };
        let sa_f = sa as f32 / 255.0;
        let sr_lin = lut.to_linear[sr as usize];
        let sg_lin = lut.to_linear[sg as usize];
        let sb_lin = lut.to_linear[sb as usize];

        let src_x = (target.x - x) as usize;
        let src_y = (target.y - y) as usize;
        for row in 0..target.height as usize {
            let m_row = (src_y + row) * width as usize + src_x;
            let p_row = (target.y as usize + row) * self.width as usize + target.x as usize;
            for column in 0..target.width as usize {
                let coverage = mask[m_row + column];
                if coverage == 0 {
                    continue;
                }
                let idx = p_row + column;
                if coverage == 255 && sa == 255 {
                    self.pixels[idx] = color;
                    continue;
                }
                let alpha = (f32::from(coverage) / 255.0) * sa_f;
                let dst = self.pixels[idx];
                let da = dst >> 24;
                self.pixels[idx] = if da == 255 {
                    let inv = 1.0 - alpha;
                    let dr = lut.to_linear[((dst >> 16) & 255) as usize];
                    let dg = lut.to_linear[((dst >> 8) & 255) as usize];
                    let db = lut.to_linear[(dst & 255) as usize];
                    0xff00_0000
                        | (u32::from(lut.srgb(sr_lin * alpha + dr * inv)) << 16)
                        | (u32::from(lut.srgb(sg_lin * alpha + dg * inv)) << 8)
                        | u32::from(lut.srgb(sb_lin * alpha + db * inv))
                } else if da == 0 {
                    let out_a = (alpha * 255.0 + 0.5).clamp(0.0, 255.0) as u32;
                    (out_a << 24)
                        | (((u32::from(sr) * out_a + 127) / 255) << 16)
                        | (((u32::from(sg) * out_a + 127) / 255) << 8)
                        | ((u32::from(sb) * out_a + 127) / 255)
                } else {
                    let da_f = da as f32 / 255.0;
                    let inv = 1.0 - alpha;
                    let out_a_f = alpha + da_f * inv;
                    if out_a_f <= 0.0 {
                        0
                    } else {
                        let unpremul = |c: u32| ((c * 255 + da / 2) / da).min(255) as usize;
                        let dr = lut.to_linear[unpremul((dst >> 16) & 255)];
                        let dg = lut.to_linear[unpremul((dst >> 8) & 255)];
                        let db = lut.to_linear[unpremul(dst & 255)];
                        let inv_out_a = 1.0 / out_a_f;
                        let out_r =
                            u32::from(lut.srgb((sr_lin * alpha + dr * da_f * inv) * inv_out_a));
                        let out_g =
                            u32::from(lut.srgb((sg_lin * alpha + dg * da_f * inv) * inv_out_a));
                        let out_b =
                            u32::from(lut.srgb((sb_lin * alpha + db * da_f * inv) * inv_out_a));
                        let out_a = (out_a_f * 255.0 + 0.5).clamp(0.0, 255.0) as u32;
                        (out_a << 24)
                            | (((out_r * out_a + 127) / 255) << 16)
                            | (((out_g * out_a + 127) / 255) << 8)
                            | ((out_b * out_a + 127) / 255)
                    }
                };
            }
        }
        self.push_damage(target);
    }
    pub fn blit_xrgb(&mut self, x: i32, y: i32, width: u32, height: u32, source: &[u32]) {
        if source.len() != width as usize * height as usize {
            return;
        }
        if self.opacity < 255 {
            return self.blit_faded(x, y, width, height, source, false);
        }
        let Some(target) = (Rect {
            x,
            y,
            width,
            height,
        })
        .intersect(self.clip) else {
            return;
        };
        let source_x = (target.x - x) as usize;
        let source_y = (target.y - y) as usize;
        let span = target.width as usize;
        for row in 0..target.height as usize {
            let src = (source_y + row) * width as usize + source_x;
            let dst = (target.y as usize + row) * self.width as usize + target.x as usize;
            for (pixel, &source) in self.pixels[dst..dst + span]
                .iter_mut()
                .zip(&source[src..src + span])
            {
                *pixel = source | 0xff00_0000;
            }
        }
        self.push_damage(target);
    }
    /// Blits window content whose bottom corners are rounded by `radius`:
    /// corner pixels outside the curve are blended by coverage so whatever
    /// lies beneath shows through.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_window(
        &mut self,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        source: &[u32],
        argb: bool,
        radius: u32,
    ) {
        self.blit_window_buffer(x, y, width, height, width, height, source, argb, radius, 0);
    }

    /// Blits window content of `buffer_width × buffer_height` into a frame content
    /// area of `width × height` (used while a window glides before its buffer
    /// re-commits at the new size, filling any uncovered area with `fallback_color`).
    #[allow(clippy::too_many_arguments)]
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
        let Some(target) = (Rect {
            x,
            y,
            width,
            height,
        })
        .intersect(self.clip) else {
            return;
        };
        let radius = radius.min(width / 2).min(height / 2);
        // The rounded shape extends above the content so only the bottom
        // corners curve.
        let shape = Rect {
            x,
            y: y - radius as i32,
            width,
            height: height + radius,
        };
        let corner_top = y + height as i32 - radius as i32;
        let stride = self.width as usize;
        let opaque = if argb { 0 } else { 0xff00_0000 };
        let opacity = self.opacity;
        if opacity == 0 {
            return;
        }
        let fallback_color = scale_argb(fallback_color, opacity);
        // Columns that read the buffer; the rest show `fallback_color`.
        let buffer_end =
            (x + buffer_width.min(width) as i32).clamp(target.x, target.x + target.width as i32);
        for row in target.y..target.y + target.height as i32 {
            let local_y = (row - y) as u32;
            let destination_row = row as usize * stride;
            if row < corner_top || radius == 0 {
                // No rounded corner on this row: straight spans.
                let (read_start, read_end) = if local_y < buffer_height {
                    (target.x, buffer_end)
                } else {
                    (target.x, target.x)
                };
                if read_end > read_start {
                    let source_start =
                        local_y as usize * buffer_width as usize + (read_start - x) as usize;
                    let count = (read_end - read_start) as usize;
                    let start = destination_row + read_start as usize;
                    let destination = &mut self.pixels[start..start + count];
                    let source = &source[source_start..source_start + count];
                    if opacity < 255 {
                        for (pixel, source) in destination.iter_mut().zip(source) {
                            *pixel = over(scale_argb(*source | opaque, opacity), *pixel);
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
                    self.pixels[start..end].fill(fallback_color);
                } else if fallback_color >> 24 != 0 {
                    for pixel in &mut self.pixels[start..end] {
                        *pixel = over(fallback_color, *pixel);
                    }
                }
                continue;
            }
            for column in target.x..target.x + target.width as i32 {
                let local_x = (column - x) as u32;
                let mut pixel = if local_x < buffer_width && local_y < buffer_height {
                    scale_argb(
                        source[local_y as usize * buffer_width as usize + local_x as usize]
                            | opaque,
                        opacity,
                    )
                } else {
                    fallback_color
                };
                if pixel >> 24 == 0 {
                    continue;
                }
                let in_corner = column < x + radius as i32 || column >= x + (width - radius) as i32;
                if in_corner {
                    let coverage = rounded_coverage(shape, radius, column, row);
                    if coverage == 0 {
                        continue;
                    }
                    pixel = scale_argb(pixel, coverage);
                }
                let index = destination_row + column as usize;
                self.pixels[index] = over(pixel, self.pixels[index]);
            }
        }
        self.push_damage(target);
    }
    pub fn blit_argb(&mut self, x: i32, y: i32, width: u32, height: u32, source: &[u32]) {
        if source.len() != width as usize * height as usize {
            return;
        }
        if self.opacity < 255 {
            return self.blit_faded(x, y, width, height, source, true);
        }
        let Some(target) = (Rect {
            x,
            y,
            width,
            height,
        })
        .intersect(self.clip) else {
            return;
        };
        let source_x = (target.x - x) as usize;
        let source_y = (target.y - y) as usize;
        let span = target.width as usize;
        for row in 0..target.height as usize {
            let src = (source_y + row) * width as usize + source_x;
            let dst = (target.y as usize + row) * self.width as usize + target.x as usize;
            over_span(&mut self.pixels[dst..dst + span], &source[src..src + span]);
        }
        self.push_damage(target);
    }

    /// Draws premultiplied ARGB `source` into the `target_width`×
    /// `target_height` rectangle at `(x, y)`: box-averaged when it shrinks
    /// (icons), bilinear when it grows.
    #[allow(clippy::too_many_arguments)]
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
        let Some(target) = (Rect {
            x,
            y,
            width: target_width,
            height: target_height,
        })
        .intersect(self.clip) else {
            return;
        };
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
                self.pixels[index] = over(sampled, self.pixels[index]);
            }
        }
        self.push_damage(target);
    }

    #[allow(clippy::too_many_arguments)]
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
        let Some(target) = (Rect {
            x,
            y,
            width: target_width,
            height: target_height,
        })
        .intersect(self.clip) else {
            return;
        };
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
                self.pixels[index] = over(sampled, self.pixels[index]);
            }
        }
        self.push_damage(target);
    }

    /// Draws `source` (`source_width`×`source_height`) scaled into the
    /// `target_width`×`target_height` rectangle at `(x, y)` with bilinear
    /// sampling and all four corners rounded by `radius`. Opaque (XRGB)
    /// sources are drawn solid; translucent (ARGB) sources composite over
    /// `backdrop` when given. At equal sizes the copy is exact.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_scaled_rounded(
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
        let right = x + target_width as i32;
        let bottom = y + target_height as i32;
        self.blit_scaled_inner(
            shape,
            target,
            source_width,
            source_height,
            source,
            argb,
            radius,
            false,
            backdrop,
            right,
            bottom,
        );
    }

    /// Bilinearly scales `source` (`source_width`×`source_height`) into
    /// `(x, y, target_width, target_height)` with only the bottom corners
    /// rounded by `radius` (for window buffers scaled to a HiDPI output).
    #[allow(clippy::too_many_arguments)]
    pub fn blit_scaled_bottom_rounded(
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
        let right = x + target_width as i32;
        let bottom = y + target_height as i32;
        self.blit_scaled_inner(
            shape,
            target,
            source_width,
            source_height,
            source,
            argb,
            radius,
            true,
            backdrop,
            right,
            bottom,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn blit_scaled_inner(
        &mut self,
        shape: Rect,
        target: Rect,
        source_width: u32,
        source_height: u32,
        source: &[u32],
        argb: bool,
        radius: i32,
        bottom_only: bool,
        backdrop: Option<u32>,
        right: i32,
        bottom: i32,
    ) {
        let (x, y, target_width, target_height) = (shape.x, shape.y, shape.width, shape.height);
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
        for row in target.y..target.y + target.height as i32 {
            let local_y = (row - y) as f32 * step_y;
            let vertical_corner = if bottom_only {
                row >= bottom - radius
            } else {
                row < y + radius || row >= bottom - radius
            };
            for column in target.x..target.x + target.width as i32 {
                let local_x = (column - x) as f32 * step_x;
                let mut pixel = if step_x == 1.0 && step_y == 1.0 {
                    source[local_y as usize * source_width as usize + local_x as usize]
                } else {
                    bilinear_sample(source, source_width, source_height, local_x, local_y)
                };
                if !argb {
                    pixel |= 0xff00_0000;
                } else if let Some(bg) = backdrop {
                    pixel = over(pixel, bg);
                }
                if opacity < 255 {
                    pixel = scale_argb(pixel, opacity);
                }
                if vertical_corner && (column < x + radius || column >= right - radius) {
                    let coverage = rounded_coverage(shape, radius as u32, column, row);
                    if coverage == 0 {
                        continue;
                    }
                    pixel = scale_argb(pixel, coverage);
                }
                let index = row as usize * self.width as usize + column as usize;
                self.pixels[index] = over(pixel, self.pixels[index]);
            }
        }
        self.push_damage(target);
    }
}

const COVERAGE_SAMPLES: [(f32, f32); 4] = [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)];

fn rounded_coverage(rect: Rect, radius: u32, x: i32, y: i32) -> u8 {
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
    corners: [i32; 4],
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
fn trivial_coverage(rect: Rect, corners: [i32; 4], x: i32, y: i32) -> Option<u8> {
    let (x0, y0) = (rect.x, rect.y);
    let (x1, y1) = (x0 + rect.width as i32, y0 + rect.height as i32);
    if x >= x1 || y >= y1 || x < x0 || y < y0 {
        return Some(0);
    }
    let [tl, tr, br, bl] = corners;
    let in_row_band = y >= y0 + tl.max(tr) && y < y1 - br.max(bl);
    let in_column_band = x >= x0 + tl.max(bl) && x < x1 - tr.max(br);
    (in_row_band || in_column_band).then_some(255)
}

/// The columns `[start, end)` of row `y` that [`trivial_coverage`] reports
/// as 255, so pixel loops can skip the coverage test there.
#[inline]
pub(crate) fn full_span(rect: Rect, corners: [i32; 4], y: i32) -> (i32, i32) {
    let (x0, y0) = (rect.x, rect.y);
    let (x1, y1) = (x0 + rect.width as i32, y0 + rect.height as i32);
    if y < y0 || y >= y1 {
        return (0, 0);
    }
    let [tl, tr, br, bl] = corners;
    if y >= y0 + tl.max(tr) && y < y1 - br.max(bl) {
        (x0, x1)
    } else {
        (x0 + tl.max(bl), x1 - tr.max(br))
    }
}

/// The per-axis terms of [`rounded_distance`] for one shape. With `qx <= 0`
/// the distance does not depend on `x` (and likewise for `y`), because
/// `sqrt(q * q) == q` exactly in IEEE arithmetic: a row's straight-edge
/// distance can be computed once at `center_x` and reused bit for bit.
struct RoundedAxes {
    center_x: f32,
    center_y: f32,
    inset_x: f32,
    inset_y: f32,
}

impl RoundedAxes {
    fn new(rect: Rect, radius: u32) -> Self {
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
    fn qx(&self, x: f32) -> f32 {
        (x - self.center_x).abs() - self.inset_x
    }

    #[inline]
    fn qy(&self, y: f32) -> f32 {
        (y - self.center_y).abs() - self.inset_y
    }
}

fn rounded_distance(rect: Rect, radius: u32, x: f32, y: f32) -> f32 {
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

fn rounded_distance_corners(rect: Rect, radii: CornerRadii, x: f32, y: f32) -> f32 {
    clamped_distance_corners(
        rect,
        radii.clamp_to(rect.width as f32, rect.height as f32),
        x,
        y,
    )
}

/// [`rounded_distance_corners`] for radii already clamped to `rect`.
fn clamped_distance_corners(rect: Rect, r: CornerRadii, x: f32, y: f32) -> f32 {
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
fn len2(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

/// Complementary error function approximation (Abramowitz & Stegun 7.1.26).
fn erfc_approx(x: f32) -> f32 {
    let ax = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * ax);
    let poly = t
        * (0.254_829_6
            + t * (-0.284_496_74 + t * (1.421_413_7 + t * (-1.453_152 + t * 1.061_405_4))));
    let res = poly * (-ax * ax).exp();
    if x < 0.0 { 2.0 - res } else { res }
}

const SRGB_LUT_SIZE: usize = 4096;

struct GammaLut {
    to_linear: [f32; 256],
    to_srgb: [u8; SRGB_LUT_SIZE],
}

impl GammaLut {
    fn build() -> Self {
        let mut to_linear = [0.0f32; 256];
        for (i, slot) in to_linear.iter_mut().enumerate() {
            let u = i as f32 / 255.0;
            *slot = if u <= 0.04045 {
                u / 12.92
            } else {
                ((u + 0.055) / 1.055).powf(2.4)
            };
        }
        let mut to_srgb = [0u8; SRGB_LUT_SIZE];
        for (i, slot) in to_srgb.iter_mut().enumerate() {
            let l = i as f32 / (SRGB_LUT_SIZE - 1) as f32;
            let s = if l <= 0.003_130_8 {
                l * 12.92
            } else {
                1.055 * l.powf(1.0 / 2.4) - 0.055
            };
            *slot = (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
        Self { to_linear, to_srgb }
    }

    #[inline]
    fn srgb(&self, linear: f32) -> u8 {
        let index = ((linear.clamp(0.0, 1.0) * (SRGB_LUT_SIZE - 1) as f32) + 0.5) as usize;
        self.to_srgb[index]
    }
}

fn gamma_lut() -> &'static GammaLut {
    static LUT: OnceLock<GammaLut> = OnceLock::new();
    LUT.get_or_init(GammaLut::build)
}

/// Scales every channel by `coverage / 255`, rounding to nearest.
#[inline]
pub(crate) fn scale_argb(color: u32, coverage: u8) -> u32 {
    let coverage = u32::from(coverage);
    div255_lanes((color & LANES) * coverage + HALF_LANES)
        | (div255_lanes(((color >> 8) & LANES) * coverage + HALF_LANES) << 8)
}

/// Linear mix of two pixels by `amount / 255`, rounding to nearest.
#[inline]
pub(crate) fn mix(from: u32, to: u32, amount: u8) -> u32 {
    let to_weight = u32::from(amount);
    let from_weight = 255 - to_weight;
    let lane_mix = |a: u32, b: u32| div255_lanes(a * from_weight + b * to_weight + HALF_LANES);
    lane_mix(from & LANES, to & LANES) | (lane_mix((from >> 8) & LANES, (to >> 8) & LANES) << 8)
}

fn interpolate_argb(start: u32, end: u32, position: u32, maximum: u32) -> u32 {
    if maximum == 0 {
        return start;
    }
    let channel = |shift: u32| {
        let from = (start >> shift) & 255;
        let to = (end >> shift) & 255;
        ((from * (maximum - position) + to * position + maximum / 2) / maximum) << shift
    };
    channel(24) | channel(16) | channel(8) | channel(0)
}

/// Samples `source` at `(x, y)` with bilinear filtering. Coordinates are
/// clamped to the image. Weights are 8-bit fixed point and two channels are
/// interpolated per integer operation: no float rounding per pixel, which
/// made this the hottest function in glass and scaled blits.
#[inline]
fn bilinear_sample(source: &[u32], width: u32, height: u32, x: f32, y: f32) -> u32 {
    let max_x = (width - 1) as i32;
    let max_y = (height - 1) as i32;
    let fixed_x = ((x * 256.0) as i32).clamp(0, max_x << 8);
    let fixed_y = ((y * 256.0) as i32).clamp(0, max_y << 8);
    let (x0, y0) = ((fixed_x >> 8) as u32, (fixed_y >> 8) as u32);
    let x1 = (x0 + 1).min(max_x as u32);
    let y1 = (y0 + 1).min(max_y as u32);
    let (fx, fy) = ((fixed_x & 255) as u32, (fixed_y & 255) as u32);
    let row0 = (y0 * width) as usize;
    let row1 = (y1 * width) as usize;
    bilinear_mix(
        [
            source[row0 + x0 as usize],
            source[row0 + x1 as usize],
            source[row1 + x0 as usize],
            source[row1 + x1 as usize],
        ],
        fx,
        fy,
    )
}

/// Mixes four ARGB pixels (top-left, top-right, bottom-left, bottom-right)
/// with 8-bit weights `fx` and `fy` (0 = left/top, 256 = right/bottom).
#[inline]
pub(crate) fn bilinear_mix(samples: [u32; 4], fx: u32, fy: u32) -> u32 {
    let [a, b, c, d] = samples;
    lerp_pixel(lerp_pixel(a, b, fx), lerp_pixel(c, d, fx), fy)
}

/// Interpolates two rows with weight `f` / 256 on `lower`. The blur and
/// glass upsamplers only produce weights that are multiples of 32 (for 4×)
/// or 64 (for 2×); those specialize to pure shifts and adds with no 32-bit
/// multiply, bit-identical to [`lerp_pixel`], so SSE2 vectorizes them at
/// full width.
#[inline]
pub(crate) fn lerp_row(dst: &mut [u32], upper: &[u32], lower: &[u32], f: u32) {
    let n = dst.len();
    let upper = &upper[..n];
    let lower = &lower[..n];
    macro_rules! shift_loop {
        ($expr:expr) => {{
            let combine = $expr;
            for ((out, &a), &b) in dst.iter_mut().zip(upper).zip(lower) {
                let rb = combine(a & LANES, b & LANES);
                let ag = combine((a >> 8) & LANES, (b >> 8) & LANES);
                *out = rb | (ag << 8);
            }
        }};
    }
    match f {
        0 => dst.copy_from_slice(upper),
        32 => shift_loop!(|a: u32, b: u32| (((a << 3) - a + b + 0x0004_0004) >> 3) & LANES),
        64 => shift_loop!(|a: u32, b: u32| (((a << 1) + a + b + 0x0002_0002) >> 2) & LANES),
        96 => {
            shift_loop!(|a: u32, b: u32| (((a << 2) + a + (b << 1) + b + 0x0004_0004) >> 3) & LANES)
        }
        128 => shift_loop!(|a: u32, b: u32| ((a + b + 0x0001_0001) >> 1) & LANES),
        160 => {
            shift_loop!(|a: u32, b: u32| (((a << 1) + a + (b << 2) + b + 0x0004_0004) >> 3) & LANES)
        }
        192 => shift_loop!(|a: u32, b: u32| ((a + (b << 1) + b + 0x0002_0002) >> 2) & LANES),
        224 => shift_loop!(|a: u32, b: u32| ((a + (b << 3) - b + 0x0004_0004) >> 3) & LANES),
        _ => {
            for ((out, &a), &b) in dst.iter_mut().zip(upper).zip(lower) {
                *out = lerp_pixel(a, b, f);
            }
        }
    }
}

/// Interpolates two pixels with weight `f` / 256 on the second, two channels
/// per integer operation. `bilinear_mix` is two of these across, then one down.
#[inline]
pub(crate) fn lerp_pixel(a: u32, b: u32, f: u32) -> u32 {
    // Each lane holds at most 255 × 256 plus the rounding half, so two
    // channels never carry into each other.
    let lerp = |a: u32, b: u32| ((a * (256 - f) + b * f + 0x0080_0080) >> 8) & LANES;
    lerp(a & LANES, b & LANES) | (lerp((a >> 8) & LANES, (b >> 8) & LANES) << 8)
}

thread_local! {
    static ROW_SCRATCH: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Largest row scratch kept between calls, in words.
const ROW_SCRATCH_MAX: usize = 3 * 8192;

/// Runs `f` with a zeroed per-thread buffer of `len` words, so per-row
/// tables cost no allocation once warm. Capacity beyond
/// [`ROW_SCRATCH_MAX`] is released afterwards.
pub(crate) fn with_row_scratch<R>(len: usize, f: impl FnOnce(&mut [u32]) -> R) -> R {
    ROW_SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(mut scratch) => {
            scratch.clear();
            scratch.resize(len, 0);
            let result = f(&mut scratch);
            if scratch.capacity() > ROW_SCRATCH_MAX {
                scratch.clear();
                scratch.shrink_to(ROW_SCRATCH_MAX);
            }
            result
        }
        Err(_) => f(&mut vec![0; len]),
    })
}

/// Rounded division by a fixed `count` as a multiply and shift: exactly
/// `(value + count / 2) / count` for every channel sum of up to 256
/// `count`s, without a hardware divide per channel.
#[derive(Clone, Copy)]
pub(crate) struct Divider {
    half: u32,
    multiplier: u64,
}

impl Divider {
    /// `count` must be below 4096 (the exactness bound, see the test).
    pub(crate) fn new(count: u32) -> Self {
        debug_assert!((1..4096).contains(&count));
        Self {
            half: count / 2,
            multiplier: (1u64 << 32).div_ceil(u64::from(count)),
        }
    }

    #[inline]
    pub(crate) fn average(self, sum: u32) -> u32 {
        ((u64::from(sum + self.half) * self.multiplier) >> 32) as u32
    }

    /// Packs the averages of channel sums held two per word, alpha/red
    /// and green/blue in the upper and lower 16 bits as `LANES` leaves them:
    /// `alpha_green` from `(pixel >> 8) & LANES`, `red_blue` from
    /// `pixel & LANES`.
    #[inline]
    pub(crate) fn pack(self, alpha_green: u32, red_blue: u32) -> u32 {
        (self.average(alpha_green >> 16) << 24)
            | (self.average(red_blue >> 16) << 16)
            | (self.average(alpha_green & 0xffff) << 8)
            | self.average(red_blue & 0xffff)
    }
}

/// The red/blue (or alpha/green) channel pair of a pixel, one per 16-bit lane.
pub(crate) const LANES: u32 = 0x00ff_00ff;
/// The `+ 127` rounding term of the 8-bit products, in both lanes.
const HALF_LANES: u32 = 0x007f_007f;

/// `floor(v / 255)` in both 16-bit lanes of `v` at once. Exact for every lane
/// value up to `255 * 255 + 127`, the largest an 8-bit product plus its
/// rounding term reaches, and no lane carries into the other.
#[inline(always)]
pub(crate) const fn div255_lanes(v: u32) -> u32 {
    ((v + 0x0001_0001 + ((v >> 8) & LANES)) >> 8) & LANES
}

/// Premultiplied source-over. Two channels go through each integer
/// operation and there is no branch, so pixel loops vectorize; the result is
/// bit-identical to `src + (dst * (255 - src_alpha) + 127) / 255` per channel.
#[inline]
pub fn over(src: u32, dst: u32) -> u32 {
    let inv = 255 - (src >> 24);
    let red_blue = (src & LANES) + div255_lanes((dst & LANES) * inv + HALF_LANES);
    let alpha_green = ((src >> 8) & LANES) + div255_lanes(((dst >> 8) & LANES) * inv + HALF_LANES);
    red_blue | (alpha_green << 8)
}

/// Pixels per span class in [`over_span`] and [`window_span`].
const SPAN_CHUNK: usize = 8;

/// `over` of each `source` pixel onto `destination`, chunk by chunk:
/// all-zero chunks are skipped and all-opaque chunks copied, which is
/// exactly what `over` produces for them, so only translucent chunks pay
/// for the blend. Window content, icons, and panels are mostly one or the
/// other.
#[inline]
pub(crate) fn over_span(destination: &mut [u32], source: &[u32]) {
    let mut destination_chunks = destination.chunks_exact_mut(SPAN_CHUNK);
    let mut source_chunks = source.chunks_exact(SPAN_CHUNK);
    for (destination, source) in (&mut destination_chunks).zip(&mut source_chunks) {
        let (any, all) = source.iter().fold((0u32, u32::MAX), |(any, all), &pixel| {
            (any | pixel, all & pixel)
        });
        if any == 0 {
            continue;
        }
        if all >> 24 == 255 {
            destination.copy_from_slice(source);
            continue;
        }
        for (pixel, &source) in destination.iter_mut().zip(source) {
            *pixel = over(source, *pixel);
        }
    }
    for (pixel, &source) in destination_chunks
        .into_remainder()
        .iter_mut()
        .zip(source_chunks.remainder())
    {
        *pixel = over(source, *pixel);
    }
}

/// Like [`over_span`] for ARGB window content, which leaves pixels with
/// zero alpha out entirely, whatever their colour channels hold.
#[inline]
fn window_span(destination: &mut [u32], source: &[u32]) {
    let mut destination_chunks = destination.chunks_exact_mut(SPAN_CHUNK);
    let mut source_chunks = source.chunks_exact(SPAN_CHUNK);
    for (destination, source) in (&mut destination_chunks).zip(&mut source_chunks) {
        let (any, all) = source.iter().fold((0u32, u32::MAX), |(any, all), &pixel| {
            (any | pixel, all & pixel)
        });
        if any >> 24 == 0 {
            continue;
        }
        if all >> 24 == 255 {
            destination.copy_from_slice(source);
            continue;
        }
        for (pixel, &source) in destination.iter_mut().zip(source) {
            // Zero out RGB when alpha is 0 so `over(0, dst) == dst`
            // without a branch, letting the chunk auto-vectorize.
            let masked = if source >> 24 == 0 { 0 } else { source };
            *pixel = over(masked, *pixel);
        }
    }
    for (pixel, &source) in destination_chunks
        .into_remainder()
        .iter_mut()
        .zip(source_chunks.remainder())
    {
        if source >> 24 != 0 {
            *pixel = over(source, *pixel);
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

    #[test]
    fn divider_matches_rounded_division() {
        for count in (1..=260).chain([1023, 2048, 4095]) {
            let divider = Divider::new(count);
            for sum in 0..=255 * count {
                assert_eq!(
                    divider.average(sum),
                    (sum + count / 2) / count,
                    "{sum}/{count}"
                );
            }
        }
    }

    /// The per-channel formulas the lane arithmetic replaced.
    fn reference_over(src: u32, dst: u32) -> u32 {
        let sa = src >> 24;
        if sa == 255 {
            return src;
        }
        let inv = 255 - sa;
        let channel = |shift: u32| {
            ((src >> shift) & 255) + ((((dst >> shift) & 255) * inv + 127) / 255).min(255)
        };
        (channel(24) << 24) | (channel(16) << 16) | (channel(8) << 8) | channel(0)
    }

    fn reference_mix(from: u32, to: u32, amount: u8) -> u32 {
        if amount == 255 {
            return to;
        }
        let amount = u32::from(amount);
        let channel = |shift: u32| {
            let a = (from >> shift) & 255;
            let b = (to >> shift) & 255;
            ((a * (255 - amount) + b * amount + 127) / 255) << shift
        };
        channel(24) | channel(16) | channel(8) | channel(0)
    }

    fn reference_scale(color: u32, coverage: u8) -> u32 {
        let coverage = u32::from(coverage);
        let scale = |channel: u32| (channel * coverage + 127) / 255;
        (scale((color >> 24) & 255) << 24)
            | (scale((color >> 16) & 255) << 16)
            | (scale((color >> 8) & 255) << 8)
            | scale(color & 255)
    }

    #[test]
    fn lane_arithmetic_is_bit_identical_to_per_channel_division() {
        // Every channel value against every weight, then pseudo-random
        // pixels, including non-premultiplied ones whose sums overflow.
        for value in 0..=255u32 {
            for weight in 0..=255u32 {
                let pixel = value * 0x0101_0101;
                let src = (weight << 24) | (value * 0x0001_0101);
                assert_eq!(over(src, pixel), reference_over(src, pixel));
                assert_eq!(
                    scale_argb(pixel, weight as u8),
                    reference_scale(pixel, weight as u8)
                );
                assert_eq!(
                    mix(pixel, !pixel, weight as u8),
                    reference_mix(pixel, !pixel, weight as u8)
                );
            }
        }
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u32
        };
        for _ in 0..2_000_000 {
            let (a, b, w) = (next(), next(), next() as u8);
            assert_eq!(over(a, b), reference_over(a, b), "over {a:08x} {b:08x}");
            assert_eq!(mix(a, b, w), reference_mix(a, b, w));
            assert_eq!(scale_argb(a, w), reference_scale(a, w));
        }
    }
    #[test]
    fn clips_and_tracks_exact_damage() {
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
        assert_eq!(
            c.damage(),
            &[Rect {
                x: 0,
                y: 1,
                width: 2,
                height: 2
            }]
        );
        assert_eq!(p.iter().filter(|p| **p != 0).count(), 4);
    }
    #[test]
    fn premultiplied_source_over_is_deterministic() {
        assert_eq!(over(0x80800000, 0xff0000ff), 0xff80007f);
    }
    #[test]
    fn argb_blit_preserves_transparent_destination_pixels() {
        let mut pixels = vec![0xff102030, 0xff102030];
        let mut canvas = Canvas::new(&mut pixels, 2, 1);
        canvas.blit_argb(0, 0, 2, 1, &[0, 0x80800000]);
        assert_eq!(pixels, [0xff102030, 0xff881018]);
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

    #[test]
    fn rounded_gradient_shadow_and_scaling_are_clipped_and_deterministic() {
        let mut pixels = vec![0xff101010; 20 * 20];
        let mut canvas = Canvas::new(&mut pixels, 20, 20);
        canvas.shadow(
            Rect {
                x: 4,
                y: 4,
                width: 12,
                height: 10,
            },
            3,
            4,
            (1, 2),
            0x60000000,
        );
        canvas.rounded_fill(
            Rect {
                x: 4,
                y: 4,
                width: 12,
                height: 10,
            },
            3,
            0xff204060,
        );
        canvas.rounded_border(
            Rect {
                x: 4,
                y: 4,
                width: 12,
                height: 10,
            },
            3,
            1,
            0xff00d4ff,
        );
        canvas.linear_gradient(
            Rect {
                x: 7,
                y: 6,
                width: 6,
                height: 4,
            },
            0xff000000,
            0xffffffff,
            false,
        );
        canvas.blit_scaled_argb(1, 15, 6, 3, 2, 1, &[0xffff0000, 0xff0000ff]);
        assert_eq!(pixels[8 * 20 + 7], 0xff000000);
        assert_eq!(pixels[8 * 20 + 12], 0xffffffff);
        let middle = pixels[16 * 20 + 3];
        assert!((middle >> 16) & 255 > 0);
        assert!(middle & 255 > 0);
        assert_ne!(pixels[8 * 20 + 16], 0xff101010);
    }

    #[test]
    fn decoration_controls_are_disjoint_and_not_draggable() {
        let content = Rect {
            x: 100,
            y: 80,
            width: 400,
            height: 240,
        };
        let layout = DecorationLayout::new(content, false);
        assert_eq!(Theme::TITLEBAR_HEIGHT, 30);
        assert_eq!(Theme::CONTROL_WIDTH, 40);
        assert_eq!(Theme::WINDOW_RADIUS, 12);
        assert_eq!(
            layout.frame,
            Rect {
                x: 99,
                y: 49,
                width: 402,
                height: 272
            }
        );
        assert_eq!(
            DecorationLayout::content_for_frame(layout.frame, false, false),
            content
        );
        // Windows 11 order, 40x30 controls flush with the frame's right edge.
        assert_eq!(layout.close.x + layout.close.width as i32, 501);
        assert_eq!((layout.close.width, layout.close.height), (40, 30));
        assert!(layout.minimize.x < layout.maximize.x && layout.maximize.x < layout.close.x);
        for (rect, control) in [
            (layout.minimize, DecorationControl::Minimize),
            (layout.maximize, DecorationControl::Maximize),
            (layout.close, DecorationControl::Close),
        ] {
            let point = (rect.x + 1, rect.y + 1);
            assert_eq!(layout.control_at(point.0, point.1), Some(control));
            assert!(!layout.draggable_at(point.0, point.1));
        }
        assert!(layout.draggable_at(layout.titlebar.x + 12, layout.titlebar.y + 12));

        // Tiled windows show only Close; minimize/maximize regions are draggable for tile swap.
        let tiled = DecorationLayout::for_window(content, false, true);
        assert_eq!(
            tiled.control_at(tiled.close.x + 1, tiled.close.y + 1),
            Some(DecorationControl::Close)
        );
        assert_eq!(
            tiled.control_at(tiled.maximize.x + 1, tiled.maximize.y + 1),
            None
        );
        assert_eq!(
            tiled.control_at(tiled.minimize.x + 1, tiled.minimize.y + 1),
            None
        );
        assert!(tiled.draggable_at(tiled.maximize.x + 1, tiled.maximize.y + 1));
    }

    #[test]
    fn maximized_decoration_has_no_outer_border() {
        let layout = DecorationLayout::new(
            Rect {
                x: 0,
                y: 48,
                width: 800,
                height: 404,
            },
            true,
        );
        assert_eq!(
            layout.frame,
            Rect {
                x: 0,
                y: 18,
                width: 800,
                height: 434
            }
        );
        assert_eq!(layout.titlebar.height, Theme::TITLEBAR_HEIGHT);
    }

    #[test]
    fn gamma_lut_round_trips_every_srgb_byte_and_blends_linearly() {
        let lut = gamma_lut();
        for c in 0..=255u8 {
            assert_eq!(lut.srgb(lut.to_linear[c as usize]), c, "byte {c}");
        }
        let mut pixels = vec![0xff00_0000; 4];
        let mut canvas = Canvas::new(&mut pixels, 2, 2);
        canvas.blit_mask(0, 0, 1, 1, &[128], 0xffff_ffff);
        canvas.blit_mask_gamma(1, 0, 1, 1, &[128], 0xffff_ffff);
        let linear_naive = pixels[0] & 255;
        let gamma_correct = pixels[1] & 255;
        assert_eq!(linear_naive, 128);
        assert!(
            (185..=190).contains(&gamma_correct),
            "gamma midpoint={gamma_correct}"
        );

        let mut on_white = vec![0xffff_ffff; 2];
        let mut c2 = Canvas::new(&mut on_white, 2, 1);
        c2.blit_mask_gamma(0, 0, 1, 1, &[128], 0xff00_0000);
        let black_on_white = on_white[0] & 255;
        assert!(
            (185..=190).contains(&black_on_white),
            "black-on-white midpoint={black_on_white}"
        );
    }

    #[test]
    fn mask_blitting_clips_and_tracks_damage() {
        let mut pixels = vec![0xff10_2030; 16];
        let mask = [255u8, 128, 64, 255];
        let mut canvas = Canvas::new(&mut pixels, 4, 4);
        canvas.set_clip(Rect {
            x: 1,
            y: 1,
            width: 2,
            height: 2,
        });
        canvas.blit_mask(2, 2, 2, 2, &mask, 0xffff_0000);
        assert_eq!(
            canvas.damage(),
            &[Rect {
                x: 2,
                y: 2,
                width: 1,
                height: 1
            }]
        );
        assert_eq!(pixels[2 * 4 + 2], 0xffff_0000);
        assert_eq!(pixels[2 * 4 + 3], 0xff10_2030);
        assert_eq!(pixels[3 * 4 + 2], 0xff10_2030);
    }

    #[test]
    fn damage_spills_past_inline_capacity_without_losing_rects() {
        let mut pixels = vec![0u32; 64];
        let mut canvas = Canvas::new(&mut pixels, 8, 8);
        for i in 0..20 {
            canvas.fill(
                Rect {
                    x: i % 8,
                    y: i / 8,
                    width: 1,
                    height: 1,
                },
                0xff00_00ff,
            );
        }
        assert_eq!(canvas.damage().len(), 20);
        canvas.clear_damage();
        assert!(canvas.damage().is_empty());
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
    #[allow(clippy::too_many_arguments)]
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
        for _ in 0..150 {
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
            let radii = CornerRadii::new(radius(), radius(), radius(), radius());
            let blur = 1 + random.below(40);
            let spread = random.below(25) as i32 - 12;
            let offset = (random.below(21) as i32 - 10, random.below(21) as i32 - 10);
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
    #[allow(clippy::too_many_arguments)]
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
}
