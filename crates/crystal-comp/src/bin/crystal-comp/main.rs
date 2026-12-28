mod apps;
mod options;
mod scenario;
mod supervise;
mod touch;

use apps::{browser_command, terminal_command};
use crystal_comp::a11y::ConsumerKind;
use crystal_comp::desktop::{
    Backend, DebugSnapshot, DesktopState, HeadlessBackend, InputEvent, LayerKind, PresentedFrame,
    SurfaceLayer, render_desktop, write_ppm,
};
use crystal_comp::drm::{DrmBackend, RendererChoice};
use crystal_comp::inner::{InnerServer, SurfaceKind, SurfaceSnapshot};
use crystal_comp::nested::NestedBackend;
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::poll::PollFd;
use options::{Options, parse_options, resolve_scale_120};
use scenario::{CAPTURE_SETTLE, Capture, InputScript, Scenario, write_capture};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};
#[cfg(target_os = "linux")]
use supervise::start_xwayland;
use supervise::{
    ConsumerSupervisor, SessionChild, ShellSupervisor, client_env, sibling_executable,
    spawn_debug_apps, spawn_desktop, with_exit_notifier,
};

const KEY_F11: u32 = 87;
const KEY_F12: u32 = 88;
/// Pace of frame callbacks released without a rendered frame.
const FRAME_INTERVAL: Duration = Duration::from_micros(16_667);
/// 30 Hz frame pacing when Power saver is enabled.
const POWER_SAVER_FRAME_INTERVAL: Duration = Duration::from_micros(33_333);
/// How long the visual bell tints the screen, and the least time between
/// two (photosensitivity: at most two flashes a second).
const BELL_FLASH_TIME: Duration = Duration::from_millis(150);
const BELL_FLASH_INTERVAL: Duration = Duration::from_millis(500);

/// Fallback deadline for waiting on the initial shell or kiosk frame so a
/// broken child can never leave the display permanently blank.
const STARTUP_READY_TIMEOUT: Duration = Duration::from_secs(3);
/// Duration of the entrance reveal fade from black once the first frame is ready.
const FADE_IN_DURATION: Duration = Duration::from_millis(340);
/// Duration of the exit fade to black before a `--seamless-exit` handoff.
const FADE_OUT_DURATION: Duration = Duration::from_millis(220);
/// Hard cap on waiting for the final fade-out flip to finish.
const FADE_OUT_HARD_CAP: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScreenTransition {
    WaitingForStartup {
        deadline: Instant,
    },
    FadeIn {
        started: Instant,
    },
    Idle,
    FadeOut {
        started: Instant,
        final_presented: bool,
    },
}

impl ScreenTransition {
    fn fade_in_alpha(elapsed: Duration) -> u8 {
        let t = (elapsed.as_secs_f32() / FADE_IN_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        let inv = 1.0 - t;
        (inv * inv * inv * 255.0).round().clamp(0.0, 255.0) as u8
    }

    fn fade_out_alpha(elapsed: Duration) -> u8 {
        let t = (elapsed.as_secs_f32() / FADE_OUT_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        let eased = if t < 0.5 {
            4.0 * t * t * t
        } else {
            let u = -2.0 * t + 2.0;
            1.0 - (u * u * u) / 2.0
        };
        (eased * 255.0).round().clamp(0.0, 255.0) as u8
    }

    fn is_fading(self) -> bool {
        matches!(self, Self::FadeIn { .. } | Self::FadeOut { .. })
    }
}

fn to_phys_rect(x: i32, y: i32, w: u32, h: u32, scale_120: u32) -> crystal_renderer::Rect {
    if scale_120 <= 120 {
        return crystal_renderer::Rect {
            x,
            y,
            width: w,
            height: h,
        };
    }
    let s = f64::from(scale_120) / 120.0;
    let x0 = (f64::from(x) * s).round() as i32;
    let y0 = (f64::from(y) * s).round() as i32;
    let x1 = (f64::from(x + w as i32) * s).round() as i32;
    let y1 = (f64::from(y + h as i32) * s).round() as i32;
    crystal_renderer::Rect {
        x: x0,
        y: y0,
        width: x1.saturating_sub(x0).max(1) as u32,
        height: y1.saturating_sub(y0).max(1) as u32,
    }
}

fn main() -> std::process::ExitCode {
    // Under crystal-greeter, input devices come from its root worker, which
    // revokes them when another VT comes up; first, before any thread.
    match crystal_sys::input::take_inherited_device_broker() {
        Ok(true) => eprintln!("crystal-comp: input devices through the greeter's broker"),
        Ok(false) => {}
        Err(error) => eprintln!("crystal-comp: no input device broker: {error}"),
    }
    // Surface buffers are large; give them back to the system when freed.
    let _ = crystal_sys::process::return_large_allocations();
    // Run the compositor (and its worker threads) on efficiency cores when
    // available so P-cores can stay in deep sleep; user apps launched through
    // `crystal_sys::process::spawn` restore the full CPU mask.
    let _ = crystal_sys::process::prefer_efficiency_cores();
    // Every client's pools, dma-bufs, and timelines hold descriptors here;
    // the conventional soft limit of 1024 is far too low for that. Children
    // get the old limit back.
    let _ = crystal_sys::process::raise_open_file_limit();
    match start() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("crystal-comp: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn start() -> Result<(), Box<dyn std::error::Error>> {
    let Some(options) = parse_options()? else {
        return Ok(());
    };
    match options.backend.as_str() {
        "headless" => {
            let mut backend = HeadlessBackend::new(options.size.0, options.size.1)?;
            render_desktop(&mut backend)?;
            let capture = options
                .capture
                .clone()
                .unwrap_or_else(|| PathBuf::from("crystal.ppm"));
            backend.capture_ppm(&capture)?;
            println!(
                "captured deterministic {}x{} frame to {}",
                options.size.0,
                options.size.1,
                capture.display()
            );
            Ok(())
        }
        "nested" => {
            let mut backend = NestedBackend::connect_with_persistence(
                options.size.0,
                options.size.1,
                options.fixed_size,
                !options.size_explicit && !options.deterministic,
            )?;
            backend.set_log_host_pings(options.log_host_pings);
            println!(
                "host shortcut inhibition: {}",
                if backend.shortcut_inhibition_available() {
                    "available"
                } else {
                    "unavailable (Right Alt is Crystal Super)"
                }
            );
            run(backend, &options)
        }
        // Opened before any thread exists: it blocks the session signals.
        "drm" => {
            let mut drm = options.drm.clone();
            if !options.renderer_explicit && !options.deterministic && configured_software()? {
                drm.renderer = RendererChoice::Software;
            }
            run(DrmBackend::open(&drm)?, &options)
        }
        // The full session composed by Vulkan into an image nobody sees:
        // tests the GPU renderer and client dma-bufs without a display.
        "offscreen" => {
            let device = crystal_sys::gpu::Device::open_hardware(None)?;
            let mut gpu =
                crystal_comp::gpu::GpuPainter::new(device, options.size.0, options.size.1)?;
            gpu.add_offscreen_target()?;
            run(crystal_comp::gpu::OffscreenBackend::new(gpu), &options)
        }
        other => Err(format!("unsupported backend: {other}").into()),
    }
}

/// Refract › Displays › Rendering is Software. Read once at start: the
/// renderer, and the GPU buffers and environment every client gets from it,
/// are fixed for the session.
fn configured_software() -> Result<bool, Box<dyn std::error::Error>> {
    let (store, _) = crystal_config::ConfigStore::open_resilient(crystal_config::config_path()?)?;
    Ok(store.current().software_rendering())
}

/// Modifiers as the lock screen sees them, for the screen reader's keys
/// there (the inner server, which handles them otherwise, gets no keys
/// while locked).
#[derive(Default)]
struct LockKeys {
    super_down: bool,
    ctrl: bool,
    alt: bool,
    shift: bool,
    /// Keys whose press was taken: their release is taken too.
    held: Vec<u32>,
}

impl LockKeys {
    /// Takes `key` when it is the screen reader shortcut or, while a
    /// reader listens, a Super+Alt reader command. Modifiers always pass
    /// on to the lock screen.
    fn take(
        &mut self,
        key: u32,
        pressed: bool,
        inner: &InnerServer,
        shortcuts: &std::collections::BTreeMap<String, String>,
    ) -> bool {
        match key {
            125 | 126 => self.super_down = pressed,
            29 | 97 => self.ctrl = pressed,
            56 | 100 => self.alt = pressed,
            42 | 54 => self.shift = pressed,
            _ => {
                if !pressed {
                    let held = self.held.len();
                    self.held.retain(|&k| k != key);
                    return self.held.len() != held;
                }
                let mods = u8::from(self.shift)
                    | (u8::from(self.ctrl) << 1)
                    | (u8::from(self.alt) << 2)
                    | (u8::from(self.super_down) << 3);
                let toggle = crystal_config::effective_shortcut(
                    shortcuts,
                    crystal_config::ShortcutAction::ToggleScreenReader,
                );
                let taken = if toggle == Some(crystal_config::KeyCombo::new(mods, key)) {
                    inner.request_screen_reader_toggle();
                    true
                } else if self.super_down
                    && self.alt
                    && !self.ctrl
                    && inner.reader_listening()
                    && let Some(command) =
                        crystal_wayland::a11y::wire::command_for_key(key, self.shift)
                {
                    inner.reader_command(command);
                    true
                } else {
                    false
                };
                if taken && self.held.len() < 16 {
                    self.held.push(key);
                }
                return taken;
            }
        }
        false
    }
}

fn layer(surface: SurfaceSnapshot, scale_120: u32) -> SurfaceLayer {
    let phys = to_phys_rect(
        surface.x,
        surface.y,
        surface.width,
        surface.height,
        scale_120,
    );
    let decoration = (surface.kind == SurfaceKind::Application).then_some(
        crystal_comp::desktop::DecorationMetadata {
            app_id: surface.app_id,
            focused: surface.focused,
            title: surface.title,
            maximized: surface.maximized,
            fullscreen: surface.fullscreen,
            tiled: surface.tiled,
            hovered_control: surface.decoration_hover,
            buffer_size: Some(surface.buffer_size),
            flat: surface.flat,
            scaled: surface.scaled,
            client_decorated: surface.client_decorated,
            icon: surface.icon.as_ref().and_then(|icon| icon.titlebar.clone()),
        },
    );
    // A trimmed surface is drawn as just the part its pixels hold (in buffer pixels).
    let (x, y, width, height, buffer_size, scale_buffer) =
        if let Some(bounds) = surface.pixel_bounds {
            (
                phys.x + bounds.x,
                phys.y + bounds.y,
                bounds.width,
                bounds.height,
                Some((bounds.width, bounds.height)),
                false,
            )
        } else {
            let needs_scale = if surface.kind == SurfaceKind::Application {
                scale_120 != 120 && surface.buffer_size != (phys.width, phys.height)
            } else {
                surface.buffer_size != (phys.width, phys.height)
            };
            (
                phys.x,
                phys.y,
                phys.width,
                phys.height,
                Some(surface.buffer_size),
                needs_scale,
            )
        };
    SurfaceLayer {
        client_id: surface.client_id,
        surface_id: surface.surface_id,
        x,
        y,
        width,
        height,
        pixels: surface.pixels,
        kind: match surface.kind {
            SurfaceKind::Wallpaper => LayerKind::Wallpaper,
            SurfaceKind::Desktop => LayerKind::Desktop,
            SurfaceKind::Application => LayerKind::Application,
            SurfaceKind::Subsurface => LayerKind::Subsurface,
            SurfaceKind::Popup => LayerKind::Popup,
            SurfaceKind::Panel => LayerKind::Panel,
            SurfaceKind::TrayPopup | SurfaceKind::Overlay => LayerKind::Overlay,
            SurfaceKind::Notification => LayerKind::Notification,
        },
        argb: surface.argb,
        decoration,
        glass_regions: trim_glass(surface.glass_regions, surface.pixel_bounds),
        history: surface.history,
        dmabuf: surface.dmabuf,
        source_offset: surface.source_offset,
        buffer_transform: surface.buffer_transform,
        buffer_size,
        scale_buffer,
        color: surface.color,
        alpha_multiplier: surface.alpha_multiplier,
        hints: surface.hints,
    }
}

/// Moves surface-relative glass regions into a trimmed layer's space. They
/// are not clipped, so a region keeps its rounded shape as drawn.
fn trim_glass(
    regions: std::sync::Arc<[crystal_renderer::GlassRegion]>,
    bounds: Option<crystal_renderer::Rect>,
) -> std::sync::Arc<[crystal_renderer::GlassRegion]> {
    match bounds {
        Some(bounds) if !regions.is_empty() && (bounds.x, bounds.y) != (0, 0) => regions
            .iter()
            .map(|region| crystal_renderer::GlassRegion {
                rect: crystal_renderer::Rect {
                    x: region.rect.x - bounds.x,
                    y: region.rect.y - bounds.y,
                    ..region.rect
                },
                ..*region
            })
            .collect(),
        _ => regions,
    }
}

/// Offers client dma-bufs while the backend's renderer can draw them.
fn sync_client_buffers<B: Backend>(inner: &InnerServer, backend: &B) -> std::io::Result<()> {
    match backend.client_buffer_formats() {
        Some((device, formats)) if !inner.dmabuf_enabled() => inner.enable_dmabuf(
            device,
            formats,
            backend.scanout_formats(),
            backend.syncobj_device(),
        ),
        None if inner.dmabuf_enabled() => {
            inner.disable_dmabuf();
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Mean Rec. 709 luma of the configured wallpaper (preset or custom PNG,
/// JPEG, or BMP),
/// used before a wallpaper surface is mapped and in `--kiosk` mode where no
/// wallpaper layer exists.
fn provisional_wallpaper_luma(configured: &str) -> Option<f32> {
    if let Some(preset) = crystal_config::WallpaperPreset::parse(configured) {
        return Some(preset.nominal_luma());
    }
    let path = if let Some(relative) = configured.strip_prefix("~/")
        && let Some(home) = crystal_sys::dirs::home()
    {
        home.join(relative)
    } else {
        PathBuf::from(configured)
    };
    // PNG, JPEG, or BMP, as the shell draws them; capped like any image.
    const MAX_FILE: u64 = 64 << 20;
    const MAX_PIXELS: usize = 8192 * 8192;
    // A mean needs only a small picture: a JPEG decodes at 1/8 size
    // (DCT scaling) and a PNG shrinks row by row as it streams, so the
    // full-size image is never held.
    const COVER: u32 = 64;
    let image = std::fs::File::open(&path).and_then(|file| {
        let mut data = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(file, MAX_FILE), &mut data)?;
        let head = &data[..data.len().min(512)];
        match crystal_renderer::PictureFormat::sniff(head, None) {
            Some(crystal_renderer::PictureFormat::Jpeg) => {
                // The most reduction that still covers COVER×COVER.
                let (width, height) = crystal_renderer::jpeg_size(&data).unwrap_or((0, 0));
                let reduce = [8, 4, 2]
                    .into_iter()
                    .find(|&reduce| width / reduce >= COVER && height / reduce >= COVER)
                    .unwrap_or(1);
                crystal_renderer::decode_jpeg_reduced(&data, MAX_PIXELS, reduce)
                    .map(|jpeg| jpeg.image)
            }
            _ => crystal_renderer::decode_picture_to_cover(
                &data,
                COVER,
                COVER,
                (4 * COVER * COVER) as usize,
                MAX_PIXELS,
            ),
        }
    });
    let Ok(image) = image else {
        return Some(crystal_config::WallpaperPreset::Aurora.nominal_luma());
    };
    if image.pixels.is_empty() {
        return Some(crystal_config::WallpaperPreset::Aurora.nominal_luma());
    }
    Some(mean_luma(&image))
}

/// The mean Rec. 709 luma of `image` over a dark backdrop, from at most
/// about 4096 samples.
fn mean_luma(image: &crystal_renderer::ArgbImage) -> f32 {
    let step = (image.pixels.len() / 4096).max(1);
    let mut sum = 0.0f64;
    let mut count = 0usize;
    for &pixel in image.pixels.iter().step_by(step) {
        let opaque = if (pixel >> 24) < 255 {
            crystal_renderer::over(0xff05_070c, pixel)
        } else {
            pixel
        };
        sum += f64::from(crystal_renderer::rgb_luma([
            ((opaque >> 16) & 255) as u8,
            ((opaque >> 8) & 255) as u8,
            (opaque & 255) as u8,
        ]));
        count += 1;
    }
    (sum / count.max(1) as f64) as f32
}

/// Keyboard, pointer, and screen-off preferences for backends that read
/// devices themselves.
fn apply_input_config<B: Backend>(
    backend: &mut B,
    config: &crystal_config::Config,
    options: &Options,
    idle_inhibited: bool,
) {
    if options.deterministic {
        return;
    }
    let flag = |key: &str, default: &str| config.preference(key, default) == "on";
    backend.configure_input(&crystal_comp::desktop::InputSettings {
        layout: config.keyboard_layout.clone(),
        variant: config.keyboard_variant.clone(),
        options: config.keyboard_options.clone(),
        model: config.keyboard_model.clone(),
        caps_lock: match config.preference("caps_key", "Caps Lock") {
            "Escape" => crystal_comp::desktop::CapsLockKey::Escape,
            "Control" => crystal_comp::desktop::CapsLockKey::Control,
            _ => crystal_comp::desktop::CapsLockKey::CapsLock,
        },
        pointer_speed: crystal_config::pointer_speed(
            config
                .preference("pointer_speed", "50")
                .parse()
                .unwrap_or(50),
        ),
        natural_scroll: flag("natural_scroll", "off"),
        two_finger_scroll: flag("two_finger_scroll", "off"),
        tap_to_click: flag("tap_click", "on"),
        clickfinger: flag("two_finger", "off"),
        motor: crystal_comp::desktop::MotorSettings {
            sticky_keys: flag("sticky_keys", "off"),
            slow_keys: crystal_config::aid_delay(config.preference("slow_keys", "Off")),
            bounce_keys: crystal_config::aid_delay(config.preference("bounce_keys", "Off")),
            mouse_keys: flag("mouse_keys", "off"),
            dwell_click: crystal_config::aid_delay(config.preference("dwell_click", "Off")),
        },
    });
    // Block sleep or a client zwp_idle_inhibitor_v1 disables idle blanking
    // and the idle lock; otherwise Refract's screen_off (or the command
    // line's --idle-blank) and screen_lock hold. A kiosk (the greeter) has
    // no session to lock.
    let idle_off = config.quick.block_sleep || idle_inhibited;
    if idle_off {
        backend.set_idle_blank(None);
    } else if let Some(choice) = config.preferences.get("screen_off") {
        backend.set_idle_blank(crystal_config::screen_off(choice));
    } else {
        backend.set_idle_blank(options.drm.idle_blank);
    }
    backend.set_idle_lock(if idle_off || options.kiosk.is_some() {
        None
    } else {
        crystal_config::screen_lock(
            config.preference("screen_lock", crystal_config::SCREEN_LOCK_DEFAULT),
        )
    });
}

/// Runs the desktop on `backend` until it closes. The loop sleeps in one
/// `poll` on the backend, the inner server, config changes, and the shell;
/// it never wakes on a timer unless a deadline (capture, shell restart,
/// idle blank) is actually pending.
/// Sends presentation feedback for the drawn frame once the backend
/// shows it: at its flip, stamped by the display, or (a backend without
/// flip events) when the frame is no longer pending.
/// Capture requests waiting for the next frame (`FLAG_NEXT_CHANGE`).
#[derive(Default)]
struct HeldCaptures(Vec<crystal_comp::inner::CaptureRequest>);

/// Requests held at once; past this the oldest is answered unchanged.
const MAX_HELD_CAPTURES: usize = 8;

impl HeldCaptures {
    /// Whether a held request can be answered now: a frame its client has
    /// not seen was drawn.
    fn waiting_for(&self, frame: u64, seen: &std::collections::HashMap<u64, u64>) -> bool {
        self.0
            .iter()
            .any(|request| seen.get(&request.client) != Some(&frame))
    }
}

/// Answers capture requests. Unchanged ones are answered (or held, with
/// `FLAG_NEXT_CHANGE`) before anything is read back, and the frame is read
/// back once, only when a request needs its pixels: on DRM that is a GPU
/// read-back of the whole output.
fn serve_captures<B: Backend>(
    inner: &InnerServer,
    desktop: &crystal_comp::desktop::DesktopState,
    backend: &mut B,
    seen: &mut std::collections::HashMap<u64, u64>,
    held: &mut HeldCaptures,
) {
    use crystal_comp::inner::capture_wire::{
        FLAG_CHANGED_ONLY, FLAG_NEXT_CHANGE, STATUS_FAILED, STATUS_OK, STATUS_UNCHANGED,
    };
    let (width, height) = backend.size();
    let frame = desktop.frame_count();
    let mut requests = std::mem::take(&mut held.0);
    requests.extend(inner.take_capture_requests());
    let mut wanted = Vec::new();
    for request in requests {
        let unchanged =
            request.flags & FLAG_CHANGED_ONLY != 0 && seen.get(&request.client) == Some(&frame);
        if !unchanged {
            wanted.push(request);
        } else if request.flags & FLAG_NEXT_CHANGE != 0 {
            held.0.push(request);
        } else {
            inner.complete_capture(request.client, request.id, width, height, STATUS_UNCHANGED);
        }
    }
    while held.0.len() > MAX_HELD_CAPTURES {
        let oldest = held.0.remove(0);
        inner.complete_capture(oldest.client, oldest.id, width, height, STATUS_UNCHANGED);
    }
    if wanted.is_empty() {
        return;
    }
    let pixels = desktop.captured(backend);
    for request in wanted {
        if seen.len() >= 16 && !seen.contains_key(&request.client) {
            seen.clear();
        }
        seen.insert(request.client, frame);
        let status = match write_capture(request.fd, pixels, width, height) {
            Ok(()) => STATUS_OK,
            Err(error) => {
                eprintln!("crystal-comp: capture failed: {error}");
                STATUS_FAILED
            }
        };
        inner.complete_capture(request.client, request.id, width, height, status);
    }
}

fn report_shown<B: Backend>(backend: &mut B, inner: &InnerServer, awaiting: &mut Option<u64>) {
    let Some(frame) = *awaiting else {
        return;
    };
    let shown = match backend.take_shown_frame() {
        Some(shown) => shown,
        None if !backend.frame_pending() => PresentedFrame::now(),
        None => return,
    };
    *awaiting = None;
    inner.frame_shown(frame, shown, backend.refresh_mhz());
}

fn run<B: Backend>(mut backend: B, options: &Options) -> Result<(), Box<dyn std::error::Error>> {
    let runtime = crystal_sys::dirs::runtime_dir().ok_or("XDG_RUNTIME_DIR is unset")?;
    let inner = InnerServer::start(&runtime)?;
    let (mut config, _) =
        crystal_config::ConfigStore::open_resilient(crystal_config::config_path()?)?;
    let mut config_watcher = crystal_config::ConfigWatcher::new(config.path())?;
    // Publish the real output size and scale before any client can create a
    // toplevel; initial window placement and fractional scale derive from it.
    let (width, height) = backend.size();
    let mut active_scale_120 = resolve_scale_120(
        options,
        config.current(),
        backend.scale_120(),
        width,
        height,
    );
    inner.set_output_geometry(width, height, active_scale_120);
    sync_client_buffers(&inner, &backend)?;
    if options.floating
        || options.maximize_debug_app
        || matches!(
            options.decoration_hover.as_deref(),
            Some("minimize" | "maximize")
        )
    {
        inner.set_layout_mode(crystal_comp::wm::LayoutMode::Floating);
        let _ = inner.tick_animations(Instant::now() + Duration::from_secs(2));
    }
    println!("inner Wayland display: {}", inner.display_name());
    // Theme state exists before the shell connects: its first frames use
    // the configured wallpaper's side, not a default.
    let mut desktop = DesktopState::new(width, height);
    desktop.set_damage_overlay(options.damage_overlay);
    desktop.set_frame_stats(options.frame_stats);
    desktop.set_debug_overlay(options.debug_overlay);
    desktop.set_deterministic_metrics(options.deterministic);
    desktop.set_blur_enabled(!options.no_blur);
    desktop.set_kiosk_mode(options.kiosk.is_some());
    desktop.set_output_geometry_120(width, height, active_scale_120);
    // Decoded once per wallpaper value, not on every config change until
    // the shell's wallpaper is measured.
    let provisional = std::cell::RefCell::new(None::<(String, Option<f32>)>);
    let apply_config = |desktop: &mut DesktopState,
                        inner: &InnerServer,
                        config: &crystal_config::Config| {
        desktop.set_blur_radius(config.effective_blur_radius());
        desktop.set_accent(config.accent_rgb());
        let now = (!options.deterministic)
            .then(crystal_sys::time::local_time)
            .flatten();
        if !desktop.has_measured_wallpaper() {
            let wallpaper = config.effective_wallpaper(now);
            let mut cached = provisional.borrow_mut();
            let luma = match cached.as_ref() {
                Some((value, luma)) if value == wallpaper => *luma,
                _ => {
                    let luma = provisional_wallpaper_luma(wallpaper);
                    *cached = Some((wallpaper.to_owned(), luma));
                    luma
                }
            };
            desktop.set_provisional_luma(luma);
        }
        inner.set_animations_enabled(config.motion_enabled() && !options.no_animations);
        let percent =
            |key: &str, default: &str| config.preference(key, default).parse::<u8>().unwrap_or(50);
        inner.set_repeat_info(
            crystal_config::repeat_rate_hz(percent(
                "repeat_rate",
                crystal_config::DEFAULT_REPEAT_RATE,
            )) as i32,
            crystal_config::repeat_delay_ms(percent(
                "repeat_delay",
                crystal_config::DEFAULT_REPEAT_DELAY,
            )) as i32,
        );
        inner.set_visual_bell(
            config.preference("visual_bell", "off") == "on" && !config.quick.do_not_disturb,
        );
        inner.set_right_alt_super(crystal_comp::inner::RightAlt::from_preference(
            config.preference("right_alt_super", "auto"),
        ));
        inner.set_wm_config(
            config.window_rules.clone(),
            config.hot_corners,
            config.shortcuts.clone(),
            config.session_restore,
        );
        inner.set_a11y_policy(config.accessibility.screen_reader, config.assistant.clone());
        if !options.deterministic {
            desktop.update_magnifier(|magnifier| magnifier.configure(config));
            let size = |choice: &str| crystal_config::pointer_size(choice) as f32;
            desktop.set_pointer_scale(
                size(config.preference("pointer_size", "Normal")) / size("Normal"),
            );
        }
        inner.set_theme(desktop.theme_wire());
        inner.set_surface_themes(desktop.surface_theme_wires());
    };
    apply_config(&mut desktop, &inner, config.current());
    if !options.deterministic {
        inner.load_session();
    }
    let mut last_idle_inhibited = false;
    apply_input_config(&mut backend, config.current(), options, last_idle_inhibited);
    // Night Light, the ICC profile, and HDR; re-applied when the config or
    // the schedule changes, and published to wp_color_management_v1.
    let mut color = crystal_comp::color::ColorController::default();
    let apply_color = |color: &mut crystal_comp::color::ColorController,
                       backend: &mut B,
                       config: &crystal_config::Config| {
        let wanted = color.update(config, options.deterministic);
        backend.set_color(&wanted);
        wanted.filter
    };
    let mut color_filter = apply_color(&mut color, &mut backend, config.current());
    let mut published_color = None;
    inner.set_keyboard_layout_config(
        backend.num_keyboard_layouts(),
        config.current().keyboard_per_window,
    );
    let mut power_saver = config.current().quick.power_saver && !options.deterministic;
    desktop.set_power_saver(power_saver);
    // Before any child starts: they all get its DISPLAY, or none at all
    // (a nested session must not send X11 apps to the host's display).
    #[cfg(target_os = "linux")]
    let mut xwayland = start_xwayland(options, config.current());
    // X11 apps compose text through the engine's own XIM server
    // (`XMODIFIERS`), which `crystal-ime` points at this display.
    #[cfg(target_os = "linux")]
    crystal_sys::process::set_child_environment(vec![
        (
            "DISPLAY".to_owned(),
            xwayland
                .as_ref()
                .map(crystal_comp::xwayland::Xwayland::display_name),
        ),
        (
            "XMODIFIERS".to_owned(),
            xwayland
                .as_ref()
                .and_then(|_| {
                    crystal_comp::ime::Engine::from_preference(
                        config.current().preference("input_method", "auto"),
                        std::env::var_os("PATH").as_deref(),
                    )
                    .xmodifiers()
                })
                .map(str::to_owned),
        ),
    ]);
    let mut shell = if options.kiosk.is_some() {
        ShellSupervisor::disabled()
    } else {
        ShellSupervisor::start(&inner, options)?
    };
    let mut kiosk = match &options.kiosk {
        Some((program, args)) => {
            let mut command = Command::new(program);
            command.args(args).envs(client_env(&inner));
            if options.no_animations {
                command.env("CRYSTAL_DISABLE_ANIMATIONS", "1");
            }
            Some(SessionChild::new(crystal_sys::process::spawn(
                &mut command,
            )?)?)
        }
        None => None,
    };
    let mut desktop_client = if options.deterministic || options.kiosk.is_some() {
        None
    } else {
        match spawn_desktop(&inner, options) {
            Ok(process) => Some(process),
            Err(e) => {
                eprintln!("crystal-lattice desktop: {e}");
                None
            }
        }
    };
    let mut debug_apps_pending =
        options.deterministic && shell.enabled && !options.debug_apps.is_empty();
    let mut debug_children = if debug_apps_pending {
        Vec::new()
    } else {
        spawn_debug_apps(&inner, options)?
    };
    // Apps started for shortcuts, each with a descriptor that becomes
    // readable when it exits, so an idle loop wakes to reap it.
    let mut launched = Vec::<(Child, Option<OwnedFd>)>::new();
    let mut scenario = Scenario {
        options,
        applied: false,
        capture: Capture::Waiting,
        started: Instant::now(),
    };
    let mut surfaces_changed = true;
    let mut last_lock_key = None;
    // `InnerServer::buffer_generation` of the snapshots the layers came from,
    // and of the most recently presented frame (buffers replaced by a newer
    // commit stay held until the flip away from the previous frame finishes).
    let mut layers_generation = 0;
    let mut presented_generation = 0;
    let mut capture_quiet_until = None;
    let mut drag_frame = 0;
    // When the last frame was presented, to pace frame callbacks of commits
    // that changed nothing on screen.
    let mut last_presented = Instant::now();
    // The drawn frame whose presentation feedback waits for the backend
    // to show it.
    let mut awaiting_shown = None;
    // The pointer confinement the backend has.
    let mut last_confinement: Option<std::sync::Arc<[crystal_renderer::Rect]>> = None;
    // A shown surface waits on frame callbacks a rendered frame did not
    // release.
    let mut frame_tick_wanted = false;
    let mut drag_origin = (0.0, 0.0);
    let exit_at = options.exit_delay.map(|delay| Instant::now() + delay);
    let mut script = match options.input_script.as_deref() {
        Some(path) => InputScript::load(path)?,
        None => InputScript::default(),
    };
    let mut lock_screen = crystal_comp::lock::LockScreen::new()?;
    // When to tell the shell a requested lock is on screen (sleep waits).
    let mut lock_shown = crystal_comp::lock::LockShown::default();
    // Where the pointer is while locked, for the lock screen's media buttons.
    let mut lock_pointer = (0.0_f64, 0.0_f64);
    let mut touch_input = touch::TouchInput::default();
    let mut lock_keys = LockKeys::default();
    let mut bell_flash_started: Option<Instant> = None;
    let mut bell_flash_until: Option<Instant> = None;
    // The frame each capture client last got, for changed-only captures.
    let mut capture_frames: std::collections::HashMap<u64, u64> = std::collections::HashMap::new();
    // Next-change captures held until a new frame is drawn.
    let mut capture_held = HeldCaptures::default();
    lock_screen.set_xkb_config(
        &config.current().keyboard_layout,
        &config.current().keyboard_variant,
        &config.current().keyboard_options,
        &config.current().keyboard_model,
    );
    inner.set_search_layout(
        &config.current().keyboard_layout,
        &config.current().keyboard_variant,
        &config.current().keyboard_options,
        &config.current().keyboard_model,
    );
    if options.insecure_dev_consumers {
        eprintln!(
            "WARNING: --insecure-dev-consumers: accessibility consumers and Crystal apps are \
             trusted from {} whoever owns it. Any process of this user can replace them and \
             read every window. Never use this outside development.",
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.display().to_string()))
                .unwrap_or_else(|| "the compositor's directory".into())
        );
        inner.trust_insecure_a11y_install();
    }
    let mut consumers =
        ConsumerKind::ALL.map(|kind| ConsumerSupervisor::new(kind, options.insecure_dev_consumers));
    let consumers_wanted = |config: &crystal_config::Config, kind| {
        !options.deterministic
            && match kind {
                ConsumerKind::ScreenReader => config.accessibility.screen_reader,
                ConsumerKind::Agent => config.assistant.enabled,
            }
    };
    for consumer in &mut consumers {
        let wanted = consumers_wanted(config.current(), consumer.kind);
        consumer.set_wanted(&inner, wanted);
    }
    // Composed input and the emoji picker (`crystal-ime`).
    let mut ime = crystal_comp::ime::ImeSupervisor::new(options.insecure_dev_consumers);
    let mut captures = crystal_comp::capture::Captures::new(options.insecure_dev_consumers);
    let ime_engine = |config: &crystal_config::Config| {
        if options.deterministic {
            crystal_comp::ime::Engine::None
        } else {
            crystal_comp::ime::Engine::from_preference(
                config.preference("input_method", "auto"),
                std::env::var_os("PATH").as_deref(),
            )
        }
    };
    ime.set_engine(&inner, ime_engine(config.current()));
    let mut transition = if !options.deterministic
        && options.capture.is_none()
        && (shell.enabled || kiosk.is_some())
    {
        ScreenTransition::WaitingForStartup {
            deadline: Instant::now() + STARTUP_READY_TIMEOUT,
        }
    } else {
        ScreenTransition::Idle
    };
    let mut startup_surfaces_ready = matches!(transition, ScreenTransition::Idle);
    loop {
        if exit_at.is_some_and(|at| Instant::now() >= at) {
            break;
        }
        if script.run_due(&inner, &mut desktop, &mut backend)? {
            surfaces_changed = true;
        }
        if script.finished_exit() {
            break;
        }
        if let Some(process) = &mut kiosk
            && let Some(status) = process.child.try_wait()?
        {
            if !status.success() {
                eprintln!("crystal-comp: kiosk program exited with {status}");
            }
            break;
        }
        for process in &mut debug_children {
            if let Some(status) = process.child.try_wait()? {
                return Err(
                    format!("debug app {} exited with {status}", process.child.id()).into(),
                );
            }
        }
        // Super+Ctrl+Enter: the screen reader, like the Refract switch. The
        // saved file wakes the watcher too, but reload then finds nothing new.
        let mut config_changed = false;
        if inner.take_screen_reader_toggle() && !options.deterministic {
            let mut next = config.current().clone();
            next.accessibility.screen_reader = !next.accessibility.screen_reader;
            match config.save(next) {
                Ok(()) => config_changed = true,
                Err(error) => eprintln!("crystal-comp: screen reader switch not saved: {error}"),
            }
        }
        if config_watcher.changed()? && config.reload().unwrap_or(false) {
            config_changed = true;
        }
        if config_changed {
            apply_config(&mut desktop, &inner, config.current());
            apply_input_config(&mut backend, config.current(), options, last_idle_inhibited);
            color_filter = apply_color(&mut color, &mut backend, config.current());
            inner.set_keyboard_layout_config(
                backend.num_keyboard_layouts(),
                config.current().keyboard_per_window,
            );
            lock_screen.set_xkb_config(
                &config.current().keyboard_layout,
                &config.current().keyboard_variant,
                &config.current().keyboard_options,
                &config.current().keyboard_model,
            );
            inner.set_search_layout(
                &config.current().keyboard_layout,
                &config.current().keyboard_variant,
                &config.current().keyboard_options,
                &config.current().keyboard_model,
            );
            for consumer in &mut consumers {
                let wanted = consumers_wanted(config.current(), consumer.kind);
                consumer.set_wanted(&inner, wanted);
            }
            ime.set_engine(&inner, ime_engine(config.current()));
            power_saver = config.current().quick.power_saver && !options.deterministic;
            desktop.set_power_saver(power_saver);
        }
        // Night Light's schedule: before rendering, so an HDR re-encode it
        // asks for is drawn in this iteration.
        if color.due() {
            color_filter = apply_color(&mut color, &mut backend, config.current());
        }
        shell.supervise(&inner, options);
        #[cfg(target_os = "linux")]
        if let Some(xwayland) = xwayland.as_mut() {
            xwayland.supervise(Instant::now(), || client_env(&inner));
        }
        for consumer in &mut consumers {
            consumer.supervise(&inner);
        }
        ime.supervise(&inner, Instant::now());
        // The engine serves X11 apps once their display runs (starting it
        // earlier would start Xwayland for nothing).
        #[cfg(target_os = "linux")]
        ime.set_x11_display(
            xwayland
                .as_ref()
                .filter(|xwayland| xwayland.is_running())
                .map(crystal_comp::xwayland::Xwayland::display_name),
        );
        if inner.take_emoji_picker_request() && !options.deterministic {
            ime.show_picker(&inner);
        }
        if desktop_client
            .as_mut()
            .is_some_and(|process| !matches!(process.child.try_wait(), Ok(None)))
        {
            desktop_client = None;
        }
        // Kept only while still running: an error (already reaped) drops it
        // too, or its readable exit descriptor would spin the loop.
        launched.retain_mut(|(child, _)| matches!(child.try_wait(), Ok(None)));
        if let Some(keymap) = backend.take_keymap() {
            inner.set_keymap(keymap.format, keymap.fd, keymap.size);
        }
        if let Some(group) = inner.take_keyboard_group_request() {
            backend.set_keyboard_group(group);
        }
        let animations_enabled = config.current().motion_enabled() && !options.no_animations;
        let mut exit_requested = inner.take_logout_request();
        if exit_requested && !options.deterministic {
            inner.save_session();
        }
        // The shell's lock (Super+L, Start, before sleep) or the idle lock.
        let lock_requested = inner.take_lock_request();
        if lock_requested {
            lock_shown.requested();
        }
        if (lock_requested || backend.take_idle_lock())
            && !options.deterministic
            && !lock_screen.is_active()
        {
            lock_screen.lock();
            lock_shown.locked();
            // A display that is off must not come back showing the desktop.
            backend.conceal();
            lock_keys = LockKeys::default();
            inner.set_session_locked(true);
            inner.set_a11y_gate(true, backend.output_active());
            inner.set_a11y_lock_screen(lock_screen.a11y_tree());
            desktop.set_lock_screen(lock_screen.view());
            surfaces_changed = true;
        }
        if let Some((media, lines)) = inner.take_lock_info() {
            lock_screen.set_info(&media, &lines);
            if lock_screen.is_active() {
                desktop.set_lock_screen(lock_screen.view());
                surfaces_changed = true;
            }
        }
        if lock_screen.poll_auth() {
            if !lock_screen.is_active() {
                inner.set_session_locked(false);
            }
            desktop.set_lock_screen(lock_screen.view());
            surfaces_changed = true;
        }
        if inner.take_terminal_request() {
            let mut command = terminal_command(
                config
                    .current()
                    .preference("default_terminal", "crystal.onyx"),
            );
            command.envs(client_env(&inner));
            command.envs(config.current().toolkit_environment());
            match crystal_sys::process::spawn(&mut command) {
                Ok(child) => launched.push(with_exit_notifier(child)),
                Err(error) => eprintln!("failed to launch terminal for Super+T: {error}"),
            }
        }
        // Print, or a launcher: start the root-owned install with the
        // compositor's own connection, the only one offered pixels.
        captures.reap();
        captures.launch_requested(&inner);
        if inner.take_files_request() {
            let mut command = Command::new(sibling_executable("crystal-lattice"));
            command.envs(client_env(&inner));
            if options.no_animations {
                command.arg("--no-animations");
            }
            match crystal_sys::process::spawn(&mut command) {
                Ok(child) => launched.push(with_exit_notifier(child)),
                Err(error) => eprintln!("failed to launch Lattice for Super+E: {error}"),
            }
        }
        if inner.take_browser_request() {
            let mut command = browser_command(config.current().preference("default_browser", ""));
            command.envs(client_env(&inner));
            command.envs(config.current().toolkit_environment());
            match crystal_sys::process::spawn(&mut command) {
                Ok(child) => launched.push(with_exit_notifier(child)),
                Err(error) => eprintln!("failed to launch default browser for Super+B: {error}"),
            }
        }
        let mut running = true;
        // A game holding the pointer locked keeps it still; the lock screen
        // always gets a moving pointer.
        backend.set_pointer_locked(!lock_screen.is_active() && inner.pointer_locked());
        // A confining client keeps the pointer in its region; the lock
        // screen frees it.
        let confinement = if lock_screen.is_active() {
            None
        } else {
            inner.pointer_confinement()
        };
        if confinement != last_confinement {
            let scale = |value: i32| value * active_scale_120 as i32 / 120;
            let size = |value: u32| (value * active_scale_120).div_ceil(120);
            backend.set_pointer_confinement(confinement.as_ref().map(|rects| {
                rects
                    .iter()
                    .map(|rect| crystal_renderer::Rect {
                        x: scale(rect.x),
                        y: scale(rect.y),
                        width: size(rect.width),
                        height: size(rect.height),
                    })
                    .collect()
            }));
            last_confinement = confinement;
        }
        // A lock that ended puts the pointer where the game drew its own.
        if let Some((x, y)) = inner.take_pointer_warp() {
            let scale = f64::from(active_scale_120) / 120.0;
            backend.warp_pointer(x * scale, y * scale);
        }
        inner.set_touch_available(backend.touch_available());
        loop {
            let event = match touch_input.pop() {
                Some(event) => event,
                None => match backend.poll_event()? {
                    Some(event) => event,
                    None => break,
                },
            };
            // Pointer motion usually changes no layer: it is checked against
            // `layers_key` below instead of rebuilding every snapshot.
            let motion = matches!(
                event,
                InputEvent::PointerMotion { .. } | InputEvent::PointerDelta { .. }
            );
            if !motion {
                surfaces_changed = true;
            }
            if options.deterministic {
                running &= event != InputEvent::Close;
                continue;
            }
            let contact = matches!(
                event,
                InputEvent::TouchDown { .. }
                    | InputEvent::TouchMotion { .. }
                    | InputEvent::Tablet(_)
            );
            let translated =
                touch_input.translate(event, &inner, lock_screen.is_active(), active_scale_120);
            // A pen over a tablet-aware window still moves the cursor.
            if let Some((x, y)) = touch_input.take_cursor() {
                backend.set_pointer_position(x, y);
                desktop.handle_input(InputEvent::PointerMotion { x, y });
            }
            let Some(event) = translated else {
                continue;
            };
            // Mouse motion carries on from where a finger or pen left
            // the pointer.
            if contact && let InputEvent::PointerMotion { x, y } = event {
                backend.set_pointer_position(x, y);
            }
            if lock_screen.is_active() {
                inner.track_locked_input(match event {
                    InputEvent::PointerMotion { x, y } => InputEvent::PointerMotion {
                        x: x * 120.0 / f64::from(active_scale_120),
                        y: y * 120.0 / f64::from(active_scale_120),
                    },
                    event => event,
                });
                match event {
                    InputEvent::Close => running = false,
                    // Volume, brightness, and playback keys still work.
                    InputEvent::Key { key, pressed }
                        if u16::try_from(key)
                            .is_ok_and(|key| crystal_sys::input::MEDIA_KEYS.contains(&key)) =>
                    {
                        if pressed {
                            inner.shell_media_key(key);
                        }
                    }
                    // The screen reader's keys and its on/off shortcut work
                    // here too; the password never sees them.
                    InputEvent::Key { key, pressed }
                        if lock_keys.take(key, pressed, &inner, &config.current().shortcuts) => {}
                    InputEvent::Key { key, pressed } if lock_screen.handle_key(key, pressed) => {
                        desktop.set_lock_screen(lock_screen.view());
                    }
                    InputEvent::PointerMotion { x, y } => {
                        lock_pointer = (x, y);
                        // The magnifier follows the pointer here too.
                        desktop.handle_input(event);
                    }
                    InputEvent::PointerButton { pressed: true, .. } => {
                        if let Some(key) = desktop.lock_media_key_at(lock_pointer.0, lock_pointer.1)
                        {
                            inner.shell_media_key(key);
                        }
                    }
                    _ => {}
                }
                continue;
            }
            let layers_before = (!surfaces_changed).then(|| inner.layers_key());
            match event {
                // Only a host window keeps F11 and F12; elsewhere apps get
                // them.
                InputEvent::Key {
                    key: KEY_F11,
                    pressed,
                } if backend.owns_window_keys() => {
                    if pressed {
                        backend.toggle_fullscreen()?;
                    }
                    continue;
                }
                InputEvent::Key {
                    key: KEY_F12,
                    pressed,
                } if backend.owns_window_keys() => {
                    if pressed {
                        desktop.toggle_debug_overlay();
                    }
                    continue;
                }
                InputEvent::PointerMotion { x, y } if active_scale_120 != 120 => {
                    let inv = 120.0 / f64::from(active_scale_120);
                    inner.forward_input(InputEvent::PointerMotion {
                        x: x * inv,
                        y: y * inv,
                    });
                }
                InputEvent::PointerDelta {
                    dx,
                    dy,
                    unaccel_dx,
                    unaccel_dy,
                } if active_scale_120 != 120 => {
                    let inv = 120.0 / f64::from(active_scale_120);
                    inner.forward_input(InputEvent::PointerDelta {
                        dx: dx * inv,
                        dy: dy * inv,
                        unaccel_dx: unaccel_dx * inv,
                        unaccel_dy: unaccel_dy * inv,
                    });
                }
                event => inner.forward_input(event),
            }
            if let Some(before) = layers_before {
                surfaces_changed |= inner.layers_key() != before;
            }
            let locked = inner.pointer_locked();
            backend.set_pointer_locked(locked);
            // A locked pointer stays where it is on screen too (a nested
            // host keeps sending positions).
            if !(locked && matches!(event, InputEvent::PointerMotion { .. })) {
                running &= desktop.handle_input(event);
            }
            desktop.set_cursor_shape(inner.cursor_shape());
        }
        if !running {
            exit_requested = true;
        }
        if exit_requested {
            if options.seamless_exit
                && animations_enabled
                && backend.output_active()
                && matches!(
                    transition,
                    ScreenTransition::Idle | ScreenTransition::FadeIn { .. }
                )
            {
                transition = ScreenTransition::FadeOut {
                    started: Instant::now(),
                    final_presented: false,
                };
            } else {
                break;
            }
        }
        if inner.tick_animations(Instant::now()) {
            surfaces_changed = true;
        }
        // The visual bell shows and clears without a fade, so it works with
        // animations off. It never flashes more than twice a second.
        let now = Instant::now();
        if inner.take_bell_flash()
            && !options.deterministic
            && backend.output_active()
            && bell_flash_started.is_none_or(|at| now - at >= BELL_FLASH_INTERVAL)
        {
            desktop.set_bell_flash(true);
            bell_flash_started = Some(now);
            bell_flash_until = Some(now + BELL_FLASH_TIME);
        }
        if bell_flash_until.is_some_and(|until| now >= until) {
            desktop.set_bell_flash(false);
            bell_flash_until = None;
        }
        let zoom_steps = inner.take_zoom_steps();
        for _ in 0..zoom_steps.unsigned_abs() {
            desktop.update_magnifier(|magnifier| magnifier.step(zoom_steps > 0));
        }
        // A display that filters by itself leaves the frames alone; HDR
        // and driver errors change which it is.
        desktop.set_color_filter(if backend.filters_color() {
            crystal_renderer::color::ColorFilter::Off
        } else {
            color_filter
        });
        let idle_inhibited = inner.idle_inhibited();
        if idle_inhibited != last_idle_inhibited {
            last_idle_inhibited = idle_inhibited;
            apply_input_config(&mut backend, config.current(), options, idle_inhibited);
        }
        let (output_width, output_height) = backend.size();
        let next_scale_120 = resolve_scale_120(
            options,
            config.current(),
            backend.scale_120(),
            output_width,
            output_height,
        );
        if next_scale_120 != active_scale_120 {
            active_scale_120 = next_scale_120;
            surfaces_changed = true;
        }
        inner.set_output_geometry(output_width, output_height, active_scale_120);
        desktop.set_output_geometry_120(output_width, output_height, active_scale_120);
        let (_, logical_output_height) =
            InnerServer::logical_output_size(output_width, output_height, active_scale_120);
        if options.acceptance_drag
            && scenario.capture == Capture::Done
            && !desktop.has_pending_damage()
            && !backend.frame_pending()
        {
            let window = || {
                inner
                    .surfaces()
                    .into_iter()
                    .find(|surface| surface.kind == SurfaceKind::Application)
                    .ok_or("drag window disappeared")
            };
            if drag_frame == 60 {
                inner.forward_input(InputEvent::PointerButton {
                    button: 0x110,
                    pressed: false,
                });
                break;
            }
            let old = window()?;
            drag_frame += 1;
            let event = InputEvent::PointerMotion {
                x: drag_origin.0 + f64::from(drag_frame + 5),
                y: drag_origin.1,
            };
            inner.forward_input(event);
            desktop.handle_input(event);
            let new = window()?;
            if old.x == new.x || old.y != new.y {
                return Err("scripted drag did not move horizontally".into());
            }
            print!("drag");
            for rect in [old, new].map(|surface| {
                crystal_comp::desktop::layer_damage_scaled(
                    &layer(surface, active_scale_120),
                    active_scale_120,
                )
            }) {
                print!(" {} {} {} {}", rect.x, rect.y, rect.width, rect.height);
            }
            println!();
            surfaces_changed = true;
        }
        // Client pointer images change on commits as well as on input.
        desktop.set_cursor_shape(inner.cursor_shape());
        desktop.set_client_cursor(inner.client_cursor());
        let capture_waiting = options.capture.is_some() && scenario.capture == Capture::Waiting;
        if inner.take_wakeup() || surfaces_changed || capture_waiting {
            surfaces_changed = false;
            // Read before the snapshots: a buffer replaced later may still be
            // in them.
            layers_generation = inner.buffer_generation();
            let mut surfaces = inner.surfaces();
            // The kiosk program owns the whole screen.
            if kiosk.is_some() {
                for surface in surfaces.iter().filter(|surface| {
                    surface.kind == SurfaceKind::Application && !surface.fullscreen
                }) {
                    inner.window_action(
                        surface.client_id,
                        surface.surface_id,
                        crystal_comp::inner::WindowAction::Fullscreen(true),
                    );
                }
            }
            // The shell reserves the work area before mapping its panel. Launch
            // fixture apps after that reservation so their initial configure is stable.
            let launch_debug_apps = debug_apps_pending
                && inner.shell_ready()
                && surfaces.iter().any(|s| s.kind == SurfaceKind::Panel)
                && surfaces.iter().any(|s| s.kind == SurfaceKind::Wallpaper);
            if scenario.apply(&inner, &surfaces, shell.enabled)? {
                if options.acceptance_drag
                    && let Some(window) =
                        surfaces.iter().find(|s| s.kind == SurfaceKind::Application)
                {
                    drag_origin = (f64::from(window.x + 80), f64::from(window.y - 15));
                    let event = InputEvent::PointerMotion {
                        x: drag_origin.0,
                        y: drag_origin.1,
                    };
                    inner.forward_input(event);
                    desktop.handle_input(event);
                    inner.forward_input(InputEvent::PointerButton {
                        button: 0x110,
                        pressed: true,
                    });
                    scenario.started = Instant::now();
                }
                surfaces = inner.surfaces();
            }
            if !startup_surfaces_ready {
                startup_surfaces_ready = if kiosk.is_some() {
                    surfaces
                        .iter()
                        .any(|s| s.kind == SurfaceKind::Application && s.fullscreen)
                } else if shell.enabled {
                    inner.shell_ready()
                        && surfaces.iter().any(|s| s.kind == SurfaceKind::Wallpaper)
                        && surfaces.iter().any(|s| s.kind == SurfaceKind::Panel)
                } else {
                    true
                };
            }
            if scenario.capture == Capture::Waiting
                && options.capture.is_some()
                && scenario.ready(&inner, &surfaces, shell.enabled, logical_output_height)
            {
                scenario.capture = Capture::Ready;
            }
            let debug = inner.debug_state();
            desktop.set_layers(
                surfaces
                    .into_iter()
                    .map(|surface| layer(surface, active_scale_120))
                    .collect(),
            );
            desktop.set_snap_preview(inner.snap_preview().map(|rect| {
                to_phys_rect(rect.x, rect.y, rect.width, rect.height, active_scale_120)
            }));
            desktop.set_snap_popup(inner.snap_popup().map(|mut popup| {
                popup.rect = to_phys_rect(
                    popup.rect.x,
                    popup.rect.y,
                    popup.rect.width,
                    popup.rect.height,
                    active_scale_120,
                );
                popup.button_rect = to_phys_rect(
                    popup.button_rect.x,
                    popup.button_rect.y,
                    popup.button_rect.width,
                    popup.button_rect.height,
                    active_scale_120,
                );
                popup
            }));
            desktop.set_osd_pill(inner.osd_pill());
            desktop.set_scrim(inner.scrim());
            desktop.set_home_bar(inner.home_bar_visible());
            desktop.set_switcher(inner.switcher_scene());
            inner.set_theme(desktop.theme_wire());
            inner.set_surface_themes(desktop.surface_theme_wires());
            inner.set_wallpaper_luma(desktop.wallpaper_luma());
            if launch_debug_apps {
                debug_children = spawn_debug_apps(&inner, options)?;
                debug_apps_pending = false;
            }
            desktop.set_debug_snapshot(DebugSnapshot {
                surface_count: debug.surface_count,
                focused_window: debug.focused_window,
                workspace: debug.workspace,
                protocol_errors: debug.protocol_errors,
            });
        } else {
            inner.set_theme(desktop.theme_wire());
            inner.set_surface_themes(desktop.surface_theme_wires());
        }
        if !backend.frame_pending() {
            // The last presented frame reached the display: client dma-bufs
            // it replaced are no longer being read or scanned out.
            inner.release_buffers(presented_generation);
        }
        let frame_interval = if power_saver {
            POWER_SAVER_FRAME_INTERVAL
        } else {
            FRAME_INTERVAL
        };
        let now = Instant::now();
        match transition {
            ScreenTransition::WaitingForStartup { deadline } => {
                if startup_surfaces_ready || now >= deadline {
                    if animations_enabled {
                        transition = ScreenTransition::FadeIn { started: now };
                        desktop
                            .set_transition_veil(ScreenTransition::fade_in_alpha(Duration::ZERO));
                    } else {
                        transition = ScreenTransition::Idle;
                        desktop.set_transition_veil(0);
                    }
                }
            }
            ScreenTransition::FadeIn { started } => {
                if !animations_enabled {
                    desktop.set_transition_veil(0);
                    transition = ScreenTransition::Idle;
                } else {
                    let elapsed = now.saturating_duration_since(started);
                    let alpha = ScreenTransition::fade_in_alpha(elapsed);
                    desktop.set_transition_veil(alpha);
                    if elapsed >= FADE_IN_DURATION {
                        transition = ScreenTransition::Idle;
                    }
                }
            }
            ScreenTransition::Idle => {}
            ScreenTransition::FadeOut {
                started,
                final_presented,
            } => {
                let elapsed = now.saturating_duration_since(started);
                if (final_presented && !backend.frame_pending())
                    || elapsed >= FADE_OUT_HARD_CAP
                    || !backend.output_active()
                {
                    break;
                }
                let alpha =
                    ScreenTransition::fade_out_alpha(elapsed).max(desktop.transition_veil());
                desktop.set_transition_veil(alpha);
            }
        }
        let waiting_for_startup = matches!(transition, ScreenTransition::WaitingForStartup { .. });
        let mut render_pace_at = None;
        let mut transition_tick_at = None;
        if !waiting_for_startup {
            // Keep the hardware cursor instantaneous even when Power saver caps
            // full frame composition to 30 Hz.
            desktop.sync_cursor_plane(&mut backend);
            let render_paced = if power_saver
                && !transition.is_fading()
                && !backend.frame_pending()
                && backend.output_active()
                && desktop.has_pending_damage()
            {
                let next_at = last_presented + POWER_SAVER_FRAME_INTERVAL;
                if Instant::now() < next_at {
                    render_pace_at = Some(next_at);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            report_shown(&mut backend, &inner, &mut awaiting_shown);
            if !render_paced && desktop.render(&mut backend)? {
                if let Some((client, surface, commit)) =
                    desktop.release_uploaded_wallpaper(&backend)
                {
                    inner.release_uploaded_pixels(client, surface, commit);
                    crystal_sys::process::trim_heap();
                }
                presented_generation = layers_generation;
                if !backend.frame_pending() {
                    inner.release_buffers(presented_generation);
                }
                awaiting_shown = Some(inner.presented());
                report_shown(&mut backend, &inner, &mut awaiting_shown);
                lock_shown.presented(lock_screen.is_active());
                last_presented = Instant::now();
                frame_tick_wanted = false;
                if let ScreenTransition::FadeOut {
                    ref mut final_presented,
                    ..
                } = transition
                    && desktop.transition_veil() == 255
                {
                    *final_presented = true;
                    if !backend.frame_pending() {
                        break;
                    }
                }
                if options.deterministic
                    && options.capture.is_some()
                    && scenario.capture != Capture::Done
                {
                    // Let configure, theme, and frame events settle before recording
                    // a deterministic screenshot. Any new damage moves this deadline.
                    capture_quiet_until = Some(Instant::now() + CAPTURE_SETTLE);
                }
            } else if !render_paced && !backend.frame_pending() && !desktop.has_pending_damage() {
                // A hidden or unchanged surface replaced its buffer without
                // producing a frame: release it once no flip is in flight.
                presented_generation = layers_generation;
                inner.release_buffers(presented_generation);
            }
            if inner.has_capture_requests()
                || capture_held.waiting_for(desktop.frame_count(), &capture_frames)
            {
                serve_captures(
                    &inner,
                    &desktop,
                    &mut backend,
                    &mut capture_frames,
                    &mut capture_held,
                );
            }
            if transition.is_fading() && !backend.frame_pending() && backend.output_active() {
                transition_tick_at = Some(last_presented + frame_interval);
            } else if let ScreenTransition::FadeOut { started, .. } = transition {
                transition_tick_at = Some(started + FADE_OUT_HARD_CAP);
            }
        } else if let ScreenTransition::WaitingForStartup { deadline } = transition {
            transition_tick_at = Some(deadline);
        }
        // Commits that changed nothing on screen still wait for their
        // frame callbacks (Firefox paces its refresh driver on them): release
        // them one frame interval after the last frame, never while the
        // output is off.
        // Hidden surfaces (minimized, other workspaces, under the
        // switcher) wait for a real frame, so their apps stay asleep.
        if inner.frame_wanted() {
            frame_tick_wanted |= inner
                .take_frame_surfaces()
                .into_iter()
                .any(|surface| desktop.shows_surface(surface));
        }
        let mut frame_tick_at = None;
        if frame_tick_wanted && !backend.frame_pending() && backend.output_active() {
            let at = last_presented + frame_interval;
            if Instant::now() >= at {
                // What those commits show is on screen already: their
                // presentation feedback goes out with this tick.
                let frame = inner.presented();
                awaiting_shown = None;
                inner.frame_shown(frame, PresentedFrame::now(), backend.refresh_mhz());
                last_presented = Instant::now();
                frame_tick_wanted = false;
            } else {
                frame_tick_at = Some(at);
            }
        }
        // The refresh rate follows fullscreen content.
        inner.set_output_refresh(backend.refresh_mhz());
        // A renderer that fell back to software stops taking dma-bufs.
        sync_client_buffers(&inner, &backend)?;
        // HDR can turn on or off (a VT switch, a renderer fallback): clients
        // follow the output's description.
        let description = output_description(&backend.color_info(), color.icc_profile());
        if published_color.as_ref() != Some(&description) {
            inner.set_output_color(description);
            published_color = Some(description);
        }
        if scenario.capture == Capture::Ready
            && !desktop.has_pending_damage()
            && capture_quiet_until.is_none_or(|at| Instant::now() >= at)
            && let Some(path) = options.capture.as_deref()
        {
            let (width, height) = backend.size();
            write_ppm(path, backend.framebuffer(), width, height)?;
            scenario.capture = Capture::Done;
            if options.exit_after_capture {
                break;
            }
            println!("captured {}", path.display());
        }
        // I6: nothing is served while locked, blanked, or on another VT.
        // Before the `continue` below, so sustained input cannot keep the
        // gate open after the output went inactive (L8).
        inner.set_a11y_gate(lock_screen.is_active(), backend.output_active());
        // The lock screen's tree for the screen reader; unchanged trees
        // (typing a password) cost a comparison and send nothing.
        inner.set_a11y_lock_screen(lock_screen.a11y_tree());
        if let Some(shown) = lock_shown.take(
            lock_screen.is_active(),
            backend.output_active(),
            backend.frame_pending(),
        ) {
            inner.send_lock_shown(shown);
        }
        if backend.has_buffered_work()
            || (options.acceptance_drag
                && scenario.capture == Capture::Done
                && !backend.frame_pending())
        {
            continue;
        }
        // Rebuilt only when something it shows changed, not every wakeup.
        let lock_key = lock_screen.view_key();
        if lock_key.is_some() && lock_key != last_lock_key {
            desktop.set_lock_screen(lock_screen.view());
        }
        last_lock_key = lock_key;
        let timeout = [
            backend.wake_timeout(),
            inner.wake_timeout(Instant::now()),
            // The lock screen's clock, only while it can be seen.
            lock_screen
                .wake_timeout()
                .filter(|_| backend.output_active()),
            shell
                .restart_at
                .map(|at| at.saturating_duration_since(Instant::now())),
            consumers
                .iter()
                .filter_map(|consumer| consumer.restart_at)
                .min()
                .map(|at| at.saturating_duration_since(Instant::now())),
            ime.timeout(Instant::now()),
            scenario.timeout(),
            capture_quiet_until
                .filter(|_| scenario.capture == Capture::Ready)
                .map(|at| at.saturating_duration_since(Instant::now()))
                .filter(|remaining| !remaining.is_zero()),
            exit_at.map(|at| at.saturating_duration_since(Instant::now())),
            script.timeout(),
            render_pace_at.map(|at| at.saturating_duration_since(Instant::now())),
            transition_tick_at.map(|at| at.saturating_duration_since(Instant::now())),
            frame_tick_at.map(|at| at.saturating_duration_since(Instant::now())),
            color.timeout(),
            bell_flash_until.map(|at| at.saturating_duration_since(Instant::now())),
        ]
        .into_iter()
        .flatten()
        .min();
        #[cfg(target_os = "linux")]
        let timeout = timeout
            .into_iter()
            .chain(
                xwayland
                    .as_ref()
                    .and_then(|xwayland| xwayland.timeout(Instant::now())),
            )
            .min();
        let backend_fds = backend.wait_fds();
        let mut fds = backend_fds
            .into_iter()
            .map(PollFd::readable)
            .collect::<Vec<_>>();
        fds.push(PollFd::readable(inner.wakeup_fd()));
        fds.push(PollFd::readable(lock_screen.wakeup_fd()));
        fds.push(PollFd::readable(config_watcher.as_fd()));
        fds.extend(ime.wait_fd().map(PollFd::readable));
        #[cfg(target_os = "linux")]
        fds.extend(
            xwayland
                .iter()
                .flat_map(crystal_comp::xwayland::Xwayland::wait_fds)
                .map(PollFd::readable),
        );
        for process in [
            shell.process.as_ref(),
            desktop_client.as_ref(),
            kiosk.as_ref(),
        ]
        .into_iter()
        .chain(consumers.iter().map(|consumer| consumer.process.as_ref()))
        .flatten()
        {
            fds.push(PollFd::readable(process.exited.as_fd()));
        }
        fds.extend(
            debug_children
                .iter()
                .map(|process| PollFd::readable(process.exited.as_fd())),
        );
        fds.extend(
            launched
                .iter()
                .filter_map(|(_, exited)| exited.as_ref())
                .map(|exited| PollFd::readable(exited.as_fd())),
        );
        fds.extend(captures.exit_fds().map(PollFd::readable));
        crystal_sys::poll::wait(&mut fds, timeout)?;
    }
    Ok(())
}

/// The output's image description for `wp_color_management_v1`: its
/// signal (HDR or sRGB) and the display's own gamut, from the ICC profile
/// or else the EDID.
fn output_description(
    info: &crystal_comp::desktop::OutputColorInfo,
    profile: Option<&std::sync::Arc<crystal_renderer::color::IccProfile>>,
) -> crystal_comp::inner::OutputDescription {
    let edid = info.edid.as_ref();
    let hdr = edid.and_then(|edid| edid.hdr);
    crystal_comp::inner::OutputDescription {
        hdr: info.hdr_active,
        target_primaries: profile
            .and_then(|profile| profile.primaries)
            .or_else(|| edid.and_then(|edid| edid.primaries)),
        sdr_white_nits: info.sdr_white_nits,
        max_nits: hdr
            .and_then(|hdr| hdr.max_nits)
            .map(|nits| nits.round() as u32),
        min_nits_10000: hdr
            .and_then(|hdr| hdr.min_nits)
            .map(|nits| (nits * 10_000.0).round() as u32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The small decode gives the mean a full decode does.
    #[test]
    fn provisional_luma_matches_the_full_picture() {
        let directory = concat!(env!("CARGO_MANIFEST_DIR"), "/../crystal-renderer/testdata");
        // A large PNG, which is shrunk as it streams.
        let (width, height) = (1203, 677);
        let gradient: Vec<u32> = (0..width * height)
            .map(|i| {
                let (x, y) = (i % width, i / width);
                0xff00_0000 | (x * 255 / width) << 16 | (y * 255 / height) << 8 | (x ^ y) & 255
            })
            .collect();
        let png = std::env::temp_dir().join(format!("crystal-luma-{}.png", std::process::id()));
        std::fs::write(
            &png,
            crystal_renderer::encode_png(width, height, &gradient).unwrap(),
        )
        .unwrap();
        let png = png.to_str().unwrap().to_owned();
        for path in [
            format!("{directory}/gradient-baseline.jpg"),
            format!("{directory}/gradient-progressive.jpg"),
            png.clone(),
        ] {
            let name = &path;
            let data = std::fs::read(&path).unwrap();
            let full = crystal_renderer::decode_picture(&data, 8192 * 8192).unwrap();
            // Every pixel, not a sample, so the stride cannot alias.
            let image = full.image();
            let expected = image
                .pixels
                .iter()
                .map(|&pixel| {
                    f64::from(crystal_renderer::rgb_luma([
                        (pixel >> 16) as u8,
                        (pixel >> 8) as u8,
                        pixel as u8,
                    ]))
                })
                .sum::<f64>() as f32
                / image.pixels.len() as f32;
            let provisional = provisional_wallpaper_luma(&path).unwrap();
            assert!(
                (provisional - expected).abs() <= expected.max(1.0) * 0.03,
                "{name}: {provisional} against {expected}"
            );
        }
        let _ = std::fs::remove_file(png);
    }
}
