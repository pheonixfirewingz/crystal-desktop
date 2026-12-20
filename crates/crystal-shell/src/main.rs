//! Trusted Crystal desktop shell (`plan/ui_design_spec.md`): wallpaper,
//! taskbar, Start, Quick Settings, menus, the notification banner, and the
//! notification centre.
//!
//! The shell is one `crystal_ui::App` on the crystal-ui run loop: one poll
//! set (compositor socket, config inotify, kernel uevents, PulseAudio
//! subscription, the D-Bus notification waker, child exit notifiers) and
//! one retained widget tree per surface. The timers are the clock's minute
//! boundary and the banner's deadline, plus animation frames while a
//! popover or the banner moves.

use crystal_ui::apps;
use xdg_desktop_portal_crystal as portal;
mod calendar;
mod clipboard;
mod crash;
mod geo_agent;
mod location;
mod media;
mod menu;
mod notify;
mod notify_service;
mod osd;
mod polkit;
mod quick;
mod radios;
mod recent;
mod search;
mod session_end;
mod start;
mod status;
mod taskbar;
mod theme_export;
mod tray;
mod usage;
use crystal_ui::runner::{self, Launch};
use crystal_ui::wallpaper;

use apps::AppEntry;
use crystal_config::{ConfigStore, ConfigWatcher, QuickSettings};
use crystal_renderer::Theme;
use crystal_sys::fd::{AsFd, OwnedFd, RawFd};
use crystal_ui::anim::{BANNER_IN_DURATION, BANNER_OUT_DURATION, MotionPolicy, POPOVER_DURATION};
use crystal_ui::appicon::IconFile;
use crystal_ui::event::{Key, KeyEvent, PointerButton};
use crystal_ui::geom::{Point, Size};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    CONTEXT_MENU_MIN_WIDTH, MenuAnchor, MenuEvent, MenuResult, MenuSpec, MenuState,
};
use crystal_ui::{
    App, Fit, Redraw, RunOptions, Source, SourceSet, SurfaceId, SurfaceRoleSpec, SurfaceSpec,
    UpdateCx, ViewCx, WireArg,
};
use notify::{Banner, Notification, Notifications};
use status::Status;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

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
    /// Which accessibility consumers read windows (I8 reading indicator).
    pub const SHELL_EVT_A11Y_READING: u16 = 10;
    pub const SHELL_EVT_SHORTCUT_TRIGGERED: u16 = 11;
    pub const SHELL_EVT_SYSTEM_BELL: u16 = 12;
    pub const SHELL_EVT_WINDOW_FLAGS: u16 = 13;
    pub const SHELL_EVT_LOCK_SHOWN: u16 = 14;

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
        (SHELL_EVT_LOCK_SHOWN, "lock_shown"),
    ];

    /// `open_panel` / `set_active_panel` panel numbers.
    pub const PANEL_START: u32 = 0;
    pub const PANEL_START_SEARCH: u32 = 1;
    pub const PANEL_QUICK_SETTINGS: u32 = 2;
    pub const PANEL_NOTIFICATION_CENTRE: u32 = 3;
    pub const PANEL_SWITCHER: u32 = 4;
    pub const PANEL_CLOSE: u32 = 5;
    pub const PANEL_MENU: u32 = 6;
    pub const PANEL_USAGE: u32 = 7;
    pub const PANEL_CLIPBOARD: u32 = 8;
    pub const PANEL_MODAL: u32 = 9;

    /// `state.layout` modes.
    pub const LAYOUT_TILING: u32 = 0;
    pub const LAYOUT_FLOATING: u32 = 1;

    /// `state.phone` modes.
    pub const PHONE_OFF: u32 = 0;
    pub const PHONE_APP: u32 = 1;
    pub const PHONE_HOME: u32 = 2;

    /// `crystal_shell_v1` surface roles.
    pub const ROLE_WALLPAPER: u32 = 0;
    pub const ROLE_PANEL: u32 = 2;
    pub const ROLE_OVERLAY: u32 = 3;
    pub const ROLE_NOTIFICATION: u32 = 4;
    pub const ROLE_POPOVER: u32 = 5;

    /// `reserve_edge` edges.
    pub const EDGE_BOTTOM: u32 = 3;

    pub const CRYSTAL_THEME_VERSION: u32 = 2;
    pub const THEME_REQ_DESTROY: u16 = 0;
    pub const THEME_EVT_TOKENS: u16 = 0;
    pub const THEME_EVT_SURFACE_TOKENS: u16 = 1;
    pub const THEME_EVT_LAYOUT: u16 = 2;
    pub const THEME_REQUESTS: &[(u16, &str)] = &[(THEME_REQ_DESTROY, "destroy")];
    pub const THEME_EVENTS: &[(u16, &str)] = &[
        (THEME_EVT_TOKENS, "tokens"),
        (THEME_EVT_SURFACE_TOKENS, "surface_tokens"),
        (THEME_EVT_LAYOUT, "layout"),
    ];
}

/// Shell surfaces. The taskbar is the run loop's primary surface.
pub const TASKBAR: SurfaceId = SurfaceId::PRIMARY;
/// Most app logos kept (48×48 ARGB, 9 KiB each).
const MAX_LOGOS: usize = 128;
/// Start loads logos for at most this many apps while open; closing Start frees them.
const MAX_START_LOGOS: usize = 96;
pub const WALLPAPER: SurfaceId = SurfaceId(1);
pub const START: SurfaceId = SurfaceId(2);
pub const QUICK: SurfaceId = SurfaceId(3);
pub const MENU: SurfaceId = SurfaceId(4);
pub const BANNER: SurfaceId = SurfaceId(5);
pub const CENTRE: SurfaceId = SurfaceId(6);
pub const STATUS_STRIP: SurfaceId = SurfaceId(7);
pub const USAGE: SurfaceId = SurfaceId(8);
pub const CLIPBOARD: SurfaceId = SurfaceId(9);
/// The level OSD for volume, microphone, and brightness keys.
pub const OSD: SurfaceId = SurfaceId(10);
/// Shared modal overlay surface for Polkit authentication and XDG portal dialogs.
pub const MODAL: SurfaceId = SurfaceId(11);

/// Transparent margin around floating glass for its drop shadow (offset
/// 0/12, blur 32, spread −8): 24px at the sides, 12px above, 36px below.
pub const SHADOW_SIDE: i32 = 24;
pub const SHADOW_TOP: i32 = 12;
pub const SHADOW_BOTTOM: i32 = 36;
/// Taskbar surface height: the 48px bar 8px above the bottom edge, plus
/// room above it for the bar's shadow.
pub const TASKBAR_SURFACE_HEIGHT: u32 = 72;
/// Phone dock surface height: the 56px dock 8px above the bottom edge, plus
/// room above it for the dock's shadow.
pub const PHONE_TASKBAR_SURFACE_HEIGHT: u32 = 80;
/// Phone dock slide animation duration.
const DOCK_DURATION: Duration = Duration::from_millis(Theme::ANIMATION_DOCK_MS);
/// Popovers rise this far while they fade in.
const POPOVER_RISE: f32 = 8.0;
/// The usage panel's glass width (`plan/tray_widgets_design_spec.md`).
const USAGE_WIDTH: u32 = 320;
/// Live refresh interval while the usage panel is open.
const USAGE_REFRESH: Duration = Duration::from_secs(2);
/// Cooldown before re-arming kernel uevents after a power or backlight event:
/// coalesces bursts (including AC-before-battery EC lag) without stalling for
/// a full minute.
const UEVENT_COOLDOWN: Duration = Duration::from_secs(2);
/// A power uevent this soon after the previous one marks a chatty battery
/// driver (some report every few seconds): uevents then stay disarmed until
/// the minute, so it costs at most one extra wakeup a minute.
const UEVENT_CHATTY: Duration = Duration::from_secs(90);

/// Below this charge, discharging, the battery warning shows once.
const LOW_BATTERY_PERCENT: u8 = 30;
/// Charging to this level turns Power saver back off.
const AUTO_SAVER_OFF_PERCENT: u8 = 80;
/// At this charge, discharging, the session shuts down safely after
/// [`CRITICAL_SHUTDOWN_GRACE`].
const CRITICAL_BATTERY_PERCENT: u8 = 10;
const CRITICAL_SHUTDOWN_GRACE: Duration = Duration::from_secs(30);

/// Most windows, and window icons, the shell tracks.
const MAX_WINDOWS: usize = 512;
const MAX_WINDOW_ICONS: usize = 512;
/// Clipboard history entries kept; the compositor sends at most 25.
const MAX_CLIPBOARD_ITEMS: usize = 64;
/// evdev `KEY_V`: Ctrl+V pastes into the shell's text fields.
const KEY_V: u32 = 47;
/// `org.freedesktop.Notifications` `NotificationClosed` reasons.
const CLOSED_EXPIRED: u32 = 1;
const CLOSED_DISMISSED: u32 = 2;
/// `org.freedesktop.impl.portal.Background` app states.
const APP_RUNNING: u32 = 1;
const APP_ACTIVE: u32 = 2;

const SOURCE_CONFIG: u32 = 1;
const SOURCE_UEVENT: u32 = 2;
const SOURCE_PULSE: u32 = 3;
const SOURCE_NOTIFY: u32 = 4;
const SOURCE_RADIOS: u32 = 5;
const SOURCE_ROUTE: u32 = 6;
const SOURCE_TRAY: u32 = 7;
const SOURCE_SEARCH: u32 = 8;
const SOURCE_APPS: u32 = 9;
const SOURCE_POLKIT: u32 = 10;
const SOURCE_PORTAL: u32 = 11;
const SOURCE_LOCATION: u32 = 12;
const SOURCE_GEO_AGENT: u32 = 13;
const SOURCE_CRASH: u32 = 14;
const SOURCE_CRASH_REPORT: u32 = 15;
const SOURCE_MEDIA: u32 = 16;
const SOURCE_TODAY: u32 = 17;
const SOURCE_CHILD: u32 = 100;
/// Children whose exit wakes the shell; more are reaped on the minute.
/// Kept at 12 so the shell's fixed sources (17) plus watched children stay
/// within `MAX_FDS - 3 = 29`.
const MAX_WATCHED_CHILDREN: usize = 12;

/// Window layout mode (`crystal_shell_v1`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layout {
    #[default]
    Tiling,
    Floating,
}

impl Layout {
    pub const fn from_wire(value: u32) -> Self {
        if value == protocol::LAYOUT_FLOATING {
            Self::Floating
        } else {
            Self::Tiling
        }
    }

    pub const fn wire(self) -> u32 {
        match self {
            Self::Tiling => protocol::LAYOUT_TILING,
            Self::Floating => protocol::LAYOUT_FLOATING,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Tiling => "Tiling",
            Self::Floating => "Floating",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "Tiling" => Some(Self::Tiling),
            "Floating" => Some(Self::Floating),
            _ => None,
        }
    }

    pub const fn toggled(self) -> Self {
        match self {
            Self::Tiling => Self::Floating,
            Self::Floating => Self::Tiling,
        }
    }
}

/// Compact phone mode reported by `crystal_shell_v1.state`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PhoneMode {
    #[default]
    Off,
    App,
    Home,
}

impl PhoneMode {
    pub const fn from_wire(value: u32) -> Self {
        match value {
            protocol::PHONE_APP => Self::App,
            protocol::PHONE_HOME => Self::Home,
            _ => Self::Off,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub client: u64,
    pub surface: u32,
    pub workspace: u32,
    pub minimized: bool,
    pub title: String,
    pub app_id: String,
    pub floating: bool,
    pub maximized: bool,
    pub fullscreen: bool,
    pub pid: u32,
}

impl Window {
    pub fn id(&self) -> (u64, u32) {
        (self.client, self.surface)
    }
}

/// Quick Settings toggles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toggle {
    Wifi,
    Bluetooth,
    /// The last VPN used, or the only one.
    Vpn,
    Hotspot,
    DoNotDisturb,
    PowerSaver,
    BlockSleep,
}

/// Power menu entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    Lock,
    Sleep,
    /// Ends the Crystal session and returns to the login screen.
    LogOut,
    /// Locks this session and shows the login screen on another VT, so
    /// someone else can log in (Crystal's login manager only).
    SwitchUser,
    Restart,
    ShutDown,
}

#[derive(Clone, Debug)]
pub enum Msg {
    Workspace(u32),
    WorkspaceStep(i32),
    ToggleLayout,
    OpenOverview,
    ShowDesktop,
    StartButton,
    TaskbarApp(String),
    TaskbarNew(String),
    TaskbarMenu(String),
    /// Primary press on a pinned taskbar app (may start a reorder drag).
    TaskbarPress(String),
    /// Press point inside the pressed pinned app.
    TaskbarPointerDown(Point),
    /// Drag motion inside the dragged pinned app.
    TaskbarDragMove(Point),
    /// Release of a pinned-app press.
    TaskbarDragEnd(Point),
    TrayActivate(String),
    TraySecondary(String),
    TrayMenu(String),
    StatusButton,
    UsageButton,
    ClockButton,
    Run(start::Item),
    StartAllApps(bool),
    StartAppMenu(String),
    StartPower,
    Toggle(Toggle),
    Brightness(f32),
    BrightnessDone,
    Volume(f32),
    VolumeDone,
    Layout(Layout),
    OpenSettings,
    QuickPower,
    Menu(MenuEvent),
    /// Banner: click, ✕, swipe `(dx, dy)`, pointer over (`true`) or off.
    BannerOpen,
    BannerDismiss,
    BannerSwipe(f32, f32),
    BannerHover(bool),
    /// Centre cards by notification id.
    CardOpen(u32),
    CardDismiss(u32),
    CardHover(u32),
    CardUnhover(u32),
    /// Centre groups by app.
    Expand(String),
    Collapse(String),
    ClearApp(String),
    ClearAll,
    /// Switches between the centre's Notifications and Today tabs.
    CentreTab(notify::CentreTab),
    /// Steps the Today calendar's displayed month.
    MonthStep(calendar::MonthStep),
    /// Starts a timer of so many minutes, or cancels it.
    Timer(Option<u32>),
    /// Turns the alarm on or off (`None`) or moves it by minutes.
    Alarm(Option<i32>),
    /// The end-session dialog's buttons.
    EndSession(session_end::EndMsg),
    /// A playback command for the current media player.
    Media(media::Command),
    /// A notification's action button, by index into its actions.
    NotificationAction(u32, usize),
    /// Starts an inline reply to a notification; sends the typed reply.
    ReplyStart(u32),
    ReplySend,
    /// Clipboard history actions (`Super+V`).
    ClipboardPaste(u64),
    ClipboardPin(u64, bool),
    ClipboardDelete(u64),
    ClipboardClear,
    Polkit(polkit::PolkitMsg),
    PortalDialog(portal::PortalDialogMsg),
}

impl From<polkit::PolkitMsg> for Msg {
    fn from(msg: polkit::PolkitMsg) -> Self {
        Self::Polkit(msg)
    }
}

impl From<portal::PortalDialogMsg> for Msg {
    fn from(msg: portal::PortalDialogMsg) -> Self {
        Self::PortalDialog(msg)
    }
}

impl From<crystal_ui::widgets::FileChooserMsg> for Msg {
    fn from(msg: crystal_ui::widgets::FileChooserMsg) -> Self {
        Self::PortalDialog(portal::PortalDialogMsg::File(msg))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Start,
    Quick,
    /// The notification centre.
    Centre,
    /// CPU and memory, with the apps using the most.
    Usage,
    /// Windows 11-style clipboard history (`Super+V`).
    Clipboard,
}

const PANELS: [Panel; 5] = [
    Panel::Start,
    Panel::Quick,
    Panel::Centre,
    Panel::Usage,
    Panel::Clipboard,
];

/// A popover surface's fade (opacity 0–1) and the 8px rise that goes with it.
#[derive(Clone, Copy, Debug)]
struct Fade {
    from: f32,
    to: f32,
    started: Instant,
    duration: Duration,
}

impl Fade {
    fn settled(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            started: Instant::now(),
            duration: Duration::ZERO,
        }
    }

    fn value(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return self.to;
        }
        let t = (now.saturating_duration_since(self.started).as_secs_f32()
            / self.duration.as_secs_f32())
        .clamp(0.0, 1.0);
        self.from + (self.to - self.from) * crystal_ui::anim::spec_ease_out(t)
    }

    fn running(&self, now: Instant) -> bool {
        !self.duration.is_zero() && now.saturating_duration_since(self.started) < self.duration
    }

    fn retarget(&mut self, to: f32, now: Instant, duration: Duration) {
        self.from = self.value(now);
        self.to = to;
        self.started = now;
        self.duration = duration;
    }
}

/// One popover surface (Start or Quick Settings) and its motion.
struct Popover {
    id: SurfaceId,
    open: bool,
    mapped: bool,
    fade: Fade,
}

impl Popover {
    fn new(id: SurfaceId) -> Self {
        Self {
            id,
            open: false,
            mapped: false,
            fade: Fade::settled(0.0),
        }
    }
}

/// Watches XDG and Flatpak `.desktop` directories on a single inotify fd so
/// apps installed or removed in Bazaar appear/disappear immediately with zero
/// idle wakeups.
struct AppWatcher {
    watcher: crystal_sys::watch::DirectoryWatcher,
    watched: Vec<std::path::PathBuf>,
}

impl AppWatcher {
    fn open() -> Option<Self> {
        let watcher = crystal_sys::watch::DirectoryWatcher::empty().ok()?;
        let mut this = Self {
            watcher,
            watched: Vec::new(),
        };
        this.sync();
        Some(this)
    }

    fn sync(&mut self) {
        for dir in apps::application_directories() {
            // Watch the directory itself when present, otherwise its nearest
            // existing ancestor so a first-time Flatpak install creates a wake.
            let mut target = dir.as_path();
            while !target.is_dir() {
                match target.parent() {
                    Some(parent) if parent != target => target = parent,
                    _ => break,
                }
            }
            if target.is_dir()
                && !self.watched.iter().any(|p| p == target)
                && self.watcher.add(target).is_ok()
            {
                self.watched.push(target.to_path_buf());
            }
        }
    }

    fn changed(&mut self) -> std::io::Result<bool> {
        let dirty = self.watcher.changed()?;
        if dirty {
            self.sync();
        }
        Ok(dirty)
    }
}

impl AsFd for AppWatcher {
    fn as_fd(&self) -> crystal_sys::fd::BorrowedFd<'_> {
        self.watcher.as_fd()
    }
}

pub struct Shell {
    /// XDG Desktop Portal backend (Settings, FileChooser, OpenURI, Notification,
    /// Inhibit, GlobalShortcuts, Screenshot, ScreenCast).
    portal: Option<portal::Portal>,
    /// The end-session dialog, while something blocks logging out,
    /// restarting, or shutting down.
    end_session: Option<session_end::EndSession>,
    /// The Today view's calendar, agenda, weather, and timer.
    pub today: Option<calendar::Today>,
    /// The day the alarm last rang (days since the epoch).
    alarm_rang: Option<i64>,
    /// MPRIS players (`None` without a session bus, and in goldens).
    pub media: Option<media::Media>,
    /// Graphical Polkit authentication agent (`org.freedesktop.PolicyKit1`).
    polkit: Option<polkit::PolkitAgent>,
    /// Active Polkit authentication modal (takes priority over portal dialogs).
    polkit_modal: Option<polkit::PolkitModal>,
    /// Active portal modal dialog (FileChooser, capture confirmation, ...).
    portal_dialog: Option<portal::PortalDialog>,
    /// Whether `MODAL` overlay surface is currently open.
    modal_mapped: bool,
    /// Mapping from portal `(app_id, notification_id)` to Crystal notification id.
    portal_notif_ids: HashMap<(String, String), u32>,
    next_portal_notif_id: u32,
    /// The last theme the compositor sent, and the look exported from it.
    theme_tokens: Option<crystal_renderer::Tokens>,
    exported_look: Option<theme_export::Look>,
    config: ConfigStore,
    config_watcher: ConfigWatcher,
    apps_watcher: Option<AppWatcher>,
    config_error: Option<String>,
    applied_quick: QuickSettings,
    /// The variables handed to children and the session, once set.
    applied_environment: Option<Vec<(&'static str, Option<String>)>>,
    deterministic: bool,
    animations_env: bool,
    system_session: bool,
    pub apps: Vec<AppEntry>,
    pub windows: Vec<Window>,
    /// `crystal_shell_v1.a11y_reading` kinds: bit 0 screen reader, bit 1
    /// agent. Nonzero while a consumer reads windows; the taskbar shows the
    /// reading indicator (`taskbar::reading_indicator`).
    pub a11y_reading: u32,
    /// App logos by taskbar key, loaded once when a window of the app
    /// first appears (`None`: the app has no PNG logo). Bounded by
    /// [`MAX_LOGOS`].
    pub logos: HashMap<String, Option<crystal_ui::appicon::AppLogo>>,
    /// The icon files `logos` were loaded from, where they came from one.
    logo_files: HashMap<String, IconFile>,
    /// Icons windows set for themselves (`xdg_toplevel_icon_v1`), shown
    /// for apps without a logo. Only open windows keep one.
    pub window_icons: HashMap<(u64, u32), crystal_ui::appicon::AppLogo>,
    /// Per-window placement flags (bit 0 = always_on_top, bit 1 = pip).
    pub window_flags: HashMap<(u64, u32), u32>,
    /// Launch origin (AppImage, AppDir, Flatpak ID, executable) cached per
    /// client PID so running non-desktop apps can be pinned and keep logos.
    pub process_origins: HashMap<u32, crystal_sys::process::ProcessOrigin>,
    pub focus: (u64, u32),
    pub workspace: u32,
    pub occupancy: u16,
    pub layout: Layout,
    pub phone: PhoneMode,
    phone_initialized: bool,
    status_strip_mapped: bool,
    dock_fade: Fade,
    dock_y: Option<i32>,
    pub output: (u32, u32),
    pub status: Status,
    /// NetworkManager, BlueZ, and logind on the system bus.
    radios: Option<radios::Radios>,
    /// GeoClue lookups for the automatic time zone and Night Light.
    locator: location::Locator,
    /// Third-party system tray apps (`org.kde.StatusNotifierWatcher`) on the session bus.
    pub tray: Option<tray::Tray>,
    route_status: Option<crystal_sys::route::Monitor>,
    uevents: Option<crystal_sys::uevent::UeventSocket>,
    /// When `Some`, uevents are temporarily disarmed until this deadline to
    /// coalesce bursts (such as AC-before-battery EC lag) and re-read sysfs.
    uevents_rearm_at: Option<Instant>,
    /// When the last power-supply uevent arrived (chatty-driver detection).
    last_power_uevent: Option<Instant>,
    pulse: Option<crystal_ui::pulse::Subscription>,
    /// A press on a pinned taskbar app that may become a reorder drag.
    pub taskbar_drag: Option<taskbar::Drag>,
    /// A reorder drag just ended: the click the release sends is not a launch.
    swallow_taskbar_click: bool,
    /// Taskbar apps sliding to new slots (centre-group x), by key.
    pub taskbar_slides: HashMap<String, crystal_ui::anim::Tween>,
    /// Slider values while dragged (shown instead of the hardware value).
    pub dragging_brightness: Option<u8>,
    pub dragging_volume: Option<u8>,
    start_popover: Popover,
    quick_popover: Popover,
    centre_popover: Popover,
    usage_popover: Popover,
    clipboard_popover: Popover,
    pub clipboard: clipboard::ClipboardState,
    pub usage: usage::Usage,
    pub start: start::StartState,
    pub menu: Option<MenuState<menu::Action>>,
    pub notifications: Notifications,
    /// The banner surface and its enter/exit motion (opacity 0–1).
    banner_mapped: bool,
    banner_fade: Fade,
    /// The level OSD while it shows, and its fade (opacity 0–1).
    pub osd: Option<osd::Osd>,
    osd_mapped: bool,
    osd_fade: Fade,
    /// Levels changed by keys, saved to the configuration once the OSD
    /// goes so a held key does not rewrite it on every step.
    unsaved_volume: Option<u8>,
    unsaved_brightness: Option<u8>,
    notification_rx: Option<Receiver<crystal_ui::dbus::NotificationEvent>>,
    notification_waker: Arc<crystal_sys::poll::Waker>,
    notification_filter: Arc<crystal_ui::dbus::NotificationFilter>,
    notification_service: Option<notify_service::Service>,
    /// Answers (actions, replies, closes) for the notification service.
    notification_outbox: Option<Arc<crystal_ui::dbus::NotificationOutbox>>,
    /// The notification history JSON last saved.
    history_saved: Option<String>,
    /// Whether the history is saved at all (off for goldens).
    save_history: bool,
    /// The lock screen's media and notification lines last sent.
    lock_info_sent: Option<(String, String)>,
    children: Vec<(std::process::Child, Option<OwnedFd>)>,
    /// Crashed apps from the core dump store, and Crystal crash reports.
    crashes: crash::Crashes,
    next_minute: Instant,
    /// Next popover animation frame, while one runs.
    next_frame: Option<Instant>,
    /// Next live sample for the taskbar usage tray and open usage panel.
    next_usage: Option<Instant>,
    /// Usage polling is paused while the display is off or another VT is active.
    usage_asleep: bool,
    wallpaper_applied: Option<(String, (u32, u32))>,
    scale: crystal_ui::geom::Scale,
    sent_panel: Option<(u32, bool)>,
    pending_open: Option<String>,
    pending_desktop_menu: bool,
    auto_saver_armed: bool,
    auto_saver_off_armed: bool,
    low_battery_armed: bool,
    critical_shutdown_at: Option<Instant>,
    critical_shutdown_triggered: bool,
}

/// The next instant the wall clock crosses a minute.
fn next_minute_boundary() -> Instant {
    let second = crystal_sys::time::local_time().map_or(0, |time| time.second.min(59));
    Instant::now() + Duration::from_secs(u64::from(60 - second))
}

/// A 64-bit id (client, clipboard item) on the wire: low half, high half.
fn u64_args(id: u64) -> [WireArg; 2] {
    [
        WireArg::Uint((id & u64::from(u32::MAX)) as u32),
        WireArg::Uint((id >> 32) as u32),
    ]
}

/// Reads a 64-bit id sent as [`u64_args`] writes it.
fn read_u64(reader: &mut crystal_wayland::Reader<'_>) -> std::io::Result<u64> {
    let low = reader.uint()?;
    let high = reader.uint()?;
    Ok(u64::from(low) | (u64::from(high) << 32))
}

fn window_args(client: u64, surface: u32) -> Vec<WireArg> {
    let mut args = u64_args(client).to_vec();
    args.push(WireArg::Uint(surface));
    args
}

impl Shell {
    pub fn quick(&self) -> &QuickSettings {
        &self.config.current().quick
    }

    pub fn compact(&self) -> bool {
        self.output.0 > 0 && (self.output.0 as f32) < crystal_ui::event::COMPACT_MAX_WIDTH
    }

    fn animations(&self) -> bool {
        self.animations_env && self.config.current().motion_enabled()
    }

    fn motion_policy(&self) -> MotionPolicy {
        MotionPolicy {
            animations: self.animations(),
            reduce_motion: false,
            power_saver: self.quick().power_saver,
        }
    }

    pub fn panel(&self) -> Option<Panel> {
        PANELS.into_iter().find(|&panel| self.popover(panel).open)
    }

    /// Unread count for the clock button's badge.
    pub fn unread(&self) -> u32 {
        self.notifications.unread
    }

    /// Shown brightness: the dragged value, the backlight, or the config.
    pub fn brightness(&self) -> u8 {
        self.dragging_brightness
            .or(self.status.brightness)
            .unwrap_or(self.quick().brightness)
    }

    /// Wi-Fi's switch as NetworkManager reports it, else the config.
    pub fn wifi_on(&self) -> bool {
        self.radios
            .as_ref()
            .and_then(radios::Radios::wifi_on)
            .unwrap_or(self.quick().wifi)
    }

    /// A VPN is up or coming up (the taskbar's shield).
    pub fn vpn_on(&self) -> bool {
        self.radios.as_ref().is_some_and(radios::Radios::vpn_on)
    }

    /// Connected Bluetooth devices with a battery: kind, name, percent.
    pub fn device_batteries(&self) -> Vec<(&'static str, String, u8)> {
        self.radios
            .as_ref()
            .map(|radios| {
                radios
                    .bluetooth
                    .batteries()
                    .into_iter()
                    .take(4)
                    .filter_map(|d| Some((d.kind(), d.label().to_owned(), d.battery?)))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Bluetooth's switch as BlueZ reports it; `None` when no adapter or
    /// bluetoothd is available (deterministic sessions use the config).
    pub fn bluetooth_on(&self) -> Option<bool> {
        match &self.radios {
            Some(radios) => radios.bluetooth_on(),
            None => Some(self.quick().bluetooth),
        }
    }

    /// Shown volume: the dragged value, the sink, or the config.
    pub fn volume(&self) -> u8 {
        self.dragging_volume
            .or(self.status.volume())
            .unwrap_or(self.quick().volume)
    }

    fn spawn(&mut self, app: &AppEntry, extra: &[&std::ffi::OsStr]) {
        self.track(apps::launch(app, extra), &app.name);
    }

    /// Keeps a started child so it is reaped.
    fn track(&mut self, child: std::io::Result<std::process::Child>, name: &str) {
        match child {
            Ok(child) => {
                let watched = self
                    .children
                    .iter()
                    .filter(|(_, notifier)| notifier.is_some())
                    .count();
                let notifier = (watched < MAX_WATCHED_CHILDREN)
                    .then(|| crystal_sys::process::exit_notifier(&child).ok())
                    .flatten();
                self.children.push((child, notifier));
            }
            Err(error) => eprintln!("crystal-shell: failed to launch {name}: {error}"),
        }
    }

    /// Starts a pinned program file through its runner. One that must be
    /// confirmed first opens in Lattice, which asks.
    fn run_program(&mut self, path: &str) {
        let path = std::path::Path::new(path);
        match runner::prepare(self.config.current(), path) {
            Ok(Some(Launch::Ready(mut command))) => {
                self.track(
                    crystal_sys::process::spawn(&mut command),
                    &path.display().to_string(),
                );
            }
            Ok(Some(Launch::Confirm(_))) => self.launch_id(
                "crystal.lattice",
                &[std::ffi::OsStr::new("--run"), path.as_os_str()],
            ),
            Ok(None) => eprintln!("crystal-shell: {} is not a program", path.display()),
            Err(error) => eprintln!("crystal-shell: cannot run {}: {error}", path.display()),
        }
    }

    fn launch_id(&mut self, id: &str, extra: &[&std::ffi::OsStr]) {
        if taskbar::is_program(id) {
            self.run_program(id);
            return;
        }
        if let Some(app_id) = taskbar::flatpak_id(id) {
            let mut command = std::process::Command::new("flatpak");
            command.arg("run").arg(app_id).args(extra);
            self.track(crystal_sys::process::spawn(&mut command), id);
            return;
        }
        if let Some(app) = self.apps.iter().find(|app| app.id == id).cloned() {
            self.spawn(&app, extra);
            return;
        }
        if taskbar::command_in_path(id) {
            let mut command = std::process::Command::new(id);
            command.args(extra);
            self.track(crystal_sys::process::spawn(&mut command), id);
        }
    }

    fn reap_children(&mut self) {
        // An error (already reaped) drops the child too, or its readable
        // exit descriptor would wake the loop forever.
        self.children
            .retain_mut(|(child, _)| matches!(child.try_wait(), Ok(None)));
    }

    fn save_quick(&mut self, change: impl FnOnce(&mut QuickSettings)) {
        let mut config = self.config.current().clone();
        change(&mut config.quick);
        if config != *self.config.current() {
            if let Err(error) = self.config.save(config) {
                eprintln!("crystal-shell: cannot save the configuration: {error}");
            }
            self.apply_wifi_from_config();
            self.apply_power_mode();
            self.applied_quick = self.config.current().quick;
        }
    }

    /// Switches the power mode with Power saver: through power-profiles-daemon
    /// or TuneD when one runs, else the firmware profile and CPU energy
    /// preference directly. The call runs on a short-lived thread so a slow
    /// daemon never stalls the shell.
    fn apply_power_mode(&self) {
        let on = self.quick().power_saver;
        if on == self.applied_quick.power_saver || self.deterministic {
            return;
        }
        follow_power_saver(on);
    }

    /// Switches the radios that another program (Refract, the CLI) changed
    /// in the configuration.
    fn apply_wifi_from_config(&mut self) {
        let quick = *self.quick();
        let applied = self.applied_quick;
        let Some(radios) = &mut self.radios else {
            return;
        };
        if quick.wifi != applied.wifi
            && radios.wifi_on() != Some(quick.wifi)
            && let Err(error) = radios.set_wifi(quick.wifi)
        {
            eprintln!("crystal-shell: failed to change Wi-Fi state: {error}");
        }
        if quick.bluetooth != applied.bluetooth
            && radios.bluetooth_on() != Some(quick.bluetooth)
            && let Err(error) = radios.set_bluetooth(quick.bluetooth)
        {
            eprintln!("crystal-shell: failed to change Bluetooth state: {error}");
        }
    }

    /// Follows radio changes made elsewhere (nmcli, rfkill, another
    /// session) so the config, and with it Refract, agrees with the services.
    fn mirror_radios(&mut self) {
        let Some(radios) = &self.radios else {
            return;
        };
        let wifi = radios.wifi_on();
        let bluetooth = radios.bluetooth_on();
        let quick = *self.quick();
        if wifi.is_some_and(|on| on != quick.wifi)
            || bluetooth.is_some_and(|on| on != quick.bluetooth)
        {
            self.save_quick(|quick| {
                quick.wifi = wifi.unwrap_or(quick.wifi);
                quick.bluetooth = bluetooth.unwrap_or(quick.bluetooth);
            });
        }
    }

    fn set_brightness(&mut self, percent: u8) {
        let result = match &mut self.radios {
            Some(radios) => radios.set_brightness(percent),
            None => status::set_brightness(percent),
        };
        if let Err(error) = result {
            eprintln!("crystal-shell: cannot set brightness: {error}");
        }
    }

    /// Applies volume and brightness that another program (Refract) wrote
    /// to the configuration.
    fn apply_quick_from_config(&mut self) {
        self.apply_wifi_from_config();
        self.apply_power_mode();
        let quick = *self.quick();
        if quick.volume != self.applied_quick.volume
            && let Some(sink) = self.status.sink.clone()
            && let Err(error) = crystal_ui::pulse::set_volume(&sink, u32::from(quick.volume))
        {
            eprintln!("crystal-shell: failed to change volume: {error}");
        }
        if quick.brightness != self.applied_quick.brightness
            && self.status.brightness != Some(quick.brightness)
        {
            self.set_brightness(quick.brightness);
        }
        self.applied_quick = quick;
    }

    /// Exports Crystal's look to other toolkits when it changed. Files are
    /// written on a short-lived thread so the shell never waits on disk.
    fn export_look(&mut self) {
        let Some(tokens) = &self.theme_tokens else {
            return;
        };
        if self.deterministic {
            return;
        }
        let look = theme_export::Look::new(tokens, self.config.current());
        if self.exported_look.as_ref() == Some(&look) {
            return;
        }
        if let Some(portal) = &self.portal {
            portal.update_look(&look.to_portal());
        }
        self.exported_look = Some(look.clone());
        let _ = std::thread::Builder::new()
            .name("shell-theme-export".into())
            .spawn(move || {
                if let Err(error) = theme_export::export_files(&look) {
                    eprintln!("crystal-shell: cannot export the theme: {error}");
                }
            });
    }

    /// Hands the system proxy (Refract › Network › Proxy) and the pointer
    /// and text sizes to the apps the shell starts and to D-Bus and systemd
    /// activation. A proxy change during the session restarts the portal frontend, so the ProxyResolver
    /// portal follows; proxy changes are rare and made by hand, which
    /// outweighs the portal's brief absence.
    fn apply_environment(&mut self) {
        if self.deterministic {
            return;
        }
        let config = self.config.current();
        let proxy = config.proxy_environment();
        let mut env = proxy.clone();
        env.extend(
            config
                .toolkit_environment()
                .into_iter()
                .map(|(name, value)| (name, Some(value))),
        );
        if self.applied_environment.as_ref() == Some(&env) {
            return;
        }
        let first = self.applied_environment.is_none();
        let previous = self
            .applied_environment
            .replace(env.clone())
            .unwrap_or_default();
        let restart_portal = !first
            && !previous
                .iter()
                .filter(|(name, _)| crystal_config::PROXY_VARIABLES.contains(name))
                .eq(&proxy);
        crystal_sys::process::set_child_environment(
            env.iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone()))
                .collect(),
        );
        let set: Vec<(String, String)> = env
            .iter()
            .filter_map(|(name, value)| Some(((*name).to_owned(), value.clone()?)))
            .collect();
        let unset: Vec<String> = env
            .iter()
            .chain(&previous)
            .filter(|(name, _)| !set.iter().any(|(set, _)| set == name))
            .map(|(name, _)| (*name).to_owned())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if set.is_empty() && unset.is_empty() {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("shell-environment".into())
            .spawn(move || {
                if let Err(error) = crystal_ui::dbus::system::update_session_environment(
                    &set,
                    &unset,
                    restart_portal,
                ) {
                    eprintln!("crystal-shell: cannot update the session environment: {error}");
                }
            });
    }

    fn reload_config(&mut self, cx: &mut UpdateCx) {
        let layout_before = self
            .config
            .current()
            .preference("window_layout", "")
            .to_owned();
        match self.config.reload() {
            Ok(changed) => {
                self.config_error = None;
                if changed {
                    self.apply_quick_from_config();
                    let location = self.config.current().preference("location", "off") == "on";
                    if let Some(radios) = &mut self.radios {
                        radios.set_location(location);
                    }
                    let layout = self.config.current().preference("window_layout", "");
                    if layout != layout_before
                        && let Some(mode) = Layout::from_name(layout)
                    {
                        self.set_layout(mode, cx);
                    }
                    self.status
                        .refresh_clock(self.config.current().preference("clock_24h", "on") == "on");
                    self.status.refresh_sink();
                    self.status.refresh_backlight();
                    self.load_pin_logos();
                    self.invalidate_chrome(cx);
                }
            }
            Err(error) => {
                self.config_error = Some(format!(
                    "{error}. The last valid configuration remains active."
                ));
            }
        }
        // After the reload: both follow the new values.
        self.export_look();
        self.apply_environment();
        cx.set_motion_policy(self.motion_policy());
        cx.apply_accessibility(self.config.current());
        self.apply_notification_filter();
        self.sync_lock_info(cx);
        self.sync_config_error(cx);
        if self.panel() == Some(Panel::Centre) {
            cx.invalidate_surface(CENTRE, Redraw::View);
        }
        self.sync_wallpaper(cx);
    }

    // ── Surfaces ────────────────────────────────────────────────────────

    fn shell_spec(role: u32, size: (u32, u32), position: (i32, i32)) -> SurfaceSpec {
        SurfaceSpec {
            role: SurfaceRoleSpec::Shell { role, position },
            initial_size: size,
            min_size: None,
            argb: true,
        }
    }

    pub fn taskbar_surface_height(&self) -> u32 {
        if self.compact() {
            PHONE_TASKBAR_SURFACE_HEIGHT
        } else {
            TASKBAR_SURFACE_HEIGHT
        }
    }

    fn place_taskbar(&mut self, cx: &mut UpdateCx) {
        let width = self.output.0.max(1);
        cx.resize_surface(TASKBAR, width, self.taskbar_surface_height());
        self.dock_y = None;
    }

    fn sync_status_strip(&mut self, cx: &mut UpdateCx) {
        if self.compact() {
            let size = (self.output.0.max(1), Theme::PHONE_STATUS_HEIGHT);
            if !self.status_strip_mapped {
                self.status_strip_mapped = true;
                cx.open_surface(
                    STATUS_STRIP,
                    Self::shell_spec(protocol::ROLE_PANEL, size, (0, 0)),
                );
            } else {
                cx.resize_surface(STATUS_STRIP, size.0, size.1);
                cx.place_surface(STATUS_STRIP, 0, 0);
            }
            cx.invalidate_surface(STATUS_STRIP, Redraw::View);
        } else if self.status_strip_mapped {
            self.status_strip_mapped = false;
            cx.close_surface(STATUS_STRIP);
        }
    }

    fn invalidate_chrome(&self, cx: &mut UpdateCx) {
        cx.invalidate_surface(TASKBAR, Redraw::View);
        if self.status_strip_mapped {
            cx.invalidate_surface(STATUS_STRIP, Redraw::View);
        }
    }

    fn sync_wallpaper(&mut self, cx: &mut UpdateCx) {
        if self.output.0 == 0 {
            return;
        }
        let now = (!self.deterministic)
            .then(crystal_sys::time::local_time)
            .flatten();
        let effective = self.config.current().effective_wallpaper(now).to_owned();
        let (logical_w, logical_h) = self.output;
        let phys_w = self.scale.to_physical_u32(logical_w as f32).max(1);
        let phys_h = self.scale.to_physical_u32(logical_h as f32).max(1);
        let wanted = (effective, (phys_w, phys_h));
        if self.wallpaper_applied.as_ref() == Some(&wanted) {
            return;
        }
        let pixels = wallpaper::pixels(phys_w, phys_h, &wanted.0);
        cx.resize_surface(WALLPAPER, logical_w, logical_h);
        cx.commit_buffer(WALLPAPER, phys_w, phys_h, false, pixels);
        self.wallpaper_applied = Some(wanted);
    }

    /// Where a popover's surface goes, `away` (0–1) of the way through its
    /// opening motion from the end: Start and Quick Settings sit 8px above
    /// the taskbar/dock and rise into place (on phones Quick Settings sits
    /// under the top status strip); the centre sits at the top and drops into
    /// place.
    fn popover_fit(&self, panel: Panel, away: f32) -> Fit {
        let compact = self.compact();
        let (width, height) = (self.output.0 as i32, self.output.1 as i32);
        let panel_width = self.popover_surface_width(panel) as i32 - SHADOW_SIDE * 2;
        let x = match panel {
            Panel::Start | Panel::Centre | Panel::Clipboard => (width - panel_width) / 2,
            Panel::Quick | Panel::Usage => width - Theme::TASKBAR_MARGIN as i32 - panel_width,
        };
        if panel == Panel::Centre || (panel == Panel::Quick && compact) {
            let top = if compact {
                notify::COMPACT_CENTRE_TOP
            } else {
                notify::TOP
            };
            return Fit {
                x: x - SHADOW_SIDE,
                y: top - SHADOW_TOP - (away * notify::CENTRE_DROP).round() as i32,
                from_bottom: false,
            };
        }
        let reserve = if compact {
            Theme::PHONE_TASKBAR_RESERVE
        } else {
            Theme::TASKBAR_RESERVE
        };
        Fit {
            x: x - SHADOW_SIDE,
            y: height - reserve as i32 + SHADOW_BOTTOM + (away * POPOVER_RISE).round() as i32,
            from_bottom: true,
        }
    }

    pub fn popover_surface_width(&self, panel: Panel) -> u32 {
        let width = match panel {
            Panel::Centre => notify::widths(self.output.0, self.compact()).1,
            _ if self.compact() => self.output.0.saturating_sub(16),
            Panel::Start => Theme::START_WIDTH,
            Panel::Quick => Theme::QUICK_SETTINGS_WIDTH,
            Panel::Usage => USAGE_WIDTH,
            Panel::Clipboard => clipboard::WIDTH,
        };
        width + SHADOW_SIDE as u32 * 2
    }

    fn popover(&self, panel: Panel) -> &Popover {
        match panel {
            Panel::Start => &self.start_popover,
            Panel::Quick => &self.quick_popover,
            Panel::Centre => &self.centre_popover,
            Panel::Usage => &self.usage_popover,
            Panel::Clipboard => &self.clipboard_popover,
        }
    }

    fn popover_mut(&mut self, panel: Panel) -> &mut Popover {
        match panel {
            Panel::Start => &mut self.start_popover,
            Panel::Quick => &mut self.quick_popover,
            Panel::Centre => &mut self.centre_popover,
            Panel::Usage => &mut self.usage_popover,
            Panel::Clipboard => &mut self.clipboard_popover,
        }
    }

    fn set_panel(&mut self, panel: Option<Panel>, cx: &mut UpdateCx) {
        if panel != Some(Panel::Centre) {
            self.notifications.replying = None;
        }
        let now = Instant::now();
        let duration = if self.animations() {
            POPOVER_DURATION
        } else {
            Duration::ZERO
        };
        let mut changed = false;
        for which in PANELS {
            let open = panel == Some(which);
            let width = self.popover_surface_width(which);
            let popover = self.popover_mut(which);
            if popover.open == open {
                continue;
            }
            changed = true;
            popover.open = open;
            popover
                .fade
                .retarget(if open { 1.0 } else { 0.0 }, now, duration);
            if open && !popover.mapped {
                popover.mapped = true;
                let id = popover.id;
                cx.open_surface(
                    id,
                    Self::shell_spec(protocol::ROLE_POPOVER, (width, 1), (0, 0)),
                );
            }
            if open && which == Panel::Start {
                if !self.deterministic {
                    self.apps = apps::discover_apps();
                }
                let mode = search::Mode::from_config(self.config.current());
                if !self.deterministic {
                    search::refresh(mode);
                }
                if mode == search::Mode::Off {
                    self.start.files = None;
                } else if self.start.files.is_none() && !self.deterministic {
                    self.start.files = search::Search::new();
                }
                self.start.open(self.compact());
                self.load_start_logos();
            }
            if !open && which == Panel::Start {
                // Logos only Start's results used are not needed any more.
                self.trim_logos();
            }
            if open && which == Panel::Clipboard {
                self.clipboard.open();
                cx.invalidate_surface(CLIPBOARD, Redraw::View);
            }
            if which == Panel::Centre {
                if open {
                    self.open_centre(now, cx);
                } else {
                    self.notifications.hovered = None;
                }
            }
            if which == Panel::Usage && !self.deterministic && !self.compact() {
                self.next_usage = Some(now + USAGE_REFRESH);
            }
        }
        if panel.is_some() && self.menu.take().is_some() {
            cx.close_surface(MENU);
        }
        if changed {
            // The Start and status/clock buttons show their panel's state.
            self.invalidate_chrome(cx);
        }
        self.animate(now, cx);
        self.sync_panel(cx, false);
    }

    /// Opening the centre clears the badge, fixes its relative times, and
    /// sends the banner into it at once.
    fn open_centre(&mut self, now: Instant, cx: &mut UpdateCx) {
        let notifications = &mut self.notifications;
        notifications.unread = 0;
        notifications.opened_at = now;
        notifications.hovered = None;
        notifications.date = status::long_date();
        if notifications.banner.is_some() {
            notifications.banner = None;
            self.banner_fade = Fade::settled(0.0);
        }
        if let Some(today) = &mut self.today {
            today.reset_month();
        }
        if self.notifications.tab == notify::CentreTab::Today {
            self.refresh_today();
        }
        cx.invalidate_surface(CENTRE, Redraw::View);
        self.invalidate_chrome(cx);
    }

    /// Applies every running motion and schedules the next frame while any
    /// runs.
    fn animate(&mut self, now: Instant, cx: &mut UpdateCx) {
        let popovers = self.animate_popovers(now, cx);
        let banner = self.animate_banner(now, cx);
        let osd = self.animate_osd(now, cx);
        let dock = self.animate_dock(now, cx);
        let slides = self.animate_taskbar_slides(now, cx);
        self.next_frame = (popovers || banner || osd || dock || slides)
            .then(|| now + self.motion_policy().frame_interval());
    }

    /// Redraws the taskbar while apps slide. Returns whether one still moves.
    fn animate_taskbar_slides(&mut self, now: Instant, cx: &mut UpdateCx) -> bool {
        if self.taskbar_slides.is_empty() {
            return false;
        }
        self.taskbar_slides.retain(|_, slide| slide.is_active(now));
        cx.invalidate_surface(TASKBAR, Redraw::View);
        !self.taskbar_slides.is_empty()
    }

    /// Where each taskbar app is drawn now, by key.
    fn taskbar_drawn(&self, now: Instant) -> HashMap<String, f32> {
        let items = taskbar::items(self);
        let positions = taskbar::drawn_positions(self, &items, now);
        items
            .into_iter()
            .map(|item| item.key)
            .zip(positions)
            .collect()
    }

    /// Slides taskbar apps from where they were drawn (`before`) to their
    /// slots now, except `skip` (the app under the pointer).
    fn slide_taskbar(&mut self, before: &HashMap<String, f32>, now: Instant, skip: Option<&str>) {
        let policy = self.motion_policy();
        for (slot, item) in taskbar::items(self).into_iter().enumerate() {
            let to = taskbar::slot_x(slot);
            let Some(&from) = before.get(&item.key) else {
                continue;
            };
            if Some(item.key.as_str()) == skip || (from - to).abs() < 0.5 {
                continue;
            }
            let slide = crystal_ui::anim::Tween::start(
                from,
                to,
                now,
                crystal_ui::anim::REORDER_DURATION,
                policy,
            );
            if slide.is_active(now) {
                self.taskbar_slides.insert(item.key, slide);
            } else {
                self.taskbar_slides.remove(&item.key);
            }
        }
        if !self.taskbar_slides.is_empty() {
            self.next_frame = Some(self.next_frame.map_or(now, |frame| frame.min(now)));
        }
    }

    /// Slides the phone dock in and out between the home screen and apps.
    /// Returns whether the dock still moves.
    fn animate_dock(&mut self, now: Instant, cx: &mut UpdateCx) -> bool {
        if self.output.0 == 0 {
            return false;
        }
        let surface_h = self.taskbar_surface_height() as i32;
        let visible_y = self.output.1 as i32 - surface_h;
        let (y, opacity, running) = if !self.compact() {
            (visible_y, 1.0, false)
        } else {
            let value = self.dock_fade.value(now);
            let running = self.dock_fade.running(now);
            let y = visible_y + ((1.0 - value) * surface_h as f32).round() as i32;
            (y, value, running)
        };
        if self.dock_y != Some(y) {
            self.dock_y = Some(y);
            cx.place_surface(TASKBAR, 0, y);
        }
        cx.set_surface_opacity(TASKBAR, opacity);
        running
    }

    /// Applies the popovers' current fade and rise; unmaps finished ones.
    /// Returns whether one still moves.
    fn animate_popovers(&mut self, now: Instant, cx: &mut UpdateCx) -> bool {
        let mut running_any = false;
        for which in PANELS {
            let popover = self.popover(which);
            if !popover.mapped {
                continue;
            }
            let value = popover.fade.value(now);
            let (id, open, running) = (popover.id, popover.open, popover.fade.running(now));
            running_any |= running;
            if !open && !running {
                cx.close_surface(id);
                self.popover_mut(which).mapped = false;
                continue;
            }
            cx.set_surface_opacity(id, value);
            cx.fit_surface(id, self.popover_fit(which, 1.0 - value));
        }
        running_any
    }

    // ── Banner ──────────────────────────────────────────────────────────

    fn banner_time(&self) -> Duration {
        self.config.current().notifications.banner_time()
    }

    fn motion_duration(&self, duration: Duration) -> Duration {
        if self.animations() {
            duration
        } else {
            Duration::ZERO
        }
    }

    /// Shows notification `id` in the banner, replacing whatever it showed
    /// (that one is already in the centre's list).
    fn show_banner(&mut self, id: u32, cx: &mut UpdateCx) {
        let now = Instant::now();
        let hovered = self
            .notifications
            .banner
            .is_some_and(|banner| banner.hovered && !banner.leaving);
        self.notifications.banner = Some(Banner {
            id,
            // A critical notification stays until the user dismisses it.
            deadline: (!hovered && !self.is_critical(id)).then(|| now + self.banner_time()),
            hovered,
            leaving: false,
        });
        self.banner_fade = Fade::settled(0.0);
        self.banner_fade
            .retarget(1.0, now, self.motion_duration(BANNER_IN_DURATION));
        cx.invalidate_surface(BANNER, Redraw::View);
        self.play_alert();
        self.animate(now, cx);
    }

    /// The alert chosen in Refract › Sound, played as a banner appears.
    fn play_alert(&self) {
        if self.deterministic {
            return;
        }
        let alert = self.config.current().preference("alert_sound", "crystal");
        if let Err(error) = crystal_ui::sound::Alert::from_preference(alert).play() {
            eprintln!("crystal-shell: cannot play the alert sound: {error}");
        }
    }

    /// Sends the banner to the centre: it lifts away (220ms) and unmaps.
    fn retire_banner(&mut self, cx: &mut UpdateCx) {
        let now = Instant::now();
        let duration = self.motion_duration(BANNER_OUT_DURATION);
        let Some(banner) = self.notifications.banner.as_mut() else {
            return;
        };
        if banner.leaving {
            return;
        }
        banner.leaving = true;
        banner.deadline = None;
        let id = banner.id;
        if self
            .notifications
            .get(id)
            .is_some_and(|notification| notification.rich.transient)
            && let Some(notification) = self.notifications.remove(id)
        {
            self.answer(
                &notification,
                crystal_ui::dbus::NotificationReply::Closed {
                    id,
                    reason: CLOSED_EXPIRED,
                },
            );
            self.invalidate_chrome(cx);
        }
        self.banner_fade.retarget(0.0, now, duration);
        self.animate(now, cx);
    }

    fn banner_fit(&self, value: f32, leaving: bool) -> Fit {
        let compact = self.compact();
        let width = notify::widths(self.output.0, compact).0 as i32;
        let top = if compact {
            notify::COMPACT_SIDE
        } else {
            notify::TOP
        };
        let travel = if leaving {
            notify::BANNER_LIFT
        } else {
            notify::BANNER_DROP
        };
        Fit {
            x: (self.output.0 as i32 - width) / 2 - SHADOW_SIDE,
            y: top - SHADOW_TOP - ((1.0 - value) * travel).round() as i32,
            from_bottom: false,
        }
    }

    /// Maps, moves, fades, and unmaps the banner surface. Returns whether it
    /// still moves. Nothing happens until the output size is known.
    fn animate_banner(&mut self, now: Instant, cx: &mut UpdateCx) -> bool {
        let Some(banner) = self.notifications.banner else {
            if self.banner_mapped {
                self.banner_mapped = false;
                cx.close_surface(BANNER);
            }
            return false;
        };
        if self.output.0 == 0 {
            return false;
        }
        let running = self.banner_fade.running(now);
        if banner.leaving && !running {
            self.notifications.banner = None;
            self.banner_mapped = false;
            cx.close_surface(BANNER);
            return false;
        }
        if !self.banner_mapped {
            self.banner_mapped = true;
            let width = notify::widths(self.output.0, self.compact()).0;
            cx.open_surface(
                BANNER,
                Self::shell_spec(
                    protocol::ROLE_NOTIFICATION,
                    (width + SHADOW_SIDE as u32 * 2, 1),
                    (0, 0),
                ),
            );
        }
        let value = self.banner_fade.value(now);
        cx.set_surface_opacity(BANNER, value);
        cx.fit_surface(BANNER, self.banner_fit(value, banner.leaving));
        running
    }

    // ── Media keys and the level OSD ────────────────────────────────────

    /// A volume, microphone, or brightness key the compositor forwarded.
    fn on_media_key(&mut self, key: u32, cx: &mut UpdateCx) {
        if let Some(command) = media::Command::from_key(key) {
            if let Some(media) = &mut self.media {
                media.send(command);
            }
            return;
        }
        let (kind, level, muted) = match key {
            osd::KEY_MUTE | osd::KEY_VOLUME_DOWN | osd::KEY_VOLUME_UP => self.volume_key(key),
            osd::KEY_MIC_MUTE => self.microphone_key(),
            osd::KEY_BRIGHTNESS_DOWN | osd::KEY_BRIGHTNESS_UP => {
                self.brightness_key(key == osd::KEY_BRIGHTNESS_UP)
            }
            _ => return,
        };
        self.show_osd(osd::Osd::new(kind, level, muted, Instant::now()), cx);
        self.invalidate_chrome(cx);
        cx.invalidate_surface(QUICK, Redraw::View);
    }

    fn volume_key(&mut self, key: u32) -> (osd::Kind, u8, bool) {
        if self.pulse.is_none() && !self.deterministic {
            self.status.refresh_sink();
        }
        let Some(mut sink) = self.status.sink.clone() else {
            return (osd::Kind::NoOutput, 0, true);
        };
        let current = sink.percent().min(150) as u8;
        let (level, muted) = match key {
            osd::KEY_MUTE => (current, !sink.muted),
            // Raising the volume unmutes; lowering it keeps the mute.
            osd::KEY_VOLUME_UP => (osd::step(current, true, 0), false),
            _ => (osd::step(current, false, 0), sink.muted),
        };
        if !self.deterministic {
            if level != current
                && let Err(error) = crystal_ui::pulse::set_volume(&sink, u32::from(level))
            {
                eprintln!("crystal-shell: failed to change volume: {error}");
            }
            if muted != sink.muted
                && let Err(error) = crystal_ui::pulse::set_muted(&sink, muted)
            {
                eprintln!("crystal-shell: failed to change mute: {error}");
            }
            if !muted && key != osd::KEY_MUTE {
                self.play_volume_feedback();
            }
        }
        // Shown at once; the subscription event confirms it.
        let volume = crystal_ui::pulse::percent_volume(u32::from(level));
        sink.volumes
            .iter_mut()
            .for_each(|channel| *channel = volume);
        sink.muted = muted;
        self.status.sink = Some(sink);
        if level <= 100 {
            self.unsaved_volume = Some(level);
        }
        (osd::Kind::Volume, level.min(100), muted)
    }

    fn microphone_key(&mut self) -> (osd::Kind, u8, bool) {
        if self.deterministic {
            return (osd::Kind::Microphone, 0, true);
        }
        let mixer = crystal_ui::pulse::Mixer::read().ok();
        let Some(source) = mixer.as_ref().and_then(crystal_ui::pulse::Mixer::source) else {
            return (osd::Kind::NoMicrophone, 0, true);
        };
        let muted = !source.muted;
        match crystal_ui::pulse::set_source_muted(source, muted) {
            Ok(()) => (osd::Kind::Microphone, 0, muted),
            Err(error) => {
                eprintln!("crystal-shell: failed to change microphone mute: {error}");
                (osd::Kind::Microphone, 0, source.muted)
            }
        }
    }

    fn brightness_key(&mut self, up: bool) -> (osd::Kind, u8, bool) {
        let Some(current) = self.status.brightness else {
            return (osd::Kind::NoBacklight, 0, false);
        };
        let level = osd::step(current, up, crystal_config::MIN_BRIGHTNESS);
        if level != current && !self.deterministic {
            self.set_brightness(level);
        }
        self.status.brightness = Some(level);
        self.unsaved_brightness = Some(level);
        (osd::Kind::Brightness, level, false)
    }

    /// The tick after a volume change, when Refract › Sound enables it.
    fn play_volume_feedback(&self) {
        if !self.deterministic
            && self.config.current().preference("volume_feedback", "on") == "on"
            && let Err(error) = crystal_ui::sound::play_feedback()
        {
            eprintln!("crystal-shell: cannot play volume feedback: {error}");
        }
    }

    /// Shows `next`, replacing what the OSD showed. A showing or leaving
    /// OSD updates in place instead of fading in again.
    fn show_osd(&mut self, next: osd::Osd, cx: &mut UpdateCx) {
        let now = Instant::now();
        let showing = self.osd.is_some_and(|osd| !osd.leaving());
        self.osd = Some(next);
        if !showing {
            self.osd_fade
                .retarget(1.0, now, self.motion_duration(BANNER_IN_DURATION));
        }
        cx.invalidate_surface(OSD, Redraw::View);
        self.animate(now, cx);
    }

    /// Fades the OSD out and saves the levels keys changed.
    fn retire_osd(&mut self, now: Instant, cx: &mut UpdateCx) {
        let Some(osd) = self.osd.as_mut() else {
            return;
        };
        osd.deadline = None;
        self.osd_fade
            .retarget(0.0, now, self.motion_duration(BANNER_OUT_DURATION));
        let volume = self.unsaved_volume.take();
        let brightness = self.unsaved_brightness.take();
        if volume.is_some() || brightness.is_some() {
            self.save_quick(|quick| {
                if let Some(volume) = volume {
                    quick.volume = volume;
                }
                if let Some(brightness) = brightness {
                    quick.brightness = brightness;
                }
            });
        }
        self.animate(now, cx);
    }

    /// Centred above the taskbar, or below the phone status bar; it rises
    /// into place as it fades in.
    fn osd_fit(&self, value: f32) -> Fit {
        let x = (self.output.0 as i32 - osd::WIDTH as i32) / 2 - SHADOW_SIDE;
        let rise = ((1.0 - value) * POPOVER_RISE).round() as i32;
        if self.compact() {
            Fit {
                x,
                y: Theme::PHONE_STATUS_HEIGHT as i32 + osd::GAP - SHADOW_TOP - rise,
                from_bottom: false,
            }
        } else {
            Fit {
                x,
                y: self.output.1 as i32 - Theme::TASKBAR_RESERVE as i32 + SHADOW_BOTTOM + rise,
                from_bottom: true,
            }
        }
    }

    /// Maps, fades, and unmaps the OSD surface. Returns whether it still
    /// moves.
    fn animate_osd(&mut self, now: Instant, cx: &mut UpdateCx) -> bool {
        let Some(osd) = self.osd else {
            if self.osd_mapped {
                self.osd_mapped = false;
                cx.close_surface(OSD);
            }
            return false;
        };
        if self.output.0 == 0 {
            return false;
        }
        let running = self.osd_fade.running(now);
        if osd.leaving() && !running {
            self.osd = None;
            self.osd_mapped = false;
            cx.close_surface(OSD);
            return false;
        }
        if !self.osd_mapped {
            self.osd_mapped = true;
            cx.open_surface(
                OSD,
                Self::shell_spec(
                    protocol::ROLE_NOTIFICATION,
                    (osd::WIDTH + SHADOW_SIDE as u32 * 2, 1),
                    (0, 0),
                ),
            );
        }
        let value = self.osd_fade.value(now);
        cx.set_surface_opacity(OSD, value);
        cx.fit_surface(OSD, self.osd_fit(value));
        running
    }

    // ── Notification events ─────────────────────────────────────────────

    /// Applies a batch of D-Bus events: every new notification joins the
    /// list, and only the newest becomes the banner.
    fn apply_notification_events(
        &mut self,
        events: impl IntoIterator<Item = crystal_ui::dbus::NotificationEvent>,
        cx: &mut UpdateCx,
    ) {
        let now = Instant::now();
        let mut newest = None;
        let mut changed = false;
        for event in events {
            match event {
                crystal_ui::dbus::NotificationEvent::Show(mut incoming) => {
                    let rich = notify::Rich::from_bus(&mut incoming);
                    let crystal_ui::dbus::IncomingNotification {
                        id,
                        app,
                        desktop_entry,
                        summary,
                        body,
                        ..
                    } = *incoming;
                    // The `desktop-entry` hint names the app better than
                    // `app_name` does.
                    let (app, app_name) = match notify::resolve_app(&self.apps, &desktop_entry) {
                        (key, name) if !desktop_entry.is_empty() && key != "system" => {
                            (key, if app.trim().is_empty() { name } else { app })
                        }
                        _ => notify::resolve_app(&self.apps, &app),
                    };
                    if !self.config.current().notifications.allowed(&app) {
                        continue;
                    }
                    let urgency = rich.urgency;
                    let notification = Notification {
                        rich,
                        id,
                        app,
                        app_name,
                        summary,
                        body,
                        at: now,
                    };
                    let unread = self.panel() != Some(Panel::Centre);
                    // Low urgency goes to the centre quietly.
                    if self.notifications.push(notification, unread)
                        && urgency != crystal_ui::dbus::Urgency::Low
                    {
                        newest = Some(id);
                    }
                    changed = true;
                }
                crystal_ui::dbus::NotificationEvent::Close { id } => {
                    changed |= self.notifications.remove(id).is_some();
                }
            }
        }
        if !changed {
            return;
        }
        self.after_list_change(cx);
        if let Some(id) = newest
            && self.panel() != Some(Panel::Centre)
            && (!self.quick().do_not_disturb || self.is_critical(id))
        {
            self.show_banner(id, cx);
        }
    }

    /// The player shown in Quick Settings, the centre, and the lock screen.
    pub fn now_playing(&self) -> Option<&media::Player> {
        self.media.as_ref().and_then(media::Media::current)
    }

    /// The media card for the current player, if any.
    pub fn media_card(&self) -> Option<Node<Msg>> {
        let player = self.now_playing()?;
        Some(crystal_ui::widgets::media_card(
            crystal_ui::widgets::MediaControls {
                line: player.line(),
                player: player.identity.clone(),
                playing: player.status == media::Status::Playing,
                previous: (player.can_control && player.can_previous)
                    .then_some(Msg::Media(media::Command::Previous)),
                toggle: Msg::Media(media::Command::PlayPause),
                next: (player.can_control && player.can_next)
                    .then_some(Msg::Media(media::Command::Next)),
            },
        ))
    }

    /// Redraws what shows the player.
    fn after_media_change(&mut self, cx: &mut UpdateCx) {
        match self.panel() {
            Some(Panel::Quick) => cx.invalidate_surface(QUICK, Redraw::View),
            Some(Panel::Centre) => cx.invalidate_surface(CENTRE, Redraw::View),
            _ => {}
        }
        self.sync_lock_info(cx);
    }

    /// Tells the compositor what the lock screen may show: the track
    /// playing, and notifications as Refract › Notifications allows (off,
    /// a count, or previews).
    fn sync_lock_info(&mut self, cx: &mut UpdateCx) {
        let media = self
            .now_playing()
            .map(|player| {
                let mark = if player.status == media::Status::Playing {
                    '\u{1}'
                } else {
                    '\u{2}'
                };
                format!("{mark}{}", player.line())
            })
            .unwrap_or_default();
        let mode = self
            .config
            .current()
            .preference("lock_notifications", "count")
            .to_owned();
        let lines = notify::lock_lines(&self.notifications.list, &mode);
        let info = (media, lines);
        if self.lock_info_sent.as_ref() == Some(&info) {
            return;
        }
        cx.shell_request(
            protocol::SHELL_REQ_SET_LOCK_INFO,
            vec![WireArg::Str(info.0.clone()), WireArg::Str(info.1.clone())],
        );
        self.lock_info_sent = Some(info);
    }

    /// Reads the agenda and weather for the Today view when stale.
    fn refresh_today(&mut self) {
        if self.deterministic {
            return;
        }
        let config = self.config.current();
        let weather_place = (config.preference("weather", "off") == "on")
            .then(|| {
                let place = config.preference("night_light_location", "");
                if !place.is_empty() {
                    return Some(place.to_owned());
                }
                let zone = crystal_config::timezone_name()?;
                let table = crystal_config::zone_table()?;
                crystal_config::zone_coordinates(&table, &zone)
                    .map(|(lat, lon)| location::rounded(lat, lon))
            })
            .flatten();
        if let Some(today) = &mut self.today {
            today.refresh(weather_place);
        }
    }

    /// Rings the alarm once on its minute.
    fn check_alarm(&mut self, cx: &mut UpdateCx) {
        let config = self.config.current();
        if config.preference("alarm", "off") != "on" {
            return;
        }
        let Some((hour, minute)) = calendar::parse_alarm(config.preference("alarm_time", ""))
        else {
            return;
        };
        let Some(now) = crystal_sys::time::local_time() else {
            return;
        };
        let day = calendar::days_from_civil(now.year, now.month, now.day);
        if (now.hour, now.minute) != (hour, minute) || self.alarm_rang == Some(day) {
            return;
        }
        self.alarm_rang = Some(day);
        let h24 = config.preference("clock_24h", "on") == "on";
        let time = calendar::clock_text(i64::from(hour * 3600 + minute * 60), 0, h24);
        self.ring(notify::ALARM, "Alarm".into(), format!("It is {time}."), cx);
    }

    /// A timer or alarm notification: critical, so it shows through Do not
    /// disturb and stays until dismissed, with the alert sound.
    fn ring(&mut self, id: u32, summary: String, body: String, cx: &mut UpdateCx) {
        self.notifications.remove(id);
        self.post(
            Notification {
                rich: notify::Rich {
                    urgency: crystal_ui::dbus::Urgency::Critical,
                    ..notify::Rich::default()
                },
                id,
                app: "system".into(),
                app_name: "Clock".into(),
                summary,
                body,
                at: Instant::now(),
            },
            cx,
        );
    }

    fn is_critical(&self, id: u32) -> bool {
        self.notifications
            .get(id)
            .is_some_and(|notification| notification.rich.critical())
    }

    /// Tells a notification's sender what the user did with it.
    fn answer(&self, notification: &Notification, reply: crystal_ui::dbus::NotificationReply) {
        match &notification.rich.origin {
            notify::Origin::Bus => {
                if let Some(outbox) = &self.notification_outbox {
                    outbox.send(reply);
                }
            }
            notify::Origin::Portal { app_id, id } => {
                if let (crystal_ui::dbus::NotificationReply::Action { key, .. }, Some(portal)) =
                    (reply, &self.portal)
                {
                    portal.notification_action(app_id.clone(), id.clone(), key);
                }
            }
            notify::Origin::Shell | notify::Origin::Restored => {}
        }
    }

    /// Removes notifications the user dismissed, telling their senders.
    fn dismiss(&mut self, ids: Vec<u32>, cx: &mut UpdateCx) {
        for id in ids {
            if let Some(notification) = self.notifications.remove(id) {
                self.answer(
                    &notification,
                    crystal_ui::dbus::NotificationReply::Closed {
                        id,
                        reason: CLOSED_DISMISSED,
                    },
                );
            }
        }
        self.after_list_change(cx);
    }

    /// Runs a notification's action: the sender hears it, and the
    /// notification goes unless it is resident.
    fn invoke_action(&mut self, id: u32, key: String, cx: &mut UpdateCx) {
        let Some(notification) = self.notifications.get(id).cloned() else {
            return;
        };
        self.answer(
            &notification,
            crystal_ui::dbus::NotificationReply::Action { id, key },
        );
        if !notification.rich.resident {
            self.dismiss(vec![id], cx);
        }
        self.close_all(cx);
    }

    /// Sends the typed inline reply and ends replying.
    fn send_reply(&mut self, cx: &mut UpdateCx) {
        let Some((id, text)) = self.notifications.replying.take() else {
            return;
        };
        let text = text.trim().to_owned();
        if let Some(notification) = self.notifications.get(id).cloned()
            && !text.is_empty()
        {
            self.answer(
                &notification,
                crystal_ui::dbus::NotificationReply::Replied { id, text },
            );
            if !notification.rich.resident {
                self.dismiss(vec![id], cx);
                return;
            }
        }
        self.after_list_change(cx);
    }

    /// Keys while an inline reply is typed in the centre.
    fn on_reply_key(&mut self, key: &KeyEvent, cx: &mut UpdateCx) {
        let Some((_, text)) = self.notifications.replying.as_mut() else {
            return;
        };
        match key.key {
            Key::Escape => {
                self.notifications.replying = None;
                self.sync_panel(cx, false);
            }
            Key::Enter => {
                self.send_reply(cx);
                return;
            }
            Key::Backspace => {
                text.pop();
            }
            Key::Raw(KEY_V) if key.modifiers.ctrl => {
                cx.request_clipboard();
                return;
            }
            _ => {
                if let Some(ch) = key.text
                    && !ch.is_control()
                    && text.chars().count() < notify::MAX_REPLY
                {
                    text.push(ch);
                }
            }
        }
        cx.invalidate_surface(CENTRE, Redraw::View);
    }

    /// Stores where the computer is for Night Light's sunset schedule and,
    /// when asked, moves the system to the nearest time zone.
    fn apply_location(&mut self, latitude: f64, longitude: f64) {
        let current = self.config.current();
        if current.preference("location", "off") != "on" {
            return;
        }
        let place = location::rounded(latitude, longitude);
        if current.preference("night_light_location", "") != place {
            let mut config = current.clone();
            config
                .preferences
                .insert("night_light_location".into(), place);
            if let Err(error) = self.config.save(config) {
                eprintln!("crystal-shell: cannot save the location: {error}");
            }
        }
        if self.config.current().preference("auto_timezone", "off") == "on"
            && let Some(zone) = crystal_config::zone_table()
                .and_then(|table| crystal_config::nearest_zone(&table, latitude, longitude))
            && crystal_config::timezone_name().as_deref() != Some(zone.as_str())
        {
            location::set_timezone(zone);
        }
    }

    /// An app asked for the location for the first time and was refused;
    /// clicking the notification opens Privacy & Security, where it is
    /// listed with a switch.
    fn post_location_asked(&mut self, cx: &mut UpdateCx) {
        let asked = self
            .radios
            .as_mut()
            .map(|radios| std::mem::take(&mut radios.geo_agent.asked))
            .unwrap_or_default();
        let Some(app) = asked.last() else {
            return;
        };
        let (_, name) = notify::resolve_app(&self.apps, app);
        self.notifications.remove(notify::LOCATION_ASKED);
        self.post(
            Notification {
                rich: notify::Rich::default(),
                id: notify::LOCATION_ASKED,
                app: "crystal.refract".into(),
                app_name: "Settings".into(),
                summary: "Location request blocked".into(),
                body: format!(
                    "{name} asked where this computer is. Allow it in Privacy & Security."
                ),
                at: Instant::now(),
            },
            cx,
        );
    }

    /// Tells the user about Thunderbolt devices that wait for approval;
    /// clicking the notification opens Privacy & Security.
    fn post_thunderbolt(&mut self, cx: &mut UpdateCx) {
        let waiting = self
            .radios
            .as_mut()
            .map(|radios| std::mem::take(&mut radios.thunderbolt_waiting))
            .unwrap_or_default();
        let Some(name) = waiting.last() else {
            return;
        };
        let name = if name.is_empty() { "A device" } else { name };
        self.notifications.remove(notify::THUNDERBOLT);
        self.post(
            Notification {
                rich: notify::Rich::default(),
                id: notify::THUNDERBOLT,
                app: "crystal.refract".into(),
                app_name: "Settings".into(),
                summary: "Thunderbolt device waiting".into(),
                body: format!("{name} cannot be used until you allow it in Privacy & Security."),
                at: Instant::now(),
            },
            cx,
        );
    }

    /// Tells the user which apps quit unexpectedly, one notification per
    /// app, and collects reports for Crystal's own processes. Crashes of
    /// helpers without a window (renderers, tools) stay quiet.
    fn on_crashes(&mut self, crashes: Vec<crystal_sys::crash::Crash>, cx: &mut UpdateCx) {
        let now = Instant::now();
        for crash in crashes {
            let crystal = crash::is_crystal(&crash);
            let key = self
                .crashes
                .owner(crash.pid)
                .map(str::to_owned)
                .or_else(|| {
                    self.windows
                        .iter()
                        .find(|window| window.pid == crash.pid)
                        .map(|window| taskbar::window_key_for(self, window))
                })
                .or_else(|| {
                    crystal
                        .then(|| {
                            self.apps
                                .iter()
                                .find(|app| crash::runs(app, &crash.command))
                        })
                        .flatten()
                        .map(|app| app.id.clone())
                });
            let (key, name, body) = match key {
                Some(key) => {
                    let name = taskbar::display_name(self, &key).to_owned();
                    let body = if crystal {
                        "Click to open it again. A crash report was saved."
                    } else {
                        "Click to open it again."
                    };
                    (key, name, body)
                }
                None if crystal => {
                    let name = crash::component_name(&crash.command).unwrap_or(&crash.command);
                    let body = "A crash report was saved. Click to see it.";
                    ("system".to_owned(), name.to_owned(), body)
                }
                None => continue,
            };
            if crystal {
                self.crashes.collect(crash, now);
            }
            let id = notify::crash_id(&self.notifications, &key);
            self.notifications.remove(id);
            let summary = format!("{name} quit unexpectedly");
            let app_name = if key == "system" {
                "Crystal".to_owned()
            } else {
                name
            };
            self.post(
                Notification {
                    rich: notify::Rich::default(),
                    id,
                    app: key,
                    app_name,
                    summary,
                    body: body.to_owned(),
                    at: now,
                },
                cx,
            );
        }
    }

    /// Posts one notification from the shell itself.
    fn post(&mut self, notification: Notification, cx: &mut UpdateCx) {
        let id = notification.id;
        let centre = self.panel() == Some(Panel::Centre);
        self.notifications.push(notification, !centre);
        self.after_list_change(cx);
        if !centre && (!self.quick().do_not_disturb || self.is_critical(id)) {
            self.show_banner(id, cx);
        }
    }

    /// Redraws what shows the list: the badge, the centre while open, and
    /// the banner (which leaves when its notification is gone).
    fn after_list_change(&mut self, cx: &mut UpdateCx) {
        if self.save_history {
            notify::save_history(&self.notifications.list, &mut self.history_saved);
        }
        self.sync_lock_info(cx);
        self.sync_panel(cx, false);
        self.invalidate_chrome(cx);
        if self.panel() == Some(Panel::Centre) {
            cx.invalidate_surface(CENTRE, Redraw::View);
        }
        if let Some(banner) = self.notifications.banner {
            if self.notifications.get(banner.id).is_none() {
                self.retire_banner(cx);
            } else {
                cx.invalidate_surface(BANNER, Redraw::View);
            }
        }
    }

    /// The invalid-configuration notification follows the config error.
    fn sync_config_error(&mut self, cx: &mut UpdateCx) {
        let current = self
            .notifications
            .get(notify::CONFIG_ERROR)
            .map(|notification| notification.body.clone());
        match self.config_error.clone() {
            Some(error) if current.as_deref() != Some(error.as_str()) => {
                self.notifications.remove(notify::CONFIG_ERROR);
                self.post(
                    Notification {
                        rich: notify::Rich::default(),
                        id: notify::CONFIG_ERROR,
                        app: "system".into(),
                        app_name: "Crystal".into(),
                        summary: "Invalid Crystal configuration".into(),
                        body: error,
                        at: Instant::now(),
                    },
                    cx,
                );
            }
            None if current.is_some() => {
                self.notifications.remove(notify::CONFIG_ERROR);
                self.after_list_change(cx);
            }
            _ => {}
        }
    }

    /// Hands the muted apps to the D-Bus thread, which drops their
    /// notifications without waking the shell.
    fn apply_notification_filter(&self) {
        let muted = &self.config.current().notifications.muted_apps;
        self.notification_filter
            .set_blocked(notify::muted_names(&self.apps, muted));
    }

    /// Opens the app a notification came from: its newest window, or a new
    /// one. Notifications from no known app open Refract.
    fn open_notification(&mut self, id: u32, cx: &mut UpdateCx) {
        if let Some(key) = self
            .notifications
            .get(id)
            .and_then(|notification| notification.rich.default_action.clone())
        {
            self.invoke_action(id, key, cx);
            return;
        }
        let Some(notification) = self.notifications.remove(id) else {
            return;
        };
        self.answer(
            &notification,
            crystal_ui::dbus::NotificationReply::Closed {
                id,
                reason: CLOSED_DISMISSED,
            },
        );
        self.after_list_change(cx);
        self.close_all(cx);
        let key = notification.app;
        // A crashed Crystal process that is no app: show its reports.
        if notify::is_crash(id) && !taskbar::launchable(self, &key) {
            if let Some(dir) = self.crashes.dir().map(std::path::Path::to_path_buf)
                && std::fs::create_dir_all(&dir).is_ok()
            {
                self.launch_id("crystal.lattice", &[dir.as_os_str()]);
            }
            return;
        }
        let refract_page = if key != "crystal.refract" {
            None
        } else if id == notify::THUNDERBOLT || id == notify::LOCATION_ASKED {
            Some("privacy")
        } else if notification.summary.contains("update")
            || notification.body.contains("Software Update")
        {
            Some("updates")
        } else {
            None
        };
        if let Some(page) = refract_page {
            self.launch_id(
                "crystal.refract",
                [std::ffi::OsStr::new("--page"), std::ffi::OsStr::new(page)].as_slice(),
            );
            return;
        }
        let windows: Vec<Window> = self.taskbar_windows(&key).into_iter().cloned().collect();
        let target = if self.compact() {
            windows.last()
        } else {
            windows
                .iter()
                .rev()
                .find(|window| window.workspace == self.workspace)
                .or(windows.last())
        };
        match target {
            Some(window) => {
                if !self.compact() && window.workspace != self.workspace {
                    cx.shell_request(
                        protocol::SHELL_REQ_SET_WORKSPACE,
                        vec![WireArg::Uint(window.workspace)],
                    );
                }
                cx.shell_request(
                    protocol::SHELL_REQ_ACTIVATE,
                    window_args(window.client, window.surface),
                );
            }
            None if self.apps.iter().any(|app| app.id == key) => self.launch_id(&key, &[]),
            None => self.launch_id("crystal.refract", &[]),
        }
    }

    /// Tells the compositor which panel is open and whether it takes the
    /// keyboard (Start's search does).
    fn sync_panel(&mut self, cx: &mut UpdateCx, force: bool) {
        let modal_open = self.polkit_modal.is_some()
            || self.portal_dialog.is_some()
            || self.end_session.is_some();
        let (panel, keyboard) = if modal_open {
            (protocol::PANEL_MODAL, true)
        } else {
            match (self.menu.is_some(), self.panel()) {
                (true, _) => (protocol::PANEL_MENU, true),
                (false, Some(Panel::Start)) => (protocol::PANEL_START, true),
                (false, Some(Panel::Quick)) => (protocol::PANEL_QUICK_SETTINGS, false),
                (false, Some(Panel::Centre)) => (
                    protocol::PANEL_NOTIFICATION_CENTRE,
                    self.notifications.replying.is_some(),
                ),
                (false, Some(Panel::Usage)) => (protocol::PANEL_USAGE, false),
                (false, Some(Panel::Clipboard)) => (protocol::PANEL_CLIPBOARD, true),
                (false, None) => (protocol::PANEL_CLOSE, false),
            }
        };
        if !force && self.sent_panel == Some((panel, keyboard)) {
            return;
        }
        self.sent_panel = Some((panel, keyboard));
        let mut args = vec![WireArg::Uint(panel)];
        args.push(if keyboard {
            WireArg::Surface(match panel {
                protocol::PANEL_MODAL => MODAL,
                protocol::PANEL_MENU => MENU,
                protocol::PANEL_CLIPBOARD => CLIPBOARD,
                protocol::PANEL_NOTIFICATION_CENTRE => CENTRE,
                _ => START,
            })
        } else {
            WireArg::Uint(0)
        });
        cx.shell_request(protocol::SHELL_REQ_SET_ACTIVE_PANEL, args);
    }

    /// Opens, updates, or closes the shared `MODAL` overlay surface whenever
    /// Polkit or a portal dialog becomes active or finishes.
    fn sync_modal(&mut self, cx: &mut UpdateCx) {
        let want_open = self.polkit_modal.is_some()
            || self.portal_dialog.is_some()
            || self.end_session.is_some();
        if want_open {
            if self.menu.take().is_some() {
                cx.close_surface(MENU);
            }
            if !self.modal_mapped {
                self.modal_mapped = true;
                cx.open_surface(
                    MODAL,
                    Self::shell_spec(protocol::ROLE_OVERLAY, self.output, (0, 0)),
                );
            }
            cx.invalidate_surface(MODAL, Redraw::View);
        } else if self.modal_mapped {
            self.modal_mapped = false;
            cx.close_surface(MODAL);
        }
        self.sync_panel(cx, false);
    }

    fn handle_polkit_msg(&mut self, msg: polkit::PolkitMsg, cx: &mut UpdateCx) {
        match msg {
            polkit::PolkitMsg::Submit => {
                if let Some(modal) = &mut self.polkit_modal
                    && !modal.busy
                {
                    let cookie = modal.request.cookie.clone();
                    let username = modal.username().to_owned();
                    let password = modal.password.take();
                    modal.busy = true;
                    modal.error = None;
                    if let Some(agent) = &self.polkit {
                        agent.submit(cookie, username, password);
                    }
                    cx.invalidate_surface(MODAL, Redraw::View);
                }
            }
            polkit::PolkitMsg::Cancel => {
                if let Some(modal) = self.polkit_modal.take()
                    && let Some(agent) = &self.polkit
                {
                    agent.cancel(modal.request.cookie);
                }
                self.sync_modal(cx);
            }
            polkit::PolkitMsg::NextIdentity => {
                if let Some(modal) = &mut self.polkit_modal {
                    modal.next_identity();
                    cx.invalidate_surface(MODAL, Redraw::View);
                }
            }
        }
    }

    fn apply_portal_dialog_outcome(&mut self, outcome: portal::DialogOutcome, cx: &mut UpdateCx) {
        match outcome {
            portal::DialogOutcome::Unchanged => {}
            portal::DialogOutcome::Changed => {
                cx.invalidate_surface(MODAL, Redraw::View);
            }
            portal::DialogOutcome::FilePicked { handle, paths } => {
                self.portal_dialog = None;
                if let Some(portal) = &self.portal {
                    portal.finish_file_chooser(handle, paths);
                }
                self.sync_modal(cx);
            }
            portal::DialogOutcome::AppChosen { handle, choice } => {
                self.portal_dialog = None;
                if let Some(portal) = &self.portal {
                    portal.finish_app_chooser(handle, choice);
                }
                self.sync_modal(cx);
            }
            portal::DialogOutcome::Access { handle, approved } => {
                self.portal_dialog = None;
                if let Some(portal) = &self.portal {
                    portal.finish_access(handle, approved);
                }
                self.sync_modal(cx);
            }
            portal::DialogOutcome::Print { handle, settings } => {
                self.portal_dialog = None;
                if let Some(portal) = &self.portal {
                    portal.finish_print(handle, settings);
                }
                self.sync_modal(cx);
            }
        }
    }

    fn drain_polkit(&mut self, cx: &mut UpdateCx) {
        let events = self
            .polkit
            .as_ref()
            .map(polkit::PolkitAgent::drain)
            .unwrap_or_default();
        for event in events {
            match event {
                polkit::PolkitEvent::Begin(req) => {
                    self.polkit_modal = Some(polkit::PolkitModal::new(req));
                    self.sync_modal(cx);
                }
                polkit::PolkitEvent::Cancel { cookie }
                | polkit::PolkitEvent::Dismiss { cookie } => {
                    if self
                        .polkit_modal
                        .as_ref()
                        .is_some_and(|m| m.request.cookie == cookie)
                    {
                        self.polkit_modal = None;
                        self.sync_modal(cx);
                    }
                }
                polkit::PolkitEvent::Failed { cookie, error } => {
                    if let Some(modal) = &mut self.polkit_modal
                        && modal.request.cookie == cookie
                    {
                        modal.fail(error);
                        cx.invalidate_surface(MODAL, Redraw::View);
                    }
                }
            }
        }
    }

    fn drain_portal(&mut self, cx: &mut UpdateCx) {
        let events = self
            .portal
            .as_ref()
            .map(portal::Portal::drain)
            .unwrap_or_default();
        for event in events {
            match event {
                portal::PortalEvent::OpenFileChooser(req) => {
                    self.portal_dialog = Some(portal::PortalDialog::from_file_request(req));
                    self.sync_modal(cx);
                }
                portal::PortalEvent::OpenAppChooser(req) => {
                    self.portal_dialog = Some(portal::PortalDialog::from_app_chooser_request(
                        req, &self.apps,
                    ));
                    self.sync_modal(cx);
                }
                portal::PortalEvent::UpdateAppChooser { handle, choices } => {
                    if self.portal_dialog.as_mut().is_some_and(|d| {
                        d.update_app_chooser_choices(&handle, &choices, &self.apps)
                    }) {
                        cx.invalidate_surface(MODAL, Redraw::View);
                    }
                }
                portal::PortalEvent::ConfirmAccess(req) => {
                    self.portal_dialog = Some(portal::PortalDialog::from_access_request(req));
                    self.sync_modal(cx);
                }
                portal::PortalEvent::OpenPrintDialog(req) => {
                    self.portal_dialog = Some(portal::PortalDialog::from_print_request(req));
                    self.sync_modal(cx);
                }
                portal::PortalEvent::SetWallpaper(path) => {
                    let mut cfg = self.config.current().clone();
                    cfg.wallpaper = path.to_string_lossy().into_owned();
                    if let Err(error) = self.config.save(cfg) {
                        eprintln!("crystal-shell: cannot save the wallpaper: {error}");
                    }
                    self.sync_wallpaper(cx);
                }
                portal::PortalEvent::CloseDialog { handle } => {
                    if self
                        .portal_dialog
                        .as_ref()
                        .is_some_and(|d| d.handle() == handle)
                    {
                        self.portal_dialog = None;
                        self.sync_modal(cx);
                    }
                }
                portal::PortalEvent::AddNotification {
                    app_id,
                    id,
                    title,
                    body,
                    buttons,
                    default_action,
                    critical,
                } => {
                    let key = (app_id.clone(), id.clone());
                    let notif_id = *self.portal_notif_ids.entry(key).or_insert_with(|| {
                        let next = self.next_portal_notif_id;
                        self.next_portal_notif_id =
                            self.next_portal_notif_id.wrapping_add(1).max(0x8000_0000);
                        next
                    });
                    let incoming = crystal_ui::dbus::IncomingNotification {
                        id: notif_id,
                        app: app_id.clone(),
                        summary: title,
                        body,
                        actions: buttons,
                        urgency: if critical {
                            crystal_ui::dbus::Urgency::Critical
                        } else {
                            crystal_ui::dbus::Urgency::Normal
                        },
                        ..Default::default()
                    };
                    self.apply_notification_events(
                        [crystal_ui::dbus::NotificationEvent::Show(Box::new(
                            incoming,
                        ))],
                        cx,
                    );
                    if let Some(notification) = self
                        .notifications
                        .list
                        .iter_mut()
                        .find(|notification| notification.id == notif_id)
                    {
                        notification.rich.origin = notify::Origin::Portal { app_id, id };
                        notification.rich.default_action = default_action;
                    }
                    // Forget notifications that are gone (dismissed, muted,
                    // or evicted from history), keeping the map within MAX_HISTORY.
                    let notifications = &self.notifications;
                    self.portal_notif_ids
                        .retain(|_, id| notifications.get(*id).is_some());
                }
                portal::PortalEvent::RemoveNotification { app_id, id } => {
                    if let Some(notif_id) = self.portal_notif_ids.remove(&(app_id, id)) {
                        self.apply_notification_events(
                            [crystal_ui::dbus::NotificationEvent::Close { id: notif_id }],
                            cx,
                        );
                    }
                }
                portal::PortalEvent::InhibitChanged(inhibited) => {
                    cx.shell_request(
                        protocol::SHELL_REQ_SET_PORTAL_INHIBIT,
                        vec![WireArg::Uint(u32::from(inhibited))],
                    );
                }
                portal::PortalEvent::RegisterShortcut { id, mods, key } => {
                    cx.shell_request(
                        protocol::SHELL_REQ_REGISTER_SHORTCUT,
                        vec![WireArg::Uint(id), WireArg::Uint(mods), WireArg::Uint(key)],
                    );
                }
                portal::PortalEvent::UnregisterShortcut { id } => {
                    cx.shell_request(
                        protocol::SHELL_REQ_UNREGISTER_SHORTCUT,
                        vec![WireArg::Uint(id)],
                    );
                }
                portal::PortalEvent::ReapChild(child) => {
                    self.track(Ok(child), "portal");
                }
            }
        }
    }

    fn open_menu(&mut self, spec: MenuSpec<menu::Action>, anchor: MenuAnchor, cx: &mut UpdateCx) {
        if spec.items.is_empty() && spec.strip.is_empty() {
            return;
        }
        let mapped = self.menu.is_some();
        let breakpoint = if self.compact() {
            crystal_ui::Breakpoint::Compact
        } else {
            crystal_ui::Breakpoint::Desktop
        };
        self.menu = Some(MenuState::new(
            spec,
            breakpoint,
            anchor,
            Instant::now(),
            self.motion_policy(),
        ));
        if !mapped {
            cx.open_surface(
                MENU,
                Self::shell_spec(protocol::ROLE_OVERLAY, self.output, (0, 0)),
            );
        }
        cx.invalidate_surface(MENU, Redraw::View);
        self.sync_panel(cx, false);
    }

    fn open_desktop_menu(&mut self, point: Point, cx: &mut UpdateCx) {
        self.open_menu(menu::desktop(self), MenuAnchor::Point(point), cx);
    }

    fn apply_menu_result(&mut self, result: MenuResult<menu::Action>, cx: &mut UpdateCx) {
        let action = match result {
            MenuResult::Ignored => return,
            MenuResult::Changed => {
                cx.invalidate_surface(MENU, Redraw::View);
                return;
            }
            MenuResult::Dismiss => {
                self.close_menu(cx);
                return;
            }
            MenuResult::Action(action) => action,
        };
        self.close_all(cx);
        match action {
            menu::Action::Power(power) => self.power(power, cx),
            menu::Action::Launch(id) => self.launch_id(id, &[]),
            menu::Action::Settings(page) => self.launch_id(
                "crystal.refract",
                [std::ffi::OsStr::new("--page"), std::ffi::OsStr::new(page)].as_slice(),
            ),
            menu::Action::NewWindow(key) => self.launch_id(&key, &[]),
            menu::Action::CloseWindows(key) => self.close_app_windows(&key, cx),
            menu::Action::TaskbarPin(key) => self.toggle_taskbar_pin(&key, cx),
            menu::Action::TaskbarMove(key, slot) => {
                let now = Instant::now();
                let before = self.taskbar_drawn(now);
                self.move_taskbar_pin(&key, slot);
                self.slide_taskbar(&before, now, None);
            }
            menu::Action::Layout(mode) => self.set_layout(mode, cx),
            menu::Action::Window { id, request, value } => {
                let mut args = window_args(id.0, id.1);
                args.extend(value.map(WireArg::Uint));
                cx.shell_request(request, args);
            }
            menu::Action::TrayMenuItem {
                bus_name,
                menu_path,
                id,
            } => {
                if let Some(tray) = &mut self.tray {
                    tray.menu_click(&bus_name, &menu_path, id);
                }
            }
            menu::Action::Unavailable => {}
        }
    }

    fn close_menu(&mut self, cx: &mut UpdateCx) {
        if self.menu.take().is_some() {
            cx.close_surface(MENU);
            self.sync_panel(cx, false);
        }
    }

    fn close_all(&mut self, cx: &mut UpdateCx) {
        self.close_menu(cx);
        self.set_panel(None, cx);
    }

    // ── Compositor events ───────────────────────────────────────────────

    fn on_state(&mut self, body: &[u8], cx: &mut UpdateCx) -> Result<()> {
        let mut reader = crystal_wayland::Reader::new(body);
        let workspace = reader.uint()?;
        let focus = (read_u64(&mut reader)?, reader.uint()?);
        let output = (reader.uint()?, reader.uint()?);
        let layout = Layout::from_wire(reader.uint()?);
        let occupancy = reader.uint()? as u16;
        let phone = PhoneMode::from_wire(reader.uint()?);
        // The window list is complete: drop icons and origins of closed windows.
        let open: std::collections::HashSet<_> = self.windows.iter().map(Window::id).collect();
        self.window_icons.retain(|id, _| open.contains(id));
        let open_pids: std::collections::HashSet<u32> = self
            .windows
            .iter()
            .map(|w| w.pid)
            .filter(|&pid| pid > 0)
            .collect();
        self.process_origins
            .retain(|pid, _| open_pids.contains(pid));
        let prev_phone = self.phone;
        let output_changed = output != self.output;
        self.workspace = workspace;
        self.focus = focus;
        self.sync_app_states();
        if self.layout != layout && phone == PhoneMode::Off {
            self.persist_layout(layout);
        }
        self.layout = layout;
        self.occupancy = occupancy;
        self.phone = phone;
        if output_changed {
            self.output = output;
            self.place_taskbar(cx);
            self.sync_status_strip(cx);
            self.sync_wallpaper(cx);
            self.close_menu(cx);
            let popover_sizes = [
                (
                    START,
                    self.start_popover.mapped,
                    self.popover_surface_width(Panel::Start),
                ),
                (
                    QUICK,
                    self.quick_popover.mapped,
                    self.popover_surface_width(Panel::Quick),
                ),
                (
                    CENTRE,
                    self.centre_popover.mapped,
                    self.popover_surface_width(Panel::Centre),
                ),
                (
                    USAGE,
                    self.usage_popover.mapped,
                    self.popover_surface_width(Panel::Usage),
                ),
                (
                    CLIPBOARD,
                    self.clipboard_popover.mapped,
                    self.popover_surface_width(Panel::Clipboard),
                ),
            ];
            for (id, mapped, width) in popover_sizes {
                if mapped {
                    cx.resize_surface(id, width, 1);
                    cx.invalidate_surface(id, Redraw::View);
                }
            }
            if self.banner_mapped {
                let width = notify::widths(self.output.0, self.compact()).0;
                cx.resize_surface(BANNER, width + SHADOW_SIDE as u32 * 2, 1);
                cx.invalidate_surface(BANNER, Redraw::View);
            }
        }
        let now = Instant::now();
        let target_dock = if phone == PhoneMode::App { 0.0 } else { 1.0 };
        if !self.phone_initialized {
            self.phone_initialized = true;
            self.dock_fade = Fade::settled(target_dock);
        } else if phone != prev_phone {
            let between_home_and_app = matches!(
                (prev_phone, phone),
                (PhoneMode::App, PhoneMode::Home) | (PhoneMode::Home, PhoneMode::App)
            );
            let duration = if between_home_and_app {
                self.motion_duration(DOCK_DURATION)
            } else {
                Duration::ZERO
            };
            self.dock_fade.retarget(target_dock, now, duration);
        }
        if output_changed || phone != prev_phone {
            self.animate(now, cx);
        }
        if output_changed {
            if let Some(panel) = self.pending_open.take() {
                let panel = match panel.as_str() {
                    "quick-settings" => Panel::Quick,
                    "centre" => Panel::Centre,
                    "usage" => Panel::Usage,
                    "clipboard" => Panel::Clipboard,
                    _ => Panel::Start,
                };
                self.set_panel(Some(panel), cx);
            }
            if std::mem::take(&mut self.pending_desktop_menu) {
                self.open_desktop_menu(Point::new(132.0, 112.0), cx);
            }
        }
        Ok(())
    }

    /// Tells the Background portal which apps have windows and which one
    /// is focused. A Flatpak window is named by its Flatpak id, which the
    /// portal frontend matches against its running instances.
    fn sync_app_states(&self) {
        let Some(portal) = &self.portal else {
            return;
        };
        let states = self
            .windows
            .iter()
            .filter_map(|window| {
                let app_id = self
                    .process_origins
                    .get(&window.pid)
                    .and_then(|origin| origin.flatpak_id.clone())
                    .unwrap_or_else(|| window.app_id.clone());
                if app_id.is_empty() {
                    return None;
                }
                let active = window.id() == self.focus && !window.minimized;
                Some((app_id, if active { APP_ACTIVE } else { APP_RUNNING }))
            })
            .collect();
        portal.update_app_states(states);
    }

    fn on_window(&mut self, body: &[u8]) -> Result<()> {
        let mut reader = crystal_wayland::Reader::new(body);
        let client = read_u64(&mut reader)?;
        let surface = reader.uint()?;
        let workspace = reader.uint()?;
        let minimized = reader.uint()? != 0;
        let title = reader.string()?.chars().take(256).collect();
        let app_id: String = reader.string()?.chars().take(256).collect();
        let maximized = reader.uint()? != 0;
        let fullscreen = reader.uint()? != 0;
        let floating = reader.uint()? != 0;
        let pid = reader.uint()?;
        if !self.deterministic && pid > 0 {
            self.process_origins
                .entry(pid)
                .or_insert_with(|| crystal_sys::process::launch_origin(pid));
        }
        let window = Window {
            client,
            surface,
            workspace,
            minimized,
            title,
            app_id,
            floating,
            maximized,
            fullscreen,
            pid,
        };
        let key = taskbar::window_key_for(self, &window);
        let appdir = self
            .process_origins
            .get(&pid)
            .and_then(|origin| origin.appdir.clone());
        let app_id_hint = window.app_id.clone();
        self.crashes.note_owner(pid, &key);
        if self.windows.len() < MAX_WINDOWS {
            self.windows.push(window);
        }
        self.load_logo_for_key(&key, Some(&app_id_hint), appdir.as_deref());
        Ok(())
    }

    fn on_window_flags(&mut self, body: &[u8]) -> Result<()> {
        let mut reader = crystal_wayland::Reader::new(body);
        let client = read_u64(&mut reader)?;
        let surface = reader.uint()?;
        let flags = reader.uint()?;
        self.window_flags.insert((client, surface), flags);
        Ok(())
    }

    /// A window's own icon: its pixels, else its stock icon name resolved
    /// from the icon theme.
    fn on_window_icon(&mut self, body: &[u8]) -> Result<()> {
        let mut reader = crystal_wayland::Reader::new(body);
        let client = read_u64(&mut reader)?;
        let surface = reader.uint()?;
        let name = reader.string()?.to_owned();
        let size = reader.uint()?;
        let bytes = reader.array()?;
        let pixels: Vec<u32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|pixel| u32::from_ne_bytes(*pixel))
            .collect();
        let logo = if size > 0 && size <= 256 && pixels.len() == (size * size) as usize {
            Some(crystal_ui::appicon::AppLogo {
                width: size,
                height: size,
                pixels: pixels.into(),
            })
        } else if !name.is_empty() && !self.deterministic {
            crystal_ui::appicon::load(&name)
        } else {
            None
        };
        match logo {
            Some(logo) if self.window_icons.len() < MAX_WINDOW_ICONS => {
                self.window_icons.insert((client, surface), logo.clone());
                // If this window belongs to a pinned app or a program file
                // (e.g. an AppImage on the desktop) with no theme/program logo,
                // keep its window icon so it survives closing the app.
                if let Some(key) = self
                    .windows
                    .iter()
                    .find(|w| w.id() == (client, surface))
                    .map(|w| taskbar::window_key_for(self, w))
                    && !key.is_empty()
                    && !key.starts_with("crystal.")
                    && !matches!(self.logos.get(&key), Some(Some(_)))
                {
                    let is_pinned = self
                        .config
                        .current()
                        .taskbar_pins
                        .iter()
                        .any(|pin| pin == &key);
                    if is_pinned || taskbar::is_program(&key) {
                        if !self.deterministic {
                            crystal_ui::appicon::save_cached_pin_logo(&key, &logo);
                        }
                        if is_pinned {
                            self.logos.insert(key, Some(logo));
                        }
                    }
                }
            }
            _ => {
                self.window_icons.remove(&(client, surface));
            }
        }
        Ok(())
    }

    /// Loads `key`'s logo (desktop entry, program file / AppImage / mounted
    /// AppDir, Flatpak, theme icon, or persisted pin logo) unless cached or a
    /// Crystal app.
    fn load_logo_for_key(
        &mut self,
        key: &str,
        app_id_hint: Option<&str>,
        appdir_hint: Option<&str>,
    ) {
        // Deterministic runs (goldens) must not depend on the host's icons.
        if self.deterministic || key.is_empty() || key.starts_with("crystal.") {
            return;
        }
        if matches!(self.logos.get(key), Some(Some(_))) {
            return;
        }
        if self.logos.contains_key(key) && appdir_hint.is_none() {
            return;
        }
        if self.logos.len() >= MAX_LOGOS {
            self.trim_logos();
        }
        let mut file = None;
        let mut load = |icon: &str| {
            let (logo, from) = crystal_ui::appicon::load_with_file(icon)?;
            file = Some(from);
            Some(logo)
        };
        let logo = if taskbar::is_program(key) {
            let path = std::path::Path::new(key);
            appdir_hint
                .and_then(|dir| crystal_ui::appicon::from_appdir(std::path::Path::new(dir)))
                .or_else(|| {
                    runner::find(self.config.current(), path)
                        .and_then(|found| crystal_ui::appicon::for_program(found, path))
                })
                .or_else(|| crystal_ui::appicon::load_cached_pin_logo(key))
                .or_else(|| app_id_hint.and_then(&mut load))
        } else if let Some(fp_id) = taskbar::flatpak_id(key) {
            self.apps
                .iter()
                .find(|app| app.id.eq_ignore_ascii_case(fp_id))
                .and_then(|app| app.icon.as_deref())
                .and_then(&mut load)
                .or_else(|| load(fp_id))
                .or_else(|| crystal_ui::appicon::load_cached_pin_logo(key))
                .or_else(|| app_id_hint.and_then(&mut load))
        } else {
            self.apps
                .iter()
                .find(|app| app.id == key)
                .and_then(|app| app.icon.as_deref())
                .and_then(&mut load)
                .or_else(|| load(key))
                .or_else(|| app_id_hint.and_then(&mut load))
                .or_else(|| crystal_ui::appicon::load_cached_pin_logo(key))
        };
        if let Some(ref found) = logo
            && (taskbar::is_program(key)
                || (self
                    .config
                    .current()
                    .taskbar_pins
                    .iter()
                    .any(|pin| pin == key)
                    && (taskbar::flatpak_id(key).is_some()
                        || !self.apps.iter().any(|app| app.id == key))))
        {
            crystal_ui::appicon::save_cached_pin_logo(key, found);
        }
        match file {
            Some(file) => self.logo_files.insert(key.to_owned(), file),
            None => self.logo_files.remove(key),
        };
        self.logos.insert(key.to_owned(), logo);
    }

    /// Loads logos for all currently pinned taskbar items.
    fn load_pin_logos(&mut self) {
        let pins = self.config.current().taskbar_pins.clone();
        for pin in pins {
            self.load_logo_for_key(&pin, None, None);
        }
    }

    /// The taskbar keys of apps with open windows.
    fn window_app_keys(&self) -> Vec<String> {
        self.windows
            .iter()
            .map(|w| taskbar::window_key_for(self, w))
            .collect()
    }

    /// Drops every logo but those of pinned apps, open windows, and the
    /// apps Start shows now.
    fn trim_logos(&mut self) {
        let mut keep = self.window_app_keys();
        keep.extend(self.config.current().taskbar_pins.iter().cloned());
        if self.panel() == Some(Panel::Start) {
            keep.extend(self.start_logo_keys());
        }
        self.logos.retain(|key, _| keep.contains(key));
        self.logo_files.retain(|key, _| keep.contains(key));
    }

    /// Runnable Start items for the current query/view and taskbar pins.
    pub fn start_items(&self) -> Vec<start::Item> {
        self.start.items_with_pins(
            &self.apps,
            &self.config.current().taskbar_pins,
            self.compact(),
        )
    }

    /// Keys of the apps in Start's first [`MAX_START_LOGOS`] items.
    fn start_logo_keys(&self) -> Vec<String> {
        self.start_items()
            .into_iter()
            .filter_map(|item| match item {
                start::Item::App(index) => self.apps.get(index).map(|app| app.id.clone()),
                start::Item::Pinned(key) => Some(key),
                _ => None,
            })
            .take(MAX_START_LOGOS)
            .collect()
    }

    /// Reloads discovered `.desktop` entries (including Flatpak exports) when
    /// an application directory changes on disk.
    fn refresh_apps(&mut self, cx: &mut UpdateCx) {
        if self.deterministic {
            return;
        }
        let fresh = apps::discover_apps();
        self.apply_apps(fresh, cx);
    }

    /// Installs the app list `fresh` and reloads the logos that went stale: a
    /// new `Icon=`, a replaced icon file (an upgrade), or an icon that was
    /// missing before (installed after its `.desktop` file).
    fn apply_apps(&mut self, fresh: Vec<AppEntry>, cx: &mut UpdateCx) {
        fn icons(apps: &[AppEntry]) -> HashMap<&str, Option<&str>> {
            apps.iter()
                .map(|app| (app.id.as_str(), app.icon.as_deref()))
                .collect()
        }
        let (old_icons, new_icons) = (icons(&self.apps), icons(&fresh));
        let kept = self.logos.len();
        self.logos.retain(|key, logo| {
            let file = self.logo_files.get(key);
            logo.is_some()
                && match (old_icons.get(key.as_str()), new_icons.get(key.as_str())) {
                    // Without an icon file this was a stand-in (a window's
                    // own icon or a saved logo): look for the real one.
                    (Some(old), Some(new)) => old == new && file.is_some_and(IconFile::is_current),
                    (None, None) => file.is_none_or(IconFile::is_current),
                    _ => false,
                }
        });
        if fresh == self.apps && self.logos.len() == kept {
            return;
        }
        self.logo_files
            .retain(|key, _| self.logos.contains_key(key));
        self.apps = fresh;
        self.load_pin_logos();
        let window_keys: Vec<(String, String)> = self
            .windows
            .iter()
            .map(|w| (taskbar::window_key_for(self, w), w.app_id.clone()))
            .collect();
        for (key, app_id) in window_keys {
            self.load_logo_for_key(&key, Some(&app_id), None);
        }
        if self.panel() == Some(Panel::Start) {
            self.load_start_logos();
            cx.invalidate_surface(START, Redraw::View);
        }
        cx.invalidate_surface(TASKBAR, Redraw::View);
    }

    /// Loads logos for the apps Start currently displays (on open, All apps
    /// toggle, and search edits).
    fn load_start_logos(&mut self) {
        for key in self.start_logo_keys() {
            self.load_logo_for_key(&key, None, None);
        }
    }

    fn on_window_menu(&mut self, body: &[u8], cx: &mut UpdateCx) -> Result<()> {
        let mut reader = crystal_wayland::Reader::new(body);
        let client = read_u64(&mut reader)?;
        let surface = reader.uint()?;
        let point = Point::new(reader.int()? as f32, reader.int()? as f32);
        if let Some(window) = self
            .windows
            .iter()
            .find(|window| window.id() == (client, surface))
        {
            self.open_menu(menu::window(self, window), MenuAnchor::Point(point), cx);
        }
        Ok(())
    }

    fn on_open_panel(&mut self, panel: u32, cx: &mut UpdateCx) {
        match panel {
            protocol::PANEL_START | protocol::PANEL_START_SEARCH => {
                self.close_menu(cx);
                if self.panel() != Some(Panel::Start) {
                    self.set_panel(Some(Panel::Start), cx);
                }
            }
            protocol::PANEL_QUICK_SETTINGS => {
                self.close_menu(cx);
                if self.panel() != Some(Panel::Quick) {
                    self.refresh_on_open();
                    self.set_panel(Some(Panel::Quick), cx);
                }
            }
            protocol::PANEL_NOTIFICATION_CENTRE => {
                self.close_menu(cx);
                if self.panel() != Some(Panel::Centre) {
                    self.set_panel(Some(Panel::Centre), cx);
                }
            }
            protocol::PANEL_CLIPBOARD => {
                self.close_menu(cx);
                if self.panel() != Some(Panel::Clipboard) {
                    self.set_panel(Some(Panel::Clipboard), cx);
                }
            }
            protocol::PANEL_SWITCHER => {
                self.close_all(cx);
                if self.notifications.banner.is_some() {
                    self.notifications.banner = None;
                    self.banner_fade = Fade::settled(0.0);
                }
                if self.banner_mapped {
                    self.banner_mapped = false;
                    cx.close_surface(BANNER);
                }
            }
            _ => self.close_all(cx),
        }
        self.sync_panel(cx, true);
    }

    /// Values without an event source are sampled when a panel shows them.
    fn refresh_on_open(&mut self) {
        if self.pulse.is_none() {
            self.status.refresh_sink();
        }
    }

    // ── Taskbar actions ─────────────────────────────────────────────────

    pub fn taskbar_windows(&self, key: &str) -> Vec<&Window> {
        self.windows
            .iter()
            .filter(|window| taskbar::window_key_for(self, window) == key)
            .collect()
    }

    /// Moves the pinned `key` to `slot` among the taskbar's shown pins.
    fn move_taskbar_pin(&mut self, key: &str, slot: usize) {
        self.reload_before_save();
        let mut config = self.config.current().clone();
        let Some(pins) = taskbar::move_pin(self, &config.taskbar_pins, key, slot) else {
            return;
        };
        config.taskbar_pins = pins;
        if let Err(error) = self.config.save(config) {
            eprintln!("crystal-shell: cannot save taskbar pins: {error}");
        }
    }

    /// Pins `key` to the taskbar, or unpins it.
    fn toggle_taskbar_pin(&mut self, key: &str, cx: &mut UpdateCx) {
        self.reload_before_save();
        let mut config = self.config.current().clone();
        let pinned = if let Some(index) = config.taskbar_pins.iter().position(|pin| pin == key) {
            config.taskbar_pins.remove(index);
            false
        } else if config.taskbar_pins.len() < crystal_config::MAX_TASKBAR_PINS {
            config.taskbar_pins.push(key.to_owned());
            true
        } else {
            return;
        };
        if let Err(error) = self.config.save(config) {
            eprintln!("crystal-shell: cannot save taskbar pins: {error}");
        }
        if pinned {
            // Capture any logo already known for this app (including a running
            // window's xdg_toplevel_icon_v1) and persist it for non-desktop pins.
            let existing = self
                .logos
                .get(key)
                .and_then(|logo| logo.as_ref())
                .cloned()
                .or_else(|| {
                    self.windows
                        .iter()
                        .find(|w| taskbar::window_key_for(self, w) == key)
                        .and_then(|w| self.window_icons.get(&w.id()).cloned())
                });
            if let Some(logo) = existing {
                if !self.deterministic {
                    crystal_ui::appicon::save_cached_pin_logo(key, &logo);
                }
                self.logos.insert(key.to_owned(), Some(logo));
            } else {
                self.load_logo_for_key(key, None, None);
            }
        } else if !self.deterministic
            && (!taskbar::is_program(key) || !std::path::Path::new(key).exists())
        {
            crystal_ui::appicon::remove_cached_pin_logo(key);
        }
        self.invalidate_chrome(cx);
    }

    fn taskbar_click(&mut self, key: &str, cx: &mut UpdateCx) {
        let windows: Vec<Window> = self.taskbar_windows(key).into_iter().cloned().collect();
        if self.compact() {
            self.close_all(cx);
            match windows.last() {
                Some(window) => cx.shell_request(
                    protocol::SHELL_REQ_ACTIVATE,
                    window_args(window.client, window.surface),
                ),
                None => self.launch_id(key, &[]),
            }
            return;
        }
        let here: Vec<&Window> = windows
            .iter()
            .filter(|window| window.workspace == self.workspace)
            .collect();
        if here.is_empty() {
            match windows.last() {
                Some(window) => {
                    cx.shell_request(
                        protocol::SHELL_REQ_SET_WORKSPACE,
                        vec![WireArg::Uint(window.workspace)],
                    );
                    cx.shell_request(
                        protocol::SHELL_REQ_ACTIVATE,
                        window_args(window.client, window.surface),
                    );
                }
                None => self.launch_id(key, &[]),
            }
            return;
        }
        let focused = here
            .iter()
            .position(|window| window.id() == self.focus && !window.minimized);
        let (opcode, target) = match focused {
            Some(index) if here.len() > 1 => {
                (protocol::SHELL_REQ_ACTIVATE, here[(index + 1) % here.len()])
            }
            Some(index) => (protocol::SHELL_REQ_MINIMIZE, here[index]),
            None => (protocol::SHELL_REQ_ACTIVATE, here[here.len() - 1]),
        };
        cx.shell_request(opcode, window_args(target.client, target.surface));
    }

    fn close_app_windows(&mut self, key: &str, cx: &mut UpdateCx) {
        let targets: Vec<(u64, u32)> = self
            .taskbar_windows(key)
            .into_iter()
            .map(Window::id)
            .collect();
        for (client, surface) in targets {
            cx.shell_request(protocol::SHELL_REQ_CLOSE, window_args(client, surface));
        }
    }

    /// Picks up changes another program made before the shell saves on
    /// top of them.
    fn reload_before_save(&mut self) {
        if let Err(error) = self.config.reload() {
            eprintln!("crystal-shell: cannot reload the configuration: {error}");
        }
    }

    fn persist_layout(&mut self, mode: Layout) {
        let layout = mode.name();
        if self
            .config
            .current()
            .preference("window_layout", Layout::Tiling.name())
            == layout
        {
            return;
        }
        self.reload_before_save();
        let mut config = self.config.current().clone();
        config
            .preferences
            .insert("window_layout".into(), layout.into());
        if let Err(error) = self.config.save(config) {
            eprintln!("crystal-shell: cannot save window layout: {error}");
        }
    }

    fn set_layout(&mut self, mode: Layout, cx: &mut UpdateCx) {
        if self.compact() {
            return;
        }
        self.layout = mode;
        self.persist_layout(mode);
        cx.shell_request(
            protocol::SHELL_REQ_SET_LAYOUT_MODE,
            vec![WireArg::Uint(mode.wire())],
        );
    }

    /// Logging out, restarting, and shutting down first check what would
    /// lose work; the end-session dialog lists it.
    fn power(&mut self, action: Power, cx: &mut UpdateCx) {
        if matches!(action, Power::LogOut | Power::Restart | Power::ShutDown) {
            let apps = self
                .portal
                .as_ref()
                .map(portal::Portal::logout_inhibitors)
                .unwrap_or_default()
                .into_iter()
                .map(|inhibitor| session_end::Blocker {
                    who: taskbar::display_name(self, &inhibitor.app_id).to_owned(),
                    why: inhibitor.reason,
                })
                .collect();
            let blockers = if self.deterministic {
                apps
            } else {
                session_end::EndSession::blockers(action, apps)
            };
            if !blockers.is_empty() {
                self.close_all(cx);
                self.end_session = Some(session_end::EndSession { action, blockers });
                self.sync_modal(cx);
                return;
            }
        }
        self.power_now(action, cx);
    }

    fn on_end_session(&mut self, msg: session_end::EndMsg, cx: &mut UpdateCx) {
        let Some(dialog) = self.end_session.take() else {
            return;
        };
        self.sync_modal(cx);
        if msg == session_end::EndMsg::Anyway {
            self.power_now(dialog.action, cx);
        }
    }

    fn power_now(&mut self, action: Power, cx: &mut UpdateCx) {
        self.close_all(cx);
        if action == Power::LogOut {
            cx.shell_request(protocol::SHELL_REQ_LOGOUT, Vec::new());
            return;
        }
        if action == Power::Lock {
            cx.shell_request(protocol::SHELL_REQ_LOCK, Vec::new());
            return;
        }
        if action == Power::SwitchUser {
            cx.shell_request(protocol::SHELL_REQ_LOCK, Vec::new());
            let program = std::env::current_exe()
                .ok()
                .map(|exe| exe.with_file_name("crystal-greeter"))
                .filter(|path| path.is_file())
                .unwrap_or_else(|| "/usr/lib/crystal/crystal-greeter".into());
            let mut command = std::process::Command::new(program);
            command.arg("--switch");
            self.track(crystal_sys::process::spawn(&mut command), "crystal-greeter");
            return;
        }
        if !self.system_session {
            // A nested or headless session never acts on the machine.
            match action {
                Power::Restart | Power::ShutDown => {
                    cx.shell_request(protocol::SHELL_REQ_LOGOUT, Vec::new());
                }
                Power::Lock | Power::Sleep | Power::LogOut | Power::SwitchUser => {
                    eprintln!("crystal-shell: sleep needs a system session");
                }
            }
            return;
        }
        let system_action = match action {
            Power::Sleep => crystal_sys::power::SystemAction::Suspend,
            Power::Restart => crystal_sys::power::SystemAction::Reboot,
            Power::ShutDown => crystal_sys::power::SystemAction::PowerOff,
            Power::Lock | Power::LogOut | Power::SwitchUser => return,
        };
        match crystal_sys::power::perform(system_action) {
            Ok(Some(child)) => self.track(Ok(child), "the power helper"),
            Ok(None) => {}
            Err(error) => eprintln!("crystal-shell: power {system_action:?}: {error}"),
        }
    }

    fn run_item(&mut self, item: start::Item, cx: &mut UpdateCx) {
        self.set_panel(None, cx);
        match item {
            start::Item::App(index) => {
                if let Some(app) = self.apps.get(index) {
                    let id = app.id.clone();
                    if self.compact() {
                        self.taskbar_click(&id, cx);
                    } else {
                        self.launch_id(&id, &[]);
                    }
                }
            }
            start::Item::Pinned(key) => {
                if self.compact() {
                    self.taskbar_click(&key, cx);
                } else {
                    self.launch_id(&key, &[]);
                }
            }
            start::Item::Recent(index) => {
                if let Some(file) = self.start.recent.get(index) {
                    let folder = file.folder_path().as_os_str().to_owned();
                    self.launch_id("crystal.lattice", &[folder.as_os_str()]);
                }
            }
            start::Item::File(index) => {
                if let Some(hit) = self.start.files.as_ref().and_then(|f| f.hits.get(index)) {
                    let folder = if hit.directory {
                        hit.path.clone()
                    } else {
                        hit.path.parent().unwrap_or(&hit.path).to_path_buf()
                    };
                    self.launch_id("crystal.lattice", &[folder.as_os_str()]);
                }
            }
            start::Item::Action(action) => match action {
                start::Action::UseTiling => self.set_layout(Layout::Tiling, cx),
                start::Action::UseFloating => self.set_layout(Layout::Floating, cx),
                start::Action::ChangeWallpaper => self.launch_id("crystal.refract", &[]),
                start::Action::DoNotDisturb => {
                    self.save_quick(|quick| quick.do_not_disturb = !quick.do_not_disturb);
                    self.invalidate_chrome(cx);
                }
                start::Action::PowerSaver => {
                    self.save_quick(|quick| quick.power_saver = !quick.power_saver);
                    cx.set_motion_policy(self.motion_policy());
                }
                start::Action::BlockSleep => {
                    self.save_quick(|quick| quick.block_sleep = !quick.block_sleep);
                    self.show_osd(
                        osd::Osd::new(
                            osd::Kind::BlockSleep,
                            0,
                            !self.quick().block_sleep,
                            Instant::now(),
                        ),
                        cx,
                    );
                    self.invalidate_chrome(cx);
                }
            },
        }
    }

    fn power_menu(&mut self, from: Panel, cx: &mut UpdateCx) {
        let base = self.popover_fit(from, 0.0);
        let width = self.popover_surface_width(from) as i32;
        // Right-aligned with the panel, just above its footer (or below
        // the top status strip when Quick Settings sits at the top on phones).
        let right = (base.x + width - SHADOW_SIDE * 2 - 12) as f32;
        let anchor = if base.from_bottom {
            MenuAnchor::Above(Point::new(
                right - CONTEXT_MENU_MIN_WIDTH * 0.5,
                (base.y - 48) as f32,
            ))
        } else {
            MenuAnchor::Point(Point::new(
                right - CONTEXT_MENU_MIN_WIDTH,
                (base.y + 8) as f32,
            ))
        };
        self.open_menu(
            menu::power(std::path::Path::new("/run/crystal-greeter/socket").exists()),
            anchor,
            cx,
        );
    }

    /// Replaces the battery warning. It shows its banner even in Do not
    /// disturb: running out of power loses work.
    fn post_battery_warning(&mut self, summary: String, body: &str, cx: &mut UpdateCx) {
        self.notifications.remove(notify::LOW_BATTERY);
        let centre = self.panel() == Some(Panel::Centre);
        self.notifications.push(
            Notification {
                rich: notify::Rich::default(),
                id: notify::LOW_BATTERY,
                app: "battery".into(),
                app_name: "Battery".into(),
                summary,
                body: body.into(),
                at: Instant::now(),
            },
            !centre,
        );
        self.after_list_change(cx);
        if !centre {
            self.show_banner(notify::LOW_BATTERY, cx);
        }
    }

    /// Enable Power saver and show a low-battery warning popup once per
    /// discharge when battery drops to 30% (or the configured threshold).
    fn check_auto_saver(&mut self, cx: &mut UpdateCx) {
        let pref = self.config.current().preference("auto_saver", "30%");
        let auto_saver_threshold = match pref {
            "10%" => Some(10),
            "15%" => Some(15),
            "20%" => Some(20),
            "Never" => None,
            _ => Some(30),
        };
        match self.status.battery {
            Some(battery) if !battery.charging && battery.percent <= LOW_BATTERY_PERCENT => {
                if self.low_battery_armed {
                    self.low_battery_armed = false;
                    let enabled_saver =
                        if auto_saver_threshold.is_some() && !self.quick().power_saver {
                            self.save_quick(|quick| quick.power_saver = true);
                            self.auto_saver_armed = false;
                            true
                        } else {
                            false
                        };
                    let body = if enabled_saver || self.quick().power_saver {
                        "Power saver has been turned on. Plug in your charger soon."
                    } else {
                        "Plug in your charger soon."
                    };
                    self.post_battery_warning(
                        format!("Low battery ({}%)", battery.percent),
                        body,
                        cx,
                    );
                }
            }
            Some(battery)
                if battery.charging || battery.percent > LOW_BATTERY_PERCENT.saturating_add(5) =>
            {
                self.low_battery_armed = true;
                if battery.charging && self.notifications.remove(notify::LOW_BATTERY).is_some() {
                    self.after_list_change(cx);
                }
            }
            _ => {}
        }
        if let Some(threshold) = auto_saver_threshold {
            match self.status.battery {
                Some(battery) if !battery.charging && battery.percent <= threshold => {
                    if self.auto_saver_armed && !self.quick().power_saver {
                        self.save_quick(|quick| quick.power_saver = true);
                    }
                    self.auto_saver_armed = false;
                }
                Some(battery)
                    if battery.charging || battery.percent > threshold.saturating_add(5) =>
                {
                    self.auto_saver_armed = true;
                }
                _ => {}
            }
        }
        // Turn Power saver off automatically once charging reaches 80%.
        match self.status.battery {
            Some(battery) if battery.charging && battery.percent >= AUTO_SAVER_OFF_PERCENT => {
                if self.auto_saver_off_armed && self.quick().power_saver {
                    self.save_quick(|quick| quick.power_saver = false);
                }
                self.auto_saver_off_armed = false;
            }
            Some(battery) if !battery.charging || battery.percent < AUTO_SAVER_OFF_PERCENT - 5 => {
                self.auto_saver_off_armed = true;
            }
            _ => {}
        }
        // Safe shutdown at CRITICAL_BATTERY_PERCENT while discharging, after
        // a grace window cancelled at once if the charger is plugged in.
        match self.status.battery {
            Some(battery) if !battery.charging && battery.percent <= CRITICAL_BATTERY_PERCENT => {
                if !self.critical_shutdown_triggered && self.critical_shutdown_at.is_none() {
                    self.critical_shutdown_at = Some(Instant::now() + CRITICAL_SHUTDOWN_GRACE);
                    self.post_battery_warning(
                        format!("Critical battery ({}%)", battery.percent),
                        "Shutting down safely in 30 seconds — plug in your charger to cancel.",
                        cx,
                    );
                }
            }
            Some(battery) if battery.charging || battery.percent > CRITICAL_BATTERY_PERCENT => {
                self.critical_shutdown_at = None;
                if battery.charging || battery.percent > CRITICAL_BATTERY_PERCENT.saturating_add(5)
                {
                    self.critical_shutdown_triggered = false;
                }
            }
            _ => {}
        }
    }

    /// Reads every pending uevent; reports power-supply and backlight ones.
    fn drain_uevents(&mut self) -> (bool, bool) {
        let mut power = false;
        let mut backlight = false;
        if let Some(uevents) = self.uevents.as_mut() {
            loop {
                match uevents.read() {
                    Ok(Some(event)) => match event.subsystem.as_str() {
                        "power_supply" => power = true,
                        "backlight" => backlight = true,
                        _ => {}
                    },
                    Ok(None) => break,
                    Err(error) => {
                        eprintln!("crystal-shell: uevents unavailable: {error}");
                        self.uevents = None;
                        break;
                    }
                }
            }
        }
        (power, backlight)
    }

    /// Whether the usage figures refresh every [`USAGE_REFRESH`]: only while
    /// the usage panel is open. The closed tray updates on the minute, on
    /// mains power too, so an idle desktop keeps the CPU in deep sleep.
    /// Phones show no usage applet at all.
    fn usage_live(&self) -> bool {
        !self.deterministic && !self.compact() && self.panel() == Some(Panel::Usage)
    }

    fn refresh_device_status(&mut self, power: bool, backlight: bool, cx: &mut UpdateCx) -> bool {
        let mut changed = false;
        if power {
            changed |= self.status.refresh_power();
            self.check_auto_saver(cx);
            self.sync_wallpaper(cx);
            // Plugging in resumes the open usage panel's refresh.
            if self.next_usage.is_none() && self.usage_live() {
                self.next_usage = Some(Instant::now() + USAGE_REFRESH);
            }
        }
        if backlight && self.dragging_brightness.is_none() {
            changed |= self.status.refresh_backlight();
        }
        changed
    }

    fn on_start_key(&mut self, key: &KeyEvent, cx: &mut UpdateCx) -> Redraw {
        let count = self.start_items().len();
        match key.key {
            Key::Escape => {
                self.set_panel(None, cx);
            }
            Key::Enter => {
                if let Some(item) = self.start.selected_item_with_pins(
                    &self.apps,
                    &self.config.current().taskbar_pins,
                    self.compact(),
                ) {
                    self.run_item(item, cx);
                }
            }
            Key::Down | Key::Right if count > 0 => {
                self.start.selection = Some(match self.start.selection {
                    Some(index) => (index + 1) % count,
                    None => 0,
                });
            }
            Key::Up | Key::Left if count > 0 => {
                self.start.selection = Some(match self.start.selection {
                    Some(index) => (index + count - 1) % count,
                    None => count - 1,
                });
            }
            Key::Backspace => self.start.backspace(),
            Key::Raw(KEY_V) if key.modifiers.ctrl => {
                cx.request_clipboard();
                return Redraw::None;
            }
            _ => {
                if let Some(text) = key.text {
                    self.start.type_char(text);
                }
            }
        }
        self.load_start_logos();
        Redraw::View
    }

    fn on_clipboard_key(&mut self, key: &KeyEvent, cx: &mut UpdateCx) -> Redraw {
        let count = self.clipboard.items.len();
        match key.key {
            Key::Escape => {
                self.set_panel(None, cx);
                return Redraw::None;
            }
            Key::Enter => {
                if let Some(item) = self.clipboard.selected_item().cloned() {
                    self.paste_clipboard_item(item.id, cx);
                }
                return Redraw::None;
            }
            Key::Down | Key::Tab if count > 0 => {
                self.clipboard.selected = (self.clipboard.selected + 1) % count;
            }
            Key::Up if count > 0 => {
                self.clipboard.selected = (self.clipboard.selected + count - 1) % count;
            }
            Key::Delete | Key::Backspace => {
                if let Some(item) = self.clipboard.selected_item().cloned() {
                    cx.shell_request(
                        protocol::SHELL_REQ_CLIPBOARD_DELETE,
                        u64_args(item.id).to_vec(),
                    );
                }
            }
            _ => {}
        }
        Redraw::View
    }

    fn paste_clipboard_item(&mut self, id: u64, cx: &mut UpdateCx) {
        self.set_panel(None, cx);
        cx.shell_request(protocol::SHELL_REQ_CLIPBOARD_PASTE, u64_args(id).to_vec());
    }

    fn on_clipboard_item(&mut self, body: &[u8]) -> Result<()> {
        let mut reader = crystal_wayland::Reader::new(body);
        let id = read_u64(&mut reader)?;
        let pinned = reader.uint()? != 0;
        let text = reader.string()?.to_owned();
        let kind = clipboard::Kind::from_wire(reader.uint()?);
        let (width, height) = (reader.uint()?, reader.uint()?);
        let thumb = clipboard::thumbnail(width, height, reader.array()?);
        if self.clipboard.items.len() < MAX_CLIPBOARD_ITEMS {
            self.clipboard.items.push(clipboard::ClipboardItem {
                id,
                text,
                pinned,
                kind,
                thumb,
            });
            self.clipboard.clamp_selection();
        }
        Ok(())
    }
}

impl App for Shell {
    /// Start's search, an inline reply, and the password prompt take
    /// composed input and the emoji picker.
    fn text_entry(&self, surface: SurfaceId) -> Option<crystal_ui::TextEntry> {
        let entry = |text: &str| crystal_ui::TextEntry {
            surrounding: Some((text.to_owned(), text.len() as u32, text.len() as u32)),
            ..crystal_ui::TextEntry::default()
        };
        if surface == MODAL && self.polkit_modal.is_some() {
            return Some(crystal_ui::TextEntry {
                masked: true,
                ..crystal_ui::TextEntry::default()
            });
        }
        if surface == START && self.panel() == Some(Panel::Start) {
            return Some(entry(&self.start.query));
        }
        if surface == CENTRE && self.panel() == Some(Panel::Centre) {
            return self
                .notifications
                .replying
                .as_ref()
                .map(|(_, text)| entry(text));
        }
        None
    }

    fn on_preedit(
        &mut self,
        surface: SurfaceId,
        preedit: Option<(String, Option<usize>)>,
        cx: &mut UpdateCx,
    ) -> Redraw {
        if surface == START {
            self.start.preedit = preedit.map(|(text, _)| text).unwrap_or_default();
            cx.invalidate_surface(START, Redraw::View);
        }
        Redraw::None
    }

    fn on_theme(&mut self, tokens: &crystal_renderer::Tokens, _: &mut UpdateCx) {
        self.theme_tokens = Some(*tokens);
        self.export_look();
    }

    type Msg = Msg;

    fn view(&self, cx: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        self.view_surface(TASKBAR, cx)
    }

    fn view_surface(&self, surface: SurfaceId, _cx: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        match surface {
            START => start::view(self),
            QUICK => quick::view(self),
            USAGE => usage::view(self),
            CLIPBOARD => clipboard::view(self),
            MENU => self.menu.as_ref().map_or_else(
                || Node::column(crystal_ui::layout::Column::new(Vec::new())),
                |menu| {
                    menu.view(
                        Size::new(self.output.0 as f32, self.output.1 as f32),
                        Msg::Menu,
                    )
                },
            ),
            BANNER => notify::banner_view(self),
            OSD => osd::view(self.osd.as_ref()),
            MODAL => {
                let viewport = Size::new(self.output.0 as f32, self.output.1 as f32);
                if let Some(modal) = &self.polkit_modal {
                    modal.view(viewport)
                } else if let Some(dialog) = &self.end_session {
                    dialog.view(viewport)
                } else if let Some(dialog) = &self.portal_dialog {
                    let bp = if self.compact() {
                        crystal_ui::Breakpoint::Compact
                    } else {
                        crystal_ui::Breakpoint::Desktop
                    };
                    dialog.view(viewport, bp)
                } else {
                    Node::column(crystal_ui::layout::Column::new(Vec::new()))
                }
            }
            CENTRE => notify::centre_view(self),
            STATUS_STRIP => taskbar::status_strip_view(self),
            _ => taskbar::view(self),
        }
    }

    fn init(&mut self, cx: &mut UpdateCx) -> Redraw {
        // The compositor sends a theme only when it differs from the
        // default; export the default meanwhile so apps are never left
        // without one.
        self.theme_tokens
            .get_or_insert_with(crystal_renderer::Tokens::default);
        self.export_look();
        self.apply_environment();
        cx.open_buffer_surface(
            WALLPAPER,
            SurfaceSpec {
                role: SurfaceRoleSpec::Shell {
                    role: protocol::ROLE_WALLPAPER,
                    position: (0, 0),
                },
                initial_size: (1, 1),
                min_size: None,
                argb: false,
            },
        );
        cx.shell_request(
            protocol::SHELL_REQ_RESERVE_EDGE,
            vec![
                WireArg::Uint(protocol::EDGE_BOTTOM),
                WireArg::Uint(Theme::TASKBAR_RESERVE),
            ],
        );
        cx.shell_request(protocol::SHELL_REQ_READY, Vec::new());
        if let Some(mode) = Layout::from_name(self.config.current().preference("window_layout", ""))
        {
            self.set_layout(mode, cx);
        }
        self.status
            .refresh_clock(self.config.current().preference("clock_24h", "on") == "on");
        cx.set_motion_policy(self.motion_policy());
        cx.apply_accessibility(self.config.current());
        self.apply_notification_filter();
        self.load_pin_logos();
        // The history from before a shell restart, unread counts aside.
        if self.save_history && self.notifications.list.is_empty() {
            for notification in notify::load_history().into_iter().rev() {
                self.notifications.push(notification, false);
            }
            self.history_saved = Some(notify::history_json(&self.notifications.list));
        }
        // Notifications passed by `crystal-comp --notification` (goldens).
        let startup = notify::startup_notifications();
        if self.pending_open.as_deref() == Some("centre") {
            for notification in startup {
                self.notifications.push(notification, false);
            }
        } else {
            for notification in startup {
                self.post(notification, cx);
            }
        }
        self.sync_config_error(cx);
        // Crashes since the last shell of this boot: the compositor's, the
        // previous shell's, and apps' while no shell watched.
        let crashes = self.crashes.take_new(false);
        self.on_crashes(crashes, cx);
        if std::env::var_os("CRYSTAL_DETERMINISTIC").is_none()
            && self.config.current().preference("automatic_updates", "on") == "on"
        {
            let program = std::env::current_exe()
                .ok()
                .map(|exe| exe.with_file_name("crystal-refract"))
                .filter(|path| crystal_sys::fs::metadata(path).is_ok_and(|m| m.is_file()))
                .unwrap_or_else(|| std::path::PathBuf::from("crystal-refract"));
            let mut cmd = std::process::Command::new(program);
            cmd.arg("--check-updates-notify")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            self.track(crystal_sys::process::spawn(&mut cmd), "update-check");
        }
        if !self.deterministic && std::env::var_os("CRYSTAL_NO_AUTOSTART").is_none() {
            for child in crystal_ui::autostart::launch_all() {
                self.track(Ok(child), "autostart");
            }
        }
        Redraw::None
    }

    fn update(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        let from_panel_surface = matches!(cx.surface(), START | QUICK | CENTRE | USAGE);
        if from_panel_surface && self.menu.is_some() && !matches!(msg, Msg::Menu(_)) {
            self.close_menu(cx);
        }
        match msg {
            Msg::Workspace(index) => {
                if self.compact() {
                    return Redraw::None;
                }
                cx.shell_request(
                    protocol::SHELL_REQ_SET_WORKSPACE,
                    vec![WireArg::Uint(index)],
                );
            }
            Msg::WorkspaceStep(step) => {
                if self.compact() {
                    return Redraw::None;
                }
                let next = (self.workspace as i32 + step).clamp(0, 8) as u32;
                if next != self.workspace {
                    cx.shell_request(protocol::SHELL_REQ_SET_WORKSPACE, vec![WireArg::Uint(next)]);
                }
            }
            Msg::ToggleLayout => {
                self.set_layout(self.layout.toggled(), cx);
            }
            Msg::OpenOverview => {
                self.set_panel(None, cx);
                cx.shell_request(protocol::SHELL_REQ_OPEN_OVERVIEW, Vec::new());
            }
            Msg::ShowDesktop => {
                self.set_panel(None, cx);
                cx.shell_request(protocol::SHELL_REQ_SHOW_DESKTOP, Vec::new());
            }
            Msg::StartButton => {
                let open = self.panel() == Some(Panel::Start);
                self.set_panel((!open).then_some(Panel::Start), cx);
            }
            Msg::TaskbarApp(key) => {
                if std::mem::take(&mut self.swallow_taskbar_click) {
                    return Redraw::None;
                }
                self.taskbar_click(&key, cx);
            }
            Msg::TaskbarPress(key) => {
                self.swallow_taskbar_click = false;
                self.taskbar_drag = taskbar::Drag::start(self, key);
                return Redraw::None;
            }
            // Drags follow the surface pointer: the pressed app moves under it.
            Msg::TaskbarPointerDown(point) => {
                let x = cx.pointer().unwrap_or(point).x;
                if let Some(drag) = &mut self.taskbar_drag {
                    drag.press(x);
                }
                return Redraw::None;
            }
            Msg::TaskbarDragMove(point) => {
                let x = cx.pointer().unwrap_or(point).x;
                let now = Instant::now();
                let before = self.taskbar_drawn(now);
                let Some(drag) = &mut self.taskbar_drag else {
                    return Redraw::None;
                };
                if drag.motion(x) {
                    let key = drag.key().to_owned();
                    self.slide_taskbar(&before, now, Some(&key));
                }
                return if self.taskbar_drag.as_ref().is_some_and(taskbar::Drag::moved) {
                    Redraw::View
                } else {
                    Redraw::None
                };
            }
            Msg::TaskbarDragEnd(point) => {
                let x = cx.pointer().unwrap_or(point).x;
                let now = Instant::now();
                let Some(drag) = &mut self.taskbar_drag else {
                    return Redraw::None;
                };
                drag.motion(x);
                // Where it was let go, so it settles into its slot.
                let before = self.taskbar_drawn(now);
                let Some(drag) = self.taskbar_drag.take() else {
                    return Redraw::None;
                };
                if !drag.moved() {
                    return Redraw::None;
                }
                self.swallow_taskbar_click = true;
                self.move_taskbar_pin(drag.key(), drag.slot());
                self.slide_taskbar(&before, now, None);
            }
            Msg::TaskbarNew(key) => {
                self.close_menu(cx);
                self.launch_id(&key, &[]);
            }
            Msg::TaskbarMenu(key) => {
                self.open_menu(
                    menu::taskbar_app(self, &key),
                    MenuAnchor::Above(taskbar::app_menu_anchor(self, &key)),
                    cx,
                );
            }
            Msg::TrayActivate(key) => {
                let anchor = taskbar::tray_menu_anchor(self, &key);
                self.close_all(cx);
                if let Some(tray) = &mut self.tray {
                    tray.activate(&key, anchor);
                }
            }
            Msg::TraySecondary(key) => {
                let anchor = taskbar::tray_menu_anchor(self, &key);
                self.close_all(cx);
                if let Some(tray) = &mut self.tray {
                    tray.secondary_activate(&key, anchor);
                }
            }
            Msg::TrayMenu(key) => {
                let anchor = taskbar::tray_menu_anchor(self, &key);
                self.close_all(cx);
                if let Some(tray) = &mut self.tray {
                    tray.open_menu(&key, anchor);
                }
            }
            Msg::StartAppMenu(key) => {
                let base = self.popover_fit(Panel::Start, 0.0);
                let width = self.popover_surface_width(Panel::Start) as f32;
                let anchor = MenuAnchor::Point(Point::new(
                    base.x as f32 + (width - CONTEXT_MENU_MIN_WIDTH) * 0.5,
                    (base.y - 220) as f32,
                ));
                self.open_menu(menu::taskbar_app(self, &key), anchor, cx);
            }
            Msg::StatusButton => {
                let open = self.panel() == Some(Panel::Quick);
                if !open {
                    self.refresh_on_open();
                }
                self.set_panel((!open).then_some(Panel::Quick), cx);
            }
            Msg::UsageButton => {
                let open = self.panel() == Some(Panel::Usage);
                if !open && self.usage.sample(&self.apps, self.deterministic) {
                    self.invalidate_chrome(cx);
                }
                cx.invalidate_surface(USAGE, Redraw::View);
                self.set_panel((!open).then_some(Panel::Usage), cx);
            }
            Msg::ClockButton => {
                let open = self.panel() == Some(Panel::Centre);
                self.set_panel((!open).then_some(Panel::Centre), cx);
            }
            Msg::Run(item) => self.run_item(item, cx),
            Msg::StartAllApps(show) => {
                self.start.all_apps = show;
                self.start.selection = None;
                self.load_start_logos();
                cx.invalidate_surface(START, Redraw::View);
            }
            Msg::StartPower => self.power_menu(Panel::Start, cx),
            Msg::QuickPower => self.power_menu(Panel::Quick, cx),
            Msg::Toggle(toggle @ (Toggle::Vpn | Toggle::Hotspot)) => {
                let preferred = self.config.current().preference("vpn", "").to_owned();
                let Some(radios) = &mut self.radios else {
                    return Redraw::None;
                };
                let result = if toggle == Toggle::Vpn {
                    radios.toggle_vpn(&preferred).map(|on| {
                        // Remember the VPN for the next time.
                        if let Some(id) = on.filter(|id| *id != preferred) {
                            let mut config = self.config.current().clone();
                            config.preferences.insert("vpn".into(), id);
                            if let Err(error) = self.config.save(config) {
                                eprintln!("crystal-shell: cannot save the configuration: {error}");
                            }
                        }
                    })
                } else {
                    radios.toggle_hotspot()
                };
                if let Err(error) = result {
                    eprintln!("crystal-shell: cannot switch the connection: {error}");
                }
                self.invalidate_chrome(cx);
            }
            Msg::Toggle(toggle) => {
                let wifi = !self.wifi_on();
                let bluetooth = !self.bluetooth_on().unwrap_or(self.quick().bluetooth);
                // Switch the service; its signal confirms the change to every
                // surface. The config records the choice for the next start.
                let result = match (&mut self.radios, toggle) {
                    (Some(radios), Toggle::Wifi) => radios.set_wifi(wifi),
                    (Some(radios), Toggle::Bluetooth) => radios.set_bluetooth(bluetooth),
                    _ => Ok(()),
                };
                if let Err(error) = result {
                    eprintln!("crystal-shell: cannot switch the radio: {error}");
                }
                self.save_quick(|quick| match toggle {
                    Toggle::Wifi => quick.wifi = wifi,
                    Toggle::Bluetooth => quick.bluetooth = bluetooth,
                    Toggle::Vpn | Toggle::Hotspot => {}
                    Toggle::DoNotDisturb => quick.do_not_disturb = !quick.do_not_disturb,
                    Toggle::PowerSaver => quick.power_saver = !quick.power_saver,
                    Toggle::BlockSleep => quick.block_sleep = !quick.block_sleep,
                });
                if toggle == Toggle::BlockSleep {
                    self.show_osd(
                        osd::Osd::new(
                            osd::Kind::BlockSleep,
                            0,
                            !self.quick().block_sleep,
                            Instant::now(),
                        ),
                        cx,
                    );
                }
                cx.set_motion_policy(self.motion_policy());
                self.invalidate_chrome(cx);
                if self.panel() == Some(Panel::Centre) {
                    cx.invalidate_surface(CENTRE, Redraw::View);
                }
            }
            Msg::Brightness(fraction) => {
                let min = f32::from(crystal_config::MIN_BRIGHTNESS);
                let percent = (min + fraction * (100.0 - min)).round() as u8;
                if self.dragging_brightness != Some(percent) {
                    self.dragging_brightness = Some(percent);
                    self.set_brightness(percent);
                }
            }
            Msg::BrightnessDone => {
                if let Some(percent) = self.dragging_brightness.take() {
                    self.status.refresh_backlight();
                    self.save_quick(|quick| quick.brightness = percent);
                }
            }
            Msg::Volume(fraction) => {
                let percent = (fraction * 100.0).round() as u8;
                if self.dragging_volume != Some(percent) {
                    self.dragging_volume = Some(percent);
                    if let Some(sink) = self.status.sink.clone()
                        && let Err(error) = crystal_ui::pulse::set_volume(&sink, u32::from(percent))
                    {
                        eprintln!("crystal-shell: failed to change volume: {error}");
                    }
                }
            }
            Msg::VolumeDone => {
                if let Some(percent) = self.dragging_volume.take() {
                    if self.pulse.is_none() {
                        self.status.refresh_sink();
                    }
                    self.save_quick(|quick| quick.volume = percent);
                    if !self.status.muted() {
                        self.play_volume_feedback();
                    }
                }
            }
            Msg::Layout(mode) => self.set_layout(mode, cx),
            Msg::OpenSettings => {
                self.set_panel(None, cx);
                self.launch_id("crystal.refract", &[]);
            }
            Msg::Menu(event) => {
                let policy = self.motion_policy();
                if let Some(menu) = &mut self.menu {
                    let result = menu.update(event, Instant::now(), policy);
                    self.apply_menu_result(result, cx);
                }
                return Redraw::None;
            }
            Msg::BannerOpen => {
                if let Some(banner) = self.notifications.banner {
                    self.open_notification(banner.id, cx);
                }
                return Redraw::None;
            }
            Msg::BannerDismiss => {
                self.retire_banner(cx);
                return Redraw::None;
            }
            Msg::BannerSwipe(_, dy) => {
                if dy < -notify::SWIPE_DISMISS {
                    self.retire_banner(cx);
                }
                return Redraw::None;
            }
            Msg::BannerHover(hovered) => {
                let time = self.banner_time();
                let critical = self
                    .notifications
                    .banner
                    .is_some_and(|banner| self.is_critical(banner.id));
                let Some(banner) = self.notifications.banner.as_mut() else {
                    return Redraw::None;
                };
                if banner.hovered == hovered {
                    return Redraw::None;
                }
                banner.hovered = hovered;
                if !banner.leaving && !critical {
                    // Hover pauses the deadline; leaving restarts it.
                    banner.deadline = (!hovered).then(|| Instant::now() + time);
                }
                cx.invalidate_surface(BANNER, Redraw::View);
                return Redraw::None;
            }
            Msg::CardOpen(id) => {
                self.open_notification(id, cx);
                return Redraw::None;
            }
            Msg::CardDismiss(id) => self.dismiss(vec![id], cx),
            Msg::CardHover(id) => self.notifications.hovered = Some(id),
            Msg::CardUnhover(id) => {
                if self.notifications.hovered == Some(id) {
                    self.notifications.hovered = None;
                }
            }
            Msg::Expand(app) => self.notifications.toggle_expanded(&app, true),
            Msg::Collapse(app) => self.notifications.toggle_expanded(&app, false),
            Msg::ClearApp(app) => {
                let ids = self
                    .notifications
                    .list
                    .iter()
                    .filter(|notification| notification.app == app)
                    .map(|notification| notification.id)
                    .collect();
                self.dismiss(ids, cx);
            }
            Msg::ClearAll => {
                let ids = self.notifications.list.iter().map(|n| n.id).collect();
                self.dismiss(ids, cx);
            }
            Msg::CentreTab(tab) => {
                self.notifications.tab = tab;
                if tab == notify::CentreTab::Today {
                    if let Some(state) = &mut self.today {
                        state.reset_month();
                    }
                    self.refresh_today();
                }
            }
            Msg::MonthStep(step) => {
                if let Some(state) = &mut self.today {
                    state.step_month(step);
                }
            }
            Msg::Timer(minutes) => {
                if let Some(state) = &mut self.today {
                    match minutes {
                        Some(minutes) => state.start_timer(minutes),
                        None => state.timer = None,
                    }
                }
            }
            Msg::Alarm(change) => {
                let current = self.config.current();
                let (hour, minute) =
                    calendar::parse_alarm(current.preference("alarm_time", "07:00"))
                        .unwrap_or((7, 0));
                let mut config = current.clone();
                match change {
                    None => {
                        let on = current.preference("alarm", "off") == "on";
                        config
                            .preferences
                            .insert("alarm".into(), if on { "off" } else { "on" }.into());
                        config
                            .preferences
                            .insert("alarm_time".into(), format!("{hour:02}:{minute:02}"));
                    }
                    Some(delta) => {
                        let total =
                            (i64::from(hour * 60 + minute) + i64::from(delta)).rem_euclid(1440);
                        config.preferences.insert(
                            "alarm_time".into(),
                            format!("{:02}:{:02}", total / 60, total % 60),
                        );
                    }
                }
                if let Err(error) = self.config.save(config) {
                    eprintln!("crystal-shell: cannot save the alarm: {error}");
                }
                self.alarm_rang = None;
            }
            Msg::EndSession(msg) => {
                self.on_end_session(msg, cx);
                return Redraw::None;
            }
            Msg::Media(command) => {
                if let Some(media) = &mut self.media {
                    media.send(command);
                }
                return Redraw::None;
            }
            Msg::NotificationAction(id, index) => {
                let key = self
                    .notifications
                    .get(id)
                    .and_then(|notification| notification.rich.actions.get(index))
                    .map(|(key, _)| key.clone());
                if let Some(key) = key {
                    self.invoke_action(id, key, cx);
                }
                return Redraw::None;
            }
            Msg::ReplyStart(id) => {
                self.notifications.replying = Some((id, String::new()));
                // Replies are typed in the centre, which takes the keyboard.
                if self.panel() != Some(Panel::Centre) {
                    self.set_panel(Some(Panel::Centre), cx);
                }
                self.sync_panel(cx, false);
                cx.invalidate_surface(CENTRE, Redraw::View);
                return Redraw::None;
            }
            Msg::ReplySend => {
                self.send_reply(cx);
                return Redraw::None;
            }
            Msg::ClipboardPaste(id) => {
                self.paste_clipboard_item(id, cx);
                return Redraw::None;
            }
            Msg::ClipboardPin(id, pinned) => {
                let mut args = u64_args(id).to_vec();
                args.push(WireArg::Uint(u32::from(pinned)));
                cx.shell_request(protocol::SHELL_REQ_CLIPBOARD_PIN, args);
                return Redraw::None;
            }
            Msg::ClipboardDelete(id) => {
                cx.shell_request(protocol::SHELL_REQ_CLIPBOARD_DELETE, u64_args(id).to_vec());
                return Redraw::None;
            }
            Msg::ClipboardClear => {
                cx.shell_request(protocol::SHELL_REQ_CLIPBOARD_CLEAR, Vec::new());
                return Redraw::None;
            }
            Msg::Polkit(msg) => {
                self.handle_polkit_msg(msg, cx);
                return Redraw::None;
            }
            Msg::PortalDialog(msg) => {
                if let Some(dialog) = &mut self.portal_dialog {
                    let outcome = dialog.update(msg);
                    self.apply_portal_dialog_outcome(outcome, cx);
                }
                return Redraw::None;
            }
        }
        Redraw::View
    }

    fn on_configure(
        &mut self,
        _surface: SurfaceId,
        _viewport: Size,
        scale: crystal_ui::geom::Scale,
        _text: &crystal_ui::text::TextEngine,
        cx: &mut UpdateCx,
    ) -> Redraw {
        if self.scale != scale {
            self.scale = scale;
            self.sync_wallpaper(cx);
            return Redraw::View;
        }
        Redraw::None
    }

    fn on_buffer_press(
        &mut self,
        surface: SurfaceId,
        button: PointerButton,
        x: f32,
        y: f32,
        cx: &mut UpdateCx,
    ) -> Redraw {
        if surface == WALLPAPER && button == PointerButton::Right {
            self.open_desktop_menu(Point::new(x, y), cx);
        }
        Redraw::None
    }

    fn buffer_has_long_press(&self, surface: SurfaceId) -> bool {
        surface == WALLPAPER && self.compact()
    }

    fn on_buffer_long_press(
        &mut self,
        surface: SurfaceId,
        point: Point,
        cx: &mut UpdateCx,
    ) -> Redraw {
        if self.buffer_has_long_press(surface) {
            self.open_desktop_menu(point, cx);
        }
        Redraw::None
    }

    fn on_protocol(&mut self, opcode: u16, body: &[u8], cx: &mut UpdateCx) -> Redraw {
        let result = match opcode {
            protocol::SHELL_EVT_WINDOWS_CLEAR => {
                self.windows.clear();
                self.window_flags.clear();
                Ok(())
            }
            protocol::SHELL_EVT_WINDOW => self.on_window(body),
            protocol::SHELL_EVT_WINDOW_ICON => self.on_window_icon(body),
            protocol::SHELL_EVT_WINDOW_FLAGS => self.on_window_flags(body),
            protocol::SHELL_EVT_STATE => self.on_state(body, cx),
            protocol::SHELL_EVT_OPEN_PANEL => crystal_wayland::Reader::new(body)
                .uint()
                .map(|panel| self.on_open_panel(panel, cx))
                .map_err(Into::into),
            protocol::SHELL_EVT_WINDOW_MENU => self.on_window_menu(body, cx),
            protocol::SHELL_EVT_A11Y_READING => {
                let mut reader = crystal_wayland::Reader::new(body);
                reader
                    .uint()
                    .and_then(|active| Ok((active, reader.uint()?)))
                    .map(|(active, kinds)| {
                        self.a11y_reading = if active != 0 { kinds } else { 0 };
                    })
                    .map_err(Into::into)
            }
            protocol::SHELL_EVT_MEDIA_KEY => crystal_wayland::Reader::new(body)
                .uint()
                .map(|key| self.on_media_key(key, cx))
                .map_err(Into::into),
            protocol::SHELL_EVT_CLIPBOARD_CLEAR => {
                self.clipboard.items.clear();
                self.clipboard.clamp_selection();
                if self.clipboard_popover.mapped {
                    cx.invalidate_surface(CLIPBOARD, Redraw::View);
                }
                Ok(())
            }
            protocol::SHELL_EVT_CLIPBOARD_ITEM => {
                let res = self.on_clipboard_item(body);
                if self.clipboard_popover.mapped {
                    cx.invalidate_surface(CLIPBOARD, Redraw::View);
                }
                res
            }
            protocol::SHELL_EVT_SHORTCUT_TRIGGERED => {
                let mut reader = crystal_wayland::Reader::new(body);
                reader
                    .uint()
                    .and_then(|id| Ok((id, reader.uint()?)))
                    .map(|(id, pressed)| {
                        if let Some(portal) = &self.portal {
                            portal.shortcut_triggered(id, pressed != 0);
                        }
                    })
                    .map_err(Into::into)
            }
            // xdg_system_bell_v1: the alert sound, silenced like banners.
            protocol::SHELL_EVT_SYSTEM_BELL => {
                if !self.quick().do_not_disturb {
                    self.play_alert();
                }
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(error) = result {
            eprintln!("crystal-shell: invalid crystal_shell_v1 event: {error}");
        }
        // The reading indicator (I8) is drawn from compositor state only.
        if opcode == protocol::SHELL_EVT_STATE || opcode == protocol::SHELL_EVT_A11Y_READING {
            Redraw::View
        } else {
            Redraw::None
        }
    }

    fn on_key(&mut self, surface: SurfaceId, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        if !key.pressed {
            return None;
        }
        let policy = self.motion_policy();
        if surface == MODAL {
            if let Some(modal) = &mut self.polkit_modal {
                let (changed, msg) = modal.key(key);
                if let Some(msg) = msg {
                    self.handle_polkit_msg(msg, cx);
                } else if changed {
                    cx.invalidate_surface(MODAL, Redraw::View);
                }
                return Some(Redraw::None);
            }
            if let Some(msg) = self.end_session.as_ref().and_then(|d| d.key(key)) {
                self.on_end_session(msg, cx);
                return Some(Redraw::None);
            }
            if self.end_session.is_some() {
                return Some(Redraw::None);
            }
            if let Some(dialog) = &mut self.portal_dialog {
                let outcome = dialog.key(key);
                self.apply_portal_dialog_outcome(outcome, cx);
                return Some(Redraw::None);
            }
        }
        if surface == MENU
            && let Some(menu) = &mut self.menu
        {
            let result = menu.key(key, Instant::now(), policy);
            self.apply_menu_result(result, cx);
            return Some(Redraw::None);
        }
        if surface == START && self.panel() == Some(Panel::Start) {
            let redraw = self.on_start_key(key, cx);
            cx.invalidate_surface(START, redraw);
            return Some(Redraw::None);
        }
        if surface == CENTRE
            && self.panel() == Some(Panel::Centre)
            && self.notifications.replying.is_some()
        {
            self.on_reply_key(key, cx);
            return Some(Redraw::None);
        }
        if surface == CLIPBOARD && self.panel() == Some(Panel::Clipboard) {
            let redraw = self.on_clipboard_key(key, cx);
            if redraw != Redraw::None {
                cx.invalidate_surface(CLIPBOARD, redraw);
            }
            return Some(Redraw::None);
        }
        None
    }

    fn on_clipboard(&mut self, text: String, cx: &mut UpdateCx) -> Redraw {
        if let Some(modal) = &mut self.polkit_modal {
            if modal.type_text(&text) {
                cx.invalidate_surface(MODAL, Redraw::View);
            }
            return Redraw::None;
        }
        if let Some(dialog) = &mut self.portal_dialog {
            if dialog.type_text(&text) {
                cx.invalidate_surface(MODAL, Redraw::View);
            }
            return Redraw::None;
        }
        if self.panel() == Some(Panel::Centre)
            && let Some((_, typed)) = self.notifications.replying.as_mut()
        {
            for ch in text.chars().take_while(|ch| *ch != '\n' && *ch != '\r') {
                if !ch.is_control() && typed.chars().count() < notify::MAX_REPLY {
                    typed.push(ch);
                }
            }
            cx.invalidate_surface(CENTRE, Redraw::View);
            return Redraw::None;
        }
        if self.panel() == Some(Panel::Start) {
            for ch in text.chars() {
                if ch == '\n' || ch == '\r' {
                    break;
                }
                self.start.type_char(ch);
            }
            self.load_start_logos();
            cx.invalidate_surface(START, Redraw::View);
        }
        Redraw::None
    }

    fn sources(&self) -> SourceSet<'_> {
        let mut sources = SourceSet::new();
        sources.push(Source::new(SOURCE_CONFIG, self.config_watcher.as_fd()));
        if let Some(watcher) = &self.apps_watcher {
            sources.push(Source::new(SOURCE_APPS, watcher.as_fd()));
        }
        if let Some(polkit) = &self.polkit {
            sources.push(Source::new(SOURCE_POLKIT, polkit.fd()));
        }
        if let Some(portal) = &self.portal {
            sources.push(Source::new(SOURCE_PORTAL, portal.fd()));
        }
        if let Some(fd) = self.radios.as_ref().and_then(|r| r.geo_agent.fd()) {
            sources.push(Source::new(SOURCE_GEO_AGENT, fd));
        }
        if let Some(fd) = self.locator.fd() {
            sources.push(Source::new(SOURCE_LOCATION, fd));
        }
        sources.push(Source::new(SOURCE_NOTIFY, self.notification_waker.as_fd()));
        if let Some(media) = &self.media {
            sources.push(Source::new(SOURCE_MEDIA, media.fd()));
        }
        if let Some(today) = &self.today {
            sources.push(Source::new(SOURCE_TODAY, today.fd()));
        }
        if let Some(fd) = self.crashes.fd() {
            sources.push(Source::new(SOURCE_CRASH, fd));
        }
        if let Some(fd) = self.crashes.report_fd() {
            sources.push(Source::new(SOURCE_CRASH_REPORT, fd));
        }
        if let Some(fd) = self.radios.as_ref().and_then(radios::Radios::fd) {
            sources.push(Source::new(SOURCE_RADIOS, fd));
        }
        if let Some(fd) = self.tray.as_ref().and_then(tray::Tray::fd) {
            sources.push(Source::new(SOURCE_TRAY, fd));
        }
        if let Some(route) = &self.route_status {
            sources.push(Source::new(SOURCE_ROUTE, route.as_fd()));
        }
        if let Some(uevents) = self
            .uevents
            .as_ref()
            .filter(|_| self.uevents_rearm_at.is_none())
        {
            sources.push(Source::new(SOURCE_UEVENT, uevents.as_fd()));
        }
        if let Some(pulse) = &self.pulse {
            sources.push(Source::new(SOURCE_PULSE, pulse.as_fd()));
        }
        if let Some(files) = &self.start.files {
            sources.push(Source::new(SOURCE_SEARCH, files.as_fd()));
        }
        for (index, (_, notifier)) in self.children.iter().enumerate() {
            if let Some(notifier) = notifier {
                sources.push(Source::new(SOURCE_CHILD + index as u32, notifier.as_fd()));
            }
        }
        sources
    }

    fn on_source(&mut self, source_id: u32, cx: &mut UpdateCx) -> Redraw {
        match source_id {
            SOURCE_SEARCH => {
                if self.start.files.as_mut().is_some_and(search::Search::ready)
                    && self.panel() == Some(Panel::Start)
                {
                    cx.invalidate_surface(START, Redraw::View);
                }
                Redraw::None
            }
            SOURCE_CONFIG => {
                match self.config_watcher.changed() {
                    Ok(true) => self.reload_config(cx),
                    Ok(false) => return Redraw::None,
                    Err(error) => eprintln!("crystal-shell: config watch failed: {error}"),
                }
                Redraw::View
            }
            SOURCE_APPS => {
                if let Some(watcher) = &mut self.apps_watcher {
                    match watcher.changed() {
                        Ok(true) => self.refresh_apps(cx),
                        Ok(false) => return Redraw::None,
                        Err(error) => eprintln!("crystal-shell: app watch failed: {error}"),
                    }
                }
                Redraw::None
            }
            SOURCE_POLKIT => {
                self.drain_polkit(cx);
                Redraw::None
            }
            SOURCE_PORTAL => {
                self.drain_portal(cx);
                Redraw::None
            }
            SOURCE_GEO_AGENT => {
                if self
                    .radios
                    .as_mut()
                    .is_some_and(radios::Radios::geo_agent_ready)
                {
                    self.post_location_asked(cx);
                }
                Redraw::None
            }
            SOURCE_LOCATION => {
                if let Some(Some((latitude, longitude))) = self.locator.take() {
                    self.apply_location(latitude, longitude);
                }
                Redraw::None
            }
            SOURCE_RADIOS | SOURCE_ROUTE => {
                if source_id == SOURCE_RADIOS {
                    if !self.radios.as_mut().is_some_and(radios::Radios::ready) {
                        return Redraw::None;
                    }
                    self.post_thunderbolt(cx);
                    self.mirror_radios();
                    self.invalidate_chrome(cx);
                    if self.panel() == Some(Panel::Quick) {
                        cx.invalidate_surface(QUICK, Redraw::View);
                    }
                } else {
                    match self
                        .route_status
                        .as_mut()
                        .map(crystal_sys::route::Monitor::changed)
                    {
                        Some(Ok(true)) => {}
                        Some(Err(_)) => self.route_status = None,
                        _ => return Redraw::None,
                    }
                }
                let network = self.radios.as_ref().and_then(radios::Radios::network);
                if self.status.refresh_network(network) {
                    self.invalidate_chrome(cx);
                    cx.invalidate_surface(QUICK, Redraw::View);
                    // A new network may mean a new place.
                    if self.status.network.is_some()
                        && !self.deterministic
                        && self.config.current().preference("location", "off") == "on"
                    {
                        self.locator.request();
                    }
                }
                Redraw::None
            }
            SOURCE_TRAY => {
                let update = self
                    .tray
                    .as_mut()
                    .map(tray::Tray::ready)
                    .unwrap_or_default();
                if update.changed {
                    self.invalidate_chrome(cx);
                }
                if let Some((spec, anchor)) = update.open_menu {
                    self.open_menu(spec, MenuAnchor::Above(anchor), cx);
                }
                Redraw::None
            }
            SOURCE_UEVENT => {
                let (power, backlight) = self.drain_uevents();
                if power || backlight {
                    let now = Instant::now();
                    let chatty = power
                        && self
                            .last_power_uevent
                            .is_some_and(|last| now.duration_since(last) < UEVENT_CHATTY);
                    if power {
                        self.last_power_uevent = Some(now);
                    }
                    self.uevents_rearm_at = Some(if chatty {
                        self.next_minute
                    } else {
                        now + UEVENT_COOLDOWN
                    });
                }
                if self.refresh_device_status(power, backlight, cx) {
                    self.invalidate_chrome(cx);
                    if self.panel() == Some(Panel::Quick) {
                        cx.invalidate_surface(QUICK, Redraw::View);
                    }
                }
                Redraw::None
            }
            SOURCE_PULSE => {
                let event = self.pulse.as_mut().map(|pulse| pulse.drain());
                let changed = match event {
                    Some(Ok(true)) if self.dragging_volume.is_none() => self.status.refresh_sink(),
                    Some(Err(_)) => {
                        // The server went away; retry on the next minute.
                        self.pulse = None;
                        self.status.sink.take().is_some()
                    }
                    _ => false,
                };
                if changed {
                    self.invalidate_chrome(cx);
                    if self.panel() == Some(Panel::Quick) {
                        cx.invalidate_surface(QUICK, Redraw::View);
                    }
                }
                Redraw::None
            }
            SOURCE_NOTIFY => {
                self.notification_waker.drain();
                // A burst drains in one go; the history holds at most 50,
                // so older events in a longer burst only cycle through it.
                let events: Vec<_> = self
                    .notification_rx
                    .as_ref()
                    .map(|receiver| receiver.try_iter().collect())
                    .unwrap_or_default();
                if !events.is_empty() {
                    self.apply_notification_events(events, cx);
                }
                if let Some(service) = &mut self.notification_service {
                    service.reap();
                }
                Redraw::None
            }
            SOURCE_TODAY => {
                if self.today.as_mut().is_some_and(calendar::Today::collect)
                    && self.panel() == Some(Panel::Centre)
                {
                    cx.invalidate_surface(CENTRE, Redraw::View);
                }
                Redraw::None
            }
            SOURCE_MEDIA => {
                let changed = match self.media.as_mut().map(media::Media::dispatch) {
                    Some(Ok(changed)) => changed,
                    Some(Err(error)) => {
                        eprintln!("crystal-shell: media players unavailable: {error}");
                        self.media = None;
                        true
                    }
                    None => false,
                };
                if changed {
                    self.after_media_change(cx);
                }
                Redraw::None
            }
            SOURCE_CRASH => {
                let crashes = self.crashes.take_new(true);
                self.on_crashes(crashes, cx);
                Redraw::None
            }
            SOURCE_CRASH_REPORT => {
                self.crashes.on_report_exit(Instant::now());
                Redraw::None
            }
            id if id >= SOURCE_CHILD => {
                self.reap_children();
                Redraw::None
            }
            _ => Redraw::None,
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let banner = self.notifications.banner.and_then(|banner| banner.deadline);
        let osd = self.osd.and_then(|osd| osd.deadline);
        Some(
            [
                self.next_frame,
                self.next_usage,
                self.uevents_rearm_at,
                self.critical_shutdown_at,
                self.crashes.next_deadline(),
                banner,
                osd,
                self.today
                    .as_ref()
                    .and_then(|today| today.timer)
                    .map(|(at, _)| at),
                self.menu
                    .as_ref()
                    .and_then(|menu| menu.next_deadline(self.motion_policy())),
            ]
            .into_iter()
            .flatten()
            .fold(self.next_minute, Instant::min),
        )
    }

    fn on_deadline(&mut self, now: Instant, cx: &mut UpdateCx) -> Redraw {
        let policy = self.motion_policy();
        if let Some(menu) = &mut self.menu
            && menu.advance(now, policy)
        {
            cx.invalidate_surface(MENU, Redraw::View);
        }
        if self.notifications.banner_due(now) {
            self.retire_banner(cx);
        }
        if self.osd.is_some_and(|osd| osd.due(now)) {
            self.retire_osd(now, cx);
        }
        if let Some(today) = &mut self.today
            && today.timer_due(now)
        {
            let minutes = today.timer.take().map_or(0, |(_, minutes)| minutes);
            self.ring(
                notify::TIMER_DONE,
                "Timer done".into(),
                format!("Your {minutes}-minute timer has ended."),
                cx,
            );
        }
        self.crashes.on_deadline(now);
        if self.critical_shutdown_at.is_some_and(|due| now >= due) {
            self.critical_shutdown_at = None;
            if self.status.battery.is_some_and(|battery| {
                !battery.charging && battery.percent <= CRITICAL_BATTERY_PERCENT
            }) {
                self.critical_shutdown_triggered = true;
                self.power(Power::ShutDown, cx);
                return Redraw::None;
            }
        }
        if self.next_frame.is_some_and(|frame| now >= frame) {
            self.animate(now, cx);
        }
        if self.next_usage.is_some_and(|due| now >= due) {
            if !self.usage_live() {
                self.next_usage = None;
                self.usage_asleep = false;
            } else if cx.frame_unseen() {
                // Display is blanked or another VT is active: stop waking
                // every 2s until the compositor presents a frame again.
                self.next_usage = None;
                self.usage_asleep = true;
            } else {
                self.next_usage = Some(now + USAGE_REFRESH);
                if self.panel() == Some(Panel::Usage) {
                    if self.usage.sample(&self.apps, self.deterministic) {
                        self.invalidate_chrome(cx);
                        cx.invalidate_surface(USAGE, Redraw::View);
                    }
                } else if self.usage.sample_tray(self.deterministic) {
                    self.invalidate_chrome(cx);
                }
            }
        }
        // On the minute the catch-up below re-arms and re-reads instead.
        if self.uevents_rearm_at.is_some_and(|due| now >= due) && now < self.next_minute {
            self.uevents_rearm_at = None;
            let _ = self.drain_uevents();
            if self.refresh_device_status(true, true, cx) {
                self.invalidate_chrome(cx);
                if self.panel() == Some(Panel::Quick) {
                    cx.invalidate_surface(QUICK, Redraw::View);
                }
            }
        }
        if now < self.next_minute {
            return Redraw::None;
        }
        self.next_minute = next_minute_boundary();
        self.check_alarm(cx);
        self.reap_children();
        if let Some(service) = &mut self.notification_service {
            service.minute();
        }
        taskbar::forget_path_lookups();
        let mut changed = self
            .status
            .refresh_clock(self.config.current().preference("clock_24h", "on") == "on");
        if self.uevents.is_some() {
            let _ = self.drain_uevents();
            self.uevents_rearm_at = None;
        }
        changed |= self.refresh_device_status(true, true, cx);
        if self.pulse.is_none() && !self.deterministic {
            self.pulse = crystal_ui::pulse::Subscription::connect().ok();
            changed |= self.status.refresh_sink();
        }
        if self
            .radios
            .as_mut()
            .is_some_and(radios::Radios::reconnect_if_lost)
        {
            changed = true;
        }
        if self
            .tray
            .as_mut()
            .is_some_and(tray::Tray::reconnect_if_lost)
        {
            changed = true;
        }
        self.check_auto_saver(cx);
        self.sync_wallpaper(cx);
        if !self.compact() {
            let usage_changed = if self.panel() == Some(Panel::Usage) {
                self.usage.sample(&self.apps, self.deterministic)
            } else {
                self.usage.sample_tray(self.deterministic)
            };
            if usage_changed {
                changed = true;
                if self.panel() == Some(Panel::Usage) {
                    cx.invalidate_surface(USAGE, Redraw::View);
                }
            }
        }
        if changed {
            self.invalidate_chrome(cx);
            cx.invalidate_surface(QUICK, Redraw::View);
        }
        if self.panel() == Some(Panel::Centre) {
            // The clock and date tick; relative times do not.
            self.notifications.date = status::long_date();
            cx.invalidate_surface(CENTRE, Redraw::View);
        }
        Redraw::None
    }

    fn on_frame_shown(&mut self, surface: SurfaceId, _: &mut UpdateCx) -> Redraw {
        if surface != TASKBAR || !std::mem::take(&mut self.usage_asleep) {
            return Redraw::None;
        }
        if self.usage_live() {
            self.next_usage = Some(Instant::now() + USAGE_REFRESH);
        }
        Redraw::None
    }
}

fn main() -> Result<()> {
    // Surface buffers are large; give them back to the system when freed.
    let _ = crystal_sys::process::return_large_allocations();
    let fd: RawFd = std::env::var("CRYSTAL_SHELL_FD")?.parse()?;
    // crystal-comp passes its authenticated socket; apps launched by the
    // shell must never inherit it (it is taken close-on-exec).
    let stream = crystal_sys::net::take_inherited_stream(fd)?;
    let deterministic = std::env::var_os("CRYSTAL_DETERMINISTIC").is_some();
    let apps = apps::discover_apps();
    // The first sample gives memory at once; CPU needs a second one.
    let mut first_usage = usage::Usage::default();
    first_usage.sample(&apps, deterministic);
    eprintln!("crystal-shell: discovered {} applications", apps.len());
    let (config, config_error) = ConfigStore::open_resilient(crystal_config::config_path()?)?;
    let config_watcher = ConfigWatcher::new(config.path())?;
    let notification_waker = Arc::new(crystal_sys::poll::Waker::new()?);
    let notification_filter = Arc::new(crystal_ui::dbus::NotificationFilter::default());
    let (notification_tx, notification_rx) = std::sync::mpsc::channel();
    let notification_outbox = (!deterministic)
        .then(|| crystal_ui::dbus::NotificationOutbox::new().ok())
        .flatten()
        .map(Arc::new);
    let notification_service = notification_outbox.as_ref().map(|outbox| {
        notify_service::Service::spawn(
            notification_tx,
            Arc::clone(&notification_waker),
            Arc::clone(&notification_filter),
            Arc::clone(outbox),
        )
    });
    let applied_quick = config.current().quick;
    let location_on = config.current().preference("location", "off") == "on";
    if applied_quick.power_saver && !deterministic {
        follow_power_saver(true);
    }
    if !deterministic {
        // Export WAYLAND_DISPLAY (and DISPLAY when XWayland is active) to
        // systemd --user and the D-Bus activation environment so portal
        // backends (xdg-desktop-portal, crystal-capture)
        // and portal-launched apps (e.g. Lattice from Flatpak OpenURI/OpenDirectory)
        // can connect to the compositor.
        let mut display_env = Vec::new();
        for key in ["WAYLAND_DISPLAY", "DISPLAY"] {
            if let Ok(value) = std::env::var(key)
                && !value.is_empty()
            {
                display_env.push((key.to_owned(), value));
            }
        }
        if !display_env.is_empty() {
            let _ = std::thread::Builder::new()
                .name("shell-env-sync".into())
                .spawn(move || {
                    let _ = crystal_ui::dbus::system::update_session_environment(
                        &display_env,
                        &[],
                        false,
                    );
                });
        }
    }
    let portal = (!deterministic).then(portal::Portal::start).flatten();
    let polkit = (!deterministic).then(polkit::PolkitAgent::start).flatten();
    let shell = Shell {
        portal,
        end_session: None,
        today: calendar::Today::new().ok(),
        alarm_rang: None,
        media: (!deterministic)
            .then(|| media::Media::start().ok())
            .flatten(),
        polkit,
        polkit_modal: None,
        portal_dialog: None,
        modal_mapped: false,
        portal_notif_ids: HashMap::new(),
        next_portal_notif_id: 0x8000_0000,
        theme_tokens: None,
        exported_look: None,
        applied_environment: None,
        config,
        config_watcher,
        apps_watcher: (!deterministic).then(AppWatcher::open).flatten(),
        config_error: config_error.map(|e| e.to_string()),
        applied_quick,
        deterministic,
        animations_env: std::env::var_os("CRYSTAL_DISABLE_ANIMATIONS").is_none(),
        system_session: std::env::var_os("CRYSTAL_SYSTEM_SESSION").is_some(),
        apps,
        windows: Vec::new(),
        a11y_reading: 0,
        logos: HashMap::new(),
        logo_files: HashMap::new(),
        window_icons: HashMap::new(),
        window_flags: HashMap::new(),
        process_origins: HashMap::new(),
        focus: (0, 0),
        workspace: 0,
        occupancy: 0,
        layout: Layout::Tiling,
        phone: PhoneMode::Off,
        phone_initialized: false,
        status_strip_mapped: false,
        dock_fade: Fade::settled(1.0),
        dock_y: None,
        output: (0, 0),
        radios: (!deterministic).then(|| radios::Radios::open(location_on)),
        locator: location::Locator::default(),
        tray: (!deterministic).then(tray::Tray::open),
        // Only "is a wired link up" is shown, so address events (IPv6
        // lifetime refreshes every few dozen seconds) must not wake it.
        route_status: (!deterministic)
            .then(|| crystal_sys::route::Monitor::links_only().ok())
            .flatten(),
        status: Status::read(),
        uevents: (!deterministic)
            .then(|| crystal_sys::uevent::UeventSocket::open().ok())
            .flatten(),
        uevents_rearm_at: None,
        last_power_uevent: None,
        pulse: (!deterministic)
            .then(|| crystal_ui::pulse::Subscription::connect().ok())
            .flatten(),
        taskbar_drag: None,
        swallow_taskbar_click: false,
        taskbar_slides: HashMap::new(),
        dragging_brightness: None,
        dragging_volume: None,
        start_popover: Popover::new(START),
        quick_popover: Popover::new(QUICK),
        centre_popover: Popover::new(CENTRE),
        usage_popover: Popover::new(USAGE),
        clipboard_popover: Popover::new(CLIPBOARD),
        clipboard: clipboard::ClipboardState::default(),
        usage: first_usage,
        start: start::StartState::default(),
        menu: None,
        notifications: Notifications::default(),
        banner_mapped: false,
        banner_fade: Fade::settled(0.0),
        osd: None,
        osd_mapped: false,
        osd_fade: Fade::settled(0.0),
        unsaved_volume: None,
        unsaved_brightness: None,
        notification_rx: Some(notification_rx),
        notification_waker,
        notification_filter,
        notification_service,
        notification_outbox,
        history_saved: None,
        save_history: !deterministic,
        lock_info_sent: None,
        children: Vec::new(),
        crashes: if deterministic {
            crash::Crashes::default()
        } else {
            crash::Crashes::open()
        },
        next_minute: next_minute_boundary(),
        next_frame: None,
        next_usage: (!deterministic).then(|| Instant::now() + USAGE_REFRESH),
        usage_asleep: false,
        wallpaper_applied: None,
        scale: crystal_ui::geom::Scale::ONE,
        sent_panel: None,
        pending_open: std::env::var("CRYSTAL_OPEN_PANEL").ok(),
        pending_desktop_menu: std::env::var_os("CRYSTAL_OPEN_DESKTOP_MENU").is_some(),
        auto_saver_armed: true,
        auto_saver_off_armed: true,
        low_battery_armed: true,
        critical_shutdown_at: None,
        critical_shutdown_triggered: false,
    };
    let options = RunOptions {
        stream: Some(Arc::new(stream)),
        ..RunOptions::default()
    };
    crystal_ui::run_with_options(
        Shell::shell_spec(protocol::ROLE_PANEL, (1, TASKBAR_SURFACE_HEIGHT), (0, 0)),
        options,
        shell,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;

fn follow_power_saver(on: bool) {
    let _ = std::thread::Builder::new()
        .name("shell-power-mode".into())
        .spawn(move || {
            if let Err(error) = crystal_ui::dbus::power_profiles::follow_power_saver(on) {
                eprintln!("crystal-shell: cannot switch the power mode: {error}");
            }
        });
}
