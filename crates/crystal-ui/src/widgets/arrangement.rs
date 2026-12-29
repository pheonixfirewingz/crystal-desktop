//! The display arrangement (Refract › Displays): every screen as a tile
//! at its place on the desktop, dragged to where it stands on the desk so
//! the pointer crosses between screens where the person expects.
//!
//! The app owns the drag: it maps the widget-local points the node's
//! pointer handlers deliver with [`ArrangementView`], and places the moved
//! screen with [`snap`] so it always shares an edge with another.

use crate::event::Breakpoint;
use crate::geom::{Constraints, Point, Radii, Rect, Scale, Size};
use crate::icon::IconCache;
use crate::text::{FontWeight, TextAlign, TextEngine, TextStyle};
use crate::theme::Theme;
use crate::tree::{Node, WidgetState};
use crate::widgets::{CustomDiff, CustomWidget};
use crystal_renderer::Canvas;
use std::any::Any;
use std::sync::Arc;

/// The widget's logical size. Fixed, so the app maps pointer points the
/// same way the widget draws.
pub const ARRANGEMENT_SIZE: Size = Size::new(320.0, 180.0);

/// Space kept free around the screens, in widget units.
const MARGIN: f32 = 18.0;

/// The least edge two neighbouring screens share, in desktop units, so
/// the pointer has somewhere to cross.
const MIN_SHARED: i32 = 64;

/// A screen's place on the desktop, in logical units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl DisplayRect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    fn right(self) -> i32 {
        self.x + self.width
    }

    fn bottom(self) -> i32 {
        self.y + self.height
    }

    /// Whether the two cover a common area (touching edges do not).
    pub fn overlaps(self, other: Self) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// Whether the two touch along an edge at least [`MIN_SHARED`] long
    /// (or as long as the shorter side).
    pub fn shares_edge(self, other: Self) -> bool {
        let shared = |a0: i32, a1: i32, b0: i32, b1: i32, least: i32| {
            a1.min(b1) - a0.max(b0) >= least.min(MIN_SHARED)
        };
        let vertical = (self.right() == other.x || other.right() == self.x)
            && shared(
                self.y,
                self.bottom(),
                other.y,
                other.bottom(),
                self.height.min(other.height),
            );
        let horizontal = (self.bottom() == other.y || other.bottom() == self.y)
            && shared(
                self.x,
                self.right(),
                other.x,
                other.right(),
                self.width.min(other.width),
            );
        vertical || horizontal
    }

    fn with_origin(self, x: i32, y: i32) -> Self {
        Self { x, y, ..self }
    }
}

/// How desktop units map onto the widget: `widget = (desktop - origin) *
/// scale`. The app keeps one view for a whole drag so the tiles do not
/// rescale under the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ArrangementView {
    pub origin: (f32, f32),
    pub scale: f32,
}

impl ArrangementView {
    /// The view that fits every screen, centred, with room to drag one
    /// beside the others.
    pub fn fit(displays: &[DisplayRect]) -> Self {
        let Some(first) = displays.first() else {
            return Self {
                origin: (0.0, 0.0),
                scale: 1.0,
            };
        };
        let (mut left, mut top, mut right, mut bottom) =
            (first.x, first.y, first.right(), first.bottom());
        for display in displays {
            left = left.min(display.x);
            top = top.min(display.y);
            right = right.max(display.right());
            bottom = bottom.max(display.bottom());
        }
        let (width, height) = ((right - left).max(1) as f32, (bottom - top).max(1) as f32);
        let room_w = ARRANGEMENT_SIZE.width - MARGIN * 2.0;
        let room_h = ARRANGEMENT_SIZE.height - MARGIN * 2.0;
        let scale = (room_w / width).min(room_h / height);
        // Centre the box.
        let origin = (
            left as f32 - (ARRANGEMENT_SIZE.width / scale - width) / 2.0,
            top as f32 - (ARRANGEMENT_SIZE.height / scale - height) / 2.0,
        );
        Self { origin, scale }
    }

    /// The desktop point under widget point `point`.
    pub fn to_desktop(self, point: Point) -> (f32, f32) {
        (
            point.x / self.scale + self.origin.0,
            point.y / self.scale + self.origin.1,
        )
    }

    /// Where desktop rectangle `rect` shows in the widget.
    pub fn to_widget(self, rect: DisplayRect) -> Rect {
        Rect::new(
            (rect.x as f32 - self.origin.0) * self.scale,
            (rect.y as f32 - self.origin.1) * self.scale,
            rect.width as f32 * self.scale,
            rect.height as f32 * self.scale,
        )
    }

    /// The screen under widget point `point`, the topmost (last) first.
    pub fn display_at(self, displays: &[DisplayRect], point: Point) -> Option<usize> {
        let (x, y) = self.to_desktop(point);
        displays.iter().rposition(|d| {
            x >= d.x as f32 && x < d.right() as f32 && y >= d.y as f32 && y < d.bottom() as f32
        })
    }
}

/// Where a screen dragged to `wanted` goes: the nearest place beside one
/// of `others` that shares an edge with it and covers none of them.
/// Edges within `align_within` desktop units of a neighbour's line up
/// with it. `None` when no place fits (no others: `wanted` itself).
pub fn snap(others: &[DisplayRect], wanted: DisplayRect, align_within: i32) -> Option<DisplayRect> {
    if others.is_empty() {
        return Some(wanted);
    }
    let free = |candidate: DisplayRect| !others.iter().any(|o| o.overlaps(candidate));
    let distance =
        |c: DisplayRect| i64::from((c.x - wanted.x).abs()) + i64::from((c.y - wanted.y).abs());
    let mut best: Option<DisplayRect> = None;
    for &other in others {
        // Along the shared edge: stay where dragged, kept touching, with
        // the start, end, or centre lined up when close.
        let along = |at: i32, length: i32, start: i32, other_length: i32| {
            let least = MIN_SHARED.min(length).min(other_length);
            let low = start - length + least;
            let high = start + other_length - least;
            let at = at.clamp(low.min(high), high.max(low));
            [
                start,
                start + other_length - length,
                start + (other_length - length) / 2,
            ]
            .into_iter()
            .filter(|&aligned| (aligned - at).abs() <= align_within)
            .min_by_key(|&aligned| (aligned - at).abs())
            .unwrap_or(at)
        };
        let y = along(wanted.y, wanted.height, other.y, other.height);
        let x = along(wanted.x, wanted.width, other.x, other.width);
        let candidates = [
            wanted.with_origin(other.right(), y),
            wanted.with_origin(other.x - wanted.width, y),
            wanted.with_origin(x, other.bottom()),
            wanted.with_origin(x, other.y - wanted.height),
        ];
        for candidate in candidates {
            if free(candidate) && best.is_none_or(|b| distance(candidate) < distance(b)) {
                best = Some(candidate);
            }
        }
    }
    best
}

/// One screen's tile.
#[derive(Clone, Debug, PartialEq)]
pub struct ArrangedDisplay {
    pub rect: DisplayRect,
    /// Shown in the middle of the tile ("1", "2", …).
    pub label: String,
    /// What a screen reader says for it.
    pub description: String,
}

/// The arrangement widget: tiles for every screen, the selected one in
/// the accent.
#[derive(Clone, Debug, PartialEq)]
pub struct Arrangement {
    pub displays: Vec<ArrangedDisplay>,
    pub view: ArrangementView,
    pub selected: Option<usize>,
}

impl Arrangement {
    pub fn new(
        displays: Vec<ArrangedDisplay>,
        view: ArrangementView,
        selected: Option<usize>,
    ) -> Self {
        Self {
            displays,
            view,
            selected,
        }
    }

    /// The node; the app adds its pointer handlers.
    pub fn node<Msg>(self) -> Node<Msg> {
        Node::custom(Arc::new(self))
    }
}

impl CustomWidget for Arrangement {
    fn tag(&self) -> u64 {
        0x4152_5241_4e47_0001 // "ARRANG"
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn diff(&self, next: &dyn CustomWidget, _rect: Rect) -> CustomDiff {
        match next.as_any().downcast_ref::<Self>() {
            Some(next) if next == self => CustomDiff::None,
            Some(_) => CustomDiff::PaintAll,
            None => CustomDiff::Layout,
        }
    }

    fn measure(
        &self,
        constraints: Constraints,
        _scale: Scale,
        _breakpoint: Breakpoint,
        _text: &TextEngine,
        _theme: &Theme,
    ) -> Size {
        constraints.constrain(ARRANGEMENT_SIZE)
    }

    fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        _breakpoint: Breakpoint,
        _state: &WidgetState,
        theme: &Theme,
        text: &mut TextEngine,
        _icons: &mut IconCache,
    ) {
        if rect.is_empty() {
            return;
        }
        let tokens = theme.tokens();
        let border = scale.factor().max(1.0);
        let base = TextStyle::title();
        let style = base
            .with_weight(FontWeight::Semibold)
            .with_align(TextAlign::Center)
            .with_size(crate::text::scaled_text_size(base.size, theme.text_scale()));
        for (index, display) in self.displays.iter().enumerate() {
            let tile = self.view.to_widget(display.rect);
            // A hairline gap keeps neighbours apart.
            let tile = Rect::new(
                rect.x + tile.x + 1.0,
                rect.y + tile.y + 1.0,
                (tile.width - 2.0).max(1.0),
                (tile.height - 2.0).max(1.0),
            );
            let selected = self.selected == Some(index);
            let (fill, ink) = if selected {
                (tokens.accent, tokens.on_accent)
            } else {
                (tokens.window, tokens.text)
            };
            let px = scale.to_physical_rect(tile);
            let radii = Radii::uniform(6.0).to_physical(scale);
            canvas.rounded_fill_corners(px, radii, fill);
            canvas.rounded_border_corners(
                px,
                radii,
                border,
                if selected { tokens.accent } else { tokens.edge },
            );
            let layout = text.layout_text(&display.label, style, Some(tile.width), scale);
            let line = layout.logical_size().height.min(tile.height);
            let label = Rect::new(
                tile.x,
                tile.y + (tile.height - line) / 2.0,
                tile.width,
                line,
            );
            text.draw_layout(
                canvas,
                scale.to_physical_rect(label),
                &layout,
                style.align,
                ink,
            );
        }
    }

    fn describe(&self) -> Option<String> {
        Some(
            self.displays
                .iter()
                .map(|display| display.description.as_str())
                .collect::<Vec<_>>()
                .join("; "),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: DisplayRect = DisplayRect::new(0, 0, 1920, 1080);

    #[test]
    fn a_screen_dropped_on_another_moves_beside_it() {
        let placed = snap(&[LAPTOP], DisplayRect::new(1500, 100, 1920, 1080), 0).unwrap();
        assert_eq!(placed, DisplayRect::new(1920, 100, 1920, 1080));
        assert!(placed.shares_edge(LAPTOP));
    }

    #[test]
    fn a_screen_dragged_away_comes_back_to_touch() {
        let placed = snap(&[LAPTOP], DisplayRect::new(-300, -3000, 1920, 1080), 0).unwrap();
        assert_eq!(placed, DisplayRect::new(-300, -1080, 1920, 1080));
    }

    #[test]
    fn edges_line_up_when_close_and_always_share_some() {
        let placed = snap(&[LAPTOP], DisplayRect::new(1920, 40, 1920, 1080), 64).unwrap();
        assert_eq!(placed.y, 0);
        // Dragged almost past the corner: kept touching by MIN_SHARED.
        let placed = snap(&[LAPTOP], DisplayRect::new(2500, 1070, 1920, 1080), 0).unwrap();
        assert!(placed.shares_edge(LAPTOP), "{placed:?}");
    }

    #[test]
    fn no_place_covers_a_third_screen() {
        let right = DisplayRect::new(1920, 0, 1920, 1080);
        let placed = snap(&[LAPTOP, right], DisplayRect::new(1900, 10, 1280, 720), 0).unwrap();
        assert!(
            !placed.overlaps(LAPTOP) && !placed.overlaps(right),
            "{placed:?}"
        );
        assert!(placed.shares_edge(LAPTOP) || placed.shares_edge(right));
    }

    #[test]
    fn the_view_round_trips_and_finds_the_tile() {
        let displays = [LAPTOP, DisplayRect::new(1920, 0, 1920, 1080)];
        let view = ArrangementView::fit(&displays);
        let second = view.to_widget(displays[1]);
        let centre = Point::new(
            second.x + second.width / 2.0,
            second.y + second.height / 2.0,
        );
        assert_eq!(view.display_at(&displays, centre), Some(1));
        let (x, y) = view.to_desktop(centre);
        assert!((x - 2880.0).abs() < 1.0 && (y - 540.0).abs() < 1.0);
        assert!(second.x + second.width <= ARRANGEMENT_SIZE.width);
    }
}
