//! The top bar: workspaces and the focused app on the left; status and
//! the clock on the right.

use crate::View;
use crate::ui::{self, BODY, Painter};
use crystal_renderer::{Rect, Theme};

pub const HEIGHT: u32 = Theme::TOP_BAR_HEIGHT;
const WORKSPACES: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Workspace(u32),
    Status,
    Clock,
}

pub struct Layout {
    pub workspaces: Vec<Rect>,
    pub status: Rect,
    pub clock: Rect,
}

impl Layout {
    pub fn new(view: &View<'_>) -> Self {
        let width = view.output.0 as i32;
        let mut x = 14;
        let workspaces = (0..WORKSPACES)
            .map(|index| {
                let dot = if index == view.workspace { 18 } else { 8 };
                // Hit targets are taller and wider than the dots.
                let rect = Rect {
                    x: x - 3,
                    y: 0,
                    width: dot + 6,
                    height: HEIGHT,
                };
                x += dot as i32 + 6;
                rect
            })
            .collect();
        let clock_text = clock_text(view);
        let clock_width = ui::text_width(&clock_text, BODY);
        let clock = Rect {
            x: width - 14 - clock_width - 8,
            y: 4,
            width: clock_width as u32 + 16,
            height: HEIGHT - 8,
        };
        let status_width = 68 + if view.status.battery.is_some() { 44 } else { 0 };
        let status = Rect {
            x: clock.x - 6 - status_width,
            y: 4,
            width: status_width as u32,
            height: HEIGHT - 8,
        };
        Self {
            workspaces,
            status,
            clock,
        }
    }

    pub fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        let inside = |rect: &Rect| {
            x >= rect.x && x < rect.x + rect.width as i32 && y >= 0 && y < HEIGHT as i32
        };
        if let Some(index) = self.workspaces.iter().position(inside) {
            return Some(Hit::Workspace(index as u32));
        }
        if inside(&self.status) {
            return Some(Hit::Status);
        }
        inside(&self.clock).then_some(Hit::Clock)
    }
}

fn clock_text(view: &View<'_>) -> String {
    format!("{}   {}", view.status.date, view.status.clock)
}

pub fn render(view: &View<'_>, hover: Option<Hit>, status_open: bool) -> Painter {
    let tokens = view.tokens;
    let layout = Layout::new(view);
    let width = view.output.0;
    let mut painter = Painter::new(width, HEIGHT);
    let bar = Rect {
        x: 0,
        y: 0,
        width,
        height: HEIGHT,
    };
    let tint = if view.blur {
        tokens.glass
    } else {
        tokens.glass_strong
    };
    painter.fill(bar, 0, tint);
    painter.fill(
        Rect {
            y: HEIGHT as i32 - 1,
            height: 1,
            ..bar
        },
        0,
        tokens.edge,
    );
    for (index, rect) in layout.workspaces.iter().enumerate() {
        let active = index as u32 == view.workspace;
        let dot = Rect {
            x: rect.x + 3,
            y: (HEIGHT as i32 - 8) / 2,
            width: rect.width - 6,
            height: 8,
        };
        let color = if active {
            tokens.accent
        } else if hover == Some(Hit::Workspace(index as u32)) {
            tokens.text
        } else {
            tokens.text_3
        };
        painter.fill(dot, 4, color);
    }
    let title_x = layout
        .workspaces
        .last()
        .map_or(14, |rect| rect.x + rect.width as i32 + 14);
    let title = view.focused_name();
    let available = layout.status.x - title_x - 16;
    painter.text(
        title_x,
        Painter::baseline_in(HEIGHT, BODY),
        &ui::ellipsize(&title, BODY, available),
        BODY,
        tokens.text,
    );
    for (hit, rect, open) in [
        (Hit::Status, layout.status, status_open),
        (Hit::Clock, layout.clock, false),
    ] {
        if open {
            painter.fill(rect, Theme::CONTROL_RADIUS, tokens.press);
        } else if hover == Some(hit) {
            painter.fill(rect, Theme::CONTROL_RADIUS, tokens.hover);
        }
    }
    ui::status_icons(
        &mut painter,
        layout.status.x + 10,
        layout.status.y + (layout.status.height as i32 - 16) / 2,
        view.status,
        &tokens,
    );
    painter.text(
        layout.clock.x + 8,
        Painter::baseline_in(HEIGHT, BODY),
        &clock_text(view),
        BODY,
        tokens.text,
    );
    painter
}
