//! Refract settings application and atomic command-line configuration editor.
use crystal_config::{ConfigStore, MAX_BLUR, WallpaperPreset, config_path};
mod gui;
mod hardware;
mod live;
mod pages;
mod storage;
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
            "--animations" => {
                config.animations = match args.next().as_deref() {
                    Some("on") => true,
                    Some("off") => false,
                    _ => return Err("--animations requires on or off".into()),
                };
                changed = true;
            }
            "--keyboard-layout" => {
                config.keyboard_layout =
                    args.next().ok_or("--keyboard-layout requires us or gb")?;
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
                    "crystal-refract [--show] [--check-updates-notify] [--accent system|#RRGGBB] [--wallpaper aurora|midnight|dusk|ember|snow|nebula|FILE.png|--clear-wallpaper] [--blur 0..=64] [--animations on|off] [--keyboard-layout us|gb] [--wifi on|off] [--bluetooth on|off] [--do-not-disturb on|off] [--power-saver on|off] [--volume 0..=100] [--brightness 5..=100] [--banner-seconds 3|5|8] [--notifications APP on|off]"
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
