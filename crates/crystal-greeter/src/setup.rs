//! First-run setup: on a computer with no person's account yet (the distro
//! installer made none), the login screen becomes an assistant, like GNOME
//! Initial Setup, Windows OOBE, and macOS Setup Assistant: language,
//! keyboard, Wi-Fi, time zone, the first account and its picture, and the
//! privacy choices. The first account is an administrator.
//!
//! The UI (unprivileged greeter user) collects the answers; the daemon
//! (root) applies them, and only while no person's account exists and the
//! setup has not finished, so the login screen can never create accounts
//! afterwards. Language, keyboard, and time zone go to `systemd-localed`
//! and `systemd-timedated`; the account is made by `crystal-admin add-user`
//! (the checks Refract's Users page uses); Wi-Fi is joined with `nmcli`
//! from the UI, which NetworkManager allows for the active seat.

use crate::ui::Msg;
use crystal_ui::dbus::{Bus, BusKind, Value};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Insets, Point, Radii};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Justify, PanelBox, PressStyle, Row, Scroll};
use crystal_ui::text::{FontWeight, TextAlign, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Avatar, Button, Icon, Label, TextField, Thumbnail, prompt_field, reveal_field,
};
use crystal_ui::{Redraw, UpdateCx};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Written by the daemon once the first account exists.
pub const MARKER: &str = "/var/lib/crystal-greeter/setup-done";
/// Pictures offered for the first account.
const FACES_DIR: &str = "/usr/share/pixmaps/faces";
const AVATAR_DIR: &str = "/var/lib/AccountsService/icons";
const MAX_FACES: usize = 12;
const MAX_FACE_BYTES: u64 = 4 * 1024 * 1024;
/// Rows offered in a list step.
const MAX_ROWS: usize = 600;
const CARD_WIDTH: f32 = 460.0;

/// Common languages offered when `localectl` lists none.
const FALLBACK_LOCALES: [&str; 8] = [
    "en_US.UTF-8",
    "en_GB.UTF-8",
    "de_DE.UTF-8",
    "fr_FR.UTF-8",
    "es_ES.UTF-8",
    "it_IT.UTF-8",
    "pt_BR.UTF-8",
    "ja_JP.UTF-8",
];

// ── Daemon side ─────────────────────────────────────────────────────────

/// Whether the computer still needs its first-run setup: no person's
/// account, and the setup never finished.
pub fn needed(people: usize) -> bool {
    people == 0 && !Path::new(MARKER).exists()
}

/// Checks the `useradd` rule (a lowercase letter or `_`, then up to 31
/// lowercase letters, digits, `_`, or `-`).
pub fn valid_user(user: &str) -> bool {
    let mut chars = user.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && user.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
}

/// A user name suggested from a full name ("Ada Lovelace" → "ada").
pub fn suggest_user(full_name: &str) -> String {
    let first: String = full_name
        .split_whitespace()
        .next()
        .unwrap_or("")
        .chars()
        .filter_map(|c| {
            let c = c.to_ascii_lowercase();
            (c.is_ascii_lowercase() || c.is_ascii_digit()).then_some(c)
        })
        .take(32)
        .collect();
    if first.starts_with(|c: char| c.is_ascii_lowercase()) {
        first
    } else {
        String::new()
    }
}

fn system_call(destination: &str, path: &str, interface: &str, member: &str, args: &[Value]) {
    let result = Bus::open(BusKind::System).and_then(|mut bus| {
        bus.call_wait(
            destination,
            path,
            interface,
            member,
            args,
            Duration::from_secs(5),
        )
    });
    if let Err(error) = result {
        eprintln!("crystal-greeter: setup {member}: {error}");
    }
}

/// Applies one setup message from the login screen (root). Returns the
/// reply to send back, if any.
pub fn apply(message: &[&str], admin: &Path) -> Option<Vec<String>> {
    match message {
        ["setup-locale", locale] if valid_locale(locale) => {
            system_call(
                "org.freedesktop.locale1",
                "/org/freedesktop/locale1",
                "org.freedesktop.locale1",
                "SetLocale",
                &[
                    Value::Array {
                        item: "s".into(),
                        items: vec![Value::str(format!("LANG={locale}"))],
                    },
                    Value::Bool(false),
                ],
            );
            None
        }
        ["setup-keyboard", layout] if valid_layout(layout) => {
            system_call(
                "org.freedesktop.locale1",
                "/org/freedesktop/locale1",
                "org.freedesktop.locale1",
                "SetX11Keyboard",
                &[
                    Value::str(*layout),
                    Value::str(""),
                    Value::str(""),
                    Value::str(""),
                    Value::Bool(true),
                    Value::Bool(false),
                ],
            );
            None
        }
        ["setup-timezone", zone] if valid_zone(zone) => {
            if let Err(error) =
                crystal_ui::dbus::system::set_timezone_unattended(zone, Duration::from_secs(5))
            {
                eprintln!("crystal-greeter: setup SetTimezone: {error}");
            }
            None
        }
        [
            "setup-account",
            user,
            full_name,
            password,
            face,
            location,
            weather,
            layout,
        ] => Some(
            match create_account(
                admin,
                Account {
                    user,
                    full_name,
                    password,
                    face,
                    location: *location == "on",
                    weather: *weather == "on",
                    layout,
                },
            ) {
                Ok(()) => vec!["setup-done".into(), (*user).to_owned()],
                Err(reason) => vec!["setup-failed".into(), reason],
            },
        ),
        _ => None,
    }
}

fn valid_locale(locale: &str) -> bool {
    !locale.is_empty()
        && locale.len() < 64
        && locale
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '@'))
}

fn valid_layout(layout: &str) -> bool {
    !layout.is_empty()
        && layout.len() < 32
        && layout
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn valid_zone(zone: &str) -> bool {
    !zone.is_empty()
        && !zone.contains("..")
        && !zone.starts_with('/')
        && zone
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'))
        && Path::new("/usr/share/zoneinfo").join(zone).is_file()
}

struct Account<'a> {
    user: &'a str,
    full_name: &'a str,
    password: &'a str,
    face: &'a str,
    location: bool,
    weather: bool,
    layout: &'a str,
}

fn create_account(admin: &Path, account: Account<'_>) -> Result<(), String> {
    if !valid_user(account.user) {
        return Err("Choose a user name of lowercase letters and digits".into());
    }
    if account.password.is_empty() {
        return Err("Choose a password".into());
    }
    let full_name: String = account
        .full_name
        .chars()
        .filter(|c| !c.is_control() && *c != ':' && *c != ',')
        .take(64)
        .collect();
    let mut child = crystal_sys::process::spawn(
        std::process::Command::new(admin)
            .args(["add-user", account.user, full_name.trim(), "1"])
            // crystal-admin refuses runs that pkexec did not start. The daemon is
            // already root, so it vouches for itself as uid 0.
            .env("PKEXEC_UID", "0")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped()),
    )
    .map_err(|error| format!("Cannot create the account: {error}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(account.password.as_bytes());
        let _ = stdin.write_all(b"\n");
    }
    let output = child
        .wait_with_output()
        .map_err(|error| format!("Cannot create the account: {error}"))?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if reason.is_empty() {
            "Cannot create the account".into()
        } else {
            reason.chars().take(200).collect()
        });
    }
    if let Some(face) = valid_face(account.face) {
        let _ = std::fs::create_dir_all(AVATAR_DIR);
        let target = Path::new(AVATAR_DIR).join(account.user);
        if std::fs::copy(&face, &target).is_ok() {
            let _ = crystal_sys::fs::set_mode(&target, 0o644);
        }
    }
    write_user_config(&account);
    if let Some(dir) = Path::new(MARKER).parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(MARKER, b"");
    Ok(())
}

/// A picture from the offered directory only (never a path the UI made up).
fn valid_face(face: &str) -> Option<PathBuf> {
    let name = Path::new(face).file_name()?;
    let path = Path::new(FACES_DIR).join(name);
    let meta = std::fs::metadata(&path).ok()?;
    (meta.is_file()
        && meta.len() <= MAX_FACE_BYTES
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("png")))
    .then_some(path)
}

/// The privacy choices and keyboard as the new person's Crystal settings.
fn write_user_config(account: &Account<'_>) {
    let Ok(user) = crystal_sys::users::by_name(account.user) else {
        return;
    };
    let mut config = crystal_config::Config::default();
    let on_off = |on: bool| if on { "on" } else { "off" }.to_owned();
    config
        .preferences
        .insert("location".into(), on_off(account.location));
    config
        .preferences
        .insert("weather".into(), on_off(account.weather));
    if valid_layout(account.layout) {
        config.keyboard_layout = account.layout.to_owned();
    }
    let Ok(json) = config.to_pretty_json() else {
        return;
    };
    let dir = Path::new(&user.home).join(".config/crystal");
    let path = dir.join("config.json");
    if path.exists() {
        return;
    }
    let config_dir = Path::new(&user.home).join(".config");
    if std::fs::create_dir_all(&dir).is_err() || std::fs::write(&path, json).is_err() {
        return;
    }
    for created in [&config_dir, &dir, &path] {
        let _ = crystal_sys::fs::chown(created, user.uid, user.gid);
    }
}

// ── UI side ─────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    Language,
    Keyboard,
    Network,
    TimeZone,
    Account,
    Privacy,
    Creating,
}

const STEPS: [Step; 6] = [
    Step::Language,
    Step::Keyboard,
    Step::Network,
    Step::TimeZone,
    Step::Account,
    Step::Privacy,
];

/// Account fields, in Tab order.
const NAME: usize = 0;
const USER: usize = 1;
const PASSWORD: usize = 2;
const CONFIRM: usize = 3;
const WIFI_PASSWORD: usize = 4;
/// Fields that mask their text until shown.
const SECRET: [usize; 3] = [PASSWORD, CONFIRM, WIFI_PASSWORD];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub ssid: String,
    pub signal: u8,
    pub secured: bool,
}

/// What the Wi-Fi worker found or did.
#[derive(Default)]
struct WifiResults {
    networks: Option<Vec<Network>>,
    joined: Option<Result<String, String>>,
}

pub struct Setup {
    pub step: Step,
    locales: Vec<String>,
    locale: usize,
    layouts: Vec<(String, String)>,
    layout: usize,
    zones: Vec<String>,
    zone: usize,
    networks: Vec<Network>,
    network: Option<usize>,
    wifi_status: Option<String>,
    wifi: Arc<Mutex<WifiResults>>,
    waker: Arc<crystal_sys::poll::Waker>,
    fields: [TextField; 5],
    focus: usize,
    faces: Vec<(PathBuf, Arc<Thumbnail>)>,
    face: Option<usize>,
    location: bool,
    weather: bool,
    error: Option<String>,
}

fn press(index: usize, point: Point) -> Msg {
    Msg::SetupPress(index, point)
}
fn press0(p: Point) -> Msg {
    press(0, p)
}
fn press1(p: Point) -> Msg {
    press(1, p)
}
fn press2(p: Point) -> Msg {
    press(2, p)
}
fn press3(p: Point) -> Msg {
    press(3, p)
}
fn press4(p: Point) -> Msg {
    press(4, p)
}
const PRESS: [fn(Point) -> Msg; 5] = [press0, press1, press2, press3, press4];

fn locales() -> Vec<String> {
    let listed = std::process::Command::new("localectl")
        .arg("list-locales")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .lines()
                .map(str::trim)
                .filter(|l| valid_locale(l) && l.ends_with("UTF-8"))
                .take(MAX_ROWS)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if listed.is_empty() {
        FALLBACK_LOCALES.iter().map(|l| (*l).to_owned()).collect()
    } else {
        listed
    }
}

fn zones() -> Vec<String> {
    let mut zones: Vec<String> = crystal_config::zone_table()
        .map(|table| {
            table
                .lines()
                .filter(|line| !line.starts_with('#'))
                .filter_map(|line| line.split('\t').nth(2))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    zones.sort();
    zones.dedup();
    zones.truncate(MAX_ROWS);
    if zones.is_empty() {
        zones.push("UTC".into());
    }
    zones
}

fn faces() -> Vec<(PathBuf, Arc<Thumbnail>)> {
    let Ok(entries) = std::fs::read_dir(FACES_DIR) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| valid_face(&p.to_string_lossy()).is_some())
        .collect();
    paths.sort();
    paths
        .into_iter()
        .take(MAX_FACES)
        .filter_map(|p| Some((p.clone(), Thumbnail::load_square_png(&p, 96).ok()?)))
        .collect()
}

/// `nmcli -t` output: `SSID:SIGNAL:SECURITY` with `\:` escapes.
pub fn parse_networks(text: &str) -> Vec<Network> {
    let mut networks: Vec<Network> = Vec::new();
    for line in text.lines() {
        let mut fields = Vec::new();
        let mut current = String::new();
        let mut chars = line.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => current.extend(chars.next()),
                ':' => fields.push(std::mem::take(&mut current)),
                c => current.push(c),
            }
        }
        fields.push(current);
        let [ssid, signal, security] = fields.as_slice() else {
            continue;
        };
        if ssid.is_empty() || networks.iter().any(|n| &n.ssid == ssid) {
            continue;
        }
        networks.push(Network {
            ssid: ssid.clone(),
            signal: signal.parse().unwrap_or(0),
            secured: !security.trim().is_empty() && security.trim() != "--",
        });
    }
    networks.sort_by_key(|n| std::cmp::Reverse(n.signal));
    networks.truncate(30);
    networks
}

impl Setup {
    pub fn new() -> std::io::Result<Self> {
        let locales = locales();
        let current_lang = std::env::var("LANG").unwrap_or_default();
        let locale = locales
            .iter()
            .position(|l| *l == current_lang)
            .or_else(|| locales.iter().position(|l| l == "en_US.UTF-8"))
            .unwrap_or(0);
        let catalog = crystal_config::XkbCatalog::load();
        let mut layouts: Vec<(String, String)> = catalog
            .layouts
            .iter()
            .take(MAX_ROWS)
            .map(|l| (l.code.clone(), l.description.clone()))
            .collect();
        if layouts.is_empty() {
            layouts.push(("us".into(), "English (US)".into()));
        }
        layouts.sort_by(|a, b| a.1.cmp(&b.1));
        let layout = layouts.iter().position(|l| l.0 == "us").unwrap_or(0);
        let zones = zones();
        let zone = crystal_config::timezone_name()
            .and_then(|current| zones.iter().position(|z| *z == current))
            .unwrap_or(0);
        Ok(Self {
            step: Step::Language,
            locales,
            locale,
            layouts,
            layout,
            zones,
            zone,
            networks: Vec::new(),
            network: None,
            wifi_status: None,
            wifi: Arc::new(Mutex::new(WifiResults::default())),
            waker: Arc::new(crystal_sys::poll::Waker::new()?),
            fields: [
                TextField::new(String::new()),
                TextField::new(String::new()),
                TextField::password(),
                TextField::password(),
                TextField::password(),
            ],
            focus: NAME,
            faces: faces(),
            face: None,
            location: false,
            weather: false,
            error: None,
        })
    }

    pub fn fd(&self) -> crystal_sys::fd::BorrowedFd<'_> {
        use crystal_sys::fd::AsFd;
        self.waker.as_fd()
    }

    /// Takes what the Wi-Fi worker found.
    pub fn collect(&mut self) -> Redraw {
        let _ = self.waker.drain();
        let Ok(mut results) = self.wifi.lock() else {
            return Redraw::None;
        };
        if let Some(networks) = results.networks.take() {
            self.networks = networks;
            self.network = None;
            if self.wifi_status.as_deref() == Some("Looking for networks…") {
                self.wifi_status = self
                    .networks
                    .is_empty()
                    .then(|| "No Wi-Fi networks found".to_owned());
            }
        }
        if let Some(joined) = results.joined.take() {
            self.wifi_status = Some(match joined {
                Ok(ssid) => format!("Connected to {ssid}"),
                Err(reason) => reason,
            });
        }
        Redraw::View
    }

    fn scan(&mut self) {
        self.wifi_status = Some("Looking for networks…".into());
        let (wifi, waker) = (Arc::clone(&self.wifi), Arc::clone(&self.waker));
        let _ = std::thread::Builder::new()
            .name("setup-wifi".into())
            .spawn(move || {
                let output = std::process::Command::new("nmcli")
                    .args([
                        "-t",
                        "-f",
                        "SSID,SIGNAL,SECURITY",
                        "device",
                        "wifi",
                        "list",
                        "--rescan",
                        "yes",
                    ])
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .output();
                let networks = output
                    .ok()
                    .filter(|o| o.status.success())
                    .map(|o| parse_networks(&String::from_utf8_lossy(&o.stdout)))
                    .unwrap_or_default();
                if let Ok(mut results) = wifi.lock() {
                    results.networks = Some(networks);
                }
                waker.wake();
            });
    }

    fn join(&mut self) {
        let Some(network) = self.network.and_then(|i| self.networks.get(i)).cloned() else {
            return;
        };
        let password = self.fields[WIFI_PASSWORD].take_secret();
        self.wifi_status = Some(format!("Connecting to {}…", network.ssid));
        let (wifi, waker) = (Arc::clone(&self.wifi), Arc::clone(&self.waker));
        let _ = std::thread::Builder::new()
            .name("setup-wifi".into())
            .spawn(move || {
                let mut command = std::process::Command::new("nmcli");
                command.args(["device", "wifi", "connect", &network.ssid]);
                if network.secured {
                    // `nmcli` reads the password from its arguments only;
                    // they are visible to this user's processes for the
                    // moment it runs, on a machine with no other account.
                    command.args(["password", password.as_str()]);
                }
                let result = command
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
                let joined = match result {
                    Ok(status) if status.success() => Ok(network.ssid),
                    _ => Err(format!("Could not connect to {}", network.ssid)),
                };
                if let Ok(mut results) = wifi.lock() {
                    results.joined = Some(joined);
                }
                waker.wake();
            });
    }

    fn set_focus(&mut self, index: usize) {
        self.focus = index;
        for (i, field) in self.fields.iter().enumerate() {
            field.set_focus(i == index);
        }
    }

    /// Handles a setup message from the UI; `send` reaches the daemon.
    pub fn update(&mut self, msg: &Msg, send: &mut dyn FnMut(&[&str])) -> Redraw {
        match msg {
            Msg::SetupPick(index) => {
                let index = *index;
                match self.step {
                    Step::Language => self.locale = index.min(self.locales.len() - 1),
                    Step::Keyboard => {
                        self.layout = index.min(self.layouts.len() - 1);
                        let code = self.layouts[self.layout].0.clone();
                        // The login screen types with it at once.
                        send(&["layout", &code]);
                    }
                    Step::TimeZone => self.zone = index.min(self.zones.len() - 1),
                    Step::Network => {
                        self.network = (index < self.networks.len()).then_some(index);
                        self.set_focus(WIFI_PASSWORD);
                    }
                    Step::Account => self.face = (index < self.faces.len()).then_some(index),
                    Step::Privacy | Step::Creating => {}
                }
            }
            Msg::SetupPrivacy(which) => match *which {
                "location" => self.location = !self.location,
                _ => self.weather = !self.weather,
            },
            Msg::SetupJoin => self.join(),
            Msg::SetupScan => self.scan(),
            Msg::SetupBack => {
                if let Some(index) = STEPS.iter().position(|s| *s == self.step)
                    && index > 0
                {
                    self.step = STEPS[index - 1];
                    self.error = None;
                }
            }
            Msg::SetupNext => self.next(send),
            Msg::SetupReveal(index) => {
                if let Some(field) = self.fields.get(*index) {
                    field.set_masked(!field.is_masked());
                }
            }
            Msg::SetupPress(index, point) => {
                self.set_focus(*index);
                return self.fields[*index]
                    .pointer(crystal_ui::widgets::EditorPointer::Press(*point), false);
            }
            _ => return Redraw::None,
        }
        Redraw::View
    }

    fn next(&mut self, send: &mut dyn FnMut(&[&str])) {
        self.error = None;
        match self.step {
            Step::Language => {
                let locale = self.locales[self.locale].clone();
                send(&["setup-locale", &locale]);
                self.step = Step::Keyboard;
            }
            Step::Keyboard => {
                let layout = self.layouts[self.layout].0.clone();
                send(&["setup-keyboard", &layout]);
                self.step = Step::Network;
                if self.networks.is_empty() {
                    self.scan();
                }
            }
            Step::Network => self.step = Step::TimeZone,
            Step::TimeZone => {
                let zone = self.zones[self.zone].clone();
                send(&["setup-timezone", &zone]);
                self.step = Step::Account;
                self.set_focus(NAME);
            }
            Step::Account => {
                let text = |field: &TextField| field.with_text(str::to_owned);
                let name = text(&self.fields[NAME]);
                let mut user = text(&self.fields[USER]);
                if user.is_empty() {
                    user = suggest_user(&name);
                }
                // Compared in place: no copy of either password is made.
                let password = &self.fields[PASSWORD];
                let empty = password.with_text(str::is_empty);
                let same = password
                    .with_text(|password| self.fields[CONFIRM].with_text(|c| c == password));
                self.error = if name.trim().is_empty() {
                    Some("Enter your name".into())
                } else if !valid_user(&user) {
                    Some("User names use lowercase letters, digits, - and _".into())
                } else if empty {
                    Some("Choose a password".into())
                } else if !same {
                    Some("The passwords do not match".into())
                } else {
                    None
                };
                if self.error.is_none() {
                    self.step = Step::Privacy;
                }
            }
            Step::Privacy => {
                let text = |field: &TextField| field.with_text(str::to_owned);
                let name = text(&self.fields[NAME]);
                let mut user = text(&self.fields[USER]);
                if user.is_empty() {
                    user = suggest_user(&name);
                }
                let password = self.fields[PASSWORD].take_secret();
                drop(self.fields[CONFIRM].take_secret());
                let face = self
                    .face
                    .and_then(|i| self.faces.get(i))
                    .map(|(p, _)| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let layout = self.layouts[self.layout].0.clone();
                let on = |b: bool| if b { "on" } else { "off" };
                send(&[
                    "setup-account",
                    &user,
                    name.trim(),
                    password.as_str(),
                    &face,
                    on(self.location),
                    on(self.weather),
                    &layout,
                ]);
                self.step = Step::Creating;
            }
            Step::Creating => {}
        }
    }

    /// The daemon could not make the account: back to the account step.
    pub fn failed(&mut self, reason: &str) {
        self.step = Step::Account;
        self.error = Some(reason.chars().take(200).collect());
        self.set_focus(PASSWORD);
    }

    pub fn key(
        &mut self,
        key: &KeyEvent,
        cx: &mut UpdateCx,
        send: &mut dyn FnMut(&[&str]),
    ) -> Redraw {
        match key.key {
            Key::Enter if self.step == Step::Network && self.network.is_some() => {
                self.join();
                Redraw::View
            }
            Key::Enter => self.update(&Msg::SetupNext, send),
            Key::Escape => self.update(&Msg::SetupBack, send),
            Key::Tab if self.step == Step::Account => {
                let next = if key.modifiers.shift {
                    (self.focus + 3) % 4
                } else {
                    (self.focus + 1) % 4
                };
                self.set_focus(next);
                Redraw::View
            }
            _ if matches!(self.step, Step::Account | Step::Network) => {
                self.fields[self.focus].key(key, cx).redraw()
            }
            _ => Redraw::None,
        }
    }

    pub fn paste(&mut self, text: &str) -> Redraw {
        self.fields[self.focus].paste(text).redraw()
    }

    fn list(&self, rows: Vec<(String, bool)>) -> Node<Msg> {
        let items = rows
            .into_iter()
            .enumerate()
            .map(|(index, (label, selected))| {
                Node::panel_box(
                    PanelBox::new(Node::label(
                        Label::new(label).with_style(TextStyle::body().with_ellipsis(true)),
                    ))
                    .pressable(PressStyle::Selection)
                    .selected(selected)
                    .with_radii(Radii::uniform(8.0))
                    .with_padding(Insets::xy(10.0, 7.0)),
                )
                .fill_width()
                .key(format!("row-{index}"))
                .on_click(Msg::SetupPick(index))
            })
            .collect();
        let mut scroll = Node::scroll(Scroll::vertical(
            Node::column(Column::new(items).with_gap(2.0)).fill_width(),
        ))
        .fill_width();
        scroll.layout.max_height = Some(260.0);
        scroll
    }

    fn field(&self, index: usize, label: &str) -> Node<Msg> {
        let field = &self.fields[index];
        let input = field
            .node(PRESS[index], PRESS[index], Msg::Noop, Msg::Noop)
            .glass(WidgetGlass::None)
            .fill_height();
        let input = if SECRET.contains(&index) {
            reveal_field(input, !field.is_masked(), Msg::SetupReveal(index))
        } else {
            input
        };
        prompt_field(label, input, self.focus == index).fill_width()
    }

    pub fn view(&self) -> Node<Msg> {
        let (title, subtitle) = match self.step {
            Step::Language => ("Welcome", "Choose your language."),
            Step::Keyboard => ("Keyboard", "Choose the layout your keyboard has."),
            Step::Network => ("Wi-Fi", "Connect to a network now, or later."),
            Step::TimeZone => ("Time zone", "Where are you?"),
            Step::Account => ("Your account", "You will be this computer's administrator."),
            Step::Privacy => (
                "Privacy",
                "Crystal sends nothing unless you turn it on here.",
            ),
            Step::Creating => ("Setting up", "Creating your account…"),
        };
        let mut rows = vec![
            Node::label(
                Label::new(title).with_style(
                    TextStyle::title()
                        .with_size(22.0)
                        .with_weight(FontWeight::Semibold)
                        .with_align(TextAlign::Center),
                ),
            )
            .fill_width(),
            Node::label(
                Label::new(subtitle)
                    .with_style(TextStyle::body().with_align(TextAlign::Center))
                    .secondary(),
            )
            .fill_width(),
        ];
        match self.step {
            Step::Language => rows.push(
                self.list(
                    self.locales
                        .iter()
                        .enumerate()
                        .map(|(i, l)| (l.clone(), i == self.locale))
                        .collect(),
                ),
            ),
            Step::Keyboard => rows.push(
                self.list(
                    self.layouts
                        .iter()
                        .enumerate()
                        .map(|(i, (_, d))| (d.clone(), i == self.layout))
                        .collect(),
                ),
            ),
            Step::TimeZone => rows.push(
                self.list(
                    self.zones
                        .iter()
                        .enumerate()
                        .map(|(i, z)| (z.replace('_', " "), i == self.zone))
                        .collect(),
                ),
            ),
            Step::Network => {
                rows.push(
                    self.list(
                        self.networks
                            .iter()
                            .enumerate()
                            .map(|(i, n)| {
                                let lock = if n.secured { " · secured" } else { "" };
                                (
                                    format!("{} · {}%{lock}", n.ssid, n.signal),
                                    Some(i) == self.network,
                                )
                            })
                            .collect(),
                    ),
                );
                if let Some(network) = self.network.and_then(|i| self.networks.get(i)) {
                    if network.secured {
                        rows.push(self.field(WIFI_PASSWORD, "Wi-Fi password"));
                    }
                    rows.push(Node::button(
                        Button::new("Connect").primary().on_click(Msg::SetupJoin),
                    ));
                }
                rows.push(Node::button(
                    Button::new("Look again").on_click(Msg::SetupScan),
                ));
                if let Some(status) = &self.wifi_status {
                    rows.push(Node::label(Label::new(status.as_str()).secondary()));
                }
            }
            Step::Account => {
                rows.push(self.field(NAME, "Full name"));
                let suggested = suggest_user(&self.fields[NAME].with_text(str::to_owned));
                let label = if suggested.is_empty() {
                    "User name".to_owned()
                } else {
                    format!("User name (empty for “{suggested}”)")
                };
                rows.push(self.field(USER, &label));
                rows.push(self.field(PASSWORD, "Password"));
                rows.push(self.field(CONFIRM, "Confirm password"));
                if !self.faces.is_empty() {
                    let faces = self
                        .faces
                        .iter()
                        .enumerate()
                        .map(|(i, (_, thumb))| {
                            let image = Node::avatar(
                                Avatar::new("?", 40.0).with_image(Some(Arc::clone(thumb))),
                            );
                            Node::panel_box(
                                PanelBox::new(image)
                                    .pressable(PressStyle::Selection)
                                    .selected(self.face == Some(i))
                                    .with_radii(Radii::uniform(24.0))
                                    .with_padding(Insets::all(3.0)),
                            )
                            .on_click(Msg::SetupPick(i))
                        })
                        .collect();
                    rows.push(Node::label(Label::new("Picture").secondary()));
                    rows.push(
                        Node::row(Row::new(faces).with_gap(6.0).with_justify(Justify::Center))
                            .fill_width(),
                    );
                }
            }
            Step::Privacy => {
                let toggle = |label: &str, on: bool, key: &'static str| {
                    Node::row(
                        Row::new(vec![
                            Node::label(Label::new(label).wrap(Some(3))).grow(1.0),
                            Node::button(
                                if on {
                                    Button::new("On").primary()
                                } else {
                                    Button::new("Off")
                                }
                                .on_click(Msg::SetupPrivacy(key)),
                            ),
                        ])
                        .with_gap(10.0)
                        .with_align(Align::Center),
                    )
                    .fill_width()
                };
                rows.push(toggle(
                    "Location services: apps may ask where this computer is, and Night Light follows sunset.",
                    self.location,
                    "location",
                ));
                rows.push(toggle(
                    "Weather: Today shows it, sending your rough location to Open-Meteo.",
                    self.weather,
                    "weather",
                ));
            }
            Step::Creating => {}
        }
        if let Some(error) = &self.error {
            rows.push(Node::label(
                Label::new(error.as_str())
                    .with_color(ColorToken::Error)
                    .wrap(Some(3)),
            ));
        }
        if self.step != Step::Creating {
            let index = STEPS.iter().position(|s| *s == self.step).unwrap_or(0);
            let mut buttons = Vec::new();
            if index > 0 {
                buttons.push(Node::button(Button::new("Back").on_click(Msg::SetupBack)));
            }
            buttons.push(Node::label(
                Label::new(format!("{} of {}", index + 1, STEPS.len()))
                    .with_style(TextStyle::caption())
                    .muted(),
            ));
            let next = match self.step {
                Step::Network => "Skip or continue",
                Step::Privacy => "Finish",
                _ => "Next",
            };
            buttons.push(Node::button(
                Button::new(next).primary().on_click(Msg::SetupNext),
            ));
            rows.push(
                Node::row(
                    Row::new(buttons)
                        .with_gap(10.0)
                        .with_align(Align::Center)
                        .with_justify(Justify::End),
                )
                .fill_width(),
            );
        }
        let head = Node::icon(
            Icon::new(IconName::Quartz)
                .with_size(28.0)
                .with_color(ColorToken::Accent),
        );
        rows.insert(0, head);
        Node::panel_box(
            PanelBox::new(Node::column(
                Column::new(rows).with_gap(12.0).with_align(Align::Center),
            ))
            .with_glass(WidgetGlass::Glass { floating: true })
            .with_radii(Radii::uniform(20.0))
            .with_padding(Insets::all(24.0)),
        )
        .width_px(CARD_WIDTH)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_names_and_suggestions() {
        assert!(valid_user("ada") && valid_user("_x-1"));
        assert!(!valid_user("Ada") && !valid_user("1ada") && !valid_user(""));
        assert_eq!(suggest_user("Ada Lovelace"), "ada");
        assert_eq!(suggest_user("Élodie"), "lodie");
        assert_eq!(suggest_user("42 Wallaby"), "");
    }

    #[test]
    fn parses_nmcli_and_refuses_bad_input() {
        let networks = parse_networks("Home\\:Net:80:WPA2\nCafe:40:\nHome\\:Net:20:WPA2\n:90:\n");
        assert_eq!(
            networks,
            vec![
                Network {
                    ssid: "Home:Net".into(),
                    signal: 80,
                    secured: true
                },
                Network {
                    ssid: "Cafe".into(),
                    signal: 40,
                    secured: false
                },
            ]
        );
        assert!(valid_locale("en_US.UTF-8") && !valid_locale("x;rm"));
        assert!(valid_layout("us") && !valid_layout("us,de"));
        assert!(!valid_zone("../etc/passwd"));
        assert!(valid_face("../../etc/shadow").is_none());
        assert!(apply(&["setup-locale", "a b"], Path::new("/nonexistent")).is_none());
    }
}
