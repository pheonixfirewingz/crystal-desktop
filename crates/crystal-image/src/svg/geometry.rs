//! Transforms, rectangles, and paths: reading path data, turning curves
//! into lines, and outlining strokes.

use super::value::Numbers;

/// The matrix `[a c e; b d f]`, as SVG writes it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Matrix {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub e: f64,
    pub f: f64,
}

impl Matrix {
    pub const IDENTITY: Self = Self::new(1.0, 0.0, 0.0, 1.0, 0.0, 0.0);

    pub const fn new(a: f64, b: f64, c: f64, d: f64, e: f64, f: f64) -> Self {
        Self { a, b, c, d, e, f }
    }

    pub const fn translate(x: f64, y: f64) -> Self {
        Self::new(1.0, 0.0, 0.0, 1.0, x, y)
    }

    pub const fn scale(x: f64, y: f64) -> Self {
        Self::new(x, 0.0, 0.0, y, 0.0, 0.0)
    }

    pub fn rotate(degrees: f64) -> Self {
        let (sin, cos) = degrees.to_radians().sin_cos();
        Self::new(cos, sin, -sin, cos, 0.0, 0.0)
    }

    /// The transform that applies `inner` first, then this one.
    pub fn then_inner(self, inner: Self) -> Self {
        Self {
            a: self.a * inner.a + self.c * inner.b,
            b: self.b * inner.a + self.d * inner.b,
            c: self.a * inner.c + self.c * inner.d,
            d: self.b * inner.c + self.d * inner.d,
            e: self.a * inner.e + self.c * inner.f + self.e,
            f: self.b * inner.e + self.d * inner.f + self.f,
        }
    }

    pub fn apply(self, (x, y): Point) -> Point {
        (
            self.a * x + self.c * y + self.e,
            self.b * x + self.d * y + self.f,
        )
    }

    fn determinant(self) -> f64 {
        self.a * self.d - self.b * self.c
    }

    pub fn invert(self) -> Option<Self> {
        let det = self.determinant();
        if !det.is_finite() || det.abs() < 1e-18 {
            return None;
        }
        Some(Self {
            a: self.d / det,
            b: -self.b / det,
            c: -self.c / det,
            d: self.a / det,
            e: (self.c * self.f - self.d * self.e) / det,
            f: (self.b * self.e - self.a * self.f) / det,
        })
    }

    /// How much lengths grow, on average over the directions.
    pub fn mean_scale(self) -> f64 {
        self.determinant().abs().sqrt()
    }

    /// How much lengths along x and along y grow.
    pub fn scales(self) -> (f64, f64) {
        (self.a.hypot(self.b), self.c.hypot(self.d))
    }

    pub fn is_finite(self) -> bool {
        [self.a, self.b, self.c, self.d, self.e, self.f]
            .iter()
            .all(|value| value.is_finite() && value.abs() < 1e12)
    }
}

pub(super) type Point = (f64, f64);

/// A rectangle by its edges.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Rect {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl Rect {
    pub fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x0: x,
            y0: y,
            x1: x + width,
            y1: y + height,
        }
    }

    pub fn width(self) -> f64 {
        self.x1 - self.x0
    }

    pub fn height(self) -> f64 {
        self.y1 - self.y0
    }

    pub fn union(self, other: Self) -> Self {
        Self {
            x0: self.x0.min(other.x0),
            y0: self.y0.min(other.y0),
            x1: self.x1.max(other.x1),
            y1: self.y1.max(other.y1),
        }
    }

    pub fn grow(self, by: f64) -> Self {
        Self {
            x0: self.x0 - by,
            y0: self.y0 - by,
            x1: self.x1 + by,
            y1: self.y1 + by,
        }
    }

    pub fn corners(self) -> [Point; 4] {
        [
            (self.x0, self.y0),
            (self.x1, self.y0),
            (self.x1, self.y1),
            (self.x0, self.y1),
        ]
    }

    /// The upright rectangle around this one once transformed.
    pub fn transformed(self, matrix: Matrix) -> Self {
        let corners = self.corners().map(|corner| matrix.apply(corner));
        around(&corners).unwrap_or(self)
    }

    /// Maps the unit square to this rectangle (`objectBoundingBox` units).
    pub fn unit_matrix(self) -> Matrix {
        Matrix::new(self.width(), 0.0, 0.0, self.height(), self.x0, self.y0)
    }
}

/// The rectangle around `points`.
pub(super) fn around(points: &[Point]) -> Option<Rect> {
    let (&(x, y), rest) = points.split_first()?;
    let start = Rect::new(x, y, 0.0, 0.0);
    Some(
        rest.iter()
            .fold(start, |rect, &(x, y)| rect.union(Rect::new(x, y, 0.0, 0.0))),
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Segment {
    Move(Point),
    Line(Point),
    Cubic(Point, Point, Point),
    Close,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Path(pub Vec<Segment>);

/// Lines through points, and whether the last joins the first.
#[derive(Clone, Debug)]
pub(super) struct Line {
    pub points: Vec<Point>,
    pub closed: bool,
}

impl Path {
    pub fn move_to(&mut self, to: Point) {
        self.0.push(Segment::Move(to));
    }

    pub fn line_to(&mut self, to: Point) {
        self.0.push(Segment::Line(to));
    }

    pub fn quad_to(&mut self, from: Point, control: Point, to: Point) {
        let toward = |end: Point| {
            (
                end.0 + (control.0 - end.0) * 2.0 / 3.0,
                end.1 + (control.1 - end.1) * 2.0 / 3.0,
            )
        };
        self.0.push(Segment::Cubic(toward(from), toward(to), to));
    }

    pub fn close(&mut self) {
        self.0.push(Segment::Close);
    }

    pub fn rect(rect: Rect) -> Self {
        let [a, b, c, d] = rect.corners();
        Self(vec![
            Segment::Move(a),
            Segment::Line(b),
            Segment::Line(c),
            Segment::Line(d),
            Segment::Close,
        ])
    }

    pub fn round_rect(rect: Rect, rx: f64, ry: f64) -> Self {
        let rx = rx.min(rect.width() / 2.0);
        let ry = ry.min(rect.height() / 2.0);
        if rx <= 0.0 || ry <= 0.0 {
            return Self::rect(rect);
        }
        let mut path = Self::default();
        let Rect { x0, y0, x1, y1 } = rect;
        path.move_to((x0 + rx, y0));
        let corner = |path: &mut Self, from: Point, to: Point| {
            path.line_to(from);
            path.arc_to(from, (rx, ry), 0.0, false, true, to);
        };
        corner(&mut path, (x1 - rx, y0), (x1, y0 + ry));
        corner(&mut path, (x1, y1 - ry), (x1 - rx, y1));
        corner(&mut path, (x0 + rx, y1), (x0, y1 - ry));
        corner(&mut path, (x0, y0 + ry), (x0 + rx, y0));
        path.close();
        path
    }

    pub fn ellipse((cx, cy): Point, rx: f64, ry: f64) -> Self {
        let mut path = Self::default();
        let quarters = [
            (cx + rx, cy),
            (cx, cy + ry),
            (cx - rx, cy),
            (cx, cy - ry),
            (cx + rx, cy),
        ];
        path.move_to(quarters[0]);
        for pair in quarters.windows(2) {
            path.arc_to(pair[0], (rx, ry), 0.0, false, true, pair[1]);
        }
        path.close();
        path
    }

    /// SVG implementation notes, "Conversion from endpoint to center
    /// parameterization", then a cubic for each quarter turn or less.
    fn arc_to(
        &mut self,
        from: Point,
        (rx, ry): Point,
        rotation: f64,
        large: bool,
        sweep: bool,
        to: Point,
    ) {
        let (mut rx, mut ry) = (rx.abs(), ry.abs());
        if from == to {
            return;
        }
        if rx == 0.0 || ry == 0.0 {
            self.line_to(to);
            return;
        }
        let (sin, cos) = rotation.to_radians().sin_cos();
        let half = ((from.0 - to.0) / 2.0, (from.1 - to.1) / 2.0);
        let x = cos * half.0 + sin * half.1;
        let y = -sin * half.0 + cos * half.1;
        let excess = (x / rx).powi(2) + (y / ry).powi(2);
        if excess > 1.0 {
            rx *= excess.sqrt();
            ry *= excess.sqrt();
        }
        let below = (rx * y).powi(2) + (ry * x).powi(2);
        let root = (((rx * ry).powi(2) - below) / below).max(0.0).sqrt();
        let root = if large == sweep { -root } else { root };
        let (ccx, ccy) = (root * rx * y / ry, -root * ry * x / rx);
        let center = (
            cos * ccx - sin * ccy + (from.0 + to.0) / 2.0,
            sin * ccx + cos * ccy + (from.1 + to.1) / 2.0,
        );
        let start = ((y - ccy) / ry).atan2((x - ccx) / rx);
        let end = ((-y - ccy) / ry).atan2((-x - ccx) / rx);
        let mut sweep_angle = end - start;
        let turn = std::f64::consts::TAU;
        if sweep && sweep_angle < 0.0 {
            sweep_angle += turn;
        } else if !sweep && sweep_angle > 0.0 {
            sweep_angle -= turn;
        }
        if !sweep_angle.is_finite() || !center.0.is_finite() || !center.1.is_finite() {
            self.line_to(to);
            return;
        }
        let count = (sweep_angle.abs() / (turn / 4.0) - 1e-9).ceil().max(1.0);
        let step = sweep_angle / count;
        let handle = 4.0 / 3.0 * (step / 4.0).tan();
        let at = |x: f64, y: f64| {
            (
                center.0 + cos * rx * x - sin * ry * y,
                center.1 + sin * rx * x + cos * ry * y,
            )
        };
        for index in 0..count as usize {
            let (s0, c0) = (start + step * index as f64).sin_cos();
            let (s1, c1) = (start + step * (index + 1) as f64).sin_cos();
            let last = index + 1 == count as usize;
            self.0.push(Segment::Cubic(
                at(c0 - handle * s0, s0 + handle * c0),
                at(c1 + handle * s1, s1 - handle * c1),
                if last { to } else { at(c1, s1) },
            ));
        }
    }

    /// Reads path data (SVG 1.1 section 8.3). After an error, what came
    /// before it is kept.
    pub fn parse(data: &str) -> Self {
        let mut path = Self::default();
        let mut numbers = Numbers::new(data);
        let (mut at, mut start) = ((0.0, 0.0), (0.0, 0.0));
        // The control point the next smooth curve mirrors, and its kind.
        let mut mirror: Option<(char, Point)> = None;
        let mut command = None;
        while let Some(next) = numbers.letter_or(command) {
            if path.0.is_empty() && !matches!(next, 'M' | 'm') {
                break;
            }
            let relative = next.is_ascii_lowercase();
            let base = if relative { at } else { (0.0, 0.0) };
            let kind = next.to_ascii_uppercase();
            let mirrored = |curve: char| match mirror {
                Some((kind, control)) if kind == curve => {
                    (2.0 * at.0 - control.0, 2.0 * at.1 - control.1)
                }
                _ => at,
            };
            let mut control = None;
            // Commands after a close start again where it led.
            if path.0.last() == Some(&Segment::Close) && !matches!(kind, 'M' | 'Z') {
                path.move_to(start);
            }
            let mut step = || -> Option<Point> {
                macro_rules! point {
                    () => {
                        (numbers.next()? + base.0, numbers.next()? + base.1)
                    };
                }
                Some(match kind {
                    'M' => {
                        let to = point!();
                        path.move_to(to);
                        start = to;
                        to
                    }
                    'L' => {
                        let to = point!();
                        path.line_to(to);
                        to
                    }
                    'H' => {
                        let to = (numbers.next()? + base.0, at.1);
                        path.line_to(to);
                        to
                    }
                    'V' => {
                        let to = (at.0, numbers.next()? + base.1);
                        path.line_to(to);
                        to
                    }
                    'C' | 'S' => {
                        let first = if kind == 'C' { point!() } else { mirrored('C') };
                        let (second, to) = (point!(), point!());
                        control = Some(('C', second));
                        path.0.push(Segment::Cubic(first, second, to));
                        to
                    }
                    'Q' | 'T' => {
                        let middle = if kind == 'Q' { point!() } else { mirrored('Q') };
                        let to = point!();
                        control = Some(('Q', middle));
                        path.quad_to(at, middle, to);
                        to
                    }
                    'A' => {
                        let radii = (numbers.next()?, numbers.next()?);
                        let rotation = numbers.next()?;
                        let (large, sweep) = (numbers.flag()?, numbers.flag()?);
                        let to = point!();
                        path.arc_to(at, radii, rotation, large, sweep, to);
                        to
                    }
                    'Z' => {
                        path.close();
                        start
                    }
                    _ => return None,
                })
            };
            let to = step();
            let Some(to) = to else { break };
            (at, mirror) = (to, control);
            command = match next {
                // Further pairs are lines.
                'M' => Some('L'),
                'm' => Some('l'),
                'Z' | 'z' => None,
                _ => Some(next),
            };
        }
        path
    }

    pub fn transform(&mut self, matrix: Matrix) {
        for segment in &mut self.0 {
            match segment {
                Segment::Move(to) | Segment::Line(to) => *to = matrix.apply(*to),
                Segment::Cubic(a, b, to) => {
                    (*a, *b, *to) = (matrix.apply(*a), matrix.apply(*b), matrix.apply(*to));
                }
                Segment::Close => {}
            }
        }
    }

    /// The exact bounding box, without any stroke.
    pub fn bounds(&self) -> Option<Rect> {
        let mut points = Vec::new();
        let mut at = (0.0, 0.0);
        for segment in &self.0 {
            match *segment {
                // A lone move draws nothing, but still counts.
                Segment::Move(to) | Segment::Line(to) => {
                    points.push(to);
                    at = to;
                }
                Segment::Cubic(a, b, to) => {
                    points.push(to);
                    for t in extremes(at.0, a.0, b.0, to.0)
                        .into_iter()
                        .chain(extremes(at.1, a.1, b.1, to.1))
                        .flatten()
                    {
                        points.push(cubic_at(at, a, b, to, t));
                    }
                    at = to;
                }
                Segment::Close => {}
            }
        }
        around(&points)
    }

    /// The path as lines, transformed, no farther than about a tenth of a
    /// pixel from its curves.
    pub fn flatten(&self, matrix: Matrix) -> Vec<Line> {
        let mut lines: Vec<Line> = Vec::new();
        let mut at = (0.0, 0.0);
        for segment in &self.0 {
            match *segment {
                Segment::Move(to) => {
                    at = matrix.apply(to);
                    lines.push(Line {
                        points: vec![at],
                        closed: false,
                    });
                }
                Segment::Line(to) => {
                    at = matrix.apply(to);
                    if let Some(line) = lines.last_mut() {
                        line.points.push(at);
                    }
                }
                Segment::Cubic(a, b, to) => {
                    let (a, b, to) = (matrix.apply(a), matrix.apply(b), matrix.apply(to));
                    if let Some(line) = lines.last_mut() {
                        // How far the curve bends bounds the error.
                        let bend = |p: Point, q: Point, r: Point| {
                            (p.0 - 2.0 * q.0 + r.0).hypot(p.1 - 2.0 * q.1 + r.1)
                        };
                        let bend = bend(at, a, b).max(bend(a, b, to));
                        let count = (bend * 0.75 / 0.08).sqrt().ceil().clamp(1.0, 500.0);
                        for step in 1..count as usize {
                            let t = step as f64 / count;
                            line.points.push(cubic_at(at, a, b, to, t));
                        }
                        line.points.push(to);
                    }
                    at = to;
                }
                Segment::Close => {
                    if let Some(line) = lines.last_mut() {
                        line.closed = true;
                        at = line.points[0];
                    }
                }
            }
        }
        lines
    }

    /// How long the path is.
    pub fn length(&self) -> f64 {
        // Followed at a scale fine enough for any size of drawing.
        let size = self.bounds().map_or(0.0, |b| b.width().max(b.height()));
        let scale = (1000.0 / size).clamp(1e-6, 1e6);
        let lines = self.flatten(Matrix::scale(scale, scale));
        lines.iter().map(length).sum::<f64>() / scale
    }

    /// The points markers go on, each with the directions of the path
    /// before and after it.
    pub fn vertices(&self) -> Vec<(Point, Option<Point>, Option<Point>)> {
        let mut vertices: Vec<(Point, Option<Point>, Option<Point>)> = Vec::new();
        let (mut at, mut start) = ((0.0, 0.0), 0);
        let direction = |from: Point, to: Point| {
            let (x, y) = (to.0 - from.0, to.1 - from.1);
            let length = x.hypot(y);
            (length > 1e-12).then(|| (x / length, y / length))
        };
        for segment in &self.0 {
            let (out, into, to) = match *segment {
                Segment::Move(to) => {
                    start = vertices.len();
                    vertices.push((to, None, None));
                    at = to;
                    continue;
                }
                Segment::Line(to) => (direction(at, to), direction(at, to), to),
                Segment::Cubic(a, b, to) => (
                    direction(at, a).or(direction(at, b)).or(direction(at, to)),
                    direction(b, to).or(direction(a, to)).or(direction(at, to)),
                    to,
                ),
                Segment::Close => {
                    let Some(&(to, _, _)) = vertices.get(start) else {
                        continue;
                    };
                    let along = direction(at, to);
                    (along, along, to)
                }
            };
            if let Some(last) = vertices.last_mut() {
                last.2 = last.2.or(out);
            }
            vertices.push((to, into, None));
            if *segment == Segment::Close {
                let first_out = vertices[start].2;
                if let Some(last) = vertices.last_mut() {
                    last.2 = first_out;
                }
                vertices[start].1 = into;
            }
            at = to;
        }
        vertices
    }
}

fn cubic_at(p0: Point, p1: Point, p2: Point, p3: Point, t: f64) -> Point {
    let u = 1.0 - t;
    let (a, b, c, d) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
    (
        a * p0.0 + b * p1.0 + c * p2.0 + d * p3.0,
        a * p0.1 + b * p1.1 + c * p2.1 + d * p3.1,
    )
}

/// Where a cubic's coordinate turns around, inside the curve.
fn extremes(p0: f64, p1: f64, p2: f64, p3: f64) -> [Option<f64>; 2] {
    let a = -p0 + 3.0 * p1 - 3.0 * p2 + p3;
    let b = 2.0 * (p0 - 2.0 * p1 + p2);
    let c = p1 - p0;
    let inside = |t: f64| (t > 0.0 && t < 1.0).then_some(t);
    if a.abs() < 1e-12 {
        return [(b != 0.0).then(|| -c / b).and_then(inside), None];
    }
    let root = b * b - 4.0 * a * c;
    if root < 0.0 {
        return [None, None];
    }
    let root = root.sqrt();
    [
        inside((-b + root) / (2.0 * a)),
        inside((-b - root) / (2.0 * a)),
    ]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cap {
    Butt,
    Round,
    Square,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Join {
    Miter,
    Round,
    Bevel,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Stroke {
    pub width: f64,
    pub cap: Cap,
    pub join: Join,
    pub miter_limit: f64,
    pub dashes: Vec<f64>,
    pub dash_offset: f64,
}

/// Dashes made at most: a tiny pattern on a long line is drawn whole.
const MAX_DASHES: f64 = 50_000.0;

/// The outline of `path` stroked in its own coordinates, transformed: to
/// be filled with the nonzero rule.
pub(super) fn stroke(path: &Path, stroke: &Stroke, matrix: Matrix) -> Vec<Line> {
    // Work in user space scaled up, so that curves are as smooth as they
    // must be once transformed.
    let scale = matrix.scales().0.max(matrix.scales().1).max(1e-9);
    let up = Matrix::scale(scale, scale);
    let mut lines = path.flatten(up);
    let radius = stroke.width / 2.0 * scale;
    let whole: f64 = stroke.dashes.iter().sum::<f64>() * scale;
    if whole > 0.0 && whole.is_finite() {
        let length: f64 = lines.iter().map(length).sum();
        if length / whole * (stroke.dashes.len() as f64) < MAX_DASHES {
            lines = lines
                .iter()
                .flat_map(|line| dash(line, stroke, scale, whole))
                .collect();
        }
    }
    let mut outline = Vec::new();
    for line in &lines {
        outline_line(line, stroke, radius, &mut outline);
    }
    let down = matrix.then_inner(Matrix::scale(1.0 / scale, 1.0 / scale));
    for line in &mut outline {
        for point in &mut line.points {
            *point = down.apply(*point);
        }
    }
    outline
}

fn length(line: &Line) -> f64 {
    let closing = line
        .closed
        .then(|| (line.points[line.points.len() - 1], line.points[0]));
    let pairs = line.points.windows(2).map(|pair| (pair[0], pair[1]));
    pairs
        .chain(closing)
        .map(|(a, b)| (b.0 - a.0).hypot(b.1 - a.1))
        .sum()
}

fn dash(line: &Line, stroke: &Stroke, scale: f64, whole: f64) -> Vec<Line> {
    // An odd list is used twice, so its gaps become dashes.
    let count = stroke.dashes.len();
    let period = if count % 2 == 1 { whole * 2.0 } else { whole };
    let mut left = (stroke.dash_offset * scale).rem_euclid(period);
    let mut index = 0;
    // A dash of no length right at the start is still drawn: its caps show.
    let dot = |index: usize, left: f64| {
        index.is_multiple_of(2) && left == 0.0 && stroke.dashes[index % count] == 0.0
    };
    while left >= stroke.dashes[index % count] * scale && !dot(index, left) {
        left -= stroke.dashes[index % count] * scale;
        index += 1;
        if index > 2 * count {
            break;
        }
    }
    let first_on = index % 2 == 0;
    let mut left = stroke.dashes[index % count] * scale - left;
    let mut dashes: Vec<Line> = Vec::new();
    let mut points = line.points.clone();
    if line.closed {
        points.push(points[0]);
    }
    let mut current = if first_on {
        vec![points[0]]
    } else {
        Vec::new()
    };
    let mut on = first_on;
    let finish = |points: Vec<Point>, dashes: &mut Vec<Line>| {
        if !points.is_empty() {
            dashes.push(Line {
                points,
                closed: false,
            });
        }
    };
    for pair in points.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        let length = (to.0 - from.0).hypot(to.1 - from.1);
        if length == 0.0 {
            continue;
        }
        let mut gone = 0.0;
        while left <= length - gone {
            gone += left;
            let at = (
                from.0 + (to.0 - from.0) * gone / length,
                from.1 + (to.1 - from.1) * gone / length,
            );
            if on {
                current.push(at);
                // A dash of no length still has a direction for its caps.
                if current.len() == 2 && current[0] == current[1] {
                    let unit = ((to.0 - from.0) / length, (to.1 - from.1) / length);
                    current[1] = (at.0 + unit.0 * 1e-6, at.1 + unit.1 * 1e-6);
                }
                finish(std::mem::take(&mut current), &mut dashes);
            } else {
                current = vec![at];
            }
            on = !on;
            index += 1;
            left = stroke.dashes[index % count] * scale;
        }
        left -= length - gone;
        if on {
            current.push(to);
        }
    }
    // A dash across the start of a closed line is one dash.
    if line.closed && on && first_on && !dashes.is_empty() {
        let first = dashes.remove(0);
        current.extend_from_slice(&first.points[1..]);
    }
    if current.len() > 1 {
        finish(current, &mut dashes);
    }
    dashes
}

/// The unit normal to the left of the way from `a` to `b`.
fn normal(a: Point, b: Point) -> Point {
    let (x, y) = (b.0 - a.0, b.1 - a.1);
    let length = x.hypot(y);
    (y / length, -x / length)
}

fn outline_line(line: &Line, stroke: &Stroke, radius: f64, out: &mut Vec<Line>) {
    let mut points: Vec<Point> = Vec::with_capacity(line.points.len());
    for &point in &line.points {
        if points
            .last()
            .is_none_or(|last| (last.0 - point.0).hypot(last.1 - point.1) > 1e-7)
        {
            points.push(point);
        }
    }
    let mut closed = line.closed;
    while closed && points.len() > 1 {
        let (first, last) = (points[0], points[points.len() - 1]);
        if (first.0 - last.0).hypot(first.1 - last.1) > 1e-7 {
            break;
        }
        points.pop();
    }
    let mut push = |points: Vec<Point>| {
        out.push(Line {
            points,
            closed: true,
        });
    };
    if points.len() < 2 {
        // A line of no length shows its caps, if it was drawn at all.
        let Some(&(x, y)) = points.first() else {
            return;
        };
        if line.points.len() < 2 && !line.closed {
            return;
        }
        match stroke.cap {
            Cap::Butt => {}
            Cap::Square => push(Rect::new(x, y, 0.0, 0.0).grow(radius).corners().to_vec()),
            Cap::Round => {
                let mut circle = Vec::new();
                arc(&mut circle, (x, y), (radius, 0.0), std::f64::consts::TAU);
                push(circle);
            }
        }
        return;
    }
    closed &= points.len() > 2;
    let count = points.len();
    let normals: Vec<Point> = (0..if closed { count } else { count - 1 })
        .map(|at| normal(points[at], points[(at + 1) % count]))
        .collect();
    // One side on the way there, the other on the way back.
    let side = |out: &mut Vec<Point>, forward: bool| {
        let sign = if forward { 1.0 } else { -1.0 };
        let segments = normals.len();
        for step in 0..segments {
            let index = if forward { step } else { segments - 1 - step };
            let (from, to) = (points[index], points[(index + 1) % count]);
            let (from, to) = if forward { (from, to) } else { (to, from) };
            let n = (
                normals[index].0 * sign * radius,
                normals[index].1 * sign * radius,
            );
            out.push((from.0 + n.0, from.1 + n.1));
            out.push((to.0 + n.0, to.1 + n.1));
            let next = if forward {
                (index + 1 < segments)
                    .then_some(index + 1)
                    .or(closed.then_some(0))
            } else {
                index.checked_sub(1).or(closed.then_some(segments - 1))
            };
            if let Some(next) = next {
                let m = (
                    normals[next].0 * sign * radius,
                    normals[next].1 * sign * radius,
                );
                join(out, to, n, m, stroke, radius);
            }
        }
    };
    let mut there = Vec::with_capacity(count * 4);
    side(&mut there, true);
    if closed {
        push(there);
        let mut back = Vec::with_capacity(count * 2);
        side(&mut back, false);
        push(back);
        return;
    }
    let cap = |out: &mut Vec<Point>, at: Point, n: Point| match stroke.cap {
        Cap::Butt => {}
        Cap::Square => {
            // Forward is the normal turned a quarter.
            let f = (-n.1, n.0);
            out.push((at.0 + n.0 + f.0, at.1 + n.1 + f.1));
            out.push((at.0 - n.0 + f.0, at.1 - n.1 + f.1));
        }
        Cap::Round => arc(out, at, n, std::f64::consts::PI),
    };
    let last = normals[normals.len() - 1];
    cap(
        &mut there,
        points[count - 1],
        (last.0 * radius, last.1 * radius),
    );
    side(&mut there, false);
    cap(
        &mut there,
        points[0],
        (-normals[0].0 * radius, -normals[0].1 * radius),
    );
    push(there);
}

/// Points on the arc around `center` from `from` (relative to it), over
/// `angle`, without its ends.
fn arc(out: &mut Vec<Point>, center: Point, from: Point, angle: f64) {
    let radius = from.0.hypot(from.1);
    // The chord strays from the arc by r·(1 - cos(step / 2)).
    let step = 2.0 * (1.0 - (0.08 / radius).min(0.5)).acos();
    let count = (angle.abs() / step).ceil().clamp(1.0, 500.0);
    for index in 1..count as usize {
        let (sin, cos) = (angle * index as f64 / count).sin_cos();
        out.push((
            center.0 + from.0 * cos - from.1 * sin,
            center.1 + from.0 * sin + from.1 * cos,
        ));
    }
}

/// Goes from offset `n` to offset `m` around the corner `at`.
fn join(out: &mut Vec<Point>, at: Point, n: Point, m: Point, stroke: &Stroke, radius: f64) {
    let cross = n.0 * m.1 - n.1 * m.0;
    let dot = n.0 * m.0 + n.1 * m.1;
    let square = radius * radius;
    if cross <= 0.0 && !(cross.abs() < 1e-9 * square && dot < 0.0) {
        // The inner side: through the corner, so the outline never cuts
        // into the stroke.
        if cross < -1e-9 * square {
            out.push(at);
        }
        return;
    }
    match stroke.join {
        Join::Round => arc(out, at, n, cross.atan2(dot).abs()),
        Join::Miter => {
            // 1 / sin(half the corner's angle), squared.
            let ratio = 2.0 * square / (square + dot);
            if square + dot > 1e-9 * square && ratio <= stroke.miter_limit * stroke.miter_limit {
                let scale = ratio / 2.0;
                out.push((at.0 + (n.0 + m.0) * scale, at.1 + (n.1 + m.1) * scale));
            }
        }
        Join::Bevel => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_data_in_every_shorthand() {
        let same = |a: &str, b: &str| assert_eq!(Path::parse(a), Path::parse(b), "{a}");
        same("M10 10h5v5H10z", "M10,10L15,10L15,15L10,15Z");
        same("m1 1 2 2", "M1 1L3 3");
        same("M.5.5-.5.5", "M0.5 0.5 L-0.5 0.5");
        same("M0 0a1 1 0 012 2", "M0 0a1,1,0,0,1,2,2");
        same("M0 0C1 1 2 1 3 0S5-1 6 0", "M0 0C1 1 2 1 3 0C4-1 5-1 6 0");
        same("M0 0L1 1zL2 2", "M0 0L1 1zM0 0L2 2");
        // What comes before an error is kept.
        same("M0 0L1 1L2 x", "M0 0L1 1");
        assert!(Path::parse("L1 1").0.is_empty());
    }

    #[test]
    fn circles_and_their_bounds() {
        let bounds = Path::ellipse((5.0, 5.0), 3.0, 2.0).bounds().unwrap();
        for (value, expected) in [(bounds.x0, 2.0), (bounds.y0, 3.0), (bounds.x1, 8.0)] {
            assert!((value - expected).abs() < 1e-3);
        }
    }

    #[test]
    fn dashes_and_strokes() {
        let line = Path::parse("M0 0H10");
        let mut style = Stroke {
            width: 2.0,
            cap: Cap::Butt,
            join: Join::Miter,
            miter_limit: 4.0,
            dashes: vec![2.0, 1.0],
            dash_offset: 0.0,
        };
        assert_eq!(stroke(&line, &style, Matrix::IDENTITY).len(), 4);
        style.dashes.clear();
        let outline = stroke(&line, &style, Matrix::IDENTITY);
        let bounds = around(&outline[0].points).unwrap();
        assert_eq!(bounds, Rect::new(0.0, -1.0, 10.0, 2.0));
    }
}
