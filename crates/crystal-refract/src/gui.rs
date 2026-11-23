use crystal_config::{Config, ConfigStore, ConfigWatcher, config_path};
use crystal_sys::fd::AsFd;
use crystal_ui::anim::MotionPolicy;
use crystal_ui::client::{SurfaceId, SurfaceSpec};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::Insets;
use crystal_ui::geom::Point;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Row, Scroll};
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::*;
use crystal_ui::widgets::{
    Avatar, EditorPointer, FileChooser, FileChooserEvent, FileChooserMsg, FileFilter, IconButton,
    Label, Prompt, SearchField, TextField, Thumbnail,
};
use crystal_ui::{App, Redraw, Source, SourceSet, UpdateCx, ViewCx};
use std::sync::Arc;

type Category = (
    &'static str,
    &'static str,
    IconName,
    ColorToken,
    &'static str,
);

pub const PAGES: &[&[Category]] = {
    use ColorToken::{IconData, Text, Text2};
    use IconName::*;
    &[
        &[
            (
                "wifi",
                "Wi-Fi",
                Wifi,
                IconData(0x2f8ae6),
                "wireless internet network wlan",
            ),
            (
                "bluetooth",
                "Bluetooth",
                Bluetooth,
                IconData(0x2f7cf0),
                "devices headphones keyboard pair",
            ),
            (
                "network",
                "Network",
                Globe,
                IconData(0x16a072),
                "internet ethernet vpn airplane metered ip",
            ),
        ],
        &[
            (
                "notifications",
                "Notifications",
                Bell,
                IconData(0xe5483e),
                "banner do not disturb history apps",
            ),
            (
                "sound",
                "Sound",
                VolumeHigh,
                IconData(0xd9407a),
                "audio volume speakers microphone mute alert",
            ),
        ],
        &[
            (
                "appearance",
                "Appearance",
                CircleHalfStroke,
                Text,
                "adaptive theme dark light accent glass blur motion",
            ),
            (
                "windows",
                "Desktop & Windows",
                TableColumns,
                Text,
                "tiling floating layout workspaces gaps snap",
            ),
            (
                "wallpaper",
                "Wallpaper",
                Image,
                IconData(0x17a2e6),
                "dark background aurora midnight dusk ember snow nebula",
            ),
            (
                "display",
                "Displays",
                Display,
                IconData(0x2f7cf0),
                "resolution scale brightness night light refresh",
            ),
            (
                "accessibility",
                "Accessibility",
                UniversalAccess,
                IconData(0x2f7cf0),
                "text size bold contrast transparency motion sticky",
            ),
        ],
        &[
            (
                "battery",
                "Battery",
                BatteryThreeQuarters,
                IconData(0x22a85a),
                "power saver energy health charging",
            ),
            (
                "storage",
                "Storage",
                HardDrive,
                Text2,
                "disk space trash temporary files",
            ),
        ],
        &[
            (
                "keyboard",
                "Keyboard",
                Keyboard,
                Text2,
                "layout repeat caps lock super shortcuts",
            ),
            (
                "mouse",
                "Mouse & Touchpad",
                ComputerMouse,
                Text2,
                "pointer speed scrolling tap click gestures",
            ),
        ],
        &[
            (
                "users",
                "Users & Accounts",
                UserGroup,
                IconData(0x7b5cff),
                "account password login guest",
            ),
            (
                "privacy",
                "Privacy & Security",
                ShieldHalved,
                IconData(0x2f7cf0),
                "lock screen firewall encryption camera microphone",
            ),
        ],
        &[
            (
                "datetime",
                "Date & Time",
                Clock,
                Text2,
                "clock time zone 24-hour week",
            ),
            (
                "language",
                "Language & Region",
                Language,
                IconData(0x2f8ae6),
                "formats spelling",
            ),
            (
                "defaults",
                "Default Apps",
                TableCellsLarge,
                Text2,
                "terminal files editor browser",
            ),
            (
                "updates",
                "Software Update",
                ArrowsRotate,
                Text2,
                "upgrade version restart",
            ),
            (
                "about",
                "About",
                CircleInfo,
                Text2,
                "version memory budget license",
            ),
        ],
    ]
};

#[derive(Clone)]
pub enum Msg {
    Go(&'static str),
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
    FieldFocus,
    Noop,
    TestNotification,
    EmptyTrash,
    CleanTemp,
    RefreshStorage,
    CheckUpdates,
    RunUpdates,
    RunUpdatesTerminal,
    UninstallPackage {
        name: String,
        id: String,
        source: &'static str,
    },
    UpdatesPage(usize),
    InstalledPage(usize),
    InstalledFilter(&'static str),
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
    /// The password for `ssid`; `hidden` networks are joined by name.
    WifiPassword {
        ssid: String,
        hidden: bool,
        error: Option<String>,
    },
    /// The name of a network that does not broadcast it.
    HiddenNetwork,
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
        source: &'static str,
    },
}

pub struct Refract {
    pub store: ConfigStore,
    watch: ConfigWatcher,
    history: Vec<&'static str>,
    index: usize,
    phone_stack: PushStack<&'static str>,
    compact: bool,
    next_minute: Option<std::time::Instant>,
    query: String,
    searching: bool,
    pub app_page: usize,
    pub updates_page: usize,
    pub installed_page: usize,
    pub installed_filter: &'static str,
    pub slider: Option<(&'static str, u8)>,
    pub selected: Option<&'static str>,
    /// The wallpaper file chooser, while it is open.
    chooser: Option<FileChooser>,
    /// The custom wallpaper's thumbnail, held only on the Wallpaper page.
    pub custom_preview: Option<(String, Arc<Thumbnail>)>,
    dialog: Option<Dialog>,
    /// The dialog's text field (a password field for Wi-Fi).
    field: Option<TextField>,
    window_focused: bool,
    status: Option<String>,
    offset: f32,
    pub name: String,
    pub hardware: crate::hardware::Hardware,
}

pub fn run(page: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let (store, status) = ConfigStore::open_resilient(config_path()?)?;
    let watch = ConfigWatcher::new(store.path())?;
    let requested = match page {
        Some("desktop") | None => "appearance",
        Some("power") => "battery",
        Some("network_") => "network",
        Some(page) => page,
    };
    let page_id = PAGES
        .iter()
        .flat_map(|group| group.iter())
        .find(|p| p.0 == requested)
        .ok_or_else(|| format!("unknown Refract page: {requested}"))?
        .0;
    let app = Refract::new(store, watch, page_id, page.is_none(), status);
    crystal_ui::run_with_options(
        SurfaceSpec::toplevel("Refract — Settings", "crystal.refract", (880, 620)),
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
        page: &'static str,
        phone_list: bool,
        status: Option<String>,
    ) -> Self {
        let name = std::env::var("USER")
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Crystal user".into());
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
            slider: None,
            app_page: 0,
            updates_page: 0,
            installed_page: 0,
            installed_filter: "All",
            chooser: None,
            custom_preview: None,
            dialog: None,
            field: None,
            window_focused: true,
            status,
            offset: 0.0,
            name,
            hardware: Default::default(),
        }
    }

    pub fn page(&self) -> &'static str {
        if self.compact {
            self.phone_stack
                .detail()
                .copied()
                .unwrap_or(self.history[self.index])
        } else {
            self.history[self.index]
        }
    }

    fn go(&mut self, page: &'static str) {
        if self.compact {
            self.phone_stack.push(page);
        } else if self.page() != page {
            self.history.truncate(self.index + 1);
            if self.history.len() == 64 {
                self.history.remove(0);
            }
            self.history.push(page);
            self.index = self.history.len() - 1;
        }
        self.reset_page();
    }

    fn reset_page(&mut self) {
        self.offset = 0.0;
        self.slider = None;
        self.app_page = 0;
        self.updates_page = 0;
        self.installed_page = 0;
        self.installed_filter = "All";
        self.selected = None;
        self.searching = false;
        self.chooser = None;
        self.close_dialog();
        self.status = None;
    }

    fn open_dialog(&mut self, dialog: Dialog, field: Option<TextField>) {
        if let Some(field) = &field {
            field.set_focus(self.window_focused);
        }
        self.dialog = Some(dialog);
        self.field = field;
    }

    fn close_dialog(&mut self) {
        if matches!(self.dialog, Some(Dialog::Pairing)) {
            let _ = self.hardware.answer_agent(false, None);
        }
        self.dialog = None;
        self.field = None;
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
            if needs_password && self.dialog.is_none() {
                self.open_dialog(
                    Dialog::WifiPassword {
                        ssid,
                        hidden: false,
                        error: Some(message),
                    },
                    Some(TextField::password()),
                );
            } else {
                self.status = Some(format!("{ssid}: {message}"));
            }
        }
    }

    fn join(&mut self, ssid: String, password: Option<String>, hidden: bool) {
        self.status = None;
        match self.hardware.join(&ssid, password.as_deref(), hidden) {
            Ok(crystal_ui::dbus::nm::Join::Started) => {}
            Ok(crystal_ui::dbus::nm::Join::NeedsPassword) => self.open_dialog(
                Dialog::WifiPassword {
                    ssid,
                    hidden,
                    error: None,
                },
                Some(TextField::password()),
            ),
            Err(error) if password.is_some() => self.open_dialog(
                Dialog::WifiPassword {
                    ssid,
                    hidden,
                    error: Some(error.to_string()),
                },
                Some(TextField::password()),
            ),
            Err(error) => self.status = Some(error.to_string()),
        }
    }

    fn confirm_dialog(&mut self, cx: &mut UpdateCx) {
        let text = self.field.as_ref().map(|field| field.take_text());
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        self.field = None;
        match dialog {
            Dialog::WifiPassword { ssid, hidden, .. } => {
                let password = text.filter(|text| !text.is_empty());
                if password.is_none() && !hidden {
                    self.open_dialog(
                        Dialog::WifiPassword {
                            ssid,
                            hidden,
                            error: Some("Enter the network's password".into()),
                        },
                        Some(TextField::password()),
                    );
                    return;
                }
                self.join(ssid, password, hidden);
            }
            Dialog::HiddenNetwork => {
                let ssid = text.unwrap_or_default().trim().to_owned();
                if ssid.is_empty() || ssid.len() > 32 {
                    self.open_dialog(Dialog::HiddenNetwork, Some(TextField::new(ssid)));
                    return;
                }
                self.open_dialog(
                    Dialog::WifiPassword {
                        ssid,
                        hidden: true,
                        error: None,
                    },
                    Some(TextField::password()),
                );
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
        }
        let _ = cx;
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
                Dialog::WifiPassword { ssid, hidden, error } => (
                    format!("Join “{ssid}”"),
                    Some(error.clone().unwrap_or_else(|| {
                        if *hidden {
                            "Enter the password, or leave it empty for an open network.".into()
                        } else {
                            "Enter the network's password.".into()
                        }
                    })),
                    IconName::Lock,
                    Some("Join"),
                ),
                Dialog::HiddenNetwork => (
                    "Other network".into(),
                    Some("Enter the name of a network that does not broadcast it.".into()),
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
                    Some(
                        "Run system updates now? If no graphical authentication agent answers, Onyx terminal will open so you can authorize interactively."
                            .into(),
                    ),
                    IconName::ArrowsRotate,
                    Some("Update"),
                ),
                Dialog::UninstallPackage { name, source, .. } => (
                    format!("Uninstall “{name}”?"),
                    Some(if *source == "Flatpak" {
                        "Remove this Flatpak app from your system?".into()
                    } else {
                        "Remove this package and its unused dependencies? If no graphical authentication agent answers, Onyx terminal will open so you can authorize interactively."
                            .into()
                    }),
                    IconName::TrashCan,
                    Some("Uninstall"),
                ),
            };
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
            .view(cx.viewport(), cx.breakpoint()),
        )
    }

    fn matches(&self, title: &str, keywords: &str) -> bool {
        let q = self.query.trim().to_lowercase();
        title.to_lowercase().contains(&q) || keywords.contains(&q)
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
        let account = Node::row(
            Row::new(vec![
                Node::avatar(Avatar::new(&self.name, if phone { 48.0 } else { 34.0 })),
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
                .filter(|p| self.matches(p.1, p.4))
                .map(|&(id, title, icon, color, _)| {
                    category(
                        title,
                        icon,
                        color,
                        !phone && id == self.page(),
                        phone,
                        Msg::Go(id),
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
        let page = if compact && self.phone_stack.detail().is_none() {
            ""
        } else {
            self.page()
        };
        self.hardware.show(page);
        self.sync_custom_preview(page == "wallpaper");
        if page == "datetime" {
            if self.next_minute.is_none() {
                self.arm_clock();
            }
        } else {
            self.next_minute = None;
        }
    }

    /// Loads the custom wallpaper's thumbnail on the Wallpaper page and drops
    /// it elsewhere. A wallpaper that does not decode shows the image glyph.
    fn sync_custom_preview(&mut self, shown: bool) {
        let wallpaper = &self.store.current().wallpaper;
        if !shown || crystal_config::WallpaperPreset::parse(wallpaper).is_some() {
            self.custom_preview = None;
            return;
        }
        if self
            .custom_preview
            .as_ref()
            .is_some_and(|(path, _)| path == wallpaper)
        {
            return;
        }
        let path = crystal_ui::wallpaper::expand_home(wallpaper);
        let (width, height) = WALLPAPER_PREVIEW;
        self.custom_preview =
            Thumbnail::load_png(&path, (width * 2.0) as u32, (height * 2.0) as u32)
                .ok()
                .map(|thumbnail| (wallpaper.clone(), thumbnail));
    }

    fn open_chooser(&mut self) {
        let configured = &self.store.current().wallpaper;
        let current = (crystal_config::WallpaperPreset::parse(configured).is_none())
            .then(|| crystal_ui::wallpaper::expand_home(configured))
            .filter(|path| path.exists());
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let pictures = home.as_deref().and_then(|home| {
            crystal_ui::userdirs::load(home)
                .into_iter()
                .find(|(dir, _)| *dir == crystal_ui::userdirs::UserDir::Pictures)
                .map(|(_, path)| path)
        });
        let start = current.or(pictures);
        self.chooser = Some(FileChooser::new(
            "Choose a wallpaper",
            "Set Wallpaper",
            FileFilter::PNG,
            start.as_deref(),
        ));
    }

    fn chooser_event(&mut self, event: FileChooserEvent, cx: &mut UpdateCx) -> Redraw {
        match event {
            FileChooserEvent::Unchanged => return Redraw::None,
            FileChooserEvent::Changed => {}
            FileChooserEvent::Cancelled => self.chooser = None,
            FileChooserEvent::Picked(path) => {
                let preview = self.chooser.take().and_then(|c| c.preview().cloned());
                let value = path.to_string_lossy().into_owned();
                self.save("wallpaper", value.clone(), cx);
                // The chooser already decoded it; reuse that for the hero.
                if self.store.current().wallpaper == value {
                    self.custom_preview = preview.map(|thumbnail| (value, thumbnail));
                }
            }
        }
        Redraw::View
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
        cx.set_motion_policy(MotionPolicy {
            animations: config.animations
                && std::env::var_os("CRYSTAL_DISABLE_ANIMATIONS").is_none(),
            power_saver: config.quick.power_saver,
            ..MotionPolicy::default()
        });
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
        let config = self.store.current().clone();
        self.status = match result {
            Ok(()) => match key {
                "wifi" => self.hardware.set_wifi(config.quick.wifi),
                "bluetooth" => self.hardware.set_bluetooth(config.quick.bluetooth),
                "airplane" => self
                    .hardware
                    .set_airplane(config.preference("airplane", "off") == "on"),
                _ => self.hardware.set_output(key, &config),
            }
            .err()
            .map(|e| e.to_string()),
            Err(e) => Some(e.to_string()),
        };
        self.apply_theme(cx);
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
        "accent" => c.accent = value,
        "glass" => {
            c.blur = if on {
                c.blur.max(crystal_config::DEFAULT_BLUR)
            } else {
                0
            }
        }
        "motion" => c.animations = on,
        "desktop_snap" => c.desktop_snap_to_grid = on,
        "keyboard" => c.keyboard_layout = if value == "English (US)" { "us" } else { "gb" }.into(),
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
        if compact && self.phone_stack.detail().is_none() {
            return Node::scroll(Scroll::vertical(self.navigation(true)))
                .fill_width()
                .fill_height()
                .glass(WidgetGlass::Page);
        }
        let title = PAGES
            .iter()
            .flat_map(|g| g.iter())
            .find(|p| p.0 == self.page())
            .unwrap()
            .1;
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
        let mut content = self.content(cx);
        if let Some(status) = &self.status {
            content.insert(0, footnote(status));
        }
        let mut column = Node::column(Column::new(content).with_gap(18.0)).fill_width();
        column.layout.max_width = Some(640.0);
        let body = Node::scroll(
            Scroll::vertical(
                Node::column(Column::new(vec![column]).with_align(Align::Center)).fill_width(),
            )
            .with_offset(self.offset)
            .with_padding(Insets::xy(if compact { 16.0 } else { 24.0 }, 12.0)),
        )
        .on_scroll_position(Msg::Scroll)
        .grow(1.0)
        .fill_width();
        let detail = Node::column(Column::new(vec![toolbar(leading, title, compact), body]))
            .glass(WidgetGlass::Page)
            .grow(1.0)
            .fill_height();
        let window = if compact {
            detail
        } else {
            Node::row(Row::new(vec![sidebar(self.navigation(false)), detail]))
                .fill_width()
                .fill_height()
        };
        let overlay = match &self.chooser {
            Some(chooser) => Some(chooser.view(cx.viewport(), cx.breakpoint())),
            None => self.dialog_view(cx),
        };
        match overlay {
            Some(dialog) => Node::stack(
                crystal_ui::layout::Stack::new(vec![window, dialog])
                    .with_align(Align::Stretch, Align::Stretch),
            )
            .fill_width()
            .fill_height(),
            None => window,
        }
    }

    fn update(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        match msg {
            Msg::Go(page) => self.go(page),
            Msg::History(step) => {
                self.index = self
                    .index
                    .saturating_add_signed(step)
                    .min(self.history.len() - 1);
                self.reset_page();
            }
            Msg::PhoneBack => {
                self.phone_stack.pop();
                self.reset_page();
            }
            Msg::Search => self.searching = true,
            Msg::Select(key) => self.selected = (self.selected != Some(key)).then_some(key),
            Msg::WallpaperFile => self.open_chooser(),
            Msg::Chooser(msg) => {
                let Some(chooser) = &mut self.chooser else {
                    return Redraw::None;
                };
                let event = chooser.update(msg);
                return self.chooser_event(event, cx);
            }
            Msg::OtherNetwork => {
                self.open_dialog(Dialog::HiddenNetwork, Some(TextField::new(String::new())));
            }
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
                    self.save(key, value.to_string(), cx);
                }
            }
            Msg::AppPage(page) => self.app_page = page,
            Msg::Allow(id, on) => {
                self.save(
                    &format!("allow:{id}"),
                    if on { "on" } else { "off" }.into(),
                    cx,
                );
            }
            Msg::Set(key, value) => {
                self.selected = None;
                // Settings the system keeps itself are not written to config.
                let result = match key {
                    "output_device" => Some(self.hardware.set_output_device(&value)),
                    "input_device" => Some(self.hardware.set_input_device(&value)),
                    "timezone" => Some(self.hardware.set_timezone(&value)),
                    "auto_time" => Some(self.hardware.set_ntp(value == "on")),
                    _ => None,
                };
                match result {
                    Some(result) => self.status = result.err().map(|e| e.to_string()),
                    None => self.save(key, value, cx),
                }
            }
            Msg::Scroll(offset) => {
                self.offset = offset;
                return Redraw::None;
            }
            Msg::Info(info) => self.status = Some(info.into()),
            Msg::Join(ssid) => self.join(ssid, None, false),
            Msg::Disconnect => {
                self.status = self.hardware.disconnect_wifi().err().map(|e| e.to_string())
            }
            Msg::Forget(ssid) => self.open_dialog(Dialog::Forget(ssid), None),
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
            }
            Msg::RunUpdates => {
                if let Some(count) = self
                    .hardware
                    .updates
                    .as_ref()
                    .filter(|u| !u.busy())
                    .map(|u| u.snapshot.pending.len())
                    .filter(|&c| c > 0)
                {
                    self.open_dialog(Dialog::RunUpdates { count }, None);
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
            Msg::UpdatesPage(page) => self.updates_page = page,
            Msg::InstalledPage(page) => self.installed_page = page,
            Msg::InstalledFilter(filter) => {
                self.installed_filter = filter;
                self.installed_page = 0;
            }
        }
        self.sync_page(self.compact);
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
        self.hardware.viewport = (
            scale.to_physical_u32(size.width),
            scale.to_physical_u32(size.height),
        );
        Redraw::View
    }

    fn next_deadline(&self) -> Option<std::time::Instant> {
        self.next_minute
            .into_iter()
            .chain(self.field.as_ref().and_then(|field| field.deadline()))
            .chain(
                self.hardware
                    .storage
                    .as_ref()
                    .and_then(crate::storage::Storage::next_deadline),
            )
            .min()
    }

    fn on_deadline(&mut self, now: std::time::Instant, _: &mut UpdateCx) -> Redraw {
        let mut redraw = self
            .field
            .as_ref()
            .map_or(Redraw::None, |field| field.tick(now));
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
        redraw
    }

    fn on_keyboard_focus(&mut self, focused: bool, _: &mut UpdateCx) -> Redraw {
        self.window_focused = focused;
        if let Some(field) = &self.field {
            field.set_focus(focused);
            return Redraw::View;
        }
        Redraw::None
    }

    fn on_clipboard(&mut self, text: String, _: &mut UpdateCx) -> Redraw {
        self.field
            .as_ref()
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
                _ => {
                    let field = self.field.as_ref()?;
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
                    if let Some(page) = PAGES
                        .iter()
                        .flat_map(|g| g.iter())
                        .find(|p| self.matches(p.1, p.4))
                    {
                        return Some(self.update(Msg::Go(page.0), cx));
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
        sources
    }

    fn on_source(&mut self, id: u32, cx: &mut UpdateCx) -> Redraw {
        if id != 0 {
            let redraw = self.hardware.ready(id);
            if redraw != Redraw::None {
                self.sync_pairing();
                self.sync_wifi_failure();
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
                self.sync_custom_preview(self.page() == "wallpaper");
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

    #[test]
    fn settings_pages_reconcile_at_both_breakpoints() {
        let path =
            std::env::temp_dir().join(format!("crystal-refract-test-{}", std::process::id()));
        let store = ConfigStore::open(path.join("config.json")).unwrap();
        let watch = ConfigWatcher::new(store.path()).unwrap();
        let mut app = Refract::new(store, watch, "appearance", false, None);
        assert_eq!(PAGES.iter().map(|group| group.len()).sum::<usize>(), 21);
        for (width, height) in [(880, 620), (390, 740)] {
            app.compact = width < 640;
            let Ok(font) = crystal_renderer::SoftwareFont::open_default() else {
                return;
            };
            let mut surface =
                crystal_ui::HeadlessSurface::new(width, height, crystal_ui::geom::Scale::ONE, font);
            for &(page, ..) in PAGES.iter().flat_map(|p| p.iter()) {
                app.go(page);
                let frame = surface.render_app(&app);
                assert!(!frame.damage.is_empty(), "{page} at {width}px");
                assert!(
                    surface.render_app(&app).damage.is_empty(),
                    "{page} repainted without a change"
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
        let mut app = Refract::new(store, watch, "appearance", false, None);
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
        app.go("windows");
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
}
