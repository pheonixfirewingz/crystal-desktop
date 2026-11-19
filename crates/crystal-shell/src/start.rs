//! The Windows 11-style start menu: search, a pinned grid (or filtered
//! results while typing), and a footer with the user and power button.

use crate::View;
use crate::apps::AppEntry;
use crate::ui::{self, BODY, Painter, TITLE};
use crystal_renderer::{Rect, Theme, icon};

const MARGIN: u32 = 20;
const PADDING: i32 = 24;
const COLUMNS: u32 = 6;
const CELL: u32 = 88;
const ROW: u32 = 44;
const FOOTER: u32 = 56;
const SEARCH_HEIGHT: u32 = 40;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    /// Index into the current matches.
    App(usize),
    Power,
}

pub struct Layout {
    /// The menu panel in surface coordinates.
    pub panel: Rect,
    pub size: (u32, u32),
    pub position: (i32, i32),
    pub search: Rect,
    /// One rectangle per visible match, in match order.
    pub entries: Vec<Rect>,
    pub grid: bool,
    pub power: Rect,
}

impl Layout {
    pub fn new(view: &View<'_>, matches: usize, searching: bool) -> Self {
        let width = 600.min(view.output.0.saturating_sub(24)).max(320);
        let available = view
            .output
            .1
            .saturating_sub(Theme::TOP_BAR_HEIGHT + Theme::DOCK_RESERVE + 24);
        let height = 640.min(available).max(280);
        let panel = Rect {
            x: MARGIN as i32,
            y: MARGIN as i32,
            width,
            height,
        };
        let size = (width + MARGIN * 2, height + MARGIN * 2);
        let position = (
            (view.output.0 as i32 - size.0 as i32) / 2,
            view.output.1 as i32 - Theme::DOCK_RESERVE as i32 - 2 - height as i32 - MARGIN as i32,
        );
        let search = Rect {
            x: panel.x + PADDING,
            y: panel.y + PADDING,
            width: width - PADDING as u32 * 2,
            height: SEARCH_HEIGHT,
        };
        let body_top = search.y + SEARCH_HEIGHT as i32 + 52;
        let body_bottom = panel.y + height as i32 - FOOTER as i32 - 8;
        let entries = if searching {
            let rows = ((body_bottom - body_top).max(0) as u32 / ROW) as usize;
            (0..matches.min(rows))
                .map(|index| Rect {
                    x: search.x,
                    y: body_top + (index as u32 * ROW) as i32,
                    width: search.width,
                    height: ROW,
                })
                .collect()
        } else {
            let grid_x = panel.x + (width as i32 - (COLUMNS * CELL) as i32) / 2;
            let rows = ((body_bottom - body_top).max(0) as u32 / CELL) as usize;
            (0..matches.min(rows * COLUMNS as usize))
                .map(|index| Rect {
                    x: grid_x + (index as u32 % COLUMNS * CELL) as i32,
                    y: body_top + (index as u32 / COLUMNS * CELL) as i32,
                    width: CELL,
                    height: CELL,
                })
                .collect()
        };
        let footer_y = panel.y + height as i32 - FOOTER as i32;
        let power = Rect {
            x: panel.x + width as i32 - PADDING - 32,
            y: footer_y + (FOOTER as i32 - 32) / 2,
            width: 32,
            height: 32,
        };
        Self {
            panel,
            size,
            position,
            search,
            entries,
            grid: !searching,
            power,
        }
    }

    pub fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        let inside = |rect: &Rect| {
            x >= rect.x
                && x < rect.x + rect.width as i32
                && y >= rect.y
                && y < rect.y + rect.height as i32
        };
        if inside(&self.power) {
            return Some(Hit::Power);
        }
        self.entries.iter().position(inside).map(Hit::App)
    }
}

pub struct Menu<'a> {
    pub matches: &'a [&'a AppEntry],
    pub query: &'a str,
    pub selection: usize,
    pub hover: Option<Hit>,
}

pub fn render(view: &View<'_>, layout: &Layout, menu: &Menu<'_>) -> Painter {
    let tokens = view.tokens;
    let mut painter = Painter::new(layout.size.0, layout.size.1);
    painter.shadow(layout.panel, Theme::DOCK_RADIUS, &tokens);
    painter.glass(layout.panel, Theme::DOCK_RADIUS, &tokens, true);

    // Search field.
    painter.fill(layout.search, Theme::CONTROL_RADIUS, tokens.hover);
    painter.canvas().rounded_border(
        Rect {
            height: layout.search.height,
            ..layout.search
        },
        Theme::CONTROL_RADIUS,
        1,
        tokens.accent,
    );
    icon::search(
        &mut painter.canvas(),
        layout.search.x + 14,
        layout.search.y + 12,
        16,
        tokens.text_2,
    );
    let text_y = layout.search.y + Painter::baseline_in(SEARCH_HEIGHT, BODY);
    if menu.query.is_empty() {
        painter.text(
            layout.search.x + 42,
            text_y,
            "Search apps",
            BODY,
            tokens.text_2,
        );
    } else {
        let end = painter.text(layout.search.x + 42, text_y, menu.query, BODY, tokens.text);
        painter.fill(
            Rect {
                x: end + 2,
                y: layout.search.y + 11,
                width: 2,
                height: SEARCH_HEIGHT - 22,
            },
            1,
            tokens.accent,
        );
    }

    let header = if layout.grid {
        "Pinned"
    } else {
        "Best matches"
    };
    painter.text(
        layout.search.x + 4,
        layout.search.y + SEARCH_HEIGHT as i32 + 18,
        header,
        TITLE,
        tokens.text,
    );
    if menu.matches.is_empty() {
        painter.text_centered(
            layout.panel.x + layout.panel.width as i32 / 2,
            layout.search.y + SEARCH_HEIGHT as i32 + 80,
            "No apps match your search",
            BODY,
            tokens.text_2,
        );
    }
    for (index, (app, rect)) in menu.matches.iter().zip(&layout.entries).enumerate() {
        let highlight = Rect {
            x: rect.x + 2,
            y: rect.y + 2,
            width: rect.width - 4,
            height: rect.height - 4,
        };
        if index == menu.selection {
            painter.fill(highlight, 10, tokens.press);
        } else if menu.hover == Some(Hit::App(index)) {
            painter.fill(highlight, 10, tokens.hover);
        }
        if layout.grid {
            painter.app_icon(Some(app), &app.name, rect.x + 22, rect.y + 10, 44);
            painter.text_centered(
                rect.x + CELL as i32 / 2,
                rect.y + 60,
                &ui::ellipsize(&app.name, BODY - 1, CELL as i32 - 8),
                BODY - 1,
                tokens.text,
            );
        } else {
            painter.app_icon(Some(app), &app.name, rect.x + 8, rect.y + 6, 32);
            painter.text(
                rect.x + 52,
                rect.y + Painter::baseline_in(ROW, BODY),
                &ui::ellipsize(&app.name, BODY, rect.width as i32 - 64),
                BODY,
                tokens.text,
            );
        }
    }

    // Footer: user and power.
    let footer_y = layout.panel.y + layout.panel.height as i32 - FOOTER as i32;
    painter.fill(
        Rect {
            x: layout.panel.x,
            y: footer_y,
            width: layout.panel.width,
            height: 1,
        },
        0,
        tokens.edge,
    );
    let user = std::env::var("USER").unwrap_or_else(|_| "User".into());
    let avatar = (layout.panel.x + PADDING + 16, footer_y + FOOTER as i32 / 2);
    painter
        .canvas()
        .circle(avatar.0 as f32, avatar.1 as f32, 16.0, tokens.accent);
    painter.text_centered(
        avatar.0,
        avatar.1 - 9,
        &user
            .chars()
            .next()
            .unwrap_or('U')
            .to_uppercase()
            .to_string(),
        TITLE,
        tokens.on_accent,
    );
    painter.text(
        avatar.0 + 26,
        footer_y + Painter::baseline_in(FOOTER, BODY),
        &user,
        BODY,
        tokens.text,
    );
    if menu.hover == Some(Hit::Power) {
        painter.fill(layout.power, Theme::CONTROL_RADIUS, tokens.hover);
    }
    icon::power(
        &mut painter.canvas(),
        layout.power.x + 8,
        layout.power.y + 8,
        16,
        tokens.text,
    );
    painter
}
