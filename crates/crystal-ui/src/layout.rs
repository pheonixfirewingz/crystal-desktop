//! Two-pass retained layout (`measure` + `arrange` with caches) and clipped
//! damage painting for `Row`, `Column`, `Grid`, `Stack`, `Scroll`, and `PanelBox`.

use crate::event::Breakpoint;
use crate::geom::{Constraints, Insets, Point, Radii, Rect, Scale, Size};
use crate::icon::IconCache;
use crate::text::TextEngine;
use crate::theme::{ColorToken, Theme, WidgetGlass, with_alpha_factor};
use crate::tree::{CachedMeasure, DirtyFlags, Node, NodeKind, Tree};
use crystal_renderer::{Canvas, CornerRadii, GlassElevation, InnerStroke};
use std::time::Instant;

/// Sizing rule along one axis.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Dimension {
    #[default]
    Auto,
    Px(f32),
    Fill,
}

/// Cross-axis alignment inside containers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
    Stretch,
}

/// Main-axis item distribution inside `Row` and `Column`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
    SpaceAround,
    SpaceEvenly,
}

/// Layout axis for `Scroll` and `Divider`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Axis {
    Horizontal,
    #[default]
    Vertical,
}

/// Grid column layout mode (`plan/framework.md`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GridColumns {
    /// Fixed column count.
    Fixed(usize),
    /// CSS-style `repeat(auto-fill, minmax(min_width, 1fr))`.
    AutoFill { min_width: f32 },
}

/// Common box-model constraints applied to any widget or container node.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayoutStyle {
    pub width: Dimension,
    pub height: Dimension,
    pub min_width: f32,
    pub min_height: f32,
    pub max_width: Option<f32>,
    pub max_height: Option<f32>,
    pub padding: Insets,
    pub grow: f32,
    pub align_self: Option<Align>,
    pub stack_position: Option<Point>,
}

impl LayoutStyle {
    fn refine_constraints(&self, outer: Constraints) -> Constraints {
        let mut min_w = outer.min.width.max(self.min_width);
        let mut min_h = outer.min.height.max(self.min_height);
        let mut max_w = match self.max_width {
            Some(mw) => outer.max.width.min(mw),
            None => outer.max.width,
        };
        let mut max_h = match self.max_height {
            Some(mh) => outer.max.height.min(mh),
            None => outer.max.height,
        };
        match self.width {
            Dimension::Px(px) => {
                let p = px.clamp(min_w, max_w.max(min_w));
                min_w = p;
                max_w = p;
            }
            Dimension::Fill => {
                if max_w.is_finite() {
                    min_w = max_w;
                }
            }
            Dimension::Auto => {}
        }
        match self.height {
            Dimension::Px(px) => {
                let p = px.clamp(min_h, max_h.max(min_h));
                min_h = p;
                max_h = p;
            }
            Dimension::Fill => {
                if max_h.is_finite() {
                    min_h = max_h;
                }
            }
            Dimension::Auto => {}
        }
        Constraints::new(
            Size::new(min_w, min_h),
            Size::new(max_w.max(min_w), max_h.max(min_h)),
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RowProps {
    pub gap: f32,
    pub padding: Insets,
    pub align: Align,
    pub justify: Justify,
}

#[derive(Clone, Debug)]
pub struct Row<Msg> {
    pub props: RowProps,
    pub children: Vec<Node<Msg>>,
}

impl<Msg> Row<Msg> {
    pub fn new(children: Vec<Node<Msg>>) -> Self {
        Self {
            props: RowProps::default(),
            children,
        }
    }

    /// The configured row as a node. A row with default props is
    /// `Node::row(children)`.
    pub fn node(self) -> Node<Msg> {
        Node::container(ContainerKind::Row(self.props), self.children)
    }

    pub fn with_gap(mut self, gap: f32) -> Self {
        self.props.gap = gap.max(0.0);
        self
    }

    pub fn with_padding(mut self, padding: Insets) -> Self {
        self.props.padding = padding;
        self
    }

    pub fn with_align(mut self, align: Align) -> Self {
        self.props.align = align;
        self
    }

    pub fn with_justify(mut self, justify: Justify) -> Self {
        self.props.justify = justify;
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ColumnProps {
    pub gap: f32,
    pub padding: Insets,
    pub align: Align,
    pub justify: Justify,
}

#[derive(Clone, Debug)]
pub struct Column<Msg> {
    pub props: ColumnProps,
    pub children: Vec<Node<Msg>>,
}

impl<Msg> Column<Msg> {
    pub fn new(children: Vec<Node<Msg>>) -> Self {
        Self {
            props: ColumnProps::default(),
            children,
        }
    }

    /// The configured column as a node. A column with default props is
    /// `Node::column(children)`.
    pub fn node(self) -> Node<Msg> {
        Node::container(ContainerKind::Column(self.props), self.children)
    }

    pub fn with_gap(mut self, gap: f32) -> Self {
        self.props.gap = gap.max(0.0);
        self
    }

    pub fn with_padding(mut self, padding: Insets) -> Self {
        self.props.padding = padding;
        self
    }

    pub fn with_align(mut self, align: Align) -> Self {
        self.props.align = align;
        self
    }

    pub fn with_justify(mut self, justify: Justify) -> Self {
        self.props.justify = justify;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridProps {
    pub columns: GridColumns,
    pub col_gap: f32,
    pub row_gap: f32,
    pub padding: Insets,
    pub align: Align,
}

impl Default for GridProps {
    fn default() -> Self {
        Self {
            columns: GridColumns::Fixed(2),
            col_gap: 0.0,
            row_gap: 0.0,
            padding: Insets::ZERO,
            align: Align::Stretch,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Grid<Msg> {
    pub props: GridProps,
    pub children: Vec<Node<Msg>>,
}

impl<Msg> Grid<Msg> {
    pub fn fixed(columns: usize, children: Vec<Node<Msg>>) -> Self {
        Self {
            props: GridProps {
                columns: GridColumns::Fixed(columns.max(1)),
                ..GridProps::default()
            },
            children,
        }
    }

    pub fn auto_fill(min_width: f32, children: Vec<Node<Msg>>) -> Self {
        Self {
            props: GridProps {
                columns: GridColumns::AutoFill {
                    min_width: min_width.max(1.0),
                },
                ..GridProps::default()
            },
            children,
        }
    }

    pub fn with_gap(mut self, gap: f32) -> Self {
        let g = gap.max(0.0);
        self.props.col_gap = g;
        self.props.row_gap = g;
        self
    }

    pub fn with_padding(mut self, padding: Insets) -> Self {
        self.props.padding = padding;
        self
    }

    pub fn with_align(mut self, align: Align) -> Self {
        self.props.align = align;
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StackProps {
    pub padding: Insets,
    pub align_x: Align,
    pub align_y: Align,
}

#[derive(Clone, Debug)]
pub struct Stack<Msg> {
    pub props: StackProps,
    pub children: Vec<Node<Msg>>,
}

impl<Msg> Stack<Msg> {
    pub fn new(children: Vec<Node<Msg>>) -> Self {
        Self {
            props: StackProps::default(),
            children,
        }
    }

    pub fn with_padding(mut self, padding: Insets) -> Self {
        self.props.padding = padding;
        self
    }

    pub fn with_align(mut self, align_x: Align, align_y: Align) -> Self {
        self.props.align_x = align_x;
        self.props.align_y = align_y;
        self
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ScrollProps {
    pub axis: Axis,
    pub padding: Insets,
    pub reveal: Option<(f32, f32)>,
    pub offset: Option<f32>,
}

#[derive(Clone, Debug)]
pub struct Scroll<Msg> {
    pub props: ScrollProps,
    pub child: Node<Msg>,
}

impl<Msg> Scroll<Msg> {
    pub fn vertical(child: Node<Msg>) -> Self {
        Self {
            props: ScrollProps {
                axis: Axis::Vertical,
                padding: Insets::ZERO,
                reveal: None,
                offset: None,
            },
            child,
        }
    }

    pub fn horizontal(child: Node<Msg>) -> Self {
        Self {
            props: ScrollProps {
                axis: Axis::Horizontal,
                padding: Insets::ZERO,
                reveal: None,
                offset: None,
            },
            child,
        }
    }

    pub fn with_padding(mut self, padding: Insets) -> Self {
        self.props.padding = padding;
        self
    }

    /// Sets the offset for scroll views which only build the visible rows.
    pub fn with_offset(mut self, offset: f32) -> Self {
        self.props.offset = Some(offset);
        self
    }

    /// Scrolls just enough to show a new range along the scroll axis.
    /// Repeating the same range leaves subsequent user scrolling alone.
    pub fn with_reveal(mut self, range: Option<(f32, f32)>) -> Self {
        self.props.reveal = range;
        self
    }
}

/// How a pressable [`PanelBox`] paints its interaction states (the web
/// demo's `.tb-btn`, `.row-btn`, `.qtile`, `.ws`, …).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PressStyle {
    /// Transparent; `hover` on hover, `press` when pressed or selected.
    Ghost,
    /// Transparent; `hover` on hover or when selected, `press` when pressed.
    Hover,
    /// Collection selection with a faint accent fill and one-pixel ring.
    Selection,
    /// A `hover`-filled field with an `edge` ring; selected adds a 2px
    /// `accent` ring over a faint accent fill.
    Field,
    /// Solid `accent` (the active workspace); hover and press shade it.
    Accent,
    /// Floating glass pill (`Tabs` pill style): glass tint + rim/edge, or a
    /// 1px `accent` ring when selected.
    GlassPill,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PanelBoxProps {
    pub background: Option<ColorToken>,
    pub border: Option<ColorToken>,
    pub radii: Radii,
    pub padding: Insets,
    pub glass: WidgetGlass,
    /// Optional opening glass refraction shimmer progress (`0.0..=1.0`).
    pub shimmer: Option<f32>,
    /// Paints hover, press, and selection states (see [`PressStyle`]).
    pub press: Option<PressStyle>,
    pub selected: bool,
}

#[derive(Clone, Debug)]
pub struct PanelBox<Msg> {
    pub props: PanelBoxProps,
    pub child: Node<Msg>,
}

impl<Msg> PanelBox<Msg> {
    pub fn new(child: Node<Msg>) -> Self {
        Self {
            props: PanelBoxProps {
                background: None,
                border: None,
                radii: Radii::ZERO,
                padding: Insets::ZERO,
                glass: WidgetGlass::None,
                shimmer: None,
                press: None,
                selected: false,
            },
            child,
        }
    }

    /// Makes the box paint interaction states. Give the node messages with
    /// [`Node::on_click`] and friends.
    pub fn pressable(mut self, style: PressStyle) -> Self {
        self.props.press = Some(style);
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.props.selected = selected;
        self
    }

    pub fn with_background(mut self, token: ColorToken) -> Self {
        self.props.background = Some(token);
        self
    }

    pub fn with_border(mut self, token: ColorToken) -> Self {
        self.props.border = Some(token);
        self
    }

    pub fn with_radii(mut self, radii: Radii) -> Self {
        self.props.radii = radii;
        self
    }

    pub fn with_padding(mut self, padding: Insets) -> Self {
        self.props.padding = padding;
        self
    }

    pub fn with_glass(mut self, glass: WidgetGlass) -> Self {
        self.props.glass = glass;
        self
    }

    /// Sweeps a subtle glass refraction shimmer across this box while opening.
    pub fn with_shimmer(mut self, progress: Option<f32>) -> Self {
        self.props.shimmer = progress;
        self
    }
}

#[derive(Clone, Copy, Debug)]
pub enum ContainerKind {
    Row(RowProps),
    Column(ColumnProps),
    Grid(GridProps),
    Stack(StackProps),
    Scroll(ScrollProps),
    Box(PanelBoxProps),
}

impl ContainerKind {
    pub(crate) fn tag(&self) -> u64 {
        match self {
            Self::Row(_) => 1,
            Self::Column(_) => 2,
            Self::Grid(_) => 3,
            Self::Stack(_) => 4,
            Self::Scroll(_) => 5,
            Self::Box(_) => 6,
        }
    }

    pub(crate) fn diff(&self, other: &Self) -> crate::widgets::LeafDiff {
        use crate::widgets::LeafDiff;
        match (self, other) {
            (Self::Row(a), Self::Row(b)) => {
                if a == b {
                    LeafDiff::None
                } else {
                    LeafDiff::Layout
                }
            }
            (Self::Column(a), Self::Column(b)) => {
                if a == b {
                    LeafDiff::None
                } else {
                    LeafDiff::Layout
                }
            }
            (Self::Grid(a), Self::Grid(b)) => {
                if a == b {
                    LeafDiff::None
                } else {
                    LeafDiff::Layout
                }
            }
            (Self::Stack(a), Self::Stack(b)) => {
                if a == b {
                    LeafDiff::None
                } else {
                    LeafDiff::Layout
                }
            }
            (Self::Scroll(a), Self::Scroll(b)) => {
                if a == b {
                    LeafDiff::None
                } else {
                    LeafDiff::Layout
                }
            }
            (Self::Box(a), Self::Box(b)) => {
                if a.padding != b.padding {
                    LeafDiff::Layout
                } else if a.background != b.background
                    || a.border != b.border
                    || a.radii != b.radii
                    || a.glass != b.glass
                    || a.press != b.press
                    || a.selected != b.selected
                {
                    LeafDiff::PaintOnly
                } else {
                    LeafDiff::None
                }
            }
            _ => LeafDiff::Layout,
        }
    }
}

struct LayoutCx<'a> {
    scale: Scale,
    breakpoint: Breakpoint,
    text: &'a TextEngine,
    theme: &'a Theme,
    /// Whether the content of a scrolled view is being arranged.
    shifted: std::cell::Cell<bool>,
}

/// Runs cached measure + arrange passes over dirty subtrees of `tree`.
pub fn layout_tree<Msg: Clone>(
    tree: &mut Tree<Msg>,
    viewport: Size,
    scale: Scale,
    breakpoint: Breakpoint,
    text: &TextEngine,
    theme: &Theme,
) {
    let Some(root) = tree.root else {
        return;
    };
    let cx = LayoutCx {
        scale,
        breakpoint,
        text,
        theme,
        shifted: std::cell::Cell::new(false),
    };
    let constraints = Constraints::tight(viewport);
    measure_node(tree, root, constraints, &cx);
    arrange_node(
        tree,
        root,
        Rect::new(0.0, 0.0, viewport.width, viewport.height),
        &cx,
    );
}

/// The natural size of `tree`'s root at `width` (height unconstrained), for
/// surfaces that fit their content.
pub fn natural_size<Msg: Clone>(
    tree: &mut Tree<Msg>,
    width: f32,
    scale: Scale,
    breakpoint: Breakpoint,
    text: &TextEngine,
    theme: &Theme,
) -> Size {
    let Some(root) = tree.root else {
        return Size::ZERO;
    };
    let cx = LayoutCx {
        scale,
        breakpoint,
        text,
        theme,
        shifted: std::cell::Cell::new(false),
    };
    let constraints = Constraints::new(Size::new(width, 0.0), Size::new(width, f32::INFINITY));
    measure_node(tree, root, constraints, &cx)
}

fn child_at<Msg>(tree: &Tree<Msg>, parent: usize, index: usize) -> Option<usize> {
    tree.node(parent)
        .and_then(|node| node.children.get(index).copied())
}

fn measure_node<Msg: Clone>(
    tree: &mut Tree<Msg>,
    idx: usize,
    outer_constraints: Constraints,
    cx: &LayoutCx<'_>,
) -> Size {
    let text_scale_bits = cx.theme.text_scale().to_bits();
    let bold_text = cx.theme.bold_text();

    let (layout_style, container_kind, child_count) = {
        let Some(node) = tree.node(idx) else {
            return Size::ZERO;
        };
        let refined = node.layout.refine_constraints(outer_constraints);
        if !node
            .dirty
            .intersects(DirtyFlags::LAYOUT | DirtyFlags::SUBTREE_LAYOUT)
            && let Some(cached) = node.cached_measure
            && cached.constraints == refined
            && cached.scale == cx.scale
            && cached.breakpoint == cx.breakpoint
            && cached.text_scale_bits == text_scale_bits
            && cached.bold_text == bold_text
        {
            tree.measure_reuses += 1;
            return cached.size;
        }
        let container_kind = match &node.kind {
            NodeKind::Container(kind) => Some(*kind),
            NodeKind::Leaf(_) => None,
        };
        (node.layout, container_kind, node.children.len())
    };
    tree.measure_computes += 1;
    let constraints = layout_style.refine_constraints(outer_constraints);
    let node_pad = layout_style.padding;

    let size = match container_kind {
        None => {
            let Some(node) = tree.node_mut(idx) else {
                return Size::ZERO;
            };
            let NodeKind::Leaf(leaf) = &node.kind else {
                return Size::ZERO;
            };
            let inner = constraints.deflate(node_pad);
            let measured = leaf.measure(
                inner,
                cx.scale,
                cx.breakpoint,
                cx.text,
                cx.theme,
                &mut node.cached_text,
            );
            let size = constraints.constrain(Size::new(
                measured.width + node_pad.horizontal(),
                measured.height + node_pad.vertical(),
            ));
            node.cached_measure = Some(CachedMeasure {
                constraints,
                scale: cx.scale,
                breakpoint: cx.breakpoint,
                text_scale_bits,
                bold_text,
                size,
            });
            return size;
        }
        Some(ContainerKind::Row(props)) => {
            let pad = combine_insets(node_pad, props.padding);
            let inner = constraints.deflate(pad);
            let measured = measure_flex(
                tree,
                idx,
                child_count,
                Axis::Horizontal,
                props.gap,
                inner,
                cx,
            );
            constraints.constrain(Size::new(
                measured.width + pad.horizontal(),
                measured.height + pad.vertical(),
            ))
        }
        Some(ContainerKind::Column(props)) => {
            let pad = combine_insets(node_pad, props.padding);
            let inner = constraints.deflate(pad);
            let measured =
                measure_flex(tree, idx, child_count, Axis::Vertical, props.gap, inner, cx);
            constraints.constrain(Size::new(
                measured.width + pad.horizontal(),
                measured.height + pad.vertical(),
            ))
        }
        Some(ContainerKind::Grid(props)) => {
            let pad = combine_insets(node_pad, props.padding);
            let inner = constraints.deflate(pad);
            let measured = measure_grid(tree, idx, child_count, props, inner, cx);
            constraints.constrain(Size::new(
                measured.width + pad.horizontal(),
                measured.height + pad.vertical(),
            ))
        }
        Some(ContainerKind::Stack(props)) => {
            let pad = combine_insets(node_pad, props.padding);
            let inner = constraints.deflate(pad);
            let child_c = Constraints::loose(inner.max);
            let mut max_w = 0.0f32;
            let mut max_h = 0.0f32;
            for i in 0..child_count {
                let Some(child) = child_at(tree, idx, i) else {
                    break;
                };
                let s = measure_node(tree, child, child_c, cx);
                max_w = max_w.max(s.width);
                max_h = max_h.max(s.height);
            }
            constraints.constrain(Size::new(max_w + pad.horizontal(), max_h + pad.vertical()))
        }
        Some(ContainerKind::Scroll(props)) => {
            let pad = combine_insets(node_pad, props.padding);
            let inner = constraints.deflate(pad);
            let child_c = match props.axis {
                Axis::Vertical => Constraints::new(
                    Size::new(inner.min.width, 0.0),
                    Size::new(inner.max.width, f32::INFINITY),
                ),
                Axis::Horizontal => Constraints::new(
                    Size::new(0.0, inner.min.height),
                    Size::new(f32::INFINITY, inner.max.height),
                ),
            };
            let mut content_size = Size::ZERO;
            if let Some(child) = child_at(tree, idx, 0) {
                content_size = measure_node(tree, child, child_c, cx);
            }
            let desired = Size::new(
                content_size.width + pad.horizontal(),
                content_size.height + pad.vertical(),
            );
            constraints.constrain(desired)
        }
        Some(ContainerKind::Box(props)) => {
            let pad = combine_insets(node_pad, props.padding);
            let inner = constraints.deflate(pad);
            let mut child_size = Size::ZERO;
            if let Some(child) = child_at(tree, idx, 0) {
                child_size = measure_node(tree, child, inner, cx);
            }
            constraints.constrain(Size::new(
                child_size.width + pad.horizontal(),
                child_size.height + pad.vertical(),
            ))
        }
    };

    if let Some(node) = tree.node_mut(idx) {
        node.cached_measure = Some(CachedMeasure {
            constraints,
            scale: cx.scale,
            breakpoint: cx.breakpoint,
            text_scale_bits,
            bold_text,
            size,
        });
    }
    size
}

fn measure_flex<Msg: Clone>(
    tree: &mut Tree<Msg>,
    parent: usize,
    child_count: usize,
    axis: Axis,
    gap: f32,
    inner: Constraints,
    cx: &LayoutCx<'_>,
) -> Size {
    let mut main_sum = 0.0f32;
    let mut cross_max = 0.0f32;
    let child_max = inner.max;
    let total_gap = if child_count > 1 {
        gap * (child_count - 1) as f32
    } else {
        0.0
    };
    let mut flex_total = 0.0f32;
    let mut child_sizes = vec![Size::ZERO; child_count];

    for (i, slot) in child_sizes.iter_mut().enumerate() {
        let Some(child) = child_at(tree, parent, i) else {
            break;
        };
        let grow = tree.node(child).map_or(0.0, |n| n.layout.grow);
        if grow > 0.0 {
            flex_total += grow;
        } else {
            let c = Constraints::loose(child_max);
            let s = measure_node(tree, child, c, cx);
            *slot = s;
            match axis {
                Axis::Horizontal => {
                    main_sum += s.width;
                    cross_max = cross_max.max(s.height);
                }
                Axis::Vertical => {
                    main_sum += s.height;
                    cross_max = cross_max.max(s.width);
                }
            }
        }
    }

    if flex_total > 0.0 {
        let avail_main = match axis {
            Axis::Horizontal => inner.max.width,
            Axis::Vertical => inner.max.height,
        };
        let remaining = if avail_main.is_finite() {
            (avail_main - main_sum - total_gap).max(0.0)
        } else {
            0.0
        };
        for (i, slot) in child_sizes.iter_mut().enumerate() {
            let Some(child) = child_at(tree, parent, i) else {
                break;
            };
            let grow = tree.node(child).map_or(0.0, |n| n.layout.grow);
            if grow <= 0.0 {
                continue;
            }
            let share = remaining * (grow / flex_total);
            let c = match axis {
                Axis::Horizontal => {
                    if avail_main.is_finite() {
                        Constraints::new(Size::new(share, 0.0), Size::new(share, child_max.height))
                    } else {
                        Constraints::loose(child_max)
                    }
                }
                Axis::Vertical => {
                    if avail_main.is_finite() {
                        Constraints::new(Size::new(0.0, share), Size::new(child_max.width, share))
                    } else {
                        Constraints::loose(child_max)
                    }
                }
            };
            let s = measure_node(tree, child, c, cx);
            *slot = s;
            match axis {
                Axis::Horizontal => {
                    main_sum += s.width;
                    cross_max = cross_max.max(s.height);
                }
                Axis::Vertical => {
                    main_sum += s.height;
                    cross_max = cross_max.max(s.width);
                }
            }
        }
    }

    let total_main = main_sum + total_gap;
    match axis {
        Axis::Horizontal => Size::new(total_main, cross_max),
        Axis::Vertical => Size::new(cross_max, total_main),
    }
}

fn resolve_grid_columns(columns: GridColumns, avail_width: f32, col_gap: f32) -> usize {
    match columns {
        GridColumns::Fixed(n) => n.max(1),
        GridColumns::AutoFill { min_width } => {
            if !avail_width.is_finite() || avail_width <= 0.0 {
                return 1;
            }
            let step = min_width + col_gap;
            ((avail_width + col_gap) / step).floor().max(1.0) as usize
        }
    }
}

fn measure_grid<Msg: Clone>(
    tree: &mut Tree<Msg>,
    parent: usize,
    child_count: usize,
    props: GridProps,
    inner: Constraints,
    cx: &LayoutCx<'_>,
) -> Size {
    if child_count == 0 {
        return Size::ZERO;
    }
    let cols = resolve_grid_columns(props.columns, inner.max.width, props.col_gap);
    let col_width = if inner.max.width.is_finite() {
        ((inner.max.width - props.col_gap * (cols.saturating_sub(1)) as f32) / cols as f32).max(0.0)
    } else {
        match props.columns {
            GridColumns::AutoFill { min_width } => min_width,
            GridColumns::Fixed(_) => f32::INFINITY,
        }
    };

    let mut total_h = 0.0f32;
    let mut used_cols = 0usize;
    let mut max_col_w = 0.0f32;
    let rows = child_count.div_ceil(cols);
    for r in 0..rows {
        let mut row_h = 0.0f32;
        for c in 0..cols {
            let idx = r * cols + c;
            if idx >= child_count {
                break;
            }
            let Some(child) = child_at(tree, parent, idx) else {
                break;
            };
            used_cols = used_cols.max(c + 1);
            let child_c = if col_width.is_finite() {
                Constraints::new(
                    Size::new(col_width, 0.0),
                    Size::new(col_width, inner.max.height),
                )
            } else {
                Constraints::loose(inner.max)
            };
            let s = measure_node(tree, child, child_c, cx);
            max_col_w = max_col_w.max(s.width);
            row_h = row_h.max(s.height);
        }
        total_h += row_h;
        if r + 1 < rows {
            total_h += props.row_gap;
        }
    }
    let total_w = if inner.max.width.is_finite() {
        cols as f32 * col_width + props.col_gap * (cols.saturating_sub(1)) as f32
    } else {
        used_cols as f32 * max_col_w + props.col_gap * (used_cols.saturating_sub(1)) as f32
    };
    Size::new(total_w, total_h)
}

fn arrange_node<Msg: Clone>(tree: &mut Tree<Msg>, idx: usize, rect: Rect, cx: &LayoutCx<'_>) {
    let (prev_bounds, container_kind, child_count, layout_pad) = {
        let Some(node) = tree.node(idx) else {
            return;
        };
        let dirty = node.dirty.intersects(DirtyFlags::ANY_LAYOUT);
        let rect_changed = node.cached_rect != rect;
        if !dirty && !rect_changed {
            if cx.shifted.get() && !node.paint_bounds().is_empty() {
                tree.spoil_shift();
            }
            return;
        }
        let container_kind = match &node.kind {
            NodeKind::Container(kind) => Some(*kind),
            NodeKind::Leaf(_) => None,
        };
        (
            node.paint_bounds(),
            container_kind,
            node.children.len(),
            node.layout.padding,
        )
    };

    let rect_changed = {
        let node = tree.node_mut(idx).expect("arranged node exists");
        let changed = node.cached_rect != rect;
        node.prev_rect = Some(node.cached_rect);
        node.cached_rect = rect;
        node.dirty.remove(DirtyFlags::ANY_LAYOUT);
        changed
    };
    let node = tree.node(idx).expect("arranged node exists");
    if !rect_changed {
        if cx.shifted.get() && node.paints() {
            tree.spoil_shift();
        }
    } else {
        let (new_bounds, paints) = (node.paint_bounds(), node.paints());
        tree.push_moved(prev_bounds, new_bounds, paints, cx.shifted.get(), cx.scale);
        if let Some(node) = tree.node_mut(idx) {
            node.dirty.insert(DirtyFlags::PAINT);
        }
    }

    match container_kind {
        None => {}
        Some(ContainerKind::Row(props)) => {
            let content = rect.inset(combine_insets(layout_pad, props.padding));
            arrange_flex(
                tree,
                idx,
                child_count,
                content,
                Axis::Horizontal,
                props.gap,
                props.align,
                props.justify,
                cx,
            );
        }
        Some(ContainerKind::Column(props)) => {
            let content = rect.inset(combine_insets(layout_pad, props.padding));
            arrange_flex(
                tree,
                idx,
                child_count,
                content,
                Axis::Vertical,
                props.gap,
                props.align,
                props.justify,
                cx,
            );
        }
        Some(ContainerKind::Grid(props)) => {
            let content = rect.inset(combine_insets(layout_pad, props.padding));
            arrange_grid(tree, idx, child_count, content, props, cx);
        }
        Some(ContainerKind::Stack(props)) => {
            let content = rect.inset(combine_insets(layout_pad, props.padding));
            for i in 0..child_count {
                let Some(child) = child_at(tree, idx, i) else {
                    break;
                };
                let child_size = measure_node(tree, child, Constraints::loose(content.size()), cx);
                let child_style = tree.node(child).map(|node| node.layout).unwrap_or_default();
                let bounds = if let Some(pos) = child_style.stack_position {
                    Rect::new(
                        content.x + pos.x,
                        content.y + pos.y,
                        child_size.width,
                        child_size.height,
                    )
                } else {
                    let align_x = child_style.align_self.unwrap_or(props.align_x);
                    let (x, w) = align_span(content.x, content.width, child_size.width, align_x);
                    let (y, h) =
                        align_span(content.y, content.height, child_size.height, props.align_y);
                    Rect::new(x, y, w, h)
                };
                arrange_node(tree, child, bounds, cx);
            }
        }
        Some(ContainerKind::Scroll(props)) => {
            let pad = combine_insets(layout_pad, props.padding);
            let viewport = rect.inset(pad);
            if let Some(child) = child_at(tree, idx, 0) {
                let child_c = match props.axis {
                    Axis::Vertical => Constraints::new(
                        Size::new(viewport.width, 0.0),
                        Size::new(viewport.width, f32::INFINITY),
                    ),
                    Axis::Horizontal => Constraints::new(
                        Size::new(0.0, viewport.height),
                        Size::new(f32::INFINITY, viewport.height),
                    ),
                };
                let child_size = measure_node(tree, child, child_c, cx);
                let (content_ext, view_ext) = match props.axis {
                    Axis::Vertical => (child_size.height, viewport.height),
                    Axis::Horizontal => (child_size.width, viewport.width),
                };
                let max_scroll = (content_ext - view_ext).max(0.0);
                let offset = {
                    let node = tree.node_mut(idx).expect("arranged node exists");
                    let before = (
                        node.state.scroll_content_extent,
                        node.state.scroll_viewport_extent,
                        node.state.scroll_arranged_offset,
                    );
                    node.state.scroll_content_extent = content_ext;
                    node.state.scroll_viewport_extent = view_ext;
                    if props.reveal != node.state.scroll_reveal {
                        node.state.scroll_reveal = props.reveal;
                        if let Some((start, end)) = props.reveal {
                            node.state.scroll_offset =
                                node.state.scroll_offset.max(end - view_ext).min(start);
                        }
                    }
                    node.state.scroll_offset = props
                        .offset
                        .unwrap_or(node.state.scroll_offset)
                        .clamp(0.0, max_scroll);
                    // On whole pixels, so that the same content looks the
                    // same at every offset.
                    let pixels = cx.scale.to_physical_f32(node.state.scroll_offset).round();
                    let offset = pixels / cx.scale.factor();
                    node.state.scroll_arranged_offset = offset;
                    if before != (content_ext, view_ext, offset) {
                        tree.mark_thumb_moved(idx);
                    }
                    offset
                };
                let child_rect = match props.axis {
                    Axis::Vertical => Rect::new(
                        viewport.x,
                        viewport.y - offset,
                        viewport.width,
                        child_size.height.max(viewport.height),
                    ),
                    Axis::Horizontal => Rect::new(
                        viewport.x - offset,
                        viewport.y,
                        child_size.width.max(viewport.width),
                        viewport.height,
                    ),
                };
                let shifted = tree.begin_shift(idx, offset, cx.scale);
                let outer = cx.shifted.replace(cx.shifted.get() || shifted);
                arrange_node(tree, child, child_rect, cx);
                cx.shifted.set(outer);
            }
        }
        Some(ContainerKind::Box(props)) => {
            let content = rect.inset(combine_insets(layout_pad, props.padding));
            if let Some(child) = child_at(tree, idx, 0) {
                measure_node(tree, child, Constraints::tight(content.size()), cx);
                arrange_node(tree, child, content, cx);
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "flex arrangement receives axis, spacing, and alignment parameters directly"
)]
fn arrange_flex<Msg: Clone>(
    tree: &mut Tree<Msg>,
    parent: usize,
    child_count: usize,
    content: Rect,
    axis: Axis,
    gap: f32,
    align: Align,
    justify: Justify,
    cx: &LayoutCx<'_>,
) {
    if child_count == 0 {
        return;
    }
    let avail_main = match axis {
        Axis::Horizontal => content.width,
        Axis::Vertical => content.height,
    };
    let avail_cross = match axis {
        Axis::Horizontal => content.height,
        Axis::Vertical => content.width,
    };
    let total_gap = gap * (child_count - 1) as f32;

    let mut fixed_main = 0.0f32;
    let mut flex_total = 0.0f32;
    let mut sizes = vec![Size::ZERO; child_count];
    let mut grows = vec![0.0f32; child_count];

    for i in 0..child_count {
        let Some(child) = child_at(tree, parent, i) else {
            break;
        };
        let grow = tree.node(child).map_or(0.0, |n| n.layout.grow);
        grows[i] = grow;
        if grow > 0.0 {
            flex_total += grow;
        } else {
            let c = match axis {
                Axis::Horizontal => {
                    Constraints::new(Size::ZERO, Size::new(avail_main, avail_cross))
                }
                Axis::Vertical => Constraints::new(Size::ZERO, Size::new(avail_cross, avail_main)),
            };
            let s = measure_node(tree, child, c, cx);
            sizes[i] = s;
            fixed_main += match axis {
                Axis::Horizontal => s.width,
                Axis::Vertical => s.height,
            };
        }
    }

    if flex_total > 0.0 {
        let remaining = (avail_main - fixed_main - total_gap).max(0.0);
        for i in 0..child_count {
            if grows[i] <= 0.0 {
                continue;
            }
            let Some(child) = child_at(tree, parent, i) else {
                break;
            };
            let share = remaining * (grows[i] / flex_total);
            let child_align = tree
                .node(child)
                .and_then(|n| n.layout.align_self)
                .unwrap_or(align);
            let c = match axis {
                Axis::Horizontal => Constraints::new(
                    Size::new(
                        share,
                        if child_align == Align::Stretch {
                            avail_cross
                        } else {
                            0.0
                        },
                    ),
                    Size::new(share, avail_cross),
                ),
                Axis::Vertical => Constraints::new(
                    Size::new(
                        if child_align == Align::Stretch {
                            avail_cross
                        } else {
                            0.0
                        },
                        share,
                    ),
                    Size::new(avail_cross, share),
                ),
            };
            sizes[i] = measure_node(tree, child, c, cx);
        }
    }

    let used_main: f32 = sizes
        .iter()
        .map(|s| match axis {
            Axis::Horizontal => s.width,
            Axis::Vertical => s.height,
        })
        .sum::<f32>()
        + total_gap;
    let free = (avail_main - used_main).max(0.0);
    let n = child_count as f32;
    let (mut cursor_main, extra_gap) = match justify {
        Justify::Start => (0.0, gap),
        Justify::Center => (free * 0.5, gap),
        Justify::End => (free, gap),
        Justify::SpaceBetween => {
            if child_count > 1 {
                (0.0, gap + free / (n - 1.0))
            } else {
                (0.0, gap)
            }
        }
        Justify::SpaceAround => {
            let slot = free / n;
            (slot * 0.5, gap + slot)
        }
        Justify::SpaceEvenly => {
            let slot = free / (n + 1.0);
            (slot, gap + slot)
        }
    };

    for (i, &s) in sizes.iter().enumerate() {
        let Some(child) = child_at(tree, parent, i) else {
            break;
        };
        let child_align = tree
            .node(child)
            .and_then(|n| n.layout.align_self)
            .unwrap_or(align);
        let child_rect = match axis {
            Axis::Horizontal => {
                let (cy, ch) = align_span(content.y, content.height, s.height, child_align);
                Rect::new(content.x + cursor_main, cy, s.width, ch)
            }
            Axis::Vertical => {
                let (cx_pos, cw) = align_span(content.x, content.width, s.width, child_align);
                Rect::new(cx_pos, content.y + cursor_main, cw, s.height)
            }
        };
        arrange_node(tree, child, child_rect, cx);
        let main_step = match axis {
            Axis::Horizontal => s.width,
            Axis::Vertical => s.height,
        };
        cursor_main += main_step + extra_gap;
    }
}

fn arrange_grid<Msg: Clone>(
    tree: &mut Tree<Msg>,
    parent: usize,
    child_count: usize,
    content: Rect,
    props: GridProps,
    cx: &LayoutCx<'_>,
) {
    if child_count == 0 {
        return;
    }
    let cols = resolve_grid_columns(props.columns, content.width, props.col_gap);
    let col_width =
        ((content.width - props.col_gap * (cols.saturating_sub(1)) as f32) / cols as f32).max(0.0);
    let rows = child_count.div_ceil(cols);
    let mut y = content.y;

    for r in 0..rows {
        let mut row_height = 0.0f32;
        let mut cell_sizes = Vec::with_capacity(cols);
        for c in 0..cols {
            let idx = r * cols + c;
            if idx >= child_count {
                break;
            }
            let Some(child) = child_at(tree, parent, idx) else {
                break;
            };
            let s = measure_node(
                tree,
                child,
                Constraints::new(
                    Size::new(col_width, 0.0),
                    Size::new(col_width, content.height),
                ),
                cx,
            );
            row_height = row_height.max(s.height);
            cell_sizes.push((child, c, s));
        }

        for (child, c, s) in cell_sizes {
            let cell_x = content.x + c as f32 * (col_width + props.col_gap);
            let child_align = tree
                .node(child)
                .and_then(|n| n.layout.align_self)
                .unwrap_or(props.align);
            let (cy, ch) = align_span(y, row_height, s.height, child_align);
            let (cx_pos, cw) = align_span(cell_x, col_width, s.width.min(col_width), child_align);
            let rect = Rect::new(cx_pos, cy, cw, ch);
            arrange_node(tree, child, rect, cx);
        }
        y += row_height + props.row_gap;
    }
}

fn align_span(origin: f32, avail: f32, item: f32, align: Align) -> (f32, f32) {
    match align {
        Align::Start => (origin, item.min(avail)),
        Align::Center => (origin + ((avail - item) * 0.5).max(0.0), item.min(avail)),
        Align::End => (origin + (avail - item).max(0.0), item.min(avail)),
        Align::Stretch => (origin, avail),
    }
}

fn combine_insets(a: Insets, b: Insets) -> Insets {
    Insets::new(
        a.top + b.top,
        a.right + b.right,
        a.bottom + b.bottom,
        a.left + b.left,
    )
}

/// Paints all nodes intersecting `damage_px`, setting `canvas.set_clip` to
/// respect damage and `Scroll` viewports.
#[expect(
    clippy::too_many_arguments,
    reason = "paint pass borrows disjoint canvas, theme, text, icon, and damage state"
)]
pub fn paint_tree<Msg: Clone>(
    tree: &mut Tree<Msg>,
    canvas: &mut Canvas<'_>,
    damage_px: crystal_renderer::Rect,
    theme: &Theme,
    text: &mut TextEngine,
    icons: &mut IconCache,
    scale: Scale,
    breakpoint: Breakpoint,
    now: Instant,
) {
    let Some(root) = tree.root else {
        return;
    };
    canvas.set_clip(damage_px);
    paint_node(
        tree, root, canvas, damage_px, theme, text, icons, scale, breakpoint, now,
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "recursive node paint borrows disjoint canvas, theme, text, icon, and clip state"
)]
fn paint_node<Msg: Clone>(
    tree: &mut Tree<Msg>,
    idx: usize,
    canvas: &mut Canvas<'_>,
    clip_px: crystal_renderer::Rect,
    theme: &Theme,
    text: &mut TextEngine,
    icons: &mut IconCache,
    scale: Scale,
    breakpoint: Breakpoint,
    now: Instant,
) {
    let (rect, padding, bounds, surface, theme_side, container_kind, child_count) = {
        let Some(node) = tree.node(idx) else {
            return;
        };
        let container_kind = match &node.kind {
            NodeKind::Container(kind) => Some(*kind),
            NodeKind::Leaf(_) => None,
        };
        (
            node.cached_rect,
            node.layout.padding,
            node.draw_bounds(),
            node.surface,
            node.theme_side,
            container_kind,
            node.children.len(),
        )
    };
    if rect.is_empty() || bounds.is_empty() {
        return;
    }
    let bounds_px = scale.to_physical_rect(bounds);
    if bounds_px.intersect(clip_px).is_none() {
        return;
    }
    let local_theme;
    let theme = if let Some(side) = theme_side
        && side != theme.side()
    {
        local_theme = theme.with_side(side);
        &local_theme
    } else {
        theme
    };

    canvas.set_clip(clip_px);
    let rect_px = scale.to_physical_rect(rect);
    let surface_radii = match container_kind {
        Some(ContainerKind::Box(props)) => props.radii,
        _ => Radii::ZERO,
    };
    surface.paint_surface(
        canvas,
        rect_px,
        surface_radii.to_physical(scale),
        theme.tokens(),
    );

    match container_kind {
        None => {
            if let Some(node) = tree.node_mut(idx)
                && let NodeKind::Leaf(leaf) = &node.kind
            {
                // A leaf's padding is space around it, not part of what it paints.
                leaf.paint(
                    canvas,
                    rect.inset(padding),
                    scale,
                    breakpoint,
                    &node.state,
                    theme,
                    text,
                    icons,
                    &mut node.cached_text,
                    now,
                );
            }
        }
        Some(ContainerKind::Box(props)) => {
            let radii_px = props.radii.to_physical(scale);
            if let Some(bg) = props.background {
                canvas.rounded_fill_corners(rect_px, radii_px, theme.color(bg));
            }
            if let Some(border) = props.border {
                canvas.inner_stroke(rect_px, radii_px, InnerStroke::Full, theme.color(border));
            }
            if let Some(style) = props.press
                && let Some(node) = tree.node(idx)
            {
                paint_press(
                    canvas,
                    rect_px,
                    radii_px,
                    scale,
                    style,
                    props.selected,
                    &node.state,
                    theme,
                );
            }
            let child_clip = if props.background.is_some()
                || props.border.is_some()
                || props.press.is_some()
                || surface.glass_kind().is_some()
            {
                rect_px.intersect(clip_px)
            } else {
                Some(clip_px)
            };
            if let Some(child_clip) = child_clip {
                for i in 0..child_count {
                    let Some(child) = child_at(tree, idx, i) else {
                        break;
                    };
                    paint_node(
                        tree, child, canvas, child_clip, theme, text, icons, scale, breakpoint, now,
                    );
                }
            }
            if let Some(progress) = props.shimmer
                && theme.tokens().glass_enabled
            {
                canvas.set_clip(clip_px);
                canvas.glass_shimmer(
                    rect_px,
                    radii_px,
                    progress,
                    theme.tokens().side == crate::theme::Side::Bright,
                );
            }
            if props.press.is_some() && tree.node(idx).is_some_and(|n| n.state.focus_visible) {
                canvas.set_clip(clip_px);
                crate::event::draw_focus_ring(canvas, rect, props.radii, scale, theme.tokens());
            }
        }
        Some(ContainerKind::Scroll(props)) => {
            let Some(child_clip) = rect_px.intersect(clip_px) else {
                return;
            };
            for i in 0..child_count {
                let Some(child) = child_at(tree, idx, i) else {
                    break;
                };
                paint_node(
                    tree, child, canvas, child_clip, theme, text, icons, scale, breakpoint, now,
                );
            }
            if let Some(node) = tree.node(idx) {
                paint_scrollbar(
                    canvas,
                    child_clip,
                    rect,
                    props.axis,
                    &node.state,
                    theme,
                    scale,
                    now,
                );
            }
        }
        Some(_) => {
            for i in 0..child_count {
                let Some(child) = child_at(tree, idx, i) else {
                    break;
                };
                paint_node(
                    tree, child, canvas, clip_px, theme, text, icons, scale, breakpoint, now,
                );
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "press highlight draws directly from canvas, rect, radii, scale, and state"
)]
fn paint_press(
    canvas: &mut Canvas<'_>,
    rect_px: crystal_renderer::Rect,
    radii_px: CornerRadii,
    scale: Scale,
    style: PressStyle,
    selected: bool,
    state: &crate::tree::WidgetState,
    theme: &Theme,
) {
    let tokens = theme.tokens();
    let overlay = if state.pressed {
        Some(tokens.press)
    } else if state.hovered {
        Some(tokens.hover)
    } else {
        None
    };
    match style {
        PressStyle::Ghost => {
            let fill = if state.pressed || selected {
                Some(tokens.press)
            } else {
                overlay
            };
            if let Some(fill) = fill {
                canvas.rounded_fill_corners(rect_px, radii_px, fill);
            }
        }
        PressStyle::Hover => {
            let fill = if state.pressed {
                Some(tokens.press)
            } else if state.hovered || selected {
                Some(tokens.hover)
            } else {
                None
            };
            if let Some(fill) = fill {
                canvas.rounded_fill_corners(rect_px, radii_px, fill);
            }
        }
        PressStyle::Selection => {
            if selected {
                canvas.rounded_fill_corners(
                    rect_px,
                    radii_px,
                    with_alpha_factor(tokens.accent, 0.1),
                );
                canvas.rounded_border_corners(
                    rect_px,
                    radii_px,
                    scale.to_physical_f32(1.0),
                    with_alpha_factor(tokens.accent, 0.5),
                );
            }
            if let Some(fill) = overlay {
                canvas.rounded_fill_corners(rect_px, radii_px, fill);
            }
        }
        PressStyle::Field => {
            let base = if selected {
                with_alpha_factor(tokens.accent, 0.10)
            } else {
                tokens.hover
            };
            canvas.rounded_fill_corners(rect_px, radii_px, base);
            if let Some(overlay) = overlay {
                canvas.rounded_fill_corners(rect_px, radii_px, overlay);
            }
            if selected {
                canvas.rounded_border_corners(rect_px, radii_px, 2.0, tokens.accent);
            } else {
                canvas.inner_stroke(rect_px, radii_px, InnerStroke::Full, tokens.edge);
            }
        }
        PressStyle::Accent => {
            canvas.rounded_fill_corners(rect_px, radii_px, tokens.accent);
            if let Some(overlay) = overlay {
                canvas.rounded_fill_corners(rect_px, radii_px, overlay);
            }
        }
        PressStyle::GlassPill => {
            if selected {
                let colors = if tokens.glass_enabled {
                    tokens.glass_colors(GlassElevation::Flush)
                } else {
                    tokens.glass_strong_colors(GlassElevation::Flush)
                };
                canvas.glass_tint(rect_px, radii_px, colors);
                if state.pressed {
                    canvas.rounded_fill_corners(rect_px, radii_px, tokens.press);
                }
                let ring = scale.to_physical_f32(1.0).max(1.0);
                canvas.rounded_border_corners(rect_px, radii_px, ring, tokens.accent);
            } else {
                let fill = if tokens.glass_enabled {
                    tokens.glass
                } else {
                    tokens.glass_strong
                };
                canvas.rounded_fill_corners(rect_px, radii_px, fill);
                canvas.inner_stroke(rect_px, radii_px, InnerStroke::Top, tokens.rim);
                canvas.inner_stroke(rect_px, radii_px, InnerStroke::Full, tokens.edge);
                if let Some(overlay) = overlay {
                    canvas.rounded_fill_corners(rect_px, radii_px, overlay);
                }
            }
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "scrollbar paint receives geometry, scale, tokens, and scroll state directly"
)]
fn paint_scrollbar(
    canvas: &mut Canvas<'_>,
    clip_px: crystal_renderer::Rect,
    viewport: Rect,
    axis: Axis,
    state: &crate::tree::WidgetState,
    theme: &Theme,
    scale: Scale,
    now: Instant,
) {
    let emphasized = state.scrollbar_hovered || state.scrollbar_pressed;
    let opacity = if emphasized {
        1.0
    } else {
        state.scrollbar_opacity.value(now)
    };
    crate::widgets::scrollbar::paint_overlay_thumb(
        canvas,
        clip_px,
        viewport,
        axis,
        state.scroll_offset,
        state.scroll_viewport_extent,
        state.scroll_content_extent,
        opacity,
        emphasized,
        theme,
        scale,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim::MotionPolicy;
    use crate::text::TextEngine;
    use crate::tree::WidgetId;
    use crate::widgets::{Button, Label};

    fn test_text_engine() -> TextEngine {
        // Minimal in-memory TTF with space and ASCII letters.
        let mut cmap = vec![0, 0, 0, 1, 0, 3, 0, 1, 0, 0, 0, 12];
        let u16_be = |b: &mut Vec<u8>, v: u16| b.extend_from_slice(&v.to_be_bytes());
        let i16_be = |b: &mut Vec<u8>, v: i16| b.extend_from_slice(&v.to_be_bytes());
        let u32_be = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_be_bytes());
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 32);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 1);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0x007A);
        u16_be(&mut cmap, 0xFFFF);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0x0020);
        u16_be(&mut cmap, 0xFFFF);
        i16_be(&mut cmap, -31);
        i16_be(&mut cmap, 1);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0);

        let mut head = vec![
            0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0x5F, 0x0F, 0x3C, 0xF5, 0, 3,
        ];
        u16_be(&mut head, 1000);
        head.resize(54, 0);
        head[51] = 1;

        let mut hhea = vec![0, 1, 0, 0];
        i16_be(&mut hhea, 800);
        i16_be(&mut hhea, -200);
        hhea.resize(34, 0);
        u16_be(&mut hhea, 2);

        let mut hmtx = Vec::new();
        u16_be(&mut hmtx, 500);
        i16_be(&mut hmtx, 0);
        u16_be(&mut hmtx, 450);
        i16_be(&mut hmtx, 0);

        let mut maxp = Vec::new();
        u32_be(&mut maxp, 0x0001_0000);
        u16_be(&mut maxp, 2);
        maxp.resize(32, 0);

        let tables: [(&[u8; 4], Vec<u8>); 7] = [
            (b"cmap", cmap),
            (b"glyf", vec![0; 4]),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", hmtx),
            (b"loca", vec![0; 12]),
            (b"maxp", maxp),
        ];
        let mut out = Vec::new();
        u32_be(&mut out, 0x0001_0000);
        u16_be(&mut out, tables.len() as u16);
        u16_be(&mut out, 64);
        u16_be(&mut out, 2);
        u16_be(&mut out, 0);
        let mut offset = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            out.extend_from_slice(*tag);
            u32_be(&mut out, 0);
            u32_be(&mut out, offset as u32);
            u32_be(&mut out, data.len() as u32);
            offset += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            out.extend_from_slice(data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        TextEngine::from_font(crystal_renderer::SoftwareFont::from_bytes(out).unwrap())
    }

    #[test]
    fn row_column_grid_stack_scroll_and_measure_cache_work() {
        let text = test_text_engine();
        let theme = Theme::default();
        let mut tree: Tree<()> = Tree::new();

        let root = Column::new(vec![
            Row::new(vec![
                Node::button(Button::new("Left")).key("left"),
                Node::panel_box(PanelBox::new(Node::label(Label::new("Mid"))))
                    .grow(1.0)
                    .key("spacer"),
                Node::button(Button::new("Right")).key("right"),
            ])
            .with_gap(10.0)
            .node()
            .key("header"),
            Node::grid(
                Grid::auto_fill(
                    120.0,
                    vec![
                        Node::button(Button::new("G1")).key("g1"),
                        Node::button(Button::new("G2")).key("g2"),
                        Node::button(Button::new("G3")).key("g3"),
                    ],
                )
                .with_gap(10.0),
            )
            .key("grid"),
            Node::scroll(Scroll::vertical(Node::column(
                (0..10)
                    .map(|i| Node::button(Button::new(format!("Item {i}"))).key(format!("i{i}")))
                    .collect(),
            )))
            .height_px(100.0)
            .key("scroll"),
            Node::stack(
                Stack::new(vec![
                    Node::panel_box(PanelBox::new(Node::label(Label::new("Base"))))
                        .width_px(100.0)
                        .height_px(40.0),
                    Node::label(Label::new("Top")).key("top"),
                ])
                .with_align(Align::Center, Align::Center),
            )
            .key("stack"),
        ])
        .with_padding(Insets::all(10.0))
        .with_gap(10.0)
        .node();

        tree.reconcile(root);
        layout_tree(
            &mut tree,
            Size::new(420.0, 500.0),
            Scale::ONE,
            Breakpoint::Desktop,
            &text,
            &theme,
        );

        // AutoFill(120, gap 10) inside 400px -> 3 columns on one row!
        let g1 = tree.rect_of(WidgetId::from_str("g1")).unwrap();
        let g2 = tree.rect_of(WidgetId::from_str("g2")).unwrap();
        let g3 = tree.rect_of(WidgetId::from_str("g3")).unwrap();
        assert_eq!(g1.y, g2.y);
        assert_eq!(g2.y, g3.y);
        assert!(g3.x > g2.x && g2.x > g1.x);

        // Right button pushed to far right via grow(1.0) spacer.
        let left = tree.rect_of(WidgetId::from_str("left")).unwrap();
        let right = tree.rect_of(WidgetId::from_str("right")).unwrap();
        assert!(right.right() > 405.0);
        assert!(left.x < 15.0);

        // Stack centered label inside 100x40 box.
        let top = tree.rect_of(WidgetId::from_str("top")).unwrap();
        assert!(top.x > 10.0 && top.y > 0.0);

        // Re-running layout with identical viewport hits measure cache cleanly (0 recomputes).
        let prev_computes = tree.measure_computes;
        let prev_reuses = tree.measure_reuses;
        layout_tree(
            &mut tree,
            Size::new(420.0, 500.0),
            Scale::ONE,
            Breakpoint::Desktop,
            &text,
            &theme,
        );
        assert_eq!(tree.measure_computes, prev_computes);
        assert!(tree.measure_reuses > prev_reuses);

        // Scroll clamps and schedules auto-hide deadline.
        let now = Instant::now();
        let scroll_id = WidgetId::from_str("scroll");
        let scroll_rect = tree.rect_of(scroll_id).unwrap();
        let scroll_pt = scroll_rect.center();
        assert_eq!(
            tree.scroll_target_at(scroll_pt, Axis::Vertical),
            Some(scroll_id)
        );
        let rest = crate::widgets::scrollbar::SCROLLBAR_REST_OPACITY;
        let opacity = |tree: &Tree<()>, at: Instant| {
            tree.node(tree.index_of(scroll_id).unwrap())
                .unwrap()
                .state
                .scrollbar_opacity
                .value(at)
        };
        assert!((opacity(&tree, now) - rest).abs() < 0.01);
        assert!(tree.scroll_by(scroll_id, 40.0, now, MotionPolicy::default()));
        assert!(
            tree.next_scrollbar_deadline(now, MotionPolicy::default())
                .is_some()
        );

        // After the hold and fade the thumb settles back to its resting
        // opacity (still visible) and no deadline remains.
        let mut t = now;
        while let Some(next) = tree.next_scrollbar_deadline(t, MotionPolicy::default()) {
            t = next.max(t + std::time::Duration::from_millis(1));
            tree.tick_scrollbars(t, MotionPolicy::default());
            assert!(t < now + std::time::Duration::from_secs(5));
        }
        assert!((opacity(&tree, t) - rest).abs() < 0.01);

        // Scrolling only re-measures the scroll subtree, reusing sibling subtrees.
        let before_scroll_reuses = tree.measure_reuses;
        layout_tree(
            &mut tree,
            Size::new(420.0, 500.0),
            Scale::ONE,
            Breakpoint::Desktop,
            &text,
            &theme,
        );
        assert!(tree.measure_reuses > before_scroll_reuses);
    }

    #[test]
    fn tab_scrolls_the_focused_control_into_view() {
        use crate::event::{InputState, Key};
        let text = test_text_engine();
        let theme = Theme::default();
        let mut tree: Tree<u32> = Tree::new();
        tree.reconcile(
            Node::scroll(Scroll::vertical(Node::column(
                (0..12)
                    .map(|i| {
                        Node::button(Button::new(format!("Item {i}")))
                            .fill_width()
                            .height_px(30.0)
                            .on_click(i)
                            .key(format!("item-{i}"))
                    })
                    .collect(),
            )))
            .height_px(100.0)
            .key("scroll"),
        );
        let layout = |tree: &mut Tree<u32>| {
            layout_tree(
                tree,
                Size::new(300.0, 100.0),
                Scale::ONE,
                Breakpoint::Desktop,
                &text,
                &theme,
            )
        };
        layout(&mut tree);
        let rect = |tree: &Tree<u32>, key: &str| {
            let id = WidgetId::from_str(key);
            tree.node(tree.index_of(id).unwrap()).unwrap().cached_rect
        };
        let mut input = InputState::new();
        for _ in 0..6 {
            input.key(&mut tree, Key::Tab, true);
            layout(&mut tree);
        }
        let focused = rect(&tree, "item-5");
        assert!(
            focused.y >= 0.0 && focused.y + focused.height <= 100.0,
            "{focused:?}"
        );
        // Shift+Tab back to the first brings the view back to the top.
        input.set_modifiers(crate::event::Modifiers {
            shift: true,
            ..Default::default()
        });
        for _ in 0..5 {
            input.key(&mut tree, Key::Tab, true);
            layout(&mut tree);
        }
        assert!(rect(&tree, "item-0").y >= 0.0);
    }

    #[test]
    fn scroll_thumb_hovers_jumps_drags_and_swallows_clicks() {
        use crate::event::{InputState, PointerButton};
        let text = test_text_engine();
        let theme = Theme::default();
        let mut tree: Tree<u32> = Tree::new();
        tree.reconcile(
            Node::scroll(Scroll::vertical(Node::column(
                (0..12)
                    .map(|i| {
                        Node::button(Button::new(format!("Item {i}")))
                            .fill_width()
                            .height_px(30.0)
                            .on_click(i)
                            .key(format!("item-{i}"))
                    })
                    .collect(),
            )))
            .height_px(100.0)
            .on_scroll_position(|y| y as u32 + 1000)
            .key("scroll"),
        );
        let layout = |tree: &mut Tree<u32>| {
            layout_tree(
                tree,
                Size::new(300.0, 100.0),
                Scale::ONE,
                Breakpoint::Desktop,
                &text,
                &theme,
            )
        };
        layout(&mut tree);
        let id = WidgetId::from_str("scroll");
        let state = |tree: &Tree<u32>| tree.node(tree.index_of(id).unwrap()).unwrap().state.clone();
        let now = Instant::now();
        let mut input = InputState::new();

        // Away from the trailing strip the row hovers, not the thumb.
        input.pointer_motion(&mut tree, Point::new(150.0, 50.0));
        assert!(!state(&tree).scrollbar_hovered);
        assert!(input.hovered().is_some());

        // Over the strip the thumb hovers and the row underneath does not.
        input.pointer_motion(&mut tree, Point::new(296.0, 50.0));
        assert!(state(&tree).scrollbar_hovered);
        assert_eq!(input.hovered(), None);

        // Pressing the track below the thumb jumps there and reports it.
        input.pointer_motion(&mut tree, Point::new(296.0, 90.0));
        let jumped = input.pointer_button(&mut tree, PointerButton::Left, true, now);
        assert!(state(&tree).scrollbar_pressed);
        let offset = state(&tree).scroll_offset;
        assert!(offset > 100.0, "{offset}");
        assert_eq!(jumped, vec![offset as u32 + 1000]);

        // Dragging past the end clamps to the bottom, even off the strip.
        input.pointer_motion(&mut tree, Point::new(150.0, 400.0));
        assert!((state(&tree).scroll_offset - 260.0).abs() < 0.5);
        input.pointer_motion(&mut tree, Point::new(150.0, -400.0));
        assert!(state(&tree).scroll_offset.abs() < 0.5);
        layout(&mut tree);

        // Releasing clicks nothing and drops the press emphasis.
        let released = input.pointer_button(&mut tree, PointerButton::Left, false, now);
        assert!(released.is_empty());
        let after = state(&tree);
        assert!(!after.scrollbar_pressed && !after.scrollbar_hovered);
        assert_eq!(
            tree.next_scrollbar_deadline(now, MotionPolicy::default()),
            None
        );
    }

    #[test]
    fn scroll_with_offset_keeps_user_scroll_without_view_rebuild() {
        let text = test_text_engine();
        let theme = Theme::default();
        let mut tree: Tree<()> = Tree::new();
        let make_root = |offset: f32| {
            Node::scroll(
                Scroll::vertical(Node::column(
                    (0..12)
                        .map(|i| {
                            Node::button(Button::new(format!("Item {i}")))
                                .height_px(30.0)
                                .key(format!("item-{i}"))
                        })
                        .collect(),
                ))
                .with_offset(offset),
            )
            .height_px(100.0)
            .key("scroll")
        };

        tree.reconcile(make_root(0.0));
        layout_tree(
            &mut tree,
            Size::new(300.0, 100.0),
            Scale::ONE,
            Breakpoint::Desktop,
            &text,
            &theme,
        );
        let item0_before = tree.rect_of(WidgetId::from_str("item-0")).unwrap();
        let scroll_id = WidgetId::from_str("scroll");
        assert!(tree.scroll_by(scroll_id, 40.0, Instant::now(), MotionPolicy::default()));

        // Re-layout without reconciling (the app handled on_scroll_position with Redraw::None).
        layout_tree(
            &mut tree,
            Size::new(300.0, 100.0),
            Scale::ONE,
            Breakpoint::Desktop,
            &text,
            &theme,
        );
        let item0_after = tree.rect_of(WidgetId::from_str("item-0")).unwrap();
        assert!((item0_before.y - item0_after.y - 40.0).abs() < 0.5);

        // Reconciling with a new offset (e.g. switching pages) resets the scroll position.
        tree.reconcile(make_root(0.0));
        layout_tree(
            &mut tree,
            Size::new(300.0, 100.0),
            Scale::ONE,
            Breakpoint::Desktop,
            &text,
            &theme,
        );
        let item0_reset = tree.rect_of(WidgetId::from_str("item-0")).unwrap();
        assert!((item0_reset.y - item0_before.y).abs() < 0.5);
    }

    #[test]
    fn framed_box_and_label_clip_overflowing_text() {
        let mut tree: Tree<()> = Tree::new();
        let mut text = TextEngine::open_default().expect("system font");
        let mut icons = IconCache::new();
        let theme = Theme::default();

        let card = Node::panel_box(
            PanelBox::new(Node::label(Label::new(
                "Wallpaper brightness and adaptive appearance settings",
            )))
            .with_glass(crate::theme::WidgetGlass::Panel)
            .with_padding(Insets::all(4.0)),
        )
        .width_px(60.0)
        .height_px(32.0);
        tree.reconcile(Node::column(vec![card]));
        layout_tree(
            &mut tree,
            Size::new(200.0, 60.0),
            Scale::ONE,
            Breakpoint::Desktop,
            &text,
            &theme,
        );

        let mut pixels = vec![0xFF00_0000u32; 200 * 60];
        let mut canvas = Canvas::new(&mut pixels, 200, 60);
        paint_tree(
            &mut tree,
            &mut canvas,
            crystal_renderer::Rect {
                x: 0,
                y: 0,
                width: 200,
                height: 60,
            },
            &theme,
            &mut text,
            &mut icons,
            Scale::ONE,
            Breakpoint::Desktop,
            Instant::now(),
        );
        // Every pixel strictly to the right of the 60px card must stay untouched.
        for y in 0..60 {
            for x in 60..200 {
                assert_eq!(
                    pixels[y * 200 + x],
                    0xFF00_0000,
                    "text bled outside 60px card at ({x}, {y})"
                );
            }
        }
    }
}
