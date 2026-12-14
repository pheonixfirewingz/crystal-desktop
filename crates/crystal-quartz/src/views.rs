//! Views for Quartz — Crystal Desktop's Windows 11 Task Manager replica.
//!
//! Layout follows Windows 11 Task Manager (left navigation rail, top command
//! bar with search and task actions, 6 sections with CPU/Memory/Disk/Network/GPU
//! performance telemetry) rendered in Crystal Glass using adaptive `ColorToken`s
//! and `crystal-ui` widgets.

use crate::telemetry::{
    AppHistoryRow, DiskTelemetry, GpuTelemetry, HISTORY_LEN, NetTelemetry, PowerImpact,
    PowerTelemetry, ProcessGroup, ProcessKind, ProcessRow, SortColumn, StartupStatus, format_bytes,
    format_cpu_ticks, format_disk_rate, format_kib, format_kib_pair, format_net_rate,
    format_uptime, format_watts, format_wh, subprocess_label,
};
use crate::{Msg, Page, PerfTarget, Quartz, TEAL_ICON, VIOLET_ICON};
use crystal_sys::process::ProcessSignal;
use crystal_sys::system::ProcessState;
use crystal_ui::a11y::{Role, Semantics};
use crystal_ui::geom::{Insets, Point, Radii};
use crystal_ui::icon::{IconName, app_glyph};
use crystal_ui::layout::{Align, Column, Grid, Justify, PanelBox, PressStyle, Row, Scroll};
use crystal_ui::text::{FontWeight, TextAlign, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::{category, group, switch, usage_bar};
use crystal_ui::widgets::{
    Button, Chip, Divider, EditorPointer, Icon, IconButton, Label, LineGraph, Logo, TextField,
};

pub(crate) fn render(app: &Quartz, viewport_width: f32, compact: bool) -> Node<Msg> {
    let narrow_shell = compact || viewport_width < 760.0;
    let content_width = if narrow_shell {
        viewport_width
    } else {
        (viewport_width - sidebar_width(viewport_width)).max(320.0)
    };

    if let Some(run_field) = &app.run_dialog {
        run_task_dialog(run_field, app.status_message.as_deref(), viewport_width)
    } else if narrow_shell {
        Node::column(Column::new(vec![
            top_bar(app, content_width),
            Node::divider(Divider::horizontal()),
            compact_tabs(app),
            Node::divider(Divider::horizontal()),
            page_content(app, content_width).grow(1.0),
            status_footer(app, content_width),
        ]))
        .fill_width()
        .fill_height()
        .glass(WidgetGlass::Page)
    } else {
        Node::row(Row::new(vec![
            sidebar(app, sidebar_width(viewport_width)),
            Node::column(Column::new(vec![
                top_bar(app, content_width),
                Node::divider(Divider::horizontal()),
                page_content(app, content_width).grow(1.0),
                status_footer(app, content_width),
            ]))
            .grow(1.0)
            .fill_height()
            .glass(WidgetGlass::Page),
        ]))
        .fill_width()
        .fill_height()
    }
}

fn sidebar_width(viewport_width: f32) -> f32 {
    if viewport_width < 920.0 { 176.0 } else { 210.0 }
}

fn sidebar(app: &Quartz, width: f32) -> Node<Msg> {
    let nav_items: Vec<Node<Msg>> = Page::ALL
        .iter()
        .map(|&page| {
            category(
                page.label(),
                page.icon(),
                page.icon_color(),
                app.page == page,
                false,
                Msg::SelectPage(page),
            )
        })
        .collect();

    let header = Node::row(
        Row::new(vec![
            Node::icon(
                Icon::new(IconName::Microchip)
                    .with_size(18.0)
                    .with_box_size(24.0)
                    .with_color(TEAL_ICON),
            ),
            Node::column(Column::new(vec![
                Node::label(
                    Label::new("Quartz").with_style(
                        TextStyle::body()
                            .with_size(15.0)
                            .with_weight(FontWeight::Bold),
                    ),
                ),
                Node::label(
                    Label::new("Task Manager")
                        .secondary()
                        .with_style(TextStyle::caption().with_size(11.0)),
                ),
            ])),
        ])
        .with_gap(8.0)
        .with_align(Align::Center),
    )
    .padding(Insets::new(12.0, 10.0, 10.0, 10.0));

    let crystal_note = Node::panel_box(
        PanelBox::new(
            Node::column(
                Column::new(vec![
                    Node::label(
                        Label::new("Quartz Oscillator")
                            .with_style(
                                TextStyle::caption()
                                    .with_size(11.5)
                                    .with_weight(FontWeight::Semibold)
                                    .with_ellipsis(true),
                            )
                            .with_color(TEAL_ICON),
                    ),
                    Node::label(
                        Label::new(format!(
                            "Up {} · {} procs",
                            format_uptime(app.telemetry.summary.uptime_secs),
                            app.telemetry.processes.len()
                        ))
                        .secondary()
                        .with_style(
                            TextStyle::caption()
                                .with_size(11.0)
                                .with_tabular(true)
                                .with_ellipsis(true),
                        ),
                    ),
                ])
                .with_gap(2.0),
            )
            .padding(Insets::all(10.0)),
        )
        .with_glass(WidgetGlass::Panel)
        .with_radii(Radii::uniform(10.0)),
    )
    .fill_width();

    let mut content = vec![header];
    content.extend(nav_items);

    let rail = Node::column(Column::new(vec![
        Node::scroll(Scroll::vertical(
            Node::column(Column::new(content).with_gap(3.0))
                .padding(Insets::xy(8.0, 4.0))
                .fill_width(),
        ))
        .grow(1.0)
        .fill_height(),
        Node::column(Column::new(vec![crystal_note]))
            .padding(Insets::all(8.0))
            .fill_width(),
    ]))
    .grow(1.0)
    .fill_height();

    Node::row(Row::new(vec![
        rail,
        Node::divider(Divider::vertical()).fill_height(),
    ]))
    .width_px(width)
    .fill_height()
    .glass(WidgetGlass::Sidebar)
}

fn compact_tabs(app: &Quartz) -> Node<Msg> {
    let chips: Vec<Node<Msg>> = Page::ALL
        .iter()
        .map(|&page| {
            Node::chip(
                Chip::new(page.label())
                    .with_icon(page.icon())
                    .selected(app.page == page)
                    .on_click(Msg::SelectPage(page)),
            )
        })
        .collect();
    Node::scroll(Scroll::horizontal(
        Node::row(Row::new(chips).with_gap(6.0).with_align(Align::Center))
            .padding(Insets::xy(10.0, 6.0)),
    ))
    .height_px(44.0)
    .fill_width()
}

fn top_bar(app: &Quartz, content_width: f32) -> Node<Msg> {
    let tight = content_width < 660.0;
    let very_tight = content_width < 480.0;
    let title = Node::label(
        Label::new(app.page.label()).with_style(
            TextStyle::body()
                .with_size(if tight { 15.0 } else { 17.0 })
                .with_weight(FontWeight::Semibold)
                .with_ellipsis(true),
        ),
    );

    let search_w = if very_tight {
        110.0
    } else if tight {
        150.0
    } else if content_width < 820.0 {
        180.0
    } else {
        230.0
    };

    let search = Node::panel_box(
        PanelBox::new(
            Node::row(
                Row::new(vec![
                    Node::icon(
                        Icon::new(IconName::MagnifyingGlass)
                            .with_size(12.0)
                            .with_color(ColorToken::Text2),
                    ),
                    search_editor_node(&app.search).height_px(24.0).grow(1.0),
                ])
                .with_gap(6.0)
                .with_align(Align::Center),
            )
            .padding(Insets::xy(8.0, 2.0))
            .fill_width(),
        )
        .with_background(ColorToken::Window)
        .with_border(ColorToken::Edge)
        .with_radii(Radii::uniform(8.0)),
    )
    .width_px(search_w)
    .height_px(30.0);

    let has_selection =
        app.selected_pid.is_some() && matches!(app.page, Page::Processes | Page::Details);

    let run_label = if tight { "Run" } else { "Run new task" };
    let end_label = if very_tight { "End" } else { "End task" };

    let mut actions = vec![
        Node::button(
            Button::new(run_label)
                .with_icon(IconName::Plus)
                .on_click(Msg::OpenRunDialog),
        ),
        Node::button(
            Button::new(end_label)
                .with_icon(IconName::Xmark)
                .danger()
                .disabled(!has_selection)
                .on_click(Msg::SignalSelected(ProcessSignal::Terminate)),
        ),
    ];

    if content_width >= 760.0 {
        actions.push(Node::chip(
            Chip::new(app.speed.label())
                .with_icon(IconName::Clock)
                .on_click(Msg::CycleSpeed),
        ));
    }
    if content_width >= 520.0 {
        actions.push(Node::icon_button(
            IconButton::new(IconName::ArrowsRotate, "Refresh").on_click(Msg::RefreshNow),
        ));
    }

    let mut row_items = vec![title, Node::row(Row::new(vec![])).grow(1.0)];
    if matches!(
        app.page,
        Page::Processes | Page::Details | Page::Startup | Page::Services | Page::AppHistory
    ) {
        row_items.push(search);
    }
    row_items.extend(actions);

    Node::row(Row::new(row_items).with_gap(6.0).with_align(Align::Center))
        .padding(Insets::xy(12.0, 8.0))
        .height_px(48.0)
        .fill_width()
}

fn page_content(app: &Quartz, content_width: f32) -> Node<Msg> {
    match app.page {
        Page::Processes => processes_view(app, content_width),
        Page::Performance => performance_view(app, content_width),
        Page::AppHistory => app_history_view(app, content_width),
        Page::Startup => startup_view(app, content_width),
        Page::Details => details_view(app, content_width),
        Page::Services => services_view(app, content_width),
    }
}

fn status_footer(app: &Quartz, content_width: f32) -> Node<Msg> {
    let mem_pct = memory_percent_u32(app.telemetry.memory);
    let left = if let Some(msg) = &app.status_message {
        Node::label(
            Label::new(msg).with_color(ColorToken::Accent).with_style(
                TextStyle::caption()
                    .with_size(11.5)
                    .with_weight(FontWeight::Medium)
                    .with_ellipsis(true),
            ),
        )
        .grow(1.0)
    } else {
        let gpu_part = if !app.telemetry.gpus.is_empty() {
            format!("   GPU: {:.0}%", app.telemetry.total_gpu_percent)
        } else {
            String::new()
        };
        let power_part = app
            .telemetry
            .power
            .watts
            .map_or_else(String::new, |w| format!("   Power: {}", format_watts(w)));
        let summary = if content_width < 520.0 {
            format!(
                "Procs: {}  CPU: {:.0}%  Mem: {}%{gpu_part}{power_part}",
                app.telemetry.processes.len(),
                app.telemetry.cpu_percent,
                mem_pct
            )
        } else {
            format!(
                "Processes: {}   Threads: {}   CPU: {:.0}%   Memory: {}%   Disk: {}   Net: {}{gpu_part}{power_part}",
                app.telemetry.processes.len(),
                app.telemetry.total_threads,
                app.telemetry.cpu_percent,
                mem_pct,
                format_disk_rate(app.telemetry.total_disk_bps),
                format_net_rate(app.telemetry.total_net_bps),
            )
        };
        Node::label(
            Label::new(summary).secondary().with_style(
                TextStyle::caption()
                    .with_size(11.5)
                    .with_tabular(true)
                    .with_ellipsis(true),
            ),
        )
        .grow(1.0)
    };

    let mut row_items = vec![left];
    if content_width >= 640.0 && !app.telemetry.summary.kernel_version.is_empty() {
        row_items.push(Node::label(
            Label::new(format!("Kernel {}", app.telemetry.summary.kernel_version))
                .secondary()
                .with_style(TextStyle::caption().with_size(11.0)),
        ));
    }

    Node::column(Column::new(vec![
        Node::divider(Divider::horizontal()),
        Node::row(Row::new(row_items).with_gap(12.0).with_align(Align::Center))
            .padding(Insets::xy(14.0, 5.0))
            .height_px(28.0)
            .fill_width(),
    ]))
    .fill_width()
}

// ---------------------------------------------------------------------------
// 1. PROCESSES TAB
// ---------------------------------------------------------------------------

fn processes_view(app: &Quartz, content_width: f32) -> Node<Msg> {
    let mem = app.telemetry.memory;
    let mem_pct = if mem.total_kib > 0 {
        (mem.used_kib as f32 / mem.total_kib as f32) * 100.0
    } else {
        0.0
    };

    let mut cards = vec![
        summary_metric(
            "CPU",
            format!("{:.0}%", app.telemetry.cpu_percent),
            app.telemetry.summary.cpu_freq_mhz.map_or_else(
                || format!("{} cores", app.telemetry.summary.cpu_cores),
                |mhz| format!("{:.2} GHz", f64::from(mhz) / 1000.0),
            ),
            app.telemetry.cpu_percent / 100.0,
        ),
        summary_metric(
            "Memory",
            format!("{:.0}%", mem_pct),
            format_kib_pair(mem.used_kib, mem.total_kib),
            mem_pct / 100.0,
        ),
        summary_metric(
            "Disk",
            format_disk_rate(app.telemetry.total_disk_bps),
            format!("{} drives", app.telemetry.disks.len()),
            (app.telemetry.total_disk_bps as f32 / (100.0 * 1024.0 * 1024.0)).min(1.0),
        ),
        summary_metric(
            "Network",
            format_net_rate(app.telemetry.total_net_bps),
            format!("{} adapters", app.telemetry.nets.len()),
            (app.telemetry.total_net_bps as f32 / (12.5 * 1024.0 * 1024.0)).min(1.0),
        ),
    ];
    if let Some(gpu) = app.telemetry.gpus.first() {
        let sub = if let (Some(used), Some(total)) = (gpu.vram_used_bytes, gpu.vram_total_bytes) {
            format_kib_pair(used / 1024, total / 1024)
        } else if let Some(mhz) = gpu.freq_mhz {
            format!("{mhz} MHz")
        } else {
            gpu.driver.clone()
        };
        cards.push(summary_metric(
            "GPU",
            format!("{:.0}%", app.telemetry.total_gpu_percent),
            sub,
            app.telemetry.total_gpu_percent / 100.0,
        ));
    }
    let pwr = &app.telemetry.power;
    if pwr.watts.is_some() || pwr.battery_percent.is_some() {
        let headline = pwr.watts.map_or_else(
            || {
                pwr.battery_percent
                    .map_or_else(|| pwr.status.clone(), |p| format!("{p}%"))
            },
            format_watts,
        );
        let detail = match pwr.battery_percent {
            Some(pct) => format!("{} · {pct}%", pwr.status),
            None => pwr.status.clone(),
        };
        let frac = pwr.watts.map_or_else(
            || f32::from(pwr.battery_percent.unwrap_or(0)) / 100.0,
            |w| (w / pwr.peak_watts.max(45.0)).clamp(0.0, 1.0),
        );
        cards.push(summary_metric("Power", headline, detail, frac));
    }

    let summary_strip = Node::grid(Grid::auto_fill(138.0, cards).with_gap(8.0))
        .padding(Insets::new(10.0, 14.0, 8.0, 14.0))
        .fill_width();

    let header = table_header(
        app.sort_column,
        app.sort_ascending,
        content_width,
        TableMode::Processes,
    );

    let query = app.search_query();
    let mut groups: Vec<&ProcessGroup> = app
        .telemetry
        .groups
        .iter()
        .filter(|g| {
            query.is_empty()
                || contains_query(&g.name, &query)
                || g.members.iter().any(|m| {
                    m.pid.to_string().contains(&query) || contains_query(&m.cmdline, &query)
                })
        })
        .collect();
    crate::telemetry::sort_group_refs(&mut groups, app.sort_column, app.sort_ascending);

    let mut rows: Vec<Node<Msg>> = Vec::new();
    let push_group = |rows: &mut Vec<Node<Msg>>, g: &ProcessGroup| {
        let expanded = g.count > 1 && app.expanded_groups.contains(&g.name);
        rows.push(
            process_group_row(g, app.selected_pid, expanded, content_width)
                .key(format!("grp:{}", g.name)),
        );
        if expanded {
            let mut members: Vec<&ProcessRow> = g.members.iter().collect();
            crate::telemetry::sort_process_refs(&mut members, app.sort_column, app.sort_ascending);
            for member in members.into_iter().take(64) {
                rows.push(
                    subprocess_row(member, &g.name, app.selected_pid, content_width)
                        .key(format!("sub:{}:{}", g.name, member.pid)),
                );
            }
        }
    };
    for kind in ProcessKind::ALL {
        let count = groups.iter().filter(|g| g.kind == kind).count();
        if count == 0 {
            continue;
        }
        let banner = section_banner(&format!("{} ({count})", kind.label()));
        // The first section carries the button for the whole list.
        rows.push(if rows.is_empty() && !app.expanded_groups.is_empty() {
            Node::row(
                Row::new(vec![
                    banner.grow(1.0),
                    Node::button(
                        Button::new("Collapse all")
                            .ghost()
                            .on_click(Msg::CollapseAllGroups),
                    ),
                ])
                .with_align(Align::Center),
            )
            .fill_width()
        } else {
            banner
        });
        for g in groups.iter().filter(|g| g.kind == kind).take(150) {
            push_group(&mut rows, g);
        }
    }
    if rows.is_empty() {
        rows.push(empty_hint("No processes match the current filter."));
    }

    let action_strip = selected_process_bar(app, content_width);

    Node::column(Column::new(vec![
        summary_strip,
        header,
        Node::divider(Divider::horizontal()),
        Node::scroll(Scroll::vertical(
            Node::column(Column::new(rows).with_gap(2.0))
                .padding(Insets::xy(10.0, 6.0))
                .fill_width(),
        ))
        .grow(1.0)
        .fill_width(),
        action_strip,
    ]))
    .fill_width()
    .fill_height()
}

fn summary_metric(label: &str, headline: String, detail: String, fraction: f32) -> Node<Msg> {
    Node::panel_box(
        PanelBox::new(
            Node::column(
                Column::new(vec![
                    Node::row(
                        Row::new(vec![
                            Node::label(
                                Label::new(label)
                                    .secondary()
                                    .with_style(TextStyle::caption().with_size(11.5)),
                            )
                            .grow(1.0),
                            Node::label(
                                Label::new(headline).with_style(
                                    TextStyle::body()
                                        .with_size(13.0)
                                        .with_weight(FontWeight::Semibold)
                                        .with_tabular(true),
                                ),
                            ),
                        ])
                        .with_align(Align::Center),
                    )
                    .fill_width(),
                    usage_bar(fraction.clamp(0.0, 1.0)),
                    Node::label(
                        Label::new(detail).secondary().with_style(
                            TextStyle::caption()
                                .with_size(11.0)
                                .with_tabular(true)
                                .with_ellipsis(true),
                        ),
                    )
                    .fill_width(),
                ])
                .with_gap(4.0),
            )
            .padding(Insets::xy(10.0, 7.0)),
        )
        .with_glass(WidgetGlass::Panel)
        .with_radii(Radii::uniform(10.0)),
    )
    .fill_width()
}

fn section_banner(title: &str) -> Node<Msg> {
    Node::label(
        Label::new(title).secondary().with_style(
            TextStyle::caption()
                .with_size(11.5)
                .with_weight(FontWeight::Semibold),
        ),
    )
    .padding(Insets::new(8.0, 8.0, 4.0, 8.0))
    .fill_width()
}

/// Tables show a GPU memory column from this content width.
const GPU_COLUMN_WIDTH: f32 = 600.0;

/// A process's GPU memory, or a dash when it holds none.
fn format_gpu_kib(kib: u64) -> String {
    if kib == 0 {
        "–".into()
    } else {
        format_kib(kib)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TableMode {
    Processes,
    Details,
}

fn table_header(
    active: SortColumn,
    ascending: bool,
    content_width: f32,
    mode: TableMode,
) -> Node<Msg> {
    let details_mode = mode == TableMode::Details;
    let show_status = content_width >= 540.0;
    let show_disk = !details_mode && content_width >= 680.0;
    let show_power = !details_mode && content_width >= 760.0;
    let show_threads = content_width >= 620.0;
    let show_gpu = content_width >= GPU_COLUMN_WIDTH;

    let col = |label: &str, key: SortColumn, width: Option<f32>, align: TextAlign| {
        let text = if active == key {
            format!("{label} {}", if ascending { "▲" } else { "▼" })
        } else {
            label.to_owned()
        };
        let style = TextStyle::caption()
            .with_size(11.5)
            .with_weight(FontWeight::Semibold)
            .with_align(align);
        let node = Node::panel_box(
            PanelBox::new(
                Node::label(
                    Label::new(text)
                        .with_color(if active == key {
                            ColorToken::Accent
                        } else {
                            ColorToken::Text2
                        })
                        .with_style(style),
                )
                .fill_width(),
            )
            .pressable(PressStyle::Hover)
            .with_radii(Radii::uniform(6.0))
            .with_padding(Insets::xy(6.0, 4.0)),
        )
        .on_click(Msg::SortBy(key));
        match width {
            Some(w) => node.width_px(w),
            None => node.grow(1.0),
        }
    };

    let mut cols = vec![col("Name", SortColumn::Name, None, TextAlign::Start)];
    if details_mode {
        cols.push(col("PID", SortColumn::Pid, Some(68.0), TextAlign::End));
    }
    if show_status {
        cols.push(col(
            "Status",
            SortColumn::Status,
            Some(86.0),
            TextAlign::Start,
        ));
    }
    cols.push(col("CPU", SortColumn::Cpu, Some(68.0), TextAlign::End));
    cols.push(col(
        "Memory",
        SortColumn::Memory,
        Some(94.0),
        TextAlign::End,
    ));
    if show_gpu {
        cols.push(col(
            "GPU memory",
            SortColumn::GpuMemory,
            Some(94.0),
            TextAlign::End,
        ));
    }
    if show_disk {
        cols.push(col("Disk", SortColumn::Disk, Some(86.0), TextAlign::End));
    }
    if show_power {
        cols.push(col(
            "Power",
            SortColumn::Power,
            Some(78.0),
            TextAlign::Start,
        ));
    }
    if show_threads {
        cols.push(col(
            "Threads",
            SortColumn::Threads,
            Some(64.0),
            TextAlign::End,
        ));
    }

    Node::row(Row::new(cols).with_gap(6.0).with_align(Align::Center))
        .padding(Insets::xy(16.0, 4.0))
        .fill_width()
}

fn process_group_row(
    g: &ProcessGroup,
    selected_pid: Option<u32>,
    expanded: bool,
    content_width: f32,
) -> Node<Msg> {
    let show_status = content_width >= 540.0;
    let show_disk = content_width >= 680.0;
    let show_power = content_width >= 760.0;
    let show_threads = content_width >= 620.0;

    let selected = if expanded {
        selected_pid == Some(g.primary_pid)
    } else {
        selected_pid == Some(g.primary_pid) || g.members.iter().any(|m| Some(m.pid) == selected_pid)
    };
    let (fg, fg2) = selection_colors(selected);

    let chevron = if g.count > 1 {
        Node::panel_box(
            PanelBox::new(
                Node::label(
                    Label::new(if expanded { "▾" } else { "▸" })
                        .with_color(fg2)
                        .with_style(
                            TextStyle::body()
                                .with_size(13.0)
                                .with_align(TextAlign::Center),
                        ),
                )
                .fill_width(),
            )
            .pressable(PressStyle::Hover)
            .with_radii(Radii::uniform(6.0)),
        )
        .width_px(24.0)
        .height_px(26.0)
        .on_click(Msg::ToggleGroup(g.name.clone()))
    } else {
        Node::row(Row::new(vec![])).width_px(24.0)
    };

    let leading = if g.app_key == "crystal" {
        Node::logo(Logo::new(15.0)).width_px(20.0)
    } else {
        let (glyph, color) = app_glyph(&g.app_key);
        Node::icon(
            Icon::new(glyph)
                .with_size(14.0)
                .with_box_size(20.0)
                .with_color(if selected { fg } else { color }),
        )
    };

    let title = if g.count > 1 {
        format!("{} ({})", g.name, g.count)
    } else {
        g.name.clone()
    };

    let cpu_color = if selected {
        fg
    } else if g.cpu_percent >= 50.0 {
        ColorToken::Error
    } else if g.cpu_percent >= 15.0 {
        ColorToken::Warn
    } else {
        ColorToken::Text
    };
    let mem_color = if selected {
        fg
    } else if g.memory_kib >= 1_048_576 {
        ColorToken::Warn
    } else {
        ColorToken::Text
    };

    let mut cells = vec![
        chevron,
        leading,
        Node::label(
            Label::new(title)
                .with_color(fg)
                .with_style(TextStyle::body().with_size(13.0).with_ellipsis(true)),
        )
        .grow(1.0),
    ];

    if show_status {
        cells.push(
            Node::label(
                Label::new(g.state.label())
                    .with_color(status_color(g.state, selected))
                    .with_style(TextStyle::caption().with_size(12.0)),
            )
            .width_px(86.0),
        );
    }

    cells.push(tabular_cell(
        format!("{:.1}%", g.cpu_percent),
        cpu_color,
        68.0,
    ));
    cells.push(tabular_cell(format_kib(g.memory_kib), mem_color, 94.0));
    if content_width >= GPU_COLUMN_WIDTH {
        cells.push(tabular_cell(format_gpu_kib(g.gpu_kib), fg2, 94.0));
    }
    if show_disk {
        cells.push(tabular_cell(format_disk_rate(g.disk_bps), fg2, 86.0));
    }
    if show_power {
        let impact = PowerImpact::from_usage(g.cpu_percent, g.disk_bps);
        cells.push(
            Node::label(
                Label::new(impact.label())
                    .with_color(power_impact_color(impact, selected))
                    .with_style(TextStyle::caption().with_size(12.0)),
            )
            .width_px(78.0),
        );
    }
    if show_threads {
        cells.push(tabular_cell(g.threads.to_string(), fg2, 64.0));
    }

    let mut row = Node::panel_box(
        PanelBox::new(Node::row(
            Row::new(cells).with_gap(6.0).with_align(Align::Center),
        ))
        .pressable(if selected {
            PressStyle::Accent
        } else {
            PressStyle::Hover
        })
        .with_padding(Insets::xy(8.0, 5.0))
        .with_radii(Radii::uniform(8.0)),
    )
    .height_px(32.0)
    .fill_width()
    .on_click(Msg::SelectPid(g.primary_pid));
    if g.count > 1 {
        row = row.on_double_click(Msg::ToggleGroup(g.name.clone()));
    }
    row
}

fn subprocess_row(
    p: &ProcessRow,
    group_name: &str,
    selected_pid: Option<u32>,
    content_width: f32,
) -> Node<Msg> {
    let show_status = content_width >= 540.0;
    let show_disk = content_width >= 680.0;
    let show_power = content_width >= 760.0;
    let show_threads = content_width >= 620.0;

    let selected = selected_pid == Some(p.pid);
    let (fg, fg2) = selection_colors(selected);

    let title = subprocess_label(p, group_name);
    let mut cells = vec![
        Node::row(Row::new(vec![])).width_px(26.0),
        Node::label(
            Label::new("└")
                .with_color(fg2)
                .with_style(TextStyle::caption().with_size(11.5)),
        )
        .width_px(12.0),
        Node::label(
            Label::new(title)
                .with_color(fg)
                .with_style(TextStyle::caption().with_size(12.0).with_ellipsis(true)),
        )
        .grow(1.0),
    ];

    if show_status {
        cells.push(
            Node::label(
                Label::new(p.state.label())
                    .with_color(status_color(p.state, selected))
                    .with_style(TextStyle::caption().with_size(11.5)),
            )
            .width_px(86.0),
        );
    }

    cells.push(tabular_cell(format!("{:.1}%", p.cpu_percent), fg, 68.0));
    cells.push(tabular_cell(format_kib(p.memory_kib), fg, 94.0));
    if content_width >= GPU_COLUMN_WIDTH {
        cells.push(tabular_cell(format_gpu_kib(p.gpu_kib), fg2, 94.0));
    }
    if show_disk {
        cells.push(tabular_cell(format_disk_rate(p.disk_bps), fg2, 86.0));
    }
    if show_power {
        let impact = PowerImpact::from_usage(p.cpu_percent, p.disk_bps);
        cells.push(
            Node::label(
                Label::new(impact.label())
                    .with_color(power_impact_color(impact, selected))
                    .with_style(TextStyle::caption().with_size(11.5)),
            )
            .width_px(78.0),
        );
    }
    if show_threads {
        cells.push(tabular_cell(p.threads.to_string(), fg2, 64.0));
    }

    Node::panel_box(
        PanelBox::new(Node::row(
            Row::new(cells).with_gap(6.0).with_align(Align::Center),
        ))
        .pressable(if selected {
            PressStyle::Accent
        } else {
            PressStyle::Hover
        })
        .with_padding(Insets::xy(8.0, 3.0))
        .with_radii(Radii::uniform(6.0)),
    )
    .height_px(26.0)
    .fill_width()
    .on_click(Msg::SelectPid(p.pid))
}

fn selected_process_bar(app: &Quartz, content_width: f32) -> Node<Msg> {
    let Some(pid) = app.selected_pid else {
        return Node::column(Column::new(vec![]));
    };
    let Some(proc_row) = app.telemetry.processes.iter().find(|p| p.pid == pid) else {
        return Node::column(Column::new(vec![]));
    };
    let is_stopped = proc_row.state == ProcessState::Stopped;
    let mut items = vec![
        Node::label(
            Label::new(format!("{} (PID {})", proc_row.name, proc_row.pid)).with_style(
                TextStyle::body()
                    .with_size(12.5)
                    .with_weight(FontWeight::Semibold)
                    .with_tabular(true)
                    .with_ellipsis(true),
            ),
        )
        .grow(1.0),
        Node::button(
            Button::new(if is_stopped { "Resume" } else { "Suspend" }).on_click(
                Msg::SignalSelected(if is_stopped {
                    ProcessSignal::Continue
                } else {
                    ProcessSignal::Stop
                }),
            ),
        ),
        Node::button(
            Button::new("Force kill")
                .danger()
                .on_click(Msg::SignalSelected(ProcessSignal::Kill)),
        ),
    ];
    if content_width >= 540.0 {
        items.push(Node::button(
            Button::new("Details")
                .ghost()
                .on_click(Msg::GoToDetails(pid)),
        ));
    }
    if content_width >= 620.0 {
        items.push(Node::button(
            Button::new("Copy cmd")
                .ghost()
                .on_click(Msg::CopySelectedCmd),
        ));
    }

    Node::column(Column::new(vec![
        Node::divider(Divider::horizontal()),
        Node::row(Row::new(items).with_gap(8.0).with_align(Align::Center))
            .padding(Insets::xy(14.0, 6.0))
            .fill_width(),
    ]))
    .fill_width()
}

// ---------------------------------------------------------------------------
// 2. PERFORMANCE TAB
// ---------------------------------------------------------------------------

fn performance_view(app: &Quartz, content_width: f32) -> Node<Msg> {
    let mut rail_items = Vec::new();
    let t = &app.telemetry;

    let cpu_sub = t.summary.cpu_freq_mhz.map_or_else(
        || format!("{} cores", t.summary.cpu_cores),
        |mhz| format!("{:.2} GHz", f64::from(mhz) / 1000.0),
    );
    rail_items.push(perf_tile(
        "CPU",
        &format!("{:.0}%", t.cpu_percent),
        &cpu_sub,
        LineGraph::sparkline(t.cpu_history.to_vec(), HISTORY_LEN, ColorToken::Accent),
        app.perf_target == PerfTarget::Cpu,
        Msg::SelectPerf(PerfTarget::Cpu),
    ));

    let mem = t.memory;
    let mem_pct = memory_percent_u32(mem);
    rail_items.push(perf_tile(
        "Memory",
        &format!("{mem_pct}%"),
        &format_kib_pair(mem.used_kib, mem.total_kib),
        LineGraph::sparkline(t.memory_history.to_vec(), HISTORY_LEN, VIOLET_ICON),
        app.perf_target == PerfTarget::Memory,
        Msg::SelectPerf(PerfTarget::Memory),
    ));

    for (idx, disk) in t.disks.iter().enumerate() {
        rail_items.push(perf_tile(
            &format!("Disk {idx} ({})", disk.name),
            &format!("{:.0}%", disk.active_percent),
            &format!(
                "R {} · W {}",
                format_disk_rate(disk.read_bps),
                format_disk_rate(disk.write_bps)
            ),
            LineGraph::sparkline(disk.read_history.to_vec(), HISTORY_LEN, ColorToken::Ok)
                .with_secondary(disk.write_history.to_vec(), ColorToken::Warn),
            app.perf_target == PerfTarget::Disk(idx),
            Msg::SelectPerf(PerfTarget::Disk(idx)),
        ));
    }

    for (idx, net) in t.nets.iter().enumerate() {
        let kind = if net.is_ethernet { "Ethernet" } else { "Wi-Fi" };
        rail_items.push(perf_tile(
            &format!("{kind} ({})", net.name),
            if net.up { "Up" } else { "Down" },
            &format!(
                "S {} · R {}",
                format_net_rate(net.tx_bps),
                format_net_rate(net.rx_bps)
            ),
            LineGraph::sparkline(net.rx_history.to_vec(), HISTORY_LEN, TEAL_ICON)
                .with_secondary(net.tx_history.to_vec(), ColorToken::Accent),
            app.perf_target == PerfTarget::Net(idx),
            Msg::SelectPerf(PerfTarget::Net(idx)),
        ));
    }

    for (idx, gpu) in t.gpus.iter().enumerate() {
        let detail = if let Some(temp) = gpu.temp_c {
            format!("{temp}°C · {}", gpu.driver)
        } else if let Some(mhz) = gpu.freq_mhz {
            format!("{mhz} MHz · {}", gpu.driver)
        } else {
            gpu.driver.clone()
        };
        rail_items.push(perf_tile(
            &format!("GPU {idx}"),
            &format!("{:.0}%", gpu.utilization_percent),
            &detail,
            LineGraph::sparkline(gpu.util_history.to_vec(), HISTORY_LEN, TEAL_ICON),
            app.perf_target == PerfTarget::Gpu(idx),
            Msg::SelectPerf(PerfTarget::Gpu(idx)),
        ));
    }

    let pwr = &t.power;
    let pwr_headline = pwr.watts.map_or_else(|| "–".into(), format_watts);
    let pwr_sub = match pwr.battery_percent {
        Some(pct) => format!("{} · {pct}%", pwr.status),
        None => pwr.status.clone(),
    };
    rail_items.push(perf_tile(
        "Power",
        &pwr_headline,
        &pwr_sub,
        LineGraph::sparkline(pwr.history.to_vec(), HISTORY_LEN, ColorToken::Warn),
        app.perf_target == PerfTarget::Power,
        Msg::SelectPerf(PerfTarget::Power),
    ));

    let detail = match app.perf_target {
        PerfTarget::Cpu => perf_cpu_detail(app, content_width),
        PerfTarget::Memory => perf_memory_detail(app),
        PerfTarget::Disk(idx) => {
            if let Some(disk) = t.disks.get(idx) {
                perf_disk_detail(idx, disk)
            } else {
                perf_cpu_detail(app, content_width)
            }
        }
        PerfTarget::Net(idx) => {
            if let Some(net) = t.nets.get(idx) {
                perf_net_detail(net)
            } else {
                perf_cpu_detail(app, content_width)
            }
        }
        PerfTarget::Gpu(idx) => {
            if let Some(gpu) = t.gpus.get(idx) {
                perf_gpu_detail(idx, gpu)
            } else {
                perf_cpu_detail(app, content_width)
            }
        }
        PerfTarget::Power => perf_power_detail(&t.power),
    };

    if content_width < 660.0 {
        Node::scroll(Scroll::vertical(
            Node::column(
                Column::new(vec![
                    Node::grid(Grid::auto_fill(190.0, rail_items).with_gap(6.0)).fill_width(),
                    Node::divider(Divider::horizontal()),
                    detail,
                ])
                .with_gap(12.0),
            )
            .padding(Insets::all(12.0))
            .fill_width(),
        ))
        .fill_width()
        .fill_height()
    } else {
        let rail_w = if content_width >= 820.0 { 244.0 } else { 216.0 };
        Node::row(Row::new(vec![
            Node::scroll(Scroll::vertical(
                Node::column(Column::new(rail_items).with_gap(6.0))
                    .padding(Insets::all(10.0))
                    .fill_width(),
            ))
            .width_px(rail_w)
            .fill_height(),
            Node::divider(Divider::vertical()).fill_height(),
            Node::scroll(Scroll::vertical(
                detail.padding(Insets::all(16.0)).fill_width(),
            ))
            .grow(1.0)
            .fill_height(),
        ]))
        .fill_width()
        .fill_height()
    }
}

fn perf_tile(
    title: &str,
    headline: &str,
    subtitle: &str,
    graph: LineGraph,
    selected: bool,
    msg: Msg,
) -> Node<Msg> {
    let (fg, fg2) = selection_colors(selected);
    Node::panel_box(
        PanelBox::new(
            Node::row(
                Row::new(vec![
                    graph.node().width_px(54.0).height_px(36.0),
                    Node::column(
                        Column::new(vec![
                            Node::row(
                                Row::new(vec![
                                    Node::label(
                                        Label::new(title).with_color(fg).with_style(
                                            TextStyle::body()
                                                .with_size(12.5)
                                                .with_weight(FontWeight::Semibold)
                                                .with_ellipsis(true),
                                        ),
                                    )
                                    .grow(1.0),
                                    Node::label(
                                        Label::new(headline).with_color(fg).with_style(
                                            TextStyle::caption()
                                                .with_size(12.0)
                                                .with_weight(FontWeight::Semibold)
                                                .with_tabular(true),
                                        ),
                                    ),
                                ])
                                .with_gap(4.0)
                                .with_align(Align::Center),
                            )
                            .fill_width(),
                            Node::label(
                                Label::new(subtitle).with_color(fg2).with_style(
                                    TextStyle::caption()
                                        .with_size(11.0)
                                        .with_tabular(true)
                                        .with_ellipsis(true),
                                ),
                            )
                            .fill_width(),
                        ])
                        .with_gap(2.0),
                    )
                    .grow(1.0),
                ])
                .with_gap(8.0)
                .with_align(Align::Center),
            )
            .fill_width(),
        )
        .pressable(if selected {
            PressStyle::Accent
        } else {
            PressStyle::Hover
        })
        .with_padding(Insets::all(8.0))
        .with_radii(Radii::uniform(10.0)),
    )
    .fill_width()
    .on_click(msg)
}

fn perf_cpu_detail(app: &Quartz, content_width: f32) -> Node<Msg> {
    let t = &app.telemetry;
    let header = Node::row(
        Row::new(vec![
            Node::column(Column::new(vec![
                Node::label(
                    Label::new("CPU").with_style(
                        TextStyle::body()
                            .with_size(22.0)
                            .with_weight(FontWeight::Bold),
                    ),
                ),
                Node::label(
                    Label::new(&t.summary.cpu_model)
                        .secondary()
                        .with_style(TextStyle::body().with_size(12.5).with_ellipsis(true)),
                ),
            ]))
            .grow(1.0),
            Node::chip(
                Chip::new(if app.logical_processors {
                    "Overall"
                } else {
                    "Logical CPUs"
                })
                .with_icon(IconName::TableCellsLarge)
                .selected(app.logical_processors)
                .on_click(Msg::ToggleLogicalProcessors),
            ),
        ])
        .with_align(Align::Center)
        .with_gap(10.0),
    )
    .fill_width();

    let graph_section = if app.logical_processors && !t.core_histories.is_empty() {
        let cols = if content_width < 520.0 || t.core_histories.len() <= 4 {
            2
        } else {
            4
        };
        let cards: Vec<Node<Msg>> = t
            .core_histories
            .iter()
            .enumerate()
            .map(|(i, hist)| {
                let pct = t.core_percents.get(i).copied().unwrap_or(0.0);
                Node::column(
                    Column::new(vec![
                        Node::row(Row::new(vec![
                            Node::label(
                                Label::new(format!("CPU {i}"))
                                    .secondary()
                                    .with_style(TextStyle::caption().with_size(11.0)),
                            )
                            .grow(1.0),
                            Node::label(
                                Label::new(format!("{pct:.0}%")).with_style(
                                    TextStyle::caption()
                                        .with_size(11.0)
                                        .with_weight(FontWeight::Semibold)
                                        .with_tabular(true),
                                ),
                            ),
                        ]))
                        .fill_width(),
                        LineGraph::new(hist.to_vec(), HISTORY_LEN, ColorToken::Accent)
                            .with_height(64.0)
                            .node()
                            .fill_width(),
                    ])
                    .with_gap(3.0),
                )
            })
            .collect();
        Node::grid(Grid::fixed(cols, cards).with_gap(8.0)).fill_width()
    } else {
        Node::column(
            Column::new(vec![
                Node::row(Row::new(vec![
                    Node::label(
                        Label::new("% Utilization")
                            .secondary()
                            .with_style(TextStyle::caption().with_size(11.5)),
                    )
                    .grow(1.0),
                    Node::label(
                        Label::new("100%")
                            .secondary()
                            .with_style(TextStyle::caption().with_size(11.5).with_tabular(true)),
                    ),
                ]))
                .fill_width(),
                LineGraph::new(t.cpu_history.to_vec(), HISTORY_LEN, ColorToken::Accent)
                    .with_height(200.0)
                    .node()
                    .fill_width(),
                Node::row(Row::new(vec![
                    Node::label(
                        Label::new("60 seconds")
                            .secondary()
                            .with_style(TextStyle::caption().with_size(11.0)),
                    )
                    .grow(1.0),
                    Node::label(
                        Label::new("0")
                            .secondary()
                            .with_style(TextStyle::caption().with_size(11.0)),
                    ),
                ]))
                .fill_width(),
            ])
            .with_gap(4.0),
        )
        .fill_width()
    };

    let ghz = |mhz: u32| f64::from(mhz) / 1000.0;
    let speed_str = match (t.summary.cpu_freq_mhz, t.summary.cpu_max_freq_mhz) {
        (Some(cur), Some(max)) => format!("{:.2} / {:.2} GHz", ghz(cur), ghz(max)),
        (Some(cur), None) => format!("{:.2} GHz", ghz(cur)),
        (None, Some(max)) => format!("Max {:.2} GHz", ghz(max)),
        (None, None) => "–".into(),
    };
    let stats = stat_grid(vec![
        ("Utilization", format!("{:.1}%", t.cpu_percent)),
        ("Speed", speed_str),
        ("Processes", t.processes.len().to_string()),
        ("Threads", t.total_threads.to_string()),
        ("Logical processors", t.summary.cpu_cores.to_string()),
        ("Up time", format_uptime(t.summary.uptime_secs)),
        (
            "Load average",
            format!(
                "{:.2}, {:.2}, {:.2}",
                t.summary.load_avg[0], t.summary.load_avg[1], t.summary.load_avg[2]
            ),
        ),
        ("Context switches", format_count(t.summary.context_switches)),
    ]);

    Node::column(Column::new(vec![header, graph_section, stats]).with_gap(14.0)).fill_width()
}

fn perf_memory_detail(app: &Quartz) -> Node<Msg> {
    let mem = app.telemetry.memory;
    let pct = memory_percent_u32(mem);
    let header = Node::row(
        Row::new(vec![
            Node::label(
                Label::new("Memory").with_style(
                    TextStyle::body()
                        .with_size(22.0)
                        .with_weight(FontWeight::Bold),
                ),
            )
            .grow(1.0),
            Node::label(
                Label::new(format_kib(mem.total_kib)).with_style(
                    TextStyle::body()
                        .with_size(16.0)
                        .with_weight(FontWeight::Semibold)
                        .with_tabular(true),
                ),
            ),
        ])
        .with_align(Align::Center),
    )
    .fill_width();

    let graph = LineGraph::new(
        app.telemetry.memory_history.to_vec(),
        HISTORY_LEN,
        VIOLET_ICON,
    )
    .with_height(200.0)
    .node()
    .fill_width();

    // Stacked layout so the breakdown never clips even at narrow/odd widths.
    let composition =
        Node::panel_box(
            PanelBox::new(
                Node::column(
                    Column::new(vec![
                        Node::row(Row::new(vec![
                            Node::label(Label::new("Memory composition").with_style(
                                TextStyle::caption().with_weight(FontWeight::Semibold),
                            ))
                            .grow(1.0),
                            Node::label(Label::new(format!("{pct}% used")).secondary().with_style(
                                TextStyle::caption().with_size(11.5).with_tabular(true),
                            )),
                        ]))
                        .fill_width(),
                        usage_bar(if mem.total_kib > 0 {
                            mem.used_kib as f32 / mem.total_kib as f32
                        } else {
                            0.0
                        }),
                        Node::label(
                            Label::new(match app.telemetry.gpu_in_ram_kib {
                                Some(gpu) => format!(
                                    "In use {} · GPU {} · Cached {} · Available {}",
                                    format_kib(mem.used_kib),
                                    format_kib(gpu),
                                    format_kib(mem.cached_kib),
                                    format_kib(mem.available_kib)
                                ),
                                None => format!(
                                    "In use {} · Cached {} · Available {}",
                                    format_kib(mem.used_kib),
                                    format_kib(mem.cached_kib),
                                    format_kib(mem.available_kib)
                                ),
                            })
                            .secondary()
                            .with_style(
                                TextStyle::caption()
                                    .with_size(11.5)
                                    .with_tabular(true)
                                    .with_ellipsis(true),
                            ),
                        )
                        .fill_width(),
                    ])
                    .with_gap(6.0),
                )
                .padding(Insets::all(12.0)),
            )
            .with_glass(WidgetGlass::Panel)
            .with_radii(Radii::uniform(10.0)),
        )
        .fill_width();

    let mut stats = vec![
        ("In use", format!("{} ({pct}%)", format_kib(mem.used_kib))),
        ("Available", format_kib(mem.available_kib)),
        (
            "Committed",
            format_kib_pair(mem.committed_kib, mem.commit_limit_kib),
        ),
        ("Cached", format_kib(mem.cached_kib)),
        ("Buffers", format_kib(mem.buffers_kib)),
        (
            "Swap",
            if mem.swap_total_kib > 0 {
                format_kib_pair(mem.swap_used_kib, mem.swap_total_kib)
            } else {
                "Not configured".into()
            },
        ),
    ];
    // Integrated graphics keep GPU buffers in RAM: shown apart, not in use.
    if let Some(gpu) = app.telemetry.gpu_in_ram_kib {
        stats.insert(1, ("GPU buffers", format_kib(gpu)));
    }
    let stats = stat_grid(stats);

    Node::column(Column::new(vec![header, graph, composition, stats]).with_gap(14.0)).fill_width()
}

fn perf_disk_detail(idx: usize, disk: &DiskTelemetry) -> Node<Msg> {
    let header = Node::row(
        Row::new(vec![
            Node::label(
                Label::new(format!("Disk {idx} ({})", disk.name)).with_style(
                    TextStyle::body()
                        .with_size(22.0)
                        .with_weight(FontWeight::Bold)
                        .with_ellipsis(true),
                ),
            )
            .grow(1.0),
            Node::label(
                Label::new(format!("Active {:.0}%", disk.active_percent))
                    .secondary()
                    .with_style(TextStyle::body().with_tabular(true)),
            ),
        ])
        .with_align(Align::Center),
    )
    .fill_width();

    let graph = LineGraph::new(disk.read_history.to_vec(), HISTORY_LEN, ColorToken::Ok)
        .with_secondary(disk.write_history.to_vec(), ColorToken::Warn)
        .with_height(200.0)
        .node()
        .fill_width();

    let stats = stat_grid(vec![
        ("Active time", format!("{:.1}%", disk.active_percent)),
        ("Read speed", format_disk_rate(disk.read_bps)),
        ("Write speed", format_disk_rate(disk.write_bps)),
        ("Total read", format_bytes(disk.total_read)),
        ("Total written", format_bytes(disk.total_write)),
        ("Device", format!("/dev/{}", disk.name)),
    ]);

    Node::column(Column::new(vec![header, graph, stats]).with_gap(14.0)).fill_width()
}

fn perf_net_detail(net: &NetTelemetry) -> Node<Msg> {
    let kind = if net.is_ethernet { "Ethernet" } else { "Wi-Fi" };
    let header = Node::row(
        Row::new(vec![
            Node::label(
                Label::new(format!("{kind} — {}", net.name)).with_style(
                    TextStyle::body()
                        .with_size(22.0)
                        .with_weight(FontWeight::Bold)
                        .with_ellipsis(true),
                ),
            )
            .grow(1.0),
            Node::label(
                Label::new(if net.up { "Connected" } else { "Disconnected" }).with_color(
                    if net.up {
                        ColorToken::Ok
                    } else {
                        ColorToken::Text2
                    },
                ),
            ),
        ])
        .with_align(Align::Center),
    )
    .fill_width();

    let graph = LineGraph::new(net.rx_history.to_vec(), HISTORY_LEN, TEAL_ICON)
        .with_secondary(net.tx_history.to_vec(), ColorToken::Accent)
        .with_height(200.0)
        .node()
        .fill_width();

    let addrs = if net.addresses.is_empty() {
        "None".into()
    } else {
        net.addresses.join(", ")
    };

    let stats = stat_grid(vec![
        ("Receive", format_net_rate(net.rx_bps)),
        ("Send", format_net_rate(net.tx_bps)),
        ("Total received", format_bytes(net.total_rx)),
        ("Total sent", format_bytes(net.total_tx)),
        ("Adapter", net.name.clone()),
        ("IP addresses", addrs),
    ]);

    Node::column(Column::new(vec![header, graph, stats]).with_gap(14.0)).fill_width()
}

fn perf_gpu_detail(idx: usize, gpu: &GpuTelemetry) -> Node<Msg> {
    let header = Node::column(
        Column::new(vec![
            Node::row(
                Row::new(vec![
                    Node::label(
                        Label::new(format!("GPU {idx}")).with_style(
                            TextStyle::body()
                                .with_size(22.0)
                                .with_weight(FontWeight::Bold),
                        ),
                    )
                    .grow(1.0),
                    Node::label(
                        Label::new(format!("{:.0}%", gpu.utilization_percent)).with_style(
                            TextStyle::body()
                                .with_size(16.0)
                                .with_weight(FontWeight::Semibold)
                                .with_tabular(true),
                        ),
                    ),
                ])
                .with_align(Align::Center),
            )
            .fill_width(),
            Node::label(
                Label::new(&gpu.name)
                    .secondary()
                    .with_style(TextStyle::body().with_size(12.5).with_ellipsis(true)),
            )
            .fill_width(),
        ])
        .with_gap(2.0),
    )
    .fill_width();

    let util_graph = Node::column(
        Column::new(vec![
            Node::row(Row::new(vec![
                Node::label(
                    Label::new("3D / Compute Utilization")
                        .secondary()
                        .with_style(TextStyle::caption().with_size(11.5)),
                )
                .grow(1.0),
                Node::label(
                    Label::new("100%")
                        .secondary()
                        .with_style(TextStyle::caption().with_size(11.5).with_tabular(true)),
                ),
            ]))
            .fill_width(),
            LineGraph::new(gpu.util_history.to_vec(), HISTORY_LEN, TEAL_ICON)
                .with_height(185.0)
                .node()
                .fill_width(),
        ])
        .with_gap(4.0),
    )
    .fill_width();

    let mut sections = vec![header, util_graph];

    if let (Some(used), Some(total)) = (gpu.vram_used_bytes, gpu.vram_total_bytes)
        && total > 0
    {
        sections.push(
            Node::column(
                Column::new(vec![
                    Node::row(Row::new(vec![
                        Node::label(
                            Label::new("Dedicated GPU memory")
                                .secondary()
                                .with_style(TextStyle::caption().with_size(11.5)),
                        )
                        .grow(1.0),
                        Node::label(
                            Label::new(format_kib_pair(used / 1024, total / 1024))
                                .secondary()
                                .with_style(
                                    TextStyle::caption().with_size(11.5).with_tabular(true),
                                ),
                        ),
                    ]))
                    .fill_width(),
                    LineGraph::new(gpu.vram_history.to_vec(), HISTORY_LEN, VIOLET_ICON)
                        .with_height(96.0)
                        .node()
                        .fill_width(),
                ])
                .with_gap(4.0),
            )
            .fill_width(),
        );
    }

    let freq_str = match (gpu.freq_mhz, gpu.max_freq_mhz) {
        (Some(cur), Some(max)) => format!("{cur} / {max} MHz"),
        (Some(cur), None) => format!("{cur} MHz"),
        (None, Some(max)) => format!("Max {max} MHz"),
        (None, None) => "–".into(),
    };
    let vram_str = match (gpu.vram_used_bytes, gpu.vram_total_bytes) {
        (Some(used), Some(total)) => format_kib_pair(used / 1024, total / 1024),
        _ => "Integrated (shared)".into(),
    };
    let temp_str = gpu.temp_c.map_or_else(|| "–".into(), |c| format!("{c} °C"));

    let stats = stat_grid(vec![
        ("Utilization", format!("{:.1}%", gpu.utilization_percent)),
        ("Clock speed", freq_str),
        ("Dedicated VRAM", vram_str),
        (
            "Shared GPU memory",
            match gpu.shared_used_bytes {
                Some(used) => format!(
                    "{} / {}",
                    format_bytes(used),
                    format_bytes(gpu.shared_total_bytes)
                ),
                None => format_bytes(gpu.shared_total_bytes),
            },
        ),
        ("Temperature", temp_str),
        (
            "Driver",
            if gpu.driver.is_empty() {
                "Unknown".into()
            } else {
                gpu.driver.clone()
            },
        ),
        (
            "PCI bus",
            if gpu.pci_slot.is_empty() {
                "–".into()
            } else {
                gpu.pci_slot.clone()
            },
        ),
        ("DRM device", format!("/dev/dri/{}", gpu.card)),
    ]);
    sections.push(stats);

    Node::column(Column::new(sections).with_gap(14.0)).fill_width()
}

fn perf_power_detail(pwr: &PowerTelemetry) -> Node<Msg> {
    let headline = pwr.watts.map_or_else(|| pwr.status.clone(), format_watts);
    let subtitle = match pwr.battery_percent {
        Some(pct) => format!("{} · Battery {pct}%", pwr.status),
        None => pwr.status.clone(),
    };
    let header = Node::column(
        Column::new(vec![
            Node::row(
                Row::new(vec![
                    Node::label(
                        Label::new("Power & Energy").with_style(
                            TextStyle::body()
                                .with_size(22.0)
                                .with_weight(FontWeight::Bold),
                        ),
                    )
                    .grow(1.0),
                    Node::label(
                        Label::new(headline).with_style(
                            TextStyle::body()
                                .with_size(16.0)
                                .with_weight(FontWeight::Semibold)
                                .with_tabular(true),
                        ),
                    ),
                ])
                .with_align(Align::Center),
            )
            .fill_width(),
            Node::label(
                Label::new(subtitle)
                    .secondary()
                    .with_style(TextStyle::body().with_size(12.5)),
            )
            .fill_width(),
        ])
        .with_gap(2.0),
    )
    .fill_width();

    let scale_w = pwr.peak_watts.max(45.0);
    let graph = Node::column(
        Column::new(vec![
            Node::row(Row::new(vec![
                Node::label(
                    Label::new("Power draw (Watts)")
                        .secondary()
                        .with_style(TextStyle::caption().with_size(11.5)),
                )
                .grow(1.0),
                Node::label(
                    Label::new(format!("{scale_w:.0} W"))
                        .secondary()
                        .with_style(TextStyle::caption().with_size(11.5).with_tabular(true)),
                ),
            ]))
            .fill_width(),
            LineGraph::new(pwr.history.to_vec(), HISTORY_LEN, ColorToken::Warn)
                .with_height(190.0)
                .node()
                .fill_width(),
            Node::row(Row::new(vec![
                Node::label(
                    Label::new("60 seconds")
                        .secondary()
                        .with_style(TextStyle::caption().with_size(11.0)),
                )
                .grow(1.0),
                Node::label(
                    Label::new("0 W")
                        .secondary()
                        .with_style(TextStyle::caption().with_size(11.0)),
                ),
            ]))
            .fill_width(),
        ])
        .with_gap(4.0),
    )
    .fill_width();

    let mut sections = vec![header, graph];

    if let Some(pct) = pwr.battery_percent {
        let energy_caption = match (pwr.energy_now_mwh, pwr.energy_full_mwh) {
            (Some(now), Some(full)) => format!("{} of {} stored", format_wh(now), format_wh(full)),
            _ => format!("{pct}% charged"),
        };
        sections.push(
            Node::panel_box(
                PanelBox::new(
                    Node::column(
                        Column::new(vec![
                            Node::row(Row::new(vec![
                                Node::label(Label::new("Battery charge").with_style(
                                    TextStyle::caption().with_weight(FontWeight::Semibold),
                                ))
                                .grow(1.0),
                                Node::label(Label::new(format!("{pct}%")).secondary().with_style(
                                    TextStyle::caption().with_size(11.5).with_tabular(true),
                                )),
                            ]))
                            .fill_width(),
                            usage_bar(f32::from(pct) / 100.0),
                            Node::label(Label::new(energy_caption).secondary().with_style(
                                TextStyle::caption().with_size(11.5).with_tabular(true),
                            ))
                            .fill_width(),
                        ])
                        .with_gap(6.0),
                    )
                    .padding(Insets::all(12.0)),
                )
                .with_glass(WidgetGlass::Panel)
                .with_radii(Radii::uniform(10.0)),
            )
            .fill_width(),
        );
    }

    let est_str = pwr.est_minutes().map_or_else(
        || "–".into(),
        |mins| {
            let h = mins / 60;
            let m = mins % 60;
            if pwr.status == "Charging" {
                format!("{h}h {m:02}m to full")
            } else {
                format!("{h}h {m:02}m left")
            }
        },
    );
    let mut stat_items = vec![
        (
            "Current draw",
            pwr.watts.map_or_else(|| "–".into(), format_watts),
        ),
        (
            "Session peak",
            if pwr.peak_watts > 0.0 {
                format_watts(pwr.peak_watts)
            } else {
                "–".into()
            },
        ),
        (
            "Session average",
            if pwr.avg_watts > 0.0 {
                format_watts(pwr.avg_watts)
            } else {
                "–".into()
            },
        ),
        ("Power state", pwr.status.clone()),
        ("Time estimate", est_str),
        (
            "Voltage",
            pwr.voltage_mv.map_or_else(
                || "–".into(),
                |mv| format!("{:.2} V", f64::from(mv) / 1000.0),
            ),
        ),
        (
            "Battery health",
            pwr.health_percent()
                .map_or_else(|| "–".into(), |h| format!("{h}% of design")),
        ),
        (
            "Power source",
            if pwr.ac_online {
                "AC / Plugged in".into()
            } else {
                "Battery".into()
            },
        ),
    ];
    if let Some(rapl) = pwr.rapl_watts {
        stat_items.push(("CPU package (RAPL)", format_watts(rapl)));
    }
    sections.push(stat_grid(stat_items));

    Node::column(Column::new(sections).with_gap(14.0)).fill_width()
}

fn stat_grid(items: Vec<(&str, String)>) -> Node<Msg> {
    let cards: Vec<Node<Msg>> = items
        .into_iter()
        .map(|(k, v)| {
            Node::panel_box(
                PanelBox::new(
                    Node::column(
                        Column::new(vec![
                            Node::label(
                                Label::new(k)
                                    .secondary()
                                    .with_style(TextStyle::caption().with_size(11.5)),
                            ),
                            Node::label(
                                Label::new(v).with_style(
                                    TextStyle::body()
                                        .with_size(14.0)
                                        .with_weight(FontWeight::Semibold)
                                        .with_tabular(true)
                                        .with_ellipsis(true),
                                ),
                            ),
                        ])
                        .with_gap(3.0),
                    )
                    .padding(Insets::xy(12.0, 9.0)),
                )
                .with_glass(WidgetGlass::Panel)
                .with_radii(Radii::uniform(10.0)),
            )
        })
        .collect();
    Node::grid(Grid::auto_fill(160.0, cards).with_gap(8.0)).fill_width()
}

// ---------------------------------------------------------------------------
// 3. APP HISTORY TAB
// ---------------------------------------------------------------------------

fn app_history_view(app: &Quartz, content_width: f32) -> Node<Msg> {
    let show_io = content_width >= 580.0;
    let query = app.search_query();
    let mut items: Vec<&AppHistoryRow> = app
        .telemetry
        .app_history
        .values()
        .filter(|r| query.is_empty() || contains_query(&r.name, &query))
        .collect();
    items.sort_by(|a, b| {
        b.cpu_ticks
            .cmp(&a.cpu_ticks)
            .then_with(|| b.peak_memory_kib.cmp(&a.peak_memory_kib))
            .then_with(|| a.name.cmp(&b.name))
    });

    let top = Node::row(
        Row::new(vec![
            Node::label(
                Label::new("Resource usage accumulated during this Quartz session")
                    .secondary()
                    .with_style(TextStyle::caption().with_size(12.0).with_ellipsis(true)),
            )
            .grow(1.0),
            Node::button(
                Button::new("Clear history")
                    .ghost()
                    .with_icon(IconName::TrashCan)
                    .on_click(Msg::ClearAppHistory),
            ),
        ])
        .with_align(Align::Center)
        .with_gap(8.0),
    )
    .padding(Insets::xy(14.0, 8.0))
    .fill_width();

    let mut hcols = vec![
        header_label("Name", None, TextAlign::Start),
        header_label("CPU time", Some(86.0), TextAlign::End),
        header_label("Peak mem", Some(96.0), TextAlign::End),
    ];
    if show_io {
        hcols.push(header_label("Disk read", Some(90.0), TextAlign::End));
        hcols.push(header_label("Disk write", Some(90.0), TextAlign::End));
    }
    let header = Node::row(Row::new(hcols).with_gap(8.0))
        .padding(Insets::xy(16.0, 4.0))
        .fill_width();

    let rows: Vec<Node<Msg>> = if items.is_empty() {
        vec![empty_hint("No app history recorded yet.")]
    } else {
        items
            .into_iter()
            .take(120)
            .map(|row| {
                let (glyph, color) = app_glyph(&row.app_key);
                let mut cells = vec![
                    Node::icon(
                        Icon::new(glyph)
                            .with_size(14.0)
                            .with_box_size(20.0)
                            .with_color(color),
                    ),
                    Node::label(
                        Label::new(&row.name)
                            .with_style(TextStyle::body().with_size(13.0).with_ellipsis(true)),
                    )
                    .grow(1.0),
                    tabular_cell(format_cpu_ticks(row.cpu_ticks), ColorToken::Text, 86.0),
                    tabular_cell(format_kib(row.peak_memory_kib), ColorToken::Text2, 96.0),
                ];
                if show_io {
                    cells.push(tabular_cell(
                        format_bytes(row.disk_read_bytes),
                        ColorToken::Text2,
                        90.0,
                    ));
                    cells.push(tabular_cell(
                        format_bytes(row.disk_write_bytes),
                        ColorToken::Text2,
                        90.0,
                    ));
                }
                Node::row(Row::new(cells).with_gap(8.0).with_align(Align::Center))
                    .padding(Insets::xy(16.0, 6.0))
                    .fill_width()
            })
            .collect()
    };

    Node::column(Column::new(vec![
        top,
        header,
        Node::divider(Divider::horizontal()),
        Node::scroll(Scroll::vertical(
            Node::column(Column::new(rows).with_gap(2.0)).fill_width(),
        ))
        .grow(1.0)
        .fill_width(),
    ]))
    .fill_width()
    .fill_height()
}

// ---------------------------------------------------------------------------
// 4. STARTUP APPS TAB
// ---------------------------------------------------------------------------

fn startup_view(app: &Quartz, content_width: f32) -> Node<Msg> {
    let show_scope = content_width >= 500.0;
    let query = app.search_query();
    let rows: Vec<Node<Msg>> =
        app.telemetry
            .startup_apps
            .iter()
            .filter(|e| {
                query.is_empty()
                    || contains_query(&e.name, &query)
                    || contains_query(&e.command, &query)
            })
            .map(|entry| {
                let impact_color = match entry.impact {
                    "High" => ColorToken::Error,
                    "Medium" => ColorToken::Warn,
                    _ => ColorToken::Text2,
                };
                let mut cells = vec![
                    Node::column(
                        Column::new(vec![
                            Node::label(
                                Label::new(&entry.name).with_style(
                                    TextStyle::body()
                                        .with_size(13.0)
                                        .with_weight(FontWeight::Medium)
                                        .with_ellipsis(true),
                                ),
                            ),
                            Node::label(Label::new(&entry.command).secondary().with_style(
                                TextStyle::caption().with_size(11.0).with_ellipsis(true),
                            )),
                        ])
                        .with_gap(1.0),
                    )
                    .grow(1.0),
                ];
                if show_scope {
                    cells.push(
                        Node::label(
                            Label::new(entry.source)
                                .secondary()
                                .with_style(TextStyle::caption().with_size(12.0)),
                        )
                        .width_px(68.0),
                    );
                }
                cells.push(
                    Node::row(Row::new(vec![match &entry.status {
                        StartupStatus::Required => Node::label(
                            Label::new("Required")
                                .secondary()
                                .with_style(TextStyle::caption().with_size(12.0)),
                        ),
                        StartupStatus::Autostart { id, enabled } => {
                            switch(*enabled, Msg::SetStartup(id.clone(), !enabled)).semantics(
                                Semantics::role(Role::Toggle)
                                    .with_label(&entry.name)
                                    .with_checked(*enabled),
                            )
                        }
                    }]))
                    .width_px(72.0),
                );
                cells.push(
                    Node::label(
                        Label::new(entry.impact)
                            .with_color(impact_color)
                            .with_style(TextStyle::caption().with_size(12.0)),
                    )
                    .width_px(64.0),
                );
                Node::row(Row::new(cells).with_gap(8.0).with_align(Align::Center))
                    .padding(Insets::xy(14.0, 8.0))
                    .fill_width()
            })
            .collect();

    let mut hcols = vec![header_label("Name & Command", None, TextAlign::Start)];
    if show_scope {
        hcols.push(header_label("Scope", Some(68.0), TextAlign::Start));
    }
    hcols.push(header_label("Status", Some(72.0), TextAlign::Start));
    hcols.push(header_label("Impact", Some(64.0), TextAlign::Start));

    let header = Node::row(Row::new(hcols).with_gap(8.0))
        .padding(Insets::xy(20.0, 8.0))
        .fill_width();

    let content = if rows.is_empty() {
        vec![empty_hint("No startup applications found.")]
    } else {
        vec![group(rows)]
    };

    Node::column(Column::new(vec![
        header,
        Node::divider(Divider::horizontal()),
        Node::scroll(Scroll::vertical(
            Node::column(Column::new(content))
                .padding(Insets::all(12.0))
                .fill_width(),
        ))
        .grow(1.0)
        .fill_width(),
    ]))
    .fill_width()
    .fill_height()
}

// ---------------------------------------------------------------------------
// 5. DETAILS TAB
// ---------------------------------------------------------------------------

fn details_view(app: &Quartz, content_width: f32) -> Node<Msg> {
    let show_status = content_width >= 540.0;
    let show_threads = content_width >= 620.0;

    let query = app.search_query();
    let mut rows: Vec<&ProcessRow> = app
        .telemetry
        .processes
        .iter()
        .filter(|p| {
            query.is_empty()
                || contains_query(&p.name, &query)
                || p.pid.to_string().contains(&query)
                || contains_query(&p.cmdline, &query)
        })
        .collect();
    crate::telemetry::sort_process_refs(&mut rows, app.sort_column, app.sort_ascending);

    let header = table_header(
        app.sort_column,
        app.sort_ascending,
        content_width,
        TableMode::Details,
    );

    let list: Vec<Node<Msg>> = if rows.is_empty() {
        vec![empty_hint("No processes match the current filter.")]
    } else {
        rows.iter()
            .take(250)
            .map(|p| {
                let selected = app.selected_pid == Some(p.pid);
                let fg = if selected {
                    ColorToken::OnAccent
                } else {
                    ColorToken::Text
                };
                let fg2 = if selected {
                    ColorToken::OnAccent
                } else {
                    ColorToken::Text2
                };
                let mut cells = vec![
                    Node::label(
                        Label::new(&p.name)
                            .with_color(fg)
                            .with_style(TextStyle::body().with_size(12.5).with_ellipsis(true)),
                    )
                    .grow(1.0),
                    tabular_cell(p.pid.to_string(), fg2, 68.0),
                ];
                if show_status {
                    cells.push(
                        Node::label(
                            Label::new(p.state.label())
                                .with_color(status_color(p.state, selected))
                                .with_style(TextStyle::caption().with_size(12.0)),
                        )
                        .width_px(86.0),
                    );
                }
                cells.push(tabular_cell(format!("{:.1}%", p.cpu_percent), fg, 68.0));
                cells.push(tabular_cell(format_kib(p.memory_kib), fg, 94.0));
                if content_width >= GPU_COLUMN_WIDTH {
                    cells.push(tabular_cell(format_gpu_kib(p.gpu_kib), fg2, 94.0));
                }
                if show_threads {
                    cells.push(tabular_cell(p.threads.to_string(), fg2, 64.0));
                }

                Node::panel_box(
                    PanelBox::new(Node::row(
                        Row::new(cells).with_gap(6.0).with_align(Align::Center),
                    ))
                    .pressable(if selected {
                        PressStyle::Accent
                    } else {
                        PressStyle::Hover
                    })
                    .with_padding(Insets::xy(8.0, 4.0))
                    .with_radii(Radii::uniform(6.0)),
                )
                .height_px(28.0)
                .fill_width()
                .on_click(Msg::SelectPid(p.pid))
            })
            .collect()
    };

    Node::column(Column::new(vec![
        header,
        Node::divider(Divider::horizontal()),
        Node::scroll(Scroll::vertical(
            Node::column(Column::new(list).with_gap(1.0))
                .padding(Insets::xy(10.0, 4.0))
                .fill_width(),
        ))
        .grow(1.0)
        .fill_width(),
        selected_process_bar(app, content_width),
    ]))
    .fill_width()
    .fill_height()
}

// ---------------------------------------------------------------------------
// 6. SERVICES TAB
// ---------------------------------------------------------------------------

fn services_view(app: &Quartz, content_width: f32) -> Node<Msg> {
    let show_desc = content_width >= 540.0;
    let query = app.search_query();
    let mut hcols = vec![
        header_label(
            "Service",
            if show_desc { Some(200.0) } else { None },
            TextAlign::Start,
        ),
        header_label("Scope", Some(64.0), TextAlign::Start),
        header_label("Status", Some(96.0), TextAlign::Start),
    ];
    if show_desc {
        hcols.push(header_label("Description", None, TextAlign::Start));
    }
    let header = Node::row(Row::new(hcols).with_gap(8.0))
        .padding(Insets::xy(16.0, 6.0))
        .fill_width();

    let filtered: Vec<_> = app
        .telemetry
        .services
        .iter()
        .filter(|s| {
            query.is_empty()
                || contains_query(&s.name, &query)
                || contains_query(&s.description, &query)
        })
        .collect();

    let rows: Vec<Node<Msg>> =
        if filtered.is_empty() {
            vec![empty_hint(if app.telemetry.services_loaded {
                "No services match the current filter."
            } else {
                "Loading services…"
            })]
        } else {
            filtered
                .into_iter()
                .take(200)
                .map(|svc| {
                    let status_text = format!("{} ({})", svc.active, svc.sub);
                    let color = match svc.active.as_str() {
                        "active" => ColorToken::Ok,
                        "failed" => ColorToken::Error,
                        _ => ColorToken::Text2,
                    };
                    let name_node = Node::label(
                        Label::new(&svc.name).with_style(
                            TextStyle::body()
                                .with_size(12.5)
                                .with_weight(FontWeight::Medium)
                                .with_ellipsis(true),
                        ),
                    );
                    let mut cells = vec![
                        if show_desc {
                            name_node.width_px(200.0)
                        } else {
                            name_node.grow(1.0)
                        },
                        Node::label(
                            Label::new(svc.scope)
                                .secondary()
                                .with_style(TextStyle::caption().with_size(11.5)),
                        )
                        .width_px(64.0),
                        Node::label(
                            Label::new(status_text)
                                .with_color(color)
                                .with_style(TextStyle::caption().with_size(11.5)),
                        )
                        .width_px(96.0),
                    ];
                    if show_desc {
                        cells.push(
                            Node::label(Label::new(&svc.description).secondary().with_style(
                                TextStyle::caption().with_size(12.0).with_ellipsis(true),
                            ))
                            .grow(1.0),
                        );
                    }
                    Node::row(Row::new(cells).with_gap(8.0).with_align(Align::Center))
                        .padding(Insets::xy(16.0, 5.0))
                        .fill_width()
                })
                .collect()
        };

    Node::column(Column::new(vec![
        header,
        Node::divider(Divider::horizontal()),
        Node::scroll(Scroll::vertical(
            Node::column(Column::new(rows).with_gap(1.0)).fill_width(),
        ))
        .grow(1.0)
        .fill_width(),
    ]))
    .fill_width()
    .fill_height()
}

// ---------------------------------------------------------------------------
// RUN NEW TASK DIALOG
// ---------------------------------------------------------------------------

fn run_task_dialog(field: &TextField, error: Option<&str>, viewport_width: f32) -> Node<Msg> {
    let mut children = vec![
        Node::row(
            Row::new(vec![
                Node::icon(
                    Icon::new(IconName::Terminal)
                        .with_size(16.0)
                        .with_color(ColorToken::Accent),
                ),
                Node::label(
                    Label::new("Create new task").with_style(
                        TextStyle::body()
                            .with_size(16.0)
                            .with_weight(FontWeight::Semibold),
                    ),
                ),
            ])
            .with_gap(8.0)
            .with_align(Align::Center),
        ),
        Node::label(
            Label::new("Type the name of a program or command and Quartz will launch it.")
                .secondary()
                .with_style(TextStyle::caption().with_size(12.5)),
        ),
        Node::panel_box(
            PanelBox::new(run_editor_node(field).height_px(32.0))
                .with_background(ColorToken::Window)
                .with_border(ColorToken::Accent)
                .with_radii(Radii::uniform(8.0))
                .with_padding(Insets::xy(8.0, 2.0)),
        )
        .fill_width(),
    ];

    if let Some(err) = error {
        children.push(Node::label(
            Label::new(err)
                .with_color(ColorToken::Error)
                .with_style(TextStyle::caption().with_size(12.0)),
        ));
    }

    children.push(
        Node::row(
            Row::new(vec![
                Node::button(Button::new("Cancel").on_click(Msg::CloseRunDialog)),
                Node::button(Button::new("Run").primary().on_click(Msg::SubmitRunDialog)),
            ])
            .with_gap(8.0)
            .with_justify(Justify::End),
        )
        .fill_width(),
    );

    let dialog_w = (viewport_width - 32.0).clamp(280.0, 460.0);

    Node::column(
        Column::new(vec![
            Node::panel_box(
                PanelBox::new(
                    Node::column(Column::new(children).with_gap(12.0)).padding(Insets::all(20.0)),
                )
                .with_glass(WidgetGlass::Panel)
                .with_radii(Radii::uniform(14.0)),
            )
            .width_px(dialog_w),
        ])
        .with_align(Align::Center)
        .with_justify(Justify::Center),
    )
    .fill_width()
    .fill_height()
    .glass(WidgetGlass::Page)
}

// ---------------------------------------------------------------------------
// HELPERS
// ---------------------------------------------------------------------------

fn search_editor_node(field: &TextField) -> Node<Msg> {
    field.node(
        |p: Point| Msg::SearchPointer(EditorPointer::Press(p)),
        |p: Point| Msg::SearchPointer(EditorPointer::Drag(p)),
        Msg::SearchPointer(EditorPointer::Scroll(-3)),
        Msg::SearchPointer(EditorPointer::Scroll(3)),
    )
}

fn run_editor_node(field: &TextField) -> Node<Msg> {
    field.node(
        |p: Point| Msg::RunDialogPointer(EditorPointer::Press(p)),
        |p: Point| Msg::RunDialogPointer(EditorPointer::Drag(p)),
        Msg::RunDialogPointer(EditorPointer::Scroll(-3)),
        Msg::RunDialogPointer(EditorPointer::Scroll(3)),
    )
}

fn tabular_cell(text: String, color: ColorToken, width: f32) -> Node<Msg> {
    Node::label(
        Label::new(text).with_color(color).with_style(
            TextStyle::caption()
                .with_size(12.0)
                .with_tabular(true)
                .with_align(TextAlign::End),
        ),
    )
    .width_px(width)
}

fn memory_percent_u32(mem: crystal_sys::system::DetailedMemory) -> u32 {
    if mem.total_kib > 0 {
        (mem.used_kib as f64 * 100.0 / mem.total_kib as f64).round() as u32
    } else {
        0
    }
}

fn selection_colors(selected: bool) -> (ColorToken, ColorToken) {
    if selected {
        (ColorToken::OnAccent, ColorToken::OnAccent)
    } else {
        (ColorToken::Text, ColorToken::Text2)
    }
}

/// Case-insensitive substring match against an already-lowercased `query`,
/// avoiding per-row `String` allocations on the common ASCII path.
fn contains_query(haystack: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    if query.is_ascii() && haystack.is_ascii() {
        let needle = query.as_bytes();
        haystack
            .as_bytes()
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(needle))
    } else {
        haystack.to_lowercase().contains(query)
    }
}

fn header_label(text: &str, width: Option<f32>, align: TextAlign) -> Node<Msg> {
    let node = Node::label(
        Label::new(text).secondary().with_style(
            TextStyle::caption()
                .with_size(11.5)
                .with_weight(FontWeight::Semibold)
                .with_align(align),
        ),
    );
    match width {
        Some(w) => node.width_px(w),
        None => node.grow(1.0),
    }
}

fn empty_hint(text: &str) -> Node<Msg> {
    Node::label(
        Label::new(text)
            .secondary()
            .with_style(TextStyle::body().with_size(13.0)),
    )
    .padding(Insets::all(20.0))
}

fn status_color(state: ProcessState, selected: bool) -> ColorToken {
    if selected {
        return ColorToken::OnAccent;
    }
    match state {
        ProcessState::Running => ColorToken::Ok,
        ProcessState::Stopped | ProcessState::DiskSleep => ColorToken::Warn,
        ProcessState::Zombie => ColorToken::Error,
        _ => ColorToken::Text2,
    }
}

fn power_impact_color(impact: PowerImpact, selected: bool) -> ColorToken {
    if selected {
        return ColorToken::OnAccent;
    }
    match impact {
        PowerImpact::VeryHigh => ColorToken::Error,
        PowerImpact::High | PowerImpact::Moderate => ColorToken::Warn,
        PowerImpact::Low => ColorToken::Ok,
        PowerImpact::VeryLow => ColorToken::Text2,
    }
}

fn format_count(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.2}B", n as f64 / 1_000_000_000.0)
    } else if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}
