//! Drawing a document: its elements in order, with their styles, clips,
//! masks, and groups.

use super::filter;
use super::geometry::{Matrix, Path, Point, Rect, Stroke, stroke};
use super::paint::{Layer, Mask, Shader, Spread, area_around, gradient_colors, solid};
use super::raster::{Area, Rule};
use super::style::{Blend, Paint, Sheet, Step, Style};
use super::text;
use super::value::{Color, Length, Numbers, fit, fraction, transform, view_box};
use super::xml::{Document, Node};
use crate::ArgbImage;
use std::collections::HashMap;
use std::io;
use std::rc::Rc;

/// How deep elements that use others may nest.
const MAX_DEPTH: usize = 96;
/// Work done at most, in pixels touched and lines followed: a few seconds'.
const BUDGET: u64 = 3_000_000_000;
/// The longest side of a pattern's tile, in pixels.
const MAX_TILE: f64 = 4096.0;

/// What is around an element being drawn.
#[derive(Clone)]
pub(super) struct State {
    /// From the element's coordinates to pixels.
    pub matrix: Matrix,
    /// The viewport's size, which percentages are of.
    pub view: Point,
    clip: Option<Rc<Mask>>,
    /// Inside a marker: the fill and stroke of its shape.
    context: Option<Rc<(Option<Shader>, Option<Shader>)>>,
}

impl State {
    pub fn new(matrix: Matrix, view: Point) -> Self {
        Self {
            matrix,
            view,
            clip: None,
            context: None,
        }
    }

    pub fn inside(&self, matrix: Matrix) -> Self {
        Self {
            matrix: self.matrix.then_inner(matrix),
            ..self.clone()
        }
    }

    fn clipped(&self, mask: Mask) -> Self {
        let clip = match &self.clip {
            Some(clip) => clip.intersect(&mask),
            None => mask,
        };
        Self {
            clip: Some(Rc::new(clip)),
            ..self.clone()
        }
    }

    /// What a length across (0), down (1), or of neither (2) is measured
    /// against.
    fn whole(&self, axis: usize) -> f64 {
        match axis {
            0 => self.view.0,
            1 => self.view.1,
            _ => ((self.view.0.powi(2) + self.view.1.powi(2)) / 2.0).sqrt(),
        }
    }
}

pub(super) struct Renderer<'a> {
    pub document: &'a Document,
    pub sheet: Sheet,
    ids: HashMap<&'a str, usize>,
    /// Elements being drawn that others may lead back to.
    pub active: Vec<usize>,
    work: u64,
    /// Drawings inside drawings, from the outermost.
    pub nested: usize,
    pub fonts: text::Fonts,
    /// Whether anything is painted as what it is used by is.
    has_context: bool,
}

type Done = io::Result<()>;

impl<'a> Renderer<'a> {
    pub fn new(document: &'a Document, nested: usize) -> Self {
        let mut sheet = Sheet::default();
        let mut ids = HashMap::new();
        for (index, node) in document.nodes.iter().enumerate() {
            let kind = node.attribute("type").unwrap_or_default();
            if node.is_svg
                && node.name == "style"
                && (kind.is_empty() || kind.eq_ignore_ascii_case("text/css"))
            {
                sheet.add(&document.text_of(index));
            }
            if let Some(id) = node.attribute("id") {
                ids.entry(id).or_insert(index);
            }
        }
        Self {
            document,
            sheet,
            ids,
            active: Vec::new(),
            work: 0,
            nested,
            has_context: document.nodes.iter().any(|node| {
                let mut values = node.attributes.iter().map(|(_, value)| value);
                values.any(|value| value.contains("context-"))
            }),
            fonts: text::Fonts::default(),
        }
    }

    pub fn node(&self, index: usize) -> &'a Node {
        &self.document.nodes[index]
    }

    /// Counts work done, and stops a drawing that needs too much.
    pub fn worked(&mut self, amount: u64) -> Done {
        self.work += amount;
        if self.work > BUDGET {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "The drawing is too complex.",
            ));
        }
        Ok(())
    }

    fn layer(&mut self, area: Area) -> io::Result<Layer> {
        self.worked(area.pixels() as u64)?;
        Ok(Layer::new(area))
    }

    /// The element called `id`, if it is a `name`.
    fn find(&self, id: &str, name: &str) -> Option<usize> {
        let index = *self.ids.get(id)?;
        (self.node(index).is_svg && self.node(index).name == name).then_some(index)
    }

    /// The style of an element that is not drawn where it stands.
    pub fn style_of(&self, index: usize) -> Style {
        let mut chain = vec![index];
        while let Some(parent) = self.node(chain[chain.len() - 1]).parent {
            chain.push(parent);
        }
        chain.iter().rev().fold(Style::default(), |style, &node| {
            style.child(self.document, &self.sheet, node)
        })
    }

    pub fn length(
        &self,
        index: usize,
        name: &str,
        axis: usize,
        style: &Style,
        state: &State,
    ) -> Option<f64> {
        let length = style
            .geometry
            .length(name)
            .or_else(|| Length::parse(self.node(index).attribute(name)?))?;
        Some(length.resolve(style.font_size, state.whole(axis)))
    }

    /// Whether the conditions of an element (`systemLanguage` and others)
    /// hold.
    pub fn applies(&self, index: usize) -> bool {
        let node = self.node(index);
        let extensions = node.attribute("requiredExtensions");
        let language = node.attribute("systemLanguage");
        extensions.is_none_or(|list| list.trim().is_empty())
            && language.is_none_or(|list| {
                let mut languages = list.split(',');
                languages.any(|language| language.trim().starts_with("en"))
            })
    }

    /// Draws an element whose parent has the style `parent`.
    pub fn draw(&mut self, layer: &mut Layer, index: usize, parent: &Style, state: &State) -> Done {
        let node = self.node(index);
        if !node.is_svg || !self.applies(index) {
            return Ok(());
        }
        if !is_drawn(node) {
            return Ok(());
        }
        self.worked(3000)?;
        let style = parent.child(self.document, &self.sheet, index);
        if !style.displayed {
            return Ok(());
        }
        let state = match self.element_transform(index, &style, state)? {
            Some(matrix) => state.inside(matrix),
            None => state.clone(),
        };
        if !state.matrix.is_finite() {
            return Ok(());
        }
        self.with_effects(layer, index, &style, &state, None)
    }

    /// Draws an element inside the group its effects need.
    fn with_effects(
        &mut self,
        layer: &mut Layer,
        index: usize,
        style: &Style,
        state: &State,
        size: Option<Point>,
    ) -> Done {
        let mut state = state.clone();
        let mut bounds = None;
        if let Some(clip) = self.reference(style.clip_path.as_deref(), "clipPath") {
            let around = self.bounds(index, style, &state, false)?;
            let mask = self.clip_mask(clip, around, &state, layer.area)?;
            state = state.clipped(mask);
            bounds = Some(around);
        }
        let mask = self.reference(style.mask.as_deref(), "mask");
        let filter = filter::Filter::parse(self, style);
        let group = mask.is_some()
            || filter.is_some()
            || style.opacity < 1.0
            || style.blend != Blend::Normal
            || style.isolated;
        if !group || style.opacity == 0.0 {
            return if group {
                Ok(())
            } else {
                self.content(layer, index, style, &state, size)
            };
        }
        let bounds = match bounds {
            Some(bounds) => bounds,
            None if mask.is_some() || filter.is_some() => {
                self.bounds(index, style, &state, false)?
            }
            None => None,
        };
        let shown = match &state.clip {
            Some(clip) => layer.area.intersect(clip.area),
            None => layer.area,
        };
        if shown.is_empty() {
            return Ok(());
        }
        let painted = self.bounds(index, style, &state, true)?;
        let painted = painted.map(|rect| area_around(rect.transformed(state.matrix).grow(1.0)));
        let mut group = if let Some(filter) = filter {
            // Filters work along the axes: what is turned or slanted is
            // filtered upright and turned after.
            let mut inner = State {
                clip: None,
                ..state.clone()
            };
            let (sx, sy) = state.matrix.scales();
            let upright = state.matrix.b.abs() + state.matrix.c.abs() < 1e-9 * (sx + sy);
            let mut seen = shown;
            if !upright {
                inner.matrix = Matrix::scale(sx, sy);
                let Some(inverse) = state.matrix.invert() else {
                    return Ok(());
                };
                let pixels = Rect::new(
                    shown.x0.into(),
                    shown.y0.into(),
                    shown.width() as f64,
                    shown.height() as f64,
                );
                seen = area_around(
                    pixels
                        .transformed(inner.matrix.then_inner(inverse))
                        .grow(2.0),
                );
            }
            let Some(filtered) =
                filter.run(self, seen, bounds, style, &inner, |this, source| {
                    this.content(source, index, style, &inner, size)
                })?
            else {
                return Ok(());
            };
            if upright {
                filtered
            } else {
                self.turned(&filtered, inner.matrix, state.matrix, shown)?
            }
        } else {
            let Some(area) = painted.map(|area| area.intersect(shown)) else {
                return Ok(());
            };
            if area.is_empty() {
                return Ok(());
            }
            let mut group = self.layer(area)?;
            let inner = State {
                clip: None,
                ..state.clone()
            };
            self.content(&mut group, index, style, &inner, size)?;
            group
        };
        if let Some(mask) = mask {
            let mask = self.mask(mask, bounds, style, &state, group.area)?;
            group.mask(&mask);
        }
        self.worked(group.area.pixels() as u64)?;
        layer.draw(&group, style.opacity, style.blend, state.clip.as_deref());
        Ok(())
    }

    /// `drawn`, made with the matrix `from`, as `to` would have it.
    fn turned(&mut self, drawn: &Layer, from: Matrix, to: Matrix, area: Area) -> io::Result<Layer> {
        let mut out = self.layer(area)?;
        let place = Matrix::translate(drawn.area.x0.into(), drawn.area.y0.into());
        let (width, height) = (drawn.area.width(), drawn.area.height());
        let place = from
            .invert()
            .map(|from| to.then_inner(from).then_inner(place));
        let Some((place, inverse)) = place.and_then(|place| Some((place, place.invert()?))) else {
            return Ok(out);
        };
        let shader = Shader::Pixels {
            inverse,
            width,
            height,
            pixels: Rc::new(drawn.pixels.clone()),
            repeat: false,
            smooth: true,
            opacity: 255,
        };
        let sheet = Path::rect(Rect::new(0.0, 0.0, width as f64, height as f64));
        let work = out.fill(&sheet.flatten(place), (Rule::NonZero, false), &shader, None);
        self.worked(work * 8)?;
        Ok(out)
    }

    /// The `name` that `id` stands for, unless it is being drawn already.
    pub fn reference(&self, id: Option<&str>, name: &str) -> Option<usize> {
        let found = self.find(id?, name)?;
        (!self.active.contains(&found) && self.active.len() < MAX_DEPTH).then_some(found)
    }

    /// Draws an element itself; `size` is that of a `symbol` or `svg` as
    /// the `use` that shows it gives it.
    fn content(
        &mut self,
        layer: &mut Layer,
        index: usize,
        style: &Style,
        state: &State,
        size: Option<Point>,
    ) -> Done {
        let node = self.node(index);
        if let Some(size) = size {
            return self.viewport(layer, index, size, style, state);
        }
        match node.name.as_str() {
            "g" | "a" => self.children(layer, index, style, state),
            "switch" => {
                let children = node.children.iter().copied();
                let first = children
                    .filter(|&child| is_drawn(self.node(child)))
                    .find(|&child| self.applies(child));
                first.map_or(Ok(()), |child| self.draw(layer, child, style, state))
            }
            // The caller has set up the document's own viewport.
            "svg" if index == 0 => self.children(layer, index, style, state),
            "svg" => {
                let size = (
                    self.length(index, "width", 0, style, state)
                        .unwrap_or(state.view.0),
                    self.length(index, "height", 1, style, state)
                        .unwrap_or(state.view.1),
                );
                self.viewport(layer, index, size, style, state)
            }
            "use" => self.used(layer, index, style, state),
            "image" => self.image(layer, index, style, state, None),
            "text" => {
                let spans = text::layout(self, index, style, state)?;
                let bounds = text::bounds(&spans);
                for span in &spans {
                    self.shape(layer, &span.path, bounds, &span.style, state, None)?;
                }
                Ok(())
            }
            _ => {
                let Some(path) = self.path(index, style, state) else {
                    return Ok(());
                };
                // Dashes are measured in the length the path says it has.
                let own = node.attribute("pathLength").and_then(fraction);
                let longer = own.map_or(1.0, |own| match own {
                    0.0 => 0.0,
                    own if own > 0.0 => path.length() / own,
                    _ => 1.0,
                });
                self.shape(layer, &path, path.bounds(), style, state, Some(longer))
            }
        }
    }

    /// Draws the whole document in a viewport of `state`'s size.
    pub fn root(&mut self, layer: &mut Layer, parent: &Style, state: &State) -> Done {
        let style = parent.child(self.document, &self.sheet, 0);
        if !style.displayed || !self.applies(0) {
            return Ok(());
        }
        let mut state = state.clone();
        if let Some(matrix) = style.transform.as_deref().and_then(transform) {
            // The outermost drawing turns around its middle.
            let mut style = style.clone();
            let half = Length::percent(50.0);
            style.transform_origin = style.transform_origin.or(Some([half; 2]));
            state = state.inside(around_origin(matrix, &style, state.view));
        }
        let root = self.node(0);
        if let Some(view) = root.attribute("viewBox").and_then(view_box) {
            let port = Rect::new(0.0, 0.0, state.view.0, state.view.1);
            let (matrix, _) = fit(view, port, root.attribute("preserveAspectRatio"));
            state = state.inside(matrix);
            state.view = (view.width(), view.height());
        }
        if let Some(color) = style.background {
            layer.pixels.fill(solid(color, 1.0));
        }
        self.with_effects(layer, 0, &style, &state, None)
    }

    pub fn children(
        &mut self,
        layer: &mut Layer,
        index: usize,
        style: &Style,
        state: &State,
    ) -> Done {
        for &child in &self.node(index).children {
            self.draw(layer, child, style, state)?;
        }
        Ok(())
    }

    /// Draws the children of a nested `svg`, or a `symbol` or `marker`, in
    /// a viewport of `size` at the element's position.
    fn viewport(
        &mut self,
        layer: &mut Layer,
        index: usize,
        size: Point,
        style: &Style,
        state: &State,
    ) -> Done {
        if size.0 <= 0.0 || size.1 <= 0.0 {
            return Ok(());
        }
        let node = self.node(index);
        let at = |name, axis| self.length(index, name, axis, style, state).unwrap_or(0.0);
        let (x, y) = if node.name == "svg" {
            (at("x", 0), at("y", 1))
        } else {
            (0.0, 0.0)
        };
        let port = Rect::new(x, y, size.0, size.1);
        let mut inner = state.clone();
        if !style.overflows {
            let mut mask = Mask::new(self.visible(port, state, layer.area));
            let work = mask.add(&Path::rect(port).flatten(state.matrix), Rule::NonZero, None);
            self.worked(work + mask.area.pixels() as u64)?;
            inner = state.clipped(mask);
        }
        let view = node.attribute("viewBox").map(view_box);
        inner = match view {
            Some(Some(view)) => {
                let (matrix, _) = fit(view, port, node.attribute("preserveAspectRatio"));
                inner.view = (view.width(), view.height());
                inner.inside(matrix)
            }
            // A view box of no size shows nothing.
            Some(None)
                if node
                    .attribute("viewBox")
                    .map(Numbers::all)
                    .is_some_and(|n| n.len() == 4) =>
            {
                return Ok(());
            }
            _ => {
                inner.view = size;
                inner.inside(Matrix::translate(x, y))
            }
        };
        self.children(layer, index, style, &inner)
    }

    /// The pixels of `area` that `rect` can touch.
    fn visible(&self, rect: Rect, state: &State, area: Area) -> Area {
        let area = area.intersect(area_around(rect.transformed(state.matrix)));
        if area.is_empty() {
            return Area {
                x0: 0,
                y0: 0,
                x1: 0,
                y1: 0,
            };
        }
        match &state.clip {
            Some(clip) => area.intersect(clip.area),
            None => area,
        }
    }

    /// The children of `index`, or of the first like it that it names which
    /// has any.
    pub fn linked_children(&self, index: usize) -> &'a [usize] {
        let mut at = index;
        for _ in 0..MAX_DEPTH {
            let node = self.node(at);
            if node.children.iter().any(|&child| self.node(child).is_svg) {
                return &node.children;
            }
            match self.linked(at) {
                Some(next) if self.node(next).name == node.name => at = next,
                _ => break,
            }
        }
        &[]
    }

    /// An attribute of `index`, or of the first like it that it names
    /// which has it.
    pub fn attribute(&self, index: usize, name: &str) -> Option<&'a str> {
        let mut at = index;
        for _ in 0..MAX_DEPTH {
            let node = self.node(at);
            if let Some(value) = node.attribute(name) {
                return Some(value);
            }
            at = self
                .linked(at)
                .filter(|&next| self.node(next).name == node.name)?;
        }
        None
    }

    /// The element that `href` names.
    pub fn linked(&self, index: usize) -> Option<usize> {
        let id = self
            .node(index)
            .attribute("href")?
            .trim()
            .strip_prefix('#')?;
        self.ids.get(id).copied()
    }

    /// The element a `use` names, unless it is being drawn already.
    fn target(&self, index: usize) -> Option<usize> {
        let target = self.linked(index)?;
        let mut ancestor = Some(index);
        while let Some(at) = ancestor {
            if at == target {
                return None;
            }
            ancestor = self.node(at).parent;
        }
        (!self.active.contains(&target) && self.active.len() < MAX_DEPTH).then_some(target)
    }

    fn used(&mut self, layer: &mut Layer, index: usize, style: &Style, state: &State) -> Done {
        let Some(target) = self.target(index) else {
            return Ok(());
        };
        let at = |name, axis| self.length(index, name, axis, style, state).unwrap_or(0.0);
        let mut state = state.inside(Matrix::translate(at("x", 0), at("y", 1)));
        if self.has_context {
            let bounds = self.bounds(index, style, &state, false)?;
            state.context = Some(Rc::new((
                self.shader(&style.fill, 1.0, bounds, style, &state)?,
                self.shader(&style.stroke, 1.0, bounds, style, &state)?,
            )));
        }
        self.active.push(target);
        let node = self.node(target);
        let done = if matches!(node.name.as_str(), "symbol" | "svg") && node.is_svg {
            // Its size comes from the `use`.
            let target_style = style.child(self.document, &self.sheet, target);
            let mut state = match own_transform(&target_style, &state) {
                Some(matrix) => state.inside(matrix),
                None => state,
            };
            let side = |name, axis: usize| {
                let own = self
                    .length(index, name, axis, style, &state)
                    .or_else(|| self.length(target, name, axis, &target_style, &state));
                own.unwrap_or(state.whole(axis))
            };
            let size = (side("width", 0), side("height", 1));
            if node.name == "symbol" {
                let x = self
                    .length(target, "x", 0, &target_style, &state)
                    .unwrap_or(0.0);
                let y = self
                    .length(target, "y", 1, &target_style, &state)
                    .unwrap_or(0.0);
                state = state.inside(Matrix::translate(x, y));
            }
            if target_style.displayed {
                self.with_effects(layer, target, &target_style, &state, Some(size))
            } else {
                Ok(())
            }
        } else {
            self.draw(layer, target, style, &state)
        };
        self.active.pop();
        done
    }

    /// The path of a basic shape.
    pub fn path(&self, index: usize, style: &Style, state: &State) -> Option<Path> {
        let node = self.node(index);
        let get = |name, axis| self.length(index, name, axis, style, state);
        let at = |name, axis| get(name, axis).unwrap_or(0.0);
        Some(match node.name.as_str() {
            "path" => Path::parse(
                style
                    .geometry
                    .d
                    .as_deref()
                    .or_else(|| node.attribute("d"))?,
            ),
            "rect" => {
                let rect = Rect::new(at("x", 0), at("y", 1), at("width", 0), at("height", 1));
                if rect.width() <= 0.0 || rect.height() <= 0.0 {
                    return None;
                }
                let radius = |name, axis| get(name, axis).filter(|&radius| radius >= 0.0);
                let (rx, ry) = (radius("rx", 0), radius("ry", 1));
                let (rx, ry) = (rx.or(ry).unwrap_or(0.0), ry.or(rx).unwrap_or(0.0));
                Path::round_rect(rect, rx, ry)
            }
            "circle" => {
                let radius = get("r", 2).filter(|&radius| radius > 0.0)?;
                Path::ellipse((at("cx", 0), at("cy", 1)), radius, radius)
            }
            "ellipse" => {
                let radius = |name, axis| get(name, axis).filter(|&radius| radius >= 0.0);
                let (rx, ry) = (radius("rx", 0), radius("ry", 1));
                let (rx, ry) = (rx.or(ry)?, ry.or(rx)?);
                if rx <= 0.0 || ry <= 0.0 {
                    return None;
                }
                Path::ellipse((at("cx", 0), at("cy", 1)), rx, ry)
            }
            "line" => {
                let mut path = Path::default();
                path.move_to((at("x1", 0), at("y1", 1)));
                path.line_to((at("x2", 0), at("y2", 1)));
                path
            }
            "polyline" | "polygon" => {
                let numbers = Numbers::all(node.attribute("points")?);
                let mut points = numbers.as_chunks::<2>().0.iter().map(|&[x, y]| (x, y));
                let mut path = Path::default();
                path.move_to(points.next()?);
                points.for_each(|point| path.line_to(point));
                if node.name == "polygon" {
                    path.close();
                }
                path
            }
            _ => return None,
        })
    }

    fn stroke_style(&self, style: &Style, state: &State) -> Option<Stroke> {
        let whole = state.whole(2);
        let resolve = |length: Length| length.resolve(style.font_size, whole);
        let width = resolve(style.stroke_width);
        (width > 0.0 && style.stroke != Paint::None).then(|| Stroke {
            width,
            cap: style.cap,
            join: style.join,
            miter_limit: style.miter_limit,
            dashes: style.dashes.iter().map(|&dash| resolve(dash)).collect(),
            dash_offset: resolve(style.dash_offset),
        })
    }

    /// Fills and strokes a path, and puts markers on it. `longer` is how
    /// much longer it is than it says; text has none, and no markers.
    fn shape(
        &mut self,
        layer: &mut Layer,
        path: &Path,
        bounds: Option<Rect>,
        style: &Style,
        state: &State,
        longer: Option<f64>,
    ) -> Done {
        if !style.visible || path.0.is_empty() {
            return Ok(());
        }
        for step in style.paint_order {
            if step == Step::Markers {
                if longer.is_some() {
                    self.markers(layer, path, style, state)?;
                }
            } else if step == Step::Stroke {
                let Some(mut outline) = self.stroke_style(style, state) else {
                    continue;
                };
                let scale = longer.unwrap_or(1.0);
                for dash in &mut outline.dashes {
                    *dash *= scale;
                }
                outline.dash_offset *= scale;
                let shader =
                    self.shader(&style.stroke, style.stroke_opacity, bounds, style, state)?;
                if let Some(shader) = shader {
                    let lines = if style.non_scaling_stroke {
                        let mut transformed = path.clone();
                        transformed.transform(state.matrix);
                        stroke(&transformed, &outline, Matrix::IDENTITY)
                    } else {
                        stroke(path, &outline, state.matrix)
                    };
                    self.worked(lines.iter().map(|line| line.points.len() as u64 * 4).sum())?;
                    let rule = (Rule::NonZero, style.crisp && longer.is_some());
                    let work = layer.fill(&lines, rule, &shader, state.clip.as_deref());
                    self.worked(work)?;
                }
            } else {
                let shader = self.shader(&style.fill, style.fill_opacity, bounds, style, state)?;
                if let Some(shader) = shader {
                    let lines = path.flatten(state.matrix);
                    let rule = (style.fill_rule, style.crisp && longer.is_some());
                    let work = layer.fill(&lines, rule, &shader, state.clip.as_deref());
                    self.worked(work)?;
                }
            }
        }
        Ok(())
    }

    /// What `paint` draws with; `None` for nothing.
    fn shader(
        &mut self,
        paint: &Paint,
        opacity: f64,
        bounds: Option<Rect>,
        style: &Style,
        state: &State,
    ) -> io::Result<Option<Shader>> {
        let color = match paint {
            Paint::None => return Ok(None),
            Paint::Color(color) => *color,
            Paint::Current => style.color,
            Paint::ContextFill | Paint::ContextStroke => {
                let Some(context) = &state.context else {
                    return Ok(None);
                };
                let shader = if *paint == Paint::ContextFill {
                    &context.0
                } else {
                    &context.1
                };
                return Ok(shader.clone());
            }
            Paint::Server(id, fallback) => {
                let server = self.ids.get(id.as_str()).copied();
                let shader = match server.map(|at| (at, self.node(at).name.as_str())) {
                    Some((at, "linearGradient" | "radialGradient")) => {
                        self.gradient(at, opacity, bounds, state)
                    }
                    Some((at, "pattern")) => self.pattern(at, opacity, bounds, style, state)?,
                    _ => None,
                };
                return match fallback {
                    Some(fallback) if shader.is_none() => {
                        self.shader(fallback, opacity, bounds, style, state)
                    }
                    _ => Ok(shader),
                };
            }
        };
        let color = solid(color, opacity);
        Ok((color != 0).then_some(Shader::Solid(color)))
    }

    /// The elements a gradient or pattern takes what it lacks from, itself
    /// first.
    fn chain(&self, index: usize) -> Vec<usize> {
        // Gradients give each other what both kinds have, patterns only
        // patterns.
        let kind = |at: usize| self.node(at).name == "pattern";
        let is_paint = |at: usize| {
            matches!(
                self.node(at).name.as_str(),
                "pattern" | "linearGradient" | "radialGradient"
            )
        };
        let mut chain = vec![index];
        while let Some(id) = self.node(chain[chain.len() - 1]).attribute("href") {
            let next = id.trim().strip_prefix('#').and_then(|id| self.ids.get(id));
            match next {
                Some(&next)
                    if !chain.contains(&next)
                        && chain.len() < MAX_DEPTH
                        && is_paint(next)
                        && kind(next) == kind(index) =>
                {
                    chain.push(next);
                }
                _ => break,
            }
        }
        chain
    }

    fn gradient(
        &self,
        index: usize,
        opacity: f64,
        bounds: Option<Rect>,
        state: &State,
    ) -> Option<Shader> {
        let chain = self.chain(index);
        let get = |name: &str| chain.iter().find_map(|&at| self.node(at).attribute(name));
        let mut stops: Vec<(f64, Color)> = Vec::new();
        let holder = chain.iter().find(|&&at| {
            let children = self.node(at).children.iter();
            children
                .clone()
                .any(|&child| self.node(child).name == "stop")
        });
        let holder = *holder?;
        let style = self.style_of(holder);
        for &child in &self.node(holder).children {
            if self.node(child).name != "stop" {
                continue;
            }
            let stop = style.child(self.document, &self.sheet, child);
            let offset = self.node(child).attribute("offset").and_then(fraction);
            let offset = offset.unwrap_or(0.0).clamp(0.0, 1.0);
            let offset = offset.max(stops.last().map_or(0.0, |&(last, _)| last));
            let color = Color {
                alpha: stop.stop_color.alpha * stop.stop_opacity,
                ..stop.stop_color
            };
            stops.push((offset, color));
        }
        let &(_, last) = stops.last()?;
        let user_space = get("gradientUnits") == Some("userSpaceOnUse");
        let mut matrix = state.matrix;
        if !user_space {
            // Without an area there is nothing to measure by.
            let bounds = bounds.filter(|b| b.width() > 0.0 && b.height() > 0.0)?;
            matrix = matrix.then_inner(bounds.unit_matrix());
        }
        let own_style = self.style_of(index);
        if let Some(own) = get("gradientTransform").and_then(transform)
            && own.invert().is_some()
        {
            let whole = if user_space { state.view } else { (1.0, 1.0) };
            matrix = matrix.then_inner(around_origin(own, &own_style, whole));
        }
        let kind = &self.node(index).name;
        let same = chain.iter().filter(|&&at| self.node(at).name == *kind);
        let number = |name: &str, axis: usize, default: Length| {
            let mut given = same.clone().filter_map(|&at| self.node(at).attribute(name));
            let length = given.find_map(Length::parse).unwrap_or(default);
            let whole = if user_space { state.whole(axis) } else { 1.0 };
            length.resolve(style.font_size, whole)
        };
        let spread = match get("spreadMethod") {
            Some("reflect") => Spread::Reflect,
            Some("repeat") => Spread::Repeat,
            _ => Spread::Pad,
        };
        let one_color = Some(Shader::Solid(solid(last, opacity)));
        if stops.len() == 1 {
            return one_color;
        }
        let (inner, focal) = if self.node(index).name == "linearGradient" {
            let from = (number("x1", 0, Length::ZERO), number("y1", 1, Length::ZERO));
            let to = (
                number("x2", 0, Length::percent(100.0)),
                number("y2", 1, Length::ZERO),
            );
            let (x, y) = (to.0 - from.0, to.1 - from.1);
            if x == 0.0 && y == 0.0 {
                return one_color;
            }
            (Matrix::new(x, y, -y, x, from.0, from.1), None)
        } else {
            let half = Length::percent(50.0);
            let (cx, cy) = (number("cx", 0, half), number("cy", 1, half));
            let r = number("r", 2, half);
            if r <= 0.0 {
                return one_color;
            }
            let focus = |name: &str, axis, center: f64| {
                same.clone()
                    .find(|&&at| self.node(at).attribute(name).is_some())
                    .map_or(center, |_| number(name, axis, half))
            };
            let mut focal = (
                (focus("fx", 0, cx) - cx) / r,
                (focus("fy", 1, cy) - cy) / r,
                (number("fr", 2, Length::ZERO) / r).clamp(0.0, 1.0),
            );
            // A focus outside the circle is moved to its edge.
            let distance = focal.0.hypot(focal.1);
            if distance > 0.999 {
                focal.0 *= 0.999 / distance;
                focal.1 *= 0.999 / distance;
            }
            (Matrix::new(r, 0.0, 0.0, r, cx, cy), Some(focal))
        };
        Some(Shader::Gradient {
            inverse: matrix.then_inner(inner).invert()?,
            focal,
            spread,
            colors: Rc::new(gradient_colors(&stops, opacity, own_style.linear_gradients)),
        })
    }

    fn pattern(
        &mut self,
        index: usize,
        opacity: f64,
        bounds: Option<Rect>,
        outer: &Style,
        state: &State,
    ) -> io::Result<Option<Shader>> {
        let chain = self.chain(index);
        if self.active.contains(&index) || self.active.len() >= MAX_DEPTH {
            return Ok(None);
        }
        let get = |name: &str| chain.iter().find_map(|&at| self.node(at).attribute(name));
        let user_space = get("patternUnits") == Some("userSpaceOnUse");
        let number = |name: &str, axis: usize| {
            let length = get(name).and_then(Length::parse).unwrap_or(Length::ZERO);
            let whole = if user_space { state.whole(axis) } else { 1.0 };
            length.resolve(outer.font_size, whole)
        };
        let mut tile = Rect::new(
            number("x", 0),
            number("y", 1),
            number("width", 0),
            number("height", 1),
        );
        let sized = bounds.filter(|b| b.width() > 0.0 && b.height() > 0.0);
        if !user_space {
            let Some(bounds) = sized else {
                return Ok(None);
            };
            tile = tile.transformed(bounds.unit_matrix());
        }
        if tile.width() <= 0.0 || tile.height() <= 0.0 {
            return Ok(None);
        }
        let own = get("patternTransform").and_then(transform);
        let own = own.filter(|own| own.invert().is_some());
        let own = own.map_or(Matrix::IDENTITY, |own| {
            let style = self.style_of(index);
            match sized.filter(|_| !user_space) {
                Some(bounds) => {
                    let corner = Matrix::translate(bounds.x0, bounds.y0);
                    let back = Matrix::translate(-bounds.x0, -bounds.y0);
                    let whole = (bounds.width(), bounds.height());
                    let own = back.then_inner(own).then_inner(corner);
                    let own = around_origin(own, &style, whole);
                    corner.then_inner(own).then_inner(back)
                }
                None => around_origin(own, &style, state.view),
            }
        });
        let matrix = state.matrix.then_inner(own);
        let (sx, sy) = matrix.scales();
        // Near whole sizes are taken as whole: such tiles stay sharp.
        let side = |size: f64| {
            let near = size.round();
            let whole = if (size - near).abs() < 0.01 {
                near
            } else {
                size.ceil()
            };
            whole.clamp(1.0, MAX_TILE)
        };
        let (width, height) = (side(tile.width() * sx), side(tile.height() * sy));
        let to_tile = Matrix::scale(width / tile.width(), height / tile.height())
            .then_inner(Matrix::translate(-tile.x0, -tile.y0));
        let mut inner = State::new(to_tile, state.view);
        if let Some(view) = get("viewBox").and_then(view_box) {
            let (fitted, _) = fit(view, tile, get("preserveAspectRatio"));
            inner = inner.inside(fitted);
            inner.view = (view.width(), view.height());
        } else {
            // The contents start at the tile's own corner.
            inner = inner.inside(Matrix::translate(tile.x0, tile.y0));
            if get("patternContentUnits") == Some("objectBoundingBox") {
                let Some(bounds) = sized else {
                    return Ok(None);
                };
                inner = inner.inside(Matrix::scale(bounds.width(), bounds.height()));
            }
        }
        let holder = chain.iter().copied().find(|&at| {
            let mut children = self.node(at).children.iter();
            children.any(|&child| self.node(child).is_svg)
        });
        let Some(holder) = holder else {
            return Ok(None);
        };
        let Some(inverse) = matrix.invert() else {
            return Ok(None);
        };
        let area = Area {
            x0: 0,
            y0: 0,
            x1: width as i32,
            y1: height as i32,
        };
        let mut layer = self.layer(area)?;
        let style = self.style_of(holder);
        self.active.push(index);
        let done = self.children(&mut layer, holder, &style, &inner);
        self.active.pop();
        done?;
        Ok(Some(Shader::Pixels {
            inverse: to_tile.then_inner(inverse),
            width: area.width(),
            height: area.height(),
            pixels: Rc::new(layer.pixels),
            repeat: true,
            smooth: true,
            opacity: (opacity * 255.0).round() as u8,
        }))
    }

    /// Where a `clipPath` lets its element show.
    fn clip_mask(
        &mut self,
        clip: usize,
        bounds: Option<Rect>,
        state: &State,
        area: Area,
    ) -> io::Result<Mask> {
        let node = self.node(clip);
        let style = self.style_of(clip);
        let mut inner = State {
            clip: None,
            ..state.clone()
        };
        if let Some(matrix) = own_transform(&style, state) {
            inner = inner.inside(matrix);
        }
        if node.attribute("clipPathUnits") == Some("objectBoundingBox") {
            let bounds = bounds.unwrap_or(Rect::new(0.0, 0.0, 0.0, 0.0));
            inner = inner.inside(bounds.unit_matrix());
        }
        let area = state
            .clip
            .as_ref()
            .map_or(area, |clip| area.intersect(clip.area));
        let mut mask = Mask::new(if area.is_empty() {
            Area {
                x0: 0,
                y0: 0,
                x1: 0,
                y1: 0,
            }
        } else {
            area
        });
        self.worked(mask.area.pixels() as u64)?;
        if self.active.contains(&clip) || self.active.len() >= MAX_DEPTH {
            return Ok(mask);
        }
        self.active.push(clip);
        let mut done = Ok(());
        for &child in &node.children {
            done = self.clip_shape(&mut mask, child, &style, &inner);
            if done.is_err() {
                break;
            }
        }
        // The clip path may be clipped itself.
        let own = self.reference(style.clip_path.as_deref(), "clipPath");
        if let (Some(own), Ok(())) = (own, &done) {
            let other = self.clip_mask(own, bounds, state, mask.area);
            self.active.pop();
            return Ok(mask.intersect(&other?));
        }
        self.active.pop();
        done.map(|()| mask)
    }

    /// Adds one shape of a `clipPath` to `mask`.
    fn clip_shape(&mut self, mask: &mut Mask, index: usize, parent: &Style, state: &State) -> Done {
        let node = self.node(index);
        if !node.is_svg || !self.applies(index) {
            return Ok(());
        }
        let style = parent.child(self.document, &self.sheet, index);
        if !style.displayed {
            return Ok(());
        }
        let state = match self.element_transform(index, &style, state)? {
            Some(matrix) => state.inside(matrix),
            None => state.clone(),
        };
        let clip = match self.reference(style.clip_path.as_deref(), "clipPath") {
            Some(clip) => {
                let bounds = self.bounds(index, &style, &state, false)?;
                Some(self.clip_mask(clip, bounds, &state, mask.area)?)
            }
            None => None,
        };
        let paths = match node.name.as_str() {
            "use" => {
                let Some(target) = self.target(index) else {
                    return Ok(());
                };
                let at = |name, axis| {
                    self.length(index, name, axis, &style, &state)
                        .unwrap_or(0.0)
                };
                let state = state.inside(Matrix::translate(at("x", 0), at("y", 1)));
                self.active.push(target);
                let mut own = Mask::new(mask.area);
                let done = self.clip_shape(&mut own, target, &style, &state);
                self.active.pop();
                done?;
                self.worked(mask.area.pixels() as u64)?;
                let own = clip.map_or(own.clone(), |clip| own.intersect(&clip));
                if own.area == mask.area {
                    for (out, &new) in mask.coverage.iter_mut().zip(&own.coverage) {
                        *out = (*out).max(new);
                    }
                }
                return Ok(());
            }
            "text" => {
                let spans = text::layout(self, index, &style, &state)?;
                spans.into_iter().map(|span| span.path).collect()
            }
            _ => Vec::from_iter(self.path(index, &style, &state)),
        };
        if !style.visible {
            return Ok(());
        }
        for path in paths {
            let lines = path.flatten(state.matrix);
            let work = mask.add(&lines, style.clip_rule, clip.as_ref());
            self.worked(work)?;
        }
        Ok(())
    }

    /// What a `mask` shows of its element.
    fn mask(
        &mut self,
        index: usize,
        bounds: Option<Rect>,
        outer: &Style,
        state: &State,
        area: Area,
    ) -> io::Result<Mask> {
        if self.active.contains(&index) || self.active.len() >= MAX_DEPTH {
            return Ok(Mask::new(area));
        }
        let node = self.node(index);
        let user_space = node.attribute("maskUnits") == Some("userSpaceOnUse");
        let region = self.region(index, user_space, bounds, outer, state);
        let mut shown = Mask::new(area);
        let Some(region) = region else {
            return Ok(shown);
        };
        let work = shown.add(
            &Path::rect(region).flatten(state.matrix),
            Rule::NonZero,
            None,
        );
        self.worked(work)?;
        let style = self.style_of(index);
        let mut inner = State {
            clip: None,
            ..state.clone()
        };
        if node.attribute("maskContentUnits") == Some("objectBoundingBox")
            && let Some(bounds) = bounds
        {
            inner = inner.inside(bounds.unit_matrix());
        }
        let mut layer = self.layer(area)?;
        self.active.push(index);
        let mut done = self.children(&mut layer, index, &style, &inner);
        let own_clip = self.reference(style.clip_path.as_deref(), "clipPath");
        if let (Some(clip), Ok(())) = (own_clip, &done) {
            match self.clip_mask(clip, bounds, state, area) {
                Ok(clip) => layer.mask(&clip),
                Err(error) => done = Err(error),
            }
        }
        let own = self.reference(style.mask.as_deref(), "mask");
        if let (Some(own), Ok(())) = (own, &done) {
            match self.mask(own, bounds, &style, state, area) {
                Ok(own) => layer.mask(&own),
                Err(error) => done = Err(error),
            }
        }
        self.active.pop();
        done?;
        let linear = style.linear_gradients;
        for (shown, pixel) in shown.coverage.iter_mut().zip(&layer.pixels) {
            let [a, r, g, b] = pixel.to_be_bytes().map(f32::from);
            // The colours are multiplied by the alpha already.
            let value = if !outer.alpha_mask.unwrap_or(!style.luminance_mask) {
                if linear && a > 0.0 {
                    let to_lin = |c: f32| {
                        let s = (c / a).clamp(0.0, 1.0);
                        if s <= 0.04045 {
                            s / 12.92
                        } else {
                            ((s + 0.055) / 1.055).powf(2.4)
                        }
                    };
                    (0.2125 * to_lin(r) + 0.7154 * to_lin(g) + 0.0721 * to_lin(b)) * a
                } else {
                    0.2125 * r + 0.7154 * g + 0.0721 * b
                }
            } else {
                a
            };
            *shown = (f32::from(*shown) * value / 255.0).round() as u8;
        }
        Ok(shown)
    }

    /// The region a mask or filter works in, in user space.
    pub fn region(
        &self,
        index: usize,
        user_space: bool,
        bounds: Option<Rect>,
        style: &Style,
        state: &State,
    ) -> Option<Rect> {
        let number = |name: &str, axis: usize, default: f64| {
            let length = self.attribute(index, name).and_then(Length::parse);
            let length = length.unwrap_or(Length::percent(default));
            let whole = if user_space { state.whole(axis) } else { 1.0 };
            length.resolve(style.font_size, whole)
        };
        let region = Rect::new(
            number("x", 0, -10.0),
            number("y", 1, -10.0),
            number("width", 0, 120.0),
            number("height", 1, 120.0),
        );
        if region.width() <= 0.0 || region.height() <= 0.0 {
            return None;
        }
        if user_space {
            return Some(region);
        }
        Some(region.transformed(bounds?.unit_matrix()))
    }

    /// The box around an element in its own coordinates: around its shapes
    /// or, if `painted`, around all it may draw.
    pub fn bounds(
        &mut self,
        index: usize,
        style: &Style,
        state: &State,
        painted: bool,
    ) -> io::Result<Option<Rect>> {
        self.worked(1500)?;
        let node = self.node(index);
        let everything = Rect::new(-1e8, -1e8, 2e8, 2e8);
        let with_stroke = |this: &Self, path: &Path, rect: Option<Rect>, style: &Style| {
            if !painted {
                return rect;
            }
            let marked = style.markers.iter().any(Option::is_some) && path.0.len() > 1;
            if marked {
                return Some(everything);
            }
            let width = this.stroke_style(style, state).map_or(0.0, |s| s.width);
            rect.map(|rect| rect.grow(width / 2.0 * style.miter_limit.max(1.5)))
        };
        Ok(match node.name.as_str() {
            "text" => {
                let spans = text::layout(self, index, style, state)?;
                let boxes = spans.iter().filter_map(|span| {
                    with_stroke(
                        self,
                        &span.path,
                        if painted {
                            span.path.bounds()
                        } else {
                            span.cell
                        },
                        &span.style,
                    )
                });
                boxes.reduce(Rect::union)
            }
            "image" => {
                let at = |name, axis| self.length(index, name, axis, style, state);
                match (at("width", 0), at("height", 1)) {
                    (Some(width), Some(height)) => Some(Rect::new(
                        at("x", 0).unwrap_or(0.0),
                        at("y", 1).unwrap_or(0.0),
                        width,
                        height,
                    )),
                    _ => Some(everything),
                }
            }
            "use" => {
                let Some(target) = self.target(index) else {
                    return Ok(None);
                };
                let at = |name, axis| self.length(index, name, axis, style, state).unwrap_or(0.0);
                let shift = Matrix::translate(at("x", 0), at("y", 1));
                self.active.push(target);
                let rect = self.child_bounds(target, style, state, painted);
                self.active.pop();
                rect?.map(|rect| rect.transformed(shift))
            }
            "switch" => {
                let first = node
                    .children
                    .iter()
                    .copied()
                    .filter(|&child| is_drawn(self.node(child)))
                    .find(|&child| self.applies(child));
                match first {
                    Some(child) => self.child_bounds(child, style, state, painted)?,
                    None => None,
                }
            }
            "g" | "a" | "svg" | "symbol" => {
                let mut state = state.clone();
                let mut inside = Matrix::IDENTITY;
                if matches!(node.name.as_str(), "svg" | "symbol") {
                    if painted {
                        return Ok(Some(everything));
                    }
                    let at = |name, axis| self.length(index, name, axis, style, &state);
                    let port = Rect::new(
                        at("x", 0).unwrap_or(0.0),
                        at("y", 1).unwrap_or(0.0),
                        at("width", 0).unwrap_or(state.view.0),
                        at("height", 1).unwrap_or(state.view.1),
                    );
                    if let Some(view) = node.attribute("viewBox").and_then(view_box) {
                        inside = fit(view, port, node.attribute("preserveAspectRatio")).0;
                        state.view = (view.width(), view.height());
                    }
                }
                let mut all: Option<Rect> = None;
                for &child in &node.children {
                    if let Some(rect) = self.child_bounds(child, style, &state, painted)? {
                        all = Some(all.map_or(rect, |all| all.union(rect)));
                    }
                }
                all.map(|rect| rect.transformed(inside))
            }
            _ => {
                let path = self.path(index, style, state);
                path.and_then(|path| with_stroke(self, &path, path.bounds(), style))
            }
        })
    }

    fn child_bounds(
        &mut self,
        index: usize,
        parent: &Style,
        state: &State,
        painted: bool,
    ) -> io::Result<Option<Rect>> {
        let node = self.node(index);
        if !node.is_svg || node.name.is_empty() {
            return Ok(None);
        }
        let style = parent.child(self.document, &self.sheet, index);
        if !style.displayed {
            return Ok(None);
        }
        if painted && style.filter.is_some() {
            return Ok(Some(Rect::new(-1e8, -1e8, 2e8, 2e8)));
        }
        let rect = self.bounds(index, &style, state, painted)?;
        Ok(match own_transform(&style, state) {
            Some(matrix) => rect.map(|rect| rect.transformed(matrix)),
            None => rect,
        })
    }

    fn markers(&mut self, layer: &mut Layer, path: &Path, style: &Style, state: &State) -> Done {
        let markers = [0, 1, 2].map(|at| {
            let id = style.markers[at].as_deref()?;
            self.find(id, "marker")
        });
        if markers.iter().all(Option::is_none) || !style.visible {
            return Ok(());
        }
        let bounds = path.bounds();
        let context = Rc::new((
            self.shader(&style.fill, style.fill_opacity, bounds, style, state)?,
            self.shader(&style.stroke, style.stroke_opacity, bounds, style, state)?,
        ));
        let vertices = path.vertices();
        for (at, &(point, before, after)) in vertices.iter().enumerate() {
            // The first and last vertices get the outer markers; a path of
            // one gets both.
            let mut here = Vec::new();
            if at == 0 {
                here.push((markers[0], true));
            }
            if at > 0 && at + 1 < vertices.len() {
                here.push((markers[1], false));
            }
            if at + 1 == vertices.len() {
                here.push((markers[2], false));
            }
            let direction = match (before, after) {
                (Some(a), Some(b)) => {
                    let sum = (a.0 + b.0, a.1 + b.1);
                    if sum.0.hypot(sum.1) > 1e-9 {
                        sum
                    } else {
                        // Turning back: half way between the two angles.
                        let half = (a.1.atan2(a.0) + b.1.atan2(b.0)) / 2.0;
                        (half.cos(), half.sin())
                    }
                }
                (Some(a), None) | (None, Some(a)) => a,
                (None, None) => (1.0, 0.0),
            };
            let angle = direction.1.atan2(direction.0).to_degrees();
            for (marker, starts) in here {
                let Some(marker) = marker.filter(|marker| !self.active.contains(marker)) else {
                    continue;
                };
                let place = Matrix::translate(point.0, point.1);
                self.active.push(marker);
                let done = self.marker(layer, marker, place, angle, starts, style, state, &context);
                self.active.pop();
                done?;
            }
        }
        Ok(())
    }

    #[expect(clippy::too_many_arguments, reason = "a marker depends on all of them")]
    fn marker(
        &mut self,
        layer: &mut Layer,
        index: usize,
        place: Matrix,
        angle: f64,
        starts: bool,
        shape: &Style,
        state: &State,
        context: &Rc<(Option<Shader>, Option<Shader>)>,
    ) -> Done {
        let node = self.node(index);
        let style = self.style_of(index);
        let angle = match node.attribute("orient").unwrap_or("0") {
            "auto" => angle,
            "auto-start-reverse" if starts => angle + 180.0,
            "auto-start-reverse" => angle,
            fixed => super::value::angle(fixed).unwrap_or(0.0),
        };
        let mut matrix = place.then_inner(Matrix::rotate(angle));
        if node.attribute("markerUnits") != Some("userSpaceOnUse") {
            let width = shape.stroke_width.resolve(shape.font_size, state.whole(2));
            matrix = matrix.then_inner(Matrix::scale(width, width));
        }
        let get = |name, axis| self.length(index, name, axis, &style, state);
        let size = (
            get("markerWidth", 0).unwrap_or(3.0),
            get("markerHeight", 1).unwrap_or(3.0),
        );
        if size.0 <= 0.0 || size.1 <= 0.0 {
            return Ok(());
        }
        let port = Rect::new(0.0, 0.0, size.0, size.1);
        let view = match node.attribute("viewBox") {
            Some(raw) => match Numbers::all(raw).as_slice() {
                &[_, _, width, height] if width <= 0.0 || height <= 0.0 => return Ok(()),
                _ => view_box(raw),
            },
            None => None,
        };
        let fitted = view.map_or(Matrix::IDENTITY, |view| {
            fit(view, port, node.attribute("preserveAspectRatio")).0
        });
        let anchor = |name, low: f64, size: f64| match node.attribute(name) {
            Some("left" | "top") => low,
            Some("center") => low + size / 2.0,
            Some("right" | "bottom") => low + size,
            _ => get(name, usize::from(name == "refY")).unwrap_or(0.0),
        };
        let whole = view.unwrap_or(port);
        let reference = fitted.apply((
            anchor("refX", whole.x0, whole.width()),
            anchor("refY", whole.y0, whole.height()),
        ));
        let mut inner =
            state.inside(matrix.then_inner(Matrix::translate(-reference.0, -reference.1)));
        if !inner.matrix.is_finite() {
            return Ok(());
        }
        if !style.overflows {
            let mut mask = Mask::new(self.visible(port, &inner, layer.area));
            let work = mask.add(&Path::rect(port).flatten(inner.matrix), Rule::NonZero, None);
            self.worked(work + mask.area.pixels() as u64)?;
            inner = inner.clipped(mask);
        }
        inner = inner.inside(fitted);
        inner.view = (whole.width(), whole.height());
        inner.context = Some(context.clone());
        self.children(layer, index, &style, &inner)
    }

    /// Draws a picture where the element says, or in `port`.
    pub fn image(
        &mut self,
        layer: &mut Layer,
        index: usize,
        style: &Style,
        state: &State,
        port: Option<Rect>,
    ) -> Done {
        // Only what the file itself holds: other files are never read.
        let Some(data) = self.node(index).attribute("href").and_then(super::data_url) else {
            return Ok(());
        };
        if !style.visible || self.nested >= 4 {
            return Ok(());
        }
        let get = |name, axis| self.length(index, name, axis, style, state);
        let is_drawing = super::looks_like_svg(&data);
        let declared = if is_drawing {
            super::size(&data).map(|(w, h)| (f64::from(w), f64::from(h)))
        } else {
            crate::picture_size(&data).map(|(w, h)| (f64::from(w), f64::from(h)))
        };
        let Some(own) = declared.filter(|size| size.0 > 0.0 && size.1 > 0.0) else {
            return Ok(());
        };
        let (width, height) = match (get("width", 0), get("height", 1)) {
            (Some(width), Some(height)) => (width, height),
            (Some(width), None) => (width, width * own.1 / own.0),
            (None, Some(height)) => (height * own.0 / own.1, height),
            (None, None) => own,
        };
        if width <= 0.0 || height <= 0.0 {
            return Ok(());
        }
        let own_port = Rect::new(
            get("x", 0).unwrap_or(0.0),
            get("y", 1).unwrap_or(0.0),
            width,
            height,
        );
        let port = port.unwrap_or(own_port);
        let aspect = self.node(index).attribute("preserveAspectRatio");
        let (fitted, slice) = fit(Rect::new(0.0, 0.0, own.0, own.1), port, aspect);
        let scale = state.matrix.then_inner(fitted).scales();
        let scale = scale.0.max(scale.1);
        let limit = layer.area.pixels().max(1 << 16) * 4;
        let picture = if is_drawing {
            super::render(
                &data,
                |_| scale.clamp(1e-3, 1e3) as f32,
                limit,
                self.nested + 1,
            )
            .map(|(image, _)| image)
        } else {
            decoded(&data, own, scale)
        };
        // A picture that cannot be read is left out.
        let Ok(picture) = picture else {
            return Ok(());
        };
        self.worked(picture.pixels.len() as u64)?;
        let shown = Path::rect(if slice {
            port
        } else {
            Rect::new(0.0, 0.0, own.0, own.1).transformed(fitted)
        });
        let pixels = fitted.then_inner(Matrix::scale(
            own.0 / f64::from(picture.width),
            own.1 / f64::from(picture.height),
        ));
        let Some(inverse) = state.matrix.then_inner(pixels).invert() else {
            return Ok(());
        };
        let shader = Shader::Pixels {
            inverse,
            width: picture.width as usize,
            height: picture.height as usize,
            pixels: Rc::new(picture.pixels),
            repeat: false,
            smooth: style.smooth_images,
            opacity: 255,
        };
        let lines = shown.flatten(state.matrix);
        let rule = (Rule::NonZero, style.crisp);
        let work = layer.fill(&lines, rule, &shader, state.clip.as_deref());
        self.worked(work)
    }
}

/// Whether an element is one that shows something where it stands.
fn is_drawn(node: &Node) -> bool {
    node.is_svg
        && matches!(
            node.name.as_str(),
            "svg"
                | "g"
                | "a"
                | "switch"
                | "use"
                | "path"
                | "rect"
                | "circle"
                | "ellipse"
                | "line"
                | "polyline"
                | "polygon"
                | "image"
                | "text"
        )
}

/// Decodes a picture, shrunk if it is drawn much smaller than it is.
fn decoded(data: &[u8], own: Point, scale: f64) -> io::Result<ArgbImage> {
    const LIMIT: usize = 1 << 25;
    let side = |size: f64| ((size * scale).ceil() as u32).max(1);
    let mut image = crate::decode_picture_to_cover(data, side(own.0), side(own.1), LIMIT, LIMIT)?;
    // Turned pictures keep the size they declared.
    if (image.width > image.height) != (own.0 > own.1) && own.0 != own.1 {
        image = crate::decode_picture(data, LIMIT)?
            .frames
            .swap_remove(0)
            .image;
    }
    Ok(image)
}

impl Renderer<'_> {
    /// The transform of element `index`, resolving `transform-box: fill-box`
    /// against the element's own bounding box.
    fn element_transform(
        &mut self,
        index: usize,
        style: &Style,
        state: &State,
    ) -> io::Result<Option<Matrix>> {
        let Some(raw) = style.transform.as_deref() else {
            return Ok(None);
        };
        let (origin, size) = if style.transform_box_fill {
            match self.bounds(index, style, state, false)? {
                Some(rect) => ((rect.x0, rect.y0), (rect.width(), rect.height())),
                None => ((0.0, 0.0), (0.0, 0.0)),
            }
        } else {
            ((0.0, 0.0), state.view)
        };
        let Some(matrix) = super::value::transform_in(raw, style.font_size, size) else {
            return Ok(None);
        };
        Ok(Some(around_origin_in(matrix, style, origin, size)))
    }
}

/// The transform of an element itself, around its origin.
fn own_transform(style: &Style, state: &State) -> Option<Matrix> {
    let matrix =
        super::value::transform_in(style.transform.as_deref()?, style.font_size, state.view)?;
    Some(around_origin_in(matrix, style, (0.0, 0.0), state.view))
}

/// Applies `matrix` around `transform-origin`, whose percentages are of
/// `whole`.
fn around_origin(matrix: Matrix, style: &Style, whole: Point) -> Matrix {
    around_origin_in(matrix, style, (0.0, 0.0), whole)
}

fn around_origin_in(matrix: Matrix, style: &Style, base: Point, whole: Point) -> Matrix {
    let Some([x, y]) = style.transform_origin else {
        return matrix;
    };
    let x = base.0 + x.resolve(style.font_size, whole.0);
    let y = base.1 + y.resolve(style.font_size, whole.1);
    Matrix::translate(x, y)
        .then_inner(matrix)
        .then_inner(Matrix::translate(-x, -y))
}
