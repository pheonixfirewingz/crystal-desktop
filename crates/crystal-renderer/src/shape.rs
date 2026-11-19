//! Anti-aliased vector shapes from signed distance functions, and the icon
//! set built on them (status icons, window controls, Start logo, cursor).
//! Icons are drawn at any size, so Crystal ships no icon bitmaps.

use crate::{Canvas, Rect, over, scale_argb};
use std::f32::consts::PI;

impl Canvas<'_> {
    /// Fills every pixel of `bounds` whose centre is inside the shape
    /// `distance` describes (negative inside), with one pixel of
    /// anti-aliasing at the edge.
    pub fn fill_sdf(&mut self, bounds: Rect, color: u32, distance: impl Fn(f32, f32) -> f32) {
        let Some(target) = bounds.intersect(self.clip) else {
            return;
        };
        for y in target.y..target.y + target.height as i32 {
            for x in target.x..target.x + target.width as i32 {
                let d = distance(x as f32 + 0.5, y as f32 + 0.5);
                let coverage = (0.5 - d).clamp(0.0, 1.0);
                if coverage <= 0.0 {
                    continue;
                }
                let index = y as usize * self.width as usize + x as usize;
                let source = scale_argb(color, (coverage * 255.0).round() as u8);
                self.pixels[index] = over(source, self.pixels[index]);
            }
        }
        self.push_damage(target);
    }

    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, color: u32) {
        self.fill_sdf(bounds_around(cx, cy, radius + 1.0), color, |x, y| {
            (x - cx).hypot(y - cy) - radius
        });
    }

    /// A stroked line with round caps.
    pub fn line(&mut self, from: (f32, f32), to: (f32, f32), width: f32, color: u32) {
        let half = width / 2.0;
        let bounds = Rect {
            x: (from.0.min(to.0) - half - 1.0).floor() as i32,
            y: (from.1.min(to.1) - half - 1.0).floor() as i32,
            width: ((from.0 - to.0).abs() + width + 3.0).ceil() as u32,
            height: ((from.1 - to.1).abs() + width + 3.0).ceil() as u32,
        };
        self.fill_sdf(bounds, color, |x, y| {
            segment_distance((x, y), from, to) - half
        });
    }

    /// A ring of `thickness` centred on `radius`, limited to the angles in
    /// `arc` (radians, 0 = right, clockwise in screen space).
    pub fn arc(
        &mut self,
        cx: f32,
        cy: f32,
        radius: f32,
        thickness: f32,
        arc: (f32, f32),
        color: u32,
    ) {
        let half = thickness / 2.0;
        self.fill_sdf(bounds_around(cx, cy, radius + half + 1.0), color, |x, y| {
            let dx = x - cx;
            let dy = y - cy;
            let mut angle = dy.atan2(dx);
            while angle < arc.0 {
                angle += 2.0 * PI;
            }
            if angle <= arc.1 {
                (dx.hypot(dy) - radius).abs() - half
            } else {
                // Round caps at both ends.
                let end = |a: f32| (cx + radius * a.cos(), cy + radius * a.sin());
                let (ax, ay) = end(arc.0);
                let (bx, by) = end(arc.1);
                (x - ax).hypot(y - ay).min((x - bx).hypot(y - by)) - half
            }
        });
    }

    /// A filled simple polygon.
    pub fn polygon(&mut self, points: &[(f32, f32)], color: u32) {
        if points.len() < 3 {
            return;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for (x, y) in points {
            x0 = x0.min(*x);
            y0 = y0.min(*y);
            x1 = x1.max(*x);
            y1 = y1.max(*y);
        }
        let bounds = Rect {
            x: x0.floor() as i32 - 1,
            y: y0.floor() as i32 - 1,
            width: (x1 - x0).ceil() as u32 + 3,
            height: (y1 - y0).ceil() as u32 + 3,
        };
        self.fill_sdf(bounds, color, |x, y| polygon_distance(points, (x, y)));
    }
}

fn bounds_around(cx: f32, cy: f32, reach: f32) -> Rect {
    Rect {
        x: (cx - reach).floor() as i32,
        y: (cy - reach).floor() as i32,
        width: (reach * 2.0).ceil() as u32 + 2,
        height: (reach * 2.0).ceil() as u32 + 2,
    }
}

fn segment_distance(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (pax, pay) = (p.0 - a.0, p.1 - a.1);
    let (bax, bay) = (b.0 - a.0, b.1 - a.1);
    let length = bax * bax + bay * bay;
    let h = if length == 0.0 {
        0.0
    } else {
        ((pax * bax + pay * bay) / length).clamp(0.0, 1.0)
    };
    (pax - bax * h).hypot(pay - bay * h)
}

/// Signed distance to a simple polygon (negative inside).
fn polygon_distance(points: &[(f32, f32)], p: (f32, f32)) -> f32 {
    let mut distance = f32::MAX;
    let mut inside = false;
    let mut previous = points[points.len() - 1];
    for &current in points {
        distance = distance.min(segment_distance(p, previous, current));
        if (current.1 > p.1) != (previous.1 > p.1)
            && p.0
                < (previous.0 - current.0) * (p.1 - current.1) / (previous.1 - current.1)
                    + current.0
        {
            inside = !inside;
        }
        previous = current;
    }
    if inside { -distance } else { distance }
}

/// Icons drawn into a `size`×`size` box whose top-left corner is `(x, y)`.
pub mod icon {
    use super::*;

    fn unit(x: i32, y: i32, size: u32) -> impl Fn(f32, f32) -> (f32, f32) {
        let s = size as f32 / 16.0;
        move |u, v| (x as f32 + u * s, y as f32 + v * s)
    }

    /// Wi-Fi fan with `bars` of 3 lit; unlit bars use `dim`.
    pub fn wifi(
        canvas: &mut Canvas<'_>,
        x: i32,
        y: i32,
        size: u32,
        bars: u8,
        color: u32,
        dim: u32,
    ) {
        let p = unit(x, y, size);
        let s = size as f32 / 16.0;
        let (cx, cy) = p(8.0, 13.0);
        canvas.circle(cx, cy, 1.4 * s, if bars > 0 { color } else { dim });
        for (index, radius) in [4.5f32, 8.0, 11.5].into_iter().enumerate() {
            let paint = if bars as usize > index { color } else { dim };
            canvas.arc(cx, cy, radius * s, 1.7 * s, (-PI * 0.75, -PI * 0.25), paint);
        }
    }

    /// Speaker with 0–2 sound waves, or a cross when muted.
    pub fn volume(
        canvas: &mut Canvas<'_>,
        x: i32,
        y: i32,
        size: u32,
        level: u8,
        muted: bool,
        color: u32,
    ) {
        let p = unit(x, y, size);
        let s = size as f32 / 16.0;
        canvas.polygon(
            &[
                p(2.0, 6.0),
                p(5.0, 6.0),
                p(9.0, 2.5),
                p(9.0, 13.5),
                p(5.0, 10.0),
                p(2.0, 10.0),
            ],
            color,
        );
        let (cx, cy) = p(9.0, 8.0);
        if muted {
            canvas.line(p(11.5, 5.5), p(15.0, 10.5), 1.5 * s, color);
            canvas.line(p(15.0, 5.5), p(11.5, 10.5), 1.5 * s, color);
            return;
        }
        for (index, radius) in [3.0f32, 5.8].into_iter().enumerate() {
            if level as usize > index {
                canvas.arc(cx, cy, radius * s, 1.5 * s, (-PI * 0.3, PI * 0.3), color);
            }
        }
    }

    /// Battery outline filled to `percent`.
    #[allow(clippy::too_many_arguments)]
    pub fn battery(
        canvas: &mut Canvas<'_>,
        x: i32,
        y: i32,
        size: u32,
        percent: u8,
        charging: bool,
        color: u32,
        fill: u32,
    ) {
        let s = size as f32 / 16.0;
        let body = Rect {
            x: x + (1.0 * s) as i32,
            y: y + (4.5 * s) as i32,
            width: (12.5 * s) as u32,
            height: (7.0 * s) as u32,
        };
        canvas.rounded_border(body, (2.0 * s) as u32, (1.2 * s).max(1.0) as u32, color);
        let inset = (2.2 * s) as i32;
        let inner_width = body.width.saturating_sub(inset as u32 * 2);
        canvas.rounded_fill(
            Rect {
                x: body.x + inset,
                y: body.y + inset,
                width: (inner_width * u32::from(percent.min(100)) / 100).max(1),
                height: body.height.saturating_sub(inset as u32 * 2),
            },
            (1.0 * s) as u32,
            fill,
        );
        canvas.rounded_fill(
            Rect {
                x: body.x + body.width as i32 + (0.6 * s) as i32,
                y: y + (6.8 * s) as i32,
                width: (1.4 * s).max(1.0) as u32,
                height: (2.4 * s) as u32,
            },
            1,
            color,
        );
        if charging {
            let p = unit(x, y, size);
            canvas.polygon(
                &[
                    p(8.4, 3.0),
                    p(4.8, 8.6),
                    p(7.4, 8.6),
                    p(6.4, 13.0),
                    p(10.0, 7.2),
                    p(7.4, 7.2),
                ],
                color,
            );
        }
    }

    pub fn power(canvas: &mut Canvas<'_>, x: i32, y: i32, size: u32, color: u32) {
        let p = unit(x, y, size);
        let s = size as f32 / 16.0;
        let (cx, cy) = p(8.0, 9.0);
        canvas.arc(cx, cy, 5.5 * s, 1.6 * s, (-PI * 0.3, PI * 1.3), color);
        canvas.line(p(8.0, 2.0), p(8.0, 8.0), 1.6 * s, color);
    }

    pub fn search(canvas: &mut Canvas<'_>, x: i32, y: i32, size: u32, color: u32) {
        let p = unit(x, y, size);
        let s = size as f32 / 16.0;
        let (cx, cy) = p(7.0, 7.0);
        canvas.arc(cx, cy, 4.5 * s, 1.5 * s, (-PI, PI), color);
        canvas.line(p(10.5, 10.5), p(14.0, 14.0), 1.7 * s, color);
    }

    /// Crystal's Start logo: four rounded tiles, the top-right one in
    /// `accent`.
    pub fn start(canvas: &mut Canvas<'_>, x: i32, y: i32, size: u32, color: u32, accent: u32) {
        let tile = size * 7 / 16;
        let gap = size - tile * 2;
        let radius = (tile / 4).max(1);
        for (row, column) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
            canvas.rounded_fill(
                Rect {
                    x: x + (column * (tile + gap)) as i32,
                    y: y + (row * (tile + gap)) as i32,
                    width: tile,
                    height: tile,
                },
                radius,
                if (row, column) == (0, 1) {
                    accent
                } else {
                    color
                },
            );
        }
    }

    pub fn minimize(canvas: &mut Canvas<'_>, x: i32, y: i32, size: u32, color: u32) {
        let p = unit(x, y, size);
        let stroke = 1.4 * size as f32 / 12.0;
        canvas.line(p(2.5, 8.0), p(13.5, 8.0), stroke, color);
    }

    pub fn maximize(canvas: &mut Canvas<'_>, x: i32, y: i32, size: u32, color: u32) {
        let stroke = 1.4 * size as f32 / 12.0;
        let radius = (size as f32 / 8.0).max(1.0);
        canvas.rounded_border_corners(
            Rect {
                x: x + (size as i32 * 2 / 16),
                y: y + (size as i32 * 2 / 16),
                width: size * 12 / 16,
                height: size * 12 / 16,
            },
            crate::CornerRadii::uniform(radius),
            stroke,
            color,
        );
    }

    /// Two overlapping squares: the maximize control of a maximized window.
    pub fn restore(canvas: &mut Canvas<'_>, x: i32, y: i32, size: u32, color: u32) {
        let p = unit(x, y, size);
        let stroke = 1.4 * size as f32 / 12.0;
        let radius = (size as f32 / 10.0).max(1.0);
        canvas.rounded_border_corners(
            Rect {
                x: x + (size * 2 / 16) as i32,
                y: y + (size * 5 / 16) as i32,
                width: size * 9 / 16,
                height: size * 9 / 16,
            },
            crate::CornerRadii::uniform(radius),
            stroke,
            color,
        );
        // Only the back square's top and right edges show.
        canvas.line(p(5.5, 2.5), p(13.5, 2.5), stroke, color);
        canvas.line(p(13.5, 2.5), p(13.5, 10.5), stroke, color);
    }

    pub fn close(canvas: &mut Canvas<'_>, x: i32, y: i32, size: u32, color: u32) {
        let p = unit(x, y, size);
        let stroke = 1.4 * size as f32 / 12.0;
        canvas.line(p(3.0, 3.0), p(13.0, 13.0), stroke, color);
        canvas.line(p(13.0, 3.0), p(3.0, 13.0), stroke, color);
    }

    /// Tiling layout diagram: three tiles (left column + two stacked right tiles).
    pub fn layout_tiling(canvas: &mut Canvas<'_>, x: i32, y: i32, size: u32, color: u32) {
        let s = size as f32 / 24.0;
        let stroke = (1.6 * s).max(1.0);
        let r = crate::CornerRadii::uniform((2.0 * s).max(1.0));
        let box_at = |bx: f32, by: f32, bw: f32, bh: f32| Rect {
            x: x + (bx * s).round() as i32,
            y: y + (by * s).round() as i32,
            width: (bw * s).round().max(2.0) as u32,
            height: (bh * s).round().max(2.0) as u32,
        };
        canvas.rounded_border_corners(box_at(3.0, 4.0, 8.0, 16.0), r, stroke, color);
        canvas.rounded_border_corners(box_at(13.0, 4.0, 8.0, 7.0), r, stroke, color);
        canvas.rounded_border_corners(box_at(13.0, 13.0, 8.0, 7.0), r, stroke, color);
    }

    /// Floating layout diagram: two overlapping windows.
    pub fn layout_floating(canvas: &mut Canvas<'_>, x: i32, y: i32, size: u32, color: u32) {
        let s = size as f32 / 24.0;
        let stroke = (1.6 * s).max(1.0);
        let r = crate::CornerRadii::uniform((2.0 * s).max(1.0));
        let front = Rect {
            x: x + (3.0 * s).round() as i32,
            y: y + (8.0 * s).round() as i32,
            width: (12.0 * s).round().max(2.0) as u32,
            height: (10.0 * s).round().max(2.0) as u32,
        };
        canvas.rounded_border_corners(front, r, stroke, color);
        let pt = |u: f32, v: f32| (x as f32 + u * s, y as f32 + v * s);
        canvas.line(pt(9.0, 8.0), pt(9.0, 4.5), stroke, color);
        canvas.line(pt(9.0, 4.5), pt(20.0, 4.5), stroke, color);
        canvas.line(pt(20.0, 4.5), pt(20.0, 13.5), stroke, color);
        canvas.line(pt(20.0, 13.5), pt(15.0, 13.5), stroke, color);
    }

    /// Draws the 16 px application glyph in the title bar at `(x, y)` using
    /// the spec's per-app glyph and color table (`plan/ui_design_spec.md`, "Icons").
    pub fn app_glyph(
        canvas: &mut Canvas<'_>,
        x: i32,
        y: i32,
        size: u32,
        app_id: &str,
        tokens: &crate::Tokens,
    ) {
        let lower = app_id.to_ascii_lowercase();
        let s = size as f32 / 16.0;
        if lower.contains("onyx") || lower.contains("terminal") {
            let color = tokens.text;
            let p = unit(x, y, size);
            let stroke = (1.7 * s).max(1.2);
            canvas.line(p(2.5, 4.5), p(6.8, 8.0), stroke, color);
            canvas.line(p(6.8, 8.0), p(2.5, 11.5), stroke, color);
            canvas.line(p(8.5, 11.5), p(13.5, 11.5), stroke, color);
        } else if lower.contains("lattice") || lower.contains("files") {
            // Lattice: solid folder glyph in #3d8bf2.
            let color = 0xff3d_8bf2;
            let p = unit(x, y, size);
            canvas.polygon(
                &[
                    p(1.5, 3.5),
                    p(6.2, 3.5),
                    p(7.6, 5.2),
                    p(14.5, 5.2),
                    p(14.5, 12.8),
                    p(1.5, 12.8),
                ],
                color,
            );
        } else if lower.contains("refract") || lower.contains("settings") {
            // Refract: solid gear glyph in text_2.
            let color = tokens.text_2;
            let p = unit(x, y, size);
            let (cx, cy) = p(8.0, 8.0);
            canvas.arc(cx, cy, 3.6 * s, 2.2 * s, (-PI, PI), color);
            for i in 0..8 {
                let angle = i as f32 * (PI * 0.25);
                let (dx, dy) = (angle.cos(), angle.sin());
                canvas.line(
                    (cx + dx * 3.8 * s, cy + dy * 3.8 * s),
                    (cx + dx * 6.0 * s, cy + dy * 6.0 * s),
                    1.9 * s,
                    color,
                );
            }
        } else if lower.contains("beryl") || lower.contains("notes") {
            // Beryl: pen-to-square glyph in #f0a01c.
            let color = 0xfff0_a01c;
            let p = unit(x, y, size);
            let stroke = (1.6 * s).max(1.1);
            canvas.line(p(2.5, 4.0), p(8.5, 4.0), stroke, color);
            canvas.line(p(2.5, 4.0), p(2.5, 13.5), stroke, color);
            canvas.line(p(2.5, 13.5), p(12.0, 13.5), stroke, color);
            canvas.line(p(12.0, 7.5), p(12.0, 13.5), stroke, color);
            canvas.line(p(7.0, 9.0), p(13.5, 2.5), stroke * 1.15, color);
        } else {
            // Generic application window glyph in text_2.
            let color = tokens.text_2;
            let r = crate::CornerRadii::uniform((2.0 * s).max(1.0));
            canvas.rounded_border_corners(
                Rect {
                    x: x + (2.0 * s).round() as i32,
                    y: y + (3.0 * s).round() as i32,
                    width: (12.0 * s).round().max(2.0) as u32,
                    height: (10.0 * s).round().max(2.0) as u32,
                },
                r,
                (1.4 * s).max(1.0),
                color,
            );
        }
    }

    pub fn chevron_right(canvas: &mut Canvas<'_>, x: i32, y: i32, size: u32, color: u32) {
        let p = unit(x, y, size);
        let width = 1.5 * size as f32 / 16.0;
        canvas.line(p(6.0, 3.5), p(10.5, 8.0), width, color);
        canvas.line(p(10.5, 8.0), p(6.0, 12.5), width, color);
    }

    /// The pointer arrow with its hotspot at `(x, y)`: white fill, dark
    /// outline, and a soft shadow. `scale` 1 is 12×19 px.
    pub fn cursor(canvas: &mut Canvas<'_>, x: i32, y: i32, scale: f32) {
        let outline = [
            (0.0, 0.0),
            (0.0, 16.0),
            (4.0, 12.2),
            (6.8, 18.6),
            (9.4, 17.5),
            (6.7, 11.3),
            (11.8, 11.3),
        ];
        let at = |dx: f32, dy: f32| {
            outline
                .iter()
                .map(|(u, v)| (x as f32 + dx + u * scale, y as f32 + dy + v * scale))
                .collect::<Vec<_>>()
        };
        canvas.polygon(&at(0.6, 1.2), 0x3a00_0000);
        canvas.polygon(&at(0.0, 0.0), 0xff10_1014);
        // Inset fill: shrink the outline by about one pixel toward its centre.
        let inner = outline
            .iter()
            .map(|(u, v)| {
                let (cu, cv) = (4.6, 11.0);
                let shrink = 1.0 - 1.15 / ((u - cu).hypot(v - cv) * scale).max(1.15);
                (
                    x as f32 + (cu + (u - cu) * shrink) * scale,
                    y as f32 + (cv + (v - cv) * shrink) * scale,
                )
            })
            .collect::<Vec<_>>();
        canvas.polygon(&inner, 0xffff_ffff);
    }

    /// Damage rectangle covering a cursor drawn at `(x, y)` with `scale`.
    pub fn cursor_bounds(x: i32, y: i32, scale: f32) -> Rect {
        Rect {
            x: x - 1,
            y: y - 1,
            width: (13.0 * scale).ceil() as u32 + 3,
            height: (20.0 * scale).ceil() as u32 + 3,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polygon_distance_is_signed() {
        let square = [(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)];
        assert!(polygon_distance(&square, (2.0, 2.0)) < -1.9);
        assert!((polygon_distance(&square, (6.0, 2.0)) - 2.0).abs() < 1e-4);
    }

    #[test]
    fn shapes_respect_the_clip_and_antialias() {
        let mut pixels = vec![0u32; 16 * 16];
        let mut canvas = Canvas::new(&mut pixels, 16, 16);
        canvas.set_clip(Rect {
            x: 0,
            y: 0,
            width: 8,
            height: 16,
        });
        canvas.circle(8.0, 8.0, 5.0, 0xffff_ffff);
        assert_eq!(pixels[8 * 16 + 10], 0);
        assert_eq!(pixels[8 * 16 + 6], 0xffff_ffff);
        let edge = pixels[8 * 16 + 3];
        assert!(edge != 0 && edge != 0xffff_ffff, "edge {edge:08x}");
    }

    #[test]
    fn icons_draw_inside_their_box() {
        let mut pixels = vec![0u32; 40 * 40];
        let mut canvas = Canvas::new(&mut pixels, 40, 40);
        icon::wifi(&mut canvas, 12, 12, 16, 3, 0xffff_ffff, 0x80ff_ffff);
        icon::cursor(&mut canvas, 12, 12, 1.0);
        let painted = pixels
            .iter()
            .enumerate()
            .filter(|(_, pixel)| **pixel != 0)
            .map(|(index, _)| (index % 40, index / 40))
            .collect::<Vec<_>>();
        assert!(!painted.is_empty());
        assert!(
            painted
                .iter()
                .all(|(x, y)| (9..34).contains(x) && (9..34).contains(y))
        );
    }
}
