//! `Divider` widget: 1px adaptive hairline rule using `tokens.edge`.

use crate::geom::{Constraints, Rect, Scale, Size};
use crate::layout::Axis;
use crate::theme::{ColorToken, Theme};
use crate::widgets::LeafDiff;
use crystal_renderer::Canvas;

/// Horizontal or vertical `1px` separator rule.
#[derive(Clone, Debug, PartialEq)]
pub struct Divider {
    pub axis: Axis,
    pub inset: f32,
    pub length: Option<f32>,
}

impl Default for Divider {
    fn default() -> Self {
        Self::horizontal()
    }
}

impl Divider {
    pub fn horizontal() -> Self {
        Self {
            axis: Axis::Horizontal,
            inset: 0.0,
            length: None,
        }
    }

    pub fn vertical() -> Self {
        Self {
            axis: Axis::Vertical,
            inset: 0.0,
            length: None,
        }
    }

    pub fn with_inset(mut self, inset: f32) -> Self {
        self.inset = inset.max(0.0);
        self
    }

    pub fn with_length(mut self, length: f32) -> Self {
        self.length = Some(length.max(0.0));
        self
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if self != other {
            LeafDiff::Layout
        } else {
            LeafDiff::None
        }
    }

    pub(crate) fn measure(&self, constraints: Constraints) -> Size {
        match self.axis {
            Axis::Horizontal => {
                let w = self.length.unwrap_or_else(|| {
                    if constraints.max.width.is_finite() {
                        constraints.max.width
                    } else {
                        constraints.min.width
                    }
                });
                constraints.constrain(Size::new(w, 1.0))
            }
            Axis::Vertical => {
                let h = self.length.unwrap_or_else(|| {
                    if constraints.max.height.is_finite() {
                        constraints.max.height
                    } else {
                        constraints.min.height
                    }
                });
                constraints.constrain(Size::new(1.0, h))
            }
        }
    }

    pub(crate) fn paint(&self, canvas: &mut Canvas<'_>, rect: Rect, scale: Scale, theme: &Theme) {
        if rect.is_empty() {
            return;
        }
        let color = theme.color(ColorToken::Edge);
        let draw_rect = match self.axis {
            Axis::Horizontal => Rect::new(
                rect.x + self.inset,
                rect.y,
                (rect.width - self.inset * 2.0).max(0.0),
                rect.height,
            ),
            Axis::Vertical => Rect::new(
                rect.x,
                rect.y + self.inset,
                rect.width,
                (rect.height - self.inset * 2.0).max(0.0),
            ),
        };
        if draw_rect.is_empty() {
            return;
        }
        let mut phys = scale.to_physical_rect(draw_rect);
        match self.axis {
            Axis::Horizontal => phys.height = phys.height.max(1),
            Axis::Vertical => phys.width = phys.width.max(1),
        }
        canvas.blend(phys, color);
    }
}
