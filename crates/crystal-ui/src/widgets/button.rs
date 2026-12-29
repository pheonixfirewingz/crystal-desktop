//! `Button` widget: standard, primary (accent), ghost, and danger push buttons.

use crate::event::Breakpoint;
use crate::geom::{Constraints, Insets, Radii, Rect, Scale, Size};
use crate::icon::{IconCache, IconName};
use crate::text::TextEngine;
use crate::theme::{ColorToken, Theme};
use crate::tree::{CachedText, WidgetState};
use crate::widgets::pressable::{self, LabelFace};
use crate::widgets::{Interaction, LeafDiff};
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
        // The font grows with the text size through the theme; the box,
        // padding, and icon grow with it so the button keeps its shape.
        let s = crate::text::control_scale();
        if breakpoint.is_compact() {
            // min_height, padding, radius, font_size, icon_size, gap
            (
                44.0 * s,
                Insets::xy(18.0 * s, 10.0 * s),
                12.0 * s,
                14.0,
                16.0 * s,
                8.0 * s,
            )
        } else {
            (
                32.0 * s,
                Insets::xy(14.0 * s, 6.0 * s),
                10.0 * s,
                13.0,
                14.0 * s,
                8.0 * s,
            )
        }
    }

    fn face(&self, breakpoint: Breakpoint, theme: &Theme) -> LabelFace<'_> {
        let (_, pad, _, font_size, icon_size, gap) = Self::metrics(breakpoint);
        LabelFace {
            label: &self.label,
            icon: self.icon,
            icon_size,
            gap,
            pad,
            style: pressable::label_style(font_size, theme),
        }
    }

    pub(crate) fn interaction(&self) -> Interaction<Msg>
    where
        Msg: Clone,
    {
        pressable::interaction(
            self.disabled,
            &self.on_click,
            &self.on_double_click,
            &self.on_long_press,
        )
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        pressable::label_diff(
            (&self.label, &other.label),
            (self.icon, other.icon),
            self.variant != other.variant || self.disabled != other.disabled,
        )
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
        let (min_h, ..) = Self::metrics(breakpoint);
        let face = self.face(breakpoint, theme);
        let (width, text) = pressable::measure_label(
            constraints,
            face.pad,
            face.icon_extra(),
            face.label,
            face.style,
            scale,
            engine,
            cached_text,
        );
        let icon_h = if self.icon.is_some() {
            face.icon_size
        } else {
            0.0
        };
        let height = (face.pad.vertical() + text.height.max(icon_h)).max(min_h);
        constraints.constrain(Size::new(width, height))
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
        let (_, _, radius, ..) = Self::metrics(breakpoint);
        let tokens = theme.tokens();
        let input = (state.pressed, state.hovered);
        let tinted = |base| Some(pressable::tinted(tokens, base, input, self.disabled));
        let ghost = pressable::ghost_fill(tokens, input, self.disabled);
        let colors = match self.variant {
            ButtonVariant::Standard => (
                tinted(theme.color(ColorToken::Window)),
                Some(tokens.edge),
                tokens.text,
            ),
            ButtonVariant::Primary => (tinted(tokens.accent), None, tokens.on_accent),
            ButtonVariant::Ghost => (ghost, None, tokens.text),
            ButtonVariant::Danger => (ghost, Some(tokens.edge), tokens.error),
        };
        self.face(breakpoint, theme).paint(
            canvas,
            rect,
            Radii::uniform(radius),
            scale,
            colors,
            state,
            self.disabled,
            theme,
            engine,
            icons,
            cached_text,
        );
    }
}
