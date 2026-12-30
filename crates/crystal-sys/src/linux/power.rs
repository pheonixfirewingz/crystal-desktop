use crate::power::Battery;
use std::path::{Path, PathBuf};

fn sorted_entries(dir: &Path) -> Option<Vec<PathBuf>> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    paths.sort();
    Some(paths)
}

fn read_trimmed(path: &Path, name: &str) -> Option<String> {
    Some(
        std::fs::read_to_string(path.join(name))
            .ok()?
            .trim()
            .to_owned(),
    )
}

fn is_system_battery(path: &Path) -> bool {
    read_trimmed(path, "type").as_deref() == Some("Battery")
        && read_trimmed(path, "scope").as_deref() != Some("Device")
}

/// Whether any external (non-battery) power supply reports `online == 1`.
/// Returns `None` when no external supply exposes an `online` attribute.
fn external_power_online(entries: &[PathBuf]) -> Option<bool> {
    let mut saw_external = false;
    for path in entries {
        if read_trimmed(path, "type").as_deref() == Some("Battery") {
            continue;
        }
        if let Some(online) = read_trimmed(path, "online").and_then(|v| v.parse::<u8>().ok()) {
            saw_external = true;
            if online != 0 {
                return Some(true);
            }
        }
    }
    saw_external.then_some(false)
}

fn battery_from_dir(dir: &Path) -> Option<Battery> {
    let entries = sorted_entries(dir)?;
    let external_online = external_power_online(&entries);
    entries.iter().find_map(|path| {
        if !is_system_battery(path) {
            return None;
        }
        let number = |name: &str| read_trimmed(path, name)?.parse::<u64>().ok();
        let percent = read_trimmed(path, "capacity")?.parse::<u8>().ok()?.min(100);
        let status = read_trimmed(path, "status");
        let charging = match status.as_deref() {
            Some("Charging") => true,
            Some("Full") => external_online != Some(false),
            Some("Not charging") => external_online == Some(true),
            _ => false,
        };
        // Energy (µWh / µW) or charge (µAh / µA) over the present rate.
        let minutes_left = (!charging)
            .then(|| {
                let (amount, rate) = number("energy_now")
                    .zip(number("power_now"))
                    .or_else(|| number("charge_now").zip(number("current_now")))?;
                (rate > 0).then(|| (amount.saturating_mul(60) / rate) as u32)
            })
            .flatten();
        let health_percent = number("energy_full")
            .zip(number("energy_full_design"))
            .or_else(|| number("charge_full").zip(number("charge_full_design")))
            .and_then(|(full, design)| full.saturating_mul(100).checked_div(design))
            .map(|percent| percent.min(100) as u8);
        let cycle_count = number("cycle_count")
            .and_then(|count| u32::try_from(count).ok())
            .filter(|&count| count > 0);
        Some(Battery {
            percent,
            charging,
            minutes_left,
            health_percent,
            cycle_count,
        })
    })
}

pub fn battery() -> Option<Battery> {
    battery_from_dir(Path::new("/sys/class/power_supply"))
}

/// The panel's `/sys/class/backlight` device: `(directory, brightness, max)`.
fn backlight_device() -> Option<(std::path::PathBuf, u32, u32)> {
    backlight_device_in(Path::new("/sys/class/backlight"))
}

/// The backlight in `dir` that systemd also picks: by `type`, `firmware`
/// (ACPI video) before `platform` before `raw` (the GPU's own register),
/// then by name, so the choice does not change between boots when a panel
/// has two (`acpi_video0` and `intel_backlight`).
fn backlight_device_in(dir: &Path) -> Option<(std::path::PathBuf, u32, u32)> {
    let rank = |path: &PathBuf| match read_trimmed(path, "type").as_deref() {
        Some("firmware") => 0,
        Some("platform") => 1,
        Some("raw") => 2,
        _ => 3,
    };
    // `sorted_entries` sorts by name and `min_by_key` keeps the first tie.
    let path = sorted_entries(dir)?.into_iter().min_by_key(rank)?;
    let read = |name: &str| -> Option<u32> { read_trimmed(&path, name)?.parse().ok() };
    let max = read("max_brightness")?.max(1);
    let current = read("brightness")?.min(max);
    Some((path, current, max))
}

/// Screen brightness in percent, when a backlight is present.
pub fn brightness() -> Option<u8> {
    let (_, current, max) = backlight_device()?;
    Some((u64::from(current) * 100 / u64::from(max)) as u8)
}

/// The panel backlight's name, level, and whether it is writable here.
pub fn backlight() -> Option<crate::power::Backlight> {
    let (path, current, max) = backlight_device()?;
    let writable = std::fs::OpenOptions::new()
        .write(true)
        .open(path.join("brightness"))
        .is_ok();
    Some(crate::power::Backlight {
        name: path.file_name()?.to_string_lossy().into_owned(),
        current,
        max,
        writable,
    })
}

/// Sets the backlight. Writing needs permission on the sysfs node (for
/// example a udev rule granting the `video` group); failures are returned.
pub fn set_brightness(percent: u8) -> std::io::Result<()> {
    let (path, _, max) = backlight_device()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no backlight"))?;
    // Never switch the panel fully off from a slider.
    let value = (u64::from(max) * u64::from(percent.clamp(1, 100)) / 100).max(1);
    std::fs::write(path.join("brightness"), value.to_string())
}

/// The first system battery's directory inside `dir`.
fn battery_directory_in(dir: &Path) -> Option<PathBuf> {
    sorted_entries(dir)?
        .into_iter()
        .find(|path| is_system_battery(path))
}

fn writable(path: &std::path::Path) -> bool {
    std::fs::OpenOptions::new().write(true).open(path).is_ok()
}

fn charge_limit_from_dir(dir: &Path) -> Option<crate::power::ChargeLimit> {
    let directory = battery_directory_in(dir)?;
    let types = directory.join("charge_types");
    if let Ok(text) = std::fs::read_to_string(&types)
        && text.contains("Long_Life")
    {
        return Some(crate::power::ChargeLimit {
            enabled: text.contains("[Long_Life]"),
            writable: writable(&types),
        });
    }
    let threshold = directory.join("charge_control_end_threshold");
    let value: u8 = std::fs::read_to_string(&threshold)
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(crate::power::ChargeLimit {
        enabled: value < 100,
        writable: writable(&threshold),
    })
}

fn set_charge_limit_in_dir(dir: &Path, enabled: bool) -> std::io::Result<()> {
    let directory = battery_directory_in(dir)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no battery"))?;
    let types = directory.join("charge_types");
    if std::fs::read_to_string(&types).is_ok_and(|text| text.contains("Long_Life")) {
        return std::fs::write(types, if enabled { "Long_Life" } else { "Standard" });
    }
    std::fs::write(
        directory.join("charge_control_end_threshold"),
        if enabled { "80" } else { "100" },
    )
}

/// The charge limit through `charge_types` (`Long_Life`) or
/// `charge_control_end_threshold`, whichever the battery offers.
pub fn charge_limit() -> Option<crate::power::ChargeLimit> {
    charge_limit_from_dir(Path::new("/sys/class/power_supply"))
}

pub fn set_charge_limit(enabled: bool) -> std::io::Result<()> {
    set_charge_limit_in_dir(Path::new("/sys/class/power_supply"), enabled)
}

/// Power modes Crystal offers when the firmware has no platform profile but
/// the CPU takes an energy preference (desktops).
const EPP_ONLY_CHOICES: [&str; 3] = ["low-power", "balanced", "performance"];

/// The CPU energy preference (`energy_performance_preference`) that goes with
/// a platform profile, as power-profiles-daemon pairs them.
fn epp_for(profile: &str) -> &'static str {
    match profile {
        "low-power" | "quiet" | "cool" => "power",
        "performance" => "performance",
        _ => "balance_performance",
    }
}

fn epp_files(cpu_dir: &Path) -> Vec<PathBuf> {
    sorted_entries(cpu_dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix("cpu"))
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|path| path.join("cpufreq/energy_performance_preference"))
        .filter(|path| path.is_file())
        .collect()
}

fn platform_profile_from_dirs(dir: &Path, cpu_dir: &Path) -> Option<crate::power::PlatformProfile> {
    let profile = dir.join("platform_profile");
    if let Some(active) = std::fs::read_to_string(&profile)
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|active| !active.is_empty())
    {
        let choices = std::fs::read_to_string(dir.join("platform_profile_choices"))
            .unwrap_or_default()
            .split_whitespace()
            .filter(|choice| *choice != "custom")
            .map(str::to_owned)
            .collect();
        return Some(crate::power::PlatformProfile {
            active,
            writable: writable(&profile),
            choices,
        });
    }
    let first = epp_files(cpu_dir).into_iter().next()?;
    let active = match std::fs::read_to_string(&first).ok()?.trim() {
        "power" | "balance_power" => "low-power",
        "performance" => "performance",
        _ => "balanced",
    };
    Some(crate::power::PlatformProfile {
        active: active.to_owned(),
        writable: writable(&first),
        choices: EPP_ONLY_CHOICES.map(str::to_owned).to_vec(),
    })
}

fn set_platform_profile_in_dirs(dir: &Path, cpu_dir: &Path, profile: &str) -> std::io::Result<()> {
    let current = platform_profile_from_dirs(dir, cpu_dir)
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::Unsupported, "no power modes"))?;
    if !current.choices.iter().any(|choice| choice == profile) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            format!("power mode {profile} is not supported"),
        ));
    }
    let firmware = dir.join("platform_profile");
    let firmware_result = firmware
        .is_file()
        .then(|| std::fs::write(&firmware, profile));
    // The CPU follows the mode too; with a firmware profile its result is
    // the one that counts.
    let epp = epp_for(profile);
    let mut epp_result = Ok(());
    for file in epp_files(cpu_dir) {
        if let Err(error) = std::fs::write(&file, epp) {
            epp_result = Err(error);
        }
    }
    firmware_result.unwrap_or(epp_result)
}

/// The power mode: the ACPI platform profile
/// (`/sys/firmware/acpi/platform_profile`) when the firmware has one, or else
/// the CPU energy preference.
pub fn platform_profile() -> Option<crate::power::PlatformProfile> {
    platform_profile_from_dirs(
        Path::new("/sys/firmware/acpi"),
        Path::new("/sys/devices/system/cpu"),
    )
}

/// Switches the power mode to one of [`platform_profile`]'s choices, and
/// every CPU's energy preference with it. Needs write access to those files
/// (`session/90-crystal-power.rules`).
pub fn set_platform_profile(profile: &str) -> std::io::Result<()> {
    set_platform_profile_in_dirs(
        Path::new("/sys/firmware/acpi"),
        Path::new("/sys/devices/system/cpu"),
        profile,
    )
}

/// Triggers a machine power transition without requiring systemd.
///
/// For `Suspend`, writes `"mem\n"` directly to `/sys/power/state` when
/// writable (returning `Ok(None)`), falling back to `zzz`, `loginctl suspend`,
/// or `systemctl suspend` if permission is denied. For `Reboot` and
/// `PowerOff`, spawns the standard `reboot` / `poweroff` command (falling back
/// to `loginctl` or `systemctl`, returning `Ok(Some(child))` so the caller can
/// reap it).
pub fn perform(action: crate::power::SystemAction) -> std::io::Result<Option<std::process::Child>> {
    use crate::power::SystemAction;
    match action {
        SystemAction::Suspend => match std::fs::write("/sys/power/state", b"mem\n") {
            Ok(()) => Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => spawn_first(&[
                &["zzz"],
                &["loginctl", "suspend"],
                &["systemctl", "suspend"],
            ])
            .map(Some),
            Err(error) => Err(error),
        },
        SystemAction::Reboot => spawn_first(&[
            &["reboot"],
            &["loginctl", "reboot"],
            &["systemctl", "reboot"],
        ])
        .map(Some),
        SystemAction::PowerOff => spawn_first(&[
            &["poweroff"],
            &["loginctl", "poweroff"],
            &["systemctl", "poweroff"],
        ])
        .map(Some),
    }
}

fn spawn_first(candidates: &[&[&str]]) -> std::io::Result<std::process::Child> {
    let mut last_error = None;
    for command in candidates {
        let Some((program, args)) = command.split_first() else {
            continue;
        };
        match std::process::Command::new(program).args(args).spawn() {
            Ok(child) => return Ok(child),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no system power command available",
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_power_dir(label: &str) -> PathBuf {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "crystal-power-test-{}-{id}-{label}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_supply(root: &Path, name: &str, files: &[(&str, &str)]) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, value) in files {
            std::fs::write(dir.join(file), value).unwrap();
        }
    }

    #[test]
    fn backlight_prefers_firmware_then_platform_then_raw() {
        let dir = temp_power_dir("backlight");
        let panel = |name: &str, kind: &str, level: &str| {
            write_supply(
                &dir,
                name,
                &[
                    ("type", kind),
                    ("brightness", level),
                    ("max_brightness", "100\n"),
                ],
            );
        };
        panel("intel_backlight", "raw\n", "10\n");
        panel("amdgpu_bl1", "raw\n", "20\n");
        let picked = || {
            let (path, current, _) = backlight_device_in(&dir).unwrap();
            (
                path.file_name().unwrap().to_string_lossy().into_owned(),
                current,
            )
        };
        assert_eq!(picked(), ("amdgpu_bl1".into(), 20), "raw ties go by name");
        panel("dell_backlight", "platform\n", "30\n");
        assert_eq!(picked(), ("dell_backlight".into(), 30));
        panel("acpi_video0", "firmware\n", "40\n");
        assert_eq!(picked(), ("acpi_video0".into(), 40));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn not_charging_and_full_depend_on_external_power() {
        let dir = temp_power_dir("external-power");
        write_supply(&dir, "ADP0", &[("type", "Mains\n"), ("online", "0\n")]);
        write_supply(
            &dir,
            "BAT0",
            &[
                ("type", "Battery\n"),
                ("capacity", "80\n"),
                ("status", "Not charging\n"),
            ],
        );
        assert!(!battery_from_dir(&dir).unwrap().charging);

        std::fs::write(dir.join("BAT0/status"), "Full\n").unwrap();
        assert!(!battery_from_dir(&dir).unwrap().charging);

        std::fs::write(dir.join("ADP0/online"), "1\n").unwrap();
        assert!(battery_from_dir(&dir).unwrap().charging);

        std::fs::write(dir.join("BAT0/status"), "Not charging\n").unwrap();
        assert!(battery_from_dir(&dir).unwrap().charging);

        std::fs::write(dir.join("BAT0/status"), "Discharging\n").unwrap();
        assert!(!battery_from_dir(&dir).unwrap().charging);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn device_scoped_peripheral_battery_is_ignored() {
        let dir = temp_power_dir("device-scope");
        write_supply(
            &dir,
            "AAA_mouse",
            &[
                ("type", "Battery\n"),
                ("scope", "Device\n"),
                ("capacity", "100\n"),
                ("status", "Charging\n"),
            ],
        );
        write_supply(
            &dir,
            "BAT0",
            &[
                ("type", "Battery\n"),
                ("scope", "System\n"),
                ("capacity", "62\n"),
                ("status", "Discharging\n"),
            ],
        );
        let battery = battery_from_dir(&dir).unwrap();
        assert_eq!(battery.percent, 62);
        assert!(!battery.charging);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn platform_profile_reads_and_switches() {
        let dir = temp_power_dir("platform-profile");
        let cpus = dir.join("cpu");
        std::fs::create_dir_all(cpus.join("cpu0/cpufreq")).unwrap();
        std::fs::create_dir_all(cpus.join("cpufreq")).unwrap();
        let epp = cpus.join("cpu0/cpufreq/energy_performance_preference");
        std::fs::write(&epp, "balance_performance\n").unwrap();
        std::fs::write(dir.join("platform_profile"), "balanced\n").unwrap();
        std::fs::write(
            dir.join("platform_profile_choices"),
            "low-power balanced performance custom\n",
        )
        .unwrap();
        let current = platform_profile_from_dirs(&dir, &cpus).unwrap();
        assert_eq!(current.active, "balanced");
        assert!(current.writable);
        assert_eq!(current.choices, ["low-power", "balanced", "performance"]);

        set_platform_profile_in_dirs(&dir, &cpus, "low-power").unwrap();
        assert_eq!(
            platform_profile_from_dirs(&dir, &cpus).unwrap().active,
            "low-power"
        );
        assert_eq!(std::fs::read_to_string(&epp).unwrap(), "power");
        assert!(set_platform_profile_in_dirs(&dir, &cpus, "custom").is_err());

        // Without a firmware profile the CPU preference is the mode.
        std::fs::remove_file(dir.join("platform_profile")).unwrap();
        set_platform_profile_in_dirs(&dir, &cpus, "performance").unwrap();
        let current = platform_profile_from_dirs(&dir, &cpus).unwrap();
        assert_eq!(current.active, "performance");
        assert_eq!(current.choices, EPP_ONLY_CHOICES);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn battery_health_and_cycle_count_parse() {
        let dir = temp_power_dir("health-cycles");
        write_supply(
            &dir,
            "BAT0",
            &[
                ("type", "Battery\n"),
                ("capacity", "90\n"),
                ("status", "Discharging\n"),
                ("energy_full", "45880000\n"),
                ("energy_full_design", "45000000\n"),
                ("cycle_count", "283\n"),
            ],
        );
        let battery = battery_from_dir(&dir).unwrap();
        assert_eq!(battery.health_percent, Some(100));
        assert_eq!(battery.cycle_count, Some(283));

        // Zero cycle count means unsupported by firmware.
        std::fs::write(dir.join("BAT0/cycle_count"), "0\n").unwrap();
        let battery = battery_from_dir(&dir).unwrap();
        assert_eq!(battery.cycle_count, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn charge_limit_supports_charge_types_and_end_threshold() {
        let dir = temp_power_dir("charge-types");
        write_supply(
            &dir,
            "BAT0",
            &[
                ("type", "Battery\n"),
                ("charge_types", "Fast [Standard] Long_Life\n"),
            ],
        );
        let limit = charge_limit_from_dir(&dir).unwrap();
        assert!(!limit.enabled);
        assert!(limit.writable);

        set_charge_limit_in_dir(&dir, true).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("BAT0/charge_types")).unwrap(),
            "Long_Life"
        );
        std::fs::write(dir.join("BAT0/charge_types"), "Fast Standard [Long_Life]\n").unwrap();
        assert!(charge_limit_from_dir(&dir).unwrap().enabled);

        set_charge_limit_in_dir(&dir, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("BAT0/charge_types")).unwrap(),
            "Standard"
        );
        let _ = std::fs::remove_dir_all(&dir);

        let dir = temp_power_dir("charge-threshold");
        write_supply(
            &dir,
            "BAT0",
            &[
                ("type", "Battery\n"),
                ("charge_control_end_threshold", "100\n"),
            ],
        );
        let limit = charge_limit_from_dir(&dir).unwrap();
        assert!(!limit.enabled);
        assert!(limit.writable);

        set_charge_limit_in_dir(&dir, true).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("BAT0/charge_control_end_threshold")).unwrap(),
            "80"
        );
        assert!(charge_limit_from_dir(&dir).unwrap().enabled);

        set_charge_limit_in_dir(&dir, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("BAT0/charge_control_end_threshold")).unwrap(),
            "100"
        );
        assert!(!charge_limit_from_dir(&dir).unwrap().enabled);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
