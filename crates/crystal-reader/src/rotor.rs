//! The rotor: what moving up and down steps by (Super+Alt+Shift+Up and
//! Down, or one-finger swipes), chosen with Super+Alt+Shift+Left and Right
//! or by turning two fingers. Item kinds step through the window; text
//! units step through the text of the item under the cursor without moving
//! the app's caret.

use crystal_wayland::a11y::{A11yNode, ActionFlags, Role, StateFlags};
use std::ops::Range;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rotor {
    #[default]
    Headings,
    Links,
    FormFields,
    Controls,
    Lists,
    Windows,
    Lines,
    Words,
    Characters,
}

/// A piece of an item's text the rotor steps by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextUnit {
    Lines,
    Words,
    Characters,
}

impl Rotor {
    const ALL: [Self; 9] = [
        Self::Headings,
        Self::Links,
        Self::FormFields,
        Self::Controls,
        Self::Lists,
        Self::Windows,
        Self::Lines,
        Self::Words,
        Self::Characters,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Headings => "Headings",
            Self::Links => "Links",
            Self::FormFields => "Form fields",
            Self::Controls => "Controls",
            Self::Lists => "Lists and tables",
            Self::Windows => "Windows",
            Self::Lines => "Lines",
            Self::Words => "Words",
            Self::Characters => "Characters",
        }
    }

    /// The next setting, or the previous one, wrapping around.
    pub fn turned(self, forward: bool) -> Self {
        let at = Self::ALL.iter().position(|&r| r == self).unwrap_or(0);
        let len = Self::ALL.len();
        Self::ALL[if forward {
            (at + 1) % len
        } else {
            (at + len - 1) % len
        }]
    }

    /// The kind of text this setting steps through, if it is a text unit.
    pub fn text_unit(self) -> Option<TextUnit> {
        match self {
            Self::Lines => Some(TextUnit::Lines),
            Self::Words => Some(TextUnit::Words),
            Self::Characters => Some(TextUnit::Characters),
            _ => None,
        }
    }

    /// Whether the item is one this setting stops on.
    pub fn stops_on(self, node: &A11yNode) -> bool {
        match self {
            Self::Headings => node.role == Role::Heading,
            Self::Links => node.role == Role::Link,
            Self::FormFields => matches!(
                node.role,
                Role::TextField | Role::TextArea | Role::Slider | Role::Toggle
            ),
            Self::Controls => {
                (node.actions.contains(ActionFlags::ACTIVATE)
                    || node.actions.contains(ActionFlags::SET_VALUE))
                    && !node.states.contains(StateFlags::DISABLED)
            }
            Self::Lists => matches!(
                node.role,
                Role::List | Role::Grid | Role::Menu | Role::TabList
            ),
            Self::Windows | Self::Lines | Self::Words | Self::Characters => false,
        }
    }

    /// What is said when there is no further item of this kind.
    pub fn none_left(self) -> &'static str {
        match self {
            Self::Headings => "No more headings",
            Self::Links => "No more links",
            Self::FormFields => "No more form fields",
            Self::Controls => "No more controls",
            Self::Lists => "No more lists",
            _ => "End",
        }
    }
}

/// The item's text the rotor reads: its value, else its label. Secret
/// values are never there to read.
pub fn item_text(node: &A11yNode) -> &str {
    node.value
        .as_deref()
        .filter(|value| !node.states.contains(StateFlags::SECRET) && !value.trim().is_empty())
        .unwrap_or(&node.label)
}

/// The byte ranges of `text`'s units, in order.
pub fn units(text: &str, unit: TextUnit) -> Vec<Range<usize>> {
    match unit {
        TextUnit::Characters => text
            .char_indices()
            .map(|(at, c)| at..at + c.len_utf8())
            .collect(),
        TextUnit::Words => {
            let mut out = Vec::new();
            let mut start = None;
            for (at, c) in text.char_indices() {
                let word = !(c.is_whitespace()
                    || (c.is_ascii_punctuation() && !matches!(c, '\'' | '-' | '_')));
                match (word, start) {
                    (true, None) => start = Some(at),
                    (false, Some(from)) => {
                        out.push(from..at);
                        start = None;
                    }
                    _ => {}
                }
            }
            if let Some(from) = start {
                out.push(from..text.len());
            }
            out
        }
        TextUnit::Lines => {
            let mut out = Vec::new();
            let mut from = 0;
            for (at, c) in text.char_indices() {
                if c == '\n' {
                    out.push(from..at);
                    from = at + 1;
                }
            }
            out.push(from..text.len());
            out.retain(|range| !text[range.clone()].trim().is_empty());
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pieces(text: &str, unit: TextUnit) -> Vec<&str> {
        units(text, unit).into_iter().map(|r| &text[r]).collect()
    }

    #[test]
    fn the_rotor_turns_both_ways_and_wraps() {
        assert_eq!(Rotor::Headings.turned(true), Rotor::Links);
        assert_eq!(Rotor::Headings.turned(false), Rotor::Characters);
        assert_eq!(Rotor::Characters.turned(true), Rotor::Headings);
        assert_eq!(Rotor::Words.text_unit(), Some(TextUnit::Words));
        assert_eq!(Rotor::Links.text_unit(), None);
    }

    #[test]
    fn text_splits_into_characters_words_and_lines() {
        assert_eq!(pieces("hé!", TextUnit::Characters), ["h", "é", "!"]);
        assert_eq!(
            pieces("Don't stop, re-read it.", TextUnit::Words),
            ["Don't", "stop", "re-read", "it"]
        );
        assert_eq!(
            pieces("first\n\n  \nsecond\nthird", TextUnit::Lines),
            ["first", "second", "third"]
        );
        assert!(pieces("", TextUnit::Words).is_empty());
    }
}
