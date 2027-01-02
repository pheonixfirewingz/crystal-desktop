//! Modular coding: whole-number channels, each value predicted from its
//! neighbours and coded in a context that a decision tree picks, after
//! reversible transforms.

use super::bits::{Bits, signed};
use super::entropy::{Codes, Symbols};
use super::invalid;
use std::io;

/// A channel's size, and how much coarser than the frame it is (as powers of
/// two; below 0 for one that is no picture, such as a palette).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Shape {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) hshift: i32,
    pub(super) vshift: i32,
}

impl Shape {
    pub(super) fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            hshift: 0,
            vshift: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
}

pub(super) struct Channel {
    pub(super) shape: Shape,
    pub(super) data: Vec<i32>,
}

impl Channel {
    fn new(shape: Shape) -> Self {
        Self {
            shape,
            data: vec![0; shape.width * shape.height],
        }
    }

    fn row(&self, y: usize) -> &[i32] {
        &self.data[y * self.shape.width..][..self.shape.width]
    }
}

/// The parameters of the weighted predictor, which corrects itself.
#[derive(Clone)]
struct Weighting {
    /// How strongly past errors count, in 32nds.
    p1: i64,
    p2: i64,
    p3: [i64; 5],
    weights: [u32; 4],
}

impl Weighting {
    fn read(bits: &mut Bits<'_>) -> Self {
        if bits.bool() {
            return Self {
                p1: 16,
                p2: 10,
                p3: [7, 7, 7, 0, 0],
                weights: [13, 12, 12, 12],
            };
        }
        let mut five = || i64::from(bits.bits(5));
        let (p1, p2) = (five(), five());
        let p3 = [five(), five(), five(), five(), five()];
        Self {
            p1,
            p2,
            p3,
            weights: std::array::from_fn(|_| bits.bits(4)),
        }
    }
}

const WEIGHTED: u8 = 6;
const PREDICTORS: u32 = 14;

#[derive(Clone, Copy, Debug)]
struct Leaf {
    cluster: u8,
    predictor: u8,
    offset: i32,
    multiplier: i32,
}

#[derive(Clone, Copy, Debug)]
enum Node {
    /// `property > value` goes to node `then`, else to the one after it.
    Split {
        property: u32,
        value: i32,
        then: u32,
    },
    Leaf(Leaf),
}

/// The decision tree and the codes its leaves choose from.
pub(super) struct Tree {
    nodes: Vec<Node>,
    codes: Codes,
}

const MAX_DEPTH: u32 = 2048;
/// Properties before those of earlier channels.
const OWN_PROPERTIES: u32 = 16;
/// The error the weighted predictor made nearby.
const WEIGHTED_ERROR: u32 = 15;

impl Tree {
    /// `max_nodes`: more are refused.
    pub(super) fn read(bits: &mut Bits<'_>, max_nodes: usize) -> io::Result<Self> {
        let codes = Codes::read(bits, 6)?;
        if codes.only_value(codes.cluster(1)).is_some_and(|v| v != 0) {
            return Err(invalid("a JPEG XL tree has no end"));
        }
        let mut symbols = Symbols::new(&codes, bits);
        let mut nodes = Vec::new();
        let mut depths = vec![0u32];
        let mut leaves = 0;
        while nodes.len() < depths.len() {
            if nodes.len() >= max_nodes {
                return Err(invalid("a JPEG XL tree is too large"));
            }
            if nodes.len() % 1024 == 0 {
                bits.check()?;
            }
            let property = symbols.read(bits, 1);
            if let Some(property) = property.checked_sub(1) {
                let depth = depths[nodes.len()] + 1;
                if depth > MAX_DEPTH {
                    return Err(invalid("a JPEG XL tree is too deep"));
                }
                nodes.push(Node::Split {
                    property,
                    value: symbols.read_signed(bits, 0),
                    then: depths.len() as u32,
                });
                depths.extend([depth; 2]);
                continue;
            }
            let predictor = symbols.read(bits, 2);
            if predictor >= PREDICTORS {
                return Err(invalid("a JPEG XL predictor is unknown"));
            }
            let offset = symbols.read_signed(bits, 3);
            let shift = symbols.read(bits, 4);
            let factor = symbols.read(bits, 5);
            if shift > 30 || factor > (1 << (31 - shift)) - 2 {
                return Err(invalid("a JPEG XL multiplier is too large"));
            }
            nodes.push(Node::Leaf(Leaf {
                cluster: 0,
                predictor: predictor as u8,
                offset,
                multiplier: ((factor + 1) << shift) as i32,
            }));
            leaves += 1;
        }
        symbols.finish(bits)?;
        let codes = Codes::read(bits, leaves)?;
        let mut context = 0;
        for node in &mut nodes {
            if let Node::Leaf(leaf) = node {
                leaf.cluster = codes.cluster(context);
                context += 1;
            }
        }
        Ok(Self { nodes, codes })
    }

    /// The part of the tree one channel can reach. `earlier` is the number of
    /// channels before it that it may look at.
    fn prune(&self, channel: usize, stream: usize, earlier: usize) -> Vec<Node> {
        let known = |property: u32| match property {
            0 => Some(channel as i32),
            1 => Some(stream as i32),
            _ if property >= OWN_PROPERTIES
                && (property - OWN_PROPERTIES) as usize / 4 >= earlier =>
            {
                Some(0)
            }
            _ => None,
        };
        let reach = |mut at: u32| loop {
            let node = self.nodes[at as usize];
            if let Node::Split {
                property,
                value,
                then,
            } = node
                && let Some(actual) = known(property)
            {
                at = then + u32::from(actual <= value);
            } else {
                return node;
            }
        };
        let mut nodes = vec![reach(0)];
        let mut at = 0;
        while at < nodes.len() {
            let next = nodes.len() as u32;
            if let Node::Split { then, .. } = &mut nodes[at] {
                let old = *then;
                *then = next;
                nodes.push(reach(old));
                nodes.push(reach(old + 1));
            }
            at += 1;
        }
        nodes
    }
}

#[derive(Clone, Copy, Debug)]
struct Squeeze {
    horizontal: bool,
    in_place: bool,
    begin: usize,
    count: usize,
}

#[derive(Debug)]
enum Transform {
    Colors {
        begin: usize,
        kind: u32,
    },
    Palette {
        begin: usize,
        count: usize,
        colors: usize,
        deltas: usize,
        predictor: u8,
    },
    Squeeze(Vec<Squeeze>),
}

/// The most channels a picture may have after its transforms.
const MAX_CHANNELS: usize = 1 << 16;
const MAX_TRANSFORMS: u32 = 512;
/// The most values in a palette.
const MAX_PALETTE: usize = 1 << 24;

fn read_channel_number(bits: &mut Bits<'_>) -> usize {
    bits.u32([(0, 3), (8, 6), (72, 10), (1096, 13)]) as usize
}

impl Transform {
    fn read(bits: &mut Bits<'_>) -> io::Result<Self> {
        match bits.bits(2) {
            0 => Ok(Self::Colors {
                begin: read_channel_number(bits),
                kind: bits.u32([(6, 0), (0, 2), (2, 4), (10, 6)]),
            }),
            1 => {
                let begin = read_channel_number(bits);
                let count = bits.u32([(1, 0), (3, 0), (4, 0), (1, 13)]) as usize;
                let colors = bits.u32([(0, 8), (256, 10), (1280, 12), (5376, 16)]) as usize;
                let deltas = bits.u32([(0, 0), (1, 8), (257, 10), (1281, 16)]) as usize;
                let predictor = bits.bits(4);
                if predictor >= PREDICTORS {
                    return Err(invalid("a JPEG XL predictor is unknown"));
                }
                if colors * count > MAX_PALETTE {
                    return Err(invalid("a JPEG XL palette is too large"));
                }
                Ok(Self::Palette {
                    begin,
                    count,
                    colors,
                    deltas,
                    predictor: predictor as u8,
                })
            }
            2 => {
                let steps = bits.u32([(0, 0), (1, 4), (9, 6), (41, 8)]);
                Ok(Self::Squeeze(
                    (0..steps)
                        .map(|_| Squeeze {
                            horizontal: bits.bool(),
                            in_place: bits.bool(),
                            begin: read_channel_number(bits),
                            count: bits.u32([(1, 0), (2, 0), (3, 0), (4, 4)]) as usize,
                        })
                        .collect(),
                ))
            }
            _ => Err(invalid("a JPEG XL transform is unknown")),
        }
    }

    /// What the transform makes of the channels' shapes. `meta` counts those
    /// at the start that are no picture.
    fn apply(&mut self, shapes: &mut Vec<Shape>, meta: &mut usize) -> io::Result<()> {
        let wrong = || invalid("a JPEG XL transform does not fit its channels");
        let alike = |shapes: &[Shape]| {
            shapes
                .iter()
                .all(|s| (s.width, s.height) == (shapes[0].width, shapes[0].height))
        };
        match self {
            &mut Self::Colors { begin, .. } => {
                if !alike(shapes.get(begin..begin + 3).ok_or_else(wrong)?) {
                    return Err(wrong());
                }
            }
            &mut Self::Palette {
                begin,
                count,
                colors,
                ..
            } => {
                let end = begin + count;
                if !alike(shapes.get(begin..end).ok_or_else(wrong)?) {
                    return Err(wrong());
                }
                if begin < *meta {
                    if end > *meta {
                        return Err(wrong());
                    }
                    *meta = *meta + 2 - count;
                } else {
                    *meta += 1;
                }
                shapes.drain(begin + 1..end);
                shapes.insert(
                    0,
                    Shape {
                        width: colors,
                        height: count,
                        hshift: -1,
                        vshift: -1,
                    },
                );
            }
            Self::Squeeze(steps) => {
                if steps.is_empty() {
                    *steps = default_squeeze(shapes, *meta).ok_or_else(wrong)?;
                }
                for step in steps {
                    let end = step.begin + step.count;
                    if end > shapes.len() || shapes.len() + step.count > MAX_CHANNELS {
                        return Err(wrong());
                    }
                    if step.begin < *meta {
                        if !step.in_place || end > *meta {
                            return Err(wrong());
                        }
                        *meta += step.count;
                    }
                    let mut residuals = Vec::with_capacity(step.count);
                    for shape in &mut shapes[step.begin..end] {
                        if shape.is_empty() || shape.hshift > 30 || shape.vshift > 30 {
                            return Err(wrong());
                        }
                        let mut residual = *shape;
                        let (side, rest) = if step.horizontal {
                            (&mut shape.width, &mut residual.width)
                        } else {
                            (&mut shape.height, &mut residual.height)
                        };
                        *rest = *side / 2;
                        *side = side.div_ceil(2);
                        for shape in [&mut *shape, &mut residual] {
                            let shift = if step.horizontal {
                                &mut shape.hshift
                            } else {
                                &mut shape.vshift
                            };
                            if *shift >= 0 {
                                *shift += 1;
                            }
                        }
                        residuals.push(residual);
                    }
                    let at = if step.in_place { end } else { shapes.len() };
                    shapes.splice(at..at, residuals);
                }
            }
        }
        Ok(())
    }

    fn undo(&self, channels: &mut Vec<Channel>, depth: u32, weighting: &Weighting) {
        match *self {
            Self::Colors { begin, kind } => {
                if let [a, b, c] = &mut channels[begin..begin + 3] {
                    undo_colors(kind, &mut a.data, &mut b.data, &mut c.data);
                }
            }
            Self::Palette {
                begin,
                count,
                deltas,
                predictor,
                ..
            } => {
                let palette = channels.remove(0);
                // The palette stood before the channel of indexes.
                let indexes = channels.remove(begin);
                let predictor = (predictor, weighting);
                let filled = undo_palette(&palette, indexes, deltas, predictor, depth);
                debug_assert_eq!(filled.len(), count);
                channels.splice(begin..begin, filled);
            }
            Self::Squeeze(ref steps) => {
                for step in steps.iter().rev() {
                    let end = step.begin + step.count;
                    let at = if step.in_place {
                        end
                    } else {
                        channels.len() - step.count
                    };
                    let residuals: Vec<Channel> = channels.drain(at..at + step.count).collect();
                    for (channel, residual) in channels[step.begin..end].iter_mut().zip(residuals) {
                        *channel = if step.horizontal {
                            unsqueeze_across(channel, &residual)
                        } else {
                            unsqueeze_down(channel, &residual)
                        };
                    }
                }
            }
        }
    }
}

/// The steps an empty list stands for: chroma halved once, then everything
/// halved until it is at most 8 on both sides.
fn default_squeeze(shapes: &[Shape], meta: usize) -> Option<Vec<Squeeze>> {
    let first = *shapes.get(meta)?;
    let (mut width, mut height) = (first.width, first.height);
    let mut steps = Vec::new();
    let count = shapes.len() - meta;
    if count >= 3 && (shapes[meta + 1].width, shapes[meta + 1].height) == (width, height) {
        for horizontal in [true, false] {
            steps.push(Squeeze {
                horizontal,
                in_place: false,
                begin: meta + 1,
                count: 2,
            });
        }
    }
    let step = |horizontal| Squeeze {
        horizontal,
        in_place: true,
        begin: meta,
        count,
    };
    if height >= width && height > 8 {
        steps.push(step(false));
        height = height.div_ceil(2);
    }
    while width > 8 || height > 8 {
        if width > 8 {
            steps.push(step(true));
            width = width.div_ceil(2);
        }
        if height > 8 {
            steps.push(step(false));
            height = height.div_ceil(2);
        }
    }
    Some(steps)
}

/// Where a modular picture is within a frame.
#[derive(Clone, Copy)]
pub(super) struct Stream<'t> {
    /// The tree of the whole frame.
    pub(super) shared: Option<&'t Tree>,
    /// The bits of a sample, for palettes.
    pub(super) depth: u32,
    /// Its number, which trees may ask for.
    pub(super) number: usize,
}

impl Stream<'_> {
    /// The `steps`th after this.
    pub(super) fn after(self, steps: usize) -> Self {
        Self {
            number: self.number + steps,
            ..self
        }
    }

    /// Reads a whole picture: header, values, and transforms undone.
    pub(super) fn read(self, bits: &mut Bits<'_>, shapes: Vec<Shape>) -> io::Result<Vec<Channel>> {
        if shapes.is_empty() {
            return Ok(Vec::new());
        }
        let mut picture = Modular::read_header(bits, self, shapes)?;
        let all = picture.channels.len();
        picture.read_channels(bits, self.shared, all)?;
        Ok(picture.finish())
    }
}

/// A picture of channels, some or all of whose values are still to be read.
pub(super) struct Modular {
    /// The channels as they are coded.
    pub(super) channels: Vec<Channel>,
    transforms: Vec<Transform>,
    weighting: Weighting,
    /// The tree of this picture alone, if it does not use the shared one.
    own_tree: Option<Tree>,
    pub(super) meta: usize,
    depth: u32,
    stream: usize,
}

impl Modular {
    /// Reads the header of a picture made of `shapes`.
    pub(super) fn read_header(
        bits: &mut Bits<'_>,
        stream: Stream<'_>,
        mut shapes: Vec<Shape>,
    ) -> io::Result<Self> {
        let uses_shared = bits.bool();
        if uses_shared && stream.shared.is_none() {
            return Err(invalid("a JPEG XL tree is missing"));
        }
        let weighting = Weighting::read(bits);
        let count = bits.u32([(0, 0), (1, 0), (2, 4), (18, 8)]);
        if count > MAX_TRANSFORMS {
            return Err(invalid("too many JPEG XL transforms"));
        }
        let mut meta = 0;
        let mut transforms = Vec::new();
        for _ in 0..count {
            let mut transform = Transform::read(bits)?;
            bits.check()?;
            transform.apply(&mut shapes, &mut meta)?;
            transforms.push(transform);
        }
        let own_tree = if uses_shared {
            None
        } else {
            let values: usize = shapes.iter().map(|s| s.width * s.height).sum();
            Some(Tree::read(bits, (1024 + values).min(1 << 20))?)
        };
        bits.check()?;
        Ok(Self {
            channels: shapes.into_iter().map(Channel::new).collect(),
            transforms,
            weighting,
            own_tree,
            meta,
            depth: stream.depth,
            stream: stream.number,
        })
    }

    /// Reads the values of the first `count` channels.
    pub(super) fn read_channels(
        &mut self,
        bits: &mut Bits<'_>,
        shared: Option<&Tree>,
        count: usize,
    ) -> io::Result<()> {
        let tree = self
            .own_tree
            .as_ref()
            .or(shared)
            .ok_or_else(|| invalid("a JPEG XL tree is missing"))?;
        let mut symbols = Symbols::new(&tree.codes, bits);
        let channels = &mut self.channels[..count];
        let widest = channels
            .iter()
            .filter(|channel| !channel.shape.is_empty())
            .map(|channel| channel.shape.width)
            .max()
            .unwrap_or(0) as u32;
        let mut scratch = Scratch::default();
        for at in 0..channels.len() {
            let (before, rest) = channels.split_at_mut(at);
            let channel = &mut rest[0];
            if channel.shape.is_empty() {
                continue;
            }
            let alike = before
                .iter()
                .rev()
                .filter(|earlier| earlier.shape == channel.shape);
            let earlier: Vec<&Channel> = alike.collect();
            let nodes = tree.prune(at, self.stream, earlier.len());
            let mut reader = Reader {
                symbols: &mut symbols,
                widest,
                nodes: &nodes,
                earlier: &earlier,
                weighting: &self.weighting,
                scratch: &mut scratch,
            };
            reader.channel(bits, channel)?;
        }
        symbols.finish(bits)
    }

    /// Undoes the transforms, once every channel is read.
    pub(super) fn finish(self) -> Vec<Channel> {
        let mut channels = self.channels;
        for transform in self.transforms.iter().rev() {
            transform.undo(&mut channels, self.depth, &self.weighting);
        }
        channels
    }
}

/// The values around one: above, left, and so on.
#[derive(Clone, Copy, Default)]
struct Around {
    w: i32,
    n: i32,
    nw: i32,
    ne: i32,
    nn: i32,
    ww: i32,
    nee: i32,
}

impl Around {
    /// `above`: the rows one and two up, empty where there are none.
    #[inline(always)]
    fn new(row: &[i32], above: &[i32], above2: &[i32], x: usize) -> Self {
        if x >= 2 && x + 2 < above.len() && x < above2.len() {
            return Self {
                w: row[x - 1],
                n: above[x],
                nw: above[x - 1],
                ne: above[x + 1],
                nn: above2[x],
                ww: row[x - 2],
                nee: above[x + 2],
            };
        }
        let w = match (x, above.first()) {
            (1.., _) => row[x - 1],
            (0, Some(&n)) => n,
            (0, None) => 0,
        };
        let n = above.get(x).copied().unwrap_or(w);
        let nw = if x > 0 {
            above.get(x - 1).copied().unwrap_or(w)
        } else {
            w
        };
        let ne = above.get(x + 1).copied().unwrap_or(n);
        Self {
            w,
            n,
            nw,
            ne,
            nn: above2.get(x).copied().unwrap_or(n),
            ww: if x > 1 { row[x - 2] } else { w },
            nee: above.get(x + 2).copied().unwrap_or(ne),
        }
    }
}

#[inline(always)]
fn gradient(n: i32, w: i32, nw: i32) -> i32 {
    let (low, high) = (n.min(w), n.max(w));
    (i64::from(n) + i64::from(w) - i64::from(nw)).clamp(i64::from(low), i64::from(high)) as i32
}

/// `weighted`: what the weighted predictor says, in eighths.
#[inline(always)]
fn predict(predictor: u8, near: &Around, weighted: i64) -> i32 {
    let mean = |a: i32, b: i32| ((i64::from(a) + i64::from(b)) / 2) as i32;
    match predictor {
        0 => 0,
        1 => near.w,
        2 => near.n,
        3 => mean(near.w, near.n),
        4 => {
            if near.n.abs_diff(near.nw) < near.w.abs_diff(near.nw) {
                near.w
            } else {
                near.n
            }
        }
        5 => gradient(near.n, near.w, near.nw),
        WEIGHTED => ((weighted + 3) >> 3) as i32,
        7 => near.ne,
        8 => near.nw,
        9 => near.ww,
        10 => mean(near.w, near.nw),
        11 => mean(near.n, near.nw),
        12 => mean(near.n, near.ne),
        _ => {
            let [w, n, ne, nn, ww, nee] =
                [near.w, near.n, near.ne, near.nn, near.ww, near.nee].map(i64::from);
            ((6 * n - 2 * nn + 7 * w + ww + nee + 3 * ne + 8) / 16) as i32
        }
    }
}

/// The state of the weighted predictor over one channel: for the row above,
/// and as it goes for this one, the errors it and its four parts made.
#[derive(Default)]
struct Weighted {
    errors: Vec<i32>,
    part_errors: Vec<[u32; 4]>,
    left_error: i64,
    north_west_error: i64,
    /// Sums of the parts' errors at the upper left and two left, and above
    /// and to the left.
    outer: [u32; 4],
    inner: [u32; 4],
    parts: [i64; 4],
    prediction: i64,
    largest_error: i32,
}

/// `2^24 / n`, for division by multiplying.
const INVERSE: [u32; 65] = {
    let mut table = [0; 65];
    let mut n = 1;
    while n <= 64 {
        table[n as usize] = (1 << 24) / n;
        n += 1;
    }
    table
};

impl Weighted {
    fn start(&mut self, width: usize) {
        self.errors.clear();
        self.errors.resize(width, 0);
        self.part_errors.clear();
        self.part_errors.resize(width, [0; 4]);
        self.start_row();
    }

    fn start_row(&mut self) {
        self.left_error = 0;
        self.north_west_error = i64::from(self.errors[0]);
        self.inner = self.part_errors[0];
        self.outer = self.inner;
    }

    #[inline(always)]
    fn predict(&mut self, options: &Weighting, near: &Around, x: usize) {
        let [w, n, nw, ne, nn] =
            [near.w, near.n, near.nw, near.ne, near.nn].map(|value| i64::from(value) * 8);
        let last = x + 1 >= self.errors.len();
        let error_w = self.left_error;
        let error_nw = self.north_west_error;
        let error_n = i64::from(self.errors[x]);
        let (error_ne, right) = if last {
            (error_n, self.inner)
        } else {
            (i64::from(self.errors[x + 1]), self.part_errors[x + 1])
        };
        let [a, b, c, d, e] = options.p3;
        self.parts = [
            w + ne - n,
            n - (((error_w + error_n + error_ne) * options.p1) >> 5),
            w - (((error_w + error_n + error_nw) * options.p2) >> 5),
            n - ((error_nw * a + error_n * b + error_ne * c + (nn - n) * d + (nw - w) * e) >> 5),
        ];
        let mut weights: [u32; 4] = std::array::from_fn(|part| {
            let error = self.outer[part]
                .wrapping_add(self.inner[part])
                .wrapping_add(right[part]);
            let shift = ((u64::from(error) + 1) >> 5).checked_ilog2().unwrap_or(0);
            let share = INVERSE[(error >> shift) as usize + 1];
            4 + ((options.weights[part] * share) >> shift)
        });
        let shift = (weights.iter().sum::<u32>() >> 4).ilog2();
        for weight in &mut weights {
            *weight >>= shift;
        }
        let total: u32 = weights.iter().sum();
        let sum: i64 = self
            .parts
            .iter()
            .zip(weights)
            .map(|(&part, weight)| part * i64::from(weight))
            .sum();
        let sum = sum + i64::from(total >> 1) - 1;
        self.prediction = (sum * i64::from(INVERSE[total as usize])) >> 24;
        if (error_n ^ error_w) | (error_n ^ error_nw) <= 0 {
            self.prediction = self.prediction.clamp(n.min(w).min(ne), n.max(w).max(ne));
        }
        let mut largest = error_w;
        for error in [error_n, error_nw, error_ne] {
            if error.abs() > largest.abs() {
                largest = error;
            }
        }
        self.largest_error = largest as i32;
        self.north_west_error = error_n;
        self.outer = self.inner;
        self.inner = right;
    }

    /// Learns the value that was really there.
    #[inline(always)]
    fn learn(&mut self, value: i32, x: usize) {
        let value = i64::from(value) * 8;
        let error = self.prediction - value;
        let errors = self
            .parts
            .map(|part| ((part.abs_diff(value) + 3) >> 3) as u32);
        self.left_error = i64::from(error as i32);
        self.errors[x] = error as i32;
        self.part_errors[x] = errors;
        for (sum, error) in self.inner.iter_mut().zip(errors) {
            *sum = sum.wrapping_add(error);
        }
    }
}

#[derive(Default)]
struct Scratch {
    weighted: Weighted,
}

/// Reads one channel.
struct Reader<'a, 'c> {
    symbols: &'a mut Symbols<'c>,
    widest: u32,
    nodes: &'a [Node],
    earlier: &'a [&'a Channel],
    weighting: &'a Weighting,
    scratch: &'a mut Scratch,
}

impl Reader<'_, '_> {
    fn channel(&mut self, bits: &mut Bits<'_>, channel: &mut Channel) -> io::Result<()> {
        let width = channel.shape.width;
        if let &[Node::Leaf(leaf)] = self.nodes
            && leaf.predictor != WEIGHTED
        {
            return for_rows(&mut channel.data, width, |_, row, above, above2| {
                self.plain_row(bits, leaf, row, above, above2);
                bits.check()
            });
        }
        let weighted = self.nodes.iter().any(|node| match node {
            Node::Split { property, .. } => *property == WEIGHTED_ERROR,
            Node::Leaf(leaf) => leaf.predictor == WEIGHTED,
        });
        if weighted {
            self.scratch.weighted.start(width);
        }
        for_rows(&mut channel.data, width, |y, row, above, above2| {
            if weighted {
                self.tree_row::<true>(bits, y, row, above, above2);
            } else {
                self.tree_row::<false>(bits, y, row, above, above2);
            }
            bits.check()
        })
    }

    /// A row that all goes to one leaf.
    fn plain_row(
        &mut self,
        bits: &mut Bits<'_>,
        leaf: Leaf,
        row: &mut [i32],
        above: &[i32],
        above2: &[i32],
    ) {
        let residual = |symbols: &mut Symbols<'_>, bits: &mut Bits<'_>| {
            signed(symbols.read_cluster(bits, leaf.cluster, self.widest))
                .wrapping_mul(leaf.multiplier)
                .wrapping_add(leaf.offset)
        };
        if leaf.predictor == 0 {
            for value in row {
                *value = residual(self.symbols, bits);
            }
            return;
        }
        if leaf.predictor == 5 && above.len() == row.len() {
            let mut w = above[0];
            let mut nw = w;
            for (value, &n) in row.iter_mut().zip(above) {
                *value = residual(self.symbols, bits).wrapping_add(gradient(n, w, nw));
                (w, nw) = (*value, n);
            }
            return;
        }
        for x in 0..row.len() {
            let near = Around::new(row, above, above2, x);
            row[x] = residual(self.symbols, bits).wrapping_add(predict(leaf.predictor, &near, 0));
        }
    }

    fn tree_row<const WEIGH: bool>(
        &mut self,
        bits: &mut Bits<'_>,
        y: usize,
        row: &mut [i32],
        above: &[i32],
        above2: &[i32],
    ) {
        let weighted = &mut self.scratch.weighted;
        if WEIGH {
            weighted.start_row();
        }
        let mut before = 0;
        for x in 0..row.len() {
            let near = Around::new(row, above, above2, x);
            if WEIGH {
                weighted.predict(self.weighting, &near, x);
            }
            let slope = near.w.wrapping_sub(near.nw);
            let plane = slope.wrapping_add(near.n);
            let mut at = 0;
            let leaf = loop {
                let (property, value, then) = match self.nodes[at] {
                    Node::Leaf(leaf) => break leaf,
                    Node::Split {
                        property,
                        value,
                        then,
                    } => (property, value, then),
                };
                let actual = match property {
                    2 => y as i32,
                    3 => x as i32,
                    4 => near.n.wrapping_abs(),
                    5 => near.w.wrapping_abs(),
                    6 => near.n,
                    7 => near.w,
                    8 => near.w.wrapping_sub(before),
                    9 => plane,
                    10 => slope,
                    11 => near.nw.wrapping_sub(near.n),
                    12 => near.n.wrapping_sub(near.ne),
                    13 => near.n.wrapping_sub(near.nn),
                    14 => near.w.wrapping_sub(near.ww),
                    WEIGHTED_ERROR => weighted.largest_error,
                    _ => earlier_property(self.earlier, property - OWN_PROPERTIES, x, y),
                };
                at = then as usize + usize::from(actual <= value);
            };
            before = plane;
            let residual = signed(self.symbols.read_cluster(bits, leaf.cluster, self.widest))
                .wrapping_mul(leaf.multiplier)
                .wrapping_add(leaf.offset);
            let value = residual.wrapping_add(predict(leaf.predictor, &near, weighted.prediction));
            row[x] = value;
            if WEIGH {
                weighted.learn(value, x);
            }
        }
    }
}

/// Calls `visit` with the number of each row, the row, and those one and two
/// above it.
fn for_rows(
    data: &mut [i32],
    width: usize,
    mut visit: impl FnMut(usize, &mut [i32], &[i32], &[i32]) -> io::Result<()>,
) -> io::Result<()> {
    let (mut above, mut above2): (&[i32], &[i32]) = (&[], &[]);
    for (y, row) in data.chunks_exact_mut(width).enumerate() {
        visit(y, row, above, above2)?;
        above2 = above;
        above = row;
    }
    Ok(())
}

/// What a tree may ask of an earlier channel of the same size: four
/// properties each.
fn earlier_property(earlier: &[&Channel], property: u32, x: usize, y: usize) -> i32 {
    let Some(channel) = earlier.get(property as usize / 4) else {
        return 0;
    };
    let row = channel.row(y);
    let value = row[x];
    match property % 4 {
        0 => return value.wrapping_abs(),
        1 => return value,
        _ => {}
    }
    let guess = match (x, y) {
        (0, 0) => 0,
        (0, _) => channel.row(y - 1)[0],
        (_, 0) => row[x - 1],
        _ => {
            let above = channel.row(y - 1);
            gradient(above[x], row[x - 1], above[x - 1])
        }
    };
    if property % 4 == 2 {
        value.abs_diff(guess) as i32
    } else {
        value.wrapping_sub(guess)
    }
}

/// Undoes one of the reversible colour transforms: six orders of the
/// channels, seven ways to take one from another.
fn undo_colors(kind: u32, first: &mut [i32], second: &mut [i32], third: &mut [i32]) {
    let (order, way) = (kind / 7 % 6, kind % 7);
    for ((a, b), c) in first.iter_mut().zip(second).zip(third) {
        let (x, mut y, mut z) = (*a, *b, *c);
        let out = if way == 6 {
            let base = x.wrapping_sub(z >> 1);
            let green = z.wrapping_add(base);
            let blue = base.wrapping_sub(y >> 1);
            [blue.wrapping_add(y), green, blue]
        } else {
            if way & 1 == 1 {
                z = z.wrapping_add(x);
            }
            match way >> 1 {
                1 => y = y.wrapping_add(x),
                2 => y = y.wrapping_add(x.wrapping_add(z) >> 1),
                _ => {}
            }
            [x, y, z]
        };
        [*a, *b, *c] = match order {
            0 => out,
            1 => [out[2], out[0], out[1]],
            2 => [out[1], out[2], out[0]],
            3 => [out[0], out[2], out[1]],
            4 => [out[1], out[0], out[2]],
            _ => [out[2], out[1], out[0]],
        };
    }
}

/// The differences negative palette indexes stand for. Those after the first
/// come with either sign.
#[rustfmt::skip]
const DELTAS: [[i16; 3]; 72] = [
    [0, 0, 0], [4, 4, 4], [11, 0, 0], [0, 0, -13], [0, -12, 0], [-10, -10, -10],
    [-18, -18, -18], [-27, -27, -27], [-18, -18, 0], [0, 0, -32], [-32, 0, 0], [-37, -37, -37],
    [0, -32, -32], [24, 24, 45], [50, 50, 50], [-45, -24, -24], [-24, -45, -45], [0, -24, -24],
    [-34, -34, 0], [-24, 0, -24], [-45, -45, -24], [64, 64, 64], [-32, 0, -32], [0, -32, 0],
    [-32, 0, 32], [-24, -45, -24], [45, 24, 45], [24, -24, -45], [-45, -24, 24], [80, 80, 80],
    [64, 0, 0], [0, 0, -64], [0, -64, -64], [-24, -24, 45], [96, 96, 96], [64, 64, 0],
    [45, -24, -24], [34, -34, 0], [112, 112, 112], [24, -45, -45], [45, 45, -24], [0, -32, 32],
    [24, -24, 45], [0, 96, 96], [45, -24, 24], [24, -45, -24], [-24, -45, 24], [0, -64, 0],
    [96, 0, 0], [128, 128, 128], [64, 0, 64], [144, 144, 144], [96, 96, 0], [-36, -36, 36],
    [45, -24, -45], [45, -45, -24], [0, 0, -96], [0, 128, 128], [0, 96, 0], [45, 24, -45],
    [-128, 0, 0], [24, -45, 24], [-45, 24, -45], [64, 0, -64], [64, -64, -64], [96, 0, 96],
    [45, -45, 24], [24, 45, -45], [64, 64, -64], [128, 128, 0], [0, 0, -128], [-24, 45, -45],
];

/// The value an index outside the palette has in channel `c`.
fn implied_color(index: i32, colors: i32, c: usize, depth: u32) -> i32 {
    let depth = depth.min(24);
    if index < 0 {
        // Of the deltas, only three channels have one.
        if c >= 3 {
            return 0;
        }
        let index = (!index % 143) as usize;
        let mut value = i32::from(DELTAS[(index + 1) >> 1][c]);
        if index & 1 == 0 {
            value = -value;
        }
        return value << (depth.max(8) - 8);
    }
    let top = (1i64 << depth) - 1;
    let index = i64::from(index - colors);
    let value = if index < 64 {
        // A cube of four levels a side …
        ((index >> (2 * c).min(63)) % 4) * top / 4 + (1 << depth.saturating_sub(3))
    } else {
        // … and one of five.
        let digit = (index - 64) / 5i64.checked_pow(c as u32).unwrap_or(i64::MAX) % 5;
        digit * top / 4
    };
    value as i32
}

/// The channels a palette and its indexes stand for. Indexes below `deltas`
/// give differences from a prediction.
fn undo_palette(
    palette: &Channel,
    indexes: Channel,
    deltas: usize,
    (predictor, weighting): (u8, &Weighting),
    depth: u32,
) -> Vec<Channel> {
    let shape = indexes.shape;
    let (colors, count) = (palette.shape.width as i32, palette.shape.height);
    let is_delta = |index: i32| index < deltas as i32;
    let any_delta = indexes.data.iter().any(|&index| is_delta(index));
    let mut channels: Vec<Channel> = Vec::with_capacity(count);
    // The channel of indexes is used again for the last of the colours.
    let mut indexes = Some(indexes);
    for c in 0..count {
        let entries = palette.row(c);
        let color = |index: i32| {
            if (0..colors).contains(&index) {
                entries[index as usize]
            } else {
                implied_color(index, colors, c, depth)
            }
        };
        let Some(source) = &indexes else { break };
        let mut data = if c + 1 == count && !any_delta {
            let mut data = indexes
                .take()
                .map(|channel| channel.data)
                .unwrap_or_default();
            for value in &mut data {
                *value = color(*value);
            }
            data
        } else {
            source.data.iter().map(|&index| color(index)).collect()
        };
        if any_delta && !shape.is_empty() {
            let Some(source) = &indexes else { break };
            let mut weighted = Weighted::default();
            let weigh = predictor == WEIGHTED;
            if weigh {
                weighted.start(shape.width);
            }
            let added = for_rows(&mut data, shape.width, |y, row, above, above2| {
                if weigh {
                    weighted.start_row();
                }
                for (x, &index) in source.row(y).iter().enumerate() {
                    let near = Around::new(row, above, above2, x);
                    if weigh {
                        weighted.predict(weighting, &near, x);
                    }
                    if is_delta(index) {
                        let guess = predict(predictor, &near, weighted.prediction);
                        row[x] = row[x].wrapping_add(guess);
                    }
                    if weigh {
                        weighted.learn(row[x], x);
                    }
                }
                Ok(())
            });
            debug_assert!(added.is_ok());
        }
        channels.push(Channel { shape, data });
    }
    channels
}

/// How much two halves of a value differ if the picture is smooth there:
/// `a` lies before, `b` is their mean, `c` lies after.
#[inline(always)]
fn tendency(a: i32, b: i32, c: i32) -> i32 {
    let (a, b, c) = (i64::from(a), i64::from(b), i64::from(c));
    let mut step = 0;
    if a >= b && b >= c {
        step = (4 * a - 3 * c - b + 6) / 12;
        if step - (step & 1) > 2 * (a - b) {
            step = 2 * (a - b) + 1;
        }
        if step + (step & 1) > 2 * (b - c) {
            step = 2 * (b - c);
        }
    } else if a <= b && b <= c {
        step = (4 * a - 3 * c - b - 6) / 12;
        if step + (step & 1) < 2 * (a - b) {
            step = 2 * (a - b) - 1;
        }
        if step - (step & 1) < 2 * (b - c) {
            step = 2 * (b - c);
        }
    }
    step as i32
}

/// The two values with a given mean and difference.
#[inline(always)]
fn halves(mean: i32, residual: i32, before: i32, after: i32) -> (i32, i32) {
    let difference = residual.wrapping_add(tendency(before, mean, after));
    let first = mean.wrapping_add(difference / 2);
    (first, first.wrapping_sub(difference))
}

/// Puts a channel together from the means and differences of its columns.
fn unsqueeze_across(means: &Channel, residuals: &Channel) -> Channel {
    let mut shape = means.shape;
    shape.width += residuals.shape.width;
    if shape.hshift > 0 {
        shape.hshift -= 1;
    }
    let mut out = Channel::new(shape);
    for (y, row) in out.data.chunks_exact_mut(shape.width).enumerate() {
        let (means, residuals) = (means.row(y), residuals.row(y));
        let mut before = means[0];
        for (x, (pair, &residual)) in row.chunks_exact_mut(2).zip(residuals).enumerate() {
            let after = means.get(x + 1).copied().unwrap_or(means[x]);
            (pair[0], pair[1]) = halves(means[x], residual, before, after);
            before = pair[1];
        }
        if shape.width % 2 == 1 {
            row[shape.width - 1] = means[shape.width / 2];
        }
    }
    out
}

/// Puts a channel together from the means and differences of its rows.
fn unsqueeze_down(means: &Channel, residuals: &Channel) -> Channel {
    let mut shape = means.shape;
    shape.height += residuals.shape.height;
    if shape.vshift > 0 {
        shape.vshift -= 1;
    }
    let width = shape.width;
    let mut out = Channel::new(shape);
    let mut before = means.row(0).to_vec();
    for (y, pair) in out.data.chunks_mut(2 * width).enumerate() {
        let mean = means.row(y);
        if pair.len() < 2 * width {
            pair.copy_from_slice(mean);
            break;
        }
        let after = if y + 1 < means.shape.height {
            means.row(y + 1)
        } else {
            mean
        };
        let residual = residuals.row(y);
        let (first, second) = pair.split_at_mut(width);
        for x in 0..width {
            (first[x], second[x]) = halves(mean[x], residual[x], before[x], after[x]);
        }
        before.copy_from_slice(second);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(width: usize, data: &[i32]) -> Channel {
        Channel {
            shape: Shape::new(width, data.len() / width),
            data: data.to_vec(),
        }
    }

    #[test]
    fn squeezed_halves_come_back() {
        let values = [3, 9, -4, 100, 7, 7, 8, 1, 0];
        let mut means = Vec::new();
        let mut residuals = Vec::new();
        // The mean of a pair rounds towards its first value.
        let mut before = None;
        for pair in values.chunks(2) {
            let [a, b] = *pair else {
                means.push(pair[0]);
                break;
            };
            let difference = a - b;
            means.push(a - difference / 2);
            residuals.push(difference);
            before.get_or_insert(means[0]);
        }
        let mut last = before.unwrap();
        for (at, residual) in residuals.iter_mut().enumerate() {
            let after = means.get(at + 1).copied().unwrap_or(means[at]);
            *residual -= tendency(last, means[at], after);
            last = values[at * 2 + 1];
        }
        let (means, residuals) = (channel(5, &means), channel(4, &residuals));
        assert_eq!(unsqueeze_across(&means, &residuals).data, values);
        let (means, residuals) = (channel(1, &means.data), channel(1, &residuals.data));
        assert_eq!(unsqueeze_down(&means, &residuals).data, values);
    }

    #[test]
    fn neighbours_at_the_edges() {
        let near = Around::new(&[], &[], &[], 0);
        assert_eq!((near.w, near.n, near.nw, near.nee), (0, 0, 0, 0));
        let near = Around::new(&[5, 0], &[], &[], 1);
        assert_eq!((near.w, near.n, near.nw, near.ww, near.ne), (5, 5, 5, 5, 5));
        let near = Around::new(&[0; 3], &[1, 2, 3], &[], 0);
        assert_eq!((near.w, near.n, near.nw, near.nn), (1, 1, 1, 1));
        assert_eq!((near.ne, near.nee), (2, 3));
        let near = Around::new(&[8, 9, 0], &[1, 2, 3], &[4, 5, 6], 2);
        assert_eq!((near.ne, near.nee, near.nn, near.ww), (3, 3, 6, 8));
    }
}
