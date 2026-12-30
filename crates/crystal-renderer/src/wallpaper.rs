//! On-demand software evaluation of Crystal's five procedural gradient
//! wallpapers (`aurora`, `midnight`, `dusk`, `ember`, `snow`).
//!
//! Evaluating directly into a damaged rectangle avoids keeping a full-screen
//! wallpaper pixel buffer resident on CPU-only sessions while remaining
//! bit-identical to pre-rendered buffers.

use crate::Rect;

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
    pub fn fill_rect(self, dst: &mut [u32], dst_stride: u32, bounds: Rect, target: Rect) {
        if bounds.width == 0 || bounds.height == 0 || target.width == 0 || target.height == 0 {
            return;
        }
        let (angle_deg, start, end, radials) = self.params();
        let rad = angle_deg.to_radians();
        let (ux, uy) = (rad.sin(), -rad.cos());
        let span = (ux.abs() + uy.abs()).max(1e-5);
        let inv_w = 1.0 / bounds.width as f32;
        let inv_h = 1.0 / bounds.height as f32;
        let stride = dst_stride as usize;
        let x_start = target.x;
        let x_end = target.x + target.width as i32;
        let y_start = target.y;
        let y_end = target.y + target.height as i32;
        for y in y_start..y_end {
            let local_y = (i64::from(y) - i64::from(bounds.y)) as u32;
            let v = (local_y as f32 + 0.5) * inv_h;
            let row = y as usize * stride;
            for x in x_start..x_end {
                let local_x = (i64::from(x) - i64::from(bounds.x)) as u32;
                let u = (local_x as f32 + 0.5) * inv_w;
                let t = (((u - 0.5) * ux + (v - 0.5) * uy) / span + 0.5).clamp(0.0, 1.0);
                let mut color = [
                    f32::from(start[0]) + (f32::from(end[0]) - f32::from(start[0])) * t,
                    f32::from(start[1]) + (f32::from(end[1]) - f32::from(start[1])) * t,
                    f32::from(start[2]) + (f32::from(end[2]) - f32::from(start[2])) * t,
                ];
                for radial in radials.iter().rev() {
                    let dx = (u - radial.cx) / radial.rx;
                    let dy = (v - radial.cy) / radial.ry;
                    let dist = (dx * dx + dy * dy).sqrt();
                    let r = (1.0 - dist / 0.72).clamp(0.0, 1.0);
                    let alpha = r * r * (3.0 - 2.0 * r);
                    if alpha > 0.0 {
                        for (channel, &target_c) in color.iter_mut().zip(&radial.rgb) {
                            *channel += (f32::from(target_c) - *channel) * alpha;
                        }
                    }
                }
                // Interleaved gradient noise avoids the periodic diagonal stripes
                // of a 4-pixel XOR pattern on large smooth gradients.
                let ign = (52.982_918
                    * (0.067_110_56 * local_x as f32 + 0.005_837_15 * local_y as f32).fract())
                .fract();
                let dither = ign - 0.5;
                let ch = |value: f32| (value + dither).round().clamp(0.0, 255.0) as u32;
                dst[row + x as usize] =
                    0xff00_0000 | (ch(color[0]) << 16) | (ch(color[1]) << 8) | ch(color[2]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Canvas;

    #[test]
    fn partial_damage_evaluation_is_bit_identical_to_full_render() {
        let presets = [
            ProceduralWallpaper::Aurora,
            ProceduralWallpaper::Midnight,
            ProceduralWallpaper::Dusk,
            ProceduralWallpaper::Ember,
            ProceduralWallpaper::Snow,
        ];
        let (w, h) = (80, 48);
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
