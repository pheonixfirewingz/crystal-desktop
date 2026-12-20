//! The usage applet (`plan/tray_widgets_design_spec.md`, "Usage"): CPU and
//! memory in the taskbar, and a panel listing the apps using the most.
//!
//! While the panel is closed, CPU and memory for the taskbar are sampled on the
//! minute and redrawn only when the shown text changes. That reads `/proc/stat`
//! and `/proc/meminfo`, and on machines with only integrated GPUs also the
//! user's GPU buffers (one `/proc` scan), which memory in use leaves out. While
//! the panel is open, everything including the per-app process list refreshes
//! every 2 seconds.

use crate::{Msg, SHADOW_BOTTOM, SHADOW_SIDE, SHADOW_TOP, Shell};
use crystal_sys::system::{CpuTimes, Memory, ProcessInfo, ProcessUsage};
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
    /// Tenths of a percent of the whole machine's CPU time since the last sample (`0..=1000`).
    pub cpu_tenths: u16,
    pub memory_kib: u64,
}

#[derive(Debug, Default)]
pub struct Usage {
    /// Tenths of a percent (`0..=1000`), or `None` until two samples exist.
    pub cpu_tenths: Option<u16>,
    pub memory: Option<Memory>,
    /// Integrated GPU buffers living in RAM, subtracted from RAM just as
    /// Quartz does so both show the same memory usage.
    gpu_in_ram_kib: u64,
    /// Cached once: whether all detected GPUs are integrated (no dedicated VRAM).
    integrated_gpu: Option<bool>,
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
        let before = (
            self.cpu_tenths,
            self.memory,
            self.gpu_in_ram_kib,
            self.apps.clone(),
        );
        if deterministic {
            self.fixture();
        } else {
            self.measure(apps);
        }
        before
            != (
                self.cpu_tenths,
                self.memory,
                self.gpu_in_ram_kib,
                self.apps.clone(),
            )
    }

    /// Lightweight sample for the taskbar tray text (CPU and memory only,
    /// without scanning `/proc` processes when there is no integrated GPU).
    /// Returns whether the formatted tray text changed.
    pub fn sample_tray(&mut self, deterministic: bool) -> bool {
        let before = (self.cpu_text(), self.memory_text());
        if deterministic {
            self.fixture();
        } else {
            let cpu = crystal_sys::system::cpu_times().ok();
            let freq_scale = crystal_sys::system::cpu_freq_scale().unwrap_or(1.0);
            self.cpu_tenths = cpu
                .zip(self.last_cpu)
                .and_then(|(now, then)| rounded_cpu_tenths(now, then, freq_scale));
            self.memory = crystal_sys::system::memory().ok();
            self.gpu_in_ram_kib = if self.is_integrated_gpu() {
                crystal_sys::system::gpu_memory_kib().unwrap_or(0)
            } else {
                0
            };
            self.last_cpu = cpu;
        }
        before != (self.cpu_text(), self.memory_text())
    }

    fn is_integrated_gpu(&mut self) -> bool {
        *self.integrated_gpu.get_or_insert_with(|| {
            crystal_sys::system::gpu_stats().ok().is_some_and(|gpus| {
                !gpus.is_empty() && gpus.iter().all(|gpu| gpu.vram_total_bytes.is_none())
            })
        })
    }

    fn used_memory_kib(&self, memory: Memory) -> u64 {
        memory.used_kib().saturating_sub(self.gpu_in_ram_kib)
    }

    fn measure(&mut self, apps: &[AppEntry]) {
        let cpu = crystal_sys::system::cpu_times().ok();
        let freq_scale = crystal_sys::system::cpu_freq_scale().unwrap_or(1.0);
        self.cpu_tenths = cpu
            .zip(self.last_cpu)
            .and_then(|(now, then)| rounded_cpu_tenths(now, then, freq_scale));
        self.memory = crystal_sys::system::memory().ok();
        let total_ticks = cpu
            .zip(self.last_proc_cpu)
            .map_or(0, |(now, then)| now.total.saturating_sub(then.total));
        let my_uid = crystal_sys::process::user_id();
        let integrated = self.is_integrated_gpu();
        if let Ok(detailed) = crystal_sys::system::detailed_processes() {
            self.gpu_in_ram_kib = if integrated {
                detailed.iter().map(|p| p.gpu_kib).sum()
            } else {
                0
            };
            let own = own_apps(&detailed, my_uid);
            self.apps = group_detailed(&own, &self.last_ticks, total_ticks, apps);
            self.last_ticks = own.iter().map(|p| (p.pid, p.cpu_ticks)).collect();
        } else {
            let processes = crystal_sys::system::processes().unwrap_or_default();
            self.gpu_in_ram_kib = if integrated {
                crystal_sys::system::gpu_memory_kib().unwrap_or(0)
            } else {
                0
            };
            self.apps = group(&processes, &self.last_ticks, total_ticks, apps);
            self.last_ticks = processes.iter().map(|p| (p.pid, p.cpu_ticks)).collect();
        }
        self.last_cpu = cpu;
        self.last_proc_cpu = cpu;
    }

    /// Fixed figures for goldens (`CRYSTAL_DETERMINISTIC`).
    fn fixture(&mut self) {
        self.cpu_tenths = Some(70);
        self.memory = Some(Memory {
            total_kib: 16 * 1024 * 1024,
            available_kib: 10_800_000,
        });
        self.gpu_in_ram_kib = 0;
        let app = |name: &str, key: &str, cpu_tenths, memory_mib: u64| AppUsage {
            name: name.into(),
            key: key.into(),
            cpu_tenths,
            memory_kib: memory_mib * 1024,
        };
        self.apps = vec![
            app("Firefox", "firefox", 40, 1240),
            app("Crystal", "crystal", 10, 52),
            app("Onyx", "crystal.onyx", 10, 12),
            app("Lattice", "crystal.lattice", 0, 14),
        ];
    }

    /// `7.0%`, or `–` before the second sample.
    pub fn cpu_text(&self) -> String {
        self.cpu_tenths
            .map_or_else(|| "–".into(), format_tenths_percent)
    }

    /// `5.2 GB` used.
    pub fn memory_text(&self) -> String {
        self.memory.map_or_else(
            || "–".into(),
            |memory| gigabytes(self.used_memory_kib(memory)),
        )
    }
}

/// Formats tenths of a percent (`0..=1000`) as `0.0%`–`100.0%`.
fn format_tenths_percent(tenths: u16) -> String {
    format!("{}.{}%", tenths / 10, tenths % 10)
}

/// Rounds frequency-scaled CPU utilization to the nearest tenth of a percent (`0.0%`–`100.0%`).
fn rounded_cpu_tenths(now: CpuTimes, earlier: CpuTimes, freq_scale: f32) -> Option<u16> {
    now.scaled_percent_f32_since(earlier, freq_scale)
        .map(|pct| (pct * 10.0).round().clamp(0.0, 1000.0) as u16)
}

/// The processes the panel counts: the user's own, without the daemons that
/// mount AppImages (the app they mount is listed instead).
fn own_apps(processes: &[ProcessInfo], uid: u32) -> Vec<&ProcessInfo> {
    processes
        .iter()
        .filter(|process| process.uid == uid && !process.appimage_mount)
        .collect()
}

struct AppAccum<'a> {
    key: String,
    ticks: u64,
    memory_kib: u64,
    members: Vec<(u32, &'a str)>,
}

/// Sums detailed user processes into apps, applying cgroup private memory
/// totals when all processes in a multi-process group share a non-slice cgroup
/// (matching Quartz's `apply_cgroup_totals`).
fn group_detailed(
    processes: &[&ProcessInfo],
    last_ticks: &HashMap<u32, u64>,
    total_ticks: u64,
    apps: &[AppEntry],
) -> Vec<AppUsage> {
    let mut by_name: HashMap<String, AppAccum<'_>> = HashMap::new();
    for process in processes {
        let (name, key) = app_name(&process.name, apps);
        let ticks = last_ticks
            .get(&process.pid)
            .map_or(0, |then| process.cpu_ticks.saturating_sub(*then));
        let entry = by_name.entry(name).or_insert_with(|| AppAccum {
            key,
            ticks: 0,
            memory_kib: 0,
            members: Vec::new(),
        });
        entry.ticks += ticks;
        entry.memory_kib += process.memory_kib;
        entry.members.push((process.pid, process.cgroup.as_str()));
    }
    let mut list: Vec<AppUsage> = by_name
        .into_iter()
        .map(|(name, mut acc)| {
            if acc.members.len() > 1
                && let Some(cgroup) = shared_cgroup(&acc.members)
                && let Ok(usage) = crystal_sys::system::cgroup_usage(cgroup)
            {
                let mut pids: Vec<u32> = acc.members.iter().map(|(pid, _)| *pid).collect();
                let mut listed = usage.pids;
                pids.sort_unstable();
                listed.sort_unstable();
                if pids == listed {
                    acc.memory_kib = usage.private_kib;
                }
            }
            AppUsage {
                name,
                key: acc.key,
                cpu_tenths: rounded_share_tenths(acc.ticks, total_ticks),
                memory_kib: acc.memory_kib,
            }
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

fn shared_cgroup<'a>(members: &[(u32, &'a str)]) -> Option<&'a str> {
    let mut common: Option<&'a str> = None;
    for &(_, cgroup) in members {
        common = Some(match common {
            None => cgroup,
            Some(prev) => common_cgroup(prev, cgroup),
        });
    }
    common.filter(|cg| !cg.is_empty() && *cg != "/" && !cg.ends_with(".slice"))
}

fn common_cgroup<'a>(a: &'a str, b: &str) -> &'a str {
    let mut end = 0;
    for ((index, x), y) in a.char_indices().zip(b.chars()) {
        if x != y {
            return &a[..end];
        }
        if x == '/' {
            end = index;
        }
    }
    if a.len() == b.len() || b.as_bytes().get(a.len()) == Some(&b'/') {
        a
    } else if a.as_bytes().get(b.len()) == Some(&b'/') {
        &a[..b.len()]
    } else {
        &a[..end]
    }
}

fn rounded_share_tenths(ticks: u64, total_ticks: u64) -> u16 {
    if total_ticks == 0 {
        return 0;
    }
    ((ticks.saturating_mul(1000) + total_ticks / 2) / total_ticks).min(1000) as u16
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
            cpu_tenths: rounded_share_tenths(ticks, total_ticks),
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
            caption(format_tenths_percent(app.cpu_tenths)).width_px(46.0),
            caption(size_text(app.memory_kib)).width_px(64.0),
        ])
        .with_gap(10.0)
        .with_align(Align::Center),
    )
    .fill_width()
}

pub fn view(shell: &Shell) -> Node<Msg> {
    let usage = &shell.usage;
    let cpu_detail = if usage.cpu_tenths.is_some() {
        "Average since the last update".to_owned()
    } else {
        "Measuring…".to_owned()
    };
    let memory = usage.memory.unwrap_or_default();
    let used_kib = usage.used_memory_kib(memory);
    let memory_fraction = if memory.total_kib == 0 {
        0.0
    } else {
        used_kib as f32 / memory.total_kib as f32
    };
    let mut children = vec![
        meter(
            IconName::Microchip,
            "CPU",
            usage.cpu_text(),
            f32::from(usage.cpu_tenths.unwrap_or(0)) / 1000.0,
            cpu_detail,
        ),
        meter(
            IconName::Memory,
            "Memory",
            usage.memory_text(),
            memory_fraction,
            format!(
                "{} of {} in use",
                gigabytes(used_kib),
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
        assert_eq!(list[0].cpu_tenths, 110);
        assert_eq!(list[0].memory_kib, 1_200_000);
        assert_eq!(list[1].name, "Crystal");
        assert_eq!(list[1].cpu_tenths, 20);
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

    #[test]
    fn appimage_mounts_and_other_users_are_not_listed() {
        let process = |pid, uid, name: &str, appimage_mount| ProcessInfo {
            pid,
            ppid: 1,
            uid,
            name: name.into(),
            cmdline: String::new(),
            state: crystal_sys::system::ProcessState::Sleeping,
            cpu_ticks: 0,
            memory_kib: 20_000,
            threads: 1,
            read_bytes: 0,
            write_bytes: 0,
            cgroup: String::new(),
            appimage_mount,
            gpu_kib: 0,
        };
        let processes = [
            process(1, 1000, "t3code", false),
            process(2, 1000, "T3-Code-x86_64.", true),
            process(3, 0, "systemd", false),
        ];
        let list = group_detailed(&own_apps(&processes, 1000), &HashMap::new(), 1000, &[]);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "T3 Code");
    }

    #[test]
    fn cpu_rounds_to_tenths_and_memory_subtracts_integrated_gpu_buffers() {
        let t0 = CpuTimes {
            busy: 100,
            total: 1000,
        };
        let t1 = CpuTimes {
            busy: 116,
            total: 2000,
        };
        // 1.6% at full clock rounds to 1.6% (16 tenths); at half clock to 0.8% (8 tenths).
        assert_eq!(rounded_cpu_tenths(t1, t0, 1.0), Some(16));
        assert_eq!(rounded_cpu_tenths(t1, t0, 0.5), Some(8));
        assert_eq!(format_tenths_percent(16), "1.6%");
        assert_eq!(format_tenths_percent(0), "0.0%");
        assert_eq!(rounded_share_tenths(16, 1000), 16);
        assert_eq!(rounded_share_tenths(6, 1000), 6);

        let mut usage = Usage {
            memory: Some(Memory {
                total_kib: 16 * 1_048_576,
                available_kib: 10 * 1_048_576,
            }),
            gpu_in_ram_kib: 1_048_576,
            ..Usage::default()
        };
        assert_eq!(usage.memory_text(), "5.0 GB");
        usage.gpu_in_ram_kib = 0;
        assert_eq!(usage.memory_text(), "6.0 GB");
    }
}
