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
//! longer setuid), else the setuid binary. The first PAM prompt gets the
//! typed password; later prompts (a one-time code, a security key PIN) and
//! PAM messages show in the dialog, and a cancel or a five-minute deadline
//! ends the helper. The password lives in a
//! password [`TextField`], which zeroes every buffer it frees, then moves
//! without a copy into a [`SecretString`] that is zeroed once the helper has
//! read it. The agent thread sleeps in `crystal_sys::poll::wait` with
//! `None` when idle (zero idle wakeups).

use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::poll::{PollFd, Waker};
use crystal_sys::secret::SecretString;
use crystal_ui::dbus::{Bus, BusKind, Kind, Message, Value};
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::Size;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Justify, Row};
use crystal_ui::text::TextStyle;
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    Button, EditorPointer, Icon, Label, TextField, prompt_field, reveal_field,
};
use crystal_ui::{Redraw, UpdateCx};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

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
    Cancel {
        cookie: String,
    },
    Failed {
        cookie: String,
        error: String,
    },
    Dismiss {
        cookie: String,
    },
    /// PAM asks again (a one-time code, a security key PIN): show `text`
    /// as the field's label and send the next answer to the helper.
    Prompt {
        cookie: String,
        text: String,
        echo: bool,
    },
    /// A PAM message ("Touch your security key", an error) to show.
    Message {
        cookie: String,
        text: String,
        error: bool,
    },
}

/// Commands sent from `crystal-shell` back to the Polkit D-Bus thread.
enum PolkitCommand {
    Submit {
        cookie: String,
        username: String,
        password: SecretString,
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

/// Longest password the dialog accepts, in bytes.
const MAX_PASSWORD: usize = 256;

/// Messages produced by the Polkit modal UI.
#[derive(Clone, Debug, PartialEq)]
pub enum PolkitMsg {
    Submit,
    Cancel,
    NextIdentity,
    ToggleReveal,
    Field(EditorPointer),
}

/// Interactive state for the active Polkit modal dialog in `crystal-shell`.
pub struct PolkitModal {
    pub request: AuthRequest,
    pub identity_index: usize,
    password: TextField,
    pub error: Option<String>,
    pub busy: bool,
    /// The label of a later PAM prompt, while the helper waits for its
    /// answer. `None` asks for the password.
    prompt: Option<String>,
    /// The last PAM information message ("Touch your security key").
    info: Option<String>,
    /// A helper conversation runs: the identity is fixed until it ends.
    conversing: bool,
}

/// An empty password field holding at most [`MAX_PASSWORD`] bytes.
fn password_field() -> TextField {
    let field = TextField::password().with_limit(MAX_PASSWORD);
    field.set_focus(true);
    field
}

impl PolkitModal {
    pub fn new(request: AuthRequest) -> Self {
        Self {
            request,
            identity_index: 0,
            password: password_field(),
            error: None,
            busy: false,
            prompt: None,
            info: None,
            conversing: false,
        }
    }

    /// Marks the answer as sent; the identity is fixed until the helper
    /// conversation ends.
    pub fn submitted(&mut self) {
        self.busy = true;
        self.conversing = true;
        self.error = None;
    }

    /// The helper asks again: shows `text` as the field's label, empty and
    /// masked unless the prompt echoes.
    pub fn ask(&mut self, text: String, echo: bool) {
        self.busy = false;
        self.clear_password();
        self.password.set_masked(!echo);
        let label = text.trim().trim_end_matches(':').trim();
        self.prompt = Some(if label.is_empty() {
            "Response".into()
        } else {
            label.to_owned()
        });
    }

    /// Shows a PAM message: an error replaces the error line, anything else
    /// the information line.
    pub fn message(&mut self, text: String, error: bool) {
        if error {
            self.error = Some(text);
        } else {
            self.info = Some(text);
        }
    }

    /// Moves the typed password out (no copy), leaving the field empty.
    pub fn take_password(&mut self) -> SecretString {
        self.password.take_secret()
    }

    /// Empties the field, zeroing the old one, and keeps it shown or hidden.
    fn clear_password(&mut self) {
        let masked = self.password.is_masked();
        self.password = password_field();
        self.password.set_masked(masked);
    }

    /// Flips between bullets and plain text.
    pub fn toggle_reveal(&mut self) {
        self.password.set_masked(!self.password.is_masked());
    }

    /// Forwards a click or drag in the field.
    pub fn pointer(&mut self, event: EditorPointer, extend: bool) -> Redraw {
        self.password.pointer(event, extend)
    }

    pub fn username(&self) -> &str {
        self.request
            .identities
            .get(self.identity_index)
            .map(String::as_str)
            .unwrap_or("root")
    }

    /// Pastes `text` (its first line) at the caret.
    pub fn type_text(&mut self, text: &str) -> bool {
        if self.busy {
            return false;
        }
        let changed = self.password.paste(text).changed;
        if changed {
            self.error = None;
        }
        changed
    }

    /// Handles a key event; returns `Some(PolkitMsg)` when Enter or Escape
    /// fires, else whether the field needs a redraw.
    pub fn key(&mut self, event: &KeyEvent, cx: &mut UpdateCx) -> (Redraw, Option<PolkitMsg>) {
        match event.key {
            Key::Escape => (Redraw::None, Some(PolkitMsg::Cancel)),
            Key::Enter if !self.busy => (Redraw::None, Some(PolkitMsg::Submit)),
            _ if self.busy => (Redraw::None, None),
            _ => {
                let result = self.password.key(event, cx);
                if result.changed {
                    self.error = None;
                }
                (result.redraw(), None)
            }
        }
    }

    pub fn next_identity(&mut self) {
        if !self.busy && !self.conversing && self.request.identities.len() > 1 {
            self.identity_index = (self.identity_index + 1) % self.request.identities.len();
            self.clear_password();
            self.error = None;
        }
    }

    pub fn fail(&mut self, error: String) {
        self.busy = false;
        self.conversing = false;
        self.prompt = None;
        self.info = None;
        self.clear_password();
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
                    .disabled(self.busy || self.conversing)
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

        // Password field with a show/hide button
        let field = self
            .password
            .node_with(|event| M::from(PolkitMsg::Field(event)))
            .fill_height();
        let field = reveal_field(
            field,
            !self.password.is_masked(),
            M::from(PolkitMsg::ToggleReveal),
        );
        let label = self.prompt.as_deref().unwrap_or("Password");
        children.push(prompt_field(label, field, true));

        if let Some(info) = &self.info {
            children.push(
                Node::label(
                    Label::new(info)
                        .with_style(TextStyle::caption())
                        .with_color(ColorToken::Text2)
                        .wrap(None),
                )
                .fill_width(),
            );
        }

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

        crystal_ui::widgets::dialog_card(children, 14.0, MODAL_WIDTH as f32, viewport)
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

    pub fn submit(&self, cookie: String, username: String, password: SecretString) {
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
    let locale = session_locale(|name| std::env::var(name).ok());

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

    let mut pending: Option<(String, Message)> = None;
    let mut helper: Option<HelperSession> = None;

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
                        if let Some(session) = &helper
                            && session.cookie == cookie
                        {
                            session.send(HelperInput::Answer(password));
                            continue;
                        }
                        if let Some(old) = helper.take() {
                            old.send(HelperInput::Cancel);
                        }
                        helper = start_helper(
                            cookie,
                            username,
                            password,
                            &helper_tx,
                            &agent_waker,
                            &event_tx,
                            &shell_waker,
                        );
                    }
                    PolkitCommand::Cancel { cookie } => {
                        end_helper(&mut helper, &cookie);
                        if let Some(msg) = take_pending(&mut pending, &cookie) {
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
                if helper
                    .as_ref()
                    .is_some_and(|session| session.cookie == result.cookie)
                {
                    helper = None;
                }
                match result.outcome {
                    Ok(()) => {
                        if let Some(msg) = take_pending(&mut pending, &result.cookie) {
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
                handle_polkit_call(
                    &mut bus,
                    &message,
                    &mut pending,
                    &mut helper,
                    &event_tx,
                    &shell_waker,
                );
            }
        }
    }
}

/// Starts a helper conversation on its own thread. It reports its result
/// on `results` and ends on [`HelperInput::Cancel`] or at its deadline, so
/// at most one helper thread outlives its dialog, and only until then.
fn start_helper(
    cookie: String,
    username: String,
    password: SecretString,
    results: &Sender<HelperResult>,
    agent_waker: &Arc<Waker>,
    events: &Sender<PolkitEvent>,
    shell_waker: &Arc<Waker>,
) -> Option<HelperSession> {
    let waker = Arc::new(Waker::new().ok()?);
    let (input, input_rx) = mpsc::channel();
    let link = HelperLink {
        input: input_rx,
        waker: Arc::clone(&waker),
        events: events.clone(),
        shell_waker: Arc::clone(shell_waker),
    };
    let tx = results.clone();
    let aw = Arc::clone(agent_waker);
    let thread_cookie = cookie.clone();
    std::thread::Builder::new()
        .name("polkit-helper".into())
        .spawn(move || {
            let outcome = run_polkit_helper(&username, &thread_cookie, password, &link);
            let _ = tx.send(HelperResult {
                cookie: thread_cookie,
                outcome,
            });
            aw.wake();
        })
        .ok()?;
    Some(HelperSession {
        cookie,
        input,
        waker,
    })
}

/// Ends the helper conversation for `cookie`, if one runs.
fn end_helper(helper: &mut Option<HelperSession>, cookie: &str) {
    if let Some(session) = helper.take_if(|session| session.cookie == cookie) {
        session.send(HelperInput::Cancel);
    }
}

/// The locale polkitd should use for its messages: `LC_ALL` wins over
/// `LC_MESSAGES` and `LANG`, as POSIX orders them.
fn session_locale(var: impl Fn(&str) -> Option<String>) -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(var)
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| "C".into())
}

fn take_pending(pending: &mut Option<(String, Message)>, cookie: &str) -> Option<Message> {
    pending.take_if(|(c, _)| c == cookie).map(|(_, msg)| msg)
}

fn handle_polkit_call(
    bus: &mut Bus,
    call: &Message,
    pending: &mut Option<(String, Message)>,
    helper: &mut Option<HelperSession>,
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
            if let Some(old) = helper.take() {
                old.send(HelperInput::Cancel);
            }
            if let Some((_, prev)) = pending.replace((cookie.clone(), call.clone())) {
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
            end_helper(helper, &cookie);
            if let Some(msg) = take_pending(pending, &cookie) {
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
    crystal_ui::dbus::system::login_session_id(
        bus,
        std::process::id(),
        std::time::Duration::from_secs(2),
    )
}

fn default_identities() -> Vec<String> {
    if let Ok(name) = crystal_sys::users::current_name() {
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
    let current = crystal_sys::users::current_name().ok();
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
    crystal_sys::users::by_uid(uid).ok().map(|user| user.name)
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

/// Verifies `cookie` for `username`, answering the first PAM prompt with
/// `password` and asking the user for any later one: through polkitd's
/// helper socket when it exists, else the setuid helper binary.
fn run_polkit_helper(
    username: &str,
    cookie: &str,
    password: SecretString,
    link: &HelperLink,
) -> Result<(), String> {
    if Path::new(HELPER_SOCKET).exists() {
        return run_socket_helper(username, cookie, password, link);
    }
    run_setuid_helper(username, cookie, password, link)
}

/// Connects to [`HELPER_SOCKET`], which systemd serves with a fresh root
/// helper per connection. Dropping the stream ends that helper.
fn run_socket_helper(
    username: &str,
    cookie: &str,
    password: SecretString,
    link: &HelperLink,
) -> Result<(), String> {
    let mut stream = crystal_sys::net::UnixStream::connect(HELPER_SOCKET)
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
    converse(&mut stream, &mut writer, cookie, password, link)
}

/// Runs the setuid `polkit-agent-helper-1 <username>` (polkit 125 and
/// earlier). The helper is killed when the conversation ends early, and
/// always reaped.
fn run_setuid_helper(
    username: &str,
    cookie: &str,
    password: SecretString,
    link: &HelperLink,
) -> Result<(), String> {
    let helper = resolve_helper().map_err(|e| e.to_string())?;
    let mut child = crystal_sys::process::spawn(
        Command::new(helper)
            .arg(username)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null()),
    )
    .map_err(|e| format!("Could not start authentication helper: {e}"))?;

    let outcome = match (child.stdin.take(), child.stdout.take()) {
        (Some(mut stdin), Some(mut stdout)) => {
            converse(&mut stdout, &mut stdin, cookie, password, link)
        }
        _ => Err("Helper pipes unavailable".to_owned()),
    };
    if outcome.is_err() {
        // A helper still waiting on PAM (a key touch, a second prompt)
        // would otherwise stay. Its real user is ours, so it may be killed.
        let _ = child.kill();
    }
    let _ = child.wait();
    outcome
}

/// What the agent sends a running helper conversation.
enum HelperInput {
    /// The user's answer to the prompt last shown.
    Answer(SecretString),
    /// The dialog was cancelled: end the helper.
    Cancel,
}

/// The agent's side of one running helper conversation.
struct HelperSession {
    cookie: String,
    input: Sender<HelperInput>,
    waker: Arc<Waker>,
}

impl HelperSession {
    fn send(&self, input: HelperInput) {
        let _ = self.input.send(input);
        self.waker.wake();
    }
}

/// The helper thread's side: input from the agent, and events for the
/// shell.
struct HelperLink {
    input: Receiver<HelperInput>,
    waker: Arc<Waker>,
    events: Sender<PolkitEvent>,
    shell_waker: Arc<Waker>,
}

impl HelperLink {
    fn notify(&self, event: PolkitEvent) {
        let _ = self.events.send(event);
        self.shell_waker.wake();
    }
}

/// Longest a whole helper conversation may take, the user's answers
/// included. Past it the helper is ended and the dialog shows an error.
const HELPER_DEADLINE: Duration = Duration::from_secs(300);

/// Longest line the helper may send.
const MAX_HELPER_LINE: usize = 4096;

/// One line of the `polkit-agent-helper-1` protocol.
#[derive(Debug, PartialEq, Eq)]
enum HelperLine {
    Prompt { text: String, echo: bool },
    Info(String),
    Error(String),
    Success,
    Failure,
    Other,
}

fn parse_helper_line(line: &str) -> HelperLine {
    let line = line.trim_end_matches(['\r', '\n']);
    let rest = |prefix: &str| {
        line.strip_prefix(prefix)
            .map(|rest| rest.strip_prefix(' ').unwrap_or(rest).to_owned())
    };
    if line.trim() == "SUCCESS" {
        HelperLine::Success
    } else if line.trim() == "FAILURE" {
        HelperLine::Failure
    } else if let Some(text) = rest("PAM_PROMPT_ECHO_OFF") {
        HelperLine::Prompt { text, echo: false }
    } else if let Some(text) = rest("PAM_PROMPT_ECHO_ON") {
        HelperLine::Prompt { text, echo: true }
    } else if let Some(text) = rest("PAM_ERROR_MSG") {
        HelperLine::Error(text.trim().to_owned())
    } else if let Some(text) = rest("PAM_TEXT_INFO") {
        HelperLine::Info(text.trim().to_owned())
    } else {
        HelperLine::Other
    }
}

/// Speaks the line-based `polkit-agent-helper-1` protocol: sends the
/// cookie, answers the first prompt with `password`, shows every later
/// prompt and PAM message in the dialog and waits for the user's answer.
/// Sleeps in `poll::wait` on the helper and the agent's waker, never past
/// [`HELPER_DEADLINE`]; a cancel ends it at once.
fn converse<R: Read + AsFd, W: Write>(
    reader: &mut R,
    writer: &mut W,
    cookie: &str,
    password: SecretString,
    link: &HelperLink,
) -> Result<(), String> {
    let deadline = Instant::now() + HELPER_DEADLINE;
    send_line(writer, cookie.as_bytes())?;
    let mut first = Some(password);
    let mut waiting = false;
    let mut pending: Vec<u8> = Vec::new();
    let mut last_error: Option<String> = None;
    loop {
        while !waiting && let Some(end) = pending.iter().position(|&byte| byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            match parse_helper_line(&String::from_utf8_lossy(&line)) {
                HelperLine::Success => return Ok(()),
                HelperLine::Failure => {
                    return Err(
                        last_error.unwrap_or_else(|| "Incorrect password, please try again".into())
                    );
                }
                HelperLine::Error(text) if !text.is_empty() => {
                    link.notify(PolkitEvent::Message {
                        cookie: cookie.to_owned(),
                        text: text.clone(),
                        error: true,
                    });
                    last_error = Some(text);
                }
                HelperLine::Info(text) if !text.is_empty() => {
                    link.notify(PolkitEvent::Message {
                        cookie: cookie.to_owned(),
                        text,
                        error: false,
                    });
                }
                HelperLine::Prompt { text, echo } => match first.take() {
                    Some(answer) => send_line(writer, answer.as_bytes())?,
                    None => {
                        waiting = true;
                        link.notify(PolkitEvent::Prompt {
                            cookie: cookie.to_owned(),
                            text,
                            echo,
                        });
                    }
                },
                _ => {}
            }
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|left| !left.is_zero())
            .ok_or_else(|| "Authentication timed out".to_owned())?;
        let (output, woken) = {
            let mut fds = [
                PollFd::readable(reader.as_fd()),
                PollFd::readable(link.waker.as_fd()),
            ];
            crystal_sys::poll::wait(&mut fds, Some(remaining))
                .map_err(|e| format!("Helper wait failed: {e}"))?;
            (fds[0].is_ready(), fds[1].is_ready())
        };
        if woken {
            let _ = link.waker.drain();
            loop {
                match link.input.try_recv() {
                    Ok(HelperInput::Answer(answer)) if waiting => {
                        waiting = false;
                        send_line(writer, answer.as_bytes())?;
                    }
                    Ok(HelperInput::Answer(_)) => {}
                    Ok(HelperInput::Cancel) | Err(mpsc::TryRecvError::Disconnected) => {
                        return Err("Authentication cancelled".into());
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
        }
        if output {
            let mut chunk = [0; 512];
            let read = match reader.read(&mut chunk) {
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(format!("Helper read failed: {error}")),
            };
            if read == 0 {
                return Err(last_error.unwrap_or_else(|| "Authentication failed".into()));
            }
            pending.extend_from_slice(&chunk[..read]);
            if pending.len() > MAX_HELPER_LINE {
                return Err("The authentication helper sent too much".into());
            }
        }
    }
}

/// Writes `bytes` and a line break in two writes, so a secret is never
/// copied into a formatting buffer.
fn send_line<W: Write>(writer: &mut W, bytes: &[u8]) -> Result<(), String> {
    writer
        .write_all(bytes)
        .and_then(|()| writer.write_all(b"\n"))
        .and_then(|()| writer.flush())
        .map_err(|e| format!("Helper write failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A helper link for tests, with the agent's and the shell's ends.
    fn test_link() -> (HelperLink, HelperSession, Receiver<PolkitEvent>) {
        let waker = Arc::new(Waker::new().unwrap());
        let (input, input_rx) = mpsc::channel();
        let (events, events_rx) = mpsc::channel();
        let link = HelperLink {
            input: input_rx,
            waker: Arc::clone(&waker),
            events,
            shell_waker: Arc::new(Waker::new().unwrap()),
        };
        let session = HelperSession {
            cookie: "cookie-42".into(),
            input,
            waker,
        };
        (link, session, events_rx)
    }

    /// Runs [`converse`] against a scripted helper on the other end of a
    /// socket pair. `script` reads what the agent wrote and answers.
    fn run_conversation(
        link: HelperLink,
        script: impl FnOnce(
            &mut std::io::BufReader<crystal_sys::net::UnixStream>,
            &mut crystal_sys::net::UnixStream,
        ) + Send
        + 'static,
    ) -> Result<(), String> {
        let (mut ours, theirs) = crystal_sys::net::UnixStream::pair().unwrap();
        let helper = std::thread::spawn(move || {
            let mut writer = theirs.try_clone().unwrap();
            let mut reader = std::io::BufReader::new(theirs);
            script(&mut reader, &mut writer);
        });
        let mut writer = ours.try_clone().unwrap();
        let outcome = converse(
            &mut ours,
            &mut writer,
            "cookie-42",
            SecretString::new("s3cret".into()),
            &link,
        );
        drop((ours, writer));
        helper.join().unwrap();
        outcome
    }

    fn read_line(reader: &mut impl std::io::BufRead) -> String {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        line
    }

    #[test]
    fn helper_lines_parse() {
        assert_eq!(
            parse_helper_line("PAM_PROMPT_ECHO_OFF Password: \n"),
            HelperLine::Prompt {
                text: "Password: ".into(),
                echo: false
            }
        );
        assert_eq!(
            parse_helper_line("PAM_TEXT_INFO Touch your key"),
            HelperLine::Info("Touch your key".into())
        );
        assert_eq!(parse_helper_line("SUCCESS\n"), HelperLine::Success);
        assert_eq!(parse_helper_line("FAILURE"), HelperLine::Failure);
        assert_eq!(parse_helper_line("junk"), HelperLine::Other);
    }

    #[test]
    fn conversation_succeeds_and_fails() {
        let (link, _session, _events) = test_link();
        let outcome = run_conversation(link, |reader, writer| {
            assert_eq!(read_line(reader), "cookie-42\n");
            writer
                .write_all(b"PAM_PROMPT_ECHO_OFF Password: \n")
                .unwrap();
            assert_eq!(read_line(reader), "s3cret\n");
            writer.write_all(b"SUCCESS\n").unwrap();
        });
        assert_eq!(outcome, Ok(()));

        let (link, _session, events) = test_link();
        let outcome = run_conversation(link, |reader, writer| {
            read_line(reader);
            writer
                .write_all(b"PAM_PROMPT_ECHO_OFF Password: \nPAM_ERROR_MSG Bad password\n")
                .unwrap();
            read_line(reader);
            writer.write_all(b"FAILURE\n").unwrap();
        });
        assert_eq!(outcome, Err("Bad password".into()));
        assert!(matches!(
            events.try_recv(),
            Ok(PolkitEvent::Message { error: true, .. })
        ));
    }

    #[test]
    fn conversation_asks_the_user_for_a_second_prompt() {
        let (link, session, events) = test_link();
        let answerer = std::thread::spawn(move || {
            let mut seen = Vec::new();
            loop {
                match events.recv().unwrap() {
                    PolkitEvent::Prompt { text, echo, .. } => {
                        assert_eq!((text.as_str(), echo), ("Code: ", true));
                        session.send(HelperInput::Answer(SecretString::new("123456".into())));
                        // Keep the session: a dropped one reads as a cancel.
                        return (seen, session);
                    }
                    PolkitEvent::Message { text, error, .. } => seen.push((text, error)),
                    other => panic!("unexpected {other:?}"),
                }
            }
        });
        let outcome = run_conversation(link, |reader, writer| {
            read_line(reader);
            writer
                .write_all(b"PAM_PROMPT_ECHO_OFF Password: \n")
                .unwrap();
            assert_eq!(read_line(reader), "s3cret\n");
            writer
                .write_all(b"PAM_TEXT_INFO Touch your key\nPAM_PROMPT_ECHO_ON Code: \n")
                .unwrap();
            assert_eq!(read_line(reader), "123456\n");
            writer.write_all(b"SUCCESS\n").unwrap();
        });
        assert_eq!(outcome, Ok(()));
        assert_eq!(
            answerer.join().unwrap().0,
            vec![("Touch your key".to_owned(), false)]
        );
    }

    #[test]
    fn cancel_ends_a_conversation_waiting_on_the_helper() {
        let (link, session, _events) = test_link();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            session.send(HelperInput::Cancel);
        });
        let outcome = run_conversation(link, move |reader, writer| {
            read_line(reader);
            // A PAM module waiting for a key touch: say nothing more until
            // the agent hangs up.
            writer.write_all(b"PAM_TEXT_INFO Touch your key\n").unwrap();
            assert_eq!(read_line(reader), "", "the agent closed the socket");
            let _ = done_tx.send(());
        });
        canceller.join().unwrap();
        assert_eq!(outcome, Err("Authentication cancelled".into()));
        assert!(done_rx.try_recv().is_ok());
    }

    #[test]
    fn locale_prefers_lc_all() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            }
        };
        assert_eq!(
            session_locale(env(&[("LANG", "en_GB.UTF-8"), ("LC_ALL", "de_DE.UTF-8")])),
            "de_DE.UTF-8"
        );
        assert_eq!(
            session_locale(env(&[("LANG", "en_GB.UTF-8"), ("LC_ALL", "")])),
            "en_GB.UTF-8"
        );
        assert_eq!(session_locale(env(&[])), "C");
    }

    #[test]
    fn modal_typing_and_retry_flow() {
        let mut modal = PolkitModal::new(AuthRequest {
            action_id: "org.freedesktop.Flatpak.app-install".into(),
            message: "Authentication is required to install software".into(),
            cookie: "c1".into(),
            identities: vec!["alice".into(), "root".into()],
        });
        let typed = |modal: &PolkitModal| modal.password.with_text(|text| text.to_owned());
        let key = |key: Key, code: u32, text: Option<char>| KeyEvent {
            code,
            key,
            text,
            pressed: true,
            mapped: text,
            shortcut: None,
            modifiers: Default::default(),
        };
        let mut cx = UpdateCx::detached(crystal_ui::SurfaceId::PRIMARY);
        assert_eq!(modal.username(), "alice");
        assert!(modal.password.is_masked());
        assert!(modal.type_text("pass\nignored"));
        assert_eq!(typed(&modal), "pass");
        let (redraw, msg) = modal.key(&key(Key::Backspace, 14, None), &mut cx);
        assert_eq!((redraw, msg), (Redraw::View, None));
        assert_eq!(typed(&modal), "pas");
        let (_, msg) = modal.key(&key(Key::Raw(0), 0, Some('s')), &mut cx);
        assert_eq!(msg, None);
        assert_eq!(typed(&modal), "pass");

        // The field holds at most MAX_PASSWORD bytes.
        assert!(!modal.type_text(&"x".repeat(MAX_PASSWORD)));
        assert!(modal.type_text(&"x".repeat(MAX_PASSWORD - 4)));
        assert!(!modal.type_text("x"));
        assert_eq!(typed(&modal).len(), MAX_PASSWORD);

        let (_, msg) = modal.key(&key(Key::Enter, 28, None), &mut cx);
        assert_eq!(msg, Some(PolkitMsg::Submit));
        let secret = modal.take_password();
        assert_eq!(secret.len(), MAX_PASSWORD);
        assert_eq!(typed(&modal), "");

        modal.toggle_reveal();
        assert!(modal.type_text("again"));
        modal.fail("Incorrect password".into());
        assert_eq!(typed(&modal), "");
        assert!(!modal.password.is_masked(), "a retry keeps the field shown");
        assert_eq!(modal.error.as_deref(), Some("Incorrect password"));

        modal.next_identity();
        assert_eq!(modal.username(), "root");
        assert_eq!(modal.error, None);

        // A second PAM prompt relabels the field and fixes the identity.
        modal.submitted();
        modal.ask("Verification code: ".into(), true);
        assert!(!modal.busy && !modal.password.is_masked());
        assert_eq!(modal.prompt.as_deref(), Some("Verification code"));
        modal.next_identity();
        assert_eq!(modal.username(), "root", "fixed while the helper runs");
        modal.message("Touch your key".into(), false);
        assert_eq!(modal.info.as_deref(), Some("Touch your key"));
        modal.fail("Timed out".into());
        assert_eq!(
            (modal.prompt.as_deref(), modal.info.as_deref()),
            (None, None)
        );
    }
}
