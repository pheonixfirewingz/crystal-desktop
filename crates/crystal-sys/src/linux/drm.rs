//! Legacy DRM/KMS mode setting with CPU-mapped dumb buffers.
//!
//! The software path needs only the legacy KMS ioctls: resource and
//! connector discovery, dumb XRGB8888 framebuffers, `SETCRTC`, event-driven
//! `PAGE_FLIP`, and the legacy cursor plane (`MODE_CURSOR`), so pointer
//! motion moves a plane instead of redrawing anything.
//!
//! Colour goes through the same legacy interface: `SETGAMMA` programs the
//! CRTC's gamma table (Night Light, ICC calibration), the CRTC's `CTM`
//! property its colour matrix (colour filters), and connector
//! properties set through `OBJ_SETPROPERTY` switch the signal to HDR
//! (`HDR_OUTPUT_METADATA`, `Colorspace`, `max bpc`).
//!
//! The one atomic request is a refresh change ([`Card::set_refresh`]): only
//! an atomic commit can ask for one that does not blank the display.

use super::ffi::{self, IOC_READ, IOC_WRITE, ioc, ioctl_ptr};
use crate::shm::Mapping;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::sync::Arc;

const fn drm_iowr<T>(number: u8) -> usize {
    ioc(IOC_READ | IOC_WRITE, b'd', number, std::mem::size_of::<T>())
}

const GET_CAP: usize = drm_iowr::<GetCap>(0x0c);
const SET_MASTER: usize = ioc(0, b'd', 0x1e, 0);
const DROP_MASTER: usize = ioc(0, b'd', 0x1f, 0);
const GET_RESOURCES: usize = drm_iowr::<CardResources>(0xa0);
const GET_CRTC: usize = drm_iowr::<ModeCrtc>(0xa1);
const SET_CRTC: usize = drm_iowr::<ModeCrtc>(0xa2);
const GET_ENCODER: usize = drm_iowr::<GetEncoder>(0xa6);
const GET_CONNECTOR: usize = drm_iowr::<GetConnector>(0xa7);
const ADD_FB: usize = drm_iowr::<FbCommand>(0xae);
const REMOVE_FB: usize = drm_iowr::<u32>(0xaf);
const PAGE_FLIP: usize = drm_iowr::<PageFlip>(0xb0);
const CREATE_DUMB: usize = drm_iowr::<CreateDumb>(0xb2);
const MAP_DUMB: usize = drm_iowr::<MapDumb>(0xb3);
const DESTROY_DUMB: usize = drm_iowr::<u32>(0xb4);
const MODE_CURSOR: usize = drm_iowr::<ModeCursor>(0xa3);
const GEM_CLOSE: usize = ioc(IOC_WRITE, b'd', 0x09, std::mem::size_of::<GemClose>());
const PRIME_FD_TO_HANDLE: usize = drm_iowr::<PrimeHandle>(0x2e);
const ADD_FB2: usize = drm_iowr::<FbCommand2>(0xb8);
const SYNCOBJ_CREATE: usize = drm_iowr::<SyncobjCreate>(0xbf);
const SYNCOBJ_DESTROY: usize = drm_iowr::<SyncobjDestroy>(0xc0);
const SYNCOBJ_HANDLE_TO_FD: usize = drm_iowr::<SyncobjHandle>(0xc1);
const SYNCOBJ_FD_TO_HANDLE: usize = drm_iowr::<SyncobjHandle>(0xc2);
const SYNCOBJ_TIMELINE_WAIT: usize = drm_iowr::<SyncobjTimelineWait>(0xca);
const SYNCOBJ_TRANSFER: usize = drm_iowr::<SyncobjTransfer>(0xcc);
const SYNCOBJ_TIMELINE_SIGNAL: usize = drm_iowr::<SyncobjTimelineArray>(0xcd);
const GET_GAMMA: usize = drm_iowr::<CrtcLut>(0xa4);
const SET_GAMMA: usize = drm_iowr::<CrtcLut>(0xa5);
const GET_PROPERTY: usize = drm_iowr::<GetProperty>(0xaa);
const GET_PROP_BLOB: usize = drm_iowr::<GetBlob>(0xac);
const GET_PLANE_RESOURCES: usize = drm_iowr::<PlaneResources>(0xb5);
const GET_PLANE: usize = drm_iowr::<GetPlane>(0xb6);
const ATOMIC: usize = drm_iowr::<Atomic>(0xbc);
const SET_CLIENT_CAP: usize = ioc(IOC_WRITE, b'd', 0x0d, std::mem::size_of::<GetCap>());
const OBJ_GET_PROPERTIES: usize = drm_iowr::<ObjGetProperties>(0xb9);
const OBJ_SET_PROPERTY: usize = drm_iowr::<ObjSetProperty>(0xba);
const CREATE_PROP_BLOB: usize = drm_iowr::<CreateBlob>(0xbd);
const DESTROY_PROP_BLOB: usize = drm_iowr::<u32>(0xbe);
const FB_MODIFIERS: u32 = 2;
const OBJECT_CONNECTOR: u32 = 0xc0c0_c0c0;
const OBJECT_CRTC: u32 = 0xcccc_cccc;
const OBJECT_PLANE: u32 = 0xeeee_eeee;
const PROP_RANGE: u32 = 1 << 1;
const PROP_ENUM: u32 = 1 << 3;
/// `HDMI_STATIC_METADATA_TYPE1` and the SMPTE ST 2084 EOTF.
const STATIC_METADATA_TYPE1: u8 = 0;
const EOTF_ST2084: u8 = 2;
/// Gamma tables Crystal programs or saves at most (real CRTCs have 256–4096).
const MAX_GAMMA_SIZE: u32 = 1 << 16;
/// Largest EDID read (256 blocks would be 32 KiB; real ones are 256–512 B).
const MAX_EDID_BYTES: u32 = 32 << 10;

const CAP_CURSOR_WIDTH: u64 = 0x8;
const CAP_CURSOR_HEIGHT: u64 = 0x9;
const CAP_SYNCOBJ_TIMELINE: u64 = 0x14;
const SYNCOBJ_HANDLE_TO_FD_EXPORT_SYNC_FILE: u32 = 1 << 0;
const SYNCOBJ_WAIT_FOR_SUBMIT: u32 = 1 << 1;
const SYNCOBJ_WAIT_AVAILABLE: u32 = 1 << 2;
const CURSOR_BO: u32 = 0x01;
const CURSOR_MOVE: u32 = 0x02;

const CONNECTED: u32 = 1;
const MODE_TYPE_PREFERRED: u32 = 1 << 3;
const MODE_FLAG_INTERLACE: u32 = 1 << 4;
const MODE_FLAG_DOUBLE_SCAN: u32 = 1 << 5;
const PAGE_FLIP_EVENT: u32 = 1;
const PAGE_FLIP_ASYNC: u32 = 2;
const CAP_ASYNC_PAGE_FLIP: u64 = 0x7;
const CLIENT_CAP_UNIVERSAL_PLANES: u64 = 2;
const CLIENT_CAP_ATOMIC: u64 = 3;
const PLANE_TYPE_PRIMARY: u64 = 1;
/// Largest `IN_FORMATS` blob read (a few KiB in practice).
const MAX_FORMATS_BYTES: u32 = 64 << 10;
const EVENT_FLIP_COMPLETE: u32 = 2;
const CONNECTOR_LVDS: u32 = 7;
/// `drm_connector_enum_list`'s names, indexed by `DRM_MODE_CONNECTOR_*`.
const CONNECTOR_NAMES: [&str; 22] = [
    "Unknown",
    "VGA",
    "DVI-I",
    "DVI-D",
    "DVI-A",
    "Composite",
    "SVIDEO",
    "LVDS",
    "Component",
    "DIN",
    "DP",
    "HDMI-A",
    "HDMI-B",
    "TV",
    "eDP",
    "Virtual",
    "DSI",
    "DPI",
    "Writeback",
    "SPI",
    "USB",
    "Unknown",
];

/// The kernel's name for a connector (`HDMI-A-1`).
fn connector_name(connector_type: u32, type_id: u32) -> String {
    let kind = CONNECTOR_NAMES
        .get(connector_type as usize)
        .copied()
        .unwrap_or("Unknown");
    format!("{kind}-{type_id}")
}
const CONNECTOR_EDP: u32 = 14;
const CONNECTOR_DSI: u32 = 16;

#[repr(C)]
#[derive(Default)]
struct CardResources {
    fb_ids: u64,
    crtc_ids: u64,
    connector_ids: u64,
    encoder_ids: u64,
    count_fbs: u32,
    count_crtcs: u32,
    count_connectors: u32,
    count_encoders: u32,
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
}

#[repr(C)]
#[derive(Default)]
struct PlaneResources {
    plane_ids: u64,
    count_planes: u32,
}

#[repr(C)]
#[derive(Default)]
struct GetPlane {
    plane_id: u32,
    crtc_id: u32,
    fb_id: u32,
    possible_crtcs: u32,
    gamma_size: u32,
    count_format_types: u32,
    format_types: u64,
}

#[repr(C)]
#[derive(Default)]
struct Atomic {
    flags: u32,
    count_objs: u32,
    objs: u64,
    count_props: u64,
    props: u64,
    prop_values: u64,
    reserved: u64,
    user_data: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ModeInfo {
    clock: u32,
    hdisplay: u16,
    hsync_start: u16,
    hsync_end: u16,
    htotal: u16,
    hskew: u16,
    vdisplay: u16,
    vsync_start: u16,
    vsync_end: u16,
    vtotal: u16,
    vscan: u16,
    vrefresh: u32,
    flags: u32,
    kind: u32,
    name: [u8; 32],
}

#[repr(C)]
#[derive(Default)]
struct ModeCrtc {
    set_connectors: u64,
    count_connectors: u32,
    crtc_id: u32,
    fb_id: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: ModeInfo,
}

#[repr(C)]
#[derive(Default)]
struct GetEncoder {
    encoder_id: u32,
    encoder_type: u32,
    crtc_id: u32,
    possible_crtcs: u32,
    possible_clones: u32,
}

#[repr(C)]
#[derive(Default)]
struct GetConnector {
    encoders: u64,
    modes: u64,
    props: u64,
    prop_values: u64,
    count_modes: u32,
    count_props: u32,
    count_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_width: u32,
    mm_height: u32,
    subpixel: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct FbCommand {
    fb_id: u32,
    width: u32,
    height: u32,
    pitch: u32,
    bpp: u32,
    depth: u32,
    handle: u32,
}

#[repr(C)]
#[derive(Default)]
struct PageFlip {
    crtc_id: u32,
    fb_id: u32,
    flags: u32,
    reserved: u32,
    user_data: u64,
}

#[repr(C)]
#[derive(Default)]
struct CreateDumb {
    height: u32,
    width: u32,
    bpp: u32,
    flags: u32,
    handle: u32,
    pitch: u32,
    size: u64,
}

#[repr(C)]
#[derive(Default)]
struct GemClose {
    handle: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct PrimeHandle {
    handle: u32,
    flags: u32,
    fd: i32,
}

#[repr(C)]
#[derive(Default)]
struct FbCommand2 {
    fb_id: u32,
    width: u32,
    height: u32,
    pixel_format: u32,
    flags: u32,
    handles: [u32; 4],
    pitches: [u32; 4],
    offsets: [u32; 4],
    modifier: [u64; 4],
}

#[repr(C)]
#[derive(Default)]
struct GetCap {
    capability: u64,
    value: u64,
}

#[repr(C)]
#[derive(Default)]
struct ModeCursor {
    flags: u32,
    crtc_id: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    handle: u32,
}

#[repr(C)]
#[derive(Default)]
struct MapDumb {
    handle: u32,
    pad: u32,
    offset: u64,
}

#[repr(C)]
#[derive(Default)]
struct CrtcLut {
    crtc_id: u32,
    gamma_size: u32,
    red: u64,
    green: u64,
    blue: u64,
}

#[repr(C)]
#[derive(Default)]
struct GetProperty {
    values: u64,
    enum_blobs: u64,
    prop_id: u32,
    flags: u32,
    name: [u8; 32],
    count_values: u32,
    count_enum_blobs: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct PropertyEnum {
    value: u64,
    name: [u8; 32],
}

#[repr(C)]
#[derive(Default)]
struct GetBlob {
    blob_id: u32,
    length: u32,
    data: u64,
}

#[repr(C)]
#[derive(Default)]
struct ObjGetProperties {
    props: u64,
    prop_values: u64,
    count_props: u32,
    obj_id: u32,
    obj_type: u32,
}

#[repr(C)]
#[derive(Default)]
struct ObjSetProperty {
    value: u64,
    prop_id: u32,
    obj_id: u32,
    obj_type: u32,
}

#[repr(C)]
#[derive(Default)]
struct CreateBlob {
    data: u64,
    length: u32,
    blob_id: u32,
}

/// `struct hdr_output_metadata` with its HDMI static metadata type 1
/// infoframe (`linux/hdmi.h`), as the kernel expects the blob.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct HdrOutputMetadata {
    metadata_type: u32,
    eotf: u8,
    infoframe_type: u8,
    /// x, y for red, green, blue, in 0.00002 units.
    display_primaries: [[u16; 2]; 3],
    white_point: [u16; 2],
    /// cd/m².
    max_display_mastering_luminance: u16,
    /// 0.0001 cd/m².
    min_display_mastering_luminance: u16,
    max_cll: u16,
    max_fall: u16,
}

/// One connector or CRTC property: its id, current value, and (for enums) the
/// value of each name.
struct Property {
    id: u32,
    value: u64,
    enums: Vec<(String, u64)>,
    range: Option<(u64, u64)>,
}

/// One connected display with the CRTC and preferred mode Crystal drives.
#[derive(Clone)]
pub struct Output {
    pub connector: u32,
    pub crtc: u32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    /// Built-in laptop panel (eDP, LVDS, or DSI).
    pub internal: bool,
    /// The connector's kernel name, as in `/sys/class/drm` (`eDP-1`,
    /// `HDMI-A-1`, `DP-2`).
    pub name: String,
    /// The picture's physical size in millimetres (0: unknown).
    pub mm_width: u32,
    pub mm_height: u32,
    mode: ModeInfo,
    /// Modes of the same size: the preferred one, then every progressive one.
    modes: Vec<ModeInfo>,
}

impl ModeInfo {
    /// The exact vertical refresh in mHz.
    fn refresh_mhz(&self) -> u32 {
        let total = u64::from(self.htotal) * u64::from(self.vtotal);
        if total == 0 {
            return self.vrefresh * 1000;
        }
        ((u64::from(self.clock) * 1_000_000 + total / 2) / total) as u32
    }
}

impl Output {
    /// The current refresh rate in mHz.
    pub fn refresh_mhz(&self) -> u32 {
        self.mode.refresh_mhz()
    }

    /// Refresh rates in mHz the display offers at the current size.
    pub fn refresh_rates(&self) -> Vec<u32> {
        let mut rates: Vec<u32> = self.modes.iter().map(ModeInfo::refresh_mhz).collect();
        rates.sort_unstable();
        rates.dedup();
        rates
    }
}

/// The page flips completed in one read of DRM events.
fn parse_flip_events(events: &[u8]) -> Vec<crate::drm::Flip> {
    let mut flips = Vec::new();
    let mut offset = 0;
    while let (Some(kind), Some(length)) = (
        super::bytes::u32_at(events, offset),
        super::bytes::u32_at(events, offset + 4),
    ) {
        let length = length as usize;
        if length < 8 {
            break;
        }
        if kind == EVENT_FLIP_COMPLETE {
            // `drm_event_vblank`: user data, then the vblank's `tv_sec`,
            // `tv_usec` (CLOCK_MONOTONIC), sequence, and CRTC (Linux 4.12+;
            // 0 before).
            let field = |at: usize| super::bytes::u32_at(events, offset + at);
            let crtc = field(28).unwrap_or(0);
            flips.push(match (field(16), field(20), field(24)) {
                (Some(seconds), Some(micros), Some(sequence)) => crate::drm::Flip {
                    time: std::time::Duration::new(u64::from(seconds), micros.min(999_999) * 1000),
                    sequence,
                    crtc,
                },
                _ => crate::drm::Flip {
                    time: crate::time::monotonic(),
                    sequence: 0,
                    crtc,
                },
            });
        }
        offset += length;
    }
    flips
}

/// One CRTC for each output, in order, from its candidates (preferred
/// first), never giving two outputs the same CRTC. An output whose
/// candidates are all taken gets `None`; earlier outputs win, but an
/// earlier output gives up its preferred CRTC when another candidate
/// lets a later one be driven too (augmenting paths, as in bipartite
/// matching).
pub(crate) fn assign_crtcs(candidates: &[Vec<u32>]) -> Vec<Option<u32>> {
    fn place(
        output: usize,
        candidates: &[Vec<u32>],
        owner: &mut HashMap<u32, usize>,
        seen: &mut Vec<u32>,
    ) -> bool {
        for &crtc in &candidates[output] {
            if seen.contains(&crtc) {
                continue;
            }
            seen.push(crtc);
            let free = match owner.get(&crtc) {
                None => true,
                Some(&other) => place(other, candidates, owner, seen),
            };
            if free {
                owner.insert(crtc, output);
                return true;
            }
        }
        false
    }
    let mut owner: HashMap<u32, usize> = HashMap::new();
    for output in 0..candidates.len() {
        place(output, candidates, &mut owner, &mut Vec::new());
    }
    let mut assigned = vec![None; candidates.len()];
    for (crtc, output) in owner {
        assigned[output] = Some(crtc);
    }
    assigned
}

/// The (fourcc, modifier) pairs of a `struct drm_format_modifier_blob`.
fn parse_in_formats(blob: &[u8]) -> Vec<(u32, u64)> {
    let u32_at = |offset| super::bytes::u32_at(blob, offset);
    let u64_at = |offset| super::bytes::u64_at(blob, offset);
    let header = |index: usize| u32_at(index * 4).map(|value| value as usize);
    let (Some(formats), Some(formats_at), Some(modifiers), Some(modifiers_at)) =
        (header(2), header(3), header(4), header(5))
    else {
        return Vec::new();
    };
    let mut pairs = Vec::new();
    for index in 0..modifiers.min(blob.len() / 24) {
        let entry = modifiers_at.saturating_add(index * 24);
        // `struct drm_format_modifier`: a mask over 64 formats from `first`.
        let (Some(mask), Some(first), Some(modifier)) = (
            u64_at(entry),
            u32_at(entry.saturating_add(8)),
            u64_at(entry.saturating_add(16)),
        ) else {
            break;
        };
        for bit in (0..64).filter(|bit| mask & (1 << bit) != 0) {
            let format = first as usize + bit;
            if format < formats
                && let Some(fourcc) = u32_at(formats_at.saturating_add(format * 4))
            {
                pairs.push((fourcc, modifier));
            }
        }
    }
    pairs
}

/// The CRTC configuration found before Crystal took over, restored on exit
/// so the text console reappears.
pub struct CrtcState {
    crtc: ModeCrtc,
    connector: u32,
}

/// A KMS framebuffer: a mapped XRGB8888 dumb buffer Crystal draws into
/// with the CPU, or a GPU-rendered dma-buf (no mapping).
pub struct Framebuffer {
    fb_id: u32,
    handle: u32,
    pitch: u32,
    mapping: Option<Mapping>,
}

impl Framebuffer {
    pub fn pitch(&self) -> u32 {
        self.pitch
    }

    /// The pixels of a dumb buffer; empty for an imported dma-buf.
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        self.mapping.as_mut().map_or(&mut [], Mapping::bytes_mut)
    }

    /// The pixels of a dumb buffer as 32-bit words; empty for an imported dma-buf.
    pub fn pixels_mut(&mut self) -> &mut [u32] {
        self.mapping.as_mut().map_or(&mut [], Mapping::pixels_mut)
    }
}

/// A mapped ARGB8888 (premultiplied) dumb buffer for the cursor plane.
pub struct Cursor {
    handle: u32,
    width: u32,
    height: u32,
    pitch: u32,
    mapping: Mapping,
}

impl Cursor {
    /// Image size the device scans out for the cursor plane.
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn pitch(&self) -> u32 {
        self.pitch
    }

    pub fn bytes_mut(&mut self) -> &mut [u8] {
        self.mapping.bytes_mut()
    }
}

/// An open DRM primary node.
pub struct Card {
    /// Shared with [`SyncobjDevice`]s made by [`Card::syncobj_device`].
    file: Arc<File>,
    /// Each connector's `max bpc` before HDR raised it, keyed by connector id.
    saved_max_bpc: std::sync::Mutex<std::collections::HashMap<u32, u64>>,
    /// Each connector's `Broadcast RGB` before HDR forced Full range.
    saved_broadcast_rgb: std::sync::Mutex<std::collections::HashMap<u32, u64>>,
}

impl Card {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(ffi::O_CLOEXEC | ffi::O_NONBLOCK)
            .open(path)?;
        Ok(Self {
            file: Arc::new(file),
            saved_max_bpc: std::sync::Mutex::new(std::collections::HashMap::new()),
            saved_broadcast_rgb: std::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    fn fd(&self) -> i32 {
        self.file.as_raw_fd()
    }

    /// Timeline syncobjs on this card's own descriptor, so explicit sync
    /// needs no further DRM node open.
    pub fn syncobj_device(&self) -> io::Result<SyncobjDevice> {
        SyncobjDevice::on(Arc::clone(&self.file))
    }

    /// Connected outputs, built-in panels first, each with its preferred
    /// mode and a CRTC its encoder can drive.
    pub fn outputs(&self) -> io::Result<Vec<Output>> {
        let mut resources = CardResources::default();
        // SAFETY: `GET_RESOURCES` reads and writes one `drm_mode_card_res`; with every count 0 the
        // kernel only fills the counts and follows no pointer.
        unsafe { ioctl_ptr(self.fd(), GET_RESOURCES, &mut resources) }?;
        // A hotplug between the two calls can grow the counts; the kernel
        // then fills nothing. Ask once more with the new counts.
        let mut attempt = 0;
        let (crtcs, connectors) = loop {
            let mut crtcs = vec![0u32; resources.count_crtcs as usize];
            let mut connectors = vec![0u32; resources.count_connectors as usize];
            let mut encoders = vec![0u32; resources.count_encoders as usize];
            let mut listed = CardResources {
                crtc_ids: crtcs.as_mut_ptr() as u64,
                connector_ids: connectors.as_mut_ptr() as u64,
                encoder_ids: encoders.as_mut_ptr() as u64,
                count_crtcs: resources.count_crtcs,
                count_connectors: resources.count_connectors,
                count_encoders: resources.count_encoders,
                ..CardResources::default()
            };
            // SAFETY: `listed` is a `drm_mode_card_res` whose id pointers address vectors
            // holding exactly the counts given, so the kernel writes at most that many ids
            // into live memory.
            unsafe { ioctl_ptr(self.fd(), GET_RESOURCES, &mut listed) }?;
            let grew = listed.count_crtcs > resources.count_crtcs
                || listed.count_connectors > resources.count_connectors
                || listed.count_encoders > resources.count_encoders;
            if grew && attempt == 0 {
                attempt += 1;
                resources = CardResources {
                    count_crtcs: listed.count_crtcs,
                    count_connectors: listed.count_connectors,
                    count_encoders: listed.count_encoders,
                    ..CardResources::default()
                };
                continue;
            }
            crtcs.truncate(listed.count_crtcs.min(resources.count_crtcs) as usize);
            connectors.truncate(listed.count_connectors.min(resources.count_connectors) as usize);
            break (crtcs, connectors);
        };
        let mut found = Vec::new();
        // An ID the kernel left unfilled (a second hotplug) is skipped; the
        // next hotplug event lists again.
        for connector in connectors.into_iter().filter(|&id| id != 0) {
            match self.connected_output(connector, &crtcs) {
                Ok(Some(output)) => found.push(output),
                Ok(None) => {}
                // Unplugged since it was listed.
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        // Built-in panels first, then by connector: each output gets a
        // CRTC no earlier one took.
        found.sort_by_key(|(output, _)| (!output.internal, output.connector));
        let wanted: Vec<Vec<u32>> = found.iter().map(|(_, crtcs)| crtcs.clone()).collect();
        let assigned = assign_crtcs(&wanted);
        Ok(found
            .into_iter()
            .zip(assigned)
            .filter_map(|((mut output, _), crtc)| {
                output.crtc = crtc?;
                Some(output)
            })
            .collect())
    }

    /// A connected connector's output and the CRTCs that can drive it,
    /// the one driving it now first. `crtc` is left 0 for
    /// [`assign_crtcs`].
    fn connected_output(
        &self,
        connector_id: u32,
        crtcs: &[u32],
    ) -> io::Result<Option<(Output, Vec<u32>)>> {
        let mut probe = GetConnector {
            connector_id,
            ..GetConnector::default()
        };
        // SAFETY: `GET_CONNECTOR` reads and writes one `drm_mode_get_connector`; with every count
        // 0 the kernel follows no pointer.
        unsafe { ioctl_ptr(self.fd(), GET_CONNECTOR, &mut probe) }?;
        if probe.connection != CONNECTED || probe.count_modes == 0 {
            return Ok(None);
        }
        let mut modes = vec![ModeInfo::default(); probe.count_modes as usize];
        let mut encoders = vec![0u32; probe.count_encoders as usize];
        let mut connector = GetConnector {
            connector_id,
            modes: modes.as_mut_ptr() as u64,
            count_modes: probe.count_modes,
            encoders: encoders.as_mut_ptr() as u64,
            count_encoders: probe.count_encoders,
            ..GetConnector::default()
        };
        // SAFETY: `connector` is a `drm_mode_get_connector` whose `modes` and `encoders` point to
        // vectors holding `count_modes` and `count_encoders` entries; the kernel writes at most
        // that many.
        unsafe { ioctl_ptr(self.fd(), GET_CONNECTOR, &mut connector) }?;
        // A hotplug between the two calls can change the counts; the kernel
        // then fills nothing, which the bounds below treat as absent.
        modes.truncate(connector.count_modes.min(probe.count_modes) as usize);
        encoders.truncate(connector.count_encoders.min(probe.count_encoders) as usize);
        let Some(mode) = modes
            .iter()
            .find(|mode| mode.kind & MODE_TYPE_PREFERRED != 0)
            .or_else(|| modes.first())
            .copied()
        else {
            return Ok(None);
        };
        let candidates = self.crtcs_for(&connector, &encoders, crtcs)?;
        if candidates.is_empty() {
            return Ok(None);
        }
        Ok(Some((
            Output {
                connector: connector_id,
                crtc: 0,
                name: connector_name(connector.connector_type, connector.connector_type_id),
                mm_width: connector.mm_width,
                mm_height: connector.mm_height,
                width: u32::from(mode.hdisplay),
                height: u32::from(mode.vdisplay),
                refresh_hz: mode.vrefresh,
                internal: matches!(
                    connector.connector_type,
                    CONNECTOR_LVDS | CONNECTOR_EDP | CONNECTOR_DSI
                ),
                mode,
                modes: std::iter::once(mode)
                    .chain(modes.into_iter().filter(|other| {
                        (other.hdisplay, other.vdisplay) == (mode.hdisplay, mode.vdisplay)
                            && other.flags & (MODE_FLAG_INTERLACE | MODE_FLAG_DOUBLE_SCAN) == 0
                    }))
                    .collect(),
            },
            candidates,
        )))
    }

    /// The CRTCs that can drive `connector`: the one its encoder drives
    /// now, then every one its encoders can use.
    fn crtcs_for(
        &self,
        connector: &GetConnector,
        encoders: &[u32],
        crtcs: &[u32],
    ) -> io::Result<Vec<u32>> {
        let mut candidates = Vec::new();
        if connector.encoder_id != 0 {
            let mut encoder = GetEncoder {
                encoder_id: connector.encoder_id,
                ..GetEncoder::default()
            };
            // SAFETY: `GET_ENCODER` reads and writes one `drm_mode_get_encoder`, which holds no
            // pointer.
            unsafe { ioctl_ptr(self.fd(), GET_ENCODER, &mut encoder) }?;
            if encoder.crtc_id != 0 {
                candidates.push(encoder.crtc_id);
            }
        }
        for &encoder_id in encoders {
            let mut encoder = GetEncoder {
                encoder_id,
                ..GetEncoder::default()
            };
            // SAFETY: `GET_ENCODER` reads and writes one `drm_mode_get_encoder`, which holds no
            // pointer.
            unsafe { ioctl_ptr(self.fd(), GET_ENCODER, &mut encoder) }?;
            for (_, &crtc) in crtcs
                .iter()
                .enumerate()
                .filter(|(index, _)| *index < 32 && encoder.possible_crtcs & (1 << index) != 0)
            {
                if !candidates.contains(&crtc) {
                    candidates.push(crtc);
                }
            }
        }
        Ok(candidates)
    }

    pub fn create_framebuffer(&self, width: u32, height: u32) -> io::Result<Framebuffer> {
        let mut dumb = CreateDumb {
            width,
            height,
            bpp: 32,
            ..CreateDumb::default()
        };
        // SAFETY: `CREATE_DUMB` reads and writes one `drm_mode_create_dumb`, which holds no
        // pointer.
        unsafe { ioctl_ptr(self.fd(), CREATE_DUMB, &mut dumb) }?;
        let release = |card: &Self| {
            let mut handle = dumb.handle;
            // SAFETY: `DESTROY_DUMB` reads one `drm_mode_destroy_dumb`, a single `u32` handle.
            let _ = unsafe { ioctl_ptr(card.fd(), DESTROY_DUMB, &mut handle) };
        };
        let mut command = FbCommand {
            width,
            height,
            pitch: dumb.pitch,
            bpp: 32,
            depth: 24,
            handle: dumb.handle,
            ..FbCommand::default()
        };
        // SAFETY: `ADD_FB` reads and writes one `drm_mode_fb_cmd`, which holds no pointer.
        if let Err(error) = unsafe { ioctl_ptr(self.fd(), ADD_FB, &mut command) } {
            release(self);
            return Err(error);
        }
        let mut map = MapDumb {
            handle: dumb.handle,
            ..MapDumb::default()
        };
        // SAFETY: `MAP_DUMB` reads and writes one `drm_mode_map_dumb`, which holds no pointer; it
        // maps nothing itself.
        let mapping = unsafe { ioctl_ptr(self.fd(), MAP_DUMB, &mut map) }.and_then(|()| {
            let length = usize::try_from(dumb.size)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "dumb buffer size"))?;
            Mapping::new(self.file.as_fd(), length, map.offset)
        });
        match mapping {
            Ok(mapping) => Ok(Framebuffer {
                fb_id: command.fb_id,
                handle: dumb.handle,
                pitch: dumb.pitch,
                mapping: Some(mapping),
            }),
            Err(error) => {
                let mut fb_id = command.fb_id;
                // SAFETY: `REMOVE_FB` reads one `u32` framebuffer id.
                let _ = unsafe { ioctl_ptr(self.fd(), REMOVE_FB, &mut fb_id) };
                release(self);
                Err(error)
            }
        }
    }

    pub fn destroy_framebuffer(&self, framebuffer: Framebuffer) {
        let Framebuffer {
            fb_id,
            handle,
            mapping,
            ..
        } = framebuffer;
        let dumb = mapping.is_some();
        drop(mapping);
        let mut fb_id = fb_id;
        // SAFETY: `REMOVE_FB` reads one `u32` framebuffer id.
        let _ = unsafe { ioctl_ptr(self.fd(), REMOVE_FB, &mut fb_id) };
        if dumb {
            let mut handle = handle;
            // SAFETY: `DESTROY_DUMB` reads one `drm_mode_destroy_dumb`, a single `u32` handle.
            let _ = unsafe { ioctl_ptr(self.fd(), DESTROY_DUMB, &mut handle) };
        } else {
            let mut close = GemClose { handle, pad: 0 };
            // SAFETY: `GEM_CLOSE` reads one `drm_gem_close`, which holds no pointer.
            let _ = unsafe { ioctl_ptr(self.fd(), GEM_CLOSE, &mut close) };
        }
    }

    /// Registers a GPU-rendered single-plane dma-buf as a framebuffer (with
    /// its format modifier), so it can be scanned out without a copy.
    pub fn import_framebuffer(
        &self,
        dmabuf: &crate::gpu::DmabufRef<'_>,
    ) -> io::Result<Framebuffer> {
        let [(fd, offset, stride)] = dmabuf.planes[..] else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "multi-plane scan-out buffer",
            ));
        };
        let mut prime = PrimeHandle {
            fd: fd.as_raw_fd(),
            ..PrimeHandle::default()
        };
        // SAFETY: `PRIME_FD_TO_HANDLE` reads and writes one `drm_prime_handle`, which holds no
        // pointer.
        unsafe { ioctl_ptr(self.fd(), PRIME_FD_TO_HANDLE, &mut prime) }?;
        let mut command = FbCommand2 {
            width: dmabuf.width,
            height: dmabuf.height,
            pixel_format: dmabuf.format.fourcc(),
            flags: FB_MODIFIERS,
            ..FbCommand2::default()
        };
        command.handles[0] = prime.handle;
        command.pitches[0] = stride;
        command.offsets[0] = offset;
        command.modifier[0] = dmabuf.modifier;
        // SAFETY: `ADD_FB2` reads and writes one `drm_mode_fb_cmd2`, which holds no pointer.
        if let Err(error) = unsafe { ioctl_ptr(self.fd(), ADD_FB2, &mut command) } {
            let mut close = GemClose {
                handle: prime.handle,
                pad: 0,
            };
            // SAFETY: `GEM_CLOSE` reads one `drm_gem_close`, which holds no pointer.
            let _ = unsafe { ioctl_ptr(self.fd(), GEM_CLOSE, &mut close) };
            return Err(error);
        }
        Ok(Framebuffer {
            fb_id: command.fb_id,
            handle: prime.handle,
            pitch: stride,
            mapping: None,
        })
    }

    /// Entries in the CRTC's gamma table; 0 when it has none (some virtual
    /// displays), in which case Night Light cannot apply.
    pub fn gamma_size(&self, output: &Output) -> io::Result<u32> {
        let mut crtc = ModeCrtc {
            crtc_id: output.crtc,
            ..ModeCrtc::default()
        };
        // SAFETY: `GET_CRTC` reads and writes one `drm_mode_crtc`; `set_connectors` is null and
        // `count_connectors` 0, so the kernel follows no pointer.
        unsafe { ioctl_ptr(self.fd(), GET_CRTC, &mut crtc) }?;
        Ok(crtc.gamma_size.min(MAX_GAMMA_SIZE))
    }

    /// The CRTC's current gamma table (red, green, blue), saved before
    /// Crystal changes it so the console gets its own back.
    pub fn gamma(&self, output: &Output) -> io::Result<[Vec<u16>; 3]> {
        let size = self.gamma_size(output)? as usize;
        let mut channels = [vec![0u16; size], vec![0u16; size], vec![0u16; size]];
        if size == 0 {
            return Ok(channels);
        }
        let [red, green, blue] = &mut channels;
        let mut lut = CrtcLut {
            crtc_id: output.crtc,
            gamma_size: size as u32,
            red: red.as_mut_ptr() as u64,
            green: green.as_mut_ptr() as u64,
            blue: blue.as_mut_ptr() as u64,
        };
        // SAFETY: `lut` is a `drm_mode_crtc_lut` whose three channel pointers address vectors of
        // `gamma_size` entries each, which the kernel fills.
        unsafe { ioctl_ptr(self.fd(), GET_GAMMA, &mut lut) }?;
        Ok(channels)
    }

    /// Programs the CRTC's gamma table. Every channel must have
    /// [`Self::gamma_size`] entries. Takes effect at the next vblank and
    /// costs nothing per frame.
    pub fn set_gamma(
        &self,
        output: &Output,
        red: &[u16],
        green: &[u16],
        blue: &[u16],
    ) -> io::Result<()> {
        let size = red.len();
        if size == 0 || green.len() != size || blue.len() != size || size > MAX_GAMMA_SIZE as usize
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "gamma channels must be non-empty and the same size",
            ));
        }
        let mut lut = CrtcLut {
            crtc_id: output.crtc,
            gamma_size: size as u32,
            red: red.as_ptr() as u64,
            green: green.as_ptr() as u64,
            blue: blue.as_ptr() as u64,
        };
        // SAFETY: `lut` is a `drm_mode_crtc_lut` whose three channel pointers address slices of
        // `gamma_size` entries each (checked above); the kernel only reads them.
        unsafe { ioctl_ptr(self.fd(), SET_GAMMA, &mut lut) }
    }

    /// Bypasses the CRTC's gamma and degamma LUTs by clearing `GAMMA_LUT`
    /// (and `DEGAMMA_LUT` when present) to blob 0, so a 10-bit PQ HDR signal
    /// is not quantized through a legacy 8-bit 256-entry LUT.
    pub fn clear_gamma(&self, output: &Output) -> io::Result<()> {
        let gamma = self
            .object_property(output.crtc, OBJECT_CRTC, "GAMMA_LUT")?
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::Unsupported, "the CRTC has no GAMMA_LUT")
            })?;
        let set_crtc_prop = |prop_id: u32, value: u64| {
            let mut request = ObjSetProperty {
                value,
                prop_id,
                obj_id: output.crtc,
                obj_type: OBJECT_CRTC,
            };
            // SAFETY: `OBJ_SET_PROPERTY` reads one `drm_mode_obj_set_property`, which holds no
            // pointer.
            unsafe { ioctl_ptr(self.fd(), OBJ_SET_PROPERTY, &mut request) }
        };
        set_crtc_prop(gamma.id, 0)?;
        if let Some(degamma) = self.object_property(output.crtc, OBJECT_CRTC, "DEGAMMA_LUT")? {
            let _ = set_crtc_prop(degamma.id, 0);
        }
        Ok(())
    }

    fn object_properties(&self, obj_id: u32, obj_type: u32) -> io::Result<Vec<(u32, u64)>> {
        let mut probe = ObjGetProperties {
            obj_id,
            obj_type,
            ..ObjGetProperties::default()
        };
        // SAFETY: `OBJ_GET_PROPERTIES` reads and writes one `drm_mode_obj_get_properties`; with
        // `count_props` 0 the kernel follows no pointer.
        unsafe { ioctl_ptr(self.fd(), OBJ_GET_PROPERTIES, &mut probe) }?;
        let count = probe.count_props.min(256) as usize;
        let mut ids = vec![0u32; count];
        let mut values = vec![0u64; count];
        let mut listed = ObjGetProperties {
            props: ids.as_mut_ptr() as u64,
            prop_values: values.as_mut_ptr() as u64,
            count_props: count as u32,
            obj_id,
            obj_type,
        };
        // SAFETY: `listed` is a `drm_mode_obj_get_properties` whose `props` and `prop_values`
        // point to vectors of `count_props` entries; the kernel writes at most that many.
        unsafe { ioctl_ptr(self.fd(), OBJ_GET_PROPERTIES, &mut listed) }?;
        let filled = (listed.count_props as usize).min(count);
        Ok(ids.into_iter().zip(values).take(filled).collect())
    }

    /// The connector property called `name`, when the driver has it.
    fn connector_property(&self, output: &Output, name: &str) -> io::Result<Option<Property>> {
        self.object_property(output.connector, OBJECT_CONNECTOR, name)
    }

    fn object_property(
        &self,
        obj_id: u32,
        obj_type: u32,
        name: &str,
    ) -> io::Result<Option<Property>> {
        for (id, value) in self.object_properties(obj_id, obj_type)? {
            let mut probe = GetProperty {
                prop_id: id,
                ..GetProperty::default()
            };
            // SAFETY: `GET_PROPERTY` reads and writes one `drm_mode_get_property`; with both
            // counts 0 the kernel follows no pointer.
            unsafe { ioctl_ptr(self.fd(), GET_PROPERTY, &mut probe) }?;
            let length = probe.name.iter().position(|&byte| byte == 0).unwrap_or(32);
            if &probe.name[..length] != name.as_bytes() {
                continue;
            }
            let mut enums = Vec::new();
            let mut range = None;
            if probe.flags & PROP_ENUM != 0 && probe.count_enum_blobs > 0 {
                let count = probe.count_enum_blobs.min(64) as usize;
                let mut entries = vec![
                    PropertyEnum {
                        value: 0,
                        name: [0; 32],
                    };
                    count
                ];
                let mut values = vec![0u64; probe.count_values.min(64) as usize];
                let mut listed = GetProperty {
                    prop_id: id,
                    values: values.as_mut_ptr() as u64,
                    count_values: values.len() as u32,
                    enum_blobs: entries.as_mut_ptr() as u64,
                    count_enum_blobs: count as u32,
                    ..GetProperty::default()
                };
                // SAFETY: `listed` is a `drm_mode_get_property` whose `values` and `enum_blobs`
                // point to vectors of `count_values` and `count_enum_blobs` entries; the kernel
                // writes at most that many.
                unsafe { ioctl_ptr(self.fd(), GET_PROPERTY, &mut listed) }?;
                let filled = (listed.count_enum_blobs as usize).min(count);
                enums = entries[..filled]
                    .iter()
                    .map(|entry| {
                        let length = entry.name.iter().position(|&byte| byte == 0).unwrap_or(32);
                        (
                            String::from_utf8_lossy(&entry.name[..length]).into_owned(),
                            entry.value,
                        )
                    })
                    .collect();
            } else if probe.flags & PROP_RANGE != 0 && probe.count_values >= 2 {
                let mut values = [0u64; 2];
                let mut listed = GetProperty {
                    prop_id: id,
                    values: values.as_mut_ptr() as u64,
                    count_values: 2,
                    ..GetProperty::default()
                };
                // SAFETY: `listed` is a `drm_mode_get_property` whose `values` points to an array
                // of `count_values` (2) entries and whose enum count is 0.
                unsafe { ioctl_ptr(self.fd(), GET_PROPERTY, &mut listed) }?;
                range = Some((values[0], values[1]));
            }
            return Ok(Some(Property {
                id,
                value,
                enums,
                range,
            }));
        }
        Ok(None)
    }

    fn set_connector_property(&self, output: &Output, property: u32, value: u64) -> io::Result<()> {
        let mut request = ObjSetProperty {
            value,
            prop_id: property,
            obj_id: output.connector,
            obj_type: OBJECT_CONNECTOR,
        };
        // SAFETY: `OBJ_SET_PROPERTY` reads one `drm_mode_obj_set_property`, which holds no
        // pointer.
        unsafe { ioctl_ptr(self.fd(), OBJ_SET_PROPERTY, &mut request) }
    }

    /// The CRTC can apply a colour matrix ([`Self::set_color_matrix`]).
    pub fn has_color_matrix(&self, output: &Output) -> bool {
        matches!(
            self.object_property(output.crtc, OBJECT_CRTC, "CTM"),
            Ok(Some(_))
        )
    }

    /// Sets the matrix the CRTC applies to everything it shows, cursor
    /// plane included, before the gamma table; `None` removes it. Rows give
    /// red, green, and blue out. Programming the gamma table removes the
    /// matrix, so it is set after that.
    pub fn set_color_matrix(
        &self,
        output: &Output,
        matrix: Option<[[f64; 3]; 3]>,
    ) -> io::Result<()> {
        let property = self
            .object_property(output.crtc, OBJECT_CRTC, "CTM")?
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::Unsupported, "the CRTC has no colour matrix")
            })?;
        let set = |value: u64| {
            let mut request = ObjSetProperty {
                value,
                prop_id: property.id,
                obj_id: output.crtc,
                obj_type: OBJECT_CRTC,
            };
            // SAFETY: `OBJ_SET_PROPERTY` reads one `drm_mode_obj_set_property`, which holds no
            // pointer.
            unsafe { ioctl_ptr(self.fd(), OBJ_SET_PROPERTY, &mut request) }
        };
        let Some(matrix) = matrix else {
            return set(0);
        };
        // `struct drm_color_ctm`: S31.32 sign-magnitude, row-major.
        let mut blob = [0u64; 9];
        for (entry, value) in blob.iter_mut().zip(matrix.iter().flatten()) {
            let magnitude = (value.abs() * (1u64 << 32) as f64).round() as u64;
            *entry = magnitude | (u64::from(*value < 0.0) << 63);
        }
        let mut create = CreateBlob {
            data: (&raw const blob) as u64,
            length: std::mem::size_of_val(&blob) as u32,
            blob_id: 0,
        };
        // SAFETY: `create` is a `drm_mode_create_blob` whose `data` points to `blob`, live for
        // this call and `length` bytes long; the kernel copies it.
        unsafe { ioctl_ptr(self.fd(), CREATE_PROP_BLOB, &mut create) }?;
        let result = set(u64::from(create.blob_id));
        // The CRTC state keeps its own reference.
        // SAFETY: `DESTROY_PROP_BLOB` reads one `drm_mode_destroy_blob`, a single `u32` blob id.
        let _ = unsafe { ioctl_ptr(self.fd(), DESTROY_PROP_BLOB, &mut create.blob_id) };
        result
    }

    /// The display's EDID, when the connector exposes one.
    pub fn edid(&self, output: &Output) -> io::Result<Option<Vec<u8>>> {
        let Some(property) = self.connector_property(output, "EDID")? else {
            return Ok(None);
        };
        self.read_blob(property.value as u32, MAX_EDID_BYTES)
    }

    /// A property blob, cut to `limit` bytes; blob 0 is none.
    fn read_blob(&self, blob_id: u32, limit: u32) -> io::Result<Option<Vec<u8>>> {
        if blob_id == 0 {
            return Ok(None);
        }
        let mut probe = GetBlob {
            blob_id,
            ..GetBlob::default()
        };
        // SAFETY: `GET_PROP_BLOB` reads and writes one `drm_mode_get_blob`; with `length` 0 the
        // kernel follows no pointer.
        unsafe { ioctl_ptr(self.fd(), GET_PROP_BLOB, &mut probe) }?;
        let length = probe.length.min(limit);
        let mut data = vec![0u8; length as usize];
        let mut read = GetBlob {
            blob_id,
            length,
            data: data.as_mut_ptr() as u64,
        };
        // SAFETY: `read` is a `drm_mode_get_blob` whose `data` points to a vector of `length`
        // bytes; the kernel writes at most that many.
        unsafe { ioctl_ptr(self.fd(), GET_PROP_BLOB, &mut read) }?;
        data.truncate(read.length.min(length) as usize);
        Ok(Some(data))
    }

    /// The connector can carry an HDR signal: it has `HDR_OUTPUT_METADATA`
    /// and a `Colorspace` with BT.2020 RGB. Whether the display accepts one
    /// is in its EDID.
    pub fn hdr_capable(&self, output: &Output) -> bool {
        let colorspace = self.connector_property(output, "Colorspace").ok().flatten();
        let metadata = self
            .connector_property(output, "HDR_OUTPUT_METADATA")
            .ok()
            .flatten();
        metadata.is_some()
            && colorspace
                .is_some_and(|property| property.enums.iter().any(|(name, _)| name == "BT2020_RGB"))
    }

    /// Switches the connector's signal to HDR (BT.2020 primaries, PQ, 10
    /// bits per channel, the given static metadata) or back to SDR with
    /// `None`. The change takes effect with the next mode set, which must
    /// scan out a 10-bit framebuffer for HDR.
    pub fn set_hdr(
        &self,
        output: &Output,
        metadata: Option<&crate::drm::HdrMetadata>,
    ) -> io::Result<()> {
        let unsupported = || {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "the connector has no HDR properties",
            )
        };
        let colorspace = self
            .connector_property(output, "Colorspace")?
            .ok_or_else(unsupported)?;
        let hdr = self
            .connector_property(output, "HDR_OUTPUT_METADATA")?
            .ok_or_else(unsupported)?;
        let enum_value = |name: &str| {
            colorspace
                .enums
                .iter()
                .find(|(entry, _)| entry == name)
                .map(|(_, value)| *value)
        };
        let max_bpc = self.connector_property(output, "max bpc")?;
        let broadcast_rgb = self.connector_property(output, "Broadcast RGB")?;
        let Some(metadata) = metadata else {
            if hdr.value != 0 {
                self.set_connector_property(output, hdr.id, 0)?;
                // SAFETY: `DESTROY_PROP_BLOB` reads one `drm_mode_destroy_blob`, a single `u32`
                // blob id.
                let _ = unsafe { ioctl_ptr(self.fd(), DESTROY_PROP_BLOB, &mut (hdr.value as u32)) };
            }
            if let Some(default) = enum_value("Default") {
                self.set_connector_property(output, colorspace.id, default)?;
            }
            let saved = self
                .saved_max_bpc
                .lock()
                .expect("saved_max_bpc lock poisoned")
                .remove(&output.connector);
            if let (Some(property), Some(saved)) = (max_bpc, saved) {
                self.set_connector_property(output, property.id, saved)?;
            }
            let saved_rgb = self
                .saved_broadcast_rgb
                .lock()
                .expect("saved_broadcast_rgb lock poisoned")
                .remove(&output.connector);
            if let (Some(property), Some(saved)) = (broadcast_rgb, saved_rgb) {
                self.set_connector_property(output, property.id, saved)?;
            }
            return Ok(());
        };
        let bt2020 = enum_value("BT2020_RGB").ok_or_else(unsupported)?;
        // BT.2020 primaries and D65 in 0.00002 units.
        let coordinate = |value: f64| (value * 50_000.0).round() as u16;
        let blob = HdrOutputMetadata {
            metadata_type: u32::from(STATIC_METADATA_TYPE1),
            eotf: EOTF_ST2084,
            infoframe_type: STATIC_METADATA_TYPE1,
            display_primaries: [
                [coordinate(0.708), coordinate(0.292)],
                [coordinate(0.170), coordinate(0.797)],
                [coordinate(0.131), coordinate(0.046)],
            ],
            white_point: [coordinate(0.3127), coordinate(0.3290)],
            max_display_mastering_luminance: metadata.max_luminance,
            min_display_mastering_luminance: metadata.min_luminance,
            max_cll: metadata.max_cll,
            max_fall: metadata.max_fall,
        };
        let mut create = CreateBlob {
            data: (&raw const blob) as u64,
            length: std::mem::size_of::<HdrOutputMetadata>() as u32,
            blob_id: 0,
        };
        // SAFETY: `create` is a `drm_mode_create_blob` whose `data` points to `blob`, live for
        // this call and `length` bytes long; the kernel copies it.
        unsafe { ioctl_ptr(self.fd(), CREATE_PROP_BLOB, &mut create) }?;
        let result = (|| {
            self.set_connector_property(output, hdr.id, u64::from(create.blob_id))?;
            self.set_connector_property(output, colorspace.id, bt2020)?;
            if let Some(property) = max_bpc
                && property.value < 10
            {
                let (low, high) = property.range.unwrap_or((8, 16));
                if (low..=high).contains(&10) {
                    self.saved_max_bpc
                        .lock()
                        .expect("saved_max_bpc lock poisoned")
                        .entry(output.connector)
                        .or_insert(property.value);
                    self.set_connector_property(output, property.id, 10)?;
                }
            }
            // Intel `i915` defaults `Broadcast RGB` to `Automatic`, which
            // compresses CEA HDMI modes (such as 4K60) to limited 16-235
            // range and washes out HDR blacks and highlights.
            if let Some(property) = broadcast_rgb
                && let Some((_, full)) = property.enums.iter().find(|(name, _)| name == "Full")
                && property.value != *full
            {
                self.saved_broadcast_rgb
                    .lock()
                    .expect("saved_broadcast_rgb lock poisoned")
                    .entry(output.connector)
                    .or_insert(property.value);
                let _ = self.set_connector_property(output, property.id, *full);
            }
            Ok(())
        })();
        if hdr.value != 0 && hdr.value != u64::from(create.blob_id) {
            // SAFETY: `DESTROY_PROP_BLOB` reads one `drm_mode_destroy_blob`, a single `u32` blob
            // id.
            let _ = unsafe { ioctl_ptr(self.fd(), DESTROY_PROP_BLOB, &mut (hdr.value as u32)) };
        }
        if result.is_err() {
            let _ = self.set_connector_property(output, hdr.id, 0);
            // SAFETY: `DESTROY_PROP_BLOB` reads one `drm_mode_destroy_blob`, a single `u32` blob
            // id.
            let _ = unsafe { ioctl_ptr(self.fd(), DESTROY_PROP_BLOB, &mut create.blob_id) };
        }
        result
    }

    /// The card's device number (`st_rdev`), which names it to Vulkan.
    pub fn device_number(&self) -> io::Result<u64> {
        use std::os::unix::fs::MetadataExt;
        Ok(self.file.metadata()?.rdev())
    }

    fn capability(&self, capability: u64) -> Option<u64> {
        let mut request = GetCap {
            capability,
            value: 0,
        };
        // SAFETY: `GET_CAP` reads and writes one `drm_get_cap`, which holds no pointer.
        unsafe { ioctl_ptr(self.fd(), GET_CAP, &mut request) }.ok()?;
        Some(request.value)
    }

    /// Creates a cursor image of the size the device prefers (at least
    /// 64×64, the legacy default), initially transparent.
    pub fn create_cursor(&self) -> io::Result<Cursor> {
        let side = |cap| {
            self.capability(cap)
                .and_then(|value| u32::try_from(value).ok())
                .filter(|value| (64..=512).contains(value))
                .unwrap_or(64)
        };
        let (width, height) = (side(CAP_CURSOR_WIDTH), side(CAP_CURSOR_HEIGHT));
        let mut dumb = CreateDumb {
            width,
            height,
            bpp: 32,
            ..CreateDumb::default()
        };
        // SAFETY: `CREATE_DUMB` reads and writes one `drm_mode_create_dumb`, which holds no
        // pointer.
        unsafe { ioctl_ptr(self.fd(), CREATE_DUMB, &mut dumb) }?;
        let mut map = MapDumb {
            handle: dumb.handle,
            ..MapDumb::default()
        };
        // SAFETY: `MAP_DUMB` reads and writes one `drm_mode_map_dumb`, which holds no pointer; it
        // maps nothing itself.
        let mapping = unsafe { ioctl_ptr(self.fd(), MAP_DUMB, &mut map) }.and_then(|()| {
            let length = usize::try_from(dumb.size)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "dumb buffer size"))?;
            Mapping::new(self.file.as_fd(), length, map.offset)
        });
        match mapping {
            Ok(mut mapping) => {
                mapping.bytes_mut().fill(0);
                Ok(Cursor {
                    handle: dumb.handle,
                    width,
                    height,
                    pitch: dumb.pitch,
                    mapping,
                })
            }
            Err(error) => {
                let mut handle = dumb.handle;
                // SAFETY: `DESTROY_DUMB` reads one `drm_mode_destroy_dumb`, a single `u32` handle.
                let _ = unsafe { ioctl_ptr(self.fd(), DESTROY_DUMB, &mut handle) };
                Err(error)
            }
        }
    }

    pub fn destroy_cursor(&self, cursor: Cursor) {
        let Cursor {
            handle, mapping, ..
        } = cursor;
        drop(mapping);
        let mut handle = handle;
        // SAFETY: `DESTROY_DUMB` reads one `drm_mode_destroy_dumb`, a single `u32` handle.
        let _ = unsafe { ioctl_ptr(self.fd(), DESTROY_DUMB, &mut handle) };
    }

    /// Shows `cursor` on the cursor plane of `output`, or hides the plane.
    /// The image is read at scan-out, so later writes to it show up as is.
    pub fn show_cursor(&self, output: &Output, cursor: Option<&Cursor>) -> io::Result<()> {
        let mut request = ModeCursor {
            flags: CURSOR_BO,
            crtc_id: output.crtc,
            ..ModeCursor::default()
        };
        if let Some(cursor) = cursor {
            request.width = cursor.width;
            request.height = cursor.height;
            request.handle = cursor.handle;
        }
        // SAFETY: `MODE_CURSOR` reads one `drm_mode_cursor`, which holds no pointer.
        unsafe { ioctl_ptr(self.fd(), MODE_CURSOR, &mut request) }
    }

    /// Moves the cursor plane's top-left corner to `(x, y)` on `output`.
    /// No frame is rendered; the plane moves at the next scan-out.
    pub fn move_cursor(&self, output: &Output, x: i32, y: i32) -> io::Result<()> {
        let mut request = ModeCursor {
            flags: CURSOR_MOVE,
            crtc_id: output.crtc,
            x,
            y,
            ..ModeCursor::default()
        };
        // SAFETY: `MODE_CURSOR` reads one `drm_mode_cursor`, which holds no pointer.
        unsafe { ioctl_ptr(self.fd(), MODE_CURSOR, &mut request) }
    }

    /// Scans out `framebuffer` on `output`, or disables the CRTC (powering
    /// the panel down) when `framebuffer` is `None`.
    pub fn set_crtc(&self, output: &Output, framebuffer: Option<&Framebuffer>) -> io::Result<()> {
        let mut connector = output.connector;
        let mut request = match framebuffer {
            Some(framebuffer) => ModeCrtc {
                set_connectors: std::ptr::from_mut(&mut connector) as u64,
                count_connectors: 1,
                crtc_id: output.crtc,
                fb_id: framebuffer.fb_id,
                mode_valid: 1,
                mode: output.mode,
                ..ModeCrtc::default()
            },
            None => ModeCrtc {
                crtc_id: output.crtc,
                ..ModeCrtc::default()
            },
        };
        // SAFETY: `request` is a `drm_mode_crtc` whose `set_connectors` is null with count 0, or
        // points to `connector`, one live `u32`, with count 1.
        unsafe { ioctl_ptr(self.fd(), SET_CRTC, &mut request) }
    }

    /// Queues `framebuffer` for the next vblank. Completion arrives as a
    /// readable event on the card descriptor; see [`Self::read_flip_events`].
    pub fn page_flip(&self, output: &Output, framebuffer: &Framebuffer) -> io::Result<()> {
        self.queue_flip(output, framebuffer, PAGE_FLIP_EVENT)
    }

    /// Shows `framebuffer` at once, in the middle of a refresh (the image
    /// may tear); completion arrives as for [`Self::page_flip`]. Fails with
    /// `InvalidInput` when the hardware cannot switch to this buffer so.
    pub fn page_flip_async(&self, output: &Output, framebuffer: &Framebuffer) -> io::Result<()> {
        self.queue_flip(output, framebuffer, PAGE_FLIP_EVENT | PAGE_FLIP_ASYNC)
    }

    /// The driver takes [`Self::page_flip_async`].
    pub fn async_flips(&self) -> bool {
        self.capability(CAP_ASYNC_PAGE_FLIP) == Some(1)
    }

    fn queue_flip(&self, output: &Output, framebuffer: &Framebuffer, flags: u32) -> io::Result<()> {
        let mut request = PageFlip {
            crtc_id: output.crtc,
            fb_id: framebuffer.fb_id,
            flags,
            ..PageFlip::default()
        };
        // SAFETY: `PAGE_FLIP` reads one `drm_mode_crtc_page_flip`; `user_data` is a number the
        // kernel only echoes back, never dereferenced.
        unsafe { ioctl_ptr(self.fd(), PAGE_FLIP, &mut request) }
    }

    /// Runs `body` with a client capability on. The rest of the driver
    /// interface stays the legacy one.
    fn with_client_cap<T>(
        &self,
        capability: u64,
        body: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let set = |value| {
            let mut request = GetCap { capability, value };
            // SAFETY: `SET_CLIENT_CAP` reads one `drm_set_client_cap`, which holds no pointer
            // (`GetCap` has the same layout).
            unsafe { ioctl_ptr(self.fd(), SET_CLIENT_CAP, &mut request) }
        };
        set(1)?;
        let result = body();
        let _ = set(0);
        result
    }

    /// The (fourcc, modifier) pairs the output's primary plane scans out;
    /// empty when the driver does not say.
    pub fn scanout_formats(&self, output: &Output) -> io::Result<Vec<(u32, u64)>> {
        self.with_client_cap(CLIENT_CAP_UNIVERSAL_PLANES, || {
            let mut resources = CardResources::default();
            // SAFETY: `GET_RESOURCES` reads and writes one `drm_mode_card_res`; with every count 0
            // the kernel only fills the counts and follows no pointer.
            unsafe { ioctl_ptr(self.fd(), GET_RESOURCES, &mut resources) }?;
            let mut crtcs = vec![0u32; resources.count_crtcs as usize];
            let mut listed = CardResources {
                crtc_ids: crtcs.as_mut_ptr() as u64,
                count_crtcs: resources.count_crtcs,
                ..CardResources::default()
            };
            // SAFETY: `listed` is a `drm_mode_card_res` whose `crtc_ids` points to a vector of
            // `count_crtcs` entries; every other count is 0.
            unsafe { ioctl_ptr(self.fd(), GET_RESOURCES, &mut listed) }?;
            let crtc_bit = crtcs
                .iter()
                .position(|&crtc| crtc == output.crtc)
                .filter(|&index| index < 32)
                .map_or(0, |index| 1u32 << index);
            let mut probe = PlaneResources::default();
            // SAFETY: `GET_PLANE_RESOURCES` reads and writes one `drm_mode_get_plane_res`; with
            // `count_planes` 0 the kernel follows no pointer.
            unsafe { ioctl_ptr(self.fd(), GET_PLANE_RESOURCES, &mut probe) }?;
            let mut planes = vec![0u32; probe.count_planes as usize];
            let mut listed = PlaneResources {
                plane_ids: planes.as_mut_ptr() as u64,
                count_planes: probe.count_planes,
            };
            // SAFETY: `listed` is a `drm_mode_get_plane_res` whose `plane_ids` points to a vector
            // of `count_planes` entries; the kernel writes at most that many.
            unsafe { ioctl_ptr(self.fd(), GET_PLANE_RESOURCES, &mut listed) }?;
            planes.truncate(listed.count_planes.min(probe.count_planes) as usize);
            let mut primary = None;
            for plane_id in planes {
                let mut plane = GetPlane {
                    plane_id,
                    ..GetPlane::default()
                };
                // SAFETY: `GET_PLANE` reads and writes one `drm_mode_get_plane`; with
                // `count_format_types` 0 the kernel follows no pointer.
                unsafe { ioctl_ptr(self.fd(), GET_PLANE, &mut plane) }?;
                let kind = self.object_property(plane_id, OBJECT_PLANE, "type")?;
                if kind.is_none_or(|kind| kind.value != PLANE_TYPE_PRIMARY) {
                    continue;
                }
                if plane.crtc_id == output.crtc {
                    primary = Some(plane_id);
                    break;
                }
                if primary.is_none() && plane.possible_crtcs & crtc_bit != 0 {
                    primary = Some(plane_id);
                }
            }
            let Some(primary) = primary else {
                return Ok(Vec::new());
            };
            let Some(property) = self.object_property(primary, OBJECT_PLANE, "IN_FORMATS")? else {
                return Ok(Vec::new());
            };
            Ok(self
                .read_blob(property.value as u32, MAX_FORMATS_BYTES)?
                .map(|blob| parse_in_formats(&blob))
                .unwrap_or_default())
        })
    }

    /// Changes the refresh rate to one of [`Output::refresh_rates`], only
    /// if the display can do it without blanking. Call with no flip in
    /// flight; blocks until the next vblank.
    pub fn set_refresh(&self, output: &mut Output, refresh_mhz: u32) -> io::Result<()> {
        let mode = output
            .modes
            .iter()
            .find(|mode| mode.refresh_mhz() == refresh_mhz)
            .copied()
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no mode at that refresh"))?;
        self.with_client_cap(CLIENT_CAP_ATOMIC, || {
            let property = self
                .object_property(output.crtc, OBJECT_CRTC, "MODE_ID")?
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::Unsupported, "the CRTC has no MODE_ID")
                })?;
            let mut create = CreateBlob {
                data: (&raw const mode) as u64,
                length: std::mem::size_of::<ModeInfo>() as u32,
                blob_id: 0,
            };
            // SAFETY: `create` is a `drm_mode_create_blob` whose `data` points to `mode`, live for
            // this call and `length` bytes long; the kernel copies it.
            unsafe { ioctl_ptr(self.fd(), CREATE_PROP_BLOB, &mut create) }?;
            let (object, count) = (output.crtc, 1u32);
            let value = u64::from(create.blob_id);
            // Without `ALLOW_MODESET` the kernel refuses a change that
            // would blank the display.
            let mut request = Atomic {
                count_objs: 1,
                objs: (&raw const object) as u64,
                count_props: (&raw const count) as u64,
                props: (&raw const property.id) as u64,
                prop_values: (&raw const value) as u64,
                ..Atomic::default()
            };
            // SAFETY: `request` is a `drm_mode_atomic` with one object and one property: each
            // array pointer addresses one live local of the matching type.
            let result = unsafe { ioctl_ptr(self.fd(), ATOMIC, &mut request) };
            // The CRTC state keeps its own reference.
            // SAFETY: `DESTROY_PROP_BLOB` reads one `drm_mode_destroy_blob`, a single `u32` blob
            // id.
            let _ = unsafe { ioctl_ptr(self.fd(), DESTROY_PROP_BLOB, &mut create.blob_id) };
            result
        })?;
        output.mode = mode;
        output.refresh_hz = mode.vrefresh;
        Ok(())
    }

    /// Drains pending DRM events and returns the last flip that completed,
    /// if any did.
    pub fn read_flip_events(&self) -> io::Result<Vec<crate::drm::Flip>> {
        let mut buffer = [0u8; 1024];
        let mut completed: Vec<crate::drm::Flip> = Vec::new();
        loop {
            let count = match (&*self.file).read(&mut buffer) {
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(completed),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            };
            if count == 0 {
                return Ok(completed);
            }
            for flip in parse_flip_events(&buffer[..count]) {
                // Only the newest flip of each CRTC matters.
                completed.retain(|other| other.crtc != flip.crtc);
                completed.push(flip);
            }
        }
    }

    /// Acquires or drops DRM master. Dropping lets another session (or the
    /// text console) drive the display while Crystal's VT is inactive.
    pub fn set_master(&self, master: bool) -> io::Result<()> {
        // SAFETY: `SET_MASTER` and `DROP_MASTER` take no argument; the kernel ignores the 0.
        unsafe { ffi::ioctl_int(self.fd(), if master { SET_MASTER } else { DROP_MASTER }, 0) }
    }

    pub fn save_crtc(&self, output: &Output) -> io::Result<CrtcState> {
        let mut crtc = ModeCrtc {
            crtc_id: output.crtc,
            ..ModeCrtc::default()
        };
        // SAFETY: `GET_CRTC` reads and writes one `drm_mode_crtc`; `set_connectors` is null and
        // `count_connectors` 0, so the kernel follows no pointer.
        unsafe { ioctl_ptr(self.fd(), GET_CRTC, &mut crtc) }?;
        Ok(CrtcState {
            crtc,
            connector: output.connector,
        })
    }

    pub fn restore_crtc(&self, state: &CrtcState) -> io::Result<()> {
        let mut connector = state.connector;
        let mut request = ModeCrtc {
            set_connectors: std::ptr::from_mut(&mut connector) as u64,
            count_connectors: u32::from(state.crtc.fb_id != 0),
            crtc_id: state.crtc.crtc_id,
            fb_id: state.crtc.fb_id,
            x: state.crtc.x,
            y: state.crtc.y,
            mode_valid: state.crtc.mode_valid,
            mode: state.crtc.mode,
            ..ModeCrtc::default()
        };
        // SAFETY: `request` is a `drm_mode_crtc` whose `set_connectors` points to `connector`, one
        // live `u32`, and `count_connectors` is at most 1.
        unsafe { ioctl_ptr(self.fd(), SET_CRTC, &mut request) }
    }
}

impl AsFd for Card {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.file.as_fd()
    }
}

#[repr(C)]
#[derive(Default)]
struct SyncobjCreate {
    handle: u32,
    flags: u32,
}

#[repr(C)]
#[derive(Default)]
struct SyncobjDestroy {
    handle: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct SyncobjHandle {
    handle: u32,
    flags: u32,
    fd: i32,
    pad: u32,
    point: u64,
}

#[repr(C)]
#[derive(Default)]
struct SyncobjTransfer {
    src_handle: u32,
    dst_handle: u32,
    src_point: u64,
    dst_point: u64,
    flags: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct SyncobjTimelineWait {
    handles: u64,
    points: u64,
    timeout_nsec: i64,
    count_handles: u32,
    flags: u32,
    first_signaled: u32,
    pad: u32,
    deadline_nsec: u64,
}

#[repr(C)]
#[derive(Default)]
struct SyncobjTimelineArray {
    handles: u64,
    points: u64,
    count_handles: u32,
    flags: u32,
}

/// A DRM device node supporting timeline syncobjs (`DRM_CAP_SYNCOBJ_TIMELINE`).
pub struct SyncobjDevice {
    file: Arc<File>,
}

/// An imported DRM timeline syncobj handle, destroyed on drop.
pub struct SyncobjTimeline {
    device: Arc<File>,
    handle: u32,
}

impl SyncobjDevice {
    /// Opens the `/dev/dri/*` node matching `dev_t` (`device_number`) and
    /// verifies `DRM_CAP_SYNCOBJ_TIMELINE` support.
    pub fn open_device(device_number: u64) -> io::Result<Self> {
        let mut entries = std::fs::read_dir("/dev/dri")?;
        let path = entries.find_map(|entry| {
            let entry = entry.ok()?;
            let meta = entry.metadata().ok()?;
            (meta.rdev() == device_number).then(|| entry.path())
        });
        let path = path.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "no /dev/dri node matches the GPU device number",
            )
        })?;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(ffi::O_CLOEXEC)
            .open(path)?;
        Self::on(Arc::new(file))
    }

    /// Syncobjs on an already open DRM node, sharing its descriptor.
    /// Syncobj file descriptors import on any DRM node, whatever GPU made
    /// them, so the display's primary node serves as well as a render node.
    fn on(file: Arc<File>) -> io::Result<Self> {
        let mut cap = GetCap {
            capability: CAP_SYNCOBJ_TIMELINE,
            value: 0,
        };
        // SAFETY: `GET_CAP` reads and writes one `drm_get_cap`, which holds no pointer.
        unsafe { ioctl_ptr(file.as_raw_fd(), GET_CAP, &mut cap) }?;
        if cap.value == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "DRM device does not support timeline syncobjs",
            ));
        }
        Ok(Self { file })
    }

    /// Imports a client's DRM syncobj file descriptor as a timeline handle.
    pub fn import_timeline(&self, fd: BorrowedFd<'_>) -> io::Result<SyncobjTimeline> {
        let mut req = SyncobjHandle {
            handle: 0,
            flags: 0,
            fd: fd.as_raw_fd(),
            pad: 0,
            point: 0,
        };
        // SAFETY: `SYNCOBJ_FD_TO_HANDLE` reads and writes one `drm_syncobj_handle`, which holds no
        // pointer.
        unsafe { ioctl_ptr(self.file.as_raw_fd(), SYNCOBJ_FD_TO_HANDLE, &mut req) }?;
        Ok(SyncobjTimeline {
            device: Arc::clone(&self.file),
            handle: req.handle,
        })
    }

    /// Creates a new timeline syncobj and exports a shareable file descriptor
    /// (for testing).
    pub fn create_timeline(&self) -> io::Result<(SyncobjTimeline, OwnedFd)> {
        let mut create = SyncobjCreate {
            handle: 0,
            flags: 0,
        };
        // SAFETY: `SYNCOBJ_CREATE` reads and writes one `drm_syncobj_create`, which holds no
        // pointer.
        unsafe { ioctl_ptr(self.file.as_raw_fd(), SYNCOBJ_CREATE, &mut create) }?;
        let timeline = SyncobjTimeline {
            device: Arc::clone(&self.file),
            handle: create.handle,
        };
        let mut export = SyncobjHandle {
            handle: timeline.handle,
            flags: 0,
            fd: -1,
            pad: 0,
            point: 0,
        };
        // SAFETY: `SYNCOBJ_HANDLE_TO_FD` reads and writes one `drm_syncobj_handle`, which holds no
        // pointer.
        unsafe { ioctl_ptr(self.file.as_raw_fd(), SYNCOBJ_HANDLE_TO_FD, &mut export) }?;
        // SAFETY: the kernel returned a fresh syncobj file descriptor.
        let fd = unsafe { OwnedFd::from_raw_fd(export.fd) };
        Ok((timeline, fd))
    }
}

impl SyncobjTimeline {
    /// Extracts a `sync_file` fd representing `point` on this timeline so the
    /// compositor GPU can wait on it before sampling a client dma-buf.
    /// Returns `Ok(None)` if `point` has no unsignaled fence.
    pub fn export_sync_file(&self, point: u64) -> io::Result<Option<OwnedFd>> {
        let fd = self.device.as_raw_fd();
        let mut create = SyncobjCreate {
            handle: 0,
            flags: 0,
        };
        // SAFETY: `SYNCOBJ_CREATE` reads and writes one `drm_syncobj_create`, which holds no
        // pointer.
        unsafe { ioctl_ptr(fd, SYNCOBJ_CREATE, &mut create) }?;
        let tmp = SyncobjTimeline {
            device: Arc::clone(&self.device),
            handle: create.handle,
        };
        let transfer_once = || {
            let mut xfer = SyncobjTransfer {
                src_handle: self.handle,
                dst_handle: tmp.handle,
                src_point: point,
                dst_point: 0,
                flags: 0,
                pad: 0,
            };
            // SAFETY: `SYNCOBJ_TRANSFER` reads one `drm_syncobj_transfer`, which holds no pointer.
            unsafe { ioctl_ptr(fd, SYNCOBJ_TRANSFER, &mut xfer) }
        };
        if let Err(err) = transfer_once() {
            // If the client has not materialized the timeline point yet, wait
            // briefly for submission/materialization and retry once.
            if matches!(
                err.kind(),
                io::ErrorKind::InvalidInput | io::ErrorKind::NotFound
            ) {
                let _ = self.wait_point(
                    point,
                    50_000_000,
                    SYNCOBJ_WAIT_AVAILABLE | SYNCOBJ_WAIT_FOR_SUBMIT,
                );
                transfer_once()?;
            } else {
                return Err(err);
            }
        }
        let mut export = SyncobjHandle {
            handle: tmp.handle,
            flags: SYNCOBJ_HANDLE_TO_FD_EXPORT_SYNC_FILE,
            fd: -1,
            pad: 0,
            point: 0,
        };
        // SAFETY: `SYNCOBJ_HANDLE_TO_FD` reads and writes one `drm_syncobj_handle`, which holds no
        // pointer.
        match unsafe { ioctl_ptr(fd, SYNCOBJ_HANDLE_TO_FD, &mut export) } {
            Ok(()) if export.fd >= 0 => {
                // SAFETY: the kernel returned a fresh sync_file descriptor.
                Ok(Some(unsafe { OwnedFd::from_raw_fd(export.fd) }))
            }
            Ok(()) => Ok(None),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Signals `point` on this timeline (used to release a client dma-buf once
    /// the compositor is done reading it).
    pub fn signal(&self, point: u64) -> io::Result<()> {
        let handle = self.handle;
        let mut req = SyncobjTimelineArray {
            handles: std::ptr::from_ref(&handle) as u64,
            points: std::ptr::from_ref(&point) as u64,
            count_handles: 1,
            flags: 0,
        };
        // SAFETY: `req` is a `drm_syncobj_timeline_array` whose `handles` and `points` each point
        // to one live local, matching `count_handles` 1.
        unsafe { ioctl_ptr(self.device.as_raw_fd(), SYNCOBJ_TIMELINE_SIGNAL, &mut req) }
    }

    /// Waits up to `timeout_ns` (relative) for `point` on this timeline.
    pub fn wait_signaled(&self, point: u64, timeout_ns: u64) -> io::Result<()> {
        self.wait_point(point, timeout_ns, SYNCOBJ_WAIT_FOR_SUBMIT)
    }

    fn wait_point(&self, point: u64, timeout_ns: u64, flags: u32) -> io::Result<()> {
        let mut ts = ffi::Timespec {
            seconds: 0,
            nanoseconds: 0,
        };
        // SAFETY: valid Timespec pointer.
        unsafe {
            let _ = ffi::clock_gettime(ffi::CLOCK_MONOTONIC, &mut ts);
        }
        let now_ns = ts
            .seconds
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.nanoseconds);
        let deadline = now_ns.saturating_add(timeout_ns.min(i64::MAX as u64) as i64);
        let handle = self.handle;
        let mut req = SyncobjTimelineWait {
            handles: std::ptr::from_ref(&handle) as u64,
            points: std::ptr::from_ref(&point) as u64,
            timeout_nsec: deadline,
            count_handles: 1,
            flags,
            first_signaled: 0,
            pad: 0,
            deadline_nsec: 0,
        };
        // SAFETY: `req` is a `drm_syncobj_timeline_wait` whose `handles` and `points` each point
        // to one live local, matching `count_handles` 1.
        unsafe { ioctl_ptr(self.device.as_raw_fd(), SYNCOBJ_TIMELINE_WAIT, &mut req) }
    }
}

impl Drop for SyncobjTimeline {
    fn drop(&mut self) {
        let mut req = SyncobjDestroy {
            handle: self.handle,
            pad: 0,
        };
        // SAFETY: `SYNCOBJ_DESTROY` reads one `drm_syncobj_destroy`, which holds no pointer.
        let _ = unsafe { ioctl_ptr(self.device.as_raw_fd(), SYNCOBJ_DESTROY, &mut req) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crtcs_go_to_every_output_they_can() {
        // Two outputs that both prefer CRTC 1; the second can only use 1,
        // so the first moves to 2.
        assert_eq!(assign_crtcs(&[vec![1, 2], vec![1]]), [Some(2), Some(1)]);
        // Each keeps its preferred CRTC when nothing conflicts.
        assert_eq!(
            assign_crtcs(&[vec![1, 2, 3], vec![2, 1, 3], vec![3, 1, 2]]),
            [Some(1), Some(2), Some(3)]
        );
        // More outputs than CRTCs: the later ones go dark.
        assert_eq!(assign_crtcs(&[vec![1], vec![1]]), [Some(1), None]);
        assert_eq!(assign_crtcs(&[]), Vec::<Option<u32>>::new());
    }

    #[test]
    fn connectors_are_named_like_the_kernel() {
        assert_eq!(connector_name(CONNECTOR_EDP, 1), "eDP-1");
        assert_eq!(connector_name(11, 1), "HDMI-A-1");
        assert_eq!(connector_name(10, 2), "DP-2");
        assert_eq!(connector_name(99, 3), "Unknown-3");
    }

    #[test]
    fn flip_events_name_their_crtc() {
        let mut events = Vec::new();
        for (crtc, seconds) in [(51u32, 7u32), (80, 8)] {
            // type, length, user data, tv_sec, tv_usec, sequence, crtc_id.
            for value in [EVENT_FLIP_COMPLETE, 32, 0, 0, seconds, 5, 42, crtc] {
                events.extend(value.to_ne_bytes());
            }
        }
        let flips = parse_flip_events(&events);
        assert_eq!(flips.len(), 2);
        assert_eq!((flips[0].crtc, flips[0].time.as_secs()), (51, 7));
        assert_eq!((flips[1].crtc, flips[1].sequence), (80, 42));
        assert!(parse_flip_events(&events[..4]).is_empty());
    }

    #[test]
    fn in_formats_blob_lists_every_pair_and_survives_truncation() {
        let mut blob = Vec::new();
        // version, flags, formats, their offset, modifiers, their offset.
        for value in [1u32, 0, 2, 24, 2, 32] {
            blob.extend(value.to_ne_bytes());
        }
        for format in [100u32, 200] {
            blob.extend(format.to_ne_bytes());
        }
        for (mask, modifier) in [(0b11u64, 7u64), (0b10, 9)] {
            blob.extend(mask.to_ne_bytes());
            blob.extend([0u8; 8]);
            blob.extend(modifier.to_ne_bytes());
        }
        assert_eq!(parse_in_formats(&blob), [(100, 7), (200, 7), (200, 9)]);
        for length in 0..blob.len() {
            assert!(parse_in_formats(&blob[..length]).len() < 3);
        }
    }

    #[test]
    fn refresh_is_exact_and_rates_are_distinct() {
        let mode = |clock| ModeInfo {
            clock,
            htotal: 2200,
            vtotal: 1125,
            vrefresh: 60,
            ..ModeInfo::default()
        };
        let output = Output {
            connector: 1,
            crtc: 1,
            width: 1920,
            height: 1080,
            refresh_hz: 60,
            internal: true,
            name: "eDP-1".into(),
            mm_width: 344,
            mm_height: 194,
            mode: mode(148_500),
            modes: [148_500, 148_500, 148_352, 118_800].map(mode).to_vec(),
        };
        assert_eq!(output.refresh_mhz(), 60_000);
        assert_eq!(output.refresh_rates(), [48_000, 59_940, 60_000]);
    }

    #[test]
    fn uapi_layouts_match_the_kernel() {
        assert_eq!(std::mem::size_of::<CardResources>(), 64);
        assert_eq!(std::mem::size_of::<ModeInfo>(), 68);
        assert_eq!(std::mem::size_of::<ModeCrtc>(), 104);
        assert_eq!(std::mem::size_of::<GetConnector>(), 80);
        assert_eq!(std::mem::size_of::<GetEncoder>(), 20);
        assert_eq!(std::mem::size_of::<FbCommand>(), 28);
        assert_eq!(std::mem::size_of::<PageFlip>(), 24);
        assert_eq!(std::mem::size_of::<CreateDumb>(), 32);
        assert_eq!(std::mem::size_of::<MapDumb>(), 16);
        assert_eq!(std::mem::size_of::<GetCap>(), 16);
        assert_eq!(std::mem::size_of::<ModeCursor>(), 28);
        assert_eq!(GET_CAP, 0xc010_640c);
        assert_eq!(std::mem::size_of::<FbCommand2>(), 104);
        assert_eq!(std::mem::size_of::<PrimeHandle>(), 12);
        assert_eq!(ADD_FB2, 0xc068_64b8);
        assert_eq!(PRIME_FD_TO_HANDLE, 0xc00c_642e);
        assert_eq!(GEM_CLOSE, 0x4008_6409);
        assert_eq!(MODE_CURSOR, 0xc01c_64a3);
        assert_eq!(GET_RESOURCES, 0xc040_64a0);
        assert_eq!(SET_CRTC, 0xc068_64a2);
        assert_eq!(GET_CONNECTOR, 0xc050_64a7);
        assert_eq!(PAGE_FLIP, 0xc018_64b0);
        assert_eq!(SET_CLIENT_CAP, 0x4010_640d);
        assert_eq!(GET_PLANE_RESOURCES, 0xc010_64b5);
        assert_eq!(GET_PLANE, 0xc020_64b6);
        assert_eq!(ATOMIC, 0xc038_64bc);
        assert_eq!(CREATE_DUMB, 0xc020_64b2);
        assert_eq!(SET_MASTER, 0x641e);
        assert_eq!(std::mem::size_of::<SyncobjCreate>(), 8);
        assert_eq!(std::mem::size_of::<SyncobjDestroy>(), 8);
        assert_eq!(std::mem::size_of::<SyncobjHandle>(), 24);
        assert_eq!(std::mem::size_of::<SyncobjTransfer>(), 32);
        assert_eq!(std::mem::size_of::<SyncobjTimelineWait>(), 48);
        assert_eq!(std::mem::size_of::<SyncobjTimelineArray>(), 24);
        assert_eq!(SYNCOBJ_CREATE, 0xc008_64bf);
        assert_eq!(SYNCOBJ_DESTROY, 0xc008_64c0);
        assert_eq!(SYNCOBJ_HANDLE_TO_FD, 0xc018_64c1);
        assert_eq!(SYNCOBJ_FD_TO_HANDLE, 0xc018_64c2);
        assert_eq!(SYNCOBJ_TIMELINE_WAIT, 0xc030_64ca);
        assert_eq!(SYNCOBJ_TRANSFER, 0xc020_64cc);
        assert_eq!(SYNCOBJ_TIMELINE_SIGNAL, 0xc018_64cd);
    }
}
