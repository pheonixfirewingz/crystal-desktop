//! Live telemetry line/area graph widget (`LineGraph`) for system monitors
//! such as Quartz (Task Manager).
//!
//! Draws a rounded backdrop, subtle grid lines, translucent filled area under
//! the curve, and crisp anti-aliased strokes using only adaptive [`ColorToken`]s.

use crate::event::Breakpoint;
use crate::geom::{Constraints, Radii, Rect, Scale, Size};
use crate::icon::IconCache;
use crate::text::TextEngine;
use crate::theme::{ColorToken, Theme, with_alpha_factor};
use crate::tree::{Node, WidgetState};
use crate::widgets::{CustomDiff, CustomWidget};
use crystal_renderer::{Canvas, Path};
use std::any::Any;
use std::sync::Arc;

/// Telemetry line/area chart plotting normalized `0.0..=1.0` samples from
/// left (oldest) to right (newest).
#[derive(Clone, Debug, PartialEq)]
pub struct LineGraph {
    /// Primary series values clamped to `0.0..=1.0`.
    pub samples: Vec<f32>,
    /// Optional secondary series (e.g. network send or disk write).
    pub secondary: Option<Vec<f32>>,
    /// Number of horizontal slots across the full width (e.g. 60 seconds).
    pub capacity: usize,
    /// Stroke and fill tint for the primary series.
    pub color: ColorToken,
    /// Stroke tint for the optional secondary series.
    pub secondary_color: ColorToken,
    /// Draw subtle Windows Task Manager-style background grid lines.
    pub grid: bool,
    /// Preferred logical height.
    pub height: f32,
    /// Compact sparkline styling (no grid, tighter corner radius, thinner line).
    pub compact: bool,
}

impl LineGraph {
    pub fn new(samples: Vec<f32>, capacity: usize, color: ColorToken) -> Self {
        Self {
            samples,
            secondary: None,
            capacity: capacity.max(2),
            color,
            secondary_color: ColorToken::Text2,
            grid: true,
            height: 180.0,
            compact: false,
        }
    }

    pub fn sparkline(samples: Vec<f32>, capacity: usize, color: ColorToken) -> Self {
        Self {
            samples,
            secondary: None,
            capacity: capacity.max(2),
            color,
            secondary_color: ColorToken::Text2,
            grid: false,
            height: 36.0,
            compact: true,
        }
    }

    pub fn with_secondary(mut self, samples: Vec<f32>, color: ColorToken) -> Self {
        self.secondary = Some(samples);
        self.secondary_color = color;
        self
    }

    pub fn with_height(mut self, height: f32) -> Self {
        self.height = height.max(16.0);
        self
    }

    pub fn with_grid(mut self, grid: bool) -> Self {
        self.grid = grid;
        self
    }

    pub fn node<Msg>(self) -> Node<Msg> {
        Node::custom(Arc::new(self))
    }
}

impl CustomWidget for LineGraph {
    fn tag(&self) -> u64 {
        0x5155_4152_545A_0001 // "QUARTZ" graph widget tag
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn diff(&self, next: &dyn CustomWidget, _rect: Rect) -> CustomDiff {
        let Some(next) = next.as_any().downcast_ref::<Self>() else {
            return CustomDiff::Layout;
        };
        if (self.height - next.height).abs() > f32::EPSILON || self.compact != next.compact {
            return CustomDiff::Layout;
        }
        if self != next {
            CustomDiff::PaintAll
        } else {
            CustomDiff::None
        }
    }

    fn measure(
        &self,
        constraints: Constraints,
        _scale: Scale,
        _breakpoint: Breakpoint,
        _text: &TextEngine,
        _theme: &Theme,
    ) -> Size {
        let width = if constraints.max.width.is_finite() {
            constraints.max.width
        } else if self.compact {
            64.0
        } else {
            320.0
        };
        constraints.constrain(Size::new(width.max(constraints.min.width), self.height))
    }

    fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        _breakpoint: Breakpoint,
        _state: &WidgetState,
        theme: &Theme,
        _text: &mut TextEngine,
        _icons: &mut IconCache,
    ) {
        if rect.is_empty() {
            return;
        }
        let s = scale.factor();
        let rect_px = scale.to_physical_rect(rect);
        let radius = if self.compact { 6.0 } else { 10.0 };
        let radii_px = Radii::uniform(radius).to_physical(scale);
        let tokens = theme.tokens();

        // Backdrop + border
        canvas.rounded_fill_corners(rect_px, radii_px, tokens.window);
        let stroke_color = theme.color(self.color);
        let border_color = with_alpha_factor(stroke_color, if self.compact { 0.35 } else { 0.45 });
        canvas.rounded_border_corners(rect_px, radii_px, (1.0 * s).max(1.0), border_color);

        let pad = if self.compact { 2.0 } else { 4.0 } * s;
        let left = rect_px.x as f32 + pad;
        let top = rect_px.y as f32 + pad;
        let width = (rect_px.width as f32 - pad * 2.0).max(1.0);
        let height = (rect_px.height as f32 - pad * 2.0).max(1.0);
        let bottom = top + height;

        // Subtle grid lines (4 horizontal divisions, 6 vertical divisions)
        if self.grid && !self.compact && width > 40.0 && height > 30.0 {
            let grid_color = with_alpha_factor(tokens.edge, 0.75);
            let grid_w = (1.0 * s).max(1.0);
            for i in 1..4 {
                let y = top + height * (i as f32 / 4.0);
                canvas.line((left, y), (left + width, y), grid_w, grid_color);
            }
            for i in 1..6 {
                let x = left + width * (i as f32 / 6.0);
                canvas.line((x, top), (x, bottom), grid_w, grid_color);
            }
        }

        let draw_series = |canvas: &mut Canvas<'_>,
                           values: &[f32],
                           color: u32,
                           fill_alpha: f32,
                           line_width: f32| {
            if values.is_empty() {
                return;
            }
            let slots = self.capacity.max(values.len()).max(2);
            let step = width / (slots - 1) as f32;
            let offset = slots.saturating_sub(values.len());

            let point = |idx: usize, value: f32| -> (f32, f32) {
                let x = left + (offset + idx) as f32 * step;
                let y = bottom - value.clamp(0.0, 1.0) * height;
                (x, y)
            };

            if values.len() == 1 {
                let (x, y) = point(0, values[0]);
                canvas.circle(x, y, line_width, color);
                return;
            }

            if fill_alpha > 0.0 {
                let mut area = Path::new();
                let first = point(0, values[0]);
                area.move_to(first.0, bottom);
                area.line_to(first.0, first.1);
                for (i, &v) in values.iter().enumerate().skip(1) {
                    let (x, y) = point(i, v);
                    area.line_to(x, y);
                }
                let last = point(values.len() - 1, *values.last().unwrap_or(&0.0));
                area.line_to(last.0, bottom);
                area.close();
                canvas.fill_path(&area, with_alpha_factor(color, fill_alpha));
            }

            let mut prev = point(0, values[0]);
            for (i, &v) in values.iter().enumerate().skip(1) {
                let cur = point(i, v);
                canvas.line(prev, cur, line_width, color);
                prev = cur;
            }
        };

        let line_w = (if self.compact { 1.35 } else { 1.8 } * s).max(1.0);
        if let Some(secondary) = &self.secondary {
            let sec_color = theme.color(self.secondary_color);
            draw_series(canvas, secondary, sec_color, 0.12, (line_w * 0.85).max(1.0));
        }
        draw_series(canvas, &self.samples, stroke_color, 0.22, line_w);
    }
}
