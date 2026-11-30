//! Graphical Polkit authentication agent (`org.freedesktop.PolicyKit1`).
//!
//! Registers `/org/crystal/PolkitAgent` on the system D-Bus with
//! `org.freedesktop.PolicyKit1.Authority.RegisterAuthenticationAgent` so
//! system-wide Flatpak operations in Bazaar, `pkexec`, and Refract admin
//! actions open a Crystal Glass authentication modal over the compositor scrim.
//!
//! Verification delegates to the system's `polkit-agent-helper-1` (never
//! handling `/etc/shadow` directly): through polkitd's socket-activated
//! service ([`HELPER_SOCKET`], polkit 126 and later, where the binary is no
//! longer setuid), else the setuid binary. It zeroizes the password buffer
//! as soon as it is written, and sleeps in `crystal_sys::poll::wait` with
//! `None` when idle (zero idle wakeups).

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::{PollFd, Waker};
use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::{Insets, Radii, Size};
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Justify, PanelBox, Row};
use crystal_ui::text::TextStyle;
use crystal_ui::theme::{ColorToken, WidgetGlass};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{Button, Icon, Label};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

const POLKIT_DEST: &str = "org.freedesktop.PolicyKit1";
const POLKIT_AUTHORITY_PATH: &str = "/org/freedesktop/PolicyKit1/Authority";
const POLKIT_AUTHORITY_IFACE: &str = "org.freedesktop.PolicyKit1.Authority";
const POLKIT_AGENT_IFACE: &str = "org.freedesktop.PolicyKit1.AuthenticationAgent";
const POLKIT_AGENT_PATH: &str = "/org/crystal/PolkitAgent";

/// polkitd's socket-activated helper. It reads the user name and cookie,
/// then speaks the same protocol as the setuid binary.
const HELPER_SOCKET: &str = "/run/polkit/agent-helper.socket";

const HELPER_CANDIDATES: &[&str] = &[
    "/usr/lib/polkit-1/polkit-agent-helper-1",
    "/usr/libexec/polkit-agent-helper-1",
    "/usr/lib/policykit-1/polkit-agent-helper-1",
];

/// Width of the Polkit authentication modal card (logical px).
pub const MODAL_WIDTH: u32 = 420;

/// One Polkit authentication prompt received from `polkitd`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthRequest {
    pub action_id: String,
    pub message: String,
    pub cookie: String,
    pub identities: Vec<String>,
}

/// Events sent from the Polkit D-Bus thread to `crystal-shell`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolkitEvent {
    Begin(AuthRequest),
    Cancel { cookie: String },
    Failed { cookie: String, error: String },
    Dismiss { cookie: String },
}

/// Commands sent from `crystal-shell` back to the Polkit D-Bus thread.
enum PolkitCommand {
    Submit {
        cookie: String,
        username: String,
        password: ZeroizedString,
    },
    Cancel {
        cookie: String,
    },
}

/// Result from a short-lived `polkit-agent-helper-1` verification thread.
struct HelperResult {
    cookie: String,
    outcome: Result<(), String>,
}

/// A password buffer that wipes its bytes on drop.
#[derive(Clone, Default)]
pub struct ZeroizedString(String);

impl ZeroizedString {
    pub fn push(&mut self, ch: char) {
        if self.0.len() < 256 {
            self.0.push(ch);
        }
    }

    pub fn pop(&mut self) {
        self.0.pop();
    }

    pub fn clear(&mut self) {
        // SAFETY: zeroize operates on a valid mutable byte slice; clearing
        // immediately after ensures UTF-8 invariants stay intact.
        crystal_sys::secret::zeroize(unsafe_free_bytes_clear(&mut self.0));
    }

    pub fn len_chars(&self) -> usize {
        self.0.chars().count()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn take(&mut self) -> Self {
        Self(std::mem::take(&mut self.0))
    }
}

fn unsafe_free_bytes_clear(s: &mut String) -> &mut [u8] {
    // Move out into a Vec<u8>, zeroize it, and leave `s` empty without unsafe.
    let mut bytes = std::mem::take(s).into_bytes();
    crystal_sys::secret::zeroize(&mut bytes);
    &mut []
}

impl Drop for ZeroizedString {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Messages produced by the Polkit modal UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PolkitMsg {
    Submit,
    Cancel,
    NextIdentity,
}

/// Interactive state for the active Polkit modal dialog in `crystal-shell`.
pub struct PolkitModal {
    pub request: AuthRequest,
    pub identity_index: usize,
    pub password: ZeroizedString,
    pub error: Option<String>,
    pub busy: bool,
}

impl PolkitModal {
    pub fn new(request: AuthRequest) -> Self {
        Self {
            request,
            identity_index: 0,
            password: ZeroizedString::default(),
            error: None,
            busy: false,
        }
    }

    pub fn username(&self) -> &str {
        self.request
            .identities
            .get(self.identity_index)
            .map(String::as_str)
            .unwrap_or("root")
    }

    pub fn type_text(&mut self, text: &str) -> bool {
        if self.busy {
            return false;
        }
        let mut changed = false;
        for ch in text.chars() {
            if !ch.is_control() {
                self.password.push(ch);
                changed = true;
            }
        }
        if changed {
            self.error = None;
        }
        changed
    }

    /// Handles a key event; returns `Some(PolkitMsg)` when Enter or Escape fires.
    pub fn key(&mut self, event: &KeyEvent) -> (bool, Option<PolkitMsg>) {
        match event.key {
            Key::Escape => (false, Some(PolkitMsg::Cancel)),
            Key::Enter if !self.busy => (false, Some(PolkitMsg::Submit)),
            Key::Backspace if !self.busy && !self.password.is_empty() => {
                self.password.pop();
                self.error = None;
                (true, None)
            }
            _ => {
                if !self.busy
                    && !event.modifiers.ctrl
                    && !event.modifiers.alt
                    && let Some(ch) = event.text
                    && !ch.is_control()
                {
                    self.password.push(ch);
                    self.error = None;
                    return (true, None);
                }
                (false, None)
            }
        }
    }

    pub fn next_identity(&mut self) {
        if !self.busy && self.request.identities.len() > 1 {
            self.identity_index = (self.identity_index + 1) % self.request.identities.len();
            self.password.clear();
            self.error = None;
        }
    }

    pub fn fail(&mut self, error: String) {
        self.busy = false;
        self.password.clear();
        self.error = Some(error);
    }

    /// Renders the Crystal Glass authentication modal card centred in `viewport`.
    pub fn view<M: Clone + From<PolkitMsg>>(&self, viewport: Size) -> Node<M> {
        let mut children: Vec<Node<M>> = Vec::new();

        // Header row: lock icon + title
        let header = Node::row(
            Row::new(vec![
                Node::icon(
                    Icon::new(IconName::Lock)
                        .with_size(20.0)
                        .with_color(ColorToken::Accent),
                ),
                Node::label(Label::new("Authentication Required").with_style(TextStyle::title())),
            ])
            .with_gap(10.0)
            .with_align(Align::Center),
        )
        .fill_width();
        children.push(header);

        // Polkit prompt message
        let prompt = if self.request.message.is_empty() {
            "Administrator privileges are required to perform this action."
        } else {
            &self.request.message
        };
        children.push(
            Node::label(Label::new(prompt).with_style(TextStyle::body()).wrap(None)).fill_width(),
        );

        // Action ID subtle metadata
        if !self.request.action_id.is_empty() {
            children.push(
                Node::label(
                    Label::new(&self.request.action_id)
                        .with_style(TextStyle::caption())
                        .with_color(ColorToken::Text3)
                        .wrap(None),
                )
                .fill_width(),
            );
        }

        // Identity row
        let mut id_items: Vec<Node<M>> = vec![
            Node::label(
                Label::new(format!("User: {}", self.username()))
                    .with_style(TextStyle::body())
                    .with_color(ColorToken::Text2),
            )
            .grow(1.0),
        ];
        if self.request.identities.len() > 1 {
            id_items.push(Node::button(
                Button::new("Switch user")
                    .disabled(self.busy)
                    .on_click(M::from(PolkitMsg::NextIdentity)),
            ));
        }
        children.push(
            Node::row(
                Row::new(id_items)
                    .with_gap(8.0)
                    .with_align(Align::Center)
                    .with_justify(Justify::SpaceBetween),
            )
            .fill_width(),
        );

        // Masked password box
        let dots = if self.password.is_empty() {
            "Password".to_owned()
        } else {
            "•".repeat(self.password.len_chars())
        };
        let dots_color = if self.password.is_empty() {
            ColorToken::Text3
        } else {
            ColorToken::Text
        };
        let password_box = Node::panel_box(
            PanelBox::new(
                Node::label(
                    Label::new(dots)
                        .with_style(TextStyle::body())
                        .with_color(dots_color),
                )
                .fill_width(),
            )
            .with_glass(WidgetGlass::Panel)
            .with_radii(Radii::uniform(10.0))
            .with_padding(Insets::xy(12.0, 10.0)),
        )
        .fill_width()
        .height_px(40.0);
        children.push(password_box);

        // Error or verifying status
        if let Some(err) = &self.error {
            children.push(
                Node::label(
                    Label::new(err)
                        .with_style(TextStyle::caption())
                        .with_color(ColorToken::Error)
                        .wrap(None),
                )
                .fill_width(),
            );
        } else if self.busy {
            children.push(
                Node::label(
                    Label::new("Verifying credentials…")
                        .with_style(TextStyle::caption())
                        .with_color(ColorToken::Text2),
                )
                .fill_width(),
            );
        }

        // Action buttons
        let buttons = Node::row(
            Row::new(vec![
                Node::button(Button::new("Cancel").on_click(M::from(PolkitMsg::Cancel))),
                Node::button(
                    Button::new(if self.busy {
                        "Authenticating…"
                    } else {
                        "Authenticate"
                    })
                    .primary()
                    .disabled(self.busy)
                    .on_click(M::from(PolkitMsg::Submit)),
                ),
            ])
            .with_gap(10.0)
            .with_justify(Justify::End)
            .with_align(Align::Center),
        )
        .fill_width();
        children.push(buttons);

        let card_width = (MODAL_WIDTH as f32).min((viewport.width - 32.0).max(260.0));
        let card = Node::panel_box(
            PanelBox::new(Node::column(Column::new(children).with_gap(14.0)).fill_width())
                .with_glass(WidgetGlass::Glass { floating: true })
                .with_radii(Radii::uniform(16.0))
                .with_padding(Insets::all(20.0)),
        )
        .width_px(card_width);

        Node::column(
            Column::new(vec![card])
                .with_align(Align::Center)
                .with_justify(Justify::Center),
        )
        .width_px(viewport.width)
        .height_px(viewport.height)
    }
}

/// Handle to the background Polkit authentication agent thread.
pub struct PolkitAgent {
    rx: Receiver<PolkitEvent>,
    cmd_tx: Sender<PolkitCommand>,
    shell_waker: Arc<Waker>,
    agent_waker: Arc<Waker>,
}

impl PolkitAgent {
    /// Starts the Polkit authentication agent on the system bus.
    /// Returns `None` if the system bus or waker is unavailable.
    pub fn start() -> Option<Self> {
        let shell_waker = Arc::new(Waker::new().ok()?);
        let agent_waker = Arc::new(Waker::new().ok()?);
        let (event_tx, event_rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (helper_tx, helper_rx) = mpsc::channel::<HelperResult>();

        let sw = Arc::clone(&shell_waker);
        let aw = Arc::clone(&agent_waker);
        std::thread::Builder::new()
            .name("shell-polkit-agent".into())
            .spawn(move || {
                run_agent_loop(event_tx, cmd_rx, helper_tx, helper_rx, sw, aw);
            })
            .ok()?;

        Some(Self {
            rx: event_rx,
            cmd_tx,
            shell_waker,
            agent_waker,
        })
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.shell_waker.as_fd()
    }

    pub fn drain(&self) -> Vec<PolkitEvent> {
        let _ = self.shell_waker.drain();
        let mut events = Vec::new();
        while let Ok(event) = self.rx.try_recv() {
            events.push(event);
        }
        events
    }

    pub fn submit(&self, cookie: String, username: String, password: ZeroizedString) {
        let _ = self.cmd_tx.send(PolkitCommand::Submit {
            cookie,
            username,
            password,
        });
        self.agent_waker.wake();
    }

    pub fn cancel(&self, cookie: String) {
        let _ = self.cmd_tx.send(PolkitCommand::Cancel { cookie });
        self.agent_waker.wake();
    }
}

fn run_agent_loop(
    event_tx: Sender<PolkitEvent>,
    cmd_rx: Receiver<PolkitCommand>,
    helper_tx: Sender<HelperResult>,
    helper_rx: Receiver<HelperResult>,
    shell_waker: Arc<Waker>,
    agent_waker: Arc<Waker>,
) {
    let Ok(mut bus) = Bus::open(BusKind::System) else {
        return;
    };
    let subject = detect_subject(&mut bus);
    let locale = std::env::var("LANG")
        .or_else(|_| std::env::var("LC_ALL"))
        .unwrap_or_else(|_| "C".into());

    if let Err(error) = bus.call(
        POLKIT_DEST,
        POLKIT_AUTHORITY_PATH,
        POLKIT_AUTHORITY_IFACE,
        "RegisterAuthenticationAgent",
        &[subject, Value::str(locale), Value::str(POLKIT_AGENT_PATH)],
    ) {
        eprintln!("crystal-shell: polkit RegisterAuthenticationAgent failed: {error}");
        return;
    }

    let pending: Arc<Mutex<Option<(String, Message)>>> = Arc::new(Mutex::new(None));

    loop {
        let (bus_ready, woken) = {
            let mut fds = [
                PollFd::readable(bus.as_fd()),
                PollFd::readable(agent_waker.as_fd()),
            ];
            if crystal_sys::poll::wait(&mut fds, None).is_err() {
                return;
            }
            (fds[0].is_ready(), fds[1].is_ready())
        };

        if woken {
            let _ = agent_waker.drain();
            while let Ok(cmd) = cmd_rx.try_recv() {
                match cmd {
                    PolkitCommand::Submit {
                        cookie,
                        username,
                        password,
                    } => {
                        let tx = helper_tx.clone();
                        let aw = Arc::clone(&agent_waker);
                        let _ = std::thread::Builder::new()
                            .name("polkit-helper".into())
                            .spawn(move || {
                                let outcome = run_polkit_helper(&username, &cookie, &password);
                                let _ = tx.send(HelperResult { cookie, outcome });
                                aw.wake();
                            });
                    }
                    PolkitCommand::Cancel { cookie } => {
                        let call = {
                            let mut slot = pending.lock().unwrap();
                            if slot.as_ref().is_some_and(|(c, _)| c == &cookie) {
                                slot.take().map(|(_, msg)| msg)
                            } else {
                                None
                            }
                        };
                        if let Some(msg) = call {
                            let _ = bus.reply_error(
                                &msg,
                                "org.freedesktop.PolicyKit1.Error.Cancelled",
                                "Authentication cancelled by user",
                            );
                        }
                    }
                }
            }

            while let Ok(result) = helper_rx.try_recv() {
                match result.outcome {
                    Ok(()) => {
                        let call = {
                            let mut slot = pending.lock().unwrap();
                            if slot.as_ref().is_some_and(|(c, _)| c == &result.cookie) {
                                slot.take().map(|(_, msg)| msg)
                            } else {
                                None
                            }
                        };
                        if let Some(msg) = call {
                            let _ = bus.reply(&msg, &[]);
                        }
                        let _ = event_tx.send(PolkitEvent::Dismiss {
                            cookie: result.cookie,
                        });
                        shell_waker.wake();
                    }
                    Err(error) => {
                        let _ = event_tx.send(PolkitEvent::Failed {
                            cookie: result.cookie,
                            error,
                        });
                        shell_waker.wake();
                    }
                }
            }
        }

        if bus_ready {
            let Ok(messages) = bus.receive() else {
                return;
            };
            for message in messages {
                if message.kind != Some(Kind::Call) {
                    continue;
                }
                handle_polkit_call(&mut bus, &message, &pending, &event_tx, &shell_waker);
            }
        }
    }
}

fn handle_polkit_call(
    bus: &mut Bus,
    call: &Message,
    pending: &Arc<Mutex<Option<(String, Message)>>>,
    event_tx: &Sender<PolkitEvent>,
    shell_waker: &Waker,
) {
    if call.interface == "org.freedesktop.DBus.Peer" && call.member == "Ping" {
        let _ = bus.reply(call, &[]);
        return;
    }
    if call.path != POLKIT_AGENT_PATH || call.interface != POLKIT_AGENT_IFACE {
        let _ = bus.reply_error(
            call,
            "org.freedesktop.DBus.Error.UnknownMethod",
            "Unknown method",
        );
        return;
    }
    match call.member.as_str() {
        "BeginAuthentication" => {
            let action_id = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let message = call
                .args
                .get(1)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let cookie = call
                .args
                .get(4)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let identities = call
                .args
                .get(5)
                .map(parse_identities)
                .unwrap_or_else(default_identities);
            let identities = if identities.is_empty() {
                default_identities()
            } else {
                identities
            };

            // If another prompt is somehow active, cancel it cleanly first.
            if let Some((_, prev)) = pending
                .lock()
                .unwrap()
                .replace((cookie.clone(), call.clone()))
            {
                let _ = bus.reply_error(
                    &prev,
                    "org.freedesktop.PolicyKit1.Error.Cancelled",
                    "Superseded by another authentication request",
                );
            }

            let _ = event_tx.send(PolkitEvent::Begin(AuthRequest {
                action_id,
                message,
                cookie,
                identities,
            }));
            shell_waker.wake();
        }
        "CancelAuthentication" => {
            let cookie = call
                .args
                .first()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let prev = {
                let mut slot = pending.lock().unwrap();
                if slot.as_ref().is_some_and(|(c, _)| c == &cookie) {
                    slot.take().map(|(_, msg)| msg)
                } else {
                    None
                }
            };
            if let Some(msg) = prev {
                let _ = bus.reply_error(
                    &msg,
                    "org.freedesktop.PolicyKit1.Error.Cancelled",
                    "Cancelled by authority",
                );
            }
            let _ = bus.reply(call, &[]);
            let _ = event_tx.send(PolkitEvent::Cancel { cookie });
            shell_waker.wake();
        }
        _ => {
            let _ = bus.reply_error(
                call,
                "org.freedesktop.DBus.Error.UnknownMethod",
                "Unknown method",
            );
        }
    }
}

/// Builds the Polkit subject for this session: `unix-session` when a logind
/// session ID is available, otherwise `unix-process`.
fn detect_subject(bus: &mut Bus) -> Value {
    if let Ok(sid) = std::env::var("XDG_SESSION_ID")
        && !sid.is_empty()
    {
        return Value::Struct(vec![
            Value::str("unix-session"),
            Value::properties([("session-id", Value::str(sid))]),
        ]);
    }
    if let Some(sid) = query_logind_session_id(bus) {
        return Value::Struct(vec![
            Value::str("unix-session"),
            Value::properties([("session-id", Value::str(sid))]),
        ]);
    }
    let pid = std::process::id();
    let uid = crystal_sys::process::user_id();
    Value::Struct(vec![
        Value::str("unix-process"),
        Value::properties([
            ("pid", Value::U32(pid)),
            ("start-time", Value::U64(0)),
            ("uid", Value::I32(uid as i32)),
        ]),
    ])
}

fn query_logind_session_id(bus: &mut Bus) -> Option<String> {
    let pid = std::process::id();
    let reply = bus
        .call_wait(
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
            "GetSessionByPID",
            &[Value::U32(pid)],
            std::time::Duration::from_secs(2),
        )
        .ok()?;
    let session_path = reply.args.first().and_then(Value::as_str)?;
    let id_reply = bus
        .call_wait(
            "org.freedesktop.login1",
            session_path,
            "org.freedesktop.DBus.Properties",
            "Get",
            &[
                Value::str("org.freedesktop.login1.Session"),
                Value::str("Id"),
            ],
            std::time::Duration::from_secs(2),
        )
        .ok()?;
    id_reply
        .args
        .first()
        .and_then(|v| match v {
            Value::Variant(inner) => inner.as_str(),
            other => other.as_str(),
        })
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn default_identities() -> Vec<String> {
    if let Ok(name) = crystal_sys::auth::current_username() {
        return vec![name];
    }
    if let Ok(user) = std::env::var("USER")
        && !user.is_empty()
    {
        return vec![user];
    }
    vec!["root".into()]
}

/// Parses Polkit `a(sa{sv})` identities into ordered usernames, preferring the
/// current user first.
pub fn parse_identities(value: &Value) -> Vec<String> {
    let current = crystal_sys::auth::current_username().ok();
    let mut users = Vec::new();
    for item in value.items() {
        let Value::Struct(fields) = item else {
            continue;
        };
        let kind = fields.first().and_then(Value::as_str).unwrap_or("");
        if kind != "unix-user" {
            continue;
        }
        let Some(details) = fields.get(1) else {
            continue;
        };
        if let Some(uid) = details.get("uid").and_then(Value::as_u32)
            && let Some(name) = username_for_uid(uid)
            && !users.contains(&name)
        {
            users.push(name);
        }
    }
    if let Some(me) = current
        && let Some(pos) = users.iter().position(|u| u == &me)
    {
        users.swap(0, pos);
    }
    users
}

fn username_for_uid(uid: u32) -> Option<String> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    parse_passwd_uid(&passwd, uid)
}

fn parse_passwd_uid(passwd: &str, uid: u32) -> Option<String> {
    for line in passwd.lines() {
        let mut parts = line.split(':');
        let name = parts.next()?;
        let _pw = parts.next()?;
        let id = parts.next()?.parse::<u32>().ok()?;
        if id == uid && !name.is_empty() {
            return Some(name.to_owned());
        }
    }
    None
}

fn resolve_helper() -> io::Result<PathBuf> {
    for candidate in HELPER_CANDIDATES {
        let path = Path::new(candidate);
        if let Ok(trusted) = crystal_sys::fs::root_owned_file(path) {
            return Ok(trusted);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "trusted polkit-agent-helper-1 binary not found",
    ))
}

/// Verifies `cookie` with `password` for `username`: through polkitd's
/// helper socket when it exists, else the setuid helper binary.
fn run_polkit_helper(
    username: &str,
    cookie: &str,
    password: &ZeroizedString,
) -> Result<(), String> {
    if Path::new(HELPER_SOCKET).exists() {
        return run_socket_helper(username, cookie, password);
    }
    run_setuid_helper(username, cookie, password)
}

/// Connects to [`HELPER_SOCKET`], which systemd serves with a fresh root
/// helper per connection.
fn run_socket_helper(
    username: &str,
    cookie: &str,
    password: &ZeroizedString,
) -> Result<(), String> {
    let stream = crystal_sys::net::UnixStream::connect(HELPER_SOCKET)
        .map_err(|e| format!("Could not reach the authentication helper: {e}"))?;
    // Only root can listen in /run/polkit; check anyway before sending a
    // password.
    if crystal_sys::net::peer_uid(&stream) != Some(0) {
        return Err("The authentication helper is not owned by root".into());
    }
    let mut writer = stream
        .try_clone()
        .map_err(|e| format!("Helper socket unavailable: {e}"))?;
    writeln!(writer, "{username}").map_err(|e| format!("Helper write failed: {e}"))?;
    drive_helper_protocol(&mut writer, BufReader::new(stream), cookie, password)
}

/// Runs the setuid `polkit-agent-helper-1 <username>` (polkit 125 and
/// earlier).
fn run_setuid_helper(
    username: &str,
    cookie: &str,
    password: &ZeroizedString,
) -> Result<(), String> {
    let helper = resolve_helper().map_err(|e| e.to_string())?;
    let mut child = Command::new(helper)
        .arg(username)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not start authentication helper: {e}"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Helper stdin unavailable".to_owned())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Helper stdout unavailable".to_owned())?;

    let outcome = drive_helper_protocol(&mut stdin, BufReader::new(stdout), cookie, password);
    drop(stdin);
    // Always reap the helper child process.
    let _ = child.wait();
    outcome
}

/// Speaks the line-based `polkit-agent-helper-1` protocol over any reader/writer.
pub fn drive_helper_protocol<W: Write, R: BufRead>(
    stdin: &mut W,
    mut stdout: R,
    cookie: &str,
    password: &ZeroizedString,
) -> Result<(), String> {
    writeln!(stdin, "{cookie}").map_err(|e| format!("Helper write failed: {e}"))?;
    stdin
        .flush()
        .map_err(|e| format!("Helper flush failed: {e}"))?;

    let mut line = String::new();
    let mut last_error: Option<String> = None;
    let mut sent_password = false;

    loop {
        line.clear();
        let n = stdout
            .read_line(&mut line)
            .map_err(|e| format!("Helper read failed: {e}"))?;
        if n == 0 {
            return Err(last_error.unwrap_or_else(|| "Authentication failed".into()));
        }
        let trimmed = line.trim();
        if trimmed == "SUCCESS" {
            return Ok(());
        }
        if trimmed == "FAILURE" {
            return Err(last_error.unwrap_or_else(|| "Incorrect password, please try again".into()));
        }
        if let Some(msg) = trimmed.strip_prefix("PAM_ERROR_MSG ") {
            if !msg.trim().is_empty() {
                last_error = Some(msg.trim().to_owned());
            }
        } else if (trimmed.starts_with("PAM_PROMPT_ECHO_OFF")
            || trimmed.starts_with("PAM_PROMPT_ECHO_ON"))
            && !sent_password
        {
            sent_password = true;
            writeln!(stdin, "{}", password.as_str())
                .map_err(|e| format!("Helper password write failed: {e}"))?;
            stdin
                .flush()
                .map_err(|e| format!("Helper flush failed: {e}"))?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_passwd_uids() {
        let passwd =
            "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000:Alice:/home/alice:/bin/bash\n";
        assert_eq!(parse_passwd_uid(passwd, 0).as_deref(), Some("root"));
        assert_eq!(parse_passwd_uid(passwd, 1000).as_deref(), Some("alice"));
        assert_eq!(parse_passwd_uid(passwd, 9999), None);
    }

    #[test]
    fn drives_helper_protocol_success_and_failure() {
        let mut pw = ZeroizedString::default();
        for ch in "s3cret".chars() {
            pw.push(ch);
        }
        let mut stdin = Vec::new();
        let stdout = io::Cursor::new(b"PAM_PROMPT_ECHO_OFF Password: \nSUCCESS\n".to_vec());
        assert_eq!(
            drive_helper_protocol(&mut stdin, stdout, "cookie-42", &pw),
            Ok(())
        );
        assert_eq!(String::from_utf8(stdin).unwrap(), "cookie-42\ns3cret\n");

        let mut stdin = Vec::new();
        let stdout = io::Cursor::new(
            b"PAM_PROMPT_ECHO_OFF Password: \nPAM_ERROR_MSG Bad password\nFAILURE\n".to_vec(),
        );
        assert_eq!(
            drive_helper_protocol(&mut stdin, stdout, "cookie-42", &pw),
            Err("Bad password".into())
        );
    }

    #[test]
    fn modal_typing_and_retry_flow() {
        let mut modal = PolkitModal::new(AuthRequest {
            action_id: "org.freedesktop.Flatpak.app-install".into(),
            message: "Authentication is required to install software".into(),
            cookie: "c1".into(),
            identities: vec!["alice".into(), "root".into()],
        });
        assert_eq!(modal.username(), "alice");
        assert!(modal.type_text("pass"));
        assert_eq!(modal.password.len_chars(), 4);
        let (changed, msg) = modal.key(&KeyEvent {
            code: 14,
            key: Key::Backspace,
            text: None,
            pressed: true,
            mapped: None,
            modifiers: Default::default(),
        });
        assert!(changed);
        assert_eq!(msg, None);
        assert_eq!(modal.password.len_chars(), 3);

        let (_, msg) = modal.key(&KeyEvent {
            code: 28,
            key: Key::Enter,
            text: None,
            pressed: true,
            mapped: None,
            modifiers: Default::default(),
        });
        assert_eq!(msg, Some(PolkitMsg::Submit));

        modal.fail("Incorrect password".into());
        assert!(modal.password.is_empty());
        assert_eq!(modal.error.as_deref(), Some("Incorrect password"));

        modal.next_identity();
        assert_eq!(modal.username(), "root");
        assert_eq!(modal.error, None);
    }
}
