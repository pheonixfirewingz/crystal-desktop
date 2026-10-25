//! Deterministic premultiplied-ARGB software rendering.

mod font;
mod image;
pub use font::{SoftwareFont, default_font_path};
pub use image::{ArgbImage, decode_png, open_png, scale_argb_contain, scale_argb_cover};
use std::collections::HashMap;

/// Renderer-owned design tokens shared by compositor chrome and shell clients.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub base: u32,
    pub surface: u32,
    pub surface_1: u32,
    pub surface_2: u32,
    pub glass: u32,
    pub glass_medium: u32,
    pub glass_high: u32,
    pub border: u32,
    pub border_dim: u32,
    pub accent: u32,
    pub accent_glow: u32,
    pub text_primary: u32,
    pub text_secondary: u32,
    pub text_disabled: u32,
    pub success: u32,
    pub warning: u32,
    pub error: u32,
}

impl Theme {
    pub const DARK: Self = Self {
        base: 0xff0a0b0f,
        surface: 0xff12141f,
        surface_1: 0xff1a1d2e,
        surface_2: 0xff222540,
        glass: 0x0fffffff,
        glass_medium: 0x1affffff,
        glass_high: 0x26ffffff,
        border: 0x26ffffff,
        border_dim: 0x12ffffff,
        accent: 0xff00d4ff,
        accent_glow: 0x4000d4ff,
        text_primary: 0xffe8eaf0,
        text_secondary: 0xff9ba3b5,
        text_disabled: 0xff4d5568,
        success: 0xff00e676,
        warning: 0xffffab00,
        error: 0xffff5252,
    };
    pub const LIGHT: Self = Self {
        base: 0xfff0f4ff,
        surface: 0xffffffff,
        surface_1: 0xffe8eef8,
        surface_2: 0xffdde5f5,
        glass: 0xb3ffffff,
        glass_medium: 0xd9ffffff,
        glass_high: 0xf2ffffff,
        border: 0x1a000000,
        border_dim: 0x0d000000,
        accent: 0xff00a9cc,
        accent_glow: 0x4000a9cc,
        text_primary: 0xff1a1d2e,
        text_secondary: 0xff4d5568,
        text_disabled: 0xff9ba3b5,
        success: 0xff00b85f,
        warning: 0xffd99100,
        error: 0xffe64545,
    };

    pub const SPACING: u32 = 4;
    pub const WINDOW_RADIUS: u32 = 12;
    pub const TITLEBAR_HEIGHT: u32 = 28;
    pub const PANEL_HEIGHT: u32 = 48;
    pub const BLUR_LARGE: u32 = 20;
    pub const ANIMATION_FAST_MS: u64 = 100;
    pub const ANIMATION_BASE_MS: u64 = 150;
    pub const ANIMATION_MID_MS: u64 = 220;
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
}

impl DecorationLayout {
    pub fn new(content: Rect, maximized: bool) -> Self {
        let border = if maximized { 0 } else { 2 };
        let title_height = Theme::TITLEBAR_HEIGHT;
        let frame = Rect {
            x: content.x - border,
            y: content.y - title_height as i32,
            width: content.width + border as u32 * 2,
            height: content.height + title_height + border as u32,
        };
        let button = 22u32;
        let gap = 2i32;
        let right = frame.x + frame.width as i32 - border - 6;
        let y = frame.y + 3;
        let close = Rect {
            x: right - button as i32,
            y,
            width: button,
            height: button,
        };
        let maximize = Rect {
            x: close.x - gap - button as i32,
            y,
            width: button,
            height: button,
        };
        let minimize = Rect {
            x: maximize.x - gap - button as i32,
            y,
            width: button,
            height: button,
        };
        Self {
            frame,
            titlebar: Rect {
                x: frame.x,
                y: frame.y,
                width: frame.width,
                height: title_height,
            },
            minimize,
            maximize,
            close,
        }
    }

    pub fn control_at(self, x: i32, y: i32) -> Option<DecorationControl> {
        let contains =
            |r: Rect| x >= r.x && y >= r.y && x < r.x + r.width as i32 && y < r.y + r.height as i32;
        if contains(self.close) {
            Some(DecorationControl::Close)
        } else if contains(self.maximize) {
            Some(DecorationControl::Maximize)
        } else if contains(self.minimize) {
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
    pub fn intersect(self, other: Self) -> Option<Self> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = (self.x + self.width as i32).min(other.x + other.width as i32);
        let y1 = (self.y + self.height as i32).min(other.y + other.height as i32);
        (x1 > x0 && y1 > y0).then_some(Self {
            x: x0,
            y: y0,
            width: (x1 - x0) as u32,
            height: (y1 - y0) as u32,
        })
    }
}

pub struct Canvas<'a> {
    pixels: &'a mut [u32],
    width: u32,
    height: u32,
    damage: Vec<Rect>,
}

#[derive(Default)]
pub struct BlurCache {
    entries: HashMap<(i32, i32, u32, u32, u32), CachedBlur>,
    hits: u64,
}

struct CachedBlur {
    signature: u64,
    pixels: Vec<u32>,
}

impl BlurCache {
    pub fn hits(&self) -> u64 {
        self.hits
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

impl<'a> Canvas<'a> {
    pub fn new(pixels: &'a mut [u32], width: u32, height: u32) -> Self {
        assert_eq!(pixels.len(), width as usize * height as usize);
        Self {
            pixels,
            width,
            height,
            damage: Vec::new(),
        }
    }
    pub fn fill(&mut self, rect: Rect, argb: u32) {
        let Some(r) = rect.intersect(Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }) else {
            return;
        };
        for y in r.y as usize..(r.y as usize + r.height as usize) {
            let row = y * self.width as usize;
            self.pixels[row + r.x as usize..row + r.x as usize + r.width as usize].fill(argb);
        }
        self.damage.push(r);
    }
    pub fn blend(&mut self, rect: Rect, src: u32) {
        let Some(r) = rect.intersect(Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }) else {
            return;
        };
        for y in r.y..r.y + r.height as i32 {
            for x in r.x..r.x + r.width as i32 {
                let i = y as usize * self.width as usize + x as usize;
                self.pixels[i] = over(src, self.pixels[i]);
            }
        }
        self.damage.push(r);
    }
    pub fn blur(&mut self, rect: Rect, radius: u32, cache: &mut BlurCache) {
        let Some(target) = rect.intersect(Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }) else {
            return;
        };
        if radius == 0 {
            return;
        }
        let source = copy_region(self.pixels, self.width, target);
        let signature = pixel_signature(&source, radius);
        let key = (target.x, target.y, target.width, target.height, radius);
        let blurred = if let Some(entry) = cache.entries.get(&key)
            && entry.signature == signature
        {
            cache.hits += 1;
            entry.pixels.clone()
        } else {
            let pixels = downsampled_blur(&source, target.width, target.height, radius.min(64));
            cache.entries.insert(
                key,
                CachedBlur {
                    signature,
                    pixels: pixels.clone(),
                },
            );
            pixels
        };
        copy_into_region(self.pixels, self.width, target, &blurred);
        self.damage.push(target);
    }
    pub fn linear_gradient(&mut self, rect: Rect, start: u32, end: u32, vertical: bool) {
        let Some(target) = rect.intersect(Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }) else {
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
        self.damage.push(target);
    }
    pub fn rounded_fill(&mut self, rect: Rect, radius: u32, color: u32) {
        self.rounded_shape(rect, radius, 0, color);
    }
    pub fn rounded_border(&mut self, rect: Rect, radius: u32, thickness: u32, color: u32) {
        if thickness > 0 {
            self.rounded_shape(rect, radius, thickness, color);
        }
    }
    fn rounded_shape(&mut self, rect: Rect, radius: u32, border: u32, color: u32) {
        let Some(target) = rect.intersect(Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }) else {
            return;
        };
        for y in target.y..target.y + target.height as i32 {
            for x in target.x..target.x + target.width as i32 {
                let outer = rounded_coverage(rect, radius, x, y);
                let inner = if border == 0 {
                    0
                } else {
                    let inset = border.min(rect.width / 2).min(rect.height / 2);
                    rounded_coverage(
                        Rect {
                            x: rect.x + inset as i32,
                            y: rect.y + inset as i32,
                            width: rect.width.saturating_sub(inset * 2),
                            height: rect.height.saturating_sub(inset * 2),
                        },
                        radius.saturating_sub(inset),
                        x,
                        y,
                    )
                };
                let coverage = outer.saturating_sub(inner);
                if coverage == 0 {
                    continue;
                }
                let index = y as usize * self.width as usize + x as usize;
                self.pixels[index] = over(scale_argb(color, coverage), self.pixels[index]);
            }
        }
        self.damage.push(target);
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
        let Some(target) = expanded.intersect(Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }) else {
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
                let index = y as usize * self.width as usize + x as usize;
                self.pixels[index] = over(scale_argb(color, coverage), self.pixels[index]);
            }
        }
        self.damage.push(target);
    }
    pub fn damage(&self) -> &[Rect] {
        &self.damage
    }
    pub fn blit_xrgb(&mut self, x: i32, y: i32, width: u32, height: u32, source: &[u32]) {
        if source.len() != width as usize * height as usize {
            return;
        }
        let Some(target) = (Rect {
            x,
            y,
            width,
            height,
        })
        .intersect(Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }) else {
            return;
        };
        let source_x = (target.x - x) as usize;
        let source_y = (target.y - y) as usize;
        for row in 0..target.height as usize {
            let src = (source_y + row) * width as usize + source_x;
            let dst = (target.y as usize + row) * self.width as usize + target.x as usize;
            for column in 0..target.width as usize {
                self.pixels[dst + column] = source[src + column] | 0xff00_0000;
            }
        }
        self.damage.push(target);
    }
    pub fn blit_argb(&mut self, x: i32, y: i32, width: u32, height: u32, source: &[u32]) {
        if source.len() != width as usize * height as usize {
            return;
        }
        let Some(target) = (Rect {
            x,
            y,
            width,
            height,
        })
        .intersect(Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }) else {
            return;
        };
        let source_x = (target.x - x) as usize;
        let source_y = (target.y - y) as usize;
        for row in 0..target.height as usize {
            let src = (source_y + row) * width as usize + source_x;
            let dst = (target.y as usize + row) * self.width as usize + target.x as usize;
            for column in 0..target.width as usize {
                self.pixels[dst + column] = over(source[src + column], self.pixels[dst + column]);
            }
        }
        self.damage.push(target);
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
        .intersect(Rect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        }) else {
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
                let sampled =
                    bilinear_sample(source, source_width, source_height, source_x, source_y);
                let index = destination_y as usize * self.width as usize + destination_x as usize;
                self.pixels[index] = over(sampled, self.pixels[index]);
            }
        }
        self.damage.push(target);
    }
}

const COVERAGE_SAMPLES: [(f32, f32); 4] = [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)];

fn rounded_coverage(rect: Rect, radius: u32, x: i32, y: i32) -> u8 {
    let covered = COVERAGE_SAMPLES
        .iter()
        .filter(|(sample_x, sample_y)| {
            rounded_distance(rect, radius, x as f32 + sample_x, y as f32 + sample_y) <= 0.0
        })
        .count();
    ((covered * 255 + 2) / 4) as u8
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
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - radius
}

fn scale_argb(color: u32, coverage: u8) -> u32 {
    let coverage = u32::from(coverage);
    let scale = |channel: u32| (channel * coverage + 127) / 255;
    (scale((color >> 24) & 255) << 24)
        | (scale((color >> 16) & 255) << 16)
        | (scale((color >> 8) & 255) << 8)
        | scale(color & 255)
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

fn bilinear_sample(source: &[u32], width: u32, height: u32, x: f32, y: f32) -> u32 {
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(width - 1);
    let y1 = (y0 + 1).min(height - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let samples = [
        source[(y0 * width + x0) as usize],
        source[(y0 * width + x1) as usize],
        source[(y1 * width + x0) as usize],
        source[(y1 * width + x1) as usize],
    ];
    let channel = |shift: u32| {
        let top = ((samples[0] >> shift) & 255) as f32 * (1.0 - fx)
            + ((samples[1] >> shift) & 255) as f32 * fx;
        let bottom = ((samples[2] >> shift) & 255) as f32 * (1.0 - fx)
            + ((samples[3] >> shift) & 255) as f32 * fx;
        (top * (1.0 - fy) + bottom * fy).round() as u32
    };
    (channel(24) << 24) | (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

fn copy_region(pixels: &[u32], stride: u32, rect: Rect) -> Vec<u32> {
    let mut output = Vec::with_capacity(rect.width as usize * rect.height as usize);
    for row in 0..rect.height {
        let start = (rect.y as u32 + row) as usize * stride as usize + rect.x as usize;
        output.extend_from_slice(&pixels[start..start + rect.width as usize]);
    }
    output
}

fn copy_into_region(pixels: &mut [u32], stride: u32, rect: Rect, source: &[u32]) {
    for row in 0..rect.height {
        let destination = (rect.y as u32 + row) as usize * stride as usize + rect.x as usize;
        let source_start = row as usize * rect.width as usize;
        pixels[destination..destination + rect.width as usize]
            .copy_from_slice(&source[source_start..source_start + rect.width as usize]);
    }
}

fn pixel_signature(pixels: &[u32], radius: u32) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ u64::from(radius);
    for pixel in pixels {
        hash ^= u64::from(*pixel);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

fn downsampled_blur(source: &[u32], width: u32, height: u32, radius: u32) -> Vec<u32> {
    let small_width = width.div_ceil(2);
    let small_height = height.div_ceil(2);
    let mut small = vec![0; small_width as usize * small_height as usize];
    for y in 0..small_height {
        for x in 0..small_width {
            let mut sums = [0u32; 4];
            let mut count = 0;
            for offset_y in 0..2 {
                for offset_x in 0..2 {
                    let source_x = x * 2 + offset_x;
                    let source_y = y * 2 + offset_y;
                    if source_x >= width || source_y >= height {
                        continue;
                    }
                    let pixel = source[(source_y * width + source_x) as usize];
                    sums[0] += (pixel >> 24) & 255;
                    sums[1] += (pixel >> 16) & 255;
                    sums[2] += (pixel >> 8) & 255;
                    sums[3] += pixel & 255;
                    count += 1;
                }
            }
            small[(y * small_width + x) as usize] = pack_average(sums, count);
        }
    }
    let radius = radius.div_ceil(2).max(1);
    let horizontal = box_blur_pass(&small, small_width, small_height, radius, true);
    let vertical = box_blur_pass(&horizontal, small_width, small_height, radius, false);
    let mut output = vec![0; width as usize * height as usize];
    for y in 0..height {
        for x in 0..width {
            output[(y * width + x) as usize] = vertical[((y / 2) * small_width + x / 2) as usize];
        }
    }
    output
}

fn box_blur_pass(
    source: &[u32],
    width: u32,
    height: u32,
    radius: u32,
    horizontal: bool,
) -> Vec<u32> {
    let mut output = vec![0; source.len()];
    for y in 0..height {
        for x in 0..width {
            let (center, limit) = if horizontal { (x, width) } else { (y, height) };
            let start = center.saturating_sub(radius);
            let end = center.saturating_add(radius).min(limit - 1);
            let mut sums = [0u32; 4];
            let count = end - start + 1;
            for position in start..=end {
                let index = if horizontal {
                    (y * width + position) as usize
                } else {
                    (position * width + x) as usize
                };
                let pixel = source[index];
                sums[0] += (pixel >> 24) & 255;
                sums[1] += (pixel >> 16) & 255;
                sums[2] += (pixel >> 8) & 255;
                sums[3] += pixel & 255;
            }
            output[(y * width + x) as usize] = pack_average(sums, count);
        }
    }
    output
}

fn pack_average(sums: [u32; 4], count: u32) -> u32 {
    let average = |value: u32| (value + count / 2) / count;
    (average(sums[0]) << 24) | (average(sums[1]) << 16) | (average(sums[2]) << 8) | average(sums[3])
}

pub fn over(src: u32, dst: u32) -> u32 {
    let sa = src >> 24;
    let inv = 255 - sa;
    let channel =
        |shift: u32| ((src >> shift) & 255) + ((((dst >> shift) & 255) * inv + 127) / 255).min(255);
    (channel(24) << 24) | (channel(16) << 16) | (channel(8) << 8) | channel(0)
}

#[cfg(test)]
mod tests {
    use super::*;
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
        let layout = DecorationLayout::new(
            Rect {
                x: 100,
                y: 80,
                width: 400,
                height: 240,
            },
            false,
        );
        assert_eq!(
            layout.frame,
            Rect {
                x: 98,
                y: 52,
                width: 404,
                height: 270
            }
        );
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
                y: 20,
                width: 800,
                height: 432
            }
        );
        assert_eq!(layout.titlebar.height, 28);
    }
}
