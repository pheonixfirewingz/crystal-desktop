//! One frame: its sections, and all that is done to it until its pixels can
//! be put on the picture.

use super::bits::{Bits, small_float};
use super::entropy::{Codes, Symbols, read_permutation};
use super::features::{Splines, add_noise, read_noise, read_patches};
use super::filter::{Sigma, double_columns, double_rows, gaborish, preserve_edges};
use super::header::{Depth, FrameHeader, FrameKind, ImageHeader};
use super::mix::{Canvas, Saved, draw_patches};
use super::modular::{Channel, Modular, Shape, Stream, Tree};
use super::plane::Plane;
use super::vardct::{Blocks, Coefficients, Correlation, Global, read_low_steps};
use super::{invalid, unsupported};
use std::io;

/// How many groups a frame has.
struct Groups {
    side: usize,
    across: usize,
    down: usize,
    /// Each of these is 8×8 groups.
    low_across: usize,
    low_down: usize,
}

impl Groups {
    fn new(header: &FrameHeader) -> Self {
        let (width, height) = header.stored_size();
        let side = header.group;
        Self {
            side,
            across: width.div_ceil(side),
            down: height.div_ceil(side),
            low_across: width.div_ceil(side * 8),
            low_down: height.div_ceil(side * 8),
        }
    }

    fn count(&self) -> usize {
        self.across * self.down
    }

    fn low_count(&self) -> usize {
        self.low_across * self.low_down
    }
}

/// The parts a frame's data is in.
pub(super) enum Sections<'a> {
    /// All in one, read from front to back.
    One(Bits<'a>),
    /// The common part, the groups of low frequencies, what is common to the
    /// high frequencies, and the groups, pass by pass.
    Many(Vec<Bits<'a>>),
}

impl<'a> Sections<'a> {
    /// Reads where the parts are, and passes over them.
    pub(super) fn read(bits: &mut Bits<'a>, header: &FrameHeader) -> io::Result<Self> {
        let groups = Groups::new(header);
        let passes = header.passes.count;
        let count = if groups.count() == 1 && passes == 1 {
            1
        } else {
            2 + groups.low_count() + groups.count().saturating_mul(passes)
        };
        if count > 1 << 16 {
            return Err(invalid("too many JPEG XL sections"));
        }
        let mut order = None;
        if bits.bool() {
            let codes = Codes::read(bits, 8)?;
            let mut symbols = Symbols::new(&codes, bits);
            order = Some(read_permutation(bits, &mut symbols, count, 0)?);
            symbols.finish(bits)?;
        }
        bits.align()?;
        let sizes: Vec<usize> = (0..count)
            .map(|_| bits.u32([(0, 10), (1024, 14), (17408, 22), (4_211_712, 30)]) as usize)
            .collect();
        bits.align()?;
        let mut rest = bits.rest();
        // What is missing at the end is noticed when it is read.
        let mut parts: Vec<Bits<'a>> = Vec::with_capacity(count);
        for size in sizes {
            let (part, after) = rest.split_at(size.min(rest.len()));
            parts.push(Bits::new(part));
            rest = after;
        }
        *bits = Bits::new(rest);
        if count == 1 {
            return Ok(Self::One(parts.swap_remove(0)));
        }
        if let Some(order) = order {
            parts = order.iter().map(|&at| parts[at as usize].clone()).collect();
        }
        Ok(Self::Many(parts))
    }

    fn part(&mut self, at: usize) -> &mut Bits<'a> {
        match self {
            Self::One(bits) => bits,
            Self::Many(parts) => &mut parts[at],
        }
    }
}

/// What a frame needs of those before it.
pub(super) struct Earlier<'a> {
    pub(super) saved: &'a Saved,
    /// The low frequencies, if they are in an earlier frame.
    pub(super) low: Option<[Plane; 3]>,
    /// How many frames were shown so far, and how many not shown since.
    pub(super) counts: (u32, u32),
}

/// Reads the part of each fitting channel that lies in one group. `side`: of
/// a group, in pixels. `coarseness`: which channels.
fn read_part(
    bits: &mut Bits<'_>,
    picture: &mut Modular,
    done: usize,
    stream: Stream<'_>,
    (across, down): (usize, usize),
    side: usize,
    coarseness: &std::ops::Range<i32>,
) -> io::Result<()> {
    let mut places = Vec::new();
    let mut shapes = Vec::new();
    for (at, channel) in picture.channels.iter().enumerate().skip(done) {
        let shape = channel.shape;
        if !coarseness.contains(&shape.hshift.min(shape.vshift)) {
            continue;
        }
        let part = |place: usize, whole: usize, shift: i32| {
            let side = side >> shift.clamp(0, 31);
            let start = (place * side).min(whole);
            (start, side.min(whole - start))
        };
        let (x, width) = part(across, shape.width, shape.hshift);
        let (y, height) = part(down, shape.height, shape.vshift);
        if width > 0 && height > 0 {
            places.push((at, x, y));
            shapes.push(Shape {
                width,
                height,
                ..shape
            });
        }
    }
    let channels = stream.read(bits, shapes)?;
    for (part, (at, x, y)) in channels.iter().zip(places) {
        let whole = &mut picture.channels[at];
        let width = part.shape.width;
        for (row, values) in part.data.chunks_exact(width).enumerate() {
            let start = (y + row) * whole.shape.width + x;
            whole.data[start..start + width].copy_from_slice(values);
        }
    }
    Ok(())
}

/// Whole numbers as samples from 0 to 1.
fn to_plane(channel: Channel, depth: Depth) -> Plane {
    let shape = channel.shape;
    let values = channel.data.into_iter();
    let data = if depth.exponent > 0 {
        values
            .map(|value| small_float(value as u32, depth.bits, depth.exponent))
            .collect()
    } else {
        let scale = 1.0 / ((1u64 << depth.bits) - 1) as f64;
        values
            .map(|value| (f64::from(value) * scale) as f32)
            .collect()
    };
    Plane {
        width: shape.width,
        height: shape.height,
        data,
    }
}

/// Decodes a frame as far as its colours are still as they were stored.
pub(super) fn decode(
    image: &ImageHeader,
    header: &FrameHeader,
    mut sections: Sections<'_>,
    earlier: Earlier<'_>,
) -> io::Result<Canvas> {
    let groups = Groups::new(header);
    let (width, height) = header.stored_size();
    let is_grey = image.is_grey() && !image.xyb && !header.ycbcr;

    let bits = sections.part(0);
    let patches = match header.patches {
        true => read_patches(bits, image, header)?,
        false => Vec::new(),
    };
    let mut splines = match header.splines {
        true => Some(Splines::read(bits, header)?),
        false => None,
    };
    let noise = header.noise.then(|| read_noise(bits));
    let low_steps = read_low_steps(bits)?;
    let global = match header.modular {
        true => None,
        false => Some(Global::read(bits)?),
    };
    let usual = Correlation::default();
    let correlation = global
        .as_ref()
        .map_or(&usual, |global| &global.correlation)
        .base;
    if let Some((splines, adjust)) = &mut splines {
        splines.dequantize(*adjust, correlation);
    }

    let mut shapes = Vec::new();
    if header.modular {
        let channels = if is_grey { 1 } else { 3 };
        shapes.extend((0..channels).map(|c| {
            let (columns, rows) = header.halved[c];
            let (width, height) = header.channel_size(c, width, height);
            Shape {
                width,
                height,
                hshift: columns.into(),
                vshift: rows.into(),
            }
        }));
    }
    shapes.extend(header.extra_upsampling.iter().map(|shift| {
        let shift = shift - header.upsampling;
        Shape {
            width: width.div_ceil(1 << shift),
            height: height.div_ceil(1 << shift),
            hshift: shift as i32,
            vshift: shift as i32,
        }
    }));
    let tree = if bits.bool() {
        let channels = if is_grey { 1 } else { 3 } + image.extras.len();
        let nodes = 1024 + header.width as usize * header.height as usize * channels / 16;
        Some(Tree::read(bits, nodes.min(1 << 22))?)
    } else {
        None
    };
    let stream = Stream {
        shared: tree.as_ref(),
        depth: image.depth.bits,
        number: 0,
    };
    let mut picture = None;
    let mut done = 0;
    if !shapes.is_empty() {
        let mut modular = Modular::read_header(bits, stream, shapes)?;
        let is_small = |(at, channel): &(usize, &Channel)| {
            let shape = channel.shape;
            *at < modular.meta || shape.width <= groups.side && shape.height <= groups.side
        };
        done = modular
            .channels
            .iter()
            .enumerate()
            .take_while(is_small)
            .count();
        modular.read_channels(bits, stream.shared, done)?;
        picture = Some(modular);
    }
    bits.check()?;

    let mut blocks = match &global {
        Some(_) => Some(Blocks::new(header, (width, height), earlier.low)?),
        None => None,
    };
    let low_count = groups.low_count();
    for at in 0..low_count {
        let place = (at % groups.low_across, at / groups.low_across);
        let bits = sections.part(1 + at);
        if let (Some(global), Some(blocks)) = (&global, &mut blocks)
            && !header.uses_low
        {
            blocks.read_low(
                bits,
                header,
                global,
                &low_steps,
                stream.after(1 + at),
                place,
            )?;
        }
        if let Some(picture) = &mut picture {
            let stream = stream.after(1 + low_count + at);
            let coarse = 3..i32::MAX;
            read_part(bits, picture, done, stream, place, groups.side * 8, &coarse)?;
        }
        if let (Some(global), Some(blocks)) = (&global, &mut blocks) {
            let stream = stream.after(1 + 2 * low_count + at);
            blocks.read_kinds(bits, header, global, stream, place)?;
        }
        bits.check()?;
    }

    let mut colors: Option<[Plane; 3]> = None;
    let mut coefficients = None;
    if let (Some(global), Some(blocks)) = (&global, &mut blocks) {
        if !header.uses_low {
            blocks.finish_low(header, global, &low_steps);
        }
        let bits = sections.part(1 + low_count);
        let stream = stream.after(1 + 3 * low_count);
        coefficients = Some(Coefficients::read(
            bits,
            header,
            global,
            stream,
            groups.count(),
        )?);
        colors = Some(std::array::from_fn(|c| {
            Plane::new(blocks.low[c].width * 8, blocks.low[c].height * 8)
        }));
    }
    for at in 0..groups.count() {
        let place = (at % groups.across, at / groups.across);
        if let Some(coefficients) = &mut coefficients {
            coefficients.start_group();
        }
        for pass in 0..header.passes.count {
            let nth = pass * groups.count() + at;
            let bits = sections.part(2 + low_count + nth);
            if let (Some(global), Some(blocks), Some(coefficients)) =
                (&global, &blocks, &mut coefficients)
            {
                coefficients.read_group(bits, header, global, blocks, place, pass)?;
            }
            if let Some(picture) = &mut picture {
                let stream = stream.after(1 + 3 * low_count + 17 + nth);
                let fineness = &header.passes.ranges[pass];
                read_part(bits, picture, done, stream, place, groups.side, fineness)?;
            }
            bits.check()?;
        }
        if let (Some(global), Some(blocks), Some(coefficients), Some(colors)) =
            (&global, &blocks, &mut coefficients, &mut colors)
        {
            let bias = (image.opsin.quant_bias, image.opsin.quant_bias_numerator);
            coefficients.draw_group(header, global, bias, blocks, place, colors)?;
        }
    }
    drop(coefficients);

    let mut channels = picture.map(Modular::finish).unwrap_or_default().into_iter();
    let mut colors = match colors {
        Some(colors) => colors,
        None => modular_colors(&mut channels, image, is_grey, low_steps)?,
    };
    let extras = channels
        .zip(&image.extras)
        .map(|(channel, extra)| to_plane(channel, extra.depth));
    let mut extras: Vec<Plane> = extras.collect();

    for (plane, (columns, rows)) in colors.iter_mut().zip(header.halved) {
        if columns {
            *plane = double_columns(plane, width);
        }
        if rows {
            *plane = double_rows(plane, height);
        }
        plane.crop(width, height);
    }
    let filters = &header.filters;
    if let Some(weights) = filters.gaborish {
        for (plane, weights) in colors.iter_mut().zip(weights) {
            gaborish(plane, weights);
        }
    }
    if filters.edge_steps > 0 {
        let sigma = match &blocks {
            Some(blocks) => Sigma::Blocks {
                values: &blocks.sigma,
                width: blocks.width,
            },
            None => Sigma::Everywhere(filters.modular_sigma),
        };
        preserve_edges(&mut colors, filters, &sigma);
    }
    drop(blocks);

    // Low frequencies are 1/8 size or less of the picture they belong to.
    let part = 1 << (3 * header.level);
    let full = |side: u32| (side as usize).div_ceil(part);
    let (full_width, full_height) = (full(header.width), full(header.height));
    let enlarge = |plane: &mut Plane, shift: u32| {
        let small = std::mem::take(plane);
        *plane = image.kernels.enlarge(small, shift, full_width, full_height);
    };
    // Patches go on what is not enlarged yet, unless channels differ.
    let alike = header
        .extra_upsampling
        .iter()
        .all(|&shift| shift == header.upsampling);
    if !alike {
        for (plane, &shift) in extras.iter_mut().zip(&header.extra_upsampling) {
            enlarge(plane, shift);
        }
    }
    let mut canvas: Canvas = colors.into_iter().chain(extras).collect();
    if !patches.is_empty() {
        let first = (canvas[0].width, canvas[0].height);
        if canvas
            .iter()
            .any(|plane| (plane.width, plane.height) != first)
        {
            return Err(unsupported(
                "JPEG XL patches on channels of different sizes",
            ));
        }
        draw_patches(&mut canvas, image, &patches, earlier.saved)?;
    }
    let (colors, extras) = canvas.split_at_mut(3);
    let colors: &mut [Plane; 3] = colors
        .try_into()
        .map_err(|_| invalid("a JPEG XL frame has no colours"))?;
    if let Some((splines, _)) = &splines {
        splines.draw(colors)?;
    }
    for plane in &mut *colors {
        enlarge(plane, header.upsampling);
    }
    if alike {
        for plane in extras {
            enlarge(plane, header.upsampling);
        }
    }
    if let Some(levels) = &noise {
        add_noise(colors, levels, correlation, earlier.counts, header.group);
    }
    if header.kind == FrameKind::Low {
        canvas.truncate(3);
    }
    Ok(canvas)
}

fn modular_colors(
    channels: &mut impl Iterator<Item = Channel>,
    image: &ImageHeader,
    is_grey: bool,
    steps: [f32; 3],
) -> io::Result<[Plane; 3]> {
    let missing = || invalid("a JPEG XL frame has no colours");
    let mut next = || channels.next().ok_or_else(missing);
    let first = next()?;
    if is_grey {
        let plane = to_plane(first, image.depth);
        return Ok([plane.clone(), plane.clone(), plane]);
    }
    let (second, third) = (next()?, next()?);
    if !image.xyb {
        return Ok([first, second, third].map(|channel| to_plane(channel, image.depth)));
    }
    // Stored as Y, X, and B less Y.
    let scaled = |channel: Channel, step: f32| {
        let step = step / 128.0;
        Plane {
            width: channel.shape.width,
            height: channel.shape.height,
            data: channel
                .data
                .into_iter()
                .map(|value| value as f32 * step)
                .collect(),
        }
    };
    let mut blue = third;
    for (blue, &y) in blue.data.iter_mut().zip(&first.data) {
        *blue = blue.wrapping_add(y);
    }
    Ok([
        scaled(second, steps[0]),
        scaled(first, steps[1]),
        scaled(blue, steps[2]),
    ])
}
