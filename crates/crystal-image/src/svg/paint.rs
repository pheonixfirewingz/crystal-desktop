//! Pixels being drawn on, and what they are drawn with.

use super::geometry::{Line, Matrix, Rect, around};
use super::raster::{self, Area, Rule};
use super::style::Blend;
use super::value::Color;
use crate::{over, premultiply};
use std::rc::Rc;

/// How much of each pixel of an area shows; nothing outside it does.
#[derive(Clone, Debug)]
pub(super) struct Mask {
    pub area: Area,
    pub coverage: Vec<u8>,
}

impl Mask {
    pub fn new(area: Area) -> Self {
        Self {
            area,
            coverage: vec![0; area.pixels()],
        }
    }

    /// The coverage from `x` on in row `y`, which must lie in the area.
    fn row(&self, x: i32, y: i32, length: usize) -> &[u8] {
        let start = (y - self.area.y0) as usize * self.area.width() + (x - self.area.x0) as usize;
        &self.coverage[start..start + length]
    }

    /// Adds a shape, except where `clip` hides it.
    pub fn add(&mut self, lines: &[Line], rule: Rule, clip: Option<&Self>) -> u64 {
        let mut area = self.area.intersect(area_of(lines));
        if let Some(clip) = clip {
            area = area.intersect(clip.area);
        }
        let (whole, width) = (self.area, self.area.width());
        raster::fill(lines, rule, area, |x, y, coverage| {
            let start = (y - whole.y0) as usize * width + (x - whole.x0) as usize;
            let out = &mut self.coverage[start..start + coverage.len()];
            let clip = clip.map(|clip| clip.row(x, y, coverage.len()));
            for (at, (out, &new)) in out.iter_mut().zip(coverage).enumerate() {
                let new = clip.map_or(new, |clip| times(new, clip[at]));
                *out += times(new, 255 - *out);
            }
        })
    }

    /// Where both show.
    pub fn intersect(&self, other: &Self) -> Self {
        let area = self.area.intersect(other.area);
        let mut both = Self::new(area);
        let width = area.width();
        if width > 0 {
            for (y, row) in (area.y0..).zip(both.coverage.chunks_exact_mut(width)) {
                let pairs = self
                    .row(area.x0, y, width)
                    .iter()
                    .zip(other.row(area.x0, y, width));
                for (out, (&a, &b)) in row.iter_mut().zip(pairs) {
                    *out = times(a, b);
                }
            }
        }
        both
    }
}

/// The product of two values of 0–255 that stand for 0–1.
#[inline]
fn times(a: u8, b: u8) -> u8 {
    ((u32::from(a) * u32::from(b) + 127) / 255) as u8
}

/// A premultiplied pixel, fainter.
#[inline]
pub(super) fn fade(pixel: u32, by: u8) -> u32 {
    if by == 255 {
        return pixel;
    }
    u32::from_be_bytes(pixel.to_be_bytes().map(|channel| times(channel, by)))
}

/// The whole pixels around `rect`, kept within what an `i32` holds.
pub(super) fn area_around(rect: Rect) -> Area {
    let whole = |value: f64| value.clamp(-1e9, 1e9) as i32;
    Area {
        x0: whole(rect.x0.floor()),
        y0: whole(rect.y0.floor()),
        x1: whole(rect.x1.ceil()),
        y1: whole(rect.y1.ceil()),
    }
}

fn area_of(lines: &[Line]) -> Area {
    let boxes = lines.iter().filter_map(|line| around(&line.points));
    let around = boxes.reduce(Rect::union);
    around.map_or(
        Area {
            x0: 0,
            y0: 0,
            x1: 0,
            y1: 0,
        },
        area_around,
    )
}

/// Premultiplied pixels of an area.
#[derive(Clone, Debug)]
pub(super) struct Layer {
    pub area: Area,
    pub pixels: Vec<u32>,
}

impl Layer {
    pub fn new(area: Area) -> Self {
        Self {
            area,
            pixels: vec![0; area.pixels()],
        }
    }

    /// Fills a shape. Returns how much work that was.
    pub fn fill(
        &mut self,
        lines: &[Line],
        (rule, crisp): (Rule, bool),
        shader: &Shader,
        clip: Option<&Mask>,
    ) -> u64 {
        let mut area = self.area.intersect(area_of(lines));
        if let Some(clip) = clip {
            area = area.intersect(clip.area);
        }
        let (whole, width) = (self.area, self.area.width());
        raster::fill(lines, rule, area, |x, y, coverage| {
            let start = (y - whole.y0) as usize * width + (x - whole.x0) as usize;
            let row = &mut self.pixels[start..start + coverage.len()];
            let clip = clip.map(|clip| clip.row(x, y, coverage.len()));
            let shown = |at: usize| {
                let mut covered = coverage[at];
                if crisp {
                    // Pixels are drawn or not, never in part.
                    covered = if covered >= 128 { 255 } else { 0 };
                }
                clip.map_or(covered, |clip| times(covered, clip[at]))
            };
            if let Shader::Solid(color) = *shader {
                let opaque = color >> 24 == 255;
                for (at, pixel) in row.iter_mut().enumerate() {
                    match shown(at) {
                        0 => {}
                        255 if opaque => *pixel = color,
                        by => *pixel = over(fade(color, by), *pixel),
                    }
                }
                return;
            }
            for (at, pixel) in row.iter_mut().enumerate() {
                let by = shown(at);
                if by > 0 {
                    let color = shader.at(x + at as i32, y);
                    *pixel = over(fade(color, by), *pixel);
                }
            }
        })
    }

    /// Hides what `mask` does not show.
    pub fn mask(&mut self, mask: &Mask) {
        let width = self.area.width();
        if width == 0 {
            return;
        }
        let shared = self.area.intersect(mask.area);
        for (y, row) in (self.area.y0..).zip(self.pixels.chunks_exact_mut(width)) {
            if shared.is_empty() || y < shared.y0 || y >= shared.y1 {
                row.fill(0);
                continue;
            }
            let start = (shared.x0 - self.area.x0) as usize;
            let end = start + shared.width();
            row[..start].fill(0);
            row[end..].fill(0);
            let coverage = mask.row(shared.x0, y, shared.width());
            for (pixel, &by) in row[start..end].iter_mut().zip(coverage) {
                *pixel = fade(*pixel, by);
            }
        }
    }

    /// Draws `top` over this layer.
    pub fn draw(&mut self, top: &Self, opacity: f64, blend: Blend, clip: Option<&Mask>) {
        let mut area = self.area.intersect(top.area);
        if let Some(clip) = clip {
            area = area.intersect(clip.area);
        }
        if area.is_empty() {
            return;
        }
        let opacity = (opacity * 255.0).round() as u8;
        let length = area.width();
        for y in area.y0..area.y1 {
            let start = |layer: &Self| {
                (y - layer.area.y0) as usize * layer.area.width()
                    + (area.x0 - layer.area.x0) as usize
            };
            let (to, from) = (start(self), start(top));
            let clip = clip.map(|clip| clip.row(area.x0, y, length));
            let below = &mut self.pixels[to..to + length];
            for (at, (pixel, &source)) in below.iter_mut().zip(&top.pixels[from..]).enumerate() {
                if source == 0 {
                    continue;
                }
                let by = clip.map_or(opacity, |clip| times(opacity, clip[at]));
                let source = fade(source, by);
                *pixel = if blend == Blend::Normal {
                    over(source, *pixel)
                } else {
                    blended(source, *pixel, blend)
                };
            }
        }
    }
}

/// Compositing and Blending level 1: `source` mixed with what is under it.
pub(super) fn blended(source: u32, below: u32, blend: Blend) -> u32 {
    let part = |value: u8| f32::from(value) / 255.0;
    let [sa, sr, sg, sb] = source.to_be_bytes().map(part);
    let [ba, br, bg, bb] = below.to_be_bytes().map(part);
    let straight = |part: f32, alpha: f32| if alpha > 0.0 { part / alpha } else { 0.0 };
    let whole = match blend {
        Blend::Hue | Blend::Saturation | Blend::Color | Blend::Luminosity => {
            let source = [sr, sg, sb].map(|part| straight(part, sa));
            Some(whole_blend(
                source,
                [br, bg, bb].map(|part| straight(part, ba)),
                blend,
            ))
        }
        _ => None,
    };
    let mix = |channel: usize, s: f32, b: f32| {
        let (cs, cb) = (straight(s, sa), straight(b, ba));
        let hard = |cs: f32, cb: f32| {
            if cs <= 0.5 {
                cb * 2.0 * cs
            } else {
                let cs = 2.0 * cs - 1.0;
                cb + cs - cb * cs
            }
        };
        let mixed = match blend {
            Blend::Normal => cs,
            Blend::Multiply => cs * cb,
            Blend::Screen => cs + cb - cs * cb,
            Blend::Overlay => hard(cb, cs),
            Blend::Darken => cs.min(cb),
            Blend::Lighten => cs.max(cb),
            Blend::ColorDodge if cb == 0.0 => 0.0,
            Blend::ColorDodge if cs >= 1.0 => 1.0,
            Blend::ColorDodge => (cb / (1.0 - cs)).min(1.0),
            Blend::ColorBurn if cb >= 1.0 => 1.0,
            Blend::ColorBurn if cs <= 0.0 => 0.0,
            Blend::ColorBurn => 1.0 - ((1.0 - cb) / cs).min(1.0),
            Blend::HardLight => hard(cs, cb),
            Blend::SoftLight if cs <= 0.5 => cb - (1.0 - 2.0 * cs) * cb * (1.0 - cb),
            Blend::SoftLight => {
                let d = if cb <= 0.25 {
                    ((16.0 * cb - 12.0) * cb + 4.0) * cb
                } else {
                    cb.sqrt()
                };
                cb + (2.0 * cs - 1.0) * (d - cb)
            }
            Blend::Difference => (cs - cb).abs(),
            Blend::Exclusion => cs + cb - 2.0 * cs * cb,
            Blend::Hue | Blend::Saturation | Blend::Color | Blend::Luminosity => {
                whole.map_or(cs, |mixed| mixed[channel])
            }
        };
        (1.0 - ba) * s + (1.0 - sa) * b + sa * ba * mixed
    };
    let alpha = sa + ba - sa * ba;
    let byte = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    let alpha = byte(alpha);
    u32::from_be_bytes([
        alpha,
        byte(mix(0, sr, br)).min(alpha),
        byte(mix(1, sg, bg)).min(alpha),
        byte(mix(2, sb, bb)).min(alpha),
    ])
}

/// The modes that mix whole colours (Compositing and Blending, 10.2).
fn whole_blend(source: [f32; 3], below: [f32; 3], blend: Blend) -> [f32; 3] {
    let light = |c: [f32; 3]| 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2];
    let most = |c: [f32; 3]| c[0].max(c[1]).max(c[2]);
    let least = |c: [f32; 3]| c[0].min(c[1]).min(c[2]);
    let saturation = |c: [f32; 3]| most(c) - least(c);
    let with_light = |c: [f32; 3], wanted: f32| {
        let shift = wanted - light(c);
        let mut c = c.map(|part| part + shift);
        let (low, high) = (least(c), most(c));
        if low < 0.0 {
            c = c.map(|part| wanted + (part - wanted) * wanted / (wanted - low));
        }
        if high > 1.0 {
            c = c.map(|part| wanted + (part - wanted) * (1.0 - wanted) / (high - wanted));
        }
        c
    };
    let with_saturation = |c: [f32; 3], wanted: f32| {
        let (low, reach) = (least(c), saturation(c));
        c.map(|part| {
            if reach > 0.0 {
                (part - low) * wanted / reach
            } else {
                0.0
            }
        })
    };
    match blend {
        Blend::Hue => with_light(with_saturation(source, saturation(below)), light(below)),
        Blend::Saturation => with_light(with_saturation(below, saturation(source)), light(below)),
        Blend::Color => with_light(source, light(below)),
        _ => with_light(below, light(source)),
    }
}

/// What a gradient does past its ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Spread {
    Pad,
    Reflect,
    Repeat,
}

/// Steps between a gradient's ends.
const STEPS: usize = 1024;

#[derive(Clone, Debug)]
pub(super) enum Shader {
    Solid(u32),
    Gradient {
        /// From pixels to the gradient's own space.
        inverse: Matrix,
        /// None for a linear gradient, which runs from x = 0 to 1; else a
        /// radial one's focal circle, whose outer is the unit circle.
        focal: Option<(f64, f64, f64)>,
        spread: Spread,
        colors: Rc<Vec<u32>>,
    },
    /// Pixels: a pattern's tile, or a picture.
    Pixels {
        /// From pixels drawn to those of the tile.
        inverse: Matrix,
        width: usize,
        height: usize,
        pixels: Rc<Vec<u32>>,
        repeat: bool,
        smooth: bool,
        opacity: u8,
    },
}

/// From sRGB to linear light.
pub(super) fn to_linear(value: f64) -> f64 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

pub(super) fn from_linear(value: f64) -> f64 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

pub(super) fn solid(color: Color, opacity: f64) -> u32 {
    let [r, g, b] = color.rgb;
    let alpha = (color.alpha * opacity).clamp(0.0, 1.0) * 255.0;
    premultiply(r, g, b, alpha.round() as u8)
}

/// The colours between `stops`, whose offsets never go down.
pub(super) fn gradient_colors(stops: &[(f64, Color)], opacity: f64, linear: bool) -> Vec<u32> {
    let mut next = 0;
    (0..=STEPS)
        .map(|step| {
            let at = step as f64 / STEPS as f64;
            if step == 0 && !stops.is_empty() {
                // What is before the start has the first stop's colour,
                // even if others share its place.
                return solid(stops[0].1, opacity);
            }
            while next < stops.len() && stops[next].0 <= at {
                next += 1;
            }
            let color = match (next.checked_sub(1).map(|at| stops[at]), stops.get(next)) {
                (Some((_, color)), None) => color,
                (None, Some(&(_, color))) => color,
                (Some((from, a)), Some(&(to, b))) => {
                    let part = (at - from) / (to - from);
                    let mix = |a: f64, b: f64| a + (b - a) * part;
                    let channel = |i: usize| {
                        let (a, b) = (f64::from(a.rgb[i]) / 255.0, f64::from(b.rgb[i]) / 255.0);
                        let value = if linear {
                            from_linear(mix(to_linear(a), to_linear(b)))
                        } else {
                            mix(a, b)
                        };
                        (value * 255.0).round() as u8
                    };
                    Color {
                        rgb: [channel(0), channel(1), channel(2)],
                        alpha: mix(a.alpha, b.alpha),
                    }
                }
                (None, None) => Color::BLACK,
            };
            solid(color, opacity)
        })
        .collect()
}

impl Shader {
    fn at(&self, x: i32, y: i32) -> u32 {
        let center = (f64::from(x) + 0.5, f64::from(y) + 0.5);
        match self {
            Self::Solid(color) => *color,
            Self::Gradient {
                inverse,
                focal,
                spread,
                colors,
            } => {
                let point = inverse.apply(center);
                let Some(at) = focal.map_or(Some(point.0), |focal| radial(point, focal)) else {
                    return 0;
                };
                let at = match spread {
                    Spread::Pad => at.clamp(0.0, 1.0),
                    Spread::Repeat => at.rem_euclid(1.0),
                    Spread::Reflect => {
                        let at = at.rem_euclid(2.0);
                        if at > 1.0 { 2.0 - at } else { at }
                    }
                };
                colors[(at * STEPS as f64 + 0.5) as usize]
            }
            Self::Pixels {
                inverse,
                width,
                height,
                pixels,
                repeat,
                smooth,
                opacity,
            } => {
                let (x, y) = inverse.apply(center);
                let place = |value: i64, size: usize| {
                    let size = size as i64;
                    (if *repeat {
                        value.rem_euclid(size)
                    } else {
                        value.clamp(0, size - 1)
                    }) as usize
                };
                let pixel = |x: i64, y: i64| pixels[place(y, *height) * width + place(x, *width)];
                let color = if *smooth {
                    let (x, y) = (x - 0.5, y - 0.5);
                    let (left, top) = (x.floor(), y.floor());
                    let (fx, fy) = (((x - left) * 256.0) as u32, ((y - top) * 256.0) as u32);
                    let whole = |at: f64| at.clamp(-1e15, 1e15) as i64;
                    let (left, top) = (whole(left), whole(top));
                    if fx == 0 && fy == 0 {
                        pixel(left, top)
                    } else {
                        let corners = [
                            (pixel(left, top), (256 - fx) * (256 - fy)),
                            (pixel(left + 1, top), fx * (256 - fy)),
                            (pixel(left, top + 1), (256 - fx) * fy),
                            (pixel(left + 1, top + 1), fx * fy),
                        ];
                        let channel = |shift: u32| {
                            let sum = corners.iter().map(|&(p, w)| (p >> shift & 255) * w);
                            (sum.sum::<u32>() + (1 << 15)) >> 16
                        };
                        channel(24) << 24 | channel(16) << 16 | channel(8) << 8 | channel(0)
                    }
                } else {
                    pixel(x.floor() as i64, y.floor() as i64)
                };
                fade(color, *opacity)
            }
        }
    }
}

/// Which circle between the focal one and the unit circle, the larger if
/// two do, passes through a point.
fn radial((x, y): (f64, f64), (fx, fy, fr): (f64, f64, f64)) -> Option<f64> {
    if fx == 0.0 && fy == 0.0 && fr == 0.0 {
        return Some(x.hypot(y));
    }
    // |p - f - t·(c - f)| = fr + t·(1 - fr), with c = 0.
    let (px, py) = (x - fx, y - fy);
    let (dx, dy, dr) = (-fx, -fy, 1.0 - fr);
    let a = dx * dx + dy * dy - dr * dr;
    let b = px * dx + py * dy + fr * dr;
    let c = px * px + py * py - fr * fr;
    let valid = |t: f64| (fr + t * dr >= 0.0).then_some(t);
    if a.abs() < 1e-12 {
        return if b == 0.0 { None } else { valid(c / (2.0 * b)) };
    }
    let root = b * b - a * c;
    if root < 0.0 {
        return None;
    }
    let root = root.sqrt();
    let (one, two) = ((b + root) / a, (b - root) / a);
    valid(one.max(two)).or_else(|| valid(one.min(two)))
}
