//! Filter effects (SVG 1.1 chapter 15), worked out in pixels.

use super::geometry::{Matrix, Rect};
use super::paint::{Layer, area_around, blended, fade, from_linear, solid, to_linear};
use super::raster::Area;
use super::render::{Renderer, State};
use super::style::{Blend, Style};
use super::value::{Color, Length, Numbers, Unit, angle, fraction, url};
use super::xml::Node;
use crate::{over, premultiply};
use std::io;
use std::rc::Rc;
use std::sync::OnceLock;

/// The farthest a filter may reach, in pixels.
const MAX_REACH: f64 = 2048.0;

/// An intermediate picture: premultiplied, in sRGB or in linear light.
#[derive(Clone)]
struct Image {
    pixels: Rc<Vec<u32>>,
    linear: bool,
    /// The part of the area it may have anything in.
    region: Area,
}

/// The filter functions of CSS (Filter Effects, section 8), with colours
/// and lengths worked out.
#[derive(Clone, Debug)]
enum Function {
    Blur(f64),
    Shadow {
        color: Color,
        offset: (f64, f64),
        blur: f64,
    },
    Matrix(Box<[f64; 20]>),
    /// Each colour channel times a number, and one added.
    Linear(f64, f64),
    Opacity(f64),
}

#[derive(Clone, Debug)]
enum Effect {
    Element(usize),
    Function(Function),
}

/// What the `filter` property asks for, in order.
pub(super) struct Filter {
    effects: Vec<Effect>,
}

impl Filter {
    /// `None` if nothing is to be done: one mistake, or filter that is not
    /// there, voids the whole list.
    pub fn parse(renderer: &Renderer<'_>, style: &Style) -> Option<Self> {
        let mut rest = style.filter.as_deref()?.trim();
        let mut effects = Vec::new();
        while !rest.is_empty() {
            if rest.starts_with("url(") {
                let (id, after) = url(rest)?;
                effects.push(Effect::Element(renderer.reference(Some(id), "filter")?));
                rest = after.trim_start();
                continue;
            }
            let (name, inside) = rest.split_once('(')?;
            let mut depth = 0;
            let end = inside.find(|c| {
                match c {
                    '(' => depth += 1,
                    ')' if depth == 0 => return true,
                    ')' => depth -= 1,
                    _ => {}
                }
                false
            })?;
            effects.push(Effect::Function(function(
                name.trim(),
                inside[..end].trim(),
                style,
            )?));
            rest = inside[end + 1..].trim_start();
        }
        (!effects.is_empty()).then_some(Self { effects })
    }

    /// Draws an element with `draw` and filters it, for the pixels `seen`.
    /// `None` if nothing is left to see.
    pub fn run<'a>(
        &self,
        renderer: &mut Renderer<'a>,
        seen: Area,
        bounds: Option<Rect>,
        style: &Style,
        state: &State,
        draw: impl FnOnce(&mut Renderer<'a>, &mut Layer) -> io::Result<()>,
    ) -> io::Result<Option<Layer>> {
        // Pixels past the edges reach in as far as the filters do.
        let (mut x, mut y) = (0, 0);
        for effect in &self.effects {
            let (dx, dy) = match effect {
                Effect::Element(filter) => reach(renderer, *filter, bounds, state),
                Effect::Function(function) => function.reach(state),
            };
            (x, y) = (x + dx, y + dy);
        }
        // From much farther off than the picture is large, too little comes
        // in to see.
        let most = 2 * seen.width().max(seen.height()) as i32 + 16;
        (x, y) = (x.min(most), y.min(most));
        let mut area = Area {
            x0: seen.x0.saturating_sub(x),
            y0: seen.y0.saturating_sub(y),
            x1: seen.x1.saturating_add(x),
            y1: seen.y1.saturating_add(y),
        };
        if let [Effect::Element(filter)] = self.effects[..] {
            let Some(region) = region(renderer, filter, bounds, style, state) else {
                return Ok(None);
            };
            area = area.intersect(area_around(region.transformed(state.matrix)));
        }
        if area.is_empty() {
            return Ok(None);
        }
        renderer.worked(area.pixels() as u64)?;
        let mut layer = Layer::new(area);
        draw(renderer, &mut layer)?;
        for effect in &self.effects {
            layer = match effect {
                Effect::Element(filter) => {
                    renderer.active.push(*filter);
                    let done = apply(renderer, *filter, layer, bounds, style, state);
                    renderer.active.pop();
                    done?
                }
                Effect::Function(function) => {
                    renderer.worked(area.pixels() as u64 * 32)?;
                    function.apply(layer, state)
                }
            };
        }
        Ok(Some(layer))
    }
}

fn function(name: &str, text: &str, style: &Style) -> Option<Function> {
    let length = |text: &str| {
        let length = Length::parse(text)?;
        (length.unit != Unit::Percent).then(|| length.resolve(style.font_size, 0.0))
    };
    let amount = || {
        if text.is_empty() {
            return Some(1.0);
        }
        fraction(text).filter(|&amount| amount >= 0.0)
    };
    Some(match name {
        "blur" if text.is_empty() => Function::Blur(0.0),
        "blur" => Function::Blur(length(text).filter(|&blur| blur >= 0.0)?),
        "drop-shadow" => {
            // The colour, which may hold spaces, is first or last.
            let mut color = None;
            let mut lengths = Vec::new();
            let mut rest = text;
            while !rest.is_empty() {
                let bracket = rest.find('(').filter(|&at| !rest[..at].contains(' '));
                let end = match bracket {
                    Some(at) => at + rest[at..].find(')')? + 1,
                    None => rest.find(char::is_whitespace).unwrap_or(rest.len()),
                };
                let (word, after) = rest.split_at(end);
                rest = after.trim_start();
                if let Some(length) = length(word) {
                    lengths.push(length);
                } else if color.is_none() && (lengths.is_empty() || rest.is_empty()) {
                    color = Some(if word.eq_ignore_ascii_case("currentcolor") {
                        style.color
                    } else {
                        Color::parse(word)?
                    });
                } else {
                    return None;
                }
            }
            let (offset, blur) = match lengths[..] {
                [x, y] => ((x, y), 0.0),
                [x, y, blur] if blur >= 0.0 => ((x, y), blur),
                _ => return None,
            };
            let color = color.unwrap_or(style.color);
            Function::Shadow {
                color,
                offset,
                blur,
            }
        }
        "hue-rotate" => {
            let turned = if text.is_empty() { 0.0 } else { angle(text)? };
            Function::Matrix(Box::new(hue_rotation(turned)))
        }
        "saturate" => Function::Matrix(Box::new(saturation(amount()?))),
        "grayscale" => {
            let keep = 1.0 - amount()?.min(1.0);
            let weights = [0.2126, 0.7152, 0.0722];
            Function::Matrix(Box::new(rows_of(std::array::from_fn(|row| {
                std::array::from_fn(|column| {
                    let own = if row == column { keep } else { 0.0 };
                    weights
                        .get(column)
                        .map_or(0.0, |weight| weight * (1.0 - keep) + own)
                })
            }))))
        }
        "sepia" => {
            let keep = 1.0 - amount()?.min(1.0);
            let sepia = [
                [0.393, 0.769, 0.189],
                [0.349, 0.686, 0.168],
                [0.272, 0.534, 0.131],
            ];
            Function::Matrix(Box::new(rows_of(std::array::from_fn(|row| {
                std::array::from_fn(|column| {
                    let own = if row == column { keep } else { 0.0 };
                    sepia[row]
                        .get(column)
                        .map_or(0.0, |part| part * (1.0 - keep) + own)
                })
            }))))
        }
        "brightness" => Function::Linear(amount()?, 0.0),
        "contrast" => {
            let amount = amount()?;
            Function::Linear(amount, 0.5 - 0.5 * amount)
        }
        "invert" => {
            let amount = amount()?.min(1.0);
            Function::Linear(1.0 - 2.0 * amount, amount)
        }
        "opacity" => Function::Opacity(amount()?.min(1.0)),
        _ => return None,
    })
}

impl Function {
    fn reach(&self, state: &State) -> (i32, i32) {
        let (sx, sy) = state.matrix.scales();
        let (x, y) = match self {
            Self::Blur(blur) => (3.0 * blur, 3.0 * blur),
            Self::Shadow { offset, blur, .. } => {
                (3.0 * blur + offset.0.abs(), 3.0 * blur + offset.1.abs())
            }
            _ => (0.0, 0.0),
        };
        let pixels = |side: f64| side.min(MAX_REACH) as i32 + 2;
        (pixels(x * sx), pixels(y * sy))
    }

    fn apply(&self, layer: Layer, state: &State) -> Layer {
        let area = layer.area;
        let (sx, sy) = state.matrix.scales();
        let pixels = match self {
            Self::Blur(deviation) => blur(&layer.pixels, area, deviation * sx, deviation * sy),
            Self::Shadow {
                color,
                offset,
                blur,
            } => shadow(
                &layer.pixels,
                area,
                solid(*color, 1.0),
                (offset.0 * sx, offset.1 * sy),
                (blur * sx, blur * sy),
            ),
            Self::Matrix(matrix) => recolored(&layer.pixels, matrix),
            Self::Linear(slope, start) => {
                let mut matrix = [0.0; 20];
                for row in 0..3 {
                    matrix[row * 6] = *slope;
                    matrix[row * 5 + 4] = *start;
                }
                matrix[18] = 1.0;
                recolored(&layer.pixels, &matrix)
            }
            Self::Opacity(opacity) => {
                let by = (opacity * 255.0).round() as u8;
                layer.pixels.iter().map(|&pixel| fade(pixel, by)).collect()
            }
        };
        Layer { area, pixels }
    }
}

/// The filter region in user space; `None` if nothing shows.
fn region(
    renderer: &Renderer<'_>,
    filter: usize,
    bounds: Option<Rect>,
    style: &Style,
    state: &State,
) -> Option<Rect> {
    let user_space = renderer.attribute(filter, "filterUnits") == Some("userSpaceOnUse");
    renderer.region(filter, user_space, bounds, style, state)
}

/// Measures of a filter in pixels.
struct Units {
    scale: (f64, f64),
    /// From the coordinates offsets and regions are in to user space.
    unit: Matrix,
    fraction: bool,
}

impl Units {
    fn new(node: &Node, bounds: Option<Rect>, state: &State) -> Self {
        let fraction = node.attribute("primitiveUnits") == Some("objectBoundingBox");
        let unit = match bounds {
            Some(bounds) if fraction => bounds.unit_matrix(),
            _ => Matrix::IDENTITY,
        };
        let (x, y) = state.matrix.scales();
        Self {
            scale: (x * unit.a, y * unit.d),
            unit,
            fraction,
        }
    }

    /// One or two numbers, across and down.
    fn pair(&self, node: &Node, name: &str) -> (f64, f64) {
        let numbers = Numbers::all(node.attribute(name).unwrap_or_default());
        if numbers.len() > 2 {
            return (0.0, 0.0);
        }
        let x = numbers.first().copied().unwrap_or(0.0);
        let y = numbers.get(1).copied().unwrap_or(x);
        (x * self.scale.0, y * self.scale.1)
    }

    fn offset(&self, node: &Node, default: f64) -> (f64, f64) {
        let get = |name| number(node, name, default);
        (get("dx") * self.scale.0, get("dy") * self.scale.1)
    }
}

fn number(node: &Node, name: &str, default: f64) -> f64 {
    let value = node.attribute(name).and_then(fraction);
    value.unwrap_or(default)
}

/// How far pixels may spread, across and down.
fn reach(
    renderer: &Renderer<'_>,
    filter: usize,
    bounds: Option<Rect>,
    state: &State,
) -> (i32, i32) {
    let node = renderer.node(filter);
    let units = Units::new(node, bounds, state);
    let (mut x, mut y) = (2.0, 2.0);
    for &child in &node.children {
        let node = renderer.node(child);
        let (dx, dy) = match node.name.as_str() {
            "feGaussianBlur" => {
                let (x, y) = units.pair(node, "stdDeviation");
                (3.0 * x, 3.0 * y)
            }
            "feDropShadow" => {
                let (x, y) = if node.attribute("stdDeviation").is_some() {
                    units.pair(node, "stdDeviation")
                } else {
                    (2.0 * units.scale.0, 2.0 * units.scale.1)
                };
                let offset = units.offset(node, 2.0);
                (3.0 * x + offset.0.abs(), 3.0 * y + offset.1.abs())
            }
            "feOffset" => units.offset(node, 0.0),
            "feMorphology" => units.pair(node, "radius"),
            "feDisplacementMap" => {
                let scale = number(node, "scale", 0.0) / 2.0;
                (scale * units.scale.0, scale * units.scale.1)
            }
            "feConvolveMatrix" => {
                let (x, y) = units.pair(node, "order");
                (x.max(3.0), y.max(3.0))
            }
            _ => continue,
        };
        (x, y) = (x + dx.abs(), y + dy.abs());
    }
    (x.min(MAX_REACH) as i32, y.min(MAX_REACH) as i32)
}

/// Runs `filter` on what its element drew.
fn apply(
    renderer: &mut Renderer<'_>,
    filter: usize,
    source: Layer,
    bounds: Option<Rect>,
    style: &Style,
    state: &State,
) -> io::Result<Layer> {
    let area = source.area;
    let Some(whole) = region(renderer, filter, bounds, style, state) else {
        return Ok(Layer::new(area));
    };
    let whole_area = area_around(whole.transformed(state.matrix)).intersect(area);
    let node = renderer.node(filter);
    let units = Units::new(node, bounds, state);
    let filter_style = renderer.style_of(filter);
    let mut source = Image {
        pixels: Rc::new(source.pixels),
        linear: false,
        region: whole_area,
    };
    clip(&mut source, area, whole_area);
    // A filter that does nothing leaves nothing.
    let mut last = Image {
        pixels: Rc::new(vec![0; area.pixels()]),
        linear: false,
        region: whole_area,
    };
    let mut is_first = true;
    let mut named: Vec<(&str, Image)> = Vec::new();
    let steps = renderer.linked_children(filter);
    for &child in steps {
        let node = renderer.node(child);
        if !node.is_svg || !node.name.starts_with("fe") {
            continue;
        }
        renderer.worked(area.pixels() as u64 * 8)?;
        let style = filter_style.child(renderer.document, &renderer.sheet, child);
        let input = |name: &str| -> Image {
            match name.trim() {
                "SourceAlpha" => Image {
                    pixels: Rc::new(source.pixels.iter().map(|p| p & 0xff00_0000).collect()),
                    ..source
                },
                // Of what is behind, and of paint without a shape, there is
                // nothing better to give.
                "SourceGraphic" | "FillPaint" | "StrokePaint" | "BackgroundImage"
                | "BackgroundAlpha" => source.clone(),
                name => {
                    let mut known = named.iter().rev();
                    match known.find(|(known, _)| *known == name && !name.is_empty()) {
                        Some((_, image)) => image.clone(),
                        None if is_first => source.clone(),
                        None => last.clone(),
                    }
                }
            }
        };
        let (rect, shown) = {
            let part = |name: &str, axis: usize| {
                let length = Length::parse(node.attribute(name)?)?;
                let whole = [state.view.0, state.view.1][axis];
                let whole = if units.fraction { 1.0 } else { whole };
                Some(length.resolve(style.font_size, whole))
            };
            let given = [
                part("x", 0),
                part("y", 1),
                part("width", 0),
                part("height", 1),
            ];
            // Without a place of its own, a primitive has that of what goes
            // into it.
            let mut from: Option<Area> = None;
            let mut join = |name: Option<&str>| {
                let region = input(name.unwrap_or_default()).region;
                from = Some(from.map_or(region, |from| from.around(region)));
            };
            match node.name.as_str() {
                "feFlood" | "feImage" | "feTile" | "feTurbulence" => {}
                "feMerge" => {
                    for &child in &node.children {
                        let child = renderer.node(child);
                        if child.name == "feMergeNode" {
                            join(child.attribute("in"));
                        }
                    }
                }
                "feBlend" | "feComposite" | "feDisplacementMap" => {
                    join(node.attribute("in"));
                    join(node.attribute("in2"));
                }
                _ => join(node.attribute("in")),
            }
            let default = from.unwrap_or(whole_area);
            if given == [None; 4] {
                (None, default)
            } else {
                // In the units of the filter's primitives.
                let base = units
                    .unit
                    .invert()
                    .map_or(whole, |inverse| whole.transformed(inverse));
                let rect = Rect::new(
                    given[0].unwrap_or(base.x0),
                    given[1].unwrap_or(base.y0),
                    given[2].unwrap_or(base.width()),
                    given[3].unwrap_or(base.height()),
                )
                .transformed(units.unit);
                let shown = area_around(rect.transformed(state.matrix));
                (Some(rect), shown.intersect(whole_area))
            }
        };
        let mut result = if node.name == "feImage" {
            let mut layer = Layer::new(area);
            if let Some(target) = renderer.linked(child) {
                // An element is drawn as `use` would, from the corner of
                // the region.
                let place = rect.unwrap_or(whole);
                let shift = (place.x0, place.y0);
                let inner = state.inside(Matrix::translate(shift.0, shift.1));
                if !renderer.active.contains(&target) && renderer.active.len() < 32 {
                    let parent = renderer.node(target).parent;
                    let parent = parent.map_or_else(Style::default, |at| renderer.style_of(at));
                    renderer.active.push(target);
                    let done = renderer.draw(&mut layer, target, &parent, &inner);
                    renderer.active.pop();
                    done?;
                }
            } else {
                let port = rect.unwrap_or(whole);
                renderer.image(&mut layer, child, &style, state, Some(port))?;
            }
            Image {
                pixels: Rc::new(layer.pixels),
                linear: false,
                region: shown,
            }
        } else {
            let run = Run {
                renderer,
                node,
                style: &style,
                units: &units,
                state,
                area,
                shown,
                subregion: rect.unwrap_or(whole),
                linear: style.linear_filters,
            };
            let (image, work) = run.primitive(&input);
            renderer.worked(work)?;
            image
        };
        // Each primitive shows only in its own region.
        clip(&mut result, area, shown);
        last = result;
        is_first = false;
        if let Some(name) = node.attribute("result") {
            named.push((name.trim(), last.clone()));
        }
    }
    let pixels = in_space(&last, false);
    Ok(Layer {
        area,
        pixels: Rc::unwrap_or_clone(pixels),
    })
}

/// Clears what lies outside `shown`.
fn clip(image: &mut Image, area: Area, shown: Area) {
    let shown = shown.intersect(area);
    if shown == area {
        return;
    }
    let pixels = Rc::make_mut(&mut image.pixels);
    for (y, row) in (area.y0..).zip(pixels.chunks_exact_mut(area.width())) {
        if shown.is_empty() || y < shown.y0 || y >= shown.y1 {
            row.fill(0);
        } else {
            row[..(shown.x0 - area.x0) as usize].fill(0);
            row[(shown.x1 - area.x0) as usize..].fill(0);
        }
    }
}

/// Tables from sRGB to linear light and back.
fn curves() -> &'static [[u8; 256]; 2] {
    static CURVES: OnceLock<[[u8; 256]; 2]> = OnceLock::new();
    CURVES.get_or_init(|| {
        let table = |curve: fn(f64) -> f64| {
            std::array::from_fn(|at| (curve(at as f64 / 255.0) * 255.0).round() as u8)
        };
        [table(to_linear), table(from_linear)]
    })
}

/// The straight colour of a premultiplied pixel, and its alpha.
fn straight(pixel: u32) -> [u8; 4] {
    let [a, r, g, b] = pixel.to_be_bytes();
    if a == 0 {
        return [0; 4];
    }
    let part =
        |value: u8| ((u32::from(value) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8;
    [part(r), part(g), part(b), a]
}

fn curved(pixel: u32, to_linear: bool) -> u32 {
    let table = &curves()[usize::from(!to_linear)];
    let [r, g, b, a] = straight(pixel);
    let part = |value: u8| table[usize::from(value)];
    premultiply(part(r), part(g), part(b), a)
}

/// The pixels of `image` in linear light or in sRGB.
fn in_space(image: &Image, linear: bool) -> Rc<Vec<u32>> {
    if image.linear == linear {
        return image.pixels.clone();
    }
    let convert = image.pixels.iter().map(|&pixel| curved(pixel, linear));
    Rc::new(convert.collect())
}

/// One primitive at work.
struct Run<'r, 'a> {
    renderer: &'r Renderer<'a>,
    node: &'r Node,
    style: &'r Style,
    units: &'r Units,
    state: &'r State,
    area: Area,
    /// Where the primitive's result shows.
    shown: Area,
    /// The primitive's subregion in user space.
    subregion: Rect,
    linear: bool,
}

impl Run<'_, '_> {
    /// The primitive's result, and how much extra work it was.
    fn primitive(&self, input: &dyn Fn(&str) -> Image) -> (Image, u64) {
        let node = self.node;
        let get = |name| {
            in_space(
                &input(node.attribute(name).unwrap_or_default()),
                self.linear,
            )
        };
        let one = || get("in");
        let two = || get("in2");
        let mut work = 0;
        let pixels: Vec<u32> = match node.name.as_str() {
            "feGaussianBlur" => {
                work += self.area.pixels() as u64 * 32;
                let (x, y) = self.units.pair(node, "stdDeviation");
                blur(&one(), self.area, x, y)
            }
            "feOffset" => shifted(&one(), self.area, self.units.offset(node, 0.0)),
            "feDropShadow" => {
                work += self.area.pixels() as u64 * 32;
                let blur = if node.attribute("stdDeviation").is_some() {
                    self.units.pair(node, "stdDeviation")
                } else {
                    (2.0 * self.units.scale.0, 2.0 * self.units.scale.1)
                };
                let offset = self.units.offset(node, 2.0);
                shadow(&one(), self.area, self.flood(), offset, blur)
            }
            "feFlood" => vec![self.flood(); self.area.pixels()],
            "feMerge" => {
                let mut out = vec![0; self.area.pixels()];
                for &child in &node.children {
                    let child = self.renderer.node(child);
                    if child.name != "feMergeNode" {
                        continue;
                    }
                    let name = child.attribute("in").unwrap_or_default();
                    let image = in_space(&input(name), self.linear);
                    for (pixel, &top) in out.iter_mut().zip(image.iter()) {
                        *pixel = over(top, *pixel);
                    }
                    work += self.area.pixels() as u64;
                }
                out
            }
            "feBlend" => {
                let blend = node.attribute("mode").and_then(Blend::parse);
                let blend = blend.unwrap_or(Blend::Normal);
                let pairs = one();
                let below = two();
                let pairs = pairs.iter().zip(below.iter());
                pairs
                    .map(|(&s, &b)| {
                        if blend == Blend::Normal {
                            over(s, b)
                        } else {
                            blended(s, b, blend)
                        }
                    })
                    .collect()
            }
            "feComposite" => self.composite(&one(), &two()),
            "feColorMatrix" => self.color_matrix(&one()),
            "feComponentTransfer" => self.transfer(&one()),
            "feMorphology" => {
                let (x, y) = self.units.pair(node, "radius");
                let grow = node.attribute("operator") == Some("dilate");
                morphology(&one(), self.area, x, y, grow)
            }
            "feConvolveMatrix" => {
                let (pixels, cost) = self.convolve(&one());
                work += cost;
                pixels
            }
            "feDisplacementMap" => self.displace(&one(), &two()),
            "feTile" => self.tiled(&input(node.attribute("in").unwrap_or_default())),
            "feTurbulence" => {
                let (pixels, cost) = self.turbulence();
                work += cost;
                pixels
            }
            "feDiffuseLighting" | "feSpecularLighting" => self.lighting(&one()),
            _ => vec![0; self.area.pixels()],
        };
        let image = Image {
            pixels: Rc::new(pixels),
            linear: self.linear,
            region: self.shown,
        };
        (image, work)
    }

    fn flood(&self) -> u32 {
        let color = solid(self.style.flood, self.style.flood_opacity);
        if self.linear {
            curved(color, true)
        } else {
            color
        }
    }

    fn pixel(&self, pixels: &[u32], x: i64, y: i64) -> u32 {
        let (width, height) = (self.area.width() as i64, self.area.height() as i64);
        if x < 0 || y < 0 || x >= width || y >= height {
            return 0;
        }
        pixels[(y * width + x) as usize]
    }

    /// Repeats the region `image` is in.
    fn tiled(&self, image: &Image) -> Vec<u32> {
        let tile = image.region.intersect(self.area);
        let mut out = vec![0; self.area.pixels()];
        if tile.is_empty() {
            return out;
        }
        let from = in_space(image, self.linear);
        let width = self.area.width();
        for (y, row) in (self.area.y0..).zip(out.chunks_exact_mut(width)) {
            let y = tile.y0 + (y - tile.y0).rem_euclid(tile.y1 - tile.y0);
            let line = &from[(y - self.area.y0) as usize * width..][..width];
            for (x, pixel) in (self.area.x0..).zip(row) {
                let x = tile.x0 + (x - tile.x0).rem_euclid(tile.x1 - tile.x0);
                *pixel = line[(x - self.area.x0) as usize];
            }
        }
        out
    }

    fn composite(&self, top: &[u32], below: &[u32]) -> Vec<u32> {
        let operator = self.node.attribute("operator").unwrap_or("over");
        let k = ["k1", "k2", "k3", "k4"].map(|name| number(self.node, name, 0.0) as f32);
        let mix = |a: u32, b: u32| {
            let (aa, ba) = ((a >> 24) as u8, (b >> 24) as u8);
            let add = |a: u32, b: u32| {
                let (a, b) = (a.to_be_bytes(), b.to_be_bytes());
                u32::from_be_bytes(std::array::from_fn(|i| a[i].saturating_add(b[i])))
            };
            match operator {
                "in" => fade(a, ba),
                "out" => fade(a, 255 - ba),
                "atop" => add(fade(a, ba), fade(b, 255 - aa)),
                "xor" => add(fade(a, 255 - ba), fade(b, 255 - aa)),
                "lighter" => add(a, b),
                "arithmetic" => {
                    let (a, b) = (a.to_be_bytes(), b.to_be_bytes());
                    let mut out: [u8; 4] = std::array::from_fn(|i| {
                        let (a, b) = (f32::from(a[i]) / 255.0, f32::from(b[i]) / 255.0);
                        let value = k[0] * a * b + k[1] * a + k[2] * b + k[3];
                        (value.clamp(0.0, 1.0) * 255.0).round() as u8
                    });
                    for at in 1..4 {
                        out[at] = out[at].min(out[0]);
                    }
                    u32::from_be_bytes(out)
                }
                _ => over(a, b),
            }
        };
        top.iter().zip(below).map(|(&a, &b)| mix(a, b)).collect()
    }

    fn color_matrix(&self, pixels: &[u32]) -> Vec<u32> {
        let values = self.node.attribute("values").map(Numbers::all);
        let first = values.as_ref().and_then(|values| values.first().copied());
        let matrix: [f64; 20] = match self.node.attribute("type").unwrap_or("matrix") {
            "saturate" => saturation(first.unwrap_or(1.0)),
            "hueRotate" => hue_rotation(first.unwrap_or(0.0)),
            "luminanceToAlpha" => {
                let mut matrix = [0.0; 20];
                matrix[15..18].copy_from_slice(&[0.2125, 0.7154, 0.0721]);
                matrix
            }
            _ => match values.and_then(|values| values.try_into().ok()) {
                Some(matrix) => matrix,
                None => return pixels.to_vec(),
            },
        };
        recolored(pixels, &matrix)
    }

    fn transfer(&self, pixels: &[u32]) -> Vec<u32> {
        let mut tables: [[u8; 256]; 4] =
            std::array::from_fn(|_| std::array::from_fn(|at| at as u8));
        for &child in &self.node.children {
            let node = self.renderer.node(child);
            let Some(channel) = ["feFuncR", "feFuncG", "feFuncB", "feFuncA"]
                .iter()
                .position(|name| *name == node.name)
            else {
                continue;
            };
            let values = Numbers::all(node.attribute("tableValues").unwrap_or_default());
            let get = |name, default| number(node, name, default);
            let kind = node.attribute("type").unwrap_or("identity");
            tables[channel] = std::array::from_fn(|at| {
                let value = at as f64 / 255.0;
                let out = match kind {
                    "table" if values.len() == 1 => values[0],
                    "table" if values.len() > 1 => {
                        let steps = (values.len() - 1) as f64;
                        let step = ((value * steps) as usize).min(values.len() - 2);
                        let part = value * steps - step as f64;
                        values[step] + part * (values[step + 1] - values[step])
                    }
                    "discrete" if !values.is_empty() => {
                        let step = (value * values.len() as f64) as usize;
                        values[step.min(values.len() - 1)]
                    }
                    "linear" => get("slope", 1.0) * value + get("intercept", 0.0),
                    "gamma" => {
                        get("amplitude", 1.0) * value.powf(get("exponent", 1.0))
                            + get("offset", 0.0)
                    }
                    _ => value,
                };
                (out.clamp(0.0, 1.0) * 255.0).round() as u8
            });
        }
        pixels
            .iter()
            .map(|&pixel| {
                let color = straight(pixel);
                let [r, g, b, a] = std::array::from_fn(|at| tables[at][usize::from(color[at])]);
                premultiply(r, g, b, a)
            })
            .collect()
    }

    fn convolve(&self, pixels: &[u32]) -> (Vec<u32>, u64) {
        let node = self.node;
        let order = Numbers::all(node.attribute("order").unwrap_or("3"));
        let columns = order.first().copied().unwrap_or(3.0);
        let rows = order.get(1).copied().unwrap_or(columns);
        let kernel = Numbers::all(node.attribute("kernelMatrix").unwrap_or_default());
        let valid = |size: f64| (1.0..=64.0).contains(&size) && size.fract() == 0.0;
        if !valid(columns) || !valid(rows) || kernel.len() != (columns * rows) as usize {
            return (pixels.to_vec(), 0);
        }
        let (columns, rows) = (columns as i64, rows as i64);
        let sum: f64 = kernel.iter().sum();
        let divisor = number(node, "divisor", 0.0);
        let divisor = if divisor != 0.0 {
            divisor
        } else if sum.abs() < 1e-9 {
            1.0
        } else {
            sum
        };
        let bias = number(node, "bias", 0.0) * 255.0;
        let target = |name, size: i64| number(node, name, (size / 2) as f64) as i64;
        let (tx, ty) = (target("targetX", columns), target("targetY", rows));
        if !(0..columns).contains(&tx) || !(0..rows).contains(&ty) {
            return (pixels.to_vec(), 0);
        }
        let keep_alpha = node.attribute("preserveAlpha") == Some("true");
        let edge = node.attribute("edgeMode").unwrap_or("duplicate");
        let (width, height) = (self.area.width() as i64, self.area.height() as i64);
        let place = |value: i64, size: i64| match edge {
            "wrap" => value.rem_euclid(size),
            "none" => value,
            _ => value.clamp(0, size - 1),
        };
        let out = (0..pixels.len() as i64).map(|at| {
            let (x, y) = (at % width, at / width);
            let mut sums = [0.0; 4];
            for row in 0..rows {
                for column in 0..columns {
                    // The kernel is applied turned around.
                    let weight = kernel[(rows * columns - 1 - row * columns - column) as usize];
                    if weight == 0.0 {
                        continue;
                    }
                    let from = (place(x - tx + column, width), place(y - ty + row, height));
                    let pixel = self.pixel(pixels, from.0, from.1);
                    let color = if keep_alpha {
                        straight(pixel)
                    } else {
                        let [a, r, g, b] = pixel.to_be_bytes();
                        [r, g, b, a]
                    };
                    for (sum, value) in sums.iter_mut().zip(color) {
                        *sum += weight * f64::from(value);
                    }
                }
            }
            let byte = |sum: f64| (sum / divisor + bias).round().clamp(0.0, 255.0) as u8;
            let [r, g, b, a] = sums.map(byte);
            if keep_alpha {
                premultiply(r, g, b, (pixels[at as usize] >> 24) as u8)
            } else {
                u32::from_be_bytes([a, r.min(a), g.min(a), b.min(a)])
            }
        });
        let work = pixels.len() as u64 * kernel.len() as u64;
        // Too large a kernel is refused after this by the caller's budget.
        if work > 1 << 32 {
            return (pixels.to_vec(), work);
        }
        (out.collect(), work)
    }

    fn displace(&self, pixels: &[u32], map: &[u32]) -> Vec<u32> {
        let scale = number(self.node, "scale", 0.0);
        let (sx, sy) = (scale * self.units.scale.0, scale * self.units.scale.1);
        let channel = |name: &str| match self.node.attribute(name) {
            Some("R") => 0,
            Some("G") => 1,
            Some("B") => 2,
            _ => 3,
        };
        let (cx, cy) = (channel("xChannelSelector"), channel("yChannelSelector"));
        let width = self.area.width() as i64;
        map.iter()
            .zip(0..)
            .map(|(&map, at)| {
                let color = straight(map).map(|value| f64::from(value) / 255.0 - 0.5);
                let x = (at % width) as f64 + 0.5 + sx * color[cx];
                let y = (at / width) as f64 + 0.5 + sy * color[cy];
                self.pixel(pixels, x.floor() as i64, y.floor() as i64)
            })
            .collect()
    }

    fn turbulence(&self) -> (Vec<u32>, u64) {
        let node = self.node;
        let frequency = Numbers::all(node.attribute("baseFrequency").unwrap_or_default());
        let mut fx = frequency.first().copied().unwrap_or(0.0);
        let mut fy = frequency.get(1).copied().unwrap_or(fx);
        let octaves = number(node, "numOctaves", 1.0);
        let empty = vec![0; self.area.pixels()];
        if octaves <= 0.0 || fx < 0.0 || fy < 0.0 {
            return (empty, 0);
        }
        let octaves = (octaves.trunc() as usize).clamp(1, 12);
        let mut base_stitch = None;
        if node.attribute("stitchTiles") == Some("stitch") {
            let tile = self.subregion;
            if fx != 0.0 && tile.width() > 0.0 {
                let lo = (tile.width() * fx).floor() / tile.width();
                let hi = (tile.width() * fx).ceil() / tile.width();
                fx = if fx / lo < hi / fx { lo } else { hi };
            }
            if fy != 0.0 && tile.height() > 0.0 {
                let lo = (tile.height() * fy).floor() / tile.height();
                let hi = (tile.height() * fy).ceil() / tile.height();
                fy = if fy / lo < hi / fy { lo } else { hi };
            }
            let width = (tile.width() * fx + 0.5).floor() as i64;
            let height = (tile.height() * fy + 0.5).floor() as i64;
            let wrap_x = (tile.x0 * fx) as i64 + 4096 + width;
            let wrap_y = (tile.y0 * fy) as i64 + 4096 + height;
            base_stitch = Some(Stitch {
                width,
                height,
                wrap_x,
                wrap_y,
            });
        }
        let noise = Noise::new(number(node, "seed", 0.0));
        let fractal = node.attribute("type") == Some("fractalNoise");
        let Some(inverse) = self.state.matrix.invert() else {
            return (empty, 0);
        };
        let mut out = empty;
        let mut pixels = out.iter_mut();
        for y in self.area.y0..self.area.y1 {
            for x in self.area.x0..self.area.x1 {
                let point = inverse.apply((f64::from(x) + 0.5, f64::from(y) + 0.5));
                let [r, g, b, a] = std::array::from_fn(|channel| {
                    let (mut sum, mut at, mut ratio) = (0.0, (point.0 * fx, point.1 * fy), 1.0);
                    let mut stitch = base_stitch;
                    for _ in 0..octaves {
                        let value = noise.at(channel, at, stitch);
                        sum += if fractal { value } else { value.abs() } / ratio;
                        at = (at.0 * 2.0, at.1 * 2.0);
                        ratio *= 2.0;
                        if let Some(s) = &mut stitch {
                            s.width *= 2;
                            s.wrap_x = 2 * s.wrap_x - 4096;
                            s.height *= 2;
                            s.wrap_y = 2 * s.wrap_y - 4096;
                        }
                    }
                    let value = if fractal { (sum + 1.0) / 2.0 } else { sum };
                    (value.clamp(0.0, 1.0) * 255.0).round() as u8
                });
                if let Some(pixel) = pixels.next() {
                    *pixel = premultiply(r, g, b, a);
                }
            }
        }
        (out, self.area.pixels() as u64 * octaves as u64 * 40)
    }

    /// Sections 15.14 and 15.22: light on the alpha channel as a relief.
    fn lighting(&self, pixels: &[u32]) -> Vec<u32> {
        let node = self.node;
        let specular = node.name == "feSpecularLighting";
        let relief = number(node, "surfaceScale", 1.0);
        let constant = if specular {
            number(node, "specularConstant", 1.0)
        } else {
            number(node, "diffuseConstant", 1.0)
        };
        let exponent = number(node, "specularExponent", 1.0).clamp(1.0, 128.0);
        // How clear the light's colour is says nothing.
        let light = Color {
            alpha: 1.0,
            ..self.style.lighting
        };
        let color = solid(light, 1.0);
        let color = if self.linear {
            curved(color, true)
        } else {
            color
        };
        let [_, r, g, b] = color.to_be_bytes().map(f64::from);
        let source = node
            .children
            .iter()
            .map(|&child| self.renderer.node(child))
            .find(|node| {
                matches!(
                    node.name.as_str(),
                    "feDistantLight" | "fePointLight" | "feSpotLight"
                )
            });
        let Some(source) = source else {
            return vec![0; pixels.len()];
        };
        let get = |name| number(source, name, 0.0);
        let depth = self.state.matrix.mean_scale();
        // Positions in pixels, relative to the area.
        let place = |x: f64, y: f64, z: f64| {
            let point = self.units.unit.apply((x, y));
            let point = self.state.matrix.apply(point);
            (
                point.0 - f64::from(self.area.x0),
                point.1 - f64::from(self.area.y0),
                z * depth,
            )
        };
        let unit = |(x, y, z): (f64, f64, f64)| {
            let length = (x * x + y * y + z * z).sqrt();
            if length == 0.0 {
                (0.0, 0.0, 0.0)
            } else {
                (x / length, y / length, z / length)
            }
        };
        let distant = {
            let (sin_a, cos_a) = get("azimuth").to_radians().sin_cos();
            let (sin_e, cos_e) = get("elevation").to_radians().sin_cos();
            (source.name == "feDistantLight").then_some((cos_a * cos_e, sin_a * cos_e, sin_e))
        };
        let light = place(get("x"), get("y"), get("z"));
        let spot = (source.name == "feSpotLight").then(|| {
            let at = place(get("pointsAtX"), get("pointsAtY"), get("pointsAtZ"));
            let axis = unit((at.0 - light.0, at.1 - light.1, at.2 - light.2));
            let focus = number(source, "specularExponent", 1.0);
            let cone = source.attribute("limitingConeAngle").and_then(fraction);
            (
                axis,
                focus,
                cone.map(|angle| angle.abs().to_radians().cos()),
            )
        });
        let (width, height) = (self.area.width() as i64, self.area.height() as i64);
        let alpha = |x: i64, y: i64| {
            let (x, y) = (x.clamp(0, width - 1), y.clamp(0, height - 1));
            f64::from(pixels[(y * width + x) as usize] >> 24) / 255.0
        };
        (0..pixels.len() as i64)
            .map(|at| {
                let (x, y) = (at % width, at / width);
                let slope = |a: [f64; 3], b: [f64; 3]| {
                    (a[0] + 2.0 * a[1] + a[2] - b[0] - 2.0 * b[1] - b[2]) / 4.0
                };
                let column = |dx: i64| [-1, 0, 1].map(|dy| alpha(x + dx, y + dy));
                let row = |dy: i64| [-1, 0, 1].map(|dx| alpha(x + dx, y + dy));
                let normal = unit((
                    -relief * depth * slope(column(1), column(-1)),
                    -relief * depth * slope(row(1), row(-1)),
                    1.0,
                ));
                let toward = distant.unwrap_or_else(|| {
                    unit((
                        light.0 - x as f64,
                        light.1 - y as f64,
                        light.2 - relief * depth * alpha(x, y),
                    ))
                });
                let dot =
                    |a: (f64, f64, f64), b: (f64, f64, f64)| a.0 * b.0 + a.1 * b.1 + a.2 * b.2;
                let mut strength = 1.0;
                if let Some((axis, focus, cone)) = spot {
                    let facing = -dot(toward, axis);
                    strength = if facing <= 0.0 || cone.is_some_and(|cone| facing < cone) {
                        0.0
                    } else {
                        facing.powf(focus)
                    };
                }
                let shine = if specular {
                    let half = unit((toward.0, toward.1, toward.2 + 1.0));
                    constant * dot(normal, half).max(0.0).powf(exponent)
                } else {
                    constant * dot(normal, toward).max(0.0)
                };
                let part = |value: f64| (value * shine * strength).round().clamp(0.0, 255.0) as u8;
                let (r, g, b) = (part(r), part(g), part(b));
                let alpha = if specular { r.max(g).max(b) } else { 255 };
                u32::from_be_bytes([alpha, r, g, b])
            })
            .collect()
    }
}

fn shifted(pixels: &[u32], area: Area, (dx, dy): (f64, f64)) -> Vec<u32> {
    // Past any area, how far does not matter.
    let pixels_of = |by: f64| by.round().clamp(-1e6, 1e6) as i64;
    let (dx, dy) = (pixels_of(dx), pixels_of(dy));
    let (width, height) = (area.width() as i64, area.height() as i64);
    (0..pixels.len() as i64)
        .map(|at| {
            let (x, y) = (at % width - dx, at / width - dy);
            let inside = (0..width).contains(&x) && (0..height).contains(&y);
            if inside {
                pixels[(y * width + x) as usize]
            } else {
                0
            }
        })
        .collect()
}

/// `source` over its shadow in `color`.
fn shadow(
    source: &[u32],
    area: Area,
    color: u32,
    offset: (f64, f64),
    deviation: (f64, f64),
) -> Vec<u32> {
    let shadow: Vec<u32> = blur(source, area, deviation.0, deviation.1)
        .iter()
        .map(|&pixel| fade(color, (pixel >> 24) as u8))
        .collect();
    let shadow = shifted(&shadow, area, offset);
    let pairs = source.iter().zip(shadow);
    pairs.map(|(&source, below)| over(source, below)).collect()
}

/// Section 15.10: colours of which 1 keeps all and 0 leaves none.
fn saturation(s: f64) -> [f64; 20] {
    let row = |r: f64, g: f64, b: f64| {
        let part = |weight: f64, own: f64| weight + (own - weight) * s;
        [part(0.213, r), part(0.715, g), part(0.072, b), 0.0, 0.0]
    };
    rows_of([row(1.0, 0.0, 0.0), row(0.0, 1.0, 0.0), row(0.0, 0.0, 1.0)])
}

fn hue_rotation(degrees: f64) -> [f64; 20] {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let weights = [0.213, 0.715, 0.072];
    let sines = [
        [-0.213, -0.715, 0.928],
        [0.143, 0.140, -0.283],
        [-0.787, 0.715, 0.072],
    ];
    rows_of(std::array::from_fn(|row| {
        std::array::from_fn(|column| {
            if column >= 3 {
                return 0.0;
            }
            let own = f64::from(u8::from(row == column));
            weights[column] + cos * (own - weights[column]) + sin * sines[row][column]
        })
    }))
}

/// Colours (not multiplied by alpha) through a matrix of four rows of five.
fn recolored(pixels: &[u32], matrix: &[f64; 20]) -> Vec<u32> {
    let matrix = matrix.map(|value| value as f32);
    pixels
        .iter()
        .map(|&pixel| {
            let color = straight(pixel).map(|value| f32::from(value) / 255.0);
            let [r, g, b, a] = std::array::from_fn(|row| {
                let m = &matrix[row * 5..row * 5 + 5];
                let sum: f32 = m.iter().zip(color).map(|(m, part)| m * part).sum();
                ((sum + m[4]).clamp(0.0, 1.0) * 255.0).round() as u8
            });
            premultiply(r, g, b, a)
        })
        .collect()
}

/// A colour matrix of three rows, leaving alpha as it is.
fn rows_of(rows: [[f64; 5]; 3]) -> [f64; 20] {
    let mut matrix = [0.0; 20];
    for (to, from) in matrix.chunks_exact_mut(5).zip(rows) {
        to.copy_from_slice(&from);
    }
    matrix[18] = 1.0;
    matrix
}

/// A pixel's channels in 256ths, for blurring.
type Fine = [u16; 4];

/// How a blur of some deviation is worked out.
enum Kernel {
    /// Each pixel's part, from the middle outward.
    Weights(Vec<f32>),
    /// Three averages of the pixels before and after, which come within 3%
    /// of a Gaussian (section 15.17) whatever its size.
    Boxes([(usize, usize); 3]),
}

impl Kernel {
    /// `None` for no blur.
    fn new(deviation: f64) -> Option<Self> {
        if deviation < 0.01 {
            return None;
        }
        if deviation < 2.0 {
            let reach = (deviation * 3.0).ceil() as usize;
            let mut weights: Vec<f32> = (0..=reach)
                .map(|at| (-((at * at) as f64) / (2.0 * deviation * deviation)).exp() as f32)
                .collect();
            let sum = weights[0] + 2.0 * weights[1..].iter().sum::<f32>();
            weights.iter_mut().for_each(|weight| *weight /= sum);
            return Some(Self::Weights(weights));
        }
        let size = deviation * 3.0 * (2.0 * std::f64::consts::PI).sqrt() / 4.0 + 0.5;
        // Sums of more pixels would not fit.
        let size = size.min(60_000.0) as usize;
        let half = size / 2;
        Some(Self::Boxes(if size % 2 == 1 {
            [(half, half); 3]
        } else {
            // Two of even size, half a pixel off either way, and an odd one.
            [(half, half - 1), (half - 1, half), (half, half)]
        }))
    }
}

/// Blurs by standard deviations of `x` and `y` pixels.
fn blur(pixels: &[u32], area: Area, x: f64, y: f64) -> Vec<u32> {
    let kernels = (Kernel::new(x), Kernel::new(y));
    if x < 0.0 || y < 0.0 || matches!(kernels, (None, None)) {
        return pixels.to_vec();
    }
    let (width, height) = (area.width(), area.height());
    let fine = |pixel: &u32| pixel.to_be_bytes().map(|value| u16::from(value) << 8);
    let mut values: Vec<Fine> = pixels.iter().map(fine).collect();
    if let Some(kernel) = &kernels.0 {
        let mut out = vec![[0; 4]; width];
        for (row, source) in values
            .chunks_exact_mut(width)
            .zip(pixels.chunks_exact(width))
        {
            if source.iter().any(|&pixel| pixel != 0) {
                blur_row(row, &mut out, kernel);
            }
        }
    }
    if let Some(kernel) = &kernels.1 {
        blur_down(&mut values, width, height, kernel);
    }
    values
        .iter()
        .map(|value| {
            let [a, r, g, b] = value.map(|value| (value.saturating_add(128) >> 8) as u8);
            u32::from_be_bytes([a, r.min(a), g.min(a), b.min(a)])
        })
        .collect()
}

/// `sum` with `more` added and `less` taken away.
fn slide(sum: &mut [u32; 4], more: Option<&Fine>, less: Option<&Fine>) {
    for at in 0..4 {
        let more = more.map_or(0, |more| u32::from(more[at]));
        let less = less.map_or(0, |less| u32::from(less[at]));
        sum[at] = sum[at] + more - less;
    }
}

/// Blurs a row in place, with nothing beyond its ends.
fn blur_row(row: &mut [Fine], out: &mut [Fine], kernel: &Kernel) {
    match kernel {
        Kernel::Weights(weights) => {
            let reach = weights.len() - 1;
            for (at, out) in out.iter_mut().enumerate() {
                let mut value = [0f32; 4];
                let from = at.saturating_sub(reach);
                let to = (at + reach + 1).min(row.len());
                for (near, pixel) in row[from..to].iter().enumerate() {
                    let weight = weights[(from + near).abs_diff(at)];
                    for (value, &part) in value.iter_mut().zip(pixel) {
                        *value += f32::from(part) * weight;
                    }
                }
                *out = value.map(|value| (value + 0.5) as u16);
            }
            row.copy_from_slice(out);
        }
        Kernel::Boxes(boxes) => {
            for &(before, after) in boxes {
                let scale = 1.0 / (before + after + 1) as f32;
                let mut sum = [0; 4];
                for pixel in row.iter().take(after) {
                    slide(&mut sum, Some(pixel), None);
                }
                for (at, out) in out.iter_mut().enumerate() {
                    let gone = at.checked_sub(before + 1).map(|at| &row[at]);
                    slide(&mut sum, row.get(at + after), gone);
                    *out = sum.map(|sum| (sum as f32 * scale + 0.5) as u16);
                }
                row.copy_from_slice(out);
            }
        }
    }
}

/// Blurs all columns at once, a row at a time.
fn blur_down(values: &mut Vec<Fine>, width: usize, height: usize, kernel: &Kernel) {
    let mut out = vec![[0; 4]; values.len()];
    match kernel {
        Kernel::Weights(weights) => {
            let reach = weights.len() - 1;
            let mut sums = vec![[0f32; 4]; width];
            for (y, out) in out.chunks_exact_mut(width).enumerate() {
                sums.fill([0.5; 4]);
                for near in y.saturating_sub(reach)..(y + reach + 1).min(height) {
                    let weight = weights[near.abs_diff(y)];
                    let row = &values[near * width..][..width];
                    for (sum, pixel) in sums.iter_mut().zip(row) {
                        for (sum, &part) in sum.iter_mut().zip(pixel) {
                            *sum += f32::from(part) * weight;
                        }
                    }
                }
                for (out, sum) in out.iter_mut().zip(&sums) {
                    *out = sum.map(|value| value as u16);
                }
            }
            std::mem::swap(values, &mut out);
        }
        Kernel::Boxes(boxes) => {
            let mut sums = vec![[0u32; 4]; width];
            for &(before, after) in boxes {
                let scale = 1.0 / (before + after + 1) as f32;
                sums.fill([0; 4]);
                let row = |at: usize| (at < height).then(|| &values[at * width..][..width]);
                for row in (0..after).map_while(row) {
                    for (sum, pixel) in sums.iter_mut().zip(row) {
                        slide(sum, Some(pixel), None);
                    }
                }
                for (y, out) in out.chunks_exact_mut(width).enumerate() {
                    if let Some(row) = row(y + after) {
                        for (sum, pixel) in sums.iter_mut().zip(row) {
                            slide(sum, Some(pixel), None);
                        }
                    }
                    if let Some(row) = y.checked_sub(before + 1).and_then(row) {
                        for (sum, pixel) in sums.iter_mut().zip(row) {
                            slide(sum, None, Some(pixel));
                        }
                    }
                    for (out, sum) in out.iter_mut().zip(&sums) {
                        *out = sum.map(|sum| (sum as f32 * scale + 0.5) as u16);
                    }
                }
                std::mem::swap(values, &mut out);
            }
        }
    }
}

/// Spreads (or shrinks) by taking the most (or least) of each rectangle.
fn morphology(pixels: &[u32], area: Area, x: f64, y: f64, grow: bool) -> Vec<u32> {
    if x < 0.0 || y < 0.0 || x == 0.0 || y == 0.0 {
        return pixels.to_vec();
    }
    let (width, height) = (area.width(), area.height());
    let pick = |a: u32, b: u32| {
        let (a, b) = (a.to_be_bytes(), b.to_be_bytes());
        u32::from_be_bytes(std::array::from_fn(|i| {
            if grow { a[i].max(b[i]) } else { a[i].min(b[i]) }
        }))
    };
    let start = if grow { 0 } else { u32::MAX };
    // The best of each window, from the best up to and from each block's
    // ends: the cost does not grow with the radius.
    let pass = |line: &[u32], radius: usize, out: &mut [u32]| {
        let size = 2 * radius + 1;
        let outside = 0;
        let padded: Vec<u32> = std::iter::repeat_n(outside, radius)
            .chain(line.iter().copied())
            .chain(std::iter::repeat_n(outside, radius))
            .collect();
        let mut forward = padded.clone();
        let mut backward = padded;
        for block in forward.chunks_mut(size) {
            let mut best = start;
            for value in block {
                best = pick(best, *value);
                *value = best;
            }
        }
        for block in backward.chunks_mut(size) {
            let mut best = start;
            for value in block.iter_mut().rev() {
                best = pick(best, *value);
                *value = best;
            }
        }
        for (at, out) in out.iter_mut().enumerate() {
            *out = pick(backward[at], forward[at + size - 1]);
        }
    };
    let radius = |value: f64, size: usize| (value.round() as usize).min(size);
    let (rx, ry) = (radius(x, width), radius(y, height));
    let mut across = vec![0; pixels.len()];
    for (row, out) in pixels
        .chunks_exact(width)
        .zip(across.chunks_exact_mut(width))
    {
        pass(row, rx, out);
    }
    let mut column = vec![0; height];
    let mut result = vec![0; height];
    for x in 0..width {
        for (to, from) in column.iter_mut().zip(across[x..].iter().step_by(width)) {
            *to = *from;
        }
        pass(&column, ry, &mut result);
        for (to, from) in across[x..].iter_mut().step_by(width).zip(&result) {
            *to = *from;
        }
    }
    across
}

#[derive(Clone, Copy)]
struct Stitch {
    width: i64,
    height: i64,
    wrap_x: i64,
    wrap_y: i64,
}

/// The noise of section 15.24, after the C code printed there.
struct Noise {
    lattice: [usize; 514],
    gradients: [[(f64, f64); 514]; 4],
}

impl Noise {
    fn new(seed: f64) -> Self {
        const SIZE: usize = 256;
        let mut seed = seed.trunc().clamp(-2e9, 2e9) as i64;
        if seed <= 0 {
            seed = -(seed % (2_147_483_647 - 1)) + 1;
        }
        let mut random = || {
            seed = 16807 * (seed % 127_773) - 2836 * (seed / 127_773);
            if seed <= 0 {
                seed += 2_147_483_647;
            }
            seed
        };
        let mut lattice = [0; 514];
        let mut gradients = [[(0.0, 0.0); 514]; 4];
        for channel in &mut gradients {
            for (at, gradient) in channel[..SIZE].iter_mut().enumerate() {
                lattice[at] = at;
                let mut part = || (random() % 512 - 256) as f64 / 256.0;
                let (x, y) = (part(), part());
                let length = x.hypot(y);
                *gradient = if length == 0.0 {
                    (0.0, 0.0)
                } else {
                    (x / length, y / length)
                };
            }
        }
        for at in (1..SIZE).rev() {
            lattice.swap(at, (random() % SIZE as i64) as usize);
        }
        for at in 0..SIZE + 2 {
            lattice[SIZE + at] = lattice[at];
            for channel in &mut gradients {
                channel[SIZE + at] = channel[at];
            }
        }
        Self { lattice, gradients }
    }

    fn at(&self, channel: usize, (x, y): (f64, f64), stitch: Option<Stitch>) -> f64 {
        let split = |value: f64, wrap: Option<(i64, i64)>| {
            let value = value + 4096.0;
            let whole = value.floor();
            let mut b0 = whole as i64;
            let mut b1 = b0 + 1;
            if let Some((wrap, span)) = wrap
                && span > 0
            {
                if b0 >= wrap {
                    b0 -= span;
                }
                if b1 >= wrap {
                    b1 -= span;
                }
            }
            ((b0 & 255) as usize, (b1 & 255) as usize, value - whole)
        };
        let ((x0, x1, rx), (y0, y1, ry)) = (
            split(x, stitch.map(|s| (s.wrap_x, s.width))),
            split(y, stitch.map(|s| (s.wrap_y, s.height))),
        );
        let (i, j) = (self.lattice[x0], self.lattice[x1]);
        let corner = |index: usize, dx: f64, dy: f64| {
            let (gx, gy) = self.gradients[channel][self.lattice[index]];
            dx * gx + dy * gy
        };
        let ease = |t: f64| t * t * (3.0 - 2.0 * t);
        let mix = |t: f64, a: f64, b: f64| a + t * (b - a);
        let (sx, sy) = (ease(rx), ease(ry));
        let top = mix(sx, corner(i + y0, rx, ry), corner(j + y0, rx - 1.0, ry));
        let below = mix(
            sx,
            corner(i + y1, rx, ry - 1.0),
            corner(j + y1, rx - 1.0, ry - 1.0),
        );
        mix(sy, top, below)
    }
}
