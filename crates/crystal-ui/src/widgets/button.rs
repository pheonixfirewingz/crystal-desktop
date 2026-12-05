//! `Button` widget: standard, primary (accent), ghost, and danger push buttons.

use crate::event::Breakpoint;
use crate::geom::{Constraints, Insets, Radii, Rect, Scale, Size};
use crate::icon::{IconCache, IconName};
use crate::text::{TextEngine, TextStyle};
use crate::theme::{ColorToken, Theme, blend_over, with_alpha_factor};
use crate::tree::{CachedText, WidgetState};
use crate::widgets::{Interaction, LeafDiff, get_or_layout_text, paint_icon_and_label};
use crystal_renderer::Canvas;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ButtonVariant {
    #[default]
    Standard,
    Primary,
    Ghost,
    Danger,
}

/// Interactive button with optional leading Font Awesome icon, hover/press
/// feedback, disabled state, and 2px accent keyboard focus ring.
#[derive(Clone, Debug)]
pub struct Button<Msg> {
    pub label: String,
    pub icon: Option<IconName>,
    pub variant: ButtonVariant,
    pub disabled: bool,
    pub on_click: Option<Msg>,
    pub on_double_click: Option<Msg>,
    pub on_long_press: Option<Msg>,
}

impl<Msg> Button<Msg> {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            icon: None,
            variant: ButtonVariant::Standard,
            disabled: false,
            on_click: None,
            on_double_click: None,
            on_long_press: None,
        }
    }

    pub fn with_icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn with_variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn primary(mut self) -> Self {
        self.variant = ButtonVariant::Primary;
        self
    }

    pub fn ghost(mut self) -> Self {
        self.variant = ButtonVariant::Ghost;
        self
    }

    pub fn danger(mut self) -> Self {
        self.variant = ButtonVariant::Danger;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn on_click(mut self, msg: Msg) -> Self {
        self.on_click = Some(msg);
        self
    }

    pub fn on_double_click(mut self, msg: Msg) -> Self {
        self.on_double_click = Some(msg);
        self
    }

    pub fn on_long_press(mut self, msg: Msg) -> Self {
        self.on_long_press = Some(msg);
        self
    }

    fn metrics(breakpoint: Breakpoint) -> (f32, Insets, f32, f32, f32, f32) {
        if breakpoint.is_compact() {
            // min_height, padding, radius, font_size, icon_size, gap
            (44.0, Insets::xy(18.0, 10.0), 12.0, 14.0, 16.0, 8.0)
        } else {
            (32.0, Insets::xy(14.0, 6.0), 10.0, 13.0, 14.0, 8.0)
        }
    }

    fn text_style(breakpoint: Breakpoint, theme: &Theme) -> TextStyle {
        let (_, _, _, base_size, _, _) = Self::metrics(breakpoint);
        let size = (base_size * theme.text_scale()).max(10.0);
        TextStyle::label()
            .with_size(size)
            .with_weight(if theme.bold_text() {
                crate::text::FontWeight::Bold
            } else {
                crate::text::FontWeight::Medium
            })
    }

    pub(crate) fn interaction(&self) -> Interaction<Msg>
    where
        Msg: Clone,
    {
        if self.disabled {
            return Interaction::default();
        }
        Interaction {
            click: self.on_click.clone(),
            double_click: self.on_double_click.clone(),
            long_press: self.on_long_press.clone(),
            ..Interaction::default()
        }
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if self.label != other.label || self.icon.is_some() != other.icon.is_some() {
            LeafDiff::Layout
        } else if self.icon != other.icon
            || self.variant != other.variant
            || self.disabled != other.disabled
        {
            LeafDiff::PaintOnly
        } else {
            LeafDiff::None
        }
    }

    pub(crate) fn measure(
        &self,
        constraints: Constraints,
        scale: Scale,
        breakpoint: Breakpoint,
        engine: &TextEngine,
        theme: &Theme,
        cached_text: &mut Option<CachedText>,
    ) -> Size {
        let (min_h, pad, _, _, icon_size, gap) = Self::metrics(breakpoint);
        let style = Self::text_style(breakpoint, theme);
        let icon_extra = if self.icon.is_some() {
            icon_size + gap
        } else {
            0.0
        };
        let max_text_w = constraints
            .max
            .width
            .is_finite()
            .then_some((constraints.max.width - pad.horizontal() - icon_extra).max(0.0));
        let layout = get_or_layout_text(cached_text, &self.label, style, max_text_w, scale, engine);
        let text_size = layout.logical_size();
        let w = pad.horizontal() + icon_extra + text_size.width;
        let h = (pad.vertical()
            + text_size
                .height
                .max(if self.icon.is_some() { icon_size } else { 0.0 }))
        .max(min_h);
        constraints.constrain(Size::new(w, h))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "widget paint borrows disjoint canvas, theme, text, icon, and node state"
    )]
    pub(crate) fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        breakpoint: Breakpoint,
        state: &WidgetState,
        theme: &Theme,
        engine: &mut TextEngine,
        icons: &mut IconCache,
        cached_text: &mut Option<CachedText>,
    ) {
        if rect.is_empty() {
            return;
        }
        let (_, pad, radius, _, icon_size, gap) = Self::metrics(breakpoint);
        let radii = Radii::uniform(radius);
        let rect_px = scale.to_physical_rect(rect);
        let radii_px = radii.to_physical(scale);
        let tokens = theme.tokens();
        let opacity = if self.disabled { 0.40 } else { 1.0 };

        let (bg, border, fg) = match self.variant {
            ButtonVariant::Standard => {
                let base = theme.color(ColorToken::Window);
                let fill = if self.disabled {
                    base
                } else if state.pressed {
                    blend_over(tokens.press, base)
                } else if state.hovered {
                    blend_over(tokens.hover, base)
                } else {
                    base
                };
                (Some(fill), Some(tokens.edge), tokens.text)
            }
            ButtonVariant::Primary => {
                let base = tokens.accent;
                let fill = if self.disabled {
                    base
                } else if state.pressed {
                    blend_over(tokens.press, base)
                } else if state.hovered {
                    blend_over(tokens.hover, base)
                } else {
                    base
                };
                (Some(fill), None, tokens.on_accent)
            }
            ButtonVariant::Ghost => {
                let fill = if self.disabled {
                    None
                } else if state.pressed {
                    Some(tokens.press)
                } else if state.hovered {
                    Some(tokens.hover)
                } else {
                    None
                };
                (fill, None, tokens.text)
            }
            ButtonVariant::Danger => {
                let fill = if self.disabled {
                    None
                } else if state.pressed {
                    Some(tokens.press)
                } else if state.hovered {
                    Some(tokens.hover)
                } else {
                    None
                };
                (fill, Some(tokens.edge), tokens.error)
            }
        };

        if let Some(fill) = bg {
            canvas.rounded_fill_corners(rect_px, radii_px, with_alpha_factor(fill, opacity));
        }
        if let Some(edge) = border {
            canvas.inner_stroke(
                rect_px,
                radii_px,
                crystal_renderer::InnerStroke::Full,
                with_alpha_factor(edge, opacity),
            );
        }

        let fg = with_alpha_factor(fg, opacity);
        let inner = rect.inset(pad);
        let style = Self::text_style(breakpoint, theme);
        paint_icon_and_label(
            canvas,
            inner,
            rect_px,
            scale,
            self.icon,
            icon_size,
            gap,
            &self.label,
            style,
            fg,
            engine,
            icons,
            cached_text,
        );

        if state.focus_visible && !self.disabled {
            crate::event::draw_focus_ring(canvas, rect, radii, scale, tokens);
        }
    }
}
