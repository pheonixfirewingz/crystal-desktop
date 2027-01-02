//! Frames coded as blocks of frequencies, of sizes that vary.

use super::bits::{Bits, signed};
use super::dct::{Room, Transform};
use super::entropy::{Codes, Symbols, read_clusters, read_permutation};
use super::header::FrameHeader;
use super::invalid;
use super::modular::{Channel, Shape, Stream};
use super::plane::Plane;
use super::weights::WeightSet;
use std::io;
use std::rc::Rc;

/// How many 8×8 blocks a group has on a side.
const GROUP: usize = 32;
/// How many of those a group of low frequencies has.
pub(super) const LOW_GROUP: usize = GROUP * 8;

/// The steps of the low frequencies of X, Y, and B.
pub(super) fn read_low_steps(bits: &mut Bits<'_>) -> io::Result<[f32; 3]> {
    let mut steps = [1.0 / 32.0, 1.0 / 4.0, 1.0 / 2.0];
    if !bits.bool() {
        for step in &mut steps {
            *step = bits.f16()?;
            if *step < 1.28e-6 {
                return Err(invalid("a JPEG XL step is too small"));
            }
        }
    }
    Ok(steps)
}

/// How much of Y goes into X and B.
pub(super) struct Correlation {
    scale: f32,
    pub(super) base: [f32; 2],
    low: [f32; 2],
}

impl Default for Correlation {
    fn default() -> Self {
        Self {
            scale: 1.0 / 84.0,
            base: [0.0, 1.0],
            low: [0.0; 2],
        }
    }
}

impl Correlation {
    fn read(bits: &mut Bits<'_>) -> io::Result<Self> {
        if bits.bool() {
            return Ok(Self::default());
        }
        let scale = 1.0 / bits.u32([(84, 0), (256, 0), (2, 8), (258, 16)]) as f32;
        Ok(Self {
            scale,
            base: [bits.f16()?, bits.f16()?],
            low: [(); 2].map(|()| (bits.bits(8) as f32 - 128.0) * scale),
        })
    }
}

/// Which codes the coefficients of a block use, by its kind, its fineness,
/// and its low frequencies.
struct BlockContexts {
    low_limits: [Vec<i32>; 3],
    fineness_limits: Vec<i32>,
    clusters: Vec<u8>,
    count: usize,
}

impl BlockContexts {
    fn read(bits: &mut Bits<'_>) -> io::Result<Self> {
        if bits.bool() {
            #[rustfmt::skip]
            const USUAL: [u8; 39] = [
                0, 1, 2, 2, 3, 3, 4, 5, 6, 6, 6, 6, 6,
                7, 8, 9, 9, 10, 11, 12, 13, 14, 14, 14, 14, 14,
                7, 8, 9, 9, 10, 11, 12, 13, 14, 14, 14, 14, 14,
            ];
            return Ok(Self {
                low_limits: Default::default(),
                fineness_limits: Vec::new(),
                clusters: USUAL.to_vec(),
                count: 15,
            });
        }
        let low_limits = [(); 3].map(|()| {
            let count = bits.bits(4);
            let limit = |_| signed(bits.u32([(0, 4), (16, 8), (272, 16), (65808, 32)]));
            (0..count).map(limit).collect::<Vec<_>>()
        });
        let count = bits.bits(4);
        let limit = |_| bits.u32([(0, 2), (4, 3), (12, 5), (44, 8)]) as i32 + 1;
        let fineness_limits: Vec<i32> = (0..count).map(limit).collect();
        let low: usize = low_limits.iter().map(|limits| limits.len() + 1).product();
        let contexts = low * (fineness_limits.len() + 1);
        if contexts > 64 {
            return Err(invalid("too many JPEG XL contexts"));
        }
        let (count, clusters) = read_clusters(bits, contexts * 39)?;
        if count > 16 {
            return Err(invalid("too many JPEG XL contexts"));
        }
        Ok(Self {
            low_limits,
            fineness_limits,
            clusters,
            count,
        })
    }

    fn low_contexts(&self) -> usize {
        self.low_limits
            .iter()
            .map(|limits| limits.len() + 1)
            .product()
    }

    /// `c`: 0 for Y, 1 for X, 2 for B.
    fn of(&self, c: usize, order: usize, fineness: i32, low: usize) -> usize {
        let above = |limit: &&i32| fineness > **limit;
        let fine = self.fineness_limits.iter().filter(above).count();
        let at = (c * 13 + order) * (self.fineness_limits.len() + 1) + fine;
        usize::from(self.clusters[at * self.low_contexts() + low])
    }
}

/// What holds for all blocks of a frame.
pub(super) struct Global {
    scale: f32,
    low_scale: f32,
    contexts: BlockContexts,
    pub(super) correlation: Correlation,
}

impl Global {
    pub(super) fn read(bits: &mut Bits<'_>) -> io::Result<Self> {
        let scale = bits.u32([(1, 11), (2049, 11), (4097, 12), (8193, 16)]);
        let low_scale = bits.u32([(16, 0), (1, 5), (1, 8), (1, 16)]);
        Ok(Self {
            scale: 65536.0 / scale as f32,
            low_scale: (65536.0 / (f64::from(scale) * f64::from(low_scale))) as f32,
            contexts: BlockContexts::read(bits)?,
            correlation: Correlation::read(bits)?,
        })
    }
}

/// No block starts here: one before reaches over it.
const COVERED: u8 = 255;

/// The blocks of a frame, and its picture of 1/8 size.
pub(super) struct Blocks {
    /// The size in 8×8 blocks.
    pub(super) width: usize,
    pub(super) height: usize,
    /// The kind of transform where a block starts.
    kinds: Vec<u8>,
    fineness: Vec<i32>,
    low_context: Vec<u8>,
    /// How strong the edge filter is.
    pub(super) sigma: Vec<f32>,
    /// How much of Y goes into X and B, for each 8×8 blocks.
    tiles: [Vec<f32>; 2],
    tile_columns: usize,
    pub(super) low: [Plane; 3],
}

impl Blocks {
    /// `width` × `height`: the size in pixels. `low`: the low frequencies, if
    /// an earlier frame holds them.
    pub(super) fn new(
        header: &FrameHeader,
        (width, height): (usize, usize),
        low: Option<[Plane; 3]>,
    ) -> io::Result<Self> {
        let (width, height) = (width.div_ceil(8), height.div_ceil(8));
        let low = match low {
            Some(low) => {
                if low
                    .iter()
                    .any(|low| (low.width, low.height) != (width, height))
                {
                    return Err(invalid("a JPEG XL frame's low frequencies are missing"));
                }
                low
            }
            None => std::array::from_fn(|c| {
                let (width, height) = header.channel_size(c, width, height);
                Plane::new(width, height)
            }),
        };
        let tile_columns = width.div_ceil(8);
        let tiles = [(); 2].map(|()| vec![0.0; tile_columns * height.div_ceil(8)]);
        let (columns, rows) = header.halves();
        let width = if columns {
            width.next_multiple_of(2)
        } else {
            width
        };
        let height = if rows {
            height.next_multiple_of(2)
        } else {
            height
        };
        let filtered = header.filters.edge_steps > 0;
        Ok(Self {
            width,
            height,
            kinds: vec![COVERED; width * height],
            fineness: vec![1; width * height],
            low_context: vec![0; width * height],
            sigma: vec![0.0; if filtered { width * height } else { 0 }],
            tiles,
            tile_columns,
            low,
        })
    }

    /// Reads the low frequencies of a group. `across`, `down`: which.
    pub(super) fn read_low(
        &mut self,
        bits: &mut Bits<'_>,
        header: &FrameHeader,
        global: &Global,
        steps: &[f32; 3],
        stream: Stream<'_>,
        (across, down): (usize, usize),
    ) -> io::Result<()> {
        let finer = bits.bits(2);
        let (left, top) = (across * LOW_GROUP, down * LOW_GROUP);
        // Y comes first.
        const ORDER: [usize; 3] = [1, 0, 2];
        let origin = |c: usize| {
            let (columns, rows) = header.halved[c];
            (left >> u32::from(columns), top >> u32::from(rows))
        };
        let shapes = ORDER.map(|c| {
            let (x, y) = origin(c);
            let (columns, rows) = header.halved[c];
            let low = &self.low[c];
            Shape::new(
                (low.width - x).min(LOW_GROUP >> u32::from(columns)),
                (low.height - y).min(LOW_GROUP >> u32::from(rows)),
            )
        });
        let channels = stream.read(bits, shapes.to_vec())?;
        for (channel, c) in channels.iter().zip(ORDER) {
            let (x, y) = origin(c);
            let scale = steps[c] * global.low_scale / (128 << finer) as f32;
            for (at, row) in channel.data.chunks_exact(channel.shape.width).enumerate() {
                let out = &mut self.low[c].row_mut(y + at)[x..x + row.len()];
                for (out, &value) in out.iter_mut().zip(row) {
                    *out = value as f32 * scale;
                }
            }
        }
        self.pick_low_contexts(&channels, header, &global.contexts, (left, top));
        Ok(())
    }

    fn pick_low_contexts(
        &mut self,
        channels: &[Channel],
        header: &FrameHeader,
        contexts: &BlockContexts,
        (left, top): (usize, usize),
    ) {
        if contexts.low_contexts() == 1 {
            return;
        }
        let [luma, x, b] = channels else {
            return;
        };
        for row in 0..(self.height - top).min(LOW_GROUP) {
            for column in 0..(self.width - left).min(LOW_GROUP) {
                let mut context = 0;
                for (c, channel) in [(0, x), (2, b), (1, luma)] {
                    let limits = &contexts.low_limits[c];
                    let (columns, rows) = header.halved[c];
                    let shape = channel.shape;
                    let at = (row >> u32::from(rows)).min(shape.height - 1) * shape.width
                        + (column >> u32::from(columns)).min(shape.width - 1);
                    let value = channel.data[at];
                    context = context * (limits.len() + 1)
                        + limits.iter().filter(|&&limit| value > limit).count();
                }
                self.low_context[(top + row) * self.width + left + column] = context as u8;
            }
        }
    }

    /// Reads which blocks a group has.
    pub(super) fn read_kinds(
        &mut self,
        bits: &mut Bits<'_>,
        header: &FrameHeader,
        global: &Global,
        stream: Stream<'_>,
        (across, down): (usize, usize),
    ) -> io::Result<()> {
        let (left, top) = (across * LOW_GROUP, down * LOW_GROUP);
        let width = (self.width - left).min(LOW_GROUP);
        let height = (self.height - top).min(LOW_GROUP);
        let count = 1 + bits.bits((width * height).next_power_of_two().trailing_zeros()) as usize;
        let tiles = Shape::new(
            (self.tile_columns - left / 8).min(width.div_ceil(8)),
            (self.tiles[0].len() / self.tile_columns - top / 8).min(height.div_ceil(8)),
        );
        let shapes = vec![
            tiles,
            tiles,
            Shape::new(count, 2),
            Shape::new(width, height),
        ];
        let channels = stream.read(bits, shapes)?;
        let [x_tiles, b_tiles, kinds, sharpness] = channels.as_slice() else {
            return Err(invalid("JPEG XL blocks are missing"));
        };
        let correlation = &global.correlation;
        for (at, channel) in [x_tiles, b_tiles].into_iter().enumerate() {
            for (y, row) in channel.data.chunks_exact(tiles.width).enumerate() {
                let start = (top / 8 + y) * self.tile_columns + left / 8;
                for (out, &value) in self.tiles[at][start..].iter_mut().zip(row) {
                    *out = correlation.base[at] + value as f32 * correlation.scale;
                }
            }
        }
        let filters = &header.filters;
        let mut blocks = kinds.data[..count].iter().zip(&kinds.data[count..]);
        let halved = header.halves() != (false, false);
        // For each column, down to which row a block reaches.
        let mut filled = vec![0; width];
        for y in 0..height {
            let mut x = 0;
            while x < width {
                if filled[x] > y {
                    x += 1;
                    continue;
                }
                let wrong = || invalid("JPEG XL blocks do not fill the picture");
                let (&kind, &fineness) = blocks.next().ok_or_else(wrong)?;
                let kind = usize::try_from(kind).map_err(|_| wrong())?;
                let transform = Transform::new(kind).ok_or_else(wrong)?;
                let (across, down) = (transform.across, transform.down);
                let fits = x % GROUP + across <= GROUP
                    && y % GROUP + down <= GROUP
                    && x + across <= width
                    && y + down <= height
                    && filled[x..x + across].iter().all(|&filled| filled <= y);
                let fineness = fineness.saturating_add(1);
                if !fits || fineness <= 0 {
                    return Err(wrong());
                }
                if halved && across * down > 1 {
                    return Err(super::unsupported(
                        "large JPEG XL blocks with halved colours",
                    ));
                }
                filled[x..x + across].fill(y + down);
                let at = (top + y) * self.width + left + x;
                self.kinds[at] = kind as u8;
                self.fineness[at] = fineness;
                if !self.sigma.is_empty() {
                    let sigma = filters.sigma_scale * global.scale / fineness as f32;
                    for row in 0..down {
                        for column in 0..across {
                            let sharpness = sharpness.data[(y + row) * width + x + column];
                            let sharpness = usize::try_from(sharpness).ok();
                            let sharpness = sharpness
                                .and_then(|at| filters.sharpness.get(at))
                                .ok_or_else(|| invalid("a JPEG XL sharpness is wrong"))?;
                            self.sigma[at + row * self.width + column] = sigma * sharpness;
                        }
                    }
                }
                x += across;
            }
        }
        Ok(())
    }

    /// Finishes the picture of 1/8 size.
    pub(super) fn finish_low(&mut self, header: &FrameHeader, global: &Global, steps: &[f32; 3]) {
        if header.halves() == (false, false) {
            let correlation = &global.correlation;
            let [x, y, b] = &mut self.low;
            for (at, plane) in [x, b].into_iter().enumerate() {
                let factor = correlation.base[at] + correlation.low[at];
                for (value, y) in plane.data.iter_mut().zip(&y.data) {
                    *value += factor * y;
                }
            }
            if header.smooths_low {
                smooth(
                    &mut self.low,
                    steps.map(|step| step * global.low_scale / 128.0),
                );
            }
        }
    }
}

/// Smooths what differs from its neighbours by less than a step: that is
/// only from rounding.
fn smooth(planes: &mut [Plane; 3], steps: [f32; 3]) {
    const SELF: f32 = 0.052_262_735;
    const SIDE: f32 = 0.203_451_4;
    const CORNER: f32 = 0.033_482_92;
    let (width, height) = (planes[0].width, planes[0].height);
    if width <= 2 || height <= 2 {
        return;
    }
    let mut above = [0, 1, 2].map(|c| planes[c].row(0).to_vec());
    let mut here = above.clone();
    let mut gaps = vec![0f32; width];
    let mut means = [(); 3].map(|()| vec![0f32; width]);
    for y in 1..height - 1 {
        gaps.fill(0.5);
        for c in 0..3 {
            here[c].copy_from_slice(planes[c].row(y));
            let below = &planes[c].row(y + 1)[..width];
            let (above, here) = (&above[c][..width], &here[c][..width]);
            let (means, gaps) = (&mut means[c][..width], &mut gaps[..width]);
            for x in 1..width - 1 {
                let side = above[x] + below[x] + here[x - 1] + here[x + 1];
                let corner = above[x - 1] + above[x + 1] + below[x - 1] + below[x + 1];
                let mean = here[x] * SELF + side * SIDE + corner * CORNER;
                means[x] = mean;
                gaps[x] = gaps[x].max((mean - here[x]).abs() / steps[c]);
            }
        }
        for c in 0..3 {
            let row = planes[c].row_mut(y);
            for x in 1..width - 1 {
                let share = (3.0 - 4.0 * gaps[x]).max(0.0);
                row[x] += (means[c][x] - row[x]) * share;
            }
        }
        std::mem::swap(&mut above, &mut here);
    }
}

/// The coefficient orders and codes of one pass.
struct PassCodes {
    codes: Codes,
    /// Where an order differs from the usual one: for each kind of order and
    /// channel, which place of the usual order comes next.
    changed: Vec<Option<Vec<u32>>>,
    /// Those applied, for each kind of block and channel.
    orders: Vec<Option<Rc<[u32]>>>,
}

/// The sides of the blocks of each order, the longer first.
const ORDER_SIZES: [(usize, usize); 13] = [
    (8, 8),
    (8, 8),
    (16, 16),
    (32, 32),
    (16, 8),
    (32, 8),
    (32, 16),
    (64, 64),
    (64, 32),
    (128, 128),
    (128, 64),
    (256, 256),
    (256, 128),
];

/// The usual order: the low frequencies row by row, then the others in
/// diagonals. Places in a block of the longer side across, or with rows and
/// columns swapped if `turned`.
fn usual_order((width, height): (usize, usize), turned: bool) -> Vec<u32> {
    let steeper = width / height;
    let (across, down) = (width / 8, height / 8);
    let place = |x: usize, y: usize| {
        (if turned {
            x * height + y
        } else {
            y * width + x
        }) as u32
    };
    let mut order = Vec::with_capacity(width * height);
    order.extend((0..across * down).map(|at| place(at % across, at / across)));
    for diagonal in 0..2 * width - 1 {
        let first = diagonal.saturating_sub(width - 1);
        for at in first..=diagonal - first {
            let (x, y) = if diagonal % 2 == 0 {
                (at, diagonal - at)
            } else {
                (diagonal - at, at)
            };
            if y % steeper == 0 && (x >= across || y >= across) {
                order.push(place(x, y / steeper));
            }
        }
    }
    order
}

/// What is common to the coefficients of all groups.
pub(super) struct Coefficients {
    weights: WeightSet,
    presets: usize,
    passes: Vec<PassCodes>,
    usual_orders: Vec<Option<Rc<[u32]>>>,
    /// Those of the group at hand, for X, Y, and B, block after block.
    values: [Vec<i32>; 3],
    room: Room,
    /// A block's while they become pixels.
    block: [Vec<f32>; 3],
}

impl Coefficients {
    pub(super) fn read(
        bits: &mut Bits<'_>,
        header: &FrameHeader,
        global: &Global,
        stream: Stream<'_>,
        groups: usize,
    ) -> io::Result<Self> {
        let weights = WeightSet::read(bits, stream)?;
        let presets = bits.bits(groups.next_power_of_two().trailing_zeros()) as usize + 1;
        if presets * global.contexts.count > 1 << 16 {
            return Err(super::unsupported("so many JPEG XL presets"));
        }
        let mut passes = Vec::new();
        for _ in 0..header.passes.count {
            let used = bits.u32([(0x5f, 0), (0x13, 0), (0, 0), (0, 13)]);
            let mut changed = vec![None; 39];
            if used != 0 {
                let codes = Codes::read(bits, 8)?;
                let mut symbols = Symbols::new(&codes, bits);
                for (kind, (width, height)) in ORDER_SIZES.into_iter().enumerate() {
                    if used >> kind & 1 == 0 {
                        continue;
                    }
                    for c in 0..3 {
                        let size = width * height;
                        let order = read_permutation(bits, &mut symbols, size, size / 64)?;
                        changed[kind * 3 + c] = Some(order);
                    }
                }
                symbols.finish(bits)?;
            }
            passes.push(PassCodes {
                codes: Codes::read(bits, 495 * presets * global.contexts.count)?,
                changed,
                orders: vec![None; Transform::COUNT * 3],
            });
        }
        Ok(Self {
            weights,
            presets,
            passes,
            usual_orders: vec![None; Transform::COUNT],
            values: [(); 3].map(|()| vec![0; GROUP * GROUP * 64]),
            room: Room::new(),
            block: Default::default(),
        })
    }

    /// Forgets the group before.
    pub(super) fn start_group(&mut self) {
        for values in &mut self.values {
            values.fill(0);
        }
    }

    /// Reads one pass of a group.
    pub(super) fn read_group(
        &mut self,
        bits: &mut Bits<'_>,
        header: &FrameHeader,
        global: &Global,
        blocks: &Blocks,
        (across, down): (usize, usize),
        pass: usize,
    ) -> io::Result<()> {
        let preset = bits.bits(self.presets.next_power_of_two().trailing_zeros()) as usize;
        if preset >= self.presets {
            return Err(invalid("a JPEG XL preset is missing"));
        }
        let shift = header.passes.shifts[pass];
        let PassCodes {
            codes,
            changed,
            orders,
        } = &mut self.passes[pass];
        let contexts = &global.contexts;
        let count = contexts.count;
        let clusters = &codes.clusters()[495 * count * preset..][..495 * count];
        let mut symbols = Symbols::new(codes, bits);
        let mut offsets = [0; 3];
        // How many coefficients the blocks above have, on average.
        let mut above = [[0u32; GROUP]; 3];
        let (left, top) = (across * GROUP, down * GROUP);
        for y in 0..(blocks.height - top).min(GROUP) {
            for x in 0..(blocks.width - left).min(GROUP) {
                let at = (top + y) * blocks.width + left + x;
                let kind = usize::from(blocks.kinds[at]);
                let Some(transform) = Transform::new(kind) else {
                    continue;
                };
                let area = transform.across * transform.down;
                let area_log = area.trailing_zeros();
                let low = usize::from(blocks.low_context[at]);
                for (nth, c) in [1, 0, 2].into_iter().enumerate() {
                    let (columns, rows) = header.halved[c];
                    if columns && x % 2 == 1 || rows && y % 2 == 1 {
                        continue;
                    }
                    let (x, y) = (x >> u32::from(columns), y >> u32::from(rows));
                    let values = &mut self.values[c][offsets[c]..][..area * 64];
                    offsets[c] += area * 64;
                    let context = contexts.of(nth, transform.order, blocks.fineness[at], low);
                    let above = &mut above[c];
                    let expected = match (x, y) {
                        (0, 0) => 32,
                        (_, 0) => above[x - 1],
                        (0, _) => above[0],
                        _ => (above[x] + above[x - 1]).div_ceil(2),
                    };
                    let expected = if expected >= 8 {
                        4 + expected as usize / 2
                    } else {
                        expected as usize
                    };
                    let cluster = clusters[context + expected * count];
                    let mut left = symbols.read_cluster(bits, cluster, 0);
                    if left > 63 << area_log {
                        return Err(invalid("a JPEG XL block has too many coefficients"));
                    }
                    let mean = (left + area as u32 - 1) >> area_log;
                    above[x..x + transform.across].fill(mean);
                    if left == 0 {
                        continue;
                    }
                    let order = &mut orders[kind * 3 + c];
                    let order = match (order, &changed[transform.order * 3 + c]) {
                        (Some(order), _) => &*order,
                        (order, change) => {
                            let usual = self.usual_orders[kind].get_or_insert_with(|| {
                                let size = ORDER_SIZES[transform.order];
                                usual_order(size, transform.is_turned()).into()
                            });
                            &*order.insert(match change {
                                Some(change) => {
                                    change.iter().map(|&at| usual[at as usize]).collect()
                                }
                                None => Rc::clone(usual),
                            })
                        }
                    };
                    let clusters = &clusters[context * 458 + 37 * count..][..458];
                    let mut last_was_some = usize::from(left <= area as u32 * 4);
                    for (nth, &place) in order[area..].iter().enumerate() {
                        let left_context = COUNT_CONTEXTS[((left - 1) >> area_log) as usize];
                        let place_context = PLACE_CONTEXTS[nth >> area_log];
                        let context = usize::from(left_context) + usize::from(place_context);
                        let cluster = *clusters
                            .get(context * 2 + last_was_some)
                            .ok_or_else(|| invalid("a JPEG XL block is damaged"))?;
                        let value = symbols.read_cluster(bits, cluster, 0);
                        last_was_some = usize::from(value != 0);
                        if value != 0 {
                            let place = &mut values[place as usize];
                            *place = place.wrapping_add(signed(value) << shift);
                            left -= 1;
                            if left == 0 {
                                break;
                            }
                        }
                    }
                    if left != 0 {
                        return Err(invalid("a JPEG XL block is damaged"));
                    }
                }
            }
            bits.check()?;
        }
        symbols.finish(bits)
    }

    /// Turns the coefficients of a group, read from all passes, into pixels.
    pub(super) fn draw_group(
        &mut self,
        header: &FrameHeader,
        global: &Global,
        (bias, bias_numerator): ([f32; 3], f32),
        blocks: &Blocks,
        (across, down): (usize, usize),
        planes: &mut [Plane; 3],
    ) -> io::Result<()> {
        let scales = [
            0.8f32.powi(header.x_scale - 2),
            1.0,
            0.8f32.powi(header.b_scale - 2),
        ];
        let whole = header.halves() == (false, false);
        let mut offsets = [0; 3];
        let (left, top) = (across * GROUP, down * GROUP);
        for y in top..blocks.height.min(top + GROUP) {
            for x in left..blocks.width.min(left + GROUP) {
                let at = y * blocks.width + x;
                let kind = usize::from(blocks.kinds[at]);
                let Some(transform) = Transform::new(kind) else {
                    continue;
                };
                let steps = self.weights.steps(kind, &transform)?;
                let size = transform.across * transform.down * 64;
                let scale = global.scale / blocks.fineness[at] as f32;
                let skipped = |c: usize| {
                    let (columns, rows) = header.halved[c];
                    columns && x % 2 == 1 || rows && y % 2 == 1
                };
                for c in 0..3 {
                    if skipped(c) {
                        continue;
                    }
                    let values = &self.values[c][offsets[c]..][..size];
                    offsets[c] += size;
                    let block = &mut self.block[c];
                    block.resize(size, 0.0);
                    if values.iter().all(|&value| value == 0) {
                        block.fill(0.0);
                        continue;
                    }
                    let scale = scale * scales[c];
                    for ((out, &value), &step) in block.iter_mut().zip(values).zip(&steps[c]) {
                        let value = value as f32;
                        let restored = if value.abs() <= 1.0 {
                            value * bias[c]
                        } else {
                            value - bias_numerator / value
                        };
                        *out = restored * step * scale;
                    }
                }
                if whole {
                    let tile = y / 8 * blocks.tile_columns + x / 8;
                    let [x, y, b] = &mut self.block;
                    for (block, tiles) in [x, b].into_iter().zip(&blocks.tiles) {
                        let factor = tiles[tile];
                        for (value, y) in block.iter_mut().zip(&*y) {
                            *value += factor * y;
                        }
                    }
                }
                for (c, plane) in planes.iter_mut().enumerate() {
                    if skipped(c) {
                        continue;
                    }
                    let (columns, rows) = header.halved[c];
                    let (x, y) = (x >> u32::from(columns), y >> u32::from(rows));
                    let low = &blocks.low[c];
                    let stride = plane.width;
                    transform.undo(
                        &mut self.block[c],
                        (&low.data[y * low.width + x..], low.width),
                        &mut self.room,
                        &mut plane.data[y * 8 * stride + x * 8..],
                        stride,
                    );
                }
            }
        }
        Ok(())
    }
}

/// By how many coefficients are left.
#[rustfmt::skip]
const COUNT_CONTEXTS: [u8; 63] = [
    0, 31, 62, 62, 93, 93, 93, 93, 123, 123, 123, 123, 152, 152, 152, 152, 152, 152, 152, 152,
    180, 180, 180, 180, 180, 180, 180, 180, 180, 180, 180, 180, 206, 206, 206, 206, 206, 206,
    206, 206, 206, 206, 206, 206, 206, 206, 206, 206, 206, 206, 206, 206, 206, 206, 206, 206,
    206, 206, 206, 206, 206, 206, 206,
];

/// By how far along the order is.
#[rustfmt::skip]
const PLACE_CONTEXTS: [u8; 63] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 15, 16, 16, 17, 17, 18, 18, 19, 19,
    20, 20, 21, 21, 22, 22, 23, 23, 23, 23, 24, 24, 24, 24, 25, 25, 25, 25, 26, 26, 26, 26, 27,
    27, 27, 27, 28, 28, 28, 28, 29, 29, 29, 29, 30, 30, 30, 30,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_hold_every_place_once() {
        for size in ORDER_SIZES {
            for turned in [false, true] {
                let mut order = usual_order(size, turned);
                order.sort_unstable();
                assert!(order.iter().copied().eq(0..(size.0 * size.1) as u32));
            }
        }
    }
}
