//! The usage applet (`plan/tray_widgets_design_spec.md`, "Usage"): CPU and
//! memory in the taskbar, and a panel listing the apps using the most.
//!
//! Sampling refreshes CPU and memory for the taskbar every 2 seconds (reading
//! only `/proc/stat` and `/proc/meminfo` while the panel is closed, and
//! redrawing only when the shown text changes). While the panel is open, it
//! also refreshes the per-app process list every 2 seconds.

use crate::{Msg, SHADOW_BOTTOM, SHADOW_SIDE, SHADOW_TOP, Shell};
use crystal_sys::system::{CpuTimes, Memory, ProcessUsage};
use crystal_ui::apps::AppEntry;
use crystal_ui::geom::Insets;
use crystal_ui::icon::{IconName, app_glyph};
use crystal_ui::layout::{Align, Column, Row};
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::usage_bar;
use crystal_ui::widgets::{Icon, Label, Logo, popover, section_header};
use std::collections::HashMap;

/// Apps listed in the panel.
const TOP_APPS: usize = 6;

/// One app's share: processes with the same app name are summed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppUsage {
    pub name: String,
    /// Used to pick the glyph (`crystal.onyx`, or the process name).
    pub key: String,
    /// Percent of the whole machine's CPU time since the last sample.
    pub cpu_percent: u8,
    pub memory_kib: u64,
}

#[derive(Debug, Default)]
pub struct Usage {
    /// `None` until two samples exist.
    pub cpu_percent: Option<u8>,
    pub memory: Option<Memory>,
    pub apps: Vec<AppUsage>,
    last_cpu: Option<CpuTimes>,
    last_proc_cpu: Option<CpuTimes>,
    /// Per-process CPU ticks at the last full sample.
    last_ticks: HashMap<u32, u64>,
}

impl Usage {
    /// Samples system and per-process use. Returns whether anything shown
    /// changed.
    pub fn sample(&mut self, apps: &[AppEntry], deterministic: bool) -> bool {
        let before = (self.cpu_percent, self.memory, self.apps.clone());
        if deterministic {
            self.fixture();
        } else {
            self.measure(apps);
        }
        before != (self.cpu_percent, self.memory, self.apps.clone())
    }

    /// Lightweight sample for the taskbar tray text (CPU and memory only,
    /// without scanning `/proc` processes). Returns whether the formatted
    /// tray text changed.
    pub fn sample_tray(&mut self, deterministic: bool) -> bool {
        let before = (self.cpu_text(), self.memory_text());
        if deterministic {
            self.fixture();
        } else {
            let cpu = crystal_sys::system::cpu_times().ok();
            self.cpu_percent = cpu
                .zip(self.last_cpu)
                .and_then(|(now, then)| now.percent_since(then));
            self.memory = crystal_sys::system::memory().ok();
            self.last_cpu = cpu;
        }
        before != (self.cpu_text(), self.memory_text())
    }

    fn measure(&mut self, apps: &[AppEntry]) {
        let cpu = crystal_sys::system::cpu_times().ok();
        self.cpu_percent = cpu
            .zip(self.last_cpu)
            .and_then(|(now, then)| now.percent_since(then));
        self.memory = crystal_sys::system::memory().ok();
        let processes = crystal_sys::system::processes().unwrap_or_default();
        let total_ticks = cpu
            .zip(self.last_proc_cpu)
            .map_or(0, |(now, then)| now.total.saturating_sub(then.total));
        self.apps = group(&processes, &self.last_ticks, total_ticks, apps);
        self.last_ticks = processes.iter().map(|p| (p.pid, p.cpu_ticks)).collect();
        self.last_cpu = cpu;
        self.last_proc_cpu = cpu;
    }

    /// Fixed figures for goldens (`CRYSTAL_DETERMINISTIC`).
    fn fixture(&mut self) {
        self.cpu_percent = Some(7);
        self.memory = Some(Memory {
            total_kib: 16 * 1024 * 1024,
            available_kib: 10_800_000,
        });
        let app = |name: &str, key: &str, cpu_percent, memory_mib: u64| AppUsage {
            name: name.into(),
            key: key.into(),
            cpu_percent,
            memory_kib: memory_mib * 1024,
        };
        self.apps = vec![
            app("Firefox", "firefox", 4, 1240),
            app("Crystal", "crystal", 1, 52),
            app("Onyx", "crystal.onyx", 1, 12),
            app("Lattice", "crystal.lattice", 0, 14),
        ];
    }

    /// `7%`, or `–` before the second sample.
    pub fn cpu_text(&self) -> String {
        self.cpu_percent
            .map_or_else(|| "–".into(), |percent| format!("{percent}%"))
    }

    /// `5.2 GB` used.
    pub fn memory_text(&self) -> String {
        self.memory
            .map_or_else(|| "–".into(), |memory| gigabytes(memory.used_kib()))
    }
}

/// Sums processes into apps, ranked by memory. CPU is each app's share of
/// all CPU time over the `total_ticks` since the previous sample.
fn group(
    processes: &[ProcessUsage],
    last_ticks: &HashMap<u32, u64>,
    total_ticks: u64,
    apps: &[AppEntry],
) -> Vec<AppUsage> {
    let mut by_name: HashMap<String, (String, u64, u64)> = HashMap::new();
    for process in processes {
        let (name, key) = app_name(&process.name, apps);
        let ticks = last_ticks
            .get(&process.pid)
            .map_or(0, |then| process.cpu_ticks.saturating_sub(*then));
        let entry = by_name.entry(name).or_insert((key, 0, 0));
        entry.1 += ticks;
        entry.2 += process.memory_kib;
    }
    let mut list: Vec<AppUsage> = by_name
        .into_iter()
        .map(|(name, (key, ticks, memory_kib))| AppUsage {
            name,
            key,
            cpu_percent: (ticks * 100)
                .checked_div(total_ticks)
                .map_or(0, |p| p.min(100) as u8),
            memory_kib,
        })
        .collect();
    list.sort_by(|a, b| {
        b.memory_kib
            .cmp(&a.memory_kib)
            .then_with(|| a.name.cmp(&b.name))
    });
    list.truncate(TOP_APPS);
    list
}

/// The app a process belongs to: Crystal's compositor and shell are one
/// "Crystal"; a process whose name matches an app's command is that app;
/// anything else keeps its process name.
fn app_name(process: &str, apps: &[AppEntry]) -> (String, String) {
    if matches!(process, "crystal-comp" | "crystal-shell") {
        return ("Crystal".into(), "crystal".into());
    }
    if process.eq_ignore_ascii_case("t3code") {
        return ("T3 Code".into(), "t3code".into());
    }
    let matches = |app: &&AppEntry| {
        app.command.first().is_some_and(|command| {
            let base = command.rsplit('/').next().unwrap_or(command);
            // The kernel keeps 15 bytes of the name.
            !base.is_empty() && base.get(..base.len().min(15)) == Some(process)
        })
    };
    match apps.iter().find(matches) {
        Some(app) => (app.name.clone(), app.id.clone()),
        None => (process.to_owned(), process.to_owned()),
    }
}

/// `5.2 GB` (1 GB = 2^20 KiB, as other desktops show it).
fn gigabytes(kib: u64) -> String {
    let tenths = (kib * 10 + 524_288) / 1_048_576;
    if tenths >= 100 {
        format!("{} GB", tenths / 10)
    } else {
        format!("{}.{} GB", tenths / 10, tenths % 10)
    }
}

/// `840 MB` below one gigabyte, otherwise `1.2 GB`.
fn size_text(kib: u64) -> String {
    if kib < 1_048_576 {
        format!("{} MB", (kib + 512) / 1024)
    } else {
        gigabytes(kib)
    }
}

fn caption(text: String) -> Node<Msg> {
    Node::label(
        Label::new(text)
            .with_style(TextStyle::caption().with_size(12.0).with_tabular(true))
            .secondary(),
    )
}

fn meter(icon: IconName, title: &str, value: String, fraction: f32, detail: String) -> Node<Msg> {
    Node::column(
        Column::new(vec![
            Node::row(
                Row::new(vec![
                    Node::icon(
                        Icon::new(icon)
                            .with_size(14.0)
                            .with_box_size(16.0)
                            .with_color(ColorToken::Text2),
                    ),
                    Node::label(Label::new(title).with_style(TextStyle::label())).grow(1.0),
                    Node::label(
                        Label::new(value).with_style(
                            TextStyle::body()
                                .with_weight(FontWeight::Semibold)
                                .with_tabular(true),
                        ),
                    ),
                ])
                .with_gap(8.0)
                .with_align(Align::Center),
            )
            .fill_width(),
            usage_bar(fraction),
            caption(detail),
        ])
        .with_gap(6.0),
    )
    .fill_width()
}

fn app_row(app: &AppUsage) -> Node<Msg> {
    // The desktop itself shows the Crystal logo.
    let leading = if app.key == "crystal" {
        Node::logo(Logo::new(16.0)).width_px(18.0)
    } else {
        let (glyph, color) = app_glyph(&app.key);
        Node::icon(
            Icon::new(glyph)
                .with_size(14.0)
                .with_box_size(18.0)
                .with_color(color),
        )
    };
    Node::row(
        Row::new(vec![
            leading,
            Node::label(Label::new(&app.name).with_style(TextStyle::body().with_ellipsis(true)))
                .grow(1.0),
            caption(format!("{}%", app.cpu_percent)).width_px(40.0),
            caption(size_text(app.memory_kib)).width_px(64.0),
        ])
        .with_gap(10.0)
        .with_align(Align::Center),
    )
    .fill_width()
}

pub fn view(shell: &Shell) -> Node<Msg> {
    let usage = &shell.usage;
    let cpu_detail = if usage.cpu_percent.is_some() {
        "Average since the last update".to_owned()
    } else {
        "Measuring…".to_owned()
    };
    let memory = usage.memory.unwrap_or_default();
    let memory_fraction = if memory.total_kib == 0 {
        0.0
    } else {
        memory.used_kib() as f32 / memory.total_kib as f32
    };
    let mut children = vec![
        meter(
            IconName::Microchip,
            "CPU",
            usage.cpu_text(),
            f32::from(usage.cpu_percent.unwrap_or(0)) / 100.0,
            cpu_detail,
        ),
        meter(
            IconName::Memory,
            "Memory",
            usage.memory_text(),
            memory_fraction,
            format!(
                "{} of {} in use",
                gigabytes(memory.used_kib()),
                gigabytes(memory.total_kib)
            ),
        ),
        section_header("Apps", Some("CPU · Memory")),
    ];
    children.extend(usage.apps.iter().map(app_row));
    children.push(caption("Updates every 2 seconds".into()));
    let content = Node::column(Column::new(children).with_gap(12.0));
    Node::column(
        Column::new(vec![popover(content, 16.0).fill_width()]).with_padding(Insets::new(
            SHADOW_TOP as f32,
            SHADOW_SIDE as f32,
            SHADOW_BOTTOM as f32,
            SHADOW_SIDE as f32,
        )),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_processes_into_apps_by_memory() {
        let apps = vec![AppEntry {
            id: "crystal.onyx".into(),
            name: "Onyx".into(),
            kind: "Terminal".into(),
            command: vec!["/opt/crystal/crystal-onyx".into()],
            icon: None,
            terminal: false,
            working_dir: None,
        }];
        let process = |pid, name: &str, cpu_ticks, memory_kib| ProcessUsage {
            pid,
            name: name.into(),
            cpu_ticks,
            memory_kib,
        };
        let processes = [
            process(1, "crystal-comp", 500, 30_000),
            process(2, "crystal-shell", 100, 9_000),
            process(3, "crystal-onyx", 40, 12_000),
            process(4, "firefox", 900, 800_000),
            process(5, "firefox", 100, 400_000),
        ];
        let last = HashMap::from([(1, 480), (2, 100), (3, 40), (4, 800), (5, 90)]);
        let list = group(&processes, &last, 1000, &apps);
        assert_eq!(list[0].name, "firefox");
        assert_eq!(list[0].cpu_percent, 11);
        assert_eq!(list[0].memory_kib, 1_200_000);
        assert_eq!(list[1].name, "Crystal");
        assert_eq!(list[1].cpu_percent, 2);
        assert_eq!(list[2].name, "Onyx");
        assert_eq!(list[2].key, "crystal.onyx");
        assert_eq!(
            app_name("t3code", &apps),
            ("T3 Code".into(), "t3code".into())
        );
        assert_eq!(gigabytes(5_452_595), "5.2 GB");
        assert_eq!(gigabytes(16 * 1_048_576), "16 GB");
        assert_eq!(size_text(12_000), "12 MB");
    }
}
