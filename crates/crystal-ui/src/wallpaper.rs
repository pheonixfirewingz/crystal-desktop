//! Wallpapers: Crystal's six built-in presets (`aurora`, `midnight`, `dusk`,
//! `ember`, `snow`, `nebula`) matching `web-demo/style.css`, plus custom PNGs.

use crystal_config::WallpaperPreset;
use crystal_renderer::ArgbImage;
use std::path::{Path, PathBuf};

pub fn pixels(width: u32, height: u32, configured: &str) -> Vec<u32> {
    let width = width.max(1);
    let height = height.max(1);
    match WallpaperPreset::parse(configured) {
        Some(WallpaperPreset::Aurora) => gradient(
            width,
            height,
            160.0,
            &[231, 236, 250],
            &[244, 238, 246],
            &AURORA_RADIALS,
        ),
        Some(WallpaperPreset::Midnight) => gradient(
            width,
            height,
            160.0,
            &[11, 15, 34],
            &[22, 12, 28],
            &MIDNIGHT_RADIALS,
        ),
        Some(WallpaperPreset::Dusk) => gradient(
            width,
            height,
            200.0,
            &[241, 231, 251],
            &[251, 233, 225],
            &DUSK_RADIALS,
        ),
        Some(WallpaperPreset::Ember) => gradient(
            width,
            height,
            200.0,
            &[18, 13, 31],
            &[28, 15, 16],
            &EMBER_RADIALS,
        ),
        Some(WallpaperPreset::Snow) => gradient(
            width,
            height,
            170.0,
            &[247, 249, 253],
            &[238, 242, 248],
            &SNOW_RADIALS,
        ),
        Some(WallpaperPreset::Nebula) => load_nebula(width, height).unwrap_or_else(|| {
            gradient(
                width,
                height,
                160.0,
                &[11, 15, 34],
                &[22, 12, 28],
                &MIDNIGHT_RADIALS,
            )
        }),
        None => {
            let path = expand_home(configured);
            match crystal_renderer::open_png(&path) {
                Ok(image) => cover_opaque(&image, width, height, 0x05_070c),
                Err(error) => {
                    eprintln!(
                        "crystal-shell: cannot load wallpaper {}: {error}",
                        path.display()
                    );
                    gradient(
                        width,
                        height,
                        160.0,
                        &[231, 236, 250],
                        &[244, 238, 246],
                        &AURORA_RADIALS,
                    )
                }
            }
        }
    }
}

/// `value` with a leading `~/` replaced by the home directory.
pub fn expand_home(value: &str) -> PathBuf {
    if let Some(relative) = value.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(relative);
    }
    PathBuf::from(value)
}

fn nebula_candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(dir) = std::env::var_os("CRYSTAL_DATA_DIR") {
        paths.push(PathBuf::from(dir).join("wallpaper.png"));
    }
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        paths.push(PathBuf::from(data_home).join("crystal/wallpaper.png"));
    } else if let Some(home) = std::env::var_os("HOME") {
        paths.push(PathBuf::from(home).join(".local/share/crystal/wallpaper.png"));
    }
    let data_dirs =
        std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".to_owned());
    for dir in data_dirs.split(':').filter(|entry| !entry.is_empty()) {
        paths.push(PathBuf::from(dir).join("crystal/wallpaper.png"));
    }
    paths.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web-demo/wallpaper.png"));
    paths
}

fn load_nebula(width: u32, height: u32) -> Option<Vec<u32>> {
    for candidate in nebula_candidates() {
        if let Ok(image) = crystal_renderer::open_png(&candidate) {
            return Some(cover_opaque(&image, width, height, 0x05_070c));
        }
    }
    None
}

fn cover_opaque(image: &ArgbImage, width: u32, height: u32, bg_rgb: u32) -> Vec<u32> {
    let bg = 0xff00_0000 | (bg_rgb & 0xff_ffff);
    let mut scaled = crystal_renderer::scale_argb_cover(image, width, height);
    for pixel in &mut scaled {
        let a = *pixel >> 24;
        if a < 255 {
            *pixel = crystal_renderer::over(bg, *pixel);
        }
    }
    scaled
}

#[derive(Clone, Copy)]
struct RadialStop {
    rx: f32,
    ry: f32,
    cx: f32,
    cy: f32,
    rgb: [u8; 3],
}

// Ordered matching CSS `web-demo/style.css` (first entry sits on top).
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

fn gradient(
    width: u32,
    height: u32,
    angle_deg: f32,
    start: &[u8; 3],
    end: &[u8; 3],
    radials: &[RadialStop],
) -> Vec<u32> {
    let rad = angle_deg.to_radians();
    let (ux, uy) = (rad.sin(), -rad.cos());
    let span = (ux.abs() + uy.abs()).max(1e-5);
    let inv_w = 1.0 / width as f32;
    let inv_h = 1.0 / height as f32;
    let mut pixels = Vec::with_capacity(width as usize * height as usize);
    for y in 0..height {
        let v = (y as f32 + 0.5) * inv_h;
        for x in 0..width {
            let u = (x as f32 + 0.5) * inv_w;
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
                let alpha = (1.0 - dist / 0.70).clamp(0.0, 1.0);
                if alpha > 0.0 {
                    for (channel, &target) in color.iter_mut().zip(&radial.rgb) {
                        *channel += (f32::from(target) - *channel) * alpha;
                    }
                }
            }
            let dither = ((x ^ y) & 3) as f32 * 0.5 - 0.75;
            let ch = |value: f32| (value + dither).clamp(0.0, 255.0) as u32;
            pixels.push(0xff00_0000 | (ch(color[0]) << 16) | (ch(color[1]) << 8) | ch(color[2]));
        }
    }
    pixels
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystal_renderer::{Side, Tokens, rgb_luma};

    fn mean_luma(pixels: &[u32]) -> f32 {
        let sum: f64 = pixels
            .iter()
            .map(|&pixel| {
                f64::from(rgb_luma([
                    ((pixel >> 16) & 255) as u8,
                    ((pixel >> 8) & 255) as u8,
                    (pixel & 255) as u8,
                ]))
            })
            .sum();
        (sum / pixels.len().max(1) as f64) as f32
    }

    #[test]
    fn all_six_wallpapers_are_deterministic_opaque_and_on_expected_side() {
        for (name, expected_side, min_l, max_l) in [
            ("aurora", Side::Bright, 0.65, 1.0),
            ("midnight", Side::Dim, 0.0, 0.25),
            ("dusk", Side::Bright, 0.65, 1.0),
            ("ember", Side::Dim, 0.0, 0.25),
            ("snow", Side::Bright, 0.85, 1.0),
            ("nebula", Side::Dim, 0.0, 0.25),
        ] {
            let px = pixels(64, 36, name);
            assert_eq!(px, pixels(64, 36, name), "{name} deterministic");
            assert!(px.iter().all(|pixel| pixel >> 24 == 255), "{name} opaque");
            let luma = mean_luma(&px);
            assert!(
                luma >= min_l && luma <= max_l,
                "{name} mean luma {luma} not in [{min_l}, {max_l}]"
            );
            let derived = Tokens::derive(luma, None, None, true);
            assert_eq!(derived.side, expected_side, "{name} side");
            // The compositor themes clients from this constant until the
            // wallpaper surface arrives; it must match what is drawn.
            let nominal = crystal_config::WallpaperPreset::parse(name)
                .expect("preset")
                .nominal_luma();
            assert!(
                (nominal - luma).abs() < 0.01,
                "{name} nominal luma {nominal} drifted from measured {luma}"
            );
        }
    }

    #[test]
    fn nebula_falls_back_to_midnight_without_png() {
        let fallback = gradient(
            64,
            36,
            160.0,
            &[11, 15, 34],
            &[22, 12, 28],
            &MIDNIGHT_RADIALS,
        );
        assert!(mean_luma(&fallback) < 0.25);
        assert_ne!(pixels(64, 36, "nonexistent-path.png"), fallback);
        // Invalid PNG path falls back to Aurora (bright).
        assert!(mean_luma(&pixels(64, 36, "/nonexistent/wallpaper.png")) > 0.65);
    }
}
