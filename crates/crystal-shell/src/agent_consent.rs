//! The AI connection prompt (`plan/accessibility.md`, "AI connection").
//!
//! Each session an AI client starts asks once, before it sees any window:
//! the compositor sends `agent_consent`, the shell shows this dialog on its
//! modal surface, and the answer goes back with `agent_consent_answer`. The
//! agent can neither see shell surfaces nor act on them, so only the person
//! answers. Nothing is remembered: the next session asks again.
//!
//! The agent's `launch` requests are answered here too, from Start's own
//! list only: never a path, a command, or anything Start does not show.

use crate::Msg;
use crystal_ui::apps::AppEntry;
use crystal_ui::event::{Key, KeyEvent};
use crystal_ui::geom::Size;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Justify, Row};
use crystal_ui::text::TextStyle;
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{Button, Icon, Label};

/// Width of the dialog card.
const WIDTH: f32 = 460.0;
/// Prompts waiting at once; the compositor asks at most this many.
pub const MAX_PROMPTS: usize = 4;

/// `agent_consent_answer` grants.
pub const GRANT_NONE: u32 = 0;
pub const GRANT_READ: u32 = 1;
pub const GRANT_CONTROL: u32 = 2;

/// One session waiting for the person's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentConsent {
    pub session: u32,
    /// The AI client's program name, as it chose it.
    pub requester: String,
    /// It asks to act as well, and Settings allow that.
    pub control: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsentMsg {
    Deny,
    Read,
    Control,
}

impl ConsentMsg {
    pub const fn grant(self) -> u32 {
        match self {
            Self::Deny => GRANT_NONE,
            Self::Read => GRANT_READ,
            Self::Control => GRANT_CONTROL,
        }
    }
}

impl AgentConsent {
    /// Escape declines. No key allows: allowing takes a deliberate click
    /// (or the screen reader's activate) on a button.
    pub fn key(&self, event: &KeyEvent) -> Option<ConsentMsg> {
        (event.key == Key::Escape).then_some(ConsentMsg::Deny)
    }

    pub fn view(&self, viewport: Size) -> Node<Msg> {
        let what = if self.control {
            "read your open windows and use apps for you"
        } else {
            "read your open windows"
        };
        let mut rows = vec![
            Row::new(vec![
                Node::icon(
                    Icon::new(IconName::Robot)
                        .with_size(20.0)
                        .with_color(ColorToken::Accent),
                ),
                Node::label(Label::new("Allow the AI connection?").with_style(TextStyle::title())),
            ])
            .with_gap(10.0)
            .with_align(Align::Center)
            .node()
            .fill_width(),
            Node::label(
                Label::new(format!(
                    "An AI assistant started by “{}” wants to {what} for this session.",
                    self.requester
                ))
                .with_style(TextStyle::body())
                .wrap(None),
            )
            .fill_width(),
            Node::label(
                Label::new(
                    "It never sees passwords, the lock screen, sign-in or permission prompts, \
                     power prompts, or apps you excluded in Settings. The robot in the taskbar \
                     shows while it reads; select it to end the session. The next session asks \
                     again.",
                )
                .with_style(TextStyle::caption())
                .with_color(ColorToken::Text2)
                .wrap(None),
            )
            .fill_width(),
        ];
        let mut buttons = vec![Node::button(
            Button::new("Don't Allow").on_click(Msg::AgentConsent(ConsentMsg::Deny)),
        )];
        if self.control {
            buttons.push(Node::button(
                Button::new("Allow Reading Only").on_click(Msg::AgentConsent(ConsentMsg::Read)),
            ));
            buttons.push(Node::button(
                Button::new("Allow Control")
                    .primary()
                    .on_click(Msg::AgentConsent(ConsentMsg::Control)),
            ));
        } else {
            buttons.push(Node::button(
                Button::new("Allow Reading")
                    .primary()
                    .on_click(Msg::AgentConsent(ConsentMsg::Read)),
            ));
        }
        rows.push(
            Row::new(buttons)
                .with_gap(10.0)
                .with_justify(Justify::End)
                .with_align(Align::Center)
                .node()
                .fill_width(),
        );
        crystal_ui::widgets::dialog_card(rows, 12.0, WIDTH, viewport)
    }
}

/// The one Start entry `query` names: its desktop id (with or without
/// `.desktop`), else its name, else what it is ("Terminal", "Files"),
/// ignoring case. When several share a name or kind, Crystal's own app
/// wins; otherwise nothing matches.
pub fn find_app<'a>(apps: &'a [AppEntry], query: &str) -> Option<&'a AppEntry> {
    let query = query.trim();
    let id = query.strip_suffix(".desktop").unwrap_or(query);
    if id.is_empty() {
        return None;
    }
    if let Some(app) = apps.iter().find(|app| app.id == id) {
        return Some(app);
    }
    let unique = |matches: Vec<&'a AppEntry>| -> Option<&'a AppEntry> {
        match matches.as_slice() {
            [one] => Some(*one),
            [] => None,
            many => {
                let own: Vec<_> = many
                    .iter()
                    .filter(|app| app.id.starts_with("crystal."))
                    .collect();
                (own.len() == 1).then(|| *own[0])
            }
        }
    };
    let by_name = apps
        .iter()
        .filter(|app| app.name.eq_ignore_ascii_case(query))
        .collect();
    if let Some(app) = unique(by_name) {
        return Some(app);
    }
    unique(
        apps.iter()
            .filter(|app| app.kind.eq_ignore_ascii_case(query))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(id: &str, name: &str, kind: &str) -> AppEntry {
        AppEntry {
            id: id.into(),
            name: name.into(),
            kind: kind.into(),
            command: vec![id.into()],
            icon: None,
            terminal: false,
            working_dir: None,
        }
    }

    #[test]
    fn apps_match_by_id_name_or_kind_and_crystal_wins_ties() {
        let apps = [
            app("crystal.onyx", "Onyx", "Terminal"),
            app("org.example.Term", "Term", "Terminal"),
            app("org.example.Editor", "Editor", "Text editor"),
            app("org.other.Editor", "Editor", "Text editor"),
        ];
        let id = |query: &str| find_app(&apps, query).map(|app| app.id.as_str());
        assert_eq!(id("org.example.Term.desktop"), Some("org.example.Term"));
        assert_eq!(id("onyx"), Some("crystal.onyx"));
        assert_eq!(id(" terminal "), Some("crystal.onyx"));
        assert_eq!(id("Editor"), None, "two others share the name");
        assert_eq!(id("/usr/bin/rm"), None, "never a path or command");
        assert_eq!(id(""), None);
    }

    #[test]
    fn allowing_takes_a_click_and_escape_declines() {
        let consent = AgentConsent {
            session: 1,
            requester: "claude".into(),
            control: true,
        };
        let key = |key: Key| KeyEvent {
            key,
            code: 0,
            pressed: true,
            modifiers: Default::default(),
            text: None,
            mapped: None,
            shortcut: None,
        };
        assert_eq!(consent.key(&key(Key::Escape)), Some(ConsentMsg::Deny));
        assert_eq!(consent.key(&key(Key::Enter)), None);
        assert_eq!(ConsentMsg::Control.grant(), GRANT_CONTROL);
    }
}
