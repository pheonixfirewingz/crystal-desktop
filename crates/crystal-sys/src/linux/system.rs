use crate::system::{
    CgroupUsage, CpuTimes, DetailedMemory, DiskStat, DrmUevent, GpuStat, Memory, NetStat, PciId,
    PowerStat, ProcessInfo, ProcessUsage, SystemSummary, lookup_pci_name, parse_cgroup_path,
    parse_cgroup_private_kib, parse_cpu_times, parse_cpuinfo, parse_detailed_memory,
    parse_disk_stats, parse_drm_uevent, parse_loadavg, parse_memory, parse_net_stats,
    parse_per_cpu_times, parse_process_stat, parse_stat_counters, parse_uptime,
};
use std::collections::HashMap;
use std::io::{self, Read};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("unreadable {what}"))
}

/// Reads a small procfs/sysfs text file into a reusable `String` buffer without
/// reallocating on every call.
fn read_into_string(path: &Path, buf: &mut String) -> io::Result<()> {
    buf.clear();
    std::fs::File::open(path)?.read_to_string(buf)?;
    Ok(())
}

/// Reads at most `limit` bytes from a file into a reusable `Vec<u8>`.
fn read_into_bytes(path: &Path, buf: &mut Vec<u8>, limit: usize) -> io::Result<()> {
    buf.clear();
    std::fs::File::open(path)?
        .take(limit as u64)
        .read_to_end(buf)?;
    Ok(())
}

pub fn cpu_times() -> io::Result<CpuTimes> {
    parse_cpu_times(&std::fs::read_to_string("/proc/stat")?).ok_or_else(|| invalid("/proc/stat"))
}

pub fn per_cpu_times() -> io::Result<Vec<CpuTimes>> {
    Ok(parse_per_cpu_times(&std::fs::read_to_string("/proc/stat")?))
}

/// Cached `(cpu_index, cpuinfo_max_freq_khz)` for each logical CPU with cpufreq.
fn cpu_max_freqs() -> &'static [(usize, u64)] {
    static MAX_FREQS: OnceLock<Vec<(usize, u64)>> = OnceLock::new();
    MAX_FREQS.get_or_init(|| {
        let mut cpus = Vec::new();
        let Ok(entries) = std::fs::read_dir("/sys/devices/system/cpu") else {
            return cpus;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(rest) = name.to_str().and_then(|s| s.strip_prefix("cpu")) else {
                continue;
            };
            let Ok(index) = rest.parse::<usize>() else {
                continue;
            };
            if let Some(max_khz) = read_u64_file(&entry.path().join("cpufreq/cpuinfo_max_freq"))
                && max_khz > 0
            {
                cpus.push((index, max_khz));
            }
        }
        cpus.sort_unstable_by_key(|&(index, _)| index);
        cpus
    })
}

/// Aggregate ratio of current CPU frequency to maximum frequency (`0.0..=1.0`).
/// Returns `1.0` when cpufreq telemetry is unavailable (e.g. inside a VM).
pub fn cpu_freq_scale() -> io::Result<f32> {
    let cpus = cpu_max_freqs();
    if cpus.is_empty() {
        return Ok(1.0);
    }
    let mut cur_sum: u128 = 0;
    let mut max_sum: u128 = 0;
    for &(index, max_khz) in cpus {
        let path = format!("/sys/devices/system/cpu/cpu{index}/cpufreq/scaling_cur_freq");
        if let Some(cur_khz) = read_u64_file(Path::new(&path)) {
            cur_sum += u128::from(cur_khz.min(max_khz));
            max_sum += u128::from(max_khz);
        }
    }
    if max_sum == 0 {
        return Ok(1.0);
    }
    Ok(((cur_sum as f64) / (max_sum as f64)).clamp(0.0, 1.0) as f32)
}

/// Per-CPU ratio of current frequency to maximum frequency (`0.0..=1.0`),
/// indexed by logical CPU number.
pub fn per_cpu_freq_scales() -> io::Result<Vec<f32>> {
    let cpus = cpu_max_freqs();
    if cpus.is_empty() {
        return Ok(Vec::new());
    }
    let max_index = cpus.iter().map(|&(i, _)| i).max().unwrap_or(0);
    let mut scales = vec![1.0; max_index + 1];
    for &(index, max_khz) in cpus {
        let path = format!("/sys/devices/system/cpu/cpu{index}/cpufreq/scaling_cur_freq");
        if let Some(cur_khz) = read_u64_file(Path::new(&path)) {
            scales[index] =
                ((cur_khz.min(max_khz) as f64) / (max_khz as f64)).clamp(0.0, 1.0) as f32;
        }
    }
    Ok(scales)
}

pub fn memory() -> io::Result<Memory> {
    parse_memory(&std::fs::read_to_string("/proc/meminfo")?).ok_or_else(|| invalid("/proc/meminfo"))
}

pub fn detailed_memory() -> io::Result<DetailedMemory> {
    parse_detailed_memory(&std::fs::read_to_string("/proc/meminfo")?)
        .ok_or_else(|| invalid("/proc/meminfo"))
}

/// Whether a `/proc/<pid>/cmdline` belongs to a Type 1/2 AppImage's background
/// FUSE SquashFS mount daemon (`arg0` ends in `.appimage` and has not `exec`ed
/// the payload inside `/tmp/.mount_...`).
fn is_appimage_fuse_helper(cmd_bytes: &[u8]) -> bool {
    let Some(arg0) = cmd_bytes
        .split(|b| *b == 0)
        .find(|part| !part.is_empty())
        .and_then(|part| std::str::from_utf8(part).ok())
    else {
        return false;
    };
    !arg0.contains("/.mount_")
        && arg0
            .rsplit('/')
            .next()
            .and_then(|base| base.rsplit_once('.'))
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("appimage"))
}

/// The calling user's processes. Bounded: a sample never reads more than
/// `MAX_PROCESSES` entries, and processes that exit mid-scan are skipped.
pub fn processes() -> io::Result<Vec<ProcessUsage>> {
    const MAX_PROCESSES: usize = 4096;
    let uid = super::process::user_id().to_string();
    let mut list = Vec::new();
    let mut buf = String::with_capacity(2048);
    let mut stat_buf = String::with_capacity(512);
    let mut rollup_buf = String::with_capacity(512);
    let mut cmd_bytes = Vec::with_capacity(256);

    for entry in std::fs::read_dir("/proc")?
        .flatten()
        .take(MAX_PROCESSES * 2)
    {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let path = entry.path();
        if read_into_string(&path.join("status"), &mut buf).is_err() {
            continue;
        }
        let field = |key: &str| buf.lines().find_map(|line| line.strip_prefix(key));
        // Real UID first.
        if field("Uid:").and_then(|uids| uids.split_whitespace().next()) != Some(uid.as_str()) {
            continue;
        }
        // Kernel threads have no VmRSS line.
        if field("VmRSS:").is_none() {
            continue;
        }
        // Skip Type 2 AppImage FUSE mount helpers so the mount daemon is not
        // listed as a standalone running app in the system tray usage panel.
        if read_into_bytes(&path.join("cmdline"), &mut cmd_bytes, 256).is_ok()
            && is_appimage_fuse_helper(&cmd_bytes)
        {
            continue;
        }
        let rollup = read_into_string(&path.join("smaps_rollup"), &mut rollup_buf).is_ok();
        let Some(memory_kib) =
            crate::system::parse_private_kib(rollup.then_some(rollup_buf.as_str()), &buf)
        else {
            continue;
        };
        if read_into_string(&path.join("stat"), &mut stat_buf).is_err() {
            continue;
        }
        let Some(stat) = parse_process_stat(&stat_buf) else {
            continue;
        };
        list.push(ProcessUsage {
            pid,
            name: stat.name,
            cpu_ticks: stat.cpu_ticks,
            memory_kib,
        });
        if list.len() == MAX_PROCESSES {
            break;
        }
    }
    Ok(list)
}

/// A NUL-separated `/proc/PID/cmdline` as one space-separated line of at
/// most 240 bytes, cut on a character boundary.
fn format_cmdline(bytes: &[u8]) -> String {
    const MAX: usize = 240;
    let mut text = String::with_capacity(bytes.len().min(MAX));
    for part in bytes.split(|b| *b == 0).filter(|p| !p.is_empty()) {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&String::from_utf8_lossy(part));
        if text.len() >= MAX {
            // Arguments may be non-ASCII (or lossy U+FFFD): never split one.
            text.truncate(text.floor_char_boundary(MAX));
            break;
        }
    }
    text
}

/// Detailed process table for Quartz (Task Manager) and the usage panel. Reuses scratch buffers
/// across `/proc` entries and only opens `/proc/<pid>/io` for the current
/// user's processes (avoiding hundreds of guaranteed `EACCES` syscalls).
pub fn detailed_processes() -> io::Result<Vec<ProcessInfo>> {
    const MAX_PROCESSES: usize = 4096;
    let my_uid = super::process::user_id();
    let mut list = Vec::with_capacity(256);
    let mut status_buf = String::with_capacity(2048);
    let mut stat_buf = String::with_capacity(512);
    let mut io_buf = String::with_capacity(256);
    let mut rollup_buf = String::with_capacity(1024);
    let mut cgroup_buf = String::with_capacity(128);
    let mut cmd_bytes = Vec::with_capacity(256);

    for entry in std::fs::read_dir("/proc")?
        .flatten()
        .take(MAX_PROCESSES * 2)
    {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let path = entry.path();
        if read_into_string(&path.join("status"), &mut status_buf).is_err() {
            continue;
        }
        let field = |key: &str| status_buf.lines().find_map(|line| line.strip_prefix(key));
        // Skip kernel threads (no VmRSS).
        if field("VmRSS:").is_none() {
            continue;
        }
        let uid = field("Uid:")
            .and_then(|uids| uids.split_whitespace().next())
            .and_then(|u| u.parse::<u32>().ok())
            .unwrap_or(0);
        // Other users' smaps_rollup is unreadable: skip the failing open.
        let rollup =
            uid == my_uid && read_into_string(&path.join("smaps_rollup"), &mut rollup_buf).is_ok();
        let Some(memory_kib) =
            crate::system::parse_private_kib(rollup.then_some(rollup_buf.as_str()), &status_buf)
        else {
            continue;
        };
        let gpu_kib = if uid == my_uid {
            process_gpu_kib(&path, &mut cgroup_buf)
        } else {
            0
        };
        let cgroup = if read_into_string(&path.join("cgroup"), &mut cgroup_buf).is_ok() {
            parse_cgroup_path(&cgroup_buf).unwrap_or("").to_owned()
        } else {
            String::new()
        };
        if read_into_string(&path.join("stat"), &mut stat_buf).is_err() {
            continue;
        }
        let Some(crate::system::ProcessStat {
            name,
            state,
            ppid,
            cpu_ticks,
            threads,
        }) = parse_process_stat(&stat_buf)
        else {
            continue;
        };

        let (cmdline, appimage_mount) =
            if read_into_bytes(&path.join("cmdline"), &mut cmd_bytes, 256).is_ok() {
                (
                    format_cmdline(&cmd_bytes),
                    is_appimage_fuse_helper(&cmd_bytes),
                )
            } else {
                (String::new(), false)
            };

        let (read_bytes, write_bytes) =
            if uid == my_uid && read_into_string(&path.join("io"), &mut io_buf).is_ok() {
                let mut r = 0;
                let mut w = 0;
                for line in io_buf.lines() {
                    if let Some(rest) = line.strip_prefix("read_bytes:") {
                        r = rest.trim().parse().unwrap_or(0);
                    } else if let Some(rest) = line.strip_prefix("write_bytes:") {
                        w = rest.trim().parse().unwrap_or(0);
                    }
                }
                (r, w)
            } else {
                (0, 0)
            };

        list.push(ProcessInfo {
            pid,
            ppid,
            uid,
            name,
            cmdline,
            state,
            cpu_ticks,
            memory_kib,
            threads,
            read_bytes,
            write_bytes,
            cgroup,
            appimage_mount,
            gpu_kib,
        });
        if list.len() == MAX_PROCESSES {
            break;
        }
    }
    Ok(list)
}

/// GPU memory of the process at `/proc/<pid>` (`path`), from the fdinfo of
/// its open `/dev/dri` descriptors; connections opened more than once
/// (the same client id) count once. `buf` is scratch.
fn process_gpu_kib(path: &Path, buf: &mut String) -> u64 {
    let Ok(fds) = std::fs::read_dir(path.join("fd")) else {
        return 0;
    };
    let mut clients: Vec<(u64, u64)> = Vec::new();
    for fd in fds.flatten() {
        let is_gpu =
            std::fs::read_link(fd.path()).is_ok_and(|target| target.starts_with("/dev/dri/"));
        if !is_gpu || read_into_string(&path.join("fdinfo").join(fd.file_name()), buf).is_err() {
            continue;
        }
        if let Some((client, kib)) = crate::system::drm_client_gpu_kib(buf)
            && !clients.iter().any(|(seen, _)| *seen == client)
        {
            clients.push((client, kib));
        }
    }
    clients.iter().map(|(_, kib)| kib).sum()
}

pub fn gpu_memory_kib() -> io::Result<u64> {
    let uid = super::process::user_id().to_string();
    let mut status = String::with_capacity(2048);
    let mut scratch = String::with_capacity(512);
    let mut total = 0;
    for entry in std::fs::read_dir("/proc")?.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_none_or(|name| name.parse::<u32>().is_err())
        {
            continue;
        }
        let path = entry.path();
        let own = read_into_string(&path.join("status"), &mut status).is_ok()
            && status
                .lines()
                .find_map(|line| line.strip_prefix("Uid:"))
                .and_then(|uids| uids.split_whitespace().next())
                == Some(uid.as_str());
        if own {
            total += process_gpu_kib(&path, &mut scratch);
        }
    }
    Ok(total)
}

pub fn cgroup_usage(cgroup: &str) -> io::Result<CgroupUsage> {
    /// Deepest child cgroup visited below `cgroup`.
    const MAX_DEPTH: usize = 8;
    if cgroup.split('/').any(|part| part == "..") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let root = Path::new("/sys/fs/cgroup").join(cgroup.trim_start_matches('/'));
    let stat = std::fs::read_to_string(root.join("memory.stat"))?;
    let private_kib = parse_cgroup_private_kib(&stat).ok_or_else(|| invalid("memory.stat"))?;
    // Processes of the whole subtree: services such as systemd-udevd put
    // their processes in child groups without memory accounting of their own.
    let mut pids = Vec::new();
    let mut pending = vec![(root, 0)];
    while let Some((directory, depth)) = pending.pop() {
        if let Ok(procs) = std::fs::read_to_string(directory.join("cgroup.procs")) {
            pids.extend(
                procs
                    .lines()
                    .filter_map(|line| line.trim().parse::<u32>().ok()),
            );
        }
        if depth < MAX_DEPTH
            && let Ok(entries) = std::fs::read_dir(&directory)
        {
            pending.extend(
                entries
                    .flatten()
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    .map(|entry| (entry.path(), depth + 1)),
            );
        }
    }
    Ok(CgroupUsage { private_kib, pids })
}

pub fn disk_stats() -> io::Result<Vec<DiskStat>> {
    Ok(parse_disk_stats(&std::fs::read_to_string(
        "/proc/diskstats",
    )?))
}

pub fn net_stats() -> io::Result<Vec<NetStat>> {
    Ok(parse_net_stats(&std::fs::read_to_string("/proc/net/dev")?))
}

fn read_u64_file(path: &Path) -> Option<u64> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

fn read_i32_file(path: &Path) -> Option<i32> {
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Resolves and caches PCI GPU names so the ~1.5 MB `pci.ids` database is
/// scanned at most once per `(vendor, device)` pair across the app's lifetime.
fn resolve_gpu_name(driver: &str, pci_id: Option<&PciId>) -> String {
    static PCI_CACHE: OnceLock<Mutex<HashMap<PciId, String>>> = OnceLock::new();
    if let Some(key) = pci_id {
        let cache = PCI_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(guard) = cache.lock()
            && let Some(cached) = guard.get(key)
        {
            return cached.clone();
        }
        let PciId {
            vendor: ven,
            device: dev,
        } = key;
        let mut resolved = None;
        for path in ["/usr/share/hwdata/pci.ids", "/usr/share/misc/pci.ids"] {
            if let Ok(text) = std::fs::read_to_string(path)
                && let Some(name) = lookup_pci_name(&text, ven, dev)
            {
                resolved = Some(name);
                break;
            }
        }
        let name = resolved.unwrap_or_else(|| {
            let vendor_label = match ven.as_str() {
                "8086" => "Intel Graphics",
                "1002" => "AMD Radeon Graphics",
                "10de" => "NVIDIA Graphics",
                "1af4" => "Virtio GPU",
                _ => "GPU",
            };
            format!("{vendor_label} ({ven}:{dev})")
        });
        if let Ok(mut guard) = cache.lock()
            && guard.len() < 32
        {
            guard.insert(key.clone(), name.clone());
        }
        return name;
    }
    if driver.is_empty() {
        "GPU".into()
    } else {
        format!("GPU ({driver})")
    }
}

/// Discovers DRM GPUs under `/sys/class/drm/card[0-9]*` and reads driver
/// telemetry (Intel `i915`/`xe` RC6 residency & clocks, AMD `amdgpu` busy %,
/// VRAM, and hwmon temperature).
pub fn gpu_stats() -> io::Result<Vec<GpuStat>> {
    let mut cards: Vec<(String, std::path::PathBuf)> = Vec::new();
    for entry in std::fs::read_dir("/sys/class/drm")?.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if let Some(rest) = name.strip_prefix("card")
            && !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_digit())
        {
            cards.push((name, entry.path()));
        }
    }
    cards.sort_by(|a, b| a.0.cmp(&b.0));

    let mut out = Vec::new();
    for (card, path) in cards.into_iter().take(8) {
        let dev = path.join("device");
        let uevent = std::fs::read_to_string(dev.join("uevent")).unwrap_or_default();
        let DrmUevent {
            driver,
            pci_id,
            pci_slot,
        } = parse_drm_uevent(&uevent);
        let name = resolve_gpu_name(&driver, pci_id.as_ref());

        // AMD amdgpu exposes gpu_busy_percent directly.
        let busy_percent = read_u64_file(&dev.join("gpu_busy_percent")).map(|v| v.min(100) as u8);

        // Intel i915 exposes cumulative RC6 idle residency in ms.
        let idle_residency_ms = read_u64_file(&path.join("gt/gt0/rc6_residency_ms"))
            .or_else(|| read_u64_file(&path.join("power/rc6_residency_ms")));

        // Clock frequency in MHz (Intel i915 / xe).
        let freq_mhz = read_u64_file(&path.join("gt_act_freq_mhz"))
            .or_else(|| read_u64_file(&path.join("gt_cur_freq_mhz")))
            .or_else(|| read_u64_file(&path.join("gt/gt0/rps_act_freq_mhz")))
            .map(|v| v as u32);
        let max_freq_mhz = read_u64_file(&path.join("gt_max_freq_mhz"))
            .or_else(|| read_u64_file(&path.join("gt_RP0_freq_mhz")))
            .or_else(|| read_u64_file(&path.join("gt/gt0/rps_max_freq_mhz")))
            .map(|v| v as u32);

        // Dedicated VRAM (AMD amdgpu).
        let vram_used_bytes = read_u64_file(&dev.join("mem_info_vram_used"));
        let vram_total_bytes = read_u64_file(&dev.join("mem_info_vram_total"));

        // Temperature from device/hwmon/hwmon*/temp1_input (millidegrees C).
        let mut temp_c = None;
        if let Ok(hwmons) = std::fs::read_dir(dev.join("hwmon")) {
            for hw in hwmons.flatten().take(4) {
                if let Some(mc) = read_i32_file(&hw.path().join("temp1_input")) {
                    temp_c = Some(mc / 1000);
                    break;
                }
            }
        }

        out.push(GpuStat {
            card,
            name,
            driver,
            pci_slot,
            busy_percent,
            idle_residency_ms,
            freq_mhz,
            max_freq_mhz,
            vram_used_bytes,
            vram_total_bytes,
            temp_c,
        });
    }
    Ok(out)
}

/// Reads system power draw, battery energy, AC state, and optional RAPL package
/// energy counter from `/sys/class/power_supply` and `/sys/class/powercap`.
pub fn power_stats() -> io::Result<PowerStat> {
    let mut stat = PowerStat::default();
    if let Ok(entries) = std::fs::read_dir("/sys/class/power_supply") {
        for entry in entries.flatten().take(16) {
            let path = entry.path();
            let kind = std::fs::read_to_string(path.join("type"))
                .unwrap_or_default()
                .trim()
                .to_owned();
            if kind == "Mains" {
                if read_u64_file(&path.join("online")) == Some(1) {
                    stat.ac_online = true;
                }
                continue;
            }
            if kind != "Battery" || stat.battery_percent.is_some() {
                continue;
            }
            stat.battery_percent = read_u64_file(&path.join("capacity")).map(|c| c.min(100) as u8);
            stat.status = std::fs::read_to_string(path.join("status"))
                .unwrap_or_default()
                .trim()
                .to_owned();
            if stat.status == "Charging" || stat.status == "Full" {
                stat.ac_online = true;
            }
            let voltage_uv = read_u64_file(&path.join("voltage_now"));
            stat.voltage_mv = voltage_uv.map(|uv| (uv / 1000) as u32);

            // power_now is in microwatts; fall back to current_now (µA) * voltage_now (µV).
            let power_uw = read_u64_file(&path.join("power_now")).or_else(|| {
                let ua = read_u64_file(&path.join("current_now"))?;
                let uv = voltage_uv?;
                Some(ua.saturating_mul(uv) / 1_000_000)
            });
            stat.power_mw = power_uw.map(|uw| (uw / 1000) as u32);

            // energy_* is in µWh; fall back to charge_* (µAh) * voltage_now (µV).
            let energy_from = |energy_file: &str, charge_file: &str| {
                read_u64_file(&path.join(energy_file))
                    .or_else(|| {
                        let uah = read_u64_file(&path.join(charge_file))?;
                        let uv = voltage_uv?;
                        Some(uah.saturating_mul(uv) / 1_000_000)
                    })
                    .map(|uwh| (uwh / 1000) as u32)
            };
            stat.energy_now_mwh = energy_from("energy_now", "charge_now");
            stat.energy_full_mwh = energy_from("energy_full", "charge_full");
            stat.energy_design_mwh = energy_from("energy_full_design", "charge_full_design");
        }
    }

    if stat.status.is_empty() {
        stat.status = if stat.ac_online {
            "AC Power".into()
        } else {
            "Unknown".into()
        };
    }

    // Optional Intel/AMD RAPL package energy counter (µJ).
    stat.rapl_package_uj = read_u64_file(Path::new("/sys/class/powercap/intel-rapl:0/energy_uj"));

    Ok(stat)
}

struct StaticHostInfo {
    cpu_model: String,
    cpu_cores: u32,
    cpu_max_freq_mhz: Option<u32>,
    kernel_version: String,
}

/// The highest `cpuinfo_max_freq` among the cpufreq policies in `dir`. Hybrid
/// processors have a different limit for each core type.
fn max_cpu_freq_mhz(dir: &Path) -> Option<u32> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|policy| read_u64_file(&policy.path().join("cpuinfo_max_freq")))
        .max()
        .map(|khz| (khz / 1000) as u32)
}

fn static_host_info() -> &'static StaticHostInfo {
    static INFO: OnceLock<StaticHostInfo> = OnceLock::new();
    INFO.get_or_init(|| {
        let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
        let crate::system::CpuInfo {
            model: cpu_model,
            cores: cpu_cores,
            ..
        } = parse_cpuinfo(&cpuinfo);
        let kernel_version = std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .unwrap_or_default()
            .trim()
            .to_owned();
        StaticHostInfo {
            cpu_model: if cpu_model.is_empty() {
                "Unknown processor".into()
            } else {
                cpu_model
            },
            cpu_cores,
            cpu_max_freq_mhz: max_cpu_freq_mhz(Path::new("/sys/devices/system/cpu/cpufreq")),
            kernel_version,
        }
    })
}

pub fn system_summary() -> io::Result<SystemSummary> {
    let host = static_host_info();
    // Prefer the tiny sysfs frequency file over re-parsing all of /proc/cpuinfo.
    let cpu_freq_mhz = read_u64_file(Path::new(
        "/sys/devices/system/cpu/cpu0/cpufreq/scaling_cur_freq",
    ))
    .map(|khz| (khz / 1000) as u32)
    .or_else(|| {
        let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").ok()?;
        parse_cpuinfo(&cpuinfo).mhz
    });
    let uptime_secs = std::fs::read_to_string("/proc/uptime")
        .ok()
        .map_or(0, |s| parse_uptime(&s));
    let load_avg = std::fs::read_to_string("/proc/loadavg")
        .ok()
        .map_or([0.0; 3], |s| parse_loadavg(&s));
    let counters = std::fs::read_to_string("/proc/stat")
        .ok()
        .map(|s| parse_stat_counters(&s))
        .unwrap_or_default();
    Ok(SystemSummary {
        cpu_model: host.cpu_model.clone(),
        cpu_cores: host.cpu_cores,
        cpu_freq_mhz,
        cpu_max_freq_mhz: host.cpu_max_freq_mhz,
        uptime_secs,
        load_avg,
        context_switches: counters.context_switches,
        processes_created: counters.processes_created,
        kernel_version: host.kernel_version.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::{format_cmdline, is_appimage_fuse_helper, max_cpu_freq_mhz};

    #[test]
    fn max_cpu_freq_is_the_fastest_policy() {
        let dir = std::env::temp_dir().join(format!("crystal-cpufreq-{}", std::process::id()));
        assert_eq!(max_cpu_freq_mhz(&dir), None);
        for (policy, khz) in [("policy0", "4700000\n"), ("policy4", "3500000\n")] {
            std::fs::create_dir_all(dir.join(policy)).unwrap();
            std::fs::write(dir.join(policy).join("cpuinfo_max_freq"), khz).unwrap();
        }
        // A policy without the file is skipped.
        std::fs::create_dir_all(dir.join("policy8")).unwrap();
        assert_eq!(max_cpu_freq_mhz(&dir), Some(4700));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cmdline_is_joined_and_cut_on_a_char_boundary() {
        assert_eq!(format_cmdline(b"sleep\0five\0\0"), "sleep five");
        assert_eq!(format_cmdline(b""), "");
        // 239 ASCII bytes then a two-byte character straddling byte 240.
        let mut long = vec![b'a'; 239];
        long.extend_from_slice("é tail".as_bytes());
        let text = format_cmdline(&long);
        assert_eq!(text.len(), 239);
        // Invalid UTF-8 becomes a three-byte U+FFFD across the limit.
        let mut lossy = vec![b'b'; 238];
        lossy.push(0xff);
        assert_eq!(format_cmdline(&lossy).len(), 238);
    }

    #[test]
    fn detects_appimage_fuse_helpers_without_matching_payloads() {
        assert!(is_appimage_fuse_helper(
            b"/home/user/Desktop/T3-Code-x86_64.AppImage\0"
        ));
        assert!(is_appimage_fuse_helper(b"./Obsidian-1.5.appimage\0"));
        assert!(!is_appimage_fuse_helper(
            b"/tmp/.mount_T3-CodknlLDl/t3code\0--type=renderer\0"
        ));
        assert!(!is_appimage_fuse_helper(b"/usr/bin/firefox\0"));
    }
}
