use crystal_config::{Config, ConfigStore, ConfigWatcher, config_path};
use crystal_sys::fd::AsFd;
use crystal_ui::anim::MotionPolicy;
use crystal_ui::client::{SurfaceId, SurfaceSpec};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::Insets;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Row, Scroll};
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::*;
use crystal_ui::widgets::{Avatar, IconButton, Label, SearchField};
use crystal_ui::{App, Redraw, Source, SourceSet, UpdateCx, ViewCx};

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
    OtherNetwork,
    Scroll(f32),
    Info(&'static str),
    Join(String),
    BluetoothDevice(String),
    TestNotification,
}

#[derive(Clone, Copy)]
enum Input {
    Wallpaper,
    Network,
}

impl Input {
    fn field(self) -> (&'static str, &'static str) {
        match self {
            Self::Wallpaper => ("PNG path · Enter to open", "Path to wallpaper"),
            Self::Network => (
                "Saved network · Enter to join",
                "Name of a saved Wi-Fi network",
            ),
        }
    }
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
    pub slider: Option<(&'static str, u8)>,
    pub selected: Option<&'static str>,
    input: Option<(Input, String)>,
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
            input: None,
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
        self.selected = None;
        self.searching = false;
        self.input = None;
        self.status = None;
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
        self.hardware.show(page, self.store.current());
        if page == "datetime" {
            if self.next_minute.is_none() {
                self.arm_clock();
            }
        } else {
            self.next_minute = None;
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
        self.status = match result {
            Ok(()) => self
                .hardware
                .set_output(key, self.store.current())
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
        if let Some((kind, input)) = &self.input {
            let (label, placeholder) = kind.field();
            content.insert(
                0,
                group(vec![stacked_row(
                    label,
                    Node::search_field(SearchField::new(input, placeholder).focused(true))
                        .fill_width(),
                )]),
            );
        }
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
        if compact {
            detail
        } else {
            Node::row(Row::new(vec![sidebar(self.navigation(false)), detail]))
                .fill_width()
                .fill_height()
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
            Msg::WallpaperFile => {
                self.offset = 0.0;
                self.input = Some((Input::Wallpaper, String::new()));
            }
            Msg::OtherNetwork => {
                self.offset = 0.0;
                self.input = Some((Input::Network, String::new()));
            }
            Msg::Slide(key, value) => {
                self.slider = Some((key, value));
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
                self.save(key, value, cx);
            }
            Msg::Scroll(offset) => {
                self.offset = offset;
                return Redraw::None;
            }
            Msg::Info(info) => self.status = Some(info.into()),
            Msg::Join(bssid) => {
                self.status = self.hardware.join(&bssid).err().map(|e| e.to_string())
            }
            Msg::BluetoothDevice(path) => {
                self.status = self
                    .hardware
                    .toggle_bluetooth_device(&path)
                    .err()
                    .map(|e| e.to_string());
            }
            Msg::TestNotification => {
                self.status = crystal_ui::dbus::send_test_notification()
                    .err()
                    .map(|e| e.to_string());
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
    }

    fn on_deadline(&mut self, _: std::time::Instant, _: &mut UpdateCx) -> Redraw {
        self.hardware.read_clock();
        self.arm_clock();
        Redraw::View
    }

    fn on_breakpoint(&mut self, breakpoint: crystal_ui::event::Breakpoint, _: &mut UpdateCx) {
        self.compact = breakpoint.is_compact();
        self.sync_page(self.compact);
    }

    fn on_key(&mut self, _: SurfaceId, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        if !key.pressed {
            return None;
        }
        if let Some((_, input)) = &mut self.input {
            match key.key {
                Key::Escape => self.input = None,
                Key::Enter => {
                    let (kind, input) = self.input.take().unwrap();
                    match kind {
                        Input::Wallpaper => self.save("wallpaper", input, cx),
                        Input::Network => {
                            self.status = self
                                .hardware
                                .join_named(&input)
                                .err()
                                .map(|e| e.to_string());
                        }
                    }
                }
                Key::Backspace => {
                    input.pop();
                }
                _ => {
                    if let Some(c) = key.text.filter(|_| input.len() < 4096) {
                        input.push(c);
                    }
                }
            }
        } else if self.searching {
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
            return self.hardware.ready(id);
        }
        if !self.watch.changed().unwrap_or(false) {
            return Redraw::None;
        }
        match self.store.reload() {
            Ok(false) => Redraw::None,
            Ok(true) => {
                self.apply_theme(cx);
                self.hardware.refresh_config(self.store.current());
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
