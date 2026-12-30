//! Command-line option parsing for `crystal-comp`.

use crystal_comp::drm::DrmOptions;
use std::path::PathBuf;
use std::time::Duration;

const USAGE: &str = "crystal-comp [--backend auto|nested|drm|headless|offscreen] [--size WIDTHxHEIGHT] \
[--fixed-size WIDTHxHEIGHT] [--extra-head WIDTHxHEIGHT (offscreen, repeatable)] [--scale PERCENT|FACTOR] [--drm-device PATH] [--idle-blank SECONDS] \
[--renderer auto|vulkan|software] [--capture FILE.ppm] \
[--capture-delay-ms N] [--exit-after-capture] [--debug-app EXECUTABLE] [--debug-app-arg ARG] \
[--kiosk EXECUTABLE] [--kiosk-arg ARG] [--seamless-exit] \
[--floating] [--exit-delay-ms N] [--maximize-debug-app] [--unfocus-debug-app] [--decoration-hover minimize|maximize|close] \
[--trace-wayland=outer|inner|all] [--damage-overlay] [--frame-stats] [--debug-overlay] \
[--open start|quick-settings|centre|usage|switcher|home|overview] [--open-desktop-menu] \
[--notification SUMMARY] [--wait-for-notification] [--no-blur] [--no-animations] [--no-xwayland (Linux)] [--deterministic] \
[--log-host-pings] [--input-script FILE] [--insecure-dev-consumers] \
[--dev-allow-agent (debug builds)]";

#[derive(Default)]
pub(crate) struct Options {
    pub(crate) backend: String,
    pub(crate) size: (u32, u32),
    pub(crate) size_explicit: bool,
    pub(crate) fixed_size: bool,
    /// `--extra-head`: displays beyond the first, offscreen only.
    pub(crate) extra_heads: Vec<(u32, u32)>,
    /// Explicit `--scale` in 1/120ths (`120` = 1.0×, `150` = 1.25×, `180` = 1.5×, `240` = 2.0×).
    pub(crate) scale_120: Option<u32>,
    pub(crate) drm: DrmOptions,
    /// `--renderer` was given; otherwise Refract's choice applies.
    pub(crate) renderer_explicit: bool,
    pub(crate) capture: Option<PathBuf>,
    pub(crate) capture_delay: Duration,
    pub(crate) exit_after_capture: bool,
    pub(crate) damage_overlay: bool,
    pub(crate) frame_stats: bool,
    pub(crate) debug_overlay: bool,
    pub(crate) no_blur: bool,
    pub(crate) no_animations: bool,
    /// `--no-xwayland`: no X11 display, whatever the setting (Linux).
    #[cfg(target_os = "linux")]
    pub(crate) no_xwayland: bool,
    pub(crate) deterministic: bool,
    pub(crate) open_desktop_menu: bool,
    /// Panel or view opened at startup for goldens (`start`,
    /// `quick-settings`, `centre`, `switcher`, `home`, `overview`).
    pub(crate) open_panel: Option<String>,
    pub(crate) startup_notifications: Vec<String>,
    pub(crate) wait_for_notification: bool,
    pub(crate) debug_apps: Vec<(PathBuf, Vec<String>)>,
    /// `--kiosk`: run this one program full screen with no shell or desktop,
    /// and exit when it does (the login screen).
    pub(crate) kiosk: Option<(PathBuf, Vec<String>)>,
    /// Fade to black on exit and keep the VT in graphics mode for a flicker-free
    /// handoff between the greeter and a desktop session.
    pub(crate) seamless_exit: bool,
    pub(crate) floating: bool,
    pub(crate) acceptance_drag: bool,
    /// Pointer steps to replay (`--input-script`), for testing apps.
    pub(crate) input_script: Option<PathBuf>,
    pub(crate) log_host_pings: bool,
    /// Spawn accessibility consumers, and count executables next to the
    /// compositor as Crystal apps, even when the install is not root-owned.
    /// Development only; a command-line flag so neither configuration nor
    /// the environment can turn it on.
    pub(crate) insecure_dev_consumers: bool,
    /// The AI connection is on with full control and never asks. Debug
    /// builds only: a release build has no such argument.
    pub(crate) dev_allow_agent: bool,
    pub(crate) exit_delay: Option<Duration>,
    pub(crate) maximize_debug_app: bool,
    pub(crate) unfocus_debug_app: bool,
    pub(crate) decoration_hover: Option<String>,
}

fn parse_size(value: &str) -> Result<(u32, u32), Box<dyn std::error::Error>> {
    let (w, h) = value.split_once('x').ok_or("size must be WIDTHxHEIGHT")?;
    Ok((w.parse()?, h.parse()?))
}

fn parse_scale_120(value: &str) -> Result<u32, Box<dyn std::error::Error>> {
    let trimmed = value.trim();
    if let Some(s) = crystal_config::display_scale_120(trimmed) {
        return Ok(s);
    }
    let stripped = trimmed.trim_end_matches('%');
    let parsed: f64 = stripped
        .parse()
        .map_err(|_| format!("invalid --scale value: {value}"))?;
    let factor = if trimmed.ends_with('%') || parsed >= 10.0 {
        parsed / 100.0
    } else {
        parsed
    };
    if !factor.is_finite() || !(1.0..=4.0).contains(&factor) {
        return Err(format!("--scale must be between 100% (1.0) and 400% (4.0): {value}").into());
    }
    // Snap to quarter steps (multiples of 30 in 1/120ths) per spec.
    let quarters = (factor * 4.0).round().clamp(4.0, 16.0) as u32;
    Ok(quarters * 30)
}

pub(crate) fn resolve_scale_120(
    options: &Options,
    config: &crystal_config::Config,
    backend_scale_120: u32,
    phys_w: u32,
    phys_h: u32,
    name: &str,
) -> u32 {
    if let Some(scale) = options.scale_120 {
        return scale;
    }
    if options.deterministic {
        return 120;
    }
    if let Some(choice) = config.display_preference("display_scale", name, true)
        && let Some(scale) = crystal_config::display_scale_120(choice)
    {
        return scale;
    }
    if options.backend == "drm" {
        return crystal_config::default_scale_120_for_resolution(phys_w, phys_h);
    }
    backend_scale_120.max(120)
}

/// Parses arguments; `None` means `--help` was printed.
pub(crate) fn parse_options() -> Result<Option<Options>, Box<dyn std::error::Error>> {
    let mut options = Options {
        backend: "auto".into(),
        size: (1280, 720),
        ..Options::default()
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} requires a value"));
        match arg.as_str() {
            "--backend" => options.backend = value("--backend")?,
            "--size" => {
                options.size = parse_size(&value("--size")?)?;
                options.size_explicit = true;
            }
            "--fixed-size" => {
                options.size = parse_size(&value("--fixed-size")?)?;
                options.size_explicit = true;
                options.fixed_size = true;
            }
            "--extra-head" => options
                .extra_heads
                .push(parse_size(&value("--extra-head")?)?),
            "--scale" => options.scale_120 = Some(parse_scale_120(&value("--scale")?)?),
            "--drm-device" => options.drm.device = Some(value("--drm-device")?.into()),
            "--renderer" => {
                options.drm.renderer = value("--renderer")?.parse()?;
                options.renderer_explicit = true;
            }
            "--idle-blank" => {
                let seconds: u64 = value("--idle-blank")?.parse()?;
                options.drm.idle_blank = (seconds > 0).then(|| Duration::from_secs(seconds));
            }
            "--capture" => options.capture = Some(value("--capture")?.into()),
            "--capture-delay-ms" => {
                options.capture_delay =
                    Duration::from_millis(value("--capture-delay-ms")?.parse()?);
            }
            "--exit-after-capture" => options.exit_after_capture = true,
            "--damage-overlay" => options.damage_overlay = true,
            "--frame-stats" => options.frame_stats = true,
            "--debug-overlay" => options.debug_overlay = true,
            "--no-blur" => options.no_blur = true,
            "--no-animations" => options.no_animations = true,
            #[cfg(target_os = "linux")]
            "--no-xwayland" => options.no_xwayland = true,
            "--deterministic" => options.deterministic = true,
            "--open" => {
                let panel = value("--open")?;
                if !matches!(
                    panel.as_str(),
                    "start"
                        | "quick-settings"
                        | "centre"
                        | "usage"
                        | "switcher"
                        | "home"
                        | "overview"
                ) {
                    return Err(
                        "--open takes start, quick-settings, centre, usage, switcher, home, \
                         or overview"
                            .into(),
                    );
                }
                options.open_panel = Some(panel);
            }
            "--open-desktop-menu" => options.open_desktop_menu = true,
            "--notification" => options.startup_notifications.push(value("--notification")?),
            "--wait-for-notification" => options.wait_for_notification = true,
            "--debug-app" => options
                .debug_apps
                .push((value("--debug-app")?.into(), Vec::new())),
            "--debug-app-arg" => options
                .debug_apps
                .last_mut()
                .ok_or("--debug-app-arg requires a preceding --debug-app")?
                .1
                .push(value("--debug-app-arg")?),
            "--kiosk" => options.kiosk = Some((value("--kiosk")?.into(), Vec::new())),
            "--kiosk-arg" => options
                .kiosk
                .as_mut()
                .ok_or("--kiosk-arg requires a preceding --kiosk")?
                .1
                .push(value("--kiosk-arg")?),
            "--seamless-exit" => {
                options.seamless_exit = true;
                options.drm.seamless_exit = true;
            }
            "--acceptance-drag" => options.acceptance_drag = true,
            "--input-script" => {
                options.input_script = Some(PathBuf::from(value("--input-script")?));
            }
            "--log-host-pings" => options.log_host_pings = true,
            "--insecure-dev-consumers" => options.insecure_dev_consumers = true,
            #[cfg(debug_assertions)]
            "--dev-allow-agent" => {
                options.dev_allow_agent = true;
                options.insecure_dev_consumers = true;
            }
            #[cfg(not(debug_assertions))]
            "--dev-allow-agent" => {
                return Err("--dev-allow-agent exists only in debug builds".into());
            }
            "--floating" => options.floating = true,
            "--exit-delay-ms" => {
                options.exit_delay =
                    Some(Duration::from_millis(value("--exit-delay-ms")?.parse()?));
            }
            "--maximize-debug-app" => options.maximize_debug_app = true,
            "--unfocus-debug-app" => options.unfocus_debug_app = true,
            "--decoration-hover" => {
                let control = value("--decoration-hover")?;
                if !matches!(control.as_str(), "minimize" | "maximize" | "close") {
                    return Err("--decoration-hover takes minimize, maximize, or close".into());
                }
                options.decoration_hover = Some(control);
            }
            value if value.starts_with("--trace-wayland=") => {
                match value.trim_start_matches("--trace-wayland=") {
                    "outer" => crystal_wayland::set_outer_trace(true),
                    "inner" => crystal_wayland::set_inner_trace(true),
                    "all" => {
                        crystal_wayland::set_outer_trace(true);
                        crystal_wayland::set_inner_trace(true);
                    }
                    _ => return Err("trace target must be outer, inner, or all".into()),
                }
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(None);
            }
            _ => return Err(format!("unknown argument: {arg}").into()),
        }
    }
    if options.acceptance_drag
        && (!options.floating
            || !options.damage_overlay
            || !options.deterministic
            || options.capture.is_none()
            || options.exit_after_capture
            || options.debug_apps.len() != 1)
    {
        return Err("--acceptance-drag requires a deterministic capture, floating layout, damage overlay, and one debug app".into());
    }
    if options.backend == "auto" {
        options.backend = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            "nested".into()
        } else {
            "drm".into()
        };
    }
    Ok(Some(options))
}
