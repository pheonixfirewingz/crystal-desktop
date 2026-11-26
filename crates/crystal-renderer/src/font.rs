//! Font discovery, text run layout with kerning, analytical glyph
//! rasterization via [`crate::PathFiller`], and a shared 2 MB LRU glyph cache.

use crate::path::{AlphaMask, Path, PathFiller, Transform2D};
use crate::{Canvas, Rect};
use std::collections::HashMap;
use std::io;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use ttf_parser::gsub::{SingleSubstitution, SubstitutionSubtable};
use ttf_parser::{Face, GlyphId, OutlineBuilder, Tag};

/// Shared glyph cache byte budget across both UI and monospace faces (2 MB).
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
}

/// One positioned glyph inside a laid-out [`TextRun`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PositionedGlyph {
    pub glyph_id: u16,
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

type GlyphKey = (FontFace, u16, u16);

struct LruNode {
    key: GlyphKey,
    mask: GlyphMask,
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

    fn get(&mut self, key: &GlyphKey) -> Option<GlyphMask> {
        let slot = *self.index.get(key)?;
        self.promote(slot);
        Some(self.nodes[slot].as_ref()?.mask.clone())
    }

    fn insert(&mut self, key: GlyphKey, mask: GlyphMask) {
        if let Some(&slot) = self.index.get(&key) {
            self.promote(slot);
            return;
        }
        let entry_bytes = mask.alpha.len() + ENTRY_OVERHEAD;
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
            mask,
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
#[derive(Clone, Debug)]
pub struct FontMeasure(FontBytes);

impl FontMeasure {
    /// Byte offsets and pen positions after each character in a run.
    pub fn positions<'a>(
        &'a self,
        text: &'a str,
        pixel_size: u16,
    ) -> impl Iterator<Item = (usize, i32)> + 'a {
        let face = Face::parse(&self.0, 0).expect("validated font");
        let scale = f32::from(pixel_size) / f32::from(face.units_per_em());
        let mut previous = None;
        let mut width = 0;
        text.char_indices().map(move |(offset, ch)| {
            let (character, count) = match ch {
                '\t' => (' ', 4),
                '\r' | '\n' => (' ', 0),
                _ => (ch, 1),
            };
            if let Some(glyph) = resolve_glyph(&face, character, false) {
                for _ in 0..count {
                    if let Some(left) = previous {
                        width += kerning(&face, left, glyph, scale);
                    }
                    width += (f32::from(face.glyph_hor_advance(glyph).unwrap_or(0)) * scale).round()
                        as i32;
                    previous = Some(glyph);
                }
            }
            (offset + ch.len_utf8(), width)
        })
    }
}

/// Software font rasterizer supporting UI and monospace faces with a shared
/// bounded LRU glyph cache.
pub struct SoftwareFont {
    ui: FontBytes,
    mono: Option<FontBytes>,
    cache: GlyphCache,
    raw_path: Path,
    filler: PathFiller,
    mask_scratch: AlphaMask,
    contrast: Option<(u32, u16)>,
}

impl SoftwareFont {
    pub fn ui_measure(&self) -> FontMeasure {
        FontMeasure(self.ui.clone())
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
        let ui_path = default_font_path().ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "no supported system font found")
        })?;
        let mono = default_mono_font_path()
            .and_then(|path| FontBytes::open(&path).ok())
            .filter(|bytes| Face::parse(bytes, 0).is_ok());
        Self::from_font_bytes(FontBytes::open(&ui_path)?, mono)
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
            FontFace::Mono => self.mono.as_deref().unwrap_or(&self.ui),
        }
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

    /// Lays out `text` in `face` at `pixel_size`, returning glyph ids, relative
    /// offsets, and kerning-adjusted advances without rasterizing glyphs.
    pub fn layout(&self, text: &str, face: FontFace, pixel_size: u16) -> TextRun {
        self.layout_with_options(text, face, pixel_size, false)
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
        let Ok(parsed) = Face::parse(self.face_bytes(face), 0) else {
            return TextRun {
                face,
                pixel_size,
                baseline: 0,
                ascender: 0,
                descender: 0,
                line_height: 0,
                width: 0,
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
                glyphs: Vec::new(),
            };
        }
        let scale = f32::from(pixel_size) / f32::from(parsed.units_per_em());
        let ascender = (f32::from(parsed.ascender()) * scale).ceil() as i32;
        let descender = (f32::from(parsed.descender()) * scale).floor() as i32;
        let line_gap = (f32::from(parsed.line_gap()) * scale).round() as i32;
        let line_height = (ascender - descender + line_gap).max(i32::from(pixel_size));

        let mut x = 0i32;
        let mut previous = None;
        let mut glyphs = Vec::with_capacity(text.len());
        for character in text.chars() {
            let Some(glyph) = resolve_glyph(&parsed, character, tabular) else {
                continue;
            };
            if let Some(left) = previous {
                x += kerning(&parsed, left, glyph, scale);
            }
            let advance =
                (f32::from(parsed.glyph_hor_advance(glyph).unwrap_or(0)) * scale).round() as i32;
            glyphs.push(PositionedGlyph {
                glyph_id: glyph.0,
                x,
                y: 0,
                advance,
            });
            x += advance;
            previous = Some(glyph);
        }

        TextRun {
            face,
            pixel_size,
            baseline: ascender,
            ascender,
            descender,
            line_height,
            width: x,
            glyphs,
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
        let Ok(parsed) = Face::parse(self.face_bytes(FontFace::Mono), 0) else {
            return TextRun {
                face: FontFace::Mono,
                pixel_size,
                baseline: 0,
                ascender: 0,
                descender: 0,
                line_height: 0,
                width: 0,
                glyphs: Vec::new(),
            };
        };
        if pixel_size == 0 || cell_width <= 0 {
            return TextRun {
                face: FontFace::Mono,
                pixel_size,
                baseline: 0,
                ascender: 0,
                descender: 0,
                line_height: 0,
                width: 0,
                glyphs: Vec::new(),
            };
        }
        let scale = f32::from(pixel_size) / f32::from(parsed.units_per_em());
        let ascender = (f32::from(parsed.ascender()) * scale).ceil() as i32;
        let descender = (f32::from(parsed.descender()) * scale).floor() as i32;
        let line_gap = (f32::from(parsed.line_gap()) * scale).round() as i32;
        let line_height = (ascender - descender + line_gap).max(i32::from(pixel_size));

        let mut glyphs = Vec::with_capacity(cells.len());
        let mut max_right = 0i32;
        for &(col, character) in cells {
            let Some(glyph) = resolve_glyph(&parsed, character, false) else {
                continue;
            };
            let x = col * cell_width;
            glyphs.push(PositionedGlyph {
                glyph_id: glyph.0,
                x,
                y: 0,
                advance: cell_width,
            });
            max_right = max_right.max(x + cell_width);
        }

        TextRun {
            face: FontFace::Mono,
            pixel_size,
            baseline: ascender,
            ascender,
            descender,
            line_height,
            width: max_right,
            glyphs,
        }
    }

    /// Enables the UI acceptance dump and updates the backdrop for transparent surfaces.
    pub fn set_contrast_backdrop(&mut self, color: u32) {
        let seen = self.contrast.map_or(0, |(_, seen)| seen);
        self.contrast = Some((color, seen));
    }

    /// Blends a laid-out [`TextRun`] at `(x, top)` onto `canvas` with
    /// gamma-correct coverage, returning the final pen X coordinate (`x + run.width`).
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
            let mask = self.glyph_mask(run.face, GlyphId(positioned.glyph_id), run.pixel_size);
            if mask.width > 0 && mask.height > 0 {
                let left = x + positioned.x + mask.left;
                let top = baseline + positioned.y - mask.top;
                if let Some((backdrop, seen)) = self.contrast.as_mut()
                    && let Some(rect) = canvas.clip.intersect(Rect {
                        x: left,
                        y: top,
                        width: mask.width,
                        height: mask.height,
                    })
                    && color >> 24 != 0
                {
                    let x = rect.x as usize + rect.width as usize / 2;
                    let y = rect.y as usize + rect.height as usize / 2;
                    let background =
                        crate::over(canvas.pixels[y * canvas.width as usize + x], *backdrop);
                    let alpha = color >> 24;
                    let rgb = [16, 8, 0]
                        .map(|shift| ((((color >> shift) & 255) * 255 / alpha).min(255)) as u8);
                    let fg = crate::rgb_luma(rgb);
                    let bg = crate::rgb_luma([16, 8, 0].map(|shift| (background >> shift) as u8));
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
                canvas.blit_mask_gamma(left, top, mask.width, mask.height, &mask.alpha, color);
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
        let Ok(parsed) = Face::parse(self.face_bytes(face), 0) else {
            return 0;
        };
        if pixel_size == 0 {
            return 0;
        }
        let scale = f32::from(pixel_size) / f32::from(parsed.units_per_em());
        let mut width = 0;
        let mut previous = None;
        for character in text.chars() {
            let Some(glyph) = resolve_glyph(&parsed, character, tabular) else {
                continue;
            };
            if let Some(left) = previous {
                width += kerning(&parsed, left, glyph, scale);
            }
            width +=
                (f32::from(parsed.glyph_hor_advance(glyph).unwrap_or(0)) * scale).round() as i32;
            previous = Some(glyph);
        }
        width
    }

    /// Advance width of `text` in [`FontFace::Ui`] at `pixel_size`, matching
    /// [`Self::draw`] and [`Self::layout`].
    pub fn measure(&mut self, text: &str, pixel_size: u16) -> i32 {
        self.measure_face(text, FontFace::Ui, pixel_size)
    }

    #[allow(clippy::too_many_arguments)]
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
    #[allow(clippy::too_many_arguments)]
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

    fn glyph_mask(&mut self, face: FontFace, glyph: GlyphId, pixel_size: u16) -> GlyphMask {
        let key = (face, glyph.0, pixel_size);
        if let Some(cached) = self.cache.get(&key) {
            return cached;
        }
        let mask = self.rasterize_glyph(face, glyph, pixel_size);
        self.cache.insert(key, mask.clone());
        mask
    }

    fn rasterize_glyph(&mut self, face: FontFace, glyph: GlyphId, pixel_size: u16) -> GlyphMask {
        let face_bytes: &[u8] = match face {
            FontFace::Ui => &self.ui,
            FontFace::Mono => self.mono.as_deref().unwrap_or(&self.ui),
        };
        let Ok(parsed) = Face::parse(face_bytes, 0) else {
            return empty_mask();
        };
        let scale = f32::from(pixel_size) / f32::from(parsed.units_per_em());
        self.raw_path.clear();
        let Some(bounds) = parsed.outline_glyph(glyph, &mut PathOutline(&mut self.raw_path)) else {
            return empty_mask();
        };
        let left = (f32::from(bounds.x_min) * scale).floor() as i32 - 1;
        let right = (f32::from(bounds.x_max) * scale).ceil() as i32 + 1;
        let bottom = (f32::from(bounds.y_min) * scale).floor() as i32 - 1;
        let top = (f32::from(bounds.y_max) * scale).ceil() as i32 + 1;
        let width = right.saturating_sub(left) as u32;
        let height = top.saturating_sub(bottom) as u32;
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            return GlyphMask {
                width: 0,
                height: 0,
                left,
                top,
                alpha: Arc::from([]),
            };
        }
        self.mask_scratch.resize(width, height);
        let transform = Transform2D::scale_translate(scale, -scale, -left as f32, top as f32);
        self.filler
            .fill_mask_transformed(&self.raw_path, transform, &mut self.mask_scratch);
        GlyphMask {
            width,
            height,
            left,
            top,
            alpha: Arc::from(self.mask_scratch.pixels()),
        }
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

fn empty_mask() -> GlyphMask {
    GlyphMask {
        width: 0,
        height: 0,
        left: 0,
        top: 0,
        alpha: Arc::from([]),
    }
}

struct PathOutline<'a>(&'a mut Path);

impl OutlineBuilder for PathOutline<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x, y);
    }

    fn close(&mut self) {
        self.0.close();
    }
}

fn resolve_glyph(face: &Face<'_>, character: char, tabular: bool) -> Option<GlyphId> {
    let glyph = face
        .glyph_index(character)
        .or_else(|| face.glyph_index('\u{fffd}'))?;
    Some(if tabular {
        substitute_tnum(face, glyph)
    } else {
        glyph
    })
}

fn substitute_tnum(face: &Face<'_>, glyph: GlyphId) -> GlyphId {
    let Some(gsub) = face.tables().gsub else {
        return glyph;
    };
    let tnum_tag = Tag::from_bytes(b"tnum");

    // Prefer `tnum` features attached to `DFLT` or `latn` default language systems.
    for script_tag in [Tag::from_bytes(b"DFLT"), Tag::from_bytes(b"latn")] {
        if let Some(script) = gsub.scripts.find(script_tag)
            && let Some(lang) = script.default_language
        {
            for feature_index in lang.feature_indices {
                if let Some(feature) = gsub.features.get(feature_index)
                    && feature.tag == tnum_tag
                    && let Some(substituted) = apply_tnum_feature(&gsub, feature, glyph)
                {
                    return substituted;
                }
            }
        }
    }

    // Fall back to any `tnum` feature record in the GSUB feature list.
    for feature in gsub.features {
        if feature.tag == tnum_tag
            && let Some(substituted) = apply_tnum_feature(&gsub, feature, glyph)
        {
            return substituted;
        }
    }

    glyph
}

fn apply_tnum_feature(
    gsub: &ttf_parser::opentype_layout::LayoutTable<'_>,
    feature: ttf_parser::opentype_layout::Feature<'_>,
    glyph: GlyphId,
) -> Option<GlyphId> {
    for lookup_index in feature.lookup_indices {
        let Some(lookup) = gsub.lookups.get(lookup_index) else {
            continue;
        };
        for subtable in lookup.subtables.into_iter::<SubstitutionSubtable<'_>>() {
            if let SubstitutionSubtable::Single(single) = subtable {
                match single {
                    SingleSubstitution::Format1 { coverage, delta } => {
                        if coverage.get(glyph).is_some() {
                            return Some(GlyphId((i32::from(glyph.0) + i32::from(delta)) as u16));
                        }
                    }
                    SingleSubstitution::Format2 {
                        coverage,
                        substitutes,
                    } => {
                        if let Some(index) = coverage.get(glyph)
                            && let Some(sub) = substitutes.get(index)
                        {
                            return Some(sub);
                        }
                    }
                }
            }
        }
    }
    None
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
        let mk = |byte: u8| GlyphMask {
            width: 3,
            height: 3,
            left: 0,
            top: 3,
            alpha: Arc::from([byte; 9]),
        };
        let k1 = (FontFace::Ui, 1, 16);
        let k2 = (FontFace::Mono, 2, 16);
        let k3 = (FontFace::Ui, 3, 16);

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
        let huge = GlyphMask {
            width: 20,
            height: 20,
            left: 0,
            top: 20,
            alpha: Arc::from([255; 400]),
        };
        cache.insert((FontFace::Ui, 4, 40), huge);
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
}
