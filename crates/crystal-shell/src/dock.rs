//! The floating dock: Start, pinned apps, and running apps that are not
//! pinned, with running and focused indicators and hover tooltips.

use crate::ui::{self, CAPTION, Painter};
use crate::{View, Window};
use crystal_renderer::{Rect, Theme, icon};

const CELL: u32 = 56;
const ICON: u32 = 44;
const PADDING: u32 = 8;
const DIVIDER: u32 = 13;
/// Transparent space above the pill for tooltips.
const TOOLTIP_SPACE: u32 = 36;
/// Transparent margin around the pill for its shadow.
const SHADOW_MARGIN: u32 = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Start,
    /// An installed app (index into `View::apps`).
    App(usize),
    /// Windows whose app is unknown, grouped by app ID.
    Other(String),
}

pub struct Layout {
    pub items: Vec<Item>,
    /// Cells in surface coordinates.
    pub cells: Vec<Rect>,
    pub pill: Rect,
    pub divider: Option<i32>,
    pub size: (u32, u32),
    /// Surface position on the output.
    pub position: (i32, i32),
}

impl Layout {
    pub fn new(view: &View<'_>) -> Self {
        let pinned = view.pinned();
        let mut items = vec![Item::Start];
        items.extend(pinned.iter().map(|index| Item::App(*index)));
        let mut extra = Vec::new();
        for window in view.windows {
            let item = match crate::apps::app_for_window(view.apps, &window.app_id) {
                Some(app) => {
                    let index = view
                        .apps
                        .iter()
                        .position(|candidate| std::ptr::eq(candidate, app))
                        .expect("app comes from the list");
                    if pinned.contains(&index) {
                        continue;
                    }
                    Item::App(index)
                }
                None => Item::Other(if window.app_id.is_empty() {
                    window.title.clone()
                } else {
                    window.app_id.clone()
                }),
            };
            if !extra.contains(&item) {
                extra.push(item);
            }
        }
        let pinned_count = items.len();
        items.extend(extra);
        let divider_width = if items.len() > pinned_count {
            DIVIDER
        } else {
            0
        };
        let pill_width = PADDING * 2 + items.len() as u32 * CELL + divider_width;
        let pill = Rect {
            x: SHADOW_MARGIN as i32,
            y: TOOLTIP_SPACE as i32,
            width: pill_width,
            height: Theme::DOCK_HEIGHT,
        };
        let mut x = pill.x + PADDING as i32;
        let mut divider = None;
        let cells = (0..items.len())
            .map(|index| {
                if index == pinned_count && divider_width > 0 {
                    divider = Some(x + DIVIDER as i32 / 2);
                    x += DIVIDER as i32;
                }
                let cell = Rect {
                    x,
                    y: pill.y + (Theme::DOCK_HEIGHT - CELL) as i32 / 2,
                    width: CELL,
                    height: CELL,
                };
                x += CELL as i32;
                cell
            })
            .collect();
        let size = (
            pill_width + SHADOW_MARGIN * 2,
            TOOLTIP_SPACE + Theme::DOCK_HEIGHT + Theme::DOCK_MARGIN,
        );
        let position = (
            (view.output.0 as i32 - size.0 as i32) / 2,
            view.output.1 as i32 - size.1 as i32,
        );
        Self {
            items,
            cells,
            pill,
            divider,
            size,
            position,
        }
    }

    pub fn hit(&self, x: i32, y: i32) -> Option<usize> {
        self.cells.iter().position(|cell| {
            x >= cell.x
                && x < cell.x + cell.width as i32
                && y >= cell.y
                && y < cell.y + cell.height as i32
        })
    }
}

/// Windows that belong to a dock item.
pub fn windows_for<'a>(view: &View<'a>, item: &Item) -> Vec<&'a Window> {
    view.windows
        .iter()
        .filter(|window| match item {
            Item::Start => false,
            Item::App(index) => crate::apps::app_for_window(view.apps, &window.app_id)
                .is_some_and(|app| std::ptr::eq(app, &view.apps[*index])),
            Item::Other(id) => {
                (if window.app_id.is_empty() {
                    &window.title
                } else {
                    &window.app_id
                }) == id
            }
        })
        .collect()
}

fn item_name(view: &View<'_>, item: &Item) -> String {
    match item {
        Item::Start => "Start".into(),
        Item::App(index) => view.apps[*index].name.clone(),
        Item::Other(id) => id.rsplit('.').next().unwrap_or(id).to_owned(),
    }
}

pub fn render(view: &View<'_>, layout: &Layout, hover: Option<usize>, start_open: bool) -> Painter {
    let tokens = view.tokens;
    let mut painter = Painter::new(layout.size.0, layout.size.1);
    painter.shadow(layout.pill, Theme::DOCK_RADIUS, &tokens);
    painter.glass(layout.pill, Theme::DOCK_RADIUS, &tokens, !view.blur);
    if let Some(x) = layout.divider {
        painter.fill(
            Rect {
                x,
                y: layout.pill.y + 14,
                width: 1,
                height: Theme::DOCK_HEIGHT - 28,
            },
            0,
            tokens.edge,
        );
    }
    for (index, (item, cell)) in layout.items.iter().zip(&layout.cells).enumerate() {
        let highlight = Rect {
            x: cell.x + 2,
            y: cell.y + 2,
            width: cell.width - 4,
            height: cell.height - 4,
        };
        if *item == Item::Start && start_open {
            painter.fill(highlight, 12, tokens.press);
        } else if hover == Some(index) {
            painter.fill(highlight, 12, tokens.hover);
        }
        let icon_x = cell.x + ((CELL - ICON) / 2) as i32;
        let icon_y = cell.y + ((CELL - ICON) / 2) as i32 - 2;
        match item {
            Item::Start => {
                let size = 26;
                let offset = ((ICON - size) / 2) as i32;
                icon::start(
                    &mut painter.canvas(),
                    icon_x + offset,
                    icon_y + offset,
                    size,
                    tokens.text,
                    tokens.accent,
                );
            }
            Item::App(app) => {
                let app = &view.apps[*app];
                painter.app_icon(Some(app), &app.name, icon_x, icon_y, ICON);
            }
            Item::Other(_) => {
                let name = item_name(view, item);
                painter.app_icon(None, &name, icon_x, icon_y, ICON);
            }
        }
        let windows = windows_for(view, item);
        if !windows.is_empty() {
            let focused = windows
                .iter()
                .any(|window| (window.client, window.surface) == view.focus);
            let width = if focused { 14 } else { 4 };
            painter.fill(
                Rect {
                    x: cell.x + (CELL as i32 - width) / 2,
                    y: cell.y + CELL as i32 - 4,
                    width: width as u32,
                    height: 4,
                },
                2,
                if focused {
                    tokens.accent
                } else {
                    tokens.text_2
                },
            );
        }
    }
    if let Some(index) = hover
        && let (Some(item), Some(cell)) = (layout.items.get(index), layout.cells.get(index))
    {
        let label = item_name(view, item);
        let width = ui::text_width(&label, CAPTION) as u32 + 20;
        let tip = Rect {
            x: (cell.x + CELL as i32 / 2 - width as i32 / 2)
                .clamp(0, layout.size.0 as i32 - width as i32),
            y: layout.pill.y - 30,
            width,
            height: 24,
        };
        painter.glass(tip, 8, &tokens, true);
        painter.text_centered(
            tip.x + width as i32 / 2,
            tip.y + Painter::baseline_in(24, CAPTION),
            &label,
            CAPTION,
            tokens.text,
        );
    }
    painter
}
