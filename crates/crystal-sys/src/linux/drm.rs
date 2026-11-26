//! Legacy DRM/KMS mode setting with CPU-mapped dumb buffers.
//!
//! The software path needs only the legacy KMS ioctls: resource and
//! connector discovery, dumb XRGB8888 framebuffers, `SETCRTC`, event-driven
//! `PAGE_FLIP`, and the legacy cursor plane (`MODE_CURSOR`), so pointer
//! motion moves a plane instead of redrawing anything.

use super::ffi::{self, IOC_READ, IOC_WRITE, ioc, ioctl_ptr};
use crate::shm::Mapping;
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
const FB_MODIFIERS: u32 = 2;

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
const PAGE_FLIP_EVENT: u32 = 1;
const EVENT_FLIP_COMPLETE: u32 = 2;
const CONNECTOR_LVDS: u32 = 7;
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
    mode: ModeInfo,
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
    file: File,
}

impl Card {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(ffi::O_CLOEXEC | ffi::O_NONBLOCK)
            .open(path)?;
        Ok(Self { file })
    }

    fn fd(&self) -> i32 {
        self.file.as_raw_fd()
    }

    /// Connected outputs, built-in panels first, each with its preferred
    /// mode and a CRTC its encoder can drive.
    pub fn outputs(&self) -> io::Result<Vec<Output>> {
        let mut resources = CardResources::default();
        ioctl_ptr(self.fd(), GET_RESOURCES, &mut resources)?;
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
        ioctl_ptr(self.fd(), GET_RESOURCES, &mut listed)?;
        crtcs.truncate(listed.count_crtcs.min(resources.count_crtcs) as usize);
        connectors.truncate(listed.count_connectors.min(resources.count_connectors) as usize);
        let mut outputs = Vec::new();
        for connector in connectors {
            if let Some(output) = self.connected_output(connector, &crtcs)? {
                outputs.push(output);
            }
        }
        outputs.sort_by_key(|output| !output.internal);
        Ok(outputs)
    }

    fn connected_output(&self, connector_id: u32, crtcs: &[u32]) -> io::Result<Option<Output>> {
        let mut probe = GetConnector {
            connector_id,
            ..GetConnector::default()
        };
        ioctl_ptr(self.fd(), GET_CONNECTOR, &mut probe)?;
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
        ioctl_ptr(self.fd(), GET_CONNECTOR, &mut connector)?;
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
        let Some(crtc) = self.crtc_for(&connector, &encoders, crtcs)? else {
            return Ok(None);
        };
        Ok(Some(Output {
            connector: connector_id,
            crtc,
            width: u32::from(mode.hdisplay),
            height: u32::from(mode.vdisplay),
            refresh_hz: mode.vrefresh,
            internal: matches!(
                connector.connector_type,
                CONNECTOR_LVDS | CONNECTOR_EDP | CONNECTOR_DSI
            ),
            mode,
        }))
    }

    fn crtc_for(
        &self,
        connector: &GetConnector,
        encoders: &[u32],
        crtcs: &[u32],
    ) -> io::Result<Option<u32>> {
        if connector.encoder_id != 0 {
            let mut encoder = GetEncoder {
                encoder_id: connector.encoder_id,
                ..GetEncoder::default()
            };
            ioctl_ptr(self.fd(), GET_ENCODER, &mut encoder)?;
            if encoder.crtc_id != 0 {
                return Ok(Some(encoder.crtc_id));
            }
        }
        for &encoder_id in encoders {
            let mut encoder = GetEncoder {
                encoder_id,
                ..GetEncoder::default()
            };
            ioctl_ptr(self.fd(), GET_ENCODER, &mut encoder)?;
            if let Some(&crtc) = crtcs
                .iter()
                .enumerate()
                .find(|(index, _)| *index < 32 && encoder.possible_crtcs & (1 << index) != 0)
                .map(|(_, crtc)| crtc)
            {
                return Ok(Some(crtc));
            }
        }
        Ok(None)
    }

    pub fn create_framebuffer(&self, width: u32, height: u32) -> io::Result<Framebuffer> {
        let mut dumb = CreateDumb {
            width,
            height,
            bpp: 32,
            ..CreateDumb::default()
        };
        ioctl_ptr(self.fd(), CREATE_DUMB, &mut dumb)?;
        let release = |card: &Self| {
            let mut handle = dumb.handle;
            let _ = ioctl_ptr(card.fd(), DESTROY_DUMB, &mut handle);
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
        if let Err(error) = ioctl_ptr(self.fd(), ADD_FB, &mut command) {
            release(self);
            return Err(error);
        }
        let mut map = MapDumb {
            handle: dumb.handle,
            ..MapDumb::default()
        };
        let mapping = ioctl_ptr(self.fd(), MAP_DUMB, &mut map).and_then(|()| {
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
                let _ = ioctl_ptr(self.fd(), REMOVE_FB, &mut fb_id);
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
        let _ = ioctl_ptr(self.fd(), REMOVE_FB, &mut fb_id);
        if dumb {
            let mut handle = handle;
            let _ = ioctl_ptr(self.fd(), DESTROY_DUMB, &mut handle);
        } else {
            let mut close = GemClose { handle, pad: 0 };
            let _ = ioctl_ptr(self.fd(), GEM_CLOSE, &mut close);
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
        ioctl_ptr(self.fd(), PRIME_FD_TO_HANDLE, &mut prime)?;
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
        if let Err(error) = ioctl_ptr(self.fd(), ADD_FB2, &mut command) {
            let mut close = GemClose {
                handle: prime.handle,
                pad: 0,
            };
            let _ = ioctl_ptr(self.fd(), GEM_CLOSE, &mut close);
            return Err(error);
        }
        Ok(Framebuffer {
            fb_id: command.fb_id,
            handle: prime.handle,
            pitch: stride,
            mapping: None,
        })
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
        ioctl_ptr(self.fd(), GET_CAP, &mut request).ok()?;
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
        ioctl_ptr(self.fd(), CREATE_DUMB, &mut dumb)?;
        let mut map = MapDumb {
            handle: dumb.handle,
            ..MapDumb::default()
        };
        let mapping = ioctl_ptr(self.fd(), MAP_DUMB, &mut map).and_then(|()| {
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
                let _ = ioctl_ptr(self.fd(), DESTROY_DUMB, &mut handle);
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
        let _ = ioctl_ptr(self.fd(), DESTROY_DUMB, &mut handle);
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
        ioctl_ptr(self.fd(), MODE_CURSOR, &mut request)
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
        ioctl_ptr(self.fd(), MODE_CURSOR, &mut request)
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
        ioctl_ptr(self.fd(), SET_CRTC, &mut request)
    }

    /// Queues `framebuffer` for the next vblank. Completion arrives as a
    /// readable event on the card descriptor; see [`Self::read_flip_events`].
    pub fn page_flip(&self, output: &Output, framebuffer: &Framebuffer) -> io::Result<()> {
        let mut request = PageFlip {
            crtc_id: output.crtc,
            fb_id: framebuffer.fb_id,
            flags: PAGE_FLIP_EVENT,
            ..PageFlip::default()
        };
        ioctl_ptr(self.fd(), PAGE_FLIP, &mut request)
    }

    /// Drains pending DRM events and returns how many flips completed.
    pub fn read_flip_events(&self) -> io::Result<usize> {
        let mut buffer = [0u8; 1024];
        let mut completed = 0;
        loop {
            let count = match (&self.file).read(&mut buffer) {
                Ok(count) => count,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(completed),
                Err(error) => return Err(error),
            };
            if count == 0 {
                return Ok(completed);
            }
            let mut offset = 0;
            while offset + 8 <= count {
                let kind = u32::from_ne_bytes(buffer[offset..offset + 4].try_into().unwrap());
                let length =
                    u32::from_ne_bytes(buffer[offset + 4..offset + 8].try_into().unwrap()) as usize;
                if length < 8 {
                    break;
                }
                if kind == EVENT_FLIP_COMPLETE {
                    completed += 1;
                }
                offset += length;
            }
        }
    }

    /// Acquires or drops DRM master. Dropping lets another session (or the
    /// text console) drive the display while Crystal's VT is inactive.
    pub fn set_master(&self, master: bool) -> io::Result<()> {
        ffi::ioctl_int(self.fd(), if master { SET_MASTER } else { DROP_MASTER }, 0)
    }

    pub fn save_crtc(&self, output: &Output) -> io::Result<CrtcState> {
        let mut crtc = ModeCrtc {
            crtc_id: output.crtc,
            ..ModeCrtc::default()
        };
        ioctl_ptr(self.fd(), GET_CRTC, &mut crtc)?;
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
        ioctl_ptr(self.fd(), SET_CRTC, &mut request)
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
        let mut cap = GetCap {
            capability: CAP_SYNCOBJ_TIMELINE,
            value: 0,
        };
        ioctl_ptr(file.as_raw_fd(), GET_CAP, &mut cap)?;
        if cap.value == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "DRM device does not support timeline syncobjs",
            ));
        }
        Ok(Self {
            file: Arc::new(file),
        })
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
        ioctl_ptr(self.file.as_raw_fd(), SYNCOBJ_FD_TO_HANDLE, &mut req)?;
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
        ioctl_ptr(self.file.as_raw_fd(), SYNCOBJ_CREATE, &mut create)?;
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
        ioctl_ptr(self.file.as_raw_fd(), SYNCOBJ_HANDLE_TO_FD, &mut export)?;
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
        ioctl_ptr(fd, SYNCOBJ_CREATE, &mut create)?;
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
            ioctl_ptr(fd, SYNCOBJ_TRANSFER, &mut xfer)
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
        match ioctl_ptr(fd, SYNCOBJ_HANDLE_TO_FD, &mut export) {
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
        ioctl_ptr(self.device.as_raw_fd(), SYNCOBJ_TIMELINE_SIGNAL, &mut req)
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
        let now_ns = (ts.seconds as i64)
            .saturating_mul(1_000_000_000)
            .saturating_add(ts.nanoseconds as i64);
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
        ioctl_ptr(self.device.as_raw_fd(), SYNCOBJ_TIMELINE_WAIT, &mut req)
    }
}

impl Drop for SyncobjTimeline {
    fn drop(&mut self) {
        let mut req = SyncobjDestroy {
            handle: self.handle,
            pad: 0,
        };
        let _ = ioctl_ptr(self.device.as_raw_fd(), SYNCOBJ_DESTROY, &mut req);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
