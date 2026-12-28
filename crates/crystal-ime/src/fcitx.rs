//! Fcitx5 through its D-Bus frontend (`org.fcitx.Fcitx.InputContext1`),
//! with the client-side input panel: Fcitx sends the candidates and
//! `crystal-ime` draws them.

use crate::engine::{
    Candidates, ContentType, Engine, Event, HINT_AUTO_CAPITALIZATION, HINT_COMPLETION,
    HINT_HIDDEN_TEXT, HINT_LOWERCASE, HINT_MULTILINE, HINT_SENSITIVE_DATA, HINT_SPELLCHECK,
    HINT_TITLECASE, HINT_UPPERCASE, PURPOSE_ALPHA, PURPOSE_DATE, PURPOSE_DATETIME, PURPOSE_DIGITS,
    PURPOSE_EMAIL, PURPOSE_NAME, PURPOSE_NUMBER, PURPOSE_PASSWORD, PURPOSE_PHONE, PURPOSE_PIN,
    PURPOSE_TERMINAL, PURPOSE_TIME, PURPOSE_URL, PageDirection, Preedit, Reply, changed_owner,
    chars_before, context_call, context_path, engine_bus, not_running, owner_changed, send_key,
    trusted_owner,
};
use crystal_ui::dbus::{Bus, Kind, Message, Value};
use std::io;
use std::time::Duration;

const SERVICE: &str = "org.fcitx.Fcitx5";
const METHOD_PATH: &str = "/org/freedesktop/portal/inputmethod";
const METHOD_INTERFACE: &str = "org.fcitx.Fcitx.InputMethod1";
const CONTEXT_INTERFACE: &str = "org.fcitx.Fcitx.InputContext1";
/// The binary that may own [`SERVICE`].
const BINARIES: &[&str] = &["fcitx5"];

// fcitx::CapabilityFlag.
const CAP_PREEDIT: u64 = 1 << 1;
const CAP_PASSWORD: u64 = 1 << 3;
const CAP_FORMATTED_PREEDIT: u64 = 1 << 4;
const CAP_CLIENT_UNFOCUS_COMMIT: u64 = 1 << 5;
const CAP_SURROUNDING_TEXT: u64 = 1 << 6;
const CAP_EMAIL: u64 = 1 << 7;
const CAP_DIGIT: u64 = 1 << 8;
const CAP_UPPERCASE: u64 = 1 << 9;
const CAP_LOWERCASE: u64 = 1 << 10;
const CAP_URL: u64 = 1 << 12;
const CAP_DIALABLE: u64 = 1 << 13;
const CAP_NUMBER: u64 = 1 << 14;
const CAP_SPELL_CHECK: u64 = 1 << 16;
const CAP_WORD_COMPLETION: u64 = 1 << 18;
const CAP_UPPERCASE_WORDS: u64 = 1 << 19;
const CAP_UPPERCASE_SENTENCES: u64 = 1 << 20;
const CAP_ALPHA: u64 = 1 << 21;
const CAP_NAME: u64 = 1 << 22;
const CAP_TERMINAL: u64 = 1 << 25;
const CAP_DATE: u64 = 1 << 26;
const CAP_TIME: u64 = 1 << 27;
const CAP_MULTILINE: u64 = 1 << 28;
const CAP_SENSITIVE: u64 = 1 << 29;
const CAP_KEY_EVENT_ORDER_FIX: u64 = 1 << 30;
const CAP_CLIENT_SIDE_INPUT_PANEL: u64 = 1 << 39;

/// What `crystal-ime` always supports.
const BASE_CAPABILITIES: u64 = CAP_PREEDIT
    | CAP_FORMATTED_PREEDIT
    | CAP_CLIENT_UNFOCUS_COMMIT
    | CAP_SURROUNDING_TEXT
    | CAP_KEY_EVENT_ORDER_FIX
    | CAP_CLIENT_SIDE_INPUT_PANEL;

/// The capabilities for a text field of `content`.
pub fn capabilities(content: ContentType) -> u64 {
    let mut caps = BASE_CAPABILITIES;
    caps |= match content.purpose {
        PURPOSE_ALPHA => CAP_ALPHA,
        PURPOSE_DIGITS => CAP_DIGIT,
        PURPOSE_NUMBER => CAP_NUMBER,
        PURPOSE_PHONE => CAP_DIALABLE,
        PURPOSE_URL => CAP_URL,
        PURPOSE_EMAIL => CAP_EMAIL,
        PURPOSE_NAME => CAP_NAME,
        PURPOSE_PASSWORD | PURPOSE_PIN => CAP_PASSWORD,
        PURPOSE_DATE => CAP_DATE,
        PURPOSE_TIME => CAP_TIME,
        PURPOSE_DATETIME => CAP_DATE | CAP_TIME,
        PURPOSE_TERMINAL => CAP_TERMINAL,
        _ => 0,
    };
    for (hint, cap) in [
        (HINT_COMPLETION, CAP_WORD_COMPLETION),
        (HINT_SPELLCHECK, CAP_SPELL_CHECK),
        (HINT_AUTO_CAPITALIZATION, CAP_UPPERCASE_SENTENCES),
        (HINT_LOWERCASE, CAP_LOWERCASE),
        (HINT_UPPERCASE, CAP_UPPERCASE),
        (HINT_TITLECASE, CAP_UPPERCASE_WORDS),
        (HINT_HIDDEN_TEXT, CAP_PASSWORD),
        (HINT_SENSITIVE_DATA, CAP_SENSITIVE),
        (HINT_MULTILINE, CAP_MULTILINE),
    ] {
        if content.hint & hint != 0 {
            caps |= cap;
        }
    }
    caps
}

pub struct Fcitx {
    bus: Bus,
    /// The unique name of [`SERVICE`]'s owner, once checked to be Fcitx5.
    owner: Option<String>,
    /// The input context's object path, once made.
    context: Option<String>,
    /// The serial of a `CreateInputContext` in flight.
    creating: Option<u32>,
    capabilities: u64,
}

impl Fcitx {
    pub fn open() -> io::Result<Self> {
        let mut bus = engine_bus(SERVICE, CONTEXT_INTERFACE)?;
        let owner = trusted_owner(&mut bus, SERVICE, BINARIES, false);
        let mut fcitx = Self {
            bus,
            owner,
            context: None,
            creating: None,
            capabilities: BASE_CAPABILITIES,
        };
        // Fcitx may not run yet: its context is made when it appears.
        if let Some(owner) = fcitx.owner.clone()
            && let Ok(reply) = fcitx.bus.call_wait(
                &owner,
                METHOD_PATH,
                METHOD_INTERFACE,
                "CreateInputContext",
                &[create_args()],
                Duration::from_secs(2),
            )
        {
            fcitx.created(&reply)?;
        }
        Ok(fcitx)
    }

    fn created(&mut self, reply: &Message) -> io::Result<()> {
        self.context = Some(context_path(reply)?);
        let caps = self.capabilities;
        self.call("SetCapability", &[Value::U64(caps)])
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
}

/// `ProcessKeyEvent` arguments: Fcitx takes X keycodes (evdev + 8) and
/// the release as its own flag.
fn key_args(keysym: u32, keycode: u32, state: u32, release: bool) -> [Value; 5] {
    [
        Value::U32(keysym),
        Value::U32(keycode.saturating_add(8)),
        Value::U32(state),
        Value::Bool(release),
        Value::U32(0),
    ]
}

fn create_args() -> Value {
    Value::Array {
        item: "(ss)".into(),
        items: vec![
            Value::Struct(vec![Value::str("program"), Value::str("crystal-ime")]),
            Value::Struct(vec![Value::str("display"), Value::str("wayland:")]),
        ],
    }
}

/// The text of an `a(si)` formatted string.
fn formatted(value: &Value) -> String {
    value
        .items()
        .iter()
        .filter_map(|part| part.fields().first().and_then(Value::as_str))
        .collect()
}

/// Turns a context signal into an event.
pub fn event_of(message: &Message) -> Option<Event> {
    let args = &message.args;
    match message.member.as_str() {
        "CommitString" => Some(Event::Commit(args.first()?.as_str()?.to_owned())),
        "UpdateFormattedPreedit" => {
            let text = formatted(args.first()?);
            let cursor = args.get(1).and_then(Value::as_i64).unwrap_or(-1);
            let cursor = usize::try_from(cursor)
                .ok()
                .filter(|&c| c <= text.len() && text.is_char_boundary(c))
                .map(|c| (c, c));
            Some(Event::Preedit(Preedit { text, cursor }))
        }
        "UpdateClientSideUI" => {
            // a(si) preedit, i cursor, a(si) aux up, a(si) aux down,
            // a(ss) candidates, i index, i layout, b has previous, b has next.
            let panel_preedit = formatted(args.first()?);
            let aux_up = formatted(args.get(2)?);
            let aux_down = formatted(args.get(3)?);
            let items: Vec<(String, String)> = args
                .get(4)?
                .items()
                .iter()
                .filter_map(|item| {
                    let fields = item.fields();
                    Some((
                        fields.first()?.as_str()?.trim().to_owned(),
                        fields.get(1)?.as_str()?.to_owned(),
                    ))
                })
                .collect();
            let selected = args
                .get(5)
                .and_then(Value::as_i64)
                .and_then(|i| usize::try_from(i).ok())
                .filter(|&i| i < items.len());
            let aux = [aux_up, panel_preedit, aux_down]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            if items.is_empty() && aux.is_empty() {
                return Some(Event::Candidates(None));
            }
            Some(Event::Candidates(Some(Candidates {
                items,
                selected,
                aux,
                has_previous: args.get(7).and_then(Value::as_bool).unwrap_or(false),
                has_next: args.get(8).and_then(Value::as_bool).unwrap_or(false),
            })))
        }
        "ForwardKey" => Some(Event::Forward {
            keysym: args.first()?.as_u32()?,
            state: args.get(1)?.as_u32()?,
            release: args.get(2)?.as_bool()?,
        }),
        "DeleteSurroundingText" => Some(Event::DeleteSurrounding {
            offset: i32::try_from(args.first()?.as_i64()?).ok()?,
            length: args.get(1)?.as_u32()?,
        }),
        _ => None,
    }
}

impl Engine for Fcitx {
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
            &[Value::str(text), Value::U32(cursor), Value::U32(anchor)],
        )
    }

    fn set_content_type(&mut self, content: ContentType) -> io::Result<()> {
        let caps = capabilities(content);
        if caps == self.capabilities {
            return Ok(());
        }
        self.capabilities = caps;
        self.call("SetCapability", &[Value::U64(caps)])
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
            "Fcitx5",
            &key_args(keysym, keycode, state, release),
        )
    }

    fn select_candidate(&mut self, index: usize) -> io::Result<()> {
        self.call(
            "SelectCandidate",
            &[Value::I32(i32::try_from(index).unwrap_or(0))],
        )
    }

    fn page(&mut self, direction: PageDirection) -> io::Result<()> {
        let member = match direction {
            PageDirection::Next => "NextPage",
            PageDirection::Previous => "PrevPage",
        };
        self.call(member, &[])
    }

    fn serve_x11(&mut self, display: &str) -> io::Result<()> {
        // Fcitx's XCB addon opens the display and serves XIM there.
        let Some(owner) = self.owner.as_deref() else {
            return Err(not_running("Fcitx5"));
        };
        self.bus.call_no_reply(
            owner,
            "/controller",
            "org.fcitx.Fcitx.Controller1",
            "OpenX11Connection",
            &[Value::str(display)],
        )
    }

    fn read(&mut self) -> io::Result<Vec<Reply>> {
        let mut replies = Vec::new();
        for message in self.bus.receive()? {
            if owner_changed(&message, SERVICE) {
                self.context = None;
                self.creating = None;
                self.owner = changed_owner(&mut self.bus, &message, BINARIES);
                if let Some(owner) = self.owner.clone() {
                    self.creating = Some(self.bus.call(
                        &owner,
                        METHOD_PATH,
                        METHOD_INTERFACE,
                        "CreateInputContext",
                        &[create_args()],
                    )?);
                }
                replies.push(Reply::Restarted);
                continue;
            }
            match message.kind {
                Some(Kind::Return | Kind::Error) => {
                    if message.reply_serial.is_some() && message.reply_serial == self.creating {
                        self.creating = None;
                        if message.kind == Some(Kind::Return) {
                            self.created(&message)?;
                            replies.push(Reply::Restarted);
                        }
                        continue;
                    }
                    if let Some(serial) = message.reply_serial {
                        let handled = message.kind == Some(Kind::Return)
                            && message.args.first().and_then(Value::as_bool) == Some(true);
                        replies.push(Reply::Key { serial, handled });
                    }
                }
                Some(Kind::Signal)
                    if message.interface == CONTEXT_INTERFACE
                        && self.owner.as_deref() == Some(message.sender.as_str())
                        && self.context.as_deref() == Some(message.path.as_str()) =>
                {
                    if let Some(event) = event_of(&message) {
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

    fn formatted_value(parts: &[&str]) -> Value {
        Value::Array {
            item: "(si)".into(),
            items: parts
                .iter()
                .map(|p| Value::Struct(vec![Value::str(*p), Value::I32(0)]))
                .collect(),
        }
    }

    #[test]
    fn signals_become_events() {
        assert_eq!(
            event_of(&signal("CommitString", vec![Value::str("日本")])),
            Some(Event::Commit("日本".into()))
        );
        assert_eq!(
            event_of(&signal(
                "UpdateFormattedPreedit",
                vec![formatted_value(&["に", "ほ"]), Value::I32(3)]
            )),
            Some(Event::Preedit(Preedit {
                text: "にほ".into(),
                cursor: Some((3, 3)),
            }))
        );
        // A cursor inside a character is dropped.
        let Some(Event::Preedit(preedit)) = event_of(&signal(
            "UpdateFormattedPreedit",
            vec![formatted_value(&["に"]), Value::I32(1)],
        )) else {
            panic!()
        };
        assert_eq!(preedit.cursor, None);
        let candidates = Value::Array {
            item: "(ss)".into(),
            items: vec![
                Value::Struct(vec![Value::str("1. "), Value::str("日本")]),
                Value::Struct(vec![Value::str("2. "), Value::str("二本")]),
            ],
        };
        let ui = event_of(&signal(
            "UpdateClientSideUI",
            vec![
                formatted_value(&[]),
                Value::I32(0),
                formatted_value(&["nihon"]),
                formatted_value(&[]),
                candidates,
                Value::I32(1),
                Value::I32(0),
                Value::Bool(false),
                Value::Bool(true),
            ],
        ));
        assert_eq!(
            ui,
            Some(Event::Candidates(Some(Candidates {
                items: vec![("1.".into(), "日本".into()), ("2.".into(), "二本".into())],
                selected: Some(1),
                aux: "nihon".into(),
                has_previous: false,
                has_next: true,
            })))
        );
        let empty = event_of(&signal(
            "UpdateClientSideUI",
            vec![
                formatted_value(&[]),
                Value::I32(0),
                formatted_value(&[]),
                formatted_value(&[]),
                Value::Array {
                    item: "(ss)".into(),
                    items: vec![],
                },
                Value::I32(-1),
                Value::I32(0),
                Value::Bool(false),
                Value::Bool(false),
            ],
        ));
        assert_eq!(empty, Some(Event::Candidates(None)));
        assert_eq!(
            event_of(&signal(
                "DeleteSurroundingText",
                vec![Value::I32(-2), Value::U32(2)]
            )),
            Some(Event::DeleteSurrounding {
                offset: -2,
                length: 2
            })
        );
    }

    #[test]
    fn keys_carry_x_keycodes_and_a_release_flag() {
        assert_eq!(
            key_args(0x61, 30, 4, true),
            [
                Value::U32(0x61),
                Value::U32(38),
                Value::U32(4),
                Value::Bool(true),
                Value::U32(0),
            ]
        );
    }

    #[test]
    fn content_types_map_to_capabilities() {
        let base = capabilities(ContentType::default());
        assert_eq!(base, BASE_CAPABILITIES);
        let password = capabilities(ContentType {
            hint: 0,
            purpose: PURPOSE_PASSWORD,
        });
        assert_ne!(password & CAP_PASSWORD, 0);
        let email = capabilities(ContentType {
            hint: HINT_SENSITIVE_DATA,
            purpose: PURPOSE_EMAIL,
        });
        assert_ne!(email & CAP_EMAIL, 0);
        assert_ne!(email & CAP_SENSITIVE, 0);
    }
}
