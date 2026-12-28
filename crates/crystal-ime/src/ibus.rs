//! IBus through its portal on the session bus
//! (`org.freedesktop.portal.IBus`, the same input context interface
//! sandboxed apps use), so `crystal-ime` never needs IBus's private bus.
//! The lookup table goes to the client (`IBUS_CAP_LOOKUP_TABLE`), and
//! `crystal-ime` draws it.

use crate::engine::{
    Candidates, ContentType, Engine, Event, HINT_AUTO_CAPITALIZATION, HINT_COMPLETION,
    HINT_LOWERCASE, HINT_SENSITIVE_DATA, HINT_SPELLCHECK, HINT_TITLECASE, HINT_UPPERCASE,
    PURPOSE_DATE, PURPOSE_DATETIME, PURPOSE_TERMINAL, PURPOSE_TIME, PageDirection, Preedit, Reply,
    byte_of_char, changed_owner, chars_before, context_call, context_path, engine_bus,
    owner_changed, send_key, trusted_owner,
};
use crystal_sys::fd::{AsFd, BorrowedFd, OwnedFd};
use crystal_ui::dbus::{Bus, Kind, Message, Value};
use std::io;
use std::time::Duration;

const SERVICE: &str = "org.freedesktop.portal.IBus";
const PORTAL_PATH: &str = "/org/freedesktop/IBus";
const PORTAL_INTERFACE: &str = "org.freedesktop.IBus.Portal";
const CONTEXT_INTERFACE: &str = "org.freedesktop.IBus.InputContext";
const SERVICE_INTERFACE: &str = "org.freedesktop.IBus.Service";
/// The binary that may own [`SERVICE`].
const BINARIES: &[&str] = &["ibus-portal"];

// IBusCapabilite.
const CAP_PREEDIT_TEXT: u32 = 1 << 0;
const CAP_AUXILIARY_TEXT: u32 = 1 << 1;
const CAP_LOOKUP_TABLE: u32 = 1 << 2;
const CAP_FOCUS: u32 = 1 << 3;
const CAP_SURROUNDING_TEXT: u32 = 1 << 5;
const CAPABILITIES: u32 =
    CAP_PREEDIT_TEXT | CAP_AUXILIARY_TEXT | CAP_LOOKUP_TABLE | CAP_FOCUS | CAP_SURROUNDING_TEXT;
/// `IBUS_RELEASE_MASK`.
const RELEASE_MASK: u32 = 1 << 30;

// GtkInputPurpose and GtkInputHints, which IBus uses.
const GTK_PURPOSE_TERMINAL: u32 = 10;
const GTK_HINT_SPELLCHECK: u32 = 1 << 0;
const GTK_HINT_WORD_COMPLETION: u32 = 1 << 2;
const GTK_HINT_LOWERCASE: u32 = 1 << 3;
const GTK_HINT_UPPERCASE_CHARS: u32 = 1 << 4;
const GTK_HINT_UPPERCASE_WORDS: u32 = 1 << 5;
const GTK_HINT_UPPERCASE_SENTENCES: u32 = 1 << 6;
const GTK_HINT_PRIVATE: u32 = 1 << 11;

/// IBus's purpose and hints for a text field of `content`.
pub fn gtk_content_type(content: ContentType) -> (u32, u32) {
    let purpose = match content.purpose {
        PURPOSE_TERMINAL => GTK_PURPOSE_TERMINAL,
        PURPOSE_DATE | PURPOSE_TIME | PURPOSE_DATETIME => 0,
        // The rest share GTK's numbering (free form to PIN).
        purpose if purpose <= 9 => purpose,
        _ => 0,
    };
    let mut hints = 0;
    for (hint, gtk) in [
        (HINT_SPELLCHECK, GTK_HINT_SPELLCHECK),
        (HINT_COMPLETION, GTK_HINT_WORD_COMPLETION),
        (HINT_LOWERCASE, GTK_HINT_LOWERCASE),
        (HINT_UPPERCASE, GTK_HINT_UPPERCASE_CHARS),
        (HINT_TITLECASE, GTK_HINT_UPPERCASE_WORDS),
        (HINT_AUTO_CAPITALIZATION, GTK_HINT_UPPERCASE_SENTENCES),
        (HINT_SENSITIVE_DATA, GTK_HINT_PRIVATE),
    ] {
        if content.hint & hint != 0 {
            hints |= gtk;
        }
    }
    (purpose, hints)
}

/// An `IBusText` holding `text`.
fn text_value(text: &str) -> Value {
    let empty = || Value::Dict {
        key: "s".into(),
        value: "v".into(),
        entries: Vec::new(),
    };
    Value::variant(Value::Struct(vec![
        Value::str("IBusText"),
        empty(),
        Value::str(text),
        Value::variant(Value::Struct(vec![
            Value::str("IBusAttrList"),
            empty(),
            Value::Array {
                item: "v".into(),
                items: Vec::new(),
            },
        ])),
    ]))
}

/// The string of a serialized `IBusText`.
pub fn text_of(value: &Value) -> Option<String> {
    let fields = value.unvariant().fields();
    (fields.first()?.as_str()? == "IBusText").then(|| fields.get(2)?.as_str().map(str::to_owned))?
}

/// The page of a serialized `IBusLookupTable` that holds its cursor.
pub fn table_of(value: &Value) -> Option<Candidates> {
    let fields = value.unvariant().fields();
    if fields.first()?.as_str()? != "IBusLookupTable" {
        return None;
    }
    let page_size = fields.get(2)?.as_u32()?.clamp(1, 16) as usize;
    let cursor = fields.get(3)?.as_u32()? as usize;
    let cursor_visible = fields.get(4)?.as_bool()?;
    let candidates = fields.get(7)?.items();
    let labels = fields.get(8).map(Value::items).unwrap_or(&[]);
    let start = cursor / page_size * page_size;
    if start >= candidates.len() {
        return Some(Candidates {
            selected: None,
            items: Vec::new(),
            aux: String::new(),
            has_previous: !candidates.is_empty(),
            has_next: false,
        });
    }
    let end = start.saturating_add(page_size).min(candidates.len());
    let items = (start..end)
        .filter_map(|index| {
            let text = text_of(&candidates[index])?;
            let label = labels
                .get(index - start)
                .and_then(text_of)
                .filter(|label| !label.is_empty())
                .unwrap_or_else(|| ((index - start + 1) % 10).to_string());
            Some((label, text))
        })
        .collect::<Vec<_>>();
    Some(Candidates {
        selected: cursor_visible
            .then_some(cursor - start)
            .filter(|&i| i < items.len()),
        items,
        aux: String::new(),
        has_previous: start > 0,
        has_next: end < candidates.len(),
    })
}

/// What IBus showed; IBus sends text, table, and auxiliary text apart.
#[derive(Default)]
struct Shown {
    preedit: Preedit,
    preedit_visible: bool,
    table: Option<Candidates>,
    table_visible: bool,
    aux: String,
    aux_visible: bool,
}

impl Shown {
    fn preedit(&self) -> Event {
        Event::Preedit(if self.preedit_visible {
            self.preedit.clone()
        } else {
            Preedit::default()
        })
    }

    fn candidates(&self) -> Event {
        let aux = if self.aux_visible {
            self.aux.clone()
        } else {
            String::new()
        };
        let table = self.table.clone().filter(|_| self.table_visible);
        Event::Candidates(match table {
            Some(mut table) => {
                table.aux = aux;
                Some(table)
            }
            None if !aux.is_empty() => Some(Candidates {
                aux,
                ..Candidates::default()
            }),
            None => None,
        })
    }

    /// Applies a context signal; returns what changed.
    fn apply(&mut self, message: &Message) -> Option<Event> {
        let args = &message.args;
        match message.member.as_str() {
            "CommitText" => Some(Event::Commit(text_of(args.first()?)?)),
            "UpdatePreeditText" | "UpdatePreeditTextWithMode" => {
                let text = text_of(args.first()?)?;
                let cursor = args.get(1)?.as_u32()? as usize;
                let byte = byte_of_char(&text, cursor);
                self.preedit = Preedit {
                    cursor: Some((byte, byte)),
                    text,
                };
                self.preedit_visible = args.get(2)?.as_bool()?;
                Some(self.preedit())
            }
            "ShowPreeditText" | "HidePreeditText" => {
                self.preedit_visible = message.member == "ShowPreeditText";
                Some(self.preedit())
            }
            "UpdateLookupTable" => {
                self.table = table_of(args.first()?);
                self.table_visible = args.get(1)?.as_bool()?;
                Some(self.candidates())
            }
            "ShowLookupTable" | "HideLookupTable" => {
                self.table_visible = message.member == "ShowLookupTable";
                Some(self.candidates())
            }
            "UpdateAuxiliaryText" => {
                self.aux = text_of(args.first()?)?;
                self.aux_visible = args.get(1)?.as_bool()?;
                Some(self.candidates())
            }
            "ShowAuxiliaryText" | "HideAuxiliaryText" => {
                self.aux_visible = message.member == "ShowAuxiliaryText";
                Some(self.candidates())
            }
            "ForwardKeyEvent" => {
                let state = args.get(2)?.as_u32()?;
                Some(Event::Forward {
                    keysym: args.first()?.as_u32()?,
                    state: state & !RELEASE_MASK,
                    release: state & RELEASE_MASK != 0,
                })
            }
            "DeleteSurroundingText" => Some(Event::DeleteSurrounding {
                offset: i32::try_from(args.first()?.as_i64()?).ok()?,
                length: args.get(1)?.as_u32()?,
            }),
            _ => None,
        }
    }
}

/// A running `ibus-x11` helper and its exit notifier. Dropping it kills
/// and reaps the child if it is still running.
struct X11Server {
    display: String,
    child: std::process::Child,
    exit: OwnedFd,
}

impl X11Server {
    fn spawn(display: &str, program: &str, address: &str) -> io::Result<Self> {
        let mut command = std::process::Command::new(program);
        command
            .env("DISPLAY", display)
            .env("IBUS_ADDRESS", address)
            .stdin(std::process::Stdio::null());
        let mut child = crystal_sys::process::spawn(&mut command)?;
        match crystal_sys::process::exit_notifier(&child) {
            Ok(exit) => Ok(Self {
                display: display.to_owned(),
                child,
                exit,
            }),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }

    fn exited(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for X11Server {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

pub struct Ibus {
    bus: Bus,
    /// The unique name of [`SERVICE`]'s owner, once checked to be
    /// `ibus-portal`.
    owner: Option<String>,
    context: Option<String>,
    creating: Option<u32>,
    shown: Shown,
    /// Candidates are picked and paged by sending their keys; the answers
    /// to those are dropped.
    own_keys: Vec<u32>,
    /// IBus's XIM server for X11 apps, on the display it serves.
    x11: Option<X11Server>,
}

/// Where distributions install IBus's XIM server.
const IBUS_X11: &[&str] = &[
    "/usr/lib/ibus/ibus-x11",
    "/usr/libexec/ibus-x11",
    "/usr/lib/x86_64-linux-gnu/ibus/ibus-x11",
    "/usr/lib/aarch64-linux-gnu/ibus/ibus-x11",
];

/// IBus's own bus address (`ibus address`), which `ibus-x11` needs.
fn ibus_address() -> io::Result<String> {
    let mut command = std::process::Command::new("ibus");
    command
        .arg("address")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let output = crystal_sys::process::spawn(&mut command)?.wait_with_output()?;
    let address = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() || !address.starts_with("unix:") {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "IBus is not running",
        ));
    }
    Ok(address)
}

impl Ibus {
    pub fn open() -> io::Result<Self> {
        let mut bus = engine_bus(SERVICE, CONTEXT_INTERFACE)?;
        // D-Bus activation starts the portal (and IBus with it).
        let owner = trusted_owner(&mut bus, SERVICE, BINARIES, true).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "IBus's portal is not running from a root-owned ibus-portal",
            )
        })?;
        let mut ibus = Self {
            bus,
            owner: Some(owner.clone()),
            context: None,
            creating: None,
            shown: Shown::default(),
            own_keys: Vec::new(),
            x11: None,
        };
        let reply = ibus.bus.call_wait(
            &owner,
            PORTAL_PATH,
            PORTAL_INTERFACE,
            "CreateInputContext",
            &[Value::str("crystal-ime")],
            Duration::from_secs(5),
        )?;
        ibus.created(&reply)?;
        Ok(ibus)
    }

    fn created(&mut self, reply: &Message) -> io::Result<()> {
        self.context = Some(context_path(reply)?);
        self.shown = Shown::default();
        self.call("SetCapabilities", &[Value::U32(CAPABILITIES)])
    }

    fn call(&mut self, member: &str, args: &[Value]) -> io::Result<()> {
        context_call(
            &mut self.bus,
            self.owner.as_deref(),
            self.context.as_deref(),
            CONTEXT_INTERFACE,
            member,
            args,
        )
    }

    /// Presses and releases a key the engine reads as a command.
    fn tap(&mut self, keysym: u32, keycode: u32) -> io::Result<()> {
        for release in [false, true] {
            let serial = self.process_key(keysym, keycode, 0, release)?;
            self.own_keys.push(serial);
        }
        if self.own_keys.len() > 64 {
            self.own_keys.drain(..32);
        }
        Ok(())
    }
}

/// `ProcessKeyEvent` arguments: IBus takes evdev keycodes and marks a
/// release in the state mask.
fn key_args(keysym: u32, keycode: u32, state: u32, release: bool) -> [Value; 3] {
    let state = if release { state | RELEASE_MASK } else { state };
    [Value::U32(keysym), Value::U32(keycode), Value::U32(state)]
}

impl Drop for Ibus {
    fn drop(&mut self) {
        self.x11 = None;
        if let (Some(owner), Some(path)) = (self.owner.as_deref(), self.context.take()) {
            let _ = self
                .bus
                .call_no_reply(owner, &path, SERVICE_INTERFACE, "Destroy", &[]);
        }
    }
}

impl Engine for Ibus {
    fn bus(&self) -> &Bus {
        &self.bus
    }

    fn focus_in(&mut self) -> io::Result<()> {
        self.call("FocusIn", &[])
    }

    fn focus_out(&mut self) -> io::Result<()> {
        self.call("FocusOut", &[])
    }

    fn reset(&mut self) -> io::Result<()> {
        self.call("Reset", &[])
    }

    fn set_surrounding(&mut self, text: &str, cursor: usize, anchor: usize) -> io::Result<()> {
        let (cursor, anchor) = (chars_before(text, cursor), chars_before(text, anchor));
        self.call(
            "SetSurroundingText",
            &[text_value(text), Value::U32(cursor), Value::U32(anchor)],
        )
    }

    fn set_content_type(&mut self, content: ContentType) -> io::Result<()> {
        let (purpose, hints) = gtk_content_type(content);
        self.call("SetContentType", &[Value::U32(purpose), Value::U32(hints)])
    }

    fn process_key(
        &mut self,
        keysym: u32,
        keycode: u32,
        state: u32,
        release: bool,
    ) -> io::Result<u32> {
        send_key(
            &mut self.bus,
            self.owner.as_deref(),
            self.context.as_deref(),
            CONTEXT_INTERFACE,
            "IBus",
            &key_args(keysym, keycode, state, release),
        )
    }

    fn select_candidate(&mut self, index: usize) -> io::Result<()> {
        // The candidate's label key (1-9, then 0) picks it.
        if index >= 10 {
            return Ok(());
        }
        let digit = (index + 1) % 10;
        let keycode = if digit == 0 { 11 } else { 1 + digit as u32 };
        self.tap(u32::from(b'0') + digit as u32, keycode)
    }

    fn page(&mut self, direction: PageDirection) -> io::Result<()> {
        // XK_Page_Down / XK_Page_Up and their evdev codes.
        match direction {
            PageDirection::Next => self.tap(0xff56, 109),
            PageDirection::Previous => self.tap(0xff55, 104),
        }
    }

    fn serve_x11(&mut self, display: &str) -> io::Result<()> {
        if self
            .x11
            .as_mut()
            .is_some_and(|x11| x11.display == display && !x11.exited())
        {
            return Ok(());
        }
        // Drop kills and reaps any previous server before spawning a new one.
        self.x11 = None;
        let program = IBUS_X11
            .iter()
            .find(|path| std::path::Path::new(path).is_file())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "ibus-x11 is not installed"))?;
        let address = ibus_address()?;
        self.x11 = Some(X11Server::spawn(display, program, &address)?);
        Ok(())
    }

    fn child_fd(&self) -> Option<BorrowedFd<'_>> {
        self.x11.as_ref().map(|x11| x11.exit.as_fd())
    }

    fn reap(&mut self) {
        if self.x11.as_mut().is_some_and(X11Server::exited) {
            self.x11 = None;
        }
    }

    fn read(&mut self) -> io::Result<Vec<Reply>> {
        self.reap();
        let mut replies = Vec::new();
        for message in self.bus.receive()? {
            if owner_changed(&message, SERVICE) {
                self.context = None;
                self.shown = Shown::default();
                self.creating = None;
                self.owner = changed_owner(&mut self.bus, &message, BINARIES);
                if let Some(owner) = self.owner.clone() {
                    self.creating = Some(self.bus.call(
                        &owner,
                        PORTAL_PATH,
                        PORTAL_INTERFACE,
                        "CreateInputContext",
                        &[Value::str("crystal-ime")],
                    )?);
                }
                replies.push(Reply::Restarted);
                continue;
            }
            match message.kind {
                Some(Kind::Return | Kind::Error) => {
                    let Some(serial) = message.reply_serial else {
                        continue;
                    };
                    if Some(serial) == self.creating {
                        self.creating = None;
                        if message.kind == Some(Kind::Return) {
                            self.created(&message)?;
                            replies.push(Reply::Restarted);
                        }
                        continue;
                    }
                    if let Some(index) = self.own_keys.iter().position(|&s| s == serial) {
                        self.own_keys.swap_remove(index);
                        continue;
                    }
                    let handled = message.kind == Some(Kind::Return)
                        && message.args.first().and_then(Value::as_bool) == Some(true);
                    replies.push(Reply::Key { serial, handled });
                }
                Some(Kind::Signal)
                    if message.interface == CONTEXT_INTERFACE
                        && self.owner.as_deref() == Some(message.sender.as_str())
                        && self.context.as_deref() == Some(message.path.as_str()) =>
                {
                    if let Some(event) = self.shown.apply(&message) {
                        replies.push(Reply::Event(event));
                    }
                }
                _ => {}
            }
        }
        Ok(replies)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signal(member: &str, args: Vec<Value>) -> Message {
        Message {
            kind: Some(Kind::Signal),
            interface: CONTEXT_INTERFACE.into(),
            member: member.into(),
            args,
            ..Message::default()
        }
    }

    fn table(candidates: &[&str], page_size: u32, cursor: u32) -> Value {
        Value::variant(Value::Struct(vec![
            Value::str("IBusLookupTable"),
            Value::Dict {
                key: "s".into(),
                value: "v".into(),
                entries: Vec::new(),
            },
            Value::U32(page_size),
            Value::U32(cursor),
            Value::Bool(true),
            Value::Bool(false),
            Value::I32(0),
            Value::Array {
                item: "v".into(),
                items: candidates.iter().map(|c| text_value(c)).collect(),
            },
            Value::Array {
                item: "v".into(),
                items: Vec::new(),
            },
        ]))
    }

    #[test]
    fn keys_carry_evdev_keycodes_and_a_release_mask() {
        assert_eq!(
            key_args(0x61, 30, 4, false),
            [Value::U32(0x61), Value::U32(30), Value::U32(4)]
        );
        assert_eq!(
            key_args(0x61, 30, 4, true),
            [
                Value::U32(0x61),
                Value::U32(30),
                Value::U32(4 | RELEASE_MASK)
            ]
        );
    }

    #[test]
    fn texts_round_trip_and_tables_show_the_cursor_page() {
        assert_eq!(text_of(&text_value("日本")), Some("日本".into()));
        assert_eq!(text_of(&Value::str("x")), None);
        let page = table_of(&table(&["a", "b", "c", "d", "e"], 2, 3)).unwrap();
        assert_eq!(
            page.items,
            vec![("1".into(), "c".into()), ("2".into(), "d".into())]
        );
        assert_eq!(page.selected, Some(1));
        assert!(page.has_previous && page.has_next);
        let last = table_of(&table(&["a", "b", "c", "d", "e"], 2, 4)).unwrap();
        assert_eq!(last.items, vec![("1".into(), "e".into())]);
        assert!(!last.has_next);
        // An out-of-range cursor does not overflow or slice past the list.
        let past = table_of(&table(&["a", "b"], 2, u32::MAX)).unwrap();
        assert!(past.items.is_empty());
        assert_eq!(past.selected, None);
    }

    #[test]
    fn signals_keep_the_shown_state() {
        let mut shown = Shown::default();
        assert_eq!(
            shown.apply(&signal(
                "UpdatePreeditText",
                vec![text_value("にほ"), Value::U32(1), Value::Bool(true)]
            )),
            Some(Event::Preedit(Preedit {
                text: "にほ".into(),
                cursor: Some((3, 3)),
            }))
        );
        assert_eq!(
            shown.apply(&signal("HidePreeditText", vec![])),
            Some(Event::Preedit(Preedit::default()))
        );
        let Some(Event::Candidates(Some(list))) = shown.apply(&signal(
            "UpdateLookupTable",
            vec![table(&["日本", "二本"], 5, 0), Value::Bool(true)],
        )) else {
            panic!()
        };
        assert_eq!(list.items.len(), 2);
        assert_eq!(
            shown.apply(&signal("HideLookupTable", vec![])),
            Some(Event::Candidates(None))
        );
        assert_eq!(
            shown.apply(&signal(
                "ForwardKeyEvent",
                vec![Value::U32(0xff0d), Value::U32(28), Value::U32(RELEASE_MASK)]
            )),
            Some(Event::Forward {
                keysym: 0xff0d,
                state: 0,
                release: true
            })
        );
    }

    #[test]
    fn content_types_use_gtk_numbering() {
        assert_eq!(
            gtk_content_type(ContentType {
                hint: HINT_SENSITIVE_DATA | HINT_SPELLCHECK,
                purpose: 8,
            }),
            (8, GTK_HINT_PRIVATE | GTK_HINT_SPELLCHECK)
        );
        assert_eq!(
            gtk_content_type(ContentType {
                hint: 0,
                purpose: PURPOSE_TERMINAL,
            }),
            (GTK_PURPOSE_TERMINAL, 0)
        );
    }
}
