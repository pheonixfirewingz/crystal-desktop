//! Frosted-glass backdrops and glass material tint: blur and saturate what lies
//! beneath a surface, then apply the gradient tint, inner rim/edge/shade lines,
//! and floating shadow.
//!
//! The blur downsamples by up to 4×, runs three sliding-window box passes
//! (a close Gaussian approximation whose cost does not grow with the
//! radius), and upsamples bilinearly. Results are cached per region and
//! reused while the pixels beneath are unchanged, so a static desktop
//! never re-blurs.

use crate::path::{CornerRadii, InnerStroke};
use crate::theme::rgb_luma;
use crate::vector;
use crate::{
    BlurCache, Canvas, Divider, HARD_BLUR_CACHE_ENTRIES, LANES, Rect, interpolate_argb, mix,
    rounded_coverage,
};

/// Default backdrop Gaussian blur radius from `plan/design.md`.
pub const DEFAULT_BLUR_RADIUS: u32 = 28;
/// Default backdrop saturation multiplier from `plan/design.md`.
pub const DEFAULT_SATURATION: f32 = 1.7;
/// Floating glass shadow offset `(x, y)` in pixels.
pub const GLASS_SHADOW_OFFSET: (i32, i32) = (0, 12);
/// Floating glass shadow blur radius in pixels.
pub const GLASS_SHADOW_BLUR: u32 = 32;
/// Floating glass shadow spread in pixels.
pub const GLASS_SHADOW_SPREAD: i32 = -8;
/// Maximum client-declared glass regions per `wl_surface` (`crystal_glass_v1`).
pub const MAX_GLASS_REGIONS: usize = 64;

const ALPHA_MASK_THRESHOLD: u32 = 0x50;

/// Glass layer role declared over `crystal_glass_v1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum GlassKind {
    Frame = 0,
    Sidebar = 1,
    Page = 2,
    Panel = 3,
    Read = 4,
    Onyx = 5,
}

impl GlassKind {
    pub const fn to_u32(self) -> u32 {
        self as u32
    }

    pub const fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Frame),
            1 => Some(Self::Sidebar),
            2 => Some(Self::Page),
            3 => Some(Self::Panel),
            4 => Some(Self::Read),
            5 => Some(Self::Onyx),
            _ => None,
        }
    }
}

/// A rounded frosted-glass region on a surface (`crystal_glass_v1.set_regions`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlassRegion {
    pub rect: Rect,
    pub radius: u32,
    pub kind: GlassKind,
}

impl GlassRegion {
    /// Bytes per packed region record on the wire.
    pub const WIRE_SIZE: usize = 24;

    pub fn encode_slice(regions: &[Self]) -> Vec<u8> {
        let mut out = Vec::with_capacity(regions.len() * Self::WIRE_SIZE);
        for region in regions {
            out.extend_from_slice(&region.rect.x.to_ne_bytes());
            out.extend_from_slice(&region.rect.y.to_ne_bytes());
            out.extend_from_slice(&region.rect.width.to_ne_bytes());
            out.extend_from_slice(&region.rect.height.to_ne_bytes());
            out.extend_from_slice(&region.radius.to_ne_bytes());
            out.extend_from_slice(&region.kind.to_u32().to_ne_bytes());
        }
        out
    }

    pub fn decode_slice(bytes: &[u8]) -> Option<Vec<Self>> {
        if !bytes.len().is_multiple_of(Self::WIRE_SIZE) {
            return None;
        }
        let count = bytes.len() / Self::WIRE_SIZE;
        if count > MAX_GLASS_REGIONS {
            return None;
        }
        let mut regions = Vec::with_capacity(count);
        for chunk in bytes.chunks_exact(Self::WIRE_SIZE) {
            let field = |offset: usize| -> Option<[u8; 4]> {
                chunk.get(offset..offset + 4)?.try_into().ok()
            };
            let x = i32::from_ne_bytes(field(0)?);
            let y = i32::from_ne_bytes(field(4)?);
            let width = u32::from_ne_bytes(field(8)?);
            let height = u32::from_ne_bytes(field(12)?);
            let radius = u32::from_ne_bytes(field(16)?);
            let kind = GlassKind::from_u32(u32::from_ne_bytes(field(20)?))?;
            regions.push(Self {
                rect: Rect {
                    x,
                    y,
                    width,
                    height,
                },
                radius,
                kind,
            });
        }
        Some(regions)
    }
}

/// Cached ¼-scale blurred & saturated copy of the wallpaper layer.
///
/// Rebuilt only when the wallpaper buffer, output size, scale, or blur radius
/// changes; never per frame.
#[derive(Default)]
pub struct GlassCache {
    small_pixels: Vec<u32>,
    width: u32,
    height: u32,
    small_width: u32,
    small_height: u32,
    scale: u32,
    blur_radius: u32,
    overall_luma: f32,
    rebuilds: u64,
    hits: u64,
    /// Interpolated rows of the region being composited, reused per call.
    lines: RowLines,
}

impl std::fmt::Debug for GlassCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlassCache")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("small_width", &self.small_width)
            .field("small_height", &self.small_height)
            .field("scale", &self.scale)
            .field("blur_radius", &self.blur_radius)
            .field("rebuilds", &self.rebuilds)
            .field("hits", &self.hits)
            .finish()
    }
}

impl GlassCache {
    pub fn clear(&mut self) {
        self.small_pixels.clear();
        self.width = 0;
        self.height = 0;
        self.small_width = 0;
        self.small_height = 0;
    }

    /// Clears the cached backdrop and releases all backing heap allocations
    /// (used while the display is blanked, lid-closed, or on another VT).
    pub fn release_memory(&mut self) {
        self.clear();
        self.small_pixels = Vec::new();
        self.lines = RowLines::default();
    }

    pub fn is_valid(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.small_width > 0
            && self.small_height > 0
            && self.small_pixels.len() == self.small_width as usize * self.small_height as usize
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn scale(&self) -> u32 {
        self.scale
    }

    pub fn overall_luma(&self) -> f32 {
        self.overall_luma
    }

    pub fn rebuilds(&self) -> u64 {
        self.rebuilds
    }

    pub fn hits(&self) -> u64 {
        self.hits
    }

    /// The ¼-scale blurred wallpaper and its size (for GPU upload).
    pub fn small_pixels(&self) -> (&[u32], u32, u32) {
        (&self.small_pixels, self.small_width, self.small_height)
    }

    pub fn byte_len(&self) -> usize {
        self.small_pixels.len() * std::mem::size_of::<u32>()
    }

    /// Rebuilds the ¼-scale glass cache from an opaque/ARGB wallpaper buffer.
    pub fn rebuild(
        &mut self,
        wallpaper: &[u32],
        width: u32,
        height: u32,
        blur_radius: u32,
        scale: u32,
    ) {
        if width == 0 || height == 0 || wallpaper.len() != width as usize * height as usize {
            self.clear();
            return;
        }
        let small_width = width.div_ceil(4);
        let small_height = height.div_ceil(4);
        let small = downsample(wallpaper, width, height, 4, small_width, small_height);
        self.finish_rebuild(
            small,
            width,
            height,
            small_width,
            small_height,
            blur_radius,
            scale,
        );
    }

    /// Rebuilds the ¼-scale glass cache directly from a procedural wallpaper
    /// preset without needing a full-screen wallpaper pixel buffer.
    pub fn rebuild_procedural(
        &mut self,
        preset: crate::ProceduralWallpaper,
        width: u32,
        height: u32,
        blur_radius: u32,
        scale: u32,
    ) {
        if width == 0 || height == 0 {
            self.clear();
            return;
        }
        let small_width = width.div_ceil(4);
        let small_height = height.div_ceil(4);
        let small = preset.render(small_width, small_height);
        self.finish_rebuild(
            small,
            width,
            height,
            small_width,
            small_height,
            blur_radius,
            scale,
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper factoring shared blur and luminance finalization"
    )]
    fn finish_rebuild(
        &mut self,
        mut small: Vec<u32>,
        width: u32,
        height: u32,
        small_width: u32,
        small_height: u32,
        blur_radius: u32,
        scale: u32,
    ) {
        let scale = scale.max(1);
        if blur_radius > 0 {
            let effective = blur_radius.saturating_mul(scale).min(64);
            let box_radius = (effective / 4 / 2).max(1) as usize;
            let mut scratch = vec![0u32; small.len()];
            box_blur(
                &mut small,
                &mut scratch,
                small_width as usize,
                small_height as usize,
                box_radius,
            );
            saturate(&mut small, DEFAULT_SATURATION);
        }
        let sum: f64 = small
            .iter()
            .map(|&pixel| {
                f64::from(rgb_luma([
                    ((pixel >> 16) & 255) as u8,
                    ((pixel >> 8) & 255) as u8,
                    (pixel & 255) as u8,
                ]))
            })
            .sum();
        self.overall_luma = (sum / small.len().max(1) as f64) as f32;
        self.small_pixels = small;
        self.width = width;
        self.height = height;
        self.small_width = small_width;
        self.small_height = small_height;
        self.scale = scale;
        self.blur_radius = blur_radius;
        self.rebuilds += 1;
    }

    /// Computes mean luminance `L` (`0.0..=1.0`) of the cached ¼-scale
    /// wallpaper under `rect`. Falls back to `overall_luma()` if empty.
    pub fn mean_luma(&self, rect: Rect) -> f32 {
        if !self.is_valid() {
            return self.overall_luma;
        }
        let bounds = Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        };
        let Some(clipped) = rect.intersect(bounds) else {
            return self.overall_luma;
        };
        let sx0 = (clipped.x as u32 / 4).min(self.small_width.saturating_sub(1));
        let sy0 = (clipped.y as u32 / 4).min(self.small_height.saturating_sub(1));
        let sx1 = (clipped.x as u32 + clipped.width)
            .div_ceil(4)
            .clamp(sx0 + 1, self.small_width);
        let sy1 = (clipped.y as u32 + clipped.height)
            .div_ceil(4)
            .clamp(sy0 + 1, self.small_height);
        let mut sum = 0.0f64;
        let mut count = 0u64;
        for sy in sy0..sy1 {
            let row = sy as usize * self.small_width as usize;
            for sx in sx0..sx1 {
                let pixel = self.small_pixels[row + sx as usize];
                sum += f64::from(rgb_luma([
                    ((pixel >> 16) & 255) as u8,
                    ((pixel >> 8) & 255) as u8,
                    (pixel & 255) as u8,
                ]));
                count += 1;
            }
        }
        if count == 0 {
            self.overall_luma
        } else {
            (sum / count as f64) as f32
        }
    }
}

/// Premultiplied ARGB color parameters for [`Canvas::glass_tint`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlassColors {
    /// Top stop of the tint gradient (`glass hi`).
    pub glass_hi: u32,
    /// Bottom stop (from 46% of the surface height downward) (`glass`).
    pub glass: u32,
    /// 1px top inside highlight (`rim`).
    pub rim: u32,
    /// 1px inner border (`edge`).
    pub edge: u32,
    /// 1px bottom inside shade (`shade`).
    pub shade: u32,
    /// Floating surface shadow (`Some(shadow)`), or `None` for non-floating surfaces.
    pub shadow: Option<u32>,
}

/// Where a glass backdrop shows through.
#[derive(Clone, Copy)]
pub enum GlassMask<'a> {
    /// A rounded rectangle with the given corner radii: top, then bottom.
    Rounded { top: u32, bottom: u32 },
    /// A rounded rectangle with arbitrary per-corner radii.
    Corners(CornerRadii),
    /// The alpha channel of a premultiplied surface of the backdrop's size.
    /// Alpha above the glass threshold is glass; the backdrop fades in over the
    /// 64 alpha steps above it (anti-aliased edges), and fainter pixels
    /// such as soft drop shadows get no backdrop at all.
    Alpha(&'a [u32]),
}

impl std::fmt::Debug for GlassMask<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rounded { top, bottom } => f
                .debug_struct("GlassMask::Rounded")
                .field("top", top)
                .field("bottom", bottom)
                .finish(),
            Self::Corners(radii) => f.debug_tuple("GlassMask::Corners").field(radii).finish(),
            Self::Alpha(pixels) => f
                .debug_struct("GlassMask::Alpha")
                .field("pixels", &pixels.len())
                .finish(),
        }
    }
}

impl Canvas<'_> {
    /// Draws the Crystal Glass material over pixels the compositor has already
    /// blurred: optional floating shadow (`0 12 32 -8`), vertical tint gradient
    /// from `glass_hi` to `glass` at 46% height, then 1px `shade` (bottom),
    /// `edge` (full ring), and `rim` (top). Never blurs.
    pub fn glass_tint(&mut self, rect: Rect, radii: CornerRadii, colors: GlassColors) {
        if rect.width == 0 || rect.height == 0 {
            return;
        }
        if let Some(shadow) = colors.shadow {
            self.shadow_spread(
                rect,
                radii,
                GLASS_SHADOW_BLUR,
                GLASS_SHADOW_SPREAD,
                GLASS_SHADOW_OFFSET,
                shadow,
            );
        }
        if rect.intersect(self.clip).is_none() {
            return;
        }
        let gradient_max = ((rect.height as f32 * 0.46).round() as u32).max(1);
        if colors.glass_hi == colors.glass || rect.height <= 1 {
            self.fill_rounded(rect, radii, colors.glass_hi, None);
        } else {
            self.fill_rounded(
                rect,
                radii,
                colors.glass,
                Some(&|y| {
                    let dy = (i64::from(y) - i64::from(rect.y)).max(0) as u32;
                    if dy >= gradient_max {
                        colors.glass
                    } else {
                        interpolate_argb(colors.glass_hi, colors.glass, dy, gradient_max)
                    }
                }),
            );
        }
        self.inner_stroke(rect, radii, InnerStroke::Bottom, colors.shade);
        self.inner_stroke(rect, radii, InnerStroke::Full, colors.edge);
        self.inner_stroke(rect, radii, InnerStroke::Top, colors.rim);
    }

    /// Draws a subtle glass refraction shimmer sweeping upward and diagonally
    /// across `rect` (clipped to `radii`) as a floating glass popover opens
    /// (`progress` in `0.0..=1.0`).
    ///
    /// Uses a `sin(π * progress)` envelope so the shimmer begins and ends at
    /// zero, leaving no trace on a settled surface. `bright` tunes peak opacity
    /// for clear (`true`) vs smoked (`false`) glass.
    pub fn glass_shimmer(&mut self, rect: Rect, radii: CornerRadii, progress: f32, bright: bool) {
        if rect.width == 0 || rect.height == 0 || !(0.0..1.0).contains(&progress) {
            return;
        }
        let env = (std::f32::consts::PI * progress).sin();
        if env < 0.01 {
            return;
        }
        let Some(target) = rect.intersect(self.clip) else {
            return;
        };
        let (main_peak, cool_peak, warm_peak) = if bright {
            (0.16 * env, 0.045 * env, 0.035 * env)
        } else {
            (0.10 * env, 0.035 * env, 0.025 * env)
        };
        let mask = crate::CornerMask::new(rect, radii);
        let inv_w = 1.0 / rect.width as f32;
        let inv_h = 1.0 / rect.height as f32;
        let center = -0.22 + progress * 1.44;
        let half_main = 0.22;
        let half_prism = 0.14;
        let prism_shift = 0.07;
        let band_extent = half_main;
        let bump = |t: f32| -> f32 {
            if t.abs() >= 1.0 {
                0.0
            } else {
                let c = 0.5 * (1.0 + (std::f32::consts::PI * t).cos());
                c * c
            }
        };

        let stride = self.width as usize;
        let pixels = self.pixels.area(target);
        for y in target.y..target.y + target.height as i32 {
            let v = 1.0 - (y - rect.y) as f32 * inv_h;
            let s_min = 0.72 * v;
            let s_max = s_min + 0.28;
            if s_max < center - band_extent || s_min > center + band_extent {
                continue;
            }
            let row = &mut pixels[y as usize * stride..];
            for x in target.x..target.x + target.width as i32 {
                let u = (x - rect.x) as f32 * inv_w;
                let d = s_min + 0.28 * u - center;
                if d.abs() >= band_extent {
                    continue;
                }
                let cov = mask.coverage(x, y);
                if cov == 0 {
                    continue;
                }
                let m = bump(d / half_main) * main_peak;
                let c = bump((d + prism_shift) / half_prism) * cool_peak;
                let w = bump((d - prism_shift) / half_prism) * warm_peak;
                let cov_f = f32::from(cov) * (1.0 / 255.0);
                let a = ((m + c + w) * cov_f).min(0.24);
                if a <= 0.002 {
                    continue;
                }
                let sr = (m * 255.0 + c * 124.0 + w * 255.0) * cov_f;
                let sg = (m * 255.0 + c * 204.0 + w * 240.0) * cov_f;
                let sb = (m * 255.0 + c * 255.0 + w * 212.0) * cov_f;
                let sa = a * 255.0;

                let dst = row[x as usize];
                let inv_a = 1.0 - a;
                let da = ((dst >> 24) & 0xff) as f32;
                let dr = ((dst >> 16) & 0xff) as f32;
                let dg = ((dst >> 8) & 0xff) as f32;
                let db = (dst & 0xff) as f32;
                let out_a = (sa + da * inv_a).round().clamp(0.0, 255.0) as u32;
                let out_r = (sr + dr * inv_a).round().clamp(0.0, 255.0) as u32;
                let out_g = (sg + dg * inv_a).round().clamp(0.0, 255.0) as u32;
                let out_b = (sb + db * inv_a).round().clamp(0.0, 255.0) as u32;
                row[x as usize] = (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b;
            }
        }
    }

    /// Replaces the pixels under `rect` with a blurred, saturated copy, but
    /// only inside `mask`. Like `blur`, it runs only when `rect` touches the
    /// clip and then processes the whole `rect`, so callers must make clip
    /// regions cover glass regions they touch.
    ///
    /// The blur stays at ¼ (or ½) scale in the cache and is sampled straight
    /// into the canvas: a region costs 1/16 of its pixels and no full-size
    /// scratch.
    pub fn glass_backdrop(
        &mut self,
        rect: Rect,
        radius: u32,
        mask: GlassMask<'_>,
        cache: &mut BlurCache,
    ) {
        if radius == 0 || rect.intersect(self.clip).is_none() {
            return;
        }
        let Some(target) = rect.intersect(self.bounds()) else {
            return;
        };
        if let GlassMask::Alpha(alpha) = mask
            && alpha.len() != rect.width as usize * rect.height as usize
        {
            return;
        }
        // A region the cache holds is updated only inside the clip, which
        // the caller grew by the blur's reach (see `BlurCache::live_grid`);
        // otherwise the whole region is blurred and drawn.
        let mut area = target.intersect(self.clip).unwrap_or(target);
        let pixels = self.pixels.area(target);
        let key = if area != target && cache.holds_glass(target, radius) {
            cache.partial_update(pixels, self.width, target, area, radius)
        } else {
            area = target;
            cache.blurred(pixels, self.width, target, radius, GLASS_TAG)
        };
        let mask = PreparedMask::new(rect, mask);
        let BlurCache {
            entries,
            columns,
            lines,
            ..
        } = cache;
        let small = &entries[&key];
        let x0 = area.x - target.x;
        let x_mode = if small.factor == 4 {
            RowX::Factor4 {
                x0,
                width: area.width,
            }
        } else {
            small.column_taps(x0, area.width, columns);
            RowX::Taps(columns)
        };
        lines.reset(self.glass_side);
        let stride = self.width as usize;
        for y in area.y..area.y + area.height as i32 {
            let (full_start, full_end) = mask.full_span(y);
            let row = tap(y - target.y, small.factor, small.height);
            let (upper, lower) = lines.pair(small.image(), x_mode, row);
            let line = &mut pixels[y as usize * stride + area.x as usize..][..area.width as usize];
            mask.compose_row(
                line,
                area.x,
                y,
                (full_start, full_end),
                |index| crate::lerp_pixel(upper[index], lower[index], row.weight),
                |pixels, start| {
                    crate::lerp_row(pixels, &upper[start..], &lower[start..], row.weight);
                },
            );
        }
        self.push_damage(area);
    }

    /// Composites the pre-blurred ¼-scale wallpaper `cache` inside `rect` and
    /// `mask`, clipped strictly to the current damage clip. No allocation once
    /// the cache's tap table has grown to the widest region.
    pub fn glass_backdrop_from_cache(
        &mut self,
        rect: Rect,
        mask: GlassMask<'_>,
        cache: &mut GlassCache,
    ) {
        if !cache.is_valid() {
            return;
        }
        let Some(target) = rect.intersect(self.clip) else {
            return;
        };
        if let GlassMask::Alpha(alpha) = mask
            && alpha.len() != rect.width as usize * rect.height as usize
        {
            return;
        }
        let mask = PreparedMask::new(rect, mask);
        let GlassCache {
            small_pixels,
            small_width,
            small_height,
            lines,
            hits,
            ..
        } = cache;
        let small = SmallImage {
            pixels: small_pixels,
            width: *small_width,
            height: *small_height,
        };
        // Output pixel x samples the ¼-scale cache at (x + 0.5) / 4 - 0.5,
        // the same taps as a region starting at the canvas origin. Each
        // cache row is interpolated across once and shared by the output
        // rows that sample it.
        let x_mode = RowX::Factor4 {
            x0: target.x,
            width: target.width,
        };
        lines.reset(self.glass_side);
        let stride = self.width as usize;
        let pixels = self.pixels.area(target);
        for y in target.y..target.y + target.height as i32 {
            let (full_start, full_end) = mask.full_span(y);
            let row = tap(y, 4, small.height);
            let (upper, lower) = lines.pair(small, x_mode, row);
            let line =
                &mut pixels[y as usize * stride + target.x as usize..][..target.width as usize];
            mask.compose_row(
                line,
                target.x,
                y,
                (full_start, full_end),
                |index| crate::lerp_pixel(upper[index], lower[index], row.weight),
                |pixels, start| {
                    crate::lerp_row(pixels, &upper[start..], &lower[start..], row.weight);
                },
            );
        }
        *hits += 1;
        self.push_damage(target);
    }
}

/// The adaptive contrast clamp of `shaders/glass.frag` for one text side, in
/// fixed point: matching backdrops are untouched, and pixels of the opposing
/// brightness fade towards a frost colour so text stays WCAG AA legible.
///
/// It runs on the reduced backdrop rows, before upsampling: they are smooth
/// and hold 1/16 of the pixels a region shows.
#[derive(Clone, Copy)]
struct ContrastClamp {
    /// Mixing starts where `sign * (77 r + 150 g + 29 b)` passes `start`,
    /// and grows by `slope` / 2^29 per unit.
    sign: i32,
    start: i32,
    slope: i32,
    /// The frost colour's channels, times 128.
    frost: [i32; 3],
}

impl ContrastClamp {
    /// A luma of 1.0 as the weighted channel sum.
    const WHITE: f64 = 256.0 * 255.0;

    const fn new(sign: i32, start: f64, span: f64, strength: f64, frost: [f64; 3]) -> Self {
        const fn channel(value: f64) -> i32 {
            (value * 255.0 * 128.0 + 0.5) as i32
        }
        Self {
            sign,
            start: (start * Self::WHITE) as i32,
            slope: (strength / (span * Self::WHITE) * (1 << 29) as f64 + 0.5) as i32,
            frost: [channel(frost[0]), channel(frost[1]), channel(frost[2])],
        }
    }

    const BRIGHT: Self = Self::new(-1, -0.78, 0.78, 0.80, [0.95, 0.96, 0.98]);
    const DIM: Self = Self::new(1, 0.18, 0.82, 0.85, [0.10, 0.11, 0.14]);

    const fn for_side(side: crate::Side) -> Self {
        match side {
            crate::Side::Bright => Self::BRIGHT,
            crate::Side::Dim => Self::DIM,
        }
    }

    /// Writes the clamped `source` into `output`. No branches, so it
    /// vectorizes.
    fn row(self, output: &mut [u32], source: &[u32]) {
        for (output, &pixel) in output.iter_mut().zip(source) {
            let r = (pixel >> 16 & 255) as i32;
            let g = (pixel >> 8 & 255) as i32;
            let b = (pixel & 255) as i32;
            let over = (self.sign * (77 * r + 150 * g + 29 * b) - self.start).max(0);
            // Up to 0.85 in 1/2^15 units.
            let t = (over * self.slope) >> 14;
            let mix = |channel: i32, frost: i32| {
                ((channel * 128 * (32768 - t) + frost * t + (1 << 21)) >> 22) as u32
            };
            *output = pixel & 0xff00_0000
                | mix(r, self.frost[0]) << 16
                | mix(g, self.frost[1]) << 8
                | mix(b, self.frost[2]);
        }
    }
}

/// Salt that keeps glass and plain-blur signatures of one region apart.
const GLASS_TAG: u32 = 0x5a00_0000;

/// One bilinear tap along an axis: the two source indices and the weight of
/// the second, in 1/256 units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tap {
    first: u32,
    second: u32,
    weight: u32,
}

/// A borrowed downscaled image sampled with [`Tap`]s.
#[derive(Clone, Copy)]
pub(crate) struct SmallImage<'a> {
    pub(crate) pixels: &'a [u32],
    pub(crate) width: u32,
    pub(crate) height: u32,
}

impl SmallImage<'_> {
    /// The tap for full-size coordinate `x` when the image is `factor`
    /// times smaller: the sample point `(x + 0.5) / factor - 0.5`, clamped
    /// to the image, exactly as the float upsampler computed it.
    #[inline]
    pub(crate) fn tap_x(&self, x: i32, factor: u32) -> Tap {
        tap(x, factor, self.width)
    }
}

/// Horizontal sampling plan for [`RowLines`].
#[derive(Clone, Copy)]
pub(crate) enum RowX<'a> {
    /// Exact 4× upsampling starting at output column `x0` for `width` pixels:
    /// avoids building a `Tap` table and runs shift-only 1/8 interpolation on
    /// four output pixels per adjacent source pair.
    Factor4 { x0: i32, width: u32 },
    /// General per-column taps (used for 2× upsampling).
    Taps(&'a [Tap]),
}

impl RowX<'_> {
    /// The columns `[first, last)` it reads of a row `length` wide.
    fn reach(self, length: u32) -> (usize, usize) {
        let ends = match self {
            Self::Factor4 { width: 0, .. } => None,
            Self::Factor4 { x0, width } => {
                Some((tap(x0, 4, length), tap(x0 + width as i32 - 1, 4, length)))
            }
            Self::Taps(taps) => taps.first().copied().zip(taps.last().copied()),
        };
        ends.map_or((0, 0), |(first, last)| {
            (first.first as usize, last.second as usize + 1)
        })
    }
}

/// Two cache rows interpolated across the output columns of one region.
/// Neighbouring output rows sample the same pair, so each row is computed
/// once instead of once per output row.
#[derive(Default)]
pub(crate) struct RowLines {
    rows: [Option<u32>; 2],
    lines: [Vec<u32>; 2],
    /// The contrast clamp of this region, and the reduced row it was applied
    /// to last.
    clamp: Option<ContrastClamp>,
    clamped: Vec<u32>,
}

impl RowLines {
    /// Starts a region whose text is on `side` (`None`: no contrast clamp).
    pub(crate) fn reset(&mut self, side: Option<crate::Side>) {
        self.rows = [None; 2];
        self.clamp = side.map(ContrastClamp::for_side);
    }

    /// The interpolated lines for the two rows `row` blends between.
    pub(crate) fn pair(
        &mut self,
        image: SmallImage<'_>,
        x_mode: RowX<'_>,
        row: Tap,
    ) -> (&[u32], &[u32]) {
        let upper = self.slot(image, x_mode, row.first, row.second);
        let lower = self.slot(image, x_mode, row.second, row.first);
        (&self.lines[upper], &self.lines[lower])
    }

    fn slot(&mut self, image: SmallImage<'_>, x_mode: RowX<'_>, row: u32, keep: u32) -> usize {
        if let Some(slot) = self.rows.iter().position(|held| *held == Some(row)) {
            return slot;
        }
        let slot = usize::from(self.rows[0] == Some(keep));
        let start = (row * image.width) as usize;
        let source = &image.pixels[start..start + image.width as usize];
        let source = if let Some(clamp) = self.clamp {
            // Only the columns this region reads; the rest stay stale.
            let (first, last) = x_mode.reach(image.width);
            self.clamped.resize(source.len(), 0);
            clamp.row(&mut self.clamped[first..last], &source[first..last]);
            &self.clamped
        } else {
            source
        };
        let line = &mut self.lines[slot];
        match x_mode {
            RowX::Factor4 { x0, width } => {
                line.resize(width as usize, 0);
                upsample_row_4x(line, source, x0);
            }
            RowX::Taps(columns) => {
                line.resize(columns.len(), 0);
                for (dst, tap) in line.iter_mut().zip(columns) {
                    *dst = crate::lerp_pixel(
                        source[tap.first as usize],
                        source[tap.second as usize],
                        tap.weight,
                    );
                }
            }
        }
        self.rows[slot] = Some(row);
        slot
    }
}

/// Horizontal 4× bilinear upsampling of one reduced-scale row starting at
/// output coordinate `x0`, bit-identical to `tap(x, 4, source.len())` +
/// `lerp_pixel`.
fn upsample_row_4x(dst: &mut [u32], source: &[u32], x0: i32) {
    let n = dst.len();
    if n == 0 || source.is_empty() {
        return;
    }
    let last_src = source.len() - 1;
    if last_src == 0 {
        dst.fill(source[0]);
        return;
    }
    // For x < 2, `tap(x, 4, w)` clamps to (0, 1, 0) => source[0].
    // For x >= 4 * last_src + 2, `tap` clamps to (last_src, last_src, 0) => source[last_src].
    // For 2 <= x < 4 * last_src + 2, let u = x - 2:
    //   sx = u / 4, phase = u % 4 -> weights (32, 96, 160, 224) = (1, 3, 5, 7) / 8.
    let x_end = x0 + n as i32;
    let ramp_start = 2i32;
    let ramp_end = (last_src as i32) * 4 + 2;

    let mut i = 0usize;
    if x0 < ramp_start {
        let count = (ramp_start.min(x_end) - x0) as usize;
        dst[..count].fill(source[0]);
        i = count;
    }

    let mid_start = x0.max(ramp_start);
    let mid_end = x_end.min(ramp_end);
    if mid_start < mid_end {
        let mut x = mid_start;
        // Align to phase 0 ((x - 2) % 4 == 0).
        while x < mid_end && (x - 2) & 3 != 0 {
            let u = (x - 2) as usize;
            let sx = u >> 2;
            let weight = ((u & 3) * 64 + 32) as u32;
            dst[i] = crate::lerp_pixel(source[sx], source[sx + 1], weight);
            x += 1;
            i += 1;
        }
        // Main loop: 4 output pixels per adjacent source pair (a, b),
        // using pure shifts and adds for weights (1, 3, 5, 7) / 8.
        let full_quads = ((mid_end - x) / 4) as usize;
        if full_quads > 0 {
            let sx0 = ((x - 2) >> 2) as usize;
            let out_quads = &mut dst[i..i + full_quads * 4];
            let src_slice = &source[sx0..sx0 + full_quads + 1];
            for (quad, pair) in out_quads.chunks_exact_mut(4).zip(src_slice.windows(2)) {
                let (a, b) = (pair[0], pair[1]);
                let (a_rb, b_rb) = (a & LANES, b & LANES);
                let (a_ag, b_ag) = ((a >> 8) & LANES, (b >> 8) & LANES);
                let p0_rb = (((a_rb << 3) - a_rb + b_rb + 0x0004_0004) >> 3) & LANES;
                let p0_ag = (((a_ag << 3) - a_ag + b_ag + 0x0004_0004) >> 3) & LANES;
                let p1_rb = (((a_rb << 2) + a_rb + (b_rb << 1) + b_rb + 0x0004_0004) >> 3) & LANES;
                let p1_ag = (((a_ag << 2) + a_ag + (b_ag << 1) + b_ag + 0x0004_0004) >> 3) & LANES;
                let p2_rb = (((a_rb << 1) + a_rb + (b_rb << 2) + b_rb + 0x0004_0004) >> 3) & LANES;
                let p2_ag = (((a_ag << 1) + a_ag + (b_ag << 2) + b_ag + 0x0004_0004) >> 3) & LANES;
                let p3_rb = ((a_rb + (b_rb << 3) - b_rb + 0x0004_0004) >> 3) & LANES;
                let p3_ag = ((a_ag + (b_ag << 3) - b_ag + 0x0004_0004) >> 3) & LANES;
                quad[0] = p0_rb | (p0_ag << 8);
                quad[1] = p1_rb | (p1_ag << 8);
                quad[2] = p2_rb | (p2_ag << 8);
                quad[3] = p3_rb | (p3_ag << 8);
            }
            x += (full_quads * 4) as i32;
            i += full_quads * 4;
        }
        // Trailing phase pixels.
        while x < mid_end {
            let u = (x - 2) as usize;
            let sx = u >> 2;
            let weight = ((u & 3) * 64 + 32) as u32;
            dst[i] = crate::lerp_pixel(source[sx], source[sx + 1], weight);
            x += 1;
            i += 1;
        }
    }

    if i < n {
        dst[i..].fill(source[last_src]);
    }
}

#[inline]
fn tap(position: i32, factor: u32, length: u32) -> Tap {
    // (p + 0.5) / f - 0.5 in 1/256 units is (256p + 128) / f - 128; the
    // division is exact for the factors used (2 and 4).
    let maximum = (length as i32 - 1) << 8;
    let fixed = ((position * 256 + 128) / factor as i32 - 128).clamp(0, maximum) as u32;
    let first = fixed >> 8;
    Tap {
        first,
        second: (first + 1).min(length - 1),
        weight: fixed & 255,
    }
}

/// A region's frosted blur, kept at its reduced scale (already saturated for glass).
pub(crate) struct SmallBlur {
    pub(crate) pixels: Vec<u32>,
    /// The reduced-scale pixels before blurring. While they stay the same so
    /// does the blur, and damage can be re-blurred locally.
    pub(crate) source: Vec<u32>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) factor: u32,
    pub(crate) tag: u32,
    pub(crate) last_used: u64,
}

impl SmallBlur {
    pub(crate) fn is_glass(&self) -> bool {
        self.tag == GLASS_TAG
    }

    fn image(&self) -> SmallImage<'_> {
        SmallImage {
            pixels: &self.pixels,
            width: self.width,
            height: self.height,
        }
    }

    /// Fills `columns` with the horizontal taps of `width` columns of the
    /// region, starting at column `x0`.
    pub(crate) fn column_taps(&self, x0: i32, width: u32, columns: &mut Vec<Tap>) {
        let image = self.image();
        columns.clear();
        columns.extend((x0..x0 + width as i32).map(|x| image.tap_x(x, self.factor)));
    }

    /// Writes the full-size upsampled blur into `rect` of `pixels`.
    pub(crate) fn upsample_into(
        &self,
        pixels: &mut [u32],
        stride: u32,
        rect: Rect,
        columns: &mut Vec<Tap>,
        lines: &mut RowLines,
    ) {
        let x_mode = if self.factor == 4 {
            RowX::Factor4 {
                x0: 0,
                width: rect.width,
            }
        } else {
            self.column_taps(0, rect.width, columns);
            RowX::Taps(columns)
        };
        lines.reset(None);
        for y in 0..rect.height as i32 {
            let row = tap(y, self.factor, self.height);
            let (upper, lower) = lines.pair(self.image(), x_mode, row);
            let start = (rect.y + y) as usize * stride as usize + rect.x as usize;
            crate::lerp_row(
                &mut pixels[start..start + rect.width as usize],
                upper,
                lower,
                row.weight,
            );
        }
    }
}

/// The reduced-scale block size and the box-pass half-width of a blur of
/// `radius`. Three box passes of half-width r approximate a Gaussian; r =
/// radius / factor / 2 keeps the visual radius near the configured one, up to
/// [`MAX_BOX_RADIUS`].
fn blur_scale(radius: u32) -> (u32, usize) {
    let factor = if radius >= 8 { 4 } else { 2 };
    (
        factor,
        (radius / factor / 2).clamp(1, MAX_BOX_RADIUS) as usize,
    )
}

/// See [`BlurCache::live_grid`]. A changed block moves the blurred image
/// by up to three box half-widths, and the bilinear upsampling reads one
/// more reduced pixel on each side.
pub(crate) fn live_grid(radius: u32) -> (u32, u32) {
    let (factor, box_radius) = blur_scale(radius);
    (factor, (3 * box_radius as u32 + 2) * factor)
}

impl BlurCache {
    /// Makes sure the cache holds the current blur of `rect` in `pixels`
    /// and returns its key. A held blur is still valid while the reduced
    /// pixels it was made from are the same.
    pub(crate) fn blurred(
        &mut self,
        pixels: &[u32],
        stride: u32,
        rect: Rect,
        radius: u32,
        tag: u32,
    ) -> (i32, i32, u32, u32, u32) {
        let key = (rect.x, rect.y, rect.width, rect.height, radius);
        let tick = self.tick;
        self.tick += 1;
        let (factor, box_radius) = blur_scale(radius);
        downsample_region(pixels, stride, rect, factor, &mut self.window);
        if let Some(entry) = self.entries.get_mut(&key)
            && entry.tag == tag
            && entry.source == self.window
        {
            entry.last_used = tick;
            self.hits += 1;
            return key;
        }
        if self.entries.len() >= HARD_BLUR_CACHE_ENTRIES && !self.entries.contains_key(&key) {
            // Never evict a region already used this frame: its caller may
            // have grown damage only around changes, relying on it.
            let frame_start = self.frame_start;
            self.entries
                .retain(|_, entry| entry.last_used >= frame_start);
            if self.entries.len() >= HARD_BLUR_CACHE_ENTRIES {
                self.entries.clear();
            }
        }
        let width = rect.width.div_ceil(factor);
        let height = rect.height.div_ceil(factor);
        let entry = self.entries.entry(key).or_insert_with(|| SmallBlur {
            pixels: Vec::new(),
            source: Vec::new(),
            width,
            height,
            factor,
            tag,
            last_used: tick,
        });
        entry.tag = tag;
        entry.last_used = tick;
        entry.source.clone_from(&self.window);
        entry.pixels.clone_from(&self.window);
        box_blur(
            &mut entry.pixels,
            &mut self.scratch,
            width as usize,
            height as usize,
            box_radius,
        );
        if tag == GLASS_TAG {
            saturate(&mut entry.pixels, DEFAULT_SATURATION);
        }
        key
    }

    /// Updates the held glass blur of `rect` where `area` (inside it) was
    /// redrawn: re-downsamples the blocks wholly inside `area`, then
    /// re-blurs the reduced pixels `area` samples from a window padded by
    /// three box half-widths, so the result matches a whole recompute.
    pub(crate) fn partial_update(
        &mut self,
        pixels: &[u32],
        stride: u32,
        rect: Rect,
        area: Rect,
        radius: u32,
    ) -> (i32, i32, u32, u32, u32) {
        let key = (rect.x, rect.y, rect.width, rect.height, radius);
        let tick = self.tick;
        self.tick += 1;
        self.partial_updates += 1;
        let (_, box_radius) = blur_scale(radius);
        let pad = 3 * box_radius as u32;
        let BlurCache {
            entries,
            scratch,
            window,
            ..
        } = self;
        let entry = entries.get_mut(&key).expect("holds_glass checked");
        let (factor, sw, sh) = (entry.factor, entry.width, entry.height);
        // `area` relative to the region, and the blocks wholly inside it (an
        // edge block counts whole when `area` reaches the region's edge).
        let (ax0, ay0) = ((area.x - rect.x) as u32, (area.y - rect.y) as u32);
        let (ax1, ay1) = (ax0 + area.width, ay0 + area.height);
        let blocks = |start: u32, end: u32, length: u32| {
            let first = start.div_ceil(factor);
            let last = if end == length {
                length.div_ceil(factor)
            } else {
                end / factor
            };
            (first, last.max(first))
        };
        downsample_blocks(
            pixels,
            stride,
            rect,
            factor,
            blocks(ax0, ax1, rect.width),
            blocks(ay0, ay1, rect.height),
            &mut entry.source,
            sw,
        );
        // Reduced pixels the upsampling of `area` reads, and the window
        // whose box passes give them exactly.
        let (wx0, wx1) = (
            tap(ax0 as i32, factor, sw).first,
            tap(ax1 as i32 - 1, factor, sw).second + 1,
        );
        let (wy0, wy1) = (
            tap(ay0 as i32, factor, sh).first,
            tap(ay1 as i32 - 1, factor, sh).second + 1,
        );
        let (sx0, sx1) = (wx0.saturating_sub(pad), (wx1 + pad).min(sw));
        let (sy0, sy1) = (wy0.saturating_sub(pad), (wy1 + pad).min(sh));
        let window_width = (sx1 - sx0) as usize;
        window.clear();
        for y in sy0..sy1 {
            let start = (y * sw + sx0) as usize;
            window.extend_from_slice(&entry.source[start..start + window_width]);
        }
        box_blur(
            window,
            scratch,
            window_width,
            (sy1 - sy0) as usize,
            box_radius,
        );
        let span = (wx1 - wx0) as usize;
        for y in wy0..wy1 {
            let from = (y - sy0) as usize * window_width + (wx0 - sx0) as usize;
            let to = (y * sw + wx0) as usize;
            let dst = &mut entry.pixels[to..to + span];
            dst.copy_from_slice(&window[from..from + span]);
            saturate(dst, DEFAULT_SATURATION);
        }
        entry.last_used = tick;
        key
    }
}

/// A [`GlassMask`] with its per-shape work done once, outside pixel loops.
enum PreparedMask<'a> {
    Rounded { rect: Rect, top: u32, bottom: u32 },
    Corners(crate::CornerMask),
    Alpha { rect: Rect, alpha: &'a [u32] },
}

impl<'a> PreparedMask<'a> {
    fn new(rect: Rect, mask: GlassMask<'a>) -> Self {
        match mask {
            GlassMask::Rounded { top, bottom } => Self::Rounded { rect, top, bottom },
            GlassMask::Corners(radii) => Self::Corners(crate::CornerMask::new(rect, radii)),
            GlassMask::Alpha(alpha) => Self::Alpha { rect, alpha },
        }
    }

    /// Writes `blurred` into row `y` of the region (`line`, starting at
    /// column `left`) inside the mask: `full` is the row's [`Self::full_span`],
    /// replaced wholesale by `fill(pixels, first_index)`; the columns either
    /// side are mixed by coverage pixel by pixel.
    #[inline(always)]
    fn compose_row(
        &self,
        line: &mut [u32],
        left: i32,
        y: i32,
        full: (i32, i32),
        blurred: impl Fn(usize) -> u32,
        mut fill: impl FnMut(&mut [u32], usize),
    ) {
        if let Self::Alpha { rect, alpha } = *self {
            // Classify 8-pixel chunks: fully below threshold skips all work,
            // fully at saturation writes `blurred` directly via `fill`, and
            // only anti-aliased edge chunks run `mix`.
            const CHUNK: usize = 8;
            const FULL_ALPHA: u32 = ALPHA_MASK_THRESHOLD + 64;
            let start = (y - rect.y) as usize * rect.width as usize + (left - rect.x) as usize;
            let alpha = &alpha[start..start + line.len()];
            let mut line_chunks = line.chunks_exact_mut(CHUNK);
            let mut alpha_chunks = alpha.chunks_exact(CHUNK);
            let mut base = 0usize;
            for (line_chunk, alpha_chunk) in (&mut line_chunks).zip(&mut alpha_chunks) {
                let (max_a, min_a) =
                    alpha_chunk
                        .iter()
                        .fold((0u32, 255u32), |(max_a, min_a), &p| {
                            let a = p >> 24;
                            (max_a.max(a), min_a.min(a))
                        });
                if max_a <= ALPHA_MASK_THRESHOLD {
                    base += CHUNK;
                    continue;
                }
                if min_a >= FULL_ALPHA {
                    fill(line_chunk, base);
                    base += CHUNK;
                    continue;
                }
                for (offset, (pixel, &a)) in line_chunk.iter_mut().zip(alpha_chunk).enumerate() {
                    *pixel = mix(*pixel, blurred(base + offset), alpha_coverage(a));
                }
                base += CHUNK;
            }
            for (offset, (pixel, &a)) in line_chunks
                .into_remainder()
                .iter_mut()
                .zip(alpha_chunks.remainder())
                .enumerate()
            {
                *pixel = mix(*pixel, blurred(base + offset), alpha_coverage(a));
            }
            return;
        }
        let right = left + line.len() as i32;
        let full_start = full.0.clamp(left, right);
        let full_end = full.1.clamp(full_start, right);
        let (before, rest) = line.split_at_mut((full_start - left) as usize);
        let (inside, after) = rest.split_at_mut((full_end - full_start) as usize);
        let edge = |pixels: &mut [u32], first: i32| {
            for (pixel, x) in pixels.iter_mut().zip(first..) {
                let coverage = self.coverage(x, y);
                if coverage == 0 {
                    continue;
                }
                let color = blurred((x - left) as usize);
                *pixel = if coverage == 255 {
                    color
                } else {
                    mix(*pixel, color, coverage)
                };
            }
        };
        edge(before, left);
        if !inside.is_empty() {
            fill(inside, (full_start - left) as usize);
        }
        edge(after, full_end);
    }

    /// The columns `[start, end)` of row `y` where coverage is certainly
    /// 255, so pixel loops can skip `coverage` there. Empty when unknown.
    #[inline]
    fn full_span(&self, y: i32) -> (i32, i32) {
        match *self {
            Self::Rounded { rect, top, bottom } => {
                let radius = if i64::from(y) < i64::from(rect.y) + i64::from(rect.height / 2) {
                    top
                } else {
                    bottom
                };
                let r = radius.min(rect.width / 2).min(rect.height / 2) as i32;
                crate::full_span(rect, [r; 4], y)
            }
            Self::Corners(ref mask) => mask.full_span(y),
            Self::Alpha { .. } => (0, 0),
        }
    }

    #[inline]
    fn coverage(&self, x: i32, y: i32) -> u8 {
        match *self {
            Self::Rounded { rect, top, bottom } => {
                let radius = if i64::from(y) < i64::from(rect.y) + i64::from(rect.height / 2) {
                    top
                } else {
                    bottom
                };
                rounded_coverage(rect, radius, x, y)
            }
            Self::Corners(ref mask) => mask.coverage(x, y),
            Self::Alpha { rect, alpha } => {
                let index = (y - rect.y) as usize * rect.width as usize + (x - rect.x) as usize;
                alpha_coverage(alpha[index])
            }
        }
    }
}

/// Backdrop coverage of an alpha-masked surface pixel: none up to the glass
/// threshold, then fading in over the next 64 alpha steps.
#[inline]
fn alpha_coverage(pixel: u32) -> u8 {
    ((pixel >> 24).saturating_sub(ALPHA_MASK_THRESHOLD) * 4).min(255) as u8
}

/// The fixed-point form of a saturation `factor` used by [`saturate_pixel`].
fn saturation_scale(factor: f32) -> i32 {
    (factor * 256.0) as i32
}

/// Fixed-point scale for [`DEFAULT_SATURATION`] (`(1.7 * 256.0) as i32`).
const DEFAULT_SATURATION_SCALE: i32 = 435;

/// Scales chroma around luma by `scale / 256`; 256 is identity.
#[inline]
fn saturate_pixel(pixel: u32, scale: i32) -> u32 {
    if scale == DEFAULT_SATURATION_SCALE {
        return saturate_pixel_default(pixel);
    }
    let a = pixel >> 24;
    let r = ((pixel >> 16) & 255) as i32;
    let g = ((pixel >> 8) & 255) as i32;
    let b = (pixel & 255) as i32;
    let luma = (r * 77 + g * 150 + b * 29) >> 8;
    let adjust =
        |channel: i32| (luma + (((channel - luma) * scale) >> 8)).clamp(0, a as i32) as u32;
    (a << 24) | (adjust(r) << 16) | (adjust(g) << 8) | adjust(b)
}

/// Exact [`saturate_pixel`] for `DEFAULT_SATURATION_SCALE == 435`:
/// `435 = 512 - 77`, so `luma + (((c - luma) * 435) >> 8)` equals
/// `(c << 1) - luma + (((luma - c) * 77) >> 8)`. Every product stays within
/// `±19_635` (`i16`), avoiding 32-bit multiplies so SSE2 vectorizes natively
/// with `pmullw`.
#[inline]
fn saturate_pixel_default(pixel: u32) -> u32 {
    let a = (pixel >> 24) as u16;
    let r = ((pixel >> 16) & 255) as u16;
    let g = ((pixel >> 8) & 255) as u16;
    let b = (pixel & 255) as u16;
    let luma = ((r * 77 + g * 150 + b * 29) >> 8) as i16;
    let max = a as i16;
    let adjust = |channel: u16| -> u32 {
        let c = channel as i16;
        let v = (c << 1) - luma + (((luma - c) * 77) >> 8);
        v.clamp(0, max) as u32
    };
    (u32::from(a) << 24) | (adjust(r) << 16) | (adjust(g) << 8) | adjust(b)
}

/// Scales chroma around luma; `factor` 1.0 is identity.
fn saturate(pixels: &mut [u32], factor: f32) {
    let scale = saturation_scale(factor);
    if scale == DEFAULT_SATURATION_SCALE {
        for pixel in pixels {
            *pixel = saturate_pixel_default(*pixel);
        }
    } else {
        for pixel in pixels {
            *pixel = saturate_pixel(*pixel, scale);
        }
    }
}

/// Approximately Gaussian blur with standard deviation near `radius / 2`,
/// at full size (the cached paths keep it small instead).
#[cfg(test)]
pub(crate) fn frosted_blur(source: &[u32], width: u32, height: u32, radius: u32) -> Vec<u32> {
    let rect = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let mut cache = BlurCache::default();
    let key = cache.blurred(source, width, rect, radius, 0);
    let mut output = vec![0; source.len()];
    let (mut columns, mut lines) = (Vec::new(), RowLines::default());
    cache.entries[&key].upsample_into(&mut output, width, rect, &mut columns, &mut lines);
    output
}

/// Box-averages `rect` of `source` (row stride `stride`) by `factor` into
/// `output`, reusing its allocation. Edge blocks average only the pixels
/// that exist.
fn downsample_region(source: &[u32], stride: u32, rect: Rect, factor: u32, output: &mut Vec<u32>) {
    let (out_w, out_h) = (rect.width.div_ceil(factor), rect.height.div_ceil(factor));
    output.clear();
    output.resize(out_w as usize * out_h as usize, 0);
    downsample_blocks(
        source,
        stride,
        rect,
        factor,
        (0, out_w),
        (0, out_h),
        output,
        out_w,
    );
}

/// [`downsample_region`] for the blocks `columns` × `rows` only, written
/// into `output` (`out_w` blocks a row).
#[expect(
    clippy::too_many_arguments,
    reason = "blur upsample hot path passes source/destination dimensions and scratch slices directly"
)]
fn downsample_blocks(
    source: &[u32],
    stride: u32,
    rect: Rect,
    factor: u32,
    columns: (u32, u32),
    rows: (u32, u32),
    output: &mut [u32],
    out_w: u32,
) {
    let (width, height) = (rect.width, rect.height);
    // Channel sums two to a word (`LANES`): a block holds at most 16
    // pixels, so no 16-bit lane overflows.
    debug_assert!(factor <= 4);
    let full = Divider::new(factor * factor);
    for y in rows.0..rows.1 {
        let lines = (y * factor..((y + 1) * factor).min(height)).map(|sy| {
            let start = (rect.y as u32 + sy) as usize * stride as usize + rect.x as usize;
            &source[start..start + width as usize]
        });
        let block_rows = lines.len() as u32;
        let lines = lines.collect::<SmallRows>();
        let mut columns = columns;
        // Whole 4×4 blocks, which nearly all are, go many at a time.
        if factor == 4 && block_rows == 4 {
            let whole = columns.1.min(width / 4).max(columns.0);
            let sources = std::array::from_fn(|row| {
                &lines.rows[row][columns.0 as usize * 4..whole as usize * 4]
            });
            let start = (y * out_w) as usize;
            average_4x4(
                sources,
                &mut output[start + columns.0 as usize..start + whole as usize],
            );
            columns.0 = whole;
        }
        for x in columns.0..columns.1 {
            let (from, to) = (
                (x * factor) as usize,
                ((x + 1) * factor).min(width) as usize,
            );
            let (mut red_blue, mut alpha_green) = (0u32, 0u32);
            for row in lines.iter() {
                for pixel in &row[from..to] {
                    red_blue += pixel & LANES;
                    alpha_green += (pixel >> 8) & LANES;
                }
            }
            let count = block_rows * (to - from) as u32;
            let pixel = if count == 16 {
                // Exact rounded division by 16 in both 16-bit lanes at once.
                ((((alpha_green + 0x0008_0008) >> 4) & LANES) << 8)
                    | (((red_blue + 0x0008_0008) >> 4) & LANES)
            } else {
                let divider = if count == factor * factor {
                    full
                } else {
                    Divider::new(count.max(1))
                };
                divider.pack(alpha_green, red_blue)
            };
            output[(y * out_w + x) as usize] = pixel;
        }
    }
}

/// The rounded averages of the 4×4 blocks of four rows. Adding the rows up
/// first keeps every loop straight, so both vectorize.
fn average_4x4(rows: [&[u32]; 4], output: &mut [u32]) {
    const BLOCKS: usize = 32;
    let [a, b, c, d] = rows.map(|row| row.chunks(BLOCKS * 4));
    for ((((output, a), b), c), d) in output.chunks_mut(BLOCKS).zip(a).zip(b).zip(c).zip(d) {
        let mut red_blue = [0u32; BLOCKS * 4];
        let mut alpha_green = [0u32; BLOCKS * 4];
        let sums = red_blue.iter_mut().zip(&mut alpha_green);
        for ((((sum, &a), &b), &c), &d) in sums.zip(a).zip(b).zip(c).zip(d) {
            *sum.0 = (a & LANES) + (b & LANES) + (c & LANES) + (d & LANES);
            *sum.1 =
                ((a >> 8) & LANES) + ((b >> 8) & LANES) + ((c >> 8) & LANES) + ((d >> 8) & LANES);
        }
        let (red_blue, _) = red_blue.as_chunks::<4>();
        let (alpha_green, _) = alpha_green.as_chunks::<4>();
        for ((output, rb), ag) in output.iter_mut().zip(red_blue).zip(alpha_green) {
            // Exact rounded division by 16 in both 16-bit lanes at once.
            let average = |sums: &[u32; 4]| {
                ((sums[0] + sums[1] + sums[2] + sums[3] + 0x0008_0008) >> 4) & LANES
            };
            *output = average(rb) | average(ag) << 8;
        }
    }
}

/// The source rows of one block row (at most 4), without allocating.
struct SmallRows<'a> {
    rows: [&'a [u32]; 4],
    len: usize,
}

impl<'a> FromIterator<&'a [u32]> for SmallRows<'a> {
    fn from_iter<I: IntoIterator<Item = &'a [u32]>>(iter: I) -> Self {
        let mut rows = SmallRows {
            rows: [&[]; 4],
            len: 0,
        };
        for row in iter {
            rows.rows[rows.len] = row;
            rows.len += 1;
        }
        rows
    }
}

impl<'a> SmallRows<'a> {
    fn iter(&self) -> impl Iterator<Item = &&'a [u32]> {
        self.rows[..self.len].iter()
    }
}

fn downsample(
    source: &[u32],
    width: u32,
    height: u32,
    factor: u32,
    out_w: u32,
    out_h: u32,
) -> Vec<u32> {
    debug_assert_eq!(
        (out_w, out_h),
        (width.div_ceil(factor), height.div_ceil(factor))
    );
    let mut output = Vec::new();
    let rect = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    downsample_region(source, width, rect, factor, &mut output);
    output
}

/// The widest box half-width: its window's channel sums fit 16-bit lanes
/// and [`Divider`] divides them exactly.
const MAX_BOX_RADIUS: u32 = 64;

/// Rows blurred along x together, one to a vector lane.
const BATCH: usize = 8;

/// Red/blue and alpha/green channel sums, two to a word ([`LANES`]). A sum
/// only ever loses a pixel it gained, so no lane borrows from the other.
#[inline(always)]
fn slide(red_blue: &mut u32, alpha_green: &mut u32, entering: u32, leaving: u32) {
    *red_blue = *red_blue + (entering & LANES) - (leaving & LANES);
    *alpha_green = *alpha_green + ((entering >> 8) & LANES) - ((leaving >> 8) & LANES);
}

/// Three box passes along x, then three along y, over `pixels` in place,
/// with clamped edges. A pass costs the same at any radius.
///
/// A running sum along a row depends on the pixel before, which no vector
/// unit helps with, so rows are turned on their side [`BATCH`] at a time:
/// each step then moves that many independent sums. All three passes happen
/// on the turned rows, which stay in the first-level cache.
fn box_blur(
    pixels: &mut [u32],
    scratch: &mut Vec<u32>,
    width: usize,
    height: usize,
    radius: usize,
) {
    if width == 0 || height == 0 {
        return;
    }
    let divider = Divider::new((radius * 2 + 1) as u32);
    scratch.clear();
    scratch.resize(pixels.len(), 0);
    crate::with_row_scratch(width * BATCH * 2, |turned| {
        let (columns, _) = turned.as_chunks_mut::<BATCH>();
        let (first, second) = columns.split_at_mut(width);
        for (rows, output) in pixels
            .chunks(width * BATCH)
            .zip(scratch.chunks_mut(width * BATCH))
        {
            for (lane, row) in rows.chunks_exact(width).enumerate() {
                for (column, pixel) in first.iter_mut().zip(row) {
                    column[lane] = *pixel;
                }
            }
            box_columns(first, second, radius, divider);
            box_columns(second, first, radius, divider);
            box_columns(first, second, radius, divider);
            for (lane, row) in output.chunks_exact_mut(width).enumerate() {
                for (pixel, column) in row.iter_mut().zip(second.iter()) {
                    *pixel = column[lane];
                }
            }
        }
    });
    box_rows(scratch, pixels, width, radius, divider);
    box_rows(pixels, scratch, width, radius, divider);
    box_rows(scratch, pixels, width, radius, divider);
}

/// One box pass along [`BATCH`] rows turned on their side.
fn box_columns(
    source: &[[u32; BATCH]],
    output: &mut [[u32; BATCH]],
    radius: usize,
    divider: Divider,
) {
    let last = source.len() - 1;
    let (mut red_blue, mut alpha_green) = ([0u32; BATCH], [0u32; BATCH]);
    // The window at position 0: its left half repeats the first pixel.
    let zero = [0; BATCH];
    for position in 0..=radius * 2 {
        let entering = &source[position.saturating_sub(radius).min(last)];
        for lane in 0..BATCH {
            let (rb, ag) = (&mut red_blue[lane], &mut alpha_green[lane]);
            slide(rb, ag, entering[lane], zero[lane]);
        }
    }
    let vector_divider = divider.vector();
    for (position, output) in output.iter_mut().enumerate() {
        let entering = &source[(position + radius + 1).min(last)];
        let leaving = &source[position.saturating_sub(radius)];
        let sums = (&mut red_blue[..], &mut alpha_green[..]);
        let done = vector::box_row(output, sums, entering, leaving, vector_divider);
        for lane in done..BATCH {
            let (rb, ag) = (&mut red_blue[lane], &mut alpha_green[lane]);
            output[lane] = divider.pack(*ag, *rb);
            slide(rb, ag, entering[lane], leaving[lane]);
        }
    }
}

/// One box pass along the columns of an image `width` wide, a whole row of
/// sums at a time so memory is read and written in order.
fn box_rows(source: &[u32], output: &mut [u32], width: usize, radius: usize, divider: Divider) {
    let last = source.len() / width - 1;
    let row = |position: usize| &source[position.min(last) * width..][..width];
    let vector_divider = divider.vector();
    crate::with_row_scratch(width * 2, |sums| {
        let (red_blue, alpha_green) = sums.split_at_mut(width);
        for position in 0..=radius * 2 {
            let sums = red_blue.iter_mut().zip(alpha_green.iter_mut());
            for ((rb, ag), &entering) in sums.zip(row(position.saturating_sub(radius))) {
                slide(rb, ag, entering, 0);
            }
        }
        for (position, output) in output.chunks_exact_mut(width).enumerate() {
            let entering = row(position + radius + 1);
            let leaving = row(position.saturating_sub(radius));
            let sums = (&mut *red_blue, &mut *alpha_green);
            let done = vector::box_row(output, sums, entering, leaving, vector_divider);
            let sums = red_blue[done..].iter_mut().zip(&mut alpha_green[done..]);
            for (((output, (rb, ag)), &entering), &leaving) in output[done..]
                .iter_mut()
                .zip(sums)
                .zip(&entering[done..])
                .zip(&leaving[done..])
            {
                *output = divider.pack(*ag, *rb);
                slide(rb, ag, entering, leaving);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame redrawn only in `BlurCache::live_area` around a change, with
    /// a partial glass update, matches recomposing the whole region.
    #[test]
    fn partial_glass_update_matches_whole_recompose() {
        let (width, height) = (300u32, 220u32);
        let pattern = |seed: u32| -> Vec<u32> {
            (0..width * height)
                .map(|i| {
                    let (x, y) = (i % width, i / width);
                    let v = (x * 7 + y * 13 + seed).wrapping_mul(2_654_435_761);
                    0xff00_0000 | (v >> 8 & 0xff_ffff)
                })
                .collect()
        };
        let region = Rect {
            x: 23,
            y: 17,
            width: 251,
            height: 177,
        };
        let full = Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let changes = [
            Rect {
                x: 140,
                y: 90,
                width: 3,
                height: 2,
            },
            Rect {
                x: 20,
                y: 15,
                width: 10,
                height: 10,
            },
            Rect {
                x: 265,
                y: 185,
                width: 20,
                height: 20,
            },
            Rect {
                x: 60,
                y: 30,
                width: 90,
                height: 4,
            },
        ];
        for radius in [28, 6] {
            for (step, change) in changes.iter().enumerate() {
                let mask = || GlassMask::Rounded { top: 12, bottom: 9 };
                let mut base = pattern(1);
                let mut frame = base.clone();
                let mut cache = BlurCache::default();
                let mut canvas = Canvas::new(&mut frame, width, height);
                canvas.glass_backdrop(region, radius, mask(), &mut cache);
                cache.end_frame(&[full]);
                assert!(cache.holds_glass(region, radius));
                // Change the pixels beneath the glass.
                let changed = pattern(step as u32 + 5);
                for y in change.y..change.y + change.height as i32 {
                    for x in change.x..change.x + change.width as i32 {
                        let i = (y as u32 * width + x as u32) as usize;
                        base[i] = changed[i];
                    }
                }
                let mut expected = base.clone();
                let mut fresh = BlurCache::default();
                Canvas::new(&mut expected, width, height).glass_backdrop(
                    region,
                    radius,
                    mask(),
                    &mut fresh,
                );
                let area = BlurCache::live_area(region, radius, *change).unwrap();
                assert_ne!(area, region, "radius {radius} change {step}");
                // Redraw the damage: the change and the grown glass area.
                for redraw in [*change, area] {
                    for y in redraw.y..redraw.y + redraw.height as i32 {
                        for x in redraw.x..redraw.x + redraw.width as i32 {
                            let i = (y as u32 * width + x as u32) as usize;
                            frame[i] = base[i];
                        }
                    }
                }
                let mut canvas = Canvas::new(&mut frame, width, height);
                canvas.set_clip(area);
                canvas.glass_backdrop(region, radius, mask(), &mut cache);
                assert_eq!(cache.partial_updates(), 1);
                assert!(
                    frame == expected,
                    "radius {radius} change {step}: partial update differs"
                );
            }
        }
    }

    #[test]
    fn blur_preserves_flat_color_and_softens_edges() {
        let flat = vec![0xff40_6080; 64 * 32];
        assert!(
            frosted_blur(&flat, 64, 32, 20)
                .iter()
                .all(|p| *p == 0xff40_6080)
        );
        let edge = (0..64 * 32)
            .map(|i| {
                if i % 64 < 32 {
                    0xff00_0000
                } else {
                    0xffff_ffff
                }
            })
            .collect::<Vec<_>>();
        let blurred = frosted_blur(&edge, 64, 32, 16);
        let middle = blurred[16 * 64 + 32] & 255;
        assert!((60..200).contains(&middle), "edge value {middle}");
        assert!(blurred[16 * 64] & 255 < 40);
    }

    #[test]
    fn alpha_mask_limits_the_backdrop_and_caches() {
        let mut pixels = (0..32 * 32)
            .map(|i| {
                if (i / 32) % 2 == 0 {
                    0xff00_0000
                } else {
                    0xffff_ffff
                }
            })
            .collect::<Vec<_>>();
        let original = pixels.clone();
        let mut mask = vec![0x3000_0000u32; 32 * 32];
        mask[..16 * 32].fill(0xc000_0000);
        let mut cache = BlurCache::default();
        let rect = Rect {
            x: 0,
            y: 0,
            width: 32,
            height: 32,
        };
        Canvas::new(&mut pixels, 32, 32).glass_backdrop(
            rect,
            12,
            GlassMask::Alpha(&mask),
            &mut cache,
        );
        assert_eq!(pixels[16 * 32..], original[16 * 32..]);
        assert_ne!(pixels[..16 * 32], original[..16 * 32]);
        let mut again = original.clone();
        Canvas::new(&mut again, 32, 32).glass_backdrop(
            rect,
            12,
            GlassMask::Alpha(&mask),
            &mut cache,
        );
        assert_eq!(cache.hits(), 1);
        assert_eq!(again, pixels);
    }

    #[test]
    fn saturation_keeps_grey_and_spreads_chroma() {
        let mut pixels = vec![0xff80_8080, 0xff80_6040];
        saturate(&mut pixels, 1.5);
        assert_eq!(pixels[0], 0xff80_8080);
        assert!((pixels[1] >> 16) & 255 > 0x80 && pixels[1] & 255 < 0x40);
    }

    #[test]
    fn glass_tint_draws_gradient_rim_edge_shade_and_outside_shadow() {
        let mut pixels = vec![0xff20_4080; 140 * 140];
        let rect = Rect {
            x: 20,
            y: 10,
            width: 100,
            height: 80,
        };
        let colors = GlassColors {
            glass_hi: crate::rgba(0xff_ffff, 184),
            glass: crate::rgba(0xff_ffff, 117),
            rim: crate::rgba(0xff_ffff, 242),
            edge: crate::rgba(0x14_1e3c, 28),
            shade: crate::rgba(0x14_1e3c, 15),
            shadow: Some(crate::rgba(0x18_2040, 96)),
        };
        let mut canvas = Canvas::new(&mut pixels, 140, 140);
        canvas.glass_tint(rect, CornerRadii::uniform(12.0), colors);

        let lum = |argb: u32| ((argb >> 16) & 255) + ((argb >> 8) & 255) + (argb & 255);
        // Top rim inside edge is brighter than row 2, which is brighter than row at >=46%.
        let row_top_rim = pixels[10 * 140 + 70];
        let row_near_top = pixels[12 * 140 + 70];
        let row_46 = pixels[(10 + 38) * 140 + 70];
        let row_80 = pixels[(10 + 70) * 140 + 70];
        let row_bot_shade = pixels[(10 + 79) * 140 + 70];
        assert!(lum(row_top_rim) > lum(row_near_top));
        assert!(lum(row_near_top) > lum(row_46));
        assert_eq!(row_46, row_80);
        assert!(lum(row_bot_shade) < lum(row_80));

        // Floating shadow darkens below the rect, while pixels far outside stay untouched.
        assert!(lum(pixels[94 * 140 + 70]) < lum(0xff20_4080));
        assert_eq!(pixels[0], 0xff20_4080);

        // Clipping keeps all pixels outside the clip rect untouched.
        let mut pixels = vec![0xff30_5070; 80 * 80];
        let rect = Rect {
            x: 10,
            y: 10,
            width: 60,
            height: 40,
        };
        let clip = Rect {
            x: 20,
            y: 15,
            width: 30,
            height: 25,
        };
        let colors = GlassColors {
            glass_hi: crate::rgba(0x3c_4050, 140),
            glass: crate::rgba(0x1c_1e28, 122),
            rim: crate::rgba(0xff_ffff, 56),
            edge: crate::rgba(0xff_ffff, 28),
            shade: crate::rgba(0x00_0000, 64),
            shadow: Some(crate::rgba(0x00_0000, 115)),
        };
        let mut canvas = Canvas::new(&mut pixels, 80, 80);
        canvas.set_clip(clip);
        canvas.glass_tint(rect, CornerRadii::uniform(10.0), colors);

        for y in 0..80 {
            for x in 0..80 {
                let inside = (clip.x..clip.x + clip.width as i32).contains(&(x as i32))
                    && (clip.y..clip.y + clip.height as i32).contains(&(y as i32));
                if !inside {
                    assert_eq!(pixels[y * 80 + x], 0xff30_5070);
                }
            }
        }
    }

    #[test]
    fn glass_cache_builds_quarter_scale_measures_luma_and_clips_to_damage() {
        let width = 128u32;
        let height = 64u32;
        let mut wallpaper = vec![0u32; width as usize * height as usize];
        for y in 0..height {
            for x in 0..width {
                // Bright top half, dark bottom half.
                wallpaper[(y * width + x) as usize] = if y < height / 2 {
                    0xfff0_f4fa
                } else {
                    0xff10_1420
                };
            }
        }
        let mut cache = GlassCache::default();
        cache.rebuild(&wallpaper, width, height, 28, 1);
        assert!(cache.is_valid());
        assert_eq!(cache.rebuilds(), 1);
        // ¼ scale => 1/16 of wallpaper bytes.
        assert_eq!(
            cache.byte_len(),
            (width as usize / 4) * (height as usize / 4) * 4
        );
        assert!((0.40..0.60).contains(&cache.overall_luma()));
        let top_luma = cache.mean_luma(Rect {
            x: 0,
            y: 0,
            width,
            height: 16,
        });
        let bottom_luma = cache.mean_luma(Rect {
            x: 0,
            y: 48,
            width,
            height: 16,
        });
        assert!(top_luma > 0.75, "top_luma={top_luma}");
        assert!(bottom_luma < 0.25, "bottom_luma={bottom_luma}");

        let mut frame = vec![0xff00_0000; width as usize * height as usize];
        let mut canvas = Canvas::new(&mut frame, width, height);
        let clip = Rect {
            x: 10,
            y: 4,
            width: 24,
            height: 16,
        };
        canvas.set_clip(clip);
        canvas.glass_backdrop_from_cache(
            Rect {
                x: 0,
                y: 0,
                width: 64,
                height: 32,
            },
            GlassMask::Corners(CornerRadii::uniform(4.0)),
            &mut cache,
        );
        assert_eq!(cache.hits(), 1);
        assert_eq!(frame[0], 0xff00_0000);
        assert_ne!(frame[10 * width as usize + 20], 0xff00_0000);
    }

    #[test]
    fn glass_region_wire_encoding_validates_bounds_and_kind() {
        let regions = vec![
            GlassRegion {
                rect: Rect {
                    x: -4,
                    y: 12,
                    width: 220,
                    height: 500,
                },
                radius: 12,
                kind: GlassKind::Sidebar,
            },
            GlassRegion {
                rect: Rect {
                    x: 220,
                    y: 0,
                    width: 660,
                    height: 620,
                },
                radius: 0,
                kind: GlassKind::Page,
            },
        ];
        let encoded = GlassRegion::encode_slice(&regions);
        assert_eq!(encoded.len(), 2 * GlassRegion::WIRE_SIZE);
        assert_eq!(GlassRegion::decode_slice(&encoded), Some(regions));
        assert!(GlassRegion::decode_slice(&[0u8; 23]).is_none());
        let mut bad_kind = encoded.clone();
        bad_kind[20..24].copy_from_slice(&99u32.to_ne_bytes());
        assert!(GlassRegion::decode_slice(&bad_kind).is_none());
        let too_many = vec![0u8; (MAX_GLASS_REGIONS + 1) * GlassRegion::WIRE_SIZE];
        assert!(GlassRegion::decode_slice(&too_many).is_none());
    }

    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as u32
        }

        fn image(&mut self, length: usize) -> Vec<u32> {
            (0..length)
                .map(|_| {
                    let alpha = if self.next().is_multiple_of(3) {
                        255
                    } else {
                        self.next() % 256
                    };
                    let channel = |random: &mut Self| random.next() % 256 * alpha / 255;
                    (alpha << 24) | (channel(self) << 16) | (channel(self) << 8) | channel(self)
                })
                .collect()
        }
    }

    /// The per-channel loops the lane arithmetic replaced.
    fn reference_downsample(source: &[u32], stride: u32, rect: Rect, factor: u32) -> Vec<u32> {
        let (width, height) = (rect.width, rect.height);
        let mut output = Vec::new();
        for y in 0..height.div_ceil(factor) {
            for x in 0..width.div_ceil(factor) {
                let mut sums = [0u32; 4];
                let mut count = 0;
                for sy in y * factor..((y + 1) * factor).min(height) {
                    let row = (rect.y as u32 + sy) as usize * stride as usize + rect.x as usize;
                    for sx in x * factor..((x + 1) * factor).min(width) {
                        let pixel = source[row + sx as usize];
                        for (sum, shift) in sums.iter_mut().zip([24, 16, 8, 0]) {
                            *sum += (pixel >> shift) & 255;
                        }
                        count += 1;
                    }
                }
                output.push(reference_pack(sums, count));
            }
        }
        output
    }

    fn reference_pack(sums: [u32; 4], count: u32) -> u32 {
        let average = |value: u32| (value + count / 2) / count;
        (average(sums[0]) << 24)
            | (average(sums[1]) << 16)
            | (average(sums[2]) << 8)
            | average(sums[3])
    }

    fn reference_box_pass(
        source: &[u32],
        output: &mut [u32],
        width: usize,
        height: usize,
        radius: usize,
        horizontal: bool,
    ) {
        let (lines, length) = if horizontal {
            (height, width)
        } else {
            (width, height)
        };
        let index = |line: usize, position: usize| {
            if horizontal {
                line * width + position
            } else {
                position * width + line
            }
        };
        let window = (radius * 2 + 1) as u32;
        for line in 0..lines {
            let sample = |position: isize| {
                source[index(line, position.clamp(0, length as isize - 1) as usize)]
            };
            for position in 0..length {
                let mut sums = [0u32; 4];
                for offset in -(radius as isize)..=radius as isize {
                    let pixel = sample(position as isize + offset);
                    for (sum, shift) in sums.iter_mut().zip([24, 16, 8, 0]) {
                        *sum += (pixel >> shift) & 255;
                    }
                }
                output[index(line, position)] = reference_pack(sums, window);
            }
        }
    }

    #[test]
    fn lane_downsample_and_box_blur_match_per_channel_sums() {
        let mut random = Lcg(3);
        for _ in 0..40 {
            let (stride, rows) = (1 + random.next() % 70, 1 + random.next() % 50);
            let source = random.image((stride * rows) as usize);
            let rect = Rect {
                x: (random.next() % stride) as i32,
                y: (random.next() % rows) as i32,
                width: 0,
                height: 0,
            };
            let rect = Rect {
                width: 1 + random.next() % (stride - rect.x as u32),
                height: 1 + random.next() % (rows - rect.y as u32),
                ..rect
            };
            for factor in [1, 2, 4] {
                let mut fast = Vec::new();
                downsample_region(&source, stride, rect, factor, &mut fast);
                assert_eq!(fast, reference_downsample(&source, stride, rect, factor));
            }
            let (width, height) = (stride as usize, rows as usize);
            for radius in [1, 3, 16, 64] {
                let (mut fast, mut scratch) = (source.clone(), Vec::new());
                box_blur(&mut fast, &mut scratch, width, height, radius);
                let (mut expected, mut next) = (source.clone(), source.clone());
                for horizontal in [true, true, true, false, false, false] {
                    reference_box_pass(&expected, &mut next, width, height, radius, horizontal);
                    std::mem::swap(&mut expected, &mut next);
                }
                assert_eq!(fast, expected, "radius {radius}");
            }
        }
    }

    /// `shaders/glass.frag`'s contrast clamp as it is written there.
    fn reference_clamp(pixel: u32, side: crate::Side) -> [f32; 3] {
        let [r, g, b] = [16, 8, 0].map(|shift| ((pixel >> shift) & 255) as f32 / 255.0);
        let luma = (77.0 * r + 150.0 * g + 29.0 * b) / 256.0;
        let (t, frost) = match side {
            crate::Side::Bright => (
                ((0.78 - luma) / 0.78).clamp(0.0, 1.0) * 0.80,
                [0.95, 0.96, 0.98],
            ),
            crate::Side::Dim => (
                ((luma - 0.18) / 0.82).clamp(0.0, 1.0) * 0.85,
                [0.10, 0.11, 0.14],
            ),
        };
        let mix = |channel: f32, frost: f32| (channel * (1.0 - t) + frost * t) * 255.0;
        [mix(r, frost[0]), mix(g, frost[1]), mix(b, frost[2])]
    }

    fn assert_near(actual: u32, expected: [f32; 3], tolerance: f32) {
        for (shift, expected) in [16, 8, 0].into_iter().zip(expected) {
            let channel = ((actual >> shift) & 255) as f32;
            assert!(
                (channel - expected).abs() <= tolerance,
                "{actual:08x} is not near {expected}"
            );
        }
    }

    #[test]
    fn contrast_clamp_matches_the_shader() {
        for side in [crate::Side::Bright, crate::Side::Dim] {
            let steps = || (0..=255u32).step_by(5);
            for r in steps() {
                for g in steps() {
                    let row: Vec<u32> = steps()
                        .map(|b| 0xff00_0000 | r << 16 | g << 8 | b)
                        .collect();
                    let mut clamped = vec![0; row.len()];
                    ContrastClamp::for_side(side).row(&mut clamped, &row);
                    for (&clamped, &pixel) in clamped.iter().zip(&row) {
                        assert_eq!(clamped >> 24, 255);
                        assert_near(clamped, reference_clamp(pixel, side), 0.55);
                    }
                }
            }
        }
    }

    /// Clamping the reduced rows shows what clamping every shown pixel does,
    /// also across the brightness where the clamp sets in.
    #[test]
    fn clamping_before_upsampling_looks_the_same() {
        let (width, height) = (320u32, 200u32);
        let wallpaper: Vec<u32> = (0..width * height)
            .map(|i| {
                let (x, y) = (i % width, i / width);
                let wave =
                    |period: f32, at: u32| ((at as f32 / period).sin() * 127.0 + 128.0) as u32;
                0xff00_0000 | wave(19.0, x) << 16 | wave(23.0, x + y) << 8 | wave(29.0, y)
            })
            .collect();
        let mut cache = GlassCache::default();
        cache.rebuild(&wallpaper, width, height, 28, 1);
        let rect = Rect {
            x: 3,
            y: 5,
            width: 301,
            height: 187,
        };
        let draw = |side, cache: &mut GlassCache| {
            let mut pixels = vec![0; wallpaper.len()];
            let mut canvas = Canvas::new(&mut pixels, width, height);
            canvas.set_glass_side(side);
            canvas.glass_backdrop_from_cache(rect, GlassMask::Rounded { top: 0, bottom: 0 }, cache);
            drop(canvas);
            pixels
        };
        let plain = draw(None, &mut cache);
        for side in [crate::Side::Bright, crate::Side::Dim] {
            for (&clamped, &plain) in draw(Some(side), &mut cache).iter().zip(&plain) {
                if plain != 0 {
                    assert_near(clamped, reference_clamp(plain, side), 3.0);
                }
            }
        }
    }

    /// Glass composited pixel by pixel, as before rows were split into
    /// coverage spans.
    fn reference_glass_from_cache(
        pixels: &mut [u32],
        width: u32,
        clip: Rect,
        rect: Rect,
        mask: GlassMask<'_>,
        cache: &GlassCache,
    ) {
        let Some(target) = rect.intersect(clip) else {
            return;
        };
        let mask = PreparedMask::new(rect, mask);
        let small = SmallImage {
            pixels: &cache.small_pixels,
            width: cache.small_width,
            height: cache.small_height,
        };
        let columns: Vec<Tap> = (target.x..target.x + target.width as i32)
            .map(|x| small.tap_x(x, 4))
            .collect();
        let mut lines = RowLines::default();
        for y in target.y..target.y + target.height as i32 {
            let row = tap(y, 4, small.height);
            let (upper, lower) = lines.pair(small, RowX::Taps(&columns), row);
            for ((above, below), x) in upper.iter().zip(lower).zip(target.x..) {
                let coverage = mask.coverage(x, y);
                if coverage == 0 {
                    continue;
                }
                let blurred = crate::lerp_pixel(*above, *below, row.weight);
                let pixel = &mut pixels[y as usize * width as usize + x as usize];
                *pixel = if coverage == 255 {
                    blurred
                } else {
                    mix(*pixel, blurred, coverage)
                };
            }
        }
    }

    #[test]
    fn glass_spans_match_per_pixel_coverage() {
        let mut random = Lcg(9);
        let (width, height) = (120u32, 90u32);
        let wallpaper: Vec<u32> = random
            .image((width * height) as usize)
            .iter()
            .map(|p| p | 0xff00_0000)
            .collect();
        let mut cache = GlassCache::default();
        cache.rebuild(&wallpaper, width, height, 20, 1);
        assert!(cache.is_valid());
        for _ in 0..120 {
            let rect = Rect {
                x: (random.next() % 100) as i32 - 10,
                y: (random.next() % 80) as i32 - 10,
                width: 1 + random.next() % 90,
                height: 1 + random.next() % 70,
            };
            let clip = Rect {
                x: (random.next() % 60) as i32,
                y: (random.next() % 50) as i32,
                width: 1 + random.next() % 120,
                height: 1 + random.next() % 90,
            };
            let alpha = random.image((rect.width * rect.height) as usize);
            let mut radius = || (random.next() % 40) as f32 / 2.0;
            let radii = CornerRadii::new(radius(), radius(), radius(), radius());
            let masks = [
                GlassMask::Corners(radii),
                GlassMask::Rounded {
                    top: random.next() % 20,
                    bottom: random.next() % 20,
                },
                GlassMask::Alpha(&alpha),
            ];
            for mask in masks {
                let background = random.image((width * height) as usize);
                let mut fast = background.clone();
                let mut canvas = Canvas::new(&mut fast, width, height);
                canvas.set_clip(clip);
                canvas.glass_backdrop_from_cache(rect, mask, &mut cache);
                let mut expected = background;
                let clip = clip
                    .intersect(Rect {
                        x: 0,
                        y: 0,
                        width,
                        height,
                    })
                    .unwrap();
                reference_glass_from_cache(&mut expected, width, clip, rect, mask, &cache);
                assert!(fast == expected, "{rect:?} {clip:?}");
            }
        }
    }

    #[test]
    fn fast_saturation_lerp_and_4x_upsample_match_references() {
        let mut random = Lcg(42);
        // Check default saturation fast path against the i32 reference.
        let ref_sat = |pixel: u32, scale: i32| -> u32 {
            let a = pixel >> 24;
            let r = ((pixel >> 16) & 255) as i32;
            let g = ((pixel >> 8) & 255) as i32;
            let b = (pixel & 255) as i32;
            let luma = (r * 77 + g * 150 + b * 29) >> 8;
            let adjust =
                |channel: i32| (luma + (((channel - luma) * scale) >> 8)).clamp(0, a as i32) as u32;
            (a << 24) | (adjust(r) << 16) | (adjust(g) << 8) | adjust(b)
        };
        assert_eq!(
            saturation_scale(DEFAULT_SATURATION),
            DEFAULT_SATURATION_SCALE
        );
        for _ in 0..200_000 {
            let pixel = random.next();
            assert_eq!(
                saturate_pixel_default(pixel),
                ref_sat(pixel, DEFAULT_SATURATION_SCALE),
                "saturate {pixel:08x}"
            );
        }

        // Check shift-only lerp_row against lerp_pixel for all weights.
        let a = random.image(137);
        let b = random.image(137);
        let mut fast = vec![0u32; 137];
        for f in [0u32, 32, 64, 96, 128, 160, 192, 224, 17, 255] {
            crate::lerp_row(&mut fast, &a, &b, f);
            let expected: Vec<u32> = a
                .iter()
                .zip(&b)
                .map(|(&pa, &pb)| crate::lerp_pixel(pa, pb, f))
                .collect();
            assert_eq!(fast, expected, "lerp_row weight {f}");
        }

        // Check upsample_row_4x against tap() + lerp_pixel across alignments and widths.
        for small_w in [1u32, 2, 3, 5, 17, 64] {
            let src = random.image(small_w as usize);
            let small = SmallImage {
                pixels: &src,
                width: small_w,
                height: 1,
            };
            for x0 in [
                0i32,
                1,
                2,
                3,
                4,
                5,
                10,
                (small_w as i32 * 4).saturating_sub(3),
            ] {
                for width in [0u32, 1, 2, 3, 4, 5, 13, small_w * 4 + 3] {
                    let mut fast = vec![0u32; width as usize];
                    upsample_row_4x(&mut fast, &src, x0);
                    let expected: Vec<u32> = (x0..x0 + width as i32)
                        .map(|x| {
                            let t = small.tap_x(x, 4);
                            crate::lerp_pixel(
                                src[t.first as usize],
                                src[t.second as usize],
                                t.weight,
                            )
                        })
                        .collect();
                    assert_eq!(fast, expected, "small_w={small_w} x0={x0} width={width}");
                }
            }
        }
    }

    #[test]
    fn glass_shimmer_is_subtle_clipped_and_vanishes_at_endpoints() {
        let base = 0xff40_5060;
        let rect = Rect {
            x: 10,
            y: 10,
            width: 100,
            height: 80,
        };
        let radii = CornerRadii::uniform(18.0);

        // Endpoints 0.0 and 1.0 leave the buffer completely untouched.
        for progress in [0.0, 1.0] {
            let mut pixels = vec![base; 120 * 100];
            let mut canvas = Canvas::new(&mut pixels, 120, 100);
            canvas.glass_shimmer(rect, radii, progress, true);
            assert!(
                pixels.iter().all(|&p| p == base),
                "progress={progress} should draw nothing"
            );
        }

        // Mid-sweep (0.5) adds a subtle sheen inside the rounded card, never
        // bleeding outside the corner radius or outside `rect`.
        let mut pixels = vec![base; 120 * 100];
        let mut canvas = Canvas::new(&mut pixels, 120, 100);
        canvas.glass_shimmer(rect, radii, 0.5, true);
        // Outside rect and in the clipped top-left corner: untouched.
        assert_eq!(pixels[0], base);
        assert_eq!(pixels[10 * 120 + 10], base);
        // Centre of the card catches the sweep and brightens subtly (not blown out).
        let centre = pixels[50 * 120 + 60];
        let base_r = (base >> 16) & 0xff;
        let centre_r = (centre >> 16) & 0xff;
        assert!(
            centre_r > base_r && centre_r < base_r + 50,
            "shimmer should be subtle: base_r={base_r}, centre_r={centre_r}"
        );
    }

    #[test]
    fn glass_backdrops_survive_extreme_client_rects() {
        let mut wallpaper = vec![0xff40_6080; 32 * 32];
        let mut glass_cache = GlassCache::default();
        glass_cache.rebuild(&wallpaper, 32, 32, 16, 1);
        let mut blur_cache = BlurCache::default();
        let extreme = Rect {
            x: -10,
            y: -10,
            width: u32::MAX,
            height: u32::MAX,
        };
        let mut canvas = Canvas::new(&mut wallpaper, 32, 32);
        canvas.glass_backdrop_from_cache(
            extreme,
            GlassMask::Rounded {
                top: 12,
                bottom: 12,
            },
            &mut glass_cache,
        );
        canvas.glass_backdrop(
            extreme,
            12,
            GlassMask::Rounded {
                top: 12,
                bottom: 12,
            },
            &mut blur_cache,
        );
        canvas.glass_backdrop_from_cache(
            extreme,
            GlassMask::Corners(CornerRadii::uniform(12.0)),
            &mut glass_cache,
        );
    }
}
