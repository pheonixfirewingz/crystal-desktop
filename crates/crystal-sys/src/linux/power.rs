use crate::power::Battery;

pub fn battery() -> Option<Battery> {
    std::fs::read_dir("/sys/class/power_supply")
        .ok()?
        .filter_map(Result::ok)
        .find_map(|entry| {
            let read = |name: &str| std::fs::read_to_string(entry.path().join(name)).ok();
            let number = |name: &str| read(name)?.trim().parse::<u64>().ok();
            if read("type")?.trim() != "Battery" {
                return None;
            }
            let percent = read("capacity")?.trim().parse::<u8>().ok()?.min(100);
            let charging = read("status").is_some_and(|status| {
                matches!(status.trim(), "Charging" | "Full" | "Not charging")
            });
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
            Some(Battery {
                percent,
                charging,
                minutes_left,
                health_percent,
            })
        })
}

/// The first `/sys/class/backlight` device: `(directory, brightness, max)`.
fn backlight_device() -> Option<(std::path::PathBuf, u32, u32)> {
    let entry = std::fs::read_dir("/sys/class/backlight")
        .ok()?
        .filter_map(Result::ok)
        .next()?;
    let read = |name: &str| -> Option<u32> {
        std::fs::read_to_string(entry.path().join(name))
            .ok()?
            .trim()
            .parse()
            .ok()
    };
    let max = read("max_brightness")?.max(1);
    Some((entry.path(), read("brightness")?.min(max), max))
}

/// Screen brightness in percent, when a backlight is present.
pub fn brightness() -> Option<u8> {
    let (_, current, max) = backlight_device()?;
    Some((u64::from(current) * 100 / u64::from(max)) as u8)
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
