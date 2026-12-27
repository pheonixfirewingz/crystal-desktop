//! `Chip` widget: pill-shaped selectable tag / filter chip matching `.pill-btn`.

use crate::event::Breakpoint;
use crate::geom::{Constraints, Insets, Radii, Rect, Scale, Size};
use crate::icon::{IconCache, IconName};
use crate::text::TextEngine;
use crate::theme::{Theme, blend_over};
use crate::tree::{CachedText, WidgetState};
use crate::widgets::pressable::{self, LabelFace};
use crate::widgets::{Interaction, LeafDiff};
use crystal_renderer::Canvas;

/// Pill-shaped chip / toggle pill (`28px` high on desktop, `36px` compact).
#[derive(Clone, Debug)]
pub struct Chip<Msg> {
    pub label: String,
    pub icon: Option<IconName>,
    pub selected: bool,
    pub disabled: bool,
    pub on_click: Option<Msg>,
    pub on_long_press: Option<Msg>,
}

impl<Msg> Chip<Msg> {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            icon: None,
            selected: false,
            disabled: false,
            on_click: None,
            on_long_press: None,
        }
    }

    pub fn with_icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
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

    fn metrics(breakpoint: Breakpoint) -> (f32, Insets, f32, f32, f32) {
        if breakpoint.is_compact() {
            // height, padding, font_size, icon_size, gap
            (36.0, Insets::xy(14.0, 0.0), 13.0, 14.0, 6.0)
        } else {
            (28.0, Insets::xy(12.0, 0.0), 12.0, 12.0, 6.0)
        }
    }

    fn face(&self, breakpoint: Breakpoint, theme: &Theme) -> LabelFace<'_> {
        let (_, pad, font_size, icon_size, gap) = Self::metrics(breakpoint);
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
        pressable::interaction(self.disabled, &self.on_click, &None, &self.on_long_press)
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        pressable::label_diff(
            (&self.label, &other.label),
            (self.icon, other.icon),
            self.selected != other.selected || self.disabled != other.disabled,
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
        let (height, ..) = Self::metrics(breakpoint);
        let face = self.face(breakpoint, theme);
        let (width, _) = pressable::measure_label(
            constraints,
            face.pad,
            face.icon_extra(),
            face.label,
            face.style,
            scale,
            engine,
            cached_text,
        );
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
        let tokens = theme.tokens();
        let colors = if self.selected {
            let fill = pressable::tinted(
                tokens,
                tokens.accent,
                (state.pressed, state.hovered),
                self.disabled,
            );
            (Some(fill), None, tokens.on_accent)
        } else {
            // At rest a chip is the hover tint; hovered, the press tint.
            let fill = if self.disabled {
                tokens.hover
            } else if state.pressed {
                blend_over(tokens.press, tokens.hover)
            } else if state.hovered {
                tokens.press
            } else {
                tokens.hover
            };
            (Some(fill), Some(tokens.edge), tokens.text)
        };
        self.face(breakpoint, theme).paint(
            canvas,
            rect,
            Radii::uniform(rect.height * 0.5),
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
