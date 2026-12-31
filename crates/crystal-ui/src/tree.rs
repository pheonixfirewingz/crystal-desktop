//! Retained widget tree with deterministic stable IDs, `view()` reconciliation
//! diffing, ancestor layout dirty propagation, and damage rectangle tracking.

use crate::a11y::Semantics;
use crate::anim::{MotionPolicy, SCROLLBAR_FADE_DURATION, SCROLLBAR_HOLD_DURATION, Tween};
use crate::event::{Breakpoint, FOCUS_RING_OFFSET, FOCUS_RING_WIDTH};
use crate::geom::{Constraints, Insets, Point, Rect, Scale, Size};
use crate::layout::{
    Axis, Column, ColumnProps, ContainerKind, Dimension, Grid, LayoutStyle, PanelBox, Row,
    RowProps, Scroll, Stack,
};
use crate::scroll_shift::ScrollMove;
use crate::text::TextLayout;
use crate::theme::{Side, WidgetGlass};
use crate::widgets::scrollbar::{SCROLLBAR_HIT_WIDTH, thumb_rect};
use crate::widgets::{
    Button, Chip, Custom, CustomDiff, CustomWidget, Divider, Icon, IconButton, Interaction, Label,
    LeafDiff, LeafWidget, Moved, Scrollbar, Slider,
};
use crystal_renderer::{GLASS_SHADOW_BLUR, GLASS_SHADOW_OFFSET};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Stable identifier for a retained widget node across `view()` rebuilds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WidgetId(pub u64);

impl WidgetId {
    pub const ROOT: Self = Self(0x9e37_79b9_7f4a_7c15);

    pub const fn from_u64(id: u64) -> Self {
        Self(id)
    }

    /// Deterministic FNV-1a 64-bit hash of a string key.
    pub const fn from_str(key: &str) -> Self {
        let bytes = key.as_bytes();
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        let mut i = 0;
        while i < bytes.len() {
            hash ^= bytes[i] as u64;
            hash = hash.wrapping_mul(0x0100_0000_01b3);
            i += 1;
        }
        Self(hash)
    }

    pub(crate) fn structural(parent: Self, index: usize, kind_tag: u64) -> Self {
        let mut h = parent.0 ^ 0x517c_c1b7_2722_0a95;
        h = h.wrapping_mul(0x0100_0000_01b3) ^ (index as u64);
        h = h.wrapping_mul(0x0100_0000_01b3) ^ kind_tag;
        Self(h)
    }
}

impl From<&str> for WidgetId {
    fn from(value: &str) -> Self {
        Self::from_str(value)
    }
}

impl From<String> for WidgetId {
    fn from(value: String) -> Self {
        Self::from_str(&value)
    }
}

impl From<u64> for WidgetId {
    fn from(value: u64) -> Self {
        Self::from_u64(value)
    }
}

/// Bitflags tracking layout and paint invalidation on a retained node.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DirtyFlags(u8);

impl DirtyFlags {
    pub const NONE: Self = Self(0);
    pub const LAYOUT: Self = Self(1 << 0);
    pub const SUBTREE_LAYOUT: Self = Self(1 << 1);
    pub const PAINT: Self = Self(1 << 2);
    pub const SUBTREE_PAINT: Self = Self(1 << 3);
    /// Re-arrange only: sizes still hold (a scroll moved the content), so
    /// measurements stay cached.
    pub const ARRANGE: Self = Self(1 << 4);
    /// Some descendant needs [`Self::ARRANGE`].
    pub const SUBTREE_ARRANGE: Self = Self(1 << 5);
    /// Anything that makes layout run.
    pub const ANY_LAYOUT: Self =
        Self(Self::LAYOUT.0 | Self::SUBTREE_LAYOUT.0 | Self::ARRANGE.0 | Self::SUBTREE_ARRANGE.0);

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

impl std::ops::BitOr for DirtyFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        Self(self.0 | rhs.0)
    }
}

impl std::ops::BitOrAssign for DirtyFlags {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Declarative UI tree node returned by `App::view()`.
#[derive(Clone, Debug)]
pub struct Node<Msg> {
    pub id: Option<WidgetId>,
    pub layout: LayoutStyle,
    pub surface: WidgetGlass,
    /// Optional local adaptive side override for this subtree (e.g. a desktop
    /// icon sampling its own pixel area of the wallpaper).
    pub theme_side: Option<Side>,
    pub kind: NodeKind<Msg>,
    pub children: Vec<Node<Msg>>,
    /// Pointer messages for this node, overriding its leaf's own.
    pub interaction: Option<Box<Interaction<Msg>>>,
    /// Accessibility overrides ([`Node::semantics`]); boxed so nodes without
    /// any cost one pointer.
    pub semantics: Option<Box<Semantics>>,
}

#[derive(Clone, Debug)]
pub enum NodeKind<Msg> {
    Container(ContainerKind),
    Leaf(LeafWidget<Msg>),
}

impl<Msg> NodeKind<Msg> {
    pub(crate) fn tag(&self) -> u64 {
        match self {
            Self::Container(c) => c.tag(),
            Self::Leaf(l) => l.kind_tag(),
        }
    }
}

impl<Msg> Node<Msg> {
    pub fn container(kind: ContainerKind, children: Vec<Node<Msg>>) -> Self {
        Self {
            id: None,
            layout: LayoutStyle::default(),
            surface: WidgetGlass::None,
            theme_side: None,
            kind: NodeKind::Container(kind),
            children,
            interaction: None,
            semantics: None,
        }
    }

    pub fn leaf(leaf: LeafWidget<Msg>) -> Self {
        Self {
            id: None,
            layout: LayoutStyle::default(),
            surface: WidgetGlass::None,
            theme_side: None,
            kind: NodeKind::Leaf(leaf),
            children: Vec::new(),
            interaction: None,
            semantics: None,
        }
    }

    /// A row with default props. Configure gap, padding, align, or justify
    /// with `Row::new(children).with_gap(…).node()`.
    pub fn row(children: Vec<Node<Msg>>) -> Self {
        Self::container(ContainerKind::Row(RowProps::default()), children)
    }

    /// A column with default props. Configure gap, padding, align, or
    /// justify with `Column::new(children).with_gap(…).node()`.
    pub fn column(children: Vec<Node<Msg>>) -> Self {
        Self::container(ContainerKind::Column(ColumnProps::default()), children)
    }

    pub fn grid(grid: Grid<Msg>) -> Self {
        Self::container(ContainerKind::Grid(grid.props), grid.children)
    }

    pub fn stack(stack: Stack<Msg>) -> Self {
        Self::container(ContainerKind::Stack(stack.props), stack.children)
    }

    pub fn scroll(scroll: Scroll<Msg>) -> Self {
        Self::container(ContainerKind::Scroll(scroll.props), vec![scroll.child])
    }

    pub fn panel_box(panel: PanelBox<Msg>) -> Self {
        let surface = panel.props.glass;
        Self {
            id: None,
            layout: LayoutStyle::default(),
            surface,
            theme_side: None,
            kind: NodeKind::Container(ContainerKind::Box(panel.props)),
            children: vec![panel.child],
            interaction: None,
            semantics: None,
        }
    }

    /// Overrides the adaptive theme side (`Side::Bright` / `Side::Dim`) for
    /// this node and its descendants during painting.
    pub fn with_theme_side(mut self, side: Side) -> Self {
        self.theme_side = Some(side);
        self
    }

    pub fn label(label: Label) -> Self {
        Self::leaf(LeafWidget::Label(label))
    }

    pub fn icon(icon: Icon) -> Self {
        Self::leaf(LeafWidget::Icon(icon))
    }

    pub fn button(button: Button<Msg>) -> Self {
        Self::leaf(LeafWidget::Button(button))
    }

    pub fn icon_button(button: IconButton<Msg>) -> Self {
        Self::leaf(LeafWidget::IconButton(button))
    }

    pub fn chip(chip: Chip<Msg>) -> Self {
        Self::leaf(LeafWidget::Chip(chip))
    }

    pub fn divider(divider: Divider) -> Self {
        Self::leaf(LeafWidget::Divider(divider))
    }

    pub fn slider(slider: crate::widgets::Slider<Msg>) -> Self {
        Self::leaf(LeafWidget::Slider(slider))
    }

    pub fn badge(badge: crate::widgets::Badge) -> Self {
        Self::leaf(LeafWidget::Badge(badge))
    }

    pub fn search_field(field: crate::widgets::SearchField) -> Self {
        Self::leaf(LeafWidget::SearchField(field))
    }

    pub fn diagram(diagram: crate::widgets::Diagram) -> Self {
        Self::leaf(LeafWidget::Diagram(diagram))
    }

    pub fn logo(logo: crate::widgets::Logo) -> Self {
        Self::leaf(LeafWidget::Logo(logo))
    }

    pub fn indicator(indicator: crate::widgets::Indicator) -> Self {
        Self::leaf(LeafWidget::Indicator(indicator))
    }

    pub fn avatar(avatar: crate::widgets::Avatar) -> Self {
        Self::leaf(LeafWidget::Avatar(avatar))
    }

    pub fn app_logo(logo: crate::widgets::AppLogoView) -> Self {
        Self::leaf(LeafWidget::AppLogo(logo))
    }

    pub fn scrollbar(scrollbar: Scrollbar<Msg>) -> Self {
        Self::leaf(LeafWidget::Scrollbar(scrollbar))
    }

    pub fn custom(widget: Arc<dyn CustomWidget>) -> Self {
        Self::leaf(LeafWidget::Custom(Custom(widget)))
    }

    fn interaction_mut(&mut self) -> &mut Interaction<Msg> {
        self.interaction.get_or_insert_with(Box::default)
    }

    /// Primary click (or Enter/Space while focused).
    pub fn on_click(mut self, msg: Msg) -> Self {
        self.interaction_mut().click = Some(msg);
        self
    }

    pub fn on_double_click(mut self, msg: Msg) -> Self {
        self.interaction_mut().double_click = Some(msg);
        self
    }

    pub fn on_long_press(mut self, msg: Msg) -> Self {
        self.interaction_mut().long_press = Some(msg);
        self
    }

    /// Right-button click.
    pub fn on_secondary(mut self, msg: Msg) -> Self {
        self.interaction_mut().secondary = Some(msg);
        self
    }

    /// Middle-button click.
    pub fn on_middle(mut self, msg: Msg) -> Self {
        self.interaction_mut().middle = Some(msg);
        self
    }

    /// Middle-button click delivering node-local logical coordinates.
    pub fn on_middle_at(mut self, f: fn(Point) -> Msg) -> Self {
        self.interaction_mut().middle_at = Some(f);
        self
    }

    /// Observe the retained scroll offset after the user scrolls this view.
    pub fn on_scroll_position(mut self, report: fn(f32) -> Msg) -> Self {
        self.interaction_mut().scroll_position = Some(report);
        self
    }

    /// One wheel notch up (`up`) or down (`down`) over this node or any
    /// descendant that does not handle the wheel itself.
    pub fn on_scroll(mut self, up: Msg, down: Msg) -> Self {
        let interaction = self.interaction_mut();
        interaction.scroll_up = Some(up);
        interaction.scroll_down = Some(down);
        self
    }

    /// One wheel notch up (`up`) or down (`down`) delivering node-local
    /// logical coordinates.
    pub fn on_scroll_at(mut self, up: fn(Point) -> Msg, down: fn(Point) -> Msg) -> Self {
        let interaction = self.interaction_mut();
        interaction.scroll_up_at = Some(up);
        interaction.scroll_down_at = Some(down);
        self
    }

    /// `enter` when the pointer moves onto this node (or a descendant),
    /// `leave` when it moves off.
    pub fn on_hover(mut self, enter: Msg, leave: Msg) -> Self {
        self.interaction_mut().hover = Some((enter, leave));
        self
    }

    /// A primary press that travels past [`crate::event::SWIPE_SLOP_PX`]
    /// before release sends `swipe(dx, dy)` instead of the click.
    pub fn on_swipe(mut self, swipe: fn(f32, f32) -> Msg) -> Self {
        self.interaction_mut().swipe = Some(swipe);
        self
    }

    /// `msg` on a primary-button press, before any click or drag. With
    /// [`Self::on_pointer_drag`] this says which item a drag started on.
    pub fn on_press(mut self, msg: Msg) -> Self {
        self.interaction_mut().press = Some(msg);
        self
    }

    /// Primary-button press delivering node-local logical coordinates.
    pub fn on_pointer_down(mut self, f: fn(Point) -> Msg) -> Self {
        self.interaction_mut().pointer_down = Some(f);
        self
    }

    /// Primary-button drag delivering node-local logical coordinates.
    pub fn on_pointer_drag(mut self, f: fn(Point) -> Msg) -> Self {
        self.interaction_mut().pointer_drag = Some(f);
        self
    }

    /// Primary-button release delivering node-local logical coordinates.
    /// A text editor's presses and drags, wrapped by one message.
    pub(crate) fn on_editor_pointer(mut self, f: fn(crate::widgets::EditorPointer) -> Msg) -> Self {
        self.interaction_mut().editor_pointer = Some(f);
        self
    }

    pub fn on_pointer_up(mut self, f: fn(Point) -> Msg) -> Self {
        self.interaction_mut().pointer_up = Some(f);
        self
    }

    /// Right-button click delivering surface-local logical coordinates.
    pub fn on_secondary_at(mut self, f: fn(Point) -> Msg) -> Self {
        self.interaction_mut().secondary_at = Some(f);
        self
    }

    /// Long-press delivering surface-local logical coordinates.
    pub fn on_long_press_at(mut self, f: fn(Point) -> Msg) -> Self {
        self.interaction_mut().long_press_at = Some(f);
        self
    }

    /// Overrides this node's accessible role, label, and description, and
    /// marks it (with its subtree) `Private` or `Secret`
    /// (`plan/accessibility.md`).
    pub fn semantics(mut self, semantics: Semantics) -> Self {
        self.semantics = Some(Box::new(semantics));
        self
    }

    /// Marks this node and its subtree [`crate::a11y::Sensitivity::Private`],
    /// keeping any other overrides: the agent never sees it. A root marked
    /// so makes the whole window private (L2).
    pub fn person_only(mut self) -> Self {
        let mut semantics = self.semantics.take().map_or_else(Semantics::new, |s| *s);
        semantics.sensitivity = crate::a11y::Sensitivity::Private;
        self.semantics = Some(Box::new(semantics));
        self
    }

    /// Gives a control that shows no text of its own (a switch, a slider,
    /// a text field, any custom widget) `name` as its accessible label,
    /// taken from the row or caption beside it, so a screen reader says
    /// "Bluetooth, toggle, on" rather than "toggle, on". A control that
    /// already has a label, or that has its own text (a button), keeps it.
    pub fn named(mut self, name: &str) -> Self {
        let textless = matches!(
            self.kind,
            NodeKind::Leaf(LeafWidget::Slider(_) | LeafWidget::Custom(_))
        );
        if !textless || name.is_empty() {
            return self;
        }
        let semantics = self.semantics.get_or_insert_with(Default::default);
        if semantics.label.is_none() {
            semantics.label = Some(name.to_owned());
        }
        self
    }

    pub fn key(mut self, id: impl Into<WidgetId>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Positions a child relative to its parent stack's content origin.
    pub fn stack_position(mut self, point: Point) -> Self {
        self.layout.stack_position = Some(point);
        self
    }

    pub fn layout(mut self, style: LayoutStyle) -> Self {
        self.layout = style;
        self
    }

    pub fn width(mut self, width: Dimension) -> Self {
        self.layout.width = width;
        self
    }

    pub fn height(mut self, height: Dimension) -> Self {
        self.layout.height = height;
        self
    }

    pub fn width_px(mut self, px: f32) -> Self {
        self.layout.width = Dimension::Px(px);
        self
    }

    pub fn height_px(mut self, px: f32) -> Self {
        self.layout.height = Dimension::Px(px);
        self
    }

    pub fn fill_width(mut self) -> Self {
        self.layout.width = Dimension::Fill;
        self
    }

    pub fn fill_height(mut self) -> Self {
        self.layout.height = Dimension::Fill;
        self
    }

    pub fn padding(mut self, padding: Insets) -> Self {
        self.layout.padding = padding;
        self
    }

    pub fn grow(mut self, grow: f32) -> Self {
        self.layout.grow = grow.max(0.0);
        self
    }

    pub fn align_self(mut self, align: crate::layout::Align) -> Self {
        self.layout.align_self = Some(align);
        self
    }

    pub fn glass(mut self, surface: WidgetGlass) -> Self {
        self.surface = surface;
        if let NodeKind::Container(ContainerKind::Box(ref mut props)) = self.kind {
            props.glass = surface;
        }
        self
    }

    pub fn with_glass(self, surface: WidgetGlass) -> Self {
        self.glass(surface)
    }
}

impl<Msg> From<Row<Msg>> for Node<Msg> {
    fn from(v: Row<Msg>) -> Self {
        v.node()
    }
}
impl<Msg> From<Column<Msg>> for Node<Msg> {
    fn from(v: Column<Msg>) -> Self {
        v.node()
    }
}
impl<Msg> From<Grid<Msg>> for Node<Msg> {
    fn from(v: Grid<Msg>) -> Self {
        Self::grid(v)
    }
}
impl<Msg> From<Stack<Msg>> for Node<Msg> {
    fn from(v: Stack<Msg>) -> Self {
        Self::stack(v)
    }
}
impl<Msg> From<Scroll<Msg>> for Node<Msg> {
    fn from(v: Scroll<Msg>) -> Self {
        Self::scroll(v)
    }
}
impl<Msg> From<PanelBox<Msg>> for Node<Msg> {
    fn from(v: PanelBox<Msg>) -> Self {
        Self::panel_box(v)
    }
}
impl<Msg> From<Label> for Node<Msg> {
    fn from(v: Label) -> Self {
        Self::label(v)
    }
}
impl<Msg> From<Icon> for Node<Msg> {
    fn from(v: Icon) -> Self {
        Self::icon(v)
    }
}
impl<Msg> From<Button<Msg>> for Node<Msg> {
    fn from(v: Button<Msg>) -> Self {
        Self::button(v)
    }
}
impl<Msg> From<IconButton<Msg>> for Node<Msg> {
    fn from(v: IconButton<Msg>) -> Self {
        Self::icon_button(v)
    }
}
impl<Msg> From<Chip<Msg>> for Node<Msg> {
    fn from(v: Chip<Msg>) -> Self {
        Self::chip(v)
    }
}
impl<Msg> From<Divider> for Node<Msg> {
    fn from(v: Divider) -> Self {
        Self::divider(v)
    }
}

/// Retained per-node interaction & scroll state preserved across `view()` diffs.
#[derive(Clone, Debug)]
pub struct WidgetState {
    pub hovered: bool,
    pub pressed: bool,
    pub focused: bool,
    pub focus_visible: bool,
    pub scroll_offset: f32,
    pub(crate) scroll_arranged_offset: f32,
    pub(crate) scroll_reveal: Option<(f32, f32)>,
    pub scroll_content_extent: f32,
    pub scroll_viewport_extent: f32,
    pub scrollbar_opacity: Tween,
    pub scrollbar_hide_at: Option<Instant>,
    pub scrollbar_pending_reveal: bool,
    pub scrollbar_hovered: bool,
    pub scrollbar_pressed: bool,
}

impl Default for WidgetState {
    fn default() -> Self {
        Self {
            hovered: false,
            pressed: false,
            focused: false,
            focus_visible: false,
            scroll_offset: 0.0,
            scroll_arranged_offset: 0.0,
            scroll_reveal: None,
            scroll_content_extent: 0.0,
            scroll_viewport_extent: 0.0,
            scrollbar_opacity: Tween::settled(0.0),
            scrollbar_hide_at: None,
            scrollbar_pending_reveal: false,
            scrollbar_hovered: false,
            scrollbar_pressed: false,
        }
    }
}

pub(crate) type TextStyleCacheKey = (u8, u32, u8, u8, u8, u16, bool, bool, u32);
pub(crate) type TextCacheKey = (TextStyleCacheKey, u16, Option<i32>);

#[derive(Clone, Debug)]
pub(crate) struct CachedText {
    pub text: String,
    pub key: TextCacheKey,
    pub layout: TextLayout,
}

impl CachedText {
    /// Whether laying the same text out for `key` would give this layout.
    /// Measuring offers a label its column's width and painting only the
    /// width it took, which breaks and ellipsizes lines at the same places.
    pub(crate) fn fits(&self, key: TextCacheKey) -> bool {
        let (style, scale, width) = self.key;
        if (style, scale) != (key.0, key.1) {
            return false;
        }
        if width == key.2 {
            return true;
        }
        let (from, to) = (width.unwrap_or(i32::MAX), key.2.unwrap_or(i32::MAX));
        // A clamped line without a width bound gets its ellipsis differently.
        let bounded = from != i32::MAX && to != i32::MAX;
        (bounded || !self.layout.truncated) && (self.layout.width_px..=from).contains(&to)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CachedMeasure {
    pub constraints: Constraints,
    pub scale: Scale,
    pub breakpoint: Breakpoint,
    pub text_scale_bits: u32,
    pub bold_text: bool,
    pub size: Size,
}

/// Retained node inside [`Tree`].
#[derive(Clone, Debug)]
pub struct RetainedNode<Msg> {
    pub id: WidgetId,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub layout: LayoutStyle,
    pub surface: WidgetGlass,
    pub theme_side: Option<Side>,
    pub kind: NodeKind<Msg>,
    pub state: WidgetState,
    pub dirty: DirtyFlags,
    pub(crate) cached_measure: Option<CachedMeasure>,
    pub cached_rect: Rect,
    pub prev_rect: Option<Rect>,
    pub(crate) cached_text: Option<CachedText>,
    pub(crate) interaction: Option<Box<Interaction<Msg>>>,
    pub(crate) semantics: Option<Box<Semantics>>,
}

impl<Msg: Clone> RetainedNode<Msg> {
    /// The node's pointer messages: its own entries over its leaf's.
    pub fn interaction(&self) -> Interaction<Msg> {
        self.with_interaction(Interaction::clone)
    }

    /// Runs `f` on the node's pointer messages without cloning them, except
    /// for the few leaf widgets that carry their own (buttons, chips,
    /// sliders, scrollbars), whose entries are merged first.
    pub fn with_interaction<R>(&self, f: impl FnOnce(&Interaction<Msg>) -> R) -> R {
        let leaf = match &self.kind {
            NodeKind::Leaf(leaf) if leaf.has_interaction() => Some(leaf.interaction()),
            _ => None,
        };
        match (&self.interaction, leaf) {
            (Some(own), None) => f(own),
            (None, None) => f(&Interaction::default()),
            (Some(own), Some(leaf)) => f(&own.over(leaf)),
            (None, Some(leaf)) => f(&leaf),
        }
    }
}

impl<Msg> RetainedNode<Msg> {
    /// The app's accessibility overrides for this node.
    pub fn semantics(&self) -> Option<&Semantics> {
        self.semantics.as_deref()
    }

    pub fn surface_radius(&self) -> f32 {
        match &self.kind {
            NodeKind::Container(ContainerKind::Box(props)) => props.radii.max_radius(),
            NodeKind::Leaf(LeafWidget::Button(_)) | NodeKind::Leaf(LeafWidget::IconButton(_)) => {
                10.0
            }
            NodeKind::Leaf(LeafWidget::Chip(_)) => self.cached_rect.height * 0.5,
            _ => 0.0,
        }
    }

    pub fn is_focusable(&self) -> bool {
        let own_click = self
            .interaction
            .as_ref()
            .is_some_and(|interaction| interaction.click.is_some());
        own_click
            || match &self.kind {
                NodeKind::Leaf(leaf) => leaf.is_interactive(),
                NodeKind::Container(_) => false,
            }
    }

    /// Whether pointer hit-testing stops at this node.
    pub(crate) fn is_hit_target(&self) -> bool {
        if let NodeKind::Leaf(LeafWidget::Scrollbar(s)) = &self.kind {
            return s.on_scroll_to.is_some()
                && s.has_overflow()
                && (self.state.scrollbar_opacity.to > 0.01
                    || self.state.scrollbar_hide_at.is_some()
                    || self.state.pressed
                    || self.state.scrollbar_pending_reveal);
        }
        self.interaction.is_some()
            || matches!(&self.kind, NodeKind::Leaf(leaf) if leaf.is_interactive())
    }

    /// Whether visual output can change when `state.hovered` or
    /// `state.pressed` flips. Containers like the full-screen desktop
    /// background receive pointer hit-tests without painting hover chrome;
    /// skipping paint-dirty on them avoids full-screen recommits on pointer
    /// enter/leave.
    fn paints_pointer_state(&self) -> bool {
        match &self.kind {
            NodeKind::Leaf(
                LeafWidget::Button(_)
                | LeafWidget::IconButton(_)
                | LeafWidget::Chip(_)
                | LeafWidget::Scrollbar(_)
                | LeafWidget::Custom(_),
            ) => true,
            NodeKind::Container(ContainerKind::Box(props)) => props.press.is_some(),
            _ => false,
        }
    }

    /// Whether the node draws anything besides its children.
    pub(crate) fn paints(&self) -> bool {
        match &self.kind {
            _ if self.surface != WidgetGlass::None => true,
            NodeKind::Leaf(_) => true,
            NodeKind::Container(ContainerKind::Box(props)) => {
                props.background.is_some()
                    || props.border.is_some()
                    || props.press.is_some()
                    || props.shimmer.is_some()
            }
            NodeKind::Container(ContainerKind::Scroll(_)) => true,
            NodeKind::Container(_) => false,
        }
    }

    /// Everything the node and its children may draw in, for skipping it.
    /// Generous: a child's shadow and focus ring reach out of the node, and
    /// the ink of a glyph a little out of its line.
    pub(crate) fn draw_bounds(&self) -> Rect {
        const INK: f32 = 4.0;
        const SHADOW: f32 =
            (GLASS_SHADOW_BLUR as i32 + GLASS_SHADOW_OFFSET.0 + GLASS_SHADOW_OFFSET.1) as f32;
        let bounds = self.paint_bounds();
        match &self.kind {
            _ if bounds.is_empty() => bounds,
            NodeKind::Leaf(_) => bounds.outset(INK),
            NodeKind::Container(ContainerKind::Scroll(_)) => bounds,
            NodeKind::Container(ContainerKind::Box(_)) if self.paints() => bounds,
            NodeKind::Container(_) => bounds.outset(SHADOW),
        }
    }

    /// Bounding box in logical pixels covering both the widget and any overflow
    /// chrome (keyboard focus ring or floating glass drop shadow).
    pub fn paint_bounds(&self) -> Rect {
        if self.cached_rect.is_empty() {
            return Rect::ZERO;
        }
        let mut rect = self.cached_rect;
        let focusable = match &self.kind {
            NodeKind::Leaf(LeafWidget::Button(b)) => !b.disabled,
            NodeKind::Leaf(LeafWidget::IconButton(b)) => !b.disabled,
            NodeKind::Leaf(LeafWidget::Chip(c)) => !c.disabled,
            NodeKind::Container(ContainerKind::Box(props)) => props.press.is_some(),
            _ => false,
        };
        if focusable {
            rect = rect.outset(FOCUS_RING_OFFSET + FOCUS_RING_WIDTH);
        }
        if self.surface.is_floating() {
            let b = GLASS_SHADOW_BLUR as f32;
            let ox = GLASS_SHADOW_OFFSET.0 as f32;
            let oy = GLASS_SHADOW_OFFSET.1 as f32;
            let shadow_rect = Rect::new(
                self.cached_rect.x + ox - b,
                self.cached_rect.y + oy - b,
                self.cached_rect.width + b * 2.0,
                self.cached_rect.height + b * 2.0,
            );
            rect = rect.union(shadow_rect);
        }
        rect
    }
}

/// Retained widget tree arena with incremental diffing and damage tracking.
#[derive(Debug)]
pub struct Tree<Msg> {
    pub(crate) nodes: Vec<Option<RetainedNode<Msg>>>,
    free: Vec<usize>,
    id_to_index: HashMap<WidgetId, usize, crystal_renderer::FastHash>,
    pub(crate) root: Option<usize>,
    pub(crate) pending_damage: Vec<Rect>,
    /// Set while the frame may be drawn by moving pixels: the same damage
    /// without what only scrolled.
    scroll: Option<ScrollMove>,
    pub(crate) measure_reuses: u64,
    pub(crate) measure_computes: u64,
    /// Bumped whenever reconciliation or focus changes what the tree shows
    /// (not on hover, press, or animation ticks).
    semantic_revision: u64,
}

impl<Msg> Default for Tree<Msg> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Msg> Tree<Msg> {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            free: Vec::new(),
            id_to_index: HashMap::default(),
            root: None,
            pending_damage: Vec::new(),
            scroll: None,
            measure_reuses: 0,
            measure_computes: 0,
            semantic_revision: 0,
        }
    }

    /// A counter that moves whenever a `view()` rebuild or a focus change
    /// altered the tree's content; the accessibility export reports it as
    /// the snapshot generation and the runner compares it to decide whether
    /// a committed frame changed anything a reader could see.
    pub fn semantic_revision(&self) -> u64 {
        self.semantic_revision
    }

    fn bump_semantic_revision(&mut self) {
        self.semantic_revision = self.semantic_revision.wrapping_add(1);
    }

    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    pub fn node(&self, index: usize) -> Option<&RetainedNode<Msg>> {
        self.nodes.get(index).and_then(|n| n.as_ref())
    }

    pub fn node_mut(&mut self, index: usize) -> Option<&mut RetainedNode<Msg>> {
        self.nodes.get_mut(index).and_then(|n| n.as_mut())
    }

    pub fn index_of(&self, id: WidgetId) -> Option<usize> {
        self.id_to_index.get(&id).copied()
    }

    pub fn contains(&self, id: WidgetId) -> bool {
        self.id_to_index.contains_key(&id)
    }

    pub fn rect_of(&self, id: WidgetId) -> Option<Rect> {
        let idx = *self.id_to_index.get(&id)?;
        Some(self.node(idx)?.cached_rect)
    }

    pub fn push_damage_rect(&mut self, rect: Rect) {
        if !rect.is_empty() {
            self.pending_damage.push(rect);
            if let Some(scroll) = &mut self.scroll {
                scroll.damage.push(rect);
            }
        }
    }

    /// Notes that view `idx` is about to scroll.
    fn note_scroll(&mut self, idx: usize) {
        let Some(node) = self.node(idx) else {
            return;
        };
        let (view, from) = (node.id, node.state.scroll_arranged_offset);
        match &mut self.scroll {
            Some(scroll) => scroll.spoiled |= scroll.view != view,
            None => {
                self.scroll = Some(ScrollMove {
                    view,
                    from,
                    damage: self.pending_damage.clone(),
                    by: None,
                    content: None,
                    spoiled: false,
                });
            }
        }
    }

    /// Notes that the content of leaf `idx` scrolled.
    fn note_moved(&mut self, idx: usize, moved: Moved) {
        let Some((view, rect)) = self.node(idx).map(|node| (node.id, node.cached_rect)) else {
            return;
        };
        let shown = moved.damage;
        let shown = Rect::new(
            rect.x + shown.x,
            rect.y + shown.y,
            shown.width,
            shown.height,
        );
        let other = self.scroll.take();
        let damage = self.pending_damage.clone();
        self.mark_paint_dirty_rects(idx, &[shown.intersect(rect).unwrap_or(rect)]);
        self.scroll = Some(ScrollMove {
            view,
            from: 0.0,
            damage,
            by: Some(moved.by),
            content: Some(moved),
            spoiled: other.is_some(),
        });
    }

    /// Called when a scroll view is arranged at `offset`, before its
    /// content. Returns whether that is the view [`Self::take_scroll`] will
    /// report.
    pub(crate) fn begin_shift(&mut self, idx: usize, offset: f32, scale: Scale) -> bool {
        let Some(node) = self.node(idx) else {
            return false;
        };
        let (view, rect) = (node.id, node.cached_rect);
        let vertical = matches!(Self::scroll_axis(node), Some(Axis::Vertical));
        let Some(scroll) = self.scroll.as_mut().filter(|scroll| scroll.view == view) else {
            return false;
        };
        let pixels = scale.to_physical_f32(scroll.from - offset);
        let whole = pixels.round();
        if (pixels - whole).abs() > 0.01 || scroll.by.is_some() {
            scroll.spoiled = true;
        }
        let by = if vertical {
            (0, whole as i32)
        } else {
            (whole as i32, 0)
        };
        scroll.by = Some(by);
        // What changed before now is where the content was.
        let (dx, dy) = scale.to_logical_shift(by);
        let stale: Vec<Rect> = scroll
            .damage
            .iter()
            .filter(|damage| damage.intersect(rect).is_some())
            .map(|damage| Rect::new(damage.x + dx, damage.y + dy, damage.width, damage.height))
            .collect();
        scroll.damage.extend(stale);
        true
    }

    /// Damages a node arranged from `before` to `after`. In the content of a
    /// `shifted` view, one that only moved with it is left to the shift.
    pub(crate) fn push_moved(
        &mut self,
        before: Rect,
        after: Rect,
        paints: bool,
        shifted: bool,
        scale: Scale,
    ) {
        if !before.is_empty() {
            self.pending_damage.push(before);
        }
        if !after.is_empty() {
            self.pending_damage.push(after);
        }
        let Some(scroll) = self.scroll.as_mut().filter(|_| paints) else {
            return;
        };
        let mut stale = Rect::ZERO;
        if let Some(by) = scroll.by.filter(|_| !before.is_empty()) {
            let (from, to) = (
                scale.to_physical_rect(before),
                scale.to_physical_rect(after),
            );
            if shifted
                && (from.x + by.0, from.y + by.1) == (to.x, to.y)
                && (from.width, from.height) == (to.width, to.height)
            {
                return;
            }
            // Its old pixels move with the view, also those drawn over it.
            let (dx, dy) = scale.to_logical_shift(by);
            stale = Rect::new(before.x + dx, before.y + dy, before.width, before.height);
        }
        let changed = [before, stale, after];
        scroll
            .damage
            .extend(changed.iter().filter(|rect| !rect.is_empty()));
    }

    /// Notes a change that the scrolled frame's damage does not tell.
    pub(crate) fn spoil_shift(&mut self) {
        if let Some(scroll) = self.scroll.as_mut().filter(|s| s.by != Some((0, 0))) {
            scroll.spoiled = true;
        }
    }

    /// Damages where a node was. One that `paints` nothing itself leaves the
    /// scrolled frame's damage to its children.
    fn push_own_damage(&mut self, bounds: Rect, paints: bool) {
        if paints {
            self.push_damage_rect(bounds);
        } else if !bounds.is_empty() {
            self.pending_damage.push(bounds);
        }
    }

    /// Damages the thumb of the scroll view `idx`: how much of its content
    /// shows, or which part, changed.
    pub(crate) fn mark_thumb_moved(&mut self, idx: usize) {
        if let Some(node) = self.node(idx)
            && let Some(axis) = Self::scroll_axis(node)
        {
            self.push_damage_rect(Self::scrollbar_strip(node.cached_rect, axis));
        }
    }

    /// The edge of a scroll view at `rect` that holds its thumb.
    pub(crate) fn scrollbar_strip(rect: Rect, axis: Axis) -> Rect {
        match axis {
            Axis::Vertical => Rect::new(
                rect.right() - SCROLLBAR_HIT_WIDTH,
                rect.y,
                SCROLLBAR_HIT_WIDTH,
                rect.height,
            ),
            Axis::Horizontal => Rect::new(
                rect.x,
                rect.bottom() - SCROLLBAR_HIT_WIDTH,
                rect.width,
                SCROLLBAR_HIT_WIDTH,
            ),
        }
    }

    /// Whether a view scrolled since the last frame.
    pub(crate) fn scrolled(&self) -> bool {
        self.scroll.is_some()
    }

    pub(crate) fn take_scroll(&mut self) -> Option<ScrollMove> {
        self.scroll.take()
    }

    pub fn take_damage(&mut self) -> Vec<Rect> {
        std::mem::take(&mut self.pending_damage)
    }

    pub fn has_layout_dirty(&self) -> bool {
        self.root
            .and_then(|r| self.node(r))
            .is_some_and(|n| n.dirty.intersects(DirtyFlags::ANY_LAYOUT))
    }

    pub fn has_paint_dirty(&self) -> bool {
        self.root.and_then(|r| self.node(r)).is_some_and(|n| {
            n.dirty
                .intersects(DirtyFlags::PAINT | DirtyFlags::SUBTREE_PAINT)
        })
    }

    pub fn clear_paint_flags(&mut self) {
        for slot in self.nodes.iter_mut().flatten() {
            slot.dirty
                .remove(DirtyFlags::PAINT | DirtyFlags::SUBTREE_PAINT);
        }
    }

    /// Marks `idx` and all its ancestors for layout re-evaluation (clearing
    /// cached measurements along the ancestor chain) and paint invalidation.
    pub fn mark_layout_dirty(&mut self, idx: usize) {
        let bounds = self.mark_layout(idx);
        self.push_damage_rect(bounds);
    }

    /// [`Self::mark_layout_dirty`] for the caller to damage what it returns.
    fn mark_layout(&mut self, idx: usize) -> Rect {
        let Some(node) = self.node_mut(idx) else {
            return Rect::ZERO;
        };
        node.dirty.insert(DirtyFlags::LAYOUT | DirtyFlags::PAINT);
        node.cached_measure = None;
        let bounds = node.paint_bounds();
        let mut cursor = node.parent;
        while let Some(parent_idx) = cursor {
            let Some(parent) = self.node_mut(parent_idx) else {
                break;
            };
            parent
                .dirty
                .insert(DirtyFlags::SUBTREE_LAYOUT | DirtyFlags::SUBTREE_PAINT);
            parent.cached_measure = None;
            cursor = parent.parent;
        }
        bounds
    }

    /// Marks `idx` for repaint of specific logical `rects` only and propagates
    /// `SUBTREE_PAINT` to ancestors without invalidating layout.
    pub fn mark_paint_dirty_rects(&mut self, idx: usize, rects: &[Rect]) {
        let mut any = false;
        for &rect in rects {
            if !rect.is_empty() {
                self.push_damage_rect(rect);
                any = true;
            }
        }
        if !any {
            return;
        }
        let Some(node) = self.node_mut(idx) else {
            return;
        };
        node.dirty.insert(DirtyFlags::PAINT);
        let mut cursor = node.parent;
        while let Some(parent_idx) = cursor {
            let Some(parent) = self.node_mut(parent_idx) else {
                break;
            };
            if parent.dirty.contains(DirtyFlags::SUBTREE_PAINT) {
                break;
            }
            parent.dirty.insert(DirtyFlags::SUBTREE_PAINT);
            cursor = parent.parent;
        }
    }

    /// Marks `idx` for repaint and propagates `SUBTREE_PAINT` to ancestors
    /// without invalidating any layout cache.
    pub fn mark_paint_dirty(&mut self, idx: usize) {
        let Some(node) = self.node_mut(idx) else {
            return;
        };
        node.dirty.insert(DirtyFlags::PAINT);
        let bounds = node.paint_bounds();
        let mut cursor = node.parent;
        while let Some(parent_idx) = cursor {
            let Some(parent) = self.node_mut(parent_idx) else {
                break;
            };
            if parent.dirty.contains(DirtyFlags::SUBTREE_PAINT) {
                break;
            }
            parent.dirty.insert(DirtyFlags::SUBTREE_PAINT);
            cursor = parent.parent;
        }
        self.push_damage_rect(bounds);
    }

    /// Marks every retained node paint dirty (e.g. after a `crystal_theme_v1`
    /// change) without invalidating layout.
    pub fn mark_all_paint_dirty(&mut self) {
        let mut root_bounds = Rect::ZERO;
        for (idx, slot) in self.nodes.iter_mut().enumerate() {
            if let Some(node) = slot {
                node.dirty
                    .insert(DirtyFlags::PAINT | DirtyFlags::SUBTREE_PAINT);
                if Some(idx) == self.root {
                    root_bounds = node.paint_bounds();
                }
            }
        }
        self.push_damage_rect(root_bounds);
    }

    /// Marks every retained node layout + paint dirty (e.g. DPI scale,
    /// breakpoint, or accessibility text scale change).
    pub fn mark_all_layout_dirty(&mut self) {
        let mut root_bounds = Rect::ZERO;
        for (idx, slot) in self.nodes.iter_mut().enumerate() {
            if let Some(node) = slot {
                node.dirty.insert(
                    DirtyFlags::LAYOUT
                        | DirtyFlags::SUBTREE_LAYOUT
                        | DirtyFlags::PAINT
                        | DirtyFlags::SUBTREE_PAINT,
                );
                node.cached_measure = None;
                node.cached_text = None;
                if Some(idx) == self.root {
                    root_bounds = node.paint_bounds();
                }
            }
        }
        self.push_damage_rect(root_bounds);
    }

    /// Reconciles a newly built `view()` tree against the retained tree,
    /// matching nodes by explicit `.key(...)` or deterministic structural IDs.
    pub fn reconcile(&mut self, root_node: Node<Msg>) {
        let mut used_indices = HashSet::with_capacity(self.id_to_index.len().max(16));
        let new_root =
            self.reconcile_node(root_node, None, WidgetId::ROOT, 0, false, &mut used_indices);
        self.root = Some(new_root);

        // Reclaim any nodes that are no longer in the reconciled tree.
        let mut to_remove = Vec::new();
        for (idx, slot) in self.nodes.iter().enumerate() {
            if slot.is_some() && !used_indices.contains(&idx) {
                to_remove.push(idx);
            }
        }
        if !to_remove.is_empty() {
            self.bump_semantic_revision();
        }
        for idx in to_remove {
            if let Some(removed) = self.nodes[idx].take() {
                self.id_to_index.remove(&removed.id);
                self.push_own_damage(removed.paint_bounds(), removed.paints());
                self.free.push(idx);
            }
        }
    }

    /// `secret`: an ancestor is [`crate::a11y::Sensitivity::Secret`]. Inside
    /// secret content (that, or a masked editor) only structure changes move
    /// the semantic revision: text, caret, and repaints there would reveal
    /// keystroke counts and timing through `changed` (M5).
    fn reconcile_node(
        &mut self,
        decl: Node<Msg>,
        parent_idx: Option<usize>,
        parent_id: WidgetId,
        child_index: usize,
        secret: bool,
        used_indices: &mut HashSet<usize>,
    ) -> usize {
        let mut id = decl
            .id
            .unwrap_or_else(|| WidgetId::structural(parent_id, child_index, decl.kind.tag()));
        // A key already taken in this pass would alias two nodes' state: the
        // second gets its own id under the first, and debug builds say so.
        if self
            .id_to_index
            .get(&id)
            .is_some_and(|idx| used_indices.contains(idx))
        {
            #[cfg(debug_assertions)]
            eprintln!("crystal-ui: duplicate widget key {id:?} under {parent_id:?}");
            id = WidgetId::structural(id, child_index, decl.kind.tag());
        }
        let secret = secret
            || decl
                .semantics
                .as_ref()
                .is_some_and(|s| s.sensitivity == crate::a11y::Sensitivity::Secret);
        let masked = matches!(
            &decl.kind,
            NodeKind::Leaf(LeafWidget::Custom(custom)) if crate::widgets::editor_masked(custom.0.as_ref())
        );

        let existing_idx = self
            .id_to_index
            .get(&id)
            .copied()
            .filter(|idx| !used_indices.contains(idx));

        if let Some(idx) = existing_idx {
            used_indices.insert(idx);
            let old_children = {
                let slot = self.nodes[idx]
                    .as_mut()
                    .expect("reconciled node slot exists");
                slot.parent = parent_idx;
                std::mem::take(&mut slot.children)
            };

            let mut new_children = Vec::with_capacity(decl.children.len());
            for (c_idx, child_decl) in decl.children.into_iter().enumerate() {
                let child_slot =
                    self.reconcile_node(child_decl, Some(idx), id, c_idx, secret, used_indices);
                new_children.push(child_slot);
            }
            let children_changed = old_children != new_children;
            if let Some(slot) = self.node(idx)
                && slot.surface != decl.surface
            {
                // A shadow may go, which reaches further than what stays.
                self.push_damage_rect(slot.paint_bounds());
            }

            let (needs_layout, needs_paint, partial_damage, moved, semantics_changed) = {
                let slot = self.nodes[idx]
                    .as_mut()
                    .expect("reconciled node slot exists");
                slot.children = new_children;

                let mut layout_dirty = children_changed || slot.layout != decl.layout;
                let mut paint_dirty =
                    slot.surface != decl.surface || slot.theme_side != decl.theme_side;
                let mut partial_damage = Vec::new();
                let mut moved = None;

                match (&mut slot.kind, decl.kind) {
                    (NodeKind::Container(old_c), NodeKind::Container(new_c)) => {
                        match old_c.diff(&new_c) {
                            LeafDiff::Layout => {
                                layout_dirty = true;
                                paint_dirty = true;
                            }
                            LeafDiff::PaintOnly => {
                                paint_dirty = true;
                            }
                            LeafDiff::None => {}
                        }
                        *old_c = new_c;
                    }
                    (
                        NodeKind::Leaf(LeafWidget::Custom(old_c)),
                        NodeKind::Leaf(LeafWidget::Custom(new_c)),
                    ) => {
                        let diff = if old_c.0.tag() != new_c.0.tag() {
                            CustomDiff::Layout
                        } else {
                            old_c.0.diff(new_c.0.as_ref(), slot.cached_rect)
                        };
                        match diff {
                            CustomDiff::None => {}
                            CustomDiff::Moved(change) => moved = Some(change),
                            CustomDiff::PaintAll => {
                                paint_dirty = true;
                            }
                            CustomDiff::Layout => {
                                layout_dirty = true;
                                paint_dirty = true;
                                slot.cached_text = None;
                            }
                            CustomDiff::Damage(local_rects) => {
                                let origin = slot.cached_rect.origin();
                                for r in local_rects {
                                    let global = Rect::new(
                                        origin.x + r.x,
                                        origin.y + r.y,
                                        r.width,
                                        r.height,
                                    );
                                    if let Some(clipped) = global.intersect(slot.cached_rect)
                                        && !clipped.is_empty()
                                    {
                                        partial_damage.push(clipped);
                                    }
                                }
                            }
                        }
                        *old_c = new_c;
                    }
                    (NodeKind::Leaf(old_l), NodeKind::Leaf(new_l)) => {
                        if let (LeafWidget::Scrollbar(old_s), LeafWidget::Scrollbar(new_s)) =
                            (&*old_l, &new_l)
                            && new_s.activity_seq != old_s.activity_seq
                            && new_s.has_overflow()
                        {
                            slot.state.scrollbar_pending_reveal = true;
                            paint_dirty = true;
                        }
                        match old_l.diff(&new_l) {
                            Some(LeafDiff::Layout) => {
                                layout_dirty = true;
                                paint_dirty = true;
                                slot.cached_text = None;
                            }
                            Some(LeafDiff::PaintOnly) => {
                                paint_dirty = true;
                            }
                            Some(LeafDiff::None) => {}
                            None => {
                                // Different leaf widget type under the same id.
                                layout_dirty = true;
                                paint_dirty = true;
                                slot.cached_text = None;
                            }
                        }
                        *old_l = new_l;
                    }
                    (old_kind, new_kind) => {
                        if matches!(new_kind, NodeKind::Container(ContainerKind::Scroll(_)))
                            && !matches!(old_kind, NodeKind::Container(ContainerKind::Scroll(_)))
                        {
                            slot.state.scrollbar_opacity =
                                Tween::settled(crate::widgets::scrollbar::SCROLLBAR_REST_OPACITY);
                        }
                        *old_kind = new_kind;
                        layout_dirty = true;
                        paint_dirty = true;
                        slot.cached_text = None;
                    }
                }

                slot.layout = decl.layout;
                slot.surface = decl.surface;
                slot.theme_side = decl.theme_side;
                slot.interaction = decl.interaction;
                let semantics_changed = slot.semantics != decl.semantics;
                slot.semantics = decl.semantics;
                (
                    layout_dirty,
                    paint_dirty,
                    partial_damage,
                    moved,
                    semantics_changed,
                )
            };
            let content_changed =
                needs_layout || needs_paint || moved.is_some() || !partial_damage.is_empty();
            if semantics_changed || children_changed || (content_changed && !secret && !masked) {
                self.bump_semantic_revision();
            }

            if needs_layout {
                let bounds = self.mark_layout(idx);
                // The order of a stack's layers shows, though they stay put.
                let paints = needs_paint
                    || self.node(idx).is_some_and(|node| {
                        node.paints()
                            || matches!(node.kind, NodeKind::Container(ContainerKind::Stack(_)))
                    });
                self.push_own_damage(bounds, paints);
            } else if needs_paint {
                self.mark_paint_dirty(idx);
            } else if let Some(moved) = moved {
                self.note_moved(idx, moved);
            } else if !partial_damage.is_empty() {
                self.mark_paint_dirty_rects(idx, &partial_damage);
            }
            idx
        } else {
            let slot_idx = if let Some(free_idx) = self.free.pop() {
                free_idx
            } else {
                self.nodes.push(None);
                self.nodes.len() - 1
            };
            used_indices.insert(slot_idx);
            self.id_to_index.insert(id, slot_idx);
            let mut state = WidgetState::default();
            if matches!(decl.kind, NodeKind::Container(ContainerKind::Scroll(_))) {
                state.scrollbar_opacity =
                    Tween::settled(crate::widgets::scrollbar::SCROLLBAR_REST_OPACITY);
            }
            if let NodeKind::Leaf(LeafWidget::Scrollbar(s)) = &decl.kind
                && s.activity_seq > 0
                && s.has_overflow()
            {
                state.scrollbar_pending_reveal = true;
            }
            self.nodes[slot_idx] = Some(RetainedNode {
                id,
                parent: parent_idx,
                children: Vec::new(),
                layout: decl.layout,
                surface: decl.surface,
                theme_side: decl.theme_side,
                kind: decl.kind,
                state,
                dirty: DirtyFlags::LAYOUT
                    | DirtyFlags::SUBTREE_LAYOUT
                    | DirtyFlags::PAINT
                    | DirtyFlags::SUBTREE_PAINT,
                cached_measure: None,
                cached_rect: Rect::ZERO,
                prev_rect: None,
                cached_text: None,
                interaction: decl.interaction,
                semantics: decl.semantics,
            });
            self.bump_semantic_revision();
            let mut children = Vec::with_capacity(decl.children.len());
            for (c_idx, child_decl) in decl.children.into_iter().enumerate() {
                let child_slot = self.reconcile_node(
                    child_decl,
                    Some(slot_idx),
                    id,
                    c_idx,
                    secret,
                    used_indices,
                );
                children.push(child_slot);
            }
            self.nodes[slot_idx]
                .as_mut()
                .expect("allocated node slot exists")
                .children = children;
            self.mark_layout_dirty(slot_idx);
            slot_idx
        }
    }

    pub fn visit_preorder(&self, mut f: impl FnMut(&RetainedNode<Msg>)) {
        if let Some(root) = self.root {
            self.visit_preorder_inner(root, &mut f);
        }
    }

    fn visit_preorder_inner(&self, idx: usize, f: &mut impl FnMut(&RetainedNode<Msg>)) {
        let Some(node) = self.node(idx) else {
            return;
        };
        f(node);
        for &child in &node.children {
            self.visit_preorder_inner(child, f);
        }
    }

    /// Returns the topmost interactive widget under `point` in logical
    /// coordinates, respecting `Scroll` clipping.
    pub fn hit_test(&self, point: Point) -> Option<WidgetId> {
        let root = self.root?;
        self.hit_test_node(root, point, None)
    }

    fn hit_test_node(&self, idx: usize, point: Point, clip: Option<Rect>) -> Option<WidgetId> {
        let node = self.node(idx)?;
        let effective_rect = match clip {
            Some(c) => node.cached_rect.intersect(c)?,
            None => node.cached_rect,
        };
        if !effective_rect.contains(point) {
            return None;
        }
        let child_clip = if matches!(node.kind, NodeKind::Container(ContainerKind::Scroll(_))) {
            Some(effective_rect)
        } else {
            clip
        };
        for &child in node.children.iter().rev() {
            if let Some(hit) = self.hit_test_node(child, point, child_clip) {
                return Some(hit);
            }
        }
        node.is_hit_target().then_some(node.id)
    }

    /// The widgets under `point`, innermost first, respecting `Scroll`
    /// clipping: what a drop there lands on, keyed nodes included.
    pub fn path_at(&self, point: Point) -> Vec<WidgetId> {
        let mut path = Vec::new();
        let mut clip: Option<Rect> = None;
        let mut next = self.root;
        while let Some(idx) = next.take() {
            let Some(node) = self.node(idx) else {
                break;
            };
            let rect = match clip {
                Some(c) => match node.cached_rect.intersect(c) {
                    Some(rect) => rect,
                    None => break,
                },
                None => node.cached_rect,
            };
            if !rect.contains(point) {
                break;
            }
            path.push(node.id);
            if matches!(node.kind, NodeKind::Container(ContainerKind::Scroll(_))) {
                clip = Some(rect);
            }
            // The topmost child holding the point, as hit testing picks.
            next = node.children.iter().rev().copied().find(|&child| {
                self.node(child).is_some_and(|child| {
                    clip.map_or(Some(child.cached_rect), |c| child.cached_rect.intersect(c))
                        .is_some_and(|rect| rect.contains(point))
                })
            });
        }
        path.reverse();
        path
    }

    /// Finds the innermost `Scroll` container under `point` matching `axis`.
    pub fn scroll_target_at(&self, point: Point, axis: Axis) -> Option<WidgetId> {
        let root = self.root?;
        self.scroll_target_node(root, point, axis, None)
    }

    fn scroll_target_node(
        &self,
        idx: usize,
        point: Point,
        axis: Axis,
        clip: Option<Rect>,
    ) -> Option<WidgetId> {
        let node = self.node(idx)?;
        let effective_rect = match clip {
            Some(c) => node.cached_rect.intersect(c)?,
            None => node.cached_rect,
        };
        if !effective_rect.contains(point) {
            return None;
        }
        let child_clip = if matches!(node.kind, NodeKind::Container(ContainerKind::Scroll(_))) {
            Some(effective_rect)
        } else {
            clip
        };
        for &child in node.children.iter().rev() {
            if let Some(hit) = self.scroll_target_node(child, point, axis, child_clip) {
                return Some(hit);
            }
        }
        if let NodeKind::Container(ContainerKind::Scroll(props)) = &node.kind
            && props.axis == axis
            && node.state.scroll_content_extent > node.state.scroll_viewport_extent + 0.5
        {
            return Some(node.id);
        }
        None
    }

    pub(crate) fn scroll_position_msg(&self, id: WidgetId) -> Option<Msg>
    where
        Msg: Clone,
    {
        let node = self.node(self.index_of(id)?)?;
        Some(node.with_interaction(|i| i.scroll_position)?(
            node.state.scroll_offset,
        ))
    }

    pub fn scroll_by(
        &mut self,
        id: WidgetId,
        delta: f32,
        now: Instant,
        policy: MotionPolicy,
    ) -> bool {
        let Some(idx) = self.index_of(id) else {
            return false;
        };
        let changed = {
            let Some(node) = self.node_mut(idx) else {
                return false;
            };
            let max_scroll =
                (node.state.scroll_content_extent - node.state.scroll_viewport_extent).max(0.0);
            if max_scroll <= 0.0 {
                return false;
            }
            let next = (node.state.scroll_offset + delta).clamp(0.0, max_scroll);
            let moved = (next - node.state.scroll_offset).abs() > 0.01;
            node.state.scroll_offset = next;
            if let NodeKind::Container(ContainerKind::Scroll(props)) = &mut node.kind
                && props.offset.is_some()
            {
                props.offset = Some(next);
            }
            if moved || node.state.scrollbar_opacity.value(now) < 0.99 {
                let current_op = node.state.scrollbar_opacity.value(now);
                node.state.scrollbar_opacity =
                    Tween::start(current_op, 1.0, now, Duration::from_millis(80), policy);
                node.state.scrollbar_hide_at = Some(now + SCROLLBAR_HOLD_DURATION);
                true
            } else {
                node.state.scrollbar_hide_at = Some(now + SCROLLBAR_HOLD_DURATION);
                false
            }
        };
        if changed {
            self.note_scroll(idx);
            let bounds = self.mark_arrange(idx);
            if !bounds.is_empty() {
                self.pending_damage.push(bounds);
            }
        }
        changed
    }

    /// Scrolls every scroll view holding `id` just far enough that the
    /// node and its focus ring show (WCAG 2.4.11), inner views first.
    /// Returns whether any view moved.
    pub fn reveal(&mut self, id: WidgetId) -> bool {
        let Some(idx) = self.index_of(id) else {
            return false;
        };
        let Some(node) = self.node(idx) else {
            return false;
        };
        let mut target = node
            .cached_rect
            .outset(FOCUS_RING_OFFSET + FOCUS_RING_WIDTH);
        let mut cursor = node.parent;
        let mut moved = false;
        while let Some(parent) = cursor {
            let Some(node) = self.node_mut(parent) else {
                break;
            };
            cursor = node.parent;
            let NodeKind::Container(ContainerKind::Scroll(props)) = &mut node.kind else {
                continue;
            };
            let view = node.cached_rect.inset(props.padding);
            let vertical = props.axis == Axis::Vertical;
            // `target` comes from `cached_rect`, which reflects `scroll_arranged_offset`
            // from the last arrange pass; shift by any pending scroll updates so rapid
            // keyboard repeats before the next frame never double-scroll.
            let pending = node.state.scroll_offset - node.state.scroll_arranged_offset;
            if vertical {
                target.y -= pending;
            } else {
                target.x -= pending;
            }
            let (start, end, view_start, view_end) = if vertical {
                (
                    target.y,
                    target.y + target.height,
                    view.y,
                    view.y + view.height,
                )
            } else {
                (
                    target.x,
                    target.x + target.width,
                    view.x,
                    view.x + view.width,
                )
            };
            let delta = if start < view_start {
                start - view_start
            } else if end > view_end {
                (end - view_end).min(start - view_start)
            } else {
                continue;
            };
            let max_scroll =
                (node.state.scroll_content_extent - node.state.scroll_viewport_extent).max(0.0);
            let next = (node.state.scroll_offset + delta).clamp(0.0, max_scroll);
            let applied = next - node.state.scroll_offset;
            if applied.abs() <= 0.01 {
                continue;
            }
            node.state.scroll_offset = next;
            if props.offset.is_some() {
                props.offset = Some(next);
            }
            if vertical {
                target.y -= applied;
            } else {
                target.x -= applied;
            }
            self.mark_arrange_dirty(parent);
            moved = true;
        }
        moved
    }

    /// Marks `idx` for re-arranging and repaint, keeping every cached
    /// measurement (its size and its ancestors' do not change).
    pub fn mark_arrange_dirty(&mut self, idx: usize) {
        let bounds = self.mark_arrange(idx);
        self.push_damage_rect(bounds);
    }

    /// [`Self::mark_arrange_dirty`] for the caller to damage what it returns.
    fn mark_arrange(&mut self, idx: usize) -> Rect {
        let Some(node) = self.node_mut(idx) else {
            return Rect::ZERO;
        };
        node.dirty.insert(DirtyFlags::ARRANGE | DirtyFlags::PAINT);
        let bounds = node.paint_bounds();
        let mut cursor = node.parent;
        while let Some(parent_idx) = cursor {
            let Some(parent) = self.node_mut(parent_idx) else {
                break;
            };
            parent
                .dirty
                .insert(DirtyFlags::SUBTREE_ARRANGE | DirtyFlags::SUBTREE_PAINT);
            cursor = parent.parent;
        }
        bounds
    }

    /// The innermost overflowing `Scroll` container whose scrollbar strip
    /// (the trailing [`SCROLLBAR_HIT_WIDTH`] of its viewport) is under
    /// `point`.
    pub fn scrollbar_at(&self, point: Point) -> Option<WidgetId> {
        let root = self.root?;
        self.scrollbar_at_node(root, point, None)
    }

    fn scrollbar_at_node(&self, idx: usize, point: Point, clip: Option<Rect>) -> Option<WidgetId> {
        let node = self.node(idx)?;
        let effective_rect = match clip {
            Some(c) => node.cached_rect.intersect(c)?,
            None => node.cached_rect,
        };
        if !effective_rect.contains(point) {
            return None;
        }
        let is_scroll = matches!(node.kind, NodeKind::Container(ContainerKind::Scroll(_)));
        let child_clip = if is_scroll {
            Some(effective_rect)
        } else {
            clip
        };
        for &child in node.children.iter().rev() {
            if let Some(hit) = self.scrollbar_at_node(child, point, child_clip) {
                return Some(hit);
            }
        }
        let NodeKind::Container(ContainerKind::Scroll(props)) = &node.kind else {
            return None;
        };
        if node.state.scroll_content_extent <= node.state.scroll_viewport_extent + 0.5 {
            return None;
        }
        let rect = node.cached_rect;
        let in_strip = match props.axis {
            Axis::Vertical => point.x >= rect.right() - SCROLLBAR_HIT_WIDTH,
            Axis::Horizontal => point.y >= rect.bottom() - SCROLLBAR_HIT_WIDTH,
        };
        in_strip.then_some(node.id)
    }

    /// Thumb `(start, length)` along the axis of scroll container `idx` at
    /// `offset`, in logical pixels.
    fn thumb_span(node: &RetainedNode<Msg>, axis: Axis, offset: f32) -> Option<(f32, f32)> {
        let thumb = thumb_rect(
            node.cached_rect,
            axis,
            offset,
            node.state.scroll_viewport_extent,
            node.state.scroll_content_extent,
            0.0,
        )?;
        Some(match axis {
            Axis::Vertical => (thumb.y, thumb.height),
            Axis::Horizontal => (thumb.x, thumb.width),
        })
    }

    fn scroll_axis(node: &RetainedNode<Msg>) -> Option<Axis> {
        match &node.kind {
            NodeKind::Container(ContainerKind::Scroll(props)) => Some(props.axis),
            _ => None,
        }
    }

    /// Where along the thumb a press at `point` grabbed it. A press on the
    /// track outside the thumb grabs its middle, so the thumb jumps there.
    pub fn scrollbar_grab(&self, id: WidgetId, point: Point) -> Option<f32> {
        let node = self.node(self.index_of(id)?)?;
        let axis = Self::scroll_axis(node)?;
        let (start, len) = Self::thumb_span(node, axis, node.state.scroll_offset)?;
        let along = match axis {
            Axis::Vertical => point.y,
            Axis::Horizontal => point.x,
        };
        Some(if (start..=start + len).contains(&along) {
            along - start
        } else {
            len * 0.5
        })
    }

    /// Scrolls container `id` so the thumb, held at `grab`, sits under
    /// `point`. Returns whether the offset moved.
    pub fn scrollbar_drag_to(&mut self, id: WidgetId, point: Point, grab: f32) -> bool {
        let Some(idx) = self.index_of(id) else {
            return false;
        };
        let Some(node) = self.node_mut(idx) else {
            return false;
        };
        let Some(axis) = Self::scroll_axis(node) else {
            return false;
        };
        let max_scroll =
            (node.state.scroll_content_extent - node.state.scroll_viewport_extent).max(0.0);
        let (Some((first, _)), Some((last, _))) = (
            Self::thumb_span(node, axis, 0.0),
            Self::thumb_span(node, axis, max_scroll),
        ) else {
            return false;
        };
        let along = match axis {
            Axis::Vertical => point.y,
            Axis::Horizontal => point.x,
        };
        let travel = last - first;
        let fraction = if travel > 0.0 {
            ((along - grab - first) / travel).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let next = fraction * max_scroll;
        if (next - node.state.scroll_offset).abs() <= 0.01 {
            return false;
        }
        node.state.scroll_offset = next;
        if let NodeKind::Container(ContainerKind::Scroll(props)) = &mut node.kind
            && props.offset.is_some()
        {
            props.offset = Some(next);
        }
        self.mark_layout_dirty(idx);
        true
    }

    /// Hover or press on a scroll container's scrollbar strip, which widens
    /// and brightens its thumb. Repaints only the strip.
    pub fn set_scrollbar_pointer(&mut self, id: WidgetId, hovered: bool, pressed: bool) {
        let Some(idx) = self.index_of(id) else {
            return;
        };
        let Some(node) = self.node_mut(idx) else {
            return;
        };
        if node.state.scrollbar_hovered == hovered && node.state.scrollbar_pressed == pressed {
            return;
        }
        node.state.scrollbar_hovered = hovered;
        node.state.scrollbar_pressed = pressed;
        let rect = node.cached_rect;
        let Some(axis) = Self::scroll_axis(node) else {
            return;
        };
        let strip = Self::scrollbar_strip(rect, axis);
        self.mark_paint_dirty_rects(idx, &[strip]);
    }

    /// Reveals any standalone overlay [`Scrollbar`] whose `activity_seq`
    /// bumped during the last reconcile, arming its hold/auto-hide deadline.
    pub fn arm_pending_scrollbars(&mut self, now: Instant, policy: MotionPolicy) {
        let mut dirty_indices = Vec::new();
        for (idx, slot) in self.nodes.iter_mut().enumerate() {
            let Some(node) = slot.as_mut() else {
                continue;
            };
            if !node.state.scrollbar_pending_reveal {
                continue;
            }
            node.state.scrollbar_pending_reveal = false;
            let has_overflow =
                matches!(&node.kind, NodeKind::Leaf(LeafWidget::Scrollbar(s)) if s.has_overflow());
            if !has_overflow {
                continue;
            }
            let cur = node.state.scrollbar_opacity.value(now);
            if cur < 0.99 {
                node.state.scrollbar_opacity =
                    Tween::start(cur, 1.0, now, Duration::from_millis(80), policy);
                dirty_indices.push(idx);
            }
            node.state.scrollbar_hide_at = if node.state.hovered || node.state.pressed {
                None
            } else {
                Some(now + SCROLLBAR_HOLD_DURATION)
            };
        }
        for idx in dirty_indices {
            self.mark_paint_dirty(idx);
        }
    }

    /// Updates auto-hiding scrollbars against `now`. Returns `true` if any
    /// scrollbar started fading or advanced an active fade.
    pub fn tick_scrollbars(&mut self, now: Instant, policy: MotionPolicy) -> bool {
        let mut dirty_indices = Vec::new();
        for (idx, slot) in self.nodes.iter_mut().enumerate() {
            let Some(node) = slot.as_mut() else {
                continue;
            };
            if !matches!(
                node.kind,
                NodeKind::Container(ContainerKind::Scroll(_))
                    | NodeKind::Leaf(LeafWidget::Scrollbar(_))
            ) {
                continue;
            }
            let mut touched = false;
            if node.state.scrollbar_opacity.end_time().is_some() {
                touched = true;
                if !node.state.scrollbar_opacity.is_active(now) {
                    node.state.scrollbar_opacity =
                        Tween::settled(node.state.scrollbar_opacity.value(now));
                }
            }
            if !node.state.hovered
                && !node.state.pressed
                && let Some(hide_at) = node.state.scrollbar_hide_at
                && now >= hide_at
            {
                node.state.scrollbar_hide_at = None;
                // Scroll containers settle back to their resting thumb so an
                // overflowing panel always shows it can scroll; standalone
                // overlay scrollbars (terminal scrollback) hide completely.
                let rest = if matches!(node.kind, NodeKind::Container(ContainerKind::Scroll(_))) {
                    crate::widgets::scrollbar::SCROLLBAR_REST_OPACITY
                } else {
                    0.0
                };
                let cur = node.state.scrollbar_opacity.value(now);
                node.state.scrollbar_opacity =
                    Tween::start(cur, rest, now, SCROLLBAR_FADE_DURATION, policy);
                touched = true;
            }
            if touched {
                dirty_indices.push(idx);
            }
        }
        let any = !dirty_indices.is_empty();
        for idx in dirty_indices {
            self.mark_paint_dirty(idx);
        }
        any
    }

    /// Earliest deadline for auto-hiding scrollbars, or `None` when none are
    /// visible or fading.
    pub fn next_scrollbar_deadline(&self, now: Instant, policy: MotionPolicy) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        for node in self.nodes.iter().flatten() {
            if !matches!(
                node.kind,
                NodeKind::Container(ContainerKind::Scroll(_))
                    | NodeKind::Leaf(LeafWidget::Scrollbar(_))
            ) {
                continue;
            }
            if let Some(end) = node.state.scrollbar_opacity.end_time() {
                if now >= end {
                    return Some(now);
                }
                let next = if policy.enabled() {
                    (now + policy.frame_interval()).min(end)
                } else {
                    end
                };
                earliest = Some(earliest.map_or(next, |cur| cur.min(next)));
            }
            if !node.state.hovered
                && !node.state.pressed
                && let Some(hide_at) = node.state.scrollbar_hide_at
            {
                earliest = Some(earliest.map_or(hide_at, |cur| cur.min(hide_at)));
            }
        }
        earliest
    }

    pub fn focusable_ids(&self) -> Vec<WidgetId> {
        let mut out = Vec::new();
        self.visit_preorder(|node| {
            if node.is_focusable() {
                out.push(node.id);
            }
        });
        out
    }

    pub fn is_focusable(&self, id: WidgetId) -> bool {
        self.index_of(id)
            .and_then(|idx| self.node(idx))
            .is_some_and(RetainedNode::is_focusable)
    }

    pub fn has_long_press(&self, id: WidgetId) -> bool
    where
        Msg: Clone,
    {
        self.interaction_field(id, |i| {
            Some(i.long_press.is_some() || i.long_press_at.is_some())
        })
        .unwrap_or(false)
    }

    /// `f` of `id`'s pointer messages, cloning only what `f` returns.
    fn interaction_field<T>(
        &self,
        id: WidgetId,
        f: impl FnOnce(&Interaction<Msg>) -> Option<T>,
    ) -> Option<T>
    where
        Msg: Clone,
    {
        self.node(self.index_of(id)?)?.with_interaction(f)
    }

    /// The enabled slider `id`, for keyboard stepping.
    pub(crate) fn slider(&self, id: WidgetId) -> Option<&Slider<Msg>> {
        match &self.node(self.index_of(id)?)?.kind {
            NodeKind::Leaf(LeafWidget::Slider(slider)) if !slider.disabled => Some(slider),
            _ => None,
        }
    }

    pub fn click_msg(&self, id: WidgetId) -> Option<Msg>
    where
        Msg: Clone,
    {
        self.interaction_field(id, |i| i.click.clone())
    }

    pub fn double_click_msg(&self, id: WidgetId) -> Option<Msg>
    where
        Msg: Clone,
    {
        self.interaction_field(id, |i| i.double_click.clone())
    }

    pub fn long_press_msg(&self, id: WidgetId) -> Option<Msg>
    where
        Msg: Clone,
    {
        self.interaction_field(id, |i| i.long_press.clone())
    }

    pub fn long_press_at_msg(&self, id: WidgetId, point: Point) -> Option<Msg>
    where
        Msg: Clone,
    {
        Some(self.interaction_field(id, |i| i.long_press_at)?(point))
    }

    pub fn secondary_msg(&self, id: WidgetId) -> Option<Msg>
    where
        Msg: Clone,
    {
        self.interaction_field(id, |i| i.secondary.clone())
    }

    pub fn secondary_at_msg(&self, id: WidgetId, point: Point) -> Option<Msg>
    where
        Msg: Clone,
    {
        Some(self.interaction_field(id, |i| i.secondary_at)?(point))
    }

    pub fn middle_msg(&self, id: WidgetId) -> Option<Msg>
    where
        Msg: Clone,
    {
        self.interaction_field(id, |i| i.middle.clone())
    }

    pub fn middle_at_msg(&self, id: WidgetId, point: Point) -> Option<Msg>
    where
        Msg: Clone,
    {
        let node = self.node(self.index_of(id)?)?;
        let f = node.with_interaction(|i| i.middle_at)?;
        let rect = node.cached_rect;
        Some(f(Point::new(point.x - rect.x, point.y - rect.y)))
    }

    /// Whether a primary press on `id` starts a drag.
    pub fn is_draggable(&self, id: WidgetId) -> bool
    where
        Msg: Clone,
    {
        self.interaction_field(id, |interaction| {
            Some(
                interaction.drag.is_some()
                    || interaction.pointer_drag.is_some()
                    || interaction.editor_pointer.is_some(),
            )
        })
        .unwrap_or(false)
    }

    /// The drag message for the pointer at `point` over `id`.
    pub fn drag_msg(&self, id: WidgetId, point: Point) -> Option<Msg>
    where
        Msg: Clone,
    {
        let node = self.node(self.index_of(id)?)?;
        let drag = node.with_interaction(|i| i.drag)?;
        let (axis, inset) = match &node.kind {
            NodeKind::Leaf(leaf) => (leaf.drag_axis(), leaf.drag_inset()),
            NodeKind::Container(_) => (Axis::Horizontal, 0.0),
        };
        let rect = node.cached_rect;
        let (pos, extent) = match axis {
            Axis::Horizontal => (point.x - rect.x, rect.width),
            Axis::Vertical => (point.y - rect.y, rect.height),
        };
        let travel = extent - inset * 2.0;
        let fraction = if travel > 0.0 {
            ((pos - inset) / travel).clamp(0.0, 1.0)
        } else {
            0.0
        };
        Some(drag(fraction))
    }

    pub fn press_msg(&self, id: WidgetId) -> Option<Msg>
    where
        Msg: Clone,
    {
        self.interaction_field(id, |i| i.press.clone())
    }

    pub fn pointer_down_msg(&self, id: WidgetId, point: Point) -> Option<Msg>
    where
        Msg: Clone,
    {
        let node = self.node(self.index_of(id)?)?;
        let (pointer_down, editor_pointer) =
            node.with_interaction(|i| (i.pointer_down, i.editor_pointer));
        let rect = node.cached_rect;
        let local = Point::new(point.x - rect.x, point.y - rect.y);
        match (pointer_down, editor_pointer) {
            (Some(f), _) => Some(f(local)),
            (None, Some(f)) => Some(f(crate::widgets::EditorPointer::Press(local))),
            (None, None) => None,
        }
    }

    pub fn pointer_drag_msg(&self, id: WidgetId, point: Point) -> Option<Msg>
    where
        Msg: Clone,
    {
        let node = self.node(self.index_of(id)?)?;
        let (pointer_drag, editor_pointer) =
            node.with_interaction(|i| (i.pointer_drag, i.editor_pointer));
        let rect = node.cached_rect;
        let local = Point::new(point.x - rect.x, point.y - rect.y);
        match (pointer_drag, editor_pointer) {
            (Some(f), _) => Some(f(local)),
            (None, Some(f)) => Some(f(crate::widgets::EditorPointer::Drag(local))),
            (None, None) => None,
        }
    }

    pub fn pointer_up_msg(&self, id: WidgetId, point: Point) -> Option<Msg>
    where
        Msg: Clone,
    {
        let node = self.node(self.index_of(id)?)?;
        let f = node.with_interaction(|i| i.pointer_up)?;
        let rect = node.cached_rect;
        Some(f(Point::new(point.x - rect.x, point.y - rect.y)))
    }

    /// The swipe handler of `id`, if it has one.
    pub fn swipe_handler(&self, id: WidgetId) -> Option<fn(f32, f32) -> Msg>
    where
        Msg: Clone,
    {
        self.interaction_field(id, |i| i.swipe)
    }

    /// The innermost node with a hover handler that contains the widget
    /// `hit` (itself or an ancestor).
    pub fn hover_region(&self, hit: Option<WidgetId>) -> Option<WidgetId> {
        let mut cursor = self.index_of(hit?);
        while let Some(idx) = cursor {
            let node = self.node(idx)?;
            if node
                .interaction
                .as_ref()
                .is_some_and(|interaction| interaction.hover.is_some())
            {
                return Some(node.id);
            }
            cursor = node.parent;
        }
        None
    }

    /// The enter (`true`) or leave message of the hover region `id`.
    pub fn hover_msg(&self, id: WidgetId, enter: bool) -> Option<Msg>
    where
        Msg: Clone,
    {
        let (on_enter, on_leave) = self.interaction_field(id, |i| i.hover.clone())?;
        Some(if enter { on_enter } else { on_leave })
    }

    pub fn drag_end_msg(&self, id: WidgetId) -> Option<Msg>
    where
        Msg: Clone,
    {
        self.interaction_field(id, |i| i.drag_end.clone())
    }

    /// The wheel message of the innermost node under `point` (or its nearest
    /// ancestor) that handles the wheel.
    pub fn scroll_msg_at(&self, point: Point, up: bool) -> Option<Msg>
    where
        Msg: Clone,
    {
        let mut cursor = self.index_of(self.hit_test(point)?);
        while let Some(idx) = cursor {
            let node = self.node(idx)?;
            let interaction = node.interaction();
            let handler = if up {
                interaction.scroll_up_at
            } else {
                interaction.scroll_down_at
            };
            if let Some(f) = handler {
                let rect = node.cached_rect;
                return Some(f(Point::new(point.x - rect.x, point.y - rect.y)));
            }
            let msg = if up {
                interaction.scroll_up
            } else {
                interaction.scroll_down
            };
            if msg.is_some() {
                return msg;
            }
            cursor = node.parent;
        }
        None
    }

    pub fn set_hovered(&mut self, id: WidgetId, hovered: bool) {
        let Some(idx) = self.index_of(id) else {
            return;
        };
        let Some(node) = self.node_mut(idx) else {
            return;
        };
        if node.state.hovered != hovered {
            node.state.hovered = hovered;
            if !hovered
                && !node.state.pressed
                && let NodeKind::Leaf(LeafWidget::Scrollbar(s)) = &node.kind
                && s.has_overflow()
                && node.state.scrollbar_opacity.to > 0.01
                && node.state.scrollbar_hide_at.is_none()
            {
                node.state.scrollbar_pending_reveal = true;
            }
            if node.paints_pointer_state() {
                self.mark_paint_dirty(idx);
            }
        }
    }

    pub fn set_pressed(&mut self, id: WidgetId, pressed: bool) {
        let Some(idx) = self.index_of(id) else {
            return;
        };
        let Some(node) = self.node_mut(idx) else {
            return;
        };
        if node.state.pressed != pressed {
            node.state.pressed = pressed;
            if !pressed
                && !node.state.hovered
                && let NodeKind::Leaf(LeafWidget::Scrollbar(s)) = &node.kind
                && s.has_overflow()
                && node.state.scrollbar_opacity.to > 0.01
                && node.state.scrollbar_hide_at.is_none()
            {
                node.state.scrollbar_pending_reveal = true;
            }
            if node.paints_pointer_state() {
                self.mark_paint_dirty(idx);
            }
        }
    }

    pub fn set_focus_state(&mut self, id: WidgetId, focused: bool, focus_visible: bool) {
        let Some(idx) = self.index_of(id) else {
            return;
        };
        let Some(node) = self.node_mut(idx) else {
            return;
        };
        if node.state.focused != focused || node.state.focus_visible != focus_visible {
            let focus_changed = node.state.focused != focused;
            node.state.focused = focused;
            node.state.focus_visible = focus_visible;
            self.mark_paint_dirty(idx);
            if focus_changed {
                self.bump_semantic_revision();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ColorToken;

    #[test]
    fn identical_reconcile_produces_zero_dirty_flags_and_preserves_state() {
        let mut tree: Tree<()> = Tree::new();
        let make = |text_color: ColorToken, label_text: &str| {
            Row::new(vec![
                Node::column(vec![
                    Node::label(Label::new(label_text).with_color(text_color)).key("lbl"),
                ])
                .key("col_a"),
                Node::column(vec![Node::label(Label::new("Sibling")).key("sib_lbl")]).key("col_b"),
            ])
            .with_gap(8.0)
            .node()
            .key("root")
        };

        tree.reconcile(make(ColorToken::Text, "Hello"));
        for slot in tree.nodes.iter_mut().flatten() {
            slot.dirty = DirtyFlags::NONE;
            slot.cached_rect = Rect::new(0.0, 0.0, 100.0, 20.0);
        }
        tree.take_damage();
        tree.set_hovered(WidgetId::from_str("lbl"), true);
        let lbl_idx = tree.index_of(WidgetId::from_str("lbl")).unwrap();
        tree.nodes[lbl_idx].as_mut().unwrap().dirty = DirtyFlags::NONE;
        for slot in tree.nodes.iter_mut().flatten() {
            slot.dirty = DirtyFlags::NONE;
        }
        tree.take_damage();

        // Identical reconcile -> zero dirty, state preserved.
        tree.reconcile(make(ColorToken::Text, "Hello"));
        assert!(!tree.has_layout_dirty());
        assert!(!tree.has_paint_dirty());
        assert!(tree.take_damage().is_empty());
        assert!(
            tree.node(tree.index_of(WidgetId::from_str("lbl")).unwrap())
                .unwrap()
                .state
                .hovered
        );

        // Changing only color marks paint dirty, NOT layout dirty!
        tree.reconcile(make(ColorToken::Text2, "Hello"));
        assert!(!tree.has_layout_dirty());
        assert!(tree.has_paint_dirty());
        assert!(!tree.take_damage().is_empty());
        assert!(
            tree.node(tree.index_of(WidgetId::from_str("sib_lbl")).unwrap())
                .unwrap()
                .dirty
                == DirtyFlags::NONE
        );

        tree.clear_paint_flags();
        // Changing text marks layout dirty on lbl + col_a + root, NOT on col_b / sib_lbl!
        tree.reconcile(make(ColorToken::Text2, "Hello world"));
        assert!(tree.has_layout_dirty());
        assert!(
            tree.node(tree.index_of(WidgetId::from_str("lbl")).unwrap())
                .unwrap()
                .dirty
                .contains(DirtyFlags::LAYOUT)
        );
        assert!(
            tree.node(tree.index_of(WidgetId::from_str("col_a")).unwrap())
                .unwrap()
                .dirty
                .contains(DirtyFlags::SUBTREE_LAYOUT)
        );
        assert!(
            tree.node(tree.index_of(WidgetId::from_str("root")).unwrap())
                .unwrap()
                .dirty
                .contains(DirtyFlags::SUBTREE_LAYOUT)
        );
        assert_eq!(
            tree.node(tree.index_of(WidgetId::from_str("col_b")).unwrap())
                .unwrap()
                .dirty,
            DirtyFlags::NONE
        );
        assert_eq!(
            tree.node(tree.index_of(WidgetId::from_str("sib_lbl")).unwrap())
                .unwrap()
                .dirty,
            DirtyFlags::NONE
        );
    }

    #[test]
    fn reordering_keyed_children_preserves_per_node_state() {
        let mut tree: Tree<()> = Tree::new();
        let view = |first_first: bool| {
            let a = Node::button(Button::new("A")).key("a");
            let b = Node::button(Button::new("B")).key("b");
            Node::row(if first_first { vec![a, b] } else { vec![b, a] })
        };
        tree.reconcile(view(true));
        let a_id = WidgetId::from_str("a");
        tree.set_focus_state(a_id, true, true);

        tree.reconcile(view(false));
        let node_a = tree.node(tree.index_of(a_id).unwrap()).unwrap();
        assert!(node_a.state.focused);
        assert!(node_a.state.focus_visible);
    }

    #[test]
    fn duplicate_keys_do_not_alias_state() {
        let mut tree: Tree<()> = Tree::new();
        let view = || {
            Node::row(vec![
                Node::button(Button::new("A")).key("same"),
                Node::button(Button::new("B")).key("same"),
            ])
        };
        tree.reconcile(view());
        let first = tree.index_of(WidgetId::from_str("same")).unwrap();
        tree.set_focus_state(WidgetId::from_str("same"), true, true);
        tree.reconcile(view());
        assert_eq!(tree.index_of(WidgetId::from_str("same")), Some(first));
        let root = tree.node(tree.root.unwrap()).unwrap();
        assert_eq!(root.children.len(), 2);
        assert_ne!(root.children[0], root.children[1]);
        assert!(tree.node(first).unwrap().state.focused);
        assert!(!tree.node(root.children[1]).unwrap().state.focused);
    }

    #[test]
    fn custom_widget_partial_damage_emits_only_returned_rects() {
        use crate::HeadlessSurface;
        use crate::geom::Scale;
        use crate::widgets::CustomWidget;

        #[derive(Debug)]
        struct BandWidget(u32);

        impl CustomWidget for BandWidget {
            fn tag(&self) -> u64 {
                0xdead_beef
            }
            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
            fn diff(&self, next: &dyn CustomWidget, _rect: Rect) -> CustomDiff {
                let other = next.as_any().downcast_ref::<Self>().unwrap();
                if self.0 == other.0 {
                    CustomDiff::None
                } else {
                    CustomDiff::Damage(vec![Rect::new(0.0, 20.0, 100.0, 12.0)])
                }
            }
            fn measure(
                &self,
                constraints: Constraints,
                _scale: Scale,
                _bp: Breakpoint,
                _text: &crate::text::TextEngine,
                _theme: &crate::theme::Theme,
            ) -> Size {
                constraints.max
            }
            fn paint(
                &self,
                canvas: &mut crystal_renderer::Canvas<'_>,
                rect: Rect,
                scale: Scale,
                _bp: Breakpoint,
                _state: &WidgetState,
                theme: &crate::theme::Theme,
                _text: &mut crate::text::TextEngine,
                _icons: &mut crate::icon::IconCache,
            ) {
                let color = if self.0 == 0 {
                    theme.tokens().ok
                } else {
                    theme.tokens().accent
                };
                canvas.fill(scale.to_physical_rect(rect), color);
            }
        }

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
        u16_be(&mut cmap, 0x0020);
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
        let hmtx = vec![1, 244, 0, 0, 1, 44, 0, 0];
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
        let mut ttf = Vec::new();
        u32_be(&mut ttf, 0x0001_0000);
        u16_be(&mut ttf, tables.len() as u16);
        u16_be(&mut ttf, 64);
        u16_be(&mut ttf, 2);
        u16_be(&mut ttf, 0);
        let mut offset = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            ttf.extend_from_slice(*tag);
            u32_be(&mut ttf, 0);
            u32_be(&mut ttf, offset as u32);
            u32_be(&mut ttf, data.len() as u32);
            offset += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            ttf.extend_from_slice(data);
            while ttf.len() % 4 != 0 {
                ttf.push(0);
            }
        }

        let font = crystal_renderer::SoftwareFont::from_bytes(ttf).unwrap();
        let mut s: HeadlessSurface<()> = HeadlessSurface::new(100, 80, Scale::ONE, font);
        s.render_node(Node::custom(Arc::new(BandWidget(0))).key("band"));
        let frame = s.render_node(Node::custom(Arc::new(BandWidget(1))).key("band"));
        assert_eq!(
            frame.damage,
            vec![crystal_renderer::Rect {
                x: 0,
                y: 20,
                width: 100,
                height: 12,
            }]
        );
    }

    #[test]
    fn pointer_hover_skips_damage_on_non_visual_containers() {
        let mut tree: Tree<()> = Tree::new();
        let root = Node::column(vec![
            Node::column(vec![]).key("bg").on_pointer_down(|_| ()),
            Node::panel_box(
                PanelBox::new(Node::column(vec![])).pressable(crate::layout::PressStyle::Selection),
            )
            .key("icon"),
            Node::button(Button::new("OK")).key("btn"),
        ])
        .key("root");
        tree.reconcile(root);
        for slot in tree.nodes.iter_mut().flatten() {
            slot.dirty = DirtyFlags::NONE;
            slot.cached_rect = Rect::new(0.0, 0.0, 100.0, 100.0);
        }
        tree.take_damage();

        // Plain Column with pointer handlers updates hover state without
        // damaging its full bounds.
        let bg = WidgetId::from_str("bg");
        tree.set_hovered(bg, true);
        assert!(tree.node(tree.index_of(bg).unwrap()).unwrap().state.hovered);
        assert!(!tree.has_paint_dirty());
        assert!(tree.take_damage().is_empty());
        tree.set_hovered(bg, false);
        assert!(tree.take_damage().is_empty());

        // Pressable PanelBox and Button still mark paint-dirty on hover.
        let icon = WidgetId::from_str("icon");
        tree.set_hovered(icon, true);
        assert!(tree.has_paint_dirty());
        assert!(!tree.take_damage().is_empty());
        tree.clear_paint_flags();

        let btn = WidgetId::from_str("btn");
        tree.set_hovered(btn, true);
        assert!(tree.has_paint_dirty());
        assert!(!tree.take_damage().is_empty());
    }
}
