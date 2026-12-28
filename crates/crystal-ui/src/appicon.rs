//! App logos: icons from XDG icon themes (PNG, ICO, and SVG via
//! `rsvg-convert`), `.desktop` / `.flatpakref` files, Windows PE executables
//! (`.exe`), `.ico` files, and AppImages, decoded once and kept at a small
//! fixed size. When no icon file can be decoded, callers draw the app's glyph
//! (`crate::icon::app_glyph`) instead.

use crate::runner::Runner;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

mod theme_cache;

/// Logos are stored at most this many pixels on a side: enough for a 24px
/// taskbar icon at scale 2.
pub const LOGO_PIXELS: u32 = 48;

/// Maximum encoded icon payload read from disk or extracted from a binary.
const MAX_ICON_BYTES: usize = 4 * 1024 * 1024;
const MAX_TEXT_FILE: u64 = 64 * 1024;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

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
    let home = crystal_sys::dirs::home();
    if let Some(home) = &home {
        bases.push(home.join(".icons"));
    }
    bases.extend(crystal_sys::dirs::data_home().map(|data| data.join("icons")));
    if let Some(home) = &home {
        bases.push(home.join(".local/share/flatpak/exports/share/icons"));
    }
    bases.extend(
        crystal_sys::dirs::data_dirs()
            .into_iter()
            .map(|dir| dir.join("icons")),
    );
    let system_flatpak = PathBuf::from("/var/lib/flatpak/exports/share/icons");
    if !bases.contains(&system_flatpak) {
        bases.push(system_flatpak);
    }
    bases.push(PathBuf::from("/usr/share/pixmaps"));
    bases
}

/// Theme categories to search inside each icon theme directory.
const CATEGORIES: [&str; 6] = [
    "apps",
    "status",
    "categories",
    "places",
    "devices",
    "mimetypes",
];

/// Strips a redundant `.png`, `.ico`, or `.svg` extension from a bare theme
/// icon name (some `.desktop` entries write `Icon=foo.png`).
fn strip_icon_ext(icon: &str) -> &str {
    for ext in [".png", ".PNG", ".svg", ".SVG", ".ico", ".ICO"] {
        if let Some(stem) = icon.strip_suffix(ext)
            && !stem.is_empty()
        {
            return stem;
        }
    }
    icon
}

/// Non-`hicolor` icon theme directories directly under `base` (bounded so a
/// cluttered directory never stalls discovery).
fn other_themes(base: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    let mut themes = Vec::new();
    for entry in entries.flatten().take(32) {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if matches!(name, "hicolor" | "default" | "locolor")
            || name.to_ascii_lowercase().contains("cursor")
        {
            continue;
        }
        if path.is_dir() {
            themes.push(path);
        }
    }
    themes.sort();
    themes
}

/// One icon theme directory as seen by a single lookup.
enum Theme {
    /// Not there: nothing to look at.
    Missing,
    /// Its `icon-theme.cache` listed the directories holding the icon.
    Indexed {
        root: PathBuf,
        hits: Vec<(String, u16)>,
    },
    /// No usable cache: look with `stat`.
    Unindexed(PathBuf),
}

impl Theme {
    fn open(root: PathBuf, stem: &str) -> Self {
        if let Some(hits) = theme_cache::lookup(&root, stem) {
            return Self::Indexed { root, hits };
        }
        if root.is_dir() {
            Self::Unindexed(root)
        } else {
            Self::Missing
        }
    }

    /// `root/dir/file`, when it exists. With a cache only a listed file is
    /// checked, so a miss costs no system call.
    fn find(&self, dir: &str, file: &str, suffix: u16) -> Option<PathBuf> {
        let root = match self {
            Self::Missing => return None,
            Self::Indexed { root, hits } => {
                if !hits.iter().any(|(d, f)| f & suffix != 0 && d == dir) {
                    return None;
                }
                root
            }
            Self::Unindexed(root) => root,
        };
        let path = root.join(dir).join(file);
        path.is_file().then_some(path)
    }
}

/// The themes one lookup searches: `hicolor` in each base, then the other
/// themes in each base (opened only when `hicolor` misses). Shared by the
/// PNG and SVG passes.
struct Themes<'a> {
    stem: &'a str,
    bases: &'a [PathBuf],
    hicolor: Vec<Theme>,
    others: std::cell::OnceCell<Vec<Theme>>,
}

impl<'a> Themes<'a> {
    fn open(stem: &'a str, bases: &'a [PathBuf]) -> Self {
        Self {
            stem,
            bases,
            hicolor: bases
                .iter()
                .map(|base| Theme::open(base.join("hicolor"), stem))
                .collect(),
            others: std::cell::OnceCell::new(),
        }
    }

    fn others(&self) -> &[Theme] {
        self.others.get_or_init(|| {
            self.bases
                .iter()
                .flat_map(|base| other_themes(base))
                .map(|theme| Theme::open(theme, self.stem))
                .collect()
        })
    }
}

/// A bare theme icon name to look up, or the result for an absolute path.
enum Request<'a> {
    Name(&'a str),
    Done(Option<PathBuf>),
}

fn request<'a>(icon: &'a str, extensions: &[&str]) -> Request<'a> {
    let icon = icon.trim();
    if icon.is_empty() {
        return Request::Done(None);
    }
    if icon.starts_with('/') {
        let path = PathBuf::from(icon);
        let supported = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| extensions.iter().any(|e| ext.eq_ignore_ascii_case(e)));
        return Request::Done((supported && path.is_file()).then_some(path));
    }
    // A bare name may not reach outside the theme directories.
    if icon.contains('/') {
        return Request::Done(None);
    }
    Request::Name(strip_icon_ext(icon))
}

#[cfg(test)]
fn find_png_in(icon: &str, bases: &[PathBuf]) -> Option<PathBuf> {
    match request(icon, &["png", "ico"]) {
        Request::Done(found) => found,
        Request::Name(stem) => find_png(stem, bases, &Themes::open(stem, bases)),
    }
}

fn find_png(stem: &str, bases: &[PathBuf], themes: &Themes<'_>) -> Option<PathBuf> {
    let file = format!("{stem}.png");
    for size in SIZES {
        for theme in &themes.hicolor {
            for category in CATEGORIES {
                if let Some(path) = theme.find(
                    &format!("{size}/{category}"),
                    &file,
                    theme_cache::HAS_SUFFIX_PNG,
                ) {
                    return Some(path);
                }
            }
        }
    }
    for base in bases {
        let candidate = base.join(&file);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for theme in themes.others() {
        for size in SIZES {
            for category in ["apps", "status", "categories"] {
                if let Some(path) = theme.find(
                    &format!("{size}/{category}"),
                    &file,
                    theme_cache::HAS_SUFFIX_PNG,
                ) {
                    return Some(path);
                }
            }
        }
    }
    None
}

/// Finds a PNG, ICO, or SVG icon file for `icon` in `bases` (preferring PNG/ICO
/// over SVG so raster icons decode with zero subprocess overhead). Themes
/// with an `icon-theme.cache` are searched through it.
fn find_icon_in(icon: &str, bases: &[PathBuf]) -> Option<PathBuf> {
    let stem = match request(icon, &["png", "ico", "svg"]) {
        Request::Done(found) => return found,
        Request::Name(stem) => stem,
    };
    let themes = Themes::open(stem, bases);
    if let Some(png) = find_png(stem, bases, &themes) {
        return Some(png);
    }
    let svg = format!("{stem}.svg");
    let suffix = theme_cache::HAS_SUFFIX_SVG;
    for theme in &themes.hicolor {
        for category in CATEGORIES {
            if let Some(path) = theme.find(&format!("scalable/{category}"), &svg, suffix) {
                return Some(path);
            }
        }
    }
    for base in bases {
        let candidate = base.join(&svg);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for theme in themes.others() {
        for subdir in ["scalable", "apps/scalable", "64x64", "48x48"] {
            for category in ["apps", "status", "categories"] {
                if let Some(path) = theme.find(&format!("{subdir}/{category}"), &svg, suffix) {
                    return Some(path);
                }
            }
        }
        if let Some(path) = theme.find("apps/scalable", &svg, suffix) {
            return Some(path);
        }
    }
    None
}

/// Decodes the logo for `icon`, scaled down to fit [`LOGO_PIXELS`].
pub fn load(icon: &str) -> Option<AppLogo> {
    load_with_file(icon).map(|(logo, _)| logo)
}

/// Like [`load`], with the file the logo came from.
pub fn load_with_file(icon: &str) -> Option<(AppLogo, IconFile)> {
    let path = find_icon_in(icon, &icon_bases())?;
    // Identified before it is read: a file replaced in between counts as
    // changed.
    let file = IconFile::of(path)?;
    from_file(&file.path).map(|logo| (logo, file))
}

/// An icon file as it was when its logo was loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IconFile {
    path: PathBuf,
    modified: Option<std::time::SystemTime>,
    len: u64,
}

impl IconFile {
    fn of(path: PathBuf) -> Option<Self> {
        let metadata = std::fs::metadata(&path).ok()?;
        Some(Self {
            path,
            modified: metadata.modified().ok(),
            len: metadata.len(),
        })
    }

    /// Whether the file is still there with the same size and time.
    pub fn is_current(&self) -> bool {
        Self::of(self.path.clone()).as_ref() == Some(self)
    }
}

/// Decodes `icon` searching `theme_path` (from a StatusNotifierItem's
/// `IconThemePath`) before the standard XDG icon directories.
pub fn load_with_theme_path(icon: &str, theme_path: Option<&str>) -> Option<AppLogo> {
    let mut bases = Vec::new();
    if let Some(dir) = theme_path.map(str::trim).filter(|dir| dir.starts_with('/')) {
        bases.push(PathBuf::from(dir));
    }
    bases.extend(icon_bases());
    let path = find_icon_in(icon, &bases)?;
    from_file(&path)
}

/// Extracts or looks up the logo for a program file recognized by [`Runner`].
/// Never executes `path`.
pub fn for_program(runner: Runner<'_>, path: &Path) -> Option<AppLogo> {
    let cached = || path.to_str().and_then(load_cached_pin_logo);
    match runner {
        Runner::Desktop => {
            let text = read_bounded_string(path, MAX_TEXT_FILE)?;
            let entry = crate::apps::parse_desktop_entry(&text)?;
            entry
                .icon
                .as_deref()
                .and_then(|icon| load_icon_value(icon, path.parent()))
                .or_else(|| {
                    entry
                        .command
                        .first()
                        .filter(|cmd| cmd.starts_with('/'))
                        .and_then(|cmd| load_cached_pin_logo(cmd))
                })
                .or_else(cached)
                .or_else(|| load_by_stem(path))
        }
        Runner::Flatpak => {
            let text = read_bounded_string(path, MAX_TEXT_FILE)?;
            let (name, icon) = parse_flatpakref_icon(&text);
            icon.and_then(|icon| load_icon_value(icon, path.parent()))
                .or_else(|| name.and_then(load))
                .or_else(|| name.and_then(|n| load_cached_pin_logo(&format!("flatpak:{n}"))))
                .or_else(cached)
                .or_else(|| load_by_stem(path))
        }
        Runner::AppImage => from_appimage(path)
            .or_else(cached)
            .or_else(|| load_by_stem(path)),
        Runner::Custom(_) => from_pe_file(path)
            .or_else(cached)
            .or_else(|| load_by_stem(path)),
        Runner::Native => from_pe_file(path)
            .or_else(cached)
            .or_else(|| load_by_stem(path)),
    }
}

fn load_icon_value(icon: &str, base_dir: Option<&Path>) -> Option<AppLogo> {
    let icon = icon.trim();
    if icon.is_empty() {
        return None;
    }
    if let Some(logo) = load(icon) {
        return Some(logo);
    }
    if !icon.starts_with('/')
        && let Some(dir) = base_dir
    {
        let candidate = dir.join(icon);
        if candidate.is_file() {
            return from_file(&candidate);
        }
    }
    None
}

fn load_by_stem(path: &Path) -> Option<AppLogo> {
    let stem = path.file_stem()?.to_str()?;
    if stem.is_empty() {
        return None;
    }
    if let Some(logo) = load(stem) {
        return Some(logo);
    }
    let lower = stem.to_ascii_lowercase();
    if lower != stem
        && let Some(logo) = load(&lower)
    {
        return Some(logo);
    }
    let head = lower.split(['-', '_', ' ']).next()?;
    if !head.is_empty() && head != lower {
        return load(head);
    }
    None
}

fn read_bounded_string(path: &Path, limit: u64) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= limit).then_some(text)
}

fn parse_flatpakref_icon(contents: &str) -> (Option<&str>, Option<&str>) {
    let value = |wanted: &str| {
        crystal_config::desktop_entry::group(contents, "Flatpak Ref")
            .filter(|&(key, value)| key == wanted && !value.is_empty())
            .map(|(_, value)| value)
            .last()
    };
    (value("Name"), value("Icon"))
}

/// Decodes an ARGB32 network-byte-order (big-endian `[a, r, g, b]`) pixmap
/// (such as a StatusNotifierItem `IconPixmap`), premultiplying alpha and
/// scaling down to fit [`LOGO_PIXELS`].
pub fn from_argb_be(width: u32, height: u32, bytes: &[u8]) -> Option<AppLogo> {
    if width == 0 || height == 0 || width > 1024 || height > 1024 {
        return None;
    }
    let count = (width as usize).checked_mul(height as usize)?;
    if bytes.len() != count.checked_mul(4)? {
        return None;
    }
    let mut pixels = Vec::with_capacity(count);
    for chunk in bytes.chunks_exact(4) {
        let (a, r, g, b) = (chunk[0], chunk[1], chunk[2], chunk[3]);
        pixels.push(premultiply(r, g, b, a));
    }
    scale_logo(width, height, pixels)
}

/// Decodes an in-memory PNG or Windows `.ico` payload into an [`AppLogo`].
pub fn from_bytes(bytes: &[u8]) -> Option<AppLogo> {
    if bytes.len() > MAX_ICON_BYTES {
        return None;
    }
    if bytes.starts_with(PNG_MAGIC) {
        let image = crystal_renderer::decode_png(Cursor::new(bytes)).ok()?;
        return scale_logo(image.width, image.height, image.pixels);
    }
    decode_ico(bytes)
}

fn from_file(path: &Path) -> Option<AppLogo> {
    // Refuse oversized files before decoding (a 512px RGBA PNG is ~100 KB).
    if std::fs::metadata(path).ok()?.len() > MAX_ICON_BYTES as u64 {
        return None;
    }
    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
    {
        return from_svg_file(path);
    }
    let bytes = std::fs::read(path).ok()?;
    from_bytes(&bytes)
}

/// Rasterizes an SVG icon to [`LOGO_PIXELS`] using `rsvg-convert` when
/// installed. Returns `None` cleanly if `rsvg-convert` is unavailable.
fn from_svg_file(path: &Path) -> Option<AppLogo> {
    let size = LOGO_PIXELS.to_string();
    logo_from_helper(
        Command::new("rsvg-convert")
            .args(["-w", &size, "-h", &size, "--keep-aspect-ratio"])
            .arg(path),
    )
}

/// How long an icon helper (`rsvg-convert`, `unsquashfs`) may run before it
/// is killed: a hostile SVG or a huge AppImage must not hang the caller.
const HELPER_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// Runs `command` and decodes the image it writes to stdout, or `None`
/// when it fails, is missing, or writes more than [`MAX_ICON_BYTES`].
fn logo_from_helper(command: &mut Command) -> Option<AppLogo> {
    from_bytes(&helper_output(command, MAX_ICON_BYTES)?)
}

/// Runs `command` for at most [`HELPER_DEADLINE`] and returns its stdout
/// when it exits successfully having written at most `max` bytes. The child
/// is killed on a timeout or overflow, and always reaped.
fn helper_output(command: &mut Command, max: usize) -> Option<Vec<u8>> {
    use crystal_sys::fd::AsFd;
    let mut child = crystal_sys::process::spawn(
        command
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped()),
    )
    .ok()?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let end = std::time::Instant::now() + HELPER_DEADLINE;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let complete = loop {
        let left = end.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            break false;
        }
        let mut fds = [crystal_sys::poll::PollFd::readable(stdout.as_fd())];
        match crystal_sys::poll::wait(&mut fds, Some(left)) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break false,
        }
        match stdout.read(&mut chunk) {
            Ok(0) => break true,
            Ok(n) if bytes.len() + n > max => break false,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break false,
        }
    };
    drop(stdout);
    if !complete {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    (complete && status.success()).then_some(bytes)
}

fn premultiply(r: u8, g: u8, b: u8, a: u8) -> u32 {
    let alpha = u32::from(a);
    let pr = (u32::from(r) * alpha + 127) / 255;
    let pg = (u32::from(g) * alpha + 127) / 255;
    let pb = (u32::from(b) * alpha + 127) / 255;
    (alpha << 24) | (pr << 16) | (pg << 8) | pb
}

fn scale_logo(src_width: u32, src_height: u32, pixels: Vec<u32>) -> Option<AppLogo> {
    if src_width == 0 || src_height == 0 {
        return None;
    }
    let scale = (LOGO_PIXELS as f32 / src_width.max(src_height) as f32).min(1.0);
    let width = ((src_width as f32 * scale).round() as u32).max(1);
    let height = ((src_height as f32 * scale).round() as u32).max(1);
    let pixels = if (width, height) == (src_width, src_height) {
        pixels
    } else {
        crystal_renderer::downscale_argb_box(&pixels, src_width, src_height, width, height)
    };
    Some(AppLogo {
        width,
        height,
        pixels: pixels.into(),
    })
}

type IconScore = (u8, u32, u16, u32);

/// Score an icon candidate: prefer the smallest icon at least `LOGO_PIXELS`
/// wide, otherwise the largest below it; break ties by higher bit depth.
fn icon_score(width: u32, height: u32, bit_count: u16, bytes: u32) -> IconScore {
    let dim = width.max(height);
    if dim >= LOGO_PIXELS {
        (1, u32::MAX - dim, bit_count, bytes)
    } else {
        (0, dim, bit_count, bytes)
    }
}

fn decode_ico(bytes: &[u8]) -> Option<AppLogo> {
    if bytes.len() < 6 {
        return None;
    }
    let reserved = read_u16(bytes, 0)?;
    let kind = read_u16(bytes, 2)?;
    let count = usize::from(read_u16(bytes, 4)?);
    if reserved != 0 || kind != 1 || count == 0 || count > 256 {
        return None;
    }
    let mut best: Option<(IconScore, usize, usize)> = None;
    for i in 0..count {
        let base = 6 + i * 16;
        if base + 16 > bytes.len() {
            break;
        }
        let w = match bytes[base] {
            0 => 256,
            v => u32::from(v),
        };
        let h = match bytes[base + 1] {
            0 => 256,
            v => u32::from(v),
        };
        let bpp = read_u16(bytes, base + 6)?;
        let size = read_u32(bytes, base + 8)?;
        let offset = read_u32(bytes, base + 12)? as usize;
        let end = offset.checked_add(size as usize)?;
        if end > bytes.len() {
            continue;
        }
        let score = icon_score(w, h, bpp, size);
        if best.is_none_or(|(best_score, _, _)| score > best_score) {
            best = Some((score, offset, end));
        }
    }
    let (_, start, end) = best?;
    decode_icon_payload(&bytes[start..end])
}

fn decode_icon_payload(bytes: &[u8]) -> Option<AppLogo> {
    if bytes.starts_with(PNG_MAGIC) {
        let image = crystal_renderer::decode_png(Cursor::new(bytes)).ok()?;
        return scale_logo(image.width, image.height, image.pixels);
    }
    decode_dib_icon(bytes)
}

/// Decodes a Windows ICO/RT_ICON `BITMAPINFOHEADER` + XOR/AND mask payload.
fn decode_dib_icon(bytes: &[u8]) -> Option<AppLogo> {
    if bytes.len() < 40 {
        return None;
    }
    let header_size = read_u32(bytes, 0)? as usize;
    if header_size < 40 || header_size > bytes.len() {
        return None;
    }
    let raw_w = read_i32(bytes, 4)?;
    let raw_h = read_i32(bytes, 8)?;
    let bit_count = read_u16(bytes, 14)?;
    let compression = read_u32(bytes, 16)?;
    let clr_used = read_u32(bytes, 32)? as usize;
    if compression != 0 || raw_w <= 0 || raw_w > 1024 {
        return None;
    }
    let width = raw_w as u32;
    let bottom_up = raw_h > 0;
    let abs_h = raw_h.unsigned_abs();
    // ICO DIB headers double biHeight to account for the trailing AND mask.
    let height = if abs_h >= 2 { abs_h / 2 } else { abs_h };
    if height == 0 || height > 1024 {
        return None;
    }
    let palette_entries = match bit_count {
        1 | 4 | 8 => {
            if clr_used > 0 {
                clr_used.min(256)
            } else {
                1usize << bit_count
            }
        }
        24 | 32 => 0,
        _ => return None,
    };
    let palette_offset = header_size;
    let pixel_offset = palette_offset.checked_add(palette_entries.checked_mul(4)?)?;
    let row_stride = ((width as usize * usize::from(bit_count)).div_ceil(32)) * 4;
    let xor_size = row_stride.checked_mul(height as usize)?;
    let mask_offset = pixel_offset.checked_add(xor_size)?;
    if mask_offset > bytes.len() {
        return None;
    }
    let mask_stride = (width as usize).div_ceil(32) * 4;
    let has_mask = mask_offset
        .checked_add(mask_stride.checked_mul(height as usize)?)
        .is_some_and(|end| end <= bytes.len());

    let mut rgba = vec![[0u8; 4]; width as usize * height as usize];
    let mut any_alpha = false;
    for row in 0..height as usize {
        let dst_y = if bottom_up {
            height as usize - 1 - row
        } else {
            row
        };
        let row_bytes = &bytes[pixel_offset + row * row_stride..];
        let mask_row = has_mask.then(|| &bytes[mask_offset + row * mask_stride..]);
        for x in 0..width as usize {
            let transparent_by_mask = mask_row.is_some_and(|m| (m[x / 8] & (0x80 >> (x % 8))) != 0);
            let (r, g, b, a) = match bit_count {
                32 => {
                    let b = row_bytes[x * 4];
                    let g = row_bytes[x * 4 + 1];
                    let r = row_bytes[x * 4 + 2];
                    let a = row_bytes[x * 4 + 3];
                    if a != 0 {
                        any_alpha = true;
                    }
                    (r, g, b, a)
                }
                24 => {
                    let b = row_bytes[x * 3];
                    let g = row_bytes[x * 3 + 1];
                    let r = row_bytes[x * 3 + 2];
                    (r, g, b, if transparent_by_mask { 0 } else { 255 })
                }
                8 | 4 | 1 => {
                    let idx = match bit_count {
                        8 => usize::from(row_bytes[x]),
                        4 => {
                            let byte = row_bytes[x / 2];
                            usize::from(if x % 2 == 0 { byte >> 4 } else { byte & 0x0f })
                        }
                        _ => usize::from((row_bytes[x / 8] >> (7 - (x % 8))) & 1),
                    };
                    if idx >= palette_entries {
                        return None;
                    }
                    let p = palette_offset + idx * 4;
                    let b = bytes[p];
                    let g = bytes[p + 1];
                    let r = bytes[p + 2];
                    (r, g, b, if transparent_by_mask { 0 } else { 255 })
                }
                _ => return None,
            };
            rgba[dst_y * width as usize + x] = [r, g, b, a];
        }
    }

    // Legacy 32-bit icons sometimes leave alpha = 0 and rely on the AND mask.
    if bit_count == 32 && !any_alpha {
        for row in 0..height as usize {
            let dst_y = if bottom_up {
                height as usize - 1 - row
            } else {
                row
            };
            let mask_row = has_mask.then(|| &bytes[mask_offset + row * mask_stride..]);
            for x in 0..width as usize {
                let transparent = mask_row.is_some_and(|m| (m[x / 8] & (0x80 >> (x % 8))) != 0);
                rgba[dst_y * width as usize + x][3] = if transparent { 0 } else { 255 };
            }
        }
    }

    let pixels = rgba
        .into_iter()
        .map(|[r, g, b, a]| premultiply(r, g, b, a))
        .collect();
    scale_logo(width, height, pixels)
}

/// Extracts the primary application icon from a Windows PE executable (`.exe`).
/// Uses targeted seeks so large installers are never read in full.
fn from_pe_file(path: &Path) -> Option<AppLogo> {
    let mut file = std::fs::File::open(path).ok()?;
    let dos = read_exact_at(&mut file, 0, 0x40)?;
    if &dos[0..2] != b"MZ" {
        return None;
    }
    let pe_offset = u64::from(read_u32(&dos, 0x3C)?);
    let pe_head = read_exact_at(&mut file, pe_offset, 24)?;
    if &pe_head[0..4] != b"PE\0\0" {
        return None;
    }
    let num_sections = usize::from(read_u16(&pe_head, 6)?).min(96);
    let opt_size = usize::from(read_u16(&pe_head, 20)?);
    if !(112..=4096).contains(&opt_size) || num_sections == 0 {
        return None;
    }
    let opt = read_exact_at(&mut file, pe_offset + 24, opt_size)?;
    let magic = read_u16(&opt, 0)?;
    let (num_dirs_off, dirs_off) = match magic {
        0x010B => (92usize, 96usize),   // PE32
        0x020B => (108usize, 112usize), // PE32+
        _ => return None,
    };
    let num_dirs = read_u32(&opt, num_dirs_off)?;
    if num_dirs <= 2 || dirs_off + 24 > opt.len() {
        return None;
    }
    let rsrc_rva = read_u32(&opt, dirs_off + 16)?;
    let rsrc_size = read_u32(&opt, dirs_off + 20)?;
    if rsrc_rva == 0 || rsrc_size < 16 {
        return None;
    }

    let sec_bytes = read_exact_at(
        &mut file,
        pe_offset + 24 + opt_size as u64,
        num_sections * 40,
    )?;
    let mut sections = Vec::with_capacity(num_sections);
    for i in 0..num_sections {
        let s = i * 40;
        sections.push(PeSection {
            virtual_size: read_u32(&sec_bytes, s + 8)?,
            virtual_addr: read_u32(&sec_bytes, s + 12)?,
            raw_size: read_u32(&sec_bytes, s + 16)?,
            raw_ptr: read_u32(&sec_bytes, s + 20)?,
        });
    }
    let rsrc_base = rva_to_file_offset(&sections, rsrc_rva, 16)?;

    const RT_ICON: u32 = 3;
    const RT_GROUP_ICON: u32 = 14;
    let group_dir = pe_find_rsrc_id(&mut file, rsrc_base, 0, RT_GROUP_ICON)?;
    let icon_dir = pe_find_rsrc_id(&mut file, rsrc_base, 0, RT_ICON)?;

    let first_group = pe_first_rsrc_entry(&mut file, rsrc_base, group_dir)?;
    let group_lang = pe_first_rsrc_entry(&mut file, rsrc_base, first_group)?;
    let group_data = pe_read_rsrc_data(&mut file, &sections, rsrc_base, group_lang, 64 * 1024)?;

    let chosen_id = pick_pe_group_icon(&group_data)?;
    let icon_entry = pe_find_rsrc_id(&mut file, rsrc_base, icon_dir, u32::from(chosen_id))?;
    let icon_lang = pe_first_rsrc_entry(&mut file, rsrc_base, icon_entry)?;
    let icon_data = pe_read_rsrc_data(&mut file, &sections, rsrc_base, icon_lang, MAX_ICON_BYTES)?;
    decode_icon_payload(&icon_data)
}

struct PeSection {
    virtual_size: u32,
    virtual_addr: u32,
    raw_size: u32,
    raw_ptr: u32,
}

fn rva_to_file_offset(sections: &[PeSection], rva: u32, size: u32) -> Option<u64> {
    for sec in sections {
        let span = sec.raw_size.max(sec.virtual_size);
        if rva >= sec.virtual_addr && rva < sec.virtual_addr.saturating_add(span) {
            let delta = rva - sec.virtual_addr;
            if delta.checked_add(size)? <= sec.raw_size {
                return Some(u64::from(sec.raw_ptr) + u64::from(delta));
            }
        }
    }
    None
}

fn pe_dir_entries(
    file: &mut std::fs::File,
    rsrc_base: u64,
    dir_off: u32,
) -> Option<Vec<(u32, u32)>> {
    let dir_off = dir_off & 0x7fff_ffff;
    let head = read_exact_at(file, rsrc_base + u64::from(dir_off), 16)?;
    let named = usize::from(read_u16(&head, 12)?);
    let by_id = usize::from(read_u16(&head, 14)?);
    let total = named.checked_add(by_id)?.min(512);
    let raw = read_exact_at(file, rsrc_base + u64::from(dir_off) + 16, total * 8)?;
    let mut entries = Vec::with_capacity(total);
    for i in 0..total {
        entries.push((read_u32(&raw, i * 8)?, read_u32(&raw, i * 8 + 4)?));
    }
    Some(entries)
}

fn pe_find_rsrc_id(file: &mut std::fs::File, rsrc_base: u64, dir_off: u32, id: u32) -> Option<u32> {
    pe_dir_entries(file, rsrc_base, dir_off)?
        .into_iter()
        .find(|(name_or_id, _)| *name_or_id == id)
        .map(|(_, offset)| offset)
}

fn pe_first_rsrc_entry(file: &mut std::fs::File, rsrc_base: u64, dir_off: u32) -> Option<u32> {
    if dir_off & 0x8000_0000 == 0 {
        return Some(dir_off);
    }
    pe_dir_entries(file, rsrc_base, dir_off)?
        .into_iter()
        .next()
        .map(|(_, offset)| offset)
}

fn pe_read_rsrc_data(
    file: &mut std::fs::File,
    sections: &[PeSection],
    rsrc_base: u64,
    entry_off: u32,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if entry_off & 0x8000_0000 != 0 {
        return None;
    }
    let data_entry = read_exact_at(file, rsrc_base + u64::from(entry_off), 16)?;
    let data_rva = read_u32(&data_entry, 0)?;
    let data_size = read_u32(&data_entry, 4)?;
    if data_size == 0 || data_size as usize > max_bytes {
        return None;
    }
    let file_off = rva_to_file_offset(sections, data_rva, data_size)?;
    read_exact_at(file, file_off, data_size as usize)
}

fn pick_pe_group_icon(group: &[u8]) -> Option<u16> {
    if group.len() < 6 {
        return None;
    }
    let reserved = read_u16(group, 0)?;
    let kind = read_u16(group, 2)?;
    let count = usize::from(read_u16(group, 4)?);
    if reserved != 0 || kind != 1 || count == 0 || count > 256 {
        return None;
    }
    let mut best: Option<((u8, u32, u16, u32), u16)> = None;
    for i in 0..count {
        let base = 6 + i * 14;
        if base + 14 > group.len() {
            break;
        }
        let w = match group[base] {
            0 => 256,
            v => u32::from(v),
        };
        let h = match group[base + 1] {
            0 => 256,
            v => u32::from(v),
        };
        let bpp = read_u16(group, base + 6)?;
        let bytes = read_u32(group, base + 8)?;
        let id = read_u16(group, base + 12)?;
        let score = icon_score(w, h, bpp, bytes);
        if best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, id));
        }
    }
    best.map(|(_, id)| id)
}

/// Computes the SquashFS payload offset at the end of a Type 2 AppImage's ELF
/// runtime, verifying the `hsqs` superblock magic.
fn appimage_squashfs_offset(path: &Path) -> Option<u64> {
    let mut file = std::fs::File::open(path).ok()?;
    let elf = read_exact_at(&mut file, 0, 64)?;
    if &elf[0..4] != b"\x7fELF" || elf[5] != 1 {
        return None;
    }
    let offset = match elf[4] {
        2 => {
            let shoff = u64::from_le_bytes(elf[40..48].try_into().ok()?);
            let shentsize = u64::from(read_u16(&elf, 58)?);
            let shnum = u64::from(read_u16(&elf, 60)?);
            shoff.checked_add(shentsize.checked_mul(shnum)?)?
        }
        1 => {
            let shoff = u64::from(read_u32(&elf, 32)?);
            let shentsize = u64::from(read_u16(&elf, 46)?);
            let shnum = u64::from(read_u16(&elf, 48)?);
            shoff.checked_add(shentsize.checked_mul(shnum)?)?
        }
        _ => return None,
    };
    let magic = read_exact_at(&mut file, offset, 4)?;
    (magic.as_slice() == b"hsqs").then_some(offset)
}

/// Extracts `.DirIcon` from a Type 2 AppImage via read-only `unsquashfs`
/// without ever executing the AppImage. Follows `.DirIcon` symlinks inside the
/// SquashFS image when `unsquashfs -cat .DirIcon` yields no image bytes.
fn from_appimage(path: &Path) -> Option<AppLogo> {
    let offset = appimage_squashfs_offset(path)?;
    if let Some(logo) = unsquashfs_cat_logo(path, offset, ".DirIcon") {
        return Some(logo);
    }
    if let Some(target) = unsquashfs_symlink_target(path, offset, ".DirIcon")
        && let Some(logo) = unsquashfs_cat_logo(path, offset, &target)
    {
        return Some(logo);
    }
    None
}

fn unsquashfs_cat_logo(path: &Path, offset: u64, member: &str) -> Option<AppLogo> {
    logo_from_helper(
        Command::new("unsquashfs")
            .arg("-o")
            .arg(offset.to_string())
            .arg("-cat")
            .arg(path)
            .arg(member),
    )
}

fn unsquashfs_symlink_target(path: &Path, offset: u64, member: &str) -> Option<String> {
    let output = helper_output(
        Command::new("unsquashfs")
            .arg("-o")
            .arg(offset.to_string())
            .arg("-ll")
            .arg(path)
            .arg(member),
        MAX_TEXT_FILE as usize,
    )?;
    let text = std::str::from_utf8(&output).ok()?;
    for line in text.lines() {
        if let Some((_, target)) = line.split_once(" -> ") {
            let target = target
                .trim()
                .trim_start_matches("./")
                .trim_start_matches('/');
            if !target.is_empty() && !target.contains("..") {
                return Some(target.to_owned());
            }
        }
    }
    None
}

/// Reads an AppImage's icon from its mounted `APPDIR` directory (while running),
/// without needing `unsquashfs`. Checks `.DirIcon` (following symlinks), then
/// top-level `*.png`, then `usr/share/icons/hicolor/*/apps/*.png`.
pub fn from_appdir(appdir: &Path) -> Option<AppLogo> {
    if let Some(logo) = from_file(&appdir.join(".DirIcon")) {
        return Some(logo);
    }
    if let Ok(entries) = std::fs::read_dir(appdir) {
        for entry in entries.flatten().take(128) {
            let path = entry.path();
            if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
                && let Some(logo) = from_file(&path)
            {
                return Some(logo);
            }
        }
    }
    let hicolor = appdir.join("usr/share/icons/hicolor");
    for size in SIZES {
        let dir = hicolor.join(size).join("apps");
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten().take(32) {
            let path = entry.path();
            if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"))
                && let Some(logo) = from_file(&path)
            {
                return Some(logo);
            }
        }
    }
    None
}

/// Directory holding persisted logos for pinned taskbar items and desktop
/// programs (`$XDG_DATA_HOME/crystal/pin-logos`).
pub fn pin_logo_cache_dir() -> Option<PathBuf> {
    Some(crystal_sys::dirs::data_home()?.join("crystal/pin-logos"))
}

/// Stable cache file path for a pinned taskbar app's or desktop program's logo
/// (`$XDG_DATA_HOME/crystal/pin-logos/<hash>.png`). Absolute paths are
/// canonicalized when possible so symlinks on the desktop share the same logo.
pub fn pin_logo_cache_path(key: &str) -> Option<PathBuf> {
    if key.is_empty() {
        return None;
    }
    let dir = pin_logo_cache_dir()?;
    let canonical = key
        .starts_with('/')
        .then(|| std::fs::canonicalize(key).ok())
        .flatten();
    let effective = canonical
        .as_deref()
        .and_then(|path| path.to_str())
        .unwrap_or(key);
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in effective.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    Some(dir.join(format!("{hash:016x}.png")))
}

/// Loads a previously persisted logo for pinned taskbar `key`.
pub fn load_cached_pin_logo(key: &str) -> Option<AppLogo> {
    from_file(&pin_logo_cache_path(key)?)
}

/// Persists `logo` as a PNG for pinned taskbar `key` so apps without `.desktop`
/// icons keep their logo after closing or across restarts.
pub fn save_cached_pin_logo(key: &str, logo: &AppLogo) {
    let Some(path) = pin_logo_cache_path(key) else {
        return;
    };
    let Some(parent) = path.parent() else {
        return;
    };
    let Ok(bytes) = crystal_renderer::encode_png(logo.width, logo.height, &logo.pixels) else {
        return;
    };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let tmp = path.with_extension("png.tmp");
    if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Removes any cached logo for an unpinned taskbar `key`.
pub fn remove_cached_pin_logo(key: &str) {
    if let Some(path) = pin_logo_cache_path(key) {
        let _ = std::fs::remove_file(path);
    }
}

fn read_exact_at(file: &mut std::fs::File, offset: u64, len: usize) -> Option<Vec<u8>> {
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf).ok()?;
    Some(buf)
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        bytes.get(offset..offset + 2)?.try_into().ok()?,
    ))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

fn read_i32(bytes: &[u8], offset: usize) -> Option<i32> {
    Some(i32::from_le_bytes(
        bytes.get(offset..offset + 4)?.try_into().ok()?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_png(rgba: [u8; 4]) -> Vec<u8> {
        let mut encoded = Vec::new();
        let mut encoder = png::Encoder::new(&mut encoded, 2, 2);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let mut data = Vec::with_capacity(16);
        for _ in 0..4 {
            data.extend_from_slice(&rgba);
        }
        writer.write_image_data(&data).unwrap();
        drop(writer);
        encoded
    }

    fn build_minimal_pe_with_icon(icon_payload: &[u8]) -> Vec<u8> {
        // Layout:
        // 0x000..0x040: DOS header (e_lfanew = 0x80)
        // 0x080..0x188: PE32+ signature (4) + COFF (20) + Optional (240) + 1 Section (40)
        // 0x200..:      .rsrc section at RVA 0x1000
        let mut buf = vec![0u8; 0x200];
        buf[0..2].copy_from_slice(b"MZ");
        buf[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());

        let pe = 0x80;
        buf[pe..pe + 4].copy_from_slice(b"PE\0\0");
        buf[pe + 6..pe + 8].copy_from_slice(&1u16.to_le_bytes()); // 1 section
        buf[pe + 20..pe + 22].copy_from_slice(&240u16.to_le_bytes()); // opt header size

        let opt = pe + 24;
        buf[opt..opt + 2].copy_from_slice(&0x020Bu16.to_le_bytes()); // PE32+
        buf[opt + 108..opt + 112].copy_from_slice(&16u32.to_le_bytes()); // NumberOfRvaAndSizes

        // Build .rsrc:
        // 0x00: Root dir (2 ID entries: RT_ICON=3 -> 0x20, RT_GROUP_ICON=14 -> 0x38)
        // 0x20: RT_ICON dir (1 ID entry: id=1 -> 0x50)
        // 0x38: RT_GROUP_ICON dir (1 ID entry: id=1 -> 0x68)
        // 0x50: RT_ICON lang dir (1 ID entry: lang=0 -> data entry 0x80)
        // 0x68: RT_GROUP_ICON lang dir (1 ID entry: lang=0 -> data entry 0x90)
        // 0x80: DATA_ENTRY for icon payload (at RVA 0x1000 + 0xB4)
        // 0x90: DATA_ENTRY for group dir (at RVA 0x1000 + 0xA0, len 20)
        // 0xA0: GRPICONDIR (6) + 1 GRPICONDIRENTRY (14) = 20 bytes
        // 0xB4: icon_payload
        let mut rsrc = vec![0u8; 0xB4 + icon_payload.len()];
        let put_u16 =
            |b: &mut [u8], o: usize, v: u16| b[o..o + 2].copy_from_slice(&v.to_le_bytes());
        let put_u32 =
            |b: &mut [u8], o: usize, v: u32| b[o..o + 4].copy_from_slice(&v.to_le_bytes());

        // Root dir
        put_u16(&mut rsrc, 14, 2);
        put_u32(&mut rsrc, 16, 3);
        put_u32(&mut rsrc, 20, 0x8000_0020);
        put_u32(&mut rsrc, 24, 14);
        put_u32(&mut rsrc, 28, 0x8000_0038);

        // RT_ICON dir
        put_u16(&mut rsrc, 0x20 + 14, 1);
        put_u32(&mut rsrc, 0x20 + 16, 1);
        put_u32(&mut rsrc, 0x20 + 20, 0x8000_0050);

        // RT_GROUP_ICON dir
        put_u16(&mut rsrc, 0x38 + 14, 1);
        put_u32(&mut rsrc, 0x38 + 16, 1);
        put_u32(&mut rsrc, 0x38 + 20, 0x8000_0068);

        // RT_ICON lang dir
        put_u16(&mut rsrc, 0x50 + 14, 1);
        put_u32(&mut rsrc, 0x50 + 16, 0x0409);
        put_u32(&mut rsrc, 0x50 + 20, 0x80);

        // RT_GROUP_ICON lang dir
        put_u16(&mut rsrc, 0x68 + 14, 1);
        put_u32(&mut rsrc, 0x68 + 16, 0x0409);
        put_u32(&mut rsrc, 0x68 + 20, 0x90);

        // DATA_ENTRY for icon payload
        put_u32(&mut rsrc, 0x80, 0x1000 + 0xB4);
        put_u32(&mut rsrc, 0x84, icon_payload.len() as u32);

        // DATA_ENTRY for group
        put_u32(&mut rsrc, 0x90, 0x1000 + 0xA0);
        put_u32(&mut rsrc, 0x94, 20);

        // GRPICONDIR + GRPICONDIRENTRY
        put_u16(&mut rsrc, 0xA0, 0);
        put_u16(&mut rsrc, 0xA2, 1);
        put_u16(&mut rsrc, 0xA4, 1);
        rsrc[0xA6] = 2; // width
        rsrc[0xA7] = 2; // height
        put_u16(&mut rsrc, 0xAC, 32); // bpp
        put_u32(&mut rsrc, 0xAE, icon_payload.len() as u32);
        put_u16(&mut rsrc, 0xB2, 1); // nID = 1

        rsrc[0xB4..].copy_from_slice(icon_payload);

        let rsrc_size = rsrc.len() as u32;
        buf[opt + 112 + 16..opt + 112 + 20].copy_from_slice(&0x1000u32.to_le_bytes());
        buf[opt + 112 + 20..opt + 112 + 24].copy_from_slice(&rsrc_size.to_le_bytes());

        let sec = opt + 240;
        buf[sec..sec + 5].copy_from_slice(b".rsrc");
        buf[sec + 8..sec + 12].copy_from_slice(&rsrc_size.to_le_bytes());
        buf[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        buf[sec + 16..sec + 20].copy_from_slice(&rsrc_size.to_le_bytes());
        buf[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes());

        buf.extend_from_slice(&rsrc);
        buf
    }

    #[test]
    fn an_icon_theme_cache_answers_without_stats() {
        let root =
            std::env::temp_dir().join(format!("crystal-appicon-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let hicolor = root.join("hicolor");
        for (size, name) in [
            ("48x48", "listed"),
            ("64x64", "unlisted"),
            ("scalable", "vec"),
        ] {
            let dir = hicolor.join(size).join("apps");
            std::fs::create_dir_all(&dir).unwrap();
            let ext = if size == "scalable" { "svg" } else { "png" };
            std::fs::write(dir.join(format!("{name}.{ext}")), b"").unwrap();
        }
        std::fs::write(
            hicolor.join("icon-theme.cache"),
            theme_cache::build(&[
                ("listed", &[("48x48/apps", theme_cache::HAS_SUFFIX_PNG)]),
                ("vec", &[("scalable/apps", theme_cache::HAS_SUFFIX_SVG)]),
            ]),
        )
        .unwrap();
        let bases = [root.clone()];
        assert_eq!(
            find_icon_in("listed", &bases),
            Some(hicolor.join("48x48/apps/listed.png"))
        );
        assert_eq!(
            find_icon_in("vec", &bases),
            Some(hicolor.join("scalable/apps/vec.svg"))
        );
        // The cache is the truth while it is current.
        assert_eq!(find_icon_in("unlisted", &bases), None);
        let hits = theme_cache::lookup(&hicolor, "listed").unwrap();
        assert_eq!(
            hits,
            [("48x48/apps".to_owned(), theme_cache::HAS_SUFFIX_PNG)]
        );
        assert_eq!(theme_cache::lookup(&hicolor, "nothing"), Some(Vec::new()));
        // A truncated cache is ignored, and stats take over.
        std::fs::write(hicolor.join("icon-theme.cache"), [0, 1, 0, 0, 0, 0, 0, 9]).unwrap();
        assert_eq!(theme_cache::lookup(&hicolor, "listed"), None);
        assert_eq!(
            find_icon_in("unlisted", &bases),
            Some(hicolor.join("64x64/apps/unlisted.png"))
        );
        let _ = std::fs::remove_dir_all(&root);
    }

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
        // Bare icon names with redundant extensions and non-hicolor / SVG fallbacks.
        assert_eq!(
            find_png_in("demo.png", &bases),
            Some(theme.join("hicolor/48x48/apps/demo.png"))
        );
        let alt_dir = theme.join("Adwaita/48x48/apps");
        std::fs::create_dir_all(&alt_dir).unwrap();
        std::fs::write(alt_dir.join("alt-app.png"), b"").unwrap();
        assert_eq!(
            find_png_in("alt-app", &bases),
            Some(alt_dir.join("alt-app.png"))
        );
        let svg_dir = theme.join("hicolor/scalable/apps");
        std::fs::create_dir_all(&svg_dir).unwrap();
        std::fs::write(svg_dir.join("vector-app.svg"), b"<svg/>").unwrap();
        assert_eq!(
            find_icon_in("vector-app", &bases),
            Some(svg_dir.join("vector-app.svg"))
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn extracts_png_and_dib_icons_from_pe_and_desktop_files() {
        let root =
            std::env::temp_dir().join(format!("crystal-appicon-extract-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // 1. PE .exe with embedded PNG icon
        let png_bytes = tiny_png([0x10, 0x80, 0xf0, 0xff]);
        let pe_png = root.join("Game.exe");
        std::fs::write(&pe_png, build_minimal_pe_with_icon(&png_bytes)).unwrap();
        let logo = from_pe_file(&pe_png).expect("PE PNG icon");
        assert_eq!((logo.width, logo.height), (2, 2));
        assert_eq!(logo.pixels[0], 0xff10_80f0);

        // 2. PE .exe with embedded 32bpp DIB icon (2x2, bottom-up, red)
        let mut dib = vec![0u8; 40 + 2 * 2 * 4 + 2 * 4];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&2i32.to_le_bytes());
        dib[8..12].copy_from_slice(&4i32.to_le_bytes()); // 2 * height
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());
        for i in 0..4 {
            let p = 40 + i * 4;
            dib[p..p + 4].copy_from_slice(&[0x00, 0x20, 0xe0, 0xff]); // BGRA
        }
        let pe_dib = root.join("Legacy.exe");
        std::fs::write(&pe_dib, build_minimal_pe_with_icon(&dib)).unwrap();
        let dib_logo = from_pe_file(&pe_dib).expect("PE DIB icon");
        assert_eq!((dib_logo.width, dib_logo.height), (2, 2));
        assert_eq!(dib_logo.pixels[0], 0xffe0_2000);

        // 3. .desktop launcher pointing to a PNG icon
        let icon_path = root.join("app.png");
        std::fs::write(&icon_path, &png_bytes).unwrap();
        let desktop = root.join("Spotify.desktop");
        std::fs::write(
            &desktop,
            format!(
                "[Desktop Entry]\nType=Application\nName=Spotify\nExec=/bin/true\nIcon={}\n",
                icon_path.display()
            ),
        )
        .unwrap();
        let desktop_logo = for_program(Runner::Desktop, &desktop).expect(".desktop icon");
        assert_eq!(desktop_logo.pixels[0], 0xff10_80f0);

        // 4. AppImage ELF SquashFS offset detection
        let mut appimage = vec![0u8; 64 + 16];
        appimage[0..4].copy_from_slice(b"\x7fELF");
        appimage[4] = 2; // ELF64
        appimage[5] = 1; // little-endian
        appimage[40..48].copy_from_slice(&64u64.to_le_bytes()); // e_shoff
        appimage[58..60].copy_from_slice(&16u16.to_le_bytes()); // e_shentsize
        appimage[60..62].copy_from_slice(&1u16.to_le_bytes()); // e_shnum
        appimage.extend_from_slice(b"hsqs");
        let ai_path = root.join("Demo.AppImage");
        std::fs::write(&ai_path, &appimage).unwrap();
        assert_eq!(appimage_squashfs_offset(&ai_path), Some(80));

        // 5. Mounted AppDir icon extraction (including .DirIcon fallback)
        let appdir = root.join("mount_appdir");
        std::fs::create_dir_all(&appdir).unwrap();
        std::fs::write(appdir.join(".DirIcon"), &png_bytes).unwrap();
        let appdir_logo = from_appdir(&appdir).expect("AppDir .DirIcon");
        assert_eq!(appdir_logo.pixels[0], 0xff10_80f0);

        // 6. encode_png round-trips premultiplied AppLogo pixels
        let encoded = crystal_renderer::encode_png(
            appdir_logo.width,
            appdir_logo.height,
            &appdir_logo.pixels,
        )
        .unwrap();
        let decoded = from_bytes(&encoded).expect("round-tripped PNG");
        assert_eq!((decoded.width, decoded.height), (2, 2));
        assert_eq!(decoded.pixels[0], 0xff10_80f0);

        // 7. for_program falls back to the shared logo cache for AppImages
        //    (e.g. desktop icons when unsquashfs is unavailable).
        let ai_key = ai_path.to_str().unwrap();
        save_cached_pin_logo(ai_key, &appdir_logo);
        let cached_logo = for_program(Runner::AppImage, &ai_path).expect("cached AppImage logo");
        assert_eq!(cached_logo.pixels[0], 0xff10_80f0);
        remove_cached_pin_logo(ai_key);

        std::fs::remove_dir_all(&root).unwrap();
    }
}
