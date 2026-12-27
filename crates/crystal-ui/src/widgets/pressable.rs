//! What [`Button`](super::Button), [`Chip`](super::Chip), and
//! [`IconButton`](super::IconButton) share: their click handling, label
//! text, hover and press tints, surface paint, and focus ring.

use crate::geom::{Constraints, Insets, Radii, Rect, Scale, Size};
use crate::icon::{IconCache, IconName};
use crate::text::{FontWeight, TextEngine, TextStyle};
use crate::theme::{Theme, Tokens, blend_over, with_alpha_factor};
use crate::tree::{CachedText, WidgetState};
use crate::widgets::{Interaction, LeafDiff, get_or_layout_text, paint_icon_and_label};
use crystal_renderer::Canvas;

/// How opaque a pressable draws: 40% when disabled.
pub(super) fn opacity(disabled: bool) -> f32 {
    if disabled { 0.40 } else { 1.0 }
}

/// The messages a pressable sends; none while disabled.
pub(super) fn interaction<Msg: Clone>(
    disabled: bool,
    click: &Option<Msg>,
    double_click: &Option<Msg>,
    long_press: &Option<Msg>,
) -> Interaction<Msg> {
    if disabled {
        return Interaction::default();
    }
    Interaction {
        click: click.clone(),
        double_click: double_click.clone(),
        long_press: long_press.clone(),
        ..Interaction::default()
    }
}

/// How a labelled pressable changed: its label or whether it has an icon
/// moves the layout; the icon itself or `paint_changed` repaints it.
pub(super) fn label_diff(
    (label, other_label): (&str, &str),
    (icon, other_icon): (Option<IconName>, Option<IconName>),
    paint_changed: bool,
) -> LeafDiff {
    if label != other_label || icon.is_some() != other_icon.is_some() {
        LeafDiff::Layout
    } else if icon != other_icon || paint_changed {
        LeafDiff::PaintOnly
    } else {
        LeafDiff::None
    }
}

/// Label text: `base_size` scaled by the text size (at least 10px), medium,
/// or bold with bold text on.
pub(super) fn label_style(base_size: f32, theme: &Theme) -> TextStyle {
    let size = (base_size * theme.text_scale()).max(10.0);
    TextStyle::label()
        .with_size(size)
        .with_weight(if theme.bold_text() {
            FontWeight::Bold
        } else {
            FontWeight::Medium
        })
}

/// `base` with the press or hover overlay over it; `base` alone at rest or
/// when disabled.
pub(super) fn tinted(
    tokens: &Tokens,
    base: u32,
    (pressed, hovered): (bool, bool),
    disabled: bool,
) -> u32 {
    if disabled {
        base
    } else if pressed {
        blend_over(tokens.press, base)
    } else if hovered {
        blend_over(tokens.hover, base)
    } else {
        base
    }
}

/// The fill of a ghost surface: the press or hover overlay alone, nothing
/// at rest or when disabled.
pub(super) fn ghost_fill(
    tokens: &Tokens,
    (pressed, hovered): (bool, bool),
    disabled: bool,
) -> Option<u32> {
    if disabled {
        None
    } else if pressed {
        Some(tokens.press)
    } else if hovered {
        Some(tokens.hover)
    } else {
        None
    }
}

/// A labelled pressable's size: the padding, the icon and its gap, and the
/// label laid out in what is left. Returns the label's size as well.
#[expect(
    clippy::too_many_arguments,
    reason = "measuring borrows disjoint constraints, text engine, and text cache state"
)]
pub(super) fn measure_label(
    constraints: Constraints,
    pad: Insets,
    icon_extra: f32,
    label: &str,
    style: TextStyle,
    scale: Scale,
    engine: &TextEngine,
    cached_text: &mut Option<CachedText>,
) -> (f32, Size) {
    let max_text_w = constraints
        .max
        .width
        .is_finite()
        .then_some((constraints.max.width - pad.horizontal() - icon_extra).max(0.0));
    let layout = get_or_layout_text(cached_text, label, style, max_text_w, scale, engine);
    let text = layout.logical_size();
    (pad.horizontal() + icon_extra + text.width, text)
}

/// Fills and outlines the surface at `opacity`, returning its physical rect.
pub(super) fn paint_surface(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    radii: Radii,
    scale: Scale,
    (fill, border): (Option<u32>, Option<u32>),
    opacity: f32,
) -> crystal_renderer::Rect {
    let rect_px = scale.to_physical_rect(rect);
    let radii_px = radii.to_physical(scale);
    if let Some(fill) = fill {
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
    rect_px
}

/// The 2px accent focus ring, while keyboard focus shows and the widget is
/// enabled.
pub(super) fn paint_focus(
    canvas: &mut Canvas<'_>,
    rect: Rect,
    radii: Radii,
    scale: Scale,
    state: &WidgetState,
    disabled: bool,
    tokens: &Tokens,
) {
    if state.focus_visible && !disabled {
        crate::event::draw_focus_ring(canvas, rect, radii, scale, tokens);
    }
}

/// A labelled pressable's face: an optional leading icon and the label.
pub(super) struct LabelFace<'a> {
    pub label: &'a str,
    pub icon: Option<IconName>,
    pub icon_size: f32,
    pub gap: f32,
    pub pad: Insets,
    pub style: TextStyle,
}

impl LabelFace<'_> {
    pub fn icon_extra(&self) -> f32 {
        if self.icon.is_some() {
            self.icon_size + self.gap
        } else {
            0.0
        }
    }

    /// Paints the surface, the icon and label centred in `fg`, and the
    /// focus ring.
    #[expect(
        clippy::too_many_arguments,
        reason = "widget paint borrows disjoint canvas, theme, text, icon, and node state"
    )]
    pub fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        radii: Radii,
        scale: Scale,
        (fill, border, fg): (Option<u32>, Option<u32>, u32),
        state: &WidgetState,
        disabled: bool,
        theme: &Theme,
        engine: &mut TextEngine,
        icons: &mut IconCache,
        cached_text: &mut Option<CachedText>,
    ) {
        let opacity = opacity(disabled);
        let rect_px = paint_surface(canvas, rect, radii, scale, (fill, border), opacity);
        paint_icon_and_label(
            canvas,
            rect.inset(self.pad),
            rect_px,
            scale,
            self.icon,
            self.icon_size,
            self.gap,
            self.label,
            self.style,
            with_alpha_factor(fg, opacity),
            engine,
            icons,
            cached_text,
        );
        paint_focus(canvas, rect, radii, scale, state, disabled, theme.tokens());
    }
}
