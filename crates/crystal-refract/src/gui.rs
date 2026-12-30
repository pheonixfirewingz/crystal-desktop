use crate::updates::{FlatpakScope, PackageManager, PackageSource};
use crystal_config::{Config, ConfigError};
use crystal_ui::anim::{MotionPolicy, POPOVER_DURATION, Tween};
use crystal_ui::client::{SurfaceId, SurfaceSpec};
use crystal_ui::config::Settings;
use crystal_ui::dbus::nm::{EapMethod, Join, Secret, Security};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Insets, Point};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Row, Scroll};
use crystal_ui::task::Task;
use crystal_ui::text::TextStyle;
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::{Node, WidgetId};
use crystal_ui::widgets::settings::{
    PushStack, SIDEBAR_WIDTH, category, footnote, group, row, sidebar, sidebar_width,
    switch_animated, toolbar, toolbar_back, value,
};
use crystal_ui::widgets::{
    Avatar, AvatarCache, Button, EditorPointer, FileChooser, FileChooserEvent, FileChooserMsg,
    FileFilter, IconButton, Label, SearchField, TextField, Thumbnail,
};
use crystal_ui::{App, Redraw, Source, SourceSet, UpdateCx, ViewCx};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod confirm;
mod dialog_view;
mod update;

/// The window's own sources, numbered clear of [`crate::hardware`]'s.
const PREVIEW_SOURCE: u32 = 100;
/// The file chooser's folder or preview reader finished.
const CHOOSER_SOURCE: u32 = 99;
/// One source per running engine settings window, from here up.
const ENGINE_SOURCE: u32 = 101;
/// Engine settings windows open at once.
const MAX_ENGINE_WINDOWS: usize = 4;
const SWITCH_DURATION: Duration = Duration::from_millis(150);
const PAGE_DURATION: Duration = Duration::from_millis(160);
const PHONE_PUSH_DURATION: Duration = Duration::from_millis(200);
const DROPDOWN_DURATION: Duration = Duration::from_millis(140);
const STORAGE_BAR_DURATION: Duration = Duration::from_millis(220);
const MAX_SWITCH_TWEENS: usize = 16;

/// Fields a form dialog has at most.
const MAX_FORM_FIELDS: usize = 5;

/// The security choices for a hidden network.
const HIDDEN_SECURITY: [(Security, &str); 4] = [
    (Security::Psk, "WPA2"),
    (Security::Sae, "WPA3"),
    (Security::Enterprise, "Enterprise"),
    (Security::Open, "None"),
];

/// A printer URI from what was typed: a full `ipp://`, `ipps://`,
/// `socket://`, or `lpd://` URI, or a bare host (IPP Everywhere's
/// `/ipp/print`).
fn printer_address(text: &str) -> Option<String> {
    if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let known = [
        "ipp://",
        "ipps://",
        "socket://",
        "lpd://",
        "http://",
        "https://",
    ];
    if known.iter().any(|scheme| text.starts_with(scheme)) {
        return Some(text.to_owned());
    }
    if text.contains("://") || text.is_empty() {
        return None;
    }
    Some(format!("ipp://{text}/ipp/print"))
}

/// A labelled row of option buttons inside a form; the chosen one is
/// highlighted and each sends [`Msg::FormChoice`].
fn choice_row<'a>(label: &str, options: impl Iterator<Item = (&'a str, bool, usize)>) -> Node<Msg> {
    let buttons = options
        .map(|(text, chosen, index)| {
            let button = Button::new(text).on_click(Msg::FormChoice(index));
            Node::button(if chosen { button.primary() } else { button })
        })
        .collect();
    Column::new(vec![
        Node::label(Label::new(label).secondary().with_style(TextStyle::small())),
        Row::new(buttons).with_gap(6.0).node(),
    ])
    .with_gap(4.0)
    .node()
    .fill_width()
}
const FORM_POINTER: [fn(EditorPointer) -> Msg; MAX_FORM_FIELDS] = [
    |e| Msg::FormPointer(0, e),
    |e| Msg::FormPointer(1, e),
    |e| Msg::FormPointer(2, e),
    |e| Msg::FormPointer(3, e),
    |e| Msg::FormPointer(4, e),
];

const ID_SIDEBAR: WidgetId = WidgetId::from_str("refract.sidebar");
const ID_TOOLBAR: WidgetId = WidgetId::from_str("refract.toolbar");
const ID_BODY: WidgetId = WidgetId::from_str("refract.body");
const ID_STATUS: WidgetId = WidgetId::from_str("refract.status");
const ID_CONTENT: WidgetId = WidgetId::from_str("refract.content");
const ID_OVERLAY: WidgetId = WidgetId::from_str("refract.overlay");

pub(crate) fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// The active custom wallpaper's thumbnail, decoded on a background thread
/// so a large picture never stalls the UI.
struct PreviewLoader {
    /// The configured wallpaper value the task is decoding.
    path_key: String,
    task: Task<Option<Arc<Thumbnail>>>,
}

impl PreviewLoader {
    fn start(wallpaper: String) -> Option<Self> {
        let path = crystal_ui::wallpaper::expand_home(&wallpaper);
        let task = Task::spawn("refract-preview", move || {
            let (width, height) = WALLPAPER_PREVIEW;
            Thumbnail::load_picture(&path, (width * 2.0) as u32, (height * 2.0) as u32).ok()
        })
        .ok()?;
        Some(Self {
            path_key: wallpaper,
            task,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Wifi,
    Bluetooth,
    Network,
    Notifications,
    Sound,
    Appearance,
    Windows,
    Wallpaper,
    Display,
    Accessibility,
    Battery,
    Storage,
    Keyboard,
    Mouse,
    Printers,
    Users,
    Privacy,
    DateTime,
    Language,
    Defaults,
    Updates,
    About,
}

impl Page {
    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "wifi" => Self::Wifi,
            "bluetooth" => Self::Bluetooth,
            "network" => Self::Network,
            "notifications" => Self::Notifications,
            "sound" => Self::Sound,
            "appearance" => Self::Appearance,
            "windows" => Self::Windows,
            "wallpaper" => Self::Wallpaper,
            "display" => Self::Display,
            "accessibility" => Self::Accessibility,
            "battery" => Self::Battery,
            "storage" => Self::Storage,
            "keyboard" => Self::Keyboard,
            "mouse" => Self::Mouse,
            "printers" => Self::Printers,
            "users" => Self::Users,
            "privacy" => Self::Privacy,
            "datetime" => Self::DateTime,
            "language" => Self::Language,
            "defaults" => Self::Defaults,
            "updates" => Self::Updates,
            "about" => Self::About,
            _ => return None,
        })
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Wifi => "Wi-Fi",
            Self::Bluetooth => "Bluetooth",
            Self::Network => "Network",
            Self::Notifications => "Notifications",
            Self::Sound => "Sound",
            Self::Appearance => "Appearance",
            Self::Windows => "Desktop & Windows",
            Self::Wallpaper => "Wallpaper",
            Self::Display => "Displays",
            Self::Accessibility => "Accessibility",
            Self::Battery => "Battery",
            Self::Storage => "Storage",
            Self::Keyboard => "Keyboard",
            Self::Mouse => "Mouse & Touchpad",
            Self::Printers => "Printers & Scanners",
            Self::Users => "Users & Accounts",
            Self::Privacy => "Privacy & Security",
            Self::DateTime => "Date & Time",
            Self::Language => "Language & Region",
            Self::Defaults => "Default Apps",
            Self::Updates => "Software Update",
            Self::About => "About",
        }
    }

    pub const fn icon(self) -> (IconName, ColorToken) {
        use ColorToken::{IconData, Text, Text2};
        use IconName::{
            ArrowsRotate, BatteryThreeQuarters, Bell, Bluetooth, CircleHalfStroke, CircleInfo,
            Clock, ComputerMouse, Display, Globe, HardDrive, Image, Keyboard, Language, Print,
            ShieldHalved, TableCellsLarge, TableColumns, UniversalAccess, UserGroup, VolumeHigh,
            Wifi,
        };
        match self {
            Self::Wifi => (Wifi, IconData(0x2f8ae6)),
            Self::Bluetooth => (Bluetooth, IconData(0x2f7cf0)),
            Self::Network => (Globe, IconData(0x16a072)),
            Self::Notifications => (Bell, IconData(0xe5483e)),
            Self::Sound => (VolumeHigh, IconData(0xd9407a)),
            Self::Appearance => (CircleHalfStroke, Text),
            Self::Windows => (TableColumns, Text),
            Self::Wallpaper => (Image, IconData(0x17a2e6)),
            Self::Display => (Display, IconData(0x2f7cf0)),
            Self::Accessibility => (UniversalAccess, IconData(0x2f7cf0)),
            Self::Battery => (BatteryThreeQuarters, IconData(0x22a85a)),
            Self::Storage => (HardDrive, Text2),
            Self::Keyboard => (Keyboard, Text2),
            Self::Mouse => (ComputerMouse, Text2),
            Self::Printers => (Print, Text2),
            Self::Users => (UserGroup, IconData(0x7b5cff)),
            Self::Privacy => (ShieldHalved, IconData(0x2f7cf0)),
            Self::DateTime => (Clock, Text2),
            Self::Language => (Language, IconData(0x2f8ae6)),
            Self::Defaults => (TableCellsLarge, Text2),
            Self::Updates => (ArrowsRotate, Text2),
            Self::About => (CircleInfo, Text2),
        }
    }

    pub const fn keywords(self) -> &'static str {
        match self {
            Self::Wifi => "wireless internet network wlan",
            Self::Bluetooth => "devices headphones keyboard pair",
            Self::Network => {
                "internet ethernet vpn wireguard openvpn hotspot tethering proxy pac socks airplane metered ip"
            }
            Self::Notifications => "banner do not disturb history apps",
            Self::Sound => "audio volume speakers microphone mute alert",
            Self::Appearance => "adaptive theme dark light accent glass blur motion",
            Self::Windows => "tiling floating layout workspaces gaps snap jelly wobbly",
            Self::Wallpaper => {
                "dark background aurora midnight dusk ember snow nebula schedule holiday season"
            }
            Self::Display => {
                "resolution scale brightness night light refresh main display arrangement"
            }
            Self::Accessibility => {
                "text size bold contrast magnifier zoom lens colour color filter greyscale invert blind transparency motion sticky slow bounce mouse keys dwell click bell flash"
            }
            Self::Battery => "power saver energy health charging",
            Self::Storage => "disk space trash temporary files",
            Self::Keyboard => "layout repeat caps lock super shortcuts",
            Self::Mouse => "pointer speed scrolling tap click gestures",
            Self::Printers => "printer scanner print queue cups sane scan",
            Self::Users => "account password login",
            Self::Privacy => "lock screen firewall encryption camera microphone",
            Self::DateTime => "clock time zone 24-hour week",
            Self::Language => "formats spelling",
            Self::Defaults => "terminal files editor browser",
            Self::Updates => "upgrade version restart",
            Self::About => {
                "version memory license hardware cpu processor gpu graphics ram kernel os system device model bios firmware uefi display storage disk uptime architecture specs"
            }
        }
    }
}

pub const PAGES: &[&[Page]] = &[
    &[Page::Wifi, Page::Bluetooth, Page::Network],
    &[Page::Notifications, Page::Sound],
    &[
        Page::Appearance,
        Page::Windows,
        Page::Wallpaper,
        Page::Display,
        Page::Accessibility,
    ],
    &[Page::Battery, Page::Storage],
    &[Page::Keyboard, Page::Mouse, Page::Printers],
    &[Page::Users, Page::Privacy],
    &[
        Page::DateTime,
        Page::Language,
        Page::Defaults,
        Page::Updates,
        Page::About,
    ],
];

#[derive(Clone)]
pub enum Msg {
    Go(Page),
    /// Refract › Displays › Arrangement.
    Displays(crate::displays::DisplayMsg),
    History(isize),
    PhoneBack,
    Search,
    Set(&'static str, String),
    Select(&'static str),
    Allow(String, bool),
    AppPage(usize),
    Slide(&'static str, u8),
    CommitSlider,
    WallpaperFile,
    AddSchedulePreset(crystal_config::WallpaperWindow),
    AddDateRule,
    AddTimeRule,
    RuleWallpaper(usize),
    SelectRuleSpan(usize),
    SetRuleSpan(usize, crystal_config::HolidaySpan),
    ToggleRule(usize),
    RemoveRule(usize),
    AutoMatchWallpapers,
    AddWindowRule,
    RemoveWindowRule(usize),
    EditShortcut(crystal_config::ShortcutAction),
    ResetAllShortcuts,
    Chooser(FileChooserMsg),
    OtherNetwork,
    Scroll(f32),
    Info(&'static str),
    Join(String),
    Disconnect,
    Forget(String),
    BluetoothDevice(String),
    RemoveDevice(String),
    Confirm,
    Cancel,
    Field(EditorPointer),
    /// A press or drag in form field `0`, `1`, …
    FormPointer(usize, EditorPointer),
    FieldFocus,
    TestNotification,
    /// Starts or stops the microphone level meter.
    TestMicrophone,
    EmptyTrash,
    CleanTemp,
    RefreshStorage,
    CheckUpdates,
    RunUpdates,
    RunUpdatesTerminal,
    /// Restarts into the system image an update installed.
    RestartForUpdate,
    /// Opens Fcitx5's or IBus's own settings (languages, engines).
    OpenEngineSettings(&'static str),
    UninstallPackage {
        name: String,
        id: String,
        source: PackageSource,
        scope: Option<FlatpakScope>,
    },
    /// Update one Flatpak ref on its own.
    UpdateFlatpak {
        name: String,
        id: String,
        scope: FlatpakScope,
    },
    UpdatesPage(usize),
    InstalledPage(usize),
    InstalledFilter(Option<PackageSource>),
    /// Put the keyboard in the Installed packages search field.
    SearchInstalled,
    ChangeOwnPassword,
    ChangeAvatar,
    /// Enrol the next finger on the fingerprint reader.
    EnrollFinger,
    CancelEnroll,
    RemoveFingerprints,
    /// Install the newest firmware for a fwupd device.
    UpdateFirmware(String),
    /// Allow a Thunderbolt device by its bolt UID.
    AllowThunderbolt(String),
    ForgetThunderbolt(String),
    SetUserPassword(String),
    AddUser,
    RemoveUser(String),
    SetUserAdmin(String, bool),
    SetAutoLogin(bool),
    /// Flips the switch inside the open form (Administrator for a new user).
    FormSwitch,
    /// Picks option `n` of the open form's choice row.
    FormChoice(usize),
    SetPermission(crate::privacy::Record, bool),
    ForgetPermission(crate::privacy::Record),
    ChangeDiskPassword,
    Printing(crate::printing::Action),
    Power(crate::power::Job),
    /// Makes app `1` (a desktop file ID) the default for role `0`.
    SetDefaultApp(usize, String),
    InstallApp(usize),
    AddPrinter,
    RefreshPrinters,
    /// Turns the VPN with this profile path on or off.
    Vpn(String, bool),
    RemoveVpn(String),
    AddVpn,
    Hotspot(bool),
    EditHotspot,
    /// Edits a proxy preference (`proxy_http`, `proxy_pac`, …).
    EditProxy(&'static str),
    /// Copies the About page's hardware and system report to the clipboard.
    CopySystemInfo,
    /// Re-reads live hardware and system details on the About page.
    RefreshAbout,
}

impl From<FileChooserMsg> for Msg {
    fn from(msg: FileChooserMsg) -> Self {
        Self::Chooser(msg)
    }
}

/// The hero preview's size; its thumbnail is decoded at 2× for sharpness.
pub const WALLPAPER_PREVIEW: (f32, f32) = (192.0, 90.0);

/// A modal question over the page.
enum Dialog {
    /// The password for `ssid`; `hidden` networks are joined by name, with
    /// the security chosen for them.
    WifiPassword {
        ssid: String,
        hidden: bool,
        hint: Option<Security>,
        error: Option<String>,
    },
    /// A WPA-Enterprise sign-in: user name, password, and the server
    /// domain whose certificate is checked, unless `unchecked` (the
    /// "Don't check the server" switch) is on.
    WifiSignIn {
        ssid: String,
        hidden: bool,
        method: EapMethod,
        unchecked: bool,
        error: Option<String>,
    },
    /// The name and security of a network that does not broadcast it.
    HiddenNetwork {
        security: Security,
        error: Option<String>,
    },
    /// A question from BlueZ's pairing agent (the request lives in
    /// `Hardware::bluetooth`).
    Pairing,
    /// Confirm forgetting a saved network.
    Forget(String),
    /// Confirm removing a paired device.
    RemoveDevice(String),
    /// Confirm permanently emptying the Trash.
    EmptyTrash { items: usize, bytes: u64 },
    /// Confirm clearing cached temporary files.
    CleanTemp { bytes: u64 },
    /// Confirm installing available system/app updates. `image`: the system
    /// is a read-only image, which updates whole at the next restart.
    RunUpdates { count: usize, image: bool },
    /// Confirm restarting into the installed system image.
    RestartForUpdate,
    /// Confirm uninstalling an installed package or Flatpak app.
    UninstallPackage {
        name: String,
        id: String,
        source: PackageSource,
        scope: Option<FlatpakScope>,
    },
    /// Change your own password: current, new, and again.
    OwnPassword { error: Option<String> },
    /// Set another account's password: new and again.
    SetPassword { user: String, error: Option<String> },
    /// A new account: full name, user name, password, and again.
    AddUser { admin: bool, error: Option<String> },
    /// Confirm removing an account (its files stay).
    RemoveUser(String),
    /// Find printers on the network and USB, or type an address.
    AddPrinter { error: Option<String> },
    /// Change the disk password: the current one, and the new one twice.
    /// Polkit asks for an administrator.
    DiskPassword { error: Option<String> },
    /// Enter a custom date range rule (e.g. "Holiday, 12-01 to 12-26").
    AddDateRule { error: Option<String> },
    /// Enter a custom time-of-day rule (e.g. "Night, 20:00 to 06:00").
    AddTimeRule { error: Option<String> },
    /// Add a window placement rule matched on app ID and/or xdg_toplevel_tag_v1.
    AddWindowRule { error: Option<String> },
    /// Confirm deleting a VPN profile.
    RemoveVpn { path: String, id: String },
    /// A plugin VPN's user name and password, saved into its profile.
    VpnSignIn {
        path: String,
        id: String,
        error: Option<String>,
    },
    /// The hotspot's name and password.
    Hotspot { error: Option<String> },
    /// One proxy setting.
    Proxy {
        key: &'static str,
        error: Option<String>,
    },
    /// Edit a keyboard shortcut with conflict detection.
    EditShortcut {
        action: crystal_config::ShortcutAction,
        conflict_combo: Option<crystal_config::KeyCombo>,
        conflict_names: Option<String>,
        error: Option<String>,
    },
}

/// Which setting the open [`FileChooser`] is picking a file for.
enum ChooserTarget {
    DefaultWallpaper,
    Avatar,
    ScheduleRule(usize),
    NewRule {
        name: String,
        when: crystal_config::WallpaperWindow,
    },
    /// A VPN file to import.
    Vpn,
}

const VPN_FILES: FileFilter = FileFilter {
    name: "VPN files",
    extensions: &["conf", "ovpn", "pcf"],
};

pub struct Refract {
    pub store: Settings,
    history: Vec<Page>,
    index: usize,
    phone_stack: PushStack<Page>,
    compact: bool,
    next_minute: Option<std::time::Instant>,
    query: String,
    searching: bool,
    pub app_page: usize,
    pub updates_page: usize,
    pub installed_page: usize,
    pub installed_filter: Option<PackageSource>,
    /// Text filtering the Installed packages list by name or ID.
    pub installed_query: String,
    /// Whether typing goes to `installed_query`.
    pub installed_searching: bool,
    pub slider: Option<(&'static str, u8)>,
    pub selected: Option<&'static str>,
    pub selected_rule_span: Option<usize>,
    /// The wallpaper file chooser, while it is open.
    chooser: Option<FileChooser>,
    chooser_target: ChooserTarget,
    /// The active custom wallpaper's thumbnail, held only on the Wallpaper page.
    pub custom_preview: Option<(String, Arc<Thumbnail>)>,
    preview_loader: Option<PreviewLoader>,
    /// Engine settings windows started from the Keyboard page, each with
    /// the descriptor that wakes the loop when it exits, to reap it.
    engine_windows: Vec<(std::process::Child, Option<crystal_sys::fd::OwnedFd>)>,
    dialog: Option<Dialog>,
    /// The dialog's text field (a password field for Wi-Fi).
    field: Option<TextField>,
    /// A form's labelled fields, used instead of `field` when a dialog
    /// needs several answers, and which of them has the keyboard.
    form: Vec<(&'static str, TextField)>,
    form_focus: usize,
    window_focused: bool,
    status: Option<String>,
    offset: f32,
    pub name: String,
    pub avatar: AvatarCache,
    pub hardware: crate::hardware::Hardware,
    anim_now: Instant,
    page_motion: Tween,
    dialog_motion: Tween,
    dropdown_motion: Tween,
    storage_bar_motion: Tween,
    switches: HashMap<String, Tween>,
    /// The screens and their arrangement.
    pub displays: crate::displays::Displays,
}

pub fn run(page: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let (store, status) = Settings::open()?;
    let status = status.map(|e| e.to_string());
    let page_id = match page {
        Some("desktop") | None => Page::Appearance,
        Some("power") => Page::Battery,
        Some("network_") => Page::Network,
        Some(requested) => {
            Page::from_id(requested).ok_or_else(|| format!("unknown Refract page: {requested}"))?
        }
    };
    let app = Refract::new(store.clone(), page_id, page.is_none(), status);
    crystal_ui::run_with_options(
        SurfaceSpec::toplevel("Refract — Settings", "crystal.refract", (880, 620))
            .with_min_size(280, 120),
        crystal_ui::RunOptions {
            ui_font_only: true,
            config: Some(store),
            ..Default::default()
        },
        app,
    )?;
    Ok(())
}

impl Refract {
    fn new(store: Settings, page: Page, phone_list: bool, status: Option<String>) -> Self {
        let name = std::env::var("USER")
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Crystal user".into());
        let mut avatar = AvatarCache::new(112);
        avatar.refresh();
        Self {
            store,
            history: vec![page],
            index: 0,
            phone_stack: PushStack::new((!phone_list).then_some(page)),
            compact: false,
            next_minute: None,
            query: String::new(),
            searching: false,
            selected: None,
            selected_rule_span: None,
            slider: None,
            app_page: 0,
            updates_page: 0,
            installed_page: 0,
            installed_filter: None,
            installed_query: String::new(),
            installed_searching: false,
            chooser: None,
            chooser_target: ChooserTarget::DefaultWallpaper,
            custom_preview: None,
            preview_loader: None,
            engine_windows: Vec::new(),
            dialog: None,
            field: None,
            form: Vec::new(),
            form_focus: 0,
            window_focused: true,
            status,
            offset: 0.0,
            name,
            avatar,
            hardware: crate::hardware::Hardware::default(),
            anim_now: Instant::now(),
            page_motion: Tween::settled(0.0),
            dialog_motion: Tween::settled(1.0),
            dropdown_motion: Tween::settled(1.0),
            storage_bar_motion: Tween::settled(1.0),
            switches: HashMap::new(),
            displays: crate::displays::Displays::default(),
        }
    }

    pub(crate) fn motion_policy(&self) -> MotionPolicy {
        self.store.motion_policy()
    }

    pub(crate) fn switch(&self, key: &str, on: bool, msg: Msg) -> Node<Msg> {
        let progress = self
            .switches
            .get(key)
            .map_or(if on { 1.0 } else { 0.0 }, |t| t.value(self.anim_now));
        switch_animated(progress, msg)
    }

    pub(crate) fn toggle_row(&self, label: &str, key: &'static str, on: bool) -> Node<Msg> {
        row(label, self.switch(key, on, crate::pages::change(key, !on)))
    }

    pub(crate) fn dropdown_insets(&self) -> Insets {
        let p = self.dropdown_motion.value(self.anim_now);
        let top = 6.0 + (1.0 - p) * 6.0;
        Insets::new(top, 14.0, 6.0, 14.0)
    }

    pub(crate) fn storage_bar_progress(&self) -> f32 {
        self.storage_bar_motion.value(self.anim_now)
    }

    pub(crate) fn animate_switch(&mut self, key: &str, to_on: bool) {
        let policy = self.motion_policy();
        let now = Instant::now();
        self.anim_now = now;
        let to = if to_on { 1.0 } else { 0.0 };
        let from = self.switches.get(key).map_or(1.0 - to, |t| t.value(now));
        let tween = Tween::start(from, to, now, SWITCH_DURATION, policy);
        if tween.is_active(now) {
            if self.switches.len() >= MAX_SWITCH_TWEENS && !self.switches.contains_key(key) {
                self.switches.retain(|_, existing| existing.is_active(now));
                if self.switches.len() >= MAX_SWITCH_TWEENS
                    && let Some(oldest) = self.switches.keys().next().cloned()
                {
                    self.switches.remove(&oldest);
                }
            }
            self.switches.insert(key.to_owned(), tween);
        } else {
            self.switches.remove(key);
        }
    }

    fn start_page_motion(&mut self, from: f32, duration: Duration) {
        let now = Instant::now();
        self.anim_now = now;
        self.page_motion = Tween::start(from, 0.0, now, duration, self.motion_policy());
    }

    fn has_active_animations(&self) -> bool {
        let now = self.anim_now;
        self.page_motion.is_active(now)
            || self.dialog_motion.is_active(now)
            || self.dropdown_motion.is_active(now)
            || self.storage_bar_motion.is_active(now)
            || self.switches.values().any(|t| t.is_active(now))
    }

    fn next_animation_deadline(&self) -> Option<Instant> {
        let policy = self.motion_policy();
        if !policy.enabled() {
            return None;
        }
        let now = self.anim_now;
        let step = policy.frame_interval();
        let all_tweens = [
            self.page_motion,
            self.dialog_motion,
            self.dropdown_motion,
            self.storage_bar_motion,
        ]
        .into_iter()
        .chain(self.switches.values().copied());
        let mut earliest: Option<Instant> = None;
        for tween in all_tweens {
            let Some(end) = tween.end_time().filter(|&e| e > now) else {
                continue;
            };
            let next = (now + step).min(end);
            earliest = Some(earliest.map_or(next, |cur| cur.min(next)));
        }
        earliest
    }

    pub fn page(&self) -> Page {
        if self.compact {
            self.phone_stack
                .detail()
                .copied()
                .unwrap_or(self.history[self.index])
        } else {
            self.history[self.index]
        }
    }

    fn go(&mut self, page: Page) {
        let mut navigated = false;
        if self.compact {
            self.phone_stack.push(page);
            navigated = true;
            self.start_page_motion(1.0, PHONE_PUSH_DURATION);
        } else if self.page() != page {
            self.history.truncate(self.index + 1);
            if self.history.len() == 64 {
                self.history.remove(0);
            }
            self.history.push(page);
            self.index = self.history.len() - 1;
            navigated = true;
            self.start_page_motion(1.0, PAGE_DURATION);
        }
        if navigated {
            self.reset_page();
        }
    }

    fn reset_page(&mut self) {
        self.offset = 0.0;
        self.slider = None;
        self.app_page = 0;
        self.updates_page = 0;
        self.installed_page = 0;
        self.installed_filter = None;
        self.installed_query.clear();
        self.installed_searching = false;
        self.selected = None;
        self.selected_rule_span = None;
        self.searching = false;
        self.chooser = None;
        self.switches.clear();
        self.dropdown_motion = Tween::settled(1.0);
        self.storage_bar_motion = Tween::settled(1.0);
        self.close_dialog();
        self.status = None;
    }

    fn open_dialog(&mut self, dialog: Dialog, field: Option<TextField>) {
        if let Some(field) = &field {
            field.set_focus(self.window_focused);
        }
        let now = Instant::now();
        self.anim_now = now;
        self.dialog_motion = Tween::start(0.0, 1.0, now, POPOVER_DURATION, self.motion_policy());
        self.dialog = Some(dialog);
        self.field = field;
        self.form.clear();
        self.form_focus = 0;
    }

    /// Opens a dialog with several labelled fields; the first has focus.
    fn open_form(&mut self, dialog: Dialog, fields: Vec<(&'static str, TextField)>) {
        self.open_dialog(dialog, None);
        for (index, (_, field)) in fields.iter().enumerate() {
            field.set_focus(index == 0 && self.window_focused);
        }
        self.form = fields;
    }

    /// The field that receives typing: the focused form field, else the
    /// dialog's single field.
    fn active_field(&self) -> Option<&TextField> {
        self.form
            .get(self.form_focus)
            .map(|(_, field)| field)
            .or(self.field.as_ref())
    }

    fn focus_form(&mut self, index: usize) {
        if index >= self.form.len() {
            return;
        }
        self.form_focus = index;
        for (i, (_, field)) in self.form.iter().enumerate() {
            field.set_focus(i == index && self.window_focused);
        }
    }

    fn open_own_password(&mut self, error: Option<String>) {
        self.open_form(
            Dialog::OwnPassword { error },
            vec![
                ("Current password", TextField::password()),
                ("New password", TextField::password()),
                ("New password again", TextField::password()),
            ],
        );
    }

    fn open_set_password(&mut self, user: String, error: Option<String>) {
        self.open_form(
            Dialog::SetPassword { user, error },
            vec![
                ("New password", TextField::password()),
                ("New password again", TextField::password()),
            ],
        );
    }

    /// The Add user form; `kept` refills the name fields after an error.
    fn open_add_user(&mut self, admin: bool, error: Option<String>, kept: [String; 2]) {
        let [full_name, user] = kept;
        self.open_form(
            Dialog::AddUser { admin, error },
            vec![
                ("Full name", TextField::new(full_name)),
                (
                    "User name (from the first name if empty)",
                    TextField::new(user),
                ),
                ("Password", TextField::password()),
                ("Password again", TextField::password()),
            ],
        );
    }

    /// Runs an account change; Polkit asks for an administrator when it
    /// needs one.
    fn start_account_job(&mut self, job: crate::accounts::Job) {
        if let Some(accounts) = &mut self.hardware.accounts
            && !accounts.busy()
        {
            accounts.start(job);
        }
    }

    fn sync_accounts(&mut self) {
        self.avatar.refresh();
        let statuses = [
            self.hardware
                .accounts
                .as_mut()
                .and_then(|a| a.status.take()),
            self.hardware
                .fingerprint
                .as_mut()
                .and_then(|f| f.status.take()),
            self.hardware
                .firmware
                .as_mut()
                .and_then(|f| f.status.take()),
            self.hardware
                .thunderbolt
                .as_mut()
                .and_then(|t| t.status.take()),
        ];
        if let Some(status) = statuses.into_iter().flatten().last() {
            self.status = Some(status);
        }
    }

    fn open_add_printer(&mut self, error: Option<String>) {
        self.open_form(
            Dialog::AddPrinter { error },
            vec![("Printer address", TextField::new(String::new()))],
        );
    }

    /// Runs a printer action; adding one closes the Add dialog.
    fn start_printing(&mut self, action: crate::printing::Action) {
        if matches!(action, crate::printing::Action::Add { .. })
            && matches!(self.dialog, Some(Dialog::AddPrinter { .. }))
        {
            self.close_dialog();
        }
        if let Some(printing) = &mut self.hardware.printing {
            printing.start(action);
        }
    }

    /// Runs a power change; Polkit asks for an administrator when it writes
    /// system files.
    fn start_power(&mut self, job: crate::power::Job) {
        self.selected = None;
        if let Some(power) = &mut self.hardware.power {
            power.start(job);
        }
    }

    /// Reaps the engine settings windows that closed.
    fn reap_engine_windows(&mut self) {
        self.engine_windows
            .retain_mut(|(child, _)| matches!(child.try_wait(), Ok(None)));
    }

    fn sync_power(&mut self) {
        let Some(power) = &mut self.hardware.power else {
            return;
        };
        if let Some(status) = power.status.take() {
            self.status = Some(status);
        }
    }

    fn sync_printing(&mut self) {
        let Some(printing) = &mut self.hardware.printing else {
            return;
        };
        if let Some(status) = printing.status.take() {
            self.status = Some(status);
        }
    }

    fn open_disk_password(&mut self, error: Option<String>) {
        self.open_form(
            Dialog::DiskPassword { error },
            vec![
                ("Current disk password", TextField::password()),
                ("New disk password", TextField::password()),
                ("New disk password again", TextField::password()),
            ],
        );
    }

    /// Takes every form field's text, in order.
    fn take_form(&mut self) -> Vec<String> {
        std::mem::take(&mut self.form)
            .into_iter()
            .map(|(_, field)| field.take_text())
            .collect()
    }

    fn open_window_rule_form(&mut self, error: Option<&str>, fields: [String; 5]) {
        let [app_id, tag, ws, mode, opacity] = fields;
        self.open_form(
            Dialog::AddWindowRule {
                error: error.map(str::to_owned),
            },
            vec![
                ("App ID", TextField::new(app_id)),
                ("Tag (optional)", TextField::new(tag)),
                ("Workspace (1–9)", TextField::new(ws)),
                ("Mode (floating/tiled/on-top/pip)", TextField::new(mode)),
                ("Opacity % (10–100)", TextField::new(opacity)),
            ],
        );
    }

    fn close_dialog(&mut self) {
        if matches!(self.dialog, Some(Dialog::Pairing)) {
            let _ = self.hardware.answer_agent(false, None);
        }
        self.dialog = None;
        self.field = None;
        self.form.clear();
        self.dialog_motion = Tween::settled(1.0);
    }

    /// Opens or closes the pairing dialog as BlueZ's agent asks and cancels.
    fn sync_pairing(&mut self) {
        let request = self
            .hardware
            .bluetooth
            .as_ref()
            .and_then(|bluetooth| bluetooth.prompt.as_ref())
            .map(|prompt| prompt.request.clone());
        match (&self.dialog, request) {
            (Some(Dialog::Pairing), None) => {
                self.dialog = None;
                self.field = None;
            }
            (None | Some(Dialog::Pairing), Some(request)) => {
                let field = request.needs_text().then(|| TextField::new(String::new()));
                if !matches!(self.dialog, Some(Dialog::Pairing))
                    || field.is_some() != self.field.is_some()
                {
                    self.open_dialog(Dialog::Pairing, field);
                }
            }
            _ => {}
        }
    }

    /// Reopens the password dialog when NetworkManager rejected one.
    fn sync_wifi_failure(&mut self) {
        let Some(nm) = &mut self.hardware.wifi else {
            return;
        };
        if let crystal_ui::dbus::nm::Activity::Failed {
            ssid,
            message,
            needs_password,
        } = nm.activity.clone()
        {
            nm.clear_failure();
            let enterprise = nm.security_of(&ssid) == Some(Security::Enterprise);
            if needs_password && self.dialog.is_none() && enterprise {
                self.open_sign_in(ssid, false, EapMethod::Peap, Some(message));
            } else if needs_password && self.dialog.is_none() {
                self.open_dialog(
                    Dialog::WifiPassword {
                        ssid,
                        hidden: false,
                        hint: None,
                        error: Some(message),
                    },
                    Some(TextField::password()),
                );
            } else {
                self.status = Some(format!("{ssid}: {message}"));
            }
        }
    }

    /// Asks for a plugin VPN's user name and password when it stopped
    /// for want of them.
    fn sync_vpn_failure(&mut self) {
        let Some(nm) = &mut self.hardware.wifi else {
            return;
        };
        let Some(failure) = nm.vpn_failure.as_ref().filter(|f| f.needs_sign_in) else {
            return;
        };
        if self.dialog.is_some() {
            return;
        }
        let (path, id, message) = (
            failure.path.clone(),
            failure.id.clone(),
            failure.message.clone(),
        );
        nm.vpn_failure = None;
        self.open_vpn_sign_in(path, id, Some(message));
    }

    fn open_vpn_sign_in(&mut self, path: String, id: String, error: Option<String>) {
        self.open_form(
            Dialog::VpnSignIn { path, id, error },
            vec![
                ("User name", TextField::new(String::new())),
                ("Password", TextField::password()),
            ],
        );
    }

    fn open_hotspot(&mut self, error: Option<String>, name: Option<String>) {
        let hotspot = self.hardware.wifi.as_ref().and_then(|nm| nm.hotspot());
        let name = name
            .or_else(|| hotspot.map(|hotspot| hotspot.ssid.clone()))
            .unwrap_or_else(|| self.hardware.hostname.clone());
        let password = TextField::new(
            hotspot
                .and_then(|hotspot| hotspot.password.clone())
                .or_else(|| crystal_ui::dbus::nm::hotspot_password().ok())
                .unwrap_or_default(),
        );
        self.open_form(
            Dialog::Hotspot { error },
            vec![
                ("Network name", TextField::new(name)),
                ("Password", password),
            ],
        );
    }

    fn open_proxy(&mut self, key: &'static str, error: Option<String>, text: Option<String>) {
        let current = text.unwrap_or_else(|| {
            let config = self.store.current();
            match key {
                "proxy_ignore" => config
                    .preference(key, crystal_config::DEFAULT_PROXY_IGNORE)
                    .to_owned(),
                _ => config.preference(key, "").to_owned(),
            }
        });
        self.open_dialog(Dialog::Proxy { key, error }, Some(TextField::new(current)));
    }

    fn join(&mut self, ssid: String, secret: Secret<'_>, hidden: bool, hint: Option<Security>) {
        self.status = None;
        let password_dialog = |error: Option<String>| Dialog::WifiPassword {
            ssid: ssid.clone(),
            hidden,
            hint,
            error,
        };
        match self.hardware.join(&ssid, secret, hidden, hint) {
            Ok(Join::Started) => {}
            Ok(Join::NeedsPassword) => {
                self.open_dialog(password_dialog(None), Some(TextField::password()));
            }
            Ok(Join::NeedsSignIn) => {
                let method = match secret {
                    Secret::Enterprise(sign_in) => sign_in.method,
                    _ => EapMethod::Peap,
                };
                let error = matches!(secret, Secret::Enterprise(_))
                    .then(|| "Enter your user name and password".to_owned());
                self.open_sign_in(ssid, hidden, method, error);
            }
            Err(error) => match secret {
                Secret::Password(_) => self.open_dialog(
                    password_dialog(Some(error.to_string())),
                    Some(TextField::password()),
                ),
                Secret::Enterprise(sign_in) => {
                    self.open_sign_in(ssid, hidden, sign_in.method, Some(error.to_string()));
                }
                Secret::None => self.status = Some(error.to_string()),
            },
        }
    }

    fn open_sign_in(
        &mut self,
        ssid: String,
        hidden: bool,
        method: EapMethod,
        error: Option<String>,
    ) {
        self.open_form(
            Dialog::WifiSignIn {
                ssid,
                hidden,
                method,
                unchecked: false,
                error,
            },
            vec![
                ("User name", TextField::new(String::new())),
                ("Password", TextField::password()),
                (
                    "Server domain (checks the certificate)",
                    TextField::new(String::new()),
                ),
            ],
        );
    }

    fn open_hidden_network(&mut self, security: Security, error: Option<String>, name: String) {
        self.open_form(
            Dialog::HiddenNetwork { security, error },
            vec![("Network name", TextField::new(name))],
        );
    }

    fn matches(&self, title: &str, keywords: &str) -> bool {
        let q = self.query.trim();
        if q.is_empty() {
            return true;
        }
        contains_ignore_ascii_case(title, q) || contains_ignore_ascii_case(keywords, q)
    }

    fn navigation(&self, phone: bool) -> Node<Msg> {
        let scale = crystal_ui::text::control_scale();
        let mut rows = Vec::new();
        if phone {
            rows.push(Node::label(
                Label::new("Settings").with_style(TextStyle::heading().with_size(32.0)),
            ));
        }
        rows.push(
            Node::search_field(SearchField::new(&self.query, "Search").focused(self.searching))
                .height_px(if phone { 36.0 } else { 30.0 } * scale)
                .fill_width()
                .on_click(Msg::Search),
        );
        let current_avatar = self
            .hardware
            .accounts
            .as_ref()
            .and_then(|accounts| accounts.snapshot.as_ref())
            .and_then(|snapshot| snapshot.current().and_then(|me| snapshot.avatar(&me.user)))
            .cloned()
            .or_else(|| self.avatar.image());
        let account = Row::new(vec![
            Node::avatar(
                Avatar::new(&self.name, if phone { 48.0 } else { 34.0 } * scale)
                    .with_image(current_avatar),
            ),
            Node::column(vec![
                Node::label(Label::new(&self.name).with_style(TextStyle::label())),
                value("Local account"),
            ])
            .grow(1.0),
        ])
        .with_gap(10.0)
        .with_align(Align::Center)
        .node()
        .padding(Insets::xy(8.0, 6.0));
        rows.push(if phone { group(vec![account]) } else { account });
        for pages in PAGES {
            let items: Vec<_> = pages
                .iter()
                .copied()
                .filter(|&page| self.matches(page.title(), page.keywords()))
                .map(|page| {
                    let (icon, color) = page.icon();
                    category(
                        page.title(),
                        icon,
                        color,
                        !phone && page == self.page(),
                        phone,
                        Msg::Go(page),
                    )
                })
                .collect();
            if !items.is_empty() {
                rows.push(if phone {
                    group(items)
                } else {
                    Node::column(items)
                });
            }
        }
        if rows.len() == if phone { 3 } else { 2 } {
            rows.push(value("No results"));
        }
        Column::new(rows)
            .with_gap(if phone { 16.0 } else { 10.0 })
            .with_padding(Insets::all(if phone { 16.0 } else { 10.0 }))
            .node()
            .fill_width()
    }

    fn sync_page(&mut self, compact: bool) {
        let page = (!compact || self.phone_stack.detail().is_some()).then(|| self.page());
        self.hardware.show(page);
        if page == Some(Page::Wallpaper) {
            self.hardware.read_clock();
        }
        self.sync_custom_preview(page == Some(Page::Wallpaper));
        if page == Some(Page::DateTime) {
            if self.next_minute.is_none() {
                self.arm_clock();
            }
        } else {
            self.next_minute = None;
        }
    }

    /// Loads the active custom wallpaper's thumbnail on a background thread
    /// while on the Wallpaper page and drops it elsewhere. A wallpaper that
    /// does not decode shows the image glyph.
    fn sync_custom_preview(&mut self, shown: bool) {
        if !shown {
            self.custom_preview = None;
            self.preview_loader = None;
            return;
        }
        let wallpaper = self
            .store
            .current()
            .effective_wallpaper(self.hardware.time());
        if crystal_config::WallpaperPreset::parse(wallpaper).is_some() {
            self.custom_preview = None;
            self.preview_loader = None;
            return;
        }
        if self
            .custom_preview
            .as_ref()
            .is_some_and(|(path, _)| path == wallpaper)
        {
            self.preview_loader = None;
            return;
        }
        if self
            .preview_loader
            .as_ref()
            .is_some_and(|loader| loader.path_key == wallpaper)
        {
            return;
        }
        self.preview_loader = PreviewLoader::start(wallpaper.to_owned());
    }

    fn pictures_wallpapers_dir() -> Option<std::path::PathBuf> {
        let home = crystal_sys::dirs::home()?;
        let pictures = crystal_ui::userdirs::load(&home)
            .into_iter()
            .find(|(dir, _)| *dir == crystal_ui::userdirs::UserDir::Pictures)
            .map_or_else(|| home.join("Pictures"), |(_, path)| path);
        let wallpapers = pictures.join("wallpapers");
        if wallpapers.is_dir() {
            Some(wallpapers)
        } else if pictures.is_dir() {
            Some(pictures)
        } else {
            None
        }
    }

    fn open_chooser(&mut self, target: ChooserTarget, initial_wallpaper: Option<&str>) {
        let configured = initial_wallpaper.unwrap_or(&self.store.current().wallpaper);
        let current = (crystal_config::WallpaperPreset::parse(configured).is_none())
            .then(|| crystal_ui::wallpaper::expand_home(configured))
            .filter(|path| path.exists());
        let start = current.or_else(Self::pictures_wallpapers_dir);
        let title = match &target {
            ChooserTarget::DefaultWallpaper => "Choose a wallpaper".to_owned(),
            ChooserTarget::Avatar => "Choose your picture".to_owned(),
            ChooserTarget::ScheduleRule(index) => self
                .store
                .current()
                .wallpaper_schedule
                .rules
                .get(*index)
                .map_or_else(
                    || "Choose a wallpaper".to_owned(),
                    |rule| format!("Choose wallpaper for {}", rule.name),
                ),
            ChooserTarget::NewRule { name, .. } => format!("Choose wallpaper for {name}"),
            ChooserTarget::Vpn => "Choose a VPN file".to_owned(),
        };
        let (confirm, filter, start) = match target {
            ChooserTarget::Avatar => ("Set Picture", FileFilter::PNG, start),
            ChooserTarget::Vpn => ("Import", VPN_FILES, None),
            _ => ("Set Wallpaper", FileFilter::WALLPAPER, start),
        };
        self.chooser_target = target;
        self.chooser = Some(FileChooser::new(&title, confirm, filter, start.as_deref()));
    }

    fn chooser_event(&mut self, event: FileChooserEvent) -> Redraw {
        match event {
            FileChooserEvent::Unchanged => return Redraw::None,
            FileChooserEvent::Changed => {}
            FileChooserEvent::Cancelled => self.chooser = None,
            FileChooserEvent::Picked(path) => {
                let preview = self.chooser.take().and_then(|c| c.preview().cloned());
                let value = path.to_string_lossy().into_owned();
                let target =
                    std::mem::replace(&mut self.chooser_target, ChooserTarget::DefaultWallpaper);
                match target {
                    ChooserTarget::Vpn => {
                        self.status = self.hardware.import_vpn(path).err().map(|e| e.to_string());
                        return Redraw::View;
                    }
                    ChooserTarget::Avatar => {
                        if let Some(accounts) = &mut self.hardware.accounts {
                            accounts.start(crate::accounts::Job::Avatar(path));
                        }
                        return Redraw::View;
                    }
                    ChooserTarget::DefaultWallpaper => {
                        self.save("wallpaper", value.clone());
                    }
                    ChooserTarget::ScheduleRule(index) => {
                        self.mutate_config(|c| {
                            if let Some(rule) = c.wallpaper_schedule.rules.get_mut(index) {
                                rule.wallpaper.clone_from(&value);
                            }
                        });
                    }
                    ChooserTarget::NewRule { name, when } => {
                        self.mutate_config(|c| {
                            if c.wallpaper_schedule
                                .upsert_rule(crystal_config::WallpaperRule {
                                    name,
                                    when,
                                    wallpaper: value.clone(),
                                    enabled: true,
                                })
                            {
                                c.wallpaper_schedule.enabled = true;
                            }
                        });
                    }
                }
                // The chooser already decoded it; reuse that if it is now the active wallpaper.
                if self
                    .store
                    .current()
                    .effective_wallpaper(self.hardware.time())
                    == value
                {
                    self.custom_preview = preview.map(|thumbnail| (value, thumbnail));
                }
            }
        }
        Redraw::View
    }

    fn mutate_config(&mut self, edit: impl FnOnce(&mut Config)) {
        let result = (|| {
            self.store.reload()?;
            let mut c = self.store.current().clone();
            edit(&mut c);
            if c != *self.store.current() {
                self.store.save(c)?;
            }
            Ok::<_, crystal_config::ConfigError>(())
        })();
        self.status = result.err().map(|e| e.to_string());
    }

    fn auto_match_wallpapers(&mut self) {
        let Some(dir) = Self::pictures_wallpapers_dir() else {
            self.status = Some("Pictures directory not found.".into());
            return;
        };
        let mut discovered = crystal_config::discover_wallpapers_in_dir(&dir);
        if discovered.is_empty()
            && let Some(parent) = dir.parent()
            && dir.file_name().is_some_and(|n| n == "wallpapers")
        {
            discovered = crystal_config::discover_wallpapers_in_dir(parent);
        }
        if discovered.is_empty() {
            self.status = Some(format!(
                "No holiday or season PNGs found in {} (e.g. spring.png, christmas.png).",
                dir.display()
            ));
            return;
        }
        let count = discovered.len();
        self.mutate_config(|c| {
            for rule in discovered {
                let _ = c.wallpaper_schedule.upsert_rule(rule);
            }
            c.wallpaper_schedule.enabled = true;
        });
        if self.status.is_none() {
            self.status = Some(format!(
                "Matched {count} scheduled {} from {}.",
                if count == 1 {
                    "wallpaper"
                } else {
                    "wallpapers"
                },
                dir.display()
            ));
        }
    }

    fn arm_clock(&mut self) {
        self.next_minute = self.hardware.time().map(|local| {
            let seconds = 60 - local.second.min(59);
            std::time::Instant::now() + std::time::Duration::from_secs(u64::from(seconds))
        });
    }

    fn save(&mut self, key: &str, value: String) {
        let result = self.save_entries(vec![(key.to_owned(), value)]);
        self.status = match result {
            Ok(()) => {
                let config = self.store.current();
                match key {
                    "wifi" => self.hardware.set_wifi(config.quick.wifi),
                    "bluetooth" => self.hardware.set_bluetooth(config.quick.bluetooth),
                    "airplane" => self
                        .hardware
                        .set_airplane(config.preference("airplane", "off") == "on"),
                    _ => self.hardware.set_output(key, config),
                }
                .err()
                .map(|e| e.to_string())
            }
            Err(e) => Some(e.to_string()),
        };
    }
}

impl Refract {
    /// Writes several preferences in one save.
    fn save_entries(
        &mut self,
        entries: Vec<(String, String)>,
    ) -> Result<(), crystal_config::ConfigError> {
        self.store.reload()?;
        let mut c = self.store.current().clone();
        for (key, value) in entries {
            apply(&mut c, &key, value);
        }
        if c != *self.store.current() {
            self.store.save(c)?;
        }
        Ok(())
    }

    /// Writes preferences the system needs nothing else done for.
    pub(crate) fn save_all(&mut self, entries: Vec<(String, String)>) {
        self.status = self.save_entries(entries).err().map(|e| e.to_string());
    }
}

/// Checks a proxy setting typed into its dialog.
fn check_proxy(key: &str, text: &str) -> Result<(), &'static str> {
    if text.is_empty() || key == "proxy_ignore" {
        return Ok(());
    }
    if text.chars().any(char::is_whitespace) {
        return Err("Remove the spaces");
    }
    if key == "proxy_pac" {
        return ["http://", "https://", "file://"]
            .iter()
            .any(|scheme| text.starts_with(scheme))
            .then_some(())
            .ok_or("Enter an address that starts with http://, https://, or file://");
    }
    let host_port = text.split_once("://").map_or(text, |(_, rest)| rest);
    let host_port = host_port.trim_end_matches('/');
    let host_port = host_port
        .rsplit_once('@')
        .map_or(host_port, |(_, rest)| rest);
    match host_port.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.parse::<u16>().is_ok_and(|p| p > 0) => {
            Ok(())
        }
        _ => Err("Enter a host and port, such as proxy.example.org:3128"),
    }
}

fn apply(c: &mut Config, key: &str, value: String) {
    let on = value == "on";
    let percent = || value.parse::<u8>().unwrap_or(0).min(100);
    match key {
        "wifi" => {
            c.quick.wifi = on;
            if on {
                c.preferences.remove("airplane");
            }
        }
        "bluetooth" => {
            c.quick.bluetooth = on;
            if on {
                c.preferences.remove("airplane");
            }
        }
        "dnd" => c.quick.do_not_disturb = on,
        "power_saver" => c.quick.power_saver = on,
        "volume" => c.quick.volume = percent(),
        "brightness" => c.quick.brightness = percent().max(crystal_config::MIN_BRIGHTNESS),
        "banner" => {
            c.notifications.banner_seconds = if value.starts_with('3') {
                3
            } else if value.starts_with('8') {
                8
            } else {
                5
            }
        }
        "wallpaper" => c.wallpaper = value,
        "wallpaper_schedule" => c.wallpaper_schedule.enabled = on,
        "accent" => c.accent = value,
        "glass" => {
            c.blur = if on {
                c.blur.max(crystal_config::DEFAULT_BLUR)
            } else {
                0
            }
        }
        "motion" => c.animations = on,
        "screen_reader" => c.accessibility.screen_reader = on,
        "assistant" => c.assistant.enabled = on,
        "assistant_act" => c.assistant.act = on,
        "jelly_windows" => c.jelly_windows = on,
        "desktop_snap" => c.desktop_snap_to_grid = on,
        "session_restore" => c.session_restore = on,
        "hot_corner_tl" | "hot_corner_tr" | "hot_corner_bl" | "hot_corner_br" => {
            if let Some(action) = crystal_config::HotCornerAction::parse(&value) {
                let corner = match key {
                    "hot_corner_tl" => &mut c.hot_corners.top_left,
                    "hot_corner_tr" => &mut c.hot_corners.top_right,
                    "hot_corner_bl" => &mut c.hot_corners.bottom_left,
                    _ => &mut c.hot_corners.bottom_right,
                };
                *corner = action;
            }
        }
        "keyboard" => {
            if c.keyboard_layout != value {
                c.keyboard_layout = value;
                c.keyboard_variant.clear();
            }
        }
        "keyboard_variant" => c.keyboard_variant = value,
        "keyboard_compose" => {
            let mut opts: Vec<&str> = c
                .keyboard_options
                .split(',')
                .filter(|opt| !opt.is_empty() && !opt.starts_with("compose:"))
                .collect();
            if !value.is_empty() {
                opts.push(value.as_str());
            }
            c.keyboard_options = opts.join(",");
        }
        "keyboard_per_window" => c.keyboard_per_window = on,
        app if app.starts_with("allow:") => c.notifications.set_allowed(&app[6..], on),
        _ => {
            if key == "airplane" && on {
                c.quick.wifi = false;
                c.quick.bluetooth = false;
            }
            c.preferences.insert(key.into(), value);
        }
    }
}

impl App for Refract {
    type Msg = Msg;

    fn on_config(&mut self, config: &Settings, _: &mut UpdateCx) -> Redraw {
        let changed = self.store.current() != config.current();
        self.store = config.clone();
        if !changed {
            return Redraw::None;
        }
        self.sync_custom_preview(self.page() == Page::Wallpaper);
        Redraw::View
    }

    fn on_outputs(
        &mut self,
        outputs: &[crystal_ui::outputs::OutputInfo],
        _: &mut UpdateCx,
    ) -> Redraw {
        self.displays.set_outputs(outputs);
        self.displays.hdr = outputs
            .iter()
            .map(|output| crate::hardware::connector_supports_hdr(&output.name))
            .collect();
        if self.page() == Page::Display {
            Redraw::View
        } else {
            Redraw::None
        }
    }

    fn on_config_error(&mut self, error: &ConfigError, _: &mut UpdateCx) -> Redraw {
        self.status = Some(error.to_string());
        Redraw::View
    }

    fn view(&self, cx: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        let compact = cx.is_compact();
        let page_slide = self.page_motion.value(self.anim_now);
        if compact && self.phone_stack.detail().is_none() {
            let list = Node::scroll(Scroll::vertical(self.navigation(true)))
                .key(ID_SIDEBAR)
                .fill_width()
                .fill_height()
                .glass(WidgetGlass::Page);
            if page_slide.abs() > 0.001 {
                return Node::stack(crystal_ui::layout::Stack::new(vec![
                    list.width_px(cx.viewport().width)
                        .height_px(cx.viewport().height)
                        .stack_position(Point::new(page_slide * 40.0, 0.0)),
                ]))
                .fill_width()
                .fill_height();
            }
            return list;
        }
        let title = self.page().title();
        let leading = if compact {
            vec![toolbar_back("Settings", Msg::PhoneBack)]
        } else {
            vec![
                Node::icon_button(
                    IconButton::new(IconName::ChevronLeft, "Back")
                        .with_size(28.0)
                        .disabled(self.index == 0)
                        .on_click(Msg::History(-1)),
                ),
                Node::icon_button(
                    IconButton::new(IconName::ChevronRight, "Forward")
                        .with_size(28.0)
                        .disabled(self.index + 1 == self.history.len())
                        .on_click(Msg::History(1)),
                ),
            ]
        };
        let content = self.content(cx);
        let mut column = Column::new(content)
            .with_gap(18.0)
            .node()
            .key(ID_CONTENT)
            .fill_width();
        column.layout.max_width = Some(crystal_ui::widgets::settings::content_width(640.0));
        let mut inner_items = Vec::with_capacity(2);
        if let Some(status) = &self.status {
            let mut status_node = footnote(status).key(ID_STATUS);
            status_node.layout.max_width =
                Some(crystal_ui::widgets::settings::content_width(640.0));
            inner_items.push(status_node);
        }
        inner_items.push(column);
        let top_pad = if !compact && page_slide > 0.001 {
            12.0 + page_slide * 12.0
        } else {
            12.0
        };
        let side_pad = if compact { 16.0 } else { 24.0 };
        let body = Node::scroll(
            Scroll::vertical(
                Column::new(inner_items)
                    .with_align(Align::Center)
                    .with_gap(18.0)
                    .node()
                    .fill_width(),
            )
            .with_offset(self.offset)
            .with_padding(Insets::new(top_pad, side_pad, 12.0, side_pad)),
        )
        .key(ID_BODY)
        .on_scroll_position(Msg::Scroll)
        .grow(1.0)
        .fill_width();
        let detail = Node::column(vec![toolbar(leading, title, compact).key(ID_TOOLBAR), body])
            .glass(WidgetGlass::Page)
            .grow(1.0)
            .fill_height();
        let window = if compact {
            if page_slide.abs() > 0.001 {
                Node::stack(crystal_ui::layout::Stack::new(vec![
                    detail
                        .width_px(cx.viewport().width)
                        .height_px(cx.viewport().height)
                        .stack_position(Point::new(page_slide * 40.0, 0.0)),
                ]))
                .fill_width()
                .fill_height()
            } else {
                detail
            }
        } else {
            Node::row(vec![
                sidebar(self.navigation(false), sidebar_width(SIDEBAR_WIDTH)).key(ID_SIDEBAR),
                detail,
            ])
            .fill_width()
            .fill_height()
        };
        let overlay = match &self.chooser {
            Some(chooser) => Some(chooser.view(cx.viewport(), cx.breakpoint())),
            None => self.dialog_view(cx),
        };
        match overlay {
            Some(dialog) => Node::stack(
                crystal_ui::layout::Stack::new(vec![window, dialog.key(ID_OVERLAY)])
                    .with_align(Align::Stretch, Align::Stretch),
            )
            .fill_width()
            .fill_height(),
            None => window,
        }
    }

    fn update(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::Displays(msg) => self.on_displays(msg),
            Msg::Go(..)
            | Msg::History(..)
            | Msg::PhoneBack
            | Msg::Search
            | Msg::SearchInstalled
            | Msg::Select(..)
            | Msg::AppPage(..)
            | Msg::Scroll(..)
            | Msg::Info(..)
            | Msg::UpdatesPage(..)
            | Msg::InstalledPage(..)
            | Msg::InstalledFilter(..) => self.on_navigation(msg),
            Msg::WallpaperFile
            | Msg::AddSchedulePreset(..)
            | Msg::AddDateRule
            | Msg::AddTimeRule
            | Msg::AddWindowRule
            | Msg::RemoveWindowRule(..)
            | Msg::EditShortcut(..)
            | Msg::ResetAllShortcuts
            | Msg::RuleWallpaper(..)
            | Msg::SelectRuleSpan(..)
            | Msg::SetRuleSpan(..)
            | Msg::ToggleRule(..)
            | Msg::RemoveRule(..)
            | Msg::AutoMatchWallpapers
            | Msg::Chooser(..) => self.on_personalise(msg),
            Msg::Slide(..)
            | Msg::CommitSlider
            | Msg::Allow(..)
            | Msg::Set(..)
            | Msg::SetDefaultApp(..)
            | Msg::InstallApp(..) => self.on_setting(msg),
            Msg::OtherNetwork
            | Msg::Join(..)
            | Msg::Disconnect
            | Msg::Forget(..)
            | Msg::Vpn(..)
            | Msg::RemoveVpn(..)
            | Msg::AddVpn
            | Msg::Hotspot(..)
            | Msg::EditHotspot
            | Msg::EditProxy(..)
            | Msg::BluetoothDevice(..)
            | Msg::RemoveDevice(..) => self.on_connection(msg),
            Msg::Confirm
            | Msg::Cancel
            | Msg::FormPointer(..)
            | Msg::Field(..)
            | Msg::FieldFocus
            | Msg::FormChoice(..)
            | Msg::FormSwitch => self.on_dialog(msg, cx),
            Msg::TestMicrophone
            | Msg::TestNotification
            | Msg::EmptyTrash
            | Msg::CleanTemp
            | Msg::RefreshStorage
            | Msg::CheckUpdates
            | Msg::AllowThunderbolt(..)
            | Msg::ForgetThunderbolt(..)
            | Msg::UpdateFirmware(..)
            | Msg::RunUpdates
            | Msg::RestartForUpdate
            | Msg::OpenEngineSettings(..)
            | Msg::RunUpdatesTerminal
            | Msg::UninstallPackage { .. }
            | Msg::UpdateFlatpak { .. }
            | Msg::Printing(..)
            | Msg::Power(..)
            | Msg::AddPrinter
            | Msg::RefreshPrinters
            | Msg::CopySystemInfo
            | Msg::RefreshAbout => self.on_system(msg, cx),
            Msg::ChangeOwnPassword
            | Msg::ChangeDiskPassword
            | Msg::SetPermission(..)
            | Msg::ForgetPermission(..)
            | Msg::ChangeAvatar
            | Msg::EnrollFinger
            | Msg::CancelEnroll
            | Msg::RemoveFingerprints
            | Msg::SetUserPassword(..)
            | Msg::AddUser
            | Msg::RemoveUser(..)
            | Msg::SetAutoLogin(..)
            | Msg::SetUserAdmin(..) => self.on_accounts(msg),
        }
    }

    fn on_configure(
        &mut self,
        _: SurfaceId,
        size: crystal_ui::geom::Size,
        scale: crystal_ui::geom::Scale,
        _: &crystal_ui::text::TextEngine,
        _: &mut UpdateCx,
    ) -> Redraw {
        let viewport = (
            scale.to_physical_u32(size.width),
            scale.to_physical_u32(size.height),
        );
        if self.hardware.viewport == viewport {
            return Redraw::None;
        }
        self.hardware.viewport = viewport;
        Redraw::View
    }

    fn next_deadline(&self) -> Option<std::time::Instant> {
        self.next_minute
            .into_iter()
            .chain(self.next_animation_deadline())
            .chain(
                self.hardware
                    .storage
                    .as_ref()
                    .and_then(crate::storage::Storage::next_deadline),
            )
            .chain(
                self.hardware
                    .printing
                    .as_ref()
                    .and_then(crate::printing::Printing::next_deadline),
            )
            .min()
    }

    fn on_deadline(&mut self, now: std::time::Instant, _: &mut UpdateCx) -> Redraw {
        let mut redraw = Redraw::None;
        if self.has_active_animations() {
            self.anim_now = now;
            self.switches.retain(|_, tween| tween.is_active(now));
            redraw = Redraw::View;
        }
        if self.next_minute.is_some_and(|minute| minute <= now) {
            self.hardware.read_clock();
            self.arm_clock();
            redraw = Redraw::View;
        }
        if let Some(storage) = &mut self.hardware.storage
            && storage.next_deadline().is_some_and(|due| due <= now)
        {
            storage.refresh();
            redraw = Redraw::View;
        }
        if let Some(printing) = &mut self.hardware.printing {
            printing.on_deadline(now);
        }
        redraw
    }

    fn on_keyboard_focus(&mut self, focused: bool, _: &mut UpdateCx) -> Redraw {
        self.window_focused = focused;
        if let Some(field) = &self.field {
            field.set_focus(focused);
            return Redraw::View;
        }
        if !self.form.is_empty() {
            self.focus_form(self.form_focus);
            return Redraw::View;
        }
        Redraw::None
    }

    fn on_clipboard(&mut self, text: String, _: &mut UpdateCx) -> Redraw {
        self.active_field()
            .map_or(Redraw::None, |field| field.paste(&text).redraw())
    }

    fn on_breakpoint(&mut self, breakpoint: crystal_ui::event::Breakpoint, _: &mut UpdateCx) {
        self.compact = breakpoint.is_compact();
        self.sync_page(self.compact);
    }

    fn on_key(&mut self, _: SurfaceId, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        if !key.pressed {
            return None;
        }
        if let Some(chooser) = &mut self.chooser {
            let event = chooser.key(key);
            return Some(self.chooser_event(event));
        }
        if self.dialog.is_some() {
            match key.key {
                Key::Escape => return Some(self.update(Msg::Cancel, cx)),
                Key::Enter => return Some(self.update(Msg::Confirm, cx)),
                Key::Tab if !self.form.is_empty() => {
                    let count = self.form.len();
                    let next = if key.modifiers.shift {
                        (self.form_focus + count - 1) % count
                    } else {
                        (self.form_focus + 1) % count
                    };
                    self.focus_form(next);
                    return Some(Redraw::View);
                }
                _ => {
                    let field = self.active_field()?;
                    // Keep typing out of focus navigation even when it is a no-op.
                    return Some(field.key(key, cx).redraw());
                }
            }
        }
        if self.installed_searching {
            match key.key {
                // The first Escape clears the search, the next leaves it.
                Key::Escape if self.installed_query.is_empty() => {
                    self.installed_searching = false;
                }
                Key::Escape => self.installed_query.clear(),
                Key::Enter => self.installed_searching = false,
                Key::Backspace => {
                    self.installed_query.pop();
                }
                _ => self
                    .installed_query
                    .push(key.text.filter(|_| self.installed_query.len() < 128)?),
            }
            self.installed_page = 0;
            return Some(Redraw::View);
        }
        if self.searching {
            match key.key {
                Key::Escape => {
                    self.searching = false;
                    self.query.clear();
                }
                Key::Backspace => {
                    self.query.pop();
                }
                Key::Enter => {
                    if let Some(&page) = PAGES
                        .iter()
                        .flat_map(|g| g.iter())
                        .find(|p| self.matches(p.title(), p.keywords()))
                    {
                        return Some(self.update(Msg::Go(page), cx));
                    }
                }
                _ => {
                    if let Some(c) = key.text.filter(|_| self.query.len() < 128) {
                        self.query.push(c);
                    }
                }
            }
        } else if self.page() == Page::Display
            && self.displays.outputs.len() > 1
            && self.selected.is_none()
        {
            if let Some(digit) = key.text.and_then(|c| c.to_digit(10))
                && digit >= 1
                && self.displays.select(digit as usize - 1)
            {
                return Some(Redraw::View);
            }
            if key.modifiers.shift {
                let delta = match key.key {
                    Key::Left => Some((-1, 0)),
                    Key::Right => Some((1, 0)),
                    Key::Up => Some((0, -1)),
                    Key::Down => Some((0, 1)),
                    _ => None,
                };
                if let Some((dx, dy)) = delta {
                    if let Some(entries) = self.displays.nudge(dx, dy) {
                        self.save_all(entries);
                        return Some(Redraw::View);
                    }
                    return Some(Redraw::None);
                }
            }
            return None;
        } else {
            return None;
        }
        Some(Redraw::View)
    }

    fn sources(&self) -> SourceSet<'_> {
        let mut sources = SourceSet::new();
        self.hardware.sources(&mut sources);
        if let Some(loader) = &self.preview_loader {
            sources.push(Source::new(PREVIEW_SOURCE, loader.task.as_fd()));
        }
        if let Some(fd) = self.chooser.as_ref().and_then(FileChooser::source) {
            sources.push(Source::new(CHOOSER_SOURCE, fd));
        }
        for (id, (_, exited)) in (ENGINE_SOURCE..).zip(&self.engine_windows) {
            if let Some(exited) = exited {
                sources.push(Source::new(id, crystal_sys::fd::AsFd::as_fd(exited)));
            }
        }
        sources
    }

    fn on_source(&mut self, id: u32, _: &mut UpdateCx) -> Redraw {
        if (ENGINE_SOURCE..ENGINE_SOURCE + MAX_ENGINE_WINDOWS as u32).contains(&id) {
            self.reap_engine_windows();
            return Redraw::None;
        }
        if id == CHOOSER_SOURCE {
            let Some(chooser) = &mut self.chooser else {
                return Redraw::None;
            };
            let event = chooser.poll();
            return self.chooser_event(event);
        }
        if id == PREVIEW_SOURCE {
            if let Some(thumb) = self.preview_loader.as_ref().and_then(|l| l.task.take())
                && let Some(loader) = self.preview_loader.take()
            {
                self.custom_preview = thumb.map(|t| (loader.path_key, t));
                return Redraw::View;
            }
            return Redraw::None;
        }
        if id != 0 {
            let had_breakdown = self
                .hardware
                .storage
                .as_ref()
                .is_some_and(|s| s.breakdown.is_some());
            let redraw = self.hardware.ready(id);
            if redraw != Redraw::None {
                let has_breakdown = self
                    .hardware
                    .storage
                    .as_ref()
                    .is_some_and(|s| s.breakdown.is_some());
                if !had_breakdown && has_breakdown {
                    let now = Instant::now();
                    self.anim_now = now;
                    self.storage_bar_motion =
                        Tween::start(0.0, 1.0, now, STORAGE_BAR_DURATION, self.motion_policy());
                }
                self.sync_pairing();
                self.sync_wifi_failure();
                self.sync_vpn_failure();
                self.sync_accounts();
                self.sync_printing();
                self.sync_power();
                if let Some(status) = self
                    .hardware
                    .defaults
                    .as_mut()
                    .and_then(|defaults| defaults.status.take())
                {
                    self.status = Some(status);
                }
                if let Some(status) = self
                    .hardware
                    .privacy
                    .as_mut()
                    .and_then(|privacy| privacy.status.take())
                {
                    self.status = Some(status);
                }
                if let Some(status) = self.hardware.storage_status.take() {
                    self.status = Some(status);
                }
                if let Some(status) = self.hardware.updates_status.take() {
                    self.status = Some(status);
                }
            }
            return redraw;
        }
        Redraw::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn printer_addresses_become_uris() {
        assert_eq!(
            printer_address("192.168.1.20").as_deref(),
            Some("ipp://192.168.1.20/ipp/print")
        );
        assert_eq!(
            printer_address("ipps://p.local:631/ipp/print").as_deref(),
            Some("ipps://p.local:631/ipp/print")
        );
        assert_eq!(printer_address("file:///dev/null"), None);
        assert_eq!(printer_address("a b"), None);
    }

    #[test]
    fn settings_pages_reconcile_at_both_breakpoints() {
        let path =
            std::env::temp_dir().join(format!("crystal-refract-test-{}", std::process::id()));
        let mut store = crystal_config::ConfigStore::open(path.join("config.json")).unwrap();
        let mut config = store.current().clone();
        config.wallpaper_schedule.enabled = true;
        config.wallpaper_schedule.rules = vec![
            crystal_config::WallpaperRule {
                name: "Christmas".into(),
                when: crystal_config::WallpaperWindow::Holiday {
                    holiday: crystal_config::Holiday::Christmas,
                    span: crystal_config::HolidaySpan::MonthUntilDayAfter,
                },
                wallpaper: "snow".into(),
                enabled: true,
            },
            crystal_config::WallpaperRule {
                name: "Autumn".into(),
                when: crystal_config::WallpaperWindow::Season(crystal_config::Season::Autumn),
                wallpaper: "ember".into(),
                enabled: true,
            },
            crystal_config::WallpaperRule {
                name: "Night".into(),
                when: crystal_config::WallpaperWindow::TimeRange {
                    start_hour: 20,
                    start_minute: 0,
                    end_hour: 6,
                    end_minute: 0,
                },
                wallpaper: "midnight".into(),
                enabled: true,
            },
        ];
        store.save(config).unwrap();
        let mut app = Refract::new(Settings::new(store), Page::Appearance, false, None);
        assert_eq!(PAGES.iter().map(|group| group.len()).sum::<usize>(), 22);
        for (width, height) in [(880, 620), (390, 740)] {
            app.compact = width < 640;
            let Ok(font) = crystal_renderer::SoftwareFont::open_default() else {
                return;
            };
            let mut surface =
                crystal_ui::HeadlessSurface::new(width, height, crystal_ui::geom::Scale::ONE, font);
            for &page in PAGES.iter().flat_map(|p| p.iter()) {
                app.go(page);
                let frame = surface.render_app(&app);
                assert!(!frame.damage.is_empty(), "{page:?} at {width}px");
                assert!(
                    surface.render_app(&app).damage.is_empty(),
                    "{page:?} repainted without a change"
                );
            }
        }
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn detail_panel_scrolls_and_resets_on_page_change() {
        let path = std::env::temp_dir().join(format!(
            "crystal-refract-scroll-test-{}",
            std::process::id()
        ));
        let store = crystal_config::ConfigStore::open(path.join("config.json")).unwrap();
        let mut app = Refract::new(Settings::new(store), Page::Appearance, false, None);
        let Ok(font) = crystal_renderer::SoftwareFont::open_default() else {
            let _ = std::fs::remove_dir_all(path);
            return;
        };
        // Short viewport so the detail panel overflows vertically.
        let mut surface =
            crystal_ui::HeadlessSurface::new(880, 320, crystal_ui::geom::Scale::ONE, font);
        let before = surface.render_app(&app);
        assert!(!before.damage.is_empty());
        let initial_pixels = surface.pixels().to_vec();

        // Move pointer into the detail pane (right of the 220px sidebar) and scroll down.
        surface.pointer_move(500.0, 180.0);
        assert!(surface.scroll(crystal_ui::layout::Axis::Vertical, 20.0));
        let scrolled = surface.render_dirty();
        assert!(!scrolled.damage.is_empty());
        let scrolled_pixels = surface.pixels().to_vec();
        assert_ne!(scrolled_pixels, initial_pixels);

        // Scroll again and ensure the content keeps advancing rather than snapping back to 0.
        assert!(surface.scroll(crystal_ui::layout::Axis::Vertical, 20.0));
        let scrolled_more = surface.render_dirty();
        assert!(!scrolled_more.damage.is_empty());
        assert_ne!(surface.pixels(), scrolled_pixels.as_slice());

        // Switching pages resets the offset back to the top.
        app.go(Page::Windows);
        assert_eq!(app.offset, 0.0);
        let switched = surface.render_app(&app);
        assert!(!switched.damage.is_empty());

        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn airplane_disables_both_radios_and_enabling_one_clears_airplane_mode() {
        let mut config = Config::default();
        apply(&mut config, "airplane", "on".into());
        assert!(!config.quick.wifi && !config.quick.bluetooth);
        assert_eq!(config.preference("airplane", "off"), "on");
        apply(&mut config, "bluetooth", "on".into());
        assert!(config.quick.bluetooth && !config.quick.wifi);
        assert_eq!(config.preference("airplane", "off"), "off");
    }

    #[test]
    fn animations_advance_and_settle_to_zero_idle_wakeups() {
        let path =
            std::env::temp_dir().join(format!("crystal-refract-anim-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let store = crystal_config::ConfigStore::open(path.join("config.json")).unwrap();
        let mut app = Refract::new(Settings::new(store), Page::Appearance, false, None);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);

        // At rest before any interaction, there are no animation wakeups.
        assert_eq!(app.next_animation_deadline(), None);

        // Navigating to a new page starts a page transition that settles cleanly.
        app.update(Msg::Go(Page::Wifi), &mut cx);
        if app.motion_policy().enabled() {
            assert!(app.next_animation_deadline().is_some());
            let settled = app.anim_now + PAGE_DURATION + Duration::from_millis(10);
            assert_eq!(app.on_deadline(settled, &mut cx), Redraw::View);
            assert_eq!(app.next_animation_deadline(), None);
        }

        // Toggling a switch animates and prunes its tween once settled.
        app.animate_switch("glass", false);
        if app.motion_policy().enabled() {
            assert!(app.switches.contains_key("glass"));
            assert!(app.next_animation_deadline().is_some());
            let settled = app.anim_now + SWITCH_DURATION + Duration::from_millis(10);
            assert_eq!(app.on_deadline(settled, &mut cx), Redraw::View);
            assert!(app.switches.is_empty());
            assert_eq!(app.next_animation_deadline(), None);
        }

        // Disabling animations collapses all durations to zero immediately.
        app.update(Msg::Set("motion", "off".into()), &mut cx);
        assert!(!app.motion_policy().enabled());
        app.update(Msg::Go(Page::About), &mut cx);
        assert_eq!(app.next_animation_deadline(), None);

        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn case_insensitive_search_matches_without_allocating() {
        assert!(contains_ignore_ascii_case("Desktop & Windows", ""));
        assert!(contains_ignore_ascii_case("Desktop & Windows", "win"));
        assert!(contains_ignore_ascii_case("Wi-Fi", "WI-FI"));
        assert!(!contains_ignore_ascii_case("Wi-Fi", "bluetooth"));
        assert!(!contains_ignore_ascii_case("Wi", "Wi-Fi"));
    }

    #[test]
    fn about_page_copies_report_and_drops_state_on_navigation() {
        let path =
            std::env::temp_dir().join(format!("crystal-refract-about-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let store = crystal_config::ConfigStore::open(path.join("config.json")).unwrap();
        let mut app = Refract::new(Settings::new(store), Page::About, false, None);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);

        app.hardware.about = Some(crate::about::AboutInfo {
            device_name: Some("workstation".into()),
            hardware_model: Some("ThinkPad X1 Carbon".into()),
            motherboard: None,
            firmware: Some("LENOVO 1.42 · UEFI".into()),
            cpu: Some("Intel Core i7-1370P · 14 cores / 20 threads · 5.20 GHz".into()),
            memory: Some("31.1 GiB (7.4 GiB used)".into()),
            swap: Some("8.0 GiB (0 B used)".into()),
            gpus: vec!["Intel Iris Xe Graphics · i915".into()],
            displays: vec!["eDP-1 · 2880 × 1800".into()],
            disks: vec!["SK hynix PC801 · 953.9 GiB".into()],
            os_name: "Arch Linux".into(),
            architecture: "64-bit (x86_64)".into(),
            kernel: Some("Linux 6.12.10".into()),
            uptime: Some("3 hours, 10 minutes".into()),
        });

        assert_eq!(app.update(Msg::CopySystemInfo, &mut cx), Redraw::View);
        assert!(app.hardware.about_copied);
        let copied = cx.clipboard_sets();
        assert_eq!(copied.len(), 1);
        assert!(copied[0].contains("ThinkPad X1 Carbon"));
        assert!(copied[0].contains("Intel Core i7-1370P"));
        assert!(copied[0].contains("Intel Iris Xe Graphics · i915"));
        assert!(copied[0].contains("SK hynix PC801 · 953.9 GiB"));

        // Navigating away drops the About snapshot so no memory stays resident.
        app.update(Msg::Go(Page::Appearance), &mut cx);
        assert!(app.hardware.about.is_none());
        assert!(!app.hardware.about_copied);

        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn jelly_windows_toggle_persists_and_matches_search() {
        assert!(contains_ignore_ascii_case(
            Page::Windows.keywords(),
            "jelly"
        ));
        let path =
            std::env::temp_dir().join(format!("crystal-refract-jelly-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let store = crystal_config::ConfigStore::open(path.join("config.json")).unwrap();
        let mut app = Refract::new(Settings::new(store), Page::Windows, false, None);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);

        assert!(!app.store.current().jelly_windows);
        assert_eq!(
            app.update(Msg::Set("jelly_windows", "on".into()), &mut cx),
            Redraw::View
        );
        assert!(app.store.current().jelly_windows);
        assert_eq!(
            app.update(Msg::Set("jelly_windows", "off".into()), &mut cx),
            Redraw::View
        );
        assert!(!app.store.current().jelly_windows);

        std::fs::remove_dir_all(path).unwrap();
    }
}
