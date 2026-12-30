//! The login screen: the people who can log in, a password field, the
//! session to start, the clock, and power buttons, over the default
//! wallpaper. It runs as the greeter user inside `crystal-comp --kiosk` and
//! asks the daemon to check passwords; it never sees anyone's session.

use crate::config::{self, Person, Session};
use crate::wire;
use crystal_config::calendar;
use crystal_sys::fd::AsFd;
use crystal_sys::net::UnixStream;
use crystal_sys::secret::SecretString;
use crystal_ui::client::{SurfaceId, SurfaceSpec};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Insets, Radii, Scale, Size};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Justify, PanelBox, Row, Scroll, Stack};
use crystal_ui::text::{FontWeight, TextAlign, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Avatar, Button, Divider, EditorPointer, FieldBox, Icon, IconButton, Label, TextField,
    Thumbnail, reveal_field,
};
use crystal_ui::{App, Redraw, Source, SourceSet, UpdateCx, ViewCx};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const DAEMON: u32 = 1;
const SETUP: u32 = 2;
/// Radio kill switches: Wi-Fi turned off or on.
const RFKILL: u32 = 3;
/// Network links going up or down.
const LINKS: u32 = 4;
const CARD_WIDTH: f32 = 400.0;
const AVATAR: f32 = 72.0;
/// People chips in one row of the card, and rows shown before it scrolls.
const CHIPS_PER_ROW: usize = 4;
const CHIP_ROWS_SHOWN: f32 = 2.0;
const CHIP_HEIGHT: f32 = 76.0;
const CHIP_GAP: f32 = 6.0;
/// Session buttons in one row of the session picker.
const SESSIONS_PER_ROW: usize = 4;
/// The longest user name typed in.
const MAX_TYPED_USER: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub enum Msg {
    Person(usize),
    /// Log in as someone not listed: type their user name.
    SomeoneElse,
    Session(usize),
    Submit,
    Back,
    Power(&'static str),
    ToggleReveal,
    CycleLayout,
    ToggleA11yMenu,
    ToggleA11y(&'static str),
    ToggleWifi,
    Field(EditorPointer),
    Noop,
    /// First-run setup: a row of the current step's list, Next, Back,
    /// a privacy switch, a press in field `n`, show/hide field `n`, Wi-Fi.
    SetupPick(usize),
    SetupNext,
    SetupBack,
    SetupPrivacy(&'static str),
    SetupPointer(usize, EditorPointer),
    SetupReveal(usize),
    SetupJoin,
    SetupScan,
    SetupSecurePin,
    SetupRunSecure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NetState {
    Wifi,
    Wired,
    Offline,
}

/// Whether every Wi-Fi radio is blocked (none: no radio, or not known).
fn wifi_blocked(rfkill: &crystal_sys::rfkill::Rfkill) -> bool {
    use crystal_sys::rfkill::RadioKind;
    let mut radios = rfkill
        .radios()
        .iter()
        .filter(|radio| radio.kind == RadioKind::Wlan)
        .peekable();
    radios.peek().is_some() && radios.all(|radio| radio.soft_blocked || radio.hard_blocked)
}

/// The network button's icon, label, and whether it shows as on.
fn network_button(network: NetState, wifi_off: bool) -> (IconName, &'static str, bool) {
    match network {
        NetState::Wired => (IconName::Globe, "Wired", true),
        NetState::Wifi if !wifi_off => (IconName::Wifi, "Wi-Fi", true),
        _ if wifi_off => (IconName::WifiSlash, "Wi-Fi is off", false),
        _ => (IconName::WifiSlash, "Offline", false),
    }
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

fn redraw_if(changed: bool) -> Redraw {
    if changed { Redraw::View } else { Redraw::None }
}

fn battery_icon(percent: u8, charging: bool) -> IconName {
    if charging {
        IconName::Bolt
    } else {
        IconName::battery(percent)
    }
}

/// The layout after `current` among those configured; `None` when there
/// is no other to switch to (no layout is made up).
fn next_layout(current: &str, configured: &[String]) -> Option<String> {
    if configured.len() < 2 {
        return configured
            .first()
            .filter(|first| !first.eq_ignore_ascii_case(current))
            .cloned();
    }
    let idx = configured
        .iter()
        .position(|l| l.eq_ignore_ascii_case(current))
        .unwrap_or(0);
    Some(configured[(idx + 1) % configured.len()].clone())
}

/// Where the login stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Step {
    /// Typing the user name of someone not listed.
    Name,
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
    /// What the daemon's socket could not take yet.
    outbox: wire::Outbox,
    reader: wire::Reader,
    people: Vec<Person>,
    avatars: Vec<Option<Arc<Thumbnail>>>,
    active: Vec<String>,
    selected: usize,
    sessions: Vec<Session>,
    session: usize,
    step: Step,
    field: TextField,
    /// The password typed before the daemon asked for it, zeroed when
    /// dropped.
    pending: Option<SecretString>,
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
    /// Follows Wi-Fi being turned off and on (`/dev/rfkill`).
    rfkill: Option<crystal_sys::rfkill::Rfkill>,
    wifi_off: bool,
    /// Follows links going up and down, so the network button is right
    /// as soon as a toggle applies.
    links: Option<crystal_sys::route::Monitor>,
    battery: Option<(u8, bool)>,
    viewport_size: Option<Size>,
    background: Option<(Size, Arc<Thumbnail>)>,
    clock: (String, String),
    next_minute: Option<Instant>,
    focused: bool,
    /// The first-run assistant, while the computer has no account yet.
    setup: Option<crate::setup::Setup>,
}

fn read_clock(clock_24h: bool) -> ((String, String), Option<Instant>) {
    let Some(time) = crystal_sys::time::local_time() else {
        return ((String::new(), String::new()), None);
    };
    let weekday = calendar::weekday_name(calendar::weekday_of(time.year, time.month, time.day));
    let month = calendar::month_name(time.month);
    let next = Instant::now() + Duration::from_secs(u64::from(60 - time.second.min(59)));
    (
        (
            calendar::clock_text(time.hour, time.minute, clock_24h),
            format!("{weekday} {} {month}", time.day),
        ),
        Some(next),
    )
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
        let people = config::people();
        // Pictures arrive from the daemon, which reads them as their owner
        // and stages a checked copy; this process never opens users' files.
        let avatars = vec![None; people.len()];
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
        let rfkill = crystal_sys::rfkill::Rfkill::open().ok();
        let wifi_off = rfkill.as_ref().is_some_and(wifi_blocked);
        // Nobody listed (network or homed accounts only): the user name
        // is typed first.
        let step = if people.is_empty() {
            Step::Name
        } else {
            Step::Password
        };
        Self {
            daemon,
            outbox: wire::Outbox::default(),
            reader: wire::Reader::default(),
            field: if step == Step::Name {
                TextField::new(String::new())
            } else {
                TextField::password()
            },
            people,
            avatars,
            active: Vec::new(),
            selected: 0,
            sessions: config::sessions(),
            session: 0,
            step,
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
            rfkill,
            wifi_off,
            links: crystal_sys::route::Monitor::links_only().ok(),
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
        self.people = config::people();
        // The daemon sends the new pictures.
        self.avatars = vec![None; self.people.len()];
    }

    /// Selects `user`, listing them first if they are not listed (an
    /// account from the network, typed in or remembered).
    fn person_index(&mut self, user: &str) -> Option<usize> {
        if let Some(index) = self.people.iter().position(|p| p.user == user) {
            return Some(index);
        }
        if !config::valid_user(user) {
            return None;
        }
        self.people.push(Person {
            user: user.to_owned(),
            name: user.to_owned(),
        });
        self.avatars.push(None);
        Some(self.people.len() - 1)
    }

    fn setup_send(daemon: &mut Option<UnixStream>, outbox: &mut wire::Outbox, fields: &[&str]) {
        if let Some(stream) = daemon
            && outbox.send(stream, fields).is_err()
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
        if !is_preset {
            let mut cache = crystal_renderer::GlassCache::default();
            cache.rebuild(&pixels, width, height, 28, 1);
            crystal_ui::theme::set_local_backdrop_blur(Some(cache));
        } else {
            crystal_ui::theme::set_local_backdrop_blur(None);
        }
        let image = crystal_renderer::ArgbImage {
            width,
            height,
            pixels,
        };
        self.background = Some((
            size,
            Arc::new(Thumbnail::from_image_cover(&image, width, height)),
        ));
    }

    /// Sends to the daemon; a full socket queues the message, and only a
    /// daemon that is gone (or stopped reading) is given up on.
    fn send(&mut self, fields: &[&str]) {
        if let Some(stream) = &mut self.daemon
            && self.outbox.send(stream, fields).is_err()
        {
            self.lost_daemon();
        }
    }

    fn lost_daemon(&mut self) {
        self.daemon = None;
        self.outbox = wire::Outbox::default();
        self.message = Some(("The login service stopped.".into(), true));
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
        if self.selected != index || self.step == Step::Name {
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
        // Every answer may be a password (or a one-time code): it stays in
        // a zeroing secret, and `wire::send` zeroes its encoded copy.
        let text = self.field.take_secret();
        match self.step.clone() {
            Step::Name => {
                let user = text.as_str().trim();
                if user.len() > MAX_TYPED_USER || !config::valid_user(user) {
                    self.message = Some(("Enter a user name.".into(), true));
                    self.reset_field(false);
                    return;
                }
                let user = user.to_owned();
                if let Some(index) = self.person_index(&user) {
                    self.message = None;
                    self.select(index);
                }
                return;
            }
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
                self.send(&["answer", text.as_str()]);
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
                if let Some(index) = self.person_index(user) {
                    self.selected = index;
                    self.step = Step::Password;
                }
                self.message = Some(("Welcome! Log in with your new password.".into(), false));
                self.reset_field(true);
            }
            ["setup-failed", reason] => {
                if let Some(setup) = &mut self.setup {
                    setup.failed(reason);
                }
            }
            ["setup-wifi", "ok", ssid] => {
                if let Some(setup) = &mut self.setup {
                    setup.joined(Ok(ssid));
                }
            }
            ["setup-wifi", "fail", reason] => {
                if let Some(setup) = &mut self.setup {
                    setup.joined(Err(reason));
                }
            }
            ["setup-secure", "ok", key, pin_enrolled] => {
                if let Some(setup) = &mut self.setup {
                    setup.secure_finished(Ok((key, *pin_enrolled == "1")));
                }
            }
            ["setup-secure", "fail", reason] => {
                if let Some(setup) = &mut self.setup {
                    setup.secure_finished(Err(reason));
                }
            }
            ["last", user, session] => {
                // A remembered account that is not listed (from the
                // network) is offered too.
                if let Some(index) = self.person_index(user) {
                    self.selected = index;
                    if self.step == Step::Name {
                        self.step = Step::Password;
                        self.reset_field(true);
                    }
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
            ["inactive", user] => self.active.retain(|u| u != user),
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
                    self.send(&["answer", password.as_str()]);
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
            let chips: Vec<Node<Msg>> = self
                .people
                .iter()
                .enumerate()
                .map(|(index, person)| {
                    let selected = index == self.selected;
                    Node::panel_box(
                        PanelBox::new(
                            Column::new(vec![
                                self.avatar(index, 36.0),
                                Node::label(
                                    Label::new(&person.name)
                                        .with_style(TextStyle::caption().with_ellipsis(true)),
                                ),
                            ])
                            .with_gap(4.0)
                            .with_align(Align::Center)
                            .node(),
                        )
                        .with_padding(Insets::all(6.0))
                        .with_radii(Radii::uniform(10.0))
                        .with_background(if selected {
                            ColorToken::Hover
                        } else {
                            ColorToken::Transparent
                        }),
                    )
                    .width_px(76.0 * crystal_ui::text::control_scale())
                    .height_px(CHIP_HEIGHT * crystal_ui::text::control_scale())
                    .on_click(Msg::Person(index))
                })
                .collect();
            rows.push(self.chip_rows(chips));
        }
        if self.step == Step::Name {
            rows.push(
                Row::new(vec![
                    Node::panel_box(
                        PanelBox::new(Node::icon(
                            Icon::new(IconName::UserGroup)
                                .with_size(28.0)
                                .with_color(ColorToken::Text),
                        ))
                        .with_background(ColorToken::Hover)
                        .with_border(ColorToken::Edge)
                        .with_radii(Radii::uniform(AVATAR / 2.0)),
                    )
                    .width_px(AVATAR)
                    .height_px(AVATAR),
                ])
                .with_justify(Justify::Center)
                .node()
                .fill_width(),
            );
        } else if let Some(person) = self.people.get(self.selected) {
            rows.push(
                Column::new(vec![
                    self.avatar(self.selected, AVATAR),
                    Node::label(
                        Label::new(&person.name)
                            .with_style(TextStyle::title().with_align(TextAlign::Center)),
                    ),
                ])
                .with_gap(8.0)
                .with_align(Align::Center)
                .node()
                .fill_width(),
            );
            if self.active.contains(&person.user) {
                rows.push(Node::label(
                    Label::new("Logged in")
                        .secondary()
                        .with_style(TextStyle::caption().with_align(TextAlign::Center)),
                ));
            }
        }
        let field_label = match &self.step {
            Step::Prompt { text, .. } => text.trim_end_matches(':').trim().to_owned(),
            Step::Name => "User name".to_owned(),
            _ => "Password".to_owned(),
        };
        let is_secret = matches!(
            self.step,
            Step::Password | Step::Prompt { secret: true, .. }
        );
        if self.step != Step::Starting {
            let input_node = self
                .field
                .node_with(Msg::Field)
                .glass(WidgetGlass::None)
                .fill_height();
            let field_inner = if is_secret {
                reveal_field(input_node, !self.field.is_masked(), Msg::ToggleReveal)
            } else {
                input_node
            };
            rows.push(
                Row::new(vec![
                    FieldBox::new(field_inner)
                        .focused(true)
                        .placeholder(&self.field, &field_label)
                        .node()
                        .grow(1.0),
                    Node::icon_button(
                        IconButton::new(IconName::ChevronRight, "Log in")
                            .disabled(matches!(self.step, Step::Checking | Step::Starting))
                            .with_size(36.0)
                            .with_icon_size(16.0)
                            .on_click(Msg::Submit),
                    ),
                ])
                .with_gap(6.0)
                .with_align(Align::Center)
                .node()
                .fill_width(),
            );
        }
        if self.caps_lock && self.step != Step::Starting {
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
        let (net_icon, net_label, net_on) = network_button(self.network, self.wifi_off);
        let mut left_controls = Vec::new();
        if next_layout(&self.layout, &self.layouts).is_some() {
            left_controls.push(Node::button(
                Button::new(self.layout.to_ascii_uppercase()).on_click(Msg::CycleLayout),
            ));
        }
        left_controls.extend([
            Node::icon_button(
                IconButton::new(IconName::UserGroup, "Other user")
                    .surface()
                    .active(self.step == Step::Name)
                    .with_size(36.0)
                    .on_click(Msg::SomeoneElse),
            ),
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
                    .active(net_on)
                    .with_size(36.0)
                    .on_click(Msg::ToggleWifi),
            ),
        ]);
        if let Some((percent, charging)) = self.battery {
            left_controls.push(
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
                .with_align(Align::Center)
                .node(),
            );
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
            Row::new(vec![
                Row::new(left_controls)
                    .with_gap(6.0)
                    .with_align(Align::Center)
                    .node()
                    .grow(1.0),
                Row::new(right_controls)
                    .with_gap(6.0)
                    .with_align(Align::Center)
                    .node(),
            ])
            .with_gap(8.0)
            .with_align(Align::Center)
            .node()
            .fill_width(),
        );
        if self.a11y_open {
            let toggle = |label: &'static str, active: bool, key: &'static str| {
                let button = Button::new(label).on_click(Msg::ToggleA11y(key));
                Node::button(if active { button.primary() } else { button })
            };
            rows.push(
                Row::new(vec![
                    toggle("Contrast", self.high_contrast, "contrast"),
                    toggle("Bold", self.bold_text, "bold"),
                    toggle("Reader", self.screen_reader, "screen_reader"),
                ])
                .with_gap(6.0)
                .with_justify(Justify::Center)
                .node()
                .fill_width(),
            );
        }
        Node::panel_box(
            PanelBox::new(Column::new(rows).with_gap(12.0).node())
                .with_glass(WidgetGlass::LocalGlass)
                .with_radii(Radii::uniform(20.0))
                .with_padding(Insets::all(20.0)),
        )
        .width_px(crystal_ui::widgets::settings::content_width(CARD_WIDTH))
        .on_click(Msg::Noop)
    }

    /// People chips in rows, scrolling past [`CHIP_ROWS_SHOWN`] rows, with
    /// the selected one kept in view.
    fn chip_rows(&self, chips: Vec<Node<Msg>>) -> Node<Msg> {
        let mut rows = Vec::new();
        let mut chips = chips.into_iter().peekable();
        while chips.peek().is_some() {
            let row: Vec<Node<Msg>> = chips.by_ref().take(CHIPS_PER_ROW).collect();
            rows.push(
                Row::new(row)
                    .with_gap(CHIP_GAP)
                    .with_justify(Justify::Center)
                    .node()
                    .fill_width(),
            );
        }
        let count = rows.len();
        let column = Column::new(rows).with_gap(CHIP_GAP).node().fill_width();
        if count as f32 <= CHIP_ROWS_SHOWN {
            return column;
        }
        let pitch = CHIP_HEIGHT + CHIP_GAP;
        let top = (self.selected / CHIPS_PER_ROW) as f32 * pitch;
        let mut scroll =
            Node::scroll(Scroll::vertical(column).with_reveal(Some((top, top + CHIP_HEIGHT))))
                .fill_width();
        scroll.layout.max_height = Some(CHIP_ROWS_SHOWN * pitch);
        scroll
    }

    /// Refreshes the network button; whether it changed.
    fn refresh_network(&mut self) -> bool {
        let before = (self.network, self.wifi_off);
        self.network = read_network();
        if let Some(rfkill) = &self.rfkill {
            self.wifi_off = wifi_blocked(rfkill);
        }
        before != (self.network, self.wifi_off)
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
            PanelBox::new(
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
                            TextStyle::subhead()
                                .with_weight(FontWeight::Medium)
                                .with_align(TextAlign::Center),
                        ),
                    ),
                ])
                .with_gap(4.0)
                .with_align(Align::Center)
                .node(),
            )
            .with_glass(WidgetGlass::LocalGlass)
            .with_radii(Radii::uniform(20.0))
            .with_padding(Insets::xy(28.0, 14.0)),
        );
        let card = match &self.setup {
            Some(setup) => setup.view(),
            None => self.card(),
        };
        let middle = Column::new(vec![clock, card])
            .with_gap(24.0)
            .with_align(Align::Center)
            .with_justify(Justify::Center)
            .node()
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
            let buttons: Vec<Node<Msg>> = self
                .sessions
                .iter()
                .enumerate()
                .map(|(index, session)| {
                    let button = Button::new(session.name.as_str()).on_click(Msg::Session(index));
                    Node::button(if index == self.session {
                        button.primary()
                    } else {
                        button
                    })
                })
                .collect();
            // Every installed session, in rows.
            let mut lines = Vec::new();
            let mut buttons = buttons.into_iter().peekable();
            while buttons.peek().is_some() {
                let line: Vec<Node<Msg>> = buttons.by_ref().take(SESSIONS_PER_ROW).collect();
                lines.push(
                    Row::new(line)
                        .with_gap(6.0)
                        .with_align(Align::Center)
                        .with_justify(Justify::End)
                        .node(),
                );
            }
            let session_pill = Node::panel_box(
                PanelBox::new(
                    Column::new(lines)
                        .with_gap(6.0)
                        .with_align(Align::End)
                        .node(),
                )
                .with_glass(WidgetGlass::LocalGlass)
                .with_radii(Radii::uniform(14.0))
                .with_padding(Insets::all(6.0)),
            );
            let bar = Row::new(vec![Node::row(vec![]).grow(1.0), session_pill])
                .with_align(Align::Center)
                .with_padding(Insets::all(16.0))
                .node()
                .fill_width();
            body.push(bar);
        }
        layers.push(Node::column(body).fill_width().fill_height());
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
                    | Msg::SetupPointer(..)
                    | Msg::SetupReveal(_)
                    | Msg::SetupJoin
                    | Msg::SetupScan
                    | Msg::SetupSecurePin
                    | Msg::SetupRunSecure
            )
        {
            let (daemon, outbox) = (&mut self.daemon, &mut self.outbox);
            return setup.update(&msg, &mut |fields| Self::setup_send(daemon, outbox, fields));
        }
        match msg {
            Msg::Person(index) => self.select(index),
            Msg::SomeoneElse => {
                if matches!(self.step, Step::Starting) {
                    return Redraw::None;
                }
                if self.step == Step::Name && !self.people.is_empty() {
                    self.select(self.selected);
                    return Redraw::View;
                }
                if matches!(self.step, Step::Checking | Step::Prompt { .. }) {
                    self.send(&["cancel"]);
                }
                self.pending = None;
                self.message = None;
                self.step = Step::Name;
                self.reset_field(false);
            }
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
                let Some(next) = next_layout(&self.layout, &self.layouts) else {
                    return Redraw::None;
                };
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
            // The button follows rfkill and link events once the toggle
            // applies; nothing is read back here.
            Msg::ToggleWifi => self.send(&["wifi", "toggle"]),
            Msg::Field(event) => {
                return self.field.pointer(event, cx.modifiers().shift);
            }
            Msg::Noop
            | Msg::SetupPick(_)
            | Msg::SetupNext
            | Msg::SetupBack
            | Msg::SetupPrivacy(_)
            | Msg::SetupPointer(..)
            | Msg::SetupReveal(_)
            | Msg::SetupJoin
            | Msg::SetupScan
            | Msg::SetupSecurePin
            | Msg::SetupRunSecure => return Redraw::None,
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
    }

    fn on_deadline(&mut self, now: Instant, _: &mut UpdateCx) -> Redraw {
        let mut redraw = Redraw::None;
        if self.next_minute.is_some_and(|at| at <= now) {
            (self.clock, self.next_minute) = read_clock(self.clock_24h);
            // Only without link events (which keep it current) is the
            // network read on the minute.
            if self.links.is_none() {
                self.refresh_network();
            }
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
            let (daemon, outbox) = (&mut self.daemon, &mut self.outbox);
            return Some(setup.key(key, cx, &mut |fields| {
                Self::setup_send(daemon, outbox, fields)
            }));
        }
        match key.key {
            Key::Enter => Some(self.update(Msg::Submit, cx)),
            Key::Escape => {
                if matches!(self.step, Step::Checking | Step::Prompt { .. }) {
                    self.send(&["cancel"]);
                    self.step = Step::Password;
                }
                // Typing a name: back to the listed people, if any.
                if self.step == Step::Name && !self.people.is_empty() {
                    self.step = Step::Password;
                    self.message = None;
                }
                self.pending = None;
                self.reset_field(self.step != Step::Name);
                Some(Redraw::View)
            }
            Key::Tab if self.people.len() > 1 && self.step != Step::Name => {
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
            sources.push(Source::new(DAEMON, stream.as_fd()).or_writable(self.outbox.pending()));
        }
        if let Some(rfkill) = &self.rfkill {
            sources.push(Source::new(RFKILL, rfkill.as_fd()));
        }
        if let Some(links) = &self.links {
            sources.push(Source::new(LINKS, links.as_fd()));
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
        if id == RFKILL {
            let read = self.rfkill.as_mut().map(crystal_sys::rfkill::Rfkill::read);
            let changed = match read {
                Some(Ok(true)) => self.refresh_network(),
                Some(Ok(false)) | None => false,
                Some(Err(_)) => {
                    self.rfkill = None;
                    false
                }
            };
            return redraw_if(changed);
        }
        if id == LINKS {
            let changed = self
                .links
                .as_mut()
                .map(crystal_sys::route::Monitor::changed);
            let changed = match changed {
                Some(Ok(true)) => self.refresh_network(),
                Some(Ok(false)) | None => false,
                Some(Err(_)) => {
                    self.links = None;
                    self.refresh_network()
                }
            };
            return redraw_if(changed);
        }
        if id != DAEMON {
            return Redraw::None;
        }
        let Some(stream) = &mut self.daemon else {
            return Redraw::None;
        };
        if self.outbox.flush(stream).is_err() {
            self.lost_daemon();
            return Redraw::View;
        }
        match self.reader.read(stream) {
            Ok((messages, closed)) => {
                // Only written to (or woken with nothing to read): the
                // screen is unchanged.
                if messages.is_empty() && !closed {
                    return Redraw::None;
                }
                for message in messages {
                    self.daemon_message(&message);
                }
                if closed {
                    self.lost_daemon();
                }
            }
            Err(_) => self.lost_daemon(),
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
    fn cycles_keyboard_layouts_and_picks_battery_icons() {
        let multi = vec!["gb".into(), "us".into(), "de".into()];
        assert_eq!(next_layout("gb", &multi).as_deref(), Some("us"));
        assert_eq!(next_layout("us", &multi).as_deref(), Some("de"));
        assert_eq!(next_layout("de", &multi).as_deref(), Some("gb"));
        // One layout: nothing made up to switch to.
        assert_eq!(next_layout("gb", &["gb".into()]), None);
        assert_eq!(next_layout("us", &["gb".into()]).as_deref(), Some("gb"));
        assert_eq!(next_layout("us", &[]), None);
        assert_eq!(network_button(NetState::Wifi, false).0, IconName::Wifi);
        assert_eq!(
            network_button(NetState::Offline, false).0,
            IconName::WifiSlash
        );
        assert_eq!(network_button(NetState::Wifi, true).1, "Wi-Fi is off");
        assert_eq!(network_button(NetState::Wired, true).0, IconName::Globe);
        assert_eq!(battery_icon(50, true), IconName::Bolt);
        assert_eq!(battery_icon(95, false), IconName::BatteryFull);
        assert_eq!(battery_icon(10, false), IconName::BatteryEmpty);
        assert_eq!(battery_icon(86, false), IconName::BatteryThreeQuarters);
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

    fn fields(text: &[&str]) -> Vec<String> {
        text.iter().map(|&field| field.to_owned()).collect()
    }

    #[test]
    fn accounts_not_listed_can_be_typed_in() {
        let mut greeter = Greeter::new();
        greeter.daemon_message(&fields(&["active", "ada"]));
        greeter.daemon_message(&fields(&["active", "ada"]));
        assert_eq!(greeter.active, ["ada"]);
        greeter.daemon_message(&fields(&["inactive", "ada"]));
        assert!(greeter.active.is_empty());

        greeter.daemon = None;
        greeter.people.clear();
        greeter.avatars.clear();
        greeter.step = Step::Name;
        greeter.reset_field(false);
        greeter.field.paste("bad name!");
        greeter.submit();
        assert_eq!(greeter.step, Step::Name);
        assert!(greeter.message.as_ref().is_some_and(|(_, error)| *error));
        greeter.field.paste("ldap.user");
        greeter.submit();
        assert_eq!(greeter.step, Step::Password);
        assert_eq!(greeter.people[greeter.selected].user, "ldap.user");
        // A remembered network account is listed as well.
        greeter.daemon_message(&fields(&["last", "homed", ""]));
        assert_eq!(greeter.people[greeter.selected].user, "homed");
        assert_eq!(greeter.avatars.len(), greeter.people.len());
    }
}
