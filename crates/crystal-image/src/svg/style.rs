//! Styling: presentation attributes, `style` attributes, and style sheets,
//! and the properties they set, with inheritance.

use super::geometry::{Cap, Join};
use super::raster::Rule;
use super::value::{Color, Length, fraction, url};
use super::xml::{Document, Node};
use std::rc::Rc;

/// Selectors a drawing may have at most.
const MAX_RULES: usize = 20_000;

/// How an attribute selector matches its value.
#[derive(Debug)]
enum AttrMatch {
    Exists,
    Exact(String),
    Word(String),
    Dash(String),
    Prefix(String),
    Suffix(String),
    Contains(String),
}

impl AttrMatch {
    fn matches(&self, value: &str) -> bool {
        match self {
            Self::Exists => true,
            Self::Exact(wanted) => value == wanted,
            Self::Word(wanted) => {
                !wanted.is_empty() && value.split_ascii_whitespace().any(|word| word == wanted)
            }
            Self::Dash(wanted) => {
                value == wanted
                    || value
                        .strip_prefix(wanted.as_str())
                        .is_some_and(|rest| rest.starts_with('-'))
            }
            Self::Prefix(wanted) => !wanted.is_empty() && value.starts_with(wanted.as_str()),
            Self::Suffix(wanted) => !wanted.is_empty() && value.ends_with(wanted.as_str()),
            Self::Contains(wanted) => !wanted.is_empty() && value.contains(wanted.as_str()),
        }
    }
}

/// One part of a selector: what a single element must be.
#[derive(Debug, Default)]
struct Compound {
    name: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    /// Attributes and how each is matched.
    attributes: Vec<(String, AttrMatch)>,
    first_child: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Combinator {
    Descendant,
    Child,
    AdjacentSibling,
    GeneralSibling,
}

#[derive(Debug)]
struct Selector {
    /// The element itself, then outward with how each is related.
    subject: Compound,
    outer: Vec<(Combinator, Compound)>,
    specificity: (usize, usize, usize),
}

type Declaration = (String, String, bool);

/// The rules of a drawing's `style` elements, the weakest first.
#[derive(Debug, Default)]
pub(super) struct Sheet {
    rules: Vec<(Selector, Rc<Vec<Declaration>>)>,
}

impl Sheet {
    pub fn add(&mut self, source: &str) {
        let mut source = without_comments(source);
        source = source.replace("<!--", "").replace("-->", "");
        self.block(&source);
        // Stable: of equals, the later is stronger.
        self.rules.sort_by_key(|(selector, _)| selector.specificity);
    }

    fn block(&mut self, mut rest: &str) {
        while let Some(start) = rest.find('{') {
            // Statements such as `@import …;` end before the rule.
            let head = rest[..start].rsplit(';').next().unwrap_or_default().trim();
            let body = &rest[start + 1..];
            let end = block_end(body);
            let (inside, after) = (&body[..end], body.get(end + 1..).unwrap_or_default());
            rest = after;
            if let Some(at_rule) = head.strip_prefix('@') {
                let query = at_rule.trim_start_matches("media").trim();
                if at_rule.starts_with("media")
                    && (query.starts_with("all") || query.starts_with("screen"))
                {
                    self.block(inside);
                }
                continue;
            }
            let declarations = Rc::new(declarations(inside));
            for selector in head.split(',') {
                if self.rules.len() >= MAX_RULES {
                    return;
                }
                if let Some(selector) = Selector::parse(selector) {
                    self.rules.push((selector, declarations.clone()));
                }
            }
        }
    }
}

/// Where the block `text` is inside of ends.
fn block_end(text: &str) -> usize {
    let mut depth = 0;
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' if depth == 0 => return at,
            b'}' => depth -= 1,
            _ => {}
        }
    }
    text.len()
}

fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        rest = rest[start + 2..]
            .find("*/")
            .map_or("", |end| &rest[start + 2 + end + 2..]);
    }
    out.push_str(rest);
    out
}

/// `name: value` pairs, and whether each is `!important`.
fn declarations(text: &str) -> Vec<Declaration> {
    // Semicolons inside quotes and brackets separate nothing.
    let (mut quote, mut depth) = (None, 0);
    let parts = text.split(|c: char| {
        match (quote, c) {
            (Some(open), _) if c == open => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            (None, ';') => return depth <= 0,
            _ => {}
        }
        false
    });
    parts
        .filter_map(|part| {
            let (name, value) = part.split_once(':')?;
            let value = value.trim();
            let (value, important) = match value.rsplit_once('!') {
                Some((value, word)) if word.trim().eq_ignore_ascii_case("important") => {
                    (value.trim_end(), true)
                }
                _ => (value, false),
            };
            Some((
                name.trim().to_ascii_lowercase(),
                value.to_owned(),
                important,
            ))
        })
        .collect()
}

impl Selector {
    /// `None` for selectors that never match here, or are not supported.
    fn parse(text: &str) -> Option<Self> {
        let mut parts = Vec::new();
        let mut combinator = Combinator::Descendant;
        let bytes = text.as_bytes();
        let mut at = 0;
        while at < bytes.len() {
            while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                at += 1;
            }
            if at >= bytes.len() {
                break;
            }
            match bytes[at] {
                b'>' => {
                    combinator = Combinator::Child;
                    at += 1;
                    continue;
                }
                b'+' => {
                    combinator = Combinator::AdjacentSibling;
                    at += 1;
                    continue;
                }
                b'~' => {
                    combinator = Combinator::GeneralSibling;
                    at += 1;
                    continue;
                }
                _ => {}
            }
            let start = at;
            let (mut bracket, mut quote) = (0usize, None);
            while at < bytes.len() {
                let byte = bytes[at];
                if byte == b'\\' && at + 1 < bytes.len() {
                    at += 2;
                    continue;
                }
                if let Some(open) = quote {
                    if byte == open {
                        quote = None;
                    }
                    at += 1;
                    continue;
                }
                match byte {
                    b'"' | b'\'' => quote = Some(byte),
                    b'[' => bracket += 1,
                    b']' => bracket = bracket.saturating_sub(1),
                    b'>' | b'+' | b'~' if bracket == 0 => break,
                    b if b.is_ascii_whitespace() && bracket == 0 => break,
                    _ => {}
                }
                at += 1;
            }
            parts.push((combinator, Compound::parse(&text[start..at])?));
            combinator = Combinator::Descendant;
        }
        let mut specificity = (0, 0, 0);
        for (_, part) in &parts {
            specificity.0 += usize::from(part.id.is_some());
            specificity.1 +=
                part.classes.len() + part.attributes.len() + usize::from(part.first_child);
            specificity.2 += usize::from(part.name.is_some());
        }
        let (mut combinator, subject) = parts.pop()?;
        let mut outer = Vec::new();
        while let Some((next, part)) = parts.pop() {
            outer.push((combinator, part));
            combinator = next;
        }
        Some(Self {
            subject,
            outer,
            specificity,
        })
    }

    fn matches(&self, document: &Document, node: usize) -> bool {
        self.subject.matches(document, node) && outer_match(document, node, &self.outer)
    }
}

fn outer_match(document: &Document, node: usize, outer: &[(Combinator, Compound)]) -> bool {
    let Some(((combinator, part), rest)) = outer.split_first() else {
        return true;
    };
    match combinator {
        Combinator::Descendant | Combinator::Child => {
            let mut parent = document.nodes[node].parent;
            while let Some(at) = parent {
                if part.matches(document, at) && outer_match(document, at, rest) {
                    return true;
                }
                if *combinator == Combinator::Child {
                    return false;
                }
                parent = document.nodes[at].parent;
            }
            false
        }
        Combinator::AdjacentSibling | Combinator::GeneralSibling => {
            let Some(parent) = document.nodes[node].parent else {
                return false;
            };
            let siblings = &document.nodes[parent].children;
            let Some(pos) = siblings.iter().position(|&child| child == node) else {
                return false;
            };
            for &sibling in siblings[..pos].iter().rev() {
                if document.nodes[sibling].name.is_empty() {
                    continue;
                }
                if part.matches(document, sibling) && outer_match(document, sibling, rest) {
                    return true;
                }
                if *combinator == Combinator::AdjacentSibling {
                    return false;
                }
            }
            false
        }
    }
}

fn find_compound_end(text: &str) -> usize {
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'\\' && at + 1 < bytes.len() {
            at += 2;
            continue;
        }
        if matches!(bytes[at], b'.' | b'#' | b'[' | b':') {
            return at;
        }
        at += 1;
    }
    text.len()
}

fn unescape(text: &str) -> String {
    if !text.contains('\\') {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&next) = chars.peek() {
                if next.is_ascii_hexdigit() {
                    let mut hex = String::new();
                    for _ in 0..6 {
                        if let Some(&digit) = chars.peek()
                            && digit.is_ascii_hexdigit()
                        {
                            hex.push(chars.next().unwrap());
                        } else {
                            break;
                        }
                    }
                    if chars.peek().is_some_and(|c| c.is_ascii_whitespace()) {
                        chars.next();
                    }
                    if let Ok(code) = u32::from_str_radix(&hex, 16)
                        && let Some(decoded) = char::from_u32(code)
                    {
                        out.push(decoded);
                    }
                } else {
                    out.push(chars.next().unwrap());
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

impl Compound {
    fn parse(text: &str) -> Option<Self> {
        let mut part = Self::default();
        let end = find_compound_end(text);
        let (name, mut rest) = text.split_at(end);
        if !name.is_empty() && name != "*" {
            part.name = Some(unescape(name));
        }
        while !rest.is_empty() {
            let kind = rest.as_bytes()[0];
            let body = rest.get(1..)?;
            if kind == b'[' {
                let (inside, after) = body.split_once(']')?;
                rest = after;
                part.attributes.push(match inside.split_once('=') {
                    Some((lhs, rhs)) => {
                        let rhs = unescape(rhs.trim().trim_matches(['"', '\'']));
                        let (name, matcher) = match lhs.as_bytes().last() {
                            Some(b'~') => (&lhs[..lhs.len() - 1], AttrMatch::Word(rhs)),
                            Some(b'|') => (&lhs[..lhs.len() - 1], AttrMatch::Dash(rhs)),
                            Some(b'^') => (&lhs[..lhs.len() - 1], AttrMatch::Prefix(rhs)),
                            Some(b'$') => (&lhs[..lhs.len() - 1], AttrMatch::Suffix(rhs)),
                            Some(b'*') => (&lhs[..lhs.len() - 1], AttrMatch::Contains(rhs)),
                            _ => (lhs, AttrMatch::Exact(rhs)),
                        };
                        (unescape(name.trim()), matcher)
                    }
                    None => (unescape(inside.trim()), AttrMatch::Exists),
                });
                continue;
            }
            let end = find_compound_end(body);
            let (word, after) = body.split_at(end);
            rest = after;
            let word = unescape(word);
            match kind {
                b'.' => part.classes.push(word),
                b'#' => part.id = Some(word),
                _ if word == "first-child" => part.first_child = true,
                _ => return None,
            }
        }
        Some(part)
    }

    fn matches(&self, document: &Document, node: usize) -> bool {
        let element = &document.nodes[node];
        let classes = element.attribute("class").unwrap_or_default();
        self.name.as_ref().is_none_or(|name| *name == element.name)
            && self
                .id
                .as_ref()
                .is_none_or(|id| element.attribute("id") == Some(id))
            && self
                .classes
                .iter()
                .all(|class| classes.split_ascii_whitespace().any(|known| known == class))
            && self
                .attributes
                .iter()
                .all(|(name, matcher)| element.attribute(name).is_some_and(|v| matcher.matches(v)))
            && (!self.first_child
                || element.parent.is_none_or(|parent| {
                    let siblings = document.nodes[parent].children.iter();
                    let mut elements =
                        siblings.filter(|&&child| !document.nodes[child].name.is_empty());
                    elements.next() == Some(&node)
                }))
    }
}

/// What a shape is filled or stroked with.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Paint {
    None,
    Color(Color),
    /// The value of `color`.
    Current,
    /// A gradient or pattern, and what to use without it.
    Server(String, Option<Box<Paint>>),
    /// Inside a marker: the paint of the shape it is on.
    ContextFill,
    ContextStroke,
}

impl Paint {
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        Some(match text {
            "none" => Self::None,
            "context-fill" => Self::ContextFill,
            "context-stroke" => Self::ContextStroke,
            _ if text.eq_ignore_ascii_case("currentcolor") => Self::Current,
            _ if text.starts_with("url(") => {
                let (id, fallback) = url(text)?;
                let fallback = Self::parse(fallback).map(Box::new);
                Self::Server(id.to_owned(), fallback)
            }
            // An old form gives an ICC colour after the sRGB one.
            _ => Self::Color(Color::parse(text.split(" icc-color").next()?)?),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Anchor {
    Start,
    Middle,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Blend {
    Normal,
    Multiply,
    Screen,
    Overlay,
    Darken,
    Lighten,
    ColorDodge,
    ColorBurn,
    HardLight,
    SoftLight,
    Difference,
    Exclusion,
    Hue,
    Saturation,
    Color,
    Luminosity,
}

/// What a shape's paint is put on in: its fill, stroke, and markers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Fill,
    Stroke,
    Markers,
}

const STEPS: [Step; 3] = [Step::Fill, Step::Stroke, Step::Markers];

/// `paint-order`: what is not named follows in the usual order. A value
/// with anything else in it is none.
fn paint_order(value: &str) -> [Step; 3] {
    let mut order = Vec::new();
    for word in value.split_ascii_whitespace() {
        let step = match word {
            "fill" => Step::Fill,
            "stroke" => Step::Stroke,
            "markers" => Step::Markers,
            _ => return STEPS,
        };
        if order.contains(&step) {
            return STEPS;
        }
        order.push(step);
    }
    for step in STEPS {
        if !order.contains(&step) {
            order.push(step);
        }
    }
    order.try_into().unwrap_or(STEPS)
}

/// Where a font's line of letters stands on the text's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Baseline {
    Alphabetic,
    /// Half the height of a small x.
    Middle,
    /// Half way between the top and the bottom.
    Central,
    Hanging,
    Mathematical,
    Top,
    Bottom,
}

impl Baseline {
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "auto" | "baseline" | "alphabetic" => Self::Alphabetic,
            "middle" => Self::Middle,
            "central" => Self::Central,
            "hanging" => Self::Hanging,
            "mathematical" => Self::Mathematical,
            "text-before-edge" | "before-edge" | "text-top" => Self::Top,
            "text-after-edge" | "after-edge" | "text-bottom" | "ideographic" => Self::Bottom,
            _ => return None,
        })
    }
}

/// `baseline-shift`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Shift {
    /// As the font says small letters below or above should be.
    Sub,
    Super,
    By(f64),
}

/// `transform-origin`, across and down.
type Origin = [Length; 2];

fn origin(value: &str) -> Option<Origin> {
    let mut sides = [None; 2];
    for (at, word) in value.split_ascii_whitespace().take(2).enumerate() {
        let (axis, length) = match word {
            "left" => (0, Length::percent(0.0)),
            "right" => (0, Length::percent(100.0)),
            "top" => (1, Length::percent(0.0)),
            "bottom" => (1, Length::percent(100.0)),
            // The middle of whichever is not named.
            "center" => continue,
            _ => (at, Length::parse(word)?),
        };
        sides[axis] = Some(length);
    }
    Some(sides.map(|side| side.unwrap_or(Length::percent(50.0))))
}

impl Blend {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.trim() {
            "normal" => Self::Normal,
            "multiply" => Self::Multiply,
            "screen" => Self::Screen,
            "overlay" => Self::Overlay,
            "darken" => Self::Darken,
            "lighten" => Self::Lighten,
            "color-dodge" => Self::ColorDodge,
            "color-burn" => Self::ColorBurn,
            "hard-light" => Self::HardLight,
            "soft-light" => Self::SoftLight,
            "difference" => Self::Difference,
            "exclusion" => Self::Exclusion,
            "hue" => Self::Hue,
            "saturation" => Self::Saturation,
            "color" => Self::Color,
            "luminosity" => Self::Luminosity,
            _ => return None,
        })
    }
}

/// The properties of an element.
#[derive(Clone, Debug)]
pub(super) struct Style {
    // Inherited.
    pub color: Color,
    pub fill: Paint,
    pub fill_opacity: f64,
    pub fill_rule: Rule,
    pub clip_rule: Rule,
    pub stroke: Paint,
    pub stroke_opacity: f64,
    pub stroke_width: Length,
    pub cap: Cap,
    pub join: Join,
    pub miter_limit: f64,
    pub dashes: Vec<Length>,
    pub dash_offset: Length,
    pub paint_order: [Step; 3],
    /// Whether edges are drawn hard, on whole pixels.
    pub crisp: bool,
    pub linear_gradients: bool,
    pub visible: bool,
    pub markers: [Option<String>; 3],
    pub font_size: f64,
    pub families: Vec<String>,
    pub weight: u16,
    pub italic: bool,
    pub small_caps: bool,
    pub anchor: Anchor,
    pub letter_spacing: f64,
    pub word_spacing: f64,
    pub keep_spaces: bool,
    pub kerning: bool,
    pub smooth_images: bool,
    pub linear_filters: bool,
    /// Lines under, over, and through text, each with the style of the
    /// element that asks for it.
    pub decorations: [Option<Rc<Self>>; 3],
    pub vertical: bool,
    pub rtl: bool,
    pub bidi_override: bool,
    pub baseline: Baseline,
    // Not inherited.
    pub displayed: bool,
    pub opacity: f64,
    pub clip_path: Option<String>,
    pub mask: Option<String>,
    pub filter: Option<String>,
    pub blend: Blend,
    pub isolated: bool,
    pub stop_color: Color,
    pub stop_opacity: f64,
    pub flood: Color,
    pub flood_opacity: f64,
    pub lighting: Color,
    pub overflows: bool,
    pub transform: Option<String>,
    pub transform_origin: Option<Origin>,
    pub transform_box_fill: bool,
    pub non_scaling_stroke: bool,
    pub geometry: Geometry,
    pub baseline_shift: Shift,
    pub own_baseline: Option<Baseline>,
    pub luminance_mask: bool,
    /// Whether the element's mask is taken by its alpha, if it says.
    pub alpha_mask: Option<bool>,
    pub background: Option<Color>,
}

/// Geometry properties set through attributes or CSS (SVG 2, 7.7–7.8).
#[derive(Clone, Debug, Default)]
pub struct Geometry {
    pub x: Option<Length>,
    pub y: Option<Length>,
    pub width: Option<Length>,
    pub height: Option<Length>,
    pub rx: Option<Length>,
    pub ry: Option<Length>,
    pub cx: Option<Length>,
    pub cy: Option<Length>,
    pub r: Option<Length>,
    pub d: Option<String>,
}

impl Geometry {
    pub fn length(&self, name: &str) -> Option<Length> {
        match name {
            "x" => self.x,
            "y" => self.y,
            "width" => self.width,
            "height" => self.height,
            "rx" => self.rx,
            "ry" => self.ry,
            "cx" => self.cx,
            "cy" => self.cy,
            "r" => self.r,
            _ => None,
        }
    }

    fn set_length(&mut self, name: &str, value: &str) -> bool {
        let slot = match name {
            "x" => &mut self.x,
            "y" => &mut self.y,
            "width" => &mut self.width,
            "height" => &mut self.height,
            "rx" => &mut self.rx,
            "ry" => &mut self.ry,
            "cx" => &mut self.cx,
            "cy" => &mut self.cy,
            "r" => &mut self.r,
            _ => return false,
        };
        if value == "auto" {
            *slot = None;
        } else if let Some(length) = Length::parse(value) {
            *slot = Some(length);
        }
        true
    }
}

fn css_path(value: &str) -> Option<String> {
    if value == "none" {
        return Some(String::new());
    }
    let inner = value
        .strip_prefix("path(")
        .and_then(|rest| rest.strip_suffix(')'))?
        .trim();
    let quote = inner.bytes().next()?;
    if matches!(quote, b'\'' | b'"') && inner.len() >= 2 && inner.as_bytes().last() == Some(&quote)
    {
        Some(inner[1..inner.len() - 1].to_owned())
    } else {
        None
    }
}

impl Default for Style {
    fn default() -> Self {
        Self {
            color: Color::BLACK,
            fill: Paint::Color(Color::BLACK),
            fill_opacity: 1.0,
            fill_rule: Rule::NonZero,
            clip_rule: Rule::NonZero,
            stroke: Paint::None,
            stroke_opacity: 1.0,
            stroke_width: Length::px(1.0),
            cap: Cap::Butt,
            join: Join::Miter,
            miter_limit: 4.0,
            dashes: Vec::new(),
            dash_offset: Length::ZERO,
            paint_order: STEPS,
            crisp: false,
            linear_gradients: false,
            visible: true,
            markers: [None, None, None],
            font_size: 16.0,
            families: Vec::new(),
            weight: 400,
            italic: false,
            small_caps: false,
            anchor: Anchor::Start,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            keep_spaces: false,
            kerning: true,
            smooth_images: true,
            linear_filters: true,
            decorations: [None, None, None],
            vertical: false,
            rtl: false,
            bidi_override: false,
            baseline: Baseline::Alphabetic,
            displayed: true,
            opacity: 1.0,
            clip_path: None,
            mask: None,
            filter: None,
            blend: Blend::Normal,
            isolated: false,
            stop_color: Color::BLACK,
            stop_opacity: 1.0,
            flood: Color::BLACK,
            flood_opacity: 1.0,
            lighting: Color {
                rgb: [255; 3],
                alpha: 1.0,
            },
            overflows: false,
            transform: None,
            transform_origin: None,
            transform_box_fill: false,
            non_scaling_stroke: false,
            geometry: Geometry::default(),
            baseline_shift: Shift::By(0.0),
            own_baseline: None,
            luminance_mask: true,
            alpha_mask: None,
            background: None,
        }
    }
}

impl Style {
    /// The style of `node`, whose parent has this one.
    pub fn child(&self, document: &Document, sheet: &Sheet, node: usize) -> Self {
        let initial = Self::default();
        let mut style = Self {
            displayed: initial.displayed,
            opacity: initial.opacity,
            clip_path: None,
            mask: None,
            filter: None,
            blend: initial.blend,
            isolated: false,
            stop_color: initial.stop_color,
            stop_opacity: initial.stop_opacity,
            flood: initial.flood,
            flood_opacity: initial.flood_opacity,
            lighting: initial.lighting,
            overflows: false,
            transform: None,
            transform_origin: None,
            transform_box_fill: false,
            non_scaling_stroke: false,
            geometry: Geometry::default(),
            baseline_shift: initial.baseline_shift,
            own_baseline: None,
            luminance_mask: true,
            alpha_mask: None,
            background: None,
            ..self.clone()
        };
        let element = &document.nodes[node];
        let declared = declared(document, sheet, node, element);
        // Others are measured against these two.
        for wanted in ["font", "font-size", "color"] {
            for (name, value) in &declared {
                if name == wanted {
                    style.set(name, value, self);
                }
            }
        }
        for (name, value) in &declared {
            if !matches!(name.as_str(), "font-size" | "color" | "font") {
                style.set(name, value, self);
            }
        }
        // What asked for lines through text gives them its paint.
        let lines = declared.iter().rev().find_map(|(name, value)| {
            matches!(name.as_str(), "text-decoration" | "text-decoration-line").then_some(value)
        });
        if let Some(lines) = lines {
            let own = Rc::new(Self {
                decorations: [None, None, None],
                ..style.clone()
            });
            let words = ["underline", "overline", "line-through"];
            for (line, word) in style.decorations.iter_mut().zip(words) {
                if lines.contains(word) {
                    *line = Some(own.clone());
                }
            }
        }
        style
    }

    fn set(&mut self, name: &str, value: &str, parent: &Self) {
        let value = value.trim();
        if value == "inherit" {
            self.inherit(name, parent);
            return;
        }
        let font_size = self.font_size;
        let spacing = |value: &str| match value {
            "normal" => Some(0.0),
            _ => Length::parse(value).map(|length| length.resolve(font_size, font_size)),
        };
        let part = |value: &str| fraction(value).map(|value| value.clamp(0.0, 1.0));
        let color = |own: Color| {
            if value.eq_ignore_ascii_case("currentcolor") {
                Some(own)
            } else {
                Color::parse(value)
            }
        };
        let rule = || match value {
            "nonzero" => Some(Rule::NonZero),
            "evenodd" => Some(Rule::EvenOdd),
            _ => None,
        };
        let reference = || url(value).map(|(id, _)| id.to_owned());
        // A value that cannot be read leaves the property as it is.
        fn put<T>(place: &mut T, value: Option<T>) {
            if let Some(value) = value {
                *place = value;
            }
        }
        match name {
            "color" => put(&mut self.color, color(parent.color)),
            "fill" => put(&mut self.fill, Paint::parse(value)),
            "fill-opacity" => put(&mut self.fill_opacity, part(value)),
            "fill-rule" => put(&mut self.fill_rule, rule()),
            "clip-rule" => put(&mut self.clip_rule, rule()),
            "stroke" => put(&mut self.stroke, Paint::parse(value)),
            "stroke-opacity" => put(&mut self.stroke_opacity, part(value)),
            "stroke-width" => put(
                &mut self.stroke_width,
                Length::parse(value).filter(|length| length.value >= 0.0),
            ),
            "stroke-linecap" => put(
                &mut self.cap,
                match value {
                    "butt" => Some(Cap::Butt),
                    "round" => Some(Cap::Round),
                    "square" => Some(Cap::Square),
                    _ => None,
                },
            ),
            "stroke-linejoin" => put(
                &mut self.join,
                match value {
                    "miter" | "miter-clip" | "arcs" => Some(Join::Miter),
                    "round" => Some(Join::Round),
                    "bevel" => Some(Join::Bevel),
                    _ => None,
                },
            ),
            "stroke-miterlimit" => put(
                &mut self.miter_limit,
                fraction(value).filter(|&limit| limit >= 1.0),
            ),
            "stroke-dasharray" => {
                let lengths: Option<Vec<Length>> = value
                    .split(|c: char| c == ',' || c.is_ascii_whitespace())
                    .filter(|part| !part.is_empty() && *part != "none")
                    .map(|part| Length::parse(part).filter(|length| length.value >= 0.0))
                    .collect();
                put(&mut self.dashes, lengths);
            }
            "stroke-dashoffset" => put(&mut self.dash_offset, Length::parse(value)),
            "paint-order" => self.paint_order = paint_order(value),
            "shape-rendering" => self.crisp = matches!(value, "crispEdges" | "optimizeSpeed"),
            "color-interpolation" => self.linear_gradients = value == "linearRGB",
            "background-color" => put(&mut self.background, color(self.color).map(Some)),
            "transform-origin" => self.transform_origin = origin(value),
            "transform-box" => self.transform_box_fill = value == "fill-box",
            "vector-effect" => self.non_scaling_stroke = value == "non-scaling-stroke",
            "direction" => self.rtl = value == "rtl",
            "unicode-bidi" => {
                self.bidi_override = matches!(value, "bidi-override" | "isolate-override");
            }
            "d" => {
                if let Some(path) = css_path(value) {
                    self.geometry.d = Some(path);
                }
            }
            "writing-mode" => {
                self.vertical = value.starts_with("tb") || value.starts_with("vertical");
            }
            "visibility" => self.visible = value == "visible",
            "marker" => self.markers = [reference(), reference(), reference()],
            "marker-start" => self.markers[0] = reference(),
            "marker-mid" => self.markers[1] = reference(),
            "marker-end" => self.markers[2] = reference(),
            "display" => self.displayed = value != "none",
            "opacity" => put(&mut self.opacity, part(value)),
            "clip-path" => self.clip_path = reference(),
            "mask" => self.mask = reference(),
            "mask-mode" => {
                self.alpha_mask = match value.split(',').next() {
                    Some("alpha") => Some(true),
                    Some("luminance") => Some(false),
                    _ => None,
                };
            }
            "mask-type" => self.luminance_mask = value != "alpha",
            "filter" => self.filter = (value != "none").then(|| value.to_owned()),
            "mix-blend-mode" => put(&mut self.blend, Blend::parse(value)),
            "isolation" => self.isolated = value == "isolate",
            "stop-color" => put(&mut self.stop_color, color(self.color)),
            "stop-opacity" => put(&mut self.stop_opacity, part(value)),
            "flood-color" => put(&mut self.flood, color(self.color)),
            "flood-opacity" => put(&mut self.flood_opacity, part(value)),
            "lighting-color" => put(&mut self.lighting, color(self.color)),
            "overflow" => self.overflows = matches!(value, "visible" | "auto"),
            "transform" => self.transform = Some(value.to_owned()),
            "image-rendering" => {
                self.smooth_images =
                    !matches!(value, "pixelated" | "crisp-edges" | "optimizeSpeed");
            }
            "color-interpolation-filters" => self.linear_filters = value != "sRGB",
            _ if self.geometry.set_length(name, value) => {}
            _ => self.set_text(name, value, parent, &spacing),
        }
    }

    fn set_text(
        &mut self,
        name: &str,
        value: &str,
        parent: &Self,
        spacing: &dyn Fn(&str) -> Option<f64>,
    ) {
        match name {
            "font-size" => {
                let size = match value {
                    "xx-small" => Some(9.0),
                    "x-small" => Some(10.0),
                    "small" => Some(13.0),
                    "medium" => Some(16.0),
                    "large" => Some(18.0),
                    "x-large" => Some(24.0),
                    "xx-large" => Some(32.0),
                    "larger" => Some(parent.font_size * 1.2),
                    "smaller" => Some(parent.font_size / 1.2),
                    _ => Length::parse(value)
                        .map(|size| size.resolve(parent.font_size, parent.font_size)),
                };
                if let Some(size) = size.filter(|size| (0.0..1e6).contains(size)) {
                    self.font_size = size;
                }
            }
            "font-family" => {
                self.families = value
                    .split(',')
                    .map(|family| family.trim().trim_matches(['"', '\'']).to_owned())
                    .filter(|family| !family.is_empty())
                    .collect();
            }
            "font-weight" => {
                self.weight = match value {
                    "normal" => 400,
                    "bold" => 700,
                    "bolder" => match parent.weight {
                        0..350 => 400,
                        350..550 => 700,
                        _ => 900,
                    },
                    "lighter" => match parent.weight {
                        0..550 => 100,
                        550..750 => 400,
                        _ => 700,
                    },
                    _ => fraction(value)
                        .filter(|weight| (1.0..=1000.0).contains(weight))
                        .map_or(self.weight, |weight| weight as u16),
                };
            }
            "font-style" => {
                self.italic = value.starts_with("italic") || value.starts_with("oblique")
            }
            "font-variant" => self.small_caps = value.contains("small-caps"),
            "font" => {
                // `[style] [variant] [weight] size[/height] family`.
                (self.weight, self.italic, self.small_caps) = (400, false, false);
                let mut rest = value;
                while let Some((word, after)) = rest.split_once(' ') {
                    let size = word.split('/').next().unwrap_or(word);
                    let sized = Length::parse(size)
                        .is_some_and(|_| size.ends_with(|c: char| !c.is_ascii_digit()));
                    if sized || matches!(size, "small" | "medium" | "large") {
                        self.set_text("font-size", size, parent, spacing);
                        self.set_text("font-family", after, parent, spacing);
                        break;
                    }
                    match word {
                        "italic" | "oblique" => self.italic = true,
                        "small-caps" => self.small_caps = true,
                        "bold" | "bolder" | "lighter" => {
                            self.set_text("font-weight", word, parent, spacing);
                        }
                        _ if word.bytes().all(|byte| byte.is_ascii_digit()) => {
                            self.set_text("font-weight", word, parent, spacing);
                        }
                        _ => {}
                    }
                    rest = after.trim_start();
                }
            }
            "text-anchor" => {
                self.anchor = match value {
                    "middle" => Anchor::Middle,
                    "end" => Anchor::End,
                    _ => Anchor::Start,
                };
            }
            "letter-spacing" => self.letter_spacing = spacing(value).unwrap_or(self.letter_spacing),
            "word-spacing" => self.word_spacing = spacing(value).unwrap_or(self.word_spacing),
            "font-kerning" => self.kerning = value != "none",
            "kerning" => self.kerning = value == "auto",
            "xml:space" => self.keep_spaces = value == "preserve",
            "white-space" => self.keep_spaces = value.starts_with("pre"),
            "baseline-shift" => {
                self.baseline_shift = match value {
                    "sub" => Shift::Sub,
                    "super" => Shift::Super,
                    _ => Shift::By(
                        Length::parse(value)
                            .map_or(0.0, |shift| shift.resolve(self.font_size, self.font_size)),
                    ),
                };
            }
            "dominant-baseline" => {
                self.baseline = Baseline::parse(value).unwrap_or(self.baseline);
            }
            "alignment-baseline" => self.own_baseline = Baseline::parse(value),
            _ => {}
        }
    }

    /// `inherit` restores `parent`'s value, even if an earlier attribute or
    /// rule on this element already overwrote it.
    fn inherit(&mut self, name: &str, parent: &Self) {
        match name {
            "color" => self.color = parent.color,
            "fill" => self.fill.clone_from(&parent.fill),
            "fill-opacity" => self.fill_opacity = parent.fill_opacity,
            "fill-rule" => self.fill_rule = parent.fill_rule,
            "clip-rule" => self.clip_rule = parent.clip_rule,
            "stroke" => self.stroke.clone_from(&parent.stroke),
            "stroke-opacity" => self.stroke_opacity = parent.stroke_opacity,
            "stroke-width" => self.stroke_width = parent.stroke_width,
            "stroke-linecap" => self.cap = parent.cap,
            "stroke-linejoin" => self.join = parent.join,
            "stroke-miterlimit" => self.miter_limit = parent.miter_limit,
            "stroke-dasharray" => self.dashes.clone_from(&parent.dashes),
            "stroke-dashoffset" => self.dash_offset = parent.dash_offset,
            "paint-order" => self.paint_order = parent.paint_order,
            "shape-rendering" => self.crisp = parent.crisp,
            "color-interpolation" => self.linear_gradients = parent.linear_gradients,
            "color-interpolation-filters" => self.linear_filters = parent.linear_filters,
            "visibility" => self.visible = parent.visible,
            "marker" => self.markers.clone_from(&parent.markers),
            "marker-start" => self.markers[0].clone_from(&parent.markers[0]),
            "marker-mid" => self.markers[1].clone_from(&parent.markers[1]),
            "marker-end" => self.markers[2].clone_from(&parent.markers[2]),
            "font-size" => self.font_size = parent.font_size,
            "font-family" => self.families.clone_from(&parent.families),
            "font-weight" => self.weight = parent.weight,
            "font-style" => self.italic = parent.italic,
            "font-variant" => self.small_caps = parent.small_caps,
            "text-anchor" => self.anchor = parent.anchor,
            "letter-spacing" => self.letter_spacing = parent.letter_spacing,
            "word-spacing" => self.word_spacing = parent.word_spacing,
            "direction" => self.rtl = parent.rtl,
            "unicode-bidi" => self.bidi_override = parent.bidi_override,
            "writing-mode" => self.vertical = parent.vertical,
            "dominant-baseline" => self.baseline = parent.baseline,
            "image-rendering" => self.smooth_images = parent.smooth_images,
            "opacity" => self.opacity = parent.opacity,
            "clip-path" => self.clip_path.clone_from(&parent.clip_path),
            "mask" => self.mask.clone_from(&parent.mask),
            "filter" => self.filter.clone_from(&parent.filter),
            "display" => self.displayed = parent.displayed,
            "stop-color" => self.stop_color = parent.stop_color,
            "stop-opacity" => self.stop_opacity = parent.stop_opacity,
            "flood-color" => self.flood = parent.flood,
            "flood-opacity" => self.flood_opacity = parent.flood_opacity,
            "lighting-color" => self.lighting = parent.lighting,
            "overflow" => self.overflows = parent.overflows,
            _ => {}
        }
    }
}

/// Everything set on `node`, the strongest last.
fn declared(
    document: &Document,
    sheet: &Sheet,
    node: usize,
    element: &Node,
) -> Vec<(String, String)> {
    // Path data and the like is long, and no property.
    let properties = element.attributes.iter();
    let mut declared: Vec<(String, String)> = properties
        .filter(|(name, _)| {
            !matches!(name.as_str(), "d" | "points" | "href" | "id" | "style")
                // These are properties only of style sheets.
                && !matches!(name.as_str(), "mix-blend-mode" | "isolation" | "mask-mode")
                && !matches!(name.as_str(), "marker" | "font" | "background-color")
        })
        .cloned()
        .collect();
    let mut important = Vec::new();
    let mut add = |declarations: &[Declaration]| {
        for (name, value, is_important) in declarations {
            let place = if *is_important {
                &mut important
            } else {
                &mut declared
            };
            place.push((name.clone(), value.clone()));
        }
    };
    for (selector, declarations) in &sheet.rules {
        if selector.matches(document, node) {
            add(declarations);
        }
    }
    if let Some(style) = element.attribute("style") {
        add(&declarations(&without_comments(style)));
    }
    declared.extend(important);
    declared
}

#[cfg(test)]
mod tests {
    use super::super::xml;
    use super::*;

    fn style_of(source: &str, id: &str) -> Style {
        let document = xml::parse(source).unwrap();
        let mut sheet = Sheet::default();
        for (at, node) in document.nodes.iter().enumerate() {
            if node.name == "style" {
                sheet.add(&document.text_of(at));
            }
        }
        let mut chain = Vec::new();
        let mut at = document
            .nodes
            .iter()
            .position(|node| node.attribute("id") == Some(id));
        while let Some(node) = at {
            chain.push(node);
            at = document.nodes[node].parent;
        }
        chain.iter().rev().fold(Style::default(), |style, &node| {
            style.child(&document, &sheet, node)
        })
    }

    #[test]
    fn the_cascade_and_inheritance() {
        let source = r#"<svg><style>/* x */ g > .a { fill: red } #b.a{fill:blue}
            rect { fill: green !important; opacity: .5 } svg g rect {stroke-width:3}
            @media print { rect { opacity: 0 } }</style>
            <g fill="white" stroke="lime" opacity="0.2" font-size="10">
            <path id="p" class="a z" fill="black"/><path id="b" class="a"/>
            <rect id="r" class="a" style="fill:red;stroke-width:2em"/><path id="s"/></g></svg>"#;
        let fill = |id| match style_of(source, id).fill {
            Paint::Color(color) => color.rgb,
            other => panic!("{other:?}"),
        };
        assert_eq!(fill("p"), [255, 0, 0]);
        assert_eq!(fill("b"), [0, 0, 255]);
        assert_eq!(fill("r"), [0, 128, 0]);
        assert_eq!(fill("s"), [255; 3]);
        let rect = style_of(source, "r");
        assert_eq!(rect.opacity, 0.5);
        assert_eq!(rect.stroke_width.resolve(rect.font_size, 0.0), 20.0);
        assert_eq!(style_of(source, "s").opacity, 1.0);
    }
}
