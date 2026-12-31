//! The `crystal-ui` widgets: leaf widgets (`Label`, `Icon`, `Button`,
//! `IconButton`, `Chip`, `Divider`, `TextField`, `TextArea`, `LineGraph`,
//! `PictureView`, `QrView`, `Scrollbar`) and composites built from them
//! (menus, overlays, notification cards, settings rows, tabs, the find
//! bar, the file chooser). Widget families are added here as the apps need them.

pub mod arrangement;
pub mod button;
pub mod chip;
pub mod composite;
pub mod controls;
pub mod custom;
pub mod divider;
mod editor;
pub mod file_chooser;
pub mod find_bar;
pub mod graph;
pub mod icon;
pub mod icon_button;
pub mod label;
mod markup;
mod menu;
pub mod notification;
pub mod overlays;
pub mod picture;
mod pressable;
pub mod qr;
pub mod scrollbar;
pub mod tabs;

pub use arrangement::{
    ARRANGEMENT_SIZE, ArrangedDisplay, Arrangement, ArrangementView, DisplayRect, snap,
};
pub use button::{Button, ButtonVariant};
pub use chip::Chip;
pub use composite::{
    AppIcon, LARGE_TEXT_SCALE, MediaControls, MonthDay, app_tile, dialog_card, file_icon,
    folder_icon, folder_icon_with_halo, icon_chip, list_row, media_card, menu_separator,
    month_grid, popover, popover_shimmer, progress_bar, radio_cards, section_header, slider_row,
    status_strip, status_strip_button, taskbar_app, taskbar_app_scaled, taskbar_button, tile_grid,
    toggle_tile, workspace_pill,
};
pub use controls::{
    AppLogoView, Avatar, AvatarCache, Badge, Diagram, DiagramKind, DiagramStyle, Indicator, Logo,
    SearchField, Slider,
};
pub use custom::{Custom, CustomDiff, CustomText, CustomWidget, Moved};
pub use divider::Divider;
pub use editor::{EditResult, EditorPointer, TextArea, TextField, TextStats};
pub(crate) use editor::{FieldInput, input_field, set_steady_caret};
pub(crate) use editor::{editor_masked, editor_semantics, is_input_field};
pub use file_chooser::{FileChooser, FileChooserEvent, FileChooserMsg, FileFilter, Thumbnail};
pub use find_bar::{FindBar, FindField, FindKey, FindMsgs, FindView, ReplaceMsgs};
pub use graph::LineGraph;
pub use icon::Icon;
pub use icon_button::{IconButton, IconButtonVariant};
pub use label::Label;
pub use markup::{Mark, MarkShape, Markup};
pub use menu::{
    ActionSheet, CONTEXT_MENU_MIN_WIDTH, ContextMenu, MenuAction, MenuAnchor, MenuEvent, MenuItem,
    MenuResult, MenuSpec, MenuState,
};
pub use notification::{
    CardStyle, NotificationContent, NotificationFooter, empty_state, empty_state_with_hint,
    notification_card_with, notification_stack, pill_button, text_button,
};
pub use overlays::{Dialog, Drawer, FieldBox, Prompt, Tooltip, prompt_field, reveal_field};
pub use picture::{MAX_ZOOM, MIN_ZOOM, PictureView, Zoom};
pub use qr::{QrCode, QrView, WifiAuth, wifi_join_text};
pub use scrollbar::{SCROLLBAR_HIT_WIDTH, Scrollbar};
pub use tabs::{PILL_BAR_HEIGHT_COMPACT, PILL_BAR_HEIGHT_DESKTOP, TabItem, TabSet, TabStyle, Tabs};

use crate::event::Breakpoint;
use crate::geom::{Constraints, Point, Rect, Scale, Size};
use crate::icon::IconCache;
use crate::layout::Axis;
use crate::text::{TextEngine, TextLayout};
use crate::theme::Theme;
use crate::tree::{CachedText, WidgetState};
use crystal_renderer::Canvas;
use std::time::Instant;

/// Result of diffing a leaf widget's new props against its retained state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LeafDiff {
    None,
    PaintOnly,
    Layout,
}

/// Pointer messages a node emits. Leaf widgets supply their own; any node
/// (including containers such as a pressable [`crate::layout::PanelBox`])
/// can carry one through [`crate::tree::Node::on_click`] and friends, and the
/// node's own entries override the leaf's.
#[derive(Clone, Copy, Debug)]
pub struct Interaction<Msg> {
    pub click: Option<Msg>,
    pub double_click: Option<Msg>,
    pub long_press: Option<Msg>,
    /// Right-button click.
    pub secondary: Option<Msg>,
    /// Middle-button click.
    pub middle: Option<Msg>,
    /// Middle-button click with node-local logical coordinates.
    pub middle_at: Option<fn(Point) -> Msg>,
    /// Wheel up (or left) and down (or right) by one notch.
    pub scroll_position: Option<fn(f32) -> Msg>,
    pub scroll_up: Option<Msg>,
    pub scroll_down: Option<Msg>,
    /// Wheel up/down delivering node-local logical coordinates.
    pub scroll_up_at: Option<fn(Point) -> Msg>,
    pub scroll_down_at: Option<fn(Point) -> Msg>,
    /// Primary-button drag: called with the horizontal position inside the
    /// node as a fraction (0–1) on press and on every motion while held.
    pub drag: Option<fn(f32) -> Msg>,
    /// Sent when a drag ends.
    pub drag_end: Option<Msg>,
    /// Sent when the pointer enters (first) and leaves (second) this node,
    /// counting its descendants as inside it.
    pub hover: Option<(Msg, Msg)>,
    /// A primary press released more than [`crate::event::SWIPE_SLOP_PX`]
    /// from where it started: called with the travel `(dx, dy)` in logical
    /// pixels, and sent instead of the click.
    pub swipe: Option<fn(f32, f32) -> Msg>,
    /// Sent on a primary-button press, before `pointer_down`.
    pub press: Option<Msg>,
    /// Primary-button press with node-local logical coordinates.
    pub pointer_down: Option<fn(Point) -> Msg>,
    /// Primary-button drag motion with node-local logical coordinates.
    pub pointer_drag: Option<fn(Point) -> Msg>,
    /// Primary-button release with node-local logical coordinates.
    pub pointer_up: Option<fn(Point) -> Msg>,
    /// A text editor's presses and drags (see [`TextArea::node_with`]),
    /// used where `pointer_down` and `pointer_drag` are unset.
    pub editor_pointer: Option<fn(EditorPointer) -> Msg>,
    /// Right-button click with surface-local logical coordinates.
    pub secondary_at: Option<fn(Point) -> Msg>,
    /// Long-press with surface-local logical coordinates.
    pub long_press_at: Option<fn(Point) -> Msg>,
}

impl<Msg> Default for Interaction<Msg> {
    fn default() -> Self {
        Self {
            click: None,
            double_click: None,
            long_press: None,
            secondary: None,
            middle: None,
            middle_at: None,
            scroll_position: None,
            scroll_up: None,
            scroll_down: None,
            scroll_up_at: None,
            scroll_down_at: None,
            drag: None,
            drag_end: None,
            hover: None,
            swipe: None,
            press: None,
            pointer_down: None,
            pointer_drag: None,
            pointer_up: None,
            editor_pointer: None,
            secondary_at: None,
            long_press_at: None,
        }
    }
}

impl<Msg: Clone> Interaction<Msg> {
    /// `self` with every unset entry taken from `base`.
    pub(crate) fn over(&self, base: Self) -> Self {
        Self {
            click: self.click.clone().or(base.click),
            double_click: self.double_click.clone().or(base.double_click),
            long_press: self.long_press.clone().or(base.long_press),
            secondary: self.secondary.clone().or(base.secondary),
            middle: self.middle.clone().or(base.middle),
            middle_at: self.middle_at.or(base.middle_at),
            scroll_position: self.scroll_position.or(base.scroll_position),
            scroll_up: self.scroll_up.clone().or(base.scroll_up),
            scroll_down: self.scroll_down.clone().or(base.scroll_down),
            scroll_up_at: self.scroll_up_at.or(base.scroll_up_at),
            scroll_down_at: self.scroll_down_at.or(base.scroll_down_at),
            drag: self.drag.or(base.drag),
            drag_end: self.drag_end.clone().or(base.drag_end),
            hover: self.hover.clone().or(base.hover),
            swipe: self.swipe.or(base.swipe),
            press: self.press.clone().or(base.press),
            pointer_down: self.pointer_down.or(base.pointer_down),
            pointer_drag: self.pointer_drag.or(base.pointer_drag),
            pointer_up: self.pointer_up.or(base.pointer_up),
            editor_pointer: self.editor_pointer.or(base.editor_pointer),
            secondary_at: self.secondary_at.or(base.secondary_at),
            long_press_at: self.long_press_at.or(base.long_press_at),
        }
    }
}

/// Enumeration of basic leaf widget kinds stored inside [`crate::tree::Node`].
#[derive(Clone, Debug)]
pub enum LeafWidget<Msg> {
    Label(Label),
    Icon(Icon),
    Button(Button<Msg>),
    IconButton(IconButton<Msg>),
    Chip(Chip<Msg>),
    Divider(Divider),
    Slider(Slider<Msg>),
    Badge(Badge),
    SearchField(SearchField),
    Diagram(Diagram),
    Logo(Logo),
    Indicator(Indicator),
    Avatar(Avatar),
    AppLogo(AppLogoView),
    Scrollbar(Scrollbar<Msg>),
    Custom(Custom),
}

impl<Msg> LeafWidget<Msg> {
    pub(crate) fn kind_tag(&self) -> u64 {
        match self {
            Self::Label(_) => 101,
            Self::Icon(_) => 102,
            Self::Button(_) => 103,
            Self::IconButton(_) => 104,
            Self::Chip(_) => 105,
            Self::Divider(_) => 106,
            Self::Slider(_) => 107,
            Self::Badge(_) => 108,
            Self::SearchField(_) => 109,
            Self::Diagram(_) => 110,
            Self::Logo(_) => 111,
            Self::Indicator(_) => 112,
            Self::Avatar(_) => 113,
            Self::AppLogo(_) => 115,
            Self::Scrollbar(_) => 114,
            Self::Custom(c) => 0x1000 ^ c.0.tag(),
        }
    }

    pub(crate) fn diff(&self, other: &Self) -> Option<LeafDiff> {
        match (self, other) {
            (Self::Label(a), Self::Label(b)) => Some(a.diff(b)),
            (Self::Icon(a), Self::Icon(b)) => Some(a.diff(b)),
            (Self::Button(a), Self::Button(b)) => Some(a.diff(b)),
            (Self::IconButton(a), Self::IconButton(b)) => Some(a.diff(b)),
            (Self::Chip(a), Self::Chip(b)) => Some(a.diff(b)),
            (Self::Divider(a), Self::Divider(b)) => Some(a.diff(b)),
            (Self::Slider(a), Self::Slider(b)) => Some(a.diff(b)),
            (Self::Badge(a), Self::Badge(b)) => Some(a.diff(b)),
            (Self::SearchField(a), Self::SearchField(b)) => Some(a.diff(b)),
            (Self::Diagram(a), Self::Diagram(b)) => Some(a.diff(b)),
            (Self::Logo(a), Self::Logo(b)) => Some(a.diff(b)),
            (Self::Indicator(a), Self::Indicator(b)) => Some(a.diff(b)),
            (Self::Avatar(a), Self::Avatar(b)) => Some(a.diff(b)),
            (Self::AppLogo(a), Self::AppLogo(b)) => Some(a.diff(b)),
            (Self::Scrollbar(a), Self::Scrollbar(b)) => Some(a.diff(b)),
            _ => None,
        }
    }

    pub(crate) fn is_interactive(&self) -> bool {
        match self {
            Self::Button(b) => !b.disabled,
            Self::IconButton(b) => !b.disabled,
            Self::Chip(c) => !c.disabled,
            Self::Slider(s) => !s.disabled && s.on_change.is_some(),
            Self::Scrollbar(s) => s.on_scroll_to.is_some() && s.has_overflow(),
            _ => false,
        }
    }

    /// Whether [`Self::interaction`] can return anything.
    pub(crate) fn has_interaction(&self) -> bool {
        matches!(
            self,
            Self::Button(_)
                | Self::IconButton(_)
                | Self::Chip(_)
                | Self::Slider(_)
                | Self::Scrollbar(_)
        )
    }

    pub(crate) fn interaction(&self) -> Interaction<Msg>
    where
        Msg: Clone,
    {
        match self {
            Self::Button(b) => b.interaction(),
            Self::IconButton(b) => b.interaction(),
            Self::Chip(c) => c.interaction(),
            Self::Slider(s) => s.interaction(),
            Self::Scrollbar(s) => s.interaction(),
            _ => Interaction::default(),
        }
    }

    /// Axis along which `drag` normalized fraction (`0.0..=1.0`) is computed.
    pub(crate) fn drag_axis(&self) -> Axis {
        match self {
            Self::Scrollbar(s) => s.axis,
            _ => Axis::Horizontal,
        }
    }

    /// Inset along the drag axis inside the widget's rect.
    pub(crate) fn drag_inset(&self) -> f32 {
        match self {
            Self::Slider(_) => controls::SLIDER_THUMB_RADIUS * crate::text::control_scale(),
            Self::Scrollbar(_) => 2.0,
            _ => 0.0,
        }
    }

    pub(crate) fn measure(
        &self,
        constraints: Constraints,
        scale: Scale,
        breakpoint: Breakpoint,
        text: &TextEngine,
        theme: &Theme,
        cached_text: &mut Option<CachedText>,
    ) -> Size {
        match self {
            Self::Label(l) => l.measure(constraints, scale, text, theme, cached_text),
            Self::Icon(i) => i.measure(constraints),
            Self::Button(b) => b.measure(constraints, scale, breakpoint, text, theme, cached_text),
            Self::IconButton(b) => b.measure(constraints, breakpoint),
            Self::Chip(c) => c.measure(constraints, scale, breakpoint, text, theme, cached_text),
            Self::Divider(d) => d.measure(constraints),
            Self::Slider(s) => s.measure(constraints),
            Self::Badge(b) => b.measure(constraints, scale, text, cached_text),
            Self::SearchField(f) => f.measure(constraints),
            Self::Diagram(d) => d.measure(constraints),
            Self::Logo(l) => l.measure(constraints),
            Self::Indicator(i) => i.measure(constraints),
            Self::Avatar(a) => a.measure(constraints),
            Self::AppLogo(a) => a.measure(constraints),
            Self::Scrollbar(s) => s.measure(constraints),
            Self::Custom(c) => c.0.measure(constraints, scale, breakpoint, text, theme),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "leaf paint dispatch borrows disjoint canvas, theme, text, icon, and node state"
    )]
    pub(crate) fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        breakpoint: Breakpoint,
        state: &WidgetState,
        theme: &Theme,
        text: &mut TextEngine,
        icons: &mut IconCache,
        cached_text: &mut Option<CachedText>,
        now: Instant,
    ) {
        match self {
            Self::Label(l) => l.paint(canvas, rect, scale, theme, text, cached_text),
            Self::Icon(i) => i.paint(canvas, rect, scale, theme, icons),
            Self::Button(b) => b.paint(
                canvas,
                rect,
                scale,
                breakpoint,
                state,
                theme,
                text,
                icons,
                cached_text,
            ),
            Self::IconButton(b) => b.paint(canvas, rect, scale, breakpoint, state, theme, icons),
            Self::Chip(c) => c.paint(
                canvas,
                rect,
                scale,
                breakpoint,
                state,
                theme,
                text,
                icons,
                cached_text,
            ),
            Self::Divider(d) => d.paint(canvas, rect, scale, theme),
            Self::Slider(s) => s.paint(canvas, rect, scale, theme),
            Self::Badge(b) => b.paint(canvas, rect, scale, theme, text, cached_text),
            Self::SearchField(f) => f.paint(canvas, rect, scale, theme, text, icons, cached_text),
            Self::Diagram(d) => d.paint(canvas, rect, scale, theme),
            Self::Logo(l) => l.paint(canvas, rect, scale, theme),
            Self::Indicator(i) => i.paint(canvas, rect, scale, theme),
            Self::Avatar(a) => a.paint(canvas, rect, scale, theme, text, cached_text),
            Self::AppLogo(a) => a.paint(canvas, rect, scale),
            Self::Scrollbar(s) => s.paint(canvas, rect, scale, state, theme, now),
            Self::Custom(c) => {
                c.0.paint(canvas, rect, scale, breakpoint, state, theme, text, icons)
            }
        }
    }
}

pub(crate) fn get_or_layout_text<'a>(
    cached: &'a mut Option<CachedText>,
    content: &str,
    style: crate::text::TextStyle,
    max_width_logical: Option<f32>,
    scale: Scale,
    engine: &TextEngine,
) -> &'a TextLayout {
    let max_w_key = max_width_logical.map(|w| {
        if w.is_finite() {
            scale.to_physical_i32(w)
        } else {
            i32::MAX
        }
    });
    let key = (
        style.cache_key_bits(),
        scale.to_scale_120() as u16,
        max_w_key,
    );
    let matches = cached
        .as_ref()
        .is_some_and(|c| c.text == content && c.fits(key));
    if !matches {
        let layout = engine.layout_text(content, style, max_width_logical, scale);
        *cached = Some(CachedText {
            text: content.to_owned(),
            key,
            layout,
        });
    }
    &cached
        .as_ref()
        .expect("cached text was just populated")
        .layout
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared icon-and-label helper borrows disjoint canvas, text, icon, and cache state"
)]
pub(crate) fn paint_icon_and_label(
    canvas: &mut Canvas<'_>,
    inner: Rect,
    rect_px: crystal_renderer::Rect,
    scale: Scale,
    icon: Option<crate::icon::IconName>,
    icon_size: f32,
    gap: f32,
    label: &str,
    style: crate::text::TextStyle,
    fg: u32,
    engine: &mut TextEngine,
    icons: &mut IconCache,
    cached_text: &mut Option<CachedText>,
) {
    let icon_extra = if icon.is_some() { icon_size + gap } else { 0.0 };
    let avail_text_w = (inner.width - icon_extra).max(0.0);
    let layout = get_or_layout_text(cached_text, label, style, Some(avail_text_w), scale, engine);
    let content_w = icon_extra + layout.logical_size().width;
    let start_x = inner.x + ((inner.width - content_w) * 0.5).max(0.0);

    let mut text_x = start_x;
    if let Some(icon_name) = icon {
        let icon_px = scale.to_physical_u32(icon_size).clamp(1, 256) as u16;
        let ix = scale.to_physical_i32(start_x);
        let iy = rect_px.y + ((rect_px.height as i32 - i32::from(icon_px)) / 2);
        icons.draw(canvas, ix, iy, icon_name, icon_px, fg);
        text_x += icon_extra;
    }

    let text_rect = Rect::new(text_x, inner.y, avail_text_w, inner.height);
    let text_rect_px = scale.to_physical_rect(text_rect);
    engine.draw_layout(
        canvas,
        text_rect_px,
        layout,
        crate::text::TextAlign::Start,
        fg,
    );
}

mod file_views;
pub use file_views::{Breadcrumb, GridView, InlineRename, ListView, SubGroup};

pub mod settings;
