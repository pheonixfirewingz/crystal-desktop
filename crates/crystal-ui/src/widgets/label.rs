//! `Label` widget: single or wrapped adaptive text with optional wallpaper halo.

use crate::geom::{Constraints, Rect, Scale, Size};
use crate::text::{TextAlign, TextEngine, TextStyle, TextWrap};
use crate::theme::{ColorToken, Theme};
use crate::tree::CachedText;
use crate::widgets::{LeafDiff, get_or_layout_text};
use crystal_renderer::Canvas;

/// Text label widget rendered via [`TextEngine`] using an adaptive [`ColorToken`].
#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub text: String,
    pub style: TextStyle,
    pub color: ColorToken,
    pub halo: bool,
    pub dimmed: bool,
}

impl Label {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            style: TextStyle::body(),
            color: ColorToken::Text,
            halo: false,
            dimmed: false,
        }
    }

    pub fn with_style(mut self, style: TextStyle) -> Self {
        self.style = style;
        self
    }

    pub fn with_color(mut self, color: ColorToken) -> Self {
        self.color = color;
        self
    }

    pub fn secondary(mut self) -> Self {
        self.color = ColorToken::Text2;
        self
    }

    pub fn muted(mut self) -> Self {
        self.color = ColorToken::Text3;
        self
    }

    pub fn accent(mut self) -> Self {
        self.color = ColorToken::Accent;
        self
    }

    pub fn on_accent(mut self) -> Self {
        self.color = ColorToken::OnAccent;
        self
    }

    pub fn tabular(mut self, tabular: bool) -> Self {
        self.style.tabular = tabular;
        self
    }

    pub fn wrap(mut self, max_lines: Option<usize>) -> Self {
        self.style.wrap = TextWrap::Word;
        self.style.max_lines = max_lines;
        self
    }

    pub fn ellipsis(mut self, enabled: bool) -> Self {
        self.style.ellipsis = enabled;
        self
    }

    pub fn align(mut self, align: TextAlign) -> Self {
        self.style.align = align;
        self
    }

    pub fn with_halo(mut self, halo: bool) -> Self {
        self.halo = halo;
        self
    }

    pub fn dimmed(mut self, dimmed: bool) -> Self {
        self.dimmed = dimmed;
        self
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if self.text != other.text || self.style != other.style {
            LeafDiff::Layout
        } else if self.color != other.color
            || self.halo != other.halo
            || self.dimmed != other.dimmed
        {
            LeafDiff::PaintOnly
        } else {
            LeafDiff::None
        }
    }

    fn effective_style(&self, theme: &Theme) -> TextStyle {
        let mut style = self.style;
        style.size = crate::text::scaled_text_size(style.size, theme.text_scale()).max(8.0);
        if theme.bold_text() && style.weight == crate::text::FontWeight::Regular {
            style.weight = crate::text::FontWeight::Semibold;
        }
        style
    }

    pub(crate) fn measure(
        &self,
        constraints: Constraints,
        scale: Scale,
        engine: &TextEngine,
        theme: &Theme,
        cached_text: &mut Option<CachedText>,
    ) -> Size {
        let style = self.effective_style(theme);
        let max_w = constraints
            .max
            .width
            .is_finite()
            .then_some(constraints.max.width);
        let layout = get_or_layout_text(cached_text, &self.text, style, max_w, scale, engine);
        constraints.constrain(layout.logical_size())
    }

    pub(crate) fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        theme: &Theme,
        engine: &mut TextEngine,
        cached_text: &mut Option<CachedText>,
    ) {
        if rect.is_empty() {
            return;
        }
        let style = self.effective_style(theme);
        let max_w = Some(rect.width.max(0.0));
        let layout = get_or_layout_text(cached_text, &self.text, style, max_w, scale, engine);
        let rect_px = scale.to_physical_rect(rect);
        let clip_bounds = if self.halo {
            crystal_renderer::Rect {
                x: rect_px.x.saturating_sub(1),
                y: rect_px.y.saturating_sub(1),
                width: rect_px.width.saturating_add(2),
                height: rect_px.height.saturating_add(2),
            }
        } else {
            rect_px
        };
        let prev_clip = canvas.clip();
        let Some(text_clip) = prev_clip.intersect(clip_bounds) else {
            return;
        };
        canvas.set_clip(text_clip);
        let alpha = if self.dimmed { 0.5 } else { 1.0 };
        let color = |token| crate::theme::with_alpha_factor(theme.color(token), alpha);
        if self.halo {
            let halo = color(ColorToken::Halo);
            for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                let shifted = crystal_renderer::Rect {
                    x: rect_px.x + dx,
                    y: rect_px.y + dy,
                    width: rect_px.width,
                    height: rect_px.height,
                };
                engine.draw_layout(canvas, shifted, layout, style.align, halo);
            }
        }
        let fg = color(self.color);
        engine.draw_layout(canvas, rect_px, layout, style.align, fg);
        canvas.set_clip(prev_clip);
    }
}
