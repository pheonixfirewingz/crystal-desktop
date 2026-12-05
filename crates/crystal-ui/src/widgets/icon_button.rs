//! `IconButton` widget: square icon-only button matching `.icon-btn` in the
//! web demo (`34×34` desktop, `44×44` compact).

use crate::event::Breakpoint;
use crate::geom::{Constraints, Radii, Rect, Scale, Size};
use crate::icon::{IconCache, IconName};
use crate::theme::{Theme, blend_over, with_alpha_factor};
use crate::tree::WidgetState;
use crate::widgets::{Interaction, LeafDiff};
use crystal_renderer::Canvas;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IconButtonVariant {
    #[default]
    Ghost,
    Surface,
    Accent,
}

/// Square button displaying a single centered Font Awesome icon.
#[derive(Clone, Debug)]
pub struct IconButton<Msg> {
    pub icon: IconName,
    pub label: String,
    pub size: Option<f32>,
    pub icon_size: Option<f32>,
    pub variant: IconButtonVariant,
    pub active: bool,
    pub disabled: bool,
    pub on_click: Option<Msg>,
    pub on_long_press: Option<Msg>,
}

impl<Msg> IconButton<Msg> {
    pub fn new(icon: IconName, accessible_label: impl Into<String>) -> Self {
        Self {
            icon,
            label: accessible_label.into(),
            size: None,
            icon_size: None,
            variant: IconButtonVariant::Ghost,
            active: false,
            disabled: false,
            on_click: None,
            on_long_press: None,
        }
    }

    pub fn with_size(mut self, size: f32) -> Self {
        self.size = Some(size.max(16.0));
        self
    }

    pub fn with_icon_size(mut self, icon_size: f32) -> Self {
        self.icon_size = Some(icon_size.max(8.0));
        self
    }

    pub fn with_variant(mut self, variant: IconButtonVariant) -> Self {
        self.variant = variant;
        self
    }

    pub fn surface(mut self) -> Self {
        self.variant = IconButtonVariant::Surface;
        self
    }

    pub fn accent(mut self) -> Self {
        self.variant = IconButtonVariant::Accent;
        self
    }

    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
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

    pub fn on_long_press(mut self, msg: Msg) -> Self {
        self.on_long_press = Some(msg);
        self
    }

    fn metrics(&self, breakpoint: Breakpoint) -> (f32, f32, f32) {
        if breakpoint.is_compact() {
            (
                self.size.unwrap_or(44.0),
                self.icon_size.unwrap_or(18.0),
                12.0,
            )
        } else {
            (
                self.size.unwrap_or(34.0),
                self.icon_size.unwrap_or(15.0),
                10.0,
            )
        }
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
            double_click: None,
            long_press: self.on_long_press.clone(),
            ..Interaction::default()
        }
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if self.size != other.size || self.icon_size != other.icon_size {
            LeafDiff::Layout
        } else if self.icon != other.icon
            || self.variant != other.variant
            || self.active != other.active
            || self.disabled != other.disabled
        {
            LeafDiff::PaintOnly
        } else {
            LeafDiff::None
        }
    }

    pub(crate) fn measure(&self, constraints: Constraints, breakpoint: Breakpoint) -> Size {
        let (box_dim, _, _) = self.metrics(breakpoint);
        constraints.constrain(Size::new(box_dim, box_dim))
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
        icons: &mut IconCache,
    ) {
        if rect.is_empty() {
            return;
        }
        let (_, icon_size, radius) = self.metrics(breakpoint);
        let radii = Radii::uniform(radius);
        let rect_px = scale.to_physical_rect(rect);
        let radii_px = radii.to_physical(scale);
        let tokens = theme.tokens();
        let opacity = if self.disabled { 0.40 } else { 1.0 };

        let (bg, border, fg) = match self.variant {
            IconButtonVariant::Ghost => {
                let fill = if self.disabled {
                    None
                } else if state.pressed || self.active {
                    Some(tokens.press)
                } else if state.hovered {
                    Some(tokens.hover)
                } else {
                    None
                };
                let fg = if state.hovered || state.pressed || self.active {
                    tokens.text
                } else {
                    tokens.text_2
                };
                (fill, None, fg)
            }
            IconButtonVariant::Surface => {
                let base = tokens.window_panel;
                let fill = if self.disabled {
                    base
                } else if state.pressed || self.active {
                    blend_over(tokens.press, base)
                } else if state.hovered {
                    blend_over(tokens.hover, base)
                } else {
                    base
                };
                (Some(fill), Some(tokens.edge), tokens.text)
            }
            IconButtonVariant::Accent => {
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

        let icon_px = scale.to_physical_u32(icon_size).clamp(1, 256) as u16;
        let ix = rect_px.x + ((rect_px.width as i32 - i32::from(icon_px)) / 2);
        let iy = rect_px.y + ((rect_px.height as i32 - i32::from(icon_px)) / 2);
        icons.draw(
            canvas,
            ix,
            iy,
            self.icon,
            icon_px,
            with_alpha_factor(fg, opacity),
        );

        if state.focus_visible && !self.disabled {
            crate::event::draw_focus_ring(canvas, rect, radii, scale, tokens);
        }
    }
}
