use crate::system::{
    CgroupUsage, CpuTimes, DetailedMemory, DiskStat, DrmUevent, GpuStat, Memory, NetStat, PciId,
    PowerStat, ProcessInfo, ProcessUsage, SystemSummary, lookup_pci_name, parse_cgroup_path,
    parse_cgroup_private_kib, parse_cpu_times, parse_cpuinfo, parse_detailed_memory,
    parse_disk_stats, parse_drm_uevent, parse_loadavg, parse_memory, parse_net_stats,
    parse_per_cpu_times, parse_process_stat, parse_stat_counters, parse_uptime,
};
use std::collections::{HashMap, HashSet};
use std::io::{self, Read};
use std::path::Path;
use std::sync::{Mutex, OnceLock};

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("unreadable {what}"))
}

/// Reads a small procfs/sysfs text file into a reusable `String` buffer without
/// reallocating on every call.
fn read_into_string(path: &Path, buf: &mut String) -> io::Result<()> {
    /// More than any file sampled here holds.
    const MAX: u64 = 1 << 20;
    buf.clear();
    // `take` also spares `File`'s size and position queries, which `/proc`
    // answers with nothing useful.
    std::fs::File::open(path)?.take(MAX).read_to_string(buf)?;
    Ok(())
}

/// Longer than any `/proc/<pid>` file read here.
const PROC_FILE: usize = 16 << 10;

/// Reads a `/proc/<pid>` file. The kernel hands such a file over whole in
/// one read when the buffer has room, so there is no second read to find
/// its end.
fn read_proc<'a>(path: &Path, buf: &'a mut [u8]) -> io::Result<&'a [u8]> {
    let read = std::fs::File::open(path)?.read(buf)?;
    Ok(&buf[..read])
}

/// [`read_proc`] of a file that is text.
fn read_proc_text<'a>(path: &Path, buf: &'a mut [u8]) -> io::Result<&'a str> {
    std::str::from_utf8(read_proc(path, buf)?).map_err(|_| invalid("process file"))
}

pub fn cpu_times() -> io::Result<CpuTimes> {
    parse_cpu_times(&std::fs::read_to_string("/proc/stat")?).ok_or_else(|| invalid("/proc/stat"))
}

pub fn per_cpu_times() -> io::Result<Vec<CpuTimes>> {
    Ok(parse_per_cpu_times(&std::fs::read_to_string("/proc/stat")?))
}

/// `(cpu_index, cpuinfo_max_freq_khz)` for each logical CPU with cpufreq.
/// Cached until the set of online CPUs (one small sysfs read) changes, so a
/// CPU hot-plugged in or out is picked up at the next sample.
fn cpu_max_freqs() -> Vec<(usize, u64)> {
    /// The online-CPU list the cache was built for, and the frequencies.
    type Cache = Option<(String, Vec<(usize, u64)>)>;
    static MAX_FREQS: Mutex<Cache> = Mutex::new(None);
    let online = std::fs::read_to_string("/sys/devices/system/cpu/online").unwrap_or_default();
    let Ok(mut cache) = MAX_FREQS.lock() else {
        return scan_cpu_max_freqs();
    };
    match &*cache {
        Some((seen, cpus)) if *seen == online => cpus.clone(),
        _ => {
            let cpus = scan_cpu_max_freqs();
            *cache = Some((online, cpus.clone()));
            cpus
        }
    }
}

fn scan_cpu_max_freqs() -> Vec<(usize, u64)> {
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
    for &(index, max_khz) in &cpus {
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
    for &(index, max_khz) in &cpus {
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

/// Most processes a sample lists.
const MAX_PROCESSES: usize = 4096;

/// Each `/proc/<pid>` directory and its pid, from at most twice
/// [`MAX_PROCESSES`] entries.
fn proc_dirs() -> io::Result<impl Iterator<Item = (u32, std::path::PathBuf)>> {
    Ok(std::fs::read_dir("/proc")?
        .flatten()
        .take(MAX_PROCESSES * 2)
        .filter_map(|entry| {
            let pid = entry.file_name().to_str()?.parse().ok()?;
            Some((pid, entry.path()))
        }))
}

/// Samples between forced `smaps_rollup` reads of a process whose resident
/// memory did not change (its proportional share still moves when a
/// process sharing its pages exits).
const ROLLUP_MAX_AGE: u32 = 30;

/// A process's last `smaps_rollup` result and the resident anonymous and
/// shared memory `status` showed then.
#[derive(Clone, Copy)]
struct Rollup {
    resident: (u64, u64),
    private_kib: u64,
    /// The process's [`Known::samples`] then.
    at: u32,
}

impl Rollup {
    fn is_old(&self, samples: u32) -> bool {
        samples.wrapping_sub(self.at) >= ROLLUP_MAX_AGE
    }
}

/// Private memory of one own process (see `parse_private_kib`).
/// `smaps_rollup` walks every mapping under the process's mmap lock, so it
/// is read only when `status` (cheap) shows the resident memory moved by a
/// sixteenth or more, or every [`ROLLUP_MAX_AGE`] samples. Smaller changes
/// are added to the last result: pages a running process gains or drops are
/// nearly always its own.
fn own_private_kib(
    path: &Path,
    status: &str,
    buf: &mut [u8],
    last: &mut Option<Rollup>,
    samples: u32,
) -> Option<u64> {
    let kib = |key: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .and_then(|value| value.split_whitespace().next()?.parse::<u64>().ok())
            .unwrap_or(0)
    };
    let resident = (kib("RssAnon:"), kib("RssShmem:"));
    let total = |(anon, shared): (u64, u64)| anon.saturating_add(shared);
    if let Some(rollup) = last
        && total(resident).abs_diff(total(rollup.resident)) <= total(rollup.resident) / 16
        && !rollup.is_old(samples)
    {
        return Some(
            rollup
                .private_kib
                .saturating_add(total(resident))
                .saturating_sub(total(rollup.resident)),
        );
    }
    let read = read_proc_text(&path.join("smaps_rollup"), buf).ok();
    let private_kib = crate::system::parse_private_kib(read, status)?;
    *last = read.map(|_| Rollup {
        resident,
        private_kib,
        at: samples,
    });
    Some(private_kib)
}

/// What the last walk found of one process. Most processes do nothing from
/// one sample to the next, which their `stat` shows; nothing else of them is
/// read then.
struct Known {
    stat: crate::system::ProcessStat,
    /// Walks this process was in.
    samples: u32,
    uid: u32,
    memory_kib: u64,
    rollup: Option<Rollup>,
    /// The start of `cmdline` (at most [`MAX_CMDLINE`] bytes).
    cmdline: Box<[u8]>,
}

const MAX_CMDLINE: usize = 256;

impl Known {
    /// Samples a new process is read in full: programs open the GPU, and
    /// service managers move them to their cgroup, right after starting.
    const SETTLING: u32 = 5;
    /// Samples between full reads after that.
    const REFRESH: u32 = 10;
    /// Clock ticks (hundredths of a second) after which a process first seen
    /// now is past its start.
    const SETTLED: u64 = 1000;

    /// Whether process `pid` is read in full in its sample number
    /// `samples`. Different pids are due in different samples, so the cost
    /// is spread out.
    fn due(samples: u32, pid: u32) -> bool {
        samples < Self::SETTLING || samples.wrapping_add(pid).is_multiple_of(Self::REFRESH)
    }
}

/// The last walk's [`Known`]s by pid. Rebuilt on every walk from the
/// processes it saw, so it holds at most [`MAX_PROCESSES`] entries.
static KNOWN: Mutex<Option<HashMap<u32, Known>>> = Mutex::new(None);

/// Clock ticks since the computer started.
fn uptime_ticks() -> u64 {
    std::fs::read_to_string("/proc/uptime").map_or(0, |text| parse_uptime(&text) * 100)
}

/// One process a [`walk_processes`] visits.
struct Proc<'a> {
    pid: u32,
    /// `/proc/<pid>`.
    path: &'a Path,
    /// Real user id.
    uid: u32,
    /// Whether [`Proc::uid`] is the calling user's.
    own: bool,
    /// Read again what rarely changes.
    full: bool,
    /// It has not run since the last walk.
    quiet: bool,
    memory_kib: u64,
    stat: &'a crate::system::ProcessStat,
    /// The start of `cmdline`; empty when unreadable.
    cmdline: &'a [u8],
}

/// Pids that were kernel threads at the last walk, and how many walks there
/// were. Most of `/proc` is kernel threads, which stay that for life, so each
/// is looked at again only every [`Known::REFRESH`] walks (its pid could
/// name a program by then). Rebuilt on every walk from the pids it saw.
#[derive(Default)]
struct KernelThreads {
    pids: HashSet<u32>,
    walks: u32,
}

impl KernelThreads {
    /// Whether `pid` can be passed over in this walk.
    fn skip(&self, pid: u32) -> bool {
        self.pids.contains(&pid) && !self.walks.wrapping_add(pid).is_multiple_of(Known::REFRESH)
    }
}

static KERNEL_THREADS: Mutex<Option<KernelThreads>> = Mutex::new(None);

/// Walks `/proc` and collects what `each` makes of every process that has
/// memory (not a kernel thread); with `own_only`, only the calling user's.
/// Bounded: a walk never reads more than `MAX_PROCESSES` entries, and
/// processes that exit mid-scan are skipped. Scratch buffers are reused
/// across entries.
fn walk_processes<T>(
    own_only: bool,
    mut each: impl FnMut(Proc<'_>) -> Option<T>,
) -> io::Result<Vec<T>> {
    let my_uid = super::process::user_id();
    let mut list = Vec::new();
    let mut buf = vec![0; PROC_FILE];
    let mut rollup_buf = vec![0; PROC_FILE];
    let mut last = KNOWN
        .lock()
        .ok()
        .and_then(|mut known| known.take())
        .unwrap_or_default();
    let mut next = HashMap::with_capacity(last.len());
    let mut uptime = None;
    let known = KERNEL_THREADS
        .lock()
        .ok()
        .and_then(|mut known| known.take())
        .unwrap_or_default();
    let mut kernel = KernelThreads {
        pids: HashSet::with_capacity(known.pids.len()),
        walks: known.walks.wrapping_add(1),
    };

    for (pid, path) in proc_dirs()? {
        if known.skip(pid) {
            kernel.pids.insert(pid);
            continue;
        }
        let Some(stat) = read_proc_text(&path.join("stat"), &mut buf)
            .ok()
            .and_then(parse_process_stat)
        else {
            continue;
        };
        let last = last
            .remove(&pid)
            .filter(|last| last.stat.start_ticks == stat.start_ticks);
        let samples = match &last {
            Some(last) => last.samples.wrapping_add(1),
            None => {
                let uptime = *uptime.get_or_insert_with(uptime_ticks);
                if stat.start_ticks + Known::SETTLED < uptime {
                    Known::SETTLING
                } else {
                    0
                }
            }
        };
        let full = last.is_none() || Known::due(samples, pid);
        let quiet = !full
            && last.as_ref().is_some_and(|last| {
                last.stat.cpu_ticks == stat.cpu_ticks
                    && last.stat.resident_pages == stat.resident_pages
                    && last.stat.name == stat.name
            });
        let (uid, memory_kib, rollup) = match &last {
            Some(last) if quiet => (last.uid, last.memory_kib, last.rollup),
            _ => {
                let Ok(status) = read_proc_text(&path.join("status"), &mut buf) else {
                    continue;
                };
                let field = |key: &str| status.lines().find_map(|line| line.strip_prefix(key));
                // Kernel threads have no VmRSS line.
                if field("VmRSS:").is_none() {
                    kernel.pids.insert(pid);
                    continue;
                }
                // Real UID first.
                let uid = field("Uid:")
                    .and_then(|uids| uids.split_whitespace().next())
                    .and_then(|u| u.parse::<u32>().ok())
                    .unwrap_or(0);
                let mut rollup = last.as_ref().and_then(|last| last.rollup);
                // Other users' smaps_rollup is unreadable: skip the failing open.
                let memory_kib = if uid == my_uid {
                    own_private_kib(&path, status, &mut rollup_buf, &mut rollup, samples)
                } else {
                    crate::system::parse_private_kib(None, status)
                };
                let Some(memory_kib) = memory_kib else {
                    continue;
                };
                (uid, memory_kib, rollup)
            }
        };
        let cmdline = match last {
            Some(last) if !full && last.stat.name == stat.name => last.cmdline,
            _ => read_proc(&path.join("cmdline"), &mut buf[..MAX_CMDLINE])
                .unwrap_or_default()
                .into(),
        };
        let own = uid == my_uid;
        let now = Known {
            stat,
            samples,
            uid,
            memory_kib,
            rollup,
            cmdline,
        };
        if own || !own_only {
            list.extend(each(Proc {
                pid,
                path: &path,
                uid,
                own,
                full,
                quiet,
                memory_kib,
                stat: &now.stat,
                cmdline: &now.cmdline,
            }));
        }
        next.insert(pid, now);
        if list.len() == MAX_PROCESSES {
            break;
        }
    }
    if let Ok(mut known) = KNOWN.lock() {
        *known = Some(next);
    }
    if let Ok(mut known) = KERNEL_THREADS.lock() {
        *known = Some(kernel);
    }
    Ok(list)
}

/// The calling user's processes, without AppImage FUSE mount helpers (so
/// the mount daemon is not listed as a standalone running app in the
/// system tray usage panel).
pub fn processes() -> io::Result<Vec<ProcessUsage>> {
    walk_processes(true, |p| {
        (!is_appimage_fuse_helper(p.cmdline)).then_some(ProcessUsage {
            pid: p.pid,
            name: p.stat.name.clone(),
            cpu_ticks: p.stat.cpu_ticks,
            memory_kib: p.memory_kib,
        })
    })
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

/// Detailed process table for Quartz (Task Manager) and the usage panel.
/// Only opens `/proc/<pid>/io` and the descriptor table for the current
/// user's processes (avoiding hundreds of guaranteed `EACCES` syscalls).
pub fn detailed_processes() -> io::Result<Vec<ProcessInfo>> {
    let mut buf = vec![0; PROC_FILE];
    let mut own_gpu_kib = 0;
    let mut last = FACTS
        .lock()
        .ok()
        .and_then(|mut facts| facts.take())
        .unwrap_or_default();
    let mut next = HashMap::with_capacity(last.len());

    let list = walk_processes(false, |p| {
        let known = last
            .remove(&p.pid)
            .filter(|facts| facts.start_ticks == p.stat.start_ticks);
        let new = known.is_none();
        let mut facts = known.unwrap_or_default();
        facts.start_ticks = p.stat.start_ticks;
        if new || p.full {
            // One that has not run since has opened nothing.
            if p.own && (new || facts.listed_ticks != p.stat.cpu_ticks) {
                find_gpu_fds(p.path, &mut facts.gpu_fds);
                facts.listed_ticks = p.stat.cpu_ticks;
            }
            facts.cgroup.clear();
            if let Ok(cgroup) = read_proc_text(&p.path.join("cgroup"), &mut buf) {
                facts
                    .cgroup
                    .push_str(parse_cgroup_path(cgroup).unwrap_or(""));
            }
        }
        if new || !p.quiet {
            facts.gpu_kib = gpu_fds_kib(p.path, &facts.gpu_fds, &mut buf);
            if p.own
                && let Ok(io) = read_proc_text(&p.path.join("io"), &mut buf)
            {
                let field = |key: &str| {
                    io.lines()
                        .find_map(|line| line.strip_prefix(key))
                        .and_then(|value| value.trim().parse().ok())
                        .unwrap_or(0)
                };
                facts.io_bytes = (field("read_bytes:"), field("write_bytes:"));
            }
        }
        let gpu_kib = facts.gpu_kib;
        own_gpu_kib += gpu_kib;
        let cgroup = facts.cgroup.clone();
        let (read_bytes, write_bytes) = facts.io_bytes;
        next.insert(p.pid, facts);
        let crate::system::ProcessStat {
            name,
            state,
            ppid,
            cpu_ticks,
            threads,
            start_ticks,
            resident_pages: _,
        } = p.stat.clone();
        Some(ProcessInfo {
            pid: p.pid,
            ppid,
            uid: p.uid,
            name,
            cmdline: format_cmdline(p.cmdline),
            state,
            cpu_ticks,
            memory_kib: p.memory_kib,
            threads,
            read_bytes,
            write_bytes,
            cgroup,
            appimage_mount: is_appimage_fuse_helper(p.cmdline),
            gpu_kib,
            start_ticks,
        })
    })?;
    if let Ok(mut facts) = FACTS.lock() {
        *facts = Some(next);
    }
    if let Ok(mut last) = LAST_GPU_KIB.lock() {
        *last = Some((std::time::Instant::now(), own_gpu_kib));
    }
    Ok(list)
}

/// Descriptors of one process checked for a `/dev/dri` node. They are
/// listed in ascending order and GPU nodes are opened at start-up, so a
/// browser with thousands of sockets and files costs at most this many
/// `readlink`s.
const MAX_FDS_SCANNED: usize = 512;

/// How long [`gpu_memory_kib`] reuses the total the last
/// [`detailed_processes`] found, instead of reading every descriptor of
/// every process again.
const GPU_TOTAL_REUSE: std::time::Duration = std::time::Duration::from_millis(900);

/// When the last [`detailed_processes`] ran and the GPU memory of the
/// user's processes it found.
static LAST_GPU_KIB: Mutex<Option<(std::time::Instant, u64)>> = Mutex::new(None);

/// What the last [`detailed_processes`] found of one process: listing every
/// open file of every process to find the few GPU connections costs more
/// than all the rest.
#[derive(Default)]
struct Facts {
    /// Tells a reused pid apart.
    start_ticks: u64,
    cgroup: String,
    /// Descriptors open on a `/dev/dri` node, listed when the process had
    /// used this much CPU time.
    gpu_fds: Vec<u32>,
    listed_ticks: u64,
    gpu_kib: u64,
    /// Bytes read from and written to disks.
    io_bytes: (u64, u64),
}

/// The last sample's [`Facts`] by pid. Rebuilt on every sample from the
/// processes it saw, so it holds at most [`MAX_PROCESSES`] entries.
static FACTS: Mutex<Option<HashMap<u32, Facts>>> = Mutex::new(None);

/// Lists the descriptors the process at `/proc/<pid>` (`path`) has open on
/// a `/dev/dri` node.
fn find_gpu_fds(path: &Path, found: &mut Vec<u32>) {
    found.clear();
    let Ok(fds) = std::fs::read_dir(path.join("fd")) else {
        return;
    };
    for fd in fds.flatten().take(MAX_FDS_SCANNED) {
        if std::fs::read_link(fd.path()).is_ok_and(|target| target.starts_with("/dev/dri/"))
            && let Some(number) = fd.file_name().to_str().and_then(|name| name.parse().ok())
        {
            found.push(number);
        }
    }
}

/// GPU memory behind descriptors `fds` of the process at `/proc/<pid>`
/// (`path`), from their fdinfo; connections opened more than once (the same
/// client id) count once, and descriptors since closed or reused for
/// something else not at all. `buf` is scratch.
fn gpu_fds_kib(path: &Path, fds: &[u32], buf: &mut [u8]) -> u64 {
    let mut clients: Vec<(u64, u64)> = Vec::new();
    for fd in fds {
        let Ok(info) = read_proc_text(&path.join(format!("fdinfo/{fd}")), buf) else {
            continue;
        };
        if let Some((client, kib)) = crate::system::drm_client_gpu_kib(info)
            && !clients.iter().any(|(seen, _)| *seen == client)
        {
            clients.push((client, kib));
        }
    }
    clients.iter().map(|(_, kib)| kib).sum()
}

pub fn gpu_memory_kib() -> io::Result<u64> {
    if let Ok(last) = LAST_GPU_KIB.lock()
        && let Some((when, kib)) = *last
        && when.elapsed() < GPU_TOTAL_REUSE
    {
        return Ok(kib);
    }
    let uid = super::process::user_id().to_string();
    let mut status = String::with_capacity(2048);
    let mut scratch = vec![0; PROC_FILE];
    let mut fds = Vec::new();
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
            find_gpu_fds(&path, &mut fds);
            total += gpu_fds_kib(&path, &fds, &mut scratch);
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
    fn a_process_is_read_in_full_while_new_and_then_every_tenth_sample() {
        let due = |pid| {
            (0..100)
                .filter(|&samples| super::Known::due(samples, pid))
                .collect::<Vec<u32>>()
        };
        assert_eq!(due(3)[..7], [0, 1, 2, 3, 4, 7, 17]);
        assert_eq!(due(4)[..7], [0, 1, 2, 3, 4, 6, 16]);
        // This process: found now, and gone from the list with the process.
        let me = std::process::id();
        for _ in 0..2 {
            let list = super::detailed_processes().unwrap();
            let own = list.iter().find(|process| process.pid == me).unwrap();
            let cgroup = std::fs::read_to_string("/proc/self/cgroup").unwrap();
            assert_eq!(
                own.cgroup,
                super::parse_cgroup_path(&cgroup).unwrap_or_default()
            );
        }
    }

    #[test]
    fn smaps_rollup_is_read_again_only_when_resident_memory_changes() {
        use super::{ROLLUP_MAX_AGE, own_private_kib};
        let dir = std::env::temp_dir().join(format!("crystal-rollup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rollup = |anon: u64| {
            std::fs::write(dir.join("smaps_rollup"), format!("Pss_Anon: {anon} kB\n")).unwrap();
        };
        let status = |anon: u64| format!("VmRSS:\t9000 kB\nRssAnon:\t{anon} kB\nRssShmem:\t0 kB\n");
        let mut buf = [0; 256];
        let mut last = None;
        let mut sample = |anon: u64, samples: u32| {
            own_private_kib(&dir, &status(anon), &mut buf, &mut last, samples)
        };
        rollup(100);
        assert_eq!(sample(500, 5), Some(100));
        // Unchanged status: the rollup is not read again.
        rollup(200);
        assert_eq!(sample(500, 6), Some(100));
        // A small change is added, from the same base every time.
        assert_eq!(sample(520, 7), Some(120));
        assert_eq!(sample(490, 8), Some(90));
        // A large change: read again.
        assert_eq!(sample(600, 9), Some(200));
        // An old one is read again even when status stays the same.
        rollup(300);
        assert_eq!(sample(600, 8 + ROLLUP_MAX_AGE), Some(200));
        assert_eq!(sample(600, 9 + ROLLUP_MAX_AGE), Some(300));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn both_process_lists_include_this_process() {
        let me = std::process::id();
        let own = super::processes().unwrap();
        let mine = own.iter().find(|p| p.pid == me).expect("in processes()");
        assert!(mine.memory_kib > 0 && !mine.name.is_empty());
        let all = super::detailed_processes().unwrap();
        let mine = all.iter().find(|p| p.pid == me).expect("in detailed");
        assert_eq!(mine.uid, crate::linux::process::user_id());
        assert!(mine.memory_kib > 0 && mine.threads >= 1 && !mine.cmdline.is_empty());
        assert!(all.len() >= own.len());
    }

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
