//! Trusted Crystal desktop shell (`plan/design.md`): wallpaper,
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
mod agent_consent;
mod alerts;
mod calendar;
mod clipboard;
mod crash;
mod dialogs;
mod geo_agent;
mod levels;
mod location;
mod media;
mod menu;
mod notify;
mod notify_service;
mod osd;
mod overlays;
mod pins;
mod polkit;
mod power;
mod quick;
mod radios;
mod recent;
mod screens;
mod search;
mod session_end;
mod start;
mod status;
mod taskbar;
mod theme_export;
mod tray;
mod update;
mod usage;
mod windows;
use crystal_ui::runner::{self, Launch};
use crystal_ui::wallpaper;

use apps::AppEntry;
use crystal_config::{ConfigError, QuickSettings};
use crystal_renderer::Theme;
use crystal_sys::fd::{AsFd, OwnedFd, RawFd};
use crystal_ui::anim::{
    BANNER_IN_DURATION, BANNER_OUT_DURATION, MotionPolicy, POPOVER_DURATION, Tween,
};
use crystal_ui::appicon::IconFile;
use crystal_ui::config::Settings;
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
    pub use crystal_wayland::protocol::*;

    /// `state.layout` modes.
    pub const LAYOUT_TILING: u32 = 0;
    pub const LAYOUT_FLOATING: u32 = 1;

    /// `crystal_shell_v1` surface roles.
    pub const ROLE_WALLPAPER: u32 = 0;
    pub const ROLE_PANEL: u32 = 2;
    pub const ROLE_OVERLAY: u32 = 3;
    pub const ROLE_NOTIFICATION: u32 = 4;
    pub const ROLE_POPOVER: u32 = 5;

    /// `reserve_edge` edges.
    pub const EDGE_BOTTOM: u32 = 3;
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

/// How the screen reader and the AI connection name each shell surface.
fn surface_title(id: SurfaceId) -> &'static str {
    match id {
        TASKBAR => "Taskbar",
        WALLPAPER => "Wallpaper",
        START => "Start",
        QUICK => "Quick Settings",
        MENU => "Menu",
        BANNER => "Notification",
        CENTRE => "Notification centre",
        STATUS_STRIP => "Status bar",
        USAGE => "Usage",
        CLIPBOARD => "Clipboard history",
        OSD => "Volume and brightness",
        MODAL => "Dialog",
        _ => "Shell",
    }
}

/// The taskbar and the phone's status strip are fixed-height bars: like
/// Windows' taskbar, they follow Text size only up to Larger (130%), and
/// the magnifier or display scale enlarges them further. Panels, menus,
/// and banners take the full size.
use crystal_ui::widgets::LARGE_TEXT_SCALE;

const TEXT_SCALE_LIMITS: &[(SurfaceId, f32)] = &[(TASKBAR, 1.3), (STATUS_STRIP, 1.3)];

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
/// Desktop taskbar hover magnification transition duration.
const TASKBAR_HOVER_DURATION: Duration = Duration::from_millis(140);
/// Popovers rise this far while they fade in.
const POPOVER_RISE: f32 = 8.0;
/// The usage panel's glass width (`plan/design.md`).
const USAGE_WIDTH: u32 = 320;
/// Live refresh interval while the usage panel is open.
const USAGE_REFRESH: Duration = Duration::from_secs(2);
/// Cooldown before re-arming kernel uevents after a power or backlight event:
/// coalesces bursts (including AC-before-battery EC lag) without stalling for
/// a full minute.
const UEVENT_COOLDOWN: Duration = Duration::from_secs(2);
/// A power uevent this soon after the previous one marks a chatty battery
/// driver (some report every half second): uevents then stay disarmed until
/// the minute, and stay so while reports keep queueing, so it costs no
/// wakeup beyond the minute's.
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
/// The portal file chooser's folder or preview reader finished.
const SOURCE_PORTAL_DIALOG: u32 = 18;
/// The end-session inhibitor check finished.
const SOURCE_END_CHECK: u32 = 19;
/// The levels worker's answers (the microphone mute key).
const SOURCE_LEVELS: u32 = 20;
const SOURCE_CHILD: u32 = 100;
/// The shell's own notice that a wallpaper could not be shown. D-Bus ids
/// count up from 1 and portal ids start at 0x8000_0000.
const WALLPAPER_NOTICE_ID: u32 = 0x7fff_ff00;
/// Children whose exit wakes the shell; more are reaped on the minute.
/// Kept at 12 so the shell's fixed sources (19) plus watched children stay
/// well within `MAX_FDS - 3`.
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
    /// Pointer entered a desktop taskbar item (drives subtle hover magnification).
    TaskbarHover(String),
    /// Pointer left a desktop taskbar item.
    TaskbarUnhover(String),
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
    /// The AI connection prompt's buttons.
    AgentConsent(agent_consent::ConsentMsg),
    /// The reading indicator's robot: end every AI connection session.
    EndAgentSessions,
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

/// The policy for retargeting a fade whose duration the shell already
/// resolved (`Shell::motion_duration`, zero when animations are off).
const RESOLVED: MotionPolicy = MotionPolicy {
    animations: true,
    reduce_motion: false,
    power_saver: false,
};

/// One popover surface (Start or Quick Settings) and its motion.
struct Popover {
    id: SurfaceId,
    open: bool,
    mapped: bool,
    fade: Tween,
    /// Opening glass refraction shimmer progress (`0.0..=1.0`), `None` once settled.
    shimmer: Option<f32>,
}

impl Popover {
    fn new(id: SurfaceId) -> Self {
        Self {
            id,
            open: false,
            mapped: false,
            fade: Tween::settled(0.0),
            shimmer: None,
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
    /// Restart or shutdown waiting for logind's inhibitors, read off the
    /// UI thread, with the apps' own blockers already known.
    end_check: Option<(
        Power,
        Vec<session_end::Blocker>,
        crystal_ui::task::Task<Vec<session_end::Blocker>>,
    )>,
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
    /// AI connection sessions waiting for the person's answer; the first is
    /// shown (above portal dialogs, below Polkit).
    agent_prompts: std::collections::VecDeque<agent_consent::AgentConsent>,
    /// Whether `MODAL` overlay surface is currently open.
    modal_mapped: bool,
    /// Mapping from portal `(app_id, notification_id)` to Crystal notification id.
    portal_notif_ids: HashMap<(String, String), u32>,
    next_portal_notif_id: u32,
    /// The last theme the compositor sent, and the look exported from it.
    theme_tokens: Option<crystal_renderer::Tokens>,
    exported_look: Option<theme_export::Look>,
    config: Settings,
    apps_watcher: Option<AppWatcher>,
    config_error: Option<String>,
    applied_quick: QuickSettings,
    /// The variables handed to children and the session, once set.
    applied_environment: Option<Vec<(&'static str, Option<String>)>>,
    deterministic: bool,
    system_session: bool,
    pub apps: Vec<AppEntry>,
    /// Installed apps left out of `apps` (past `apps::MAX_APPS`).
    pub apps_omitted: usize,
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
    dock_fade: Tween,
    dock_y: Option<i32>,
    pub output: (u32, u32),
    /// Every display, the primary first (`crystal_shell_v1.screens`).
    pub screens: Vec<screens::Screen>,
    /// The display with the focus: panels open there.
    pub focused_screen: usize,
    /// The display the open panel opened on.
    panel_screen: usize,
    /// Taskbars shown, the primary's included.
    mapped_screen_bars: usize,
    pub status: Status,
    /// NetworkManager, BlueZ, and logind on the system bus.
    radios: Option<radios::Radios>,
    /// Applies volume, mute and brightness off the UI thread.
    levels: levels::Levels,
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
    /// Currently hovered desktop taskbar item key, for subtle hover magnification.
    pub taskbar_hover: Option<String>,
    /// Magnification factor tweens (`0.0..=1.0`) for desktop taskbar items, by key.
    pub taskbar_magnify: HashMap<String, crystal_ui::anim::Tween>,
    /// Whether any taskbar hover magnification tween still needs frames.
    pub taskbar_magnify_animating: bool,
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
    banner_fade: Tween,
    /// The level OSD while it shows, and its fade (opacity 0–1).
    pub osd: Option<osd::Osd>,
    osd_mapped: bool,
    osd_fade: Tween,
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
    /// The taskbar holds the keyboard (`Super+Shift+T`) until Esc, an
    /// activation, or another panel.
    taskbar_keyboard: bool,
    /// Tab moved Start's keyboard focus off the search to a button.
    start_tabbed: bool,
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
    /// The `MODAL` overlay: the first waiting dialog.
    pub(crate) fn modal_view(&self) -> Node<Msg> {
        let viewport = Size::new(self.output.0 as f32, self.output.1 as f32);
        // Sign-in, AI connection, and power prompts are the person's alone:
        // the agent never sees them (I6), so it cannot answer them.
        if let Some(modal) = &self.polkit_modal {
            modal.view(viewport).person_only()
        } else if let Some(prompt) = self.agent_prompts.front() {
            prompt.view(viewport).person_only()
        } else if let Some(dialog) = &self.end_session {
            dialog.view(viewport).person_only()
        } else if let Some(dialog) = &self.portal_dialog {
            let bp = if self.compact() {
                crystal_ui::Breakpoint::Compact
            } else {
                crystal_ui::Breakpoint::Desktop
            };
            dialog.view(viewport, bp)
        } else {
            Node::column(Vec::new())
        }
    }

    pub fn quick(&self) -> &QuickSettings {
        &self.config.current().quick
    }

    pub fn compact(&self) -> bool {
        self.output.0 > 0 && (self.output.0 as f32) < crystal_ui::event::COMPACT_MAX_WIDTH
    }

    fn animations(&self) -> bool {
        self.motion_policy().enabled()
    }

    fn motion_policy(&self) -> MotionPolicy {
        self.config.motion_policy()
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
        let web = [std::ffi::OsStr::new(apps::WEB_ACCESSIBILITY_ARG)];
        let extra: Vec<&std::ffi::OsStr> =
            if self.web_accessibility() && apps::is_chromium_command(&app.command) {
                web.iter().chain(extra).copied().collect()
            } else {
                extra.to_vec()
            };
        self.track(apps::launch(app, &extra), &app.name);
    }

    /// Whether Chromium-based browsers start with their pages exposed: the
    /// screen reader or the AI connection is switched on. (A browser that
    /// was already running keeps what it started with.)
    fn web_accessibility(&self) -> bool {
        let config = self.config.current();
        config.accessibility.screen_reader || config.assistant.enabled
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
            Ok(Some(Launch::Confirm { .. })) => self.launch_id(
                "crystal.lattice",
                &[std::ffi::OsStr::new("--run"), path.as_os_str()],
            ),
            Ok(None) => eprintln!("crystal-shell: {} is not a program", path.display()),
            Err(error) => eprintln!("crystal-shell: cannot run {}: {error}", path.display()),
        }
    }

    /// An AI connection session's `launch`: only an entry Start lists,
    /// never a path or a command (`agent_consent::find_app`).
    fn launch_for_agent(&mut self, query: &str) -> bool {
        if self.deterministic {
            return false;
        }
        let Some(app) = agent_consent::find_app(&self.apps, query).cloned() else {
            return false;
        };
        self.spawn(&app, &[]);
        true
    }

    /// The person answered the AI connection prompt shown first.
    fn answer_agent_prompt(&mut self, msg: agent_consent::ConsentMsg, cx: &mut UpdateCx) {
        let Some(prompt) = self.agent_prompts.pop_front() else {
            return;
        };
        cx.shell_request(
            protocol::SHELL_REQ_AGENT_CONSENT_ANSWER,
            vec![WireArg::Uint(prompt.session), WireArg::Uint(msg.grant())],
        );
        self.sync_modal(cx);
    }

    fn launch_id(&mut self, id: &str, extra: &[&std::ffi::OsStr]) {
        if taskbar::is_program(id) {
            self.run_program(id);
            return;
        }
        if let Some(app_id) = taskbar::flatpak_id(id) {
            let mut command = std::process::Command::new("flatpak");
            command.arg("run").arg(app_id);
            if self.web_accessibility() && apps::is_chromium_flatpak(app_id) {
                command.arg(apps::WEB_ACCESSIBILITY_ARG);
            }
            command.args(extra);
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
        self.levels.send(levels::Change::Brightness(percent));
    }

    /// Applies volume and brightness that another program (Refract) wrote
    /// to the configuration.
    fn apply_quick_from_config(&mut self) {
        self.apply_wifi_from_config();
        self.apply_power_mode();
        let quick = *self.quick();
        if quick.volume != self.applied_quick.volume
            && let Some(sink) = self.status.sink.clone()
        {
            self.levels.send(levels::Change::Volume(sink, quick.volume));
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

    /// A configuration from the runner: read from disk, or saved here.
    fn reload_config(&mut self, config: &Settings, cx: &mut UpdateCx) {
        let layout_before = self
            .config
            .current()
            .preference("window_layout", "")
            .to_owned();
        let changed = self.config.current() != config.current();
        self.config = config.clone();
        if config.file_is_valid() {
            self.config_error = None;
        }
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
        self.follow_config(cx);
    }

    /// After a reload, good or not: what follows the configuration.
    fn follow_config(&mut self, cx: &mut UpdateCx) {
        self.export_look();
        self.apply_environment();
        self.apply_notification_filter();
        self.sync_lock_info(cx);
        self.sync_config_error(cx);
        if self.panel() == Some(Panel::Centre) {
            cx.invalidate_surface(CENTRE, Redraw::View);
        }
        self.sync_wallpaper(cx);
    }

    // ── Surfaces ────────────────────────────────────────────────────────

    fn shell_spec(id: SurfaceId, role: u32, size: (u32, u32), position: (i32, i32)) -> SurfaceSpec {
        SurfaceSpec {
            role: SurfaceRoleSpec::Shell {
                role,
                position,
                title: surface_title(id),
            },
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
                    Self::shell_spec(STATUS_STRIP, protocol::ROLE_PANEL, size, (0, 0)),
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
        self.invalidate_taskbars(cx);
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
        let (pixels, error) = wallpaper::load(phys_w, phys_h, &wanted.0);
        cx.resize_surface(WALLPAPER, logical_w, logical_h);
        cx.commit_buffer(WALLPAPER, phys_w, phys_h, false, pixels);
        // Said once per picture, not on every resize.
        let new_picture = self
            .wallpaper_applied
            .as_ref()
            .is_none_or(|(applied, _)| *applied != wanted.0);
        self.wallpaper_applied = Some(wanted);
        if let Some(error) = error
            && new_picture
            && !self.deterministic
        {
            let incoming = crystal_ui::dbus::IncomingNotification {
                id: WALLPAPER_NOTICE_ID,
                app: "Wallpaper".into(),
                desktop_entry: "crystal.refract".into(),
                summary: "Wallpaper not shown".into(),
                body: error,
                ..Default::default()
            };
            self.apply_notification_events(
                [crystal_ui::dbus::NotificationEvent::Show(Box::new(
                    incoming,
                ))],
                cx,
            );
        }
    }

    /// Where a popover's surface goes, `away` (0–1) of the way through its
    /// opening motion from the end: Start and Quick Settings sit 8px above
    /// the taskbar/dock and rise into place (on phones Quick Settings sits
    /// under the top status strip); the centre sits at the top and drops into
    /// place.
    fn popover_fit(&self, panel: Panel, away: f32) -> Fit {
        let compact = self.compact();
        let (origin_x, origin_y, width, height) = self.panel_screen_rect();
        let (width, height) = (width as i32, height as i32);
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
                x: origin_x + x - SHADOW_SIDE,
                y: origin_y + top - SHADOW_TOP - (away * notify::CENTRE_DROP).round() as i32,
                from_bottom: false,
            };
        }
        let reserve = if compact {
            Theme::PHONE_TASKBAR_RESERVE
        } else {
            Theme::TASKBAR_RESERVE
        };
        Fit {
            x: origin_x + x - SHADOW_SIDE,
            y: origin_y + height - reserve as i32
                + SHADOW_BOTTOM
                + (away * POPOVER_RISE).round() as i32,
            from_bottom: true,
        }
    }

    pub fn popover_surface_width(&self, panel: Panel) -> u32 {
        let width = match panel {
            // Large text widens the centre on the desktop so the title and
            // cards keep their lines (phones already use the full width).
            Panel::Centre
                if !self.compact() && crystal_ui::text::view_text_scale() > LARGE_TEXT_SCALE =>
            {
                let normal = notify::widths(self.output.0, false).1;
                let wide = (normal as f32 * 1.75) as u32;
                wide.min(self.output.0.saturating_sub(Theme::TASKBAR_MARGIN * 2))
                    .max(normal)
            }
            Panel::Centre => notify::widths(self.output.0, self.compact()).1,
            _ if self.compact() => self.output.0.saturating_sub(16),
            Panel::Start if crystal_ui::text::view_text_scale() > LARGE_TEXT_SCALE => {
                let wide = (Theme::START_WIDTH as f32 * 1.4).round() as u32;
                wide.min(self.output.0.saturating_sub(Theme::TASKBAR_MARGIN * 2))
                    .max(Theme::START_WIDTH)
            }
            Panel::Start => Theme::START_WIDTH,
            // Large text widens Quick Settings so its tiles stay two
            // across and the panel fits the screen.
            Panel::Quick if crystal_ui::text::view_text_scale() > LARGE_TEXT_SCALE => {
                let wide = (Theme::QUICK_SETTINGS_WIDTH as f32 * 1.75) as u32;
                wide.min(self.output.0.saturating_sub(Theme::TASKBAR_MARGIN * 2))
                    .max(Theme::QUICK_SETTINGS_WIDTH)
            }
            Panel::Quick => Theme::QUICK_SETTINGS_WIDTH,
            Panel::Usage if crystal_ui::text::view_text_scale() > LARGE_TEXT_SCALE => {
                let wide = (USAGE_WIDTH as f32 * 1.75) as u32;
                wide.min(self.output.0.saturating_sub(Theme::TASKBAR_MARGIN * 2))
                    .max(USAGE_WIDTH)
            }
            Panel::Usage => USAGE_WIDTH,
            Panel::Clipboard if crystal_ui::text::view_text_scale() > LARGE_TEXT_SCALE => {
                let wide = (clipboard::WIDTH as f32 * 1.5) as u32;
                wide.min(self.output.0.saturating_sub(Theme::TASKBAR_MARGIN * 2))
                    .max(clipboard::WIDTH)
            }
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
        self.taskbar_keyboard = false;
        // A panel opens on the display with the focus (the one clicked).
        if panel.is_some() && self.panel().is_none() {
            self.panel_screen = self.focused_screen;
        }
        self.start_tabbed = false;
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
                .retarget(if open { 1.0 } else { 0.0 }, now, duration, RESOLVED);
            if open && !popover.mapped {
                popover.mapped = true;
                let id = popover.id;
                cx.open_surface(
                    id,
                    Self::shell_spec(id, protocol::ROLE_POPOVER, (width, 1), (0, 0)),
                );
            }
            if open && which == Panel::Start {
                // The inotify watch keeps the list current; scan again
                // here only when it could not be set up.
                if !self.deterministic && self.apps_watcher.is_none() {
                    let discovery = apps::discover();
                    self.apps = discovery.apps;
                    self.apps_omitted = discovery.omitted;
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
                self.next_usage = open.then(|| now + USAGE_REFRESH);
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
            self.banner_fade = Tween::settled(0.0);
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
        let magnify = self.animate_taskbar_magnify(now, cx);
        self.next_frame = (popovers || banner || osd || dock || slides || magnify)
            .then(|| now + self.motion_policy().frame_interval());
    }

    /// Redraws the taskbar while hover magnification tweens run. Stops waking
    /// once every hovered item settles (zero idle wakeups).
    fn animate_taskbar_magnify(&mut self, now: Instant, cx: &mut UpdateCx) -> bool {
        if !self.taskbar_magnify_animating {
            return false;
        }
        self.taskbar_magnify
            .retain(|_, tween| tween.is_active(now) || tween.value(now) > 0.001);
        self.invalidate_taskbars(cx);
        self.taskbar_magnify_animating = self
            .taskbar_magnify
            .values()
            .any(|tween| tween.is_active(now));
        self.taskbar_magnify_animating
    }

    /// Starts or updates hover magnification tweens for the desktop taskbar.
    pub(crate) fn update_taskbar_magnify(&mut self, now: Instant) {
        let policy = self.motion_policy();
        let targets = taskbar::hover_targets(self);
        let valid_keys: std::collections::HashSet<&str> =
            targets.iter().map(|(key, _)| key.as_str()).collect();
        self.taskbar_magnify
            .retain(|key, _| valid_keys.contains(key.as_str()));
        for (key, target) in targets {
            let current = self
                .taskbar_magnify
                .get(&key)
                .map_or(0.0, |tween| tween.value(now));
            if (current - target).abs() < 0.005 {
                if target <= 0.001 {
                    self.taskbar_magnify.remove(&key);
                }
                continue;
            }
            let tween = crystal_ui::anim::Tween::start(
                current,
                target,
                now,
                TASKBAR_HOVER_DURATION,
                policy,
            );
            if tween.is_active(now) || tween.value(now) > 0.001 {
                self.taskbar_magnify.insert(key, tween);
            } else {
                self.taskbar_magnify.remove(&key);
            }
        }
        self.taskbar_magnify_animating = self
            .taskbar_magnify
            .values()
            .any(|tween| tween.is_active(now));
        if self.taskbar_magnify_animating {
            self.next_frame = Some(self.next_frame.map_or(now, |frame| frame.min(now)));
        }
    }

    /// Redraws the taskbar while apps slide. Returns whether one still moves.
    fn animate_taskbar_slides(&mut self, now: Instant, cx: &mut UpdateCx) -> bool {
        if self.taskbar_slides.is_empty() {
            return false;
        }
        self.taskbar_slides.retain(|_, slide| slide.is_active(now));
        self.invalidate_taskbars(cx);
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
            let running = self.dock_fade.is_active(now);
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

    /// Opening glass refraction shimmer progress for `which`, or `None` when
    /// settled, closing, or with motion disabled.
    pub(crate) fn popover_shimmer(&self, which: Panel) -> Option<f32> {
        self.popover(which).shimmer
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
            let (id, open, running) = (popover.id, popover.open, popover.fade.is_active(now));
            running_any |= running;
            if !open && !running {
                cx.close_surface(id);
                let popover = self.popover_mut(which);
                popover.mapped = false;
                popover.shimmer = None;
                continue;
            }
            let next_shimmer = (open && running).then_some(value);
            if self.popover(which).shimmer != next_shimmer {
                self.popover_mut(which).shimmer = next_shimmer;
                cx.invalidate_surface(id, Redraw::View);
            }
            cx.set_surface_opacity(id, value);
            cx.fit_surface(id, self.popover_fit(which, 1.0 - value));
        }
        running_any
    }

    // ── Banner ──────────────────────────────────────────────────────────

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
                // Both take the keyboard so Tab, Enter, Space, and the
                // arrows reach every control (WCAG 2.1.1).
                (false, Some(Panel::Quick)) => (protocol::PANEL_QUICK_SETTINGS, true),
                (false, Some(Panel::Centre)) => (protocol::PANEL_NOTIFICATION_CENTRE, true),
                (false, Some(Panel::Usage)) => (protocol::PANEL_USAGE, false),
                (false, Some(Panel::Clipboard)) => (protocol::PANEL_CLIPBOARD, true),
                (false, None) if self.taskbar_keyboard => (protocol::PANEL_TASKBAR, true),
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
                protocol::PANEL_QUICK_SETTINGS => QUICK,
                protocol::PANEL_TASKBAR => TASKBAR,
                _ => START,
            })
        } else {
            WireArg::Uint(0)
        });
        cx.shell_request(protocol::SHELL_REQ_SET_ACTIVE_PANEL, args);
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
                Self::shell_spec(MENU, protocol::ROLE_OVERLAY, self.output, (0, 0)),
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

    /// Gives the keyboard back from the taskbar.
    fn release_taskbar(&mut self, cx: &mut UpdateCx) {
        self.taskbar_keyboard = false;
        self.sync_panel(cx, false);
    }

    fn close_all(&mut self, cx: &mut UpdateCx) {
        self.close_menu(cx);
        self.set_panel(None, cx);
    }

    // ── Compositor events ───────────────────────────────────────────────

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
            protocol::PANEL_TASKBAR => {
                self.close_all(cx);
                self.taskbar_keyboard = true;
            }
            protocol::PANEL_SWITCHER => {
                self.close_all(cx);
                if self.notifications.banner.is_some() {
                    self.notifications.banner = None;
                    self.banner_fade = Tween::settled(0.0);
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
                || Node::column(Vec::new()),
                |menu| {
                    let height = if self.compact() {
                        self.output.1
                    } else {
                        self.output.1.saturating_sub(Theme::TASKBAR_RESERVE)
                    };
                    menu.view(Size::new(self.output.0 as f32, height as f32), Msg::Menu)
                },
            ),
            BANNER => notify::banner_view(self),
            OSD => osd::view(self.osd.as_ref()),
            MODAL => self.modal_view(),
            CENTRE => notify::centre_view(self),
            STATUS_STRIP => taskbar::status_strip_view(self),
            _ => taskbar::view_on(
                self,
                taskbar::Bar::for_screen(self, screens::screen_of(surface).unwrap_or(0)),
            ),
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
                    title: surface_title(WALLPAPER),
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
            msg @ (Msg::Workspace(..)
            | Msg::WorkspaceStep(..)
            | Msg::ToggleLayout
            | Msg::OpenOverview
            | Msg::ShowDesktop
            | Msg::TaskbarApp(..)
            | Msg::TaskbarPress(..)
            | Msg::TaskbarPointerDown(..)
            | Msg::TaskbarDragMove(..)
            | Msg::TaskbarDragEnd(..)
            | Msg::TaskbarHover(..)
            | Msg::TaskbarUnhover(..)
            | Msg::TaskbarNew(..)
            | Msg::TaskbarMenu(..)
            | Msg::TrayActivate(..)
            | Msg::TraySecondary(..)
            | Msg::TrayMenu(..)
            | Msg::Layout(..)) => self.update_taskbar(msg, cx),
            msg @ (Msg::StartButton
            | Msg::StartAppMenu(..)
            | Msg::StatusButton
            | Msg::UsageButton
            | Msg::ClockButton
            | Msg::Run(..)
            | Msg::StartAllApps(..)
            | Msg::StartPower
            | Msg::QuickPower
            | Msg::OpenSettings) => self.update_panels(msg, cx),
            msg @ (Msg::Toggle(..)
            | Msg::Brightness(..)
            | Msg::BrightnessDone
            | Msg::Volume(..)
            | Msg::VolumeDone) => self.update_quick(msg, cx),
            Msg::Menu(event) => {
                let policy = self.motion_policy();
                if let Some(menu) = &mut self.menu {
                    let result = menu.update(event, Instant::now(), policy);
                    self.apply_menu_result(result, cx);
                }
                Redraw::None
            }
            msg @ (Msg::BannerOpen
            | Msg::BannerDismiss
            | Msg::BannerSwipe(..)
            | Msg::BannerHover(..)
            | Msg::CardOpen(..)
            | Msg::CardDismiss(..)
            | Msg::CardHover(..)
            | Msg::CardUnhover(..)
            | Msg::Expand(..)
            | Msg::Collapse(..)
            | Msg::ClearApp(..)
            | Msg::ClearAll
            | Msg::NotificationAction(..)
            | Msg::ReplyStart(..)
            | Msg::ReplySend) => self.update_notifications(msg, cx),
            msg @ (Msg::CentreTab(..) | Msg::MonthStep(..) | Msg::Timer(..) | Msg::Alarm(..)) => {
                self.update_today(msg)
            }
            Msg::EndSession(msg) => {
                self.on_end_session(msg, cx);
                Redraw::None
            }
            Msg::AgentConsent(msg) => {
                self.answer_agent_prompt(msg, cx);
                Redraw::None
            }
            Msg::EndAgentSessions => {
                cx.shell_request(protocol::SHELL_REQ_END_AGENT_SESSIONS, Vec::new());
                Redraw::None
            }
            Msg::Media(command) => {
                if let Some(media) = &mut self.media {
                    media.send(command);
                }
                Redraw::None
            }
            msg @ (Msg::ClipboardPaste(..)
            | Msg::ClipboardPin(..)
            | Msg::ClipboardDelete(..)
            | Msg::ClipboardClear) => self.update_clipboard(msg, cx),
            Msg::Polkit(msg) => {
                self.handle_polkit_msg(msg, cx);
                Redraw::None
            }
            Msg::PortalDialog(msg) => {
                if let Some(dialog) = &mut self.portal_dialog {
                    let outcome = dialog.update(msg);
                    self.apply_portal_dialog_outcome(outcome, cx);
                }
                Redraw::None
            }
        }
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
            protocol::SHELL_EVT_SCREENS => self.on_screens(body, cx).map_err(Into::into),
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
            protocol::SHELL_EVT_AGENT_CONSENT => {
                let mut reader = crystal_wayland::Reader::new(body);
                (|| -> std::io::Result<()> {
                    let session = reader.uint()?;
                    let requester: String = reader.string()?.chars().take(64).collect();
                    let control = reader.uint()? != 0;
                    if !self.agent_prompts.iter().any(|p| p.session == session)
                        && self.agent_prompts.len() < agent_consent::MAX_PROMPTS
                    {
                        self.agent_prompts.push_back(agent_consent::AgentConsent {
                            session,
                            requester,
                            control,
                        });
                        self.sync_modal(cx);
                    }
                    Ok(())
                })()
                .map_err(Into::into)
            }
            protocol::SHELL_EVT_AGENT_CONSENT_CANCEL => crystal_wayland::Reader::new(body)
                .uint()
                .map(|session| {
                    let before = self.agent_prompts.len();
                    self.agent_prompts
                        .retain(|prompt| prompt.session != session);
                    if self.agent_prompts.len() != before {
                        self.sync_modal(cx);
                    }
                })
                .map_err(Into::into),
            protocol::SHELL_EVT_AGENT_LAUNCH => {
                let mut reader = crystal_wayland::Reader::new(body);
                (|| -> std::io::Result<()> {
                    let serial = reader.uint()?;
                    let app = reader.string()?.to_owned();
                    let launched = self.launch_for_agent(&app);
                    cx.shell_request(
                        protocol::SHELL_REQ_AGENT_LAUNCH_RESULT,
                        vec![WireArg::Uint(serial), WireArg::Uint(u32::from(launched))],
                    );
                    Ok(())
                })()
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
        // The other displays' taskbars show the same windows.
        if opcode == protocol::SHELL_EVT_STATE {
            self.invalidate_taskbars(cx);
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
                let (redraw, msg) = modal.key(key, cx);
                if let Some(msg) = msg {
                    self.handle_polkit_msg(msg, cx);
                } else if redraw != Redraw::None {
                    cx.invalidate_surface(MODAL, redraw);
                }
                return Some(Redraw::None);
            }
            if let Some(prompt) = self.agent_prompts.front() {
                // Only Escape is the prompt's; Tab and Enter reach its
                // buttons through the framework's keyboard focus.
                if let Some(msg) = prompt.key(key) {
                    self.answer_agent_prompt(msg, cx);
                    return Some(Redraw::None);
                }
                return None;
            }
            if let Some(msg) = self.end_session.as_ref().and_then(|d| d.key(key)) {
                self.on_end_session(msg, cx);
                return Some(Redraw::None);
            }
            if self.end_session.is_some() {
                return Some(Redraw::None);
            }
            if let Some(dialog) = &mut self.portal_dialog {
                let outcome = dialog.key(key, cx);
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
            // Tab leaves the search for Start's buttons (account, power,
            // pins); Enter and Space then press the focused one. Typing or
            // an arrow returns to the search.
            match key.key {
                Key::Tab => {
                    self.start_tabbed = true;
                    return None;
                }
                Key::Enter | Key::Space if self.start_tabbed => return None,
                Key::Escape => {}
                _ => self.start_tabbed = false,
            }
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
        if surface == TASKBAR && self.taskbar_keyboard {
            match key.key {
                Key::Escape => {
                    self.release_taskbar(cx);
                    return Some(Redraw::None);
                }
                // The framework still sends the focused button's click;
                // what it opens then takes the keyboard, or the window
                // it activates gets it back.
                Key::Enter | Key::Space => self.release_taskbar(cx),
                _ => {}
            }
            return None;
        }
        // Quick Settings and the centre leave Tab, Enter, Space, and the
        // arrows to the framework's focus; Esc closes them.
        if key.key == Key::Escape
            && ((surface == QUICK && self.panel() == Some(Panel::Quick))
                || (surface == CENTRE && self.panel() == Some(Panel::Centre)))
        {
            self.set_panel(None, cx);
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
        if let Some(watcher) = &self.apps_watcher {
            sources.push(Source::new(SOURCE_APPS, watcher.as_fd()));
        }
        if let Some(polkit) = &self.polkit {
            sources.push(Source::new(SOURCE_POLKIT, polkit.fd()));
        }
        if let Some(portal) = &self.portal {
            sources.push(Source::new(SOURCE_PORTAL, portal.fd()));
        }
        if let Some(fd) = self
            .portal_dialog
            .as_ref()
            .and_then(portal::PortalDialog::source)
        {
            sources.push(Source::new(SOURCE_PORTAL_DIALOG, fd));
        }
        if let Some(fd) = self.radios.as_ref().and_then(|r| r.geo_agent.fd()) {
            sources.push(Source::new(SOURCE_GEO_AGENT, fd));
        }
        if let Some(fd) = self.locator.fd() {
            sources.push(Source::new(SOURCE_LOCATION, fd));
        }
        sources.push(Source::new(SOURCE_NOTIFY, self.notification_waker.as_fd()));
        if let Some(fd) = self.levels.fd() {
            sources.push(Source::new(SOURCE_LEVELS, fd));
        }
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
        if let Some((_, _, task)) = &self.end_check {
            sources.push(Source::new(SOURCE_END_CHECK, task.as_fd()));
        }
        for (index, (_, notifier)) in self.children.iter().enumerate() {
            if let Some(notifier) = notifier {
                sources.push(Source::new(SOURCE_CHILD + index as u32, notifier.as_fd()));
            }
        }
        sources
    }

    fn on_config(&mut self, config: &Settings, cx: &mut UpdateCx) -> Redraw {
        self.reload_config(config, cx);
        Redraw::View
    }

    fn on_config_error(&mut self, error: &ConfigError, cx: &mut UpdateCx) -> Redraw {
        self.config_error = Some(format!(
            "{error}. The last valid configuration remains active."
        ));
        self.follow_config(cx);
        Redraw::View
    }

    fn on_source(&mut self, source_id: u32, cx: &mut UpdateCx) -> Redraw {
        match source_id {
            SOURCE_END_CHECK => {
                let Some(logind) = self.end_check.as_ref().and_then(|(_, _, task)| task.take())
                else {
                    return Redraw::None;
                };
                if let Some((action, mut blockers, _)) = self.end_check.take() {
                    blockers.extend(logind);
                    self.end_session_or_now(action, blockers, cx);
                }
                Redraw::None
            }
            SOURCE_SEARCH => {
                if self.start.files.as_mut().is_some_and(search::Search::ready)
                    && self.panel() == Some(Panel::Start)
                {
                    cx.invalidate_surface(START, Redraw::View);
                }
                Redraw::None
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
            SOURCE_PORTAL_DIALOG => {
                if let Some(dialog) = &mut self.portal_dialog {
                    let outcome = dialog.poll();
                    self.apply_portal_dialog_outcome(outcome, cx);
                }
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
                let changed = self.refresh_device_status(power, backlight, cx);
                if power || backlight {
                    self.uevents_rearm_at =
                        self.uevent_rearm_at(power, backlight, changed, Instant::now());
                }
                if changed {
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
            SOURCE_LEVELS => {
                self.on_levels_answers(cx);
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
                if self.usage.cpu_tenths.is_none()
                    && !self.compact()
                    && self.usage.sample_tray(self.deterministic)
                {
                    self.invalidate_chrome(cx);
                }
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
            // Events that queued during the cooldown count as having
            // arrived now: a chatty driver stays disarmed until the minute
            // rather than re-arming into its next report.
            let (power, backlight) = self.drain_uevents();
            let changed = self.refresh_device_status(true, true, cx);
            self.uevents_rearm_at = self.uevent_rearm_at(power, backlight, changed, now);
            if changed {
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
        let (power, backlight) = self.drain_uevents();
        let device_changed = self.refresh_device_status(true, true, cx);
        changed |= device_changed;
        // A chatty driver's reports queued while disarmed keep it disarmed
        // for another minute; re-arming would only wake on its next one.
        self.uevents_rearm_at = self.uevent_rearm_at(power, backlight, device_changed, now);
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
    let fd: RawFd = std::env::var("CRYSTAL_SHELL_FD")?.parse()?;
    // crystal-comp passes its authenticated socket; apps launched by the
    // shell must never inherit it (it is taken close-on-exec).
    let stream = crystal_sys::net::take_inherited_stream(fd)?;
    let deterministic = std::env::var_os("CRYSTAL_DETERMINISTIC").is_some();
    // Take the baseline CPU/memory sample before startup work so the second
    // sample below already has a non-empty tick interval for the first frame.
    let mut first_usage = usage::Usage::default();
    first_usage.sample_tray(deterministic);
    let discovery = apps::discover();
    let apps = discovery.apps;
    eprintln!("crystal-shell: discovered {} applications", apps.len());
    let (config, config_error) = Settings::open()?;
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
    let status = Status::read();
    // Second sample after startup work so the taskbar shows CPU% immediately
    // instead of "–" until the first minute boundary.
    first_usage.sample_tray(deterministic);
    let initial_next_usage = (!deterministic && first_usage.cpu_tenths.is_none())
        .then(|| Instant::now() + USAGE_REFRESH);
    let shell = Shell {
        portal,
        end_session: None,
        end_check: None,
        today: calendar::Today::new().ok(),
        alarm_rang: None,
        media: (!deterministic)
            .then(|| media::Media::start().ok())
            .flatten(),
        polkit,
        polkit_modal: None,
        portal_dialog: None,
        agent_prompts: std::collections::VecDeque::new(),
        modal_mapped: false,
        portal_notif_ids: HashMap::new(),
        next_portal_notif_id: 0x8000_0000,
        theme_tokens: None,
        exported_look: None,
        applied_environment: None,
        config: config.clone(),
        apps_watcher: (!deterministic).then(AppWatcher::open).flatten(),
        config_error: config_error.map(|e| e.to_string()),
        applied_quick,
        deterministic,
        system_session: std::env::var_os("CRYSTAL_SYSTEM_SESSION").is_some(),
        apps,
        apps_omitted: discovery.omitted,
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
        dock_fade: Tween::settled(1.0),
        dock_y: None,
        output: (0, 0),
        screens: Vec::new(),
        focused_screen: 0,
        panel_screen: 0,
        mapped_screen_bars: 1,
        radios: (!deterministic).then(|| radios::Radios::open(location_on)),
        locator: location::Locator::default(),
        tray: (!deterministic).then(tray::Tray::open),
        // Only "is a wired link up" is shown, so address events (IPv6
        // lifetime refreshes every few dozen seconds) must not wake it.
        route_status: (!deterministic)
            .then(|| crystal_sys::route::Monitor::links_only().ok())
            .flatten(),
        status,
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
        taskbar_hover: None,
        taskbar_magnify: HashMap::new(),
        taskbar_magnify_animating: false,
        dragging_brightness: None,
        dragging_volume: None,
        levels: levels::Levels::new(!deterministic),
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
        banner_fade: Tween::settled(0.0),
        osd: None,
        osd_mapped: false,
        osd_fade: Tween::settled(0.0),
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
        // The closed tray samples on the minute; only the open usage panel
        // refreshes every 2 s (`set_panel`), plus a one-shot fallback if
        // startup was too fast for two distinct CPU tick samples.
        next_usage: initial_next_usage,
        usage_asleep: false,
        wallpaper_applied: None,
        scale: crystal_ui::geom::Scale::ONE,
        sent_panel: None,
        taskbar_keyboard: false,
        start_tabbed: false,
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
        config: Some(config),
        text_scale_limits: TEXT_SCALE_LIMITS,
        ..RunOptions::default()
    };
    crystal_ui::run_with_options(
        Shell::shell_spec(
            TASKBAR,
            protocol::ROLE_PANEL,
            (1, TASKBAR_SURFACE_HEIGHT),
            (0, 0),
        ),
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
