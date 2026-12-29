//! `Icon` widget: Font Awesome SVG glyph rasterized through [`IconCache`].

use crate::geom::{Constraints, Rect, Scale, Size};
use crate::icon::{IconCache, IconName};
use crate::theme::{ColorToken, Theme, with_alpha_factor};
use crate::widgets::LeafDiff;
use crystal_renderer::Canvas;

/// Vector icon glyph centered inside an optional square alignment box.
#[derive(Clone, Debug, PartialEq)]
pub struct Icon {
    pub name: IconName,
    pub size: f32,
    pub box_size: Option<f32>,
    pub color: ColorToken,
    pub opacity: f32,
    pub halo: bool,
}

impl Icon {
    pub fn new(name: IconName) -> Self {
        Self {
            name,
            size: 16.0,
            box_size: None,
            color: ColorToken::Text,
            opacity: 1.0,
            halo: false,
        }
    }

    /// A `size` glyph in a `size` box, in `color`.
    pub fn sized(name: IconName, size: f32, color: ColorToken) -> Self {
        Self::new(name)
            .with_size(size)
            .with_box_size(size)
            .with_color(color)
    }

    pub fn with_size(mut self, size: f32) -> Self {
        self.size = size.max(1.0);
        self
    }

    /// Centers the `size` glyph inside a square `box_size × box_size` box so
    /// rows align cleanly regardless of glyph width (`plan/ui_design_spec.md`).
    pub fn with_box_size(mut self, box_size: f32) -> Self {
        self.box_size = Some(box_size.max(self.size));
        self
    }

    pub fn with_color(mut self, color: ColorToken) -> Self {
        self.color = color;
        self
    }

    pub fn dimmed(self, dimmed: bool) -> Self {
        self.with_opacity(if dimmed { 0.40 } else { 1.0 })
    }

    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    pub fn with_halo(mut self, halo: bool) -> Self {
        self.halo = halo;
        self
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if (self.size - other.size).abs() > f32::EPSILON || self.box_size != other.box_size {
            LeafDiff::Layout
        } else if self.name != other.name
            || self.color != other.color
            || self.opacity != other.opacity
            || self.halo != other.halo
        {
            LeafDiff::PaintOnly
        } else {
            LeafDiff::None
        }
    }

    pub(crate) fn measure(&self, constraints: Constraints) -> Size {
        // Icons sit beside text, so they grow with it (`control_scale`).
        let dim = self.box_size.unwrap_or(self.size) * crate::text::control_scale();
        constraints.constrain(Size::new(dim, dim))
    }

    pub(crate) fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        theme: &Theme,
        icons: &mut IconCache,
    ) {
        if rect.is_empty() {
            return;
        }
        let px_size = scale
            .to_physical_u32(self.size * crate::text::control_scale())
            .clamp(1, 512) as u16;
        let rect_px = scale.to_physical_rect(rect);
        let draw_x = rect_px.x + ((rect_px.width as i32 - i32::from(px_size)) / 2);
        let draw_y = rect_px.y + ((rect_px.height as i32 - i32::from(px_size)) / 2);
        if self.halo {
            let halo = with_alpha_factor(theme.color(ColorToken::Halo), self.opacity);
            for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                icons.draw(canvas, draw_x + dx, draw_y + dy, self.name, px_size, halo);
            }
        }
        let color = with_alpha_factor(theme.color(self.color), self.opacity);
        icons.draw(canvas, draw_x, draw_y, self.name, px_size, color);
    }
}
