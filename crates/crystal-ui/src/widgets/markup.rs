//! A picture being marked up (the screenshot editor): part of an image,
//! scaled to the node, with strokes and boxes over it.
//!
//! The image is sampled straight into the damaged part of the window and
//! the marks are drawn over it, so no scaled or marked copy is kept, and
//! drawing repaints only what the mark being drawn changed.

use crate::event::Breakpoint;
use crate::geom::{Constraints, Rect, Scale, Size};
use crate::icon::IconCache;
use crate::text::TextEngine;
use crate::theme::Theme;
use crate::tree::{Node, WidgetState};
use crate::widgets::{CustomDiff, CustomWidget};
use crystal_image::{ArgbImage, Orientation};
use crystal_renderer::{Canvas, Placement, Rect as PxRect};
use std::any::Any;
use std::sync::Arc;

/// Most damage rectangles for one change; past it, their bounds.
const MAX_DAMAGE: usize = 16;

#[derive(Clone, Debug, PartialEq)]
pub enum MarkShape {
    /// Straight lines from point to point.
    Stroke(Vec<(f32, f32)>),
    /// A rectangle's outline between two opposite corners.
    Box((f32, f32), (f32, f32)),
}

/// A line drawn over the picture, in the picture's pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub shape: MarkShape,
    /// Opaque ARGB.
    pub color: u32,
    pub width: f32,
}

/// `(left, top, right, bottom)`.
type Span = (f32, f32, f32, f32);

fn span(a: (f32, f32), b: (f32, f32)) -> Span {
    (a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1))
}

/// The four sides of a box.
fn sides(a: (f32, f32), b: (f32, f32)) -> [Span; 4] {
    let (x0, y0, x1, y1) = span(a, b);
    [
        (x0, y0, x1, y0),
        (x1, y0, x1, y1),
        (x0, y1, x1, y1),
        (x0, y0, x0, y1),
    ]
}

impl Mark {
    /// Draws the mark on `canvas`, with the picture's `(0, 0)` at `origin`
    /// and `scale` canvas pixels per picture pixel.
    pub fn draw(&self, canvas: &mut Canvas<'_>, origin: (f32, f32), scale: f32) {
        let at = |p: (f32, f32)| (origin.0 + p.0 * scale, origin.1 + p.1 * scale);
        let half = (self.width * scale / 2.0).max(0.5);
        let clip = canvas.clip();
        let mut stamp = |(x0, y0, x1, y1): Span| {
            let (left, top) = ((x0 - half).floor() as i32, (y0 - half).floor() as i32);
            let (right, bottom) = ((x1 + half).ceil() as i32, (y1 + half).ceil() as i32);
            let rect = PxRect {
                x: left,
                y: top,
                width: right.saturating_sub(left).max(0) as u32,
                height: bottom.saturating_sub(top).max(0) as u32,
            };
            if let Some(visible) = rect.intersect(clip) {
                canvas.fill(visible, self.color);
            }
        };
        match &self.shape {
            MarkShape::Box(a, b) => sides(at(*a), at(*b)).into_iter().for_each(stamp),
            MarkShape::Stroke(points) => {
                // A long stroke's far parts are not walked.
                let reach = half + 1.0;
                let left = clip.x as f32 - reach;
                let top = clip.y as f32 - reach;
                let right = clip.x as f32 + clip.width as f32 + reach;
                let bottom = clip.y as f32 + clip.height as f32 + reach;
                for pair in points.windows(2) {
                    let (a, b) = (at(pair[0]), at(pair[1]));
                    let (x0, y0, x1, y1) = span(a, b);
                    if x1 < left || x0 > right || y1 < top || y0 > bottom {
                        continue;
                    }
                    // Squares along the line.
                    let steps = (x1 - x0).max(y1 - y0).ceil().max(1.0) as u32;
                    for step in 0..=steps {
                        let t = step as f32 / steps as f32;
                        let p = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
                        stamp((p.0, p.1, p.0, p.1));
                    }
                }
            }
        }
    }

    /// Adds what the mark covers past the first `from` points of a stroke
    /// (all of a box), in picture pixels without the line's width.
    fn covers(&self, from: usize, out: &mut Vec<(Span, f32)>) {
        match &self.shape {
            MarkShape::Box(a, b) => out.extend(sides(*a, *b).map(|side| (side, self.width))),
            MarkShape::Stroke(points) => {
                let from = from.saturating_sub(1).min(points.len());
                let bounds = points[from..]
                    .iter()
                    .map(|&point| span(point, point))
                    .reduce(|a, b| (a.0.min(b.0), a.1.min(b.1), a.2.max(b.2), a.3.max(b.3)));
                out.extend(bounds.map(|bounds| (bounds, self.width)));
            }
        }
    }

    /// Adds what looks different once `self` is `next`.
    fn changes(&self, next: &Self, out: &mut Vec<(Span, f32)>) {
        if self == next {
            return;
        }
        if let (MarkShape::Stroke(old), MarkShape::Stroke(new)) = (&self.shape, &next.shape)
            && (self.color, self.width) == (next.color, next.width)
            && new.starts_with(old)
        {
            next.covers(old.len(), out);
            return;
        }
        self.covers(0, out);
        next.covers(0, out);
    }
}

/// `crop` (`x, y, width, height`) of an image with marks over it.
#[derive(Clone, Debug)]
pub struct Markup {
    pub image: Arc<ArgbImage>,
    pub crop: (i32, i32, u32, u32),
    pub marks: Vec<Arc<Mark>>,
    /// What a screen reader or agent reads for it.
    pub description: &'static str,
}

impl Markup {
    /// The picture's node. Give it a size of the crop's shape.
    pub fn node<M>(self) -> Node<M> {
        Node::custom(Arc::new(self))
    }

    /// Draws the crop over `bounds`, inside the clip.
    fn draw(&self, canvas: &mut Canvas<'_>, bounds: PxRect) {
        let previous = canvas.clip();
        let Some(clip) = previous.intersect(bounds) else {
            return;
        };
        let (x, y, width, height) = self.crop;
        // The larger of the two, so rounding leaves no edge uncovered.
        let factor = (f64::from(bounds.width) / f64::from(width.max(1)))
            .max(f64::from(bounds.height) / f64::from(height.max(1)));
        let left = f64::from(bounds.x) - f64::from(x) * factor;
        let top = f64::from(bounds.y) - f64::from(y) * factor;
        canvas.set_clip(clip);
        canvas.draw_image(
            &self.image,
            Placement {
                x: left,
                y: top,
                scale: factor,
                orientation: Orientation::UPRIGHT,
            },
        );
        for mark in &self.marks {
            mark.draw(canvas, (left as f32, top as f32), factor as f32);
        }
        canvas.set_clip(previous);
    }
}

impl CustomWidget for Markup {
    fn tag(&self) -> u64 {
        0x4d41_524b_5550 // "MARKUP"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn diff(&self, next: &dyn CustomWidget, rect: Rect) -> CustomDiff {
        let Some(next) = next.as_any().downcast_ref::<Self>() else {
            return CustomDiff::PaintAll;
        };
        if !Arc::ptr_eq(&next.image, &self.image) || next.crop != self.crop {
            return CustomDiff::PaintAll;
        }
        let mut changed = Vec::new();
        let common = self.marks.len().min(next.marks.len());
        for (old, new) in self.marks.iter().zip(&next.marks) {
            if !Arc::ptr_eq(old, new) {
                old.changes(new, &mut changed);
            }
        }
        for mark in self.marks[common..].iter().chain(&next.marks[common..]) {
            mark.covers(0, &mut changed);
        }
        if changed.is_empty() {
            return CustomDiff::None;
        }
        let (x, y, width, height) = self.crop;
        let (sx, sy) = (
            rect.width / width.max(1) as f32,
            rect.height / height.max(1) as f32,
        );
        let bounds = Rect::new(0.0, 0.0, rect.width, rect.height);
        let mut damage: Vec<Rect> = changed
            .into_iter()
            .filter_map(|((x0, y0, x1, y1), line)| {
                // Lines are at least one pixel, and rounded outwards.
                let pad = line * sx.max(sy) / 2.0 + 3.0;
                let (left, top) = ((x0 - x as f32) * sx - pad, (y0 - y as f32) * sy - pad);
                let (right, bottom) = ((x1 - x as f32) * sx + pad, (y1 - y as f32) * sy + pad);
                Rect::new(left, top, right - left, bottom - top).intersect(bounds)
            })
            .collect();
        if damage.len() > MAX_DAMAGE {
            damage = damage
                .into_iter()
                .reduce(|a, b| a.union(b))
                .into_iter()
                .collect();
        }
        CustomDiff::Damage(damage)
    }

    fn measure(&self, c: Constraints, _: Scale, _: Breakpoint, _: &TextEngine, _: &Theme) -> Size {
        c.constrain(Size::new(self.crop.2 as f32, self.crop.3 as f32))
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
        self.draw(canvas, scale.to_physical_rect(rect));
    }

    fn describe(&self) -> Option<String> {
        Some(self.description.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mark(shape: MarkShape) -> Arc<Mark> {
        Arc::new(Mark {
            shape,
            color: 0xffff_0000,
            width: 4.0,
        })
    }

    fn markup(image: &Arc<ArgbImage>, crop: (i32, i32, u32, u32), marks: &[Arc<Mark>]) -> Markup {
        Markup {
            image: Arc::clone(image),
            crop,
            marks: marks.to_vec(),
            description: "",
        }
    }

    fn paint(view: &Markup, rect: Rect, scale: Scale, clip: Option<PxRect>, pixels: &mut [u32]) {
        let mut canvas = Canvas::new(pixels, 400, 300);
        if let Some(clip) = clip {
            canvas.set_clip(clip);
        }
        view.draw(&mut canvas, scale.to_physical_rect(rect));
    }

    /// Repainting only the damage gives what painting it all gives.
    #[test]
    fn damage_covers_every_change() {
        let image = Arc::new(ArgbImage {
            width: 500,
            height: 400,
            pixels: (0..200_000u32)
                .map(|i| 0xff00_0000 | i.wrapping_mul(2_654_435_761) >> 8)
                .collect(),
        });
        let stroke = |n: usize| {
            let points = (0..n).map(|i| ((i * 37 % 480) as f32, (i * 53 % 390) as f32));
            mark(MarkShape::Stroke(points.collect()))
        };
        let boxed = |b| mark(MarkShape::Box((50.0, 60.0), b));
        let first = stroke(3);
        let steps: Vec<Vec<Arc<Mark>>> = vec![
            vec![],
            vec![stroke(1)],
            vec![stroke(2)],
            vec![first.clone()],
            vec![first.clone(), boxed((50.0, 60.0))],
            vec![first.clone(), boxed((200.0, 160.0))],
            vec![first.clone(), boxed((20.0, 390.0))],
            vec![first.clone(), boxed((20.0, 390.0)), stroke(40)],
            vec![first],
            vec![],
        ];
        for scale in [Scale::ONE, Scale::from_scale_120(132), Scale::ONE_25] {
            for crop in [(0, 0, 500, 400), (30, 40, 300, 200)] {
                let rect = Rect::new(7.3, 5.6, 240.0, 240.0 * crop.3 as f32 / crop.2 as f32);
                let mut kept = vec![0; 400 * 300];
                let mut view = markup(&image, crop, &[]);
                paint(&view, rect, scale, None, &mut kept);
                for marks in &steps {
                    let next = markup(&image, crop, marks);
                    match view.diff(&next, rect) {
                        CustomDiff::None => {}
                        CustomDiff::Damage(rects) => {
                            for r in rects {
                                let r = Rect::new(r.x + rect.x, r.y + rect.y, r.width, r.height);
                                let clip = scale.to_physical_rect(r);
                                paint(&next, rect, scale, Some(clip), &mut kept);
                            }
                        }
                        other => panic!("{other:?}"),
                    }
                    let mut whole = vec![0; 400 * 300];
                    paint(&next, rect, scale, None, &mut whole);
                    assert!(kept == whole, "{scale:?} {crop:?} {marks:?}");
                    view = next;
                }
            }
        }
    }

    #[test]
    fn a_longer_stroke_damages_only_its_end() {
        let image = Arc::new(ArgbImage {
            width: 100,
            height: 100,
            pixels: vec![0; 10_000],
        });
        let stroke = |points: &[(f32, f32)]| mark(MarkShape::Stroke(points.to_vec()));
        let old = markup(
            &image,
            (0, 0, 100, 100),
            &[stroke(&[(5.0, 5.0), (90.0, 90.0)])],
        );
        let new = markup(
            &image,
            (0, 0, 100, 100),
            &[stroke(&[(5.0, 5.0), (90.0, 90.0), (92.0, 90.0)])],
        );
        let CustomDiff::Damage(rects) = old.diff(&new, Rect::new(0.0, 0.0, 100.0, 100.0)) else {
            panic!("no damage");
        };
        assert_eq!(rects.len(), 1);
        assert!(rects[0].x > 80.0 && rects[0].width < 20.0);
    }
}
