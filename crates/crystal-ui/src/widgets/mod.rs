//! Basic `crystal-ui` widgets (`Label`, `Icon`, `Button`, `IconButton`,
//! `Chip`, `Divider`).
//!
//! Additional widget families (`Group`, `Switch`, `Slider`, `TextArea`,
//! `ContextMenu`, etc.) are added here as downstream apps need them.

pub mod button;
pub mod chip;
pub mod divider;
pub mod icon;
pub mod icon_button;
pub mod label;

pub use button::{Button, ButtonVariant};
pub use chip::Chip;
pub use divider::Divider;
pub use icon::Icon;
pub use icon_button::{IconButton, IconButtonVariant};
pub use label::Label;

use crate::event::Breakpoint;
use crate::geom::{Constraints, Rect, Scale, Size};
use crate::icon::IconCache;
use crate::text::{TextEngine, TextLayout};
use crate::theme::Theme;
use crate::tree::{CachedText, WidgetState};
use crystal_renderer::Canvas;

/// Result of diffing a leaf widget's new props against its retained state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeafDiff {
    None,
    PaintOnly,
    Layout,
}

/// Interactive metadata for a leaf widget.
#[derive(Clone, Copy, Debug)]
pub(crate) struct InteractionProps<Msg> {
    pub click: Option<Msg>,
    pub double_click: Option<Msg>,
    pub long_press: Option<Msg>,
}

impl<Msg> Default for InteractionProps<Msg> {
    fn default() -> Self {
        Self {
            click: None,
            double_click: None,
            long_press: None,
        }
    }
}

/// Enumeration of basic leaf widget kinds stored inside [`crate::tree::Node`].
#[derive(Clone, Debug)]
pub enum LeafWidget<Msg> {
    Label(Label),
    Icon(Icon),
    Button(Button<Msg>),
    IconButton(IconButton<Msg>),
    Chip(Chip<Msg>),
    Divider(Divider),
}

impl<Msg> LeafWidget<Msg> {
    pub(crate) fn kind_tag(&self) -> u64 {
        match self {
            Self::Label(_) => 101,
            Self::Icon(_) => 102,
            Self::Button(_) => 103,
            Self::IconButton(_) => 104,
            Self::Chip(_) => 105,
            Self::Divider(_) => 106,
        }
    }

    pub(crate) fn diff(&self, other: &Self) -> Option<LeafDiff> {
        match (self, other) {
            (Self::Label(a), Self::Label(b)) => Some(a.diff(b)),
            (Self::Icon(a), Self::Icon(b)) => Some(a.diff(b)),
            (Self::Button(a), Self::Button(b)) => Some(a.diff(b)),
            (Self::IconButton(a), Self::IconButton(b)) => Some(a.diff(b)),
            (Self::Chip(a), Self::Chip(b)) => Some(a.diff(b)),
            (Self::Divider(a), Self::Divider(b)) => Some(a.diff(b)),
            _ => None,
        }
    }

    pub(crate) fn is_interactive(&self) -> bool {
        match self {
            Self::Label(_) | Self::Icon(_) | Self::Divider(_) => false,
            Self::Button(b) => !b.disabled,
            Self::IconButton(b) => !b.disabled,
            Self::Chip(c) => !c.disabled,
        }
    }

    pub(crate) fn interaction(&self) -> InteractionProps<Msg>
    where
        Msg: Clone,
    {
        match self {
            Self::Label(_) | Self::Icon(_) | Self::Divider(_) => InteractionProps::default(),
            Self::Button(b) => b.interaction(),
            Self::IconButton(b) => b.interaction(),
            Self::Chip(c) => c.interaction(),
        }
    }

    pub(crate) fn measure(
        &self,
        constraints: Constraints,
        scale: Scale,
        breakpoint: Breakpoint,
        text: &TextEngine,
        theme: &Theme,
        cached_text: &mut Option<CachedText>,
    ) -> Size {
        match self {
            Self::Label(l) => l.measure(constraints, scale, text, theme, cached_text),
            Self::Icon(i) => i.measure(constraints),
            Self::Button(b) => b.measure(constraints, scale, breakpoint, text, theme, cached_text),
            Self::IconButton(b) => b.measure(constraints, breakpoint),
            Self::Chip(c) => c.measure(constraints, scale, breakpoint, text, theme, cached_text),
            Self::Divider(d) => d.measure(constraints),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        breakpoint: Breakpoint,
        state: &WidgetState,
        theme: &Theme,
        text: &mut TextEngine,
        icons: &mut IconCache,
        cached_text: &mut Option<CachedText>,
    ) {
        match self {
            Self::Label(l) => l.paint(canvas, rect, scale, theme, text, cached_text),
            Self::Icon(i) => i.paint(canvas, rect, scale, theme, icons),
            Self::Button(b) => b.paint(
                canvas,
                rect,
                scale,
                breakpoint,
                state,
                theme,
                text,
                icons,
                cached_text,
            ),
            Self::IconButton(b) => b.paint(canvas, rect, scale, breakpoint, state, theme, icons),
            Self::Chip(c) => c.paint(
                canvas,
                rect,
                scale,
                breakpoint,
                state,
                theme,
                text,
                icons,
                cached_text,
            ),
            Self::Divider(d) => d.paint(canvas, rect, scale, theme),
        }
    }
}

pub(crate) fn get_or_layout_text<'a>(
    cached: &'a mut Option<CachedText>,
    content: &str,
    style: crate::text::TextStyle,
    max_width_logical: Option<f32>,
    scale: Scale,
    engine: &TextEngine,
) -> &'a TextLayout {
    let max_w_key = max_width_logical.map(|w| {
        if w.is_finite() {
            scale.to_physical_i32(w)
        } else {
            i32::MAX
        }
    });
    let key = (style.cache_key_bits(), scale.quarters(), max_w_key);
    let matches = cached
        .as_ref()
        .is_some_and(|c| c.text == content && c.key == key);
    if !matches {
        let layout = engine.layout_text(content, style, max_width_logical, scale);
        *cached = Some(CachedText {
            text: content.to_owned(),
            key,
            layout,
        });
    }
    &cached.as_ref().unwrap().layout
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_icon_and_label(
    canvas: &mut Canvas<'_>,
    inner: Rect,
    rect_px: crystal_renderer::Rect,
    scale: Scale,
    icon: Option<crate::icon::IconName>,
    icon_size: f32,
    gap: f32,
    label: &str,
    style: crate::text::TextStyle,
    fg: u32,
    engine: &mut TextEngine,
    icons: &mut IconCache,
    cached_text: &mut Option<CachedText>,
) {
    let icon_extra = if icon.is_some() { icon_size + gap } else { 0.0 };
    let avail_text_w = (inner.width - icon_extra).max(0.0);
    let layout = get_or_layout_text(cached_text, label, style, Some(avail_text_w), scale, engine);
    let content_w = icon_extra + layout.logical_size().width;
    let start_x = inner.x + ((inner.width - content_w) * 0.5).max(0.0);

    let mut text_x = start_x;
    if let Some(icon_name) = icon {
        let icon_px = scale.to_physical_u32(icon_size).clamp(1, 256) as u16;
        let ix = scale.to_physical_i32(start_x);
        let iy = rect_px.y + ((rect_px.height as i32 - i32::from(icon_px)) / 2);
        icons.draw(canvas, ix, iy, icon_name, icon_px, fg);
        text_x += icon_extra;
    }

    let text_rect = Rect::new(text_x, inner.y, avail_text_w, inner.height);
    let text_rect_px = scale.to_physical_rect(text_rect);
    engine.draw_layout(
        canvas,
        text_rect_px,
        layout,
        crate::text::TextAlign::Start,
        fg,
    );
}
