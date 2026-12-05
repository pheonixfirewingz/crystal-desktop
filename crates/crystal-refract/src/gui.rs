use crate::admin::SecretString;
use crate::updates::PackageSource;
use crystal_config::{Config, ConfigStore, ConfigWatcher, config_path};
use crystal_sys::fd::AsFd;
use crystal_ui::anim::{MotionPolicy, POPOVER_DURATION, Tween};
use crystal_ui::client::{SurfaceId, SurfaceSpec};
use crystal_ui::dbus::nm::{EapMethod, Join, Secret, Security, SignIn};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Insets, Point};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Row, Scroll};
use crystal_ui::task::Task;
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::{Node, WidgetId};
use crystal_ui::widgets::settings::{
    PushStack, category, footnote, group, row, sidebar, switch_animated, toolbar, toolbar_back,
    value,
};
use crystal_ui::widgets::{
    Avatar, AvatarCache, Button, EditorPointer, FileChooser, FileChooserEvent, FileChooserMsg,
    FileFilter, IconButton, Label, Prompt, SearchField, TextField, Thumbnail, prompt_field,
};
use crystal_ui::{App, Redraw, Source, SourceSet, UpdateCx, ViewCx};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const PREVIEW_SOURCE: u32 = 10;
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
    Node::column(
        Column::new(vec![
            Node::label(
                Label::new(label)
                    .secondary()
                    .with_style(TextStyle::body().with_size(12.0)),
            ),
            Node::row(Row::new(buttons).with_gap(6.0)),
        ])
        .with_gap(4.0),
    )
    .fill_width()
}
const FORM_PRESS: [fn(Point) -> Msg; MAX_FORM_FIELDS] = [
    |p| Msg::FormPress(0, p),
    |p| Msg::FormPress(1, p),
    |p| Msg::FormPress(2, p),
    |p| Msg::FormPress(3, p),
    |p| Msg::FormPress(4, p),
];
const FORM_DRAG: [fn(Point) -> Msg; MAX_FORM_FIELDS] = [
    |p| Msg::FormDrag(0, p),
    |p| Msg::FormDrag(1, p),
    |p| Msg::FormDrag(2, p),
    |p| Msg::FormDrag(3, p),
    |p| Msg::FormDrag(4, p),
];

const ID_SIDEBAR: WidgetId = WidgetId::from_str("refract.sidebar");
const ID_TOOLBAR: WidgetId = WidgetId::from_str("refract.toolbar");
const ID_BODY: WidgetId = WidgetId::from_str("refract.body");
const ID_STATUS: WidgetId = WidgetId::from_str("refract.status");
const ID_CONTENT: WidgetId = WidgetId::from_str("refract.content");
const ID_OVERLAY: WidgetId = WidgetId::from_str("refract.overlay");

fn animations_disabled_by_env() -> bool {
    static DISABLED: OnceLock<bool> = OnceLock::new();
    *DISABLED.get_or_init(|| std::env::var_os("CRYSTAL_DISABLE_ANIMATIONS").is_some())
}

fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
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

fn is_theme_key(key: &str) -> bool {
    matches!(
        key,
        "accent"
            | "glass"
            | "motion"
            | "power_saver"
            | "text_size"
            | "bold_text"
            | "contrast"
            | "wallpaper"
            | "wallpaper_schedule"
    )
}

/// The active custom wallpaper's thumbnail, decoded on a background thread
/// so a large PNG never stalls the UI.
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
            Thumbnail::load_png(&path, (width * 2.0) as u32, (height * 2.0) as u32).ok()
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
    Startup,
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
            "startup" => Self::Startup,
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
            Self::Startup => "Startup Apps",
            Self::Updates => "Software Update",
            Self::About => "About",
        }
    }

    pub const fn icon(self) -> (IconName, ColorToken) {
        use ColorToken::{IconData, Text, Text2};
        use IconName::{
            ArrowsRotate, BatteryThreeQuarters, Bell, Bluetooth, Bolt, CircleHalfStroke,
            CircleInfo, Clock, ComputerMouse, Display, Globe, HardDrive, Image, Keyboard, Language,
            Print, ShieldHalved, TableCellsLarge, TableColumns, UniversalAccess, UserGroup,
            VolumeHigh, Wifi,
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
            Self::Startup => (Bolt, IconData(0xf0a01c)),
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
            Self::Windows => "tiling floating layout workspaces gaps snap",
            Self::Wallpaper => {
                "dark background aurora midnight dusk ember snow nebula schedule holiday season"
            }
            Self::Display => "resolution scale brightness night light refresh",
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
            Self::Startup => "autostart login startup background session",
            Self::Updates => "upgrade version restart",
            Self::About => "version memory budget license",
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
        Page::Startup,
        Page::Updates,
        Page::About,
    ],
];

#[derive(Clone)]
pub enum Msg {
    Go(Page),
    History(isize),
    PhoneBack,
    Search,
    Set(&'static str, String),
    Select(&'static str),
    Allow(String, bool),
    ToggleStartup(String, bool),
    RefreshStartup,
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
    FieldPress(Point),
    FieldDrag(Point),
    /// A press or drag in form field `0`, `1`, …
    FormPress(usize, Point),
    FormDrag(usize, Point),
    FieldFocus,
    Noop,
    TestNotification,
    /// Starts or stops the microphone level meter.
    TestMicrophone,
    EmptyTrash,
    CleanTemp,
    RefreshStorage,
    CheckUpdates,
    RunUpdates,
    RunUpdatesTerminal,
    /// Opens Fcitx5's or IBus's own settings (languages, engines).
    OpenEngineSettings(&'static str),
    UninstallPackage {
        name: String,
        id: String,
        source: PackageSource,
    },
    UpdatesPage(usize),
    InstalledPage(usize),
    InstalledFilter(Option<PackageSource>),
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
    /// A WPA-Enterprise sign-in: user name, password, and the optional
    /// server domain that turns on certificate checks.
    WifiSignIn {
        ssid: String,
        hidden: bool,
        method: EapMethod,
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
    /// Confirm installing available system/app updates.
    RunUpdates { count: usize },
    /// Confirm uninstalling an installed package or Flatpak app.
    UninstallPackage {
        name: String,
        id: String,
        source: PackageSource,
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

/// Which setting the open wallpaper [`FileChooser`] is picking a PNG for.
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
    pub store: ConfigStore,
    watch: ConfigWatcher,
    history: Vec<Page>,
    index: usize,
    phone_stack: PushStack<Page>,
    compact: bool,
    next_minute: Option<std::time::Instant>,
    query: String,
    searching: bool,
    pub app_page: usize,
    pub startup_apps: Vec<crystal_ui::autostart::AutostartEntry>,
    pub updates_page: usize,
    pub installed_page: usize,
    pub installed_filter: Option<PackageSource>,
    pub slider: Option<(&'static str, u8)>,
    pub selected: Option<&'static str>,
    pub selected_rule_span: Option<usize>,
    /// The wallpaper file chooser, while it is open.
    chooser: Option<FileChooser>,
    chooser_target: ChooserTarget,
    /// The active custom wallpaper's thumbnail, held only on the Wallpaper page.
    pub custom_preview: Option<(String, Arc<Thumbnail>)>,
    preview_loader: Option<PreviewLoader>,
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
}

pub fn run(page: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let (store, status) = ConfigStore::open_resilient(config_path()?)?;
    let watch = ConfigWatcher::new(store.path())?;
    let page_id = match page {
        Some("desktop") | None => Page::Appearance,
        Some("power") => Page::Battery,
        Some("network_") => Page::Network,
        Some(requested) => {
            Page::from_id(requested).ok_or_else(|| format!("unknown Refract page: {requested}"))?
        }
    };
    let app = Refract::new(store, watch, page_id, page.is_none(), status);
    crystal_ui::run_with_options(
        SurfaceSpec::toplevel("Refract — Settings", "crystal.refract", (880, 620))
            .with_min_size(280, 120),
        crystal_ui::RunOptions {
            ui_font_only: true,
            ..Default::default()
        },
        app,
    )?;
    Ok(())
}

impl Refract {
    fn new(
        store: ConfigStore,
        watch: ConfigWatcher,
        page: Page,
        phone_list: bool,
        status: Option<String>,
    ) -> Self {
        let name = std::env::var("USER")
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Crystal user".into());
        let mut avatar = AvatarCache::new(112);
        avatar.refresh();
        Self {
            store,
            watch,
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
            startup_apps: if page == Page::Startup {
                crystal_ui::autostart::discover()
            } else {
                Vec::new()
            },
            updates_page: 0,
            installed_page: 0,
            installed_filter: None,
            chooser: None,
            chooser_target: ChooserTarget::DefaultWallpaper,
            custom_preview: None,
            preview_loader: None,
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
        }
    }

    pub(crate) fn motion_policy(&self) -> MotionPolicy {
        let config = self.store.current();
        MotionPolicy {
            animations: config.animations && !animations_disabled_by_env(),
            power_saver: config.quick.power_saver,
            ..MotionPolicy::default()
        }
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

    fn animate_switch(&mut self, key: &str, to_on: bool) {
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
                error,
            },
            vec![
                ("User name", TextField::new(String::new())),
                ("Password", TextField::password()),
                (
                    "Server domain (optional, checks the certificate)",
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

    fn confirm_dialog(&mut self, cx: &mut UpdateCx) {
        let text = self.field.as_ref().map(TextField::take_text);
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        self.field = None;
        match dialog {
            Dialog::WifiPassword {
                ssid, hidden, hint, ..
            } => {
                let password = SecretString::new(text.unwrap_or_default());
                if password.as_str().is_empty() {
                    self.open_dialog(
                        Dialog::WifiPassword {
                            ssid,
                            hidden,
                            hint,
                            error: Some("Enter the network's password".into()),
                        },
                        Some(TextField::password()),
                    );
                    return;
                }
                self.join(ssid, Secret::Password(password.as_str()), hidden, hint);
            }
            Dialog::WifiSignIn {
                ssid,
                hidden,
                method,
                ..
            } => {
                let mut texts = self.take_form().into_iter();
                let identity = texts.next().unwrap_or_default().trim().to_owned();
                let password = SecretString::new(texts.next().unwrap_or_default());
                let domain = texts.next().unwrap_or_default();
                if identity.is_empty() || password.as_str().is_empty() {
                    self.open_sign_in(
                        ssid,
                        hidden,
                        method,
                        Some("Enter your user name and password".into()),
                    );
                    return;
                }
                let sign_in = SignIn {
                    method,
                    identity: &identity,
                    password: password.as_str(),
                    domain: &domain,
                };
                let hint = hidden.then_some(Security::Enterprise);
                self.join(ssid, Secret::Enterprise(sign_in), hidden, hint);
            }
            Dialog::HiddenNetwork { security, .. } => {
                let ssid = self
                    .take_form()
                    .into_iter()
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                if ssid.is_empty() || ssid.len() > 32 {
                    let error = if ssid.is_empty() {
                        "Enter the network's name"
                    } else {
                        "Network names have at most 32 bytes"
                    };
                    self.open_hidden_network(security, Some(error.into()), ssid);
                    return;
                }
                match security {
                    Security::Open => self.join(ssid, Secret::None, true, Some(security)),
                    Security::Enterprise => {
                        self.open_sign_in(ssid, true, EapMethod::Peap, None);
                    }
                    _ => self.open_dialog(
                        Dialog::WifiPassword {
                            ssid,
                            hidden: true,
                            hint: Some(security),
                            error: None,
                        },
                        Some(TextField::password()),
                    ),
                }
            }
            Dialog::RemoveVpn { path, .. } => {
                self.status = self.hardware.remove_vpn(&path).err().map(|e| e.to_string());
            }
            Dialog::VpnSignIn { path, id, .. } => {
                let mut texts = self.take_form().into_iter();
                let user = texts.next().unwrap_or_default().trim().to_owned();
                let password = SecretString::new(texts.next().unwrap_or_default());
                if password.as_str().is_empty() {
                    self.open_vpn_sign_in(path, id, Some("Enter the password".into()));
                    return;
                }
                self.status = self
                    .hardware
                    .sign_in_vpn(&path, &user, password.as_str())
                    .err()
                    .map(|e| e.to_string());
            }
            Dialog::Hotspot { .. } => {
                let mut texts = self.take_form().into_iter();
                let name = texts.next().unwrap_or_default().trim().to_owned();
                let password = SecretString::new(texts.next().unwrap_or_default());
                if let Err(error) = crystal_ui::dbus::nm::hotspot_settings(&name, password.as_str())
                {
                    self.open_hotspot(Some(error.to_string()), Some(name));
                    return;
                }
                self.status = self
                    .hardware
                    .configure_hotspot(&name, password.as_str())
                    .err()
                    .map(|e| e.to_string());
            }
            Dialog::Proxy { key, .. } => {
                let text = text.unwrap_or_default().trim().to_owned();
                if let Err(error) = check_proxy(key, &text) {
                    self.open_proxy(key, Some(error.into()), Some(text));
                    return;
                }
                self.save(key, text, cx);
            }
            Dialog::Pairing => {
                self.status = self
                    .hardware
                    .answer_agent(true, text.as_deref())
                    .err()
                    .map(|e| e.to_string());
            }
            Dialog::Forget(ssid) => {
                self.status = self
                    .hardware
                    .forget_wifi(&ssid)
                    .err()
                    .map(|e| e.to_string());
            }
            Dialog::RemoveDevice(path) => {
                self.status = self
                    .hardware
                    .bluetooth_device(&path, crate::hardware::DeviceAction::Remove)
                    .err()
                    .map(|e| e.to_string());
            }
            Dialog::EmptyTrash { .. } => {
                if let Some(storage) = &mut self.hardware.storage {
                    self.status = Some("Emptying Trash…".into());
                    storage.start_empty_trash();
                }
            }
            Dialog::CleanTemp { .. } => {
                if let Some(storage) = &mut self.hardware.storage {
                    self.status = Some("Cleaning temporary files…".into());
                    storage.start_clean_temp();
                }
            }
            Dialog::RunUpdates { .. } => {
                if let Some(updates) = &mut self.hardware.updates {
                    self.status = None;
                    updates.run_updates();
                }
            }
            Dialog::UninstallPackage { name, id, source } => {
                if let Some(updates) = &mut self.hardware.updates {
                    self.status = None;
                    updates.uninstall_package(name, id, source);
                }
            }
            Dialog::OwnPassword { .. } => {
                let mut texts = self.take_form().into_iter();
                let (current, new, again) = (
                    texts.next().unwrap_or_default(),
                    texts.next().unwrap_or_default(),
                    texts.next().unwrap_or_default(),
                );
                if let Err(error) = crate::accounts::validate_new_password(&new, &again) {
                    self.open_own_password(Some(error.into()));
                    return;
                }
                self.start_account_job(crate::accounts::Job::OwnPassword {
                    current: SecretString::new(current),
                    new: SecretString::new(new),
                });
            }
            Dialog::SetPassword { user, .. } => {
                let mut texts = self.take_form().into_iter();
                let (new, again) = (
                    texts.next().unwrap_or_default(),
                    texts.next().unwrap_or_default(),
                );
                if let Err(error) = crate::accounts::validate_new_password(&new, &again) {
                    self.open_set_password(user, Some(error.into()));
                    return;
                }
                self.start_account_job(crate::accounts::Job::SetPassword {
                    user,
                    new: SecretString::new(new),
                });
            }
            Dialog::AddUser { admin, .. } => {
                let texts = self.take_form();
                let [full_name, user, password, again] =
                    <[String; 4]>::try_from(texts).unwrap_or_else(|_| Default::default());
                let full_name = full_name.trim().to_owned();
                let user = if user.trim().is_empty() {
                    crate::accounts::suggest_username(&full_name)
                } else {
                    user.trim().to_owned()
                };
                let taken = self
                    .hardware
                    .accounts
                    .as_ref()
                    .and_then(|a| a.snapshot.as_ref())
                    .is_some_and(|s| s.accounts.iter().any(|a| a.user == user));
                let check = crate::accounts::validate_full_name(&full_name)
                    .and_then(|()| crate::accounts::validate_username(&user))
                    .and(if taken {
                        Err("That user name is taken")
                    } else {
                        Ok(())
                    })
                    .and_then(|()| crate::accounts::validate_new_password(&password, &again));
                if let Err(error) = check {
                    self.open_add_user(admin, Some(error.into()), [full_name, user]);
                    return;
                }
                self.start_account_job(crate::accounts::Job::Create {
                    full_name,
                    user,
                    password: SecretString::new(password),
                    admin,
                });
            }
            Dialog::RemoveUser(user) => {
                self.start_account_job(crate::accounts::Job::Remove { user });
            }
            Dialog::DiskPassword { .. } => {
                let texts = self.take_form();
                let [current, new, again] =
                    <[String; 3]>::try_from(texts).unwrap_or_else(|_| Default::default());
                let error = if current.is_empty() {
                    Some("Enter the current disk password")
                } else if new.is_empty() {
                    Some("Enter a new disk password")
                } else if new != again {
                    Some("The new disk passwords do not match")
                } else {
                    None
                };
                if let Some(error) = error {
                    self.open_disk_password(Some(error.into()));
                    return;
                }
                let device = self
                    .hardware
                    .privacy
                    .as_ref()
                    .and_then(|p| p.snapshot.as_ref())
                    .and_then(|s| s.luks_device())
                    .map(std::path::Path::to_path_buf);
                if let (Some(privacy), Some(device)) = (&mut self.hardware.privacy, device) {
                    privacy.start(crate::privacy::Job::DiskPassword {
                        device,
                        current: SecretString::new(current),
                        new: SecretString::new(new),
                    });
                }
            }
            Dialog::AddPrinter { .. } => {
                let address = self
                    .take_form()
                    .into_iter()
                    .next()
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                if address.is_empty() {
                    self.open_add_printer(Some("Choose a printer, or enter its address".into()));
                    return;
                }
                let Some(uri) = printer_address(&address) else {
                    self.open_add_printer(Some(
                        "Enter an address such as 192.168.1.20 or ipp://printer.local/ipp/print"
                            .into(),
                    ));
                    return;
                };
                let host = uri
                    .split("://")
                    .nth(1)
                    .and_then(|rest| rest.split(['/', ':']).next())
                    .unwrap_or("Printer")
                    .to_owned();
                self.start_printing(crate::printing::Action::Add {
                    name: crate::printing::queue_name(&host),
                    uri,
                    info: host,
                });
            }
            Dialog::AddDateRule { .. } => {
                let raw = text.unwrap_or_default();
                match crystal_config::WallpaperWindow::parse_date_dialog(&raw) {
                    Ok((name, when)) => {
                        self.open_chooser(ChooserTarget::NewRule { name, when }, None);
                    }
                    Err(error) => {
                        self.open_dialog(
                            Dialog::AddDateRule {
                                error: Some(error.into()),
                            },
                            Some(TextField::new(raw)),
                        );
                    }
                }
            }
            Dialog::AddTimeRule { .. } => {
                let raw = text.unwrap_or_default();
                match crystal_config::WallpaperWindow::parse_time_dialog(&raw) {
                    Ok((name, when)) => {
                        self.open_chooser(ChooserTarget::NewRule { name, when }, None);
                    }
                    Err(error) => {
                        self.open_dialog(
                            Dialog::AddTimeRule {
                                error: Some(error.into()),
                            },
                            Some(TextField::new(raw)),
                        );
                    }
                }
            }
            Dialog::AddWindowRule { .. } => {
                let mut form = self.take_form().into_iter();
                let app_id = form.next().unwrap_or_default().trim().to_owned();
                let tag = form.next().unwrap_or_default().trim().to_owned();
                let ws_raw = form.next().unwrap_or_default();
                let mode_raw = form.next().unwrap_or_default();
                let opacity_raw = form.next().unwrap_or_default();
                let workspace = if ws_raw.trim().is_empty() {
                    None
                } else {
                    match ws_raw.trim().parse::<u8>() {
                        Ok(n) if (1..=9).contains(&n) => Some(n),
                        _ => {
                            self.open_window_rule_form(
                                Some("Workspace must be 1–9 or empty."),
                                [app_id, tag, ws_raw, mode_raw, opacity_raw],
                            );
                            return;
                        }
                    }
                };
                let opacity = if opacity_raw.trim().is_empty() {
                    None
                } else {
                    match opacity_raw.trim().parse::<u8>() {
                        Ok(n) if (10..=100).contains(&n) => Some(n),
                        _ => {
                            self.open_window_rule_form(
                                Some("Opacity must be 10–100 or empty."),
                                [app_id, tag, ws_raw, mode_raw, opacity_raw],
                            );
                            return;
                        }
                    }
                };
                let mode_lower = mode_raw.trim().to_ascii_lowercase();
                let floating = match mode_lower.as_str() {
                    "floating" | "float" => Some(true),
                    "tiled" | "tile" => Some(false),
                    _ => None,
                };
                let always_on_top =
                    matches!(mode_lower.as_str(), "on-top" | "always-on-top" | "top")
                        .then_some(true);
                let pip =
                    matches!(mode_lower.as_str(), "pip" | "picture-in-picture").then_some(true);
                let rule = crystal_config::WindowRule {
                    app_id: app_id.clone(),
                    tag: tag.clone(),
                    workspace,
                    size: None,
                    position: None,
                    floating,
                    always_on_top,
                    pip,
                    opacity,
                };
                if !rule.is_valid() {
                    self.open_window_rule_form(
                        Some("Enter at least an App ID or a Tag."),
                        [app_id, tag, ws_raw, mode_raw, opacity_raw],
                    );
                    return;
                }
                let _ = self.store.reload();
                let mut c = self.store.current().clone();
                if c.window_rules.len() < crystal_config::MAX_WINDOW_RULES {
                    c.window_rules.push(rule);
                    self.status = self.store.save(c).err().map(|e| e.to_string());
                }
            }
            Dialog::EditShortcut {
                action,
                conflict_combo,
                ..
            } => {
                let raw = text.unwrap_or_default();
                let trimmed = raw.trim();
                let _ = self.store.reload();
                let mut c = self.store.current().clone();
                if trimmed.eq_ignore_ascii_case("default") {
                    c.shortcuts.remove(action.id());
                    self.status = self.store.save(c).err().map(|e| e.to_string());
                    return;
                }
                if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("off") {
                    c.shortcuts.insert(action.id().into(), String::new());
                    self.status = self.store.save(c).err().map(|e| e.to_string());
                    return;
                }
                let Some(combo) = crystal_config::KeyCombo::parse(trimmed) else {
                    self.open_dialog(
                        Dialog::EditShortcut {
                            action,
                            conflict_combo: None,
                            conflict_names: None,
                            error: Some(
                                "Use Modifier+Key (e.g. Super+Shift+T), \"off\", or \"default\"."
                                    .into(),
                            ),
                        },
                        Some(TextField::new(raw)),
                    );
                    return;
                };
                let conflicts = crystal_config::shortcut_conflicts(&c.shortcuts, action, combo);
                if !conflicts.is_empty() && conflict_combo != Some(combo) {
                    let names = conflicts
                        .iter()
                        .map(|other| other.label())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.open_dialog(
                        Dialog::EditShortcut {
                            action,
                            conflict_combo: Some(combo),
                            conflict_names: Some(names),
                            error: None,
                        },
                        Some(TextField::new(combo.format())),
                    );
                    return;
                }
                for other in conflicts {
                    c.shortcuts.insert(other.id().into(), String::new());
                }
                if combo == action.default_combo() {
                    c.shortcuts.remove(action.id());
                } else {
                    c.shortcuts.insert(action.id().into(), combo.format());
                }
                self.status = self.store.save(c).err().map(|e| e.to_string());
            }
        }
    }

    fn dialog_view(&self, cx: &ViewCx<'_, Msg>) -> Option<Node<Msg>> {
        use crystal_ui::dbus::bluez::AgentRequest;
        let dialog = self.dialog.as_ref()?;
        let field = self
            .field
            .as_ref()
            .map(|field| field.node(Msg::FieldPress, Msg::FieldDrag, Msg::Noop, Msg::Noop));
        let cancel = ("Cancel".to_owned(), Msg::Cancel);
        let (title, message, icon, confirm): (String, Option<String>, IconName, Option<&str>) =
            match dialog {
                Dialog::WifiPassword { ssid, error, .. } => (
                    format!("Join “{ssid}”"),
                    Some(
                        error
                            .clone()
                            .unwrap_or_else(|| "Enter the network's password.".into()),
                    ),
                    IconName::Lock,
                    Some("Join"),
                ),
                Dialog::WifiSignIn { ssid, error, .. } => (
                    format!("Sign in to “{ssid}”"),
                    Some(error.clone().unwrap_or_else(|| {
                        "This network asks for the account your organisation gave you.".into()
                    })),
                    IconName::Lock,
                    Some("Join"),
                ),
                Dialog::HiddenNetwork { error, .. } => (
                    "Other network".into(),
                    Some(error.clone().unwrap_or_else(|| {
                        "Enter the name of a network that does not broadcast it.".into()
                    })),
                    IconName::Wifi,
                    Some("Next"),
                ),
                Dialog::Forget(ssid) => (
                    format!("Forget “{ssid}”?"),
                    Some("Crystal will no longer join this network by itself, and its password is deleted.".into()),
                    IconName::Wifi,
                    Some("Forget"),
                ),
                Dialog::RemoveDevice(path) => {
                    let name = self
                        .hardware
                        .bluetooth
                        .as_ref()
                        .and_then(|bluetooth| bluetooth.device(path))
                        .map_or("this device", |device| device.label());
                    (
                        format!("Remove {name}?"),
                        Some("It is unpaired. Pair it again to use it.".into()),
                        IconName::Bluetooth,
                        Some("Remove"),
                    )
                }
                Dialog::Pairing => {
                    let request = self
                        .hardware
                        .bluetooth
                        .as_ref()
                        .and_then(|bluetooth| bluetooth.prompt.as_ref())
                        .map(|prompt| prompt.request.clone())?;
                    let device = request.device().to_owned();
                    match request {
                        AgentRequest::Confirm { passkey, .. } => (
                            format!("Pair with {device}?"),
                            Some(format!("Check that {device} shows {passkey:06}.")),
                            IconName::Bluetooth,
                            Some("Pair"),
                        ),
                        AgentRequest::Authorize { .. } => (
                            format!("Pair with {device}?"),
                            None,
                            IconName::Bluetooth,
                            Some("Pair"),
                        ),
                        AgentRequest::Service { .. } => (
                            format!("Allow {device} to connect?"),
                            Some("It is paired but not trusted.".into()),
                            IconName::Bluetooth,
                            Some("Allow"),
                        ),
                        AgentRequest::PinCode { .. } => (
                            format!("Pair with {device}"),
                            Some("Enter the PIN shown on the device or in its manual (often 0000).".into()),
                            IconName::Bluetooth,
                            Some("Pair"),
                        ),
                        AgentRequest::Passkey { .. } => (
                            format!("Pair with {device}"),
                            Some("Enter the six-digit code shown on the device.".into()),
                            IconName::Bluetooth,
                            Some("Pair"),
                        ),
                        AgentRequest::Display { code, .. } => (
                            format!("Pair with {device}"),
                            Some(format!("Type {code} on {device}, then press Enter on it.")),
                            IconName::Bluetooth,
                            None,
                        ),
                    }
                }
                Dialog::EmptyTrash { items, bytes } => (
                    "Empty the Trash?".into(),
                    Some(format!(
                        "Permanently delete {items} {} ({})? This cannot be undone.",
                        if *items == 1 { "item" } else { "items" },
                        crate::storage::format_bytes(*bytes)
                    )),
                    IconName::TrashCan,
                    Some("Empty"),
                ),
                Dialog::CleanTemp { bytes } => (
                    "Clean temporary files?".into(),
                    Some(format!(
                        "Remove {} of cached files from your user cache? Apps will rebuild caches they need.",
                        crate::storage::format_bytes(*bytes)
                    )),
                    IconName::HardDrive,
                    Some("Clean"),
                ),
                Dialog::RunUpdates { count } => (
                    format!(
                        "Install {count} {}?",
                        if *count == 1 { "update" } else { "updates" }
                    ),
                    Some("System updates ask for an administrator before they install.".into()),
                    IconName::ArrowsRotate,
                    Some("Update"),
                ),
                Dialog::UninstallPackage { name, source, .. } => (
                    format!("Uninstall “{name}”?"),
                    Some(if *source == PackageSource::Flatpak {
                        "Remove this Flatpak app from your system?".into()
                    } else {
                        "Remove this package and its unused dependencies? An administrator approves it."
                            .into()
                    }),
                    IconName::TrashCan,
                    Some("Uninstall"),
                ),
                Dialog::OwnPassword { error } => (
                    "Change your password".into(),
                    error.clone(),
                    IconName::Lock,
                    Some("Change"),
                ),
                Dialog::SetPassword { user, error } => (
                    format!("New password for {user}"),
                    Some(error.clone().unwrap_or_else(|| {
                        "They use it the next time they log in.".into()
                    })),
                    IconName::Lock,
                    Some("Set"),
                ),
                Dialog::AddUser { error, .. } => (
                    "Add a user".into(),
                    error.clone(),
                    IconName::UserGroup,
                    Some("Add"),
                ),
                Dialog::RemoveUser(user) => (
                    format!("Remove {user}?"),
                    Some(
                        "They can no longer log in. Their home folder and files are kept.".into(),
                    ),
                    IconName::UserGroup,
                    Some("Remove"),
                ),
                Dialog::AddPrinter { error } => {
                    let searching = self.hardware.printing.as_ref().is_some_and(|p| p.searching);
                    (
                        "Add a printer".into(),
                        Some(error.clone().unwrap_or_else(|| {
                            if searching {
                                "Looking for printers on the network and USB…".into()
                            } else {
                                "Choose a printer below, or enter its network address.".into()
                            }
                        })),
                        IconName::Print,
                        Some("Add"),
                    )
                }
                Dialog::DiskPassword { error } => (
                    "Change the disk password".into(),
                    Some(error.clone().unwrap_or_else(|| {
                        "Keep the new password safe: without it the disk cannot be unlocked."
                            .into()
                    })),
                    IconName::HardDrive,
                    Some("Change"),
                ),
                Dialog::AddDateRule { error } => (
                    "Custom date range".into(),
                    Some(error.clone().unwrap_or_else(|| {
                        "Enter Name, MM-DD to MM-DD (e.g. Holiday, 12-01 to 12-26) or a single date (07-04).".into()
                    })),
                    IconName::Star,
                    Some("Choose Wallpaper…"),
                ),
                Dialog::AddTimeRule { error } => (
                    "Custom time of day".into(),
                    Some(error.clone().unwrap_or_else(|| {
                        "Enter Name, HH:MM to HH:MM in 24-hour time (e.g. Night, 20:00 to 06:00).".into()
                    })),
                    IconName::Clock,
                    Some("Choose Wallpaper…"),
                ),
                Dialog::AddWindowRule { error } => (
                    "Add window rule".into(),
                    Some(error.clone().unwrap_or_else(|| {
                        "Match an app ID (e.g. crystal.onyx) and/or xdg_toplevel_tag_v1 tag.".into()
                    })),
                    IconName::Display,
                    Some("Add rule"),
                ),
                Dialog::RemoveVpn { id, .. } => (
                    format!("Remove “{id}”?"),
                    Some("Its settings and saved password are deleted. Import the file again to use it.".into()),
                    IconName::ShieldHalved,
                    Some("Remove"),
                ),
                Dialog::VpnSignIn { id, error, .. } => (
                    format!("Sign in to “{id}”"),
                    Some(error.clone().map_or_else(
                        || "Enter the account your VPN provider gave you.".into(),
                        |error| format!("{error}. Enter the account your VPN provider gave you."),
                    )),
                    IconName::ShieldHalved,
                    Some("Connect"),
                ),
                Dialog::Hotspot { error } => (
                    "Hotspot".into(),
                    Some(error.clone().unwrap_or_else(|| {
                        "Phones join with this name and password, or by scanning the code.".into()
                    })),
                    IconName::ShareNodes,
                    Some("Save"),
                ),
                Dialog::Proxy { key, error } => {
                    let (title, hint) = match *key {
                        "proxy_http" => ("Web proxy", "Host and port, such as proxy.example.org:3128. Leave empty for none."),
                        "proxy_https" => ("Secure web proxy", "Host and port. Leave empty to use the web proxy."),
                        "proxy_socks" => ("SOCKS proxy", "Host and port of a SOCKS5 proxy, such as 127.0.0.1:1080."),
                        "proxy_ignore" => ("Bypass the proxy for", "Hosts and networks, separated by commas, such as localhost, .example.org, 10.0.0.0/8."),
                        _ => ("Configuration URL", "The address of a PAC file. Leave empty to find one on the network (WPAD)."),
                    };
                    (
                        title.into(),
                        Some(error.clone().unwrap_or_else(|| hint.into())),
                        IconName::Globe,
                        Some("Save"),
                    )
                }
                Dialog::EditShortcut {
                    action,
                    conflict_names,
                    error,
                    ..
                } => (
                    action.label().into(),
                    Some(if let Some(names) = conflict_names {
                        format!(
                            "Conflict: already assigned to {names}. Confirm again to replace it."
                        )
                    } else if let Some(err) = error {
                        err.clone()
                    } else {
                        format!(
                            "Default: {}. Enter Modifier+Key (e.g. Super+Shift+T), \"off\", or \"default\".",
                            action.default_combo().format()
                        )
                    }),
                    IconName::Keyboard,
                    Some(if conflict_names.is_some() {
                        "Replace"
                    } else {
                        "Save"
                    }),
                ),
            };
        let mut extra: Vec<Node<Msg>> = self
            .form
            .iter()
            .take(MAX_FORM_FIELDS)
            .enumerate()
            .map(|(index, (label, field))| {
                prompt_field(
                    label,
                    field.node(FORM_PRESS[index], FORM_DRAG[index], Msg::Noop, Msg::Noop),
                    index == self.form_focus,
                )
            })
            .collect();
        match dialog {
            Dialog::HiddenNetwork { security, .. } => {
                extra.push(choice_row(
                    "Security",
                    HIDDEN_SECURITY
                        .iter()
                        .enumerate()
                        .map(|(i, (option, label))| (*label, *option == *security, i)),
                ));
            }
            Dialog::AddPrinter { .. } => {
                let devices = self
                    .hardware
                    .printing
                    .as_ref()
                    .and_then(|p| p.devices.as_ref());
                for device in devices.into_iter().flatten().take(6) {
                    let label = if device.info.is_empty() {
                        &device.model
                    } else {
                        &device.info
                    };
                    extra.push(
                        Node::button(Button::new(label.as_str()).on_click(Msg::Printing(
                            crate::printing::Action::Add {
                                name: device.queue_name(),
                                uri: device.uri.clone(),
                                info: label.clone(),
                            },
                        )))
                        .fill_width(),
                    );
                }
                if devices.is_some_and(Vec::is_empty) {
                    extra.push(Node::label(
                        Label::new("No printers were found.")
                            .secondary()
                            .with_style(TextStyle::body().with_size(12.0)),
                    ));
                }
            }
            Dialog::WifiSignIn { method, .. } => {
                extra.push(choice_row(
                    "Method",
                    EapMethod::ALL
                        .iter()
                        .enumerate()
                        .map(|(i, option)| (option.label(), option == method, i)),
                ));
            }
            _ => {}
        }
        if let Dialog::AddUser { admin, .. } = dialog {
            extra.push(row(
                "Administrator",
                self.switch("form_admin", *admin, Msg::FormSwitch),
            ));
        }
        Some(
            Prompt {
                title,
                message,
                icon: Some(icon),
                field,
                confirm: confirm.map(|label| (label.to_owned(), Msg::Confirm)),
                cancel,
                inside: Msg::FieldFocus,
            }
            .view_with(
                cx.viewport(),
                cx.breakpoint(),
                self.dialog_motion.value(self.anim_now),
                extra,
            ),
        )
    }

    fn matches(&self, title: &str, keywords: &str) -> bool {
        let q = self.query.trim();
        if q.is_empty() {
            return true;
        }
        contains_ignore_ascii_case(title, q) || contains_ignore_ascii_case(keywords, q)
    }

    fn navigation(&self, phone: bool) -> Node<Msg> {
        let mut rows = Vec::new();
        if phone {
            rows.push(Node::label(
                Label::new("Settings").with_style(
                    TextStyle::body()
                        .with_size(32.0)
                        .with_weight(FontWeight::Bold),
                ),
            ));
        }
        rows.push(
            Node::search_field(SearchField::new(&self.query, "Search").focused(self.searching))
                .height_px(if phone { 36.0 } else { 30.0 })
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
        let account = Node::row(
            Row::new(vec![
                Node::avatar(
                    Avatar::new(&self.name, if phone { 48.0 } else { 34.0 })
                        .with_image(current_avatar),
                ),
                Node::column(Column::new(vec![
                    Node::label(Label::new(&self.name).with_style(TextStyle::label())),
                    value("Local account"),
                ]))
                .grow(1.0),
            ])
            .with_gap(10.0)
            .with_align(Align::Center),
        )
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
                    Node::column(Column::new(items))
                });
            }
        }
        if rows.len() == if phone { 3 } else { 2 } {
            rows.push(value("No results"));
        }
        Node::column(
            Column::new(rows)
                .with_gap(if phone { 16.0 } else { 10.0 })
                .with_padding(Insets::all(if phone { 16.0 } else { 10.0 })),
        )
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
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from)?;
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
            _ => ("Set Wallpaper", FileFilter::PNG, start),
        };
        self.chooser_target = target;
        self.chooser = Some(FileChooser::new(&title, confirm, filter, start.as_deref()));
    }

    fn chooser_event(&mut self, event: FileChooserEvent, cx: &mut UpdateCx) -> Redraw {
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
                        self.save("wallpaper", value.clone(), cx);
                    }
                    ChooserTarget::ScheduleRule(index) => {
                        self.mutate_config(cx, |c| {
                            if let Some(rule) = c.wallpaper_schedule.rules.get_mut(index) {
                                rule.wallpaper.clone_from(&value);
                            }
                        });
                    }
                    ChooserTarget::NewRule { name, when } => {
                        self.mutate_config(cx, |c| {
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

    fn mutate_config(&mut self, cx: &mut UpdateCx, edit: impl FnOnce(&mut Config)) {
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
        self.apply_theme(cx);
    }

    fn auto_match_wallpapers(&mut self, cx: &mut UpdateCx) {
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
        self.mutate_config(cx, |c| {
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

    fn apply_theme(&self, cx: &mut UpdateCx) {
        let config = self.store.current();
        cx.apply_accessibility(config);
        cx.set_motion_policy(self.motion_policy());
    }

    fn save(&mut self, key: &str, value: String, cx: &mut UpdateCx) {
        let result = (|| {
            self.store.reload()?;
            let mut c = self.store.current().clone();
            apply(&mut c, key, value);
            if c != *self.store.current() {
                self.store.save(c)?;
            }
            Ok::<_, crystal_config::ConfigError>(())
        })();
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
        if is_theme_key(key) {
            self.apply_theme(cx);
        }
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

    fn init(&mut self, cx: &mut UpdateCx) -> Redraw {
        self.apply_theme(cx);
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
        let mut column = Node::column(Column::new(content).with_gap(18.0))
            .key(ID_CONTENT)
            .fill_width();
        column.layout.max_width = Some(640.0);
        let mut inner_items = Vec::with_capacity(2);
        if let Some(status) = &self.status {
            let mut status_node = footnote(status).key(ID_STATUS);
            status_node.layout.max_width = Some(640.0);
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
                Node::column(
                    Column::new(inner_items)
                        .with_align(Align::Center)
                        .with_gap(18.0),
                )
                .fill_width(),
            )
            .with_offset(self.offset)
            .with_padding(Insets::new(top_pad, side_pad, 12.0, side_pad)),
        )
        .key(ID_BODY)
        .on_scroll_position(Msg::Scroll)
        .grow(1.0)
        .fill_width();
        let detail = Node::column(Column::new(vec![
            toolbar(leading, title, compact).key(ID_TOOLBAR),
            body,
        ]))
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
            Node::row(Row::new(vec![
                sidebar(self.navigation(false)).key(ID_SIDEBAR),
                detail,
            ]))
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
        let mut needs_sync = false;
        match msg {
            Msg::Go(page) => {
                if page == Page::Startup {
                    self.startup_apps = crystal_ui::autostart::discover();
                }
                self.go(page);
                needs_sync = true;
            }
            Msg::ToggleStartup(id, enabled) => {
                if let Err(error) = crystal_ui::autostart::set_enabled(&id, enabled) {
                    self.status = Some(format!("Could not update startup app: {error}"));
                } else {
                    self.startup_apps = crystal_ui::autostart::discover();
                }
            }
            Msg::RefreshStartup => {
                self.startup_apps = crystal_ui::autostart::discover();
            }
            Msg::History(step) => {
                let next = self
                    .index
                    .saturating_add_signed(step)
                    .min(self.history.len() - 1);
                if next != self.index {
                    self.index = next;
                    self.reset_page();
                    self.start_page_motion(1.0, PAGE_DURATION);
                    needs_sync = true;
                }
            }
            Msg::PhoneBack => {
                self.phone_stack.pop();
                self.reset_page();
                self.start_page_motion(-1.0, PHONE_PUSH_DURATION);
                needs_sync = true;
            }
            Msg::Search => self.searching = true,
            Msg::Select(key) => {
                self.selected_rule_span = None;
                self.selected = (self.selected != Some(key)).then_some(key);
                if self.selected.is_some() {
                    let now = Instant::now();
                    self.anim_now = now;
                    self.dropdown_motion =
                        Tween::start(0.0, 1.0, now, DROPDOWN_DURATION, self.motion_policy());
                }
            }
            Msg::WallpaperFile => self.open_chooser(ChooserTarget::DefaultWallpaper, None),
            Msg::AddSchedulePreset(when) => {
                self.selected = None;
                self.selected_rule_span = None;
                let name = when.default_name();
                self.open_chooser(ChooserTarget::NewRule { name, when }, None);
            }
            Msg::AddDateRule => {
                self.selected = None;
                self.selected_rule_span = None;
                self.open_dialog(
                    Dialog::AddDateRule { error: None },
                    Some(TextField::new(String::new())),
                );
            }
            Msg::AddTimeRule => {
                self.selected = None;
                self.selected_rule_span = None;
                self.open_dialog(
                    Dialog::AddTimeRule { error: None },
                    Some(TextField::new(String::new())),
                );
            }
            Msg::AddWindowRule => {
                self.selected = None;
                self.open_window_rule_form(None, Default::default());
            }
            Msg::RemoveWindowRule(index) => {
                let _ = self.store.reload();
                let mut c = self.store.current().clone();
                if index < c.window_rules.len() {
                    c.window_rules.remove(index);
                    self.status = self.store.save(c).err().map(|e| e.to_string());
                }
            }
            Msg::EditShortcut(action) => {
                self.selected = None;
                let current =
                    crystal_config::effective_shortcut(&self.store.current().shortcuts, action)
                        .map_or_else(|| "off".into(), crystal_config::KeyCombo::format);
                self.open_dialog(
                    Dialog::EditShortcut {
                        action,
                        conflict_combo: None,
                        conflict_names: None,
                        error: None,
                    },
                    Some(TextField::new(current)),
                );
            }
            Msg::ResetAllShortcuts => {
                let _ = self.store.reload();
                let mut c = self.store.current().clone();
                if !c.shortcuts.is_empty() {
                    c.shortcuts.clear();
                    self.status = self.store.save(c).err().map(|e| e.to_string());
                }
            }
            Msg::RuleWallpaper(index) => {
                self.selected_rule_span = None;
                let current = self
                    .store
                    .current()
                    .wallpaper_schedule
                    .rules
                    .get(index)
                    .map(|rule| rule.wallpaper.clone());
                self.open_chooser(ChooserTarget::ScheduleRule(index), current.as_deref());
            }
            Msg::SelectRuleSpan(index) => {
                self.selected = None;
                self.selected_rule_span = (self.selected_rule_span != Some(index)).then_some(index);
                if self.selected_rule_span.is_some() {
                    let now = Instant::now();
                    self.anim_now = now;
                    self.dropdown_motion =
                        Tween::start(0.0, 1.0, now, DROPDOWN_DURATION, self.motion_policy());
                }
            }
            Msg::SetRuleSpan(index, span) => {
                self.selected_rule_span = None;
                self.mutate_config(cx, |c| {
                    if let Some(rule) = c.wallpaper_schedule.rules.get_mut(index)
                        && let crystal_config::WallpaperWindow::Holiday { span: current, .. } =
                            &mut rule.when
                    {
                        *current = span;
                    }
                });
                needs_sync = true;
            }
            Msg::ToggleRule(index) => {
                let mut next_on = None;
                self.mutate_config(cx, |c| {
                    if let Some(rule) = c.wallpaper_schedule.rules.get_mut(index) {
                        rule.enabled = !rule.enabled;
                        next_on = Some(rule.enabled);
                    }
                });
                if let Some(on) = next_on {
                    self.animate_switch(&format!("rule:{index}"), on);
                }
                needs_sync = true;
            }
            Msg::RemoveRule(index) => {
                self.selected_rule_span = None;
                self.mutate_config(cx, |c| {
                    if index < c.wallpaper_schedule.rules.len() {
                        c.wallpaper_schedule.rules.remove(index);
                    }
                });
                needs_sync = true;
            }
            Msg::AutoMatchWallpapers => {
                self.auto_match_wallpapers(cx);
                needs_sync = true;
            }
            Msg::Chooser(msg) => {
                let Some(chooser) = &mut self.chooser else {
                    return Redraw::None;
                };
                let event = chooser.update(msg);
                return self.chooser_event(event, cx);
            }
            Msg::OtherNetwork => self.open_hidden_network(Security::Psk, None, String::new()),
            Msg::Slide(key, value) => {
                if self.slider == Some((key, value)) {
                    return Redraw::None;
                }
                self.slider = Some((key, value));
                // Volume follows the slider like Quick Settings does.
                if let Err(error) = self.hardware.preview_level(key, value) {
                    self.status = Some(error.to_string());
                }
                return Redraw::View;
            }
            Msg::CommitSlider => {
                if let Some((key, value)) = self.slider.take() {
                    if crate::hardware::Hardware::is_sound_key(key) {
                        self.status = self
                            .hardware
                            .set_sound(key, &value.to_string())
                            .err()
                            .map(|e| e.to_string());
                    } else {
                        self.save(key, value.to_string(), cx);
                    }
                }
            }
            Msg::AppPage(page) => self.app_page = page,
            Msg::Allow(id, on) => {
                let switch_key = format!("allow:{id}");
                self.animate_switch(&switch_key, on);
                self.save(&switch_key, if on { "on" } else { "off" }.into(), cx);
            }
            Msg::Set(key, value) => {
                self.selected = None;
                if value == "on" || value == "off" {
                    let on = value == "on";
                    self.animate_switch(key, on);
                    if key == "glass" {
                        self.animate_switch("reduce_glass", !on);
                    } else if key == "motion" {
                        self.animate_switch("reduce_motion", !on);
                    }
                }
                // Settings the system keeps itself are not written to config.
                let result = match key {
                    "output_device" => Some(self.hardware.set_output_device(&value)),
                    "input_device" => Some(self.hardware.set_input_device(&value)),
                    "timezone" => Some(self.hardware.set_timezone(&value)),
                    "auto_time" => Some(self.hardware.set_ntp(value == "on")),
                    key if crate::hardware::Hardware::is_sound_key(key) => {
                        Some(self.hardware.set_sound(key, &value))
                    }
                    _ => None,
                };
                // Without Location services Crystal forgets where it was;
                // Night Light falls back to the time zone's coordinates.
                if key == "location" && value == "off" {
                    self.save("night_light_location", String::new(), cx);
                }
                match result {
                    Some(result) => self.status = result.err().map(|e| e.to_string()),
                    None => self.save(key, value, cx),
                }
                if matches!(key, "wallpaper" | "wallpaper_schedule") {
                    needs_sync = true;
                }
            }
            Msg::Scroll(offset) => {
                self.offset = offset;
                return Redraw::None;
            }
            Msg::Info(info) => self.status = Some(info.into()),
            Msg::Join(ssid) => self.join(ssid, Secret::None, false, None),
            Msg::Disconnect => {
                self.status = self.hardware.disconnect_wifi().err().map(|e| e.to_string())
            }
            Msg::Forget(ssid) => self.open_dialog(Dialog::Forget(ssid), None),
            Msg::Vpn(path, on) => {
                self.status = self
                    .hardware
                    .set_vpn(&path, on)
                    .err()
                    .map(|e| e.to_string());
                if self.status.is_none() {
                    self.animate_switch(&format!("vpn:{path}"), on);
                }
                // Quick Settings switches the VPN used last.
                let id = self
                    .hardware
                    .wifi
                    .as_ref()
                    .and_then(|nm| nm.vpns().iter().find(|vpn| vpn.path == path))
                    .map(|vpn| vpn.id.clone());
                if on
                    && let Some(id) = id
                    && self.store.current().preference("vpn", "") != id
                {
                    self.save("vpn", id, cx);
                }
            }
            Msg::RemoveVpn(path) => {
                let id = self
                    .hardware
                    .wifi
                    .as_ref()
                    .and_then(|nm| nm.vpns().iter().find(|vpn| vpn.path == path))
                    .map_or_else(|| "this VPN".to_owned(), |vpn| vpn.id.clone());
                self.open_dialog(Dialog::RemoveVpn { path, id }, None);
            }
            Msg::AddVpn => self.open_chooser(ChooserTarget::Vpn, None),
            Msg::Hotspot(on) => {
                self.status = self.hardware.set_hotspot(on).err().map(|e| e.to_string());
                if self.status.is_none() {
                    self.animate_switch("hotspot", on);
                }
            }
            Msg::EditHotspot => self.open_hotspot(None, None),
            Msg::EditProxy(key) => self.open_proxy(key, None, None),
            Msg::BluetoothDevice(path) => {
                self.status = self
                    .hardware
                    .bluetooth_device(&path, crate::hardware::DeviceAction::Toggle)
                    .err()
                    .map(|e| e.to_string());
            }
            Msg::RemoveDevice(path) => self.open_dialog(Dialog::RemoveDevice(path), None),
            Msg::Confirm => self.confirm_dialog(cx),
            Msg::Cancel => self.close_dialog(),
            Msg::FormPress(index, point) | Msg::FormDrag(index, point) => {
                if index != self.form_focus {
                    self.focus_form(index);
                }
                let Some((_, field)) = self.form.get(index) else {
                    return Redraw::None;
                };
                let event = if matches!(msg, Msg::FormPress(..)) {
                    EditorPointer::Press(point)
                } else {
                    EditorPointer::Drag(point)
                };
                field.pointer(event, cx.modifiers().shift);
                return Redraw::View;
            }
            Msg::FieldPress(point) | Msg::FieldDrag(point) => {
                let Some(field) = &self.field else {
                    return Redraw::None;
                };
                let event = if matches!(msg, Msg::FieldPress(_)) {
                    EditorPointer::Press(point)
                } else {
                    EditorPointer::Drag(point)
                };
                return field.pointer(event, cx.modifiers().shift);
            }
            Msg::FieldFocus | Msg::Noop => return Redraw::None,
            Msg::TestMicrophone => {
                self.status = self.hardware.toggle_meter().err().map(|e| e.to_string());
            }
            Msg::TestNotification => {
                self.status = crystal_ui::dbus::send_test_notification()
                    .err()
                    .map(|e| e.to_string());
            }
            Msg::EmptyTrash => {
                if let Some(trash) = self
                    .hardware
                    .storage
                    .as_ref()
                    .and_then(|s| s.breakdown.as_ref())
                    .map(|b| b.trash)
                    .filter(|t| t.items > 0)
                {
                    self.open_dialog(
                        Dialog::EmptyTrash {
                            items: trash.items,
                            bytes: trash.bytes,
                        },
                        None,
                    );
                }
            }
            Msg::CleanTemp => {
                if let Some(bytes) = self
                    .hardware
                    .storage
                    .as_ref()
                    .and_then(|s| s.breakdown.as_ref())
                    .map(|b| b.temp_bytes)
                    .filter(|&bytes| bytes > 0)
                {
                    self.open_dialog(Dialog::CleanTemp { bytes }, None);
                }
            }
            Msg::RefreshStorage => {
                if let Some(storage) = &mut self.hardware.storage {
                    storage.refresh();
                }
            }
            Msg::CheckUpdates => {
                if let Some(updates) = &mut self.hardware.updates {
                    self.status = None;
                    updates.check();
                }
                if let Some(firmware) = &mut self.hardware.firmware {
                    firmware.load(true);
                }
            }
            Msg::AllowThunderbolt(uid) => {
                if let Some(thunderbolt) = &mut self.hardware.thunderbolt {
                    thunderbolt.start(crate::thunderbolt::Job::Allow(uid));
                }
            }
            Msg::ForgetThunderbolt(uid) => {
                if let Some(thunderbolt) = &mut self.hardware.thunderbolt {
                    thunderbolt.start(crate::thunderbolt::Job::Forget(uid));
                }
            }
            Msg::UpdateFirmware(device) => {
                if let Some(firmware) = &mut self.hardware.firmware {
                    self.status = None;
                    firmware.install(device);
                }
            }
            Msg::RunUpdates => {
                if let Some(count) = self
                    .hardware
                    .updates
                    .as_ref()
                    .filter(|u| !u.busy() && !u.snapshot.pending.is_empty())
                    .map(|u| u.snapshot.pending.len())
                {
                    self.open_dialog(Dialog::RunUpdates { count }, None);
                }
            }
            Msg::OpenEngineSettings(program) => {
                let mut command = std::process::Command::new(program);
                match crystal_sys::process::spawn(&mut command) {
                    // Reaped when it closes, off the event loop.
                    Ok(mut child) => {
                        std::thread::spawn(move || child.wait());
                    }
                    Err(error) => self.status = Some(format!("Could not open {program}: {error}")),
                }
            }
            Msg::RunUpdatesTerminal => {
                if let Some(updates) = &mut self.hardware.updates
                    && !updates.busy()
                {
                    self.status = None;
                    updates.run_updates_in_terminal();
                }
            }
            Msg::UninstallPackage { name, id, source } => {
                if self.hardware.updates.as_ref().is_some_and(|u| !u.busy()) {
                    self.open_dialog(Dialog::UninstallPackage { name, id, source }, None);
                }
            }
            Msg::ChangeOwnPassword => self.open_own_password(None),
            Msg::ChangeDiskPassword => self.open_disk_password(None),
            Msg::Printing(action) => self.start_printing(action),
            Msg::Power(job) => self.start_power(job),
            Msg::SetDefaultApp(role, app) => {
                self.selected = None;
                if let Some(defaults) = &mut self.hardware.defaults {
                    defaults.set(role, &app);
                }
            }
            Msg::InstallApp(role) => {
                if let Some(defaults) = &mut self.hardware.defaults {
                    defaults.install(role);
                }
            }
            Msg::AddPrinter => {
                self.open_add_printer(None);
                if let Some(printing) = &mut self.hardware.printing {
                    printing.start(crate::printing::Action::FindDevices);
                }
            }
            Msg::RefreshPrinters => {
                if let Some(printing) = &mut self.hardware.printing {
                    printing.reload();
                }
            }
            Msg::SetPermission(record, allowed) => {
                let key = format!("perm:{}:{}", record.resource.label(), record.app);
                self.animate_switch(&key, allowed);
                if let Some(privacy) = &mut self.hardware.privacy {
                    privacy.start(crate::privacy::Job::Set(record, allowed));
                }
            }
            Msg::ForgetPermission(record) => {
                if let Some(privacy) = &mut self.hardware.privacy {
                    privacy.start(crate::privacy::Job::Forget(record));
                }
            }
            Msg::ChangeAvatar => self.open_chooser(ChooserTarget::Avatar, None),
            Msg::EnrollFinger => {
                if let Some(fingerprint) = &mut self.hardware.fingerprint {
                    fingerprint.enroll();
                }
            }
            Msg::CancelEnroll => {
                if let Some(fingerprint) = &mut self.hardware.fingerprint {
                    fingerprint.cancel();
                }
            }
            Msg::RemoveFingerprints => {
                if let Some(fingerprint) = &mut self.hardware.fingerprint {
                    fingerprint.remove_all();
                }
            }
            Msg::SetUserPassword(user) => self.open_set_password(user, None),
            Msg::AddUser => self.open_add_user(false, None, Default::default()),
            Msg::RemoveUser(user) => self.open_dialog(Dialog::RemoveUser(user), None),
            Msg::SetAutoLogin(on) => {
                self.animate_switch("auto_login", on);
                let user = on.then(|| {
                    self.hardware
                        .accounts
                        .as_ref()
                        .and_then(|a| a.snapshot.as_ref())
                        .and_then(|s| s.current())
                        .map_or_else(|| self.name.clone(), |me| me.user.clone())
                });
                self.start_account_job(crate::accounts::Job::AutoLogin(user));
            }
            Msg::SetUserAdmin(user, admin) => {
                self.start_account_job(crate::accounts::Job::SetAdmin { user, admin });
            }
            Msg::FormChoice(index) => match &mut self.dialog {
                Some(Dialog::HiddenNetwork { security, .. }) => {
                    if let Some((option, _)) = HIDDEN_SECURITY.get(index) {
                        *security = *option;
                    }
                }
                Some(Dialog::WifiSignIn { method, .. }) => {
                    if let Some(option) = EapMethod::ALL.get(index) {
                        *method = *option;
                    }
                }
                _ => {}
            },
            Msg::FormSwitch => {
                if let Some(Dialog::AddUser { admin, .. }) = &mut self.dialog {
                    *admin = !*admin;
                    let on = *admin;
                    self.animate_switch("form_admin", on);
                }
            }
            Msg::UpdatesPage(page) => self.updates_page = page,
            Msg::InstalledPage(page) => self.installed_page = page,
            Msg::InstalledFilter(filter) => {
                self.installed_filter = filter;
                self.installed_page = 0;
            }
        }
        if needs_sync {
            self.sync_page(self.compact);
        }
        Redraw::View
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
            .chain(self.field.as_ref().and_then(|field| field.deadline()))
            .chain(self.form.iter().filter_map(|(_, field)| field.deadline()))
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
        let mut redraw = self
            .field
            .as_ref()
            .map_or(Redraw::None, |field| field.tick(now));
        for (_, field) in &self.form {
            if field.tick(now) != Redraw::None {
                redraw = Redraw::View;
            }
        }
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
            return Some(self.chooser_event(event, cx));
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
        } else {
            return None;
        }
        Some(Redraw::View)
    }

    fn sources(&self) -> SourceSet<'_> {
        let mut sources = SourceSet::single(Source::new(0, self.watch.as_fd()));
        self.hardware.sources(&mut sources);
        if let Some(loader) = &self.preview_loader {
            sources.push(Source::new(PREVIEW_SOURCE, loader.task.as_fd()));
        }
        sources
    }

    fn on_source(&mut self, id: u32, cx: &mut UpdateCx) -> Redraw {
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
        if !self.watch.changed().unwrap_or(false) {
            return Redraw::None;
        }
        match self.store.reload() {
            Ok(false) => Redraw::None,
            Ok(true) => {
                self.apply_theme(cx);
                self.sync_custom_preview(self.page() == Page::Wallpaper);
                Redraw::View
            }
            Err(e) => {
                self.status = Some(e.to_string());
                Redraw::View
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestSettings(std::path::PathBuf);

    impl TestSettings {
        fn new(case: &str, page: Page, phone_list: bool) -> (Self, Refract) {
            let root = Self(std::env::temp_dir().join(format!(
                "crystal-refract-{case}-test-{}",
                std::process::id()
            )));
            let store = ConfigStore::open(root.0.join("config.json")).unwrap();
            let watch = ConfigWatcher::new(store.path()).unwrap();
            (root, Refract::new(store, watch, page, phone_list, None))
        }
    }

    impl Drop for TestSettings {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn page_ids_preserve_settings_deep_links_and_titles() {
        let links = [
            ("wifi", Page::Wifi, "Wi-Fi"),
            ("bluetooth", Page::Bluetooth, "Bluetooth"),
            ("network", Page::Network, "Network"),
            ("notifications", Page::Notifications, "Notifications"),
            ("sound", Page::Sound, "Sound"),
            ("appearance", Page::Appearance, "Appearance"),
            ("windows", Page::Windows, "Desktop & Windows"),
            ("wallpaper", Page::Wallpaper, "Wallpaper"),
            ("display", Page::Display, "Displays"),
            ("accessibility", Page::Accessibility, "Accessibility"),
            ("battery", Page::Battery, "Battery"),
            ("storage", Page::Storage, "Storage"),
            ("keyboard", Page::Keyboard, "Keyboard"),
            ("mouse", Page::Mouse, "Mouse & Touchpad"),
            ("printers", Page::Printers, "Printers & Scanners"),
            ("users", Page::Users, "Users & Accounts"),
            ("privacy", Page::Privacy, "Privacy & Security"),
            ("datetime", Page::DateTime, "Date & Time"),
            ("language", Page::Language, "Language & Region"),
            ("defaults", Page::Defaults, "Default Apps"),
            ("startup", Page::Startup, "Startup Apps"),
            ("updates", Page::Updates, "Software Update"),
            ("about", Page::About, "About"),
        ];
        for (id, page, title) in links {
            assert_eq!(Page::from_id(id), Some(page), "{id}");
            assert_eq!(page.title(), title, "{id}");
        }
        for invalid in ["", "Wi-Fi", "unknown"] {
            assert_eq!(Page::from_id(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn phone_back_hides_detail_and_disarms_its_clock() {
        let (_root, mut app) = TestSettings::new("phone-back", Page::DateTime, true);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        app.compact = true;
        app.sync_page(true);
        assert_eq!(app.phone_stack.detail(), None);
        assert!(app.next_minute.is_none());

        app.update(Msg::Go(Page::DateTime), &mut cx);
        assert_eq!(app.phone_stack.detail(), Some(&Page::DateTime));
        assert!(app.next_minute.is_some());

        app.update(Msg::PhoneBack, &mut cx);
        assert_eq!(app.phone_stack.detail(), None);
        assert!(app.next_minute.is_none());
    }

    #[test]
    fn rejected_window_rules_keep_the_form_values_for_retry() {
        let (_root, mut app) = TestSettings::new("rule-retry", Page::Windows, false);
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        for (fields, expected_error) in [
            (
                ["org.example.Editor", "draft", " 10 ", " PiP ", " 70 "],
                "Workspace must be 1–9 or empty.",
            ),
            (
                ["org.example.Editor", "draft", " 9 ", " PiP ", " 101 "],
                "Opacity must be 10–100 or empty.",
            ),
            (
                ["", "", " 9 ", " PiP ", " 10 "],
                "Enter at least an App ID or a Tag.",
            ),
        ] {
            app.open_window_rule_form(None, fields.map(str::to_owned));
            app.update(Msg::Confirm, &mut cx);
            assert!(app.store.current().window_rules.is_empty());
            let Some(Dialog::AddWindowRule { error }) = &app.dialog else {
                panic!("expected the rule editor to reopen");
            };
            assert_eq!(error.as_deref(), Some(expected_error));
            assert_eq!(app.take_form(), fields);
        }

        app.open_window_rule_form(
            None,
            ["", "draft", " 9 ", " PiP ", " 10 "].map(str::to_owned),
        );
        app.update(Msg::Confirm, &mut cx);
        assert!(app.dialog.is_none());
        let [rule] = app.store.current().window_rules.as_slice() else {
            panic!("expected exactly one saved rule");
        };
        assert!(rule.app_id.is_empty());
        assert_eq!(rule.tag, "draft");
        assert_eq!(rule.workspace, Some(9));
        assert_eq!(rule.pip, Some(true));
        assert_eq!(rule.opacity, Some(10));
    }

    #[test]
    fn each_hot_corner_updates_independently_and_ignores_invalid_actions() {
        use crystal_config::HotCornerAction::{Lock, Overview, QuickSettings, Start};

        let mut config = Config::default();
        for (key, action) in [
            ("hot_corner_tl", "overview"),
            ("hot_corner_tr", "start"),
            ("hot_corner_bl", "quick_settings"),
            ("hot_corner_br", "lock"),
        ] {
            apply(&mut config, key, action.into());
            apply(&mut config, key, "invalid action".into());
        }
        let corners = config.hot_corners;
        assert_eq!(
            [
                corners.top_left,
                corners.top_right,
                corners.bottom_left,
                corners.bottom_right
            ],
            [Overview, Start, QuickSettings, Lock]
        );
    }

    #[test]
    fn wallpaper_decode_failure_is_consumed_once_and_leaves_no_preview() {
        use crystal_sys::poll::{PollFd, wait};

        let (root, mut app) = TestSettings::new("preview-failure", Page::Wallpaper, false);
        let invalid_image = root.0.join("invalid.png");
        std::fs::write(&invalid_image, b"not a PNG").unwrap();
        app.preview_loader = PreviewLoader::start(invalid_image.to_str().unwrap().to_owned());
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);
        {
            let sources = app.sources();
            let source = sources
                .iter()
                .find(|source| source.id == PREVIEW_SOURCE)
                .unwrap();
            let mut fds = [PollFd::readable(source.fd)];
            assert_eq!(wait(&mut fds, Some(Duration::from_secs(3))).unwrap(), 1);
        }
        assert_eq!(app.on_source(PREVIEW_SOURCE, &mut cx), Redraw::View);
        assert!(app.custom_preview.is_none());
        assert!(
            app.sources()
                .iter()
                .all(|source| source.id != PREVIEW_SOURCE)
        );
        assert_eq!(app.on_source(PREVIEW_SOURCE, &mut cx), Redraw::None);
    }

    #[test]
    fn installed_package_filters_show_only_the_selected_source_and_reset_pagination() {
        use crate::updates::{InstalledPackage, UpdateSnapshot, Updates};
        use crystal_ui::tree::NodeKind;
        use crystal_ui::widgets::LeafWidget;

        fn collect_labels<'a>(nodes: &'a [Node<Msg>], text: &mut Vec<&'a str>) {
            for node in nodes {
                if let NodeKind::Leaf(LeafWidget::Label(label)) = &node.kind {
                    text.push(&label.text);
                }
                collect_labels(&node.children, text);
            }
        }

        let (_root, mut app) = TestSettings::new("installed-filter", Page::Updates, false);
        let packages = [
            ("native-tool", PackageSource::System),
            ("community-tool", PackageSource::Aur),
            ("sandboxed-player", PackageSource::Flatpak),
        ];
        app.hardware.updates = Some(Updates::with_test_snapshot(UpdateSnapshot {
            installed: packages
                .iter()
                .map(|&(name, source)| InstalledPackage {
                    name: name.into(),
                    source,
                    id: String::new(),
                    version: "1.2".into(),
                })
                .collect(),
            total_installed: packages.len(),
            ..UpdateSnapshot::default()
        }));
        let mut cx = UpdateCx::detached(SurfaceId::PRIMARY);

        for filter in [
            Some(PackageSource::Aur),
            Some(PackageSource::Flatpak),
            Some(PackageSource::System),
            None,
        ] {
            app.update(Msg::InstalledPage(3), &mut cx);
            app.update(Msg::InstalledFilter(filter), &mut cx);
            assert_eq!(app.installed_page, 0);

            let page = app.updates_page(app.store.current());
            let mut text = Vec::new();
            collect_labels(&page, &mut text);
            for (name, source) in packages {
                assert_eq!(
                    text.contains(&name),
                    filter.is_none_or(|selected| selected == source),
                    "{name} with filter {filter:?}"
                );
            }
            assert_eq!(text.contains(&"1.2 · AUR"), filter.is_none());
        }
    }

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
        let store = ConfigStore::open(path.join("config.json")).unwrap();
        let watch = ConfigWatcher::new(store.path()).unwrap();
        let mut app = Refract::new(store, watch, Page::Appearance, false, None);
        assert_eq!(PAGES.iter().map(|group| group.len()).sum::<usize>(), 23);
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
        let store = ConfigStore::open(path.join("config.json")).unwrap();
        let watch = ConfigWatcher::new(store.path()).unwrap();
        let mut app = Refract::new(store, watch, Page::Appearance, false, None);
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
    fn wallpaper_page_renders_with_scheduled_rules() {
        let path = std::env::temp_dir().join(format!(
            "crystal-refract-wallpaper-schedule-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        let mut store = ConfigStore::open(path.join("config.json")).unwrap();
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
        let watch = ConfigWatcher::new(store.path()).unwrap();
        let mut app = Refract::new(store, watch, Page::Wallpaper, false, None);
        for (width, height) in [(880, 620), (390, 740)] {
            app.compact = width < 640;
            let Ok(font) = crystal_renderer::SoftwareFont::open_default() else {
                break;
            };
            let mut surface =
                crystal_ui::HeadlessSurface::new(width, height, crystal_ui::geom::Scale::ONE, font);
            let frame = surface.render_app(&app);
            assert!(!frame.damage.is_empty());
            assert!(surface.render_app(&app).damage.is_empty());
        }
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn animations_advance_and_settle_to_zero_idle_wakeups() {
        let path =
            std::env::temp_dir().join(format!("crystal-refract-anim-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        let store = ConfigStore::open(path.join("config.json")).unwrap();
        let watch = ConfigWatcher::new(store.path()).unwrap();
        let mut app = Refract::new(store, watch, Page::Appearance, false, None);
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
}
