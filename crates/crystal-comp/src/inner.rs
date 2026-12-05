//! Minimal isolated inner Wayland server for Crystal clients.
use crate::a11y::{self, A11yConn, A11yHub, ConsumerKind, SharedHub};
use crate::desktop::{ClientBuffer, DamageHistory, InputEvent};
use crate::overview::{self as views, AltTab, Overview, ViewAction, WindowSource};
use crate::phone::{
    self, CardDmabuf, CardSource, HomeGesture, Switcher, SwitcherAction, SwitcherScene,
};
use crate::wm::{
    self, Direction, LayoutMode, OsdKind, PhoneDrag, ResizeEdges, SnapTarget, WindowManager,
};
use crystal_renderer::icon::CursorShape;
use crystal_renderer::{
    DecorationControl, DecorationLayout, GlassRegion, Rect, Theme, ThemeWire, Tokens, WindowState,
};
use crystal_sys::fd::{AsFd, OwnedFd};
use crystal_sys::fs::FileExt;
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

mod color_management;
mod input_method;
mod presentation_hints;
pub use color_management::OutputDescription;

const MAX_OBJECTS: usize = 4096;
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

/// `crystal_capture_v1`: the only way pixels leave the compositor, offered
/// only to the root-owned `crystal-capture` next to the compositor.
pub mod capture_wire {
    pub const VERSION: u32 = 1;
    pub const REQ_DESTROY: u16 = 0;
    pub const REQ_CAPTURE: u16 = 1;
    pub const REQ_LIST_WINDOWS: u16 = 2;
    pub const EVT_DONE: u16 = 0;
    pub const EVT_WINDOW: u16 = 1;
    pub const EVT_WINDOWS_DONE: u16 = 2;
    pub const FLAG_CHANGED_ONLY: u32 = 1;
    pub const STATUS_OK: u32 = 0;
    pub const STATUS_FAILED: u32 = 1;
    pub const STATUS_UNCHANGED: u32 = 2;
    pub const REQUESTS: &[(u16, &str)] = &[
        (REQ_DESTROY, "destroy"),
        (REQ_CAPTURE, "capture"),
        (REQ_LIST_WINDOWS, "list_windows"),
    ];
    pub const EVENTS: &[(u16, &str)] = &[
        (EVT_DONE, "done"),
        (EVT_WINDOW, "window"),
        (EVT_WINDOWS_DONE, "windows_done"),
    ];
    /// The executable the compositor trusts with pixels.
    pub const EXECUTABLE: &str = "crystal-capture";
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
const LINUX_DMABUF_VERSION: u32 = 4;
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

/// Private Crystal protocol versions and opcode tables. Verified against
/// `protocols/*.xml` using `crystal-protocol-gen` in tests.
pub mod protocol {
    pub const CRYSTAL_SHELL_VERSION: u32 = 1;
    pub const SHELL_REQ_ACTIVATE: u16 = 0;
    pub const SHELL_REQ_MINIMIZE: u16 = 1;
    pub const SHELL_REQ_CLOSE: u16 = 2;
    pub const SHELL_REQ_MOVE_TO_WORKSPACE: u16 = 3;
    pub const SHELL_REQ_SET_MAXIMIZED: u16 = 4;
    pub const SHELL_REQ_SET_FULLSCREEN: u16 = 5;
    pub const SHELL_REQ_SET_ROLE: u16 = 6;
    pub const SHELL_REQ_RESERVE_EDGE: u16 = 7;
    pub const SHELL_REQ_READY: u16 = 8;
    pub const SHELL_REQ_SET_WORKSPACE: u16 = 9;
    pub const SHELL_REQ_SET_ACTIVE_PANEL: u16 = 10;
    pub const SHELL_REQ_SET_POSITION: u16 = 11;
    pub const SHELL_REQ_LOGOUT: u16 = 12;
    pub const SHELL_REQ_SET_LAYOUT_MODE: u16 = 13;
    pub const SHELL_REQ_SET_FLOATING: u16 = 14;
    pub const SHELL_REQ_CLIPBOARD_PASTE: u16 = 15;
    pub const SHELL_REQ_CLIPBOARD_PIN: u16 = 16;
    pub const SHELL_REQ_CLIPBOARD_DELETE: u16 = 17;
    pub const SHELL_REQ_CLIPBOARD_CLEAR: u16 = 18;
    pub const SHELL_REQ_LOCK: u16 = 19;
    pub const SHELL_REQ_SET_PORTAL_INHIBIT: u16 = 20;
    pub const SHELL_REQ_REGISTER_SHORTCUT: u16 = 21;
    pub const SHELL_REQ_UNREGISTER_SHORTCUT: u16 = 22;
    pub const SHELL_REQ_OPEN_OVERVIEW: u16 = 23;
    pub const SHELL_REQ_SHOW_DESKTOP: u16 = 24;
    pub const SHELL_REQ_SET_ALWAYS_ON_TOP: u16 = 25;
    pub const SHELL_REQ_SET_PIP: u16 = 26;
    pub const SHELL_REQ_SNAP_WINDOW: u16 = 27;
    pub const SHELL_REQ_SET_LOCK_INFO: u16 = 28;

    pub const SHELL_EVT_WINDOWS_CLEAR: u16 = 0;
    pub const SHELL_EVT_WINDOW: u16 = 1;
    pub const SHELL_EVT_STATE: u16 = 2;
    pub const SHELL_EVT_OPEN_PANEL: u16 = 3;
    pub const SHELL_EVT_WINDOW_MENU: u16 = 4;
    pub const SHELL_EVT_CLIPBOARD_CLEAR: u16 = 5;
    pub const SHELL_EVT_CLIPBOARD_ITEM: u16 = 6;
    pub const SHELL_EVT_WINDOW_ICON: u16 = 7;
    pub const SHELL_EVT_MEDIA_KEY: u16 = 8;
    pub const SHELL_EVT_WALLPAPER_LUMA: u16 = 9;
    /// I8: which consumer kinds read windows (`kinds` bit 0 screen
    /// reader, bit 1 agent), sent when it changes.
    pub const SHELL_EVT_A11Y_READING: u16 = 10;
    pub const SHELL_EVT_SHORTCUT_TRIGGERED: u16 = 11;
    pub const SHELL_EVT_SYSTEM_BELL: u16 = 12;
    pub const SHELL_EVT_WINDOW_FLAGS: u16 = 13;

    pub const PANEL_START: u32 = 0;
    pub const PANEL_START_SEARCH: u32 = 1;
    pub const PANEL_QUICK_SETTINGS: u32 = 2;
    pub const PANEL_NOTIFICATION_CENTRE: u32 = 3;
    /// Sent when the compositor opens the phone app switcher (it draws the
    /// switcher itself); the shell closes its panels and banner.
    pub const PANEL_SWITCHER: u32 = 4;
    pub const PANEL_CLOSE: u32 = 5;
    pub const PANEL_MENU: u32 = 6;
    /// The taskbar's CPU and memory panel.
    pub const PANEL_USAGE: u32 = 7;
    /// Windows 11-style clipboard history panel (`Super+V`).
    pub const PANEL_CLIPBOARD: u32 = 8;
    /// Modal shell dialog (Polkit authentication, portal FileChooser/ScreenCast)
    /// drawn above the compositor scrim.
    pub const PANEL_MODAL: u32 = 9;

    pub const SHELL_REQUESTS: &[(u16, &str)] = &[
        (SHELL_REQ_ACTIVATE, "activate"),
        (SHELL_REQ_MINIMIZE, "minimize"),
        (SHELL_REQ_CLOSE, "close"),
        (SHELL_REQ_MOVE_TO_WORKSPACE, "move_to_workspace"),
        (SHELL_REQ_SET_MAXIMIZED, "set_maximized"),
        (SHELL_REQ_SET_FULLSCREEN, "set_fullscreen"),
        (SHELL_REQ_SET_ROLE, "set_role"),
        (SHELL_REQ_RESERVE_EDGE, "reserve_edge"),
        (SHELL_REQ_READY, "ready"),
        (SHELL_REQ_SET_WORKSPACE, "set_workspace"),
        (SHELL_REQ_SET_ACTIVE_PANEL, "set_active_panel"),
        (SHELL_REQ_SET_POSITION, "set_position"),
        (SHELL_REQ_LOGOUT, "logout"),
        (SHELL_REQ_SET_LAYOUT_MODE, "set_layout_mode"),
        (SHELL_REQ_SET_FLOATING, "set_floating"),
        (SHELL_REQ_CLIPBOARD_PASTE, "clipboard_paste"),
        (SHELL_REQ_CLIPBOARD_PIN, "clipboard_pin"),
        (SHELL_REQ_CLIPBOARD_DELETE, "clipboard_delete"),
        (SHELL_REQ_CLIPBOARD_CLEAR, "clipboard_clear"),
        (SHELL_REQ_LOCK, "lock"),
        (SHELL_REQ_SET_PORTAL_INHIBIT, "set_portal_inhibit"),
        (SHELL_REQ_REGISTER_SHORTCUT, "register_shortcut"),
        (SHELL_REQ_UNREGISTER_SHORTCUT, "unregister_shortcut"),
        (SHELL_REQ_OPEN_OVERVIEW, "open_overview"),
        (SHELL_REQ_SHOW_DESKTOP, "show_desktop"),
        (SHELL_REQ_SET_ALWAYS_ON_TOP, "set_always_on_top"),
        (SHELL_REQ_SET_PIP, "set_pip"),
        (SHELL_REQ_SNAP_WINDOW, "snap_window"),
        (SHELL_REQ_SET_LOCK_INFO, "set_lock_info"),
    ];
    pub const SHELL_EVENTS: &[(u16, &str)] = &[
        (SHELL_EVT_WINDOWS_CLEAR, "windows_clear"),
        (SHELL_EVT_WINDOW, "window"),
        (SHELL_EVT_STATE, "state"),
        (SHELL_EVT_OPEN_PANEL, "open_panel"),
        (SHELL_EVT_WINDOW_MENU, "window_menu"),
        (SHELL_EVT_CLIPBOARD_CLEAR, "clipboard_clear"),
        (SHELL_EVT_CLIPBOARD_ITEM, "clipboard_item"),
        (SHELL_EVT_WINDOW_ICON, "window_icon"),
        (SHELL_EVT_MEDIA_KEY, "media_key"),
        (SHELL_EVT_WALLPAPER_LUMA, "wallpaper_luma"),
        (SHELL_EVT_A11Y_READING, "a11y_reading"),
        (SHELL_EVT_SHORTCUT_TRIGGERED, "shortcut_triggered"),
        (SHELL_EVT_SYSTEM_BELL, "system_bell"),
        (SHELL_EVT_WINDOW_FLAGS, "window_flags"),
    ];

    pub const CRYSTAL_THEME_VERSION: u32 = 2;
    pub const THEME_REQ_DESTROY: u16 = 0;
    pub const THEME_EVT_TOKENS: u16 = 0;
    pub const THEME_EVT_SURFACE_TOKENS: u16 = 1;
    /// Since version 2: the output's layout (0 desktop, 1 compact/phone).
    pub const THEME_EVT_LAYOUT: u16 = 2;
    pub const LAYOUT_DESKTOP: u32 = 0;
    pub const LAYOUT_COMPACT: u32 = 1;
    pub const THEME_REQUESTS: &[(u16, &str)] = &[(THEME_REQ_DESTROY, "destroy")];
    pub const THEME_EVENTS: &[(u16, &str)] = &[
        (THEME_EVT_TOKENS, "tokens"),
        (THEME_EVT_SURFACE_TOKENS, "surface_tokens"),
        (THEME_EVT_LAYOUT, "layout"),
    ];

    /// `crystal_shell_v1.state` phone values.
    pub const PHONE_OFF: u32 = 0;
    pub const PHONE_APP: u32 = 1;
    pub const PHONE_HOME: u32 = 2;

    pub const CRYSTAL_GLASS_VERSION: u32 = 1;
    pub const GLASS_REQ_SET_REGIONS: u16 = 0;
    pub const GLASS_REQ_DESTROY: u16 = 1;
    pub const GLASS_REQUESTS: &[(u16, &str)] = &[
        (GLASS_REQ_SET_REGIONS, "set_regions"),
        (GLASS_REQ_DESTROY, "destroy"),
    ];
    pub const GLASS_EVENTS: &[(u16, &str)] = &[];
}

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

#[derive(Clone, Copy)]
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
    },
    RelativePointerMotion {
        dx: f64,
        dy: f64,
    },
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
}

/// An interactive resize. Crystal picks the size and tells the client in
/// a configure; the client draws at that size and commits. One configure
/// is in flight at a time, so a fast drag sends the latest size once the
/// client caught up instead of a configure per pointer event.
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
        min_size: (u32, u32),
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
        (
            width.max(self.min_size.0 as i32) as u32,
            height.max(self.min_size.1 as i32) as u32,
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

#[derive(Default)]
struct InputHub {
    queues: HashMap<u64, VecDeque<RoutedInput>>,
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
    /// Right Alt (evdev 100) stays Alt instead of acting as Super
    /// (Refract › Keyboard).
    right_alt_plain: bool,
    shift_down: bool,
    ctrl_down: bool,
    alt_down: bool,
    pointer_x: f64,
    pointer_y: f64,
    /// The shell surface that takes the keyboard while a panel such as
    /// Start is open (Super shortcuts stay with the compositor).
    keyboard_grab: Option<(u64, u32)>,
    terminal_requested: bool,
    files_requested: bool,
    browser_requested: bool,
    /// Print was pressed: start `crystal-capture`.
    capture_requested: bool,
    active_panel: Option<u32>,
    panel_requests: VecDeque<u32>,
    /// Volume, microphone, and backlight key presses for the shell.
    media_keys: VecDeque<u32>,
    window_menu_requests: VecDeque<(u64, u32, i32, i32)>,
    reserved_bottom: u32,
    reserved_top: u32,
    shell_ready: bool,
    /// Super is down and nothing else was pressed since: releasing it
    /// toggles the start menu.
    super_tap: bool,
    logout_requested: bool,
    lock_requested: bool,
    restore_positions: HashMap<(u64, u32), (i32, i32)>,
    wm: WindowManager,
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
    /// Where a press on the phone home bar started, while the swipe lasts.
    home_swipe: Option<(f64, f64)>,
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
    /// Registered XDG portal `GlobalShortcuts`: `(id, mods, evdev_key)`.
    portal_shortcuts: Vec<(u32, u32, u32)>,
    /// Portal shortcut IDs currently held down.
    active_portal_shortcuts: HashSet<u32>,
    /// Triggered portal shortcut events `(id, pressed)` to deliver to `crystal-shell`.
    shortcut_events: VecDeque<(u32, u32)>,
    /// The latest `xdg_system_bell_v1.ring` `(client_id, surface_id or 0)`
    /// not yet sent to `crystal-shell`.
    system_bell: Option<(u64, u32)>,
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
    /// Valid `xdg_activation_v1` tokens waiting to be consumed.
    activation_tokens: HashSet<String>,
    /// Counter for generating unique `xdg_activation_v1` token strings.
    next_activation_token: u64,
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
    /// Counter for generating unique `xx_session_v1` session IDs.
    next_session_id: u64,
    /// Active `(session_id, toplevel_name)` bindings for open windows.
    session_bindings: HashMap<wm::WindowId, (String, String)>,
    /// Restored window placement queued by `xx_session_v1.restore_toplevel` before first commit.
    pending_session_restore: HashMap<wm::WindowId, crate::session::SavedWindow>,
    /// Known `xdg_toplevel_tag_v1` tags per open window (for saving on logout).
    window_tags: HashMap<wm::WindowId, String>,
    /// Text inputs and `crystal-ime` (see [`input_method`]).
    ime: input_method::ImeHub,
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
/// What a history entry holds (`clipboard_item`'s `kind`).
const CLIP_TEXT: u32 = 0;
const CLIP_FILES: u32 = 1;
const CLIP_IMAGE: u32 = 2;
const MAX_CLIPBOARD_WIRE_BYTES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ClipboardEntry {
    id: u64,
    /// The text, or for files and images what the panel shows.
    text: Arc<str>,
    pinned: bool,
    /// [`CLIP_TEXT`], [`CLIP_FILES`], or [`CLIP_IMAGE`].
    kind: u32,
    /// Files and images: the types offered when pasted and their bytes.
    data: Option<ClipboardData>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ClipboardData {
    mime_types: Vec<String>,
    bytes: Arc<[u8]>,
    /// Images: thumbnail width, height, and premultiplied ARGB pixels.
    thumb: Option<Arc<(u32, u32, Vec<u8>)>>,
}

#[derive(Clone)]
struct SelectionDescriptor {
    /// `0` when served directly from the compositor's clipboard history.
    client: u64,
    source: u32,
    mime_types: Vec<String>,
    actions: u32,
    compositor_text: Option<Arc<str>>,
    /// Bytes served for every offered type when the history holds an image
    /// or files (`compositor_text` is `None` then).
    compositor_bytes: Option<Arc<[u8]>>,
}

#[derive(Clone)]
struct DragDescriptor {
    source: Option<SelectionDescriptor>,
    origin_client: u64,
    origin_surface: u32,
    icon_surface: Option<u32>,
    target: Option<(u64, u32)>,
    dropped: bool,
    /// The origin client's toplevel that follows the pointer
    /// (`xdg_toplevel_drag_v1.attach`).
    toplevel: Option<DraggedToplevel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DraggedToplevel {
    surface: u32,
    /// The pointer's offset from the window geometry's top-left corner.
    offset: (i32, i32),
}

/// A toplevel's own icon (`xdg_toplevel_icon_v1`), resolved when it is set.
#[derive(Debug, PartialEq, Eq)]
pub struct WindowIcon {
    /// The stock icon name; the shell resolves it from the icon theme.
    pub name: Option<String>,
    /// Side of `pixels` (0 without pixel data), at most
    /// [`TOPLEVEL_ICON_PIXELS`].
    pub size: u32,
    /// Premultiplied ARGB.
    pub pixels: Arc<[u32]>,
    /// [`TITLEBAR_ICON_PIXELS`] square, when there is pixel data.
    pub titlebar: Option<Arc<[u32]>>,
}

enum ClipboardEvent {
    Selection(Option<SelectionDescriptor>),
    Cancelled {
        source: u32,
    },
    Send {
        source: u32,
        mime_type: String,
        fd: OwnedFd,
    },
    DragEnter {
        source: Option<SelectionDescriptor>,
        surface: u32,
        x: f64,
        y: f64,
    },
    DragLeave,
    DragMotion {
        x: f64,
        y: f64,
    },
    DragDrop,
    Target {
        source: u32,
        mime_type: Option<String>,
    },
    Action {
        source: u32,
        action: u32,
    },
    DropPerformed {
        source: u32,
    },
    Finished {
        source: u32,
    },
    PrimarySelection(Option<SelectionDescriptor>),
    PrimaryCancelled {
        source: u32,
    },
    PrimarySend {
        source: u32,
        mime_type: String,
        fd: OwnedFd,
    },
}

#[derive(Default)]
struct ClipboardHub {
    devices: HashSet<u64>,
    primary_devices: HashSet<u64>,
    queues: HashMap<u64, VecDeque<ClipboardEvent>>,
    selection: Option<SelectionDescriptor>,
    primary_selection: Option<SelectionDescriptor>,
    drag: Option<DragDescriptor>,
    history: Vec<ClipboardEntry>,
    next_entry_id: u64,
    history_generation: u64,
    /// Most recently captured text for a client-owned selection, so closing
    /// the copying app preserves the clipboard instead of wiping it.
    last_captured: Option<(u64, u32, Arc<str>)>,
    /// A selection marked secret (`PASSWORD_MANAGER_HINT`): its client,
    /// source, and when Crystal withdraws it. A secret is never recorded,
    /// captured, or kept after its source goes away.
    secret: Option<(u64, u32, Instant)>,
}

impl ClipboardHub {
    /// When the secret selection `client_id` owns must be withdrawn.
    fn secret_deadline(&self, client_id: u64) -> Option<Instant> {
        self.secret
            .filter(|&(client, _, _)| client == client_id)
            .map(|(_, _, at)| at)
    }

    /// Withdraws `client_id`'s secret selection once its lifetime is over:
    /// the source is cancelled and every peer sees an empty clipboard.
    /// Answers whether peers must be woken.
    fn expire_secret(&mut self, client_id: u64, now: Instant) -> bool {
        let Some((client, source, at)) = self.secret else {
            return false;
        };
        if client != client_id || now < at {
            return false;
        }
        self.secret = None;
        let current = self
            .selection
            .as_ref()
            .is_some_and(|s| s.client == client && s.source == source);
        if !current {
            return false;
        }
        self.queues
            .entry(client)
            .or_default()
            .push_back(ClipboardEvent::Cancelled { source });
        self.promote_or_clear_client_selection(client, Some(source));
        true
    }

    fn record_text(&mut self, text: String) -> Option<u64> {
        if text.is_empty() || text.len() > MAX_CLIPBOARD_ENTRY_BYTES {
            return None;
        }
        self.record(Arc::from(text), CLIP_TEXT, None)
    }

    /// Records copied files or an image; an equal entry moves to the top.
    fn record(&mut self, text: Arc<str>, kind: u32, data: Option<ClipboardData>) -> Option<u64> {
        let mut pinned = false;
        if let Some(pos) = self.history.iter().position(|e| {
            e.kind == kind
                && match (&e.data, &data) {
                    (Some(a), Some(b)) => a.bytes == b.bytes,
                    (None, None) => e.text == text,
                    _ => false,
                }
        }) {
            pinned = self.history.remove(pos).pinned;
        }
        self.next_entry_id = self.next_entry_id.wrapping_add(1).max(1);
        let id = self.next_entry_id;
        self.history.insert(
            0,
            ClipboardEntry {
                id,
                text,
                pinned,
                kind,
                data,
            },
        );
        while self.history.iter().filter(|e| e.kind == CLIP_IMAGE).count() > MAX_CLIPBOARD_IMAGES {
            let oldest = self
                .history
                .iter()
                .rposition(|e| e.kind == CLIP_IMAGE && !e.pinned)
                .or_else(|| self.history.iter().rposition(|e| e.kind == CLIP_IMAGE));
            if let Some(index) = oldest {
                self.history.remove(index);
            }
        }
        while self.history.len() > MAX_CLIPBOARD_HISTORY {
            if let Some(idx) = self.history.iter().rposition(|e| !e.pinned) {
                self.history.remove(idx);
            } else {
                self.history.pop();
            }
        }
        self.history_generation = self.history_generation.wrapping_add(1);
        Some(id)
    }

    /// Puts a history entry back on the clipboard, served by the compositor.
    fn set_compositor_entry(&mut self, entry: &ClipboardEntry) {
        match &entry.data {
            None => self.set_compositor_selection(Arc::clone(&entry.text)),
            Some(data) => {
                self.set_compositor_selection(Arc::clone(&entry.text));
                if let Some(selection) = self.selection.as_mut() {
                    selection.mime_types.clone_from(&data.mime_types);
                    selection.compositor_text = None;
                    selection.compositor_bytes = Some(Arc::clone(&data.bytes));
                    let selection = selection.clone();
                    for queue in self.queues.values_mut() {
                        if let Some(ClipboardEvent::Selection(Some(last))) = queue.back_mut()
                            && last.client == 0
                        {
                            *last = selection.clone();
                        }
                    }
                }
            }
        }
    }

    fn set_compositor_selection(&mut self, text: Arc<str>) {
        if let Some(previous) = self.selection.as_ref()
            && previous.client != 0
        {
            self.queues
                .entry(previous.client)
                .or_default()
                .push_back(ClipboardEvent::Cancelled {
                    source: previous.source,
                });
        }
        let selection = SelectionDescriptor {
            client: 0,
            source: 0,
            mime_types: vec![
                "text/plain;charset=utf-8".into(),
                "UTF8_STRING".into(),
                "text/plain".into(),
            ],
            actions: 0,
            compositor_text: Some(text),
            compositor_bytes: None,
        };
        self.selection = Some(selection.clone());
        let peers = self.devices.iter().copied().collect::<Vec<_>>();
        for peer in peers {
            self.queues
                .entry(peer)
                .or_default()
                .push_back(ClipboardEvent::Selection(Some(selection.clone())));
        }
    }

    fn promote_or_clear_client_selection(&mut self, client_id: u64, source_filter: Option<u32>) {
        let Some(current) = self.selection.as_ref() else {
            return;
        };
        if current.client != client_id
            || source_filter.is_some_and(|source| current.source != source)
        {
            return;
        }
        let current_source = current.source;
        if self
            .secret
            .is_some_and(|(client, source, _)| client == client_id && source == current_source)
        {
            self.secret = None;
        } else if let Some((cap_client, cap_source, text)) = self.last_captured.as_ref()
            && *cap_client == client_id
            && *cap_source == current_source
        {
            let text = Arc::clone(text);
            self.selection = None;
            self.set_compositor_selection(text);
            return;
        }
        self.selection = None;
        let peers = self.devices.iter().copied().collect::<Vec<_>>();
        for peer in peers {
            self.queues
                .entry(peer)
                .or_default()
                .push_back(ClipboardEvent::Selection(None));
        }
    }

    fn clear_primary_selection(&mut self, client_id: u64, source_filter: Option<u32>) {
        let Some(current) = self.primary_selection.as_ref() else {
            return;
        };
        if current.client != client_id
            || source_filter.is_some_and(|source| current.source != source)
        {
            return;
        }
        self.primary_selection = None;
        let peers = self.primary_devices.iter().copied().collect::<Vec<_>>();
        for peer in peers {
            self.queues
                .entry(peer)
                .or_default()
                .push_back(ClipboardEvent::PrimarySelection(None));
        }
    }
}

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
    /// The part of the surface `pixels` holds, when it is trimmed to what
    /// the client drew (the desktop-icon layer); the rest is transparent.
    /// `None`: `pixels` is the whole surface.
    pub pixel_bounds: Option<Rect>,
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
    /// For a subsurface: the window it belongs to. It moves, stacks, and
    /// hides with that window.
    pub anchor: Option<SubsurfaceAnchor>,
}

/// Where a subsurface sits on the surface at the root of its tree (a
/// window, popup, or shell surface of the same client).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubsurfaceAnchor {
    pub root: u32,
    /// From the root's `(x, y)`.
    pub offset: (i32, i32),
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
    surfaces: Arc<Mutex<Vec<SurfaceSnapshot>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    presentation: Arc<AtomicU64>,
    /// When the latest frame was presented, in nanoseconds on
    /// `crystal_sys::time::monotonic` (the `wp_presentation` clock).
    presented_at: Arc<AtomicU64>,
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
        let surfaces = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let presentation = Arc::new(AtomicU64::new(0));
        let presented_at = Arc::new(AtomicU64::new(0));
        let keymap = Arc::new(Mutex::new(None));
        let output_size = Arc::new(AtomicU64::new((1280u64 << 32) | 720));
        let physical_output_size = Arc::new(AtomicU64::new((1280u64 << 32) | 720));
        let output_scale_120 = Arc::new(AtomicU32::new(120));
        let input = Arc::new(Mutex::new(InputHub::default()));
        let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
        let theme = Arc::new(Mutex::new(ThemeHub::default()));
        let protocol_errors = Arc::new(AtomicU64::new(0));
        let gpu = GpuShared::default();
        let thread_gpu = gpu.clone();
        // H1: only a root-owned install has Crystal apps at all.
        let a11y_hub: SharedHub = Arc::new(Mutex::new(A11yHub::new(
            a11y::trusted_directory(false),
            SHELL_CLIENT,
        )));
        let thread_a11y = Arc::clone(&a11y_hub);
        let thread_surfaces = Arc::clone(&surfaces);
        let thread_stop = Arc::clone(&stop);
        let thread_presentation = Arc::clone(&presentation);
        let thread_presented_at = Arc::clone(&presented_at);
        let thread_keymap = Arc::clone(&keymap);
        let thread_output_size = Arc::clone(&output_size);
        let thread_physical_output_size = Arc::clone(&physical_output_size);
        let thread_output_scale_120 = Arc::clone(&output_scale_120);
        let thread_input = Arc::clone(&input);
        let thread_clipboard = Arc::clone(&clipboard);
        let thread_theme = Arc::clone(&theme);
        let thread_protocol_errors = Arc::clone(&protocol_errors);
        let bell = Arc::new(Bell::with_compositor()?);
        let stop_waker = Arc::new(Waker::new()?);
        let thread_bell = Arc::clone(&bell);
        let thread_stop_waker = Arc::clone(&stop_waker);
        let thread = std::thread::spawn(move || {
            let mut next_client = 1u64;
            while !thread_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let client_id = next_client;
                        next_client += 1;
                        let shared = ClientShared {
                            bell: Arc::clone(&thread_bell),
                            surfaces: Arc::clone(&thread_surfaces),
                            presentation: Arc::clone(&thread_presentation),
                            presented_at: Arc::clone(&thread_presented_at),
                            keymap: Arc::clone(&thread_keymap),
                            output_size: Arc::clone(&thread_output_size),
                            physical_output_size: Arc::clone(&thread_physical_output_size),
                            output_scale_120: Arc::clone(&thread_output_scale_120),
                            input: Arc::clone(&thread_input),
                            clipboard: Arc::clone(&thread_clipboard),
                            theme: Arc::clone(&thread_theme),
                            gpu: thread_gpu.clone(),
                            a11y: Arc::clone(&thread_a11y),
                        };
                        let client_protocol_errors = Arc::clone(&thread_protocol_errors);
                        std::thread::spawn(move || {
                            if let Err(error) = serve_client(stream, client_id, false, shared)
                                && !peer_shutdown(&error)
                            {
                                client_protocol_errors.fetch_add(1, Ordering::Relaxed);
                                eprintln!(
                                    "crystal-inner: client {client_id} protocol failure: {error}"
                                );
                            }
                        });
                    }
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        let mut fds = [
                            PollFd::readable(listener.as_fd()),
                            PollFd::readable(thread_stop_waker.as_fd()),
                        ];
                        if crystal_sys::poll::wait(&mut fds, None).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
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
            presented_at,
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
        })
    }

    /// Offers `zwp_linux_dmabuf_v1` to clients that bind from now on:
    /// buffers on `main_device` (a `dev_t`) in the given format and
    /// modifier pairs. Only a renderer that can import them calls this.
    /// Fullscreen windows are asked for one of the `scanout` pairs.
    pub fn enable_dmabuf(
        &self,
        main_device: u64,
        formats: &[(u32, u64)],
        scanout: &[(u32, u64)],
    ) -> io::Result<()> {
        let mut table = crystal_sys::shm::memfd("crystal-dmabuf-formats")?;
        let mut bytes = Vec::with_capacity(formats.len() * 16);
        for &(format, modifier) in formats {
            bytes.extend_from_slice(&format.to_ne_bytes());
            bytes.extend_from_slice(&0u32.to_ne_bytes());
            bytes.extend_from_slice(&modifier.to_ne_bytes());
        }
        io::Write::write_all(&mut table, &bytes)?;
        let syncobj = crystal_sys::drm::SyncobjDevice::open_device(main_device)
            .ok()
            .map(Arc::new);
        *self.gpu.dmabuf.lock().unwrap() = Some(Arc::new(DmabufSupport {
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
        *self.gpu.dmabuf.lock().unwrap() = None;
    }
    pub fn dmabuf_enabled(&self) -> bool {
        self.gpu.dmabuf.lock().unwrap().is_some()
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
        let shared = self.client_shared();
        let protocol_errors = Arc::clone(&self.protocol_errors);
        std::thread::spawn(move || {
            if let Err(error) = serve_client(stream, client_id, true, shared)
                && !peer_shutdown(&error)
            {
                protocol_errors.fetch_add(1, Ordering::Relaxed);
                eprintln!("crystal-inner: trusted shell failure: {error}");
            }
        });
    }
    /// Attaches a consumer connection the compositor created for a consumer
    /// it spawned (I1). Only this connection is offered
    /// `crystal_a11y_consumer_v1`, and `kind` is fixed here: the consumer's
    /// `hello` must repeat it.
    pub fn attach_a11y_consumer(&self, stream: UnixStream, kind: ConsumerKind) {
        let client_id = self.a11y.lock().unwrap().register_consumer(kind);
        let shared = self.client_shared();
        let protocol_errors = Arc::clone(&self.protocol_errors);
        std::thread::spawn(move || {
            if let Err(error) = serve_client(stream, client_id, false, shared)
                && !peer_shutdown(&error)
            {
                protocol_errors.fetch_add(1, Ordering::Relaxed);
                eprintln!(
                    "crystal-inner: {} consumer failure: {error}",
                    kind.env_value()
                );
            }
        });
    }

    /// Attaches the connection the compositor made for `crystal-ime`, the
    /// only one offered `zwp_input_method_manager_v2` and
    /// `zwp_virtual_keyboard_manager_v1`.
    pub fn attach_input_method(&self, stream: UnixStream) {
        let client_id = input_method::next_ime_client_id();
        let shared = self.client_shared();
        let protocol_errors = Arc::clone(&self.protocol_errors);
        std::thread::spawn(move || {
            if let Err(error) = serve_client(stream, client_id, false, shared)
                && !peer_shutdown(&error)
            {
                protocol_errors.fetch_add(1, Ordering::Relaxed);
                eprintln!("crystal-inner: input method failure: {error}");
            }
        });
    }

    /// `Super+.` was pressed since the last call: show the emoji picker.
    pub fn take_emoji_picker_request(&self) -> bool {
        std::mem::take(&mut self.input.lock().unwrap().ime.picker_requested)
    }

    /// Disconnects every consumer of `kind` now and drops its subscriptions
    /// and pending requests (the consumer was switched off).
    pub fn close_a11y_consumers(&self, kind: ConsumerKind) {
        let wake = {
            let mut hub = self.a11y.lock().unwrap();
            hub.close_consumers(kind);
            hub.take_wake()
        };
        for client in wake {
            self.bell.ring(client);
        }
    }

    /// `--insecure-dev-consumers`: executables next to the compositor count
    /// as Crystal apps whoever owns them. Development only.
    pub fn trust_insecure_a11y_install(&self) {
        self.a11y.lock().unwrap().trust_insecure_install();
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
            let surfaces = self.surfaces.lock().unwrap();
            let mut hub = self.a11y.lock().unwrap();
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
            let mut hub = self.a11y.lock().unwrap();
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
            presented_at: Arc::clone(&self.presented_at),
            keymap: Arc::clone(&self.keymap),
            output_size: Arc::clone(&self.output_size),
            physical_output_size: Arc::clone(&self.physical_output_size),
            output_scale_120: Arc::clone(&self.output_scale_120),
            input: Arc::clone(&self.input),
            clipboard: Arc::clone(&self.clipboard),
            theme: Arc::clone(&self.theme),
            gpu: self.gpu.clone(),
            a11y: Arc::clone(&self.a11y),
        }
    }
    /// Publishes the global adaptive theme wire state to connected Crystal
    /// clients only when it changes.
    pub fn set_theme(&self, state: ThemeWire) {
        let mut theme = self.theme.lock().unwrap();
        if theme.global != state {
            theme.global = state;
            drop(theme);
            self.bell.ring_clients();
        }
    }
    /// Publishes per-surface adaptive theme overrides only when they change.
    pub fn set_surface_themes(&self, states: HashMap<(u64, u32), ThemeWire>) {
        let mut theme = self.theme.lock().unwrap();
        if theme.surfaces != states {
            theme.surfaces = states;
            drop(theme);
            self.bell.ring_clients();
        }
    }
    /// Publishes the coarse wallpaper luminance grid to the desktop client
    /// only when the wallpaper changes.
    pub fn set_wallpaper_luma(&self, luma: Option<(u32, u32, Arc<[u8]>)>) {
        let mut theme = self.theme.lock().unwrap();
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
        let raw_surfaces = self.surfaces.lock().unwrap();
        let mut input = self.input.lock().unwrap();
        sync_surfaces_into_wm(&mut input, &raw_surfaces);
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
        input_method::place_popups(&mut input.ime, &mut surfaces, output, false);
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
        let raw_surfaces = self.surfaces.lock().unwrap();
        let input = self.input.lock().unwrap();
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
        let surfaces = self.surfaces.lock().unwrap();
        let input = self.input.lock().unwrap();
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
        self.input.lock().unwrap().wm.layout_mode()
    }
    pub fn set_layout_mode(&self, mode: LayoutMode) {
        let output = unpack_size(self.output_size.load(Ordering::Acquire));
        let now = Instant::now();
        let mut surfaces = self.surfaces.lock().unwrap();
        let mut hub = self.input.lock().unwrap();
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
        self.input
            .lock()
            .unwrap()
            .wm
            .set_animations_enabled(enabled);
    }
    pub fn workspace_occupancy(&self) -> u16 {
        let surfaces = self.surfaces.lock().unwrap();
        let hub = self.input.lock().unwrap();
        let mut mask = hub.wm.workspace_occupancy();
        for s in surfaces.iter() {
            if s.kind == SurfaceKind::Application && (s.workspace as usize) < wm::WORKSPACE_COUNT {
                mask |= 1u16 << s.workspace;
            }
        }
        mask
    }
    pub fn snap_preview(&self) -> Option<Rect> {
        self.input.lock().unwrap().wm.snap_preview()
    }
    pub fn snap_popup(&self) -> Option<wm::SnapLayoutPopup> {
        self.input.lock().unwrap().snap_popup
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
        let mut hub = self.input.lock().unwrap();
        hub.window_rules = window_rules;
        hub.hot_corners = hot_corners;
        hub.shortcuts = shortcuts;
        hub.session_restore = session_restore;
        hub.hot_corner_armed = [true; 4];
    }
    /// Loads saved window session state from disk (`session-windows.json`).
    pub fn load_session(&self) {
        let store = crate::session::SessionStore::load_default();
        self.input.lock().unwrap().session_store = store;
    }
    /// Persists open windows' positions, sizes, workspaces, and flags to disk
    /// when `session_restore` is enabled.
    pub fn save_session(&self) {
        let surfaces = self.surfaces.lock().unwrap();
        let mut hub = self.input.lock().unwrap();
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
        let hub = self.input.lock().unwrap();
        if let Some(edges) = hub.resizing.map(|resize| resize.edges).or(hub.resize_hover) {
            return edges.cursor();
        }
        if let Some((client, shape)) = hub.client_cursor_shape
            && hub.pointer_focus.is_some_and(|(focus, _)| focus == client)
        {
            return shape;
        }
        CursorShape::Arrow
    }
    /// Whether any client currently holds an active `zwp_idle_inhibitor_v1` or
    /// XDG portal `Inhibit` session.
    pub fn idle_inhibited(&self) -> bool {
        let hub = self.input.lock().unwrap();
        !hub.idle_inhibitors.is_empty() || hub.portal_inhibited
    }
    /// The lock screen's notification and media lines, when the shell sent
    /// new ones.
    pub fn take_lock_info(&self) -> Option<(String, String)> {
        self.input.lock().unwrap().lock_info.take()
    }
    /// Hands a media key to the shell as if it was pressed (the lock
    /// screen's playback buttons, and media keys while locked).
    pub fn shell_media_key(&self, key: u32) {
        {
            let mut hub = self.input.lock().unwrap();
            if hub.media_keys.len() < MAX_MEDIA_KEYS {
                hub.media_keys.push_back(key);
            }
        }
        self.bell.ring_clients();
    }
    /// Whether `crystal-shell` has any pending framebuffer capture requests.
    pub fn has_capture_requests(&self) -> bool {
        !self.input.lock().unwrap().capture_requests.is_empty()
    }
    /// Drains pending frame requests from `crystal-capture`.
    pub fn take_capture_requests(&self) -> Vec<CaptureRequest> {
        self.input
            .lock()
            .unwrap()
            .capture_requests
            .drain(..)
            .collect()
    }
    /// Queues a `done` event for the `crystal-capture` that asked and wakes it.
    pub fn complete_capture(&self, client: u64, id: u32, width: u32, height: u32, status: u32) {
        self.input
            .lock()
            .unwrap()
            .capture_results
            .push_back((client, id, width, height, status));
        self.bell.ring_clients();
    }
    pub fn osd_pill(&self) -> Option<(OsdKind, String)> {
        let now = Instant::now();
        self.input
            .lock()
            .unwrap()
            .wm
            .osd_pill(now)
            .map(|pill| (pill.kind, pill.text.to_owned()))
    }
    pub fn tick_animations(&self, now: Instant) -> bool {
        let before = self.motion_view();
        let mut hub = self.input.lock().unwrap();
        let mut changed = hub.wm.tick(now);
        if let Some((win_id, button_rect, open_at)) = hub.snap_hover
            && now >= open_at
        {
            hub.snap_hover = None;
            if hub.wm.is_window_floating(win_id) && !hub.wm.is_phone() {
                let output = unpack_size(self.output_size.load(Ordering::Acquire));
                let popup_rect = wm::snap_popup_rect(button_rect, output);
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
        drop(hub);
        if changed {
            // A glide or slide frame moves windows, which only the
            // compositor draws; peers wake when it changed what they read.
            self.ring_affected(before, false);
        }
        changed
    }
    pub fn wake_timeout(&self, now: Instant) -> Option<Duration> {
        let hub = self.input.lock().unwrap();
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
        let now = Instant::now();
        let surfaces = self.surfaces.lock().unwrap();
        let mut hub = self.input.lock().unwrap();
        if let Some(open) = hub.switcher.as_ref() {
            return Some(open.scene(now));
        }
        if hub.alt_tab.is_none() && hub.overview.is_none() {
            return None;
        }
        refresh_views(&mut hub, &surfaces);
        if let Some(view) = hub.alt_tab.as_ref() {
            return view.scene(now);
        }
        hub.overview.as_ref().map(|view| view.scene(now))
    }
    /// Opens the desktop overview (`crystal-comp --open overview`).
    pub fn open_overview(&self) {
        let output = unpack_size(self.output_size.load(Ordering::Acquire));
        let surfaces = self.surfaces.lock().unwrap();
        let mut hub = self.input.lock().unwrap();
        sync_surfaces_into_wm(&mut hub, &surfaces);
        open_overview(&mut hub, &surfaces, output, Instant::now());
        drop(hub);
        drop(surfaces);
        self.bell.ring_clients();
    }
    /// Whether the desktop overview is open.
    pub fn overview_open(&self) -> bool {
        self.input.lock().unwrap().overview.is_some()
    }
    /// The keyboard layout the overview search reads typed text with.
    pub fn set_search_layout(&self, layout: &str, variant: &str, options: &str, model: &str) {
        let mut hub = self.input.lock().unwrap();
        let names = [layout, variant, options, model].map(str::to_owned);
        if hub.xkb_names != names {
            hub.xkb_names = names;
            hub.search_xkb = None;
        }
    }
    /// Whether the output is currently in phone layout (`width < 640`).
    pub fn is_phone(&self) -> bool {
        self.input.lock().unwrap().wm.is_phone()
    }
    /// Whether the phone home bar shows: an app is in front, not full
    /// screen, and the switcher is closed.
    pub fn home_bar_visible(&self) -> bool {
        let hub = self.input.lock().unwrap();
        hub.switcher.is_none()
            && hub
                .wm
                .phone_front()
                .and_then(|id| hub.wm.window(id))
                .is_some_and(|w| !w.fullscreen)
    }
    /// Shows the phone home screen (`crystal-comp --open home`).
    pub fn phone_go_home(&self) {
        let mut hub = self.input.lock().unwrap();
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
        let surfaces = self.surfaces.lock().unwrap();
        let mut hub = self.input.lock().unwrap();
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
        let mut surfaces = self.surfaces.lock().unwrap();
        let Some(index) = surfaces
            .iter()
            .position(|window| window.client_id == client && window.surface_id == surface)
            .filter(|index| surfaces[*index].kind == SurfaceKind::Application)
        else {
            return false;
        };
        let mut hub = self.input.lock().unwrap();
        sync_surfaces_into_wm(&mut hub, &surfaces);
        let reserved = (hub.reserved_top, hub.reserved_bottom);
        let id = (client, surface);
        match action {
            WindowAction::Activate => {
                hub.switcher = None;
                surfaces[index].minimized = false;
                let ws = surfaces[index].workspace;
                hub.wm.set_workspace(ws, output, reserved, now);
                hub.active_workspace = hub.wm.active_workspace();
                hub.wm.set_focused(Some(id));
                let window = surfaces.remove(index);
                surfaces.push(window);
                set_keyboard_focus(&mut hub, Some(id));
                sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
            }
            WindowAction::Minimize => {
                surfaces[index].minimized = true;
                if let Some(w) = hub.wm.window_mut(id) {
                    w.minimized = true;
                }
                let ws = surfaces[index].workspace;
                let active_ws = hub.active_workspace;
                hub.wm
                    .relayout_workspace(ws, output, reserved, now, ws == active_ws);
                if hub.keyboard_focus == Some(id) {
                    let next = hub.wm.top_window(hub.active_workspace);
                    hub.wm.set_focused(next);
                    set_keyboard_focus(&mut hub, next);
                }
                sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
            }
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
        let mut hub = self.input.lock().unwrap();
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
        std::mem::take(&mut *self.bell.frame_surfaces.lock().unwrap())
    }
    pub fn presented(&self) {
        // Every waiting callback is released below.
        self.take_frame_surfaces();
        // Stamped before the count, so a client that sees the new count
        // reads this frame's time (or a later one), never an older one.
        let now = crystal_sys::time::monotonic().as_nanos() as u64;
        self.presented_at.store(now, Ordering::Release);
        self.presentation.fetch_add(1, Ordering::Release);
        // Only clients holding callbacks, feedback, or buffers wake.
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
        let mut color = self.gpu.color.lock().unwrap();
        if color.1 == description {
            return;
        }
        *color = (color.0 + 1, description);
        drop(color);
        self.bell.ring_clients();
    }

    /// Publishes the output's refresh rate (`wl_output.mode`).
    pub fn set_output_refresh(&self, refresh_mhz: u32) {
        if self.gpu.refresh.swap(refresh_mhz, Ordering::AcqRel) != refresh_mhz {
            self.bell.ring_clients();
        }
    }

    pub fn set_output_geometry(&self, phys_w: u32, phys_h: u32, scale_120: u32) {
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
        if size_changed {
            let phone = wm::is_phone_output((width, height));
            self.theme.lock().unwrap().compact = phone;
            let mut surfaces = self.surfaces.lock().unwrap();
            let mut hub = self.input.lock().unwrap();
            let reserved = (hub.reserved_top, hub.reserved_bottom);
            let now = Instant::now();
            if !hub.wm.set_phone(phone, (width, height), reserved, now) {
                hub.wm.relayout_all((width, height), reserved, now);
            }
            if !phone {
                hub.switcher = None;
                hub.home_swipe = None;
            } else if hub.switcher.is_some() {
                // The cards were cut for the old size.
                hub.switcher = None;
            }
            if hub.alt_tab.is_some() || hub.overview.is_some() {
                // Laid out for the old size.
                close_view(&mut hub, &mut surfaces, None, (width, height), now);
            }
            let focus = hub.wm.focused();
            set_keyboard_focus(&mut hub, focus);
            sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
            drop(hub);
            drop(surfaces);
        }
        if size_changed || phys_changed || scale_changed {
            self.bell.ring_clients();
        }
    }
    pub fn set_keymap(&self, format: u32, fd: OwnedFd, size: u32) {
        let repeat = *self.repeat.lock().unwrap();
        let mut keymap = self.keymap.lock().unwrap();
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

    /// Whether Right Alt works as Super for Crystal's shortcuts.
    pub fn set_right_alt_super(&self, on: bool) {
        self.input.lock().unwrap().right_alt_plain = !on;
    }

    /// Configures the number of active XKB layout groups and whether layout
    /// groups are tracked per focused window.
    pub fn set_keyboard_layout_config(&self, num_layouts: u32, per_window: bool) {
        let mut hub = self.input.lock().unwrap();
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
        self.input.lock().unwrap().pending_group_change.take()
    }

    /// Sets the key repeat every keyboard is told about. It takes effect
    /// once a keymap exists, and clients already connected are updated.
    pub fn set_repeat_info(&self, rate: i32, delay_ms: i32) {
        *self.repeat.lock().unwrap() = (rate, delay_ms);
        let mut keymap = self.keymap.lock().unwrap();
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
        let input = self.input.lock().unwrap();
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
        std::mem::take(&mut self.input.lock().unwrap().logout_requested)
    }

    /// Whether bells flash the screen.
    pub fn set_visual_bell(&self, on: bool) {
        let mut hub = self.input.lock().unwrap();
        hub.visual_bell = on;
        hub.bell_flash &= on;
    }
    /// A bell rang since the last call, with the visual bell on.
    pub fn take_bell_flash(&self) -> bool {
        std::mem::take(&mut self.input.lock().unwrap().bell_flash)
    }

    /// Magnifier steps the zoom shortcuts asked for since the last call
    /// (positive: in).
    pub fn take_zoom_steps(&self) -> i32 {
        std::mem::take(&mut self.input.lock().unwrap().zoom_steps)
    }

    /// The lock screen's tree for the screen reader (`None` once unlocked).
    /// Cheap when nothing changed.
    pub fn set_a11y_lock_screen(&self, tree: Option<crystal_wayland::a11y::A11ySnapshot>) {
        let wake = {
            let mut hub = self.a11y.lock().unwrap();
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
        self.a11y.lock().unwrap().reader_listening()
    }

    /// Sends a screen reader command from a key the lock screen kept.
    pub fn reader_command(&self, command: u32) {
        let wake = {
            let mut hub = self.a11y.lock().unwrap();
            hub.reader_command(command);
            hub.take_wake()
        };
        for client in wake {
            self.bell.ring(client);
        }
    }

    /// The screen reader shortcut was pressed where the inner server does
    /// not route keys (the lock screen).
    pub fn request_screen_reader_toggle(&self) {
        self.input.lock().unwrap().screen_reader_toggle = true;
    }

    /// The screen reader shortcut was pressed since the last call.
    pub fn take_screen_reader_toggle(&self) -> bool {
        std::mem::take(&mut self.input.lock().unwrap().screen_reader_toggle)
    }
    pub fn take_lock_request(&self) -> bool {
        std::mem::take(&mut self.input.lock().unwrap().lock_requested)
    }
    pub fn take_terminal_request(&self) -> bool {
        std::mem::take(&mut self.input.lock().unwrap().terminal_requested)
    }
    pub fn take_capture_launch(&self) -> bool {
        std::mem::take(&mut self.input.lock().unwrap().capture_requested)
    }
    pub fn take_files_request(&self) -> bool {
        std::mem::take(&mut self.input.lock().unwrap().files_requested)
    }

    pub fn take_browser_request(&self) -> bool {
        std::mem::take(&mut self.input.lock().unwrap().browser_requested)
    }
    pub fn take_panel_request(&self) -> Option<u32> {
        self.input.lock().unwrap().panel_requests.pop_front()
    }
    pub fn take_window_menu_request(&self) -> Option<(u64, u32, i32, i32)> {
        self.input.lock().unwrap().window_menu_requests.pop_front()
    }
    /// Whether the notification centre or a modal dialog is open (the desktop
    /// draws its scrim).
    pub fn scrim(&self) -> bool {
        matches!(
            self.input.lock().unwrap().active_panel,
            Some(protocol::PANEL_NOTIFICATION_CENTRE | protocol::PANEL_MODAL)
        )
    }
    pub fn shell_ready(&self) -> bool {
        self.input.lock().unwrap().shell_ready
    }
    pub fn forward_input(&self, event: InputEvent) {
        if let InputEvent::Key { .. } = event {
            // Lock order is input before a11y, so read this first.
            let listening = self.a11y.lock().unwrap().reader_listening();
            self.input.lock().unwrap().reader_listening = listening;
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
        let dragging = self.clipboard.lock().unwrap().drag.is_some();
        self.ring_affected(before, dragging);
    }
    /// Hands screen reader keys to the broker, which queues them for the
    /// reader's connection.
    fn pass_reader_commands(&self) {
        let commands = std::mem::take(&mut self.input.lock().unwrap().reader_commands);
        if commands.is_empty() {
            return;
        }
        let wake = {
            let mut hub = self.a11y.lock().unwrap();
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
        if always || self.motion_view() != before || self.a11y.lock().unwrap().has_consumers() {
            self.bell.ring_clients();
            return;
        }
        let queued: Vec<u64> = {
            let hub = self.input.lock().unwrap();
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
        let surfaces = self.surfaces.lock().unwrap();
        let hub = self.input.lock().unwrap();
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
    fn route_input(&self, event: InputEvent) {
        let output = unpack_size(self.output_size.load(Ordering::Acquire));
        let now = Instant::now();
        let mut surfaces = self.surfaces.lock().unwrap();
        let mut hub = self.input.lock().unwrap();
        sync_surfaces_into_wm(&mut hub, &surfaces);
        input_method::place_popups(&mut hub.ime, &mut surfaces, output, true);
        let reserved = (hub.reserved_top, hub.reserved_bottom);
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
                let dx = x - hub.pointer_x;
                let dy = y - hub.pointer_y;
                if let Some((lock_client, _)) = hub.pointer_lock {
                    if dx != 0.0 || dy != 0.0 {
                        queue_input(
                            &mut hub,
                            lock_client,
                            RoutedInput::RelativePointerMotion { dx, dy },
                        );
                    }
                    return;
                }
                hub.pointer_x = x;
                hub.pointer_y = y;
                if let Some((start_x, start_y)) = hub.home_swipe {
                    // The front app follows the finger.
                    hub.wm.set_phone_drag(Some(PhoneDrag {
                        dx: x - start_x,
                        dy: start_y - y,
                    }));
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
                    let mut clipboard = self.clipboard.lock().unwrap();
                    if clipboard.drag.as_ref().is_some_and(|drag| !drag.dropped) {
                        if let Some(drag) = clipboard.drag.as_ref()
                            && let Some(icon) = drag.icon_surface
                            && let Some(surface) = surfaces.iter_mut().find(|surface| {
                                surface.client_id == drag.origin_client
                                    && surface.surface_id == icon
                            })
                        {
                            surface.x = x as i32;
                            surface.y = y as i32;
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
                        let hit =
                            stacked_candidates(&surfaces, &hub.wm, hub.active_workspace, false)
                                .filter(|surface| {
                                    Some((surface.client_id, surface.surface_id)) != exclude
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
                    let mut size = (300u32, 120u32);
                    let mut client_decorated = false;
                    if let Some(window) = surfaces.iter_mut().find(|window| {
                        window.client_id == drag.client && window.surface_id == drag.surface
                    }) {
                        window.x = new_x;
                        window.y = new_y;
                        size = (window.width, window.height);
                        client_decorated = window.client_decorated;
                    }
                    follow_anchors(&mut surfaces);
                    let frame = frame_of(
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
                    if let Some(w) = hub.wm.window_mut((drag.client, drag.surface)) {
                        w.float_frame = frame;
                        w.target_frame = frame;
                        w.snapped = None;
                    }
                    let area = wm::work_area(output, reserved);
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
                    let in_corner = [
                        x <= 4.0 && y <= 4.0,
                        x >= w - 5.0 && y <= 4.0,
                        x <= 4.0 && y >= h - 5.0,
                        x >= w - 5.0 && y >= h - 5.0,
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
                                    hub.panel_requests.push_back(panel);
                                    return;
                                }
                                crystal_config::HotCornerAction::Notifications => {
                                    hub.active_panel = (hub.active_panel
                                        != Some(protocol::PANEL_NOTIFICATION_CENTRE))
                                    .then_some(protocol::PANEL_NOTIFICATION_CENTRE);
                                    let panel = hub.active_panel.unwrap_or(protocol::PANEL_CLOSE);
                                    hub.panel_requests.push_back(panel);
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
                        let area = wm::work_area(output, reserved);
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
                    if dx != 0.0 || dy != 0.0 {
                        queue_input(
                            &mut hub,
                            client,
                            RoutedInput::RelativePointerMotion { dx, dy },
                        );
                    }
                }
            }
            InputEvent::PointerButton { button, pressed } => {
                const BTN_LEFT: u32 = 0x110;
                const BTN_RIGHT: u32 = 0x111;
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
                if let Some((start_x, start_y)) = hub.home_swipe {
                    if !pressed {
                        hub.home_swipe = None;
                        hub.wm.set_phone_drag(None);
                        let gesture = phone::resolve_home_swipe(
                            hub.pointer_x - start_x,
                            start_y - hub.pointer_y,
                        );
                        apply_home_gesture(&mut hub, &mut surfaces, gesture, output);
                    }
                    return;
                }
                if button == BTN_LEFT
                    && pressed
                    && hub.active_panel.is_none()
                    && hub.wm.is_phone()
                    && hub.pointer_y
                        >= f64::from(output.1.saturating_sub(Theme::PHONE_HOME_BAR_HEIGHT))
                    && hub
                        .wm
                        .phone_front()
                        .and_then(|id| hub.wm.window(id))
                        .is_some_and(|w| !w.fullscreen)
                {
                    hub.home_swipe = Some((hub.pointer_x, hub.pointer_y));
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
                    let mut clipboard = self.clipboard.lock().unwrap();
                    if let Some(drag) = clipboard.drag.as_mut()
                        && !drag.dropped
                    {
                        drag.dropped = true;
                        let target = drag.target;
                        let source = drag.source.clone();
                        if let Some((client, _)) = target {
                            clipboard
                                .queues
                                .entry(client)
                                .or_default()
                                .push_back(ClipboardEvent::DragDrop);
                        }
                        if let Some(source) = source {
                            clipboard
                                .queues
                                .entry(source.client)
                                .or_default()
                                .push_back(ClipboardEvent::DropPerformed {
                                    source: source.source,
                                });
                            if target.is_none() {
                                clipboard
                                    .queues
                                    .entry(source.client)
                                    .or_default()
                                    .push_back(ClipboardEvent::Cancelled {
                                        source: source.source,
                                    });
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
                                hub.window_menu_requests
                                    .push_back((client, surface, px as i32, py as i32));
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
            InputEvent::PointerAxis { axis, value } => {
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
                    queue_input(&mut hub, client, RoutedInput::PointerAxis { axis, value });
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
                            ShortcutAction::OpenTerminal | ShortcutAction::OpenTerminalAlt => {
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
                                hub.capture_requested = true;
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
                                    hub.panel_requests.push_back(panel);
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
                                hub.panel_requests.push_back(panel);
                            }
                            ShortcutAction::Notifications => {
                                hub.active_panel = (hub.active_panel
                                    != Some(protocol::PANEL_NOTIFICATION_CENTRE))
                                .then_some(protocol::PANEL_NOTIFICATION_CENTRE);
                                let panel = hub.active_panel.unwrap_or(protocol::PANEL_CLOSE);
                                hub.panel_requests.push_back(panel);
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
                        } else if hub.wm.set_workspace(target_ws, output, reserved, now) {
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
                hub.dragging = None;
                hub.swap_dragging = None;
                end_resize(&mut hub);
                hub.resize_hover = None;
                hub.home_swipe = None;
                hub.wm.set_phone_drag(None);
                hub.super_down = false;
                hub.shift_down = false;
                hub.wm.set_snap_preview(None);
                hub.snap_hover = None;
                hub.snap_popup = None;
                set_keyboard_focus(&mut hub, None);
                cancel_drag(&mut self.clipboard.lock().unwrap());
            }
            _ => {}
        }
    }
}

fn toggle_floating_maximize(
    hub: &mut InputHub,
    _surfaces: &mut [SurfaceSnapshot],
    id: (u64, u32),
    maximized: bool,
    _output: (u32, u32),
    _now: Instant,
) {
    queue_input(
        hub,
        id.0,
        RoutedInput::WindowState {
            surface: id.1,
            maximized: Some(maximized),
            fullscreen: None,
        },
    );
}

fn sync_surfaces_into_wm(hub: &mut InputHub, surfaces: &[SurfaceSnapshot]) {
    for surface in surfaces {
        if surface.kind != SurfaceKind::Application {
            continue;
        }
        let id = (surface.client_id, surface.surface_id);
        if !hub.wm.contains(id) {
            let flat_max = surface.maximized && !surface.tiled;
            let frame = frame_of(
                Rect {
                    x: surface.x,
                    y: surface.y,
                    width: surface.width,
                    height: surface.height,
                },
                flat_max,
                surface.fullscreen,
                surface.client_decorated,
            );
            hub.wm.adopt_window(
                id,
                surface.workspace,
                frame,
                surface.minimized,
                surface.maximized,
                surface.fullscreen,
                surface.floating,
            );
            hub.wm.set_client_decorated(id, surface.client_decorated);
        } else if let Some(w) = hub.wm.window_mut(id) {
            w.minimized = surface.minimized;
            w.maximized = surface.maximized;
            w.fullscreen = surface.fullscreen;
            w.workspace = surface.workspace;
            w.client_decorated = surface.client_decorated;
        }
    }
    if hub.keyboard_focus.is_none() {
        hub.keyboard_focus = hub.wm.focused();
    } else if hub.wm.focused() != hub.keyboard_focus {
        hub.wm.set_focused(hub.keyboard_focus);
    }
}

fn sync_wm_to_surfaces_and_configure(hub: &mut InputHub, surfaces: &mut [SurfaceSnapshot]) {
    let mode = hub.wm.layout_mode();
    for surface in surfaces.iter_mut() {
        if surface.kind != SurfaceKind::Application {
            continue;
        }
        let id = (surface.client_id, surface.surface_id);
        let Some(w) = hub.wm.window(id).cloned() else {
            continue;
        };
        surface.workspace = w.workspace;
        surface.minimized = w.minimized;
        surface.maximized = w.maximized;
        surface.fullscreen = w.fullscreen;
        surface.tiled = w.is_tiled(mode);
        surface.floating = w.floating;
        if w.minimized {
            continue;
        }
        if let Some(target) = hub.wm.target_content_rect(id) {
            surface.x = target.x;
            surface.y = target.y;
            if (surface.width, surface.height) != (target.width, target.height) {
                queue_input(
                    hub,
                    surface.client_id,
                    RoutedInput::Configure {
                        surface: surface.surface_id,
                        width: target.width,
                        height: target.height,
                    },
                );
            }
        }
    }
    follow_anchors(surfaces);
}

/// Stacking rank shared by rendering (`InnerServer::surfaces`) and hit
/// testing, so the pointer always reaches what is drawn on top.
/// In tiling mode, per-window floating windows sit above tiled windows,
/// and fullscreen windows sit above the taskbar panel. Window popups
/// (menus, submenus, tooltips) sit above both, so a menu that reaches the
/// taskbar, or one opened from a fullscreen window, is not hidden.
fn surface_stack_key(wm: &WindowManager, surface: &SurfaceSnapshot) -> (u8, u8, u64) {
    match surface.kind {
        SurfaceKind::Wallpaper => (0, 0, 0),
        SurfaceKind::Desktop => (1, 0, 0),
        SurfaceKind::Application => {
            let (sub_rank, z) = wm.stacking_key((surface.client_id, surface.surface_id));
            if surface.fullscreen || sub_rank == 3 {
                (5, 1, z)
            } else {
                (2, sub_rank, z)
            }
        }
        SurfaceKind::Subsurface => (3, 0, 0),
        SurfaceKind::Panel => (5, 0, 0),
        SurfaceKind::Popup => (5, 2, 0),
        SurfaceKind::TrayPopup => (6, 0, 0),
        SurfaceKind::Notification => (7, 0, 0),
        SurfaceKind::Overlay => (8, 0, 0),
    }
}

/// The root a subsurface is anchored to, when it is in `surfaces`.
fn anchor_root<'a>(
    surfaces: &'a [SurfaceSnapshot],
    surface: &SurfaceSnapshot,
) -> Option<&'a SurfaceSnapshot> {
    let anchor = surface.anchor?;
    surfaces.iter().find(|candidate| {
        candidate.anchor.is_none()
            && candidate.client_id == surface.client_id
            && candidate.surface_id == anchor.root
    })
}

/// [`surface_stack_key`] for each of `surfaces`: a subsurface stacks just
/// above its root window instead of above every window.
fn stack_keys(wm: &WindowManager, surfaces: &[SurfaceSnapshot]) -> Vec<((u8, u8, u64), bool)> {
    surfaces
        .iter()
        .map(|surface| match anchor_root(surfaces, surface) {
            Some(root) => (surface_stack_key(wm, root), true),
            None => (surface_stack_key(wm, surface), false),
        })
        .collect()
}

/// Moves anchored subsurfaces to their offsets from their roots.
fn follow_anchors(surfaces: &mut [SurfaceSnapshot]) {
    for index in 0..surfaces.len() {
        let Some(anchor) = surfaces[index].anchor else {
            continue;
        };
        let Some((x, y)) = anchor_root(surfaces, &surfaces[index]).map(|root| (root.x, root.y))
        else {
            continue;
        };
        surfaces[index].x = x + anchor.offset.0;
        surfaces[index].y = y + anchor.offset.1;
    }
}

/// The surface at the root of `surface`'s subsurface tree, when it has one.
fn subsurface_root(objects: &HashMap<u32, Object>, mut surface: u32) -> Option<u32> {
    const MAX_DEPTH: u32 = 8;
    let mut root = None;
    for _ in 0..=MAX_DEPTH {
        let Some(Object::Surface {
            role: Some(SurfaceRole::Subsurface(id)),
            ..
        }) = objects.get(&surface)
        else {
            return root;
        };
        let Some(&Object::Subsurface { parent, .. }) = objects.get(id) else {
            return root;
        };
        surface = parent;
        root = Some(parent);
    }
    None
}

/// Records where the subsurface `surface` sits on its root, so it follows
/// the root without a commit of its own.
fn anchor_subsurface(
    objects: &HashMap<u32, Object>,
    client: u64,
    surfaces: &mut [SurfaceSnapshot],
    surface: u32,
) {
    let root = subsurface_root(objects, surface).and_then(|root| {
        surfaces
            .iter()
            .find(|candidate| candidate.client_id == client && candidate.surface_id == root)
            .map(|candidate| (root, candidate.x, candidate.y))
    });
    if let Some(snapshot) = surfaces
        .iter_mut()
        .find(|candidate| candidate.client_id == client && candidate.surface_id == surface)
    {
        snapshot.anchor = root.map(|(root, x, y)| SubsurfaceAnchor {
            root,
            offset: (snapshot.x - x, snapshot.y - y),
        });
    }
}

/// The client surface under `(x, y)`, topmost first, with surface-local
/// coordinates. Application hits include the decoration frame (negative
/// local `y` is the title bar). Floating shell surfaces let the pointer
/// through where they are fully transparent, so the dock's and top bar's
/// shapes, not their bounding boxes, take input. With `modal` (a shell panel
/// is open), only the shell's popovers and menus can be hit.
fn content_rect(surface: &SurfaceSnapshot) -> Rect {
    Rect {
        x: surface.x,
        y: surface.y,
        width: surface.width,
        height: surface.height,
    }
}

fn begin_resize(
    hub: &mut InputHub,
    id: (u64, u32),
    pointer: (f64, f64),
    start: Rect,
    edges: ResizeEdges,
) {
    if !edges.any() {
        return;
    }
    let min_size = hub.wm.window(id).map_or((0, 0), |w| w.min_content_size);
    let resize = ResizeDrag::new(id, pointer, start, edges, min_size);
    hub.resize_anchor = Some(resize.anchor());
    hub.resize_hover = None;
    if let Some(w) = hub.wm.window_mut(id) {
        w.snapped = None;
    }
    hub.resizing = Some(resize);
}

/// Sends the size the pointer asks for. The window's position and frame
/// follow when the client commits at its new size (`commit_buffer`).
fn send_resize_configure(hub: &mut InputHub, resize: &mut ResizeDrag) {
    resize.sent = resize.desired;
    resize.in_flight = true;
    resize.configured = true;
    queue_input(
        hub,
        resize.client,
        RoutedInput::Configure {
            surface: resize.surface,
            width: resize.desired.0,
            height: resize.desired.1,
        },
    );
}

/// Ends a resize. A last configure without the `resizing` state gives the
/// client the final size; the anchor stays until it commits at that size.
fn end_resize(hub: &mut InputHub) {
    let Some(mut resize) = hub.resizing.take() else {
        return;
    };
    if resize.configured {
        send_resize_configure(hub, &mut resize);
    } else {
        hub.resize_anchor = None;
    }
}

/// A commit from a window being resized: place it so its anchored edges
/// stay put, and send the size the pointer moved to meanwhile.
fn settle_resize(
    hub: &mut InputHub,
    id: (u64, u32),
    size: (u32, u32),
    acked: bool,
    position: &mut (i32, i32),
) {
    if let Some(anchor) = hub.resize_anchor
        && (anchor.client, anchor.surface) == id
    {
        if let Some(right) = anchor.right {
            position.0 = right - size.0 as i32;
        }
        if let Some(bottom) = anchor.bottom {
            position.1 = bottom - size.1 as i32;
        }
        let settled = hub
            .resizing
            .is_none_or(|resize| (resize.client, resize.surface) != id);
        if settled && acked {
            hub.resize_anchor = None;
        }
    }
    if acked
        && let Some(mut resize) = hub.resizing
        && (resize.client, resize.surface) == id
    {
        resize.in_flight = false;
        if resize.desired != resize.sent {
            send_resize_configure(hub, &mut resize);
        }
        hub.resizing = Some(resize);
    }
}

/// Picks the cursor for the border under the pointer.
fn refresh_resize_hover(hub: &mut InputHub, surfaces: &[SurfaceSnapshot]) {
    let (x, y) = (hub.pointer_x, hub.pointer_y);
    hub.resize_hover =
        resize_hit(surfaces, &hub.wm, hub.active_workspace, x, y).map(|(_, edges)| edges);
}

/// Whether the window can be resized by dragging its border.
fn resizable(wm: &WindowManager, surface: &SurfaceSnapshot) -> bool {
    surface.kind == SurfaceKind::Application
        && !surface.fullscreen
        && !surface.maximized
        && !wm.is_phone()
        && !wm.is_window_tiled((surface.client_id, surface.surface_id))
}

/// The floating window whose resize border is under `(x, y)`, and the
/// edges it grabs. Whatever is stacked above the border covers it.
fn resize_hit(
    surfaces: &[SurfaceSnapshot],
    wm: &WindowManager,
    workspace: u8,
    x: f64,
    y: f64,
) -> Option<((u64, u32), ResizeEdges)> {
    for surface in stacked_candidates(surfaces, wm, workspace, false) {
        if resizable(wm, surface) {
            let frame = hit_bounds(surface, wm);
            let inside = if surface.client_decorated {
                0
            } else {
                wm::RESIZE_BORDER_INSIDE
            };
            if let Some(edges) = wm::resize_edges_at(frame, x, y, inside) {
                return Some(((surface.client_id, surface.surface_id), edges));
            }
        }
        if takes_hit(surface, wm, x, y) {
            return None;
        }
    }
    None
}

fn hit_window(
    surfaces: &[SurfaceSnapshot],
    wm: &WindowManager,
    workspace: u8,
    x: f64,
    y: f64,
) -> Option<(u64, u32, f64, f64)> {
    hit_surface(surfaces, wm, workspace, x, y, false)
}

fn hit_menu(surfaces: &[SurfaceSnapshot], hub: &InputHub) -> Option<(u64, u32, f64, f64)> {
    let (client, id) = hub.keyboard_grab?;
    let menu = surfaces.iter().find(|surface| {
        (surface.client_id, surface.surface_id) == (client, id)
            && surface.kind == SurfaceKind::Overlay
    })?;
    let x = hub.pointer_x - f64::from(menu.x);
    let y = hub.pointer_y - f64::from(menu.y);
    (x >= 0.0 && x < f64::from(menu.width) && y >= 0.0 && y < f64::from(menu.height))
        .then_some((client, id, x, y))
}

fn hit_surface(
    surfaces: &[SurfaceSnapshot],
    wm: &WindowManager,
    workspace: u8,
    x: f64,
    y: f64,
    modal: bool,
) -> Option<(u64, u32, f64, f64)> {
    stacked_candidates(surfaces, wm, workspace, modal)
        .find(|surface| takes_hit(surface, wm, x, y))
        .map(|surface| {
            (
                surface.client_id,
                surface.surface_id,
                x - f64::from(surface.x),
                y - f64::from(surface.y),
            )
        })
}

/// The surfaces that take pointer input, topmost first.
fn stacked_candidates<'a>(
    surfaces: &'a [SurfaceSnapshot],
    wm: &WindowManager,
    workspace: u8,
    modal: bool,
) -> impl Iterator<Item = &'a SurfaceSnapshot> {
    let takes_input = |surface: &SurfaceSnapshot| match surface.kind {
        SurfaceKind::Application => {
            let id = (surface.client_id, surface.surface_id);
            !modal
                && !surface.minimized
                && if wm.is_phone() {
                    wm.shows_window(id, surface.workspace)
                } else {
                    surface.workspace == workspace
                }
        }
        // Input method popups are hidden while no text field is active.
        SurfaceKind::Popup => !modal && !surface.minimized,
        SurfaceKind::Desktop | SurfaceKind::Panel | SurfaceKind::Notification => !modal,
        // While a shell panel is open only the shell's popovers and
        // menus take input.
        SurfaceKind::TrayPopup => !modal || surface.client_id == SHELL_CLIENT,
        // Drag icons are overlays too, but only the shell's take input.
        SurfaceKind::Overlay => surface.client_id == SHELL_CLIENT,
        // The wallpaper takes clicks on empty desktop (deselect, menus).
        SurfaceKind::Wallpaper => !modal,
        SurfaceKind::Subsurface => !modal,
    };
    let mut candidates = surfaces
        .iter()
        .enumerate()
        .filter(|(_, surface)| {
            // Sub-surfaces take input like any surface (Chromium draws its
            // in-window menus and bubbles in them), but only while their
            // window does.
            takes_input(surface) && anchor_root(surfaces, surface).is_none_or(takes_input)
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|(index, surface)| {
        let key = match anchor_root(surfaces, surface) {
            Some(root) => (surface_stack_key(wm, root), true),
            None => (surface_stack_key(wm, surface), false),
        };
        (key, *index)
    });
    candidates.into_iter().rev().map(|(_, surface)| surface)
}

/// The rectangle a surface takes the pointer in: the whole frame of a
/// window Crystal decorates, otherwise the surface itself.
fn hit_bounds(surface: &SurfaceSnapshot, wm: &WindowManager) -> Rect {
    if surface.kind == SurfaceKind::Application
        && !surface.fullscreen
        && !surface.client_decorated
        && !wm.is_phone()
    {
        let tiled = wm.is_window_tiled((surface.client_id, surface.surface_id));
        DecorationLayout::for_window(
            content_rect(surface),
            WindowState {
                maximized: surface.maximized && !tiled,
                tiled,
                ..WindowState::FLOATING
            },
        )
        .frame
    } else {
        content_rect(surface)
    }
}

/// Whether `surface` takes a press at `(x, y)`.
fn takes_hit(surface: &SurfaceSnapshot, wm: &WindowManager, x: f64, y: f64) -> bool {
    let bounds = hit_bounds(surface, wm);
    let inside = x >= f64::from(bounds.x)
        && x < f64::from(bounds.x + bounds.width as i32)
        && y >= f64::from(bounds.y)
        && y < f64::from(bounds.y + bounds.height as i32);
    // Applications and the desktop take clicks on their whole area;
    // floating shell glass only where it is drawn.
    inside
        && in_input_region(surface, x, y)
        && (matches!(
            surface.kind,
            SurfaceKind::Application | SurfaceKind::Desktop
        ) || opaque_at(surface, x, y))
}

/// Whether `(x, y)` is inside the surface's input region. Crystal's frame
/// around the content always takes input.
fn in_input_region(surface: &SurfaceSnapshot, x: f64, y: f64) -> bool {
    let Some(region) = surface.input_region.as_deref() else {
        return true;
    };
    let (x, y) = (x - f64::from(surface.x), y - f64::from(surface.y));
    let in_content =
        x >= 0.0 && y >= 0.0 && x < f64::from(surface.width) && y < f64::from(surface.height);
    !in_content
        || region.iter().any(|&(left, top, width, height)| {
            x >= f64::from(left)
                && y >= f64::from(top)
                && x < f64::from(left) + f64::from(width)
                && y < f64::from(top) + f64::from(height)
        })
}

const INPUT_ALPHA_THRESHOLD: u32 = 0x50;

/// Whether a surface's pixel at output position `(x, y)` is solid enough to
/// take input (above the glass alpha threshold, so soft shadows do not).
/// Opaque (XRGB) buffers always are, and so are GPU buffers: Crystal holds
/// no pixels of those, and their window geometry (shadows cropped off) is
/// all that is shown.
fn opaque_at(surface: &SurfaceSnapshot, x: f64, y: f64) -> bool {
    if !surface.argb || surface.dmabuf.is_some() {
        return true;
    }
    let column = (x - f64::from(surface.x)) as usize;
    let row = (y - f64::from(surface.y)) as usize;
    surface
        .pixels
        .get(row * surface.width as usize + column)
        .is_some_and(|pixel| pixel >> 24 > INPUT_ALPHA_THRESHOLD)
}

fn route_drag_motion(clipboard: &mut ClipboardHub, hit: Option<(u64, u32, f64, f64)>) {
    let Some(drag) = clipboard.drag.as_ref() else {
        return;
    };
    let source = drag.source.clone();
    let previous = drag.target;
    let eligible =
        hit.filter(|(client, _, _, _)| source.is_some() || *client == drag.origin_client);
    let next = eligible.map(|(client, surface, _, _)| (client, surface));
    if previous != next {
        if let Some((client, _)) = previous {
            clipboard
                .queues
                .entry(client)
                .or_default()
                .push_back(ClipboardEvent::DragLeave);
            if let Some(source) = source.as_ref() {
                clipboard
                    .queues
                    .entry(source.client)
                    .or_default()
                    .push_back(ClipboardEvent::Target {
                        source: source.source,
                        mime_type: None,
                    });
                clipboard
                    .queues
                    .entry(source.client)
                    .or_default()
                    .push_back(ClipboardEvent::Action {
                        source: source.source,
                        action: 0,
                    });
            }
        }
        if let Some((client, surface, x, y)) = eligible {
            clipboard
                .queues
                .entry(client)
                .or_default()
                .push_back(ClipboardEvent::DragEnter {
                    source: source.clone(),
                    surface,
                    x,
                    y,
                });
        }
        if let Some(drag) = clipboard.drag.as_mut() {
            drag.target = next;
        }
    } else if let Some((client, _, x, y)) = eligible {
        clipboard
            .queues
            .entry(client)
            .or_default()
            .push_back(ClipboardEvent::DragMotion { x, y });
    }
}

fn cancel_drag(clipboard: &mut ClipboardHub) {
    let Some(drag) = clipboard.drag.take() else {
        return;
    };
    if let Some((client, _)) = drag.target {
        clipboard
            .queues
            .entry(client)
            .or_default()
            .push_back(ClipboardEvent::DragLeave);
    }
    if let Some(source) = drag.source {
        clipboard
            .queues
            .entry(source.client)
            .or_default()
            .push_back(ClipboardEvent::Cancelled {
                source: source.source,
            });
    }
}

/// Super tap and Super+R: open Start (`panel` is `PANEL_START` or
/// `PANEL_START_SEARCH`), or close it when it is already open. The shell
/// owns Start itself and confirms with `set_active_panel`.
/// Shows the phone home screen: nothing has focus, every app stays open.
fn phone_go_home(hub: &mut InputHub) {
    hub.wm.phone_go_home();
    set_keyboard_focus(hub, None);
}

/// Brings phone app `id` to the front.
fn phone_activate(hub: &mut InputHub, surfaces: &mut Vec<SurfaceSnapshot>, id: (u64, u32)) {
    if let Some(index) = surfaces
        .iter()
        .position(|s| (s.client_id, s.surface_id) == id)
    {
        surfaces[index].minimized = false;
        let window = surfaces.remove(index);
        surfaces.push(window);
    }
    hub.wm.set_focused(Some(id));
    set_keyboard_focus(hub, Some(id));
    sync_wm_to_surfaces_and_configure(hub, surfaces);
}

fn apply_home_gesture(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    gesture: HomeGesture,
    output: (u32, u32),
) {
    match gesture {
        HomeGesture::Home => phone_go_home(hub),
        HomeGesture::Switcher => open_switcher(hub, surfaces, output),
        HomeGesture::Previous | HomeGesture::Next => {
            let step = if gesture == HomeGesture::Next { 1 } else { -1 };
            if let Some(id) = hub.wm.phone_cycle(step) {
                phone_activate(hub, surfaces, id);
            }
        }
    }
}

fn card_dmabuf(s: &SurfaceSnapshot) -> Option<CardDmabuf> {
    s.dmabuf.as_ref().map(|buffer| CardDmabuf {
        id: (s.client_id, s.surface_id),
        buffer: Arc::clone(buffer),
        buffer_size: s.buffer_size,
        source_offset: s.source_offset,
        argb: s.argb,
        color: s.color,
        history: s.history.clone(),
    })
}

/// Opens the phone app switcher: closes shell panels and builds one card
/// per open app from its last frame, scaled once.
fn open_switcher(hub: &mut InputHub, surfaces: &[SurfaceSnapshot], output: (u32, u32)) {
    if !hub.wm.is_phone() || hub.switcher.is_some() {
        return;
    }
    close_panel(hub);
    hub.panel_requests.push_back(protocol::PANEL_SWITCHER);
    hub.home_swipe = None;
    hub.wm.set_phone_drag(None);
    let sources: Vec<CardSource<'_>> = hub
        .wm
        .phone_recent()
        .into_iter()
        .filter_map(|id| {
            surfaces
                .iter()
                .find(|s| s.kind == SurfaceKind::Application && (s.client_id, s.surface_id) == id)
                .map(|s| CardSource {
                    id,
                    app_id: &s.app_id,
                    title: &s.title,
                    pixels: &s.pixels,
                    buffer_size: s.buffer_size,
                    argb: s.argb,
                    dmabuf: card_dmabuf(s),
                })
        })
        .collect();
    let animations = hub.wm.animations_enabled();
    hub.switcher = Some(Switcher::open(
        &sources,
        output,
        wm::phone_area(output),
        animations,
    ));
    update_pointer_focus(hub, None);
}

/// Input while the switcher is open: it takes the pointer and keyboard.
fn route_switcher_input(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    event: InputEvent,
    now: Instant,
) {
    let Some(switcher) = hub.switcher.as_mut() else {
        return;
    };
    let action = match event {
        InputEvent::PointerMotion { x, y } => {
            hub.pointer_x = x;
            hub.pointer_y = y;
            switcher.motion(x, y);
            SwitcherAction::None
        }
        InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        } => switcher.press(hub.pointer_x, hub.pointer_y),
        InputEvent::PointerButton {
            button: 0x110,
            pressed: false,
        } => switcher.release(now),
        InputEvent::PointerAxis { value, .. } if value.abs() > 0.01 => {
            switcher.step(if value > 0.0 { 1 } else { -1 });
            SwitcherAction::None
        }
        InputEvent::Key { key, pressed } => {
            if matches!(key, 42 | 54) {
                hub.shift_down = pressed;
            }
            if matches!(key, 100 | 125 | 126) {
                hub.super_down = pressed;
                hub.super_tap = false;
                return;
            }
            match (pressed, key) {
                (false, _) => SwitcherAction::None,
                // Super+Tab again returns to the app.
                (true, 15) if hub.super_down => SwitcherAction::Return,
                (true, _) => switcher.key(key, now),
            }
        }
        InputEvent::Focus(false) => {
            hub.super_down = false;
            hub.shift_down = false;
            SwitcherAction::None
        }
        _ => SwitcherAction::None,
    };
    match action {
        SwitcherAction::None => {}
        SwitcherAction::Open(id) => {
            hub.switcher = None;
            phone_activate(hub, surfaces, id);
        }
        SwitcherAction::Close(id) => {
            queue_input(hub, id.0, RoutedInput::Close { surface: id.1 });
            if hub.switcher.as_ref().is_some_and(Switcher::finished) {
                hub.switcher = None;
                phone_go_home(hub);
            }
        }
        SwitcherAction::Home => {
            hub.switcher = None;
            phone_go_home(hub);
        }
        SwitcherAction::Return => hub.switcher = None,
    }
}

/// Every desktop window the switcher and overview show, most recently
/// used first. Dialogs come with their parent.
fn window_sources<'a>(hub: &InputHub, surfaces: &'a [SurfaceSnapshot]) -> Vec<WindowSource<'a>> {
    let mut windows: Vec<&wm::ManagedWindow> = hub
        .wm
        .windows()
        .iter()
        .filter(|w| w.parent.is_none())
        .collect();
    windows.sort_by_key(|w| std::cmp::Reverse(w.z_order));
    windows
        .into_iter()
        .filter_map(|w| {
            let s = surfaces.iter().find(|s| {
                s.kind == SurfaceKind::Application && (s.client_id, s.surface_id) == w.id
            })?;
            Some(WindowSource {
                id: w.id,
                app_id: &s.app_id,
                title: &s.title,
                pixels: &s.pixels,
                buffer_size: s.buffer_size,
                argb: s.argb,
                dmabuf: card_dmabuf(s),
                workspace: w.workspace,
                frame: Rect {
                    x: s.x,
                    y: s.y,
                    width: s.width,
                    height: s.height,
                },
            })
        })
        .take(views::MAX_WINDOWS)
        .collect()
}

/// Takes the keyboard from the focused window while a view is open, so it
/// does not see Alt or Super held forever.
fn take_keyboard_for_view(hub: &mut InputHub) {
    close_panel(hub);
    hub.view_focus = hub.keyboard_focus;
    set_keyboard_focus(hub, None);
    update_pointer_focus(hub, None);
}

fn open_alt_tab(
    hub: &mut InputHub,
    surfaces: &[SurfaceSnapshot],
    output: (u32, u32),
    now: Instant,
) {
    if hub.wm.is_phone() || hub.alt_tab.is_some() || hub.overview.is_some() {
        return;
    }
    let windows = window_sources(hub, surfaces);
    if windows.is_empty() {
        return;
    }
    let view = AltTab::open(
        &windows,
        output,
        hub.shift_down,
        hub.wm.animations_enabled(),
        now,
    );
    drop(windows);
    hub.alt_tab = Some(view);
    take_keyboard_for_view(hub);
}

fn open_overview(
    hub: &mut InputHub,
    surfaces: &[SurfaceSnapshot],
    output: (u32, u32),
    now: Instant,
) {
    if hub.wm.is_phone() || hub.alt_tab.is_some() || hub.overview.is_some() {
        return;
    }
    let windows = window_sources(hub, surfaces);
    let view = Overview::open(
        &windows,
        hub.wm.active_workspace(),
        hub.wm.workspace_occupancy(),
        output,
        hub.wm.animations_enabled(),
        now,
    );
    drop(windows);
    hub.overview = Some(view);
    take_keyboard_for_view(hub);
    // The shell closes its panels and banner, as for the phone switcher.
    hub.panel_requests.push_back(protocol::PANEL_SWITCHER);
}

/// Brings an open view in line with the windows (live thumbnails, closed
/// windows, workspace moves).
fn refresh_views(hub: &mut InputHub, surfaces: &[SurfaceSnapshot]) {
    if hub.alt_tab.is_none() && hub.overview.is_none() {
        return;
    }
    let windows = window_sources(hub, surfaces);
    let active = hub.wm.active_workspace();
    let occupancy = hub.wm.workspace_occupancy();
    // The sources borrow `surfaces`, not the hub, but the borrow checker
    // sees `hub.wm`; collect what the views need first.
    let InputHub {
        alt_tab, overview, ..
    } = hub;
    if let Some(view) = alt_tab.as_mut() {
        view.refresh(&windows);
    }
    if let Some(view) = overview.as_mut() {
        view.refresh(&windows, active, occupancy);
    }
}

/// Closes the switcher or overview, bringing `activate` to the front, or
/// giving the keyboard back to the window that had it.
fn close_view(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    activate: Option<(u64, u32)>,
    output: (u32, u32),
    now: Instant,
) {
    hub.alt_tab = None;
    hub.overview = None;
    hub.search_xkb = None;
    let previous = hub.view_focus.take();
    match activate.filter(|&id| hub.wm.contains(id)) {
        Some(id) => desk_activate(hub, surfaces, id, output, now),
        None => {
            let focus = previous
                .filter(|&id| {
                    hub.wm
                        .window(id)
                        .is_some_and(|w| w.workspace == hub.active_workspace && !w.minimized)
                })
                .or_else(|| hub.wm.focused());
            set_keyboard_focus(hub, focus);
        }
    }
}

/// Shows `id`'s workspace, restores the window if minimized, and brings it
/// to the front with the keyboard.
fn desk_activate(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    id: (u64, u32),
    output: (u32, u32),
    now: Instant,
) {
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    let Some(index) = surfaces
        .iter()
        .position(|s| (s.client_id, s.surface_id) == id)
    else {
        return;
    };
    surfaces[index].minimized = false;
    let (workspace, minimized) = hub
        .wm
        .window(id)
        .map_or((surfaces[index].workspace, false), |w| {
            (w.workspace, w.minimized)
        });
    if hub.wm.set_workspace(workspace, output, reserved, now) {
        hub.active_workspace = hub.wm.active_workspace();
        hub.pointer_focus = None;
    }
    hub.wm.set_focused(Some(id));
    if minimized {
        hub.wm
            .relayout_workspace(workspace, output, reserved, now, true);
    }
    let window = surfaces.remove(index);
    surfaces.push(window);
    set_keyboard_focus(hub, Some(id));
    sync_wm_to_surfaces_and_configure(hub, surfaces);
}

/// Moves a window to another workspace from the overview.
fn desk_move(
    hub: &mut InputHub,
    surfaces: &mut [SurfaceSnapshot],
    id: (u64, u32),
    workspace: u8,
    output: (u32, u32),
    now: Instant,
) {
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    let target = workspace.min(wm::MAX_WORKSPACE);
    if !hub.wm.move_to_workspace(id, target, output, reserved, now) {
        return;
    }
    if let Some(surface) = surfaces
        .iter_mut()
        .find(|s| (s.client_id, s.surface_id) == id)
    {
        surface.workspace = target;
    }
    if hub.view_focus == Some(id) {
        hub.view_focus = None;
    }
    sync_wm_to_surfaces_and_configure(hub, surfaces);
}

fn apply_view_action(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    action: ViewAction,
    output: (u32, u32),
    now: Instant,
) {
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    match action {
        ViewAction::None => {}
        ViewAction::Cancel => close_view(hub, surfaces, None, output, now),
        ViewAction::Activate(id) => close_view(hub, surfaces, Some(id), output, now),
        ViewAction::CloseWindow(id) => queue_input(hub, id.0, RoutedInput::Close { surface: id.1 }),
        ViewAction::MoveWindow(id, workspace) => {
            desk_move(hub, surfaces, id, workspace, output, now);
            refresh_views(hub, surfaces);
        }
        ViewAction::Workspace(workspace) => {
            if hub.wm.set_workspace(workspace, output, reserved, now) {
                hub.active_workspace = hub.wm.active_workspace();
                hub.pointer_focus = None;
                hub.view_focus = hub.wm.focused();
                sync_wm_to_surfaces_and_configure(hub, surfaces);
            }
            refresh_views(hub, surfaces);
        }
    }
}

/// Tracks Shift, Ctrl, Alt, and Super while a view holds the keyboard.
/// Returns whether `key` was a modifier.
fn track_view_modifier(hub: &mut InputHub, key: u32, pressed: bool) -> bool {
    match key {
        42 | 54 => hub.shift_down = pressed,
        29 | 97 => hub.ctrl_down = pressed,
        56 => hub.alt_down = pressed,
        100 if hub.right_alt_plain => hub.alt_down = pressed,
        100 | 125 | 126 => {
            if pressed && !hub.super_down {
                hub.super_tap = true;
            }
            hub.super_down = pressed;
        }
        _ => {
            if pressed {
                hub.super_tap = false;
            }
            return false;
        }
    }
    true
}

/// Input while `Alt+Tab` is open: it takes the pointer and keyboard until
/// Alt goes up.
fn route_alt_tab_input(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    event: InputEvent,
    output: (u32, u32),
    now: Instant,
) {
    let action = match event {
        InputEvent::PointerMotion { x, y } => {
            hub.pointer_x = x;
            hub.pointer_y = y;
            if let Some(view) = hub.alt_tab.as_mut().filter(|view| view.visible(now)) {
                view.motion(x, y);
            }
            ViewAction::None
        }
        InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        } => {
            let (x, y) = (hub.pointer_x, hub.pointer_y);
            hub.alt_tab
                .as_mut()
                .filter(|view| view.visible(now))
                .map_or(ViewAction::None, |view| view.press(x, y))
        }
        InputEvent::Key { key, pressed } => {
            let was_alt = hub.alt_down;
            if track_view_modifier(hub, key, pressed) {
                if was_alt && !hub.alt_down {
                    hub.alt_tab
                        .as_ref()
                        .map_or(ViewAction::Cancel, AltTab::release)
                } else {
                    ViewAction::None
                }
            } else if pressed {
                let shift = hub.shift_down;
                hub.alt_tab
                    .as_mut()
                    .map_or(ViewAction::None, |view| view.key(key, shift))
            } else {
                ViewAction::None
            }
        }
        InputEvent::Focus(false) => {
            hub.super_down = false;
            hub.shift_down = false;
            hub.ctrl_down = false;
            hub.alt_down = false;
            ViewAction::Cancel
        }
        _ => ViewAction::None,
    };
    apply_view_action(hub, surfaces, action, output, now);
}

/// The text a key types into the overview search, read with the
/// configured layout.
fn search_text(hub: &mut InputHub, key: u32, pressed: bool) -> Option<String> {
    if hub.search_xkb.is_none() && pressed {
        let [layout, variant, options, model] = &hub.xkb_names;
        let names = crystal_sys::xkb::RuleNames {
            rules: None,
            model: (!model.is_empty()).then_some(model.as_str()),
            layout: (!layout.is_empty()).then_some(layout.as_str()),
            variant: (!variant.is_empty()).then_some(variant.as_str()),
            options: (!options.is_empty()).then_some(options.as_str()),
        };
        let mut state = crystal_sys::xkb::Keymap::from_names(&names)
            .and_then(|keymap| keymap.new_state())
            .ok()?;
        state.set_locked_layout(hub.current_group);
        if hub.shift_down {
            state.update_key(42, true);
        }
        hub.search_xkb = Some(state);
    }
    let state = hub.search_xkb.as_mut()?;
    state.update_key(key, pressed);
    if !pressed || hub.ctrl_down || hub.alt_down || hub.super_down {
        return None;
    }
    state.key_utf8(key)
}

/// Input while the overview is open: it takes the pointer and keyboard.
fn route_overview_input(
    hub: &mut InputHub,
    surfaces: &mut Vec<SurfaceSnapshot>,
    event: InputEvent,
    output: (u32, u32),
    now: Instant,
) {
    let (x, y) = (hub.pointer_x, hub.pointer_y);
    let action = match event {
        InputEvent::PointerMotion { x, y } => {
            hub.pointer_x = x;
            hub.pointer_y = y;
            if let Some(view) = hub.overview.as_mut() {
                view.motion(x, y);
            }
            ViewAction::None
        }
        InputEvent::PointerButton { button, pressed } => match (button, pressed) {
            (0x110, true) | (0x112, true) => hub
                .overview
                .as_mut()
                .map_or(ViewAction::None, |view| view.press(x, y, button == 0x112)),
            (0x110, false) => hub
                .overview
                .as_mut()
                .map_or(ViewAction::None, Overview::release),
            _ => ViewAction::None,
        },
        InputEvent::Key { key, pressed } => {
            let was_super = hub.super_down;
            if track_view_modifier(hub, key, pressed) {
                if let Some(state) = hub.search_xkb.as_mut() {
                    state.update_key(key, pressed);
                }
                // A tap on Super closes the overview, like Esc.
                if was_super && !hub.super_down && std::mem::take(&mut hub.super_tap) {
                    ViewAction::Cancel
                } else {
                    ViewAction::None
                }
            } else if pressed && key == 15 && hub.super_down {
                // Super+Tab again closes it.
                ViewAction::Cancel
            } else if pressed && matches!(key, 1 | 14 | 15 | 28 | 96 | 103 | 105 | 106 | 108 | 111)
            {
                hub.overview
                    .as_mut()
                    .map_or(ViewAction::None, |view| view.key(key))
            } else {
                if let Some(text) = search_text(hub, key, pressed)
                    && let Some(view) = hub.overview.as_mut()
                {
                    view.type_text(&text);
                }
                ViewAction::None
            }
        }
        InputEvent::Focus(false) => {
            hub.super_down = false;
            hub.shift_down = false;
            hub.ctrl_down = false;
            hub.alt_down = false;
            ViewAction::None
        }
        _ => ViewAction::None,
    };
    apply_view_action(hub, surfaces, action, output, now);
}

fn toggle_start(hub: &mut InputHub, panel: u32) {
    let open = matches!(
        hub.active_panel,
        Some(protocol::PANEL_START | protocol::PANEL_START_SEARCH)
    );
    if open {
        close_panel(hub);
    } else {
        hub.active_panel = Some(panel);
        hub.panel_requests.push_back(panel);
    }
}

/// Closes whichever shell panel is open and returns the keyboard to the
/// focused window.
fn close_panel(hub: &mut InputHub) {
    if hub.active_panel.take().is_some() {
        hub.panel_requests.push_back(protocol::PANEL_CLOSE);
    }
    set_keyboard_grab(hub, None);
}

/// Moves the keyboard to a shell surface (`Some`) or back to the focused
/// window (`None`), sending leave and enter events on both sides.
fn set_keyboard_grab(hub: &mut InputHub, grab: Option<(u64, u32)>) {
    if grab == hub.keyboard_grab {
        return;
    }
    let previous = hub.keyboard_grab.or(hub.keyboard_focus);
    if let Some((client, surface)) = previous {
        queue_input(hub, client, RoutedInput::KeyboardLeave { surface });
    }
    hub.keyboard_grab = grab;
    if let Some((client, surface)) = grab.or(hub.keyboard_focus) {
        queue_input(hub, client, RoutedInput::KeyboardEnter { surface });
    }
    input_method::sync_focus(hub);
}

fn update_pointer_focus(hub: &mut InputHub, hit: Option<(u64, u32, f64, f64)>) {
    let focus = hit.map(|(client, surface, _, _)| (client, surface));
    if focus != hub.pointer_focus {
        if let Some((client, surface)) = hub.pointer_focus {
            queue_input(hub, client, RoutedInput::PointerLeave { surface });
        }
        if let Some((client, surface, x, y)) = hit {
            queue_input(hub, client, RoutedInput::PointerEnter { surface, x, y });
        }
        hub.pointer_focus = focus;
    }
}
fn set_keyboard_focus(hub: &mut InputHub, focus: Option<(u64, u32)>) {
    // A window with a modal dialog open hands the keyboard to the dialog.
    let focus = focus.map(|id| hub.wm.modal_target(id));
    if focus == hub.keyboard_focus {
        return;
    }
    if hub.keyboard_grab.is_some() {
        // The shell holds the keyboard; the window gets it back on release.
        hub.keyboard_focus = focus;
        input_method::sync_focus(hub);
        return;
    }
    if let Some((client, surface)) = hub.keyboard_focus {
        if hub.per_window_layout && hub.num_layouts > 1 {
            let group = hub.current_group;
            hub.window_layouts.insert((client, surface), group);
        }
        queue_input(hub, client, RoutedInput::KeyboardLeave { surface });
    }
    if let Some((client, surface)) = focus {
        queue_input(hub, client, RoutedInput::KeyboardEnter { surface });
        if hub.per_window_layout && hub.num_layouts > 1 {
            let target = hub
                .window_layouts
                .get(&(client, surface))
                .copied()
                .unwrap_or(0)
                % hub.num_layouts;
            if target != hub.current_group {
                hub.current_group = target;
                hub.pending_group_change = Some(target);
                let depressed = hub.depressed_modifiers;
                let latched = hub.latched_modifiers;
                let locked = hub.locked_modifiers;
                queue_input(
                    hub,
                    client,
                    RoutedInput::Modifiers {
                        depressed,
                        latched,
                        locked,
                        group: target,
                    },
                );
            }
        }
    }
    hub.keyboard_focus = focus;
    input_method::sync_focus(hub);
}
fn hub_pointer_x(hub: &InputHub) -> f64 {
    hub.pointer_x
}
fn hub_pointer_y(hub: &InputHub) -> f64 {
    hub.pointer_y
}

fn queue_input(hub: &mut InputHub, client: u64, event: RoutedInput) {
    hub.queues.entry(client).or_default().push_back(event);
}

impl Drop for InnerServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.stop_waker.wake();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = std::fs::remove_file(&self.path);
    }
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
    },
    Pool {
        file: File,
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
    },
    Subcompositor,
    Subsurface {
        surface: u32,
        parent: u32,
        x: i32,
        y: i32,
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
        used: bool,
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
        chosen_action: u32,
        dropped: bool,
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
    /// `crystal_capture_v1`, bound only by the verified `crystal-capture`.
    CrystalCapture,
    LinuxDmabuf {
        version: u32,
    },
    DmabufParams {
        planes: Vec<DmabufPlane>,
        used: bool,
    },
    DmabufFeedback {
        /// The surface the feedback is for (`get_surface_feedback`).
        surface: Option<u32>,
        /// The scan-out tranche was sent last.
        scanout: bool,
    },
    DmabufBuffer(Arc<ClientBuffer>),
    Presentation,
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
        /// The attached xdg_toplevel and its offset from the pointer.
        attached: Option<(u32, i32, i32)>,
    },
    Touch {
        _version: u32,
    },
    FractionalScaleManager,
    FractionalScale {
        surface: u32,
    },
    ColorManager,
    ColorOutput,
    ColorSurface {
        surface: u32,
    },
    ColorFeedback {
        surface: u32,
    },
    ColorParams(Box<color_management::Params>),
    ImageDescription {
        description: Option<color_management::Description>,
    },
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
        used: bool,
    },
    PrimarySelectionDevice,
    PrimarySelectionOffer {
        source_client: u64,
        source: u32,
        mime_types: Vec<String>,
    },
    TextInputManager,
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
    LockedPointer {
        surface: u32,
        lifetime: u32,
        active: bool,
    },
    ConfinedPointer {
        surface: u32,
        lifetime: u32,
        active: bool,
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
    SessionManager,
    Session {
        session_id: String,
    },
    ToplevelSession {
        session_id: String,
        name: String,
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
        Object::CrystalCapture => "crystal_capture_v1",
        Object::LinuxDmabuf { .. } => "zwp_linux_dmabuf_v1",
        Object::DmabufParams { .. } => "zwp_linux_buffer_params_v1",
        Object::DmabufFeedback { .. } => "zwp_linux_dmabuf_feedback_v1",
        Object::Presentation => "wp_presentation",
        Object::PresentationFeedback => "wp_presentation_feedback",
        Object::WmDialog => "xdg_wm_dialog_v1",
        Object::Dialog { .. } => "xdg_dialog_v1",
        Object::ToplevelIconManager => "xdg_toplevel_icon_manager_v1",
        Object::ToplevelIcon { .. } => "xdg_toplevel_icon_v1",
        Object::ToplevelDragManager => "xdg_toplevel_drag_manager_v1",
        Object::ToplevelDrag { .. } => "xdg_toplevel_drag_v1",
        Object::FractionalScaleManager => "wp_fractional_scale_manager_v1",
        Object::FractionalScale { .. } => "wp_fractional_scale_v1",
        Object::ColorManager => "wp_color_manager_v1",
        Object::ColorOutput => "wp_color_management_output_v1",
        Object::ColorSurface { .. } => "wp_color_management_surface_v1",
        Object::ColorFeedback { .. } => "wp_color_management_surface_feedback_v1",
        Object::ColorParams(_) => "wp_image_description_creator_params_v1",
        Object::ImageDescription { .. } => "wp_image_description_v1",
        Object::SinglePixelBufferManager => "wp_single_pixel_buffer_manager_v1",
        Object::CursorShapeManager { .. } => "wp_cursor_shape_manager_v1",
        Object::CursorShapeDevice { .. } => "wp_cursor_shape_device_v1",
        Object::XdgActivation => "xdg_activation_v1",
        Object::XdgActivationToken { .. } => "xdg_activation_token_v1",
        Object::PrimarySelectionManager => "zwp_primary_selection_device_manager_v1",
        Object::PrimarySelectionSource { .. } => "zwp_primary_selection_source_v1",
        Object::PrimarySelectionDevice => "zwp_primary_selection_device_v1",
        Object::PrimarySelectionOffer { .. } => "zwp_primary_selection_offer_v1",
        Object::TextInputManager => "zwp_text_input_manager_v3",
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
        Object::SessionManager => "xx_session_manager_v1",
        Object::Session { .. } => "xx_session_v1",
        Object::ToplevelSession { .. } => "xx_toplevel_session_v1",
        Object::SyncobjSurface { .. } => "wp_linux_drm_syncobj_surface_v1",
        Object::SyncobjTimeline(_) => "wp_linux_drm_syncobj_timeline_v1",
        Object::A11yProvider => "crystal_a11y_provider_v1",
        Object::A11yConsumer => "crystal_a11y_consumer_v1",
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
}

/// Wakes sleeping client threads and the compositor when shared state
/// changes. Client threads block on their socket plus their own waker, so an
/// idle session performs no periodic wakeups.
#[derive(Default)]
struct Bell {
    clients: Mutex<HashMap<u64, Arc<Waker>>>,
    compositor: Option<Waker>,
    /// A client waits on `wl_surface.frame` callbacks, which only a
    /// presented frame (or a frame interval passing) releases.
    frame_wanted: AtomicBool,
    /// The surfaces whose commits asked for those callbacks (bounded).
    frame_surfaces: Mutex<HashSet<(u64, u32)>>,
    /// Clients waiting on a presented frame or a released dma-buf. Only
    /// they are woken by [`Self::ring_frame_waiters`], so a frame does not
    /// wake every idle client thread.
    frame_waiters: Mutex<HashSet<u64>>,
}

impl Bell {
    fn with_compositor() -> io::Result<Self> {
        Ok(Self {
            clients: Mutex::default(),
            compositor: Some(Waker::new()?),
            frame_wanted: AtomicBool::new(false),
            frame_surfaces: Mutex::default(),
            frame_waiters: Mutex::default(),
        })
    }

    fn register(&self, client: u64) -> io::Result<Arc<Waker>> {
        let waker = Arc::new(Waker::new()?);
        self.clients
            .lock()
            .unwrap()
            .insert(client, Arc::clone(&waker));
        Ok(waker)
    }

    fn unregister(&self, client: u64) {
        self.clients.lock().unwrap().remove(&client);
        self.frame_waiters.lock().unwrap().remove(&client);
        self.ring_compositor();
    }

    /// Wakes one client thread.
    fn ring(&self, client: u64) {
        if let Some(waker) = self.clients.lock().unwrap().get(&client) {
            waker.wake();
        }
    }

    /// `client` sleeps until the next presented frame or buffer release.
    fn wait_for_frame(&self, client: u64) {
        self.frame_waiters.lock().unwrap().insert(client);
    }

    /// Wakes the clients registered with [`Self::wait_for_frame`]; each
    /// registers again while it still waits.
    fn ring_frame_waiters(&self) {
        let waiters = std::mem::take(&mut *self.frame_waiters.lock().unwrap());
        if waiters.is_empty() {
            return;
        }
        let clients = self.clients.lock().unwrap();
        for client in waiters {
            if let Some(waker) = clients.get(&client) {
                waker.wake();
            }
        }
    }

    fn ring_clients(&self) {
        for waker in self.clients.lock().unwrap().values() {
            waker.wake();
        }
    }

    /// Announces that `client` changed shared state.
    fn ring_others(&self, client: u64) {
        for (id, waker) in self.clients.lock().unwrap().iter() {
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
    surfaces: Arc<Mutex<Vec<SurfaceSnapshot>>>,
    presentation: Arc<AtomicU64>,
    presented_at: Arc<AtomicU64>,
    keymap: Arc<Mutex<Option<Keymap>>>,
    output_size: Arc<AtomicU64>,
    physical_output_size: Arc<AtomicU64>,
    output_scale_120: Arc<AtomicU32>,
    input: Arc<Mutex<InputHub>>,
    clipboard: Arc<Mutex<ClipboardHub>>,
    theme: Arc<Mutex<ThemeHub>>,
    gpu: GpuShared,
    a11y: SharedHub,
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
    /// Open DRM render/primary node supporting `DRM_CAP_SYNCOBJ_TIMELINE`, when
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
    file: File,
    offset: usize,
    width: u32,
    height: u32,
    stride: usize,
    size: usize,
    argb: bool,
}

type SyncobjRelease = (Arc<crystal_sys::drm::SyncobjTimeline>, u64);

struct ClientContext<'a> {
    client_id: u64,
    shared: &'a Arc<Mutex<Vec<SurfaceSnapshot>>>,
    serial: u32,
    last_pointer_button_serial: Option<u32>,
    last_output_size: u64,
    last_physical_output_size: u64,
    last_output_scale_120: u32,
    pending_callbacks: Vec<(u32, u64)>,
    presentation: &'a AtomicU64,
    presented_at: &'a AtomicU64,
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
    output_size: &'a AtomicU64,
    physical_output_size: &'a AtomicU64,
    output_scale_120: &'a AtomicU32,
    input: &'a Mutex<InputHub>,
    clipboard: &'a Arc<Mutex<ClipboardHub>>,
    bell: &'a Arc<Bell>,
    theme: &'a Mutex<ThemeHub>,
    next_server_id: u32,
    trusted_shell: bool,
    /// The peer runs the root-owned `crystal-capture` next to the
    /// compositor: it may bind `crystal_capture_v1`.
    capture_client: bool,
    /// Positions the trusted shell assigned to its surfaces.
    shell_positions: HashMap<u32, (i32, i32)>,
    gpu: &'a GpuShared,
    /// The dma-buf each surface shows, plus its optional explicit-sync release
    /// timeline point to signal once the compositor is done reading it.
    current_dmabufs: HashMap<u32, (u32, Option<SyncobjRelease>)>,
    /// Replaced dma-bufs, the generation that frees them, and any explicit-sync
    /// release timeline point to signal on retirement.
    pending_releases: Vec<(u32, u64, Option<SyncobjRelease>)>,
    /// Toplevels whose first configure waits for the initial commit:
    /// xdg_surface to (toplevel, serial).
    initial_configures: HashMap<u32, (u32, u32)>,
    /// `xdg_surface.set_window_geometry` per xdg_surface.
    window_geometry: HashMap<u32, Rect>,
    /// Where each surface's shown rectangle starts in its buffer (the
    /// window geometry origin), so input coordinates can be returned to
    /// buffer space.
    surface_offsets: HashMap<u32, (i32, i32)>,
    /// The surface under the pointer, for motion coordinates.
    pointer_surface: Option<u32>,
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

fn serve_client(
    stream: UnixStream,
    client_id: u64,
    trusted_shell: bool,
    shared_state: ClientShared,
) -> io::Result<()> {
    serve_client_with_security(stream, client_id, trusted_shell, shared_state, None)
}

fn serve_client_with_security(
    stream: UnixStream,
    client_id: u64,
    trusted_shell: bool,
    shared_state: ClientShared,
    security_context: Option<SecurityContext>,
) -> io::Result<()> {
    // Unregister on every exit path, then wake peers for the cleanup below.
    struct Departure<'a>(&'a Bell, u64);
    impl Drop for Departure<'_> {
        fn drop(&mut self) {
            self.0.unregister(self.1);
            self.0.ring_others(self.1);
        }
    }
    let shared_for_ctx = shared_state.clone();
    let ClientShared {
        bell,
        surfaces: shared,
        presentation,
        presented_at,
        keymap,
        output_size,
        physical_output_size,
        output_scale_120,
        input,
        clipboard,
        theme,
        gpu,
        a11y: a11y_hub,
    } = shared_state;
    let client_pid = crystal_sys::net::peer_pid(&stream).unwrap_or(0);
    if client_pid > 0 {
        input
            .lock()
            .unwrap()
            .client_pids
            .insert(client_id, client_pid);
    }
    // I4: whether the peer runs a root-owned executable next to the
    // compositor's own, decided here from the peer's process (a pidfd where
    // the kernel has SO_PEERPIDFD) and /proc, never from its app_id. See the
    // spec for the limits.
    let mut a11y_conn = A11yConn::new(Arc::clone(&a11y_hub));
    let capture_client;
    {
        let (crystal_dir, insecure) = a11y_hub.lock().unwrap().install_trust();
        let executable = (!trusted_shell && crystal_dir.is_some())
            .then(|| crystal_sys::net::peer_executable(&stream))
            .flatten();
        let sibling =
            a11y::is_crystal_executable(crystal_dir.as_deref(), insecure, executable.as_deref());
        capture_client = sibling
            && executable
                .as_deref()
                .and_then(|path| Path::new(path).file_name())
                .is_some_and(|name| name == capture_wire::EXECUTABLE);
        let crystal_app = trusted_shell || sibling;
        let agent_sensitive = sibling && a11y::agent_sensitive(executable.as_deref());
        let mut hub = a11y_hub.lock().unwrap();
        hub.register_client(client_id, trusted_shell, crystal_app, agent_sensitive);
        a11y_conn.kind = hub.consumer_kind(client_id);
    }
    stream.set_nonblocking(true)?;
    let mut connection = Connection::from_stream(stream)?;
    connection.mark_inner(client_id);
    let mut objects = HashMap::from([(1, Object::Display)]);
    let mut context = ClientContext {
        client_id,
        shared: &shared,
        serial: 1,
        last_pointer_button_serial: None,
        last_output_size: output_size.load(Ordering::Acquire),
        last_physical_output_size: physical_output_size.load(Ordering::Acquire),
        last_output_scale_120: output_scale_120.load(Ordering::Acquire),
        pending_callbacks: Vec::new(),
        presentation: &presentation,
        presented_at: &presented_at,
        feedback_requests: HashMap::new(),
        feedback_queue: Vec::new(),
        toplevel_icons: HashMap::new(),
        surface_colors: HashMap::new(),
        pending_surface_colors: HashMap::new(),
        alpha_modifiers: HashMap::new(),
        surface_alpha: HashMap::new(),
        pending_alpha: HashMap::new(),
        hints: Default::default(),
        last_refresh: 0,
        last_color_generation: 0,
        output_size: &output_size,
        physical_output_size: &physical_output_size,
        output_scale_120: &output_scale_120,
        input: &input,
        clipboard: &clipboard,
        bell: &bell,
        theme: &theme,
        next_server_id: 0xff00_0000,
        trusted_shell,
        capture_client,
        shell_positions: HashMap::new(),
        gpu: &gpu,
        current_dmabufs: HashMap::new(),
        pending_releases: Vec::new(),
        initial_configures: HashMap::new(),
        window_geometry: HashMap::new(),
        surface_offsets: HashMap::new(),
        pointer_surface: None,
        pending_input_regions: HashMap::new(),
        input_regions: HashMap::new(),
        server_decorated: HashSet::new(),
        a11y: a11y_conn,
        security_context,
        shared_state: Some(shared_for_ctx),
        wake_peers: false,
    };
    context.last_color_generation = context.gpu.color.lock().unwrap().0;
    context.last_refresh = context.gpu.refresh.load(Ordering::Acquire);
    let waker = bell.register(client_id)?;
    let _departure = Departure(&bell, client_id);
    let result = loop {
        waker.drain();
        // A secret this client copied is withdrawn when its time is up.
        if context
            .clipboard
            .lock()
            .unwrap()
            .expire_secret(client_id, Instant::now())
        {
            bell.ring_others(client_id);
        }
        // A consumer that was switched off is disconnected at once.
        if context.a11y.kind.is_some() && a11y_hub.lock().unwrap().consumer_closed(client_id) {
            break Ok(());
        }
        for (&id, object) in &objects {
            connection.register_interface(id, object_interface(object));
        }
        // Errors break out of the loop so the disconnect cleanup below runs.
        if let Err(error) = send_pending_state(
            &mut connection,
            &mut objects,
            &mut context,
            &keymap,
            &presentation,
        ) {
            break Err(error);
        }
        let mut dispatched = false;
        let failure = loop {
            let message = match connection.receive() {
                Ok(message) => message,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break None,
                Err(error) => break Some(error),
            };
            dispatched = true;
            if objects.len() >= MAX_OBJECTS {
                break Some(protocol_error("client object limit exceeded"));
            }
            if !content_only_request(&objects, &message) {
                context.wake_peers = true;
            }
            if let Err(error) = dispatch(&mut connection, &mut objects, message, &mut context) {
                break Some(error);
            }
            // Flush state each request produced before the next request runs,
            // so a following wl_display.sync observes it (initial-state
            // roundtrips depend on this ordering).
            if let Err(error) = send_pending_state(
                &mut connection,
                &mut objects,
                &mut context,
                &keymap,
                &presentation,
            ) {
                break Some(error);
            }
        };
        if dispatched {
            // Requests may have queued events for peers, the shell, or the
            // compositor; this thread re-runs its own send step next. A
            // batch that only drew new content concerns the compositor
            // alone, so an animating app does not wake every other client.
            if std::mem::take(&mut context.wake_peers) || a11y_hub.lock().unwrap().has_consumers() {
                bell.ring_others(client_id);
            } else {
                bell.ring_compositor();
            }
        }
        if let Some(error) = failure {
            break Err(error);
        }
        if waits_for_frame(&context) {
            bell.wait_for_frame(client_id);
            // A frame presented before the registration rang nobody.
            if frame_ready(&context) {
                continue;
            }
        }
        let mut fds = [
            PollFd::readable(connection.as_fd()),
            PollFd::readable(waker.as_fd()),
        ];
        // Deadlines are real and exist only while needed: a consumer's
        // pending requests, the shell's reading-indicator latch, an app's
        // held (rate-limited) change, and a copied secret's expiry.
        // Otherwise the thread sleeps until an event.
        let secret_deadline = context.clipboard.lock().unwrap().secret_deadline(client_id);
        let timeout = if context.a11y.kind.is_some()
            || client_id == SHELL_CLIENT
            || context.a11y.changes_held
        {
            let hub = a11y_hub.lock().unwrap();
            [
                context.a11y.kind.and_then(|_| hub.next_deadline(client_id)),
                (client_id == SHELL_CLIENT)
                    .then(|| hub.reading_deadline())
                    .flatten(),
                context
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
        }
        .into_iter()
        .chain(secret_deadline)
        .min()
        .map(|at| at.saturating_duration_since(Instant::now()));
        if let Err(error) = crystal_sys::poll::wait(&mut fds, timeout) {
            break Err(error);
        }
    };
    bell.unregister(client_id);
    {
        let wake = {
            let mut hub = a11y_hub.lock().unwrap();
            hub.client_gone(client_id);
            hub.take_wake()
        };
        for client in wake {
            bell.ring(client);
        }
    }
    {
        let output = unpack_size(output_size.load(Ordering::Acquire));
        let now = Instant::now();
        let mut surfaces = shared.lock().unwrap();
        let mut hub = input.lock().unwrap();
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
        if hub.client_cursor_shape.is_some_and(|(c, _)| c == client_id) {
            hub.client_cursor_shape = None;
        }
        sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
        hub.client_pids.remove(&client_id);
        if client_id == SHELL_CLIENT {
            hub.shell_ready = false;
        }
        if let Some(method) = input_method::client_gone(&mut hub, client_id) {
            bell.ring(method);
        }
    }
    let mut clipboard = clipboard.lock().unwrap();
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
        clipboard
            .queues
            .entry(source.client)
            .or_default()
            .push_back(ClipboardEvent::Cancelled {
                source: source.source,
            });
    }
    result
}

/// The client holds frame callbacks, presentation feedback, or dma-bufs the
/// compositor still reads, all released by a presented frame.
fn waits_for_frame(context: &ClientContext<'_>) -> bool {
    !context.pending_callbacks.is_empty()
        || !context.feedback_queue.is_empty()
        || !context.pending_releases.is_empty()
}

/// Something [`waits_for_frame`] covers can be released now.
fn frame_ready(context: &ClientContext<'_>) -> bool {
    let presented = context.presentation.load(Ordering::Acquire);
    let released = context.gpu.released.load(Ordering::Acquire);
    context
        .pending_callbacks
        .iter()
        .any(|&(_, target)| target <= presented)
        || context
            .feedback_queue
            .iter()
            .any(|&(_, _, target)| target <= presented)
        || context
            .pending_releases
            .iter()
            .any(|&(_, generation, _)| generation <= released)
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
fn peer_view(context: &ClientContext<'_>, surface_id: u32) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    {
        let surfaces = context.shared.lock().unwrap();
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
    let hub = context.input.lock().unwrap();
    hub.keyboard_focus.hash(&mut hasher);
    hub.active_workspace.hash(&mut hasher);
    hub.active_panel.hash(&mut hasher);
    hub.wm.workspace_occupancy().hash(&mut hasher);
    hasher.finish()
}

fn send_pending_state(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    keymap: &Mutex<Option<Keymap>>,
    presentation: &AtomicU64,
) -> io::Result<()> {
    send_pending_keymap(connection, objects, keymap)?;
    send_pending_output(connection, objects, context)?;
    send_pending_input(connection, objects, context)?;
    send_pending_clipboard(connection, objects, context)?;
    send_shell_state(connection, objects, context)?;
    send_capture_results(connection, objects, context)?;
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
    let presented = presentation.load(Ordering::Acquire);
    let mut callback_index = 0;
    while callback_index < context.pending_callbacks.len() {
        if context.pending_callbacks[callback_index].1 <= presented {
            let (id, _) = context.pending_callbacks.remove(callback_index);
            connection.send(id, 0, Arguments::new().uint(presented as u32))?;
            connection.send(1, 1, Arguments::new().uint(id))?;
            objects.remove(&id);
            connection.unregister_interface(id);
        } else {
            callback_index += 1;
        }
    }
    if context
        .feedback_queue
        .iter()
        .any(|&(_, _, target)| target <= presented)
    {
        let nanos = context.presented_at.load(Ordering::Acquire);
        let outputs: Vec<u32> = objects
            .iter()
            .filter(|(_, object)| matches!(object, Object::Output { .. }))
            .map(|(&id, _)| id)
            .collect();
        let mut index = 0;
        while index < context.feedback_queue.len() {
            let (feedback, _, target) = context.feedback_queue[index];
            if target > presented {
                index += 1;
                continue;
            }
            context.feedback_queue.swap_remove(index);
            for &output in &outputs {
                connection.send(feedback, 0, Arguments::new().object(output))?;
            }
            let seconds = nanos / 1_000_000_000;
            // Sampled in software when the frame was submitted, so no
            // vsync or hardware-clock flags; the refresh is unknown (0).
            connection.send(
                feedback,
                1,
                Arguments::new()
                    .uint((seconds >> 32) as u32)
                    .uint(seconds as u32)
                    .uint((nanos % 1_000_000_000) as u32)
                    .uint(0)
                    .uint((presented >> 32) as u32)
                    .uint(presented as u32)
                    .uint(0),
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

fn dispatch(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    match objects.get(&message.sender_id) {
        Some(Object::A11yProvider) => {
            return dispatch_a11y_provider(connection, objects, message, context);
        }
        Some(Object::A11yConsumer) => {
            return dispatch_a11y_consumer(connection, &message, context);
        }
        _ => {}
    }
    let mut prepared_popup = if message.opcode == 2
        && matches!(
            objects.get(&message.sender_id),
            Some(Object::XdgSurface { .. })
        ) {
        let mut reader = Reader::new(&message.body);
        let id = reader.uint()?;
        let parent = reader.uint()?;
        let positioner_id = reader.uint()?;
        ensure_new_id(objects, id)?;
        let positioner = match objects.get(&positioner_id) {
            Some(Object::XdgPositioner(positioner))
                if positioner.size.is_some() && positioner.anchor_rect.is_some() =>
            {
                positioner.clone()
            }
            Some(Object::XdgPositioner(_)) => {
                return Err(protocol_error("incomplete xdg_positioner"));
            }
            _ => return Err(protocol_error("popup positioner is invalid")),
        };
        if parent != 0 && !matches!(objects.get(&parent), Some(Object::XdgSurface { .. })) {
            return Err(protocol_error("popup parent is not an xdg_surface"));
        }
        let bounds = popup_bounds(objects, context, (parent != 0).then_some(parent));
        let geometry = popup_geometry(&positioner, bounds);
        Some((id, parent, positioner, geometry))
    } else {
        None
    };
    let mut prepared_reposition = if message.opcode == 2
        && matches!(
            objects.get(&message.sender_id),
            Some(Object::XdgPopup { .. })
        ) {
        let mut reader = Reader::new(&message.body);
        let positioner_id = reader.uint()?;
        let token = reader.uint()?;
        let positioner = match objects.get(&positioner_id) {
            Some(Object::XdgPositioner(value))
                if value.size.is_some() && value.anchor_rect.is_some() =>
            {
                value.clone()
            }
            _ => return Err(protocol_error("popup repositioner is invalid")),
        };
        let parent = match objects.get(&message.sender_id) {
            Some(Object::XdgPopup { parent, .. }) => *parent,
            _ => None,
        };
        let geometry = popup_geometry(&positioner, popup_bounds(objects, context, parent));
        Some((positioner, token, geometry))
    } else {
        None
    };
    let sender_id = message.sender_id;
    let object = objects
        .get_mut(&sender_id)
        .ok_or_else(|| protocol_error("request for unknown object"))?;
    match object {
        Object::Display => match message.opcode {
            0 => {
                let id = read_new_id(&message.body, objects)?;
                objects.insert(id, Object::Callback);
                connection.register_interface(id, "wl_callback");
                connection.send(id, 0, Arguments::new().uint(1))?;
                connection.send(1, 1, Arguments::new().uint(id))?;
                objects.remove(&id);
                connection.unregister_interface(id);
            }
            1 => {
                let id = read_new_id(&message.body, objects)?;
                objects.insert(id, Object::Registry);
                connection.register_interface(id, "wl_registry");
                let (dmabuf, syncobj) = {
                    let guard = context.gpu.dmabuf.lock().unwrap();
                    (
                        guard.is_some(),
                        guard.as_ref().is_some_and(|s| s.syncobj.is_some()),
                    )
                };
                let sandboxed = context.security_context.is_some();
                announce_globals(
                    connection,
                    id,
                    GlobalOffer {
                        trusted_shell: context.trusted_shell && !sandboxed,
                        a11y_consumer: context.a11y.kind.is_some() && !sandboxed,
                        capture: context.capture_client && !sandboxed,
                        ime: input_method::is_ime_client(context.client_id) && !sandboxed,
                        dmabuf,
                        syncobj,
                        sandboxed,
                    },
                )?;
            }
            _ => return Err(protocol_error("invalid wl_display opcode")),
        },
        Object::Registry => {
            if message.opcode != 0 {
                return Err(protocol_error("invalid wl_registry opcode"));
            }
            let mut reader = Reader::new(&message.body);
            let name = reader.uint()?;
            let interface = reader.string()?.to_owned();
            let version = reader.uint()?;
            let id = reader.uint()?;
            ensure_new_id(objects, id)?;
            let bound = match (name, interface.as_str()) {
                (GLOBAL_COMPOSITOR, "wl_compositor") if (1..=6).contains(&version) => {
                    Object::Compositor { version }
                }
                (GLOBAL_SHM, "wl_shm") if (1..=2).contains(&version) => {
                    connection.register_fd_event(id, 0, 1);
                    Object::Shm { version }
                }
                (GLOBAL_XDG_WM_BASE, "xdg_wm_base") if (1..=6).contains(&version) => {
                    Object::XdgWmBase { version }
                }
                (GLOBAL_SEAT, "wl_seat") if (1..=9).contains(&version) => Object::Seat { version },
                (GLOBAL_OUTPUT, "wl_output") if (1..=4).contains(&version) => {
                    Object::Output { version }
                }
                (GLOBAL_SUBCOMPOSITOR, "wl_subcompositor") if version == 1 => Object::Subcompositor,
                (GLOBAL_DECORATION_MANAGER, "zxdg_decoration_manager_v1") if version == 1 => {
                    Object::DecorationManager
                }
                (GLOBAL_VIEWPORTER, "wp_viewporter") if version == 1 => Object::Viewporter,
                (GLOBAL_PRESENTATION, "wp_presentation") if version == 1 => Object::Presentation,
                (GLOBAL_WM_DIALOG, "xdg_wm_dialog_v1") if version == 1 => Object::WmDialog,
                (GLOBAL_CONTENT_TYPE, "wp_content_type_manager_v1") if version == 1 => {
                    Object::ContentTypeManager
                }
                (GLOBAL_TEARING_CONTROL, "wp_tearing_control_manager_v1") if version == 1 => {
                    Object::TearingControlManager
                }
                (GLOBAL_ALPHA_MODIFIER, "wp_alpha_modifier_v1") if version == 1 => {
                    Object::AlphaModifier
                }
                (GLOBAL_TOPLEVEL_TAG, "xdg_toplevel_tag_manager_v1") if version == 1 => {
                    Object::ToplevelTagManager
                }
                (GLOBAL_SYSTEM_BELL, "xdg_system_bell_v1") if version == 1 => Object::SystemBell,
                (GLOBAL_SESSION_MANAGER, "xx_session_manager_v1") if version == 1 => {
                    Object::SessionManager
                }
                (GLOBAL_TOPLEVEL_ICON, "xdg_toplevel_icon_manager_v1") if version == 1 => {
                    Object::ToplevelIconManager
                }
                (GLOBAL_TOPLEVEL_DRAG, "xdg_toplevel_drag_manager_v1") if version == 1 => {
                    Object::ToplevelDragManager
                }
                (GLOBAL_FRACTIONAL_SCALE, "wp_fractional_scale_manager_v1") if version == 1 => {
                    Object::FractionalScaleManager
                }
                (GLOBAL_COLOR_MANAGER, "wp_color_manager_v1")
                    if version == color_management::MANAGER_VERSION =>
                {
                    Object::ColorManager
                }
                (GLOBAL_SINGLE_PIXEL_BUFFER, "wp_single_pixel_buffer_manager_v1")
                    if version == 1 =>
                {
                    Object::SinglePixelBufferManager
                }
                (GLOBAL_CURSOR_SHAPE, "wp_cursor_shape_manager_v1")
                    if (1..=2).contains(&version) =>
                {
                    Object::CursorShapeManager { version }
                }
                (GLOBAL_XDG_ACTIVATION, "xdg_activation_v1") if version == 1 => {
                    Object::XdgActivation
                }
                (GLOBAL_PRIMARY_SELECTION, "zwp_primary_selection_device_manager_v1")
                    if version == 1 =>
                {
                    Object::PrimarySelectionManager
                }
                (GLOBAL_TEXT_INPUT, "zwp_text_input_manager_v3")
                    if version == input_method::TEXT_INPUT_VERSION =>
                {
                    Object::TextInputManager
                }
                (GLOBAL_INPUT_METHOD, "zwp_input_method_manager_v2")
                    if input_method::is_ime_client(context.client_id)
                        && context.security_context.is_none()
                        && version == input_method::INPUT_METHOD_VERSION =>
                {
                    Object::InputMethodManager
                }
                (GLOBAL_VIRTUAL_KEYBOARD, "zwp_virtual_keyboard_manager_v1")
                    if input_method::is_ime_client(context.client_id)
                        && context.security_context.is_none()
                        && version == input_method::VIRTUAL_KEYBOARD_VERSION =>
                {
                    Object::VirtualKeyboardManager
                }
                (GLOBAL_IDLE_INHIBIT, "zwp_idle_inhibit_manager_v1") if version == 1 => {
                    Object::IdleInhibitManager
                }
                (GLOBAL_RELATIVE_POINTER, "zwp_relative_pointer_manager_v1") if version == 1 => {
                    Object::RelativePointerManager
                }
                (GLOBAL_POINTER_CONSTRAINTS, "zwp_pointer_constraints_v1") if version == 1 => {
                    Object::PointerConstraints
                }
                (
                    GLOBAL_KEYBOARD_SHORTCUTS_INHIBIT,
                    "zwp_keyboard_shortcuts_inhibit_manager_v1",
                ) if version == 1 => Object::KeyboardShortcutsInhibitManager,
                (GLOBAL_LINUX_DRM_SYNCOBJ, "wp_linux_drm_syncobj_manager_v1")
                    if version == 1
                        && context
                            .gpu
                            .dmabuf
                            .lock()
                            .unwrap()
                            .as_ref()
                            .is_some_and(|s| s.syncobj.is_some()) =>
                {
                    connection.register_fd_event(id, 2, 1);
                    Object::LinuxDrmSyncobjManager
                }
                (GLOBAL_DATA_DEVICE_MANAGER, "wl_data_device_manager")
                    if (1..=3).contains(&version) =>
                {
                    Object::DataDeviceManager { version }
                }
                (GLOBAL_CRYSTAL_SHELL, "crystal_shell_v1")
                    if context.trusted_shell
                        && context.security_context.is_none()
                        && version == protocol::CRYSTAL_SHELL_VERSION =>
                {
                    Object::CrystalShell {
                        last_state: None,
                        clipboard_generation: 0,
                        wallpaper_luma_generation: 0,
                    }
                }
                (GLOBAL_SECURITY_CONTEXT, "wp_security_context_manager_v1")
                    if context.security_context.is_none() && version == 1 =>
                {
                    connection.register_fd_event(id, 1, 2);
                    Object::SecurityContextManager
                }
                (GLOBAL_CRYSTAL_THEME, "crystal_theme_v1")
                    if (1..=protocol::CRYSTAL_THEME_VERSION).contains(&version) =>
                {
                    Object::CrystalTheme {
                        version,
                        last_state: None,
                        last_surfaces: HashMap::new(),
                        last_layout: None,
                    }
                }
                (GLOBAL_CRYSTAL_GLASS, "crystal_glass_v1")
                    if version == protocol::CRYSTAL_GLASS_VERSION =>
                {
                    Object::CrystalGlass
                }
                (GLOBAL_CRYSTAL_CAPTURE, "crystal_capture_v1")
                    if context.capture_client
                        && context.security_context.is_none()
                        && version == capture_wire::VERSION =>
                {
                    connection.register_fd_event(id, capture_wire::REQ_CAPTURE, 1);
                    Object::CrystalCapture
                }
                (GLOBAL_A11Y_PROVIDER, "crystal_a11y_provider_v1")
                    if version == a11y::wire::PROVIDER_VERSION
                        && !objects
                            .values()
                            .any(|object| matches!(object, Object::A11yProvider)) =>
                {
                    connection.register_fd_event(id, a11y::wire::PROVIDER_REQ_SNAPSHOT, 1);
                    with_a11y(context, super::a11y::A11yHub::provider_bound);
                    Object::A11yProvider
                }
                (GLOBAL_A11Y_CONSUMER, "crystal_a11y_consumer_v1")
                    if context.a11y.kind.is_some()
                        && version == a11y::wire::CONSUMER_VERSION
                        && !objects
                            .values()
                            .any(|object| matches!(object, Object::A11yConsumer)) =>
                {
                    Object::A11yConsumer
                }
                (GLOBAL_LINUX_DMABUF, "zwp_linux_dmabuf_v1")
                    if (3..=LINUX_DMABUF_VERSION).contains(&version)
                        && context.gpu.dmabuf.lock().unwrap().is_some() =>
                {
                    Object::LinuxDmabuf { version }
                }
                _ => return Err(protocol_error("invalid registry bind")),
            };
            objects.insert(id, bound);
            if let Some(object) = objects.get(&id) {
                connection.register_interface(id, object_interface(object));
            }
            match objects.get(&id) {
                // The two formats every compositor must support; clients
                // such as Mesa's software GL check for them.
                Some(Object::Shm { .. }) => {
                    connection.send(id, 0, Arguments::new().uint(0))?;
                    connection.send(id, 0, Arguments::new().uint(1))?;
                }
                Some(Object::Seat { .. }) => {
                    connection.send(id, 0, Arguments::new().uint(3))?;
                    // `name` arrived in version 2.
                    if version >= 2 {
                        connection.send(id, 1, Arguments::new().string("seat0"))?;
                    }
                }
                Some(Object::Output { version }) => send_output(
                    connection,
                    id,
                    context.physical_output_size.load(Ordering::Acquire),
                    context.output_scale_120.load(Ordering::Acquire),
                    context.gpu.refresh.load(Ordering::Acquire),
                    *version,
                )?,
                Some(Object::ColorManager) => {
                    color_management::send_capabilities(connection, id, context)?;
                }
                Some(Object::Presentation) => {
                    connection.send(
                        id,
                        0,
                        Arguments::new().uint(crystal_sys::time::MONOTONIC_CLOCK_ID),
                    )?;
                }
                // Title bars show icons at 16px and the taskbar at 24px;
                // 48px serves both, and scale 2.
                Some(Object::ToplevelIconManager) => {
                    connection.send(id, 0, Arguments::new().int(TOPLEVEL_ICON_PIXELS as i32))?;
                    connection.send(id, 1, Arguments::new())?;
                }
                Some(Object::LinuxDmabuf { version: 3 }) => {
                    let support = context.gpu.dmabuf.lock().unwrap().clone();
                    for (format, modifier) in support.iter().flat_map(|s| s.formats.iter()) {
                        connection.send(
                            id,
                            1,
                            Arguments::new()
                                .uint(*format)
                                .uint((modifier >> 32) as u32)
                                .uint(*modifier as u32),
                        )?;
                    }
                }
                _ => {}
            }
        }
        // Handled before the object was looked up mutably.
        Object::A11yProvider | Object::A11yConsumer => {
            return Err(protocol_error("unexpected a11y dispatch"));
        }
        Object::Compositor { version } => match message.opcode {
            0 => {
                let comp_version = *version;
                let id = read_new_id(&message.body, objects)?;
                objects.insert(
                    id,
                    Object::Surface {
                        attached: None,
                        role: None,
                        frame_callbacks: Vec::new(),
                        glass_regions: Vec::new(),
                        glass_dirty: false,
                        buffer_scale: 1,
                        pending_buffer_scale: 1,
                        damage: None,
                        surface_damage: None,
                    },
                );
                connection.register_interface(id, "wl_surface");
                if comp_version >= 6 {
                    // preferred_buffer_scale (op 2, int) + preferred_buffer_transform (op 3, uint)
                    let int_scale =
                        integer_output_scale(context.output_scale_120.load(Ordering::Acquire));
                    connection.send(id, 2, Arguments::new().int(int_scale))?;
                    connection.send(id, 3, Arguments::new().uint(0))?;
                }
            }
            1 => {
                let id = read_new_id(&message.body, objects)?;
                objects.insert(
                    id,
                    Object::Region {
                        rectangles: Vec::new(),
                    },
                );
            }
            _ => return Err(protocol_error("invalid wl_compositor opcode")),
        },
        Object::Shm { version } => match (message.opcode, *version) {
            (0, _) => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let size = reader.int()?;
                ensure_new_id(objects, id)?;
                if size <= 0 || size as usize > MAX_BUFFER_BYTES {
                    return Err(protocol_error("invalid SHM pool size"));
                }
                let fd = message
                    .fds
                    .pop()
                    .ok_or_else(|| protocol_error("SHM pool missing fd"))?;
                objects.insert(
                    id,
                    Object::Pool {
                        file: File::from(fd),
                        size: size as usize,
                    },
                );
            }
            (1, version) if version >= 2 => {
                objects.remove(&message.sender_id);
                connection.unregister_interface(message.sender_id);
            }
            _ => return Err(protocol_error("invalid wl_shm opcode")),
        },
        Object::Pool { file, size } => match message.opcode {
            0 => {
                let pool_file = file.try_clone()?;
                let pool_size = *size;
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let offset = reader.int()?;
                let width = reader.int()?;
                let height = reader.int()?;
                let stride = reader.int()?;
                let format = reader.uint()?;
                ensure_new_id(objects, id)?;
                // 64-bit: `width * 4` must not wrap to pass a short stride.
                if offset < 0
                    || width <= 0
                    || height <= 0
                    || i64::from(stride) < i64::from(width) * 4
                    || format > 1
                {
                    return Err(protocol_error("invalid SHM buffer geometry"));
                }
                let bytes = (height as usize)
                    .checked_mul(stride as usize)
                    .and_then(|n| n.checked_add(offset as usize))
                    .ok_or_else(|| protocol_error("SHM bounds overflow"))?;
                if bytes > pool_size || bytes > MAX_BUFFER_BYTES {
                    return Err(protocol_error("SHM buffer outside pool"));
                }
                objects.insert(
                    id,
                    Object::Buffer(Buffer {
                        file: pool_file,
                        offset: offset as usize,
                        width: width as u32,
                        height: height as u32,
                        stride: stride as usize,
                        size: bytes - offset as usize,
                        argb: format == 0,
                    }),
                );
            }
            1 => {
                objects.remove(&message.sender_id);
            }
            2 => {
                // Pools only grow. Buffers read the pool with positioned I/O,
                // so existing buffers stay valid and new ones may use the
                // larger bound.
                let new_size = Reader::new(&message.body).int()?;
                if new_size < 0 || (new_size as usize) < *size {
                    return Err(protocol_error("SHM pool can only grow"));
                }
                if new_size as usize > MAX_BUFFER_BYTES {
                    return Err(protocol_error("invalid SHM pool size"));
                }
                *size = new_size as usize;
            }
            _ => return Err(protocol_error("invalid wl_shm_pool opcode")),
        },
        Object::Surface {
            attached,
            frame_callbacks,
            pending_buffer_scale,
            damage,
            surface_damage,
            ..
        } => match message.opcode {
            0 => {
                let id = message.sender_id;
                objects.remove(&id);
                context.toplevel_icons.remove(&id);
                context.surface_colors.remove(&id);
                context.pending_surface_colors.remove(&id);
                context.surface_alpha.remove(&id);
                context.pending_alpha.remove(&id);
                context.hints.surface_gone(id);
                if let Some(modifier) = context.alpha_modifiers.remove(&id)
                    && let Some(Object::AlphaModifierSurface { surface }) =
                        objects.get_mut(&modifier)
                {
                    *surface = None;
                }
                context.pending_input_regions.remove(&id);
                context.input_regions.remove(&id);
                // Its content updates can no longer be shown.
                let mut discarded = context.feedback_requests.remove(&id).unwrap_or_default();
                context.feedback_queue.retain(|&(feedback, surface, _)| {
                    if surface == id {
                        discarded.push(feedback);
                    }
                    surface != id
                });
                for feedback in discarded {
                    discard_feedback(connection, objects, feedback)?;
                }
                {
                    let output = unpack_size(context.output_size.load(Ordering::Acquire));
                    let now = Instant::now();
                    let mut surfaces = context.shared.lock().unwrap();
                    let mut hub = context.input.lock().unwrap();
                    surfaces.retain(|s| !(s.client_id == context.client_id && s.surface_id == id));
                    let reserved = (hub.reserved_top, hub.reserved_bottom);
                    if hub
                        .wm
                        .remove_window((context.client_id, id), output, reserved, now)
                    {
                        if hub.keyboard_focus == Some((context.client_id, id)) {
                            let next = hub.wm.focused();
                            set_keyboard_focus(&mut hub, next);
                        }
                        sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                    }
                    hub.idle_inhibitors
                        .retain(|&(c, _, s)| !(c == context.client_id && s == id));
                    hub.shortcut_inhibitors.remove(&(context.client_id, id));
                    if hub.pointer_focus == Some((context.client_id, id)) {
                        hub.pointer_focus = None;
                    }
                    if hub.pointer_lock == Some((context.client_id, id)) {
                        hub.pointer_lock = None;
                    }
                    if hub.keyboard_focus == Some((context.client_id, id)) {
                        let next = hub.wm.focused();
                        set_keyboard_focus(&mut hub, next);
                    }
                }
                if context.pointer_surface == Some(id) {
                    context.pointer_surface = None;
                }
                // The id may be reused: nothing more may name it.
                with_a11y(context, |a11y, client| a11y.window_gone(client, id, false));
                context.a11y.changed.remove(&id);
                retire_dmabuf(context, id, None);
                let mut clipboard = context.clipboard.lock().unwrap();
                if clipboard.drag.as_ref().is_some_and(|drag| {
                    drag.origin_client == context.client_id && drag.origin_surface == id
                }) {
                    cancel_drag(&mut clipboard);
                } else if let Some(drag) = clipboard.drag.as_mut()
                    && drag.origin_client == context.client_id
                    && drag.icon_surface == Some(id)
                {
                    drag.icon_surface = None;
                }
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let buffer = reader.uint()?;
                let _x = reader.int()?;
                let _y = reader.int()?;
                *attached = Some((buffer != 0).then_some(buffer));
            }
            2 | 9 => {
                let mut reader = Reader::new(&message.body);
                let (x, y) = (reader.int()?, reader.int()?);
                let (width, height) = (reader.int()?, reader.int()?);
                // Clamp absurd values (clients pass i32::MAX for "everything").
                let x0 = x.clamp(0, MAX_DAMAGE_EXTENT);
                let y0 = y.clamp(0, MAX_DAMAGE_EXTENT);
                let x1 = x.saturating_add(width).clamp(0, MAX_DAMAGE_EXTENT);
                let y1 = y.saturating_add(height).clamp(0, MAX_DAMAGE_EXTENT);
                if x1 > x0 && y1 > y0 {
                    let rect = Rect {
                        x: x0,
                        y: y0,
                        width: (x1 - x0) as u32,
                        height: (y1 - y0) as u32,
                    };
                    let target = if message.opcode == 2 {
                        surface_damage
                    } else {
                        damage
                    };
                    *target = Some(target.map_or(rect, |old| union_damage(old, rect)));
                }
            }
            3 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                if id == 0 {
                    return Err(protocol_error("invalid new object id"));
                }
                frame_callbacks.push(id);
                ensure_new_id(objects, id)?;
                objects.insert(id, Object::Callback);
            }
            4 | 5 => {
                let region = Reader::new(&message.body).uint()?;
                let rectangles = match objects.get(&region) {
                    _ if region == 0 => None,
                    Some(Object::Region { rectangles }) => Some(InputRegion::from(&rectangles[..])),
                    _ => return Err(protocol_error("surface region is not a wl_region")),
                };
                if message.opcode == 5 {
                    context
                        .pending_input_regions
                        .insert(message.sender_id, rectangles);
                }
            }
            8 => {
                let scale = Reader::new(&message.body).int()?;
                if scale < 1 {
                    return Err(protocol_error("invalid buffer scale"));
                }
                *pending_buffer_scale = scale as u32;
            }
            7 | 10 => {}
            6 => {
                let peers_before = peer_view(context, message.sender_id);
                commit_surface(connection, objects, message.sender_id, context)?;
                if peer_view(context, message.sender_id) != peers_before {
                    context.wake_peers = true;
                }
            }
            _ => return Err(protocol_error("invalid wl_surface opcode")),
        },
        Object::Buffer(_) | Object::SinglePixelBuffer { .. } => {
            if message.opcode == 0 {
                objects.remove(&message.sender_id);
            } else {
                return Err(protocol_error("invalid wl_buffer opcode"));
            }
        }
        Object::Callback => return Err(protocol_error("callback accepts no requests")),
        Object::Region { rectangles } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 | 2 => {
                let mut reader = Reader::new(&message.body);
                let x = reader.int()?;
                let y = reader.int()?;
                let width = reader.int()?;
                let height = reader.int()?;
                // Empty rectangles change nothing (Chromium sends them).
                if width <= 0 || height <= 0 {
                    return Ok(());
                }
                let rectangle = (x, y, width as u32, height as u32);
                if message.opcode == 1 {
                    if rectangles.len() >= 256 {
                        return Err(protocol_error("wl_region rectangle limit exceeded"));
                    }
                    rectangles.push(rectangle);
                } else {
                    rectangles.retain(|existing| *existing != rectangle);
                }
            }
            _ => return Err(protocol_error("invalid wl_region opcode")),
        },
        Object::XdgWmBase { version } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let id = read_new_id(&message.body, objects)?;
                objects.insert(id, Object::XdgPositioner(PositionerState::default()));
            }
            2 => {
                let wm_version = *version;
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                ensure_new_id(objects, id)?;
                let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) else {
                    return Err(protocol_error("xdg role target is not a surface"));
                };
                if role.is_some() {
                    return Err(protocol_error("surface already has a role"));
                }
                *role = Some(SurfaceRole::Xdg(id));
                objects.insert(
                    id,
                    Object::XdgSurface {
                        surface,
                        version: wm_version,
                        configure_serial: None,
                        acked: false,
                        toplevel: None,
                        popup: None,
                    },
                );
            }
            3 => {}
            _ => return Err(protocol_error("unsupported xdg_wm_base request")),
        },
        Object::XdgSurface {
            surface: _,
            version,
            configure_serial,
            acked,
            toplevel,
            popup,
        } => match message.opcode {
            0 => {
                let xdg = message.sender_id;
                let surface = xdg_role_surface(objects, xdg);
                objects.remove(&xdg);
                context.window_geometry.remove(&xdg);
                context.initial_configures.remove(&xdg);
                if let Some(surface) = surface {
                    // The wl_surface may get a new role later.
                    if let Some(Object::Surface { role, .. }) = objects.get_mut(&surface)
                        && *role == Some(SurfaceRole::Xdg(xdg))
                    {
                        *role = None;
                    }
                    unmap_surface(context, surface);
                }
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                if id == 0 {
                    return Err(protocol_error("invalid new object id"));
                }
                if toplevel.is_some() {
                    return Err(protocol_error("xdg_surface already has a role"));
                }
                if popup.is_some() {
                    return Err(protocol_error("xdg_surface already has a role"));
                }
                *toplevel = Some(id);
                let surface_version = *version;
                let xdg_surface = message.sender_id;
                let configured = context.serial;
                context.serial = context.serial.wrapping_add(1).max(1);
                *configure_serial = Some(configured);
                *acked = false;
                ensure_new_id(objects, id)?;
                objects.insert(
                    id,
                    Object::XdgToplevel {
                        xdg_surface,
                        version: surface_version,
                        title: String::new(),
                        app_id: String::new(),
                        maximized: false,
                        fullscreen: false,
                        parent: None,
                        dialog: false,
                        modal: false,
                        icon: None,
                        tag: String::new(),
                        min_size: (0, 0),
                    },
                );
                // xdg-shell: the first configure answers the client's
                // initial commit (some clients are not ready before it).
                context
                    .initial_configures
                    .insert(xdg_surface, (id, configured));
            }
            2 => {
                let (id, parent, positioner, geometry) = prepared_popup
                    .take()
                    .ok_or_else(|| protocol_error("invalid popup request"))?;
                if toplevel.is_some() || popup.is_some() {
                    return Err(protocol_error("xdg_surface already has a role"));
                }
                *popup = Some(id);
                let xdg_surface = message.sender_id;
                let (x, y, width, height) = geometry;
                let configured = context.serial;
                context.serial = context.serial.wrapping_add(1).max(1);
                *configure_serial = Some(configured);
                *acked = false;
                objects.insert(
                    id,
                    Object::XdgPopup {
                        xdg_surface,
                        parent: (parent != 0).then_some(parent),
                        positioner,
                        geometry,
                    },
                );
                connection.send(id, 0, Arguments::new().int(x).int(y).int(width).int(height))?;
                connection.send(xdg_surface, 0, Arguments::new().uint(configured))?;
            }
            3 => {
                // The visible window inside the buffer; client-drawn
                // shadows outside it are cropped (server-side frames).
                let mut reader = Reader::new(&message.body);
                let (x, y) = (reader.int()?, reader.int()?);
                let (width, height) = (reader.int()?, reader.int()?);
                if width <= 0 || height <= 0 {
                    return Err(protocol_error("invalid window geometry"));
                }
                context.window_geometry.insert(
                    message.sender_id,
                    Rect {
                        x,
                        y,
                        width: width as u32,
                        height: height as u32,
                    },
                );
            }
            4 => {
                let mut reader = Reader::new(&message.body);
                let received = reader.uint()?;
                if received == 0 || configure_serial.is_none() {
                    return Err(protocol_error("invalid ack_configure serial"));
                }
                // Acked up to the latest configure: the next commit shows it.
                *acked = *configure_serial == Some(received);
            }
            _ => return Err(protocol_error("unsupported xdg_surface request")),
        },
        Object::XdgPositioner(positioner) => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let size = (reader.int()?, reader.int()?);
                if size.0 <= 0 || size.1 <= 0 {
                    return Err(protocol_error("invalid positioner size"));
                }
                positioner.size = Some(size);
            }
            2 => {
                let mut reader = Reader::new(&message.body);
                let rect = (reader.int()?, reader.int()?, reader.int()?, reader.int()?);
                if rect.2 <= 0 || rect.3 <= 0 {
                    return Err(protocol_error("invalid positioner anchor rectangle"));
                }
                positioner.anchor_rect = Some(rect);
            }
            3 => {
                let value = Reader::new(&message.body).uint()?;
                if value > 8 {
                    return Err(protocol_error("invalid positioner anchor"));
                }
                positioner.anchor = value;
            }
            4 => {
                let value = Reader::new(&message.body).uint()?;
                if value > 8 {
                    return Err(protocol_error("invalid positioner gravity"));
                }
                positioner.gravity = value;
            }
            5 => positioner.constraint_adjustment = Reader::new(&message.body).uint()?,
            6 => {
                let mut reader = Reader::new(&message.body);
                positioner.offset = (reader.int()?, reader.int()?);
            }
            7 => positioner.reactive = true,
            8 => {
                let mut reader = Reader::new(&message.body);
                let size = (reader.int()?, reader.int()?);
                if size.0 <= 0 || size.1 <= 0 {
                    return Err(protocol_error("invalid positioner parent size"));
                }
                positioner.parent_size = Some(size);
            }
            9 => positioner.parent_configure = Some(Reader::new(&message.body).uint()?),
            _ => return Err(protocol_error("invalid xdg_positioner opcode")),
        },
        Object::XdgToplevel {
            xdg_surface,
            title,
            app_id,
            maximized,
            fullscreen,
            parent,
            min_size,
            ..
        } => match message.opcode {
            0 => {
                let xdg = *xdg_surface;
                let grandparent = *parent;
                let toplevel = message.sender_id;
                let surface = xdg_role_surface(objects, xdg);
                objects.remove(&toplevel);
                // Its dialogs now belong to its own parent; dialog and
                // drag objects naming it become inert.
                for object in objects.values_mut() {
                    match object {
                        Object::XdgToplevel { parent, .. } if *parent == Some(toplevel) => {
                            *parent = grandparent;
                        }
                        Object::Dialog { toplevel: target } if *target == Some(toplevel) => {
                            *target = None;
                        }
                        Object::ToplevelDrag { attached, .. }
                            if attached.is_some_and(|(target, _, _)| target == toplevel) =>
                        {
                            *attached = None;
                        }
                        _ => {}
                    }
                }
                if let Some(Object::XdgSurface { toplevel, .. }) = objects.get_mut(&xdg) {
                    *toplevel = None;
                }
                if let Some(surface) = surface {
                    unmap_surface(context, surface);
                }
            }
            1 => {
                let toplevel = message.sender_id;
                let requested = Reader::new(&message.body).uint()?;
                let requested = (requested != 0).then_some(requested);
                if let Some(candidate) = requested {
                    if !matches!(objects.get(&candidate), Some(Object::XdgToplevel { .. })) {
                        return Err(protocol_error("xdg_toplevel parent is not an xdg_toplevel"));
                    }
                    // invalid_parent: a toplevel may not be its own ancestor.
                    let mut cursor = Some(candidate);
                    while let Some(ancestor) = cursor {
                        if ancestor == toplevel {
                            return Err(protocol_error("xdg_toplevel parent would form a loop"));
                        }
                        cursor = match objects.get(&ancestor) {
                            Some(Object::XdgToplevel { parent, .. }) => *parent,
                            _ => None,
                        };
                    }
                }
                if let Some(Object::XdgToplevel { parent, .. }) = objects.get_mut(&toplevel) {
                    *parent = requested;
                }
                sync_transient(objects, context, toplevel);
            }
            2 => {
                let mut reader = Reader::new(&message.body);
                *title = reader.string()?.chars().take(256).collect();
            }
            3 => {
                *app_id = Reader::new(&message.body)
                    .string()?
                    .chars()
                    .take(256)
                    .collect();
            }
            // The window menu is Crystal's own title bar menu; nothing to do.
            4 => {}
            5 | 6 => {
                let mut reader = Reader::new(&message.body);
                let _seat = reader.uint()?;
                let _serial = reader.uint()?;
                let edges = if message.opcode == 6 {
                    reader.uint()?
                } else {
                    0
                };
                let xdg = *xdg_surface;
                if let Some(surface) = xdg_role_surface(objects, xdg) {
                    begin_client_drag(context, surface, message.opcode == 6, edges);
                }
            }
            7 => {}
            8 => {
                let mut reader = Reader::new(&message.body);
                let width = reader.int()?;
                let height = reader.int()?;
                if width < 0 || height < 0 {
                    return Err(protocol_error("xdg_toplevel.set_min_size negative size"));
                }
                let next = (width as u32, height as u32);
                *min_size = next;
                let xdg = *xdg_surface;
                if let Some(surface) = xdg_role_surface(objects, xdg) {
                    let id = (context.client_id, surface);
                    let output = unpack_size(context.output_size.load(Ordering::Acquire));
                    let now = Instant::now();
                    let mut surfaces = context.shared.lock().unwrap();
                    let mut hub = context.input.lock().unwrap();
                    let area = wm::work_area(output, (hub.reserved_top, hub.reserved_bottom));
                    let ws = if let Some(w) = hub.wm.window_mut(id) {
                        w.min_content_size = next;
                        let min_frame = w.min_frame_size();
                        w.float_frame =
                            wm::clamp_floating_frame_with_min(area, w.float_frame, min_frame);
                        Some(w.workspace)
                    } else {
                        None
                    };
                    if let Some(ws) = ws {
                        let reserved = (hub.reserved_top, hub.reserved_bottom);
                        let active_ws = hub.active_workspace;
                        hub.wm
                            .relayout_workspace(ws, output, reserved, now, ws == active_ws);
                        sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                    }
                }
            }
            13 => {
                let xdg = *xdg_surface;
                let surface = match objects.get(&xdg) {
                    Some(Object::XdgSurface { surface, .. }) => *surface,
                    _ => return Err(protocol_error("minimized toplevel lost surface")),
                };
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.lock().unwrap();
                let mut hub = context.input.lock().unwrap();
                if let Some(window) = surfaces.iter_mut().find(|window| {
                    window.client_id == context.client_id && window.surface_id == surface
                }) {
                    window.minimized = true;
                }
                let ws = if let Some(w) = hub.wm.window_mut((context.client_id, surface)) {
                    w.minimized = true;
                    Some(w.workspace)
                } else {
                    None
                };
                if let Some(ws) = ws {
                    let reserved = (hub.reserved_top, hub.reserved_bottom);
                    let active_ws = hub.active_workspace;
                    hub.wm
                        .relayout_workspace(ws, output, reserved, now, ws == active_ws);
                    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                }
            }
            9..=12 => {
                let is_phone = context.input.lock().unwrap().wm.is_phone();
                match message.opcode {
                    9 if !is_phone => *maximized = true,
                    10 if !is_phone => *maximized = false,
                    11 => *fullscreen = true,
                    12 => *fullscreen = false,
                    _ => {}
                }
                let xdg = *xdg_surface;
                let max = *maximized;
                let full = *fullscreen;
                // Before the initial commit the state only waits for the
                // first configure: a configure now and another after the
                // commit would resize the window twice (Firefox asks to be
                // maximized up front).
                if !context.initial_configures.contains_key(&xdg) {
                    configure_window(
                        connection,
                        objects,
                        message.sender_id,
                        xdg,
                        max,
                        full,
                        context,
                    )?;
                }
            }
            _ => return Err(protocol_error("unsupported xdg_toplevel request")),
        },
        Object::XdgPopup {
            xdg_surface,
            parent: _,
            positioner,
            geometry,
        } => match message.opcode {
            0 => {
                let xdg = *xdg_surface;
                let surface = xdg_role_surface(objects, xdg);
                objects.remove(&message.sender_id);
                if let Some(Object::XdgSurface { popup, .. }) = objects.get_mut(&xdg) {
                    *popup = None;
                }
                if let Some(surface) = surface {
                    unmap_surface(context, surface);
                }
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let seat = reader.uint()?;
                let _serial = reader.uint()?;
                if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                    return Err(protocol_error("popup grab seat is invalid"));
                }
            }
            2 => {
                let (replacement, token, constrained) = prepared_reposition
                    .take()
                    .ok_or_else(|| protocol_error("invalid popup reposition request"))?;
                *positioner = replacement;
                *geometry = constrained;
                let (x, y, width, height) = constrained;
                let xdg = *xdg_surface;
                connection.send(
                    message.sender_id,
                    0,
                    Arguments::new().int(x).int(y).int(width).int(height),
                )?;
                connection.send(message.sender_id, 2, Arguments::new().uint(token))?;
                let serial = next_serial(context);
                if let Some(Object::XdgSurface {
                    configure_serial,
                    acked,
                    ..
                }) = objects.get_mut(&xdg)
                {
                    *configure_serial = Some(serial);
                    *acked = false;
                }
                connection.send(xdg, 0, Arguments::new().uint(serial))?;
            }
            _ => return Err(protocol_error("invalid xdg_popup opcode")),
        },
        Object::Seat { version } => match (message.opcode, *version) {
            (0, version) => {
                let id = read_new_id(&message.body, objects)?;
                objects.insert(id, Object::Pointer { version });
            }
            (1, version) => {
                let id = read_new_id(&message.body, objects)?;
                objects.insert(
                    id,
                    Object::Keyboard {
                        keymap_sent: 0,
                        version,
                    },
                );
            }
            (2, version) => {
                let id = read_new_id(&message.body, objects)?;
                objects.insert(id, Object::Touch { _version: version });
            }
            (3, _) => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("unsupported wl_seat request")),
        },
        Object::Touch { .. } => {
            if message.opcode == 0 {
                objects.remove(&message.sender_id);
            } else {
                return Err(protocol_error("unsupported wl_touch request"));
            }
        }
        Object::Pointer { .. } => match message.opcode {
            0 => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let surface = reader.uint()?;
                if surface != 0 {
                    match objects.get_mut(&surface) {
                        Some(Object::Surface { role, .. })
                            if role.is_none() || *role == Some(SurfaceRole::Cursor) =>
                        {
                            *role = Some(SurfaceRole::Cursor);
                        }
                        Some(Object::Surface { .. }) => {
                            return Err(protocol_error("cursor surface already has a role"));
                        }
                        _ => return Err(protocol_error("cursor is not a wl_surface")),
                    }
                }
            }
            1 => {
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("unsupported wl_pointer request")),
        },
        Object::Keyboard { .. } => {
            if message.opcode == 0 {
                objects.remove(&message.sender_id);
            } else {
                return Err(protocol_error("unsupported wl_keyboard request"));
            }
        }
        Object::Output { .. } => {
            if message.opcode == 0 {
                objects.remove(&message.sender_id);
            } else {
                return Err(protocol_error("unsupported wl_output request"));
            }
        }
        Object::Subcompositor => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                let parent = reader.uint()?;
                ensure_new_id(objects, id)?;
                if surface == parent {
                    return Err(protocol_error("subsurface cannot parent itself"));
                }
                if !matches!(objects.get(&parent), Some(Object::Surface { .. })) {
                    return Err(protocol_error("subsurface parent is not a surface"));
                }
                let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) else {
                    return Err(protocol_error("subsurface target is not a surface"));
                };
                if role.is_some() {
                    return Err(protocol_error("surface already has a role"));
                }
                *role = Some(SurfaceRole::Subsurface(id));
                objects.insert(
                    id,
                    Object::Subsurface {
                        surface,
                        parent,
                        x: 0,
                        y: 0,
                        synchronized: true,
                    },
                );
                // If the client committed a buffer to this wl_surface before
                // assigning the subsurface role (Firefox/Tor Browser), drop
                // any premature window-manager tile entry it created.
                unmap_surface(context, surface);
            }
            _ => return Err(protocol_error("invalid wl_subcompositor opcode")),
        },
        Object::Subsurface {
            surface,
            parent: _,
            x,
            y,
            synchronized,
        } => match message.opcode {
            0 => {
                let surface = *surface;
                objects.remove(&message.sender_id);
                if let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) {
                    *role = None;
                }
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                *x = reader.int()?;
                *y = reader.int()?;
            }
            2 | 3 => {
                let mut reader = Reader::new(&message.body);
                let sibling = reader.uint()?;
                if !matches!(objects.get(&sibling), Some(Object::Surface { .. })) {
                    return Err(protocol_error("subsurface sibling is not a surface"));
                }
            }
            4 => *synchronized = true,
            5 => *synchronized = false,
            _ => return Err(protocol_error("invalid wl_subsurface opcode")),
        },
        Object::DecorationManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let toplevel = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&toplevel), Some(Object::XdgToplevel { .. })) {
                    return Err(protocol_error("decoration target is not an xdg_toplevel"));
                }
                if objects.values().any(|object| {
                    matches!(object, Object::ToplevelDecoration { toplevel: existing } if *existing == toplevel)
                }) {
                    return Err(protocol_error("toplevel already has a decoration object"));
                }
                objects.insert(id, Object::ToplevelDecoration { toplevel });
                // Crystal prefers its own frame until the client asks otherwise.
                context.server_decorated.insert(toplevel);
                connection.send(id, 0, Arguments::new().uint(2))?;
            }
            _ => return Err(protocol_error("invalid decoration manager opcode")),
        },
        Object::ToplevelDecoration { toplevel } => match message.opcode {
            // Without a decoration object the client draws its own frame.
            0 => {
                context.server_decorated.remove(toplevel);
                objects.remove(&message.sender_id);
            }
            // The client's choice is honoured: 1 draws its own frame
            // (client-side), 2 gets Crystal's title bar (server-side).
            1 => {
                let mut reader = Reader::new(&message.body);
                let mode = reader.uint()?;
                if mode != 1 && mode != 2 {
                    return Err(protocol_error("invalid decoration mode"));
                }
                if mode == 2 {
                    context.server_decorated.insert(*toplevel);
                } else {
                    context.server_decorated.remove(toplevel);
                }
                connection.send(message.sender_id, 0, Arguments::new().uint(mode))?;
            }
            // No preference: Crystal's.
            2 => {
                context.server_decorated.insert(*toplevel);
                connection.send(message.sender_id, 0, Arguments::new().uint(2))?;
            }
            _ => return Err(protocol_error("invalid toplevel decoration opcode")),
        },
        Object::Presentation => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let surface = reader.uint()?;
                let id = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error(
                        "presentation feedback target is not a surface",
                    ));
                }
                objects.insert(id, Object::PresentationFeedback);
                context
                    .feedback_requests
                    .entry(surface)
                    .or_default()
                    .push(id);
            }
            _ => return Err(protocol_error("invalid wp_presentation opcode")),
        },
        Object::PresentationFeedback => {
            return Err(protocol_error(
                "wp_presentation_feedback accepts no requests",
            ));
        }
        Object::ContentTypeManager
        | Object::ContentType { .. }
        | Object::TearingControlManager
        | Object::TearingControl { .. } => {
            presentation_hints::dispatch(connection, objects, &message, &mut context.hints)?;
        }
        Object::AlphaModifier => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error(
                        "wp_alpha_modifier_v1 target is not a wl_surface",
                    ));
                }
                if context.alpha_modifiers.contains_key(&surface) {
                    return Err(protocol_error(
                        "wl_surface already has a wp_alpha_modifier_surface_v1",
                    ));
                }
                context.alpha_modifiers.insert(surface, id);
                objects.insert(
                    id,
                    Object::AlphaModifierSurface {
                        surface: Some(surface),
                    },
                );
            }
            _ => return Err(protocol_error("invalid wp_alpha_modifier_v1 opcode")),
        },
        Object::AlphaModifierSurface { surface } => {
            let surface = *surface;
            match (message.opcode, surface) {
                // The multiplier returns to opaque on the surface's next commit.
                (0, surface) => {
                    objects.remove(&message.sender_id);
                    if let Some(surface) = surface {
                        context.alpha_modifiers.remove(&surface);
                        context.pending_alpha.insert(surface, u32::MAX);
                    }
                }
                (1, Some(surface)) => {
                    let factor = Reader::new(&message.body).uint()?;
                    context.pending_alpha.insert(surface, factor);
                }
                (1, None) => {
                    return Err(protocol_error(
                        "wp_alpha_modifier_surface_v1 surface was destroyed",
                    ));
                }
                _ => {
                    return Err(protocol_error(
                        "invalid wp_alpha_modifier_surface_v1 opcode",
                    ));
                }
            }
        }
        Object::ToplevelTagManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 | 2 => {
                let mut reader = Reader::new(&message.body);
                let toplevel = reader.uint()?;
                let text = reader.string()?;
                let Some(Object::XdgToplevel { tag, .. }) = objects.get_mut(&toplevel) else {
                    return Err(protocol_error(
                        "xdg_toplevel_tag_manager_v1 target is not an xdg_toplevel",
                    ));
                };
                // The description is for people choosing a rule; Crystal
                // has no rules editor yet, so only the tag is kept.
                if message.opcode == 1 {
                    let mut end = text.len().min(MAX_TOPLEVEL_TAG);
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    tag.clear();
                    tag.push_str(&text[..end]);
                }
            }
            _ => {
                return Err(protocol_error("invalid xdg_toplevel_tag_manager_v1 opcode"));
            }
        },
        Object::SystemBell => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let surface = Reader::new(&message.body).uint()?;
                if surface != 0 && !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error(
                        "xdg_system_bell_v1 target is not a wl_surface",
                    ));
                }
                // Rings between two shell updates sound once.
                let mut hub = context.input.lock().unwrap();
                hub.system_bell = Some((context.client_id, surface));
                if hub.visual_bell {
                    hub.bell_flash = true;
                    drop(hub);
                    context.bell.ring_compositor();
                }
            }
            _ => return Err(protocol_error("invalid xdg_system_bell_v1 opcode")),
        },
        Object::SessionManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                // get_session(id: new_id, reason: uint, session: string [allow-null])
                let mut reader = Reader::new(&message.body);
                let new_id = reader.uint()?;
                let _reason = reader.uint()?;
                let requested = reader.string().unwrap_or_default().to_owned();
                let (session_id, restored) = {
                    let mut input = context.input.lock().unwrap();
                    if !requested.is_empty()
                        && input.session_store.sessions.contains_key(&requested)
                    {
                        (requested, true)
                    } else {
                        let id = if requested.is_empty() {
                            input.next_session_id = input.next_session_id.wrapping_add(1);
                            format!(
                                "crystal-{:x}-{:x}",
                                context.client_id, input.next_session_id
                            )
                        } else {
                            requested
                        };
                        input.session_store.sessions.entry(id.clone()).or_default();
                        (id, false)
                    }
                };
                objects.insert(
                    new_id,
                    Object::Session {
                        session_id: session_id.clone(),
                    },
                );
                if restored {
                    // xx_session_v1.restored (event 1)
                    connection.send(new_id, 1, Arguments::new())?;
                } else {
                    // xx_session_v1.created(id: string) (event 0)
                    connection.send(new_id, 0, Arguments::new().string(&session_id))?;
                }
            }
            _ => return Err(protocol_error("invalid xx_session_manager_v1 opcode")),
        },
        Object::Session { session_id } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let sid = session_id.clone();
                context
                    .input
                    .lock()
                    .unwrap()
                    .session_store
                    .remove_session(&sid);
                objects.remove(&message.sender_id);
            }
            2 | 3 => {
                // 2 = add_toplevel(id, toplevel, name), 3 = restore_toplevel(id, toplevel, name)
                let sid = session_id.clone();
                let mut reader = Reader::new(&message.body);
                let new_id = reader.uint()?;
                let toplevel = reader.uint()?;
                let name = reader.string()?.to_owned();
                let surface_id = match objects.get(&toplevel) {
                    Some(Object::XdgToplevel { xdg_surface, .. }) => match objects.get(xdg_surface)
                    {
                        Some(Object::XdgSurface { surface, .. }) => *surface,
                        _ => {
                            return Err(protocol_error(
                                "xx_session_v1 toplevel has no xdg_surface",
                            ));
                        }
                    },
                    _ => {
                        return Err(protocol_error(
                            "xx_session_v1 target is not an xdg_toplevel",
                        ));
                    }
                };
                objects.insert(
                    new_id,
                    Object::ToplevelSession {
                        session_id: sid.clone(),
                        name: name.clone(),
                    },
                );
                let win_id = (context.client_id, surface_id);
                let mut input = context.input.lock().unwrap();
                input
                    .session_bindings
                    .insert(win_id, (sid.clone(), name.clone()));
                if message.opcode == 3
                    && input.session_restore
                    && let Some(saved) = input
                        .session_store
                        .get_session_toplevel(&sid, &name)
                        .cloned()
                {
                    input.pending_session_restore.insert(win_id, saved);
                    drop(input);
                    // xx_toplevel_session_v1.restored(toplevel: object) (event 0)
                    connection.send(new_id, 0, Arguments::new().uint(toplevel))?;
                }
            }
            _ => return Err(protocol_error("invalid xx_session_v1 opcode")),
        },
        Object::ToplevelSession { session_id, name } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let sid = session_id.clone();
                let tl_name = name.clone();
                context
                    .input
                    .lock()
                    .unwrap()
                    .session_store
                    .remove_session_toplevel(&sid, &tl_name);
                objects.remove(&message.sender_id);
            }
            _ => return Err(protocol_error("invalid xx_toplevel_session_v1 opcode")),
        },
        Object::WmDialog => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let toplevel = reader.uint()?;
                ensure_new_id(objects, id)?;
                match objects.get_mut(&toplevel) {
                    Some(Object::XdgToplevel { dialog: true, .. }) => {
                        return Err(protocol_error("xdg_toplevel already has an xdg_dialog_v1"));
                    }
                    Some(Object::XdgToplevel { dialog, .. }) => *dialog = true,
                    _ => {
                        return Err(protocol_error(
                            "xdg_dialog_v1 target is not an xdg_toplevel",
                        ));
                    }
                }
                objects.insert(
                    id,
                    Object::Dialog {
                        toplevel: Some(toplevel),
                    },
                );
            }
            _ => return Err(protocol_error("invalid xdg_wm_dialog_v1 opcode")),
        },
        Object::Dialog { toplevel } => {
            let target = *toplevel;
            let modal = match message.opcode {
                // Destroying the dialog object unapplies its effects.
                0 => {
                    objects.remove(&message.sender_id);
                    false
                }
                1 => true,
                2 => false,
                _ => return Err(protocol_error("invalid xdg_dialog_v1 opcode")),
            };
            if let Some(target) = target
                && let Some(Object::XdgToplevel {
                    dialog,
                    modal: current,
                    ..
                }) = objects.get_mut(&target)
            {
                *current = modal;
                if message.opcode == 0 {
                    *dialog = false;
                }
                sync_transient(objects, context, target);
            }
        }
        Object::ToplevelIconManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let id = read_new_id(&message.body, objects)?;
                objects.insert(
                    id,
                    Object::ToplevelIcon {
                        name: None,
                        buffers: Vec::new(),
                        immutable: false,
                    },
                );
            }
            2 => {
                let mut reader = Reader::new(&message.body);
                let toplevel = reader.uint()?;
                let icon = reader.uint()?;
                if !matches!(objects.get(&toplevel), Some(Object::XdgToplevel { .. })) {
                    return Err(protocol_error(
                        "toplevel icon target is not an xdg_toplevel",
                    ));
                }
                let resolved = if icon == 0 {
                    None
                } else {
                    let Some(Object::ToplevelIcon {
                        name,
                        buffers,
                        immutable,
                    }) = objects.get_mut(&icon)
                    else {
                        return Err(protocol_error(
                            "toplevel icon is not an xdg_toplevel_icon_v1",
                        ));
                    };
                    *immutable = true;
                    let name = name.clone();
                    let buffers = buffers.clone();
                    load_toplevel_icon(objects, name, &buffers)?
                };
                if let Some(Object::XdgToplevel { icon, .. }) = objects.get_mut(&toplevel) {
                    *icon = Some(resolved);
                }
            }
            _ => {
                return Err(protocol_error(
                    "invalid xdg_toplevel_icon_manager_v1 opcode",
                ));
            }
        },
        Object::ToplevelIcon {
            name,
            buffers,
            immutable,
        } => {
            if message.opcode != 0 && *immutable {
                return Err(protocol_error("xdg_toplevel_icon_v1 is immutable"));
            }
            match message.opcode {
                0 => {
                    objects.remove(&message.sender_id);
                }
                1 => {
                    let value = Reader::new(&message.body).string()?;
                    if value.is_empty() || value.len() > 256 {
                        return Err(protocol_error("invalid toplevel icon name"));
                    }
                    *name = Some(value.to_owned());
                }
                2 => {
                    let mut reader = Reader::new(&message.body);
                    let buffer = reader.uint()?;
                    let scale = reader.int()?;
                    if buffers.len() >= 16 {
                        return Err(protocol_error("too many toplevel icon buffers"));
                    }
                    let mut entries = std::mem::take(buffers);
                    let size = match objects.get(&buffer) {
                        Some(Object::Buffer(shm))
                            if shm.width == shm.height
                                && shm.width <= MAX_TOPLEVEL_ICON_BUFFER
                                && scale >= 1 =>
                        {
                            shm.width
                        }
                        _ => return Err(protocol_error("invalid toplevel icon buffer")),
                    };
                    // A buffer of the same size and scale replaces the old one.
                    entries.retain(|&(old, old_scale)| {
                        old_scale != scale
                            || !matches!(objects.get(&old), Some(Object::Buffer(b)) if b.width == size)
                    });
                    entries.push((buffer, scale));
                    if let Some(Object::ToplevelIcon { buffers, .. }) =
                        objects.get_mut(&message.sender_id)
                    {
                        *buffers = entries;
                    }
                }
                _ => return Err(protocol_error("invalid xdg_toplevel_icon_v1 opcode")),
            }
        }
        Object::ToplevelDragManager => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let source = reader.uint()?;
                ensure_new_id(objects, id)?;
                match objects.get(&source) {
                    Some(Object::DataSource { used: false, .. }) => {}
                    _ => return Err(protocol_error("toplevel drag source is invalid")),
                }
                if objects.values().any(
                    |object| matches!(object, Object::ToplevelDrag { source: used, .. } if *used == source),
                ) {
                    return Err(protocol_error("data source already has a toplevel drag"));
                }
                objects.insert(
                    id,
                    Object::ToplevelDrag {
                        source,
                        attached: None,
                    },
                );
            }
            _ => {
                return Err(protocol_error(
                    "invalid xdg_toplevel_drag_manager_v1 opcode",
                ));
            }
        },
        Object::ToplevelDrag { source, attached } => {
            let source = *source;
            let previous = *attached;
            match message.opcode {
                0 => {
                    if drag_in_progress(context, source) {
                        return Err(protocol_error("toplevel drag destroyed during its drag"));
                    }
                    objects.remove(&message.sender_id);
                }
                1 => {
                    let mut reader = Reader::new(&message.body);
                    let toplevel = reader.uint()?;
                    let offset = (reader.int()?, reader.int()?);
                    let Some(surface) = toplevel_surface(objects, toplevel) else {
                        return Err(protocol_error(
                            "toplevel drag target is not an xdg_toplevel",
                        ));
                    };
                    if let Some((old, _, _)) = previous
                        && old != toplevel
                        && toplevel_surface(objects, old)
                            .is_some_and(|old| surface_mapped(context, old))
                    {
                        return Err(protocol_error("a mapped toplevel is already attached"));
                    }
                    if let Some(Object::ToplevelDrag { attached, .. }) =
                        objects.get_mut(&message.sender_id)
                    {
                        *attached = Some((toplevel, offset.0, offset.1));
                    }
                    let mut clipboard = context.clipboard.lock().unwrap();
                    if let Some(drag) = clipboard.drag.as_mut()
                        && !drag.dropped
                        && drag.source.as_ref().is_some_and(|drag_source| {
                            drag_source.client == context.client_id && drag_source.source == source
                        })
                    {
                        drag.toplevel = Some(DraggedToplevel { surface, offset });
                    }
                }
                _ => return Err(protocol_error("invalid xdg_toplevel_drag_v1 opcode")),
            }
        }
        Object::Viewporter => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let surface = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error("viewport target is not a surface"));
                }
                if objects.values().any(|object| {
                    matches!(object, Object::Viewport { surface: existing, .. } if *existing == surface)
                }) {
                    return Err(protocol_error("surface already has a viewport"));
                }
                objects.insert(
                    id,
                    Object::Viewport {
                        surface,
                        source: None,
                        destination: None,
                    },
                );
            }
            _ => return Err(protocol_error("invalid wp_viewporter opcode")),
        },
        Object::Viewport {
            surface: _,
            source,
            destination,
        } => match message.opcode {
            0 => {
                objects.remove(&message.sender_id);
            }
            1 => {
                // `wl_fixed` (24.8) values: all -1.0 unsets the source.
                const MINUS_ONE: i32 = -256;
                let mut reader = Reader::new(&message.body);
                let candidate = (reader.int()?, reader.int()?, reader.int()?, reader.int()?);
                let unset = candidate == (MINUS_ONE, MINUS_ONE, MINUS_ONE, MINUS_ONE);
                if !unset
                    && (candidate.0 < 0 || candidate.1 < 0 || candidate.2 <= 0 || candidate.3 <= 0)
                {
                    return Err(protocol_error("invalid viewport source"));
                }
                *source = (!unset).then_some(candidate);
            }
            2 => {
                let mut reader = Reader::new(&message.body);
                let candidate = (reader.int()?, reader.int()?);
                let unset = candidate == (-1, -1);
                if !unset && (candidate.0 <= 0 || candidate.1 <= 0) {
                    return Err(protocol_error("invalid viewport destination"));
                }
                *destination = (!unset).then_some(candidate);
            }
            _ => return Err(protocol_error("invalid wp_viewport opcode")),
        },
        Object::DataDeviceManager { version } => match message.opcode {
            0 => {
                let manager_version = *version;
                let id = read_new_id(&message.body, objects)?;
                objects.insert(
                    id,
                    Object::DataSource {
                        version: manager_version,
                        mime_types: Vec::new(),
                        actions: None,
                        used: false,
                    },
                );
            }
            1 => {
                let manager_version = *version;
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let seat = reader.uint()?;
                ensure_new_id(objects, id)?;
                if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                    return Err(protocol_error("data device seat is invalid"));
                }
                objects.insert(
                    id,
                    Object::DataDevice {
                        version: manager_version,
                    },
                );
                // The selection is sent just before keyboard focus enters
                // (and while focused), never to an unfocused client: Qt 6
                // crashes on a selection that arrives during startup.
                let focused = {
                    let hub = context.input.lock().unwrap();
                    hub.keyboard_grab
                        .or(hub.keyboard_focus)
                        .is_some_and(|(client, _)| client == context.client_id)
                };
                let mut clipboard = context.clipboard.lock().unwrap();
                clipboard.devices.insert(context.client_id);
                let selection = clipboard.selection.clone();
                if focused {
                    clipboard
                        .queues
                        .entry(context.client_id)
                        .or_default()
                        .push_back(ClipboardEvent::Selection(selection));
                }
            }
            _ => return Err(protocol_error("invalid data device manager opcode")),
        },
        Object::DataSource {
            version,
            mime_types,
            actions,
            used,
        } => match message.opcode {
            0 => {
                let mime_type = Reader::new(&message.body).string()?.to_owned();
                if mime_type.is_empty() || mime_type.len() > 256 || mime_types.len() >= 64 {
                    return Err(protocol_error("invalid data source MIME type"));
                }
                if !mime_types.iter().any(|existing| existing == &mime_type) {
                    mime_types.push(mime_type);
                }
            }
            1 => {
                let source = message.sender_id;
                objects.remove(&message.sender_id);
                let mut clipboard = context.clipboard.lock().unwrap();
                clipboard.promote_or_clear_client_selection(context.client_id, Some(source));
                if clipboard.drag.as_ref().is_some_and(|drag| {
                    drag.source.as_ref().is_some_and(|drag_source| {
                        drag_source.client == context.client_id && drag_source.source == source
                    })
                }) {
                    cancel_drag(&mut clipboard);
                }
            }
            2 => {
                let requested = Reader::new(&message.body).uint()?;
                if *version < 3
                    || requested == 0
                    || requested & !7 != 0
                    || actions.is_some()
                    || *used
                {
                    return Err(protocol_error("invalid data source actions"));
                }
                *actions = Some(requested);
            }
            _ => return Err(protocol_error("invalid data source opcode")),
        },
        Object::DataDevice { version: _ } => match message.opcode {
            0 => {
                let mut reader = Reader::new(&message.body);
                let source = reader.uint()?;
                let origin = reader.uint()?;
                let icon = reader.uint()?;
                let serial = reader.uint()?;
                if !matches!(objects.get(&origin), Some(Object::Surface { .. })) {
                    return Err(protocol_error("drag origin is not a client surface"));
                }
                if context.input.lock().unwrap().pointer_focus != Some((context.client_id, origin))
                {
                    return Err(protocol_error("drag origin has no active pointer grab"));
                }
                if context.last_pointer_button_serial != Some(serial) {
                    return Err(protocol_error(
                        "drag serial does not identify the pointer grab",
                    ));
                }
                if icon != 0 {
                    let Some(Object::Surface { role, .. }) = objects.get_mut(&icon) else {
                        return Err(protocol_error("drag icon is not a client surface"));
                    };
                    if role.is_some() || icon == origin {
                        return Err(protocol_error("drag icon already has a role"));
                    }
                    *role = Some(SurfaceRole::DragIcon);
                }
                let descriptor = if source == 0 {
                    None
                } else {
                    let Some(Object::DataSource {
                        version,
                        mime_types,
                        actions,
                        used,
                        ..
                    }) = objects.get_mut(&source)
                    else {
                        return Err(protocol_error("drag source is invalid"));
                    };
                    if *used || mime_types.is_empty() || (*version >= 3 && actions.is_none()) {
                        return Err(protocol_error("drag source was already used or is empty"));
                    }
                    *used = true;
                    Some(SelectionDescriptor {
                        client: context.client_id,
                        source,
                        mime_types: mime_types.clone(),
                        actions: actions.unwrap_or(1),
                        compositor_text: None,
                        compositor_bytes: None,
                    })
                };
                // A toplevel attached before the drag starts follows it.
                let attached_toplevel = objects
                    .values()
                    .find_map(|object| match object {
                        Object::ToplevelDrag {
                            source: dragged,
                            attached: Some((toplevel, x, y)),
                        } if source != 0 && *dragged == source => Some((*toplevel, (*x, *y))),
                        _ => None,
                    })
                    .and_then(|(toplevel, offset)| {
                        toplevel_surface(objects, toplevel)
                            .map(|surface| DraggedToplevel { surface, offset })
                    });
                let mut clipboard = context.clipboard.lock().unwrap();
                if clipboard.drag.is_some() {
                    return Err(protocol_error("another drag is already active"));
                }
                clipboard.drag = Some(DragDescriptor {
                    source: descriptor,
                    origin_client: context.client_id,
                    origin_surface: origin,
                    icon_surface: (icon != 0).then_some(icon),
                    target: None,
                    dropped: false,
                    toplevel: attached_toplevel,
                });
                context.last_pointer_button_serial = None;
            }
            1 => {
                let mut reader = Reader::new(&message.body);
                let source = reader.uint()?;
                let _serial = reader.uint()?;
                let (selection, capture_mime) = if source == 0 {
                    (None, None)
                } else {
                    if objects.values().any(|object| {
                        matches!(object, Object::ToplevelDrag { source: dragged, .. } if *dragged == source)
                    }) {
                        return Err(protocol_error("toplevel drag source used as a selection"));
                    }
                    let Some(Object::DataSource {
                        mime_types, used, ..
                    }) = objects.get_mut(&source)
                    else {
                        return Err(protocol_error("selection source is invalid"));
                    };
                    if *used {
                        return Err(protocol_error("selection source was already used"));
                    }
                    *used = true;
                    if mime_types.is_empty() {
                        (None, None)
                    } else if mime_types.iter().any(|mime| mime == PASSWORD_MANAGER_HINT) {
                        // A secret: offered to peers, never captured.
                        (
                            Some(SelectionDescriptor {
                                client: context.client_id,
                                source,
                                mime_types: mime_types.clone(),
                                actions: 0,
                                compositor_text: None,
                                compositor_bytes: None,
                            }),
                            None,
                        )
                    } else {
                        // Files and images first: their apps offer a text
                        // form too, which would lose what was copied.
                        let capture_mime = [
                            "text/uri-list",
                            "image/png",
                            "text/plain;charset=utf-8",
                            "UTF8_STRING",
                            "text/plain",
                            "TEXT",
                        ]
                        .into_iter()
                        .find(|candidate| mime_types.iter().any(|mime| mime == candidate))
                        .map(str::to_owned);
                        (
                            Some(SelectionDescriptor {
                                client: context.client_id,
                                source,
                                mime_types: mime_types.clone(),
                                actions: 0,
                                compositor_text: None,
                                compositor_bytes: None,
                            }),
                            capture_mime,
                        )
                    }
                };
                if !may_set_selection(context) {
                    // Refused: the app neither has focus nor runs under the
                    // focused window. Its source is cancelled at once.
                    if source != 0 {
                        context
                            .clipboard
                            .lock()
                            .unwrap()
                            .queues
                            .entry(context.client_id)
                            .or_default()
                            .push_back(ClipboardEvent::Cancelled { source });
                    }
                    return Ok(());
                }
                let secret = capture_mime.is_none()
                    && selection.as_ref().is_some_and(|descriptor| {
                        descriptor
                            .mime_types
                            .iter()
                            .any(|mime| mime == PASSWORD_MANAGER_HINT)
                    });
                let shell_ready =
                    capture_mime.is_some() && context.input.lock().unwrap().shell_ready;
                let mut clipboard = context.clipboard.lock().unwrap();
                clipboard.secret = secret.then(|| {
                    (
                        context.client_id,
                        source,
                        Instant::now() + SECRET_CLIPBOARD_LIFETIME,
                    )
                });
                if let Some(previous) = clipboard.selection.as_ref()
                    && previous.client != 0
                    && selection.as_ref().is_none_or(|next| {
                        next.client != previous.client || next.source != previous.source
                    })
                {
                    let previous = previous.clone();
                    clipboard
                        .queues
                        .entry(previous.client)
                        .or_default()
                        .push_back(ClipboardEvent::Cancelled {
                            source: previous.source,
                        });
                }
                clipboard.selection = selection.clone();
                let peers = clipboard.devices.iter().copied().collect::<Vec<_>>();
                for peer in peers {
                    clipboard
                        .queues
                        .entry(peer)
                        .or_default()
                        .push_back(ClipboardEvent::Selection(selection.clone()));
                }
                if shell_ready
                    && let Some(mime_type) = capture_mime
                    && let Ok((reader, writer)) = crystal_sys::pipe::nonblocking_read_pipe()
                {
                    clipboard
                        .queues
                        .entry(context.client_id)
                        .or_default()
                        .push_back(ClipboardEvent::Send {
                            source,
                            mime_type: mime_type.clone(),
                            fd: writer.into(),
                        });
                    spawn_clipboard_capture(
                        reader,
                        (context.client_id, source),
                        mime_type,
                        Arc::clone(context.clipboard),
                        Arc::clone(context.bell),
                    );
                }
            }
            2 => {
                objects.remove(&message.sender_id);
                context
                    .clipboard
                    .lock()
                    .unwrap()
                    .devices
                    .remove(&context.client_id);
            }
            _ => return Err(protocol_error("invalid data device opcode")),
        },
        Object::DataOffer {
            version,
            source_client,
            source,
            mime_types,
            drag,
            accepted,
            source_actions,
            chosen_action,
            dropped,
            finished,
            compositor_text,
            compositor_bytes,
        } => match message.opcode {
            0 => {
                let mut reader = Reader::new(&message.body);
                let _serial = reader.uint()?;
                let mime_type = reader.string()?.to_owned();
                if !mime_type.is_empty() && !mime_types.iter().any(|offered| offered == &mime_type)
                {
                    return Err(protocol_error("accepted MIME type was not offered"));
                }
                if *finished {
                    return Err(protocol_error("data offer is already finished"));
                }
                *accepted = (!mime_type.is_empty()).then_some(mime_type.clone());
                if *drag {
                    context
                        .clipboard
                        .lock()
                        .unwrap()
                        .queues
                        .entry(*source_client)
                        .or_default()
                        .push_back(ClipboardEvent::Target {
                            source: *source,
                            mime_type: accepted.clone(),
                        });
                }
            }
            1 => {
                if *finished {
                    return Err(protocol_error("data offer is already finished"));
                }
                let mime_type = Reader::new(&message.body).string()?.to_owned();
                if !mime_types.iter().any(|offered| offered == &mime_type) {
                    return Err(protocol_error("requested MIME type was not offered"));
                }
                let fd = message
                    .fds
                    .pop()
                    .ok_or_else(|| protocol_error("data offer receive is missing fd"))?;
                if let Some(bytes) = compositor_bytes.clone() {
                    std::thread::spawn(move || {
                        use std::io::Write;
                        let mut destination = File::from(fd);
                        let _ = destination.write_all(&bytes);
                    });
                } else if let Some(text) = compositor_text.clone() {
                    std::thread::spawn(move || {
                        use std::io::Write;
                        let mut destination = File::from(fd);
                        let _ = destination.write_all(text.as_bytes());
                    });
                } else if *source_client != 0 {
                    context
                        .clipboard
                        .lock()
                        .unwrap()
                        .queues
                        .entry(*source_client)
                        .or_default()
                        .push_back(ClipboardEvent::Send {
                            source: *source,
                            mime_type,
                            fd,
                        });
                }
            }
            2 => {
                if *drag && !*finished {
                    let mut clipboard = context.clipboard.lock().unwrap();
                    clipboard
                        .queues
                        .entry(*source_client)
                        .or_default()
                        .push_back(ClipboardEvent::Cancelled { source: *source });
                    clipboard.drag = None;
                }
                objects.remove(&message.sender_id);
            }
            3 => {
                if *version < 3
                    || !*drag
                    || !*dropped
                    || *finished
                    || accepted.is_none()
                    || *chosen_action == 0
                {
                    return Err(protocol_error("data offer cannot be finished"));
                }
                *finished = true;
                let mut clipboard = context.clipboard.lock().unwrap();
                clipboard
                    .queues
                    .entry(*source_client)
                    .or_default()
                    .push_back(ClipboardEvent::Finished { source: *source });
                clipboard.drag = None;
            }
            4 => {
                if *version < 3 || !*drag || *finished {
                    return Err(protocol_error("actions require an active drag offer"));
                }
                let mut reader = Reader::new(&message.body);
                let actions = reader.uint()?;
                let preferred = reader.uint()?;
                if actions & !7 != 0
                    || (preferred != 0
                        && (!preferred.is_power_of_two() || preferred & actions == 0))
                {
                    return Err(protocol_error("invalid data offer actions"));
                }
                let intersection = actions & *source_actions;
                let action = if preferred & intersection != 0 {
                    preferred
                } else {
                    intersection.isolate_lowest_one()
                };
                if action != *chosen_action {
                    *chosen_action = action;
                    connection.send(message.sender_id, 2, Arguments::new().uint(action))?;
                    context
                        .clipboard
                        .lock()
                        .unwrap()
                        .queues
                        .entry(*source_client)
                        .or_default()
                        .push_back(ClipboardEvent::Action {
                            source: *source,
                            action,
                        });
                }
            }
            _ => return Err(protocol_error("invalid data offer opcode")),
        },
        Object::CrystalShell { .. } => {
            let mut reader = Reader::new(&message.body);
            if context.client_id == DESKTOP_CLIENT
                && !matches!(
                    message.opcode,
                    protocol::SHELL_REQ_SET_ROLE
                        | protocol::SHELL_REQ_SET_POSITION
                        | protocol::SHELL_REQ_SET_LAYOUT_MODE
                )
            {
                return Err(protocol_error("request unavailable to desktop peer"));
            }
            if message.opcode == protocol::SHELL_REQ_SET_ROLE {
                let surface = reader.uint()?;
                let kind = match reader.uint()? {
                    0 => SurfaceKind::Wallpaper,
                    1 => SurfaceKind::Desktop,
                    2 => SurfaceKind::Panel,
                    3 => SurfaceKind::Overlay,
                    4 => SurfaceKind::Notification,
                    5 => SurfaceKind::TrayPopup,
                    _ => return Err(protocol_error("invalid shell surface role")),
                };
                if context.client_id == DESKTOP_CLIENT && kind != SurfaceKind::Desktop {
                    return Err(protocol_error(
                        "desktop peer may assign only the desktop role",
                    ));
                }
                let Some(Object::Surface { role, .. }) = objects.get_mut(&surface) else {
                    return Err(protocol_error("shell role target is not a surface"));
                };
                if role.is_some() {
                    return Err(protocol_error("surface already has a role"));
                }
                *role = Some(SurfaceRole::Shell(kind));
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_RESERVE_EDGE {
                let edge = reader.uint()?;
                let size = reader.uint()?;
                if size > 256 {
                    return Err(protocol_error("invalid shell reserved size"));
                }
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.lock().unwrap();
                let mut input = context.input.lock().unwrap();
                match edge {
                    0 => input.reserved_top = size,
                    3 => input.reserved_bottom = size,
                    _ => return Err(protocol_error("invalid shell reserved edge")),
                }
                let reserved = (input.reserved_top, input.reserved_bottom);
                input.wm.relayout_all(output, reserved, now);
                sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_POSITION {
                let surface = reader.uint()?;
                let position = (reader.int()?, reader.int()?);
                if !matches!(
                    objects.get(&surface),
                    Some(Object::Surface {
                        role: Some(SurfaceRole::Shell(_)),
                        ..
                    })
                ) {
                    return Err(protocol_error(
                        "shell position target is not a shell surface",
                    ));
                }
                context.shell_positions.insert(surface, position);
                if let Some(snapshot) =
                    context.shared.lock().unwrap().iter_mut().find(|candidate| {
                        candidate.client_id == context.client_id && candidate.surface_id == surface
                    })
                {
                    snapshot.x = position.0;
                    snapshot.y = position.1;
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_LOGOUT {
                context.input.lock().unwrap().logout_requested = true;
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_LOCK {
                context.input.lock().unwrap().lock_requested = true;
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_OPEN_OVERVIEW {
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let mut surfaces = context.shared.lock().unwrap();
                let mut input = context.input.lock().unwrap();
                sync_surfaces_into_wm(&mut input, &surfaces);
                if input.overview.is_some() {
                    close_view(&mut input, &mut surfaces, None, output, Instant::now());
                } else if input.wm.is_phone() {
                    open_switcher(&mut input, &surfaces, output);
                } else {
                    open_overview(&mut input, &surfaces, output, Instant::now());
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SHOW_DESKTOP {
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.lock().unwrap();
                let mut input = context.input.lock().unwrap();
                sync_surfaces_into_wm(&mut input, &surfaces);
                let reserved = (input.reserved_top, input.reserved_bottom);
                input.wm.toggle_show_desktop(output, reserved, now);
                let next_focus = input.wm.focused();
                set_keyboard_focus(&mut input, next_focus);
                sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_READY {
                context.input.lock().unwrap().shell_ready = true;
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_WORKSPACE {
                let target = reader.uint()?.min(u32::from(wm::MAX_WORKSPACE)) as u8;
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.lock().unwrap();
                let mut input = context.input.lock().unwrap();
                sync_surfaces_into_wm(&mut input, &surfaces);
                let reserved = (input.reserved_top, input.reserved_bottom);
                if input.wm.set_workspace(target, output, reserved, now) {
                    input.active_workspace = input.wm.active_workspace();
                    input.pointer_focus = None;
                    let next_focus = input.wm.focused();
                    set_keyboard_focus(&mut input, next_focus);
                    sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                } else if !input.wm.is_phone() {
                    input.active_workspace = target;
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_ACTIVE_PANEL {
                let panel = reader.uint()?;
                let surface = reader.uint()?;
                if panel > protocol::PANEL_MODAL {
                    return Err(protocol_error("invalid crystal_shell_v1 panel"));
                }
                if surface != 0
                    && !matches!(
                        objects.get(&surface),
                        Some(Object::Surface {
                            role: Some(SurfaceRole::Shell(_)),
                            ..
                        })
                    )
                {
                    return Err(protocol_error("keyboard panel is not a shell surface"));
                }
                let mut input = context.input.lock().unwrap();
                input.active_panel = (panel != protocol::PANEL_CLOSE).then_some(panel);
                let grab = (surface != 0 && input.active_panel.is_some())
                    .then_some((context.client_id, surface));
                set_keyboard_grab(&mut input, grab);
                if input.active_panel.is_none() {
                    input.pointer_focus = None;
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_CLIPBOARD_PASTE {
                let entry_id = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
                let text = {
                    let mut clipboard = context.clipboard.lock().unwrap();
                    let found = clipboard.history.iter().position(|e| e.id == entry_id);
                    if let Some(pos) = found {
                        let entry = clipboard.history.remove(pos);
                        let text = Arc::clone(&entry.text);
                        clipboard.set_compositor_entry(&entry);
                        clipboard.history.insert(0, entry);
                        clipboard.history_generation = clipboard.history_generation.wrapping_add(1);
                        Some(text)
                    } else {
                        None
                    }
                };
                if text.is_some() {
                    let surfaces = context.shared.lock().unwrap();
                    let mut input = context.input.lock().unwrap();
                    input.active_panel = None;
                    input.pointer_focus = None;
                    set_keyboard_grab(&mut input, None);
                    if let Some((target_client, target_surface)) = input.keyboard_focus {
                        let terminal = surfaces
                            .iter()
                            .find(|s| {
                                s.client_id == target_client && s.surface_id == target_surface
                            })
                            .is_some_and(|s| is_terminal_app_id(&s.app_id));
                        let locked = input.locked_modifiers;
                        let depressed = if terminal {
                            (1 << 2) | (1 << 0) // Ctrl + Shift
                        } else {
                            1 << 2 // Ctrl
                        };
                        queue_input(
                            &mut input,
                            target_client,
                            RoutedInput::Modifiers {
                                depressed,
                                latched: 0,
                                locked,
                                group: 0,
                            },
                        );
                        queue_input(
                            &mut input,
                            target_client,
                            RoutedInput::Key {
                                key: 47,
                                pressed: true,
                            },
                        );
                        queue_input(
                            &mut input,
                            target_client,
                            RoutedInput::Key {
                                key: 47,
                                pressed: false,
                            },
                        );
                        queue_input(
                            &mut input,
                            target_client,
                            RoutedInput::Modifiers {
                                depressed: 0,
                                latched: 0,
                                locked,
                                group: 0,
                            },
                        );
                    }
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_CLIPBOARD_PIN {
                let entry_id = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
                let pinned = reader.uint()? != 0;
                let mut clipboard = context.clipboard.lock().unwrap();
                if let Some(entry) = clipboard.history.iter_mut().find(|e| e.id == entry_id) {
                    entry.pinned = pinned;
                    clipboard.history_generation = clipboard.history_generation.wrapping_add(1);
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_CLIPBOARD_DELETE {
                let entry_id = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
                let mut clipboard = context.clipboard.lock().unwrap();
                let before = clipboard.history.len();
                clipboard.history.retain(|e| e.id != entry_id);
                if clipboard.history.len() != before {
                    clipboard.history_generation = clipboard.history_generation.wrapping_add(1);
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_CLIPBOARD_CLEAR {
                let mut clipboard = context.clipboard.lock().unwrap();
                let before = clipboard.history.len();
                clipboard.history.retain(|e| e.pinned);
                if clipboard.history.len() != before {
                    clipboard.history_generation = clipboard.history_generation.wrapping_add(1);
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_LAYOUT_MODE {
                let Some(mode) = LayoutMode::from_u32(reader.uint()?) else {
                    return Err(protocol_error("invalid crystal_shell_v1 layout mode"));
                };
                let output = unpack_size(context.output_size.load(Ordering::Acquire));
                let now = Instant::now();
                let mut surfaces = context.shared.lock().unwrap();
                let mut input = context.input.lock().unwrap();
                sync_surfaces_into_wm(&mut input, &surfaces);
                let reserved = (input.reserved_top, input.reserved_bottom);
                if input.wm.set_layout_mode(mode, output, reserved, now) {
                    sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_PORTAL_INHIBIT {
                let inhibited = reader.uint()? != 0;
                context.input.lock().unwrap().portal_inhibited = inhibited;
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_SET_LOCK_INFO {
                let media = reader.string()?.chars().take(256).collect();
                let lines = reader.string()?.chars().take(1024).collect();
                context.input.lock().unwrap().lock_info = Some((media, lines));
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_REGISTER_SHORTCUT {
                let shortcut_id = reader.uint()?;
                let mods = reader.uint()?;
                let key = reader.uint()?;
                let mut input = context.input.lock().unwrap();
                input
                    .portal_shortcuts
                    .retain(|&(id, _, _)| id != shortcut_id);
                if input.portal_shortcuts.len() < 128 {
                    input.portal_shortcuts.push((shortcut_id, mods, key));
                }
                return Ok(());
            }
            if message.opcode == protocol::SHELL_REQ_UNREGISTER_SHORTCUT {
                let shortcut_id = reader.uint()?;
                let mut input = context.input.lock().unwrap();
                input
                    .portal_shortcuts
                    .retain(|&(id, _, _)| id != shortcut_id);
                input.active_portal_shortcuts.remove(&shortcut_id);
                return Ok(());
            }
            let client = u64::from(reader.uint()?) | (u64::from(reader.uint()?) << 32);
            let surface = reader.uint()?;
            let output = unpack_size(context.output_size.load(Ordering::Acquire));
            let now = Instant::now();
            let mut surfaces = context.shared.lock().unwrap();
            let Some(index) = surfaces
                .iter()
                .position(|window| window.client_id == client && window.surface_id == surface)
            else {
                return Err(protocol_error("shell action targets an unknown window"));
            };
            let mut input = context.input.lock().unwrap();
            sync_surfaces_into_wm(&mut input, &surfaces);
            let reserved = (input.reserved_top, input.reserved_bottom);
            let id = (client, surface);
            match message.opcode {
                protocol::SHELL_REQ_ACTIVATE => {
                    input.switcher = None;
                    let was_minimized = surfaces[index].minimized;
                    surfaces[index].minimized = false;
                    if let Some(w) = input.wm.window_mut(id) {
                        w.minimized = false;
                    }
                    let ws = surfaces[index].workspace;
                    let switched = input.wm.set_workspace(ws, output, reserved, now);
                    input.active_workspace = input.wm.active_workspace();
                    if was_minimized && !switched {
                        input.wm.relayout_workspace(ws, output, reserved, now, true);
                    }
                    input.wm.set_focused(Some(id));
                    let window = surfaces.remove(index);
                    surfaces.push(window);
                    set_keyboard_focus(&mut input, Some(id));
                    sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                }
                protocol::SHELL_REQ_MINIMIZE => {
                    surfaces[index].minimized = true;
                    if let Some(w) = input.wm.window_mut(id) {
                        w.minimized = true;
                    }
                    let ws = surfaces[index].workspace;
                    let active_ws = input.active_workspace;
                    input
                        .wm
                        .relayout_workspace(ws, output, reserved, now, ws == active_ws);
                    if input.keyboard_focus == Some(id) {
                        let next = input.wm.top_window(input.active_workspace);
                        input.wm.set_focused(next);
                        set_keyboard_focus(&mut input, next);
                    }
                    sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                }
                protocol::SHELL_REQ_CLOSE => {
                    queue_input(&mut input, client, RoutedInput::Close { surface });
                }
                protocol::SHELL_REQ_MOVE_TO_WORKSPACE => {
                    let target = reader.uint()?.min(u32::from(wm::MAX_WORKSPACE)) as u8;
                    if input
                        .wm
                        .move_to_workspace(id, target, output, reserved, now)
                    {
                        surfaces[index].workspace = target;
                        if input.keyboard_focus == Some(id) && target != input.active_workspace {
                            let next = input.wm.focused();
                            set_keyboard_focus(&mut input, next);
                        }
                        sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                    }
                }
                protocol::SHELL_REQ_SET_MAXIMIZED | protocol::SHELL_REQ_SET_FULLSCREEN => {
                    let value = reader.uint()? != 0;
                    if message.opcode == protocol::SHELL_REQ_SET_MAXIMIZED {
                        if input.wm.is_phone() {
                            return Ok(());
                        }
                        surfaces[index].maximized = value;
                        if let Some(w) = input.wm.window_mut(id) {
                            w.maximized = value;
                        }
                    } else {
                        surfaces[index].fullscreen = value;
                        if let Some(w) = input.wm.window_mut(id) {
                            w.fullscreen = value;
                        }
                    }
                    input.wm.relayout_workspace(
                        surfaces[index].workspace,
                        output,
                        reserved,
                        now,
                        false,
                    );
                    queue_input(
                        &mut input,
                        client,
                        RoutedInput::WindowState {
                            surface,
                            maximized: (message.opcode == protocol::SHELL_REQ_SET_MAXIMIZED)
                                .then_some(value),
                            fullscreen: (message.opcode == protocol::SHELL_REQ_SET_FULLSCREEN)
                                .then_some(value),
                        },
                    );
                }
                protocol::SHELL_REQ_SET_FLOATING => {
                    let value = reader.uint()? != 0;
                    if input
                        .wm
                        .set_window_floating(id, value, output, reserved, now)
                    {
                        sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                    }
                }
                protocol::SHELL_REQ_SET_ALWAYS_ON_TOP => {
                    let value = reader.uint()? != 0;
                    if input.wm.set_always_on_top(id, value) {
                        sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                    }
                }
                protocol::SHELL_REQ_SET_PIP => {
                    let value = reader.uint()? != 0;
                    if input.wm.set_pip(id, value, output, reserved, now) {
                        let max_state = input.wm.window(id).map(|w| w.maximized);
                        if let Some(max) = max_state {
                            queue_input(
                                &mut input,
                                client,
                                RoutedInput::WindowState {
                                    surface,
                                    maximized: Some(max),
                                    fullscreen: Some(false),
                                },
                            );
                        }
                        sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                    }
                }
                protocol::SHELL_REQ_SNAP_WINDOW => {
                    let zone = reader.uint()?;
                    if let Some(target) = SnapTarget::from_u32(zone) {
                        if input.wm.is_window_tiled(id) {
                            let _ = input
                                .wm
                                .set_window_floating(id, true, output, reserved, now);
                        }
                        if input.wm.snap_window(id, target, output, reserved, now) {
                            let max_state = input.wm.window(id).map(|w| w.maximized);
                            if let Some(max) = max_state {
                                queue_input(
                                    &mut input,
                                    client,
                                    RoutedInput::WindowState {
                                        surface,
                                        maximized: Some(max),
                                        fullscreen: None,
                                    },
                                );
                            }
                            sync_wm_to_surfaces_and_configure(&mut input, &mut surfaces);
                        }
                    }
                }
                _ => return Err(protocol_error("unsupported crystal_shell_v1 request")),
            }
        }
        Object::CrystalTheme { .. } => match message.opcode {
            protocol::THEME_REQ_DESTROY => {
                objects.remove(&message.sender_id);
                connection.unregister_interface(message.sender_id);
            }
            _ => return Err(protocol_error("invalid crystal_theme_v1 opcode")),
        },
        Object::CrystalCapture => match message.opcode {
            capture_wire::REQ_DESTROY => {
                objects.remove(&message.sender_id);
                connection.unregister_interface(message.sender_id);
            }
            capture_wire::REQ_CAPTURE => {
                let mut reader = Reader::new(&message.body);
                let id = reader.uint()?;
                let flags = reader.uint()?;
                let fd = message
                    .fds
                    .pop()
                    .ok_or_else(|| protocol_error("capture is missing its fd"))?;
                let mut input = context.input.lock().unwrap();
                if input.capture_requests.len() < 4 {
                    input.capture_requests.push_back(CaptureRequest {
                        client: context.client_id,
                        id,
                        flags,
                        fd,
                    });
                } else {
                    input
                        .capture_results
                        .push_back((context.client_id, id, 0, 0, 1));
                }
            }
            capture_wire::REQ_LIST_WINDOWS => {
                let windows: Vec<(i32, i32, u32, u32, String)> = {
                    let surfaces = context.shared.lock().unwrap();
                    let workspace = context.input.lock().unwrap().active_workspace;
                    surfaces
                        .iter()
                        .filter(|s| {
                            s.kind == SurfaceKind::Application
                                && !s.minimized
                                && s.workspace == workspace
                                && s.width > 0
                                && s.height > 0
                        })
                        .take(64)
                        .map(|s| (s.x, s.y, s.width, s.height, s.title.clone()))
                        .collect()
                };
                let scale = context.output_scale_120.load(Ordering::Acquire);
                for (x, y, width, height, title) in windows {
                    connection.send(
                        message.sender_id,
                        capture_wire::EVT_WINDOW,
                        Arguments::new()
                            .int(x)
                            .int(y)
                            .uint(width)
                            .uint(height)
                            .string(truncate_utf8(&title, 256)),
                    )?;
                }
                connection.send(
                    message.sender_id,
                    capture_wire::EVT_WINDOWS_DONE,
                    Arguments::new().uint(scale),
                )?;
            }
            _ => return Err(protocol_error("invalid crystal_capture_v1 opcode")),
        },
        Object::CrystalGlass => match message.opcode {
            protocol::GLASS_REQ_SET_REGIONS => {
                let mut reader = Reader::new(&message.body);
                let surface = reader.uint()?;
                let raw = reader.array()?;
                let regions = GlassRegion::decode_slice(raw)
                    .ok_or_else(|| protocol_error("invalid crystal_glass_v1 region array"))?;
                let Some(Object::Surface {
                    glass_regions,
                    glass_dirty,
                    ..
                }) = objects.get_mut(&surface)
                else {
                    return Err(protocol_error("glass region target is not a surface"));
                };
                *glass_regions = regions;
                *glass_dirty = true;
            }
            protocol::GLASS_REQ_DESTROY => {
                objects.remove(&message.sender_id);
                connection.unregister_interface(message.sender_id);
            }
            _ => return Err(protocol_error("invalid crystal_glass_v1 opcode")),
        },
        Object::LinuxDmabuf { .. }
        | Object::DmabufParams { .. }
        | Object::DmabufFeedback { .. }
        | Object::DmabufBuffer(_) => dispatch_dmabuf(connection, objects, message, context)?,
        Object::ColorManager
        | Object::ColorOutput
        | Object::ColorSurface { .. }
        | Object::ColorFeedback { .. }
        | Object::ColorParams(_)
        | Object::ImageDescription { .. } => {
            color_management::dispatch(connection, objects, &message, context)?;
        }
        Object::TextInputManager
        | Object::TextInput(_)
        | Object::InputMethodManager
        | Object::InputMethod(_)
        | Object::InputPopup { .. }
        | Object::InputMethodGrab { .. }
        | Object::VirtualKeyboardManager
        | Object::VirtualKeyboard { .. } => {
            input_method::dispatch(connection, objects, message, context)?;
        }
        Object::FractionalScaleManager
        | Object::FractionalScale { .. }
        | Object::SinglePixelBufferManager
        | Object::CursorShapeManager { .. }
        | Object::CursorShapeDevice { .. }
        | Object::XdgActivation
        | Object::XdgActivationToken { .. }
        | Object::PrimarySelectionManager
        | Object::PrimarySelectionSource { .. }
        | Object::PrimarySelectionDevice
        | Object::PrimarySelectionOffer { .. }
        | Object::IdleInhibitManager
        | Object::IdleInhibitor { .. }
        | Object::RelativePointerManager
        | Object::RelativePointer
        | Object::PointerConstraints
        | Object::LockedPointer { .. }
        | Object::ConfinedPointer { .. }
        | Object::KeyboardShortcutsInhibitManager
        | Object::KeyboardShortcutsInhibitor { .. }
        | Object::LinuxDrmSyncobjManager
        | Object::SyncobjSurface { .. }
        | Object::SyncobjTimeline(_)
        | Object::SecurityContextManager
        | Object::SecurityContext { .. } => {
            dispatch_extension(connection, objects, message, context)?;
        }
    }
    // Wayland requires wl_display.delete_id for every client-allocated object
    // ID destroyed by a client request so libwayland-client can recycle IDs.
    if sender_id < 0xff00_0000 && !objects.contains_key(&sender_id) {
        connection.unregister_interface(sender_id);
        connection.send(1, 1, Arguments::new().uint(sender_id))?;
    }
    Ok(())
}

fn cursor_shape_from_protocol(shape: u32) -> CursorShape {
    match shape {
        // e_resize, w_resize, ew_resize, col_resize
        18 | 25 | 26 | 30 => CursorShape::ResizeHorizontal,
        // n_resize, s_resize, ns_resize, row_resize
        19 | 22 | 27 | 31 => CursorShape::ResizeVertical,
        // nw_resize, se_resize, nwse_resize
        21 | 23 | 29 => CursorShape::ResizeDiagonalDown,
        // ne_resize, sw_resize, nesw_resize
        20 | 24 | 28 => CursorShape::ResizeDiagonalUp,
        _ => CursorShape::Arrow,
    }
}

fn dispatch_extension(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get(&id), message.opcode) {
        // wp_fractional_scale_manager_v1
        (Some(Object::FractionalScaleManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::FractionalScaleManager), 1) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("fractional scale target is not a surface"));
            }
            if objects.values().any(|obj| {
                matches!(obj, Object::FractionalScale { surface: existing } if *existing == surface)
            }) {
                return Err(protocol_error("surface already has a fractional scale"));
            }
            objects.insert(new_id, Object::FractionalScale { surface });
            connection.register_interface(new_id, "wp_fractional_scale_v1");
            // Denominator is 120 per wp_fractional_scale_v1 spec (120 = 1.0x).
            let scale_120 = context.output_scale_120.load(Ordering::Acquire);
            connection.send(new_id, 0, Arguments::new().uint(scale_120))?;
        }
        (Some(Object::FractionalScale { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }

        // wp_single_pixel_buffer_manager_v1
        (Some(Object::SinglePixelBufferManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::SinglePixelBufferManager), 1) => {
            let new_id = reader.uint()?;
            let r = reader.uint()?;
            let g = reader.uint()?;
            let b = reader.uint()?;
            let a = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            let a8 = a >> 24;
            let r8 = r >> 24;
            let g8 = g >> 24;
            let b8 = b >> 24;
            let pixel = (a8 << 24) | (r8 << 16) | (g8 << 8) | b8;
            objects.insert(
                new_id,
                Object::SinglePixelBuffer {
                    pixel,
                    argb: a8 < 255,
                },
            );
            connection.register_interface(new_id, "wl_buffer");
        }

        // wp_cursor_shape_manager_v1 & wp_cursor_shape_device_v1
        (Some(Object::CursorShapeManager { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::CursorShapeManager { version }), 1) => {
            let version = *version;
            let new_id = reader.uint()?;
            let pointer = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&pointer), Some(Object::Pointer { .. })) {
                return Err(protocol_error("cursor shape target is not a wl_pointer"));
            }
            objects.insert(new_id, Object::CursorShapeDevice { version });
            connection.register_interface(new_id, "wp_cursor_shape_device_v1");
        }
        (Some(Object::CursorShapeManager { version }), 2) => {
            // get_tablet_tool_v2: no tablet tool exists, create an inert device.
            let version = *version;
            let new_id = reader.uint()?;
            let _tablet_tool = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            objects.insert(new_id, Object::CursorShapeDevice { version });
            connection.register_interface(new_id, "wp_cursor_shape_device_v1");
        }
        (Some(Object::CursorShapeDevice { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::CursorShapeDevice { version }), 1) => {
            let max_shape = if *version >= 2 { 36 } else { 34 };
            let _serial = reader.uint()?;
            let shape = reader.uint()?;
            if !(1..=max_shape).contains(&shape) {
                return Err(protocol_error("invalid cursor shape"));
            }
            let mapped = cursor_shape_from_protocol(shape);
            let mut hub = context.input.lock().unwrap();
            if hub
                .pointer_focus
                .is_some_and(|(focus_client, _)| focus_client == context.client_id)
            {
                hub.client_cursor_shape = Some((context.client_id, mapped));
            }
        }

        // xdg_activation_v1 & xdg_activation_token_v1
        (Some(Object::XdgActivation), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::XdgActivation), 1) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            objects.insert(
                new_id,
                Object::XdgActivationToken {
                    committed: false,
                    app_id: None,
                    surface: None,
                    serial: None,
                },
            );
            connection.register_interface(new_id, "xdg_activation_token_v1");
        }
        (Some(Object::XdgActivation), 2) => {
            let token = reader.string()?.to_owned();
            let surface = reader.uint()?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("activation target is not a wl_surface"));
            }
            let output = unpack_size(context.output_size.load(Ordering::Acquire));
            let now = Instant::now();
            let mut surfaces = context.shared.lock().unwrap();
            let mut hub = context.input.lock().unwrap();
            if hub.activation_tokens.remove(&token) {
                let target = (context.client_id, surface);
                if hub.wm.window(target).is_some() {
                    let reserved = (hub.reserved_top, hub.reserved_bottom);
                    if let Some(w) = hub.wm.window_mut(target) {
                        w.minimized = false;
                        let ws = w.workspace;
                        if ws != hub.active_workspace {
                            hub.wm.set_workspace(ws, output, reserved, now);
                            hub.active_workspace = hub.wm.active_workspace();
                        }
                    }
                    if let Some(snapshot) = surfaces
                        .iter_mut()
                        .find(|s| s.client_id == target.0 && s.surface_id == target.1)
                    {
                        snapshot.minimized = false;
                    }
                    hub.wm.set_focused(Some(target));
                    set_keyboard_focus(&mut hub, Some(target));
                    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
                }
            }
        }
        (Some(Object::XdgActivationToken { .. }), 0) => {
            let serial = reader.uint()?;
            let seat = reader.uint()?;
            if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                return Err(protocol_error("activation token seat is invalid"));
            }
            if let Some(Object::XdgActivationToken {
                committed,
                serial: slot,
                ..
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error("activation token already used"));
                }
                *slot = Some(serial);
            }
        }
        (Some(Object::XdgActivationToken { .. }), 1) => {
            let app_id = reader.string()?.to_owned();
            if let Some(Object::XdgActivationToken {
                committed,
                app_id: slot,
                ..
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error("activation token already used"));
                }
                *slot = Some(app_id);
            }
        }
        (Some(Object::XdgActivationToken { .. }), 2) => {
            let surface = reader.uint()?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("activation token surface is invalid"));
            }
            if let Some(Object::XdgActivationToken {
                committed,
                surface: slot,
                ..
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error("activation token already used"));
                }
                *slot = Some(surface);
            }
        }
        (Some(Object::XdgActivationToken { .. }), 3) => {
            if let Some(Object::XdgActivationToken { committed, .. }) = objects.get_mut(&id) {
                if *committed {
                    return Err(protocol_error("activation token already used"));
                }
                *committed = true;
            }
            let token = {
                let mut hub = context.input.lock().unwrap();
                hub.next_activation_token = hub.next_activation_token.wrapping_add(1).max(1);
                let token = format!(
                    "crystal-act-{}-{}",
                    context.client_id, hub.next_activation_token
                );
                if hub.activation_tokens.len() >= 128 {
                    hub.activation_tokens.clear();
                }
                hub.activation_tokens.insert(token.clone());
                token
            };
            connection.send(id, 0, Arguments::new().string(&token))?;
        }
        (Some(Object::XdgActivationToken { .. }), 4) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }

        // zwp_primary_selection_device_manager_v1 & friends
        (Some(Object::PrimarySelectionManager), 0) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            objects.insert(
                new_id,
                Object::PrimarySelectionSource {
                    mime_types: Vec::new(),
                    used: false,
                },
            );
            connection.register_interface(new_id, "zwp_primary_selection_source_v1");
        }
        (Some(Object::PrimarySelectionManager), 1) => {
            let new_id = reader.uint()?;
            let seat = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                return Err(protocol_error("primary selection seat is invalid"));
            }
            objects.insert(new_id, Object::PrimarySelectionDevice);
            connection.register_interface(new_id, "zwp_primary_selection_device_v1");
            let focused = {
                let hub = context.input.lock().unwrap();
                hub.keyboard_grab
                    .or(hub.keyboard_focus)
                    .is_some_and(|(client, _)| client == context.client_id)
            };
            let mut clipboard = context.clipboard.lock().unwrap();
            clipboard.primary_devices.insert(context.client_id);
            if focused && clipboard.primary_selection.is_some() {
                let selection = clipboard.primary_selection.clone();
                clipboard
                    .queues
                    .entry(context.client_id)
                    .or_default()
                    .push_back(ClipboardEvent::PrimarySelection(selection));
            }
        }
        (Some(Object::PrimarySelectionManager), 2) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::PrimarySelectionSource { .. }), 0) => {
            let mime_type = reader.string()?.to_owned();
            if let Some(Object::PrimarySelectionSource { mime_types, .. }) = objects.get_mut(&id) {
                if mime_type.is_empty() || mime_type.len() > 256 || mime_types.len() >= 64 {
                    return Err(protocol_error("invalid primary selection MIME type"));
                }
                if !mime_types.iter().any(|existing| existing == &mime_type) {
                    mime_types.push(mime_type);
                }
            }
        }
        (Some(Object::PrimarySelectionSource { .. }), 1) => {
            objects.remove(&id);
            connection.unregister_interface(id);
            let mut clipboard = context.clipboard.lock().unwrap();
            clipboard.clear_primary_selection(context.client_id, Some(id));
        }
        (Some(Object::PrimarySelectionDevice), 0) => {
            let source = reader.uint()?;
            let _serial = reader.uint()?;
            let selection = if source == 0 {
                None
            } else {
                let Some(Object::PrimarySelectionSource { mime_types, used }) =
                    objects.get_mut(&source)
                else {
                    return Err(protocol_error("primary selection source is invalid"));
                };
                if *used {
                    return Err(protocol_error("primary selection source already used"));
                }
                *used = true;
                if mime_types.is_empty() {
                    None
                } else {
                    Some(SelectionDescriptor {
                        client: context.client_id,
                        source,
                        mime_types: mime_types.clone(),
                        actions: 0,
                        compositor_text: None,
                        compositor_bytes: None,
                    })
                }
            };
            let mut clipboard = context.clipboard.lock().unwrap();
            if let Some(previous) = clipboard.primary_selection.as_ref()
                && selection.as_ref().is_none_or(|next| {
                    next.client != previous.client || next.source != previous.source
                })
            {
                let previous = previous.clone();
                clipboard
                    .queues
                    .entry(previous.client)
                    .or_default()
                    .push_back(ClipboardEvent::PrimaryCancelled {
                        source: previous.source,
                    });
            }
            clipboard.primary_selection = selection.clone();
            let focused_client = {
                let hub = context.input.lock().unwrap();
                hub.keyboard_grab
                    .or(hub.keyboard_focus)
                    .map(|(client, _)| client)
            };
            if let Some(peer) = focused_client
                && clipboard.primary_devices.contains(&peer)
            {
                clipboard
                    .queues
                    .entry(peer)
                    .or_default()
                    .push_back(ClipboardEvent::PrimarySelection(selection.clone()));
            }
        }
        (Some(Object::PrimarySelectionDevice), 1) => {
            objects.remove(&id);
            connection.unregister_interface(id);
            if !objects
                .values()
                .any(|obj| matches!(obj, Object::PrimarySelectionDevice))
            {
                context
                    .clipboard
                    .lock()
                    .unwrap()
                    .primary_devices
                    .remove(&context.client_id);
            }
        }
        (Some(Object::PrimarySelectionOffer { .. }), 0) => {
            let mime_type = reader.string()?.to_owned();
            let fd = message
                .fds
                .pop()
                .ok_or_else(|| protocol_error("primary selection receive missing fd"))?;
            if let Some(Object::PrimarySelectionOffer {
                source_client,
                source,
                mime_types,
            }) = objects.get(&id)
                && mime_types.iter().any(|existing| existing == &mime_type)
            {
                let mut clipboard = context.clipboard.lock().unwrap();
                clipboard
                    .queues
                    .entry(*source_client)
                    .or_default()
                    .push_back(ClipboardEvent::PrimarySend {
                        source: *source,
                        mime_type,
                        fd,
                    });
            }
        }
        (Some(Object::PrimarySelectionOffer { .. }), 1) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }

        // wp_security_context_manager_v1 & wp_security_context_v1
        (Some(Object::SecurityContextManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::SecurityContextManager), 1) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if message.fds.len() < 2 {
                return Err(protocol_error(
                    "wp_security_context_manager_v1.create_listener requires listen_fd and close_fd",
                ));
            }
            let listen_fd = message.fds.remove(0);
            let close_fd = message.fds.remove(0);
            objects.insert(
                new_id,
                Object::SecurityContext {
                    listen_fd: Some(listen_fd),
                    close_fd: Some(close_fd),
                    context: SecurityContext::default(),
                    committed: false,
                },
            );
            connection.register_interface(new_id, "wp_security_context_v1");
        }
        (Some(Object::SecurityContext { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::SecurityContext { .. }), 1..=3) => {
            let value = reader.string()?.to_owned();
            if let Some(Object::SecurityContext {
                context: sec,
                committed,
                ..
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error("wp_security_context_v1 already committed"));
                }
                let slot = match message.opcode {
                    1 => &mut sec.sandbox_engine,
                    2 => &mut sec.app_id,
                    _ => &mut sec.instance_id,
                };
                if slot.is_some() {
                    return Err(protocol_error(
                        "wp_security_context_v1 metadata already set",
                    ));
                }
                *slot = Some(value);
            }
        }
        (Some(Object::SecurityContext { .. }), 4) => {
            let (listen_fd, close_fd, sec_ctx) = if let Some(Object::SecurityContext {
                listen_fd,
                close_fd,
                context: sec,
                committed,
            }) = objects.get_mut(&id)
            {
                if *committed {
                    return Err(protocol_error("wp_security_context_v1 already committed"));
                }
                *committed = true;
                (
                    listen_fd
                        .take()
                        .ok_or_else(|| protocol_error("missing listen_fd"))?,
                    close_fd
                        .take()
                        .ok_or_else(|| protocol_error("missing close_fd"))?,
                    sec.clone(),
                )
            } else {
                return Err(protocol_error("missing security context object"));
            };
            let listener = crystal_sys::net::listener_from_fd(listen_fd)
                .map_err(|e| protocol_error(&format!("invalid listen_fd: {e}")))?;
            let shared_state = context
                .shared_state
                .clone()
                .ok_or_else(|| protocol_error("security context listener unavailable"))?;
            std::thread::Builder::new()
                .name("crystal-sec-ctx".into())
                .spawn(move || {
                    run_security_context_listener(listener, close_fd, sec_ctx, shared_state);
                })
                .map_err(|e| protocol_error(&format!("cannot spawn security listener: {e}")))?;
        }

        // zwp_idle_inhibit_manager_v1 & zwp_idle_inhibitor_v1
        (Some(Object::IdleInhibitManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::IdleInhibitManager), 1) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("idle inhibitor target is not a surface"));
            }
            objects.insert(new_id, Object::IdleInhibitor { _surface: surface });
            connection.register_interface(new_id, "zwp_idle_inhibitor_v1");
            context.input.lock().unwrap().idle_inhibitors.push((
                context.client_id,
                new_id,
                surface,
            ));
        }
        (Some(Object::IdleInhibitor { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
            context
                .input
                .lock()
                .unwrap()
                .idle_inhibitors
                .retain(|&(c, obj, _)| !(c == context.client_id && obj == id));
        }

        // zwp_relative_pointer_manager_v1 & zwp_relative_pointer_v1
        (Some(Object::RelativePointerManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::RelativePointerManager), 1) => {
            let new_id = reader.uint()?;
            let pointer = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&pointer), Some(Object::Pointer { .. })) {
                return Err(protocol_error(
                    "relative pointer target is not a wl_pointer",
                ));
            }
            objects.insert(new_id, Object::RelativePointer);
            connection.register_interface(new_id, "zwp_relative_pointer_v1");
        }
        (Some(Object::RelativePointer), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }

        // zwp_pointer_constraints_v1 & locked/confined pointer
        (Some(Object::PointerConstraints), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::PointerConstraints), 1 | 2) => {
            let is_lock = message.opcode == 1;
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            let pointer = reader.uint()?;
            let region = reader.uint()?;
            let lifetime = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("pointer constraint target is not a surface"));
            }
            if !matches!(objects.get(&pointer), Some(Object::Pointer { .. })) {
                return Err(protocol_error("pointer constraint pointer is invalid"));
            }
            if region != 0 && !matches!(objects.get(&region), Some(Object::Region { .. })) {
                return Err(protocol_error("pointer constraint region is invalid"));
            }
            if lifetime != 1 && lifetime != 2 {
                return Err(protocol_error("invalid pointer constraint lifetime"));
            }
            let already = objects.values().any(|obj| {
                matches!(
                    obj,
                    Object::LockedPointer { surface: s, .. }
                        | Object::ConfinedPointer { surface: s, .. }
                        if *s == surface
                )
            });
            if already {
                return Err(protocol_error("surface already has a pointer constraint"));
            }
            let mut hub = context.input.lock().unwrap();
            let active = hub.pointer_focus == Some((context.client_id, surface));
            if is_lock {
                if active {
                    hub.pointer_lock = Some((context.client_id, surface));
                }
                drop(hub);
                objects.insert(
                    new_id,
                    Object::LockedPointer {
                        surface,
                        lifetime,
                        active,
                    },
                );
                connection.register_interface(new_id, "zwp_locked_pointer_v1");
                if active {
                    connection.send(new_id, 0, Arguments::new())?;
                }
            } else {
                drop(hub);
                objects.insert(
                    new_id,
                    Object::ConfinedPointer {
                        surface,
                        lifetime,
                        active,
                    },
                );
                connection.register_interface(new_id, "zwp_confined_pointer_v1");
                if active {
                    connection.send(new_id, 0, Arguments::new())?;
                }
            }
        }
        (Some(Object::LockedPointer { surface, .. }), 0) => {
            let surface = *surface;
            objects.remove(&id);
            connection.unregister_interface(id);
            let mut hub = context.input.lock().unwrap();
            if hub.pointer_lock == Some((context.client_id, surface)) {
                hub.pointer_lock = None;
            }
        }
        (Some(Object::LockedPointer { .. }), 1) => {
            let _x = reader.int()?;
            let _y = reader.int()?;
        }
        (Some(Object::LockedPointer { .. }), 2) => {
            let region = reader.uint()?;
            if region != 0 && !matches!(objects.get(&region), Some(Object::Region { .. })) {
                return Err(protocol_error("locked pointer region is invalid"));
            }
        }
        (Some(Object::ConfinedPointer { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::ConfinedPointer { .. }), 1) => {
            let region = reader.uint()?;
            if region != 0 && !matches!(objects.get(&region), Some(Object::Region { .. })) {
                return Err(protocol_error("confined pointer region is invalid"));
            }
        }

        // zwp_keyboard_shortcuts_inhibit_manager_v1 & inhibitor
        (Some(Object::KeyboardShortcutsInhibitManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::KeyboardShortcutsInhibitManager), 1) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            let seat = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("shortcut inhibitor target is not a surface"));
            }
            if !matches!(objects.get(&seat), Some(Object::Seat { .. })) {
                return Err(protocol_error("shortcut inhibitor seat is invalid"));
            }
            if objects.values().any(|obj| {
                matches!(obj, Object::KeyboardShortcutsInhibitor { surface: s } if *s == surface)
            }) {
                return Err(protocol_error("shortcuts already inhibited for surface"));
            }
            objects.insert(new_id, Object::KeyboardShortcutsInhibitor { surface });
            connection.register_interface(new_id, "zwp_keyboard_shortcuts_inhibitor_v1");
            context
                .input
                .lock()
                .unwrap()
                .shortcut_inhibitors
                .insert((context.client_id, surface));
            connection.send(new_id, 0, Arguments::new())?;
        }
        (Some(Object::KeyboardShortcutsInhibitor { surface }), 0) => {
            let surface = *surface;
            objects.remove(&id);
            connection.unregister_interface(id);
            context
                .input
                .lock()
                .unwrap()
                .shortcut_inhibitors
                .remove(&(context.client_id, surface));
        }

        // wp_linux_drm_syncobj_manager_v1, surface, timeline
        (Some(Object::LinuxDrmSyncobjManager), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::LinuxDrmSyncobjManager), 1) => {
            let new_id = reader.uint()?;
            let surface = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("syncobj surface target is not a surface"));
            }
            if objects.values().any(
                |obj| matches!(obj, Object::SyncobjSurface { surface: s, .. } if *s == surface),
            ) {
                return Err(protocol_error("surface already has a syncobj surface"));
            }
            objects.insert(
                new_id,
                Object::SyncobjSurface {
                    surface,
                    acquire: None,
                    release: None,
                },
            );
            connection.register_interface(new_id, "wp_linux_drm_syncobj_surface_v1");
        }
        (Some(Object::LinuxDrmSyncobjManager), 2) => {
            let new_id = reader.uint()?;
            ensure_new_id(objects, new_id)?;
            let fd = message
                .fds
                .pop()
                .ok_or_else(|| protocol_error("syncobj timeline missing fd"))?;
            let device = context
                .gpu
                .dmabuf
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|s| s.syncobj.clone())
                .ok_or_else(|| protocol_error("DRM syncobj is not enabled"))?;
            let timeline = device
                .import_timeline(fd.as_fd())
                .map_err(|_| protocol_error("invalid DRM syncobj timeline fd"))?;
            objects.insert(new_id, Object::SyncobjTimeline(Arc::new(timeline)));
            connection.register_interface(new_id, "wp_linux_drm_syncobj_timeline_v1");
        }
        (Some(Object::SyncobjSurface { .. }), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::SyncobjSurface { .. }), 1 | 2) => {
            let is_acquire = message.opcode == 1;
            let timeline_id = reader.uint()?;
            let point_hi = reader.uint()?;
            let point_lo = reader.uint()?;
            let point = (u64::from(point_hi) << 32) | u64::from(point_lo);
            let Some(Object::SyncobjTimeline(timeline)) = objects.get(&timeline_id) else {
                return Err(protocol_error("syncobj point timeline is invalid"));
            };
            let timeline = Arc::clone(timeline);
            if let Some(Object::SyncobjSurface {
                acquire, release, ..
            }) = objects.get_mut(&id)
            {
                if is_acquire {
                    *acquire = Some((timeline_id, timeline, point));
                } else {
                    *release = Some((timeline_id, timeline, point));
                }
            }
        }
        (Some(Object::SyncobjTimeline(_)), 0) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }

        _ => return Err(protocol_error("invalid extension protocol opcode")),
    }
    Ok(())
}

/// `zwp_linux_dmabuf_v1`, its params and feedback objects, and the
/// `wl_buffer`s made from them.
fn dispatch_dmabuf(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match (objects.get_mut(&id), message.opcode) {
        (
            Some(
                Object::LinuxDmabuf { .. }
                | Object::DmabufParams { .. }
                | Object::DmabufFeedback { .. }
                | Object::DmabufBuffer(_),
            ),
            0,
        ) => {
            objects.remove(&id);
            connection.unregister_interface(id);
        }
        (Some(Object::LinuxDmabuf { .. }), 1) => {
            let params = read_new_id(&message.body, objects)?;
            objects.insert(
                params,
                Object::DmabufParams {
                    planes: Vec::new(),
                    used: false,
                },
            );
            connection.register_interface(params, "zwp_linux_buffer_params_v1");
            connection.register_fd_event(params, 1, 1);
        }
        (Some(Object::LinuxDmabuf { version }), 2 | 3) if *version >= 4 => {
            let feedback = reader.uint()?;
            let surface = if message.opcode == 3 {
                let surface = reader.uint()?;
                if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                    return Err(protocol_error("dma-buf feedback target is not a surface"));
                }
                Some(surface)
            } else {
                None
            };
            ensure_new_id(objects, feedback)?;
            let scanout = surface.is_some_and(|surface| shown_fullscreen(context, surface));
            objects.insert(feedback, Object::DmabufFeedback { surface, scanout });
            connection.register_interface(feedback, "zwp_linux_dmabuf_feedback_v1");
            send_dmabuf_feedback(connection, feedback, scanout, context)?;
        }
        (Some(Object::DmabufParams { planes, used }), 1) => {
            let fd = message
                .fds
                .pop()
                .ok_or_else(|| protocol_error("dma-buf plane missing fd"))?;
            let index = reader.uint()?;
            let offset = reader.uint()?;
            let stride = reader.uint()?;
            let modifier = (u64::from(reader.uint()?) << 32) | u64::from(reader.uint()?);
            if *used {
                return Err(protocol_error("dma-buf params already used"));
            }
            // Crystal takes single-plane RGB formats only.
            if index != 0 {
                return Err(protocol_error("dma-buf plane index out of bounds"));
            }
            if !planes.is_empty() {
                return Err(protocol_error("dma-buf plane already set"));
            }
            planes.push(DmabufPlane {
                fd,
                offset,
                stride,
                modifier,
            });
        }
        (Some(Object::DmabufParams { planes, used }), 2 | 3) => {
            let immediate = message.opcode == 3;
            let buffer = if immediate {
                Some(reader.uint()?)
            } else {
                None
            };
            let width = reader.int()?;
            let height = reader.int()?;
            let format = reader.uint()?;
            let flags = reader.uint()?;
            if std::mem::replace(used, true) {
                return Err(protocol_error("dma-buf params already used"));
            }
            let planes = std::mem::take(planes);
            let support = context.gpu.dmabuf.lock().unwrap().clone();
            let made = support
                .ok_or("dma-buf import is not enabled")
                .and_then(|support| client_dmabuf(&support, planes, width, height, format, flags));
            match (made, buffer) {
                (Ok(dmabuf), Some(buffer)) => {
                    ensure_new_id(objects, buffer)?;
                    objects.insert(buffer, Object::DmabufBuffer(Arc::new(dmabuf)));
                    connection.register_interface(buffer, "wl_buffer");
                }
                (Ok(dmabuf), None) => {
                    let buffer = context.next_server_id;
                    context.next_server_id += 1;
                    objects.insert(buffer, Object::DmabufBuffer(Arc::new(dmabuf)));
                    connection.register_interface(buffer, "wl_buffer");
                    connection.send(id, 0, Arguments::new().new_id(buffer))?;
                }
                (Err(reason), Some(_)) => return Err(protocol_error(reason)),
                (Err(_), None) => connection.send(id, 1, Arguments::new())?,
            }
        }
        _ => return Err(protocol_error("invalid dma-buf opcode")),
    }
    Ok(())
}

/// Checks a client's dma-buf description against what the renderer
/// imports. The GPU checks the layout again when it imports the buffer.
fn client_dmabuf(
    support: &DmabufSupport,
    mut planes: Vec<DmabufPlane>,
    width: i32,
    height: i32,
    fourcc: u32,
    flags: u32,
) -> Result<ClientBuffer, &'static str> {
    let Some(plane) = planes.pop().filter(|_| planes.is_empty()) else {
        return Err("dma-buf needs exactly one plane");
    };
    let format =
        crystal_sys::gpu::Format::from_fourcc(fourcc).ok_or("unsupported dma-buf format")?;
    if !support.supports(fourcc, plane.modifier) {
        return Err("unsupported dma-buf format and modifier");
    }
    if !(1..=MAX_DMABUF_EXTENT).contains(&width) || !(1..=MAX_DMABUF_EXTENT).contains(&height) {
        return Err("invalid dma-buf size");
    }
    // Y-invert, interlaced, and bottom-first buffers are not drawn.
    if flags != 0 {
        return Err("unsupported dma-buf flags");
    }
    let (width, height) = (width as u32, height as u32);
    if plane.stride < width * 4 {
        return Err("dma-buf stride too small");
    }
    let mut file = File::from(plane.fd);
    let size =
        io::Seek::seek(&mut file, io::SeekFrom::End(0)).map_err(|_| "dma-buf has no size")?;
    let needed = u64::from(plane.offset) + u64::from(plane.stride) * u64::from(height);
    if size < needed {
        return Err("dma-buf smaller than its layout");
    }
    Ok(ClientBuffer::new(crystal_sys::gpu::Dmabuf {
        width,
        height,
        format,
        modifier: plane.modifier,
        planes: vec![crystal_sys::gpu::DmabufPlane {
            fd: OwnedFd::from(file),
            offset: plane.offset,
            stride: plane.stride,
        }],
    }))
}

/// The surface is a fullscreen window.
fn shown_fullscreen(context: &ClientContext<'_>, surface: u32) -> bool {
    context.shared.lock().unwrap().iter().any(|snapshot| {
        (snapshot.client_id, snapshot.surface_id) == (context.client_id, surface)
            && snapshot.kind == SurfaceKind::Application
            && snapshot.fullscreen
    })
}

/// Tells windows that became fullscreen, or stopped being so, which buffers
/// suit them now.
fn send_pending_dmabuf_feedback(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    let mut changed = Vec::new();
    for (&id, object) in objects.iter_mut() {
        if let Object::DmabufFeedback {
            surface: Some(surface),
            scanout,
        } = object
        {
            let wanted = shown_fullscreen(context, *surface);
            if std::mem::replace(scanout, wanted) != wanted {
                changed.push((id, wanted));
            }
        }
    }
    let scans_out = |support: &Arc<DmabufSupport>| !support.scanout.is_empty();
    if changed.is_empty()
        || !context
            .gpu
            .dmabuf
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(scans_out)
    {
        return Ok(());
    }
    for (id, scanout) in changed {
        send_dmabuf_feedback(connection, id, scanout, context)?;
    }
    Ok(())
}

/// Feedback tranches: what the display scans out first, when `scanout`,
/// then every format and modifier; all on the main device.
fn send_dmabuf_feedback(
    connection: &mut Connection,
    feedback: u32,
    scanout: bool,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    const FLAG_SCANOUT: u32 = 1;
    let support = context.gpu.dmabuf.lock().unwrap().clone();
    let Some(support) = support else {
        return Err(protocol_error("dma-buf import is not enabled"));
    };
    let size = (support.formats.len() * 16) as u32;
    connection.send_fd(
        feedback,
        1,
        Arguments::new().uint(size),
        support.table.as_fd(),
    )?;
    let device = support.main_device.to_ne_bytes();
    connection.send(feedback, 2, Arguments::new().array(&device))?;
    let all: Vec<u16> = (0..support.formats.len() as u16).collect();
    let preferred = (scanout && !support.scanout.is_empty())
        .then_some((support.scanout.as_slice(), FLAG_SCANOUT));
    for (indices, flags) in preferred.into_iter().chain([(all.as_slice(), 0)]) {
        let indices: Vec<u8> = indices
            .iter()
            .flat_map(|index| index.to_ne_bytes())
            .collect();
        connection.send(feedback, 4, Arguments::new().array(&device))?;
        connection.send(feedback, 5, Arguments::new().array(&indices))?;
        connection.send(feedback, 6, Arguments::new().uint(flags))?;
        connection.send(feedback, 3, Arguments::new())?;
    }
    connection.send(feedback, 0, Arguments::new())
}

/// Takes `surface` off the screen (null attach, or its role object was
/// destroyed): its window leaves the layout and its dma-buf is retired.
fn unmap_surface(context: &mut ClientContext<'_>, surface: u32) {
    let output = unpack_size(context.output_size.load(Ordering::Acquire));
    let now = Instant::now();
    let mut surfaces = context.shared.lock().unwrap();
    let mut hub = context.input.lock().unwrap();
    surfaces.retain(|snapshot| {
        snapshot.client_id != context.client_id || snapshot.surface_id != surface
    });
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    if hub
        .wm
        .remove_window((context.client_id, surface), output, reserved, now)
    {
        if hub.keyboard_focus == Some((context.client_id, surface)) {
            let next = hub.wm.focused();
            set_keyboard_focus(&mut hub, next);
        }
        sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
    }
    drop((hub, surfaces));
    with_a11y(context, |a11y, client| {
        a11y.window_gone(client, surface, true);
    });
    retire_dmabuf(context, surface, None);
    // An unmapped toplevel is detached from a toplevel drag.
    let mut clipboard = context.clipboard.lock().unwrap();
    if let Some(drag) = clipboard.drag.as_mut()
        && drag.origin_client == context.client_id
        && drag
            .toplevel
            .is_some_and(|dragged| dragged.surface == surface)
    {
        drag.toplevel = None;
    }
}

/// The `wl_surface` of an `xdg_toplevel`.
fn toplevel_surface(objects: &HashMap<u32, Object>, toplevel: u32) -> Option<u32> {
    match objects.get(&toplevel) {
        Some(Object::XdgToplevel { xdg_surface, .. }) => xdg_role_surface(objects, *xdg_surface),
        _ => None,
    }
}

/// The `xdg_toplevel` behind an `xdg_surface`, if it has that role.
fn xdg_toplevel_of(objects: &HashMap<u32, Object>, xdg_surface: u32) -> Option<u32> {
    match objects.get(&xdg_surface) {
        Some(Object::XdgSurface { toplevel, .. }) => *toplevel,
        _ => None,
    }
}

/// The surface of the toplevel `toplevel` is transient for, and whether it
/// is a modal dialog.
fn transient_of(objects: &HashMap<u32, Object>, toplevel: u32) -> (Option<u32>, bool) {
    match objects.get(&toplevel) {
        Some(Object::XdgToplevel { parent, modal, .. }) => {
            let parent = parent.and_then(|parent| toplevel_surface(objects, parent));
            (parent, *modal && parent.is_some())
        }
        _ => (None, false),
    }
}

/// Applies `toplevel`'s parent and modal state to its window, if mapped.
fn sync_transient(objects: &HashMap<u32, Object>, context: &ClientContext<'_>, toplevel: u32) {
    let Some(surface) = toplevel_surface(objects, toplevel) else {
        return;
    };
    let (parent, modal) = transient_of(objects, toplevel);
    let id = (context.client_id, surface);
    let mut surfaces = context.shared.lock().unwrap();
    let mut hub = context.input.lock().unwrap();
    let parent = parent.map(|parent| (context.client_id, parent));
    if !hub.wm.set_transient(id, parent, modal) {
        return;
    }
    let output = unpack_size(context.output_size.load(Ordering::Acquire));
    let reserved = (hub.reserved_top, hub.reserved_bottom);
    if let Some(workspace) = hub.wm.window(id).map(|w| w.workspace) {
        hub.wm
            .relayout_workspace(workspace, output, reserved, Instant::now(), false);
    }
    // A new modal dialog takes the focus from its parent.
    if modal && hub.wm.focused() == parent {
        hub.wm.set_focused(parent);
        let focus = hub.wm.focused();
        set_keyboard_focus(&mut hub, focus);
    }
    sync_wm_to_surfaces_and_configure(&mut hub, &mut surfaces);
}

fn surface_mapped(context: &ClientContext<'_>, surface: u32) -> bool {
    context
        .shared
        .lock()
        .unwrap()
        .iter()
        .any(|snapshot| snapshot.client_id == context.client_id && snapshot.surface_id == surface)
}

/// The client's drag with data source `source` has not ended (no drop or
/// cancellation yet).
fn drag_in_progress(context: &ClientContext<'_>, source: u32) -> bool {
    context
        .clipboard
        .lock()
        .unwrap()
        .drag
        .as_ref()
        .is_some_and(|drag| {
            !drag.dropped
                && drag.source.as_ref().is_some_and(|drag_source| {
                    drag_source.client == context.client_id && drag_source.source == source
                })
        })
}

/// Resolves an `xdg_toplevel_icon_v1` when it is assigned (its buffers are
/// immutable from then on): the buffer that best fits
/// [`TOPLEVEL_ICON_PIXELS`] is read once and shrunk. `None` for an empty
/// icon, which resets the toplevel to its default icon.
fn load_toplevel_icon(
    objects: &HashMap<u32, Object>,
    name: Option<String>,
    buffers: &[(u32, i32)],
) -> io::Result<Option<Arc<WindowIcon>>> {
    let mut best: Option<&Buffer> = None;
    for (buffer, _) in buffers {
        let Some(Object::Buffer(buffer)) = objects.get(buffer) else {
            return Err(protocol_error("toplevel icon buffer was destroyed"));
        };
        // The smallest buffer at least the wanted size, else the largest.
        let better = best.is_none_or(|current| {
            let wanted = TOPLEVEL_ICON_PIXELS;
            match (current.width >= wanted, buffer.width >= wanted) {
                (true, true) => buffer.width < current.width,
                (false, false) => buffer.width > current.width,
                (current_fits, _) => !current_fits,
            }
        });
        if better {
            best = Some(buffer);
        }
    }
    if name.is_none() && best.is_none() {
        return Ok(None);
    }
    let (size, pixels, titlebar) = match best {
        Some(buffer) => {
            let side = buffer.width as usize;
            let mut source = vec![0u32; side * side];
            read_buffer_rows(buffer, &mut source, (side, (0, 0)), 0..side, 0..side)?;
            if !buffer.argb {
                for pixel in &mut source {
                    *pixel |= 0xff00_0000;
                }
            }
            let size = buffer.width.min(TOPLEVEL_ICON_PIXELS);
            let pixels = if size == buffer.width {
                source.clone()
            } else {
                crystal_renderer::downscale_argb_box(
                    &source,
                    buffer.width,
                    buffer.width,
                    size,
                    size,
                )
            };
            let titlebar = crystal_renderer::downscale_argb_box(
                &source,
                buffer.width,
                buffer.width,
                TITLEBAR_ICON_PIXELS,
                TITLEBAR_ICON_PIXELS,
            );
            (size, Arc::from(pixels), Some(Arc::from(titlebar)))
        }
        None => (0, Arc::from(Vec::new()), None),
    };
    Ok(Some(Arc::new(WindowIcon {
        name,
        size,
        pixels,
        titlebar,
    })))
}

/// A committed toplevel icon change: kept for later buffer commits and
/// shown at once if the window is mapped.
fn apply_toplevel_icon(
    context: &mut ClientContext<'_>,
    surface: u32,
    icon: Option<Arc<WindowIcon>>,
) {
    match &icon {
        Some(icon) => context.toplevel_icons.insert(surface, Arc::clone(icon)),
        None => context.toplevel_icons.remove(&surface),
    };
    if let Some(snapshot) =
        context.shared.lock().unwrap().iter_mut().find(|snapshot| {
            snapshot.client_id == context.client_id && snapshot.surface_id == surface
        })
    {
        snapshot.icon = icon;
    }
}

/// `xdg_toplevel.move` / `resize`: a client-drawn title bar or border
/// was pressed, so start the same drag Crystal's own decorations start.
/// `edges` uses the protocol's bits (top 1, bottom 2, left 4, right 8).
fn begin_client_drag(context: &ClientContext<'_>, surface: u32, resize: bool, edges: u32) {
    let id = (context.client_id, surface);
    let surfaces = context.shared.lock().unwrap();
    let mut hub = context.input.lock().unwrap();
    let Some(window) = surfaces
        .iter()
        .find(|s| s.client_id == id.0 && s.surface_id == id.1)
    else {
        return;
    };
    if hub.wm.is_phone() || window.fullscreen {
        return;
    }
    let (px, py) = (hub.pointer_x, hub.pointer_y);
    let tiled = hub.wm.is_window_tiled(id);
    if resize {
        if tiled || window.maximized {
            return;
        }
        let start = content_rect(window);
        begin_resize(&mut hub, id, (px, py), start, ResizeEdges::from_xdg(edges));
    } else if tiled {
        hub.swap_dragging = Some(id);
    } else {
        hub.dragging = Some(MoveDrag {
            client: id.0,
            surface: id.1,
            offset_x: px - f64::from(window.x),
            offset_y: py - f64::from(window.y),
            start_x: px,
            start_y: py,
            moved: false,
            snap_target: None,
        });
    }
    // The drag owns the pointer until the button is released.
    update_pointer_focus(&mut hub, None);
}

/// Moves the toplevel attached to a drag so its content starts at
/// `position`, as an interactive move would. A tiled window floats first.
fn move_dragged_toplevel(
    hub: &mut InputHub,
    surfaces: &mut [SurfaceSnapshot],
    id: (u64, u32),
    position: (i32, i32),
    (output, reserved): ((u32, u32), (u32, u32)),
) {
    if hub.wm.is_phone() {
        return;
    }
    if hub.wm.is_window_tiled(id)
        && hub
            .wm
            .set_window_floating(id, true, output, reserved, Instant::now())
    {
        sync_wm_to_surfaces_and_configure(hub, surfaces);
    }
    let Some(window) = surfaces
        .iter_mut()
        .find(|window| (window.client_id, window.surface_id) == id)
    else {
        return;
    };
    if window.maximized || window.fullscreen {
        return;
    }
    (window.x, window.y) = position;
    let frame = frame_of(content_rect(window), false, false, window.client_decorated);
    if let Some(w) = hub.wm.window_mut(id) {
        w.float_frame = frame;
        w.target_frame = frame;
        w.snapped = None;
    }
    follow_anchors(surfaces);
}

/// A window's frame for its content rectangle: client-decorated windows
/// have no Crystal title bar or border, so the two are the same.
fn frame_of(content: Rect, maximized: bool, fullscreen: bool, client_decorated: bool) -> Rect {
    if client_decorated {
        content
    } else {
        DecorationLayout::frame_for_content(
            content,
            WindowState {
                maximized,
                fullscreen,
                ..WindowState::FLOATING
            },
        )
    }
}

/// The `wl_surface` behind an xdg role object (toplevel or popup).
fn xdg_role_surface(objects: &HashMap<u32, Object>, xdg_surface: u32) -> Option<u32> {
    match objects.get(&xdg_surface) {
        Some(Object::XdgSurface { surface, .. }) => Some(*surface),
        _ => None,
    }
}

/// Called after `surface` stops showing its dma-buf (a new buffer, a null
/// attach, or destruction): the buffer goes back to the client once the
/// compositor no longer reads it, signaling its explicit-sync release timeline
/// point if one was attached.
fn retire_dmabuf(
    context: &mut ClientContext<'_>,
    surface: u32,
    next: Option<(u32, Option<SyncobjRelease>)>,
) {
    let next_id = next.as_ref().map(|(id, _)| *id);
    let previous = match next {
        Some(entry) => context.current_dmabufs.insert(surface, entry),
        None => context.current_dmabufs.remove(&surface),
    };
    if let Some(buffer) = next_id {
        // Showing a buffer again cancels its pending implicit wl_buffer.release
        // (explicit-sync release timeline points must still be signaled).
        context
            .pending_releases
            .retain(|(id, _, syncobj)| syncobj.is_some() || *id != buffer);
    }
    if let Some((prev_id, prev_release)) = previous
        && (Some(prev_id) != next_id || prev_release.is_some())
    {
        let generation = context.gpu.replaced.fetch_add(1, Ordering::AcqRel) + 1;
        let release_buf = if Some(prev_id) == next_id { 0 } else { prev_id };
        context
            .pending_releases
            .push((release_buf, generation, prev_release));
    }
}

fn configure_window(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    toplevel: u32,
    xdg_surface: u32,
    maximized: bool,
    fullscreen: bool,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let surface = match objects.get(&xdg_surface) {
        Some(Object::XdgSurface { surface, .. }) => *surface,
        _ => return Err(protocol_error("toplevel lost its xdg_surface")),
    };
    let packed = context.output_size.load(Ordering::Acquire);
    let width = (packed >> 32) as i32;
    let height = packed as u32 as i32;
    let (is_phone, area) = {
        let input = context.input.lock().unwrap();
        (
            input.wm.is_phone(),
            wm::work_area(
                (width as u32, height as u32),
                (input.reserved_top, input.reserved_bottom),
            ),
        )
    };
    let effective_maximized = maximized && !is_phone;
    // Client-decorated windows draw their own title bar.
    let title_bar = if context.server_decorated.contains(&toplevel) {
        Theme::TITLEBAR_HEIGHT
    } else {
        0
    };
    let mut states = Vec::new();
    if effective_maximized {
        states.extend(1u32.to_ne_bytes());
    }
    if fullscreen {
        states.extend(2u32.to_ne_bytes());
    }
    states.extend(4u32.to_ne_bytes());
    let phone = wm::phone_area((width as u32, height as u32));
    let (configured_width, configured_height) = if fullscreen {
        (width, height)
    } else if is_phone {
        (phone.width as i32, phone.height as i32)
    } else if effective_maximized {
        (
            area.width as i32,
            area.height.saturating_sub(title_bar) as i32,
        )
    } else {
        (0, 0)
    };
    connection.send(
        toplevel,
        0,
        Arguments::new()
            .int(configured_width)
            .int(configured_height)
            .array(&states),
    )?;
    let serial = next_serial(context);
    let Some(Object::XdgSurface {
        configure_serial, ..
    }) = objects.get_mut(&xdg_surface)
    else {
        return Err(protocol_error("toplevel lost configure target"));
    };
    *configure_serial = Some(serial);
    connection.send(xdg_surface, 0, Arguments::new().uint(serial))?;
    let mut surfaces = context.shared.lock().unwrap();
    let mut input = context.input.lock().unwrap();
    let key = (context.client_id, surface);
    if let Some(w) = input.wm.window_mut(key) {
        if !is_phone {
            w.maximized = effective_maximized;
        }
        w.fullscreen = fullscreen;
        let ws = w.workspace;
        let reserved = (input.reserved_top, input.reserved_bottom);
        input.wm.relayout_workspace(
            ws,
            (width as u32, height as u32),
            reserved,
            Instant::now(),
            false,
        );
    }
    if let Some(window) = surfaces
        .iter_mut()
        .find(|window| window.client_id == context.client_id && window.surface_id == surface)
    {
        if !is_phone {
            window.maximized = effective_maximized;
        }
        window.fullscreen = fullscreen;
        if is_phone {
            (window.x, window.y) = if fullscreen {
                (0, 0)
            } else {
                (phone.x, phone.y)
            };
        } else if effective_maximized || fullscreen {
            input
                .restore_positions
                .entry(key)
                .or_insert((window.x, window.y));
            (window.x, window.y) = if fullscreen {
                (0, 0)
            } else {
                (area.x, area.y + title_bar as i32)
            };
        } else if let Some((x, y)) = input.restore_positions.remove(&key) {
            window.x = x;
            window.y = y;
        }
    }
    follow_anchors(&mut surfaces);
    Ok(())
}

fn unpack_size(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, packed as u32)
}

/// Content size a new toplevel is first configured with: a comfortable
/// share of the work area, capped so large screens do not get huge windows.
/// There is no top bar; the taskbar's 64px reserve is assumed even before
/// the shell has announced it.
pub fn initial_window_size(output: (u32, u32), reserved: (u32, u32)) -> (u32, u32) {
    let reserved = (reserved.0, reserved.1.max(Theme::TASKBAR_RESERVE));
    let area = wm::work_area(output, reserved);
    let width = (area.width * 62 / 100).clamp(1, 1100).min(area.width);
    let height = (area.height * 74 / 100)
        .saturating_sub(Theme::TITLEBAR_HEIGHT)
        .clamp(1, 760);
    (width, height)
}

fn configured_size_for_new_window(
    wm: &WindowManager,
    output: (u32, u32),
    reserved: (u32, u32),
    client_decorated: bool,
) -> (u32, u32) {
    if wm.is_phone() {
        let area = wm::phone_area(output);
        return (area.width, area.height);
    }
    let float_size = initial_window_size(output, reserved);
    match wm.layout_mode() {
        LayoutMode::Floating => float_size,
        LayoutMode::Tiling => {
            let frame = wm.next_window_frame(output, reserved, float_size);
            if client_decorated {
                return (frame.width, frame.height);
            }
            let content = DecorationLayout::content_for_frame(frame, WindowState::FLOATING);
            (content.width, content.height)
        }
    }
}

/// Where a dialog of `size` opens: centred over its parent's content
/// `parent`, kept inside `area` with its title bar showing.
fn centred_over(parent: Rect, size: (u32, u32), area: Rect, client_decorated: bool) -> (i32, i32) {
    let titlebar = if client_decorated {
        0
    } else {
        Theme::TITLEBAR_HEIGHT as i32
    };
    let x = parent.x + (parent.width as i32 - size.0 as i32) / 2;
    let y = parent.y + (parent.height as i32 - size.1 as i32) / 2;
    let max_x = area.x + area.width as i32 - size.0 as i32;
    let max_y = area.y + area.height as i32 - size.1 as i32;
    (
        x.min(max_x).max(area.x),
        y.min(max_y).max(area.y + titlebar),
    )
}

/// Centres a new window's frame in `area`, cascading later windows.
fn centered_position(area: Rect, size: (u32, u32), index: i32) -> (i32, i32) {
    let cascade = (index.rem_euclid(6)) * 28;
    let frame_height = size.1 + Theme::TITLEBAR_HEIGHT;
    let x = area.x + (area.width as i32 - size.0 as i32) / 2 + cascade;
    let y = area.y + (area.height as i32 - frame_height as i32) / 2 + cascade;
    (x.max(area.x), y.max(area.y) + Theme::TITLEBAR_HEIGHT as i32)
}

/// The output in `parent`'s coordinates (from its window geometry): the
/// area a popup of it must stay in. `None` when the parent is not placed.
fn popup_bounds(
    objects: &HashMap<u32, Object>,
    context: &ClientContext<'_>,
    parent: Option<u32>,
) -> Option<Rect> {
    let surface = xdg_role_surface(objects, parent?)?;
    let (x, y) = context
        .shared
        .lock()
        .unwrap()
        .iter()
        .find(|candidate| {
            candidate.client_id == context.client_id && candidate.surface_id == surface
        })
        .map(|parent| (parent.x, parent.y))?;
    let (width, height) = unpack_size(context.output_size.load(Ordering::Acquire));
    Some(Rect {
        x: -x,
        y: -y,
        width,
        height,
    })
}

/// An `xdg_positioner` anchor or gravity as edges on each axis: `-1` left
/// or top, `0` centre, `1` right or bottom.
fn positioner_edges(value: u32) -> (i32, i32) {
    match value {
        1 => (0, -1),
        2 => (0, 1),
        3 => (-1, 0),
        4 => (1, 0),
        5 => (-1, -1),
        6 => (-1, 1),
        7 => (1, -1),
        8 => (1, 1),
        _ => (0, 0),
    }
}

/// One axis of a popup: where it starts and how long it is.
struct PopupAxis {
    /// The anchor rectangle's start and length.
    rect: (i32, i32),
    anchor: i32,
    gravity: i32,
    size: i32,
    offset: i32,
    /// The allowed `[start, end)`, when known.
    bounds: Option<(i32, i32)>,
    flip: bool,
    slide: bool,
    resize: bool,
}

impl PopupAxis {
    fn place(&self, anchor: i32, gravity: i32, offset: i32) -> i32 {
        let (start, length) = self.rect;
        let point = match anchor {
            -1 => start,
            0 => start.saturating_add(length / 2),
            _ => start.saturating_add(length),
        };
        match gravity {
            -1 => point.saturating_sub(self.size),
            0 => point.saturating_sub(self.size / 2),
            _ => point,
        }
        .saturating_add(offset)
    }

    /// Applies the positioner's constraint adjustments, in the protocol's
    /// order: flip, then slide, then resize.
    fn solve(&self) -> (i32, i32) {
        let mut position = self.place(self.anchor, self.gravity, self.offset);
        let mut size = self.size;
        let Some((low, high)) = self.bounds else {
            return (position, size);
        };
        let fits =
            |position: i32, size: i32| position >= low && position.saturating_add(size) <= high;
        if fits(position, size) {
            return (position, size);
        }
        if self.flip {
            let flipped = self.place(-self.anchor, -self.gravity, -self.offset);
            if fits(flipped, size) {
                return (flipped, size);
            }
        }
        if self.slide {
            if position.saturating_add(size) > high {
                position = high.saturating_sub(size);
            }
            // When it cannot fit, the start stays visible.
            position = position.max(low);
        }
        if self.resize {
            let start = position.max(low);
            let end = position.saturating_add(size).min(high);
            if end > start {
                (position, size) = (start, end - start);
            }
        }
        (position, size)
    }
}

/// Popup `(x, y, width, height)` from its positioner, kept inside `bounds`
/// (the output, in the same coordinates) as far as the client's
/// constraint adjustments allow. Every value is the client's, so the sums
/// saturate instead of overflowing.
fn popup_geometry(positioner: &PositionerState, bounds: Option<Rect>) -> (i32, i32, i32, i32) {
    let (width, height) = positioner.size.unwrap_or((1, 1));
    let (rect_x, rect_y, rect_width, rect_height) = positioner.anchor_rect.unwrap_or((0, 0, 1, 1));
    let anchor = positioner_edges(positioner.anchor);
    let gravity = positioner_edges(positioner.gravity);
    let adjust = positioner.constraint_adjustment;
    let span = |start: i32, length: u32| (start, start.saturating_add(length as i32));
    let (x, width) = PopupAxis {
        rect: (rect_x, rect_width),
        anchor: anchor.0,
        gravity: gravity.0,
        size: width,
        offset: positioner.offset.0,
        bounds: bounds.map(|b| span(b.x, b.width)),
        flip: adjust & 4 != 0,
        slide: adjust & 1 != 0,
        resize: adjust & 16 != 0,
    }
    .solve();
    let (y, height) = PopupAxis {
        rect: (rect_y, rect_height),
        anchor: anchor.1,
        gravity: gravity.1,
        size: height,
        offset: positioner.offset.1,
        bounds: bounds.map(|b| span(b.y, b.height)),
        flip: adjust & 8 != 0,
        slide: adjust & 2 != 0,
        resize: adjust & 32 != 0,
    }
    .solve();
    (x, y, width, height)
}

/// Damage coordinates beyond any supported buffer are clamped here.
const MAX_DAMAGE_EXTENT: i32 = 16_384;

fn union_damage(a: Rect, b: Rect) -> Rect {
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

/// Reads rows `rows` of `buffer` (columns `columns`) from the client's pool
/// into `pixels` (`buffer.width` wide). Positioned reads only: peer memory is
/// never mapped.
/// Reads `rows` × `columns` of the `width`-wide crop of `buffer` that
/// starts at `origin` into `pixels`.
fn read_buffer_rows(
    buffer: &Buffer,
    pixels: &mut [u32],
    (width, origin): (usize, (usize, usize)),
    rows: std::ops::Range<usize>,
    columns: std::ops::Range<usize>,
) -> io::Result<()> {
    let mut row = vec![0u8; columns.len() * 4];
    for y in rows {
        buffer.file.read_exact_at(
            &mut row,
            (buffer.offset + (y + origin.1) * buffer.stride + (columns.start + origin.0) * 4)
                as u64,
        )?;
        let destination = &mut pixels[y * width + columns.start..y * width + columns.end];
        for (pixel, bytes) in destination.iter_mut().zip(row.as_chunks::<4>().0) {
            *pixel = u32::from_ne_bytes(*bytes);
        }
    }
    Ok(())
}

/// Pixels and damage history of a committed buffer kept whole: `full` is
/// the cropped buffer. Without `shm` (a dma-buf) only the damage is kept.
fn read_whole(
    shm: Option<&Buffer>,
    read_shape: (usize, (usize, usize)),
    full: Rect,
    damaged: Option<Rect>,
    previous: Option<(Arc<[u32]>, DamageHistory)>,
) -> io::Result<(Arc<[u32]>, DamageHistory)> {
    let (width, height) = (full.width, full.height);
    Ok(match (shm, previous, damaged) {
        // The GPU renderer reads a dma-buf itself; only the damage is kept.
        (None, previous, damaged) => {
            let history = match (previous, damaged) {
                (Some((_, history)), Some(rect)) => history.after(rect),
                (Some((_, history)), None) => history,
                (None, _) => DamageHistory::default().after(full),
            };
            (Arc::from([]), history)
        }
        (Some(buffer), Some((old, history)), Some(rect)) => {
            debug_assert!(buffer.size >= width as usize * height as usize * 4);
            let mut pixels: Arc<[u32]> = Arc::from(&old[..]);
            drop(old);
            let target = Arc::get_mut(&mut pixels).expect("freshly copied pixels are unique");
            read_buffer_rows(
                buffer,
                target,
                read_shape,
                rect.y as usize..(rect.y as usize + rect.height as usize),
                rect.x as usize..(rect.x as usize + rect.width as usize),
            )?;
            (pixels, history.after(rect))
        }
        // A commit without damage changes nothing visible.
        (Some(_), Some((old, history)), None) => (old, history),
        (Some(buffer), None, _) => {
            let mut pixels: Arc<[u32]> = vec![0u32; width as usize * height as usize].into();
            let target = Arc::get_mut(&mut pixels).expect("new pixels are unique");
            read_buffer_rows(
                buffer,
                target,
                read_shape,
                0..height as usize,
                0..width as usize,
            )?;
            (pixels, DamageHistory::default().after(full))
        }
    })
}

/// Rows scanned at a time while finding a trimmed buffer's drawn part.
const TRIM_SCAN_ROWS: usize = 32;

/// Like [`read_whole`], but keeps only the bounding box of the buffer's
/// non-transparent pixels (in `full`'s coordinates, returned alongside):
/// everything outside it is transparent. Damage that draws outside the box
/// grows it; damage that clears one of its edges shrinks it (from the kept
/// pixels, without reading the client again). No full-size copy is made.
fn read_trimmed(
    buffer: &Buffer,
    read_shape: (usize, (usize, usize)),
    full: Rect,
    damaged: Option<Rect>,
    previous: Option<(Arc<[u32]>, DamageHistory, Rect)>,
) -> io::Result<(Arc<[u32]>, DamageHistory, Rect)> {
    let (_, origin) = read_shape;
    let (old, history, bounds) = match (previous, damaged) {
        (Some(previous), None) => return Ok(previous),
        (Some(previous), Some(rect)) if rect != full => previous,
        (previous, _) => {
            let history = previous.map(|(_, history, _)| history).unwrap_or_default();
            let (pixels, bounds) = read_drawn(buffer, read_shape, full)?;
            return Ok((pixels, history.after(local_rect(bounds)), bounds));
        }
    };
    let rect = damaged.expect("matched above");
    let mut damage = vec![0u32; rect.width as usize * rect.height as usize];
    read_buffer_rows(
        buffer,
        &mut damage,
        (
            rect.width as usize,
            (origin.0 + rect.x as usize, origin.1 + rect.y as usize),
        ),
        0..rect.height as usize,
        0..rect.width as usize,
    )?;
    let drawn = drawn_bounds(&damage, rect.width as usize, 0).map(|inner| Rect {
        x: rect.x + inner.x,
        y: rect.y + inner.y,
        ..inner
    });
    let grown = drawn.map_or(bounds, |drawn| union_damage(bounds, drawn));
    let Some(inside) = rect.intersect(grown) else {
        return Ok((old, history, bounds));
    };
    let mut pixels: Arc<[u32]> = if grown == bounds {
        Arc::from(&old[..])
    } else {
        // Place the old box inside the larger one.
        let mut pixels = vec![0u32; grown.width as usize * grown.height as usize];
        copy_rect(&old, bounds, &mut pixels, grown, bounds);
        pixels.into()
    };
    drop(old);
    let target = Arc::get_mut(&mut pixels).expect("freshly copied pixels are unique");
    copy_rect(&damage, rect, target, grown, inside);
    drop(damage);
    let (pixels, kept) = if edges_drawn(&pixels, grown) {
        (pixels, grown)
    } else {
        crop_to_drawn(&pixels, grown)
    };
    let changed = if kept == bounds {
        Rect {
            x: inside.x - kept.x,
            y: inside.y - kept.y,
            ..inside
        }
    } else {
        local_rect(kept)
    };
    Ok((pixels, history.after(changed), kept))
}

/// `rect` moved to the origin.
fn local_rect(rect: Rect) -> Rect {
    Rect { x: 0, y: 0, ..rect }
}

/// Whether each edge row and column of `pixels` (covering `bounds`) has a
/// drawn pixel, so the box is still tight.
fn edges_drawn(pixels: &[u32], bounds: Rect) -> bool {
    let (width, height) = (bounds.width as usize, bounds.height as usize);
    let row = |y: usize| pixels[y * width..(y + 1) * width].iter().any(|&p| p != 0);
    let column = |x: usize| (0..height).any(|y| pixels[y * width + x] != 0);
    row(0) && row(height - 1) && column(0) && column(width - 1)
}

/// The drawn part of `pixels` (covering `bounds`) and its box; one
/// transparent pixel at the box's corner when nothing is drawn.
fn crop_to_drawn(pixels: &[u32], bounds: Rect) -> (Arc<[u32]>, Rect) {
    let Some(inner) = drawn_bounds(pixels, bounds.width as usize, 0) else {
        let empty = Rect {
            width: 1,
            height: 1,
            ..bounds
        };
        return (Arc::from([0u32]), empty);
    };
    let tight = Rect {
        x: bounds.x + inner.x,
        y: bounds.y + inner.y,
        ..inner
    };
    let mut cropped = vec![0u32; tight.width as usize * tight.height as usize];
    copy_rect(pixels, bounds, &mut cropped, tight, tight);
    (cropped.into(), tight)
}

/// Copies the part `area` of `from` (covering `from_rect`) into `to`
/// (covering `to_rect`); all three are in the same coordinates.
fn copy_rect(from: &[u32], from_rect: Rect, to: &mut [u32], to_rect: Rect, area: Rect) {
    let width = area.width as usize;
    for row in 0..area.height as usize {
        let y = area.y as usize + row;
        let source =
            (y - from_rect.y as usize) * from_rect.width as usize + (area.x - from_rect.x) as usize;
        let target =
            (y - to_rect.y as usize) * to_rect.width as usize + (area.x - to_rect.x) as usize;
        to[target..target + width].copy_from_slice(&from[source..source + width]);
    }
}

/// Finds the drawn part of the cropped buffer `full` and reads just that.
/// A buffer with nothing drawn keeps one transparent pixel.
fn read_drawn(
    buffer: &Buffer,
    (_, origin): (usize, (usize, usize)),
    full: Rect,
) -> io::Result<(Arc<[u32]>, Rect)> {
    let width = full.width as usize;
    let mut strip = vec![0u32; width * TRIM_SCAN_ROWS.min(full.height as usize)];
    let mut found: Option<Rect> = None;
    let mut top = 0;
    while top < full.height as usize {
        let rows = TRIM_SCAN_ROWS.min(full.height as usize - top);
        let strip = &mut strip[..width * rows];
        read_buffer_rows(
            buffer,
            strip,
            (width, (origin.0, origin.1 + top)),
            0..rows,
            0..width,
        )?;
        if let Some(drawn) = drawn_bounds(strip, width, top as i32) {
            found = Some(found.map_or(drawn, |found| union_damage(found, drawn)));
        }
        top += rows;
    }
    drop(strip);
    let Some(bounds) = found else {
        let empty = Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        return Ok((Arc::from([0u32]), empty));
    };
    let mut pixels: Arc<[u32]> = vec![0u32; bounds.width as usize * bounds.height as usize].into();
    let target = Arc::get_mut(&mut pixels).expect("new pixels are unique");
    read_buffer_rows(
        buffer,
        target,
        (
            bounds.width as usize,
            (origin.0 + bounds.x as usize, origin.1 + bounds.y as usize),
        ),
        0..bounds.height as usize,
        0..bounds.width as usize,
    )?;
    Ok((pixels, bounds))
}

/// The bounding box of the non-zero pixels of `pixels` (`width` wide),
/// shifted down by `top` rows.
fn drawn_bounds(pixels: &[u32], width: usize, top: i32) -> Option<Rect> {
    let (mut left, mut right) = (usize::MAX, 0);
    let (mut first, mut last) = (None, 0);
    for (y, row) in pixels.chunks_exact(width.max(1)).enumerate() {
        let Some(start) = row.iter().position(|&pixel| pixel != 0) else {
            continue;
        };
        let end = row.iter().rposition(|&pixel| pixel != 0).unwrap_or(start);
        left = left.min(start);
        right = right.max(end + 1);
        first.get_or_insert(y);
        last = y;
    }
    let first = first?;
    Some(Rect {
        x: left as i32,
        y: top + first as i32,
        width: (right - left) as u32,
        height: (last - first + 1) as u32,
    })
}

/// Reads an SHM buffer through a `wp_viewport` source rectangle and destination
/// size, then crops to `crop` (the surface's window geometry).
fn read_viewport_shm(
    buffer: &Buffer,
    src_fixed: (i32, i32, i32, i32),
    surface_size: (u32, u32),
    crop: Rect,
) -> io::Result<Arc<[u32]>> {
    let raw_w = buffer.width as usize;
    let raw_h = buffer.height as usize;
    let mut raw = vec![0u32; raw_w * raw_h];
    read_buffer_rows(buffer, &mut raw, (raw_w, (0, 0)), 0..raw_h, 0..raw_w)?;
    let (sx, sy, sw, sh) = (
        f64::from(src_fixed.0) / 256.0,
        f64::from(src_fixed.1) / 256.0,
        f64::from(src_fixed.2) / 256.0,
        f64::from(src_fixed.3) / 256.0,
    );
    let dst_w = crop.width as usize;
    let dst_h = crop.height as usize;
    let surf_w = f64::from(surface_size.0.max(1));
    let surf_h = f64::from(surface_size.1.max(1));
    let mut out = vec![0u32; dst_w * dst_h];
    for dy in 0..dst_h {
        let fy = (f64::from(crop.y + dy as i32) + 0.5) / surf_h;
        let by = (sy + fy * sh).floor().clamp(0.0, (raw_h - 1) as f64) as usize;
        let src_row = &raw[by * raw_w..(by + 1) * raw_w];
        let dst_row = &mut out[dy * dst_w..(dy + 1) * dst_w];
        for (dx, slot) in dst_row.iter_mut().enumerate() {
            let fx = (f64::from(crop.x + dx as i32) + 0.5) / surf_w;
            let bx = (sx + fx * sw).floor().clamp(0.0, (raw_w - 1) as f64) as usize;
            *slot = src_row[bx];
        }
    }
    Ok(Arc::from(out))
}

/// `wl_surface.commit`: applies the pending state of `surface_id`.
fn commit_surface(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    surface_id: u32,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    // A new frame: the app may report one more tree change.
    context.a11y.changed.remove(&surface_id);
    let Some(Object::Surface {
        attached,
        role,
        frame_callbacks,
        glass_regions,
        glass_dirty,
        buffer_scale,
        pending_buffer_scale,
        damage,
        surface_damage,
    }) = objects.get_mut(&surface_id)
    else {
        return Err(protocol_error("commit of an unknown surface"));
    };
    *buffer_scale = (*pending_buffer_scale).max(1);
    let committed_buffer_scale = *buffer_scale;
    let buffer_change = attached.take();
    let committed_damage = damage.take();
    let committed_surface_damage = surface_damage.take();
    let surface_role = *role;
    let callbacks = std::mem::take(frame_callbacks);
    let regions: Arc<[GlassRegion]> = Arc::from(glass_regions.as_slice());
    let dirty_glass = std::mem::take(glass_dirty);
    if let Some(SurfaceRole::Xdg(xdg)) = surface_role
        && !matches!(objects.get(&xdg), Some(Object::XdgSurface { .. }))
    {
        return Err(protocol_error("invalid surface role"));
    }
    let mut syncobj_acquire = None;
    let mut syncobj_release = None;
    for object in objects.values_mut() {
        if let Object::SyncobjSurface {
            surface,
            acquire,
            release,
        } = object
            && *surface == surface_id
        {
            syncobj_acquire = acquire.take();
            syncobj_release = release.take();
        }
    }
    let explicit_sync = match (syncobj_acquire, syncobj_release) {
        (None, None) => None,
        (Some(_), None) => {
            return Err(protocol_error(
                "syncobj acquire point without release point",
            ));
        }
        (None, Some(_)) => {
            return Err(protocol_error(
                "syncobj release point without acquire point",
            ));
        }
        (Some((acq_id, acq_tl, acq_pt)), Some((rel_id, rel_tl, rel_pt))) => {
            if acq_id == rel_id && acq_pt == rel_pt {
                return Err(protocol_error(
                    "syncobj acquire and release points conflict",
                ));
            }
            match buffer_change {
                Some(Some(buf_id)) => match objects.get(&buf_id) {
                    Some(Object::DmabufBuffer(dmabuf)) => {
                        let fence = acq_tl.export_sync_file(acq_pt).ok().flatten();
                        dmabuf.set_acquire_fence(fence);
                        Some((rel_tl, rel_pt))
                    }
                    _ => {
                        return Err(protocol_error("syncobj requires a dma-buf buffer"));
                    }
                },
                _ => {
                    return Err(protocol_error("syncobj points committed without a buffer"));
                }
            }
        }
    };
    if let Some(color) = context.pending_surface_colors.remove(&surface_id) {
        match color {
            Some(color) => context.surface_colors.insert(surface_id, color),
            None => context.surface_colors.remove(&surface_id),
        };
        if let Some(snapshot) = context.shared.lock().unwrap().iter_mut().find(|snapshot| {
            snapshot.client_id == context.client_id && snapshot.surface_id == surface_id
        }) {
            snapshot.color = color;
        }
    }
    if let Some(alpha) = context.pending_alpha.remove(&surface_id) {
        if alpha == u32::MAX {
            context.surface_alpha.remove(&surface_id);
        } else {
            context.surface_alpha.insert(surface_id, alpha);
        }
        if let Some(snapshot) = context.shared.lock().unwrap().iter_mut().find(|snapshot| {
            snapshot.client_id == context.client_id && snapshot.surface_id == surface_id
        }) {
            snapshot.alpha_multiplier = alpha;
        }
    }
    if let Some(hints) = context.hints.commit(surface_id)
        && let Some(snapshot) = context.shared.lock().unwrap().iter_mut().find(|snapshot| {
            snapshot.client_id == context.client_id && snapshot.surface_id == surface_id
        })
    {
        snapshot.hints = hints;
    }
    if let Some(region) = context.pending_input_regions.remove(&surface_id) {
        match region {
            Some(region) => context.input_regions.insert(surface_id, region),
            None => context.input_regions.remove(&surface_id),
        };
        let shown = shown_input_region(context, surface_id);
        if let Some(snapshot) = context.shared.lock().unwrap().iter_mut().find(|snapshot| {
            snapshot.client_id == context.client_id && snapshot.surface_id == surface_id
        }) {
            snapshot.input_region = shown;
        }
    }
    if let Some(requested) = context.feedback_requests.remove(&surface_id) {
        // Updates not yet shown are superseded by this one.
        let mut superseded = Vec::new();
        context.feedback_queue.retain(|&(feedback, surface, _)| {
            if surface == surface_id {
                superseded.push(feedback);
            }
            surface != surface_id
        });
        for feedback in superseded {
            discard_feedback(connection, objects, feedback)?;
        }
        let target = context.presentation.load(Ordering::Acquire) + 1;
        context.feedback_queue.extend(
            requested
                .into_iter()
                .map(|feedback| (feedback, surface_id, target)),
        );
    }
    if let Some(SurfaceRole::Xdg(xdg)) = surface_role
        && let Some(toplevel) = xdg_toplevel_of(objects, xdg)
        && let Some(Object::XdgToplevel { icon, .. }) = objects.get_mut(&toplevel)
        && let Some(icon) = icon.take()
    {
        apply_toplevel_icon(context, surface_id, icon);
    }
    if let Some(SurfaceRole::Xdg(xdg)) = surface_role
        && let Some((toplevel, _)) = context.initial_configures.get(&xdg).copied()
        && let Some(&Object::XdgToplevel {
            maximized,
            fullscreen,
            ..
        }) = objects.get(&toplevel)
        && (maximized || fullscreen)
    {
        context.initial_configures.remove(&xdg);
        configure_window(
            connection, objects, toplevel, xdg, maximized, fullscreen, context,
        )?;
    }
    if let Some(SurfaceRole::Xdg(xdg)) = surface_role
        && let Some((toplevel, serial)) = context.initial_configures.remove(&xdg)
    {
        let transient = transient_of(objects, toplevel).0.is_some();
        let (width, height, tiled) = {
            let input = context.input.lock().unwrap();
            if transient && !input.wm.is_phone() {
                // Dialogs float at the size they choose.
                (0, 0, false)
            } else {
                let (w, h) = configured_size_for_new_window(
                    &input.wm,
                    unpack_size(context.output_size.load(Ordering::Acquire)),
                    (input.reserved_top, input.reserved_bottom),
                    !context.server_decorated.contains(&toplevel),
                );
                let tiled = !input.wm.is_phone() && input.wm.layout_mode() == LayoutMode::Tiling;
                (w, h, tiled)
            }
        };
        let toplevel_version = match objects.get(&toplevel) {
            Some(Object::XdgToplevel { version, .. }) => *version,
            _ => 1,
        };
        let mut states = Vec::new();
        if tiled && toplevel_version >= 2 {
            for state in 5u32..=8 {
                states.extend(state.to_ne_bytes());
            }
        }
        connection.send(
            toplevel,
            0,
            Arguments::new()
                .int(width as i32)
                .int(height as i32)
                .array(&states),
        )?;
        connection.send(xdg, 0, Arguments::new().uint(serial))?;
    }
    match buffer_change {
        // Pointer images are not shown; hand the buffer back.
        Some(Some(buffer_id)) if surface_role == Some(SurfaceRole::Cursor) => {
            connection.send(buffer_id, 0, Arguments::new())?;
        }
        Some(Some(buffer_id)) => commit_buffer(
            objects,
            buffer_id,
            surface_id,
            committed_buffer_scale,
            committed_damage,
            committed_surface_damage,
            connection,
            surface_role,
            regions,
            explicit_sync,
            context,
        )?,
        Some(None) => unmap_surface(context, surface_id),
        None => {
            if dirty_glass
                && let Some(snapshot) = context.shared.lock().unwrap().iter_mut().find(|surface| {
                    surface.client_id == context.client_id && surface.surface_id == surface_id
                })
            {
                snapshot.glass_regions = regions;
            }
        }
    }
    if surface_role == Some(SurfaceRole::InputPopup) {
        // A new size can move the popup (flip above the cursor); its own
        // connection sends the new rectangle after this request.
        let output = unpack_size(context.output_size.load(Ordering::Acquire));
        let mut surfaces = context.shared.lock().unwrap();
        let mut hub = context.input.lock().unwrap();
        input_method::place_popups(&mut hub.ime, &mut surfaces, output, true);
    }
    let target = context.presentation.load(Ordering::Acquire) + 1;
    // A commit that changes nothing on screen still gets its
    // callbacks: the compositor ticks a frame for them.
    if !callbacks.is_empty() {
        const MAX_FRAME_SURFACES: usize = 256;
        let mut wanted = context.bell.frame_surfaces.lock().unwrap();
        if wanted.len() < MAX_FRAME_SURFACES {
            wanted.insert((context.client_id, surface_id));
        }
        drop(wanted);
        if !context.bell.frame_wanted.swap(true, Ordering::AcqRel) {
            context.bell.ring_compositor();
        }
    }
    context
        .pending_callbacks
        .extend(callbacks.into_iter().map(|id| (id, target)));
    Ok(())
}

#[expect(
    clippy::too_many_arguments,
    reason = "the commit's pending state, unpacked by the one caller"
)]
fn commit_buffer(
    objects: &HashMap<u32, Object>,
    buffer_id: u32,
    surface_id: u32,
    buffer_scale: u32,
    damage: Option<Rect>,
    surface_damage: Option<Rect>,
    connection: &mut Connection,
    role: Option<SurfaceRole>,
    glass_regions: Arc<[GlassRegion]>,
    syncobj_release: Option<SyncobjRelease>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let (shm, dmabuf, single_pixel) = match objects.get(&buffer_id) {
        Some(Object::Buffer(buffer)) => (Some(buffer), None, None),
        Some(Object::DmabufBuffer(buffer)) => (None, Some(Arc::clone(buffer)), None),
        Some(Object::SinglePixelBuffer { pixel, argb }) => (None, None, Some((*pixel, *argb))),
        Some(_) => return Err(protocol_error("attached object is not a buffer")),
        None => return Err(protocol_error("missing attached buffer")),
    };
    let viewport = objects.values().find_map(|object| match object {
        Object::Viewport {
            surface,
            source,
            destination,
        } if *surface == surface_id => Some((*source, *destination)),
        _ => None,
    });
    let (raw_width, raw_height, argb) = match (shm, &dmabuf, single_pixel) {
        (Some(buffer), _, _) => (buffer.width, buffer.height, buffer.argb),
        (None, Some(buffer), _) => (
            buffer.dmabuf.width,
            buffer.dmabuf.height,
            !buffer.dmabuf.format.opaque(),
        ),
        (None, None, Some((_, argb))) => (1, 1, argb),
        (None, None, None) => unreachable!("a buffer is SHM, dma-buf, or single-pixel"),
    };
    let (vp_source, vp_dest) = viewport.unwrap_or((None, None));
    if let Some((sx, sy, sw, sh)) = vp_source {
        if vp_dest.is_none() && (sw % 256 != 0 || sh % 256 != 0) {
            return Err(protocol_error("viewport source size is not an integer"));
        }
        if i64::from(sx) + i64::from(sw) > i64::from(raw_width) * 256
            || i64::from(sy) + i64::from(sh) > i64::from(raw_height) * 256
        {
            return Err(protocol_error("viewport source rectangle out of buffer"));
        }
    }
    let buffer_scale = buffer_scale.max(1);
    let (logical_w, logical_h) = match (vp_dest, vp_source) {
        (Some((dw, dh)), _) => {
            let (w, h) = (dw as u32, dh as u32);
            if dmabuf.is_none()
                && (w as usize)
                    .checked_mul(h as usize)
                    .and_then(|pixels| pixels.checked_mul(4))
                    .is_none_or(|bytes| bytes > MAX_BUFFER_BYTES)
            {
                return Err(protocol_error("viewport destination exceeds buffer limit"));
            }
            (w, h)
        }
        (None, Some((_, _, sw, sh))) => ((sw / 256) as u32, (sh / 256) as u32),
        (None, None) => (
            raw_width.div_ceil(buffer_scale).max(1),
            raw_height.div_ceil(buffer_scale).max(1),
        ),
    };
    // Show only the window geometry: client-drawn shadows and resize
    // borders around it are cropped, and Crystal draws the frame.
    let logical_rect = Rect {
        x: 0,
        y: 0,
        width: logical_w,
        height: logical_h,
    };
    let crop = match role {
        Some(SurfaceRole::Xdg(xdg)) => context.window_geometry.get(&xdg).copied(),
        _ => None,
    }
    .and_then(|geometry| geometry.intersect(logical_rect))
    .unwrap_or(logical_rect);
    let origin = (crop.x, crop.y);
    let (width, height) = (crop.width, crop.height);
    let same_origin = context
        .surface_offsets
        .insert(surface_id, origin)
        .is_none_or(|previous| previous == origin);
    // Map logical window-geometry crop into native buffer pixels so HiDPI and
    // fractional-scale buffers keep their full physical resolution.
    let (buf_x, buf_y, buf_w, buf_h) = if vp_source.is_some() || single_pixel.is_some() {
        (0u32, 0u32, width, height)
    } else if crop.x == 0 && crop.y == 0 && crop.width == logical_w && crop.height == logical_h {
        (0u32, 0u32, raw_width, raw_height)
    } else {
        let lw = u64::from(logical_w.max(1));
        let lh = u64::from(logical_h.max(1));
        let bx0 = ((u64::from(crop.x.max(0) as u32) * u64::from(raw_width) + lw / 2) / lw)
            .min(u64::from(raw_width)) as u32;
        let by0 = ((u64::from(crop.y.max(0) as u32) * u64::from(raw_height) + lh / 2) / lh)
            .min(u64::from(raw_height)) as u32;
        let bx1 = ((u64::from((crop.x + crop.width as i32).max(0) as u32) * u64::from(raw_width)
            + lw / 2)
            / lw)
            .min(u64::from(raw_width)) as u32;
        let by1 = ((u64::from((crop.y + crop.height as i32).max(0) as u32) * u64::from(raw_height)
            + lh / 2)
            / lh)
            .min(u64::from(raw_height)) as u32;
        (
            bx0,
            by0,
            bx1.saturating_sub(bx0).max(1),
            by1.saturating_sub(by0).max(1),
        )
    };
    let scaled_surface_damage = surface_damage.map(|rect| {
        if raw_width == logical_w && raw_height == logical_h {
            rect
        } else {
            let sx = f64::from(raw_width) / f64::from(logical_w.max(1));
            let sy = f64::from(raw_height) / f64::from(logical_h.max(1));
            let x0 = (f64::from(rect.x) * sx).floor() as i32;
            let y0 = (f64::from(rect.y) * sy).floor() as i32;
            let x1 = (f64::from(rect.x + rect.width as i32) * sx).ceil() as i32;
            let y1 = (f64::from(rect.y + rect.height as i32) * sy).ceil() as i32;
            Rect {
                x: x0,
                y: y0,
                width: x1.saturating_sub(x0).max(1) as u32,
                height: y1.saturating_sub(y0).max(1) as u32,
            }
        }
    });
    let combined_damage = match (damage, scaled_surface_damage) {
        (Some(a), Some(b)) => Some(union_damage(a, b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
    .map(|rect| Rect {
        x: rect.x - buf_x as i32,
        y: rect.y - buf_y as i32,
        ..rect
    });
    let vp_src_origin = vp_source.map_or((0u32, 0u32), |(sx, sy, _, _)| {
        ((sx / 256) as u32, (sy / 256) as u32)
    });
    let source_offset = (
        vp_src_origin.0.saturating_add(buf_x),
        vp_src_origin.1.saturating_add(buf_y),
    );
    let read_shape = (buf_w as usize, (buf_x as usize, buf_y as usize));
    let full = Rect {
        x: 0,
        y: 0,
        width: buf_w,
        height: buf_h,
    };
    // With the previous contents at the same size, only the damaged rows are
    // read from the client; everything else is copied from the last commit.
    let previous = context
        .shared
        .lock()
        .unwrap()
        .iter()
        .find(|s| s.client_id == context.client_id && s.surface_id == surface_id)
        .filter(|s| same_origin && s.buffer_size == (buf_w, buf_h))
        .map(|s| (Arc::clone(&s.pixels), s.history.clone(), s.pixel_bounds));
    let damaged = combined_damage.and_then(|rect| rect.intersect(full));
    // The desktop-icon layer covers the output but is almost all
    // transparent: only its drawn part is kept.
    let trim = vp_source.is_none()
        && argb
        && matches!(role, Some(SurfaceRole::Shell(SurfaceKind::Desktop)));
    let (pixels, history, pixel_bounds): (Arc<[u32]>, DamageHistory, Option<Rect>) =
        match (shm, single_pixel, previous) {
            (None, Some((pixel, _)), _) => (
                Arc::from(vec![pixel; (buf_w as usize) * (buf_h as usize)]),
                DamageHistory::default().after(full),
                None,
            ),
            (Some(buffer), None, _) if vp_source.is_some() => {
                let src = vp_source.unwrap_or((
                    0,
                    0,
                    (raw_width as i32) * 256,
                    (raw_height as i32) * 256,
                ));
                let pixels = read_viewport_shm(
                    buffer,
                    src,
                    (logical_rect.width, logical_rect.height),
                    crop,
                )?;
                (pixels, DamageHistory::default().after(full), None)
            }
            (Some(buffer), None, previous) if trim => {
                let previous = previous.and_then(|(pixels, history, bounds)| {
                    bounds.map(|bounds| (pixels, history, bounds))
                });
                let (pixels, history, bounds) =
                    read_trimmed(buffer, read_shape, full, damaged, previous)?;
                (pixels, history, Some(bounds))
            }
            (shm, None, previous) => {
                let previous = previous
                    .filter(|(_, _, bounds)| bounds.is_none())
                    .map(|(pixels, history, _)| (pixels, history));
                let (pixels, history) = read_whole(shm, read_shape, full, damaged, previous)?;
                (pixels, history, None)
            }
            (Some(_), Some(_), _) => unreachable!("a buffer is never both SHM and single-pixel"),
        };
    let popup = role.and_then(|role| {
        let SurfaceRole::Xdg(xdg) = role else {
            return None;
        };
        let Object::XdgSurface {
            popup: Some(popup), ..
        } = objects.get(&xdg)?
        else {
            return None;
        };
        let Object::XdgPopup {
            parent, geometry, ..
        } = objects.get(popup)?
        else {
            return None;
        };
        Some((*parent, *geometry))
    });
    let kind = match role {
        Some(SurfaceRole::Shell(kind)) => kind,
        Some(SurfaceRole::Subsurface(_)) => SurfaceKind::Subsurface,
        Some(SurfaceRole::Xdg(_)) if popup.is_some() => SurfaceKind::Popup,
        Some(SurfaceRole::DragIcon) => SurfaceKind::Overlay,
        Some(SurfaceRole::InputPopup) => SurfaceKind::Popup,
        _ => SurfaceKind::Application,
    };
    let toplevel_xdg = role
        .and_then(|role| match role {
            SurfaceRole::Xdg(id) => objects.get(&id),
            _ => None,
        })
        .filter(|obj| {
            matches!(
                obj,
                Object::XdgSurface {
                    toplevel: Some(_),
                    ..
                }
            )
        });
    let is_xdg_toplevel = toplevel_xdg.is_some();
    let toplevel_tag = match toplevel_xdg {
        Some(Object::XdgSurface {
            toplevel: Some(toplevel),
            ..
        }) => match objects.get(toplevel) {
            Some(Object::XdgToplevel { tag, .. }) if !tag.is_empty() => Some(tag.clone()),
            _ => None,
        },
        _ => None,
    };
    // The window this toplevel is transient for (dialogs open over it).
    let transient = match toplevel_xdg {
        Some(Object::XdgSurface {
            toplevel: Some(toplevel),
            ..
        }) => transient_of(objects, *toplevel),
        _ => (None, false),
    };
    // The client acked the latest configure, so this commit answers it.
    let acked = matches!(toplevel_xdg, Some(Object::XdgSurface { acked: true, .. }));
    // Decorated by the client unless it negotiated Crystal's frame.
    let client_decorated = role
        .and_then(|role| match role {
            SurfaceRole::Xdg(id) => match objects.get(&id) {
                Some(Object::XdgSurface {
                    toplevel: Some(toplevel),
                    ..
                }) => Some(*toplevel),
                _ => None,
            },
            _ => None,
        })
        .is_some_and(|toplevel| !context.server_decorated.contains(&toplevel));
    let (title, app_id, maximized, fullscreen, min_size) = role
        .and_then(|role| match role {
            SurfaceRole::Xdg(id) => Some(id),
            SurfaceRole::Shell(_)
            | SurfaceRole::Subsurface(_)
            | SurfaceRole::DragIcon
            | SurfaceRole::Cursor
            | SurfaceRole::InputPopup => None,
        })
        .and_then(|id| match objects.get(&id) {
            Some(Object::XdgSurface {
                toplevel: Some(top),
                ..
            }) => match objects.get(top) {
                Some(Object::XdgToplevel {
                    title,
                    app_id,
                    maximized,
                    fullscreen,
                    min_size,
                    ..
                }) => Some((
                    title.clone(),
                    app_id.clone(),
                    *maximized,
                    *fullscreen,
                    *min_size,
                )),
                _ => None,
            },
            _ => None,
        })
        .unwrap_or_default();
    let workspace = context.input.lock().unwrap().active_workspace;
    let placement = context
        .shared
        .lock()
        .unwrap()
        .iter()
        .find(|surface| surface.client_id == context.client_id && surface.surface_id == surface_id)
        .map(|surface| (surface.x, surface.y, surface.workspace, surface.minimized));
    let index = context
        .shared
        .lock()
        .unwrap()
        .iter()
        .filter(|surface| {
            surface.kind == SurfaceKind::Application
                && (surface.client_id != context.client_id || surface.surface_id != surface_id)
        })
        .count() as i32;
    let output_packed = context.output_size.load(Ordering::Acquire);
    let output = unpack_size(output_packed);
    let output_height = output.1;
    let subsurface_position = role.and_then(|role| {
        let SurfaceRole::Subsurface(id) = role else {
            return None;
        };
        let Object::Subsurface { parent, x, y, .. } = objects.get(&id)? else {
            return None;
        };
        // Relative to the parent's buffer, not its cropped window.
        let offset = context
            .surface_offsets
            .get(parent)
            .copied()
            .unwrap_or((0, 0));
        context
            .shared
            .lock()
            .unwrap()
            .iter()
            .find(|candidate| {
                candidate.client_id == context.client_id && candidate.surface_id == *parent
            })
            .map(|parent| (parent.x - offset.0 + *x, parent.y - offset.1 + *y))
    });
    let popup_position = popup.map(|(parent, (x, y, _, _))| {
        let parent_position = parent
            .and_then(|parent_xdg| match objects.get(&parent_xdg) {
                Some(Object::XdgSurface { surface, .. }) => Some(*surface),
                _ => None,
            })
            .and_then(|parent_surface| {
                context
                    .shared
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|candidate| {
                        candidate.client_id == context.client_id
                            && candidate.surface_id == parent_surface
                    })
                    .map(|parent| (parent.x, parent.y))
            })
            .unwrap_or((0, 0));
        (parent_position.0 + x, parent_position.1 + y)
    });
    let default_position = match kind {
        SurfaceKind::Wallpaper => (0, 0),
        SurfaceKind::Desktop => (0, 0),
        SurfaceKind::Panel => (0, output_height.saturating_sub(height) as i32),
        SurfaceKind::TrayPopup => {
            let output_width = output.0;
            (
                output_width.saturating_sub(width + 16) as i32,
                output_height.saturating_sub(height + 64) as i32,
            )
        }
        SurfaceKind::Notification => {
            let output_width = output.0;
            (output_width.saturating_sub(width + 16) as i32, 16)
        }
        SurfaceKind::Overlay => {
            if matches!(role, Some(SurfaceRole::DragIcon)) {
                let input = context.input.lock().unwrap();
                (input.pointer_x as i32, input.pointer_y as i32)
            } else {
                (0, 0)
            }
        }
        SurfaceKind::Application => {
            let input = context.input.lock().unwrap();
            let area = wm::work_area(output, (input.reserved_top, input.reserved_bottom));
            centered_position(area, (width, height), index)
        }
        SurfaceKind::Subsurface => subsurface_position.unwrap_or((0, 0)),
        SurfaceKind::Popup => popup_position.unwrap_or((0, 0)),
    };
    let mut position = match role {
        Some(SurfaceRole::Shell(_)) => context
            .shell_positions
            .get(&surface_id)
            .copied()
            .unwrap_or(default_position),
        _ if kind == SurfaceKind::Application => {
            placement.map_or(default_position, |value| (value.0, value.1))
        }
        _ => default_position,
    };
    let mut surfaces = context.shared.lock().unwrap();
    let mut input = context.input.lock().unwrap();
    let id = (context.client_id, surface_id);
    if is_xdg_toplevel {
        settle_resize(&mut input, id, (width, height), acked, &mut position);
    }
    let mut tiled = false;
    let mut floating = false;
    if kind == SurfaceKind::Application {
        let reserved = (input.reserved_top, input.reserved_bottom);
        let now = Instant::now();
        if is_xdg_toplevel {
            if !input.wm.contains(id) {
                let parent = transient
                    .0
                    .map(|parent| (context.client_id, parent))
                    .filter(|&parent| input.wm.contains(parent) && !input.wm.is_phone());
                let area = wm::work_area(output, reserved);
                // A toplevel being dragged opens under the pointer; a
                // dialog opens centred over its parent.
                let dragged = {
                    let clipboard = context.clipboard.lock().unwrap();
                    clipboard
                        .drag
                        .as_ref()
                        .filter(|drag| !drag.dropped && drag.origin_client == context.client_id)
                        .and_then(|drag| drag.toplevel)
                        .filter(|dragged| dragged.surface == surface_id)
                };
                let start = if let Some(dragged) = dragged.filter(|_| !input.wm.is_phone()) {
                    Some((
                        input.pointer_x as i32 - dragged.offset.0,
                        input.pointer_y as i32 - dragged.offset.1,
                    ))
                } else {
                    parent
                        .and_then(|parent| {
                            surfaces
                                .iter()
                                .find(|s| (s.client_id, s.surface_id) == parent)
                        })
                        .map(|parent| {
                            centred_over(
                                content_rect(parent),
                                (width, height),
                                area,
                                client_decorated,
                            )
                        })
                };
                if let Some(start) = start {
                    position = start;
                }
                let float_frame = frame_of(
                    Rect {
                        x: start.map_or(default_position.0, |p| p.0),
                        y: start.map_or(default_position.1, |p| p.1),
                        width,
                        height,
                    },
                    maximized && input.wm.layout_mode() == LayoutMode::Floating,
                    fullscreen,
                    client_decorated,
                );
                input
                    .wm
                    .insert_window(id, float_frame, output, reserved, now);
                if let Some(w) = input.wm.window_mut(id) {
                    w.maximized = maximized;
                    w.fullscreen = fullscreen;
                    w.client_decorated = client_decorated;
                    w.min_content_size = min_size;
                    if min_size != (0, 0) {
                        let min_frame = w.min_frame_size();
                        w.float_frame =
                            wm::clamp_floating_frame_with_min(area, w.float_frame, min_frame);
                    }
                    if dragged.is_some() {
                        w.floating = true;
                    }
                }
                input.wm.set_transient(id, parent, transient.1);
                if let Some(ref t) = toplevel_tag {
                    input.window_tags.insert(id, t.clone());
                }
                // Apply first matching window rule (app_id and/or xdg_toplevel_tag_v1).
                let matched_rule = input
                    .window_rules
                    .iter()
                    .find(|rule| rule.matches(&app_id, toplevel_tag.as_deref()))
                    .cloned();
                let mut rule_changed = min_size != (0, 0);
                // Restore saved session state (xx_session_manager_v1 first, then fallback)
                // before applying explicit window rules so rules take precedence.
                let restored = input.pending_session_restore.remove(&id).or_else(|| {
                    (input.session_restore && parent.is_none() && dragged.is_none())
                        .then(|| {
                            input
                                .session_store
                                .take_fallback(&app_id, toplevel_tag.as_deref())
                        })
                        .flatten()
                });
                if let Some(saved) = restored
                    && !input.wm.is_phone()
                    && let Some(w) = input.wm.window_mut(id)
                {
                    w.workspace = saved.workspace.min(wm::MAX_WORKSPACE);
                    w.floating = saved.floating;
                    w.maximized = saved.maximized;
                    w.always_on_top = saved.always_on_top;
                    let clamped = wm::clamp_floating_frame(area, saved.frame());
                    w.float_frame = clamped;
                    w.target_frame = clamped;
                    rule_changed = true;
                }
                if let Some(rule) = &matched_rule {
                    if let Some(ws) = rule.workspace {
                        let target_ws = ws.saturating_sub(1).min(wm::MAX_WORKSPACE);
                        if let Some(w) = input.wm.window_mut(id) {
                            w.workspace = target_ws;
                            rule_changed = true;
                        }
                    }
                    if let Some(f) = rule.floating
                        && let Some(w) = input.wm.window_mut(id)
                    {
                        w.floating = f;
                        rule_changed = true;
                    }
                    if let Some(aot) = rule.always_on_top
                        && let Some(w) = input.wm.window_mut(id)
                    {
                        w.always_on_top = aot;
                        rule_changed = true;
                    }
                    if (rule.size.is_some() || rule.position.is_some())
                        && let Some(w) = input.wm.window_mut(id)
                    {
                        let mut frame = w.float_frame;
                        if let Some((rw, rh)) = rule.size {
                            frame.width = rw;
                            frame.height = rh;
                        }
                        if let Some((rx, ry)) = rule.position {
                            frame.x = rx;
                            frame.y = ry;
                        }
                        let clamped = wm::clamp_floating_frame(area, frame);
                        w.float_frame = clamped;
                        w.target_frame = clamped;
                        rule_changed = true;
                    }
                    if let Some(op) = rule.opacity_u32() {
                        input.rule_opacity.insert(id, op);
                    }
                    if rule.pip == Some(true) {
                        input.wm.set_pip(id, true, output, reserved, now);
                        rule_changed = true;
                    }
                }
                // Automatic Picture-in-Picture for browser/video PiP windows
                // unless a window rule explicitly opted out.
                let auto_pip = matched_rule.as_ref().and_then(|r| r.pip) != Some(false)
                    && (title.eq_ignore_ascii_case("picture-in-picture")
                        || title.eq_ignore_ascii_case("picture in picture")
                        || toplevel_tag
                            .as_deref()
                            .is_some_and(|t| t.eq_ignore_ascii_case("picture-in-picture")));
                if auto_pip && !input.wm.is_phone() {
                    input.wm.set_pip(id, true, output, reserved, now);
                    rule_changed = true;
                }
                let final_ws = input.wm.window(id).map_or(workspace, |w| w.workspace);
                if maximized || fullscreen || parent.is_some() || dragged.is_some() || rule_changed
                {
                    input
                        .wm
                        .relayout_workspace(final_ws, output, reserved, now, false);
                    if final_ws != workspace {
                        input
                            .wm
                            .relayout_workspace(workspace, output, reserved, now, false);
                    }
                }
                // Reconfigure any existing sibling tiles on this workspace whose geometry changed.
                for other in surfaces.iter_mut() {
                    if other.kind != SurfaceKind::Application
                        || (other.client_id, other.surface_id) == id
                    {
                        continue;
                    }
                    let other_id = (other.client_id, other.surface_id);
                    if let Some(target) = input.wm.target_content_rect(other_id) {
                        other.x = target.x;
                        other.y = target.y;
                        if (other.width, other.height) != (target.width, target.height) {
                            other.width = target.width;
                            other.height = target.height;
                            queue_input(
                                &mut input,
                                other.client_id,
                                RoutedInput::Configure {
                                    surface: other.surface_id,
                                    width: target.width,
                                    height: target.height,
                                },
                            );
                        }
                    }
                }
                // The new window drew at the size of its initial configure,
                // which predates windows mapped since (apps started
                // together). Tell it the size the layout actually gave it.
                if input.wm.is_window_tiled(id)
                    && !maximized
                    && !fullscreen
                    && let Some(target) = input.wm.target_content_rect(id)
                    && (target.width, target.height) != (width, height)
                {
                    queue_input(
                        &mut input,
                        context.client_id,
                        RoutedInput::Configure {
                            surface: surface_id,
                            width: target.width,
                            height: target.height,
                        },
                    );
                }
            } else {
                let mode = input.wm.layout_mode();
                let is_phone = input.wm.is_phone();
                if let Some(w) = input.wm.window_mut(id) {
                    if !is_phone {
                        w.maximized = maximized;
                    }
                    w.fullscreen = fullscreen;
                    if !is_phone
                        && w.is_floating(mode)
                        && !maximized
                        && !fullscreen
                        && w.snapped.is_none()
                    {
                        let frame = frame_of(
                            Rect {
                                x: position.0,
                                y: position.1,
                                width,
                                height,
                            },
                            false,
                            false,
                            client_decorated,
                        );
                        w.float_frame = frame;
                        w.target_frame = frame;
                    }
                }
            }
            if let Some(target) = input.wm.target_content_rect(id)
                && (input.wm.is_window_tiled(id) || maximized || fullscreen || input.wm.is_phone())
            {
                position = (target.x, target.y);
            }
            tiled = input.wm.is_window_tiled(id);
            floating = input.wm.window(id).is_some_and(|w| w.floating);
        }
    }
    let snapshot = SurfaceSnapshot {
        client_id: context.client_id,
        surface_id,
        width,
        height,
        buffer_size: (buf_w, buf_h),
        pixels,
        title,
        app_id,
        maximized,
        fullscreen,
        tiled,
        floating,
        focused: false,
        decoration_hover: None,
        flat: false,
        scaled: false,
        x: position.0,
        y: position.1,
        workspace: placement.map_or(workspace, |value| value.2),
        minimized: placement.is_some_and(|value| value.3),
        kind,
        argb,
        glass_regions,
        history,
        source_offset: if shm.is_some() { (0, 0) } else { source_offset },
        pixel_bounds,
        dmabuf,
        client_decorated,
        icon: if is_xdg_toplevel {
            context.toplevel_icons.get(&surface_id).cloned()
        } else {
            None
        },
        input_region: shown_input_region(context, surface_id),
        color: context.surface_colors.get(&surface_id).copied(),
        alpha_multiplier: context
            .surface_alpha
            .get(&surface_id)
            .copied()
            .unwrap_or(u32::MAX),
        hints: context.hints.committed(surface_id),
        anchor: None,
    };
    let inserted = if let Some(old) = surfaces
        .iter_mut()
        .find(|s| s.client_id == context.client_id && s.surface_id == surface_id)
    {
        *old = snapshot;
        false
    } else {
        surfaces.push(snapshot);
        true
    };
    // Subsurfaces committed before this surface was placed (Firefox fills
    // a popup's content subsurface before mapping the popup) follow it.
    place_subsurfaces(
        objects,
        &context.surface_offsets,
        context.client_id,
        &mut surfaces,
        surface_id,
        0,
    );
    anchor_subsurface(objects, context.client_id, &mut surfaces, surface_id);
    // Other windows this commit re-tiled carry their subsurfaces along.
    follow_anchors(&mut surfaces);
    if inserted && kind == SurfaceKind::Application {
        input.switcher = None;
        input.wm.set_focused(Some(id));
        set_keyboard_focus(&mut input, Some(id));
    }
    // A fresh window id per mapping (lock order: surfaces, input, a11y).
    let a11y_wake = inserted.then(|| {
        let mut hub = context.a11y.hub.lock().unwrap();
        hub.window_mapped(context.client_id, surface_id, kind);
        hub.take_wake()
    });
    drop(input);
    drop(surfaces);
    for client in a11y_wake.into_iter().flatten() {
        context.bell.ring(client);
    }
    if shm.is_some() || single_pixel.is_some() {
        // SHM / single-pixel contents were copied above.
        connection.send(buffer_id, 0, Arguments::new())?;
        retire_dmabuf(context, surface_id, None);
    } else {
        retire_dmabuf(context, surface_id, Some((buffer_id, syncobj_release)));
    }
    Ok(())
}

/// Moves the subsurfaces of `parent` (and theirs) to their offsets from
/// its current position.
fn place_subsurfaces(
    objects: &HashMap<u32, Object>,
    offsets: &HashMap<u32, (i32, i32)>,
    client: u64,
    surfaces: &mut [SurfaceSnapshot],
    parent: u32,
    depth: u32,
) {
    const MAX_DEPTH: u32 = 8;
    let Some((parent_x, parent_y)) = surfaces
        .iter()
        .find(|surface| surface.client_id == client && surface.surface_id == parent)
        .map(|surface| (surface.x, surface.y))
    else {
        return;
    };
    // Subsurface offsets are relative to the parent's buffer, not its
    // cropped window.
    let (offset_x, offset_y) = offsets.get(&parent).copied().unwrap_or((0, 0));
    for object in objects.values() {
        let &Object::Subsurface {
            surface: child,
            parent: owner,
            x,
            y,
            ..
        } = object
        else {
            continue;
        };
        if owner != parent {
            continue;
        }
        if let Some(snapshot) = surfaces
            .iter_mut()
            .find(|surface| surface.client_id == client && surface.surface_id == child)
        {
            snapshot.x = parent_x - offset_x + x;
            snapshot.y = parent_y - offset_y + y;
        }
        anchor_subsurface(objects, client, surfaces, child);
        if depth < MAX_DEPTH {
            place_subsurfaces(objects, offsets, client, surfaces, child, depth + 1);
        }
    }
}

fn run_security_context_listener(
    listener: UnixListener,
    close_fd: OwnedFd,
    sec_ctx: SecurityContext,
    shared_state: ClientShared,
) {
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let client_id = NEXT_SANDBOX_CLIENT_ID.fetch_add(1, Ordering::Relaxed);
                let shared = shared_state.clone();
                let ctx = sec_ctx.clone();
                let _ = std::thread::Builder::new()
                    .name(format!("sec-client-{client_id}"))
                    .spawn(move || {
                        if let Err(error) =
                            serve_client_with_security(stream, client_id, false, shared, Some(ctx))
                            && !peer_shutdown(&error)
                        {
                            eprintln!(
                                "crystal-inner: sandboxed client {client_id} protocol failure: {error}"
                            );
                        }
                    });
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = [
                    PollFd::readable(listener.as_fd()),
                    PollFd::readable(close_fd.as_fd()),
                ];
                if crystal_sys::poll::wait(&mut fds, None).is_err() {
                    break;
                }
                if fds[1].is_ready() {
                    // close_fd signalled/closed: tear down the sandbox listener.
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

/// Which of the optional globals one connection is offered.
#[derive(Clone, Copy, Debug)]
struct GlobalOffer {
    /// The shell's own globals (`crystal_shell`, theme, glass, …).
    trusted_shell: bool,
    /// `crystal_a11y_consumer_v1`.
    a11y_consumer: bool,
    /// `crystal_capture_v1`.
    capture: bool,
    /// The input-method and virtual-keyboard managers.
    ime: bool,
    /// `zwp_linux_dmabuf_v1`.
    dmabuf: bool,
    /// `wp_linux_drm_syncobj_manager_v1`.
    syncobj: bool,
    /// The connection came through a `wp_security_context_v1` listener.
    sandboxed: bool,
}

fn announce_globals(
    connection: &mut Connection,
    registry: u32,
    offer: GlobalOffer,
) -> io::Result<()> {
    let GlobalOffer {
        trusted_shell,
        a11y_consumer,
        capture,
        ime,
        dmabuf,
        syncobj,
        sandboxed,
    } = offer;
    if dmabuf {
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_LINUX_DMABUF)
                .string("zwp_linux_dmabuf_v1")
                .uint(LINUX_DMABUF_VERSION),
        )?;
        if syncobj {
            connection.send(
                registry,
                0,
                Arguments::new()
                    .uint(GLOBAL_LINUX_DRM_SYNCOBJ)
                    .string("wp_linux_drm_syncobj_manager_v1")
                    .uint(1),
            )?;
        }
    }
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_COMPOSITOR)
            .string("wl_compositor")
            .uint(6),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_SUBCOMPOSITOR)
            .string("wl_subcompositor")
            .uint(1),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_DATA_DEVICE_MANAGER)
            .string("wl_data_device_manager")
            .uint(3),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_DECORATION_MANAGER)
            .string("zxdg_decoration_manager_v1")
            .uint(1),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_VIEWPORTER)
            .string("wp_viewporter")
            .uint(1),
    )?;
    for (name, interface, version) in [
        (GLOBAL_PRESENTATION, "wp_presentation", 1),
        (GLOBAL_WM_DIALOG, "xdg_wm_dialog_v1", 1),
        (GLOBAL_CONTENT_TYPE, "wp_content_type_manager_v1", 1),
        (GLOBAL_TEARING_CONTROL, "wp_tearing_control_manager_v1", 1),
        (GLOBAL_ALPHA_MODIFIER, "wp_alpha_modifier_v1", 1),
        (GLOBAL_TOPLEVEL_TAG, "xdg_toplevel_tag_manager_v1", 1),
        (GLOBAL_SYSTEM_BELL, "xdg_system_bell_v1", 1),
        (GLOBAL_SESSION_MANAGER, "xx_session_manager_v1", 1),
        (GLOBAL_TOPLEVEL_ICON, "xdg_toplevel_icon_manager_v1", 1),
        (GLOBAL_TOPLEVEL_DRAG, "xdg_toplevel_drag_manager_v1", 1),
        (GLOBAL_FRACTIONAL_SCALE, "wp_fractional_scale_manager_v1", 1),
        (
            GLOBAL_COLOR_MANAGER,
            "wp_color_manager_v1",
            color_management::MANAGER_VERSION,
        ),
        (
            GLOBAL_SINGLE_PIXEL_BUFFER,
            "wp_single_pixel_buffer_manager_v1",
            1,
        ),
        (GLOBAL_CURSOR_SHAPE, "wp_cursor_shape_manager_v1", 2),
        (GLOBAL_XDG_ACTIVATION, "xdg_activation_v1", 1),
        (
            GLOBAL_PRIMARY_SELECTION,
            "zwp_primary_selection_device_manager_v1",
            1,
        ),
        (
            GLOBAL_TEXT_INPUT,
            "zwp_text_input_manager_v3",
            input_method::TEXT_INPUT_VERSION,
        ),
        (GLOBAL_IDLE_INHIBIT, "zwp_idle_inhibit_manager_v1", 1),
        (
            GLOBAL_RELATIVE_POINTER,
            "zwp_relative_pointer_manager_v1",
            1,
        ),
        (GLOBAL_POINTER_CONSTRAINTS, "zwp_pointer_constraints_v1", 1),
        (
            GLOBAL_KEYBOARD_SHORTCUTS_INHIBIT,
            "zwp_keyboard_shortcuts_inhibit_manager_v1",
            1,
        ),
    ] {
        connection.send(
            registry,
            0,
            Arguments::new().uint(name).string(interface).uint(version),
        )?;
    }
    if !sandboxed {
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_SECURITY_CONTEXT)
                .string("wp_security_context_manager_v1")
                .uint(1),
        )?;
    }
    connection.send(
        registry,
        0,
        Arguments::new().uint(GLOBAL_SHM).string("wl_shm").uint(2),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_XDG_WM_BASE)
            .string("xdg_wm_base")
            .uint(6),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new().uint(GLOBAL_SEAT).string("wl_seat").uint(9),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_OUTPUT)
            .string("wl_output")
            .uint(4),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_CRYSTAL_THEME)
            .string("crystal_theme_v1")
            .uint(protocol::CRYSTAL_THEME_VERSION),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_CRYSTAL_GLASS)
            .string("crystal_glass_v1")
            .uint(protocol::CRYSTAL_GLASS_VERSION),
    )?;
    connection.send(
        registry,
        0,
        Arguments::new()
            .uint(GLOBAL_A11Y_PROVIDER)
            .string("crystal_a11y_provider_v1")
            .uint(a11y::wire::PROVIDER_VERSION),
    )?;
    if trusted_shell {
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_CRYSTAL_SHELL)
                .string("crystal_shell_v1")
                .uint(protocol::CRYSTAL_SHELL_VERSION),
        )?;
    }
    // Pixels go only to the verified capture binary.
    if capture {
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_CRYSTAL_CAPTURE)
                .string("crystal_capture_v1")
                .uint(capture_wire::VERSION),
        )?;
    }
    // Keys typed into text fields go only to the compositor's own input
    // method connection.
    if ime {
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_INPUT_METHOD)
                .string("zwp_input_method_manager_v2")
                .uint(input_method::INPUT_METHOD_VERSION),
        )?;
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_VIRTUAL_KEYBOARD)
                .string("zwp_virtual_keyboard_manager_v1")
                .uint(input_method::VIRTUAL_KEYBOARD_VERSION),
        )?;
    }
    // I1: only on connections the compositor created for a consumer.
    if a11y_consumer {
        connection.send(
            registry,
            0,
            Arguments::new()
                .uint(GLOBAL_A11Y_CONSUMER)
                .string("crystal_a11y_consumer_v1")
                .uint(a11y::wire::CONSUMER_VERSION),
        )?;
    }
    Ok(())
}

fn is_terminal_app_id(app_id: &str) -> bool {
    let lower = app_id.to_ascii_lowercase();
    [
        "onyx",
        "alacritty",
        "foot",
        "kitty",
        "wezterm",
        "ghostty",
        "konsole",
        "terminal",
        "terminator",
        "tilix",
        "urxvt",
        "xterm",
    ]
    .iter()
    .any(|name| lower.contains(name))
}

/// Whether the client may set the clipboard: it has keyboard focus, already
/// owns the clipboard (so a password manager can clear its own copy), is
/// the shell, or runs under the focused window's process (`pass -c` typed
/// into a focused terminal). Reading always needs focus.
fn may_set_selection(context: &ClientContext<'_>) -> bool {
    let client = context.client_id;
    if client == SHELL_CLIENT
        || context
            .clipboard
            .lock()
            .unwrap()
            .selection
            .as_ref()
            .is_some_and(|current| current.client == client)
    {
        return true;
    }
    let (own, focused) = {
        let input = context.input.lock().unwrap();
        let Some((focus_client, _)) = input.keyboard_focus else {
            return false;
        };
        if focus_client == client {
            return true;
        }
        (
            input.client_pids.get(&client).copied(),
            input.client_pids.get(&focus_client).copied(),
        )
    };
    let (Some(own), Some(focused)) = (own, focused) else {
        return false;
    };
    descends_from(own, focused, crystal_sys::process::parent_pid)
}

/// Whether process `pid` is a descendant of `ancestor` (not itself).
fn descends_from(pid: u32, ancestor: u32, parent: impl Fn(u32) -> Option<u32>) -> bool {
    let mut current = pid;
    for _ in 0..MAX_PROCESS_DEPTH {
        match parent(current) {
            Some(next) if next == ancestor => return true,
            Some(next) if next > 1 && next != current => current = next,
            _ => return false,
        }
    }
    false
}

/// Turns captured `text/uri-list` bytes into a files entry when every URI
/// is a local file; anything else is kept as its text.
fn files_entry(text: &str) -> Option<(Arc<str>, ClipboardData)> {
    let uris: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();
    if uris.is_empty() || !uris.iter().all(|uri| uri.starts_with("file://")) {
        return None;
    }
    let name = |uri: &str| {
        let leaf = uri.trim_end_matches('/').rsplit('/').next().unwrap_or(uri);
        percent_decoded(leaf)
    };
    let label = match uris.as_slice() {
        [one] => name(one),
        [first, rest @ ..] => format!("{} and {} more", name(first), rest.len()),
        [] => String::new(),
    };
    let mut bytes = uris.join("\r\n");
    bytes.push_str("\r\n");
    Some((
        Arc::from(label),
        ClipboardData {
            mime_types: vec!["text/uri-list".into(), "text/plain;charset=utf-8".into()],
            bytes: Arc::from(bytes.into_bytes()),
            thumb: None,
        },
    ))
}

/// `%XX` escapes decoded; invalid ones and non-UTF-8 results kept as given.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && let Some(hex) = bytes.get(index + 1..index + 3)
            && let Ok(hex) = std::str::from_utf8(hex)
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

/// A copied PNG as an image entry with its thumbnail.
fn image_entry(bytes: Vec<u8>) -> Option<(Arc<str>, ClipboardData)> {
    let image = crystal_renderer::decode_png(std::io::Cursor::new(&bytes)).ok()?;
    let fit = (f64::from(CLIPBOARD_THUMB) / f64::from(image.width.max(1)))
        .min(f64::from(CLIPBOARD_THUMB) / f64::from(image.height.max(1)))
        .min(1.0);
    let width = ((f64::from(image.width) * fit).round() as u32).max(1);
    let height = ((f64::from(image.height) * fit).round() as u32).max(1);
    let pixels = crystal_renderer::scale_argb_contain(&image, width, height);
    let thumb: Vec<u8> = pixels.iter().flat_map(|px| px.to_le_bytes()).collect();
    Some((
        Arc::from(format!("Image · {} × {}", image.width, image.height)),
        ClipboardData {
            mime_types: vec!["image/png".into()],
            bytes: Arc::from(bytes),
            thumb: Some(Arc::new((width, height, thumb))),
        },
    ))
}

fn spawn_clipboard_capture(
    mut reader: File,
    (client_id, source): (u64, u32),
    mime_type: String,
    clipboard: Arc<Mutex<ClipboardHub>>,
    bell: Arc<Bell>,
) {
    std::thread::spawn(move || {
        use std::io::Read;
        let deadline = Instant::now() + Duration::from_secs(2);
        let limit = if mime_type == "image/png" {
            MAX_CLIPBOARD_IMAGE_BYTES
        } else {
            MAX_CLIPBOARD_ENTRY_BYTES
        };
        let mut bytes = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if bytes.len() + n > limit {
                        return;
                    }
                    bytes.extend_from_slice(&buf[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        return;
                    };
                    let mut fds = [PollFd::readable(reader.as_fd())];
                    match crystal_sys::poll::wait(&mut fds, Some(remaining)) {
                        Ok(0) | Err(_) => return,
                        Ok(_) => {}
                    }
                }
                Err(_) => return,
            }
        }
        if mime_type == "image/png" {
            let Some((label, data)) = image_entry(bytes) else {
                return;
            };
            let recorded = clipboard
                .lock()
                .unwrap()
                .record(label, CLIP_IMAGE, Some(data))
                .is_some();
            if recorded {
                bell.ring_clients();
            }
            return;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            return;
        };
        if text.is_empty() {
            return;
        }
        if mime_type == "text/uri-list"
            && let Some((label, data)) = files_entry(&text)
        {
            let recorded = clipboard
                .lock()
                .unwrap()
                .record(label, CLIP_FILES, Some(data))
                .is_some();
            if recorded {
                bell.ring_clients();
            }
            return;
        }
        let mut hub = clipboard.lock().unwrap();
        let arc: Arc<str> = Arc::from(text.as_str());
        let still_current = hub
            .selection
            .as_ref()
            .is_some_and(|s| s.client == client_id && s.source == source);
        if still_current {
            hub.last_captured = Some((client_id, source, Arc::clone(&arc)));
        }
        let recorded = hub.record_text(text).is_some();
        drop(hub);
        if recorded {
            bell.ring_clients();
        }
    });
}

fn send_selection_offer(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    selection: Option<SelectionDescriptor>,
) -> io::Result<()> {
    let Some((device, device_version)) = objects.iter().find_map(|(id, object)| match object {
        Object::DataDevice { version } => Some((*id, *version)),
        _ => None,
    }) else {
        return Ok(());
    };
    let Some(selection) = selection else {
        connection.send(device, 5, Arguments::new().object(0))?;
        return Ok(());
    };
    while objects.contains_key(&context.next_server_id) {
        context.next_server_id = context.next_server_id.wrapping_add(1).max(0xff00_0000);
    }
    let offer = context.next_server_id;
    context.next_server_id = context.next_server_id.wrapping_add(1).max(0xff00_0000);
    connection.register_fd_event(offer, 1, 1);
    objects.insert(
        offer,
        Object::DataOffer {
            version: device_version,
            source_client: selection.client,
            source: selection.source,
            mime_types: selection.mime_types.clone(),
            drag: false,
            accepted: None,
            source_actions: 0,
            chosen_action: 0,
            dropped: false,
            finished: false,
            compositor_text: selection.compositor_text,
            compositor_bytes: selection.compositor_bytes,
        },
    );
    connection.send(device, 0, Arguments::new().new_id(offer))?;
    for mime_type in selection.mime_types {
        connection.send(offer, 0, Arguments::new().string(&mime_type))?;
    }
    connection.send(device, 5, Arguments::new().object(offer))?;
    Ok(())
}

fn send_primary_selection_offer(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
    selection: Option<SelectionDescriptor>,
) -> io::Result<()> {
    let Some(device) = objects
        .iter()
        .find_map(|(id, object)| matches!(object, Object::PrimarySelectionDevice).then_some(*id))
    else {
        return Ok(());
    };
    let Some(selection) = selection else {
        connection.send(device, 1, Arguments::new().object(0))?;
        return Ok(());
    };
    while objects.contains_key(&context.next_server_id) {
        context.next_server_id = context.next_server_id.wrapping_add(1).max(0xff00_0000);
    }
    let offer = context.next_server_id;
    context.next_server_id = context.next_server_id.wrapping_add(1).max(0xff00_0000);
    connection.register_fd_event(offer, 0, 1);
    objects.insert(
        offer,
        Object::PrimarySelectionOffer {
            source_client: selection.client,
            source: selection.source,
            mime_types: selection.mime_types.clone(),
        },
    );
    connection.register_interface(offer, "zwp_primary_selection_offer_v1");
    connection.send(device, 0, Arguments::new().new_id(offer))?;
    for mime_type in selection.mime_types {
        connection.send(offer, 0, Arguments::new().string(&mime_type))?;
    }
    connection.send(device, 1, Arguments::new().object(offer))?;
    Ok(())
}

fn send_pending_clipboard(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let events = context
        .clipboard
        .lock()
        .unwrap()
        .queues
        .entry(context.client_id)
        .or_default()
        .drain(..)
        .collect::<Vec<_>>();
    for event in events {
        match event {
            ClipboardEvent::Selection(selection) => {
                send_selection_offer(connection, objects, context, selection)?;
            }
            ClipboardEvent::Send {
                source,
                mime_type,
                fd,
            } => {
                if matches!(objects.get(&source), Some(Object::DataSource { .. })) {
                    connection.send_fd(
                        source,
                        1,
                        Arguments::new().string(&mime_type),
                        fd.as_fd(),
                    )?;
                }
            }
            ClipboardEvent::Cancelled { source } => {
                if matches!(objects.get(&source), Some(Object::DataSource { .. })) {
                    connection.send(source, 2, Arguments::new())?;
                }
            }
            ClipboardEvent::DragEnter {
                source,
                surface,
                x,
                y,
            } => {
                if !objects.contains_key(&surface) {
                    continue;
                }
                let Some((device, device_version)) =
                    objects.iter().find_map(|(id, object)| match object {
                        Object::DataDevice { version } => Some((*id, *version)),
                        _ => None,
                    })
                else {
                    continue;
                };
                let offer = if let Some(source) = source {
                    while objects.contains_key(&context.next_server_id) {
                        context.next_server_id =
                            context.next_server_id.wrapping_add(1).max(0xff00_0000);
                    }
                    let offer = context.next_server_id;
                    context.next_server_id =
                        context.next_server_id.wrapping_add(1).max(0xff00_0000);
                    connection.register_fd_event(offer, 1, 1);
                    objects.insert(
                        offer,
                        Object::DataOffer {
                            version: device_version,
                            source_client: source.client,
                            source: source.source,
                            mime_types: source.mime_types.clone(),
                            drag: true,
                            accepted: None,
                            source_actions: source.actions,
                            chosen_action: 0,
                            dropped: false,
                            finished: false,
                            compositor_text: None,
                            compositor_bytes: None,
                        },
                    );
                    connection.send(device, 0, Arguments::new().new_id(offer))?;
                    for mime_type in source.mime_types {
                        connection.send(offer, 0, Arguments::new().string(&mime_type))?;
                    }
                    if device_version >= 3 {
                        connection.send(offer, 1, Arguments::new().uint(source.actions))?;
                    }
                    offer
                } else {
                    0
                };
                connection.send(
                    device,
                    1,
                    Arguments::new()
                        .uint(next_serial(context))
                        .object(surface)
                        .int(to_fixed(x))
                        .int(to_fixed(y))
                        .object(offer),
                )?;
            }
            ClipboardEvent::DragLeave => {
                for object in objects.values_mut() {
                    if let Object::DataOffer { drag, finished, .. } = object
                        && *drag
                    {
                        *finished = true;
                    }
                }
                if let Some(device) = objects.iter().find_map(|(id, object)| {
                    matches!(object, Object::DataDevice { .. }).then_some(*id)
                }) {
                    connection.send(device, 2, Arguments::new())?;
                }
            }
            ClipboardEvent::DragMotion { x, y } => {
                if let Some(device) = objects.iter().find_map(|(id, object)| {
                    matches!(object, Object::DataDevice { .. }).then_some(*id)
                }) {
                    connection.send(
                        device,
                        3,
                        Arguments::new().uint(0).int(to_fixed(x)).int(to_fixed(y)),
                    )?;
                }
            }
            ClipboardEvent::DragDrop => {
                if let Some(device) = objects.iter().find_map(|(id, object)| {
                    matches!(object, Object::DataDevice { .. }).then_some(*id)
                }) {
                    let mut legacy_result = None;
                    let mut rejected_v3 = None;
                    for object in objects.values_mut() {
                        if let Object::DataOffer {
                            version,
                            source_client,
                            source,
                            drag,
                            accepted,
                            chosen_action,
                            dropped,
                            finished,
                            ..
                        } = object
                            && *drag
                            && !*finished
                        {
                            *dropped = true;
                            if *version < 3 {
                                legacy_result = Some((*source_client, *source, accepted.is_some()));
                            } else if accepted.is_none() || *chosen_action == 0 {
                                *finished = true;
                                rejected_v3 = Some((*source_client, *source));
                            }
                        }
                    }
                    if let Some((source_client, source)) = rejected_v3 {
                        let mut clipboard = context.clipboard.lock().unwrap();
                        clipboard
                            .queues
                            .entry(source_client)
                            .or_default()
                            .push_back(ClipboardEvent::Cancelled { source });
                        clipboard.drag = None;
                        connection.send(device, 2, Arguments::new())?;
                        continue;
                    }
                    if let Some((source_client, source, accepted)) = legacy_result {
                        let mut clipboard = context.clipboard.lock().unwrap();
                        if !accepted {
                            clipboard
                                .queues
                                .entry(source_client)
                                .or_default()
                                .push_back(ClipboardEvent::Cancelled { source });
                        } else {
                            clipboard
                                .queues
                                .entry(source_client)
                                .or_default()
                                .push_back(ClipboardEvent::Finished { source });
                        }
                        clipboard.drag = None;
                    }
                    connection.send(device, 4, Arguments::new())?;
                }
            }
            ClipboardEvent::Target { source, mime_type } => {
                if matches!(objects.get(&source), Some(Object::DataSource { .. })) {
                    connection.send(
                        source,
                        0,
                        Arguments::new().optional_string(mime_type.as_deref()),
                    )?;
                }
            }
            ClipboardEvent::Action { source, action } => {
                if matches!(
                    objects.get(&source),
                    Some(Object::DataSource { version, .. }) if *version >= 3
                ) {
                    connection.send(source, 5, Arguments::new().uint(action))?;
                }
            }
            ClipboardEvent::DropPerformed { source } => {
                if matches!(
                    objects.get(&source),
                    Some(Object::DataSource { version, .. }) if *version >= 3
                ) {
                    connection.send(source, 3, Arguments::new())?;
                }
            }
            ClipboardEvent::Finished { source } => {
                if matches!(
                    objects.get(&source),
                    Some(Object::DataSource { version, .. }) if *version >= 3
                ) {
                    connection.send(source, 4, Arguments::new())?;
                }
            }
            ClipboardEvent::PrimarySelection(selection) => {
                send_primary_selection_offer(connection, objects, context, selection)?;
            }
            ClipboardEvent::PrimaryCancelled { source } => {
                if matches!(
                    objects.get(&source),
                    Some(Object::PrimarySelectionSource { .. })
                ) {
                    connection.send(source, 1, Arguments::new())?;
                }
            }
            ClipboardEvent::PrimarySend {
                source,
                mime_type,
                fd,
            } => {
                if matches!(
                    objects.get(&source),
                    Some(Object::PrimarySelectionSource { .. })
                ) {
                    connection.send_fd(
                        source,
                        0,
                        Arguments::new().string(&mime_type),
                        fd.as_fd(),
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// `crystal_shell_v1.window_icon`: the window's own icon, or none.
fn send_window_icon(
    connection: &mut Connection,
    shell: u32,
    window: &WindowInfo,
) -> io::Result<()> {
    let icon = window.icon.as_deref();
    let mut pixels = Vec::new();
    for pixel in icon.map_or(&[][..], |icon| &icon.pixels) {
        pixels.extend_from_slice(&pixel.to_ne_bytes());
    }
    connection.send(
        shell,
        protocol::SHELL_EVT_WINDOW_ICON,
        Arguments::new()
            .uint(window.client_id as u32)
            .uint((window.client_id >> 32) as u32)
            .uint(window.surface_id)
            .string(icon.and_then(|icon| icon.name.as_deref()).unwrap_or(""))
            .uint(icon.map_or(0, |icon| icon.size))
            .array(&pixels),
    )
}

/// Tells `crystal-capture` which of its frames are written.
fn send_capture_results(
    connection: &mut Connection,
    objects: &HashMap<u32, Object>,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    if !context.capture_client {
        return Ok(());
    }
    let Some(object) = objects
        .iter()
        .find_map(|(id, object)| matches!(object, Object::CrystalCapture).then_some(*id))
    else {
        return Ok(());
    };
    let results: Vec<_> = {
        let mut input = context.input.lock().unwrap();
        let (mine, rest): (VecDeque<_>, VecDeque<_>) = input
            .capture_results
            .drain(..)
            .partition(|result| result.0 == context.client_id);
        input.capture_results = rest;
        mine.into_iter().collect()
    };
    for (_, id, width, height, status) in results {
        connection.send(
            object,
            capture_wire::EVT_DONE,
            Arguments::new()
                .uint(id)
                .uint(width)
                .uint(height)
                .uint(status),
        )?;
    }
    Ok(())
}

fn send_shell_state(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    let has_shell = objects
        .values()
        .any(|object| matches!(object, Object::CrystalShell { .. }));
    if !has_shell {
        return Ok(());
    }
    let raw_surfaces = context.shared.lock().unwrap();
    let mut input = context.input.lock().unwrap();
    sync_surfaces_into_wm(&mut input, &raw_surfaces);
    let windows = raw_surfaces
        .iter()
        .filter(|window| {
            context.client_id != DESKTOP_CLIENT && window.kind == SurfaceKind::Application
        })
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
                pid: input
                    .client_pids
                    .get(&window.client_id)
                    .copied()
                    .unwrap_or(0),
                icon: window.icon.clone(),
            }
        })
        .collect::<Vec<_>>();
    let mut workspace_occupancy = input.wm.workspace_occupancy();
    for window in &windows {
        if (window.workspace as usize) < wm::WORKSPACE_COUNT {
            workspace_occupancy |= 1u16 << window.workspace;
        }
    }
    let workspace = input.active_workspace;
    let focus = input.keyboard_focus;
    let layout_mode = input.wm.layout_mode();
    let phone = if !input.wm.is_phone() {
        protocol::PHONE_OFF
    } else if input.wm.phone_front().is_some() {
        protocol::PHONE_APP
    } else {
        protocol::PHONE_HOME
    };
    let (panel_events, menu_events, media_keys, shortcut_events, system_bell): (
        Vec<_>,
        Vec<_>,
        Vec<_>,
        Vec<_>,
        Option<_>,
    ) = if context.client_id == SHELL_CLIENT {
        (
            input.panel_requests.drain(..).collect(),
            input.window_menu_requests.drain(..).collect(),
            input.media_keys.drain(..).collect(),
            input.shortcut_events.drain(..).collect(),
            input.system_bell.take(),
        )
    } else {
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), None)
    };
    drop(input);
    drop(raw_surfaces);
    let clipboard_snapshot = if context.client_id == SHELL_CLIENT {
        let clipboard = context.clipboard.lock().unwrap();
        Some((clipboard.history_generation, clipboard.history.clone()))
    } else {
        None
    };
    let wallpaper_luma_snapshot = if context.client_id == DESKTOP_CLIENT {
        let theme = context.theme.lock().unwrap();
        Some((
            theme.wallpaper_luma_generation,
            theme.wallpaper_luma.clone(),
        ))
    } else {
        None
    };
    let output_size = context.output_size.load(Ordering::Acquire);
    for (id, object) in objects.iter_mut() {
        let Object::CrystalShell {
            last_state,
            clipboard_generation,
            wallpaper_luma_generation,
        } = object
        else {
            continue;
        };
        let state = ShellState {
            windows: windows.clone(),
            workspace,
            focus,
            output_size,
            layout_mode,
            workspace_occupancy,
            phone,
        };
        if last_state.as_ref() != Some(&state) {
            connection.send(*id, protocol::SHELL_EVT_WINDOWS_CLEAR, Arguments::new())?;
            for window in &windows {
                connection.send(
                    *id,
                    protocol::SHELL_EVT_WINDOW,
                    Arguments::new()
                        .uint(window.client_id as u32)
                        .uint((window.client_id >> 32) as u32)
                        .uint(window.surface_id)
                        .uint(u32::from(window.workspace))
                        .uint(u32::from(window.minimized))
                        .string(&window.title)
                        .string(&window.app_id)
                        .uint(u32::from(window.maximized))
                        .uint(u32::from(window.fullscreen))
                        .uint(u32::from(window.floating))
                        .uint(window.pid),
                )?;
                let flags = u32::from(window.always_on_top) | (u32::from(window.pip) << 1);
                if flags != 0 {
                    connection.send(
                        *id,
                        protocol::SHELL_EVT_WINDOW_FLAGS,
                        Arguments::new()
                            .uint(window.client_id as u32)
                            .uint((window.client_id >> 32) as u32)
                            .uint(window.surface_id)
                            .uint(flags),
                    )?;
                }
                // Icons go out only when they change (or on the first state).
                let previous = last_state.as_ref().and_then(|last| {
                    last.windows
                        .iter()
                        .find(|old| {
                            (old.client_id, old.surface_id) == (window.client_id, window.surface_id)
                        })
                        .map(|old| old.icon.as_ref())
                });
                let changed = match (previous, window.icon.as_ref()) {
                    (Some(Some(old)), Some(new)) => !Arc::ptr_eq(old, new),
                    (Some(old), new) => old.is_some() != new.is_some(),
                    (None, new) => new.is_some(),
                };
                if changed {
                    send_window_icon(connection, *id, window)?;
                }
            }
            let (focus_client, focus_surface) = focus.unwrap_or((0, 0));
            connection.send(
                *id,
                protocol::SHELL_EVT_STATE,
                Arguments::new()
                    .uint(u32::from(workspace))
                    .uint(focus_client as u32)
                    .uint((focus_client >> 32) as u32)
                    .uint(focus_surface)
                    .uint((output_size >> 32) as u32)
                    .uint(output_size as u32)
                    .uint(layout_mode.as_u32())
                    .uint(u32::from(workspace_occupancy))
                    .uint(phone),
            )?;
            *last_state = Some(state);
        }
        for &panel in &panel_events {
            connection.send(
                *id,
                protocol::SHELL_EVT_OPEN_PANEL,
                Arguments::new().uint(panel),
            )?;
        }
        for &key in &media_keys {
            connection.send(
                *id,
                protocol::SHELL_EVT_MEDIA_KEY,
                Arguments::new().uint(key),
            )?;
        }
        if let Some((client, surface)) = system_bell {
            connection.send(
                *id,
                protocol::SHELL_EVT_SYSTEM_BELL,
                Arguments::new()
                    .uint(client as u32)
                    .uint((client >> 32) as u32)
                    .uint(surface),
            )?;
        }
        for &(shortcut_id, pressed) in &shortcut_events {
            connection.send(
                *id,
                protocol::SHELL_EVT_SHORTCUT_TRIGGERED,
                Arguments::new().uint(shortcut_id).uint(pressed),
            )?;
        }
        for &(client, surface, x, y) in &menu_events {
            connection.send(
                *id,
                protocol::SHELL_EVT_WINDOW_MENU,
                Arguments::new()
                    .uint(client as u32)
                    .uint((client >> 32) as u32)
                    .uint(surface)
                    .int(x)
                    .int(y),
            )?;
        }
        if let Some((generation, ref entries)) = clipboard_snapshot
            && *clipboard_generation != generation
        {
            connection.send(*id, protocol::SHELL_EVT_CLIPBOARD_CLEAR, Arguments::new())?;
            for entry in entries {
                let preview = truncate_utf8(&entry.text, MAX_CLIPBOARD_WIRE_BYTES);
                let thumb = entry.data.as_ref().and_then(|data| data.thumb.as_deref());
                connection.send(
                    *id,
                    protocol::SHELL_EVT_CLIPBOARD_ITEM,
                    Arguments::new()
                        .uint(entry.id as u32)
                        .uint((entry.id >> 32) as u32)
                        .uint(u32::from(entry.pinned))
                        .string(preview)
                        .uint(entry.kind)
                        .uint(thumb.map_or(0, |t| t.0))
                        .uint(thumb.map_or(0, |t| t.1))
                        .array(thumb.map_or(&[][..], |t| &t.2)),
                )?;
            }
            *clipboard_generation = generation;
        }
        if let Some((generation, ref luma)) = wallpaper_luma_snapshot
            && *wallpaper_luma_generation != generation
        {
            if let Some((width, height, bytes)) = luma {
                connection.send(
                    *id,
                    protocol::SHELL_EVT_WALLPAPER_LUMA,
                    Arguments::new().uint(*width).uint(*height).array(bytes),
                )?;
            }
            *wallpaper_luma_generation = generation;
        }
    }
    Ok(())
}

/// Runs `f` on the accessibility broker, then wakes the client threads it
/// queued work for (after the lock is released).
fn with_a11y<R>(context: &ClientContext<'_>, f: impl FnOnce(&mut A11yHub, u64) -> R) -> R {
    let (result, wake) = {
        let mut hub = context.a11y.hub.lock().unwrap();
        let result = f(&mut hub, context.client_id);
        (result, hub.take_wake())
    };
    for client in wake {
        context.bell.ring(client);
    }
    result
}

/// Like [`with_a11y`] for work that checks policy against the surface list
/// (lock order: surfaces, then the broker).
fn with_a11y_surfaces<R>(
    context: &ClientContext<'_>,
    f: impl FnOnce(&mut A11yHub, u64, &[SurfaceSnapshot]) -> R,
) -> R {
    let (result, wake) = {
        let surfaces = context.shared.lock().unwrap();
        let mut hub = context.a11y.hub.lock().unwrap();
        let result = f(&mut hub, context.client_id, &surfaces);
        (result, hub.take_wake())
    };
    for client in wake {
        context.bell.ring(client);
    }
    result
}

/// Sends `wl_display.error` for an accessibility protocol error, then fails
/// the connection.
fn a11y_error(connection: &mut Connection, object: u32, code: u32, message: &str) -> io::Error {
    let _ = connection.send(
        1,
        0,
        Arguments::new().object(object).uint(code).string(message),
    );
    protocol_error(message)
}

/// `crystal_a11y_provider_v1` requests. Everything here is untrusted.
fn dispatch_a11y_provider(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    mut message: Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    use a11y::wire::*;
    let id = message.sender_id;
    let mut reader = Reader::new(&message.body);
    match message.opcode {
        PROVIDER_REQ_DESTROY => {
            objects.remove(&id);
            connection.unregister_interface(id);
            with_a11y(context, super::a11y::A11yHub::provider_destroyed);
        }
        PROVIDER_REQ_SNAPSHOT => {
            let serial = reader.uint()?;
            let size = reader.uint()?;
            let fd = message
                .fds
                .pop()
                .ok_or_else(|| protocol_error("a11y snapshot missing fd"))?;
            let answer = with_a11y(context, |hub, client| {
                hub.take_answer(client, serial, a11y::Op::Snapshot)
            });
            let pending = match answer {
                a11y::Answer::Pending(pending) => pending,
                a11y::Answer::Expired => return Ok(()),
                a11y::Answer::Bad => {
                    return Err(a11y_error(
                        connection,
                        id,
                        PROVIDER_ERROR_BAD_SERIAL,
                        "a11y snapshot for a serial that is not pending",
                    ));
                }
            };
            // Synchronous and bounded: sealed memory, at most 1 MiB, read
            // with positioned I/O on this client's own thread.
            let file = File::from(fd);
            let rebuilt = a11y::rebuild(&file, size, pending.kind);
            drop(file);
            let error = match &rebuilt {
                Err(a11y::RebuildError::Unsealed) => {
                    Some((PROVIDER_ERROR_UNSEALED, "a11y snapshot memfd is not sealed"))
                }
                Err(a11y::RebuildError::TooLarge) => {
                    Some((PROVIDER_ERROR_TOO_LARGE, "a11y snapshot too large"))
                }
                _ => None,
            };
            with_a11y_surfaces(context, |hub, _, surfaces| {
                hub.deliver_snapshot(&pending, rebuilt, surfaces);
            });
            if let Some((code, text)) = error {
                return Err(a11y_error(connection, id, code, text));
            }
        }
        PROVIDER_REQ_CHANGED => {
            let surface = reader.uint()?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("a11y changed names no wl_surface"));
            }
            let count = context.a11y.changed.entry(surface).or_insert(0);
            *count += 1;
            if *count > a11y::FLOOD_LIMIT {
                return Err(a11y_error(
                    connection,
                    id,
                    PROVIDER_ERROR_FLOOD,
                    "a11y changed sent faster than the surface commits",
                ));
            }
            // Only the first per commit reaches consumers, and at most one
            // per window per CHANGE_INTERVAL; the rest are ignored until the
            // flood limit.
            if *count == 1 {
                let now = Instant::now();
                if with_a11y(context, |hub, client| {
                    hub.provider_changed(client, surface, now)
                }) {
                    context.a11y.changes_held = true;
                }
            }
        }
        PROVIDER_REQ_SET_PRIVATE => {
            let surface = reader.uint()?;
            if !matches!(objects.get(&surface), Some(Object::Surface { .. })) {
                return Err(protocol_error("a11y set_private names no wl_surface"));
            }
            with_a11y(context, |hub, client| {
                hub.provider_set_private(client, surface);
            });
        }
        PROVIDER_REQ_PERFORMED => {
            let serial = reader.uint()?;
            let result = reader.uint()?;
            let answer = with_a11y(context, |hub, client| {
                hub.take_answer(client, serial, a11y::Op::Perform)
            });
            match answer {
                a11y::Answer::Pending(pending) => {
                    with_a11y_surfaces(context, |hub, _, surfaces| {
                        hub.deliver_performed(&pending, result, surfaces);
                    });
                }
                a11y::Answer::Expired => {}
                a11y::Answer::Bad => {
                    return Err(a11y_error(
                        connection,
                        id,
                        PROVIDER_ERROR_BAD_SERIAL,
                        "a11y performed for a serial that is not pending",
                    ));
                }
            }
        }
        _ => return Err(protocol_error("invalid crystal_a11y_provider_v1 opcode")),
    }
    Ok(())
}

/// `crystal_a11y_consumer_v1` requests (only on consumer connections).
fn dispatch_a11y_consumer(
    connection: &mut Connection,
    message: &Message,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    use a11y::wire::*;
    let id = message.sender_id;
    let kind = context
        .a11y
        .kind
        .ok_or_else(|| protocol_error("a11y consumer on a non-consumer connection"))?;
    let mut reader = Reader::new(&message.body);
    if message.opcode == CONSUMER_REQ_HELLO {
        let claimed = reader.uint()?;
        if context.a11y.hello {
            return Err(a11y_error(
                connection,
                id,
                CONSUMER_ERROR_NO_HELLO,
                "second a11y hello",
            ));
        }
        if ConsumerKind::from_wire(claimed) != Some(kind) {
            return Err(a11y_error(
                connection,
                id,
                CONSUMER_ERROR_KIND_MISMATCH,
                "a11y hello names another consumer kind",
            ));
        }
        context.a11y.hello = true;
        with_a11y(context, super::a11y::A11yHub::consumer_hello);
        return Ok(());
    }
    if !context.a11y.hello {
        return Err(a11y_error(
            connection,
            id,
            CONSUMER_ERROR_NO_HELLO,
            "a11y request before hello",
        ));
    }
    let now = Instant::now();
    let window = |reader: &mut Reader| -> io::Result<u64> {
        Ok(a11y::wire::join(reader.uint()?, reader.uint()?))
    };
    match message.opcode {
        CONSUMER_REQ_SUBSCRIBE => {
            let window = window(&mut reader)?;
            let on = reader.uint()? != 0;
            with_a11y_surfaces(context, |hub, client, surfaces| {
                hub.consumer_subscribe(client, window, on, surfaces, now);
            });
        }
        CONSUMER_REQ_SNAPSHOT => {
            let serial = reader.uint()?;
            let window = window(&mut reader)?;
            with_a11y_surfaces(context, |hub, client, surfaces| {
                hub.consumer_snapshot(client, serial, window, surfaces, now);
            });
        }
        CONSUMER_REQ_PERFORM => {
            let serial = reader.uint()?;
            let window = window(&mut reader)?;
            let node = a11y::wire::join(reader.uint()?, reader.uint()?);
            let generation = a11y::wire::join(reader.uint()?, reader.uint()?);
            let code = reader.uint()?;
            let value = reader.string()?;
            let Some(action) = crystal_wayland::a11y::Action::from_wire(code) else {
                return Err(a11y_error(
                    connection,
                    id,
                    CONSUMER_ERROR_BAD_ACTION,
                    "unknown a11y action",
                ));
            };
            if value.len() > crystal_wayland::a11y::MAX_STRING_BYTES
                || (action != crystal_wayland::a11y::Action::SetValue && !value.is_empty())
            {
                return Err(a11y_error(
                    connection,
                    id,
                    CONSUMER_ERROR_BAD_VALUE,
                    "invalid a11y action value",
                ));
            }
            let request = a11y::PerformRequest {
                node,
                generation,
                action,
                value: value.to_owned(),
            };
            with_a11y_surfaces(context, |hub, client, surfaces| {
                hub.consumer_perform(client, serial, window, request, surfaces, now);
            });
        }
        _ => return Err(protocol_error("invalid crystal_a11y_consumer_v1 opcode")),
    }
    Ok(())
}

/// Sends queued broker work: provider events, the consumer's window list
/// and answers, and the shell's reading indicator. Costs one uncontended
/// lock for a client with nothing queued.
fn send_a11y_state(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    use a11y::wire::*;
    let provider = objects
        .iter()
        .find(|(_, object)| matches!(object, Object::A11yProvider))
        .map(|(&id, _)| id);
    if context.a11y.changes_held {
        let now = Instant::now();
        context.a11y.changes_held =
            with_a11y(context, |hub, client| hub.flush_changes(client, now));
    }
    if let Some(provider) = provider {
        let (subscriptions, events) =
            with_a11y(context, super::a11y::A11yHub::take_provider_events);
        let alive = |surface: &u32| matches!(objects.get(surface), Some(Object::Surface { .. }));
        for (surface, on) in subscriptions {
            if alive(&surface) {
                connection.send(
                    provider,
                    PROVIDER_EVT_SUBSCRIBE,
                    Arguments::new().object(surface).uint(u32::from(on)),
                )?;
            }
        }
        for event in events {
            match event {
                a11y::ProviderEvent::SnapshotRequest { serial, surface } if alive(&surface) => {
                    connection.send(
                        provider,
                        PROVIDER_EVT_SNAPSHOT_REQUEST,
                        Arguments::new().uint(serial).object(surface),
                    )?;
                }
                a11y::ProviderEvent::Perform {
                    serial,
                    surface,
                    node,
                    generation,
                    action,
                    value,
                } if alive(&surface) => {
                    let (node_lo, node_hi) = split(node);
                    let (generation_lo, generation_hi) = split(generation);
                    connection.send(
                        provider,
                        PROVIDER_EVT_PERFORM,
                        Arguments::new()
                            .uint(serial)
                            .object(surface)
                            .uint(node_lo)
                            .uint(node_hi)
                            .uint(generation_lo)
                            .uint(generation_hi)
                            .uint(action)
                            .string(&value),
                    )?;
                }
                // Its surface is gone; the request times out.
                _ => {}
            }
        }
    }
    let consumer = objects
        .iter()
        .find(|(_, object)| matches!(object, Object::A11yConsumer))
        .map(|(&id, _)| id);
    if let Some(consumer) = consumer.filter(|_| context.a11y.hello) {
        let now = Instant::now();
        let (windows, events) = {
            let surfaces = context.shared.lock().unwrap();
            let focus = context.input.lock().unwrap().keyboard_focus;
            let mut hub = context.a11y.hub.lock().unwrap();
            hub.expire(context.client_id, now);
            let windows = hub.consumer_windows(context.client_id, &surfaces, focus);
            let events = hub.take_consumer_events(context.client_id);
            let wake = hub.take_wake();
            drop(hub);
            drop(surfaces);
            for client in wake {
                context.bell.ring(client);
            }
            (windows, events)
        };
        if let Some((views, focused)) = windows {
            let mut gone: Vec<u64> = context
                .a11y
                .windows_sent
                .keys()
                .filter(|id| !views.iter().any(|view| view.id == **id))
                .copied()
                .collect();
            gone.sort_unstable();
            for window in gone {
                context.a11y.windows_sent.remove(&window);
                let (lo, hi) = split(window);
                connection.send(
                    consumer,
                    CONSUMER_EVT_WINDOW_REMOVED,
                    Arguments::new().uint(lo).uint(hi),
                )?;
            }
            for view in views {
                if context.a11y.windows_sent.get(&view.id) == Some(&view) {
                    continue;
                }
                let (lo, hi) = split(view.id);
                connection.send(
                    consumer,
                    CONSUMER_EVT_WINDOW,
                    Arguments::new()
                        .uint(lo)
                        .uint(hi)
                        .string(&view.app_id)
                        .string(&view.title)
                        .uint(u32::from(view.trusted))
                        .uint(u32::from(view.focused)),
                )?;
                context.a11y.windows_sent.insert(view.id, view);
            }
            if context.a11y.focus_sent != focused {
                context.a11y.focus_sent = focused;
                let (lo, hi) = split(focused);
                connection.send(
                    consumer,
                    CONSUMER_EVT_FOCUS,
                    Arguments::new().uint(lo).uint(hi),
                )?;
            }
        }
        for event in events {
            match event {
                a11y::ConsumerEvent::Snapshot {
                    serial, file, size, ..
                } => {
                    connection.send_fd(
                        consumer,
                        CONSUMER_EVT_SNAPSHOT,
                        Arguments::new().uint(serial).uint(size),
                        file.as_fd(),
                    )?;
                }
                a11y::ConsumerEvent::Result { serial, outcome } => {
                    connection.send(
                        consumer,
                        CONSUMER_EVT_RESULT,
                        Arguments::new().uint(serial).uint(outcome),
                    )?;
                }
                a11y::ConsumerEvent::Changed(window) => {
                    let (lo, hi) = split(window);
                    connection.send(
                        consumer,
                        CONSUMER_EVT_CHANGED,
                        Arguments::new().uint(lo).uint(hi),
                    )?;
                }
                a11y::ConsumerEvent::Denied { window, reason } => {
                    let (lo, hi) = split(window);
                    connection.send(
                        consumer,
                        CONSUMER_EVT_DENIED,
                        Arguments::new().uint(lo).uint(hi).uint(reason),
                    )?;
                }
                a11y::ConsumerEvent::Command(command) => {
                    connection.send(
                        consumer,
                        CONSUMER_EVT_COMMAND,
                        Arguments::new().uint(command),
                    )?;
                }
                a11y::ConsumerEvent::Removed(window) => {
                    // Never sent as a window, or sent and since removed:
                    // either way the consumer must not keep it.
                    context.a11y.windows_sent.remove(&window);
                    let (lo, hi) = split(window);
                    connection.send(
                        consumer,
                        CONSUMER_EVT_WINDOW_REMOVED,
                        Arguments::new().uint(lo).uint(hi),
                    )?;
                }
            }
        }
    }
    if context.client_id == SHELL_CLIENT {
        let shell = objects
            .iter()
            .find(|(_, object)| matches!(object, Object::CrystalShell { .. }))
            .map(|(&id, _)| id);
        if let Some(shell) = shell {
            let kinds = context
                .a11y
                .hub
                .lock()
                .unwrap()
                .reading_kinds_at(Instant::now());
            if kinds != context.a11y.reading_sent {
                context.a11y.reading_sent = kinds;
                connection.send(
                    shell,
                    protocol::SHELL_EVT_A11Y_READING,
                    Arguments::new().uint(u32::from(kinds != 0)).uint(kinds),
                )?;
            }
        }
    }
    Ok(())
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn send_theme_state(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &ClientContext<'_>,
) -> io::Result<()> {
    let (global, owned_surfaces, compact) = {
        let theme = context.theme.lock().unwrap();
        let owned = theme
            .surfaces
            .iter()
            .filter_map(|(&(client, surface), &wire)| {
                (client == context.client_id).then_some((surface, wire))
            })
            .collect::<Vec<_>>();
        (theme.global, owned, theme.compact)
    };
    let live_surfaces = objects
        .iter()
        .filter_map(|(&id, object)| matches!(object, Object::Surface { .. }).then_some(id))
        .collect::<HashSet<_>>();
    for (&id, object) in objects.iter_mut() {
        let Object::CrystalTheme {
            version,
            last_state,
            last_surfaces,
            last_layout,
        } = object
        else {
            continue;
        };
        if *version >= 2 && *last_layout != Some(compact) {
            let layout = if compact {
                protocol::LAYOUT_COMPACT
            } else {
                protocol::LAYOUT_DESKTOP
            };
            connection.send(
                id,
                protocol::THEME_EVT_LAYOUT,
                Arguments::new().uint(layout),
            )?;
            *last_layout = Some(compact);
        }
        if *last_state != Some(global) {
            connection.send(
                id,
                protocol::THEME_EVT_TOKENS,
                Arguments::new()
                    .uint(global.side)
                    .uint(global.k)
                    .uint(global.luma)
                    .uint(global.accent)
                    .uint(global.flags),
            )?;
            *last_state = Some(global);
        }
        last_surfaces.retain(|surface_id, _| live_surfaces.contains(surface_id));
        for &(surface_id, wire) in &owned_surfaces {
            if !live_surfaces.contains(&surface_id) {
                continue;
            }
            if last_surfaces.get(&surface_id) != Some(&wire) {
                connection.send(
                    id,
                    protocol::THEME_EVT_SURFACE_TOKENS,
                    Arguments::new()
                        .object(surface_id)
                        .uint(wire.side)
                        .uint(wire.k)
                        .uint(wire.luma)
                        .uint(wire.accent)
                        .uint(wire.flags),
                )?;
                last_surfaces.insert(surface_id, wire);
            }
        }
    }
    Ok(())
}

fn integer_output_scale(scale_120: u32) -> i32 {
    scale_120.max(120).div_ceil(120) as i32
}

fn send_output(
    connection: &mut Connection,
    id: u32,
    physical_size: u64,
    scale_120: u32,
    refresh_mhz: u32,
    version: u32,
) -> io::Result<()> {
    let refresh_mhz = match refresh_mhz {
        0 => DEFAULT_REFRESH_MHZ,
        refresh => refresh,
    };
    let width = (physical_size >> 32) as i32;
    let height = physical_size as u32 as i32;
    let int_scale = integer_output_scale(scale_120);
    connection.send(
        id,
        0,
        Arguments::new()
            .int(0)
            .int(0)
            .int(300)
            .int(170)
            .int(0)
            .string("Crystal")
            .string("Virtual Output")
            .int(0),
    )?;
    connection.send(
        id,
        1,
        Arguments::new()
            .uint(3)
            .int(width)
            .int(height)
            .int(refresh_mhz as i32),
    )?;
    if version >= 2 {
        connection.send(id, 3, Arguments::new().int(int_scale))?;
    }
    if version >= 4 {
        connection.send(id, 4, Arguments::new().string("Crystal-0"))?;
        connection.send(id, 5, Arguments::new().string("Crystal Virtual Output"))?;
    }
    if version >= 2 {
        connection.send(id, 2, Arguments::new())?;
    }
    Ok(())
}

fn send_pending_output(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    let (color_generation, color) = *context.gpu.color.lock().unwrap();
    if color_generation != context.last_color_generation {
        context.last_color_generation = color_generation;
        color_management::send_output_changed(connection, objects, &color)?;
    }
    let size = context.output_size.load(Ordering::Acquire);
    let phys_size = context.physical_output_size.load(Ordering::Acquire);
    let scale_120 = context.output_scale_120.load(Ordering::Acquire);
    let size_changed = size != context.last_output_size;
    let phys_changed = phys_size != context.last_physical_output_size;
    let scale_changed = scale_120 != context.last_output_scale_120;
    let refresh = context.gpu.refresh.load(Ordering::Acquire);
    let refresh_changed = std::mem::replace(&mut context.last_refresh, refresh) != refresh;
    if !size_changed && !phys_changed && !scale_changed && !refresh_changed {
        return Ok(());
    }
    let outputs = objects
        .iter()
        .filter_map(|(id, object)| match object {
            Object::Output { version } => Some((*id, *version)),
            _ => None,
        })
        .collect::<Vec<_>>();
    for (id, version) in outputs {
        send_output(connection, id, phys_size, scale_120, refresh, version)?;
    }
    if scale_changed {
        let fractional_ids: Vec<u32> = objects
            .iter()
            .filter_map(|(id, object)| {
                matches!(object, Object::FractionalScale { .. }).then_some(*id)
            })
            .collect();
        for id in fractional_ids {
            connection.send(id, 0, Arguments::new().uint(scale_120))?;
        }
        let has_compositor_v6 = objects
            .values()
            .any(|object| matches!(object, Object::Compositor { version } if *version >= 6));
        if has_compositor_v6 {
            let int_scale = integer_output_scale(scale_120);
            let surface_ids: Vec<u32> = objects
                .iter()
                .filter_map(|(id, object)| matches!(object, Object::Surface { .. }).then_some(*id))
                .collect();
            for id in surface_ids {
                connection.send(id, 2, Arguments::new().int(int_scale))?;
            }
        }
    }
    if size_changed {
        let configured = objects
            .iter()
            .filter_map(|(id, object)| match object {
                Object::XdgToplevel {
                    xdg_surface,
                    maximized,
                    fullscreen,
                    ..
                } if *maximized || *fullscreen => {
                    Some((*id, *xdg_surface, *maximized, *fullscreen))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        for (toplevel, xdg_surface, maximized, fullscreen) in configured {
            configure_window(
                connection,
                objects,
                toplevel,
                xdg_surface,
                maximized,
                fullscreen,
                context,
            )?;
        }
    }
    context.last_output_size = size;
    context.last_physical_output_size = phys_size;
    context.last_output_scale_120 = scale_120;
    Ok(())
}

fn send_pending_keymap(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    keymap: &Mutex<Option<Keymap>>,
) -> io::Result<()> {
    let Some(keymap) = keymap.lock().unwrap().as_ref().map(|keymap| {
        (
            keymap.format,
            keymap.file.try_clone(),
            keymap.size,
            keymap.repeat,
            keymap.generation,
        )
    }) else {
        return Ok(());
    };
    let (format, file, size, repeat, generation) = keymap;
    let file = file?;
    for (id, object) in objects.iter_mut() {
        if let Object::Keyboard {
            keymap_sent,
            version,
        } = object
            && *keymap_sent != generation
        {
            connection.send_fd(
                *id,
                0,
                Arguments::new().uint(format).uint(size),
                file.as_fd(),
            )?;
            // `repeat_info` arrived in version 4.
            if *version >= 4 {
                connection.send(*id, 5, Arguments::new().int(repeat.0).int(repeat.1))?;
            }
            *keymap_sent = generation;
        }
    }
    Ok(())
}

fn send_pending_input(
    connection: &mut Connection,
    objects: &mut HashMap<u32, Object>,
    context: &mut ClientContext<'_>,
) -> io::Result<()> {
    // Every wl_pointer and wl_keyboard the client holds gets the events
    // (Firefox binds a second seat whose pointer GTK never reads).
    let mut pointers = objects
        .iter()
        .filter_map(|(id, object)| matches!(object, Object::Pointer { .. }).then_some(*id))
        .collect::<Vec<_>>();
    pointers.sort_unstable();
    // From version 5 a client applies pointer events only at `frame`
    // (GTK, Qt, Chromium, and Firefox ignore an unframed scroll).
    let framed = pointers
        .iter()
        .copied()
        .filter(|id| matches!(objects.get(id), Some(Object::Pointer { version }) if *version >= 5))
        .collect::<Vec<_>>();
    let mut keyboards = objects
        .iter()
        .filter_map(|(id, object)| matches!(object, Object::Keyboard { .. }).then_some(*id))
        .collect::<Vec<_>>();
    keyboards.sort_unstable();
    let events = context
        .input
        .lock()
        .unwrap()
        .queues
        .remove(&context.client_id)
        .unwrap_or_default();
    for event in events {
        let mut pointer_event = matches!(
            event,
            RoutedInput::PointerEnter { .. }
                | RoutedInput::PointerLeave { .. }
                | RoutedInput::PointerMotion { .. }
                | RoutedInput::PointerButton { .. }
                | RoutedInput::PointerAxis { .. }
        );
        match event {
            RoutedInput::PointerEnter { surface, x, y } => {
                if !objects.contains_key(&surface) {
                    continue;
                }
                context.pointer_surface = Some(surface);
                let (x, y) = to_buffer_space(context, Some(surface), x, y);
                if !pointers.is_empty() {
                    let serial = next_serial(context);
                    for &id in &pointers {
                        connection.send(
                            id,
                            0,
                            Arguments::new()
                                .uint(serial)
                                .object(surface)
                                .int(to_fixed(x))
                                .int(to_fixed(y)),
                        )?;
                    }
                }
                let mut activated = Vec::new();
                let mut lock_surface = false;
                for (&obj_id, obj) in objects.iter_mut() {
                    match obj {
                        Object::LockedPointer {
                            surface: s,
                            lifetime,
                            active,
                        } if *s == surface && !*active && *lifetime == 2 => {
                            *active = true;
                            lock_surface = true;
                            activated.push(obj_id);
                        }
                        Object::ConfinedPointer {
                            surface: s,
                            lifetime,
                            active,
                        } if *s == surface && !*active && *lifetime == 2 => {
                            *active = true;
                            activated.push(obj_id);
                        }
                        _ => {}
                    }
                }
                if !activated.is_empty() {
                    if lock_surface {
                        context.input.lock().unwrap().pointer_lock =
                            Some((context.client_id, surface));
                    }
                    for obj_id in activated {
                        connection.send(obj_id, 0, Arguments::new())?;
                    }
                }
            }
            RoutedInput::PointerLeave { surface } => {
                if objects.contains_key(&surface) {
                    if !pointers.is_empty() {
                        let serial = next_serial(context);
                        for &id in &pointers {
                            connection.send(
                                id,
                                1,
                                Arguments::new().uint(serial).object(surface),
                            )?;
                        }
                    }
                } else {
                    pointer_event = false;
                }
                let mut deactivated = Vec::new();
                for (&obj_id, obj) in objects.iter_mut() {
                    match obj {
                        Object::LockedPointer {
                            surface: s, active, ..
                        }
                        | Object::ConfinedPointer {
                            surface: s, active, ..
                        } if *s == surface && *active => {
                            *active = false;
                            deactivated.push(obj_id);
                        }
                        _ => {}
                    }
                }
                if !deactivated.is_empty() {
                    let mut hub = context.input.lock().unwrap();
                    if hub.pointer_lock == Some((context.client_id, surface)) {
                        hub.pointer_lock = None;
                    }
                    drop(hub);
                    for obj_id in deactivated {
                        connection.send(obj_id, 1, Arguments::new())?;
                    }
                }
            }
            RoutedInput::PointerMotion { x, y } => {
                let (x, y) = to_buffer_space(context, context.pointer_surface, x, y);
                for &id in &pointers {
                    connection.send(
                        id,
                        2,
                        Arguments::new().uint(0).int(to_fixed(x)).int(to_fixed(y)),
                    )?;
                }
            }
            RoutedInput::PointerButton { button, pressed } => {
                if !pointers.is_empty() {
                    let serial = next_serial(context);
                    if pressed {
                        context.last_pointer_button_serial = Some(serial);
                    }
                    for &id in &pointers {
                        connection.send(
                            id,
                            3,
                            Arguments::new()
                                .uint(serial)
                                .uint(0)
                                .uint(button)
                                .uint(u32::from(pressed)),
                        )?;
                    }
                }
            }
            RoutedInput::PointerAxis { axis, value } => {
                for &id in &pointers {
                    let version = match objects.get(&id) {
                        Some(Object::Pointer { version }) => *version,
                        _ => 1,
                    };
                    if version >= 5 {
                        connection.send(id, 6, Arguments::new().uint(0))?;
                    }
                    if version >= 8 {
                        let v120 = (value * 12.0).round() as i32;
                        connection.send(id, 9, Arguments::new().uint(axis).int(v120))?;
                    }
                    if version >= 9 {
                        connection.send(id, 10, Arguments::new().uint(axis).uint(0))?;
                    }
                    connection.send(
                        id,
                        4,
                        Arguments::new().uint(0).uint(axis).int(to_fixed(value)),
                    )?;
                }
            }
            RoutedInput::RelativePointerMotion { dx, dy } => {
                let rel_pointers: Vec<u32> = objects
                    .iter()
                    .filter_map(|(id, obj)| matches!(obj, Object::RelativePointer).then_some(*id))
                    .collect();
                if !rel_pointers.is_empty() {
                    let dx_fixed = to_fixed(dx);
                    let dy_fixed = to_fixed(dy);
                    for id in rel_pointers {
                        connection.send(
                            id,
                            0,
                            Arguments::new()
                                .uint(0)
                                .uint(0)
                                .int(dx_fixed)
                                .int(dy_fixed)
                                .int(dx_fixed)
                                .int(dy_fixed),
                        )?;
                    }
                }
            }
            RoutedInput::KeyboardEnter { surface } => {
                if !objects.contains_key(&surface) {
                    continue;
                }
                // Wayland requires sending the current wl_data_device.selection
                // immediately before wl_keyboard.enter so focused clients (GTK,
                // Qt, Firefox, Chrome, Crystal apps) always see the clipboard.
                let (current_selection, current_primary) = {
                    let clipboard = context.clipboard.lock().unwrap();
                    (
                        clipboard.selection.clone(),
                        clipboard.primary_selection.clone(),
                    )
                };
                if current_selection.is_some() {
                    send_selection_offer(connection, objects, context, current_selection)?;
                }
                if current_primary.is_some() {
                    send_primary_selection_offer(connection, objects, context, current_primary)?;
                }
                if !keyboards.is_empty() {
                    let serial = next_serial(context);
                    for &id in &keyboards {
                        connection.send(
                            id,
                            1,
                            Arguments::new().uint(serial).object(surface).array(&[]),
                        )?;
                    }
                }
                input_method::enter(connection, objects, surface)?;
            }
            RoutedInput::KeyboardLeave { surface } => {
                if !objects.contains_key(&surface) {
                    continue;
                }
                if !keyboards.is_empty() {
                    let serial = next_serial(context);
                    for &id in &keyboards {
                        connection.send(id, 2, Arguments::new().uint(serial).object(surface))?;
                    }
                }
                input_method::leave(connection, objects, surface)?;
            }
            RoutedInput::Key { key, pressed } => {
                if !keyboards.is_empty() {
                    let serial = next_serial(context);
                    for &id in &keyboards {
                        connection.send(
                            id,
                            3,
                            Arguments::new()
                                .uint(serial)
                                .uint(0)
                                .uint(key)
                                .uint(u32::from(pressed)),
                        )?;
                    }
                }
            }
            RoutedInput::Modifiers {
                depressed,
                latched,
                locked,
                group,
            } => {
                if !keyboards.is_empty() {
                    let serial = next_serial(context);
                    for &id in &keyboards {
                        connection.send(
                            id,
                            4,
                            Arguments::new()
                                .uint(serial)
                                .uint(depressed)
                                .uint(latched)
                                .uint(locked)
                                .uint(group),
                        )?;
                    }
                }
            }
            RoutedInput::Close { surface } => {
                let top = objects.values().find_map(|object| match object {
                    Object::XdgSurface {
                        surface: xdg_surface,
                        toplevel: Some(top),
                        ..
                    } if *xdg_surface == surface => Some(*top),
                    _ => None,
                });
                if let Some(top) = top {
                    connection.send(top, 1, Arguments::new())?;
                }
            }
            RoutedInput::Configure {
                surface,
                width,
                height,
            } => {
                let target = objects.iter().find_map(|(id, object)| match object {
                    Object::XdgSurface {
                        surface: xdg_surface,
                        toplevel: Some(top),
                        ..
                    } if *xdg_surface == surface => Some((*id, *top)),
                    _ => None,
                });
                if let Some((xdg, top)) = target {
                    // Activated, plus resizing while a resize drag lasts and
                    // tiled edges when tiled (so GTK/Firefox drop CSD shadows
                    // and size strictly to the tile).
                    let (resizing, tiled) = {
                        let input = context.input.lock().unwrap();
                        (
                            input.resizing.is_some_and(|resize| {
                                (resize.client, resize.surface) == (context.client_id, surface)
                            }),
                            input.wm.is_window_tiled((context.client_id, surface)),
                        )
                    };
                    let toplevel_version = match objects.get(&top) {
                        Some(Object::XdgToplevel { version, .. }) => *version,
                        _ => 1,
                    };
                    let mut states = 4u32.to_ne_bytes().to_vec();
                    if resizing {
                        states.extend(3u32.to_ne_bytes());
                    }
                    if tiled && toplevel_version >= 2 {
                        for state in 5u32..=8 {
                            states.extend(state.to_ne_bytes());
                        }
                    }
                    connection.send(
                        top,
                        0,
                        Arguments::new()
                            .int(width as i32)
                            .int(height as i32)
                            .array(&states),
                    )?;
                    let serial = next_serial(context);
                    if let Some(Object::XdgSurface {
                        configure_serial,
                        acked,
                        ..
                    }) = objects.get_mut(&xdg)
                    {
                        *configure_serial = Some(serial);
                        *acked = false;
                    }
                    connection.send(xdg, 0, Arguments::new().uint(serial))?;
                }
            }
            RoutedInput::WindowState {
                surface,
                maximized,
                fullscreen,
            } => {
                let target = objects.iter().find_map(|(id, object)| match object {
                    Object::XdgSurface {
                        surface: xdg_surface,
                        toplevel: Some(top),
                        ..
                    } if *xdg_surface == surface => Some((*id, *top)),
                    _ => None,
                });
                if let Some((xdg, top)) = target {
                    let (max, full) = match objects.get_mut(&top) {
                        Some(Object::XdgToplevel {
                            maximized: current_max,
                            fullscreen: current_full,
                            ..
                        }) => {
                            if let Some(value) = maximized {
                                *current_max = value;
                            }
                            if let Some(value) = fullscreen {
                                *current_full = value;
                            }
                            (*current_max, *current_full)
                        }
                        _ => continue,
                    };
                    configure_window(connection, objects, top, xdg, max, full, context)?;
                }
            }
        }
        if pointer_event {
            for &id in &framed {
                connection.send(id, 5, Arguments::new())?;
            }
        }
    }
    Ok(())
}

fn next_serial(context: &mut ClientContext<'_>) -> u32 {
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
fn shown_input_region(context: &ClientContext<'_>, surface: u32) -> Option<InputRegion> {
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

fn to_buffer_space(
    context: &ClientContext<'_>,
    surface: Option<u32>,
    x: f64,
    y: f64,
) -> (f64, f64) {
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
fn ensure_new_id(objects: &HashMap<u32, Object>, id: u32) -> io::Result<()> {
    if id == 0 || objects.contains_key(&id) {
        Err(protocol_error("invalid new object id"))
    } else {
        Ok(())
    }
}
fn protocol_error(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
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
mod input_method_tests;

#[cfg(test)]
mod tests {
    /// Globals every client sees (the shell and dma-buf add one each).
    const PUBLIC_GLOBALS: usize = 34;
    use super::*;
    use crystal_sys::fd::AsFd;
    use std::io::{Read, Seek, SeekFrom, Write};

    /// A 40×30 SHM buffer (offset by 2 rows in its pool) with `drawn`
    /// pixels set to their index + 1.
    fn trim_buffer(drawn: &[(usize, usize)]) -> Buffer {
        let (width, height) = (40usize, 30usize);
        let mut bytes = vec![0u8; (height + 2) * width * 4];
        for &(x, y) in drawn {
            let at = ((y + 2) * width + x) * 4;
            bytes[at..at + 4].copy_from_slice(&((y * width + x) as u32 + 1).to_ne_bytes());
        }
        let mut file = memfd().unwrap();
        file.write_all(&bytes).unwrap();
        Buffer {
            file,
            offset: 2 * width * 4,
            width: width as u32,
            height: height as u32,
            stride: width * 4,
            size: width * height * 4,
            argb: true,
        }
    }

    fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn desktop_layer_keeps_only_its_drawn_part() {
        let full = rect(0, 0, 40, 30);
        let shape = (40, (0, 0));
        let buffer = trim_buffer(&[(5, 4), (9, 12)]);
        let (pixels, history, bounds) = read_trimmed(&buffer, shape, full, None, None).unwrap();
        assert_eq!(bounds, rect(5, 4, 5, 9));
        assert_eq!(pixels.len(), 45);
        assert_eq!(pixels[0], 4 * 40 + 5 + 1);
        assert_eq!(pixels[8 * 5 + 4], 12 * 40 + 9 + 1);

        // Drawing inside the box updates it in place.
        let buffer = trim_buffer(&[(5, 4), (9, 12), (7, 6)]);
        let previous = Some((Arc::clone(&pixels), history.clone(), bounds));
        let damage = Some(rect(6, 5, 10, 3));
        let (inside, inside_history, same) =
            read_trimmed(&buffer, shape, full, damage, previous).unwrap();
        assert_eq!(same, bounds);
        assert_eq!(inside[2 * 5 + 2], 6 * 40 + 7 + 1);
        assert_eq!(inside_history.since(&history), Some(rect(1, 1, 4, 3)));

        // Drawing outside it grows the box around the old contents.
        let buffer = trim_buffer(&[(5, 4), (9, 12), (30, 25)]);
        let previous = Some((pixels, history.clone(), bounds));
        let (grown, grown_history, wider) =
            read_trimmed(&buffer, shape, full, Some(rect(28, 20, 4, 8)), previous).unwrap();
        assert_eq!(wider, rect(5, 4, 26, 22));
        assert_eq!(grown.len(), 26 * 22);
        assert_eq!(grown[0], 4 * 40 + 5 + 1);
        assert_eq!(grown[21 * 26 + 25], 25 * 40 + 30 + 1);
        assert_eq!(grown_history.since(&history), Some(rect(0, 0, 26, 22)));

        // Clearing an edge shrinks it back.
        let buffer = trim_buffer(&[(5, 4), (9, 12)]);
        let previous = Some((grown, grown_history, wider));
        let (_, _, shrunk) =
            read_trimmed(&buffer, shape, full, Some(rect(28, 20, 4, 8)), previous).unwrap();
        assert_eq!(shrunk, bounds);

        // Nothing drawn keeps one transparent pixel.
        let (empty, _, bounds) = read_trimmed(&trim_buffer(&[]), shape, full, None, None).unwrap();
        assert_eq!((&*empty, bounds), (&[0u32][..], rect(0, 0, 1, 1)));
    }

    #[test]
    fn shm_buffer_width_cannot_wrap_past_the_stride_check() {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let thread = std::thread::spawn(move || {
            serve_client(
                server_stream,
                9,
                false,
                ClientShared {
                    bell: Arc::default(),
                    surfaces: Arc::default(),
                    presentation: Arc::default(),
                    presented_at: Arc::default(),
                    keymap: Arc::default(),
                    output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                    physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                    output_scale_120: Arc::new(AtomicU32::new(120)),
                    input: Arc::default(),
                    clipboard: Arc::default(),
                    theme: Arc::default(),
                    gpu: GpuShared::default(),
                    a11y: Arc::default(),
                },
            )
        });
        let mut client = Connection::from_stream(client_stream).unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        client
            .send(
                2,
                0,
                Arguments::new().uint(2).string("wl_shm").uint(1).new_id(3),
            )
            .unwrap();
        let file = memfd().unwrap();
        file.set_len(64).unwrap();
        client
            .send_fd(3, 0, Arguments::new().new_id(4).int(64), file.as_fd())
            .unwrap();
        // width * 4 wraps to 0 in 32 bits, so a 4-byte stride once passed.
        client
            .send(
                4,
                0,
                Arguments::new()
                    .new_id(5)
                    .int(0)
                    .int(0x4000_0000)
                    .int(1)
                    .int(4)
                    .uint(1),
            )
            .unwrap();
        let error = thread.join().unwrap().unwrap_err();
        assert!(error.to_string().contains("SHM buffer geometry"), "{error}");
    }

    #[test]
    fn shm_client_commits_owned_surface_copy() {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = Arc::new(Mutex::new(Vec::new()));
        let server_shared = Arc::clone(&shared);
        let presentation = Arc::new(AtomicU64::new(0));
        let server_presentation = Arc::clone(&presentation);
        let mut keymap_file = memfd().unwrap();
        let keymap_bytes = b"xkb_keymap {}\0";
        keymap_file.write_all(keymap_bytes).unwrap();
        keymap_file.seek(SeekFrom::Start(0)).unwrap();
        let keymap = Arc::new(Mutex::new(Some(Keymap {
            format: 1,
            file: keymap_file,
            size: keymap_bytes.len() as u32,
            repeat: DEFAULT_REPEAT,
            generation: 1,
        })));
        let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
        let input = Arc::new(Mutex::new(InputHub::default()));
        let test_input = Arc::clone(&input);
        let thread = std::thread::spawn(move || {
            serve_client(
                server_stream,
                7,
                false,
                ClientShared {
                    bell: Arc::default(),
                    surfaces: server_shared,
                    presentation: server_presentation,
                    presented_at: Arc::new(AtomicU64::new(0)),
                    keymap,
                    physical_output_size: Arc::clone(&output_size),
                    output_scale_120: Arc::new(AtomicU32::new(120)),
                    output_size,
                    input,
                    clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
                    theme: Arc::default(),
                    gpu: GpuShared::default(),
                    a11y: Arc::default(),
                },
            )
        });
        let mut client = Connection::from_stream(client_stream).unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        for _ in 0..PUBLIC_GLOBALS {
            assert_eq!(client.receive().unwrap().sender_id, 2);
        }
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(1)
                    .string("wl_compositor")
                    .uint(4)
                    .new_id(3),
            )
            .unwrap();
        client.send(3, 0, Arguments::new().new_id(4)).unwrap();
        client.send(3, 1, Arguments::new().new_id(15)).unwrap();
        client
            .send(15, 1, Arguments::new().int(0).int(0).int(2).int(2))
            .unwrap();
        client.send(4, 5, Arguments::new().object(15)).unwrap();
        client.send(15, 0, Arguments::new()).unwrap();
        client
            .send(
                2,
                0,
                Arguments::new().uint(2).string("wl_shm").uint(1).new_id(5),
            )
            .unwrap();
        let mut file = memfd().unwrap();
        file.set_len(16).unwrap();
        file.write_all(&[
            0x33, 0x22, 0x11, 0xff, 0x66, 0x55, 0x44, 0xff, 0x99, 0x88, 0x77, 0xff, 0xcc, 0xbb,
            0xaa, 0xff,
        ])
        .unwrap();
        file.seek(SeekFrom::Start(0)).unwrap();
        // Created too small and then grown, as Chromium and GTK do.
        client
            .send_fd(5, 0, Arguments::new().new_id(6).int(8), file.as_fd())
            .unwrap();
        client.send(6, 2, Arguments::new().int(16)).unwrap();
        client
            .send(
                6,
                0,
                Arguments::new()
                    .new_id(7)
                    .int(0)
                    .int(2)
                    .int(2)
                    .int(8)
                    .uint(1),
            )
            .unwrap();
        client
            .send(4, 1, Arguments::new().object(7).int(0).int(0))
            .unwrap();
        client.send(4, 6, Arguments::new()).unwrap();
        for _ in 0..50 {
            if !shared.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let surfaces = shared.lock().unwrap();
        assert_eq!(surfaces.len(), 1);
        assert_eq!(
            &*surfaces[0].pixels,
            &[0xff112233, 0xff445566, 0xff778899, 0xffaabbcc]
        );
        drop(surfaces);
        // wl_region#15 was destroyed -> wl_display.delete_id(15), then wl_shm
        // announces its two formats, then the buffer is released.
        let del_region = client.receive().unwrap();
        assert_eq!((del_region.sender_id, del_region.opcode), (1, 1));
        assert_eq!(Reader::new(&del_region.body).uint().unwrap(), 15);
        for format in [0, 1] {
            let event = client.receive().unwrap();
            assert_eq!((event.sender_id, event.opcode), (5, 0));
            assert_eq!(Reader::new(&event.body).uint().unwrap(), format);
        }
        assert_eq!(client.receive().unwrap().sender_id, 7);
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(3)
                    .string("xdg_wm_base")
                    .uint(6)
                    .new_id(8),
            )
            .unwrap();
        client.send(3, 0, Arguments::new().new_id(9)).unwrap();
        client
            .send(8, 2, Arguments::new().new_id(10).object(9))
            .unwrap();
        client.send(10, 1, Arguments::new().new_id(11)).unwrap();
        client
            .send(11, 2, Arguments::new().string("Test Window"))
            .unwrap();
        // The first configure answers the initial (bufferless) commit.
        client.send(9, 6, Arguments::new()).unwrap();
        assert_eq!(client.receive().unwrap().sender_id, 11);
        let configure = client.receive().unwrap();
        assert_eq!(configure.sender_id, 10);
        let mut configure_reader = Reader::new(&configure.body);
        let serial = configure_reader.uint().unwrap();
        client.send(10, 4, Arguments::new().uint(serial)).unwrap();
        client.send(11, 9, Arguments::new()).unwrap();
        let maximized = client.receive().unwrap();
        assert_eq!(maximized.sender_id, 11);
        let mut maximized_reader = Reader::new(&maximized.body);
        assert_eq!(maximized_reader.int().unwrap(), 800);
        // The whole output height (no shell reservations here): without a
        // decoration object the client draws its own title bar.
        assert_eq!(maximized_reader.int().unwrap(), 600);
        let maximized_configure = client.receive().unwrap();
        let mut maximized_serial = Reader::new(&maximized_configure.body);
        client
            .send(
                10,
                4,
                Arguments::new().uint(maximized_serial.uint().unwrap()),
            )
            .unwrap();
        client
            .send(9, 1, Arguments::new().object(7).int(0).int(0))
            .unwrap();
        client.send(9, 6, Arguments::new()).unwrap();
        for _ in 0..50 {
            if shared.lock().unwrap().len() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let surfaces = shared.lock().unwrap();
        assert_eq!(surfaces.len(), 2);
        assert_eq!(surfaces[1].title, "Test Window");
        drop(surfaces);
        client.send(11, 13, Arguments::new()).unwrap();
        for _ in 0..50 {
            if shared.lock().unwrap()[1].minimized {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(shared.lock().unwrap()[1].minimized);
        assert_eq!(client.receive().unwrap().sender_id, 7);
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(4)
                    .string("wl_seat")
                    .uint(7)
                    .new_id(12),
            )
            .unwrap();
        assert_eq!(client.receive().unwrap().sender_id, 12);
        assert_eq!(client.receive().unwrap().sender_id, 12);
        client.send(12, 0, Arguments::new().new_id(13)).unwrap();
        client.send(12, 1, Arguments::new().new_id(14)).unwrap();
        client.register_fd_event(14, 0, 1);
        let keymap_event = client.receive().unwrap();
        assert_eq!(keymap_event.sender_id, 14);
        assert_eq!(keymap_event.fds.len(), 1);
        assert_eq!(client.receive().unwrap().sender_id, 14);
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(5)
                    .string("wl_output")
                    .uint(4)
                    .new_id(15),
            )
            .unwrap();
        for _ in 0..6 {
            assert_eq!(client.receive().unwrap().sender_id, 15);
        }
        {
            let mut hub = test_input.lock().unwrap();
            queue_input(
                &mut hub,
                7,
                RoutedInput::PointerEnter {
                    surface: 9,
                    x: 3.0,
                    y: 4.0,
                },
            );
            queue_input(&mut hub, 7, RoutedInput::KeyboardEnter { surface: 9 });
            queue_input(
                &mut hub,
                7,
                RoutedInput::Key {
                    key: 30,
                    pressed: true,
                },
            );
        }
        client
            .send(9, 2, Arguments::new().int(0).int(0).int(1).int(1))
            .unwrap();
        // wl_pointer.enter, then the frame a version 5+ seat requires.
        let enter = client.receive().unwrap();
        assert_eq!((enter.sender_id, enter.opcode), (13, 0));
        let frame = client.receive().unwrap();
        assert_eq!((frame.sender_id, frame.opcode), (13, 5));
        assert_eq!(client.receive().unwrap().sender_id, 14);
        assert_eq!(client.receive().unwrap().sender_id, 14);
        client.send(9, 3, Arguments::new().new_id(16)).unwrap();
        client.send(9, 6, Arguments::new()).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(12));
        presentation.store(1, Ordering::Release);
        client
            .send(9, 2, Arguments::new().int(0).int(0).int(1).int(1))
            .unwrap();
        assert_eq!(client.receive().unwrap().sender_id, 16);
        assert_eq!(client.receive().unwrap().sender_id, 1);
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(GLOBAL_DECORATION_MANAGER)
                    .string("zxdg_decoration_manager_v1")
                    .uint(1)
                    .new_id(17),
            )
            .unwrap();
        client
            .send(17, 1, Arguments::new().new_id(18).object(11))
            .unwrap();
        let decoration = client.receive().unwrap();
        assert_eq!(decoration.sender_id, 18);
        assert_eq!(Reader::new(&decoration.body).uint().unwrap(), 2);
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(GLOBAL_VIEWPORTER)
                    .string("wp_viewporter")
                    .uint(1)
                    .new_id(19),
            )
            .unwrap();
        client
            .send(19, 1, Arguments::new().new_id(20).object(9))
            .unwrap();
        client
            .send(20, 2, Arguments::new().int(320).int(240))
            .unwrap();
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(GLOBAL_SUBCOMPOSITOR)
                    .string("wl_subcompositor")
                    .uint(1)
                    .new_id(21),
            )
            .unwrap();
        client.send(3, 0, Arguments::new().new_id(22)).unwrap();
        client
            .send(21, 1, Arguments::new().new_id(23).object(22).object(9))
            .unwrap();
        client
            .send(23, 1, Arguments::new().int(12).int(18))
            .unwrap();
        client.send(23, 0, Arguments::new()).unwrap();
        let del_sub = client.receive().unwrap();
        assert_eq!((del_sub.sender_id, del_sub.opcode), (1, 1));
        assert_eq!(Reader::new(&del_sub.body).uint().unwrap(), 23);
        client.send(8, 1, Arguments::new().new_id(24)).unwrap();
        client
            .send(24, 1, Arguments::new().int(20).int(10))
            .unwrap();
        client
            .send(24, 2, Arguments::new().int(5).int(6).int(40).int(20))
            .unwrap();
        client.send(3, 0, Arguments::new().new_id(25)).unwrap();
        client
            .send(8, 2, Arguments::new().new_id(26).object(25))
            .unwrap();
        client
            .send(26, 2, Arguments::new().new_id(27).object(10).object(24))
            .unwrap();
        let popup_configure = client.receive().unwrap();
        assert_eq!(popup_configure.sender_id, 27);
        let mut popup_reader = Reader::new(&popup_configure.body);
        assert_eq!(
            (
                popup_reader.int().unwrap(),
                popup_reader.int().unwrap(),
                popup_reader.int().unwrap(),
                popup_reader.int().unwrap()
            ),
            // No anchor or gravity: centred on the anchor rectangle.
            (15, 11, 20, 10)
        );
        let popup_surface_configure = client.receive().unwrap();
        assert_eq!(popup_surface_configure.sender_id, 26);
        let popup_serial = Reader::new(&popup_surface_configure.body).uint().unwrap();
        client
            .send(26, 4, Arguments::new().uint(popup_serial))
            .unwrap();
        client
            .send(25, 1, Arguments::new().object(7).int(0).int(0))
            .unwrap();
        client.send(25, 6, Arguments::new()).unwrap();
        for _ in 0..50 {
            if shared.lock().unwrap().len() == 3 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let popup_surfaces = shared.lock().unwrap();
        assert_eq!(popup_surfaces[2].kind, SurfaceKind::Popup);
        assert_eq!(
            (popup_surfaces[2].x, popup_surfaces[2].y),
            (popup_surfaces[1].x + 15, popup_surfaces[1].y + 11)
        );
        drop(popup_surfaces);
        drop(client);
        let _ = thread.join();
    }

    #[test]
    fn floating_move_and_workspace_switch_are_deterministic() {
        let window = SurfaceSnapshot {
            client_id: 1,
            surface_id: 2,
            width: 300,
            height: 120,
            buffer_size: (300, 120),
            pixels: vec![0; 36_000].into(),
            title: "Move".into(),
            app_id: "test.move".into(),
            maximized: false,
            fullscreen: false,
            tiled: false,
            floating: true,
            focused: false,
            decoration_hover: None,
            flat: false,
            scaled: false,
            x: 48,
            y: 60,
            workspace: 0,
            minimized: false,
            kind: SurfaceKind::Application,
            argb: false,
            glass_regions: Vec::new().into(),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            pixel_bounds: None,
            client_decorated: false,
            icon: None,
            input_region: None,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
            anchor: None,
        };
        let server = InnerServer {
            bell: Arc::default(),
            stop_waker: Arc::new(Waker::new().unwrap()),
            path: PathBuf::from("/tmp/crystal-inner-nonexistent-test-socket"),
            display_name: "test".into(),
            surfaces: Arc::new(Mutex::new(vec![window])),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            presentation: Arc::new(AtomicU64::new(0)),
            presented_at: Arc::new(AtomicU64::new(0)),
            keymap: Arc::new(Mutex::new(None)),
            repeat: Mutex::new(DEFAULT_REPEAT),
            output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            output_scale_120: Arc::new(AtomicU32::new(120)),
            input: Arc::new(Mutex::new(InputHub::default())),
            clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
            theme: Arc::default(),
            protocol_errors: Arc::new(AtomicU64::new(0)),
            gpu: GpuShared::default(),
            a11y: Arc::default(),
        };
        server.set_layout_mode(LayoutMode::Floating);
        server.forward_input(InputEvent::PointerMotion { x: 100.0, y: 35.0 });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        });
        server.forward_input(InputEvent::PointerMotion { x: 150.0, y: 115.0 });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: false,
        });
        let moved = server.surfaces();
        assert_eq!((moved[0].x, moved[0].y), (98, 140));
        server.forward_input(InputEvent::PointerMotion { x: 280.0, y: 120.0 });
        assert_eq!(
            server.surfaces()[0].decoration_hover,
            Some(DecorationControl::Minimize)
        );
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: false,
        });
        assert!(server.surfaces.lock().unwrap()[0].minimized);
        server.surfaces.lock().unwrap()[0].minimized = false;
        server.forward_input(InputEvent::PointerMotion { x: 330.0, y: 120.0 });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: false,
        });
        assert!(
            server
                .input
                .lock()
                .unwrap()
                .queues
                .get(&1)
                .is_some_and(|events| events.iter().any(|event| matches!(
                    event,
                    RoutedInput::WindowState {
                        surface: 2,
                        maximized: Some(true),
                        fullscreen: None
                    }
                )))
        );
        server.surfaces.lock().unwrap()[0].maximized = false;
        if let Some(w) = server.input.lock().unwrap().wm.window_mut((1, 2)) {
            w.maximized = false;
            if let Some(restored) = w.restore_frame.take() {
                w.float_frame = restored;
                w.target_frame = restored;
            }
        }
        server.forward_input(InputEvent::PointerMotion { x: 397.0, y: 259.0 });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        });
        server.forward_input(InputEvent::PointerMotion { x: 447.0, y: 289.0 });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: false,
        });
        assert!(
            server
                .input
                .lock()
                .unwrap()
                .queues
                .get(&1)
                .is_some_and(|events| events.iter().any(|event| matches!(
                    event,
                    RoutedInput::Configure {
                        surface: 2,
                        width: 350,
                        height: 150
                    }
                )))
        );
        server.forward_input(InputEvent::Key {
            key: 125,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 46,
            pressed: true,
        });
        assert!(
            server
                .input
                .lock()
                .unwrap()
                .queues
                .get(&1)
                .is_some_and(|events| events
                    .iter()
                    .any(|event| matches!(event, RoutedInput::Close { surface: 2 })))
        );
        server.set_animations_enabled(false);
        server.forward_input(InputEvent::Key {
            key: 3,
            pressed: true,
        });
        assert!(server.surfaces().is_empty());
        // Super+R opens Start with search; the shell owns its state.
        server.forward_input(InputEvent::Key {
            key: 19,
            pressed: true,
        });
        assert_eq!(
            server.input.lock().unwrap().active_panel,
            Some(protocol::PANEL_START_SEARCH)
        );
        assert_eq!(
            server.take_panel_request(),
            Some(protocol::PANEL_START_SEARCH)
        );
        // Super+R again closes it.
        server.forward_input(InputEvent::Key {
            key: 19,
            pressed: true,
        });
        assert_eq!(server.input.lock().unwrap().active_panel, None);
        assert_eq!(server.take_panel_request(), Some(protocol::PANEL_CLOSE));
        server.forward_input(InputEvent::Key {
            key: 16,
            pressed: true,
        });
        assert!(server.take_terminal_request());
        assert!(!server.take_terminal_request());
        server.forward_input(InputEvent::Key {
            key: 20,
            pressed: true,
        });
        assert!(server.take_terminal_request());
        assert!(!server.take_terminal_request());
        server.forward_input(InputEvent::Key {
            key: 18,
            pressed: true,
        });
        assert!(server.take_files_request());
        assert!(!server.take_files_request());
        server.forward_input(InputEvent::Key {
            key: 48,
            pressed: true,
        });
        assert!(server.take_browser_request());
        assert!(!server.take_browser_request());
        assert_eq!(server.input.lock().unwrap().active_panel, None);
        server.surfaces.lock().unwrap().push(SurfaceSnapshot {
            client_id: u64::MAX,
            surface_id: 99,
            width: 800,
            height: 552,
            buffer_size: (800, 552),
            pixels: vec![0; 800 * 552].into(),
            title: String::new(),
            app_id: String::new(),
            maximized: false,
            fullscreen: false,
            tiled: false,
            floating: false,
            focused: false,
            decoration_hover: None,
            flat: false,
            scaled: false,
            x: 0,
            y: 0,
            workspace: 0,
            minimized: false,
            kind: SurfaceKind::Desktop,
            argb: true,
            glass_regions: Vec::new().into(),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            pixel_bounds: None,
            client_decorated: false,
            icon: None,
            input_region: None,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
            anchor: None,
        });
        server.forward_input(InputEvent::PointerMotion { x: 10.0, y: 10.0 });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        });
        assert!(
            server
                .input
                .lock()
                .unwrap()
                .queues
                .get(&u64::MAX)
                .is_some_and(|events| events.iter().any(|event| matches!(
                    event,
                    RoutedInput::PointerButton {
                        button: 0x110,
                        pressed: true
                    }
                )))
        );
    }

    #[test]
    fn border_resize_paces_configures_and_keeps_the_far_edge() {
        let window = SurfaceSnapshot {
            client_id: 1,
            surface_id: 2,
            width: 300,
            height: 200,
            buffer_size: (300, 200),
            pixels: vec![0; 60_000].into(),
            title: "Resize".into(),
            app_id: "test.resize".into(),
            maximized: false,
            fullscreen: false,
            tiled: false,
            floating: true,
            focused: false,
            decoration_hover: None,
            flat: false,
            scaled: false,
            x: 100,
            y: 100,
            workspace: 0,
            minimized: false,
            kind: SurfaceKind::Application,
            argb: false,
            glass_regions: Vec::new().into(),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            pixel_bounds: None,
            client_decorated: false,
            icon: None,
            input_region: None,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
            anchor: None,
        };
        let server = InnerServer {
            bell: Arc::default(),
            stop_waker: Arc::new(Waker::new().unwrap()),
            path: PathBuf::from("/tmp/crystal-inner-nonexistent-resize-socket"),
            display_name: "test".into(),
            surfaces: Arc::new(Mutex::new(vec![window])),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            presentation: Arc::new(AtomicU64::new(0)),
            presented_at: Arc::new(AtomicU64::new(0)),
            keymap: Arc::new(Mutex::new(None)),
            repeat: Mutex::new(DEFAULT_REPEAT),
            output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            output_scale_120: Arc::new(AtomicU32::new(120)),
            input: Arc::new(Mutex::new(InputHub::default())),
            clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
            theme: Arc::default(),
            protocol_errors: Arc::new(AtomicU64::new(0)),
            gpu: GpuShared::default(),
            a11y: Arc::default(),
        };
        server.set_layout_mode(LayoutMode::Floating);
        let configures = || {
            server
                .input
                .lock()
                .unwrap()
                .queues
                .get(&1)
                .map(|events| {
                    events
                        .iter()
                        .filter_map(|event| match event {
                            RoutedInput::Configure { width, height, .. } => Some((*width, *height)),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        };
        // The body shows the arrow; the invisible border outside the
        // frame's left edge shows the horizontal resize arrow.
        server.forward_input(InputEvent::PointerMotion { x: 250.0, y: 200.0 });
        assert_eq!(server.cursor_shape(), CursorShape::Arrow);
        server.forward_input(InputEvent::PointerMotion { x: 94.0, y: 200.0 });
        assert_eq!(server.cursor_shape(), CursorShape::ResizeHorizontal);
        server.input.lock().unwrap().queues.clear();
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        });
        server.forward_input(InputEvent::PointerMotion { x: 64.0, y: 200.0 });
        server.forward_input(InputEvent::PointerMotion { x: 54.0, y: 200.0 });
        server.forward_input(InputEvent::PointerMotion { x: 44.0, y: 200.0 });
        // One configure in flight; the window waits for the client.
        assert_eq!(configures(), [(330, 200)]);
        assert_eq!(server.surfaces()[0].x, 100);
        assert_eq!(server.cursor_shape(), CursorShape::ResizeHorizontal);
        // The client commits at the new size: the right edge stays at 400
        // and the latest size goes out.
        let mut position = (100, 100);
        {
            let mut hub = server.input.lock().unwrap();
            settle_resize(&mut hub, (1, 2), (330, 200), true, &mut position);
        }
        assert_eq!(position, (70, 100));
        assert_eq!(configures(), [(330, 200), (350, 200)]);
        // A commit that does not answer the latest configure sends nothing.
        {
            let mut hub = server.input.lock().unwrap();
            settle_resize(&mut hub, (1, 2), (330, 200), false, &mut position);
        }
        assert_eq!(configures().len(), 2);
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: false,
        });
        // Releasing sends the final size, without the resizing state, and
        // the anchor holds until the client commits it.
        assert_eq!(configures(), [(330, 200), (350, 200), (350, 200)]);
        let mut position = (70, 100);
        {
            let mut hub = server.input.lock().unwrap();
            settle_resize(&mut hub, (1, 2), (350, 200), true, &mut position);
            assert!(hub.resize_anchor.is_none());
        }
        assert_eq!(position, (50, 100));
        // Releasing on the border keeps the resize arrow without a motion.
        server.forward_input(InputEvent::PointerMotion { x: 94.0, y: 200.0 });
        for pressed in [true, false] {
            server.forward_input(InputEvent::PointerButton {
                button: 0x110,
                pressed,
            });
        }
        assert_eq!(server.cursor_shape(), CursorShape::ResizeHorizontal);
    }

    #[test]
    fn resize_border_is_covered_by_windows_above() {
        let surface = |id: u32, x: i32| SurfaceSnapshot {
            client_id: 1,
            surface_id: id,
            width: 200,
            height: 150,
            buffer_size: (200, 150),
            pixels: Vec::new().into(),
            title: String::new(),
            app_id: String::new(),
            maximized: false,
            fullscreen: false,
            tiled: false,
            floating: true,
            focused: false,
            decoration_hover: None,
            flat: false,
            scaled: false,
            x,
            y: 100,
            workspace: 0,
            minimized: false,
            kind: SurfaceKind::Application,
            argb: false,
            glass_regions: Vec::new().into(),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            pixel_bounds: None,
            client_decorated: false,
            icon: None,
            input_region: None,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
            anchor: None,
        };
        // Window 3 is stacked above window 2 and covers its right border.
        let surfaces = vec![surface(2, 100), surface(3, 305)];
        let mut hub = InputHub::default();
        sync_surfaces_into_wm(&mut hub, &surfaces);
        hub.wm
            .set_layout_mode(LayoutMode::Floating, (800, 600), (0, 0), Instant::now());
        let hit = |x: f64, y: f64| resize_hit(&surfaces, &hub.wm, 0, x, y);
        assert_eq!(hit(95.0, 150.0).map(|(id, _)| id), Some((1, 2)));
        // Inside window 3's left border, which is above window 2.
        assert_eq!(hit(306.0, 150.0).map(|(id, _)| id), Some((1, 3)));
        // Window 3's body covers window 2's right border.
        assert_eq!(hit(320.0, 150.0), None);
    }

    #[test]
    fn clipboard_forwards_transfer_fd_without_copying_payload() {
        let surfaces = Arc::new(Mutex::new(Vec::new()));
        let presentation = Arc::new(AtomicU64::new(0));
        let keymap = Arc::new(Mutex::new(None));
        let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
        // Only the focused client (or one under it) may set the clipboard.
        let input = Arc::new(Mutex::new(InputHub {
            keyboard_focus: Some((41, 1)),
            ..InputHub::default()
        }));
        let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
        let bell = Arc::new(Bell::default());
        let theme = Arc::new(Mutex::new(ThemeHub::default()));
        let spawn_client = |client_id| {
            let (server_stream, client_stream) = UnixStream::pair().unwrap();
            let state = ClientShared {
                bell: Arc::clone(&bell),
                surfaces: Arc::clone(&surfaces),
                presentation: Arc::clone(&presentation),
                presented_at: Arc::new(AtomicU64::new(0)),
                keymap: Arc::clone(&keymap),
                output_size: Arc::clone(&output_size),
                physical_output_size: Arc::clone(&output_size),
                output_scale_120: Arc::new(AtomicU32::new(120)),
                input: Arc::clone(&input),
                clipboard: Arc::clone(&clipboard),
                theme: Arc::clone(&theme),
                gpu: GpuShared::default(),
                a11y: Arc::default(),
            };
            let thread =
                std::thread::spawn(move || serve_client(server_stream, client_id, false, state));
            (Connection::from_stream(client_stream).unwrap(), thread)
        };
        let (mut source, source_thread) = spawn_client(41);
        let (mut receiver, receiver_thread) = spawn_client(42);

        fn bind_clipboard_client(client: &mut Connection) {
            client.send(1, 1, Arguments::new().new_id(2)).unwrap();
            for _ in 0..PUBLIC_GLOBALS {
                assert_eq!(client.receive().unwrap().sender_id, 2);
            }
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(GLOBAL_SEAT)
                        .string("wl_seat")
                        .uint(7)
                        .new_id(3),
                )
                .unwrap();
            assert_eq!(client.receive().unwrap().sender_id, 3);
            assert_eq!(client.receive().unwrap().sender_id, 3);
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(GLOBAL_DATA_DEVICE_MANAGER)
                        .string("wl_data_device_manager")
                        .uint(3)
                        .new_id(4),
                )
                .unwrap();
            client
                .send(4, 1, Arguments::new().new_id(5).object(3))
                .unwrap();
        }

        bind_clipboard_client(&mut source);
        bind_clipboard_client(&mut receiver);
        // Each client has its own server thread: a round trip makes sure the
        // receiver's data device exists before the selection is set, or the
        // selection may be broadcast before it and never reach it.
        receiver.send(1, 0, Arguments::new().new_id(7)).unwrap();
        while receiver.receive().unwrap().sender_id != 7 {}
        source.send(4, 0, Arguments::new().new_id(6)).unwrap();
        source
            .send(6, 0, Arguments::new().string("text/plain;charset=utf-8"))
            .unwrap();
        source
            .send(5, 1, Arguments::new().object(6).uint(1))
            .unwrap();

        let mut receiver_offer = None;
        for _ in 0..6 {
            let event = receiver.receive().unwrap();
            if (event.sender_id, event.opcode) == (5, 0) {
                receiver_offer = Some(Reader::new(&event.body).uint().unwrap());
            }
            if event.sender_id == 5 && event.opcode == 5 && receiver_offer.is_some() {
                break;
            }
        }
        let receiver_offer = receiver_offer.expect("selection must create a data offer");
        let mut transfer = memfd().unwrap();
        transfer.set_len(64).unwrap();
        receiver
            .send_fd(
                receiver_offer,
                1,
                Arguments::new().string("text/plain;charset=utf-8"),
                transfer.as_fd(),
            )
            .unwrap();
        source.register_fd_event(6, 1, 1);
        let sent = loop {
            let event = source.receive().unwrap();
            if (event.sender_id, event.opcode) == (6, 1) {
                break event;
            }
        };
        assert_eq!(sent.fds.len(), 1);
        let mut destination = File::from(sent.fds.into_iter().next().unwrap());
        destination.write_all(b"crystal clipboard").unwrap();
        transfer.seek(SeekFrom::Start(0)).unwrap();
        let mut payload = [0u8; 17];
        std::io::Read::read_exact(&mut transfer, &mut payload).unwrap();
        assert_eq!(&payload, b"crystal clipboard");

        drop(source);
        drop(receiver);
        let _ = source_thread.join();
        let _ = receiver_thread.join();
    }

    #[test]
    fn malformed_client_isolated_from_following_valid_client() {
        let surfaces = Arc::new(Mutex::new(Vec::new()));
        let presentation = Arc::new(AtomicU64::new(0));
        let keymap = Arc::new(Mutex::new(None));
        let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
        let input = Arc::new(Mutex::new(InputHub::default()));
        let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
        let bell = Arc::new(Bell::default());
        let theme = Arc::new(Mutex::new(ThemeHub::default()));
        let spawn_client = |client_id| {
            let (server_stream, client_stream) = UnixStream::pair().unwrap();
            let shared = ClientShared {
                bell: Arc::clone(&bell),
                surfaces: Arc::clone(&surfaces),
                presentation: Arc::clone(&presentation),
                presented_at: Arc::new(AtomicU64::new(0)),
                keymap: Arc::clone(&keymap),
                output_size: Arc::clone(&output_size),
                physical_output_size: Arc::clone(&output_size),
                output_scale_120: Arc::new(AtomicU32::new(120)),
                input: Arc::clone(&input),
                clipboard: Arc::clone(&clipboard),
                theme: Arc::clone(&theme),
                gpu: GpuShared::default(),
                a11y: Arc::default(),
            };
            let thread =
                std::thread::spawn(move || serve_client(server_stream, client_id, false, shared));
            (Connection::from_stream(client_stream).unwrap(), thread)
        };

        let (mut malformed, malformed_thread) = spawn_client(70);
        malformed
            .send(999, 0, Arguments::new().uint(0xdead_beef))
            .unwrap();
        let malformed_result = malformed_thread.join().unwrap();
        assert!(malformed_result.is_err());
        drop(malformed);

        let (mut valid, valid_thread) = spawn_client(71);
        valid.send(1, 0, Arguments::new().new_id(2)).unwrap();
        let done = valid.receive().unwrap();
        assert_eq!((done.sender_id, done.opcode), (2, 0));
        let deleted = valid.receive().unwrap();
        assert_eq!((deleted.sender_id, deleted.opcode), (1, 1));
        assert_eq!(Reader::new(&deleted.body).uint().unwrap(), 2);
        drop(valid);
        assert!(
            valid_thread
                .join()
                .unwrap()
                .is_err_and(|error| peer_shutdown(&error))
        );
        assert!(surfaces.lock().unwrap().is_empty());
    }

    #[test]
    fn drag_and_drop_negotiates_and_finishes_across_clients() {
        let surfaces = Arc::new(Mutex::new(vec![
            SurfaceSnapshot {
                client_id: 81,
                surface_id: 7,
                width: 100,
                height: 100,
                buffer_size: (100, 100),
                pixels: vec![0; 10_000].into(),
                title: "source".into(),
                app_id: "test.source".into(),
                maximized: false,
                fullscreen: false,
                tiled: false,
                floating: false,
                focused: false,
                decoration_hover: None,
                flat: false,
                scaled: false,
                x: 0,
                y: 0,
                workspace: 0,
                minimized: false,
                kind: SurfaceKind::Application,
                argb: false,
                glass_regions: Vec::new().into(),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                pixel_bounds: None,
                client_decorated: false,
                icon: None,
                input_region: None,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
                anchor: None,
            },
            SurfaceSnapshot {
                client_id: 82,
                surface_id: 7,
                width: 100,
                height: 100,
                buffer_size: (100, 100),
                pixels: vec![0; 10_000].into(),
                title: "target".into(),
                app_id: "test.target".into(),
                maximized: false,
                fullscreen: false,
                tiled: false,
                floating: false,
                focused: false,
                decoration_hover: None,
                flat: false,
                scaled: false,
                x: 200,
                y: 0,
                workspace: 0,
                minimized: false,
                kind: SurfaceKind::Application,
                argb: false,
                glass_regions: Vec::new().into(),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                pixel_bounds: None,
                client_decorated: false,
                icon: None,
                input_region: None,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
                anchor: None,
            },
        ]));
        let presentation = Arc::new(AtomicU64::new(0));
        let keymap = Arc::new(Mutex::new(None));
        let output_size = Arc::new(AtomicU64::new((800u64 << 32) | 600));
        let input = Arc::new(Mutex::new(InputHub {
            pointer_focus: Some((81, 7)),
            pointer_x: 10.0,
            pointer_y: 10.0,
            ..InputHub::default()
        }));
        let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
        let bell = Arc::new(Bell::default());
        let theme = Arc::new(Mutex::new(ThemeHub::default()));
        let spawn_client = |client_id| {
            let (server_stream, client_stream) = UnixStream::pair().unwrap();
            let shared = ClientShared {
                bell: Arc::clone(&bell),
                surfaces: Arc::clone(&surfaces),
                presentation: Arc::clone(&presentation),
                presented_at: Arc::new(AtomicU64::new(0)),
                keymap: Arc::clone(&keymap),
                output_size: Arc::clone(&output_size),
                physical_output_size: Arc::clone(&output_size),
                output_scale_120: Arc::new(AtomicU32::new(120)),
                input: Arc::clone(&input),
                clipboard: Arc::clone(&clipboard),
                theme: Arc::clone(&theme),
                gpu: GpuShared::default(),
                a11y: Arc::default(),
            };
            let thread =
                std::thread::spawn(move || serve_client(server_stream, client_id, false, shared));
            (Connection::from_stream(client_stream).unwrap(), thread)
        };
        fn bind_drag_client(client: &mut Connection) {
            client.send(1, 1, Arguments::new().new_id(2)).unwrap();
            for _ in 0..PUBLIC_GLOBALS {
                assert_eq!(client.receive().unwrap().sender_id, 2);
            }
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(GLOBAL_SEAT)
                        .string("wl_seat")
                        .uint(7)
                        .new_id(3),
                )
                .unwrap();
            assert_eq!(client.receive().unwrap().sender_id, 3);
            assert_eq!(client.receive().unwrap().sender_id, 3);
            client.send(3, 0, Arguments::new().new_id(9)).unwrap();
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(GLOBAL_DATA_DEVICE_MANAGER)
                        .string("wl_data_device_manager")
                        .uint(3)
                        .new_id(4),
                )
                .unwrap();
            client
                .send(4, 1, Arguments::new().new_id(5).object(3))
                .unwrap();
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(GLOBAL_COMPOSITOR)
                        .string("wl_compositor")
                        .uint(4)
                        .new_id(6),
                )
                .unwrap();
            client.send(6, 0, Arguments::new().new_id(7)).unwrap();
        }

        let (mut source, source_thread) = spawn_client(81);
        let (mut target, target_thread) = spawn_client(82);
        bind_drag_client(&mut source);
        bind_drag_client(&mut target);
        let server = InnerServer {
            bell: Arc::clone(&bell),
            stop_waker: Arc::new(Waker::new().unwrap()),
            path: PathBuf::from("/tmp/crystal-inner-dnd-test-nonexistent"),
            display_name: "test".into(),
            surfaces: Arc::clone(&surfaces),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            presentation,
            presented_at: Arc::new(AtomicU64::new(0)),
            keymap,
            repeat: Mutex::new(DEFAULT_REPEAT),
            physical_output_size: Arc::clone(&output_size),
            output_scale_120: Arc::new(AtomicU32::new(120)),
            output_size,
            input,
            clipboard,
            theme: Arc::clone(&theme),
            protocol_errors: Arc::new(AtomicU64::new(0)),
            gpu: GpuShared::default(),
            a11y: Arc::default(),
        };
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        });
        let grab_event = source.receive().unwrap();
        assert_eq!((grab_event.sender_id, grab_event.opcode), (9, 3));
        let mut grab_reader = Reader::new(&grab_event.body);
        let grab_serial = grab_reader.uint().unwrap();
        let _time = grab_reader.uint().unwrap();
        assert_eq!(grab_reader.uint().unwrap(), 0x110);
        assert_eq!(grab_reader.uint().unwrap(), 1);

        source.send(4, 0, Arguments::new().new_id(8)).unwrap();
        source
            .send(8, 0, Arguments::new().string("text/uri-list"))
            .unwrap();
        source.send(8, 2, Arguments::new().uint(3)).unwrap();
        source
            .send(
                5,
                0,
                Arguments::new()
                    .object(8)
                    .object(7)
                    .object(0)
                    .uint(grab_serial),
            )
            .unwrap();
        for _ in 0..50 {
            if server.clipboard.lock().unwrap().drag.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        server.forward_input(InputEvent::PointerMotion { x: 220.0, y: 30.0 });
        let introduced = target.receive().unwrap();
        assert_eq!((introduced.sender_id, introduced.opcode), (5, 0));
        let offer = Reader::new(&introduced.body).uint().unwrap();
        let mime = target.receive().unwrap();
        assert_eq!((mime.sender_id, mime.opcode), (offer, 0));
        assert_eq!(Reader::new(&mime.body).string().unwrap(), "text/uri-list");
        let actions = target.receive().unwrap();
        assert_eq!((actions.sender_id, actions.opcode), (offer, 1));
        assert_eq!(Reader::new(&actions.body).uint().unwrap(), 3);
        let enter = target.receive().unwrap();
        assert_eq!((enter.sender_id, enter.opcode), (5, 1));
        let mut enter_reader = Reader::new(&enter.body);
        let _serial = enter_reader.uint().unwrap();
        assert_eq!(enter_reader.uint().unwrap(), 7);
        assert_eq!(enter_reader.int().unwrap(), to_fixed(20.0));
        assert_eq!(enter_reader.int().unwrap(), to_fixed(30.0));
        assert_eq!(enter_reader.uint().unwrap(), offer);

        server.forward_input(InputEvent::PointerMotion { x: 225.0, y: 35.0 });
        let motion = target.receive().unwrap();
        assert_eq!((motion.sender_id, motion.opcode), (5, 3));
        let mut motion_reader = Reader::new(&motion.body);
        let _time = motion_reader.uint().unwrap();
        assert_eq!(motion_reader.int().unwrap(), to_fixed(25.0));
        assert_eq!(motion_reader.int().unwrap(), to_fixed(35.0));

        target
            .send(offer, 0, Arguments::new().uint(55).string("text/uri-list"))
            .unwrap();
        target
            .send(offer, 4, Arguments::new().uint(3).uint(1))
            .unwrap();
        let selected_action = target.receive().unwrap();
        assert_eq!(
            (selected_action.sender_id, selected_action.opcode),
            (offer, 2)
        );
        assert_eq!(Reader::new(&selected_action.body).uint().unwrap(), 1);
        let target_event = loop {
            let event = source.receive().unwrap();
            if (event.sender_id, event.opcode) == (8, 0) {
                break event;
            }
        };
        assert_eq!(
            Reader::new(&target_event.body).string().unwrap(),
            "text/uri-list"
        );
        let source_action = loop {
            let event = source.receive().unwrap();
            if (event.sender_id, event.opcode) == (8, 5) {
                break event;
            }
        };
        assert_eq!((source_action.sender_id, source_action.opcode), (8, 5));

        let mut transfer = memfd().unwrap();
        transfer.set_len(32).unwrap();
        target
            .send_fd(
                offer,
                1,
                Arguments::new().string("text/uri-list"),
                transfer.as_fd(),
            )
            .unwrap();
        source.register_fd_event(8, 1, 1);
        let send = source.receive().unwrap();
        assert_eq!((send.sender_id, send.opcode), (8, 1));
        assert_eq!(send.fds.len(), 1);
        let mut destination = File::from(send.fds.into_iter().next().unwrap());
        destination.write_all(b"file:///tmp/crystal\n").unwrap();
        transfer.seek(SeekFrom::Start(0)).unwrap();
        let mut payload = [0; 20];
        std::io::Read::read_exact(&mut transfer, &mut payload).unwrap();
        assert_eq!(&payload, b"file:///tmp/crystal\n");

        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: false,
        });
        let drop_event = target.receive().unwrap();
        assert_eq!((drop_event.sender_id, drop_event.opcode), (5, 4));
        let performed = source.receive().unwrap();
        assert_eq!((performed.sender_id, performed.opcode), (8, 3));
        target.send(offer, 3, Arguments::new()).unwrap();
        let finished = source.receive().unwrap();
        assert_eq!((finished.sender_id, finished.opcode), (8, 4));
        for _ in 0..50 {
            if server.clipboard.lock().unwrap().drag.is_none() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(server.clipboard.lock().unwrap().drag.is_none());

        drop(source);
        drop(target);
        let _ = source_thread.join();
        let _ = target_thread.join();
    }

    #[test]
    fn drag_leave_resets_target_mime_and_action_feedback() {
        let mut clipboard = ClipboardHub {
            drag: Some(DragDescriptor {
                source: Some(SelectionDescriptor {
                    client: 91,
                    source: 8,
                    mime_types: vec!["text/plain".into()],
                    actions: 3,
                    compositor_text: None,
                    compositor_bytes: None,
                }),
                origin_client: 91,
                origin_surface: 7,
                icon_surface: None,
                toplevel: None,
                target: None,
                dropped: false,
            }),
            ..ClipboardHub::default()
        };
        route_drag_motion(&mut clipboard, Some((92, 17, 4.0, 6.0)));
        assert!(matches!(
            clipboard.queues.get_mut(&92).unwrap().pop_front(),
            Some(ClipboardEvent::DragEnter { surface: 17, .. })
        ));

        route_drag_motion(&mut clipboard, None);
        assert!(matches!(
            clipboard.queues.get_mut(&92).unwrap().pop_front(),
            Some(ClipboardEvent::DragLeave)
        ));
        let source_events = clipboard.queues.get_mut(&91).unwrap();
        assert!(matches!(
            source_events.pop_front(),
            Some(ClipboardEvent::Target {
                source: 8,
                mime_type: None
            })
        ));
        assert!(matches!(
            source_events.pop_front(),
            Some(ClipboardEvent::Action {
                source: 8,
                action: 0
            })
        ));
        assert_eq!(clipboard.drag.as_ref().unwrap().target, None);
    }

    #[test]
    fn output_resize_reconfigures_bound_output_and_maximized_toplevel() {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let mut server_connection = Connection::from_stream(server_stream).unwrap();
        let mut client_connection = Connection::from_stream(client_stream).unwrap();
        let mut objects = HashMap::from([
            (3, Object::Output { version: 4 }),
            (
                6,
                Object::Surface {
                    attached: None,
                    role: Some(SurfaceRole::Xdg(7)),
                    frame_callbacks: Vec::new(),
                    glass_regions: Vec::new(),
                    glass_dirty: false,
                    buffer_scale: 1,
                    pending_buffer_scale: 1,
                    damage: None,
                    surface_damage: None,
                },
            ),
            (
                7,
                Object::XdgSurface {
                    surface: 6,
                    version: 6,
                    configure_serial: None,
                    acked: true,
                    toplevel: Some(8),
                    popup: None,
                },
            ),
            (
                8,
                Object::XdgToplevel {
                    xdg_surface: 7,
                    version: 6,
                    title: "Resize".into(),
                    app_id: "test.resize".into(),
                    maximized: true,
                    fullscreen: false,
                    parent: None,
                    dialog: false,
                    modal: false,
                    icon: None,
                    tag: String::new(),
                    min_size: (0, 0),
                },
            ),
        ]);
        let surfaces = Arc::new(Mutex::new(Vec::new()));
        let presentation = AtomicU64::new(0);
        let output_size = AtomicU64::new((800u64 << 32) | 600);
        let input = Mutex::new(InputHub::default());
        let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
        let bell = Arc::new(Bell::default());
        let theme = Mutex::new(ThemeHub::default());
        let gpu = GpuShared::default();
        let mut context = ClientContext {
            client_id: 101,
            shared: &surfaces,
            serial: 1,
            last_pointer_button_serial: None,
            last_output_size: (640u64 << 32) | 480,
            last_physical_output_size: (640u64 << 32) | 480,
            last_output_scale_120: 120,
            pending_callbacks: Vec::new(),
            presentation: &presentation,
            presented_at: &AtomicU64::new(0),
            feedback_requests: HashMap::new(),
            feedback_queue: Vec::new(),
            toplevel_icons: HashMap::new(),
            surface_colors: HashMap::new(),
            pending_surface_colors: HashMap::new(),
            alpha_modifiers: HashMap::new(),
            surface_alpha: HashMap::new(),
            pending_alpha: HashMap::new(),
            hints: Default::default(),
            last_refresh: 0,
            last_color_generation: 0,
            output_size: &output_size,
            physical_output_size: &output_size,
            output_scale_120: &AtomicU32::new(120),
            input: &input,
            clipboard: &clipboard,
            bell: &bell,
            theme: &theme,
            next_server_id: 0xff00_0000,
            trusted_shell: false,
            capture_client: false,
            shell_positions: HashMap::new(),
            gpu: &gpu,
            a11y: A11yConn::new(Arc::default()),
            security_context: None,
            shared_state: None,
            wake_peers: false,
            current_dmabufs: HashMap::new(),
            pending_releases: Vec::new(),
            initial_configures: HashMap::new(),
            window_geometry: HashMap::new(),
            surface_offsets: HashMap::new(),
            pointer_surface: None,
            pending_input_regions: HashMap::new(),
            input_regions: HashMap::new(),
            // Crystal draws its frame, so the configure leaves room for it.
            server_decorated: HashSet::from([8]),
        };

        for (width, height) in [(800, 600), (1024, 768), (777, 555)] {
            output_size.store((width << 32) | height, Ordering::Release);
            send_pending_output(&mut server_connection, &mut objects, &mut context).unwrap();
            let geometry = client_connection.receive().unwrap();
            assert_eq!((geometry.sender_id, geometry.opcode), (3, 0));
            let mode = client_connection.receive().unwrap();
            assert_eq!((mode.sender_id, mode.opcode), (3, 1));
            let mut mode_reader = Reader::new(&mode.body);
            assert_eq!(mode_reader.uint().unwrap(), 3);
            assert_eq!(mode_reader.int().unwrap(), width as i32);
            assert_eq!(mode_reader.int().unwrap(), height as i32);
            assert_eq!(mode_reader.int().unwrap(), 60_000);
            assert_eq!(client_connection.receive().unwrap().opcode, 3);
            assert_eq!(client_connection.receive().unwrap().opcode, 4);
            assert_eq!(client_connection.receive().unwrap().opcode, 5);
            assert_eq!(client_connection.receive().unwrap().opcode, 2);

            let toplevel = client_connection.receive().unwrap();
            assert_eq!((toplevel.sender_id, toplevel.opcode), (8, 0));
            let mut configure = Reader::new(&toplevel.body);
            assert_eq!(configure.int().unwrap(), width as i32);
            assert_eq!(configure.int().unwrap(), height as i32 - 30);
            let mut states = Vec::new();
            states.extend(1u32.to_ne_bytes());
            states.extend(4u32.to_ne_bytes());
            assert_eq!(configure.array().unwrap(), states);
            let surface = client_connection.receive().unwrap();
            assert_eq!((surface.sender_id, surface.opcode), (7, 0));
            assert_ne!(Reader::new(&surface.body).uint().unwrap(), 0);
        }
        assert_eq!(context.last_output_size, (777u64 << 32) | 555);
    }

    #[test]
    fn private_shell_global_streams_state_and_routes_actions() {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = Arc::new(Mutex::new(vec![SurfaceSnapshot {
            client_id: 9,
            surface_id: 12,
            width: 40,
            height: 30,
            buffer_size: (40, 30),
            pixels: vec![0; 1200].into(),
            title: "Shell Test".into(),
            app_id: "test.shell".into(),
            maximized: false,
            fullscreen: false,
            tiled: false,
            floating: false,
            focused: false,
            decoration_hover: None,
            flat: false,
            scaled: false,
            x: 10,
            y: 20,
            workspace: 0,
            minimized: false,
            kind: SurfaceKind::Application,
            argb: false,
            glass_regions: Vec::new().into(),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            pixel_bounds: None,
            client_decorated: false,
            icon: None,
            input_region: None,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
            anchor: None,
        }]));
        let server_shared = Arc::clone(&shared);
        let input = Arc::new(Mutex::new(InputHub::default()));
        let thread = std::thread::spawn(move || {
            serve_client(
                server_stream,
                u64::MAX,
                true,
                ClientShared {
                    bell: Arc::default(),
                    surfaces: server_shared,
                    presentation: Arc::new(AtomicU64::new(0)),
                    presented_at: Arc::new(AtomicU64::new(0)),
                    keymap: Arc::new(Mutex::new(None)),
                    output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                    physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                    output_scale_120: Arc::new(AtomicU32::new(120)),
                    input,
                    clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
                    theme: Arc::default(),
                    gpu: GpuShared::default(),
                    a11y: Arc::default(),
                },
            )
        });
        let mut client = Connection::from_stream(client_stream).unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut shell_global = None;
        for _ in 0..PUBLIC_GLOBALS + 1 {
            let global = client.receive().unwrap();
            let mut reader = Reader::new(&global.body);
            let name = reader.uint().unwrap();
            if reader.string().unwrap() == "crystal_shell_v1" {
                shell_global = Some(name);
            }
        }
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(shell_global.unwrap())
                    .string("crystal_shell_v1")
                    .uint(1)
                    .new_id(3),
            )
            .unwrap();
        client.send(1, 0, Arguments::new().new_id(4)).unwrap();
        let reset = client.receive().unwrap();
        assert_eq!((reset.sender_id, reset.opcode), (3, 0));
        let window = client.receive().unwrap();
        assert_eq!((window.sender_id, window.opcode), (3, 1));
        let done = client.receive().unwrap();
        assert_eq!((done.sender_id, done.opcode), (3, 2));
        assert_eq!(client.receive().unwrap().sender_id, 4);
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(GLOBAL_COMPOSITOR)
                    .string("wl_compositor")
                    .uint(4)
                    .new_id(5),
            )
            .unwrap();
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(GLOBAL_SHM)
                    .string("wl_shm")
                    .uint(1)
                    .new_id(6),
            )
            .unwrap();
        client.send(5, 0, Arguments::new().new_id(7)).unwrap();
        client
            .send(3, 6, Arguments::new().object(7).uint(2))
            .unwrap();
        let mut panel_file = memfd().unwrap();
        panel_file.write_all(&[0x30, 0x20, 0x10, 0xff]).unwrap();
        client
            .send_fd(6, 0, Arguments::new().new_id(8).int(4), panel_file.as_fd())
            .unwrap();
        client
            .send(
                8,
                0,
                Arguments::new()
                    .new_id(9)
                    .int(0)
                    .int(1)
                    .int(1)
                    .int(4)
                    .uint(1),
            )
            .unwrap();
        client
            .send(7, 1, Arguments::new().object(9).int(0).int(0))
            .unwrap();
        client.send(7, 6, Arguments::new()).unwrap();
        for _ in 0..50 {
            if shared.lock().unwrap().len() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(shared.lock().unwrap()[1].kind, SurfaceKind::Panel);
        client
            .send(7, 1, Arguments::new().object(0).int(0).int(0))
            .unwrap();
        client.send(7, 6, Arguments::new()).unwrap();
        for _ in 0..50 {
            if shared.lock().unwrap().len() == 1 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(shared.lock().unwrap().len(), 1);
        client
            .send(3, 1, Arguments::new().uint(9).uint(0).uint(12))
            .unwrap();
        for _ in 0..50 {
            if shared.lock().unwrap()[0].minimized {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(shared.lock().unwrap()[0].minimized);
        drop(client);
        let _ = thread.join();
    }

    /// Reads events until `sender` sends `opcode`, skipping unrelated ones
    /// (buffer releases, configures from layout changes).
    fn expect_event(client: &mut Connection, sender: u32, opcode: u16) -> Message {
        for _ in 0..64 {
            let event = client.receive().unwrap();
            if (event.sender_id, event.opcode) == (sender, opcode) {
                return event;
            }
        }
        panic!("no event {opcode} from object {sender}");
    }

    fn wait_for(mut done: impl FnMut() -> bool) {
        for _ in 0..200 {
            if done() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        panic!("condition not reached");
    }

    #[test]
    fn presentation_dialog_and_toplevel_icon_protocols() {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = Arc::new(Mutex::new(Vec::<SurfaceSnapshot>::new()));
        let presentation = Arc::new(AtomicU64::new(0));
        let presented_at = Arc::new(AtomicU64::new(0));
        let input = Arc::new(Mutex::new(InputHub::default()));
        let thread = {
            let shared = ClientShared {
                bell: Arc::default(),
                surfaces: Arc::clone(&shared),
                presentation: Arc::clone(&presentation),
                presented_at: Arc::clone(&presented_at),
                keymap: Arc::new(Mutex::new(None)),
                output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                output_scale_120: Arc::new(AtomicU32::new(120)),
                input: Arc::clone(&input),
                clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
                theme: Arc::default(),
                gpu: GpuShared::default(),
                a11y: Arc::default(),
            };
            std::thread::spawn(move || serve_client(server_stream, 7, false, shared))
        };
        let mut client = Connection::from_stream(client_stream).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS {
            let event = client.receive().unwrap();
            let mut reader = Reader::new(&event.body);
            let name = reader.uint().unwrap();
            let interface = reader.string().unwrap().to_owned();
            globals.insert(interface, (name, reader.uint().unwrap()));
        }
        for interface in [
            "wp_presentation",
            "xdg_wm_dialog_v1",
            "xdg_toplevel_icon_manager_v1",
            "xdg_toplevel_drag_manager_v1",
            "wp_viewporter",
            "xdg_wm_base",
        ] {
            assert!(globals.contains_key(interface), "{interface} is advertised");
        }
        let bind = |client: &mut Connection, interface: &str, version: u32, id: u32| {
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(globals[interface].0)
                        .string(interface)
                        .uint(version)
                        .new_id(id),
                )
                .unwrap();
        };
        bind(&mut client, "wl_compositor", 4, 3);
        bind(&mut client, "wl_shm", 1, 4);
        bind(&mut client, "xdg_wm_base", 6, 5);
        bind(&mut client, "wl_output", 4, 6);
        bind(&mut client, "wp_presentation", 1, 7);
        bind(&mut client, "xdg_wm_dialog_v1", 1, 8);
        bind(&mut client, "xdg_toplevel_icon_manager_v1", 1, 9);
        let clock = expect_event(&mut client, 7, 0);
        assert_eq!(
            Reader::new(&clock.body).uint().unwrap(),
            crystal_sys::time::MONOTONIC_CLOCK_ID
        );
        let size = expect_event(&mut client, 9, 0);
        assert_eq!(Reader::new(&size.body).int().unwrap(), 48);
        expect_event(&mut client, 9, 1);

        // One pool: window A 40×30, dialog B 20×10, then a 2×2 icon.
        let icon_pixels = [0xff11_2233u32, 0x8040_2010, 0, 0xffff_ffff];
        let mut file = memfd().unwrap();
        file.set_len(5616).unwrap();
        file.seek(SeekFrom::Start(5600)).unwrap();
        for pixel in icon_pixels {
            file.write_all(&pixel.to_ne_bytes()).unwrap();
        }
        client
            .send_fd(4, 0, Arguments::new().new_id(10).int(5616), file.as_fd())
            .unwrap();
        for (id, offset, width, height) in [(23, 0, 40, 30), (33, 4800, 20, 10), (41, 5600, 2, 2)] {
            client
                .send(
                    10,
                    0,
                    Arguments::new()
                        .new_id(id)
                        .int(offset)
                        .int(width)
                        .int(height)
                        .int(width * 4)
                        .uint(0),
                )
                .unwrap();
        }
        fn configure_and_map(client: &mut Connection, ids: (u32, u32, u32, u32)) -> (i32, i32) {
            let (surface, xdg, toplevel, buffer) = ids;
            client.send(surface, 6, Arguments::new()).unwrap();
            let configure = expect_event(client, toplevel, 0);
            let mut reader = Reader::new(&configure.body);
            let size = (reader.int().unwrap(), reader.int().unwrap());
            let serial = expect_event(client, xdg, 0);
            let serial = Reader::new(&serial.body).uint().unwrap();
            client.send(xdg, 4, Arguments::new().uint(serial)).unwrap();
            client
                .send(surface, 1, Arguments::new().object(buffer).int(0).int(0))
                .unwrap();
            client.send(surface, 6, Arguments::new()).unwrap();
            size
        }
        let snapshot = |surface: u32| {
            shared
                .lock()
                .unwrap()
                .iter()
                .find(|s| s.surface_id == surface)
                .map(|s| (s.x, s.y, s.width, s.height, s.icon.clone()))
        };

        // Window A.
        client.send(3, 0, Arguments::new().new_id(20)).unwrap();
        client
            .send(5, 2, Arguments::new().new_id(21).object(20))
            .unwrap();
        client.send(21, 1, Arguments::new().new_id(22)).unwrap();
        configure_and_map(&mut client, (20, 21, 22, 23));
        wait_for(|| snapshot(20).is_some());

        // xdg_toplevel_icon_v1: pixels are read when the icon is set and
        // shown from the next commit.
        client.send(9, 1, Arguments::new().new_id(40)).unwrap();
        client
            .send(40, 2, Arguments::new().object(41).int(1))
            .unwrap();
        client
            .send(40, 1, Arguments::new().string("firefox"))
            .unwrap();
        client
            .send(9, 2, Arguments::new().object(22).object(40))
            .unwrap();
        client.send(40, 0, Arguments::new()).unwrap();
        assert!(snapshot(20).unwrap().4.is_none());
        client.send(20, 6, Arguments::new()).unwrap();
        wait_for(|| snapshot(20).unwrap().4.is_some());
        let icon = snapshot(20).unwrap().4.unwrap();
        assert_eq!(icon.name.as_deref(), Some("firefox"));
        assert_eq!((icon.size, &*icon.pixels), (2, &icon_pixels[..]));
        let titlebar = icon.titlebar.as_ref().unwrap();
        assert_eq!(titlebar.len(), 16 * 16);
        assert_eq!(titlebar[0], 0xff11_2233);

        // wp_presentation: a second commit supersedes the first update,
        // and the shown one reports the frame's time and sequence.
        client
            .send(7, 1, Arguments::new().object(20).new_id(50))
            .unwrap();
        client.send(20, 6, Arguments::new()).unwrap();
        client
            .send(7, 1, Arguments::new().object(20).new_id(51))
            .unwrap();
        client.send(20, 6, Arguments::new()).unwrap();
        expect_event(&mut client, 50, 2);
        let deleted = expect_event(&mut client, 1, 1);
        assert_eq!(Reader::new(&deleted.body).uint().unwrap(), 50);
        presented_at.store(5_000_000_123, Ordering::Release);
        presentation.fetch_add(1, Ordering::Release);
        client.send(1, 0, Arguments::new().new_id(52)).unwrap();
        let sync = expect_event(&mut client, 51, 0);
        assert_eq!(Reader::new(&sync.body).uint().unwrap(), 6);
        let presented = expect_event(&mut client, 51, 1);
        let mut reader = Reader::new(&presented.body);
        let fields: Vec<u32> = (0..7).map(|_| reader.uint().unwrap()).collect();
        assert_eq!(fields, [0, 5, 123, 0, 0, 1, 0]);
        let deleted = expect_event(&mut client, 1, 1);
        assert_eq!(Reader::new(&deleted.body).uint().unwrap(), 51);

        // Dialog B: transient for A and modal. It floats at its own size,
        // opens centred over A, and takes A's focus.
        client.send(3, 0, Arguments::new().new_id(30)).unwrap();
        client
            .send(5, 2, Arguments::new().new_id(31).object(30))
            .unwrap();
        client.send(31, 1, Arguments::new().new_id(32)).unwrap();
        client.send(32, 1, Arguments::new().object(22)).unwrap();
        client
            .send(8, 1, Arguments::new().new_id(34).object(32))
            .unwrap();
        client.send(34, 1, Arguments::new()).unwrap();
        assert_eq!(configure_and_map(&mut client, (30, 31, 32, 33)), (0, 0));
        wait_for(|| snapshot(30).is_some());
        let parent = snapshot(20).unwrap();
        let dialog = snapshot(30).unwrap();
        assert_eq!((dialog.0, dialog.1), (parent.0 + 10, parent.1 + 10));
        {
            let mut hub = input.lock().unwrap();
            let window = hub.wm.window((7, 30)).unwrap();
            assert_eq!((window.parent, window.modal), (Some((7, 20)), true));
            assert!(window.floating);
            assert_eq!(hub.wm.focused(), Some((7, 30)));
            assert_eq!(hub.keyboard_focus, Some((7, 30)));
            hub.wm.set_focused(Some((7, 20)));
            assert_eq!(hub.wm.focused(), Some((7, 30)));
            assert!(hub.wm.stacking_key((7, 30)) > hub.wm.stacking_key((7, 20)));
        }
        // Unsetting modal returns the focus rule to normal.
        client.send(34, 2, Arguments::new()).unwrap();
        wait_for(|| {
            input
                .lock()
                .unwrap()
                .wm
                .window((7, 30))
                .is_some_and(|w| !w.modal)
        });

        // A second xdg_dialog_v1 for the same toplevel is fatal.
        client
            .send(8, 1, Arguments::new().new_id(35).object(32))
            .unwrap();
        assert!(thread.join().unwrap().is_err());
    }

    #[test]
    fn toplevel_drag_moves_the_window_and_skips_it_as_a_target() {
        fn window(client_id: u64, x: i32) -> SurfaceSnapshot {
            SurfaceSnapshot {
                client_id,
                surface_id: 7,
                width: 100,
                height: 100,
                buffer_size: (100, 100),
                pixels: vec![0; 10_000].into(),
                title: String::new(),
                app_id: String::new(),
                maximized: false,
                fullscreen: false,
                tiled: false,
                floating: false,
                focused: false,
                decoration_hover: None,
                flat: false,
                scaled: false,
                x,
                y: 0,
                workspace: 0,
                minimized: false,
                kind: SurfaceKind::Application,
                argb: false,
                glass_regions: Vec::new().into(),
                history: DamageHistory::default(),
                dmabuf: None,
                source_offset: (0, 0),
                pixel_bounds: None,
                client_decorated: true,
                icon: None,
                input_region: None,
                color: None,
                alpha_multiplier: u32::MAX,
                hints: Default::default(),
                anchor: None,
            }
        }
        let surfaces = Arc::new(Mutex::new(vec![window(82, 200), window(81, 0)]));
        let server = InnerServer {
            bell: Arc::new(Bell::default()),
            stop_waker: Arc::new(Waker::new().unwrap()),
            path: PathBuf::from("/tmp/crystal-inner-toplevel-drag-test-nonexistent"),
            display_name: "test".into(),
            surfaces,
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            presentation: Arc::new(AtomicU64::new(0)),
            presented_at: Arc::new(AtomicU64::new(0)),
            keymap: Arc::new(Mutex::new(None)),
            repeat: Mutex::new(DEFAULT_REPEAT),
            output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            output_scale_120: Arc::new(AtomicU32::new(120)),
            input: Arc::new(Mutex::new(InputHub {
                pointer_focus: Some((81, 7)),
                pointer_x: 10.0,
                pointer_y: 10.0,
                ..InputHub::default()
            })),
            clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
            theme: Arc::default(),
            protocol_errors: Arc::new(AtomicU64::new(0)),
            gpu: GpuShared::default(),
            a11y: Arc::default(),
        };
        server.input.lock().unwrap().wm.set_layout_mode(
            LayoutMode::Floating,
            (800, 600),
            (0, 0),
            Instant::now(),
        );
        let connect = |client_id: u64| {
            let (server_stream, client_stream) = UnixStream::pair().unwrap();
            let shared = server.client_shared();
            let thread =
                std::thread::spawn(move || serve_client(server_stream, client_id, false, shared));
            let mut client = Connection::from_stream(client_stream).unwrap();
            client
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            client.send(1, 1, Arguments::new().new_id(2)).unwrap();
            for _ in 0..PUBLIC_GLOBALS {
                client.receive().unwrap();
            }
            for (name, interface, version, id) in [
                (GLOBAL_SEAT, "wl_seat", 7, 3),
                (GLOBAL_DATA_DEVICE_MANAGER, "wl_data_device_manager", 3, 4),
                (GLOBAL_COMPOSITOR, "wl_compositor", 4, 6),
                (GLOBAL_XDG_WM_BASE, "xdg_wm_base", 6, 10),
                (GLOBAL_TOPLEVEL_DRAG, "xdg_toplevel_drag_manager_v1", 1, 13),
            ] {
                client
                    .send(
                        2,
                        0,
                        Arguments::new()
                            .uint(name)
                            .string(interface)
                            .uint(version)
                            .new_id(id),
                    )
                    .unwrap();
            }
            client.send(3, 0, Arguments::new().new_id(9)).unwrap();
            client
                .send(4, 1, Arguments::new().new_id(5).object(3))
                .unwrap();
            client.send(6, 0, Arguments::new().new_id(7)).unwrap();
            (client, thread)
        };
        let (mut source, source_thread) = connect(81);
        let (mut target, target_thread) = connect(82);
        // The source's surface 7 is an xdg_toplevel; attach it to a drag.
        source
            .send(10, 2, Arguments::new().new_id(11).object(7))
            .unwrap();
        source.send(11, 1, Arguments::new().new_id(12)).unwrap();
        source.send(4, 0, Arguments::new().new_id(8)).unwrap();
        source
            .send(8, 0, Arguments::new().string("application/x-tab"))
            .unwrap();
        source.send(8, 2, Arguments::new().uint(2)).unwrap();
        source
            .send(13, 1, Arguments::new().new_id(14).object(8))
            .unwrap();
        source
            .send(14, 1, Arguments::new().object(12).int(5).int(6))
            .unwrap();
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        });
        let grab = expect_event(&mut source, 9, 3);
        let serial = Reader::new(&grab.body).uint().unwrap();
        source
            .send(
                5,
                0,
                Arguments::new().object(8).object(7).object(0).uint(serial),
            )
            .unwrap();
        wait_for(|| {
            server
                .clipboard
                .lock()
                .unwrap()
                .drag
                .as_ref()
                .is_some_and(|drag| drag.toplevel.is_some())
        });
        // The window follows the pointer at the attach offset, and the
        // window under it (not the dragged one) is the drop target.
        server.forward_input(InputEvent::PointerMotion { x: 220.0, y: 30.0 });
        let position = |client: u64| {
            server
                .surfaces
                .lock()
                .unwrap()
                .iter()
                .find(|s| s.client_id == client)
                .map(|s| (s.x, s.y))
                .unwrap()
        };
        // The dragged window now covers the pointer, yet the target is the
        // window beneath it.
        assert_eq!(position(81), (215, 24));
        assert_eq!(position(82), (200, 0));
        let enter = expect_event(&mut target, 5, 1);
        let mut reader = Reader::new(&enter.body);
        let _serial = reader.uint().unwrap();
        assert_eq!(reader.uint().unwrap(), 7);
        // After the drop the window stays where it was dragged, and the
        // drag object may be destroyed.
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: false,
        });
        expect_event(&mut source, 8, 3);
        source.send(14, 0, Arguments::new()).unwrap();
        server.forward_input(InputEvent::PointerMotion { x: 400.0, y: 300.0 });
        assert_eq!(position(81), (215, 24));
        // A source used for a toplevel drag cannot become a selection.
        source.send(4, 0, Arguments::new().new_id(15)).unwrap();
        source
            .send(15, 0, Arguments::new().string("text/plain"))
            .unwrap();
        source
            .send(13, 1, Arguments::new().new_id(16).object(15))
            .unwrap();
        source
            .send(5, 1, Arguments::new().object(15).uint(serial))
            .unwrap();
        assert!(source_thread.join().unwrap().is_err());
        drop(target);
        target_thread.join().unwrap().ok();
    }

    fn memfd() -> io::Result<File> {
        crystal_sys::shm::memfd("crystal-inner-test")
    }

    #[test]
    fn media_keys_go_to_the_shell_and_never_to_the_focused_window() {
        let server = test_server(Vec::new());
        server.input.lock().unwrap().keyboard_focus = Some((7, 1));
        for (key, pressed) in [
            (115, true),
            (115, true),
            (115, false),
            (30, true),
            (224, true),
        ] {
            server.forward_input(InputEvent::Key { key, pressed });
        }
        let hub = server.input.lock().unwrap();
        assert_eq!(hub.media_keys, [115, 115, 224]);
        let keys: Vec<u32> = hub.queues[&7]
            .iter()
            .filter_map(|event| match event {
                RoutedInput::Key { key, .. } => Some(*key),
                _ => None,
            })
            .collect();
        assert_eq!(keys, [30]);
    }

    /// Super+Alt keys belong to a listening screen reader: apps see
    /// neither press nor release, Start does not open, and without a reader
    /// (or while locked) the keys reach the focused window as before.
    #[test]
    fn screen_reader_keys_reach_only_a_listening_reader() {
        let server = test_server(Vec::new());
        server.input.lock().unwrap().keyboard_focus = Some((7, 1));
        let app_keys = |server: &InnerServer| -> Vec<(u32, bool)> {
            server
                .input
                .lock()
                .unwrap()
                .queues
                .get(&7)
                .map(|queue| {
                    queue
                        .iter()
                        .filter_map(|event| match event {
                            RoutedInput::Key { key, pressed } => Some((*key, *pressed)),
                            _ => None,
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let chord = |server: &InnerServer, key: u32| {
            for (key, pressed) in [
                (125, true),
                (56, true),
                (key, true),
                (key, false),
                (56, false),
                (125, false),
            ] {
                server.forward_input(InputEvent::Key { key, pressed });
            }
        };
        // No reader: Super+Alt+Right is an ordinary key for the app.
        chord(&server, 106);
        assert!(app_keys(&server).contains(&(106, true)));
        server.input.lock().unwrap().queues.clear();
        let reader = {
            let mut hub = server.a11y.lock().unwrap();
            hub.set_policy(
                a11y::A11yPolicy {
                    screen_reader: true,
                    ..a11y::A11yPolicy::default()
                },
                &[],
            );
            let reader = hub.register_consumer(ConsumerKind::ScreenReader);
            hub.consumer_hello(reader);
            hub.take_consumer_events(reader);
            reader
        };
        chord(&server, 106);
        chord(&server, 35);
        server.forward_input(InputEvent::Key {
            key: 42,
            pressed: true,
        });
        chord(&server, 35);
        let commands: Vec<u32> = server
            .a11y
            .lock()
            .unwrap()
            .take_consumer_events(reader)
            .into_iter()
            .filter_map(|event| match event {
                a11y::ConsumerEvent::Command(command) => Some(command),
                _ => None,
            })
            .collect();
        assert_eq!(
            commands,
            [
                a11y::wire::COMMAND_NEXT,
                a11y::wire::COMMAND_NEXT_HEADING,
                a11y::wire::COMMAND_PREVIOUS_HEADING
            ]
        );
        assert!(
            app_keys(&server)
                .iter()
                .all(|&(key, _)| !matches!(key, 106 | 35)),
            "{:?}",
            app_keys(&server)
        );
        assert_eq!(server.take_panel_request(), None, "Start stayed shut");
        server.forward_input(InputEvent::Key {
            key: 42,
            pressed: false,
        });
        // Locked: the reader hears nothing and the keys pass on as before
        // (the lock screen takes them).
        server.input.lock().unwrap().queues.clear();
        server.set_a11y_gate(true, true);
        server.a11y.lock().unwrap().take_consumer_events(reader);
        chord(&server, 106);
        assert!(
            server
                .a11y
                .lock()
                .unwrap()
                .take_consumer_events(reader)
                .is_empty()
        );
        assert!(app_keys(&server).contains(&(106, true)));
    }

    #[test]
    fn frames_and_pointer_motion_wake_only_the_clients_involved() {
        let panel = Rect {
            x: 0,
            y: 560,
            width: 800,
            height: 40,
        };
        let server = test_server(vec![shell_surface(
            1,
            SurfaceKind::Panel,
            panel,
            vec![0xff00_0000; 800 * 40],
        )]);
        let app = server.bell.register(7).unwrap();
        let shell = server.bell.register(SHELL_CLIENT).unwrap();
        // A frame wakes the client waiting on it, once, and no one else.
        server.bell.wait_for_frame(7);
        server.presented();
        assert!(app.drain());
        assert!(!shell.drain());
        server.presented();
        assert!(!app.drain());
        // Motion over the taskbar concerns the shell alone.
        for x in [100.0, 120.0] {
            server.forward_input(InputEvent::PointerMotion { x, y: 580.0 });
            assert!(shell.drain());
            server.input.lock().unwrap().queues.clear();
        }
        assert!(!app.drain());
        // Other input still reaches everyone.
        server.forward_input(InputEvent::Key {
            key: 30,
            pressed: true,
        });
        assert!(app.drain());
        assert!(shell.drain());
    }

    #[test]
    fn only_content_requests_skip_waking_peers() {
        let objects = HashMap::from([
            (1, Object::Display),
            (
                4,
                Object::Surface {
                    attached: None,
                    role: None,
                    frame_callbacks: Vec::new(),
                    glass_regions: Vec::new(),
                    glass_dirty: false,
                    buffer_scale: 1,
                    pending_buffer_scale: 1,
                    damage: None,
                    surface_damage: None,
                },
            ),
            (
                15,
                Object::Region {
                    rectangles: Vec::new(),
                },
            ),
        ]);
        let request = |sender_id, opcode| Message {
            sender_id,
            opcode,
            body: Vec::new(),
            fds: Default::default(),
        };
        // attach, damage, frame, commit, damage_buffer; a region; sync.
        for (sender, opcode) in [(4, 1), (4, 2), (4, 3), (4, 6), (4, 9), (15, 1), (1, 0)] {
            assert!(content_only_request(&objects, &request(sender, opcode)));
        }
        // wl_surface.destroy, wl_display.get_registry, an unknown object.
        for (sender, opcode) in [(4, 0), (1, 1), (99, 0)] {
            assert!(!content_only_request(&objects, &request(sender, opcode)));
        }
    }

    fn test_server(surfaces: Vec<SurfaceSnapshot>) -> InnerServer {
        InnerServer {
            bell: Arc::default(),
            stop_waker: Arc::new(Waker::new().unwrap()),
            path: PathBuf::from("/tmp/crystal-inner-routing-test-nonexistent"),
            display_name: "test".into(),
            surfaces: Arc::new(Mutex::new(surfaces)),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            presentation: Arc::new(AtomicU64::new(0)),
            presented_at: Arc::new(AtomicU64::new(0)),
            keymap: Arc::new(Mutex::new(None)),
            repeat: Mutex::new(DEFAULT_REPEAT),
            output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
            output_scale_120: Arc::new(AtomicU32::new(120)),
            input: Arc::new(Mutex::new(InputHub::default())),
            clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
            theme: Arc::default(),
            protocol_errors: Arc::new(AtomicU64::new(0)),
            gpu: GpuShared::default(),
            a11y: Arc::default(),
        }
    }

    fn shell_surface(id: u32, kind: SurfaceKind, rect: Rect, pixels: Vec<u32>) -> SurfaceSnapshot {
        SurfaceSnapshot {
            client_id: SHELL_CLIENT,
            surface_id: id,
            width: rect.width,
            height: rect.height,
            buffer_size: (rect.width, rect.height),
            pixels: pixels.into(),
            title: String::new(),
            app_id: String::new(),
            maximized: false,
            fullscreen: false,
            tiled: false,
            floating: false,
            focused: false,
            decoration_hover: None,
            flat: false,
            scaled: false,
            x: rect.x,
            y: rect.y,
            workspace: 0,
            minimized: false,
            kind,
            argb: true,
            glass_regions: Vec::new().into(),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            pixel_bounds: None,
            client_decorated: false,
            icon: None,
            input_region: None,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
            anchor: None,
        }
    }

    #[test]
    fn hit_testing_follows_stacking_and_passes_through_transparent_glass() {
        let window = SurfaceSnapshot {
            client_id: 5,
            kind: SurfaceKind::Application,
            argb: false,
            ..shell_surface(
                1,
                SurfaceKind::Application,
                Rect {
                    x: 100,
                    y: 100,
                    width: 400,
                    height: 400,
                },
                vec![0xff00_0000; 160_000],
            )
        };
        // A dock whose left half is transparent, inserted before the window.
        let mut dock = vec![0x8000_0000u32; 200 * 50];
        for row in dock.chunks_mut(200) {
            row[..100].fill(0);
        }
        let dock = shell_surface(
            2,
            SurfaceKind::Panel,
            Rect {
                x: 200,
                y: 450,
                width: 200,
                height: 50,
            },
            dock,
        );
        let surfaces = vec![dock, window];
        let wm = WindowManager::new();
        // The panel draws above the window even though it was created first.
        assert_eq!(
            hit_window(&surfaces, &wm, 0, 350.0, 470.0).unwrap().0,
            SHELL_CLIENT
        );
        // Its transparent half lets the click reach the window below.
        assert_eq!(hit_window(&surfaces, &wm, 0, 250.0, 470.0).unwrap().0, 5);
    }

    #[test]
    fn clicks_outside_a_subsurface_input_region_reach_the_window_below() {
        // Firefox draws into a subsurface with an empty input region; GTK
        // only handles clicks on the window surface under it.
        let rect = Rect {
            x: 100,
            y: 100,
            width: 400,
            height: 400,
        };
        let window = SurfaceSnapshot {
            client_id: 5,
            argb: false,
            ..shell_surface(
                1,
                SurfaceKind::Application,
                rect,
                vec![0xff00_0000; 160_000],
            )
        };
        let content = SurfaceSnapshot {
            client_id: 5,
            argb: false,
            input_region: Some(InputRegion::from(&[(0, 0, 50, 50)][..])),
            ..shell_surface(2, SurfaceKind::Subsurface, rect, vec![0xff00_0000; 160_000])
        };
        let surfaces = vec![window, content];
        let wm = WindowManager::new();
        assert_eq!(hit_window(&surfaces, &wm, 0, 300.0, 300.0).unwrap().1, 1);
        assert_eq!(hit_window(&surfaces, &wm, 0, 120.0, 120.0).unwrap().1, 2);
        let empty = SurfaceSnapshot {
            input_region: Some(InputRegion::from(&[][..])),
            ..surfaces[1].clone()
        };
        let surfaces = vec![surfaces[0].clone(), empty];
        assert_eq!(hit_window(&surfaces, &wm, 0, 120.0, 120.0).unwrap().1, 1);
    }

    #[test]
    fn subsurfaces_stack_move_and_hide_with_their_window() {
        // Tor Browser draws its page in a subsurface: it must stay under
        // windows above the browser and follow drags without a commit.
        let rect = |x| Rect {
            x,
            y: 100,
            width: 400,
            height: 400,
        };
        let browser = SurfaceSnapshot {
            client_id: 5,
            argb: false,
            ..shell_surface(1, SurfaceKind::Application, rect(100), vec![0; 0])
        };
        let page = SurfaceSnapshot {
            client_id: 5,
            argb: false,
            anchor: Some(SubsurfaceAnchor {
                root: 1,
                offset: (0, 40),
            }),
            ..shell_surface(2, SurfaceKind::Subsurface, rect(100), vec![0; 0])
        };
        let other = SurfaceSnapshot {
            client_id: 6,
            argb: false,
            ..shell_surface(1, SurfaceKind::Application, rect(300), vec![0; 0])
        };
        let mut wm = WindowManager::new();
        let now = Instant::now();
        for id in [(5, 1), (6, 1)] {
            wm.insert_window(id, rect(0), (1920, 1080), (0, 0), now);
        }
        wm.set_focused(Some((6, 1)));
        let mut surfaces = vec![browser, page, other];
        follow_anchors(&mut surfaces);
        assert_eq!((surfaces[1].x, surfaces[1].y), (100, 140));
        assert_eq!(hit_window(&surfaces, &wm, 0, 350.0, 300.0).unwrap().0, 6);
        assert_eq!(hit_window(&surfaces, &wm, 0, 150.0, 300.0).unwrap().1, 2);
        let keys = stack_keys(&wm, &surfaces);
        assert!(keys[0] < keys[1] && keys[1] < keys[2]);

        surfaces[0].x = 900;
        follow_anchors(&mut surfaces);
        assert_eq!((surfaces[1].x, surfaces[1].y), (900, 140));

        surfaces[0].minimized = true;
        assert!(hit_window(&surfaces, &wm, 0, 950.0, 300.0).is_none());
    }

    #[test]
    fn popup_positioner_follows_the_protocol_anchor_and_gravity() {
        // A GTK submenu: the item's top-right corner, growing right and down.
        let submenu = PositionerState {
            size: Some((200, 300)),
            anchor_rect: Some((10, 40, 180, 30)),
            anchor: 7,
            gravity: 8,
            ..PositionerState::default()
        };
        assert_eq!(popup_geometry(&submenu, None), (190, 40, 200, 300));
        // A menu-bar menu: under the button, growing down and right.
        let menu = PositionerState {
            anchor: 6,
            gravity: 8,
            ..submenu.clone()
        };
        assert_eq!(popup_geometry(&menu, None), (10, 70, 200, 300));
        // A centred tooltip above its anchor.
        let tooltip = PositionerState {
            anchor: 1,
            gravity: 1,
            ..submenu
        };
        assert_eq!(popup_geometry(&tooltip, None), (0, -260, 200, 300));
    }

    #[test]
    fn popups_stay_on_the_output_as_their_adjustments_allow() {
        // The parent sits at (1700, 700) on a 1920x1080 output.
        let bounds = Some(Rect {
            x: -1700,
            y: -700,
            width: 1920,
            height: 1080,
        });
        let submenu = PositionerState {
            size: Some((200, 300)),
            anchor_rect: Some((0, 100, 180, 30)),
            anchor: 7,
            gravity: 8,
            ..PositionerState::default()
        };
        // No adjustments allowed: left where the client asked.
        assert_eq!(popup_geometry(&submenu, bounds), (180, 100, 200, 300));
        // Flip opens it to the left of the item and upward from its
        // bottom edge.
        let adjusted = PositionerState {
            constraint_adjustment: 4 | 8 | 1 | 2,
            ..submenu.clone()
        };
        assert_eq!(popup_geometry(&adjusted, bounds), (-200, -170, 200, 300));
        // Slide only: pushed in from the right edge.
        let slid = PositionerState {
            constraint_adjustment: 1 | 2,
            ..submenu.clone()
        };
        assert_eq!(popup_geometry(&slid, bounds), (20, 80, 200, 300));
        // Too tall to fit at all: slide keeps the top visible, resize
        // trims the rest.
        let tall = PositionerState {
            size: Some((200, 2000)),
            constraint_adjustment: 2 | 32,
            ..submenu
        };
        assert_eq!(popup_geometry(&tall, bounds), (180, -700, 200, 1080));
    }

    #[test]
    fn window_popups_stack_above_the_taskbar_and_fullscreen_windows() {
        let rect = |y| Rect {
            x: 0,
            y,
            width: 200,
            height: 200,
        };
        let mut wm = WindowManager::new();
        let now = Instant::now();
        wm.insert_window((5, 1), rect(0), (1920, 1080), (0, 0), now);
        let window = SurfaceSnapshot {
            client_id: 5,
            ..shell_surface(1, SurfaceKind::Application, rect(0), vec![0; 0])
        };
        let menu = SurfaceSnapshot {
            client_id: 5,
            ..shell_surface(2, SurfaceKind::Popup, rect(1000), vec![0; 0])
        };
        let taskbar = shell_surface(3, SurfaceKind::Panel, rect(1032), vec![0; 0]);
        let tray = shell_surface(4, SurfaceKind::TrayPopup, rect(800), vec![0; 0]);
        let key = |surface: &SurfaceSnapshot, wm: &WindowManager| surface_stack_key(wm, surface);
        assert!(key(&menu, &wm) > key(&taskbar, &wm));
        assert!(key(&menu, &wm) > key(&window, &wm));
        assert!(key(&menu, &wm) < key(&tray, &wm));

        wm.window_mut((5, 1)).unwrap().fullscreen = true;
        let window = SurfaceSnapshot {
            fullscreen: true,
            ..window
        };
        assert!(key(&window, &wm) > key(&taskbar, &wm));
        assert!(key(&menu, &wm) > key(&window, &wm));
    }

    #[test]
    fn gpu_buffer_popups_and_subsurfaces_take_clicks_without_cpu_pixels() {
        // Chromium draws menus in popups and bubbles (the extensions menu)
        // in subsurfaces.
        for kind in [SurfaceKind::Popup, SurfaceKind::Subsurface] {
            let window = SurfaceSnapshot {
                client_id: 5,
                argb: false,
                ..shell_surface(
                    1,
                    SurfaceKind::Application,
                    Rect {
                        x: 0,
                        y: 0,
                        width: 400,
                        height: 400,
                    },
                    vec![0xff00_0000; 160_000],
                )
            };
            // A browser menu in a dma-buf: Crystal holds no pixels of it.
            let fd = OwnedFd::from(memfd().unwrap());
            let menu = SurfaceSnapshot {
                client_id: 5,
                pixels: Arc::from([]),
                dmabuf: Some(Arc::new(ClientBuffer::new(crystal_sys::gpu::Dmabuf {
                    width: 100,
                    height: 100,
                    format: crystal_sys::gpu::Format::Argb8888,
                    modifier: 0,
                    planes: vec![crystal_sys::gpu::DmabufPlane {
                        fd,
                        offset: 0,
                        stride: 400,
                    }],
                }))),
                ..shell_surface(
                    2,
                    kind,
                    Rect {
                        x: 50,
                        y: 50,
                        width: 100,
                        height: 100,
                    },
                    Vec::new(),
                )
            };
            let surfaces = vec![window, menu];
            let wm = WindowManager::new();
            assert_eq!(
                hit_window(&surfaces, &wm, 0, 80.0, 80.0).unwrap().1,
                2,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn shell_panels_are_modal_grab_the_keyboard_and_close_on_outside_clicks() {
        let start = shell_surface(
            3,
            SurfaceKind::TrayPopup,
            Rect {
                x: 100,
                y: 100,
                width: 200,
                height: 200,
            },
            vec![0xc000_0000; 40_000],
        );
        let server = test_server(vec![start]);
        let tap = |server: &InnerServer| {
            for pressed in [true, false] {
                server.forward_input(InputEvent::Key { key: 125, pressed });
            }
        };
        tap(&server);
        assert_eq!(
            server.input.lock().unwrap().active_panel,
            Some(protocol::PANEL_START)
        );
        assert_eq!(server.take_panel_request(), Some(protocol::PANEL_START));
        // The shell confirms Start and takes the keyboard for its search.
        set_keyboard_grab(&mut server.input.lock().unwrap(), Some((SHELL_CLIENT, 3)));
        server.forward_input(InputEvent::Key {
            key: 20,
            pressed: true,
        });
        assert!(
            server.input.lock().unwrap().queues[&SHELL_CLIENT]
                .iter()
                .any(|event| matches!(event, RoutedInput::Key { key: 20, .. }))
        );
        server.forward_input(InputEvent::PointerMotion { x: 150.0, y: 150.0 });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        });
        assert!(server.input.lock().unwrap().active_panel.is_some());
        assert!(
            server.input.lock().unwrap().queues[&SHELL_CLIENT]
                .iter()
                .any(|event| matches!(event, RoutedInput::PointerButton { pressed: true, .. }))
        );
        server.forward_input(InputEvent::PointerMotion { x: 500.0, y: 500.0 });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        });
        assert_eq!(server.input.lock().unwrap().active_panel, None);
        assert_eq!(server.input.lock().unwrap().keyboard_grab, None);
        assert_eq!(server.take_panel_request(), Some(protocol::PANEL_CLOSE));
        // Super used as a modifier is not a tap.
        server.forward_input(InputEvent::Key {
            key: 125,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 3,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 125,
            pressed: false,
        });
        assert_eq!(server.input.lock().unwrap().active_panel, None);
        tap(&server);
        assert_eq!(
            server.input.lock().unwrap().active_panel,
            Some(protocol::PANEL_START)
        );
        tap(&server);
        assert_eq!(server.input.lock().unwrap().active_panel, None);
    }

    #[test]
    fn linux_dmabuf_feedback_buffers_and_deferred_release() {
        let server = test_server(Vec::new());
        let argb = crystal_sys::gpu::Format::Argb8888.fourcc();
        let device = (226u64 << 8) | 128;
        server.enable_dmabuf(device, &[(argb, 0)], &[]).unwrap();
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = server.client_shared();
        let thread = std::thread::spawn(move || serve_client(server_stream, 31, false, shared));
        let mut client = Connection::from_stream(client_stream).unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        let extra = 1 + usize::from(crystal_sys::drm::SyncobjDevice::open_device(device).is_ok());
        for _ in 0..PUBLIC_GLOBALS + extra {
            let message = client.receive().unwrap();
            let mut reader = Reader::new(&message.body);
            let name = reader.uint().unwrap();
            globals.insert(reader.string().unwrap().to_owned(), name);
        }
        for (interface, id, version) in [("wl_compositor", 3, 4), ("zwp_linux_dmabuf_v1", 4, 4)] {
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(globals[interface])
                        .string(interface)
                        .uint(version)
                        .new_id(id),
                )
                .unwrap();
        }
        // Default feedback: the format table, the device, one tranche.
        client.register_fd_event(5, 1, 1);
        client.send(4, 2, Arguments::new().new_id(5)).unwrap();
        let events: Vec<Message> = (0..7).map(|_| client.receive().unwrap()).collect();
        let opcodes: Vec<u16> = events.iter().map(|event| event.opcode).collect();
        assert_eq!(opcodes, [1, 2, 4, 5, 6, 3, 0]);
        assert!(events.iter().all(|event| event.sender_id == 5));
        assert_eq!(Reader::new(&events[0].body).uint().unwrap(), 16);
        let mut table = File::from(events[0].fds[0].try_clone().unwrap());
        let mut entry = Vec::new();
        table.seek(SeekFrom::Start(0)).unwrap();
        table.read_to_end(&mut entry).unwrap();
        assert_eq!(&entry[..4], &argb.to_ne_bytes());
        assert_eq!(&entry[8..], &0u64.to_ne_bytes());
        assert_eq!(
            Reader::new(&events[1].body).array().unwrap(),
            &device.to_ne_bytes()
        );
        assert_eq!(Reader::new(&events[3].body).array().unwrap(), &[0, 0]);

        let plane = |client: &mut Connection, params: u32, modifier: u64| {
            let file = memfd().unwrap();
            file.set_len(4 * 4 * 4).unwrap();
            client
                .send_fd(
                    params,
                    1,
                    Arguments::new()
                        .uint(0)
                        .uint(0)
                        .uint(16)
                        .uint((modifier >> 32) as u32)
                        .uint(modifier as u32),
                    file.as_fd(),
                )
                .unwrap();
        };
        client.send(3, 0, Arguments::new().new_id(6)).unwrap();
        client.send(4, 1, Arguments::new().new_id(7)).unwrap();
        plane(&mut client, 7, 0);
        client
            .send(
                7,
                3,
                Arguments::new().new_id(8).int(4).int(4).uint(argb).uint(0),
            )
            .unwrap();
        client
            .send(6, 1, Arguments::new().object(8).int(0).int(0))
            .unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        // A second buffer through the asynchronous `create`.
        client.send(4, 1, Arguments::new().new_id(9)).unwrap();
        plane(&mut client, 9, 0);
        client
            .send(9, 2, Arguments::new().int(4).int(4).uint(argb).uint(0))
            .unwrap();
        let created = client.receive().unwrap();
        assert_eq!((created.sender_id, created.opcode), (9, 0));
        let second = Reader::new(&created.body).uint().unwrap();
        // An unsupported modifier fails without killing the client.
        client.send(4, 1, Arguments::new().new_id(10)).unwrap();
        plane(&mut client, 10, 0x0100_0000_0000_0002);
        client
            .send(10, 2, Arguments::new().int(4).int(4).uint(argb).uint(0))
            .unwrap();
        let failed = client.receive().unwrap();
        assert_eq!((failed.sender_id, failed.opcode), (10, 1));
        {
            let surfaces = server.surfaces.lock().unwrap();
            let surface = &surfaces[0];
            assert!(surface.pixels.is_empty());
            assert_eq!(surface.buffer_size, (4, 4));
            assert!(surface.dmabuf.is_some());
        }
        assert_eq!(server.buffer_generation(), 0);
        client
            .send(6, 1, Arguments::new().object(second).int(0).int(0))
            .unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        // Round trip: the commit was handled once the callback arrives,
        // and the first buffer was not released yet.
        client.send(1, 0, Arguments::new().new_id(11)).unwrap();
        let done = client.receive().unwrap();
        assert_eq!(done.sender_id, 11);
        assert_eq!(client.receive().unwrap().sender_id, 1);
        let generation = server.buffer_generation();
        assert_eq!(generation, 1);
        // The compositor finished every frame that read the first buffer.
        server.release_buffers(generation);
        let release = client.receive().unwrap();
        assert_eq!((release.sender_id, release.opcode), (8, 0));
        drop(client);
        let _ = thread.join();
    }

    #[test]
    fn window_geometry_crops_client_drawn_shadows() {
        let server = test_server(Vec::new());
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = server.client_shared();
        let thread = std::thread::spawn(move || serve_client(server_stream, 32, false, shared));
        let mut client = Connection::from_stream(client_stream).unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS {
            let message = client.receive().unwrap();
            let mut reader = Reader::new(&message.body);
            let name = reader.uint().unwrap();
            globals.insert(reader.string().unwrap().to_owned(), name);
        }
        for (interface, id, version) in [
            ("wl_compositor", 3, 4),
            ("wl_shm", 4, 1),
            ("xdg_wm_base", 5, 6),
        ] {
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(globals[interface])
                        .string(interface)
                        .uint(version)
                        .new_id(id),
                )
                .unwrap();
        }
        client.send(3, 0, Arguments::new().new_id(6)).unwrap();
        client
            .send(5, 2, Arguments::new().new_id(7).object(6))
            .unwrap();
        client.send(7, 1, Arguments::new().new_id(8)).unwrap();
        // A 4×4 buffer whose window is the middle 2×2 (a 1px shadow).
        client
            .send(7, 3, Arguments::new().int(1).int(1).int(2).int(2))
            .unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        let mut serial = None;
        while serial.is_none() {
            let message = client.receive().unwrap();
            if message.sender_id == 7 {
                serial = Some(Reader::new(&message.body).uint().unwrap());
            }
        }
        client
            .send(7, 4, Arguments::new().uint(serial.unwrap()))
            .unwrap();
        let mut file = memfd().unwrap();
        let pixels: Vec<u8> = (0..16u32)
            .flat_map(|i| (0xff00_0000 | i).to_ne_bytes())
            .collect();
        file.write_all(&pixels).unwrap();
        client
            .send_fd(4, 0, Arguments::new().new_id(9).int(64), file.as_fd())
            .unwrap();
        client
            .send(
                9,
                0,
                Arguments::new()
                    .new_id(10)
                    .int(0)
                    .int(4)
                    .int(4)
                    .int(16)
                    .uint(0),
            )
            .unwrap();
        client
            .send(6, 1, Arguments::new().object(10).int(0).int(0))
            .unwrap();
        client
            .send(6, 9, Arguments::new().int(0).int(0).int(4).int(4))
            .unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        // The buffer release arrives once the commit was handled.
        while client.receive().unwrap().sender_id != 10 {}
        {
            let surfaces = server.surfaces.lock().unwrap();
            assert_eq!(surfaces[0].buffer_size, (2, 2));
            assert_eq!(
                &*surfaces[0].pixels,
                &[0xff00_0005, 0xff00_0006, 0xff00_0009, 0xff00_000a]
            );
        }
        drop(client);
        let _ = thread.join();
    }

    #[test]
    fn fullscreen_windows_are_told_what_the_display_scans_out() {
        let server = test_server(Vec::new());
        let argb = crystal_sys::gpu::Format::Argb8888.fourcc();
        let xrgb = crystal_sys::gpu::Format::Xrgb8888.fourcc();
        let device = (226u64 << 8) | 128;
        server
            .enable_dmabuf(device, &[(argb, 0), (xrgb, 5), (xrgb, 0)], &[(xrgb, 0)])
            .unwrap();
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = server.client_shared();
        let thread = std::thread::spawn(move || serve_client(server_stream, 31, false, shared));
        let extra = 1 + usize::from(crystal_sys::drm::SyncobjDevice::open_device(device).is_ok());
        let mut client = Connection::from_stream(client_stream).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS + extra {
            let message = client.receive().unwrap();
            let mut reader = Reader::new(&message.body);
            let name = reader.uint().unwrap();
            globals.insert(reader.string().unwrap().to_owned(), name);
        }
        for (interface, id, version) in [("wl_compositor", 3, 4), ("zwp_linux_dmabuf_v1", 4, 4)] {
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(globals[interface])
                        .string(interface)
                        .uint(version)
                        .new_id(id),
                )
                .unwrap();
        }
        client.register_fd_event(5, 1, 1);
        client.send(3, 0, Arguments::new().new_id(6)).unwrap();
        client
            .send(4, 3, Arguments::new().new_id(5).object(6))
            .unwrap();
        // The tranches sent: (indices, flags).
        let feedback = |client: &mut Connection| {
            let mut tranches = Vec::new();
            let mut indices = Vec::new();
            loop {
                let event = client.receive().unwrap();
                assert_eq!(event.sender_id, 5);
                match event.opcode {
                    5 => {
                        indices = Reader::new(&event.body).array().unwrap().to_vec();
                    }
                    6 => {
                        let flags = Reader::new(&event.body).uint().unwrap();
                        tranches.push((std::mem::take(&mut indices), flags));
                    }
                    0 => break tranches,
                    _ => {}
                }
            }
        };
        let everything = (vec![0, 0, 1, 0, 2, 0], 0);
        assert_eq!(feedback(&mut client), std::slice::from_ref(&everything));
        let rect = Rect {
            x: 0,
            y: 0,
            width: 4,
            height: 4,
        };
        let mut window = shell_surface(6, SurfaceKind::Application, rect, Vec::new());
        window.client_id = 31;
        window.fullscreen = true;
        server.surfaces.lock().unwrap().push(window);
        client.send(1, 0, Arguments::new().new_id(7)).unwrap();
        let mut tranches = Vec::new();
        // The callback may come first.
        loop {
            let event = client.receive().unwrap();
            match (event.sender_id, event.opcode) {
                (5, 5) => tranches.push(Reader::new(&event.body).array().unwrap().to_vec()),
                (5, 6) => assert_eq!(
                    Reader::new(&event.body).uint().unwrap(),
                    u32::from(tranches.len() == 1)
                ),
                (5, 0) => break,
                _ => {}
            }
        }
        assert_eq!(tranches, [vec![2, 0], everything.0]);
        drop(client);
        let _ = thread.join().unwrap();
    }

    #[test]
    fn presentation_hints_are_double_buffered_and_unique() {
        let server = test_server(Vec::new());
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = server.client_shared();
        let thread = std::thread::spawn(move || serve_client(server_stream, 34, false, shared));
        let mut client = Connection::from_stream(client_stream).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS {
            let message = client.receive().unwrap();
            let mut reader = Reader::new(&message.body);
            let name = reader.uint().unwrap();
            globals.insert(reader.string().unwrap().to_owned(), name);
        }
        for (interface, id, version) in [
            ("wl_compositor", 3, 4),
            ("wp_content_type_manager_v1", 4, 1),
            ("wp_tearing_control_manager_v1", 5, 1),
        ] {
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(globals[interface])
                        .string(interface)
                        .uint(version)
                        .new_id(id),
                )
                .unwrap();
        }
        let mut next_callback = 100;
        let mut roundtrip = |client: &mut Connection| {
            next_callback += 1;
            client
                .send(1, 0, Arguments::new().new_id(next_callback))
                .unwrap();
            while client.receive().unwrap().sender_id != next_callback {}
        };
        client.send(3, 0, Arguments::new().new_id(6)).unwrap();
        let rect = Rect {
            x: 0,
            y: 0,
            width: 4,
            height: 4,
        };
        let mut window = shell_surface(6, SurfaceKind::Application, rect, Vec::new());
        window.client_id = 34;
        server.surfaces.lock().unwrap().push(window);
        let hints = || {
            let hints = server.surfaces.lock().unwrap()[0].hints;
            (hints.content, hints.tearing)
        };
        use crate::desktop::ContentType;
        client
            .send(4, 1, Arguments::new().new_id(7).object(6))
            .unwrap();
        client
            .send(5, 1, Arguments::new().new_id(8).object(6))
            .unwrap();
        client.send(7, 1, Arguments::new().uint(3)).unwrap();
        client.send(8, 0, Arguments::new().uint(1)).unwrap();
        roundtrip(&mut client);
        assert_eq!(hints(), (ContentType::None, false));
        client.send(6, 6, Arguments::new()).unwrap();
        roundtrip(&mut client);
        assert_eq!(hints(), (ContentType::Game, true));
        // Destroying an object resets its hint on commit, and frees the
        // surface for a new one.
        client.send(8, 1, Arguments::new()).unwrap();
        client.send(7, 0, Arguments::new()).unwrap();
        roundtrip(&mut client);
        assert_eq!(hints(), (ContentType::Game, true));
        client.send(6, 6, Arguments::new()).unwrap();
        roundtrip(&mut client);
        assert_eq!(hints(), (ContentType::None, false));
        client
            .send(5, 1, Arguments::new().new_id(9).object(6))
            .unwrap();
        roundtrip(&mut client);
        client
            .send(5, 1, Arguments::new().new_id(10).object(6))
            .unwrap();
        assert!(thread.join().unwrap().is_err());
    }

    #[test]
    fn alpha_modifier_tag_and_bell_follow_their_protocols() {
        let server = test_server(Vec::new());
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = server.client_shared();
        let thread = std::thread::spawn(move || serve_client(server_stream, 34, false, shared));
        let mut client = Connection::from_stream(client_stream).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS {
            let message = client.receive().unwrap();
            let mut reader = Reader::new(&message.body);
            let name = reader.uint().unwrap();
            globals.insert(reader.string().unwrap().to_owned(), name);
        }
        for (interface, id, version) in [
            ("wl_compositor", 3, 4),
            ("wl_shm", 4, 1),
            ("xdg_wm_base", 5, 6),
            ("wp_alpha_modifier_v1", 11, 1),
            ("xdg_toplevel_tag_manager_v1", 12, 1),
            ("xdg_system_bell_v1", 13, 1),
        ] {
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(globals[interface])
                        .string(interface)
                        .uint(version)
                        .new_id(id),
                )
                .unwrap();
        }
        let mut next_callback = 100;
        let mut roundtrip = |client: &mut Connection| {
            next_callback += 1;
            client
                .send(1, 0, Arguments::new().new_id(next_callback))
                .unwrap();
            while client.receive().unwrap().sender_id != next_callback {}
        };
        client.send(3, 0, Arguments::new().new_id(6)).unwrap();
        client
            .send(5, 2, Arguments::new().new_id(7).object(6))
            .unwrap();
        client.send(7, 1, Arguments::new().new_id(8)).unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        let mut serial = None;
        while serial.is_none() {
            let message = client.receive().unwrap();
            if message.sender_id == 7 {
                serial = Some(Reader::new(&message.body).uint().unwrap());
            }
        }
        client
            .send(7, 4, Arguments::new().uint(serial.unwrap()))
            .unwrap();
        let mut file = memfd().unwrap();
        file.write_all(&[0xff; 16]).unwrap();
        client
            .send_fd(4, 0, Arguments::new().new_id(9).int(16), file.as_fd())
            .unwrap();
        client
            .send(
                9,
                0,
                Arguments::new()
                    .new_id(10)
                    .int(0)
                    .int(2)
                    .int(2)
                    .int(8)
                    .uint(1),
            )
            .unwrap();
        client
            .send(6, 1, Arguments::new().object(10).int(0).int(0))
            .unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        roundtrip(&mut client);
        let alpha = || server.surfaces.lock().unwrap()[0].alpha_multiplier;
        assert_eq!(alpha(), u32::MAX);

        // The multiplier is double-buffered: it shows from the next commit.
        client
            .send(11, 1, Arguments::new().new_id(14).object(6))
            .unwrap();
        client
            .send(14, 1, Arguments::new().uint(u32::MAX / 2))
            .unwrap();
        roundtrip(&mut client);
        assert_eq!(alpha(), u32::MAX);
        client.send(6, 6, Arguments::new()).unwrap();
        roundtrip(&mut client);
        assert_eq!(alpha(), u32::MAX / 2);
        // Destroying the object makes the surface opaque again on commit,
        // and frees the surface for a new one.
        client.send(14, 0, Arguments::new()).unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        client
            .send(11, 1, Arguments::new().new_id(15).object(6))
            .unwrap();
        roundtrip(&mut client);
        assert_eq!(alpha(), u32::MAX);

        // Tags and descriptions are accepted for an xdg_toplevel.
        client
            .send(12, 1, Arguments::new().object(8).string("main"))
            .unwrap();
        client
            .send(12, 2, Arguments::new().object(8).string("Main window"))
            .unwrap();

        // Rings reach the shell as one pending bell, the latest winning.
        client.send(13, 1, Arguments::new().object(0)).unwrap();
        client.send(13, 1, Arguments::new().object(6)).unwrap();
        roundtrip(&mut client);
        assert_eq!(server.input.lock().unwrap().system_bell, Some((34, 6)));
        // Only with the visual bell on do they also flash the screen, once.
        assert!(!server.take_bell_flash());
        server.set_visual_bell(true);
        client.send(13, 1, Arguments::new().object(6)).unwrap();
        roundtrip(&mut client);
        assert!(server.take_bell_flash());
        assert!(!server.take_bell_flash());

        // A second modifier for the same surface is a protocol error.
        client
            .send(11, 1, Arguments::new().new_id(16).object(6))
            .unwrap();
        assert!(thread.join().unwrap().is_err());
    }

    #[test]
    fn destroyed_roles_unmap_and_cursor_surfaces_stay_hidden() {
        let server = test_server(Vec::new());
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = server.client_shared();
        let thread = std::thread::spawn(move || serve_client(server_stream, 33, false, shared));
        let mut client = Connection::from_stream(client_stream).unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS {
            let message = client.receive().unwrap();
            let mut reader = Reader::new(&message.body);
            let name = reader.uint().unwrap();
            globals.insert(reader.string().unwrap().to_owned(), name);
        }
        for (interface, id, version) in [
            ("wl_compositor", 3, 4),
            ("wl_shm", 4, 1),
            ("xdg_wm_base", 5, 6),
            ("wl_seat", 20, 7),
        ] {
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(globals[interface])
                        .string(interface)
                        .uint(version)
                        .new_id(id),
                )
                .unwrap();
        }
        // Everything the server sent so far, up to a sync callback.
        let mut next_callback = 100;
        let mut round_trip = |client: &mut Connection| -> Vec<Message> {
            next_callback += 1;
            client
                .send(1, 0, Arguments::new().new_id(next_callback))
                .unwrap();
            let mut seen = Vec::new();
            loop {
                let message = client.receive().unwrap();
                if message.sender_id == next_callback {
                    return seen;
                }
                seen.push(message);
            }
        };
        let mut file = memfd().unwrap();
        file.write_all(&[0xffu8; 64]).unwrap();
        client
            .send_fd(4, 0, Arguments::new().new_id(9).int(64), file.as_fd())
            .unwrap();
        let buffer = |client: &mut Connection, id: u32| {
            client
                .send(
                    9,
                    0,
                    Arguments::new()
                        .new_id(id)
                        .int(0)
                        .int(4)
                        .int(4)
                        .int(16)
                        .uint(0),
                )
                .unwrap();
        };
        client.send(3, 0, Arguments::new().new_id(6)).unwrap();
        client
            .send(5, 2, Arguments::new().new_id(7).object(6))
            .unwrap();
        client.send(7, 1, Arguments::new().new_id(8)).unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        let serial = round_trip(&mut client)
            .iter()
            .find(|message| message.sender_id == 7)
            .map(|message| Reader::new(&message.body).uint().unwrap())
            .unwrap();
        client.send(7, 4, Arguments::new().uint(serial)).unwrap();
        buffer(&mut client, 10);
        client
            .send(6, 1, Arguments::new().object(10).int(0).int(0))
            .unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        round_trip(&mut client);
        assert_eq!(server.surfaces.lock().unwrap().len(), 1);
        // Destroying the role objects unmaps the window, and the wl_surface
        // may be committed afterwards.
        client.send(8, 0, Arguments::new()).unwrap();
        client.send(7, 0, Arguments::new()).unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        round_trip(&mut client);
        assert!(server.surfaces.lock().unwrap().is_empty());
        // A pointer image is handed back, never shown.
        client.send(20, 0, Arguments::new().new_id(21)).unwrap();
        client.send(3, 0, Arguments::new().new_id(22)).unwrap();
        client
            .send(21, 0, Arguments::new().uint(0).object(22).int(0).int(0))
            .unwrap();
        buffer(&mut client, 23);
        client
            .send(22, 1, Arguments::new().object(23).int(0).int(0))
            .unwrap();
        client.send(22, 6, Arguments::new()).unwrap();
        let events = round_trip(&mut client);
        assert!(
            events
                .iter()
                .any(|event| event.sender_id == 23 && event.opcode == 0)
        );
        assert!(server.surfaces.lock().unwrap().is_empty());
        drop(client);
        let _ = thread.join();
    }

    #[test]
    fn decoration_mode_follows_the_client() {
        let server = test_server(Vec::new());
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = server.client_shared();
        let thread = std::thread::spawn(move || serve_client(server_stream, 34, false, shared));
        let mut client = Connection::from_stream(client_stream).unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS {
            let message = client.receive().unwrap();
            let mut reader = Reader::new(&message.body);
            let name = reader.uint().unwrap();
            globals.insert(reader.string().unwrap().to_owned(), name);
        }
        for (interface, id, version) in [
            ("wl_compositor", 3, 4),
            ("wl_shm", 4, 1),
            ("xdg_wm_base", 5, 6),
            ("zxdg_decoration_manager_v1", 6, 1),
        ] {
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(globals[interface])
                        .string(interface)
                        .uint(version)
                        .new_id(id),
                )
                .unwrap();
        }
        let mut file = memfd().unwrap();
        file.write_all(&[0xffu8; 64]).unwrap();
        client
            .send_fd(4, 0, Arguments::new().new_id(7).int(64), file.as_fd())
            .unwrap();
        // Three windows: client-side, server-side, and no decoration object.
        let mut decoration_replies = Vec::new();
        for (index, mode) in [Some(1u32), Some(2), None].into_iter().enumerate() {
            let base = 100 + index as u32 * 10;
            let (surface, xdg, toplevel, decoration, buffer) =
                (base, base + 1, base + 2, base + 3, base + 4);
            client.send(3, 0, Arguments::new().new_id(surface)).unwrap();
            client
                .send(5, 2, Arguments::new().new_id(xdg).object(surface))
                .unwrap();
            client
                .send(xdg, 1, Arguments::new().new_id(toplevel))
                .unwrap();
            if let Some(mode) = mode {
                client
                    .send(6, 1, Arguments::new().new_id(decoration).object(toplevel))
                    .unwrap();
                client
                    .send(decoration, 1, Arguments::new().uint(mode))
                    .unwrap();
            }
            client.send(surface, 6, Arguments::new()).unwrap();
            client
                .send(
                    7,
                    0,
                    Arguments::new()
                        .new_id(buffer)
                        .int(0)
                        .int(4)
                        .int(4)
                        .int(16)
                        .uint(0),
                )
                .unwrap();
            client
                .send(surface, 1, Arguments::new().object(buffer).int(0).int(0))
                .unwrap();
            client.send(surface, 6, Arguments::new()).unwrap();
            client
                .send(1, 0, Arguments::new().new_id(90 + index as u32))
                .unwrap();
            loop {
                let message = client.receive().unwrap();
                if message.sender_id == 90 + index as u32 {
                    break;
                }
                if message.sender_id == decoration && mode.is_some() {
                    decoration_replies.push(Reader::new(&message.body).uint().unwrap());
                }
            }
        }
        // Crystal states its preference, then confirms what each client chose.
        assert_eq!(decoration_replies, [2, 1, 2, 2]);
        let surfaces = server.surfaces.lock().unwrap();
        let decorated = |id: u32| {
            surfaces
                .iter()
                .find(|s| s.surface_id == id)
                .map(|s| s.client_decorated)
        };
        assert_eq!(decorated(100), Some(true));
        assert_eq!(decorated(110), Some(false));
        assert_eq!(decorated(120), Some(true));
        drop(surfaces);
        drop(client);
        let _ = thread.join();
    }

    #[test]
    fn ordinary_clients_never_see_or_bind_the_capture_global() {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let thread = std::thread::spawn(move || {
            serve_client(
                server_stream,
                9,
                false,
                ClientShared {
                    bell: Arc::default(),
                    surfaces: Arc::default(),
                    presentation: Arc::new(AtomicU64::new(0)),
                    presented_at: Arc::new(AtomicU64::new(0)),
                    keymap: Arc::new(Mutex::new(None)),
                    output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                    physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                    output_scale_120: Arc::new(AtomicU32::new(120)),
                    input: Arc::new(Mutex::new(InputHub::default())),
                    clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
                    theme: Arc::default(),
                    gpu: GpuShared::default(),
                    a11y: Arc::default(),
                },
            )
        });
        let mut client = Connection::from_stream(client_stream).unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        client.send(1, 0, Arguments::new().new_id(3)).unwrap();
        loop {
            let message = client.receive().unwrap();
            if message.sender_id == 3 {
                break;
            }
            let mut reader = Reader::new(&message.body);
            let _name = reader.uint().unwrap();
            assert_ne!(reader.string().unwrap(), "crystal_capture_v1");
        }
        // Binding it anyway is a protocol error: the connection ends.
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(GLOBAL_CRYSTAL_CAPTURE)
                    .string("crystal_capture_v1")
                    .uint(capture_wire::VERSION)
                    .new_id(4),
            )
            .unwrap();
        assert!(thread.join().unwrap().is_err());
    }

    #[test]
    fn protocol_xml_matches_server_opcode_tables() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../protocols");
        for (file, expected_name, expected_version, expected_reqs, expected_evts) in [
            (
                "crystal_shell_v1.xml",
                "crystal_shell_v1",
                protocol::CRYSTAL_SHELL_VERSION,
                protocol::SHELL_REQUESTS,
                protocol::SHELL_EVENTS,
            ),
            (
                "crystal_theme_v1.xml",
                "crystal_theme_v1",
                protocol::CRYSTAL_THEME_VERSION,
                protocol::THEME_REQUESTS,
                protocol::THEME_EVENTS,
            ),
            (
                "crystal_glass_v1.xml",
                "crystal_glass_v1",
                protocol::CRYSTAL_GLASS_VERSION,
                protocol::GLASS_REQUESTS,
                protocol::GLASS_EVENTS,
            ),
            (
                "crystal_a11y_v1.xml",
                "crystal_a11y_provider_v1",
                a11y::wire::PROVIDER_VERSION,
                a11y::wire::PROVIDER_REQUESTS,
                a11y::wire::PROVIDER_EVENTS,
            ),
            (
                "crystal_a11y_v1.xml",
                "crystal_a11y_consumer_v1",
                a11y::wire::CONSUMER_VERSION,
                a11y::wire::CONSUMER_REQUESTS,
                a11y::wire::CONSUMER_EVENTS,
            ),
            (
                "crystal_capture_v1.xml",
                "crystal_capture_v1",
                capture_wire::VERSION,
                capture_wire::REQUESTS,
                capture_wire::EVENTS,
            ),
        ] {
            let xml = std::fs::read_to_string(root.join(file)).unwrap();
            let interfaces = crystal_protocol_gen::parse(&xml).unwrap();
            let iface = interfaces
                .iter()
                .find(|iface| iface.name == expected_name)
                .unwrap_or_else(|| panic!("{file} lacks {expected_name}"));
            assert_eq!(iface.version, expected_version);
            let reqs = iface
                .requests
                .iter()
                .enumerate()
                .map(|(i, m)| (i as u16, m.name.as_str()))
                .collect::<Vec<_>>();
            let evts = iface
                .events
                .iter()
                .enumerate()
                .map(|(i, m)| (i as u16, m.name.as_str()))
                .collect::<Vec<_>>();
            assert_eq!(reqs, expected_reqs, "{file} requests");
            assert_eq!(evts, expected_evts, "{file} events");
        }
    }

    #[test]
    fn crystal_theme_sends_on_bind_and_on_change_only() {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let bell = Arc::new(Bell::default());
        let theme = Arc::new(Mutex::new(ThemeHub::default()));
        let server_bell = Arc::clone(&bell);
        let server_theme = Arc::clone(&theme);
        let thread = std::thread::spawn(move || {
            serve_client(
                server_stream,
                19,
                false,
                ClientShared {
                    bell: server_bell,
                    surfaces: Arc::default(),
                    presentation: Arc::new(AtomicU64::new(0)),
                    presented_at: Arc::new(AtomicU64::new(0)),
                    keymap: Arc::new(Mutex::new(None)),
                    output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                    physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                    output_scale_120: Arc::new(AtomicU32::new(120)),
                    input: Arc::new(Mutex::new(InputHub::default())),
                    clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
                    theme: server_theme,
                    gpu: GpuShared::default(),
                    a11y: Arc::default(),
                },
            )
        });
        let mut client = Connection::from_stream(client_stream).unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS {
            let msg = client.receive().unwrap();
            let mut r = Reader::new(&msg.body);
            let id = r.uint().unwrap();
            let iface = r.string().unwrap().to_owned();
            globals.insert(iface, id);
        }
        let comp_id = globals["wl_compositor"];
        let theme_id = globals["crystal_theme_v1"];
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(comp_id)
                    .string("wl_compositor")
                    .uint(4)
                    .new_id(3),
            )
            .unwrap();
        client.send(3, 0, Arguments::new().new_id(4)).unwrap();
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(theme_id)
                    .string("crystal_theme_v1")
                    .uint(protocol::CRYSTAL_THEME_VERSION)
                    .new_id(5),
            )
            .unwrap();
        client.send(1, 0, Arguments::new().new_id(6)).unwrap();

        let initial = client.receive().unwrap();
        assert_eq!(
            (initial.sender_id, initial.opcode),
            (5, protocol::THEME_EVT_LAYOUT)
        );
        assert_eq!(
            Reader::new(&initial.body).uint().unwrap(),
            protocol::LAYOUT_DESKTOP
        );
        let initial_tokens = client.receive().unwrap();
        assert_eq!(
            (initial_tokens.sender_id, initial_tokens.opcode),
            (5, protocol::THEME_EVT_TOKENS)
        );
        let mut r = Reader::new(&initial_tokens.body);
        assert_eq!(r.uint().unwrap(), 0); // Bright
        assert_eq!(client.receive().unwrap().sender_id, 6);
        assert_eq!(client.receive().unwrap().sender_id, 1);

        // No change -> sync returns immediately without any tokens event.
        bell.ring_clients();
        client.send(1, 0, Arguments::new().new_id(7)).unwrap();
        assert_eq!(client.receive().unwrap().sender_id, 7);
        assert_eq!(client.receive().unwrap().sender_id, 1);

        // Change global theme to Dim with custom accent and compact layout -> layout + tokens events.
        let dim = ThemeWire::from_tokens(&Tokens::derive(0.12, None, Some(0x7b_5cff), false));
        {
            let mut guard = theme.lock().unwrap();
            guard.global = dim;
            guard.compact = true;
            guard.surfaces.insert((19, 4), dim);
            guard.surfaces.insert((999, 4), dim);
        }
        bell.ring_clients();
        client.send(1, 0, Arguments::new().new_id(8)).unwrap();
        let ev_layout = client.receive().unwrap();
        assert_eq!(
            (ev_layout.sender_id, ev_layout.opcode),
            (5, protocol::THEME_EVT_LAYOUT)
        );
        assert_eq!(
            Reader::new(&ev_layout.body).uint().unwrap(),
            protocol::LAYOUT_COMPACT
        );
        let ev1 = client.receive().unwrap();
        assert_eq!((ev1.sender_id, ev1.opcode), (5, protocol::THEME_EVT_TOKENS));
        let mut r1 = Reader::new(&ev1.body);
        assert_eq!(r1.uint().unwrap(), dim.side);
        assert_eq!(r1.uint().unwrap(), dim.k);
        assert_eq!(r1.uint().unwrap(), dim.luma);
        assert_eq!(r1.uint().unwrap(), dim.accent);
        assert_eq!(r1.uint().unwrap(), dim.flags);

        let ev2 = client.receive().unwrap();
        assert_eq!(
            (ev2.sender_id, ev2.opcode),
            (5, protocol::THEME_EVT_SURFACE_TOKENS)
        );
        let mut r2 = Reader::new(&ev2.body);
        assert_eq!(r2.uint().unwrap(), 4);
        assert_eq!(r2.uint().unwrap(), dim.side);
        assert_eq!(client.receive().unwrap().sender_id, 8);
        assert_eq!(client.receive().unwrap().sender_id, 1);

        drop(client);
        let _ = thread.join();
    }

    #[test]
    fn crystal_glass_sets_and_validates_regions() {
        use crystal_renderer::{GlassKind, GlassRegion};

        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let surfaces = Arc::new(Mutex::new(Vec::new()));
        let server_surfaces = Arc::clone(&surfaces);
        let thread = std::thread::spawn(move || {
            serve_client(
                server_stream,
                21,
                false,
                ClientShared {
                    bell: Arc::default(),
                    surfaces: server_surfaces,
                    presentation: Arc::new(AtomicU64::new(0)),
                    presented_at: Arc::new(AtomicU64::new(0)),
                    keymap: Arc::new(Mutex::new(None)),
                    output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                    physical_output_size: Arc::new(AtomicU64::new((800u64 << 32) | 600)),
                    output_scale_120: Arc::new(AtomicU32::new(120)),
                    input: Arc::new(Mutex::new(InputHub::default())),
                    clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
                    theme: Arc::default(),
                    gpu: GpuShared::default(),
                    a11y: Arc::default(),
                },
            )
        });
        let mut client = Connection::from_stream(client_stream).unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS {
            let msg = client.receive().unwrap();
            let mut r = Reader::new(&msg.body);
            let id = r.uint().unwrap();
            let iface = r.string().unwrap().to_owned();
            globals.insert(iface, id);
        }
        for (iface, id, ver) in [
            ("wl_compositor", 3, 4),
            ("wl_shm", 4, 1),
            ("crystal_glass_v1", 5, 1),
        ] {
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(globals[iface])
                        .string(iface)
                        .uint(ver)
                        .new_id(id),
                )
                .unwrap();
        }
        client.send(3, 0, Arguments::new().new_id(6)).unwrap();
        let regions = vec![GlassRegion {
            rect: Rect {
                x: 0,
                y: 0,
                width: 220,
                height: 400,
            },
            radius: 12,
            kind: GlassKind::Sidebar,
        }];
        let encoded = GlassRegion::encode_slice(&regions);
        client
            .send(
                5,
                protocol::GLASS_REQ_SET_REGIONS,
                Arguments::new().object(6).array(&encoded),
            )
            .unwrap();
        let mut file = memfd().unwrap();
        file.write_all(&[0xffu8; 16]).unwrap();
        client
            .send_fd(4, 0, Arguments::new().new_id(7).int(16), file.as_fd())
            .unwrap();
        client
            .send(
                7,
                0,
                Arguments::new()
                    .new_id(8)
                    .int(0)
                    .int(2)
                    .int(2)
                    .int(8)
                    .uint(0),
            )
            .unwrap();
        client
            .send(6, 1, Arguments::new().object(8).int(0).int(0))
            .unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        client.send(1, 0, Arguments::new().new_id(9)).unwrap();
        // wl_shm's two format events, then the buffer release.
        for _ in 0..3 {
            let _ = client.receive().unwrap();
        }
        assert_eq!(client.receive().unwrap().sender_id, 9);
        assert_eq!(client.receive().unwrap().sender_id, 1);
        assert_eq!(&*surfaces.lock().unwrap()[0].glass_regions, &regions[..]);

        // Updating glass regions without attaching a new buffer commits immediately.
        let onyx = vec![GlassRegion {
            rect: Rect {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
            },
            radius: 12,
            kind: GlassKind::Onyx,
        }];
        let encoded_onyx = GlassRegion::encode_slice(&onyx);
        client
            .send(
                5,
                protocol::GLASS_REQ_SET_REGIONS,
                Arguments::new().object(6).array(&encoded_onyx),
            )
            .unwrap();
        client.send(6, 6, Arguments::new()).unwrap();
        client.send(1, 0, Arguments::new().new_id(10)).unwrap();
        assert_eq!(client.receive().unwrap().sender_id, 10);
        assert_eq!(client.receive().unwrap().sender_id, 1);
        assert_eq!(&*surfaces.lock().unwrap()[0].glass_regions, &onyx[..]);

        // Malformed region array triggers a protocol error and tears down cleanly.
        client
            .send(
                5,
                protocol::GLASS_REQ_SET_REGIONS,
                Arguments::new().object(6).array(&[1, 2, 3]),
            )
            .unwrap();
        let res = thread.join().unwrap();
        assert!(res.is_err());
    }

    #[test]
    fn alt_tab_and_the_overview_switch_windows() {
        let window = |client: u64, title: &str, app_id: &str, x: i32| SurfaceSnapshot {
            client_id: client,
            surface_id: 1,
            width: 380,
            height: 240,
            buffer_size: (380, 240),
            pixels: vec![0xff00_0000; 380 * 240].into(),
            title: title.into(),
            app_id: app_id.into(),
            maximized: false,
            fullscreen: false,
            tiled: false,
            floating: true,
            focused: false,
            decoration_hover: None,
            flat: false,
            scaled: false,
            x,
            y: 41,
            workspace: 0,
            minimized: false,
            kind: SurfaceKind::Application,
            argb: false,
            glass_regions: Vec::new().into(),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            pixel_bounds: None,
            client_decorated: false,
            icon: None,
            input_region: None,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
            anchor: None,
        };
        let server = test_server(vec![
            window(1, "Alpha", "crystal.onyx", 11),
            window(2, "Beta", "crystal.lattice", 406),
        ]);
        server.set_animations_enabled(false);
        let key = |key: u32, pressed: bool| server.forward_input(InputEvent::Key { key, pressed });
        assert!(server.window_action(1, 1, WindowAction::Activate));
        assert!(server.window_action(2, 1, WindowAction::Activate));
        assert_eq!(server.debug_state().focused_window, "Beta");

        // A quick Alt+Tab flips to the previous window without showing
        // the switcher.
        key(56, true);
        key(15, true);
        assert_eq!(server.debug_state().focused_window, "none");
        assert!(server.switcher_scene().is_none());
        assert!(server.wake_timeout(Instant::now()).is_some());
        key(15, false);
        key(56, false);
        assert_eq!(server.debug_state().focused_window, "Alpha");
        assert!(server.switcher_scene().is_none());

        // Held, the row shows both windows; Esc keeps the window in front.
        key(56, true);
        key(15, true);
        std::thread::sleep(views::ALT_TAB_DELAY);
        assert!(server.tick_animations(Instant::now()));
        let scene = server.switcher_scene().unwrap();
        assert_eq!(scene.cards.len(), 2);
        assert_eq!(scene.texts[0].text, "Beta");
        key(1, true);
        key(56, false);
        assert_eq!(server.debug_state().focused_window, "Alpha");

        // Super+Tab opens the overview with the workspace's windows.
        key(125, true);
        key(15, true);
        key(15, false);
        key(125, false);
        assert!(server.overview_open());
        assert_eq!(server.switcher_scene().unwrap().cards.len(), 2);
        // Esc with an empty search closes it and gives Alpha the keyboard.
        key(1, true);
        assert!(!server.overview_open());
        assert_eq!(server.debug_state().focused_window, "Alpha");
        server.open_overview();
        assert!(server.overview_open());
        // A tap on Super closes it too.
        key(125, true);
        key(125, false);
        assert!(!server.overview_open());
    }

    #[test]
    fn tiling_and_floating_shortcuts_swap_snap_workspaces_and_menus() {
        let win1 = SurfaceSnapshot {
            client_id: 1,
            surface_id: 10,
            width: 380,
            height: 240,
            buffer_size: (380, 240),
            pixels: vec![0; 380 * 240].into(),
            title: "Alpha".into(),
            app_id: "crystal.onyx".into(),
            maximized: false,
            fullscreen: false,
            tiled: true,
            floating: false,
            focused: false,
            decoration_hover: None,
            flat: false,
            scaled: false,
            x: 11,
            y: 41,
            workspace: 0,
            minimized: false,
            kind: SurfaceKind::Application,
            argb: false,
            glass_regions: Vec::new().into(),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            pixel_bounds: None,
            client_decorated: false,
            icon: None,
            input_region: None,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
            anchor: None,
        };
        let win2 = SurfaceSnapshot {
            client_id: 2,
            surface_id: 20,
            width: 380,
            height: 240,
            buffer_size: (380, 240),
            pixels: vec![0; 380 * 240].into(),
            title: "Beta".into(),
            app_id: "crystal.lattice".into(),
            maximized: false,
            fullscreen: false,
            tiled: true,
            floating: false,
            focused: false,
            decoration_hover: None,
            flat: false,
            scaled: false,
            x: 406,
            y: 41,
            workspace: 0,
            minimized: false,
            kind: SurfaceKind::Application,
            argb: false,
            glass_regions: Vec::new().into(),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            pixel_bounds: None,
            client_decorated: false,
            icon: None,
            input_region: None,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
            anchor: None,
        };
        let server = test_server(vec![win1, win2]);
        server.set_animations_enabled(false);
        assert_eq!(server.layout_mode(), LayoutMode::Tiling);

        // Trigger initial tiling relayout via Super+J (key 36) twice, using Right Alt (100) as Super.
        server.forward_input(InputEvent::Key {
            key: 100,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 36,
            pressed: true,
        });
        // First Super+J flips split to vertical (top / bottom).
        let vertical = server.surfaces();
        assert_eq!(vertical.len(), 2);
        assert_eq!(vertical[0].x, vertical[1].x);
        assert!(vertical[0].y < vertical[1].y);

        // Second Super+J flips split back to horizontal (left / right).
        server.forward_input(InputEvent::Key {
            key: 36,
            pressed: true,
        });
        let horiz = server.surfaces();
        assert!(horiz[0].x < horiz[1].x);
        assert_eq!(horiz[0].y, horiz[1].y);

        // Super+Right (106) moves focus from win1 (left) to win2 (right).
        server.forward_input(InputEvent::Key {
            key: 106,
            pressed: true,
        });
        assert_eq!(server.debug_state().focused_window, "Beta");

        // Super+Shift+Left (42 + 105) swaps win2 left with win1.
        server.forward_input(InputEvent::Key {
            key: 42,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 105,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 42,
            pressed: false,
        });
        let swapped = server.surfaces();
        let beta = swapped.iter().find(|s| s.client_id == 2).unwrap();
        let alpha = swapped.iter().find(|s| s.client_id == 1).unwrap();
        assert!(beta.x < alpha.x);

        // Super+V (47) opens the Windows 11-style Clipboard History panel.
        server.forward_input(InputEvent::Key {
            key: 47,
            pressed: true,
        });
        assert_eq!(server.take_panel_request(), Some(protocol::PANEL_CLIPBOARD));
        server.forward_input(InputEvent::Key {
            key: 47,
            pressed: true,
        });
        assert_eq!(server.take_panel_request(), Some(protocol::PANEL_CLOSE));

        // Super+A (30), Super+N (49) queue panel requests; Super+Tab (15) opens and closes the overview on desktop; Esc (1) closes open panel.
        server.forward_input(InputEvent::Key {
            key: 30,
            pressed: true,
        });
        assert_eq!(
            server.take_panel_request(),
            Some(protocol::PANEL_QUICK_SETTINGS)
        );
        server.forward_input(InputEvent::Key {
            key: 49,
            pressed: true,
        });
        assert_eq!(
            server.take_panel_request(),
            Some(protocol::PANEL_NOTIFICATION_CENTRE)
        );
        server.forward_input(InputEvent::Key {
            key: 15,
            pressed: true,
        });
        assert_eq!(server.take_panel_request(), Some(protocol::PANEL_CLOSE));
        assert_eq!(server.take_panel_request(), Some(protocol::PANEL_SWITCHER));
        assert!(server.overview_open());
        server.forward_input(InputEvent::Key {
            key: 15,
            pressed: true,
        });
        assert!(!server.overview_open());
        server.forward_input(InputEvent::Key {
            key: 49,
            pressed: true,
        });
        assert_eq!(
            server.take_panel_request(),
            Some(protocol::PANEL_NOTIFICATION_CENTRE)
        );
        server.forward_input(InputEvent::Key {
            key: 100,
            pressed: false,
        });
        server.forward_input(InputEvent::Key {
            key: 1,
            pressed: true,
        });
        assert_eq!(server.take_panel_request(), Some(protocol::PANEL_CLOSE));

        // Super+Shift+Space (125 + 42 + 57) switches global layout to Floating.
        server.forward_input(InputEvent::Key {
            key: 125,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 42,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 57,
            pressed: true,
        });
        assert_eq!(server.layout_mode(), LayoutMode::Floating);
        assert_eq!(
            server.osd_pill(),
            Some((OsdKind::Floating, "Floating windows".into()))
        );

        // Super+Shift+9 (key 10) moves focused window (win2) to workspace 9 (index 8).
        server.forward_input(InputEvent::Key {
            key: 10,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 42,
            pressed: false,
        });
        assert_eq!(server.workspace_occupancy(), (1 << 0) | (1 << 8));

        // Super+9 (key 10) switches to workspace 9 (index 8).
        server.forward_input(InputEvent::Key {
            key: 10,
            pressed: true,
        });
        assert_eq!(server.debug_state().workspace, 8);
        assert_eq!(server.surfaces().len(), 1);
        assert_eq!(server.surfaces()[0].client_id, 2);

        // Super+Scroll steps back to workspace 8 (index 7), then Super+1 (key 2) returns to workspace 1 (index 0).
        server.forward_input(InputEvent::PointerAxis {
            axis: 0,
            value: -10.0,
        });
        assert_eq!(server.debug_state().workspace, 7);
        server.forward_input(InputEvent::Key {
            key: 2,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 125,
            pressed: false,
        });
        assert_eq!(server.debug_state().workspace, 0);

        // Right-click on win1's title bar requests a window menu from the shell.
        let w1 = &server.surfaces()[0];
        let title_x = w1.x + 60;
        let title_y = w1.y - 15;
        server.forward_input(InputEvent::PointerMotion {
            x: f64::from(title_x),
            y: f64::from(title_y),
        });
        server.forward_input(InputEvent::PointerButton {
            button: 0x111,
            pressed: true,
        });
        server.forward_input(InputEvent::PointerButton {
            button: 0x111,
            pressed: false,
        });
        assert_eq!(
            server.take_window_menu_request(),
            Some((1, 10, title_x, title_y))
        );
    }

    #[test]
    fn phone_layout_gestures_switcher_and_desktop_restore() {
        let alpha = SurfaceSnapshot {
            client_id: 1,
            surface_id: 10,
            width: 500,
            height: 400,
            buffer_size: (500, 400),
            pixels: vec![0xff11_2233; 500 * 400].into(),
            title: "Onyx".into(),
            app_id: "crystal.onyx".into(),
            maximized: false,
            fullscreen: false,
            tiled: true,
            floating: false,
            focused: false,
            decoration_hover: None,
            flat: false,
            scaled: false,
            x: 11,
            y: 41,
            workspace: 0,
            minimized: false,
            kind: SurfaceKind::Application,
            argb: false,
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            pixel_bounds: None,
            client_decorated: false,
            icon: None,
            input_region: None,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
            anchor: None,
        };
        let beta = SurfaceSnapshot {
            client_id: 2,
            surface_id: 10,
            width: 500,
            height: 400,
            buffer_size: (500, 400),
            pixels: vec![0xff44_5566; 500 * 400].into(),
            title: "Lattice".into(),
            app_id: "crystal.lattice".into(),
            maximized: false,
            fullscreen: false,
            tiled: true,
            floating: false,
            focused: true,
            decoration_hover: None,
            flat: false,
            scaled: false,
            x: 650,
            y: 41,
            workspace: 2,
            minimized: false,
            kind: SurfaceKind::Application,
            argb: false,
            glass_regions: Arc::from([]),
            history: DamageHistory::default(),
            dmabuf: None,
            source_offset: (0, 0),
            pixel_bounds: None,
            client_decorated: false,
            icon: None,
            input_region: None,
            color: None,
            alpha_multiplier: u32::MAX,
            hints: Default::default(),
            anchor: None,
        };
        let server = test_server(vec![alpha, beta]);
        server.set_output_size(1280, 720);
        server.set_animations_enabled(false);
        {
            let shared = server.surfaces.lock().unwrap();
            let mut hub = server.input.lock().unwrap();
            sync_surfaces_into_wm(&mut hub, &shared);
            hub.wm
                .set_workspace(2, (1280, 720), (0, 64), Instant::now());
            hub.active_workspace = 2;
            hub.wm.set_focused(Some((2, 10)));
            set_keyboard_focus(&mut hub, Some((2, 10)));
        }

        // Resize to phone width (390×844): enters phone mode, full-screen flat app.
        server.set_output_size(390, 844);
        assert!(server.is_phone());
        assert_eq!(server.new_window_size(), (390, 784));
        let phone_surfaces = server.surfaces();
        assert_eq!(phone_surfaces.len(), 1);
        assert_eq!(phone_surfaces[0].client_id, 2);
        assert!(phone_surfaces[0].flat);
        assert_eq!(
            (
                phone_surfaces[0].x,
                phone_surfaces[0].y,
                phone_surfaces[0].width,
                phone_surfaces[0].height
            ),
            (0, 36, 390, 784)
        );
        assert!(server.home_bar_visible());

        // Super+1, Super+V, Super+Shift+Space do nothing on phone.
        server.forward_input(InputEvent::Key {
            key: 125,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 2,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 47,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 42,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 57,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 42,
            pressed: false,
        });
        server.forward_input(InputEvent::Key {
            key: 125,
            pressed: false,
        });
        assert_eq!(server.layout_mode(), LayoutMode::Tiling);
        assert_eq!(server.debug_state().workspace, 2);
        assert_eq!(server.osd_pill(), None);

        // Home bar drag up scales the front app; short release goes home.
        server.forward_input(InputEvent::PointerMotion { x: 195.0, y: 832.0 });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        });
        server.forward_input(InputEvent::PointerMotion { x: 195.0, y: 760.0 });
        let dragged = server.surfaces();
        assert_eq!(dragged.len(), 1);
        assert!(dragged[0].scaled);
        assert!(dragged[0].width < 390 && dragged[0].height < 784);
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: false,
        });
        assert!(server.surfaces().is_empty());
        assert!(!server.home_bar_visible());

        // Super+Tab opens switcher, arrow moves, Enter activates Onyx (client 1).
        server.forward_input(InputEvent::Key {
            key: 125,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 15,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 125,
            pressed: false,
        });
        assert_eq!(server.take_panel_request(), Some(protocol::PANEL_SWITCHER));
        let scene = server.switcher_scene().unwrap();
        assert_eq!(scene.cards.len(), 2);
        assert_eq!(scene.cards[0].app_id, "crystal.lattice");
        assert_eq!(scene.cards[1].app_id, "crystal.onyx");

        // Super+Tab again returns without changing front app, then reopen via home bar tap.
        server.forward_input(InputEvent::Key {
            key: 125,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 15,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 125,
            pressed: false,
        });
        assert!(server.switcher_scene().is_none());

        // Open switcher again via Super+Tab, select second card (Right arrow), Enter opens Onyx.
        server.forward_input(InputEvent::Key {
            key: 125,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 15,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 125,
            pressed: false,
        });
        server.forward_input(InputEvent::Key {
            key: 106,
            pressed: true,
        });
        server.forward_input(InputEvent::Key {
            key: 28,
            pressed: true,
        });
        assert!(server.switcher_scene().is_none());
        assert_eq!(server.surfaces()[0].client_id, 1);
        assert!(server.home_bar_visible());

        // Sideways swipe on home bar switches to next app (Lattice).
        server.forward_input(InputEvent::PointerMotion { x: 195.0, y: 832.0 });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        });
        server.forward_input(InputEvent::PointerMotion { x: 110.0, y: 832.0 });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: false,
        });
        assert_eq!(server.surfaces()[0].client_id, 2);

        // Long swipe up opens switcher; Delete closes Lattice and drops to Onyx, second Delete goes home.
        server.forward_input(InputEvent::PointerMotion { x: 195.0, y: 832.0 });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: true,
        });
        server.forward_input(InputEvent::PointerMotion { x: 195.0, y: 650.0 });
        server.forward_input(InputEvent::PointerButton {
            button: 0x110,
            pressed: false,
        });
        assert!(server.switcher_scene().is_some());
        server.forward_input(InputEvent::Key {
            key: 111,
            pressed: true,
        });
        assert_eq!(server.switcher_scene().unwrap().cards.len(), 1);
        server.forward_input(InputEvent::Key {
            key: 111,
            pressed: true,
        });
        assert!(server.switcher_scene().is_none());
        assert!(!server.home_bar_visible());

        // Resizing back to desktop (1280×720) restores workspace 2 and tiling mode.
        server.set_output_size(1280, 720);
        assert!(!server.is_phone());
        assert_eq!(server.debug_state().workspace, 2);
        assert_eq!(server.layout_mode(), LayoutMode::Tiling);
        let desktop_surfaces = server.surfaces();
        assert_eq!(desktop_surfaces.len(), 1);
        assert!(!desktop_surfaces[0].flat);
        assert!(desktop_surfaces[0].tiled);
    }

    #[test]
    fn clipboard_history_keeps_files_and_a_bounded_number_of_images() {
        let mut hub = ClipboardHub::default();
        hub.devices.insert(1);
        let (label, data) =
            files_entry("file:///home/a/Report%20one.pdf\r\nfile:///b.txt\n").unwrap();
        assert_eq!(label.as_ref(), "Report one.pdf and 1 more");
        assert!(
            files_entry("https://example.org/\n").is_none(),
            "links stay text"
        );
        let id = hub.record(label, CLIP_FILES, Some(data)).unwrap();
        // Pasting it offers the URI list, served by the compositor.
        let entry = hub.history.iter().find(|e| e.id == id).unwrap().clone();
        hub.set_compositor_entry(&entry);
        let selection = hub.selection.clone().unwrap();
        assert_eq!(selection.mime_types[0], "text/uri-list");
        assert!(selection.compositor_bytes.is_some() && selection.compositor_text.is_none());

        let png = crystal_renderer::encode_png(300, 150, &vec![0xff00_ff00; 300 * 150]).unwrap();
        let (label, data) = image_entry(png).unwrap();
        assert_eq!(label.as_ref(), "Image · 300 × 150");
        let thumb = data.thumb.clone().unwrap();
        assert_eq!((thumb.0, thumb.1), (96, 48));
        for index in 0..6u8 {
            let mut data = data.clone();
            data.bytes = Arc::from(vec![index; 4]);
            hub.record(Arc::from("img"), CLIP_IMAGE, Some(data));
        }
        let images = hub.history.iter().filter(|e| e.kind == CLIP_IMAGE).count();
        assert_eq!(images, MAX_CLIPBOARD_IMAGES);
        assert!(hub.history.iter().any(|e| e.kind == CLIP_FILES));
    }

    #[test]
    fn clipboard_history_deduplicates_pins_caps_and_survives_client_exit() {
        let mut hub = ClipboardHub::default();
        hub.devices.insert(1);
        hub.devices.insert(2);

        let id1 = hub.record_text("first".into()).unwrap();
        let id2 = hub.record_text("second".into()).unwrap();
        assert_ne!(id1, id2);
        assert_eq!(hub.history.len(), 2);
        assert_eq!(hub.history[0].text.as_ref(), "second");

        // Pin "first", then re-copy it: it moves to top and stays pinned.
        hub.history.iter_mut().find(|e| e.id == id1).unwrap().pinned = true;
        hub.record_text("first".into()).unwrap();
        assert_eq!(hub.history.len(), 2);
        assert_eq!(hub.history[0].text.as_ref(), "first");
        assert!(hub.history[0].pinned);

        // Cap at MAX_CLIPBOARD_HISTORY (25) while keeping pinned entry.
        for i in 0..30 {
            hub.record_text(format!("entry-{i}"));
        }
        assert_eq!(hub.history.len(), MAX_CLIPBOARD_HISTORY);
        assert!(
            hub.history
                .iter()
                .any(|e| e.text.as_ref() == "first" && e.pinned)
        );

        // Clear unpinned leaves only pinned entries.
        hub.history.retain(|e| e.pinned);
        assert_eq!(hub.history.len(), 1);
        assert_eq!(hub.history[0].text.as_ref(), "first");

        // When the copying client exits after capture, selection promotes to
        // compositor-backed text instead of disappearing.
        hub.selection = Some(SelectionDescriptor {
            client: 1,
            source: 42,
            mime_types: vec!["text/plain;charset=utf-8".into()],
            actions: 0,
            compositor_text: None,
            compositor_bytes: None,
        });
        hub.last_captured = Some((1, 42, Arc::from("survives exit")));
        hub.promote_or_clear_client_selection(1, None);
        let promoted = hub.selection.as_ref().expect("selection preserved");
        assert_eq!(promoted.client, 0);
        assert_eq!(promoted.compositor_text.as_deref(), Some("survives exit"));
    }

    #[test]
    fn secret_selections_expire_and_never_outlive_their_source() {
        let secret = SelectionDescriptor {
            client: 1,
            source: 7,
            mime_types: vec![
                "text/plain;charset=utf-8".into(),
                PASSWORD_MANAGER_HINT.into(),
            ],
            actions: 0,
            compositor_text: None,
            compositor_bytes: None,
        };
        let now = Instant::now();
        let mut hub = ClipboardHub::default();
        hub.devices.insert(2);
        hub.selection = Some(secret.clone());
        hub.secret = Some((1, 7, now + SECRET_CLIPBOARD_LIFETIME));
        assert_eq!(hub.secret_deadline(2), None);
        assert_eq!(
            hub.secret_deadline(1),
            Some(now + SECRET_CLIPBOARD_LIFETIME)
        );
        // Not yet, and never on another client's thread.
        assert!(!hub.expire_secret(1, now));
        assert!(!hub.expire_secret(2, now + SECRET_CLIPBOARD_LIFETIME));
        assert!(hub.expire_secret(1, now + SECRET_CLIPBOARD_LIFETIME));
        assert!(hub.selection.is_none());
        assert!(hub.secret.is_none());
        assert!(matches!(
            hub.queues[&1].back(),
            Some(ClipboardEvent::Cancelled { source: 7 })
        ));
        assert!(matches!(
            hub.queues[&2].back(),
            Some(ClipboardEvent::Selection(None))
        ));

        // The source going away clears a secret instead of keeping it.
        hub.selection = Some(secret);
        hub.secret = Some((1, 7, now + SECRET_CLIPBOARD_LIFETIME));
        hub.promote_or_clear_client_selection(1, Some(7));
        assert!(hub.selection.is_none());
        assert!(hub.secret.is_none());
        assert!(hub.history.is_empty());
    }

    #[test]
    fn clipboard_setters_must_descend_from_the_focused_process() {
        // 400 (wl-copy) < 300 (pass) < 200 (bash) < 100 (terminal) < 1.
        let parent = |pid: u32| match pid {
            400 => Some(300),
            300 => Some(200),
            200 => Some(100),
            100 | 900 => Some(1),
            _ => None,
        };
        assert!(descends_from(400, 100, parent));
        assert!(descends_from(200, 100, parent));
        assert!(!descends_from(100, 100, parent));
        assert!(!descends_from(900, 100, parent));
        assert!(!descends_from(100, 400, parent));
        // A loop in a stale process table ends.
        assert!(!descends_from(5, 100, |pid| Some(pid + 1)));
    }

    #[test]
    fn keyboard_enter_resends_active_clipboard_selection_before_enter() {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let mut server_connection = Connection::from_stream(server_stream).unwrap();
        let mut client_connection = Connection::from_stream(client_stream).unwrap();
        let mut objects = HashMap::from([
            (1, Object::Display),
            (
                3,
                Object::Keyboard {
                    keymap_sent: 1,
                    version: 7,
                },
            ),
            (4, Object::DataDevice { version: 3 }),
            (
                5,
                Object::Surface {
                    attached: None,
                    role: None,
                    frame_callbacks: Vec::new(),
                    glass_regions: Vec::new(),
                    glass_dirty: false,
                    buffer_scale: 1,
                    pending_buffer_scale: 1,
                    damage: None,
                    surface_damage: None,
                },
            ),
        ]);
        let surfaces = Arc::new(Mutex::new(Vec::new()));
        let presentation = AtomicU64::new(0);
        let output_size = AtomicU64::new((800u64 << 32) | 600);
        let mut input_hub = InputHub::default();
        queue_input(
            &mut input_hub,
            10,
            RoutedInput::KeyboardEnter { surface: 5 },
        );
        let input = Mutex::new(input_hub);
        let mut clip_hub = ClipboardHub::default();
        clip_hub.set_compositor_selection(Arc::from("hello clipboard"));
        clip_hub.queues.clear(); // simulate focus gain after selection was set earlier
        let clipboard = Arc::new(Mutex::new(clip_hub));
        let bell = Arc::new(Bell::default());
        let theme = Mutex::new(ThemeHub::default());
        let gpu = GpuShared::default();
        let mut context = ClientContext {
            client_id: 10,
            shared: &surfaces,
            serial: 1,
            last_pointer_button_serial: None,
            last_output_size: (800u64 << 32) | 600,
            last_physical_output_size: (800u64 << 32) | 600,
            last_output_scale_120: 120,
            pending_callbacks: Vec::new(),
            presentation: &presentation,
            presented_at: &AtomicU64::new(0),
            feedback_requests: HashMap::new(),
            feedback_queue: Vec::new(),
            toplevel_icons: HashMap::new(),
            surface_colors: HashMap::new(),
            pending_surface_colors: HashMap::new(),
            alpha_modifiers: HashMap::new(),
            surface_alpha: HashMap::new(),
            pending_alpha: HashMap::new(),
            hints: Default::default(),
            last_refresh: 0,
            last_color_generation: 0,
            output_size: &output_size,
            physical_output_size: &output_size,
            output_scale_120: &AtomicU32::new(120),
            input: &input,
            clipboard: &clipboard,
            bell: &bell,
            theme: &theme,
            next_server_id: 0xff00_0000,
            trusted_shell: false,
            capture_client: false,
            shell_positions: HashMap::new(),
            gpu: &gpu,
            a11y: A11yConn::new(Arc::default()),
            security_context: None,
            shared_state: None,
            wake_peers: false,
            current_dmabufs: HashMap::new(),
            pending_releases: Vec::new(),
            initial_configures: HashMap::new(),
            window_geometry: HashMap::new(),
            surface_offsets: HashMap::new(),
            pointer_surface: None,
            pending_input_regions: HashMap::new(),
            input_regions: HashMap::new(),
            server_decorated: HashSet::new(),
        };
        send_pending_input(&mut server_connection, &mut objects, &mut context).unwrap();
        // data_offer (device 4, op 0) -> 3x offer (offer, op 0) -> selection (device 4, op 5) -> keyboard.enter (kb 3, op 1)
        let data_offer = client_connection.receive().unwrap();
        assert_eq!((data_offer.sender_id, data_offer.opcode), (4, 0));
        let offer_id = Reader::new(&data_offer.body).uint().unwrap();
        for _ in 0..3 {
            let mime = client_connection.receive().unwrap();
            assert_eq!((mime.sender_id, mime.opcode), (offer_id, 0));
        }
        let selection = client_connection.receive().unwrap();
        assert_eq!((selection.sender_id, selection.opcode), (4, 5));
        assert_eq!(Reader::new(&selection.body).uint().unwrap(), offer_id);
        let enter = client_connection.receive().unwrap();
        assert_eq!((enter.sender_id, enter.opcode), (3, 1));
    }

    #[test]
    fn every_bound_pointer_gets_button_events_with_one_serial() {
        // Firefox binds a second seat and pointer that GTK never reads; the
        // click must still reach GTK's pointer.
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let mut server_connection = Connection::from_stream(server_stream).unwrap();
        let mut client_connection = Connection::from_stream(client_stream).unwrap();
        let mut objects = HashMap::from([
            (1, Object::Display),
            (9, Object::Pointer { version: 7 }),
            (28, Object::Pointer { version: 4 }),
        ]);
        let surfaces = Arc::new(Mutex::new(Vec::new()));
        let presentation = AtomicU64::new(0);
        let output_size = AtomicU64::new((800u64 << 32) | 600);
        let mut input_hub = InputHub::default();
        queue_input(
            &mut input_hub,
            10,
            RoutedInput::PointerButton {
                button: 0x110,
                pressed: true,
            },
        );
        let input = Mutex::new(input_hub);
        let clipboard = Arc::new(Mutex::new(ClipboardHub::default()));
        let bell = Arc::new(Bell::default());
        let theme = Mutex::new(ThemeHub::default());
        let gpu = GpuShared::default();
        let mut context = ClientContext {
            client_id: 10,
            shared: &surfaces,
            serial: 1,
            last_pointer_button_serial: None,
            last_output_size: (800u64 << 32) | 600,
            last_physical_output_size: (800u64 << 32) | 600,
            last_output_scale_120: 120,
            pending_callbacks: Vec::new(),
            presentation: &presentation,
            presented_at: &AtomicU64::new(0),
            feedback_requests: HashMap::new(),
            feedback_queue: Vec::new(),
            toplevel_icons: HashMap::new(),
            surface_colors: HashMap::new(),
            pending_surface_colors: HashMap::new(),
            alpha_modifiers: HashMap::new(),
            surface_alpha: HashMap::new(),
            pending_alpha: HashMap::new(),
            hints: Default::default(),
            last_refresh: 0,
            last_color_generation: 0,
            output_size: &output_size,
            physical_output_size: &output_size,
            output_scale_120: &AtomicU32::new(120),
            input: &input,
            clipboard: &clipboard,
            bell: &bell,
            theme: &theme,
            next_server_id: 0xff00_0000,
            trusted_shell: false,
            capture_client: false,
            shell_positions: HashMap::new(),
            gpu: &gpu,
            a11y: A11yConn::new(Arc::default()),
            security_context: None,
            shared_state: None,
            wake_peers: false,
            current_dmabufs: HashMap::new(),
            pending_releases: Vec::new(),
            initial_configures: HashMap::new(),
            window_geometry: HashMap::new(),
            surface_offsets: HashMap::new(),
            pointer_surface: None,
            pending_input_regions: HashMap::new(),
            input_regions: HashMap::new(),
            server_decorated: HashSet::new(),
        };
        send_pending_input(&mut server_connection, &mut objects, &mut context).unwrap();
        let mut serials = Vec::new();
        for pointer in [9, 28] {
            let button = client_connection.receive().unwrap();
            assert_eq!((button.sender_id, button.opcode), (pointer, 3));
            serials.push(Reader::new(&button.body).uint().unwrap());
        }
        assert_eq!(serials[0], serials[1]);
        // Only the version 5+ pointer gets the frame that ends the event.
        let frame = client_connection.receive().unwrap();
        assert_eq!((frame.sender_id, frame.opcode), (9, 5));
        assert_eq!(context.last_pointer_button_serial, Some(serials[0]));
    }

    #[test]
    fn core_v6_v9_and_modern_desktop_protocols_work_end_to_end() {
        let server = test_server(Vec::new());
        let argb = crystal_sys::gpu::Format::Argb8888.fourcc();
        server
            .enable_dmabuf((226u64 << 8) | 128, &[(argb, 0)], &[])
            .unwrap();
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = server.client_shared();
        let thread = std::thread::spawn(move || serve_client(server_stream, 42, false, shared));
        let mut client = Connection::from_stream(client_stream).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let device = (226u64 << 8) | 128;
        let has_syncobj = crystal_sys::drm::SyncobjDevice::open_device(device).is_ok();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS + 1 + usize::from(has_syncobj) {
            let msg = client.receive().unwrap();
            let mut r = Reader::new(&msg.body);
            let name = r.uint().unwrap();
            let iface = r.string().unwrap().to_owned();
            let ver = r.uint().unwrap();
            globals.insert(iface, (name, ver));
        }
        // Check upgraded core versions and all new globals are advertised.
        assert_eq!(globals["wl_compositor"].1, 6);
        assert_eq!(globals["wl_shm"].1, 2);
        assert_eq!(globals["wl_seat"].1, 9);
        assert_eq!(globals["wp_fractional_scale_manager_v1"].1, 1);
        assert_eq!(globals["wp_single_pixel_buffer_manager_v1"].1, 1);
        assert_eq!(globals["wp_cursor_shape_manager_v1"].1, 2);
        assert_eq!(globals["xdg_activation_v1"].1, 1);
        assert_eq!(globals["zwp_primary_selection_device_manager_v1"].1, 1);
        assert_eq!(globals["zwp_text_input_manager_v3"].1, 1);
        assert_eq!(globals["zwp_idle_inhibit_manager_v1"].1, 1);
        assert_eq!(globals["zwp_relative_pointer_manager_v1"].1, 1);
        assert_eq!(globals["zwp_pointer_constraints_v1"].1, 1);
        assert_eq!(globals["zwp_keyboard_shortcuts_inhibit_manager_v1"].1, 1);
        assert_eq!(
            globals
                .get("wp_linux_drm_syncobj_manager_v1")
                .map(|(_, v)| *v),
            has_syncobj.then_some(1)
        );

        let bind = |client: &mut Connection, iface: &str, ver: u32, id: u32| {
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(globals[iface].0)
                        .string(iface)
                        .uint(ver)
                        .new_id(id),
                )
                .unwrap();
        };

        // 1. wl_compositor v6 sends preferred_buffer_scale + preferred_buffer_transform.
        bind(&mut client, "wl_compositor", 6, 3);
        client.send(3, 0, Arguments::new().new_id(4)).unwrap(); // wl_surface = 4
        let scale_ev = client.receive().unwrap();
        assert_eq!((scale_ev.sender_id, scale_ev.opcode), (4, 2));
        assert_eq!(Reader::new(&scale_ev.body).int().unwrap(), 1);
        let transform_ev = client.receive().unwrap();
        assert_eq!((transform_ev.sender_id, transform_ev.opcode), (4, 3));
        assert_eq!(Reader::new(&transform_ev.body).uint().unwrap(), 0);

        // 2. wl_shm v2 release().
        bind(&mut client, "wl_shm", 2, 5);
        for _ in 0..2 {
            let fmt = client.receive().unwrap();
            assert_eq!((fmt.sender_id, fmt.opcode), (5, 0));
        }
        client.send(5, 1, Arguments::new()).unwrap(); // wl_shm.release
        let del_shm = client.receive().unwrap();
        assert_eq!((del_shm.sender_id, del_shm.opcode), (1, 1));
        assert_eq!(Reader::new(&del_shm.body).uint().unwrap(), 5);

        // 3. wp_fractional_scale_manager_v1 sends preferred_scale(120).
        bind(&mut client, "wp_fractional_scale_manager_v1", 1, 6);
        client
            .send(6, 1, Arguments::new().new_id(7).object(4))
            .unwrap();
        let frac = client.receive().unwrap();
        assert_eq!((frac.sender_id, frac.opcode), (7, 0));
        assert_eq!(Reader::new(&frac.body).uint().unwrap(), 120);

        // 4. wp_single_pixel_buffer_manager_v1 commits a 1x1 pixel and releases buffer.
        bind(&mut client, "wp_single_pixel_buffer_manager_v1", 1, 8);
        client
            .send(
                8,
                1,
                Arguments::new()
                    .new_id(9)
                    .uint(0xffff_ffff)
                    .uint(0x8000_0000)
                    .uint(0x0000_0000)
                    .uint(0xffff_ffff),
            )
            .unwrap();
        client
            .send(4, 1, Arguments::new().object(9).int(0).int(0))
            .unwrap();
        client.send(4, 6, Arguments::new()).unwrap();
        let release = client.receive().unwrap();
        assert_eq!((release.sender_id, release.opcode), (9, 0));
        let snaps = server.surfaces();
        assert_eq!(snaps.len(), 1);
        assert_eq!((snaps[0].width, snaps[0].height), (1, 1));
        assert_eq!(&*snaps[0].pixels, &[0xffff_8000]);

        // 5. wl_seat v9 get_pointer, get_keyboard, get_touch + wp_cursor_shape_manager_v1 v2.
        bind(&mut client, "wl_seat", 9, 10);
        let _caps = client.receive().unwrap();
        let _seat_name = client.receive().unwrap();
        client.send(10, 0, Arguments::new().new_id(11)).unwrap(); // wl_pointer = 11
        client.send(10, 2, Arguments::new().new_id(12)).unwrap(); // wl_touch = 12
        client.send(12, 0, Arguments::new()).unwrap(); // wl_touch.release
        let del_touch = client.receive().unwrap();
        assert_eq!((del_touch.sender_id, del_touch.opcode), (1, 1));
        assert_eq!(Reader::new(&del_touch.body).uint().unwrap(), 12);

        // Give surface 4 pointer focus so cursor_shape and pointer lock apply.
        server.input.lock().unwrap().pointer_focus = Some((42, 4));
        bind(&mut client, "wp_cursor_shape_manager_v1", 2, 13);
        client
            .send(13, 1, Arguments::new().new_id(14).object(11))
            .unwrap();
        // shape 26 = ew_resize -> CursorShape::ResizeHorizontal
        client
            .send(14, 1, Arguments::new().uint(1).uint(26))
            .unwrap();
        client.send(1, 0, Arguments::new().new_id(15)).unwrap(); // sync
        let _done = client.receive().unwrap();
        let _del = client.receive().unwrap();
        assert_eq!(server.cursor_shape(), CursorShape::ResizeHorizontal);

        // 6. zwp_idle_inhibit_manager_v1 sets and clears server.idle_inhibited().
        assert!(!server.idle_inhibited());
        bind(&mut client, "zwp_idle_inhibit_manager_v1", 1, 16);
        client
            .send(16, 1, Arguments::new().new_id(17).object(4))
            .unwrap();
        client.send(1, 0, Arguments::new().new_id(18)).unwrap();
        let _ = client.receive().unwrap();
        let _ = client.receive().unwrap();
        assert!(server.idle_inhibited());
        client.send(17, 0, Arguments::new()).unwrap(); // destroy inhibitor
        let del_inhib = client.receive().unwrap();
        assert_eq!((del_inhib.sender_id, del_inhib.opcode), (1, 1));
        assert_eq!(Reader::new(&del_inhib.body).uint().unwrap(), 17);
        client.send(1, 0, Arguments::new().new_id(19)).unwrap();
        let _ = client.receive().unwrap();
        let _ = client.receive().unwrap();
        assert!(!server.idle_inhibited());

        // 7. xdg_activation_v1 token commit -> done(token) -> activate.
        bind(&mut client, "xdg_activation_v1", 1, 20);
        client.send(20, 1, Arguments::new().new_id(21)).unwrap();
        client
            .send(21, 1, Arguments::new().string("test.app"))
            .unwrap();
        client.send(21, 3, Arguments::new()).unwrap(); // commit
        let token_ev = client.receive().unwrap();
        assert_eq!((token_ev.sender_id, token_ev.opcode), (21, 0));
        let token = Reader::new(&token_ev.body).string().unwrap().to_owned();
        assert!(token.starts_with("crystal-act-"));
        client
            .send(20, 2, Arguments::new().string(&token).object(4))
            .unwrap();

        // 8. zwp_text_input_manager_v3: enter, then a commit that no input
        // method answers (`done` comes only with input method changes).
        bind(&mut client, "zwp_text_input_manager_v3", 1, 22);
        client
            .send(22, 1, Arguments::new().new_id(23).object(10))
            .unwrap();
        // Surface 4 already has keyboard focus from its first commit, so enter(4) arrives.
        let ti_enter = client.receive().unwrap();
        assert_eq!((ti_enter.sender_id, ti_enter.opcode), (23, 0));
        client.send(23, 1, Arguments::new()).unwrap(); // enable
        client.send(23, 7, Arguments::new()).unwrap(); // commit
        client.send(1, 0, Arguments::new().new_id(200)).unwrap();
        let synced = client.receive().unwrap();
        assert_eq!((synced.sender_id, synced.opcode), (200, 0));
        let _ = client.receive().unwrap(); // delete_id(200)

        // 9. zwp_relative_pointer_manager_v1 + zwp_pointer_constraints_v1 lock_pointer.
        bind(&mut client, "zwp_relative_pointer_manager_v1", 1, 24);
        client
            .send(24, 1, Arguments::new().new_id(25).object(11))
            .unwrap();
        bind(&mut client, "zwp_pointer_constraints_v1", 1, 26);
        client
            .send(
                26,
                1,
                Arguments::new()
                    .new_id(27)
                    .object(4)
                    .object(11)
                    .object(0)
                    .uint(2),
            )
            .unwrap();
        let locked_ev = client.receive().unwrap();
        assert_eq!((locked_ev.sender_id, locked_ev.opcode), (27, 0));
        server.forward_input(InputEvent::PointerMotion { x: 10.0, y: -5.0 });
        let rel_ev = client.receive().unwrap();
        assert_eq!((rel_ev.sender_id, rel_ev.opcode), (25, 0));

        // 10. zwp_keyboard_shortcuts_inhibit_manager_v1 sends active().
        bind(
            &mut client,
            "zwp_keyboard_shortcuts_inhibit_manager_v1",
            1,
            28,
        );
        client
            .send(28, 1, Arguments::new().new_id(29).object(4).object(10))
            .unwrap();
        let active_ev = client.receive().unwrap();
        assert_eq!((active_ev.sender_id, active_ev.opcode), (29, 0));

        // 11. zwp_primary_selection_device_manager_v1 sets selection and receives offer.
        bind(
            &mut client,
            "zwp_primary_selection_device_manager_v1",
            1,
            33,
        );
        client.send(33, 0, Arguments::new().new_id(34)).unwrap(); // source
        client
            .send(33, 1, Arguments::new().new_id(35).object(10))
            .unwrap(); // device
        client
            .send(34, 0, Arguments::new().string("text/plain"))
            .unwrap();
        client
            .send(35, 0, Arguments::new().object(34).uint(1))
            .unwrap();
        let p_offer_ev = client.receive().unwrap();
        assert_eq!((p_offer_ev.sender_id, p_offer_ev.opcode), (35, 0));
        let offer_id = Reader::new(&p_offer_ev.body).uint().unwrap();
        let p_mime_ev = client.receive().unwrap();
        assert_eq!((p_mime_ev.sender_id, p_mime_ev.opcode), (offer_id, 0));
        let p_sel_ev = client.receive().unwrap();
        assert_eq!((p_sel_ev.sender_id, p_sel_ev.opcode), (35, 1));
        assert_eq!(Reader::new(&p_sel_ev.body).uint().unwrap(), offer_id);

        drop(client);
        let _ = thread.join();
    }

    #[test]
    fn viewporter_crops_scales_and_validates_bounds() {
        let server = test_server(Vec::new());
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let shared = server.client_shared();
        let thread = std::thread::spawn(move || serve_client(server_stream, 43, false, shared));
        let mut client = Connection::from_stream(client_stream).unwrap();
        client
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS {
            let msg = client.receive().unwrap();
            let mut r = Reader::new(&msg.body);
            let name = r.uint().unwrap();
            let iface = r.string().unwrap().to_owned();
            let ver = r.uint().unwrap();
            globals.insert(iface, (name, ver));
        }
        let bind = |client: &mut Connection, iface: &str, ver: u32, id: u32| {
            client
                .send(
                    2,
                    0,
                    Arguments::new()
                        .uint(globals[iface].0)
                        .string(iface)
                        .uint(ver)
                        .new_id(id),
                )
                .unwrap();
        };
        bind(&mut client, "wl_compositor", 4, 3);
        bind(&mut client, "wl_shm", 1, 4);
        for _ in 0..2 {
            let _ = client.receive().unwrap();
        }
        bind(&mut client, "wp_viewporter", 1, 5);
        bind(&mut client, "wp_single_pixel_buffer_manager_v1", 1, 6);

        client.send(3, 0, Arguments::new().new_id(7)).unwrap(); // wl_surface = 7
        client
            .send(5, 1, Arguments::new().new_id(8).object(7))
            .unwrap(); // wp_viewport = 8

        // 2x2 SHM buffer: [red, green; blue, white]
        let mut file = memfd().unwrap();
        file.set_len(16).unwrap();
        let src_pixels: [u32; 4] = [0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0xffff_ffff];
        for p in src_pixels {
            file.write_all(&p.to_ne_bytes()).unwrap();
        }
        file.seek(SeekFrom::Start(0)).unwrap();
        client
            .send_fd(4, 0, Arguments::new().new_id(9).int(16), file.as_fd())
            .unwrap();
        client
            .send(
                9,
                0,
                Arguments::new()
                    .new_id(10)
                    .int(0)
                    .int(2)
                    .int(2)
                    .int(8)
                    .uint(0),
            )
            .unwrap();

        // Crop bottom-right 1x1 pixel (white) and scale to 3x2.
        client
            .send(8, 1, Arguments::new().int(256).int(256).int(256).int(256))
            .unwrap();
        client.send(8, 2, Arguments::new().int(3).int(2)).unwrap();
        client
            .send(7, 1, Arguments::new().object(10).int(0).int(0))
            .unwrap();
        client.send(7, 6, Arguments::new()).unwrap();
        let rel = client.receive().unwrap();
        assert_eq!((rel.sender_id, rel.opcode), (10, 0));
        let snaps = server.surfaces();
        assert_eq!((snaps[0].width, snaps[0].height), (3, 2));
        assert_eq!(&*snaps[0].pixels, &[0xffff_ffff; 6]);

        // Unset source, attach single-pixel buffer stretched to 3x2.
        client
            .send(
                8,
                1,
                Arguments::new().int(-256).int(-256).int(-256).int(-256),
            )
            .unwrap();
        client
            .send(
                6,
                1,
                Arguments::new()
                    .new_id(11)
                    .uint(0x1100_0000)
                    .uint(0x2200_0000)
                    .uint(0x3300_0000)
                    .uint(0xffff_ffff),
            )
            .unwrap();
        client
            .send(7, 1, Arguments::new().object(11).int(0).int(0))
            .unwrap();
        client.send(7, 6, Arguments::new()).unwrap();
        let rel2 = client.receive().unwrap();
        assert_eq!((rel2.sender_id, rel2.opcode), (11, 0));
        let snaps = server.surfaces();
        assert_eq!((snaps[0].width, snaps[0].height), (3, 2));
        assert_eq!(&*snaps[0].pixels, &[0xff11_2233; 6]);

        // Destroying wp_viewport sends wl_display.delete_id(8).
        client.send(8, 0, Arguments::new()).unwrap();
        let del = client.receive().unwrap();
        assert_eq!((del.sender_id, del.opcode), (1, 1));
        assert_eq!(Reader::new(&del.body).uint().unwrap(), 8);

        drop(client);
        let _ = thread.join();
    }

    #[test]
    fn per_window_layout_switching_saves_and_restores_groups_on_focus() {
        let mut hub = InputHub {
            num_layouts: 2,
            per_window_layout: true,
            ..InputHub::default()
        };

        // Focus window A (client 1, surface 10) -> starts at group 0.
        set_keyboard_focus(&mut hub, Some((1, 10)));
        assert_eq!(hub.current_group, 0);
        assert_eq!(hub.pending_group_change.take(), None);

        // Switch window A to group 1.
        hub.current_group = 1;
        hub.window_layouts.insert((1, 10), 1);

        // Switch focus to window B (client 2, surface 20) -> restores group 0.
        set_keyboard_focus(&mut hub, Some((2, 20)));
        assert_eq!(hub.current_group, 0);
        assert_eq!(hub.pending_group_change.take(), Some(0));
        assert!(hub.queues.get(&2).is_some_and(|q| {
            q.iter()
                .any(|ev| matches!(ev, RoutedInput::Modifiers { group: 0, .. }))
        }));

        // Switch focus back to window A -> restores group 1.
        set_keyboard_focus(&mut hub, Some((1, 10)));
        assert_eq!(hub.current_group, 1);
        assert_eq!(hub.pending_group_change.take(), Some(1));
        assert!(hub.queues.get(&1).is_some_and(|q| {
            q.iter()
                .any(|ev| matches!(ev, RoutedInput::Modifiers { group: 1, .. }))
        }));
    }

    #[test]
    fn fractional_scale_and_hidpi_buffers_preserve_physical_resolution_and_update_live() {
        assert_eq!(
            InnerServer::logical_output_size(1920, 1080, 120),
            (1920, 1080)
        );
        assert_eq!(
            InnerServer::logical_output_size(2560, 1440, 150),
            (2048, 1152)
        );
        assert_eq!(
            InnerServer::logical_output_size(1920, 1080, 180),
            (1280, 720)
        );
        assert_eq!(
            InnerServer::logical_output_size(3840, 2160, 240),
            (1920, 1080)
        );
        assert_eq!(
            InnerServer::logical_output_size(1170, 2532, 360),
            (390, 844)
        );

        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let surfaces = Arc::new(Mutex::new(Vec::new()));
        let output_size = Arc::new(AtomicU64::new((2048u64 << 32) | 1152));
        let physical_output_size = Arc::new(AtomicU64::new((2560u64 << 32) | 1440));
        let output_scale_120 = Arc::new(AtomicU32::new(150)); // 125%
        let bell = Arc::new(Bell::default());
        let shared = ClientShared {
            bell: Arc::clone(&bell),
            surfaces: Arc::clone(&surfaces),
            presentation: Arc::new(AtomicU64::new(0)),
            presented_at: Arc::new(AtomicU64::new(0)),
            keymap: Arc::new(Mutex::new(None)),
            output_size: Arc::clone(&output_size),
            physical_output_size: Arc::clone(&physical_output_size),
            output_scale_120: Arc::clone(&output_scale_120),
            input: Arc::new(Mutex::new(InputHub::default())),
            clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
            theme: Arc::default(),
            gpu: GpuShared::default(),
            a11y: Arc::default(),
        };
        let thread = std::thread::spawn(move || serve_client(server_stream, 42, false, shared));
        let mut client = Connection::from_stream(client_stream).unwrap();

        // Discover globals.
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS {
            let msg = client.receive().unwrap();
            let mut r = Reader::new(&msg.body);
            let name = r.uint().unwrap();
            let iface = r.string().unwrap().to_owned();
            let ver = r.uint().unwrap();
            globals.insert(iface, (name, ver));
        }
        let bind = |c: &mut Connection, iface: &str, ver: u32, id: u32| {
            let &(name, _) = globals.get(iface).unwrap();
            c.send(
                2,
                0,
                Arguments::new().uint(name).string(iface).uint(ver).uint(id),
            )
            .unwrap();
        };

        // Bind wl_compositor v6, wl_shm, wl_output v4, wp_viewporter, wp_fractional_scale_manager_v1.
        bind(&mut client, "wl_compositor", 6, 3);
        bind(&mut client, "wl_shm", 1, 4);
        bind(&mut client, "wl_output", 4, 5);
        bind(&mut client, "wp_viewporter", 1, 6);
        bind(&mut client, "wp_fractional_scale_manager_v1", 1, 7);

        // Drain shm formats (2) + wl_output (geometry, mode, scale, name, description, done).
        let mut output_mode = None;
        let mut output_scale = None;
        for _ in 0..8 {
            let msg = client.receive().unwrap();
            if msg.sender_id == 5 && msg.opcode == 1 {
                let mut r = Reader::new(&msg.body);
                let _flags = r.uint().unwrap();
                output_mode = Some((r.int().unwrap(), r.int().unwrap()));
            } else if msg.sender_id == 5 && msg.opcode == 3 {
                output_scale = Some(Reader::new(&msg.body).int().unwrap());
            }
        }
        assert_eq!(output_mode, Some((2560, 1440)));
        assert_eq!(output_scale, Some(2));

        // Create surface 8 -> expects preferred_buffer_scale(2) + preferred_buffer_transform(0).
        client.send(3, 0, Arguments::new().new_id(8)).unwrap();
        let pref_scale = client.receive().unwrap();
        assert_eq!((pref_scale.sender_id, pref_scale.opcode), (8, 2));
        assert_eq!(Reader::new(&pref_scale.body).int().unwrap(), 2);
        let pref_transform = client.receive().unwrap();
        assert_eq!((pref_transform.sender_id, pref_transform.opcode), (8, 3));

        // Attach wp_viewport (9) and wp_fractional_scale_v1 (10) -> expects preferred_scale(150).
        client
            .send(6, 1, Arguments::new().new_id(9).object(8))
            .unwrap();
        client
            .send(7, 1, Arguments::new().new_id(10).object(8))
            .unwrap();
        let fs_msg = client.receive().unwrap();
        assert_eq!((fs_msg.sender_id, fs_msg.opcode), (10, 0));
        assert_eq!(Reader::new(&fs_msg.body).uint().unwrap(), 150);

        // Commit a 25x15 HiDPI SHM buffer with viewport destination 20x12 (1.25x):
        // compositor must keep full 25x15 physical pixels while logical size is 20x12.
        let mut file = memfd().unwrap();
        let bytes = vec![0xaa_u8; 25 * 15 * 4];
        file.write_all(&bytes).unwrap();
        client
            .send_fd(
                4,
                0,
                Arguments::new().new_id(11).int(bytes.len() as i32),
                file.as_fd(),
            )
            .unwrap();
        client
            .send(
                11,
                0,
                Arguments::new()
                    .new_id(12)
                    .int(0)
                    .int(25)
                    .int(15)
                    .int(25 * 4)
                    .uint(0),
            )
            .unwrap();
        client.send(9, 2, Arguments::new().int(20).int(12)).unwrap();
        client
            .send(8, 1, Arguments::new().object(12).int(0).int(0))
            .unwrap();
        client.send(8, 6, Arguments::new()).unwrap();
        // Sync to ensure commit processed.
        client.send(1, 0, Arguments::new().new_id(13)).unwrap();
        loop {
            let msg = client.receive().unwrap();
            if msg.sender_id == 13 && msg.opcode == 0 {
                break;
            }
        }
        {
            let snaps = surfaces.lock().unwrap();
            assert_eq!(snaps.len(), 1);
            assert_eq!((snaps[0].width, snaps[0].height), (20, 12));
            assert_eq!(snaps[0].buffer_size, (25, 15));
            assert_eq!(snaps[0].pixels.len(), 25 * 15);
        }

        // Live-update scale to 150% (180) and verify wp_fractional_scale_v1 receives 180.
        output_size.store((1707u64 << 32) | 960, Ordering::Release);
        output_scale_120.store(180, Ordering::Release);
        bell.ring_clients();
        client.send(1, 0, Arguments::new().new_id(14)).unwrap();
        let mut got_fs_180 = false;
        let mut got_pref_2 = false;
        let mut got_sync = false;
        while !(got_fs_180 && got_pref_2 && got_sync) {
            let msg = client.receive().unwrap();
            if msg.sender_id == 10 && msg.opcode == 0 {
                assert_eq!(Reader::new(&msg.body).uint().unwrap(), 180);
                got_fs_180 = true;
            } else if msg.sender_id == 8 && msg.opcode == 2 {
                assert_eq!(Reader::new(&msg.body).int().unwrap(), 2);
                got_pref_2 = true;
            } else if msg.sender_id == 14 && msg.opcode == 0 {
                got_sync = true;
            }
        }
        assert!(
            got_fs_180,
            "expected wp_fractional_scale_v1.preferred_scale(180)"
        );
        assert!(got_pref_2, "expected wl_surface.preferred_buffer_scale(2)");

        drop(client);
        let _ = thread.join();
    }

    /// Runs a client against `serve_client` with or without GPU buffer
    /// sharing, returning the connection, its globals, and the shared state.
    /// A test client and the server state it talks to.
    type ColorClient = (
        Connection,
        HashMap<String, u32>,
        Arc<Mutex<Vec<SurfaceSnapshot>>>,
        GpuShared,
        Arc<Bell>,
        JoinHandle<io::Result<()>>,
    );

    fn color_client(gpu_renderer: bool) -> ColorClient {
        let (server_stream, client_stream) = UnixStream::pair().unwrap();
        let surfaces = Arc::new(Mutex::new(Vec::new()));
        let bell = Arc::new(Bell::default());
        let gpu = GpuShared::default();
        if gpu_renderer {
            *gpu.dmabuf.lock().unwrap() = Some(Arc::new(DmabufSupport {
                main_device: 0,
                formats: vec![(crystal_sys::gpu::Format::Argb8888.fourcc(), 0)],
                scanout: Vec::new(),
                table: memfd().unwrap(),
                syncobj: None,
            }));
        }
        let shared = ClientShared {
            bell: Arc::clone(&bell),
            surfaces: Arc::clone(&surfaces),
            presentation: Arc::new(AtomicU64::new(0)),
            presented_at: Arc::new(AtomicU64::new(0)),
            keymap: Arc::new(Mutex::new(None)),
            output_size: Arc::new(AtomicU64::new((64u64 << 32) | 64)),
            physical_output_size: Arc::new(AtomicU64::new((64u64 << 32) | 64)),
            output_scale_120: Arc::new(AtomicU32::new(120)),
            input: Arc::new(Mutex::new(InputHub::default())),
            clipboard: Arc::new(Mutex::new(ClipboardHub::default())),
            theme: Arc::default(),
            gpu: gpu.clone(),
            a11y: Arc::default(),
        };
        let thread = std::thread::spawn(move || serve_client(server_stream, 7, false, shared));
        let mut client = Connection::from_stream(client_stream).unwrap();
        client.send(1, 1, Arguments::new().new_id(2)).unwrap();
        let mut globals = HashMap::new();
        for _ in 0..PUBLIC_GLOBALS + usize::from(gpu_renderer) {
            let msg = client.receive().unwrap();
            let mut r = Reader::new(&msg.body);
            let name = r.uint().unwrap();
            globals.insert(r.string().unwrap().to_owned(), name);
        }
        (client, globals, surfaces, gpu, bell, thread)
    }

    fn color_bind(
        client: &mut Connection,
        globals: &HashMap<String, u32>,
        iface: &str,
        version: u32,
        id: u32,
    ) {
        client
            .send(
                2,
                0,
                Arguments::new()
                    .uint(globals[iface])
                    .string(iface)
                    .uint(version)
                    .uint(id),
            )
            .unwrap();
    }

    /// The manager's capability events, up to `done`.
    fn color_capabilities(client: &mut Connection, id: u32) -> (Vec<u32>, Vec<u32>, Vec<u32>) {
        let (mut features, mut tfs, mut primaries) = (Vec::new(), Vec::new(), Vec::new());
        loop {
            let msg = client.receive().unwrap();
            assert_eq!(msg.sender_id, id);
            let value = || Reader::new(&msg.body).uint().unwrap();
            match msg.opcode {
                0 => assert_eq!(value(), 0, "only the perceptual intent"),
                1 => features.push(value()),
                2 => tfs.push(value()),
                3 => primaries.push(value()),
                4 => return (features, tfs, primaries),
                other => panic!("unexpected wp_color_manager_v1 event {other}"),
            }
        }
    }

    fn color_sync(client: &mut Connection, callback: u32) -> Vec<Message> {
        client
            .send(1, 0, Arguments::new().new_id(callback))
            .unwrap();
        let mut events = Vec::new();
        loop {
            let msg = client.receive().unwrap();
            if msg.sender_id == callback && msg.opcode == 0 {
                return events;
            }
            events.push(msg);
        }
    }

    /// The previous request was a protocol error: the server hangs up
    /// before answering a sync.
    fn color_disconnected(client: &mut Connection, callback: u32) {
        let _ = client.send(1, 0, Arguments::new().new_id(callback));
        while let Ok(msg) = client.receive() {
            assert!(
                !(msg.sender_id == callback && msg.opcode == 0),
                "the server accepted an invalid request"
            );
        }
    }

    #[test]
    fn color_management_describes_the_output_and_hdr_surfaces() {
        let (mut client, globals, surfaces, gpu, bell, thread) = color_client(true);
        assert!(globals.contains_key("wp_color_manager_v1"));
        color_bind(&mut client, &globals, "wp_color_manager_v1", 1, 3);
        let (features, tfs, primaries) = color_capabilities(&mut client, 3);
        assert_eq!(features, vec![1, 4, 5]);
        assert_eq!(tfs, vec![9, 2, 1, 5, 11]);
        assert_eq!(primaries, vec![1, 6, 9]);
        color_bind(&mut client, &globals, "wl_compositor", 6, 4);
        color_bind(&mut client, &globals, "wl_output", 4, 5);
        color_bind(&mut client, &globals, "wl_shm", 1, 6);
        client.send(4, 0, Arguments::new().new_id(7)).unwrap();
        color_sync(&mut client, 100);

        // The SDR output: sRGB, with information.
        client
            .send(3, 1, Arguments::new().new_id(8).object(5))
            .unwrap();
        client.send(8, 1, Arguments::new().new_id(9)).unwrap();
        let events = color_sync(&mut client, 101);
        let ready = events.iter().find(|m| m.sender_id == 9).unwrap();
        assert_eq!(ready.opcode, 1);
        let sdr_identity = Reader::new(&ready.body).uint().unwrap();
        assert_ne!(sdr_identity, 0);
        client.send(9, 1, Arguments::new().new_id(10)).unwrap();
        let info = color_sync(&mut client, 102);
        let info: Vec<_> = info.iter().filter(|m| m.sender_id == 10).collect();
        assert_eq!(info.last().unwrap().opcode, 0, "info ends with done");
        let tf = info.iter().find(|m| m.opcode == 5).unwrap();
        assert_eq!(Reader::new(&tf.body).uint().unwrap(), 9);

        // A BT.2100 PQ surface description, committed with a buffer.
        client.send(3, 5, Arguments::new().new_id(11)).unwrap();
        client.send(11, 1, Arguments::new().uint(11)).unwrap();
        client.send(11, 3, Arguments::new().uint(6)).unwrap();
        client.send(11, 8, Arguments::new().uint(4000)).unwrap();
        client.send(11, 0, Arguments::new().new_id(12)).unwrap();
        client
            .send(3, 2, Arguments::new().new_id(13).object(7))
            .unwrap();
        client
            .send(13, 1, Arguments::new().object(12).uint(0))
            .unwrap();
        let mut file = memfd().unwrap();
        file.write_all(&[0x80; 4 * 4]).unwrap();
        client
            .send_fd(6, 0, Arguments::new().new_id(14).int(16), file.as_fd())
            .unwrap();
        client
            .send(
                14,
                0,
                Arguments::new()
                    .new_id(15)
                    .int(0)
                    .int(2)
                    .int(2)
                    .int(8)
                    .uint(0),
            )
            .unwrap();
        client
            .send(7, 1, Arguments::new().object(15).int(0).int(0))
            .unwrap();
        client.send(7, 6, Arguments::new()).unwrap();
        let events = color_sync(&mut client, 103);
        assert!(events.iter().any(|m| m.sender_id == 12 && m.opcode == 1));
        assert_eq!(
            surfaces.lock().unwrap()[0].color,
            Some(crate::desktop::SurfaceColor {
                transfer: crate::desktop::Transfer::Pq,
                primaries: crate::desktop::ColorPrimaries::Bt2020,
                max_nits: 4000,
            })
        );

        // The output turns HDR: outputs and feedback hear of it.
        client
            .send(3, 3, Arguments::new().new_id(16).object(7))
            .unwrap();
        color_sync(&mut client, 108);
        *gpu.color.lock().unwrap() = (
            1,
            OutputDescription {
                hdr: true,
                max_nits: Some(800),
                ..OutputDescription::default()
            },
        );
        bell.ring_clients();
        // The client thread notices the bell on its own schedule.
        let mut events = Vec::new();
        for callback in 200..250 {
            events.extend(color_sync(&mut client, callback));
            if events.iter().any(|m| m.sender_id == 16) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(events.iter().any(|m| m.sender_id == 8 && m.opcode == 0));
        assert!(events.iter().any(|m| m.sender_id == 5 && m.opcode == 2));
        let preferred = events.iter().find(|m| m.sender_id == 16).unwrap();
        assert_ne!(Reader::new(&preferred.body).uint().unwrap(), sdr_identity);
        client.send(16, 1, Arguments::new().new_id(17)).unwrap();
        client.send(17, 1, Arguments::new().new_id(18)).unwrap();
        let info = color_sync(&mut client, 105);
        let tf = info
            .iter()
            .find(|m| m.sender_id == 18 && m.opcode == 5)
            .unwrap();
        assert_eq!(Reader::new(&tf.body).uint().unwrap(), 11);

        // Unsetting goes back to sRGB at the next commit.
        client.send(13, 2, Arguments::new()).unwrap();
        client.send(7, 6, Arguments::new()).unwrap();
        color_sync(&mut client, 106);
        assert_eq!(surfaces.lock().unwrap()[0].color, None);

        // Client-made descriptions carry no information.
        client.send(12, 1, Arguments::new().new_id(19)).unwrap();
        color_disconnected(&mut client, 107);
        drop(client);
        let _ = thread.join();
    }

    #[test]
    fn software_rendering_offers_only_srgb_color_management() {
        let (mut client, globals, _, _, _, thread) = color_client(false);
        color_bind(&mut client, &globals, "wp_color_manager_v1", 1, 3);
        let (_, tfs, primaries) = color_capabilities(&mut client, 3);
        assert_eq!(tfs, vec![9, 2]);
        assert_eq!(primaries, vec![1]);
        client.send(3, 5, Arguments::new().new_id(4)).unwrap();
        client.send(4, 1, Arguments::new().uint(11)).unwrap();
        // PQ is an invalid_tf without the GPU renderer.
        color_disconnected(&mut client, 5);
        drop(client);
        let _ = thread.join();
    }
}
