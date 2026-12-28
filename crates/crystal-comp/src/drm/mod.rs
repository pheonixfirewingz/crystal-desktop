//! Direct DRM/KMS + evdev backend: Crystal as the session on a Linux VT.
//!
//! Start `crystal-comp --backend drm` from a text-console login. The user
//! needs access to `/dev/dri/card*` (logind's seat ACL, or the `video`
//! group) and to input devices: under crystal-greeter they come from the
//! session's root worker (`crystal_sys::input::use_device_broker`), which
//! revokes them on a VT switch; otherwise from the seat ACL
//! (`session/71-crystal-input.rules`) or the `input` group. No seatd or
//! logind API is used.
//!
//! Energy rules this backend follows:
//! - it sleeps in `poll` on the DRM, evdev, signal, and hotplug descriptors;
//! - frames are paced by page-flip completion and only damaged rows are
//!   copied into scan-out memory (rendering straight into it would be far
//!   slower: scan-out memory is write-combined, and compositing reads back);
//! - with Vulkan, a frame's completion fence is attached to its scan-out
//!   buffer and the flip is queued at once: the kernel waits for the GPU,
//!   so the compositor does not wake up just to see the GPU finish;
//! - an opaque full-screen client dma-buf with no overlays is flipped onto
//!   the display directly, skipping composition altogether;
//! - a fullscreen window that asks for it is flipped without waiting for
//!   vblank, and the refresh rate follows fullscreen video and games where
//!   the display can change it without blanking;
//! - the pointer lives on the cursor plane, so moving it renders nothing;
//! - after an idle timeout the CRTC is switched off (panel and backlight
//!   power down) and no frames are produced until input arrives;
//! - while another VT is active the backend releases the display and
//!   closes every input device (libinput suspended, or the evdev fallback's
//!   devices closed), so Crystal and its clients stop drawing entirely and
//!   cannot read the other session's input;
//! - Night Light and ICC calibration live in the CRTC's gamma table, which
//!   the display applies for free: no frame is drawn to change them.
//!
//! HDR switches the connector to BT.2100 PQ (`HDR_OUTPUT_METADATA`,
//! `Colorspace`, `max bpc`) and scans out 10-bit images that the GPU
//! renderer encodes from a half-float composition buffer; the switch
//! happens live, between flips, and is undone for other VTs.

mod input;
pub mod keymap;
mod motor;

use crate::desktop::{
    Backend, ClientBuffer, InputEvent, Keymap, OutputColor, OutputColorInfo, Presentation,
    RefreshPolicy,
};
use crate::gpu::{GpuPainter, HdrEncoding};
use crate::paint::Painter;
use crystal_renderer::color::{ColorFilter, EdidInfo, GammaRamp};
use crystal_renderer::{Canvas, Rect};
use crystal_sys::drm::{Card, CrtcState, Cursor, Framebuffer, Output};
use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use crystal_sys::gpu::{Device as GpuDevice, Dmabuf, Format, MODIFIER_LINEAR};
use crystal_sys::input::{InputConfig, InputSession, KeyboardLeds, SeatEvent};
use crystal_sys::signal::{Signal, SignalStream};
use crystal_sys::vt::Console;
use crystal_sys::watch::DirectoryWatcher;
use input::{Device, Frame};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const INPUT_DIRECTORY: &str = "/dev/input";
const KEY_F1: u16 = 59;
const KEY_F10: u16 = 68;
const KEY_F11: u16 = 87;
const KEY_F12: u16 = 88;
const KEY_ESC: u16 = 1;
const KEY_LEFTCTRL: u16 = 29;
const KEY_CAPSLOCK: u16 = 58;
/// Fastest a held media key repeats.
const MEDIA_REPEAT_INTERVAL: Duration = Duration::from_millis(120);

/// Which renderer composes frames.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RendererChoice {
    /// Vulkan when the GPU supports it, otherwise software.
    #[default]
    Auto,
    /// Vulkan, falling back to software only if it fails to start.
    Vulkan,
    /// The software renderer (the golden reference).
    Software,
}

impl std::str::FromStr for RendererChoice {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "auto" => Ok(Self::Auto),
            "vulkan" | "gpu" => Ok(Self::Vulkan),
            "software" | "cpu" => Ok(Self::Software),
            other => Err(format!("unknown renderer {other} (auto, vulkan, software)")),
        }
    }
}

/// Direct-session options.
#[derive(Clone, Debug)]
pub struct DrmOptions {
    /// DRM primary node; `None` picks the first card with a connected output.
    pub device: Option<PathBuf>,
    /// Switch the display off after this much inactivity.
    pub idle_blank: Option<Duration>,
    pub renderer: RendererChoice,
    /// Leave the VT in graphics mode and skip restoring the text console CRTC
    /// on exit, for a flicker-free handoff between the greeter and a session.
    pub seamless_exit: bool,
}

impl Default for DrmOptions {
    fn default() -> Self {
        Self {
            device: None,
            idle_blank: Some(Duration::from_mins(5)),
            renderer: RendererChoice::Auto,
            seamless_exit: false,
        }
    }
}

/// Scan-out layouts in order of preference: tiled layouts render faster and
/// let Intel display hardware compress the framebuffer (FBC), which saves
/// power on a static screen; linear works everywhere.
const SCANOUT_MODIFIERS: [u64; 3] = [
    0x0100_0000_0000_0002, // I915_FORMAT_MOD_Y_TILED
    0x0100_0000_0000_0001, // I915_FORMAT_MOD_X_TILED
    MODIFIER_LINEAR,
];

/// A client dma-buf imported as a DRM framebuffer for direct scan-out
/// (`fb == None`: the display rejected this buffer; do not retry).
struct DirectFb {
    buffer: Arc<ClientBuffer>,
    fb: Option<Framebuffer>,
}

/// What the hardware takes of [`Presentation`], and what is in use.
struct Pacing {
    presentation: Presentation,
    async_flips: bool,
    /// Immediate flips refused in a row while this window tears.
    async_refusals: u32,
    /// The refresh rate at start, in mHz.
    preferred: u32,
    /// The refresh rate `presentation` asks for.
    wanted: u32,
    /// Rates the display cannot change to without blanking.
    refused_rates: Vec<u32>,
    /// (fourcc, modifier) pairs a client buffer may be scanned out in.
    formats: Vec<(u32, u64)>,
    /// The last flip was immediate: it tore instead of waiting for vblank.
    torn: bool,
}

impl Pacing {
    /// The first immediate flip to a new buffer layout may be refused; a
    /// driver that refuses this many never takes them.
    const MAX_REFUSALS: u32 = 8;

    fn probe(card: &Card, output: &Output) -> Self {
        // Page flips keep the mode set's pixel format.
        let mut formats = card.scanout_formats(output).unwrap_or_default();
        formats.retain(|&(fourcc, _)| fourcc == Format::Xrgb8888.fourcc());
        Self {
            presentation: Presentation::default(),
            async_flips: card.async_flips(),
            async_refusals: 0,
            preferred: output.refresh_mhz(),
            wanted: output.refresh_mhz(),
            refused_rates: Vec::new(),
            formats,
            torn: false,
        }
    }

    /// Queues a flip, immediate when frames may tear.
    fn flip(&mut self, card: &Card, output: &Output, framebuffer: &Framebuffer) -> io::Result<()> {
        if self.presentation.tearing && self.async_flips && self.async_refusals < Self::MAX_REFUSALS
        {
            match card.page_flip_async(output, framebuffer) {
                Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
                    self.async_refusals += 1;
                }
                result => {
                    self.async_refusals = 0;
                    self.torn = result.is_ok();
                    return result;
                }
            }
        }
        self.torn = false;
        card.page_flip(output, framebuffer)
    }
}

/// The refresh rate for `policy` among `rates` (all mHz). A video needs a
/// rate at least twice its own: at exactly its rate, a faster video could
/// not be told from one that fills every refresh.
fn refresh_for(policy: RefreshPolicy, rates: &[u32], preferred: u32) -> u32 {
    match policy {
        RefreshPolicy::Preferred => preferred,
        RefreshPolicy::Highest => rates.iter().copied().max().unwrap_or(preferred),
        RefreshPolicy::MultipleOf(rate) => rates
            .iter()
            .copied()
            .filter(|&refresh| {
                let ratio = f64::from(refresh) / f64::from(rate);
                // 1000/1001 rates differ by 0.1%.
                ratio > 1.9 && (ratio / ratio.round() - 1.0).abs() < 0.002
            })
            .min_by_key(|&refresh| {
                let multiple = (f64::from(refresh) / f64::from(rate)).round() as u32;
                (multiple, refresh != preferred, refresh)
            })
            .unwrap_or(preferred),
    }
}

enum InputSource {
    /// Seat-wide input session (`libinput` on Linux).
    Session(InputSession),
    /// Direct evdev fallback when `libinput` is unavailable.
    Evdev {
        watcher: Option<DirectoryWatcher>,
        devices: Vec<Device>,
    },
}

fn input_config(settings: &crate::desktop::InputSettings) -> InputConfig {
    InputConfig {
        natural_scroll: settings.natural_scroll,
        two_finger_scroll: settings.two_finger_scroll,
        tap_to_click: settings.tap_to_click,
        clickfinger: settings.clickfinger,
    }
}

pub struct DrmBackend {
    card: Card,
    output: Output,
    saved_crtc: Option<CrtcState>,
    framebuffers: [Option<Framebuffer>; 2],
    /// The GPU targets behind `framebuffers`, as dma-bufs: a frame's fence
    /// is attached to its buffer so the flip waits for the GPU.
    scanout: Vec<Dmabuf>,
    /// Client dma-bufs imported for direct scan-out, keyed by buffer address.
    direct_fbs: HashMap<usize, DirectFb>,
    /// The client buffer currently on screen, kept alive until the next flip
    /// completes so its DRM framebuffer is not removed while scanned out.
    direct_front: Option<Arc<ClientBuffer>>,
    /// The client buffer queued in an in-flight flip.
    direct_pending: Option<Arc<ClientBuffer>>,
    /// The framebuffers are older than the client buffer flipped last.
    composed_stale: bool,
    pacing: Pacing,
    /// The kernel accepts fences on scan-out buffers (Linux 6.0+); without
    /// that, the flip waits for `render_fence` to be readable.
    fenced_flips: bool,
    /// Composes on the GPU straight into the framebuffers when present;
    /// otherwise frames are drawn into `pixels` and copied.
    gpu: Option<GpuPainter>,
    /// The GPU's completion fence for the frame waiting to be flipped, and
    /// when that frame was submitted.
    render_fence: Option<OwnedFd>,
    submitted_at: Instant,
    /// Submit to completion of the last GPU frame (`--frame-stats`).
    gpu_time: Option<Duration>,
    /// The next frame must be drawn in full (renderer changed or a frame
    /// was lost).
    full_redraw: bool,
    /// Index of the framebuffer currently on screen.
    front: usize,
    /// Damage of the frame shown before the current one; the back buffer
    /// still holds that frame and must catch up on it.
    previous_damage: Vec<Rect>,
    flip_pending: bool,
    /// The flip that completed last, until the main loop takes it.
    shown: Option<crate::desktop::PresentedFrame>,
    pixels: Vec<u32>,
    /// The cursor plane image, when the device has one.
    cursor: Option<Cursor>,
    /// The plane's top-left corner (pointer minus hotspot) and hotspot.
    cursor_position: (i32, i32),
    cursor_hotspot: (i32, i32),
    cursor_visible: bool,
    console: Console,
    signals: SignalStream,
    input: InputSource,
    events: VecDeque<InputEvent>,
    keymap: Option<Keymap>,
    modifiers: keymap::Modifiers,
    motor: motor::Motor,
    pressed_keys: BTreeSet<u16>,
    pointer: (f64, f64),
    /// A client locked the pointer: motion moves nothing and is reported
    /// only as [`InputEvent::PointerDelta`].
    pointer_locked: bool,
    /// A client confined the pointer to these output rectangles.
    pointer_confinement: Option<Arc<[Rect]>>,
    last_typing: Option<Instant>,
    /// The last media-key repeat passed on, to pace the kernel's 30 Hz.
    last_media_repeat: Option<Instant>,
    session_active: bool,
    blanked: bool,
    /// Whether `set_crtc` has been called with a rendered framebuffer yet.
    /// Deferred until the first rendered frame so an uninitialized buffer is
    /// never scanned out on startup.
    crtc_set: bool,
    seamless_exit: bool,
    /// Idle blank and idle lock, counted from the last input.
    idle: crate::idle::IdleTimer,
    /// The idle lock came due; taken by the compositor.
    idle_lock_due: bool,
    started: Instant,
    input_settings: crate::desktop::InputSettings,
    color: ColorState,
}

/// The output's colour: what Settings asked for, what the hardware can
/// do, and what is programmed.
struct ColorState {
    wanted: OutputColor,
    /// CRTC gamma table entries (0: none).
    gamma_size: u32,
    /// The table found at start, restored for other VTs and on exit.
    saved_gamma: Option<[Vec<u16>; 3]>,
    /// The ramp last programmed, to skip identical ioctls.
    applied_gamma: Option<GammaRamp>,
    /// The CRTC has a colour matrix, and programming it has not failed.
    color_matrix: bool,
    /// The filter whose matrix is programmed (the gamma ioctl removes it).
    applied_matrix: Option<ColorFilter>,
    edid: Option<EdidInfo>,
    /// The connector and display accept HDR (the renderer is checked
    /// separately: HDR needs Vulkan).
    hdr_capable: bool,
    hdr_active: bool,
    /// HDR must be switched on or off once the display is idle.
    hdr_switch_pending: bool,
}

impl ColorState {
    fn probe(card: &Card, output: &Output) -> Self {
        let gamma_size = card.gamma_size(output).unwrap_or(0);
        let saved_gamma = (gamma_size > 0).then(|| card.gamma(output).ok()).flatten();
        let edid = card
            .edid(output)
            .ok()
            .flatten()
            .and_then(|bytes| crystal_renderer::color::parse_edid(&bytes));
        let hdr_capable =
            edid.as_ref().is_some_and(EdidInfo::supports_pq) && card.hdr_capable(output);
        if let Some(edid) = &edid {
            eprintln!(
                "crystal-drm: display {} ({}, gamma table {gamma_size})",
                edid.name.as_deref().unwrap_or("unnamed"),
                if hdr_capable { "HDR" } else { "SDR" },
            );
        }
        Self {
            wanted: OutputColor::default(),
            gamma_size,
            saved_gamma,
            applied_gamma: None,
            color_matrix: card.has_color_matrix(output),
            applied_matrix: None,
            edid,
            hdr_capable,
            hdr_active: false,
            hdr_switch_pending: false,
        }
    }

    /// The CRTC applies the colour filter: its matrix, and the inversion
    /// in the gamma table. Not to an HDR signal, whose values are PQ.
    fn filters(&self) -> bool {
        self.color_matrix && self.gamma_size > 0 && !self.hdr_active
    }

    /// The filter the CRTC should apply now.
    fn filter_in_use(&self) -> ColorFilter {
        if self.filters() {
            self.wanted.filter
        } else {
            ColorFilter::Off
        }
    }

    fn hdr_metadata(&self) -> crystal_sys::drm::HdrMetadata {
        let hdr = self.edid.as_ref().and_then(|edid| edid.hdr);
        let nits =
            |value: Option<f64>| value.map_or(0, |nits| nits.round().clamp(0.0, 65535.0) as u16);
        let max = hdr.and_then(|hdr| hdr.max_nits);
        crystal_sys::drm::HdrMetadata {
            max_luminance: nits(max),
            min_luminance: hdr.and_then(|hdr| hdr.min_nits).map_or(0, |nits| {
                (nits * 10_000.0).round().clamp(0.0, 65535.0) as u16
            }),
            max_cll: nits(max),
            max_fall: nits(hdr.and_then(|hdr| hdr.max_frame_average_nits)),
        }
    }

    fn encoding(&self) -> Option<HdrEncoding> {
        let white = self.wanted.hdr_sdr_white?;
        Some(HdrEncoding {
            sdr_white_nits: white as f32,
            peak_nits: self
                .edid
                .as_ref()
                .and_then(|edid| edid.hdr)
                .and_then(|hdr| hdr.max_nits)
                .map(|nits| nits as f32),
            gains: self.wanted.gains.map(|gain| gain as f32),
        })
    }
}

impl DrmBackend {
    /// Takes over the controlling VT and the display. Must run before any
    /// other thread starts: it blocks the session signals process-wide.
    pub fn open(options: &DrmOptions) -> io::Result<Self> {
        let signals = SignalStream::new(&[
            Signal::Hangup,
            Signal::Interrupt,
            Signal::Terminate,
            Signal::User1,
            Signal::User2,
        ])?;
        let mut console = Console::open_controlling().map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("the DRM backend must start from a Linux text-console (VT) login: {error}"),
            )
        })?;
        let (card, output) = open_card(options.device.as_deref())?;
        let saved_crtc = card.save_crtc(&output).ok();
        let color = ColorState::probe(&card, &output);
        let pacing = Pacing::probe(&card, &output);
        let (gpu, framebuffers, scanout) = match options.renderer {
            RendererChoice::Software => (None, dumb_framebuffers(&card, &output)?, Vec::new()),
            // Runs before any other thread starts, so only the GPU's own
            // Vulkan driver is loaded.
            choice => match GpuDevice::open_hardware(Some(card.device_number()?))
                .and_then(|device| open_gpu_with(&card, device, &output))
            {
                Ok((gpu, framebuffers, scanout)) => {
                    eprintln!(
                        "crystal-drm: composing with Vulkan on {}",
                        gpu.device().name()
                    );
                    (Some(gpu), framebuffers, scanout)
                }
                Err(error) => {
                    let wanted = if choice == RendererChoice::Vulkan {
                        " (requested)"
                    } else {
                        ""
                    };
                    eprintln!(
                        "crystal-drm: Vulkan unavailable{wanted}: {error}; using software rendering"
                    );
                    (None, dumb_framebuffers(&card, &output)?, Vec::new())
                }
            },
        };
        let cursor = card
            .create_cursor()
            .inspect_err(|error| {
                eprintln!("crystal-drm: no cursor plane ({error}); drawing the pointer");
            })
            .ok();
        console.enter_graphics()?;
        let input_settings = crate::desktop::InputSettings::default();
        let input = match InputSession::open(input_config(&input_settings)) {
            Ok(session) => {
                eprintln!(
                    "crystal-drm: libinput session ({} devices)",
                    session.device_count()
                );
                for name in session.device_names() {
                    eprintln!("crystal-drm: libinput device ({name})");
                }
                InputSource::Session(session)
            }
            Err(error) => {
                eprintln!("crystal-drm: libinput unavailable ({error}); using evdev directly");
                InputSource::Evdev {
                    watcher: DirectoryWatcher::new(Path::new(INPUT_DIRECTORY)).ok(),
                    devices: Vec::new(),
                }
            }
        };
        let initial = keymap::compile(&keymap::KeymapSpec::us())?;
        let mut backend = Self {
            pixels: if gpu.is_some() {
                Vec::new()
            } else {
                vec![0; output.width as usize * output.height as usize]
            },
            gpu,
            render_fence: None,
            submitted_at: Instant::now(),
            gpu_time: None,
            full_redraw: false,
            pointer: (
                f64::from(output.width) / 2.0,
                f64::from(output.height) / 2.0,
            ),
            pointer_locked: false,
            pointer_confinement: None,
            card,
            output,
            saved_crtc,
            framebuffers,
            scanout,
            direct_fbs: HashMap::new(),
            direct_front: None,
            direct_pending: None,
            composed_stale: false,
            pacing,
            fenced_flips: true,
            cursor,
            cursor_position: (0, 0),
            cursor_hotspot: (0, 0),
            cursor_visible: false,
            front: 0,
            previous_damage: Vec::new(),
            flip_pending: false,
            shown: None,
            console,
            signals,
            input,
            events: VecDeque::new(),
            keymap: Some(keymap_from_text(&initial.text)?),
            modifiers: keymap::Modifiers::new(initial.state, initial.num_layouts),
            motor: motor::Motor::default(),
            pressed_keys: BTreeSet::new(),
            last_typing: None,
            last_media_repeat: None,
            session_active: true,
            blanked: false,
            crtc_set: false,
            seamless_exit: options.seamless_exit,
            idle: crate::idle::IdleTimer::new(options.idle_blank, Instant::now()),
            idle_lock_due: false,
            started: Instant::now(),
            input_settings,
            color,
        };
        backend.rescan_devices();
        backend.sync_leds();
        let no_devices = match &backend.input {
            InputSource::Session(session) => session.device_count() == 0,
            InputSource::Evdev { devices, .. } => devices.is_empty(),
        };
        if no_devices {
            eprintln!(
                "crystal-drm: no readable keyboard or pointer under {INPUT_DIRECTORY}; \
                 crystal-greeter hands them over, other display managers need \
                 session/71-crystal-input.rules"
            );
        }
        // Clients implement repeat themselves; 25 Hz after 600 ms.
        backend.events.push_back(InputEvent::RepeatInfo {
            rate: 25,
            delay_ms: 600,
        });
        Ok(backend)
    }

    pub fn output(&self) -> &Output {
        &self.output
    }

    fn show_front(&mut self) -> io::Result<()> {
        let framebuffer = self.framebuffers[self.front].as_ref();
        self.card.set_crtc(&self.output, framebuffer)?;
        self.crtc_set = true;
        self.full_redraw |= std::mem::take(&mut self.composed_stale);
        // A mode set (or another VT) may have reset the gamma table.
        self.color.applied_gamma = None;
        self.apply_gamma();
        self.direct_front = None;
        self.direct_pending = None;
        self.prune_direct_fbs();
        // A mode set (VT switch back, unblank) resets the cursor plane.
        self.apply_cursor();
        Ok(())
    }

    fn prune_direct_fbs(&mut self) {
        let card = &self.card;
        self.direct_fbs.retain(|_, entry| {
            let keep = Arc::strong_count(&entry.buffer) > 1;
            if !keep && let Some(fb) = entry.fb.take() {
                card.destroy_framebuffer(fb);
            }
            keep
        });
    }

    fn clear_direct_fbs(&mut self) {
        self.direct_front = None;
        self.direct_pending = None;
        for (_, mut entry) in self.direct_fbs.drain() {
            if let Some(fb) = entry.fb.take() {
                self.card.destroy_framebuffer(fb);
            }
        }
    }

    fn apply_cursor(&mut self) {
        if !self.cursor_visible {
            return;
        }
        let (x, y) = self.cursor_position;
        if let Err(error) = self
            .card
            .show_cursor(&self.output, self.cursor.as_ref())
            .and_then(|()| self.card.move_cursor(&self.output, x, y))
        {
            eprintln!("crystal-drm: cursor plane update failed: {error}");
        }
    }

    fn rescan_devices(&mut self) {
        // Another session's devices stay closed until this VT is back.
        if !self.session_active {
            return;
        }
        let leds = self.keyboard_leds();
        let InputSource::Evdev { devices, .. } = &mut self.input else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(INPUT_DIRECTORY) else {
            return;
        };
        let mut paths = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("event"))
            })
            .collect::<Vec<_>>();
        paths.sort();
        for path in paths {
            if devices.iter().any(|device| device.path == path) {
                continue;
            }
            if let Some(mut device) = Device::open(&path) {
                device.configure(&self.input_settings);
                if device.kind == input::Kind::Keyboard {
                    let _ = device.device.set_leds(leds);
                }
                eprintln!(
                    "crystal-drm: {} {:?} ({})",
                    path.display(),
                    device.kind,
                    device.device.name()
                );
                devices.push(device);
            }
        }
    }

    fn handle_signals(&mut self) -> io::Result<()> {
        while let Some(signal) = self.signals.read()? {
            match signal {
                Signal::User1 => self.release_session()?,
                Signal::User2 => self.acquire_session()?,
                Signal::Hangup | Signal::Interrupt | Signal::Terminate => {
                    self.events.push_back(InputEvent::Close);
                }
            }
        }
        Ok(())
    }

    /// Another VT asked for the display: let it go and stop all input.
    fn release_session(&mut self) -> io::Result<()> {
        self.release_held_input();
        self.session_active = false;
        self.flip_pending = false;
        if self.render_fence.take().is_some() {
            // That frame is never shown; redraw everything on return.
            self.full_redraw = true;
        }
        // Devices are closed, not just left unread: what the next session
        // types never reaches this process.
        match &mut self.input {
            InputSource::Session(session) => session.suspend(),
            InputSource::Evdev { devices, .. } => devices.clear(),
        }
        // The next VT gets an SDR signal and the console's own gamma.
        if self.color.hdr_active {
            let _ = self.card.set_hdr(&self.output, None);
        }
        self.restore_gamma();
        let _ = self.card.set_master(false);
        self.console.acknowledge_release()
    }

    fn acquire_session(&mut self) -> io::Result<()> {
        self.console.acknowledge_acquire()?;
        self.card.set_master(true)?;
        self.session_active = true;
        self.flip_pending = false;
        self.blanked = false;
        self.idle.activity(Instant::now());
        // Discard input that arrived for the other session.
        match &mut self.input {
            InputSource::Session(session) => {
                if let Err(error) = session.resume() {
                    eprintln!("crystal-drm: libinput resume failed: {error}");
                }
            }
            InputSource::Evdev { .. } => self.rescan_devices(),
        }
        self.sync_leds();
        if self.color.hdr_active
            && let Err(error) = self
                .card
                .set_hdr(&self.output, Some(&self.color.hdr_metadata()))
        {
            eprintln!("crystal-drm: HDR could not be restored ({error})");
        }
        if self.crtc_set {
            self.show_front()?;
        }
        Ok(())
    }

    /// Programs the gamma table and colour matrix: calibration, Night
    /// Light, and the colour filter in SDR. In HDR the renderer applies
    /// Night Light and the filter, and the table stays linear.
    fn apply_gamma(&mut self) {
        // Unblanking and VT switches show the front buffer again, which
        // programs the table then.
        if self.color.gamma_size == 0 || !self.session_active || self.blanked {
            return;
        }
        let filter = self.color.filter_in_use();
        let programmed = self.program_gamma(filter);
        if filter != ColorFilter::Off && !(programmed && self.program_matrix(filter)) {
            // The renderer filters instead.
            self.color.color_matrix = false;
            self.program_gamma(ColorFilter::Off);
        }
        if self.color.filter_in_use() == ColorFilter::Off {
            self.program_matrix(ColorFilter::Off);
        }
    }

    /// Programs the gamma table. `false`: the driver refused.
    fn program_gamma(&mut self, filter: ColorFilter) -> bool {
        let size = self.color.gamma_size as usize;
        let ramp = if self.color.hdr_active {
            GammaRamp::new(size, None, [1.0; 3])
        } else {
            GammaRamp::with_inversion(
                size,
                self.color.wanted.calibration.as_deref(),
                self.color.wanted.gains,
                filter.inverts(),
            )
        };
        if self.color.applied_gamma.as_ref() == Some(&ramp) {
            return true;
        }
        match self
            .card
            .set_gamma(&self.output, &ramp.red, &ramp.green, &ramp.blue)
        {
            Ok(()) => {
                self.color.applied_gamma = Some(ramp);
                self.color.applied_matrix = None;
                true
            }
            Err(error) => {
                eprintln!("crystal-drm: gamma table update failed ({error})");
                false
            }
        }
    }

    /// Programs the filter's colour matrix. `false`: the driver refused.
    fn program_matrix(&mut self, filter: ColorFilter) -> bool {
        // An inversion alone is all in the gamma table.
        let matrix = Some(filter.matrix()).filter(|matrix| *matrix != ColorFilter::Off.matrix());
        let wanted = matrix.map(|_| filter);
        if self.color.applied_matrix == wanted {
            return true;
        }
        match self.card.set_color_matrix(&self.output, matrix) {
            Ok(()) => {
                self.color.applied_matrix = wanted;
                true
            }
            Err(error) => {
                eprintln!("crystal-drm: colour matrix update failed ({error})");
                self.color.applied_matrix = None;
                false
            }
        }
    }

    fn restore_gamma(&mut self) {
        if let Some([red, green, blue]) = &self.color.saved_gamma
            && self.color.applied_gamma.is_some()
        {
            let restored = self.card.set_gamma(&self.output, red, green, blue);
            if restored.is_ok() {
                self.color.applied_matrix = None;
            }
        }
        self.color.applied_gamma = None;
        self.program_matrix(ColorFilter::Off);
    }

    /// HDR is wanted, possible, and not yet on (or the reverse).
    fn hdr_switch_wanted(&self) -> bool {
        let wanted = self.color.wanted.hdr_sdr_white.is_some()
            && self.color.hdr_capable
            && self.gpu.is_some();
        wanted != self.color.hdr_active
    }

    /// Switches between SDR and HDR scan-out once no frame is in flight:
    /// new scan-out images in the other format, the connector's HDR
    /// properties, and a mode set. Falls back to SDR on any failure.
    fn switch_hdr(&mut self) -> io::Result<()> {
        if !self.hdr_switch_wanted() {
            self.color.hdr_switch_pending = false;
            return Ok(());
        }
        if !self.session_active || self.flip_pending || self.render_fence.is_some() {
            self.color.hdr_switch_pending = true;
            return Ok(());
        }
        self.color.hdr_switch_pending = false;
        let on = !self.color.hdr_active;
        let result = self.rebuild_scanout(on);
        if let Err(error) = result {
            eprintln!("crystal-drm: HDR unavailable ({error}); staying in SDR");
            self.color.hdr_capable = false;
            if on {
                let _ = self.card.set_hdr(&self.output, None);
                if let Err(error) = self.rebuild_scanout(false) {
                    return self.fall_back_to_software(&error);
                }
            }
        }
        Ok(())
    }

    fn rebuild_scanout(&mut self, hdr: bool) -> io::Result<()> {
        if self.gpu.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "HDR needs the Vulkan renderer",
            ));
        }
        let format = if hdr {
            Format::Xrgb2101010
        } else {
            Format::Xrgb8888
        };
        self.clear_direct_fbs();
        for framebuffer in &mut self.framebuffers {
            if let Some(framebuffer) = framebuffer.take() {
                self.card.destroy_framebuffer(framebuffer);
            }
        }
        self.scanout.clear();
        let gpu = self.gpu.as_mut().expect("checked above");
        let (framebuffers, scanout) = scanout_targets(&self.card, gpu, format)?;
        let encoding = if hdr { self.color.encoding() } else { None };
        gpu.set_hdr(encoding, format)?;
        gpu.clear_to_black()?;
        self.framebuffers = framebuffers;
        self.scanout = scanout;
        self.card.set_hdr(
            &self.output,
            hdr.then(|| self.color.hdr_metadata()).as_ref(),
        )?;
        self.color.hdr_active = hdr;
        self.front = 0;
        self.previous_damage.clear();
        self.full_redraw = true;
        if !self.blanked && self.crtc_set {
            self.show_front()?;
        }
        eprintln!(
            "crystal-drm: {} output",
            if hdr {
                "HDR (BT.2100 PQ, 10-bit)"
            } else {
                "SDR"
            }
        );
        Ok(())
    }

    /// Sends releases for every held key so clients never see stuck keys.
    fn release_held_input(&mut self) {
        let released = self.motor.reset();
        self.motor_output(released, Instant::now());
        for key in std::mem::take(&mut self.pressed_keys) {
            self.events.push_back(InputEvent::Key {
                key: u32::from(key),
                pressed: false,
            });
        }
        self.modifiers.release_all();
        self.push_modifiers();
    }

    fn push_modifiers(&mut self) {
        self.events.push_back(InputEvent::Modifiers {
            depressed: self.modifiers.depressed(),
            latched: self.modifiers.latched(),
            locked: self.modifiers.locked(),
            group: self.modifiers.group(),
        });
    }

    fn keyboard_leds(&self) -> KeyboardLeds {
        self.modifiers.leds()
    }

    fn sync_leds(&mut self) {
        let leds = self.keyboard_leds();
        match &mut self.input {
            InputSource::Session(session) => session.set_leds(leds),
            InputSource::Evdev { devices, .. } => {
                for device in devices {
                    if device.kind == input::Kind::Keyboard {
                        let _ = device.device.set_leds(leds);
                    }
                }
            }
        }
    }

    /// A touch position (fractions of the screen) in output pixels.
    fn output_point(&self, x: f64, y: f64) -> (f64, f64) {
        (
            x * f64::from(self.output.width.saturating_sub(1)),
            y * f64::from(self.output.height.saturating_sub(1)),
        )
    }

    fn read_input(&mut self) {
        let now = Instant::now();
        let mut keys = Vec::new();
        let mut frame = Frame::default();
        match &mut self.input {
            InputSource::Session(session) => {
                let mut seat_events = Vec::new();
                if let Err(error) = session.read(&mut seat_events) {
                    eprintln!("crystal-drm: libinput read failed: {error}");
                }
                for event in seat_events {
                    match event {
                        SeatEvent::Key { key, pressed } => keys.push((key, pressed)),
                        SeatEvent::PointerMotion { dx, dy } => {
                            frame.motion.0 += dx;
                            frame.motion.1 += dy;
                        }
                        SeatEvent::PointerButton { button, pressed } => {
                            frame
                                .events
                                .push(InputEvent::PointerButton { button, pressed });
                        }
                        SeatEvent::PointerAxis {
                            axis,
                            value,
                            source,
                            v120,
                        } => {
                            frame.events.push(InputEvent::PointerAxis {
                                axis,
                                value,
                                source,
                                v120: v120.round() as i32,
                                inverted: self.input_settings.natural_scroll,
                            });
                        }
                        SeatEvent::PointerAxisStop { axis, .. } => {
                            frame.events.push(InputEvent::PointerAxisStop { axis });
                        }
                        SeatEvent::Gesture(gesture) => {
                            frame.events.push(InputEvent::Gesture(gesture));
                        }
                        // The touchscreen covers the one output.
                        SeatEvent::TouchDown { slot, x, y } => {
                            let (x, y) = self.output_point(x, y);
                            frame.events.push(InputEvent::TouchDown { id: slot, x, y });
                        }
                        SeatEvent::TouchMotion { slot, x, y } => {
                            let (x, y) = self.output_point(x, y);
                            frame
                                .events
                                .push(InputEvent::TouchMotion { id: slot, x, y });
                        }
                        SeatEvent::TouchUp { slot } => {
                            frame.events.push(InputEvent::TouchUp { id: slot });
                        }
                        SeatEvent::TouchFrame => frame.events.push(InputEvent::TouchFrame),
                        // The tablet covers the one output too.
                        SeatEvent::Tablet(mut tablet) => {
                            use crystal_sys::input::TabletEvent;
                            if let TabletEvent::Proximity { axes, .. }
                            | TabletEvent::Axis { axes, .. }
                            | TabletEvent::Tip { axes, .. } = &mut tablet
                            {
                                (axes.x, axes.y) = self.output_point(axes.x, axes.y);
                            }
                            frame.events.push(InputEvent::Tablet(tablet));
                        }
                        SeatEvent::TouchCancel => frame.events.push(InputEvent::TouchCancel),
                    }
                }
            }
            InputSource::Evdev { devices, .. } => {
                let mut index = 0;
                while index < devices.len() {
                    let device = &mut devices[index];
                    if let Err(error) = device.read(&mut keys, &mut frame, self.last_typing, now) {
                        eprintln!(
                            "crystal-drm: input device {} removed: {error}",
                            device.path.display()
                        );
                        devices.remove(index);
                    } else {
                        index += 1;
                    }
                }
            }
        }
        if !self.session_active {
            return;
        }
        let active = !keys.is_empty() || !frame.events.is_empty() || frame.motion != (0.0, 0.0);
        if active {
            self.idle.activity(now);
            if self.blanked {
                self.blanked = false;
                // After `conceal` the display stays off until the next
                // frame (the lock screen) sets it.
                if self.crtc_set {
                    let _ = self.show_front();
                }
            }
        }
        for (key, pressed) in keys {
            self.device_key(key, pressed, now);
        }
        if frame.motion != (0.0, 0.0) {
            self.move_pointer(frame.motion, now);
        }
        for event in frame.events {
            match event {
                InputEvent::PointerButton { button, pressed } => {
                    let out = self.motor.button(button, pressed);
                    self.motor_output(out, now);
                }
                event => {
                    self.motor.cancel_dwell();
                    self.events.push_back(event);
                }
            }
        }
    }

    /// Runs the motor aids' deadlines: slow keys, mouse keys, dwell click.
    fn tick_motor(&mut self) {
        let now = Instant::now();
        if !self.session_active || self.motor.deadline().is_none_or(|at| at > now) {
            return;
        }
        let out = self.motor.tick(self.modifiers.leds().num_lock, now);
        if !out.is_empty() {
            self.idle.activity(now);
        }
        self.filtered_output(out, now);
    }

    /// Output of a key or a deadline. Its clicks pass the filter like a
    /// device's, so they end a latch too.
    fn filtered_output(&mut self, out: Vec<motor::Output>, now: Instant) {
        for output in out {
            let out = match output {
                motor::Output::Button(button, pressed) => self.motor.button(button, pressed),
                output => vec![output],
            };
            self.motor_output(out, now);
        }
    }

    fn motor_output(&mut self, out: Vec<motor::Output>, now: Instant) {
        for output in out {
            match output {
                motor::Output::Key(key, pressed) => self.key(key, pressed, now),
                motor::Output::Button(button, pressed) => self
                    .events
                    .push_back(InputEvent::PointerButton { button, pressed }),
                motor::Output::Motion(dx, dy) => self.move_pointer((dx, dy), now),
            }
        }
    }

    fn move_pointer(&mut self, (dx, dy): (f64, f64), now: Instant) {
        let speed = self.input_settings.pointer_speed;
        self.events.push_back(InputEvent::PointerDelta {
            dx: dx * speed,
            dy: dy * speed,
            unaccel_dx: dx,
            unaccel_dy: dy,
        });
        if self.pointer_locked {
            return;
        }
        let max_x = f64::from(self.output.width.saturating_sub(1));
        let max_y = f64::from(self.output.height.saturating_sub(1));
        let mut next = (
            (self.pointer.0 + dx * speed).clamp(0.0, max_x),
            (self.pointer.1 + dy * speed).clamp(0.0, max_y),
        );
        if let Some(region) = self.pointer_confinement.as_deref() {
            next = crate::desktop::confine_point(region, self.pointer, next);
        }
        self.pointer = next;
        self.events.push_back(InputEvent::PointerMotion {
            x: self.pointer.0,
            y: self.pointer.1,
        });
        // About 12 pixels at 1080p, more on denser screens.
        let radius = (f64::from(self.output.height) / 90.0).max(10.0);
        self.motor.moved(self.pointer, radius, now);
    }

    /// A key from a device, before the motor aids and modifier tracking.
    fn device_key(&mut self, key: u16, pressed: bool, now: Instant) {
        // Remap before modifier tracking so a Caps Lock acting as Control
        // is a real Control for clients.
        let key = match (key, self.input_settings.caps_lock) {
            (KEY_CAPSLOCK, crate::desktop::CapsLockKey::Escape) => KEY_ESC,
            (KEY_CAPSLOCK, crate::desktop::CapsLockKey::Control) => KEY_LEFTCTRL,
            (key, _) => key,
        };
        let num_lock = self.modifiers.leds().num_lock;
        let out = self.motor.key(key, pressed, num_lock, now);
        self.filtered_output(out, now);
    }

    fn key(&mut self, key: u16, pressed: bool, now: Instant) {
        if pressed
            && self.modifiers.control_alt()
            && let Some(vt) = vt_for_key(key)
        {
            // Ctrl+Alt+Fn switches VTs and is never seen by clients.
            if let Err(error) = self.console.switch_to(vt) {
                eprintln!("crystal-drm: VT switch to {vt} failed: {error}");
            }
            return;
        }
        if pressed {
            if !self.pressed_keys.insert(key) {
                // A held volume or backlight key steps about 8 times a second.
                let paced = self
                    .last_media_repeat
                    .is_none_or(|last| now.duration_since(last) >= MEDIA_REPEAT_INTERVAL);
                if crystal_sys::input::REPEATING_MEDIA_KEYS.contains(&key) && paced {
                    self.last_media_repeat = Some(now);
                    self.events.push_back(InputEvent::Key {
                        key: u32::from(key),
                        pressed: true,
                    });
                }
                return;
            }
        } else if !self.pressed_keys.remove(&key) {
            return;
        }
        let locked_before = self.modifiers.locked();
        let modifier_changed = self.modifiers.update(key, pressed);
        if pressed && !modifier_changed {
            self.last_typing = Some(now);
        }
        self.events.push_back(InputEvent::Key {
            key: u32::from(key),
            pressed,
        });
        if modifier_changed {
            self.push_modifiers();
            if self.modifiers.locked() != locked_before {
                self.sync_leds();
            }
        }
    }

    fn check_idle(&mut self) {
        if !self.session_active {
            return;
        }
        let due = self.idle.due(Instant::now(), self.blanked);
        self.idle_lock_due |= due.lock;
        if due.blank && self.card.set_crtc(&self.output, None).is_ok() {
            self.blanked = true;
            self.flip_pending = false;
            self.direct_front = None;
            self.direct_pending = None;
            self.prune_direct_fbs();
        }
    }

    /// Copies the damaged rows into the back buffer and queues a flip.
    fn scan_out(&mut self, damage: &[Rect]) -> io::Result<()> {
        let back = 1 - self.front;
        let width = self.output.width as usize;
        let height = self.output.height as usize;
        let Some(framebuffer) = self.framebuffers[back].as_mut() else {
            return Ok(());
        };
        let pitch = framebuffer.pitch() as usize;
        let bytes = framebuffer.bytes_mut();
        for rect in self.previous_damage.iter().chain(damage) {
            let x0 = (rect.x.max(0) as usize).min(width);
            let x1 = ((rect.x + rect.width as i32).max(0) as usize).min(width);
            let y0 = (rect.y.max(0) as usize).min(height);
            let y1 = ((rect.y + rect.height as i32).max(0) as usize).min(height);
            for y in y0..y1 {
                let source = &self.pixels[y * width + x0..y * width + x1];
                let target = &mut bytes[y * pitch + x0 * 4..y * pitch + x1 * 4];
                for (target, pixel) in target.chunks_exact_mut(4).zip(source) {
                    target.copy_from_slice(&pixel.to_ne_bytes());
                }
            }
        }
        self.previous_damage = damage.to_vec();
        self.flip_to(back)
    }

    /// Queues the back framebuffer for the next vblank, or performs the
    /// initial mode set on the first rendered frame.
    fn flip_to(&mut self, back: usize) -> io::Result<()> {
        if !self.crtc_set {
            self.front = back;
            return self.show_front();
        }
        let Some(framebuffer) = self.framebuffers[back].as_ref() else {
            return Ok(());
        };
        match self.pacing.flip(&self.card, &self.output, framebuffer) {
            Ok(()) => {
                self.flip_pending = true;
                // Only this flip's completion reports the frame.
                self.shown = None;
                self.direct_pending = None;
                self.composed_stale = false;
                self.front = back;
                Ok(())
            }
            // Lost DRM master mid-switch: the frame is simply not shown.
            Err(error) if error.raw_os_error() == Some(13) => Ok(()),
            Err(error) => Err(error),
        }
    }

    /// Flips a GPU frame once its fence has signalled. Checking the fence
    /// never blocks; the main loop polls the fence descriptor.
    fn flip_rendered_frame(&mut self) -> io::Result<()> {
        let Some(fence) = self.render_fence.as_ref() else {
            return Ok(());
        };
        let mut fds = [crystal_sys::poll::PollFd::readable(fence.as_fd())];
        if crystal_sys::poll::wait(&mut fds, Some(Duration::ZERO))? == 0 {
            return Ok(());
        }
        self.render_fence = None;
        self.gpu_time = Some(self.submitted_at.elapsed());
        // Buffers the frame released (a large upload) go now, not at the
        // next frame, which an idle desktop may never draw.
        if let Some(gpu) = &self.gpu {
            gpu.device().release_completed();
        }
        if self.session_active && !self.blanked {
            self.flip_to(1 - self.front)?;
        }
        Ok(())
    }

    /// Gives up on the GPU for the rest of the session: the software
    /// renderer and dumb buffers take over, and everything is redrawn.
    fn fall_back_to_software(&mut self, error: &io::Error) -> io::Result<()> {
        eprintln!(
            "crystal-drm: Vulkan rendering failed ({error}); switching to software rendering"
        );
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.abandon();
        }
        if std::mem::take(&mut self.color.hdr_active) {
            let _ = self.card.set_hdr(&self.output, None);
            self.color.applied_gamma = None;
        }
        self.render_fence = None;
        self.flip_pending = false;
        for framebuffer in &mut self.framebuffers {
            if let Some(framebuffer) = framebuffer.take() {
                self.card.destroy_framebuffer(framebuffer);
            }
        }
        self.gpu = None;
        self.scanout.clear();
        self.clear_direct_fbs();
        self.framebuffers = dumb_framebuffers(&self.card, &self.output)?;
        self.pixels = vec![0; self.output.width as usize * self.output.height as usize];
        self.previous_damage.clear();
        self.front = 0;
        self.full_redraw = true;
        if self.session_active && !self.blanked && self.crtc_set {
            self.show_front()?;
        }
        Ok(())
    }
}

fn dumb_framebuffers(card: &Card, output: &Output) -> io::Result<[Option<Framebuffer>; 2]> {
    Ok([
        Some(card.create_framebuffer(output.width, output.height)?),
        Some(card.create_framebuffer(output.width, output.height)?),
    ])
}

/// The GPU renderer, its two scan-out framebuffers, and their dma-bufs.
type GpuOutput = (GpuPainter, [Option<Framebuffer>; 2], Vec<Dmabuf>);

/// Opens the card's GPU with Vulkan (tests, which run threaded and so
/// cannot use `GpuDevice::open_hardware`).
#[cfg(test)]
fn open_gpu(card: &Card, output: &Output) -> io::Result<GpuOutput> {
    open_gpu_with(
        card,
        GpuDevice::open(Some(card.device_number()?), false)?,
        output,
    )
}

/// Registers two scan-out images of `device` as framebuffers, trying
/// layouts in [`SCANOUT_MODIFIERS`] order.
fn open_gpu_with(card: &Card, device: GpuDevice, output: &Output) -> io::Result<GpuOutput> {
    let mut gpu = GpuPainter::new(device, output.width, output.height)?;
    let (framebuffers, dmabufs) = scanout_targets(card, &mut gpu, Format::Xrgb8888)?;
    gpu.clear_to_black()?;
    Ok((gpu, framebuffers, dmabufs))
}

/// Two scan-out targets of `format` in the first layout the display takes.
fn scanout_targets(
    card: &Card,
    gpu: &mut GpuPainter,
    format: Format,
) -> io::Result<([Option<Framebuffer>; 2], Vec<Dmabuf>)> {
    let supported = gpu.device().scanout_modifiers(format);
    let mut last_error = io::Error::new(
        io::ErrorKind::Unsupported,
        "no scan-out layout in common with the display",
    );
    for modifier in SCANOUT_MODIFIERS
        .into_iter()
        .filter(|modifier| supported.contains(modifier))
    {
        gpu.clear_targets();
        let mut framebuffers: Vec<Framebuffer> = Vec::new();
        let mut dmabufs = Vec::new();
        let attempt = (0..2).try_for_each(|_| {
            let dmabuf = gpu.add_scanout_target(format, modifier)?;
            framebuffers.push(card.import_framebuffer(&dmabuf.borrow())?);
            dmabufs.push(dmabuf);
            Ok::<(), io::Error>(())
        });
        match attempt {
            Ok(()) => {
                let mut framebuffers = framebuffers.into_iter().map(Some);
                return Ok((
                    [framebuffers.next().flatten(), framebuffers.next().flatten()],
                    dmabufs,
                ));
            }
            Err(error) => {
                for framebuffer in framebuffers {
                    card.destroy_framebuffer(framebuffer);
                }
                last_error = error;
            }
        }
    }
    gpu.clear_targets();
    Err(last_error)
}

impl Drop for DrmBackend {
    fn drop(&mut self) {
        if let Some(cursor) = self.cursor.take() {
            let _ = self.card.show_cursor(&self.output, None);
            self.card.destroy_cursor(cursor);
        }
        self.clear_direct_fbs();
        if self.session_active {
            if self.color.hdr_active {
                let _ = self.card.set_hdr(&self.output, None);
            }
            self.restore_gamma();
        }
        for framebuffer in &mut self.framebuffers {
            if let Some(framebuffer) = framebuffer.take() {
                self.card.destroy_framebuffer(framebuffer);
            }
        }
        if self.seamless_exit {
            // Keep the VT in graphics mode and skip restoring fbcon so the
            // handoff to the next compositor never flashes the text console.
            self.console.keep_graphics_on_drop();
        } else if self.session_active
            && let Some(saved) = self.saved_crtc.as_ref()
        {
            let _ = self.card.restore_crtc(saved);
        }
        // `console` drops after this, returning the VT to text mode unless
        // `keep_graphics_on_drop` was set.
    }
}

impl Backend for DrmBackend {
    fn size(&self) -> (u32, u32) {
        (self.output.width, self.output.height)
    }

    fn touch_available(&self) -> bool {
        matches!(&self.input, InputSource::Session(session) if session.has_touch())
    }

    fn resize(&mut self, _: u32, _: u32) -> io::Result<()> {
        // The mode is fixed for the session.
        Ok(())
    }

    /// With the GPU this reads the shown framebuffer back (blocking): for
    /// captures only, never per frame.
    fn framebuffer(&mut self) -> &mut [u32] {
        if let Some(gpu) = self.gpu.as_ref() {
            // Into the one buffer every capture reuses.
            let pixels = &mut self.pixels;
            let result = if let Some(buffer) = self.direct_front.as_ref() {
                gpu.device()
                    .import_dmabuf(&buffer.dmabuf.borrow())
                    .and_then(|image| gpu.device().read_pixels_into(&image, pixels))
            } else {
                gpu.read_target_into(self.front, pixels)
            };
            if let Err(error) = result {
                eprintln!("crystal-drm: framebuffer read-back failed: {error}");
            }
        }
        &mut self.pixels
    }

    fn painter(&mut self) -> Painter<'_> {
        let back = 1 - self.front;
        match self.gpu.as_mut() {
            Some(gpu) => {
                gpu.select_target(back);
                Painter::Gpu(gpu)
            }
            None => Painter::Software(Canvas::new(
                &mut self.pixels,
                self.output.width,
                self.output.height,
            )),
        }
    }

    fn renderer_failed(&mut self, error: io::Error) -> io::Result<()> {
        if self.gpu.is_some() {
            self.fall_back_to_software(&error)
        } else {
            Err(error)
        }
    }

    fn needs_full_redraw(&mut self) -> bool {
        std::mem::take(&mut self.full_redraw)
    }

    fn set_presentation(&mut self, presentation: Presentation) {
        if self.pacing.presentation != presentation {
            if self.pacing.presentation.tearing != presentation.tearing {
                self.pacing.async_refusals = 0;
            }
            self.pacing.presentation = presentation;
            self.pacing.wanted = refresh_for(
                presentation.refresh,
                &self.output.refresh_rates(),
                self.pacing.preferred,
            );
        }
        // A refresh change waits for a mode to change and no flip in flight.
        if !self.session_active || self.blanked || !self.crtc_set || self.frame_pending() {
            return;
        }
        let refresh = self.pacing.wanted;
        if refresh == self.output.refresh_mhz() || self.pacing.refused_rates.contains(&refresh) {
            return;
        }
        match self.card.set_refresh(&mut self.output, refresh) {
            Ok(()) => eprintln!(
                "crystal-drm: refresh {}.{:03} Hz",
                refresh / 1000,
                refresh % 1000
            ),
            // Lost DRM master mid-switch: tried again with a later frame.
            Err(error) if error.raw_os_error() == Some(13) => {}
            Err(error) => {
                eprintln!(
                    "crystal-drm: no seamless change to {}.{:03} Hz ({error})",
                    refresh / 1000,
                    refresh % 1000,
                );
                self.pacing.refused_rates.push(refresh);
            }
        }
    }

    fn refresh_mhz(&self) -> u32 {
        self.output.refresh_mhz()
    }

    fn scanout_formats(&self) -> &[(u32, u64)] {
        &self.pacing.formats
    }

    fn has_uploaded_surface(
        &self,
        client: u64,
        surface: u32,
        history: &crate::desktop::DamageHistory,
    ) -> bool {
        self.gpu
            .as_ref()
            .is_some_and(|gpu| gpu.has_uploaded((client, surface), history))
    }

    fn try_direct_scanout(&mut self, buffer: &Arc<ClientBuffer>, _: Duration) -> io::Result<bool> {
        // Legacy page flips keep the CRTC's pixel format (XRGB8888). The
        // kernel waits for the fences the dma-buf carries: the client's
        // implicit one, or its explicit one, attached below.
        if !self.session_active
            || self.blanked
            || !self.crtc_set
            || self.gpu.is_none()
            || self.color.hdr_active
            || buffer.dmabuf.format != Format::Xrgb8888
        {
            return Ok(false);
        }
        let key = Arc::as_ptr(buffer) as usize;
        let card = &self.card;
        let entry = self.direct_fbs.entry(key).or_insert_with(|| DirectFb {
            buffer: Arc::clone(buffer),
            fb: card.import_framebuffer(&buffer.dmabuf.borrow()).ok(),
        });
        let Some(fb) = entry.fb.as_ref() else {
            return Ok(false);
        };
        let fence = buffer.take_acquire_fence();
        let attached = fence.as_ref().is_none_or(|fence| {
            buffer.dmabuf.planes.first().is_some_and(|plane| {
                fence
                    .try_clone()
                    .and_then(|copy| crystal_sys::gpu::write_fence(plane.fd.as_fd(), copy))
                    .is_ok()
            })
        });
        if !attached {
            // The renderer waits for it.
            buffer.set_acquire_fence(fence);
            return Ok(false);
        }
        match self.pacing.flip(&self.card, &self.output, fb) {
            Ok(()) => {
                self.flip_pending = true;
                // Only this flip's completion reports the frame.
                self.shown = None;
                self.composed_stale = true;
                self.direct_pending = Some(Arc::clone(buffer));
                self.gpu_time = None;
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.invalidate_targets();
                }
                Ok(true)
            }
            // Lost DRM master mid-switch: the frame is simply not shown.
            Err(error) if error.raw_os_error() == Some(13) => Ok(true),
            // Modifier or layout rejected by the display: remember and compose.
            Err(_) => {
                // The renderer composes the buffer now and must still wait
                // for the client's GPU work.
                buffer.set_acquire_fence(fence);
                if let Some(fb) = entry.fb.take() {
                    self.card.destroy_framebuffer(fb);
                }
                Ok(false)
            }
        }
    }

    fn present(&mut self, damage: &[Rect], _: Duration) -> io::Result<()> {
        if let Some(gpu) = self.gpu.as_mut() {
            return match gpu.finish() {
                Ok(Some(fence)) if self.session_active && !self.blanked => {
                    let back = 1 - self.front;
                    if self.fenced_flips
                        && let Some(plane) = self.scanout.get(back).and_then(|b| b.planes.first())
                    {
                        // The flip waits for the GPU in the kernel.
                        match fence
                            .try_clone()
                            .and_then(|copy| crystal_sys::gpu::write_fence(plane.fd.as_fd(), copy))
                        {
                            Ok(()) => {
                                self.gpu_time = None;
                                return self.flip_to(back);
                            }
                            Err(error) => {
                                eprintln!(
                                    "crystal-drm: cannot fence scan-out buffers ({error}); \
                                     flipping after the GPU finishes"
                                );
                                self.fenced_flips = false;
                            }
                        }
                    }
                    // Shown once the GPU is done (`flip_rendered_frame`).
                    self.render_fence = Some(fence);
                    self.submitted_at = Instant::now();
                    Ok(())
                }
                Ok(_) if self.session_active && !self.blanked => self.flip_to(1 - self.front),
                Ok(_) => Ok(()),
                Err(error) => self.fall_back_to_software(&error),
            };
        }
        if !self.session_active || self.blanked {
            return Ok(());
        }
        self.scan_out(damage)
    }

    fn poll_event(&mut self) -> io::Result<Option<InputEvent>> {
        if self.events.is_empty() {
            self.handle_signals()?;
            if let Some(flip) = self.card.read_flip_events()? {
                self.shown = Some(crate::desktop::PresentedFrame {
                    time: flip.time,
                    sequence: u64::from(flip.sequence),
                    hardware: true,
                    vsync: !self.pacing.torn,
                });
                self.flip_pending = false;
                self.direct_front = self.direct_pending.take();
                self.prune_direct_fbs();
            }
            self.flip_rendered_frame()?;
            if self.color.hdr_switch_pending {
                self.switch_hdr()?;
            }
            if let InputSource::Evdev {
                watcher: Some(watcher),
                ..
            } = &mut self.input
                && watcher.changed()?
            {
                self.rescan_devices();
            }
            self.read_input();
            self.tick_motor();
            self.check_idle();
        }
        Ok(self.events.pop_front())
    }

    fn wait_fds(&self) -> Vec<BorrowedFd<'_>> {
        let mut fds = vec![self.card.as_fd(), self.signals.as_fd()];
        if let Some(fence) = &self.render_fence {
            fds.push(fence.as_fd());
        }
        // Inactive sessions leave input queued in the kernel (or suspended in
        // libinput) instead of waking for another session's typing.
        match &self.input {
            InputSource::Session(session) => {
                if self.session_active {
                    fds.push(session.as_fd());
                }
            }
            InputSource::Evdev { watcher, devices } => {
                if let Some(watcher) = watcher {
                    fds.push(watcher.as_fd());
                }
                if self.session_active {
                    fds.extend(devices.iter().map(|device| device.device.as_fd()));
                }
            }
        }
        fds
    }

    fn wake_timeout(&self) -> Option<Duration> {
        if !self.session_active {
            return None;
        }
        let idle = self.idle.timeout(Instant::now(), self.blanked);
        let motor = self
            .motor
            .deadline()
            .map(|at| at.saturating_duration_since(Instant::now()));
        idle.into_iter().chain(motor).min()
    }

    fn has_buffered_work(&self) -> bool {
        !self.events.is_empty()
    }

    fn frame_pending(&self) -> bool {
        self.flip_pending || self.render_fence.is_some()
    }

    fn take_shown_frame(&mut self) -> Option<crate::desktop::PresentedFrame> {
        self.shown.take()
    }

    fn output_active(&self) -> bool {
        self.session_active && !self.blanked
    }

    fn take_keymap(&mut self) -> Option<Keymap> {
        self.keymap.take()
    }

    fn configure_input(&mut self, settings: &crate::desktop::InputSettings) {
        let released = self.motor.configure(settings.motor);
        self.motor_output(released, Instant::now());
        let xkb_changed = settings.layout != self.input_settings.layout
            || settings.variant != self.input_settings.variant
            || settings.options != self.input_settings.options
            || settings.model != self.input_settings.model;
        if xkb_changed {
            // The new keymap's state starts with nothing latched.
            let released = self.motor.reset();
            self.motor_output(released, Instant::now());
            match keymap::compile(&keymap::KeymapSpec {
                layout: &settings.layout,
                variant: &settings.variant,
                options: &settings.options,
                model: &settings.model,
            }) {
                Ok(compiled) => {
                    self.modifiers = keymap::Modifiers::new(compiled.state, compiled.num_layouts);
                    match keymap_from_text(&compiled.text) {
                        Ok(keymap) => {
                            self.keymap = Some(keymap);
                            self.push_modifiers();
                        }
                        Err(error) => eprintln!("crystal-drm: cannot build the keymap: {error}"),
                    }
                }
                Err(error) => eprintln!("crystal-drm: cannot compile XKB keymap: {error}"),
            }
        }
        match &mut self.input {
            InputSource::Session(session) => session.configure(input_config(settings)),
            InputSource::Evdev { devices, .. } => {
                for device in devices {
                    device.configure(settings);
                }
            }
        }
        self.input_settings = settings.clone();
    }

    fn set_keyboard_group(&mut self, group: u32) {
        if self.modifiers.set_group(group) {
            self.push_modifiers();
        }
    }

    fn num_keyboard_layouts(&self) -> u32 {
        self.modifiers.num_layouts()
    }

    fn set_idle_blank(&mut self, timeout: Option<Duration>) {
        self.idle.set_blank(timeout, Instant::now());
    }

    fn set_idle_lock(&mut self, timeout: Option<Duration>) {
        self.idle.set_lock(timeout, Instant::now());
        if timeout.is_none() {
            self.idle_lock_due = false;
        }
    }

    fn take_idle_lock(&mut self) -> bool {
        std::mem::take(&mut self.idle_lock_due)
    }

    fn conceal(&mut self) {
        if !self.session_active || self.blanked {
            // The next frame performs the mode set (`flip_to`), so the
            // display never shows the frame from before.
            self.crtc_set = false;
            self.full_redraw = true;
        }
    }

    fn set_color(&mut self, color: &OutputColor) {
        if self.color.wanted == *color {
            return;
        }
        let encoding_changed = self.color.wanted.hdr_sdr_white != color.hdr_sdr_white
            || self.color.wanted.gains != color.gains;
        self.color.wanted = color.clone();
        if self.hdr_switch_wanted() {
            if let Err(error) = self.switch_hdr() {
                eprintln!("crystal-drm: HDR switch failed ({error})");
            }
        } else if self.color.hdr_active
            && encoding_changed
            && let Some(gpu) = self.gpu.as_mut()
        {
            // The scan-out images are encoded again from the HDR buffer.
            match gpu.set_hdr(self.color.encoding(), Format::Xrgb2101010) {
                Ok(()) => self.full_redraw = true,
                Err(error) => eprintln!("crystal-drm: HDR update failed ({error})"),
            }
        }
        self.apply_gamma();
    }

    fn filters_color(&self) -> bool {
        self.color.filters()
    }

    fn color_info(&self) -> OutputColorInfo {
        OutputColorInfo {
            edid: self.color.edid.clone(),
            hdr_capable: self.color.hdr_capable && self.gpu.is_some(),
            hdr_active: self.color.hdr_active,
            sdr_white_nits: self
                .color
                .wanted
                .hdr_sdr_white
                .unwrap_or(crystal_renderer::color::DEFAULT_SDR_WHITE_NITS),
            gamma: self.color.gamma_size > 0,
        }
    }

    fn monotonic(&self) -> Duration {
        self.started.elapsed()
    }

    fn client_buffer_formats(&self) -> Option<(u64, &[(u32, u64)])> {
        self.gpu.as_ref()?.client_buffer_formats()
    }

    fn cursor_plane(&self) -> Option<(u32, u32)> {
        self.cursor.as_ref().map(Cursor::size)
    }

    fn set_cursor_image(&mut self, pixels: &[u32], hotspot: (i32, i32)) -> io::Result<()> {
        let cursor = self
            .cursor
            .as_mut()
            .ok_or_else(|| io::Error::new(io::ErrorKind::Unsupported, "no cursor plane"))?;
        let (width, height) = cursor.size();
        let pitch = cursor.pitch() as usize;
        if pixels.len() != width as usize * height as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cursor image size",
            ));
        }
        let bytes = cursor.bytes_mut();
        for (row, line) in pixels.chunks_exact(width as usize).enumerate() {
            for (target, pixel) in bytes[row * pitch..row * pitch + width as usize * 4]
                .chunks_exact_mut(4)
                .zip(line)
            {
                target.copy_from_slice(&pixel.to_ne_bytes());
            }
        }
        self.cursor_hotspot = hotspot;
        self.cursor_visible = true;
        if self.session_active && !self.blanked && self.crtc_set {
            self.card.show_cursor(&self.output, self.cursor.as_ref())?;
        }
        Ok(())
    }

    fn move_cursor(&mut self, x: i32, y: i32) {
        self.cursor_position = (x - self.cursor_hotspot.0, y - self.cursor_hotspot.1);
        if self.session_active && !self.blanked && self.crtc_set {
            let (x, y) = self.cursor_position;
            let _ = self.card.move_cursor(&self.output, x, y);
        }
    }

    fn set_pointer_locked(&mut self, locked: bool) {
        self.pointer_locked = locked;
    }

    fn set_pointer_confinement(&mut self, region: Option<Arc<[Rect]>>) {
        if let Some(region) = region.as_deref() {
            // A pointer outside the region is brought in at once.
            let inside = crate::desktop::confine_point(region, self.pointer, self.pointer);
            if inside != self.pointer {
                self.warp_pointer(inside.0, inside.1);
            }
        }
        self.pointer_confinement = region;
    }

    fn set_pointer_position(&mut self, x: f64, y: f64) {
        let max_x = f64::from(self.output.width.saturating_sub(1));
        let max_y = f64::from(self.output.height.saturating_sub(1));
        self.pointer = (x.clamp(0.0, max_x), y.clamp(0.0, max_y));
    }

    fn warp_pointer(&mut self, x: f64, y: f64) {
        let max_x = f64::from(self.output.width.saturating_sub(1));
        let max_y = f64::from(self.output.height.saturating_sub(1));
        self.pointer = (x.clamp(0.0, max_x), y.clamp(0.0, max_y));
        self.events.push_back(InputEvent::PointerMotion {
            x: self.pointer.0,
            y: self.pointer.1,
        });
    }

    fn buffer_age(&self) -> u32 {
        2
    }

    fn gpu_time(&self) -> Option<Duration> {
        self.gpu_time
    }
}

fn vt_for_key(key: u16) -> Option<u16> {
    match key {
        KEY_F1..=KEY_F10 => Some(key - KEY_F1 + 1),
        KEY_F11 => Some(11),
        KEY_F12 => Some(12),
        _ => None,
    }
}

fn open_card(device: Option<&Path>) -> io::Result<(Card, Output)> {
    let candidates = match device {
        Some(path) => vec![path.to_path_buf()],
        None => (0..8)
            .map(|index| PathBuf::from(format!("/dev/dri/card{index}")))
            .filter(|path| path.exists())
            .collect(),
    };
    let mut last_error = io::Error::new(io::ErrorKind::NotFound, "no DRM card under /dev/dri");
    for path in candidates {
        let card = match Card::open(&path) {
            Ok(card) => card,
            Err(error) => {
                last_error = io::Error::new(error.kind(), format!("{}: {error}", path.display()));
                continue;
            }
        };
        match card.outputs() {
            Ok(outputs) if !outputs.is_empty() => {
                let output = outputs.into_iter().next().expect("checked non-empty");
                eprintln!(
                    "crystal-drm: {} {}x{}@{}Hz{}",
                    path.display(),
                    output.width,
                    output.height,
                    output.refresh_hz,
                    if output.internal {
                        " (built-in panel)"
                    } else {
                        ""
                    }
                );
                return Ok((card, output));
            }
            Ok(_) => {
                last_error = io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{}: no connected display", path.display()),
                );
            }
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

pub fn builtin_keymap() -> io::Result<Keymap> {
    keymap_for("us")
}

/// The XKB keymap for a layout name (`us`, `gb`, `de`, `us,ru`, ...).
pub fn keymap_for(layout: &str) -> io::Result<Keymap> {
    let text = keymap::keymap(layout)?;
    keymap_from_text(&text)
}

fn keymap_from_text(text: &str) -> io::Result<Keymap> {
    let mut file = crystal_sys::shm::memfd("crystal-keymap")?;
    file.write_all(text.as_bytes())?;
    Ok(Keymap {
        format: 1,
        size: text.len() as u32,
        fd: file.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_follows_the_content() {
        let rates = [48_000, 59_940, 60_000, 120_000, 144_000];
        let refresh = |policy| refresh_for(policy, &rates, 60_000);
        assert_eq!(refresh(RefreshPolicy::Preferred), 60_000);
        assert_eq!(refresh(RefreshPolicy::Highest), 144_000);
        assert_eq!(refresh(RefreshPolicy::MultipleOf(24_000)), 48_000);
        // 59.94 Hz would do too, but needs a change.
        assert_eq!(refresh(RefreshPolicy::MultipleOf(30_000)), 60_000);
        assert_eq!(refresh(RefreshPolicy::MultipleOf(60_000)), 120_000);
        // Nothing fits 25 fps.
        assert_eq!(refresh(RefreshPolicy::MultipleOf(25_000)), 60_000);
        assert_eq!(refresh_for(RefreshPolicy::Highest, &[], 60_000), 60_000);
    }

    /// Needs a card, not DRM master.
    #[test]
    fn pacing_probe_reads_the_primary_plane() {
        let Ok((card, output)) = open_card(None) else {
            eprintln!("skipping: no DRM output");
            return;
        };
        let pacing = Pacing::probe(&card, &output);
        eprintln!(
            "{} layouts, async flips {}, rates {:?}",
            pacing.formats.len(),
            pacing.async_flips,
            output.refresh_rates()
        );
        assert!(output.refresh_rates().contains(&pacing.preferred));
    }

    #[test]
    fn function_keys_map_to_virtual_terminals() {
        assert_eq!(vt_for_key(KEY_F1), Some(1));
        assert_eq!(vt_for_key(KEY_F10), Some(10));
        assert_eq!(vt_for_key(KEY_F12), Some(12));
        assert_eq!(vt_for_key(30), None);
    }

    /// Everything the Vulkan DRM path does short of the mode set: needs a
    /// card and GPU, not DRM master, so it also runs inside a desktop.
    #[test]
    fn vulkan_scanout_setup_and_frame_without_a_mode_set() {
        let Ok((card, output)) = open_card(None) else {
            eprintln!("skipping: no DRM output");
            return;
        };
        let (mut gpu, mut framebuffers, _) = match open_gpu(&card, &output) {
            Ok(opened) => opened,
            Err(error) => {
                eprintln!("skipping: {error}");
                return;
            }
        };
        assert_eq!(gpu.target_count(), 2);
        let layers = Vec::new();
        let glass = crystal_renderer::GlassCache::default();
        gpu.select_target(1);
        let full = Rect {
            x: 0,
            y: 0,
            width: output.width,
            height: output.height,
        };
        let damage = gpu.prepare(vec![full], &layers, &glass, &[]).unwrap();
        assert_eq!(damage, vec![full]);
        gpu.fill(full, 0xff20_4060);
        if let Some(fence) = gpu.finish().unwrap() {
            let mut fds = [crystal_sys::poll::PollFd::readable(fence.as_fd())];
            assert_eq!(
                crystal_sys::poll::wait(&mut fds, Some(Duration::from_secs(2))).unwrap(),
                1
            );
        }
        for framebuffer in framebuffers.iter_mut().filter_map(Option::take) {
            card.destroy_framebuffer(framebuffer);
        }
    }

    #[test]
    fn builtin_keymap_is_shareable() {
        let keymap = builtin_keymap().unwrap();
        assert_eq!(keymap.format, 1);
        assert!(keymap.size > 1000);
    }
}
