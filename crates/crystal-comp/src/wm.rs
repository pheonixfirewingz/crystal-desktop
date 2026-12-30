//! Pure window-management engine: Hyprland dwindle tiling, Windows-style
//! floating layout, edge and keyboard snapping, tile swapping, directional
//! focus, workspaces 1–9, and deadline-driven animations (200 ms tiling
//! relayout glide, 240 ms workspace horizontal slide, 1.1 s OSD pill).
//!
//! On outputs narrower than 640px the phone layout replaces all of that
//! (`plan/design.md`, "Phone layout"): one flat list of windows,
//! the focused one full screen between the status strip and the home bar,
//! and the home screen when nothing has focus. Workspaces, floating, and the
//! desktop layout mode are kept untouched for when the screen grows.

use crate::jelly::{JellyState, JellyWarp};
use crystal_renderer::{DecorationLayout, Rect, Theme, WindowState};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub const WORKSPACE_COUNT: usize = 9;
pub const MAX_WORKSPACE: u8 = (WORKSPACE_COUNT - 1) as u8;
pub const TILING_GAP: u32 = Theme::TILING_GAP;
pub const SNAP_GAP: u32 = 8;
pub const SNAP_EDGE_THRESHOLD: i32 = 6;
/// Distance from the top or bottom of the work area along the left/right edges
/// that selects a quarter snap target instead of a half.
pub const SNAP_CORNER_THRESHOLD: i32 = 96;
/// Hover dwell before the Windows 11-style snap layout popover appears over
/// the maximize button.
pub const SNAP_POPUP_HOVER_DELAY: Duration = Duration::from_millis(400);
pub const SNAP_POPUP_WIDTH: u32 = 244;
pub const SNAP_POPUP_HEIGHT: u32 = 140;
/// The bottom-right grab square inside a frame, and how far a corner grab
/// reaches along each edge.
pub const RESIZE_HANDLE_SIZE: i32 = 16;
/// How far a floating window's resize border reaches outside its frame.
/// It is invisible: only the pointer image shows it.
pub const RESIZE_BORDER_OUTSIDE: i32 = 8;
/// How far the border reaches inside a frame Crystal draws. Client-drawn
/// frames get none: their inside is the client's.
pub const RESIZE_BORDER_INSIDE: i32 = 5;
pub const MIN_CONTENT_WIDTH: u32 = 160;
pub const MIN_CONTENT_HEIGHT: u32 = 100;
pub const MIN_FRAME_WIDTH: u32 = MIN_CONTENT_WIDTH + 2;
pub const MIN_FRAME_HEIGHT: u32 = MIN_CONTENT_HEIGHT + Theme::TITLEBAR_HEIGHT + 2;
pub const TILING_GLIDE_DURATION: Duration = Duration::from_millis(Theme::ANIMATION_TILING_MS);
pub const WORKSPACE_SLIDE_DURATION: Duration = Duration::from_millis(Theme::ANIMATION_WORKSPACE_MS);
pub const OSD_PILL_DURATION: Duration = Duration::from_millis(Theme::OSD_DURATION_MS);
pub const FRAME_INTERVAL: Duration = Duration::from_millis(16);

pub type WindowId = (u64, u32);

/// Global workspace layout mode (`plan/design.md`, "Two layouts, one switch").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LayoutMode {
    #[default]
    Tiling,
    Floating,
}

impl LayoutMode {
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Tiling => 0,
            Self::Floating => 1,
        }
    }

    pub const fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Tiling),
            1 => Some(Self::Floating),
            _ => None,
        }
    }

    pub const fn toggle(self) -> Self {
        match self {
            Self::Tiling => Self::Floating,
            Self::Floating => Self::Tiling,
        }
    }

    pub const fn pill_label(self) -> &'static str {
        match self {
            Self::Tiling => "Tiling",
            Self::Floating => "Floating windows",
        }
    }
}

/// Cardinal direction for `Super+Arrows` focus and `Super+Shift+Arrows` swap/snap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    pub const fn from_evdev(key: u32) -> Option<Self> {
        match key {
            105 => Some(Self::Left),
            106 => Some(Self::Right),
            103 => Some(Self::Up),
            108 => Some(Self::Down),
            _ => None,
        }
    }

    pub const fn is_horizontal(self) -> bool {
        matches!(self, Self::Left | Self::Right)
    }
}

/// Floating window edge-snap and snap-layout target (`plan/design.md`, "Snapping (floating)").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapTarget {
    Left,
    Right,
    Maximize,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Left60,
    Right40,
    ThirdLeft,
    ThirdCenter,
    ThirdRight,
}

impl SnapTarget {
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Left => 0,
            Self::Right => 1,
            Self::Maximize => 2,
            Self::TopLeft => 3,
            Self::TopRight => 4,
            Self::BottomLeft => 5,
            Self::BottomRight => 6,
            Self::Left60 => 7,
            Self::Right40 => 8,
            Self::ThirdLeft => 9,
            Self::ThirdCenter => 10,
            Self::ThirdRight => 11,
        }
    }

    pub const fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Left),
            1 => Some(Self::Right),
            2 => Some(Self::Maximize),
            3 => Some(Self::TopLeft),
            4 => Some(Self::TopRight),
            5 => Some(Self::BottomLeft),
            6 => Some(Self::BottomRight),
            7 => Some(Self::Left60),
            8 => Some(Self::Right40),
            9 => Some(Self::ThirdLeft),
            10 => Some(Self::ThirdCenter),
            11 => Some(Self::ThirdRight),
            _ => None,
        }
    }
}

/// Active Windows 11-style snap layout popover anchored below a floating
/// window's maximize button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapLayoutPopup {
    pub window: WindowId,
    /// Anchor maximize button rect in output coordinates (used for bridge hit-test).
    pub button_rect: Rect,
    /// Popover box rect in output coordinates.
    pub rect: Rect,
    pub hovered_zone: Option<SnapTarget>,
}

/// Computes the anchored rect for the snap layout popover below `button_rect`,
/// clamped inside `output`.
pub fn snap_popup_rect(button_rect: Rect, display: Rect) -> Rect {
    let w = SNAP_POPUP_WIDTH.min(display.width.saturating_sub(16));
    let h = SNAP_POPUP_HEIGHT.min(display.height.saturating_sub(16));
    let (min_x, min_y) = (display.x + 8, display.y + 8);
    let ideal_x = button_rect.x + button_rect.width as i32 - w as i32 + 24;
    let max_x = (display.x + display.width as i32 - w as i32 - 8).max(min_x);
    let x = ideal_x.clamp(min_x, max_x);
    let below_y = button_rect.y + button_rect.height as i32 + 6;
    let max_y = (display.y + display.height as i32 - h as i32 - 8).max(min_y);
    let y = if below_y <= max_y {
        below_y
    } else {
        (button_rect.y - h as i32 - 6).max(min_y)
    };
    Rect {
        x,
        y,
        width: w,
        height: h,
    }
}

/// Returns the clickable snap zones inside `popup_rect` (in output coordinates):
/// 2×2 grid of layout presets:
/// - Top-left card: 50/50 halves (`Left`, `Right`)
/// - Top-right card: 60/40 split (`Left60`, `Right40`)
/// - Bottom-left card: 3-column thirds (`ThirdLeft`, `ThirdCenter`, `ThirdRight`)
/// - Bottom-right card: 2×2 quarters (`TopLeft`, `TopRight`, `BottomLeft`, `BottomRight`)
pub fn snap_popup_zones(popup_rect: Rect) -> Vec<(Rect, SnapTarget)> {
    let pad = 12i32;
    let card_gap = 10i32;
    let cell_gap = 3i32;
    let inner_w = (popup_rect.width as i32 - pad * 2 - card_gap).max(40);
    let inner_h = (popup_rect.height as i32 - pad * 2 - card_gap).max(28);
    let cw = inner_w / 2;
    let ch = inner_h / 2;
    let c0x = popup_rect.x + pad;
    let c1x = c0x + cw + card_gap;
    let r0y = popup_rect.y + pad;
    let r1y = r0y + ch + card_gap;

    let mut zones = Vec::with_capacity(11);
    // Card 1: 50/50 halves
    let half_w = (cw - cell_gap) / 2;
    zones.push((
        Rect {
            x: c0x,
            y: r0y,
            width: half_w as u32,
            height: ch as u32,
        },
        SnapTarget::Left,
    ));
    zones.push((
        Rect {
            x: c0x + half_w + cell_gap,
            y: r0y,
            width: (cw - half_w - cell_gap) as u32,
            height: ch as u32,
        },
        SnapTarget::Right,
    ));

    // Card 2: 60/40 split
    let w60 = ((cw - cell_gap) * 3) / 5;
    let w40 = cw - cell_gap - w60;
    zones.push((
        Rect {
            x: c1x,
            y: r0y,
            width: w60 as u32,
            height: ch as u32,
        },
        SnapTarget::Left60,
    ));
    zones.push((
        Rect {
            x: c1x + w60 + cell_gap,
            y: r0y,
            width: w40 as u32,
            height: ch as u32,
        },
        SnapTarget::Right40,
    ));

    // Card 3: 3-column thirds
    let tw = (cw - cell_gap * 2) / 3;
    let tw_last = cw - cell_gap * 2 - tw * 2;
    zones.push((
        Rect {
            x: c0x,
            y: r1y,
            width: tw as u32,
            height: ch as u32,
        },
        SnapTarget::ThirdLeft,
    ));
    zones.push((
        Rect {
            x: c0x + tw + cell_gap,
            y: r1y,
            width: tw as u32,
            height: ch as u32,
        },
        SnapTarget::ThirdCenter,
    ));
    zones.push((
        Rect {
            x: c0x + (tw + cell_gap) * 2,
            y: r1y,
            width: tw_last as u32,
            height: ch as u32,
        },
        SnapTarget::ThirdRight,
    ));

    // Card 4: 2×2 quarters
    let qw = (cw - cell_gap) / 2;
    let qh = (ch - cell_gap) / 2;
    let qw2 = cw - cell_gap - qw;
    let qh2 = ch - cell_gap - qh;
    zones.push((
        Rect {
            x: c1x,
            y: r1y,
            width: qw as u32,
            height: qh as u32,
        },
        SnapTarget::TopLeft,
    ));
    zones.push((
        Rect {
            x: c1x + qw + cell_gap,
            y: r1y,
            width: qw2 as u32,
            height: qh as u32,
        },
        SnapTarget::TopRight,
    ));
    zones.push((
        Rect {
            x: c1x,
            y: r1y + qh + cell_gap,
            width: qw as u32,
            height: qh2 as u32,
        },
        SnapTarget::BottomLeft,
    ));
    zones.push((
        Rect {
            x: c1x + qw + cell_gap,
            y: r1y + qh + cell_gap,
            width: qw2 as u32,
            height: qh2 as u32,
        },
        SnapTarget::BottomRight,
    ));
    zones
}

/// Hit-tests `(x, y)` against the zones of `popup_rect`.
pub fn snap_popup_zone_at(popup_rect: Rect, x: i32, y: i32) -> Option<SnapTarget> {
    snap_popup_zones(popup_rect)
        .into_iter()
        .find_map(|(r, target)| {
            (x >= r.x && x < r.x + r.width as i32 && y >= r.y && y < r.y + r.height as i32)
                .then_some(target)
        })
}

/// Whether `(x, y)` lies inside the popup, its anchor maximize button, or the
/// small vertical bridge connecting them.
pub fn snap_popup_contains_or_bridge(popup: SnapLayoutPopup, x: i32, y: i32) -> bool {
    let in_rect = |r: Rect, pad: i32| {
        x >= r.x - pad
            && x < r.x + r.width as i32 + pad
            && y >= r.y - pad
            && y < r.y + r.height as i32 + pad
    };
    if in_rect(popup.rect, 4) || in_rect(popup.button_rect, 2) {
        return true;
    }
    // Bridge corridor between maximize button and popover top/bottom edge.
    let top = popup.button_rect.y.min(popup.rect.y);
    let bottom = (popup.button_rect.y + popup.button_rect.height as i32)
        .max(popup.rect.y + popup.rect.height as i32);
    let left = popup.button_rect.x.min(popup.rect.x);
    let right = (popup.button_rect.x + popup.button_rect.width as i32)
        .max(popup.rect.x + popup.rect.width as i32);
    x >= left && x <= right && y >= top && y <= bottom
}

/// Icon diagram kind for the 1.1 s on-screen layout confirmation pill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OsdKind {
    Tiling,
    Floating,
}

/// Active 1.1 s on-screen confirmation pill ("Tiling", "Floating windows",
/// "Window floats", "Window tiled").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsdPill {
    pub kind: OsdKind,
    pub text: &'static str,
    pub expires_at: Instant,
}

/// Active 240 ms horizontal workspace slide transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceSlide {
    pub from: u8,
    pub to: u8,
    pub started_at: Instant,
    pub duration: Duration,
}

impl WorkspaceSlide {
    pub fn is_active(self, now: Instant) -> bool {
        !self.duration.is_zero() && now.saturating_duration_since(self.started_at) < self.duration
    }

    pub fn progress(self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return 1.0;
        }
        let elapsed = now.saturating_duration_since(self.started_at);
        if elapsed >= self.duration {
            return 1.0;
        }
        let t = (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        ease_out(t)
    }

    /// Horizontal pixel offsets `(dx_from, dx_to)` for the leaving and entering
    /// workspaces across an output of `output_width` pixels.
    pub fn offsets(self, output_width: u32, now: Instant) -> (i32, i32) {
        let dir = if self.to > self.from { 1.0f32 } else { -1.0f32 };
        let w = output_width as f32;
        let p = self.progress(now);
        let dx_from = (-dir * w * p).round() as i32;
        let dx_to = (dir * w * (1.0 - p)).round() as i32;
        (dx_from, dx_to)
    }
}

/// Active 200 ms rectangle glide transition for tiling relayouts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RectGlide {
    pub from: Rect,
    pub to: Rect,
    pub started_at: Instant,
    pub duration: Duration,
}

impl RectGlide {
    pub fn is_active(self, now: Instant) -> bool {
        !self.duration.is_zero() && now.saturating_duration_since(self.started_at) < self.duration
    }

    pub fn rect_at(self, now: Instant) -> Rect {
        if !self.is_active(now) {
            return self.to;
        }
        let elapsed = now.saturating_duration_since(self.started_at);
        let t = (elapsed.as_secs_f32() / self.duration.as_secs_f32()).clamp(0.0, 1.0);
        interpolate_rect(self.from, self.to, t)
    }
}

/// Crystal Desktop's single motion curve: `cubic-bezier(0.2, 0.8, 0.2, 1)`.
pub fn ease_out(t: f32) -> f32 {
    crystal_renderer::motion::ease_out(t)
}

/// Interpolates between `from` and `to` using [`ease_out`].
pub fn interpolate_rect(from: Rect, to: Rect, t: f32) -> Rect {
    let e = ease_out(t.clamp(0.0, 1.0));
    let lerp = |a: i32, b: i32| (a as f32 + (b - a) as f32 * e).round() as i32;
    let lerp_u32 = |a: u32, b: u32| (a as f32 + (b as f32 - a as f32) * e).round().max(1.0) as u32;
    Rect {
        x: lerp(from.x, to.x),
        y: lerp(from.y, to.y),
        width: lerp_u32(from.width, to.width),
        height: lerp_u32(from.height, to.height),
    }
}

/// Whether an output this size (compositor pixels) uses the phone layout.
pub const fn is_phone_output(output: (u32, u32)) -> bool {
    output.0 > 0 && output.0 < Theme::PHONE_MAX_WIDTH
}

/// The phone app area: full width, between the 36px status strip and the
/// 24px home bar.
pub fn phone_area(output: (u32, u32)) -> Rect {
    work_area(
        output,
        (Theme::PHONE_STATUS_HEIGHT, Theme::PHONE_HOME_BAR_HEIGHT),
    )
}

/// Finger travel on the phone home bar, in pixels (`dy` grows upward). The
/// front app follows it: up shrinks and raises the app, sideways slides it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PhoneDrag {
    pub dx: f64,
    pub dy: f64,
}

impl PhoneDrag {
    /// Where the front app's `rect` is drawn while the finger is at this
    /// offset during a home bar drag.
    pub fn apply(self, rect: Rect) -> Rect {
        if self.dy > 0.0 && self.dy > self.dx.abs() {
            let scale = (1.0 - self.dy / 700.0).max(0.6);
            let width = (f64::from(rect.width) * scale).round().max(1.0);
            let height = (f64::from(rect.height) * scale).round().max(1.0);
            let centre_x = f64::from(rect.x) + f64::from(rect.width) / 2.0;
            let centre_y = f64::from(rect.y) + f64::from(rect.height) / 2.0 - self.dy * 0.4;
            Rect {
                x: (centre_x - width / 2.0).round() as i32,
                y: (centre_y - height / 2.0).round() as i32,
                width: width as u32,
                height: height as u32,
            }
        } else if self.dx.abs() > self.dy.max(0.0) {
            Rect {
                x: rect.x + self.dx.round() as i32,
                ..rect
            }
        } else {
            rect
        }
    }

    /// Whether [`Self::apply`] changes the size (the buffer is then scaled).
    pub fn scales(self) -> bool {
        self.dy > 0.0 && self.dy > self.dx.abs()
    }
}

/// `frame` moved from area `from` to area `to`: at the same place relative
/// to the area, kept inside it.
pub fn move_frame(frame: Rect, from: Rect, to: Rect) -> Rect {
    if from == to {
        return frame;
    }
    clamp_floating_frame(
        to,
        Rect {
            x: frame.x - from.x + to.x,
            y: frame.y - from.y + to.y,
            ..frame
        },
    )
}

/// Usable desktop area between reserved top and bottom edges.
pub fn work_area(output: (u32, u32), reserved: (u32, u32)) -> Rect {
    let top = reserved.0.min(output.1 / 2);
    let bottom = reserved.1.min(output.1 / 2);
    Rect {
        x: 0,
        y: top as i32,
        width: output.0.max(1),
        height: output.1.saturating_sub(top + bottom).max(1),
    }
}

/// Hyprland dwindle tiling layout.
///
/// Each new window splits the space of the previous one along its longer side,
/// with `gap` px outer and inner gaps inside `area`. `flip_first` flips the
/// first split orientation (`Super+J`).
pub fn dwindle_rects(area: Rect, count: usize, flip_first: bool, gap: u32) -> Vec<Rect> {
    if count == 0 {
        return Vec::new();
    }
    let g = f64::from(gap);
    let outer_x = f64::from(area.x) + g;
    let outer_y = f64::from(area.y) + g;
    let outer_w = (f64::from(area.width) - 2.0 * g).max(1.0);
    let outer_h = (f64::from(area.height) - g).max(1.0);

    let mut out = Vec::with_capacity(count);
    let mut rx = outer_x;
    let mut ry = outer_y;
    let mut rw = outer_w;
    let mut rh = outer_h;

    for depth in 0..count {
        let remaining = count - depth;
        if remaining == 1 {
            out.push(round_rect(rx, ry, rw, rh));
            break;
        }
        let mut horiz = rw >= rh;
        if depth == 0 && flip_first {
            horiz = !horiz;
        }
        if horiz {
            let w1 = ((rw - g) / 2.0).max(1.0);
            out.push(round_rect(rx, ry, w1, rh));
            rx += w1 + g;
            rw = (rw - w1 - g).max(1.0);
        } else {
            let h1 = ((rh - g) / 2.0).max(1.0);
            out.push(round_rect(rx, ry, rw, h1));
            ry += h1 + g;
            rh = (rh - h1 - g).max(1.0);
        }
    }
    out
}

/// Rounds the edges, not the size: rounding origin and size separately can
/// push the far edge a pixel into the neighbouring gap at odd sizes.
fn round_rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    let (left, top) = (x.round(), y.round());
    Rect {
        x: left as i32,
        y: top as i32,
        width: ((x + w).round() - left).max(1.0) as u32,
        height: ((y + h).round() - top).max(1.0) as u32,
    }
}

/// Target frame rectangle for a floating snap zone.
pub fn snap_rect(area: Rect, target: SnapTarget) -> Rect {
    let g = f64::from(SNAP_GAP);
    let ax = f64::from(area.x);
    let ay = f64::from(area.y);
    let aw = f64::from(area.width);
    let ah = f64::from(area.height);
    let half_w = ((aw - 3.0 * g) / 2.0).max(1.0);
    let full_h = (ah - g).max(1.0);
    let half_h = ((ah - 3.0 * g) / 2.0).max(1.0);
    match target {
        SnapTarget::Maximize => area,
        SnapTarget::Left => round_rect(ax + g, ay + g, half_w, full_h),
        SnapTarget::Right => round_rect(ax + 2.0 * g + half_w, ay + g, half_w, full_h),
        SnapTarget::TopLeft => round_rect(ax + g, ay + g, half_w, half_h),
        SnapTarget::TopRight => round_rect(ax + 2.0 * g + half_w, ay + g, half_w, half_h),
        SnapTarget::BottomLeft => round_rect(ax + g, ay + 2.0 * g + half_h, half_w, half_h),
        SnapTarget::BottomRight => {
            round_rect(ax + 2.0 * g + half_w, ay + 2.0 * g + half_h, half_w, half_h)
        }
        SnapTarget::Left60 => {
            let w60 = ((aw - 3.0 * g) * 0.6).max(1.0);
            round_rect(ax + g, ay + g, w60, full_h)
        }
        SnapTarget::Right40 => {
            let w60 = ((aw - 3.0 * g) * 0.6).max(1.0);
            let w40 = ((aw - 3.0 * g) - w60).max(1.0);
            round_rect(ax + 2.0 * g + w60, ay + g, w40, full_h)
        }
        SnapTarget::ThirdLeft => {
            let tw = ((aw - 4.0 * g) / 3.0).max(1.0);
            round_rect(ax + g, ay + g, tw, full_h)
        }
        SnapTarget::ThirdCenter => {
            let tw = ((aw - 4.0 * g) / 3.0).max(1.0);
            round_rect(ax + 2.0 * g + tw, ay + g, tw, full_h)
        }
        SnapTarget::ThirdRight => {
            let tw = ((aw - 4.0 * g) / 3.0).max(1.0);
            round_rect(ax + 3.0 * g + 2.0 * tw, ay + g, tw, full_h)
        }
    }
}

/// Detects whether pointer `(x, y)` touches a screen edge or corner to trigger
/// floating snap preview (halves, quarters, or maximize).
pub fn snap_target_at(area: Rect, x: f64, y: f64) -> Option<SnapTarget> {
    let at_left = x <= f64::from(area.x + SNAP_EDGE_THRESHOLD);
    let at_right = x >= f64::from(area.x + area.width as i32 - SNAP_EDGE_THRESHOLD);
    let near_top = y <= f64::from(area.y + SNAP_CORNER_THRESHOLD);
    let near_bottom = y >= f64::from(area.y + area.height as i32 - SNAP_CORNER_THRESHOLD);
    if at_left {
        if near_top {
            Some(SnapTarget::TopLeft)
        } else if near_bottom {
            Some(SnapTarget::BottomLeft)
        } else {
            Some(SnapTarget::Left)
        }
    } else if at_right {
        if near_top {
            Some(SnapTarget::TopRight)
        } else if near_bottom {
            Some(SnapTarget::BottomRight)
        } else {
            Some(SnapTarget::Right)
        }
    } else if y <= f64::from(area.y + SNAP_EDGE_THRESHOLD) {
        Some(SnapTarget::Maximize)
    } else {
        None
    }
}

/// Clamps a floating window's frame to stay reachable inside `area`.
pub fn clamp_floating_frame(area: Rect, frame: Rect) -> Rect {
    clamp_floating_frame_with_min(area, frame, (MIN_FRAME_WIDTH, MIN_FRAME_HEIGHT))
}

/// Clamps a floating window's frame to at least `min_frame` (bounded by `area`)
/// and keeps it reachable inside `area`.
pub fn clamp_floating_frame_with_min(area: Rect, frame: Rect, min_frame: (u32, u32)) -> Rect {
    clamp_floating_frame_with_limits(area, frame, min_frame, (0, 0))
}

/// Clamps a floating window's frame between `min_frame` and `max_frame`
/// (zero: no maximum on that axis), bounded by `area`, and keeps it
/// reachable inside `area`.
pub fn clamp_floating_frame_with_limits(
    area: Rect,
    frame: Rect,
    min_frame: (u32, u32),
    max_frame: (u32, u32),
) -> Rect {
    let min_w = min_frame.0.max(MIN_FRAME_WIDTH).min(area.width);
    let min_h = min_frame.1.max(MIN_FRAME_HEIGHT).min(area.height);
    let max_w = if max_frame.0 > 0 {
        max_frame.0.clamp(min_w, area.width)
    } else {
        area.width
    };
    let max_h = if max_frame.1 > 0 {
        max_frame.1.clamp(min_h, area.height)
    } else {
        area.height
    };
    let width = frame.width.clamp(min_w, max_w).max(1);
    let height = frame.height.clamp(min_h, max_h).max(1);
    reachable_frame(
        area,
        Rect {
            width,
            height,
            ..frame
        },
    )
}

/// Moves `frame`, keeping its size, so it can still be grabbed: its title
/// bar stays inside `area` (never under a reserved edge such as the
/// taskbar) and 120 px of its width stays on screen.
pub fn reachable_frame(area: Rect, frame: Rect) -> Rect {
    let width = frame.width.max(1);
    let height = frame.height.max(1);
    let min_x = area.x - width as i32 + 120.min(width as i32);
    let max_x = (area.x + area.width as i32 - 120.min(width as i32)).max(min_x);
    let min_y = area.y;
    let max_y = (area.y + area.height as i32 - 40.min(height as i32)).max(min_y);
    Rect {
        x: frame.x.clamp(min_x, max_x),
        y: frame.y.clamp(min_y, max_y),
        ..frame
    }
}

/// Ensures a tiled window's frame is at least `min_frame` (bounded by `area`),
/// shifting it back inside `area` if expanding pushes it past the far edge.
fn clamp_tile_to_min(area: Rect, tile: Rect, min_frame: (u32, u32)) -> Rect {
    let min_w = min_frame.0.min(area.width);
    let min_h = min_frame.1.min(area.height);
    let width = tile.width.max(min_w).min(area.width).max(1);
    let height = tile.height.max(min_h).min(area.height).max(1);
    let max_x = area.x + area.width as i32 - width as i32;
    let max_y = area.y + area.height as i32 - height as i32;
    Rect {
        x: tile.x.min(max_x).max(area.x),
        y: tile.y.min(max_y).max(area.y),
        width,
        height,
    }
}

/// Finds the nearest neighbor window in `dir` from `from`.
pub fn neighbor_in_direction(
    candidates: &[(WindowId, Rect)],
    from: WindowId,
    dir: Direction,
) -> Option<WindowId> {
    let &(_, from_rect) = candidates.iter().find(|(id, _)| *id == from)?;
    let cx = f64::from(from_rect.x) + f64::from(from_rect.width) / 2.0;
    let cy = f64::from(from_rect.y) + f64::from(from_rect.height) / 2.0;
    let horiz = dir.is_horizontal();
    let mut best: Option<(WindowId, f64)> = None;
    for &(id, rect) in candidates {
        if id == from {
            continue;
        }
        let ox = f64::from(rect.x) + f64::from(rect.width) / 2.0;
        let oy = f64::from(rect.y) + f64::from(rect.height) / 2.0;
        let dx = ox - cx;
        let dy = oy - cy;
        let matches_dir = match dir {
            Direction::Left => dx < -1.0,
            Direction::Right => dx > 1.0,
            Direction::Up => dy < -1.0,
            Direction::Down => dy > 1.0,
        };
        if !matches_dir {
            continue;
        }
        let dist = if horiz {
            dx.abs() + 2.0 * dy.abs()
        } else {
            dy.abs() + 2.0 * dx.abs()
        };
        if best.is_none_or(|(_, best_dist)| dist < best_dist) {
            best = Some((id, dist));
        }
    }
    best.map(|(id, _)| id)
}

/// Bounds walks along `parent` links (clients may nest dialogs).
const MAX_TRANSIENT_DEPTH: usize = 8;

/// Per-window state owned by [`WindowManager`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManagedWindow {
    pub id: WindowId,
    pub workspace: u8,
    /// Per-window float flag in tiling mode (`Super+V`).
    pub floating: bool,
    pub maximized: bool,
    pub minimized: bool,
    pub fullscreen: bool,
    pub z_order: u64,
    /// Floating frame rectangle (including title bar and 1px border).
    pub float_frame: Rect,
    /// Floating frame remembered before the most recent Tiling -> Floating or snap/maximize.
    pub remembered_float_frame: Rect,
    /// Pre-maximize / pre-snap floating frame for `Super+Shift+Down` restore.
    pub restore_frame: Option<Rect>,
    /// Current target frame rectangle computed by the active layout mode.
    pub target_frame: Rect,
    /// Active floating snap state (`Left` or `Right` half).
    pub snapped: Option<SnapTarget>,
    /// The client draws its own title bar: the frame is all content.
    pub client_decorated: bool,
    /// The toplevel this one is transient for (`xdg_toplevel.set_parent`):
    /// it floats, opens over the parent, and stays stacked above it.
    pub parent: Option<WindowId>,
    /// A modal dialog (`xdg_dialog_v1.set_modal`): focusing the parent
    /// focuses this window instead.
    pub modal: bool,
    /// Stays stacked above normal tiled and floating windows.
    pub always_on_top: bool,
    /// Compact Picture-in-Picture floating always-on-top corner window.
    pub pip: bool,
    /// Frame saved before entering Picture-in-Picture, restored when leaving.
    pub pre_pip_frame: Option<Rect>,
    /// Whether the window was explicitly floating before entering PiP.
    pub pre_pip_floating: bool,
    /// Client-requested minimum logical content size (`xdg_toplevel.set_min_size`).
    /// Zero in either axis means no client-specified minimum on that axis.
    pub min_content_size: (u32, u32),
    /// Client-requested maximum logical content size (`xdg_toplevel.set_max_size`).
    /// Zero in either axis means no maximum on that axis.
    pub max_content_size: (u32, u32),
}

impl ManagedWindow {
    /// The client asked for one size only (minimum and maximum equal): such
    /// a window floats even in tiling mode, since a tile would not fit it.
    pub const fn is_fixed_size(&self) -> bool {
        let (min, max) = (self.min_content_size, self.max_content_size);
        min.0 > 0 && min.1 > 0 && min.0 == max.0 && min.1 == max.1
    }

    /// Maximum frame size (including server chrome when present); zero on
    /// an axis without a maximum.
    pub fn max_frame_size(&self) -> (u32, u32) {
        let chrome = if self.client_decorated {
            (0, 0)
        } else {
            (2, Theme::TITLEBAR_HEIGHT + 2)
        };
        let axis = |max: u32, chrome: u32| if max > 0 { max + chrome } else { 0 };
        (
            axis(self.max_content_size.0, chrome.0),
            axis(self.max_content_size.1, chrome.1),
        )
    }

    pub const fn is_floating(&self, mode: LayoutMode) -> bool {
        matches!(mode, LayoutMode::Floating) || self.floating
    }

    pub const fn is_tiled(&self, mode: LayoutMode) -> bool {
        matches!(mode, LayoutMode::Tiling) && !self.floating && !self.fullscreen
    }

    /// Minimum frame size (including server chrome when present) for this window.
    pub fn min_frame_size(&self) -> (u32, u32) {
        let min_cw = self.min_content_size.0.max(MIN_CONTENT_WIDTH);
        let min_ch = self.min_content_size.1.max(MIN_CONTENT_HEIGHT);
        if self.client_decorated {
            (min_cw, min_ch)
        } else {
            (min_cw + 2, min_ch + Theme::TITLEBAR_HEIGHT + 2)
        }
    }
}

/// Pure window manager for Crystal Desktop.
#[derive(Clone, Debug)]
pub struct WindowManager {
    layout_mode: LayoutMode,
    active_workspace: u8,
    flip_split: [bool; WORKSPACE_COUNT],
    windows: Vec<ManagedWindow>,
    focused: Option<WindowId>,
    next_z: u64,
    animations_enabled: bool,
    jelly_enabled: bool,
    jelly: JellyState,
    workspace_slide: Option<WorkspaceSlide>,
    glides: HashMap<WindowId, RectGlide>,
    osd_pill: Option<OsdPill>,
    snap_preview: Option<Rect>,
    /// Phone layout: one full-screen app (the focused one) or the home
    /// screen (no focus).
    phone: bool,
    /// Home-bar finger travel the front app follows, while a swipe lasts.
    phone_drag: Option<PhoneDrag>,
    /// Windows minimized by Show Desktop (`Super+D`) on the active workspace,
    /// restored if Show Desktop is toggled again before the user focuses another window.
    show_desktop_hidden: Vec<WindowId>,
    /// Displays beyond the primary: where each shows the desktop
    /// (logical). Empty with one display.
    heads: Vec<Rect>,
    /// The workspace each display shows, the primary first. The focused
    /// display's entry is stale: it shows `active_workspace`.
    shown: Vec<u8>,
    /// The display with the focus (the pointer's): `0` is the primary.
    focused_head: usize,
    /// The primary's logical size when the displays were last laid out.
    primary_size: Option<(u32, u32)>,
    /// The display each workspace was last shown on.
    home: [u8; WORKSPACE_COUNT],
}

impl Default for WindowManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowManager {
    pub fn new() -> Self {
        Self {
            layout_mode: LayoutMode::Tiling,
            active_workspace: 0,
            flip_split: [false; WORKSPACE_COUNT],
            windows: Vec::new(),
            focused: None,
            next_z: 10,
            animations_enabled: true,
            jelly_enabled: false,
            jelly: JellyState::default(),
            workspace_slide: None,
            glides: HashMap::new(),
            osd_pill: None,
            snap_preview: None,
            phone: false,
            phone_drag: None,
            show_desktop_hidden: Vec::new(),
            heads: Vec::new(),
            shown: vec![0],
            focused_head: 0,
            primary_size: None,
            home: [0; WORKSPACE_COUNT],
        }
    }

    /// Lays workspaces out on the displays: `areas` is every display's
    /// logical area, the primary (at the origin) first, and `previous` the
    /// index each one had before, `None` for a new one. Windows and
    /// workspaces stay on their display when it moves, the primary's place
    /// included. A new display shows the lowest workspace no display
    /// shows, an empty one when there is one; windows on a display that
    /// went move to the focused one, or the primary when that went too.
    pub fn set_heads(
        &mut self,
        areas: &[Rect],
        previous: &[Option<usize>],
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) {
        let heads: Vec<Rect> = areas.iter().skip(1).copied().collect();
        let old_count = self.head_count();
        let new_count = heads.len() + 1;
        let mut previous = previous.to_vec();
        previous.resize(new_count, None);
        // A new primary takes the place of a display that went.
        if previous[0].is_none() {
            previous[0] = (0..old_count).find(|old| !previous.contains(&Some(*old)));
        }
        let old_output = self.primary_size.replace(output).unwrap_or(output);
        let unmoved = new_count == old_count
            && previous
                .iter()
                .enumerate()
                .all(|(index, old)| *old == Some(index));
        if unmoved && heads == self.heads {
            return;
        }
        let now_at = |old: usize| previous.iter().position(|&index| index == Some(old));
        let old_shown = self.shown_workspaces();
        let old_areas: Vec<Rect> = (0..old_count)
            .map(|head| self.head_area(head, old_output, reserved))
            .collect();
        let old_heads: Vec<usize> = (0..WORKSPACE_COUNT as u8)
            .map(|ws| self.workspace_head(ws))
            .collect();
        self.heads = heads;
        let mut shown: Vec<Option<u8>> = previous
            .iter()
            .map(|old| old.and_then(|old| old_shown.get(old).copied()))
            .collect();
        self.focused_head = now_at(self.focused_head).unwrap_or(0);
        let target_ws = shown[self.focused_head].unwrap_or(self.active_workspace);
        let mut joining = Vec::new();
        for ws in 0..WORKSPACE_COUNT as u8 {
            let old = old_heads[usize::from(ws)];
            let (head, joins) = match now_at(old) {
                Some(head) => (head, ws),
                None if old_shown[old] == ws => (self.focused_head, target_ws),
                None => (0, ws),
            };
            self.home[usize::from(ws)] = if joins == ws { head as u8 } else { 0 };
            // The primary's own resize leaves its windows where they are.
            let from = old_areas[old];
            let to = if (old, head) == (0, 0) {
                from
            } else {
                self.head_area(head, output, reserved)
            };
            if joins == ws && from == to {
                continue;
            }
            for w in self.windows.iter_mut().filter(|w| w.workspace == ws) {
                w.float_frame = move_frame(w.float_frame, from, to);
                w.remembered_float_frame = move_frame(w.remembered_float_frame, from, to);
            }
            if joins != ws {
                joining.push(ws);
            }
        }
        for w in self
            .windows
            .iter_mut()
            .filter(|w| joining.contains(&w.workspace))
        {
            w.workspace = target_ws;
        }
        for head in 0..new_count {
            if shown[head].is_some() {
                continue;
            }
            let occupied = |ws: u8| self.windows.iter().any(|w| w.workspace == ws);
            let free = (0..WORKSPACE_COUNT as u8).filter(|ws| !shown.contains(&Some(*ws)));
            let next = free
                .clone()
                .find(|&ws| !occupied(ws))
                .or_else(|| free.clone().next())
                .unwrap_or(MAX_WORKSPACE);
            self.home[usize::from(next)] = head as u8;
            shown[head] = Some(next);
        }
        self.shown = shown.into_iter().flatten().collect();
        self.active_workspace = self.shown[self.focused_head];
        self.workspace_slide = None;
        if !self.focused.is_some_and(|id| self.window_on_shown(id)) {
            self.focused = self.top_window(self.active_workspace);
        }
        self.relayout_all(output, reserved, now);
    }

    /// How many displays there are.
    pub fn head_count(&self) -> usize {
        self.heads.len() + 1
    }

    /// The workspace each display shows, the primary first.
    pub fn shown_workspaces(&self) -> Vec<u8> {
        let mut shown = self.shown.clone();
        shown.resize(self.head_count(), 0);
        shown[self.focused_head] = self.active_workspace;
        shown
    }

    /// The display showing `workspace`, if any.
    fn head_showing(&self, workspace: u8) -> Option<usize> {
        if workspace == self.active_workspace {
            return Some(self.focused_head);
        }
        (0..self.head_count()).find(|&head| {
            head != self.focused_head && self.shown.get(head).copied() == Some(workspace)
        })
    }

    /// The display `workspace` belongs to: the one showing it, else the
    /// one it was last shown on.
    pub fn workspace_head(&self, workspace: u8) -> usize {
        self.head_showing(workspace).unwrap_or_else(|| {
            usize::from(self.home[usize::from(workspace.min(MAX_WORKSPACE))]).min(self.heads.len())
        })
    }

    /// Display `head`'s usable area: its rectangle minus the shell's
    /// reservations (every display has its own taskbar).
    pub fn head_area(&self, head: usize, output: (u32, u32), reserved: (u32, u32)) -> Rect {
        match head.checked_sub(1).and_then(|index| self.heads.get(index)) {
            Some(&area) => {
                let inner = work_area((area.width, area.height), reserved);
                Rect {
                    x: area.x + inner.x,
                    y: area.y + inner.y,
                    ..inner
                }
            }
            None => work_area(output, reserved),
        }
    }

    /// Display `head`'s whole area (fullscreen windows).
    pub fn head_rect(&self, head: usize, output: (u32, u32)) -> Rect {
        match head.checked_sub(1).and_then(|index| self.heads.get(index)) {
            Some(&area) => area,
            None => Rect {
                x: 0,
                y: 0,
                width: output.0.max(1),
                height: output.1.max(1),
            },
        }
    }

    /// The usable area of the display `workspace` belongs to.
    pub fn workspace_area(&self, workspace: u8, output: (u32, u32), reserved: (u32, u32)) -> Rect {
        self.head_area(self.workspace_head(workspace), output, reserved)
    }

    /// The display window `id` is on (the focused one for an unknown
    /// window).
    pub fn window_head(&self, id: WindowId) -> usize {
        self.window(id)
            .map_or(self.focused_head, |w| self.workspace_head(w.workspace))
    }

    /// The usable area of the display window `id` is on.
    pub fn window_area(&self, id: WindowId, output: (u32, u32), reserved: (u32, u32)) -> Rect {
        self.head_area(self.window_head(id), output, reserved)
    }

    /// The display showing logical point `(x, y)`, if any.
    pub fn head_at(&self, x: f64, y: f64, output: (u32, u32)) -> Option<usize> {
        (0..self.head_count()).find(|&head| {
            let rect = self.head_rect(head, output);
            x >= f64::from(rect.x)
                && y >= f64::from(rect.y)
                && x < f64::from(rect.x) + f64::from(rect.width)
                && y < f64::from(rect.y) + f64::from(rect.height)
        })
    }

    /// The focus follows the pointer onto display `head`: its workspace
    /// becomes the active one. Returns whether that changed.
    pub fn focus_head(&mut self, head: usize) -> bool {
        if head == self.focused_head || head >= self.head_count() || self.phone {
            return false;
        }
        self.shown.resize(self.head_count(), 0);
        self.shown[self.focused_head] = self.active_workspace;
        self.focused_head = head;
        self.active_workspace = self.shown[head];
        self.workspace_slide = None;
        if !self
            .focused
            .and_then(|id| self.window(id))
            .is_some_and(|w| w.workspace == self.active_workspace)
        {
            self.focused = self.top_window(self.active_workspace);
        }
        true
    }

    pub const fn focused_head(&self) -> usize {
        self.focused_head
    }

    fn window_on_shown(&self, id: WindowId) -> bool {
        self.window(id)
            .is_some_and(|w| self.head_showing(w.workspace).is_some())
    }

    /// Window `id` was dropped with its centre at `(x, y)`: on another
    /// display it joins the workspace that display shows. Returns whether
    /// it moved.
    pub fn window_dropped(
        &mut self,
        id: WindowId,
        (x, y): (f64, f64),
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        if self.heads.is_empty() || self.phone {
            return false;
        }
        let Some(head) = self.head_at(x, y, output) else {
            return false;
        };
        let Some(w) = self.window(id) else {
            return false;
        };
        let from = w.workspace;
        if self.workspace_head(from) == head {
            return false;
        }
        let target = self.shown_workspaces()[head];
        if let Some(w) = self.window_mut(id) {
            w.workspace = target;
        }
        self.relayout_workspace(from, output, reserved, now, false);
        self.relayout_workspace(target, output, reserved, now, false);
        self.focus_head(head);
        true
    }

    pub const fn is_phone(&self) -> bool {
        self.phone
    }

    /// Enters or leaves the phone layout. Workspaces, floating flags, and
    /// the layout mode are kept for when the screen is desktop-sized again.
    pub fn set_phone(
        &mut self,
        phone: bool,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        if self.phone == phone {
            return false;
        }
        self.phone = phone;
        self.glides.clear();
        self.jelly.clear();
        self.workspace_slide = None;
        self.snap_preview = None;
        self.osd_pill = None;
        self.phone_drag = None;
        if phone
            && self
                .focused
                .and_then(|id| self.window(id))
                .is_some_and(|w| w.minimized)
        {
            self.focused = None;
        } else if !phone {
            let active_ws = self.active_workspace;
            let focus_ok = self
                .focused
                .and_then(|id| self.window(id))
                .is_some_and(|w| !w.minimized && w.workspace == active_ws);
            if !focus_ok {
                self.focused = self.top_window(active_ws);
            }
        }
        self.relayout_all(output, reserved, now);
        true
    }

    /// The app in front on a phone; `None` on the home screen or a desktop.
    pub fn phone_front(&self) -> Option<WindowId> {
        if !self.phone {
            return None;
        }
        self.focused
            .filter(|&id| self.window(id).is_some_and(|w| !w.minimized))
    }

    /// Open phone apps, most recently used first (the switcher's order).
    pub fn phone_recent(&self) -> Vec<WindowId> {
        let mut open: Vec<&ManagedWindow> = self.windows.iter().filter(|w| !w.minimized).collect();
        open.sort_by_key(|w| std::cmp::Reverse(w.z_order));
        open.into_iter().map(|w| w.id).collect()
    }

    /// Brings the previous (`step < 0`) or next open app to the front (a
    /// sideways swipe on the home bar). Returns the new front app.
    pub fn phone_cycle(&mut self, step: i32) -> Option<WindowId> {
        let open: Vec<WindowId> = self
            .windows
            .iter()
            .filter(|w| !w.minimized)
            .map(|w| w.id)
            .collect();
        let current = self.phone_front()?;
        if open.len() < 2 || step == 0 {
            return None;
        }
        let index = open.iter().position(|&id| id == current)? as i32;
        let next = open[(index + step.signum()).rem_euclid(open.len() as i32) as usize];
        self.set_focused(Some(next));
        Some(next)
    }

    /// Shows the phone home screen. Every app stays open.
    pub fn phone_go_home(&mut self) {
        self.focused = None;
        self.phone_drag = None;
    }

    pub const fn phone_drag(&self) -> Option<PhoneDrag> {
        self.phone_drag
    }

    pub fn set_phone_drag(&mut self, drag: Option<PhoneDrag>) {
        self.phone_drag = drag;
    }

    /// Whether window `id` (on `workspace`) is drawn and takes input now:
    /// on a phone only the front app, on a desktop the active workspace.
    pub fn shows_window(&self, id: WindowId, workspace: u8) -> bool {
        if self.phone {
            self.phone_front() == Some(id)
        } else {
            self.head_showing(workspace).is_some()
        }
    }

    /// Like [`Self::shows_window`], but includes the workspace that is
    /// sliding out.
    pub fn shows_window_at(&self, id: WindowId, workspace: u8, now: Instant) -> bool {
        if self.phone {
            self.phone_front() == Some(id)
        } else {
            self.is_workspace_visible_at(workspace, now)
        }
    }

    pub const fn layout_mode(&self) -> LayoutMode {
        self.layout_mode
    }

    pub const fn active_workspace(&self) -> u8 {
        self.active_workspace
    }

    pub const fn focused(&self) -> Option<WindowId> {
        self.focused
    }

    /// Focuses and raises `focus`, with the dialogs open over it. A modal
    /// dialog takes the focus from its parent.
    pub fn set_focused(&mut self, focus: Option<WindowId>) {
        let Some(id) = focus.filter(|&id| self.contains(id)) else {
            self.focused = None;
            return;
        };
        // Raise from the outermost parent so the whole family stays in
        // order above other windows.
        let mut root = id;
        for _ in 0..MAX_TRANSIENT_DEPTH {
            match self.window(root).and_then(|w| w.parent) {
                Some(parent) if self.contains(parent) => root = parent,
                _ => break,
            }
        }
        if let Some(win) = self.window_mut(id) {
            win.minimized = false;
        }
        self.raise_family(root, 0);
        self.focused = Some(self.modal_target(id));
    }

    /// Whether `id` is `ancestor` or one of its transient children, at any
    /// depth. A parent chain deeper than the walk counts as one, so no
    /// loop can form through it.
    pub fn descends_from(&self, id: WindowId, ancestor: WindowId) -> bool {
        let mut cursor = id;
        for _ in 0..=MAX_TRANSIENT_DEPTH {
            if cursor == ancestor {
                return true;
            }
            match self.window(cursor).and_then(|w| w.parent) {
                Some(parent) => cursor = parent,
                None => return false,
            }
        }
        true
    }

    /// Raises `id`, then its non-minimized dialogs above it in their
    /// current order, recursively.
    fn raise_family(&mut self, id: WindowId, depth: usize) {
        let Some(win) = self.windows.iter_mut().find(|w| w.id == id) else {
            return;
        };
        self.next_z += 1;
        win.z_order = self.next_z;
        if depth >= MAX_TRANSIENT_DEPTH {
            return;
        }
        let mut children: Vec<(u64, WindowId)> = self
            .windows
            .iter()
            .filter(|w| w.parent == Some(id) && !w.minimized)
            .map(|w| (w.z_order, w.id))
            .collect();
        children.sort_unstable();
        for (_, child) in children {
            self.raise_family(child, depth + 1);
        }
    }

    /// The window that takes focus for `id`: its topmost modal dialog
    /// (and that dialog's own modal dialog), or `id` itself.
    pub fn modal_target(&self, id: WindowId) -> WindowId {
        let mut target = id;
        for _ in 0..MAX_TRANSIENT_DEPTH {
            let dialog = self
                .windows
                .iter()
                .filter(|w| w.parent == Some(target) && w.modal && !w.minimized)
                .max_by_key(|w| w.z_order);
            match dialog {
                Some(dialog) => target = dialog.id,
                None => break,
            }
        }
        target
    }

    /// Records the client's size limits for `id` (`set_min_size`,
    /// `set_max_size`; zero: none). A fixed-size window floats, and a
    /// floating frame is kept within the limits. Returns whether the
    /// window's workspace needs a new layout.
    pub fn set_size_limits(
        &mut self,
        id: WindowId,
        min: (u32, u32),
        max: (u32, u32),
        area: Rect,
    ) -> bool {
        let Some(win) = self.window_mut(id) else {
            return false;
        };
        if win.min_content_size == min && win.max_content_size == max {
            return false;
        }
        win.min_content_size = min;
        win.max_content_size = max;
        if win.is_fixed_size() {
            win.floating = true;
        }
        let (min_frame, max_frame) = (win.min_frame_size(), win.max_frame_size());
        win.float_frame =
            clamp_floating_frame_with_limits(area, win.float_frame, min_frame, max_frame);
        true
    }

    /// Records that `id` is transient for `parent` (a dialog when
    /// `modal`). Transient windows float. Returns whether anything changed.
    pub fn set_transient(&mut self, id: WindowId, parent: Option<WindowId>, modal: bool) -> bool {
        let parent =
            parent.filter(|&parent| self.contains(parent) && !self.descends_from(parent, id));
        let Some(win) = self.window_mut(id) else {
            return false;
        };
        let modal = modal && parent.is_some();
        if win.parent == parent && win.modal == modal {
            return false;
        }
        win.parent = parent;
        win.modal = modal;
        if parent.is_some() {
            win.floating = true;
        }
        true
    }

    pub const fn animations_enabled(&self) -> bool {
        self.animations_enabled
    }

    pub fn set_animations_enabled(&mut self, enabled: bool) {
        self.animations_enabled = enabled;
        if !enabled {
            self.glides.clear();
            self.jelly.clear();
            self.workspace_slide = None;
        }
    }

    pub const fn jelly_enabled(&self) -> bool {
        self.jelly_enabled
    }

    pub fn set_jelly_enabled(&mut self, enabled: bool) {
        self.jelly_enabled = enabled;
        if !enabled {
            self.jelly.clear();
        }
    }

    /// Whether desktop jelly-window deformation is currently active.
    pub const fn jelly_active(&self) -> bool {
        self.jelly_enabled && self.animations_enabled && !self.phone
    }

    /// Injects a movement impulse into `id`'s jelly spring when jelly windows
    /// are active in desktop mode.
    pub fn jelly_impulse(&mut self, id: WindowId, dx: f32, dy: f32, grab_v: f32, now: Instant) {
        if self.jelly_active() {
            self.jelly.impulse(id, dx, dy, grab_v, now);
        }
    }

    /// Clears any active jelly deformation on `id`.
    pub fn clear_jelly(&mut self, id: WindowId) {
        self.jelly.remove(id);
    }

    /// Current jelly deformation for `id`, or [`JellyWarp::NONE`] when disabled
    /// or settled.
    pub fn jelly_warp(&self, id: WindowId) -> JellyWarp {
        if self.jelly_active() {
            self.jelly.warp(id)
        } else {
            JellyWarp::NONE
        }
    }

    pub const fn snap_preview(&self) -> Option<Rect> {
        self.snap_preview
    }

    pub fn set_snap_preview(&mut self, preview: Option<Rect>) {
        self.snap_preview = preview;
    }

    pub fn osd_pill(&self, now: Instant) -> Option<&OsdPill> {
        self.osd_pill.as_ref().filter(|pill| now < pill.expires_at)
    }

    pub const fn workspace_slide(&self) -> Option<WorkspaceSlide> {
        self.workspace_slide
    }

    pub fn windows(&self) -> &[ManagedWindow] {
        &self.windows
    }

    pub fn window(&self, id: WindowId) -> Option<&ManagedWindow> {
        self.windows.iter().find(|w| w.id == id)
    }

    pub fn window_mut(&mut self, id: WindowId) -> Option<&mut ManagedWindow> {
        self.windows.iter_mut().find(|w| w.id == id)
    }

    pub fn contains(&self, id: WindowId) -> bool {
        self.windows.iter().any(|w| w.id == id)
    }

    pub fn is_window_tiled(&self, id: WindowId) -> bool {
        !self.phone
            && self
                .window(id)
                .is_some_and(|w| w.is_tiled(self.layout_mode))
    }

    pub fn is_window_floating(&self, id: WindowId) -> bool {
        !self.phone
            && self
                .window(id)
                .is_none_or(|w| w.is_floating(self.layout_mode))
    }

    pub fn flip_for_workspace(&self, workspace: u8) -> bool {
        self.flip_split
            .get(workspace as usize)
            .copied()
            .unwrap_or(false)
    }

    /// 9-bit bitmask of occupied workspaces (`bit w == 1` when workspace `w` has at least one window).
    pub fn workspace_occupancy(&self) -> u16 {
        let mut mask = 0u16;
        for win in &self.windows {
            if (win.workspace as usize) < WORKSPACE_COUNT {
                mask |= 1u16 << win.workspace;
            }
        }
        mask
    }

    /// Returns the topmost focus candidate on `workspace`.
    pub fn top_window(&self, workspace: u8) -> Option<WindowId> {
        if let Some(focus) = self.focused
            && let Some(w) = self.window(focus)
            && w.workspace == workspace
            && !w.minimized
        {
            return Some(focus);
        }
        self.windows
            .iter()
            .filter(|w| w.workspace == workspace && !w.minimized)
            .max_by_key(|w| w.z_order)
            .map(|w| w.id)
    }

    /// Stacking key for rendering and hit testing: tiled windows sit at rank 0,
    /// floating windows sit above tiles at rank 1, always-on-top and PiP windows
    /// sit above floating windows at rank 2, and fullscreen windows sit at rank 3.
    pub fn stacking_key(&self, id: WindowId) -> (u8, u64) {
        let Some(w) = self.window(id) else {
            return (1, 0);
        };
        let rank = if w.fullscreen {
            3
        } else if self.phone {
            0
        } else if w.always_on_top || w.pip {
            2
        } else if w.is_floating(self.layout_mode) {
            1
        } else {
            0
        };
        (rank, w.z_order)
    }

    /// Computes the frame rectangle a newly added window would receive on the
    /// active workspace.
    pub fn next_window_frame(
        &self,
        output: (u32, u32),
        reserved: (u32, u32),
        initial_content_size: (u32, u32),
    ) -> Rect {
        if self.phone {
            return phone_area(output);
        }
        let area = self.workspace_area(self.active_workspace, output, reserved);
        match self.layout_mode {
            LayoutMode::Tiling => {
                let tiled_count = self
                    .windows
                    .iter()
                    .filter(|w| {
                        w.workspace == self.active_workspace
                            && !w.minimized
                            && w.is_tiled(self.layout_mode)
                    })
                    .count();
                let rects = dwindle_rects(
                    area,
                    tiled_count + 1,
                    self.flip_for_workspace(self.active_workspace),
                    TILING_GAP,
                );
                rects.last().copied().unwrap_or(area)
            }
            LayoutMode::Floating => {
                let count_on_ws = self
                    .windows
                    .iter()
                    .filter(|w| w.workspace == self.active_workspace)
                    .count() as i32;
                let frame_w = (initial_content_size.0 + 2).min(area.width);
                let frame_h =
                    (initial_content_size.1 + Theme::TITLEBAR_HEIGHT + 2).min(area.height);
                let offset = (count_on_ws.rem_euclid(5)) * 28 - 40;
                let gx = area.x + (area.width as i32 - frame_w as i32) / 2 + offset;
                let gy = area.y + (area.height as i32 - frame_h as i32) / 2 + offset;
                clamp_floating_frame(
                    area,
                    Rect {
                        x: gx,
                        y: gy,
                        width: frame_w,
                        height: frame_h,
                    },
                )
            }
        }
    }

    /// Registers a window if not already present, returning `true` when newly inserted.
    pub fn insert_window(
        &mut self,
        id: WindowId,
        float_frame: Rect,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        if self.contains(id) {
            return false;
        }
        let area = self.workspace_area(self.active_workspace, output, reserved);
        let clamped_float = clamp_floating_frame(area, float_frame);
        self.next_z += 1;
        let z = self.next_z;
        let ws = self.active_workspace;
        self.windows.push(ManagedWindow {
            id,
            workspace: ws,
            floating: false,
            maximized: false,
            minimized: false,
            fullscreen: false,
            z_order: z,
            float_frame: clamped_float,
            remembered_float_frame: clamped_float,
            restore_frame: None,
            target_frame: clamped_float,
            snapped: None,
            client_decorated: false,
            parent: None,
            modal: false,
            always_on_top: false,
            pip: false,
            pre_pip_frame: None,
            pre_pip_floating: false,
            min_content_size: (0, 0),
            max_content_size: (0, 0),
        });
        self.focused = Some(id);
        self.relayout_workspace(ws, output, reserved, now, false);
        true
    }

    /// Adopts an existing window at its current frame without disturbing its
    /// rectangle until the next layout or user action.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the snapshot's window state, field for field"
    )]
    pub fn adopt_window(
        &mut self,
        id: WindowId,
        workspace: u8,
        frame: Rect,
        minimized: bool,
        maximized: bool,
        fullscreen: bool,
        floating: bool,
    ) {
        if self.contains(id) {
            return;
        }
        self.next_z += 1;
        self.windows.push(ManagedWindow {
            id,
            workspace: workspace.min(MAX_WORKSPACE),
            floating,
            maximized,
            minimized,
            fullscreen,
            z_order: self.next_z,
            float_frame: frame,
            remembered_float_frame: frame,
            restore_frame: None,
            target_frame: frame,
            snapped: None,
            client_decorated: false,
            parent: None,
            modal: false,
            always_on_top: false,
            pip: false,
            pre_pip_frame: None,
            pre_pip_floating: false,
            min_content_size: (0, 0),
            max_content_size: (0, 0),
        });
        if self.focused.is_none() && !minimized && workspace == self.active_workspace {
            self.focused = Some(id);
        }
    }

    /// Removes a closed/destroyed window and relayouts its workspace.
    pub fn remove_window(
        &mut self,
        id: WindowId,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        let Some(pos) = self.windows.iter().position(|w| w.id == id) else {
            return false;
        };
        let removed = self.windows.remove(pos);
        let ws = removed.workspace;
        self.glides.remove(&id);
        self.jelly.remove(id);
        // Dialogs of a closed window move up to its parent.
        for win in &mut self.windows {
            if win.parent == Some(id) {
                win.parent = removed.parent;
                win.modal &= removed.parent.is_some();
            }
        }
        if self.focused == Some(id) {
            self.focused = None;
            // On a phone, closing the app in front returns home.
            if !self.phone {
                // A closed dialog hands the focus back to its parent.
                self.focused = removed
                    .parent
                    .filter(|&parent| {
                        self.window(parent)
                            .is_some_and(|w| !w.minimized && w.workspace == self.active_workspace)
                    })
                    .map(|parent| self.modal_target(parent))
                    .or_else(|| self.top_window(self.active_workspace));
            }
        }
        self.relayout_workspace(ws, output, reserved, now, true);
        true
    }

    /// Switches between [`LayoutMode::Tiling`] and [`LayoutMode::Floating`].
    ///
    /// - **Tiling → Floating:** every tiled window keeps its current tiled
    ///   rectangle as its floating geometry (`float_frame = target_frame`),
    ///   while `remembered_float_frame` preserves the previous floating geometry.
    /// - **Floating → Tiling:** windows remember their floating geometry in
    ///   `float_frame` / `remembered_float_frame` and glide into the dwindle
    ///   layout over 200 ms.
    /// - Confirms the switch with a 1.1 s `"Tiling"` / `"Floating windows"` OSD pill.
    pub fn set_layout_mode(
        &mut self,
        mode: LayoutMode,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        if self.layout_mode == mode || self.phone {
            return false;
        }
        match mode {
            LayoutMode::Floating => {
                for w in &mut self.windows {
                    if !w.floating && !w.fullscreen {
                        w.remembered_float_frame = w.float_frame;
                        w.float_frame = w.target_frame;
                        w.maximized = false;
                        w.snapped = None;
                    }
                }
                self.layout_mode = LayoutMode::Floating;
                self.glides.clear();
            }
            LayoutMode::Tiling => {
                for w in &mut self.windows {
                    if !w.fullscreen && !w.maximized {
                        w.remembered_float_frame = w.float_frame;
                    }
                }
                self.layout_mode = LayoutMode::Tiling;
                for ws in 0..WORKSPACE_COUNT as u8 {
                    let animate = ws == self.active_workspace;
                    self.relayout_workspace(ws, output, reserved, now, animate);
                }
            }
        }
        self.osd_pill = Some(OsdPill {
            kind: match mode {
                LayoutMode::Tiling => OsdKind::Tiling,
                LayoutMode::Floating => OsdKind::Floating,
            },
            text: mode.pill_label(),
            expires_at: now + OSD_PILL_DURATION,
        });
        true
    }

    pub fn toggle_layout_mode(
        &mut self,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> LayoutMode {
        let next = self.layout_mode.toggle();
        self.set_layout_mode(next, output, reserved, now);
        self.layout_mode
    }

    /// Toggles per-window float (`Super+V`) in tiling mode.
    pub fn toggle_window_float(
        &mut self,
        id: WindowId,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        if self.layout_mode != LayoutMode::Tiling || self.phone {
            return false;
        }
        let area = self.window_area(id, output, reserved);
        let from = self.display_frame_at(id, now);
        self.next_z += 1;
        let z = self.next_z;
        let Some(w) = self.windows.iter_mut().find(|w| w.id == id) else {
            return false;
        };
        w.floating = !w.floating;
        let now_floating = w.floating;
        let ws = w.workspace;
        if now_floating {
            let min_frame = w.min_frame_size();
            let gw = w
                .target_frame
                .width
                .min((area.width * 60 + 50) / 100)
                .max(min_frame.0.min(area.width));
            let gh = w
                .target_frame
                .height
                .min((area.height * 70 + 50) / 100)
                .max(min_frame.1.min(area.height));
            let gx = w.target_frame.x + (w.target_frame.width as i32 - gw as i32) / 2;
            let gy = w.target_frame.y + (w.target_frame.height as i32 - gh as i32) / 2;
            w.float_frame = clamp_floating_frame_with_min(
                area,
                Rect {
                    x: gx,
                    y: gy,
                    width: gw,
                    height: gh,
                },
                min_frame,
            );
            w.maximized = false;
            w.snapped = None;
        }
        w.z_order = z;
        let animate = ws == self.active_workspace;
        self.relayout_workspace(ws, output, reserved, now, animate);
        // The relayout glides the windows that stay tiled (and one that
        // returns to its tile); a window lifting out of its tile glides to
        // its floating frame the same way instead of jumping.
        if now_floating
            && animate
            && self.animations_enabled
            && let Some(from) = from
            && let Some(to) = self.window(id).map(|w| w.target_frame)
            && from != to
        {
            self.glides.insert(
                id,
                RectGlide {
                    from,
                    to,
                    started_at: now,
                    duration: TILING_GLIDE_DURATION,
                },
            );
        }
        self.osd_pill = Some(OsdPill {
            kind: if now_floating {
                OsdKind::Floating
            } else {
                OsdKind::Tiling
            },
            text: if now_floating {
                "Window floats"
            } else {
                "Window tiled"
            },
            expires_at: now + OSD_PILL_DURATION,
        });
        true
    }

    /// Sets per-window floating state explicitly (used by `crystal_shell_v1.set_floating`).
    pub fn set_window_floating(
        &mut self,
        id: WindowId,
        floating: bool,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        let Some(current) = self.window(id).map(|w| w.floating) else {
            return false;
        };
        if current == floating {
            return false;
        }
        self.toggle_window_float(id, output, reserved, now)
    }

    /// Flips the first split direction on the active workspace (`Super+J`).
    pub fn toggle_split(&mut self, output: (u32, u32), reserved: (u32, u32), now: Instant) -> bool {
        let ws = self.active_workspace as usize;
        if ws >= WORKSPACE_COUNT || self.phone {
            return false;
        }
        self.flip_split[ws] = !self.flip_split[ws];
        self.relayout_workspace(self.active_workspace, output, reserved, now, true);
        true
    }

    /// Switches to `workspace` (`0..=8`), starting a 240 ms horizontal slide.
    pub fn set_workspace(
        &mut self,
        workspace: u8,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        let target = workspace.min(MAX_WORKSPACE);
        if target == self.active_workspace || self.phone {
            return false;
        }
        // Shown on another display: the focus goes there.
        if let Some(head) = self.head_showing(target) {
            self.focus_head(head);
            self.focused = self.top_window(target);
            return true;
        }
        let from = self.active_workspace;
        // Brought to this display from the one it was last on.
        let here = self.focused_head;
        let previous = self.workspace_head(target);
        if previous != here {
            let from_area = self.head_area(previous, output, reserved);
            let to_area = self.head_area(here, output, reserved);
            for w in self.windows.iter_mut().filter(|w| w.workspace == target) {
                w.float_frame = move_frame(w.float_frame, from_area, to_area);
                w.remembered_float_frame = move_frame(w.remembered_float_frame, from_area, to_area);
            }
        }
        self.home[usize::from(target)] = here as u8;
        self.active_workspace = target;
        self.relayout_workspace(target, output, reserved, now, false);
        // Windows slide across the primary only; elsewhere they would
        // slide over the neighbouring display.
        let duration = if self.animations_enabled && self.heads.is_empty() {
            WORKSPACE_SLIDE_DURATION
        } else {
            Duration::ZERO
        };
        self.workspace_slide = (!duration.is_zero()).then_some(WorkspaceSlide {
            from,
            to: target,
            started_at: now,
            duration,
        });
        self.focused = self.top_window(target);
        true
    }

    /// Steps to the next (`delta > 0`) or previous (`delta < 0`) workspace (`Super+Scroll`).
    pub fn step_workspace(
        &mut self,
        delta: i32,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        if delta == 0 {
            return false;
        }
        let target = if delta > 0 {
            (self.active_workspace + 1).min(MAX_WORKSPACE)
        } else {
            self.active_workspace.saturating_sub(1)
        };
        self.set_workspace(target, output, reserved, now)
    }

    /// Moves window `id` to `workspace` (`0..=8`, `Super+Shift+1..9`).
    pub fn move_to_workspace(
        &mut self,
        id: WindowId,
        workspace: u8,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        let target = workspace.min(MAX_WORKSPACE);
        if self.phone {
            return false;
        }
        let Some(w) = self.windows.iter_mut().find(|w| w.id == id) else {
            return false;
        };
        if w.workspace == target {
            return false;
        }
        let from = w.workspace;
        w.workspace = target;
        let (from_head, to_head) = (self.workspace_head(from), self.workspace_head(target));
        if from_head != to_head {
            let from_area = self.head_area(from_head, output, reserved);
            let to_area = self.head_area(to_head, output, reserved);
            if let Some(w) = self.window_mut(id) {
                w.float_frame = move_frame(w.float_frame, from_area, to_area);
                w.remembered_float_frame = move_frame(w.remembered_float_frame, from_area, to_area);
            }
        }
        self.relayout_workspace(from, output, reserved, now, from == self.active_workspace);
        self.relayout_workspace(
            target,
            output,
            reserved,
            now,
            target == self.active_workspace,
        );
        if self.focused == Some(id) && from == self.active_workspace {
            self.focused = None;
            self.focused = self.top_window(self.active_workspace);
        }
        true
    }

    /// Moves focus to the nearest neighbor in `dir` on the active workspace (`Super+Arrows`).
    pub fn focus_direction(&mut self, dir: Direction) -> Option<WindowId> {
        if self.phone {
            return None;
        }
        let from = self
            .focused
            .or_else(|| self.top_window(self.active_workspace))?;
        let candidates: Vec<(WindowId, Rect)> = self
            .windows
            .iter()
            .filter(|w| w.workspace == self.active_workspace && !w.minimized)
            .map(|w| (w.id, w.target_frame))
            .collect();
        let target = neighbor_in_direction(&candidates, from, dir)?;
        self.set_focused(Some(target));
        Some(target)
    }

    /// Swaps two windows in the workspace order and relayouts (`Super+drag` or
    /// titlebar drag in tiling mode).
    pub fn swap_windows(
        &mut self,
        a: WindowId,
        b: WindowId,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        if a == b {
            return false;
        }
        let Some(ia) = self.windows.iter().position(|w| w.id == a) else {
            return false;
        };
        let Some(ib) = self.windows.iter().position(|w| w.id == b) else {
            return false;
        };
        let ws = self.windows[ia].workspace;
        if self.windows[ib].workspace != ws {
            return false;
        }
        self.windows.swap(ia, ib);
        self.relayout_workspace(ws, output, reserved, now, ws == self.active_workspace);
        true
    }

    /// Swaps the focused tiled window with its neighbor in `dir` (`Super+Shift+Arrows` in tiling mode).
    pub fn swap_direction(
        &mut self,
        dir: Direction,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        let Some(from) = self
            .focused
            .or_else(|| self.top_window(self.active_workspace))
        else {
            return false;
        };
        if !self.is_window_tiled(from) {
            return false;
        }
        let candidates: Vec<(WindowId, Rect)> = self
            .windows
            .iter()
            .filter(|w| {
                w.workspace == self.active_workspace && !w.minimized && w.is_tiled(self.layout_mode)
            })
            .map(|w| (w.id, w.target_frame))
            .collect();
        let Some(neighbor) = neighbor_in_direction(&candidates, from, dir) else {
            return false;
        };
        self.swap_windows(from, neighbor, output, reserved, now)
    }

    /// Snaps a floating window to `target` (`Left`, `Right`, or `Maximize`).
    pub fn snap_window(
        &mut self,
        id: WindowId,
        target: SnapTarget,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        let area = self.window_area(id, output, reserved);
        let Some(w) = self.windows.iter_mut().find(|w| w.id == id) else {
            return false;
        };
        if !w.is_floating(self.layout_mode) {
            return false;
        }
        if !w.maximized && w.snapped.is_none() {
            w.restore_frame = Some(w.float_frame);
        }
        match target {
            SnapTarget::Maximize => {
                w.maximized = true;
                w.snapped = None;
                w.target_frame = area;
            }
            _ => {
                let rect = snap_rect(area, target);
                w.maximized = false;
                w.snapped = Some(target);
                w.float_frame = rect;
                w.target_frame = rect;
            }
        }
        let ws = w.workspace;
        self.relayout_workspace(ws, output, reserved, now, false);
        true
    }

    /// Sets or clears always-on-top for window `id`.
    pub fn set_always_on_top(&mut self, id: WindowId, always_on_top: bool) -> bool {
        let Some(w) = self.windows.iter_mut().find(|w| w.id == id) else {
            return false;
        };
        if w.always_on_top == always_on_top {
            return false;
        }
        w.always_on_top = always_on_top;
        true
    }

    /// Toggles always-on-top for window `id`, returning the new state.
    pub fn toggle_always_on_top(&mut self, id: WindowId) -> Option<bool> {
        let w = self.windows.iter_mut().find(|w| w.id == id)?;
        w.always_on_top = !w.always_on_top;
        Some(w.always_on_top)
    }

    /// Computes a compact Picture-in-Picture frame anchored to the bottom-right
    /// of `area`, preserving the window's current aspect ratio (default 16:9).
    pub fn pip_frame_for(area: Rect, current: Rect) -> Rect {
        let aspect = if current.width > 0 && current.height > 0 {
            (f64::from(current.width) / f64::from(current.height)).clamp(1.2, 2.4)
        } else {
            16.0 / 9.0
        };
        let target_w = (f64::from(area.width) * 0.28).clamp(320.0, 440.0);
        let target_h = (target_w / aspect).clamp(180.0, 280.0);
        let w = (target_w.round() as u32)
            .min(area.width.saturating_sub(32))
            .max(MIN_FRAME_WIDTH);
        let h = (target_h.round() as u32)
            .min(area.height.saturating_sub(32))
            .max(MIN_FRAME_HEIGHT);
        let margin = 16i32;
        let x = area.x + area.width as i32 - w as i32 - margin;
        let y = area.y + area.height as i32 - h as i32 - margin;
        clamp_floating_frame(
            area,
            Rect {
                x,
                y,
                width: w,
                height: h,
            },
        )
    }

    /// Enables or disables Picture-in-Picture mode for window `id`.
    pub fn set_pip(
        &mut self,
        id: WindowId,
        pip: bool,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        let area = self.window_area(id, output, reserved);
        let Some(w) = self.windows.iter_mut().find(|w| w.id == id) else {
            return false;
        };
        if w.pip == pip {
            return false;
        }
        let ws = w.workspace;
        if pip {
            w.pre_pip_frame = Some(w.float_frame);
            w.pre_pip_floating = w.floating;
            w.pip = true;
            w.floating = true;
            w.always_on_top = true;
            w.maximized = false;
            w.fullscreen = false;
            w.snapped = None;
            let rect = Self::pip_frame_for(area, w.target_frame);
            w.float_frame = rect;
            w.target_frame = rect;
        } else {
            w.pip = false;
            w.always_on_top = false;
            w.floating = w.pre_pip_floating;
            if let Some(prev) = w.pre_pip_frame.take() {
                w.float_frame = clamp_floating_frame(area, prev);
                w.target_frame = w.float_frame;
            }
        }
        self.relayout_workspace(ws, output, reserved, now, false);
        true
    }

    /// Toggles Picture-in-Picture mode for window `id`, returning the new state.
    pub fn toggle_pip(
        &mut self,
        id: WindowId,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> Option<bool> {
        let next = !self.window(id)?.pip;
        self.set_pip(id, next, output, reserved, now)
            .then_some(next)
    }

    /// Toggles Show Desktop on the active workspace: minimizes all visible
    /// windows (remembering them), or restores them if toggled again while
    /// none are visible. Returns `true` if windows were hidden (desktop shown).
    pub fn toggle_show_desktop(
        &mut self,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        let ws = self.active_workspace;
        let visible: Vec<WindowId> = self
            .windows
            .iter()
            .filter(|w| w.workspace == ws && !w.minimized)
            .map(|w| w.id)
            .collect();
        if visible.is_empty() && !self.show_desktop_hidden.is_empty() {
            let restore = std::mem::take(&mut self.show_desktop_hidden);
            for id in &restore {
                if let Some(w) = self.windows.iter_mut().find(|w| w.id == *id) {
                    w.minimized = false;
                }
            }
            self.focused = self.top_window(ws);
            self.relayout_workspace(ws, output, reserved, now, false);
            return false;
        }
        if visible.is_empty() {
            return false;
        }
        self.show_desktop_hidden = visible.clone();
        for id in &visible {
            if let Some(w) = self.windows.iter_mut().find(|w| w.id == *id) {
                w.minimized = true;
            }
        }
        self.focused = None;
        self.relayout_workspace(ws, output, reserved, now, false);
        true
    }

    /// Keyboard snap/maximize/restore/minimize for a floating window (`Super+Shift+Arrows` in floating mode):
    /// - `Left` / `Right`: snap to left or right half
    /// - `Up`: maximize
    /// - `Down`: restore if maximized or snapped; otherwise minimize
    pub fn snap_floating_direction(
        &mut self,
        id: WindowId,
        dir: Direction,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
    ) -> bool {
        let area = self.window_area(id, output, reserved);
        let Some(w) = self.windows.iter_mut().find(|w| w.id == id) else {
            return false;
        };
        if !w.is_floating(self.layout_mode) {
            return false;
        }
        match dir {
            Direction::Left => self.snap_window(id, SnapTarget::Left, output, reserved, now),
            Direction::Right => self.snap_window(id, SnapTarget::Right, output, reserved, now),
            Direction::Up => self.snap_window(id, SnapTarget::Maximize, output, reserved, now),
            Direction::Down => {
                if w.maximized || w.snapped.is_some() {
                    w.maximized = false;
                    w.snapped = None;
                    if let Some(restored) = w.restore_frame.take() {
                        w.float_frame = clamp_floating_frame(area, restored);
                    }
                    w.target_frame = w.float_frame;
                    let ws = w.workspace;
                    self.relayout_workspace(ws, output, reserved, now, false);
                } else {
                    let ws = w.workspace;
                    w.minimized = true;
                    if self.focused == Some(id) {
                        self.focused = None;
                        self.focused = self.top_window(self.active_workspace);
                    }
                    self.relayout_workspace(ws, output, reserved, now, false);
                }
                true
            }
        }
    }

    /// Recomputes target frame rectangles for every visible window on `workspace`.
    pub fn relayout_workspace(
        &mut self,
        workspace: u8,
        output: (u32, u32),
        reserved: (u32, u32),
        now: Instant,
        animate: bool,
    ) {
        let head = self.workspace_head(workspace);
        let area = self.head_area(head, output, reserved);
        let full_output = self.head_rect(head, output);
        if self.phone {
            let phone = phone_area(output);
            for w in &mut self.windows {
                if w.workspace == workspace && !w.minimized {
                    w.target_frame = if w.fullscreen { full_output } else { phone };
                    self.glides.remove(&w.id);
                }
            }
            return;
        }
        let mode = self.layout_mode;
        let flip = self.flip_for_workspace(workspace);
        let tiled_indices: Vec<usize> = self
            .windows
            .iter()
            .enumerate()
            .filter(|(_, w)| w.workspace == workspace && !w.minimized && w.is_tiled(mode))
            .map(|(i, _)| i)
            .collect();
        let tile_rects = dwindle_rects(area, tiled_indices.len(), flip, TILING_GAP);
        let should_glide = animate && self.animations_enabled && mode == LayoutMode::Tiling;

        for (slot, &win_idx) in tiled_indices.iter().enumerate() {
            let current_displayed = self.display_frame_at(self.windows[win_idx].id, now);
            let min_frame = self.windows[win_idx].min_frame_size();
            let next_target = clamp_tile_to_min(area, tile_rects[slot], min_frame);
            let win_id = self.windows[win_idx].id;
            self.windows[win_idx].target_frame = next_target;
            if should_glide
                && let Some(from) = current_displayed
                && from != next_target
            {
                self.glides.insert(
                    win_id,
                    RectGlide {
                        from,
                        to: next_target,
                        started_at: now,
                        duration: TILING_GLIDE_DURATION,
                    },
                );
                if self.jelly_active() {
                    self.jelly.impulse(
                        win_id,
                        (next_target.x - from.x) as f32 * 0.25,
                        (next_target.y - from.y) as f32 * 0.25,
                        0.5,
                        now,
                    );
                }
            } else {
                self.glides.remove(&win_id);
            }
        }

        for w in &mut self.windows {
            if w.workspace != workspace || w.minimized {
                continue;
            }
            if w.fullscreen {
                w.target_frame = full_output;
                self.glides.remove(&w.id);
            } else if w.is_floating(mode) {
                if w.maximized {
                    w.target_frame = area;
                } else {
                    w.target_frame = w.float_frame;
                }
                self.glides.remove(&w.id);
            }
        }
    }

    pub fn relayout_all(&mut self, output: (u32, u32), reserved: (u32, u32), now: Instant) {
        for ws in 0..WORKSPACE_COUNT as u8 {
            self.relayout_workspace(ws, output, reserved, now, false);
        }
    }

    /// Returns the window's interpolated frame rectangle at `now` (including any
    /// active 200 ms tiling glide).
    pub fn display_frame_at(&self, id: WindowId, now: Instant) -> Option<Rect> {
        let w = self.window(id)?;
        if let Some(glide) = self.glides.get(&id)
            && glide.is_active(now)
        {
            Some(glide.rect_at(now))
        } else {
            Some(w.target_frame)
        }
    }

    /// Marks whether the client draws its own frame. Returns whether that
    /// changed (its content rectangle did).
    pub fn set_client_decorated(&mut self, id: WindowId, value: bool) -> bool {
        match self.window_mut(id) {
            Some(window) if window.client_decorated != value => {
                window.client_decorated = value;
                true
            }
            _ => false,
        }
    }

    /// Returns the window's target client content rectangle (for `xdg_toplevel.configure`).
    pub fn target_content_rect(&self, id: WindowId) -> Option<Rect> {
        let w = self.window(id)?;
        if self.phone || w.client_decorated {
            // Phone apps have no title bar: the content is the frame.
            return Some(w.target_frame);
        }
        let flat = w.fullscreen || (w.maximized && w.is_floating(self.layout_mode));
        Some(DecorationLayout::content_for_frame(
            w.target_frame,
            WindowState {
                maximized: flat && !w.fullscreen,
                fullscreen: w.fullscreen,
                ..WindowState::FLOATING
            },
        ))
    }

    /// Returns the window's displayed client content rectangle at `now` (including
    /// any active 200 ms glide and 240 ms workspace horizontal slide).
    pub fn display_content_rect_at(
        &self,
        id: WindowId,
        output_width: u32,
        now: Instant,
    ) -> Option<Rect> {
        let w = self.window(id)?;
        let frame = self.display_frame_at(id, now)?;
        if self.phone {
            return Some(match self.phone_drag {
                Some(drag) if self.phone_front() == Some(id) => drag.apply(frame),
                _ => frame,
            });
        }
        let flat = w.fullscreen || (w.maximized && w.is_floating(self.layout_mode));
        let mut content = if w.client_decorated {
            frame
        } else {
            DecorationLayout::content_for_frame(
                frame,
                WindowState {
                    maximized: flat && !w.fullscreen,
                    fullscreen: w.fullscreen,
                    ..WindowState::FLOATING
                },
            )
        };
        if let Some(slide) = self.workspace_slide
            && slide.is_active(now)
        {
            let (dx_from, dx_to) = slide.offsets(output_width, now);
            if w.workspace == slide.from {
                content.x += dx_from;
            } else if w.workspace == slide.to {
                content.x += dx_to;
            }
        }
        Some(content)
    }

    /// Whether a window on `workspace` should be drawn at `now` (either on the
    /// active workspace or on the leaving workspace during a 240 ms slide).
    pub fn is_workspace_visible_at(&self, workspace: u8, now: Instant) -> bool {
        if self.head_showing(workspace).is_some() {
            return true;
        }
        self.workspace_slide
            .is_some_and(|slide| slide.is_active(now) && workspace == slide.from)
    }

    /// Prunes expired animations and OSD pills. Returns `true` if any visual state
    /// changed or an animation is actively advancing.
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if let Some(slide) = self.workspace_slide {
            if slide.is_active(now) {
                changed = true;
            } else {
                self.workspace_slide = None;
                changed = true;
            }
        }
        let before = self.glides.len();
        self.glides.retain(|_, glide| glide.is_active(now));
        if !self.glides.is_empty() || self.glides.len() != before {
            changed = true;
        }
        if self.jelly.tick(now) {
            changed = true;
        }
        if let Some(pill) = &self.osd_pill
            && now >= pill.expires_at
        {
            self.osd_pill = None;
            changed = true;
        }
        changed
    }

    /// Earliest wakeup timeout for the compositor poll loop, or `None` when idle.
    ///
    /// - Active 200 ms glide or 240 ms workspace slide wakes on the next frame
    ///   interval (`16 ms`, clamped to the animation's end).
    /// - Static 1.1 s OSD pill wakes only once at its expiration deadline, with
    ///   zero per-frame wakeups while it sits on screen.
    pub fn wake_timeout(&self, now: Instant) -> Option<Duration> {
        let mut earliest: Option<Instant> = None;
        let mut consider = |instant: Instant| {
            earliest = Some(earliest.map_or(instant, |cur| cur.min(instant)));
        };

        if let Some(slide) = self.workspace_slide {
            let end = slide.started_at + slide.duration;
            if now >= end {
                consider(now);
            } else {
                consider((now + FRAME_INTERVAL).min(end));
            }
        }
        for glide in self.glides.values() {
            let end = glide.started_at + glide.duration;
            if now >= end {
                consider(now);
            } else {
                consider((now + FRAME_INTERVAL).min(end));
            }
        }
        if !self.jelly.is_empty() {
            consider(now + FRAME_INTERVAL);
        }
        if let Some(pill) = &self.osd_pill {
            consider(pill.expires_at);
        }
        earliest.map(|at| at.saturating_duration_since(now))
    }
}

/// The window edges a resize grabs: one side, or two for a corner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResizeEdges {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

impl ResizeEdges {
    pub const BOTTOM_RIGHT: Self = Self {
        left: false,
        right: true,
        top: false,
        bottom: true,
    };

    /// From `xdg_toplevel.resize_edge` bits (top 1, bottom 2, left 4,
    /// right 8).
    pub const fn from_xdg(bits: u32) -> Self {
        Self {
            top: bits & 1 != 0,
            bottom: bits & 2 != 0,
            left: bits & 4 != 0,
            right: bits & 8 != 0,
        }
    }

    pub const fn any(self) -> bool {
        self.left || self.right || self.top || self.bottom
    }

    pub fn cursor(self) -> crystal_renderer::icon::CursorShape {
        use crystal_renderer::icon::CursorShape;
        let horizontal = self.left || self.right;
        let vertical = self.top || self.bottom;
        match (horizontal, vertical) {
            (true, true) if self.left == self.top => CursorShape::ResizeDiagonalDown,
            (true, true) => CursorShape::ResizeDiagonalUp,
            (true, false) => CursorShape::ResizeHorizontal,
            (false, true) => CursorShape::ResizeVertical,
            (false, false) => CursorShape::Arrow,
        }
    }
}

/// The edges a press at `(x, y)` resizes `frame` by, or `None` when the
/// point is in neither the border around it nor the bottom-right grab
/// square. The border reaches [`RESIZE_BORDER_OUTSIDE`] outside the frame
/// and `inside` px into it; within [`RESIZE_HANDLE_SIZE`] of a corner it
/// grabs both edges.
pub fn resize_edges_at(frame: Rect, x: f64, y: f64, inside: i32) -> Option<ResizeEdges> {
    let outside = f64::from(RESIZE_BORDER_OUTSIDE);
    let inside = f64::from(inside);
    let corner = f64::from(RESIZE_HANDLE_SIZE);
    // Distances into the frame from each edge; negative outside it.
    let from_left = x - f64::from(frame.x);
    let from_right = f64::from(frame.x) + f64::from(frame.width) - x;
    let from_top = y - f64::from(frame.y);
    let from_bottom = f64::from(frame.y) + f64::from(frame.height) - y;
    if from_left.min(from_right).min(from_top).min(from_bottom) < -outside {
        return None;
    }
    // On a narrow frame both sides can be in reach: take the nearer.
    let near = |a: f64, b: f64, reach: f64| (a < reach && a <= b, b < reach && b < a);
    let (mut left, mut right) = near(from_left, from_right, inside);
    let (mut top, mut bottom) = near(from_top, from_bottom, inside);
    if left || right {
        (top, bottom) = near(from_top, from_bottom, corner);
    } else if top || bottom {
        (left, right) = near(from_left, from_right, corner);
    } else if from_right < corner && from_bottom < corner {
        (right, bottom) = (true, true);
    }
    let edges = ResizeEdges {
        left,
        right,
        top,
        bottom,
    };
    edges.any().then_some(edges)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FHD: (u32, u32) = (1920, 1080);
    const RESERVE: (u32, u32) = (0, Theme::TASKBAR_RESERVE);

    #[test]
    fn every_display_shows_its_own_workspace() {
        let now = Instant::now();
        let mut wm = WindowManager::new();
        let primary = Rect {
            x: 0,
            y: 0,
            width: FHD.0,
            height: FHD.1,
        };
        let side = Rect {
            x: 1920,
            y: 0,
            width: 2560,
            height: 1440,
        };
        let on = |wm: &WindowManager, id: WindowId, area: Rect| {
            let frame = wm.window(id).unwrap().target_frame;
            frame.x >= area.x
                && frame.y >= area.y
                && frame.x + frame.width as i32 <= area.x + area.width as i32
                && frame.y + frame.height as i32 <= area.y + area.height as i32
        };
        let frame = Rect {
            x: 100,
            y: 100,
            width: 400,
            height: 300,
        };
        wm.set_heads(&[primary, side], &[Some(0), None], FHD, RESERVE, now);
        assert_eq!(wm.shown_workspaces(), vec![0, 1]);
        wm.insert_window((1, 1), frame, FHD, RESERVE, now);
        assert!(on(&wm, (1, 1), primary));
        // The focus follows the pointer; new windows open where it is.
        assert_eq!(wm.head_at(2000.0, 10.0, FHD), Some(1));
        assert!(wm.focus_head(1));
        assert_eq!(wm.active_workspace(), 1);
        assert_eq!(wm.focused(), None);
        wm.insert_window((2, 1), frame, FHD, RESERVE, now);
        assert!(on(&wm, (2, 1), side));
        assert!(wm.shows_window((1, 1), 0) && wm.shows_window((2, 1), 1));
        // Super+1 focuses the display that shows workspace 1.
        assert!(wm.set_workspace(0, FHD, RESERVE, now));
        assert_eq!(wm.focused_head(), 0);
        assert_eq!(wm.focused(), Some((1, 1)));
        // Another workspace comes to the focused display.
        assert!(wm.set_workspace(2, FHD, RESERVE, now));
        assert_eq!(wm.shown_workspaces(), vec![2, 1]);
        assert!(!wm.shows_window((1, 1), 0));
        assert!(wm.set_workspace(0, FHD, RESERVE, now));
        // Super+Shift+2 sends a window to the display showing workspace 2.
        assert!(wm.move_to_workspace((1, 1), 1, FHD, RESERVE, now));
        assert!(on(&wm, (1, 1), side));
        // Dropped on the primary, a window joins the workspace shown there.
        assert!(wm.window_dropped((2, 1), (300.0, 300.0), FHD, RESERVE, now));
        assert_eq!(wm.window((2, 1)).unwrap().workspace, 0);
        assert!(on(&wm, (2, 1), work_area(FHD, RESERVE)));
        assert_eq!(wm.focused_head(), 0);
        // Unplugged, its windows come to the primary.
        wm.set_heads(&[primary], &[Some(0)], FHD, RESERVE, now);
        assert_eq!(wm.head_count(), 1);
        assert_eq!(wm.window((1, 1)).unwrap().workspace, 0);
        assert!(on(&wm, (1, 1), work_area(FHD, RESERVE)));
        assert!(!wm.focus_head(1));
    }

    #[test]
    fn windows_stay_on_their_display_when_the_main_one_changes() {
        let now = Instant::now();
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        const QHD: (u32, u32) = (2560, 1440);
        let mut wm = WindowManager::new();
        wm.layout_mode = LayoutMode::Floating;
        let (laptop, monitor) = (rect(0, 0, 1920, 1080), rect(1920, 0, 2560, 1440));
        wm.set_heads(&[laptop, monitor], &[Some(0), None], FHD, RESERVE, now);
        wm.insert_window((1, 1), rect(100, 100, 400, 300), FHD, RESERVE, now);
        assert!(wm.focus_head(1));
        wm.insert_window((2, 1), rect(2200, 200, 400, 300), FHD, RESERVE, now);
        let frame = |wm: &WindowManager, id| wm.window(id).unwrap().target_frame;
        let (first, second) = (frame(&wm, (1, 1)), frame(&wm, (2, 1)));
        // The monitor becomes the main display: the laptop is left of it,
        // and both windows only follow the new origin.
        let swapped = [rect(0, 0, 2560, 1440), rect(-1920, 0, 1920, 1080)];
        wm.set_heads(&swapped, &[Some(1), Some(0)], QHD, RESERVE, now);
        let shifted = |frame: Rect| Rect {
            x: frame.x - 1920,
            ..frame
        };
        assert_eq!(wm.shown_workspaces(), vec![1, 0]);
        assert_eq!((wm.focused_head(), wm.active_workspace()), (0, 1));
        assert_eq!(frame(&wm, (1, 1)), shifted(first));
        assert_eq!(frame(&wm, (2, 1)), shifted(second));
        assert_eq!(wm.focused(), Some((2, 1)));
        // Unplugged, the main display's window comes to the laptop.
        wm.set_heads(&[laptop], &[Some(1)], FHD, RESERVE, now);
        assert_eq!(wm.shown_workspaces(), vec![0]);
        assert_eq!(frame(&wm, (1, 1)), first);
        assert_eq!(wm.window((2, 1)).unwrap().workspace, 0);
        assert!(frame(&wm, (2, 1)).x >= 0);
    }

    #[test]
    fn dialogs_float_stack_above_their_parent_and_modal_ones_take_focus() {
        let now = Instant::now();
        let mut wm = WindowManager::new();
        let frame = Rect {
            x: 100,
            y: 100,
            width: 400,
            height: 300,
        };
        for id in [(1, 1), (1, 2), (2, 1)] {
            wm.insert_window(id, frame, FHD, RESERVE, now);
        }
        assert!(wm.set_transient((1, 2), Some((1, 1)), true));
        assert!(!wm.set_transient((1, 2), Some((1, 1)), true));
        // A window cannot be its own parent, nor its child's (whichever
        // client or protocol asks); modal needs a parent.
        assert!(!wm.set_transient((2, 1), Some((2, 1)), true));
        assert!(!wm.set_transient((1, 1), Some((1, 2)), false));
        assert_eq!(wm.window((1, 1)).unwrap().parent, None);
        assert!(wm.window((1, 2)).unwrap().floating);
        assert!(!wm.is_window_tiled((1, 2)));
        // Focusing the parent raises it with its dialog on top and hands
        // the focus to the modal dialog.
        wm.set_focused(Some((2, 1)));
        wm.set_focused(Some((1, 1)));
        assert_eq!(wm.focused(), Some((1, 2)));
        assert!(wm.stacking_key((1, 2)) > wm.stacking_key((1, 1)));
        assert!(wm.window((1, 1)).unwrap().z_order > wm.window((2, 1)).unwrap().z_order);
        // Closing the dialog returns the focus to its parent.
        wm.remove_window((1, 2), FHD, RESERVE, now);
        assert_eq!(wm.focused(), Some((1, 1)));
        // A non-modal dialog leaves the focus where it was asked for.
        wm.insert_window((1, 3), frame, FHD, RESERVE, now);
        wm.set_transient((1, 3), Some((1, 1)), false);
        wm.set_focused(Some((1, 1)));
        assert_eq!(wm.focused(), Some((1, 1)));
        // Dialogs of a closed parent move up to its own parent (none).
        wm.remove_window((1, 1), FHD, RESERVE, now);
        assert_eq!(wm.window((1, 3)).unwrap().parent, None);
    }

    #[test]
    fn dwindle_splits_along_longer_side_with_10px_gaps_and_flips_first_split() {
        let area = work_area(FHD, RESERVE);
        assert_eq!(
            area,
            Rect {
                x: 0,
                y: 0,
                width: 1920,
                height: 1016
            }
        );

        // 1 window: 10px outer gap on left/top/right, flush with the 64px taskbar reserve at bottom.
        let one = dwindle_rects(area, 1, false, TILING_GAP);
        assert_eq!(
            one,
            vec![Rect {
                x: 10,
                y: 10,
                width: 1900,
                height: 1006
            }]
        );

        // 2 windows: horizontal split first (1900 >= 1006), 10px inner gap.
        let two = dwindle_rects(area, 2, false, TILING_GAP);
        assert_eq!(two.len(), 2);
        assert_eq!(
            two[0],
            Rect {
                x: 10,
                y: 10,
                width: 945,
                height: 1006
            }
        );
        assert_eq!(
            two[1],
            Rect {
                x: 965,
                y: 10,
                width: 945,
                height: 1006
            }
        );
        assert_eq!(two[1].x - (two[0].x + two[0].width as i32), 10);

        // 3 windows: second split is vertical on the right half (945 < 1006).
        let three = dwindle_rects(area, 3, false, TILING_GAP);
        assert_eq!(three.len(), 3);
        assert_eq!(three[0], two[0]);
        assert_eq!(
            three[1],
            Rect {
                x: 965,
                y: 10,
                width: 945,
                height: 498
            }
        );
        assert_eq!(
            three[2],
            Rect {
                x: 965,
                y: 518,
                width: 945,
                height: 498
            }
        );
        assert_eq!(three[2].y - (three[1].y + three[1].height as i32), 10);

        // Super+J flips the first split to vertical.
        let flipped = dwindle_rects(area, 2, true, TILING_GAP);
        assert_eq!(
            flipped[0],
            Rect {
                x: 10,
                y: 10,
                width: 1900,
                height: 498
            }
        );
        assert_eq!(
            flipped[1],
            Rect {
                x: 10,
                y: 518,
                width: 1900,
                height: 498
            }
        );
    }

    #[test]
    fn layout_switch_preserves_tiled_rects_in_floating_and_glides_200ms_to_tiling() {
        let t0 = Instant::now();
        let mut wm = WindowManager::new();
        let f1 = Rect {
            x: 100,
            y: 100,
            width: 600,
            height: 400,
        };
        let f2 = Rect {
            x: 300,
            y: 180,
            width: 640,
            height: 420,
        };
        wm.insert_window((1, 1), f1, FHD, RESERVE, t0);
        wm.insert_window((2, 1), f2, FHD, RESERVE, t0);

        let tile1 = wm.window((1, 1)).unwrap().target_frame;
        let tile2 = wm.window((2, 1)).unwrap().target_frame;
        assert_ne!(tile1, f1);
        assert_ne!(tile2, f2);

        // Tiling -> Floating: every window keeps its tiled rectangle as its floating geometry.
        let t1 = t0 + Duration::from_secs(1);
        assert!(wm.set_layout_mode(LayoutMode::Floating, FHD, RESERVE, t1));
        assert_eq!(wm.window((1, 1)).unwrap().target_frame, tile1);
        assert_eq!(wm.window((1, 1)).unwrap().float_frame, tile1);
        assert_eq!(wm.window((2, 1)).unwrap().target_frame, tile2);
        assert_eq!(wm.window((2, 1)).unwrap().float_frame, tile2);
        assert_eq!(
            wm.osd_pill(t1).map(|p| (p.kind, p.text)),
            Some((OsdKind::Floating, "Floating windows"))
        );

        // Move window 1 in floating mode, then switch Floating -> Tiling:
        // floating geometry is remembered and the window glides over 200 ms.
        let custom_float = Rect {
            x: 140,
            y: 120,
            width: 700,
            height: 480,
        };
        wm.window_mut((1, 1)).unwrap().float_frame = custom_float;
        wm.window_mut((1, 1)).unwrap().target_frame = custom_float;

        let t2 = t1 + Duration::from_secs(2);
        assert!(wm.set_layout_mode(LayoutMode::Tiling, FHD, RESERVE, t2));
        assert_eq!(
            wm.window((1, 1)).unwrap().remembered_float_frame,
            custom_float
        );
        assert_eq!(
            wm.osd_pill(t2).map(|p| (p.kind, p.text)),
            Some((OsdKind::Tiling, "Tiling"))
        );

        // At t2 + 100ms (halfway through 200ms glide), display_frame_at is between custom_float and tile1.
        let mid = wm
            .display_frame_at((1, 1), t2 + Duration::from_millis(100))
            .unwrap();
        assert!(mid.x < custom_float.x && mid.x > tile1.x);
        assert_eq!(
            wm.display_frame_at((1, 1), t2 + TILING_GLIDE_DURATION)
                .unwrap(),
            tile1
        );

        // OSD pill expires at 1.1s with no wakeups after.
        let after_osd = t2 + OSD_PILL_DURATION;
        wm.tick(after_osd);
        assert!(wm.osd_pill(after_osd).is_none());
        assert_eq!(wm.wake_timeout(after_osd), None);
    }

    #[test]
    fn per_window_float_sits_above_tiles_retiles_and_glides() {
        let t0 = Instant::now();
        let mut wm = WindowManager::new();
        let init = Rect {
            x: 80,
            y: 80,
            width: 500,
            height: 360,
        };
        wm.insert_window((1, 1), init, FHD, RESERVE, t0);
        wm.insert_window((2, 1), init, FHD, RESERVE, t0);

        assert!(wm.is_window_tiled((1, 1)));
        assert!(wm.is_window_tiled((2, 1)));
        assert_eq!(wm.stacking_key((1, 1)).0, 0);
        assert_eq!(wm.stacking_key((2, 1)).0, 0);

        // Float window 2 with Super+V: window 2 floats above window 1, glides to
        // its floating frame, and window 1 expands to full single tile.
        let t1 = t0 + Duration::from_secs(1);
        let tile = wm.display_frame_at((2, 1), t1).unwrap();
        assert!(wm.toggle_window_float((2, 1), FHD, RESERVE, t1));
        assert!(!wm.is_window_tiled((2, 1)));
        assert!(wm.is_window_floating((2, 1)));
        assert!(wm.stacking_key((2, 1)) > wm.stacking_key((1, 1)));
        assert_eq!(
            wm.window((1, 1)).unwrap().target_frame,
            Rect {
                x: 10,
                y: 10,
                width: 1900,
                height: 1006
            }
        );
        let float = wm.window((2, 1)).unwrap().target_frame;
        assert_ne!(tile, float);
        assert_eq!(wm.display_frame_at((2, 1), t1), Some(tile));
        let mid = wm
            .display_frame_at((2, 1), t1 + TILING_GLIDE_DURATION / 2)
            .unwrap();
        assert!(mid != tile && mid != float, "{mid:?}");
        assert_eq!(
            wm.display_frame_at((2, 1), t1 + TILING_GLIDE_DURATION),
            Some(float)
        );

        // With animations off the window moves at once.
        let mut wm = WindowManager::new();
        wm.set_animations_enabled(false);
        wm.insert_window((1, 1), init, FHD, RESERVE, t0);
        wm.insert_window((2, 1), init, FHD, RESERVE, t0);
        assert!(wm.toggle_window_float((2, 1), FHD, RESERVE, t1));
        let float = wm.window((2, 1)).unwrap().target_frame;
        assert_eq!(wm.display_frame_at((2, 1), t1), Some(float));
        wm.tick(t1 + OSD_PILL_DURATION);
        assert_eq!(wm.wake_timeout(t1 + OSD_PILL_DURATION), None);
    }

    #[test]
    fn dwindle_edges_keep_every_gap_at_odd_sizes() {
        for width in [1279u32, 1281, 1283, 1365, 1919] {
            for count in 1..=8 {
                let area = Rect {
                    x: 0,
                    y: 0,
                    width,
                    height: 657,
                };
                let rects = dwindle_rects(area, count, false, TILING_GAP);
                for rect in &rects {
                    let right = rect.x + rect.width as i32;
                    let bottom = rect.y + rect.height as i32;
                    assert!(rect.x >= TILING_GAP as i32, "{width}/{count}: {rect:?}");
                    assert!(
                        right <= (width - TILING_GAP) as i32,
                        "{width}/{count}: {rect:?}"
                    );
                    assert!(bottom <= area.height as i32, "{width}/{count}: {rect:?}");
                }
                // Neighbours never overlap and keep a full gap.
                for (i, a) in rects.iter().enumerate() {
                    for b in &rects[i + 1..] {
                        let apart_x = b.x >= a.x + a.width as i32 + TILING_GAP as i32
                            || a.x >= b.x + b.width as i32 + TILING_GAP as i32;
                        let apart_y = b.y >= a.y + a.height as i32 + TILING_GAP as i32
                            || a.y >= b.y + b.height as i32 + TILING_GAP as i32;
                        assert!(apart_x || apart_y, "{width}/{count}: {a:?} {b:?}");
                    }
                }
            }
        }
        let right = snap_rect(
            Rect {
                x: 0,
                y: 0,
                width: 1281,
                height: 657,
            },
            SnapTarget::Right,
        );
        assert_eq!(right.x + right.width as i32, 1281 - SNAP_GAP as i32);
    }

    #[test]
    fn directional_focus_and_tile_swap_work_across_splits() {
        let t0 = Instant::now();
        let mut wm = WindowManager::new();
        let init = Rect {
            x: 80,
            y: 80,
            width: 500,
            height: 360,
        };
        wm.insert_window((1, 1), init, FHD, RESERVE, t0);
        wm.insert_window((2, 1), init, FHD, RESERVE, t0);
        wm.insert_window((3, 1), init, FHD, RESERVE, t0);

        // Focus is on (3, 1) (bottom-right tile).
        assert_eq!(wm.focused(), Some((3, 1)));
        // Up focuses (2, 1) (top-right tile).
        assert_eq!(wm.focus_direction(Direction::Up), Some((2, 1)));
        // Left focuses (1, 1) (left tile).
        assert_eq!(wm.focus_direction(Direction::Left), Some((1, 1)));

        // Swap (1, 1) right with (2, 1).
        let left_rect = wm.window((1, 1)).unwrap().target_frame;
        let top_right_rect = wm.window((2, 1)).unwrap().target_frame;
        assert!(wm.swap_direction(Direction::Right, FHD, RESERVE, t0));
        assert_eq!(wm.window((2, 1)).unwrap().target_frame, left_rect);
        assert_eq!(wm.window((1, 1)).unwrap().target_frame, top_right_rect);
    }

    #[test]
    fn floating_edge_snapping_and_keyboard_snap_maximize_restore_minimize() {
        let t0 = Instant::now();
        let mut wm = WindowManager::new();
        wm.set_layout_mode(LayoutMode::Floating, FHD, RESERVE, t0);
        let orig = Rect {
            x: 200,
            y: 150,
            width: 640,
            height: 440,
        };
        wm.insert_window((1, 1), orig, FHD, RESERVE, t0);
        let area = work_area(FHD, RESERVE);

        assert_eq!(snap_target_at(area, 3.0, 300.0), Some(SnapTarget::Left));
        assert_eq!(snap_target_at(area, 1918.0, 300.0), Some(SnapTarget::Right));
        assert_eq!(snap_target_at(area, 900.0, 4.0), Some(SnapTarget::Maximize));
        assert_eq!(snap_target_at(area, 900.0, 300.0), None);

        // Snap left via Super+Shift+Left.
        assert!(wm.snap_floating_direction((1, 1), Direction::Left, FHD, RESERVE, t0));
        assert_eq!(
            wm.window((1, 1)).unwrap().target_frame,
            snap_rect(area, SnapTarget::Left)
        );

        // Maximize via Super+Shift+Up.
        assert!(wm.snap_floating_direction((1, 1), Direction::Up, FHD, RESERVE, t0));
        assert!(wm.window((1, 1)).unwrap().maximized);
        assert_eq!(wm.window((1, 1)).unwrap().target_frame, area);

        // First Super+Shift+Down restores original floating geometry.
        assert!(wm.snap_floating_direction((1, 1), Direction::Down, FHD, RESERVE, t0));
        assert!(!wm.window((1, 1)).unwrap().maximized);
        assert_eq!(wm.window((1, 1)).unwrap().target_frame, orig);

        // Second Super+Shift+Down minimizes the window.
        assert!(wm.snap_floating_direction((1, 1), Direction::Down, FHD, RESERVE, t0));
        assert!(wm.window((1, 1)).unwrap().minimized);
    }

    #[test]
    fn workspaces_1_to_9_track_occupancy_and_slide_horizontally_over_240ms() {
        let t0 = Instant::now();
        let mut wm = WindowManager::new();
        let init = Rect {
            x: 80,
            y: 80,
            width: 500,
            height: 360,
        };
        wm.insert_window((1, 1), init, FHD, RESERVE, t0);
        assert_eq!(wm.workspace_occupancy(), 1 << 0);

        // Move window to workspace 9 (index 8).
        assert!(wm.move_to_workspace((1, 1), 8, FHD, RESERVE, t0));
        assert_eq!(wm.workspace_occupancy(), 1 << 8);

        // Switch to workspace 9 (index 8): 240 ms horizontal slide starts.
        assert!(wm.set_workspace(8, FHD, RESERVE, t0));
        assert_eq!(wm.active_workspace(), 8);
        assert_eq!(wm.focused(), Some((1, 1)));
        assert!(wm.is_workspace_visible_at(0, t0 + Duration::from_millis(100)));
        assert!(wm.is_workspace_visible_at(8, t0 + Duration::from_millis(100)));

        let slide = wm.workspace_slide().unwrap();
        let (dx_from, dx_to) = slide.offsets(1920, t0 + Duration::from_millis(120));
        assert!(dx_from < 0 && dx_to > 0);

        // After 240 ms, only workspace 8 is visible and wake_timeout is None.
        let done = t0 + WORKSPACE_SLIDE_DURATION;
        wm.tick(done);
        assert!(!wm.is_workspace_visible_at(0, done));
        assert!(wm.is_workspace_visible_at(8, done));
        assert_eq!(wm.wake_timeout(done), None);
    }

    #[test]
    fn phone_mode_blocks_workspaces_and_floating_and_restores_desktop_state() {
        const PHONE: (u32, u32) = (390, 844);
        let t0 = Instant::now();
        let mut wm = WindowManager::new();
        let float_a = Rect {
            x: 140,
            y: 110,
            width: 600,
            height: 420,
        };
        let float_b = Rect {
            x: 240,
            y: 180,
            width: 520,
            height: 360,
        };
        wm.set_layout_mode(LayoutMode::Floating, FHD, RESERVE, t0);
        wm.insert_window((1, 1), float_a, FHD, RESERVE, t0);
        wm.insert_window((2, 1), float_b, FHD, RESERVE, t0);
        assert!(wm.move_to_workspace((2, 1), 2, FHD, RESERVE, t0));
        assert!(wm.set_workspace(2, FHD, RESERVE, t0));
        assert_eq!(wm.focused(), Some((2, 1)));

        // Enter phone mode: no workspaces or floating; one full-screen app.
        assert!(wm.set_phone(true, PHONE, (0, 0), t0));
        assert!(wm.is_phone());
        assert_eq!(
            phone_area(PHONE),
            Rect {
                x: 0,
                y: 36,
                width: 390,
                height: 784,
            }
        );
        assert_eq!(wm.target_content_rect((2, 1)), Some(phone_area(PHONE)));
        assert!(!wm.is_window_floating((2, 1)));
        assert!(!wm.is_window_tiled((2, 1)));

        // Desktop-only actions do nothing in phone mode.
        assert!(!wm.set_workspace(0, PHONE, (0, 0), t0));
        assert!(!wm.move_to_workspace((2, 1), 4, PHONE, (0, 0), t0));
        assert!(!wm.set_layout_mode(LayoutMode::Tiling, PHONE, (0, 0), t0));
        assert_eq!(
            wm.toggle_layout_mode(PHONE, (0, 0), t0),
            LayoutMode::Floating
        );
        assert!(!wm.toggle_window_float((2, 1), PHONE, (0, 0), t0));
        assert!(!wm.toggle_split(PHONE, (0, 0), t0));
        assert_eq!(wm.focus_direction(Direction::Left), None);
        assert!(!wm.step_workspace(-1, PHONE, (0, 0), t0));

        // Both windows are visible in one flat list, cycle, and go home.
        assert_eq!(wm.phone_recent(), vec![(2, 1), (1, 1)]);
        assert_eq!(wm.phone_cycle(1), Some((1, 1)));
        assert_eq!(wm.phone_front(), Some((1, 1)));
        assert_eq!(wm.phone_cycle(-1), Some((2, 1)));
        assert_eq!(wm.phone_front(), Some((2, 1)));

        let drag_up = PhoneDrag { dx: 0.0, dy: 140.0 };
        assert!(drag_up.scales());
        let orig = phone_area(PHONE);
        let scaled = drag_up.apply(orig);
        assert!(scaled.width < 390 && scaled.height < 784);
        let orig_center_y = orig.y + orig.height as i32 / 2;
        let scaled_center_y = scaled.y + scaled.height as i32 / 2;
        assert!(scaled_center_y < orig_center_y);

        let drag_side = PhoneDrag { dx: 70.0, dy: 10.0 };
        assert!(!drag_side.scales());
        assert_eq!(drag_side.apply(phone_area(PHONE)).x, 70);

        // Return home, then return to desktop: workspace 2, layout, and float frames come back.
        wm.phone_go_home();
        assert_eq!(wm.phone_front(), None);
        assert!(wm.set_phone(false, FHD, RESERVE, t0));
        assert!(!wm.is_phone());
        assert_eq!(wm.active_workspace(), 2);
        assert_eq!(wm.layout_mode(), LayoutMode::Floating);
        assert_eq!(wm.focused(), Some((2, 1)));
        assert_eq!(wm.window((1, 1)).unwrap().workspace, 0);
        assert_eq!(wm.window((2, 1)).unwrap().workspace, 2);
        assert_eq!(wm.window((1, 1)).unwrap().float_frame, float_a);
        assert_eq!(wm.window((2, 1)).unwrap().float_frame, float_b);

        // Removing the front app on phone returns home instead of focusing another app.
        assert!(wm.set_phone(true, PHONE, (0, 0), t0));
        wm.set_focused(Some((1, 1)));
        assert!(wm.remove_window((1, 1), PHONE, (0, 0), t0));
        assert_eq!(wm.phone_front(), None);
    }

    #[test]
    fn resize_border_reaches_outside_corners_and_the_grab_square() {
        let frame = Rect {
            x: 100,
            y: 100,
            width: 400,
            height: 300,
        };
        let at = |x: f64, y: f64| resize_edges_at(frame, x, y, RESIZE_BORDER_INSIDE);
        let edges = |left, right, top, bottom| {
            Some(ResizeEdges {
                left,
                right,
                top,
                bottom,
            })
        };
        // Outside each side, within the border.
        assert_eq!(at(95.0, 250.0), edges(true, false, false, false));
        assert_eq!(at(506.0, 250.0), edges(false, true, false, false));
        assert_eq!(at(300.0, 93.0), edges(false, false, true, false));
        assert_eq!(at(300.0, 407.0), edges(false, false, false, true));
        // Just inside the frame edge.
        assert_eq!(at(103.0, 250.0), edges(true, false, false, false));
        // Corners grab both edges along RESIZE_HANDLE_SIZE.
        assert_eq!(at(95.0, 110.0), edges(true, false, true, false));
        assert_eq!(at(490.0, 405.0), edges(false, true, false, true));
        assert_eq!(at(505.0, 95.0), edges(false, true, true, false));
        // The bottom-right grab square inside the frame.
        assert_eq!(at(490.0, 390.0), edges(false, true, false, true));
        // The body and beyond the border are not resize targets.
        assert_eq!(at(300.0, 250.0), None);
        assert_eq!(at(110.0, 250.0), None);
        assert_eq!(at(91.0, 250.0), None);
        assert_eq!(at(300.0, 409.0), None);
        // Client-drawn frames keep their inside.
        assert_eq!(resize_edges_at(frame, 103.0, 250.0, 0), None);
        assert_eq!(
            resize_edges_at(frame, 97.0, 250.0, 0),
            edges(true, false, false, false)
        );
        // A frame narrower than both reaches picks the nearer side.
        let thin = Rect {
            x: 0,
            y: 0,
            width: 6,
            height: 300,
        };
        assert_eq!(
            resize_edges_at(thin, 1.0, 150.0, RESIZE_BORDER_INSIDE),
            edges(true, false, false, false)
        );
        assert_eq!(
            resize_edges_at(thin, 5.0, 150.0, RESIZE_BORDER_INSIDE),
            edges(false, true, false, false)
        );
    }

    #[test]
    fn quarter_snapping_and_snap_layout_popup_zones() {
        let area = work_area(FHD, RESERVE);
        assert_eq!(snap_target_at(area, 2.0, 20.0), Some(SnapTarget::TopLeft));
        assert_eq!(
            snap_target_at(area, 2.0, f64::from(area.height) - 20.0),
            Some(SnapTarget::BottomLeft)
        );
        assert_eq!(
            snap_target_at(area, f64::from(area.width) - 2.0, 20.0),
            Some(SnapTarget::TopRight)
        );
        assert_eq!(
            snap_target_at(
                area,
                f64::from(area.width) - 2.0,
                f64::from(area.height) - 20.0
            ),
            Some(SnapTarget::BottomRight)
        );

        let tl = snap_rect(area, SnapTarget::TopLeft);
        let br = snap_rect(area, SnapTarget::BottomRight);
        assert!(tl.x < br.x && tl.y < br.y);
        assert!(tl.width < area.width / 2 && tl.height < area.height / 2);

        let btn = Rect {
            x: 900,
            y: 100,
            width: 40,
            height: 30,
        };
        let popup_rect = snap_popup_rect(
            btn,
            Rect {
                x: 0,
                y: 0,
                width: FHD.0,
                height: FHD.1,
            },
        );
        let zones = snap_popup_zones(popup_rect);
        assert_eq!(zones.len(), 11);
        for (zr, target) in &zones {
            let cx = zr.x + (zr.width as i32) / 2;
            let cy = zr.y + (zr.height as i32) / 2;
            assert_eq!(snap_popup_zone_at(popup_rect, cx, cy), Some(*target));
        }
    }

    #[test]
    fn always_on_top_pip_and_show_desktop() {
        let t0 = Instant::now();
        let mut wm = WindowManager::new();
        wm.set_layout_mode(LayoutMode::Floating, FHD, RESERVE, t0);
        let frame = Rect {
            x: 100,
            y: 100,
            width: 800,
            height: 500,
        };
        wm.insert_window((1, 1), frame, FHD, RESERVE, t0);
        wm.insert_window((2, 1), frame, FHD, RESERVE, t0);

        // Always on top raises rank above normal floating.
        assert_eq!(wm.stacking_key((1, 1)).0, 1);
        assert_eq!(wm.toggle_always_on_top((1, 1)), Some(true));
        assert_eq!(wm.stacking_key((1, 1)).0, 2);
        assert!(wm.stacking_key((1, 1)) > wm.stacking_key((2, 1)));

        // Picture-in-Picture shrinks to bottom-right always-on-top and restores on toggle off.
        assert_eq!(wm.toggle_pip((2, 1), FHD, RESERVE, t0), Some(true));
        let pip_win = wm.window((2, 1)).unwrap();
        assert!(pip_win.pip && pip_win.always_on_top && pip_win.floating);
        assert!(pip_win.target_frame.width <= 440);
        assert_eq!(wm.toggle_pip((2, 1), FHD, RESERVE, t0), Some(false));
        assert_eq!(wm.window((2, 1)).unwrap().target_frame, frame);

        // Show Desktop minimizes all visible windows on the active workspace, then restores them.
        assert!(wm.toggle_show_desktop(FHD, RESERVE, t0));
        assert!(wm.window((1, 1)).unwrap().minimized);
        assert!(wm.window((2, 1)).unwrap().minimized);
        assert!(!wm.toggle_show_desktop(FHD, RESERVE, t0));
        assert!(!wm.window((1, 1)).unwrap().minimized);
        assert!(!wm.window((2, 1)).unwrap().minimized);
    }

    #[test]
    fn min_content_size_clamps_tiles_and_floating_frames() {
        let t0 = Instant::now();
        let output = (1280, 720);
        let area = work_area(output, RESERVE);
        let mut wm = WindowManager::new();
        let frame = Rect {
            x: 20,
            y: 20,
            width: 880,
            height: 620,
        };
        for i in 1..=8u64 {
            wm.insert_window((i, 1), frame, output, RESERVE, t0);
        }
        // Give the 8th window Refract's minimum content size (280x120).
        wm.window_mut((8, 1)).unwrap().min_content_size = (280, 120);
        wm.relayout_workspace(0, output, RESERVE, t0, false);

        for i in 1..=8u64 {
            let w = wm.window((i, 1)).unwrap();
            let (min_w, min_h) = w.min_frame_size();
            assert!(
                w.target_frame.width >= min_w && w.target_frame.height >= min_h,
                "window {i} tile {:?} smaller than min {:?}",
                w.target_frame,
                (min_w, min_h)
            );
            assert!(w.target_frame.x >= area.x && w.target_frame.y >= area.y);
            assert!(
                w.target_frame.x + w.target_frame.width as i32 <= area.x + area.width as i32
                    && w.target_frame.y + w.target_frame.height as i32
                        <= area.y + area.height as i32,
                "window {i} tile {:?} escaped work area {:?}",
                w.target_frame,
                area
            );
        }

        // Floating a tile also respects its min_content_size.
        assert!(wm.toggle_window_float((8, 1), output, RESERVE, t0));
        let floated = wm.window((8, 1)).unwrap();
        assert!(floated.float_frame.width >= 282);
        assert!(floated.float_frame.height >= 120 + Theme::TITLEBAR_HEIGHT + 2);
    }

    #[test]
    fn jelly_windows_follow_setting_motion_and_desktop_mode() {
        let t0 = Instant::now();
        let mut wm = WindowManager::new();
        let id = (1, 1);
        let frame = Rect {
            x: 100,
            y: 100,
            width: 400,
            height: 300,
        };
        wm.insert_window(id, frame, FHD, RESERVE, t0);

        // Off by default: impulse is ignored and idle wake timeout stays None.
        assert!(!wm.jelly_enabled());
        wm.jelly_impulse(id, 40.0, 0.0, 0.0, t0);
        assert!(!wm.jelly_warp(id).is_active());
        assert_eq!(wm.wake_timeout(t0), None);

        // Enabled in desktop mode: impulse activates wobble and wake timer,
        // then settles back to zero wakeups.
        wm.set_jelly_enabled(true);
        wm.jelly_impulse(id, 40.0, 0.0, 0.0, t0);
        assert!(wm.jelly_warp(id).is_active());
        assert!(wm.wake_timeout(t0).is_some());

        let mut t = t0;
        for _ in 0..120 {
            t += Duration::from_millis(16);
            wm.tick(t);
            if wm.wake_timeout(t).is_none() {
                break;
            }
        }
        assert!(!wm.jelly_warp(id).is_active());
        assert_eq!(wm.wake_timeout(t), None);

        // Phone mode disables jelly immediately and clears active springs.
        wm.jelly_impulse(id, 40.0, 0.0, 0.0, t);
        assert!(wm.jelly_warp(id).is_active());
        wm.set_phone(true, (390, 844), (0, 0), t);
        assert!(!wm.jelly_warp(id).is_active());
        assert_eq!(wm.wake_timeout(t), None);

        // Animations off also disables jelly in desktop mode.
        wm.set_phone(false, FHD, RESERVE, t);
        wm.jelly_impulse(id, 40.0, 0.0, 0.0, t);
        assert!(wm.jelly_warp(id).is_active());
        wm.set_animations_enabled(false);
        assert!(!wm.jelly_warp(id).is_active());
        assert_eq!(wm.wake_timeout(t), None);
    }
}
