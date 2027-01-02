//! Filling lines: how much of each pixel a shape covers, row by row.
//!
//! Each edge adds the signed area it closes off to the pixels it passes;
//! summed along a row, that is the coverage. Only the row at hand is kept.

use super::geometry::Line;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rule {
    NonZero,
    EvenOdd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Area {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Area {
    pub fn width(self) -> usize {
        (self.x1 - self.x0).max(0) as usize
    }

    pub fn height(self) -> usize {
        (self.y1 - self.y0).max(0) as usize
    }

    pub fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }

    /// The smallest area with both in it.
    pub fn around(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    pub fn intersect(self, other: Self) -> Self {
        Self {
            x0: self.x0.max(other.x0),
            y0: self.y0.max(other.y0),
            x1: self.x1.min(other.x1),
            y1: self.y1.min(other.y1),
        }
    }

    pub fn pixels(self) -> usize {
        self.width() * self.height()
    }
}

struct Edge {
    /// The upper end, and how x changes with y.
    x: f32,
    y: f32,
    bottom: f32,
    slope: f32,
    down: f32,
}

/// Calls `row(x, y, coverage)` for each row of `area` the shape touches,
/// with the coverage (0–255) of the pixels from `x` on. Returns how much
/// work that was.
pub(super) fn fill(
    lines: &[Line],
    rule: Rule,
    area: Area,
    mut row: impl FnMut(i32, i32, &[u8]),
) -> u64 {
    if area.is_empty() {
        return 0;
    }
    let (left, top) = (f64::from(area.x0), f64::from(area.y0));
    let (width, height) = (area.width(), area.height());
    let mut edges = Vec::new();
    for line in lines {
        let last = line.points.last().copied();
        let mut from = last.unwrap_or_default();
        // Shapes are filled as if every line were closed.
        for &to in &line.points {
            let (a, b, down) = if from.1 <= to.1 {
                (from, to, 1.0)
            } else {
                (to, from, -1.0)
            };
            from = to;
            let (mut ax, mut ay) = (a.0 - left, a.1 - top);
            let (bx, by) = (b.0 - left, (b.1 - top).min(height as f64));
            if !(by > 0.0 && ay < by) || !(ax.is_finite() && bx.is_finite()) {
                continue;
            }
            let slope = (b.0 - a.0) / (b.1 - a.1);
            if ay < 0.0 {
                ax -= ay * slope;
                ay = 0.0;
            }
            edges.push(Edge {
                x: ax as f32,
                y: ay as f32,
                bottom: by as f32,
                slope: slope as f32,
                down,
            });
        }
    }
    edges.sort_unstable_by(|a, b| a.y.total_cmp(&b.y));
    let mut work = edges.len() as u64;
    let mut waiting = edges.into_iter().peekable();
    let mut active: Vec<Edge> = Vec::new();
    // One past the end takes what lies on the right edge.
    let mut sums = vec![0f32; width + 2];
    let mut coverage = vec![0u8; width];
    let Some(first) = waiting.peek().map(|edge| edge.y as usize) else {
        return work;
    };
    for y in first..height {
        let (top, bottom) = (y as f32, y as f32 + 1.0);
        while let Some(edge) = waiting.next_if(|edge| edge.y < bottom) {
            active.push(edge);
        }
        if active.is_empty() {
            if waiting.peek().is_none() {
                break;
            }
            continue;
        }
        work += active.len() as u64;
        let (mut low, mut high) = (width, 0);
        for edge in &mut active {
            let start = edge.y.max(top);
            let end = edge.bottom.min(bottom);
            if end <= start {
                continue;
            }
            let next = edge.x + (end - start) * edge.slope;
            let (from, to) = add(&mut sums, width, edge.x, next, (end - start) * edge.down);
            (low, high) = (low.min(from), high.max(to));
            (edge.x, edge.y) = (next, end);
        }
        active.retain(|edge| edge.bottom > bottom);
        if low >= width {
            sums[width..].fill(0.0);
            continue;
        }
        let high = high.min(width);
        let mut sum = 0.0;
        let convert = |sum: f32| {
            let inside = match rule {
                Rule::NonZero => sum.abs().min(1.0),
                Rule::EvenOdd => {
                    let folded = sum.abs() % 2.0;
                    if folded > 1.0 { 2.0 - folded } else { folded }
                }
            };
            (inside * 255.0 + 0.5) as u8
        };
        for x in low..high {
            sum += std::mem::take(&mut sums[x]);
            coverage[x] = convert(sum);
        }
        // Past the last edge the sum is zero but for rounding.
        sums[high..].fill(0.0);
        let end = if sum.abs() < 1e-3 {
            high
        } else {
            coverage[high..].fill(convert(sum));
            width
        };
        work += (end - low) as u64;
        row(
            area.x0 + low as i32,
            area.y0 + y as i32,
            &coverage[low..end],
        );
    }
    work
}

/// Adds an edge that goes from `x0` to `x1` while `height` of a row passes.
/// Returns the range of pixels it changed.
fn add(sums: &mut [f32], width: usize, x0: f32, x1: f32, height: f32) -> (usize, usize) {
    let most = width as f32;
    let (left, right) = if x0 < x1 { (x0, x1) } else { (x1, x0) };
    if left >= most {
        return (width, 0);
    }
    if right <= 0.0 {
        sums[0] += height;
        return (0, 1);
    }
    if left < 0.0 || right > most {
        // Cut off what lies outside; to the left it still covers.
        let span = right - left;
        let mut inside = height;
        if left < 0.0 {
            sums[0] += height * -left / span;
            inside -= height * -left / span;
        }
        if right > most {
            inside -= height * (right - most) / span;
        }
        let (from, to) = add(sums, width, left.max(0.0), right.min(most), inside);
        return (if left < 0.0 { 0 } else { from }, to.max(1));
    }
    let first = left as usize;
    let last = right.ceil() as usize;
    if last <= first + 1 {
        // Within one pixel.
        let middle = (left + right) / 2.0 - first as f32;
        sums[first] += height * (1.0 - middle);
        sums[first + 1] += height * middle;
        return (first, first + 2);
    }
    let per_pixel = 1.0 / (right - left);
    let start = first as f32 + 1.0 - left;
    let end = right - (last as f32 - 1.0);
    let head = per_pixel * start * start / 2.0;
    let tail = per_pixel * end * end / 2.0;
    sums[first] += height * head;
    if last == first + 2 {
        sums[first + 1] += height * (1.0 - head - tail);
    } else {
        let second = per_pixel * (start + 0.5);
        sums[first + 1] += height * (second - head);
        for sum in &mut sums[first + 2..last - 1] {
            *sum += height * per_pixel;
        }
        let before = second + (last - first - 3) as f32 * per_pixel;
        sums[last - 1] += height * (1.0 - before - tail);
    }
    sums[last] += height * tail;
    (first, last + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn covered(points: &[(f64, f64)], rule: Rule) -> Vec<u8> {
        let line = Line {
            points: points.to_vec(),
            closed: true,
        };
        let area = Area {
            x0: 0,
            y0: 0,
            x1: 4,
            y1: 3,
        };
        let mut out = vec![0; 12];
        fill(&[line], rule, area, |x, y, coverage| {
            let start = y as usize * 4 + x as usize;
            out[start..start + coverage.len()].copy_from_slice(coverage);
        });
        out
    }

    #[test]
    fn coverage_is_exact() {
        let rect = covered(
            &[(0.5, 1.0), (3.0, 1.0), (3.0, 2.5), (0.5, 2.5)],
            Rule::NonZero,
        );
        assert_eq!(rect, [0, 0, 0, 0, 128, 255, 255, 0, 64, 128, 128, 0]);
        // Larger than the area on every side.
        let all = covered(
            &[(-9.0, -9.0), (99.0, -9.0), (99.0, 99.0), (-9.0, 99.0)],
            Rule::NonZero,
        );
        assert_eq!(all, [255; 12]);
        // A diagonal covers half of the pixels it halves.
        let half = covered(&[(0.0, 0.0), (3.0, 3.0), (0.0, 3.0)], Rule::EvenOdd);
        assert_eq!(half, [128, 0, 0, 0, 255, 128, 0, 0, 255, 255, 128, 0]);
        // Twice around is inside by one rule and outside by the other.
        let twice = [(0.0, 0.0), (4.0, 0.0), (4.0, 3.0), (0.0, 3.0)].repeat(2);
        assert_eq!(covered(&twice, Rule::NonZero), [255; 12]);
        assert_eq!(covered(&twice, Rule::EvenOdd), [0; 12]);
    }
}
