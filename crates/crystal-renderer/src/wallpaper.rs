//! On-demand software evaluation of Crystal's five procedural gradient
//! wallpapers (`aurora`, `midnight`, `dusk`, `ember`, `snow`).
//!
//! Evaluating directly into a damaged rectangle avoids keeping a full-screen
//! wallpaper pixel buffer resident on CPU-only sessions while remaining
//! bit-identical to pre-rendered buffers.

use crate::{ROUND, Rect, round_byte};

/// Built-in procedural gradient wallpaper preset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProceduralWallpaper {
    Aurora,
    Midnight,
    Dusk,
    Ember,
    Snow,
}

#[derive(Clone, Copy)]
struct RadialStop {
    rx: f32,
    ry: f32,
    cx: f32,
    cy: f32,
    rgb: [u8; 3],
}

// Ordered front-to-back (first entry sits on top).
const AURORA_RADIALS: [RadialStop; 4] = [
    RadialStop {
        rx: 0.60,
        ry: 0.55,
        cx: 0.12,
        cy: 0.18,
        rgb: [0x8a, 0xb4, 0xff],
    },
    RadialStop {
        rx: 0.50,
        ry: 0.50,
        cx: 0.88,
        cy: 0.12,
        rgb: [0xf3, 0xa9, 0xd4],
    },
    RadialStop {
        rx: 0.55,
        ry: 0.60,
        cx: 0.78,
        cy: 0.88,
        rgb: [0xff, 0xd2, 0x9a],
    },
    RadialStop {
        rx: 0.55,
        ry: 0.55,
        cx: 0.18,
        cy: 0.92,
        rgb: [0x92, 0xe3, 0xcf],
    },
];

const MIDNIGHT_RADIALS: [RadialStop; 4] = [
    RadialStop {
        rx: 0.60,
        ry: 0.55,
        cx: 0.12,
        cy: 0.18,
        rgb: [0x2b, 0x49, 0xb8],
    },
    RadialStop {
        rx: 0.50,
        ry: 0.50,
        cx: 0.88,
        cy: 0.12,
        rgb: [0x7a, 0x2a, 0x74],
    },
    RadialStop {
        rx: 0.55,
        ry: 0.60,
        cx: 0.78,
        cy: 0.88,
        rgb: [0x9a, 0x4a, 0x1c],
    },
    RadialStop {
        rx: 0.55,
        ry: 0.55,
        cx: 0.18,
        cy: 0.92,
        rgb: [0x13, 0x6a, 0x62],
    },
];

const DUSK_RADIALS: [RadialStop; 3] = [
    RadialStop {
        rx: 0.70,
        ry: 0.60,
        cx: 0.20,
        cy: 0.80,
        rgb: [0xff, 0x9b, 0x7a],
    },
    RadialStop {
        rx: 0.60,
        ry: 0.60,
        cx: 0.80,
        cy: 0.25,
        rgb: [0xb4, 0x9b, 0xff],
    },
    RadialStop {
        rx: 0.50,
        ry: 0.50,
        cx: 0.55,
        cy: 0.55,
        rgb: [0xff, 0xd1, 0xe6],
    },
];

const EMBER_RADIALS: [RadialStop; 3] = [
    RadialStop {
        rx: 0.70,
        ry: 0.60,
        cx: 0.20,
        cy: 0.80,
        rgb: [0x8c, 0x33, 0x24],
    },
    RadialStop {
        rx: 0.60,
        ry: 0.60,
        cx: 0.80,
        cy: 0.25,
        rgb: [0x43, 0x30, 0x8f],
    },
    RadialStop {
        rx: 0.50,
        ry: 0.50,
        cx: 0.55,
        cy: 0.55,
        rgb: [0x5a, 0x23, 0x46],
    },
];

const SNOW_RADIALS: [RadialStop; 3] = [
    RadialStop {
        rx: 0.60,
        ry: 0.50,
        cx: 0.20,
        cy: 0.25,
        rgb: [0xdf, 0xe9, 0xff],
    },
    RadialStop {
        rx: 0.55,
        ry: 0.55,
        cx: 0.85,
        cy: 0.20,
        rgb: [0xfd, 0xe6, 0xf1],
    },
    RadialStop {
        rx: 0.60,
        ry: 0.60,
        cx: 0.70,
        cy: 0.90,
        rgb: [0xff, 0xf1, 0xdc],
    },
];

impl ProceduralWallpaper {
    fn params(self) -> (f32, [u8; 3], [u8; 3], &'static [RadialStop]) {
        match self {
            Self::Aurora => (160.0, [231, 236, 250], [244, 238, 246], &AURORA_RADIALS),
            Self::Midnight => (160.0, [11, 15, 34], [22, 12, 28], &MIDNIGHT_RADIALS),
            Self::Dusk => (200.0, [241, 231, 251], [251, 233, 225], &DUSK_RADIALS),
            Self::Ember => (200.0, [18, 13, 31], [28, 15, 16], &EMBER_RADIALS),
            Self::Snow => (170.0, [247, 249, 253], [238, 242, 248], &SNOW_RADIALS),
        }
    }

    /// Evaluates the full `width × height` procedural wallpaper into a newly
    /// allocated opaque ARGB buffer.
    #[must_use]
    pub fn render(self, width: u32, height: u32) -> Vec<u32> {
        let width = width.max(1);
        let height = height.max(1);
        let mut pixels = vec![0u32; width as usize * height as usize];
        let full = Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        self.fill_rect(&mut pixels, width, full, full);
        pixels
    }

    /// Evaluates the procedural wallpaper mapped across `bounds` into the
    /// pixels covered by `target` (which must lie within `bounds` and within
    /// the destination buffer of stride `dst_stride`).
    ///
    /// The gradients are smooth, so their colours are computed on a grid of
    /// [`grid_step`] pixels and interpolated between; only the dither runs
    /// per pixel. The grid starts at `bounds`, so any part drawn alone gets
    /// the same pixels.
    pub fn fill_rect(self, dst: &mut [u32], dst_stride: u32, bounds: Rect, target: Rect) {
        if bounds.width == 0 || bounds.height == 0 || target.width == 0 || target.height == 0 {
            return;
        }
        let gradient = Gradient::new(self, bounds);
        let step = grid_step(bounds);
        let left = (i64::from(target.x) - i64::from(bounds.x)) as u32;
        let top = (i64::from(target.y) - i64::from(bounds.y)) as u32;
        let first_column = left / step;
        let skip = (left - first_column * step) as usize;
        let width = target.width as usize;
        let mut knots =
            Channels::new(((left + target.width - 1) / step + 2 - first_column) as usize);
        // The colours along the grid rows above and below the current row.
        let mut line = |line: &mut Channels, grid_row: u32| {
            gradient.knots(&mut knots, first_column, grid_row, step);
            for (line, knots) in line.0.iter_mut().zip(&knots.0) {
                spread(line, knots, skip, step);
            }
        };
        let mut above = Channels::new(width);
        let mut below = Channels::new(width);
        let mut held = None;
        let mut noise = vec![0.0f32; width];
        for local_y in top..top + target.height {
            let grid_row = local_y / step;
            if held != Some(grid_row) {
                if held.is_some_and(|held| held + 1 == grid_row) {
                    std::mem::swap(&mut above, &mut below);
                } else {
                    line(&mut above, grid_row);
                }
                line(&mut below, grid_row + 1);
                held = Some(grid_row);
            }
            // Interleaved gradient noise avoids the periodic diagonal stripes
            // of a 4-pixel XOR pattern on large smooth gradients.
            let noise_row = 0.005_837_15 * local_y as f32;
            for (noise, x) in noise.iter_mut().zip(left as i32..) {
                // `f32::fract` is a library call on a CPU that has no
                // rounding instruction.
                let fract = |value: f32| value - ((value - 0.5 + ROUND) - ROUND);
                let value = fract(52.982_918 * fract(0.067_110_56 * x as f32 + noise_row));
                *noise = value.min(0.999) - 0.5;
            }
            let down = (local_y % step) as f32 / step as f32;
            let y = target.y as usize + (local_y - top) as usize;
            let start = y * dst_stride as usize + target.x as usize;
            let output = &mut dst[start..start + width];
            // A channel at a time, so each loop has few enough inputs to
            // vectorize.
            output.fill(0xff);
            for (above, below) in above.0.iter().zip(&below.0) {
                let colors = above.iter().zip(below).zip(&noise);
                for (pixel, ((&above, &below), &noise)) in output.iter_mut().zip(colors) {
                    let value = above + (below - above) * down + noise;
                    *pixel = *pixel << 8 | round_byte(value);
                }
            }
        }
    }
}

/// Interpolates between `knots` `step` pixels apart, from pixel `skip` on.
fn spread(line: &mut [f32], knots: &[f32], skip: usize, step: u32) {
    let part = 1.0 / step as f32;
    for (value, x) in line.iter_mut().zip(skip as u32..) {
        let knot = (x / step) as usize;
        let (from, to) = (knots[knot], knots[knot + 1]);
        *value = from + (to - from) * part * (x % step) as f32;
    }
}

/// Pixels between computed gradient colours: at most 1/128 of the shorter
/// side, where interpolating is off by a small fraction of one colour level.
fn grid_step(bounds: Rect) -> u32 {
    match bounds.width.min(bounds.height) {
        1024.. => 8,
        512.. => 4,
        256.. => 2,
        _ => 1,
    }
}

/// Red, green, and blue of a row, a channel per slice so loops vectorize.
struct Channels([Vec<f32>; 3]);

impl Channels {
    fn new(length: usize) -> Self {
        Self(std::array::from_fn(|_| vec![0.0; length]))
    }
}

/// A preset's gradients laid out over a rectangle.
struct Gradient {
    direction: (f32, f32),
    scale: (f32, f32),
    start: [f32; 3],
    end: [f32; 3],
    radials: &'static [RadialStop],
}

impl Gradient {
    fn new(preset: ProceduralWallpaper, bounds: Rect) -> Self {
        let (angle, start, end, radials) = preset.params();
        let angle = angle.to_radians();
        let (ux, uy) = (angle.sin(), -angle.cos());
        let span = (ux.abs() + uy.abs()).max(1e-5);
        Self {
            direction: (ux / span, uy / span),
            scale: (1.0 / bounds.width as f32, 1.0 / bounds.height as f32),
            start: start.map(f32::from),
            end: end.map(f32::from),
            radials,
        }
    }

    /// The colours of grid row `row` from grid column `first` on.
    fn knots(&self, output: &mut Channels, first: u32, row: u32, step: u32) {
        let v = ((row * step) as f32 + 0.5) * self.scale.1;
        let [red, green, blue] = &mut output.0;
        for (((red, green), blue), column) in red.iter_mut().zip(green).zip(blue).zip(first..) {
            let u = ((column * step) as f32 + 0.5) * self.scale.0;
            [*red, *green, *blue] = self.color(u, v);
        }
    }

    fn color(&self, u: f32, v: f32) -> [f32; 3] {
        let (ux, uy) = self.direction;
        let t = ((u - 0.5) * ux + (v - 0.5) * uy + 0.5).clamp(0.0, 1.0);
        let mut color: [f32; 3] =
            std::array::from_fn(|i| self.start[i] + (self.end[i] - self.start[i]) * t);
        for radial in self.radials.iter().rev() {
            let dx = (u - radial.cx) / radial.rx;
            let dy = (v - radial.cy) / radial.ry;
            let r = (1.0 - (dx * dx + dy * dy).sqrt() / 0.72).clamp(0.0, 1.0);
            let alpha = r * r * (3.0 - 2.0 * r);
            for (channel, &target) in color.iter_mut().zip(&radial.rgb) {
                *channel += (f32::from(target) - *channel) * alpha;
            }
        }
        color
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Canvas;

    /// Colours interpolated on the grid are those of the exact gradients,
    /// give or take the dither falling the other way.
    #[test]
    fn the_grid_keeps_the_gradients() {
        for (width, height) in [(1920, 1080), (390, 844), (300, 260), (64, 40)] {
            for preset in [
                ProceduralWallpaper::Aurora,
                ProceduralWallpaper::Midnight,
                ProceduralWallpaper::Dusk,
                ProceduralWallpaper::Ember,
                ProceduralWallpaper::Snow,
            ] {
                let bounds = Rect {
                    x: 0,
                    y: 0,
                    width,
                    height,
                };
                let gradient = Gradient::new(preset, bounds);
                let pixels = preset.render(width, height);
                for (y, row) in (0..height).zip(pixels.chunks_exact(width as usize)) {
                    for (x, &pixel) in (0..width).zip(row).step_by(7) {
                        let exact = gradient.color(
                            (x as f32 + 0.5) / width as f32,
                            (y as f32 + 0.5) / height as f32,
                        );
                        for (shift, exact) in [16, 8, 0].into_iter().zip(exact) {
                            let shown = ((pixel >> shift) & 255) as f32;
                            // The dither moves a colour by up to one level.
                            assert!(
                                (shown - exact).abs() < 1.1,
                                "{preset:?} {width}x{height} at ({x}, {y}): {shown} for {exact}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn partial_damage_evaluation_is_bit_identical_to_full_render() {
        let presets = [
            ProceduralWallpaper::Aurora,
            ProceduralWallpaper::Midnight,
            ProceduralWallpaper::Dusk,
            ProceduralWallpaper::Ember,
            ProceduralWallpaper::Snow,
        ];
        for (w, h) in [(80, 48), (700, 520)] {
            let clip = Rect {
                x: 13,
                y: 9,
                width: 29,
                height: 21,
            };
            let bounds = Rect {
                x: 0,
                y: 0,
                width: w,
                height: h,
            };
            for preset in presets {
                let full = preset.render(w, h);
                let mut partial = vec![0u32; (w * h) as usize];
                let mut canvas = Canvas::new(&mut partial, w, h);
                canvas.set_clip(clip);
                canvas.procedural_wallpaper(preset, bounds);
                for y in 0..h as i32 {
                    for x in 0..w as i32 {
                        let idx = y as usize * w as usize + x as usize;
                        let inside = x >= clip.x
                            && x < clip.x + clip.width as i32
                            && y >= clip.y
                            && y < clip.y + clip.height as i32;
                        if inside {
                            assert_eq!(partial[idx], full[idx], "{preset:?} at ({x}, {y})");
                        } else {
                            assert_eq!(partial[idx], 0, "outside clip untouched at ({x}, {y})");
                        }
                    }
                }
            }
        }
    }
}
