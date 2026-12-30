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
//! (the checks Refract's Users page uses). The UI scans for Wi-Fi with
//! `nmcli`, which NetworkManager allows for the active seat; the daemon
//! joins the network, since saving a connection every account shares
//! (`settings.modify.system`) needs an administrator.

use crate::ui::Msg;
use crystal_sys::fd::AsFd;
use crystal_sys::poll::PollFd;
use crystal_ui::dbus::{Bus, BusKind, Value};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Insets, Radii};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Justify, PanelBox, PressStyle, Row, Scroll};
use crystal_ui::text::{FontWeight, TextAlign, TextStyle};
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Avatar, Button, EditorPointer, Icon, Label, TextField, Thumbnail, prompt_field, reveal_field,
};
use crystal_ui::{Redraw, UpdateCx};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Written by the daemon once the first account exists.
pub const MARKER: &str = "/var/lib/crystal-greeter/setup-done";
/// Crystal Linux recovery key / optional TPM2 + PIN setup script.
pub const SECURE_SETUP: &str = "/usr/bin/crystal-secure-setup";
/// How long `crystal-secure-setup` may run before the daemon terminates it.
pub const SECURE_DEADLINE: Duration = Duration::from_secs(60);
/// Pictures offered for the first account.
const FACES_DIR: &str = "/usr/share/pixmaps/faces";
const AVATAR_DIR: &str = "/var/lib/AccountsService/icons";
const MAX_FACES: usize = 12;
const MAX_FACE_BYTES: u64 = 4 * 1024 * 1024;
/// Rows offered in a list step.
const MAX_ROWS: usize = 600;
/// A list row's height and the gap between rows, so the selected row can
/// be scrolled into view.
const ROW_HEIGHT: f32 = 34.0;
const ROW_GAP: f32 = 2.0;
/// Rows Page Up and Page Down move by.
const PAGE_ROWS: usize = 7;
/// How long a Wi-Fi scan and a connection may take before `nmcli` is
/// stopped.
const SCAN_DEADLINE: Duration = Duration::from_secs(30);
pub const JOIN_DEADLINE: Duration = Duration::from_secs(60);
/// Most output read from a helper.
const MAX_OUTPUT: usize = 256 * 1024;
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

/// Whether Crystal Linux's `crystal-secure-setup` helper is installed.
pub fn secure_setup_available() -> bool {
    Path::new(SECURE_SETUP).is_file()
}

/// Starts `/usr/bin/crystal-secure-setup` (run by the daemon, as root) to
/// enroll a LUKS recovery key and optionally TPM2 + PIN. When `pin` is
/// non-empty, passes `--pin` and supplies the PIN via `NEWPIN` (never argv).
pub fn spawn_secure_setup(pin: &str) -> std::io::Result<std::process::Child> {
    if !secure_setup_available() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "crystal-secure-setup is not installed",
        ));
    }
    if pin.len() > 64 || pin.contains(['\n', '\0']) || (!pin.is_empty() && pin.len() < 4) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "PIN must be 4–64 characters",
        ));
    }
    let mut command = Command::new(SECURE_SETUP);
    if !pin.is_empty() {
        command.arg("--pin").env("NEWPIN", pin);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crystal_sys::process::spawn(&mut command)
}

/// Extracts the generated recovery key (if newly enrolled) and whether
/// `TPM2 + PIN` was enrolled from `crystal-secure-setup` output.
pub fn parse_secure_setup_output(stdout: &str) -> (Option<String>, bool) {
    let mut recovery_key = None;
    let mut pin_enrolled = false;
    for line in stdout.lines().map(str::trim) {
        if line.contains("TPM2 + PIN enrolled") {
            pin_enrolled = true;
            continue;
        }
        // `systemd-cryptenroll --recovery-key` prints 8 groups of 8 lowercase
        // letters/digits joined by hyphens (or similar hyphenated key tokens).
        if recovery_key.is_none()
            && line.len() >= 20
            && line.matches('-').count() >= 3
            && line
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            recovery_key = Some(line.to_owned());
        }
    }
    (recovery_key, pin_enrolled)
}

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

fn system_call(
    destination: &str,
    path: &str,
    interface: &str,
    member: &str,
    args: &[Value],
) -> bool {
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
        return false;
    }
    true
}

/// Applies one setup message from the login screen (root). Returns the
/// reply to send back, if any.
pub fn apply(message: &[&str], admin: &Path) -> Option<Vec<String>> {
    match message {
        ["setup-locale", locale] if valid_locale(locale) => {
            if !system_call(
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
            ) {
                // Non-systemd fallback: write /etc/locale.conf directly as root.
                let body = format!("LANG={locale}\n");
                if let Err(err) = crystal_sys::fs::write_atomic(
                    Path::new("/etc/locale.conf"),
                    body.as_bytes(),
                    Some(0o644),
                ) {
                    eprintln!("crystal-greeter: setup write /etc/locale.conf: {err}");
                }
            }
            None
        }
        ["setup-keyboard", layout] if valid_layout(layout) => {
            if !system_call(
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
            ) {
                // Non-systemd fallback: write /etc/vconsole.conf directly as root.
                let body = format!("KEYMAP={layout}\n");
                if let Err(err) = crystal_sys::fs::write_atomic(
                    Path::new("/etc/vconsole.conf"),
                    body.as_bytes(),
                    Some(0o644),
                ) {
                    eprintln!("crystal-greeter: setup write /etc/vconsole.conf: {err}");
                }
            }
            None
        }
        ["setup-timezone", zone] if valid_zone(zone) => {
            if let Err(error) =
                crystal_ui::dbus::system::set_timezone_unattended(zone, Duration::from_secs(5))
            {
                eprintln!("crystal-greeter: setup SetTimezone: {error}");
                // Non-systemd fallback: point /etc/localtime at the zoneinfo file.
                let target = Path::new("/usr/share/zoneinfo").join(zone);
                let tmp = Path::new("/etc/.localtime.crystal");
                let _ = std::fs::remove_file(tmp);
                if crystal_sys::fs::symlink(&target, tmp).is_ok() {
                    let _ = std::fs::rename(tmp, "/etc/localtime");
                }
                if Path::new("/etc/timezone").exists() {
                    let _ = crystal_sys::fs::write_atomic(
                        Path::new("/etc/timezone"),
                        format!("{zone}\n").as_bytes(),
                        Some(0o644),
                    );
                }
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
    Security,
    Creating,
}

const BASE_STEPS: &[Step] = &[
    Step::Language,
    Step::Keyboard,
    Step::Network,
    Step::TimeZone,
    Step::Account,
    Step::Privacy,
];

const CRYSTAL_STEPS: &[Step] = &[
    Step::Language,
    Step::Keyboard,
    Step::Network,
    Step::TimeZone,
    Step::Account,
    Step::Privacy,
    Step::Security,
];

/// Account, Wi-Fi, and Security fields, in Tab order.
const NAME: usize = 0;
const USER: usize = 1;
const PASSWORD: usize = 2;
const CONFIRM: usize = 3;
const WIFI_PASSWORD: usize = 4;
const SECURE_PIN: usize = 5;
const SECURE_PIN_CONFIRM: usize = 6;
/// Fields that mask their text until shown.
const SECRET: [usize; 5] = [
    PASSWORD,
    CONFIRM,
    WIFI_PASSWORD,
    SECURE_PIN,
    SECURE_PIN_CONFIRM,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    pub ssid: String,
    pub signal: u8,
    pub secured: bool,
}

/// What the background workers found or did.
#[derive(Default)]
struct WifiResults {
    networks: Option<Vec<Network>>,
    /// `localectl list-locales`, read off the UI thread.
    locales: Option<Vec<String>>,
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
    /// A scan or connection is running; only one runs at a time.
    wifi_busy: bool,
    wifi: Arc<Mutex<WifiResults>>,
    waker: Arc<crystal_sys::poll::Waker>,
    fields: [TextField; 7],
    focus: usize,
    faces: Vec<(PathBuf, Arc<Thumbnail>)>,
    face: Option<usize>,
    location: bool,
    weather: bool,
    secure_available: bool,
    secure_pin_enabled: bool,
    secure_busy: bool,
    secure_done: bool,
    secure_key: Option<String>,
    secure_status: Option<String>,
    error: Option<String>,
}

const POINTER: [fn(EditorPointer) -> Msg; 7] = [
    |e| Msg::SetupPointer(0, e),
    |e| Msg::SetupPointer(1, e),
    |e| Msg::SetupPointer(2, e),
    |e| Msg::SetupPointer(3, e),
    |e| Msg::SetupPointer(4, e),
    |e| Msg::SetupPointer(5, e),
    |e| Msg::SetupPointer(6, e),
];

fn fallback_locales() -> Vec<String> {
    FALLBACK_LOCALES.iter().map(|l| (*l).to_owned()).collect()
}

/// The installed UTF-8 locales, read directly without systemd: POSIX
/// `locale -a` first, then uncommented entries in `/etc/locale.gen`, then
/// the built-in fallback list. Run on a worker thread.
fn installed_locales() -> Vec<String> {
    let mut locale_cmd = Command::new("locale");
    locale_cmd.arg("-a");
    let listed = run_until(&mut locale_cmd, None, SCAN_DEADLINE)
        .filter(|(status, _)| status.success())
        .map(|(_, stdout)| parse_utf8_locales(&String::from_utf8_lossy(&stdout)))
        .unwrap_or_default();
    if !listed.is_empty() {
        return listed;
    }
    if let Ok(text) = std::fs::read_to_string("/etc/locale.gen") {
        let from_gen = parse_locale_gen(&text);
        if !from_gen.is_empty() {
            return from_gen;
        }
    }
    fallback_locales()
}

fn parse_locale_gen(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(token) = line.split_whitespace().next() else {
            continue;
        };
        let normalized = if let Some(prefix) = token.strip_suffix(".utf8") {
            format!("{prefix}.UTF-8")
        } else {
            token.to_owned()
        };
        if valid_locale(&normalized) && normalized.ends_with(".UTF-8") && !out.contains(&normalized)
        {
            out.push(normalized);
            if out.len() >= MAX_ROWS {
                break;
            }
        }
    }
    out
}

fn parse_utf8_locales(stdout: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in stdout.lines().map(str::trim) {
        let normalized = if let Some(prefix) = raw.strip_suffix(".utf8") {
            format!("{prefix}.UTF-8")
        } else {
            raw.to_owned()
        };
        if valid_locale(&normalized) && normalized.ends_with(".UTF-8") && !out.contains(&normalized)
        {
            out.push(normalized);
            if out.len() >= MAX_ROWS {
                break;
            }
        }
    }
    out
}

/// Runs `command` with `input` on its standard input (zeroed after it is
/// written, as it may be a password), and returns how it exited and what
/// it printed (at most [`MAX_OUTPUT`]). A command still running at
/// `deadline` is killed: `None`. Its child is always reaped.
fn run_until(
    command: &mut Command,
    input: Option<&mut [u8]>,
    deadline: Duration,
) -> Option<(ExitStatus, Vec<u8>)> {
    command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let deadline = Instant::now() + deadline;
    let mut child = crystal_sys::process::spawn(command).ok()?;
    if let Some(input) = input {
        // A few bytes: the pipe takes them without waiting on the reader.
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(input);
        }
        crystal_sys::secret::zeroize(input);
    }
    let finished = (|| {
        let exit = crystal_sys::process::exit_notifier(&child).ok()?;
        let mut stdout = child.stdout.take()?;
        let mut output = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut open = true;
        loop {
            if !open && !matches!(child.try_wait(), Ok(None)) {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return None;
            }
            let (out_ready, _) = {
                let mut fds = vec![PollFd::readable(exit.as_fd())];
                if open {
                    fds.push(PollFd::readable(stdout.as_fd()));
                }
                crystal_sys::poll::wait(&mut fds, Some(remaining)).ok()?;
                (fds.get(1).is_some_and(PollFd::is_ready), fds[0].is_ready())
            };
            if out_ready {
                match stdout.read(&mut chunk) {
                    Ok(0) | Err(_) => open = false,
                    Ok(n) => {
                        if output.len() + n > MAX_OUTPUT {
                            open = false;
                        } else {
                            output.extend_from_slice(&chunk[..n]);
                        }
                    }
                }
            }
        }
        Some(output)
    })();
    match finished {
        Some(output) => child.wait().ok().map(|status| (status, output)),
        None => {
            let _ = child.kill();
            let _ = child.wait();
            None
        }
    }
}

/// Starts `nmcli` joining `ssid` (run by the daemon, as root). The
/// password goes to standard input (`--ask`), never into `nmcli`'s
/// arguments (`/proc/<pid>/cmdline`); an empty one means an open network.
pub fn spawn_join(ssid: &str, password: &str) -> std::io::Result<std::process::Child> {
    if !valid_ssid(ssid) || password.len() > 64 || password.contains(['\n', '\0']) {
        return Err(std::io::Error::other("not a network"));
    }
    let mut command = Command::new("nmcli");
    command.args(["--ask", "--wait", "45", "device", "wifi", "connect"]);
    command.arg(ssid);
    command
        .stdin(if password.is_empty() {
            Stdio::null()
        } else {
            Stdio::piped()
        })
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = crystal_sys::process::spawn(&mut command)?;
    if let Some(mut stdin) = child.stdin.take() {
        let mut input = Vec::with_capacity(password.len() + 1);
        input.extend_from_slice(password.as_bytes());
        input.push(b'\n');
        // A few bytes: the pipe takes them without waiting on the reader.
        let _ = stdin.write_all(&input);
        crystal_sys::secret::zeroize(&mut input);
    }
    Ok(child)
}

/// An SSID is at most 32 bytes.
fn valid_ssid(ssid: &str) -> bool {
    !ssid.is_empty() && ssid.len() <= 32 && !ssid.contains(['\n', '\0'])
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
        // The installed list replaces this when its worker is done.
        let locales = fallback_locales();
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
        let wifi = Arc::new(Mutex::new(WifiResults::default()));
        let waker = Arc::new(crystal_sys::poll::Waker::new()?);
        {
            let (wifi, waker) = (Arc::clone(&wifi), Arc::clone(&waker));
            let _ = std::thread::Builder::new()
                .name("setup-locales".into())
                .spawn(move || {
                    let listed = installed_locales();
                    if let Ok(mut results) = wifi.lock() {
                        results.locales = Some(listed);
                    }
                    waker.wake();
                });
        }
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
            wifi_busy: false,
            wifi,
            waker,
            fields: [
                TextField::new(String::new()),
                TextField::new(String::new()),
                TextField::password(),
                TextField::password(),
                TextField::password(),
                TextField::password(),
                TextField::password(),
            ],
            focus: NAME,
            faces: faces(),
            face: None,
            location: false,
            weather: false,
            secure_available: secure_setup_available(),
            secure_pin_enabled: false,
            secure_busy: false,
            secure_done: false,
            secure_key: None,
            secure_status: None,
            error: None,
        })
    }

    fn steps(&self) -> &'static [Step] {
        if self.secure_available {
            CRYSTAL_STEPS
        } else {
            BASE_STEPS
        }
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
        if let Some(locales) = results.locales.take() {
            // The language picked meanwhile stays picked.
            let chosen = self.locales.get(self.locale).cloned();
            self.locales = locales;
            self.locale = chosen
                .and_then(|chosen| self.locales.iter().position(|l| *l == chosen))
                .or_else(|| self.locales.iter().position(|l| l == "en_US.UTF-8"))
                .unwrap_or(0);
        }
        if let Some(networks) = results.networks.take() {
            self.wifi_busy = false;
            // The network chosen (maybe with its password half typed)
            // stays chosen if the scan still sees it.
            let chosen = self
                .network
                .and_then(|i| self.networks.get(i))
                .map(|n| n.ssid.clone());
            self.networks = networks;
            self.network =
                chosen.and_then(|ssid| self.networks.iter().position(|n| n.ssid == ssid));
            if self.wifi_status.as_deref() == Some("Looking for networks…") {
                self.wifi_status = self
                    .networks
                    .is_empty()
                    .then(|| "No Wi-Fi networks found".to_owned());
            }
        }
        Redraw::View
    }

    /// The daemon's answer to a join: `Ok(ssid)` or `Err(reason)`.
    pub fn joined(&mut self, joined: Result<&str, &str>) {
        self.wifi_busy = false;
        self.wifi_status = Some(match joined {
            Ok(ssid) => format!("Connected to {ssid}"),
            Err(reason) => reason.chars().take(200).collect(),
        });
    }

    /// The daemon's answer to `crystal-secure-setup`: `Ok((key, pin_enrolled))`
    /// or `Err(reason)`.
    pub fn secure_finished(&mut self, result: Result<(&str, bool), &str>) {
        self.secure_busy = false;
        match result {
            Ok((key, pin_enrolled)) => {
                self.secure_done = true;
                self.secure_key = (!key.is_empty()).then(|| key.to_owned());
                self.error = None;
                self.secure_status = Some(match (self.secure_key.is_some(), pin_enrolled) {
                    (true, true) => "Recovery key and TPM2 + PIN enrolled.".into(),
                    (true, false) => "Recovery key enrolled.".into(),
                    (false, true) => {
                        "A recovery key was already enrolled; TPM2 + PIN is now enabled.".into()
                    }
                    (false, false) => "A recovery key is already enrolled.".into(),
                });
            }
            Err(reason) => {
                self.error = Some(reason.chars().take(200).collect());
                self.secure_status = None;
            }
        }
    }

    fn run_secure_setup(&mut self, send: &mut dyn FnMut(&[&str])) {
        if self.secure_busy || self.secure_done {
            return;
        }
        self.error = None;
        let pin = if self.secure_pin_enabled {
            let pin_field = &self.fields[SECURE_PIN];
            let len = pin_field.with_text(str::len);
            let same =
                pin_field.with_text(|p| self.fields[SECURE_PIN_CONFIRM].with_text(|c| c == p));
            if len < 4 {
                self.error = Some("Choose a boot PIN of at least 4 characters".into());
                return;
            }
            if !same {
                self.error = Some("The boot PINs do not match".into());
                return;
            }
            let pin = self.fields[SECURE_PIN].take_secret();
            drop(self.fields[SECURE_PIN_CONFIRM].take_secret());
            pin
        } else {
            crystal_sys::secret::SecretString::new(String::new())
        };
        self.secure_busy = true;
        self.secure_status = Some("Setting up disk recovery key…".into());
        send(&["setup-secure", pin.as_str()]);
    }

    /// Whether a Wi-Fi worker may start now; says so when one runs.
    fn wifi_free(&mut self) -> bool {
        if self.wifi_busy {
            return false;
        }
        self.wifi_busy = true;
        true
    }

    fn scan(&mut self) {
        if !self.wifi_free() {
            return;
        }
        self.wifi_status = Some("Looking for networks…".into());
        let (wifi, waker) = (Arc::clone(&self.wifi), Arc::clone(&self.waker));
        let started = std::thread::Builder::new()
            .name("setup-wifi".into())
            .spawn(move || {
                let mut command = Command::new("nmcli");
                command.args([
                    "-t",
                    "-f",
                    "SSID,SIGNAL,SECURITY",
                    "device",
                    "wifi",
                    "list",
                    "--rescan",
                    "yes",
                ]);
                let networks = run_until(&mut command, None, SCAN_DEADLINE)
                    .filter(|(status, _)| status.success())
                    .map(|(_, stdout)| parse_networks(&String::from_utf8_lossy(&stdout)))
                    .unwrap_or_default();
                if let Ok(mut results) = wifi.lock() {
                    results.networks = Some(networks);
                }
                waker.wake();
            });
        if started.is_err() {
            self.wifi_busy = false;
            self.wifi_status = None;
        }
    }

    /// Asks the daemon to join the chosen network; its answer comes back
    /// as [`Setup::joined`].
    fn join(&mut self, send: &mut dyn FnMut(&[&str])) {
        let Some(network) = self.network.and_then(|i| self.networks.get(i)).cloned() else {
            return;
        };
        if !self.wifi_free() {
            self.wifi_status = Some("Wait a moment, then try again.".into());
            return;
        }
        let password = self.fields[WIFI_PASSWORD].take_secret();
        let password = if network.secured {
            password.as_str()
        } else {
            ""
        };
        self.wifi_status = Some(format!("Connecting to {}…", network.ssid));
        send(&["setup-wifi", &network.ssid, password]);
    }

    /// Rows in the current step's list, and the selected one.
    fn list_position(&self) -> Option<(usize, Option<usize>)> {
        match self.step {
            Step::Language => Some((self.locales.len(), Some(self.locale))),
            Step::Keyboard => Some((self.layouts.len(), Some(self.layout))),
            Step::TimeZone => Some((self.zones.len(), Some(self.zone))),
            Step::Network => Some((self.networks.len(), self.network)),
            _ => None,
        }
    }

    /// Moves the list selection for Up, Down, Page Up, Page Down, Home, and
    /// End; `None` for other keys or steps with no list.
    fn list_key(&mut self, key: Key, send: &mut dyn FnMut(&[&str])) -> Option<Redraw> {
        let (len, selected) = self.list_position()?;
        if len == 0 {
            return None;
        }
        let last = len - 1;
        let next = match (key, selected) {
            (Key::Up | Key::PageUp | Key::Down | Key::PageDown | Key::Home, None) => 0,
            (Key::End, _) => last,
            (Key::Home, _) => 0,
            (Key::Up, Some(i)) => i.saturating_sub(1),
            (Key::PageUp, Some(i)) => i.saturating_sub(PAGE_ROWS),
            (Key::Down, Some(i)) => (i + 1).min(last),
            (Key::PageDown, Some(i)) => (i + PAGE_ROWS).min(last),
            _ => return None,
        };
        if selected == Some(next) {
            return Some(Redraw::None);
        }
        Some(self.update(&Msg::SetupPick(next), send))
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
                    Step::Privacy | Step::Security | Step::Creating => {}
                }
            }
            Msg::SetupPrivacy(which) => match *which {
                "location" => self.location = !self.location,
                _ => self.weather = !self.weather,
            },
            Msg::SetupSecurePin => {
                if !self.secure_busy && !self.secure_done {
                    self.secure_pin_enabled = !self.secure_pin_enabled;
                    self.error = None;
                    if self.secure_pin_enabled {
                        self.set_focus(SECURE_PIN);
                    }
                }
            }
            Msg::SetupRunSecure => self.run_secure_setup(send),
            Msg::SetupJoin => self.join(send),
            Msg::SetupScan => self.scan(),
            Msg::SetupBack => {
                let steps = self.steps();
                if let Some(index) = steps.iter().position(|s| *s == self.step)
                    && index > 0
                {
                    self.step = steps[index - 1];
                    self.error = None;
                }
            }
            Msg::SetupNext => self.next(send),
            Msg::SetupReveal(index) => {
                if let Some(field) = self.fields.get(*index) {
                    field.set_masked(!field.is_masked());
                }
            }
            Msg::SetupPointer(index, event) => {
                self.set_focus(*index);
                return self.fields[*index].pointer(*event, false);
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
                if self.secure_available {
                    self.step = Step::Security;
                } else {
                    self.finish_account(send);
                }
            }
            Step::Security => {
                if !self.secure_busy {
                    self.finish_account(send);
                }
            }
            Step::Creating => {}
        }
    }

    fn finish_account(&mut self, send: &mut dyn FnMut(&[&str])) {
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
        if let Some(redraw) = self.list_key(key.key, send) {
            return redraw;
        }
        match key.key {
            Key::Enter if self.step == Step::Network && self.network.is_some() => {
                self.join(send);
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
            Key::Tab if self.step == Step::Security && self.secure_pin_enabled => {
                let next = if self.focus == SECURE_PIN {
                    SECURE_PIN_CONFIRM
                } else {
                    SECURE_PIN
                };
                self.set_focus(next);
                Redraw::View
            }
            _ if matches!(self.step, Step::Account | Step::Network | Step::Security) => {
                self.fields[self.focus].key(key, cx).redraw()
            }
            _ => Redraw::None,
        }
    }

    pub fn paste(&mut self, text: &str) -> Redraw {
        self.fields[self.focus].paste(text).redraw()
    }

    fn list(&self, rows: Vec<(String, bool)>) -> Node<Msg> {
        // The selected row stays in view as the keyboard moves it.
        let row_height = ROW_HEIGHT * crystal_ui::text::control_scale();
        let reveal = rows
            .iter()
            .position(|(_, selected)| *selected)
            .map(|index| {
                let top = index as f32 * (row_height + ROW_GAP);
                (top, top + row_height)
            });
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
                .height_px(row_height)
                .key(format!("row-{index}"))
                .on_click(Msg::SetupPick(index))
            })
            .collect();
        let mut scroll = Node::scroll(
            Scroll::vertical(Column::new(items).with_gap(ROW_GAP).node().fill_width())
                .with_reveal(reveal),
        )
        .fill_width();
        scroll.layout.max_height = Some(260.0);
        scroll
    }

    fn field(&self, index: usize, label: &str) -> Node<Msg> {
        let field = &self.fields[index];
        let input = field
            .node_with(POINTER[index])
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
            Step::Security => (
                "Disk security",
                "Enroll a recovery key for your encrypted disk and optionally require a boot PIN.",
            ),
            Step::Creating => ("Setting up", "Creating your account…"),
        };
        let mut rows = vec![
            Node::label(
                Label::new(title).with_style(
                    TextStyle::heading()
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
                        Row::new(faces)
                            .with_gap(6.0)
                            .with_justify(Justify::Center)
                            .node()
                            .fill_width(),
                    );
                }
            }
            Step::Privacy => {
                let toggle = |label: &str, on: bool, key: &'static str| {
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
                    .with_align(Align::Center)
                    .node()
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
            Step::Security => {
                if !self.secure_done {
                    rows.push(
                        Row::new(vec![
                            Node::label(
                                Label::new(
                                    "Require a PIN at boot (TPM2 + PIN): protects a powered-off machine if stolen.",
                                )
                                .wrap(Some(3)),
                            )
                            .grow(1.0),
                            Node::button(
                                if self.secure_pin_enabled {
                                    Button::new("On").primary()
                                } else {
                                    Button::new("Off")
                                }
                                .disabled(self.secure_busy)
                                .on_click(Msg::SetupSecurePin),
                            ),
                        ])
                        .with_gap(10.0)
                        .with_align(Align::Center)
                        .node()
                        .fill_width(),
                    );
                    if self.secure_pin_enabled {
                        rows.push(self.field(SECURE_PIN, "Boot PIN"));
                        rows.push(self.field(SECURE_PIN_CONFIRM, "Confirm boot PIN"));
                    }
                    rows.push(Node::button(
                        Button::new(if self.secure_busy {
                            "Enrolling…"
                        } else if self.secure_pin_enabled {
                            "Enroll recovery key & PIN"
                        } else {
                            "Enroll recovery key"
                        })
                        .primary()
                        .disabled(self.secure_busy)
                        .on_click(Msg::SetupRunSecure),
                    ));
                }
                if let Some(key) = &self.secure_key {
                    rows.push(Node::label(
                        Label::new(
                            "Write down this recovery key and store it offline (shown once):",
                        )
                        .secondary()
                        .wrap(Some(2)),
                    ));
                    rows.push(
                        Node::panel_box(
                            PanelBox::new(Node::label(
                                Label::new(key.as_str())
                                    .with_style(TextStyle::mono(13.0).with_align(TextAlign::Center))
                                    .wrap(Some(3)),
                            ))
                            .with_radii(Radii::uniform(10.0))
                            .with_padding(Insets::xy(12.0, 10.0)),
                        )
                        .fill_width(),
                    );
                }
                if let Some(status) = &self.secure_status {
                    rows.push(Node::label(Label::new(status.as_str()).secondary()));
                }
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
            let steps = self.steps();
            let index = steps.iter().position(|s| *s == self.step).unwrap_or(0);
            let mut buttons = Vec::new();
            if index > 0 {
                buttons.push(Node::button(
                    Button::new("Back")
                        .disabled(self.secure_busy)
                        .on_click(Msg::SetupBack),
                ));
            }
            buttons.push(Node::label(
                Label::new(format!("{} of {}", index + 1, steps.len()))
                    .with_style(TextStyle::caption())
                    .muted(),
            ));
            let next = match self.step {
                Step::Network => "Skip or continue",
                Step::Privacy if self.secure_available => "Next",
                Step::Privacy => "Finish",
                Step::Security if !self.secure_done => "Skip & finish",
                Step::Security => "Finish",
                _ => "Next",
            };
            buttons.push(Node::button(
                Button::new(next)
                    .primary()
                    .disabled(self.secure_busy)
                    .on_click(Msg::SetupNext),
            ));
            rows.push(
                Row::new(buttons)
                    .with_gap(10.0)
                    .with_align(Align::Center)
                    .with_justify(Justify::End)
                    .node()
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
            PanelBox::new(
                Column::new(rows)
                    .with_gap(12.0)
                    .with_align(Align::Center)
                    .node(),
            )
            .with_glass(WidgetGlass::LocalGlass)
            .with_radii(Radii::uniform(20.0))
            .with_padding(Insets::all(24.0)),
        )
        .width_px(crystal_ui::widgets::settings::content_width(CARD_WIDTH))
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

    #[test]
    fn lists_move_with_the_keyboard() {
        let mut setup = Setup::new().unwrap();
        let mut sent: Vec<String> = Vec::new();
        let mut send = |fields: &[&str]| sent.push(fields.join(" "));
        setup.step = Step::TimeZone;
        setup.zones = vec!["Europe/London".into(), "Europe/Paris".into(), "UTC".into()];
        setup.zone = 0;
        assert_eq!(setup.list_key(Key::Down, &mut send), Some(Redraw::View));
        assert_eq!(setup.zone, 1);
        setup.list_key(Key::End, &mut send);
        assert_eq!(setup.zone, 2);
        assert_eq!(setup.list_key(Key::Down, &mut send), Some(Redraw::None));
        setup.list_key(Key::PageUp, &mut send);
        assert_eq!(setup.zone, 0);
        assert_eq!(setup.list_key(Key::Left, &mut send), None);
        // The keyboard step types with the layout at once.
        setup.step = Step::Keyboard;
        setup.layouts = vec![
            ("gb".into(), "English (UK)".into()),
            ("us".into(), "English (US)".into()),
        ];
        setup.layout = 0;
        setup.list_key(Key::Down, &mut send);
        assert_eq!(setup.layout, 1);
        // Wi-Fi starts with nothing chosen: Down picks the first.
        setup.step = Step::Network;
        setup.networks = parse_networks("Home:80:WPA2\nCafe:40:\n");
        setup.network = None;
        setup.list_key(Key::Down, &mut send);
        assert_eq!(setup.network, Some(0));
        assert_eq!(sent, ["layout us"]);
    }

    #[test]
    fn a_rescan_keeps_the_chosen_network() {
        let mut setup = Setup::new().unwrap();
        setup.networks = parse_networks("Home:80:WPA2\nCafe:40:\n");
        setup.network = Some(1);
        setup.wifi_busy = true;
        setup.wifi.lock().unwrap().networks = Some(parse_networks("New:90:\nCafe:30:\n"));
        setup.collect();
        assert_eq!(setup.network, Some(1));
        assert_eq!(setup.networks[1].ssid, "Cafe");
        assert!(!setup.wifi_busy);
        // A second scan waits for the first.
        setup.wifi_busy = true;
        setup.scan();
        assert_eq!(setup.wifi_status, None);
    }

    #[test]
    fn joins_only_real_networks() {
        assert!(spawn_join("", "").is_err());
        assert!(spawn_join(&"x".repeat(33), "").is_err());
        assert!(spawn_join("Home\nNet", "").is_err());
        assert!(spawn_join("Home", &"p".repeat(65)).is_err());
        assert!(spawn_join("Home", "pass\nword").is_err());
    }

    #[test]
    fn helpers_run_under_a_deadline() {
        let mut input = b"secret\n".to_vec();
        let (status, output) = run_until(
            Command::new("cat").arg("-"),
            Some(&mut input),
            Duration::from_secs(10),
        )
        .unwrap();
        assert!(status.success());
        assert_eq!(output, b"secret\n");
        assert!(input.iter().all(|&b| b == 0));
        let started = Instant::now();
        assert!(
            run_until(
                Command::new("sleep").arg("10"),
                None,
                Duration::from_millis(100)
            )
            .is_none()
        );
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn parses_crystal_secure_setup_output_and_validates_pin_flow() {
        let out = "Recovery key for /dev/nvme0n1p2 (shown once):\n\
                   abcd1234-efgh5678-ijkl9012-mnop3456-qrst7890-uvwx1234-yzab5678-cdef9012\n\
                   TPM2 + PIN enrolled\n";
        let (key, pin_enrolled) = parse_secure_setup_output(out);
        assert_eq!(
            key.as_deref(),
            Some("abcd1234-efgh5678-ijkl9012-mnop3456-qrst7890-uvwx1234-yzab5678-cdef9012")
        );
        assert!(pin_enrolled);

        let already = "a recovery key is already enrolled on /dev/nvme0n1p2\n";
        assert_eq!(parse_secure_setup_output(already), (None, false));

        // Security step validates matching >=4-char PIN when TPM2 + PIN is enabled.
        let mut setup = Setup::new().unwrap();
        setup.secure_available = true;
        setup.step = Step::Security;
        let mut sent: Vec<Vec<String>> = Vec::new();
        let dispatch = |setup: &mut Setup, msg: &Msg, sent: &mut Vec<Vec<String>>| {
            setup.update(msg, &mut |fields| {
                sent.push(fields.iter().map(|s| (*s).to_owned()).collect());
            });
        };
        dispatch(&mut setup, &Msg::SetupSecurePin, &mut sent);
        assert!(setup.secure_pin_enabled);
        setup.fields[SECURE_PIN].paste("123");
        setup.fields[SECURE_PIN_CONFIRM].paste("123");
        dispatch(&mut setup, &Msg::SetupRunSecure, &mut sent);
        assert!(setup.error.is_some());
        assert!(sent.is_empty());

        drop(setup.fields[SECURE_PIN].take_secret());
        drop(setup.fields[SECURE_PIN_CONFIRM].take_secret());
        setup.fields[SECURE_PIN].paste("1234");
        setup.fields[SECURE_PIN_CONFIRM].paste("5678");
        dispatch(&mut setup, &Msg::SetupRunSecure, &mut sent);
        assert!(setup.error.is_some());
        assert!(sent.is_empty());

        drop(setup.fields[SECURE_PIN].take_secret());
        drop(setup.fields[SECURE_PIN_CONFIRM].take_secret());
        setup.fields[SECURE_PIN].paste("1234");
        setup.fields[SECURE_PIN_CONFIRM].paste("1234");
        dispatch(&mut setup, &Msg::SetupRunSecure, &mut sent);
        assert!(setup.error.is_none());
        assert!(setup.secure_busy);
        assert_eq!(sent, vec![vec!["setup-secure", "1234"]]);

        setup.secure_finished(Ok((
            "abcd1234-efgh5678-ijkl9012-mnop3456-qrst7890-uvwx1234-yzab5678-cdef9012",
            true,
        )));
        assert!(!setup.secure_busy);
        assert!(setup.secure_done);
        assert!(setup.secure_key.is_some());
    }

    #[test]
    fn parses_uncommented_utf8_locales_from_locale_gen() {
        let contents = "# Commented\n#de_DE.UTF-8 UTF-8\nen_US.UTF-8 UTF-8\nfr_FR.utf8 UTF-8\nC\n";
        assert_eq!(
            parse_locale_gen(contents),
            vec!["en_US.UTF-8".to_owned(), "fr_FR.UTF-8".to_owned()]
        );
    }
}
