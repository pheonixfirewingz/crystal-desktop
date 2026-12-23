//! Text layout engine built on `crystal-renderer`: word wrapping, explicit
//! line breaks, line clamping, ellipsis, alignment, and OpenType `tnum`
//! tabular figures.

use crate::geom::{Scale, Size};
use crystal_renderer::{Canvas, FontFace, Rect, SoftwareFont, TextRun};
use std::io;

/// Typographic hierarchy tokens from `plan/ui_design_spec.md`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TextRole {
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
            Self::Caption => 11.0,
            Self::Note => 11.5,
            Self::Small => 12.0,
            Self::Body => 13.0,
            Self::Label => 13.0,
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
            Self::Label | Self::Title => FontWeight::Semibold,
            Self::Heading => FontWeight::Bold,
            Self::Clock => FontWeight::Light,
        }
    }
}

/// Logical font weights from `plan/ui_design_spec.md`.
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
        let mut lines = Vec::new();
        let mut current = String::new();
        for word in paragraph.split_whitespace() {
            if current.is_empty() {
                if self.measure_line(word, face, pixel_size, tabular) <= max_w {
                    current.push_str(word);
                } else {
                    let parts = self.break_long_word(word, face, pixel_size, tabular, max_w);
                    if let Some((last, head)) = parts.split_last() {
                        lines.extend(head.iter().cloned());
                        current = last.clone();
                    }
                }
            } else {
                let candidate = format!("{current} {word}");
                if self.measure_line(&candidate, face, pixel_size, tabular) <= max_w {
                    current = candidate;
                } else {
                    lines.push(std::mem::take(&mut current));
                    if self.measure_line(word, face, pixel_size, tabular) <= max_w {
                        current.push_str(word);
                    } else {
                        let parts = self.break_long_word(word, face, pixel_size, tabular, max_w);
                        if let Some((last, head)) = parts.split_last() {
                            lines.extend(head.iter().cloned());
                            current = last.clone();
                        }
                    }
                }
            }
        }
        if !current.is_empty() || lines.is_empty() {
            lines.push(current);
        }
        lines
    }

    fn break_long_word(
        &self,
        word: &str,
        face: FontFace,
        pixel_size: u16,
        tabular: bool,
        max_w: i32,
    ) -> Vec<String> {
        let mut parts = Vec::new();
        let mut chunk = String::new();
        for ch in word.chars() {
            chunk.push(ch);
            if chunk.chars().count() > 1
                && self.measure_line(&chunk, face, pixel_size, tabular) > max_w
            {
                chunk.pop();
                parts.push(std::mem::take(&mut chunk));
                chunk.push(ch);
            }
        }
        if !chunk.is_empty() {
            parts.push(chunk);
        }
        parts
    }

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
        let mut shortened = line.trim_end().to_owned();
        loop {
            let candidate = if shortened.is_empty() {
                "…".to_owned()
            } else {
                format!("{shortened}…")
            };
            if self.measure_line(&candidate, face, pixel_size, tabular) <= max_w {
                return candidate;
            }
            if shortened.is_empty() {
                return String::new();
            }
            shortened.pop();
            while shortened.ends_with(char::is_whitespace) {
                shortened.pop();
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ttf_with_tnum() -> Vec<u8> {
        fn u16_be(out: &mut Vec<u8>, v: u16) {
            out.extend_from_slice(&v.to_be_bytes());
        }
        fn i16_be(out: &mut Vec<u8>, v: i16) {
            out.extend_from_slice(&v.to_be_bytes());
        }
        fn u32_be(out: &mut Vec<u8>, v: u32) {
            out.extend_from_slice(&v.to_be_bytes());
        }

        // Codepoints: ' ' (0x20 -> 1), '0' (0x30 -> 2), '1' (0x31 -> 3),
        // 'a' (0x61 -> 4), 'b' (0x62 -> 5), 'w' (0x77 -> 6), '…' (0x2026 -> 7),
        // tabular '0' -> 8, tabular '1' -> 9.
        let mut cmap = Vec::new();
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 1);
        u16_be(&mut cmap, 3);
        u16_be(&mut cmap, 1);
        u32_be(&mut cmap, 12);
        let codes: [(u16, u16); 8] = [
            (0x0020, 1),
            (0x0030, 2),
            (0x0031, 3),
            (0x0061, 4),
            (0x0062, 5),
            (0x0077, 6),
            (0x2026, 7),
            (0xFFFF, 0),
        ];
        let seg_count = codes.len() as u16;
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 16 + seg_count * 8);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, seg_count * 2);
        u16_be(&mut cmap, 16);
        u16_be(&mut cmap, 3);
        u16_be(&mut cmap, seg_count * 2 - 16);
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
        u16_be(&mut hhea, 900);
        i16_be(&mut hhea, 0);
        i16_be(&mut hhea, 0);
        i16_be(&mut hhea, 900);
        i16_be(&mut hhea, 1);
        i16_be(&mut hhea, 0);
        i16_be(&mut hhea, 0);
        hhea.extend_from_slice(&[0; 8]);
        i16_be(&mut hhea, 0);
        u16_be(&mut hhea, 10);

        let mut hmtx = Vec::new();
        // 0:.notdef(500), 1:' '(300), 2:'0'(650), 3:'1'(350), 4:'a'(500), 5:'b'(500),
        // 6:'w'(800), 7:'…'(800), 8:tnum0(550), 9:tnum1(550)
        for adv in [500u16, 300, 650, 350, 500, 500, 800, 800, 550, 550] {
            u16_be(&mut hmtx, adv);
            i16_be(&mut hmtx, 0);
        }

        let mut maxp = Vec::new();
        u32_be(&mut maxp, 0x0001_0000);
        u16_be(&mut maxp, 10);
        maxp.resize(32, 0);

        let loca = vec![0u8; 11 * 4];
        let glyf = vec![0u8; 4];

        let mut gsub = Vec::new();
        u16_be(&mut gsub, 1);
        u16_be(&mut gsub, 0);
        u16_be(&mut gsub, 10);
        u16_be(&mut gsub, 30);
        u16_be(&mut gsub, 44);
        u16_be(&mut gsub, 1);
        gsub.extend_from_slice(b"DFLT");
        u16_be(&mut gsub, 8);
        u16_be(&mut gsub, 4);
        u16_be(&mut gsub, 0);
        u16_be(&mut gsub, 0);
        u16_be(&mut gsub, 0xFFFF);
        u16_be(&mut gsub, 1);
        u16_be(&mut gsub, 0);
        u16_be(&mut gsub, 1);
        gsub.extend_from_slice(b"tnum");
        u16_be(&mut gsub, 8);
        u16_be(&mut gsub, 0);
        u16_be(&mut gsub, 1);
        u16_be(&mut gsub, 0);
        u16_be(&mut gsub, 1);
        u16_be(&mut gsub, 4);
        u16_be(&mut gsub, 1);
        u16_be(&mut gsub, 0);
        u16_be(&mut gsub, 1);
        u16_be(&mut gsub, 8);
        u16_be(&mut gsub, 2);
        u16_be(&mut gsub, 10);
        u16_be(&mut gsub, 2);
        u16_be(&mut gsub, 8);
        u16_be(&mut gsub, 9);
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
        sfnt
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
}
