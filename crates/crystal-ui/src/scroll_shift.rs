//! Scrolling by moving pixels.
//!
//! A step of a scroll view changes little: the content moves and a strip of
//! it comes into view. When the last frame is still in the buffer, its pixels
//! are moved, and only the strip, what stays in place over or behind the
//! content (the thumb, rounded corners, floating bars), and what changed on
//! its own is drawn. [`plan`] gives up whenever that could differ from
//! drawing the view again, and the frame then draws all of it.

use crate::geom::{Radii, Rect, Scale};
use crate::layout::{Axis, ContainerKind, PanelBoxProps};
use crate::theme::{Theme, WidgetGlass};
use crate::tree::{NodeKind, Tree, WidgetId};
use crate::widgets::Moved;
use crate::widgets::scrollbar::SCROLLBAR_HIT_WIDTH;
use crystal_renderer::{MAX_SCROLLED_PIECES, Rect as PxRect, ScrolledPixels};

/// A frame that draws more pieces after a move draws the whole view.
const MAX_PIECES: usize = MAX_SCROLLED_PIECES;

#[cfg(test)]
thread_local! {
    /// Frames that moved pixels.
    static MOVES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// One view scrolled since the last frame, and the damage of the frame
/// besides the scrolling itself.
#[derive(Debug)]
pub(crate) struct ScrollMove {
    pub(crate) view: WidgetId,
    /// The offset the last frame was arranged at.
    pub(crate) from: f32,
    /// Content that moved with the view is left out. In the coordinates of
    /// this frame once the view is arranged.
    pub(crate) damage: Vec<Rect>,
    /// How far the content moved, once the view is arranged.
    pub(crate) by: Option<(i32, i32)>,
    /// Set for a leaf that scrolled what it draws, not for a scroll view.
    pub(crate) content: Option<Moved>,
    /// Something else happened: draw the whole view.
    pub(crate) spoiled: bool,
}

fn moved(rect: PxRect, (dx, dy): (i32, i32)) -> PxRect {
    PxRect {
        x: rect.x.saturating_add(dx),
        y: rect.y.saturating_add(dy),
        ..rect
    }
}

fn area_of(rect: PxRect) -> u64 {
    u64::from(rect.width) * u64::from(rect.height)
}

/// Adds the parts of `rect` not in `pieces` yet.
fn add(pieces: &mut Vec<PxRect>, rect: PxRect) {
    let mut parts = vec![rect];
    for &piece in pieces.iter() {
        if parts.iter().any(|part| part.intersect(piece).is_some()) {
            parts = parts.iter().flat_map(|part| part.around(piece)).collect();
        }
        parts.retain(|&part| area_of(part) > 0);
    }
    pieces.extend(parts);
}

/// The way to draw the frame after `scroll`, unless drawing all its damage
/// is as good or the only exact way.
pub(crate) fn plan<Msg>(
    tree: &Tree<Msg>,
    scroll: ScrollMove,
    theme: &Theme,
    scale: Scale,
    bounds: PxRect,
) -> Option<ScrolledPixels> {
    let by = scroll.by.filter(|_| !scroll.spoiled)?;
    let view = tree.index_of(scroll.view)?;
    let node = tree.node(view)?;
    // What moves in the view, whether that lies on one flat colour, and the
    // view's thumb.
    let (content, flat, thumb) = match (&node.kind, &scroll.content) {
        (NodeKind::Container(ContainerKind::Scroll(props)), None) => (
            None,
            node.surface == WidgetGlass::None,
            Some(thumb_strip(scale, node.cached_rect, props.axis)),
        ),
        (NodeKind::Leaf(_), Some(content)) => (Some(content), is_flat(node.surface), None),
        _ => return None,
    };
    let mut holders = Vec::new();
    let mut cursor = node.parent;
    while let Some(index) = cursor {
        holders.push(index);
        cursor = tree.node(index)?.parent;
    }
    let mut scan = Scan {
        tree,
        scale,
        view,
        view_px: scale.to_physical_rect(node.cached_rect).intersect(bounds)?,
        holders,
        uniform: true,
        still: Vec::new(),
        area: None,
    };
    // Nothing outside the view matters.
    scan.visit(tree.root?, scan.view_px, theme);
    let mut area = scan.area.filter(|_| scan.uniform)?;
    if let Some(content) = content {
        area = area.intersect(content.area)?;
    }
    if !flat
        || by.0.unsigned_abs() >= area.width
        || by.1.unsigned_abs() >= area.height
        || !moves_as_one(tree, view)
    {
        return None;
    }
    let mut still = scan.still;
    still.extend(thumb);

    let mut damage = Vec::new();
    for rect in area.around(moved(area, by)) {
        add(&mut damage, rect);
    }
    for rect in still.iter().filter_map(|rect| rect.intersect(area)) {
        // Its pixels moved along with the content.
        for rect in [Some(rect), moved(rect, by).intersect(area)] {
            rect.into_iter().for_each(|rect| add(&mut damage, rect));
        }
    }
    let own = content.map_or(&[][..], |content| &content.changed);
    for rect in own.iter().filter_map(|rect| rect.intersect(bounds)) {
        add(&mut damage, rect);
        if damage.len() > MAX_PIECES {
            return None;
        }
    }
    for rect in &scroll.damage {
        let rect = scale.to_physical_rect(*rect);
        rect.intersect(bounds)
            .into_iter()
            .for_each(|rect| add(&mut damage, rect));
        if content.is_some() {
            // Arranging a scroll view adds these.
            rect.intersect(area)
                .and_then(|rect| moved(rect, by).intersect(area))
                .into_iter()
                .for_each(|rect| add(&mut damage, rect));
        }
        if damage.len() > MAX_PIECES {
            return None;
        }
    }
    damage.retain(|&rect| area_of(rect) > 0);
    let drawn: u64 = damage
        .iter()
        .filter_map(|rect| rect.intersect(area))
        .map(area_of)
        .sum();
    if damage.len() > MAX_PIECES || drawn * 4 >= area_of(area) * 3 {
        return None;
    }
    #[cfg(test)]
    MOVES.set(MOVES.get() + 1);
    Some(ScrolledPixels {
        area,
        by,
        changed: damage,
        packed: None,
    })
}

/// Whether a surface that fills its node draws one colour.
fn is_flat(surface: WidgetGlass) -> bool {
    matches!(
        surface,
        WidgetGlass::None
            | WidgetGlass::Page
            | WidgetGlass::Sidebar
            | WidgetGlass::Read
            | WidgetGlass::Onyx
    )
}

/// Where the thumb of a scroll view at `rect` is drawn.
fn thumb_strip(scale: Scale, rect: Rect, axis: Axis) -> PxRect {
    let bar = scale.to_physical_ceil_u32(SCROLLBAR_HIT_WIDTH) + 1;
    let rect = scale.to_physical_rect(rect);
    match axis {
        Axis::Vertical => PxRect {
            x: rect.x + rect.width as i32 - bar as i32,
            width: bar,
            ..rect
        },
        Axis::Horizontal => PxRect {
            y: rect.y + rect.height as i32 - bar as i32,
            height: bar,
            ..rect
        },
    }
}

/// Whether everything in the view looks the same wherever it is.
fn moves_as_one<Msg>(tree: &Tree<Msg>, index: usize) -> bool {
    tree.node(index).is_some_and(|node| {
        node.surface != WidgetGlass::LocalGlass
            && node.children.iter().all(|&child| moves_as_one(tree, child))
    })
}

/// Walks what is drawn, in its order, like `layout::paint_node`.
struct Scan<'a, Msg> {
    tree: &'a Tree<Msg>,
    scale: Scale,
    view: usize,
    view_px: PxRect,
    /// The nodes the view is in.
    holders: Vec<usize>,
    /// Whether the view lies on one flat colour, but for what is in `still`.
    uniform: bool,
    /// What does not move with the view.
    still: Vec<PxRect>,
    area: Option<PxRect>,
}

impl<Msg> Scan<'_, Msg> {
    fn visit(&mut self, index: usize, clip: PxRect, theme: &Theme) {
        let Some(node) = self.tree.node(index) else {
            return;
        };
        let bounds = node.draw_bounds();
        if node.cached_rect.is_empty() || bounds.is_empty() {
            return;
        }
        let Some(shown) = self.scale.to_physical_rect(bounds).intersect(clip) else {
            return;
        };
        let rect = self.scale.to_physical_rect(node.cached_rect);
        if index == self.view {
            self.area = rect.intersect(clip);
            return;
        }
        let local;
        let theme = match node.theme_side {
            Some(side) if side != theme.side() => {
                local = theme.with_side(side);
                &local
            }
            _ => theme,
        };
        let holds = self.holders.contains(&index);
        if holds {
            self.holder(index, rect, theme);
        } else if node.paints() {
            self.still.push(shown);
        }
        let child_clip = match &node.kind {
            NodeKind::Container(ContainerKind::Scroll(_)) => rect.intersect(clip),
            NodeKind::Container(ContainerKind::Box(_)) if node.paints() => rect.intersect(clip),
            _ => Some(clip),
        };
        if let Some(clip) = child_clip {
            for &child in &node.children {
                self.visit(child, clip, theme);
            }
        }
        if holds && let NodeKind::Container(ContainerKind::Scroll(props)) = &node.kind {
            // Its thumb is drawn over the view.
            self.still
                .push(thumb_strip(self.scale, node.cached_rect, props.axis));
        }
    }

    /// What a node draws behind the view.
    fn holder(&mut self, index: usize, rect: PxRect, theme: &Theme) {
        let Some(node) = self.tree.node(index) else {
            return;
        };
        let covers = rect.intersect(self.view_px) == Some(self.view_px);
        // Whether it draws one colour, and lines along the edges.
        let (flat, lined) = match node.surface {
            WidgetGlass::None => (true, false),
            surface if is_flat(surface) => (covers, false),
            WidgetGlass::WindowFrame | WidgetGlass::Panel => (covers, true),
            _ => (false, true),
        };
        self.uniform &= flat;
        let plain = PanelBoxProps::default();
        let props = match &node.kind {
            NodeKind::Container(ContainerKind::Box(props)) => props,
            _ => &plain,
        };
        if let Some(background) = props.background {
            if !covers {
                self.uniform = false;
            } else if theme.color(background) >> 24 == 255 {
                // Nothing before it shows, except at its corners.
                self.uniform = true;
                self.still.clear();
            }
        }
        // Drawn over the background, or over the view.
        if props.press.is_some() || props.shimmer.is_some() {
            self.uniform = false;
        }
        if node.paints() {
            self.corners(rect, props.radii);
        }
        if lined || props.border.is_some() {
            let line = self.scale.to_physical_ceil_u32(1.0) + 1;
            let hole = PxRect {
                x: rect.x + line as i32,
                y: rect.y + line as i32,
                width: rect.width.saturating_sub(line * 2),
                height: rect.height.saturating_sub(line * 2),
            };
            self.still.extend(rect.around(hole));
        }
    }

    fn corners(&mut self, rect: PxRect, radii: Radii) {
        let size = self.scale.to_physical_ceil_u32(radii.max_radius());
        if size == 0 {
            return;
        }
        let size = size + 1;
        let (width, height) = (size.min(rect.width), size.min(rect.height));
        let (right, bottom) = (
            rect.x + (rect.width - width) as i32,
            rect.y + (rect.height - height) as i32,
        );
        for (x, y) in [
            (rect.x, rect.y),
            (right, rect.y),
            (rect.x, bottom),
            (right, bottom),
        ] {
            self.still.push(PxRect {
                x,
                y,
                width,
                height,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geom::{Insets, Point};
    use crate::icon::IconName;
    use crate::layout::{Align, Column, Grid, PanelBox, PressStyle, Row, Scroll, Stack};
    use crate::theme::{ColorToken, Tokens};
    use crate::tree::Node;
    use crate::widgets::{Button, Icon, Label};
    use crate::{HeadlessSurface, PointerButton};
    use std::time::Duration;

    struct Random(u64);

    impl Random {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }

        fn one_in(&mut self, n: u64) -> bool {
            self.below(n) == 0
        }
    }

    #[derive(Clone, Debug)]
    struct Item {
        id: u64,
        kind: u64,
        height: f32,
        words: u64,
        selected: bool,
    }

    #[derive(Debug)]
    struct Scene {
        items: Vec<Item>,
        grid: bool,
        horizontal: bool,
        surround: u64,
        inside: u64,
        padding: f32,
        /// Where something floats over the view.
        overlay: Option<Point>,
        overlay_glass: bool,
        header: f32,
        offset: Option<f32>,
        nested: bool,
    }

    impl Scene {
        fn item(item: &Item) -> Node<u64> {
            let label = Label::new(format!("Entry {}", item.words));
            let node = match item.kind {
                0 => Node::label(label),
                1 => Node::button(Button::new(format!("Open {}", item.words))),
                2 | 3 => Node::panel_box(
                    PanelBox::new(Node::row(vec![
                        Node::icon(Icon::new(IconName::Folder)),
                        Node::label(label),
                    ]))
                    .pressable(if item.kind == 2 {
                        PressStyle::Selection
                    } else {
                        PressStyle::Hover
                    })
                    .selected(item.selected)
                    .with_radii(Radii::uniform(7.0)),
                ),
                4 => Node::panel_box(
                    PanelBox::new(Node::label(label))
                        .with_background(ColorToken::Field)
                        .with_border(ColorToken::Edge)
                        .with_radii(Radii::uniform(9.5)),
                ),
                5 => Node::panel_box(
                    PanelBox::new(Node::label(label)).with_radii(Radii::uniform(12.0)),
                )
                .glass(if item.selected {
                    WidgetGlass::Glass { floating: true }
                } else {
                    WidgetGlass::Panel
                }),
                _ => Node::scroll(Scroll::horizontal(Node::row(vec![
                    Node::label(label).width_px(170.0),
                    Node::label(Label::new("far right")),
                ]))),
            };
            node.key(item.id + 100).height_px(item.height)
        }

        fn view(&self) -> Node<u64> {
            let items = self.items.iter().map(Self::item).collect();
            let content = if self.grid {
                Node::grid(Grid::fixed(2, items).with_gap(5.5))
            } else if self.horizontal {
                Row::new(items).with_gap(3.0).node()
            } else {
                Column::new(items)
                    .with_gap(3.0)
                    .with_align(Align::Stretch)
                    .node()
            };
            let content = match self.inside {
                0 => Node::panel_box(
                    PanelBox::new(content)
                        .with_background(ColorToken::Window2)
                        .with_radii(Radii::uniform(8.0)),
                ),
                _ => content,
            };
            let mut scroll = if self.horizontal {
                Scroll::horizontal(content)
            } else {
                Scroll::vertical(content)
            }
            .with_padding(Insets::all(self.padding));
            if let Some(offset) = self.offset {
                scroll = scroll.with_offset(offset);
            }
            let mut view = Node::scroll(scroll).key(1u64).grow(1.0).fill_width();
            if self.nested {
                view = Node::scroll(Scroll::vertical(view.height_px(150.0))).grow(1.0);
            }
            let panel = PanelBox::new(view).with_radii(Radii::uniform(11.0));
            let around = match self.surround {
                0 => Node::panel_box(panel.with_background(ColorToken::Window)),
                1 => Node::panel_box(
                    panel
                        .with_background(ColorToken::WindowPage)
                        .with_border(ColorToken::Edge),
                ),
                2 => Node::panel_box(panel).glass(WidgetGlass::Page),
                3 => Node::panel_box(panel).glass(WidgetGlass::Panel),
                4 => Node::panel_box(panel).glass(WidgetGlass::WindowFrame),
                5 => Node::panel_box(panel).glass(WidgetGlass::Glass { floating: false }),
                6 => Node::panel_box(panel.pressable(PressStyle::Hover)),
                7 => Node::column(vec![Node::panel_box(panel).grow(1.0).fill_width()])
                    .glass(WidgetGlass::Page),
                _ => Node::panel_box(panel),
            };
            let page = Column::new(vec![
                Node::label(Label::new("Header")).height_px(self.header),
                around.grow(1.0).fill_width(),
            ])
            .with_align(Align::Stretch)
            .node();
            let mut layers = vec![page.fill_width().fill_height()];
            if let Some(at) = self.overlay {
                let float = PanelBox::new(Node::label(Label::new("Floating")))
                    .with_background(ColorToken::GlassStrong)
                    .with_radii(Radii::uniform(6.0))
                    .with_padding(Insets::all(4.0));
                layers.push(
                    Node::panel_box(float)
                        .glass(if self.overlay_glass {
                            WidgetGlass::Glass { floating: true }
                        } else {
                            WidgetGlass::None
                        })
                        .stack_position(at)
                        .key(2u64),
                );
            }
            Node::stack(Stack::new(layers))
        }

        fn change(&mut self, random: &mut Random, next: &mut u64) {
            let at = random.below(self.items.len() as u64) as usize;
            match random.below(9) {
                0 => self.items[at].words += 1,
                1 => self.items[at].selected ^= true,
                2 if self.items.len() > 4 => drop(self.items.remove(at)),
                3 => {
                    let mut item = self.items[at].clone();
                    *next += 1;
                    item.id = *next;
                    self.items.insert(at, item);
                }
                4 => self.items[at].height = 26.0 + random.below(90) as f32 / 2.0,
                5 => {
                    let other = random.below(self.items.len() as u64) as usize;
                    self.items.swap(at, other);
                }
                6 => {
                    self.overlay = (!random.one_in(3)).then(|| {
                        Point::new(random.below(200) as f32, random.below(150) as f32 + 0.5)
                    });
                }
                7 => self.header = 22.0 + random.below(12) as f32,
                _ => self.surround = random.below(9),
            }
        }
    }

    #[test]
    fn hover_follows_what_scrolls_under_the_pointer() {
        let Ok(font) = crystal_renderer::SoftwareFont::open_default() else {
            return;
        };
        let mut surface: HeadlessSurface<u64> = HeadlessSurface::new(100, 90, Scale::ONE, font);
        let rows = (0..9u64)
            .map(|id| Node::button(Button::new("Row")).key(id + 1).height_px(30.0))
            .collect();
        surface.render_node(Node::scroll(Scroll::vertical(Node::column(rows))));
        surface.pointer_move(20.0, 15.0);
        surface.scroll(Axis::Vertical, 20.0);
        surface.render_dirty();
        let hovered = |id: u64| {
            let tree = &surface.surface.tree;
            let row = tree.index_of(WidgetId::from(id)).unwrap();
            tree.node(row).unwrap().state.hovered
        };
        assert_eq!([hovered(1), hovered(3)], [false, true]);
    }

    /// Every frame must be what drawing all of it gives, and must change
    /// nothing outside its damage.
    #[test]
    fn moved_frames_match_full_ones() {
        if crystal_renderer::SoftwareFont::open_default().is_err() {
            return;
        }
        // More of them with `CRYSTAL_SHIFT_SCENES=2500 cargo test --release`.
        let scenes = std::env::var("CRYSTAL_SHIFT_SCENES")
            .ok()
            .and_then(|scenes| scenes.parse().ok())
            .unwrap_or(32);
        let threads = 4;
        let moved: u64 = std::thread::scope(|scope| {
            let run = |first: u64| {
                (first..=scenes)
                    .step_by(threads)
                    .map(check_scene)
                    .sum::<u64>()
            };
            let runs: Vec<_> = (1..=threads as u64)
                .map(|first| scope.spawn(move || run(first)))
                .collect();
            runs.into_iter().map(|run| run.join().unwrap()).sum()
        });
        assert!(moved > scenes * 8, "only {moved} frames moved pixels");
    }

    /// A text editor and a picture that scroll what they draw themselves.
    #[test]
    fn leaves_that_scroll_match_full_frames() {
        use crate::layout::Stack;
        use crate::widgets::picture::PictureView;
        use crate::widgets::{EditorPointer, TextArea};
        let Ok(font) = crystal_renderer::SoftwareFont::open_default() else {
            return;
        };
        let mut font = Some(font);
        let mut random = Random(0x51ed_270b_9f3a_77c1);
        for (seed, scale) in [120, 150, 180, 132].into_iter().enumerate() {
            let scale = Scale::from_scale_120(scale);
            let open = || crystal_renderer::SoftwareFont::open_default().unwrap();
            let font = font.take().unwrap_or_else(open);
            let mut surface: HeadlessSurface<u64> = HeadlessSurface::new(320, 260, scale, font);
            let tokens = Tokens::derive(0.2 + seed as f32 / 5.0, None, None, true);
            surface.set_tokens(tokens);
            surface.set_clear_color(Some(tokens.window));
            let words = [
                "glyph",
                "Åj()",
                "a",
                "two words",
                "",
                "scroll\tpixels",
                "ÀÇq",
            ];
            let text: String = (0..220)
                .map(|_| {
                    words[random.below(7) as usize].to_owned()
                        + ["\n", " "][random.below(2) as usize]
                })
                .collect();
            let editor = TextArea::new(text, 1 << 20);
            editor.set_line_numbers(seed % 2 == 0);
            editor.set_focus(true);
            let pixels = (0..300 * 260).map(|_| random.below(1 << 24) as u32 | 0xff00_0000);
            let image = crystal_renderer::ArgbImage {
                width: 300,
                height: 260,
                pixels: pixels.collect(),
            };
            let upright = crystal_renderer::Orientation::UPRIGHT;
            let mut picture = PictureView::new(std::sync::Arc::new(image), upright, "");
            let area = crate::geom::Size::new(320.0, 130.0);
            picture.zoom_to(1.7, None, area, scale);
            let (mut moves, mut header) = (0, 20.0);
            for step in 0..120 {
                for _ in 0..=random.below(2) {
                    match random.below(12) {
                        0..=5 => {
                            let rows = random.below(9) as i32 - 4;
                            editor.pointer(EditorPointer::Scroll(rows), false);
                        }
                        6 => {
                            let at = random.below(900) as usize;
                            editor.set_selection(at, at + random.below(60) as usize);
                        }
                        7 => drop(
                            editor
                                .insert_text(["x", "\n", "long words "][random.below(3) as usize]),
                        ),
                        8 => header = 20.0 + random.below(3) as f32,
                        _ => {
                            let mut by = || random.below(60) as f32 - 30.0;
                            picture.pan(by(), by(), area, scale);
                        }
                    }
                }
                let view = || {
                    let bar = Node::panel_box(
                        PanelBox::new(Node::label(Label::new("Over")))
                            .with_background(ColorToken::GlassStrong),
                    );
                    let editor = editor.scrolling_node(|_| 0, |_| 0, 0, 0, |_| 0);
                    Column::new(vec![
                        Node::label(Label::new("Header")).height_px(header),
                        picture.node(scale).height_px(130.0).fill_width(),
                        Node::stack(Stack::new(vec![
                            editor,
                            bar.stack_position(Point::new(90.0, 40.5)).key(9u64),
                        ]))
                        .grow(1.0)
                        .fill_width(),
                    ])
                    .with_align(Align::Stretch)
                    .node()
                    .glass(WidgetGlass::Page)
                };
                surface.surface.reconcile(view());
                let before = surface.pixels().to_vec();
                let frame = surface.render_dirty();
                moves += u32::from(frame.scrolled.is_some());
                let after = surface.pixels().to_vec();
                let width = surface.size_px().0 as usize;
                for (index, (old, new)) in before.iter().zip(&after).enumerate() {
                    let pixel = PxRect {
                        x: (index % width) as i32,
                        y: (index / width) as i32,
                        width: 1,
                        height: 1,
                    };
                    assert!(
                        old == new || frame.damage.iter().any(|r| r.intersect(pixel).is_some()),
                        "seed {seed} step {step}: {pixel:?} changed outside the damage"
                    );
                }
                let full = surface.surface.full_rect_px();
                surface.surface.damage.push(full);
                surface.render_dirty();
                let near = |(a, b): (u8, u8)| a.abs_diff(b) <= 2;
                let wrong: Vec<_> = (0..after.len())
                    .filter(|&index| {
                        let full = surface.pixels()[index].to_le_bytes();
                        !after[index].to_le_bytes().into_iter().zip(full).all(near)
                    })
                    .map(|index| (index % width, index / width))
                    .collect();
                assert!(
                    wrong.is_empty(),
                    "seed {seed} step {step} moved {:?}: {} wrong, first {:?} last {:?}",
                    frame.scrolled,
                    wrong.len(),
                    wrong.first(),
                    wrong.last(),
                );
            }
            assert!(moves > 30, "only {moves} frames moved pixels");
        }
    }

    /// Returns how many frames moved pixels.
    fn check_scene(seed: u64) -> u64 {
        let Ok(font) = crystal_renderer::SoftwareFont::open_default() else {
            unreachable!("the caller opened it");
        };
        let mut moved = 0;
        let mut random = Random(0x9e37_79b9_7f4a_7c15_u64.wrapping_mul(seed));
        let mut next = 40;
        let scale = [120, 120, 150, 180, 132, 240][random.below(6) as usize];
        let scale = Scale::from_scale_120(scale);
        let mut surface: HeadlessSurface<u64> = HeadlessSurface::new(260, 210, scale, font);
        let tokens = Tokens::derive(random.below(100) as f32 / 100.0, None, None, true);
        surface.set_tokens(tokens);
        if random.one_in(2) {
            surface.set_clear_color(Some(tokens.window));
        }
        let horizontal = random.one_in(5);
        let mut scene = Scene {
            items: (0..12 + random.below(16))
                .map(|id| Item {
                    id,
                    kind: random.below(7),
                    height: 26.0 + random.below(70) as f32 / 2.0,
                    words: random.below(100),
                    selected: random.one_in(4),
                })
                .collect(),
            grid: !horizontal && random.one_in(3),
            horizontal,
            surround: random.below(9),
            inside: random.below(3),
            padding: random.below(3) as f32 * 4.5,
            overlay: random.one_in(3).then_some(Point::new(60.0, 80.5)),
            overlay_glass: random.one_in(2),
            header: 22.0,
            offset: random.one_in(3).then_some(0.0),
            nested: random.one_in(6),
        };
        surface.render_node(scene.view());
        for step in 0..60 {
            let mut told = Vec::new();
            for _ in 0..=random.below(2) {
                match random.below(12) {
                    0..=6 => {
                        let axis = if horizontal {
                            Axis::Horizontal
                        } else {
                            Axis::Vertical
                        };
                        let by = random.below(140) as f32 / 1.7 - 34.0;
                        surface.pointer_move(130.0, 120.0);
                        surface.scroll(axis, by);
                        told.push(format!("scroll {by}"));
                    }
                    7 | 8 => {
                        let (x, y) = (random.below(260) as f32, random.below(210) as f32);
                        surface.pointer_move(x, y);
                        told.push(format!("point {x} {y}"));
                    }
                    9 => {
                        let pressed = random.one_in(2);
                        surface.pointer_button(PointerButton::Left, pressed);
                        told.push(format!("press {pressed}"));
                    }
                    10 => {
                        surface.advance(Duration::from_millis(random.below(900)));
                        told.push("wait".to_owned());
                    }
                    _ => {
                        scene.change(&mut random, &mut next);
                        if scene.offset.is_some() {
                            let index = surface.surface.tree.index_of(WidgetId::from(1u64));
                            scene.offset = index
                                .and_then(|index| surface.surface.tree.node(index))
                                .map(|node| node.state.scroll_offset);
                        }
                        surface.surface.reconcile(scene.view());
                        told.push("change".to_owned());
                    }
                }
            }
            let before = surface.pixels().to_vec();
            let moves = MOVES.get();
            let frame = surface.render_dirty();
            moved += MOVES.get() - moves;
            let after = surface.pixels().to_vec();
            let width = surface.size_px().0 as usize;
            let place = |index: usize| (index % width, index / width);
            let outside = (0..after.len()).find(|&index| {
                let (x, y) = place(index);
                let pixel = PxRect {
                    x: x as i32,
                    y: y as i32,
                    width: 1,
                    height: 1,
                };
                before[index] != after[index]
                    && !frame.damage.iter().any(|r| r.intersect(pixel).is_some())
            });
            let full = surface.surface.full_rect_px();
            surface.surface.damage.push(full);
            surface.render_dirty();
            let wrong: Vec<_> = (0..after.len())
                .filter(|&index| {
                    // An edge on a fraction of a pixel may round the
                    // other way where it is drawn at.
                    let full = surface.pixels()[index].to_le_bytes();
                    let near = |(a, b): (u8, u8)| a.abs_diff(b) <= 2;
                    !after[index].to_le_bytes().into_iter().zip(full).all(near)
                })
                .map(place)
                .collect();
            assert!(
                wrong.is_empty() && outside.is_none(),
                "seed {seed} step {step} {told:?} moved {}: {} wrong, x {:?}..{:?} \
                     y {:?}..{:?}, undamaged {:?}, scale {scale:?} {scene:?}",
                MOVES.get() - moves,
                wrong.len(),
                wrong.iter().map(|p| p.0).min(),
                wrong.iter().map(|p| p.0).max(),
                wrong.iter().map(|p| p.1).min(),
                wrong.iter().map(|p| p.1).max(),
                outside.map(place),
            );
        }
        moved
    }
}
