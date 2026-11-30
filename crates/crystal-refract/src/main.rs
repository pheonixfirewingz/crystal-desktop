//! Refract settings application and atomic command-line configuration editor.
use crystal_config::{
    ConfigStore, MAX_BLUR, WallpaperPreset, WallpaperRule, WallpaperWindow, config_path,
    discover_wallpapers_in_dir,
};
mod accounts;
mod admin;
mod defaults;
mod fingerprint;
mod firmware;
mod gui;
mod hardware;
mod live;
mod pages;
mod power;
mod printing;
mod privacy;
mod storage;
mod system_pages;
mod thunderbolt;
mod updates;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Surface buffers are large; give them back to the system when freed.
    let _ = crystal_sys::process::return_large_allocations();
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.as_slice() == ["--check-updates-notify"] {
        let automatic = config_path()
            .ok()
            .and_then(|path| ConfigStore::open(path).ok())
            .is_none_or(|store| store.current().preference("automatic_updates", "on") == "on");
        updates::run_login_update_check(automatic)?;
        return Ok(());
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        match args.as_slice() {
            [] => return gui::run(None),
            [flag, page] if flag == "--page" => return gui::run(Some(page)),
            _ => {}
        }
    }
    run_cli(args)
}

fn run_cli(args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let mut store = ConfigStore::open(config_path()?)?;
    let mut config = store.current().clone();
    let mut changed = false;
    let mut args = args.into_iter();
    while let Some(argument) = args.next() {
        match argument.as_str() {
            "--accent" => {
                config.accent = args.next().ok_or("--accent requires system or #RRGGBB")?;
                changed = true;
            }
            "--night-light" | "--hdr" => {
                let value = match args.next().as_deref() {
                    Some(value @ ("on" | "off")) => value.to_owned(),
                    _ => return Err(format!("{argument} requires on or off").into()),
                };
                config
                    .preferences
                    .insert(argument[2..].replace('-', "_"), value);
                changed = true;
            }
            "--night-light-warmth" => {
                let warmth = args
                    .next()
                    .ok_or("--night-light-warmth requires 0..=100")?
                    .parse::<u8>()?
                    .min(100);
                config
                    .preferences
                    .insert("night_light_warmth".into(), warmth.to_string());
                changed = true;
            }
            "--night-light-schedule" => {
                let schedule = match args.next().as_deref() {
                    Some("sunset") => crystal_config::NIGHT_LIGHT_SCHEDULES[0],
                    Some("custom") => crystal_config::NIGHT_LIGHT_SCHEDULES[1],
                    Some("manual") => crystal_config::NIGHT_LIGHT_SCHEDULES[2],
                    _ => {
                        return Err(
                            "--night-light-schedule requires sunset, custom, or manual".into()
                        );
                    }
                };
                config
                    .preferences
                    .insert("night_light_schedule".into(), schedule.into());
                changed = true;
            }
            "--night-light-from" | "--night-light-to" => {
                let value = args.next().unwrap_or_default();
                let minutes = crystal_config::parse_clock(&value)
                    .ok_or_else(|| format!("{argument} requires HH:MM (24-hour)"))?;
                config.preferences.insert(
                    argument[2..].replace('-', "_"),
                    crystal_config::format_clock(minutes),
                );
                // A time only matters on the custom schedule.
                config.preferences.insert(
                    "night_light_schedule".into(),
                    crystal_config::NIGHT_LIGHT_SCHEDULES[1].into(),
                );
                changed = true;
            }
            "--color-profile" => {
                let value = args
                    .next()
                    .ok_or("--color-profile requires an ICC file or none")?;
                if value == "none" {
                    config.preferences.remove("color_profile");
                } else {
                    let path = std::fs::canonicalize(&value)
                        .map_err(|error| format!("--color-profile {value}: {error}"))?;
                    let bytes = std::fs::read(&path)?;
                    crystal_renderer::color::parse_icc(&bytes)
                        .map_err(|error| format!("--color-profile {value}: {error}"))?;
                    let path = path.to_str().ok_or("--color-profile path is not UTF-8")?;
                    if path.len() > 512 {
                        return Err("--color-profile path is longer than 512 bytes".into());
                    }
                    config
                        .preferences
                        .insert("color_profile".into(), path.into());
                }
                changed = true;
            }
            "--blur" => {
                config.blur = args
                    .next()
                    .ok_or("--blur requires 0..=64")?
                    .parse::<u8>()?
                    .min(MAX_BLUR);
                changed = true;
            }
            "--wallpaper" => {
                config.wallpaper = args
                    .next()
                    .ok_or("--wallpaper requires a preset name or PNG path")?;
                changed = true;
            }
            "--clear-wallpaper" => {
                config.wallpaper = WallpaperPreset::Aurora.as_str().into();
                changed = true;
            }
            "--wallpaper-schedule" => {
                config.wallpaper_schedule.enabled = match args.next().as_deref() {
                    Some("on") => true,
                    Some("off") => false,
                    _ => return Err("--wallpaper-schedule requires on or off".into()),
                };
                changed = true;
            }
            "--add-wallpaper-rule" => {
                let spec = args.next().ok_or(
                    "--add-wallpaper-rule requires SPEC (e.g. season:autumn, holiday:christmas, date:12-01..12-26, time:20:00..06:00) and WALLPAPER",
                )?;
                let wallpaper = args
                    .next()
                    .ok_or("--add-wallpaper-rule requires a preset name or PNG path")?;
                let (custom_name, window_spec) = match spec.split_once('@') {
                    Some((name, rest)) if !name.trim().is_empty() => {
                        (Some(name.trim().to_owned()), rest)
                    }
                    _ => (None, spec.as_str()),
                };
                let when = WallpaperWindow::parse_spec(window_spec)?;
                let name = custom_name.unwrap_or_else(|| when.default_name());
                if !config.wallpaper_schedule.upsert_rule(WallpaperRule {
                    name,
                    when,
                    wallpaper,
                    enabled: true,
                }) {
                    return Err("maximum number of scheduled wallpaper rules reached (32)".into());
                }
                config.wallpaper_schedule.enabled = true;
                changed = true;
            }
            "--remove-wallpaper-rule" => {
                let target = args
                    .next()
                    .ok_or("--remove-wallpaper-rule requires a rule name or 0-based index")?;
                if let Ok(index) = target.parse::<usize>()
                    && index < config.wallpaper_schedule.rules.len()
                {
                    config.wallpaper_schedule.rules.remove(index);
                } else {
                    config
                        .wallpaper_schedule
                        .rules
                        .retain(|rule| !rule.name.eq_ignore_ascii_case(&target));
                }
                changed = true;
            }
            "--clear-wallpaper-rules" => {
                config.wallpaper_schedule.rules.clear();
                config.wallpaper_schedule.enabled = false;
                changed = true;
            }
            "--import-wallpapers" => {
                let dir = args
                    .next()
                    .ok_or("--import-wallpapers requires a directory path")?;
                let path = crystal_ui::wallpaper::expand_home(&dir);
                let discovered = discover_wallpapers_in_dir(&path);
                if discovered.is_empty() {
                    return Err(format!(
                        "no holiday or season PNG wallpapers found in {}",
                        path.display()
                    )
                    .into());
                }
                for rule in discovered {
                    let _ = config.wallpaper_schedule.upsert_rule(rule);
                }
                config.wallpaper_schedule.enabled = true;
                changed = true;
            }
            "--animations" => {
                config.animations = match args.next().as_deref() {
                    Some("on") => true,
                    Some("off") => false,
                    _ => return Err("--animations requires on or off".into()),
                };
                changed = true;
            }
            "--keyboard-layout" => {
                config.keyboard_layout = args
                    .next()
                    .ok_or("--keyboard-layout requires 1–4 comma-separated XKB layouts (e.g. us, gb, de, us,ru)")?;
                changed = true;
            }
            "--keyboard-variant" => {
                config.keyboard_variant = args
                    .next()
                    .ok_or("--keyboard-variant requires an XKB variant list (e.g. intl, dvorak)")?;
                changed = true;
            }
            "--keyboard-options" => {
                config.keyboard_options = args.next().ok_or(
                    "--keyboard-options requires comma-separated XKB options (e.g. compose:ralt)",
                )?;
                changed = true;
            }
            "--keyboard-model" => {
                config.keyboard_model = args
                    .next()
                    .ok_or("--keyboard-model requires an XKB model (e.g. pc105)")?;
                changed = true;
            }
            "--keyboard-per-window" => {
                config.keyboard_per_window = match args.next().as_deref() {
                    Some("on") => true,
                    Some("off") => false,
                    _ => return Err("--keyboard-per-window requires on or off".into()),
                };
                changed = true;
            }
            "--wifi" | "--bluetooth" | "--do-not-disturb" | "--power-saver" => {
                let on = match args.next().as_deref() {
                    Some("on") => true,
                    Some("off") => false,
                    _ => return Err(format!("{argument} requires on or off").into()),
                };
                match argument.as_str() {
                    "--wifi" => config.quick.wifi = on,
                    "--bluetooth" => config.quick.bluetooth = on,
                    "--do-not-disturb" => config.quick.do_not_disturb = on,
                    _ => config.quick.power_saver = on,
                }
                changed = true;
            }
            "--volume" => {
                config.quick.volume = args.next().ok_or("--volume requires 0..=100")?.parse()?;
                changed = true;
            }
            "--brightness" => {
                config.quick.brightness = args
                    .next()
                    .ok_or("--brightness requires 5..=100")?
                    .parse()?;
                changed = true;
            }
            "--banner-seconds" => {
                let seconds: u8 = args
                    .next()
                    .ok_or("--banner-seconds requires 3, 5, or 8")?
                    .parse()?;
                if !crystal_config::BANNER_SECONDS.contains(&seconds) {
                    return Err("--banner-seconds requires 3, 5, or 8".into());
                }
                config.notifications.banner_seconds = seconds;
                changed = true;
            }
            "--notifications" => {
                let app = args
                    .next()
                    .ok_or("--notifications requires an app and on or off")?;
                let allowed = match args.next().as_deref() {
                    Some("on") => true,
                    Some("off") => false,
                    _ => return Err("--notifications requires an app and on or off".into()),
                };
                config.notifications.set_allowed(&app, allowed);
                changed = true;
            }
            "--show" => {}
            "--help" | "-h" => {
                println!(
                    "crystal-refract [--show] [--check-updates-notify] [--accent system|#RRGGBB] [--wallpaper aurora|midnight|dusk|ember|snow|nebula|FILE.png|--clear-wallpaper] [--wallpaper-schedule on|off] [--add-wallpaper-rule [NAME@]season:S|holiday:H[:day|week|month|month_until_day_after]|date:MM-DD..MM-DD|time:HH:MM..HH:MM WALLPAPER] [--remove-wallpaper-rule NAME|INDEX] [--clear-wallpaper-rules] [--import-wallpapers DIR] [--blur 0..=64] [--animations on|off] [--night-light on|off] [--night-light-warmth 0..=100] [--night-light-schedule sunset|custom|manual] [--night-light-from HH:MM] [--night-light-to HH:MM] [--hdr on|off] [--color-profile FILE.icc|none] [--keyboard-layout LAYOUTS] [--keyboard-variant VARIANTS] [--keyboard-options OPTIONS] [--keyboard-model MODEL] [--keyboard-per-window on|off] [--wifi on|off] [--bluetooth on|off] [--do-not-disturb on|off] [--power-saver on|off] [--volume 0..=100] [--brightness 5..=100] [--banner-seconds 3|5|8] [--notifications APP on|off]"
                );
                return Ok(());
            }
            _ => return Err(format!("unknown argument: {argument}").into()),
        }
    }
    if changed {
        store.save(config)?;
    }
    println!("{}", String::from_utf8(store.current().to_pretty_json()?)?);
    Ok(())
}
