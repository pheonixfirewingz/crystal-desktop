//! The login screen: the people who can log in, a password field, the
//! session to start, the clock, and power buttons, over the default
//! wallpaper. It runs as the greeter user inside `crystal-comp --kiosk` and
//! asks the daemon to check passwords; it never sees anyone's session.

use crate::config::{self, Person, Session};
use crate::wire;
use crystal_sys::fd::AsFd;
use crystal_sys::net::UnixStream;
use crystal_ui::client::{SurfaceId, SurfaceSpec};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Insets, Point, Radii, Scale, Size};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Justify, PanelBox, Row, Stack};
use crystal_ui::text::{FontWeight, TextAlign, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Avatar, Button, Divider, EditorPointer, Icon, IconButton, Label, TextField, Thumbnail,
    prompt_field,
};
use crystal_ui::{App, Redraw, Source, SourceSet, UpdateCx, ViewCx};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const DAEMON: u32 = 1;
const SETUP: u32 = 2;
const CARD_WIDTH: f32 = 400.0;
const AVATAR: f32 = 72.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Person(usize),
    Session(usize),
    Submit,
    Back,
    Power(&'static str),
    ToggleReveal,
    CycleLayout,
    ToggleA11yMenu,
    ToggleA11y(&'static str),
    ToggleWifi,
    FieldPress(Point),
    FieldDrag(Point),
    Noop,
    /// First-run setup: a row of the current step's list, Next, Back,
    /// a privacy switch, a press in field `n`, Wi-Fi.
    SetupPick(usize),
    SetupNext,
    SetupBack,
    SetupPrivacy(&'static str),
    SetupPress(usize, Point),
    SetupJoin,
    SetupScan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NetState {
    Wifi,
    Wired,
    Offline,
}

fn read_network() -> NetState {
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return NetState::Offline;
    };
    let mut wired = false;
    let mut wifi = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name == "lo" {
            continue;
        }
        let path = entry.path();
        let up = std::fs::read_to_string(path.join("operstate"))
            .map(|s| s.trim() == "up")
            .unwrap_or(false);
        if !up {
            continue;
        }
        if path.join("wireless").is_dir() {
            wifi = true;
        } else {
            wired = true;
        }
    }
    if wired {
        NetState::Wired
    } else if wifi {
        NetState::Wifi
    } else {
        NetState::Offline
    }
}

fn battery_icon(percent: u8, charging: bool) -> IconName {
    if charging {
        IconName::Bolt
    } else if percent >= 85 {
        IconName::BatteryFull
    } else if percent >= 60 {
        IconName::BatteryThreeQuarters
    } else if percent >= 35 {
        IconName::BatteryHalf
    } else if percent >= 15 {
        IconName::BatteryQuarter
    } else {
        IconName::BatteryEmpty
    }
}

fn next_layout(current: &str, configured: &[String]) -> String {
    if configured.len() > 1 {
        let idx = configured
            .iter()
            .position(|l| l.eq_ignore_ascii_case(current))
            .unwrap_or(0);
        return configured[(idx + 1) % configured.len()].clone();
    }
    let primary = configured
        .first()
        .map(String::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("us");
    let alt = if primary.eq_ignore_ascii_case("us") {
        "gb"
    } else {
        "us"
    };
    if current.eq_ignore_ascii_case(primary) {
        alt.to_owned()
    } else {
        primary.to_owned()
    }
}

/// Where the login stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    /// Typing the password for the selected person.
    Password,
    /// The daemon is checking.
    Checking,
    /// PAM asks something more (a code, a new password).
    Prompt { secret: bool, text: String },
    /// Logged in; the session is starting.
    Starting,
}

pub struct Greeter {
    daemon: Option<UnixStream>,
    reader: wire::Reader,
    people: Vec<Person>,
    avatars: Vec<Option<Arc<Thumbnail>>>,
    active: Vec<String>,
    selected: usize,
    sessions: Vec<Session>,
    session: usize,
    step: Step,
    field: TextField,
    /// The password typed before the daemon asked for it.
    pending: Option<String>,
    message: Option<(String, bool)>,
    switching: bool,
    wallpaper: String,
    clock_24h: bool,
    layout: String,
    layouts: Vec<String>,
    a11y_open: bool,
    high_contrast: bool,
    bold_text: bool,
    screen_reader: bool,
    caps_lock: bool,
    network: NetState,
    battery: Option<(u8, bool)>,
    viewport_size: Option<Size>,
    background: Option<(Size, Arc<Thumbnail>)>,
    clock: (String, String),
    next_minute: Option<Instant>,
    focused: bool,
    /// The first-run assistant, while the computer has no account yet.
    setup: Option<crate::setup::Setup>,
}

fn format_time(hour: u32, minute: u32, clock_24h: bool) -> String {
    if clock_24h {
        format!("{hour:02}:{minute:02}")
    } else {
        format!(
            "{}:{minute:02} {}",
            (hour + 11) % 12 + 1,
            if hour < 12 { "AM" } else { "PM" }
        )
    }
}

fn read_clock(clock_24h: bool) -> ((String, String), Option<Instant>) {
    let Some(time) = crystal_sys::time::local_time() else {
        return ((String::new(), String::new()), None);
    };
    const DAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let weekday = DAYS[weekday(time.year, time.month, time.day)];
    let month = MONTHS[(time.month.max(1) as usize - 1) % 12];
    let next = Instant::now() + Duration::from_secs(u64::from(60 - time.second.min(59)));
    (
        (
            format_time(time.hour, time.minute, clock_24h),
            format!("{weekday} {} {month}", time.day),
        ),
        Some(next),
    )
}

/// Day of the week, 0 for Sunday (Sakamoto's method).
pub fn weekday(year: i32, month: u32, day: u32) -> usize {
    const OFFSETS: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let month = month.clamp(1, 12);
    let year = if month < 3 { year - 1 } else { year };
    let value =
        year + year / 4 - year / 100 + year / 400 + OFFSETS[month as usize - 1] + day as i32;
    value.rem_euclid(7) as usize
}

/// Friendlier words for PAM's failures.
pub fn explain(reason: &str) -> String {
    let lower = reason.to_lowercase();
    if lower.contains("authentication failure") || lower.contains("auth") && lower.contains("fail")
    {
        "That password is not right. Try again.".into()
    } else if lower.contains("expired") {
        "Your account has expired. Ask an administrator.".into()
    } else if lower.contains("permission denied") || lower.contains("not permitted") {
        "This account may not log in here.".into()
    } else if lower.contains("maximum number of tries") || lower.contains("locked") {
        "Too many tries. Wait a moment, then try again.".into()
    } else {
        reason.to_owned()
    }
}

impl Greeter {
    pub fn new() -> Self {
        let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
        let people = config::people(&read("/etc/passwd"), &read("/etc/login.defs"));
        let avatars = people
            .iter()
            .map(|person| {
                person
                    .avatar
                    .as_deref()
                    .and_then(|path| Thumbnail::load_square_png(path, 2 * AVATAR as u32).ok())
            })
            .collect();
        let socket =
            std::env::var("CRYSTAL_GREETER_SOCKET").unwrap_or_else(|_| config::SOCKET.into());
        let mut daemon = UnixStream::connect(socket).ok();
        if let Some(stream) = &mut daemon {
            let _ = wire::send(stream, &["hello"]);
            let _ = stream.set_nonblocking(true);
        }
        let initial_cfg = crystal_config::config_path()
            .ok()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| crystal_config::Config::parse(&bytes).ok())
            .unwrap_or_default();
        let wallpaper = initial_cfg
            .effective_wallpaper(crystal_sys::time::local_time())
            .to_owned();
        let clock_24h = initial_cfg.preference("clock_24h", "on") == "on";
        let layouts: Vec<String> = initial_cfg
            .keyboard_layout
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let layout = layouts.first().cloned().unwrap_or_else(|| "us".into());
        let high_contrast = initial_cfg.preference("contrast", "off") == "on";
        let bold_text = initial_cfg.preference("bold_text", "off") == "on";
        let screen_reader = initial_cfg.accessibility.screen_reader;
        let battery = crystal_sys::power::battery().map(|b| (b.percent, b.charging));
        let (clock, next_minute) = read_clock(clock_24h);
        Self {
            daemon,
            reader: wire::Reader::default(),
            field: TextField::password(),
            people,
            avatars,
            active: Vec::new(),
            selected: 0,
            sessions: config::sessions(),
            session: 0,
            step: Step::Password,
            pending: None,
            message: None,
            switching: false,
            wallpaper,
            clock_24h,
            layout,
            layouts,
            a11y_open: false,
            high_contrast,
            bold_text,
            screen_reader,
            caps_lock: false,
            network: read_network(),
            battery,
            viewport_size: None,
            background: None,
            clock,
            next_minute,
            focused: true,
            setup: None,
        }
    }

    /// Re-reads the people who can log in (after setup made the first).
    fn reload_people(&mut self) {
        let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
        self.people = config::people(&read("/etc/passwd"), &read("/etc/login.defs"));
        self.avatars = self
            .people
            .iter()
            .map(|person| {
                person
                    .avatar
                    .as_deref()
                    .and_then(|path| Thumbnail::load_square_png(path, 2 * AVATAR as u32).ok())
            })
            .collect();
    }

    fn setup_send(daemon: &mut Option<UnixStream>, fields: &[&str]) {
        if let Some(stream) = daemon
            && wire::send(stream, fields).is_err()
        {
            *daemon = None;
        }
    }

    fn render_background(&mut self, size: Size) {
        let is_preset = crystal_config::WallpaperPreset::parse(&self.wallpaper).is_some();
        let divisor = if is_preset { 2.0 } else { 1.0 };
        let (width, height) = (
            ((size.width / divisor) as u32).max(1),
            ((size.height / divisor) as u32).max(1),
        );
        let pixels = crystal_ui::wallpaper::pixels(width, height, &self.wallpaper);
        let image = crystal_renderer::ArgbImage {
            width,
            height,
            pixels,
        };
        self.background = Some((size, Arc::new(Thumbnail::from_image(&image, width, height))));
    }

    fn send(&mut self, fields: &[&str]) {
        if let Some(stream) = &mut self.daemon
            && wire::send(stream, fields).is_err()
        {
            self.daemon = None;
            self.message = Some(("The login service stopped.".into(), true));
        }
    }

    fn reset_field(&mut self, secret: bool) {
        self.field = if secret {
            TextField::password()
        } else {
            TextField::new(String::new())
        };
        self.field.set_focus(self.focused);
    }

    fn select(&mut self, index: usize) {
        if index >= self.people.len() || matches!(self.step, Step::Starting) {
            return;
        }
        if self.selected != index {
            self.selected = index;
            if matches!(self.step, Step::Checking | Step::Prompt { .. }) {
                self.send(&["cancel"]);
            }
            self.step = Step::Password;
            self.message = None;
            self.pending = None;
            self.reset_field(true);
            if let Some(person) = self.people.get(index) {
                let user = person.user.clone();
                self.send(&["select", &user]);
                self.send_session();
            }
        }
    }

    /// Tells the daemon the chosen session, which a fingerprint login
    /// starts.
    fn send_session(&mut self) {
        if let Some(id) = self.sessions.get(self.session).map(|s| s.id.clone()) {
            self.send(&["session", &id]);
        }
    }

    fn submit(&mut self) {
        let text = self.field.take_text();
        match self.step.clone() {
            Step::Password => {
                let Some(person) = self.people.get(self.selected) else {
                    return;
                };
                let user = person.user.clone();
                let session = self
                    .sessions
                    .get(self.session)
                    .map(|s| s.id.clone())
                    .unwrap_or_default();
                self.pending = Some(text);
                self.message = None;
                self.step = Step::Checking;
                self.send(&["login", &user, &session]);
            }
            Step::Prompt { .. } => {
                self.step = Step::Checking;
                self.send(&["answer", &text]);
            }
            Step::Checking | Step::Starting => {}
        }
        self.reset_field(true);
    }

    fn daemon_message(&mut self, message: &[String]) {
        let fields: Vec<&str> = message.iter().map(String::as_str).collect();
        match fields.as_slice() {
            ["mode", mode] => {
                self.switching = *mode == "switch";
                if *mode == "setup" && self.setup.is_none() {
                    self.setup = crate::setup::Setup::new().ok();
                }
            }
            ["setup-done", user] => {
                self.setup = None;
                self.reload_people();
                if let Some(index) = self.people.iter().position(|p| p.user == *user) {
                    self.selected = index;
                }
                self.message = Some(("Welcome! Log in with your new password.".into(), false));
                self.reset_field(true);
            }
            ["setup-failed", reason] => {
                if let Some(setup) = &mut self.setup {
                    setup.failed(reason);
                }
            }
            ["last", user, session] => {
                if let Some(index) = self.people.iter().position(|p| p.user == *user) {
                    self.selected = index;
                }
                if let Some(index) = self.sessions.iter().position(|s| s.id == *session) {
                    self.session = index;
                }
            }
            ["active", user] => {
                if !self.active.iter().any(|u| u == user) {
                    self.active.push((*user).to_owned());
                }
            }
            ["avatar", user, path] => {
                if let Some(index) = self.people.iter().position(|p| p.user == *user)
                    && let Some(slot) = self.avatars.get_mut(index)
                {
                    *slot = (!path.is_empty())
                        .then(|| {
                            Thumbnail::load_square_png(Path::new(path), 2 * AVATAR as u32).ok()
                        })
                        .flatten();
                }
            }
            ["theme", wallpaper, clock_24h] => {
                let h24 = *clock_24h == "1";
                if self.clock_24h != h24 {
                    self.clock_24h = h24;
                    (self.clock, self.next_minute) = read_clock(self.clock_24h);
                }
                if self.wallpaper != *wallpaper {
                    self.wallpaper = (*wallpaper).to_owned();
                    if let Some(size) = self.viewport_size {
                        self.render_background(size);
                    }
                }
            }
            ["prefs", layout, contrast, bold, reader] => {
                let parsed: Vec<String> = layout
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                if parsed.len() > 1 || (self.layouts.is_empty() && !parsed.is_empty()) {
                    self.layouts = parsed.clone();
                }
                if let Some(first) = parsed.first() {
                    self.layout = first.clone();
                }
                self.high_contrast = *contrast == "1";
                self.bold_text = *bold == "1";
                self.screen_reader = *reader == "1";
            }
            ["prompt", kind, text] => {
                let secret = *kind == "secret";
                // The first password question gets what was typed already.
                if secret && let Some(password) = self.pending.take() {
                    self.send(&["answer", &password]);
                    return;
                }
                self.step = Step::Prompt {
                    secret,
                    text: (*text).to_owned(),
                };
                self.reset_field(secret);
            }
            ["info", text] => self.message = Some(((*text).to_owned(), false)),
            ["error", text] => self.message = Some(((*text).to_owned(), true)),
            ["failed", reason] => {
                self.pending = None;
                self.step = Step::Password;
                self.message = Some((explain(reason), true));
                self.reset_field(true);
            }
            ["success"] => {
                self.pending = None;
                self.step = Step::Starting;
                self.message = None;
            }
            _ => {}
        }
    }

    fn avatar(&self, index: usize, size: f32) -> Node<Msg> {
        let name = self.people.get(index).map_or("?", |p| p.name.as_str());
        let image = self.avatars.get(index).and_then(Option::as_ref).cloned();
        Node::avatar(Avatar::new(name, size).with_image(image))
    }

    fn card(&self) -> Node<Msg> {
        let mut rows = Vec::new();
        if self.people.len() > 1 {
            let chips = self
                .people
                .iter()
                .enumerate()
                .take(8)
                .map(|(index, person)| {
                    let selected = index == self.selected;
                    Node::panel_box(
                        PanelBox::new(Node::column(
                            Column::new(vec![
                                self.avatar(index, 36.0),
                                Node::label(
                                    Label::new(&person.name)
                                        .with_style(TextStyle::caption().with_ellipsis(true)),
                                ),
                            ])
                            .with_gap(4.0)
                            .with_align(Align::Center),
                        ))
                        .with_padding(Insets::all(6.0))
                        .with_radii(Radii::uniform(10.0))
                        .with_background(if selected {
                            ColorToken::Hover
                        } else {
                            ColorToken::Transparent
                        }),
                    )
                    .width_px(76.0)
                    .on_click(Msg::Person(index))
                })
                .collect();
            rows.push(
                Node::row(Row::new(chips).with_gap(6.0).with_justify(Justify::Center)).fill_width(),
            );
        }
        if let Some(person) = self.people.get(self.selected) {
            rows.push(
                Node::column(
                    Column::new(vec![
                        self.avatar(self.selected, AVATAR),
                        Node::label(
                            Label::new(&person.name).with_style(
                                TextStyle::title()
                                    .with_size(20.0)
                                    .with_weight(FontWeight::Semibold)
                                    .with_align(TextAlign::Center),
                            ),
                        ),
                    ])
                    .with_gap(8.0)
                    .with_align(Align::Center),
                )
                .fill_width(),
            );
            if self.active.contains(&person.user) {
                rows.push(Node::label(
                    Label::new("Logged in")
                        .secondary()
                        .with_style(TextStyle::caption().with_align(TextAlign::Center)),
                ));
            }
        } else {
            rows.push(Node::label(Label::new(
                "No accounts can log in here. Add one from a text console.",
            )));
        }
        let field_label = match &self.step {
            Step::Prompt { text, .. } => text.trim_end_matches(':').trim().to_owned(),
            _ => "Password".to_owned(),
        };
        let is_secret = matches!(
            self.step,
            Step::Password | Step::Prompt { secret: true, .. }
        );
        if !self.people.is_empty() && self.step != Step::Starting {
            let input_node = self
                .field
                .node(Msg::FieldPress, Msg::FieldDrag, Msg::Noop, Msg::Noop)
                .glass(WidgetGlass::None)
                .fill_height();
            let field_inner = if is_secret {
                let revealed = !self.field.is_masked();
                Node::row(
                    Row::new(vec![
                        input_node.grow(1.0),
                        Node::icon_button(
                            IconButton::new(
                                IconName::Eye,
                                if revealed {
                                    "Hide password"
                                } else {
                                    "Show password"
                                },
                            )
                            .active(revealed)
                            .with_size(28.0)
                            .with_icon_size(14.0)
                            .on_click(Msg::ToggleReveal),
                        ),
                    ])
                    .with_gap(4.0)
                    .with_align(Align::Center)
                    .with_padding(Insets::new(0.0, 4.0, 0.0, 0.0)),
                )
                .fill_width()
                .fill_height()
            } else {
                input_node
            };
            rows.push(
                Node::row(
                    Row::new(vec![
                        prompt_field(&field_label, field_inner, true).grow(1.0),
                        Node::icon_button(
                            IconButton::new(IconName::ChevronRight, "Log in")
                                .disabled(matches!(self.step, Step::Checking | Step::Starting))
                                .with_size(36.0)
                                .with_icon_size(16.0)
                                .on_click(Msg::Submit),
                        ),
                    ])
                    .with_gap(4.0)
                    .with_align(Align::End),
                )
                .fill_width(),
            );
        }
        if self.caps_lock && !self.people.is_empty() && self.step != Step::Starting {
            rows.push(Node::label(
                Label::new("Caps Lock is on")
                    .with_color(ColorToken::Warn)
                    .with_style(TextStyle::caption()),
            ));
        }
        if let Some((text, error)) = &self.message {
            let label = Label::new(text.as_str()).wrap(Some(3));
            rows.push(Node::label(if *error {
                label.with_color(ColorToken::Error)
            } else {
                label.secondary()
            }));
        } else if matches!(self.step, Step::Checking | Step::Starting) {
            let status = if self.step == Step::Checking {
                "Checking…"
            } else {
                "Starting…"
            };
            rows.push(
                Node::label(
                    Label::new(status)
                        .secondary()
                        .with_style(TextStyle::caption().with_align(TextAlign::Center)),
                )
                .fill_width(),
            );
        }
        rows.push(Node::divider(Divider::horizontal()));
        // Single sleek icon-first bar inside the panel below the password area:
        // utility/status on the left, power icons on the right.
        let layout_label = self.layout.to_ascii_uppercase();
        let (net_icon, net_label) = match self.network {
            NetState::Wifi => (IconName::Wifi, "Wi-Fi"),
            NetState::Wired => (IconName::Globe, "Wired"),
            NetState::Offline => (IconName::Wifi, "Offline"),
        };
        let mut left_controls = vec![
            Node::button(Button::new(layout_label).on_click(Msg::CycleLayout)),
            Node::icon_button(
                IconButton::new(IconName::UniversalAccess, "Accessibility")
                    .surface()
                    .active(self.a11y_open)
                    .with_size(36.0)
                    .on_click(Msg::ToggleA11yMenu),
            ),
            Node::icon_button(
                IconButton::new(net_icon, net_label)
                    .surface()
                    .active(self.network != NetState::Offline)
                    .with_size(36.0)
                    .on_click(Msg::ToggleWifi),
            ),
        ];
        if let Some((percent, charging)) = self.battery {
            left_controls.push(Node::row(
                Row::new(vec![
                    Node::icon(
                        Icon::new(battery_icon(percent, charging))
                            .with_size(14.0)
                            .with_color(ColorToken::Text2),
                    ),
                    Node::label(
                        Label::new(format!("{percent}%"))
                            .secondary()
                            .with_style(TextStyle::caption()),
                    ),
                ])
                .with_gap(3.0)
                .with_align(Align::Center),
            ));
        }
        let power = |icon: IconName, label: &'static str, action: &'static str| {
            Node::icon_button(
                IconButton::new(icon, label)
                    .surface()
                    .with_size(36.0)
                    .on_click(Msg::Power(action)),
            )
        };
        let mut right_controls = Vec::new();
        if self.switching {
            right_controls.push(Node::icon_button(
                IconButton::new(IconName::ChevronLeft, "Back")
                    .surface()
                    .with_size(36.0)
                    .on_click(Msg::Back),
            ));
        }
        right_controls.push(power(IconName::Moon, "Sleep", "suspend"));
        right_controls.push(power(IconName::ArrowsRotate, "Restart", "reboot"));
        right_controls.push(power(IconName::PowerOff, "Shut down", "poweroff"));
        rows.push(
            Node::row(
                Row::new(vec![
                    Node::row(
                        Row::new(left_controls)
                            .with_gap(6.0)
                            .with_align(Align::Center),
                    )
                    .grow(1.0),
                    Node::row(
                        Row::new(right_controls)
                            .with_gap(6.0)
                            .with_align(Align::Center),
                    ),
                ])
                .with_gap(8.0)
                .with_align(Align::Center),
            )
            .fill_width(),
        );
        if self.a11y_open {
            let toggle = |label: &'static str, active: bool, key: &'static str| {
                let button = Button::new(label).on_click(Msg::ToggleA11y(key));
                Node::button(if active { button.primary() } else { button })
            };
            rows.push(
                Node::row(
                    Row::new(vec![
                        toggle("Contrast", self.high_contrast, "contrast"),
                        toggle("Bold", self.bold_text, "bold"),
                        toggle("Reader", self.screen_reader, "screen_reader"),
                    ])
                    .with_gap(6.0)
                    .with_justify(Justify::Center),
                )
                .fill_width(),
            );
        }
        Node::panel_box(
            PanelBox::new(Node::column(Column::new(rows).with_gap(12.0)))
                .with_glass(WidgetGlass::Glass { floating: true })
                .with_radii(Radii::uniform(20.0))
                .with_padding(Insets::all(20.0)),
        )
        .width_px(CARD_WIDTH)
        .on_click(Msg::Noop)
    }
}

impl App for Greeter {
    type Msg = Msg;

    fn init(&mut self, _: &mut UpdateCx) -> Redraw {
        self.field.set_focus(true);
        Redraw::View
    }

    fn view(&self, cx: &mut ViewCx<'_, Msg>) -> Node<Msg> {
        let viewport = cx.viewport();
        let clock = Node::panel_box(
            PanelBox::new(Node::column(
                Column::new(vec![
                    Node::label(
                        Label::new(&self.clock.0).with_style(
                            TextStyle::clock()
                                .with_size(64.0)
                                .with_weight(FontWeight::Semibold)
                                .with_align(TextAlign::Center),
                        ),
                    ),
                    Node::label(
                        Label::new(&self.clock.1).with_style(
                            TextStyle::body()
                                .with_size(17.0)
                                .with_weight(FontWeight::Medium)
                                .with_align(TextAlign::Center),
                        ),
                    ),
                ])
                .with_gap(4.0)
                .with_align(Align::Center),
            ))
            .with_glass(WidgetGlass::Glass { floating: true })
            .with_radii(Radii::uniform(20.0))
            .with_padding(Insets::xy(28.0, 14.0)),
        );
        let card = match &self.setup {
            Some(setup) => setup.view(),
            None => self.card(),
        };
        let middle = Node::column(
            Column::new(vec![clock, card])
                .with_gap(24.0)
                .with_align(Align::Center)
                .with_justify(Justify::Center),
        )
        .fill_width()
        .fill_height();
        let mut layers = Vec::new();
        if let Some((_, background)) = &self.background {
            layers.push(
                background
                    .node(0.0)
                    .width_px(viewport.width)
                    .height_px(viewport.height),
            );
        }
        let mut body = vec![middle.grow(1.0)];
        // When multiple sessions are installed, show the session picker in the
        // bottom-right corner where the power bar used to sit.
        if self.sessions.len() > 1 && self.step == Step::Password {
            let chips = self
                .sessions
                .iter()
                .enumerate()
                .take(4)
                .map(|(index, session)| {
                    let button = Button::new(session.name.as_str()).on_click(Msg::Session(index));
                    Node::button(if index == self.session {
                        button.primary()
                    } else {
                        button
                    })
                })
                .collect();
            let session_pill = Node::panel_box(
                PanelBox::new(Node::row(
                    Row::new(chips).with_gap(6.0).with_align(Align::Center),
                ))
                .with_glass(WidgetGlass::Glass { floating: true })
                .with_radii(Radii::uniform(14.0))
                .with_padding(Insets::all(6.0)),
            );
            let bar = Node::row(
                Row::new(vec![Node::row(Row::new(vec![])).grow(1.0), session_pill])
                    .with_align(Align::Center)
                    .with_padding(Insets::all(16.0)),
            )
            .fill_width();
            body.push(bar);
        }
        layers.push(Node::column(Column::new(body)).fill_width().fill_height());
        Node::stack(Stack::new(layers).with_align(Align::Stretch, Align::Stretch))
            .fill_width()
            .fill_height()
    }

    fn update(&mut self, msg: Msg, cx: &mut UpdateCx) -> Redraw {
        self.caps_lock = cx.modifiers().caps_lock;
        if let Some(setup) = &mut self.setup
            && matches!(
                msg,
                Msg::SetupPick(_)
                    | Msg::SetupNext
                    | Msg::SetupBack
                    | Msg::SetupPrivacy(_)
                    | Msg::SetupPress(..)
                    | Msg::SetupJoin
                    | Msg::SetupScan
            )
        {
            let daemon = &mut self.daemon;
            return setup.update(&msg, &mut |fields| Self::setup_send(daemon, fields));
        }
        match msg {
            Msg::Person(index) => self.select(index),
            Msg::Session(index) => {
                if index < self.sessions.len() {
                    self.session = index;
                    self.send_session();
                }
            }
            Msg::Submit => self.submit(),
            Msg::Back => self.send(&["back"]),
            Msg::Power(action) => self.send(&["power", action]),
            Msg::ToggleReveal => {
                let masked = self.field.is_masked();
                self.field.set_masked(!masked);
            }
            Msg::CycleLayout => {
                let next = next_layout(&self.layout, &self.layouts);
                self.layout = next.clone();
                self.send(&["layout", &next]);
            }
            Msg::ToggleA11yMenu => {
                self.a11y_open = !self.a11y_open;
            }
            Msg::ToggleA11y(key) => {
                let next = match key {
                    "contrast" => {
                        self.high_contrast = !self.high_contrast;
                        self.high_contrast
                    }
                    "bold" => {
                        self.bold_text = !self.bold_text;
                        self.bold_text
                    }
                    "screen_reader" => {
                        self.screen_reader = !self.screen_reader;
                        self.screen_reader
                    }
                    _ => return Redraw::None,
                };
                self.send(&["a11y", key, if next { "on" } else { "off" }]);
            }
            Msg::ToggleWifi => {
                self.send(&["wifi", "toggle"]);
                self.network = read_network();
            }
            Msg::FieldPress(point) | Msg::FieldDrag(point) => {
                let event = if matches!(msg, Msg::FieldPress(_)) {
                    EditorPointer::Press(point)
                } else {
                    EditorPointer::Drag(point)
                };
                return self.field.pointer(event, cx.modifiers().shift);
            }
            Msg::Noop
            | Msg::SetupPick(_)
            | Msg::SetupNext
            | Msg::SetupBack
            | Msg::SetupPrivacy(_)
            | Msg::SetupPress(..)
            | Msg::SetupJoin
            | Msg::SetupScan => return Redraw::None,
        }
        Redraw::View
    }

    fn on_configure(
        &mut self,
        _: SurfaceId,
        size: Size,
        _: Scale,
        _: &crystal_ui::text::TextEngine,
        _: &mut UpdateCx,
    ) -> Redraw {
        self.viewport_size = Some(size);
        if self.background.as_ref().is_some_and(|(s, _)| *s == size) {
            return Redraw::None;
        }
        self.render_background(size);
        Redraw::View
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.next_minute
            .into_iter()
            .chain(self.field.deadline())
            .min()
    }

    fn on_deadline(&mut self, now: Instant, _: &mut UpdateCx) -> Redraw {
        let mut redraw = self.field.tick(now);
        if self.next_minute.is_some_and(|at| at <= now) {
            (self.clock, self.next_minute) = read_clock(self.clock_24h);
            self.network = read_network();
            self.battery = crystal_sys::power::battery().map(|b| (b.percent, b.charging));
            redraw = Redraw::View;
        }
        redraw
    }

    fn on_keyboard_focus(&mut self, focused: bool, _: &mut UpdateCx) -> Redraw {
        self.focused = focused;
        self.field.set_focus(focused);
        Redraw::View
    }

    fn on_key(&mut self, _: SurfaceId, key: &KeyEvent, cx: &mut UpdateCx) -> Option<Redraw> {
        let caps_changed = self.caps_lock != key.modifiers.caps_lock;
        self.caps_lock = key.modifiers.caps_lock;
        if !key.pressed {
            return caps_changed.then_some(Redraw::View);
        }
        if let Some(setup) = &mut self.setup {
            let daemon = &mut self.daemon;
            return Some(setup.key(key, cx, &mut |fields| Self::setup_send(daemon, fields)));
        }
        match key.key {
            Key::Enter => Some(self.update(Msg::Submit, cx)),
            Key::Escape => {
                if matches!(self.step, Step::Checking | Step::Prompt { .. }) {
                    self.send(&["cancel"]);
                    self.step = Step::Password;
                }
                self.pending = None;
                self.reset_field(true);
                Some(Redraw::View)
            }
            Key::Tab if self.people.len() > 1 => {
                let next = if key.modifiers.shift {
                    (self.selected + self.people.len() - 1) % self.people.len()
                } else {
                    (self.selected + 1) % self.people.len()
                };
                Some(self.update(Msg::Person(next), cx))
            }
            _ => Some(self.field.key(key, cx).redraw()),
        }
    }

    fn on_clipboard(&mut self, text: String, _: &mut UpdateCx) -> Redraw {
        if let Some(setup) = &mut self.setup {
            return setup.paste(&text);
        }
        self.field.paste(&text).redraw()
    }

    fn sources(&self) -> SourceSet<'_> {
        let mut sources = SourceSet::new();
        if let Some(stream) = &self.daemon {
            sources.push(Source::new(DAEMON, stream.as_fd()));
        }
        if let Some(setup) = &self.setup {
            sources.push(Source::new(SETUP, setup.fd()));
        }
        sources
    }

    fn on_source(&mut self, id: u32, _: &mut UpdateCx) -> Redraw {
        if id == SETUP {
            return self
                .setup
                .as_mut()
                .map_or(Redraw::None, crate::setup::Setup::collect);
        }
        if id != DAEMON {
            return Redraw::None;
        }
        let Some(stream) = &mut self.daemon else {
            return Redraw::None;
        };
        match self.reader.read(stream) {
            Ok((messages, closed)) => {
                for message in messages {
                    self.daemon_message(&message);
                }
                if closed {
                    self.daemon = None;
                }
            }
            Err(_) => self.daemon = None,
        }
        Redraw::View
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    crystal_ui::run_with_options(
        SurfaceSpec::toplevel("Log in", "crystal.greeter", (1280, 800)),
        crystal_ui::RunOptions {
            ui_font_only: true,
            ..Default::default()
        },
        Greeter::new(),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_day_of_the_week() {
        assert_eq!(weekday(2026, 11, 29), 0); // a Sunday
        assert_eq!(weekday(2000, 1, 1), 6);
        assert_eq!(weekday(2024, 2, 29), 4);
    }

    #[test]
    fn formats_12h_and_24h_clock() {
        assert_eq!(format_time(0, 5, true), "00:05");
        assert_eq!(format_time(0, 5, false), "12:05 AM");
        assert_eq!(format_time(12, 30, false), "12:30 PM");
        assert_eq!(format_time(22, 45, false), "10:45 PM");
        assert_eq!(format_time(22, 45, true), "22:45");
    }

    #[test]
    fn cycles_keyboard_layouts_and_picks_battery_icons() {
        let multi = vec!["gb".into(), "us".into(), "de".into()];
        assert_eq!(next_layout("gb", &multi), "us");
        assert_eq!(next_layout("us", &multi), "de");
        assert_eq!(next_layout("de", &multi), "gb");
        assert_eq!(next_layout("gb", &["gb".into()]), "us");
        assert_eq!(next_layout("us", &["gb".into()]), "gb");
        assert_eq!(battery_icon(50, true), IconName::Bolt);
        assert_eq!(battery_icon(95, false), IconName::BatteryFull);
        assert_eq!(battery_icon(10, false), IconName::BatteryEmpty);
    }

    #[test]
    fn explains_pam_failures() {
        assert_eq!(
            explain("Authentication failure"),
            "That password is not right. Try again."
        );
        assert_eq!(
            explain("User account has expired"),
            "Your account has expired. Ask an administrator."
        );
        assert_eq!(explain("Something else"), "Something else");
    }

    #[test]
    fn loads_and_clears_staged_avatars_from_daemon() {
        let dir = std::env::temp_dir().join(format!(
            "crystal-greeter-ui-avatar-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let png_path = dir.join("ada.png");
        let pixels = vec![0xff33_6699; 4 * 4];
        let png_bytes = crystal_renderer::encode_png(4, 4, &pixels).unwrap();
        std::fs::write(&png_path, png_bytes).unwrap();

        let mut greeter = Greeter::new();
        greeter.people = vec![Person {
            user: "ada".into(),
            name: "Ada".into(),
            avatar: None,
        }];
        greeter.avatars = vec![None];

        greeter.daemon_message(&[
            "avatar".into(),
            "ada".into(),
            png_path.to_string_lossy().into_owned(),
        ]);
        assert!(greeter.avatars[0].is_some());

        greeter.daemon_message(&["avatar".into(), "ada".into(), String::new()]);
        assert!(greeter.avatars[0].is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
