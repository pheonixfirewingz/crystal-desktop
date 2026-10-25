use crystal_core::{
    Backend, DebugSnapshot, DesktopState, HeadlessBackend, InputEvent, LayerKind, SurfaceLayer,
    render_desktop, write_ppm,
};
use crystal_nested::NestedBackend;
use crystal_sys::fd::AsFd;
use std::path::PathBuf;

struct ShellProcess {
    child: std::process::Child,
    started: std::time::Instant,
}

impl ShellProcess {
    fn exited(&mut self) -> std::io::Result<bool> {
        Ok(self.child.try_wait()?.is_some())
    }
    fn was_stable(&self) -> bool {
        self.started.elapsed() >= std::time::Duration::from_secs(10)
    }
}

impl Drop for ShellProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn spawn_shell(
    inner: &crystal_inner::InnerServer,
    startup_notifications: &[String],
    animations_disabled: bool,
    deterministic: bool,
    open_desktop_menu: bool,
    open_tray_popup: Option<&str>,
) -> std::io::Result<ShellProcess> {
    let (server, client) = crystal_sys::net::UnixStream::pair()?;
    let executable = std::env::var_os("CRYSTAL_SHELL_EXECUTABLE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let mut path = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("."));
            path.set_file_name("crystal-shell");
            path
        });
    let mut command = std::process::Command::new(executable);
    command.env("CRYSTAL_SHELL_FD", "3");
    command.env("WAYLAND_DISPLAY", inner.display_name());
    if animations_disabled {
        command.env("CRYSTAL_DISABLE_ANIMATIONS", "1");
    }
    if deterministic {
        command.env("CRYSTAL_DETERMINISTIC", "1");
    }
    if open_desktop_menu {
        command.env("CRYSTAL_OPEN_DESKTOP_MENU", "1");
    }
    if let Some(kind) = open_tray_popup {
        command.env("CRYSTAL_OPEN_TRAY_POPUP", kind);
    }
    if !startup_notifications.is_empty() {
        command.env(
            "CRYSTAL_STARTUP_NOTIFICATIONS",
            startup_notifications.join("\u{1f}"),
        );
    }
    let child = crystal_sys::process::spawn_with_fd(&mut command, client.as_fd(), 3)?;
    drop(client);
    inner.attach_shell(server);
    Ok(ShellProcess {
        child,
        started: std::time::Instant::now(),
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut size = (1280, 720);
    let mut size_explicit = false;
    let mut capture: Option<PathBuf> = None;
    let mut capture_delay = std::time::Duration::ZERO;
    let mut backend_name = String::from("headless");
    let mut damage_overlay = false;
    let mut debug_overlay = false;
    let mut no_blur = false;
    let mut no_animations = false;
    let mut deterministic = false;
    let mut fixed_size = false;
    let mut launcher_open = false;
    let mut open_desktop_menu = false;
    let mut open_tray_popup: Option<String> = None;
    let mut startup_notifications = Vec::new();
    let mut wait_for_notification = false;
    let mut debug_app: Option<PathBuf> = None;
    let mut debug_app_args = Vec::new();
    let mut maximize_debug_app = false;
    let mut unfocus_debug_app = false;
    let mut decoration_hover: Option<String> = None;
    let mut exit_after_capture = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--backend" => {
                backend_name = args.next().ok_or("--backend requires nested or headless")?;
            }
            "--size" => {
                size_explicit = true;
                let value = args.next().ok_or("--size requires WIDTHxHEIGHT")?;
                let (w, h) = value.split_once('x').ok_or("size must be WIDTHxHEIGHT")?;
                size = (w.parse()?, h.parse()?);
            }
            "--capture" => {
                capture = Some(PathBuf::from(
                    args.next().ok_or("--capture requires a path")?,
                ))
            }
            "--capture-delay-ms" => {
                capture_delay = std::time::Duration::from_millis(
                    args.next()
                        .ok_or("--capture-delay-ms requires milliseconds")?
                        .parse()?,
                );
            }
            "--damage-overlay" => damage_overlay = true,
            "--debug-overlay" => debug_overlay = true,
            "--open-launcher" => launcher_open = true,
            "--open-desktop-menu" => open_desktop_menu = true,
            "--open-tray-popup" => open_tray_popup = Some("sound".into()),
            "--open-network-popup" => open_tray_popup = Some("network".into()),
            "--open-battery-popup" => open_tray_popup = Some("battery".into()),
            "--notification" => {
                startup_notifications.push(args.next().ok_or("--notification requires a summary")?);
            }
            "--wait-for-notification" => wait_for_notification = true,
            "--debug-app" => {
                debug_app = Some(PathBuf::from(
                    args.next()
                        .ok_or("--debug-app requires an executable path")?,
                ));
            }
            "--debug-app-arg" => {
                debug_app_args.push(args.next().ok_or("--debug-app-arg requires a value")?);
            }
            "--maximize-debug-app" => maximize_debug_app = true,
            "--unfocus-debug-app" => unfocus_debug_app = true,
            "--decoration-hover" => {
                decoration_hover = Some(
                    args.next()
                        .ok_or("--decoration-hover requires minimize, maximize, or close")?,
                )
            }
            "--exit-after-capture" => exit_after_capture = true,
            "--no-blur" => no_blur = true,
            "--no-animations" => no_animations = true,
            "--deterministic" => deterministic = true,
            "--fixed-size" => {
                fixed_size = true;
                size_explicit = true;
                let value = args.next().ok_or("--fixed-size requires WIDTHxHEIGHT")?;
                let (w, h) = value
                    .split_once('x')
                    .ok_or("fixed size must be WIDTHxHEIGHT")?;
                size = (w.parse()?, h.parse()?);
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
                println!(
                    "crystal-comp --backend nested|headless [--size WIDTHxHEIGHT] [--capture FILE.ppm] [--capture-delay-ms N] [--debug-app EXECUTABLE] [--debug-app-arg ARG] [--exit-after-capture] [--trace-wayland=outer|inner|all] [--damage-overlay] [--debug-overlay] [--open-launcher] [--open-desktop-menu] [--open-tray-popup] [--notification SUMMARY] [--wait-for-notification] [--no-blur] [--no-animations] [--deterministic] [--fixed-size WIDTHxHEIGHT]"
                );
                return Ok(());
            }
            _ => return Err(format!("unknown argument: {arg}").into()),
        }
    }
    match backend_name.as_str() {
        "headless" => {
            let mut backend = HeadlessBackend::new(size.0, size.1)?;
            render_desktop(&mut backend)?;
            let capture = capture.unwrap_or_else(|| PathBuf::from("crystal.ppm"));
            backend.capture_ppm(&capture)?;
            println!(
                "captured deterministic {}x{} frame to {}",
                size.0,
                size.1,
                capture.display()
            );
        }
        "nested" => {
            let mut backend = NestedBackend::connect_with_persistence(
                size.0,
                size.1,
                fixed_size,
                !size_explicit && !deterministic,
            )?;
            println!(
                "host shortcut inhibition: {}",
                if backend.shortcut_inhibition_available() {
                    "available"
                } else {
                    "unavailable (Right Alt is Crystal Super)"
                }
            );
            let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is unset")?;
            let inner = crystal_inner::InnerServer::start(std::path::Path::new(&runtime))?;
            inner.set_launcher_visible(launcher_open);
            println!("inner Wayland display: {}", inner.display_name());
            let mut shell = match spawn_shell(
                &inner,
                &startup_notifications,
                no_animations,
                deterministic,
                open_desktop_menu,
                open_tray_popup.as_deref(),
            ) {
                Ok(shell) => Some(shell),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    eprintln!(
                        "crystal-shell is not built; run `cargo build --workspace` or set CRYSTAL_SHELL_EXECUTABLE"
                    );
                    None
                }
                Err(error) => return Err(error.into()),
            };
            let supervise_shell = shell.is_some();
            let mut debug_child = debug_app
                .as_ref()
                .map(|executable| {
                    let mut command = std::process::Command::new(executable);
                    command
                        .args(&debug_app_args)
                        .env("WAYLAND_DISPLAY", inner.display_name());
                    if deterministic {
                        command.env("CRYSTAL_DETERMINISTIC", "1");
                    }
                    command.spawn()
                })
                .transpose()?;
            let mut shell_restart_at = std::time::Instant::now();
            let mut shell_backoff = std::time::Duration::from_millis(100);
            let mut desktop = DesktopState::new(size.0, size.1);
            desktop.set_damage_overlay(damage_overlay);
            desktop.set_debug_overlay(debug_overlay);
            desktop.set_deterministic_metrics(deterministic);
            desktop.set_blur_enabled(!no_blur);
            let (mut compositor_config, _) =
                crystal_config::ConfigStore::open_resilient(crystal_config::config_path()?)?;
            let mut compositor_config_watcher =
                crystal_config::ConfigWatcher::new(compositor_config.path())?;
            desktop.set_blur_radius(u32::from(compositor_config.current().blur));
            desktop
                .set_light_theme(compositor_config.current().theme == crystal_config::Theme::Light);
            let mut captured = false;
            let mut scenario_applied = false;
            let capture_started = std::time::Instant::now();
            let mut running = true;
            loop {
                if compositor_config_watcher.changed()?
                    && compositor_config.reload().unwrap_or(false)
                {
                    desktop.set_blur_radius(u32::from(compositor_config.current().blur));
                    desktop.set_light_theme(
                        compositor_config.current().theme == crystal_config::Theme::Light,
                    );
                }
                if let Some(process) = shell.as_mut()
                    && process.exited()?
                {
                    if process.was_stable() {
                        shell_backoff = std::time::Duration::from_millis(100);
                    }
                    eprintln!(
                        "crystal-shell exited; restarting in {}ms",
                        shell_backoff.as_millis()
                    );
                    shell = None;
                    shell_restart_at = std::time::Instant::now() + shell_backoff;
                    shell_backoff = (shell_backoff * 2).min(std::time::Duration::from_secs(8));
                }
                if supervise_shell
                    && shell.is_none()
                    && std::time::Instant::now() >= shell_restart_at
                {
                    match spawn_shell(
                        &inner,
                        &startup_notifications,
                        no_animations,
                        deterministic,
                        open_desktop_menu,
                        open_tray_popup.as_deref(),
                    ) {
                        Ok(process) => {
                            shell = Some(process);
                        }
                        Err(error) => {
                            eprintln!("failed to restart crystal-shell: {error}");
                            shell_restart_at = std::time::Instant::now() + shell_backoff;
                            shell_backoff =
                                (shell_backoff * 2).min(std::time::Duration::from_secs(8));
                        }
                    }
                }
                if let Some(keymap) = backend.take_host_keymap() {
                    inner.set_keymap(keymap.format, keymap.fd, keymap.size);
                }
                if inner.take_terminal_request() {
                    let mut executable = std::env::current_exe()?;
                    executable.set_file_name("crystal-onyx");
                    if let Err(error) = std::process::Command::new(executable)
                        .env("WAYLAND_DISPLAY", inner.display_name())
                        .spawn()
                    {
                        eprintln!("failed to launch Onyx for Super+T: {error}");
                    }
                }
                let (output_width, output_height) = backend.size();
                inner.set_output_size(output_width, output_height);
                let surfaces = inner.surfaces();
                if !scenario_applied
                    && let Some(surface) = surfaces
                        .iter()
                        .find(|surface| surface.kind == crystal_inner::SurfaceKind::Application)
                    && surface.width <= output_width.saturating_mul(55).div_ceil(100)
                    && surface.height
                        <= output_height
                            .saturating_sub(48)
                            .saturating_mul(60)
                            .div_ceil(100)
                {
                    if maximize_debug_app {
                        inner.window_action(
                            surface.client_id,
                            surface.surface_id,
                            crystal_inner::WindowAction::Maximize(true),
                        );
                    }
                    if unfocus_debug_app {
                        inner.clear_window_focus();
                    }
                    if let Some(control) = decoration_hover.as_deref() {
                        let layout = crystal_renderer::DecorationLayout::new(
                            crystal_renderer::Rect {
                                x: surface.x,
                                y: surface.y,
                                width: surface.width,
                                height: surface.height,
                            },
                            surface.maximized,
                        );
                        let rect = match control {
                            "minimize" => layout.minimize,
                            "maximize" => layout.maximize,
                            "close" => layout.close,
                            _ => return Err("invalid decoration hover".into()),
                        };
                        inner.forward_input(InputEvent::PointerMotion {
                            x: f64::from(rect.x + 2),
                            y: f64::from(rect.y + 2),
                        });
                    }
                    scenario_applied = true;
                }
                let shell_ready = surfaces
                    .iter()
                    .any(|surface| surface.kind == crystal_inner::SurfaceKind::Panel)
                    && inner.shell_ready();
                let launcher_ready = !launcher_open
                    || surfaces
                        .iter()
                        .any(|surface| surface.kind == crystal_inner::SurfaceKind::Overlay);
                let notification_ready = (!wait_for_notification
                    && startup_notifications.is_empty())
                    || surfaces
                        .iter()
                        .any(|surface| surface.kind == crystal_inner::SurfaceKind::Notification);
                let debug_app_ready = debug_child.is_none()
                    || surfaces
                        .iter()
                        .any(|surface| surface.kind == crystal_inner::SurfaceKind::Application);
                let debug = inner.debug_state();
                desktop.set_layers(
                    surfaces
                        .into_iter()
                        .map(|surface| SurfaceLayer {
                            x: surface.x,
                            y: surface.y,
                            width: surface.width,
                            height: surface.height,
                            pixels: surface.pixels,
                            kind: match surface.kind {
                                crystal_inner::SurfaceKind::Wallpaper => LayerKind::Wallpaper,
                                crystal_inner::SurfaceKind::Desktop => LayerKind::Desktop,
                                crystal_inner::SurfaceKind::Application => LayerKind::Application,
                                crystal_inner::SurfaceKind::Subsurface => LayerKind::Subsurface,
                                crystal_inner::SurfaceKind::Popup => LayerKind::Popup,
                                crystal_inner::SurfaceKind::Panel => LayerKind::Panel,
                                crystal_inner::SurfaceKind::TrayPopup => LayerKind::Overlay,
                                crystal_inner::SurfaceKind::Notification => LayerKind::Notification,
                                crystal_inner::SurfaceKind::Overlay => LayerKind::Overlay,
                            },
                            argb: surface.argb,
                            decoration: (surface.kind == crystal_inner::SurfaceKind::Application)
                                .then_some(crystal_core::DecorationMetadata {
                                    app_id: surface.app_id,
                                    focused: surface.focused,
                                    title: surface.title,
                                    maximized: surface.maximized,
                                    fullscreen: surface.fullscreen,
                                    hovered_control: surface.decoration_hover,
                                }),
                        })
                        .collect(),
                );
                desktop.set_debug_snapshot(DebugSnapshot {
                    surface_count: debug.surface_count,
                    focused_window: debug.focused_window,
                    workspace: debug.workspace,
                    protocol_errors: debug.protocol_errors,
                });
                if desktop.render(&mut backend)? {
                    inner.presented();
                }
                if !captured
                    && capture_started.elapsed() >= capture_delay
                    && (!supervise_shell || (shell_ready && launcher_ready && notification_ready))
                    && debug_app_ready
                    && let Some(path) = capture.as_deref()
                {
                    let (width, height) = backend.size();
                    write_ppm(path, backend.framebuffer(), width, height)?;
                    captured = true;
                    if exit_after_capture {
                        running = false;
                    }
                }
                while let Some(event) = backend.poll_event()? {
                    if !deterministic
                        && !matches!(
                            event,
                            InputEvent::Key {
                                key: 87 | 88,
                                pressed: true
                            }
                        )
                    {
                        inner.forward_input(event);
                    }
                    if !deterministic
                        && matches!(
                            event,
                            InputEvent::Key {
                                key: 87,
                                pressed: true
                            }
                        )
                    {
                        backend.toggle_fullscreen()?;
                    }
                    if !deterministic || matches!(event, InputEvent::Close) {
                        running &= desktop.handle_input(event);
                    }
                }
                if !running {
                    break;
                }
            }
            if let Some(mut child) = debug_child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        _ => return Err(format!("unsupported backend: {backend_name}").into()),
    }
    Ok(())
}
