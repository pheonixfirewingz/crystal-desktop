//! Text (SVG 1.1 chapter 10) as outlines from the installed fonts.
//!
//! Characters are placed one by one, with kerning. Scripts whose letters
//! change shape with their neighbours (Arabic, Devanagari) are drawn with
//! their plain letters.

use super::geometry::{Line, Matrix, Path, Point, Rect, Segment};
use super::render::{Renderer, State};
use super::style::{Anchor, Baseline, Shift, Style};
use super::value::{Length, Numbers};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::OnceLock;
use ttf_parser::{Face, GlyphId, Tag};

/// Font files looked at, and the largest one read.
const MAX_FILES: usize = 16 * 1024;
const MAX_FONT_BYTES: u64 = 128 << 20;
/// Characters one text element may hold.
const MAX_CHARS: usize = 100_000;

/// Text of one style, as a shape.
pub(super) struct Span {
    pub path: Path,
    pub style: Rc<Style>,
    /// Around the characters' cells: what gradients are measured against.
    pub cell: Option<Rect>,
}

pub(super) fn bounds(spans: &[Span]) -> Option<Rect> {
    spans
        .iter()
        .filter_map(|span| span.cell)
        .reduce(Rect::union)
}

/// An installed font face, known by what its tables say.
#[derive(Debug)]
struct Installed {
    path: PathBuf,
    /// Its place in a collection, and where its table directory is.
    index: u32,
    families: Vec<String>,
    /// The lightest and heaviest it can be drawn.
    weights: (u16, u16),
    width: u16,
    italic: bool,
    /// Whether it has a shape of its own for each size.
    sized: bool,
    /// Where its character map is.
    cmap: (u32, u32),
}

/// The fonts a drawing uses.
#[derive(Default)]
pub(super) struct Fonts {
    loaded: Vec<(usize, Rc<Vec<u8>>)>,
    /// Characters looked for in every font, and where they were found.
    fallbacks: Vec<(char, Option<usize>)>,
}

fn installed() -> &'static [Installed] {
    // Kept: reading every font's names for each drawing costs far more
    // than the list takes.
    static INSTALLED: OnceLock<Vec<Installed>> = OnceLock::new();
    INSTALLED.get_or_init(|| {
        let mut directories = Vec::new();
        let variable = |name| std::env::var_os(name).map(PathBuf::from);
        let data = variable("XDG_DATA_HOME")
            .or_else(|| variable("HOME").map(|home| home.join(".local/share")));
        directories.extend(data.map(|data| (data.join("fonts"), 0)));
        directories.push(("/usr/local/share/fonts".into(), 0));
        directories.push(("/usr/share/fonts".into(), 0));
        let mut files = Vec::new();
        let mut seen = 0;
        while let Some((directory, depth)) = directories.pop() {
            let entries = std::fs::read_dir(directory).into_iter().flatten();
            for entry in entries.flatten() {
                seen += 1;
                if seen > MAX_FILES {
                    break;
                }
                let path = entry.path();
                let is_directory = entry.file_type().is_ok_and(|kind| kind.is_dir());
                let extension = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or_default();
                if is_directory && depth < 6 {
                    directories.push((path, depth + 1));
                } else if ["ttf", "otf", "ttc"]
                    .iter()
                    .any(|e| extension.eq_ignore_ascii_case(e))
                {
                    files.push(path);
                }
            }
        }
        files.sort();
        let mut faces = Vec::new();
        for path in files {
            // A file that cannot be read is no font.
            let _ = faces_of(&path, &mut faces);
        }
        faces
    })
}

/// Adds the faces in the font file `path` to `faces`.
fn faces_of(path: &std::path::Path, faces: &mut Vec<Installed>) -> io::Result<()> {
    let mut file = File::open(path)?;
    let mut read = |at: u32, length: usize| -> io::Result<Vec<u8>> {
        file.seek(SeekFrom::Start(at.into()))?;
        let mut data = Vec::new();
        (&mut file).take(length as u64).read_to_end(&mut data)?;
        Ok(data)
    };
    let u16_at = |data: &[u8], at: usize| {
        data.get(at..at + 2)
            .map_or(0, |b| u16::from_be_bytes([b[0], b[1]]))
    };
    let u32_at = |data: &[u8], at: usize| {
        u32::from(u16_at(data, at)) << 16 | u32::from(u16_at(data, at + 2))
    };
    let head = read(0, 12)?;
    let starts = if head.starts_with(b"ttcf") {
        let count = u32_at(&head, 8).min(64) as usize;
        let list = read(12, count * 4)?;
        (0..list.len() / 4)
            .map(|at| u32_at(&list, at * 4))
            .collect()
    } else {
        vec![0]
    };
    for (index, start) in (0..).zip(starts) {
        let count = u16_at(&read(start, 12)?, 4).min(128);
        let directory = read(start.saturating_add(12), usize::from(count) * 16)?;
        let table = |tag: &[u8]| {
            let entry = directory
                .chunks_exact(16)
                .find(|entry| &entry[..4] == tag)?;
            Some((u32_at(entry, 8), u32_at(entry, 12).min(1 << 24)))
        };
        // Outlines are what is drawn: bitmap fonts are of no use.
        let outlines = [b"glyf", b"CFF "].iter().any(|tag| table(*tag).is_some());
        let (Some(cmap), Some(names), true) = (table(b"cmap"), table(b"name"), outlines) else {
            continue;
        };
        let names = read(names.0, names.1 as usize)?;
        let Some(names) = ttf_parser::name::Table::parse(&names) else {
            continue;
        };
        let mut families = Vec::new();
        for name in names.names {
            use ttf_parser::name_id::{FAMILY, TYPOGRAPHIC_FAMILY};
            if matches!(name.name_id, FAMILY | TYPOGRAPHIC_FAMILY)
                && let Some(family) = name.to_string()
                && !families.contains(&family)
            {
                families.push(family);
            }
        }
        let os2 = table(b"OS/2").map_or(Ok(Vec::new()), |(at, _)| read(at, 64))?;
        let weight = match u16_at(&os2, 4) {
            0 => 400,
            weight => weight,
        };
        let mut weights = (weight, weight);
        let mut sized = false;
        if let Some((at, length)) = table(b"fvar") {
            let axes = read(at, (length as usize).min(1024))?;
            let (first, size) = (u16_at(&axes, 4), u16_at(&axes, 10).max(1));
            let first = axes.get(usize::from(first)..).unwrap_or_default();
            for axis in first
                .chunks_exact(size.into())
                .take(u16_at(&axes, 8).into())
            {
                if axis.starts_with(b"wght") {
                    weights = (u16_at(axis, 4), u16_at(axis, 12));
                }
                sized |= axis.starts_with(b"opsz");
            }
        }
        faces.push(Installed {
            path: path.to_owned(),
            index,
            families,
            weights,
            width: u16_at(&os2, 6),
            italic: u16_at(&os2, 62) & 0x201 != 0,
            sized,
            cmap,
        });
    }
    Ok(())
}

/// What stands in for a family that is not installed, the best first.
fn substitutes(family: &str) -> &'static [&'static str] {
    match family.to_ascii_lowercase().as_str() {
        "serif" | "times" | "times new roman" | "georgia" => {
            &["Liberation Serif", "Tinos", "Noto Serif", "DejaVu Serif"]
        }
        "monospace" | "courier" | "courier new" | "consolas" | "menlo" | "monaco" => &[
            "Liberation Mono",
            "Cousine",
            "Noto Sans Mono",
            "DejaVu Sans Mono",
            "Adwaita Mono",
        ],
        "arial" | "helvetica" | "helvetica neue" => &["Liberation Sans", "Arimo"],
        "verdana" | "geneva" => &["DejaVu Sans"],
        "sans" | "sans-serif" | "system-ui" => SANS,
        _ => &[],
    }
}

const SANS: &[&str] = &[
    "Noto Sans",
    "DejaVu Sans",
    "Adwaita Sans",
    "Cantarell",
    "Liberation Sans",
    "Open Sans",
    "Roboto",
];

impl Fonts {
    /// The installed face nearest to what `style` asks for.
    fn find(style: &Style) -> Option<usize> {
        let faces = installed();
        let best = |family: &str| {
            let faces = faces.iter().enumerate();
            let family = faces.filter(|(_, face)| {
                let mut names = face.families.iter();
                names.any(|name| name.eq_ignore_ascii_case(family))
            });
            family
                .min_by_key(|(_, face)| {
                    let near = style.weight.clamp(face.weights.0, face.weights.1);
                    (
                        face.italic != style.italic,
                        face.width.abs_diff(5),
                        near.abs_diff(style.weight),
                    )
                })
                .map(|(at, _)| at)
        };
        let families = style.families.iter().map(String::as_str);
        families
            .flat_map(|family| std::iter::once(family).chain(substitutes(family).iter().copied()))
            // Browsers take a serif face where none is asked for.
            .chain(substitutes("serif").iter().copied())
            .chain(SANS.iter().copied())
            .find_map(best)
            .or_else(|| (!faces.is_empty()).then_some(0))
    }

    /// A font file's contents.
    fn load(&mut self, face: usize) -> Option<Rc<Vec<u8>>> {
        if let Some((_, data)) = self.loaded.iter().find(|(known, _)| *known == face) {
            return Some(data.clone());
        }
        let path = &installed()[face].path;
        // Faces of one collection share its file.
        let same = |(known, _): &&(usize, Rc<Vec<u8>>)| installed()[*known].path == *path;
        let data = match self.loaded.iter().find(same) {
            Some((_, data)) => data.clone(),
            None => {
                let size = path.metadata().ok()?.len();
                if size > MAX_FONT_BYTES {
                    return None;
                }
                Rc::new(std::fs::read(path).ok()?)
            }
        };
        self.loaded.push((face, data.clone()));
        Some(data)
    }

    /// Any installed face with an outline for `character`.
    fn fallback(&mut self, character: char) -> Option<usize> {
        if let Some((_, face)) = self.fallbacks.iter().find(|(c, _)| *c == character) {
            return *face;
        }
        let known = self.fallbacks.iter().filter_map(|&(_, face)| face);
        // Text goes on in one script: the last found is the likeliest.
        let mut order: Vec<usize> = known.collect();
        order.reverse();
        order.dedup();
        let mut others: Vec<usize> = (0..installed().len()).collect();
        others.retain(|&at| {
            let face = &installed()[at];
            let mut names = face.families.iter();
            // That one has a box for every character there is.
            let is_last_resort = names.any(|name| name.starts_with("Last"));
            !face.italic && face.weights.0 <= 400 && face.weights.1 >= 400 && !is_last_resort
        });
        others.sort_by_key(|&at| {
            let name = installed()[at].families.first().map_or("", String::as_str);
            (
                !name.starts_with("Noto Sans"),
                name.contains("Mono"),
                !name.contains("Sans"),
            )
        });
        order.extend(others);
        let found = order
            .into_iter()
            .find(|&at| has(&installed()[at], character));
        self.fallbacks.push((character, found));
        found
    }
}

/// Whether a face's character map holds `character`, read without the rest
/// of the file.
fn has(face: &Installed, character: char) -> bool {
    let read = || -> io::Result<Vec<u8>> {
        let mut file = File::open(&face.path)?;
        file.seek(SeekFrom::Start(face.cmap.0.into()))?;
        let mut data = Vec::new();
        file.take(face.cmap.1.into()).read_to_end(&mut data)?;
        Ok(data)
    };
    read().is_ok_and(|data| {
        let table = ttf_parser::cmap::Table::parse(&data);
        table.is_some_and(|table| {
            let unicode = table
                .subtables
                .into_iter()
                .filter(|table| table.is_unicode());
            let glyphs = unicode.filter_map(|table| table.glyph_index(character.into()));
            glyphs.into_iter().any(|glyph| glyph.0 != 0)
        })
    })
}

/// A face as text uses it: which it is, how heavy, and the size it is
/// drawn for, if that changes its shapes.
type Key = (usize, u16, u16);

/// The characters' own positions given by an element.
struct Positions {
    start: usize,
    /// `x`, `y`, `dx`, `dy`.
    lists: [Vec<f64>; 4],
    rotate: Vec<f64>,
}

struct Char {
    value: char,
    style: Rc<Style>,
    size: f64,
    x: Option<f64>,
    y: Option<f64>,
    dx: f64,
    dy: f64,
    rotate: f64,
    /// How far above the baseline.
    shift: f64,
    /// The path this is written along, if any.
    path: Option<usize>,
    /// Extra room after it, and how much wider it is drawn.
    extra: f64,
    stretch: f64,
}

/// A path that text is written along.
struct Along {
    lines: Vec<Line>,
    offset: f64,
}

#[derive(Default)]
struct Walk {
    chars: Vec<Char>,
    positions: Vec<Positions>,
    paths: Vec<Along>,
    /// Characters from and to, the length wanted, and whether by
    /// stretching.
    lengths: Vec<(usize, usize, f64, bool)>,
}

impl Walk {
    fn element(
        &mut self,
        renderer: &mut Renderer<'_>,
        index: usize,
        style: &Style,
        state: &State,
        shift: f64,
        path: Option<usize>,
    ) {
        let node = renderer.node(index);
        let start = self.chars.len();
        let list = |name: &str, axis: usize| -> Vec<f64> {
            let whole = [state.view.0, state.view.1][axis];
            let values = node.attribute(name).unwrap_or_default();
            values
                .split(|c: char| c == ',' || c.is_ascii_whitespace())
                .filter(|value| !value.is_empty())
                .map_while(Length::parse)
                .map(|length| length.resolve(style.font_size, whole))
                .collect()
        };
        self.positions.push(Positions {
            start,
            lists: [list("x", 0), list("y", 1), list("dx", 0), list("dy", 1)],
            rotate: Numbers::all(node.attribute("rotate").unwrap_or_default()),
        });
        let shared = Rc::new(style.clone());
        for &child in &node.children {
            let inner = renderer.node(child);
            if inner.name.is_empty() {
                self.text(&inner.text, &shared, shift, path);
                continue;
            }
            let known = matches!(inner.name.as_str(), "tspan" | "a" | "textPath" | "tref");
            if !inner.is_svg || !known || !renderer.applies(child) {
                continue;
            }
            let style = style.child(renderer.document, &renderer.sheet, child);
            if !style.displayed {
                continue;
            }
            let mut path = path;
            if inner.name == "textPath" {
                let Some(along) = along(renderer, child, &style, state) else {
                    continue;
                };
                path = Some(self.paths.len());
                self.paths.push(along);
            }
            let shift = shift + shift_of(renderer, &style, &shared);
            if inner.name == "tref" {
                let text = renderer
                    .linked(child)
                    .map(|target| all_text(renderer, target));
                self.text(&text.unwrap_or_default(), &Rc::new(style), shift, path);
                continue;
            }
            self.element(renderer, child, &style, state, shift, path);
        }
        self.positions.pop();
        let length = node.attribute("textLength").and_then(Length::parse);
        if let Some(length) = length {
            let length = length.resolve(style.font_size, state.view.0);
            let stretch = node.attribute("lengthAdjust") == Some("spacingAndGlyphs");
            self.lengths
                .push((start, self.chars.len(), length, stretch));
        }
    }

    fn text(&mut self, text: &str, style: &Rc<Style>, shift: f64, path: Option<usize>) {
        for value in text.chars() {
            let value = if value.is_ascii_whitespace() {
                ' '
            } else {
                value
            };
            if value.is_control() || is_hidden(value) || self.chars.len() >= MAX_CHARS {
                continue;
            }
            // Spaces run together, and none begin a text.
            let after_space = self.chars.last().is_none_or(|last| last.value == ' ');
            if value == ' ' && !style.keep_spaces && after_space {
                continue;
            }
            let at = self.chars.len();
            let given = |list: usize| {
                let mut positions = self.positions.iter().rev();
                positions.find_map(|p| p.lists[list].get(at - p.start).copied())
            };
            let rotate = self
                .positions
                .iter()
                .rev()
                .find_map(|p| p.rotate.get(at - p.start).or(p.rotate.last()).copied());
            let small = style.small_caps && value.is_lowercase();
            let mut char = Char {
                value,
                style: style.clone(),
                size: style.font_size * if small { 0.8 } else { 1.0 },
                x: given(0),
                y: given(1),
                dx: given(2).unwrap_or(0.0),
                dy: given(3).unwrap_or(0.0),
                rotate: rotate.unwrap_or(0.0),
                shift,
                path,
                extra: 0.0,
                stretch: 1.0,
            };
            if small && let Some(upper) = value.to_uppercase().next() {
                char.value = upper;
            }
            self.chars.push(char);
        }
    }
}

/// All text in an element, for a `tref`.
fn all_text(renderer: &Renderer<'_>, index: usize) -> String {
    let node = renderer.node(index);
    let mut text = node.text.clone();
    for &child in &node.children {
        text.push_str(&all_text(renderer, child));
    }
    text
}

/// How far above the baseline of its parent an element's text is.
fn shift_of(renderer: &mut Renderer<'_>, style: &Style, parent: &Style) -> f64 {
    let down = match style.baseline_shift {
        Shift::By(shift) => return shift,
        Shift::Sub => true,
        Shift::Super => false,
    };
    // Fonts say where theirs belong.
    let given = Fonts::find(parent).and_then(|at| {
        let data = renderer.fonts.load(at)?;
        let face = Face::parse(&data, installed()[at].index).ok()?;
        let metrics = if down {
            face.subscript_metrics()
        } else {
            face.superscript_metrics()
        };
        Some(f64::from(metrics?.y_offset) / f64::from(face.units_per_em()))
    });
    let part = given.unwrap_or(if down { 0.2 } else { 0.4 });
    parent.font_size * if down { -part } else { part }
}

/// The path a `textPath` names, and where along it the text starts.
fn along(renderer: &Renderer<'_>, index: usize, style: &Style, state: &State) -> Option<Along> {
    let node = renderer.node(index);
    let target = renderer.linked(index)?;
    let mut path = renderer.path(target, &Style::default(), state)?;
    if let Some(own) = renderer.node(target).attribute("transform") {
        path.transform(super::value::transform(own)?);
    }
    // Curves are followed as finely as they are drawn.
    let scale = state.matrix.mean_scale().clamp(1e-3, 1e3);
    let mut lines = path.flatten(Matrix::scale(scale, scale));
    for line in lines.iter_mut().filter(|line| line.closed) {
        line.points.extend(line.points.first().copied());
    }
    for point in lines.iter_mut().flat_map(|line| &mut line.points) {
        *point = (point.0 / scale, point.1 / scale);
    }
    let total: f64 = lines.iter().map(length_of).sum();
    let given = node.attribute("startOffset");
    let offset = given.and_then(Length::parse);
    let mut offset = offset.map_or(0.0, |offset| offset.resolve(style.font_size, total));
    // Unless a percentage, it is measured as the path measures itself.
    let own = renderer.node(target).attribute("pathLength");
    let own = own.and_then(super::value::fraction);
    if !given.is_some_and(|text| text.contains('%'))
        && let Some(own) = own.filter(|&own| own > 0.0)
    {
        offset *= total / own;
    }
    Some(Along { lines, offset })
}

fn length_of(line: &Line) -> f64 {
    let pairs = line.points.windows(2);
    pairs
        .map(|p| (p[1].0 - p[0].0).hypot(p[1].1 - p[0].1))
        .sum()
}

/// The point `distance` along `lines`, and the direction there in degrees.
fn follow(lines: &[Line], mut distance: f64) -> Option<(Point, f64)> {
    if distance < 0.0 {
        return None;
    }
    for pair in lines.iter().flat_map(|line| line.points.windows(2)) {
        let (dx, dy) = (pair[1].0 - pair[0].0, pair[1].1 - pair[0].1);
        let length = dx.hypot(dy);
        if distance <= length && length > 0.0 {
            let part = distance / length;
            let point = (pair[0].0 + dx * part, pair[0].1 + dy * part);
            return Some((point, dy.atan2(dx).to_degrees()));
        }
        distance -= length;
    }
    None
}

/// Collects a glyph's outline, placed by a matrix.
struct Outline<'p> {
    path: &'p mut Path,
    matrix: Matrix,
    at: Point,
}

impl Outline<'_> {
    fn point(&self, x: f32, y: f32) -> Point {
        self.matrix.apply((x.into(), y.into()))
    }
}

impl ttf_parser::OutlineBuilder for Outline<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        self.at = self.point(x, y);
        self.path.move_to(self.at);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.at = self.point(x, y);
        self.path.line_to(self.at);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let to = self.point(x, y);
        self.path.quad_to(self.at, self.point(x1, y1), to);
        self.at = to;
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.at = self.point(x, y);
        let curve = (self.point(x1, y1), self.point(x2, y2));
        self.path.0.push(Segment::Cubic(curve.0, curve.1, self.at));
    }

    fn close(&mut self) {
        self.path.close();
    }
}

/// How much nearer `right` stands to `left`, in font units.
fn kerning(face: &Face<'_>, left: GlyphId, right: GlyphId) -> i32 {
    use ttf_parser::gpos::{PairAdjustment, PositioningSubtable};
    if let Some(gpos) = face.tables().gpos {
        let kern = Tag::from_bytes(b"kern");
        let mut found = false;
        for feature in gpos
            .features
            .into_iter()
            .filter(|feature| feature.tag == kern)
        {
            found = true;
            for lookup in feature.lookup_indices {
                let Some(lookup) = gpos.lookups.get(lookup) else {
                    continue;
                };
                for table in lookup.subtables.into_iter::<PositioningSubtable<'_>>() {
                    let PositioningSubtable::Pair(pair) = table else {
                        continue;
                    };
                    let Some(at) = pair.coverage().get(left) else {
                        continue;
                    };
                    let value = match pair {
                        PairAdjustment::Format1 { sets, .. } => {
                            sets.get(at).and_then(|set| set.get(right))
                        }
                        PairAdjustment::Format2 {
                            classes, matrix, ..
                        } => matrix.get((classes.0.get(left), classes.1.get(right))),
                    };
                    if let Some((value, _)) = value {
                        return value.x_advance.into();
                    }
                }
            }
        }
        if found {
            return 0;
        }
    }
    let tables = face.tables().kern.into_iter();
    tables
        .flat_map(|table| table.subtables)
        .filter(|table| table.horizontal && !table.variable && !table.has_state_machine)
        .find_map(|table| table.glyphs_kerning(left, right))
        .map_or(0, i32::from)
}

/// Marks that steer how text is laid out, and are never drawn.
fn is_hidden(character: char) -> bool {
    matches!(character, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}')
}

/// Whether a character stands upright in vertical text.
fn is_upright(character: char) -> bool {
    matches!(character, '\u{1100}'..='\u{11ff}' | '\u{2e80}'..='\u{a4cf}' | '\u{ac00}'..='\u{d7af}'
        | '\u{f900}'..='\u{faff}' | '\u{fe30}'..='\u{fe4f}' | '\u{ff00}'..='\u{ff60}'
        | '\u{1f300}'..='\u{3ffff}')
}

fn is_right_to_left(character: char) -> bool {
    matches!(character, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{feff}')
}

/// The shapes of the `text` element `index`.
pub(super) fn layout(
    renderer: &mut Renderer<'_>,
    index: usize,
    style: &Style,
    state: &State,
) -> io::Result<Vec<Span>> {
    let mut walk = Walk::default();
    walk.element(renderer, index, style, state, 0.0, None);
    let Walk {
        mut chars,
        paths,
        lengths,
        ..
    } = walk;
    while chars
        .last()
        .is_some_and(|last| last.value == ' ' && !last.style.keep_spaces)
    {
        chars.pop();
    }
    renderer.worked(chars.len() as u64 * 500)?;
    if chars.is_empty() {
        return Ok(Vec::new());
    }

    // Which face, at which weight, draws each character.
    let mut keys: Vec<Option<Key>> = Vec::with_capacity(chars.len());
    let mut last: Option<&Rc<Style>> = None;
    let mut current = None;
    for char in &chars {
        if !last.is_some_and(|last| Rc::ptr_eq(last, &char.style)) {
            last = Some(&char.style);
            let face = Fonts::find(&char.style);
            current = face.and_then(|face| Some((face, renderer.fonts.load(face)?)));
        }
        let Some((face, data)) = &current else {
            keys.push(None);
            continue;
        };
        let parsed = Face::parse(data, installed()[*face].index).ok();
        let own = parsed.and_then(|face| face.glyph_index(char.value));
        let face = match own {
            Some(_) => Some(*face),
            None if char.value.is_whitespace() => Some(*face),
            None => renderer.fonts.fallback(char.value).or(Some(*face)),
        };
        keys.push(face.map(|face| {
            let size = if installed()[face].sized {
                char.size as u16
            } else {
                0
            };
            (face, char.style.weight, size)
        }));
    }
    let mut files = Vec::new();
    for &key in keys.iter().flatten() {
        if !files.iter().any(|&(known, _)| known == key)
            && let Some(data) = renderer.fonts.load(key.0)
        {
            files.push((key, data));
        }
    }
    let faces: Vec<(Key, Face<'_>)> = files
        .iter()
        .filter_map(|((at, weight, size), data)| {
            let font = &installed()[*at];
            let mut face = Face::parse(data, font.index).ok()?;
            if font.weights.0 != font.weights.1 {
                let weight = (*weight).clamp(font.weights.0, font.weights.1);
                let _ = face.set_variation(Tag::from_bytes(b"wght"), weight.into());
            }
            if font.sized {
                let _ = face.set_variation(Tag::from_bytes(b"opsz"), f32::from(*size));
            }
            Some(((*at, *weight, *size), face))
        })
        .collect();
    let face_of = |at: usize| {
        let key = keys[at]?;
        faces
            .iter()
            .find(|(known, _)| *known == key)
            .map(|(_, face)| face)
    };
    let glyphs: Vec<GlyphId> = (0..chars.len())
        .map(|at| face_of(at)?.glyph_index(chars[at].value))
        .map(Option::unwrap_or_default)
        .collect();

    // How far each character moves the next.
    let mut advances: Vec<f64> = (0..chars.len())
        .map(|at| {
            let char = &chars[at];
            let Some(face) = face_of(at) else {
                return char.size / 2.0;
            };
            let scale = char.size / f64::from(face.units_per_em());
            let mut advance = f64::from(face.glyph_hor_advance(glyphs[at]).unwrap_or(0));
            if style.vertical && is_upright(char.value) {
                let height = face.glyph_ver_advance(glyphs[at]);
                advance = height.map_or(f64::from(face.units_per_em()), f64::from);
            }
            let next = chars.get(at + 1).filter(|next| {
                next.x.is_none()
                    && next.y.is_none()
                    && char.style.kerning
                    && keys[at] == keys[at + 1]
                    && next.size == char.size
            });
            if next.is_some() {
                advance += f64::from(kerning(face, glyphs[at], glyphs[at + 1]));
            }
            let mut advance = advance * scale + char.style.letter_spacing;
            if char.value == ' ' {
                advance += char.style.word_spacing;
            }
            advance
        })
        .collect();
    for (from, to, wanted, stretch) in lengths {
        let to = to.min(chars.len());
        if from >= to {
            continue;
        }
        let natural: f64 = advances[from..to].iter().sum();
        if stretch && natural > 0.0 {
            for (char, advance) in chars[from..to].iter_mut().zip(&mut advances[from..to]) {
                char.stretch *= wanted / natural;
                *advance *= wanted / natural;
            }
        } else if to - from > 1 {
            let extra = (wanted - natural) / (to - from - 1) as f64;
            for char in &mut chars[from..to - 1] {
                char.extra += extra;
            }
        }
    }

    // Chunks, each from one absolute position to the next, are aligned as
    // a whole.
    let mut places: Vec<(Point, f64)> = Vec::with_capacity(chars.len());
    let mut pen = (0.0, 0.0);
    let mut start = 0;
    while start < chars.len() {
        let starts_chunk = |at: usize| {
            let (char, before) = (&chars[at], &chars[at - 1]);
            char.path != before.path
                || (char.path.is_none() && (char.x.is_some() || char.y.is_some()))
        };
        let end = (start + 1..chars.len())
            .find(|&at| starts_chunk(at))
            .unwrap_or(chars.len());
        let first = &chars[start];
        if let Some(path) = first.path {
            pen.0 = paths[path].offset + first.x.unwrap_or(0.0);
            pen.1 = 0.0;
        } else {
            pen = (first.x.unwrap_or(pen.0), first.y.unwrap_or(pen.1));
        }
        let vertical = style.vertical && first.path.is_none();
        let from = if vertical {
            pen.1 + first.dy
        } else {
            pen.0 + first.dx
        };
        for (char, advance) in chars[start..end].iter().zip(&advances[start..end]) {
            pen = (pen.0 + char.dx, pen.1 + char.dy);
            places.push((pen, char.rotate));
            *(if vertical { &mut pen.1 } else { &mut pen.0 }) += advance + char.extra;
        }
        if !vertical {
            turn_around(
                &chars[start..end],
                &advances[start..end],
                &mut places[start..end],
            );
        }
        // All from the first place to the last is aligned, without the
        // room after the last letter.
        let position = |at: usize| {
            if vertical {
                places[at].0.1
            } else {
                places[at].0.0
            }
        };
        let (mut low, mut high) = (f64::INFINITY, f64::NEG_INFINITY);
        for at in start..end {
            let place = position(at);
            low = low.min(place);
            high = high.max(place + advances[at] - chars[at].style.letter_spacing);
        }
        let shift = match (first.style.anchor, !vertical && first.style.rtl) {
            (Anchor::Start, false) | (Anchor::End, true) => from - low,
            (Anchor::Middle, _) => from - (low + high) / 2.0,
            (Anchor::End, false) | (Anchor::Start, true) => from - high,
        };
        for place in &mut places[start..end] {
            *(if vertical {
                &mut place.0.1
            } else {
                &mut place.0.0
            }) += shift;
        }
        *(if vertical { &mut pen.1 } else { &mut pen.0 }) += shift;
        if let Some(path) = first.path {
            // The text after goes on from the last letter.
            let last = follow(&paths[path].lines, pen.0).map(|(point, _)| point);
            let ends = paths[path].lines.last().and_then(|line| line.points.last());
            let last = last.or(ends.copied());
            for (place, advance) in places[start..end].iter_mut().zip(&advances[start..end]) {
                let middle = place.0.0 + advance / 2.0;
                *place = match follow(&paths[path].lines, middle) {
                    Some((point, angle)) => {
                        let turn =
                            Matrix::translate(point.0, point.1).then_inner(Matrix::rotate(angle));
                        (turn.apply((-advance / 2.0, place.0.1)), angle + place.1)
                    }
                    // Characters past the ends are not drawn.
                    None => ((f64::NAN, f64::NAN), 0.0),
                };
            }
            pen = last.unwrap_or(pen);
        }
        start = end;
    }

    let mut runs: Vec<Run> = Vec::new();
    for (at, char) in chars.iter().enumerate() {
        let ((x, y), rotate) = places[at];
        let Some(face) = face_of(at) else {
            continue;
        };
        if x.is_nan() {
            continue;
        }
        if !runs
            .last()
            .is_some_and(|run| Rc::ptr_eq(&run.style, &char.style))
        {
            runs.push(Run::new(char.style.clone()));
        }
        let Some(run) = runs.last_mut() else {
            continue;
        };
        let scale = char.size / f64::from(face.units_per_em());
        let (top, bottom) = (
            f64::from(face.ascender()) * scale,
            f64::from(face.descender()) * scale,
        );
        let mut place = Matrix::translate(x, y).then_inner(Matrix::rotate(rotate));
        if style.vertical && char.path.is_none() {
            if is_upright(char.value) {
                let width = face.glyph_hor_advance(glyphs[at]).unwrap_or(0);
                let down = (advances[at] - (top - bottom)) / 2.0 + top;
                let across = -f64::from(width) * scale / 2.0;
                place = place.then_inner(Matrix::translate(across, down));
            } else {
                place = place
                    .then_inner(Matrix::rotate(90.0))
                    .then_inner(Matrix::translate(0.0, (top + bottom) / 2.0 - char.shift));
            }
        } else {
            let baseline = char.style.own_baseline.unwrap_or(char.style.baseline);
            let down = match baseline {
                Baseline::Alphabetic => 0.0,
                Baseline::Middle => f64::from(face.x_height().unwrap_or(0)) * scale / 2.0,
                Baseline::Central => (top + bottom) / 2.0,
                Baseline::Hanging => top * 0.8,
                Baseline::Mathematical => top / 2.0,
                Baseline::Top => top,
                Baseline::Bottom => bottom,
            };
            place = place.then_inner(Matrix::translate(0.0, down - char.shift));
        }
        let mut outline = Outline {
            path: &mut run.path,
            matrix: place.then_inner(Matrix::scale(scale * char.stretch, -scale)),
            at: (0.0, 0.0),
        };
        if char.value != ' ' {
            face.outline_glyph(glyphs[at], &mut outline);
        }
        let cell = Rect::new(0.0, -top, advances[at], top - bottom).transformed(place);
        run.cell = Some(run.cell.map_or(cell, |known| known.union(cell)));
        // Lines are as thick, and as far off, as the text that asked for
        // them has them.
        let units = f64::from(face.units_per_em());
        let (underline, through) = (face.underline_metrics(), face.strikeout_metrics());
        let thick = underline.map_or(0.05, |line| f64::from(line.thickness) / units);
        let heights = [
            underline.map_or(-0.1, |line| f64::from(line.position) / units),
            f64::from(face.ascender()) / units,
            through.map_or(0.3, |line| f64::from(line.position) / units),
        ];
        let lines = run.lines.iter_mut().zip(&char.style.decorations);
        for ((path, wanted), height) in lines.zip(heights) {
            let Some(wanted) = wanted else {
                continue;
            };
            let size = wanted.font_size;
            let width = advances[at] + char.extra;
            let middle = -height * size;
            let mut line = Path::rect(Rect::new(
                0.0,
                middle - thick * size / 2.0,
                width,
                thick * size,
            ));
            line.transform(place);
            path.0.append(&mut line.0);
        }
    }
    let spans: Vec<Span> = runs.into_iter().flat_map(Run::spans).collect();
    let work = spans.iter().map(|span| span.path.0.len() as u64 * 4).sum();
    renderer.worked(work)?;
    Ok(spans)
}

/// Characters of one style, one after the other.
struct Run {
    style: Rc<Style>,
    path: Path,
    /// Under, over, and through.
    lines: [Path; 3],
    cell: Option<Rect>,
}

impl Run {
    fn new(style: Rc<Style>) -> Self {
        Self {
            style,
            path: Path::default(),
            lines: Default::default(),
            cell: None,
        }
    }

    /// Lines under and over the text are behind it, those through before.
    fn spans(self) -> impl Iterator<Item = Span> {
        let [under, over, through] = self.lines;
        let styles = self.style.decorations.clone();
        let [under_style, over_style, through_style] = styles;
        let line = |path: Path, style: Option<Rc<Style>>| {
            let cell = path.bounds();
            style
                .filter(|_| cell.is_some())
                .map(|style| Span { path, style, cell })
        };
        let text = Span {
            path: self.path,
            style: self.style,
            cell: self.cell,
        };
        [
            line(under, under_style),
            line(over, over_style),
            Some(text),
            line(through, through_style),
        ]
        .into_iter()
        .flatten()
    }
}

/// Runs of right-to-left letters are read from their right end.
fn turn_around(chars: &[Char], advances: &[f64], places: &mut [(Point, f64)]) {
    let is_rtl = |char: &Char| {
        if char.style.bidi_override {
            char.style.rtl
        } else {
            is_right_to_left(char.value)
        }
    };
    let mut at = 0;
    while let Some(from) = (at..chars.len()).find(|&at| is_rtl(&chars[at])) {
        let mut to = from + 1;
        for (next, char) in chars.iter().enumerate().skip(to) {
            if is_rtl(char) {
                to = next + 1;
            } else if char.value.is_alphanumeric() {
                break;
            }
        }
        let left = places[from].0.0;
        let right = places[to - 1].0.0 + advances[to - 1];
        for (place, advance) in places[from..to].iter_mut().zip(&advances[from..to]) {
            place.0.0 = left + right - place.0.0 - advance;
        }
        at = to;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_a_path() {
        let lines = Path::parse("M0 0 H10 V10").flatten(Matrix::IDENTITY);
        assert_eq!(follow(&lines, 5.0), Some(((5.0, 0.0), 0.0)));
        assert_eq!(follow(&lines, 15.0), Some(((10.0, 5.0), 90.0)));
        assert_eq!(follow(&lines, 25.0), None);
        assert_eq!(follow(&lines, -1.0), None);
    }
}
