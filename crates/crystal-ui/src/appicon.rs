//! App logos: the PNG a desktop entry's `Icon=` names, found in the hicolor
//! icon theme or the pixmaps directory, decoded once and kept at a small
//! fixed size. SVG-only icons have no logo; callers draw the app's glyph
//! (`crate::icon::app_glyph`) instead.

use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Logos are stored at most this many pixels on a side: enough for a 24px
/// taskbar icon at scale 2.
pub const LOGO_PIXELS: u32 = 48;

/// Theme sizes to try, best first: the smallest at least [`LOGO_PIXELS`],
/// then larger, then smaller.
const SIZES: [&str; 12] = [
    "48x48", "64x64", "72x72", "96x96", "128x128", "256x256", "512x512", "44x44", "32x32", "24x24",
    "22x22", "16x16",
];

/// A decoded logo: premultiplied ARGB, shared between widget trees.
#[derive(Clone, Debug)]
pub struct AppLogo {
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<[u32]>,
}

impl PartialEq for AppLogo {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.pixels, &other.pixels)
    }
}

/// The base directories icon themes live in (the XDG icon theme spec).
fn icon_bases() -> Vec<PathBuf> {
    let mut bases = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(home) = &home {
        bases.push(home.join(".icons"));
    }
    match std::env::var_os("XDG_DATA_HOME") {
        Some(data) => bases.push(PathBuf::from(data).join("icons")),
        None => bases.extend(home.map(|home| home.join(".local/share/icons"))),
    }
    let data_dirs =
        std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    bases.extend(std::env::split_paths(&data_dirs).map(|dir| dir.join("icons")));
    bases.push(PathBuf::from("/usr/share/pixmaps"));
    bases
}

/// The PNG file for `icon` (an `Icon=` value), if there is one.
pub fn find_png(icon: &str) -> Option<PathBuf> {
    find_png_in(icon, &icon_bases())
}

fn find_png_in(icon: &str, bases: &[PathBuf]) -> Option<PathBuf> {
    let icon = icon.trim();
    if icon.is_empty() {
        return None;
    }
    if icon.starts_with('/') {
        let path = PathBuf::from(icon);
        let png = path.extension().is_some_and(|ext| ext == "png");
        return (png && path.is_file()).then_some(path);
    }
    // A bare name may not reach outside the theme directories.
    if icon.contains('/') {
        return None;
    }
    let file = format!("{icon}.png");
    for size in SIZES {
        for base in bases {
            let path = base.join("hicolor").join(size).join("apps").join(&file);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    bases
        .iter()
        .map(|base| base.join(&file))
        .find(|path| path.is_file())
}

/// Decodes the logo for `icon`, scaled down to fit [`LOGO_PIXELS`].
pub fn load(icon: &str) -> Option<AppLogo> {
    from_file(&find_png(icon)?)
}

fn from_file(path: &Path) -> Option<AppLogo> {
    // Refuse oversized files before decoding (a 512px RGBA PNG is ~100 KB).
    if std::fs::metadata(path).ok()?.len() > 4 * 1024 * 1024 {
        return None;
    }
    let image = crystal_renderer::open_png(path).ok()?;
    if image.width == 0 || image.height == 0 {
        return None;
    }
    let scale = (LOGO_PIXELS as f32 / image.width.max(image.height) as f32).min(1.0);
    let width = ((image.width as f32 * scale).round() as u32).max(1);
    let height = ((image.height as f32 * scale).round() as u32).max(1);
    let pixels = if (width, height) == (image.width, image.height) {
        image.pixels
    } else {
        crystal_renderer::downscale_argb_box(
            &image.pixels,
            image.width,
            image.height,
            width,
            height,
        )
    };
    Some(AppLogo {
        width,
        height,
        pixels: pixels.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_preferred_hicolor_size_then_pixmaps() {
        let root = std::env::temp_dir().join(format!("crystal-appicon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let theme = root.join("icons");
        for size in ["16x16", "48x48", "256x256"] {
            let dir = theme.join("hicolor").join(size).join("apps");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("demo.png"), b"").unwrap();
        }
        let pixmaps = root.join("pixmaps");
        std::fs::create_dir_all(&pixmaps).unwrap();
        std::fs::write(pixmaps.join("other.png"), b"").unwrap();
        let bases = [theme.clone(), pixmaps.clone()];
        assert_eq!(
            find_png_in("demo", &bases),
            Some(theme.join("hicolor/48x48/apps/demo.png"))
        );
        assert_eq!(
            find_png_in("other", &bases),
            Some(pixmaps.join("other.png"))
        );
        assert_eq!(find_png_in("missing", &bases), None);
        assert_eq!(find_png_in("../pixmaps/other", &bases), None);
        let absolute = pixmaps.join("other.png");
        assert_eq!(
            find_png_in(absolute.to_str().unwrap(), &bases),
            Some(absolute.clone())
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
