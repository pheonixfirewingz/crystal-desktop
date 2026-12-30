//! Text layout engine built on `crystal-renderer`: word wrapping, explicit
//! line breaks, line clamping, ellipsis, alignment, and OpenType `tnum`
//! tabular figures.

use crate::geom::{Scale, Size};
use crystal_renderer::{Canvas, FontFace, Rect, SoftwareFont, TextRun};
use std::cell::{Cell, RefCell};
use std::io;

thread_local! {
    /// The UI face of this thread's text engine, for views that size a node
    /// before layout runs (menus, tooltips).
    static VIEW_MEASURE: RefCell<Option<crystal_renderer::FontMeasure>> =
        const { RefCell::new(None) };
    /// The theme's text scale, which layout applies to every text size.
    static VIEW_TEXT_SCALE: Cell<f32> = const { Cell::new(1.0) };
}

pub(crate) fn set_view_text_scale(scale: f32) {
    VIEW_TEXT_SCALE.set(scale);
}

/// Runs `f` with the thread-local view text scale set to `scale`
/// (clamped to `0.75..=2.0`), restoring the previous scale on return or unwind.
pub fn with_text_scale<R>(scale: f32, f: impl FnOnce() -> R) -> R {
    struct Guard(f32);
    impl Drop for Guard {
        fn drop(&mut self) {
            VIEW_TEXT_SCALE.set(self.0);
        }
    }
    let _guard = Guard(VIEW_TEXT_SCALE.replace(scale.clamp(0.75, 2.0)));
    f()
}

/// Text size enlarges text up to this many logical px; the type ramp's
/// largest role below the clock (`Heading`, 22px) still reaches 200%.
/// Display text already larger (the 52px centre clock) keeps its size, so
/// it does not outgrow its panel.
pub const MAX_SCALED_TEXT: f32 = 48.0;

/// `size` under text scale `scale` (Refract › Accessibility › Text size).
pub fn scaled_text_size(size: f32, scale: f32) -> f32 {
    if scale <= 1.0 {
        size * scale
    } else {
        (size * scale).min(size.max(MAX_SCALED_TEXT))
    }
}

/// The text scale layout applies (Refract › Accessibility › Text size), for
/// views that drop a line which cannot fit a fixed-height bar.
pub fn view_text_scale() -> f32 {
    VIEW_TEXT_SCALE.get()
}

/// How much fixed-size controls (sidebar rows, their icons, search
/// fields) grow with the text size: 1 at default text, up to 2, so a row
/// keeps its padding around text that has grown.
pub fn control_scale() -> f32 {
    view_text_scale().clamp(1.0, 2.0)
}

/// The logical width of one line of `text` in the UI face at `size`
/// logical px, as layout will draw it. Falls back to an estimate of 0.55 em
/// a character when no text engine exists on this thread.
pub fn view_text_width(text: &str, size: f32) -> f32 {
    let size = scaled_text_size(size, VIEW_TEXT_SCALE.get());
    VIEW_MEASURE.with_borrow(|measure| match measure {
        Some(measure) => {
            // Measure at 4× and scale down, so rounding stays sub-pixel.
            let px = (size * 4.0).round().clamp(1.0, f32::from(u16::MAX)) as u16;
            measure.positions(text, px).last().map_or(0, |(_, w)| w) as f32 / 4.0
        }
        None => text.chars().count() as f32 * size * 0.55,
    })
}

/// Typographic hierarchy tokens from `plan/design.md`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TextRole {
    /// `10px` / Semibold: unread badges, compact status indicators.
    Micro,
    /// `11px` / Regular: timestamps, secondary taskbar text.
    Caption,
    /// `11.5px` / Regular: footnotes, dense table cells.
    Note,
    /// `12px` / Regular: notification bodies, pills, taskbar clock.
    Small,
    /// `13px` / Regular: default text, menus, title bars.
    Body,
    /// `13px` / Semibold: notification titles, section headers.
    Label,
    /// `15px` / Semibold: dialog and popover headers, toolbars, metric headlines.
    Subhead,
    /// `20px` / Semibold: settings page titles.
    Title,
    /// `22px` / Bold: Quartz page headers.
    Heading,
    /// `52px` / Light: notification centre clock.
    Clock,
    /// Explicit logical pixel size.
    Custom(f32),
}

impl TextRole {
    pub const fn logical_size(self) -> f32 {
        match self {
            Self::Micro => 10.0,
            Self::Caption => 11.0,
            Self::Note => 11.5,
            Self::Small => 12.0,
            Self::Body => 13.0,
            Self::Label => 13.0,
            Self::Subhead => 15.0,
            Self::Title => 20.0,
            Self::Heading => 22.0,
            Self::Clock => 52.0,
            Self::Custom(px) => px,
        }
    }

    pub const fn default_weight(self) -> FontWeight {
        match self {
            Self::Caption | Self::Note | Self::Small | Self::Body | Self::Custom(_) => {
                FontWeight::Regular
            }
            Self::Micro | Self::Label | Self::Subhead | Self::Title => FontWeight::Semibold,
            Self::Heading => FontWeight::Bold,
            Self::Clock => FontWeight::Light,
        }
    }
}

/// Logical font weights from `plan/design.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontWeight {
    Light,
    Regular,
    Medium,
    Semibold,
    Bold,
}

/// Horizontal alignment inside a text box.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextAlign {
    #[default]
    Start,
    Center,
    End,
}

/// Wrapping strategy for [`TextEngine::layout_text`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum TextWrap {
    #[default]
    NoWrap,
    Word,
}

/// Full styling specification for a text block.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub face: FontFace,
    pub size: f32,
    pub weight: FontWeight,
    pub align: TextAlign,
    pub wrap: TextWrap,
    pub max_lines: Option<usize>,
    pub ellipsis: bool,
    pub tabular: bool,
    pub line_height_mult: f32,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self::body()
    }
}

impl TextStyle {
    pub const fn from_role(role: TextRole) -> Self {
        Self {
            face: FontFace::Ui,
            size: role.logical_size(),
            weight: role.default_weight(),
            align: TextAlign::Start,
            wrap: TextWrap::NoWrap,
            max_lines: None,
            ellipsis: false,
            tabular: matches!(role, TextRole::Clock),
            line_height_mult: 1.35,
        }
    }

    pub const fn micro() -> Self {
        Self::from_role(TextRole::Micro)
    }

    pub const fn caption() -> Self {
        Self::from_role(TextRole::Caption)
    }

    pub const fn note() -> Self {
        Self::from_role(TextRole::Note)
    }

    pub const fn small() -> Self {
        Self::from_role(TextRole::Small)
    }

    pub const fn body() -> Self {
        Self::from_role(TextRole::Body)
    }

    pub const fn label() -> Self {
        Self::from_role(TextRole::Label)
    }

    pub const fn subhead() -> Self {
        Self::from_role(TextRole::Subhead)
    }

    pub const fn title() -> Self {
        Self::from_role(TextRole::Title)
    }

    pub const fn heading() -> Self {
        Self::from_role(TextRole::Heading)
    }

    pub const fn clock() -> Self {
        Self::from_role(TextRole::Clock)
    }

    pub const fn mono(size: f32) -> Self {
        Self {
            face: FontFace::Mono,
            size,
            weight: FontWeight::Regular,
            align: TextAlign::Start,
            wrap: TextWrap::NoWrap,
            max_lines: None,
            ellipsis: false,
            tabular: true,
            line_height_mult: 1.45,
        }
    }

    pub const fn with_size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    pub const fn with_weight(mut self, weight: FontWeight) -> Self {
        self.weight = weight;
        self
    }

    pub const fn with_align(mut self, align: TextAlign) -> Self {
        self.align = align;
        self
    }

    pub const fn with_wrap(mut self, wrap: TextWrap) -> Self {
        self.wrap = wrap;
        self
    }

    pub const fn with_ellipsis(mut self, ellipsis: bool) -> Self {
        self.ellipsis = ellipsis;
        self
    }

    pub const fn with_tabular(mut self, tabular: bool) -> Self {
        self.tabular = tabular;
        self
    }

    /// Line height as a multiple of the size (CSS `line-height`).
    pub const fn with_line_height(mut self, multiple: f32) -> Self {
        self.line_height_mult = multiple;
        self
    }

    /// Quantized hash-friendly key components for layout caching.
    pub(crate) fn cache_key_bits(self) -> (u8, u32, u8, u8, u8, u16, bool, bool, u32) {
        (
            match self.face {
                FontFace::Ui => 0,
                FontFace::Mono => 1,
                FontFace::MonoItalic => 2,
            },
            self.size.to_bits(),
            match self.weight {
                FontWeight::Light => 0,
                FontWeight::Regular => 1,
                FontWeight::Medium => 2,
                FontWeight::Semibold => 3,
                FontWeight::Bold => 4,
            },
            match self.align {
                TextAlign::Start => 0,
                TextAlign::Center => 1,
                TextAlign::End => 2,
            },
            match self.wrap {
                TextWrap::NoWrap => 0,
                TextWrap::Word => 1,
            },
            self.max_lines.unwrap_or(0).min(u16::MAX as usize) as u16,
            self.ellipsis,
            self.tabular,
            self.line_height_mult.to_bits(),
        )
    }
}

/// One laid-out visual line inside a [`TextLayout`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LaidOutLine {
    pub run: TextRun,
    pub y_offset: i32,
    pub width_px: i32,
    pub ellipsized: bool,
}

/// Complete multi-line text layout ready for measurement and rendering.
#[derive(Clone, Debug, PartialEq)]
pub struct TextLayout {
    pub lines: Vec<LaidOutLine>,
    pub width_px: i32,
    pub height_px: i32,
    pub line_height_px: i32,
    pub truncated: bool,
    pub scale: Scale,
}

impl TextLayout {
    pub fn logical_size(&self) -> Size {
        Size::new(
            self.scale.to_logical_f32(self.width_px as f32),
            self.scale.to_logical_f32(self.height_px as f32),
        )
    }
}

/// Shared font engine owning `crystal_renderer::SoftwareFont` (and its 2 MB
/// glyph cache).
pub struct TextEngine {
    font: SoftwareFont,
    contrast_dump: bool,
}

impl std::fmt::Debug for TextEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextEngine")
            .field("contrast_dump", &self.contrast_dump)
            .finish_non_exhaustive()
    }
}

impl TextEngine {
    pub fn open_default() -> io::Result<Self> {
        Ok(Self::from_font(SoftwareFont::open_default()?))
    }

    pub fn from_font(font: SoftwareFont) -> Self {
        VIEW_MEASURE.set(Some(font.ui_measure()));
        Self {
            font,
            contrast_dump: std::env::var_os("CRYSTAL_TEST_CONTRAST").is_some(),
        }
    }

    pub(crate) fn set_contrast_backdrop(&mut self, color: u32) {
        if self.contrast_dump {
            self.font.set_contrast_backdrop(color);
        }
    }

    pub fn font(&self) -> &SoftwareFont {
        &self.font
    }

    pub fn font_mut(&mut self) -> &mut SoftwareFont {
        &mut self.font
    }

    /// Logical `(width, height)` of one monospace terminal cell for `logical_size`
    /// and `line_height_mult` at `scale`.
    pub fn mono_cell_size(&self, logical_size: f32, line_height_mult: f32, scale: Scale) -> Size {
        let pixel_size = scale
            .to_physical_u32(logical_size.max(1.0))
            .clamp(1, u16::MAX as u32) as u16;
        let metrics = self.font.metrics(FontFace::Mono, pixel_size);
        let cell_w_px = self
            .font
            .measure_face("M", FontFace::Mono, pixel_size)
            .max(1);
        let cell_h_px = metrics
            .line_height
            .max((f32::from(pixel_size) * line_height_mult).round() as i32)
            .max(1);
        Size::new(
            scale.to_logical_f32(cell_w_px as f32),
            scale.to_logical_f32(cell_h_px as f32),
        )
    }

    /// Lays out `text` according to `style`, `max_width_logical`, and `scale`.
    pub fn layout_text(
        &self,
        text: &str,
        style: TextStyle,
        max_width_logical: Option<f32>,
        scale: Scale,
    ) -> TextLayout {
        let pixel_size = scale
            .to_physical_u32(style.size.max(1.0))
            .clamp(1, u16::MAX as u32) as u16;
        let metrics = self.font.metrics(style.face, pixel_size);
        let line_height_px = metrics
            .line_height
            .max(((f32::from(pixel_size)) * style.line_height_mult).round() as i32)
            .max(1);

        let max_width_px = max_width_logical.map(|w| {
            if w.is_finite() {
                scale.to_physical_i32(w.max(0.0))
            } else {
                i32::MAX
            }
        });

        let mut raw_lines: Vec<String> = Vec::new();
        let mut truncated = false;

        let paragraphs: Vec<&str> = if text.is_empty() {
            vec![""]
        } else {
            text.split('\n').collect()
        };

        let limit_lines = style.max_lines.filter(|&n| n > 0);
        'para: for (p_idx, para) in paragraphs.iter().enumerate() {
            if let Some(limit) = limit_lines
                && raw_lines.len() >= limit
            {
                truncated = true;
                break 'para;
            }
            if let Some(max_w) = max_width_px.filter(|&w| w != i32::MAX)
                && style.wrap == TextWrap::Word
            {
                let wrapped =
                    self.wrap_paragraph(para, style.face, pixel_size, style.tabular, max_w);
                for line in wrapped {
                    if let Some(limit) = limit_lines
                        && raw_lines.len() >= limit
                    {
                        truncated = true;
                        break 'para;
                    }
                    raw_lines.push(line);
                }
            } else {
                raw_lines.push((*para).to_owned());
            }
            if let Some(limit) = limit_lines
                && raw_lines.len() >= limit
                && p_idx + 1 < paragraphs.len()
            {
                truncated = true;
                break 'para;
            }
        }

        if raw_lines.is_empty() {
            raw_lines.push(String::new());
        }

        let last_idx = raw_lines.len() - 1;
        let mut lines = Vec::with_capacity(raw_lines.len());
        let mut max_line_width = 0i32;

        for (idx, mut line_text) in raw_lines.into_iter().enumerate() {
            let mut ellipsized = false;
            if idx == last_idx
                && style.ellipsis
                && let Some(max_w) = max_width_px
                && max_w < i32::MAX
            {
                let needs_clamp_ellipsis = truncated;
                let measured = self.measure_line(&line_text, style.face, pixel_size, style.tabular);
                if needs_clamp_ellipsis || measured > max_w {
                    line_text = self.ellipsize_line(
                        &line_text,
                        style.face,
                        pixel_size,
                        style.tabular,
                        max_w,
                    );
                    ellipsized = true;
                    truncated = true;
                }
            } else if idx == last_idx && truncated && style.ellipsis && max_width_px.is_none() {
                // Line clamped with no width bound: append ellipsis directly.
                line_text.push('…');
                ellipsized = true;
            }

            let run =
                self.font
                    .layout_with_options(&line_text, style.face, pixel_size, style.tabular);
            let width_px = run.width;
            max_line_width = max_line_width.max(width_px);
            lines.push(LaidOutLine {
                run,
                y_offset: idx as i32 * line_height_px,
                width_px,
                ellipsized,
            });
        }

        let height_px = (lines.len() as i32 * line_height_px).max(line_height_px);
        TextLayout {
            lines,
            width_px: max_line_width,
            height_px,
            line_height_px,
            truncated,
            scale,
        }
    }

    fn measure_line(&self, text: &str, face: FontFace, pixel_size: u16, tabular: bool) -> i32 {
        self.font
            .measure_face_with_options(text, face, pixel_size, tabular)
    }

    /// Greedy word wrap. Whitespace inside a line is kept as written
    /// (repeated spaces and tabs included); the whitespace run where a line
    /// breaks, and trailing whitespace, is dropped.
    fn wrap_paragraph(
        &self,
        paragraph: &str,
        face: FontFace,
        pixel_size: u16,
        tabular: bool,
        max_w: i32,
    ) -> Vec<String> {
        if paragraph.is_empty() {
            return vec![String::new()];
        }
        if max_w <= 0 {
            return vec![paragraph.to_owned()];
        }
        let fits = |s: &str| self.measure_line(s, face, pixel_size, tabular) <= max_w;
        let mut lines = Vec::new();
        let mut current = String::new();
        for (gap, word) in whitespace_words(paragraph) {
            if word.is_empty() {
                break; // Trailing whitespace.
            }
            if !current.is_empty() || !gap.is_empty() {
                let start = current.len();
                current.push_str(gap);
                current.push_str(word);
                if fits(&current) {
                    continue;
                }
                current.truncate(start);
                if !current.is_empty() {
                    lines.push(std::mem::take(&mut current));
                }
            }
            if fits(word) {
                current.push_str(word);
            } else {
                let mut parts = self.break_long_word(word, face, pixel_size, tabular, max_w);
                if let Some(last) = parts.pop() {
                    lines.extend(parts);
                    current = last;
                }
            }
        }
        if !current.is_empty() || lines.is_empty() {
            lines.push(current);
        }
        lines
    }

    /// Splits `word` at grapheme boundaries into pieces no wider than
    /// `max_w` (each piece holds at least one grapheme). Each cut is found
    /// by binary search, so this measures O(pieces · log n) times.
    fn break_long_word(
        &self,
        word: &str,
        face: FontFace,
        pixel_size: u16,
        tabular: bool,
        max_w: i32,
    ) -> Vec<String> {
        let bounds = crystal_renderer::grapheme_boundaries(word);
        let mut parts = Vec::new();
        let mut from = 0usize; // Index into `bounds`.
        while from + 1 < bounds.len() {
            let start = bounds[from];
            let end = last_fitting(&bounds, from + 1, |b| {
                self.measure_line(&word[start..b], face, pixel_size, tabular) <= max_w
            })
            .unwrap_or(from + 1);
            parts.push(word[start..bounds[end]].to_owned());
            from = end;
        }
        parts
    }

    /// The longest grapheme-aligned prefix of `line` that fits `max_w` with
    /// `…` appended, found by binary search over the boundaries.
    fn ellipsize_line(
        &self,
        line: &str,
        face: FontFace,
        pixel_size: u16,
        tabular: bool,
        max_w: i32,
    ) -> String {
        if max_w <= 0 {
            return String::new();
        }
        let line = line.trim_end();
        let bounds = crystal_renderer::grapheme_boundaries(line);
        let mut candidate = String::with_capacity(line.len() + '…'.len_utf8());
        let mut fits = |b: usize| {
            candidate.clear();
            candidate.push_str(line[..b].trim_end());
            candidate.push('…');
            self.measure_line(&candidate, face, pixel_size, tabular) <= max_w
        };
        // Where the whole line's glyphs say the cut falls: usually right, and
        // then two measurements settle it instead of a full search.
        let ellipsis = self.measure_line("…", face, pixel_size, tabular);
        let run = self
            .font
            .layout_with_options(line, face, pixel_size, tabular);
        let guess = run
            .glyphs
            .iter()
            .take_while(|glyph| glyph.x + glyph.advance + ellipsis <= max_w)
            .count();
        match last_fitting_near(&bounds, guess, &mut fits) {
            Some(i) => {
                let mut out = line[..bounds[i]].trim_end().to_owned();
                out.push('…');
                out
            }
            None => String::new(),
        }
    }

    /// Draws `layout` inside `rect_px` aligned horizontally per `align` and
    /// vertically centered per line height, skipping lines outside `canvas.clip()`.
    pub fn draw_layout(
        &mut self,
        canvas: &mut Canvas<'_>,
        rect_px: Rect,
        layout: &TextLayout,
        align: TextAlign,
        color: u32,
    ) {
        let clip = canvas.clip();
        if clip.width == 0 || clip.height == 0 || (color >> 24) == 0 {
            return;
        }
        let clip_top = clip.y;
        let clip_bottom = clip.y + clip.height as i32;
        let top_offset = ((rect_px.height as i32 - layout.height_px) / 2).max(0);
        for line in &layout.lines {
            let line_top = rect_px.y + top_offset + line.y_offset;
            let line_bottom = line_top + layout.line_height_px;
            if line_bottom <= clip_top || line_top >= clip_bottom {
                continue;
            }
            let x = match (align, line.run.rtl) {
                (TextAlign::Start, false) | (TextAlign::End, true) => rect_px.x,
                (TextAlign::Center, _) => rect_px.x + ((rect_px.width as i32 - line.width_px) / 2),
                (TextAlign::End, false) | (TextAlign::Start, true) => {
                    rect_px.x + (rect_px.width as i32 - line.width_px)
                }
            };
            let vertical_pad = ((layout.line_height_px - line.run.line_height) / 2).max(0);
            self.font
                .draw_run(canvas, x, line_top + vertical_pad, &line.run, color);
        }
    }
}

/// `(whitespace before, word)` pairs of `text`. A trailing whitespace run
/// comes as a final pair with an empty word.
fn whitespace_words(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let gap_end = rest
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(rest.len());
        let (gap, tail) = rest.split_at(gap_end);
        let word_end = tail.find(char::is_whitespace).unwrap_or(tail.len());
        let (word, next) = tail.split_at(word_end);
        rest = next;
        Some((gap, word))
    })
}

/// The largest index `i >= lo` into `bounds` with `fits(bounds[i])`, assuming
/// `fits` holds for a prefix of the indices and then fails. `None` when even
/// `bounds[lo]` does not fit.
fn last_fitting(bounds: &[usize], lo: usize, mut fits: impl FnMut(usize) -> bool) -> Option<usize> {
    if lo >= bounds.len() || !fits(bounds[lo]) {
        return None;
    }
    let (mut good, mut bad) = (lo, bounds.len());
    while bad - good > 1 {
        let mid = good + (bad - good) / 2;
        if fits(bounds[mid]) {
            good = mid;
        } else {
            bad = mid;
        }
    }
    Some(good)
}

/// [`last_fitting`] from the first index on, trying `guess` and the index
/// after it before searching the side the answer is on.
fn last_fitting_near(
    bounds: &[usize],
    guess: usize,
    mut fits: impl FnMut(usize) -> bool,
) -> Option<usize> {
    if guess >= bounds.len() {
        return last_fitting(bounds, 0, fits);
    }
    if !fits(bounds[guess]) {
        return last_fitting(&bounds[..guess], 0, fits);
    }
    if guess + 1 == bounds.len() || !fits(bounds[guess + 1]) {
        return Some(guess);
    }
    last_fitting(bounds, guess + 1, fits)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystal_renderer::test_font::{TestFont, single_substitution_gsub};

    #[test]
    fn a_guess_never_changes_the_last_fitting_index() {
        let bounds: Vec<usize> = (0..12).map(|index| index * 3).collect();
        for limit in -1i32..=40 {
            let fits = |bound: usize| bound as i32 <= limit;
            for guess in 0..15 {
                let mut probes = 0;
                let found = last_fitting_near(&bounds, guess, |bound| {
                    probes += 1;
                    fits(bound)
                });
                assert_eq!(
                    found,
                    last_fitting(&bounds, 0, fits),
                    "{limit} from {guess}"
                );
                if found == Some(guess) {
                    assert!(probes <= 2);
                }
            }
        }
    }

    fn test_ttf_with_tnum() -> Vec<u8> {
        // Glyphs: ' ' 1, '0' 2, '1' 3, 'a' 4, 'b' 5, 'w' 6, '…' 7,
        // tabular '0' 8, tabular '1' 9.
        TestFont::new(
            &[
                (0x0020, 1),
                (0x0030, 2),
                (0x0031, 3),
                (0x0061, 4),
                (0x0062, 5),
                (0x0077, 6),
                (0x2026, 7),
            ],
            &[500, 300, 650, 350, 500, 500, 800, 800, 550, 550],
        )
        .with_table(
            *b"GSUB",
            single_substitution_gsub(*b"tnum", &[(2, 8), (3, 9)]),
        )
        .build()
    }

    #[test]
    fn double_text_doubles_the_ramp_but_not_the_clock() {
        for role in [
            TextRole::Micro,
            TextRole::Caption,
            TextRole::Note,
            TextRole::Small,
            TextRole::Body,
            TextRole::Label,
            TextRole::Subhead,
            TextRole::Title,
            TextRole::Heading,
        ] {
            let size = role.logical_size();
            assert_eq!(scaled_text_size(size, 2.0), size * 2.0);
        }
        assert_eq!(scaled_text_size(TextRole::Clock.logical_size(), 2.0), 52.0);
        assert_eq!(scaled_text_size(13.0, 1.0), 13.0);
    }

    #[test]
    fn word_wrap_line_clamp_ellipsis_and_tabular_digits() {
        let engine = TextEngine::from_font(SoftwareFont::from_bytes(test_ttf_with_tnum()).unwrap());

        // Word wrap + line clamp + ellipsis.
        let wrapped = engine.layout_text(
            "ab w ab w ab",
            TextStyle {
                max_lines: Some(2),
                ..TextStyle::body()
                    .with_size(20.0)
                    .with_wrap(TextWrap::Word)
                    .with_ellipsis(true)
            },
            Some(55.0),
            Scale::ONE,
        );
        assert_eq!(wrapped.lines.len(), 2);
        assert!(wrapped.truncated);
        assert!(wrapped.lines[1].ellipsized);
        assert!(wrapped.width_px <= 55);

        // Hard newline splitting.
        let multi =
            engine.layout_text("ab\nw", TextStyle::body().with_size(20.0), None, Scale::ONE);
        assert_eq!(multi.lines.len(), 2);

        // Long word fallback character wrap.
        let long = engine.layout_text(
            "ababab",
            TextStyle::body().with_size(20.0).with_wrap(TextWrap::Word),
            Some(25.0),
            Scale::ONE,
        );
        assert!(long.lines.len() >= 3);
        assert!(long.width_px <= 25);

        // Tabular figures give equal width for '0' and '1'.
        let t0 = engine.layout_text(
            "00",
            TextStyle::body().with_size(20.0).with_tabular(true),
            None,
            Scale::ONE,
        );
        let t1 = engine.layout_text(
            "11",
            TextStyle::body().with_size(20.0).with_tabular(true),
            None,
            Scale::ONE,
        );
        assert_eq!(t0.width_px, t1.width_px);

        let p0 = engine.layout_text(
            "00",
            TextStyle::body().with_size(20.0).with_tabular(false),
            None,
            Scale::ONE,
        );
        let p1 = engine.layout_text(
            "11",
            TextStyle::body().with_size(20.0).with_tabular(false),
            None,
            Scale::ONE,
        );
        assert_ne!(p0.width_px, p1.width_px);
    }

    #[test]
    fn wrap_keeps_inner_spaces_and_ellipsis_cuts_by_grapheme() {
        let engine = TextEngine::from_font(SoftwareFont::from_bytes(test_ttf_with_tnum()).unwrap());
        let wrap = |t: &str, w: i32| engine.wrap_paragraph(t, FontFace::Ui, 20, false, w);
        assert_eq!(wrap("ab  w", 400), ["ab  w"]);
        assert_eq!(wrap("ab   ab", 25), ["ab", "ab"]);
        assert_eq!(wrap("ab\tw ", 400), ["ab\tw"]);

        // The combining mark is never separated from its base.
        let cut = engine.ellipsize_line("aa\u{301}aaaa", FontFace::Ui, 20, false, 30);
        assert!(!cut.starts_with("aa…"), "{cut}");
        assert!(cut.ends_with('…'));
        assert_eq!(
            whitespace_words(" a  b ").collect::<Vec<_>>(),
            [(" ", "a"), ("  ", "b"), (" ", "")]
        );
    }

    #[test]
    fn a_layout_is_reused_only_at_widths_that_give_the_same_one() {
        let font = SoftwareFont::from_bytes(test_ttf_with_tnum()).unwrap();
        let engine = TextEngine::from_font(font);
        let styles = [
            TextStyle::body(),
            TextStyle {
                ellipsis: true,
                ..TextStyle::body()
            },
            TextStyle {
                wrap: TextWrap::Word,
                max_lines: Some(2),
                ellipsis: true,
                ..TextStyle::body()
            },
        ];
        let widths: Vec<Option<f32>> = (1..120)
            .map(|w| Some(w as f32))
            .chain([None, Some(f32::INFINITY)])
            .collect();
        let key = |style: TextStyle, width: Option<f32>| {
            let px = width.map(|w| if w.is_finite() { w as i32 } else { i32::MAX });
            (style.cache_key_bits(), 120, px)
        };
        let mut reused = 0;
        for style in styles {
            for text in ["ab wa bb", "a", "", "wwwwwwwwwwww ab", "ab\nba wb ab"] {
                for &from in &widths {
                    let cached = crate::tree::CachedText {
                        text: text.to_owned(),
                        key: key(style, from),
                        layout: engine.layout_text(text, style, from, Scale::ONE),
                    };
                    for &to in &widths {
                        if cached.fits(key(style, to)) {
                            reused += usize::from(from != to);
                            let fresh = engine.layout_text(text, style, to, Scale::ONE);
                            assert_eq!(cached.layout, fresh, "{text:?} {from:?} {to:?}");
                        }
                    }
                }
            }
        }
        assert!(reused > 1000);
    }
}
