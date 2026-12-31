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

/// Leaves a fast mouse's reports in the kernel for a moment. Gaming mice
/// report up to 8000 times a second and each report would wake the session,
/// while the pointer changes at most once per refresh of the display.
#[derive(Default)]
struct MotionRest {
    last: Option<Instant>,
    until: Option<Instant>,
}

impl MotionRest {
    /// How long input stays unread: under a refresh even at 144 Hz.
    const REST: Duration = Duration::from_millis(6);
    /// Reports closer together than this come from a fast mouse. Ordinary
    /// ones (125 Hz) are never delayed.
    const FAST: Duration = Duration::from_millis(3);

    /// A read brought `reports` motion reports and nothing else.
    fn moved(&mut self, reports: usize, now: Instant) {
        let fast = reports > 1
            || self
                .last
                .is_some_and(|last| now.saturating_duration_since(last) < Self::FAST);
        self.last = Some(now);
        self.until = fast.then(|| now + Self::REST);
    }

    /// Anything else happened, or a game wants every report.
    fn stop(&mut self) {
        *self = Self::default();
    }

    /// Time until input is read again; `None` when it is read at once.
    fn remaining(&self, now: Instant) -> Option<Duration> {
        let left = self.until?.saturating_duration_since(now);
        (!left.is_zero()).then_some(left)
    }
}

/// One display: its connector and CRTC, its frames, and its own
/// renderer, pacing, colour, and cursor plane.
struct Head {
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
    /// Software shadow framebuffer (empty when Vulkan renders, when direct
    /// software rendering into cached scan-out buffers is active, or while
    /// blanked/inactive).
    pixels: Vec<u32>,
    /// Software rendering composes straight into the dumb scan-out buffers
    /// without a shadow copy (enabled when readback cost allows).
    direct_software: bool,
    /// The cursor plane image, when the device has one.
    cursor: Option<Cursor>,
    /// The plane's top-left corner (pointer minus hotspot) and hotspot.
    cursor_position: (i32, i32),
    cursor_hotspot: (i32, i32),
    cursor_visible: bool,
    /// Whether `set_crtc` has been called with a rendered framebuffer yet.
    /// Deferred until the first rendered frame so an uninitialized buffer is
    /// never scanned out on startup.
    crtc_set: bool,
    color: ColorState,
    /// Where it shows the desktop, in desktop units (logical times the
    /// primary's scale); the pointer is on it while inside.
    rect: Rect,
    /// The pointer is elsewhere, so its cursor plane is hidden.
    cursor_away: bool,
}

pub struct DrmBackend {
    /// The display the per-display methods address.
    head: Head,
    /// Every display by index, `None` at `current` (it is in `head`).
    parked: Vec<Option<Head>>,
    current: usize,
    /// The connector chosen as the main display, first while connected.
    main_display: Option<String>,
    /// Displays were connected or disconnected since the session asked.
    heads_changed: bool,
    /// The colour the session asked for last, for displays that connect
    /// later.
    color: OutputColor,
    /// Kernel uevents of the DRM subsystem: connector hotplug.
    hotplug: Option<crystal_sys::uevent::UeventSocket>,
    /// The Vulkan device every head's renderer shares, while in use.
    gpu_device: Option<GpuDevice>,

    card: Card,
    /// The kernel accepts fences on scan-out buffers (Linux 6.0+); without
    /// that, the flip waits for `render_fence` to be readable.
    fenced_flips: bool,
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
    motion_rest: MotionRest,
    /// A client confined the pointer to these output rectangles.
    pointer_confinement: Option<Arc<[Rect]>>,
    last_typing: Option<Instant>,
    /// The last media-key repeat passed on, to pace the kernel's 30 Hz.
    last_media_repeat: Option<Instant>,
    session_active: bool,
    blanked: bool,
    lid_closed: bool,
    tablet_mode: bool,
    seamless_exit: bool,
    /// Idle blank and idle lock, counted from the last input.
    idle: crate::idle::IdleTimer,
    /// The idle lock came due; taken by the compositor.
    idle_lock_due: bool,
    started: Instant,
    input_settings: crate::desktop::InputSettings,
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
    /// The CRTC's gamma LUT is cleared (hardware bypass for HDR).
    gamma_bypassed: bool,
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
            gamma_bypassed: false,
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
            gains: self.wanted.hdr_gains.map(|gain| gain as f32),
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
        let (card, outputs) = open_card(options.device.as_deref())?;
        // Runs before any other thread starts, so only the GPU's own Vulkan
        // driver is loaded.
        let gpu_device = match options.renderer {
            RendererChoice::Software => None,
            choice => match GpuDevice::open_hardware(Some(card.device_number()?)) {
                Ok(device) => Some(device),
                Err(error) => {
                    let wanted = if choice == RendererChoice::Vulkan {
                        " (requested)"
                    } else {
                        ""
                    };
                    eprintln!(
                        "crystal-drm: Vulkan unavailable{wanted}: {error}; using software rendering"
                    );
                    None
                }
            },
        };
        let mut heads = Vec::with_capacity(outputs.len());
        let mut gpu_device = gpu_device;
        for output in outputs {
            match open_head(&card, output, &mut gpu_device) {
                Ok(head) => heads.push(head),
                // The primary must come up; others may stay dark.
                Err(error) if heads.is_empty() => return Err(error),
                Err(error) => eprintln!("crystal-drm: display left dark: {error}"),
            }
        }
        let mut heads = heads.into_iter();
        let head = heads.next().expect("open_card found a display");
        let parked = std::iter::once(None).chain(heads.map(Some)).collect();
        let hotplug = crystal_sys::uevent::UeventSocket::open_subsystem("drm")
            .inspect_err(|error| eprintln!("crystal-drm: no display hotplug ({error})"))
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
            pointer: (
                f64::from(head.output.width) / 2.0,
                f64::from(head.output.height) / 2.0,
            ),
            head,
            parked,
            current: 0,
            main_display: None,
            heads_changed: false,
            color: OutputColor::default(),
            hotplug,
            gpu_device,
            pointer_locked: false,
            motion_rest: MotionRest::default(),
            pointer_confinement: None,
            card,
            fenced_flips: true,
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
            lid_closed: false,
            tablet_mode: false,
            seamless_exit: options.seamless_exit,
            idle: crate::idle::IdleTimer::new(options.idle_blank, Instant::now()),
            idle_lock_due: false,
            started: Instant::now(),
            input_settings,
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
        &self.head.output
    }

    fn head_count(&self) -> usize {
        self.parked.len()
    }

    /// Makes head `index` the one in `self.head`.
    fn select(&mut self, index: usize) {
        if index == self.current || index >= self.parked.len() {
            return;
        }
        let Some(next) = self.parked[index].take() else {
            return;
        };
        let previous = std::mem::replace(&mut self.head, next);
        self.parked[self.current] = Some(previous);
        self.current = index;
    }

    /// Runs `action` with each head selected in turn, then selects the
    /// one selected before.
    fn each_head<T>(&mut self, mut action: impl FnMut(&mut Self) -> T) -> Vec<T> {
        let selected = self.current;
        let results = (0..self.head_count())
            .map(|index| {
                self.select(index);
                action(self)
            })
            .collect();
        self.select(selected);
        results
    }

    /// Puts the heads in order: the main display, then built-in panels.
    fn order_heads(&mut self) {
        self.select(0);
        let before = self.primary_output().connector;
        let first = self.take_current_for_rescan();
        let mut heads: Vec<Head> = std::iter::once(first)
            .chain(self.parked.iter_mut().filter_map(Option::take))
            .collect();
        heads.sort_by_key(|head| display_order(&head.output, self.main_display.as_deref()));
        self.install_heads(heads);
        if self.primary_output().connector != before {
            self.heads_changed = true;
            if self.head.rect.width == 0 {
                // Not laid out yet: the pointer starts on the main display.
                self.pointer = (
                    f64::from(self.head.output.width) / 2.0,
                    f64::from(self.head.output.height) / 2.0,
                );
            }
        }
    }

    /// Takes `heads` (at least one), the primary first.
    fn install_heads(&mut self, heads: Vec<Head>) {
        let mut heads = heads.into_iter();
        self.head = heads.next().expect("the backend drives a display");
        self.parked = std::iter::once(None).chain(heads.map(Some)).collect();
        self.current = 0;
    }

    /// The primary head's output.
    fn primary_output(&self) -> &Output {
        if self.current == 0 {
            &self.head.output
        } else {
            &self.parked[0]
                .as_ref()
                .expect("only the current head is parked as None")
                .output
        }
    }

    /// Every head's area in desktop units; the primary's own size until the
    /// session lays them out.
    fn head_rects(&self) -> Vec<Rect> {
        let mut rects: Vec<Rect> = self
            .parked
            .iter()
            .enumerate()
            .map(|(index, head)| {
                if index == self.current {
                    self.head.rect
                } else {
                    head.as_ref().map_or(self.head.rect, |head| head.rect)
                }
            })
            .collect();
        rects.retain(|rect| rect.width > 0 && rect.height > 0);
        if rects.is_empty() {
            let output = self.primary_output();
            rects.push(Rect {
                x: 0,
                y: 0,
                width: output.width,
                height: output.height,
            });
        }
        rects
    }

    /// Keeps `point` on some display: where it is if a display shows it,
    /// else at the nearest edge of the display `from` is on.
    fn on_screen(&self, from: (f64, f64), point: (f64, f64)) -> (f64, f64) {
        crate::desktop::confine_point(&self.head_rects(), from, point)
    }

    /// Follows connector hotplug: opens new displays, closes those that
    /// went. Displays that stayed keep everything.
    fn rescan_outputs(&mut self) {
        let mut outputs = match self.card.outputs() {
            Ok(outputs) => outputs,
            Err(error) => {
                eprintln!("crystal-drm: display rescan failed: {error}");
                return;
            }
        };
        outputs.sort_by_key(|output| display_order(output, self.main_display.as_deref()));
        let connectors: Vec<u32> = outputs.iter().map(|output| output.connector).collect();
        let current: Vec<u32> = self.each_head(|backend| backend.head.output.connector);
        if connectors == current {
            return;
        }
        if outputs.is_empty() {
            // Every display unplugged (a dock pulled with the lid shut):
            // keep the last until one comes back.
            return;
        }
        // Close what went.
        self.select(0);
        let mut kept: Vec<Head> = Vec::new();
        let mut all: Vec<Head> = Vec::new();
        for index in 0..self.parked.len() {
            if index == self.current {
                continue;
            }
            if let Some(head) = self.parked[index].take() {
                all.push(head);
            }
        }
        all.insert(0, self.take_current_for_rescan());
        for mut head in all {
            if connectors.contains(&head.output.connector) {
                kept.push(head);
            } else {
                eprintln!("crystal-drm: display {} disconnected", head.output.name);
                close_head(&self.card, &mut head, self.session_active);
            }
        }
        // Open what came, in order.
        let mut heads = Vec::with_capacity(outputs.len());
        for output in outputs {
            if let Some(index) = kept
                .iter()
                .position(|head| head.output.connector == output.connector)
            {
                let mut head = kept.remove(index);
                if head.output.crtc != output.crtc {
                    // Its CRTC went to another display: set it up again.
                    head.output = output;
                    head.crtc_set = false;
                    head.full_redraw = true;
                }
                heads.push(head);
                continue;
            }
            eprintln!(
                "crystal-drm: display {} connected {}x{}@{}Hz",
                output.name, output.width, output.height, output.refresh_hz
            );
            match open_head(&self.card, output, &mut self.gpu_device) {
                Ok(head) => heads.push(head),
                Err(error) => eprintln!("crystal-drm: display left dark: {error}"),
            }
        }
        if heads.is_empty() {
            return;
        }
        self.install_heads(heads);
        self.heads_changed = true;
        // New displays (and a new main one) take the session's colour.
        let color = self.color.clone();
        self.set_color(&color);
    }

    /// Moves the current head out for a rescan, leaving an inert stand-in
    /// that `rescan_outputs` replaces before anything uses it.
    fn take_current_for_rescan(&mut self) -> Head {
        let stand_in = Head::inert(self.head.output.clone());
        std::mem::replace(&mut self.head, stand_in)
    }

    fn show_front(&mut self) -> io::Result<()> {
        let framebuffer = self.head.framebuffers[self.head.front].as_ref();
        self.card.set_crtc(&self.head.output, framebuffer)?;
        self.head.crtc_set = true;
        self.head.full_redraw |= std::mem::take(&mut self.head.composed_stale);
        // A mode set (or another VT) may have reset the gamma table.
        self.head.color.applied_gamma = None;
        self.head.color.gamma_bypassed = false;
        self.apply_gamma();
        self.head.direct_front = None;
        self.head.direct_pending = None;
        self.prune_direct_fbs();
        // A mode set (VT switch back, unblank) resets the cursor plane.
        self.apply_cursor();
        Ok(())
    }

    fn prune_direct_fbs(&mut self) {
        let card = &self.card;
        self.head.direct_fbs.retain(|_, entry| {
            let keep = Arc::strong_count(&entry.buffer) > 1;
            if !keep && let Some(fb) = entry.fb.take() {
                card.destroy_framebuffer(fb);
            }
            keep
        });
    }

    fn clear_direct_fbs(&mut self) {
        self.head.direct_front = None;
        self.head.direct_pending = None;
        for (_, mut entry) in self.head.direct_fbs.drain() {
            if let Some(fb) = entry.fb.take() {
                self.card.destroy_framebuffer(fb);
            }
        }
    }

    fn apply_cursor(&mut self) {
        if !self.head.cursor_visible || self.head.cursor_away {
            return;
        }
        let (x, y) = self.head.cursor_position;
        if let Err(error) = self
            .card
            .show_cursor(&self.head.output, self.head.cursor.as_ref())
            .and_then(|()| self.card.move_cursor(&self.head.output, x, y))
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
        self.each_head(|backend| {
            backend.head.flip_pending = false;
            if backend.head.render_fence.take().is_some() {
                // That frame is never shown; redraw everything on return.
                backend.head.full_redraw = true;
            }
            // Drop any shadow or capture readback buffer while inactive.
            backend.head.pixels = Vec::new();
            backend.head.previous_damage.clear();
            backend.head.full_redraw = true;
            // The next VT gets an SDR signal and the console's own gamma.
            if backend.head.color.hdr_active {
                let _ = backend.card.set_hdr(&backend.head.output, None);
            }
            backend.restore_gamma();
        });
        crystal_sys::process::trim_heap();
        self.session_active = false;
        // Devices are closed, not just left unread: what the next session
        // types never reaches this process.
        match &mut self.input {
            InputSource::Session(session) => session.suspend(),
            InputSource::Evdev { devices, .. } => devices.clear(),
        }
        let _ = self.card.set_master(false);
        self.console.acknowledge_release()
    }

    fn acquire_session(&mut self) -> io::Result<()> {
        self.console.acknowledge_acquire()?;
        self.card.set_master(true)?;
        self.session_active = true;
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
        // Displays may have come or gone while away.
        self.rescan_outputs();
        self.each_head(|backend| {
            backend.head.flip_pending = false;
            if backend.head.color.hdr_active
                && let Err(error) = backend.card.set_hdr(
                    &backend.head.output,
                    Some(&backend.head.color.hdr_metadata()),
                )
            {
                eprintln!("crystal-drm: HDR could not be restored ({error})");
            }
            if backend.head.crtc_set {
                backend.show_front()
            } else {
                Ok(())
            }
        })
        .into_iter()
        .collect()
    }

    /// Programs the gamma table and colour matrix: calibration, Night
    /// Light, and the colour filter in SDR. In HDR the renderer applies
    /// Night Light and the filter, and the table stays linear.
    fn apply_gamma(&mut self) {
        // Unblanking and VT switches show the front buffer again, which
        // programs the table then.
        if self.head.color.gamma_size == 0 || !self.session_active || self.blanked {
            return;
        }
        let filter = self.head.color.filter_in_use();
        let programmed = self.program_gamma(filter);
        if filter != ColorFilter::Off && !(programmed && self.program_matrix(filter)) {
            // The renderer filters instead.
            self.head.color.color_matrix = false;
            self.program_gamma(ColorFilter::Off);
        }
        if self.head.color.filter_in_use() == ColorFilter::Off {
            self.program_matrix(ColorFilter::Off);
        }
    }

    /// Programs the gamma table. `false`: the driver refused.
    fn program_gamma(&mut self, filter: ColorFilter) -> bool {
        if self.head.color.hdr_active {
            if self.head.color.gamma_bypassed {
                return true;
            }
            if self.card.clear_gamma(&self.head.output).is_ok() {
                self.head.color.gamma_bypassed = true;
                self.head.color.applied_gamma = None;
                self.head.color.applied_matrix = None;
                return true;
            }
        }
        let size = self.head.color.gamma_size as usize;
        let ramp = if self.head.color.hdr_active {
            GammaRamp::new(size, None, [1.0; 3])
        } else {
            GammaRamp::with_inversion(
                size,
                self.head.color.wanted.calibration.as_deref(),
                self.head.color.wanted.gains,
                filter.inverts(),
            )
        };
        if self.head.color.applied_gamma.as_ref() == Some(&ramp) {
            return true;
        }
        match self
            .card
            .set_gamma(&self.head.output, &ramp.red, &ramp.green, &ramp.blue)
        {
            Ok(()) => {
                self.head.color.gamma_bypassed = false;
                self.head.color.applied_gamma = Some(ramp);
                self.head.color.applied_matrix = None;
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
        if self.head.color.applied_matrix == wanted {
            return true;
        }
        match self.card.set_color_matrix(&self.head.output, matrix) {
            Ok(()) => {
                self.head.color.applied_matrix = wanted;
                true
            }
            Err(error) => {
                eprintln!("crystal-drm: colour matrix update failed ({error})");
                self.head.color.applied_matrix = None;
                false
            }
        }
    }

    fn restore_gamma(&mut self) {
        if let Some([red, green, blue]) = &self.head.color.saved_gamma
            && (self.head.color.applied_gamma.is_some() || self.head.color.gamma_bypassed)
        {
            let restored = self.card.set_gamma(&self.head.output, red, green, blue);
            if restored.is_ok() {
                self.head.color.applied_matrix = None;
            }
        }
        self.head.color.applied_gamma = None;
        self.head.color.gamma_bypassed = false;
        self.program_matrix(ColorFilter::Off);
    }

    /// The current head's share of [`Backend::set_color`].
    fn set_head_color(&mut self, color: &OutputColor) {
        // A display that became (or stopped being) the main one may need
        // HDR switched though the colour is the same.
        if self.head.color.wanted == *color && !self.hdr_switch_wanted() {
            return;
        }
        let encoding_changed = self.head.color.wanted.hdr_sdr_white != color.hdr_sdr_white
            || self.head.color.wanted.hdr_gains != color.hdr_gains;
        self.head.color.wanted = color.clone();
        if self.hdr_switch_wanted() {
            if let Err(error) = self.switch_hdr() {
                eprintln!("crystal-drm: HDR switch failed ({error})");
            }
        } else if self.head.color.hdr_active
            && encoding_changed
            && let Some(gpu) = self.head.gpu.as_mut()
        {
            // The scan-out images are encoded again from the HDR buffer.
            match gpu.set_hdr(self.head.color.encoding(), Format::Xrgb2101010) {
                Ok(()) => self.head.full_redraw = true,
                Err(error) => eprintln!("crystal-drm: HDR update failed ({error})"),
            }
        }
        self.apply_gamma();
    }

    /// HDR is wanted, possible, and not yet on (or the reverse).
    fn hdr_switch_wanted(&self) -> bool {
        let color = &self.head.color.wanted;
        let wanted = color.hdr_sdr_white.is_some()
            && color
                .hdr_displays
                .wants(self.current == 0, &self.head.output.name)
            && self.head.color.hdr_capable
            && self.head.gpu.is_some();
        wanted != self.head.color.hdr_active
    }

    /// Switches between SDR and HDR scan-out once no frame is in flight:
    /// new scan-out images in the other format, the connector's HDR
    /// properties, and a mode set. Falls back to SDR on any failure.
    fn switch_hdr(&mut self) -> io::Result<()> {
        if !self.hdr_switch_wanted() {
            self.head.color.hdr_switch_pending = false;
            return Ok(());
        }
        if !self.session_active || self.head.flip_pending || self.head.render_fence.is_some() {
            self.head.color.hdr_switch_pending = true;
            return Ok(());
        }
        self.head.color.hdr_switch_pending = false;
        let on = !self.head.color.hdr_active;
        let result = self.rebuild_scanout(on);
        if let Err(error) = result {
            eprintln!("crystal-drm: HDR unavailable ({error}); staying in SDR");
            self.head.color.hdr_capable = false;
            if on {
                let _ = self.card.set_hdr(&self.head.output, None);
                if let Err(error) = self.rebuild_scanout(false) {
                    return self.fall_back_to_software(&error);
                }
            }
        }
        Ok(())
    }

    fn rebuild_scanout(&mut self, hdr: bool) -> io::Result<()> {
        if self.head.gpu.is_none() {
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
        for framebuffer in &mut self.head.framebuffers {
            if let Some(framebuffer) = framebuffer.take() {
                self.card.destroy_framebuffer(framebuffer);
            }
        }
        self.head.scanout.clear();
        let gpu = self.head.gpu.as_mut().expect("checked above");
        let (framebuffers, scanout) = scanout_targets(&self.card, gpu, format)?;
        let encoding = if hdr {
            self.head.color.encoding()
        } else {
            None
        };
        gpu.set_hdr(encoding, format)?;
        gpu.clear_to_black()?;
        self.head.framebuffers = framebuffers;
        self.head.scanout = scanout;
        self.card.set_hdr(
            &self.head.output,
            hdr.then(|| self.head.color.hdr_metadata()).as_ref(),
        )?;
        self.head.color.hdr_active = hdr;
        self.head.front = 0;
        self.head.previous_damage.clear();
        self.head.full_redraw = true;
        if !self.blanked && self.head.crtc_set {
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

    /// A touch position (fractions of the screen) in desktop units: on the
    /// built-in panel, else on the primary.
    fn output_point(&self, x: f64, y: f64) -> (f64, f64) {
        let output = self.primary_output();
        let panel = std::iter::once(&self.head)
            .chain(self.parked.iter().flatten())
            .find(|head| head.output.internal);
        if let Some(panel) = panel
            && panel.output.connector != output.connector
            && panel.rect.width > 0
        {
            let rect = panel.rect;
            return (
                f64::from(rect.x) + x * f64::from(rect.width.saturating_sub(1)),
                f64::from(rect.y) + y * f64::from(rect.height.saturating_sub(1)),
            );
        }
        (
            x * f64::from(output.width.saturating_sub(1)),
            y * f64::from(output.height.saturating_sub(1)),
        )
    }

    fn read_input(&mut self) {
        let now = Instant::now();
        let mut keys = Vec::new();
        let mut frame = Frame::default();
        let mut motion_reports = 0;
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
                            motion_reports += 1;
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
                        // The touchscreen covers the built-in panel.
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
                        // The tablet covers it too.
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
                        SeatEvent::LidClosed(closed) => {
                            self.handle_lid_switch(closed, now);
                        }
                        SeatEvent::TabletMode(on) => {
                            self.tablet_mode = on;
                        }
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
            if motion_reports > 0
                && keys.is_empty()
                && frame.events.is_empty()
                && !self.pointer_locked
            {
                self.motion_rest.moved(motion_reports, now);
            } else {
                self.motion_rest.stop();
            }
        }
        if active && !self.lid_closed {
            self.idle.activity(now);
            if self.blanked {
                self.blanked = false;
                // After `conceal` the display stays off until the next
                // frame (the lock screen) sets it.
                self.each_head(|backend| {
                    if backend.head.crtc_set {
                        let _ = backend.show_front();
                    }
                });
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
        // Across the edge onto the next display, or along the outer edge.
        let mut next = self.on_screen(
            self.pointer,
            (self.pointer.0 + dx * speed, self.pointer.1 + dy * speed),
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
        let radius = (f64::from(self.primary_output().height) / 90.0).max(10.0);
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

    fn has_external_head(&self) -> bool {
        !self.head.output.internal
            || self
                .parked
                .iter()
                .flatten()
                .any(|head| !head.output.internal)
    }

    fn blank_all_heads(&mut self) {
        let blanked = self.each_head(|backend| {
            let off = backend.card.set_crtc(&backend.head.output, None).is_ok();
            if off {
                backend.head.flip_pending = false;
                backend.head.direct_front = None;
                backend.head.direct_pending = None;
                backend.prune_direct_fbs();
                backend.head.pixels = Vec::new();
                backend.head.previous_damage.clear();
                backend.head.full_redraw = true;
            }
            off
        });
        // The primary decides: the session counts the screen as off.
        self.blanked = blanked.first().copied().unwrap_or(false);
        if self.blanked {
            crystal_sys::process::trim_heap();
        }
    }

    fn handle_lid_switch(&mut self, closed: bool, now: Instant) {
        if self.lid_closed == closed {
            return;
        }
        self.lid_closed = closed;
        if !self.session_active {
            return;
        }
        if closed {
            if !self.has_external_head() && !self.blanked {
                self.blank_all_heads();
            }
        } else {
            self.idle.activity(now);
            if self.blanked {
                self.blanked = false;
                self.each_head(|backend| {
                    if backend.head.crtc_set {
                        let _ = backend.show_front();
                    }
                });
            }
        }
    }

    fn check_idle(&mut self) {
        if !self.session_active {
            return;
        }
        let due = self.idle.due(Instant::now(), self.blanked);
        self.idle_lock_due |= due.lock;
        if due.blank {
            self.blank_all_heads();
        }
    }

    /// Copies the damaged rows into the back buffer and queues a flip.
    fn scan_out(&mut self, damage: &[Rect]) -> io::Result<()> {
        let back = 1 - self.head.front;
        let width = self.head.output.width as usize;
        let height = self.head.output.height as usize;
        let Some(framebuffer) = self.head.framebuffers[back].as_mut() else {
            return Ok(());
        };
        // Rows of 32-bit pixels: a dumb buffer's pitch is whole pixels.
        let pitch = framebuffer.pitch() as usize / 4;
        let pixels = framebuffer.pixels_mut();
        for rect in stale_areas(&self.head.previous_damage, damage) {
            let x0 = (rect.x.max(0) as usize).min(width);
            let x1 = ((rect.x + rect.width as i32).max(0) as usize).min(width);
            let y0 = (rect.y.max(0) as usize).min(height);
            let y1 = ((rect.y + rect.height as i32).max(0) as usize).min(height);
            for y in y0..y1 {
                pixels[y * pitch + x0..y * pitch + x1]
                    .copy_from_slice(&self.head.pixels[y * width + x0..y * width + x1]);
            }
        }
        self.head.previous_damage = damage.to_vec();
        self.flip_to(back)
    }

    /// Queues the back framebuffer for the next vblank, or performs the
    /// initial mode set on the first rendered frame.
    fn flip_to(&mut self, back: usize) -> io::Result<()> {
        if !self.head.crtc_set {
            self.head.front = back;
            return self.show_front();
        }
        let Some(framebuffer) = self.head.framebuffers[back].as_ref() else {
            return Ok(());
        };
        match self
            .head
            .pacing
            .flip(&self.card, &self.head.output, framebuffer)
        {
            Ok(()) => {
                self.head.flip_pending = true;
                // Only this flip's completion reports the frame.
                self.head.shown = None;
                self.head.direct_pending = None;
                self.head.composed_stale = false;
                self.head.front = back;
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
        let Some(fence) = self.head.render_fence.as_ref() else {
            return Ok(());
        };
        let mut fds = [crystal_sys::poll::PollFd::readable(fence.as_fd())];
        if crystal_sys::poll::wait(&mut fds, Some(Duration::ZERO))? == 0 {
            return Ok(());
        }
        self.head.render_fence = None;
        self.head.gpu_time = Some(self.head.submitted_at.elapsed());
        // Buffers the frame released (a large upload) go now, not at the
        // next frame, which an idle desktop may never draw.
        if let Some(gpu) = &self.head.gpu {
            gpu.device().release_completed();
        }
        if self.session_active && !self.blanked {
            self.flip_to(1 - self.head.front)?;
        }
        Ok(())
    }

    /// Gives up on the GPU for the rest of the session: the software
    /// renderer and dumb buffers take over, and everything is redrawn.
    fn fall_back_to_software(&mut self, error: &io::Error) -> io::Result<()> {
        eprintln!(
            "crystal-drm: Vulkan rendering failed ({error}); switching to software rendering"
        );
        // Every head's renderer shares the device: all of them go.
        self.gpu_device = None;
        self.each_head(Self::head_to_software).into_iter().collect()
    }

    /// The current head's share of [`Self::fall_back_to_software`].
    fn head_to_software(&mut self) -> io::Result<()> {
        if self.head.gpu.is_none() {
            return Ok(());
        }
        if let Some(gpu) = self.head.gpu.as_mut() {
            gpu.abandon();
        }
        if std::mem::take(&mut self.head.color.hdr_active) {
            let _ = self.card.set_hdr(&self.head.output, None);
            self.head.color.applied_gamma = None;
            self.head.color.gamma_bypassed = false;
        }
        self.head.render_fence = None;
        self.head.flip_pending = false;
        for framebuffer in &mut self.head.framebuffers {
            if let Some(framebuffer) = framebuffer.take() {
                self.card.destroy_framebuffer(framebuffer);
            }
        }
        self.head.gpu = None;
        self.head.scanout.clear();
        self.clear_direct_fbs();
        self.head.framebuffers = dumb_framebuffers(&self.card, &self.head.output)?;
        self.head.direct_software = can_use_direct_software(
            &mut self.head.framebuffers,
            self.head.output.width,
            self.head.output.height,
        );
        self.head.pixels = if self.head.direct_software {
            Vec::new()
        } else {
            vec![0; self.head.output.width as usize * self.head.output.height as usize]
        };
        self.head.previous_damage.clear();
        self.head.front = 0;
        self.head.full_redraw = true;
        if self.session_active && !self.blanked && self.head.crtc_set {
            self.show_front()?;
        }
        Ok(())
    }
}

impl Head {
    /// A head that shows nothing and holds no buffers: a stand-in while
    /// the heads are rebuilt.
    fn inert(output: Output) -> Self {
        Self {
            output,
            saved_crtc: None,
            framebuffers: [None, None],
            scanout: Vec::new(),
            direct_fbs: HashMap::new(),
            direct_front: None,
            direct_pending: None,
            composed_stale: false,
            pacing: Pacing {
                presentation: Presentation::default(),
                async_flips: false,
                async_refusals: 0,
                preferred: 0,
                wanted: 0,
                refused_rates: Vec::new(),
                formats: Vec::new(),
                torn: false,
            },
            gpu: None,
            render_fence: None,
            submitted_at: Instant::now(),
            gpu_time: None,
            full_redraw: true,
            front: 0,
            previous_damage: Vec::new(),
            flip_pending: false,
            shown: None,
            pixels: Vec::new(),
            direct_software: false,
            cursor: None,
            cursor_position: (0, 0),
            cursor_hotspot: (0, 0),
            cursor_visible: false,
            crtc_set: false,
            color: ColorState {
                wanted: OutputColor::default(),
                gamma_size: 0,
                saved_gamma: None,
                applied_gamma: None,
                gamma_bypassed: false,
                color_matrix: false,
                applied_matrix: None,
                edid: None,
                hdr_capable: false,
                hdr_active: false,
                hdr_switch_pending: false,
            },
            rect: Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
            cursor_away: false,
        }
    }
}

/// What `head` can show and is showing.
fn head_color_info(head: &Head) -> OutputColorInfo {
    OutputColorInfo {
        edid: head.color.edid.clone(),
        hdr_capable: head.color.hdr_capable && head.gpu.is_some(),
        hdr_active: head.color.hdr_active,
        sdr_white_nits: head
            .color
            .wanted
            .hdr_sdr_white
            .unwrap_or(crystal_renderer::color::DEFAULT_SDR_WHITE_NITS),
        gamma: head.color.gamma_size > 0,
    }
}

/// Sets up `output`: its CRTC as found, colour, pacing, framebuffers (on
/// the GPU in `gpu_device` when there is one), and a cursor plane. A GPU
/// that fails here is given up for every later head too.
fn open_head(card: &Card, output: Output, gpu_device: &mut Option<GpuDevice>) -> io::Result<Head> {
    eprintln!(
        "crystal-drm: display {} {}x{}@{}Hz{}",
        output.name,
        output.width,
        output.height,
        output.refresh_hz,
        if output.internal {
            " (built-in panel)"
        } else {
            ""
        }
    );
    let saved_crtc = card.save_crtc(&output).ok();
    let color = ColorState::probe(card, &output);
    let pacing = Pacing::probe(card, &output);
    let gpu = match gpu_device.as_ref() {
        Some(device) => match open_gpu_with(card, device.clone(), &output) {
            Ok(opened) => {
                eprintln!(
                    "crystal-drm: composing {} with Vulkan on {}",
                    output.name,
                    device.name()
                );
                Some(opened)
            }
            Err(error) => {
                eprintln!(
                    "crystal-drm: Vulkan unavailable for {} ({error}); using software rendering",
                    output.name
                );
                None
            }
        },
        None => None,
    };
    let (gpu, mut framebuffers, scanout) = match gpu {
        Some((gpu, framebuffers, scanout)) => (Some(gpu), framebuffers, scanout),
        None => (None, dumb_framebuffers(card, &output)?, Vec::new()),
    };
    let direct_software = if gpu.is_none() {
        let direct = can_use_direct_software(&mut framebuffers, output.width, output.height);
        eprintln!(
            "crystal-drm: software rendering {} {}",
            output.name,
            if direct {
                "directly into scan-out buffers (no shadow copy)"
            } else {
                "via shadow framebuffer (slow scan-out readback)"
            }
        );
        direct
    } else {
        false
    };
    let cursor = card
        .create_cursor()
        .inspect_err(|error| {
            eprintln!("crystal-drm: no cursor plane ({error}); drawing the pointer");
        })
        .ok();
    Ok(Head {
        pixels: if gpu.is_some() || direct_software {
            Vec::new()
        } else {
            vec![0; output.width as usize * output.height as usize]
        },
        direct_software,
        gpu,
        render_fence: None,
        submitted_at: Instant::now(),
        gpu_time: None,
        full_redraw: false,
        saved_crtc,
        framebuffers,
        scanout,
        direct_fbs: HashMap::new(),
        direct_front: None,
        direct_pending: None,
        composed_stale: false,
        pacing,
        cursor,
        cursor_position: (0, 0),
        cursor_hotspot: (0, 0),
        cursor_visible: false,
        front: 0,
        previous_damage: Vec::new(),
        flip_pending: false,
        shown: None,
        crtc_set: false,
        color,
        rect: Rect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        },
        cursor_away: true,
        output,
    })
}

/// Lets go of a display that was unplugged: its cursor plane, frames,
/// and CRTC.
fn close_head(card: &Card, head: &mut Head, session_active: bool) {
    if let Some(cursor) = head.cursor.take() {
        if session_active {
            let _ = card.show_cursor(&head.output, None);
        }
        card.destroy_cursor(cursor);
    }
    head.direct_front = None;
    head.direct_pending = None;
    for (_, mut entry) in head.direct_fbs.drain() {
        if let Some(fb) = entry.fb.take() {
            card.destroy_framebuffer(fb);
        }
    }
    if session_active {
        if std::mem::take(&mut head.color.hdr_active) {
            let _ = card.set_hdr(&head.output, None);
        }
        let _ = card.set_crtc(&head.output, None);
    }
    for framebuffer in head.framebuffers.iter_mut().filter_map(Option::take) {
        card.destroy_framebuffer(framebuffer);
    }
    head.scanout.clear();
    head.render_fence = None;
    head.gpu = None;
}

fn dumb_framebuffers(card: &Card, output: &Output) -> io::Result<[Option<Framebuffer>; 2]> {
    Ok([
        Some(card.create_framebuffer(output.width, output.height)?),
        Some(card.create_framebuffer(output.width, output.height)?),
    ])
}

/// What the back buffer lacks: this frame's damage and the last one's. A
/// moving window damages nearly the same area twice, so overlaps are merged
/// and copied once, unless their bounding boxes would copy more in total.
fn stale_areas(previous: &[Rect], damage: &[Rect]) -> Vec<Rect> {
    let area = |rects: &[Rect]| -> u64 {
        rects
            .iter()
            .map(|rect| u64::from(rect.width) * u64::from(rect.height))
            .sum()
    };
    let both = [previous, damage].concat();
    let mut merged = crystal_renderer::DamageList::<{ usize::MAX }>::new();
    merged.extend(both.iter().copied());
    if area(merged.as_slice()) <= area(&both) {
        merged.into_vec()
    } else {
        both
    }
}

/// Probes whether software compositing can draw straight into the dumb
/// scan-out buffers without a shadow framebuffer. Requires tightly packed
/// rows (`pitch == width * 4`) and fast CPU readback (cached system RAM such
/// as `vkms`/`virtio-gpu`/`simpledrm`, not write-combined VRAM).
fn can_use_direct_software(
    framebuffers: &mut [Option<Framebuffer>; 2],
    width: u32,
    height: u32,
) -> bool {
    let Some(expected_pitch) = width.checked_mul(4) else {
        return false;
    };
    let expected_pixels = width as usize * height as usize;
    for fb in framebuffers.iter_mut() {
        let Some(fb) = fb.as_mut() else {
            return false;
        };
        if fb.pitch() != expected_pitch || fb.pixels_mut().len() < expected_pixels {
            return false;
        }
    }
    let Some(fb) = framebuffers[0].as_mut() else {
        return false;
    };
    let probe_len = expected_pixels.min(4096);
    if probe_len == 0 {
        return false;
    }
    // Compare reading 16 KiB from the dumb buffer against cached heap memory.
    let cached = vec![0x1234_5678u32; probe_len];
    let read_sum = |slice: &[u32]| {
        let mut acc = 0u32;
        for &word in slice {
            acc = acc.wrapping_add(std::hint::black_box(word));
        }
        std::hint::black_box(acc)
    };
    // Warm up page tables once before timing.
    let fb_slice = &fb.pixels_mut()[..probe_len];
    read_sum(&cached);
    read_sum(fb_slice);

    let t0 = Instant::now();
    for _ in 0..4 {
        read_sum(&cached);
    }
    let cached_ns = t0.elapsed().as_nanos().max(1);

    let t1 = Instant::now();
    for _ in 0..4 {
        read_sum(fb_slice);
    }
    let fb_ns = t1.elapsed().as_nanos();
    // Write-combined scan-out readback is typically 30×–500× slower than cached
    // RAM (>1 ms for 64 KiB); cached scan-out buffers stay under ~4× and <200 µs.
    fb_ns <= 200_000 && fb_ns <= cached_ns.saturating_mul(6)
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
        let session_active = self.session_active;
        let seamless_exit = self.seamless_exit;
        self.each_head(|backend| {
            if let Some(cursor) = backend.head.cursor.take() {
                let _ = backend.card.show_cursor(&backend.head.output, None);
                backend.card.destroy_cursor(cursor);
            }
            backend.clear_direct_fbs();
            if session_active {
                if backend.head.color.hdr_active {
                    let _ = backend.card.set_hdr(&backend.head.output, None);
                }
                backend.restore_gamma();
            }
            for framebuffer in &mut backend.head.framebuffers {
                if let Some(framebuffer) = framebuffer.take() {
                    backend.card.destroy_framebuffer(framebuffer);
                }
            }
            if seamless_exit {
                return;
            }
            if session_active {
                match backend.head.saved_crtc.as_ref() {
                    Some(saved) => {
                        let _ = backend.card.restore_crtc(saved);
                    }
                    // Lit only by Crystal: dark for the console.
                    None => {
                        let _ = backend.card.set_crtc(&backend.head.output, None);
                    }
                }
            }
        });
        if self.seamless_exit {
            // Keep the VT in graphics mode and skip restoring fbcon so the
            // handoff to the next compositor never flashes the text console.
            self.console.keep_graphics_on_drop();
        }
        // `console` drops after this, returning the VT to text mode unless
        // `keep_graphics_on_drop` was set.
    }
}

impl Backend for DrmBackend {
    fn size(&self) -> (u32, u32) {
        (self.head.output.width, self.head.output.height)
    }

    fn touch_available(&self) -> bool {
        matches!(&self.input, InputSource::Session(session) if session.has_touch())
    }

    fn tablet_mode(&self) -> bool {
        self.tablet_mode
    }

    fn resize(&mut self, _: u32, _: u32) -> io::Result<()> {
        // The mode is fixed for the session.
        Ok(())
    }

    /// With the GPU this reads the shown framebuffer back (blocking): for
    /// captures only, never per frame.
    fn framebuffer(&mut self) -> &mut [u32] {
        let len = self.head.output.width as usize * self.head.output.height as usize;
        if let Some(gpu) = self.head.gpu.as_ref() {
            // Into the one buffer every capture reuses.
            let pixels = &mut self.head.pixels;
            let result = if let Some(buffer) = self.head.direct_front.as_ref() {
                gpu.device()
                    .import_dmabuf_readable(&buffer.dmabuf.borrow())
                    .and_then(|image| gpu.device().read_pixels_into(&image, pixels))
            } else {
                gpu.read_target_into(self.head.front, pixels)
            };
            if let Err(error) = result {
                eprintln!("crystal-drm: framebuffer read-back failed: {error}");
            }
            return &mut self.head.pixels;
        }
        if self.head.direct_software
            && let Some(fb) = self.head.framebuffers[self.head.front].as_mut()
            && fb.pixels_mut().len() >= len
        {
            return &mut fb.pixels_mut()[..len];
        }
        if self.head.pixels.len() != len {
            self.head.pixels.resize(len, 0);
        }
        &mut self.head.pixels
    }

    fn painter(&mut self) -> Painter<'_> {
        let back = 1 - self.head.front;
        let (w, h) = (self.head.output.width, self.head.output.height);
        let len = w as usize * h as usize;
        match self.head.gpu.as_mut() {
            Some(gpu) => {
                gpu.select_target(back);
                Painter::Gpu(gpu)
            }
            None if self.head.direct_software => {
                let fb = self.head.framebuffers[back]
                    .as_mut()
                    .expect("direct software head owns two dumb buffers");
                Painter::Software(Canvas::new(&mut fb.pixels_mut()[..len], w, h))
            }
            None => {
                if self.head.pixels.len() != len {
                    self.head.pixels.resize(len, 0);
                }
                Painter::Software(Canvas::new(&mut self.head.pixels, w, h))
            }
        }
    }

    fn back_buffer_damage(&self) -> &[Rect] {
        if self.head.gpu.is_none() && self.head.direct_software {
            &self.head.previous_damage
        } else {
            &[]
        }
    }

    fn renderer_failed(&mut self, error: io::Error) -> io::Result<()> {
        if self.head.gpu.is_some() {
            self.fall_back_to_software(&error)
        } else {
            Err(error)
        }
    }

    fn needs_full_redraw(&mut self) -> bool {
        std::mem::take(&mut self.head.full_redraw)
    }

    fn set_presentation(&mut self, presentation: Presentation) {
        if self.head.pacing.presentation != presentation {
            if self.head.pacing.presentation.tearing != presentation.tearing {
                self.head.pacing.async_refusals = 0;
            }
            self.head.pacing.presentation = presentation;
            self.head.pacing.wanted = refresh_for(
                presentation.refresh,
                &self.head.output.refresh_rates(),
                self.head.pacing.preferred,
            );
        }
        // A refresh change waits for a mode to change and no flip in flight.
        if !self.session_active || self.blanked || !self.head.crtc_set || self.frame_pending() {
            return;
        }
        let refresh = self.head.pacing.wanted;
        if refresh == self.head.output.refresh_mhz()
            || self.head.pacing.refused_rates.contains(&refresh)
        {
            return;
        }
        match self.card.set_refresh(&mut self.head.output, refresh) {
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
                self.head.pacing.refused_rates.push(refresh);
            }
        }
    }

    fn refresh_mhz(&self) -> u32 {
        self.head.output.refresh_mhz()
    }

    fn scanout_formats(&self) -> &[(u32, u64)] {
        &self.head.pacing.formats
    }

    fn has_uploaded_surface(
        &self,
        client: u64,
        surface: u32,
        history: &crate::desktop::DamageHistory,
    ) -> bool {
        self.head
            .gpu
            .as_ref()
            .is_some_and(|gpu| gpu.has_uploaded((client, surface), history))
    }

    fn can_patch_surface(
        &self,
        client: u64,
        surface: u32,
        pixels: &crate::inner::PatchedPixels,
    ) -> bool {
        self.head
            .gpu
            .as_ref()
            .is_some_and(|gpu| gpu.can_patch((client, surface), pixels))
    }

    fn read_uploaded_surface(&mut self, client: u64, surface: u32) -> Option<Vec<u32>> {
        let primary = if self.current == 0 {
            &self.head
        } else {
            self.parked[0].as_ref()?
        };
        primary.gpu.as_ref()?.read_surface((client, surface))
    }

    fn trim_uploads(&mut self, now: Instant) -> Option<Instant> {
        // Every painter shares the device, so any of them trims its buffers.
        let heads = std::iter::once(&mut self.head).chain(self.parked.iter_mut().flatten());
        heads.filter_map(|head| head.gpu.as_mut()?.trim(now)).min()
    }

    fn try_direct_scanout(&mut self, buffer: &Arc<ClientBuffer>, _: Duration) -> io::Result<bool> {
        // Legacy page flips keep the CRTC's pixel format (XRGB8888). The
        // kernel waits for the fences the dma-buf carries: the client's
        // implicit one, or its explicit one, attached below.
        if !self.session_active
            || self.blanked
            || !self.head.crtc_set
            || self.head.gpu.is_none()
            || self.head.color.hdr_active
            || buffer.dmabuf.format != Format::Xrgb8888
        {
            return Ok(false);
        }
        let key = Arc::as_ptr(buffer) as usize;
        let card = &self.card;
        let entry = self.head.direct_fbs.entry(key).or_insert_with(|| DirectFb {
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
        match self.head.pacing.flip(&self.card, &self.head.output, fb) {
            Ok(()) => {
                self.head.flip_pending = true;
                // Only this flip's completion reports the frame.
                self.head.shown = None;
                self.head.composed_stale = true;
                self.head.direct_pending = Some(Arc::clone(buffer));
                self.head.gpu_time = None;
                if let Some(gpu) = self.head.gpu.as_mut() {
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
        if let Some(gpu) = self.head.gpu.as_mut() {
            return match gpu.finish() {
                Ok(Some(fence)) if self.session_active && !self.blanked => {
                    let back = 1 - self.head.front;
                    if self.fenced_flips
                        && let Some(plane) =
                            self.head.scanout.get(back).and_then(|b| b.planes.first())
                    {
                        // The flip waits for the GPU in the kernel.
                        match fence
                            .try_clone()
                            .and_then(|copy| crystal_sys::gpu::write_fence(plane.fd.as_fd(), copy))
                        {
                            Ok(()) => {
                                self.head.gpu_time = None;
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
                    self.head.render_fence = Some(fence);
                    self.head.submitted_at = Instant::now();
                    Ok(())
                }
                Ok(_) if self.session_active && !self.blanked => self.flip_to(1 - self.head.front),
                Ok(_) => Ok(()),
                Err(error) => self.fall_back_to_software(&error),
            };
        }
        if !self.session_active || self.blanked {
            return Ok(());
        }
        if self.head.direct_software {
            let back = 1 - self.head.front;
            self.head.previous_damage = damage.to_vec();
            return self.flip_to(back);
        }
        self.scan_out(damage)
    }

    fn poll_event(&mut self) -> io::Result<Option<InputEvent>> {
        if self.events.is_empty() {
            self.handle_signals()?;
            let flips = self.card.read_flip_events()?;
            let hotplug = match self.hotplug.as_mut() {
                Some(socket) => {
                    let mut changed = false;
                    while socket.read()?.is_some() {
                        changed = true;
                    }
                    changed
                }
                None => false,
            };
            let results = self.each_head(|backend| {
                // A kernel too old to name the CRTC completes the one flip
                // in flight.
                if let Some(flip) = flips.iter().find(|flip| {
                    flip.crtc == backend.head.output.crtc
                        || (flip.crtc == 0 && backend.head.flip_pending)
                }) {
                    backend.head.shown = Some(crate::desktop::PresentedFrame {
                        time: flip.time,
                        sequence: u64::from(flip.sequence),
                        hardware: true,
                        vsync: !backend.head.pacing.torn,
                    });
                    backend.head.flip_pending = false;
                    backend.head.direct_front = backend.head.direct_pending.take();
                    backend.prune_direct_fbs();
                }
                backend.flip_rendered_frame()?;
                if backend.head.color.hdr_switch_pending {
                    backend.switch_hdr()?;
                }
                Ok::<(), io::Error>(())
            });
            results.into_iter().collect::<io::Result<()>>()?;
            if hotplug && self.session_active {
                self.rescan_outputs();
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
        fds.extend(
            std::iter::once(&self.head)
                .chain(self.parked.iter().flatten())
                .filter_map(|head| head.render_fence.as_ref())
                .map(|fence| fence.as_fd()),
        );
        if let Some(hotplug) = &self.hotplug {
            fds.push(hotplug.as_fd());
        }
        // Inactive sessions leave input queued in the kernel (or suspended in
        // libinput) instead of waking for another session's typing.
        match &self.input {
            InputSource::Session(session) => {
                if self.session_active && self.motion_rest.remaining(Instant::now()).is_none() {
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
        let rest = self.motion_rest.remaining(Instant::now());
        idle.into_iter().chain(motor).chain(rest).min()
    }

    fn has_buffered_work(&self) -> bool {
        !self.events.is_empty()
    }

    fn frame_pending(&self) -> bool {
        self.head.flip_pending || self.head.render_fence.is_some()
    }

    fn take_shown_frame(&mut self) -> Option<crate::desktop::PresentedFrame> {
        self.head.shown.take()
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
            self.each_head(|backend| {
                backend.head.crtc_set = false;
                backend.head.full_redraw = true;
            });
        }
    }

    fn set_color(&mut self, color: &OutputColor) {
        self.color = color.clone();
        self.each_head(|backend| backend.set_head_color(color));
    }

    fn filters_color(&self) -> bool {
        self.head.color.filters()
    }

    fn heads(&self) -> Vec<crate::outputs::HeadInfo> {
        std::iter::once((self.current, &self.head))
            .chain(
                self.parked
                    .iter()
                    .enumerate()
                    .filter_map(|(index, head)| head.as_ref().map(|head| (index, head))),
            )
            .collect::<std::collections::BTreeMap<_, _>>()
            .into_values()
            .map(|head| crate::outputs::HeadInfo {
                name: head.output.name.clone(),
                description: head
                    .color
                    .edid
                    .as_ref()
                    .and_then(|edid| edid.name.clone())
                    .unwrap_or_default(),
                size: (head.output.width, head.output.height),
                mm: (head.output.mm_width, head.output.mm_height),
                refresh_mhz: head.output.refresh_mhz(),
                internal: head.output.internal,
            })
            .collect()
    }

    fn set_main_display(&mut self, name: Option<&str>) {
        if self.main_display.as_deref() != name {
            self.main_display = name.map(str::to_owned);
            self.order_heads();
        }
    }

    fn primary_name(&self) -> &str {
        &self.primary_output().name
    }

    fn select_head(&mut self, head: usize) {
        self.select(head);
    }

    fn take_heads_changed(&mut self) -> bool {
        std::mem::take(&mut self.heads_changed)
    }

    fn set_head_rects(&mut self, rects: &[Rect]) {
        let mut rects = rects.iter().copied();
        let pointer = self.pointer;
        let moved = self.each_head(|backend| {
            let next = rects.next()?;
            let last = std::mem::replace(&mut backend.head.rect, next);
            crate::outputs::follow_rect(last, next, pointer)
        });
        // The pointer stays where it is on its display.
        if let Some((x, y)) = moved.into_iter().flatten().next()
            && (x, y) != pointer
        {
            self.warp_pointer(x, y);
        }
        // A display that went may have held the pointer.
        let inside = self.on_screen(self.pointer, self.pointer);
        if inside != self.pointer {
            self.warp_pointer(inside.0, inside.1);
        }
    }

    fn color_info(&self) -> OutputColorInfo {
        head_color_info(&self.head)
    }

    fn head_color_info(&self, index: usize) -> OutputColorInfo {
        let head = if index == self.current {
            Some(&self.head)
        } else {
            self.parked.get(index).and_then(Option::as_ref)
        };
        head.map_or_else(OutputColorInfo::default, head_color_info)
    }

    fn monotonic(&self) -> Duration {
        self.started.elapsed()
    }

    fn client_buffer_formats(&self) -> Option<(u64, &[(u32, u64)])> {
        self.head.gpu.as_ref()?.client_buffer_formats()
    }

    fn syncobj_device(&self) -> Option<crystal_sys::drm::SyncobjDevice> {
        self.card.syncobj_device().ok()
    }

    fn cursor_plane(&self) -> Option<(u32, u32)> {
        self.head.cursor.as_ref().map(Cursor::size)
    }

    fn set_cursor_image(&mut self, pixels: &[u32], hotspot: (i32, i32)) -> io::Result<()> {
        let cursor = self
            .head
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
        self.head.cursor_hotspot = hotspot;
        self.head.cursor_visible = true;
        if self.session_active && !self.blanked && self.head.crtc_set && !self.head.cursor_away {
            self.card
                .show_cursor(&self.head.output, self.head.cursor.as_ref())?;
        }
        Ok(())
    }

    fn move_cursor(&mut self, x: i32, y: i32) {
        self.head.cursor_position = (
            x - self.head.cursor_hotspot.0,
            y - self.head.cursor_hotspot.1,
        );
        // The pointer is on this display only inside it; elsewhere the
        // display it is on shows it.
        let away = x < 0
            || y < 0
            || x >= self.head.output.width as i32
            || y >= self.head.output.height as i32;
        let shown = self.session_active && !self.blanked && self.head.crtc_set;
        if away != self.head.cursor_away {
            self.head.cursor_away = away;
            if shown && away {
                let _ = self.card.show_cursor(&self.head.output, None);
            } else if shown {
                self.apply_cursor();
            }
            return;
        }
        if shown && !away {
            let (x, y) = self.head.cursor_position;
            let _ = self.card.move_cursor(&self.head.output, x, y);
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
        self.pointer = self.on_screen(self.pointer, (x, y));
    }

    fn warp_pointer(&mut self, x: f64, y: f64) {
        self.pointer = self.on_screen(self.pointer, (x, y));
        self.events.push_back(InputEvent::PointerMotion {
            x: self.pointer.0,
            y: self.pointer.1,
        });
    }

    fn buffer_age(&self) -> u32 {
        2
    }

    fn gpu_time(&self) -> Option<Duration> {
        self.head.gpu_time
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

/// Sorts displays: the one chosen as main, built-in panels, then by
/// connector.
fn display_order(output: &Output, main: Option<&str>) -> (bool, bool, u32) {
    (
        main != Some(output.name.as_str()),
        !output.internal,
        output.connector,
    )
}

/// The first card with a connected display, and every display on it,
/// built-in panels first.
fn open_card(device: Option<&Path>) -> io::Result<(Card, Vec<Output>)> {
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
                eprintln!(
                    "crystal-drm: {} with {} display{}",
                    path.display(),
                    outputs.len(),
                    if outputs.len() == 1 { "" } else { "s" }
                );
                return Ok((card, outputs));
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
    fn overlapping_damage_is_copied_once() {
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        // A dragged window: nearly the same area twice.
        assert_eq!(
            stale_areas(&[rect(10, 10, 100, 80)], &[rect(14, 10, 100, 80)]),
            [rect(10, 10, 104, 80)]
        );
        // A crossing row and column: their bounding box would copy more.
        let cross = [rect(0, 50, 100, 1), rect(50, 0, 1, 100)];
        assert_eq!(stale_areas(&cross[..1], &cross[1..]), cross);
    }

    #[test]
    fn only_a_fast_mouse_is_left_unread() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        // 125 Hz: every report is read as it comes.
        let mut rest = MotionRest::default();
        for report in 0..10 {
            rest.moved(1, at(report * 8));
            assert_eq!(rest.remaining(at(report * 8)), None);
        }
        // 1000 Hz: the second report starts a rest, and the batch waiting
        // after it the next one.
        let mut rest = MotionRest::default();
        rest.moved(1, at(0));
        assert_eq!(rest.remaining(at(0)), None);
        rest.moved(1, at(1));
        assert_eq!(rest.remaining(at(1)), Some(MotionRest::REST));
        assert_eq!(rest.remaining(at(7)), None);
        rest.moved(6, at(7));
        assert_eq!(rest.remaining(at(8)), Some(Duration::from_millis(5)));
        // It stopped: nothing is left waiting, and a click ends a rest.
        assert_eq!(rest.remaining(at(60)), None);
        rest.moved(6, at(61));
        rest.stop();
        assert_eq!(rest.remaining(at(61)), None);
    }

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
        let Ok((card, mut outputs)) = open_card(None) else {
            eprintln!("skipping: no DRM output");
            return;
        };
        let output = outputs.remove(0);
        let pacing = Pacing::probe(&card, &output);
        eprintln!(
            "{} layouts, async flips {}, rates {:?}",
            pacing.formats.len(),
            pacing.async_flips,
            output.refresh_rates()
        );
        assert!(output.refresh_rates().contains(&pacing.preferred));
    }

    /// Everything the Vulkan DRM path does short of the mode set: needs a
    /// card and GPU, not DRM master, so it also runs inside a desktop.
    #[test]
    fn vulkan_scanout_setup_and_frame_without_a_mode_set() {
        let Ok((card, mut outputs)) = open_card(None) else {
            eprintln!("skipping: no DRM output");
            return;
        };
        let output = outputs.remove(0);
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
}
