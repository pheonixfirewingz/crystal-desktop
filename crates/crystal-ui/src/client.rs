//! Wayland client runtime behind [`crate::run`]: one connection, many surfaces,
//! shared-memory and dmabuf buffers, clipboard, drag and drop, and text input.
use crate::geom::DamageList;
use crystal_renderer::{GlassRegion, Rect, ScrolledPixels, Tokens};
use crystal_sys::fd::AsFd;
use crystal_wayland::{Arguments, Connection, Reader};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub mod protocol {
    pub use crystal_wayland::protocol::*;

    /// `crystal_a11y_provider_v1` (`protocols/crystal_a11y_v1.xml`).
    pub const A11Y_PROVIDER_VERSION: u32 = 1;
    pub const A11Y_REQ_DESTROY: u16 = 0;
    pub const A11Y_REQ_SNAPSHOT: u16 = 1;
    pub const A11Y_REQ_CHANGED: u16 = 2;
    pub const A11Y_REQ_PERFORMED: u16 = 3;
    pub const A11Y_REQ_SET_PRIVATE: u16 = 4;
    pub const A11Y_EVT_SUBSCRIBE: u16 = 0;
    pub const A11Y_EVT_SNAPSHOT_REQUEST: u16 = 1;
    pub const A11Y_EVT_PERFORM: u16 = 2;
    pub const A11Y_PERFORMED_OK: u32 = 0;
    pub const A11Y_PERFORMED_REFUSED: u32 = 1;
    pub const A11Y_PERFORMED_UNKNOWN: u32 = 2;
    pub const A11Y_REQUESTS: &[(u16, &str)] = &[
        (A11Y_REQ_DESTROY, "destroy"),
        (A11Y_REQ_SNAPSHOT, "snapshot"),
        (A11Y_REQ_CHANGED, "changed"),
        (A11Y_REQ_PERFORMED, "performed"),
        (A11Y_REQ_SET_PRIVATE, "set_private"),
    ];
    pub const A11Y_EVENTS: &[(u16, &str)] = &[
        (A11Y_EVT_SUBSCRIBE, "subscribe"),
        (A11Y_EVT_SNAPSHOT_REQUEST, "snapshot_request"),
        (A11Y_EVT_PERFORM, "perform"),
    ];
}

const DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const SYNC: u32 = 3;
const COMPOSITOR: u32 = 4;
const SHM: u32 = 5;
const WM_BASE: u32 = 6;
const SEAT: u32 = 7;
const POINTER: u32 = 8;
const KEYBOARD: u32 = 9;
const DATA_DEVICE_MANAGER: u32 = 13;
const DATA_DEVICE: u32 = 14;
const CRYSTAL_THEME: u32 = 15;
const CRYSTAL_GLASS: u32 = 16;
const CRYSTAL_SHELL: u32 = 17;
const LINUX_DMABUF: u32 = 18;
const DMABUF_FEEDBACK: u32 = 19;
const DMABUF_SYNC: u32 = 20;
const DECORATION_MANAGER: u32 = 21;
const CRYSTAL_A11Y: u32 = 22;
const VIEWPORTER: u32 = 23;
const FRACTIONAL_SCALE_MANAGER: u32 = 24;
const OUTPUT: u32 = 25;
const TEXT_INPUT_MANAGER: u32 = 26;
const TEXT_INPUT: u32 = 27;
const INPUT_METHOD_MANAGER: u32 = 28;
const INPUT_METHOD: u32 = 29;
const VIRTUAL_KEYBOARD_MANAGER: u32 = 30;
const VIRTUAL_KEYBOARD: u32 = 31;
const CRYSTAL_SCROLL: u32 = 32;
const FIRST_DYNAMIC_ID: u32 = 33;
const KEYMAP_FORMAT_XKB_V1: u32 = 1;
const MAX_KEYMAP_BYTES: usize = 1 << 20;
/// App sources [`WaylandRuntime::wait`] watches beside the Wayland socket,
/// a paste, a drop and the clipboard sends; each has one bit of the ready
/// mask.
pub const MAX_EXTRA_SOURCES: usize = {
    let free = crystal_sys::poll::MAX_FDS - 3 - crate::data_send::MAX_SENDS;
    if free < u32::BITS as usize {
        free
    } else {
        u32::BITS as usize
    }
};
const _: () = assert!(MAX_EXTRA_SOURCES <= u32::BITS as usize);
/// Ids from here up belong to objects the server creates.
const SERVER_ID_START: u32 = 0xff00_0000;
/// Released ids kept for reuse; beyond this, fresh ids are used.
const MAX_FREE_IDS: usize = 256;

/// Largest clipboard paste or drag-and-drop payload read into memory.
const MAX_TRANSFER_BYTES: usize = 4 << 20;

/// `crystal_shell_v1` (trusted shell only) version and the requests the
/// runtime issues itself.
pub const CRYSTAL_SHELL_VERSION: u32 = 1;
const SHELL_REQ_SET_ROLE: u16 = 6;
const SHELL_REQ_SET_POSITION: u16 = 11;
const SHELL_REQ_SET_TITLE: u16 = 32;

/// Stable identifier for a surface managed by [`WaylandRuntime`] and [`crate::App`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SurfaceId(pub u32);

impl SurfaceId {
    pub const PRIMARY: Self = Self(0);
}

/// Wayland shell role for a surface created in [`WaylandRuntime`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceRoleSpec {
    Toplevel {
        title: String,
        app_id: String,
    },
    Popup {
        parent: SurfaceId,
        anchor_x: i32,
        anchor_y: i32,
        anchor_w: i32,
        anchor_h: u32,
        width: u32,
        height: u32,
    },
    /// Bare `wl_surface` without `xdg_surface`.
    Raw,
    /// Trusted-shell surface: a bare `wl_surface` given a `crystal_shell_v1`
    /// role and an output position.
    Shell {
        role: u32,
        position: (i32, i32),
        /// How the screen reader and the AI connection name it
        /// (`crystal_shell_v1.set_title`); empty sends nothing.
        title: &'static str,
    },
    /// Input-method popup surface (`zwp_input_popup_surface_v2`), anchored
    /// to the active text cursor by the compositor.
    InputPopup,
}

impl SurfaceRoleSpec {
    /// Whether the surface is drawn at the size it was asked for, with no
    /// configure from the compositor to wait for.
    pub(crate) fn sizes_itself(&self) -> bool {
        match self {
            Self::Raw | Self::Shell { .. } | Self::InputPopup => true,
            Self::Toplevel { .. } | Self::Popup { .. } => false,
        }
    }
}

/// One argument of a raw protocol request sent with
/// [`WaylandRuntime::shell_request`]. `Surface` names a runtime surface and
/// is sent as its `wl_surface` object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireArg {
    Uint(u32),
    Int(i32),
    Surface(SurfaceId),
    Str(String),
}

/// Specification used to create a surface in [`WaylandRuntime`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceSpec {
    pub role: SurfaceRoleSpec,
    pub initial_size: (u32, u32),
    pub min_size: Option<(u32, u32)>,
    pub argb: bool,
}

impl SurfaceSpec {
    pub fn toplevel(title: impl Into<String>, app_id: impl Into<String>, size: (u32, u32)) -> Self {
        Self {
            role: SurfaceRoleSpec::Toplevel {
                title: title.into(),
                app_id: app_id.into(),
            },
            initial_size: size,
            min_size: None,
            argb: true,
        }
    }

    /// Sets the logical minimum content size advertised via `xdg_toplevel.set_min_size`.
    pub const fn with_min_size(mut self, width: u32, height: u32) -> Self {
        self.min_size = Some((width, height));
        self
    }
}

/// Events emitted by [`WaylandRuntime::poll_event`], tagged with target [`SurfaceId`].
#[derive(Clone, Debug, PartialEq)]
pub enum RuntimeEvent {
    /// The compositor no longer reads a GPU buffer the app shared.
    BufferReleased {
        buffer: u32,
    },
    Configure {
        surface: SurfaceId,
        width: u32,
        height: u32,
    },
    /// The displays changed (one came, went, moved, or changed mode).
    Outputs(Vec<crate::outputs::OutputInfo>),
    /// Preferred fractional scale (`wp_fractional_scale_v1`) or output scale changed.
    Scale {
        surface: SurfaceId,
        scale: crate::geom::Scale,
    },
    Theme {
        surface: Option<SurfaceId>,
        tokens: Tokens,
    },
    Layout {
        compact: bool,
    },
    Close {
        surface: SurfaceId,
    },
    PointerEnter {
        surface: SurfaceId,
        x: f64,
        y: f64,
    },
    PointerLeave {
        surface: SurfaceId,
    },
    PointerMotion {
        surface: SurfaceId,
        x: f64,
        y: f64,
    },
    PointerButton {
        surface: SurfaceId,
        button: u32,
        pressed: bool,
    },
    PointerAxis {
        surface: SurfaceId,
        axis: u32,
        value: f64,
    },
    KeyboardEnter {
        surface: SurfaceId,
    },
    KeyboardLeave {
        surface: SurfaceId,
    },
    Key {
        surface: SurfaceId,
        key: u32,
        pressed: bool,
    },
    Modifiers {
        depressed: u32,
        latched: u32,
        locked: u32,
        group: u32,
    },
    /// `wl_keyboard.repeat_info`: repeats per second (zero: none) and the
    /// delay before the first, in milliseconds.
    RepeatInfo {
        rate: i32,
        delay: i32,
    },
    Keymap(String),
    Frame {
        surface: SurfaceId,
    },
    PopupDone {
        surface: SurfaceId,
    },
    /// A Wayland drag-and-drop operation entered `surface`.
    DragEnter {
        surface: SurfaceId,
        x: f64,
        y: f64,
        mime_types: Vec<String>,
        source_actions: u32,
    },
    /// Pointer moved over `surface` during a Wayland drag-and-drop operation.
    DragMotion {
        surface: SurfaceId,
        x: f64,
        y: f64,
    },
    /// Wayland drag-and-drop left `surface`.
    DragLeave {
        surface: SurfaceId,
    },
    /// A Wayland drag started by this client finished or was cancelled.
    DragFinished {
        cancelled: bool,
        action: u32,
    },
    /// A `crystal_shell_v1` event (trusted shell only), undecoded.
    Protocol {
        opcode: u16,
        body: Vec<u8>,
    },
    /// The compositor starts (`on`) or stops wanting `changed` for a surface.
    A11ySubscribe {
        surface: SurfaceId,
        on: bool,
    },
    /// Describe `surface` now; answer with [`WaylandRuntime::a11y_snapshot`].
    A11ySnapshotRequest {
        serial: u32,
        surface: SurfaceId,
    },
    /// Run `action` (a raw `action` code) on node `node` of `surface`;
    /// answer with [`WaylandRuntime::a11y_performed`]. `surface` is `None`
    /// when the event named a surface this client does not have.
    A11yPerform {
        serial: u32,
        surface: Option<SurfaceId>,
        node: u64,
        /// The generation of the snapshot the consumer read `node` from.
        generation: u64,
        action: u32,
        value: String,
    },
    /// The input method's changes to the focused text field, applied at
    /// once (`zwp_text_input_v3.done`): delete around the caret (bytes
    /// before, after), insert `commit`, then show `preedit` (text and its
    /// cursor, a byte offset) at the caret. No preedit clears it.
    TextInput {
        delete: (u32, u32),
        commit: Option<String>,
        preedit: Option<(String, Option<usize>)>,
    },
    /// A `zwp_input_method_v2`, keyboard-grab, or `zwp_input_popup_surface_v2`
    /// event (only delivered to the compositor's input-method connection).
    InputMethod(InputMethodEvent),
}

/// Events from `zwp_input_method_v2`, its keyboard grab, and
/// `zwp_input_popup_surface_v2`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputMethodEvent {
    Activate,
    Deactivate,
    Surrounding {
        text: String,
        cursor: u32,
        anchor: u32,
    },
    ContentType {
        hint: u32,
        purpose: u32,
    },
    Done,
    /// Another input method serves the seat.
    Unavailable,
    Keymap(String),
    Key {
        key: u32,
        pressed: bool,
    },
    Modifiers([u32; 4]),
    Repeat {
        rate: i32,
        delay: i32,
    },
    /// The text cursor rectangle in popup-local coordinates.
    CursorRect {
        surface: SurfaceId,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
}

/// What a text field tells the input method ([`WaylandRuntime::sync_text_input`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextInputState {
    pub surface: SurfaceId,
    /// Text around the caret, with the caret and anchor as byte offsets.
    pub surrounding: Option<(String, u32, u32)>,
    /// `zwp_text_input_v3` content hint and purpose.
    pub hint: u32,
    pub purpose: u32,
    /// The caret in surface coordinates `(x, y, width, height)`.
    pub cursor: Option<(i32, i32, i32, i32)>,
}

/// Pending `zwp_text_input_v3` events until `done`.
#[derive(Debug, Default)]
struct TextInputPending {
    preedit: Option<(String, Option<usize>)>,
    commit: Option<String>,
    delete: (u32, u32),
}

/// Completed drag-and-drop payload read asynchronously from a `wl_data_offer`.
#[derive(Clone, Debug)]
pub struct DropPayload {
    pub surface: SurfaceId,
    pub x: f64,
    pub y: f64,
    pub action: u32,
    pub mime: String,
    pub bytes: Vec<u8>,
}

struct DataOfferInfo {
    mime_types: Vec<String>,
    source_actions: u32,
    chosen_action: u32,
}

struct ActiveDragSource {
    id: u32,
    payloads: Vec<(String, std::sync::Arc<[u8]>)>,
    icon_surface: Option<u32>,
    chosen_action: u32,
}

struct ActiveDragOffer {
    id: u32,
    serial: u32,
    surface: SurfaceId,
    x: f64,
    y: f64,
    accepted_mime: Option<String>,
    chosen_action: u32,
}

struct PendingPaste {
    reader: File,
    bytes: Vec<u8>,
}

struct PendingDrop {
    offer: u32,
    surface: SurfaceId,
    x: f64,
    y: f64,
    action: u32,
    mime: String,
    reader: File,
    bytes: Vec<u8>,
}

/// Readiness outcome returned by [`WaylandRuntime::wait`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaitResult {
    pub wayland_ready: bool,
    pub timed_out: bool,
    extra_ready_mask: u32,
}

impl WaitResult {
    #[inline]
    pub fn is_extra_ready(self, index: usize) -> bool {
        index < MAX_EXTRA_SOURCES && (self.extra_ready_mask & (1u32 << index)) != 0
    }
}

/// A pool has room for this share of its buffer after it, for the changed
/// pixels of a scrolled frame ([`ScrolledPixels::packed`]). It takes memory
/// only once used.
const PACKED_SHARE: usize = 8;

struct ShmSlot {
    pool_id: u32,
    buffer_id: u32,
    _file: File,
    mapping: crystal_sys::shm::Mapping,
    width: u32,
    height: u32,
    argb: bool,
    busy: bool,
    pending_sync: DamageList,
    /// Never painted: the memfd is all zeros and none of it is resident.
    zeroed: bool,
}

impl ShmSlot {
    /// Copies the pixels of `scrolled`'s narrow pieces together after the
    /// buffer, if they fit.
    fn pack(&mut self, scrolled: &mut ScrolledPixels) {
        scrolled.narrow_first(self.width);
        let width = self.width as usize;
        let len = width * self.height as usize;
        let (buffer, mut room) = self.mapping.pixels_mut().split_at_mut(len);
        for rect in scrolled.narrow(self.width) {
            for y in rect.y as usize..rect.y as usize + rect.height as usize {
                let start = y * width + rect.x as usize;
                let row = &buffer[start..start + rect.width as usize];
                let Some((target, rest)) = room.split_at_mut_checked(row.len()) else {
                    return;
                };
                target.copy_from_slice(row);
                room = rest;
            }
        }
        scrolled.packed = u32::try_from(len * 4).ok();
    }
}

/// `pixel` (premultiplied ARGB) with every channel scaled by `alpha`/255.
pub(crate) fn scale_premultiplied(pixel: u32, alpha: u32) -> u32 {
    let scale = |shift: u32| ((((pixel >> shift) & 255) * alpha + 127) / 255) << shift;
    scale(24) | scale(16) | scale(8) | scale(0)
}

struct RuntimeSurface {
    wl_surface: u32,
    xdg_surface: Option<u32>,
    xdg_toplevel: Option<u32>,
    xdg_popup: Option<u32>,
    input_popup: Option<u32>,
    pending_size: (u32, u32),
    size: (u32, u32),
    logical_size: (u32, u32),
    scale: crate::geom::Scale,
    viewport: Option<u32>,
    fractional_scale: Option<u32>,
    viewport_dest_sent: Option<(i32, i32)>,
    buffer_scale_sent: u32,
    configured: bool,
    /// The toplevel's `zxdg_toplevel_decoration_v1` (Crystal's frame).
    decoration: Option<u32>,
    slots: [Option<ShmSlot>; 2],
    last_presented_slot: usize,
}

/// Multi-surface Wayland client runtime driving all surfaces of an application
/// over a single nonblocking Wayland socket with reusable double-buffered SHM
/// slots and damage commits.
pub struct WaylandRuntime {
    connection: Connection,
    /// Messages read during connection setup before switching to nonblocking.
    pending_messages: VecDeque<crystal_wayland::Message>,
    next_id: u32,
    /// Ids the server released (`wl_display.delete_id`), reused first.
    free_ids: Vec<u32>,
    surfaces: HashMap<SurfaceId, RuntimeSurface>,
    wl_surface_to_id: HashMap<u32, SurfaceId>,
    xdg_surface_to_id: HashMap<u32, SurfaceId>,
    toplevel_to_id: HashMap<u32, SurfaceId>,
    popup_to_id: HashMap<u32, SurfaceId>,
    input_popup_to_id: HashMap<u32, SurfaceId>,
    fractional_scale_to_id: HashMap<u32, SurfaceId>,
    callbacks: HashMap<u32, SurfaceId>,
    buffer_to_slot: HashMap<u32, (SurfaceId, usize)>,
    ephemeral_buffers: HashSet<u32>,
    pointer_focus: Option<SurfaceId>,
    keyboard_focus: Option<SurfaceId>,
    data_device: bool,
    data_sources: HashMap<u32, std::sync::Arc<[u8]>>,
    /// Clipboard and drag data still being written to pasting apps.
    sends: crate::data_send::Sends,
    data_offers: HashMap<u32, DataOfferInfo>,
    selection_offer: Option<u32>,
    pending_paste: Option<PendingPaste>,
    active_drag_source: Option<ActiveDragSource>,
    active_drag_offer: Option<ActiveDragOffer>,
    pending_drop: Option<PendingDrop>,
    last_serial: u32,
    last_pointer_button_serial: u32,
    crystal_theme: bool,
    crystal_glass: bool,
    crystal_scroll: bool,
    crystal_shell: bool,
    tokens: Tokens,
    compact: Option<bool>,
    /// The compositor's GPU and the dma-buf layouts it reads, when it
    /// takes GPU buffers (`zwp_linux_dmabuf_v1`).
    gpu: Option<GpuTarget>,
    /// GPU buffers the app made; their releases are reported as events.
    gpu_buffers: HashSet<u32>,
    /// `zxdg_decoration_manager_v1` is bound.
    decorations: bool,
    /// `crystal_a11y_provider_v1` is bound.
    a11y: bool,
    /// `wp_viewporter` is bound.
    viewporter: bool,
    /// `wp_fractional_scale_manager_v1` is bound.
    fractional_scale_manager: bool,
    /// Most recent scale reported by `wp_fractional_scale_v1` or `wl_output`.
    output_scale: crate::geom::Scale,
    /// `zwp_text_input_v3` is bound.
    text_input: bool,
    /// The surface the text input last entered.
    text_input_surface: Option<SurfaceId>,
    /// What was last enabled and committed.
    text_input_sent: Option<TextInputState>,
    text_input_pending: TextInputPending,
    /// `zwp_input_method_v2` is bound (input-method client only).
    input_method: bool,
    /// Active `zwp_input_method_keyboard_grab_v2` object id.
    input_method_grab: Option<u32>,
    /// `zwp_virtual_keyboard_manager_v1` is bound.
    virtual_keyboard_manager: bool,
    /// A keymap has been uploaded to `VIRTUAL_KEYBOARD`.
    virtual_keyboard_ready: bool,
    /// Every display (`wl_output` with its `zxdg_output_v1`).
    outputs: crate::outputs::Outputs,
}

/// Where an app's GPU rendering goes: the compositor's render node
/// (`dev_t`) and the (fourcc, modifier) pairs it imports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GpuTarget {
    pub device: u64,
    pub formats: Vec<(u32, u64)>,
}

/// Binds `zwp_linux_dmabuf_v1` and reads its default feedback with one
/// blocking round trip during connection setup. Call it before binding
/// anything else: other events arriving meanwhile would be dropped.
fn discover_gpu(
    connection: &mut Connection,
    globals: &HashMap<String, (u32, u32)>,
) -> io::Result<Option<GpuTarget>> {
    if !globals
        .get("zwp_linux_dmabuf_v1")
        .is_some_and(|&(_, version)| version >= 4)
    {
        return Ok(None);
    }
    bind(connection, globals, "zwp_linux_dmabuf_v1", 4, LINUX_DMABUF)?;
    connection.register_fd_event(DMABUF_FEEDBACK, 1, 1);
    connection.send(LINUX_DMABUF, 2, Arguments::new().new_id(DMABUF_FEEDBACK))?;
    connection.send(DISPLAY, 0, Arguments::new().new_id(DMABUF_SYNC))?;
    let mut table = Vec::new();
    let mut device = None;
    let mut indices = Vec::new();
    loop {
        let mut message = connection.receive()?;
        match (message.sender_id, message.opcode) {
            (DMABUF_FEEDBACK, 1) => {
                let size = Reader::new(&message.body).uint()? as usize;
                let fd = message
                    .fds
                    .pop()
                    .ok_or_else(|| io::Error::other("dma-buf format table without fd"))?;
                // Read with positioned I/O, never mapped.
                table = vec![0u8; size.min(1 << 20)];
                crystal_sys::fs::FileExt::read_exact_at(&File::from(fd), &mut table, 0)?;
            }
            (DMABUF_FEEDBACK, 2) => {
                let bytes = Reader::new(&message.body).array()?;
                device = bytes.try_into().ok().map(u64::from_ne_bytes);
            }
            (DMABUF_FEEDBACK, 5) => {
                let bytes = Reader::new(&message.body).array()?;
                indices.extend(
                    bytes
                        .chunks_exact(2)
                        .map(|pair| usize::from(u16::from_ne_bytes([pair[0], pair[1]]))),
                );
            }
            (DMABUF_SYNC, 0) => break,
            _ => {}
        }
    }
    connection.send(DMABUF_FEEDBACK, 0, Arguments::new())?;
    let formats = indices
        .into_iter()
        .filter_map(|index| table.get(index * 16..index * 16 + 16))
        .map(|entry| {
            let format = u32::from_ne_bytes(entry[..4].try_into().expect("four bytes"));
            let modifier = u64::from_ne_bytes(entry[8..].try_into().expect("eight bytes"));
            (format, modifier)
        })
        .collect();
    Ok(device.map(|device| GpuTarget { device, formats }))
}

impl std::fmt::Debug for WaylandRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WaylandRuntime")
            .field("surfaces", &self.surfaces.len())
            .finish_non_exhaustive()
    }
}

impl WaylandRuntime {
    pub fn connect_default() -> io::Result<Self> {
        let path = display_path()?;
        Self::connect_to_path(&path)
    }

    pub fn connect_to_path(path: &Path) -> io::Result<Self> {
        Self::connect_connection(Connection::connect(path)?)
    }

    /// Connects over an already-open socket (the trusted shell's inherited
    /// descriptor).
    pub fn connect_stream(stream: crystal_sys::net::UnixStream) -> io::Result<Self> {
        Self::connect_connection(Connection::from_stream(stream)?)
    }

    fn connect_connection(mut connection: Connection) -> io::Result<Self> {
        connection.send(DISPLAY, 1, Arguments::new().new_id(REGISTRY))?;
        connection.send(DISPLAY, 0, Arguments::new().new_id(SYNC))?;
        let mut globals = HashMap::new();
        let mut output_globals = Vec::new();
        loop {
            let message = connection.receive()?;
            match (message.sender_id, message.opcode) {
                (REGISTRY, 0) => {
                    let mut reader = Reader::new(&message.body);
                    let name = reader.uint()?;
                    let interface = reader.string()?.to_owned();
                    let version = reader.uint()?;
                    if interface == "wl_output" {
                        output_globals.push((name, version));
                    }
                    // Several displays announce several `wl_output`s: the
                    // first is the primary's.
                    globals.entry(interface).or_insert((name, version));
                }
                (SYNC, 0) => break,
                _ => {}
            }
        }
        let input_method =
            globals.contains_key("zwp_input_method_manager_v2") && globals.contains_key("wl_seat");
        // First, while nothing else is bound: the round trip below reads
        // only its own events, and must not swallow keymaps or theme state.
        let gpu = if input_method {
            None
        } else {
            discover_gpu(&mut connection, &globals)?
        };
        bind(&mut connection, &globals, "wl_compositor", 4, COMPOSITOR)?;
        bind(&mut connection, &globals, "wl_shm", 1, SHM)?;
        if globals.contains_key("xdg_wm_base") {
            bind(&mut connection, &globals, "xdg_wm_base", 6, WM_BASE)?;
        }
        let decorations = globals.contains_key("zxdg_decoration_manager_v1");
        if decorations {
            bind(
                &mut connection,
                &globals,
                "zxdg_decoration_manager_v1",
                1,
                DECORATION_MANAGER,
            )?;
        }
        let crystal_shell = globals.contains_key("crystal_shell_v1");
        if crystal_shell {
            bind(
                &mut connection,
                &globals,
                "crystal_shell_v1",
                CRYSTAL_SHELL_VERSION,
                CRYSTAL_SHELL,
            )?;
        }
        if globals.contains_key("wl_seat") {
            bind(&mut connection, &globals, "wl_seat", 7, SEAT)?;
            connection.send(SEAT, 0, Arguments::new().new_id(POINTER))?;
            if !input_method {
                connection.send(SEAT, 1, Arguments::new().new_id(KEYBOARD))?;
                connection.register_fd_event(KEYBOARD, 0, 1);
            }
        }
        let data_device = !input_method
            && globals.contains_key("wl_data_device_manager")
            && globals.contains_key("wl_seat");
        if data_device {
            bind(
                &mut connection,
                &globals,
                "wl_data_device_manager",
                3,
                DATA_DEVICE_MANAGER,
            )?;
            connection.send(
                DATA_DEVICE_MANAGER,
                1,
                Arguments::new().new_id(DATA_DEVICE).object(SEAT),
            )?;
        }
        let crystal_theme = globals.contains_key("crystal_theme_v1");
        if crystal_theme {
            bind(
                &mut connection,
                &globals,
                "crystal_theme_v1",
                protocol::CRYSTAL_THEME_VERSION,
                CRYSTAL_THEME,
            )?;
        }
        let crystal_glass = globals.contains_key("crystal_glass_v1");
        if crystal_glass {
            bind(
                &mut connection,
                &globals,
                "crystal_glass_v1",
                protocol::CRYSTAL_GLASS_VERSION,
                CRYSTAL_GLASS,
            )?;
        }
        let crystal_scroll = globals.contains_key("crystal_scroll_v1");
        if crystal_scroll {
            bind(
                &mut connection,
                &globals,
                "crystal_scroll_v1",
                protocol::CRYSTAL_SCROLL_VERSION,
                CRYSTAL_SCROLL,
            )?;
        }
        let a11y = globals.contains_key("crystal_a11y_provider_v1");
        if a11y {
            bind(
                &mut connection,
                &globals,
                "crystal_a11y_provider_v1",
                protocol::A11Y_PROVIDER_VERSION,
                CRYSTAL_A11Y,
            )?;
        }
        let viewporter = globals.contains_key("wp_viewporter");
        if viewporter {
            bind(&mut connection, &globals, "wp_viewporter", 1, VIEWPORTER)?;
        }
        let fractional_scale_manager = globals.contains_key("wp_fractional_scale_manager_v1");
        if fractional_scale_manager {
            bind(
                &mut connection,
                &globals,
                "wp_fractional_scale_manager_v1",
                1,
                FRACTIONAL_SCALE_MANAGER,
            )?;
        }
        if globals.contains_key("wl_output") {
            bind(&mut connection, &globals, "wl_output", 4, OUTPUT)?;
        }
        // Composed input and the emoji picker reach text fields through
        // the compositor's input method.
        let text_input = !input_method
            && globals.contains_key("zwp_text_input_manager_v3")
            && globals.contains_key("wl_seat");
        if text_input {
            bind(
                &mut connection,
                &globals,
                "zwp_text_input_manager_v3",
                1,
                TEXT_INPUT_MANAGER,
            )?;
            connection.send(
                TEXT_INPUT_MANAGER,
                1,
                Arguments::new().new_id(TEXT_INPUT).object(SEAT),
            )?;
        }
        let virtual_keyboard_manager =
            input_method && globals.contains_key("zwp_virtual_keyboard_manager_v1");
        let mut next_id = FIRST_DYNAMIC_ID;
        let mut pending_messages = VecDeque::new();
        if input_method {
            bind(
                &mut connection,
                &globals,
                "zwp_input_method_manager_v2",
                1,
                INPUT_METHOD_MANAGER,
            )?;
            connection.send(
                INPUT_METHOD_MANAGER,
                0,
                Arguments::new().object(SEAT).new_id(INPUT_METHOD),
            )?;
            if virtual_keyboard_manager {
                bind(
                    &mut connection,
                    &globals,
                    "zwp_virtual_keyboard_manager_v1",
                    1,
                    VIRTUAL_KEYBOARD_MANAGER,
                )?;
                connection.send(
                    VIRTUAL_KEYBOARD_MANAGER,
                    0,
                    Arguments::new().object(SEAT).new_id(VIRTUAL_KEYBOARD),
                )?;
            }
            // Read the initial state (an already-active text field, theme,
            // output scale) so the first turn sees it before rendering.
            let sync = next_id;
            next_id += 1;
            connection.send(DISPLAY, 0, Arguments::new().new_id(sync))?;
            loop {
                let message = connection.receive()?;
                if (message.sender_id, message.opcode) == (sync, 0) {
                    break;
                }
                if (message.sender_id, message.opcode) == (DISPLAY, 0) {
                    let mut reader = Reader::new(&message.body);
                    let _object = reader.uint()?;
                    let _code = reader.uint()?;
                    return Err(io::Error::other(format!(
                        "Wayland error: {}",
                        reader.string()?
                    )));
                }
                pending_messages.push_back(message);
            }
        }
        connection.set_nonblocking(true)?;
        let xdg_output_manager = globals.get("zxdg_output_manager_v1").copied();
        let mut runtime = Self {
            connection,
            pending_messages,
            next_id,
            free_ids: Vec::new(),
            surfaces: HashMap::new(),
            wl_surface_to_id: HashMap::new(),
            xdg_surface_to_id: HashMap::new(),
            toplevel_to_id: HashMap::new(),
            popup_to_id: HashMap::new(),
            input_popup_to_id: HashMap::new(),
            fractional_scale_to_id: HashMap::new(),
            callbacks: HashMap::new(),
            buffer_to_slot: HashMap::new(),
            ephemeral_buffers: HashSet::new(),
            pointer_focus: None,
            keyboard_focus: None,
            data_device,
            data_sources: HashMap::new(),
            sends: crate::data_send::Sends::default(),
            data_offers: HashMap::new(),
            selection_offer: None,
            pending_paste: None,
            active_drag_source: None,
            active_drag_offer: None,
            pending_drop: None,
            last_serial: 0,
            last_pointer_button_serial: 0,
            crystal_theme,
            crystal_glass,
            crystal_scroll,
            crystal_shell,
            tokens: Tokens::default(),
            compact: None,
            gpu,
            gpu_buffers: HashSet::new(),
            decorations,
            a11y,
            viewporter,
            fractional_scale_manager,
            output_scale: crate::geom::Scale::ONE,
            text_input,
            text_input_surface: None,
            text_input_sent: None,
            text_input_pending: TextInputPending::default(),
            input_method,
            input_method_grab: None,
            virtual_keyboard_manager,
            virtual_keyboard_ready: false,
            outputs: crate::outputs::Outputs::default(),
        };
        runtime.follow_outputs(&output_globals, xdg_output_manager)?;
        Ok(runtime)
    }

    /// Follows every display: the primary's output is already bound as
    /// `OUTPUT`, the others are bound here, each with its `zxdg_output_v1`.
    fn follow_outputs(
        &mut self,
        globals: &[(u32, u32)],
        manager: Option<(u32, u32)>,
    ) -> io::Result<()> {
        if globals.is_empty() {
            return Ok(());
        }
        if let Some((name, version)) = manager {
            let id = self.allocate_id();
            let args = Arguments::new()
                .uint(name)
                .string("zxdg_output_manager_v1")
                .uint(version.min(3))
                .new_id(id);
            self.connection.send(REGISTRY, 0, args)?;
            self.outputs.set_manager(id);
        }
        for (index, &(name, version)) in globals.iter().enumerate() {
            self.follow_output(name, version, index == 0)?;
        }
        Ok(())
    }

    /// Follows the `wl_output` global `name` (bound already as `OUTPUT`
    /// when `primary`).
    fn follow_output(&mut self, name: u32, version: u32, primary: bool) -> io::Result<()> {
        let output = if primary {
            OUTPUT
        } else {
            let id = self.allocate_id();
            let args = Arguments::new()
                .uint(name)
                .string("wl_output")
                .uint(version.min(4))
                .new_id(id);
            self.connection.send(REGISTRY, 0, args)?;
            id
        };
        let xdg = self.allocate_id();
        if !self
            .outputs
            .add(&mut self.connection, name, output, Some(xdg))?
        {
            self.free_ids.push(xdg);
        }
        Ok(())
    }

    /// Every display the compositor described, the primary first.
    pub fn outputs(&self) -> Vec<crate::outputs::OutputInfo> {
        self.outputs.list()
    }

    /// Whether the compositor granted `zwp_input_method_manager_v2` to this
    /// connection.
    pub fn has_input_method(&self) -> bool {
        self.input_method
    }

    /// Grabs the seat's keyboard through `zwp_input_method_v2`. Idempotent
    /// while a grab is already active.
    pub fn input_method_grab_keyboard(&mut self) -> io::Result<()> {
        if !self.input_method || self.input_method_grab.is_some() {
            return Ok(());
        }
        let grab = self.allocate_id();
        self.connection
            .send(INPUT_METHOD, 5, Arguments::new().new_id(grab))?;
        self.connection.register_fd_event(grab, 0, 1);
        self.input_method_grab = Some(grab);
        Ok(())
    }

    /// Releases the active `zwp_input_method_keyboard_grab_v2`, if any.
    pub fn input_method_release_keyboard(&mut self) -> io::Result<()> {
        if let Some(grab) = self.input_method_grab.take() {
            self.connection.send(grab, 0, Arguments::new())?;
        }
        Ok(())
    }

    /// Sends pending text changes on `zwp_input_method_v2` and commits them
    /// with `serial`.
    pub fn input_method_commit(
        &mut self,
        serial: u32,
        commit: Option<&str>,
        preedit: Option<(&str, i32, i32)>,
        delete: Option<(u32, u32)>,
    ) -> io::Result<()> {
        if !self.input_method {
            return Ok(());
        }
        if let Some((before, after)) = delete {
            self.connection
                .send(INPUT_METHOD, 2, Arguments::new().uint(before).uint(after))?;
        }
        if let Some(text) = commit {
            self.connection
                .send(INPUT_METHOD, 0, Arguments::new().string(text))?;
        }
        if let Some((text, begin, end)) = preedit {
            self.connection.send(
                INPUT_METHOD,
                1,
                Arguments::new().string(text).int(begin).int(end),
            )?;
        }
        self.connection
            .send(INPUT_METHOD, 3, Arguments::new().uint(serial))
    }

    /// Uploads the XKB keymap to `zwp_virtual_keyboard_v1` so forwarded keys
    /// match the grabbed keyboard's layout.
    pub fn virtual_keyboard_keymap(&mut self, text: &str) -> io::Result<()> {
        if !self.virtual_keyboard_manager {
            return Ok(());
        }
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        let file = crystal_sys::shm::sealed_memfd("crystal-ime-keymap", &bytes)?;
        self.connection.send_fd(
            VIRTUAL_KEYBOARD,
            0,
            Arguments::new()
                .uint(KEYMAP_FORMAT_XKB_V1)
                .uint(bytes.len() as u32),
            file.as_fd(),
        )?;
        self.virtual_keyboard_ready = true;
        Ok(())
    }

    /// Forwards a key event to the active client through
    /// `zwp_virtual_keyboard_v1`.
    pub fn virtual_keyboard_key(&mut self, key: u32, pressed: bool) -> io::Result<()> {
        if !self.virtual_keyboard_ready {
            return Ok(());
        }
        self.connection.send(
            VIRTUAL_KEYBOARD,
            1,
            Arguments::new().uint(0).uint(key).uint(u32::from(pressed)),
        )
    }

    /// The surface the text input entered, where composed text goes.
    pub fn text_input_surface(&self) -> Option<SurfaceId> {
        self.text_input_surface
    }

    /// Tells the input method about the focused text field, or that there
    /// is none. Sends only what changed; a field on a surface the text
    /// input has not entered counts as none.
    pub fn sync_text_input(&mut self, wanted: Option<TextInputState>) -> io::Result<()> {
        let wanted =
            wanted.filter(|w| self.text_input && self.text_input_surface == Some(w.surface));
        if wanted == self.text_input_sent {
            return Ok(());
        }
        match &wanted {
            Some(state) => {
                let sent = self.text_input_sent.as_ref();
                if sent.is_none() {
                    // `enable` resets the state: everything follows it.
                    self.connection.send(TEXT_INPUT, 1, Arguments::new())?;
                }
                if let Some((text, cursor, anchor)) = &state.surrounding
                    && sent.is_none_or(|s| s.surrounding != state.surrounding)
                {
                    self.connection.send(
                        TEXT_INPUT,
                        3,
                        Arguments::new()
                            .string(text)
                            .int(*cursor as i32)
                            .int(*anchor as i32),
                    )?;
                }
                if sent.is_none_or(|s| (s.hint, s.purpose) != (state.hint, state.purpose)) {
                    self.connection.send(
                        TEXT_INPUT,
                        5,
                        Arguments::new().uint(state.hint).uint(state.purpose),
                    )?;
                }
                if let Some((x, y, width, height)) = state.cursor
                    && sent.is_none_or(|s| s.cursor != state.cursor)
                {
                    self.connection.send(
                        TEXT_INPUT,
                        6,
                        Arguments::new().int(x).int(y).int(width).int(height),
                    )?;
                }
            }
            None => self.connection.send(TEXT_INPUT, 2, Arguments::new())?,
        }
        self.connection.send(TEXT_INPUT, 7, Arguments::new())?;
        self.text_input_sent = wanted;
        Ok(())
    }

    /// Answers `snapshot_request` `serial` with `bytes` (an encoded
    /// snapshot) in a sealed memfd, which is closed once sent.
    pub fn a11y_snapshot(&mut self, serial: u32, bytes: &[u8]) -> io::Result<()> {
        if !self.a11y {
            return Ok(());
        }
        let size = u32::try_from(bytes.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "snapshot too large"))?;
        let file = crystal_sys::shm::sealed_memfd("crystal-a11y-snapshot", bytes)?;
        self.connection.send_fd(
            CRYSTAL_A11Y,
            protocol::A11Y_REQ_SNAPSHOT,
            Arguments::new().uint(serial).uint(size),
            file.as_fd(),
        )
    }

    /// Tells the compositor a subscribed surface's tree changed.
    pub fn a11y_changed(&mut self, id: SurfaceId) -> io::Result<()> {
        let Some(wl_surface) = self.surfaces.get(&id).map(|s| s.wl_surface) else {
            return Ok(());
        };
        if !self.a11y {
            return Ok(());
        }
        self.connection.send(
            CRYSTAL_A11Y,
            protocol::A11Y_REQ_CHANGED,
            Arguments::new().object(wl_surface),
        )
    }

    /// Declares a surface private as a whole (`set_private`): the agent never
    /// sees the window. Sent once, before the surface's first commit.
    pub fn a11y_set_private(&mut self, id: SurfaceId) -> io::Result<()> {
        let Some(wl_surface) = self.surfaces.get(&id).map(|s| s.wl_surface) else {
            return Ok(());
        };
        if !self.a11y {
            return Ok(());
        }
        self.connection.send(
            CRYSTAL_A11Y,
            protocol::A11Y_REQ_SET_PRIVATE,
            Arguments::new().object(wl_surface),
        )
    }

    /// Answers `perform` `serial` with a `performed` code.
    pub fn a11y_performed(&mut self, serial: u32, result: u32) -> io::Result<()> {
        if !self.a11y {
            return Ok(());
        }
        self.connection.send(
            CRYSTAL_A11Y,
            protocol::A11Y_REQ_PERFORMED,
            Arguments::new().uint(serial).uint(result),
        )
    }

    /// The compositor's GPU, when it takes GPU buffers. Apps that render
    /// with Vulkan open `crystal_sys::gpu::Device::open(Some(device))` on
    /// it, so their buffers need no copy (see [`crate::gpu::GpuSurface`]).
    pub fn gpu_target(&self) -> Option<&GpuTarget> {
        self.gpu.as_ref()
    }

    /// Shares a single-plane dma-buf as a `wl_buffer`. Its releases come
    /// back as [`RuntimeEvent::BufferReleased`].
    pub fn create_gpu_buffer(&mut self, dmabuf: &crystal_sys::gpu::Dmabuf) -> io::Result<u32> {
        if self.gpu.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "the compositor takes no GPU buffers",
            ));
        }
        let [plane] = dmabuf.planes.as_slice() else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "multi-plane dma-buf",
            ));
        };
        let params = self.allocate_id();
        let buffer = self.allocate_id();
        self.connection
            .send(LINUX_DMABUF, 1, Arguments::new().new_id(params))?;
        self.connection.send_fd(
            params,
            1,
            Arguments::new()
                .uint(0)
                .uint(plane.offset)
                .uint(plane.stride)
                .uint((dmabuf.modifier >> 32) as u32)
                .uint(dmabuf.modifier as u32),
            plane.fd.as_fd(),
        )?;
        self.connection.send(
            params,
            3,
            Arguments::new()
                .new_id(buffer)
                .int(dmabuf.width as i32)
                .int(dmabuf.height as i32)
                .uint(dmabuf.format.fourcc())
                .uint(0),
        )?;
        self.connection.send(params, 0, Arguments::new())?;
        self.gpu_buffers.insert(buffer);
        Ok(buffer)
    }

    pub fn destroy_gpu_buffer(&mut self, buffer: u32) -> io::Result<()> {
        if self.gpu_buffers.remove(&buffer) {
            self.connection.send(buffer, 0, Arguments::new())?;
        }
        Ok(())
    }

    /// Shows a GPU buffer on `id` with `damage`, asking for a frame
    /// callback like the SHM commits do.
    pub fn commit_gpu_buffer(
        &mut self,
        id: SurfaceId,
        buffer: u32,
        damage: &[Rect],
    ) -> io::Result<()> {
        let wl_surface = self
            .surfaces
            .get(&id)
            .map(|surface| surface.wl_surface)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown surface"))?;
        self.commit_slot(id, wl_surface, buffer, damage)
    }

    /// Whether the compositor granted `crystal_theme_v1` compact layout (`None` before first event).
    pub fn compact(&self) -> Option<bool> {
        self.compact
    }

    /// Whether the compositor granted `crystal_shell_v1` (trusted shell).
    pub fn has_shell(&self) -> bool {
        self.crystal_shell
    }

    /// Sends a raw `crystal_shell_v1` request.
    pub fn shell_request(&mut self, opcode: u16, args: &[WireArg]) -> io::Result<()> {
        if !self.crystal_shell {
            return Ok(());
        }
        let mut arguments = Arguments::new();
        for arg in args {
            arguments = match arg {
                WireArg::Uint(value) => arguments.uint(*value),
                WireArg::Int(value) => arguments.int(*value),
                WireArg::Surface(id) => match self.surfaces.get(id) {
                    Some(surface) => arguments.object(surface.wl_surface),
                    None => return Ok(()),
                },
                WireArg::Str(value) => arguments.string(value),
            };
        }
        self.connection.send(CRYSTAL_SHELL, opcode, arguments)
    }

    /// Moves a shell surface to output position `(x, y)`.
    pub fn set_shell_position(&mut self, id: SurfaceId, x: i32, y: i32) -> io::Result<()> {
        self.shell_request(
            SHELL_REQ_SET_POSITION,
            &[WireArg::Surface(id), WireArg::Int(x), WireArg::Int(y)],
        )
    }

    /// Records a new buffer size for a surface the client sizes itself.
    pub fn resize_surface(&mut self, id: SurfaceId, width: u32, height: u32) {
        if let Some(surface) = self.surfaces.get_mut(&id) {
            surface.size = (width, height);
            surface.pending_size = (width, height);
        }
    }

    /// Records the logical size of a surface so `wp_viewport.set_destination`
    /// maps its HiDPI physical buffer cleanly onto logical desktop coordinates.
    pub fn set_surface_logical_size(&mut self, id: SurfaceId, width: u32, height: u32) {
        if let Some(surface) = self.surfaces.get_mut(&id) {
            surface.logical_size = (width.max(1), height.max(1));
        }
    }

    /// Most recent scale reported by `wp_fractional_scale_v1` or `wl_output`.
    pub fn output_scale(&self) -> crate::geom::Scale {
        self.output_scale
    }

    /// Applies `wp_viewport.set_destination` (for fractional/HiDPI scaling) or
    /// `wl_surface.set_buffer_scale` (integer fallback) before committing a
    /// buffer of size `(buf_w, buf_h)`.
    fn apply_surface_scale(&mut self, id: SurfaceId, buf_w: u32, buf_h: u32) -> io::Result<()> {
        let Some(surf) = self.surfaces.get_mut(&id) else {
            return Ok(());
        };
        let (lw, lh) = surf.logical_size;
        if let Some(vp_id) = surf.viewport {
            if (buf_w, buf_h) != (lw, lh) && lw > 0 && lh > 0 {
                let target = (lw as i32, lh as i32);
                if surf.viewport_dest_sent != Some(target) {
                    self.connection
                        .send(vp_id, 2, Arguments::new().int(target.0).int(target.1))?;
                    surf.viewport_dest_sent = Some(target);
                }
            } else if surf.viewport_dest_sent.is_some() {
                self.connection
                    .send(vp_id, 2, Arguments::new().int(-1).int(-1))?;
                surf.viewport_dest_sent = None;
            }
        } else if let Some(int_scale) = surf.scale.integer() {
            let int_scale = int_scale.max(1);
            if surf.buffer_scale_sent != int_scale {
                self.connection
                    .send(surf.wl_surface, 8, Arguments::new().int(int_scale as i32))?;
                surf.buffer_scale_sent = int_scale;
            }
        }
        Ok(())
    }

    /// Commits `pixels` to a surface through a one-shot pool that is freed
    /// as soon as the compositor releases it, so nothing stays resident
    /// (the wallpaper, drawn once per change).
    pub fn commit_buffer(
        &mut self,
        id: SurfaceId,
        width: u32,
        height: u32,
        argb: bool,
        pixels: &[u32],
    ) -> io::Result<()> {
        if width == 0 || height == 0 || pixels.len() != width as usize * height as usize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid surface buffer dimensions",
            ));
        }
        let Some(wl_surface) = self.surfaces.get(&id).map(|s| s.wl_surface) else {
            return Ok(());
        };
        let pool_id = self.allocate_id();
        let buffer_id = self.allocate_id();
        let file = crystal_sys::shm::pixel_memfd("crystal-ui-buffer", pixels)?;
        self.connection.send_fd(
            SHM,
            0,
            Arguments::new()
                .new_id(pool_id)
                .int((pixels.len() * 4) as i32),
            file.as_fd(),
        )?;
        self.connection.send(
            pool_id,
            0,
            Arguments::new()
                .new_id(buffer_id)
                .int(0)
                .int(width as i32)
                .int(height as i32)
                .int((width * 4) as i32)
                .uint(u32::from(!argb)),
        )?;
        self.connection.send(pool_id, 1, Arguments::new())?;
        self.ephemeral_buffers.insert(buffer_id);
        self.connection.send(
            wl_surface,
            1,
            Arguments::new().object(buffer_id).int(0).int(0),
        )?;
        self.connection.send(
            wl_surface,
            9,
            Arguments::new()
                .int(0)
                .int(0)
                .int(width as i32)
                .int(height as i32),
        )?;
        self.apply_surface_scale(id, width, height)?;
        self.connection.send(wl_surface, 6, Arguments::new())
    }

    pub fn tokens(&self) -> Tokens {
        self.tokens
    }

    pub fn create_surface(&mut self, id: SurfaceId, spec: &SurfaceSpec) -> io::Result<()> {
        if self.surfaces.contains_key(&id) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "surface id already exists",
            ));
        }
        let wl_surface = self.allocate_id();
        self.connection
            .send(COMPOSITOR, 0, Arguments::new().new_id(wl_surface))?;

        let viewport = if self.viewporter {
            let vp_id = self.allocate_id();
            self.connection.send(
                VIEWPORTER,
                1,
                Arguments::new().new_id(vp_id).object(wl_surface),
            )?;
            Some(vp_id)
        } else {
            None
        };
        let fractional_scale = if self.fractional_scale_manager {
            let fs_id = self.allocate_id();
            self.connection.send(
                FRACTIONAL_SCALE_MANAGER,
                1,
                Arguments::new().new_id(fs_id).object(wl_surface),
            )?;
            self.fractional_scale_to_id.insert(fs_id, id);
            Some(fs_id)
        } else {
            None
        };

        let mut decoration = None;
        let (xdg_surface, xdg_toplevel, xdg_popup, input_popup, configured) = match &spec.role {
            SurfaceRoleSpec::Toplevel { title, app_id } => {
                let xdg_surface = self.allocate_id();
                let toplevel = self.allocate_id();
                self.connection.send(
                    WM_BASE,
                    2,
                    Arguments::new().new_id(xdg_surface).object(wl_surface),
                )?;
                self.connection
                    .send(xdg_surface, 1, Arguments::new().new_id(toplevel))?;
                self.connection
                    .send(toplevel, 2, Arguments::new().string(title))?;
                self.connection
                    .send(toplevel, 3, Arguments::new().string(app_id))?;
                if let Some((min_w, min_h)) = spec.min_size {
                    self.connection.send(
                        toplevel,
                        8,
                        Arguments::new().int(min_w as i32).int(min_h as i32),
                    )?;
                }
                // Crystal draws the title bar: ask for server-side frames.
                if self.decorations {
                    let object = self.allocate_id();
                    self.connection.send(
                        DECORATION_MANAGER,
                        1,
                        Arguments::new().new_id(object).object(toplevel),
                    )?;
                    self.connection.send(object, 1, Arguments::new().uint(2))?;
                    decoration = Some(object);
                }
                self.connection.send(wl_surface, 6, Arguments::new())?;
                self.xdg_surface_to_id.insert(xdg_surface, id);
                self.toplevel_to_id.insert(toplevel, id);
                (Some(xdg_surface), Some(toplevel), None, None, false)
            }
            SurfaceRoleSpec::Popup {
                parent,
                anchor_x,
                anchor_y,
                anchor_w,
                anchor_h,
                width,
                height,
            } => {
                let parent_xdg = self
                    .surfaces
                    .get(parent)
                    .and_then(|s| s.xdg_surface)
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::NotFound, "popup parent missing xdg_surface")
                    })?;
                let positioner = self.allocate_id();
                let xdg_surface = self.allocate_id();
                let popup = self.allocate_id();
                self.connection
                    .send(WM_BASE, 1, Arguments::new().new_id(positioner))?;
                self.connection.send(
                    positioner,
                    1,
                    Arguments::new().int(*width as i32).int(*height as i32),
                )?;
                self.connection.send(
                    positioner,
                    2,
                    Arguments::new()
                        .int(*anchor_x)
                        .int(*anchor_y)
                        .int((*anchor_w).max(1))
                        .int((*anchor_h).max(1) as i32),
                )?;
                self.connection
                    .send(positioner, 3, Arguments::new().uint(8))?;
                self.connection
                    .send(positioner, 4, Arguments::new().uint(8))?;
                self.connection.send(
                    WM_BASE,
                    2,
                    Arguments::new().new_id(xdg_surface).object(wl_surface),
                )?;
                self.connection.send(
                    xdg_surface,
                    2,
                    Arguments::new()
                        .new_id(popup)
                        .object(parent_xdg)
                        .object(positioner),
                )?;
                self.connection.send(positioner, 0, Arguments::new())?;
                self.connection.send(wl_surface, 6, Arguments::new())?;
                self.xdg_surface_to_id.insert(xdg_surface, id);
                self.popup_to_id.insert(popup, id);
                (Some(xdg_surface), None, Some(popup), None, false)
            }
            SurfaceRoleSpec::Raw => {
                self.connection.send(wl_surface, 6, Arguments::new())?;
                (None, None, None, None, true)
            }
            SurfaceRoleSpec::Shell {
                role,
                position,
                title,
            } => {
                if self.crystal_shell {
                    self.connection.send(
                        CRYSTAL_SHELL,
                        SHELL_REQ_SET_ROLE,
                        Arguments::new().object(wl_surface).uint(*role),
                    )?;
                    if !title.is_empty() {
                        self.connection.send(
                            CRYSTAL_SHELL,
                            SHELL_REQ_SET_TITLE,
                            Arguments::new().object(wl_surface).string(title),
                        )?;
                    }
                    self.connection.send(
                        CRYSTAL_SHELL,
                        SHELL_REQ_SET_POSITION,
                        Arguments::new()
                            .object(wl_surface)
                            .int(position.0)
                            .int(position.1),
                    )?;
                }
                (None, None, None, None, true)
            }
            SurfaceRoleSpec::InputPopup => {
                if !self.input_method {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "the compositor offers no zwp_input_method_manager_v2",
                    ));
                }
                let popup = self.allocate_id();
                self.connection.send(
                    INPUT_METHOD,
                    4,
                    Arguments::new().new_id(popup).object(wl_surface),
                )?;
                self.input_popup_to_id.insert(popup, id);
                (None, None, None, Some(popup), true)
            }
        };

        self.wl_surface_to_id.insert(wl_surface, id);
        self.surfaces.insert(
            id,
            RuntimeSurface {
                wl_surface,
                xdg_surface,
                xdg_toplevel,
                xdg_popup,
                input_popup,
                pending_size: spec.initial_size,
                size: spec.initial_size,
                logical_size: spec.initial_size,
                scale: self.output_scale,
                viewport,
                fractional_scale,
                viewport_dest_sent: None,
                buffer_scale_sent: 1,
                configured,
                decoration,
                slots: [None, None],
                last_presented_slot: 0,
            },
        );
        Ok(())
    }

    pub fn destroy_surface(&mut self, id: SurfaceId) -> io::Result<()> {
        let Some(mut surf) = self.surfaces.remove(&id) else {
            return Ok(());
        };
        if self.pointer_focus == Some(id) {
            self.pointer_focus = None;
        }
        if self.keyboard_focus == Some(id) {
            self.keyboard_focus = None;
        }
        for slot in surf.slots.iter_mut().flatten() {
            self.buffer_to_slot.remove(&slot.buffer_id);
            let _ = self.connection.send(slot.buffer_id, 0, Arguments::new());
            let _ = self.connection.send(slot.pool_id, 1, Arguments::new());
        }
        if let Some(viewport) = surf.viewport {
            let _ = self.connection.send(viewport, 0, Arguments::new());
        }
        if let Some(fs) = surf.fractional_scale {
            self.fractional_scale_to_id.remove(&fs);
            let _ = self.connection.send(fs, 0, Arguments::new());
        }
        // The decoration object goes before its toplevel.
        if let Some(decoration) = surf.decoration {
            let _ = self.connection.send(decoration, 0, Arguments::new());
        }
        if let Some(toplevel) = surf.xdg_toplevel {
            self.toplevel_to_id.remove(&toplevel);
            let _ = self.connection.send(toplevel, 0, Arguments::new());
        }
        if let Some(popup) = surf.xdg_popup {
            self.popup_to_id.remove(&popup);
            let _ = self.connection.send(popup, 0, Arguments::new());
        }
        if let Some(popup) = surf.input_popup {
            self.input_popup_to_id.remove(&popup);
            let _ = self.connection.send(popup, 0, Arguments::new());
        }
        if let Some(xdg) = surf.xdg_surface {
            self.xdg_surface_to_id.remove(&xdg);
            let _ = self.connection.send(xdg, 0, Arguments::new());
        }
        self.wl_surface_to_id.remove(&surf.wl_surface);
        self.callbacks.retain(|_, sid| *sid != id);
        self.connection.send(surf.wl_surface, 0, Arguments::new())
    }

    pub(crate) fn set_title(&mut self, id: SurfaceId, title: &str) -> io::Result<()> {
        if let Some(toplevel) = self
            .surfaces
            .get(&id)
            .and_then(|surface| surface.xdg_toplevel)
        {
            self.connection
                .send(toplevel, 2, Arguments::new().string(title))?;
        }
        Ok(())
    }

    /// `xdg_toplevel.set_fullscreen` (on the compositor's choice of
    /// output) or `unset_fullscreen`.
    pub(crate) fn set_fullscreen(&mut self, id: SurfaceId, fullscreen: bool) -> io::Result<()> {
        if let Some(toplevel) = self
            .surfaces
            .get(&id)
            .and_then(|surface| surface.xdg_toplevel)
        {
            if fullscreen {
                self.connection
                    .send(toplevel, 11, Arguments::new().object(0))?;
            } else {
                self.connection.send(toplevel, 12, Arguments::new())?;
            }
        }
        Ok(())
    }

    pub fn commit_surface_only(&mut self, id: SurfaceId) -> io::Result<()> {
        let Some(wl_surface) = self.surfaces.get(&id).map(|s| s.wl_surface) else {
            return Ok(());
        };
        self.connection.send(wl_surface, 6, Arguments::new())
    }

    pub fn set_glass_regions(&mut self, id: SurfaceId, regions: &[GlassRegion]) -> io::Result<()> {
        if !self.crystal_glass {
            return Ok(());
        }
        let Some(wl_surface) = self.surfaces.get(&id).map(|s| s.wl_surface) else {
            return Ok(());
        };
        let clipped = if regions.len() > crystal_renderer::MAX_GLASS_REGIONS {
            &regions[..crystal_renderer::MAX_GLASS_REGIONS]
        } else {
            regions
        };
        let encoded = GlassRegion::encode_slice(clipped);
        self.connection.send(
            CRYSTAL_GLASS,
            protocol::GLASS_REQ_SET_REGIONS,
            Arguments::new().object(wl_surface).array(&encoded),
        )
    }

    fn ensure_slot(
        &mut self,
        id: SurfaceId,
        slot_idx: usize,
        width: u32,
        height: u32,
        argb: bool,
    ) -> io::Result<&mut ShmSlot> {
        let surface = self.surface_mut(id)?;
        let needs_alloc = surface.slots[slot_idx]
            .as_ref()
            .is_none_or(|s| s.width != width || s.height != height || s.argb != argb);
        if needs_alloc {
            if let Some(old) = surface.slots[slot_idx].take() {
                self.buffer_to_slot.remove(&old.buffer_id);
                let _ = self.connection.send(old.buffer_id, 0, Arguments::new());
                let _ = self.connection.send(old.pool_id, 1, Arguments::new());
            }
            let pool_id = self.allocate_id();
            let new_buf_id = self.allocate_id();
            let pixels = width as usize * height as usize;
            let byte_len = (pixels + pixels / PACKED_SHARE) * 4;
            let file = crystal_sys::shm::memfd("crystal-ui-slot")?;
            file.set_len(byte_len as u64)?;
            let mapping = crystal_sys::shm::Mapping::new(file.as_fd(), byte_len, 0)?;
            self.connection.send_fd(
                SHM,
                0,
                Arguments::new().new_id(pool_id).int(byte_len as i32),
                file.as_fd(),
            )?;
            self.connection.send(
                pool_id,
                0,
                Arguments::new()
                    .new_id(new_buf_id)
                    .int(0)
                    .int(width as i32)
                    .int(height as i32)
                    .int((width * 4) as i32)
                    .uint(u32::from(!argb)),
            )?;
            let mut pending_sync = DamageList::new();
            pending_sync.push(Rect {
                x: 0,
                y: 0,
                width,
                height,
            });
            let slot = ShmSlot {
                pool_id,
                buffer_id: new_buf_id,
                _file: file,
                mapping,
                width,
                height,
                argb,
                busy: false,
                pending_sync,
                zeroed: true,
            };
            self.buffer_to_slot.insert(new_buf_id, (id, slot_idx));
            return Ok(self.surface_mut(id)?.slots[slot_idx].insert(slot));
        }
        Ok(self.surface_mut(id)?.slots[slot_idx]
            .as_mut()
            .expect("a slot that needs no allocation exists"))
    }

    fn surface_mut(&mut self, id: SurfaceId) -> io::Result<&mut RuntimeSurface> {
        self.surfaces
            .get_mut(&id)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "unknown surface id"))
    }

    /// Paint into a released client-owned buffer. A second slot is only
    /// allocated when the compositor still holds the first.
    pub(crate) fn paint_shm<T>(
        &mut self,
        id: SurfaceId,
        dimensions: (u32, u32),
        argb: bool,
        paint: impl FnOnce(&mut [u32], DamageList, bool) -> T,
    ) -> io::Result<Option<(usize, T)>> {
        let (width, height) = dimensions;
        let slots = &self.surface_mut(id)?.slots;
        let idle = slots
            .iter()
            .position(|slot| {
                slot.as_ref().is_some_and(|s| {
                    !s.busy && (s.width, s.height, s.argb) == (width, height, argb)
                })
            })
            .or_else(|| {
                slots
                    .iter()
                    .position(|slot| slot.as_ref().is_none_or(|s| !s.busy))
            });
        let Some(index) = idle else { return Ok(None) };
        let slot = self.ensure_slot(id, index, width, height, argb)?;
        let stale = std::mem::take(&mut slot.pending_sync);
        let zeroed = std::mem::replace(&mut slot.zeroed, false);
        let pixels = &mut slot.mapping.pixels_mut()[..width as usize * height as usize];
        Ok(Some((index, paint(pixels, stale, zeroed))))
    }

    pub(crate) fn present_shm(
        &mut self,
        id: SurfaceId,
        index: usize,
        damage: &[Rect],
        mut scrolled: Option<ScrolledPixels>,
    ) -> io::Result<()> {
        let (wl_surface, buffer, buf_w, buf_h) = {
            let surface = self.surface_mut(id)?;
            let wl_surface = surface.wl_surface;
            let slot = surface.slots[index]
                .as_mut()
                .expect("present_shm follows a successful paint_shm");
            slot.busy = true;
            surface.last_presented_slot = index;
            let buffer = slot.buffer_id;
            let (buf_w, buf_h) = (slot.width, slot.height);
            if let Some(scrolled) = &mut scrolled {
                slot.pack(scrolled);
            }
            if let Some(other) = &mut surface.slots[1 - index] {
                other.pending_sync.extend(damage.iter().copied());
            }
            (wl_surface, buffer, buf_w, buf_h)
        };
        self.apply_surface_scale(id, buf_w, buf_h)?;
        if let Some(scrolled) = scrolled.filter(|_| self.crystal_scroll) {
            self.connection.send(
                CRYSTAL_SCROLL,
                protocol::SCROLL_REQ_SCROLLED,
                Arguments::new()
                    .object(wl_surface)
                    .array(&scrolled.encode()),
            )?;
        }
        self.commit_slot(id, wl_surface, buffer, damage)
    }

    fn commit_slot(
        &mut self,
        id: SurfaceId,
        wl_surface: u32,
        buffer_id: u32,
        damage: &[Rect],
    ) -> io::Result<()> {
        let callback_id = self.allocate_id();
        self.connection.send(
            wl_surface,
            1,
            Arguments::new().object(buffer_id).int(0).int(0),
        )?;
        for rect in damage {
            self.connection.send(
                wl_surface,
                9,
                Arguments::new()
                    .int(rect.x)
                    .int(rect.y)
                    .int(rect.width as i32)
                    .int(rect.height as i32),
            )?;
        }
        self.connection
            .send(wl_surface, 3, Arguments::new().new_id(callback_id))?;
        self.connection.send(wl_surface, 6, Arguments::new())?;
        self.callbacks.insert(callback_id, id);
        Ok(())
    }

    pub fn poll_event(&mut self) -> io::Result<Option<RuntimeEvent>> {
        while let Some(message) = self.pending_messages.pop_front() {
            if let Some(event) = self.handle(message)? {
                return Ok(Some(event));
            }
        }
        while let Some(message) = self.connection.try_receive()? {
            if let Some(event) = self.handle(message)? {
                return Ok(Some(event));
            }
        }
        Ok(None)
    }

    /// Blocks in `crystal_sys::poll::wait` until the Wayland socket is readable,
    /// a pending paste has data, one of `extra` is ready, or `timeout` elapses.
    /// Clipboard and drag data that did not fit the paster's pipe is
    /// written here as it drains, and ends at its deadline.
    pub fn wait(
        &mut self,
        extra: &[crate::Source<'_>],
        timeout: Option<Duration>,
    ) -> io::Result<WaitResult> {
        self.wait_for(extra, timeout, true)
    }

    /// [`WaylandRuntime::wait`], leaving Wayland events unread until the
    /// next wait if not `events`: only a lost compositor then wakes it.
    pub(crate) fn wait_for(
        &mut self,
        extra: &[crate::Source<'_>],
        timeout: Option<Duration>,
        events: bool,
    ) -> io::Result<WaitResult> {
        use crystal_sys::poll::PollFd;
        if !self.pending_messages.is_empty() || self.connection.has_buffered_message() {
            return Ok(WaitResult {
                wayland_ready: true,
                timed_out: false,
                extra_ready_mask: 0,
            });
        }
        let extra = if extra.len() > MAX_EXTRA_SOURCES {
            eprintln!(
                "crystal-ui: {} poll sources, only {MAX_EXTRA_SOURCES} are watched",
                extra.len()
            );
            &extra[..MAX_EXTRA_SOURCES]
        } else {
            extra
        };
        // On the stack: an app waits here once per event, and its poll set
        // is bounded by MAX_FDS (the unused slots are never polled).
        let wayland = self.connection.as_fd();
        let mut slots: [PollFd<'_>; crystal_sys::poll::MAX_FDS] =
            std::array::from_fn(|_| PollFd::readable(wayland));
        if !events {
            slots[0] = PollFd::hung_up(wayland);
        }
        let mut len = 1;
        fn push<'a>(slots: &mut [PollFd<'a>], len: &mut usize, fd: PollFd<'a>) -> usize {
            slots[*len] = fd;
            *len += 1;
            *len - 1
        }
        let paste_idx = self
            .pending_paste
            .as_ref()
            .map(|paste| push(&mut slots, &mut len, PollFd::readable(paste.reader.as_fd())));
        let drop_idx = self.pending_drop.as_ref().map(|drop_read| {
            push(
                &mut slots,
                &mut len,
                PollFd::readable(drop_read.reader.as_fd()),
            )
        });
        let extra_start = len;
        for source in extra {
            push(
                &mut slots,
                &mut len,
                if source.writable {
                    PollFd::readable_or_writable(source.fd)
                } else {
                    PollFd::readable(source.fd)
                },
            );
        }
        let sends_start = len;
        for fd in self.sends.fds() {
            push(&mut slots, &mut len, PollFd::writable(fd));
        }
        let fds = &mut slots[..len];
        let send_deadline = self.sends.deadline();
        let timeout = match send_deadline {
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                Some(timeout.map_or(left, |timeout| timeout.min(left)))
            }
            None => timeout,
        };
        let ready = crystal_sys::poll::wait(fds, timeout)?;
        let mut sends_ready = [false; crate::data_send::MAX_SENDS];
        for (ready, pfd) in sends_ready.iter_mut().zip(&fds[sends_start..]) {
            *ready = pfd.is_ready();
        }
        let wayland_ready = fds[0].is_ready()
            || paste_idx.is_some_and(|idx| fds[idx].is_ready())
            || drop_idx.is_some_and(|idx| fds[idx].is_ready());
        let mut mask = 0u32;
        for (i, pfd) in fds[extra_start..sends_start].iter().enumerate() {
            if pfd.is_ready() {
                mask |= 1u32 << i;
            }
        }
        if send_deadline.is_some() {
            self.sends.advance(&sends_ready, Instant::now());
        }
        Ok(WaitResult {
            wayland_ready,
            timed_out: ready == 0,
            extra_ready_mask: mask,
        })
    }

    pub fn set_clipboard_text(&mut self, text: &str) -> io::Result<bool> {
        self.set_clipboard_data(
            &["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"],
            text.as_bytes().to_vec(),
        )
    }

    /// Offers `bytes` as the clipboard selection under each of `mime_types`
    /// (an image as `image/png`, for example).
    pub fn set_clipboard_data(&mut self, mime_types: &[&str], bytes: Vec<u8>) -> io::Result<bool> {
        if !self.data_device {
            return Ok(false);
        }
        let source = self.allocate_id();
        self.connection
            .send(DATA_DEVICE_MANAGER, 0, Arguments::new().new_id(source))?;
        self.connection.register_fd_event(source, 1, 1);
        for mime in mime_types {
            self.connection
                .send(source, 0, Arguments::new().string(mime))?;
        }
        self.connection.send(
            DATA_DEVICE,
            1,
            Arguments::new().object(source).uint(self.last_serial),
        )?;
        self.data_sources.insert(source, bytes.into());
        Ok(true)
    }

    pub(crate) fn cancel_clipboard(&mut self) {
        self.pending_paste = None;
    }

    pub fn request_clipboard_text(&mut self) -> io::Result<bool> {
        self.cancel_clipboard();
        let Some(offer) = self.selection_offer else {
            return Ok(false);
        };
        let Some(info) = self.data_offers.get(&offer) else {
            return Ok(false);
        };
        let mime_types = &info.mime_types;
        let mime_type = [
            "text/plain;charset=utf-8",
            "UTF8_STRING",
            "text/plain",
            "TEXT",
        ]
        .into_iter()
        .find(|candidate| mime_types.iter().any(|mime| mime == candidate));
        let Some(mime_type) = mime_type else {
            return Ok(false);
        };
        let (reader, writer) = pipe()?;
        self.connection
            .send_fd(offer, 1, Arguments::new().string(mime_type), writer.as_fd())?;
        drop(writer);
        self.pending_paste = Some(PendingPaste {
            reader,
            bytes: Vec::new(),
        });
        Ok(true)
    }

    /// Drains the paste pipe opened by [`Self::request_clipboard_text`].
    /// Answers `None` while the pipe has no more data yet (wait for its fd)
    /// or when no paste is in flight.
    ///
    /// # Errors
    ///
    /// Fails, abandoning the paste, when the text exceeds 4 MiB, is not
    /// UTF-8, or the pipe fails.
    pub fn take_clipboard_text(&mut self) -> io::Result<Option<String>> {
        let Some(mut pending) = self.pending_paste.take() else {
            return Ok(None);
        };
        let mut buffer = [0u8; 4096];
        loop {
            match std::io::Read::read(&mut pending.reader, &mut buffer) {
                Ok(0) => {
                    return String::from_utf8(pending.bytes).map(Some).map_err(|error| {
                        io::Error::new(io::ErrorKind::InvalidData, error.utf8_error())
                    });
                }
                Ok(count) => {
                    if pending.bytes.len() + count > MAX_TRANSFER_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "clipboard exceeds 4 MiB",
                        ));
                    }
                    pending.bytes.extend_from_slice(&buffer[..count]);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.pending_paste = Some(pending);
                    return Ok(None);
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Starts a Wayland `wl_data_device` drag-and-drop operation from `surface`.
    pub fn start_drag(
        &mut self,
        surface: SurfaceId,
        payloads: Vec<(String, Vec<u8>)>,
        actions: u32,
        icon: Option<(u32, u32, &[u32])>,
    ) -> io::Result<bool> {
        if !self.data_device || payloads.is_empty() || self.active_drag_source.is_some() {
            return Ok(false);
        }
        let Some(origin) = self.surfaces.get(&surface).map(|s| s.wl_surface) else {
            return Ok(false);
        };
        let serial = self.last_pointer_button_serial;
        if serial == 0 {
            return Ok(false);
        }
        let source = self.allocate_id();
        self.connection
            .send(DATA_DEVICE_MANAGER, 0, Arguments::new().new_id(source))?;
        self.connection.register_fd_event(source, 1, 1);
        for (mime, _) in &payloads {
            self.connection
                .send(source, 0, Arguments::new().string(mime))?;
        }
        self.connection
            .send(source, 2, Arguments::new().uint(actions.max(1)))?;

        let icon = if let Some((width, height, pixels)) = icon
            && width > 0
            && height > 0
            && pixels.len() == width as usize * height as usize
        {
            let wl_icon = self.allocate_id();
            self.connection
                .send(COMPOSITOR, 0, Arguments::new().new_id(wl_icon))?;
            let size = width as usize * height as usize * 4;
            let file = crystal_sys::shm::pixel_memfd("crystal-dnd-icon", pixels)?;
            let pool_id = self.allocate_id();
            let buffer_id = self.allocate_id();
            self.connection.send_fd(
                SHM,
                0,
                Arguments::new().new_id(pool_id).int(size as i32),
                file.as_fd(),
            )?;
            self.connection.send(
                pool_id,
                0,
                Arguments::new()
                    .new_id(buffer_id)
                    .int(0)
                    .int(width as i32)
                    .int(height as i32)
                    .int((width * 4) as i32)
                    .uint(0),
            )?;
            self.connection.send(pool_id, 1, Arguments::new())?;
            self.ephemeral_buffers.insert(buffer_id);
            Some((wl_icon, buffer_id, width, height))
        } else {
            None
        };
        let icon_surface = icon.map(|(wl_icon, ..)| wl_icon);

        self.connection.send(
            DATA_DEVICE,
            0,
            Arguments::new()
                .object(source)
                .object(origin)
                .object(icon_surface.unwrap_or(0))
                .uint(serial),
        )?;
        // The buffer is committed only now that `start_drag` gave the surface
        // its role: committed before, it would be a roleless surface.
        if let Some((wl_icon, buffer_id, width, height)) = icon {
            self.connection
                .send(wl_icon, 1, Arguments::new().object(buffer_id).int(0).int(0))?;
            self.connection.send(
                wl_icon,
                9,
                Arguments::new()
                    .int(0)
                    .int(0)
                    .int(width as i32)
                    .int(height as i32),
            )?;
            self.connection.send(wl_icon, 6, Arguments::new())?;
        }
        self.active_drag_source = Some(ActiveDragSource {
            id: source,
            payloads: payloads
                .into_iter()
                .map(|(mime, bytes)| (mime, bytes.into()))
                .collect(),
            icon_surface,
            chosen_action: 0,
        });
        Ok(true)
    }

    /// Updates acceptance and DnD actions for the currently hovered drag offer.
    pub fn accept_drag(
        &mut self,
        mime: Option<&str>,
        actions: u32,
        preferred: u32,
    ) -> io::Result<()> {
        let Some(active) = self.active_drag_offer.as_mut() else {
            return Ok(());
        };
        let offer = active.id;
        let serial = active.serial;
        active.accepted_mime = mime.map(str::to_owned);
        self.connection.send(
            offer,
            0,
            Arguments::new().uint(serial).optional_string(mime),
        )?;
        let (acts, pref) = if mime.is_some() && actions != 0 {
            (actions & 7, preferred & actions & 7)
        } else {
            (0, 0)
        };
        self.connection
            .send(offer, 4, Arguments::new().uint(acts).uint(pref))?;
        Ok(())
    }

    /// Drains an in-flight drag-and-drop transfer pipe, finishing the Wayland
    /// offer once EOF is reached.
    ///
    /// # Errors
    ///
    /// Fails, abandoning the drop, when the payload exceeds 4 MiB or the
    /// pipe fails.
    pub fn take_drop_data(&mut self) -> io::Result<Option<DropPayload>> {
        let Some(mut pending) = self.pending_drop.take() else {
            return Ok(None);
        };
        let mut buffer = [0u8; 4096];
        loop {
            match std::io::Read::read(&mut pending.reader, &mut buffer) {
                Ok(0) => {
                    self.data_offers.remove(&pending.offer);
                    let _ = self.connection.send(pending.offer, 3, Arguments::new());
                    let _ = self.connection.send(pending.offer, 2, Arguments::new());
                    return Ok(Some(DropPayload {
                        surface: pending.surface,
                        x: pending.x,
                        y: pending.y,
                        action: pending.action,
                        mime: pending.mime,
                        bytes: pending.bytes,
                    }));
                }
                Ok(count) => {
                    if pending.bytes.len() + count > MAX_TRANSFER_BYTES {
                        self.data_offers.remove(&pending.offer);
                        let _ = self.connection.send(pending.offer, 2, Arguments::new());
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "drop payload exceeds 4 MiB",
                        ));
                    }
                    pending.bytes.extend_from_slice(&buffer[..count]);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.pending_drop = Some(pending);
                    return Ok(None);
                }
                Err(error) => {
                    self.data_offers.remove(&pending.offer);
                    let _ = self.connection.send(pending.offer, 2, Arguments::new());
                    return Err(error);
                }
            }
        }
    }

    fn default_surface(&self) -> Option<SurfaceId> {
        if self.surfaces.contains_key(&SurfaceId::PRIMARY) {
            Some(SurfaceId::PRIMARY)
        } else {
            self.surfaces.keys().copied().min()
        }
    }

    fn handle(
        &mut self,
        mut message: crystal_wayland::Message,
    ) -> io::Result<Option<RuntimeEvent>> {
        if self.outputs.owns(message.sender_id) {
            let done = self.outputs.observe(&message)?;
            // The primary's integer scale still reaches its surfaces below.
            if (message.sender_id, message.opcode) != (OUTPUT, 3) {
                return Ok(done.then(|| RuntimeEvent::Outputs(self.outputs.list())));
            }
        }
        // Displays coming and going after the start.
        match (message.sender_id, message.opcode) {
            (REGISTRY, 0) => {
                let mut reader = Reader::new(&message.body);
                let name = reader.uint()?;
                if reader.string()? == "wl_output" {
                    let version = reader.uint()?;
                    self.follow_output(name, version, false)?;
                }
                return Ok(None);
            }
            (REGISTRY, 1) => {
                let name = Reader::new(&message.body).uint()?;
                return Ok(self
                    .outputs
                    .remove(&mut self.connection, name)?
                    .map(|_| RuntimeEvent::Outputs(self.outputs.list())));
            }
            _ => {}
        }
        if let Some(&sid) = self.fractional_scale_to_id.get(&message.sender_id) {
            if message.opcode == 0 {
                let scale_120 = Reader::new(&message.body).uint()?;
                let scale = crate::geom::Scale::from_scale_120(scale_120);
                self.output_scale = scale;
                if let Some(surf) = self.surfaces.get_mut(&sid) {
                    surf.scale = scale;
                }
                return Ok(Some(RuntimeEvent::Scale {
                    surface: sid,
                    scale,
                }));
            }
            return Ok(None);
        }
        if let Some(&sid) = self.input_popup_to_id.get(&message.sender_id) {
            if message.opcode == 0 {
                let mut reader = Reader::new(&message.body);
                return Ok(Some(RuntimeEvent::InputMethod(
                    InputMethodEvent::CursorRect {
                        surface: sid,
                        x: reader.int()?,
                        y: reader.int()?,
                        width: reader.int()?,
                        height: reader.int()?,
                    },
                )));
            }
            return Ok(None);
        }
        if let Some(&sid) = self.popup_to_id.get(&message.sender_id) {
            match message.opcode {
                0 => {
                    let mut reader = Reader::new(&message.body);
                    let _x = reader.int()?;
                    let _y = reader.int()?;
                    let w = reader.int()?.max(1) as u32;
                    let h = reader.int()?.max(1) as u32;
                    if let Some(surf) = self.surfaces.get_mut(&sid) {
                        surf.pending_size = (w, h);
                    }
                    return Ok(None);
                }
                1 => return Ok(Some(RuntimeEvent::PopupDone { surface: sid })),
                _ => {}
            }
        }
        if let Some(&sid) = self.toplevel_to_id.get(&message.sender_id) {
            match message.opcode {
                0 => {
                    let mut reader = Reader::new(&message.body);
                    let width = reader.int()?;
                    let height = reader.int()?;
                    if width > 0
                        && height > 0
                        && let Some(surf) = self.surfaces.get_mut(&sid)
                    {
                        surf.pending_size = (width as u32, height as u32);
                    }
                    return Ok(None);
                }
                1 => return Ok(Some(RuntimeEvent::Close { surface: sid })),
                _ => {}
            }
        }
        if let Some(&sid) = self.xdg_surface_to_id.get(&message.sender_id)
            && message.opcode == 0
        {
            let serial = Reader::new(&message.body).uint()?;
            self.connection
                .send(message.sender_id, 4, Arguments::new().uint(serial))?;
            if let Some(surf) = self.surfaces.get_mut(&sid) {
                surf.size = surf.pending_size;
                surf.configured = true;
                return Ok(Some(RuntimeEvent::Configure {
                    surface: sid,
                    width: surf.size.0,
                    height: surf.size.1,
                }));
            }
            return Ok(None);
        }

        match (message.sender_id, message.opcode) {
            (DISPLAY, 1) => {
                let id = Reader::new(&message.body).uint()?;
                self.release_id(id);
            }
            (OUTPUT, 3) if !self.fractional_scale_manager => {
                let factor = Reader::new(&message.body).int()?.max(1) as u32;
                let scale = crate::geom::Scale::from_integer(factor);
                if scale != self.output_scale {
                    self.output_scale = scale;
                    for surf in self.surfaces.values_mut() {
                        surf.scale = scale;
                    }
                    if let Some(surface) = self.default_surface() {
                        return Ok(Some(RuntimeEvent::Scale { surface, scale }));
                    }
                }
            }
            (WM_BASE, 0) => {
                let serial = Reader::new(&message.body).uint()?;
                self.connection
                    .send(WM_BASE, 3, Arguments::new().uint(serial))?;
            }
            (POINTER, 0) => {
                let mut reader = Reader::new(&message.body);
                self.last_serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                let x = from_fixed(reader.int()?);
                let y = from_fixed(reader.int()?);
                self.pointer_focus = self.wl_surface_to_id.get(&wl_surface).copied();
                if let Some(surface) = self.pointer_focus {
                    return Ok(Some(RuntimeEvent::PointerEnter { surface, x, y }));
                }
            }
            (POINTER, 1) => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                let left = self
                    .wl_surface_to_id
                    .get(&wl_surface)
                    .copied()
                    .or(self.pointer_focus);
                self.pointer_focus = None;
                if let Some(surface) = left {
                    return Ok(Some(RuntimeEvent::PointerLeave { surface }));
                }
            }
            (POINTER, 2) => {
                let mut reader = Reader::new(&message.body);
                let _time = reader.uint()?;
                let x = from_fixed(reader.int()?);
                let y = from_fixed(reader.int()?);
                if let Some(surface) = self.pointer_focus.or_else(|| self.default_surface()) {
                    return Ok(Some(RuntimeEvent::PointerMotion { surface, x, y }));
                }
            }
            (POINTER, 3) => {
                let mut reader = Reader::new(&message.body);
                let serial = reader.uint()?;
                self.last_serial = serial;
                let _time = reader.uint()?;
                let button = reader.uint()?;
                let state = reader.uint()?;
                if state == 1 {
                    self.last_pointer_button_serial = serial;
                }
                if let Some(surface) = self.pointer_focus.or_else(|| self.default_surface()) {
                    return Ok(Some(RuntimeEvent::PointerButton {
                        surface,
                        button,
                        pressed: state == 1,
                    }));
                }
            }
            (POINTER, 4) => {
                let mut reader = Reader::new(&message.body);
                let _time = reader.uint()?;
                let axis = reader.uint()?;
                let value = from_fixed(reader.int()?);
                if let Some(surface) = self.pointer_focus.or_else(|| self.default_surface()) {
                    return Ok(Some(RuntimeEvent::PointerAxis {
                        surface,
                        axis,
                        value,
                    }));
                }
            }
            (KEYBOARD, 0) => {
                let mut reader = Reader::new(&message.body);
                let format = reader.uint()?;
                let size = reader.uint()? as usize;
                if let Some(fd) = message.fds.pop()
                    && let Some(text) = read_xkb_keymap(fd, format, size)
                {
                    return Ok(Some(RuntimeEvent::Keymap(text)));
                }
            }
            (INPUT_METHOD, 0) if self.input_method => {
                return Ok(Some(RuntimeEvent::InputMethod(InputMethodEvent::Activate)));
            }
            (INPUT_METHOD, 1) if self.input_method => {
                return Ok(Some(RuntimeEvent::InputMethod(
                    InputMethodEvent::Deactivate,
                )));
            }
            (INPUT_METHOD, 2) if self.input_method => {
                let mut reader = Reader::new(&message.body);
                return Ok(Some(RuntimeEvent::InputMethod(
                    InputMethodEvent::Surrounding {
                        text: reader.string()?.to_owned(),
                        cursor: reader.uint()?,
                        anchor: reader.uint()?,
                    },
                )));
            }
            (INPUT_METHOD, 4) if self.input_method => {
                let mut reader = Reader::new(&message.body);
                return Ok(Some(RuntimeEvent::InputMethod(
                    InputMethodEvent::ContentType {
                        hint: reader.uint()?,
                        purpose: reader.uint()?,
                    },
                )));
            }
            (INPUT_METHOD, 5) if self.input_method => {
                return Ok(Some(RuntimeEvent::InputMethod(InputMethodEvent::Done)));
            }
            (INPUT_METHOD, 6) if self.input_method => {
                return Ok(Some(RuntimeEvent::InputMethod(
                    InputMethodEvent::Unavailable,
                )));
            }
            (sender, 0) if self.input_method_grab == Some(sender) => {
                let mut reader = Reader::new(&message.body);
                let format = reader.uint()?;
                let size = reader.uint()? as usize;
                if let Some(fd) = message.fds.pop()
                    && let Some(text) = read_xkb_keymap(fd, format, size)
                {
                    return Ok(Some(RuntimeEvent::InputMethod(InputMethodEvent::Keymap(
                        text,
                    ))));
                }
            }
            (sender, 1) if self.input_method_grab == Some(sender) => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let _time = reader.uint()?;
                return Ok(Some(RuntimeEvent::InputMethod(InputMethodEvent::Key {
                    key: reader.uint()?,
                    pressed: reader.uint()? == 1,
                })));
            }
            (sender, 2) if self.input_method_grab == Some(sender) => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                return Ok(Some(RuntimeEvent::InputMethod(
                    InputMethodEvent::Modifiers([
                        reader.uint()?,
                        reader.uint()?,
                        reader.uint()?,
                        reader.uint()?,
                    ]),
                )));
            }
            (sender, 3) if self.input_method_grab == Some(sender) => {
                let mut reader = Reader::new(&message.body);
                return Ok(Some(RuntimeEvent::InputMethod(InputMethodEvent::Repeat {
                    rate: reader.int()?,
                    delay: reader.int()?,
                })));
            }
            (TEXT_INPUT, 0) => {
                let wl_surface = Reader::new(&message.body).uint()?;
                self.text_input_surface = self.wl_surface_to_id.get(&wl_surface).copied();
                // The text input starts disabled on each entry.
                self.text_input_sent = None;
            }
            (TEXT_INPUT, 1) => {
                self.text_input_surface = None;
                self.text_input_sent = None;
                self.text_input_pending = TextInputPending::default();
            }
            (TEXT_INPUT, 2) => {
                let mut reader = Reader::new(&message.body);
                let text = reader.string()?.to_owned();
                let begin = reader.int()?;
                self.text_input_pending.preedit = (!text.is_empty()).then(|| {
                    let cursor = usize::try_from(begin)
                        .ok()
                        .filter(|&c| c <= text.len() && text.is_char_boundary(c));
                    (text, cursor)
                });
            }
            (TEXT_INPUT, 3) => {
                let text = Reader::new(&message.body).string()?.to_owned();
                self.text_input_pending.commit = (!text.is_empty()).then_some(text);
            }
            (TEXT_INPUT, 4) => {
                let mut reader = Reader::new(&message.body);
                self.text_input_pending.delete = (reader.uint()?, reader.uint()?);
            }
            (TEXT_INPUT, 5) => {
                let pending = std::mem::take(&mut self.text_input_pending);
                return Ok(Some(RuntimeEvent::TextInput {
                    delete: pending.delete,
                    commit: pending.commit,
                    preedit: pending.preedit,
                }));
            }
            (KEYBOARD, 1) => {
                let mut reader = Reader::new(&message.body);
                self.last_serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                self.keyboard_focus = self.wl_surface_to_id.get(&wl_surface).copied();
                if let Some(surface) = self.keyboard_focus {
                    return Ok(Some(RuntimeEvent::KeyboardEnter { surface }));
                }
            }
            (KEYBOARD, 2) => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                let left = self
                    .wl_surface_to_id
                    .get(&wl_surface)
                    .copied()
                    .or(self.keyboard_focus);
                self.keyboard_focus = None;
                if let Some(surface) = left {
                    return Ok(Some(RuntimeEvent::KeyboardLeave { surface }));
                }
            }
            (KEYBOARD, 3) => {
                let mut reader = Reader::new(&message.body);
                self.last_serial = reader.uint()?;
                let _time = reader.uint()?;
                let key = reader.uint()?;
                let state = reader.uint()?;
                if let Some(surface) = self.keyboard_focus.or_else(|| self.default_surface()) {
                    return Ok(Some(RuntimeEvent::Key {
                        surface,
                        key,
                        pressed: state == 1,
                    }));
                }
            }
            (KEYBOARD, 4) => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let depressed = reader.uint()?;
                let latched = reader.uint()?;
                let locked = reader.uint()?;
                let group = reader.uint()?;
                return Ok(Some(RuntimeEvent::Modifiers {
                    depressed,
                    latched,
                    locked,
                    group,
                }));
            }
            (KEYBOARD, 5) => {
                let mut reader = Reader::new(&message.body);
                let rate = reader.int()?;
                let delay = reader.int()?;
                return Ok(Some(RuntimeEvent::RepeatInfo { rate, delay }));
            }
            (DATA_DEVICE, 0) if self.data_device => {
                let offer = Reader::new(&message.body).uint()?;
                self.data_offers.insert(
                    offer,
                    DataOfferInfo {
                        mime_types: Vec::new(),
                        source_actions: 0,
                        chosen_action: 0,
                    },
                );
            }
            (DATA_DEVICE, 1) if self.data_device => {
                let mut reader = Reader::new(&message.body);
                let serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                let x = from_fixed(reader.int()?);
                let y = from_fixed(reader.int()?);
                let offer = reader.uint()?;
                if let Some(previous) = self.active_drag_offer.take()
                    && previous.id != offer
                    && self
                        .pending_drop
                        .as_ref()
                        .is_none_or(|p| p.offer != previous.id)
                {
                    self.data_offers.remove(&previous.id);
                    let _ = self.connection.send(previous.id, 2, Arguments::new());
                }
                if let Some(&surface) = self.wl_surface_to_id.get(&wl_surface) {
                    let (mime_types, source_actions) = if offer != 0 {
                        let info = self.data_offers.get(&offer);
                        let mimes = info.map_or_else(Vec::new, |i| i.mime_types.clone());
                        let actions = info.map_or(0, |i| i.source_actions);
                        self.active_drag_offer = Some(ActiveDragOffer {
                            id: offer,
                            serial,
                            surface,
                            x,
                            y,
                            accepted_mime: None,
                            chosen_action: info.map_or(0, |i| i.chosen_action),
                        });
                        (mimes, actions)
                    } else {
                        (Vec::new(), 0)
                    };
                    return Ok(Some(RuntimeEvent::DragEnter {
                        surface,
                        x,
                        y,
                        mime_types,
                        source_actions,
                    }));
                } else if offer != 0 {
                    self.data_offers.remove(&offer);
                    let _ = self.connection.send(offer, 2, Arguments::new());
                }
            }
            (DATA_DEVICE, 2) if self.data_device => {
                if let Some(active) = self.active_drag_offer.take() {
                    if self
                        .pending_drop
                        .as_ref()
                        .is_none_or(|p| p.offer != active.id)
                    {
                        self.data_offers.remove(&active.id);
                        let _ = self.connection.send(active.id, 2, Arguments::new());
                    }
                    return Ok(Some(RuntimeEvent::DragLeave {
                        surface: active.surface,
                    }));
                }
            }
            (DATA_DEVICE, 3) if self.data_device => {
                let mut reader = Reader::new(&message.body);
                let _time = reader.uint()?;
                let x = from_fixed(reader.int()?);
                let y = from_fixed(reader.int()?);
                if let Some(active) = self.active_drag_offer.as_mut() {
                    active.x = x;
                    active.y = y;
                    return Ok(Some(RuntimeEvent::DragMotion {
                        surface: active.surface,
                        x,
                        y,
                    }));
                }
            }
            (DATA_DEVICE, 4) if self.data_device => {
                if let Some(active) = self.active_drag_offer.take() {
                    if let Some(mime) = active.accepted_mime
                        && active.chosen_action != 0
                        && let Ok((reader, writer)) = pipe()
                    {
                        self.connection.send_fd(
                            active.id,
                            1,
                            Arguments::new().string(&mime),
                            writer.as_fd(),
                        )?;
                        drop(writer);
                        // A drop still being read is abandoned, not leaked:
                        // its offer is destroyed before the new one replaces it.
                        if let Some(old) = self.pending_drop.take() {
                            self.data_offers.remove(&old.offer);
                            let _ = self.connection.send(old.offer, 2, Arguments::new());
                        }
                        self.pending_drop = Some(PendingDrop {
                            offer: active.id,
                            surface: active.surface,
                            x: active.x,
                            y: active.y,
                            action: active.chosen_action,
                            mime,
                            reader,
                            bytes: Vec::new(),
                        });
                    } else {
                        self.data_offers.remove(&active.id);
                        let _ = self.connection.send(active.id, 2, Arguments::new());
                        return Ok(Some(RuntimeEvent::DragLeave {
                            surface: active.surface,
                        }));
                    }
                }
            }
            (DATA_DEVICE, 5) if self.data_device => {
                let offer = Reader::new(&message.body).uint()?;
                let next = (offer != 0).then_some(offer);
                if let Some(previous) = self.selection_offer.take()
                    && Some(previous) != next
                {
                    self.data_offers.remove(&previous);
                    let _ = self.connection.send(previous, 2, Arguments::new());
                }
                self.selection_offer = next;
            }
            (sender, 0) if self.data_offers.contains_key(&sender) => {
                let mime_type = Reader::new(&message.body).string()?.to_owned();
                if let Some(info) = self.data_offers.get_mut(&sender) {
                    info.mime_types.push(mime_type);
                }
            }
            (sender, 1) if self.data_offers.contains_key(&sender) => {
                let actions = Reader::new(&message.body).uint()?;
                if let Some(info) = self.data_offers.get_mut(&sender) {
                    info.source_actions = actions;
                }
            }
            (sender, 2) if self.data_offers.contains_key(&sender) => {
                let action = Reader::new(&message.body).uint()?;
                if let Some(info) = self.data_offers.get_mut(&sender) {
                    info.chosen_action = action;
                }
                if let Some(active) = self.active_drag_offer.as_mut()
                    && active.id == sender
                {
                    active.chosen_action = action;
                }
            }
            (sender, opcode)
                if self
                    .active_drag_source
                    .as_ref()
                    .is_some_and(|src| src.id == sender) =>
            {
                match opcode {
                    0 | 3 => {}
                    1 => {
                        let mime_type = Reader::new(&message.body).string()?.to_owned();
                        let fd = message.fds.pop().ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidData, "drag send missing fd")
                        })?;
                        if let Some(src) = &self.active_drag_source
                            && let Some((_, bytes)) =
                                src.payloads.iter().find(|(m, _)| m == &mime_type)
                        {
                            self.sends
                                .start(fd, std::sync::Arc::clone(bytes), Instant::now());
                        }
                    }
                    2 => {
                        if let Some(src) = self.active_drag_source.take() {
                            let _ = self.connection.send(src.id, 1, Arguments::new());
                            if let Some(icon) = src.icon_surface {
                                let _ = self.connection.send(icon, 0, Arguments::new());
                            }
                            return Ok(Some(RuntimeEvent::DragFinished {
                                cancelled: true,
                                action: 0,
                            }));
                        }
                    }
                    4 => {
                        if let Some(src) = self.active_drag_source.take() {
                            let _ = self.connection.send(src.id, 1, Arguments::new());
                            if let Some(icon) = src.icon_surface {
                                let _ = self.connection.send(icon, 0, Arguments::new());
                            }
                            return Ok(Some(RuntimeEvent::DragFinished {
                                cancelled: false,
                                action: src.chosen_action,
                            }));
                        }
                    }
                    5 => {
                        let action = Reader::new(&message.body).uint()?;
                        if let Some(src) = self.active_drag_source.as_mut() {
                            src.chosen_action = action;
                        }
                    }
                    _ => {}
                }
            }
            (sender, 1) if self.data_sources.contains_key(&sender) => {
                let _mime_type = Reader::new(&message.body).string()?;
                let fd = message.fds.pop().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "clipboard send missing fd")
                })?;
                if let Some(bytes) = self.data_sources.get(&sender) {
                    self.sends
                        .start(fd, std::sync::Arc::clone(bytes), Instant::now());
                }
            }
            (sender, 2) if self.data_sources.remove(&sender).is_some() => {
                self.connection.send(sender, 1, Arguments::new())?;
            }
            (sender, 0) if self.buffer_to_slot.contains_key(&sender) => {
                let mut drop_slot = None;
                if let Some(&(sid, slot_idx)) = self.buffer_to_slot.get(&sender)
                    && let Some(surf) = self.surfaces.get_mut(&sid)
                {
                    if let Some(slot) = surf.slots[slot_idx].as_mut() {
                        slot.busy = false;
                    }
                    // When both double-buffered slots are idle, release the
                    // stale second slot so idle windows keep only one SHM
                    // buffer resident.
                    let other = 1 - surf.last_presented_slot;
                    let keep_idle = surf.slots[surf.last_presented_slot]
                        .as_ref()
                        .is_some_and(|s| !s.busy);
                    let other_idle = surf.slots[other].as_ref().is_some_and(|s| !s.busy);
                    if keep_idle && other_idle {
                        drop_slot = surf.slots[other].take();
                    }
                }
                if let Some(old) = drop_slot {
                    self.buffer_to_slot.remove(&old.buffer_id);
                    let _ = self.connection.send(old.buffer_id, 0, Arguments::new());
                    let _ = self.connection.send(old.pool_id, 1, Arguments::new());
                }
            }
            (sender, 0) if self.gpu_buffers.contains(&sender) => {
                return Ok(Some(RuntimeEvent::BufferReleased { buffer: sender }));
            }
            (sender, 0) if self.ephemeral_buffers.remove(&sender) => {
                self.connection.send(sender, 0, Arguments::new())?;
            }
            (sender, 0) if self.callbacks.contains_key(&sender) => {
                if let Some(surface) = self.callbacks.remove(&sender) {
                    return Ok(Some(RuntimeEvent::Frame { surface }));
                }
            }
            // Events name only this client's own surfaces; anything else is
            // dropped (snapshots) or answered `unknown` (actions).
            (CRYSTAL_A11Y, protocol::A11Y_EVT_SUBSCRIBE) if self.a11y => {
                let mut reader = Reader::new(&message.body);
                let wl_surface = reader.uint()?;
                let on = reader.uint()? != 0;
                if let Some(&surface) = self.wl_surface_to_id.get(&wl_surface) {
                    return Ok(Some(RuntimeEvent::A11ySubscribe { surface, on }));
                }
            }
            (CRYSTAL_A11Y, protocol::A11Y_EVT_SNAPSHOT_REQUEST) if self.a11y => {
                let mut reader = Reader::new(&message.body);
                let serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                if let Some(&surface) = self.wl_surface_to_id.get(&wl_surface) {
                    return Ok(Some(RuntimeEvent::A11ySnapshotRequest { serial, surface }));
                }
            }
            (CRYSTAL_A11Y, protocol::A11Y_EVT_PERFORM) if self.a11y => {
                let mut reader = Reader::new(&message.body);
                let serial = reader.uint()?;
                let wl_surface = reader.uint()?;
                let lo = reader.uint()?;
                let hi = reader.uint()?;
                let generation_lo = reader.uint()?;
                let generation_hi = reader.uint()?;
                let action = reader.uint()?;
                let value = reader.string()?.to_owned();
                return Ok(Some(RuntimeEvent::A11yPerform {
                    serial,
                    surface: self.wl_surface_to_id.get(&wl_surface).copied(),
                    node: u64::from(hi) << 32 | u64::from(lo),
                    generation: u64::from(generation_hi) << 32 | u64::from(generation_lo),
                    action,
                    value,
                }));
            }
            (CRYSTAL_SHELL, opcode) if self.crystal_shell => {
                return Ok(Some(RuntimeEvent::Protocol {
                    opcode,
                    body: std::mem::take(&mut message.body),
                }));
            }
            (CRYSTAL_THEME, protocol::THEME_EVT_TOKENS) if self.crystal_theme => {
                let mut reader = Reader::new(&message.body);
                let wire = crystal_renderer::ThemeWire {
                    side: reader.uint()?,
                    k: reader.uint()?,
                    luma: reader.uint()?,
                    accent: reader.uint()?,
                    flags: reader.uint()?,
                };
                if let Some(tokens) = wire.to_tokens()
                    && !self.tokens.visual_eq(&tokens)
                {
                    self.tokens = tokens;
                    return Ok(Some(RuntimeEvent::Theme {
                        surface: None,
                        tokens,
                    }));
                }
            }
            (CRYSTAL_THEME, protocol::THEME_EVT_SURFACE_TOKENS) if self.crystal_theme => {
                let mut reader = Reader::new(&message.body);
                let wl_surface = reader.uint()?;
                let wire = crystal_renderer::ThemeWire {
                    side: reader.uint()?,
                    k: reader.uint()?,
                    luma: reader.uint()?,
                    accent: reader.uint()?,
                    flags: reader.uint()?,
                };
                if let Some(&sid) = self.wl_surface_to_id.get(&wl_surface)
                    && let Some(tokens) = wire.to_tokens()
                {
                    return Ok(Some(RuntimeEvent::Theme {
                        surface: Some(sid),
                        tokens,
                    }));
                }
            }
            (CRYSTAL_THEME, protocol::THEME_EVT_LAYOUT) if self.crystal_theme => {
                let mut reader = Reader::new(&message.body);
                let compact = match reader.uint()? {
                    protocol::LAYOUT_DESKTOP => false,
                    protocol::LAYOUT_COMPACT => true,
                    _ => return Ok(None),
                };
                if self.compact != Some(compact) {
                    self.compact = Some(compact);
                    return Ok(Some(RuntimeEvent::Layout { compact }));
                }
            }
            _ => {}
        }
        Ok(None)
    }

    /// A client object id: one the server released, else the next new one.
    /// New ids never reach the server's range (`0xff000000` and up).
    fn allocate_id(&mut self) -> u32 {
        if let Some(id) = self.free_ids.pop() {
            return id;
        }
        let id = self.next_id;
        self.next_id = if id + 1 >= SERVER_ID_START {
            FIRST_DYNAMIC_ID
        } else {
            id + 1
        };
        id
    }

    /// `wl_display.delete_id`: the server forgot `id`, so it may be reused.
    fn release_id(&mut self, id: u32) {
        if !(FIRST_DYNAMIC_ID..SERVER_ID_START).contains(&id) {
            return;
        }
        self.connection.unregister_interface(id);
        // Nothing may route a reused id's events to the object it was.
        self.buffer_to_slot.remove(&id);
        self.gpu_buffers.remove(&id);
        self.ephemeral_buffers.remove(&id);
        self.callbacks.remove(&id);
        self.data_offers.remove(&id);
        self.data_sources.remove(&id);
        self.input_popup_to_id.remove(&id);
        if self.free_ids.len() < MAX_FREE_IDS {
            self.free_ids.push(id);
        }
    }
}

fn bind(
    connection: &mut Connection,
    globals: &HashMap<String, (u32, u32)>,
    interface: &str,
    version: u32,
    id: u32,
) -> io::Result<()> {
    let (name, offered) = globals
        .get(interface)
        .copied()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("missing {interface}")))?;
    connection.send(
        REGISTRY,
        0,
        Arguments::new()
            .uint(name)
            .string(interface)
            .uint(version.min(offered))
            .new_id(id),
    )
}

fn display_path() -> io::Result<PathBuf> {
    let display = std::env::var_os("WAYLAND_DISPLAY")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "WAYLAND_DISPLAY is unset"))?;
    let display = PathBuf::from(display);
    if display.is_absolute() {
        return Ok(display);
    }
    let runtime = crystal_sys::dirs::runtime_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is unset"))?;
    Ok(runtime.join(display))
}

fn from_fixed(value: i32) -> f64 {
    f64::from(value) / 256.0
}

fn pipe() -> io::Result<(File, File)> {
    crystal_sys::pipe::nonblocking_read_pipe()
}

fn read_xkb_keymap(fd: crystal_sys::fd::OwnedFd, format: u32, size: usize) -> Option<String> {
    if format != KEYMAP_FORMAT_XKB_V1 || size == 0 || size > MAX_KEYMAP_BYTES {
        return None;
    }
    let mut bytes = vec![0u8; size];
    crystal_sys::fs::FileExt::read_exact_at(&File::from(fd), &mut bytes, 0).ok()?;
    if let Some(nul) = bytes.iter().position(|&b| b == 0) {
        bytes.truncate(nul);
    }
    String::from_utf8(bytes)
        .ok()
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};

    #[test]
    fn clipboard_pipe_handles_payloads_larger_than_pipe_capacity() {
        let (mut reader, mut writer) = pipe().unwrap();
        let expected = vec![0x5a; 256 * 1024];
        let outgoing = expected.clone();
        let thread = std::thread::spawn(move || writer.write_all(&outgoing).unwrap());
        let started = std::time::Instant::now();
        let mut received = Vec::new();
        let mut buffer = [0u8; 8192];
        while started.elapsed() < std::time::Duration::from_secs(2) {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(count) => received.extend_from_slice(&buffer[..count]),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                Err(error) => panic!("pipe read failed: {error}"),
            }
        }
        thread.join().unwrap();
        assert_eq!(received, expected);
    }

    #[test]
    fn protocol_xml_matches_client_opcode_tables() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocols");
        let xml = std::fs::read_to_string(root.join("crystal_a11y_v1.xml")).unwrap();
        let interfaces = crystal_protocol_gen::parse(&xml).unwrap();
        let provider = &interfaces[0];
        assert_eq!(provider.name, "crystal_a11y_provider_v1");
        assert_eq!(provider.version, protocol::A11Y_PROVIDER_VERSION);
        let names = |messages: &[crystal_protocol_gen::Message]| {
            messages
                .iter()
                .enumerate()
                .map(|(i, m)| (i as u16, m.name.clone()))
                .collect::<Vec<_>>()
        };
        let owned = |table: &[(u16, &str)]| {
            table
                .iter()
                .map(|&(i, name)| (i, name.to_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&provider.requests), owned(protocol::A11Y_REQUESTS));
        assert_eq!(names(&provider.events), owned(protocol::A11Y_EVENTS));
    }

    #[test]
    fn input_popup_and_input_method_protocol_round_trip() {
        let path =
            std::env::temp_dir().join(format!("crystal-ui-ime-test-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = crystal_sys::net::UnixListener::bind(&path).unwrap();

        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut conn = Connection::from_stream(stream).unwrap();

            // 1. Registry + initial sync.
            let msg = conn.receive().unwrap();
            assert_eq!((msg.sender_id, msg.opcode), (DISPLAY, 1));
            let registry = Reader::new(&msg.body).uint().unwrap();
            let msg = conn.receive().unwrap();
            assert_eq!((msg.sender_id, msg.opcode), (DISPLAY, 0));
            let sync = Reader::new(&msg.body).uint().unwrap();
            for (name, iface, ver) in [
                (1u32, "wl_compositor", 4u32),
                (2, "wl_shm", 1),
                (3, "wl_seat", 7),
                (4, "zwp_input_method_manager_v2", 1),
                (5, "zwp_virtual_keyboard_manager_v1", 1),
            ] {
                conn.send(
                    registry,
                    0,
                    Arguments::new().uint(name).string(iface).uint(ver),
                )
                .unwrap();
            }
            conn.send(sync, 0, Arguments::new().uint(0)).unwrap();

            // 2. Bind globals, get_input_method, create_virtual_keyboard, sync.
            let mut method_id = 0u32;
            let mut vkbd_id = 0u32;
            let mut vkbd_mgr_id = 0u32;
            let mut method_mgr_id = 0u32;
            loop {
                let msg = conn.receive().unwrap();
                match (msg.sender_id, msg.opcode) {
                    (id, 0) if id == registry => {
                        let mut r = Reader::new(&msg.body);
                        let _name = r.uint().unwrap();
                        let iface = r.string().unwrap();
                        let _ver = r.uint().unwrap();
                        let bound = r.uint().unwrap();
                        if iface == "zwp_input_method_manager_v2" {
                            method_mgr_id = bound;
                        } else if iface == "zwp_virtual_keyboard_manager_v1" {
                            vkbd_mgr_id = bound;
                        }
                    }
                    (id, 0) if id == method_mgr_id && method_mgr_id != 0 => {
                        let mut r = Reader::new(&msg.body);
                        let _seat = r.uint().unwrap();
                        method_id = r.uint().unwrap();
                        // Emit initial Activate + Done before sync completes.
                        conn.send(method_id, 0, Arguments::new()).unwrap();
                        conn.send(method_id, 5, Arguments::new()).unwrap();
                    }
                    (id, 0) if id == vkbd_mgr_id && vkbd_mgr_id != 0 => {
                        let mut r = Reader::new(&msg.body);
                        let _seat = r.uint().unwrap();
                        vkbd_id = r.uint().unwrap();
                    }
                    (DISPLAY, 0) => {
                        let sync2 = Reader::new(&msg.body).uint().unwrap();
                        conn.send(sync2, 0, Arguments::new().uint(0)).unwrap();
                        break;
                    }
                    _ => {}
                }
            }
            assert_ne!(method_id, 0);
            assert_ne!(vkbd_id, 0);

            // 3. Create InputPopup surface -> receive wl_compositor.create_surface + get_input_popup_surface.
            let msg = conn.receive().unwrap();
            assert_eq!(msg.opcode, 0);
            let wl_surface = Reader::new(&msg.body).uint().unwrap();
            let msg = conn.receive().unwrap();
            assert_eq!((msg.sender_id, msg.opcode), (method_id, 4));
            let mut r = Reader::new(&msg.body);
            let popup_id = r.uint().unwrap();
            assert_eq!(r.uint().unwrap(), wl_surface);

            // Send text_input_rectangle on popup.
            conn.send(popup_id, 0, Arguments::new().int(10).int(20).int(2).int(18))
                .unwrap();

            // 4. Grab keyboard, commit text, release keyboard, destroy popup.
            let msg = conn.receive().unwrap();
            assert_eq!((msg.sender_id, msg.opcode), (method_id, 5));
            let grab_id = Reader::new(&msg.body).uint().unwrap();

            let msg = conn.receive().unwrap();
            assert_eq!((msg.sender_id, msg.opcode), (method_id, 0));
            assert_eq!(Reader::new(&msg.body).string().unwrap(), "👍");
            let msg = conn.receive().unwrap();
            assert_eq!((msg.sender_id, msg.opcode), (method_id, 3));
            assert_eq!(Reader::new(&msg.body).uint().unwrap(), 7);

            let msg = conn.receive().unwrap();
            assert_eq!((msg.sender_id, msg.opcode), (grab_id, 0));

            let msg = conn.receive().unwrap();
            assert_eq!((msg.sender_id, msg.opcode), (popup_id, 0));
            let msg = conn.receive().unwrap();
            assert_eq!((msg.sender_id, msg.opcode), (wl_surface, 0));
        });

        let mut rt = WaylandRuntime::connect_to_path(&path).unwrap();
        assert!(rt.has_input_method());
        assert_eq!(
            rt.poll_event().unwrap(),
            Some(RuntimeEvent::InputMethod(InputMethodEvent::Activate))
        );
        assert_eq!(
            rt.poll_event().unwrap(),
            Some(RuntimeEvent::InputMethod(InputMethodEvent::Done))
        );

        let sid = SurfaceId(1);
        rt.create_surface(
            sid,
            &SurfaceSpec {
                role: SurfaceRoleSpec::InputPopup,
                initial_size: (200, 100),
                min_size: None,
                argb: true,
            },
        )
        .unwrap();

        let started = Instant::now();
        let mut got_rect = None;
        while started.elapsed() < Duration::from_secs(2) {
            if let Some(ev) = rt.poll_event().unwrap() {
                got_rect = Some(ev);
                break;
            }
            let _ = rt.wait(&[], Some(Duration::from_millis(20))).unwrap();
        }
        assert_eq!(
            got_rect,
            Some(RuntimeEvent::InputMethod(InputMethodEvent::CursorRect {
                surface: sid,
                x: 10,
                y: 20,
                width: 2,
                height: 18,
            }))
        );

        rt.input_method_grab_keyboard().unwrap();
        rt.input_method_commit(7, Some("👍"), None, None).unwrap();
        rt.input_method_release_keyboard().unwrap();
        rt.destroy_surface(sid).unwrap();

        server.join().unwrap();
        let _ = std::fs::remove_file(&path);
    }

    /// Input popups, like the shell's own surfaces, get no configure: one
    /// that waited for it would never be drawn.
    #[test]
    fn surfaces_without_a_configure_draw_at_once() {
        assert!(SurfaceRoleSpec::InputPopup.sizes_itself());
        assert!(SurfaceRoleSpec::Raw.sizes_itself());
        assert!(!SurfaceSpec::toplevel("", "", (1, 1)).role.sizes_itself());
    }
}
