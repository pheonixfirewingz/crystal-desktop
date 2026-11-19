//! Refract settings application and atomic command-line configuration editor.
use crystal_config::{ConfigStore, MAX_BLUR, WALLPAPER_PRESETS, WallpaperPreset, config_path};
use crystal_sys::fd::AsFd;
use crystal_ui::client::{GlassKind, GlassRegion, Rect, Theme};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        match args.as_slice() {
            [] => return run_gui(0),
            [flag, page] if flag == "--page" => {
                return run_gui(match page.as_str() {
                    "display" => 0,
                    "wallpaper" | "appearance" => 2,
                    _ => return Err(format!("unknown Refract page: {page}").into()),
                });
            }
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
                    "crystal-refract [--show] [--accent system|#RRGGBB] [--wallpaper aurora|midnight|dusk|ember|snow|nebula|FILE.png|--clear-wallpaper] [--blur 0..=64] [--animations on|off] [--keyboard-layout us|gb] [--wifi on|off] [--bluetooth on|off] [--do-not-disturb on|off] [--power-saver on|off] [--volume 0..=100] [--brightness 5..=100] [--banner-seconds 3|5|8] [--notifications APP on|off]"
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

fn run_gui(mut page: usize) -> Result<(), Box<dyn std::error::Error>> {
    use crystal_ui::client::Event;
    let (mut store, _) = ConfigStore::open_resilient(config_path()?)?;
    let mut config_watcher = crystal_config::ConfigWatcher::new(store.path())?;
    let mut window = crystal_ui::client::Window::connect_with_app_id(
        "Refract Settings",
        "crystal.refract",
        (500, 332),
    )?;
    let mut pointer = (0.0, 0.0);
    let mut network = NetworkStatus::read();
    let system = SystemInfo::read();
    let mut status = String::new();
    let mut running = true;
    while running {
        if config_watcher.changed()? {
            match store.reload() {
                Ok(true) => status = "SETTINGS RELOADED".into(),
                Ok(false) => {}
                Err(error) => status = format!("INVALID SETTINGS: {error}"),
            }
            let (width, height) = window.size();
            draw_settings(
                &mut window,
                &store,
                page,
                width,
                height,
                &ViewData {
                    network: &network,
                    system: &system,
                    status: &status,
                },
            )?;
        }
        let Some(event) = window.poll_event()? else {
            window.wait(&[config_watcher.as_fd()], None)?;
            continue;
        };
        match event {
            Event::Configure { width, height } => draw_settings(
                &mut window,
                &store,
                page,
                width,
                height,
                &ViewData {
                    network: &network,
                    system: &system,
                    status: &status,
                },
            )?,
            Event::Theme(_) => {
                let (width, height) = window.size();
                draw_settings(
                    &mut window,
                    &store,
                    page,
                    width,
                    height,
                    &ViewData {
                        network: &network,
                        system: &system,
                        status: &status,
                    },
                )?;
            }
            Event::Close
            | Event::Key {
                key: 1,
                pressed: true,
            } => running = false,
            Event::PointerEnter { x, y, .. } | Event::PointerMotion { x, y, .. } => {
                pointer = (x, y)
            }
            Event::PointerButton {
                button: 0x110,
                pressed: true,
                ..
            } => {
                let mut config = store.current().clone();
                let mut changed = false;
                if pointer.0 < 210.0 && pointer.1 >= 56.0 {
                    let selected = ((pointer.1 - 56.0) / 46.0) as usize;
                    if selected < 5 {
                        page = selected;
                    }
                } else {
                    changed = apply_click(page, pointer, &mut config);
                    if page == 1 && (200.0..=252.0).contains(&pointer.1) {
                        network = NetworkStatus::read();
                        status = "NETWORK STATE REFRESHED".into();
                    }
                }
                if changed {
                    store.save(config)?;
                    status = "SETTINGS SAVED".into();
                }
                let (width, height) = window.size();
                draw_settings(
                    &mut window,
                    &store,
                    page,
                    width,
                    height,
                    &ViewData {
                        network: &network,
                        system: &system,
                        status: &status,
                    },
                )?;
            }
            Event::Key { key, pressed: true } if matches!(key, 103 | 108) => {
                page = if key == 103 {
                    page.saturating_sub(1)
                } else {
                    (page + 1).min(4)
                };
                let (width, height) = window.size();
                draw_settings(
                    &mut window,
                    &store,
                    page,
                    width,
                    height,
                    &ViewData {
                        network: &network,
                        system: &system,
                        status: &status,
                    },
                )?;
            }
            _ => {}
        }
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum NetworkStatus {
    Wifi(String),
    Link,
    Disconnected,
    Unavailable,
}

impl NetworkStatus {
    fn read() -> Self {
        if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
            return Self::Wifi("Crystal Lab".into());
        }
        if let Some(ssid) = wpa_status() {
            Self::Wifi(ssid)
        } else if network_link_up() {
            Self::Link
        } else if std::path::Path::new("/sys/class/net").exists() {
            Self::Disconnected
        } else {
            Self::Unavailable
        }
    }

    fn connected(&self) -> bool {
        matches!(self, Self::Wifi(_) | Self::Link)
    }

    fn label(&self) -> &str {
        match self {
            Self::Wifi(_) => "WIFI CONNECTED",
            Self::Link => "LINK CONNECTED",
            Self::Disconnected => "DISCONNECTED",
            Self::Unavailable => "UNAVAILABLE",
        }
    }

    fn detail(&self) -> &str {
        match self {
            Self::Wifi(ssid) => ssid,
            Self::Link => "NON-WIFI NETWORK LINK",
            Self::Disconnected => "NO ACTIVE NETWORK LINK",
            Self::Unavailable => "NETWORK STATE IS NOT ACCESSIBLE",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SystemInfo {
    kernel: String,
    cpu: String,
    memory: String,
}

impl SystemInfo {
    fn read() -> Self {
        if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
            return Self {
                kernel: "LINUX X86_64".into(),
                cpu: "CRYSTAL TEST CPU".into(),
                memory: "8 GB".into(),
            };
        }
        let kernel = std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .map(|value| truncate_text(value.trim(), 28))
            .unwrap_or_else(|_| "LINUX".into());
        let cpu = std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|contents| {
                contents.lines().find_map(|line| {
                    line.split_once(':')
                        .filter(|(key, _)| key.trim() == "model name")
                        .map(|(_, value)| truncate_text(value.trim(), 30))
                })
            })
            .unwrap_or_else(|| "UNKNOWN".into());
        let memory = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|contents| {
                contents.lines().find_map(|line| {
                    line.strip_prefix("MemTotal:")
                        .and_then(|value| value.split_whitespace().next())
                        .and_then(|value| value.parse::<u64>().ok())
                        .map(|kib| format!("{} GB", (kib + 524_288) / 1_048_576))
                })
            })
            .unwrap_or_else(|| "UNKNOWN".into());
        Self {
            kernel,
            cpu,
            memory,
        }
    }
}

fn wpa_status() -> Option<String> {
    use crystal_sys::net::UnixDatagram;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let directory = std::env::var_os("CRYSTAL_WPA_CTRL")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/run/wpa_supplicant".into());
    for entry in std::fs::read_dir(directory).ok()?.filter_map(Result::ok) {
        if !entry
            .file_type()
            .is_ok_and(|kind| crystal_sys::fs::is_socket(&kind))
        {
            continue;
        }
        let local = std::env::temp_dir().join(format!(
            "crystal-refract-wpa-{}-{}.sock",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let socket = UnixDatagram::bind(&local).ok()?;
        let _cleanup = SocketCleanup(local);
        socket
            .set_read_timeout(Some(std::time::Duration::from_millis(40)))
            .ok()?;
        if socket.connect(entry.path()).is_err() || socket.send(b"STATUS").is_err() {
            continue;
        }
        let mut response = [0u8; 4096];
        let length = socket.recv(&mut response).ok()?;
        let status = std::str::from_utf8(&response[..length]).ok()?;
        if let Some(ssid) = parse_wpa_status(status) {
            return Some(ssid);
        }
    }
    None
}

fn parse_wpa_status(status: &str) -> Option<String> {
    if !status.lines().any(|line| line == "wpa_state=COMPLETED") {
        return None;
    }
    status
        .lines()
        .find_map(|line| line.strip_prefix("ssid="))
        .map(str::to_owned)
}

struct SocketCleanup(std::path::PathBuf);

impl Drop for SocketCleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn network_link_up() -> bool {
    std::fs::read_dir("/sys/class/net")
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name() != "lo")
        .any(|entry| {
            std::fs::read_to_string(entry.path().join("operstate"))
                .is_ok_and(|state| state.trim() == "up")
        })
}

fn truncate_text(value: &str, limit: usize) -> String {
    if value.chars().count() > limit && limit >= 3 {
        let mut text = value.chars().take(limit - 3).collect::<String>();
        text.push_str("...");
        text
    } else {
        value.chars().take(limit).collect()
    }
}

fn wallpaper_chip_rect(index: usize) -> Rect {
    let row = index / 3;
    let col = index % 3;
    Rect {
        x: 238 + col as i32 * 88,
        y: 112 + row as i32 * 28,
        width: 82,
        height: 22,
    }
}

fn hit_rect(rect: Rect, pointer: (f64, f64)) -> bool {
    let (x, y) = pointer;
    x >= f64::from(rect.x)
        && x < f64::from(rect.x + rect.width as i32)
        && y >= f64::from(rect.y)
        && y < f64::from(rect.y + rect.height as i32)
}

fn apply_click(page: usize, pointer: (f64, f64), config: &mut crystal_config::Config) -> bool {
    let (x, y) = pointer;
    match page {
        0 if x >= 238.0 && (168.0..=220.0).contains(&y) => {
            config.desktop_snap_to_grid = !config.desktop_snap_to_grid;
            true
        }
        0 if (280.0..=430.0).contains(&y) => {
            config.keyboard_layout = if config.keyboard_layout == "us" {
                "gb"
            } else {
                "us"
            }
            .into();
            true
        }
        2 if (112.0..=162.0).contains(&y) => {
            for (index, preset) in WALLPAPER_PRESETS.iter().enumerate() {
                if hit_rect(wallpaper_chip_rect(index), pointer) {
                    config.wallpaper = preset.as_str().into();
                    return true;
                }
            }
            false
        }
        2 if (220.0..=264.0).contains(&y) && x < 410.0 => {
            config.blur = config.blur.saturating_sub(4);
            true
        }
        2 if (220.0..=264.0).contains(&y) && x >= 410.0 => {
            config.blur = config.blur.saturating_add(4).min(MAX_BLUR);
            true
        }
        2 if (300.0..=344.0).contains(&y) => {
            config.animations = !config.animations;
            true
        }
        2 if (398.0..=440.0).contains(&y) => {
            const ACCENTS: [&str; 6] = [
                "system", "#7b5cff", "#d9407a", "#e0702a", "#16a072", "#5b6474",
            ];
            let index = ACCENTS
                .iter()
                .position(|accent| *accent == config.accent)
                .map_or(0, |index| (index + 1) % ACCENTS.len());
            config.accent = ACCENTS[index].into();
            true
        }
        2 if (458.0..=510.0).contains(&y)
            && WallpaperPreset::parse(&config.wallpaper).is_none() =>
        {
            config.wallpaper = WallpaperPreset::Aurora.as_str().into();
            true
        }
        _ => false,
    }
}

struct ViewData<'a> {
    network: &'a NetworkStatus,
    system: &'a SystemInfo,
    status: &'a str,
}

fn draw_settings(
    window: &mut crystal_ui::client::Window,
    store: &ConfigStore,
    page: usize,
    width: u32,
    height: u32,
    view: &ViewData<'_>,
) -> Result<(), Box<dyn std::error::Error>> {
    use crystal_ui::client::Canvas;
    let config = store.current();
    let tokens = window.tokens();
    let sidebar_w = 210.min(width);
    let page_fill = tokens.window_page;
    let card = tokens.window_panel;
    let text = tokens.text;
    let muted = tokens.text_2;
    let accent = tokens.accent;
    let on_accent = tokens.on_accent;
    let mut canvas = Canvas::new(width, height, tokens.window_glass);
    if width > sidebar_w {
        canvas.blend_rect(sidebar_w as i32, 0, width - sidebar_w, height, page_fill);
    }
    canvas.blend_rect(sidebar_w as i32, 0, 1, height, tokens.edge);
    canvas.text(24, 20, "REFRACT", accent, 2);
    let pages = ["DISPLAY", "NETWORK", "PERSONALIZATION", "PRIVACY", "ABOUT"];
    for (index, title) in pages.iter().enumerate() {
        let y = 56 + index as i32 * 46;
        if index == page {
            canvas.blend_rect(12, y - 8, 186, 36, card);
            canvas.fill_rect(12, y - 8, 4, 36, accent);
        }
        canvas.text(28, y, title, if index == page { text } else { muted }, 1);
    }
    let content_x = 238;
    canvas.text(content_x, 24, pages[page], text, 2);
    match page {
        0 => {
            card_box(&mut canvas, content_x, 76, width, card);
            canvas.text(content_x + 20, 96, "VIRTUAL DISPLAY", text, 1);
            canvas.text(
                content_x + 20,
                122,
                &format!("{} X {}", width, height),
                muted,
                1,
            );
            canvas.text(content_x + 20, 176, "Snap desktop icons to grid", text, 1);
            canvas.text(
                content_x + 20,
                204,
                if config.desktop_snap_to_grid {
                    "On"
                } else {
                    "Off"
                },
                accent,
                1,
            );
            card_box(&mut canvas, content_x, 280, width, card);
            canvas.text(content_x + 20, 300, "KEYBOARD LAYOUT", text, 1);
            canvas.text(content_x + 20, 328, &config.keyboard_layout, accent, 2);
        }
        1 => {
            card_box(&mut canvas, content_x, 76, width, card);
            canvas.text(content_x + 20, 98, "NETWORK SERVICE", text, 1);
            canvas.text(
                content_x + 20,
                126,
                view.network.label(),
                if view.network.connected() {
                    accent
                } else {
                    tokens.warn
                },
                1,
            );
            canvas.text(content_x + 20, 154, view.network.detail(), muted, 1);
            option(
                &mut canvas,
                content_x,
                200,
                180,
                44,
                "REFRESH",
                false,
                card,
                accent,
                on_accent,
                text,
            );
            canvas.text(content_x, 276, "CONTROL BOUNDARY", muted, 1);
            canvas.text(content_x, 302, "STATUS IS READ-ONLY IN V1", text, 1);
        }
        2 => {
            canvas.text(content_x, 88, "WALLPAPER", muted, 1);
            for (index, preset) in WALLPAPER_PRESETS.iter().enumerate() {
                let rect = wallpaper_chip_rect(index);
                let label = preset.as_str().to_ascii_uppercase();
                option(
                    &mut canvas,
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    &label,
                    config.wallpaper == preset.as_str(),
                    card,
                    accent,
                    on_accent,
                    text,
                );
            }
            canvas.text(content_x, 194, "BLUR LEVEL", muted, 1);
            option(
                &mut canvas,
                238,
                220,
                162,
                44,
                "LESS",
                false,
                card,
                accent,
                on_accent,
                text,
            );
            option(
                &mut canvas,
                414,
                220,
                162,
                44,
                "MORE",
                false,
                card,
                accent,
                on_accent,
                text,
            );
            canvas.text(600, 234, &config.blur.to_string(), accent, 2);
            canvas.text(content_x, 278, "ANIMATIONS", muted, 1);
            option(
                &mut canvas,
                238,
                300,
                250,
                44,
                if config.animations { "ON" } else { "OFF" },
                config.animations,
                card,
                accent,
                on_accent,
                text,
            );
            canvas.text(content_x, 372, "ACCENT", muted, 1);
            canvas.blend_rect(content_x, 398, 340, 38, card);
            canvas.fill_rect(content_x + 8, 406, 22, 22, accent);
            canvas.text(
                content_x + 44,
                412,
                &config.accent.to_ascii_uppercase(),
                text,
                1,
            );
            canvas.text(content_x, 458, "ACTIVE WALLPAPER", muted, 1);
            canvas.text(content_x, 480, &config.wallpaper, text, 1);
            if WallpaperPreset::parse(&config.wallpaper).is_none() {
                canvas.text(
                    width.saturating_sub(116) as i32,
                    480,
                    "CLICK TO RESET",
                    accent,
                    1,
                );
            }
        }
        3 => {
            card_box(&mut canvas, content_x, 76, width, card);
            canvas.text(content_x + 20, 98, "DIAGNOSTIC UPLOADS", text, 1);
            canvas.text(content_x + 20, 126, "ALWAYS OFF", accent, 1);
            canvas.text(content_x + 20, 170, "SCREEN CAPTURE", text, 1);
            canvas.text(content_x + 20, 198, "NOT EXPOSED", muted, 1);
            canvas.text(content_x + 20, 242, "REMOTE DESKTOP", text, 1);
            canvas.text(content_x + 20, 270, "NOT EXPOSED", muted, 1);
            canvas.text(content_x + 20, 314, "CLIPBOARD", text, 1);
            canvas.text(content_x + 20, 342, "FOCUSED CLIENTS ONLY", muted, 1);
        }
        _ => {
            card_box(&mut canvas, content_x, 76, width, card);
            canvas.text(content_x + 20, 98, "CRYSTAL DESKTOP", text, 2);
            canvas.text(content_x + 20, 134, "VERSION 0.1.0", accent, 1);
            canvas.text(content_x + 20, 164, "RUST WAYLAND DESKTOP", muted, 1);
            canvas.text(content_x + 20, 194, "GPL-3.0-OR-LATER", muted, 1);
            canvas.text(content_x + 20, 234, "KERNEL", text, 1);
            canvas.text(content_x + 128, 234, &view.system.kernel, muted, 1);
            canvas.text(content_x + 20, 264, "CPU", text, 1);
            canvas.text(content_x + 128, 264, &view.system.cpu, muted, 1);
            canvas.text(content_x + 20, 294, "MEMORY", text, 1);
            canvas.text(content_x + 128, 294, &view.system.memory, muted, 1);
        }
    }
    if !view.status.is_empty() {
        canvas.text(
            content_x,
            height.saturating_sub(26) as i32,
            view.status,
            accent,
            1,
        );
    }
    let mut regions = Vec::new();
    if sidebar_w > 0 && height > 0 {
        regions.push(GlassRegion {
            rect: Rect {
                x: 0,
                y: 0,
                width: sidebar_w,
                height,
            },
            radius: Theme::WINDOW_RADIUS,
            kind: GlassKind::Sidebar,
        });
    }
    if width > sidebar_w && height > 0 {
        regions.push(GlassRegion {
            rect: Rect {
                x: sidebar_w as i32,
                y: 0,
                width: width - sidebar_w,
                height,
            },
            radius: Theme::WINDOW_RADIUS,
            kind: GlassKind::Page,
        });
    }
    window.set_glass_regions(&regions)?;
    window.draw_argb(width, height, canvas.pixels())?;
    Ok(())
}

fn card_box(canvas: &mut crystal_ui::client::Canvas, x: i32, y: i32, width: u32, color: u32) {
    canvas.blend_rect(x, y, width.saturating_sub(x as u32 + 28), 168, color);
}

#[allow(clippy::too_many_arguments)]
fn option(
    canvas: &mut crystal_ui::client::Canvas,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    label: &str,
    selected: bool,
    card: u32,
    accent: u32,
    on_accent: u32,
    text: u32,
) {
    canvas.blend_rect(x, y, width, height, if selected { accent } else { card });
    canvas.text(
        x + 8,
        y + (height as i32 - 11).max(0) / 2,
        label,
        if selected { on_accent } else { text },
        1,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personalization_and_display_clicks_update_schema_v1_fields() {
        let mut config = crystal_config::Config::default();
        assert!(apply_click(0, (300.0, 300.0), &mut config));
        assert_eq!(config.keyboard_layout, "us");
        // Second chip in top row is Midnight.
        let midnight = wallpaper_chip_rect(1);
        assert!(apply_click(
            2,
            (f64::from(midnight.x + 10), f64::from(midnight.y + 8)),
            &mut config
        ));
        assert_eq!(config.wallpaper, "midnight");
        let original_blur = config.blur;
        assert!(apply_click(2, (500.0, 230.0), &mut config));
        assert_eq!(config.blur, original_blur + 4);
        assert!(apply_click(2, (300.0, 320.0), &mut config));
        assert!(!config.animations);
        assert!(apply_click(2, (300.0, 410.0), &mut config));
        assert_eq!(config.accent, "#7b5cff");
        assert!(apply_click(2, (300.0, 410.0), &mut config));
        assert_eq!(config.accent, "#d9407a");
        config.wallpaper = "/tmp/custom-wallpaper.png".into();
        assert!(apply_click(2, (300.0, 480.0), &mut config));
        assert_eq!(config.wallpaper, "aurora");
        config.validate().unwrap();
    }

    #[test]
    fn network_status_parsing_requires_completed_state() {
        assert_eq!(
            parse_wpa_status("ssid=Crystal Lab\nwpa_state=COMPLETED\n").as_deref(),
            Some("Crystal Lab")
        );
        assert_eq!(
            parse_wpa_status("ssid=Crystal Lab\nwpa_state=SCANNING\n"),
            None
        );
        let wifi = NetworkStatus::Wifi("Crystal Lab".into());
        assert!(wifi.connected());
        assert_eq!(wifi.label(), "WIFI CONNECTED");
        assert_eq!(wifi.detail(), "Crystal Lab");
        assert!(!NetworkStatus::Disconnected.connected());
    }

    #[test]
    fn system_labels_are_bounded_and_deterministic() {
        assert_eq!(truncate_text("abcdefgh", 6), "abc...");
        assert_eq!(truncate_text("éclair", 4), "é...");
    }
}
