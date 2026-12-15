//! Font discovery, multi-font fallback chains, BiDi & complex script shaping,
//! analytical glyph rasterization via [`crate::PathFiller`], `COLR`/`CBDT`
//! color emoji rendering, and a shared 2 MB LRU glyph cache.

use crate::bidi::{self, BaseDirection};
use crate::color_glyph::{self, ColorGlyphBitmap};
use crate::path::{AlphaMask, Path, PathFiller, Transform2D};
use crate::shaper::{self, Script, ShapeInput};
use crate::{Canvas, Rect};
use std::collections::HashMap;
use std::io;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, OnceLock};
use ttf_parser::{Face, GlyphId, OutlineBuilder};

/// Shared glyph cache byte budget across all faces and color glyphs (2 MB).
pub const GLYPH_CACHE_BUDGET: usize = 2 * 1024 * 1024;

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

struct LruNode {
    key: GlyphKey,
    glyph: CachedGlyph,
    bytes: usize,
    prev: Option<usize>,
    next: Option<usize>,
}

const ENTRY_OVERHEAD: usize =
    std::mem::size_of::<Option<LruNode>>() + std::mem::size_of::<(GlyphKey, usize)>();

struct GlyphCache {
    nodes: Vec<Option<LruNode>>,
    free: Vec<usize>,
    index: HashMap<GlyphKey, usize>,
    head: Option<usize>,
    tail: Option<usize>,
    bytes: usize,
    max_bytes: usize,
}

impl GlyphCache {
    fn new(max_bytes: usize) -> Self {
        Self {
            nodes: Vec::new(),
            free: Vec::new(),
            index: HashMap::new(),
            head: None,
            tail: None,
            bytes: 0,
            max_bytes,
        }
    }

    fn bytes(&self) -> usize {
        self.bytes
    }

    fn len(&self) -> usize {
        self.index.len()
    }

    fn budget(&self) -> usize {
        self.max_bytes
    }

    fn set_budget(&mut self, max_bytes: usize) {
        self.max_bytes = max_bytes;
        while self.bytes > self.max_bytes {
            if !self.evict_lru() {
                break;
            }
        }
        if self.index.is_empty() {
            self.nodes.clear();
            self.free.clear();
        }
    }

    fn get(&mut self, key: &GlyphKey) -> Option<CachedGlyph> {
        let slot = *self.index.get(key)?;
        self.promote(slot);
        Some(self.nodes[slot].as_ref()?.glyph.clone())
    }

    fn insert(&mut self, key: GlyphKey, glyph: CachedGlyph) {
        if let Some(&slot) = self.index.get(&key) {
            self.promote(slot);
            return;
        }
        let entry_bytes = glyph.payload_bytes() + ENTRY_OVERHEAD;
        if entry_bytes > self.max_bytes {
            return;
        }
        while self.bytes + entry_bytes > self.max_bytes {
            if !self.evict_lru() {
                break;
            }
        }
        let old_head = self.head;
        let node = LruNode {
            key,
            glyph,
            bytes: entry_bytes,
            prev: None,
            next: old_head,
        };
        let slot = if let Some(free_slot) = self.free.pop() {
            self.nodes[free_slot] = Some(node);
            free_slot
        } else {
            let new_slot = self.nodes.len();
            self.nodes.push(Some(node));
            new_slot
        };
        if let Some(h) = old_head
            && let Some(head_node) = self.nodes[h].as_mut()
        {
            head_node.prev = Some(slot);
        }
        self.head = Some(slot);
        if self.tail.is_none() {
            self.tail = Some(slot);
        }
        self.index.insert(key, slot);
        self.bytes += entry_bytes;
    }

    fn promote(&mut self, slot: usize) {
        if self.head == Some(slot) {
            return;
        }
        let Some(node) = self.nodes[slot].as_ref() else {
            return;
        };
        let prev = node.prev;
        let next = node.next;

        if let Some(p) = prev
            && let Some(prev_node) = self.nodes[p].as_mut()
        {
            prev_node.next = next;
        }
        if let Some(n) = next
            && let Some(next_node) = self.nodes[n].as_mut()
        {
            next_node.prev = prev;
        } else {
            self.tail = prev;
        }

        let old_head = self.head;
        if let Some(node) = self.nodes[slot].as_mut() {
            node.prev = None;
            node.next = old_head;
        }
        if let Some(h) = old_head
            && let Some(head_node) = self.nodes[h].as_mut()
        {
            head_node.prev = Some(slot);
        }
        self.head = Some(slot);
        if self.tail.is_none() {
            self.tail = Some(slot);
        }
    }

    fn evict_lru(&mut self) -> bool {
        let Some(slot) = self.tail else {
            return false;
        };
        let Some(node) = self.nodes[slot].take() else {
            return false;
        };
        self.index.remove(&node.key);
        self.bytes = self.bytes.saturating_sub(node.bytes);
        self.free.push(slot);
        self.tail = node.prev;
        if let Some(p) = node.prev
            && let Some(prev_node) = self.nodes[p].as_mut()
        {
            prev_node.next = None;
        } else {
            self.head = None;
        }
        true
    }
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
    /// Byte offsets and pen positions after each character in a run.
    pub fn positions<'a>(
        &'a self,
        text: &'a str,
        pixel_size: u16,
    ) -> impl Iterator<Item = (usize, i32)> + 'a {
        let face = Face::parse(&self.ui, 0).expect("validated font");
        let scale = f32::from(pixel_size) / f32::from(face.units_per_em());
        let mut fallback_faces: Vec<Option<Option<Face<'a>>>> = vec![None; self.fallbacks.len()];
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
            if let Some(glyph) = face.glyph_index(character) {
                for _ in 0..count {
                    if let Some(left) = previous {
                        width += kerning(&face, left, glyph, scale);
                    }
                    width += (f32::from(face.glyph_hor_advance(glyph).unwrap_or(0)) * scale).round()
                        as i32;
                    previous = Some(glyph);
                }
                return (end, width);
            }
            previous = None;
            let fallback = self
                .fallbacks
                .iter()
                .zip(fallback_faces.iter_mut())
                .find_map(|(slot, parsed)| {
                    let parsed = parsed
                        .get_or_insert_with(|| slot.bytes().and_then(|b| Face::parse(b, 0).ok()));
                    let face = parsed.as_ref()?;
                    let glyph = face.glyph_index(character)?;
                    let units = f32::from(face.glyph_hor_advance(glyph).unwrap_or(0));
                    Some(
                        (units * f32::from(pixel_size) / f32::from(face.units_per_em())).round()
                            as i32,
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

/// One entry in the multi-font fallback chain, loaded lazily on first use so
/// unused scripts consume zero resident memory. Shared with
/// [`FontMeasure`]s, so a face loads once.
#[derive(Debug)]
struct FallbackSlot {
    path: Option<PathBuf>,
    loaded: OnceLock<Option<FontBytes>>,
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
        Self {
            path: self.path.clone(),
            loaded,
            is_color,
        }
    }
}

impl FallbackSlot {
    fn from_path(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            loaded: OnceLock::new(),
            is_color: OnceLock::new(),
        }
    }

    fn from_bytes(bytes: FontBytes) -> Self {
        let is_color = Face::parse(&bytes, 0).is_ok_and(|f| face_has_color_tables(&f));
        let loaded = OnceLock::new();
        let _ = loaded.set(Some(bytes));
        let color_lock = OnceLock::new();
        let _ = color_lock.set(is_color);
        Self {
            path: None,
            loaded,
            is_color: color_lock,
        }
    }

    fn bytes(&self) -> Option<&[u8]> {
        self.loaded
            .get_or_init(|| {
                let path = self.path.as_ref()?;
                let bytes = FontBytes::open(path).ok()?;
                Face::parse(&bytes, 0).ok()?;
                Some(bytes)
            })
            .as_deref()
    }

    fn is_color_font(&self) -> bool {
        *self.is_color.get_or_init(|| {
            self.bytes()
                .and_then(|b| Face::parse(b, 0).ok())
                .is_some_and(|f| face_has_color_tables(&f))
        })
    }
}

fn face_has_color_tables(face: &Face<'_>) -> bool {
    face.tables().colr.is_some() || face.tables().cbdt.is_some() || face.tables().sbix.is_some()
}

/// Software font rasterizer supporting UI, monospace, italic, and multi-font
/// fallback chains with BiDi, complex script shaping, color emoji, and a
/// shared bounded LRU glyph cache.
pub struct SoftwareFont {
    ui: FontBytes,
    mono: Option<FontBytes>,
    fallbacks: Arc<Vec<FallbackSlot>>,
    cache: GlyphCache,
    raw_path: Path,
    filler: PathFiller,
    mask_scratch: AlphaMask,
    contrast: Option<(u32, u16)>,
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
            raw_path: Path::new(),
            filler: PathFiller::new(),
            mask_scratch: AlphaMask::default(),
            contrast: None,
        })
    }

    pub fn from_faces(ui: impl Into<Arc<[u8]>>, mono: Option<Arc<[u8]>>) -> io::Result<Self> {
        Self::from_font_bytes(FontBytes::from(ui.into()), mono.map(FontBytes::from))
    }

    pub fn open(path: &FsPath) -> io::Result<Self> {
        Self::from_font_bytes(FontBytes::open(path)?, None)
    }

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
        Ok(())
    }

    /// Number of configured fallback font slots.
    pub fn fallback_count(&self) -> usize {
        self.fallbacks.len()
    }

    pub fn with_cache_budget(mut self, max_bytes: usize) -> Self {
        self.cache.set_budget(max_bytes);
        self
    }

    pub fn has_mono_face(&self) -> bool {
        self.mono.is_some()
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
        cache: &'b mut [Option<Option<Face<'a>>>],
        idx: usize,
    ) -> Option<&'b Face<'a>> {
        let slot = fallbacks.get(idx)?;
        let entry = cache.get_mut(idx)?;
        entry
            .get_or_insert_with(|| slot.bytes().and_then(|b| Face::parse(b, 0).ok()))
            .as_ref()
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
        &'a self,
        primary: &Face<'_>,
        fallback_faces: &mut [Option<Option<Face<'a>>>],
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
                Self::fallback_face(&self.fallbacks, fallback_faces, usize::from(sticky - 1))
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
            for idx in 0..self.fallbacks.len() {
                if !self.fallbacks[idx].is_color_font() {
                    continue;
                }
                if let Some(fb) = Self::fallback_face(&self.fallbacks, fallback_faces, idx)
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
        for idx in 0..self.fallbacks.len() {
            if let Some(fb) = Self::fallback_face(&self.fallbacks, fallback_faces, idx)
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

        let bidi_info = bidi::reorder_line(text, direction);
        let mut fallback_faces: Vec<Option<Option<Face<'_>>>> = vec![None; self.fallbacks.len()];
        let mut x = 0i32;
        let mut glyphs = Vec::with_capacity(text.len());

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

                let Some((font_index, glyph_id)) =
                    self.resolve_char(&primary, &mut fallback_faces, ch, vs, prefer_color, sticky)
                else {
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
                        Some(&primary)
                    } else {
                        Self::fallback_face(
                            &self.fallbacks,
                            &mut fallback_faces,
                            usize::from(fi - 1),
                        )
                    };
                    if let Some(parsed) = parsed {
                        Self::shape_and_emit(
                            parsed,
                            fi,
                            pixel_size,
                            item_script,
                            is_rtl,
                            tabular,
                            &item_inputs,
                            &mut x,
                            &mut glyphs,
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
                    Some(&primary)
                } else {
                    Self::fallback_face(&self.fallbacks, &mut fallback_faces, usize::from(fi - 1))
                };
                if let Some(parsed) = parsed {
                    Self::shape_and_emit(
                        parsed,
                        fi,
                        pixel_size,
                        item_script,
                        is_rtl,
                        tabular,
                        &item_inputs,
                        &mut x,
                        &mut glyphs,
                    );
                }
            }
        }

        TextRun {
            face,
            pixel_size,
            baseline: ascender,
            ascender,
            descender,
            line_height,
            width: x,
            rtl: bidi_info.is_rtl(),
            glyphs,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "text layout/draw hot path: flat parameters avoid a per-call options struct"
    )]
    fn shape_and_emit(
        parsed: &Face<'_>,
        font_index: u16,
        pixel_size: u16,
        script: Script,
        is_rtl: bool,
        tabular: bool,
        inputs: &[ShapeInput],
        pen_x: &mut i32,
        out: &mut Vec<PositionedGlyph>,
    ) {
        let scale = f32::from(pixel_size) / f32::from(parsed.units_per_em().max(1));
        let shaped = shaper::shape_run(parsed, inputs, script, is_rtl, tabular);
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
            out.push(PositionedGlyph {
                glyph_id: g.glyph_id.0,
                font_index,
                x: *pen_x + x_off,
                y: y_off,
                advance,
            });
            *pen_x += advance;
        }
    }

    /// Lays out fixed-grid monospace `(column, character)` cells at exact
    /// multiples of `cell_width` in [`FontFace::Mono`] (falling back to the UI
    /// face when no separate monospace font is loaded).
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

        let mut fallback_faces: Vec<Option<Option<Face<'_>>>> = vec![None; self.fallbacks.len()];
        let mut glyphs = Vec::with_capacity(cells.len());
        let mut max_right = 0i32;
        for &(col, character) in cells {
            let prefer_color = is_emoji_presentation(character);
            let Some((font_index, glyph)) = self.resolve_char(
                &parsed,
                &mut fallback_faces,
                character,
                None,
                prefer_color,
                None,
            ) else {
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
                                canvas.pixels[cy * canvas.width as usize + cx],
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
            return cached;
        }
        let fg_key = (slot, glyph.0, pixel_size, Some(foreground));
        if let Some(cached) = self.cache.get(&fg_key) {
            return cached;
        }
        let rendered = self.rasterize_glyph(face, font_index, glyph, pixel_size, foreground);
        let key = match &rendered {
            CachedGlyph::Color(bmp) if bmp.uses_foreground => fg_key,
            _ => shared_key,
        };
        self.cache.insert(key, rendered.clone());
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
        let parsed = match Face::parse(&face_bytes, 0) {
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

fn font_search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(xdg).join("fonts"));
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        roots.push(PathBuf::from(home).join(".local/share/fonts"));
    }
    roots.push(PathBuf::from("/usr/local/share/fonts"));
    roots.push(PathBuf::from("/usr/share/fonts"));
    roots
}

fn resolve_font_path(
    override_path: Option<&FsPath>,
    search_roots: &[PathBuf],
    families: &[&[&str]],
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
/// Devanagari/Indic, Thai/SEA, CJK, broad Unicode (`DejaVuSans`), and symbols.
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
    for family in [
        FALLBACK_EMOJI,
        FALLBACK_ARABIC,
        FALLBACK_HEBREW,
        FALLBACK_DEVANAGARI,
    ] {
        if let Some(found) = resolve_font_path(None, &roots, &[family]) {
            push_unique(found);
        }
    }
    for family in FALLBACK_INDIC_OTHER {
        if let Some(found) = resolve_font_path(None, &roots, &[family]) {
            push_unique(found);
        }
    }
    for family in FALLBACK_THAI_SEA {
        if let Some(found) = resolve_font_path(None, &roots, &[family]) {
            push_unique(found);
        }
    }
    for family in [FALLBACK_CJK, UI_DEJAVU, FALLBACK_SYMBOLS] {
        if let Some(found) = resolve_font_path(None, &roots, &[family]) {
            push_unique(found);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }

    #[test]
    fn layout_and_measure_match_and_draw_run_matches_pen_advance() {
        let Some(path) = default_font_path() else {
            return;
        };
        let mut font = SoftwareFont::open(&path).unwrap();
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
        let mut cache = GlyphCache::new(ENTRY_OVERHEAD * 2 + 20);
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

        cache.insert(k1, mk(1));
        cache.insert(k2, mk(2));
        assert_eq!(cache.len(), 2);
        // Touch k1 so k2 becomes the least-recently-used entry.
        assert!(cache.get(&k1).is_some());
        cache.insert(k3, mk(3));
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
        cache.insert((0, 4, 40, None), huge);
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
            resolve_font_path(Some(&override_file), &roots, ui_families),
            Some(override_file.clone())
        );
        assert_eq!(
            resolve_font_path(None, &roots, ui_families),
            Some(geist.clone())
        );
        std::fs::remove_file(&geist).unwrap();
        assert_eq!(
            resolve_font_path(None, &roots, ui_families),
            Some(adwaita.clone())
        );
        std::fs::remove_file(&adwaita).unwrap();
        assert_eq!(
            resolve_font_path(None, &roots, ui_families),
            Some(cantarell.clone())
        );
        std::fs::remove_file(&cantarell).unwrap();
        assert_eq!(resolve_font_path(None, &roots, ui_families), Some(dejavu));

        let mono_families: &[&[&str]] = &[MONO_GEIST, MONO_JETBRAINS, MONO_DEJAVU, MONO_FALLBACK];
        assert_eq!(
            resolve_font_path(None, &roots, mono_families),
            Some(geist_mono.clone())
        );
        std::fs::remove_file(&geist_mono).unwrap();
        assert_eq!(
            resolve_font_path(None, &roots, mono_families),
            Some(jetbrains.clone())
        );
        std::fs::remove_file(&jetbrains).unwrap();
        assert_eq!(
            resolve_font_path(None, &roots, mono_families),
            Some(dejavu_mono)
        );

        let _ = std::fs::remove_dir_all(&root_a);
        let _ = std::fs::remove_dir_all(&root_b);
    }

    #[test]
    fn tnum_substitutes_tabular_digit_glyphs_and_metrics_match() {
        fn u16_be(out: &mut Vec<u8>, v: u16) {
            out.extend_from_slice(&v.to_be_bytes());
        }
        fn i16_be(out: &mut Vec<u8>, v: i16) {
            out.extend_from_slice(&v.to_be_bytes());
        }
        fn u32_be(out: &mut Vec<u8>, v: u32) {
            out.extend_from_slice(&v.to_be_bytes());
        }

        // Glyphs: 0=.notdef, 1=' ', 2='0' (adv 620), 3='1' (adv 380), 4=tnum '0' (adv 550), 5=tnum '1' (adv 550)
        let mut cmap = Vec::new();
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 1);
        u16_be(&mut cmap, 3);
        u16_be(&mut cmap, 1);
        u32_be(&mut cmap, 12);
        let codes: [(u16, u16); 4] = [(0x0020, 1), (0x0030, 2), (0x0031, 3), (0xFFFF, 0)];
        let seg_count = codes.len() as u16;
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 16 + seg_count * 8);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, seg_count * 2);
        u16_be(&mut cmap, 8);
        u16_be(&mut cmap, 2);
        u16_be(&mut cmap, seg_count * 2 - 8);
        for &(cp, _) in &codes {
            u16_be(&mut cmap, cp);
        }
        u16_be(&mut cmap, 0);
        for &(cp, _) in &codes {
            u16_be(&mut cmap, cp);
        }
        for &(cp, gid) in &codes {
            let delta = if cp == 0xFFFF {
                1i16
            } else {
                (gid as i32 - cp as i32) as i16
            };
            i16_be(&mut cmap, delta);
        }
        for _ in &codes {
            u16_be(&mut cmap, 0);
        }

        let mut head = Vec::new();
        u16_be(&mut head, 1);
        u16_be(&mut head, 0);
        u32_be(&mut head, 0x0001_0000);
        u32_be(&mut head, 0);
        u32_be(&mut head, 0x5F0F_3CF5);
        u16_be(&mut head, 0x0003);
        u16_be(&mut head, 1000);
        head.extend_from_slice(&[0; 16]);
        i16_be(&mut head, 0);
        i16_be(&mut head, 0);
        i16_be(&mut head, 700);
        i16_be(&mut head, 700);
        u16_be(&mut head, 0);
        u16_be(&mut head, 8);
        i16_be(&mut head, 2);
        i16_be(&mut head, 1);
        i16_be(&mut head, 0);

        let mut hhea = Vec::new();
        u16_be(&mut hhea, 1);
        u16_be(&mut hhea, 0);
        i16_be(&mut hhea, 800);
        i16_be(&mut hhea, -200);
        i16_be(&mut hhea, 0);
        u16_be(&mut hhea, 700);
        i16_be(&mut hhea, 0);
        i16_be(&mut hhea, 0);
        i16_be(&mut hhea, 700);
        i16_be(&mut hhea, 1);
        i16_be(&mut hhea, 0);
        i16_be(&mut hhea, 0);
        hhea.extend_from_slice(&[0; 8]);
        i16_be(&mut hhea, 0);
        u16_be(&mut hhea, 6);

        let mut hmtx = Vec::new();
        for adv in [500u16, 300, 620, 380, 550, 550] {
            u16_be(&mut hmtx, adv);
            i16_be(&mut hmtx, 0);
        }

        let mut maxp = Vec::new();
        u32_be(&mut maxp, 0x0001_0000);
        u16_be(&mut maxp, 6);
        maxp.resize(32, 0);

        let loca = vec![0u8; 7 * 4];
        let glyf = vec![0u8; 4];

        // GSUB v1.0 with DFLT -> tnum -> SingleSubst Format2 (2 -> 4, 3 -> 5).
        let mut gsub = Vec::new();
        u16_be(&mut gsub, 1); // major
        u16_be(&mut gsub, 0); // minor
        u16_be(&mut gsub, 10); // scriptListOffset
        u16_be(&mut gsub, 30); // featureListOffset
        u16_be(&mut gsub, 44); // lookupListOffset
        // ScriptList (offset 10, len 20)
        u16_be(&mut gsub, 1);
        gsub.extend_from_slice(b"DFLT");
        u16_be(&mut gsub, 8); // Script offset from ScriptList
        u16_be(&mut gsub, 4); // defaultLangSysOffset from Script
        u16_be(&mut gsub, 0); // langSysCount
        u16_be(&mut gsub, 0); // lookupOrderOffset
        u16_be(&mut gsub, 0xFFFF); // reqFeatureIndex
        u16_be(&mut gsub, 1); // featureIndexCount
        u16_be(&mut gsub, 0); // featureIndices[0]
        // FeatureList (offset 30, len 14)
        u16_be(&mut gsub, 1);
        gsub.extend_from_slice(b"tnum");
        u16_be(&mut gsub, 8); // Feature offset from FeatureList
        u16_be(&mut gsub, 0); // featureParamsOffset
        u16_be(&mut gsub, 1); // lookupIndexCount
        u16_be(&mut gsub, 0); // lookupListIndices[0]
        // LookupList (offset 44)
        u16_be(&mut gsub, 1);
        u16_be(&mut gsub, 4); // Lookup offset from LookupList
        u16_be(&mut gsub, 1); // lookupType = Single
        u16_be(&mut gsub, 0); // lookupFlag
        u16_be(&mut gsub, 1); // subTableCount
        u16_be(&mut gsub, 8); // subtableOffset from Lookup
        // SingleSubst Format2
        u16_be(&mut gsub, 2); // format
        u16_be(&mut gsub, 10); // coverageOffset
        u16_be(&mut gsub, 2); // glyphCount
        u16_be(&mut gsub, 4); // sub for gid 2 ('0')
        u16_be(&mut gsub, 5); // sub for gid 3 ('1')
        // Coverage Format1
        u16_be(&mut gsub, 1);
        u16_be(&mut gsub, 2);
        u16_be(&mut gsub, 2);
        u16_be(&mut gsub, 3);

        let tables: [(&[u8; 4], Vec<u8>); 8] = [
            (b"GSUB", gsub),
            (b"cmap", cmap),
            (b"glyf", glyf),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", hmtx),
            (b"loca", loca),
            (b"maxp", maxp),
        ];
        let mut sfnt = Vec::new();
        u32_be(&mut sfnt, 0x0001_0000);
        u16_be(&mut sfnt, tables.len() as u16);
        u16_be(&mut sfnt, 128);
        u16_be(&mut sfnt, 3);
        u16_be(&mut sfnt, 0);
        let mut offset = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            sfnt.extend_from_slice(*tag);
            u32_be(&mut sfnt, 0);
            u32_be(&mut sfnt, offset as u32);
            u32_be(&mut sfnt, data.len() as u32);
            offset += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            sfnt.extend_from_slice(data);
            while sfnt.len() % 4 != 0 {
                sfnt.push(0);
            }
        }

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

    fn build_simple_rect_glyf(x0: i16, y0: i16, x1: i16, y1: i16) -> Vec<u8> {
        let mut g = Vec::new();
        // numberOfContours = 1
        g.extend_from_slice(&1i16.to_be_bytes());
        g.extend_from_slice(&x0.to_be_bytes());
        g.extend_from_slice(&y0.to_be_bytes());
        g.extend_from_slice(&x1.to_be_bytes());
        g.extend_from_slice(&y1.to_be_bytes());
        // endPtsOfContours[0] = 3
        g.extend_from_slice(&3u16.to_be_bytes());
        // instructionLength = 0
        g.extend_from_slice(&0u16.to_be_bytes());
        // 4 on-curve flags (0x01)
        g.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
        // x deltas: x0, (x1-x0), 0, -(x1-x0)
        let dx = x1 - x0;
        let dy = y1 - y0;
        for &v in &[x0, dx, 0, -dx] {
            g.extend_from_slice(&v.to_be_bytes());
        }
        // y deltas: y0, 0, (y1-y0), 0
        for &v in &[y0, 0, dy, 0] {
            g.extend_from_slice(&v.to_be_bytes());
        }
        while g.len() % 4 != 0 {
            g.push(0);
        }
        g
    }

    fn build_synthetic_colr_ttf() -> Vec<u8> {
        build_synthetic_colr_ttf_with_layer1_palette(1)
    }

    fn build_synthetic_colr_ttf_with_layer1_palette(layer1_palette: u16) -> Vec<u8> {
        fn u16_be(out: &mut Vec<u8>, v: u16) {
            out.extend_from_slice(&v.to_be_bytes());
        }
        fn i16_be(out: &mut Vec<u8>, v: i16) {
            out.extend_from_slice(&v.to_be_bytes());
        }
        fn u32_be(out: &mut Vec<u8>, v: u32) {
            out.extend_from_slice(&v.to_be_bytes());
        }

        // Glyphs: 0=.notdef, 1='*' (U+2B50 star emoji, base color glyph),
        // 2=left red square layer, 3=right blue square layer.
        let mut cmap = Vec::new();
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 1);
        u16_be(&mut cmap, 3);
        u16_be(&mut cmap, 1);
        u32_be(&mut cmap, 12);
        let codes: [(u16, u16); 2] = [(0x2B50, 1), (0xFFFF, 0)];
        let seg_count = codes.len() as u16;
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 16 + seg_count * 8);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, seg_count * 2);
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 1);
        u16_be(&mut cmap, 0);
        for &(cp, _) in &codes {
            u16_be(&mut cmap, cp);
        }
        u16_be(&mut cmap, 0);
        for &(cp, _) in &codes {
            u16_be(&mut cmap, cp);
        }
        for &(cp, gid) in &codes {
            let delta = if cp == 0xFFFF {
                1i16
            } else {
                (gid as i32 - cp as i32) as i16
            };
            i16_be(&mut cmap, delta);
        }
        for _ in &codes {
            u16_be(&mut cmap, 0);
        }

        let mut head = Vec::new();
        u16_be(&mut head, 1);
        u16_be(&mut head, 0);
        u32_be(&mut head, 0x0001_0000);
        u32_be(&mut head, 0);
        u32_be(&mut head, 0x5F0F_3CF5);
        u16_be(&mut head, 0x0003);
        u16_be(&mut head, 1000);
        head.extend_from_slice(&[0; 16]);
        i16_be(&mut head, 0);
        i16_be(&mut head, 0);
        i16_be(&mut head, 1000);
        i16_be(&mut head, 800);
        u16_be(&mut head, 0);
        u16_be(&mut head, 8);
        i16_be(&mut head, 2);
        i16_be(&mut head, 1); // indexToLocFormat = long (u32)
        i16_be(&mut head, 0);

        let mut hhea = Vec::new();
        u16_be(&mut hhea, 1);
        u16_be(&mut hhea, 0);
        i16_be(&mut hhea, 800);
        i16_be(&mut hhea, -200);
        i16_be(&mut hhea, 0);
        u16_be(&mut hhea, 1000);
        i16_be(&mut hhea, 0);
        i16_be(&mut hhea, 0);
        i16_be(&mut hhea, 1000);
        i16_be(&mut hhea, 1);
        i16_be(&mut hhea, 0);
        i16_be(&mut hhea, 0);
        hhea.extend_from_slice(&[0; 8]);
        i16_be(&mut hhea, 0);
        u16_be(&mut hhea, 4);

        let mut hmtx = Vec::new();
        for adv in [500u16, 1000, 1000, 1000] {
            u16_be(&mut hmtx, adv);
            i16_be(&mut hmtx, 0);
        }

        let mut maxp = Vec::new();
        u32_be(&mut maxp, 0x0001_0000);
        u16_be(&mut maxp, 4);
        maxp.resize(32, 0);

        let g2 = build_simple_rect_glyf(50, 50, 450, 750);
        let g3 = build_simple_rect_glyf(550, 50, 950, 750);
        let mut glyf = Vec::new();
        let o0 = 0u32;
        let o1 = 0u32;
        let o2 = 0u32;
        glyf.extend_from_slice(&g2);
        let o3 = glyf.len() as u32;
        glyf.extend_from_slice(&g3);
        let o4 = glyf.len() as u32;

        let mut loca = Vec::new();
        for o in [o0, o1, o2, o3, o4] {
            u32_be(&mut loca, o);
        }

        // CPAL v0: 1 palette, 2 entries: [0] = Red (BGRA: 0, 0, 255, 255), [1] = Blue (BGRA: 255, 0, 0, 255).
        let mut cpal = Vec::new();
        u16_be(&mut cpal, 0); // version
        u16_be(&mut cpal, 2); // numPaletteEntries
        u16_be(&mut cpal, 1); // numPalettes
        u16_be(&mut cpal, 2); // numColorRecords
        u32_be(&mut cpal, 14); // colorRecordsArrayOffset
        u16_be(&mut cpal, 0); // colorRecordIndices[0]
        cpal.extend_from_slice(&[0, 0, 255, 255]); // Red
        cpal.extend_from_slice(&[255, 0, 0, 255]); // Blue

        // COLR v0: base glyph 1 -> 2 layers (gid 2 palette 0 = Red, gid 3 palette 1 = Blue).
        let mut colr = Vec::new();
        u16_be(&mut colr, 0); // version
        u16_be(&mut colr, 1); // numBaseGlyphRecords
        u32_be(&mut colr, 14); // baseGlyphRecordsOffset
        u32_be(&mut colr, 20); // layerRecordsOffset
        u16_be(&mut colr, 2); // numLayerRecords
        // BaseGlyphRecord (6 bytes): glyphID=1, firstLayerIndex=0, numLayers=2
        u16_be(&mut colr, 1);
        u16_be(&mut colr, 0);
        u16_be(&mut colr, 2);
        // LayerRecord[0]: glyphID=2, paletteIndex=0
        u16_be(&mut colr, 2);
        u16_be(&mut colr, 0);
        // LayerRecord[1]: glyphID=3, paletteIndex=layer1_palette
        u16_be(&mut colr, 3);
        u16_be(&mut colr, layer1_palette);

        let mut tables: Vec<(&[u8; 4], Vec<u8>)> = vec![
            (b"COLR", colr),
            (b"CPAL", cpal),
            (b"cmap", cmap),
            (b"glyf", glyf),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", hmtx),
            (b"loca", loca),
            (b"maxp", maxp),
        ];
        tables.sort_by_key(|(tag, _)| *tag);

        let mut sfnt = Vec::new();
        u32_be(&mut sfnt, 0x0001_0000);
        u16_be(&mut sfnt, tables.len() as u16);
        u16_be(&mut sfnt, 128);
        u16_be(&mut sfnt, 3);
        u16_be(&mut sfnt, 16);
        let mut offset = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            sfnt.extend_from_slice(*tag);
            u32_be(&mut sfnt, 0);
            u32_be(&mut sfnt, offset as u32);
            u32_be(&mut sfnt, data.len() as u32);
            offset += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            sfnt.extend_from_slice(data);
            while sfnt.len() % 4 != 0 {
                sfnt.push(0);
            }
        }
        sfnt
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
    }

    #[test]
    fn colr_foreground_color_glyph_respects_foreground_changes() {
        let Some(ui_path) = default_font_path() else {
            return;
        };
        let colr_bytes = FontBytes::from(Arc::<[u8]>::from(
            build_synthetic_colr_ttf_with_layer1_palette(0xFFFF),
        ));
        let mut font = SoftwareFont::open(&ui_path)
            .unwrap()
            .with_fallback(colr_bytes)
            .unwrap();

        let run = font.layout("⭐", FontFace::Ui, 32);
        assert_eq!(run.glyphs.len(), 1);
        assert_eq!(run.glyphs[0].font_index, 1);

        // Draw first with bright green foreground.
        let mut green_pixels = vec![0xff00_0000u32; 64 * 64];
        let mut green_canvas = Canvas::new(&mut green_pixels, 64, 64);
        font.draw_run(&mut green_canvas, 4, 4, &run, 0xff00_ff00);
        assert!(
            green_pixels
                .iter()
                .any(|&p| ((p >> 8) & 0xff) > 200 && ((p >> 16) & 0xff) < 40 && (p & 0xff) < 40),
            "expected green foreground COLR layer"
        );

        // Draw again with bright cyan foreground: cache must not return the stale green bitmap.
        let mut cyan_pixels = vec![0xff00_0000u32; 64 * 64];
        let mut cyan_canvas = Canvas::new(&mut cyan_pixels, 64, 64);
        font.draw_run(&mut cyan_canvas, 4, 4, &run, 0xff00_ffff);
        assert!(
            cyan_pixels
                .iter()
                .any(|&p| ((p >> 8) & 0xff) > 200 && (p & 0xff) > 200 && ((p >> 16) & 0xff) < 40),
            "expected cyan foreground COLR layer after foreground color change"
        );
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
}
