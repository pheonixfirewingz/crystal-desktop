//! Frosted-glass backdrops and glass material tint: blur and saturate what lies
//! beneath a surface, then apply the gradient tint, inner rim/edge/shade lines,
//! and floating shadow.
//!
//! The blur downsamples by up to 4×, runs three sliding-window box passes
//! (a close Gaussian approximation whose cost does not grow with the
//! radius), and upsamples bilinearly. Results are cached per region and
//! reused while the pixels beneath are unchanged, so a static desktop
//! never re-blurs.

use crate::path::{self, CornerRadii, InnerStroke};
use crate::theme::rgb_luma;
use crate::{
    BlurCache, CachedBlur, Canvas, MAX_BLUR_CACHE_ENTRIES, Rect, interpolate_argb, rounded_coverage,
};

/// Default backdrop Gaussian blur radius from `plan/ui_design_spec.md`.
pub const DEFAULT_BLUR_RADIUS: u32 = 28;
/// Default backdrop saturation multiplier from `plan/ui_design_spec.md`.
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
            let x = i32::from_ne_bytes(chunk[0..4].try_into().unwrap());
            let y = i32::from_ne_bytes(chunk[4..8].try_into().unwrap());
            let width = u32::from_ne_bytes(chunk[8..12].try_into().unwrap());
            let height = u32::from_ne_bytes(chunk[12..16].try_into().unwrap());
            let radius = u32::from_ne_bytes(chunk[16..20].try_into().unwrap());
            let kind = GlassKind::from_u32(u32::from_ne_bytes(chunk[20..24].try_into().unwrap()))?;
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
}

impl GlassCache {
    pub fn clear(&mut self) {
        self.small_pixels.clear();
        self.width = 0;
        self.height = 0;
        self.small_width = 0;
        self.small_height = 0;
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
        let scale = scale.max(1);
        let small_width = width.div_ceil(4);
        let small_height = height.div_ceil(4);
        let mut small = downsample(wallpaper, width, height, 4, small_width, small_height);
        if blur_radius > 0 {
            let effective = blur_radius.saturating_mul(scale).min(64);
            let box_radius = (effective / 4 / 2).max(1) as usize;
            let mut scratch = vec![0u32; small.len()];
            for _ in 0..3 {
                box_pass(
                    &small,
                    &mut scratch,
                    small_width as usize,
                    small_height as usize,
                    box_radius,
                    true,
                );
                box_pass(
                    &scratch,
                    &mut small,
                    small_width as usize,
                    small_height as usize,
                    box_radius,
                    false,
                );
            }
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
        path::with_scratch(|path, filler| {
            path.push_rounded_rect(rect, radii);
            filler.fill_canvas_rows(path, path::Transform2D::IDENTITY, self, |y| {
                if colors.glass_hi == colors.glass || rect.height <= 1 {
                    colors.glass_hi
                } else {
                    let dy = (y - rect.y).max(0) as u32;
                    if dy >= gradient_max {
                        colors.glass
                    } else {
                        interpolate_argb(colors.glass_hi, colors.glass, dy, gradient_max)
                    }
                }
            });
        });
        self.inner_stroke(rect, radii, InnerStroke::Bottom, colors.shade);
        self.inner_stroke(rect, radii, InnerStroke::Full, colors.edge);
        self.inner_stroke(rect, radii, InnerStroke::Top, colors.rim);
    }

    /// Replaces the pixels under `rect` with a blurred, saturated copy, but
    /// only inside `mask`. Like `blur`, it runs only when `rect` touches the
    /// clip and then processes the whole `rect`, so callers must make clip
    /// regions cover glass regions they touch.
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
        let source = crate::copy_region(self.pixels, self.width, target);
        let signature = crate::pixel_signature(&source, radius ^ 0x5a00_0000);
        let key = (target.x, target.y, target.width, target.height, radius);
        if !cache
            .entries
            .get(&key)
            .is_some_and(|entry| entry.signature == signature)
        {
            if cache.entries.len() >= MAX_BLUR_CACHE_ENTRIES && !cache.entries.contains_key(&key) {
                cache.entries.clear();
            }
            let mut pixels = frosted_blur(&source, target.width, target.height, radius);
            saturate(&mut pixels, DEFAULT_SATURATION);
            cache.entries.insert(key, CachedBlur { signature, pixels });
        } else {
            cache.hits += 1;
        }
        let blurred = &cache.entries[&key].pixels;
        let mask = PreparedMask::new(rect, mask);
        for y in target.y..target.y + target.height as i32 {
            for x in target.x..target.x + target.width as i32 {
                let coverage = mask.coverage(x, y);
                if coverage == 0 {
                    continue;
                }
                let index = y as usize * self.width as usize + x as usize;
                let local =
                    (y - target.y) as usize * target.width as usize + (x - target.x) as usize;
                self.pixels[index] = mix(self.pixels[index], blurred[local], coverage);
            }
        }
        self.push_damage(target);
    }

    /// Composites the pre-blurred ¼-scale wallpaper `cache` inside `rect` and
    /// `mask`, clipped strictly to the current damage clip with zero heap
    /// allocation.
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
        let (small_width, small_height) = (cache.small_width, cache.small_height);
        let small = &cache.small_pixels;
        // Output pixel x samples the ¼-scale cache at (x + 0.5) / 4 - 0.5;
        // in 1/256 units that is 64x - 96, clamped to the cache.
        let max_x = (small_width as i32 - 1) << 8;
        let max_y = (small_height as i32 - 1) << 8;
        for y in target.y..target.y + target.height as i32 {
            let fixed_y = (y * 64 - 96).clamp(0, max_y);
            let y0 = (fixed_y >> 8) as usize;
            let y1 = (y0 + 1).min(small_height as usize - 1);
            let fy = (fixed_y & 255) as u32;
            let (row0, row1) = (y0 * small_width as usize, y1 * small_width as usize);
            let destination = y as usize * self.width as usize;
            for x in target.x..target.x + target.width as i32 {
                let coverage = mask.coverage(x, y);
                if coverage == 0 {
                    continue;
                }
                let fixed_x = (x * 64 - 96).clamp(0, max_x);
                let x0 = (fixed_x >> 8) as usize;
                let x1 = (x0 + 1).min(small_width as usize - 1);
                let blurred_px = crate::bilinear_mix(
                    [
                        small[row0 + x0],
                        small[row0 + x1],
                        small[row1 + x0],
                        small[row1 + x1],
                    ],
                    (fixed_x & 255) as u32,
                    fy,
                );
                let index = destination + x as usize;
                self.pixels[index] = mix(self.pixels[index], blurred_px, coverage);
            }
        }
        cache.hits += 1;
        self.push_damage(target);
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

    #[inline]
    fn coverage(&self, x: i32, y: i32) -> u8 {
        match *self {
            Self::Rounded { rect, top, bottom } => {
                let radius = if y < rect.y + rect.height as i32 / 2 {
                    top
                } else {
                    bottom
                };
                rounded_coverage(rect, radius, x, y)
            }
            Self::Corners(ref mask) => mask.coverage(x, y),
            Self::Alpha { rect, alpha } => {
                let index = (y - rect.y) as usize * rect.width as usize + (x - rect.x) as usize;
                ((alpha[index] >> 24).saturating_sub(ALPHA_MASK_THRESHOLD) * 4).min(255) as u8
            }
        }
    }
}

/// Linear mix of two opaque-ish pixels by `amount` / 255.
fn mix(from: u32, to: u32, amount: u8) -> u32 {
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

/// Scales chroma around luma; `factor` 1.0 is identity.
fn saturate(pixels: &mut [u32], factor: f32) {
    let scale = (factor * 256.0) as i32;
    for pixel in pixels {
        let a = *pixel >> 24;
        let r = ((*pixel >> 16) & 255) as i32;
        let g = ((*pixel >> 8) & 255) as i32;
        let b = (*pixel & 255) as i32;
        let luma = (r * 77 + g * 150 + b * 29) >> 8;
        let adjust =
            |channel: i32| (luma + (((channel - luma) * scale) >> 8)).clamp(0, a as i32) as u32;
        *pixel = (a << 24) | (adjust(r) << 16) | (adjust(g) << 8) | adjust(b);
    }
}

/// Approximately Gaussian blur with standard deviation near `radius / 2`.
pub(crate) fn frosted_blur(source: &[u32], width: u32, height: u32, radius: u32) -> Vec<u32> {
    let factor = if radius >= 8 { 4 } else { 2 };
    let small_width = width.div_ceil(factor);
    let small_height = height.div_ceil(factor);
    let mut small = downsample(source, width, height, factor, small_width, small_height);
    // Three box passes of half-width r approximate a Gaussian of
    // sigma = r * sqrt(3) / ... ; r = radius / factor / 2 keeps the visual
    // radius close to the configured value.
    let box_radius = (radius / factor / 2).max(1) as usize;
    let mut scratch = vec![0u32; small.len()];
    for _ in 0..3 {
        box_pass(
            &small,
            &mut scratch,
            small_width as usize,
            small_height as usize,
            box_radius,
            true,
        );
        box_pass(
            &scratch,
            &mut small,
            small_width as usize,
            small_height as usize,
            box_radius,
            false,
        );
    }
    upsample(&small, small_width, small_height, factor, width, height)
}

fn downsample(
    source: &[u32],
    width: u32,
    height: u32,
    factor: u32,
    out_w: u32,
    out_h: u32,
) -> Vec<u32> {
    let mut output = vec![0; out_w as usize * out_h as usize];
    for y in 0..out_h {
        for x in 0..out_w {
            let mut sums = [0u32; 4];
            let mut count = 0;
            for sy in y * factor..((y + 1) * factor).min(height) {
                for sx in x * factor..((x + 1) * factor).min(width) {
                    let pixel = source[(sy * width + sx) as usize];
                    sums[0] += pixel >> 24;
                    sums[1] += (pixel >> 16) & 255;
                    sums[2] += (pixel >> 8) & 255;
                    sums[3] += pixel & 255;
                    count += 1;
                }
            }
            output[(y * out_w + x) as usize] = crate::pack_average(sums, count.max(1));
        }
    }
    output
}

/// One sliding-window box pass with clamped edges; O(1) per pixel.
fn box_pass(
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
            let clamped = position.clamp(0, length as isize - 1) as usize;
            source[index(line, clamped)]
        };
        let mut sums = [0u32; 4];
        for position in -(radius as isize)..=radius as isize {
            let pixel = sample(position);
            sums[0] += pixel >> 24;
            sums[1] += (pixel >> 16) & 255;
            sums[2] += (pixel >> 8) & 255;
            sums[3] += pixel & 255;
        }
        for position in 0..length {
            output[index(line, position)] = crate::pack_average(sums, window);
            let leaving = sample(position as isize - radius as isize);
            let entering = sample(position as isize + radius as isize + 1);
            sums[0] = sums[0] + (entering >> 24) - (leaving >> 24);
            sums[1] = sums[1] + ((entering >> 16) & 255) - ((leaving >> 16) & 255);
            sums[2] = sums[2] + ((entering >> 8) & 255) - ((leaving >> 8) & 255);
            sums[3] = sums[3] + (entering & 255) - (leaving & 255);
        }
    }
}

fn upsample(
    small: &[u32],
    small_width: u32,
    small_height: u32,
    factor: u32,
    width: u32,
    height: u32,
) -> Vec<u32> {
    let mut output = Vec::with_capacity(width as usize * height as usize);
    let scale = 1.0 / factor as f32;
    for y in 0..height {
        let sy = ((y as f32 + 0.5) * scale - 0.5).clamp(0.0, (small_height - 1) as f32);
        for x in 0..width {
            let sx = ((x as f32 + 0.5) * scale - 0.5).clamp(0.0, (small_width - 1) as f32);
            output.push(crate::bilinear_sample(
                small,
                small_width,
                small_height,
                sx,
                sy,
            ));
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn backdrop_defaults_match_spec() {
        assert_eq!(DEFAULT_BLUR_RADIUS, 28);
        assert!((DEFAULT_SATURATION - 1.7).abs() < 1e-6);
        assert_eq!(crate::Theme::BLUR_RADIUS, 28);
        assert!((crate::Theme::SATURATION - 1.7).abs() < 1e-6);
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
    }

    #[test]
    fn glass_tint_respects_clip_and_without_shadow_leaves_outside_clean() {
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
}
