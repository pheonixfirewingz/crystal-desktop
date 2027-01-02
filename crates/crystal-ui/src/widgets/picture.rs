//! A decoded picture on screen, zoomed, panned, and turned (Opal).
//!
//! [`PictureView`] holds the picture and how it is shown; its zoom and pan
//! helpers take the area the picture is drawn in so they agree with what
//! paint does. Painting samples the picture straight into the damaged
//! part of the window: no scaled copy is kept.

use crate::event::Breakpoint;
use crate::geom::{Constraints, Point, Rect, Scale, Size};
use crate::icon::IconCache;
use crate::text::TextEngine;
use crate::theme::Theme;
use crate::tree::{Node, WidgetState};
use crate::widgets::{CustomDiff, CustomWidget, Moved};
use crystal_image::{ArgbImage, Orientation};
use crystal_renderer::{Canvas, Placement};
use std::any::Any;
use std::sync::Arc;

/// Smallest and largest zoom, in screen pixels per picture pixel.
pub const MIN_ZOOM: f32 = 1.0 / 64.0;
pub const MAX_ZOOM: f32 = 32.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Zoom {
    /// The whole picture fits the area, never enlarged past 100%.
    Fit,
    /// Screen (physical) pixels per picture pixel; 1.0 is 100%.
    Scale(f32),
}

#[derive(Clone, Debug)]
pub struct PictureView {
    pub image: Arc<ArgbImage>,
    pub orientation: Orientation,
    pub zoom: Zoom,
    /// The point of the turned picture, in its pixels, kept at the centre
    /// of the area while the picture is larger than the area.
    center: (f32, f32),
    description: Arc<str>,
}

impl PictureView {
    pub fn new(image: Arc<ArgbImage>, orientation: Orientation, description: &str) -> Self {
        let mut view = Self {
            image,
            orientation,
            zoom: Zoom::Fit,
            center: (0.0, 0.0),
            description: description.into(),
        };
        view.recenter();
        view
    }

    /// The picture's size as shown, after turning.
    pub fn shown_size(&self) -> (f32, f32) {
        let (width, height) = self.orientation.size(self.image.width, self.image.height);
        (width as f32, height as f32)
    }

    fn recenter(&mut self) {
        let (width, height) = self.shown_size();
        self.center = (width / 2.0, height / 2.0);
    }

    /// The zoom that fits the picture in `area` (logical), at most 1.
    pub fn fit_scale(&self, area: Size, scale: Scale) -> f32 {
        let (width, height) = self.shown_size();
        let factor = scale.factor();
        (area.width * factor / width.max(1.0))
            .min(area.height * factor / height.max(1.0))
            .clamp(MIN_ZOOM, 1.0)
    }

    /// Screen pixels per picture pixel in `area`.
    pub fn scale(&self, area: Size, scale: Scale) -> f32 {
        match self.zoom {
            Zoom::Fit => self.fit_scale(area, scale),
            Zoom::Scale(zoom) => zoom,
        }
    }

    /// Whether the picture is larger than `area` and can be dragged.
    pub fn can_pan(&self, area: Size, scale: Scale) -> bool {
        let zoom = self.scale(area, scale);
        let (width, height) = self.shown_size();
        let factor = scale.factor();
        width * zoom > area.width * factor + 0.5 || height * zoom > area.height * factor + 0.5
    }

    /// The picture's top-left corner relative to the area, in physical
    /// pixels, on one axis.
    fn origin(length: f32, area: f32, center: f32, zoom: f32) -> f32 {
        let shown = length * zoom;
        if shown <= area {
            ((area - shown) / 2.0).round()
        } else {
            (area / 2.0 - center * zoom)
                .clamp(area - shown, 0.0)
                .round()
        }
    }

    fn clamp_center(&mut self, area: Size, scale: Scale) {
        let zoom = self.scale(area, scale);
        let (width, height) = self.shown_size();
        let factor = scale.factor();
        let clamp = |center: f32, length: f32, area: f32| {
            let half = area * factor / (2.0 * zoom);
            if length * zoom <= area * factor {
                length / 2.0
            } else {
                center.clamp(half, length - half)
            }
        };
        self.center = (
            clamp(self.center.0, width, area.width),
            clamp(self.center.1, height, area.height),
        );
    }

    fn physical_origin(&self, area: Size, scale: Scale) -> (f32, f32) {
        let zoom = self.scale(area, scale);
        let (width, height) = self.shown_size();
        let factor = scale.factor();
        (
            Self::origin(width, area.width * factor, self.center.0, zoom),
            Self::origin(height, area.height * factor, self.center.1, zoom),
        )
    }

    /// Sets the zoom, keeping the picture point under `anchor` (logical,
    /// area-relative; the area's centre when `None`) where it is.
    pub fn zoom_to(&mut self, zoom: f32, anchor: Option<Point>, area: Size, scale: Scale) {
        let factor = scale.factor();
        let old = self.scale(area, scale);
        let new = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let (ox, oy) = self.physical_origin(area, scale);
        let (px, py) = anchor.map_or(
            (area.width * factor / 2.0, area.height * factor / 2.0),
            |point| (point.x * factor, point.y * factor),
        );
        // The picture point under the anchor stays under it.
        let (qx, qy) = ((px - ox) / old, (py - oy) / old);
        self.zoom = Zoom::Scale(new);
        self.center = (
            qx + (area.width * factor / 2.0 - px) / new,
            qy + (area.height * factor / 2.0 - py) / new,
        );
        self.clamp_center(area, scale);
    }

    /// Multiplies the zoom by `factor` around `anchor`.
    pub fn zoom_by(&mut self, factor: f32, anchor: Option<Point>, area: Size, scale: Scale) {
        let current = self.scale(area, scale);
        self.zoom_to(current * factor, anchor, area, scale);
    }

    /// Swaps in the same picture at another resolution (a full-size decode
    /// of a picture shown reduced), keeping what is on screen: the zoom
    /// and centre are rescaled by the change in width.
    pub fn replace_image(&mut self, image: Arc<ArgbImage>) {
        let ratio = image.width.max(1) as f32 / self.image.width.max(1) as f32;
        self.image = image;
        if let Zoom::Scale(zoom) = self.zoom {
            self.zoom = Zoom::Scale((zoom / ratio).clamp(MIN_ZOOM, MAX_ZOOM));
        }
        self.center = (self.center.0 * ratio, self.center.1 * ratio);
    }

    /// Fits the picture to the area again.
    pub fn fit(&mut self) {
        self.zoom = Zoom::Fit;
        self.recenter();
    }

    /// Moves the picture by a logical drag of `(dx, dy)`; returns whether
    /// it moved.
    pub fn pan(&mut self, dx: f32, dy: f32, area: Size, scale: Scale) -> bool {
        let zoom = self.scale(area, scale);
        let factor = scale.factor();
        let before = self.center;
        self.center.0 -= dx * factor / zoom;
        self.center.1 -= dy * factor / zoom;
        self.clamp_center(area, scale);
        self.center != before
    }

    /// Turns the picture a quarter clockwise (or counter-clockwise),
    /// fitting it again.
    pub fn rotate(&mut self, clockwise: bool) {
        self.orientation = if clockwise {
            self.orientation.rotated_clockwise()
        } else {
            self.orientation.rotated_counterclockwise()
        };
        self.fit();
    }

    /// The picture's node, for a surface at `scale`; give it the whole area
    /// it is shown in.
    pub fn node<M>(&self, scale: Scale) -> Node<M> {
        Node::custom(Arc::new(PictureWidget {
            view: self.clone(),
            scale,
        }))
    }
}

#[derive(Debug)]
struct PictureWidget {
    view: PictureView,
    scale: Scale,
}

impl CustomWidget for PictureWidget {
    fn tag(&self) -> u64 {
        0x4f50_414c_5049_4354 // "OPALPICT"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn diff(&self, next: &dyn CustomWidget, rect: Rect) -> CustomDiff {
        match next.as_any().downcast_ref::<Self>() {
            Some(next)
                if Arc::ptr_eq(&next.view.image, &self.view.image)
                    && next.view.orientation == self.view.orientation
                    && next.view.zoom == self.view.zoom
                    && next.view.center == self.view.center =>
            {
                CustomDiff::None
            }
            Some(next)
                if Arc::ptr_eq(&next.view.image, &self.view.image)
                    && next.view.orientation == self.view.orientation
                    && next.view.zoom == self.view.zoom
                    && next.scale == self.scale =>
            {
                // Dragged.
                let area = Size::new(rect.width, rect.height);
                let from = self.view.physical_origin(area, self.scale);
                let to = next.view.physical_origin(area, self.scale);
                CustomDiff::Moved(Moved {
                    area: self.scale.to_physical_rect(rect),
                    by: ((to.0 - from.0) as i32, (to.1 - from.1) as i32),
                    changed: Vec::new(),
                    damage: Rect::new(0.0, 0.0, rect.width, rect.height),
                })
            }
            _ => CustomDiff::PaintAll,
        }
    }

    fn measure(&self, c: Constraints, _: Scale, _: Breakpoint, _: &TextEngine, _: &Theme) -> Size {
        let finite = |max: f32, min: f32| if max.is_finite() { max } else { min };
        Size::new(
            finite(c.max.width, c.min.width),
            finite(c.max.height, c.min.height),
        )
    }

    fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        _: Breakpoint,
        _: &WidgetState,
        _: &Theme,
        _: &mut TextEngine,
        _: &mut IconCache,
    ) {
        let area = Size::new(rect.width, rect.height);
        let bounds = scale.to_physical_rect(rect);
        let (ox, oy) = self.view.physical_origin(area, scale);
        let previous = canvas.clip();
        // Keep the picture inside its own area.
        if let Some(clip) = previous.intersect(bounds) {
            canvas.set_clip(clip);
            canvas.draw_image(
                &self.view.image,
                Placement {
                    x: f64::from(bounds.x) + f64::from(ox),
                    y: f64::from(bounds.y) + f64::from(oy),
                    scale: f64::from(self.view.scale(area, scale)),
                    orientation: self.view.orientation,
                },
            );
            canvas.set_clip(previous);
        }
    }

    fn describe(&self) -> Option<String> {
        Some(self.view.description.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(width: u32, height: u32) -> PictureView {
        PictureView::new(
            Arc::new(ArgbImage {
                width,
                height,
                pixels: vec![0xff00_0000; (width * height) as usize],
            }),
            Orientation::UPRIGHT,
            "test",
        )
    }

    #[test]
    fn fit_never_enlarges_and_turning_swaps_sides() {
        let area = Size::new(400.0, 300.0);
        let mut small = view(100, 50);
        assert_eq!(small.fit_scale(area, Scale::ONE), 1.0);
        let mut large = view(800, 300);
        assert_eq!(large.fit_scale(area, Scale::ONE), 0.5);
        large.rotate(true);
        assert_eq!(large.shown_size(), (300.0, 800.0));
        assert_eq!(large.fit_scale(area, Scale::ONE), 300.0 / 800.0);
        small.zoom_to(2.0, None, area, Scale::ONE);
        assert!(!small.can_pan(area, Scale::ONE));
    }

    #[test]
    fn zoom_keeps_the_anchor_point_and_pan_clamps() {
        let area = Size::new(100.0, 100.0);
        let mut picture = view(100, 100);
        // Zoom 4× around the top-left quarter point.
        picture.zoom_to(4.0, Some(Point::new(25.0, 25.0)), area, Scale::ONE);
        let (ox, oy) = picture.physical_origin(area, Scale::ONE);
        // Picture point (25, 25) is still under (25, 25).
        assert_eq!((ox + 25.0 * 4.0, oy + 25.0 * 4.0), (25.0, 25.0));
        assert!(picture.can_pan(area, Scale::ONE));
        // Dragging far right stops at the picture's left edge.
        assert!(picture.pan(10_000.0, 0.0, area, Scale::ONE));
        assert_eq!(picture.physical_origin(area, Scale::ONE).0, 0.0);
        assert!(!picture.pan(10.0, 0.0, area, Scale::ONE));
    }
}
