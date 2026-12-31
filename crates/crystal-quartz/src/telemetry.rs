//! System telemetry sampler, history ring buffers, process grouping, and
//! autostart / systemd service discovery for Quartz (Crystal Task Manager).

use crystal_sys::route::Link;
use crystal_sys::system::common_cgroup;
use crystal_sys::system::{
    CpuTimes, DetailedMemory, DiskStat, GpuStat, NetStat, PowerStat, ProcessInfo, ProcessState,
    SystemSummary,
};
use crystal_ui::apps::AppEntry;
use crystal_ui::autostart::{self, AutostartEntry, AutostartSource};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Number of samples retained in every live Performance graph (60 seconds at Normal speed).
pub const HISTORY_LEN: usize = 60;

/// Maximum distinct apps retained in session App History (bounds long-running RAM).
const MAX_APP_HISTORY: usize = 512;

/// Controls which subsystems a telemetry tick samples so inactive tabs don't
/// waste CPU/energy scanning `/proc` unnecessarily.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleScope {
    /// Full sample: processes + system resources (Processes, Details, AppHistory).
    Full,
    /// Performance graphs only: CPU, per-core, Memory, Disk, Net, GPU, Power (no `/proc/<pid>` scan).
    PerformanceOnly,
    /// Lightweight footer/header sample: aggregate CPU, Memory, Power (Startup, Services).
    Lightweight,
}

/// Sampling cadence, matching Windows Task Manager's View -> Update speed menu.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpdateSpeed {
    High,
    #[default]
    Normal,
    Low,
    Paused,
}

impl UpdateSpeed {
    pub const fn interval(self) -> Option<Duration> {
        match self {
            Self::High => Some(Duration::from_millis(500)),
            Self::Normal => Some(Duration::from_secs(1)),
            Self::Low => Some(Duration::from_secs(2)),
            Self::Paused => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::High => "High (0.5s)",
            Self::Normal => "Normal (1s)",
            Self::Low => "Low (2s)",
            Self::Paused => "Paused",
        }
    }

    pub const fn next(self) -> Self {
        match self {
            Self::Normal => Self::Low,
            Self::Low => Self::Paused,
            Self::Paused => Self::High,
            Self::High => Self::Normal,
        }
    }
}

/// Bounded contiguous sample ring storing normalized `0.0..=1.0` graph points.
#[derive(Clone, Debug, Default)]
pub struct SampleHistory {
    values: Vec<f32>,
}

impl SampleHistory {
    pub fn push(&mut self, value: f32) {
        if self.values.len() >= HISTORY_LEN {
            self.values.remove(0);
        } else if self.values.capacity() == 0 {
            self.values.reserve_exact(HISTORY_LEN);
        }
        self.values.push(value.clamp(0.0, 1.0));
    }

    pub fn to_vec(&self) -> Vec<f32> {
        self.values.clone()
    }
}

/// The section of the Processes page a process is listed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessKind {
    App,
    Background,
    /// A part of the desktop itself, not an app that ships with it.
    Crystal,
}

impl ProcessKind {
    /// Every section in display order.
    pub const ALL: [Self; 3] = [Self::App, Self::Background, Self::Crystal];

    pub const fn label(self) -> &'static str {
        match self {
            Self::App => "Apps",
            Self::Background => "Background processes",
            Self::Crystal => "Crystal processes",
        }
    }

    const fn app_if(app: bool) -> Self {
        if app { Self::App } else { Self::Background }
    }
}

/// Computed per-process row with instantaneous CPU% and disk I/O rate.
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessRow {
    pub pid: u32,
    pub ppid: u32,
    pub uid: u32,
    pub name: String,
    pub display_name: String,
    pub app_key: String,
    pub cmdline: String,
    pub state: ProcessState,
    pub cpu_percent: f32,
    pub memory_kib: u64,
    /// GPU memory, its own metric (never part of `memory_kib`).
    pub gpu_kib: u64,
    /// When the process started; End task checks it so a reused pid is
    /// never signalled.
    pub start_ticks: u64,
    pub disk_bps: u64,
    pub threads: u32,
    pub kind: ProcessKind,
}

/// Processes grouped by application / process-tree root (Windows Task Manager Processes view).
#[derive(Clone, Debug, PartialEq)]
pub struct ProcessGroup {
    pub name: String,
    pub app_key: String,
    pub kind: ProcessKind,
    pub primary_pid: u32,
    pub state: ProcessState,
    pub cpu_percent: f32,
    pub memory_kib: u64,
    pub gpu_kib: u64,
    pub disk_bps: u64,
    pub threads: u32,
    pub count: usize,
    /// Shared with [`TelemetryState::processes`], not copied.
    pub members: Vec<Arc<ProcessRow>>,
}

/// Returns a clean, Windows Task Manager-style label for a subprocess inside an
/// expanded group (e.g. `GPU Process`, `Renderer`, `Network Service`, or its name).
pub fn subprocess_label(p: &ProcessRow, group_name: &str) -> String {
    let cmd = &p.cmdline;
    if let Some(kind) = cmd
        .split_whitespace()
        .find_map(|arg| arg.strip_prefix("--type="))
    {
        let role = match kind {
            "gpu-process" => "GPU Process",
            "renderer" => "Renderer",
            "zygote" => "Zygote",
            "utility" => {
                if cmd.contains("NetworkService") {
                    "Network Service"
                } else if cmd.contains("AudioService") {
                    "Audio Service"
                } else if cmd.contains("StorageService") {
                    "Storage Service"
                } else {
                    "Utility Process"
                }
            }
            other => other,
        };
        return format!("{role} (PID {})", p.pid);
    }
    if cmd.contains("acp-mcp-bridge") {
        return format!("MCP Bridge (PID {})", p.pid);
    }
    if cmd.contains("dist/bin.mjs") || cmd.contains("server/dist") {
        return format!("Server (PID {})", p.pid);
    }
    if is_appimage_mount(&cmd.to_lowercase()) {
        return format!("AppImage Mount (PID {})", p.pid);
    }
    if p.name.eq_ignore_ascii_case(group_name) {
        format!("Main Process (PID {})", p.pid)
    } else {
        format!("{} (PID {})", p.name, p.pid)
    }
}

/// Cumulative resource usage per application for the App history tab.
#[derive(Clone, Debug, PartialEq)]
pub struct AppHistoryRow {
    pub name: String,
    pub app_key: String,
    pub cpu_ticks: u64,
    pub peak_memory_kib: u64,
    pub disk_read_bytes: u64,
    pub disk_write_bytes: u64,
}

/// Whether a startup entry runs at sign-in, and whether that may change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartupStatus {
    /// Part of the session itself. It has no switch: without it the next
    /// sign-in has no desktop.
    Required,
    /// An XDG autostart file the user may turn on and off.
    Autostart { id: String, enabled: bool },
}

/// Discovered XDG autostart or session startup application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupEntry {
    pub name: String,
    pub command: String,
    pub status: StartupStatus,
    pub impact: &'static str,
    pub source: &'static str,
}

/// Discovered system or user service (systemd, OpenRC, runit, or s6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServiceEntry {
    pub name: String,
    pub active: String,
    pub sub: String,
    pub description: String,
    pub scope: &'static str,
}

/// One byte counter of a device (disk read or write, network receive or
/// send): its live rate, total, and graph history.
#[derive(Clone, Debug, Default)]
pub struct Flow {
    pub bps: u64,
    pub total: u64,
    pub history: SampleHistory,
}

impl Flow {
    /// Takes the counter's reading `now`, `before` it the last sample's
    /// (none for a device new this sample); the graph tops out at
    /// `ceiling` bytes per second. Returns the rate.
    fn sample(&mut self, now: u64, before: Option<u64>, elapsed_secs: f64, ceiling: f32) -> u64 {
        self.bps = before.map_or(0, |before| rate(now, before, elapsed_secs));
        self.total = now;
        self.history.push(graph_level(self.bps, ceiling));
        self.bps
    }
}

/// Disk graphs top out at 100 MB/s.
const DISK_GRAPH_CEILING: f32 = 100.0 * 1024.0 * 1024.0;
/// Network graphs top out at 12.5 MB/s (100 Mbps).
const NET_GRAPH_CEILING: f32 = 12.5 * 1024.0 * 1024.0;

/// Per-disk live throughput and history.
#[derive(Clone, Debug, Default)]
pub struct DiskTelemetry {
    pub name: String,
    pub active_percent: f32,
    pub read: Flow,
    pub write: Flow,
}

/// Per-network-interface live throughput and history.
#[derive(Clone, Debug, Default)]
pub struct NetTelemetry {
    pub name: String,
    pub is_ethernet: bool,
    pub up: bool,
    pub addresses: Vec<String>,
    /// Received.
    pub rx: Flow,
    /// Sent.
    pub tx: Flow,
}

/// Per-GPU live utilization, clocks, temperature, and memory telemetry.
#[derive(Clone, Debug, Default)]
pub struct GpuTelemetry {
    pub card: String,
    pub name: String,
    pub driver: String,
    pub pci_slot: String,
    pub utilization_percent: f32,
    pub freq_mhz: Option<u32>,
    pub max_freq_mhz: Option<u32>,
    pub vram_used_bytes: Option<u64>,
    pub vram_total_bytes: Option<u64>,
    pub shared_total_bytes: u64,
    /// GPU buffers in system RAM, on a GPU without dedicated VRAM.
    pub shared_used_bytes: Option<u64>,
    pub temp_c: Option<i32>,
    pub util_history: SampleHistory,
    pub vram_history: SampleHistory,
}

/// Live system power draw and battery energy telemetry.
#[derive(Clone, Debug, Default)]
pub struct PowerTelemetry {
    pub watts: Option<f32>,
    pub rapl_watts: Option<f32>,
    pub peak_watts: f32,
    pub avg_watts: f32,
    sample_count: u64,
    watts_sum: f64,
    pub battery_percent: Option<u8>,
    pub status: String,
    pub energy_now_mwh: Option<u32>,
    pub energy_full_mwh: Option<u32>,
    pub energy_design_mwh: Option<u32>,
    pub voltage_mv: Option<u32>,
    pub ac_online: bool,
    pub history: SampleHistory,
}

impl PowerTelemetry {
    /// Estimated minutes until empty (when discharging) or full (when charging).
    pub fn est_minutes(&self) -> Option<u32> {
        let watts = self.watts.filter(|&w| w > 0.5)?;
        let mw = watts * 1000.0;
        let now = self.energy_now_mwh?;
        if self.status == "Discharging" {
            Some(((now as f32 / mw) * 60.0).round() as u32)
        } else if self.status == "Charging" {
            let full = self.energy_full_mwh?;
            let rem = full.saturating_sub(now);
            Some(((rem as f32 / mw) * 60.0).round() as u32)
        } else {
            None
        }
    }

    pub fn health_percent(&self) -> Option<u8> {
        let full = self.energy_full_mwh?;
        let design = self.energy_design_mwh.filter(|&d| d > 0)?;
        Some(((u64::from(full) * 100) / u64::from(design)).min(100) as u8)
    }
}

/// Windows Task Manager-style per-process power usage tier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum PowerImpact {
    VeryLow,
    Low,
    Moderate,
    High,
    VeryHigh,
}

impl PowerImpact {
    pub fn from_usage(cpu_percent: f32, disk_bps: u64) -> Self {
        let disk_mb = disk_bps as f32 / (1024.0 * 1024.0);
        let score = cpu_percent + disk_mb * 1.5;
        if score >= 35.0 {
            Self::VeryHigh
        } else if score >= 15.0 {
            Self::High
        } else if score >= 5.0 {
            Self::Moderate
        } else if score >= 1.0 {
            Self::Low
        } else {
            Self::VeryLow
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::VeryLow => "Very low",
            Self::Low => "Low",
            Self::Moderate => "Moderate",
            Self::High => "High",
            Self::VeryHigh => "Very high",
        }
    }
}

/// Column sort key for Processes and Details tables.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortColumn {
    Name,
    Pid,
    Status,
    #[default]
    Cpu,
    Memory,
    GpuMemory,
    Disk,
    Power,
    Threads,
}

/// Complete live telemetry snapshot + history state.
pub struct TelemetryState {
    pub my_uid: u32,
    pub summary: SystemSummary,
    pub cpu_percent: f32,
    pub cpu_history: SampleHistory,
    pub core_percents: Vec<f32>,
    pub core_histories: Vec<SampleHistory>,
    /// RAM; on integrated graphics `used_kib` leaves out GPU buffers,
    /// which are reported apart in `gpu_in_ram_kib`.
    pub memory: DetailedMemory,
    pub memory_history: SampleHistory,
    /// GPU buffers held in system RAM (integrated GPUs only), last known.
    pub gpu_in_ram_kib: Option<u64>,
    pub processes: Vec<Arc<ProcessRow>>,
    pub groups: Vec<ProcessGroup>,
    pub total_threads: u32,
    pub total_disk_bps: u64,
    pub total_net_bps: u64,
    pub total_gpu_percent: f32,
    pub disks: Vec<DiskTelemetry>,
    pub nets: Vec<NetTelemetry>,
    pub gpus: Vec<GpuTelemetry>,
    pub power: PowerTelemetry,
    pub app_history: HashMap<String, AppHistoryRow>,
    pub startup_apps: Vec<StartupEntry>,
    pub services: Vec<ServiceEntry>,
    pub services_loaded: bool,
    /// Why the list is incomplete, if it is.
    pub services_note: Option<String>,
    last_sample_at: Option<Instant>,
    last_cpu: Option<CpuTimes>,
    last_cores: Vec<CpuTimes>,
    last_proc_ticks: HashMap<u32, (u64, u64, u64)>,
    last_disks: HashMap<String, DiskStat>,
    last_nets: HashMap<String, NetStat>,
    last_gpu_idle: HashMap<String, u64>,
    /// The last RAPL reading and when it was taken.
    last_rapl_uj: Option<(Instant, u64)>,
    /// When the power supply was last asked for its state.
    power_asked: Option<Instant>,
}

/// How often the battery is read. Its answer comes from the laptop's
/// controller, which can take 70 ms and changes its figures only every few
/// seconds.
const POWER_INTERVAL: Duration = Duration::from_secs(5);

impl TelemetryState {
    pub fn new() -> Self {
        Self {
            my_uid: crystal_sys::process::user_id(),
            summary: crystal_sys::system::system_summary().unwrap_or_default(),
            cpu_percent: 0.0,
            cpu_history: SampleHistory::default(),
            core_percents: Vec::new(),
            core_histories: Vec::new(),
            memory: DetailedMemory::default(),
            memory_history: SampleHistory::default(),
            gpu_in_ram_kib: None,
            processes: Vec::new(),
            groups: Vec::new(),
            total_threads: 0,
            total_disk_bps: 0,
            total_net_bps: 0,
            total_gpu_percent: 0.0,
            disks: Vec::new(),
            nets: Vec::new(),
            gpus: Vec::new(),
            power: PowerTelemetry::default(),
            app_history: HashMap::new(),
            startup_apps: discover_startup_apps(),
            services: Vec::new(),
            services_loaded: false,
            services_note: None,
            last_sample_at: None,
            last_cpu: None,
            last_cores: Vec::new(),
            last_proc_ticks: HashMap::new(),
            last_disks: HashMap::new(),
            last_nets: HashMap::new(),
            last_gpu_idle: HashMap::new(),
            last_rapl_uj: None,
            power_asked: None,
        }
    }

    /// Whether the power supply is due to be read ([`Self::set_power`]) with
    /// the sample at `now`, which is noted.
    pub fn ask_power(&mut self, now: Instant) -> bool {
        let due = self
            .power_asked
            .is_none_or(|asked| now.saturating_duration_since(asked) >= POWER_INTERVAL);
        if due {
            self.power_asked = Some(now);
        }
        due
    }

    /// Takes one bounded telemetry sample for `scope` and advances relevant
    /// rolling histories. Skipping `/proc/<pid>` when not on a process tab
    /// cuts per-tick syscalls and CPU wakeups dramatically.
    pub fn sample(&mut self, apps: &[AppEntry], now: Instant, scope: SampleScope) {
        let elapsed_secs = self
            .last_sample_at
            .map_or(1.0, |prev| {
                now.saturating_duration_since(prev).as_secs_f64()
            })
            .max(0.05);
        self.last_sample_at = Some(now);

        if scope != SampleScope::Lightweight
            && let Ok(summary) = crystal_sys::system::system_summary()
        {
            self.summary = summary;
        }

        // Aggregate CPU (frequency-scaled to match true compute capacity)
        let cpu_now = crystal_sys::system::cpu_times().ok();
        let freq_scale = crystal_sys::system::cpu_freq_scale().unwrap_or(1.0);
        let total_cpu_ticks = cpu_now.zip(self.last_cpu).map_or(0, |(now_c, prev_c)| {
            now_c.total.saturating_sub(prev_c.total)
        });
        if let Some(pct) = cpu_now
            .zip(self.last_cpu)
            .and_then(|(n, p)| n.scaled_percent_f32_since(p, freq_scale))
        {
            self.cpu_percent = pct;
            self.cpu_history.push(pct / 100.0);
        }
        self.last_cpu = cpu_now;

        // Per-core CPU (needed on Performance tab)
        if scope == SampleScope::PerformanceOnly
            && let Ok(cores_now) = crystal_sys::system::per_cpu_times()
        {
            let core_scales = crystal_sys::system::per_cpu_freq_scales().unwrap_or_default();
            if self.core_histories.len() != cores_now.len() {
                self.core_histories = vec![SampleHistory::default(); cores_now.len()];
                self.core_percents = vec![0.0; cores_now.len()];
            }
            for (i, core) in cores_now.iter().enumerate() {
                let scale = core_scales.get(i).copied().unwrap_or(1.0);
                if let Some(prev) = self.last_cores.get(i)
                    && let Some(pct) = core.scaled_percent_f32_since(*prev, scale)
                {
                    self.core_percents[i] = pct;
                    self.core_histories[i].push(pct / 100.0);
                }
            }
            self.last_cores = cores_now;
        }

        // Detailed Memory (its history is pushed below, once GPU buffers
        // are known and taken out).
        let memory = crystal_sys::system::detailed_memory().ok();
        if let Some(mem) = memory {
            // The GPU page sizes shared memory from the total.
            self.memory.total_kib = mem.total_kib;
        }

        // Processes (only when viewing Processes, Details, or AppHistory)
        if scope == SampleScope::Full
            && let Ok(raw_procs) = crystal_sys::system::detailed_processes()
        {
            self.update_processes(&raw_procs, total_cpu_ticks, elapsed_secs, apps);
        }

        // Disks, Network, GPUs (skipped in Lightweight mode)
        if scope != SampleScope::Lightweight {
            if let Ok(raw_disks) = crystal_sys::system::disk_stats() {
                self.update_disks(&raw_disks, elapsed_secs);
            }
            if let Ok(raw_nets) = crystal_sys::system::net_stats() {
                let links = crystal_sys::route::links().unwrap_or_default();
                self.update_nets(&raw_nets, &links, elapsed_secs);
            }
            if let Ok(raw_gpus) = crystal_sys::system::gpu_stats() {
                self.update_gpus(&raw_gpus, elapsed_secs);
            }
        }

        let watts = self.power.watts.unwrap_or(0.0);
        let level = watts / self.power.peak_watts.max(45.0);
        self.power.history.push(level);

        // RAM and GPU memory are separate metrics. An integrated GPU keeps
        // its buffers in RAM, where they count as used (shared memory):
        // they are taken out of RAM and shown as GPU memory instead.
        let integrated =
            !self.gpus.is_empty() && self.gpus.iter().all(|gpu| gpu.vram_total_bytes.is_none());
        let gpu_kib = match scope {
            SampleScope::Full => Some(self.processes.iter().map(|p| p.gpu_kib).sum()),
            SampleScope::PerformanceOnly => crystal_sys::system::gpu_memory_kib().ok(),
            SampleScope::Lightweight => self.gpu_in_ram_kib,
        };
        self.gpu_in_ram_kib = gpu_kib.filter(|_| integrated);
        for gpu in &mut self.gpus {
            gpu.shared_used_bytes = self
                .gpu_in_ram_kib
                .map(|kib| kib.saturating_mul(1024).min(gpu.shared_total_bytes));
        }
        if let Some(mut mem) = memory {
            mem.used_kib = mem
                .used_kib
                .saturating_sub(self.gpu_in_ram_kib.unwrap_or(0));
            self.memory = mem;
            let frac = if mem.total_kib > 0 {
                mem.used_kib as f32 / mem.total_kib as f32
            } else {
                0.0
            };
            self.memory_history.push(frac);
        }
    }

    fn update_processes(
        &mut self,
        raw: &[ProcessInfo],
        total_cpu_ticks: u64,
        elapsed_secs: f64,
        apps: &[AppEntry],
    ) {
        let mut rows = Vec::with_capacity(raw.len());
        let mut next_prev = HashMap::with_capacity(raw.len());
        let mut threads_sum = 0u32;

        for p in raw {
            threads_sum = threads_sum.saturating_add(p.threads);
            let (prev_ticks, prev_r, prev_w) = self
                .last_proc_ticks
                .get(&p.pid)
                .copied()
                .unwrap_or((p.cpu_ticks, p.read_bytes, p.write_bytes));
            let delta_ticks = p.cpu_ticks.saturating_sub(prev_ticks);
            let delta_r = p.read_bytes.saturating_sub(prev_r);
            let delta_w = p.write_bytes.saturating_sub(prev_w);
            next_prev.insert(p.pid, (p.cpu_ticks, p.read_bytes, p.write_bytes));

            let cpu_percent = if total_cpu_ticks > 0 {
                ((delta_ticks as f64 * 100.0) / total_cpu_ticks as f64).min(100.0) as f32
            } else {
                0.0
            };
            let disk_bps = ((delta_r.saturating_add(delta_w)) as f64 / elapsed_secs) as u64;
            // A program's place in the list depends only on its name and
            // command, which hardly ever change.
            let known = self
                .processes
                .binary_search_by_key(&p.pid, |row| row.pid)
                .ok()
                .map(|at| &self.processes[at])
                .filter(|row| {
                    row.start_ticks == p.start_ticks
                        && row.name == p.name
                        && row.cmdline == p.cmdline
                        && row.uid == p.uid
                });
            let (display_name, app_key, kind) = known.map_or_else(
                || classify_process(p, apps, self.my_uid),
                |row| (row.display_name.clone(), row.app_key.clone(), row.kind),
            );

            // Accumulate bounded App History
            if let Some(hist) = self.app_history.get_mut(&display_name) {
                hist.cpu_ticks = hist.cpu_ticks.saturating_add(delta_ticks);
                hist.peak_memory_kib = hist.peak_memory_kib.max(p.memory_kib);
                hist.disk_read_bytes = hist.disk_read_bytes.saturating_add(delta_r);
                hist.disk_write_bytes = hist.disk_write_bytes.saturating_add(delta_w);
            } else if self.app_history.len() < MAX_APP_HISTORY {
                self.app_history.insert(
                    display_name.clone(),
                    AppHistoryRow {
                        name: display_name.clone(),
                        app_key: app_key.clone(),
                        cpu_ticks: delta_ticks,
                        peak_memory_kib: p.memory_kib,
                        disk_read_bytes: delta_r,
                        disk_write_bytes: delta_w,
                    },
                );
            }

            rows.push(Arc::new(ProcessRow {
                pid: p.pid,
                ppid: p.ppid,
                uid: p.uid,
                name: p.name.clone(),
                display_name,
                app_key,
                cmdline: p.cmdline.clone(),
                state: p.state,
                cpu_percent,
                memory_kib: p.memory_kib,
                gpu_kib: p.gpu_kib,
                start_ticks: p.start_ticks,
                disk_bps,
                threads: p.threads,
                kind,
            }));
        }

        self.last_proc_ticks = next_prev;
        self.total_threads = threads_sum;
        self.groups = group_shared(&rows);
        let cgroups: HashMap<u32, &str> = raw.iter().map(|p| (p.pid, p.cgroup.as_str())).collect();
        apply_cgroup_totals(&mut self.groups, &cgroups, |cgroup| {
            crystal_sys::system::cgroup_usage(cgroup).ok()
        });
        self.processes = rows;
    }

    fn update_disks(&mut self, raw: &[DiskStat], elapsed_secs: f64) {
        let mut total_bps = 0u64;
        for stat in raw {
            let prev = self.last_disks.get(&stat.name);
            let entry = find_or_push_mut(
                &mut self.disks,
                |d| d.name == stat.name,
                || DiskTelemetry {
                    name: stat.name.clone(),
                    ..DiskTelemetry::default()
                },
            );
            let read = entry.read.sample(
                stat.read_bytes,
                prev.map(|p| p.read_bytes),
                elapsed_secs,
                DISK_GRAPH_CEILING,
            );
            let write = entry.write.sample(
                stat.write_bytes,
                prev.map(|p| p.write_bytes),
                elapsed_secs,
                DISK_GRAPH_CEILING,
            );
            total_bps = total_bps.saturating_add(read).saturating_add(write);
            entry.active_percent = prev.map_or(0.0, |prev| {
                let dio = stat.io_ms.saturating_sub(prev.io_ms);
                ((dio as f64 / (elapsed_secs * 1000.0)) * 100.0).clamp(0.0, 100.0) as f32
            });
        }
        self.last_disks = raw.iter().map(|d| (d.name.clone(), d.clone())).collect();
        self.total_disk_bps = total_bps;
    }

    fn update_nets(&mut self, raw: &[NetStat], links: &[Link], elapsed_secs: f64) {
        let mut total_bps = 0u64;
        for stat in raw {
            let prev = self.last_nets.get(&stat.name);
            let link = links.iter().find(|l| l.name == stat.name);
            let entry = find_or_push_mut(
                &mut self.nets,
                |n| n.name == stat.name,
                || NetTelemetry {
                    name: stat.name.clone(),
                    ..NetTelemetry::default()
                },
            );
            entry.is_ethernet = link.map_or(
                stat.name.starts_with("en") || stat.name.starts_with("eth"),
                |l| l.ethernet,
            );
            entry.up = link.is_none_or(|l| l.up);
            entry.addresses = link
                .map(|l| l.addresses.iter().map(ToString::to_string).collect())
                .unwrap_or_default();
            let rx = entry.rx.sample(
                stat.rx_bytes,
                prev.map(|p| p.rx_bytes),
                elapsed_secs,
                NET_GRAPH_CEILING,
            );
            let tx = entry.tx.sample(
                stat.tx_bytes,
                prev.map(|p| p.tx_bytes),
                elapsed_secs,
                NET_GRAPH_CEILING,
            );
            total_bps = total_bps.saturating_add(rx).saturating_add(tx);
        }
        self.last_nets = raw.iter().map(|n| (n.name.clone(), n.clone())).collect();
        self.total_net_bps = total_bps;
    }

    fn update_gpus(&mut self, raw: &[GpuStat], elapsed_secs: f64) {
        let elapsed_ms = (elapsed_secs * 1000.0).max(1.0);
        let shared_total_bytes = self.memory.total_kib.saturating_mul(512);
        let mut peak_util = 0.0f32;

        for stat in raw {
            let util = if let Some(busy) = stat.busy_percent {
                f32::from(busy)
            } else if let Some(idle_ms) = stat.idle_residency_ms {
                if let Some(&prev_idle) = self.last_gpu_idle.get(&stat.card) {
                    let delta_idle = idle_ms.saturating_sub(prev_idle) as f64;
                    ((1.0 - (delta_idle / elapsed_ms).clamp(0.0, 1.0)) * 100.0) as f32
                } else {
                    0.0
                }
            } else if let (Some(cur), Some(max)) = (stat.freq_mhz, stat.max_freq_mhz)
                && max > 0
            {
                (cur as f32 / max as f32 * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };

            if let Some(idle_ms) = stat.idle_residency_ms {
                self.last_gpu_idle.insert(stat.card.clone(), idle_ms);
            }
            peak_util = peak_util.max(util);

            let entry = find_or_push_mut(
                &mut self.gpus,
                |g| g.card == stat.card,
                || GpuTelemetry {
                    card: stat.card.clone(),
                    ..GpuTelemetry::default()
                },
            );
            entry.name.clone_from(&stat.name);
            entry.driver.clone_from(&stat.driver);
            entry.pci_slot.clone_from(&stat.pci_slot);
            entry.utilization_percent = util;
            entry.freq_mhz = stat.freq_mhz;
            entry.max_freq_mhz = stat.max_freq_mhz;
            entry.vram_used_bytes = stat.vram_used_bytes;
            entry.vram_total_bytes = stat.vram_total_bytes;
            entry.shared_total_bytes = shared_total_bytes;
            entry.temp_c = stat.temp_c;
            entry.util_history.push(util / 100.0);
            if let (Some(used), Some(total)) = (stat.vram_used_bytes, stat.vram_total_bytes)
                && total > 0
            {
                entry
                    .vram_history
                    .push((used as f32 / total as f32).clamp(0.0, 1.0));
            }
        }
        self.total_gpu_percent = peak_util;
    }

    /// Takes the state of the power supply read at `now`.
    pub fn set_power(&mut self, stat: &PowerStat, now: Instant) {
        let rapl_watts = stat.rapl_package_uj.and_then(|uj| {
            let (then, prev) = self.last_rapl_uj?;
            let delta = uj.checked_sub(prev)?;
            let elapsed_secs = now.saturating_duration_since(then).as_secs_f64().max(0.05);
            Some((delta as f64 / 1_000_000.0 / elapsed_secs) as f32)
        });
        if let Some(uj) = stat.rapl_package_uj {
            self.last_rapl_uj = Some((now, uj));
        }
        let watts = stat.power_mw.map(|mw| mw as f32 / 1000.0).or(rapl_watts);
        if let Some(w) = watts {
            self.power.peak_watts = self.power.peak_watts.max(w);
            self.power.sample_count = self.power.sample_count.saturating_add(1);
            self.power.watts_sum += f64::from(w);
            self.power.avg_watts = (self.power.watts_sum / self.power.sample_count as f64) as f32;
        }
        self.power.watts = watts;
        self.power.rapl_watts = rapl_watts;
        self.power.battery_percent = stat.battery_percent;
        self.power.status.clone_from(&stat.status);
        self.power.energy_now_mwh = stat.energy_now_mwh;
        self.power.energy_full_mwh = stat.energy_full_mwh;
        self.power.energy_design_mwh = stat.energy_design_mwh;
        self.power.voltage_mv = stat.voltage_mv;
        self.power.ac_online = stat.ac_online;
    }

    pub fn clear_app_history(&mut self) {
        self.app_history.clear();
    }

    /// Re-reads the autostart files on demand (never polled on a timer).
    pub fn refresh_startup_apps(&mut self) {
        self.startup_apps = discover_startup_apps();
    }

    /// Takes services loaded by [`load_services`].
    pub fn set_services(&mut self, list: ServiceList) {
        self.services = list.entries;
        self.services_note = list.note;
        self.services_loaded = true;
    }
}

/// Services per scope (user, system) listed at most.
pub const MAX_SERVICES_PER_SCOPE: usize = 200;
/// How long one `systemctl list-units` may take.
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(5);
/// Most `systemctl` output read.
const MAX_SYSTEMCTL_OUTPUT: usize = 4 << 20;

/// The services `systemctl` lists, and a note when some were left out or
/// could not be read.
#[derive(Debug, Default)]
pub struct ServiceList {
    pub entries: Vec<ServiceEntry>,
    pub note: Option<String>,
}

/// Lists services for the active init system (systemd when `/run/systemd/system`
/// exists, otherwise OpenRC `rc-status`, runit `/var/service` or
/// `/run/runit/service`, or s6 `/run/service`). Blocks: run on a `Task`, never
/// on the UI thread.
pub fn load_services() -> ServiceList {
    if Path::new("/run/systemd/system").is_dir() {
        return load_systemd_services();
    }
    if let Some(list) = load_openrc_services() {
        return list;
    }
    if let Some(list) = load_supervised_services(&["/var/service", "/run/runit/service"], "runit") {
        return list;
    }
    if let Some(list) = load_supervised_services(&["/run/service"], "s6") {
        return list;
    }
    ServiceList {
        entries: Vec::new(),
        note: Some("No supported service manager detected (systemd, OpenRC, runit, or s6).".into()),
    }
}

fn load_systemd_services() -> ServiceList {
    let mut list = ServiceList::default();
    let mut notes = Vec::new();
    for (scope, user) in [("User", true), ("System", false)] {
        let mut args = vec![
            "list-units",
            "--type=service",
            "--all",
            "--no-pager",
            "--no-legend",
            "--plain",
        ];
        if user {
            args.insert(0, "--user");
        }
        let Some(output) = output_within("systemctl", &args, SYSTEMCTL_TIMEOUT) else {
            notes.push(format!("{scope} services could not be read."));
            continue;
        };
        let text = String::from_utf8_lossy(&output);
        let mut count = 0usize;
        for entry in text
            .lines()
            .filter_map(|line| parse_systemctl_line(line, scope))
        {
            count += 1;
            if count <= MAX_SERVICES_PER_SCOPE {
                list.entries.push(entry);
            }
        }
        if count > MAX_SERVICES_PER_SCOPE {
            notes.push(format!(
                "Showing {MAX_SERVICES_PER_SCOPE} of {count} {} services.",
                scope.to_lowercase()
            ));
        }
    }
    list.entries.sort_by(|a, b| a.name.cmp(&b.name));
    list.note = (!notes.is_empty()).then(|| notes.join(" "));
    list
}

fn load_openrc_services() -> Option<ServiceList> {
    let output = output_within("rc-status", &["--all", "--nocolor"], SYSTEMCTL_TIMEOUT)?;
    let text = String::from_utf8_lossy(&output);
    let mut entries = parse_openrc_status(&text);
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let truncated = entries.len() > MAX_SERVICES_PER_SCOPE;
    let total = entries.len();
    entries.truncate(MAX_SERVICES_PER_SCOPE);
    Some(ServiceList {
        entries,
        note: truncated
            .then(|| format!("Showing {MAX_SERVICES_PER_SCOPE} of {total} OpenRC services.")),
    })
}

fn parse_openrc_status(text: &str) -> Vec<ServiceEntry> {
    let mut out = Vec::new();
    let mut runlevel = String::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Runlevel:") {
            runlevel = rest.trim().to_owned();
            continue;
        }
        if let Some(bracket) = trimmed.rfind('[')
            && trimmed.ends_with(']')
        {
            let name = trimmed[..bracket].trim();
            let status = trimmed[bracket + 1..trimmed.len() - 1].trim();
            if name.is_empty() || name.contains(' ') {
                continue;
            }
            let active = match status {
                "started" => "active",
                "stopped" => "inactive",
                "crashed" => "failed",
                other => other,
            };
            let description = if runlevel.is_empty() {
                "OpenRC service".to_owned()
            } else {
                format!("OpenRC ({runlevel})")
            };
            out.push(ServiceEntry {
                name: name.to_owned(),
                active: active.to_owned(),
                sub: status.to_owned(),
                description,
                scope: "System",
            });
        }
    }
    out
}

fn load_supervised_services(dirs: &[&str], manager: &str) -> Option<ServiceList> {
    let dir = dirs.iter().map(Path::new).find(|p| p.is_dir())?;
    let mut entries = read_supervised_dir(dir, manager);
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let total = entries.len();
    let truncated = total > MAX_SERVICES_PER_SCOPE;
    entries.truncate(MAX_SERVICES_PER_SCOPE);
    Some(ServiceList {
        entries,
        note: truncated
            .then(|| format!("Showing {MAX_SERVICES_PER_SCOPE} of {total} {manager} services.")),
    })
}

fn read_supervised_dir(dir: &Path, manager: &str) -> Vec<ServiceEntry> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in read_dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        let stat_text = fs::read_to_string(path.join("supervise/stat"))
            .ok()
            .map(|s| s.trim().to_owned());
        let (active, sub) = match stat_text.as_deref() {
            Some("run") => ("active".to_owned(), "running".to_owned()),
            Some("down") => ("inactive".to_owned(), "stopped".to_owned()),
            Some(other) if !other.is_empty() => ("active".to_owned(), other.to_owned()),
            _ => ("unknown".to_owned(), "supervised".to_owned()),
        };
        out.push(ServiceEntry {
            name,
            active,
            sub,
            description: format!("{manager} service"),
            scope: "System",
        });
    }
    out
}

/// Runs `program` and returns its standard output if it succeeds within
/// `limit`; a program still running then is killed and reaped.
fn output_within(program: &str, args: &[&str], limit: Duration) -> Option<Vec<u8>> {
    use crystal_sys::fd::AsFd;
    use crystal_sys::poll::{self, PollFd};
    use std::io::Read;
    use std::process::Stdio;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = crystal_sys::process::spawn(&mut command).ok()?;
    let mut stdout = child.stdout.take()?;
    let deadline = Instant::now() + limit;
    let mut output = Vec::new();
    let mut buffer = [0u8; 8192];
    let finished = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break false;
        }
        let mut fds = [PollFd::readable(stdout.as_fd())];
        match poll::wait(&mut fds, Some(left)) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break false,
        }
        match stdout.read(&mut buffer) {
            Ok(0) => break true,
            Ok(read) if output.len() + read <= MAX_SYSTEMCTL_OUTPUT => {
                output.extend_from_slice(&buffer[..read]);
            }
            Ok(_) => break false,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break false,
        }
    };
    drop(stdout);
    if !finished {
        let _ = child.kill();
    }
    let status = child.wait().ok()?;
    (finished && status.success()).then_some(output)
}

/// Whether a lower-cased command line is an AppImage's background FUSE mount
/// daemon (`arg0` ends in `.appimage` and has not `exec`ed into `/.mount_`).
/// Bytes per second between two readings of a byte counter.
fn rate(now: u64, before: u64, elapsed_secs: f64) -> u64 {
    (now.saturating_sub(before) as f64 / elapsed_secs) as u64
}

/// `bps` as a graph level, full at `ceiling` bytes per second.
fn graph_level(bps: u64, ceiling: f32) -> f32 {
    (bps as f32 / ceiling).clamp(0.0, 1.0)
}

fn is_appimage_mount(lower_cmd: &str) -> bool {
    !lower_cmd.contains("/.mount_")
        && lower_cmd
            .split_whitespace()
            .next()
            .is_some_and(|arg0| arg0.ends_with(".appimage"))
}

/// The name of the desktop component `p` is, if it is one. Crystal's apps
/// (Lattice windows, Onyx, Refract, ...) are not components. The kernel cuts
/// process names to 15 bytes.
fn crystal_component(p: &ProcessInfo) -> Option<&'static str> {
    Some(match p.name.as_str() {
        "crystal-comp" => "Crystal Compositor",
        "crystal-shell" => "Crystal Shell",
        "crystal-session" => "Crystal Session",
        "crystal-greeter" => "Crystal Greeter",
        "crystal-admin" => "Crystal Admin Helper",
        "crystal-capture" => "Crystal Capture",
        "crystal-reader" => "Crystal Screen Reader",
        "crystal-agent" => "Crystal AI Connection",
        "crystal-ime" => "Crystal Input Method",
        // The desktop icons; a Lattice without the flag is a file window.
        "crystal-lattice" if p.cmdline.split_whitespace().any(|arg| arg == "--desktop") => {
            "Crystal Desktop Icons"
        }
        // Started by the compositor for X11 apps.
        "xwayland-satell" => "Xwayland",
        _ => return None,
    })
}

fn classify_process(
    p: &ProcessInfo,
    apps: &[AppEntry],
    my_uid: u32,
) -> (String, String, ProcessKind) {
    if let Some(name) = crystal_component(p) {
        return (name.into(), "crystal".into(), ProcessKind::Crystal);
    }
    if p.name == "crystal-quartz" {
        return ("Quartz".into(), "crystal.quartz".into(), ProcessKind::App);
    }
    let lower_name = p.name.to_lowercase();
    let lower_cmd = p.cmdline.to_lowercase();
    let appimage_mount = is_appimage_mount(&lower_cmd);
    if lower_name.starts_with("t3code")
        || lower_name.starts_with("t3-code")
        || lower_cmd.contains("t3-code")
        || lower_cmd.contains("/t3code")
    {
        return (
            "T3 Code".into(),
            "t3code".into(),
            ProcessKind::app_if(!appimage_mount),
        );
    }
    let matched = apps.iter().find(|app| {
        app.command.first().is_some_and(|cmd| {
            let base = cmd.rsplit('/').next().unwrap_or(cmd);
            !base.is_empty() && base.get(..base.len().min(15)) == Some(p.name.as_str())
        })
    });
    if let Some(app) = matched {
        return (
            app.name.clone(),
            app.id.clone(),
            ProcessKind::app_if(!appimage_mount),
        );
    }
    let is_user_gui = p.uid == my_uid
        && !appimage_mount
        && (lower_cmd.contains("firefox")
            || lower_cmd.contains("chrom")
            || lower_cmd.contains("electron")
            || lower_cmd.contains("ozone-platform")
            || lower_cmd.contains("/.mount_")
            || lower_cmd.contains("code")
            || lower_cmd.contains("alacritty")
            || lower_cmd.contains("kitty")
            || lower_name.starts_with("crystal-"));
    (
        p.name.clone(),
        p.name.clone(),
        ProcessKind::app_if(is_user_gui),
    )
}

/// Session/init boundaries that launch user applications and should NOT absorb
/// those applications as subprocesses in the Processes tree.
fn is_session_boundary(p: &ProcessRow) -> bool {
    p.pid <= 1
        || matches!(
            p.name.as_str(),
            "systemd"
                | "init"
                | "crystal-comp"
                | "crystal-shell"
                | "crystal-lattice"
                | "crystal-greeter"
                | "crystal-session"
                | "dbus-daemon"
                | "dbus-broker"
                | "sshd"
                | "login"
                | "gdm-wayland-ses"
                | "sddm-helper"
                | "greetd"
        )
}

/// Gives a group that is exactly one control group (a systemd service such
/// as `systemd-udevd` with its forked workers) that group's private memory.
/// Per-process figures of processes Crystal may not inspect count memory a
/// fork still shares with its parent once per process, which overstates
/// such groups many times over. The control group is the members' nearest
/// common one; slices, which gather many units, are never used.
fn apply_cgroup_totals(
    groups: &mut [ProcessGroup],
    cgroups: &HashMap<u32, &str>,
    usage: impl Fn(&str) -> Option<crystal_sys::system::CgroupUsage>,
) {
    for group in groups.iter_mut().filter(|group| group.count > 1) {
        let mut common: Option<&str> = None;
        for row in &group.members {
            let Some(&cgroup) = cgroups.get(&row.pid) else {
                common = None;
                break;
            };
            common = Some(match common {
                None => cgroup,
                Some(common) => common_cgroup(common, cgroup),
            });
        }
        let Some(cgroup) = common
            .filter(|cgroup| !cgroup.is_empty() && *cgroup != "/" && !cgroup.ends_with(".slice"))
        else {
            continue;
        };
        let Some(usage) = usage(cgroup) else {
            continue;
        };
        let mut pids: Vec<u32> = group.members.iter().map(|row| row.pid).collect();
        let mut listed = usage.pids;
        pids.sort_unstable();
        listed.sort_unstable();
        if pids == listed {
            group.memory_kib = usage.private_kib;
        }
    }
}

/// Groups processes into compacted application/process trees by walking `ppid`
/// up to the nearest non-session root ancestor, then merging same-named groups
/// (e.g. T3 Code + its Electron renderer/GPU/utility/antigravity/resource-monitor
/// children all compact under one `T3 Code (N)` dropdown).
#[cfg(test)]
pub fn group_processes(rows: &[ProcessRow]) -> Vec<ProcessGroup> {
    let rows: Vec<Arc<ProcessRow>> = rows.iter().cloned().map(Arc::new).collect();
    group_shared(&rows)
}

/// [`group_processes`] over shared rows: each group's members share the
/// rows rather than copying them.
pub fn group_shared(rows: &[Arc<ProcessRow>]) -> Vec<ProcessGroup> {
    let by_pid: HashMap<u32, usize> = rows.iter().enumerate().map(|(i, r)| (r.pid, i)).collect();

    // For each row, walk `ppid` up to find its highest non-boundary ancestor.
    // Don't absorb desktop components or standalone Crystal apps (like
    // Quartz/Onyx/Lattice) under another app.
    let resolve_root = |start_idx: usize| -> usize {
        let start = &rows[start_idx];
        if start.kind == ProcessKind::Crystal
            || start.app_key.starts_with("crystal.")
            || is_session_boundary(start)
        {
            return start_idx;
        }
        let mut cur = start_idx;
        let mut best_root = start_idx;
        for _ in 0..16 {
            let ppid = rows[cur].ppid;
            if ppid <= 1 || ppid == rows[cur].pid {
                break;
            }
            let Some(&parent_idx) = by_pid.get(&ppid) else {
                break;
            };
            let parent = &rows[parent_idx];
            if is_session_boundary(parent) {
                break;
            }
            cur = parent_idx;
            best_root = parent_idx;
        }
        best_root
    };

    let mut map: HashMap<String, ProcessGroup> = HashMap::new();
    for (idx, row) in rows.iter().enumerate() {
        let root = &rows[resolve_root(idx)];
        let entry = if let Some(existing) = map.get_mut(&root.display_name) {
            existing
        } else {
            map.entry(root.display_name.clone())
                .or_insert_with(|| ProcessGroup {
                    name: root.display_name.clone(),
                    app_key: root.app_key.clone(),
                    kind: root.kind,
                    primary_pid: root.pid,
                    state: root.state,
                    cpu_percent: 0.0,
                    memory_kib: 0,
                    gpu_kib: 0,
                    disk_bps: 0,
                    threads: 0,
                    count: 0,
                    members: Vec::new(),
                })
        };
        if entry.kind == ProcessKind::Background && row.kind == ProcessKind::App {
            entry.kind = ProcessKind::App;
        }
        if row.pid == root.pid {
            entry.primary_pid = root.pid;
        }
        if row.state == ProcessState::Running {
            entry.state = ProcessState::Running;
        }
        entry.cpu_percent += row.cpu_percent;
        entry.memory_kib = entry.memory_kib.saturating_add(row.memory_kib);
        entry.gpu_kib = entry.gpu_kib.saturating_add(row.gpu_kib);
        entry.disk_bps = entry.disk_bps.saturating_add(row.disk_bps);
        entry.threads = entry.threads.saturating_add(row.threads);
        entry.count += 1;
        entry.members.push(Arc::clone(row));
    }
    map.into_values().collect()
}

fn find_or_push_mut<T>(
    items: &mut Vec<T>,
    predicate: impl Fn(&T) -> bool,
    make: impl FnOnce() -> T,
) -> &mut T {
    if let Some(pos) = items.iter().position(predicate) {
        &mut items[pos]
    } else {
        items.push(make());
        items.last_mut().expect("element was just pushed")
    }
}

fn cmp_ignore_case(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        a.bytes()
            .map(|byte| byte.to_ascii_lowercase())
            .cmp(b.bytes().map(|byte| byte.to_ascii_lowercase()))
    } else {
        a.to_lowercase().cmp(&b.to_lowercase())
    }
}

struct SortMetrics<'a> {
    name: &'a str,
    pid: u32,
    state: ProcessState,
    cpu_percent: f32,
    memory_kib: u64,
    gpu_kib: u64,
    disk_bps: u64,
    threads: u32,
}

fn compare_metrics(
    a: SortMetrics<'_>,
    b: SortMetrics<'_>,
    column: SortColumn,
) -> std::cmp::Ordering {
    match column {
        SortColumn::Name => cmp_ignore_case(a.name, b.name),
        SortColumn::Pid => a.pid.cmp(&b.pid),
        SortColumn::Status => a.state.label().cmp(b.state.label()),
        SortColumn::Cpu => a
            .cpu_percent
            .partial_cmp(&b.cpu_percent)
            .unwrap_or(std::cmp::Ordering::Equal),
        SortColumn::Memory => a.memory_kib.cmp(&b.memory_kib),
        SortColumn::GpuMemory => a.gpu_kib.cmp(&b.gpu_kib),
        SortColumn::Disk => a.disk_bps.cmp(&b.disk_bps),
        SortColumn::Power => PowerImpact::from_usage(a.cpu_percent, a.disk_bps)
            .cmp(&PowerImpact::from_usage(b.cpu_percent, b.disk_bps))
            .then_with(|| {
                a.cpu_percent
                    .partial_cmp(&b.cpu_percent)
                    .unwrap_or(std::cmp::Ordering::Equal)
            }),
        SortColumn::Threads => a.threads.cmp(&b.threads),
    }
}

fn compare_groups(
    a: &ProcessGroup,
    b: &ProcessGroup,
    column: SortColumn,
    ascending: bool,
) -> std::cmp::Ordering {
    let ord = compare_metrics(
        SortMetrics {
            name: &a.name,
            pid: a.primary_pid,
            state: a.state,
            cpu_percent: a.cpu_percent,
            memory_kib: a.memory_kib,
            gpu_kib: a.gpu_kib,
            disk_bps: a.disk_bps,
            threads: a.threads,
        },
        SortMetrics {
            name: &b.name,
            pid: b.primary_pid,
            state: b.state,
            cpu_percent: b.cpu_percent,
            memory_kib: b.memory_kib,
            gpu_kib: b.gpu_kib,
            disk_bps: b.disk_bps,
            threads: b.threads,
        },
        column,
    );
    let ord = if ascending { ord } else { ord.reverse() };
    ord.then_with(|| a.name.cmp(&b.name))
}

pub fn sort_group_refs(groups: &mut [&ProcessGroup], column: SortColumn, ascending: bool) {
    groups.sort_by(|a, b| compare_groups(a, b, column, ascending));
}

pub fn sort_process_refs(rows: &mut [&ProcessRow], column: SortColumn, ascending: bool) {
    rows.sort_by(|a, b| {
        let ord = compare_metrics(
            SortMetrics {
                name: &a.name,
                pid: a.pid,
                state: a.state,
                cpu_percent: a.cpu_percent,
                memory_kib: a.memory_kib,
                gpu_kib: a.gpu_kib,
                disk_bps: a.disk_bps,
                threads: a.threads,
            },
            SortMetrics {
                name: &b.name,
                pid: b.pid,
                state: b.state,
                cpu_percent: b.cpu_percent,
                memory_kib: b.memory_kib,
                gpu_kib: b.gpu_kib,
                disk_bps: b.disk_bps,
                threads: b.threads,
            },
            column,
        );
        let ord = if ascending { ord } else { ord.reverse() };
        ord.then_with(|| a.pid.cmp(&b.pid))
    });
}

#[cfg(test)]
pub fn sort_groups(groups: &mut [ProcessGroup], column: SortColumn, ascending: bool) {
    groups.sort_by(|a, b| compare_groups(a, b, column, ascending));
}

fn parse_systemctl_line(line: &str, scope: &'static str) -> Option<ServiceEntry> {
    let mut parts = line.split_whitespace();
    let name = parts.next()?.trim_end_matches(".service").to_owned();
    let _load = parts.next()?;
    let active = parts.next()?.to_owned();
    let sub = parts.next()?.to_owned();
    let description = parts.collect::<Vec<_>>().join(" ");
    Some(ServiceEntry {
        name,
        active,
        sub,
        description,
        scope,
    })
}

fn session_component(name: &str, command: &str) -> StartupEntry {
    StartupEntry {
        name: name.into(),
        command: command.into(),
        status: StartupStatus::Required,
        impact: "Low",
        source: "Session",
    }
}

fn discover_startup_apps() -> Vec<StartupEntry> {
    let mut entries = vec![
        session_component("Crystal Compositor", "crystal-comp"),
        session_component("Crystal Shell", "crystal-shell"),
    ];
    entries.extend(autostart::discover().into_iter().filter_map(startup_entry));
    entries.sort_by_key(|a| a.name.to_lowercase());
    entries
}

/// The row for an autostart file, or `None` if it cannot run in this session
/// whatever its switch says (another desktop's, or not installed).
fn startup_entry(entry: AutostartEntry) -> Option<StartupEntry> {
    let switched_off = entry.hidden_or_disabled && entry.matches_desktop;
    if !entry.enabled && !switched_off {
        return None;
    }
    let command = entry.exec;
    let impact = if !entry.enabled {
        "None"
    } else if command.contains("electron") || command.contains("java") || command.contains("python")
    {
        "High"
    } else if command.contains("daemon") || command.contains("agent") || command.contains("helper")
    {
        "Low"
    } else {
        "Medium"
    };
    Some(StartupEntry {
        name: entry.name,
        command,
        status: StartupStatus::Autostart {
            id: entry.id,
            enabled: entry.enabled,
        },
        impact,
        source: match entry.source {
            AutostartSource::User => "User",
            AutostartSource::System => "System",
        },
    })
}

/// Formats kibibytes in the shared IEC units ([`format_bytes`]).
pub fn format_kib(kib: u64) -> String {
    format_bytes(kib.saturating_mul(1024))
}

/// Formats a `used / total` kibibyte pair compactly (`8.2 / 16.0 GiB`) without
/// repeating the unit so it never clips in narrow tiles or summary cards.
pub fn format_kib_pair(used_kib: u64, total_kib: u64) -> String {
    if total_kib >= 1_048_576 {
        format!(
            "{:.1} / {:.1} GiB",
            used_kib as f64 / 1_048_576.0,
            total_kib as f64 / 1_048_576.0
        )
    } else if total_kib >= 1024 {
        format!(
            "{:.0} / {:.0} MiB",
            used_kib as f64 / 1024.0,
            total_kib as f64 / 1024.0
        )
    } else {
        format!("{used_kib} / {total_kib} KiB")
    }
}

pub use crystal_ui::format::format_bytes;

/// Formats byte/sec disk throughput as `0.0 MB/s` or `12.4 MB/s`.
pub fn format_disk_rate(bps: u64) -> String {
    if bps >= 1024 * 1024 {
        format!("{:.1} MB/s", bps as f64 / (1024.0 * 1024.0))
    } else if bps >= 1024 {
        format!("{:.0} KB/s", bps as f64 / 1024.0)
    } else if bps > 0 {
        format!("{bps} B/s")
    } else {
        "0 MB/s".into()
    }
}

/// Formats byte/sec network throughput in bits/sec (`14.2 Mbps` / `320 Kbps`).
pub fn format_net_rate(bps: u64) -> String {
    let bits = bps.saturating_mul(8) as f64;
    if bits >= 1_000_000_000.0 {
        format!("{:.2} Gbps", bits / 1_000_000_000.0)
    } else if bits >= 1_000_000.0 {
        format!("{:.1} Mbps", bits / 1_000_000.0)
    } else if bits >= 1_000.0 {
        format!("{:.0} Kbps", bits / 1_000.0)
    } else {
        "0 Kbps".into()
    }
}

/// Formats uptime seconds as Windows Task Manager's `D:HH:MM:SS`.
pub fn format_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3600;
    let mins = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{days}:{hours:02}:{mins:02}:{s:02}")
}

/// Formats cumulative CPU ticks (assuming 100 Hz user HZ) as `H:MM:SS`.
pub fn format_cpu_ticks(ticks: u64) -> String {
    let secs = ticks / 100;
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{hours}:{mins:02}:{s:02}")
}

pub fn format_watts(w: f32) -> String {
    format!("{w:.1} W")
}

pub fn format_wh(mwh: u32) -> String {
    format!("{:.1} Wh", f64::from(mwh) / 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disks_and_networks_rate_their_counters_from_the_second_sample() {
        let mut t = TelemetryState::new();
        let disk = |read_bytes, write_bytes, io_ms| DiskStat {
            name: "sda".into(),
            read_bytes,
            write_bytes,
            io_ms,
        };
        let net = |rx_bytes, tx_bytes| NetStat {
            name: "eth0".into(),
            rx_bytes,
            tx_bytes,
        };
        t.update_disks(&[disk(1000, 2000, 100)], 2.0);
        t.update_nets(&[net(500, 700)], &[], 2.0);
        assert_eq!((t.disks[0].read.bps, t.disks[0].read.total), (0, 1000));
        assert_eq!((t.nets[0].rx.bps, t.nets[0].tx.total), (0, 700));
        assert_eq!(t.total_disk_bps + t.total_net_bps, 0);

        t.update_disks(&[disk(3000, 2400, 600)], 2.0);
        t.update_nets(&[net(900, 1700)], &[], 2.0);
        let d = &t.disks[0];
        assert_eq!((d.read.bps, d.write.bps, d.write.total), (1000, 200, 2400));
        assert!((d.active_percent - 25.0).abs() < 0.01);
        assert_eq!(t.total_disk_bps, 1200);
        let n = &t.nets[0];
        assert_eq!((n.rx.bps, n.tx.bps, n.rx.total), (200, 500, 900));
        assert!(n.is_ethernet && n.up);
        assert_eq!(t.total_net_bps, 700);
        assert_eq!(n.rx.history.to_vec().len(), 2);
    }

    #[test]
    fn a_service_group_shows_its_cgroup_private_memory() {
        let row = |pid: u32, ppid: u32, name: &str, memory_kib: u64| ProcessRow {
            pid,
            ppid,
            uid: 0,
            name: name.into(),
            display_name: name.into(),
            app_key: name.into(),
            cmdline: name.into(),
            state: ProcessState::Sleeping,
            cpu_percent: 0.0,
            memory_kib,
            gpu_kib: 0,
            start_ticks: 0,
            disk_bps: 0,
            threads: 1,
            kind: ProcessKind::Background,
        };
        // udevd and two forked workers, each counting the shared parent
        // pages again; and a two-process group spanning two cgroups.
        let rows = vec![
            row(655, 1, "systemd-udevd", 3_700),
            row(658, 655, "(udev-worker)", 2_500),
            row(659, 655, "(udev-worker)", 2_700),
            row(800, 1, "agent", 1_000),
            row(801, 800, "helper", 500),
        ];
        let udev = "/system.slice/systemd-udevd.service";
        let cgroups = HashMap::from([
            (655, "/system.slice/systemd-udevd.service/udev"),
            (658, "/system.slice/systemd-udevd.service/workers"),
            (659, "/system.slice/systemd-udevd.service/workers"),
            (800, "/system.slice/agent.service"),
            (801, "/system.slice/other.service"),
        ]);
        let mut groups = group_processes(&rows);
        apply_cgroup_totals(&mut groups, &cgroups, |cgroup| {
            (cgroup == udev).then(|| crystal_sys::system::CgroupUsage {
                private_kib: 4_200,
                pids: vec![659, 655, 658],
            })
        });
        let memory = |name: &str| groups.iter().find(|g| g.name == name).unwrap().memory_kib;
        assert_eq!(memory("systemd-udevd"), 4_200);
        assert_eq!(memory("agent"), 1_500);
        assert_eq!(
            common_cgroup("/a/b.service/x", "/a/b.service/y"),
            "/a/b.service"
        );
        assert_eq!(common_cgroup("/a/b", "/a/bc"), "/a");
        assert_eq!(common_cgroup("/a/b", "/a/b"), "/a/b");
        assert_eq!(common_cgroup("/a/b/c", "/a/b"), "/a/b");

        // A cgroup holding processes outside the group keeps the sum.
        let mut groups = group_processes(&rows);
        apply_cgroup_totals(&mut groups, &cgroups, |_| {
            Some(crystal_sys::system::CgroupUsage {
                private_kib: 1,
                pids: vec![655, 658, 659, 700],
            })
        });
        assert_eq!(
            groups
                .iter()
                .find(|g| g.name == "systemd-udevd")
                .unwrap()
                .memory_kib,
            8_900
        );
    }

    #[test]
    fn groups_and_sorts_processes() {
        let rows = vec![
            ProcessRow {
                pid: 10,
                ppid: 1,
                uid: 1000,
                name: "firefox".into(),
                display_name: "Firefox".into(),
                app_key: "firefox".into(),
                cmdline: "firefox".into(),
                state: ProcessState::Running,
                cpu_percent: 4.5,
                memory_kib: 200_000,
                gpu_kib: 0,
                start_ticks: 0,
                disk_bps: 1024,
                threads: 12,
                kind: ProcessKind::App,
            },
            ProcessRow {
                pid: 11,
                ppid: 10,
                uid: 1000,
                name: "Web Content".into(),
                display_name: "Firefox".into(),
                app_key: "firefox".into(),
                cmdline: "firefox -contentproc".into(),
                state: ProcessState::Sleeping,
                cpu_percent: 2.5,
                memory_kib: 300_000,
                gpu_kib: 0,
                start_ticks: 0,
                disk_bps: 2048,
                threads: 8,
                kind: ProcessKind::App,
            },
            ProcessRow {
                pid: 20,
                ppid: 1,
                uid: 1000,
                name: "crystal-onyx".into(),
                display_name: "Onyx".into(),
                app_key: "crystal.onyx".into(),
                cmdline: "crystal-onyx".into(),
                state: ProcessState::Sleeping,
                cpu_percent: 0.5,
                memory_kib: 15_000,
                gpu_kib: 0,
                start_ticks: 0,
                disk_bps: 0,
                threads: 2,
                kind: ProcessKind::App,
            },
        ];
        let mut groups = group_processes(&rows);
        sort_groups(&mut groups, SortColumn::Memory, false);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, "Firefox");
        assert_eq!(groups[0].count, 2);
        assert_eq!(groups[0].memory_kib, 500_000);
        assert_eq!(groups[0].threads, 20);
        assert_eq!(groups[0].state, ProcessState::Running);
    }

    #[test]
    fn compacts_t3code_subprocess_tree_by_ppid() {
        let rows = vec![
            ProcessRow {
                pid: 100,
                ppid: 1,
                uid: 1000,
                name: "crystal-lattice".into(),
                display_name: "Lattice".into(),
                app_key: "crystal.lattice".into(),
                cmdline: "crystal-lattice --desktop".into(),
                state: ProcessState::Sleeping,
                cpu_percent: 0.1,
                memory_kib: 10_000,
                gpu_kib: 0,
                start_ticks: 0,
                disk_bps: 0,
                threads: 1,
                kind: ProcessKind::App,
            },
            ProcessRow {
                pid: 200,
                ppid: 100,
                uid: 1000,
                name: "t3code".into(),
                display_name: "T3 Code".into(),
                app_key: "t3code".into(),
                cmdline: "/tmp/.mount_T3-Code/t3code".into(),
                state: ProcessState::Sleeping,
                cpu_percent: 1.0,
                memory_kib: 150_000,
                gpu_kib: 0,
                start_ticks: 0,
                disk_bps: 0,
                threads: 10,
                kind: ProcessKind::App,
            },
            ProcessRow {
                pid: 201,
                ppid: 200,
                uid: 1000,
                name: "t3code".into(),
                display_name: "T3 Code".into(),
                app_key: "t3code".into(),
                cmdline: "/tmp/.mount_T3-Code/t3code --type=gpu-process".into(),
                state: ProcessState::Running,
                cpu_percent: 3.0,
                memory_kib: 80_000,
                gpu_kib: 0,
                start_ticks: 0,
                disk_bps: 0,
                threads: 6,
                kind: ProcessKind::App,
            },
            ProcessRow {
                pid: 202,
                ppid: 200,
                uid: 1000,
                name: "antigravity".into(),
                display_name: "antigravity".into(),
                app_key: "antigravity".into(),
                cmdline: "antigravity acp".into(),
                state: ProcessState::Sleeping,
                cpu_percent: 2.0,
                memory_kib: 120_000,
                gpu_kib: 0,
                start_ticks: 0,
                disk_bps: 0,
                threads: 8,
                kind: ProcessKind::Background,
            },
            ProcessRow {
                pid: 203,
                ppid: 202,
                uid: 1000,
                name: "t3-resource-mon".into(),
                display_name: "t3-resource-mon".into(),
                app_key: "t3-resource-mon".into(),
                cmdline: "/tmp/.mount_T3-Code/resources/t3-resource-monitor".into(),
                state: ProcessState::Sleeping,
                cpu_percent: 0.2,
                memory_kib: 5_000,
                gpu_kib: 0,
                start_ticks: 0,
                disk_bps: 0,
                threads: 2,
                kind: ProcessKind::Background,
            },
        ];
        let groups = group_processes(&rows);
        let t3 = groups.iter().find(|g| g.name == "T3 Code").unwrap();
        assert_eq!(t3.kind, ProcessKind::App);
        assert_eq!(t3.count, 4);
        assert_eq!(t3.memory_kib, 355_000);
        assert_eq!(
            subprocess_label(&rows[2], "T3 Code"),
            "GPU Process (PID 201)"
        );

        // An orphaned AppImage FUSE mount daemon without a running payload is a
        // background helper, not an active GUI app.
        let fuse_info = ProcessInfo {
            pid: 90,
            ppid: 1,
            uid: 1000,
            name: "T3-Code-x86_64.".into(),
            cmdline: "/home/user/Desktop/T3-Code-x86_64.AppImage".into(),
            state: ProcessState::Sleeping,
            cpu_ticks: 10,
            memory_kib: 18_500,
            threads: 1,
            read_bytes: 0,
            write_bytes: 0,
            cgroup: String::new(),
            appimage_mount: true,
            gpu_kib: 0,
            start_ticks: 0,
        };
        let (name, key, kind) = classify_process(&fuse_info, &[], 1000);
        assert_eq!(
            (name.as_str(), key.as_str(), kind),
            ("T3 Code", "t3code", ProcessKind::Background)
        );
        let fuse_row = ProcessRow {
            pid: 90,
            ppid: 1,
            uid: 1000,
            name: fuse_info.name,
            display_name: name,
            app_key: key,
            cmdline: fuse_info.cmdline,
            state: ProcessState::Sleeping,
            cpu_percent: 0.0,
            memory_kib: 18_500,
            gpu_kib: 0,
            start_ticks: 0,
            disk_bps: 0,
            threads: 1,
            kind,
        };
        assert_eq!(
            subprocess_label(&fuse_row, "T3 Code"),
            "AppImage Mount (PID 90)"
        );
        let orphan_groups = group_processes(&[fuse_row]);
        assert_eq!(orphan_groups[0].kind, ProcessKind::Background);
    }

    #[test]
    fn desktop_components_get_their_own_section() {
        let row = |pid: u32, ppid: u32, name: &str, cmdline: &str| {
            let info = ProcessInfo {
                pid,
                ppid,
                uid: 1000,
                name: name.into(),
                cmdline: cmdline.into(),
                state: ProcessState::Sleeping,
                cpu_ticks: 0,
                memory_kib: 1_000,
                threads: 1,
                read_bytes: 0,
                write_bytes: 0,
                cgroup: String::new(),
                appimage_mount: false,
                gpu_kib: 0,
                start_ticks: 0,
            };
            let (display_name, app_key, kind) = classify_process(&info, &[], 1000);
            ProcessRow {
                pid,
                ppid,
                uid: 1000,
                name: info.name,
                display_name,
                app_key,
                cmdline: info.cmdline,
                state: info.state,
                cpu_percent: 0.0,
                memory_kib: info.memory_kib,
                gpu_kib: 0,
                start_ticks: 0,
                disk_bps: 0,
                threads: 1,
                kind,
            }
        };
        let groups = group_processes(&[
            row(10, 1, "crystal-greeter", "crystal-greeter"),
            row(
                11,
                10,
                "crystal-session",
                "/bin/sh /usr/bin/crystal-session",
            ),
            row(12, 11, "crystal-comp", "crystal-comp --backend drm"),
            row(13, 12, "crystal-shell", "crystal-shell"),
            row(14, 12, "crystal-lattice", "crystal-lattice --desktop"),
            row(15, 12, "xwayland-satell", "xwayland-satellite :0"),
            row(16, 15, "Xwayland", "Xwayland :0"),
            // Apps, background work, and another desktop's session.
            row(20, 13, "crystal-lattice", "crystal-lattice /home"),
            row(21, 13, "crystal-onyx", "crystal-onyx"),
            row(22, 13, "sleep", "sleep 9 /src/crystal-desktop"),
            row(23, 10, "sway", "sway"),
        ]);
        let mut crystal: Vec<(&str, usize)> = groups
            .iter()
            .filter(|g| g.kind == ProcessKind::Crystal)
            .map(|g| (g.name.as_str(), g.count))
            .collect();
        crystal.sort_unstable();
        assert_eq!(
            crystal,
            [
                ("Crystal Compositor", 1),
                ("Crystal Desktop Icons", 1),
                ("Crystal Greeter", 1),
                ("Crystal Session", 1),
                ("Crystal Shell", 1),
                ("Xwayland", 2),
            ]
        );
        let kind = |name: &str| groups.iter().find(|g| g.name == name).unwrap().kind;
        assert_eq!(kind("crystal-lattice"), ProcessKind::App);
        assert_eq!(kind("crystal-onyx"), ProcessKind::App);
        assert_eq!(kind("sleep"), ProcessKind::Background);
        assert_eq!(kind("sway"), ProcessKind::Background);
    }

    fn startup_row(contents: &str) -> Option<StartupEntry> {
        startup_entry(autostart::parse_desktop("demo", contents, AutostartSource::User).unwrap())
    }

    #[test]
    fn only_session_components_are_required_at_startup() {
        let entries = discover_startup_apps();
        for command in ["crystal-comp", "crystal-shell"] {
            assert!(entries.iter().any(|e| {
                e.command == command && e.source == "Session" && e.status == StartupStatus::Required
            }));
        }
        // An autostart file cannot claim to be required by its name.
        let posing =
            startup_row("[Desktop Entry]\nName=Crystal Shell\nExec=crystal-shell\nHidden=true\n")
                .unwrap();
        assert_eq!(
            posing.status,
            StartupStatus::Autostart {
                id: "demo".into(),
                enabled: false
            }
        );
    }

    #[test]
    fn parses_systemctl_and_autostart() {
        for line in [
            "OnlyShowIn=GNOME;",
            "OnlyShowIn=GNOME;\nHidden=true",
            "TryExec=/nonexistent/crystal-demo",
        ] {
            let text = format!("[Desktop Entry]\nName=Demo\nExec=demo\n{line}\n");
            assert_eq!(startup_row(&text), None, "{line}");
        }

        let svc = parse_systemctl_line(
            "NetworkManager.service loaded active running Network Manager",
            "System",
        )
        .unwrap();
        assert_eq!(svc.name, "NetworkManager");
        assert_eq!(svc.active, "active");
        assert_eq!(svc.sub, "running");
        assert_eq!(svc.description, "Network Manager");

        let row = startup_row(
            "[Desktop Entry]\nName=Sync Agent\nExec=/usr/bin/sync-agent\nHidden=false\n",
        )
        .unwrap();
        assert_eq!(row.name, "Sync Agent");
        assert_eq!(
            row.status,
            StartupStatus::Autostart {
                id: "demo".into(),
                enabled: true
            }
        );
        assert_eq!(row.impact, "Low");

        let openrc = parse_openrc_status(
            "Runlevel: default\n dbus [ started ]\n bluetoothd [ stopped ]\n failed-svc [ crashed ]\n",
        );
        assert_eq!(openrc.len(), 3);
        assert_eq!(
            (openrc[0].name.as_str(), openrc[0].active.as_str()),
            ("dbus", "active")
        );
        assert_eq!(
            (openrc[1].name.as_str(), openrc[1].active.as_str()),
            ("bluetoothd", "inactive")
        );
        assert_eq!(
            (openrc[2].name.as_str(), openrc[2].active.as_str()),
            ("failed-svc", "failed")
        );
        assert_eq!(openrc[0].description, "OpenRC (default)");
    }

    #[test]
    fn output_within_returns_output_and_stops_a_hung_program() {
        assert_eq!(
            output_within("sh", &["-c", "echo hi"], Duration::from_secs(10)).as_deref(),
            Some(&b"hi\n"[..])
        );
        let started = Instant::now();
        assert!(output_within("sh", &["-c", "sleep 30"], Duration::from_millis(200)).is_none());
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(output_within("sh", &["-c", "exit 3"], Duration::from_secs(10)).is_none());
    }
}
