//! Font discovery, multi-font fallback chains, BiDi & complex script shaping,
//! analytical glyph rasterization via [`crate::PathFiller`], `COLR`/`CBDT`
//! color emoji rendering, and a shared 2 MB LRU glyph cache.

use crate::bidi::{self, BaseDirection};
use crate::color_glyph::{self, ColorGlyphBitmap};
use crate::path::{AlphaMask, Path, PathFiller, Transform2D};
use crate::shaper::{self, Script, ShapeCache, ShapeInput};
use crate::{Canvas, Lru, Rect};
use std::cell::RefCell;
use std::io;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, OnceLock};
use ttf_parser::{Face, GlyphId, OutlineBuilder};

/// Shared glyph cache byte budget across all faces and color glyphs (512 KiB).
pub const GLYPH_CACHE_BUDGET: usize = 512 * 1024;

/// Byte budget of the laid-out line cache (256 KiB): a full window of text.
/// Shaping a line costs far more than drawing it, and most lines of a frame
/// were in the last one.
const RUN_CACHE_BUDGET: usize = 256 * 1024;

/// Longer lines are laid out afresh, so one cannot empty the cache.
const RUN_CACHE_MAX_TEXT: usize = 2048;

/// Scaled vertical metrics for a font face at a given pixel size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FontMetrics {
    pub ascender: i32,
    pub descender: i32,
    pub line_height: i32,
    pub baseline: i32,
}

/// Which font face in [`SoftwareFont`] a text run uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontFace {
    Ui,
    Mono,
    MonoItalic,
}

/// One positioned glyph inside a laid-out [`TextRun`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PositionedGlyph {
    pub glyph_id: u16,
    /// `0` selects the run's primary `face`; `1..` selects `fallbacks[font_index - 1]`.
    pub font_index: u16,
    pub x: i32,
    pub y: i32,
    pub advance: i32,
}

/// A laid-out horizontal run of glyphs ready to be drawn via [`SoftwareFont::draw_run`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextRun {
    pub face: FontFace,
    pub pixel_size: u16,
    pub baseline: i32,
    pub ascender: i32,
    pub descender: i32,
    pub line_height: i32,
    pub width: i32,
    /// True when the resolved paragraph base direction is right-to-left.
    pub rtl: bool,
    pub glyphs: Vec<PositionedGlyph>,
}

#[derive(Clone)]
struct GlyphMask {
    width: u32,
    height: u32,
    left: i32,
    top: i32,
    alpha: Arc<[u8]>,
}

#[derive(Clone)]
enum CachedGlyph {
    Mask(GlyphMask),
    Color(ColorGlyphBitmap),
}

impl CachedGlyph {
    fn payload_bytes(&self) -> usize {
        match self {
            Self::Mask(m) => m.alpha.len(),
            Self::Color(c) => c.pixels.len().saturating_mul(4),
        }
    }
}

/// Cache key: `(font_slot, glyph_id, pixel_size, foreground)` where `0 = Ui`,
/// `1 = Mono`, `2 = MonoItalic`, `3 + i = fallbacks[i]`, and `foreground` is
/// `None` for foreground-independent glyphs or `Some(argb)` for COLR glyphs
/// that reference the caller's foreground color (`0xFFFF`).
type GlyphKey = (u16, u16, u16, Option<u32>);

type GlyphCache = Lru<GlyphKey, CachedGlyph>;

/// Everything a laid-out line depends on besides the font files.
#[derive(Clone, PartialEq, Eq, Hash)]
struct RunKey {
    text: Arc<str>,
    face: FontFace,
    pixel_size: u16,
    tabular: bool,
    direction: BaseDirection,
}

/// A font file's bytes: owned, or a read-only mapping of the file whose
/// pages every process using the same font shares (and only the tables
/// and glyphs read are resident).
#[derive(Clone)]
pub struct FontBytes(Arc<dyn AsRef<[u8]> + Send + Sync>);

struct MappedFont(crystal_sys::fs::MappedFile);

impl AsRef<[u8]> for MappedFont {
    fn as_ref(&self) -> &[u8] {
        self.0.bytes()
    }
}

/// Package-managed, read-only trees whose font files are replaced (a new
/// file renamed over the old), never rewritten in place.
const MAPPABLE_FONT_ROOTS: &[&str] = &["/usr/share/", "/nix/store/", "/gnu/store/"];

impl FontBytes {
    /// Maps the font file at `path` when it lies in a system font tree, and
    /// reads it otherwise. A mapped file truncated or rewritten in place
    /// would fault (SIGBUS) on the next glyph, and user font folders and
    /// `CRYSTAL_FONT` overrides are rewritten by ordinary tools.
    pub fn open(path: &FsPath) -> io::Result<Self> {
        let mappable = std::fs::canonicalize(path).is_ok_and(|real| {
            MAPPABLE_FONT_ROOTS
                .iter()
                .any(|root| real.starts_with(root))
        });
        if mappable && let Ok(mapped) = crystal_sys::fs::MappedFile::open(path) {
            return Ok(Self(Arc::new(MappedFont(mapped))));
        }
        Ok(Self::from(Arc::<[u8]>::from(std::fs::read(path)?)))
    }
}

impl From<Arc<[u8]>> for FontBytes {
    fn from(bytes: Arc<[u8]>) -> Self {
        Self(Arc::new(bytes))
    }
}

impl std::ops::Deref for FontBytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        (*self.0).as_ref()
    }
}

impl std::fmt::Debug for FontBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FontBytes({} bytes)", self.len())
    }
}

/// Shared outline data for measuring text without a second glyph cache.
/// Characters the UI face lacks are measured in the font's fallback chain
/// (emoji, CJK), as drawing places them.
#[derive(Clone, Debug)]
pub struct FontMeasure {
    ui: FontBytes,
    fallbacks: Arc<Vec<FallbackSlot>>,
    ascii: Arc<OnceLock<AsciiAdvances>>,
}

/// The glyph and unscaled advance of each ASCII character of the UI face:
/// wrapping a document looks up every character it passes.
#[derive(Debug)]
struct AsciiAdvances {
    glyphs: [Option<(GlyphId, u16)>; 128],
    /// Whether the face has a `kern` table to ask about each pair.
    kerned: bool,
}

impl AsciiAdvances {
    fn new(face: &Face<'_>) -> Self {
        Self {
            glyphs: std::array::from_fn(|code| {
                let glyph = face.glyph_index(char::from(code as u8))?;
                Some((glyph, face.glyph_hor_advance(glyph).unwrap_or(0)))
            }),
            kerned: face.tables().kern.is_some(),
        }
    }
}

/// Characters drawn as part of the emoji before them: joiners, variation
/// selectors, skin tones, and tag characters.
fn joins_previous(ch: char) -> bool {
    matches!(ch, '\u{200D}' | '\u{FE0E}' | '\u{FE0F}' | '\u{20E3}')
        || ('\u{1F3FB}'..='\u{1F3FF}').contains(&ch)
        || ('\u{E0020}'..='\u{E007F}').contains(&ch)
}

fn regional_indicator(ch: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&ch)
}

impl FontMeasure {
    /// Caret stops of one line as drawn: shaped, BiDi-reordered and with
    /// font fallback, like [`SoftwareFont::layout`]. One `(byte offset, x)`
    /// per grapheme boundary of `text`, in logical order, `0` and
    /// `text.len()` included. A stop sits on the leading edge of the
    /// grapheme after it (its right edge when that grapheme is
    /// right-to-left); the last stop on the trailing edge of the last one.
    /// Graphemes a ligature swallowed share its width evenly. A tab is
    /// drawn as four spaces, as [`Self::positions`] measures it.
    pub fn caret_stops(&self, text: &str, pixel_size: u16) -> Vec<(usize, i32)> {
        let bounds = crate::grapheme::grapheme_boundaries(text);
        let tabs: Vec<usize> = text.match_indices('\t').map(|(i, _)| i).collect();
        let shaped: std::borrow::Cow<'_, str> = if tabs.is_empty() {
            text.into()
        } else {
            text.replace('\t', "    ").into()
        };
        // A byte offset in `shaped` back to one in `text`.
        let original = |at: usize| {
            let mut shift = 0;
            for &tab in &tabs {
                let start = tab + shift;
                if at < start {
                    break;
                }
                if at < start + 4 {
                    return tab;
                }
                shift += 3;
            }
            at - shift
        };
        let Ok(primary) = Face::parse(&self.ui, 0) else {
            return bounds.into_iter().map(|b| (b, 0)).collect();
        };
        // Per grapheme: (left, right, rtl), or None when it drew nothing.
        let mut extents: Vec<Option<(i32, i32, bool)>> = vec![None; bounds.len() - 1];
        if pixel_size > 0 {
            SoftwareFont::shape_text(
                &mut ShapeCaches::default(),
                FontFace::Ui,
                &primary,
                &self.fallbacks,
                &shaped,
                pixel_size,
                false,
                BaseDirection::Auto,
                |glyph, cluster, rtl| {
                    let cluster = original(cluster as usize);
                    let index = bounds.partition_point(|&b| b <= cluster);
                    let Some(slot) = index.checked_sub(1).and_then(|i| extents.get_mut(i)) else {
                        return;
                    };
                    let (left, right) = (glyph.x, glyph.x + glyph.advance.max(0));
                    *slot = Some(match *slot {
                        Some((l, r, _)) => (l.min(left), r.max(right), rtl),
                        None => (left, right, rtl),
                    });
                },
            );
        }
        // Graphemes a ligature took share its extent with it.
        let mut i = 0;
        while i < extents.len() {
            let Some((left, right, rtl)) = extents[i] else {
                i += 1;
                continue;
            };
            let swallowed = extents[i + 1..]
                .iter()
                .zip(&bounds[i + 1..])
                .take_while(|&(e, &b)| {
                    e.is_none()
                        && text[b..].chars().next().is_some_and(|ch| {
                            !bidi::is_bidi_control(ch) && !crate::shaper::is_default_ignorable(ch)
                        })
                })
                .count();
            let parts = swallowed as i32 + 1;
            for k in 0..=swallowed {
                let k = k as i32;
                let (a, b) = (
                    left + (right - left) * k / parts,
                    left + (right - left) * (k + 1) / parts,
                );
                // In a right-to-left run logical order goes right to left.
                let (a, b) = if rtl {
                    (right - (b - left), right - (a - left))
                } else {
                    (a, b)
                };
                extents[i + k as usize] = Some((a, b, rtl));
            }
            i += swallowed + 1;
        }
        let mut stops = Vec::with_capacity(bounds.len());
        let mut last = 0;
        for (i, &offset) in bounds.iter().enumerate() {
            let x = match extents.get(i).copied().flatten() {
                Some((left, right, rtl)) => {
                    if rtl {
                        right
                    } else {
                        left
                    }
                }
                None => match i.checked_sub(1).and_then(|p| extents[p]) {
                    Some((left, right, rtl)) => {
                        if rtl {
                            left
                        } else {
                            right
                        }
                    }
                    None => last,
                },
            };
            stops.push((offset, x));
            last = x;
        }
        stops
    }

    /// Byte offsets and pen positions after each character in a run.
    pub fn positions<'a>(
        &'a self,
        text: &'a str,
        pixel_size: u16,
    ) -> impl Iterator<Item = (usize, i32)> + 'a {
        let face = Face::parse(&self.ui, 0).expect("validated font");
        let ascii = self.ascii.get_or_init(|| AsciiAdvances::new(&face));
        let scale = f32::from(pixel_size) / f32::from(face.units_per_em());
        let mut fallback_faces = FaceCache::default();
        let mut previous = None;
        let mut width = 0;
        // After a joiner, or on the second of a flag's two letters, the
        // character is part of the glyph before it.
        let mut joined = false;
        let mut open_flag = false;
        text.char_indices().map(move |(offset, ch)| {
            let end = offset + ch.len_utf8();
            if joined || joins_previous(ch) || (open_flag && regional_indicator(ch)) {
                joined = ch == '\u{200D}';
                open_flag = false;
                return (end, width);
            }
            open_flag = regional_indicator(ch);
            let (character, count) = match ch {
                '\t' => (' ', 4),
                '\r' | '\n' => (' ', 0),
                _ => (ch, 1),
            };
            let found = match ascii.glyphs.get(character as usize) {
                Some(&known) => known,
                None => face
                    .glyph_index(character)
                    .map(|glyph| (glyph, face.glyph_hor_advance(glyph).unwrap_or(0))),
            };
            if let Some((glyph, advance)) = found {
                for _ in 0..count {
                    if let Some(left) = previous.filter(|_| ascii.kerned) {
                        width += kerning(&face, left, glyph, scale);
                    }
                    width += (f32::from(advance) * scale).round() as i32;
                    previous = Some(glyph);
                }
                return (end, width);
            }
            previous = None;
            let fallbacks = &self.fallbacks;
            let fallback = (0..fallbacks.len()).find_map(|idx| {
                let face = fallback_faces.get(fallbacks, idx)?;
                let glyph = face.glyph_index(character)?;
                let units = f32::from(face.glyph_hor_advance(glyph).unwrap_or(0));
                Some(
                    (units * f32::from(pixel_size) / f32::from(face.units_per_em())).round() as i32,
                )
            });
            match fallback {
                Some(advance) => width += advance,
                None => {
                    if let Some(glyph) = resolve_glyph(&face, character, false) {
                        width += (f32::from(face.glyph_hor_advance(glyph).unwrap_or(0)) * scale)
                            .round() as i32;
                    }
                }
            }
            (end, width)
        })
    }
}

/// Fallback faces parsed during one layout call. Sparse: a `Face` is about
/// 1.6 KB, and a call usually touches none or a few of the slots.
#[derive(Default)]
struct FaceCache<'a> {
    faces: Vec<(usize, Option<Face<'a>>)>,
}

impl<'a> FaceCache<'a> {
    fn get(&mut self, fallbacks: &'a [FallbackSlot], idx: usize) -> Option<&Face<'a>> {
        let at = match self.faces.iter().position(|(i, _)| *i == idx) {
            Some(at) => at,
            None => {
                let face = fallbacks.get(idx)?.face();
                self.faces.push((idx, face));
                self.faces.len() - 1
            }
        };
        self.faces[at].1.as_ref()
    }
}

/// One entry in the multi-font fallback chain, loaded lazily on first use so
/// unused scripts consume zero resident memory. Shared with
/// [`FontMeasure`]s, so a face loads once.
#[derive(Debug)]
struct FallbackSlot {
    path: Option<PathBuf>,
    loaded: OnceLock<Option<FontBytes>>,
    /// The face inside a collection (`.ttc`), chosen for the locale when
    /// the file loads.
    index: OnceLock<u32>,
    is_color: OnceLock<bool>,
}

impl Clone for FallbackSlot {
    fn clone(&self) -> Self {
        let loaded = OnceLock::new();
        if let Some(bytes) = self.loaded.get() {
            let _ = loaded.set(bytes.clone());
        }
        let is_color = OnceLock::new();
        if let Some(&color) = self.is_color.get() {
            let _ = is_color.set(color);
        }
        let index = OnceLock::new();
        if let Some(&i) = self.index.get() {
            let _ = index.set(i);
        }
        Self {
            path: self.path.clone(),
            loaded,
            index,
            is_color,
        }
    }
}

impl FallbackSlot {
    fn from_path(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            loaded: OnceLock::new(),
            index: OnceLock::new(),
            is_color: OnceLock::new(),
        }
    }

    fn from_bytes(bytes: FontBytes) -> Self {
        let is_color = Face::parse(&bytes, 0).is_ok_and(|f| face_has_color_tables(&f));
        let loaded = OnceLock::new();
        let _ = loaded.set(Some(bytes));
        let color_lock = OnceLock::new();
        let _ = color_lock.set(is_color);
        let index = OnceLock::new();
        let _ = index.set(0);
        Self {
            path: None,
            loaded,
            index,
            is_color: color_lock,
        }
    }

    fn bytes(&self) -> Option<&[u8]> {
        self.loaded
            .get_or_init(|| {
                let path = self.path.as_ref()?;
                let bytes = FontBytes::open(path).ok()?;
                let index = collection_face_for_locale(&bytes);
                Face::parse(&bytes, index).ok()?;
                let _ = self.index.set(index);
                Some(bytes)
            })
            .as_deref()
    }

    /// The collection face in use (0 for a single-face file).
    fn index(&self) -> u32 {
        self.index.get().copied().unwrap_or(0)
    }

    fn face(&self) -> Option<Face<'_>> {
        let bytes = self.bytes()?;
        Face::parse(bytes, self.index()).ok()
    }

    fn is_color_font(&self) -> bool {
        *self
            .is_color
            .get_or_init(|| self.face().is_some_and(|f| face_has_color_tables(&f)))
    }
}

fn face_has_color_tables(face: &Face<'_>) -> bool {
    face.tables().colr.is_some() || face.tables().cbdt.is_some() || face.tables().sbix.is_some()
}

/// One [`ShapeCache`] per face shaped so far. Faces never change under a
/// [`SoftwareFont`]: fallbacks are only appended.
#[derive(Default)]
struct ShapeCaches(Vec<((FontFace, u16), ShapeCache)>);

impl ShapeCaches {
    /// The cache of fallback `font_index`, or of `face` when it is 0.
    fn of(&mut self, face: FontFace, font_index: u16) -> &mut ShapeCache {
        let key = if font_index == 0 {
            (face, 0)
        } else {
            (FontFace::Ui, font_index)
        };
        let index = self.0.iter().position(|(kept, _)| *kept == key);
        let index = index.unwrap_or_else(|| {
            self.0.push((key, ShapeCache::default()));
            self.0.len() - 1
        });
        &mut self.0[index].1
    }
}

/// Software font rasterizer supporting UI, monospace, italic, and multi-font
/// fallback chains with BiDi, complex script shaping, color emoji, and a
/// shared bounded LRU glyph cache.
pub struct SoftwareFont {
    ui: FontBytes,
    mono: Option<FontBytes>,
    fallbacks: Arc<Vec<FallbackSlot>>,
    cache: GlyphCache,
    runs: RefCell<Lru<RunKey, TextRun>>,
    /// Shaping knowledge of the primary faces and of the fallbacks.
    shaping: RefCell<ShapeCaches>,
    raw_path: Path,
    filler: PathFiller,
    mask_scratch: AlphaMask,
    contrast: Option<(u32, u16)>,
    /// The monospace face's glyphs for ASCII, zero for one it lacks.
    mono_ascii: OnceLock<[u16; 128]>,
}

impl std::fmt::Debug for SoftwareFont {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SoftwareFont")
            .field("has_mono", &self.mono.is_some())
            .field("fallbacks", &self.fallbacks.len())
            .field("contrast", &self.contrast)
            .finish()
    }
}

impl SoftwareFont {
    pub fn ui_measure(&self) -> FontMeasure {
        FontMeasure {
            ui: self.ui.clone(),
            fallbacks: Arc::clone(&self.fallbacks),
            ascii: Arc::default(),
        }
    }

    pub fn from_bytes(data: impl Into<Arc<[u8]>>) -> io::Result<Self> {
        Self::from_font_bytes(FontBytes::from(data.into()), None)
    }

    /// A font from UI and optional monospace face bytes (see [`FontBytes`]).
    pub fn from_font_bytes(ui: FontBytes, mono: Option<FontBytes>) -> io::Result<Self> {
        Face::parse(&ui, 0)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid TTF/OTF font"))?;
        if let Some(mono) = &mono {
            Face::parse(mono, 0).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid monospace TTF/OTF font")
            })?;
        }
        Ok(Self {
            ui,
            mono,
            fallbacks: Arc::new(Vec::new()),
            cache: GlyphCache::new(GLYPH_CACHE_BUDGET),
            runs: RefCell::new(Lru::new(RUN_CACHE_BUDGET)),
            shaping: RefCell::default(),
            raw_path: Path::new(),
            filler: PathFiller::new(),
            mask_scratch: AlphaMask::default(),
            contrast: None,
            mono_ascii: OnceLock::new(),
        })
    }

    pub fn open(path: &FsPath) -> io::Result<Self> {
        Self::from_font_bytes(FontBytes::open(path)?, None)
    }

    #[cfg(test)]
    pub fn open_faces(ui_path: &FsPath, mono_path: Option<&FsPath>) -> io::Result<Self> {
        let mono = mono_path.map(FontBytes::open).transpose()?;
        Self::from_font_bytes(FontBytes::open(ui_path)?, mono)
    }

    pub fn open_default() -> io::Result<Self> {
        Self::open_system(true)
    }

    /// The system UI face and its fallback chain (other scripts, emoji),
    /// without the monospace face, for apps that draw only UI text.
    /// Fallback faces load on first use.
    pub fn open_default_ui() -> io::Result<Self> {
        Self::open_system(false)
    }

    fn open_system(with_mono: bool) -> io::Result<Self> {
        let ui_path = default_font_path().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "no supported system font found")
        })?;
        let mono = with_mono
            .then(default_mono_font_path)
            .flatten()
            .and_then(|path| FontBytes::open(&path).ok())
            .filter(|bytes| Face::parse(bytes, 0).is_ok());
        let mut font = Self::from_font_bytes(FontBytes::open(&ui_path)?, mono)?;
        for path in default_fallback_font_paths() {
            if path != ui_path {
                Arc::make_mut(&mut font.fallbacks).push(FallbackSlot::from_path(path));
            }
        }
        Ok(font)
    }

    /// Appends a fallback font face to the fallback chain (builder style).
    #[cfg(test)]
    pub fn with_fallback(mut self, bytes: FontBytes) -> io::Result<Self> {
        self.add_fallback(bytes)?;
        Ok(self)
    }

    /// Appends a fallback font face to the fallback chain.
    pub fn add_fallback(&mut self, bytes: FontBytes) -> io::Result<()> {
        Face::parse(&bytes, 0).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid fallback TTF/OTF font")
        })?;
        Arc::make_mut(&mut self.fallbacks).push(FallbackSlot::from_bytes(bytes));
        // Cached lines may lack glyphs the new face has.
        self.runs = RefCell::new(Lru::new(RUN_CACHE_BUDGET));
        Ok(())
    }

    /// Number of configured fallback font slots.
    #[cfg(test)]
    pub fn fallback_count(&self) -> usize {
        self.fallbacks.len()
    }

    fn face_bytes(&self, face: FontFace) -> &[u8] {
        match face {
            FontFace::Ui => &self.ui,
            FontFace::Mono | FontFace::MonoItalic => self.mono.as_deref().unwrap_or(&self.ui),
        }
    }

    fn font_bytes_for_index(&self, face: FontFace, font_index: u16) -> Option<FontBytes> {
        if font_index == 0 {
            Some(match face {
                FontFace::Ui => self.ui.clone(),
                FontFace::Mono | FontFace::MonoItalic => {
                    self.mono.clone().unwrap_or_else(|| self.ui.clone())
                }
            })
        } else {
            self.fallbacks
                .get(usize::from(font_index - 1))
                .and_then(|slot| {
                    let _ = slot.bytes()?;
                    slot.loaded.get().and_then(|o| o.clone())
                })
        }
    }

    fn fallback_face<'a, 'b>(
        fallbacks: &'a [FallbackSlot],
        cache: &'b mut FaceCache<'a>,
        idx: usize,
    ) -> Option<&'b Face<'a>> {
        cache.get(fallbacks, idx)
    }

    fn cache_slot(face: FontFace, font_index: u16) -> u16 {
        if font_index == 0 {
            match face {
                FontFace::Ui => 0,
                FontFace::Mono => 1,
                FontFace::MonoItalic => 2,
            }
        } else {
            2u16.saturating_add(font_index)
        }
    }

    /// Resolves `(font_index, GlyphId)` for `ch`, applying variation selector
    /// `vs` and color-emoji preference when appropriate. Lazily parses and
    /// caches fallback [`Face`]s in `fallback_faces` for the duration of the
    /// layout call.
    fn resolve_char<'a>(
        fallbacks: &'a [FallbackSlot],
        primary: &Face<'_>,
        fallback_faces: &mut FaceCache<'a>,
        ch: char,
        vs: Option<char>,
        prefer_color: bool,
        sticky_font: Option<u16>,
    ) -> Option<(u16, GlyphId)> {
        let lookup_in = |f: &Face<'_>| -> Option<GlyphId> {
            if let Some(v) = vs
                && let Some(gid) = f.glyph_variation_index(ch, v)
            {
                return Some(gid);
            }
            f.glyph_index(ch).filter(|g| g.0 != 0)
        };

        // Keep emoji ZWJ/modifier sequences inside the same fallback font so GSUB
        // ligatures (e.g., family/profession ZWJ sequences) can combine.
        if let Some(sticky) = sticky_font
            && sticky > 0
            && let Some(fb) =
                Self::fallback_face(fallbacks, fallback_faces, usize::from(sticky - 1))
            && let Some(gid) = lookup_in(fb)
        {
            return Some((sticky, gid));
        }

        // For emoji presentation, prefer a color emoji font (COLR/CBDT/sbix) first.
        if prefer_color {
            if face_has_color_tables(primary)
                && let Some(gid) = lookup_in(primary)
            {
                return Some((0, gid));
            }
            for idx in 0..fallbacks.len() {
                if !fallbacks[idx].is_color_font() {
                    continue;
                }
                if let Some(fb) = Self::fallback_face(fallbacks, fallback_faces, idx)
                    && let Some(gid) = lookup_in(fb)
                {
                    return Some(((idx + 1) as u16, gid));
                }
            }
        }

        // Try primary font.
        if let Some(gid) = lookup_in(primary) {
            return Some((0, gid));
        }

        // Try fallback fonts in priority order.
        for idx in 0..fallbacks.len() {
            if let Some(fb) = Self::fallback_face(fallbacks, fallback_faces, idx)
                && let Some(gid) = lookup_in(fb)
            {
                return Some(((idx + 1) as u16, gid));
            }
        }

        // Fall back to replacement character in primary font.
        primary.glyph_index('\u{fffd}').map(|gid| (0, gid))
    }

    /// Scaled vertical metrics for `face` at `pixel_size`.
    pub fn metrics(&self, face: FontFace, pixel_size: u16) -> FontMetrics {
        if pixel_size == 0 {
            return FontMetrics {
                ascender: 0,
                descender: 0,
                line_height: 0,
                baseline: 0,
            };
        }
        let Ok(parsed) = Face::parse(self.face_bytes(face), 0) else {
            return FontMetrics {
                ascender: 0,
                descender: 0,
                line_height: 0,
                baseline: 0,
            };
        };
        let scale = f32::from(pixel_size) / f32::from(parsed.units_per_em());
        let ascender = (f32::from(parsed.ascender()) * scale).ceil() as i32;
        let descender = (f32::from(parsed.descender()) * scale).floor() as i32;
        let line_gap = (f32::from(parsed.line_gap()) * scale).round() as i32;
        let line_height = (ascender - descender + line_gap).max(i32::from(pixel_size));
        FontMetrics {
            ascender,
            descender,
            line_height,
            baseline: ascender,
        }
    }

    /// Lays out `text` in `face` at `pixel_size` with BiDi reordering, complex
    /// script shaping, multi-font fallback, and kerning without rasterizing.
    pub fn layout(&self, text: &str, face: FontFace, pixel_size: u16) -> TextRun {
        self.layout_with_direction(text, face, pixel_size, false, BaseDirection::Auto)
    }

    /// Like [`Self::layout`], optionally substituting OpenType `tnum`
    /// (tabular figures) glyphs when `tabular` is true.
    pub fn layout_with_options(
        &self,
        text: &str,
        face: FontFace,
        pixel_size: u16,
        tabular: bool,
    ) -> TextRun {
        self.layout_with_direction(text, face, pixel_size, tabular, BaseDirection::Auto)
    }

    /// Full text layout with explicit [`BaseDirection`] control.
    pub fn layout_with_direction(
        &self,
        text: &str,
        face: FontFace,
        pixel_size: u16,
        tabular: bool,
        direction: BaseDirection,
    ) -> TextRun {
        if text.len() > RUN_CACHE_MAX_TEXT {
            return self.shape_line(text, face, pixel_size, tabular, direction);
        }
        let key = RunKey {
            text: text.into(),
            face,
            pixel_size,
            tabular,
            direction,
        };
        if let Some(run) = self.runs.borrow_mut().get(&key) {
            return run.clone();
        }
        let run = self.shape_line(text, face, pixel_size, tabular, direction);
        let bytes = text.len() + std::mem::size_of_val(run.glyphs.as_slice());
        self.runs.borrow_mut().insert(key, run.clone(), bytes);
        run
    }

    fn shape_line(
        &self,
        text: &str,
        face: FontFace,
        pixel_size: u16,
        tabular: bool,
        direction: BaseDirection,
    ) -> TextRun {
        let Ok(primary) = Face::parse(self.face_bytes(face), 0) else {
            return TextRun {
                face,
                pixel_size,
                baseline: 0,
                ascender: 0,
                descender: 0,
                line_height: 0,
                width: 0,
                rtl: false,
                glyphs: Vec::new(),
            };
        };
        if pixel_size == 0 {
            return TextRun {
                face,
                pixel_size,
                baseline: 0,
                ascender: 0,
                descender: 0,
                line_height: 0,
                width: 0,
                rtl: false,
                glyphs: Vec::new(),
            };
        }
        let primary_scale = f32::from(pixel_size) / f32::from(primary.units_per_em());
        let ascender = (f32::from(primary.ascender()) * primary_scale).ceil() as i32;
        let descender = (f32::from(primary.descender()) * primary_scale).floor() as i32;
        let line_gap = (f32::from(primary.line_gap()) * primary_scale).round() as i32;
        let line_height = (ascender - descender + line_gap).max(i32::from(pixel_size));

        let mut glyphs = Vec::with_capacity(text.len());
        let (x, rtl) = Self::shape_text(
            &mut self.shaping.borrow_mut(),
            face,
            &primary,
            &self.fallbacks,
            text,
            pixel_size,
            tabular,
            direction,
            |glyph, _, _| glyphs.push(glyph),
        );

        TextRun {
            face,
            pixel_size,
            baseline: ascender,
            ascender,
            descender,
            line_height,
            width: x,
            rtl,
            glyphs,
        }
    }

    /// BiDi reordering, itemizing, fallback and shaping of one line. Hands
    /// each positioned glyph and its source byte offset to `sink`, and
    /// returns the pen width and whether the paragraph is right-to-left.
    #[expect(
        clippy::too_many_arguments,
        reason = "text layout/draw hot path: flat parameters avoid a per-call options struct"
    )]
    fn shape_text(
        shaping: &mut ShapeCaches,
        face: FontFace,
        primary: &Face<'_>,
        fallbacks: &[FallbackSlot],
        text: &str,
        pixel_size: u16,
        tabular: bool,
        direction: BaseDirection,
        mut sink: impl FnMut(PositionedGlyph, u32, bool),
    ) -> (i32, bool) {
        let bidi_info = bidi::reorder_line(text, direction);
        let mut fallback_faces = FaceCache::default();
        let mut x = 0i32;

        for visual_run in &bidi_info.runs {
            let slice = &text[visual_run.start..visual_run.end];
            let is_rtl = visual_run.is_rtl();
            let chars: Vec<(usize, char)> = slice.char_indices().collect();

            // Itemize into contiguous (font_index, script) shaping runs.
            let mut item_font: Option<u16> = None;
            let mut item_script = Script::Common;
            let mut item_inputs: Vec<ShapeInput> = Vec::new();
            let mut sticky_emoji_font: Option<u16> = None;

            let mut idx = 0;
            while idx < chars.len() {
                let (rel_offset, raw_ch) = chars[idx];
                idx += 1;

                if bidi::is_bidi_control(raw_ch) {
                    continue;
                }
                if raw_ch == '\u{FE0E}' || raw_ch == '\u{FE0F}' {
                    continue;
                }

                // Peek variation selector immediately following this character.
                let vs = chars
                    .get(idx)
                    .map(|&(_, c)| c)
                    .filter(|&c| c == '\u{FE0E}' || c == '\u{FE0F}');
                if vs.is_some() {
                    idx += 1;
                }

                let ch = if is_rtl {
                    bidi::mirror_char(raw_ch)
                } else {
                    raw_ch
                };

                let prefer_color = match vs {
                    Some('\u{FE0F}') => true,
                    Some('\u{FE0E}') => false,
                    _ => is_emoji_presentation(ch),
                };

                let is_emoji_joiner = ch == '\u{200D}' || is_emoji_modifier(ch) || ch == '\u{20E3}';
                let sticky = if is_emoji_joiner || prefer_color {
                    sticky_emoji_font
                } else {
                    sticky_emoji_font = None;
                    None
                };

                let Some((font_index, glyph_id)) = Self::resolve_char(
                    fallbacks,
                    primary,
                    &mut fallback_faces,
                    ch,
                    vs,
                    prefer_color,
                    sticky,
                ) else {
                    continue;
                };

                if prefer_color || is_emoji_joiner {
                    sticky_emoji_font = Some(font_index);
                }

                let ch_script = Script::of(ch);
                let flush = item_font.is_some_and(|f| f != font_index)
                    || (ch_script != Script::Common
                        && item_script != Script::Common
                        && ch_script != item_script);

                if flush && let Some(fi) = item_font {
                    let parsed = if fi == 0 {
                        Some(primary)
                    } else {
                        Self::fallback_face(fallbacks, &mut fallback_faces, usize::from(fi - 1))
                    };
                    if let Some(parsed) = parsed {
                        Self::shape_and_emit(
                            shaping.of(face, fi),
                            parsed,
                            fi,
                            pixel_size,
                            item_script,
                            is_rtl,
                            tabular,
                            &item_inputs,
                            &mut x,
                            &mut sink,
                        );
                    }
                    item_inputs.clear();
                    item_script = Script::Common;
                }

                item_font = Some(font_index);
                if ch_script != Script::Common {
                    item_script = ch_script;
                }
                item_inputs.push(ShapeInput {
                    ch,
                    glyph_id,
                    cluster: (visual_run.start + rel_offset) as u32,
                });
            }

            if !item_inputs.is_empty()
                && let Some(fi) = item_font
            {
                let parsed = if fi == 0 {
                    Some(primary)
                } else {
                    Self::fallback_face(fallbacks, &mut fallback_faces, usize::from(fi - 1))
                };
                if let Some(parsed) = parsed {
                    Self::shape_and_emit(
                        shaping.of(face, fi),
                        parsed,
                        fi,
                        pixel_size,
                        item_script,
                        is_rtl,
                        tabular,
                        &item_inputs,
                        &mut x,
                        &mut sink,
                    );
                }
            }
        }

        (x, bidi_info.is_rtl())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "text layout/draw hot path: flat parameters avoid a per-call options struct"
    )]
    fn shape_and_emit(
        shaping: &mut ShapeCache,
        parsed: &Face<'_>,
        font_index: u16,
        pixel_size: u16,
        script: Script,
        is_rtl: bool,
        tabular: bool,
        inputs: &[ShapeInput],
        pen_x: &mut i32,
        sink: &mut impl FnMut(PositionedGlyph, u32, bool),
    ) {
        let scale = f32::from(pixel_size) / f32::from(parsed.units_per_em().max(1));
        let shaped = shaper::shape_run(parsed, shaping, inputs, script, is_rtl, tabular);
        for g in shaped {
            let mut advance = (g.x_advance as f32 * scale).round() as i32;
            // Bitmap-only emoji fonts (CBDT/sbix) may omit hmtx advances for some glyphs.
            if advance == 0
                && let Some(strike) = parsed.glyph_raster_image(g.glyph_id, pixel_size)
                && strike.pixels_per_em > 0
            {
                advance = (f32::from(strike.width) * f32::from(pixel_size)
                    / f32::from(strike.pixels_per_em))
                .round() as i32;
            }
            let x_off = (g.x_offset as f32 * scale).round() as i32;
            // OpenType y_offset is +up; screen y is +down.
            let y_off = -(g.y_offset as f32 * scale).round() as i32;
            sink(
                PositionedGlyph {
                    glyph_id: g.glyph_id.0,
                    font_index,
                    x: *pen_x + x_off,
                    y: y_off,
                    advance,
                },
                g.cluster,
                is_rtl,
            );
            *pen_x += advance;
        }
    }

    /// Lays out fixed-grid monospace `(column, character)` cells at exact
    /// multiples of `cell_width` in [`FontFace::Mono`] (falling back to the UI
    /// face when no separate monospace font is loaded).
    #[cfg(test)]
    pub fn layout_mono_grid(
        &self,
        cells: &[(i32, char)],
        cell_width: i32,
        pixel_size: u16,
    ) -> TextRun {
        self.layout_mono_grid_face(cells, cell_width, FontFace::Mono, pixel_size)
    }

    /// Lays out fixed-grid monospace `(column, character)` cells at exact
    /// multiples of `cell_width` using `face` (e.g. [`FontFace::Mono`] or
    /// [`FontFace::MonoItalic`]).
    pub fn layout_mono_grid_face(
        &self,
        cells: &[(i32, char)],
        cell_width: i32,
        face: FontFace,
        pixel_size: u16,
    ) -> TextRun {
        let Ok(parsed) = Face::parse(self.face_bytes(face), 0) else {
            return TextRun {
                face,
                pixel_size,
                baseline: 0,
                ascender: 0,
                descender: 0,
                line_height: 0,
                width: 0,
                rtl: false,
                glyphs: Vec::new(),
            };
        };
        if pixel_size == 0 || cell_width <= 0 {
            return TextRun {
                face,
                pixel_size,
                baseline: 0,
                ascender: 0,
                descender: 0,
                line_height: 0,
                width: 0,
                rtl: false,
                glyphs: Vec::new(),
            };
        }
        let scale = f32::from(pixel_size) / f32::from(parsed.units_per_em());
        let ascender = (f32::from(parsed.ascender()) * scale).ceil() as i32;
        let descender = (f32::from(parsed.descender()) * scale).floor() as i32;
        let line_gap = (f32::from(parsed.line_gap()) * scale).round() as i32;
        let line_height = (ascender - descender + line_gap).max(i32::from(pixel_size));

        let mut fallback_faces = FaceCache::default();
        let mut glyphs = Vec::with_capacity(cells.len());
        let mut max_right = 0i32;
        let ascii = (face != FontFace::Ui).then(|| {
            self.mono_ascii.get_or_init(|| {
                std::array::from_fn(|at| parsed.glyph_index(at as u8 as char).map_or(0, |id| id.0))
            })
        });
        for &(col, character) in cells {
            let plain = ascii
                .and_then(|glyphs| glyphs.get(character as usize))
                .filter(|&&glyph| glyph != 0)
                .map(|&glyph| (0, GlyphId(glyph)));
            let Some((font_index, glyph)) = plain.or_else(|| {
                Self::resolve_char(
                    &self.fallbacks,
                    &parsed,
                    &mut fallback_faces,
                    character,
                    None,
                    is_emoji_presentation(character),
                    None,
                )
            }) else {
                continue;
            };
            let x = col * cell_width;
            glyphs.push(PositionedGlyph {
                glyph_id: glyph.0,
                font_index,
                x,
                y: 0,
                advance: cell_width,
            });
            max_right = max_right.max(x + cell_width);
        }

        TextRun {
            face,
            pixel_size,
            baseline: ascender,
            ascender,
            descender,
            line_height,
            width: max_right,
            rtl: false,
            glyphs,
        }
    }

    /// Enables the UI acceptance dump and updates the backdrop for transparent surfaces.
    pub fn set_contrast_backdrop(&mut self, color: u32) {
        let seen = self.contrast.map_or(0, |(_, seen)| seen);
        self.contrast = Some((color, seen));
    }

    /// Blends a laid-out [`TextRun`] at `(x, top)` onto `canvas` with
    /// gamma-correct coverage (and full premultiplied ARGB for color emoji),
    /// returning the final pen X coordinate (`x + run.width`).
    pub fn draw_run(
        &mut self,
        canvas: &mut Canvas<'_>,
        x: i32,
        top: i32,
        run: &TextRun,
        color: u32,
    ) -> i32 {
        if run.pixel_size == 0 || run.glyphs.is_empty() {
            return x + run.width;
        }
        let baseline = top + run.baseline;
        for positioned in &run.glyphs {
            let cached = self.cached_glyph(
                run.face,
                positioned.font_index,
                GlyphId(positioned.glyph_id),
                run.pixel_size,
                color,
            );
            match cached {
                CachedGlyph::Mask(mask) => {
                    if mask.width > 0 && mask.height > 0 {
                        let left = x + positioned.x + mask.left;
                        let glyph_top = baseline + positioned.y - mask.top;
                        if let Some((backdrop, seen)) = self.contrast.as_mut()
                            && let Some(rect) = canvas.clip.intersect(Rect {
                                x: left,
                                y: glyph_top,
                                width: mask.width,
                                height: mask.height,
                            })
                            && color >> 24 != 0
                        {
                            let cx = rect.x as usize + rect.width as usize / 2;
                            let cy = rect.y as usize + rect.height as usize / 2;
                            let background = crate::over(
                                canvas.pixels.area(rect)[cy * canvas.width as usize + cx],
                                *backdrop,
                            );
                            let alpha = color >> 24;
                            let rgb = [16, 8, 0].map(|shift| {
                                ((((color >> shift) & 255) * 255 / alpha).min(255)) as u8
                            });
                            let fg = crate::rgb_luma(rgb);
                            let bg = crate::rgb_luma(
                                [16, 8, 0].map(|shift| (background >> shift) as u8),
                            );
                            let side = |luma| u32::from(luma >= 0.5) + u32::from(luma > 0.5);
                            let bit = 1 << (3 * side(fg) + side(bg));
                            if *seen & bit == 0 {
                                *seen |= bit;
                                eprintln!(
                                    "crystal-contrast {} {fg:.9} {bg:.9} {color:08x} {background:08x}",
                                    std::env::args().next().unwrap_or_default()
                                );
                            }
                        }
                        canvas.blit_mask_gamma(
                            left,
                            glyph_top,
                            mask.width,
                            mask.height,
                            &mask.alpha,
                            color,
                        );
                    }
                }
                CachedGlyph::Color(bmp) => {
                    if bmp.width > 0 && bmp.height > 0 {
                        let left = x + positioned.x + bmp.left;
                        let glyph_top = baseline + positioned.y - bmp.top;
                        canvas.blit_argb(left, glyph_top, bmp.width, bmp.height, &bmp.pixels);
                    }
                }
            }
        }
        x + run.width
    }

    /// Advance width of `text` in `face` at `pixel_size`, matching [`Self::layout`].
    pub fn measure_face(&self, text: &str, face: FontFace, pixel_size: u16) -> i32 {
        self.measure_face_with_options(text, face, pixel_size, false)
    }

    /// Like [`Self::measure_face`], optionally applying OpenType `tnum`
    /// tabular-figure substitutions matching [`Self::layout_with_options`].
    pub fn measure_face_with_options(
        &self,
        text: &str,
        face: FontFace,
        pixel_size: u16,
        tabular: bool,
    ) -> i32 {
        self.layout_with_options(text, face, pixel_size, tabular)
            .width
    }

    /// Advance width of `text` in [`FontFace::Ui`] at `pixel_size`, matching
    /// [`Self::draw`] and [`Self::layout`].
    pub fn measure(&mut self, text: &str, pixel_size: u16) -> i32 {
        self.measure_face(text, FontFace::Ui, pixel_size)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "text layout/draw hot path: flat parameters avoid a per-call options struct"
    )]
    pub fn draw(
        &mut self,
        pixels: &mut [u32],
        width: u32,
        height: u32,
        x: i32,
        top: i32,
        text: &str,
        color: u32,
        pixel_size: u16,
    ) -> i32 {
        let clip = Rect {
            x: 0,
            y: 0,
            width,
            height,
        };
        self.draw_clipped(pixels, width, height, clip, x, top, text, color, pixel_size)
    }

    /// Like [`Self::draw`], but touches only pixels inside `clip`.
    #[expect(
        clippy::too_many_arguments,
        reason = "text layout/draw hot path: flat parameters avoid a per-call options struct"
    )]
    pub fn draw_clipped(
        &mut self,
        pixels: &mut [u32],
        width: u32,
        height: u32,
        clip: Rect,
        x: i32,
        top: i32,
        text: &str,
        color: u32,
        pixel_size: u16,
    ) -> i32 {
        if pixels.len() != width as usize * height as usize || pixel_size == 0 {
            return x;
        }
        let mut canvas = Canvas::new(pixels, width, height);
        canvas.set_clip(clip);
        let clip = canvas.clip();
        if clip.width == 0 || clip.height == 0 {
            return x;
        }
        let run = self.layout(text, FontFace::Ui, pixel_size);
        self.draw_run(&mut canvas, x, top, &run, color)
    }

    fn cached_glyph(
        &mut self,
        face: FontFace,
        font_index: u16,
        glyph: GlyphId,
        pixel_size: u16,
        foreground: u32,
    ) -> CachedGlyph {
        let slot = Self::cache_slot(face, font_index);
        let shared_key = (slot, glyph.0, pixel_size, None);
        if let Some(cached) = self.cache.get(&shared_key) {
            return cached.clone();
        }
        let fg_key = (slot, glyph.0, pixel_size, Some(foreground));
        if let Some(cached) = self.cache.get(&fg_key) {
            return cached.clone();
        }
        let rendered = self.rasterize_glyph(face, font_index, glyph, pixel_size, foreground);
        let key = match &rendered {
            CachedGlyph::Color(bmp) if bmp.uses_foreground => fg_key,
            _ => shared_key,
        };
        self.cache
            .insert(key, rendered.clone(), rendered.payload_bytes());
        rendered
    }

    fn rasterize_glyph(
        &mut self,
        face: FontFace,
        font_index: u16,
        glyph: GlyphId,
        pixel_size: u16,
        foreground: u32,
    ) -> CachedGlyph {
        const ITALIC_SLANT: f32 = 0.21;
        let slant = if font_index == 0 && face == FontFace::MonoItalic {
            ITALIC_SLANT
        } else {
            0.0
        };
        let Some(face_bytes) = self.font_bytes_for_index(face, font_index) else {
            return CachedGlyph::Mask(empty_mask());
        };
        let collection_index = font_index
            .checked_sub(1)
            .and_then(|i| self.fallbacks.get(usize::from(i)))
            .map_or(0, FallbackSlot::index);
        let parsed = match Face::parse(&face_bytes, collection_index) {
            Ok(f) => f,
            Err(_) => return CachedGlyph::Mask(empty_mask()),
        };

        // Check color glyph tables (COLR v0/v1 and CBDT/CBLC/sbix) first.
        if color_glyph::is_color_glyph(&parsed, glyph, pixel_size)
            && let Some(bmp) = color_glyph::rasterize_color_glyph(
                &parsed,
                glyph,
                pixel_size,
                foreground,
                &mut self.filler,
                &mut self.mask_scratch,
            )
        {
            return CachedGlyph::Color(bmp);
        }

        let scale = f32::from(pixel_size) / f32::from(parsed.units_per_em());
        self.raw_path.clear();
        let Some(bounds) = parsed.outline_glyph(
            glyph,
            &mut PathOutline {
                path: &mut self.raw_path,
                slant,
            },
        ) else {
            return CachedGlyph::Mask(empty_mask());
        };
        let x_min = f32::from(bounds.x_min) + f32::from(bounds.y_min).min(0.0) * slant;
        let x_max = f32::from(bounds.x_max) + f32::from(bounds.y_max).max(0.0) * slant;
        let left = (x_min * scale).floor() as i32 - 1;
        let right = (x_max * scale).ceil() as i32 + 1;
        let bottom = (f32::from(bounds.y_min) * scale).floor() as i32 - 1;
        let top = (f32::from(bounds.y_max) * scale).ceil() as i32 + 1;
        let width = right.saturating_sub(left) as u32;
        let height = top.saturating_sub(bottom) as u32;
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            return CachedGlyph::Mask(GlyphMask {
                width: 0,
                height: 0,
                left,
                top,
                alpha: Arc::from([]),
            });
        }
        self.mask_scratch.resize(width, height);
        let transform = Transform2D::scale_translate(scale, -scale, -left as f32, top as f32);
        self.filler
            .fill_mask_transformed(&self.raw_path, transform, &mut self.mask_scratch);
        CachedGlyph::Mask(GlyphMask {
            width,
            height,
            left,
            top,
            alpha: Arc::from(self.mask_scratch.pixels()),
        })
    }

    pub fn cached_glyphs(&self) -> usize {
        self.cache.len()
    }

    pub fn cache_bytes(&self) -> usize {
        self.cache.bytes()
    }

    pub fn cache_budget(&self) -> usize {
        self.cache.budget()
    }
}

/// Returns true if `ch` has default Emoji_Presentation per Unicode UTS #51
/// (or is a Regional Indicator symbol).
fn is_emoji_presentation(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x231A..=0x231B
            | 0x23E9..=0x23EC
            | 0x23F0
            | 0x23F3
            | 0x25FD..=0x25FE
            | 0x2614..=0x2615
            | 0x2648..=0x2653
            | 0x267F
            | 0x2693
            | 0x26A1
            | 0x26AA..=0x26AB
            | 0x26BD..=0x26BE
            | 0x26C4..=0x26C5
            | 0x26CE
            | 0x26D4
            | 0x26EA
            | 0x26F2..=0x26F3
            | 0x26F5
            | 0x26FA
            | 0x26FD
            | 0x2705
            | 0x270A..=0x270B
            | 0x2728
            | 0x274C
            | 0x274E
            | 0x2753..=0x2755
            | 0x2757
            | 0x2795..=0x2797
            | 0x27B0
            | 0x27BF
            | 0x2B1B..=0x2B1C
            | 0x2B50
            | 0x2B55
            | 0x1F004
            | 0x1F0CF
            | 0x1F18E
            | 0x1F191..=0x1F19A
            | 0x1F1E6..=0x1F1FF
            | 0x1F201
            | 0x1F21A
            | 0x1F22F
            | 0x1F232..=0x1F236
            | 0x1F238..=0x1F23A
            | 0x1F250..=0x1F251
            | 0x1F300..=0x1F320
            | 0x1F32D..=0x1F335
            | 0x1F337..=0x1F37C
            | 0x1F37E..=0x1F393
            | 0x1F3A0..=0x1F3CA
            | 0x1F3CF..=0x1F3D3
            | 0x1F3E0..=0x1F3F0
            | 0x1F3F4
            | 0x1F3F8..=0x1F43E
            | 0x1F440
            | 0x1F442..=0x1F4FC
            | 0x1F4FF..=0x1F53D
            | 0x1F54B..=0x1F54E
            | 0x1F550..=0x1F567
            | 0x1F57A
            | 0x1F595..=0x1F596
            | 0x1F5A4
            | 0x1F5FB..=0x1F64F
            | 0x1F680..=0x1F6C5
            | 0x1F6CC
            | 0x1F6D0..=0x1F6D2
            | 0x1F6D5..=0x1F6D7
            | 0x1F6DC..=0x1F6DF
            | 0x1F6EB..=0x1F6EC
            | 0x1F6F4..=0x1F6FC
            | 0x1F7E0..=0x1F7EB
            | 0x1F7F0
            | 0x1F90C..=0x1F93A
            | 0x1F93C..=0x1F945
            | 0x1F947..=0x1F9FF
            | 0x1FA70..=0x1FA7C
            | 0x1FA80..=0x1FA89
            | 0x1FA8F..=0x1FAC6
            | 0x1FACE..=0x1FADC
            | 0x1FADF..=0x1FAE9
            | 0x1FAF0..=0x1FAF8
    )
}

fn is_emoji_modifier(ch: char) -> bool {
    matches!(ch as u32, 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F)
}

fn empty_mask() -> GlyphMask {
    GlyphMask {
        width: 0,
        height: 0,
        left: 0,
        top: 0,
        alpha: Arc::from([]),
    }
}

struct PathOutline<'a> {
    path: &'a mut Path,
    slant: f32,
}

impl OutlineBuilder for PathOutline<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.path.move_to(x + y * self.slant, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(x + y * self.slant, y);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.path
            .quad_to(x1 + y1 * self.slant, y1, x + y * self.slant, y);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.path.cubic_to(
            x1 + y1 * self.slant,
            y1,
            x2 + y2 * self.slant,
            y2,
            x + y * self.slant,
            y,
        );
    }

    fn close(&mut self) {
        self.path.close();
    }
}

fn resolve_glyph(face: &Face<'_>, character: char, _tabular: bool) -> Option<GlyphId> {
    face.glyph_index(character)
        .or_else(|| face.glyph_index('\u{fffd}'))
}

fn kerning(face: &Face<'_>, left: GlyphId, right: GlyphId, scale: f32) -> i32 {
    let value = face
        .tables()
        .kern
        .into_iter()
        .flat_map(|table| table.subtables)
        .filter(|table| table.horizontal && !table.variable && !table.has_cross_stream)
        .find_map(|table| table.glyphs_kerning(left, right))
        .unwrap_or(0);
    (f32::from(value) * scale).round() as i32
}

const UI_GEIST: &[&str] = &[
    "Geist-Regular.ttf",
    "Geist-Regular.otf",
    "Geist[wght].ttf",
    "geist/Geist-Regular.ttf",
    "geist/Geist-Regular.otf",
    "geist/Geist[wght].ttf",
    "Geist/Geist-Regular.ttf",
    "Geist/Geist-Regular.otf",
    "Geist/Geist[wght].ttf",
    "geist-font/Geist-Regular.ttf",
    "geist-font/Geist-Regular.otf",
    "TTF/Geist-Regular.ttf",
    "TTF/Geist[wght].ttf",
    "OTF/Geist-Regular.otf",
    "truetype/geist/Geist-Regular.ttf",
    "opentype/geist/Geist-Regular.otf",
];

const UI_ADWAITA: &[&str] = &[
    "Adwaita/AdwaitaSans-Regular.ttf",
    "adwaita-sans-fonts/AdwaitaSans-Regular.ttf",
    "adwaita/AdwaitaSans-Regular.ttf",
    "truetype/adwaita/AdwaitaSans-Regular.ttf",
];

const UI_CANTARELL: &[&str] = &[
    "cantarell/Cantarell-Regular.otf",
    "cantarell/Cantarell-VF.otf",
    "OTF/Cantarell-Regular.otf",
    "OTF/Cantarell-VF.otf",
    "opentype/cantarell/Cantarell-Regular.otf",
    "abattis-cantarell-fonts/Cantarell-Regular.otf",
    "abattis-cantarell-vf-fonts/Cantarell-VF.otf",
];

const UI_DEJAVU: &[&str] = &[
    "TTF/DejaVuSans.ttf",
    "truetype/dejavu/DejaVuSans.ttf",
    "dejavu/DejaVuSans.ttf",
    "dejavu-sans-fonts/DejaVuSans.ttf",
];

const UI_LIBERATION: &[&str] = &[
    "liberation/LiberationSans-Regular.ttf",
    "liberation-sans/LiberationSans-Regular.ttf",
    "truetype/liberation/LiberationSans-Regular.ttf",
];

const MONO_GEIST: &[&str] = &[
    "GeistMono-Regular.ttf",
    "GeistMono-Regular.otf",
    "GeistMono[wght].ttf",
    "geist-mono/GeistMono-Regular.ttf",
    "geist-mono/GeistMono-Regular.otf",
    "geist-mono/GeistMono[wght].ttf",
    "GeistMono/GeistMono-Regular.ttf",
    "GeistMono/GeistMono-Regular.otf",
    "geist/GeistMono-Regular.ttf",
    "geist/GeistMono-Regular.otf",
    "TTF/GeistMono-Regular.ttf",
    "OTF/GeistMono-Regular.otf",
    "truetype/geist-mono/GeistMono-Regular.ttf",
    "opentype/geist-mono/GeistMono-Regular.otf",
];

const MONO_JETBRAINS: &[&str] = &[
    "TTF/JetBrainsMono-Regular.ttf",
    "TTF/JetBrainsMonoNL-Regular.ttf",
    "jetbrains-mono/JetBrainsMono-Regular.ttf",
    "jetbrains-mono-fonts/JetBrainsMono-Regular.ttf",
    "truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
];

const MONO_DEJAVU: &[&str] = &[
    "TTF/DejaVuSansMono.ttf",
    "truetype/dejavu/DejaVuSansMono.ttf",
    "dejavu/DejaVuSansMono.ttf",
    "dejavu-sans-mono-fonts/DejaVuSansMono.ttf",
];

const MONO_FALLBACK: &[&str] = &[
    "Adwaita/AdwaitaMono-Regular.ttf",
    "liberation/LiberationMono-Regular.ttf",
];

/// The face of a font collection (`.ttc`) that suits the locale: CJK
/// collections hold one face per region, and the first (Japanese in Noto
/// Sans CJK) draws Chinese text with Japanese glyph forms. Picks the face
/// whose family name ends in the locale's region tag (`SC`, `TC`, `HK`,
/// `KR`, `JP`); 0 for a single-face file or no match.
fn collection_face_for_locale(data: &[u8]) -> u32 {
    let Some(count) = ttf_parser::fonts_in_collection(data) else {
        return 0;
    };
    let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
        .into_iter()
        .filter_map(|key| std::env::var(key).ok())
        .find(|value| !value.is_empty())
        .unwrap_or_default();
    let Some(tag) = cjk_region_tag(&locale) else {
        return 0;
    };
    (0..count.min(32))
        .find(|&index| {
            Face::parse(data, index).is_ok_and(|face| {
                face.names().into_iter().any(|name| {
                    matches!(
                        name.name_id,
                        ttf_parser::name_id::FAMILY | ttf_parser::name_id::TYPOGRAPHIC_FAMILY
                    ) && name
                        .to_string()
                        .is_some_and(|family| family.ends_with(&format!(" {tag}")))
                })
            })
        })
        .unwrap_or(0)
}

/// The Noto CJK region tag for a POSIX locale (`zh_TW.UTF-8` → `TC`).
fn cjk_region_tag(locale: &str) -> Option<&'static str> {
    let lang = locale.split(['.', '@']).next().unwrap_or("");
    let (language, region) = lang.split_once(['_', '-']).unwrap_or((lang, ""));
    match language {
        "zh" => Some(match region {
            "TW" | "Hant" => "TC",
            "HK" | "MO" => "HK",
            _ => "SC",
        }),
        "ja" => Some("JP"),
        "ko" => Some("KR"),
        _ => None,
    }
}

/// Font files under the font roots, from one bounded walk, so a font found
/// under another directory than the fixed lists name is still used. Built
/// only when a lookup misses and dropped once fonts are chosen.
struct FontScan {
    files: Vec<PathBuf>,
}

/// Directories and files a scan visits at most, so a huge or looping font
/// tree costs a bounded amount of startup work.
const SCAN_MAX_ENTRIES: usize = 16 * 1024;
const SCAN_MAX_DEPTH: usize = 6;

impl FontScan {
    fn new(roots: &[PathBuf]) -> Self {
        let mut files = Vec::new();
        let mut dirs: Vec<(PathBuf, usize)> = roots.iter().map(|r| (r.clone(), 0)).collect();
        let mut seen = 0usize;
        while let Some((dir, depth)) = dirs.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                seen += 1;
                if seen > SCAN_MAX_ENTRIES {
                    return Self::sorted(files);
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if kind.is_dir() {
                    if depth < SCAN_MAX_DEPTH {
                        dirs.push((path, depth + 1));
                    }
                } else if path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| {
                        ["ttf", "otf", "ttc"]
                            .iter()
                            .any(|known| ext.eq_ignore_ascii_case(known))
                    })
                {
                    files.push(path);
                }
            }
        }
        Self::sorted(files)
    }

    fn sorted(mut files: Vec<PathBuf>) -> Self {
        files.sort_by(|a, b| a.file_name().cmp(&b.file_name()).then_with(|| a.cmp(b)));
        Self { files }
    }

    /// A file named `name`, wherever it lies.
    fn by_name(&self, name: &str) -> Option<&PathBuf> {
        let at = self.files.partition_point(|p| {
            p.file_name()
                .is_some_and(|n| n < std::ffi::OsStr::new(name))
        });
        self.files
            .get(at)
            .filter(|p| p.file_name() == Some(std::ffi::OsStr::new(name)))
    }

    /// Noto script faces the fixed lists do not name (`NotoSansAdlam-Regular.ttf`),
    /// one regular sans face a script, at most [`MAX_EXTRA_FALLBACKS`]:
    /// scripts in everyday use first, then the rest by name.
    fn extra_script_fonts(&self) -> Vec<PathBuf> {
        let mut candidates: Vec<(&str, &PathBuf)> = self
            .files
            .iter()
            .filter_map(|path| {
                let name = path.file_name()?.to_str()?;
                let (script, _) = name.strip_prefix("NotoSans")?.split_once("-Regular.")?;
                let variant = [
                    "Mono",
                    "Display",
                    "UI",
                    "Looped",
                    "Condensed",
                    "CJK",
                    "Symbols",
                ]
                .iter()
                .any(|v| script.contains(v));
                (!script.is_empty() && !variant).then_some((script, path))
            })
            .collect();
        // Stable: within each group the scan's name order stays.
        candidates.sort_by_key(|(script, _)| !LIVING_SCRIPTS.contains(script));
        candidates.dedup_by(|a, b| a.0 == b.0);
        candidates
            .into_iter()
            .take(MAX_EXTRA_FALLBACKS)
            .map(|(_, path)| path.clone())
            .collect()
    }
}

/// Noto script names in everyday use that the fixed lists leave out; they
/// win the [`MAX_EXTRA_FALLBACKS`] places over historic scripts.
const LIVING_SCRIPTS: &[&str] = &[
    "Adlam",
    "Armenian",
    "Balinese",
    "Bamum",
    "Batak",
    "Buginese",
    "CanadianAboriginal",
    "Chakma",
    "Cham",
    "Cherokee",
    "Ethiopic",
    "Georgian",
    "HanifiRohingya",
    "Javanese",
    "KayahLi",
    "Lepcha",
    "Limbu",
    "Lisu",
    "Math",
    "MeeteiMayek",
    "Mongolian",
    "Mro",
    "NKo",
    "NewTaiLue",
    "Newa",
    "OlChiki",
    "Oriya",
    "Osage",
    "Saurashtra",
    "Sundanese",
    "SylotiNagri",
    "Syriac",
    "Tagalog",
    "TaiLe",
    "TaiTham",
    "TaiViet",
    "Thaana",
    "Tibetan",
    "Tifinagh",
    "Vai",
    "Wancho",
    "Yi",
];

/// Scripts found by the scan beyond the fixed lists. Each is a lazy slot
/// (nothing is opened until a character misses every earlier face), and
/// the cap bounds how many a character no font has can open.
const MAX_EXTRA_FALLBACKS: usize = 64;

fn font_search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(data) = crystal_sys::dirs::data_home() {
        roots.push(data.join("fonts"));
    }
    roots.push(PathBuf::from("/usr/local/share/fonts"));
    roots.push(PathBuf::from("/usr/share/fonts"));
    roots
}

fn resolve_font_path(
    override_path: Option<&FsPath>,
    search_roots: &[PathBuf],
    families: &[&[&str]],
    scan: &std::cell::OnceCell<FontScan>,
) -> Option<PathBuf> {
    if let Some(path) = override_path
        && path.is_file()
    {
        return Some(path.to_path_buf());
    }
    for family in families {
        for root in search_roots {
            for relative in *family {
                let candidate = root.join(relative);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        // The same file installed somewhere else.
        let scan = scan.get_or_init(|| FontScan::new(search_roots));
        for relative in *family {
            let name = relative.rsplit('/').next().unwrap_or(relative);
            if let Some(found) = scan.by_name(name) {
                return Some(found.clone());
            }
        }
    }
    None
}

/// Returns the default UI font path: `CRYSTAL_FONT` (if set and valid), then
/// Geist, Adwaita Sans, Cantarell, DejaVu Sans, and Liberation Sans.
pub fn default_font_path() -> Option<PathBuf> {
    let override_path = std::env::var_os("CRYSTAL_FONT").map(PathBuf::from);
    let roots = font_search_roots();
    resolve_font_path(
        override_path.as_deref(),
        &roots,
        &[UI_GEIST, UI_ADWAITA, UI_CANTARELL, UI_DEJAVU, UI_LIBERATION],
        &std::cell::OnceCell::new(),
    )
}

/// Returns the default monospace font path: `CRYSTAL_MONO_FONT` (if set and
/// valid), then Geist Mono, JetBrains Mono,
/// DejaVu Sans Mono, and Adwaita/Liberation Mono.
pub fn default_mono_font_path() -> Option<PathBuf> {
    let override_path = std::env::var_os("CRYSTAL_MONO_FONT").map(PathBuf::from);
    let roots = font_search_roots();
    resolve_font_path(
        override_path.as_deref(),
        &roots,
        &[MONO_GEIST, MONO_JETBRAINS, MONO_DEJAVU, MONO_FALLBACK],
        &std::cell::OnceCell::new(),
    )
}

const FALLBACK_EMOJI: &[&str] = &[
    "noto/NotoColorEmoji.ttf",
    "truetype/noto/NotoColorEmoji.ttf",
    "google-noto-emoji-color-fonts/NotoColorEmoji.ttf",
    "emoji/NotoColorEmoji.ttf",
    "TTF/TwemojiMozilla.ttf",
    "twemoji/TwemojiMozilla.ttf",
    "noto-emoji/NotoColorEmoji.ttf",
];

const FALLBACK_ARABIC: &[&str] = &[
    "noto/NotoSansArabic-Regular.ttf",
    "noto/NotoNaskhArabic-Regular.ttf",
    "truetype/noto/NotoSansArabic-Regular.ttf",
    "google-noto-sans-arabic-fonts/NotoSansArabic-Regular.ttf",
];

const FALLBACK_HEBREW: &[&str] = &[
    "noto/NotoSansHebrew-Regular.ttf",
    "noto/NotoRashiHebrew-Regular.ttf",
    "truetype/noto/NotoSansHebrew-Regular.ttf",
    "google-noto-sans-hebrew-fonts/NotoSansHebrew-Regular.ttf",
];

const FALLBACK_DEVANAGARI: &[&str] = &[
    "noto/NotoSansDevanagari-Regular.ttf",
    "truetype/noto/NotoSansDevanagari-Regular.ttf",
    "google-noto-sans-devanagari-fonts/NotoSansDevanagari-Regular.ttf",
    "lohit-devanagari/Lohit-Devanagari.ttf",
];

const FALLBACK_INDIC_OTHER: &[&[&str]] = &[
    &[
        "noto/NotoSansBengali-Regular.ttf",
        "truetype/noto/NotoSansBengali-Regular.ttf",
    ],
    &[
        "noto/NotoSansTamil-Regular.ttf",
        "truetype/noto/NotoSansTamil-Regular.ttf",
    ],
    &[
        "noto/NotoSansTelugu-Regular.ttf",
        "truetype/noto/NotoSansTelugu-Regular.ttf",
    ],
    &[
        "noto/NotoSansKannada-Regular.ttf",
        "truetype/noto/NotoSansKannada-Regular.ttf",
    ],
    &[
        "noto/NotoSansMalayalam-Regular.ttf",
        "truetype/noto/NotoSansMalayalam-Regular.ttf",
    ],
    &[
        "noto/NotoSansGujarati-Regular.ttf",
        "truetype/noto/NotoSansGujarati-Regular.ttf",
    ],
    &[
        "noto/NotoSansGurmukhi-Regular.ttf",
        "truetype/noto/NotoSansGurmukhi-Regular.ttf",
    ],
    &[
        "noto/NotoSansSinhala-Regular.ttf",
        "truetype/noto/NotoSansSinhala-Regular.ttf",
    ],
];

const FALLBACK_THAI_SEA: &[&[&str]] = &[
    &[
        "noto/NotoSansThai-Regular.ttf",
        "truetype/noto/NotoSansThai-Regular.ttf",
        "google-noto-sans-thai-fonts/NotoSansThai-Regular.ttf",
    ],
    &[
        "noto/NotoSansLao-Regular.ttf",
        "truetype/noto/NotoSansLao-Regular.ttf",
    ],
    &[
        "noto/NotoSansMyanmar-Regular.ttf",
        "truetype/noto/NotoSansMyanmar-Regular.ttf",
    ],
    &[
        "noto/NotoSansKhmer-Regular.ttf",
        "truetype/noto/NotoSansKhmer-Regular.ttf",
    ],
];

const FALLBACK_CJK: &[&str] = &[
    "noto-cjk/NotoSansCJK-Regular.ttc",
    "opentype/noto/NotoSansCJK-Regular.ttc",
    "google-noto-sans-cjk-ttc-fonts/NotoSansCJK-Regular.ttc",
    "noto/NotoSansCJK-Regular.ttc",
];

const FALLBACK_SYMBOLS: &[&str] = &[
    "noto/NotoSansSymbols2-Regular.ttf",
    "noto/NotoSansSymbols-Regular.ttf",
    "truetype/noto/NotoSansSymbols2-Regular.ttf",
    "TTF/SymbolsNerdFontMono-Regular.ttf",
];

/// Returns ordered fallback font paths for color emoji, Arabic, Hebrew,
/// Devanagari/Indic, Thai/SEA, CJK, broad Unicode (`DejaVuSans`), and symbols,
/// each found by its usual path or, failing that, by file name anywhere
/// under the font roots; then other Noto script faces found there.
/// Files are only opened lazily when a character misses the primary font.
pub fn default_fallback_font_paths() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut push_unique = |path: PathBuf| {
        if path.is_file() && !out.contains(&path) {
            out.push(path);
        }
    };

    if let Some(emoji) = std::env::var_os("CRYSTAL_EMOJI_FONT") {
        push_unique(PathBuf::from(emoji));
    }
    if let Some(extra) = std::env::var_os("CRYSTAL_FALLBACK_FONTS") {
        for part in std::env::split_paths(&extra) {
            push_unique(part);
        }
    }

    let roots = font_search_roots();
    let scan = std::cell::OnceCell::new();
    for family in [
        FALLBACK_EMOJI,
        FALLBACK_ARABIC,
        FALLBACK_HEBREW,
        FALLBACK_DEVANAGARI,
    ] {
        if let Some(found) = resolve_font_path(None, &roots, &[family], &scan) {
            push_unique(found);
        }
    }
    for family in FALLBACK_INDIC_OTHER {
        if let Some(found) = resolve_font_path(None, &roots, &[family], &scan) {
            push_unique(found);
        }
    }
    for family in FALLBACK_THAI_SEA {
        if let Some(found) = resolve_font_path(None, &roots, &[family], &scan) {
            push_unique(found);
        }
    }
    for family in [FALLBACK_CJK, UI_DEJAVU, FALLBACK_SYMBOLS] {
        if let Some(found) = resolve_font_path(None, &roots, &[family], &scan) {
            push_unique(found);
        }
    }
    // Scripts the lists above do not name, last.
    for path in scan
        .get_or_init(|| FontScan::new(&roots))
        .extra_script_fonts()
    {
        push_unique(path);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_font::{Bytes, TestFont, rect_outline, single_substitution_gsub};

    fn unique_temp_dir(name: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "crystal-renderer-font-{}-{}-{n}",
            std::process::id(),
            name
        ))
    }

    #[test]
    fn installed_font_rasterizes_antialiased_cached_glyphs_within_budget() {
        let Some(path) = default_font_path() else {
            return;
        };
        let mut font = SoftwareFont::open(&path).unwrap();
        let mut pixels = vec![0xff101010; 160 * 48];
        let end = font.draw(&mut pixels, 160, 48, 4, 4, "Crystal AV", 0xffffffff, 20);
        assert!(end > 40);
        assert!(pixels.iter().any(|pixel| *pixel != 0xff101010));
        assert!(pixels.iter().any(|pixel| {
            let channel = pixel & 255;
            channel > 0x10 && channel < 0xff
        }));
        let cached = font.cached_glyphs();
        let bytes_before = font.cache_bytes();
        assert!(bytes_before > 0 && bytes_before <= GLYPH_CACHE_BUDGET);
        font.draw(&mut pixels, 160, 48, 4, 4, "Crystal AV", 0xffffffff, 20);
        assert_eq!(font.cached_glyphs(), cached);
        assert_eq!(font.cache_bytes(), bytes_before);

        // Layout and measure agree, and draw_run advances by run.width.
        let text = "AVATAR Crystal 0123456789";
        let run = font.layout(text, FontFace::Ui, 18);
        assert_eq!(run.width, font.measure_face(text, FontFace::Ui, 18));
        assert_eq!(run.width, font.measure(text, 18));
        assert_eq!(run.glyphs.len(), text.chars().count());

        let mut pixels = vec![0xff12_1418; 320 * 48];
        let mut canvas = Canvas::new(&mut pixels, 320, 48);
        let end = font.draw_run(&mut canvas, 10, 6, &run, 0xffff_ffff);
        assert_eq!(end, 10 + run.width);
    }

    #[test]
    fn glyph_cache_never_exceeds_two_megabyte_budget() {
        let Some(ui_path) = default_font_path() else {
            return;
        };
        let mono_path = default_mono_font_path();
        let mut font = SoftwareFont::open_faces(&ui_path, mono_path.as_deref()).unwrap();
        assert_eq!(font.cache_budget(), GLYPH_CACHE_BUDGET);

        let mut pixels = vec![0xff00_0000; 512 * 256];
        let sample = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#$%&*()";
        let mut max_observed = 0usize;
        for &size in &[16u16, 28, 48, 72, 96, 128, 140] {
            for &face in &[FontFace::Ui, FontFace::Mono] {
                let run = font.layout(sample, face, size);
                let mut canvas = Canvas::new(&mut pixels, 512, 256);
                font.draw_run(&mut canvas, 4, 4, &run, 0xffff_ffff);
                let bytes = font.cache_bytes();
                assert!(
                    bytes <= GLYPH_CACHE_BUDGET,
                    "cache bytes {bytes} exceeded 2 MB budget at size {size}"
                );
                max_observed = max_observed.max(bytes);
            }
        }
        assert!(max_observed > 200_000);
    }

    #[test]
    fn lru_evicts_least_recently_used_entries_when_budget_is_tight() {
        let mut cache = GlyphCache::new(GlyphCache::ENTRY_OVERHEAD * 2 + 20);
        let mk = |byte: u8| {
            CachedGlyph::Mask(GlyphMask {
                width: 3,
                height: 3,
                left: 0,
                top: 3,
                alpha: Arc::from([byte; 9]),
            })
        };
        let k1 = (0, 1, 16, None);
        let k2 = (1, 2, 16, None);
        let k3 = (0, 3, 16, None);

        cache.insert(k1, mk(1), 9);
        cache.insert(k2, mk(2), 9);
        assert_eq!(cache.len(), 2);
        // Touch k1 so k2 becomes the least-recently-used entry.
        assert!(cache.get(&k1).is_some());
        cache.insert(k3, mk(3), 9);
        assert_eq!(cache.len(), 2);
        assert!(cache.bytes() <= cache.budget());
        assert!(cache.get(&k2).is_none());
        assert!(cache.get(&k1).is_some());
        assert!(cache.get(&k3).is_some());

        // Oversized entry is rejected cleanly without corrupting existing items.
        let huge = CachedGlyph::Mask(GlyphMask {
            width: 20,
            height: 20,
            left: 0,
            top: 20,
            alpha: Arc::from([255; 400]),
        });
        cache.insert((0, 4, 40, None), huge, 400);
        assert_eq!(cache.len(), 2);
        assert!(cache.bytes() <= cache.budget());
    }

    #[test]
    fn font_lookup_follows_spec_priority_for_ui_and_mono() {
        let root_a = unique_temp_dir("roots-a");
        let root_b = unique_temp_dir("roots-b");
        std::fs::create_dir_all(root_a.join("TTF")).unwrap();
        std::fs::create_dir_all(root_b.join("Adwaita")).unwrap();
        std::fs::create_dir_all(root_b.join("cantarell")).unwrap();
        std::fs::create_dir_all(root_b.join("geist")).unwrap();
        std::fs::create_dir_all(root_b.join("geist-mono")).unwrap();

        let override_file = root_a.join("custom.ttf");
        let dejavu = root_a.join("TTF/DejaVuSans.ttf");
        let cantarell = root_b.join("cantarell/Cantarell-Regular.otf");
        let adwaita = root_b.join("Adwaita/AdwaitaSans-Regular.ttf");
        let geist = root_b.join("geist/Geist-Regular.ttf");

        let dejavu_mono = root_a.join("TTF/DejaVuSansMono.ttf");
        let jetbrains = root_a.join("TTF/JetBrainsMono-Regular.ttf");
        let geist_mono = root_b.join("geist-mono/GeistMono-Regular.ttf");

        for file in [
            &override_file,
            &dejavu,
            &cantarell,
            &adwaita,
            &geist,
            &dejavu_mono,
            &jetbrains,
            &geist_mono,
        ] {
            std::fs::write(file, b"font").unwrap();
        }

        let roots = vec![root_a.clone(), root_b.clone()];
        let ui_families: &[&[&str]] =
            &[UI_GEIST, UI_ADWAITA, UI_CANTARELL, UI_DEJAVU, UI_LIBERATION];
        assert_eq!(
            resolve_font_path(
                Some(&override_file),
                &roots,
                ui_families,
                &std::cell::OnceCell::new()
            ),
            Some(override_file.clone())
        );
        assert_eq!(
            resolve_font_path(None, &roots, ui_families, &std::cell::OnceCell::new()),
            Some(geist.clone())
        );
        std::fs::remove_file(&geist).unwrap();
        assert_eq!(
            resolve_font_path(None, &roots, ui_families, &std::cell::OnceCell::new()),
            Some(adwaita.clone())
        );
        std::fs::remove_file(&adwaita).unwrap();
        assert_eq!(
            resolve_font_path(None, &roots, ui_families, &std::cell::OnceCell::new()),
            Some(cantarell.clone())
        );
        std::fs::remove_file(&cantarell).unwrap();
        assert_eq!(
            resolve_font_path(None, &roots, ui_families, &std::cell::OnceCell::new()),
            Some(dejavu)
        );

        let mono_families: &[&[&str]] = &[MONO_GEIST, MONO_JETBRAINS, MONO_DEJAVU, MONO_FALLBACK];
        assert_eq!(
            resolve_font_path(None, &roots, mono_families, &std::cell::OnceCell::new()),
            Some(geist_mono.clone())
        );
        std::fs::remove_file(&geist_mono).unwrap();
        assert_eq!(
            resolve_font_path(None, &roots, mono_families, &std::cell::OnceCell::new()),
            Some(jetbrains.clone())
        );
        std::fs::remove_file(&jetbrains).unwrap();
        assert_eq!(
            resolve_font_path(None, &roots, mono_families, &std::cell::OnceCell::new()),
            Some(dejavu_mono)
        );

        let _ = std::fs::remove_dir_all(&root_a);
        let _ = std::fs::remove_dir_all(&root_b);
    }

    #[test]
    fn tnum_substitutes_tabular_digit_glyphs_and_metrics_match() {
        // Glyphs: 0=.notdef, 1=' ', 2='0' (adv 620), 3='1' (adv 380), 4=tnum '0' (adv 550), 5=tnum '1' (adv 550)
        let sfnt = TestFont::new(
            &[(0x0020, 1), (0x0030, 2), (0x0031, 3)],
            &[500, 300, 620, 380, 550, 550],
        )
        .with_table(
            *b"GSUB",
            single_substitution_gsub(*b"tnum", &[(2, 4), (3, 5)]),
        )
        .build();

        let font = SoftwareFont::from_bytes(sfnt).unwrap();
        let metrics = font.metrics(FontFace::Ui, 20);
        assert_eq!(metrics.ascender, 16);
        assert_eq!(metrics.descender, -4);
        assert_eq!(metrics.line_height, 20);

        let prop_0 = font.layout("0", FontFace::Ui, 20);
        let prop_1 = font.layout("1", FontFace::Ui, 20);
        assert_eq!(prop_0.glyphs[0].glyph_id, 2);
        assert_eq!(prop_1.glyphs[0].glyph_id, 3);
        assert_ne!(prop_0.width, prop_1.width);

        let tab_0 = font.layout_with_options("0", FontFace::Ui, 20, true);
        let tab_1 = font.layout_with_options("1", FontFace::Ui, 20, true);
        assert_eq!(tab_0.glyphs[0].glyph_id, 4);
        assert_eq!(tab_1.glyphs[0].glyph_id, 5);
        assert_eq!(tab_0.width, 11);
        assert_eq!(tab_1.width, 11);
        assert_eq!(
            font.measure_face_with_options("01", FontFace::Ui, 20, true),
            22
        );

        let grid = font.layout_mono_grid(&[(0, '0'), (3, '1'), (7, '0')], 12, 20);
        assert_eq!(grid.face, FontFace::Mono);
        assert_eq!(grid.glyphs.len(), 3);
        assert_eq!(grid.glyphs[0].x, 0);
        assert_eq!(grid.glyphs[1].x, 36);
        assert_eq!(grid.glyphs[2].x, 84);
        assert_eq!(grid.width, 96);
    }

    fn build_synthetic_colr_ttf() -> Vec<u8> {
        build_synthetic_colr_ttf_with_layer1_palette(1)
    }

    fn build_synthetic_colr_ttf_with_layer1_palette(layer1_palette: u16) -> Vec<u8> {
        // CPAL v0: 1 palette, 2 entries: [0] = Red (BGRA: 0, 0, 255, 255), [1] = Blue (BGRA: 255, 0, 0, 255).
        let mut cpal = Bytes::new();
        cpal.u16(0) // version
            .u16(2) // numPaletteEntries
            .u16(1) // numPalettes
            .u16(2) // numColorRecords
            .u32(14) // colorRecordsArrayOffset
            .u16(0) // colorRecordIndices[0]
            .bytes(&[0, 0, 255, 255]) // Red
            .bytes(&[255, 0, 0, 255]); // Blue

        // COLR v0: base glyph 1 -> 2 layers (gid 2 palette 0 = Red, gid 3 palette 1 = Blue).
        let mut colr = Bytes::new();
        colr.u16(0) // version
            .u16(1) // numBaseGlyphRecords
            .u32(14) // baseGlyphRecordsOffset
            .u32(20) // layerRecordsOffset
            .u16(2); // numLayerRecords
        // BaseGlyphRecord: glyphID=1, firstLayerIndex=0, numLayers=2
        colr.u16(1).u16(0).u16(2);
        // LayerRecord[0]: glyphID=2, paletteIndex=0
        colr.u16(2).u16(0);
        // LayerRecord[1]: glyphID=3, paletteIndex=layer1_palette
        colr.u16(3).u16(layer1_palette);

        // Glyphs: 0=.notdef, 1='*' (U+2B50 star emoji, base color glyph),
        // 2=left red square layer, 3=right blue square layer.
        TestFont::new(&[(0x2B50, 1)], &[500, 1000, 1000, 1000])
            .with_outline(2, rect_outline(50, 50, 450, 750))
            .with_outline(3, rect_outline(550, 50, 950, 750))
            .with_table(*b"COLR", colr.0)
            .with_table(*b"CPAL", cpal.0)
            .build()
    }

    #[test]
    fn colr_color_glyph_renders_multi_color_layers_and_fallback_chain() {
        let Some(ui_path) = default_font_path() else {
            return;
        };
        let colr_bytes = FontBytes::from(Arc::<[u8]>::from(build_synthetic_colr_ttf()));
        let mut font = SoftwareFont::open(&ui_path)
            .unwrap()
            .with_fallback(colr_bytes)
            .unwrap();

        let run = font.layout("A⭐", FontFace::Ui, 32);
        assert_eq!(run.glyphs.len(), 2);
        assert_eq!(run.glyphs[0].font_index, 0);
        assert_eq!(
            run.glyphs[1].font_index, 1,
            "star emoji should resolve to COLR fallback"
        );

        let mut pixels = vec![0xff00_0000u32; 128 * 64];
        let mut canvas = Canvas::new(&mut pixels, 128, 64);
        font.draw_run(&mut canvas, 4, 4, &run, 0xffff_ffff);

        let has_red = pixels
            .iter()
            .any(|&p| ((p >> 16) & 0xff) > 200 && ((p >> 8) & 0xff) < 40 && (p & 0xff) < 40);
        let has_blue = pixels
            .iter()
            .any(|&p| (p & 0xff) > 200 && ((p >> 16) & 0xff) < 40 && ((p >> 8) & 0xff) < 40);
        assert!(has_red, "expected red COLR layer pixels");
        assert!(has_blue, "expected blue COLR layer pixels");

        // Foreground-colored COLR layer (0xFFFF) respects foreground color changes.
        let fg_bytes = FontBytes::from(Arc::<[u8]>::from(
            build_synthetic_colr_ttf_with_layer1_palette(0xFFFF),
        ));
        let mut fg_font = SoftwareFont::open(&ui_path)
            .unwrap()
            .with_fallback(fg_bytes)
            .unwrap();

        let fg_run = fg_font.layout("⭐", FontFace::Ui, 32);
        assert_eq!(fg_run.glyphs.len(), 1);
        assert_eq!(fg_run.glyphs[0].font_index, 1);

        let mut green_pixels = vec![0xff00_0000u32; 64 * 64];
        let mut green_canvas = Canvas::new(&mut green_pixels, 64, 64);
        fg_font.draw_run(&mut green_canvas, 4, 4, &fg_run, 0xff00_ff00);
        assert!(
            green_pixels
                .iter()
                .any(|&p| ((p >> 8) & 0xff) > 200 && ((p >> 16) & 0xff) < 40 && (p & 0xff) < 40),
            "expected green foreground COLR layer"
        );

        let mut cyan_pixels = vec![0xff00_0000u32; 64 * 64];
        let mut cyan_canvas = Canvas::new(&mut cyan_pixels, 64, 64);
        fg_font.draw_run(&mut cyan_canvas, 4, 4, &fg_run, 0xff00_ffff);
        assert!(
            cyan_pixels
                .iter()
                .any(|&p| ((p >> 8) & 0xff) > 200 && (p & 0xff) > 200 && ((p >> 16) & 0xff) < 40),
            "expected cyan foreground COLR layer after foreground color change"
        );
    }

    #[test]
    fn fonts_are_found_by_name_and_cjk_faces_by_locale() {
        assert_eq!(cjk_region_tag("zh_TW.UTF-8"), Some("TC"));
        assert_eq!(cjk_region_tag("zh_HK"), Some("HK"));
        assert_eq!(cjk_region_tag("zh_CN.UTF-8@x"), Some("SC"));
        assert_eq!(cjk_region_tag("ja_JP.UTF-8"), Some("JP"));
        assert_eq!(cjk_region_tag("ko"), Some("KR"));
        assert_eq!(cjk_region_tag("en_US.UTF-8"), None);

        let root = unique_temp_dir("font-scan");
        let deep = root.join("vendor/odd/place");
        std::fs::create_dir_all(&deep).unwrap();
        for name in [
            "NotoSansAdlam-Regular.ttf",
            "NotoSansAdlam-Bold.ttf",
            "NotoSansAvestan-Regular.ttf",
            "NotoSansMono-Regular.ttf",
            "NotoSansCJK-Regular.ttc",
            "readme.txt",
        ] {
            std::fs::write(deep.join(name), b"").unwrap();
        }
        let scan = FontScan::new(std::slice::from_ref(&root));
        assert_eq!(scan.files.len(), 5);
        assert_eq!(
            scan.by_name("NotoSansCJK-Regular.ttc"),
            Some(&deep.join("NotoSansCJK-Regular.ttc"))
        );
        assert_eq!(scan.by_name("Missing.ttf"), None);
        assert_eq!(
            scan.extra_script_fonts(),
            [
                deep.join("NotoSansAdlam-Regular.ttf"),
                deep.join("NotoSansAvestan-Regular.ttf")
            ]
        );
        // A family's usual path misses, its file name does not.
        let found = resolve_font_path(
            None,
            std::slice::from_ref(&root),
            &[FALLBACK_CJK],
            &std::cell::OnceCell::new(),
        );
        assert_eq!(found, Some(deep.join("NotoSansCJK-Regular.ttc")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn caret_stops_follow_shaping_tabs_and_rtl() {
        let Ok(font) = SoftwareFont::open_default() else {
            return;
        };
        let measure = font.ui_measure();
        // Left to right: stops match the measured pen positions.
        let stops = measure.caret_stops("ab\tc", 20);
        assert_eq!(stops.len(), 5);
        assert_eq!(stops[0], (0, 0));
        let spaces = font.measure_face("    ", FontFace::Ui, 20);
        assert!(stops[3].1 - stops[2].1 >= spaces - 2, "{stops:?}");
        let end = font.layout("ab    c", FontFace::Ui, 20).width;
        assert!(stops[4].1.abs_diff(end) <= 2, "{stops:?} vs {end}");
        // A combining mark is no stop of its own.
        assert_eq!(measure.caret_stops("e\u{301}", 20).len(), 2);
        // Right to left: the first logical stop is on the right.
        if font.fallback_count() > 0 {
            let hebrew = "\u{05E9}\u{05DC}\u{05D5}\u{05DD}";
            let run = font.layout(hebrew, FontFace::Ui, 20);
            if run.rtl && run.width > 0 {
                let stops = measure.caret_stops(hebrew, 20);
                assert!(stops[0].1 > stops[stops.len() - 1].1, "{stops:?}");
            }
        }
    }

    #[test]
    fn system_fallback_shapes_arabic_devanagari_bidi_and_color_emoji() {
        let Ok(mut font) = SoftwareFont::open_default() else {
            return;
        };
        if font.fallback_count() == 0 {
            return;
        }

        // Pure ASCII must not lazily open any fallback font.
        let ascii = font.layout("Crystal Desktop", FontFace::Ui, 18);
        assert!(!ascii.rtl);
        assert!(ascii.glyphs.iter().all(|g| g.font_index == 0));

        // Arabic RTL shaping + Lam-Alef ligature when Arabic fallback is installed.
        let arabic_run = font.layout("مرحبا", FontFace::Ui, 20);
        assert!(arabic_run.rtl);
        assert!(arabic_run.width > 0);
        assert_eq!(
            arabic_run.width,
            font.measure_face("مرحبا", FontFace::Ui, 20)
        );

        let lam_alef = font.layout("لا", FontFace::Ui, 20);
        assert!(lam_alef.rtl);
        assert!(lam_alef.width > 0);
        // When Noto Sans Arabic / DejaVu Sans is present, Lam+Alef forms a single ligature glyph.
        if lam_alef.glyphs.first().is_some_and(|g| g.font_index > 0) {
            assert!(
                lam_alef.glyphs.len() <= 2,
                "Lam-Alef should ligate or shape cleanly"
            );
        }

        // Devanagari shaping when Devanagari fallback is installed.
        let deva_run = font.layout("नमस्ते कि", FontFace::Ui, 20);
        assert!(!deva_run.rtl);
        assert!(deva_run.width > 0);
        assert_eq!(
            deva_run.width,
            font.measure_face("नमस्ते कि", FontFace::Ui, 20)
        );

        // Measuring agrees with drawing for fallback faces and emoji
        // sequences (editors place their caret by measuring).
        let measure = font.ui_measure();
        for text in [
            "A\u{1F44D}\u{65E5}B",
            "x\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}y",
            "\u{1F1EF}\u{1F1F5}!",
        ] {
            let run = font.layout(text, FontFace::Ui, 20);
            if run.glyphs.iter().all(|g| g.font_index == 0) {
                continue;
            }
            let measured = measure.positions(text, 20).last().map_or(0, |(_, w)| w);
            assert!(
                measured.abs_diff(run.width) <= 2,
                "{text:?}: measured {measured}, drawn {}",
                run.width
            );
        }

        // CBDT Color Emoji rendering when NotoColorEmoji is installed.
        let emoji_run = font.layout("Hi 😀", FontFace::Ui, 24);
        assert!(emoji_run.width > 0);
        let mut pixels = vec![0xff10_1010u32; 160 * 48];
        let mut canvas = Canvas::new(&mut pixels, 160, 48);
        font.draw_run(&mut canvas, 4, 4, &emoji_run, 0xffff_ffff);
        // If a color emoji font was loaded, check that non-grayscale color pixels were drawn.
        if emoji_run.glyphs.iter().any(|g| g.font_index > 0) {
            let has_chroma = pixels.iter().any(|&p| {
                let r = (p >> 16) & 0xff;
                let g = (p >> 8) & 0xff;
                let b = p & 0xff;
                r.abs_diff(g) > 25 || r.abs_diff(b) > 25 || g.abs_diff(b) > 25
            });
            assert!(
                has_chroma,
                "expected color pixels from CBDT/COLR emoji font"
            );
            // The emoji sits on the baseline: most of it above, like text.
            let baseline = (4 + emoji_run.baseline) as usize;
            let chroma_rows = |rows: std::ops::Range<usize>| {
                rows.filter(|&y| {
                    pixels[y * 160..(y + 1) * 160].iter().any(|&p| {
                        let r = (p >> 16) & 0xff;
                        let g = (p >> 8) & 0xff;
                        r.abs_diff(g) > 25
                    })
                })
                .count()
            };
            assert!(
                chroma_rows(0..baseline) > chroma_rows(baseline..48),
                "color emoji drawn below the baseline"
            );
        }
        assert!(font.cache_bytes() <= GLYPH_CACHE_BUDGET);
    }

    #[test]
    fn repeated_lines_come_from_a_bounded_cache_and_new_fonts_drop_it() {
        let font = |cmap: &[(u16, u16)]| TestFont::new(cmap, &[500, 600, 700]).build();
        let mut soft = SoftwareFont::from_bytes(font(&[(0x61, 1)])).unwrap();
        let first = soft.layout("ab", FontFace::Ui, 10);
        let held = soft.runs.borrow().bytes();
        assert!(held > 0);
        assert_eq!(soft.layout("ab", FontFace::Ui, 10), first);
        assert_eq!(soft.runs.borrow().len(), 1);
        // Everything the layout depends on is part of the key.
        assert_ne!(soft.layout("ab", FontFace::Ui, 20), first);
        assert_eq!(soft.runs.borrow().len(), 2);
        soft.layout(&"a".repeat(RUN_CACHE_MAX_TEXT + 1), FontFace::Ui, 10);
        assert_eq!(soft.runs.borrow().len(), 2);
        for i in 0..4000 {
            soft.layout(&format!("{}{i}", "a".repeat(i % 200)), FontFace::Ui, 10);
            assert!(soft.runs.borrow().bytes() <= RUN_CACHE_BUDGET);
        }
        // A fallback that has the missing glyph is used at once.
        let before = soft.layout("b", FontFace::Ui, 10);
        soft.add_fallback(FontBytes::from(Arc::<[u8]>::from(font(&[(0x62, 2)]))))
            .unwrap();
        assert_ne!(soft.layout("b", FontFace::Ui, 10), before);
    }
}
