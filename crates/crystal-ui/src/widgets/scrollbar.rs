//! Auto-hiding transparent overlay [`Scrollbar`] widget and shared thumb
//! renderer used by both [`Scrollbar`] and [`crate::layout::Scroll`].

use crate::geom::{Constraints, Point, Radii, Rect, Scale, Size};
use crate::layout::Axis;
use crate::theme::{ColorToken, Theme, with_alpha_factor};
use crate::tree::WidgetState;
use crate::widgets::{Interaction, LeafDiff};
use crystal_renderer::{Canvas, CornerRadii};
use std::time::Instant;

/// Interactive hit-target width (vertical) or height (horizontal) of an
/// overlay [`Scrollbar`] in logical pixels.
pub const SCROLLBAR_HIT_WIDTH: f32 = 10.0;

/// Resting thumb opacity multiplier for [`crate::layout::Scroll`] containers
/// whenever their content overflows the viewport. Keeps scrollbars visible at
/// rest with zero idle timers, while brightening to `1.0` on scroll or hover.
pub(crate) const SCROLLBAR_REST_OPACITY: f32 = 0.65;

const SCROLLBAR_MARGIN: f32 = 2.0;
const SCROLLBAR_MIN_THUMB: f32 = 20.0;

/// Auto-hiding overlay scrollbar for externally managed scrollables (such as
/// Onyx's 10,000-line terminal scrollback buffer).
///
/// The scrollbar stays invisible (`opacity == 0`) while idle and never eats
/// into content columns. Incrementing [`Self::activity`] reveals the thumb,
/// holds it visible for `SCROLLBAR_HOLD_DURATION` (900 ms), and fades it out
/// over `SCROLLBAR_FADE_DURATION` (160 ms), leaving zero idle timers once hidden.
#[derive(Clone, Debug)]
pub struct Scrollbar<Msg> {
    pub axis: Axis,
    pub offset: f32,
    pub viewport_extent: f32,
    pub content_extent: f32,
    pub activity_seq: u64,
    pub on_scroll_to: Option<fn(f32) -> Msg>,
}

impl<Msg> Scrollbar<Msg> {
    pub fn vertical(offset: f32, viewport_extent: f32, content_extent: f32) -> Self {
        Self {
            axis: Axis::Vertical,
            offset: offset.max(0.0),
            viewport_extent: viewport_extent.max(0.0),
            content_extent: content_extent.max(0.0),
            activity_seq: 0,
            on_scroll_to: None,
        }
    }

    pub fn horizontal(offset: f32, viewport_extent: f32, content_extent: f32) -> Self {
        Self {
            axis: Axis::Horizontal,
            offset: offset.max(0.0),
            viewport_extent: viewport_extent.max(0.0),
            content_extent: content_extent.max(0.0),
            activity_seq: 0,
            on_scroll_to: None,
        }
    }

    /// Monotonic counter bumped by the caller on scroll/navigation events to
    /// reveal the overlay thumb and restart its auto-hide deadline.
    pub fn activity(mut self, seq: u64) -> Self {
        self.activity_seq = seq;
        self
    }

    /// Enables pointer scrubbing along the thumb track (`0.0..=1.0`).
    pub fn on_scroll_to(mut self, on_scroll_to: fn(f32) -> Msg) -> Self {
        self.on_scroll_to = Some(on_scroll_to);
        self
    }

    pub(crate) fn has_overflow(&self) -> bool {
        self.content_extent > self.viewport_extent + 0.5
    }

    pub(crate) fn interaction(&self) -> Interaction<Msg>
    where
        Msg: Clone,
    {
        if self.has_overflow() {
            Interaction {
                drag: self.on_scroll_to,
                ..Interaction::default()
            }
        } else {
            Interaction::default()
        }
    }

    pub(crate) fn diff(&self, other: &Self) -> LeafDiff {
        if self.axis != other.axis {
            LeafDiff::Layout
        } else if (self.offset - other.offset).abs() > 0.01
            || (self.viewport_extent - other.viewport_extent).abs() > 0.01
            || (self.content_extent - other.content_extent).abs() > 0.01
            || self.activity_seq != other.activity_seq
        {
            LeafDiff::PaintOnly
        } else {
            LeafDiff::None
        }
    }

    pub(crate) fn measure(&self, constraints: Constraints) -> Size {
        let desired = match self.axis {
            Axis::Vertical => {
                let h = if constraints.max.height.is_finite() {
                    constraints.max.height
                } else {
                    constraints.min.height
                };
                Size::new(SCROLLBAR_HIT_WIDTH, h)
            }
            Axis::Horizontal => {
                let w = if constraints.max.width.is_finite() {
                    constraints.max.width
                } else {
                    constraints.min.width
                };
                Size::new(w, SCROLLBAR_HIT_WIDTH)
            }
        };
        constraints.constrain(desired)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn paint(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        scale: Scale,
        state: &WidgetState,
        theme: &Theme,
        now: Instant,
    ) {
        if rect.is_empty() {
            return;
        }
        let opacity = state.scrollbar_opacity.value(now);
        let clip_px = canvas.clip();
        let emphasized = state.hovered || state.pressed;
        paint_overlay_thumb(
            canvas,
            clip_px,
            rect,
            self.axis,
            self.offset,
            self.viewport_extent,
            self.content_extent,
            opacity,
            emphasized,
            theme,
            scale,
        );
    }
}

/// Returns the interactive hit strip along the trailing edge of `viewport`.
pub(crate) fn hit_rect(viewport: Rect, axis: Axis) -> Rect {
    match axis {
        Axis::Vertical => {
            let w = SCROLLBAR_HIT_WIDTH.min(viewport.width);
            Rect::new(viewport.right() - w, viewport.y, w, viewport.height)
        }
        Axis::Horizontal => {
            let h = SCROLLBAR_HIT_WIDTH.min(viewport.height);
            Rect::new(viewport.x, viewport.bottom() - h, viewport.width, h)
        }
    }
}

/// Computes the thumb rectangle in logical coordinates, or `None` when
/// `content_extent` does not overflow `viewport_extent`.
pub(crate) fn thumb_rect(
    track_rect: Rect,
    axis: Axis,
    offset: f32,
    viewport_extent: f32,
    content_extent: f32,
    thickness: f32,
) -> Option<Rect> {
    if content_extent <= viewport_extent + 0.5 {
        return None;
    }
    let margin = SCROLLBAR_MARGIN;
    let max_scroll = (content_extent - viewport_extent).max(1.0);
    let ratio = (viewport_extent / content_extent).clamp(0.0, 1.0);
    let scroll_frac = (offset / max_scroll).clamp(0.0, 1.0);
    Some(match axis {
        Axis::Vertical => {
            let track = (track_rect.height - margin * 2.0).max(16.0);
            let thumb_len = (track * ratio).clamp(SCROLLBAR_MIN_THUMB, track);
            let thumb_y = track_rect.y + margin + (track - thumb_len) * scroll_frac;
            Rect::new(
                track_rect.right() - thickness - margin,
                thumb_y,
                thickness,
                thumb_len,
            )
        }
        Axis::Horizontal => {
            let track = (track_rect.width - margin * 2.0).max(16.0);
            let thumb_len = (track * ratio).clamp(SCROLLBAR_MIN_THUMB, track);
            let thumb_x = track_rect.x + margin + (track - thumb_len) * scroll_frac;
            Rect::new(
                thumb_x,
                track_rect.bottom() - thickness - margin,
                thumb_len,
                thickness,
            )
        }
    })
}

/// Computes `(grab_offset, target_offset)` for a pointer press at `point`
/// inside `track_rect`. Pressing on the thumb keeps the current offset and
/// records the grab offset; pressing on the track jumps the thumb center to
/// `point`.
pub(crate) fn press_track(
    track_rect: Rect,
    axis: Axis,
    point: Point,
    offset: f32,
    viewport_extent: f32,
    content_extent: f32,
) -> Option<(f32, f32)> {
    let thumb = thumb_rect(
        track_rect,
        axis,
        offset,
        viewport_extent,
        content_extent,
        6.0,
    )?;
    let (pos, thumb_start, thumb_len) = match axis {
        Axis::Vertical => (point.y, thumb.y, thumb.height),
        Axis::Horizontal => (point.x, thumb.x, thumb.width),
    };
    if pos >= thumb_start && pos <= thumb_start + thumb_len {
        Some((pos - thumb_start, offset))
    } else {
        let grab = thumb_len * 0.5;
        let next = drag_offset(
            track_rect,
            axis,
            point,
            grab,
            viewport_extent,
            content_extent,
        );
        Some((grab, next))
    }
}

/// Computes the scroll offset for a thumb drag at `point` with the recorded
/// `grab_offset` along `axis`.
pub(crate) fn drag_offset(
    track_rect: Rect,
    axis: Axis,
    point: Point,
    grab_offset: f32,
    viewport_extent: f32,
    content_extent: f32,
) -> f32 {
    let max_scroll = (content_extent - viewport_extent).max(0.0);
    if max_scroll <= 0.0 {
        return 0.0;
    }
    let margin = SCROLLBAR_MARGIN;
    let ratio = (viewport_extent / content_extent).clamp(0.0, 1.0);
    let (track_start, track_len, pos) = match axis {
        Axis::Vertical => (
            track_rect.y + margin,
            (track_rect.height - margin * 2.0).max(16.0),
            point.y,
        ),
        Axis::Horizontal => (
            track_rect.x + margin,
            (track_rect.width - margin * 2.0).max(16.0),
            point.x,
        ),
    };
    let thumb_len = (track_len * ratio).clamp(SCROLLBAR_MIN_THUMB, track_len);
    let travel = (track_len - thumb_len).max(1.0);
    let frac = ((pos - grab_offset - track_start) / travel).clamp(0.0, 1.0);
    frac * max_scroll
}

/// Draws a thin pill overlay scrollbar thumb inside `track_rect`, inset from
/// the trailing edge. Used by both [`Scrollbar`] and [`crate::layout::Scroll`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint_overlay_thumb(
    canvas: &mut Canvas<'_>,
    clip_px: crystal_renderer::Rect,
    track_rect: Rect,
    axis: Axis,
    offset: f32,
    viewport_extent: f32,
    content_extent: f32,
    opacity: f32,
    emphasized: bool,
    theme: &Theme,
    scale: Scale,
) {
    if opacity <= 0.01 {
        return;
    }
    let thickness = if emphasized { 6.0 } else { 4.0 };
    let Some(thumb_logical) = thumb_rect(
        track_rect,
        axis,
        offset,
        viewport_extent,
        content_extent,
        thickness,
    ) else {
        return;
    };
    let alpha = if emphasized { 0.72 } else { 0.55 };
    let thumb_color = with_alpha_factor(theme.color(ColorToken::Text3), alpha * opacity);
    canvas.set_clip(clip_px);
    let thumb_px = scale.to_physical_rect(thumb_logical);
    let radius = CornerRadii::uniform(scale.to_physical_f32(thickness * 0.5));
    let _ = Radii::ZERO;
    canvas.rounded_fill_corners(thumb_px, radius, thumb_color);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HeadlessSurface;
    use crate::anim::{MotionPolicy, SCROLLBAR_FADE_DURATION, SCROLLBAR_HOLD_DURATION};
    use crate::event::PointerButton;
    use crate::layout::{Align, Stack};
    use crate::tree::{Node, WidgetId};
    use crystal_renderer::{SoftwareFont, Tokens};
    use std::time::Duration;

    #[derive(Clone, Debug, PartialEq)]
    enum Msg {
        Scrub(f32),
        BehindClick,
    }

    fn minimal_ttf() -> Vec<u8> {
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

        let mut hmtx = Vec::new();
        u16_be(&mut hmtx, 500);
        i16_be(&mut hmtx, 0);
        u16_be(&mut hmtx, 300);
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
        out
    }

    fn build_scene(seq: u64) -> Node<Msg> {
        let behind = Node::panel_box(crate::layout::PanelBox::new(Node::row(
            crate::layout::Row::new(Vec::new()),
        )))
        .fill_width()
        .fill_height()
        .on_click(Msg::BehindClick)
        .key("behind");
        let sb = Node::scrollbar(
            Scrollbar::vertical(50.0, 100.0, 500.0)
                .activity(seq)
                .on_scroll_to(Msg::Scrub),
        )
        .align_self(Align::End)
        .fill_height()
        .key("sb");
        Node::stack(Stack::new(vec![behind, sb]))
    }

    #[test]
    fn overlay_scrollbar_reveals_on_activity_auto_hides_and_passes_clicks_when_hidden() {
        let font = SoftwareFont::from_bytes(minimal_ttf()).unwrap();
        let mut s: HeadlessSurface<Msg> = HeadlessSurface::new(120, 100, Scale::ONE, font);
        let tokens = Tokens::derive(0.12, None, None, true);
        s.set_tokens(tokens);
        s.set_clear_color(Some(tokens.window));

        // Initial render with seq=0: hidden, zero idle deadlines, clicks pass through.
        s.render_node(build_scene(0));
        assert!(s.pixels().iter().all(|&p| p == tokens.window));
        assert_eq!(
            s.surface
                .tree
                .next_scrollbar_deadline(s.now, MotionPolicy::default()),
            None
        );
        let sb_rect = s.surface.tree.rect_of(WidgetId::from_str("sb")).unwrap();
        s.pointer_move(sb_rect.center().x, sb_rect.center().y);
        s.pointer_button(PointerButton::Left, true);
        assert_eq!(
            s.pointer_button(PointerButton::Left, false),
            vec![Msg::BehindClick]
        );

        // Activity seq=1 reveals scrollbar and schedules fade-in -> hold -> fade-out.
        s.pointer_leave();
        s.render_node(build_scene(1));
        s.advance(Duration::from_millis(90));
        s.render_dirty();
        assert!(s.pixels().iter().any(|&p| p != tokens.window));

        // Scrubbing while visible emits normalized 0.0..=1.0 vertical fraction.
        s.pointer_move(sb_rect.center().x, sb_rect.y + sb_rect.height * 0.5);
        let down = s.pointer_button(PointerButton::Left, true);
        assert!(matches!(down.as_slice(), [Msg::Scrub(f)] if (*f - 0.5).abs() < 0.05));
        let drag = s.pointer_move(sb_rect.center().x, sb_rect.y + sb_rect.height - 2.0);
        assert!(matches!(drag.as_slice(), [Msg::Scrub(f)] if (*f - 1.0).abs() < 0.02));
        s.pointer_button(PointerButton::Left, false);
        s.pointer_leave();
        s.render_dirty();

        // Advance past hold + fade durations -> returns to hidden with None deadline.
        s.advance(SCROLLBAR_HOLD_DURATION + Duration::from_millis(20));
        s.render_dirty();
        s.advance(SCROLLBAR_FADE_DURATION + Duration::from_millis(20));
        s.render_dirty();
        assert_eq!(
            s.surface
                .tree
                .next_scrollbar_deadline(s.now, MotionPolicy::default()),
            None
        );
        assert!(s.pixels().iter().all(|&p| p == tokens.window));
    }

    #[test]
    fn overlay_scrollbar_snaps_without_fade_when_motion_disabled() {
        let font = SoftwareFont::from_bytes(minimal_ttf()).unwrap();
        let mut s: HeadlessSurface<Msg> = HeadlessSurface::new(120, 100, Scale::ONE, font);
        s.surface.motion_policy = MotionPolicy {
            animations: false,
            ..MotionPolicy::default()
        };
        let tokens = Tokens::derive(0.84, None, None, true);
        s.set_tokens(tokens);
        s.set_clear_color(Some(tokens.window));

        s.render_node(build_scene(1));
        assert!(s.pixels().iter().any(|&p| p != tokens.window));
        s.advance(SCROLLBAR_HOLD_DURATION);
        s.render_dirty();
        assert_eq!(
            s.surface
                .tree
                .next_scrollbar_deadline(s.now, s.surface.motion_policy),
            None
        );
        assert!(s.pixels().iter().all(|&p| p == tokens.window));
    }
}
