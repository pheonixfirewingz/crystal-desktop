mod agent_drag;
mod apps;
mod heads;
mod options;
mod reader_touch;
mod scenario;
mod session;
mod supervise;
mod touch;

use crystal_comp::desktop::{
    Backend, HeadlessBackend, LayerKind, PresentedFrame, SurfaceLayer, render_desktop,
};
use crystal_comp::drm::{DrmBackend, RendererChoice};
use crystal_comp::inner::{HeldPixels, InnerServer, SurfaceKind, SurfaceSnapshot};
use crystal_comp::nested::NestedBackend;
use options::{Options, parse_options};
use scenario::write_capture;
use std::path::PathBuf;
use std::time::{Duration, Instant};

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
                crystal_comp::gpu::GpuPainter::new(device.clone(), options.size.0, options.size.1)?;
            gpu.add_offscreen_target()?;
            let mut backend = crystal_comp::gpu::OffscreenBackend::new(gpu);
            for &(width, height) in &options.extra_heads {
                let mut gpu = crystal_comp::gpu::GpuPainter::new(device.clone(), width, height)?;
                gpu.add_offscreen_target()?;
                backend.add_head(gpu);
            }
            run(backend, &options)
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
            jelly: surface.jelly.scaled(scale_120),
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
                (scale_120 != 120 || surface.dmabuf.is_some())
                    && surface.buffer_size != (phys.width, phys.height)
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
        patched: surface
            .packed
            .as_ref()
            .and_then(HeldPixels::patched)
            .filter(|_| surface.pixels.is_empty()),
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

/// Runs a session on `backend` until it ends.
fn run<B: Backend>(backend: B, options: &Options) -> Result<(), Box<dyn std::error::Error>> {
    session::Session::start(backend, options)?.run()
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
        max_fall_nits: hdr
            .and_then(|hdr| hdr.max_frame_average_nits)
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
