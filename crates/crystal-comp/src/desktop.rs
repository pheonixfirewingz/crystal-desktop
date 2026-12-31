use crate::inner::PatchedPixels;
use crate::lock::LockView;
use crate::paint::{Mask, Painter, hash};
use crate::phone::{self, SwitcherScene};
use crate::sync::Locked;
use crate::view::{Magnifier, ScreenView};
use crate::wm::OsdKind;
use crystal_renderer::color::ColorFilter;
use crystal_renderer::icon::CursorShape;
use crystal_renderer::{
    BlurCache, Canvas, CornerRadii, DecorationControl, DecorationLayout, GlassCache,
    GlassElevation, GlassKind, GlassRegion, InnerStroke, Rect, Side, SoftwareFont, Theme,
    ThemeWire, Tokens, WindowState, icon,
};
use crystal_sys::fd::{BorrowedFd, OwnedFd};
pub use crystal_sys::input::ScrollSource;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The last few commits' damage on one surface, so the compositor repaints
/// only what changed. Each commit keeps one bounding box in buffer pixels.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DamageHistory {
    /// Commits counted on this surface; 0 means no history.
    pub commit: u64,
    recent: Arc<[(u64, Rect)]>,
}

impl DamageHistory {
    /// Bounded: a reader that falls further behind repaints the whole surface.
    const DEPTH: usize = 8;

    /// The history after one more commit that damaged `rect`.
    pub fn after(&self, rect: Rect) -> Self {
        let commit = self.commit + 1;
        let skip = self.recent.len().saturating_sub(Self::DEPTH - 1);
        let recent = self.recent[skip..]
            .iter()
            .copied()
            .chain(std::iter::once((commit, rect)))
            .collect();
        Self { commit, recent }
    }

    /// Damage committed after `older`, in buffer pixels, or `None` when the
    /// history no longer covers it (the caller repaints everything).
    pub fn since(&self, older: &Self) -> Option<Rect> {
        if older.commit == 0 || self.commit < older.commit {
            return None;
        }
        let missing = self.commit - older.commit;
        let entries = self
            .recent
            .iter()
            .filter(|(commit, _)| *commit > older.commit)
            .map(|(_, rect)| *rect);
        if entries.clone().count() as u64 != missing {
            return None;
        }
        entries.reduce(union_rect).or(Some(Rect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        }))
    }
}

fn union_rect(a: Rect, b: Rect) -> Rect {
    if a.width == 0 || a.height == 0 {
        return b;
    }
    if b.width == 0 || b.height == 0 {
        return a;
    }
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    let right = (a.x + a.width as i32).max(b.x + b.width as i32);
    let bottom = (a.y + a.height as i32).max(b.y + b.height as i32);
    Rect {
        x,
        y,
        width: (right - x) as u32,
        height: (bottom - y) as u32,
    }
}

/// Downsamples an opaque/ARGB wallpaper buffer into a coarse luminance grid
/// (`width`, `height`, `u8` cells in `0..=255`, at most `64 × 64` = 4 KiB)
/// so desktop icons can sample their own pixel area without keeping a second
/// full-size wallpaper buffer.
fn wallpaper_luma_grid(pixels: &[u32], width: u32, height: u32) -> Option<(u32, u32, Arc<[u8]>)> {
    if width == 0 || height == 0 || pixels.len() != width as usize * height as usize {
        return None;
    }
    let cols = (width / 16).clamp(1, 64);
    let rows = (height / 16).clamp(1, 64);
    let mut cells = Vec::with_capacity(cols as usize * rows as usize);
    let stride = width as usize;
    for cy in 0..rows {
        let y0 = (u64::from(cy) * u64::from(height) / u64::from(rows)) as usize;
        let y1 = ((u64::from(cy + 1) * u64::from(height) / u64::from(rows)) as usize).max(y0 + 1);
        for cx in 0..cols {
            let x0 = (u64::from(cx) * u64::from(width) / u64::from(cols)) as usize;
            let x1 =
                ((u64::from(cx + 1) * u64::from(width) / u64::from(cols)) as usize).max(x0 + 1);
            let mut sum = 0.0f64;
            let mut count = 0u64;
            for y in y0..y1 {
                let row = y * stride;
                for &pixel in &pixels[row + x0..row + x1] {
                    sum += f64::from(crystal_renderer::rgb_luma([
                        ((pixel >> 16) & 255) as u8,
                        ((pixel >> 8) & 255) as u8,
                        (pixel & 255) as u8,
                    ]));
                    count += 1;
                }
            }
            let mean = if count == 0 { 0.0 } else { sum / count as f64 };
            cells.push((mean * 255.0).round().clamp(0.0, 255.0) as u8);
        }
    }
    Some((cols, rows, Arc::from(cells)))
}

#[derive(Clone)]
pub struct SurfaceLayer {
    pub client_id: u64,
    pub surface_id: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub pixels: Arc<[u32]>,
    /// What `pixels` held, as changes to earlier pixels, while the window
    /// scrolls; `pixels` is empty then. Only the GPU renderer can draw it.
    pub patched: Option<Arc<PatchedPixels>>,
    pub kind: LayerKind,
    pub argb: bool,
    pub decoration: Option<DecorationMetadata>,
    pub glass_regions: Arc<[GlassRegion]>,
    pub history: DamageHistory,
    /// The client's GPU buffer, when it shared one instead of `pixels`
    /// (which is then empty). Only the GPU renderer can draw it.
    pub dmabuf: Option<Arc<ClientBuffer>>,
    /// Where the visible window starts in `dmabuf` (its window geometry:
    /// client-drawn shadows outside it are not shown), in the turned
    /// buffer's coordinates.
    pub source_offset: (u32, u32),
    /// How `dmabuf` is turned to show it (always normal for SHM, which is
    /// turned on commit).
    pub buffer_transform: BufferTransform,
    /// Native buffer pixel dimensions when they differ from the physical
    /// destination `(width, height)` (for example a 1× client on a HiDPI
    /// output, or a fractional-scale rounding difference).
    pub buffer_size: Option<(u32, u32)>,
    /// Bilinearly scale the buffer to `(width, height)` when its dimensions
    /// differ from the physical layer rectangle (scale mismatch rather than
    /// interactive resize).
    pub scale_buffer: bool,
    /// The content's colour description (`wp_color_management_v1`);
    /// `None` is plain sRGB.
    pub color: Option<SurfaceColor>,
    /// `wp_alpha_modifier_v1`: the content's opacity, `u32::MAX` opaque.
    /// Crystal's own frame (title bar, border, shadow) is not affected.
    pub alpha_multiplier: u32,
    pub hints: PresentationHints,
}

/// What a surface shows (`wp_content_type_v1`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ContentType {
    #[default]
    None,
    Photo,
    Video,
    Game,
}

/// How a surface asks to be presented.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PresentationHints {
    pub content: ContentType,
    /// New frames may replace the shown one in the middle of a refresh
    /// (`wp_tearing_control_v1`).
    pub tearing: bool,
}

/// The refresh rate the shown content wants.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RefreshPolicy {
    /// The display's preferred mode.
    #[default]
    Preferred,
    /// A fullscreen game.
    Highest,
    /// A fullscreen video at this frame rate, in mHz: the lowest refresh
    /// that shows every frame equally long.
    MultipleOf(u32),
}

/// How the next frames are presented ([`Backend::set_presentation`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Presentation {
    /// Frames may tear.
    pub tearing: bool,
    pub refresh: RefreshPolicy,
}

/// Moves the pointer from `from` toward `to` without leaving `region`:
/// `to` when a rectangle holds it, else the point nearest to `to` in the
/// rectangle that holds `from` (the nearest rectangle, when none does).
pub fn confine_point(region: &[Rect], from: (f64, f64), to: (f64, f64)) -> (f64, f64) {
    let inside = |rect: &Rect, (x, y): (f64, f64)| {
        x >= f64::from(rect.x)
            && y >= f64::from(rect.y)
            && x < f64::from(rect.x) + f64::from(rect.width)
            && y < f64::from(rect.y) + f64::from(rect.height)
    };
    // The point of `rect` nearest to `point` (its last pixel at most).
    let clamp = |rect: &Rect, (x, y): (f64, f64)| {
        let right = f64::from(rect.x) + f64::from(rect.width.max(1)) - 1.0;
        let bottom = f64::from(rect.y) + f64::from(rect.height.max(1)) - 1.0;
        (
            x.clamp(f64::from(rect.x), right),
            y.clamp(f64::from(rect.y), bottom),
        )
    };
    if region.is_empty() || region.iter().any(|rect| inside(rect, to)) {
        return to;
    }
    let distance = |(ax, ay): (f64, f64), (bx, by): (f64, f64)| (ax - bx).hypot(ay - by);
    let home = region.iter().find(|rect| inside(rect, from)).or_else(|| {
        region
            .iter()
            .min_by(|a, b| distance(clamp(a, to), to).total_cmp(&distance(clamp(b, to), to)))
    });
    home.map_or(to, |rect| clamp(rect, to))
}

#[cfg(test)]
#[test]
fn a_confined_pointer_slides_along_its_region() {
    let rect = |x, y, width, height| Rect {
        x,
        y,
        width,
        height,
    };
    let region = [rect(0, 0, 10, 10), rect(10, 4, 10, 2)];
    // Inside: free movement, also into the joined rectangle.
    assert_eq!(confine_point(&region, (5.0, 5.0), (12.0, 5.0)), (12.0, 5.0));
    // Out of a side: the nearest point of the rectangle it was in.
    assert_eq!(confine_point(&region, (5.0, 5.0), (5.0, 30.0)), (5.0, 9.0));
    assert_eq!(
        confine_point(&region, (12.0, 5.0), (15.0, 0.0)),
        (15.0, 4.0)
    );
    // From outside every rectangle: the nearest one.
    assert_eq!(
        confine_point(&region, (50.0, 5.0), (40.0, 5.0)),
        (19.0, 5.0)
    );
    assert_eq!(confine_point(&[], (1.0, 1.0), (2.0, 2.0)), (2.0, 2.0));
}

/// When a frame reached the screen (`wp_presentation_feedback.presented`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PresentedFrame {
    /// `CLOCK_MONOTONIC`.
    pub time: Duration,
    /// The display's vblank count, 0 when unknown.
    pub sequence: u64,
    /// Stamped by the display hardware as scan-out began, not sampled in
    /// software.
    pub hardware: bool,
    /// It waited for vblank (did not tear).
    pub vsync: bool,
}

impl PresentedFrame {
    /// A frame stamped now, in software: a backend without flip events.
    pub fn now() -> Self {
        Self {
            time: crystal_sys::time::monotonic(),
            sequence: 0,
            hardware: false,
            vsync: false,
        }
    }

    /// The `wp_presentation_feedback.kind` flags.
    pub fn flags(&self) -> u32 {
        const VSYNC: u32 = 0x1;
        const HW_CLOCK: u32 = 0x2;
        const HW_COMPLETION: u32 = 0x4;
        let hardware = if self.hardware {
            HW_CLOCK | HW_COMPLETION
        } else {
            0
        };
        hardware | if self.vsync { VSYNC } else { 0 }
    }
}

/// Measures a fullscreen video's frame rate from the frames it commits, so
/// that takes no timer.
#[derive(Debug, Default)]
struct VideoRate {
    surface: (u64, u32),
    /// The last frame's buffer (its address: only compared).
    frame: usize,
    started: Option<Instant>,
    last: Option<Instant>,
    frames: u32,
    rate: Option<u32>,
}

impl VideoRate {
    /// Frames one measurement spans (2 s at 24 fps).
    const FRAMES: u32 = 48;
    /// A longer gap is a pause or a stall.
    const GAP: Duration = Duration::from_millis(250);
    /// Rates video comes in, in mHz. 1000/1001 variants count as these.
    const RATES: [u32; 6] = [24_000, 25_000, 30_000, 48_000, 50_000, 60_000];

    fn update(&mut self, surface: (u64, u32), frame: usize, now: Instant) {
        if self.surface != surface {
            *self = Self {
                surface,
                ..Self::default()
            };
        }
        if std::mem::replace(&mut self.frame, frame) == frame {
            return;
        }
        let stalled = self
            .last
            .replace(now)
            .is_none_or(|last| now.saturating_duration_since(last) > Self::GAP);
        let Some(started) = self.started.filter(|_| !stalled) else {
            self.started = Some(now);
            self.frames = 0;
            return;
        };
        self.frames += 1;
        if self.frames == Self::FRAMES {
            let elapsed = now.saturating_duration_since(started).as_secs_f64();
            let measured = f64::from(self.frames) * 1000.0 / elapsed.max(1e-6);
            self.rate = Self::RATES
                .into_iter()
                .find(|&rate| (measured / f64::from(rate) - 1.0).abs() < 0.02);
            self.started = Some(now);
            self.frames = 0;
        }
    }
}

/// The colour an output should show (Refract › Displays).
#[derive(Clone, Debug, PartialEq)]
pub struct OutputColor {
    /// Night Light's sRGB linear-light channel gains (`[1, 1, 1]`: off).
    pub gains: [f64; 3],
    /// Night Light's Bradford LMS chromatic-adaptation gains for HDR
    /// BT.2020 output (`[1, 1, 1]`: off).
    pub hdr_gains: [f64; 3],
    /// Calibration curves from the display's ICC profile.
    pub calibration: Option<Arc<crystal_renderer::color::Vcgt>>,
    /// Send an HDR signal (when the display and renderer can), with SDR
    /// white at this luminance in cd/m², to the displays `hdr_displays`
    /// names.
    pub hdr_sdr_white: Option<u32>,
    pub hdr_displays: HdrDisplays,
    /// The screen-wide colour filter, for a display that can apply it
    /// itself ([`Backend::filters_color`]).
    pub filter: ColorFilter,
}

impl Default for OutputColor {
    fn default() -> Self {
        Self {
            gains: [1.0; 3],
            hdr_gains: [1.0; 3],
            calibration: None,
            hdr_sdr_white: None,
            hdr_displays: HdrDisplays::default(),
            filter: ColorFilter::Off,
        }
    }
}

/// The displays to send HDR to: each one's own choice by connector, and
/// the main one's when it has none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HdrDisplays {
    pub main: bool,
    pub own: Vec<(String, bool)>,
}

impl HdrDisplays {
    /// Whether display `connector`, the main one when `main`, wants HDR.
    pub fn wants(&self, main: bool, connector: &str) -> bool {
        self.own
            .iter()
            .find(|(name, _)| name == connector)
            .map_or(main && self.main, |&(_, on)| on)
    }
}

/// What an output can show and is showing, for `wp_color_management_v1`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutputColorInfo {
    /// The display's own description (name, primaries, HDR metadata).
    pub edid: Option<crystal_renderer::color::EdidInfo>,
    /// The display, connector, and renderer can all carry HDR.
    pub hdr_capable: bool,
    /// The signal is HDR (BT.2100 PQ) right now.
    pub hdr_active: bool,
    /// SDR white while HDR is active, cd/m².
    pub sdr_white_nits: u32,
    /// The CRTC has a gamma table (Night Light and calibration work).
    pub gamma: bool,
}

/// Transfer functions a colour-managed surface may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Transfer {
    Srgb,
    /// SMPTE ST 2084 (absolute luminance up to 10000 cd/m²).
    Pq,
    /// Linear light, 1.0 at SDR white.
    Linear,
    /// Windows scRGB extended linear: 1.0 at 80 cd/m², 125.0 at 10000 cd/m².
    WindowsScrgb,
    Gamma22,
    /// BT.1886 (a 2.4 power on an ideal display).
    Bt1886,
    /// Rec. ITU-R BT.2100 Hybrid Log-Gamma (1000 cd/m² nominal display).
    Hlg,
    /// Pure power curve with exponent `eexp / 10000.0` (1.0..=10.0), mirrored
    /// for negative values.
    Power(u32),
}

/// Primaries a colour-managed surface may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorPrimaries {
    Srgb,
    Bt2020,
    DisplayP3,
    DciP3,
    AdobeRgb,
}

/// A surface's colour description from `wp_color_management_v1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SurfaceColor {
    pub transfer: Transfer,
    pub primaries: ColorPrimaries,
    /// The brightest the content gets (its mastering or target maximum),
    /// cd/m²; HDR content above the display's peak is compressed into it.
    pub max_nits: u32,
    /// Reference white luminance from `set_luminances`, cd/m² (0 when
    /// unspecified, in which case the output's SDR white applies).
    pub reference_nits: u32,
}

impl SurfaceColor {
    /// The description matches what an undescribed surface means.
    pub fn is_srgb(&self) -> bool {
        let extended =
            self.max_nits > 0 && (self.reference_nits == 0 || self.max_nits > self.reference_nits);
        matches!(self.transfer, Transfer::Srgb | Transfer::Gamma22)
            && self.primaries == ColorPrimaries::Srgb
            && !extended
    }
}

impl SurfaceLayer {
    /// Every pixel of the content replaces what is under it: an XRGB
    /// buffer drawn at full opacity.
    pub fn opaque_content(&self) -> bool {
        !self.argb
            && self.alpha_multiplier == u32::MAX
            && !self
                .decoration
                .as_ref()
                .is_some_and(|d| d.jelly.is_active())
    }

    /// Identifies the shown buffer, to tell one frame from the next.
    fn frame(&self) -> usize {
        match &self.dmabuf {
            Some(buffer) => Arc::as_ptr(buffer) as usize,
            None => Arc::as_ptr(&self.pixels) as *const u32 as usize,
        }
    }

    /// The alpha multiplier as an 8-bit opacity, rounded to nearest.
    pub fn opacity_u8(&self) -> u8 {
        ((u64::from(self.alpha_multiplier) * 255 + u64::from(u32::MAX) / 2) / u64::from(u32::MAX))
            as u8
    }

    /// Pixel dimensions of the attached buffer (`pixels` or `dmabuf`).
    pub fn buffer_dimensions(&self) -> (u32, u32) {
        self.buffer_size
            .or_else(|| self.decoration.as_ref().and_then(|d| d.buffer_size))
            .unwrap_or((self.width, self.height))
    }
}

/// How a surface's buffer is turned to show it upright
/// (`wl_surface.set_buffer_transform`, a `wl_output.transform`). SHM
/// buffers are read the right way round on commit; a dma-buf keeps its
/// transform and the GPU renderer samples it turned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct BufferTransform(u8);

impl BufferTransform {
    pub const NORMAL: Self = Self(0);

    /// The `wl_output.transform` value `value` (0–7; validated by the
    /// caller).
    pub fn new(value: u32) -> Self {
        Self((value & 7) as u8)
    }

    pub fn is_normal(self) -> bool {
        self.0 == 0
    }

    /// Turned by 90 or 270 degrees: the surface's width is the buffer's
    /// height.
    pub fn swaps_axes(self) -> bool {
        self.0 & 1 == 1
    }

    /// The buffer size `(width, height)` as the surface shows it.
    pub fn shown_size(self, (width, height): (u32, u32)) -> (u32, u32) {
        if self.swaps_axes() {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// `rect` in the untransformed buffer `(width, height)` as the turned
    /// buffer shows it (`wl_surface.damage_buffer` names untransformed
    /// pixels).
    pub fn buffer_rect_to_surface(self, rect: Rect, (width, height): (u32, u32)) -> Rect {
        if self.is_normal() {
            return rect;
        }
        let (shown_w, shown_h) = self.shown_size((width, height));
        let (w, h) = (i64::from(shown_w), i64::from(shown_h));
        // The surface pixel a buffer pixel shows at (the inverse of the
        // mapping SHM buffers are read with).
        let to_surface = |bx: i64, by: i64| match self.0 {
            1 => (w - 1 - by, bx),
            2 => (w - 1 - bx, h - 1 - by),
            3 => (by, h - 1 - bx),
            4 => (w - 1 - bx, by),
            5 => (by, bx),
            6 => (bx, h - 1 - by),
            7 => (w - 1 - by, h - 1 - bx),
            _ => (bx, by),
        };
        let (x0, y0) = (i64::from(rect.x), i64::from(rect.y));
        let (x1, y1) = (
            x0 + i64::from(rect.width) - 1,
            y0 + i64::from(rect.height) - 1,
        );
        let (ax, ay) = to_surface(x0, y0);
        let (bx, by) = to_surface(x1, y1);
        let clamp = |value: i64| value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        Rect {
            x: clamp(ax.min(bx)),
            y: clamp(ay.min(by)),
            width: (ax.abs_diff(bx) + 1).min(u64::from(u32::MAX)) as u32,
            height: (ay.abs_diff(by) + 1).min(u64::from(u32::MAX)) as u32,
        }
    }

    /// The untransformed buffer pixel surface pixel `(x, y)` shows, for a
    /// surface `shown` big: the mapping SHM buffers are read with.
    #[cfg(test)]
    pub(crate) fn buffer_pixel(self, (x, y): (u32, u32), (w, h): (u32, u32)) -> (u32, u32) {
        match self.0 {
            1 => (y, w - 1 - x),
            2 => (w - 1 - x, h - 1 - y),
            3 => (h - 1 - y, x),
            4 => (w - 1 - x, y),
            5 => (y, x),
            6 => (x, h - 1 - y),
            7 => (h - 1 - y, w - 1 - x),
            _ => (x, y),
        }
    }

    /// Where a surface pixel comes from in the buffer, as three steps:
    /// swap the axes, then mirror x, then mirror y (both across the
    /// buffer). A y-inverted buffer (its first row the bottom one) mirrors
    /// y once more. Returned as the texture shader's flag bits: 64 mirror
    /// y, 128 mirror x, 256 swap.
    pub fn sampling_flags(self, y_inverted: bool) -> u32 {
        // (mirror x, mirror y) after the swap, per wl_output.transform.
        let (mirror_x, mirror_y) = match self.0 {
            1 | 6 => (false, true),
            2 | 7 => (true, true),
            3 | 4 => (true, false),
            _ => (false, false),
        };
        u32::from(mirror_y != y_inverted) * 64
            + u32::from(mirror_x) * 128
            + u32::from(self.swaps_axes()) * 256
    }
}

/// A dma-buf a client attached to a surface (`zwp_linux_dmabuf_v1`).
/// Shared by pointer: the GPU renderer keys its imports on the `Arc`.
#[derive(Debug)]
pub struct ClientBuffer {
    pub dmabuf: crystal_sys::gpu::Dmabuf,
    /// `zwp_linux_buffer_params_v1.flags.y_invert`: the first row is the
    /// bottom one. Drawn flipped; never scanned out. (The interlaced and
    /// bottom-first flags change nothing: the frame is shown whole.)
    pub y_inverted: bool,
    /// Optional explicit-sync acquire fence (`wp_linux_drm_syncobj_surface_v1`)
    /// exported as a `sync_file` on commit for the GPU renderer to wait on.
    acquire_fence: std::sync::Mutex<Option<crystal_sys::fd::OwnedFd>>,
}

impl ClientBuffer {
    pub fn new(dmabuf: crystal_sys::gpu::Dmabuf) -> Self {
        Self {
            dmabuf,
            y_inverted: false,
            acquire_fence: std::sync::Mutex::new(None),
        }
    }

    /// A buffer whose first row is the bottom one.
    #[must_use]
    pub fn y_inverted(mut self, inverted: bool) -> Self {
        self.y_inverted = inverted;
        self
    }

    pub fn set_acquire_fence(&self, fence: Option<crystal_sys::fd::OwnedFd>) {
        *self.acquire_fence.locked() = fence;
    }

    pub fn take_acquire_fence(&self) -> Option<crystal_sys::fd::OwnedFd> {
        self.acquire_fence.locked().take()
    }
}

/// Buffers compare by identity: each client buffer is one object.
impl PartialEq for ClientBuffer {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}
impl Eq for ClientBuffer {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DecorationMetadata {
    pub title: String,
    pub app_id: String,
    pub focused: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub tiled: bool,
    pub hovered_control: Option<DecorationControl>,
    pub buffer_size: Option<(u32, u32)>,
    /// No title bar, border, shadow, or radius (phone layout).
    pub flat: bool,
    /// The buffer is scaled to the layer's rectangle (the phone app
    /// following a home bar swipe) and drawn as a rounded card.
    pub scaled: bool,
    /// The client draws its own title bar and borders
    /// (`zxdg_decoration_manager_v1` client-side mode, or no decoration
    /// object, as GTK uses).
    pub client_decorated: bool,
    /// The window's own icon (`xdg_toplevel_icon_v1`), 16×16 premultiplied
    /// ARGB; the app's glyph is drawn without one.
    pub icon: Option<Arc<[u32]>>,
    /// Instantaneous elastic deformation in physical pixels when desktop jelly
    /// windows are enabled.
    pub jelly: crate::jelly::JellyWarp,
}

impl DecorationMetadata {
    /// Whether the server draws a title bar and frame.
    pub const fn has_chrome(&self) -> bool {
        !self.fullscreen && !self.flat && !self.client_decorated
    }

    /// A client-decorated floating window: Crystal draws only its shadow
    /// (the client's own shadow lies outside its window geometry, which
    /// is cropped).
    pub const fn has_bare_shadow(&self) -> bool {
        self.client_decorated && !self.fullscreen && !self.flat && !self.maximized && !self.tiled
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayerKind {
    Wallpaper,
    Desktop,
    Application,
    Subsurface,
    Popup,
    Panel,
    Notification,
    Overlay,
}

pub struct DesktopState {
    pointer_x: f64,
    pointer_y: f64,
    debug_overlay: bool,
    damage_overlay: bool,
    /// Print each frame's damage and phase timings to stderr.
    frame_stats: bool,
    /// Time the last `set_layers` spent diffing layers, for `frame_stats`.
    layers_time: Duration,
    /// Skip drawing under layers that fully cover part of the damage.
    cover_culling: bool,
    /// The backend shows the pointer on a cursor plane (decided on the
    /// first frame); frames then never contain the cursor.
    hardware_cursor: Option<bool>,
    /// The pointer moved since the cursor plane was last positioned.
    cursor_moved: bool,
    /// The pointer image (a resize arrow over a window border).
    cursor_shape: CursorShape,
    /// The focused client's own pointer image, shown instead of
    /// `cursor_shape` (`wl_pointer.set_cursor` with a surface).
    client_cursor: Option<ClientCursor>,
    /// `cursor_shape` changed since the cursor plane image was drawn.
    cursor_shape_changed: bool,
    /// The user's pointer size, relative to the normal one.
    pointer_scale: f32,
    magnifier: Magnifier,
    /// The colour filter the composed frame goes through.
    filter: ColorFilter,
    /// What the last frame showed of the scene.
    shown_view: ScreenView,
    /// The composed frame while the software renderer shows it through a
    /// view; empty otherwise.
    scene: Vec<u32>,
    /// Frames that composed something (not only moved the view).
    scene_frames: u64,
    /// Pixels composed by the last frame.
    last_damaged_pixels: u64,
    blur_enabled: bool,
    blur_radius: u32,
    blur_cache: BlurCache,
    glass_cache: GlassCache,
    glass_cache_dirty: bool,
    frames: u64,
    layers: Vec<SurfaceLayer>,
    debug: DebugSnapshot,
    font: Option<SoftwareFont>,
    last_frame_at: Instant,
    frame_time: Duration,
    deterministic_metrics: bool,
    pending_damage: Vec<Rect>,
    output_size: (u32, u32),
    /// Output scale in 1/120ths (`120` = 1.0×, `150` = 1.25×, `180` = 1.5×, `240` = 2.0×).
    output_scale_120: u32,
    accent: Option<u32>,
    overall_luma: f32,
    previous_side: Option<Side>,
    tokens: Tokens,
    surface_lumas: HashMap<(u64, u32), f32>,
    /// The blurred wallpaper's brightness under each such surface, and the
    /// wallpaper build and area it was measured for: averaging it again for
    /// every window that draws would cost more than showing the frame.
    measured_lumas: HashMap<(u64, u32), (u64, Rect, f32)>,
    surface_sides: HashMap<(u64, u32), Side>,
    surface_tokens: HashMap<(u64, u32), Tokens>,
    surface_wires: HashMap<(u64, u32), ThemeWire>,
    /// Coarse wallpaper luminance grid (`width`, `height`, `u8` cells 0..=255)
    /// rebuilt only when the wallpaper layer itself changes.
    wallpaper_luma: Option<(u32, u32, Arc<[u8]>)>,
    /// Active built-in wallpaper preset, when not showing a custom picture.
    wallpaper_preset: Option<crystal_config::WallpaperPreset>,
    snap_preview: Option<Rect>,
    snap_popup: Option<crate::wm::SnapLayoutPopup>,
    osd_pill: Option<(OsdKind, String)>,
    /// The label lists `render` refills each frame, kept for their
    /// allocations.
    labels: Labels,
    /// The pill text's measured width in physical pixels.
    osd_text_width: u32,
    /// Dims everything below the shell's popovers (notification centre).
    scrim: bool,
    power_saver: bool,
    video_rate: VideoRate,
    /// The phone home bar pill at the bottom edge.
    home_bar: bool,
    /// The phone app switcher, drawn over everything instead of the layers.
    switcher: Option<SwitcherScene>,
    /// The built-in lock screen, drawn over everything while locked.
    lock_screen: Option<LockView>,
    /// Running a single kiosk app with no shell or wallpaper.
    kiosk_mode: bool,
    /// Full-screen black fade veil (`0` = transparent, `255` = opaque black)
    /// used for smooth greeter/session entrance and exit transitions.
    transition_veil: u8,
    /// The visual bell is showing: the screen is tinted with the accent.
    bell_flash: bool,
    /// The screen reader's cursor, in output pixels: drawn as a ring
    /// around it, over everything.
    reader_highlight: Option<Rect>,
    /// The screen reader's screen curtain: only black is shown.
    reader_curtain: bool,
    /// Accessibility text scale (`1.0` at Default, up to `2.0` at Double).
    text_scale: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DebugSnapshot {
    pub surface_count: usize,
    pub focused_window: String,
    pub workspace: u8,
    pub protocol_errors: u64,
}

impl DesktopState {
    /// Frames whose content changed so far; a capture skips the copy when
    /// it has not moved since the asker's last frame. Moving the magnifier
    /// changes nothing a capture shows.
    pub fn frame_count(&self) -> u64 {
        self.scene_frames
    }

    /// The composed frame, without the magnifier and colour filter: what a
    /// capture records.
    pub fn captured<'a, B: Backend>(&'a self, backend: &'a mut B) -> &'a [u32] {
        if self.scene.is_empty() {
            backend.framebuffer()
        } else {
            &self.scene
        }
    }

    /// Changes the magnifier (its settings, or a zoom shortcut).
    pub fn update_magnifier(&mut self, change: impl FnOnce(&mut Magnifier)) {
        let before = self.magnifier.zoom();
        change(&mut self.magnifier);
        if self.magnifier.zoom() != before {
            self.cursor_shape_changed = true;
        }
    }

    /// The colour filter frames go through (a display that filters by
    /// itself needs none here).
    pub fn set_color_filter(&mut self, filter: ColorFilter) {
        if self.filter != filter {
            self.filter = filter;
            self.cursor_shape_changed = true;
        }
    }

    /// The pointer's size relative to the normal one.
    pub fn set_pointer_scale(&mut self, scale: f32) {
        if self.pointer_scale != scale {
            let drawn = self.hardware_cursor != Some(true);
            if drawn {
                self.damage_cursor();
            }
            self.pointer_scale = scale;
            if drawn {
                self.damage_cursor();
            }
            self.cursor_shape_changed = true;
        }
    }

    /// What the next frame shows of the scene.
    fn view(&self) -> ScreenView {
        ScreenView::new(
            &self.magnifier,
            self.filter,
            (self.pointer_x, self.pointer_y),
            self.output_size,
            self.scale_factor(),
            self.tokens.accent,
        )
    }

    /// The scale the pointer is drawn at into frames.
    fn cursor_scale(&self) -> f32 {
        self.scale_factor() * self.pointer_scale
    }

    pub fn new(width: u32, height: u32) -> Self {
        let tokens = Tokens::default();
        Self {
            pointer_x: f64::from(width) / 2.0,
            pointer_y: f64::from(height) / 2.0,
            debug_overlay: false,
            damage_overlay: false,
            frame_stats: false,
            layers_time: Duration::ZERO,
            cover_culling: true,
            hardware_cursor: None,
            cursor_moved: true,
            cursor_shape: CursorShape::Arrow,
            client_cursor: None,
            cursor_shape_changed: false,
            pointer_scale: 1.0,
            magnifier: Magnifier::default(),
            filter: ColorFilter::Off,
            shown_view: ScreenView::default(),
            scene: Vec::new(),
            scene_frames: 0,
            last_damaged_pixels: 0,
            blur_enabled: true,
            blur_radius: Theme::BLUR_RADIUS,
            blur_cache: BlurCache::default(),
            glass_cache: GlassCache::default(),
            glass_cache_dirty: true,
            frames: 0,
            layers: Vec::new(),
            debug: DebugSnapshot::default(),
            font: SoftwareFont::open_default().ok(),
            last_frame_at: Instant::now(),
            frame_time: Duration::ZERO,
            deterministic_metrics: false,
            pending_damage: vec![Rect {
                x: 0,
                y: 0,
                width,
                height,
            }],
            output_size: (width, height),
            output_scale_120: 120,
            accent: None,
            overall_luma: tokens.luma,
            previous_side: None,
            tokens,
            surface_lumas: HashMap::new(),
            measured_lumas: HashMap::new(),
            surface_sides: HashMap::new(),
            surface_tokens: HashMap::new(),
            surface_wires: HashMap::new(),
            wallpaper_luma: None,
            wallpaper_preset: None,
            snap_preview: None,
            snap_popup: None,
            home_bar: false,
            switcher: None,
            lock_screen: None,
            kiosk_mode: false,
            transition_veil: 0,
            bell_flash: false,
            reader_highlight: None,
            reader_curtain: false,
            text_scale: 1.0,
            osd_pill: None,
            labels: Labels::default(),
            osd_text_width: 0,
            scrim: false,
            power_saver: false,
            video_rate: VideoRate::default(),
        }
    }
    pub fn set_kiosk_mode(&mut self, kiosk: bool) {
        self.kiosk_mode = kiosk;
    }

    /// Sets the active built-in wallpaper preset so the GPU renderer can draw
    /// procedural presets natively at output resolution and HDR precision.
    pub fn set_wallpaper_preset(&mut self, preset: Option<crystal_config::WallpaperPreset>) {
        if self.wallpaper_preset != preset {
            self.wallpaper_preset = preset;
            self.invalidate_full();
        }
    }

    pub fn set_transition_veil(&mut self, alpha: u8) {
        if self.transition_veil != alpha {
            self.transition_veil = alpha;
            self.invalidate_full();
        }
    }

    /// Tints the screen for the visual bell, or ends the tint.
    pub fn set_bell_flash(&mut self, on: bool) {
        if self.bell_flash != on {
            self.bell_flash = on;
            self.invalidate_full();
        }
    }

    /// The screen reader's cursor ring (output pixels) and curtain. Only
    /// what changed is damaged: the ring's edges, or everything for the
    /// curtain.
    pub fn set_reader_overlay(&mut self, highlight: Option<Rect>, curtain: bool) {
        if curtain != self.reader_curtain {
            self.reader_curtain = curtain;
            self.invalidate_full();
        }
        if highlight != self.reader_highlight {
            let width = self.reader_ring_width();
            for ring in [self.reader_highlight, highlight].into_iter().flatten() {
                self.pending_damage
                    .extend(ring_edges(ring, width + 1).into_iter().flatten());
            }
            self.reader_highlight = highlight;
        }
    }

    fn reader_ring_width(&self) -> u32 {
        self.scale_u32(3).max(2)
    }

    pub fn transition_veil(&self) -> u8 {
        self.transition_veil
    }
    pub fn set_damage_overlay(&mut self, enabled: bool) {
        if self.damage_overlay != enabled {
            self.damage_overlay = enabled;
            self.invalidate_full();
        }
    }
    /// Prints every frame's damaged pixels and the time spent diffing
    /// layers, composing, drawing text, and presenting (`--frame-stats`).
    pub fn set_frame_stats(&mut self, enabled: bool) {
        self.frame_stats = enabled;
    }

    /// F12 in a nested session.
    pub fn toggle_debug_overlay(&mut self) {
        self.set_debug_overlay(!self.debug_overlay);
    }

    pub fn set_debug_overlay(&mut self, enabled: bool) {
        if self.debug_overlay != enabled {
            self.debug_overlay = enabled;
            self.pending_damage.push(Rect {
                x: 12,
                y: 12,
                width: self.output_size.0.min(430),
                height: self.output_size.1.min(132),
            });
        }
    }
    pub fn set_deterministic_metrics(&mut self, enabled: bool) {
        self.deterministic_metrics = enabled;
    }
    pub fn set_blur_enabled(&mut self, enabled: bool) {
        if self.blur_enabled != enabled {
            self.blur_enabled = enabled;
            self.blur_cache.clear();
            self.glass_cache_dirty = true;
            self.ensure_glass_cache_and_theme();
            self.measure_osd_text();
            self.invalidate_full();
        }
    }
    pub fn set_blur_radius(&mut self, radius: u32) {
        let radius = radius.min(64);
        if self.blur_radius != radius {
            self.blur_radius = radius;
            self.blur_cache.clear();
            self.glass_cache_dirty = true;
            self.ensure_glass_cache_and_theme();
            self.measure_osd_text();
            self.invalidate_full();
        }
    }
    pub fn set_accent(&mut self, accent: Option<u32>) {
        let accent = accent.map(|rgb| rgb & 0xff_ffff);
        if self.accent != accent {
            self.accent = accent;
            self.recompute_theme();
        }
    }
    pub fn set_output_geometry(&mut self, width: u32, height: u32, scale: u32) {
        self.set_output_geometry_120(width, height, scale.max(1) * 120);
    }
    /// Sets physical scan-out size `(width, height)` and fractional scale
    /// numerator `scale_120` (`120` = 1.0×).
    pub fn set_output_geometry_120(&mut self, width: u32, height: u32, scale_120: u32) {
        let scale_120 = scale_120.max(120);
        let scale_changed = self.output_scale_120 != scale_120;
        if self.output_size != (width, height) || scale_changed {
            self.output_size = (width, height);
            self.output_scale_120 = scale_120;
            if scale_changed {
                self.cursor_shape_changed = true;
            }
            self.blur_cache.clear();
            self.glass_cache_dirty = true;
            self.ensure_glass_cache_and_theme();
            self.measure_osd_text();
            self.invalidate_full();
        }
    }
    /// The displays were laid out anew: this one may be drawn by another
    /// renderer and cursor plane now, so nothing cached counts.
    pub fn output_replaced(&mut self) {
        self.blur_cache.clear();
        self.glass_cache_dirty = true;
        self.cursor_shape_changed = true;
        self.invalidate_full();
    }
    #[inline]
    fn scale_factor(&self) -> f32 {
        self.output_scale_120 as f32 / 120.0
    }
    #[inline]
    fn scale_u32(&self, v: u32) -> u32 {
        scale_u32_120(v, self.output_scale_120)
    }
    #[inline]
    fn scale_i32(&self, v: i32) -> i32 {
        scale_i32_120(v, self.output_scale_120)
    }
    #[inline]
    fn effective_blur_radius(&self) -> u32 {
        if self.blur_enabled {
            self.scale_u32(self.blur_radius)
        } else {
            0
        }
    }
    pub fn tokens(&self) -> Tokens {
        self.tokens
    }
    pub fn theme_wire(&self) -> ThemeWire {
        ThemeWire::from_tokens(&self.tokens)
    }
    pub fn has_measured_wallpaper(&self) -> bool {
        self.glass_cache.is_valid()
    }
    /// Themes the desktop from `luma` (the configured wallpaper's brightness)
    /// until the wallpaper surface is mapped and measured, so the first frames
    /// clients paint — and kiosk clients with no wallpaper layer — are already
    /// on the right side.
    pub fn set_provisional_luma(&mut self, luma: Option<f32>) {
        if let Some(luma) = luma
            && !self.glass_cache.is_valid()
        {
            self.overall_luma = luma;
            self.recompute_theme();
        }
    }
    pub fn surface_theme_wires(&self) -> &HashMap<(u64, u32), ThemeWire> {
        &self.surface_wires
    }
    pub fn wallpaper_luma(&self) -> Option<(u32, u32, Arc<[u8]>)> {
        self.wallpaper_luma.clone()
    }
    pub fn overall_luma(&self) -> f32 {
        self.overall_luma
    }
    #[cfg(test)]
    pub fn glass_cache_rebuilds(&self) -> u64 {
        self.glass_cache.rebuilds()
    }
    #[cfg(test)]
    pub fn glass_cache_hits(&self) -> u64 {
        self.glass_cache.hits()
    }
    /// Damage is queued that no presented frame contains yet.
    /// Pixels composed by the last rendered frame.
    pub fn last_damaged_pixels(&self) -> u64 {
        self.last_damaged_pixels
    }

    pub fn has_pending_damage(&self) -> bool {
        !self.pending_damage.is_empty() || self.view() != self.shown_view
    }
    #[cfg(test)]
    pub fn blur_cache_hits(&self) -> u64 {
        self.blur_cache.hits()
    }
    #[cfg(test)]
    /// Live glass regions updated only around damage.
    pub fn blur_partial_updates(&self) -> u64 {
        self.blur_cache.partial_updates()
    }
    /// Whether the surface `(client, surface)` is on screen: one of the
    /// shown layers, with no switcher or lock screen covering them.
    pub fn shows_surface(&self, (client, surface): (u64, u32)) -> bool {
        self.switcher.is_none()
            && self.lock_screen.is_none()
            && self
                .layers
                .iter()
                .any(|layer| layer.client_id == client && layer.surface_id == surface)
    }

    /// Drops the CPU-side wallpaper pixel buffer once it is no longer needed
    /// for rendering — either because a GPU backend has uploaded it, or
    /// because the active preset is procedural and evaluated on demand into
    /// damage — and both the glass cache and luminance grid are built.
    /// Returns `(client_id, surface_id, commit)` so [`crate::inner::InnerServer`]
    /// can drop its reference to the same buffer.
    pub fn release_uploaded_wallpaper<B: Backend>(
        &mut self,
        backend: &B,
    ) -> Option<(u64, u32, u64)> {
        if self.glass_cache_dirty || !self.glass_cache.is_valid() {
            return None;
        }
        let layer = self
            .layers
            .iter_mut()
            .find(|l| l.kind == LayerKind::Wallpaper)?;
        if layer.pixels.is_empty() || layer.history.commit == 0 {
            return None;
        }
        let procedural = self
            .wallpaper_preset
            .and_then(crate::paint::procedural_preset)
            .is_some();
        if !procedural
            && !backend.has_uploaded_surface(layer.client_id, layer.surface_id, &layer.history)
        {
            return None;
        }
        layer.pixels = Arc::from([]);
        Some((layer.client_id, layer.surface_id, layer.history.commit))
    }

    /// Releases transient blur, scene, and rebuildable glass buffers while the
    /// output is inactive (blanked, lid-closed, or on another VT). They are
    /// rebuilt cleanly on the first frame after waking.
    pub fn release_dormant_buffers(&mut self) {
        self.blur_cache.release_memory();
        self.scene = Vec::new();
        let can_rebuild_glass = self
            .wallpaper_preset
            .and_then(crate::paint::procedural_preset)
            .is_some()
            || self
                .layers
                .iter()
                .find(|l| l.kind == LayerKind::Wallpaper)
                .is_some_and(|wp| !wp.pixels.is_empty());
        if can_rebuild_glass {
            self.glass_cache.release_memory();
            self.glass_cache_dirty = true;
        }
        self.invalidate_full();
    }

    pub fn set_layers(&mut self, layers: Vec<SurfaceLayer>) {
        let started = self.frame_stats.then(Instant::now);
        self.set_layers_inner(layers);
        if let Some(started) = started {
            self.layers_time += started.elapsed();
        }
    }

    fn set_layers_inner(&mut self, layers: Vec<SurfaceLayer>) {
        let wallpaper_changed = match (
            self.layers.iter().find(|l| l.kind == LayerKind::Wallpaper),
            layers.iter().find(|l| l.kind == LayerKind::Wallpaper),
        ) {
            (Some(old), Some(new)) => {
                old.x != new.x
                    || old.y != new.y
                    || old.width != new.width
                    || old.height != new.height
                    || old.client_id != new.client_id
                    || old.surface_id != new.surface_id
                    || !same_pixels(old, new)
            }
            (None, None) => false,
            _ => true,
        };
        let mut layers_changed = false;
        let count = self.layers.len().max(layers.len());
        for index in 0..count {
            let old = self.layers.get(index);
            let new = layers.get(index);
            if !matches!((old, new), (Some(old), Some(new)) if same_layer(old, new)) {
                layers_changed = true;
                if self.switcher.is_some() || self.lock_screen.is_some() {
                    // The switcher or lock screen covers every layer; nothing shows through.
                    continue;
                }
                // Only the pixels changed: repaint just what the client damaged.
                if let (Some(old), Some(new)) = (old, new)
                    && same_placement(old, new)
                    && let Some(local) = new.history.since(&old.history)
                {
                    let global = Rect {
                        x: new.x + local.x,
                        y: new.y + local.y,
                        ..local
                    };
                    if let Some(rect) = global.intersect(layer_rect(new)) {
                        self.pending_damage.push(rect);
                    }
                    continue;
                }
                if let Some(layer) = old {
                    self.pending_damage
                        .push(layer_damage_scaled(layer, self.output_scale_120));
                }
                if let Some(layer) = new {
                    self.pending_damage
                        .push(layer_damage_scaled(layer, self.output_scale_120));
                }
            }
        }
        self.layers = layers;
        if wallpaper_changed {
            self.glass_cache_dirty = true;
            self.wallpaper_luma = self
                .layers
                .iter()
                .find(|l| l.kind == LayerKind::Wallpaper)
                .and_then(|wp| wallpaper_luma_grid(&wp.pixels, wp.width, wp.height));
            if self.switcher.is_some() || self.lock_screen.is_some() {
                self.invalidate_full();
            }
        }
        if layers_changed || self.glass_cache_dirty {
            self.ensure_glass_cache_and_theme();
        }
    }
    fn ensure_glass_cache_and_theme(&mut self) {
        if self.glass_cache_dirty {
            if let Some(wallpaper) = self.layers.iter().find(|l| l.kind == LayerKind::Wallpaper) {
                let effective_radius = self.effective_blur_radius();
                let (bw, bh) = wallpaper.buffer_dimensions();
                if (bw, bh) == (wallpaper.width, wallpaper.height)
                    && wallpaper.pixels.len() == bw as usize * bh as usize
                {
                    self.glass_cache.rebuild(
                        &wallpaper.pixels,
                        bw,
                        bh,
                        effective_radius,
                        self.output_scale_120,
                    );
                } else if bw > 0
                    && bh > 0
                    && wallpaper.width > 0
                    && wallpaper.height > 0
                    && wallpaper.pixels.len() == bw as usize * bh as usize
                {
                    let scaled = crystal_renderer::scale_pixels(
                        &wallpaper.pixels,
                        bw,
                        bh,
                        wallpaper.width,
                        wallpaper.height,
                        wallpaper.argb,
                    );
                    self.glass_cache.rebuild(
                        &scaled,
                        wallpaper.width,
                        wallpaper.height,
                        effective_radius,
                        self.output_scale_120,
                    );
                } else if wallpaper.pixels.is_empty()
                    && self.glass_cache.is_valid()
                    && self.glass_cache.size() == (wallpaper.width, wallpaper.height)
                {
                    // CPU pixels were released after GPU upload; keep the valid glass cache.
                } else if wallpaper.pixels.is_empty()
                    && let Some(procedural) = self
                        .wallpaper_preset
                        .and_then(crate::paint::procedural_preset)
                {
                    self.glass_cache.rebuild_procedural(
                        procedural,
                        wallpaper.width,
                        wallpaper.height,
                        effective_radius,
                        self.output_scale_120,
                    );
                } else {
                    self.glass_cache.clear();
                }
                if self.glass_cache.is_valid() {
                    self.overall_luma =
                        settle_luma(Some(self.overall_luma), self.glass_cache.overall_luma());
                }
            } else {
                self.glass_cache.clear();
            }
            self.glass_cache_dirty = false;
        }
        self.recompute_theme();
    }
    fn recompute_theme(&mut self) {
        let glass_on = self.blur_enabled && self.blur_radius > 0;
        let next = Tokens::derive(self.overall_luma, self.previous_side, self.accent, glass_on);
        if self.glass_cache.is_valid() {
            self.previous_side = Some(next.side);
        }
        if !self.tokens.visual_eq(&next) {
            self.tokens = next;
            self.invalidate_full();
        } else if self.tokens != next {
            self.tokens = next;
        }

        let mut present = Vec::new();
        for layer in &self.layers {
            // Only edge panels (taskbar, status strip) adapt to their local
            // wallpaper strip. Popovers (notification centre, Start, Quick
            // Settings) and notification banners follow the global desktop
            // theme so a split-brightness wallpaper (e.g. bright sky over a
            // dark foreground) does not flip them opposite to the rest of the
            // desktop.
            if !matches!(layer.kind, LayerKind::Panel | LayerKind::Desktop) {
                continue;
            }
            let key = (layer.client_id, layer.surface_id);
            present.push(key);
            // The desktop layer is trimmed to its icons, but it spans the
            // output and draws menus anywhere: theme it over all of it.
            let backdrop = if layer.kind == LayerKind::Desktop {
                Rect {
                    x: 0,
                    y: 0,
                    width: self.output_size.0,
                    height: self.output_size.1,
                }
            } else {
                layer_rect(layer)
            };
            let measured = if self.glass_cache.is_valid() {
                let build = self.glass_cache.rebuilds();
                match self.measured_lumas.get(&key) {
                    Some(&(at, area, luma)) if (at, area) == (build, backdrop) => luma,
                    _ => {
                        let luma = self.glass_cache.mean_luma(backdrop);
                        self.measured_lumas.insert(key, (build, backdrop, luma));
                        luma
                    }
                }
            } else {
                self.overall_luma
            };
            // A new surface was painted with the global theme; keep that
            // unless its backdrop is visibly different.
            let current = self.surface_lumas.get(&key).copied();
            let local_luma = settle_luma(current.or(Some(self.overall_luma)), measured);
            self.surface_lumas.insert(key, local_luma);
            let prev = self.surface_sides.get(&key).copied().or(self.previous_side);
            let local_tokens = Tokens::derive(local_luma, prev, self.accent, glass_on);
            self.surface_sides.insert(key, local_tokens.side);
            let should_update = self
                .surface_tokens
                .get(&key)
                .is_none_or(|existing| !existing.visual_eq(&local_tokens));
            if should_update {
                self.surface_tokens.insert(key, local_tokens);
                self.surface_wires
                    .insert(key, ThemeWire::from_tokens(&local_tokens));
            }
        }
        self.surface_lumas.retain(|key, _| present.contains(key));
        self.measured_lumas.retain(|key, _| present.contains(key));
        self.surface_sides.retain(|key, _| present.contains(key));
        self.surface_tokens.retain(|key, _| present.contains(key));
        self.surface_wires.retain(|key, _| present.contains(key));
    }
    pub fn set_debug_snapshot(&mut self, debug: DebugSnapshot) {
        if self.debug != debug && self.debug_overlay {
            self.pending_damage.push(Rect {
                x: 12,
                y: 12,
                width: self.output_size.0.min(430),
                height: self.output_size.1.min(132),
            });
        }
        self.debug = debug;
    }
    /// Shows a client's pointer image from the next frame, or the shape
    /// again when `None`.
    pub fn set_client_cursor(&mut self, cursor: Option<ClientCursor>) {
        let same = match (&self.client_cursor, &cursor) {
            (None, None) => true,
            (Some(a), Some(b)) => a.generation == b.generation,
            _ => false,
        };
        if same {
            return;
        }
        self.cursor_shape_changed = true;
        if self.hardware_cursor == Some(true) {
            self.client_cursor = cursor;
        } else {
            self.damage_cursor();
            self.client_cursor = cursor;
            self.damage_cursor();
        }
    }
    /// Shows `shape` as the pointer from the next frame.
    pub fn set_cursor_shape(&mut self, shape: CursorShape) {
        if self.cursor_shape == shape {
            return;
        }
        self.cursor_shape_changed = true;
        if self.hardware_cursor == Some(true) {
            self.cursor_shape = shape;
        } else {
            self.damage_cursor();
            self.cursor_shape = shape;
            self.damage_cursor();
        }
    }
    /// Damages the software cursor where it is drawn now.
    fn damage_cursor(&mut self) {
        let bounds = self.cursor_bounds();
        self.pending_damage.push(bounds);
    }
    /// Where the software cursor is drawn.
    fn cursor_bounds(&self) -> Rect {
        let (x, y) = (self.pointer_x as i32, self.pointer_y as i32);
        match &self.client_cursor {
            Some(cursor) => {
                let (size, hotspot) = cursor.placed(self.cursor_scale());
                Rect {
                    x: x - hotspot.0,
                    y: y - hotspot.1,
                    width: size.0,
                    height: size.1,
                }
            }
            None => icon::pointer_bounds(x, y, self.cursor_scale(), self.cursor_shape),
        }
    }
    pub fn set_snap_preview(&mut self, preview: Option<Rect>) {
        if self.snap_preview != preview {
            if let Some(old) = self.snap_preview {
                self.pending_damage.push(old);
            }
            if let Some(new) = preview {
                self.pending_damage.push(new);
            }
            self.snap_preview = preview;
        }
    }
    pub fn set_snap_popup(&mut self, popup: Option<crate::wm::SnapLayoutPopup>) {
        if self.snap_popup != popup {
            if let Some(old) = self.snap_popup {
                self.pending_damage.push(Rect {
                    x: old.rect.x - 4,
                    y: old.rect.y - 4,
                    width: old.rect.width + 8,
                    height: old.rect.height + 8,
                });
            }
            if let Some(new) = popup {
                self.pending_damage.push(Rect {
                    x: new.rect.x - 4,
                    y: new.rect.y - 4,
                    width: new.rect.width + 8,
                    height: new.rect.height + 8,
                });
            }
            self.snap_popup = popup;
        }
    }
    /// The phone home bar's 24px strip at the bottom edge.
    fn home_bar_strip(&self) -> Rect {
        let height = self.scale_u32(Theme::PHONE_HOME_BAR_HEIGHT);
        Rect {
            x: 0,
            y: self.output_size.1.saturating_sub(height) as i32,
            width: self.output_size.0,
            height,
        }
    }
    /// Shows or hides the phone home bar.
    pub fn set_home_bar(&mut self, visible: bool) {
        if self.home_bar != visible {
            self.home_bar = visible;
            self.pending_damage.push(self.home_bar_strip());
        }
    }
    pub fn set_text_scale(&mut self, scale: f32) {
        let clamped = scale.clamp(0.75, 2.0);
        if (self.text_scale - clamped).abs() > 1e-4 {
            self.text_scale = clamped;
            self.invalidate_full();
        }
    }

    /// Shows, changes, or hides the phone app switcher. Its scene changes
    /// only on input and while a card flies away.
    pub fn set_switcher(&mut self, scene: Option<SwitcherScene>) {
        if self.switcher == scene {
            return;
        }
        // A live thumbnail that redrew repaints only its card.
        let changed_cards = match (&self.switcher, &scene) {
            (Some(old), Some(new)) => new.pixel_changes(old),
            _ => None,
        };
        self.switcher = scene;
        match changed_cards {
            Some(cards) => {
                for card in cards {
                    let rect = self.scale_scene_rect(card);
                    self.pending_damage.push(rect);
                }
            }
            None => self.invalidate_full(),
        }
    }
    /// A switcher scene rectangle (logical pixels) on the output.
    fn scale_scene_rect(&self, rect: Rect) -> Rect {
        let x = self.scale_i32(rect.x);
        let y = self.scale_i32(rect.y);
        Rect {
            x,
            y,
            width: (self.scale_i32(rect.x + rect.width as i32) - x).max(0) as u32,
            height: (self.scale_i32(rect.y + rect.height as i32) - y).max(0) as u32,
        }
    }
    /// Shows, updates, or hides the built-in lock screen.
    pub fn set_lock_screen(&mut self, lock: Option<LockView>) {
        if self.lock_screen != lock {
            let toggled = self.lock_screen.is_some() != lock.is_some();
            self.lock_screen = lock;
            if toggled {
                self.invalidate_full();
            } else {
                let card = self.lock_card_rect();
                self.pending_damage.push(Rect {
                    x: card.x - 40,
                    y: card.y - 40,
                    width: card.width + 80,
                    height: card.height + 96,
                });
            }
        }
    }
    /// Shows or hides the scrim drawn under shell popovers and overlays.
    pub fn set_scrim(&mut self, scrim: bool) {
        if self.scrim != scrim {
            self.scrim = scrim;
            self.invalidate_full();
        }
    }
    pub fn set_osd_pill(&mut self, pill: Option<(OsdKind, String)>) {
        if self.osd_pill != pill {
            if self.osd_pill.is_some() {
                self.pending_damage
                    .push(osd_pill_damage(self.osd_pill_rect()));
            }
            self.osd_pill = pill;
            self.measure_osd_text();
            if self.osd_pill.is_some() {
                self.pending_damage
                    .push(osd_pill_damage(self.osd_pill_rect()));
            }
        }
    }
    /// Measures the pill text with the font it is drawn in, so wide text
    /// stays inside the pill.
    fn measure_osd_text(&mut self) {
        let size = self.scale_u32(14).max(1) as u16;
        let guess = self.osd_pill.as_ref().map_or(0, |(_, text)| {
            self.scale_u32((text.chars().count() as u32).saturating_mul(8))
        });
        self.osd_text_width = match (&self.osd_pill, self.font.as_mut()) {
            (Some((_, text)), Some(font)) => font.measure(text, size).max(0) as u32,
            _ => guess,
        };
    }
    fn osd_pill_rect(&self) -> Rect {
        let text_w = self.osd_text_width.max(self.scale_u32(40));
        let width = self.scale_u32(20 + 20 + 10 + 20) + text_w;
        let height = self.scale_u32(48);
        let x = (self.output_size.0 as i32 - width as i32) / 2;
        let y = (self.output_size.1 as i32 * 2 / 5) - (height as i32 / 2);
        Rect {
            x,
            y,
            width,
            height,
        }
    }
    fn invalidate_full(&mut self) {
        self.pending_damage.push(Rect {
            x: 0,
            y: 0,
            width: self.output_size.0,
            height: self.output_size.1,
        });
    }
    /// Where the pointer is, in this output's pixels.
    pub fn pointer_position(&self) -> (f64, f64) {
        (self.pointer_x, self.pointer_y)
    }

    pub fn handle_input(&mut self, event: InputEvent) -> bool {
        match event {
            InputEvent::PointerMotion { x, y } if self.hardware_cursor == Some(true) => {
                self.pointer_x = x;
                self.pointer_y = y;
                self.cursor_moved = true;
            }
            InputEvent::PointerMotion { x, y } => {
                self.damage_cursor();
                self.pointer_x = x;
                self.pointer_y = y;
                self.damage_cursor();
            }
            InputEvent::Close => return false,
            _ => {}
        }
        true
    }
    /// Composes pending damage and presents it. Returns `false` without
    /// touching the backend when nothing changed or the previous frame is
    /// still in flight; the damage then stays queued for the next call.
    pub fn render<B: Backend>(&mut self, backend: &mut B) -> io::Result<bool> {
        self.sync_cursor_plane(backend);
        if backend.frame_pending() || !backend.output_active() {
            return Ok(false);
        }
        if self.glass_cache_dirty {
            self.ensure_glass_cache_and_theme();
        }
        if backend.needs_full_redraw() {
            self.invalidate_full();
        }
        let (w, h) = backend.size();
        if self.output_size != (w, h) {
            self.set_output_geometry_120(w, h, self.output_scale_120);
            self.invalidate_full();
        }
        if self.debug_overlay && self.pending_damage.is_empty() {
            self.pending_damage.push(Rect {
                x: 12,
                y: 12,
                width: w.min(430),
                height: h.min(132),
            });
        }
        let view = self.view();
        if self.pending_damage.is_empty() && view == self.shown_view {
            return Ok(false);
        }
        let now = Instant::now();
        self.frame_time = now.saturating_duration_since(self.last_frame_at);
        self.last_frame_at = now;
        let presentation = self.presentation(now);
        backend.set_presentation(presentation);
        if let Some(buffer) = self.direct_scanout_candidate(w, h) {
            let present_started = Instant::now();
            let timestamp = backend.monotonic();
            if backend.try_direct_scanout(&buffer, timestamp)? {
                self.pending_damage.clear();
                self.shown_view = view;
                self.scene_frames += 1;
                self.last_damaged_pixels = 0;
                if self.frame_stats {
                    let ms = |duration: Duration| duration.as_secs_f64() * 1000.0;
                    eprintln!(
                        "frame {}: direct scanout, layers {:.2} ms, present {:.2} ms",
                        self.frames + 1,
                        ms(std::mem::take(&mut self.layers_time)),
                        ms(present_started.elapsed()),
                    );
                }
                self.frames += 1;
                return Ok(true);
            }
        }
        let full = Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        };
        let live_blur_regions = self.collect_live_blur_regions();
        let blur_areas: Vec<Rect> = live_blur_regions.iter().map(|&(_, area)| area).collect();
        let damage = coalesce_damage(std::mem::take(&mut self.pending_damage), w, h);
        let buffer_age = backend.buffer_age();
        let mut labels = std::mem::take(&mut self.labels);
        self.decoration_labels(&mut labels.titles);
        self.switcher_labels(&mut labels.switcher);
        self.lock_screen_labels(&mut labels.lock);
        let osd_label = self.osd_pill.as_ref().map(|(_, text)| {
            let pill = self.osd_pill_rect();
            (
                pill.x + self.scale_i32(50),
                pill.y + self.scale_i32(17),
                text.clone(),
                self.tokens.text,
            )
        });
        let switcher_dmabufs: Vec<(Rect, &phone::CardDmabuf)> = self
            .switcher
            .as_ref()
            .map(|scene| {
                scene
                    .cards
                    .iter()
                    .filter_map(|card| {
                        card.dmabuf
                            .as_ref()
                            .map(|dmabuf| (self.scale_scene_rect(card.rect), dmabuf))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let compose_started = Instant::now();
        // A double-buffered direct-scanout software backend may need the back
        // buffer to catch up on the previous frame's damage without growing
        // the current frame's logical damage.
        let back_damage: Vec<Rect> = backend.back_buffer_damage().to_vec();
        // The software renderer draws the view from the scene itself.
        let mut scene = std::mem::take(&mut self.scene);
        let scene_length = w as usize * h as usize;
        let mut damage = damage;
        if view.is_identity() || !backend.painter().is_software() {
            if !scene.is_empty() {
                scene = Vec::new();
                damage = vec![full];
            }
        } else if scene.len() != scene_length {
            scene = vec![0; scene_length];
            damage = vec![full];
        }
        let direct_scene = scene.is_empty();
        let mut painter = if direct_scene {
            backend.painter()
        } else {
            Painter::Software(Canvas::new(&mut scene, w, h))
        };
        let prepared = painter.set_view(view).and_then(|()| {
            painter.prepare(&damage, &self.layers, &self.glass_cache, &switcher_dmabufs)
        });
        // A GPU target may have missed earlier frames (buffer age).
        let damage = match prepared {
            Ok(Some(grown)) => coalesce_damage(grown, w, h),
            Ok(None) => damage,
            Err(error) => {
                backend.renderer_failed(error)?;
                self.invalidate_full();
                return Ok(false);
            }
        };
        let partial = painter.is_software();
        let blur_cache = &self.blur_cache;
        let radius = self.effective_blur_radius();
        let frame_damage = expand_for_blur(damage, &blur_areas, w, h, radius, |region| {
            partial && blur_cache.holds_glass(region, radius)
        });
        let damage = if direct_scene && partial && !back_damage.is_empty() {
            let mut combined = frame_damage.clone();
            combined.extend_from_slice(&back_damage);
            let combined = coalesce_damage(combined, w, h);
            expand_for_blur(combined, &blur_areas, w, h, radius, |region| {
                blur_cache.holds_glass(region, radius)
            })
        } else {
            frame_damage.clone()
        };
        for rect in &damage {
            // Behind the screen curtain nothing is composed: it is all black.
            if self.reader_curtain {
                break;
            }
            for (clip, first_layer) in self.split_by_cover(*rect, &live_blur_regions, partial) {
                painter.set_clip(clip);
                self.compose(&mut painter, first_layer);
            }
        }
        let compose_time = compose_started.elapsed();
        let damaged_pixels = damage
            .iter()
            .map(|rect| u64::from(rect.width) * u64::from(rect.height))
            .sum::<u64>();
        self.last_damaged_pixels = damaged_pixels;
        painter.set_clip(full);
        let title_size = self.scale_u32(u32::from(TITLE_SIZE)).max(1) as u16;
        let osd_size = self.scale_u32(14).max(1) as u16;
        if let Some(font) = self.font.as_mut() {
            // Fit texts once per frame, not once per damage rectangle.
            for (_, _, text, _, size, width) in &mut labels.switcher {
                fit_text_in_place(font, text, *size, (*width).max(1));
            }
            for (_, _, title, width, _, _) in &mut labels.titles {
                fit_text_in_place(font, title, title_size, *width);
            }
            for rect in &damage {
                for (x, y, title, _, color, visible) in &labels.titles {
                    for piece in visible {
                        if let Some(clip) = rect.intersect(*piece) {
                            painter.text(font, clip, *x, *y, title, *color, title_size);
                        }
                    }
                }
                if let Some((x, y, ref text, color)) = osd_label {
                    painter.text(font, *rect, x, y, text, color, osd_size);
                }
                for (x, y, text, color, size, _) in &labels.switcher {
                    let x = x.unwrap_or_else(|| (w as i32 - font.measure(text, *size)) / 2);
                    painter.text(font, *rect, x, *y, text, *color, *size);
                }
                for (x, y, text, color, size) in &labels.lock {
                    let x = x.unwrap_or_else(|| (w as i32 - font.measure(text, *size)) / 2);
                    painter.text(font, *rect, x, *y, text, *color, *size);
                }
            }
        }
        if let Some(ring) = self.reader_highlight.filter(|_| !self.reader_curtain) {
            // An accent ring with a dark edge outside it, so it shows on
            // any background.
            let width = self.reader_ring_width();
            let accent = 0xff00_0000 | (self.tokens.accent & 0xff_ffff);
            for (edges, color) in [
                (ring_edges(ring, width + 1), 0xcc00_0000),
                (ring_edges(ring, width), accent),
            ] {
                for rect in &damage {
                    for edge in edges.iter().flatten() {
                        if let Some(clip) = rect.intersect(*edge) {
                            painter.set_clip(clip);
                            painter.fill(clip, color);
                        }
                    }
                }
            }
            painter.set_clip(full);
        }
        if self.reader_curtain {
            for rect in &damage {
                painter.set_clip(*rect);
                painter.fill(*rect, 0xff00_0000);
            }
            painter.set_clip(full);
        }
        if self.bell_flash {
            let color = crystal_renderer::rgba(self.tokens.accent & 0xff_ffff, 0x99);
            for rect in &damage {
                painter.set_clip(*rect);
                painter.blend(*rect, color);
            }
            painter.set_clip(full);
        }
        if self.transition_veil > 0 {
            let color = u32::from(self.transition_veil) << 24;
            for rect in &damage {
                painter.set_clip(*rect);
                if self.transition_veil == 255 {
                    painter.fill(*rect, 0xff00_0000);
                } else {
                    painter.blend(*rect, color);
                }
            }
            painter.set_clip(full);
        }
        if self.debug_overlay
            && let Some(font) = self.font.as_mut()
        {
            let milliseconds = if self.deterministic_metrics {
                16.67
            } else {
                self.frame_time.as_secs_f64() * 1000.0
            };
            let fps = if self.deterministic_metrics {
                60.0
            } else if self.frame_time.is_zero() {
                0.0
            } else {
                1.0 / self.frame_time.as_secs_f64()
            };
            let lines = [
                format!("FPS {fps:.1}   FRAME {milliseconds:.2} MS"),
                format!("DAMAGE {damaged_pixels} PX   BUFFER AGE {buffer_age}"),
                format!(
                    "SURFACES {}   PROTOCOL ERRORS {}",
                    self.debug.surface_count, self.debug.protocol_errors
                ),
                format!(
                    "WORKSPACE {}   FOCUS {}",
                    self.debug.workspace + 1,
                    self.debug.focused_window
                ),
            ];
            let panel = Rect {
                x: 12,
                y: 12,
                width: w.min(430),
                height: h.min(132),
            };
            let text_color = self.tokens.text;
            for (index, line) in lines.iter().enumerate() {
                painter.text(
                    font,
                    panel,
                    24,
                    22 + index as i32 * 25,
                    line,
                    text_color,
                    16,
                );
            }
        }
        self.labels = labels;
        self.blur_cache.end_frame(&damage);
        let text_time = compose_started.elapsed() - compose_time;
        let timestamp = backend.monotonic();
        let present_started = Instant::now();
        if scene.is_empty() {
            backend.present(&frame_damage, timestamp)?;
        } else {
            // The first frame through a view redraws the whole screen (the
            // scene was new, so it is all damage).
            let mut shown = view.output_damage(&frame_damage, (w, h));
            shown.extend(view.change_damage(&self.shown_view, (w, h)));
            let shown = coalesce_damage(shown, w, h);
            view.draw(&scene, backend.framebuffer(), (w, h), &shown);
            backend.present(&shown, timestamp)?;
        }
        self.scene = scene;
        self.shown_view = view;
        self.scene_frames += u64::from(!damage.is_empty());
        if self.frame_stats {
            let ms = |duration: Duration| duration.as_secs_f64() * 1000.0;
            eprintln!(
                "frame {}: {} px in {} rects, layers {:.2} ms, compose {:.2} ms, text {:.2} ms, present {:.2} ms{}",
                self.frames + 1,
                damaged_pixels,
                damage.len(),
                ms(std::mem::take(&mut self.layers_time)),
                ms(compose_time),
                ms(text_time),
                ms(present_started.elapsed()),
                backend
                    .gpu_time()
                    .map(|gpu| format!(", gpu {:.2} ms", ms(gpu)))
                    .unwrap_or_default(),
            );
        }
        if self.damage_overlay {
            for rect in &damage {
                println!(
                    "damage {} {} {} {}",
                    rect.x, rect.y, rect.width, rect.height
                );
            }
        }
        self.frames += 1;
        Ok(true)
    }

    /// Hands the pointer to the backend's cursor plane, then keeps the
    /// plane on the pointer. Plane moves need no frame, so they happen even
    /// while a page flip is pending. A pointer too large for the plane is
    /// drawn into frames until it fits again.
    pub fn sync_cursor_plane<B: Backend>(&mut self, backend: &mut B) {
        if self.hardware_cursor.is_none() || self.cursor_shape_changed {
            // The plane lies over the view, so its image is enlarged and
            // filtered here.
            let scale = self.cursor_scale() * self.magnifier.zoom() as f32;
            let plane = match &self.client_cursor {
                Some(cursor) => upload_client_cursor(backend, cursor, scale, self.filter),
                None => upload_cursor_image(backend, self.cursor_shape, scale, self.filter),
            };
            if self.hardware_cursor != Some(plane) {
                // Frames may contain the software cursor, or lack it now.
                self.damage_cursor();
                if self.hardware_cursor == Some(true) {
                    hide_cursor_plane(backend);
                }
                self.hardware_cursor = Some(plane);
            }
            self.cursor_shape_changed = false;
            // The hotspot moved with the image.
            self.cursor_moved = true;
        }
        if self.hardware_cursor == Some(true) && self.cursor_moved && backend.output_active() {
            backend.move_cursor(self.pointer_x as i32, self.pointer_y as i32);
            self.cursor_moved = false;
        }
    }

    /// How to present the next frames, from what the fullscreen window on
    /// top asks for. Video never tears. Power saver ignores the hints.
    fn presentation(&mut self, now: Instant) -> Presentation {
        let content = self.fullscreen_content().map(|layer| {
            (
                layer.client_id,
                layer.surface_id,
                layer.hints,
                layer.frame(),
            )
        });
        let Some((client, surface, hints, frame)) = content else {
            self.video_rate = VideoRate::default();
            return Presentation::default();
        };
        let refresh = if hints.content == ContentType::Video {
            self.video_rate.update((client, surface), frame, now);
            self.video_rate
                .rate
                .map_or(RefreshPolicy::Preferred, RefreshPolicy::MultipleOf)
        } else {
            self.video_rate = VideoRate::default();
            if hints.content == ContentType::Game {
                RefreshPolicy::Highest
            } else {
                RefreshPolicy::Preferred
            }
        };
        Presentation {
            tearing: hints.tearing && hints.content != ContentType::Video && !self.overlaid(),
            refresh,
        }
    }

    /// The layer whose hints count: the topmost window when it is
    /// fullscreen, or the subsurface it shows its video or game in.
    fn fullscreen_content(&self) -> Option<&SurfaceLayer> {
        if self.power_saver || self.lock_screen.is_some() || self.switcher.is_some() {
            return None;
        }
        let index = self
            .layers
            .iter()
            .rposition(|layer| layer.kind == LayerKind::Application)?;
        let window = &self.layers[index];
        if !window
            .decoration
            .as_ref()
            .is_some_and(|decoration| decoration.fullscreen)
        {
            return None;
        }
        if window.hints != PresentationHints::default() {
            return Some(window);
        }
        self.layers[index + 1..]
            .iter()
            .find(|layer| {
                layer.kind == LayerKind::Subsurface
                    && layer.client_id == window.client_id
                    && layer.hints != PresentationHints::default()
            })
            .or(Some(window))
    }

    /// Power saver ignores presentation hints.
    pub fn set_power_saver(&mut self, on: bool) {
        self.power_saver = on;
    }

    /// Crystal draws something over the windows.
    fn overlaid(&self) -> bool {
        self.lock_screen.is_some()
            || self.switcher.is_some()
            || self.osd_pill.is_some()
            || self.snap_preview.is_some()
            || self.snap_popup.is_some()
            || self.scrim
            || self.home_bar
            || self.debug_overlay
            || self.damage_overlay
            || self.transition_veil > 0
            || self.bell_flash
            || self.reader_curtain
            || self.reader_highlight.is_some()
            || !self.view().is_identity()
            || self.layers.last().is_none_or(|layer| {
                !matches!(layer.kind, LayerKind::Application | LayerKind::Subsurface)
            })
    }

    /// The topmost client dma-buf when it fills the output opaquely with no
    /// overlays or software cursor above it, so a display backend can flip
    /// straight to it without composing.
    fn direct_scanout_candidate(&self, w: u32, h: u32) -> Option<Arc<ClientBuffer>> {
        if self.hardware_cursor != Some(true) || self.overlaid() {
            return None;
        }
        let top = self.layers.last()?;
        if !top.opaque_content()
            || top.color.is_some_and(|color| !color.is_srgb())
            || top.scale_buffer
            || top.buffer_dimensions() != (w, h)
            || top.x != 0
            || top.y != 0
            || top.width != w
            || top.height != h
            || top.source_offset != (0, 0)
            || !top.glass_regions.is_empty()
        {
            return None;
        }
        if let Some(decoration) = top.decoration.as_ref()
            && (decoration.has_chrome()
                || decoration.has_bare_shadow()
                || decoration.scaled
                || decoration
                    .buffer_size
                    .is_some_and(|(bw, bh)| bw != w || bh != h))
        {
            return None;
        }
        // Scan-out shows a buffer as it is: a turned one is composed.
        let buffer = top
            .dmabuf
            .as_ref()
            .filter(|buffer| !buffer.y_inverted && top.buffer_transform.is_normal())?;
        (buffer.dmabuf.width == w && buffer.dmabuf.height == h).then(|| Arc::clone(buffer))
    }

    /// Splits damage `rect` so what windows cover completely is composed from
    /// the covering layer up, skipping the overdraw beneath it (the
    /// wallpaper, desktop icons, other windows, and shadows). Returns
    /// `(clip, first_layer)` pieces that together cover `rect` exactly.
    /// `live_blur` holds the live blur regions and the layers they are on.
    /// A GPU draws hidden pixels cheaply and pays for each piece, so only
    /// `software` splits further than the first cover and around live blur.
    fn split_by_cover(
        &self,
        rect: Rect,
        live_blur: &[(usize, Rect)],
        software: bool,
    ) -> Vec<(Rect, usize)> {
        let live = || {
            live_blur
                .iter()
                .any(|(_, region)| region.intersect(rect).is_some())
        };
        // The switcher and lock screen replace the layers entirely.
        if !self.cover_culling
            || self.switcher.is_some()
            || self.lock_screen.is_some()
            || (!software && live())
        {
            return vec![(rect, 0)];
        }
        let splits = if software { 3 } else { 1 };
        let mut pieces = Vec::new();
        // Live blur reads the pixels under its whole region, so no piece may
        // split one: the rows of `rect` that hold any stay whole.
        let mut bands: Vec<(i32, i32, usize)> = live_blur
            .iter()
            .filter_map(|&(layer, region)| {
                let rows = region.intersect(rect)?;
                Some((rows.y, rows.y + rows.height as i32, layer))
            })
            .collect();
        bands.sort_unstable();
        let rows = |from: i32, to: i32| Rect {
            y: from,
            height: (to - from) as u32,
            ..rect
        };
        let mut y = rect.y;
        let mut bands = bands.into_iter().peekable();
        while let Some((from, mut to, mut layer)) = bands.next() {
            while let Some((_, end, other)) = bands.next_if(|next| next.0 <= to) {
                to = to.max(end);
                layer = layer.min(other);
            }
            if from > y {
                self.cull_covered(rows(y, from), splits, &mut pieces);
            }
            // Each region in it is still drawn, to keep its held blur.
            let band = rows(from, to);
            let base = (1..layer).rev().find(|&index| {
                self.layer_cover(index)
                    .is_some_and(|cover| contains(cover, band))
            });
            pieces.push((band, base.unwrap_or(0)));
            y = to;
        }
        let bottom = rect.y + rect.height as i32;
        if bottom > y {
            self.cull_covered(rows(y, bottom), splits, &mut pieces);
        }
        pieces
    }

    /// Adds the pieces of `rect`, which holds no live blur: a large part one
    /// layer covers starts at that layer, and the rest is split again, up to
    /// `splits` times.
    fn cull_covered(&self, rect: Rect, splits: u32, pieces: &mut Vec<(Rect, usize)>) {
        let area = |r: Rect| u64::from(r.width) * u64::from(r.height);
        let cover = (1..self.layers.len())
            .rev()
            .filter(|_| splits > 0)
            .find_map(|index| {
                let covered = self.layer_cover(index)?.intersect(rect)?;
                (area(covered) >= 4096 && area(covered) * 4 >= area(rect))
                    .then_some((covered, index))
            });
        let Some((covered, index)) = cover else {
            pieces.push((rect, 0));
            return;
        };
        pieces.push((covered, index));
        for rest in subtract(rect, covered) {
            self.cull_covered(rest, splits - 1, pieces);
        }
    }

    /// The rectangle a layer paints completely, whatever lies beneath:
    /// cached glass with full coverage, or the opaque interior of an XRGB
    /// window. `None` when nothing is certainly covered.
    fn layer_cover(&self, index: usize) -> Option<Rect> {
        let layer = &self.layers[index];
        let bounds = layer_rect(layer);
        let blur = self.blur_enabled && self.blur_radius > 0 && self.glass_cache.is_valid();
        let mut best: Option<Rect> = None;
        let mut offer = |candidate: Option<Rect>| {
            if let Some(candidate) = candidate.filter(|r| r.width > 0 && r.height > 0)
                && best.is_none_or(|b| {
                    u64::from(candidate.width) * u64::from(candidate.height)
                        > u64::from(b.width) * u64::from(b.height)
                })
            {
                best = Some(candidate);
            }
        };
        match layer.kind {
            LayerKind::Wallpaper => offer(Some(bounds)),
            LayerKind::Application => {
                let metadata = layer.decoration.as_ref()?;
                if metadata.scaled || metadata.jelly.is_active() {
                    return None;
                }
                let radius = if metadata.maximized || !metadata.has_chrome() {
                    0
                } else {
                    self.scale_u32(Theme::WINDOW_RADIUS)
                };
                // Bottom corners are rounded; rows above them are solid.
                let band = |r: Rect, bottom: u32| Rect {
                    height: r.height.saturating_sub(bottom),
                    ..r
                };
                let full_buffer = metadata
                    .buffer_size
                    .is_none_or(|size| size == (layer.width, layer.height));
                if layer.opaque_content() && full_buffer {
                    offer(Some(band(bounds, radius)));
                }
                if blur
                    && !has_non_wallpaper_underneath(
                        &self.layers,
                        index,
                        bounds,
                        self.output_scale_120,
                    )
                {
                    let mut solid = Vec::new();
                    for region in layer.glass_regions.iter() {
                        let global = Rect {
                            x: layer.x + region.rect.x,
                            y: layer.y + region.rect.y,
                            ..region.rect
                        };
                        let Some(target) = global.intersect(bounds) else {
                            continue;
                        };
                        // Region corners (and the window's bottom corners
                        // where the region meets them) are masked.
                        let corner = region.radius.max(radius);
                        let rows = Rect {
                            y: target.y + region.radius as i32,
                            height: target.height.saturating_sub(region.radius + corner),
                            ..target
                        };
                        if rows.width > 0 && rows.height > 0 {
                            solid.push(rows);
                        }
                    }
                    merge_adjacent(&mut solid);
                    for rect in solid {
                        offer(Some(rect));
                    }
                }
            }
            _ => {}
        }
        best
    }

    /// Collects frosted regions that cannot use the static wallpaper
    /// [`GlassCache`] (either the cache is absent or another non-wallpaper
    /// layer lies underneath), because live ¼-scale blur reads neighboring
    /// framebuffer pixels and must recompose whole when touched by damage.
    fn collect_live_blur_regions(&self) -> Vec<(usize, Rect)> {
        if !self.blur_enabled
            || self.blur_radius == 0
            || self.switcher.is_some()
            || self.lock_screen.is_some()
        {
            return Vec::new();
        }
        let cache_valid = self.glass_cache.is_valid();
        let mut regions = Vec::new();
        for (idx, layer) in self.layers.iter().enumerate() {
            let bounds = layer_rect(layer);
            if layer.kind == LayerKind::Application {
                let chrome = layer
                    .decoration
                    .as_ref()
                    .is_none_or(DecorationMetadata::has_chrome);
                if chrome {
                    let maximized = layer.decoration.as_ref().is_some_and(|d| d.maximized);
                    let tiled = layer.decoration.as_ref().is_some_and(|d| d.tiled);
                    let titlebar = DecorationLayout::for_window_scaled(
                        bounds,
                        WindowState {
                            maximized,
                            tiled,
                            ..WindowState::FLOATING
                        },
                        self.output_scale_120,
                    )
                    .titlebar;
                    if !cache_valid
                        || has_non_wallpaper_underneath(
                            &self.layers,
                            idx,
                            titlebar,
                            self.output_scale_120,
                        )
                    {
                        regions.push((idx, titlebar));
                    }
                }
            } else if matches!(
                layer.kind,
                LayerKind::Panel | LayerKind::Overlay | LayerKind::Notification
            ) && layer.argb
                && layer.glass_regions.is_empty()
                && (!cache_valid
                    || has_non_wallpaper_underneath(
                        &self.layers,
                        idx,
                        bounds,
                        self.output_scale_120,
                    ))
            {
                regions.push((idx, bounds));
            }
            for region in layer.glass_regions.iter() {
                let global = Rect {
                    x: layer.x + region.rect.x,
                    y: layer.y + region.rect.y,
                    width: region.rect.width,
                    height: region.rect.height,
                };
                if let Some(clipped) = global.intersect(bounds)
                    && (!cache_valid
                        || has_non_wallpaper_underneath(
                            &self.layers,
                            idx,
                            clipped,
                            self.output_scale_120,
                        ))
                {
                    regions.push((idx, clipped));
                }
            }
        }
        if self.osd_pill.is_some() {
            let pill = self.osd_pill_rect();
            if !cache_valid
                || has_non_wallpaper_underneath(
                    &self.layers,
                    self.layers.len(),
                    pill,
                    self.output_scale_120,
                )
            {
                regions.push((self.layers.len(), pill));
            }
        }
        regions
    }

    /// Card names and the scene's texts on the output: `(x, y, text,
    /// color, size, max_width)`, where `x` is `None` for horizontally
    /// centred text.
    fn switcher_labels(&self, labels: &mut Vec<SwitcherLabel>) {
        labels.clear();
        let Some(scene) = self.switcher.as_ref() else {
            return;
        };
        let ts = self.text_scale;
        let size = |size: u16| self.scale_u32((f32::from(size) * ts).round() as u32).max(1) as u16;
        let extra = |base: f32| (base * (ts - 1.0).max(0.0)).round() as i32;
        labels.extend(scene.cards.iter().map(|card| {
            (
                Some(self.scale_i32(card.rect.x + 4 + 16 + 8)),
                self.scale_i32(card.rect.y - phone::LABEL_GAP - phone::LABEL_HEIGHT - extra(13.0)),
                card.name.clone(),
                self.tokens.text,
                size(13),
                self.scale_i32(card.rect.width as i32 - 28),
            )
        }));
        labels.extend(scene.texts.iter().map(|text| {
            let y_shift = if text.x.is_some() {
                extra(f32::from(text.size))
            } else {
                extra(f32::from(text.size)) / 2
            };
            (
                text.x.map(|x| self.scale_i32(x)),
                self.scale_i32(text.y - y_shift),
                text.text.clone(),
                if text.strong {
                    self.tokens.text
                } else {
                    self.tokens.text_2
                },
                size(text.size),
                self.scale_i32(text.max_width as i32),
            )
        }));
    }

    /// Window titles as `(x, y, text, color, visible)`, where `visible` is
    /// the part of the title bar no higher layer covers. Titles are drawn
    /// after the layers, so without it a lower window's title would show
    /// through the windows above it.
    fn decoration_labels(&self, labels: &mut Vec<TitleLabel>) {
        labels.clear();
        if self.switcher.is_some() || self.lock_screen.is_some() {
            return;
        }
        let titles = self
            .layers
            .iter()
            .enumerate()
            .filter(|(_, layer)| layer.kind == LayerKind::Application)
            .filter_map(|(idx, layer)| {
                let metadata = layer.decoration.as_ref()?;
                if !metadata.has_chrome() {
                    return None;
                }
                let decoration = DecorationLayout::for_window_scaled(
                    layer_rect(layer),
                    WindowState {
                        maximized: metadata.maximized,
                        tiled: metadata.tiled,
                        ..WindowState::FLOATING
                    },
                    self.output_scale_120,
                );
                let title_x = decoration.titlebar.x + self.scale_i32(10 + 16 + 7);
                let controls_left = if metadata.tiled {
                    decoration.close.x
                } else {
                    decoration.minimize.x
                };
                let available = (controls_left - title_x - self.scale_i32(8)).max(0);
                // The title never paints past its column into the controls.
                let column = Rect {
                    x: title_x,
                    y: decoration.titlebar.y,
                    width: available as u32,
                    height: decoration.titlebar.height,
                };
                let visible: Vec<Rect> = uncovered(
                    &self.layers[idx + 1..],
                    decoration.titlebar,
                    self.output_scale_120,
                )
                .into_iter()
                .filter_map(|piece| piece.intersect(column))
                .collect();
                if visible.is_empty() {
                    return None;
                }
                let title_h = self.scale_i32(Theme::TITLEBAR_HEIGHT as i32);
                let glyph_h = self.scale_i32(14);
                Some((
                    title_x,
                    decoration.titlebar.y + (title_h - glyph_h) / 2,
                    metadata.title.clone(),
                    available,
                    if metadata.focused {
                        self.tokens.text
                    } else {
                        self.tokens.text_2
                    },
                    visible,
                ))
            });
        labels.extend(titles);
    }

    /// Draws the whole scene, limited by the canvas clip. Layers below
    /// `first_layer` are skipped: the caller found that layer fully covers
    /// the clip (see [`Self::split_by_cover`]).
    fn compose(&mut self, painter: &mut Painter<'_>, first_layer: usize) {
        let (w, h) = self.output_size;
        let tokens = self.tokens;
        painter.set_glass_side(Some(tokens.side));
        // An opaque wallpaper replaces every pixel it covers, so clearing
        // under it first would only be overwritten.
        let wallpaper_covers = self.switcher.is_none()
            && self.lock_screen.is_none()
            && self.layers.first().is_some_and(|layer| {
                layer.kind == LayerKind::Wallpaper
                    && layer.opaque_content()
                    && (layer.pixels.len() == layer.width as usize * layer.height as usize
                        || self.wallpaper_preset.is_some())
                    && painter
                        .clip()
                        .intersect(layer_rect(layer))
                        .is_some_and(|covered| covered == painter.clip())
            });
        if first_layer == 0 && !wallpaper_covers {
            let screen = Rect {
                x: 0,
                y: 0,
                width: w,
                height: h,
            };
            // Clients but no wallpaper: the shell failed to draw. Say so
            // instead of showing a plain dark screen. In kiosk mode there is
            // no shell or wallpaper layer, so use a clean black backdrop.
            if self.kiosk_mode {
                painter.fill(screen, 0xff00_0000);
            } else if !self.layers.is_empty()
                && !self.layers.iter().any(|l| l.kind == LayerKind::Wallpaper)
            {
                painter.missing(screen);
            } else {
                painter.fill(screen, tokens.window);
            }
        }
        let clip = painter.clip();
        let blur = self.blur_enabled && self.blur_radius > 0;
        if self.lock_screen.is_some() {
            self.compose_lock_screen(painter, blur);
            return;
        }
        if self.switcher.is_some() {
            self.compose_switcher(painter, blur);
            self.draw_cursor(painter);
            return;
        }
        // The scrim goes under the first popover, notification, or overlay.
        // The phone home bar sits above panels/apps, under the scrim and overlays.
        let mut home_bar_pending = self.home_bar;
        let mut scrim_pending = self.scrim;
        for (idx, layer) in self.layers.iter().enumerate() {
            if idx < first_layer {
                // Anything drawn here would be covered; so would the home
                // bar and scrim if they belonged under this layer.
                if matches!(layer.kind, LayerKind::Overlay | LayerKind::Notification) {
                    home_bar_pending = false;
                    scrim_pending = false;
                }
                continue;
            }
            if home_bar_pending
                && matches!(layer.kind, LayerKind::Overlay | LayerKind::Notification)
            {
                self.draw_home_bar(painter, tokens);
                home_bar_pending = false;
            }
            if scrim_pending && matches!(layer.kind, LayerKind::Overlay | LayerKind::Notification) {
                painter.blend(clip, tokens.scrim);
                scrim_pending = false;
            }
            let rect = layer_rect(layer);
            if layer_damage_scaled(layer, self.output_scale_120)
                .intersect(clip)
                .is_none()
            {
                continue;
            }
            let effective_blur = self.effective_blur_radius();
            let scale_120 = self.output_scale_120;
            let scale_f = self.scale_factor();
            if layer.kind == LayerKind::Application {
                let fallback = DecorationMetadata::default();
                let metadata = layer.decoration.as_ref().unwrap_or(&fallback);
                let decoration = DecorationLayout::for_window_scaled(
                    rect,
                    WindowState {
                        maximized: metadata.maximized,
                        tiled: metadata.tiled,
                        ..WindowState::FLOATING
                    },
                    scale_120,
                );
                let radius = if metadata.scaled {
                    self.scale_u32(Theme::PHONE_CARD_RADIUS)
                } else if metadata.maximized || !metadata.has_chrome() {
                    0
                } else {
                    self.scale_u32(Theme::WINDOW_RADIUS)
                };
                let has_onyx_glass = layer
                    .glass_regions
                    .iter()
                    .any(|r| r.kind == GlassKind::Onyx);
                // What this layer paints over completely: its shadow and
                // chrome beneath that area would never show.
                let cover = self.layer_cover(idx);
                if metadata.jelly.is_active() && !metadata.scaled {
                    let jelly = metadata.jelly;
                    let total_rect = if metadata.has_chrome() {
                        decoration.frame
                    } else {
                        rect
                    };
                    let frame_top = total_rect.y;
                    let frame_h = total_rect.height.max(1);
                    let t_for_y =
                        |y: i32| ((y - frame_top) as f32 / frame_h as f32).clamp(0.0, 1.0);
                    let (top_dx, top_dy) = jelly.strip_offset(
                        if metadata.has_chrome() {
                            t_for_y(decoration.titlebar.y + decoration.titlebar.height as i32 / 2)
                        } else {
                            0.0
                        },
                        frame_h,
                    );
                    if metadata.has_bare_shadow() {
                        let (mid_dx, mid_dy) = jelly.strip_offset(0.5, frame_h);
                        let shadow = if metadata.focused {
                            tokens.shadow
                        } else {
                            crystal_renderer::rgba(
                                tokens.shadow & 0xff_ffff,
                                (tokens.shadow >> 24) / 2,
                            )
                        };
                        shadow_around(
                            painter,
                            None,
                            Rect {
                                x: rect.x + mid_dx,
                                y: rect.y + mid_dy,
                                ..rect
                            },
                            self.scale_u32(Theme::WINDOW_RADIUS),
                            self.scale_u32(SHADOW_BLUR),
                            (0, self.scale_i32(SHADOW_OFFSET)),
                            shadow,
                        );
                    }
                    let shifted_decoration = DecorationLayout::for_window_scaled(
                        Rect {
                            x: rect.x + top_dx,
                            y: rect.y + top_dy,
                            ..rect
                        },
                        WindowState {
                            maximized: metadata.maximized,
                            tiled: metadata.tiled,
                            ..WindowState::FLOATING
                        },
                        scale_120,
                    );
                    if metadata.has_chrome() {
                        let titlebar_under = has_non_wallpaper_underneath(
                            &self.layers,
                            idx,
                            shifted_decoration.titlebar,
                            self.output_scale_120,
                        );
                        draw_window_chrome(
                            painter,
                            None,
                            &tokens,
                            &shifted_decoration,
                            metadata,
                            radius,
                            blur.then_some(effective_blur),
                            &mut self.blur_cache,
                            &mut self.glass_cache,
                            titlebar_under,
                            has_onyx_glass,
                            scale_120,
                        );
                    }
                    let (bw, bh) = metadata.buffer_size.unwrap_or((layer.width, layer.height));
                    let strip_count = (rect.height / 8).clamp(1, 48);
                    let border_width = self.scale_u32(1).max(1);
                    for strip in 0..strip_count {
                        let y0 = rect.y + (strip * rect.height / strip_count) as i32;
                        let y1 = rect.y + ((strip + 1) * rect.height / strip_count) as i32;
                        let dst_y0 = y0 + jelly.strip_offset(t_for_y(y0), frame_h).1;
                        let dst_y1 = y1 + jelly.strip_offset(t_for_y(y1), frame_h).1;
                        let strip_h = (dst_y1 - dst_y0).max(0) as u32;
                        if strip_h == 0 {
                            continue;
                        }
                        let Some(strip_clip) = clip.intersect(Rect {
                            x: clip.x,
                            y: dst_y0,
                            width: clip.width,
                            height: strip_h,
                        }) else {
                            continue;
                        };
                        let (dx, dy) = jelly.strip_offset(t_for_y((y0 + y1) / 2), frame_h);
                        painter.set_clip(strip_clip);
                        if blur && !layer.glass_regions.is_empty() && self.glass_cache.is_valid() {
                            for region in layer.glass_regions.iter() {
                                let global = Rect {
                                    x: layer.x + dx + region.rect.x,
                                    y: layer.y + dy + region.rect.y,
                                    width: region.rect.width,
                                    height: region.rect.height,
                                };
                                let shifted_rect = Rect {
                                    x: rect.x + dx,
                                    y: rect.y + dy,
                                    ..rect
                                };
                                if let Some(target) = global.intersect(shifted_rect) {
                                    let mask = Mask::Corners(CornerRadii::uniform(
                                        region.radius.max(radius) as f32,
                                    ));
                                    painter.glass_from_cache(target, mask, &mut self.glass_cache);
                                }
                            }
                        }
                        painter.window_at(layer, (dx, dy), (bw, bh), radius, tokens.window);
                        if !metadata.maximized && metadata.has_chrome() {
                            let strip_frame = Rect {
                                x: decoration.frame.x + dx,
                                y: decoration.frame.y + dy,
                                ..decoration.frame
                            };
                            if metadata.focused && metadata.tiled {
                                painter.rounded_border_corners(
                                    strip_frame,
                                    CornerRadii::uniform(radius as f32),
                                    1.5 * scale_f,
                                    tokens.accent,
                                );
                            } else {
                                painter.rounded_border(
                                    strip_frame,
                                    radius,
                                    border_width,
                                    tokens.edge,
                                );
                            }
                        } else if metadata.focused
                            && metadata.tiled
                            && metadata.client_decorated
                            && !metadata.maximized
                            && !metadata.fullscreen
                            && !metadata.flat
                        {
                            painter.rounded_border_corners(
                                Rect {
                                    x: rect.x + dx,
                                    y: rect.y + dy,
                                    ..rect
                                },
                                CornerRadii::uniform(radius as f32),
                                1.5 * scale_f,
                                tokens.accent,
                            );
                        }
                    }
                    // Draw the titlebar's top border aligned with the titlebar.
                    if !metadata.maximized && metadata.has_chrome() {
                        let content_top = rect.y + jelly.strip_offset(t_for_y(rect.y), frame_h).1;
                        let title_top = shifted_decoration.frame.y;
                        let top_h = (content_top - title_top).max(0) as u32;
                        if top_h > 0
                            && let Some(top_clip) = clip.intersect(Rect {
                                x: clip.x,
                                y: title_top,
                                width: clip.width,
                                height: top_h,
                            })
                        {
                            painter.set_clip(top_clip);
                            if metadata.focused && metadata.tiled {
                                painter.rounded_border_corners(
                                    shifted_decoration.frame,
                                    CornerRadii::uniform(radius as f32),
                                    1.5 * scale_f,
                                    tokens.accent,
                                );
                            } else {
                                painter.rounded_border(
                                    shifted_decoration.frame,
                                    radius,
                                    border_width,
                                    tokens.edge,
                                );
                            }
                        }
                    }
                    painter.set_clip(clip);
                    continue;
                }
                if metadata.has_bare_shadow() {
                    let shadow = if metadata.focused {
                        tokens.shadow
                    } else {
                        crystal_renderer::rgba(tokens.shadow & 0xff_ffff, (tokens.shadow >> 24) / 2)
                    };
                    shadow_around(
                        painter,
                        cover,
                        rect,
                        self.scale_u32(Theme::WINDOW_RADIUS),
                        self.scale_u32(SHADOW_BLUR),
                        (0, self.scale_i32(SHADOW_OFFSET)),
                        shadow,
                    );
                }
                if metadata.has_chrome() {
                    let titlebar_under = has_non_wallpaper_underneath(
                        &self.layers,
                        idx,
                        decoration.titlebar,
                        self.output_scale_120,
                    );
                    draw_window_chrome(
                        painter,
                        cover,
                        &tokens,
                        &decoration,
                        metadata,
                        radius,
                        blur.then_some(effective_blur),
                        &mut self.blur_cache,
                        &mut self.glass_cache,
                        titlebar_under,
                        has_onyx_glass,
                        scale_120,
                    );
                }
                if blur && !metadata.scaled {
                    // Cached glass already drawn in this window. A cached
                    // region inside one of them would rewrite the same
                    // wallpaper pixels (the cache is sampled by screen
                    // position, and mixing a pixel with itself keeps it).
                    let mut cached: Vec<Rect> = Vec::new();
                    for region in layer.glass_regions.iter() {
                        let global = Rect {
                            x: layer.x + region.rect.x,
                            y: layer.y + region.rect.y,
                            width: region.rect.width,
                            height: region.rect.height,
                        };
                        if let Some(target) = global.intersect(rect) {
                            let touching_top = target.y == rect.y;
                            let touching_left = target.x == rect.x;
                            let touching_right =
                                target.x + target.width as i32 == rect.x + rect.width as i32;
                            let touching_bottom =
                                target.y + target.height as i32 == rect.y + rect.height as i32;
                            let radii = CornerRadii::new(
                                if touching_top && touching_left {
                                    0.0
                                } else {
                                    region.radius as f32
                                },
                                if touching_top && touching_right {
                                    0.0
                                } else {
                                    region.radius as f32
                                },
                                if touching_bottom && touching_right && radius > 0 {
                                    region.radius.max(radius) as f32
                                } else {
                                    region.radius as f32
                                },
                                if touching_bottom && touching_left && radius > 0 {
                                    region.radius.max(radius) as f32
                                } else {
                                    region.radius as f32
                                },
                            );
                            let mask = Mask::Corners(radii);
                            if !has_non_wallpaper_underneath(
                                &self.layers,
                                idx,
                                target,
                                self.output_scale_120,
                            ) && self.glass_cache.is_valid()
                            {
                                if cached.iter().any(|outer| contains(*outer, target)) {
                                    continue;
                                }
                                painter.glass_from_cache(target, mask, &mut self.glass_cache);
                                cached.extend(solid_interior(target, radii));
                            } else {
                                painter.glass_live(
                                    target,
                                    effective_blur,
                                    mask,
                                    &mut self.blur_cache,
                                );
                                cached.clear();
                            }
                        }
                    }
                }
                let (bw, bh) = metadata.buffer_size.unwrap_or((layer.width, layer.height));
                if metadata.scaled {
                    if blur && !layer.glass_regions.is_empty() && self.glass_cache.is_valid() {
                        painter.glass_from_cache(
                            rect,
                            Mask::Corners(CornerRadii::uniform(radius as f32)),
                            &mut self.glass_cache,
                        );
                    }
                    painter.shadow(
                        rect,
                        radius,
                        self.scale_u32(40),
                        (0, self.scale_i32(18)),
                        tokens.shadow,
                    );
                    painter.scaled(
                        rect,
                        (bw, bh),
                        &layer.pixels,
                        layer.argb,
                        radius,
                        (!blur).then_some(tokens.window),
                    );
                    painter.rounded_border(rect, radius, self.scale_u32(1).max(1), tokens.edge);
                    continue;
                }
                painter.window(layer, (bw, bh), radius, tokens.window);
                if !metadata.maximized && metadata.has_chrome() {
                    if metadata.focused && metadata.tiled {
                        painter.rounded_border_corners(
                            decoration.frame,
                            CornerRadii::uniform(radius as f32),
                            1.5 * scale_f,
                            tokens.accent,
                        );
                    } else {
                        painter.rounded_border(
                            decoration.frame,
                            radius,
                            self.scale_u32(1).max(1),
                            tokens.edge,
                        );
                    }
                } else if metadata.focused
                    && metadata.tiled
                    && metadata.client_decorated
                    && !metadata.maximized
                    && !metadata.fullscreen
                    && !metadata.flat
                {
                    // A client-drawn tile still shows which tile has focus
                    // (the spec's 1.5 px accent ring), over its own edge.
                    painter.rounded_border_corners(
                        rect,
                        CornerRadii::uniform(radius as f32),
                        1.5 * scale_f,
                        tokens.accent,
                    );
                }
                continue;
            }
            if blur {
                if !layer.glass_regions.is_empty() {
                    for region in layer.glass_regions.iter() {
                        let global = Rect {
                            x: layer.x + region.rect.x,
                            y: layer.y + region.rect.y,
                            width: region.rect.width,
                            height: region.rect.height,
                        };
                        if let Some(target) = global.intersect(rect) {
                            let mask = Mask::Corners(CornerRadii::uniform(region.radius as f32));
                            if !has_non_wallpaper_underneath(
                                &self.layers,
                                idx,
                                target,
                                self.output_scale_120,
                            ) && self.glass_cache.is_valid()
                            {
                                painter.glass_from_cache(target, mask, &mut self.glass_cache);
                            } else {
                                painter.glass_live(
                                    target,
                                    effective_blur,
                                    mask,
                                    &mut self.blur_cache,
                                );
                            }
                        }
                    }
                } else if matches!(
                    layer.kind,
                    LayerKind::Panel | LayerKind::Overlay | LayerKind::Notification
                ) && layer.argb
                {
                    let mask = Mask::Surface(layer);
                    if !has_non_wallpaper_underneath(&self.layers, idx, rect, self.output_scale_120)
                        && self.glass_cache.is_valid()
                    {
                        painter.glass_from_cache(rect, mask, &mut self.glass_cache);
                    } else {
                        painter.glass_live(rect, effective_blur, mask, &mut self.blur_cache);
                    }
                }
            }
            if layer.kind == LayerKind::Wallpaper {
                painter.wallpaper(layer, self.wallpaper_preset);
            } else {
                painter.surface(layer);
            }
        }
        if home_bar_pending {
            self.draw_home_bar(painter, tokens);
        }
        if scrim_pending {
            painter.blend(clip, tokens.scrim);
        }
        if let Some(snap_rect) = self.snap_preview
            && snap_rect.intersect(clip).is_some()
        {
            let rgb = tokens.accent & 0xff_ffff;
            painter.rounded_fill(
                snap_rect,
                Theme::WINDOW_RADIUS,
                crystal_renderer::rgba(rgb, 46),
            );
            painter.rounded_border(
                snap_rect,
                Theme::WINDOW_RADIUS,
                2,
                crystal_renderer::rgba(rgb, 153),
            );
        }
        if let Some(popup) = self.snap_popup
            && (Rect {
                x: popup.rect.x - 4,
                y: popup.rect.y - 4,
                width: popup.rect.width + 8,
                height: popup.rect.height + 8,
            })
            .intersect(clip)
            .is_some()
        {
            let radii = CornerRadii::uniform(12.0);
            if blur {
                painter.glass_live(
                    popup.rect,
                    self.blur_radius,
                    Mask::Corners(radii),
                    &mut self.blur_cache,
                );
            }
            let colors = if blur {
                tokens.glass_colors(GlassElevation::Floating)
            } else {
                tokens.glass_strong_colors(GlassElevation::Floating)
            };
            painter.glass_tint(popup.rect, radii, colors);
            painter.rounded_border(popup.rect, 12, 1, tokens.edge);
            let accent_rgb = tokens.accent & 0xff_ffff;
            for (zone_rect, target) in crate::wm::snap_popup_zones(popup.rect) {
                let hovered = popup.hovered_zone == Some(target);
                let fill = if hovered {
                    crystal_renderer::rgba(accent_rgb, 180)
                } else {
                    tokens.hover
                };
                let border = if hovered { tokens.accent } else { tokens.edge };
                painter.rounded_fill(zone_rect, 4, fill);
                painter.rounded_border(zone_rect, 4, 1, border);
            }
        }
        if let Some((kind, _)) = self.osd_pill {
            let pill = self.osd_pill_rect();
            if osd_pill_damage(pill).intersect(clip).is_some() {
                let radii = CornerRadii::uniform(Theme::POPOVER_RADIUS as f32);
                if blur {
                    let mask = Mask::Corners(radii);
                    if !has_non_wallpaper_underneath(
                        &self.layers,
                        self.layers.len(),
                        pill,
                        self.output_scale_120,
                    ) && self.glass_cache.is_valid()
                    {
                        painter.glass_from_cache(pill, mask, &mut self.glass_cache);
                    } else {
                        painter.glass_live(pill, self.blur_radius, mask, &mut self.blur_cache);
                    }
                }
                let colors = if blur {
                    tokens.glass_colors(GlassElevation::Floating)
                } else {
                    tokens.glass_strong_colors(GlassElevation::Floating)
                };
                painter.glass_tint(pill, radii, colors);
                let glyph = Rect {
                    x: pill.x + 18,
                    y: pill.y + 12,
                    width: 24,
                    height: 24,
                };
                painter.patch(
                    glyph,
                    hash(&(kind as u8, tokens.text)),
                    &mut |canvas, dx, dy| {
                        let (x, y) = (pill.x + 20 + dx, pill.y + 14 + dy);
                        match kind {
                            OsdKind::Tiling => icon::layout_tiling(canvas, x, y, 20, tokens.text),
                            OsdKind::Floating => {
                                icon::layout_floating(canvas, x, y, 20, tokens.text);
                            }
                        }
                    },
                );
            }
        }
        self.draw_cursor(painter);
        if self.debug_overlay {
            painter.blend(
                Rect {
                    x: 12,
                    y: 12,
                    width: w.min(430),
                    height: h.min(132),
                },
                tokens.window_onyx,
            );
        }
        if self.damage_overlay {
            painter.blend(
                clip,
                crystal_renderer::rgba(tokens.accent & 0xff_ffff, 0x24),
            );
        }
    }

    /// The software cursor, unless a cursor plane shows the pointer.
    fn draw_cursor(&self, painter: &mut Painter<'_>) {
        if self.hardware_cursor == Some(true) {
            return;
        }
        let (x, y) = (self.pointer_x as i32, self.pointer_y as i32);
        let shape = self.cursor_shape;
        let scale = self.cursor_scale();
        if let Some(cursor) = &self.client_cursor {
            let bounds = self.cursor_bounds();
            let (size, _) = cursor.placed(scale);
            painter.patch(
                bounds,
                hash(&("client cursor", cursor.generation, scale.to_bits())),
                &mut |canvas, dx, dy| {
                    canvas.blit_resampled_argb(
                        bounds.x + dx,
                        bounds.y + dy,
                        size.0,
                        size.1,
                        cursor.width,
                        cursor.height,
                        &cursor.pixels,
                    );
                },
            );
            return;
        }
        let bounds = icon::pointer_bounds(x, y, scale, shape);
        painter.patch(
            bounds,
            hash(&("cursor", shape, scale.to_bits())),
            &mut |canvas, dx, dy| {
                icon::pointer(canvas, x + dx, y + dy, scale, shape);
            },
        );
    }
}

/// Draws `shape` into the backend's cursor plane. `false` when the backend
/// has no plane or the image does not fit it.
fn upload_cursor_image<B: Backend>(
    backend: &mut B,
    shape: CursorShape,
    scale: f32,
    filter: ColorFilter,
) -> bool {
    let Some((width, height)) = backend.cursor_plane() else {
        return false;
    };
    let (hx, hy) = icon::pointer_hotspot(scale, shape);
    let bounds = icon::pointer_bounds(hx, hy, scale, shape);
    if bounds.x < 0
        || bounds.y < 0
        || bounds.x + bounds.width as i32 > width as i32
        || bounds.y + bounds.height as i32 > height as i32
    {
        return false;
    }
    // Drawn once per shape change; the plane keeps the pixels.
    let mut image = vec![0u32; width as usize * height as usize];
    icon::pointer(
        &mut Canvas::new(&mut image, width, height),
        hx,
        hy,
        scale,
        shape,
    );
    filter.apply(&mut image);
    backend.set_cursor_image(&image, (hx, hy)).is_ok()
}

/// Draws a client's pointer image into the backend's cursor plane.
/// `false` when the backend has no plane or the image does not fit it.
fn upload_client_cursor<B: Backend>(
    backend: &mut B,
    cursor: &ClientCursor,
    scale: f32,
    filter: ColorFilter,
) -> bool {
    let Some((width, height)) = backend.cursor_plane() else {
        return false;
    };
    let (size, hotspot) = cursor.placed(scale);
    if size.0 > width || size.1 > height {
        return false;
    }
    let mut image = vec![0u32; width as usize * height as usize];
    Canvas::new(&mut image, width, height).blit_resampled_argb(
        0,
        0,
        size.0,
        size.1,
        cursor.width,
        cursor.height,
        &cursor.pixels,
    );
    filter.apply(&mut image);
    // A hotspot outside the image is clamped onto it, as the plane needs.
    let hotspot = (
        hotspot.0.clamp(0, size.0 as i32 - 1),
        hotspot.1.clamp(0, size.1 as i32 - 1),
    );
    backend.set_cursor_image(&image, hotspot).is_ok()
}

fn hide_cursor_plane<B: Backend>(backend: &mut B) {
    if let Some((width, height)) = backend.cursor_plane() {
        let clear = vec![0; width as usize * height as usize];
        let _ = backend.set_cursor_image(&clear, (0, 0));
    }
}

impl DesktopState {
    fn draw_home_bar(&self, painter: &mut Painter<'_>, tokens: Tokens) {
        let strip = self.home_bar_strip();
        let (pw, ph) = Theme::PHONE_HOME_BAR_PILL;
        let width = self.scale_u32(pw);
        let height = self.scale_u32(ph);
        let pill = Rect {
            x: strip.x + (strip.width as i32 - width as i32) / 2,
            y: strip.y + (strip.height as i32 - height as i32) / 2,
            width,
            height,
        };
        // `text` at 70%.
        let alpha = (tokens.text >> 24) * 70 / 100;
        painter.rounded_fill(
            pill,
            self.scale_u32(3).max(1),
            crystal_renderer::rgba(tokens.text & 0xff_ffff, alpha),
        );
    }

    fn lock_card_rect(&self) -> Rect {
        let (w, h) = self.output_size;
        let margin = self.scale_u32(32);
        let width = self.scale_u32(360).min(w.saturating_sub(margin));
        let height = self.scale_u32(312).min(h.saturating_sub(margin));
        Rect {
            x: (w.saturating_sub(width) / 2) as i32,
            y: (h.saturating_sub(height) / 2) as i32,
            width,
            height,
        }
    }

    /// The now-playing pill above the lock card, when a track is known.
    fn lock_media_rect(&self, card: Rect) -> Option<Rect> {
        self.lock_screen.as_ref()?.media.as_ref()?;
        let height = self.scale_u32(56);
        let y = (card.y - self.scale_i32(16) - height as i32).max(self.scale_i32(8));
        Some(Rect {
            x: card.x,
            y,
            width: card.width,
            height,
        })
    }

    /// Previous, play/pause, and next buttons in the pill, with the media
    /// key each sends to the shell.
    fn lock_media_buttons(&self, pill: Rect) -> [(Rect, u32); 3] {
        let size = self.scale_u32(36);
        let gap = self.scale_i32(4);
        let right = pill.x + pill.width as i32 - self.scale_i32(10);
        let y = pill.y + (pill.height.saturating_sub(size) / 2) as i32;
        let at = |index: i32| Rect {
            x: right - (3 - index) * size as i32 - (2 - index) * gap,
            y,
            width: size,
            height: size,
        };
        [(at(0), 165), (at(1), 164), (at(2), 163)]
    }

    /// The media key under `(x, y)` on the lock screen's controls.
    pub fn lock_media_key_at(&self, x: f64, y: f64) -> Option<u32> {
        let pill = self.lock_media_rect(self.lock_card_rect())?;
        self.lock_media_buttons(pill)
            .into_iter()
            .find_map(|(rect, key)| {
                let inside = x >= f64::from(rect.x)
                    && y >= f64::from(rect.y)
                    && x < f64::from(rect.x) + f64::from(rect.width)
                    && y < f64::from(rect.y) + f64::from(rect.height);
                inside.then_some(key)
            })
    }

    /// The panel of notification lines below the lock card.
    fn lock_info_rect(&self, card: Rect) -> Option<Rect> {
        let lines = self.lock_screen.as_ref()?.info.len() as u32;
        if lines == 0 {
            return None;
        }
        Some(Rect {
            x: card.x,
            y: card.y + card.height as i32 + self.scale_i32(16),
            width: card.width,
            height: self.scale_u32(20 + lines * 22),
        })
    }

    fn lock_avatar_rect(&self, card: Rect) -> Rect {
        let size = self.scale_u32(56);
        Rect {
            x: card.x + (card.width.saturating_sub(size) / 2) as i32,
            y: card.y + self.scale_i32(84),
            width: size,
            height: size,
        }
    }

    fn lock_screen_labels(&self, labels: &mut Vec<LockLabel>) {
        labels.clear();
        let Some(lock) = self.lock_screen.as_ref() else {
            return;
        };
        let card = self.lock_card_rect();
        let tokens = self.tokens;
        labels.push((
            None,
            card.y + self.scale_i32(24),
            lock.time.clone(),
            tokens.text,
            self.scale_u32(44).max(1) as u16,
        ));
        if lock.avatar.is_none() {
            let initial: String = lock
                .username
                .chars()
                .find(|c| c.is_alphanumeric())
                .map_or_else(|| "?".to_owned(), |c| c.to_uppercase().collect());
            labels.push((
                None,
                card.y + self.scale_i32(101),
                initial,
                tokens.on_accent,
                self.scale_u32(22).max(1) as u16,
            ));
        }
        labels.push((
            None,
            card.y + self.scale_i32(150),
            lock.username.clone(),
            tokens.text_2,
            self.scale_u32(15).max(1) as u16,
        ));
        let field_text = if lock.dots == 0 {
            ("Password".to_owned(), tokens.text_3)
        } else {
            ("•".repeat(lock.dots.min(28)), tokens.text)
        };
        labels.push((
            None,
            card.y + self.scale_i32(196),
            field_text.0,
            field_text.1,
            self.scale_u32(15).max(1) as u16,
        ));
        let (status, color) = if lock.checking {
            ("Checking…".to_owned(), tokens.text_2)
        } else if let Some(ref error) = lock.error {
            (error.clone(), tokens.accent)
        } else if let Some(ref hint) = lock.hint {
            (hint.clone(), tokens.text_2)
        } else {
            ("Press Enter to unlock".to_owned(), tokens.text_3)
        };
        labels.push((
            None,
            card.y + self.scale_i32(248),
            status,
            color,
            self.scale_u32(13).max(1) as u16,
        ));
        if let (Some(pill), Some((line, _))) = (self.lock_media_rect(card), lock.media.as_ref()) {
            let shown: String = if line.chars().count() > 34 {
                line.chars().take(33).chain(['…']).collect()
            } else {
                line.clone()
            };
            labels.push((
                Some(pill.x + self.scale_i32(16)),
                pill.y + self.scale_i32(19),
                shown,
                tokens.text,
                self.scale_u32(14).max(1) as u16,
            ));
        }
        if let Some(panel) = self.lock_info_rect(card) {
            for (index, line) in lock.info.iter().enumerate() {
                labels.push((
                    None,
                    panel.y + self.scale_i32(10 + 22 * index as i32),
                    line.clone(),
                    tokens.text_2,
                    self.scale_u32(13).max(1) as u16,
                ));
            }
        }
    }

    /// Built-in lock screen: blurred wallpaper backdrop and a centered glass
    /// password card. Application windows and panels are never drawn while locked.
    fn compose_lock_screen(&mut self, painter: &mut Painter<'_>, blur: bool) {
        let tokens = self.tokens;
        let screen = Rect {
            x: 0,
            y: 0,
            width: self.output_size.0,
            height: self.output_size.1,
        };
        let square = CornerRadii::uniform(0.0);
        if blur && self.glass_cache.is_valid() {
            painter.glass_from_cache(screen, Mask::Corners(square), &mut self.glass_cache);
            painter.glass_tint(
                screen,
                square,
                tokens.glass_strong_colors(GlassElevation::Flush),
            );
        } else {
            painter.glass_tint(
                screen,
                square,
                tokens.glass_strong_colors(GlassElevation::Flush),
            );
        }
        painter.blend(painter.clip(), tokens.scrim);
        let card = self.lock_card_rect();
        let radius = self.scale_u32(20);
        painter.shadow(
            card,
            radius,
            self.scale_u32(32),
            (0, self.scale_i32(12)),
            tokens.shadow,
        );
        painter.glass_tint(
            card,
            CornerRadii::uniform(radius as f32),
            tokens.glass_colors(GlassElevation::Floating),
        );
        painter.rounded_border(card, radius, self.scale_u32(1).max(1), tokens.edge);
        let avatar_rect = self.lock_avatar_rect(card);
        let avatar_radius = (avatar_rect.width / 2).max(1);
        if let Some(avatar) = self.lock_screen.as_ref().and_then(|l| l.avatar.as_ref()) {
            painter.scaled(
                avatar_rect,
                (avatar.size, avatar.size),
                &avatar.pixels,
                true,
                avatar_radius,
                None,
            );
        } else {
            painter.rounded_fill(avatar_rect, avatar_radius, tokens.accent);
        }
        let pad = self.scale_u32(28);
        let field = Rect {
            x: card.x + pad as i32,
            y: card.y + self.scale_i32(184),
            width: card.width.saturating_sub(pad * 2),
            height: self.scale_u32(42),
        };
        let field_radius = self.scale_u32(12);
        painter.rounded_fill(field, field_radius, tokens.window_2);
        let border = if self.lock_screen.as_ref().is_some_and(|l| l.dots > 0) {
            tokens.accent
        } else {
            tokens.edge
        };
        painter.rounded_border(field, field_radius, self.scale_u32(1).max(1), border);
        let edge = self.scale_u32(1).max(1);
        if let Some(panel) = self.lock_info_rect(card) {
            let radius = self.scale_u32(14);
            painter.glass_tint(
                panel,
                CornerRadii::uniform(radius as f32),
                tokens.glass_colors(GlassElevation::Floating),
            );
            painter.rounded_border(panel, radius, edge, tokens.edge);
        }
        let playing = self
            .lock_screen
            .as_ref()
            .and_then(|lock| lock.media.as_ref())
            .is_some_and(|(_, playing)| *playing);
        if let Some(pill) = self.lock_media_rect(card) {
            let radius = self.scale_u32(16);
            painter.glass_tint(
                pill,
                CornerRadii::uniform(radius as f32),
                tokens.glass_colors(GlassElevation::Floating),
            );
            painter.rounded_border(pill, radius, edge, tokens.edge);
            let glyph = self.scale_u32(16);
            for (index, (rect, _)) in self.lock_media_buttons(pill).into_iter().enumerate() {
                painter.rounded_fill(rect, rect.width / 2, tokens.hover);
                let (gx, gy) = (
                    rect.x + (rect.width.saturating_sub(glyph) / 2) as i32,
                    rect.y + (rect.height.saturating_sub(glyph) / 2) as i32,
                );
                let color = tokens.text;
                let key = hash(&("lock-media", index, playing, glyph, color));
                painter.patch(rect, key, &mut |canvas, dx, dy| {
                    let (x, y) = (gx + dx, gy + dy);
                    match index {
                        0 => icon::media_previous(canvas, x, y, glyph, color),
                        1 if playing => icon::media_pause(canvas, x, y, glyph, color),
                        1 => icon::media_play(canvas, x, y, glyph, color),
                        _ => icon::media_next(canvas, x, y, glyph, color),
                    }
                });
            }
        }
    }

    /// The app switcher: a blurred backdrop, then one card per app with its
    /// glyph above it (names and the hint are text, drawn in `render`).
    fn compose_switcher(&mut self, painter: &mut Painter<'_>, blur: bool) {
        let Some(scene) = self.switcher.as_ref() else {
            return;
        };
        let tokens = self.tokens;
        let screen = Rect {
            x: 0,
            y: 0,
            width: self.output_size.0,
            height: self.output_size.1,
        };
        let square = CornerRadii::uniform(0.0);
        if blur && self.glass_cache.is_valid() {
            painter.glass_from_cache(screen, Mask::Corners(square), &mut self.glass_cache);
            painter.glass_tint(screen, square, tokens.glass_colors(GlassElevation::Flush));
        } else {
            painter.glass_tint(
                screen,
                square,
                tokens.glass_strong_colors(GlassElevation::Flush),
            );
        }
        let clip = painter.clip();
        let rect = |r: Rect| self.scale_scene_rect(r);
        let px = |v: u32| self.scale_u32(v);
        if let Some(band) = scene.band {
            let band = rect(band);
            if let Some(visible) = band.intersect(clip) {
                painter.blend(visible, tokens.shade);
                let edge = Rect { height: 1, ..band };
                if let Some(edge) = edge.intersect(clip) {
                    painter.blend(edge, tokens.edge);
                }
            }
        }
        // Desktop cards preview the wallpaper, scaled.
        let wallpaper = self
            .layers
            .iter()
            .find(|layer| layer.kind == LayerKind::Wallpaper)
            .filter(|layer| {
                let (w, h) = layer.buffer_dimensions();
                w > 0 && h > 0 && layer.pixels.len() == w as usize * h as usize
            })
            .map(|layer| {
                (
                    Arc::clone(&layer.pixels),
                    layer.buffer_dimensions(),
                    layer.argb,
                )
            });
        for workspace in &scene.workspaces {
            let tile = rect(workspace.rect);
            let bounds = Rect {
                x: tile.x - 4,
                y: tile.y - 4,
                width: tile.width + 8,
                height: tile.height + 8,
            };
            if bounds.intersect(clip).is_none() {
                continue;
            }
            let radius = px(8);
            if workspace.new {
                painter.rounded_fill(tile, radius, tokens.shade);
                // A plus in the middle.
                let arm = (tile.height / 5).max(4);
                let thick = px(2).max(1);
                let (cx, cy) = (
                    tile.x + tile.width as i32 / 2,
                    tile.y + tile.height as i32 / 2,
                );
                for bar in [
                    Rect {
                        x: cx - arm as i32,
                        y: cy - thick as i32 / 2,
                        width: arm * 2,
                        height: thick,
                    },
                    Rect {
                        x: cx - thick as i32 / 2,
                        y: cy - arm as i32,
                        width: thick,
                        height: arm * 2,
                    },
                ] {
                    painter.rounded_fill(bar, 0, tokens.text_2);
                }
            } else if let Some((pixels, size, argb)) = &wallpaper {
                painter.scaled(tile, *size, pixels, *argb, radius, Some(tokens.shade));
            } else {
                painter.rounded_fill(tile, radius, tokens.shade);
            }
            for window in &workspace.windows {
                let window = rect(*window);
                painter.rounded_fill(window, px(2), tokens.window);
                painter.rounded_border(window, px(2), 1, tokens.edge);
            }
            if workspace.target {
                painter.rounded_fill(
                    tile,
                    radius,
                    crystal_renderer::rgba(tokens.accent & 0xff_ffff, 46),
                );
            }
            if workspace.active || workspace.target {
                let ring = Rect {
                    x: tile.x - 2,
                    y: tile.y - 2,
                    width: tile.width + 4,
                    height: tile.height + 4,
                };
                painter.rounded_border(ring, radius + 2, px(2).max(1), tokens.accent);
            } else {
                painter.rounded_border(tile, radius, 1, tokens.edge);
            }
        }
        if let Some(search) = scene.search {
            let field = rect(search);
            if field.intersect(clip).is_some() {
                let radius = field.height / 2;
                painter.rounded_fill(field, radius, tokens.shade);
                painter.rounded_border(field, radius, px(2).max(1), tokens.accent);
            }
        }
        for card in &scene.cards {
            let card_rect = rect(card.rect);
            let label_y = self.scale_i32(card.rect.y - phone::LABEL_GAP - phone::LABEL_HEIGHT);
            let plate_pad = px(12);
            let bounds = Rect {
                x: card_rect.x - px(40) as i32,
                y: label_y - plate_pad as i32,
                width: card_rect.width + px(80),
                height: card_rect.height + (card_rect.y - label_y) as u32 + px(56) + plate_pad,
            };
            if bounds.intersect(clip).is_none() {
                continue;
            }
            if card.plate {
                let plate = Rect {
                    x: card_rect.x - plate_pad as i32,
                    y: label_y - plate_pad as i32,
                    width: card_rect.width + 2 * plate_pad,
                    height: (card_rect.y + card_rect.height as i32 - label_y) as u32
                        + 2 * plate_pad,
                };
                painter.rounded_fill(
                    plate,
                    px(16),
                    crystal_renderer::rgba(tokens.accent & 0xff_ffff, 46),
                );
                painter.rounded_border(plate, px(16), px(2).max(1), tokens.accent);
            }
            let radius =
                px(Theme::PHONE_CARD_RADIUS).min(card_rect.width.min(card_rect.height) / 6);
            painter.shadow(card_rect, radius, px(40), (0, px(18) as i32), tokens.shadow);
            let glyph_size = px(16);
            let drew_dmabuf = card.dmabuf.as_ref().is_some_and(|dmabuf| {
                painter.scaled_dmabuf(card_rect, dmabuf, radius, Some(tokens.window))
            });
            if drew_dmabuf {
                // Live GPU thumbnail sampled directly from the client's dma-buf.
            } else if card.pixels.is_empty() {
                // No CPU pixels (e.g. dma-buf on a software renderer): its
                // glyph on a plain card.
                painter.rounded_fill(card_rect, radius, tokens.window);
                let big = (card_rect.width.min(card_rect.height) / 3).clamp(1, px(64));
                let glyph = Rect {
                    x: card_rect.x + (card_rect.width as i32 - big as i32) / 2,
                    y: card_rect.y + (card_rect.height as i32 - big as i32) / 2,
                    width: big,
                    height: big,
                };
                let key = hash(&(card.app_id.as_str(), big, tokens.text, tokens.accent));
                painter.patch(glyph, key, &mut |canvas, dx, dy| {
                    icon::app_glyph(
                        canvas,
                        glyph.x + dx,
                        glyph.y + dy,
                        big,
                        &card.app_id,
                        &tokens,
                    );
                });
            } else {
                painter.scaled(
                    card_rect,
                    card.size,
                    &card.pixels,
                    true,
                    radius,
                    Some(tokens.window),
                );
            }
            painter.rounded_border(card_rect, radius, 1, tokens.edge);
            if card.ring {
                let gap = px(3);
                let ring = Rect {
                    x: card_rect.x - gap as i32,
                    y: card_rect.y - gap as i32,
                    width: card_rect.width + 2 * gap,
                    height: card_rect.height + 2 * gap,
                };
                painter.rounded_border(ring, radius + gap, px(2).max(1), tokens.accent);
            }
            let glyph = Rect {
                x: card_rect.x + px(4) as i32,
                y: label_y,
                width: glyph_size,
                height: glyph_size,
            };
            let key = hash(&(card.app_id.as_str(), glyph_size, tokens.text, tokens.accent));
            painter.patch(glyph, key, &mut |canvas, dx, dy| {
                icon::app_glyph(
                    canvas,
                    glyph.x + dx,
                    glyph.y + dy,
                    glyph_size,
                    &card.app_id,
                    &tokens,
                );
            });
        }
    }
}

fn osd_pill_damage(pill: Rect) -> Rect {
    const PAD: u32 = 36;
    Rect {
        x: pill.x - PAD as i32,
        y: pill.y - PAD as i32,
        width: pill.width.saturating_add(PAD * 2),
        height: pill.height.saturating_add(PAD * 2 + 12),
    }
}

/// Whether glass in `region` must blur live because a window, panel, or
/// popup lies underneath. The wallpaper and the desktop-icon layer (icons
/// and labels drawn straight on the wallpaper) use the cached wallpaper
/// blur: per the spec, live blur is only for windows underneath.
fn has_non_wallpaper_underneath(
    layers: &[SurfaceLayer],
    layer_idx: usize,
    region: Rect,
    scale_120: u32,
) -> bool {
    layers[..layer_idx].iter().any(|under| {
        !matches!(under.kind, LayerKind::Wallpaper | LayerKind::Desktop)
            && layer_damage_scaled(under, scale_120)
                .intersect(region)
                .is_some()
    })
}

/// The parts of `region` that none of `above` covers. A window with
/// server chrome covers its whole frame; any other layer its buffer.
fn uncovered(above: &[SurfaceLayer], region: Rect, scale_120: u32) -> Vec<Rect> {
    let mut visible = vec![region];
    for layer in above {
        if matches!(layer.kind, LayerKind::Wallpaper | LayerKind::Desktop) {
            continue;
        }
        let cover = match &layer.decoration {
            Some(metadata) if layer.kind == LayerKind::Application && metadata.has_chrome() => {
                DecorationLayout::for_window_scaled(
                    layer_rect(layer),
                    WindowState {
                        maximized: metadata.maximized,
                        tiled: metadata.tiled,
                        ..WindowState::FLOATING
                    },
                    scale_120,
                )
                .frame
            }
            _ => layer_rect(layer),
        };
        visible = visible
            .into_iter()
            .flat_map(|piece| match piece.intersect(cover) {
                Some(hole) => subtract(piece, hole),
                None => vec![piece],
            })
            .collect();
        if visible.is_empty() {
            break;
        }
    }
    visible
}

fn layer_rect(layer: &SurfaceLayer) -> Rect {
    Rect {
        x: layer.x,
        y: layer.y,
        width: layer.width,
        height: layer.height,
    }
}

/// Server-side window chrome drawn beneath the client buffer: shadow, the
/// frosted 30 px title bar with a 16 px app glyph at x=10, a 1 px bottom edge
/// divider, and the 40×30 Windows-style controls on the right.
/// Brightness changes smaller than this keep the current theme: clients
/// would repaint every surface for a difference nobody can see (for example
/// a preset's nominal luma versus the blurred cache's measurement).
const THEME_LUMA_STEP: f32 = 0.02;

fn settle_luma(current: Option<f32>, measured: f32) -> f32 {
    match current {
        Some(current) if (current - measured).abs() < THEME_LUMA_STEP => current,
        _ => measured,
    }
}

/// A window shadow everywhere in the clip except `hole`, which the layer
/// paints over completely afterwards. Shadow pixels depend only on their
/// position, so the clipped pieces draw exactly what one call would.
fn shadow_around(
    painter: &mut Painter<'_>,
    hole: Option<Rect>,
    rect: Rect,
    radius: u32,
    blur: u32,
    offset: (i32, i32),
    color: u32,
) {
    let clip = painter.clip();
    let Some(hole) = hole.and_then(|hole| hole.intersect(clip)) else {
        painter.shadow(rect, radius, blur, offset, color);
        return;
    };
    for piece in subtract(clip, hole) {
        painter.set_clip(piece);
        painter.shadow(rect, radius, blur, offset, color);
    }
    painter.set_clip(clip);
}

/// The part of a rounded rectangle certainly at full coverage, whatever
/// its corners: `rect` inset by its largest radius on every side.
fn solid_interior(rect: Rect, radii: CornerRadii) -> Option<Rect> {
    let inset = radii
        .top_left
        .max(radii.top_right)
        .max(radii.bottom_right)
        .max(radii.bottom_left)
        .max(0.0)
        .ceil() as u32;
    (rect.width > inset * 2 && rect.height > inset * 2).then(|| Rect {
        x: rect.x + inset as i32,
        y: rect.y + inset as i32,
        width: rect.width - inset * 2,
        height: rect.height - inset * 2,
    })
}

/// Joins rectangles that share a whole edge, so a cover made of adjacent
/// glass regions (a sidebar beside a page) counts as one.
fn merge_adjacent(rects: &mut Vec<Rect>) {
    let joined = |a: Rect, b: Rect| {
        if a.y == b.y && a.height == b.height && a.x + a.width as i32 == b.x {
            Some(Rect {
                width: a.width + b.width,
                ..a
            })
        } else if a.x == b.x && a.width == b.width && a.y + a.height as i32 == b.y {
            Some(Rect {
                height: a.height + b.height,
                ..a
            })
        } else {
            None
        }
    };
    'merging: loop {
        for i in 0..rects.len() {
            for j in 0..rects.len() {
                if i != j
                    && let Some(merged) = joined(rects[i], rects[j])
                {
                    rects[i] = merged;
                    rects.swap_remove(j);
                    continue 'merging;
                }
            }
        }
        return;
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "independent drawing inputs; a struct would be built only to be taken apart"
)]
fn draw_window_chrome(
    painter: &mut Painter<'_>,
    cover: Option<Rect>,
    tokens: &Tokens,
    decoration: &DecorationLayout,
    metadata: &DecorationMetadata,
    radius: u32,
    blur: Option<u32>,
    cache: &mut BlurCache,
    glass_cache: &mut GlassCache,
    titlebar_under: bool,
    has_onyx_glass: bool,
    scale_120: u32,
) {
    if !metadata.maximized {
        // Focused floating windows get the full shadow; tiled or unfocused windows get ambient shadow.
        let shadow = if metadata.focused && !metadata.tiled {
            tokens.shadow
        } else {
            crystal_renderer::rgba(tokens.shadow & 0xff_ffff, (tokens.shadow >> 24) / 2)
        };
        shadow_around(
            painter,
            cover,
            decoration.frame,
            radius,
            scale_u32_120(SHADOW_BLUR, scale_120),
            (0, scale_i32_120(SHADOW_OFFSET, scale_120)),
            shadow,
        );
    }
    let titlebar = decoration.titlebar;
    if let Some(blur_radius) = blur {
        let mask = Mask::Rounded {
            top: radius,
            bottom: 0,
        };
        if !titlebar_under && glass_cache.is_valid() {
            painter.glass_from_cache(titlebar, mask, glass_cache);
        } else {
            painter.glass_live(titlebar, blur_radius, mask, cache);
        }
    }
    let tint = if has_onyx_glass {
        tokens.window_onyx
    } else {
        tokens.window_glass
    };
    // Everything else in the title bar is drawn once per look and reused.
    let key = hash(&(
        (titlebar.width, titlebar.height, radius, tint, scale_120),
        (
            tokens.rim,
            tokens.edge,
            tokens.text,
            tokens.text_2,
            tokens.hover,
            tokens.close_hover,
        ),
        (
            metadata.app_id.as_str(),
            metadata.hovered_control.map(|c| c as u8),
        ),
        (
            metadata.focused,
            metadata.maximized,
            metadata.tiled,
            has_onyx_glass,
        ),
        (
            decoration.frame.x - titlebar.x,
            decoration.frame.y - titlebar.y,
            decoration.frame.width,
            decoration.frame.height,
        ),
    ));
    painter.patch(titlebar, key, &mut |canvas, dx, dy| {
        draw_titlebar(
            canvas,
            (dx, dy),
            tokens,
            decoration,
            metadata,
            radius,
            tint,
            has_onyx_glass,
            scale_120,
        );
    });
}

/// The title bar's tint, rim, edge, app glyph, and controls, offset by
/// `(dx, dy)` and limited to the canvas clip.
#[expect(
    clippy::too_many_arguments,
    reason = "independent drawing inputs; a struct would be built only to be taken apart"
)]
fn draw_titlebar(
    canvas: &mut Canvas<'_>,
    (dx, dy): (i32, i32),
    tokens: &Tokens,
    decoration: &DecorationLayout,
    metadata: &DecorationMetadata,
    radius: u32,
    tint: u32,
    has_onyx_glass: bool,
    scale_120: u32,
) {
    let shift = |rect: Rect| Rect {
        x: rect.x + dx,
        y: rect.y + dy,
        ..rect
    };
    let titlebar = shift(decoration.titlebar);
    let tint_rect = Rect {
        height: titlebar.height + radius,
        ..titlebar
    };
    canvas.rounded_fill(tint_rect, radius, tint);
    if radius > 0 {
        canvas.inner_stroke(
            shift(decoration.frame),
            CornerRadii::uniform(radius as f32),
            InnerStroke::Top,
            tokens.rim,
        );
    }
    if !has_onyx_glass {
        let edge_h = scale_u32_120(1, scale_120).max(1);
        canvas.blend(
            Rect {
                x: titlebar.x,
                y: titlebar.y + titlebar.height as i32 - edge_h as i32,
                width: titlebar.width,
                height: edge_h,
            },
            tokens.edge,
        );
    }
    let icon_size = scale_u32_120(16, scale_120).max(1);
    let glyph_x = titlebar.x + scale_i32_120(10, scale_120);
    let glyph_y = titlebar.y
        + (scale_i32_120(Theme::TITLEBAR_HEIGHT as i32, scale_120) - icon_size as i32) / 2;
    match &metadata.icon {
        Some(pixels) if pixels.len() == 16 * 16 => {
            if icon_size == 16 {
                canvas.blit_argb(glyph_x, glyph_y, 16, 16, pixels);
            } else {
                canvas.blit_scaled(
                    glyph_x,
                    glyph_y,
                    icon_size,
                    icon_size,
                    16,
                    16,
                    pixels,
                    true,
                    0,
                    crystal_renderer::RoundCorners::All,
                    None,
                );
            }
        }
        _ => icon::app_glyph(
            canvas,
            glyph_x,
            glyph_y,
            icon_size,
            &metadata.app_id,
            tokens,
        ),
    }

    let controls: &[(Rect, DecorationControl)] = if metadata.tiled {
        &[(decoration.close, DecorationControl::Close)]
    } else {
        &[
            (decoration.minimize, DecorationControl::Minimize),
            (decoration.maximize, DecorationControl::Maximize),
            (decoration.close, DecorationControl::Close),
        ]
    };
    let glyph = scale_u32_120(12, scale_120).max(1);
    for &(rect, control) in controls {
        let rect = shift(rect);
        let hovered = metadata.hovered_control == Some(control);
        if hovered {
            let fill = if control == DecorationControl::Close {
                tokens.close_hover
            } else {
                tokens.hover
            };
            if control == DecorationControl::Close && radius > 0 {
                canvas.rounded_fill_corners(
                    rect,
                    CornerRadii::new(0.0, radius as f32, 0.0, 0.0),
                    fill,
                );
            } else {
                canvas.blend(rect, fill);
            }
        }
        let color = if hovered && control == DecorationControl::Close {
            0xffff_ffff
        } else if metadata.focused || hovered {
            tokens.text
        } else {
            tokens.text_2
        };
        let gx = rect.x + (rect.width.saturating_sub(glyph)) as i32 / 2;
        let gy = rect.y + (rect.height as i32 - glyph as i32) / 2;
        match control {
            DecorationControl::Minimize => icon::minimize(canvas, gx, gy, glyph, color),
            DecorationControl::Maximize if metadata.maximized => {
                icon::restore(canvas, gx, gy, glyph, color);
            }
            DecorationControl::Maximize => icon::maximize(canvas, gx, gy, glyph, color),
            DecorationControl::Close => icon::close(canvas, gx, gy, glyph, color),
        }
    }
}

const SHADOW_BLUR: u32 = 24;
const SHADOW_OFFSET: i32 = 8;

/// Grows damage so every live blur region it touches is redrawn far enough
/// around the change, since a blur samples everything beneath it. A region
/// for which `partial` holds (the software canvas keeps its blur) grows by
/// the blur's reach around the change ([`BlurCache::live_area`]) and lies
/// in one damage rectangle aligned to its grid; any other is recomposed
/// whole.
fn expand_for_blur(
    damage: Vec<Rect>,
    regions: &[Rect],
    width: u32,
    height: u32,
    radius: u32,
    partial: impl Fn(Rect) -> bool,
) -> Vec<Rect> {
    let bounds = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let regions = regions
        .iter()
        .filter_map(|region| region.intersect(bounds))
        .map(|region| (region, partial(region)))
        .collect::<Vec<_>>();
    if regions.is_empty() {
        return damage;
    }
    // What each region must redraw: around the damage beneath it and the
    // redrawn parts of other glass, until nothing grows.
    let mut wants: Vec<Option<Rect>> = vec![None; regions.len()];
    loop {
        let mut grown = false;
        for (index, &(region, partial)) in regions.iter().enumerate() {
            let others = wants
                .iter()
                .enumerate()
                .filter(|(other, _)| *other != index)
                .filter_map(|(_, want)| *want);
            let Some(changed) = damage
                .iter()
                .copied()
                .chain(others)
                .filter_map(|rect| rect.intersect(region))
                .reduce(union_rect)
            else {
                continue;
            };
            let want = if partial {
                BlurCache::live_area(region, radius, changed).unwrap_or(region)
            } else {
                region
            };
            let merged = wants[index].map_or(want, |old| union_rect(old, want));
            if wants[index] != Some(merged) {
                wants[index] = Some(merged);
                grown = true;
            }
        }
        if !grown {
            break;
        }
    }
    let mut damage = coalesce_damage(
        damage
            .into_iter()
            .chain(wants.into_iter().flatten())
            .collect(),
        width,
        height,
    );
    // Merging can reach into a region from elsewhere: such a piece is
    // aligned to the region's grid, or the region is recomposed whole.
    loop {
        let mut extra = Vec::new();
        for &(region, partial) in &regions {
            for rect in &damage {
                let Some(inside) = rect.intersect(region) else {
                    continue;
                };
                let need = if partial {
                    BlurCache::align_live(region, radius, inside).unwrap_or(region)
                } else {
                    region
                };
                if !contains(*rect, need) {
                    extra.push(need);
                }
            }
        }
        if extra.is_empty() {
            return damage;
        }
        damage.extend(extra);
        damage = coalesce_damage(damage, width, height);
    }
}

/// `outer` minus `inner` (which lies inside it) as up to four rectangles.
fn subtract(outer: Rect, inner: Rect) -> Vec<Rect> {
    let (ox1, oy1) = (outer.x + outer.width as i32, outer.y + outer.height as i32);
    let (ix1, iy1) = (inner.x + inner.width as i32, inner.y + inner.height as i32);
    [
        Rect {
            x: outer.x,
            y: outer.y,
            width: outer.width,
            height: (inner.y - outer.y) as u32,
        },
        Rect {
            x: outer.x,
            y: iy1,
            width: outer.width,
            height: (oy1 - iy1) as u32,
        },
        Rect {
            x: outer.x,
            y: inner.y,
            width: (inner.x - outer.x) as u32,
            height: inner.height,
        },
        Rect {
            x: ix1,
            y: inner.y,
            width: (ox1 - ix1) as u32,
            height: inner.height,
        },
    ]
    .into_iter()
    .filter(|piece| piece.width > 0 && piece.height > 0)
    .collect()
}

fn contains(outer: Rect, inner: Rect) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x + inner.width as i32 <= outer.x + outer.width as i32
        && inner.y + inner.height as i32 <= outer.y + outer.height as i32
}

/// Everything but the pixels matches, so a pixel change damages only the
/// client's damage rectangles. Scaled layers resample the whole buffer.
fn same_placement(left: &SurfaceLayer, right: &SurfaceLayer) -> bool {
    left.client_id == right.client_id
        && left.surface_id == right.surface_id
        && left.x == right.x
        && left.y == right.y
        && left.width == right.width
        && left.height == right.height
        && left.kind == right.kind
        && left.argb == right.argb
        && left.decoration == right.decoration
        && left.glass_regions == right.glass_regions
        && left.buffer_size == right.buffer_size
        && left.color == right.color
        && left.alpha_multiplier == right.alpha_multiplier
        && !left.scale_buffer
        && !right.scale_buffer
        && !left.decoration.as_ref().is_some_and(|d| d.scaled)
        && left
            .decoration
            .as_ref()
            .is_none_or(|d| d.buffer_size == Some((left.width, left.height)))
}

fn same_pixels(left: &SurfaceLayer, right: &SurfaceLayer) -> bool {
    Arc::ptr_eq(&left.pixels, &right.pixels)
        || (left.history == right.history
            && left.history.commit > 0
            && (left.pixels.is_empty() || right.pixels.is_empty()))
}

fn same_layer(left: &SurfaceLayer, right: &SurfaceLayer) -> bool {
    left.client_id == right.client_id
        && left.surface_id == right.surface_id
        && left.x == right.x
        && left.y == right.y
        && left.width == right.width
        && left.height == right.height
        && left.kind == right.kind
        && left.argb == right.argb
        && left.decoration == right.decoration
        && left.glass_regions == right.glass_regions
        && left.buffer_size == right.buffer_size
        && left.scale_buffer == right.scale_buffer
        && left.color == right.color
        && left.alpha_multiplier == right.alpha_multiplier
        && same_pixels(left, right)
        // GPU buffers share empty pixels; a commit changes the history.
        && left.dmabuf.as_ref().map(Arc::as_ptr) == right.dmabuf.as_ref().map(Arc::as_ptr)
        && left.history == right.history
}

#[inline]
fn scale_u32_120(v: u32, scale_120: u32) -> u32 {
    if scale_120 <= 120 {
        v
    } else {
        ((u64::from(v) * u64::from(scale_120) + 60) / 120) as u32
    }
}

#[inline]
fn scale_i32_120(v: i32, scale_120: u32) -> i32 {
    if scale_120 <= 120 {
        v
    } else {
        let sign = if v < 0 { -1 } else { 1 };
        let mag = scale_u32_120(v.unsigned_abs(), scale_120) as i32;
        sign * mag
    }
}

/// Everything a layer draws: application layers add the decoration frame
/// (1px border, title bar) and the soft shadow around it.
pub fn layer_damage(layer: &SurfaceLayer) -> Rect {
    layer_damage_scaled(layer, 120)
}

/// Like [`layer_damage`], scaled for `scale_120` (`120` = 1.0×).
pub fn layer_damage_scaled(layer: &SurfaceLayer, scale_120: u32) -> Rect {
    if layer.kind == LayerKind::Application {
        let base = if let Some(decoration) = &layer.decoration {
            if decoration.scaled {
                let blur = scale_u32_120(40, scale_120);
                let offset_y = scale_i32_120(18, scale_120);
                return Rect {
                    x: layer.x - blur as i32,
                    y: layer.y - (blur as i32 - offset_y),
                    width: layer.width.saturating_add(blur * 2),
                    height: layer.height.saturating_add(blur * 2),
                };
            }
            if decoration.has_bare_shadow() {
                let side = scale_u32_120(1 + SHADOW_BLUR + 1, scale_120);
                let shadow_offset = scale_u32_120(SHADOW_OFFSET as u32, scale_120);
                Rect {
                    x: layer.x - side as i32,
                    y: layer.y - side as i32,
                    width: layer.width.saturating_add(side * 2),
                    height: layer.height.saturating_add(side * 2 + shadow_offset),
                }
            } else if !decoration.has_chrome() {
                layer_rect(layer)
            } else {
                let side = scale_u32_120(1 + SHADOW_BLUR + 1, scale_120);
                let top = scale_u32_120(Theme::TITLEBAR_HEIGHT, scale_120) + side;
                let bottom = side + scale_u32_120(SHADOW_OFFSET as u32, scale_120);
                Rect {
                    x: layer.x - side as i32,
                    y: layer.y - top as i32,
                    width: layer.width.saturating_add(side * 2),
                    height: layer.height.saturating_add(top + bottom),
                }
            }
        } else {
            let side = scale_u32_120(1 + SHADOW_BLUR + 1, scale_120);
            let top = scale_u32_120(Theme::TITLEBAR_HEIGHT, scale_120) + side;
            let bottom = side + scale_u32_120(SHADOW_OFFSET as u32, scale_120);
            Rect {
                x: layer.x - side as i32,
                y: layer.y - top as i32,
                width: layer.width.saturating_add(side * 2),
                height: layer.height.saturating_add(top + bottom),
            }
        };
        if let Some(decoration) = &layer.decoration
            && decoration.jelly.is_active()
        {
            let (pad_l, pad_r, pad_t, pad_b) = decoration.jelly.damage_padding();
            return Rect {
                x: base.x - pad_l as i32,
                y: base.y - pad_t as i32,
                width: base.width.saturating_add(pad_l + pad_r),
                height: base.height.saturating_add(pad_t + pad_b),
            };
        }
        base
    } else {
        layer_rect(layer)
    }
}

/// Clips `damage` to the output and merges it like the apps do
/// ([`crystal_renderer::DamageList`]). Uncapped: collapsing a frame's damage
/// into one bounding rectangle could recompose most of the output.
fn coalesce_damage(damage: Vec<Rect>, width: u32, height: u32) -> Vec<Rect> {
    let bounds = Rect {
        x: 0,
        y: 0,
        width,
        height,
    };
    let mut merged = crystal_renderer::DamageList::<{ usize::MAX }>::new();
    merged.extend(damage.into_iter().filter_map(|rect| rect.intersect(bounds)));
    merged.into_vec()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum InputEvent {
    PointerMotion {
        x: f64,
        y: f64,
    },
    /// How far the pointing device moved, before the pointer was clamped to
    /// the output: `(dx, dy)` with pointer speed applied, `unaccel` without.
    /// Sent with each move, and alone while the pointer is locked
    /// ([`Backend::set_pointer_locked`]). Feeds `zwp_relative_pointer_v1`.
    PointerDelta {
        dx: f64,
        dy: f64,
        unaccel_dx: f64,
        unaccel_dy: f64,
    },
    PointerButton {
        button: u32,
        pressed: bool,
    },
    PointerAxis {
        axis: u32,
        value: f64,
        source: ScrollSource,
        /// Wheel clicks in 120ths (`wl_pointer.axis_value120`); 0 when the
        /// source is not a wheel.
        v120: i32,
        /// Natural scrolling: content follows the fingers, so the value is
        /// the opposite of the physical direction.
        inverted: bool,
    },
    /// Finger or continuous scrolling on `axis` ended (`wl_pointer.axis_stop`).
    PointerAxisStop {
        axis: u32,
    },
    /// A touchpad gesture (`zwp_pointer_gestures_v1`), its deltas in
    /// output pixels like [`Self::PointerDelta`].
    Gesture(crystal_sys::input::Gesture),
    /// A touchscreen contact, in output pixels like [`Self::PointerMotion`].
    TouchDown {
        id: i32,
        x: f64,
        y: f64,
    },
    TouchMotion {
        id: i32,
        x: f64,
        y: f64,
    },
    TouchUp {
        id: i32,
    },
    /// The touch events since the last frame belong together.
    TouchFrame,
    /// A drawing tablet or tool (`zwp_tablet_manager_v2`), its position in
    /// output pixels like [`Self::PointerMotion`].
    Tablet(crystal_sys::input::TabletEvent),
    /// Every contact was cancelled.
    TouchCancel,
    Key {
        key: u32,
        pressed: bool,
    },
    Modifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
    RepeatInfo {
        rate: i32,
        delay_ms: i32,
    },
    Focus(bool),
    Close,
}

/// A client's own pointer image (`wl_pointer.set_cursor` with a surface).
#[derive(Clone, Debug, PartialEq)]
pub struct ClientCursor {
    /// Premultiplied ARGB, `width` × `height` buffer pixels.
    pub pixels: Arc<[u32]>,
    pub width: u32,
    pub height: u32,
    /// Buffer pixels per logical pixel (`wl_surface.set_buffer_scale`).
    pub scale: u32,
    /// The hotspot in logical pixels from the image's top left.
    pub hotspot: (i32, i32),
    /// Bumped on every new image or hotspot.
    pub generation: u64,
}

impl ClientCursor {
    /// The image size and hotspot in output pixels at `scale` (output
    /// pixels per logical pixel).
    pub fn placed(&self, scale: f32) -> ((u32, u32), (i32, i32)) {
        let factor = scale / self.scale.max(1) as f32;
        let size = (
            ((self.width as f32 * factor).round() as u32).max(1),
            ((self.height as f32 * factor).round() as u32).max(1),
        );
        let hotspot = (
            (self.hotspot.0 as f32 * scale).round() as i32,
            (self.hotspot.1 as f32 * scale).round() as i32,
        );
        (size, hotspot)
    }
}

/// What the Caps Lock key does (Refract › Keyboard).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CapsLockKey {
    #[default]
    CapsLock,
    Escape,
    Control,
}

/// Keyboard and pointer aids (Refract › Accessibility).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MotorSettings {
    /// A tapped modifier holds until the next key or click.
    pub sticky_keys: bool,
    /// Keys count only once held this long.
    pub slow_keys: Option<Duration>,
    /// A key pressed again this soon after its release is ignored.
    pub bounce_keys: Option<Duration>,
    /// The number pad moves and clicks the pointer while Num Lock is off.
    pub mouse_keys: bool,
    /// The pointer clicks after resting this long.
    pub dwell_click: Option<Duration>,
}

/// The user's keyboard and pointer preferences, for backends that read
/// input devices themselves. Backends fed by a host (nested) ignore them.
#[derive(Clone, Debug, PartialEq)]
pub struct InputSettings {
    /// Comma-separated XKB layouts (e.g. `"us"`, `"gb"`, `"de"`, `"us,ru"`).
    pub layout: String,
    /// Comma-separated XKB variants aligned with `layout` (e.g. `"intl"`, `"dvorak"`).
    pub variant: String,
    /// Comma-separated XKB options (e.g. `"compose:ralt,grp:alt_shift_toggle"`).
    pub options: String,
    /// Optional XKB keyboard model (empty = default `pc105`).
    pub model: String,
    pub caps_lock: CapsLockKey,
    /// Pointer motion multiplier (1.0 is the built-in speed).
    pub pointer_speed: f64,
    /// Wheel and two-finger scrolling move content with the fingers.
    pub natural_scroll: bool,
    /// Two-finger touchpad scrolling gesture.
    pub two_finger_scroll: bool,
    pub tap_to_click: bool,
    /// Two- and three-finger clicks on a clickpad press the right and middle
    /// buttons instead of using the bottom button areas.
    pub clickfinger: bool,
    pub motor: MotorSettings,
}

impl Default for InputSettings {
    fn default() -> Self {
        Self {
            layout: "us".into(),
            variant: String::new(),
            options: String::new(),
            model: String::new(),
            caps_lock: CapsLockKey::CapsLock,
            pointer_speed: 1.0,
            natural_scroll: false,
            two_finger_scroll: false,
            tap_to_click: true,
            clickfinger: false,
            motor: MotorSettings::default(),
        }
    }
}

/// An XKB keymap the backend provides for clients (`wl_keyboard.keymap`).
#[derive(Debug)]
pub struct Keymap {
    pub format: u32,
    pub fd: OwnedFd,
    pub size: u32,
}

/// The output and input contract shared by every backend. The compositor
/// core never branches on which backend it drives.
///
/// The compositor loop is event driven: it asks for [`Backend::wait_fds`],
/// sleeps in one `poll` together with its own descriptors, then drains
/// [`Backend::poll_event`]. No backend may busy-poll.
/// A compositor backend: the displays it drives and the input it reads.
///
/// A backend may drive several displays (heads). The per-display methods
/// (`size`, `framebuffer`, `painter`, `present`, `frame_pending`,
/// `take_shown_frame`, `output_active`, the cursor plane, scan-out,
/// presentation, and colour info) address the head chosen last with
/// [`Self::select_head`], the primary (`0`) until then. Input, idle, and
/// configuration are seat-wide.
pub trait Backend {
    /// Every display, the primary first. One display by default.
    fn heads(&self) -> Vec<crate::outputs::HeadInfo> {
        vec![crate::outputs::HeadInfo {
            refresh_mhz: self.refresh_mhz(),
            ..crate::outputs::HeadInfo::sized("Crystal-0", self.size())
        }]
    }
    /// Makes the display named `name` the primary while it is connected;
    /// `None` returns to the backend's own choice (a built-in panel).
    /// Reported by [`Self::take_heads_changed`] when the order changed.
    fn set_main_display(&mut self, _name: Option<&str>) {}
    /// The primary's name, as in [`Self::heads`].
    fn primary_name(&self) -> &str {
        "Crystal-0"
    }
    /// Points the per-display methods at head `head` (an index into
    /// [`Self::heads`]). Single-display backends ignore it.
    fn select_head(&mut self, _head: usize) {}
    /// Displays were connected, disconnected, or changed mode since the
    /// last call: [`Self::heads`] lists them anew.
    fn take_heads_changed(&mut self) -> bool {
        false
    }
    /// Where every head shows the desktop, in desktop units (logical
    /// coordinates times the primary's scale), in [`Self::heads`] order:
    /// pointer motion keeps to their union, and each head's cursor plane
    /// shows only while the pointer is on it.
    fn set_head_rects(&mut self, _rects: &[Rect]) {}
    fn size(&self) -> (u32, u32);
    fn resize(&mut self, width: u32, height: u32) -> io::Result<()>;
    fn framebuffer(&mut self) -> &mut [u32];
    /// The renderer for the next frame: the software canvas over
    /// [`Self::framebuffer`] unless the backend composes on the GPU.
    fn painter(&mut self) -> Painter<'_> {
        let (width, height) = self.size();
        Painter::Software(Canvas::new(self.framebuffer(), width, height))
    }
    /// Whether the GPU backend already holds an uploaded texture for
    /// `(client, surface)` at `history`, so its CPU pixels may be released.
    fn has_uploaded_surface(&self, _client: u64, _surface: u32, _history: &DamageHistory) -> bool {
        false
    }
    /// Whether the renderer can draw `pixels` from what it holds for
    /// `(client, surface)`.
    fn can_patch_surface(&self, _client: u64, _surface: u32, _pixels: &PatchedPixels) -> bool {
        false
    }
    /// Reads back the pixels the primary's GPU renderer holds for
    /// `(client, surface)` (blocking): for a head connected after the CPU
    /// copy was released. `None` without a GPU renderer or such a texture.
    fn read_uploaded_surface(&mut self, _client: u64, _surface: u32) -> Option<Vec<u32>> {
        None
    }
    /// Releases upload buffers a GPU backend no longer needs, and returns
    /// when to call this again (`None`: nothing is held).
    fn trim_uploads(&mut self, _now: Instant) -> Option<Instant> {
        None
    }
    /// The painter could not start a frame. A GPU backend falls back to
    /// software rendering and returns `Ok`; the frame is then redrawn.
    fn renderer_failed(&mut self, error: io::Error) -> io::Result<()> {
        Err(error)
    }
    /// The backend lost what it showed (renderer switch, dropped frame), so
    /// the next frame must be drawn in full.
    fn needs_full_redraw(&mut self) -> bool {
        false
    }
    /// Previous-frame damage rectangles that a double-buffered direct-scanout
    /// software back buffer still needs to catch up on before flipping.
    fn back_buffer_damage(&self) -> &[Rect] {
        &[]
    }
    /// How frames from now on are presented. Called before each frame.
    fn set_presentation(&mut self, _presentation: Presentation) {}
    /// The refresh rate in mHz.
    fn refresh_mhz(&self) -> u32 {
        60_000
    }
    /// The (fourcc, modifier) pairs [`Self::try_direct_scanout`] can take.
    fn scanout_formats(&self) -> &[(u32, u64)] {
        &[]
    }
    /// Scans out a full-screen opaque client dma-buf directly on the
    /// display, skipping composition. Returning `false` falls back to
    /// normal composition for this frame.
    fn try_direct_scanout(
        &mut self,
        _buffer: &Arc<ClientBuffer>,
        _timestamp: Duration,
    ) -> io::Result<bool> {
        Ok(false)
    }
    fn present(&mut self, damage: &[Rect], timestamp: Duration) -> io::Result<()>;
    /// Returns the next queued event without blocking.
    fn poll_event(&mut self) -> io::Result<Option<InputEvent>>;
    /// Descriptors whose readability means `poll_event` has work.
    fn wait_fds(&self) -> Vec<BorrowedFd<'_>> {
        Vec::new()
    }
    /// Longest the caller may sleep before calling `poll_event` again even
    /// without descriptor activity (for example an idle-blank deadline).
    fn wake_timeout(&self) -> Option<Duration> {
        None
    }
    /// Work is already buffered in user space, so the caller must not sleep.
    fn has_buffered_work(&self) -> bool {
        false
    }
    /// The last presented frame has not reached the screen yet. Rendering
    /// waits for it, pacing the compositor to the display.
    /// The frame `present` queued last, once it reached the screen; taken
    /// once. `None` from a backend without flip events: the caller stamps
    /// the frame itself when [`Self::frame_pending`] ends.
    fn take_shown_frame(&mut self) -> Option<PresentedFrame> {
        None
    }

    fn frame_pending(&self) -> bool {
        false
    }
    /// The output is off (blanked, or its session is inactive), so frames
    /// would be wasted.
    fn output_active(&self) -> bool {
        true
    }
    /// A keymap for clients, once available.
    fn take_keymap(&mut self) -> Option<Keymap> {
        None
    }
    /// Applies keyboard and pointer preferences (a new layout arrives
    /// through [`Self::take_keymap`]).
    fn configure_input(&mut self, _settings: &InputSettings) {}
    /// Switches the active XKB layout group on direct backends.
    fn set_keyboard_group(&mut self, _group: u32) {}
    /// Number of layout groups compiled into the active XKB keymap.
    fn num_keyboard_layouts(&self) -> u32 {
        1
    }
    /// Turns the output off after `timeout` without input; `None` never.
    fn set_idle_blank(&mut self, _timeout: Option<Duration>) {}
    /// Reports [`Self::take_idle_lock`] after `timeout` without input,
    /// counted like [`Self::set_idle_blank`]; `None` never. Backends that
    /// do not see the user's input (nested, headless) never report it.
    fn set_idle_lock(&mut self, _timeout: Option<Duration>) {}
    /// The idle lock delay passed since the last input (once per idle
    /// period).
    fn take_idle_lock(&mut self) -> bool {
        false
    }
    /// The session just locked. A display that is off (blanked, another
    /// VT) must not show its last frame again: it stays dark until the
    /// next frame is drawn.
    fn conceal(&mut self) {}
    /// Applies Night Light, the display's calibration, and HDR. Backends
    /// that cannot (nested, headless) ignore it: the host does its own.
    fn set_color(&mut self, _color: &OutputColor) {}
    /// The display applies [`OutputColor::filter`] itself, to everything it
    /// shows, so frames need no filtering.
    fn filters_color(&self) -> bool {
        false
    }
    /// What the output can show and is showing.
    fn color_info(&self) -> OutputColorInfo {
        OutputColorInfo::default()
    }
    /// What display `head` (in [`Self::heads`] order) can show and is
    /// showing; the primary is `0`.
    fn head_color_info(&self, head: usize) -> OutputColorInfo {
        if head == 0 {
            self.color_info()
        } else {
            OutputColorInfo::default()
        }
    }
    /// Whether the backend is a window on a host desktop, which then keeps
    /// F11 (its fullscreen) and F12 (the debug overlay) for itself. On
    /// every other backend both keys go to apps (browsers' fullscreen and
    /// developer tools, Opal's fullscreen).
    fn owns_window_keys(&self) -> bool {
        false
    }
    fn toggle_fullscreen(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn scale(&self) -> u32 {
        1
    }
    /// Fractional output scale in 1/120ths (`120` = 1.0×).
    fn scale_120(&self) -> u32 {
        self.scale().max(1) * 120
    }
    /// The image size of a hardware cursor plane, when the backend shows
    /// the pointer itself. Pointer motion then moves the plane and redraws
    /// nothing; `None` means the compositor draws the cursor into frames.
    fn cursor_plane(&self) -> Option<(u32, u32)> {
        None
    }
    /// Sets the cursor plane image: premultiplied ARGB of the size
    /// [`Self::cursor_plane`] reported, with the pointer at `hotspot`.
    fn set_cursor_image(&mut self, _pixels: &[u32], _hotspot: (i32, i32)) -> io::Result<()> {
        Ok(())
    }
    /// Moves the cursor plane so its hotspot lies at `(x, y)`.
    fn move_cursor(&mut self, _x: i32, _y: i32) {}
    /// A client locked the pointer (`zwp_locked_pointer_v1`): the pointer
    /// stays where it is and device motion arrives only as
    /// [`InputEvent::PointerDelta`]. Backends fed by a host ignore it.
    fn set_pointer_locked(&mut self, _locked: bool) {}
    /// A client confined the pointer (`zwp_confined_pointer_v1`): device
    /// motion keeps it inside these rectangles, in output pixels
    /// ([`confine_point`]). `None` frees it. Backends fed by a host ignore it.
    fn set_pointer_confinement(&mut self, _region: Option<Arc<[Rect]>>) {}
    /// Moves the pointer to `(x, y)` output pixels: where a client that
    /// locked it said its own cursor was (`set_cursor_position_hint`) when
    /// the lock ends. Backends fed by a host ignore it.
    fn warp_pointer(&mut self, _x: f64, _y: f64) {}
    /// A touchscreen or tablet tool moved the pointer to `(x, y)`
    /// (output pixels): the next relative motion starts there.
    fn set_pointer_position(&mut self, _x: f64, _y: f64) {}
    /// A touchscreen is attached (`wl_seat` offers `wl_touch`).
    fn touch_available(&self) -> bool {
        false
    }
    /// A convertible 2-in-1 is currently folded into tablet mode
    /// (`LIBINPUT_SWITCH_TABLET_MODE`).
    fn tablet_mode(&self) -> bool {
        false
    }
    /// The device (`dev_t`) and (fourcc, modifier) pairs of client dma-bufs
    /// the painter can draw, while it can. `None`: clients use SHM.
    fn client_buffer_formats(&self) -> Option<(u64, &[(u32, u64)])> {
        None
    }
    /// Timeline syncobjs on a DRM descriptor the backend already holds,
    /// so explicit sync opens no node of its own. `None`: open one.
    fn syncobj_device(&self) -> Option<crystal_sys::drm::SyncobjDevice> {
        None
    }
    fn monotonic(&self) -> Duration;
    fn buffer_age(&self) -> u32 {
        0
    }
    /// How long the GPU took for the last frame it finished, from submit
    /// to completion (`--frame-stats`); `None` without a GPU renderer.
    fn gpu_time(&self) -> Option<Duration> {
        None
    }
}

pub struct HeadlessBackend {
    width: u32,
    height: u32,
    pixels: Vec<u32>,
    started: Instant,
    frames: u64,
    last_damage: Vec<Rect>,
}
impl HeadlessBackend {
    pub fn new(width: u32, height: u32) -> io::Result<Self> {
        validate_size(width, height)?;
        Ok(Self {
            width,
            height,
            pixels: vec![0; width as usize * height as usize],
            started: Instant::now(),
            frames: 0,
            last_damage: Vec::new(),
        })
    }
    pub fn frames(&self) -> u64 {
        self.frames
    }
    pub fn last_damage(&self) -> &[Rect] {
        &self.last_damage
    }
    pub fn capture_ppm(&self, path: &Path) -> io::Result<()> {
        write_ppm(path, &self.pixels, self.width, self.height)
    }
}

pub fn write_ppm(path: &Path, pixels: &[u32], width: u32, height: u32) -> io::Result<()> {
    use std::io::Write;
    // Buffered: one write per pixel was about a million system calls a
    // capture.
    let mut file = std::io::BufWriter::new(std::fs::File::create(path)?);
    write!(file, "P6\n{width} {height}\n255\n")?;
    for pixel in pixels {
        file.write_all(&[
            ((pixel >> 16) & 255) as u8,
            ((pixel >> 8) & 255) as u8,
            (pixel & 255) as u8,
        ])?;
    }
    file.flush()
}
impl Backend for HeadlessBackend {
    fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }
    fn resize(&mut self, w: u32, h: u32) -> io::Result<()> {
        validate_size(w, h)?;
        self.width = w;
        self.height = h;
        self.pixels.resize(w as usize * h as usize, 0);
        Ok(())
    }
    fn framebuffer(&mut self) -> &mut [u32] {
        &mut self.pixels
    }
    fn present(&mut self, damage: &[Rect], _: Duration) -> io::Result<()> {
        self.frames += 1;
        self.last_damage = damage.to_vec();
        Ok(())
    }
    fn poll_event(&mut self) -> io::Result<Option<InputEvent>> {
        Ok(None)
    }
    fn monotonic(&self) -> Duration {
        self.started.elapsed()
    }
}
fn validate_size(w: u32, h: u32) -> io::Result<()> {
    let len = (w as usize)
        .checked_mul(h as usize)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "output size overflow"))?;
    if w == 0 || h == 0 || len > 268_435_456 {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid output size",
        ))
    } else {
        Ok(())
    }
}

pub fn render_desktop<B: Backend>(backend: &mut B) -> io::Result<()> {
    let (w, h) = backend.size();
    DesktopState::new(w, h).render(backend).map(|_| ())
}

/// Pixel size of server-drawn window titles.
const TITLE_SIZE: u16 = 13;

/// A window title: `(x, y, text, max_width, color, visible)`.
type TitleLabel = (i32, i32, String, i32, u32, Vec<Rect>);
/// A switcher text: `(x, y, text, color, size, max_width)`, `x` `None`
/// when centred.
type SwitcherLabel = (Option<i32>, i32, String, u32, u16, i32);
/// A lock screen text: `(x, y, text, color, size)`, `x` `None` when
/// centred.
type LockLabel = (Option<i32>, i32, String, u32, u16);

/// The texts drawn over the composed frame.
#[derive(Default)]
struct Labels {
    titles: Vec<TitleLabel>,
    switcher: Vec<SwitcherLabel>,
    lock: Vec<LockLabel>,
}

/// `text` cut on a character boundary with an ellipsis so it measures at
/// most `width` pixels at `size`.
#[cfg(test)]
fn fit_text(font: &mut SoftwareFont, text: &str, size: u16, width: i32) -> String {
    let mut text = text.to_owned();
    fit_text_in_place(font, &mut text, size, width);
    text
}

/// Cuts `text` on a character boundary, with an ellipsis, so it measures
/// at most `width` pixels at `size`. Text that fits is left as it is.
fn fit_text_in_place(font: &mut SoftwareFont, text: &mut String, size: u16, width: i32) {
    if font.measure(text, size) <= width {
        return;
    }
    let room = width - font.measure("…", size);
    if room <= 0 {
        text.clear();
        return;
    }
    // The longest prefix that fits, by binary search over char boundaries.
    let ends: Vec<usize> = text.char_indices().map(|(at, _)| at).skip(1).collect();
    let (mut low, mut high) = (0, ends.len());
    while low < high {
        let mid = (low + high).div_ceil(2);
        if font.measure(&text[..ends[mid - 1]], size) <= room {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    if low == 0 {
        text.clear();
        return;
    }
    let end = text[..ends[low - 1]].trim_end().len();
    text.truncate(end);
    text.push('…');
}

/// The four bands of a ring `width` pixels wide just outside `rect`
/// (top, bottom, left, right). Empty bands are `None`.
fn ring_edges(rect: Rect, width: u32) -> [Option<Rect>; 4] {
    let w = width as i32;
    let outer_x = rect.x.saturating_sub(w);
    let outer_y = rect.y.saturating_sub(w);
    let outer_width = rect.width.saturating_add(2 * width);
    let band = |x: i32, y: i32, width: u32, height: u32| {
        (width > 0 && height > 0).then_some(Rect {
            x,
            y,
            width,
            height,
        })
    };
    [
        band(outer_x, outer_y, outer_width, width),
        band(
            outer_x,
            rect.y.saturating_add(rect.height as i32),
            outer_width,
            width,
        ),
        band(outer_x, rect.y, width, rect.height),
        band(
            rect.x.saturating_add(rect.width as i32),
            rect.y,
            width,
            rect.height,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Buffer damage lands on the surface pixels that show it, for every
    /// transform: the inverse of the mapping SHM buffers are read with.
    #[test]
    fn buffer_damage_follows_the_transform() {
        let buffer = (5, 3);
        for value in 0..8 {
            let turn = BufferTransform::new(value);
            let shown = turn.shown_size(buffer);
            for y in 0..shown.1 {
                for x in 0..shown.0 {
                    let (bx, by) = turn.buffer_pixel((x, y), shown);
                    let rect = Rect {
                        x: bx as i32,
                        y: by as i32,
                        width: 1,
                        height: 1,
                    };
                    let mapped = turn.buffer_rect_to_surface(rect, buffer);
                    assert_eq!(
                        (mapped.x, mapped.y, mapped.width, mapped.height),
                        (x as i32, y as i32, 1, 1),
                        "transform {value}"
                    );
                }
            }
            let whole = Rect {
                x: 0,
                y: 0,
                width: buffer.0,
                height: buffer.1,
            };
            let mapped = turn.buffer_rect_to_surface(whole, buffer);
            assert_eq!((mapped.x, mapped.y), (0, 0));
            assert_eq!((mapped.width, mapped.height), shown);
        }
    }
    use crystal_renderer::GlassKind;

    #[test]
    fn titles_fit_their_column_with_an_ellipsis() {
        let Ok(mut font) = SoftwareFont::open_default() else {
            return;
        };
        let title = "Refract — Settings — Appearance — Wallpaper";
        let full = font.measure(title, TITLE_SIZE);
        assert_eq!(fit_text(&mut font, title, TITLE_SIZE, full), title);
        for width in [0, 4, 30, 90, full / 2, full - 1] {
            let fitted = fit_text(&mut font, title, TITLE_SIZE, width);
            assert!(
                font.measure(&fitted, TITLE_SIZE) <= width,
                "{width}: {fitted}"
            );
            assert!(fitted.is_empty() || fitted.ends_with('…'), "{fitted}");
        }
        // Wide glyphs: a per-character width guess would overflow here.
        let wide = "WWWWWWWWWWWWWWWWWWWWWWWWWWWWWW";
        let fitted = fit_text(&mut font, wide, TITLE_SIZE, 120);
        assert!(font.measure(&fitted, TITLE_SIZE) <= 120);
    }

    #[test]
    fn glass_cache_reuses_and_rebuilds_on_geometry_or_wallpaper_change() {
        let wallpaper = (0..64 * 64u32)
            .map(|index| {
                0xff000000
                    | (((index * 3) & 255) << 16)
                    | (((index * 2) & 255) << 8)
                    | (index & 255)
            })
            .collect::<Vec<_>>();
        let panel = vec![0x80080808; 64 * 16];
        let mut desktop = DesktopState::new(64, 64);
        let mut layers = vec![
            SurfaceLayer {
                patched: None,
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: 64,
                height: 64,
                pixels: wallpaper.into(),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
            SurfaceLayer {
                patched: None,
                client_id: 1,
                surface_id: 2,
                x: 0,
                y: 48,
                width: 64,
                height: 16,
                pixels: panel.into(),
                kind: LayerKind::Panel,
                argb: true,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
        ];
        desktop.set_layers(layers.clone());
        let mut backend = HeadlessBackend::new(64, 64).unwrap();
        assert!(desktop.render(&mut backend).unwrap());
        assert!(!desktop.render(&mut backend).unwrap());
        assert_eq!(backend.frames(), 1);
        assert_eq!(desktop.glass_cache_rebuilds(), 1);
        let hits_after_first = desktop.glass_cache_hits();
        assert!(hits_after_first >= 1);
        desktop.handle_input(InputEvent::PointerMotion { x: 1.0, y: 1.0 });
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(desktop.glass_cache_rebuilds(), 1);
        desktop.handle_input(InputEvent::PointerMotion { x: 1.0, y: 52.0 });
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(desktop.glass_cache_rebuilds(), 1);
        assert!(desktop.glass_cache_hits() > hits_after_first);
        assert!(
            backend
                .last_damage()
                .iter()
                .map(|rect| rect.width * rect.height)
                .sum::<u32>()
                < 64 * 64
        );

        // Moving the panel does NOT rebuild the glass cache.
        layers[1].x = 16;
        desktop.set_layers(layers.clone());
        assert_eq!(desktop.glass_cache_rebuilds(), 1);

        // Changing blur radius, scale, output size, or wallpaper buffer DOES rebuild.
        desktop.set_blur_radius(16);
        assert_eq!(desktop.glass_cache_rebuilds(), 2);

        desktop.set_output_geometry(64, 64, 2);
        assert_eq!(desktop.glass_cache_rebuilds(), 3);

        desktop.set_output_geometry(80, 64, 2);
        assert_eq!(desktop.glass_cache_rebuilds(), 4);

        layers[0] = solid_wallpaper(80, 64, 0xff10_1218);
        desktop.set_layers(layers);
        assert_eq!(desktop.glass_cache_rebuilds(), 5);
    }

    #[test]
    fn cover_culling_skips_hidden_layers_without_changing_pixels() {
        let (w, h) = (256u32, 288u32);
        let layers = |x: i32| {
            let wallpaper = (0..w * h)
                .map(|i| 0xff00_0000 | (i.wrapping_mul(2_654_435_761) >> 8))
                .collect::<Vec<_>>();
            let mut icons = vec![0u32; (w * h) as usize];
            for i in (0..icons.len()).step_by(7) {
                icons[i] = 0x8040_4040;
            }
            let glass = Arc::from([GlassRegion {
                rect: Rect {
                    x: 0,
                    y: 0,
                    width: 140,
                    height: 90,
                },
                radius: 6,
                kind: GlassKind::Read,
            }]);
            let layer = |client_id, kind, x, y, width, height, pixels: Vec<u32>, argb, glass| {
                SurfaceLayer {
                    patched: None,
                    client_id,
                    surface_id: 1,
                    x,
                    y,
                    width,
                    height,
                    pixels: pixels.into(),
                    kind,
                    argb,
                    decoration: (kind == LayerKind::Application).then(|| DecorationMetadata {
                        focused: client_id == 4,
                        buffer_size: Some((width, height)),
                        ..DecorationMetadata::default()
                    }),
                    glass_regions: glass,
                    history: DamageHistory::default(),
                    dmabuf: None,
                    source_offset: (0, 0),
                    buffer_transform: BufferTransform::NORMAL,
                    buffer_size: None,
                    scale_buffer: false,
                    color: None,
                    alpha_multiplier: u32::MAX,
                    hints: Default::default(),
                }
            };
            vec![
                layer(
                    1,
                    LayerKind::Wallpaper,
                    0,
                    0,
                    w,
                    h,
                    wallpaper,
                    false,
                    Arc::from([]),
                ),
                layer(
                    2,
                    LayerKind::Desktop,
                    0,
                    0,
                    w,
                    h,
                    icons,
                    true,
                    Arc::from([]),
                ),
                layer(
                    3,
                    LayerKind::Application,
                    150,
                    200,
                    90,
                    70,
                    vec![0xff20_6040; 6300],
                    false,
                    Arc::from([]),
                ),
                layer(
                    4,
                    LayerKind::Application,
                    x,
                    30,
                    140,
                    90,
                    vec![0x3010_1010; 140 * 90],
                    true,
                    glass,
                ),
            ]
        };
        let mut culled = DesktopState::new(w, h);
        let mut plain = DesktopState::new(w, h);
        plain.cover_culling = false;
        let mut culled_backend = HeadlessBackend::new(w, h).unwrap();
        let mut plain_backend = HeadlessBackend::new(w, h).unwrap();
        for x in [20, 23, 40, 90, 31] {
            for (desktop, backend) in [
                (&mut culled, &mut culled_backend),
                (&mut plain, &mut plain_backend),
            ] {
                desktop.set_blur_radius(16);
                desktop.set_layers(layers(x));
                desktop.render(backend).unwrap();
            }
            assert_eq!(
                culled_backend.framebuffer(),
                plain_backend.framebuffer(),
                "window at {x}"
            );
        }
        // Both kinds of cover apply: cached glass and an opaque window.
        assert!(
            culled
                .split_by_cover(
                    Rect {
                        x: 30,
                        y: 40,
                        width: 120,
                        height: 60
                    },
                    &[],
                    true
                )
                .len()
                > 1
        );
        assert!(
            culled
                .split_by_cover(
                    Rect {
                        x: 140,
                        y: 190,
                        width: 110,
                        height: 90
                    },
                    &[],
                    true
                )
                .len()
                > 1
        );
    }
    /// A headless backend with a cursor plane, recording plane updates.
    struct PlaneBackend {
        inner: HeadlessBackend,
        image: Option<(Vec<u32>, (i32, i32))>,
        moves: Vec<(i32, i32)>,
    }

    impl Backend for PlaneBackend {
        fn size(&self) -> (u32, u32) {
            self.inner.size()
        }
        fn resize(&mut self, width: u32, height: u32) -> io::Result<()> {
            self.inner.resize(width, height)
        }
        fn framebuffer(&mut self) -> &mut [u32] {
            self.inner.framebuffer()
        }
        fn present(&mut self, damage: &[Rect], timestamp: Duration) -> io::Result<()> {
            self.inner.present(damage, timestamp)
        }
        fn poll_event(&mut self) -> io::Result<Option<InputEvent>> {
            Ok(None)
        }
        fn monotonic(&self) -> Duration {
            Duration::ZERO
        }
        fn cursor_plane(&self) -> Option<(u32, u32)> {
            Some((64, 64))
        }
        fn set_cursor_image(&mut self, pixels: &[u32], hotspot: (i32, i32)) -> io::Result<()> {
            self.image = Some((pixels.to_vec(), hotspot));
            Ok(())
        }
        fn move_cursor(&mut self, x: i32, y: i32) {
            self.moves.push((x, y));
        }
    }

    /// Stacks of glass and opaque windows, moved and redrawn at random, show
    /// the same pixels with and without culling.
    #[test]
    fn cover_culling_changes_no_pixel_of_random_stacks() {
        let (w, h) = (360u32, 260u32);
        let mut state = 0x9e37_79b9u32;
        let mut random = |limit: u32| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state % limit
        };
        let wallpaper: Arc<[u32]> = (0..w * h)
            .map(|i| 0xff00_0000 | (i.wrapping_mul(2_654_435_761) >> 8))
            .collect();
        let mut split = 0;
        for _ in 0..12 {
            let mut layers = vec![SurfaceLayer {
                patched: None,
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: w,
                height: h,
                pixels: Arc::clone(&wallpaper),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            }];
            for id in 0..2 + random(4) {
                let glass = random(2) == 0;
                let (width, height) = (90 + random(200), 70 + random(140));
                let fill = if glass { 0x3010_1010 } else { 0xff20_6040 };
                layers.push(SurfaceLayer {
                    client_id: 10 + u64::from(id),
                    x: random(w) as i32 - 60,
                    y: random(h) as i32 - 20,
                    width,
                    height,
                    pixels: vec![fill + id; (width * height) as usize].into(),
                    kind: LayerKind::Application,
                    argb: glass,
                    decoration: Some(DecorationMetadata {
                        focused: id == 0,
                        maximized: random(4) == 0,
                        buffer_size: Some((width, height)),
                        ..DecorationMetadata::default()
                    }),
                    glass_regions: if glass {
                        Arc::from([GlassRegion {
                            rect: Rect {
                                x: 0,
                                y: 0,
                                width,
                                height,
                            },
                            radius: random(10),
                            kind: GlassKind::Read,
                        }])
                    } else {
                        Arc::from([])
                    },
                    ..layers[0].clone()
                });
            }
            let mut sides = [true, false].map(|culling| {
                let mut desktop = DesktopState::new(w, h);
                desktop.cover_culling = culling;
                desktop.set_blur_radius(16);
                (desktop, HeadlessBackend::new(w, h).unwrap())
            });
            for step in 0..14 {
                let index = 1 + random(layers.len() as u32 - 1) as usize;
                let layer = &mut layers[index];
                if random(3) == 0 {
                    let y = random(layer.height - 8);
                    let mut pixels = layer.pixels.to_vec();
                    let row = (y * layer.width) as usize;
                    pixels[row..row + 8 * layer.width as usize]
                        .fill(if layer.argb { 0x8040_3020 } else { 0xff90_3020 } + step);
                    layer.pixels = pixels.into();
                    layer.history = layer.history.after(Rect {
                        x: 0,
                        y: y as i32,
                        width: layer.width,
                        height: 8,
                    });
                } else {
                    layer.x += random(31) as i32 - 15;
                    layer.y += random(31) as i32 - 15;
                }
                for (desktop, backend) in &mut sides {
                    desktop.set_layers(layers.clone());
                    desktop.render(backend).unwrap();
                }
                let screen = Rect {
                    x: 0,
                    y: 0,
                    width: w,
                    height: h,
                };
                let desktop = &sides[0].0;
                let pieces =
                    desktop.split_by_cover(screen, &desktop.collect_live_blur_regions(), true);
                let area = |r: Rect| u64::from(r.width) * u64::from(r.height);
                let total: u64 = pieces.iter().map(|&(piece, _)| area(piece)).sum();
                assert_eq!(total, area(screen));
                split += usize::from(pieces.iter().any(|&(_, first)| first > 0));
                let [culled, plain] = &mut sides;
                assert!(
                    culled.1.framebuffer() == plain.1.framebuffer(),
                    "step {step} with {} layers",
                    layers.len()
                );
            }
        }
        assert!(split > 40, "culling hardly ran: {split}");
    }

    #[test]
    fn cursor_shape_changes_the_plane_image_and_the_software_cursor() {
        let mut desktop = DesktopState::new(128, 96);
        desktop.set_layers(scene());
        let mut backend = PlaneBackend {
            inner: HeadlessBackend::new(128, 96).unwrap(),
            image: None,
            moves: Vec::new(),
        };
        assert!(desktop.render(&mut backend).unwrap());
        let (arrow, _) = backend.image.clone().unwrap();
        desktop.handle_input(InputEvent::PointerMotion { x: 40.0, y: 40.0 });
        desktop.set_cursor_shape(CursorShape::ResizeHorizontal);
        desktop.render(&mut backend).unwrap();
        let (resize, hotspot) = backend.image.clone().unwrap();
        assert_ne!(resize, arrow, "plane shows the resize arrow");
        assert_eq!(
            hotspot,
            icon::pointer_hotspot(1.0, CursorShape::ResizeHorizontal)
        );
        assert_eq!(backend.moves.last(), Some(&(40, 40)));

        // Without a plane the frame itself shows the new shape.
        let mut desktop = DesktopState::new(128, 96);
        desktop.set_layers(scene());
        let mut backend = HeadlessBackend::new(128, 96).unwrap();
        desktop.handle_input(InputEvent::PointerMotion { x: 40.0, y: 40.0 });
        assert!(desktop.render(&mut backend).unwrap());
        let before = backend.framebuffer().to_vec();
        desktop.set_cursor_shape(CursorShape::ResizeVertical);
        assert!(desktop.render(&mut backend).unwrap());
        assert_ne!(backend.framebuffer(), before.as_slice());
    }

    #[test]
    fn cursor_plane_moves_the_pointer_without_frames() {
        let mut desktop = DesktopState::new(128, 96);
        desktop.set_layers(scene());
        let mut backend = PlaneBackend {
            inner: HeadlessBackend::new(128, 96).unwrap(),
            image: None,
            moves: Vec::new(),
        };
        assert!(desktop.render(&mut backend).unwrap());
        let (image, hotspot) = backend.image.clone().expect("cursor image uploaded");
        assert_eq!(hotspot, (2, 2));
        assert!(
            image.iter().any(|pixel| pixel >> 24 == 255),
            "cursor drawn into the plane"
        );
        let frame = backend.framebuffer().to_vec();
        for (x, y) in [(10.0, 10.0), (60.0, 50.0), (61.0, 51.0)] {
            desktop.handle_input(InputEvent::PointerMotion { x, y });
            assert!(
                !desktop.render(&mut backend).unwrap(),
                "pointer motion renders nothing"
            );
        }
        assert_eq!(backend.moves.last(), Some(&(61, 51)));
        // The frame never contains the pointer.
        assert_eq!(backend.framebuffer(), frame.as_slice());
        let mut reference = DesktopState::new(128, 96);
        reference.set_layers(scene());
        reference.handle_input(InputEvent::PointerMotion { x: 61.0, y: 51.0 });
        let mut drawn = HeadlessBackend::new(128, 96).unwrap();
        reference.render(&mut drawn).unwrap();
        assert_ne!(
            drawn.framebuffer(),
            frame.as_slice(),
            "software path draws the pointer"
        );
    }

    fn scene() -> Vec<SurfaceLayer> {
        let wallpaper = (0..128 * 96u32)
            .map(|index| 0xff00_0000 | (index.wrapping_mul(2_654_435_761) >> 8))
            .collect::<Vec<_>>();
        vec![
            SurfaceLayer {
                patched: None,
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: 128,
                height: 96,
                pixels: wallpaper.into(),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
            SurfaceLayer {
                patched: None,
                client_id: 2,
                surface_id: 1,
                x: 40,
                y: 42,
                width: 48,
                height: 20,
                pixels: vec![0xff33_6699; 48 * 20].into(),
                kind: LayerKind::Application,
                argb: false,
                decoration: Some(DecorationMetadata {
                    focused: true,
                    ..DecorationMetadata::default()
                }),
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
            SurfaceLayer {
                patched: None,
                client_id: 1,
                surface_id: 2,
                x: 0,
                y: 82,
                width: 128,
                height: 14,
                pixels: vec![0x6008_0808; 128 * 14].into(),
                kind: LayerKind::Panel,
                argb: true,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
        ]
    }

    /// A window under a glass panel (live blur), changed in small pieces:
    /// every partially updated frame matches a full redraw.
    #[test]
    fn partial_live_glass_frames_match_full_redraws() {
        let (w, h) = (400u32, 300u32);
        let window_pixels = |seed: u32| -> Arc<[u32]> {
            (0..260u32 * 200)
                .map(|i| {
                    let v = (i % 260 * 5 + i / 260 * 11 + seed).wrapping_mul(2_654_435_761);
                    0xff00_0000 | (v >> 8 & 0xff_ffff)
                })
                .collect()
        };
        let whole = Rect {
            x: 0,
            y: 0,
            width: 260,
            height: 200,
        };
        let layers = |pixels: Arc<[u32]>, history: DamageHistory| {
            vec![
                SurfaceLayer {
                    patched: None,
                    client_id: 1,
                    surface_id: 1,
                    x: 40,
                    y: 40,
                    width: 260,
                    height: 200,
                    pixels,
                    kind: LayerKind::Application,
                    argb: false,
                    decoration: Some(DecorationMetadata {
                        focused: true,
                        buffer_size: Some((260, 200)),
                        ..DecorationMetadata::default()
                    }),
                    glass_regions: Arc::from([]),
                    history,
                    dmabuf: None,
                    source_offset: (0, 0),
                    buffer_transform: BufferTransform::NORMAL,
                    buffer_size: None,
                    scale_buffer: false,
                    color: None,
                    alpha_multiplier: u32::MAX,
                    hints: Default::default(),
                },
                SurfaceLayer {
                    patched: None,
                    client_id: 2,
                    surface_id: 2,
                    x: 100,
                    y: 120,
                    width: 250,
                    height: 120,
                    pixels: vec![0x6008_0808; 250 * 120].into(),
                    kind: LayerKind::Panel,
                    argb: true,
                    decoration: None,
                    glass_regions: Arc::from([]),
                    history: DamageHistory::default().after(Rect {
                        x: 0,
                        y: 0,
                        width: 250,
                        height: 120,
                    }),
                    dmabuf: None,
                    source_offset: (0, 0),
                    buffer_transform: BufferTransform::NORMAL,
                    buffer_size: None,
                    scale_buffer: false,
                    color: None,
                    alpha_multiplier: u32::MAX,
                    hints: Default::default(),
                },
            ]
        };
        let mut pixels = window_pixels(1);
        let mut history = DamageHistory::default().after(whole);
        let mut incremental = DesktopState::new(w, h);
        incremental.set_layers(layers(Arc::clone(&pixels), history.clone()));
        let mut backend = HeadlessBackend::new(w, h).unwrap();
        incremental.render(&mut backend).unwrap();
        // Client commits of a few pixels under the panel, at its edges,
        // and outside it.
        let commits = [
            Rect {
                x: 120,
                y: 130,
                width: 4,
                height: 3,
            },
            Rect {
                x: 58,
                y: 78,
                width: 6,
                height: 6,
            },
            Rect {
                x: 200,
                y: 195,
                width: 60,
                height: 5,
            },
            Rect {
                x: 5,
                y: 5,
                width: 10,
                height: 10,
            },
        ];
        for (step, commit) in commits.iter().enumerate() {
            let changed = window_pixels(step as u32 + 7);
            let mut next = pixels.to_vec();
            for y in commit.y..commit.y + commit.height as i32 {
                for x in commit.x..commit.x + commit.width as i32 {
                    let i = (y * 260 + x) as usize;
                    next[i] = changed[i];
                }
            }
            pixels = next.into();
            history = history.after(*commit);
            incremental.set_layers(layers(Arc::clone(&pixels), history.clone()));
            assert!(incremental.render(&mut backend).unwrap());
            let mut full = DesktopState::new(w, h);
            full.set_layers(layers(Arc::clone(&pixels), history.clone()));
            let mut reference = HeadlessBackend::new(w, h).unwrap();
            full.render(&mut reference).unwrap();
            assert!(
                backend.framebuffer() == reference.framebuffer(),
                "commit {step} differs from a full redraw"
            );
        }
        assert!(incremental.blur_partial_updates() >= 2);
    }

    #[test]
    fn damage_clipped_frames_match_full_redraws() {
        let mut incremental = DesktopState::new(128, 96);
        incremental.set_layers(scene());
        let mut backend = HeadlessBackend::new(128, 96).unwrap();
        incremental.render(&mut backend).unwrap();
        for (x, y) in [(5.0, 5.0), (40.0, 50.0), (40.0, 76.0), (2.0, 30.0)] {
            incremental.handle_input(InputEvent::PointerMotion { x, y });
            assert!(incremental.render(&mut backend).unwrap());
            let damaged = backend
                .last_damage()
                .iter()
                .map(|rect| rect.width * rect.height)
                .sum::<u32>();
            let mut full = DesktopState::new(128, 96);
            full.set_layers(scene());
            full.handle_input(InputEvent::PointerMotion { x, y });
            let mut reference = HeadlessBackend::new(128, 96).unwrap();
            full.render(&mut reference).unwrap();
            assert_eq!(
                backend.framebuffer(),
                reference.framebuffer(),
                "pointer {x},{y}"
            );
            // Touching the panel recomposes its whole blur region, nothing more.
            assert!(damaged < 128 * 96, "pointer {x},{y} damaged {damaged}");
        }
        let mut moved = scene();
        moved[1].x = 10;
        incremental.set_layers(moved.clone());
        incremental.render(&mut backend).unwrap();
        let mut full = DesktopState::new(128, 96);
        full.set_layers(moved);
        full.handle_input(InputEvent::PointerMotion { x: 2.0, y: 30.0 });
        let mut reference = HeadlessBackend::new(128, 96).unwrap();
        full.render(&mut reference).unwrap();
        assert_eq!(backend.framebuffer(), reference.framebuffer());
    }

    #[test]
    fn damage_history_unions_unseen_commits_and_gives_up_when_trimmed() {
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let first = DamageHistory::default().after(rect(0, 0, 100, 100));
        let second = first.after(rect(10, 10, 5, 5));
        let third = second.after(rect(50, 2, 4, 4));
        assert_eq!(third.since(&first), Some(rect(10, 2, 44, 13)));
        assert_eq!(third.since(&third), Some(rect(0, 0, 0, 0)));
        assert_eq!(third.since(&DamageHistory::default()), None);
        let mut long = third.clone();
        for _ in 0..DamageHistory::DEPTH {
            long = long.after(rect(0, 0, 1, 1));
        }
        assert_eq!(long.since(&first), None, "history no longer covers it");
        assert!(long.since(&long).is_some());
    }

    #[test]
    fn pixel_only_commit_damages_just_the_client_damage() {
        let mut desktop = DesktopState::new(200, 200);
        let wallpaper = solid_wallpaper(200, 200, 0xff10_2030);
        let window = |pixels: Arc<[u32]>, history: DamageHistory| SurfaceLayer {
            patched: None,
            client_id: 2,
            surface_id: 1,
            x: 40,
            y: 60,
            width: 100,
            height: 80,
            pixels,
            kind: LayerKind::Application,
            argb: false,
            decoration: Some(DecorationMetadata {
                buffer_size: Some((100, 80)),
                ..DecorationMetadata::default()
            }),
            glass_regions: Arc::from([]),
            history,
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        };
        let history = DamageHistory::default().after(Rect {
            x: 0,
            y: 0,
            width: 100,
            height: 80,
        });
        desktop.set_layers(vec![
            wallpaper.clone(),
            window(vec![0xff00_0000; 8000].into(), history.clone()),
        ]);
        let mut backend = HeadlessBackend::new(200, 200).unwrap();
        desktop.render(&mut backend).unwrap();
        let caret = Rect {
            x: 10,
            y: 20,
            width: 2,
            height: 14,
        };
        desktop.set_layers(vec![
            wallpaper,
            window(vec![0xffff_ffff; 8000].into(), history.after(caret)),
        ]);
        assert_eq!(
            desktop.pending_damage,
            vec![Rect {
                x: 50,
                y: 80,
                width: 2,
                height: 14
            }]
        );
    }

    #[test]
    fn focused_client_decorated_tile_gets_the_accent_ring() {
        let frame = |focused: bool| {
            let mut desktop = DesktopState::new(200, 200);
            desktop.set_accent(Some(0x00ff_0000));
            desktop.set_layers(vec![
                solid_wallpaper(200, 200, 0xff10_2030),
                SurfaceLayer {
                    patched: None,
                    client_id: 2,
                    surface_id: 1,
                    x: 40,
                    y: 60,
                    width: 100,
                    height: 80,
                    pixels: vec![0xff00_0000; 8000].into(),
                    kind: LayerKind::Application,
                    argb: false,
                    decoration: Some(DecorationMetadata {
                        buffer_size: Some((100, 80)),
                        client_decorated: true,
                        tiled: true,
                        focused,
                        ..DecorationMetadata::default()
                    }),
                    glass_regions: Arc::from([]),
                    history: DamageHistory::default(),
                    dmabuf: None,
                    source_offset: (0, 0),
                    buffer_transform: BufferTransform::NORMAL,
                    buffer_size: None,
                    scale_buffer: false,
                    color: None,
                    alpha_multiplier: u32::MAX,
                    hints: Default::default(),
                },
            ]);
            let mut backend = HeadlessBackend::new(200, 200).unwrap();
            desktop.render(&mut backend).unwrap();
            // The middle of the window's left edge.
            backend.framebuffer()[100 * 200 + 40]
        };
        let red = |pixel: u32| (pixel >> 16) & 0xff;
        assert!(red(frame(true)) > 0x80, "{:08x}", frame(true));
        assert_eq!(frame(false), 0xff00_0000);
    }

    fn solid_wallpaper(width: u32, height: u32, color: u32) -> SurfaceLayer {
        SurfaceLayer {
            patched: None,
            client_id: 1,
            surface_id: 1,
            x: 0,
            y: 0,
            width,
            height,
            pixels: vec![color; width as usize * height as usize].into(),
            kind: LayerKind::Wallpaper,
            argb: false,
            decoration: None,
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        }
    }

    #[test]
    fn missing_wallpaper_and_kiosk_backdrop() {
        let mut backend = HeadlessBackend::new(128, 64).unwrap();
        let mut desktop = DesktopState::new(128, 64);
        // A client surface but no wallpaper: the shell failed.
        let mut panel = solid_wallpaper(32, 8, 0xff40_4040);
        panel.kind = LayerKind::Panel;
        panel.y = 56;
        desktop.set_layers(vec![panel]);
        desktop.render(&mut backend).unwrap();
        let pixels = backend.framebuffer();
        assert_eq!(pixels[0], 0xff00_0000);
        assert_eq!(pixels[40], crate::paint::MISSING_PURPLE);
        // With a wallpaper nothing is missing.
        desktop.set_layers(vec![solid_wallpaper(128, 64, 0xff10_2030)]);
        desktop.render(&mut backend).unwrap();
        assert_eq!(backend.framebuffer()[40], 0xff10_2030);

        // Kiosk mode uses a plain black backdrop instead of the missing pattern.
        let mut backend = HeadlessBackend::new(64, 64).unwrap();
        let mut desktop = DesktopState::new(64, 64);
        desktop.set_kiosk_mode(true);
        desktop.set_layers(vec![SurfaceLayer {
            patched: None,
            client_id: 2,
            surface_id: 1,
            x: 16,
            y: 16,
            width: 16,
            height: 16,
            pixels: vec![0xff44_6688; 16 * 16].into(),
            kind: LayerKind::Application,
            argb: false,
            decoration: None,
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        }]);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.framebuffer()[0], 0xff00_0000);
        assert_ne!(backend.framebuffer()[40], crate::paint::MISSING_PURPLE);
    }

    /// The brightness behind a panel is measured again when the wallpaper or
    /// the panel's place changes, and not when a window merely draws.
    #[test]
    fn panel_brightness_is_measured_only_when_it_can_change() {
        let layer = |surface_id: u32, kind: LayerKind, area: Rect, color: u32| SurfaceLayer {
            patched: None,
            client_id: 1,
            surface_id,
            x: area.x,
            y: area.y,
            width: area.width,
            height: area.height,
            pixels: vec![color; (area.width * area.height) as usize].into(),
            kind,
            argb: true,
            decoration: None,
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        };
        let rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let mut desktop = DesktopState::new(100, 100);
        let mut show = |wallpaper: &SurfaceLayer, panel: Rect, window: u32| {
            desktop.set_layers(vec![
                wallpaper.clone(),
                layer(2, LayerKind::Application, rect(10, 10, 20, 20), window),
                layer(3, LayerKind::Panel, panel, 0),
            ]);
            desktop.measured_lumas[&(1, 3)]
        };
        let light = layer(1, LayerKind::Wallpaper, rect(0, 0, 100, 100), 0xfff0_f0f0);
        let bottom = rect(0, 80, 100, 20);
        let bright = show(&light, bottom, 0xff11_1111);
        assert_eq!(show(&light, bottom, 0xff22_2222), bright);
        let top = rect(0, 0, 100, 20);
        assert_eq!(show(&light, top, 0xff22_2222).1, top);
        let dark = layer(1, LayerKind::Wallpaper, rect(0, 0, 100, 100), 0xff10_1010);
        let dark = show(&dark, top, 0xff22_2222);
        assert!(dark.2 < 0.2 && bright.2 > 0.8, "{dark:?} {bright:?}");
    }

    #[test]
    fn adaptive_luma_handles_hysteresis_panels_and_global_overlays() {
        let mut desktop = DesktopState::new(100, 100);
        // Split wallpaper: top half bright (0xfff0f0f0), bottom half dark (0xff101010).
        let mut wp_pixels = vec![0xfff0_f0f0; 100 * 50];
        wp_pixels.extend(vec![0xff10_1010; 100 * 50]);
        let make_layer = |surface_id: u32,
                          kind: LayerKind,
                          x: i32,
                          y: i32,
                          width: u32,
                          height: u32,
                          color: u32| {
            SurfaceLayer {
                patched: None,
                client_id: 1,
                surface_id,
                x,
                y,
                width,
                height,
                pixels: vec![color; (width * height) as usize].into(),
                kind,
                argb: true,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            }
        };
        desktop.set_layers(vec![
            SurfaceLayer {
                patched: None,
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: 100,
                height: 100,
                pixels: wp_pixels.into(),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
            make_layer(10, LayerKind::Panel, 0, 0, 100, 20, 0x60ff_ffff),
            make_layer(11, LayerKind::Panel, 0, 80, 100, 20, 0x6000_0000),
        ]);
        let wires = desktop.surface_theme_wires();
        let top_tokens = wires[&(1, 10)].to_tokens().unwrap();
        let bottom_tokens = wires[&(1, 11)].to_tokens().unwrap();
        assert_eq!(top_tokens.side, Side::Bright);
        assert_eq!(bottom_tokens.side, Side::Dim);

        // Overlays and notifications follow the global theme on a split wallpaper.
        let mut split_pixels = vec![0xff18_1820; 100 * 100];
        for pixel in &mut split_pixels[..100 * 30] {
            *pixel = 0xffe8_f0ff;
        }
        let mut split = DesktopState::new(100, 100);
        split.set_layers(vec![
            SurfaceLayer {
                patched: None,
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: 100,
                height: 100,
                pixels: split_pixels.into(),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
            make_layer(10, LayerKind::Overlay, 20, 4, 60, 24, 0x6000_0000),
            make_layer(11, LayerKind::Notification, 20, 4, 60, 24, 0x6000_0000),
            make_layer(12, LayerKind::Panel, 20, 76, 60, 24, 0x6000_0000),
        ]);
        assert_eq!(split.tokens().side, Side::Dim);
        let wires = split.surface_theme_wires();
        assert!(!wires.contains_key(&(1, 10)));
        assert!(!wires.contains_key(&(1, 11)));
        assert_eq!(wires[&(1, 12)].to_tokens().unwrap().side, Side::Dim);

        // Hysteresis on overall luminance: Bright stays Bright at L=0.47, flips at L=0.40.
        let mut h = DesktopState::new(32, 32);
        h.set_layers(vec![solid_wallpaper(32, 32, 0xffe0_e0e0)]);
        assert_eq!(h.tokens().side, Side::Bright);
        // sRGB grey 0x80 = 0.502 -> inside band, stays Bright; 0x79 (~0.474) -> stays Bright.
        h.set_layers(vec![solid_wallpaper(32, 32, 0xff79_7979)]);
        assert_eq!(h.tokens().side, Side::Bright);
        // 0x66 (~0.40) -> < 0.45 -> flips to Dim.
        h.set_layers(vec![solid_wallpaper(32, 32, 0xff66_6666)]);
        assert_eq!(h.tokens().side, Side::Dim);
        // 0x85 (~0.52) -> <= 0.55 -> stays Dim.
        h.set_layers(vec![solid_wallpaper(32, 32, 0xff85_8585)]);
        assert_eq!(h.tokens().side, Side::Dim);
        // 0xa0 (~0.627) -> > 0.55 -> flips back to Bright.
        h.set_layers(vec![solid_wallpaper(32, 32, 0xffa0_a0a0)]);
        assert_eq!(h.tokens().side, Side::Bright);
    }

    #[test]
    fn glass_regions_use_cache_over_wallpaper_and_live_blur_over_windows() {
        let mut desktop = DesktopState::new(128, 128);
        let wp = (0..128 * 128u32)
            .map(|i| 0xff00_0000 | ((i % 255) << 16) | (((i * 3) % 255) << 8) | ((i * 7) % 255))
            .collect::<Vec<_>>();
        let region_panel = vec![0x40ff_ffff; 64 * 48];
        let regions = Arc::from([GlassRegion {
            rect: Rect {
                x: 0,
                y: 0,
                width: 64,
                height: 48,
            },
            radius: 10,
            kind: GlassKind::Panel,
        }]);
        // Only wallpaper underneath -> uses GlassCache, zero BlurCache hits.
        desktop.set_layers(vec![
            SurfaceLayer {
                patched: None,
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: 128,
                height: 128,
                pixels: wp.clone().into(),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
            SurfaceLayer {
                patched: None,
                client_id: 2,
                surface_id: 2,
                x: 32,
                y: 64,
                width: 64,
                height: 48,
                pixels: region_panel.clone().into(),
                kind: LayerKind::Overlay,
                argb: true,
                decoration: None,
                glass_regions: Arc::clone(&regions),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
        ]);
        let mut backend = HeadlessBackend::new(128, 128).unwrap();
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(desktop.glass_cache_rebuilds(), 1);
        assert!(desktop.glass_cache_hits() >= 1);
        assert_eq!(desktop.blur_cache_hits(), 0);

        // The full-screen desktop-icon layer is drawn straight on the
        // wallpaper, so glass over it still uses the cache (spec: live blur
        // only where a window is underneath).
        let mut icons = vec![0u32; 128 * 128];
        icons[70 * 128 + 40..70 * 128 + 56].fill(0xffff_ffff);
        desktop.set_layers(vec![
            SurfaceLayer {
                patched: None,
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: 128,
                height: 128,
                pixels: wp.clone().into(),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
            SurfaceLayer {
                patched: None,
                client_id: 4,
                surface_id: 4,
                x: 0,
                y: 0,
                width: 128,
                height: 128,
                pixels: icons.into(),
                kind: LayerKind::Desktop,
                argb: true,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
            SurfaceLayer {
                patched: None,
                client_id: 2,
                surface_id: 2,
                x: 32,
                y: 64,
                width: 64,
                height: 48,
                pixels: region_panel.clone().into(),
                kind: LayerKind::Overlay,
                argb: true,
                decoration: None,
                glass_regions: Arc::clone(&regions),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
        ]);
        assert!(desktop.render(&mut backend).unwrap());
        desktop.handle_input(InputEvent::PointerMotion { x: 40.0, y: 72.0 });
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(desktop.blur_cache_hits(), 0);

        // Place an application window underneath the overlay -> falls back to live ¼-scale blur.
        desktop.set_layers(vec![
            SurfaceLayer {
                patched: None,
                client_id: 1,
                surface_id: 1,
                x: 0,
                y: 0,
                width: 128,
                height: 128,
                pixels: wp.into(),
                kind: LayerKind::Wallpaper,
                argb: false,
                decoration: None,
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
            SurfaceLayer {
                patched: None,
                client_id: 3,
                surface_id: 3,
                x: 16,
                y: 50,
                width: 96,
                height: 60,
                pixels: vec![0xffd0_4020; 96 * 60].into(),
                kind: LayerKind::Application,
                argb: false,
                decoration: Some(DecorationMetadata::default()),
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
            SurfaceLayer {
                patched: None,
                client_id: 2,
                surface_id: 2,
                x: 32,
                y: 64,
                width: 64,
                height: 48,
                pixels: region_panel.into(),
                kind: LayerKind::Overlay,
                argb: true,
                decoration: None,
                glass_regions: regions,
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
        ]);
        assert!(desktop.render(&mut backend).unwrap());
        desktop.handle_input(InputEvent::PointerMotion { x: 40.0, y: 72.0 });
        assert!(desktop.render(&mut backend).unwrap());
        assert!(desktop.blur_cache_hits() >= 1);
    }

    #[test]
    fn window_drag_damage_covers_only_old_and_new_window_rects() {
        let mut desktop = DesktopState::new(1280, 720);
        let mut layers = vec![
            solid_wallpaper(1280, 720, 0xffd0_d8e8),
            SurfaceLayer {
                patched: None,
                client_id: 2,
                surface_id: 1,
                x: 160,
                y: 120,
                width: 320,
                height: 200,
                pixels: vec![0xff33_6699; 320 * 200].into(),
                kind: LayerKind::Application,
                argb: false,
                decoration: Some(DecorationMetadata {
                    focused: true,
                    title: "Lattice".into(),
                    app_id: "lattice".into(),
                    ..DecorationMetadata::default()
                }),
                glass_regions: Arc::from([]),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                buffer_transform: BufferTransform::NORMAL,
                buffer_size: None,
                scale_buffer: false,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
            },
        ];
        desktop.set_layers(layers.clone());
        let mut backend = HeadlessBackend::new(1280, 720).unwrap();
        desktop.handle_input(InputEvent::PointerMotion { x: 240.0, y: 105.0 });
        assert!(desktop.render(&mut backend).unwrap());

        for step in 1..=10 {
            let old_rect = layer_damage(&layers[1]);
            layers[1].x = 160 + step * 18;
            layers[1].y = 120 + step * 8;
            let new_rect = layer_damage(&layers[1]);
            desktop.handle_input(InputEvent::PointerMotion {
                x: f64::from(layers[1].x + 80),
                y: f64::from(layers[1].y - 15),
            });
            desktop.set_layers(layers.clone());
            assert!(desktop.render(&mut backend).unwrap());

            let left = old_rect.x.min(new_rect.x);
            let top = old_rect.y.min(new_rect.y);
            let right =
                (old_rect.x + old_rect.width as i32).max(new_rect.x + new_rect.width as i32);
            let bottom =
                (old_rect.y + old_rect.height as i32).max(new_rect.y + new_rect.height as i32);
            let envelope = Rect {
                x: left,
                y: top,
                width: (right - left) as u32,
                height: (bottom - top) as u32,
            };
            for &rect in backend.last_damage() {
                assert!(
                    contains(envelope, rect),
                    "damage rect {rect:?} exceeded old/new window envelope {envelope:?}"
                );
            }
        }
    }

    #[test]
    fn switcher_does_not_redraw_live_and_frees_snapshots_on_close() {
        let mut desktop = DesktopState::new(390, 844);
        let wp = solid_wallpaper(390, 844, 0xff22_3344);
        let app_pixels: Arc<[u32]> = vec![0xffaa_2222; 390 * 784].into();
        let make_app = |pixels: Arc<[u32]>| SurfaceLayer {
            patched: None,
            client_id: 2,
            surface_id: 1,
            x: 0,
            y: 36,
            width: 390,
            height: 784,
            pixels,
            kind: LayerKind::Application,
            argb: false,
            decoration: Some(DecorationMetadata {
                focused: true,
                title: "Onyx".into(),
                app_id: "crystal.onyx".into(),
                flat: true,
                ..DecorationMetadata::default()
            }),
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        };
        desktop.set_layers(vec![wp.clone(), make_app(Arc::clone(&app_pixels))]);
        let mut backend = HeadlessBackend::new(390, 844).unwrap();
        assert!(desktop.render(&mut backend).unwrap());

        let snapshot_pixels: Arc<[u32]> = vec![0xff33_6699; 257 * 516].into();
        let scene = SwitcherScene {
            cards: vec![phone::SceneCard {
                rect: Rect {
                    x: 66,
                    y: 164,
                    width: 257,
                    height: 516,
                },
                size: (257, 516),
                pixels: Arc::clone(&snapshot_pixels),
                dmabuf: None,
                app_id: "crystal.onyx".into(),
                name: "Onyx".into(),
                ring: false,
                plate: false,
            }],
            texts: vec![phone::SceneText {
                x: None,
                y: 698,
                text: phone::HINT.into(),
                size: 12,
                strong: false,
                max_width: 390,
            }],
            workspaces: Vec::new(),
            search: None,
            band: None,
        };
        desktop.set_switcher(Some(scene));
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(Arc::strong_count(&snapshot_pixels), 2);

        // Updating the app's buffer behind the switcher produces zero damage.
        let updated: Arc<[u32]> = vec![0xff11_8844; 390 * 784].into();
        desktop.set_layers(vec![wp, make_app(updated)]);
        assert!(!desktop.has_pending_damage());
        assert!(!desktop.render(&mut backend).unwrap());

        // Closing the switcher drops the snapshot reference and invalidates full.
        desktop.set_switcher(None);
        assert_eq!(Arc::strong_count(&snapshot_pixels), 1);
        assert!(desktop.has_pending_damage());
    }

    #[test]
    fn switcher_selection_plate_uses_accent_color() {
        let mut desktop = DesktopState::new(320, 240);
        desktop.set_accent(Some(0x00ff_0000));
        desktop.set_blur_enabled(false);
        desktop.set_layers(vec![SurfaceLayer {
            patched: None,
            client_id: 1,
            surface_id: 1,
            x: 0,
            y: 0,
            width: 320,
            height: 240,
            pixels: vec![0xff10_141c; 320 * 240].into(),
            kind: LayerKind::Wallpaper,
            argb: false,
            decoration: None,
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        }]);
        let card_rect = Rect {
            x: 80,
            y: 60,
            width: 160,
            height: 100,
        };
        desktop.set_switcher(Some(SwitcherScene {
            cards: vec![phone::SceneCard {
                rect: card_rect,
                size: (160, 100),
                pixels: vec![0xff20_2834; 160 * 100].into(),
                dmabuf: None,
                app_id: "crystal.onyx".into(),
                name: "Onyx".into(),
                ring: false,
                plate: true,
            }],
            texts: Vec::new(),
            workspaces: Vec::new(),
            search: None,
            band: None,
        }));
        let mut backend = HeadlessBackend::new(320, 240).unwrap();
        assert!(desktop.render(&mut backend).unwrap());
        // Plate left border sits 12 px left of the card (2 px thick) at mid-height.
        let border_px = backend.framebuffer()[110 * 320 + (80 - 11)];
        let r = (border_px >> 16) & 0xff;
        let g = (border_px >> 8) & 0xff;
        let b = border_px & 0xff;
        assert!(
            r > 180 && g < 40 && b < 40,
            "expected red accent plate border, got {border_px:#010x}"
        );
    }

    #[test]
    fn phone_home_bar_and_flat_app_draw_without_chrome() {
        let mut desktop = DesktopState::new(390, 844);
        let wp = solid_wallpaper(390, 844, 0xff22_3344);
        let app = SurfaceLayer {
            patched: None,
            client_id: 2,
            surface_id: 1,
            x: 0,
            y: 36,
            width: 390,
            height: 784,
            pixels: vec![0xff10_2030; 390 * 784].into(),
            kind: LayerKind::Application,
            argb: false,
            decoration: Some(DecorationMetadata {
                focused: true,
                title: "Onyx".into(),
                app_id: "crystal.onyx".into(),
                flat: true,
                ..DecorationMetadata::default()
            }),
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        };
        desktop.set_layers(vec![wp, app]);
        let mut backend = HeadlessBackend::new(390, 844).unwrap();
        assert!(desktop.render(&mut backend).unwrap());

        // Flat app has no titlebar or edge border: top pixel is exact client colour.
        let fb = backend.framebuffer();
        assert_eq!(fb[36 * 390], 0xff10_2030);
        assert_eq!(fb[36 * 390 + 195], 0xff10_2030);

        // Enabling home bar damages only the 24px bottom strip and draws the 134×5 pill.
        desktop.set_home_bar(true);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(
            backend.last_damage(),
            &[Rect {
                x: 0,
                y: 820,
                width: 390,
                height: 24,
            }]
        );
        let fb = backend.framebuffer();
        let pill_center = fb[(820 + 12) * 390 + 195];
        assert_ne!(pill_center, 0xff22_3344);
        // Outside the 134px pill stays untouched wallpaper.
        assert_eq!(fb[(820 + 12) * 390 + 10], 0xff22_3344);
    }

    #[test]
    fn fullscreen_opaque_dmabuf_uses_direct_scanout_and_falls_back_when_blocked() {
        struct ScanoutBackend {
            inner: HeadlessBackend,
            accept: bool,
            direct_flips: u32,
            composed_frames: u32,
        }
        impl Backend for ScanoutBackend {
            fn size(&self) -> (u32, u32) {
                self.inner.size()
            }
            fn resize(&mut self, w: u32, h: u32) -> io::Result<()> {
                self.inner.resize(w, h)
            }
            fn framebuffer(&mut self) -> &mut [u32] {
                self.inner.framebuffer()
            }
            fn cursor_plane(&self) -> Option<(u32, u32)> {
                Some((64, 64))
            }
            fn try_direct_scanout(
                &mut self,
                _: &Arc<ClientBuffer>,
                _: Duration,
            ) -> io::Result<bool> {
                if self.accept {
                    self.direct_flips += 1;
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
            fn present(&mut self, damage: &[Rect], timestamp: Duration) -> io::Result<()> {
                self.composed_frames += 1;
                self.inner.present(damage, timestamp)
            }
            fn poll_event(&mut self) -> io::Result<Option<InputEvent>> {
                Ok(None)
            }
            fn monotonic(&self) -> Duration {
                Duration::ZERO
            }
        }

        let (w, h) = (320, 240);
        let fd = crystal_sys::shm::pixel_memfd("direct-scanout-test", &[0]).unwrap();
        let buffer = Arc::new(ClientBuffer::new(crystal_sys::gpu::Dmabuf {
            width: w,
            height: h,
            format: crystal_sys::gpu::Format::Xrgb8888,
            modifier: crystal_sys::gpu::MODIFIER_LINEAR,
            planes: vec![crystal_sys::gpu::DmabufPlane {
                fd: fd.into(),
                offset: 0,
                stride: w * 4,
            }],
        }));
        let fullscreen = SurfaceLayer {
            patched: None,
            client_id: 2,
            surface_id: 1,
            x: 0,
            y: 0,
            width: w,
            height: h,
            pixels: Arc::from([]),
            kind: LayerKind::Application,
            argb: false,
            decoration: Some(DecorationMetadata {
                focused: true,
                title: "Player".into(),
                app_id: "mpv".into(),
                fullscreen: true,
                buffer_size: Some((w, h)),
                ..DecorationMetadata::default()
            }),
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: Some(Arc::clone(&buffer)),
            source_offset: (0, 0),
            buffer_transform: BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        };

        let mut desktop = DesktopState::new(w, h);
        let mut backend = ScanoutBackend {
            inner: HeadlessBackend::new(w, h).unwrap(),
            accept: true,
            direct_flips: 0,
            composed_frames: 0,
        };
        desktop.set_layers(vec![solid_wallpaper(w, h, 0xff11_2233), fullscreen.clone()]);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.direct_flips, 1);
        assert_eq!(backend.composed_frames, 0);

        // Backend rejection falls back to normal composition.
        backend.accept = false;
        desktop.invalidate_full();
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.direct_flips, 1);
        assert_eq!(backend.composed_frames, 1);

        // An overlay (debug overlay) prevents direct scanout.
        backend.accept = true;
        desktop.set_debug_overlay(true);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.direct_flips, 1);
        assert_eq!(backend.composed_frames, 2);

        // A translucent fullscreen client cannot bypass composition.
        desktop.set_debug_overlay(false);
        let mut argb_app = fullscreen.clone();
        argb_app.argb = true;
        desktop.set_layers(vec![solid_wallpaper(w, h, 0xff11_2233), argb_app]);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.direct_flips, 1);
        assert_eq!(backend.composed_frames, 3);

        // So can an opaque one faded by wp_alpha_modifier_v1.
        let mut faded = fullscreen.clone();
        faded.alpha_multiplier = u32::MAX / 2;
        desktop.set_layers(vec![solid_wallpaper(w, h, 0xff11_2233), faded]);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.direct_flips, 1);
        assert_eq!(backend.composed_frames, 4);

        // Nor can content the display would show in the wrong colours.
        let mut wide = fullscreen.clone();
        wide.color = Some(SurfaceColor {
            transfer: Transfer::Pq,
            primaries: ColorPrimaries::Bt2020,
            max_nits: 1000,
            reference_nits: 0,
        });
        desktop.set_layers(vec![solid_wallpaper(w, h, 0xff11_2233), wide]);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.direct_flips, 1);

        // An opaque subsurface that covers everything can.
        let mut video = fullscreen.clone();
        video.kind = LayerKind::Subsurface;
        video.decoration = None;
        desktop.set_layers(vec![fullscreen.clone(), video]);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.direct_flips, 2);
    }

    #[test]
    fn presentation_follows_the_fullscreen_window() {
        let (w, h) = (320, 240);
        let window = |hints| SurfaceLayer {
            client_id: 2,
            kind: LayerKind::Application,
            decoration: Some(DecorationMetadata {
                fullscreen: true,
                ..DecorationMetadata::default()
            }),
            hints,
            ..solid_wallpaper(w, h, 0xff00_0000)
        };
        let hints = |content, tearing| PresentationHints { content, tearing };
        let now = Instant::now();
        let mut desktop = DesktopState::new(w, h);
        let shown = |desktop: &mut DesktopState, layers| {
            desktop.set_layers(layers);
            desktop.presentation(now)
        };
        let game = window(hints(ContentType::Game, true));
        let playing = Presentation {
            tearing: true,
            refresh: RefreshPolicy::Highest,
        };
        assert_eq!(shown(&mut desktop, vec![game.clone()]), playing);
        // Asking to tear is needed, and a video never does.
        let vsync = window(hints(ContentType::Game, false));
        assert!(!shown(&mut desktop, vec![vsync]).tearing);
        let video = window(hints(ContentType::Video, true));
        assert_eq!(shown(&mut desktop, vec![video]), Presentation::default());
        // So is being on top and fullscreen.
        let popup = SurfaceLayer {
            kind: LayerKind::Popup,
            ..window(PresentationHints::default())
        };
        assert!(!shown(&mut desktop, vec![game.clone(), popup]).tearing);
        let mut windowed = game.clone();
        windowed.decoration.as_mut().unwrap().fullscreen = false;
        assert_eq!(shown(&mut desktop, vec![windowed]), Presentation::default());
        // The hints may be on the subsurface that shows the game.
        let subsurface = SurfaceLayer {
            kind: LayerKind::Subsurface,
            decoration: None,
            ..game.clone()
        };
        let plain = window(PresentationHints::default());
        assert_eq!(shown(&mut desktop, vec![plain, subsurface]), playing);
        desktop.set_power_saver(true);
        assert_eq!(shown(&mut desktop, vec![game]), Presentation::default());
    }

    #[test]
    fn video_rate_is_measured_from_its_frames() {
        let start = Instant::now();
        let mut rate = VideoRate::default();
        // 24 fps on a 60 Hz display: frames last two or three refreshes.
        let shown = |frame: u64| Duration::from_micros((frame * 60 / 24) * 16_667);
        for frame in 0..=48 {
            assert_eq!(rate.rate, None);
            rate.update((1, 1), frame as usize + 1, start + shown(frame));
            // The same frame again is not counted.
            rate.update((1, 1), frame as usize + 1, start + shown(frame));
        }
        assert_eq!(rate.rate, Some(24_000));
        // A pause keeps the rate; another surface starts over.
        rate.update((1, 1), 100, start + Duration::from_mins(1));
        assert_eq!(rate.rate, Some(24_000));
        rate.update((1, 2), 101, start + Duration::from_secs(61));
        assert_eq!(rate.rate, None);
    }

    #[test]
    fn titles_are_hidden_where_a_higher_window_covers_them() {
        let window = |x, y| SurfaceLayer {
            patched: None,
            client_id: 2,
            surface_id: 1,
            x,
            y,
            width: 100,
            height: 100,
            pixels: Arc::from(vec![0xffff_ffff; 100 * 100]),
            kind: LayerKind::Application,
            argb: false,
            decoration: None,
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        };
        let titlebar = Rect {
            x: 0,
            y: 0,
            width: 200,
            height: 30,
        };
        assert_eq!(uncovered(&[], titlebar, 120), vec![titlebar]);
        assert!(
            uncovered(&[window(-10, -10)], titlebar, 120)
                .iter()
                .all(|piece| piece.x >= 90)
        );
        let mut wallpaper = window(0, 0);
        wallpaper.kind = LayerKind::Wallpaper;
        assert_eq!(uncovered(&[wallpaper], titlebar, 120), vec![titlebar]);
        let mut wide = window(-10, -10);
        wide.width = 300;
        assert!(uncovered(&[wide], titlebar, 120).is_empty());
    }

    #[test]
    fn wallpaper_luma_grid_tracks_pixel_areas_and_updates_only_on_wallpaper_change() {
        let (w, h) = (128u32, 64u32);
        let mut split_pixels = vec![0xff00_0000u32; (w * h) as usize];
        for y in 0..h {
            for x in 0..w {
                split_pixels[(y * w + x) as usize] =
                    if x < w / 2 { 0xff10_1418 } else { 0xfff4_f6fa };
            }
        }
        let split_wp = SurfaceLayer {
            patched: None,
            client_id: 1,
            surface_id: 1,
            x: 0,
            y: 0,
            width: w,
            height: h,
            pixels: Arc::from(split_pixels),
            kind: LayerKind::Wallpaper,
            argb: false,
            decoration: None,
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        };
        let mut desktop = DesktopState::new(w, h);
        desktop.set_layers(vec![split_wp.clone()]);
        let (gw, gh, first) = desktop.wallpaper_luma().expect("wallpaper luma grid");
        assert_eq!((gw, gh), (8, 4));
        assert!(first[0] < 30, "left side should be dark: {}", first[0]);
        assert!(
            first[(gw - 1) as usize] > 225,
            "right side should be bright: {}",
            first[(gw - 1) as usize]
        );

        // Adding a window or changing blur/accent must not rebuild the wallpaper luma grid.
        let app = SurfaceLayer {
            patched: None,
            client_id: 2,
            surface_id: 1,
            x: 10,
            y: 10,
            width: 32,
            height: 32,
            pixels: Arc::from(vec![0xffff_ffff; 32 * 32]),
            kind: LayerKind::Application,
            argb: false,
            decoration: None,
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: BufferTransform::NORMAL,
            buffer_size: None,
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        };
        desktop.set_layers(vec![split_wp.clone(), app]);
        desktop.set_blur_radius(12);
        desktop.set_accent(Some(0x7b_5cff));
        let (_, _, same) = desktop.wallpaper_luma().expect("wallpaper luma grid");
        assert!(Arc::ptr_eq(&first, &same));

        // Replacing the wallpaper updates the luma grid.
        desktop.set_layers(vec![solid_wallpaper(w, h, 0xff08_0a0e)]);
        let (_, _, updated) = desktop.wallpaper_luma().expect("updated luma grid");
        assert!(!Arc::ptr_eq(&first, &updated));
        assert!(updated.iter().all(|&cell| cell < 25));
    }

    #[test]
    fn hidpi_scaled_chrome_and_legacy_buffer_scaling_render_cleanly() {
        let (w, h) = (360, 240);
        let mut backend = HeadlessBackend::new(w, h).unwrap();
        let mut desktop = DesktopState::new(w, h);
        desktop.set_blur_enabled(false);
        // 150% fractional scale (scale_120 = 180).
        desktop.set_output_geometry_120(w, h, 180);

        // Legacy 1x application buffer (100x80) scaled to physical 150x120.
        let red = 0xffff_2233;
        let app = SurfaceLayer {
            patched: None,
            client_id: 2,
            surface_id: 1,
            x: 90,
            y: 75,
            width: 150,
            height: 120,
            pixels: Arc::from(vec![red; 100 * 80]),
            kind: LayerKind::Application,
            argb: false,
            decoration: Some(DecorationMetadata {
                title: "Scaled".into(),
                app_id: "test.scaled".into(),
                focused: true,
                buffer_size: Some((100, 80)),
                ..DecorationMetadata::default()
            }),
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: BufferTransform::NORMAL,
            buffer_size: Some((100, 80)),
            scale_buffer: true,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        };
        desktop.set_layers(vec![solid_wallpaper(w, h, 0xff10_141c), app]);
        assert!(desktop.render(&mut backend).unwrap());
        // Interior of the scaled 150x120 window (past the old 100x80 extent) must be red.
        let fb = backend.framebuffer();
        let sample = fb[(75 + 100) * w as usize + (90 + 130)];
        assert_eq!(sample, red, "scaled buffer must fill full physical layer");
        // Titlebar height at 150% is 45px (30 * 1.5), so y = 75 - 40 must be chrome, not wallpaper.
        let title_sample = fb[(75 - 40) * w as usize + (90 + 20)];
        assert_ne!(
            title_sample, 0xff10_141c,
            "scaled 45px titlebar must draw above content"
        );
    }

    #[test]
    fn transition_veil_and_bell_flash_tint_and_clear() {
        let mut backend = HeadlessBackend::new(64, 64).unwrap();
        let mut desktop = DesktopState::new(64, 64);
        desktop.set_layers(vec![solid_wallpaper(64, 64, 0xff80_a0c0)]);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.framebuffer()[0], 0xff80_a0c0);

        desktop.set_transition_veil(128);
        assert!(desktop.render(&mut backend).unwrap());
        let mid = backend.framebuffer()[0];
        let red = (mid >> 16) & 0xff;
        assert!(red > 0x20 && red < 0x60, "mid veil should dim: {mid:08x}");

        desktop.set_transition_veil(255);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.framebuffer()[0], 0xff00_0000);

        desktop.set_transition_veil(0);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.framebuffer()[0], 0xff80_a0c0);

        desktop.set_bell_flash(true);
        assert!(desktop.render(&mut backend).unwrap());
        assert_ne!(backend.framebuffer()[0], 0xff80_a0c0);
        desktop.set_bell_flash(false);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.framebuffer()[0], 0xff80_a0c0);
        // Nothing changed: no frame.
        desktop.set_bell_flash(false);
        assert!(!desktop.render(&mut backend).unwrap());
    }

    /// The screen reader's cursor is a ring outside the item, damaged by
    /// its edges alone; the curtain shows only black and lifts cleanly.
    #[test]
    fn reader_ring_and_curtain_draw_over_everything() {
        let mut backend = HeadlessBackend::new(64, 64).unwrap();
        let mut desktop = DesktopState::new(64, 64);
        desktop.set_layers(vec![solid_wallpaper(64, 64, 0xff80_a0c0)]);
        assert!(desktop.render(&mut backend).unwrap());
        let plain = backend.framebuffer().to_vec();
        let item = Rect {
            x: 20,
            y: 20,
            width: 10,
            height: 10,
        };
        desktop.set_reader_overlay(Some(item), false);
        assert!(
            desktop
                .pending_damage
                .iter()
                .all(|rect| rect.width <= 18 && rect.height <= 18),
            "only the ring's edges are damaged: {:?}",
            desktop.pending_damage
        );
        assert!(desktop.render(&mut backend).unwrap());
        let at =
            |backend: &mut HeadlessBackend, x: usize, y: usize| backend.framebuffer()[y * 64 + x];
        assert_ne!(
            at(&mut backend, 18, 25),
            0xff80_a0c0,
            "the ring left of the item"
        );
        assert_eq!(
            at(&mut backend, 25, 25),
            0xff80_a0c0,
            "the item itself stays visible"
        );
        assert_eq!(at(&mut backend, 5, 5), 0xff80_a0c0);
        desktop.set_reader_overlay(Some(item), true);
        assert!(desktop.render(&mut backend).unwrap());
        assert!(
            backend
                .framebuffer()
                .iter()
                .all(|&pixel| pixel == 0xff00_0000)
        );
        desktop.set_reader_overlay(None, false);
        assert!(desktop.render(&mut backend).unwrap());
        assert!(backend.framebuffer() == &plain[..], "the ring is gone too");
        desktop.set_reader_overlay(None, false);
        assert!(!desktop.render(&mut backend).unwrap(), "nothing changed");
    }

    fn magnifier_config(mode: &str) -> crystal_config::Config {
        let mut config = crystal_config::Config::default();
        config.preferences.insert("magnifier".into(), mode.into());
        config
    }

    #[test]
    fn magnifier_and_colour_filter_leave_captures_plain() {
        let (w, h) = (640, 400);
        let mut plain_backend = HeadlessBackend::new(w, h).unwrap();
        let mut plain = DesktopState::new(w, h);
        plain.set_layers(scene());
        assert!(plain.render(&mut plain_backend).unwrap());

        let mut backend = HeadlessBackend::new(w, h).unwrap();
        let mut desktop = DesktopState::new(w, h);
        desktop.set_layers(scene());
        assert!(desktop.render(&mut backend).unwrap());
        desktop.update_magnifier(|m| m.configure(&magnifier_config("Full screen")));
        assert!(desktop.has_pending_damage());
        assert!(desktop.render(&mut backend).unwrap());
        assert!(backend.framebuffer() != plain_backend.framebuffer());
        assert!(desktop.captured(&mut backend) == plain_backend.framebuffer());
        assert!(!desktop.render(&mut backend).unwrap());

        // With the cursor on a plane, panning composes nothing.
        desktop.hardware_cursor = Some(true);
        let composed = desktop.frame_count();
        desktop.handle_input(InputEvent::PointerMotion { x: 5.0, y: 5.0 });
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(desktop.frame_count(), composed);
        assert_eq!(desktop.last_damaged_pixels(), 0);
        desktop.hardware_cursor = Some(false);

        // Off: the extra buffer goes and the screen is as composed.
        desktop.handle_input(InputEvent::PointerMotion {
            x: f64::from(w) / 2.0,
            y: f64::from(h) / 2.0,
        });
        desktop.update_magnifier(|m| m.configure(&magnifier_config("Off")));
        assert!(desktop.render(&mut backend).unwrap());
        assert!(desktop.scene.is_empty());
        assert!(backend.framebuffer() == plain_backend.framebuffer());

        // Colour filter also changes the screen without affecting captures.
        let mut backend = HeadlessBackend::new(64, 64).unwrap();
        let mut desktop = DesktopState::new(64, 64);
        desktop.set_layers(vec![solid_wallpaper(64, 64, 0xff80_a0c0)]);
        desktop.set_color_filter(ColorFilter::Inverted);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.framebuffer()[0], 0xff7f_5f3f);
        assert_eq!(desktop.captured(&mut backend)[0], 0xff80_a0c0);
        desktop.set_color_filter(ColorFilter::Off);
        assert!(desktop.render(&mut backend).unwrap());
        assert_eq!(backend.framebuffer()[0], 0xff80_a0c0);
    }

    #[test]
    fn a_pointer_too_large_for_the_plane_is_drawn_into_frames() {
        let mut backend = PlaneBackend {
            inner: HeadlessBackend::new(200, 200).unwrap(),
            image: None,
            moves: Vec::new(),
        };
        let mut desktop = DesktopState::new(200, 200);
        desktop.set_layers(vec![solid_wallpaper(200, 200, 0xff80_a0c0)]);
        desktop.render(&mut backend).unwrap();
        assert_eq!(desktop.hardware_cursor, Some(true));
        desktop.set_pointer_scale(2.0);
        desktop.update_magnifier(|m| m.configure(&magnifier_config("Lens")));
        for _ in 0..4 {
            desktop.update_magnifier(|m| m.step(true));
        }
        desktop.render(&mut backend).unwrap();
        assert_eq!(desktop.hardware_cursor, Some(false));
        desktop.update_magnifier(|m| m.configure(&magnifier_config("Off")));
        desktop.render(&mut backend).unwrap();
        assert_eq!(desktop.hardware_cursor, Some(true));
        assert!(
            backend
                .inner
                .framebuffer()
                .iter()
                .all(|p| *p == 0xff80_a0c0)
        );
    }

    #[test]
    fn jelly_window_deforms_strips_and_clears_damage_on_settle() {
        let bg = 0xff20_3040;
        let win_color = 0xffe0_5030;
        let (w, h) = (320u32, 240u32);
        let win_layer = |jelly: crate::jelly::JellyWarp| SurfaceLayer {
            patched: None,
            client_id: 1,
            surface_id: 1,
            x: 100,
            y: 60,
            width: 120,
            height: 120,
            pixels: Arc::from(vec![win_color; 120 * 120]),
            kind: LayerKind::Application,
            argb: false,
            decoration: Some(DecorationMetadata {
                focused: true,
                jelly,
                ..DecorationMetadata::default()
            }),
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            buffer_transform: BufferTransform::default(),
            buffer_size: Some((120, 120)),
            scale_buffer: false,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
        };

        let plain = win_layer(crate::jelly::JellyWarp::NONE);
        let warp = crate::jelly::JellyWarp::new(-24.0, 0.0, 0.0);
        let warped = win_layer(warp);
        let plain_dmg = layer_damage(&plain);
        let warped_dmg = layer_damage(&warped);
        assert_eq!(warped_dmg.x, plain_dmg.x - 24);
        assert_eq!(warped_dmg.width, plain_dmg.width + 24);

        let mut backend = HeadlessBackend::new(w, h).unwrap();
        let mut desktop = DesktopState::new(w, h);
        desktop.set_blur_enabled(false);
        desktop.set_layers(vec![solid_wallpaper(w, h, bg), warped]);
        assert!(desktop.render(&mut backend).unwrap());

        // Bottom strip shifted left into x=85..95 at y=165 (outside nominal x=100..220).
        let shifted_pixel = backend.framebuffer()[(165 * w + 88) as usize];
        assert_eq!(
            shifted_pixel, win_color,
            "bottom of jelly window should trail to the left"
        );

        // Settling back to NONE restores the wallpaper cleanly with zero trails.
        desktop.set_layers(vec![solid_wallpaper(w, h, bg), plain]);
        assert!(desktop.render(&mut backend).unwrap());
        let mut ref_backend = HeadlessBackend::new(w, h).unwrap();
        let mut ref_desktop = DesktopState::new(w, h);
        ref_desktop.set_blur_enabled(false);
        ref_desktop.set_layers(vec![
            solid_wallpaper(w, h, bg),
            win_layer(crate::jelly::JellyWarp::NONE),
        ]);
        assert!(ref_desktop.render(&mut ref_backend).unwrap());
        assert_eq!(
            backend.framebuffer(),
            ref_backend.framebuffer(),
            "settled jelly window must match an unwarped frame pixel for pixel"
        );
    }

    #[test]
    fn procedural_wallpaper_renders_on_demand_after_releasing_cpu_buffer_and_dormant_wake() {
        let (w, h) = (96, 64);
        let preset = crystal_config::WallpaperPreset::Aurora;
        let full_pixels = crystal_renderer::ProceduralWallpaper::Aurora.render(w, h);
        let mut wp = solid_wallpaper(w, h, 0);
        wp.pixels = Arc::from(full_pixels.clone());
        wp.history.commit = 1;

        let mut backend = HeadlessBackend::new(w, h).unwrap();
        let mut desktop = DesktopState::new(w, h);
        desktop.set_wallpaper_preset(Some(preset));
        desktop.set_layers(vec![wp]);
        assert!(desktop.render(&mut backend).unwrap());
        let first_frame = backend.framebuffer().to_vec();
        // Pixels away from the default cursor position match the procedural preset.
        assert_eq!(first_frame[0], full_pixels[0]);

        // Software procedural wallpaper releases its full-screen CPU buffer
        // once GlassCache and luma grid are built.
        let released = desktop.release_uploaded_wallpaper(&backend);
        assert!(
            released.is_some(),
            "procedural preset should release full-screen wallpaper pixels on software backend"
        );
        assert!(
            desktop.layers[0].pixels.is_empty(),
            "wallpaper layer pixels must be empty after release"
        );

        // Going dormant (blanked / lid-closed) frees glass and blur caches.
        desktop.release_dormant_buffers();
        assert!(!desktop.glass_cache.is_valid());

        // Waking rebuilds GlassCache from the procedural preset and repaints
        // identically without needing the shell to re-upload pixels.
        backend.framebuffer().fill(0);
        assert!(desktop.render(&mut backend).unwrap());
        assert!(desktop.glass_cache.is_valid());
        assert_eq!(backend.framebuffer(), first_frame.as_slice());
    }
}
