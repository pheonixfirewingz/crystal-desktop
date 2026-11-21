//! The taskbar (`plan/ui_design_spec.md`, "Taskbar"): floating glass 8px
//! from the bottom and sides, 48px high, 16px radius. Three columns, with
//! the left and right ones equally wide so the centre group stays centred:
//! workspaces and the layout button; Start and the apps; status and clock.

use crate::{
    LAYOUT_TILING, Msg, PHONE_TASKBAR_SURFACE_HEIGHT, Panel, Shell, TASKBAR_SURFACE_HEIGHT,
};
use crystal_renderer::Theme;
use crystal_ui::geom::{Insets, Point, Radii};
use crystal_ui::icon::{IconName, app_glyph};
use crystal_ui::layout::{Align, Column, Justify, PanelBox, Row};
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    AppIcon, Badge, Diagram, DiagramKind, Divider, Icon, Label, Logo, status_strip,
    status_strip_button, taskbar_app, taskbar_button, workspace_pill,
};

/// Workspaces always shown; higher ones appear while occupied or active.
const MIN_WORKSPACES: u32 = 5;
const CELL: f32 = 44.0;
const BUTTON: f32 = 40.0;
const GAP: f32 = 2.0;
const PADDING: f32 = 6.0;

/// One app in the centre group: pinned Crystal apps first, then running
/// apps that are not pinned.
pub struct Item {
    /// The pinned app's id, or the lower-cased window app id.
    pub key: String,
    /// The app's logo, or its glyph when it has none.
    pub icon: AppIcon,
}

/// The icon for taskbar `key`: its logo when one was loaded, else its glyph.
pub fn app_icon(shell: &Shell, key: &str) -> AppIcon {
    match shell.logos.get(key) {
        Some(Some(logo)) => AppIcon::Logo(logo.clone()),
        _ => {
            let (glyph, color) = app_glyph(key);
            AppIcon::Glyph(glyph, color)
        }
    }
}

pub fn items(shell: &Shell) -> Vec<Item> {
    let mut items: Vec<Item> = shell
        .apps
        .iter()
        .filter(|app| app.id.starts_with("crystal."))
        .map(|app| Item {
            key: app.id.clone(),
            icon: app_icon(shell, &app.id),
        })
        .collect();
    for window in &shell.windows {
        let key = match crate::apps::app_for_window(&shell.apps, &window.app_id) {
            Some(app) => app.id.clone(),
            None => window.app_id.to_lowercase(),
        };
        if !items.iter().any(|item| item.key == key) {
            let mut icon = app_icon(shell, &key);
            // An app without a logo shows the icon its window set.
            if matches!(icon, AppIcon::Glyph(..))
                && let Some(logo) = shell.window_icons.get(&window.id())
            {
                icon = AppIcon::Logo(logo.clone());
            }
            items.push(Item { key, icon });
        }
    }
    items
}

/// Workspaces the switcher shows (1–5, plus occupied or active higher ones).
pub fn workspace_count(shell: &Shell) -> u32 {
    let highest_occupied = (0..9)
        .rev()
        .find(|index| shell.occupancy & (1 << index) != 0)
        .map_or(0, |index| index + 1);
    MIN_WORKSPACES
        .max(shell.workspace + 1)
        .max(highest_occupied)
        .min(9)
}

fn centre_width(count: usize) -> f32 {
    BUTTON + count as f32 * (CELL + GAP)
}

/// Width of each side column.
fn side_width(shell: &Shell, count: usize) -> f32 {
    let inner = shell.output.0 as f32 - Theme::TASKBAR_MARGIN as f32 * 2.0 - PADDING * 2.0;
    ((inner - centre_width(count)) * 0.5).max(0.0)
}

fn small_icon(name: IconName, color: ColorToken, dimmed: bool) -> Node<Msg> {
    Node::icon(
        Icon::new(name)
            .with_size(14.0)
            .with_box_size(16.0)
            .with_color(color)
            .dimmed(dimmed),
    )
}

pub fn battery_icon(percent: u8) -> IconName {
    match percent {
        0..=10 => IconName::BatteryEmpty,
        11..=37 => IconName::BatteryQuarter,
        38..=62 => IconName::BatteryHalf,
        63..=87 => IconName::BatteryThreeQuarters,
        _ => IconName::BatteryFull,
    }
}

fn status_button(shell: &Shell) -> Node<Msg> {
    let quick = shell.quick();
    let mut icons = Vec::new();
    if quick.do_not_disturb {
        icons.push(small_icon(IconName::Moon, ColorToken::Text2, false));
    }
    icons.push(small_icon(
        IconName::Wifi,
        ColorToken::Text,
        !shell.wifi_on() || shell.status.network.is_none(),
    ));
    let volume = if shell.status.muted() || shell.volume() == 0 {
        IconName::VolumeXmark
    } else {
        IconName::VolumeHigh
    };
    icons.push(small_icon(volume, ColorToken::Text, false));
    if let Some(battery) = shell.status.battery {
        icons.push(small_icon(
            battery_icon(battery.percent),
            ColorToken::Text,
            false,
        ));
        icons.push(Node::label(
            Label::new(format!("{}%", battery.percent))
                .with_style(TextStyle::caption().with_size(12.0).with_tabular(true)),
        ));
    }
    taskbar_button(
        Node::row(Row::new(icons).with_gap(8.0).with_align(Align::Center)),
        10.0,
        shell.panel() == Some(Panel::Quick),
    )
    .on_click(Msg::StatusButton)
}

/// The usage applet: CPU and memory in use, opening the usage panel.
fn usage_button(shell: &Shell) -> Node<Msg> {
    let figure = |text: String| {
        Node::label(
            Label::new(text).with_style(TextStyle::caption().with_size(12.0).with_tabular(true)),
        )
    };
    taskbar_button(
        Node::row(
            Row::new(vec![
                small_icon(IconName::Microchip, ColorToken::Text, false),
                figure(shell.usage.cpu_text()),
                small_icon(IconName::Memory, ColorToken::Text, false),
                figure(shell.usage.memory_text()),
            ])
            .with_gap(6.0)
            .with_align(Align::Center),
        ),
        10.0,
        shell.panel() == Some(Panel::Usage),
    )
    .on_click(Msg::UsageButton)
}

fn clock_button(shell: &Shell) -> Node<Msg> {
    let mut children = Vec::new();
    if shell.unread() > 0 {
        children.push(Node::badge(Badge::new(shell.unread())));
    }
    children.push(Node::column(
        Column::new(vec![
            Node::label(
                Label::new(&shell.status.clock).with_style(
                    TextStyle::caption()
                        .with_size(12.0)
                        .with_weight(FontWeight::Medium)
                        .with_tabular(true)
                        .with_line_height(1.2),
                ),
            ),
            Node::label(
                Label::new(&shell.status.date)
                    .with_style(TextStyle::caption().with_line_height(1.2))
                    .secondary(),
            ),
        ])
        .with_align(Align::End),
    ));
    taskbar_button(
        Node::row(Row::new(children).with_gap(8.0).with_align(Align::Center)),
        10.0,
        shell.panel() == Some(Panel::Centre),
    )
    .on_click(Msg::ClockButton)
}

pub fn view(shell: &Shell) -> Node<Msg> {
    if shell.output.0 == 0 {
        return Node::column(Column::new(Vec::new()));
    }
    let items = items(shell);
    let compact = shell.compact();

    // Centre: Start and the apps.
    let focused_key = shell
        .windows
        .iter()
        .find(|window| {
            window.id() == shell.focus && (compact || window.workspace == shell.workspace)
        })
        .map(
            |window| match crate::apps::app_for_window(&shell.apps, &window.app_id) {
                Some(app) => app.id.clone(),
                None => window.app_id.to_lowercase(),
            },
        );
    let mut centre = vec![
        taskbar_button(
            Node::logo(Logo::new(22.0)),
            0.0,
            shell.panel() == Some(Panel::Start),
        )
        .width_px(BUTTON)
        .on_click(Msg::StartButton),
    ];
    for item in &items {
        let running = !shell.taskbar_windows(&item.key).is_empty();
        let focused = focused_key.as_deref() == Some(item.key.as_str());
        let mut button = taskbar_app(&item.icon, running, focused)
            .on_click(Msg::TaskbarApp(item.key.clone()))
            .on_middle(Msg::TaskbarNew(item.key.clone()))
            .on_secondary(Msg::TaskbarMenu(item.key.clone()));
        if compact {
            button = button.on_long_press(Msg::TaskbarMenu(item.key.clone()));
        }
        centre.push(button);
    }

    if compact {
        let dock_row = Node::row(
            Row::new(centre)
                .with_gap(GAP)
                .with_align(Align::Center)
                .with_justify(Justify::Center),
        )
        .fill_width();
        let bar = Node::panel_box(
            PanelBox::new(dock_row)
                .with_radii(Radii::uniform(Theme::PHONE_TASKBAR_RADIUS as f32))
                .with_padding(Insets::xy(PADDING, 0.0))
                .with_glass(WidgetGlass::Glass { floating: true }),
        )
        .height_px(Theme::PHONE_TASKBAR_HEIGHT as f32)
        .fill_width();
        let margin = Theme::TASKBAR_MARGIN as f32;
        let top = PHONE_TASKBAR_SURFACE_HEIGHT as f32 - Theme::PHONE_TASKBAR_HEIGHT as f32 - margin;
        return Node::column(
            Column::new(vec![bar]).with_padding(Insets::new(top, margin, margin, margin)),
        );
    }

    let side = side_width(shell, items.len());

    // Left: workspaces, divider, layout button.
    let pills = (0..workspace_count(shell))
        .map(|index| {
            workspace_pill(
                index + 1,
                index == shell.workspace,
                shell.occupancy & (1 << index) != 0,
                Msg::Workspace(index),
            )
        })
        .collect();
    let switcher = Node::row(
        Row::new(pills)
            .with_gap(4.0)
            .with_align(Align::Center)
            .with_padding(Insets::xy(4.0, 0.0)),
    )
    .height_px(BUTTON)
    .on_scroll(Msg::WorkspaceStep(-1), Msg::WorkspaceStep(1));
    let kind = if shell.layout == LAYOUT_TILING {
        DiagramKind::Tiling
    } else {
        DiagramKind::Floating
    };
    let layout_button = taskbar_button(
        Node::diagram(Diagram::glyph(kind, 17, ColorToken::Text2)),
        0.0,
        false,
    )
    .width_px(BUTTON)
    .on_click(Msg::ToggleLayout);
    let left = Node::row(
        Row::new(vec![
            switcher,
            Node::row(
                Row::new(vec![Node::divider(Divider::vertical().with_length(24.0))])
                    .with_padding(Insets::xy(6.0, 0.0)),
            ),
            layout_button,
        ])
        .with_gap(GAP)
        .with_align(Align::Center),
    )
    .width_px(side);

    let centre = Node::row(Row::new(centre).with_gap(GAP).with_align(Align::Center));

    // Right: usage, status, and clock.
    let right = Node::row(
        Row::new(vec![
            usage_button(shell),
            status_button(shell),
            clock_button(shell),
        ])
        .with_gap(GAP)
        .with_align(Align::Center)
        .with_justify(Justify::End),
    )
    .width_px(side);

    let bar = Node::panel_box(
        PanelBox::new(Node::row(
            Row::new(vec![left, centre, right]).with_align(Align::Center),
        ))
        .with_radii(Radii::uniform(Theme::TASKBAR_RADIUS as f32))
        .with_padding(Insets::xy(PADDING, 0.0))
        .with_glass(WidgetGlass::Glass { floating: true }),
    )
    .height_px(Theme::TASKBAR_HEIGHT as f32)
    .fill_width();
    let margin = Theme::TASKBAR_MARGIN as f32;
    let top = TASKBAR_SURFACE_HEIGHT as f32 - Theme::TASKBAR_HEIGHT as f32 - margin;
    Node::column(Column::new(vec![bar]).with_padding(Insets::new(top, margin, margin, margin)))
}

/// Top status strip shown on phones (`PHONE_STATUS_HEIGHT`): time (+ unread
/// dot/count) on the left opening the notification centre, DND/Wi-Fi/battery
/// on the right opening Quick Settings.
pub fn status_strip_view(shell: &Shell) -> Node<Msg> {
    if shell.output.0 == 0 {
        return Node::column(Column::new(Vec::new()));
    }
    let time_text = if shell.unread() > 0 {
        format!("{}  •{}", shell.status.clock, shell.unread())
    } else {
        shell.status.clock.clone()
    };
    let left = status_strip_button(Node::row(
        Row::new(vec![Node::label(
            Label::new(time_text).with_style(
                TextStyle::caption()
                    .with_size(13.0)
                    .with_weight(FontWeight::Semibold)
                    .with_tabular(true),
            ),
        )])
        .with_align(Align::Center),
    ))
    .on_click(Msg::ClockButton);

    let quick = shell.quick();
    let mut right_icons = Vec::new();
    if quick.do_not_disturb {
        right_icons.push(small_icon(IconName::Moon, ColorToken::Text2, false));
    }
    right_icons.push(small_icon(
        IconName::Wifi,
        ColorToken::Text,
        !shell.wifi_on() || shell.status.network.is_none(),
    ));
    if let Some(battery) = shell.status.battery {
        right_icons.push(small_icon(
            battery_icon(battery.percent),
            ColorToken::Text,
            false,
        ));
    }
    let right = status_strip_button(Node::row(
        Row::new(right_icons)
            .with_gap(6.0)
            .with_align(Align::Center),
    ))
    .on_click(Msg::StatusButton);

    status_strip(left, right)
}

/// Where an app's right-click menu goes: centred over its cell, 8px above
/// the taskbar or phone dock.
pub fn app_menu_anchor(shell: &Shell, key: &str) -> Point {
    let items = items(shell);
    let index = items.iter().position(|item| item.key == key).unwrap_or(0);
    let cell_x = if shell.compact() {
        let centre_start = (shell.output.0 as f32 - centre_width(items.len())) * 0.5;
        centre_start + BUTTON + GAP + index as f32 * (CELL + GAP)
    } else {
        let side = side_width(shell, items.len());
        Theme::TASKBAR_MARGIN as f32 + PADDING + side + BUTTON + GAP + index as f32 * (CELL + GAP)
    };
    let centre = cell_x + CELL * 0.5;
    Point::new(
        centre,
        shell.output.1.saturating_sub(Theme::TASKBAR_RESERVE) as f32,
    )
}
