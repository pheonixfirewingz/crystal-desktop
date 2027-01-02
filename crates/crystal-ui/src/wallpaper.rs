//! Wallpapers: Crystal's six built-in presets (`aurora`, `midnight`, `dusk`,
//! `ember`, `snow`, `nebula`), plus custom pictures (any format `crystal-image` reads),
//! shrunk to screen size as they load.

use crystal_config::WallpaperPreset;
use crystal_image::ArgbImage;
use crystal_renderer::ProceduralWallpaper;
use std::path::{Path, PathBuf};

/// Largest wallpaper file read.
const MAX_FILE: u64 = 128 * 1024 * 1024;
/// Most pixels a wallpaper keeps once shrunk (two 4K screens' worth).
const MAX_PIXELS: usize = 16 * 1024 * 1024;
/// Most pixels a picture other than a plain PNG may have, since those are
/// decoded whole before they shrink (an 8K picture fits).
const MAX_SOURCE_PIXELS: usize = 40 * 1000 * 1000;

/// The wallpaper `configured` names at `width`×`height`. A custom picture
/// that cannot be loaded gives Aurora; [`load`] also says why.
pub fn pixels(width: u32, height: u32, configured: &str) -> Vec<u32> {
    load(width, height, configured).0
}

/// [`pixels`], and why a custom picture could not be loaded, as a
/// sentence to show the user.
pub fn load(width: u32, height: u32, configured: &str) -> (Vec<u32>, Option<String>) {
    let width = width.max(1);
    let height = height.max(1);
    let Some(preset) = WallpaperPreset::parse(configured) else {
        let path = expand_home(configured);
        return match open_picture(&path, width, height) {
            Ok(image) => (cover_opaque(&image, width, height, 0x05_070c), None),
            Err(error) => {
                eprintln!(
                    "crystal-shell: cannot load wallpaper {}: {error}",
                    path.display()
                );
                let name = path.file_name().map_or_else(
                    || path.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                );
                (
                    ProceduralWallpaper::Aurora.render(width, height),
                    Some(format!("The wallpaper {name} could not be shown: {error}.")),
                )
            }
        };
    };
    let pixels = match preset {
        WallpaperPreset::Aurora => ProceduralWallpaper::Aurora.render(width, height),
        WallpaperPreset::Midnight => ProceduralWallpaper::Midnight.render(width, height),
        WallpaperPreset::Dusk => ProceduralWallpaper::Dusk.render(width, height),
        WallpaperPreset::Ember => ProceduralWallpaper::Ember.render(width, height),
        WallpaperPreset::Snow => ProceduralWallpaper::Snow.render(width, height),
        WallpaperPreset::Nebula => load_nebula(width, height)
            .unwrap_or_else(|| ProceduralWallpaper::Midnight.render(width, height)),
    };
    (pixels, None)
}

/// Reads the picture at `path` (a regular file under [`MAX_FILE`]) and
/// shrinks it to cover `width`×`height`.
fn open_picture(path: &Path, width: u32, height: u32) -> std::io::Result<ArgbImage> {
    open_picture_sized(path, width, height).map(|(image, _)| image)
}

/// [`open_picture`], with the size the file declares (before any
/// orientation is applied).
pub(crate) fn open_picture_sized(
    path: &Path,
    width: u32,
    height: u32,
) -> std::io::Result<(ArgbImage, (u32, u32))> {
    use std::io::Read;
    let file = std::fs::File::open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "it is not a file",
        ));
    }
    if metadata.len() > MAX_FILE {
        return Err(std::io::Error::new(
            std::io::ErrorKind::FileTooLarge,
            "the file is larger than 128 MB",
        ));
    }
    let mut data = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_FILE).read_to_end(&mut data)?;
    let image = crystal_image::decode_picture_to_cover(
        &data,
        width,
        height,
        MAX_PIXELS,
        MAX_SOURCE_PIXELS,
    )?;
    let declared = crystal_image::picture_size(&data).unwrap_or((image.width, image.height));
    Ok((image, declared))
}

/// `value` with a leading `~/` replaced by the home directory.
pub fn expand_home(value: &str) -> PathBuf {
    if let Some(relative) = value.strip_prefix("~/")
        && let Some(home) = crystal_sys::dirs::home()
    {
        return home.join(relative);
    }
    PathBuf::from(value)
}

fn nebula_candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(dir) = std::env::var_os("CRYSTAL_DATA_DIR") {
        paths.push(PathBuf::from(dir).join("wallpaper.png"));
    }
    if let Some(data_home) = crystal_sys::dirs::data_home() {
        paths.push(data_home.join("crystal/wallpaper.png"));
    }
    for dir in crystal_sys::dirs::data_dirs() {
        paths.push(dir.join("crystal/wallpaper.png"));
    }
    paths.push(Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/wallpaper.png"));
    paths
}

fn load_nebula(width: u32, height: u32) -> Option<Vec<u32>> {
    for candidate in nebula_candidates() {
        if let Ok(image) = open_picture(&candidate, width, height) {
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
        let fallback = ProceduralWallpaper::Midnight.render(64, 36);
        assert!(mean_luma(&fallback) < 0.25);
        assert_ne!(pixels(64, 36, "nonexistent-path.png"), fallback);
        // Invalid PNG path falls back to Aurora (bright).
        assert!(mean_luma(&pixels(64, 36, "/nonexistent/wallpaper.png")) > 0.65);
    }
}
