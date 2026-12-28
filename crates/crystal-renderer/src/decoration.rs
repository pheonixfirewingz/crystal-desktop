//! Server-side window decoration geometry.

use crate::{Rect, Theme};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DecorationControl {
    Minimize,
    Maximize,
    Close,
}

/// Window state flags affecting server-side decoration geometry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowState {
    pub maximized: bool,
    pub tiled: bool,
    pub fullscreen: bool,
}

impl WindowState {
    /// A normal floating window with borders and all three titlebar controls.
    pub const FLOATING: Self = Self {
        maximized: false,
        tiled: false,
        fullscreen: false,
    };
}

/// Exact server-decoration geometry. Rendering and input routing consume this API.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecorationLayout {
    pub frame: Rect,
    pub titlebar: Rect,
    pub minimize: Rect,
    pub maximize: Rect,
    pub close: Rect,
    pub tiled: bool,
}

impl DecorationLayout {
    #[must_use]
    pub fn for_window(content: Rect, state: WindowState) -> Self {
        Self::for_window_scaled(content, state, 120)
    }

    /// Server-decoration geometry in physical pixels at `scale_120` (where
    /// `120` is 1.0×, `150` is 1.25×, `180` is 1.5×, `240` is 2.0×).
    /// At `scale_120 == 120`, this is identical to `for_window`.
    #[must_use]
    pub fn for_window_scaled(content: Rect, state: WindowState, scale_120: u32) -> Self {
        if state.fullscreen {
            let empty = Rect {
                x: content.x,
                y: content.y,
                width: 0,
                height: 0,
            };
            return Self {
                frame: content,
                titlebar: empty,
                minimize: empty,
                maximize: empty,
                close: empty,
                tiled: state.tiled,
            };
        }
        let s = scale_120.max(120);
        let scale_u = |v: u32| {
            if s == 120 {
                v
            } else {
                ((u64::from(v) * u64::from(s) + 60) / 120).max(1) as u32
            }
        };
        let border = if state.maximized {
            0
        } else {
            scale_u(1) as i32
        };
        let title_height = scale_u(Theme::TITLEBAR_HEIGHT);
        let control_width = scale_u(Theme::CONTROL_WIDTH);
        let frame = Rect {
            x: content.x - border,
            y: content.y - title_height as i32 - border,
            width: content.width + border as u32 * 2,
            height: content.height + title_height + border as u32 * 2,
        };
        let titlebar = Rect {
            x: frame.x,
            y: frame.y,
            width: frame.width,
            height: title_height + border as u32,
        };
        let zone = |index: i32| Rect {
            x: frame.x + frame.width as i32 - control_width as i32 * index,
            y: frame.y,
            width: control_width,
            height: title_height,
        };
        Self {
            frame,
            titlebar,
            minimize: zone(3),
            maximize: zone(2),
            close: zone(1),
            tiled: state.tiled,
        }
    }

    /// Converts an outer window frame rectangle (including title bar and 1px
    /// border) into the client surface content rectangle.
    #[must_use]
    pub fn content_for_frame(frame: Rect, state: WindowState) -> Rect {
        if state.fullscreen {
            return frame;
        }
        let border = if state.maximized { 0 } else { 1 };
        let title_height = Theme::TITLEBAR_HEIGHT;
        Rect {
            x: frame.x + border,
            y: frame.y + title_height as i32 + border,
            width: frame.width.saturating_sub(border as u32 * 2).max(1),
            height: frame
                .height
                .saturating_sub(title_height + border as u32 * 2)
                .max(1),
        }
    }

    /// Computes the outer frame rectangle for a client surface content rectangle.
    #[must_use]
    pub fn frame_for_content(content: Rect, state: WindowState) -> Rect {
        Self::for_window(content, state).frame
    }

    #[must_use]
    pub fn control_at(self, x: i32, y: i32) -> Option<DecorationControl> {
        let contains =
            |r: Rect| x >= r.x && y >= r.y && x < r.x + r.width as i32 && y < r.y + r.height as i32;
        if contains(self.close) {
            Some(DecorationControl::Close)
        } else if !self.tiled && contains(self.maximize) {
            Some(DecorationControl::Maximize)
        } else if !self.tiled && contains(self.minimize) {
            Some(DecorationControl::Minimize)
        } else {
            None
        }
    }

    #[must_use]
    pub fn draggable_at(self, x: i32, y: i32) -> bool {
        x >= self.titlebar.x
            && y >= self.titlebar.y
            && x < self.titlebar.x + self.titlebar.width as i32
            && y < self.titlebar.y + self.titlebar.height as i32
            && self.control_at(x, y).is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoration_controls_are_disjoint_and_not_draggable() {
        let content = Rect {
            x: 100,
            y: 80,
            width: 400,
            height: 240,
        };
        let layout = DecorationLayout::for_window(content, WindowState::FLOATING);
        assert_eq!(Theme::TITLEBAR_HEIGHT, 30);
        assert_eq!(Theme::CONTROL_WIDTH, 40);
        assert_eq!(Theme::WINDOW_RADIUS, 12);
        assert_eq!(
            layout.frame,
            Rect {
                x: 99,
                y: 49,
                width: 402,
                height: 272
            }
        );
        assert_eq!(
            DecorationLayout::content_for_frame(layout.frame, WindowState::FLOATING),
            content
        );
        // Windows 11 order, 40x30 controls flush with the frame's right edge.
        assert_eq!(layout.close.x + layout.close.width as i32, 501);
        assert_eq!((layout.close.width, layout.close.height), (40, 30));
        assert!(layout.minimize.x < layout.maximize.x && layout.maximize.x < layout.close.x);
        for (rect, control) in [
            (layout.minimize, DecorationControl::Minimize),
            (layout.maximize, DecorationControl::Maximize),
            (layout.close, DecorationControl::Close),
        ] {
            let point = (rect.x + 1, rect.y + 1);
            assert_eq!(layout.control_at(point.0, point.1), Some(control));
            assert!(!layout.draggable_at(point.0, point.1));
        }
        assert!(layout.draggable_at(layout.titlebar.x + 12, layout.titlebar.y + 12));

        // Tiled windows show only Close; minimize/maximize regions are draggable for tile swap.
        let tiled = DecorationLayout::for_window(
            content,
            WindowState {
                tiled: true,
                ..WindowState::FLOATING
            },
        );
        assert_eq!(
            tiled.control_at(tiled.close.x + 1, tiled.close.y + 1),
            Some(DecorationControl::Close)
        );
        assert_eq!(
            tiled.control_at(tiled.maximize.x + 1, tiled.maximize.y + 1),
            None
        );
        assert_eq!(
            tiled.control_at(tiled.minimize.x + 1, tiled.minimize.y + 1),
            None
        );
        assert!(tiled.draggable_at(tiled.maximize.x + 1, tiled.maximize.y + 1));
    }

    #[test]
    fn maximized_decoration_has_no_outer_border() {
        let layout = DecorationLayout::for_window(
            Rect {
                x: 0,
                y: 48,
                width: 800,
                height: 404,
            },
            WindowState {
                maximized: true,
                ..WindowState::FLOATING
            },
        );
        assert_eq!(
            layout.frame,
            Rect {
                x: 0,
                y: 18,
                width: 800,
                height: 434
            }
        );
        assert_eq!(layout.titlebar.height, Theme::TITLEBAR_HEIGHT);
    }
}
