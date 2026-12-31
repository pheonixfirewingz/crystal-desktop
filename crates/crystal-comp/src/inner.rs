//! Minimal isolated inner Wayland server for Crystal clients.
use crate::a11y::{self, A11yConn, A11yHub, ConsumerKind, SharedHub};
use crate::desktop::{ClientBuffer, ClientCursor, DamageHistory, InputEvent, ScrollSource};
use crate::overview::{AltTab, Overview};
pub use packed::{HeldPixels, PackedPixels};
pub use patched::PatchedPixels;

use crate::phone::{self, Switcher, SwitcherScene};
use crate::sync::{Locked, Tracked};
use crate::wm::{
    self, Direction, LayoutMode, OsdKind, PhoneDrag, ResizeEdges, SnapTarget, WindowManager,
};
use crystal_renderer::icon::CursorShape;
use crystal_renderer::{
    DecorationControl, DecorationLayout, GlassRegion, Rect, Theme, ThemeWire, Tokens, WindowState,
};
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::net::{UnixListener, UnixStream};
use crystal_sys::poll::{PollFd, Waker};
use crystal_wayland::{Arguments, Connection, Message, Reader};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

mod a11y_dispatch;
pub mod agent_input;
mod agent_launcher;
mod alpha_modifier;
mod background_effect;
mod buffer;
mod clipboard;
mod clipboard_send;
mod color_management;
mod commit;
mod constraints;
mod crystal_capture;
mod crystal_shell;
mod data_device;
mod decoration;
mod dispatch;
mod error;
mod events;
mod fifo;
mod foreign;
mod globals;
mod input;
mod input_method;
mod packed;
pub(crate) mod patched;
mod presentation_hints;
mod registry;
mod seat;
mod session_manager;
mod shm;
mod subsurface;
mod surface;
mod tablet;
mod toplevel_drag;
mod toplevel_icon;
mod viewporter;
mod wm_dialog;
mod xdg_shell;
pub use clipboard::WindowIcon;
pub use color_management::OutputDescription;
pub use commit::initial_window_size;

use self::commit::{
    configure_window, configured_size_for_new_window, frame_of, popup_bounds, popup_geometry,
    retire_dmabuf, unpack_size, xdg_role_surface,
};
use self::dispatch::{
    dispatch, move_dragged_toplevel, send_pending_dmabuf_feedback, unmap_surface,
};
use self::input::{
    BTN_LEFT, abandon_gestures, activate_window, anchor_subsurface, apply_home_gesture,
    begin_resize, close_panel, close_view, contact_drag_input, content_rect, end_popup_grab,
    end_resize, follow_anchors, handle_touchpad_gesture, hit_menu, hit_surface, hit_window,
    hub_pointer_x, hub_pointer_y, keyboard_target, lock_session, mark_touch, minimize_window,
    open_alt_tab, open_overview, open_switcher, phone_go_home, pointer_lock_allowed, popup_focus,
    queue_input, refresh_resize_hover, refresh_views, release_stale_pointer_lock, resize_hit,
    route_alt_tab_input, route_overview_input, route_switcher_input, send_resize_configure,
    set_keyboard_focus, set_keyboard_grab, settle_resize, stack_keys, stacked_candidates,
    sync_surfaces_into_wm, sync_surfaces_into_wm_if_changed, sync_wm_to_surfaces_and_configure,
    takes_hit, toggle_floating_maximize, toggle_start, track_held, unlock_session,
    update_pointer_focus, update_surface_heads,
};

use self::a11y_dispatch::{
    dispatch_a11y_consumer, dispatch_a11y_provider, send_a11y_state, truncate_utf8, with_a11y,
};
use self::buffer::{
    MAX_DAMAGE_EXTENT, read_buffer_rows, read_transformed_shm, read_trimmed, read_viewport_shm,
    read_whole, union_damage,
};
use self::clipboard::{
    ClipboardCapture, ClipboardEvent, ClipboardHub, DragDescriptor, DraggedToplevel,
    MAX_CLIPBOARD_WIRE_BYTES, SelectionDescriptor, cancel_drag, ctrl_held, dnd_action,
    is_terminal_app_id, may_set_selection, route_drag_motion, send_pending_clipboard,
    send_primary_selection_offer, send_selection_offer, set_drag_copy, spawn_clipboard_capture,
};
use self::events::{
    OutputState, integer_output_scale, send_capture_results, send_output, send_pending_input,
    send_pending_keymap, send_pending_output, send_shell_state, send_surface_outputs,
    send_theme_state, send_xdg_output,
};
use self::globals::{
    GlobalOffer, PendingClient, PendingClients, SandboxListeners, announce_globals, run_accept_loop,
};

const MAX_OBJECTS: usize = 4096;
/// Objects holding a descriptor or a kernel object (pools, shm and dma-buf
/// buffers, dma-buf params, syncobj timelines, security contexts) one client
/// may keep. Real clients use a few dozen; together with the raised soft
/// `RLIMIT_NOFILE`, no client can use up the compositor's descriptors.
const MAX_DESCRIPTOR_OBJECTS: usize = 512;
/// Client id of the trusted shell connection.
const SHELL_CLIENT: u64 = u64::MAX;
const DESKTOP_CLIENT: u64 = u64::MAX - 1;
const MAX_BUFFER_BYTES: usize = 64 * 1024 * 1024;
const GLOBAL_COMPOSITOR: u32 = 1;
const GLOBAL_SHM: u32 = 2;
const GLOBAL_XDG_WM_BASE: u32 = 3;
const GLOBAL_SEAT: u32 = 4;
const GLOBAL_OUTPUT: u32 = 5;
const GLOBAL_CRYSTAL_SHELL: u32 = 6;
const GLOBAL_SUBCOMPOSITOR: u32 = 7;
const GLOBAL_DECORATION_MANAGER: u32 = 8;
const GLOBAL_VIEWPORTER: u32 = 9;
const GLOBAL_DATA_DEVICE_MANAGER: u32 = 10;
const GLOBAL_CRYSTAL_THEME: u32 = 11;
const GLOBAL_CRYSTAL_GLASS: u32 = 12;
const GLOBAL_LINUX_DMABUF: u32 = 13;
const GLOBAL_PRESENTATION: u32 = 14;
const GLOBAL_WM_DIALOG: u32 = 15;
const GLOBAL_TOPLEVEL_ICON: u32 = 16;
const GLOBAL_TOPLEVEL_DRAG: u32 = 17;
const GLOBAL_FRACTIONAL_SCALE: u32 = 18;
const GLOBAL_SINGLE_PIXEL_BUFFER: u32 = 19;
const GLOBAL_CURSOR_SHAPE: u32 = 20;
const GLOBAL_XDG_ACTIVATION: u32 = 21;
const GLOBAL_PRIMARY_SELECTION: u32 = 22;
const GLOBAL_TEXT_INPUT: u32 = 23;
const GLOBAL_IDLE_INHIBIT: u32 = 24;
const GLOBAL_RELATIVE_POINTER: u32 = 25;
const GLOBAL_POINTER_CONSTRAINTS: u32 = 26;
const GLOBAL_KEYBOARD_SHORTCUTS_INHIBIT: u32 = 27;
const GLOBAL_LINUX_DRM_SYNCOBJ: u32 = 28;
/// `crystal_a11y_provider_v1`: announced to every client.
const GLOBAL_A11Y_PROVIDER: u32 = 29;
/// `crystal_a11y_consumer_v1`: announced only on consumer connections.
const GLOBAL_A11Y_CONSUMER: u32 = 30;
const GLOBAL_COLOR_MANAGER: u32 = 31;
/// `wp_security_context_manager_v1`: announced only to unsandboxed clients so
/// Flatpak can tag sandboxed connections and have privileged protocols refused.
const GLOBAL_SECURITY_CONTEXT: u32 = 32;
const GLOBAL_ALPHA_MODIFIER: u32 = 33;
const GLOBAL_TOPLEVEL_TAG: u32 = 34;
const GLOBAL_SYSTEM_BELL: u32 = 35;
const GLOBAL_SESSION_MANAGER: u32 = 36;
const GLOBAL_CRYSTAL_CAPTURE: u32 = 37;
const GLOBAL_CONTENT_TYPE: u32 = 38;
const GLOBAL_TEARING_CONTROL: u32 = 39;
/// `zwp_input_method_manager_v2`, offered only to `crystal-ime`.
const GLOBAL_INPUT_METHOD: u32 = 40;
/// `zwp_virtual_keyboard_manager_v1`, offered only to `crystal-ime`.
const GLOBAL_VIRTUAL_KEYBOARD: u32 = 41;
const GLOBAL_FIXES: u32 = 42;
const GLOBAL_XDG_OUTPUT: u32 = 43;
const GLOBAL_POINTER_WARP: u32 = 44;
const GLOBAL_FIFO: u32 = 45;
const GLOBAL_COMMIT_TIMING: u32 = 46;
const GLOBAL_FOREIGN_EXPORTER_V1: u32 = 47;
const GLOBAL_FOREIGN_IMPORTER_V1: u32 = 48;
const GLOBAL_FOREIGN_EXPORTER_V2: u32 = 49;
const GLOBAL_FOREIGN_IMPORTER_V2: u32 = 50;
const GLOBAL_XDG_SESSION_MANAGER: u32 = 51;
const GLOBAL_INPUT_TIMESTAMPS: u32 = 52;
const GLOBAL_BACKGROUND_EFFECT: u32 = 53;
const GLOBAL_COLOR_REPRESENTATION: u32 = 54;
const GLOBAL_POINTER_GESTURES: u32 = 55;
const GLOBAL_TABLET_MANAGER: u32 = 56;
const GLOBAL_CAPTURE_LAUNCHER: u32 = 57;
const GLOBAL_CRYSTAL_SCROLL: u32 = 60;
/// `crystal_a11y_bridge_v1`: only on the `crystal-atspi` connection.
const GLOBAL_A11Y_BRIDGE: u32 = 58;
/// `crystal_agent_launcher_v1`: an AI client's `crystal-agent` asks for an
/// AI connection session; the compositor starts its own.
const GLOBAL_AGENT_LAUNCHER: u32 = 58;
const GLOBAL_FROG_COLOR_MANAGEMENT: u32 = 59;
/// `wl_output` globals of displays beyond the primary are named this plus
/// their [`HeadState::id`].
const GLOBAL_EXTRA_OUTPUT: u32 = 1000;

/// `crystal_capture_v1`: the only way pixels leave the compositor, offered
/// only on connections the compositor made for the `crystal-capture` it
/// started (and the ones those passed in with `connect`).
pub mod capture_wire {
    pub const VERSION: u32 = 1;
    pub const REQ_DESTROY: u16 = 0;
    pub const REQ_CAPTURE: u16 = 1;
    pub const REQ_LIST_WINDOWS: u16 = 2;
    pub const REQ_CONNECT: u16 = 3;
    pub const EVT_DONE: u16 = 0;
    pub const EVT_WINDOW: u16 = 1;
    pub const EVT_WINDOWS_DONE: u16 = 2;
    pub const FLAG_CHANGED_ONLY: u32 = 1;
    /// With [`FLAG_CHANGED_ONLY`]: hold an unchanged request until the
    /// next frame instead of answering [`STATUS_UNCHANGED`].
    pub const FLAG_NEXT_CHANGE: u32 = 2;
    pub const STATUS_OK: u32 = 0;
    pub const STATUS_FAILED: u32 = 1;
    pub const STATUS_UNCHANGED: u32 = 2;
    pub const REQUESTS: &[(u16, &str)] = &[
        (REQ_DESTROY, "destroy"),
        (REQ_CAPTURE, "capture"),
        (REQ_LIST_WINDOWS, "list_windows"),
        (REQ_CONNECT, "connect"),
    ];
    pub const EVENTS: &[(u16, &str)] = &[
        (EVT_DONE, "done"),
        (EVT_WINDOW, "window"),
        (EVT_WINDOWS_DONE, "windows_done"),
    ];
    /// The executable the compositor starts and trusts with pixels.
    pub const EXECUTABLE: &str = "crystal-capture";
    /// Capture connections served at once, across every `crystal-capture`
    /// (one per screen share, recording, or grab); `connect` past it is
    /// closed at once.
    pub const MAX_CONNECTIONS: usize = 8;

    /// `crystal_capture_launcher_v1`.
    pub const LAUNCHER_VERSION: u32 = 1;
    pub const LAUNCHER_REQ_DESTROY: u16 = 0;
    pub const LAUNCHER_REQ_LAUNCH: u16 = 1;
    pub const LAUNCHER_REQUESTS: &[(u16, &str)] = &[
        (LAUNCHER_REQ_DESTROY, "destroy"),
        (LAUNCHER_REQ_LAUNCH, "launch"),
    ];
    pub const LAUNCHER_EVENTS: &[(u16, &str)] = &[];
}

/// The `right_alt_super` preference: whether Right Alt acts as Super for
/// Crystal's shortcuts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RightAlt {
    /// Only when no configured layout uses Right Alt as AltGr.
    #[default]
    Auto,
    On,
    Off,
}

impl RightAlt {
    /// The preference value (`auto`, `on`, `off`); anything else is `Auto`.
    pub fn from_preference(value: &str) -> Self {
        match value {
            "on" => Self::On,
            "off" => Self::Off,
            _ => Self::Auto,
        }
    }
}

fn apply_right_alt(hub: &mut InputHub) {
    hub.right_alt_plain = match hub.right_alt {
        RightAlt::On => false,
        RightAlt::Off => true,
        RightAlt::Auto => hub.right_alt_altgr,
    };
}

/// What the compositor starts `crystal-capture` for: the Print key, or a
/// `crystal_capture_launcher_v1.launch` from `crystal-capture` run without
/// the compositor's connection (a D-Bus activation, a menu, a terminal).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureLaunch {
    Screenshot,
    Record,
    Portal,
}

impl CaptureLaunch {
    pub const ALL: [Self; 3] = [Self::Screenshot, Self::Record, Self::Portal];

    /// The `launch` mode on the wire.
    pub const fn wire(self) -> u32 {
        match self {
            Self::Screenshot => 0,
            Self::Record => 1,
            Self::Portal => 2,
        }
    }

    pub fn from_wire(mode: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|launch| launch.wire() == mode)
    }

    /// The argument `crystal-capture` is started with.
    pub const fn arg(self) -> Option<&'static str> {
        match self {
            Self::Screenshot => None,
            Self::Record => Some("--record"),
            Self::Portal => Some("--portal"),
        }
    }
}

/// An AI connection session a `crystal_agent_launcher_v1` asked for: the AI
/// client's pipes and the name its program gave itself.
pub struct AgentLaunch {
    /// The launcher's client and object, told `ended` when it is over.
    pub client: u64,
    pub object: u32,
    pub input: crystal_sys::fd::OwnedFd,
    pub output: crystal_sys::fd::OwnedFd,
    /// For the prompt; chosen by the AI client's program (untrusted).
    pub requester: String,
}

/// A frame `crystal-capture` asked for: written to `fd` from offset 0 as
/// `[width: u32][height: u32]` then premultiplied ARGB pixels, little-endian.
pub struct CaptureRequest {
    pub client: u64,
    pub id: u32,
    /// [`capture_wire::FLAG_CHANGED_ONLY`]: answer `STATUS_UNCHANGED` without
    /// copying when nothing was drawn since this client's last frame.
    pub flags: u32,
    pub fd: OwnedFd,
}
/// `xdg_toplevel_tag_v1` tags longer than this are cut at a char boundary.
const MAX_TOPLEVEL_TAG: usize = 256;
/// Client IDs allocated to connections arriving through `wp_security_context_v1`
/// listeners (high bit range so they never collide with primary client IDs).
static NEXT_SANDBOX_CLIENT_ID: AtomicU64 = AtomicU64::new(1u64 << 48);

/// Sandbox identity attached to clients connecting over a `wp_security_context_v1`
/// listener (e.g. Flatpak).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecurityContext {
    pub sandbox_engine: Option<String>,
    pub app_id: Option<String>,
    pub instance_id: Option<String>,
}
/// `zwp_linux_dmabuf_v1` version 4 adds format feedback; 3 lists formats.
const LINUX_DMABUF_VERSION: u32 = 6;
/// Client dma-bufs are capped like SHM buffers.
const MAX_DMABUF_EXTENT: i32 = 16384;
/// Media key presses queued for the shell before older ones are dropped.
const MAX_MEDIA_KEYS: usize = 32;
/// Toplevel icons are kept at most this many pixels on a side (9 KiB).
pub const TOPLEVEL_ICON_PIXELS: u32 = 48;
/// The title bar draws toplevel icons at this size.
pub const TITLEBAR_ICON_PIXELS: u32 = 16;
/// Larger `xdg_toplevel_icon_v1` buffers are refused (`invalid_buffer`).
const MAX_TOPLEVEL_ICON_BUFFER: u32 = 1024;

/// Private Crystal protocol versions and opcode tables.
pub use crystal_wayland::protocol;

struct Keymap {
    format: u32,
    file: File,
    size: u32,
    /// `wl_keyboard.repeat_info`: keys per second and delay in ms.
    repeat: (i32, i32),
    /// Bumped on every change; keyboards resend when theirs is older.
    generation: u64,
}

/// Clients repeat keys themselves; this is the default rate and delay.
const DEFAULT_REPEAT: (i32, i32) = (25, 600);

/// A routed event and when it was routed, in microseconds on the
/// monotonic clock (the clock Wayland event times use).
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug))]
struct Timed {
    usec: u64,
    event: RoutedInput,
}

/// One client's routed events, oldest first.
#[derive(Default)]
#[cfg_attr(test, derive(Debug))]
struct InputQueue(VecDeque<Timed>);

impl InputQueue {
    /// Queues `event`, stamped now.
    fn push_back(&mut self, event: RoutedInput) {
        let usec = crystal_sys::time::monotonic().as_micros() as u64;
        self.0.push_back(Timed { usec, event });
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.0.len()
    }

    #[cfg(test)]
    fn iter(&self) -> impl DoubleEndedIterator<Item = &RoutedInput> {
        self.0.iter().map(|timed| &timed.event)
    }

    #[cfg(test)]
    fn front(&self) -> Option<&RoutedInput> {
        self.0.front().map(|timed| &timed.event)
    }
}

#[cfg(test)]
impl From<InputQueue> for Vec<RoutedInput> {
    fn from(queue: InputQueue) -> Self {
        queue.0.into_iter().map(|timed| timed.event).collect()
    }
}

/// Shows `image` as `client`'s pointer, with `hotspot` in logical pixels.
fn publish_cursor(hub: &mut InputHub, client: u64, image: CursorImage, hotspot: (i32, i32)) {
    let (pixels, width, height, scale) = image;
    hub.cursor_generation = hub.cursor_generation.wrapping_add(1);
    hub.client_cursor = Some((
        client,
        ClientCursor {
            pixels,
            width,
            height,
            scale,
            hotspot,
            generation: hub.cursor_generation,
        },
    ));
}

/// Now, as a Wayland event time in milliseconds.
fn now_msec() -> u32 {
    crystal_sys::time::monotonic().as_millis() as u32
}

impl Timed {
    /// The event time in milliseconds, as `wl_pointer` and `wl_keyboard`
    /// carry it (wrapping, as the protocol allows).
    fn msec(self) -> u32 {
        (self.usec / 1000) as u32
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug))]
enum RoutedInput {
    PointerEnter {
        surface: u32,
        x: f64,
        y: f64,
    },
    PointerLeave {
        surface: u32,
    },
    PointerMotion {
        x: f64,
        y: f64,
    },
    PointerButton {
        button: u32,
        pressed: bool,
    },
    PointerAxis {
        axis: u32,
        value: f64,
        source: ScrollSource,
        v120: i32,
        inverted: bool,
    },
    PointerAxisStop {
        axis: u32,
    },
    RelativePointerMotion {
        dx: f64,
        dy: f64,
        unaccel_dx: f64,
        unaccel_dy: f64,
    },
    /// The compositor ended the pointer constraints on `surface` (focus
    /// moved away, a shell panel or switcher opened).
    PointerUnconstrain {
        surface: u32,
    },
    /// The compositor moved the pointer within the focused surface
    /// (`wl_pointer.warp`, version 11), surface-local.
    PointerWarp {
        x: f64,
        y: f64,
    },
    /// A touchpad gesture on `surface`, which had the pointer when it
    /// began (`zwp_pointer_gestures_v1`).
    Gesture {
        gesture: crystal_sys::input::Gesture,
        surface: u32,
    },
    /// Touchscreen contacts on this client's `surface` (`wl_touch`),
    /// surface-local.
    TouchDown {
        id: i32,
        surface: u32,
        x: f64,
        y: f64,
    },
    TouchMotion {
        id: i32,
        surface: u32,
        x: f64,
        y: f64,
    },
    TouchUp {
        id: i32,
    },
    TouchFrame,
    TouchCancel,
    /// `wl_seat.capabilities` changed: a touchscreen came or went.
    SeatCapabilities,
    /// A drawing tablet or tool event.
    Tablet(tablet::Routed),
    KeyboardEnter {
        surface: u32,
    },
    KeyboardLeave {
        surface: u32,
    },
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
    Close {
        surface: u32,
    },
    /// `xdg_popup.popup_done`: the grab ended.
    PopupDone {
        popup: u32,
    },
    Configure {
        surface: u32,
        width: u32,
        height: u32,
    },
    WindowState {
        surface: u32,
        maximized: Option<bool>,
        fullscreen: Option<bool>,
    },
    /// A surface of the client moved onto or off a display.
    Outputs,
}

/// An interactive resize. Crystal picks the size and tells the client in
/// a configure; the client draws at that size and commits. One configure
/// is in flight at a time, so a fast drag sends the latest size once the
/// client caught up instead of a configure per pointer event.
/// `zwp_pointer_constraints_v1.lifetime.oneshot`.
const ONESHOT: u32 = 1;
/// `zwp_pointer_constraints_v1.lifetime.persistent`.
const PERSISTENT: u32 = 2;
/// A one-shot constraint that was active once and is now defunct.
const ONESHOT_SPENT: u32 = 0;

#[derive(Clone, Copy)]
struct ResizeDrag {
    client: u64,
    surface: u32,
    start_x: f64,
    start_y: f64,
    /// The content rectangle when the drag started.
    start: Rect,
    edges: ResizeEdges,
    /// Minimum logical content size (`max(MIN_CONTENT_*, set_min_size)`).
    min_size: (u32, u32),
    /// Maximum logical content size (`set_max_size`; zero: none).
    max_size: (u32, u32),
    /// The size the pointer asks for now.
    desired: (u32, u32),
    /// The size of the last configure sent.
    sent: (u32, u32),
    /// A configure was sent and the client has not committed since.
    in_flight: bool,
    /// Any configure was sent.
    configured: bool,
}

impl ResizeDrag {
    fn new(
        id: (u64, u32),
        pointer: (f64, f64),
        start: Rect,
        edges: ResizeEdges,
        (min_size, max_size): ((u32, u32), (u32, u32)),
    ) -> Self {
        Self {
            client: id.0,
            surface: id.1,
            start_x: pointer.0,
            start_y: pointer.1,
            start,
            edges,
            min_size: (
                min_size.0.max(wm::MIN_CONTENT_WIDTH),
                min_size.1.max(wm::MIN_CONTENT_HEIGHT),
            ),
            max_size,
            desired: (start.width, start.height),
            sent: (start.width, start.height),
            in_flight: false,
            configured: false,
        }
    }

    /// The content size for the pointer at `(x, y)`, kept at least the
    /// minimum window size.
    fn size_at(&self, x: f64, y: f64) -> (u32, u32) {
        let dx = (x - self.start_x).round() as i32;
        let dy = (y - self.start_y).round() as i32;
        let mut width = self.start.width as i32;
        let mut height = self.start.height as i32;
        if self.edges.left {
            width -= dx;
        } else if self.edges.right {
            width += dx;
        }
        if self.edges.top {
            height -= dy;
        } else if self.edges.bottom {
            height += dy;
        }
        let limit = |value: i32, min: u32, max: u32| {
            let value = if max > 0 {
                value.min(max as i32)
            } else {
                value
            };
            value.max(min as i32) as u32
        };
        (
            limit(width, self.min_size.0, self.max_size.0),
            limit(height, self.min_size.1, self.max_size.1),
        )
    }

    /// The edges that stay put while the window changes size.
    fn anchor(&self) -> ResizeAnchor {
        ResizeAnchor {
            client: self.client,
            surface: self.surface,
            right: self
                .edges
                .left
                .then_some(self.start.x + self.start.width as i32),
            bottom: self
                .edges
                .top
                .then_some(self.start.y + self.start.height as i32),
        }
    }
}

/// Keeps the far edge of a window resized from its left or top in place:
/// each commit at a new size moves the window so that edge stays where it
/// was. It outlives the drag until the client answers the last configure.
#[derive(Clone, Copy)]
struct ResizeAnchor {
    client: u64,
    surface: u32,
    /// Content right edge, when resizing from the left.
    right: Option<i32>,
    /// Content bottom edge, when resizing from the top.
    bottom: Option<i32>,
}

#[derive(Clone, Copy)]
struct MoveDrag {
    client: u64,
    surface: u32,
    offset_x: f64,
    offset_y: f64,
    start_x: f64,
    start_y: f64,
    moved: bool,
    snap_target: Option<SnapTarget>,
}

/// A finger or tablet tool a client was told went down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Contact {
    Touch(i32),
    Tool(u64),
}

/// A finger down on a window whose client takes touch.
#[derive(Clone, Copy, Debug)]
struct TouchPoint {
    client: u64,
    surface: u32,
    /// The surface's origin when the finger landed (logical).
    origin: (i32, i32),
    /// Where the finger is now (logical).
    at: (f64, f64),
}

/// What a sync from the surface list into the WM depends on: the list's
/// and the WM's generations and the keyboard focus.
type WmSyncKey = (u64, u64, Option<(u64, u32)>);

/// Every surface's snapshot, counting its changes.
type SurfaceList = Tracked<Vec<SurfaceSnapshot>>;

/// An active swipe on the phone home bar, driven by a native touch contact
/// (`touch_id: Some(id)`) or pointer fallback (`touch_id: None`).
#[derive(Clone, Copy, Debug)]
struct HomeSwipe {
    touch_id: Option<i32>,
    start_x: f64,
    start_y: f64,
    x: f64,
    y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwipeAxis {
    Horizontal,
    Vertical,
}

/// An active compositor-intercepted 3- or 4-finger touchpad swipe.
#[derive(Clone, Copy, Debug)]
struct TouchpadSwipe {
    dx: f64,
    dy: f64,
    axis: Option<SwipeAxis>,
}

/// Whether logical `y` lies inside the active phone home bar strip.
fn home_bar_at(hub: &InputHub, output: (u32, u32), y: f64) -> bool {
    hub.active_panel.is_none()
        && hub.wm.is_phone()
        && hub.switcher.is_none()
        && y >= f64::from(output.1.saturating_sub(Theme::PHONE_HOME_BAR_HEIGHT))
        && hub
            .wm
            .phone_front()
            .and_then(|id| hub.wm.window(id))
            .is_some_and(|w| !w.fullscreen)
}

#[derive(Default)]
struct InputHub {
    queues: HashMap<u64, InputQueue>,
    client_pids: HashMap<u64, u32>,
    pointer_focus: Option<(u64, u32)>,
    keyboard_focus: Option<(u64, u32)>,
    dragging: Option<MoveDrag>,
    swap_dragging: Option<(u64, u32)>,
    resizing: Option<ResizeDrag>,
    resize_anchor: Option<ResizeAnchor>,
    /// The resize border under the pointer, which picks the cursor.
    resize_hover: Option<ResizeEdges>,
    pressed_decoration: Option<(u64, u32, DecorationControl)>,
    last_titlebar_click: Option<(u64, u32, Instant, f64, f64)>,
    active_workspace: u8,
    super_down: bool,
    /// Right Alt (evdev 100) stays Alt (or AltGr) instead of acting as
    /// Super ([`RightAlt`], Refract › Keyboard).
    right_alt_plain: bool,
    /// The `right_alt_super` preference.
    right_alt: RightAlt,
    /// Right Alt is AltGr in the configured layouts.
    right_alt_altgr: bool,
    shift_down: bool,
    ctrl_down: bool,
    alt_down: bool,
    /// The lock screen has the keyboard and pointer: no client has either.
    /// Focus changes meanwhile are stored and take effect at unlock.
    session_locked: bool,
    /// Keys and buttons physically down (one evdev number space), also
    /// those pressed into the lock screen.
    held_keys: HashSet<u32>,
    /// Those that were down at unlock. Their press went elsewhere, so
    /// nobody hears of their repeats and release.
    stale_keys: HashSet<u32>,
    /// Buttons whose press a client got and whose release it did not.
    client_buttons: Vec<(u64, u32)>,
    pointer_x: f64,
    pointer_y: f64,
    /// The shell surface that takes the keyboard while a panel such as
    /// Start is open (Super shortcuts stay with the compositor).
    keyboard_grab: Option<(u64, u32)>,
    terminal_requested: bool,
    files_requested: bool,
    browser_requested: bool,
    /// `crystal-capture` launches asked for (Print, or the launcher
    /// global), by [`CaptureLaunch::wire`].
    capture_launches: [bool; 3],
    active_panel: Option<u32>,
    panel_requests: VecDeque<u32>,
    /// Volume, microphone, and backlight key presses for the shell.
    media_keys: VecDeque<u32>,
    window_menu_requests: VecDeque<(u64, u32, i32, i32)>,
    /// Popups holding an `xdg_popup.grab`, bottom first: client, popup
    /// object, popup surface. All belong to one client.
    popup_grabs: Vec<(u64, u32, u32)>,
    /// A button whose press dismissed the popups; its release is dropped.
    popup_dismiss_button: Option<u32>,
    /// Windows last told they are suspended (hidden).
    suspended: HashSet<(u64, u32)>,
    reserved_bottom: u32,
    reserved_top: u32,
    /// Where every display shows the desktop (logical), the primary first;
    /// empty until the compositor lays them out.
    head_areas: Vec<Rect>,
    /// The displays each surface overlaps, as bits of indices into
    /// `head_areas`; kept only while there is more than one display.
    surface_heads: HashMap<(u64, u32), u64>,
    shell_ready: bool,
    /// Super is down and nothing else was pressed since: releasing it
    /// toggles the start menu.
    super_tap: bool,
    logout_requested: bool,
    lock_requested: bool,
    restore_positions: HashMap<(u64, u32), (i32, i32)>,
    /// Counts its changes, so [`sync_surfaces_into_wm_if_changed`] can skip
    /// a sync nothing needs.
    wm: Tracked<WindowManager>,
    /// The surface-list and WM generations and the keyboard focus at the
    /// last sync from the surface list into the WM.
    wm_synced: Option<WmSyncKey>,
    /// The phone app switcher while it is open.
    switcher: Option<Switcher>,
    /// The desktop `Alt+Tab` switcher while Alt is held.
    alt_tab: Option<AltTab>,
    /// The desktop overview (`Super+Tab`) while it is open.
    overview: Option<Overview>,
    /// The window that had the keyboard when a view opened; it gets it
    /// back when the view closes without picking a window.
    view_focus: Option<(u64, u32)>,
    /// The configured keyboard layout `[layout, variant, options, model]`,
    /// so the overview's search reads the characters on the keys.
    xkb_names: [String; 4],
    /// Built on the first key typed into the overview search and dropped
    /// when the overview closes.
    search_xkb: Option<crystal_sys::xkb::State>,
    /// Active swipe on the phone home bar (native touch or pointer).
    home_swipe: Option<HomeSwipe>,
    /// Active native touch contact driving the phone app switcher.
    switcher_touch: Option<i32>,
    /// Active 3- or 4-finger compositor touchpad swipe.
    touchpad_swipe: Option<TouchpadSwipe>,
    /// Last locked modifiers (Caps Lock / Num Lock) for synthetic paste.
    locked_modifiers: u32,
    /// Last depressed and latched modifiers (re-sent on per-window layout switches).
    depressed_modifiers: u32,
    latched_modifiers: u32,
    /// Number of layout groups compiled into the active XKB keymap (`>= 1`).
    num_layouts: u32,
    /// Currently active XKB layout group.
    current_group: u32,
    /// Remember and restore the active XKB layout group per focused window.
    per_window_layout: bool,
    /// Saved XKB layout group per `(client_id, surface_id)`.
    window_layouts: HashMap<(u64, u32), u32>,
    /// Layout group switch requested by `Super+Space` or per-window focus change,
    /// consumed by the compositor main loop and applied to the backend.
    pending_group_change: Option<u32>,
    /// Client-requested cursor shape (`wp_cursor_shape_device_v1.set_shape`).
    client_cursor_shape: Option<(u64, CursorShape)>,
    /// The surface a client set as its pointer image, with the hotspot.
    cursor_surface: Option<(u64, u32, (i32, i32))>,
    /// That surface's committed image.
    client_cursor: Option<(u64, ClientCursor)>,
    /// Bumped for every new client pointer image.
    cursor_generation: u64,
    /// Active `zwp_idle_inhibitor_v1` objects: `(client_id, inhibitor_id, surface_id)`.
    idle_inhibitors: Vec<(u64, u32, u32)>,
    /// Active XDG portal `Inhibit` idle/suspend inhibition reported by `crystal-shell`.
    portal_inhibited: bool,
    /// Pending frame requests from `crystal-capture`.
    capture_requests: VecDeque<CaptureRequest>,
    /// What the shell last let the lock screen show `(media, lines)`, until
    /// the main loop takes it.
    lock_info: Option<(String, String)>,
    /// Completed frames `(client, id, width, height, status)` to tell
    /// `crystal-capture` about.
    capture_results: VecDeque<(u64, u32, u32, u32, u32)>,
    /// AI connection sessions asked for, until the main loop takes them.
    agent_launches: VecDeque<AgentLaunch>,
    /// The agent's `drag`, from its request until the main loop finished it
    /// (taken out of the `Option` only by [`InnerServer::agent_drag_done`]).
    agent_drag: Option<agent_input::AgentDrag>,
    /// The main loop took [`Self::agent_drag`] and runs it.
    agent_drag_taken: bool,
    /// `crystal_agent_launcher_v1.ended` to send: `(client, object, reason)`.
    agent_ended: VecDeque<(u64, u32, u32)>,
    /// Launchers that went away: `(client, object)`, the object
    /// `u32::MAX` when the whole client disconnected.
    agent_launchers_gone: Vec<(u64, u32)>,
    /// The shell asked to end every AI connection session.
    end_agent_sessions: bool,
    /// Registered XDG portal `GlobalShortcuts`: `(id, mods, evdev_key)`.
    portal_shortcuts: Vec<(u32, u32, u32)>,
    /// Portal shortcut IDs currently held down.
    active_portal_shortcuts: HashSet<u32>,
    /// Triggered portal shortcut events `(id, pressed)` to deliver to `crystal-shell`.
    shortcut_events: VecDeque<(u32, u32)>,
    /// The latest `xdg_system_bell_v1.ring` `(client_id, surface_id or 0)`
    /// not yet sent to `crystal-shell`.
    system_bell: Option<(u64, u32)>,
    /// The answer to the shell's last `lock` request, not yet sent.
    lock_shown: Option<bool>,
    /// Bells also flash the screen (Refract › Accessibility).
    visual_bell: bool,
    /// A bell rang that the main loop has not flashed yet.
    bell_flash: bool,
    /// Magnifier steps asked for and not yet taken (positive: in).
    zoom_steps: i32,
    /// A screen reader is listening ([`a11y::A11yHub::reader_listening`]),
    /// so Super+Alt keys are its commands and never reach apps.
    reader_listening: bool,
    /// Screen reader commands not yet handed to the broker.
    reader_commands: VecDeque<u32>,
    /// Reader keys held down: their release is kept from apps too.
    reader_keys: HashSet<u32>,
    /// The screen reader shortcut was pressed (the main loop flips
    /// `accessibility.screen_reader`).
    screen_reader_toggle: bool,
    /// Surfaces inhibiting compositor keyboard shortcuts: `(client_id, surface_id)`.
    shortcut_inhibitors: HashSet<(u64, u32)>,
    /// Active pointer lock (`zwp_locked_pointer_v1`): `(client_id, surface_id)`.
    pointer_lock: Option<(u64, u32)>,
    /// The surface confining the pointer, and to where.
    pointer_confine: Option<constraints::Confinement>,
    /// Where an ended lock's cursor position hint puts the pointer, for the
    /// backend to move it (logical output coordinates).
    pointer_warp: Option<(f64, f64)>,
    /// `xdg_activation_v1` tokens issued in answer to the user's input,
    /// with when: only these may take the focus.
    activation_tokens: HashMap<String, Instant>,
    /// The surface a touchpad gesture began on, until it ends.
    gesture_target: Option<(u64, u32)>,
    /// A touchscreen is attached: seats offer `wl_touch`.
    touch_available: bool,
    /// Clients holding `wl_touch` objects, with how many. Touches on
    /// anyone else become pointer clicks.
    touch_clients: HashMap<u64, u32>,
    /// Contacts down on a touch client: its window and where it is.
    touch_points: HashMap<i32, TouchPoint>,
    /// The finger or pen tip moving or resizing a window for its client
    /// (`xdg_toplevel.move` / `resize` named its down): its motion drives
    /// the drag and lifting it ends the drag.
    contact_drag: Option<Contact>,
    /// Clients whose touch points changed since the last `wl_touch.frame`.
    touch_dirty: Vec<u64>,
    /// Drawing tablets and the tools in range.
    tablets: tablet::Hub,
    /// Toplevels exported through `xdg-foreign`, by handle.
    foreign: foreign::Exports,
    /// Windows that asked for the focus without such a token: the taskbar
    /// marks them until they get it.
    attention: HashSet<(u64, u32)>,
    /// Pending maximize-button hover deadline for opening the Snap Layouts popover.
    snap_hover: Option<(wm::WindowId, Rect, Instant)>,
    /// Open Windows 11-style Snap Layouts popover.
    snap_popup: Option<wm::SnapLayoutPopup>,
    /// Configured window rules from `config.json`.
    window_rules: Vec<crystal_config::WindowRule>,
    /// Per-window opacity multiplier applied by a matching `WindowRule`.
    rule_opacity: HashMap<wm::WindowId, u32>,
    /// Configured hot corner actions from `config.json`.
    hot_corners: crystal_config::HotCorners,
    /// Whether each corner `[TL, TR, BL, BR]` is currently armed (false while pointer remains inside).
    hot_corner_armed: [bool; 4],
    /// Custom keyboard shortcut overrides from `config.json`.
    shortcuts: std::collections::BTreeMap<String, String>,
    /// Whether window positions and workspaces are saved/restored across logout.
    session_restore: bool,
    /// Persisted window session store (`xx_session_manager_v1` + fallback).
    session_store: crate::session::SessionStore,
    /// Counter for session ids when there is no randomness.
    next_session_id: u64,
    /// The client holding each session now (bounded).
    session_owners: HashMap<String, u64>,
    /// Active `(session_id, toplevel_name)` bindings for open windows.
    session_bindings: HashMap<wm::WindowId, (String, String)>,
    /// Restored window placement queued by `xx_session_v1.restore_toplevel` before first commit.
    pending_session_restore: HashMap<wm::WindowId, crate::session::SavedWindow>,
    /// Known `xdg_toplevel_tag_v1` tags per open window (for saving on logout).
    window_tags: HashMap<wm::WindowId, String>,
    /// Text inputs and `crystal-ime` (see [`input_method`]).
    ime: input_method::ImeHub,
}

/// Panel requests queued for the shell before newer ones are dropped. The
/// shell drains them on every pass, so this is only reached while it hangs.
const MAX_PANEL_REQUESTS: usize = 16;
/// Window menu requests queued for the shell before newer ones are dropped.
/// They come from `xdg_toplevel.show_window_menu`, which a client sends.
const MAX_WINDOW_MENU_REQUESTS: usize = 4;
/// Capture results held for `crystal-capture` clients. Live clients take
/// theirs at once, so only results for a client that left can pile up.
const MAX_CAPTURE_RESULTS: usize = 16;

impl InputHub {
    /// Queues a panel for the shell to open or close, up to
    /// [`MAX_PANEL_REQUESTS`].
    fn request_panel(&mut self, panel: u32) {
        if self.panel_requests.len() < MAX_PANEL_REQUESTS {
            self.panel_requests.push_back(panel);
        }
    }

    /// Queues a window menu `(client, surface, x, y)` for the shell, up to
    /// [`MAX_WINDOW_MENU_REQUESTS`].
    fn request_window_menu(&mut self, request: (u64, u32, i32, i32)) {
        if self.window_menu_requests.len() < MAX_WINDOW_MENU_REQUESTS {
            self.window_menu_requests.push_back(request);
        }
    }
}

const MAX_CLIPBOARD_HISTORY: usize = 25;
/// The MIME type password managers offer beside a copied secret (KDE's
/// convention, used by KeePassXC and others).
const PASSWORD_MANAGER_HINT: &str = "x-kde-passwordManagerHint";
/// How long a copied secret stays on the clipboard when its app does not
/// clear it first.
const SECRET_CLIPBOARD_LIFETIME: Duration = Duration::from_secs(45);
/// Process ancestors searched when a client without focus sets the clipboard.
const MAX_PROCESS_DEPTH: usize = 32;
const MAX_CLIPBOARD_ENTRY_BYTES: usize = 256 * 1024;
/// Largest copied image kept (PNG bytes).
const MAX_CLIPBOARD_IMAGE_BYTES: usize = 8 * 1024 * 1024;
/// Images kept in the history, pinned ones included; older unpinned
/// images go first.
const MAX_CLIPBOARD_IMAGES: usize = 4;
/// Side of an image entry's thumbnail, in pixels.
const CLIPBOARD_THUMB: u32 = 96;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceSnapshot {
    pub client_id: u64,
    pub surface_id: u32,
    pub width: u32,
    pub height: u32,
    pub buffer_size: (u32, u32),
    pub pixels: Arc<[u32]>,
    pub title: String,
    pub app_id: String,
    pub maximized: bool,
    pub fullscreen: bool,
    pub tiled: bool,
    pub floating: bool,
    pub focused: bool,
    pub decoration_hover: Option<DecorationControl>,
    /// Drawn without a title bar or radius (phone layout).
    pub flat: bool,
    /// Drawn scaled to its rectangle (the phone app following a home bar
    /// swipe) instead of cropped.
    pub scaled: bool,
    pub x: i32,
    pub y: i32,
    pub workspace: u8,
    pub minimized: bool,
    pub kind: SurfaceKind,
    pub argb: bool,
    pub glass_regions: Arc<[GlassRegion]>,
    pub history: DamageHistory,
    /// The committed buffer when it is a client dmabuf (GPU renderer only).
    pub dmabuf: Option<Arc<ClientBuffer>>,
    /// Where the window geometry starts in the client's buffer. SHM
    /// contents are already cropped to it (always zero); a dma-buf is
    /// sampled from here.
    pub source_offset: (u32, u32),
    /// How a dma-buf is turned to show it (`set_buffer_transform`); SHM
    /// contents are turned on commit (always normal).
    pub buffer_transform: crate::desktop::BufferTransform,
    /// The part of the surface `pixels` holds, when it is trimmed to what
    /// the client drew (the desktop-icon layer); the rest is transparent.
    /// `None`: `pixels` is the whole surface.
    pub pixel_bounds: Option<Rect>,
    /// What `pixels` held, packed since the window went idle or patched
    /// while it scrolls; `pixels` is empty then.
    pub packed: Option<HeldPixels>,
    /// The client draws its own title bar and borders: Crystal adds no
    /// frame, and its content rectangle is the whole window.
    pub client_decorated: bool,
    /// The toplevel's own icon (`xdg_toplevel_icon_v1`).
    pub icon: Option<Arc<WindowIcon>>,
    /// `wl_surface.set_input_region` relative to `(x, y)`; `None` takes
    /// input everywhere. Firefox gives its content subsurface an empty
    /// region so clicks reach the GTK window under it.
    pub input_region: Option<InputRegion>,
    /// The committed `wp_color_management_surface_v1` description;
    /// `None` is sRGB.
    pub color: Option<crate::desktop::SurfaceColor>,
    /// The committed `wp_alpha_modifier_surface_v1` multiplier
    /// (`u32::MAX`: opaque, the default).
    pub alpha_multiplier: u32,
    /// Committed `wp_content_type_v1` and `wp_tearing_control_v1` state.
    pub hints: crate::desktop::PresentationHints,
    /// Instantaneous elastic deformation when desktop jelly windows are enabled.
    pub jelly: crate::jelly::JellyWarp,
    /// For a subsurface: the window it belongs to. It moves, stacks, and
    /// hides with that window.
    pub anchor: Option<SubsurfaceAnchor>,
}

impl SurfaceSnapshot {
    /// The surface's pixels as held: packed when the window is idle.
    pub fn held_pixels(&self) -> HeldPixels {
        self.packed
            .clone()
            .unwrap_or_else(|| HeldPixels::Whole(Arc::clone(&self.pixels)))
    }
}

/// Where a subsurface sits on the surface at the root of its tree (a
/// window, popup, or shell surface of the same client).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubsurfaceAnchor {
    pub root: u32,
    /// From the root's `(x, y)`.
    pub offset: (i32, i32),
    /// Its place in the tree's stack, counted from the root (negative:
    /// below it, `wl_subsurface.place_below`).
    pub z: i32,
}

/// Rectangles `(x, y, width, height)` a surface takes input in.
pub type InputRegion = Arc<[(i32, i32, u32, u32)]>;

#[derive(Clone)]
struct ThemeHub {
    global: ThemeWire,
    surfaces: HashMap<(u64, u32), ThemeWire>,
    /// The output uses the phone layout; apps get `Compact`.
    compact: bool,
    /// Coarse wallpaper luminance grid sent to the desktop client only when
    /// the wallpaper changes.
    wallpaper_luma: Option<(u32, u32, Arc<[u8]>)>,
    wallpaper_luma_generation: u64,
}

impl Default for ThemeHub {
    fn default() -> Self {
        Self {
            global: ThemeWire::from_tokens(&Tokens::default()),
            surfaces: HashMap::new(),
            compact: false,
            wallpaper_luma: None,
            wallpaper_luma_generation: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SurfaceKind {
    Wallpaper,
    Desktop,
    Application,
    Subsurface,
    Popup,
    Panel,
    TrayPopup,
    Notification,
    Overlay,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    pub client_id: u64,
    pub surface_id: u32,
    pub title: String,
    pub app_id: String,
    pub workspace: u8,
    pub minimized: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub floating: bool,
    pub always_on_top: bool,
    pub pip: bool,
    pub pid: u32,
    /// The toplevel's own icon, shown in the taskbar.
    pub icon: Option<Arc<WindowIcon>>,
    /// It asked for the focus without the user's say-so
    /// (`xdg_activation_v1` without a valid token).
    pub attention: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowAction {
    Activate,
    Minimize,
    Close,
    MoveToWorkspace(u8),
    Maximize(bool),
    Fullscreen(bool),
    SetFloating(bool),
}

pub struct InnerServer {
    bell: Arc<Bell>,
    stop_waker: Arc<Waker>,
    path: PathBuf,
    display_name: String,
    surfaces: Arc<Mutex<SurfaceList>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    presentation: Arc<AtomicU64>,
    /// When the latest frame was presented, in nanoseconds on
    /// `crystal_sys::time::monotonic` (the `wp_presentation` clock).
    keymap: Arc<Mutex<Option<Keymap>>>,
    /// Key repeat for keymaps set later (see `set_repeat_info`).
    repeat: Mutex<(i32, i32)>,
    output_size: Arc<AtomicU64>,
    physical_output_size: Arc<AtomicU64>,
    output_scale_120: Arc<AtomicU32>,
    input: Arc<Mutex<InputHub>>,
    clipboard: Arc<Mutex<ClipboardHub>>,
    theme: Arc<Mutex<ThemeHub>>,
    protocol_errors: Arc<AtomicU64>,
    gpu: GpuShared,
    a11y: SharedHub,
    sandbox: Arc<SandboxListeners>,
    pending_clients: Arc<PendingClients>,
    /// The private AT-SPI bus socket's path, once opened.
    atspi_bus: Mutex<Option<PathBuf>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DebugState {
    pub surface_count: usize,
    pub focused_window: String,
    pub workspace: u8,
    pub protocol_errors: u64,
}

impl InnerServer {
    pub fn start(runtime_dir: &Path) -> io::Result<Self> {
        let display_name = format!("crystal-wayland-{}", std::process::id());
        let path = runtime_dir.join(&display_name);
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;
        let surfaces = Arc::new(Mutex::new(SurfaceList::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let presentation = Arc::new(AtomicU64::new(0));
        let keymap = Arc::new(Mutex::new(None));
        let output_size = Arc::new(AtomicU64::new((1280u64 << 32) | 720));
        let physical_output_size = Arc::new(AtomicU64::new((1280u64 << 32) | 720));
        let output_scale_120 = Arc::new(AtomicU32::new(120));
        let input = Arc::new(Mutex::new(InputHub::default()));
        let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
        let theme = Arc::new(Mutex::new(ThemeHub::default()));
        let protocol_errors = Arc::new(AtomicU64::new(0));
        let gpu = GpuShared::default();
        let a11y_hub: SharedHub = Arc::new(Mutex::new(A11yHub::new(SHELL_CLIENT)));
        let bell = Arc::new(Bell::with_compositor()?);
        let stop_waker = Arc::new(Waker::new()?);
        let sandbox = Arc::new(SandboxListeners::new()?);
        let pending_clients = Arc::new(PendingClients::default());
        let accept_shared = ClientShared {
            bell: Arc::clone(&bell),
            surfaces: Arc::clone(&surfaces),
            presentation: Arc::clone(&presentation),
            keymap: Arc::clone(&keymap),
            output_size: Arc::clone(&output_size),
            physical_output_size: Arc::clone(&physical_output_size),
            output_scale_120: Arc::clone(&output_scale_120),
            input: Arc::clone(&input),
            clipboard: Arc::clone(&clipboard),
            theme: Arc::clone(&theme),
            gpu: gpu.clone(),
            a11y: Arc::clone(&a11y_hub),
            sandbox: Arc::clone(&sandbox),
            pending_clients: Arc::clone(&pending_clients),
        };
        let thread_stop = Arc::clone(&stop);
        let thread_stop_waker = Arc::clone(&stop_waker);
        let thread_protocol_errors = Arc::clone(&protocol_errors);
        let thread = std::thread::spawn(move || {
            run_accept_loop(
                listener,
                &thread_stop,
                &thread_stop_waker,
                accept_shared,
                thread_protocol_errors,
            );
        });
        Ok(Self {
            bell,
            stop_waker,
            path,
            display_name,
            surfaces,
            stop,
            thread: Some(thread),
            presentation,
            keymap,
            repeat: Mutex::new(DEFAULT_REPEAT),
            output_size,
            physical_output_size,
            output_scale_120,
            input,
            clipboard,
            theme,
            protocol_errors,
            gpu,
            a11y: a11y_hub,
            sandbox,
            pending_clients,
            atspi_bus: Mutex::new(None),
        })
    }

    /// Opens the session's private AT-SPI bus socket beside the Wayland
    /// socket. Nothing answers on it until `crystal-atspi` connects (it is
    /// handed the socket as `bus_socket`), so call it only when the bridge
    /// will run, and before any app starts: apps find the bus through
    /// [`Self::atspi_bus_address`] (`AT_SPI_BUS_ADDRESS`).
    pub fn open_atspi_bus(&self) -> io::Result<()> {
        let mut bus = self.atspi_bus.locked();
        if bus.is_some() {
            return Ok(());
        }
        let mut name = self.path.clone().into_os_string();
        name.push("-atspi");
        let path = PathBuf::from(name);
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        self.a11y
            .locked()
            .set_bus_socket(crystal_sys::fd::OwnedFd::from(listener));
        *bus = Some(path);
        Ok(())
    }

    /// `AT_SPI_BUS_ADDRESS` for apps, once [`Self::open_atspi_bus`] ran.
    pub fn atspi_bus_address(&self) -> Option<String> {
        self.atspi_bus
            .locked()
            .as_ref()
            .map(|path| format!("unix:path={}", path.display()))
    }

    /// Attaches the connection the compositor made for `crystal-atspi`, the
    /// only one offered `crystal_a11y_bridge_v1`. It replaces an earlier
    /// bridge.
    pub fn attach_atspi_bridge(&self, stream: UnixStream) {
        let client_id = a11y::next_bridge_client_id();
        self.a11y.locked().bridge_attached(client_id);
        self.enqueue_client(stream, client_id, false, "AT-SPI bridge");
    }

    /// Offers `zwp_linux_dmabuf_v1` to clients that bind from now on:
    /// buffers on `main_device` (a `dev_t`) in the given format and
    /// modifier pairs. Only a renderer that can import them calls this.
    /// Fullscreen windows are asked for one of the `scanout` pairs.
    /// Explicit sync uses `syncobj` (the backend's own DRM descriptor) when
    /// given, so no further node is opened; otherwise `main_device`'s.
    pub fn enable_dmabuf(
        &self,
        main_device: u64,
        formats: &[(u32, u64)],
        scanout: &[(u32, u64)],
        syncobj: Option<crystal_sys::drm::SyncobjDevice>,
    ) -> io::Result<()> {
        let mut table = crystal_sys::shm::memfd("crystal-dmabuf-formats")?;
        let mut bytes = Vec::with_capacity(formats.len() * 16);
        for &(format, modifier) in formats {
            bytes.extend_from_slice(&format.to_ne_bytes());
            bytes.extend_from_slice(&0u32.to_ne_bytes());
            bytes.extend_from_slice(&modifier.to_ne_bytes());
        }
        io::Write::write_all(&mut table, &bytes)?;
        let syncobj = syncobj
            .or_else(|| crystal_sys::drm::SyncobjDevice::open_device(main_device).ok())
            .map(Arc::new);
        *self.gpu.dmabuf.locked() = Some(Arc::new(DmabufSupport {
            main_device,
            formats: formats.to_vec(),
            scanout: (0u16..)
                .zip(formats)
                .filter(|(_, pair)| scanout.contains(pair))
                .map(|(index, _)| index)
                .collect(),
            table,
            syncobj,
        }));
        Ok(())
    }
    /// Stops offering `zwp_linux_dmabuf_v1` (the renderer fell back to
    /// software). Buffers already shared show their fallback colour.
    pub fn disable_dmabuf(&self) {
        *self.gpu.dmabuf.locked() = None;
    }
    pub fn dmabuf_enabled(&self) -> bool {
        self.gpu.dmabuf.locked().is_some()
    }
    /// Counts buffer replacements. Read it before taking the snapshots a
    /// frame is drawn from, and pass it to [`Self::release_buffers`] once
    /// no frame drawn from older snapshots is still being rendered.
    pub fn buffer_generation(&self) -> u64 {
        self.gpu.replaced.load(Ordering::Acquire)
    }
    /// Returns to their clients the dma-bufs replaced up to `generation`.
    pub fn release_buffers(&self, generation: u64) {
        if self.gpu.released.fetch_max(generation, Ordering::AcqRel) < generation {
            self.bell.ring_frame_waiters();
        }
    }

    /// Drops the CPU-side pixel buffer of `(client_id, surface_id)` when it
    /// is still at `commit` (used after a GPU backend uploads the wallpaper).
    pub fn release_uploaded_pixels(&self, client_id: u64, surface_id: u32, commit: u64) {
        let mut surfaces = self.surfaces.locked();
        if let Some(surface) = surfaces
            .iter_mut()
            .find(|s| s.client_id == client_id && s.surface_id == surface_id)
            && surface.history.commit == commit
            && !surface.pixels.is_empty()
        {
            surface.pixels = Arc::from([]);
        }
    }

    /// Makes a window's pixels whole for a renderer that needs them so, and
    /// keeps them until the window draws again. Returns them unless the
    /// window has moved on from `commit`.
    pub fn unpack_window(&self, id: (u64, u32), commit: u64) -> Option<Arc<[u32]>> {
        let mut surfaces = self.surfaces.locked();
        let surface = surfaces
            .iter_mut()
            .find(|s| (s.client_id, s.surface_id) == id && s.history.commit == commit)?;
        if let Some(packed) = surface.packed.take() {
            surface.pixels = packed.whole();
        }
        Some(Arc::clone(&surface.pixels))
    }

    pub fn display_name(&self) -> &str {
        &self.display_name
    }
    /// Attaches an already-authenticated shell connection. Unlike clients on
    /// the public socket, this peer is allowed to discover `crystal_shell_v1`.
    pub fn attach_shell(&self, stream: UnixStream) {
        self.attach_shell_peer(stream, SHELL_CLIENT);
    }

    pub fn attach_desktop(&self, stream: UnixStream) {
        self.attach_shell_peer(stream, DESKTOP_CLIENT);
    }

    fn attach_shell_peer(&self, stream: UnixStream, client_id: u64) {
        self.enqueue_client(stream, client_id, true, "trusted shell");
    }

    fn enqueue_client(
        &self,
        stream: UnixStream,
        client_id: u64,
        trusted_shell: bool,
        label: &'static str,
    ) {
        self.pending_clients.push(PendingClient {
            stream,
            client_id,
            trusted_shell,
            security_context: None,
            label,
            capture_guard: None,
        });
        self.bell.ring_server();
    }
    /// Attaches a consumer connection the compositor created for a consumer
    /// it spawned (I1). Only this connection is offered
    /// `crystal_a11y_consumer_v1`, and `kind` is fixed here: the consumer's
    /// `hello` must repeat it.
    pub fn attach_a11y_consumer(&self, stream: UnixStream, kind: ConsumerKind) {
        let client_id = self.a11y.locked().register_consumer(kind);
        self.serve_consumer(stream, client_id, kind);
    }

    /// Attaches the connection made for the `crystal-agent` of one AI
    /// connection session. It sees nothing until the person answers its
    /// `request_access`, and gets the AI client's pipes as `transport`.
    /// Returns its client id, for [`Self::close_a11y_consumer`].
    pub fn attach_agent_session(
        &self,
        stream: UnixStream,
        session: u32,
        requester: String,
        transport: (crystal_sys::fd::OwnedFd, crystal_sys::fd::OwnedFd),
    ) -> u64 {
        let client_id = {
            let mut hub = self.a11y.locked();
            let id = hub.register_consumer(ConsumerKind::Agent);
            hub.set_session(id, session, requester, transport);
            id
        };
        self.serve_consumer(stream, client_id, ConsumerKind::Agent);
        client_id
    }

    /// `--dev-allow-agent`: AI connection sessions get what they ask for
    /// without the prompt. Not compiled into release builds.
    #[cfg(debug_assertions)]
    pub fn allow_agents_unasked(&self) {
        self.a11y.locked().unasked = true;
    }

    /// Disconnects one consumer now (its session ended).
    pub fn close_a11y_consumer(&self, client: u64) {
        let wake = {
            let mut hub = self.a11y.locked();
            hub.close_consumer(client);
            hub.take_wake()
        };
        for client in wake {
            self.bell.ring(client);
        }
    }

    fn serve_consumer(&self, stream: UnixStream, client_id: u64, kind: ConsumerKind) {
        let label = match kind {
            ConsumerKind::ScreenReader => "screen-reader consumer",
            ConsumerKind::Agent => "agent consumer",
        };
        self.enqueue_client(stream, client_id, false, label);
    }

    /// Attaches the connection the compositor made for `crystal-ime`, the
    /// only one offered `zwp_input_method_manager_v2` and
    /// `zwp_virtual_keyboard_manager_v1`.
    pub fn attach_input_method(&self, stream: UnixStream) {
        let client_id = input_method::next_ime_client_id();
        self.enqueue_client(stream, client_id, false, "input method");
    }

    /// Attaches the connection the compositor made for a `crystal-capture`
    /// it started, the only kind offered `crystal_capture_v1`. Refused (the
    /// stream is dropped) while [`capture_wire::MAX_CONNECTIONS`] are served.
    pub fn attach_capture(&self, stream: UnixStream) {
        crystal_capture::serve(stream, self.client_shared());
    }

    /// `Super+.` was pressed since the last call: show the emoji picker.
    pub fn take_emoji_picker_request(&self) -> bool {
        std::mem::take(&mut self.input.locked().ime.picker_requested)
    }

    /// `zwp_text_input_v3` `show_input_panel` (`Some(true)`) or
    /// `hide_input_panel` (`Some(false)`) since the last call.
    pub fn take_osk_request(&self) -> Option<bool> {
        self.input.locked().ime.osk_requested.take()
    }

    /// Disconnects every consumer of `kind` now and drops its subscriptions
    /// and pending requests (the consumer was switched off).
    pub fn close_a11y_consumers(&self, kind: ConsumerKind) {
        let wake = {
            let mut hub = self.a11y.locked();
            hub.close_consumers(kind);
            hub.take_wake()
        };
        for client in wake {
            self.bell.ring(client);
        }
    }

    /// Applies `accessibility.screen_reader` and `assistant` live: pending
    /// requests are cancelled, and windows the new policy blocks lose their
    /// subscriptions and action tables at once.
    pub fn set_a11y_policy(
        &self,
        screen_reader: bool,
        assistant: crystal_config::AssistantSettings,
    ) {
        let wake = {
            let surfaces = self.surfaces.locked();
            let mut hub = self.a11y.locked();
            hub.set_policy(
                a11y::A11yPolicy {
                    screen_reader,
                    assistant,
                },
                &surfaces,
            );
            hub.take_wake()
        };
        for client in wake {
            self.bell.ring(client);
        }
    }

    /// Nothing is served while the session is locked, blanked, or on an
    /// inactive VT (I6). Cheap when nothing changed.
    pub fn set_a11y_gate(&self, locked: bool, output_active: bool) {
        let wake = {
            let mut hub = self.a11y.locked();
            hub.set_gate(locked, output_active);
            hub.take_wake()
        };
        for client in wake {
            self.bell.ring(client);
        }
    }

    fn client_shared(&self) -> ClientShared {
        ClientShared {
            bell: Arc::clone(&self.bell),
            surfaces: Arc::clone(&self.surfaces),
            presentation: Arc::clone(&self.presentation),
            keymap: Arc::clone(&self.keymap),
            output_size: Arc::clone(&self.output_size),
            physical_output_size: Arc::clone(&self.physical_output_size),
            output_scale_120: Arc::clone(&self.output_scale_120),
            input: Arc::clone(&self.input),
            clipboard: Arc::clone(&self.clipboard),
            theme: Arc::clone(&self.theme),
            gpu: self.gpu.clone(),
            a11y: Arc::clone(&self.a11y),
            sandbox: Arc::clone(&self.sandbox),
            pending_clients: Arc::clone(&self.pending_clients),
        }
    }
    /// Publishes the global adaptive theme wire state to connected Crystal
    /// clients only when it changes.
    pub fn set_theme(&self, state: ThemeWire) {
        let mut theme = self.theme.locked();
        if theme.global != state {
            theme.global = state;
            drop(theme);
            self.bell.ring_clients();
        }
    }
    /// Publishes per-surface adaptive theme overrides only when they change.
    pub fn set_surface_themes(&self, states: &HashMap<(u64, u32), ThemeWire>) {
        let mut theme = self.theme.locked();
        if theme.surfaces != *states {
            theme.surfaces.clone_from(states);
            drop(theme);
            self.bell.ring_clients();
        }
    }
    /// Publishes the coarse wallpaper luminance grid to the desktop client
    /// only when the wallpaper changes.
    pub fn set_wallpaper_luma(&self, luma: Option<(u32, u32, Arc<[u8]>)>) {
        let mut theme = self.theme.locked();
        let same = match (&theme.wallpaper_luma, &luma) {
            (Some((aw, ah, ap)), Some((bw, bh, bp))) => aw == bw && ah == bh && Arc::ptr_eq(ap, bp),
            (None, None) => true,
            _ => false,
        };
        if !same {
            theme.wallpaper_luma = luma;
            theme.wallpaper_luma_generation =
                theme.wallpaper_luma_generation.wrapping_add(1).max(1);
            drop(theme);
            self.bell.ring_clients();
        }
    }
    /// Readable whenever a client changed state the compositor shows
    /// (commits, window state, disconnects). Drain it with
    /// [`Self::take_wakeup`] before reading [`Self::surfaces`].
    pub fn wakeup_fd(&self) -> crystal_sys::fd::BorrowedFd<'_> {
        self.bell
            .compositor
            .as_ref()
            .expect("server bell owns a compositor waker")
            .as_fd()
    }
    pub fn take_wakeup(&self) -> bool {
        self.bell
            .compositor
            .as_ref()
            .is_some_and(crystal_sys::poll::Waker::drain)
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn surfaces(&self) -> Vec<SurfaceSnapshot> {
        let now = Instant::now();
        let output = unpack_size(self.output_size.load(Ordering::Acquire));
        let raw_surfaces = self.surfaces.locked();
        let mut input = self.input.locked();
        sync_surfaces_into_wm_if_changed(&mut input, &raw_surfaces);
        let focus = input.keyboard_focus;
        let pointer_x = input.pointer_x as i32;
        let pointer_y = input.pointer_y as i32;
        let mut surfaces = Vec::with_capacity(raw_surfaces.len());
        for surface in raw_surfaces.iter() {
            let id = (surface.client_id, surface.surface_id);
            if surface.kind == SurfaceKind::Application
                && (surface.minimized || !input.wm.shows_window_at(id, surface.workspace, now))
            {
                continue;
            }

            let mut snapshot = surface.clone();
            if snapshot.kind == SurfaceKind::Application {
                snapshot.tiled = input.wm.is_window_tiled(id);
                snapshot.floating = input.wm.window(id).is_some_and(|w| w.floating);
                if let Some(&rule_alpha) = input.rule_opacity.get(&id)
                    && rule_alpha < u32::MAX
                {
                    snapshot.alpha_multiplier =
                        ((u64::from(snapshot.alpha_multiplier) * u64::from(rule_alpha)
                            + u64::from(u32::MAX) / 2)
                            / u64::from(u32::MAX)) as u32;
                }
                snapshot.flat = input.wm.is_phone();
                snapshot.scaled = input.wm.phone_drag().is_some_and(PhoneDrag::scales);
                if let Some(rect) = input.wm.display_content_rect_at(id, output.0, now) {
                    snapshot.x = rect.x;
                    snapshot.y = rect.y;
                    snapshot.width = rect.width;
                    snapshot.height = rect.height;
                }
                snapshot.jelly = if snapshot.maximized
                    || snapshot.fullscreen
                    || snapshot.flat
                    || snapshot.scaled
                {
                    crate::jelly::JellyWarp::NONE
                } else {
                    input.wm.jelly_warp(id)
                };
            }
            snapshot.focused = focus == Some((snapshot.client_id, snapshot.surface_id));
            snapshot.decoration_hover = (snapshot.kind == SurfaceKind::Application
                && !snapshot.fullscreen
                && !snapshot.flat
                && !snapshot.client_decorated)
                .then(|| {
                    DecorationLayout::for_window(
                        Rect {
                            x: snapshot.x,
                            y: snapshot.y,
                            width: snapshot.width,
                            height: snapshot.height,
                        },
                        WindowState {
                            maximized: snapshot.maximized && !snapshot.tiled,
                            tiled: snapshot.tiled,
                            ..WindowState::FLOATING
                        },
                    )
                    .control_at(pointer_x, pointer_y)
                })
                .flatten();
            surfaces.push(snapshot);
        }
        // Subsurfaces of hidden windows are hidden too.
        let roots = surfaces
            .iter()
            .filter(|surface| surface.anchor.is_none())
            .map(|surface| (surface.client_id, surface.surface_id))
            .collect::<Vec<_>>();
        surfaces.retain(|surface| {
            surface
                .anchor
                .is_none_or(|anchor| roots.contains(&(surface.client_id, anchor.root)))
        });
        follow_anchors(&mut surfaces);
        // Input method popups follow the text cursor and hide while no
        // text field is active.
        let phone = input.wm.is_phone();
        input_method::place_popups(&mut input.ime, &mut surfaces, output, phone, false);
        surfaces.retain(|surface| surface.kind != SurfaceKind::Popup || !surface.minimized);
        let keys = stack_keys(&input.wm, &surfaces);
        let mut keyed = surfaces.into_iter().zip(keys).collect::<Vec<_>>();
        keyed.sort_by_key(|(_, key)| *key);
        let surfaces = keyed.into_iter().map(|(surface, _)| surface).collect();
        drop(input);
        drop(raw_surfaces);
        surfaces
    }
    pub fn windows(&self) -> Vec<WindowInfo> {
        let raw_surfaces = self.surfaces.locked();
        let input = self.input.locked();
        raw_surfaces
            .iter()
            .filter(|window| window.kind == SurfaceKind::Application)
            .map(|window| {
                let id = (window.client_id, window.surface_id);
                let wm_win = input.wm.window(id);
                let floating = wm_win.map_or(window.floating, |w| w.floating);
                let always_on_top = wm_win.is_some_and(|w| w.always_on_top);
                let pip = wm_win.is_some_and(|w| w.pip);
                WindowInfo {
                    client_id: window.client_id,
                    surface_id: window.surface_id,
                    title: window.title.clone(),
                    app_id: window.app_id.clone(),
                    workspace: window.workspace,
                    minimized: window.minimized,
                    maximized: window.maximized,
                    fullscreen: window.fullscreen,
                    floating,
                    always_on_top,
                    pip,
                    attention: input.attention.contains(&id),
                    pid: input
                        .client_pids
                        .get(&window.client_id)
                        .copied()
                        .unwrap_or(0),
                    icon: window.icon.clone(),
                }
            })
            .collect()
    }
    pub fn debug_state(&self) -> DebugState {
        let surfaces = self.surfaces.locked();
        let input = self.input.locked();
        let focused_window = input
            .keyboard_focus
            .and_then(|(client, surface)| {
                surfaces
                    .iter()
                    .find(|candidate| {
                        candidate.client_id == client && candidate.surface_id == surface
                    })
                    .map(|candidate| candidate.title.clone())
            })
            .filter(|title| !title.is_empty())
            .unwrap_or_else(|| "none".into());
        DebugState {
            surface_count: surfaces.len(),
            focused_window,
            workspace: input.active_workspace,
            protocol_errors: self.protocol_errors.load(Ordering::Relaxed),
        }
    }
    pub fn layout_mode(&self) -> LayoutMode {
        self.input.locked().wm.layout_mode()
    }
    pub fn set_layout_mode(&self, mode: LayoutMode) {
        let output = unpack_size(self.output_size.load(Ordering::Acquire));
        let now = Instant::now();
        let mut surfaces = self.surfaces.locked();
        let mut hub = self.input.locked();
        sync_surfaces_into_wm(&mut hub, &surfaces);
        let reserved = (hub.reserved_top, hub.reserved_bottom);
        if hub.wm.set_layout_mode(mode, output, reserved, now) {
            sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
            drop(hub);
            drop(surfaces);
            self.bell.ring_clients();
        }
    }
    pub fn set_animations_enabled(&self, enabled: bool) {
        self.input.locked().wm.set_animations_enabled(enabled);
    }
    pub fn set_jelly_windows(&self, enabled: bool) {
        self.input.locked().wm.set_jelly_enabled(enabled);
    }
    pub fn workspace_occupancy(&self) -> u16 {
        let surfaces = self.surfaces.locked();
        let hub = self.input.locked();
        let mut mask = hub.wm.workspace_occupancy();
        for s in surfaces.iter() {
            if s.kind == SurfaceKind::Application && (s.workspace as usize) < wm::WORKSPACE_COUNT {
                mask |= 1u16 << s.workspace;
            }
        }
        mask
    }
    pub fn snap_preview(&self) -> Option<Rect> {
        self.input.locked().wm.snap_preview()
    }
    pub fn snap_popup(&self) -> Option<wm::SnapLayoutPopup> {
        self.input.locked().snap_popup
    }
    /// Applies hot-reloaded window management configuration (window rules, hot
    /// corners, custom shortcuts, and session restore).
    pub fn set_wm_config(
        &self,
        window_rules: Vec<crystal_config::WindowRule>,
        hot_corners: crystal_config::HotCorners,
        shortcuts: std::collections::BTreeMap<String, String>,
        session_restore: bool,
    ) {
        let mut hub = self.input.locked();
        hub.window_rules = window_rules;
        hub.hot_corners = hot_corners;
        hub.shortcuts = shortcuts;
        hub.session_restore = session_restore;
        hub.hot_corner_armed = [true; 4];
    }
    /// Loads saved window session state from disk (`session-windows.json`).
    pub fn load_session(&self) {
        let store = crate::session::SessionStore::load_default();
        self.input.locked().session_store = store;
    }
    /// Persists open windows' positions, sizes, workspaces, and flags to disk
    /// when `session_restore` is enabled.
    pub fn save_session(&self) {
        let surfaces = self.surfaces.locked();
        let mut hub = self.input.locked();
        if !hub.session_restore {
            return;
        }
        let mut fallback = Vec::new();
        let mut updates = Vec::new();
        for s in surfaces.iter() {
            if s.kind != SurfaceKind::Application || s.app_id.is_empty() {
                continue;
            }
            let id = (s.client_id, s.surface_id);
            let Some(w) = hub.wm.window(id) else {
                continue;
            };
            let tag = hub.window_tags.get(&id).cloned().unwrap_or_default();
            let saved = crate::session::SavedWindow {
                app_id: s.app_id.clone(),
                tag,
                workspace: w.workspace,
                x: w.float_frame.x,
                y: w.float_frame.y,
                width: w.float_frame.width,
                height: w.float_frame.height,
                floating: w.floating,
                maximized: w.maximized,
                always_on_top: w.always_on_top,
            };
            if let Some((sid, name)) = hub.session_bindings.get(&id).cloned() {
                updates.push((sid, name, saved));
            } else {
                fallback.push(saved);
            }
        }
        for (sid, name, saved) in updates {
            hub.session_store.put_session_toplevel(&sid, &name, saved);
        }
        hub.session_store.fallback_windows = fallback;
        hub.session_store.save_default();
    }
    /// The pointer image: a resize arrow over a floating window's border
    /// and during a resize, otherwise the arrow.
    pub fn cursor_shape(&self) -> CursorShape {
        let hub = self.input.locked();
        if hub.pointer_lock.is_some() {
            return CursorShape::Hidden;
        }
        if let Some(edges) = hub.resizing.map(|resize| resize.edges).or(hub.resize_hover) {
            return edges.cursor();
        }
        if let Some(shape) = hub.tablets.cursor_shape() {
            return shape;
        }
        if let Some((client, shape)) = hub.client_cursor_shape
            && hub.pointer_focus.is_some_and(|(focus, _)| focus == client)
        {
            return shape;
        }
        CursorShape::Arrow
    }
    /// The focused client's own pointer image, when it set one and no
    /// compositor shape (a resize arrow, a hidden pointer) takes over.
    pub fn client_cursor(&self) -> Option<ClientCursor> {
        let hub = self.input.locked();
        if hub.pointer_lock.is_some() || hub.resizing.is_some() || hub.resize_hover.is_some() {
            return None;
        }
        let (client, cursor) = hub.client_cursor.as_ref()?;
        let focused = hub.pointer_focus.is_some_and(|(focus, _)| focus == *client);
        let shaped = hub
            .client_cursor_shape
            .is_some_and(|(shaped, _)| shaped == *client);
        (focused && !shaped).then(|| cursor.clone())
    }
    /// Whether a client holds the pointer locked (`zwp_locked_pointer_v1`):
    /// the backend then keeps the pointer still and reports only deltas.
    pub fn pointer_locked(&self) -> bool {
        let hub = self.input.locked();
        hub.pointer_lock
            .is_some_and(|(client, _)| pointer_lock_allowed(&hub, client))
    }
    /// Where a client confines the pointer (`zwp_confined_pointer_v1`), in
    /// logical output coordinates, while it may.
    pub fn pointer_confinement(&self) -> Option<Arc<[Rect]>> {
        let surfaces = self.surfaces.locked();
        let hub = self.input.locked();
        let confine = hub.pointer_confine.as_ref()?;
        if !pointer_lock_allowed(&hub, confine.client) {
            return None;
        }
        let window = surfaces
            .iter()
            .find(|s| s.client_id == confine.client && s.surface_id == confine.surface)?;
        Some(
            confine
                .rects
                .iter()
                .map(|rect| Rect {
                    x: window.x + rect.x,
                    y: window.y + rect.y,
                    ..*rect
                })
                .collect(),
        )
    }
    /// A touchscreen came or went: seats offer `wl_touch` or stop.
    pub fn set_touch_available(&self, available: bool) {
        let mut hub = self.input.locked();
        if std::mem::replace(&mut hub.touch_available, available) == available {
            return;
        }
        let clients: Vec<u64> = self.bell.clients.locked().keys().copied().collect();
        for &client in &clients {
            queue_input(&mut hub, client, RoutedInput::SeatCapabilities);
        }
        drop(hub);
        for client in clients {
            self.bell.ring(client);
        }
    }

    /// Whether a touch at `(x, y)` (logical) is handled natively as touch
    /// (the phone home bar, the phone app switcher, or the content of a
    /// window whose client takes `wl_touch`). Anywhere else (Crystal's title
    /// bars, the shell, clients without `wl_touch`, modal shell state) the
    /// caller turns it into pointer input.
    pub fn wants_touch(&self, x: f64, y: f64) -> bool {
        let output = unpack_size(self.output_size.load(Ordering::Acquire));
        let surfaces = self.surfaces.locked();
        let hub = self.input.locked();
        if hub.active_panel.is_some()
            || hub.alt_tab.is_some()
            || hub.overview.is_some()
            || !hub.popup_grabs.is_empty()
        {
            return false;
        }
        if hub.switcher.is_some() || home_bar_at(&hub, output, y) {
            return true;
        }
        if hub.home_swipe.is_some() {
            return false;
        }
        hit_window(&surfaces, &hub.wm, hub.active_workspace, x, y).is_some_and(
            |(client, _, _, local_y)| local_y >= 0.0 && hub.touch_clients.get(&client) > Some(&0),
        )
    }

    /// Where a lock that ended (its cursor position hint) or a
    /// `wp_pointer_warp_v1` request put the pointer, once, in logical
    /// output coordinates.
    /// Whether a tablet tool at `(x, y)` (logical) is over the content of
    /// a window whose client takes tablet input. Anywhere else the caller
    /// makes the tool a pointer.
    pub fn wants_tablet(&self, x: f64, y: f64) -> bool {
        let surfaces = self.surfaces.locked();
        let hub = self.input.locked();
        tablet::target(&hub, &surfaces, x, y).is_some()
    }

    pub fn take_pointer_warp(&self) -> Option<(f64, f64)> {
        let surfaces = self.surfaces.locked();
        let mut hub = self.input.locked();
        let warp = hub.pointer_warp.take()?;
        hub.pointer_x = warp.0;
        hub.pointer_y = warp.1;
        // The client under the pointer learns where it is now.
        if let Some((client, surface)) = hub.pointer_focus
            && let Some(window) = surfaces
                .iter()
                .find(|s| s.client_id == client && s.surface_id == surface)
        {
            let (x, y) = (warp.0 - f64::from(window.x), warp.1 - f64::from(window.y));
            queue_input(&mut hub, client, RoutedInput::PointerWarp { x, y });
            self.bell.ring(client);
        }
        Some(warp)
    }
    /// Whether any client currently holds an active `zwp_idle_inhibitor_v1` or
    /// XDG portal `Inhibit` session.
    pub fn idle_inhibited(&self) -> bool {
        let hub = self.input.locked();
        !hub.idle_inhibitors.is_empty() || hub.portal_inhibited
    }
    /// The lock screen's notification and media lines, when the shell sent
    /// new ones.
    pub fn take_lock_info(&self) -> Option<(String, String)> {
        self.input.locked().lock_info.take()
    }
    /// Answers the shell's `lock` request (`crystal_shell_v1.lock_shown`).
    pub fn send_lock_shown(&self, shown: bool) {
        self.input.locked().lock_shown = Some(shown);
        self.bell.ring_clients();
    }
    /// Hands a media key to the shell as if it was pressed (the lock
    /// screen's playback buttons, and media keys while locked).
    pub fn shell_media_key(&self, key: u32) {
        {
            let mut hub = self.input.locked();
            if hub.media_keys.len() < MAX_MEDIA_KEYS {
                hub.media_keys.push_back(key);
            }
        }
        self.bell.ring_clients();
    }
    /// Whether `crystal-shell` has any pending framebuffer capture requests.
    pub fn has_capture_requests(&self) -> bool {
        !self.input.locked().capture_requests.is_empty()
    }
    /// Drains pending frame requests from `crystal-capture`.
    pub fn take_capture_requests(&self) -> Vec<CaptureRequest> {
        self.input.locked().capture_requests.drain(..).collect()
    }
    /// Queues a `done` event for the `crystal-capture` that asked and wakes it.
    /// A capture that was already taken when its client went away still
    /// completes; the oldest results go first past [`MAX_CAPTURE_RESULTS`].
    pub fn complete_capture(&self, client: u64, id: u32, width: u32, height: u32, status: u32) {
        let mut input = self.input.locked();
        if input.capture_results.len() >= MAX_CAPTURE_RESULTS {
            input.capture_results.pop_front();
        }
        input
            .capture_results
            .push_back((client, id, width, height, status));
        drop(input);
        self.bell.ring_clients();
    }
    pub fn osd_pill(&self) -> Option<(OsdKind, String)> {
        let now = Instant::now();
        self.input
            .locked()
            .wm
            .osd_pill(now)
            .map(|pill| (pill.kind, pill.text.to_owned()))
    }
    pub fn tick_animations(&self, now: Instant) -> bool {
        let before = self.motion_view();
        let mut hub = self.input.locked();
        let mut changed = hub.wm.tick(now);
        if let Some((win_id, button_rect, open_at)) = hub.snap_hover
            && now >= open_at
        {
            hub.snap_hover = None;
            if hub.wm.is_window_floating(win_id) && !hub.wm.is_phone() {
                let output = unpack_size(self.output_size.load(Ordering::Acquire));
                let display = hub.wm.head_rect(hub.wm.window_head(win_id), output);
                let popup_rect = wm::snap_popup_rect(button_rect, display);
                hub.snap_popup = Some(wm::SnapLayoutPopup {
                    window: win_id,
                    button_rect,
                    rect: popup_rect,
                    hovered_zone: None,
                });
                changed = true;
            }
        }
        if hub.alt_tab.as_mut().is_some_and(|view| view.tick(now)) {
            changed = true;
        }
        if hub.overview.as_mut().is_some_and(|view| view.tick(now)) {
            changed = true;
        }
        let InputHub { switcher, wm, .. } = &mut *hub;
        if let Some(open) = switcher.as_mut() {
            // Apps that went away by themselves lose their card.
            changed |= open.retain(|id| wm.contains(id));
            changed |= open.tick(now);
            if open.finished() {
                // The last card closed: the switcher goes home.
                hub.switcher = None;
                phone_go_home(&mut hub);
                changed = true;
            }
        }
        if hub
            .switcher
            .as_ref()
            .is_some_and(phone::Switcher::wants_snapshots)
        {
            // Lock order: surfaces before input.
            drop(hub);
            let surfaces = self.surfaces.locked();
            changed |= input::refresh_switcher_snapshots(&mut self.input.locked(), &surfaces);
        } else {
            drop(hub);
        }
        if changed {
            // A glide or slide frame moves windows, which only the
            // compositor draws; peers wake when it changed what they read.
            self.ring_affected(before, false);
        }
        changed
    }
    pub fn wake_timeout(&self, now: Instant) -> Option<Duration> {
        let hub = self.input.locked();
        let switcher = hub
            .switcher
            .as_ref()
            .and_then(|open| open.wake_at(now))
            .map(|at| at.saturating_duration_since(now));
        let alt_tab = hub
            .alt_tab
            .as_ref()
            .and_then(|view| view.wake_at(now))
            .map(|at| at.saturating_duration_since(now));
        let overview = hub
            .overview
            .as_ref()
            .and_then(|view| view.wake_at(now))
            .map(|at| at.saturating_duration_since(now));
        let snap_hover = hub
            .snap_hover
            .map(|(_, _, at)| at.saturating_duration_since(now));
        [
            hub.wm.wake_timeout(now),
            switcher,
            alt_tab,
            overview,
            snap_hover,
        ]
        .into_iter()
        .flatten()
        .min()
    }
    /// The scene of the phone app switcher, desktop `Alt+Tab`, or the
    /// overview while one is open. Desktop thumbnails of windows that drew
    /// since the last frame are cut again here (live thumbnails).
    pub fn switcher_scene(&self) -> Option<SwitcherScene> {
        self.switcher_scene_at(Instant::now())
    }
    /// [`Self::switcher_scene`] as it stands at `now`.
    pub fn switcher_scene_at(&self, now: Instant) -> Option<SwitcherScene> {
        let surfaces = self.surfaces.locked();
        let mut hub = self.input.locked();
        if let Some(open) = hub.switcher.as_ref() {
            return Some(open.scene(now));
        }
        if hub.alt_tab.is_none() && hub.overview.is_none() {
            return None;
        }
        refresh_views(&mut hub, &surfaces, now);
        if let Some(view) = hub.alt_tab.as_ref() {
            return view.scene(now);
        }
        hub.overview.as_ref().map(|view| view.scene(now))
    }
    /// Opens the desktop overview (`crystal-comp --open overview`).
    pub fn open_overview(&self) {
        let output = unpack_size(self.output_size.load(Ordering::Acquire));
        let surfaces = self.surfaces.locked();
        let mut hub = self.input.locked();
        sync_surfaces_into_wm(&mut hub, &surfaces);
        open_overview(&mut hub, &surfaces, output, Instant::now());
        drop(hub);
        drop(surfaces);
        self.bell.ring_clients();
    }
    #[cfg(test)]
    /// Whether the desktop overview is open.
    pub fn overview_open(&self) -> bool {
        self.input.locked().overview.is_some()
    }
    /// The keyboard layout the overview search reads typed text with.
    pub fn set_search_layout(&self, layout: &str, variant: &str, options: &str, model: &str) {
        let mut hub = self.input.locked();
        let names = [layout, variant, options, model].map(str::to_owned);
        if hub.xkb_names != names {
            hub.right_alt_altgr =
                crate::drm::keymap::right_alt_is_altgr(&crate::drm::keymap::KeymapSpec {
                    layout,
                    variant,
                    options,
                    model,
                });
            hub.xkb_names = names;
            hub.search_xkb = None;
            apply_right_alt(&mut hub);
        }
    }
    /// Whether the output is currently in phone layout (`width < 640`).
    pub fn is_phone(&self) -> bool {
        self.input.locked().wm.is_phone()
    }
    /// Whether the phone home bar shows: an app is in front, not full
    /// screen, and the switcher is closed.
    pub fn home_bar_visible(&self) -> bool {
        let hub = self.input.locked();
        hub.switcher.is_none()
            && hub
                .wm
                .phone_front()
                .and_then(|id| hub.wm.window(id))
                .is_some_and(|w| !w.fullscreen)
    }
    /// Shows the phone home screen (`crystal-comp --open home`).
    pub fn phone_go_home(&self) {
        let mut hub = self.input.locked();
        if hub.wm.is_phone() {
            hub.switcher = None;
            phone_go_home(&mut hub);
            drop(hub);
            self.bell.ring_clients();
        }
    }
    /// Opens the phone app switcher (`crystal-comp --open switcher`).
    pub fn phone_open_switcher(&self) {
        let output = unpack_size(self.output_size.load(Ordering::Acquire));
        let surfaces = self.surfaces.locked();
        let mut hub = self.input.locked();
        sync_surfaces_into_wm(&mut hub, &surfaces);
        open_switcher(&mut hub, &surfaces, output);
        drop(hub);
        drop(surfaces);
        self.bell.ring_clients();
    }
    pub fn window_action(&self, client: u64, surface: u32, action: WindowAction) -> bool {
        let applied = self.apply_window_action(client, surface, action);
        self.bell.ring_clients();
        applied
    }
    fn apply_window_action(&self, client: u64, surface: u32, action: WindowAction) -> bool {
        let output = unpack_size(self.output_size.load(Ordering::Acquire));
        let now = Instant::now();
        let mut surfaces = self.surfaces.locked();
        let Some(index) = surfaces
            .iter()
            .position(|window| window.client_id == client && window.surface_id == surface)
            .filter(|index| surfaces[*index].kind == SurfaceKind::Application)
        else {
            return false;
        };
        let mut hub = self.input.locked();
        sync_surfaces_into_wm(&mut hub, &surfaces);
        let reserved = (hub.reserved_top, hub.reserved_bottom);
        let id = (client, surface);
        match action {
            WindowAction::Activate => activate_window(&mut hub, &mut surfaces, index, output, now),
            WindowAction::Minimize => minimize_window(&mut hub, &mut surfaces, index, output, now),
            WindowAction::Close => queue_input(&mut hub, client, RoutedInput::Close { surface }),
            WindowAction::MoveToWorkspace(workspace) => {
                let target = workspace.min(wm::MAX_WORKSPACE);
                if !hub.wm.move_to_workspace(id, target, output, reserved, now) {
                    return false;
                }
                surfaces[index].workspace = target;
                if hub.keyboard_focus == Some(id) && target != hub.active_workspace {
                    let next = hub.wm.focused();
                    set_keyboard_focus(&mut hub, next);
                }
                sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
            }
            WindowAction::Maximize(value) => {
                if hub.wm.is_phone() {
                    return false;
                }
                surfaces[index].maximized = value;
                if let Some(w) = hub.wm.window_mut(id) {
                    w.maximized = value;
                }
                hub.wm
                    .relayout_workspace(surfaces[index].workspace, output, reserved, now, false);
                queue_input(
                    &mut hub,
                    client,
                    RoutedInput::WindowState {
                        surface,
                        maximized: Some(value),
                        fullscreen: None,
                    },
                );
            }
            WindowAction::Fullscreen(value) => {
                surfaces[index].fullscreen = value;
                if let Some(w) = hub.wm.window_mut(id) {
                    w.fullscreen = value;
                }
                hub.wm
                    .relayout_workspace(surfaces[index].workspace, output, reserved, now, false);
                queue_input(
                    &mut hub,
                    client,
                    RoutedInput::WindowState {
                        surface,
                        maximized: None,
                        fullscreen: Some(value),
                    },
                );
            }
            WindowAction::SetFloating(value) => {
                if hub.wm.set_window_floating(id, value, output, reserved, now) {
                    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                }
            }
        }
        true
    }
    pub fn clear_window_focus(&self) {
        let mut hub = self.input.locked();
        hub.wm.set_focused(None);
        set_keyboard_focus(&mut hub, None);
        drop(hub);
        self.bell.ring_clients();
    }
    /// Whether a client waits on frame callbacks. Without a frame to draw,
    /// the caller calls [`Self::presented`] one frame interval after the
    /// last one to release them.
    pub fn frame_wanted(&self) -> bool {
        self.bell.frame_wanted.load(Ordering::Acquire)
    }
    /// The surfaces waiting on frame callbacks since the last call. Hidden
    /// ones get theirs only from a real frame, so they stay asleep.
    pub fn take_frame_surfaces(&self) -> HashSet<(u64, u32)> {
        self.bell.frame_wanted.store(false, Ordering::Release);
        std::mem::take(&mut *self.bell.frame_surfaces.locked())
    }
    /// A frame was drawn (or a frame interval passed): frame callbacks
    /// waiting for it are released. Returns its number, for
    /// [`Self::frame_shown`].
    pub fn presented(&self) -> u64 {
        // Every waiting callback is released below.
        self.take_frame_surfaces();
        let frame = self.presentation.fetch_add(1, Ordering::Release) + 1;
        // Only clients holding callbacks, feedback, or buffers wake.
        self.bell.ring_frame_waiters();
        frame
    }

    /// The frame [`Self::presented`] numbered `frame` reached the screen:
    /// presentation feedback for the content it showed goes out, with
    /// when and how it was shown, and the display's refresh interval.
    pub fn frame_shown(&self, frame: u64, shown: crate::desktop::PresentedFrame, refresh_mhz: u32) {
        let refresh_ns = if refresh_mhz == 0 {
            0
        } else {
            (1_000_000_000_000u64 / u64::from(refresh_mhz)).min(u64::from(u32::MAX)) as u32
        };
        *self.bell.shown.locked() = ShownFrame {
            frame,
            shown: Some(shown),
            refresh_ns,
        };
        self.bell.ring_frame_waiters();
    }
    /// Converts physical output pixels to logical desktop coordinates at
    /// `scale_120` (where `120` = 1.0×, `150` = 1.25×, `180` = 1.5×, `240` = 2.0×).
    pub fn logical_output_size(phys_w: u32, phys_h: u32, scale_120: u32) -> (u32, u32) {
        let s = scale_120.max(120);
        if s == 120 {
            return (phys_w, phys_h);
        }
        let lw = ((u64::from(phys_w) * 120 + u64::from(s) / 2) / u64::from(s)).max(1) as u32;
        let lh = ((u64::from(phys_h) * 120 + u64::from(s) / 2) / u64::from(s)).max(1) as u32;
        (lw, lh)
    }

    pub fn output_scale_120(&self) -> u32 {
        self.output_scale_120.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub fn set_output_size(&self, width: u32, height: u32) {
        self.set_output_geometry(width, height, 120);
    }

    /// Sets the physical scan-out size `(phys_w, phys_h)` and fractional scale
    /// numerator `scale_120` (`120` = 1.0×). Window management, shell layout,
    /// and client configures use the derived logical size; `wl_output.mode`
    /// reports the physical size and `wp_fractional_scale_v1` reports `scale_120`.
    /// Publishes the output's colour description (`wp_color_management_v1`)
    /// and tells clients when it changed.
    pub fn set_output_color(&self, description: OutputDescription) {
        let mut color = self.gpu.color.locked();
        if color.1 == description {
            return;
        }
        *color = (color.0 + 1, description);
        drop(color);
        self.bell.ring_clients();
    }

    /// Publishes the other displays' colour descriptions, by connector,
    /// and tells clients when they changed.
    pub fn set_head_colors(&self, colors: Vec<(String, OutputDescription)>) {
        let mut held = self.gpu.head_colors.locked();
        if *held == colors {
            return;
        }
        *held = colors;
        drop(held);
        self.gpu.color.locked().0 += 1;
        self.bell.ring_clients();
    }

    /// Publishes the output's refresh rate (`wl_output.mode`).
    pub fn set_output_refresh(&self, refresh_mhz: u32) {
        if self.gpu.refresh.swap(refresh_mhz, Ordering::AcqRel) != refresh_mhz {
            self.bell.ring_clients();
        }
    }

    /// Publishes where every display shows the desktop, with the primary's
    /// size and scale (as [`Self::set_output_geometry`]): in one step, so
    /// no window is sized for a display it is not on.
    pub fn set_heads(&self, layout: &crate::outputs::Layout) {
        let mut shared = self.gpu.heads.locked();
        let mut heads = Vec::with_capacity(layout.heads.len());
        for (index, head) in layout.heads.iter().enumerate() {
            let id = if index == 0 {
                0
            } else if let Some(&id) = shared.ids.get(&head.info.name) {
                id
            } else {
                shared.next_id += 1;
                let id = shared.next_id;
                shared.ids.insert(head.info.name.clone(), id);
                id
            };
            heads.push(HeadState {
                id,
                name: head.info.name.clone(),
                description: head.info.description.clone(),
                logical: head.logical,
                physical: head.info.size,
                mm: head.info.mm,
                scale_120: head.scale_120,
                refresh_mhz: head.info.refresh_mhz,
            });
        }
        // A primary that was an extra head before keeps no stale id.
        if let Some(primary) = layout.heads.first() {
            shared.ids.remove(&primary.info.name);
        }
        if shared.heads != heads {
            // Which display each one was before: windows stay on theirs.
            let previous: Vec<Option<usize>> = heads
                .iter()
                .enumerate()
                .map(|(index, head)| {
                    if shared.heads.is_empty() {
                        return (index == 0).then_some(0);
                    }
                    shared.heads.iter().position(|old| old.name == head.name)
                })
                .collect();
            shared.heads = heads;
            shared.generation += 1;
            let areas: Vec<Rect> = shared.heads.iter().map(|head| head.logical).collect();
            let resized = shared.heads.first().is_some_and(|primary| {
                self.store_output_geometry(primary.physical, primary.scale_120)
                    .size
            });
            drop(shared);
            let output = unpack_size(self.output_size.load(Ordering::Acquire));
            let phone = wm::is_phone_output(output);
            if resized {
                self.theme.locked().compact = phone;
            }
            let mut surfaces = self.surfaces.locked();
            let mut hub = self.input.locked();
            let reserved = (hub.reserved_top, hub.reserved_bottom);
            let now = Instant::now();
            if resized {
                hub.wm.set_phone(phone, output, reserved, now);
            }
            hub.wm.set_heads(&areas, &previous, output, reserved, now);
            if resized {
                close_resized_views(&mut hub, &mut surfaces, output, phone, now);
            }
            hub.head_areas = areas;
            hub.active_workspace = hub.wm.active_workspace();
            if hub.head_areas.len() < 2 {
                hub.surface_heads.clear();
            }
            let focus = hub.wm.focused();
            set_keyboard_focus(&mut hub, focus);
            sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
            drop(hub);
            drop(surfaces);
            self.bell.ring_clients();
        }
    }

    /// Where every display shows the desktop (logical), the primary first.
    pub fn head_areas(&self) -> Vec<Rect> {
        self.input.locked().head_areas.clone()
    }

    /// Stores the primary's size and scale; tells what changed.
    fn store_output_geometry(
        &self,
        (phys_w, phys_h): (u32, u32),
        scale_120: u32,
    ) -> GeometryChange {
        let scale_120 = scale_120.max(120);
        let phys_packed = (u64::from(phys_w) << 32) | u64::from(phys_h);
        let (width, height) = Self::logical_output_size(phys_w, phys_h, scale_120);
        let size = (u64::from(width) << 32) | u64::from(height);
        let phys_changed = self
            .physical_output_size
            .swap(phys_packed, Ordering::AcqRel)
            != phys_packed;
        let scale_changed = self.output_scale_120.swap(scale_120, Ordering::AcqRel) != scale_120;
        let size_changed = self.output_size.swap(size, Ordering::AcqRel) != size;
        GeometryChange {
            size: size_changed,
            any: size_changed || phys_changed || scale_changed,
        }
    }

    pub fn set_output_geometry(&self, phys_w: u32, phys_h: u32, scale_120: u32) {
        let changed = self.store_output_geometry((phys_w, phys_h), scale_120);
        if changed.size {
            let (width, height) = unpack_size(self.output_size.load(Ordering::Acquire));
            let phone = wm::is_phone_output((width, height));
            self.theme.locked().compact = phone;
            let mut surfaces = self.surfaces.locked();
            let mut hub = self.input.locked();
            let reserved = (hub.reserved_top, hub.reserved_bottom);
            let now = Instant::now();
            if !hub.wm.set_phone(phone, (width, height), reserved, now) {
                hub.wm.relayout_all((width, height), reserved, now);
            }
            close_resized_views(&mut hub, &mut surfaces, (width, height), phone, now);
            let focus = hub.wm.focused();
            set_keyboard_focus(&mut hub, focus);
            sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
            drop(hub);
            drop(surfaces);
        }
        if changed.any {
            self.bell.ring_clients();
        }
    }
    pub fn set_keymap(&self, format: u32, fd: OwnedFd, size: u32) {
        let repeat = *self.repeat.locked();
        let mut keymap = self.keymap.locked();
        let generation = keymap.as_ref().map_or(0, |old| old.generation);
        *keymap = Some(Keymap {
            format,
            file: File::from(fd),
            size,
            repeat,
            generation: generation + 1,
        });
        drop(keymap);
        self.bell.ring_clients();
    }

    /// Whether Right Alt works as Super for Crystal's shortcuts: always,
    /// never, or (`Auto`, the default) only when the configured layouts do
    /// not use it as AltGr, so non-US typists keep `€`, `ł`, `ą` and the
    /// rest (see [`Self::set_search_layout`]).
    pub fn set_right_alt_super(&self, mode: RightAlt) {
        let mut hub = self.input.locked();
        hub.right_alt = mode;
        apply_right_alt(&mut hub);
    }

    /// Configures the number of active XKB layout groups and whether layout
    /// groups are tracked per focused window.
    pub fn set_keyboard_layout_config(&self, num_layouts: u32, per_window: bool) {
        let mut hub = self.input.locked();
        let num_layouts = num_layouts.max(1);
        hub.num_layouts = num_layouts;
        hub.per_window_layout = per_window;
        if hub.current_group >= num_layouts {
            hub.current_group = 0;
        }
        if !per_window {
            hub.window_layouts.clear();
        } else {
            for group in hub.window_layouts.values_mut() {
                if *group >= num_layouts {
                    *group = 0;
                }
            }
        }
    }

    /// Returns a pending layout group switch requested by `Super+Space` or
    /// per-window focus restoration.
    pub fn take_keyboard_group_request(&self) -> Option<u32> {
        self.input.locked().pending_group_change.take()
    }

    /// Sets the key repeat every keyboard is told about. It takes effect
    /// once a keymap exists, and clients already connected are updated.
    pub fn set_repeat_info(&self, rate: i32, delay_ms: i32) {
        *self.repeat.locked() = (rate, delay_ms);
        let mut keymap = self.keymap.locked();
        let Some(keymap) = keymap.as_mut() else {
            return;
        };
        if keymap.repeat != (rate, delay_ms) {
            keymap.repeat = (rate, delay_ms);
            keymap.generation += 1;
            self.bell.ring_clients();
        }
    }
    /// Content size new toplevels are configured with right now.
    pub fn new_window_size(&self) -> (u32, u32) {
        let input = self.input.locked();
        let output = unpack_size(self.output_size.load(Ordering::Acquire));
        let reserved = (input.reserved_top, input.reserved_bottom);
        if input.wm.is_phone() {
            let area = wm::phone_area(output);
            return (area.width, area.height);
        }
        if input.wm.layout_mode() == LayoutMode::Tiling
            && let Some(last_tiled) = input
                .wm
                .windows()
                .iter()
                .rev()
                .find(|w| {
                    w.workspace == input.active_workspace
                        && !w.minimized
                        && w.is_tiled(LayoutMode::Tiling)
                })
                .and_then(|w| input.wm.target_content_rect(w.id))
        {
            return (last_tiled.width, last_tiled.height);
        }
        configured_size_for_new_window(&input.wm, output, reserved, false)
    }
    /// The shell asked to end the session.
    pub fn take_logout_request(&self) -> bool {
        std::mem::take(&mut self.input.locked().logout_requested)
    }

    /// Whether bells flash the screen.
    pub fn set_visual_bell(&self, on: bool) {
        let mut hub = self.input.locked();
        hub.visual_bell = on;
        hub.bell_flash &= on;
    }
    /// A bell rang since the last call, with the visual bell on.
    pub fn take_bell_flash(&self) -> bool {
        std::mem::take(&mut self.input.locked().bell_flash)
    }

    /// Magnifier steps the zoom shortcuts asked for since the last call
    /// (positive: in).
    pub fn take_zoom_steps(&self) -> i32 {
        std::mem::take(&mut self.input.locked().zoom_steps)
    }

    /// The lock screen's tree for the screen reader (`None` once unlocked).
    /// Cheap when nothing changed.
    pub fn set_a11y_lock_screen(&self, tree: Option<crystal_wayland::a11y::A11ySnapshot>) {
        let wake = {
            let mut hub = self.a11y.locked();
            hub.set_lock_tree(tree);
            hub.take_wake()
        };
        for client in wake {
            self.bell.ring(client);
        }
    }

    /// A screen reader is listening, so Super+Alt keys are its commands
    /// (on the lock screen too).
    pub fn reader_listening(&self) -> bool {
        self.a11y.locked().reader_listening()
    }

    /// Sends a screen reader command from a key the lock screen kept.
    pub fn reader_command(&self, command: u32) {
        let wake = {
            let mut hub = self.a11y.locked();
            hub.reader_command(command);
            hub.take_wake()
        };
        for client in wake {
            self.bell.ring(client);
        }
    }

    fn reader_key(&self, key: u32, pressed: bool) {
        let wake = {
            let mut hub = self.a11y.locked();
            hub.reader_key(key, pressed);
            hub.take_wake()
        };
        for client in wake {
            self.bell.ring(client);
        }
    }

    /// A finger explores at `(x, y)`, output logical pixels: the screen
    /// reader hears which window is under it and where.
    pub fn reader_explore(&self, x: f64, y: f64) {
        let target = {
            let surfaces = self.surfaces.locked();
            let input = self.input.locked();
            hit_window(&surfaces, &input.wm, input.active_workspace, x, y)
                .map(|(client, surface, x, y)| ((client, surface), x as i32, y as i32))
        };
        let wake = {
            let mut hub = self.a11y.locked();
            hub.reader_explore(target, (x as i32, y as i32));
            hub.take_wake()
        };
        for client in wake {
            self.bell.ring(client);
        }
    }

    /// The screen reader's cursor outline and curtain, in output logical
    /// pixels.
    pub fn reader_overlay(&self) -> a11y::ReaderOverlay {
        let surfaces = self.surfaces.locked();
        let workspace = self.input.locked().active_workspace;
        self.a11y.locked().reader_overlay(&surfaces, workspace)
    }

    /// The screen reader shortcut was pressed where the inner server does
    /// not route keys (the lock screen).
    pub fn request_screen_reader_toggle(&self) {
        self.input.locked().screen_reader_toggle = true;
    }

    /// The screen reader shortcut was pressed since the last call.
    pub fn take_screen_reader_toggle(&self) -> bool {
        std::mem::take(&mut self.input.locked().screen_reader_toggle)
    }
    pub fn take_lock_request(&self) -> bool {
        std::mem::take(&mut self.input.locked().lock_requested)
    }
    pub fn take_terminal_request(&self) -> bool {
        std::mem::take(&mut self.input.locked().terminal_requested)
    }
    /// The `crystal-capture` launches asked for since the last call.
    pub fn take_capture_launches(&self) -> [bool; 3] {
        std::mem::take(&mut self.input.locked().capture_launches)
    }

    /// The agent `drag` to run, once: the main loop plays it and calls
    /// [`Self::agent_drag_done`].
    pub fn take_agent_drag(&self) -> Option<agent_input::AgentDrag> {
        let mut input = self.input.locked();
        if input.agent_drag_taken {
            return None;
        }
        let drag = input.agent_drag.clone()?;
        input.agent_drag_taken = true;
        Some(drag)
    }

    /// Where the agent's drop lands, in output logical pixels, when the drop
    /// window (or its own popup) takes the pointer there: else `None`.
    /// With `checked` false, where the drop window's point is, covered or
    /// not.
    pub fn agent_drop_point(
        &self,
        drag: &agent_input::AgentDrag,
        checked: bool,
    ) -> Option<(f64, f64)> {
        let surfaces = self.surfaces.locked();
        let input = self.input.locked();
        let (x, y) = drag.to_point;
        if checked {
            return agent_input::own_point(&input, &surfaces, drag.to, x, y)
                .map(|(point, _)| point);
        }
        let window = surfaces
            .iter()
            .find(|s| (s.client_id, s.surface_id) == drag.to)?;
        (x >= 0 && y >= 0 && (x as u32) < window.width && (y as u32) < window.height).then(|| {
            (
                f64::from(window.x) + f64::from(x) + 0.5,
                f64::from(window.y) + f64::from(y) + 0.5,
            )
        })
    }

    /// The agent's `drag` ended with `outcome`: it is answered, and the next
    /// may begin.
    pub fn agent_drag_done(&self, outcome: u32) {
        let drag = {
            let mut input = self.input.locked();
            input.agent_drag_taken = false;
            input.agent_drag.take()
        };
        let Some(drag) = drag else {
            return;
        };
        let wake = {
            let mut hub = self.a11y.locked();
            hub.consumer_result(drag.consumer, drag.serial, outcome);
            hub.take_wake()
        };
        for client in wake {
            self.bell.ring(client);
        }
    }

    /// AI connection sessions asked for since the last call.
    pub fn take_agent_launches(&self) -> Vec<AgentLaunch> {
        self.input.locked().agent_launches.drain(..).collect()
    }

    /// Launchers destroyed, or whose client disconnected (object
    /// `u32::MAX`), since the last call: their sessions end.
    pub fn take_agent_launchers_gone(&self) -> Vec<(u64, u32)> {
        std::mem::take(&mut self.input.locked().agent_launchers_gone)
    }

    /// The shell asked to end every AI connection session since the last
    /// call.
    pub fn take_end_agent_sessions(&self) -> bool {
        std::mem::take(&mut self.input.locked().end_agent_sessions)
    }

    /// Tells a launcher its session ended (`crystal_agent_launcher_v1.reason`).
    pub fn agent_ended(&self, client: u64, object: u32, reason: u32) {
        self.input
            .locked()
            .agent_ended
            .push_back((client, object, reason));
        self.bell.ring(client);
    }
    pub fn take_files_request(&self) -> bool {
        std::mem::take(&mut self.input.locked().files_requested)
    }

    pub fn take_browser_request(&self) -> bool {
        std::mem::take(&mut self.input.locked().browser_requested)
    }
    #[cfg(test)]
    pub fn take_panel_request(&self) -> Option<u32> {
        self.input.locked().panel_requests.pop_front()
    }
    #[cfg(test)]
    pub fn take_window_menu_request(&self) -> Option<(u64, u32, i32, i32)> {
        self.input.locked().window_menu_requests.pop_front()
    }
    /// Whether the notification centre or a modal dialog is open (the desktop
    /// draws its scrim).
    pub fn scrim(&self) -> bool {
        matches!(
            self.input.locked().active_panel,
            Some(protocol::PANEL_NOTIFICATION_CENTRE | protocol::PANEL_MODAL)
        )
    }
    pub fn shell_ready(&self) -> bool {
        self.input.locked().shell_ready
    }
    pub fn forward_input(&self, event: InputEvent) {
        if let InputEvent::Key { key, pressed } = event {
            // Lock order is input before a11y, so read this first.
            let (listening, capturing) = {
                let hub = self.a11y.locked();
                (hub.reader_listening(), hub.reader_capturing())
            };
            let mut input = self.input.locked();
            input.reader_listening = listening;
            if capturing {
                // A reader mode (the item chooser) takes the keys. Apps
                // still see modifiers, so none sticks; Super+Ctrl keys and
                // the release of the key that opened the mode go on as
                // usual.
                let modifier = matches!(key, 29 | 97 | 42 | 54 | 56 | 100 | 125 | 126);
                let shortcut = input.super_down && input.ctrl_down;
                let opened = !pressed && input.reader_keys.contains(&key);
                drop(input);
                if !shortcut && !opened {
                    self.reader_key(key, pressed);
                    if !modifier {
                        return;
                    }
                }
            }
        }
        if !matches!(event, InputEvent::PointerMotion { .. }) {
            self.route_input(event);
            self.pass_reader_commands();
            self.bell.ring_clients();
            return;
        }
        // Motion is the most frequent event and usually concerns the client
        // under the pointer alone: wake every client only when it changed
        // shared state (a drag, focus, a window's state).
        let before = self.motion_view();
        self.route_input(event);
        let dragging = self.clipboard.locked().drag.is_some();
        self.ring_affected(before, dragging);
    }
    /// Hands screen reader keys to the broker, which queues them for the
    /// reader's connection.
    fn pass_reader_commands(&self) {
        let commands = std::mem::take(&mut self.input.locked().reader_commands);
        if commands.is_empty() {
            return;
        }
        let wake = {
            let mut hub = self.a11y.locked();
            for command in commands {
                hub.reader_command(command);
            }
            hub.take_wake()
        };
        for client in wake {
            self.bell.ring(client);
        }
    }
    /// Wakes every client when [`Self::motion_view`] moved from `before`
    /// (or `always`), otherwise only clients with queued events.
    fn ring_affected(&self, before: u64, always: bool) {
        if always || self.motion_view() != before {
            self.bell.ring_clients();
            return;
        }
        let queued: Vec<u64> = {
            let hub = self.input.locked();
            hub.queues
                .iter()
                .filter(|(_, queue)| !queue.is_empty())
                .map(|(&client, _)| client)
                .collect()
        };
        for client in queued {
            self.bell.ring(client);
        }
    }
    /// What pointer motion or an animation frame may change that clients
    /// other than the ones receiving events read, hashed.
    fn motion_view(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        let surfaces = self.surfaces.locked();
        let hub = self.input.locked();
        for surface in surfaces.iter() {
            (surface.client_id, surface.surface_id).hash(&mut hasher);
            (surface.maximized, surface.fullscreen, surface.minimized).hash(&mut hasher);
            (surface.workspace, surface.floating, surface.tiled).hash(&mut hasher);
        }
        hub.keyboard_focus.hash(&mut hasher);
        hub.active_workspace.hash(&mut hasher);
        hub.active_panel.hash(&mut hasher);
        hub.switcher.is_some().hash(&mut hasher);
        (hub.alt_tab.is_some(), hub.overview.is_some()).hash(&mut hasher);
        (
            hub.panel_requests.len(),
            hub.window_menu_requests.len(),
            hub.media_keys.len(),
        )
            .hash(&mut hasher);
        (hub.wm.layout_mode() == LayoutMode::Tiling).hash(&mut hasher);
        hub.wm.phone_front().hash(&mut hasher);
        hub.wm.workspace_occupancy().hash(&mut hasher);
        hasher.finish()
    }
    /// What the layer snapshots ([`Self::surfaces`]) and the scene around
    /// them read that pointer motion can change, hashed: motion that
    /// leaves it alone needs no new snapshots. While a button is held, a
    /// drag or resize runs, or a switcher is open, every motion counts.
    pub fn layers_key(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.motion_view().hash(&mut hasher);
        let now = Instant::now();
        let output = unpack_size(self.output_size.load(Ordering::Acquire));
        let surfaces = self.surfaces.locked();
        let hub = self.input.locked();
        let busy = hub.switcher.is_some()
            || hub.alt_tab.is_some()
            || hub.overview.is_some()
            || hub.resizing.is_some()
            || hub.wm.phone_drag().is_some()
            || hub.held_keys.iter().any(|key| (0x110..0x120).contains(key))
            || self.clipboard.locked().drag.is_some();
        if busy {
            (hub.pointer_x.to_bits(), hub.pointer_y.to_bits()).hash(&mut hasher);
        }
        hub.wm
            .snap_preview()
            .map(|rect| (rect.x, rect.y, rect.width, rect.height))
            .hash(&mut hasher);
        hub.snap_popup.is_some().hash(&mut hasher);
        hub.resize_hover.is_some().hash(&mut hasher);
        let (pointer_x, pointer_y) = (hub.pointer_x as i32, hub.pointer_y as i32);
        for surface in surfaces.iter() {
            let id = (surface.client_id, surface.surface_id);
            let rect = hub
                .wm
                .display_content_rect_at(id, output.0, now)
                .unwrap_or(Rect {
                    x: surface.x,
                    y: surface.y,
                    width: surface.width,
                    height: surface.height,
                });
            (rect.x, rect.y, rect.width, rect.height).hash(&mut hasher);
            // The title bar control under the pointer (`decoration_hover`).
            if surface.kind == SurfaceKind::Application
                && !surface.fullscreen
                && !surface.client_decorated
                && !hub.wm.is_phone()
            {
                let tiled = hub.wm.is_window_tiled(id);
                DecorationLayout::for_window(
                    rect,
                    WindowState {
                        maximized: surface.maximized && !tiled,
                        tiled,
                        ..WindowState::FLOATING
                    },
                )
                .control_at(pointer_x, pointer_y)
                .hash(&mut hasher);
            }
        }
        hasher.finish()
    }
    /// The lock screen takes the keyboard and pointer, or gives them back.
    /// Everything held is released first, as the releases go to the lock
    /// screen; at unlock the modifiers are taken from what is held then.
    pub fn set_session_locked(&self, locked: bool) {
        let output = unpack_size(self.output_size.load(Ordering::Acquire));
        let pointer = {
            let mut surfaces = self.surfaces.locked();
            let mut hub = self.input.locked();
            if hub.session_locked == locked {
                return;
            }
            if locked {
                lock_session(&mut hub, &mut surfaces, output, Instant::now());
                cancel_drag(&mut self.clipboard.locked());
            } else {
                unlock_session(&mut hub);
            }
            // Windows are suspended while locked and resume at unlock.
            sync_surfaces_into_wm(&mut hub, &surfaces);
            sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
            (hub.pointer_x, hub.pointer_y)
        };
        if !locked {
            // Whatever is under the pointer gets it back.
            self.route_input(InputEvent::PointerMotion {
                x: pointer.0,
                y: pointer.1,
            });
        }
        self.bell.ring_clients();
    }

    /// Follows input that goes to the lock screen, so that unlocking knows
    /// the pointer position, the modifiers, and what is held. Nothing
    /// reaches a client.
    pub fn track_locked_input(&self, event: InputEvent) {
        let mut hub = self.input.locked();
        track_held(&mut hub, event);
        match event {
            InputEvent::PointerMotion { x, y } => {
                hub.pointer_x = x;
                hub.pointer_y = y;
            }
            InputEvent::Modifiers {
                depressed,
                latched,
                locked,
                group,
            } => {
                hub.depressed_modifiers = depressed;
                hub.latched_modifiers = latched;
                hub.locked_modifiers = locked;
                hub.current_group = group;
            }
            _ => {}
        }
    }

    fn route_input(&self, event: InputEvent) {
        let (release, event) = {
            let mut hub = self.input.locked();
            let data_drag = hub.contact_drag.is_some()
                && (self.clipboard.locked().drag.as_ref()).is_some_and(|drag| !drag.dropped);
            contact_drag_input(&mut hub, event, data_drag)
        };
        if release {
            self.route_event(InputEvent::PointerButton {
                button: BTN_LEFT,
                pressed: false,
            });
        }
        if let Some(event) = event {
            self.route_event(event);
        }
    }

    fn route_event(&self, event: InputEvent) {
        let output = unpack_size(self.output_size.load(Ordering::Acquire));
        let now = Instant::now();
        let mut surfaces = self.surfaces.locked();
        let mut hub = self.input.locked();
        sync_surfaces_into_wm(&mut hub, &surfaces);
        let phone = hub.wm.is_phone();
        input_method::place_popups(&mut hub.ime, &mut surfaces, output, phone, true);
        let reserved = (hub.reserved_top, hub.reserved_bottom);
        release_stale_pointer_lock(&mut hub);
        if track_held(&mut hub, event) {
            return;
        }
        if let InputEvent::PointerDelta {
            dx,
            dy,
            unaccel_dx,
            unaccel_dy,
        } = event
        {
            // Relative motion goes to the client under the pointer, or the
            // one holding it locked.
            if let Some((client, _)) = hub.pointer_lock.or(hub.pointer_focus) {
                queue_input(
                    &mut hub,
                    client,
                    RoutedInput::RelativePointerMotion {
                        dx,
                        dy,
                        unaccel_dx,
                        unaccel_dy,
                    },
                );
            }
            return;
        }
        if hub.switcher.is_some() {
            route_switcher_input(&mut hub, &mut surfaces, event, now);
            return;
        }
        if hub.alt_tab.is_some() {
            route_alt_tab_input(&mut hub, &mut surfaces, event, output, now);
            return;
        }
        if hub.overview.is_some() {
            route_overview_input(&mut hub, &mut surfaces, event, output, now);
            return;
        }
        match event {
            InputEvent::PointerMotion { x, y } => {
                if hub.pointer_lock.is_some() {
                    // The pointer stays put; the motion reached the client
                    // as `InputEvent::PointerDelta`.
                    return;
                }
                hub.pointer_x = x;
                hub.pointer_y = y;
                // The focus follows the pointer from display to display.
                if hub.dragging.is_none()
                    && hub.resizing.is_none()
                    && hub.swap_dragging.is_none()
                    && let Some(head) = hub.wm.head_at(x, y, output)
                    && hub.wm.focus_head(head)
                {
                    hub.active_workspace = hub.wm.active_workspace();
                    let next_focus = hub.wm.focused();
                    set_keyboard_focus(&mut hub, next_focus);
                    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                }
                if let Some(swipe) = hub.home_swipe.as_mut().filter(|s| s.touch_id.is_none()) {
                    swipe.x = x;
                    swipe.y = y;
                    let (dx, dy) = (x - swipe.start_x, swipe.start_y - y);
                    // The front app follows the finger.
                    hub.wm.set_phone_drag(Some(PhoneDrag { dx, dy }));
                    return;
                }
                if hub.active_panel.is_some() {
                    // Modal shell panel: only shell popovers see the pointer.
                    let hit = if hub.active_panel == Some(protocol::PANEL_MENU) {
                        hit_menu(&surfaces, &hub)
                    } else {
                        hit_surface(&surfaces, &hub.wm, hub.active_workspace, x, y, true)
                    };
                    update_pointer_focus(&mut hub, hit);
                    if let Some((client, _, local_x, local_y)) = hit {
                        queue_input(
                            &mut hub,
                            client,
                            RoutedInput::PointerMotion {
                                x: local_x,
                                y: local_y,
                            },
                        );
                    }
                    return;
                }
                {
                    let mut clipboard = self.clipboard.locked();
                    if clipboard.drag.as_ref().is_some_and(|drag| !drag.dropped) {
                        if let Some(drag) = clipboard.drag.as_ref()
                            && let Some(icon) = drag.icon_surface
                            && let Some(surface) = surfaces.iter_mut().find(|surface| {
                                surface.client_id == drag.origin_client
                                    && surface.surface_id == icon
                            })
                        {
                            surface.x = x as i32 + drag.icon_offset.0;
                            surface.y = y as i32 + drag.icon_offset.1;
                        }
                        // The attached toplevel follows the pointer and is
                        // never a drop target.
                        let dragged = clipboard.drag.as_ref().and_then(|drag| {
                            drag.toplevel.map(|dragged| (drag.origin_client, dragged))
                        });
                        if let Some((client, dragged)) = dragged {
                            move_dragged_toplevel(
                                &mut hub,
                                &mut surfaces,
                                (client, dragged.surface),
                                (x as i32 - dragged.offset.0, y as i32 - dragged.offset.1),
                                (output, reserved),
                            );
                        }
                        let exclude = dragged.map(|(client, dragged)| (client, dragged.surface));
                        // Nor is the drag icon under the pointer.
                        let icon = clipboard.drag.as_ref().and_then(|drag| {
                            drag.icon_surface.map(|icon| (drag.origin_client, icon))
                        });
                        let hit =
                            stacked_candidates(&surfaces, &hub.wm, hub.active_workspace, false)
                                .filter(|surface| {
                                    let id = Some((surface.client_id, surface.surface_id));
                                    id != exclude && id != icon
                                })
                                .find(|surface| takes_hit(surface, &hub.wm, x, y))
                                .map(|surface| {
                                    (
                                        surface.client_id,
                                        surface.surface_id,
                                        x - f64::from(surface.x),
                                        y - f64::from(surface.y),
                                    )
                                });
                        route_drag_motion(&mut clipboard, hit);
                        update_pointer_focus(&mut hub, None);
                        return;
                    }
                }
                if let Some((drag_client, drag_surface)) = hub.swap_dragging {
                    let hovered = hit_window(&surfaces, &hub.wm, hub.active_workspace, x, y)
                        .map(|(c, s, _, _)| (c, s))
                        .filter(|&other| {
                            other != (drag_client, drag_surface) && hub.wm.is_window_tiled(other)
                        });
                    let preview = hovered.and_then(|id| hub.wm.window(id).map(|w| w.target_frame));
                    hub.wm.set_snap_preview(preview);
                    return;
                }
                if let Some(mut resize) = hub.resizing {
                    resize.desired = resize.size_at(x, y);
                    if !resize.in_flight && resize.desired != resize.sent {
                        send_resize_configure(&mut hub, &mut resize);
                    }
                    hub.resizing = Some(resize);
                    return;
                }
                if let Some(mut drag) = hub.dragging {
                    if !drag.moved {
                        if (x - drag.start_x).hypot(y - drag.start_y) < 4.0 {
                            return;
                        }
                        drag.moved = true;
                        hub.last_titlebar_click = None;
                        let id = (drag.client, drag.surface);
                        let was_maximized = hub.wm.window(id).is_some_and(|w| w.maximized);
                        if was_maximized {
                            if let Some(w) = hub.wm.window_mut(id) {
                                w.maximized = false;
                                w.snapped = None;
                            }
                            if let Some(window) = surfaces.iter_mut().find(|window| {
                                window.client_id == drag.client && window.surface_id == drag.surface
                            }) {
                                let old_w = f64::from(window.width.max(1));
                                window.maximized = false;
                                drag.offset_x = f64::from(window.width) * (drag.offset_x / old_w);
                            }
                            queue_input(
                                &mut hub,
                                drag.client,
                                RoutedInput::WindowState {
                                    surface: drag.surface,
                                    maximized: Some(false),
                                    fullscreen: None,
                                },
                            );
                        }
                    }
                    let new_x = (x - drag.offset_x) as i32;
                    let new_y = (y - drag.offset_y) as i32;
                    // The display under the pointer bounds the window.
                    let area = hub.wm.head_at(x, y, output).map_or_else(
                        || {
                            hub.wm
                                .window_area((drag.client, drag.surface), output, reserved)
                        },
                        |head| hub.wm.head_area(head, output, reserved),
                    );
                    let window = surfaces.iter_mut().find(|window| {
                        window.client_id == drag.client && window.surface_id == drag.surface
                    });
                    let (size, client_decorated) =
                        window.as_ref().map_or(((300u32, 120u32), false), |window| {
                            ((window.width, window.height), window.client_decorated)
                        });
                    let wanted = frame_of(
                        Rect {
                            x: new_x,
                            y: new_y,
                            width: size.0,
                            height: size.1,
                        },
                        false,
                        false,
                        client_decorated,
                    );
                    // The title bar never leaves the work area: dropped
                    // under the taskbar, it could not be grabbed again.
                    let frame = wm::reachable_frame(area, wanted);
                    if let Some(window) = window {
                        let next_x = new_x + (frame.x - wanted.x);
                        let next_y = new_y + (frame.y - wanted.y);
                        let dx = (next_x - window.x) as f32;
                        let dy = (next_y - window.y) as f32;
                        window.x = next_x;
                        window.y = next_y;
                        if dx != 0.0 || dy != 0.0 {
                            let total_h = f64::from(frame.height.max(1));
                            let grab_v =
                                ((y - f64::from(frame.y)).clamp(0.0, total_h) / total_h) as f32;
                            hub.wm.jelly_impulse(
                                (drag.client, drag.surface),
                                dx,
                                dy,
                                grab_v,
                                Instant::now(),
                            );
                        }
                    }
                    follow_anchors(&mut surfaces);
                    if let Some(w) = hub.wm.window_mut((drag.client, drag.surface)) {
                        w.float_frame = frame;
                        w.target_frame = frame;
                        w.snapped = None;
                    }
                    let target = wm::snap_target_at(area, x, y);
                    drag.snap_target = target;
                    hub.dragging = Some(drag);
                    hub.wm
                        .set_snap_preview(target.map(|t| wm::snap_rect(area, t)));
                    return;
                }
                // Hot corners: trigger once on entering a configured corner, re-arm on leaving.
                if !hub.wm.is_phone() && hub.active_panel.is_none() {
                    let w = f64::from(output.0);
                    let h = f64::from(output.1);
                    // A corner another display adjoins is a way through.
                    let open_right = hub.wm.head_at(w, y, output).is_none();
                    let in_corner = [
                        x <= 4.0 && y <= 4.0,
                        open_right && x >= w - 5.0 && y <= 4.0,
                        x <= 4.0 && y >= h - 5.0,
                        open_right && x >= w - 5.0 && y >= h - 5.0,
                    ];
                    let far_from_corner = [
                        x > 24.0 || y > 24.0,
                        x < w - 25.0 || y > 24.0,
                        x > 24.0 || y < h - 25.0,
                        x < w - 25.0 || y < h - 25.0,
                    ];
                    let actions = [
                        hub.hot_corners.top_left,
                        hub.hot_corners.top_right,
                        hub.hot_corners.bottom_left,
                        hub.hot_corners.bottom_right,
                    ];
                    for i in 0..4 {
                        if far_from_corner[i] {
                            hub.hot_corner_armed[i] = true;
                        } else if in_corner[i] && hub.hot_corner_armed[i] {
                            hub.hot_corner_armed[i] = false;
                            match actions[i] {
                                crystal_config::HotCornerAction::None => {}
                                crystal_config::HotCornerAction::Overview => {
                                    open_overview(&mut hub, &surfaces, output, now);
                                    return;
                                }
                                crystal_config::HotCornerAction::Start => {
                                    toggle_start(&mut hub, protocol::PANEL_START);
                                    return;
                                }
                                crystal_config::HotCornerAction::QuickSettings => {
                                    hub.active_panel = (hub.active_panel
                                        != Some(protocol::PANEL_QUICK_SETTINGS))
                                    .then_some(protocol::PANEL_QUICK_SETTINGS);
                                    let panel = hub.active_panel.unwrap_or(protocol::PANEL_CLOSE);
                                    hub.request_panel(panel);
                                    return;
                                }
                                crystal_config::HotCornerAction::Notifications => {
                                    hub.active_panel = (hub.active_panel
                                        != Some(protocol::PANEL_NOTIFICATION_CENTRE))
                                    .then_some(protocol::PANEL_NOTIFICATION_CENTRE);
                                    let panel = hub.active_panel.unwrap_or(protocol::PANEL_CLOSE);
                                    hub.request_panel(panel);
                                    return;
                                }
                                crystal_config::HotCornerAction::ShowDesktop => {
                                    hub.wm.toggle_show_desktop(output, reserved, now);
                                    let next_focus = hub.wm.focused();
                                    set_keyboard_focus(&mut hub, next_focus);
                                    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                                    return;
                                }
                                crystal_config::HotCornerAction::Lock => {
                                    close_panel(&mut hub);
                                    hub.lock_requested = true;
                                    return;
                                }
                            }
                        }
                    }
                }
                // Windows 11-style Snap Layouts popover: hover zones or dismiss on leave.
                if let Some(mut popup) = hub.snap_popup {
                    let ix = x as i32;
                    let iy = y as i32;
                    if wm::snap_popup_contains_or_bridge(popup, ix, iy) {
                        let zone = wm::snap_popup_zone_at(popup.rect, ix, iy);
                        popup.hovered_zone = zone;
                        hub.snap_popup = Some(popup);
                        let area = hub.wm.window_area(popup.window, output, reserved);
                        hub.wm
                            .set_snap_preview(zone.map(|t| wm::snap_rect(area, t)));
                        update_pointer_focus(&mut hub, None);
                        return;
                    }
                    hub.snap_popup = None;
                    hub.wm.set_snap_preview(None);
                }
                refresh_resize_hover(&mut hub, &surfaces);
                // The border belongs to Crystal, not to the window under it.
                let hit = hit_window(&surfaces, &hub.wm, hub.active_workspace, x, y)
                    .filter(|_| hub.resize_hover.is_none());
                // Hovering a floating window's maximize button arms the Snap Layouts popover.
                let max_hover = hit.and_then(|(c, s, _, local_y)| {
                    if local_y >= 0.0 || hub.wm.is_phone() || hub.wm.is_window_tiled((c, s)) {
                        return None;
                    }
                    let win = surfaces.iter().find(|w| {
                        w.client_id == c && w.surface_id == s && w.kind == SurfaceKind::Application
                    })?;
                    if win.fullscreen || win.client_decorated {
                        return None;
                    }
                    let layout = DecorationLayout::for_window(
                        content_rect(win),
                        WindowState {
                            maximized: win.maximized,
                            ..WindowState::FLOATING
                        },
                    );
                    (layout.control_at(x as i32, y as i32) == Some(DecorationControl::Maximize))
                        .then_some(((c, s), layout.maximize))
                });
                match (max_hover, hub.snap_hover) {
                    (Some((id, btn)), Some((prev_id, _, _))) if id == prev_id => {
                        if let Some(slot) = &mut hub.snap_hover {
                            slot.1 = btn;
                        }
                    }
                    (Some((id, btn)), _) => {
                        hub.snap_hover = Some((id, btn, now + wm::SNAP_POPUP_HOVER_DELAY));
                    }
                    (None, _) => {
                        hub.snap_hover = None;
                    }
                }
                let content = hit.filter(|(_, _, _, local_y)| *local_y >= 0.0);
                update_pointer_focus(&mut hub, content);
                if let Some((client, _, local_x, local_y)) = content {
                    queue_input(
                        &mut hub,
                        client,
                        RoutedInput::PointerMotion {
                            x: local_x,
                            y: local_y,
                        },
                    );
                }
            }
            InputEvent::PointerButton { button, pressed } => {
                const BTN_RIGHT: u32 = 0x111;
                // A click outside the client holding a popup grab closes
                // its popups and goes nowhere else (xdg_popup.grab).
                if !pressed && hub.popup_dismiss_button == Some(button) {
                    hub.popup_dismiss_button = None;
                    return;
                }
                if pressed
                    && let Some(&(grab_client, _, _)) = hub.popup_grabs.first()
                    && hub
                        .pointer_focus
                        .is_none_or(|(client, _)| client != grab_client)
                {
                    end_popup_grab(&mut hub);
                    let next = hub.wm.focused();
                    set_keyboard_focus(&mut hub, next);
                    hub.popup_dismiss_button = Some(button);
                    return;
                }
                hub.super_tap = false;
                hub.snap_hover = None;
                if let Some(popup) = hub.snap_popup
                    && pressed
                {
                    let px = hub.pointer_x as i32;
                    let py = hub.pointer_y as i32;
                    if button == BTN_LEFT
                        && let Some(target) = wm::snap_popup_zone_at(popup.rect, px, py)
                    {
                        hub.snap_popup = None;
                        hub.wm.set_snap_preview(None);
                        if hub
                            .wm
                            .snap_window(popup.window, target, output, reserved, now)
                        {
                            let max_state = hub.wm.window(popup.window).map(|w| w.maximized);
                            if let Some(max) = max_state {
                                queue_input(
                                    &mut hub,
                                    popup.window.0,
                                    RoutedInput::WindowState {
                                        surface: popup.window.1,
                                        maximized: Some(max),
                                        fullscreen: None,
                                    },
                                );
                            }
                            sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                        }
                        return;
                    }
                    hub.snap_popup = None;
                    hub.wm.set_snap_preview(None);
                }
                if let Some(swipe) = hub.home_swipe.filter(|s| s.touch_id.is_none()) {
                    if !pressed {
                        hub.home_swipe = None;
                        hub.wm.set_phone_drag(None);
                        let gesture = phone::resolve_home_swipe(
                            hub.pointer_x - swipe.start_x,
                            swipe.start_y - hub.pointer_y,
                        );
                        apply_home_gesture(&mut hub, &mut surfaces, gesture, output);
                    }
                    return;
                }
                if button == BTN_LEFT && pressed && home_bar_at(&hub, output, hub.pointer_y) {
                    hub.home_swipe = Some(HomeSwipe {
                        touch_id: None,
                        start_x: hub.pointer_x,
                        start_y: hub.pointer_y,
                        x: hub.pointer_x,
                        y: hub.pointer_y,
                    });
                    update_pointer_focus(&mut hub, None);
                    return;
                }
                if hub.active_panel.is_some() {
                    if hub.active_panel == Some(protocol::PANEL_MENU) {
                        // The menu owns its transparent dismiss area, too.
                        // Refresh the hit even if the pointer has not moved
                        // since the menu was mapped.
                        let hit = hit_menu(&surfaces, &hub);
                        update_pointer_focus(&mut hub, hit);
                    }
                    match hub.pointer_focus {
                        Some((client, _)) => queue_input(
                            &mut hub,
                            client,
                            RoutedInput::PointerButton { button, pressed },
                        ),
                        // Clicking outside the open panel dismisses it, except
                        // for modal dialogs which must be explicitly dismissed.
                        None if pressed && hub.active_panel != Some(protocol::PANEL_MODAL) => {
                            close_panel(&mut hub);
                        }
                        None => {}
                    }
                    return;
                }
                if button == BTN_LEFT && !pressed {
                    let mut clipboard = self.clipboard.locked();
                    if let Some(drag) = clipboard.drag.as_mut()
                        && !drag.dropped
                    {
                        drag.dropped = true;
                        // The drop takes the release: the source, which
                        // pressed it, no longer holds the button (it would
                        // stay "held" for window moves and the agent's input).
                        hub.client_buttons.retain(|&(_, held)| held != button);
                        let target = drag.target;
                        let source = drag.source.clone();
                        if let Some((client, _)) = target {
                            clipboard.push(client, ClipboardEvent::DragDrop);
                        }
                        if let Some(source) = source {
                            clipboard.push(
                                source.client,
                                ClipboardEvent::DropPerformed {
                                    source: source.source,
                                },
                            );
                            if target.is_none() {
                                clipboard.push(
                                    source.client,
                                    ClipboardEvent::Cancelled {
                                        source: source.source,
                                    },
                                );
                                clipboard.drag = None;
                            }
                        } else {
                            clipboard.drag = None;
                        }
                        return;
                    }
                }
                if button == BTN_RIGHT && pressed && !hub.wm.is_phone() {
                    let px = hub_pointer_x(&hub);
                    let py = hub_pointer_y(&hub);
                    let hit = hit_window(&surfaces, &hub.wm, hub.active_workspace, px, py);
                    if let Some((client, surface, _, _)) = hit
                        && let Some(index) = surfaces.iter().position(|window| {
                            window.client_id == client
                                && window.surface_id == surface
                                && window.kind == SurfaceKind::Application
                        })
                    {
                        let window = surfaces.remove(index);
                        surfaces.push(window);
                        hub.wm.set_focused(Some((client, surface)));
                        set_keyboard_focus(&mut hub, Some((client, surface)));
                        let window = surfaces.last().expect("raised window must exist");
                        let id = (client, surface);
                        let tiled = hub.wm.is_window_tiled(id);
                        if hub.super_down && !tiled && !window.maximized && !window.fullscreen {
                            let start = content_rect(window);
                            begin_resize(&mut hub, id, (px, py), start, ResizeEdges::BOTTOM_RIGHT);
                            update_pointer_focus(&mut hub, None);
                            return;
                        }
                        if !hub.super_down && !window.fullscreen {
                            let layout = DecorationLayout::for_window(
                                Rect {
                                    x: window.x,
                                    y: window.y,
                                    width: window.width,
                                    height: window.height,
                                },
                                WindowState {
                                    maximized: window.maximized && !tiled,
                                    tiled,
                                    ..WindowState::FLOATING
                                },
                            );
                            if layout.draggable_at(px as i32, py as i32)
                                || layout.control_at(px as i32, py as i32).is_some()
                            {
                                hub.request_window_menu((client, surface, px as i32, py as i32));
                                update_pointer_focus(&mut hub, None);
                                return;
                            }
                        }
                    }
                }
                if button == BTN_RIGHT && !pressed && hub.resizing.is_some() {
                    end_resize(&mut hub);
                    refresh_resize_hover(&mut hub, &surfaces);
                    return;
                }
                if button == BTN_LEFT && pressed {
                    let px = hub_pointer_x(&hub);
                    let py = hub_pointer_y(&hub);
                    if !hub.super_down
                        && let Some((id, edges)) =
                            resize_hit(&surfaces, &hub.wm, hub.active_workspace, px, py)
                        && let Some(index) = surfaces
                            .iter()
                            .position(|w| (w.client_id, w.surface_id) == id)
                    {
                        let window = surfaces.remove(index);
                        let start = content_rect(&window);
                        surfaces.push(window);
                        hub.wm.set_focused(Some(id));
                        set_keyboard_focus(&mut hub, Some(id));
                        begin_resize(&mut hub, id, (px, py), start, edges);
                        update_pointer_focus(&mut hub, None);
                        return;
                    }
                    let hit = hit_window(&surfaces, &hub.wm, hub.active_workspace, px, py);
                    if let Some((client, surface, local_x, local_y)) = hit {
                        if let Some(index) = surfaces.iter().position(|window| {
                            window.client_id == client && window.surface_id == surface
                        }) {
                            if matches!(
                                surfaces[index].kind,
                                SurfaceKind::Wallpaper
                                    | SurfaceKind::Desktop
                                    | SurfaceKind::Panel
                                    | SurfaceKind::Popup
                                    | SurfaceKind::Subsurface
                                    | SurfaceKind::TrayPopup
                                    | SurfaceKind::Notification
                                    | SurfaceKind::Overlay
                            ) {
                                queue_input(
                                    &mut hub,
                                    client,
                                    RoutedInput::PointerButton { button, pressed },
                                );
                                return;
                            }
                            let window = surfaces.remove(index);
                            surfaces.push(window);
                        }
                        let id = (client, surface);
                        hub.wm.set_focused(Some(id));
                        set_keyboard_focus(&mut hub, Some(id));
                        let window = surfaces.last().expect("raised window must exist");
                        // Phone apps have no title bar, borders, or drags; a
                        // client-decorated window handles its own (it asks for
                        // moves and resizes). Super+drag still moves it.
                        if hub.wm.is_phone() || (window.client_decorated && !hub.super_down) {
                            queue_input(
                                &mut hub,
                                client,
                                RoutedInput::PointerButton { button, pressed },
                            );
                            return;
                        }
                        let tiled = hub.wm.is_window_tiled(id);
                        let layout = DecorationLayout::for_window(
                            Rect {
                                x: window.x,
                                y: window.y,
                                width: window.width,
                                height: window.height,
                            },
                            WindowState {
                                maximized: window.maximized && !tiled,
                                tiled,
                                ..WindowState::FLOATING
                            },
                        );
                        if !window.fullscreen
                            && let Some(control) = layout.control_at(px as i32, py as i32)
                        {
                            hub.pressed_decoration = Some((client, surface, control));
                            update_pointer_focus(&mut hub, None);
                            return;
                        }
                        if tiled {
                            if hub.super_down
                                || (!window.fullscreen && layout.draggable_at(px as i32, py as i32))
                            {
                                hub.swap_dragging = Some(id);
                                update_pointer_focus(&mut hub, None);
                                return;
                            }
                        } else {
                            if !hub.super_down
                                && !window.fullscreen
                                && layout.draggable_at(px as i32, py as i32)
                            {
                                if let Some((last_c, last_s, last_at, last_x, last_y)) =
                                    hub.last_titlebar_click
                                    && (last_c, last_s) == id
                                    && now.saturating_duration_since(last_at)
                                        <= Duration::from_millis(400)
                                    && (px - last_x).hypot(py - last_y) <= 6.0
                                {
                                    hub.last_titlebar_click = None;
                                    let next_max = !window.maximized;
                                    toggle_floating_maximize(
                                        &mut hub,
                                        &mut surfaces,
                                        id,
                                        next_max,
                                        output,
                                        now,
                                    );
                                    update_pointer_focus(&mut hub, None);
                                    return;
                                }
                                hub.last_titlebar_click = Some((client, surface, now, px, py));
                            }
                            if hub.super_down
                                || (!window.fullscreen && layout.draggable_at(px as i32, py as i32))
                            {
                                hub.dragging = Some(MoveDrag {
                                    client,
                                    surface,
                                    offset_x: local_x,
                                    offset_y: local_y,
                                    start_x: px,
                                    start_y: py,
                                    moved: false,
                                    snap_target: None,
                                });
                                update_pointer_focus(&mut hub, None);
                                return;
                            }
                        }
                    }
                }
                if button == BTN_LEFT && !pressed {
                    if let Some((drag_client, drag_surface)) = hub.swap_dragging.take() {
                        hub.wm.set_snap_preview(None);
                        let px = hub_pointer_x(&hub);
                        let py = hub_pointer_y(&hub);
                        if let Some((other_c, other_s, _, _)) =
                            hit_window(&surfaces, &hub.wm, hub.active_workspace, px, py)
                            && (other_c, other_s) != (drag_client, drag_surface)
                            && hub.wm.is_window_tiled((other_c, other_s))
                            && hub.wm.swap_windows(
                                (drag_client, drag_surface),
                                (other_c, other_s),
                                output,
                                reserved,
                                now,
                            )
                        {
                            sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                        }
                        return;
                    }
                    if let Some((client, surface, control)) = hub.pressed_decoration.take() {
                        let id = (client, surface);
                        let tiled = hub.wm.is_window_tiled(id);
                        let release_matches = surfaces
                            .iter()
                            .find(|window| {
                                window.client_id == client && window.surface_id == surface
                            })
                            .is_some_and(|window| {
                                DecorationLayout::for_window(
                                    Rect {
                                        x: window.x,
                                        y: window.y,
                                        width: window.width,
                                        height: window.height,
                                    },
                                    WindowState {
                                        maximized: window.maximized && !tiled,
                                        tiled,
                                        ..WindowState::FLOATING
                                    },
                                )
                                .control_at(hub.pointer_x as i32, hub.pointer_y as i32)
                                    == Some(control)
                            });
                        if release_matches {
                            match control {
                                DecorationControl::Minimize => {
                                    if let Some(window) = surfaces.iter_mut().find(|window| {
                                        window.client_id == client && window.surface_id == surface
                                    }) {
                                        window.minimized = true;
                                    }
                                    if let Some(w) = hub.wm.window_mut(id) {
                                        w.minimized = true;
                                    }
                                    let active_ws = hub.active_workspace;
                                    hub.wm
                                        .relayout_workspace(active_ws, output, reserved, now, true);
                                    set_keyboard_focus(&mut hub, None);
                                    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                                }
                                DecorationControl::Maximize => {
                                    let maximized = surfaces
                                        .iter()
                                        .find(|window| {
                                            window.client_id == client
                                                && window.surface_id == surface
                                        })
                                        .is_some_and(|window| window.maximized);
                                    toggle_floating_maximize(
                                        &mut hub,
                                        &mut surfaces,
                                        id,
                                        !maximized,
                                        output,
                                        now,
                                    );
                                }
                                DecorationControl::Close => {
                                    queue_input(&mut hub, client, RoutedInput::Close { surface });
                                }
                            }
                        }
                        hub.dragging = None;
                        hub.resizing = None;
                        return;
                    }
                    if let Some(drag) = hub.dragging.take() {
                        hub.wm.set_snap_preview(None);
                        // Dropped on another display: the window joins the
                        // workspace shown there.
                        let pointer = (hub.pointer_x, hub.pointer_y);
                        if drag.moved
                            && hub.wm.window_dropped(
                                (drag.client, drag.surface),
                                pointer,
                                output,
                                reserved,
                                now,
                            )
                        {
                            hub.active_workspace = hub.wm.active_workspace();
                            sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                        } else {
                            update_surface_heads(&mut hub, &surfaces);
                        }
                        if let Some(target) = drag.snap_target {
                            let id = (drag.client, drag.surface);
                            if hub.wm.snap_window(id, target, output, reserved, now) {
                                if target == SnapTarget::Maximize {
                                    queue_input(
                                        &mut hub,
                                        drag.client,
                                        RoutedInput::WindowState {
                                            surface: drag.surface,
                                            maximized: Some(true),
                                            fullscreen: None,
                                        },
                                    );
                                }
                                sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                            }
                        }
                        hub.resizing = None;
                        return;
                    }
                    if hub.resizing.is_some() {
                        end_resize(&mut hub);
                        refresh_resize_hover(&mut hub, &surfaces);
                        return;
                    }
                }
                if let Some((client, _)) = hub.pointer_focus {
                    queue_input(
                        &mut hub,
                        client,
                        RoutedInput::PointerButton { button, pressed },
                    );
                }
            }
            InputEvent::Gesture(gesture) => {
                if handle_touchpad_gesture(&mut hub, &mut surfaces, gesture, output, reserved, now)
                {
                    return;
                }
                use crystal_sys::input::Gesture;
                let begins = matches!(
                    gesture,
                    Gesture::SwipeBegin { .. }
                        | Gesture::PinchBegin { .. }
                        | Gesture::HoldBegin { .. }
                );
                if begins {
                    hub.gesture_target = hub.pointer_focus;
                }
                let Some((client, surface)) = hub.gesture_target else {
                    return;
                };
                if matches!(
                    gesture,
                    Gesture::SwipeEnd { .. } | Gesture::PinchEnd { .. } | Gesture::HoldEnd { .. }
                ) {
                    hub.gesture_target = None;
                }
                queue_input(&mut hub, client, RoutedInput::Gesture { gesture, surface });
            }
            InputEvent::TouchDown { id, x, y } => {
                const MAX_TOUCH_POINTS: usize = 16;
                if hub.home_swipe.is_some() {
                    return;
                }
                if hub.touch_points.is_empty() && home_bar_at(&hub, output, y) {
                    hub.home_swipe = Some(HomeSwipe {
                        touch_id: Some(id),
                        start_x: x,
                        start_y: y,
                        x,
                        y,
                    });
                    return;
                }
                let hit = hit_window(&surfaces, &hub.wm, hub.active_workspace, x, y).filter(
                    |&(client, _, _, local_y)| {
                        local_y >= 0.0 && hub.touch_clients.get(&client) > Some(&0)
                    },
                );
                let Some((client, surface, local_x, local_y)) = hit else {
                    return;
                };
                if hub.touch_points.len() >= MAX_TOUCH_POINTS {
                    return;
                }
                let origin = ((x - local_x) as i32, (y - local_y) as i32);
                hub.touch_points.insert(
                    id,
                    TouchPoint {
                        client,
                        surface,
                        origin,
                        at: (x, y),
                    },
                );
                // A touch raises and focuses its window, as a click does.
                if let Some(index) = surfaces.iter().position(|window| {
                    window.client_id == client
                        && window.surface_id == surface
                        && window.kind == SurfaceKind::Application
                }) {
                    let window = surfaces.remove(index);
                    surfaces.push(window);
                    hub.wm.set_focused(Some((client, surface)));
                    set_keyboard_focus(&mut hub, Some((client, surface)));
                }
                mark_touch(&mut hub, client);
                queue_input(
                    &mut hub,
                    client,
                    RoutedInput::TouchDown {
                        id,
                        surface,
                        x: local_x,
                        y: local_y,
                    },
                );
            }
            InputEvent::TouchMotion { id, x, y } => {
                if let Some(swipe) = hub.home_swipe.as_mut().filter(|s| s.touch_id == Some(id)) {
                    swipe.x = x;
                    swipe.y = y;
                    let (dx, dy) = (x - swipe.start_x, swipe.start_y - y);
                    hub.wm.set_phone_drag(Some(PhoneDrag { dx, dy }));
                    return;
                }
                if let Some(point) = hub.touch_points.get_mut(&id) {
                    point.at = (x, y);
                    let TouchPoint {
                        client,
                        surface,
                        origin,
                        ..
                    } = *point;
                    let (x, y) = (x - f64::from(origin.0), y - f64::from(origin.1));
                    let routed = RoutedInput::TouchMotion { id, surface, x, y };
                    mark_touch(&mut hub, client);
                    queue_input(&mut hub, client, routed);
                }
            }
            InputEvent::TouchUp { id } => {
                if let Some(swipe) = hub.home_swipe.filter(|s| s.touch_id == Some(id)) {
                    hub.home_swipe = None;
                    hub.wm.set_phone_drag(None);
                    let gesture =
                        phone::resolve_home_swipe(swipe.x - swipe.start_x, swipe.start_y - swipe.y);
                    apply_home_gesture(&mut hub, &mut surfaces, gesture, output);
                    return;
                }
                if let Some(TouchPoint { client, .. }) = hub.touch_points.remove(&id) {
                    mark_touch(&mut hub, client);
                    queue_input(&mut hub, client, RoutedInput::TouchUp { id });
                }
            }
            InputEvent::Tablet(event) => tablet::route(&mut hub, &mut surfaces, event),
            InputEvent::TouchFrame | InputEvent::TouchCancel => {
                let cancel = event == InputEvent::TouchCancel;
                if cancel && hub.home_swipe.is_some_and(|s| s.touch_id.is_some()) {
                    hub.home_swipe = None;
                    hub.wm.set_phone_drag(None);
                }
                let mut clients = std::mem::take(&mut hub.touch_dirty);
                if cancel {
                    clients.extend(hub.touch_points.drain().map(|(_, point)| point.client));
                    clients.sort_unstable();
                    clients.dedup();
                }
                for client in clients {
                    let routed = if cancel {
                        RoutedInput::TouchCancel
                    } else {
                        RoutedInput::TouchFrame
                    };
                    queue_input(&mut hub, client, routed);
                }
            }
            InputEvent::PointerAxisStop { axis } => {
                if let Some((client, _)) = hub.pointer_focus {
                    queue_input(&mut hub, client, RoutedInput::PointerAxisStop { axis });
                }
            }
            InputEvent::PointerAxis {
                axis,
                value,
                source,
                v120,
                inverted,
            } => {
                if hub.super_down && value.abs() > 0.01 {
                    let delta = if value > 0.0 { 1 } else { -1 };
                    if hub.wm.step_workspace(delta, output, reserved, now) {
                        hub.active_workspace = hub.wm.active_workspace();
                        hub.pointer_focus = None;
                        let next_focus = hub.wm.focused();
                        set_keyboard_focus(&mut hub, next_focus);
                        sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                    }
                    return;
                }
                if let Some((client, _)) = hub.pointer_focus {
                    queue_input(
                        &mut hub,
                        client,
                        RoutedInput::PointerAxis {
                            axis,
                            value,
                            source,
                            v120,
                            inverted,
                        },
                    );
                }
            }
            InputEvent::Key { key, pressed } => {
                if matches!(key, 42 | 54) {
                    hub.shift_down = pressed;
                }
                if matches!(key, 29 | 97) {
                    hub.ctrl_down = pressed;
                }
                if key == 56 || (key == 100 && hub.right_alt_plain) {
                    hub.alt_down = pressed;
                }
                if !pressed && hub.reader_keys.remove(&key) {
                    return;
                }
                if pressed
                    && hub.reader_listening
                    && hub.super_down
                    && hub.alt_down
                    && !hub.ctrl_down
                    && let Some(command) = a11y::wire::command_for_key(key, hub.shift_down)
                {
                    // The screen reader's keys (`crystal_a11y_consumer_v1.
                    // command`): apps see neither the press nor the release.
                    hub.super_tap = false;
                    hub.reader_keys.insert(key);
                    if hub.reader_commands.len() < a11y::MAX_QUEUED_COMMANDS {
                        hub.reader_commands.push_back(command);
                    }
                    return;
                }
                if !hub.portal_shortcuts.is_empty() && hub.keyboard_grab.is_none() {
                    let mods = u32::from(hub.shift_down)
                        | (u32::from(hub.ctrl_down) << 1)
                        | (u32::from(hub.alt_down) << 2)
                        | (u32::from(hub.super_down) << 3);
                    if pressed {
                        let matched: Vec<u32> = hub
                            .portal_shortcuts
                            .iter()
                            .filter(|&&(_, m, k)| k == key && m == mods)
                            .map(|&(id, _, _)| id)
                            .collect();
                        if !matched.is_empty() {
                            hub.super_tap = false;
                            for id in matched {
                                hub.active_portal_shortcuts.insert(id);
                                if hub.shortcut_events.len() < 64 {
                                    hub.shortcut_events.push_back((id, 1));
                                }
                            }
                            return;
                        }
                    } else {
                        let released: Vec<u32> = hub
                            .portal_shortcuts
                            .iter()
                            .filter(|&&(id, _, k)| {
                                k == key && hub.active_portal_shortcuts.contains(&id)
                            })
                            .map(|&(id, _, _)| id)
                            .collect();
                        if !released.is_empty() {
                            for id in released {
                                hub.active_portal_shortcuts.remove(&id);
                                if hub.shortcut_events.len() < 64 {
                                    hub.shortcut_events.push_back((id, 0));
                                }
                            }
                            return;
                        }
                    }
                }
                if hub.keyboard_grab.is_none()
                    && let Some(focused) = hub.keyboard_focus
                    && hub.shortcut_inhibitors.contains(&focused)
                {
                    queue_input(&mut hub, focused.0, RoutedInput::Key { key, pressed });
                    return;
                }
                if u16::try_from(key).is_ok_and(|key| crystal_sys::input::MEDIA_KEYS.contains(&key))
                {
                    // The shell owns volume and brightness; windows never
                    // see these keys. Repeats arrive as further presses.
                    if pressed && hub.media_keys.len() < MAX_MEDIA_KEYS {
                        hub.media_keys.push_back(key);
                    }
                    return;
                }
                if matches!(key, 125 | 126) || (key == 100 && !hub.right_alt_plain) {
                    if pressed && !hub.super_down {
                        hub.super_tap = true;
                    } else if !pressed && std::mem::take(&mut hub.super_tap) {
                        toggle_start(&mut hub, protocol::PANEL_START);
                    }
                    hub.super_down = pressed;
                    return;
                }
                if pressed {
                    hub.super_tap = false;
                }
                if pressed
                    && key == 15
                    && hub.alt_down
                    && !hub.super_down
                    && !hub.ctrl_down
                    && !hub.wm.is_phone()
                {
                    // Alt+Tab: the desktop switcher (it closes from
                    // `route_alt_tab_input` when Alt goes up).
                    open_alt_tab(&mut hub, &surfaces, output, now);
                    return;
                }
                if pressed {
                    let mods = u8::from(hub.shift_down)
                        | (u8::from(hub.ctrl_down) << 1)
                        | (u8::from(hub.alt_down) << 2)
                        | (u8::from(hub.super_down) << 3);
                    if let Some(action) =
                        crystal_config::shortcut_action_for(&hub.shortcuts, mods, key)
                    {
                        use crystal_config::ShortcutAction;
                        match action {
                            ShortcutAction::StartSearch => {
                                toggle_start(&mut hub, protocol::PANEL_START_SEARCH);
                            }
                            ShortcutAction::OpenTerminal => {
                                close_panel(&mut hub);
                                hub.terminal_requested = true;
                            }
                            ShortcutAction::OpenFiles => {
                                close_panel(&mut hub);
                                hub.files_requested = true;
                            }
                            ShortcutAction::OpenBrowser => {
                                close_panel(&mut hub);
                                hub.browser_requested = true;
                            }
                            ShortcutAction::LockScreen => {
                                close_panel(&mut hub);
                                hub.lock_requested = true;
                            }
                            ShortcutAction::Screenshot => {
                                close_panel(&mut hub);
                                hub.capture_launches[CaptureLaunch::Screenshot.wire() as usize] =
                                    true;
                            }
                            ShortcutAction::CloseWindow => {
                                if let Some((client, surface)) = hub.keyboard_focus {
                                    queue_input(&mut hub, client, RoutedInput::Close { surface });
                                }
                            }
                            ShortcutAction::ClipboardHistory => {
                                if !hub.wm.is_phone() {
                                    hub.active_panel = (hub.active_panel
                                        != Some(protocol::PANEL_CLIPBOARD))
                                    .then_some(protocol::PANEL_CLIPBOARD);
                                    let panel = hub.active_panel.unwrap_or(protocol::PANEL_CLOSE);
                                    hub.request_panel(panel);
                                }
                            }
                            ShortcutAction::FlipSplit => {
                                if hub.wm.toggle_split(output, reserved, now) {
                                    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                                }
                            }
                            ShortcutAction::ToggleFullscreen => {
                                if let Some((client, surface)) = hub.keyboard_focus {
                                    let next_full = surfaces
                                        .iter()
                                        .find(|w| w.client_id == client && w.surface_id == surface)
                                        .is_some_and(|w| !w.fullscreen);
                                    if let Some(w) = surfaces
                                        .iter_mut()
                                        .find(|w| w.client_id == client && w.surface_id == surface)
                                    {
                                        w.fullscreen = next_full;
                                    }
                                    if let Some(w) = hub.wm.window_mut((client, surface)) {
                                        w.fullscreen = next_full;
                                    }
                                    let ws = hub
                                        .wm
                                        .window((client, surface))
                                        .map_or(hub.active_workspace, |w| w.workspace);
                                    hub.wm.relayout_workspace(ws, output, reserved, now, false);
                                    queue_input(
                                        &mut hub,
                                        client,
                                        RoutedInput::WindowState {
                                            surface,
                                            maximized: None,
                                            fullscreen: Some(next_full),
                                        },
                                    );
                                    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                                }
                            }
                            ShortcutAction::ToggleLayout => {
                                hub.wm.toggle_layout_mode(output, reserved, now);
                                sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                            }
                            ShortcutAction::SwitchKeyboardLayout => {
                                if hub.num_layouts > 1 {
                                    let next_group = (hub.current_group + 1) % hub.num_layouts;
                                    hub.current_group = next_group;
                                    if hub.per_window_layout
                                        && let Some(win) = hub.keyboard_focus
                                    {
                                        hub.window_layouts.insert(win, next_group);
                                    }
                                    hub.pending_group_change = Some(next_group);
                                    if let Some((client, _)) =
                                        hub.keyboard_grab.or(hub.keyboard_focus)
                                    {
                                        let depressed = hub.depressed_modifiers;
                                        let latched = hub.latched_modifiers;
                                        let locked = hub.locked_modifiers;
                                        queue_input(
                                            &mut hub,
                                            client,
                                            RoutedInput::Modifiers {
                                                depressed,
                                                latched,
                                                locked,
                                                group: next_group,
                                            },
                                        );
                                    }
                                }
                            }
                            ShortcutAction::ToggleScreenReader => hub.screen_reader_toggle = true,
                            ShortcutAction::EmojiPicker => {
                                close_panel(&mut hub);
                                hub.ime.request_picker();
                            }
                            ShortcutAction::ZoomIn => hub.zoom_steps += 1,
                            ShortcutAction::ZoomOut => hub.zoom_steps -= 1,
                            ShortcutAction::QuickSettings => {
                                hub.active_panel = (hub.active_panel
                                    != Some(protocol::PANEL_QUICK_SETTINGS))
                                .then_some(protocol::PANEL_QUICK_SETTINGS);
                                let panel = hub.active_panel.unwrap_or(protocol::PANEL_CLOSE);
                                hub.request_panel(panel);
                            }
                            ShortcutAction::Notifications => {
                                hub.active_panel = (hub.active_panel
                                    != Some(protocol::PANEL_NOTIFICATION_CENTRE))
                                .then_some(protocol::PANEL_NOTIFICATION_CENTRE);
                                let panel = hub.active_panel.unwrap_or(protocol::PANEL_CLOSE);
                                hub.request_panel(panel);
                            }
                            ShortcutAction::FocusTaskbar => {
                                hub.active_panel = (hub.active_panel
                                    != Some(protocol::PANEL_TASKBAR))
                                .then_some(protocol::PANEL_TASKBAR);
                                let panel = hub.active_panel.unwrap_or(protocol::PANEL_CLOSE);
                                hub.request_panel(panel);
                            }
                            ShortcutAction::Overview => {
                                if hub.wm.is_phone() {
                                    open_switcher(&mut hub, &surfaces, output);
                                } else {
                                    open_overview(&mut hub, &surfaces, output, now);
                                }
                            }
                            ShortcutAction::ShowDesktop => {
                                if !hub.wm.is_phone() {
                                    hub.wm.toggle_show_desktop(output, reserved, now);
                                    let next_focus = hub.wm.focused();
                                    set_keyboard_focus(&mut hub, next_focus);
                                    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                                }
                            }
                            ShortcutAction::ToggleAlwaysOnTop => {
                                if !hub.wm.is_phone()
                                    && let Some(focused) = hub
                                        .keyboard_focus
                                        .or_else(|| hub.wm.top_window(hub.active_workspace))
                                {
                                    hub.wm.toggle_always_on_top(focused);
                                    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                                }
                            }
                            ShortcutAction::TogglePip => {
                                if !hub.wm.is_phone()
                                    && let Some(focused) = hub
                                        .keyboard_focus
                                        .or_else(|| hub.wm.top_window(hub.active_workspace))
                                    && hub.wm.toggle_pip(focused, output, reserved, now).is_some()
                                {
                                    let max_state = hub.wm.window(focused).map(|w| w.maximized);
                                    if let Some(max) = max_state {
                                        queue_input(
                                            &mut hub,
                                            focused.0,
                                            RoutedInput::WindowState {
                                                surface: focused.1,
                                                maximized: Some(max),
                                                fullscreen: Some(false),
                                            },
                                        );
                                    }
                                    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                                }
                            }
                            ShortcutAction::FocusLeft
                            | ShortcutAction::FocusRight
                            | ShortcutAction::FocusUp
                            | ShortcutAction::FocusDown => {
                                if !hub.wm.is_phone() && hub.keyboard_grab.is_none() {
                                    let dir = match action {
                                        ShortcutAction::FocusLeft => Direction::Left,
                                        ShortcutAction::FocusRight => Direction::Right,
                                        ShortcutAction::FocusUp => Direction::Up,
                                        _ => Direction::Down,
                                    };
                                    if let Some((client, surface)) = hub.wm.focus_direction(dir) {
                                        if let Some(idx) = surfaces.iter().position(|w| {
                                            w.client_id == client && w.surface_id == surface
                                        }) {
                                            let w = surfaces.remove(idx);
                                            surfaces.push(w);
                                        }
                                        set_keyboard_focus(&mut hub, Some((client, surface)));
                                    }
                                }
                            }
                            ShortcutAction::MoveOrSnapLeft
                            | ShortcutAction::MoveOrSnapRight
                            | ShortcutAction::MoveOrSnapUp
                            | ShortcutAction::MoveOrSnapDown => {
                                if !hub.wm.is_phone()
                                    && hub.keyboard_grab.is_none()
                                    && let Some(focused) = hub
                                        .keyboard_focus
                                        .or_else(|| hub.wm.top_window(hub.active_workspace))
                                {
                                    let dir = match action {
                                        ShortcutAction::MoveOrSnapLeft => Direction::Left,
                                        ShortcutAction::MoveOrSnapRight => Direction::Right,
                                        ShortcutAction::MoveOrSnapUp => Direction::Up,
                                        _ => Direction::Down,
                                    };
                                    if hub.wm.is_window_tiled(focused) {
                                        if hub.wm.swap_direction(dir, output, reserved, now) {
                                            sync_wm_to_surfaces_and_configure(
                                                &mut hub,
                                                &mut surfaces,
                                            );
                                        }
                                    } else if hub.wm.snap_floating_direction(
                                        focused, dir, output, reserved, now,
                                    ) {
                                        let max_state = hub.wm.window(focused).map(|w| w.maximized);
                                        if let Some(max) = max_state {
                                            queue_input(
                                                &mut hub,
                                                focused.0,
                                                RoutedInput::WindowState {
                                                    surface: focused.1,
                                                    maximized: Some(max),
                                                    fullscreen: None,
                                                },
                                            );
                                        }
                                        let next_focus = hub.wm.focused();
                                        set_keyboard_focus(&mut hub, next_focus);
                                        sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                                    }
                                }
                            }
                            ShortcutAction::SnapTopLeft
                            | ShortcutAction::SnapTopRight
                            | ShortcutAction::SnapBottomLeft
                            | ShortcutAction::SnapBottomRight => {
                                if !hub.wm.is_phone()
                                    && hub.keyboard_grab.is_none()
                                    && let Some(focused) = hub
                                        .keyboard_focus
                                        .or_else(|| hub.wm.top_window(hub.active_workspace))
                                {
                                    let target = match action {
                                        ShortcutAction::SnapTopLeft => SnapTarget::TopLeft,
                                        ShortcutAction::SnapTopRight => SnapTarget::TopRight,
                                        ShortcutAction::SnapBottomLeft => SnapTarget::BottomLeft,
                                        _ => SnapTarget::BottomRight,
                                    };
                                    if hub.wm.is_window_tiled(focused) {
                                        let _ = hub.wm.set_window_floating(
                                            focused, true, output, reserved, now,
                                        );
                                    }
                                    if hub.wm.snap_window(focused, target, output, reserved, now) {
                                        queue_input(
                                            &mut hub,
                                            focused.0,
                                            RoutedInput::WindowState {
                                                surface: focused.1,
                                                maximized: Some(false),
                                                fullscreen: None,
                                            },
                                        );
                                        sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                                    }
                                }
                            }
                        }
                        return;
                    }
                    if hub.super_down && !hub.ctrl_down && !hub.alt_down && (2..=10).contains(&key)
                    {
                        let target_ws = (key - 2) as u8;
                        if hub.shift_down {
                            if let Some(focused) = hub.keyboard_focus
                                && hub
                                    .wm
                                    .move_to_workspace(focused, target_ws, output, reserved, now)
                            {
                                let next_focus = hub.wm.focused();
                                set_keyboard_focus(&mut hub, next_focus);
                                sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                            }
                        } else {
                            let head = hub.wm.focused_head();
                            if !hub.wm.set_workspace(target_ws, output, reserved, now) {
                                return;
                            }
                            // The focus went to another display: so does the
                            // pointer, or the focus would follow it back.
                            if hub.wm.focused_head() != head {
                                let rect = hub.wm.head_rect(hub.wm.focused_head(), output);
                                hub.pointer_warp = Some((
                                    f64::from(rect.x) + f64::from(rect.width) / 2.0,
                                    f64::from(rect.y) + f64::from(rect.height) / 2.0,
                                ));
                            }
                            hub.active_workspace = hub.wm.active_workspace();
                            hub.pointer_focus = None;
                            let next_focus = hub.wm.focused();
                            set_keyboard_focus(&mut hub, next_focus);
                            sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                        }
                        return;
                    }
                }
                // The input method composes text for the active field.
                if input_method::grab_key(&mut hub, key, pressed) {
                    return;
                }
                if let Some((client, _)) = hub.keyboard_grab {
                    queue_input(&mut hub, client, RoutedInput::Key { key, pressed });
                    return;
                }
                if pressed && key == 1 && hub.active_panel.is_some() {
                    close_panel(&mut hub);
                    return;
                }
                if let Some((client, _)) = hub.keyboard_focus {
                    queue_input(&mut hub, client, RoutedInput::Key { key, pressed });
                }
            }
            InputEvent::Modifiers {
                depressed,
                latched,
                locked,
                group,
            } => {
                hub.shift_down = (depressed & 1) != 0;
                hub.depressed_modifiers = depressed;
                set_drag_copy(&mut self.clipboard.locked(), ctrl_held(depressed));
                hub.latched_modifiers = latched;
                hub.locked_modifiers = locked;
                hub.current_group = group;
                if hub.per_window_layout
                    && let Some(win) = hub.keyboard_focus
                {
                    hub.window_layouts.insert(win, group);
                }
                input_method::grab_modifiers(&mut hub, [depressed, latched, locked, group]);
                if let Some((client, _)) = hub.keyboard_grab.or(hub.keyboard_focus) {
                    queue_input(
                        &mut hub,
                        client,
                        RoutedInput::Modifiers {
                            depressed,
                            latched,
                            locked,
                            group,
                        },
                    );
                }
            }
            InputEvent::Focus(false) => {
                abandon_gestures(&mut hub);
                set_keyboard_focus(&mut hub, None);
                cancel_drag(&mut self.clipboard.locked());
            }
            _ => {}
        }
    }
}

impl Drop for InnerServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.stop_waker.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.path);
        if let Some(bus) = self.atspi_bus.locked().take() {
            let _ = std::fs::remove_file(bus);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DataSourceUse {
    Unused,
    Selection { captured: bool, published: bool },
    Drag,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PrimarySourceUse {
    Unused,
    Selection { published: bool },
}

enum Object {
    Display,
    Registry,
    Compositor {
        version: u32,
    },
    Shm {
        version: u32,
    },
    Region {
        rectangles: Vec<(i32, i32, u32, u32)>,
    },
    Surface {
        attached: Option<Option<u32>>,
        role: Option<SurfaceRole>,
        frame_callbacks: Vec<u32>,
        glass_regions: Vec<GlassRegion>,
        glass_dirty: bool,
        /// Committed `wl_surface.set_buffer_scale` (>= 1).
        buffer_scale: u32,
        /// Pending `wl_surface.set_buffer_scale` applied on commit.
        pending_buffer_scale: u32,
        /// Bounding box of `damage_buffer` since the last commit, in buffer pixels.
        damage: Option<Rect>,
        /// Bounding box of `damage` since the last commit, in surface-local logical pixels.
        surface_damage: Option<Rect>,
        /// The version of the `wl_compositor` that made it.
        version: u32,
    },
    Pool {
        /// Shared with the pool's buffers: one descriptor per pool.
        file: Arc<File>,
        size: usize,
    },
    Buffer(Buffer),
    Callback,
    XdgWmBase {
        version: u32,
    },
    XdgPositioner(PositionerState),
    XdgSurface {
        surface: u32,
        /// The `xdg_wm_base` that created it, which `get_popup` and
        /// `xdg_popup.reposition` raise their errors on.
        wm_base: u32,
        version: u32,
        configure_serial: Option<u32>,
        acked: bool,
        toplevel: Option<u32>,
        popup: Option<u32>,
    },
    XdgToplevel {
        xdg_surface: u32,
        version: u32,
        title: String,
        app_id: String,
        maximized: bool,
        fullscreen: bool,
        /// `set_parent`: the xdg_toplevel this one is transient for.
        parent: Option<u32>,
        /// `zxdg_imported.set_parent_of`: another client's window this one
        /// is transient for, with the import that set it.
        foreign_parent: Option<(u32, wm::WindowId)>,
        /// An `xdg_dialog_v1` exists for this toplevel.
        dialog: bool,
        /// `xdg_dialog_v1.set_modal`.
        modal: bool,
        /// `xdg_toplevel_icon_manager_v1.set_icon` waiting for a commit
        /// (`Some(None)` resets the icon).
        icon: Option<Option<Arc<WindowIcon>>>,
        /// `xdg_toplevel_tag_v1.set_toplevel_tag`: a stable, untranslated
        /// name for this kind of window (empty: none), for window rules.
        tag: String,
        /// `xdg_toplevel.set_min_size`: minimum logical content size (0 = unset).
        min_size: (u32, u32),
        /// `xdg_toplevel.set_max_size`: maximum logical content size (0 = unset).
        max_size: (u32, u32),
    },
    XdgPopup {
        xdg_surface: u32,
        parent: Option<u32>,
        positioner: PositionerState,
        /// `(x, y, width, height)` from the parent's window geometry, after
        /// the positioner's constraint adjustments.
        geometry: (i32, i32, i32, i32),
    },
    Seat {
        version: u32,
    },
    /// `version` is the seat's: from 5, pointer events end with `frame`.
    Pointer {
        version: u32,
    },
    Keyboard {
        /// The keymap generation last sent (0: none yet).
        keymap_sent: u64,
        version: u32,
    },
    Output {
        version: u32,
        /// Which display: [`HeadState::id`] (`0`, the primary).
        head: u32,
    },
    Subcompositor,
    Subsurface {
        surface: u32,
        parent: u32,
        x: i32,
        y: i32,
        /// `set_position` waiting for the parent's commit.
        pending_position: Option<(i32, i32)>,
        synchronized: bool,
    },
    DecorationManager,
    ToplevelDecoration {
        toplevel: u32,
    },
    Viewporter,
    Viewport {
        surface: u32,
        source: Option<(i32, i32, i32, i32)>,
        destination: Option<(i32, i32)>,
    },
    DataDeviceManager {
        version: u32,
    },
    DataSource {
        version: u32,
        mime_types: Vec<String>,
        actions: Option<u32>,
        usage: DataSourceUse,
    },
    DataDevice {
        version: u32,
    },
    DataOffer {
        version: u32,
        source_client: u64,
        source: u32,
        mime_types: Vec<String>,
        drag: bool,
        accepted: Option<String>,
        source_actions: u32,
        /// The target's `set_actions`: what it accepts and prefers.
        target_actions: u32,
        preferred_action: u32,
        chosen_action: u32,
        dropped: bool,
        /// The drag moved off the surface: nobody wants the offer's answers.
        left: bool,
        /// The client finished the offer (or it was dropped without a taker).
        finished: bool,
        compositor_text: Option<Arc<str>>,
        compositor_bytes: Option<Arc<[u8]>>,
    },
    CrystalShell {
        last_state: Option<ShellState>,
        clipboard_generation: u64,
        wallpaper_luma_generation: u64,
    },
    CrystalTheme {
        version: u32,
        last_state: Option<ThemeWire>,
        last_surfaces: HashMap<u32, ThemeWire>,
        last_layout: Option<bool>,
    },
    CrystalGlass,
    CrystalScroll,
    /// `crystal_capture_v1`, bound only on a compositor-made capture
    /// connection.
    CrystalCapture,
    /// `crystal_capture_launcher_v1`.
    CaptureLauncher,
    /// `crystal_agent_launcher_v1`; `started` once `start` came.
    AgentLauncher {
        started: bool,
    },
    LinuxDmabuf {
        version: u32,
    },
    DmabufParams {
        planes: Vec<DmabufPlane>,
        used: bool,
        /// The `zwp_linux_dmabuf_v1` version it came from.
        version: u32,
    },
    DmabufFeedback {
        version: u32,
        /// The surface the feedback is for (`get_surface_feedback`).
        surface: Option<u32>,
        /// The scan-out tranche was sent last.
        scanout: bool,
    },
    DmabufBuffer(Arc<ClientBuffer>),
    Presentation,
    /// `wl_fixes`.
    Fixes,
    PointerWarp,
    FifoManager,
    /// `surface` is `None` once the surface is destroyed.
    Fifo {
        surface: Option<u32>,
    },
    CommitTimingManager,
    CommitTimer {
        surface: Option<u32>,
    },
    InputTimestampsManager,
    BackgroundEffectManager,
    ColorRepresentationManager,
    /// `surface` is `None` once the surface is destroyed.
    ColorRepresentation {
        surface: Option<u32>,
    },
    /// `surface` is `None` once the surface is destroyed.
    BackgroundEffect {
        surface: Option<u32>,
    },
    /// Stamps the events of the pointer or keyboard `target`.
    InputTimestamps {
        target: u32,
    },
    ForeignExporter {
        v2: bool,
    },
    ForeignImporter {
        v2: bool,
    },
    ForeignExported {
        v2: bool,
        /// Empty when nothing could be exported.
        handle: String,
    },
    /// `window` is `None` once the export is gone (or never existed).
    ForeignImported {
        v2: bool,
        window: Option<wm::WindowId>,
        /// The handle it was imported by, which it lives as long as.
        handle: String,
    },
    XdgOutputManager {
        version: u32,
    },
    /// The logical geometry of `output`.
    XdgOutput {
        output: u32,
        version: u32,
    },
    PresentationFeedback,
    WmDialog,
    Dialog {
        /// `None` once its toplevel is gone (the dialog is inert).
        toplevel: Option<u32>,
    },
    ToplevelIconManager,
    ToplevelIcon {
        name: Option<String>,
        /// (buffer, scale) in request order; later sizes replace earlier.
        buffers: Vec<(u32, i32)>,
        /// Assigned to a toplevel: no further changes.
        immutable: bool,
    },
    ToplevelDragManager,
    ToplevelDrag {
        source: u32,
        /// The xdg_toplevel_drag_manager_v1 it came from: a misused source
        /// raises `invalid_source` there.
        manager: u32,
        /// The attached xdg_toplevel and its offset from the pointer.
        attached: Option<(u32, i32, i32)>,
    },
    TabletManager,
    TabletSeat,
    Tablet,
    TabletTool {
        tool: u64,
    },
    Touch {
        version: u32,
    },
    PointerGestures {
        version: u32,
    },
    /// Gesture objects of the client's pointer `pointer`.
    GestureSwipe {
        pointer: u32,
    },
    GesturePinch {
        pointer: u32,
    },
    GestureHold {
        pointer: u32,
    },
    FractionalScaleManager,
    FractionalScale {
        surface: u32,
    },
    /// `version`, here and below: of the `wp_color_manager_v1` the
    /// object came from, which picks the events it gets.
    ColorManager {
        version: u32,
    },
    ColorOutput {
        version: u32,
        /// The display of the `wl_output` it was made for.
        head: u32,
    },
    ColorSurface {
        surface: u32,
    },
    ColorFeedback {
        surface: u32,
        version: u32,
    },
    ColorParams(Box<color_management::Params>),
    ImageDescription {
        description: Option<color_management::Description>,
        version: u32,
    },
    FrogColorManager,
    FrogColorSurface(Box<color_management::FrogSurface>),
    SinglePixelBufferManager,
    SinglePixelBuffer {
        pixel: u32,
        argb: bool,
    },
    CursorShapeManager {
        version: u32,
    },
    CursorShapeDevice {
        version: u32,
        /// The `zwp_tablet_tool_v2` it shapes the cursor for; `None` for
        /// a `wl_pointer`.
        tool: Option<u64>,
    },
    XdgActivation,
    XdgActivationToken {
        committed: bool,
        app_id: Option<String>,
        surface: Option<u32>,
        serial: Option<u32>,
    },
    PrimarySelectionManager,
    PrimarySelectionSource {
        mime_types: Vec<String>,
        usage: PrimarySourceUse,
    },
    PrimarySelectionDevice,
    PrimarySelectionOffer {
        source_client: u64,
        source: u32,
        mime_types: Vec<String>,
    },
    TextInputManager {
        version: u32,
    },
    TextInput(Box<input_method::TextInput>),
    InputMethodManager,
    InputMethod(Box<input_method::InputMethod>),
    InputPopup {
        surface: u32,
    },
    InputMethodGrab {
        /// The keymap generation last sent.
        keymap_sent: u64,
    },
    VirtualKeyboardManager,
    VirtualKeyboard {
        keymap: bool,
    },
    IdleInhibitManager,
    IdleInhibitor {
        _surface: u32,
    },
    RelativePointerManager,
    RelativePointer,
    PointerConstraints,
    /// `lifetime` is [`ONESHOT`], [`PERSISTENT`], or [`ONESHOT_SPENT`].
    LockedPointer {
        surface: u32,
        lifetime: u32,
        active: bool,
        /// Surface-local; `None`: the whole surface.
        region: Option<InputRegion>,
        /// Where the client draws its own cursor, surface-local.
        hint: Option<(f64, f64)>,
        pending: constraints::ConstraintChange,
    },
    ConfinedPointer {
        surface: u32,
        lifetime: u32,
        active: bool,
        region: Option<InputRegion>,
        /// Unused: only locks have a cursor position hint.
        hint: Option<(f64, f64)>,
        pending: constraints::ConstraintChange,
    },
    KeyboardShortcutsInhibitManager,
    KeyboardShortcutsInhibitor {
        surface: u32,
    },
    LinuxDrmSyncobjManager,
    SyncobjSurface {
        surface: u32,
        acquire: Option<(u32, Arc<crystal_sys::drm::SyncobjTimeline>, u64)>,
        release: Option<(u32, Arc<crystal_sys::drm::SyncobjTimeline>, u64)>,
    },
    SyncobjTimeline(Arc<crystal_sys::drm::SyncobjTimeline>),
    A11yProvider,
    A11yConsumer,
    /// `crystal_a11y_bridge_v1`, on the `crystal-atspi` connection only.
    A11yBridge,
    ContentTypeManager,
    ContentType {
        surface: u32,
    },
    TearingControlManager,
    TearingControl {
        surface: u32,
    },
    AlphaModifier,
    AlphaModifierSurface {
        /// `None` once the surface is destroyed (`no_surface`).
        surface: Option<u32>,
    },
    ToplevelTagManager,
    SystemBell,
    /// `stable`: `xdg_session_manager_v1` rather than the older
    /// `xx_session_manager_v1`, and the same for the objects it makes.
    SessionManager {
        stable: bool,
    },
    Session {
        stable: bool,
        session_id: String,
    },
    ToplevelSession {
        stable: bool,
        session_id: String,
        name: String,
        window: wm::WindowId,
    },
    SecurityContextManager,
    SecurityContext {
        listen_fd: Option<OwnedFd>,
        close_fd: Option<OwnedFd>,
        context: SecurityContext,
        committed: bool,
    },
}

fn object_interface(object: &Object) -> &'static str {
    match object {
        Object::Display => "wl_display",
        Object::Registry => "wl_registry",
        Object::Compositor { .. } => "wl_compositor",
        Object::Shm { .. } => "wl_shm",
        Object::Region { .. } => "wl_region",
        Object::Surface { .. } => "wl_surface",
        Object::Pool { .. } => "wl_shm_pool",
        Object::Buffer(_) | Object::DmabufBuffer(_) | Object::SinglePixelBuffer { .. } => {
            "wl_buffer"
        }
        Object::Callback => "wl_callback",
        Object::XdgWmBase { .. } => "xdg_wm_base",
        Object::XdgPositioner(_) => "xdg_positioner",
        Object::XdgSurface { .. } => "xdg_surface",
        Object::XdgToplevel { .. } => "xdg_toplevel",
        Object::XdgPopup { .. } => "xdg_popup",
        Object::Seat { .. } => "wl_seat",
        Object::Pointer { .. } => "wl_pointer",
        Object::Keyboard { .. } => "wl_keyboard",
        Object::Touch { .. } => "wl_touch",
        Object::TabletManager => "zwp_tablet_manager_v2",
        Object::TabletSeat => "zwp_tablet_seat_v2",
        Object::Tablet => "zwp_tablet_v2",
        Object::TabletTool { .. } => "zwp_tablet_tool_v2",
        Object::PointerGestures { .. } => "zwp_pointer_gestures_v1",
        Object::GestureSwipe { .. } => "zwp_pointer_gesture_swipe_v1",
        Object::GesturePinch { .. } => "zwp_pointer_gesture_pinch_v1",
        Object::GestureHold { .. } => "zwp_pointer_gesture_hold_v1",
        Object::Output { .. } => "wl_output",
        Object::Subcompositor => "wl_subcompositor",
        Object::Subsurface { .. } => "wl_subsurface",
        Object::DecorationManager => "zxdg_decoration_manager_v1",
        Object::ToplevelDecoration { .. } => "zxdg_toplevel_decoration_v1",
        Object::Viewporter => "wp_viewporter",
        Object::Viewport { .. } => "wp_viewport",
        Object::DataDeviceManager { .. } => "wl_data_device_manager",
        Object::DataSource { .. } => "wl_data_source",
        Object::DataDevice { .. } => "wl_data_device",
        Object::DataOffer { .. } => "wl_data_offer",
        Object::CrystalShell { .. } => "crystal_shell_v1",
        Object::CrystalTheme { .. } => "crystal_theme_v1",
        Object::CrystalGlass => "crystal_glass_v1",
        Object::CrystalScroll => "crystal_scroll_v1",
        Object::CrystalCapture => "crystal_capture_v1",
        Object::CaptureLauncher => "crystal_capture_launcher_v1",
        Object::AgentLauncher { .. } => "crystal_agent_launcher_v1",
        Object::LinuxDmabuf { .. } => "zwp_linux_dmabuf_v1",
        Object::DmabufParams { .. } => "zwp_linux_buffer_params_v1",
        Object::DmabufFeedback { .. } => "zwp_linux_dmabuf_feedback_v1",
        Object::Presentation => "wp_presentation",
        Object::Fixes => "wl_fixes",
        Object::PointerWarp => "wp_pointer_warp_v1",
        Object::FifoManager => "wp_fifo_manager_v1",
        Object::Fifo { .. } => "wp_fifo_v1",
        Object::CommitTimingManager => "wp_commit_timing_manager_v1",
        Object::CommitTimer { .. } => "wp_commit_timer_v1",
        Object::InputTimestampsManager => "zwp_input_timestamps_manager_v1",
        Object::BackgroundEffectManager => "ext_background_effect_manager_v1",
        Object::ColorRepresentationManager => "wp_color_representation_manager_v1",
        Object::ColorRepresentation { .. } => "wp_color_representation_surface_v1",
        Object::BackgroundEffect { .. } => "ext_background_effect_surface_v1",
        Object::InputTimestamps { .. } => "zwp_input_timestamps_v1",
        Object::ForeignExporter { v2: false } => "zxdg_exporter_v1",
        Object::ForeignExporter { v2: true } => "zxdg_exporter_v2",
        Object::ForeignImporter { v2: false } => "zxdg_importer_v1",
        Object::ForeignImporter { v2: true } => "zxdg_importer_v2",
        Object::ForeignExported { v2: false, .. } => "zxdg_exported_v1",
        Object::ForeignExported { v2: true, .. } => "zxdg_exported_v2",
        Object::ForeignImported { v2: false, .. } => "zxdg_imported_v1",
        Object::ForeignImported { v2: true, .. } => "zxdg_imported_v2",
        Object::XdgOutputManager { .. } => "zxdg_output_manager_v1",
        Object::XdgOutput { .. } => "zxdg_output_v1",
        Object::PresentationFeedback => "wp_presentation_feedback",
        Object::WmDialog => "xdg_wm_dialog_v1",
        Object::Dialog { .. } => "xdg_dialog_v1",
        Object::ToplevelIconManager => "xdg_toplevel_icon_manager_v1",
        Object::ToplevelIcon { .. } => "xdg_toplevel_icon_v1",
        Object::ToplevelDragManager => "xdg_toplevel_drag_manager_v1",
        Object::ToplevelDrag { .. } => "xdg_toplevel_drag_v1",
        Object::FractionalScaleManager => "wp_fractional_scale_manager_v1",
        Object::FractionalScale { .. } => "wp_fractional_scale_v1",
        Object::ColorManager { .. } => "wp_color_manager_v1",
        Object::ColorOutput { .. } => "wp_color_management_output_v1",
        Object::ColorSurface { .. } => "wp_color_management_surface_v1",
        Object::ColorFeedback { .. } => "wp_color_management_surface_feedback_v1",
        Object::ColorParams(_) => "wp_image_description_creator_params_v1",
        Object::ImageDescription { .. } => "wp_image_description_v1",
        Object::FrogColorManager => "frog_color_management_factory_v1",
        Object::FrogColorSurface(_) => "frog_color_managed_surface",
        Object::SinglePixelBufferManager => "wp_single_pixel_buffer_manager_v1",
        Object::CursorShapeManager { .. } => "wp_cursor_shape_manager_v1",
        Object::CursorShapeDevice { .. } => "wp_cursor_shape_device_v1",
        Object::XdgActivation => "xdg_activation_v1",
        Object::XdgActivationToken { .. } => "xdg_activation_token_v1",
        Object::PrimarySelectionManager => "zwp_primary_selection_device_manager_v1",
        Object::PrimarySelectionSource { .. } => "zwp_primary_selection_source_v1",
        Object::PrimarySelectionDevice => "zwp_primary_selection_device_v1",
        Object::PrimarySelectionOffer { .. } => "zwp_primary_selection_offer_v1",
        Object::TextInputManager { .. } => "zwp_text_input_manager_v3",
        Object::TextInput { .. } => "zwp_text_input_v3",
        Object::InputMethodManager => "zwp_input_method_manager_v2",
        Object::InputMethod(_) => "zwp_input_method_v2",
        Object::InputPopup { .. } => "zwp_input_popup_surface_v2",
        Object::InputMethodGrab { .. } => "zwp_input_method_keyboard_grab_v2",
        Object::VirtualKeyboardManager => "zwp_virtual_keyboard_manager_v1",
        Object::VirtualKeyboard { .. } => "zwp_virtual_keyboard_v1",
        Object::IdleInhibitManager => "zwp_idle_inhibit_manager_v1",
        Object::IdleInhibitor { .. } => "zwp_idle_inhibitor_v1",
        Object::RelativePointerManager => "zwp_relative_pointer_manager_v1",
        Object::RelativePointer => "zwp_relative_pointer_v1",
        Object::PointerConstraints => "zwp_pointer_constraints_v1",
        Object::LockedPointer { .. } => "zwp_locked_pointer_v1",
        Object::ConfinedPointer { .. } => "zwp_confined_pointer_v1",
        Object::KeyboardShortcutsInhibitManager => "zwp_keyboard_shortcuts_inhibit_manager_v1",
        Object::KeyboardShortcutsInhibitor { .. } => "zwp_keyboard_shortcuts_inhibitor_v1",
        Object::LinuxDrmSyncobjManager => "wp_linux_drm_syncobj_manager_v1",
        Object::ContentTypeManager => "wp_content_type_manager_v1",
        Object::ContentType { .. } => "wp_content_type_v1",
        Object::TearingControlManager => "wp_tearing_control_manager_v1",
        Object::TearingControl { .. } => "wp_tearing_control_v1",
        Object::AlphaModifier => "wp_alpha_modifier_v1",
        Object::AlphaModifierSurface { .. } => "wp_alpha_modifier_surface_v1",
        Object::ToplevelTagManager => "xdg_toplevel_tag_manager_v1",
        Object::SystemBell => "xdg_system_bell_v1",
        Object::SessionManager { stable: false } => "xx_session_manager_v1",
        Object::SessionManager { stable: true } => "xdg_session_manager_v1",
        Object::Session { stable: false, .. } => "xx_session_v1",
        Object::Session { stable: true, .. } => "xdg_session_v1",
        Object::ToplevelSession { stable: false, .. } => "xx_toplevel_session_v1",
        Object::ToplevelSession { stable: true, .. } => "xdg_toplevel_session_v1",
        Object::SyncobjSurface { .. } => "wp_linux_drm_syncobj_surface_v1",
        Object::SyncobjTimeline(_) => "wp_linux_drm_syncobj_timeline_v1",
        Object::A11yProvider => "crystal_a11y_provider_v1",
        Object::A11yConsumer => "crystal_a11y_consumer_v1",
        Object::A11yBridge => "crystal_a11y_bridge_v1",
        Object::SecurityContextManager => "wp_security_context_manager_v1",
        Object::SecurityContext { .. } => "wp_security_context_v1",
    }
}

#[derive(Clone, Default)]
struct PositionerState {
    size: Option<(i32, i32)>,
    anchor_rect: Option<(i32, i32, i32, i32)>,
    anchor: u32,
    gravity: u32,
    constraint_adjustment: u32,
    offset: (i32, i32),
    reactive: bool,
    parent_size: Option<(i32, i32)>,
    parent_configure: Option<u32>,
}

#[derive(Clone, Copy, PartialEq)]
enum SurfaceRole {
    Xdg(u32),
    Shell(SurfaceKind),
    Subsurface(u32),
    DragIcon,
    /// A pointer image (`wl_pointer.set_cursor`). Crystal shows its own
    /// pointer, so these are never drawn as windows.
    Cursor,
    /// `crystal-ime`'s candidate or picker popup at the text cursor.
    InputPopup,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShellState {
    windows: Vec<WindowInfo>,
    workspace: u8,
    focus: Option<(u64, u32)>,
    output_size: u64,
    layout_mode: LayoutMode,
    workspace_occupancy: u16,
    phone: u32,
    /// Every display (logical) with the workspace it shows, the primary
    /// first, and the index of the focused one.
    screens: Vec<(Rect, u8)>,
    focused_screen: usize,
}

/// Wakes sleeping client threads and the compositor when shared state
/// changes. Client threads block on their socket plus their own waker, so an
#[derive(Default)]
struct BellDirty {
    all: bool,
    clients: HashSet<u64>,
}

/// Coordinates waking the inner server's single poll set (and, in standalone
/// unit tests, per-client wakers) plus the compositor's main loop, so an
/// idle session performs no periodic wakeups.
#[derive(Default)]
struct Bell {
    /// Standalone per-client wakers (used only by unit tests calling
    /// `serve_client` directly without [`InnerServer::start`]).
    clients: Mutex<HashMap<u64, Arc<Waker>>>,
    /// Single waker for the inner server's unified poll set.
    server: Option<Waker>,
    /// Which clients have pending outbound state to send on the server poll set.
    dirty: Mutex<BellDirty>,
    compositor: Option<Waker>,
    /// A client waits on `wl_surface.frame` callbacks, which only a
    /// presented frame (or a frame interval passing) releases.
    frame_wanted: AtomicBool,
    /// The surfaces whose commits asked for those callbacks (bounded).
    frame_surfaces: Mutex<HashSet<(u64, u32)>>,
    /// Clients waiting on a presented frame or a released dma-buf. Only
    /// they are woken by [`Self::ring_frame_waiters`], so a frame does not
    /// wake every idle client.
    frame_waiters: Mutex<HashSet<u64>>,
    /// The last frame that reached the screen.
    shown: Mutex<ShownFrame>,
}

/// The frame presentation feedback reports.
#[derive(Clone, Copy, Default)]
struct ShownFrame {
    /// Its number from [`InnerServer::presented`]: feedback for commits
    /// that frame (or an earlier one) showed is due.
    frame: u64,
    shown: Option<crate::desktop::PresentedFrame>,
    /// The display's refresh interval, 0 when unknown.
    refresh_ns: u32,
}

impl Bell {
    fn with_compositor() -> io::Result<Self> {
        Ok(Self {
            clients: Mutex::default(),
            server: Some(Waker::new()?),
            dirty: Mutex::default(),
            compositor: Some(Waker::new()?),
            frame_wanted: AtomicBool::new(false),
            frame_surfaces: Mutex::default(),
            frame_waiters: Mutex::default(),
            shown: Mutex::default(),
        })
    }

    pub(super) fn server_fd(&self) -> Option<crystal_sys::fd::BorrowedFd<'_>> {
        self.server.as_ref().map(AsFd::as_fd)
    }

    pub(super) fn ring_server(&self) {
        if let Some(waker) = &self.server {
            waker.wake();
        }
        // In standalone unit tests without a server waker, wake every test waker.
        if self.server.is_none() {
            for waker in self.clients.locked().values() {
                waker.wake();
            }
        }
    }

    pub(super) fn drain_server(&self) {
        if let Some(waker) = &self.server {
            waker.drain();
        }
    }

    pub(super) fn take_dirty(&self) -> (bool, HashSet<u64>) {
        let mut dirty = self.dirty.locked();
        let all = std::mem::take(&mut dirty.all);
        let clients = std::mem::take(&mut dirty.clients);
        (all, clients)
    }

    pub(super) fn has_dirty(&self) -> bool {
        let dirty = self.dirty.locked();
        dirty.all || !dirty.clients.is_empty()
    }

    #[cfg(test)]
    fn register(&self, client: u64) -> io::Result<Arc<Waker>> {
        let waker = Arc::new(Waker::new()?);
        self.clients.locked().insert(client, Arc::clone(&waker));
        Ok(waker)
    }

    fn unregister(&self, client: u64) {
        self.clients.locked().remove(&client);
        self.frame_waiters.locked().remove(&client);
        self.dirty.locked().clients.remove(&client);
        self.ring_compositor();
    }

    /// Wakes one client.
    fn ring(&self, client: u64) {
        self.dirty.locked().clients.insert(client);
        if let Some(waker) = &self.server {
            waker.wake();
        }
        if let Some(waker) = self.clients.locked().get(&client) {
            waker.wake();
        }
    }

    /// `client` sleeps until the next presented frame or buffer release.
    fn wait_for_frame(&self, client: u64) {
        self.frame_waiters.locked().insert(client);
    }

    /// Wakes the clients registered with [`Self::wait_for_frame`]; each
    /// registers again while it still waits.
    fn ring_frame_waiters(&self) {
        let waiters = std::mem::take(&mut *self.frame_waiters.locked());
        if waiters.is_empty() {
            return;
        }
        {
            let mut dirty = self.dirty.locked();
            dirty.clients.extend(waiters.iter().copied());
        }
        if let Some(waker) = &self.server {
            waker.wake();
        }
        let clients = self.clients.locked();
        for client in waiters {
            if let Some(waker) = clients.get(&client) {
                waker.wake();
            }
        }
    }

    fn ring_clients(&self) {
        self.dirty.locked().all = true;
        if let Some(waker) = &self.server {
            waker.wake();
        }
        for waker in self.clients.locked().values() {
            waker.wake();
        }
    }

    /// Announces that `client` changed shared state.
    fn ring_others(&self, client: u64) {
        self.dirty.locked().all = true;
        if let Some(waker) = &self.server {
            waker.wake();
        }
        for (id, waker) in self.clients.locked().iter() {
            if *id != client {
                waker.wake();
            }
        }
        self.ring_compositor();
    }

    fn ring_compositor(&self) {
        if let Some(waker) = &self.compositor {
            waker.wake();
        }
    }
}

#[derive(Clone)]
struct ClientShared {
    bell: Arc<Bell>,
    surfaces: Arc<Mutex<SurfaceList>>,
    presentation: Arc<AtomicU64>,
    keymap: Arc<Mutex<Option<Keymap>>>,
    output_size: Arc<AtomicU64>,
    physical_output_size: Arc<AtomicU64>,
    output_scale_120: Arc<AtomicU32>,
    input: Arc<Mutex<InputHub>>,
    clipboard: Arc<Mutex<ClipboardHub>>,
    theme: Arc<Mutex<ThemeHub>>,
    gpu: GpuShared,
    a11y: SharedHub,
    /// Committed `wp_security_context_v1` listeners, served by the single
    /// inner-server poll set.
    sandbox: Arc<SandboxListeners>,
    /// Pre-connected clients waiting to enter the single poll set.
    pending_clients: Arc<PendingClients>,
}

/// GPU buffer sharing between client threads and the compositor.
#[derive(Clone, Default)]
struct GpuShared {
    dmabuf: Arc<Mutex<Option<Arc<DmabufSupport>>>>,
    /// Bumped after a dma-buf leaves the surface list.
    replaced: Arc<AtomicU64>,
    /// The compositor no longer reads dma-bufs replaced up to this.
    released: Arc<AtomicU64>,
    /// The output's `wp_color_management_v1` description and a generation
    /// bumped when it changes.
    color: Arc<Mutex<(u64, OutputDescription)>>,
    /// The output's refresh in mHz; 0 is [`DEFAULT_REFRESH_MHZ`].
    refresh: Arc<AtomicU32>,
    /// Every display, for `wl_output` and `zxdg_output_v1`.
    heads: Arc<Mutex<HeadsShared>>,
    /// The other displays' `wp_color_management_v1` descriptions, by
    /// connector; changes bump `color`'s generation.
    head_colors: Arc<Mutex<Vec<(String, OutputDescription)>>>,
}

impl GpuShared {
    /// Whether idle windows are held packed. The software renderer draws
    /// from the pixels, and with several displays each GPU renderer needs
    /// them for a window that reaches its screen.
    fn packs_idle_windows(&self) -> bool {
        self.dmabuf.locked().is_some() && self.heads.locked().heads.len() <= 1
    }
}

/// A display as clients see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct HeadState {
    /// `0` for the primary; others keep theirs while connected.
    pub id: u32,
    pub name: String,
    pub description: String,
    /// Where it shows the desktop, in logical coordinates.
    pub logical: Rect,
    /// The mode, in pixels.
    pub physical: (u32, u32),
    pub mm: (u32, u32),
    pub scale_120: u32,
    pub refresh_mhz: u32,
}

/// What [`InnerServer::store_output_geometry`] changed.
struct GeometryChange {
    /// The logical size.
    size: bool,
    any: bool,
}

/// Closes what was laid out for the primary's old size: the phone
/// switcher's cards, Alt+Tab, and the overview.
fn close_resized_views(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    output: (u32, u32),
    phone: bool,
    now: Instant,
) {
    hub.switcher = None;
    if !phone {
        hub.home_swipe = None;
    }
    if hub.alt_tab.is_some() || hub.overview.is_some() {
        close_view(hub, surfaces, None, output, now);
    }
}

/// Every display, and a generation bumped when any changes.
#[derive(Default)]
pub(super) struct HeadsShared {
    pub generation: u64,
    /// The primary first.
    pub heads: Vec<HeadState>,
    /// Ids handed out per connector name, so a display keeps its global
    /// across relayouts.
    ids: HashMap<String, u32>,
    next_id: u32,
}

impl HeadsShared {
    /// The head with id `id`.
    pub fn head(&self, id: u32) -> Option<&HeadState> {
        self.heads.iter().find(|head| head.id == id)
    }
}

const DEFAULT_REFRESH_MHZ: u32 = 60_000;

struct DmabufSupport {
    main_device: u64,
    formats: Vec<(u32, u64)>,
    /// Indices into `formats` the display scans out from a fullscreen
    /// window without composing.
    scanout: Vec<u16>,
    /// `format_table` contents: (format, padding, modifier) entries.
    table: File,
    /// DRM node supporting `DRM_CAP_SYNCOBJ_TIMELINE` (the backend's card
    /// descriptor, else a render node opened for it), when
    /// available on this device. `wp_linux_drm_syncobj_manager_v1` is only
    /// advertised while this is `Some`.
    syncobj: Option<Arc<crystal_sys::drm::SyncobjDevice>>,
}

impl DmabufSupport {
    fn supports(&self, format: u32, modifier: u64) -> bool {
        self.formats.contains(&(format, modifier))
    }
}

struct DmabufPlane {
    fd: OwnedFd,
    offset: u32,
    stride: u32,
    modifier: u64,
}

struct Buffer {
    file: Arc<File>,
    offset: usize,
    width: u32,
    height: u32,
    stride: usize,
    size: usize,
    argb: bool,
}

/// A committed pointer image: pixels, width, height, buffer scale.
type CursorImage = (Arc<[u32]>, u32, u32, u32);

type SyncobjRelease = (Arc<crystal_sys::drm::SyncobjTimeline>, u64);

/// Packs the pixels of this client's windows that stopped drawing.
fn pack_idle_windows(context: &mut ClientContext) {
    while let Some(surface_id) = context.idle_windows.take_idle(Instant::now()) {
        if !context.gpu.packs_idle_windows() {
            continue;
        }
        let id = (context.client_id, surface_id);
        let found = context
            .shared
            .locked()
            .iter()
            .find(|s| (s.client_id, s.surface_id) == id)
            .filter(|s| s.kind == SurfaceKind::Application && s.pixel_bounds.is_none())
            .map(|s| (s.held_pixels(), s.buffer_size.0));
        // Packed without the lock: only this thread replaces the pixels.
        let Some((held, width)) = found else {
            continue;
        };
        let pixels = held.whole();
        let Some(packed) = PackedPixels::new(&pixels, width as usize) else {
            continue;
        };
        if let Some(surface) = context
            .shared
            .locked()
            .iter_mut()
            .find(|s| (s.client_id, s.surface_id) == id)
        {
            surface.pixels = Arc::from([]);
            surface.packed = Some(HeldPixels::Packed(Arc::new(packed)));
        }
        // The compositor drops its reference too.
        drop((held, pixels));
        context.bell.ring_compositor();
    }
}

struct ClientContext {
    client_id: u64,
    /// Each surface's viewport and syncobj surface.
    surface_index: surface::SurfaceIndex,
    shared: Arc<Mutex<SurfaceList>>,
    serial: u32,
    last_pointer_button_serial: Option<u32>,
    /// The serial of the last `wl_touch.down` or tablet tool `down` this
    /// client got, and the finger or tool: `xdg_toplevel.move` may name it.
    last_contact_serial: Option<(u32, Contact)>,
    /// Touch points this client was told went down; only their motion and
    /// up follow.
    touch_ids: Vec<i32>,
    /// The serial of the last key press this client got, which an
    /// `xdg_activation_token_v1` may name.
    last_key_serial: Option<u32>,
    /// The serial of the last `wl_pointer.enter`, which
    /// `wp_pointer_warp_v1.warp_pointer` must name.
    last_pointer_enter_serial: Option<u32>,
    /// Content updates waiting for a FIFO barrier or their target time.
    fifo: fifo::Fifo,
    /// The client's tablet seats and what they were told.
    tablet: tablet::Client,
    /// `zxdg_imported` objects this client holds, and the export
    /// generation they were last checked against.
    imports: usize,
    foreign_generation: u64,
    /// `zwp_input_timestamps_v1` objects this client holds.
    timestamp_objects: usize,
    last_output_size: u64,
    last_physical_output_size: u64,
    last_output_scale_120: u32,
    /// The [`HeadsShared::generation`] last sent, and the extra displays'
    /// ids announced to this client's registries.
    last_heads_generation: u64,
    announced_heads: Vec<u32>,
    /// Global names withdrawn with `wl_registry.global_remove` and how many
    /// registries received each removal, for `wl_fixes.ack_global_remove`.
    removed_globals: HashMap<u32, usize>,
    pending_callbacks: Vec<(u32, u64)>,
    presentation: Arc<AtomicU64>,
    /// The highest `wp_presentation` version bound: feedback flags it
    /// does not know stay out.
    presentation_version: u32,
    /// `wp_presentation.feedback` objects per surface, waiting for its
    /// next commit.
    feedback_requests: HashMap<u32, Vec<u32>>,
    /// Committed feedback: (feedback, surface, presentation it waits for).
    feedback_queue: Vec<(u32, u32, u64)>,
    /// Committed `xdg_toplevel_icon_v1` icons per toplevel surface.
    toplevel_icons: HashMap<u32, Arc<WindowIcon>>,
    /// Committed `wp_color_management_surface_v1` descriptions per surface.
    surface_colors: HashMap<u32, crate::desktop::SurfaceColor>,
    /// Descriptions set (or unset: `None`) for the next commit.
    pending_surface_colors: HashMap<u32, Option<crate::desktop::SurfaceColor>>,
    /// `wp_alpha_modifier_surface_v1` object per surface.
    alpha_modifiers: HashMap<u32, u32>,
    /// Committed alpha multipliers other than opaque.
    surface_alpha: HashMap<u32, u32>,
    /// `set_multiplier` waiting for the surface's commit.
    pending_alpha: HashMap<u32, u32>,
    hints: presentation_hints::Hints,
    /// The output refresh last sent, in mHz (0: the default).
    last_refresh: u32,
    /// The output description generation last sent.
    last_color_generation: u64,
    output_size: Arc<AtomicU64>,
    physical_output_size: Arc<AtomicU64>,
    output_scale_120: Arc<AtomicU32>,
    input: Arc<Mutex<InputHub>>,
    clipboard: Arc<Mutex<ClipboardHub>>,
    bell: Arc<Bell>,
    theme: Arc<Mutex<ThemeHub>>,
    next_server_id: u32,
    trusted_shell: bool,
    /// The compositor made this connection for the `crystal-capture` it
    /// started (or one passed in with `connect`): it may bind
    /// `crystal_capture_v1`.
    capture_client: bool,
    /// Positions the trusted shell assigned to its surfaces.
    shell_positions: HashMap<u32, (i32, i32)>,
    gpu: GpuShared,
    /// The dma-buf each surface shows, plus its optional explicit-sync release
    /// timeline point to signal once the compositor is done reading it.
    current_dmabufs: HashMap<u32, (u32, Option<SyncobjRelease>)>,
    /// Replaced dma-bufs, the generation that frees them, and any explicit-sync
    /// release timeline point to signal on retirement.
    pending_releases: Vec<(u32, u64, Option<SyncobjRelease>)>,
    /// The SHM or single-pixel buffer committed last, copied already but
    /// not released yet: its `wl_buffer.release` goes out with the frame
    /// callback that commit asked for, so a frame-paced client wakes once
    /// a frame, not twice. Released at once when no callback is pending,
    /// and by the next buffer commit, so a client never runs out.
    held_release: Option<u32>,
    /// Toplevels whose first configure waits for the initial commit:
    /// xdg_surface to (toplevel, serial).
    initial_configures: HashMap<u32, (u32, u32)>,
    /// `xdg_surface.set_window_geometry` per xdg_surface.
    window_geometry: HashMap<u32, Rect>,
    /// Where each surface's shown rectangle starts in its buffer (the
    /// window geometry origin), so input coordinates can be returned to
    /// buffer space.
    surface_offsets: HashMap<u32, (i32, i32)>,
    /// Recycled previous SHM pixel buffer per surface for zero-allocation
    /// partial-damage updates when uniquely owned. Only surfaces that keep
    /// drawing have one.
    spare_pixels: HashMap<u32, buffer::SparePixels>,
    /// Windows whose pixels are packed once they stop drawing.
    idle_windows: packed::IdleWindows,
    held_input: events::HeldInput,
    /// The surface under the pointer, for motion coordinates.
    pointer_surface: Option<u32>,
    /// Committed pointer images by cursor surface: pixels, width,
    /// height, buffer scale.
    cursor_images: HashMap<u32, CursorImage>,
    /// `wl_surface.attach` x/y and `wl_surface.offset` waiting for commit.
    pending_offsets: HashMap<u32, (i32, i32)>,
    /// `wl_surface.set_buffer_transform` waiting for commit, and committed
    /// (surfaces with the normal transform have no entry).
    pending_transforms: HashMap<u32, u32>,
    buffer_transforms: HashMap<u32, u32>,
    /// `wl_surface.get_release` callbacks for each surface's next commit,
    /// those of the dma-buf each surface shows, and those whose buffer
    /// the GPU frees at a generation (`GpuShared::released`).
    pending_release_callbacks: HashMap<u32, Vec<u32>>,
    shown_release_callbacks: HashMap<u32, Vec<u32>>,
    release_callback_queue: Vec<(u64, Vec<u32>)>,
    /// Commits of synchronized subsurfaces their parents have not applied.
    cached_commits: HashMap<u32, subsurface::SurfaceState>,
    /// Each parent's subsurfaces, bottom to top, the parent among them.
    subsurface_stacks: HashMap<u32, Vec<u32>>,
    /// Restacking waiting for the parent's commit.
    pending_stacks: HashMap<u32, Vec<u32>>,
    /// Surfaces with content, which are on the output (`wl_surface.enter`).
    on_output: HashSet<u32>,
    /// `wl_surface.enter` (true) or `leave` (false) still to send.
    output_changes: Vec<(u32, bool)>,
    /// The outputs each surface was last told it entered.
    surface_outputs: HashMap<u32, Vec<u32>>,
    /// The preferred scale each surface was last sent while there is more
    /// than one display.
    surface_scales: HashMap<u32, u32>,
    /// The display each surface is mostly on, while there is more than
    /// one: its colour description is the surface's preferred one.
    surface_heads: HashMap<u32, u32>,
    /// Surfaces may be on other outputs now.
    outputs_dirty: bool,
    /// `set_input_region` requests applied by the next commit, in buffer
    /// coordinates (`None` resets to infinite).
    pending_input_regions: HashMap<u32, Option<InputRegion>>,
    /// Committed input regions in buffer coordinates.
    input_regions: HashMap<u32, InputRegion>,
    /// Toplevels that negotiated server-side decorations; the rest draw
    /// their own (`zxdg_decoration_manager_v1` semantics).
    server_decorated: HashSet<u32>,
    a11y: A11yConn,
    /// Present when this client connected through a `wp_security_context_v1`
    /// sandbox listener (privileged globals are refused).
    security_context: Option<SecurityContext>,
    /// Shared compositor state, cloned when spawning a security-context listener.
    shared_state: Option<ClientShared>,
    /// A request in this batch may have changed what other clients see
    /// (see [`content_only_request`]); otherwise only the compositor wakes.
    wake_peers: bool,
}

/// One connected Wayland client served inside the inner server's single
/// poll set (no thread per client).
struct ClientSlot {
    client_id: u64,
    label: &'static str,
    connection: Connection,
    objects: HashMap<u32, Object>,
    context: ClientContext,
    keymap: Arc<Mutex<Option<Keymap>>>,
    a11y_hub: SharedHub,
    _capture_guard: Option<crystal_capture::LiveGuard>,
}

impl ClientSlot {
    fn open(
        stream: UnixStream,
        client_id: u64,
        trusted_shell: bool,
        shared_state: ClientShared,
        security_context: Option<SecurityContext>,
        label: &'static str,
        capture_guard: Option<crystal_capture::LiveGuard>,
    ) -> io::Result<Self> {
        let shared_for_ctx = shared_state.clone();
        let ClientShared {
            bell,
            surfaces: shared,
            presentation,
            keymap,
            output_size,
            physical_output_size,
            output_scale_120,
            input,
            clipboard,
            theme,
            gpu,
            a11y: a11y_hub,
            sandbox: _,
            pending_clients: _,
        } = shared_state;
        let client_pid = crystal_sys::net::peer_pid(&stream).unwrap_or(0);
        if client_pid > 0 {
            input.locked().client_pids.insert(client_id, client_pid);
        }
        let mut a11y_conn = A11yConn::new(Arc::clone(&a11y_hub));
        let capture_client = !trusted_shell && crystal_capture::is_capture_client(client_id);
        {
            let mut hub = a11y_hub.locked();
            hub.register_client(client_id, trusted_shell, capture_client);
            hub.set_client_pid(client_id, client_pid);
            a11y_conn.kind = hub.consumer_kind(client_id);
        }
        stream.set_nonblocking(true)?;
        let mut connection = Connection::from_stream(stream)?;
        // A client that is busy for a while gets its events when it reads again.
        connection.queue_output();
        connection.mark_inner(client_id);
        connection.register_interface(1, "wl_display");
        let objects = HashMap::from([(1, Object::Display)]);
        let last_output_size = output_size.load(Ordering::Acquire);
        let last_physical_output_size = physical_output_size.load(Ordering::Acquire);
        let last_output_scale_120 = output_scale_120.load(Ordering::Acquire);
        let last_color_generation = gpu.color.locked().0;
        let last_refresh = gpu.refresh.load(Ordering::Acquire);
        let context = ClientContext {
            client_id,
            shared,
            serial: 1,
            last_pointer_button_serial: None,
            last_contact_serial: None,
            touch_ids: Vec::new(),
            last_key_serial: None,
            last_pointer_enter_serial: None,
            fifo: fifo::Fifo::default(),
            tablet: tablet::Client::default(),
            imports: 0,
            foreign_generation: 0,
            timestamp_objects: 0,
            last_output_size,
            last_physical_output_size,
            last_output_scale_120,
            last_heads_generation: 0,
            announced_heads: Vec::new(),
            removed_globals: HashMap::new(),
            pending_callbacks: Vec::new(),
            presentation,
            presentation_version: 0,
            feedback_requests: HashMap::new(),
            feedback_queue: Vec::new(),
            toplevel_icons: HashMap::new(),
            surface_colors: HashMap::new(),
            pending_surface_colors: HashMap::new(),
            alpha_modifiers: HashMap::new(),
            surface_alpha: HashMap::new(),
            pending_alpha: HashMap::new(),
            hints: Default::default(),
            last_refresh,
            last_color_generation,
            output_size,
            physical_output_size,
            output_scale_120,
            input,
            clipboard,
            bell,
            theme,
            next_server_id: 0xff00_0000,
            trusted_shell,
            capture_client,
            shell_positions: HashMap::new(),
            gpu,
            current_dmabufs: HashMap::new(),
            pending_releases: Vec::new(),
            held_release: None,
            initial_configures: HashMap::new(),
            window_geometry: HashMap::new(),
            surface_offsets: HashMap::new(),
            spare_pixels: HashMap::new(),
            idle_windows: packed::IdleWindows::default(),
            held_input: events::HeldInput::default(),
            pointer_surface: None,
            cursor_images: HashMap::new(),
            pending_offsets: HashMap::new(),
            pending_transforms: HashMap::new(),
            buffer_transforms: HashMap::new(),
            pending_release_callbacks: HashMap::new(),
            shown_release_callbacks: HashMap::new(),
            release_callback_queue: Vec::new(),
            cached_commits: HashMap::new(),
            subsurface_stacks: HashMap::new(),
            pending_stacks: HashMap::new(),
            on_output: HashSet::new(),
            output_changes: Vec::new(),
            surface_outputs: HashMap::new(),
            surface_scales: HashMap::new(),
            surface_heads: HashMap::new(),
            outputs_dirty: false,
            pending_input_regions: HashMap::new(),
            input_regions: HashMap::new(),
            server_decorated: HashSet::new(),
            a11y: a11y_conn,
            security_context,
            shared_state: Some(shared_for_ctx),
            surface_index: surface::SurfaceIndex::default(),
            wake_peers: false,
        };
        Ok(Self {
            client_id,
            label,
            connection,
            objects,
            context,
            keymap,
            a11y_hub,
            _capture_guard: capture_guard,
        })
    }

    fn client_id(&self) -> u64 {
        self.client_id
    }

    fn label(&self) -> &'static str {
        self.label
    }

    fn poll_fd(&self) -> PollFd<'_> {
        if self.connection.has_queued_output() {
            PollFd::readable_or_writable(self.connection.as_fd())
        } else {
            PollFd::readable(self.connection.as_fd())
        }
    }

    fn frame_ready(&self) -> bool {
        waits_for_frame(&self.context) && frame_ready(&self.context)
    }

    fn next_deadline(&self) -> Option<Instant> {
        let client_id = self.client_id;
        let secret_deadline = self.context.clipboard.locked().secret_deadline(client_id);
        let a11y_deadline = if self.context.a11y.kind.is_some()
            || client_id == SHELL_CLIENT
            || self.context.a11y.changes_held
        {
            let hub = self.a11y_hub.locked();
            [
                self.context
                    .a11y
                    .kind
                    .and_then(|_| hub.next_deadline(client_id)),
                (client_id == SHELL_CLIENT)
                    .then(|| hub.reading_deadline())
                    .flatten(),
                self.context
                    .a11y
                    .changes_held
                    .then(|| hub.change_deadline(client_id))
                    .flatten(),
            ]
            .into_iter()
            .flatten()
            .min()
        } else {
            None
        };
        a11y_deadline
            .into_iter()
            .chain(secret_deadline)
            .chain(self.context.fifo.deadline())
            // The recycled pixels of a surface that stopped drawing.
            .chain(buffer::spares_deadline(&self.context.spare_pixels))
            .chain(self.context.idle_windows.deadline())
            .min()
    }

    /// Runs one nonblocking turn for this client inside panic isolation.
    /// Returns `Ok(true)` to keep serving, `Ok(false)` when cleanly closed
    /// (e.g. an accessibility consumer switched off), or `Err` on failure.
    fn step(&mut self, read_socket: bool) -> io::Result<bool> {
        let client_id = self.client_id;
        let presentation = Arc::clone(&self.context.presentation);
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.connection.flush()?;
            buffer::drop_unused_spares(&mut self.context.spare_pixels, Instant::now());
            pack_idle_windows(&mut self.context);
            // A secret this client copied is withdrawn when its time is up.
            if self
                .context
                .clipboard
                .locked()
                .expire_secret(client_id, Instant::now())
            {
                self.context.bell.ring_others(client_id);
            }
            // A consumer that was switched off is disconnected at once.
            if self.context.a11y.kind.is_some() && self.a11y_hub.locked().consumer_closed(client_id)
            {
                return Ok(false);
            }
            send_pending_state(
                &mut self.connection,
                &mut self.objects,
                &mut self.context,
                &self.keymap,
                &presentation,
            )?;
            if read_socket {
                let mut dispatched = false;
                let mut send_due = false;
                let failure = loop {
                    let message = match self.connection.receive() {
                        Ok(message) => message,
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => break None,
                        Err(error) => break Some(error),
                    };
                    dispatched = true;
                    if self.objects.len() >= MAX_OBJECTS {
                        let message = "client object limit exceeded";
                        send_display_error(
                            &mut self.connection,
                            (1, error::DISPLAY_NO_MEMORY, message.to_owned()),
                        );
                        break Some(protocol_error(message));
                    }
                    let content_only = content_only_request(&self.objects, &message);
                    if !content_only {
                        self.context.wake_peers = true;
                    }
                    let sender = message.sender_id;
                    let sync = sender == 1 && message.opcode == 0;
                    if send_due && (sync || !content_only) {
                        send_due = false;
                        if let Err(error) = send_pending_state(
                            &mut self.connection,
                            &mut self.objects,
                            &mut self.context,
                            &self.keymap,
                            &presentation,
                        ) {
                            break Some(error);
                        }
                    }
                    if let Err(error) = dispatch(
                        &mut self.connection,
                        &mut self.objects,
                        message,
                        &mut self.context,
                    ) {
                        if let Some(report) = display_error(&error, sender, &self.objects) {
                            send_display_error(&mut self.connection, report);
                        }
                        break Some(error);
                    }
                    if content_only {
                        send_due = true;
                    } else if let Err(error) = send_pending_state(
                        &mut self.connection,
                        &mut self.objects,
                        &mut self.context,
                        &self.keymap,
                        &presentation,
                    ) {
                        break Some(error);
                    }
                };
                let failure = match failure {
                    None if send_due => send_pending_state(
                        &mut self.connection,
                        &mut self.objects,
                        &mut self.context,
                        &self.keymap,
                        &presentation,
                    )
                    .err(),
                    failure => failure,
                };
                if dispatched {
                    if std::mem::take(&mut self.context.wake_peers) {
                        self.context.bell.ring_others(client_id);
                    } else {
                        self.context.bell.ring_compositor();
                    }
                }
                if let Some(error) = failure {
                    return Err(error);
                }
            }
            if waits_for_frame(&self.context) {
                self.context.bell.wait_for_frame(client_id);
            }
            self.connection.flush()?;
            Ok(true)
        }))
        .unwrap_or_else(|_| Err(io::Error::other("client handler panicked")))
    }

    /// Flushes any final error, unregisters from shared hubs, and removes all
    /// surfaces, focus, and selections owned by this client.
    fn finish(mut self) {
        let client_id = self.client_id;
        let _ = self.connection.flush();
        self.context.bell.unregister(client_id);
        {
            let wake = {
                let mut hub = self.a11y_hub.locked();
                hub.client_gone(client_id);
                hub.take_wake()
            };
            for client in wake {
                self.context.bell.ring(client);
            }
        }
        {
            let output = unpack_size(self.context.output_size.load(Ordering::Acquire));
            let now = Instant::now();
            let mut surfaces = self.context.shared.locked();
            let mut hub = self.context.input.locked();
            let removed: Vec<(u64, u32)> = surfaces
                .iter()
                .filter(|s| s.client_id == client_id && s.kind == SurfaceKind::Application)
                .map(|s| (s.client_id, s.surface_id))
                .collect();
            surfaces.retain(|surface| surface.client_id != client_id);
            let reserved = (hub.reserved_top, hub.reserved_bottom);
            for id in removed {
                hub.wm.remove_window(id, output, reserved, now);
            }
            if hub.foreign.client_gone(client_id) {
                self.context.bell.ring_clients();
            }
            if client_id == SHELL_CLIENT {
                forget_shell(&mut hub);
            }
            if hub.keyboard_focus.is_some_and(|(c, _)| c == client_id) {
                let next = hub.wm.focused();
                set_keyboard_focus(&mut hub, next);
            }
            hub.idle_inhibitors.retain(|&(c, _, _)| c != client_id);
            hub.shortcut_inhibitors.retain(|&(c, _)| c != client_id);
            hub.window_layouts.retain(|&(c, _), _| c != client_id);
            if hub.pointer_lock.is_some_and(|(c, _)| c == client_id) {
                hub.pointer_lock = None;
            }
            if hub
                .pointer_confine
                .as_ref()
                .is_some_and(|confine| confine.client == client_id)
            {
                hub.pointer_confine = None;
            }
            if hub.client_cursor_shape.is_some_and(|(c, _)| c == client_id) {
                hub.client_cursor_shape = None;
            }
            if hub.cursor_surface.is_some_and(|(c, _, _)| c == client_id) {
                hub.cursor_surface = None;
            }
            if hub
                .client_cursor
                .as_ref()
                .is_some_and(|(c, _)| *c == client_id)
            {
                hub.client_cursor = None;
            }
            if hub
                .popup_grabs
                .first()
                .is_some_and(|&(c, _, _)| c == client_id)
            {
                hub.popup_grabs.clear();
            }
            sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
            hub.client_pids.remove(&client_id);
            if let Some(method) = input_method::client_gone(&mut hub, client_id) {
                self.context.bell.ring(method);
            }
            forget_input(&mut hub, client_id);
        }
        self.context.spare_pixels.clear();
        crystal_sys::process::trim_heap();
        {
            let mut clipboard = self.context.clipboard.locked();
            clipboard.devices.remove(&client_id);
            clipboard.primary_devices.remove(&client_id);
            clipboard.queues.remove(&client_id);
            clipboard.promote_or_clear_client_selection(client_id, None);
            clipboard.clear_primary_selection(client_id, None);
            if clipboard.drag.as_ref().is_some_and(|drag| {
                drag.origin_client == client_id
                    || drag.target.is_some_and(|(target, _)| target == client_id)
            }) && let Some(source) = clipboard.drag.take().and_then(|drag| drag.source)
            {
                clipboard.push(
                    source.client,
                    ClipboardEvent::Cancelled {
                        source: source.source,
                    },
                );
            }
        }
        self.context.bell.ring_others(client_id);
    }
}

#[cfg(test)]
fn serve_client(
    stream: UnixStream,
    client_id: u64,
    trusted_shell: bool,
    shared_state: ClientShared,
) -> io::Result<()> {
    serve_client_with_security(stream, client_id, trusted_shell, shared_state, None)
}

#[cfg(test)]
fn serve_client_with_security(
    stream: UnixStream,
    client_id: u64,
    trusted_shell: bool,
    shared_state: ClientShared,
    security_context: Option<SecurityContext>,
) -> io::Result<()> {
    let bell = Arc::clone(&shared_state.bell);
    let pending = Arc::clone(&shared_state.pending_clients);
    let waker = bell.register(client_id)?;
    let slot = ClientSlot::open(
        stream,
        client_id,
        trusted_shell,
        shared_state.clone(),
        security_context,
        "test client",
        None,
    )?;
    let mut slots = vec![slot];
    let mut root_result = Ok(());
    loop {
        waker.drain();
        for entry in pending.drain() {
            if let Ok(extra) = ClientSlot::open(
                entry.stream,
                entry.client_id,
                entry.trusted_shell,
                shared_state.clone(),
                entry.security_context,
                entry.label,
                entry.capture_guard,
            ) {
                slots.push(extra);
            }
        }
        let mut idx = 0;
        let mut root_done = false;
        while idx < slots.len() {
            let is_root = slots[idx].client_id() == client_id;
            match slots[idx].step(true) {
                Ok(true) => idx += 1,
                Ok(false) => {
                    let s = slots.swap_remove(idx);
                    s.finish();
                    if is_root {
                        root_done = true;
                    }
                }
                Err(error) => {
                    let s = slots.swap_remove(idx);
                    s.finish();
                    if is_root {
                        root_result = Err(error);
                        root_done = true;
                    }
                }
            }
        }
        if root_done && slots.is_empty() {
            break;
        }
        if slots.is_empty() {
            break;
        }
        if slots.iter().any(ClientSlot::frame_ready) || pending.has_pending() {
            continue;
        }
        let now = Instant::now();
        let timeout = slots
            .iter()
            .filter_map(ClientSlot::next_deadline)
            .min()
            .map(|at| at.saturating_duration_since(now));
        let mut fds = Vec::with_capacity(slots.len() + 1);
        for s in &slots {
            fds.push(s.poll_fd());
        }
        fds.push(PollFd::readable(waker.as_fd()));
        if let Err(error) = crystal_sys::poll::wait(&mut fds, timeout) {
            root_result = Err(error);
            break;
        }
    }
    for s in slots {
        s.finish();
    }
    bell.unregister(client_id);
    root_result
}

/// Drops what the departed shell owned in the input hub. An open panel is
/// gone with it, so the keyboard goes back to the focused window, and
/// nothing meant for this shell waits for the next one. The edges it
/// reserved stay: the next shell takes them over, and giving them up would
/// resize every window twice.
fn forget_shell(hub: &mut InputHub) {
    hub.shell_ready = false;
    hub.active_panel = None;
    set_keyboard_grab(hub, None);
    hub.panel_requests.clear();
    hub.window_menu_requests.clear();
    hub.media_keys.clear();
    hub.system_bell = None;
    hub.lock_shown = None;
    // The next shell registers its portal's shortcuts and inhibitors again.
    hub.portal_inhibited = false;
    hub.portal_shortcuts.clear();
    hub.active_portal_shortcuts.clear();
    hub.shortcut_events.clear();
}

/// Drops every reference to a departed client through which input would
/// still be queued for it, then its queue.
fn forget_input(hub: &mut InputHub, client_id: u64) {
    let gone = |id: &Option<(u64, u32)>| id.is_some_and(|(client, _)| client == client_id);
    if gone(&hub.keyboard_grab) {
        set_keyboard_grab(hub, None);
    }
    if gone(&hub.pointer_focus) {
        hub.pointer_focus = None;
    }
    if gone(&hub.swap_dragging) {
        hub.swap_dragging = None;
    }
    if gone(&hub.view_focus) {
        hub.view_focus = None;
    }
    if hub.dragging.is_some_and(|drag| drag.client == client_id) {
        hub.dragging = None;
    }
    if hub.resizing.is_some_and(|drag| drag.client == client_id) {
        hub.resizing = None;
    }
    if hub
        .resize_anchor
        .is_some_and(|anchor| anchor.client == client_id)
    {
        hub.resize_anchor = None;
    }
    if hub
        .pressed_decoration
        .is_some_and(|(client, _, _)| client == client_id)
    {
        hub.pressed_decoration = None;
    }
    // What is kept for its windows would otherwise stay for good.
    hub.restore_positions.retain(|id, _| id.0 != client_id);
    hub.rule_opacity.retain(|id, _| id.0 != client_id);
    hub.window_tags.retain(|id, _| id.0 != client_id);
    hub.session_bindings.retain(|id, _| id.0 != client_id);
    hub.session_owners.retain(|_, owner| *owner != client_id);
    hub.attention.retain(|&(client, _)| client != client_id);
    hub.touch_clients.remove(&client_id);
    hub.touch_points
        .retain(|_, point| point.client != client_id);
    hub.touch_dirty.retain(|&client| client != client_id);
    hub.tablets.client_gone(client_id);
    if hub
        .gesture_target
        .is_some_and(|(client, _)| client == client_id)
    {
        hub.gesture_target = None;
    }
    hub.pending_session_restore
        .retain(|id, _| id.0 != client_id);
    hub.client_buttons
        .retain(|&(client, _)| client != client_id);
    hub.queues.remove(&client_id);
    // Attention is capped, so dead entries would crowd out live ones.
    hub.attention.retain(|&(client, _)| client != client_id);
    hub.capture_requests
        .retain(|request| request.client != client_id);
    hub.capture_results
        .retain(|&(client, ..)| client != client_id);
    hub.agent_ended.retain(|&(client, ..)| client != client_id);
    if hub
        .agent_launches
        .iter()
        .any(|launch| launch.client == client_id)
    {
        hub.agent_launches
            .retain(|launch| launch.client != client_id);
    }
    hub.agent_launchers_gone.push((client_id, u32::MAX));
}

/// The client holds frame callbacks, presentation feedback, or dma-bufs the
/// compositor still reads, all released by a presented frame.
fn waits_for_frame(context: &ClientContext) -> bool {
    !context.pending_callbacks.is_empty()
        || !context.feedback_queue.is_empty()
        || !context.pending_releases.is_empty()
        || !context.release_callback_queue.is_empty()
        || context.fifo.waits_for_frame()
}

/// Something [`waits_for_frame`] covers can be released now.
fn frame_ready(context: &ClientContext) -> bool {
    let presented = context.presentation.load(Ordering::Acquire);
    let released = context.gpu.released.load(Ordering::Acquire);
    context
        .pending_callbacks
        .iter()
        .any(|&(_, target)| target <= presented)
        || {
            let shown = context.bell.shown.locked().frame;
            context
                .feedback_queue
                .iter()
                .any(|&(_, _, target)| target <= shown)
        }
        || context
            .pending_releases
            .iter()
            .any(|&(_, generation, _)| generation <= released)
        || context
            .release_callback_queue
            .iter()
            .any(|&(generation, _)| generation <= released)
        || context.fifo.frame_ready(presented)
}

/// Requests that only change a surface's next content, which nothing but
/// the compositor reads. `wl_surface.commit` is one too: the handler sets
/// `wake_peers` itself when the commit changes what peers see.
fn content_only_request(objects: &HashMap<u32, Object>, message: &Message) -> bool {
    match objects.get(&message.sender_id) {
        // attach, damage, frame, opaque and input region, commit,
        // transform, scale, damage_buffer, offset. Not destroy.
        Some(Object::Surface { .. }) => message.opcode != 0,
        // wl_display.sync
        Some(Object::Display) => message.opcode == 0,
        Some(
            Object::Region { .. }
            | Object::Pool { .. }
            | Object::Buffer(_)
            | Object::SinglePixelBuffer { .. }
            | Object::DmabufParams { .. }
            | Object::DmabufBuffer(_)
            | Object::Viewport { .. }
            | Object::AlphaModifierSurface { .. }
            | Object::ContentType { .. }
            | Object::TearingControl { .. }
            | Object::Presentation
            | Object::PresentationFeedback
            | Object::SyncobjSurface { .. }
            | Object::SyncobjTimeline(_)
            | Object::CursorShapeDevice { .. }
            // Text input and input method requests wake their peer
            // themselves (see `input_method`).
            | Object::TextInput(_)
            | Object::InputMethod(_)
            | Object::InputMethodGrab { .. }
            | Object::VirtualKeyboard { .. },
        ) => true,
        // wl_shm.create_pool
        Some(Object::Shm { .. }) => message.opcode == 0,
        // wl_pointer.set_cursor
        Some(Object::Pointer { .. }) => message.opcode == 0,
        _ => false,
    }
}

/// What peers (the shell's window list, other apps' state) read from one
/// surface and the hub, hashed. A commit that leaves it unchanged wakes
/// only the compositor.
fn peer_view(context: &ClientContext, surface_id: u32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    {
        let surfaces = context.shared.locked();
        if let Some(surface) = surfaces
            .iter()
            .find(|s| s.client_id == context.client_id && s.surface_id == surface_id)
        {
            true.hash(&mut hasher);
            surface.title.hash(&mut hasher);
            surface.app_id.hash(&mut hasher);
            (surface.kind as u8).hash(&mut hasher);
            (surface.maximized, surface.fullscreen, surface.minimized).hash(&mut hasher);
            (surface.workspace, surface.floating, surface.tiled).hash(&mut hasher);
            surface
                .icon
                .as_ref()
                .map(|icon| Arc::as_ptr(icon) as usize)
                .hash(&mut hasher);
        }
    }
    let hub = context.input.locked();
    hub.keyboard_focus.hash(&mut hasher);
    hub.active_workspace.hash(&mut hasher);
    hub.active_panel.hash(&mut hasher);
    hub.wm.workspace_occupancy().hash(&mut hasher);
    hasher.finish()
}

fn send_pending_state(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext,
    keymap: &Mutex<Option<Keymap>>,
    presentation: &AtomicU64,
) -> io::Result<()> {
    fifo::drain(connection, objects, context)?;
    foreign::send_pending(connection, objects, context)?;
    send_pending_keymap(connection, objects, keymap)?;
    send_pending_output(connection, objects, context)?;
    send_pending_input(connection, objects, context)?;
    send_surface_outputs(connection, objects, context)?;
    send_pending_clipboard(connection, objects, context)?;
    send_shell_state(connection, objects, context)?;
    send_capture_results(connection, objects, context)?;
    agent_launcher::send_pending(connection, objects, context)?;
    input_method::send_pending(connection, objects, context, keymap)?;
    send_theme_state(connection, objects, context)?;
    send_a11y_state(connection, objects, context)?;
    send_pending_dmabuf_feedback(connection, objects, context)?;
    let released = context.gpu.released.load(Ordering::Acquire);
    let mut index = 0;
    while index < context.pending_releases.len() {
        if context.pending_releases[index].1 <= released {
            let (buffer, _, syncobj_release) = context.pending_releases.swap_remove(index);
            if let Some((timeline, point)) = syncobj_release {
                let _ = timeline.signal(point);
            } else if buffer != 0 && matches!(objects.get(&buffer), Some(Object::DmabufBuffer(_))) {
                connection.send(buffer, 0, Arguments::new())?;
            }
        } else {
            index += 1;
        }
    }
    // Release callbacks of buffers the GPU no longer reads.
    let mut index = 0;
    while index < context.release_callback_queue.len() {
        if context.release_callback_queue[index].0 <= released {
            let (_, callbacks) = context.release_callback_queue.swap_remove(index);
            commit::fire_release_callbacks(connection, objects, callbacks)?;
        } else {
            index += 1;
        }
    }
    let presented = presentation.load(Ordering::Acquire);
    // A held SHM release goes out with the frame callbacks (before them,
    // so the buffer is free when the client draws), or now when none is
    // pending to carry it.
    if context
        .pending_callbacks
        .iter()
        .all(|&(_, target)| target <= presented)
    {
        commit::send_held_release(connection, objects, context)?;
    }
    let mut callback_index = 0;
    while callback_index < context.pending_callbacks.len() {
        if context.pending_callbacks[callback_index].1 <= presented {
            let (id, _) = context.pending_callbacks.remove(callback_index);
            // `wl_callback.done` of a frame callback: the time, in ms.
            connection.send(id, 0, Arguments::new().uint(now_msec()))?;
            connection.send(1, 1, Arguments::new().uint(id))?;
            objects.remove(&id);
            connection.unregister_interface(id);
        } else {
            callback_index += 1;
        }
    }
    let shown = *context.bell.shown.locked();
    if let Some(frame) = shown.shown
        && context
            .feedback_queue
            .iter()
            .any(|&(_, _, target)| target <= shown.frame)
    {
        let nanos = frame.time.as_nanos() as u64;
        // Without the display's vblank count, the frame number counts.
        let sequence = if frame.sequence == 0 {
            shown.frame
        } else {
            frame.sequence
        };
        // `fixed_rate` (version 3): a display stamping its own flips at
        // a known refresh rate runs at that rate.
        const FIXED_RATE: u32 = 0x10;
        let fixed = frame.hardware && shown.refresh_ns != 0 && context.presentation_version >= 3;
        let feedback_flags = frame.flags() | if fixed { FIXED_RATE } else { 0 };
        let outputs: Vec<u32> = objects
            .iter()
            .filter(|(_, object)| matches!(object, Object::Output { .. }))
            .map(|(&id, _)| id)
            .collect();
        let mut index = 0;
        while index < context.feedback_queue.len() {
            let (feedback, _, target) = context.feedback_queue[index];
            if target > shown.frame {
                index += 1;
                continue;
            }
            context.feedback_queue.swap_remove(index);
            for &output in &outputs {
                connection.send(feedback, 0, Arguments::new().object(output))?;
            }
            let seconds = nanos / 1_000_000_000;
            connection.send(
                feedback,
                1,
                Arguments::new()
                    .uint((seconds >> 32) as u32)
                    .uint(seconds as u32)
                    .uint((nanos % 1_000_000_000) as u32)
                    .uint(shown.refresh_ns)
                    .uint((sequence >> 32) as u32)
                    .uint(sequence as u32)
                    .uint(feedback_flags),
            )?;
            release_feedback(connection, objects, feedback)?;
        }
    }
    Ok(())
}

/// `wp_presentation_feedback.discarded`: the content update was never
/// shown (superseded or its surface destroyed).
fn discard_feedback(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    feedback: u32,
) -> io::Result<()> {
    connection.send(feedback, 2, Arguments::new())?;
    release_feedback(connection, objects, feedback)
}

/// Feedback objects die with their final event; the client learns it from
/// `wl_display.delete_id`.
fn release_feedback(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    feedback: u32,
) -> io::Result<()> {
    connection.send(1, 1, Arguments::new().uint(feedback))?;
    objects.remove(&feedback);
    connection.unregister_interface(feedback);
    Ok(())
}

fn next_serial(context: &mut ClientContext) -> u32 {
    let serial = context.serial;
    context.serial = context.serial.wrapping_add(1).max(1);
    serial
}
fn to_fixed(value: f64) -> i32 {
    (value * 256.0).clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}
/// Surface coordinates of the shown (cropped) window to buffer coordinates.
/// The committed input region of `surface` relative to its shown
/// rectangle (the buffer cropped to the window geometry).
fn shown_input_region(context: &ClientContext, surface: u32) -> Option<InputRegion> {
    let region = context.input_regions.get(&surface)?;
    let (dx, dy) = context
        .surface_offsets
        .get(&surface)
        .copied()
        .unwrap_or((0, 0));
    Some(
        region
            .iter()
            .map(|&(x, y, width, height)| (x - dx, y - dy, width, height))
            .collect(),
    )
}

fn to_buffer_space(context: &ClientContext, surface: Option<u32>, x: f64, y: f64) -> (f64, f64) {
    let (dx, dy) = surface
        .and_then(|surface| context.surface_offsets.get(&surface))
        .copied()
        .unwrap_or((0, 0));
    (x + f64::from(dx), y + f64::from(dy))
}

fn read_new_id(body: &[u8], objects: &HashMap<u32, Object>) -> io::Result<u32> {
    let mut r = Reader::new(body);
    let id = r.uint()?;
    ensure_new_id(objects, id)?;
    Ok(id)
}
/// Whether `object` keeps a descriptor (or a kernel object) open.
fn holds_descriptor(object: &Object) -> bool {
    match object {
        Object::Pool { .. }
        | Object::Buffer(_)
        | Object::DmabufBuffer(_)
        | Object::SyncobjTimeline(_)
        | Object::SecurityContext { .. } => true,
        Object::DmabufParams { planes, .. } => !planes.is_empty(),
        _ => false,
    }
}

/// Refuses one more descriptor-holding object past
/// [`MAX_DESCRIPTOR_OBJECTS`].
fn ensure_descriptor_room(objects: &HashMap<u32, Object>) -> io::Result<()> {
    let held = objects.values().filter(|o| holds_descriptor(o)).count();
    if held >= MAX_DESCRIPTOR_OBJECTS {
        Err(protocol_error("client descriptor limit exceeded"))
    } else {
        Ok(())
    }
}

fn ensure_new_id(objects: &HashMap<u32, Object>, id: u32) -> io::Result<()> {
    if id == 0 || objects.contains_key(&id) {
        Err(protocol_error("invalid new object id"))
    } else {
        Ok(())
    }
}
/// The `wl_display.error` a protocol error is reported with: `code` from the
/// interface's `<enum name="error">`, on `object`, or on the failing
/// request's object when `None`.
#[derive(Debug)]
struct ProtocolError {
    object: Option<u32>,
    code: u32,
    message: String,
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ProtocolError {}

/// A protocol error without an interface code. It is reported on
/// `wl_display` as `invalid_method`, naming the failing object in the
/// message, as libwayland reports a malformed request.
fn protocol_error(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// A protocol error with `code` from the failing request's interface.
fn protocol_error_code(code: u32, message: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        ProtocolError {
            object: None,
            code,
            message: message.to_owned(),
        },
    )
}

/// A protocol error with `code` from `object`'s interface, for an error
/// raised on another object than the request's.
fn object_error(object: u32, code: u32, message: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        ProtocolError {
            object: Some(object),
            code,
            message: message.to_owned(),
        },
    )
}

/// The `(object, code, message)` of the `wl_display.error` for `error`,
/// raised while dispatching a request from `sender`; `None` when `error` is
/// not a protocol error (I/O, a peer that left).
fn display_error(
    error: &io::Error,
    sender: u32,
    objects: &HashMap<u32, Object>,
) -> Option<(u32, u32, String)> {
    if error.kind() != io::ErrorKind::InvalidData {
        return None;
    }
    if let Some(coded) = error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ProtocolError>())
    {
        return Some((
            coded.object.unwrap_or(sender),
            coded.code,
            coded.message.clone(),
        ));
    }
    let Some(object) = objects.get(&sender) else {
        return Some((
            1,
            error::DISPLAY_INVALID_OBJECT,
            format!("invalid object {sender}: {error}"),
        ));
    };
    Some((
        1,
        error::DISPLAY_INVALID_METHOD,
        format!("{}@{sender}: {error}", object_interface(object)),
    ))
}

/// Sends `wl_display.error` for a failed request, as far as the socket
/// takes it: the connection closes next.
fn send_display_error(connection: &mut Connection, (object, code, message): (u32, u32, String)) {
    // The message is the reader's only clue; keep it within one frame.
    let message: String = message.chars().take(1024).collect();
    let _ = connection.send(
        1,
        0,
        Arguments::new().object(object).uint(code).string(&message),
    );
    let _ = connection.flush();
}

fn peer_shutdown(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::BrokenPipe
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::UnexpectedEof
    )
}

#[cfg(test)]
mod a11y_tests;

#[cfg(test)]
mod client_tests;
#[cfg(test)]
mod input_method_tests;

#[cfg(test)]
mod tests;
