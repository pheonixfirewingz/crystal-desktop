//! Detailed hardware and system information for Refract's About page.
//!
//! All data is collected on demand when the About page opens (or when the user
//! clicks Refresh) on a bounded background thread and dropped as soon as the
//! user leaves the page — zero idle wakeups and zero resident memory while the
//! page is closed.

use crystal_sys::fs as sys_fs;
use crystal_sys::route;
use crystal_sys::system::{self, GpuStat};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

/// Maximum DRM connectors or physical block devices listed on the About page.
const MAX_DEVICES: usize = 8;

/// Snapshot of the host machine's hardware and operating system details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AboutInfo {
    pub device_name: Option<String>,
    pub hardware_model: Option<String>,
    pub motherboard: Option<String>,
    pub firmware: Option<String>,
    pub cpu: Option<String>,
    pub memory: Option<String>,
    pub swap: Option<String>,
    pub gpus: Vec<String>,
    pub displays: Vec<String>,
    pub disks: Vec<String>,
    pub os_name: String,
    pub architecture: String,
    pub kernel: Option<String>,
    pub uptime: Option<String>,
}

impl AboutInfo {
    /// Reads hardware and operating system details from `crystal-sys`, DMI,
    /// `/proc`, `/sys`, and `/etc/os-release`.
    pub fn collect() -> Self {
        let device_name = route::hostname()
            .ok()
            .map(|h| h.trim().to_owned())
            .filter(|h| !h.is_empty());

        let (hardware_model, motherboard, firmware) = read_dmi_info();

        let summary = system::system_summary().ok();
        let cpu = summary.as_ref().map(|s| {
            let cpuinfo = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
            let topo = parse_cpu_topology(&cpuinfo);
            format_cpu(
                &s.cpu_model,
                topo.physical_cores,
                topo.logical_threads.max(s.cpu_cores),
                s.cpu_max_freq_mhz.or(s.cpu_freq_mhz),
            )
        });

        let (memory, swap) = match system::detailed_memory() {
            Ok(mem) => {
                let ram = if mem.total_kib > 0 {
                    Some(format!(
                        "{} ({} used)",
                        format_kib_iec(mem.total_kib),
                        format_kib_iec(mem.used_kib)
                    ))
                } else {
                    None
                };
                let sw = if mem.swap_total_kib > 0 {
                    Some(format!(
                        "{} ({} used)",
                        format_kib_iec(mem.swap_total_kib),
                        format_kib_iec(mem.swap_used_kib)
                    ))
                } else {
                    None
                };
                (ram, sw)
            }
            Err(_) => (None, None),
        };

        let gpus = system::gpu_stats()
            .map(|list| list.iter().take(MAX_DEVICES).map(format_gpu).collect())
            .unwrap_or_default();

        let displays = read_connected_displays();
        let disks = read_storage_devices();

        let os_name = fs::read_to_string("/etc/os-release")
            .ok()
            .and_then(|text| parse_os_release(&text))
            .unwrap_or_else(|| system_name(std::env::consts::OS).to_owned());

        let architecture = architecture_label(std::env::consts::ARCH);

        let kernel = summary
            .as_ref()
            .map(|s| s.kernel_version.trim())
            .filter(|v| !v.is_empty())
            .map(|v| format!("{} {v}", system_name(std::env::consts::OS)));

        let uptime = summary
            .as_ref()
            .filter(|s| s.uptime_secs > 0)
            .map(|s| format_uptime(s.uptime_secs));

        Self {
            device_name,
            hardware_model,
            motherboard,
            firmware,
            cpu,
            memory,
            swap,
            gpus,
            displays,
            disks,
            os_name,
            architecture,
            kernel,
            uptime,
        }
    }

    /// Formats all collected hardware and system details as a plain-text report
    /// suitable for copying to the clipboard.
    pub fn to_report(&self, version: &str, renderer: &str, fallback_display: &str) -> String {
        let mut out = String::with_capacity(512);
        let _ = writeln!(out, "Crystal {version}");
        let _ = writeln!(out, "================================");
        if let Some(name) = &self.device_name {
            let _ = writeln!(out, "Device name:      {name}");
        }
        let _ = writeln!(out, "Operating system: {}", self.os_name);
        let _ = writeln!(out, "Architecture:     {}", self.architecture);
        if let Some(kernel) = &self.kernel {
            let _ = writeln!(out, "Kernel:           {kernel}");
        }
        let _ = writeln!(
            out,
            "Desktop:          Crystal {version} (Wayland · {renderer})"
        );
        if let Some(uptime) = &self.uptime {
            let _ = writeln!(out, "Uptime:           {uptime}");
        }
        if let Some(model) = &self.hardware_model {
            let _ = writeln!(out, "Hardware model:   {model}");
        }
        if let Some(board) = &self.motherboard {
            let _ = writeln!(out, "Motherboard:      {board}");
        }
        if let Some(fw) = &self.firmware {
            let _ = writeln!(out, "Firmware:         {fw}");
        }
        if let Some(cpu) = &self.cpu {
            let _ = writeln!(out, "Processor:        {cpu}");
        }
        if let Some(ram) = &self.memory {
            let _ = writeln!(out, "Memory:           {ram}");
        }
        if let Some(swap) = &self.swap {
            let _ = writeln!(out, "Swap:             {swap}");
        }
        if self.gpus.is_empty() {
            let _ = writeln!(out, "Graphics:         Unavailable");
        } else {
            for (i, gpu) in self.gpus.iter().enumerate() {
                if self.gpus.len() == 1 {
                    let _ = writeln!(out, "Graphics:         {gpu}");
                } else {
                    let _ = writeln!(out, "Graphics {}:       {gpu}", i + 1);
                }
            }
        }
        if self.displays.is_empty() {
            let _ = writeln!(out, "Display:          {fallback_display}");
        } else {
            for (i, disp) in self.displays.iter().enumerate() {
                if self.displays.len() == 1 {
                    let _ = writeln!(out, "Display:          {disp}");
                } else {
                    let _ = writeln!(out, "Display {}:        {disp}", i + 1);
                }
            }
        }
        for (i, disk) in self.disks.iter().enumerate() {
            if self.disks.len() == 1 {
                let _ = writeln!(out, "Storage:          {disk}");
            } else {
                let _ = writeln!(out, "Storage {}:        {disk}", i + 1);
            }
        }
        out
    }
}

/// The operating system's display name (`std::env::consts::OS` is a
/// lowercase target name such as `linux`).
pub fn system_name(os: &str) -> &str {
    match os {
        "linux" => "Linux",
        os if os.contains("luna") => "LunaOS",
        os => os,
    }
}

/// Human-readable OS architecture label.
pub fn architecture_label(arch: &str) -> String {
    let bits = match arch {
        "x86_64" | "aarch64" | "riscv64" | "powerpc64" | "loongarch64" | "s390x" => "64-bit",
        "x86" | "arm" | "riscv32" | "powerpc" => "32-bit",
        _ => return arch.to_owned(),
    };
    format!("{bits} ({arch})")
}

/// Parses `PRETTY_NAME` (or `NAME` + `VERSION`) from `/etc/os-release`.
pub fn parse_os_release(text: &str) -> Option<String> {
    let mut pretty = None;
    let mut name = None;
    let mut version = None;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let cleaned = unquote_os_release(value.trim());
        if cleaned.is_empty() {
            continue;
        }
        match key.trim() {
            "PRETTY_NAME" => pretty = Some(cleaned),
            "NAME" => name = Some(cleaned),
            "VERSION" | "VERSION_ID" if version.is_none() => version = Some(cleaned),
            _ => {}
        }
    }
    pretty.or_else(|| match (name, version) {
        (Some(n), Some(v)) => Some(format!("{n} {v}")),
        (Some(n), None) => Some(n),
        _ => None,
    })
}

fn unquote_os_release(value: &str) -> String {
    let inner = value
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| value.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(value);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_owned()
}

/// Filters out common OEM placeholder strings from DMI sysfs attributes.
pub fn clean_dmi_field(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    const PLACEHOLDERS: &[&str] = &[
        "to be filled by o.e.m.",
        "system product name",
        "system manufacturer",
        "system version",
        "default string",
        "not specified",
        "not applicable",
        "none",
        "n/a",
        "unknown",
        "o.e.m.",
        "oem",
        "invalid",
        "chassis serial number",
        "base board product name",
        "board manufacturer",
        "filled by o.e.m.",
    ];
    if PLACEHOLDERS.iter().any(|p| lower == *p) {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Combines a DMI vendor and product name without duplicating the vendor prefix.
pub fn combine_vendor_product(vendor: Option<&str>, product: Option<&str>) -> Option<String> {
    match (vendor, product) {
        (Some(v), Some(p)) => {
            let v_low = v.to_ascii_lowercase();
            let p_low = p.to_ascii_lowercase();
            if p_low.starts_with(&v_low) {
                Some(p.to_owned())
            } else {
                Some(format!("{v} {p}"))
            }
        }
        (None, Some(p)) => Some(p.to_owned()),
        (Some(v), None) => Some(v.to_owned()),
        (None, None) => None,
    }
}

fn read_dmi_file(name: &str) -> Option<String> {
    let path = Path::new("/sys/devices/virtual/dmi/id").join(name);
    let text = fs::read_to_string(path).ok()?;
    clean_dmi_field(&text)
}

fn read_dmi_info() -> (Option<String>, Option<String>, Option<String>) {
    let sys_vendor = read_dmi_file("sys_vendor");
    let product_name = read_dmi_file("product_name");
    let product_family = read_dmi_file("product_family");

    let board_vendor = read_dmi_file("board_vendor");
    let board_name = read_dmi_file("board_name");

    let board_full = combine_vendor_product(board_vendor.as_deref(), board_name.as_deref());
    let product_choice = product_name.as_deref().or(product_family.as_deref());
    let model = combine_vendor_product(sys_vendor.as_deref(), product_choice)
        .or_else(|| board_full.clone());

    let motherboard = board_full.filter(|b| model.as_deref() != Some(b.as_str()));

    let bios_vendor = read_dmi_file("bios_vendor");
    let bios_version = read_dmi_file("bios_version");
    let bios_date = read_dmi_file("bios_date");
    let boot_mode = if Path::new("/sys/firmware/efi").exists() {
        "UEFI"
    } else {
        "BIOS"
    };
    let firmware = format_firmware(
        bios_vendor.as_deref(),
        bios_version.as_deref(),
        bios_date.as_deref(),
        boot_mode,
    );

    (model, motherboard, firmware)
}

fn format_firmware(
    vendor: Option<&str>,
    version: Option<&str>,
    date: Option<&str>,
    boot_mode: &str,
) -> Option<String> {
    let mut parts = Vec::new();
    match (vendor, version) {
        (Some(v), Some(ver)) => parts.push(format!("{v} {ver}")),
        (None, Some(ver)) => parts.push(ver.to_owned()),
        (Some(v), None) => parts.push(v.to_owned()),
        (None, None) => {}
    }
    if let Some(d) = date {
        parts.push(d.to_owned());
    }
    if parts.is_empty() {
        return None;
    }
    parts.push(boot_mode.to_owned());
    Some(parts.join(" · "))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct CpuTopology {
    physical_cores: Option<u32>,
    logical_threads: u32,
}

/// Parses physical core count and logical thread count from `/proc/cpuinfo`.
fn parse_cpu_topology(text: &str) -> CpuTopology {
    let mut logical_threads: u32 = 0;
    let mut pairs: BTreeSet<(u32, u32)> = BTreeSet::new();
    let mut fallback_cores: Option<u32> = None;

    let mut cur_phys: Option<u32> = None;
    let mut cur_core: Option<u32> = None;

    let flush =
        |phys: &mut Option<u32>, core: &mut Option<u32>, pairs: &mut BTreeSet<(u32, u32)>| {
            if let (Some(p), Some(c)) = (phys.take(), core.take()) {
                pairs.insert((p, c));
            } else {
                *phys = None;
                *core = None;
            }
        };

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush(&mut cur_phys, &mut cur_core, &mut pairs);
            continue;
        }
        let Some((key, val)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "processor" => logical_threads = logical_threads.saturating_add(1),
            "physical id" => cur_phys = val.parse().ok(),
            "core id" => cur_core = val.parse().ok(),
            "cpu cores" if fallback_cores.is_none() => fallback_cores = val.parse().ok(),
            _ => {}
        }
    }
    flush(&mut cur_phys, &mut cur_core, &mut pairs);

    let physical_cores = if !pairs.is_empty() {
        Some(pairs.len() as u32)
    } else {
        fallback_cores
    };

    CpuTopology {
        physical_cores,
        logical_threads,
    }
}

/// Formats a CPU model string with core/thread topology and optional max clock.
pub fn format_cpu(
    model: &str,
    physical_cores: Option<u32>,
    logical_threads: u32,
    max_freq_mhz: Option<u32>,
) -> String {
    let mut parts = vec![model.trim().to_owned()];
    match (physical_cores, logical_threads) {
        (Some(cores), threads) if cores > 0 && threads > cores => {
            parts.push(format!("{cores} cores / {threads} threads"));
        }
        (Some(cores), _) if cores > 0 => {
            parts.push(if cores == 1 {
                "1 core".to_owned()
            } else {
                format!("{cores} cores")
            });
        }
        (_, threads) if threads > 0 => {
            parts.push(if threads == 1 {
                "1 thread".to_owned()
            } else {
                format!("{threads} threads")
            });
        }
        _ => {}
    }
    if let Some(mhz) = max_freq_mhz.filter(|&m| m > 0) {
        if mhz >= 1000 {
            parts.push(format!("{:.2} GHz", f64::from(mhz) / 1000.0));
        } else {
            parts.push(format!("{mhz} MHz"));
        }
    }
    parts.join(" · ")
}

/// Formats a GPU entry with driver name and optional dedicated VRAM.
pub fn format_gpu(gpu: &GpuStat) -> String {
    let mut parts = vec![gpu.name.clone()];
    if !gpu.driver.is_empty() {
        parts.push(gpu.driver.clone());
    }
    if let Some(vram) = gpu.vram_total_bytes.filter(|&b| b > 0) {
        parts.push(format!("{} VRAM", format_bytes_iec(vram)));
    }
    parts.join(" · ")
}

/// Formats KiB using binary units (MiB, GiB, TiB).
pub fn format_kib_iec(kib: u64) -> String {
    format_bytes_iec(kib.saturating_mul(1024))
}

/// Formats bytes using binary units (B, KiB, MiB, GiB, TiB).
pub fn format_bytes_iec(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.0} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Formats uptime in seconds as a concise human-readable duration.
pub fn format_uptime(secs: u64) -> String {
    let total_mins = secs / 60;
    if total_mins == 0 {
        return "Under a minute".to_owned();
    }
    let days = total_mins / (60 * 24);
    let hours = (total_mins / 60) % 24;
    let mins = total_mins % 60;
    let mut parts = Vec::new();
    if days > 0 {
        parts.push(if days == 1 {
            "1 day".to_owned()
        } else {
            format!("{days} days")
        });
    }
    if hours > 0 {
        parts.push(if hours == 1 {
            "1 hour".to_owned()
        } else {
            format!("{hours} hours")
        });
    }
    if mins > 0 || parts.is_empty() {
        parts.push(if mins == 1 {
            "1 minute".to_owned()
        } else {
            format!("{mins} minutes")
        });
    }
    parts.join(", ")
}

/// Reads connected DRM displays with optional EDID monitor names and native modes.
fn read_connected_displays() -> Vec<String> {
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut connectors: Vec<_> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            fs::read_to_string(path.join("status")).is_ok_and(|s| s.trim() == "connected")
        })
        .collect();
    connectors.sort_by(|a, b| {
        let a_edp = a.to_string_lossy().contains("eDP");
        let b_edp = b.to_string_lossy().contains("eDP");
        b_edp.cmp(&a_edp).then_with(|| a.cmp(b))
    });

    let mut out = Vec::new();
    for path in connectors.into_iter().take(MAX_DEVICES) {
        let connector_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.split_once('-').map(|(_, rest)| rest))
            .unwrap_or("Display");
        let edid_name = fs::read(path.join("edid"))
            .ok()
            .and_then(|bytes| crystal_renderer::color::parse_edid(&bytes))
            .and_then(|edid| edid.name)
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty());
        let mode = fs::read_to_string(path.join("modes"))
            .ok()
            .and_then(|modes| {
                let first = modes.lines().next()?.trim();
                let (w, h) = first.split_once('x')?;
                Some(format!("{w} × {h}"))
            });

        let label = edid_name.unwrap_or_else(|| connector_name.to_owned());
        match mode {
            Some(res) => out.push(format!("{label} · {res}")),
            None => out.push(label),
        }
    }
    out
}

/// Whether a `/sys/class/block/<name>` entry represents a physical whole disk
/// rather than a virtual/loop/mapper/partition device.
pub fn is_physical_block_device(name: &str) -> bool {
    const IGNORED_PREFIXES: &[&str] = &["loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd"];
    if IGNORED_PREFIXES.iter().any(|p| name.starts_with(p)) {
        return false;
    }
    // NVMe whole disks are `nvmeXnY` (partitions append `pZ`).
    if let Some(rest) = name.strip_prefix("nvme") {
        return !rest.contains('p');
    }
    // MMC whole disks are `mmcblkX` (partitions append `pZ`, boot areas append `boot*`/`rpmb`).
    if let Some(rest) = name.strip_prefix("mmcblk") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    // SATA/SCSI/virtio/Xen whole disks (`sda`, `vda`, `xvda`) have no trailing digits.
    !name.is_empty() && !name.bytes().last().is_some_and(|b| b.is_ascii_digit())
}

/// Reads physical disks from `/sys/class/block`, falling back to root volume capacity.
fn read_storage_devices() -> Vec<String> {
    let mut disks = Vec::new();
    if let Ok(entries) = fs::read_dir("/sys/class/block") {
        let mut names: Vec<_> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| is_physical_block_device(name))
            .collect();
        names.sort();

        for name in names.into_iter().take(MAX_DEVICES) {
            let base = Path::new("/sys/class/block").join(&name);
            let sectors: u64 = fs::read_to_string(base.join("size"))
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .unwrap_or(0);
            if sectors == 0 {
                continue;
            }
            let bytes = sectors.saturating_mul(512);
            let model = fs::read_to_string(base.join("device/model"))
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty());
            let vendor = fs::read_to_string(base.join("device/vendor"))
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("ATA"));
            let label = combine_vendor_product(vendor.as_deref(), model.as_deref())
                .unwrap_or_else(|| name.clone());
            disks.push(format!("{label} · {}", format_bytes_iec(bytes)));
        }
    }

    if disks.is_empty()
        && let Ok(space) = sys_fs::statvfs(Path::new("/"))
        && space.total_bytes > 0
    {
        disks.push(format!(
            "Root volume · {} ({} free)",
            format_bytes_iec(space.total_bytes),
            format_bytes_iec(space.available_bytes)
        ));
    }

    disks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_os_release_pretty_name_and_fallbacks() {
        let arch = "NAME=\"Arch Linux\"\nPRETTY_NAME=\"Arch Linux\"\nID=arch\n";
        assert_eq!(parse_os_release(arch).as_deref(), Some("Arch Linux"));

        let escaped = "PRETTY_NAME=\"Fedora Linux 42 \\\"Workstation\\\"\"\n";
        assert_eq!(
            parse_os_release(escaped).as_deref(),
            Some("Fedora Linux 42 \"Workstation\"")
        );

        let fallback = "# comment\nNAME=LunaOS\nVERSION_ID=0.2\n";
        assert_eq!(parse_os_release(fallback).as_deref(), Some("LunaOS 0.2"));
    }

    #[test]
    fn filters_dmi_placeholders_and_deduplicates_vendor() {
        assert_eq!(clean_dmi_field("To be filled by O.E.M.\n"), None);
        assert_eq!(clean_dmi_field("Default string"), None);
        assert_eq!(
            clean_dmi_field("  ThinkPad X1 Carbon  "),
            Some("ThinkPad X1 Carbon".into())
        );

        assert_eq!(
            combine_vendor_product(Some("LENOVO"), Some("LENOVO ThinkPad X1")),
            Some("LENOVO ThinkPad X1".into())
        );
        assert_eq!(
            combine_vendor_product(Some("Framework"), Some("Laptop 13 (AMD Ryzen 7040Series)")),
            Some("Framework Laptop 13 (AMD Ryzen 7040Series)".into())
        );
    }

    #[test]
    fn parses_cpu_topology_physical_and_logical() {
        let sample = "\
processor\t: 0
physical id\t: 0
core id\t\t: 0
cpu cores\t: 2

processor\t: 1
physical id\t: 0
core id\t\t: 0
cpu cores\t: 2

processor\t: 2
physical id\t: 0
core id\t\t: 1
cpu cores\t: 2

processor\t: 3
physical id\t: 0
core id\t\t: 1
cpu cores\t: 2
";
        let topo = parse_cpu_topology(sample);
        assert_eq!(topo.physical_cores, Some(2));
        assert_eq!(topo.logical_threads, 4);
        assert_eq!(
            format_cpu(
                "AMD Ryzen 5",
                topo.physical_cores,
                topo.logical_threads,
                Some(4650)
            ),
            "AMD Ryzen 5 · 2 cores / 4 threads · 4.65 GHz"
        );
    }

    #[test]
    fn formats_gpu_with_driver_and_vram() {
        let gpu = GpuStat {
            card: "card0".into(),
            name: "AMD Radeon RX 7900 XTX".into(),
            driver: "amdgpu".into(),
            pci_slot: "0000:03:00.0".into(),
            busy_percent: None,
            idle_residency_ms: None,
            freq_mhz: None,
            max_freq_mhz: None,
            vram_used_bytes: None,
            vram_total_bytes: Some(24 * 1024 * 1024 * 1024),
            temp_c: None,
        };
        assert_eq!(
            format_gpu(&gpu),
            "AMD Radeon RX 7900 XTX · amdgpu · 24.0 GiB VRAM"
        );
    }

    #[test]
    fn formats_uptime_and_sizes() {
        assert_eq!(format_uptime(45), "Under a minute");
        assert_eq!(format_uptime(3660), "1 hour, 1 minute");
        assert_eq!(format_uptime(90_060), "1 day, 1 hour, 1 minute");
        assert_eq!(format_bytes_iec(16 * 1024 * 1024 * 1024), "16.0 GiB");
        assert_eq!(format_bytes_iec(2 * 1024 * 1024 * 1024 * 1024), "2.00 TiB");
    }

    #[test]
    fn identifies_physical_block_devices() {
        assert!(is_physical_block_device("nvme0n1"));
        assert!(!is_physical_block_device("nvme0n1p1"));
        assert!(is_physical_block_device("sda"));
        assert!(!is_physical_block_device("sda1"));
        assert!(is_physical_block_device("mmcblk0"));
        assert!(!is_physical_block_device("mmcblk0p2"));
        assert!(!is_physical_block_device("mmcblk0boot0"));
        assert!(!is_physical_block_device("loop0"));
        assert!(!is_physical_block_device("zram0"));
        assert!(!is_physical_block_device("dm-0"));
    }

    #[test]
    fn builds_clipboard_report() {
        let info = AboutInfo {
            device_name: Some("crystal-box".into()),
            hardware_model: Some("Framework Laptop 13".into()),
            motherboard: None,
            firmware: Some("Insyde 3.05 · UEFI".into()),
            cpu: Some("AMD Ryzen 7 7840U · 8 cores / 16 threads · 5.13 GHz".into()),
            memory: Some("31.1 GiB (6.2 GiB used)".into()),
            swap: Some("8.0 GiB (0 B used)".into()),
            gpus: vec!["AMD Radeon 780M · amdgpu".into()],
            displays: vec!["eDP-1 · 2256 × 1504".into()],
            disks: vec!["WD_BLACK SN850X · 1.82 TiB".into()],
            os_name: "Arch Linux".into(),
            architecture: "64-bit (x86_64)".into(),
            kernel: Some("Linux 6.12.10".into()),
            uptime: Some("2 hours, 15 minutes".into()),
        };
        let report = info.to_report("0.1.0", "Automatic", "1280 × 720");
        assert!(report.contains("Device name:      crystal-box"));
        assert!(report.contains("Hardware model:   Framework Laptop 13"));
        assert!(report.contains("Processor:        AMD Ryzen 7 7840U"));
        assert!(report.contains("Graphics:         AMD Radeon 780M · amdgpu"));
        assert!(report.contains("Storage:          WD_BLACK SN850X · 1.82 TiB"));
    }
}
