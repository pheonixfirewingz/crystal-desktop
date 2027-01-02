//! Drawing a zoomed and turned picture into the damaged part of a canvas
//! without a scaled copy. Reading picture files is `crystal-image`'s job.

use crate::{Canvas, LANES, Rect, bilinear_mix, over_row, scale_argb};
use crystal_image::{ArgbImage, Orientation};

/// Where and how large a picture is drawn: its displayed top-left corner
/// at physical `(x, y)` and `scale` physical pixels per picture pixel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placement {
    pub x: f64,
    pub y: f64,
    pub scale: f64,
    pub orientation: Orientation,
}

/// The source pixels behind one row or column of the target: one pixel
/// (`a`), two to interpolate (`a`, `b`, weight `f` of 256 on `b`), or the
/// box `a..b`.
#[derive(Clone, Copy, Default)]
struct Span {
    a: u32,
    b: u32,
    f: u32,
    /// The end of the source pixels read.
    end: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    Nearest,
    Bilinear,
    Box,
}

/// Source spans for target pixels `start..start + count` along an axis of
/// `length` source pixels, the picture starting at `origin`.
fn spans(
    filter: Filter,
    start: i32,
    count: u32,
    origin: f64,
    scale: f64,
    length: u32,
    reversed: bool,
) -> Vec<Span> {
    let last = length - 1;
    let half = 0.5 / scale;
    (0..count)
        .map(|i| {
            let t = (f64::from(start) + f64::from(i) + 0.5 - origin) / scale;
            let u = if reversed { f64::from(length) - t } else { t };
            match filter {
                Filter::Nearest => {
                    let a = (u.floor().max(0.0) as u32).min(last);
                    Span {
                        a,
                        end: a + 1,
                        ..Span::default()
                    }
                }
                Filter::Bilinear => {
                    let c = (u - 0.5).max(0.0);
                    let a = (c.floor() as u32).min(last);
                    let b = (a + 1).min(last);
                    Span {
                        a,
                        b,
                        end: b + 1,
                        f: ((c - c.floor()) * 256.0) as u32,
                    }
                }
                Filter::Box => {
                    let lo = ((u - half).floor().max(0.0) as u32).min(last);
                    let hi = ((u + half).ceil().max(0.0) as u32).clamp(lo + 1, length);
                    Span {
                        a: lo,
                        b: hi,
                        f: 0,
                        end: hi,
                    }
                }
            }
        })
        .collect()
}

impl Canvas<'_> {
    /// Draws `image` over the canvas as `placement` says, inside the clip:
    /// box-averaged while it shrinks, bilinear up to 3×, and in sharp
    /// pixels beyond. Only clipped pixels are computed.
    pub fn draw_image(&mut self, image: &ArgbImage, placement: Placement) {
        let (width, height) = (image.width, image.height);
        if width == 0
            || height == 0
            || image.pixels.len() != width as usize * height as usize
            || placement.scale.is_nan()
            || placement.scale <= 0.0
        {
            return;
        }
        let orientation = placement.orientation;
        let (shown_width, shown_height) = orientation.size(width, height);
        let scale = placement.scale;
        let left = placement.x.floor();
        let top = placement.y.floor();
        let right = (placement.x + f64::from(shown_width) * scale).ceil();
        let bottom = (placement.y + f64::from(shown_height) * scale).ceil();
        let shape = Rect {
            x: left.max(f64::from(i32::MIN / 2)) as i32,
            y: top.max(f64::from(i32::MIN / 2)) as i32,
            width: (right - left).clamp(0.0, f64::from(u32::MAX / 2)) as u32,
            height: (bottom - top).clamp(0.0, f64::from(u32::MAX / 2)) as u32,
        };
        let Some(target) = shape.intersect(self.clip) else {
            return;
        };
        let filter = if scale < 1.0 {
            Filter::Box
        } else if scale >= 3.0
            || (scale == 1.0 && placement.x.fract() == 0.0 && placement.y.fract() == 0.0)
        {
            Filter::Nearest
        } else {
            Filter::Bilinear
        };
        let swap = orientation.swaps_axes();
        let turns = orientation.quarter_turns % 4;
        let x_reversed = orientation.mirrored ^ (turns >= 2);
        let y_reversed = turns == 1 || turns == 2;
        // Columns of the target walk the source's x axis, or its y axis
        // when the picture is turned a quarter.
        let (column_length, column_reversed, row_length, row_reversed) = if swap {
            (height, y_reversed, width, x_reversed)
        } else {
            (width, x_reversed, height, y_reversed)
        };
        let columns = spans(
            filter,
            target.x,
            target.width,
            placement.x,
            scale,
            column_length,
            column_reversed,
        );
        let rows = spans(
            filter,
            target.y,
            target.height,
            placement.y,
            scale,
            row_length,
            row_reversed,
        );
        let opacity = self.opacity;
        let canvas_width = self.width as usize;
        let mut source = Lines::new(image, &columns, swap);
        let mut averager = BoxAverager::default();
        let mut line_pixels = Vec::new();
        let pixels = self.pixels.area(target);
        for (row, &row_span) in rows.iter().enumerate() {
            let line = (target.y as usize + row) * canvas_width + target.x as usize;
            let out = &mut pixels[line..line + target.width as usize];
            if swap {
                source.turn(&rows[row..]);
            }
            let straight =
                filter == Filter::Nearest && opacity == 255 && scale == 1.0 && !column_reversed;
            if straight {
                // Unscaled and unturned columns are neighbours in the source.
                let first = (columns[0].a - source.first) as usize;
                over_row(out, &source.line(row_span.a)[first..first + out.len()]);
                continue;
            }
            line_pixels.clear();
            match filter {
                Filter::Nearest => {
                    let from = source.line(row_span.a);
                    line_pixels.extend(columns.iter().map(|x| from[(x.a - source.first) as usize]));
                }
                Filter::Bilinear => {
                    let (upper, lower) = (source.line(row_span.a), source.line(row_span.b));
                    line_pixels.extend(columns.iter().map(|x| {
                        let (a, b) = ((x.a - source.first) as usize, (x.b - source.first) as usize);
                        if swap {
                            // The stored picture's rows are mixed first.
                            let samples = [upper[a], lower[a], upper[b], lower[b]];
                            bilinear_mix(samples, row_span.f, x.f)
                        } else {
                            bilinear_mix([upper[a], upper[b], lower[a], lower[b]], x.f, row_span.f)
                        }
                    }));
                }
                Filter::Box => averager.row(&source, row_span, &columns, &mut line_pixels),
            }
            if opacity < 255 {
                for pixel in &mut line_pixels {
                    *pixel = scale_argb(*pixel, opacity);
                }
            }
            over_row(out, &line_pixels);
        }
    }
}

/// Source rows turned at once: enough to read each source line once for
/// several rows of the target, few enough to stay in the cache.
const TURNED_ROWS: usize = 32;

/// The part of a picture's rows behind the target's columns; for a picture
/// turned a quarter, of its columns, turned into rows a few at a time.
struct Lines<'a> {
    image: &'a ArgbImage,
    /// The source range the target's columns need.
    first: u32,
    len: usize,
    swap: bool,
    turned: Vec<u32>,
    /// The source columns now in `turned`.
    turned_range: std::ops::Range<u32>,
}

impl<'a> Lines<'a> {
    fn new(image: &'a ArgbImage, columns: &[Span], swap: bool) -> Self {
        let first = columns.iter().map(|span| span.a).min().unwrap_or(0);
        let end = columns.iter().map(|span| span.end).max().unwrap_or(0);
        Self {
            image,
            first,
            len: (end - first) as usize,
            swap,
            turned: Vec::new(),
            turned_range: 0..0,
        }
    }

    /// Makes the lines of `rows[0]` available, and those of following rows
    /// that fit.
    fn turn(&mut self, rows: &[Span]) {
        let range = |span: &Span| span.a..span.end;
        let wanted = range(&rows[0]);
        if self.turned_range.start <= wanted.start && wanted.end <= self.turned_range.end {
            return;
        }
        let mut all = wanted;
        for next in rows[1..].iter().map(range) {
            let joined = all.start.min(next.start)..all.end.max(next.end);
            if joined.len() > TURNED_ROWS {
                break;
            }
            all = joined;
        }
        self.turned.resize(all.len() * self.len, 0);
        let stride = self.image.width as usize;
        for y in 0..self.len {
            let line = (self.first as usize + y) * stride;
            let from = &self.image.pixels[line + all.start as usize..line + all.end as usize];
            for (x, &pixel) in from.iter().enumerate() {
                self.turned[x * self.len + y] = pixel;
            }
        }
        self.turned_range = all;
    }

    /// Line `index` of the source from `first` on.
    fn line(&self, index: u32) -> &[u32] {
        if self.swap {
            let start = (index - self.turned_range.start) as usize * self.len;
            &self.turned[start..start + self.len]
        } else {
            let start = index as usize * self.image.width as usize + self.first as usize;
            &self.image.pixels[start..start + self.len]
        }
    }
}

/// Averages boxes of source pixels: down the lines of a target row, along
/// the sums, and then the divisions, so that the first and last vectorize.
#[derive(Default)]
struct BoxAverager {
    /// Sums of red and blue and of alpha and green, in 16-bit halves, of
    /// each source column.
    red_blue: Vec<u32>,
    alpha_green: Vec<u32>,
    /// The same of each box, with half its count added.
    box_red_blue: Vec<u32>,
    box_alpha_green: Vec<u32>,
    /// Per box, `2^24 / count` rounded up.
    multipliers: Vec<u32>,
}

impl BoxAverager {
    /// The largest box divided by multiplying. The result is exact while a
    /// sum, below 256 `count`s, times `count` does not exceed `2^24`.
    const MAX_COUNT: u32 = 256;

    fn row(&mut self, source: &Lines<'_>, lines: Span, columns: &[Span], out: &mut Vec<u32>) {
        let height = lines.b - lines.a;
        let widest = columns.iter().map(|span| span.b - span.a).max();
        if widest.is_none_or(|width| width.saturating_mul(height) > Self::MAX_COUNT) {
            out.extend(columns.iter().map(|&span| large_box(source, lines, span)));
            return;
        }
        self.sum(source, lines);
        let mut divisors = [(0, 0); Self::MAX_COUNT as usize + 1];
        for width in 1..=widest.unwrap_or(0) {
            let count = width * height;
            divisors[width as usize] = ((1u32 << 24).div_ceil(count), count / 2 * 0x0001_0001);
        }
        for boxes in [
            &mut self.box_red_blue,
            &mut self.box_alpha_green,
            &mut self.multipliers,
        ] {
            boxes.resize(columns.len(), 0);
        }
        let boxes = self.box_red_blue.iter_mut().zip(&mut self.box_alpha_green);
        for ((box_sums, box_multiplier), span) in boxes.zip(&mut self.multipliers).zip(columns) {
            let range = (span.a - source.first) as usize..(span.b - source.first) as usize;
            let (multiplier, half) = divisors[range.len()];
            let (mut red_blue, mut alpha_green) = (half, half);
            let columns = self.red_blue[range.clone()].iter();
            for (rb, ag) in columns.zip(&self.alpha_green[range]) {
                red_blue += rb;
                alpha_green += ag;
            }
            (*box_sums.0, *box_sums.1) = (red_blue, alpha_green);
            *box_multiplier = multiplier;
        }
        let sums = self.box_red_blue.iter().zip(&self.box_alpha_green);
        out.extend(sums.zip(&self.multipliers).map(|((rb, ag), multiplier)| {
            let average = |sum: u32| (sum * multiplier) >> 24;
            average(ag >> 16) << 24
                | average(rb >> 16) << 16
                | average(ag & 0xffff) << 8
                | average(rb & 0xffff)
        }));
    }

    /// Adds up each source column of `lines`.
    fn sum(&mut self, source: &Lines<'_>, lines: Span) {
        let first = source.line(lines.a);
        self.red_blue.clear();
        self.alpha_green.clear();
        self.red_blue.extend(first.iter().map(|p| p & LANES));
        self.alpha_green
            .extend(first.iter().map(|p| (p >> 8) & LANES));
        for line in lines.a + 1..lines.b {
            let sums = self.red_blue.iter_mut().zip(&mut self.alpha_green);
            for ((red_blue, alpha_green), &pixel) in sums.zip(source.line(line)) {
                *red_blue += pixel & LANES;
                *alpha_green += (pixel >> 8) & LANES;
            }
        }
    }
}

/// The average of the box `span` of `lines`. A division per channel is
/// nothing next to the pixels of a box this large.
#[cold]
fn large_box(source: &Lines<'_>, lines: Span, span: Span) -> u32 {
    let mut sums = [0u32; 4];
    for line in lines.a..lines.b {
        let line = source.line(line);
        for pixel in &line[(span.a - source.first) as usize..(span.b - source.first) as usize] {
            for (sum, channel) in sums.iter_mut().zip(pixel.to_be_bytes()) {
                *sum += u32::from(channel);
            }
        }
    }
    let count = (span.b - span.a) * (lines.b - lines.a);
    u32::from_be_bytes(sums.map(|sum| ((sum + count / 2) / count) as u8))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(width: u32, height: u32) -> ArgbImage {
        ArgbImage {
            width,
            height,
            pixels: (0..width * height).map(|i| 0xff00_0000 | i).collect(),
        }
    }

    fn draw(orientation: Orientation, image: &ArgbImage) -> Vec<u32> {
        let (w, h) = orientation.size(image.width, image.height);
        let mut pixels = vec![0u32; (w * h) as usize];
        let mut canvas = Canvas::new(&mut pixels, w, h);
        canvas.draw_image(
            image,
            Placement {
                x: 0.0,
                y: 0.0,
                scale: 1.0,
                orientation,
            },
        );
        pixels.iter().map(|p| p & 0xff_ffff).collect()
    }

    #[test]
    fn exif_orientations_turn_and_mirror() {
        // 3×2 stored: 0 1 2 / 3 4 5.
        let picture = image(3, 2);
        assert_eq!(
            draw(Orientation::from_exif(1), &picture),
            [0, 1, 2, 3, 4, 5]
        );
        assert_eq!(
            draw(Orientation::from_exif(2), &picture),
            [2, 1, 0, 5, 4, 3]
        );
        assert_eq!(
            draw(Orientation::from_exif(3), &picture),
            [5, 4, 3, 2, 1, 0]
        );
        assert_eq!(
            draw(Orientation::from_exif(4), &picture),
            [3, 4, 5, 0, 1, 2]
        );
        // Turned a quarter clockwise: 3 0 / 4 1 / 5 2.
        assert_eq!(
            draw(Orientation::from_exif(6), &picture),
            [3, 0, 4, 1, 5, 2]
        );
        assert_eq!(
            draw(Orientation::from_exif(8), &picture),
            [2, 5, 1, 4, 0, 3]
        );
        // Transpose and transverse.
        assert_eq!(
            draw(Orientation::from_exif(5), &picture),
            [0, 3, 1, 4, 2, 5]
        );
        assert_eq!(
            draw(Orientation::from_exif(7), &picture),
            [5, 2, 4, 1, 3, 0]
        );
        for exif in 1..=8 {
            let orientation = Orientation::from_exif(exif);
            let turned: Vec<u32> = orientation
                .apply(&picture)
                .pixels
                .iter()
                .map(|p| p & 0xff_ffff)
                .collect();
            assert_eq!(turned, draw(orientation, &picture), "EXIF {exif}");
        }
    }

    /// Every way of drawing a picture gives the pixels worked out one by one.
    #[test]
    fn pictures_match_the_per_pixel_reference() {
        let mut seed = 3u32;
        let mut next = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 8
        };
        let picture = ArgbImage {
            width: 90,
            height: 70,
            pixels: (0..90 * 70)
                .map(|_| {
                    let alpha = [255, 255, 0, 128][next() as usize % 4];
                    crate::rgba(next(), alpha)
                })
                .collect(),
        };
        let clip = Rect {
            x: 3,
            y: 2,
            width: 50,
            height: 40,
        };
        for scale in [0.02, 0.1, 0.37, 0.5, 0.9, 1.0, 1.7, 4.0] {
            for exif in 1..=8 {
                for (x, y, opacity) in [(0.0, 0.0, 255), (-7.3, 4.6, 255), (5.0, -9.0, 90)] {
                    let placement = Placement {
                        x,
                        y,
                        scale,
                        orientation: Orientation::from_exif(exif),
                    };
                    let mut drawn = vec![0xff20_4060; 64 * 48];
                    let mut expected = drawn.clone();
                    let mut canvas = Canvas::new(&mut drawn, 64, 48);
                    canvas.set_clip(clip);
                    canvas.set_opacity(opacity);
                    canvas.draw_image(&picture, placement);
                    reference(&mut expected, 64, clip, &picture, placement, opacity);
                    assert!(drawn == expected, "{scale} EXIF {exif} {x} {y} {opacity}");
                }
            }
        }
    }

    fn reference(
        pixels: &mut [u32],
        width: u32,
        clip: Rect,
        image: &ArgbImage,
        Placement {
            x,
            y,
            scale,
            orientation,
        }: Placement,
        opacity: u8,
    ) {
        let turned = orientation.apply(image);
        let filter = if scale < 1.0 {
            Filter::Box
        } else if scale >= 3.0 || (scale == 1.0 && x.fract() == 0.0 && y.fract() == 0.0) {
            Filter::Nearest
        } else {
            Filter::Bilinear
        };
        // Work in the stored picture: a turned box may round the other way.
        let swap = orientation.swaps_axes();
        let turns = orientation.quarter_turns % 4;
        let x_reversed = orientation.mirrored ^ (turns >= 2);
        let y_reversed = turns == 1 || turns == 2;
        let (reversed_x, reversed_y) = if swap {
            (y_reversed, x_reversed)
        } else {
            (x_reversed, y_reversed)
        };
        let (right, bottom) = (
            (x + f64::from(turned.width) * scale).ceil() as i32,
            (y + f64::from(turned.height) * scale).ceil() as i32,
        );
        let at = |x: u32, y: u32| {
            let (x, y) = if swap { (y, x) } else { (x, y) };
            image.pixels[(y * image.width + x) as usize]
        };
        for py in clip.y.max(y.floor() as i32)..bottom.min(clip.y + clip.height as i32) {
            for px in clip.x.max(x.floor() as i32)..right.min(clip.x + clip.width as i32) {
                let xs = spans(filter, px, 1, x, scale, turned.width, reversed_x)[0];
                let ys = spans(filter, py, 1, y, scale, turned.height, reversed_y)[0];
                let color = match filter {
                    Filter::Nearest => at(xs.a, ys.a),
                    Filter::Bilinear => {
                        let samples = [
                            at(xs.a, ys.a),
                            at(xs.b, ys.a),
                            at(xs.a, ys.b),
                            at(xs.b, ys.b),
                        ];
                        if swap {
                            let [a, b, c, d] = samples;
                            bilinear_mix([a, c, b, d], ys.f, xs.f)
                        } else {
                            bilinear_mix(samples, xs.f, ys.f)
                        }
                    }
                    Filter::Box => {
                        let boxed: Vec<u32> = (ys.a..ys.b)
                            .flat_map(|y| (xs.a..xs.b).map(move |x| (x, y)))
                            .map(|(x, y)| at(x, y))
                            .collect();
                        let count = boxed.len() as u32;
                        [24, 16, 8, 0]
                            .map(|shift| {
                                let sum: u32 = boxed.iter().map(|p| (p >> shift) & 255).sum();
                                ((sum + count / 2) / count) << shift
                            })
                            .iter()
                            .sum()
                    }
                };
                let pixel = &mut pixels[(py as u32 * width + px as u32) as usize];
                *pixel = crate::over(scale_argb(color, opacity), *pixel);
            }
        }
    }

    #[test]
    fn box_division_is_exact() {
        for count in 1..=BoxAverager::MAX_COUNT {
            let multiplier = (1u32 << 24).div_ceil(count);
            for sum in 0..=255 * count {
                let rounded = sum + count / 2;
                assert_eq!((rounded * multiplier) >> 24, rounded / count);
            }
        }
    }

    #[test]
    fn shrinking_box_averages() {
        let picture = ArgbImage {
            width: 2,
            height: 2,
            pixels: vec![0xff000000, 0xffffffff, 0xffffffff, 0xff000000],
        };
        let mut pixels = vec![0u32; 1];
        let mut canvas = Canvas::new(&mut pixels, 1, 1);
        canvas.draw_image(
            &picture,
            Placement {
                x: 0.0,
                y: 0.0,
                scale: 0.5,
                orientation: Orientation::UPRIGHT,
            },
        );
        assert_eq!(pixels[0], 0xff808080);
    }
}
