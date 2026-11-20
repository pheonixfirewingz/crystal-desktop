use crate::system::{
    CpuTimes, Memory, ProcessUsage, parse_cpu_times, parse_memory, parse_process_stat,
};
use std::io;

/// `  1234 kB` as kibibytes.
fn kib(value: &str) -> Option<u64> {
    value.split_whitespace().next()?.parse().ok()
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("unreadable {what}"))
}

pub fn cpu_times() -> io::Result<CpuTimes> {
    parse_cpu_times(&std::fs::read_to_string("/proc/stat")?).ok_or_else(|| invalid("/proc/stat"))
}

pub fn memory() -> io::Result<Memory> {
    parse_memory(&std::fs::read_to_string("/proc/meminfo")?).ok_or_else(|| invalid("/proc/meminfo"))
}

/// The calling user's processes. Bounded: a sample never reads more than
/// `MAX_PROCESSES` entries, and processes that exit mid-scan are skipped.
pub fn processes() -> io::Result<Vec<ProcessUsage>> {
    const MAX_PROCESSES: usize = 4096;
    let uid = super::process::user_id().to_string();
    let mut list = Vec::new();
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
        let Ok(status) = std::fs::read_to_string(entry.path().join("status")) else {
            continue;
        };
        let field = |key: &str| status.lines().find_map(|line| line.strip_prefix(key));
        // Real UID first.
        if field("Uid:").and_then(|uids| uids.split_whitespace().next()) != Some(uid.as_str()) {
            continue;
        }
        // Kernel threads have no VmRSS line.
        let Some(resident_kib) = field("VmRSS:").and_then(kib) else {
            continue;
        };
        // Pss splits shared pages among their users; VmRSS counts them in
        // full for every process, which overstates multi-process apps.
        let memory_kib = std::fs::read_to_string(entry.path().join("smaps_rollup"))
            .ok()
            .and_then(|rollup| {
                rollup
                    .lines()
                    .find_map(|line| line.strip_prefix("Pss:"))
                    .and_then(kib)
            })
            .unwrap_or(resident_kib);
        let Some((name, cpu_ticks)) = std::fs::read_to_string(entry.path().join("stat"))
            .ok()
            .as_deref()
            .and_then(parse_process_stat)
        else {
            continue;
        };
        list.push(ProcessUsage {
            pid,
            name,
            cpu_ticks,
            memory_kib,
        });
        if list.len() == MAX_PROCESSES {
            break;
        }
    }
    Ok(list)
}
