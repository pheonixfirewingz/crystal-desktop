//! On-screen keyboard hosted inside `crystal-ime` for touch, 2-in-1 tablet,
//! and phone sessions.
//!
//! Character keys commit text through `zwp_input_method_v2.commit_string`;
//! editing and navigation keys (Backspace, Enter, Tab, Left, Right) send
//! evdev key presses through `zwp_virtual_keyboard_v1`. The keyboard opens
//! only while a text field is active and OSK mode is enabled (or explicitly
//! requested via `show_input_panel`), with zero timers or idle wakeups.

use crate::engine::{
    ContentType, HINT_UPPERCASE, PURPOSE_DIGITS, PURPOSE_NUMBER, PURPOSE_PHONE, PURPOSE_PIN,
};
use crate::ui::Msg;
use crystal_ui::geom::{Insets, Radii};
use crystal_ui::layout::{Align, Column, PanelBox, PressStyle, Row};
use crystal_ui::text::{FontWeight, TextAlign, TextStyle};
use crystal_ui::tree::Node;
use crystal_ui::widgets::{Label, popover};

/// Logical height of the docked on-screen keyboard.
pub const OSK_HEIGHT: u32 = 236;
const MIN_WIDTH: u32 = 320;
const MAX_WIDTH: u32 = 760;

// Linux evdev keycodes sent over `zwp_virtual_keyboard_v1`.
pub const KEY_BACKSPACE: u32 = 14;
pub const KEY_TAB: u32 = 15;
pub const KEY_ENTER: u32 = 28;
pub const KEY_LEFT: u32 = 105;
pub const KEY_RIGHT: u32 = 106;

/// Logical size of the on-screen keyboard for an output of `output_width`
/// logical pixels.
pub fn osk_size(output_width: u32) -> (u32, u32) {
    let width = if output_width == 0 {
        MAX_WIDTH
    } else {
        output_width.clamp(MIN_WIDTH, MAX_WIDTH)
    };
    (width, OSK_HEIGHT)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Lower,
    /// One-shot uppercase: returns to `Lower` after a letter is typed.
    Upper,
    /// Locked uppercase until Shift is pressed again.
    Caps,
    Symbols,
    /// Compact 3×4 keypad for numeric/phone/PIN fields.
    Numeric,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OskKey {
    Text(&'static str),
    Shift,
    Symbols,
    Letters,
    Backspace,
    Enter,
    Tab,
    Left,
    Right,
    Dismiss,
}

/// What pressing an on-screen key tells `crystal-ime` to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OskAction {
    Redraw,
    Commit(String),
    VirtualKey(u32),
    Dismiss,
}

pub struct OnScreenKeyboard {
    layer: Layer,
}

impl Default for OnScreenKeyboard {
    fn default() -> Self {
        Self {
            layer: Layer::Lower,
        }
    }
}

impl OnScreenKeyboard {
    /// Adapts the initial layer to the newly activated text field's content
    /// purpose and hints.
    pub fn apply_content_type(&mut self, content: ContentType) {
        self.layer = if matches!(
            content.purpose,
            PURPOSE_DIGITS | PURPOSE_NUMBER | PURPOSE_PHONE | PURPOSE_PIN
        ) {
            Layer::Numeric
        } else if content.hint & HINT_UPPERCASE != 0 {
            Layer::Caps
        } else {
            Layer::Lower
        };
    }

    pub fn layer(&self) -> Layer {
        self.layer
    }

    pub fn press(&mut self, key: &OskKey) -> OskAction {
        match key {
            OskKey::Text(text) => {
                if self.layer == Layer::Upper {
                    self.layer = Layer::Lower;
                }
                OskAction::Commit((*text).to_owned())
            }
            OskKey::Shift => {
                self.layer = match self.layer {
                    Layer::Lower => Layer::Upper,
                    Layer::Upper => Layer::Caps,
                    Layer::Caps | Layer::Symbols | Layer::Numeric => Layer::Lower,
                };
                OskAction::Redraw
            }
            OskKey::Symbols => {
                self.layer = Layer::Symbols;
                OskAction::Redraw
            }
            OskKey::Letters => {
                self.layer = Layer::Lower;
                OskAction::Redraw
            }
            OskKey::Backspace => OskAction::VirtualKey(KEY_BACKSPACE),
            OskKey::Enter => OskAction::VirtualKey(KEY_ENTER),
            OskKey::Tab => OskAction::VirtualKey(KEY_TAB),
            OskKey::Left => OskAction::VirtualKey(KEY_LEFT),
            OskKey::Right => OskAction::VirtualKey(KEY_RIGHT),
            OskKey::Dismiss => OskAction::Dismiss,
        }
    }

    pub fn view(&self) -> Node<Msg> {
        let rows = match self.layer {
            Layer::Lower => vec![
                text_row(&["q", "w", "e", "r", "t", "y", "u", "i", "o", "p"]),
                text_row(&["a", "s", "d", "f", "g", "h", "j", "k", "l"]),
                shift_row("⇧", false, &["z", "x", "c", "v", "b", "n", "m"]),
                bottom_row("?123", OskKey::Symbols),
            ],
            Layer::Upper | Layer::Caps => vec![
                text_row(&["Q", "W", "E", "R", "T", "Y", "U", "I", "O", "P"]),
                text_row(&["A", "S", "D", "F", "G", "H", "J", "K", "L"]),
                shift_row(
                    if self.layer == Layer::Caps {
                        "⇪"
                    } else {
                        "⇧"
                    },
                    true,
                    &["Z", "X", "C", "V", "B", "N", "M"],
                ),
                bottom_row("?123", OskKey::Symbols),
            ],
            Layer::Symbols => vec![
                text_row(&["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"]),
                text_row(&["@", "#", "$", "%", "&", "-", "+", "(", ")", "/"]),
                symbol_row(&["=", "*", "\"", "'", ":", ";", "!", "?"]),
                bottom_row("ABC", OskKey::Letters),
            ],
            Layer::Numeric => vec![
                numeric_row(&[
                    ("1", OskKey::Text("1")),
                    ("2", OskKey::Text("2")),
                    ("3", OskKey::Text("3")),
                    ("⌫", OskKey::Backspace),
                ]),
                numeric_row(&[
                    ("4", OskKey::Text("4")),
                    ("5", OskKey::Text("5")),
                    ("6", OskKey::Text("6")),
                    ("-", OskKey::Text("-")),
                ]),
                numeric_row(&[
                    ("7", OskKey::Text("7")),
                    ("8", OskKey::Text("8")),
                    ("9", OskKey::Text("9")),
                    (".", OskKey::Text(".")),
                ]),
                numeric_row(&[
                    ("ABC", OskKey::Letters),
                    ("0", OskKey::Text("0")),
                    ("⏎", OskKey::Enter),
                    ("⌄", OskKey::Dismiss),
                ]),
            ],
        };
        popover(
            Column::new(rows)
                .with_gap(6.0)
                .node()
                .fill_width()
                .fill_height(),
            8.0,
        )
        .fill_width()
        .fill_height()
    }
}

fn key_button(label: &str, key: OskKey, selected: bool, flex: f32) -> Node<Msg> {
    let style = TextStyle::subhead().with_weight(FontWeight::Medium);
    let child =
        Node::label(Label::new(label).with_style(style).align(TextAlign::Center)).fill_width();
    Node::panel_box(
        PanelBox::new(child)
            .pressable(PressStyle::Selection)
            .selected(selected)
            .with_radii(Radii::uniform(8.0))
            .with_padding(Insets::xy(4.0, 12.0)),
    )
    .on_click(Msg::Osk(key))
    .fill_height()
    .grow(flex)
}

fn text_row(keys: &[&'static str]) -> Node<Msg> {
    let nodes = keys
        .iter()
        .map(|&ch| key_button(ch, OskKey::Text(ch), false, 1.0))
        .collect();
    Row::new(nodes)
        .with_gap(5.0)
        .with_align(Align::Center)
        .node()
        .fill_width()
        .grow(1.0)
}

fn shift_row(shift_label: &str, shift_active: bool, keys: &[&'static str]) -> Node<Msg> {
    let mut nodes = Vec::with_capacity(keys.len() + 2);
    nodes.push(key_button(shift_label, OskKey::Shift, shift_active, 1.5));
    for &ch in keys {
        nodes.push(key_button(ch, OskKey::Text(ch), false, 1.0));
    }
    nodes.push(key_button("⌫", OskKey::Backspace, false, 1.5));
    Row::new(nodes)
        .with_gap(5.0)
        .with_align(Align::Center)
        .node()
        .fill_width()
        .grow(1.0)
}

fn symbol_row(keys: &[&'static str]) -> Node<Msg> {
    let mut nodes = Vec::with_capacity(keys.len() + 2);
    nodes.push(key_button("⇥", OskKey::Tab, false, 1.2));
    for &ch in keys {
        nodes.push(key_button(ch, OskKey::Text(ch), false, 1.0));
    }
    nodes.push(key_button("⌫", OskKey::Backspace, false, 1.5));
    Row::new(nodes)
        .with_gap(5.0)
        .with_align(Align::Center)
        .node()
        .fill_width()
        .grow(1.0)
}

fn bottom_row(mode_label: &str, mode_key: OskKey) -> Node<Msg> {
    let nodes = vec![
        key_button(mode_label, mode_key, false, 1.5),
        key_button(",", OskKey::Text(","), false, 0.9),
        key_button("‹", OskKey::Left, false, 0.9),
        key_button("Space", OskKey::Text(" "), false, 3.8),
        key_button("›", OskKey::Right, false, 0.9),
        key_button(".", OskKey::Text("."), false, 0.9),
        key_button("⏎", OskKey::Enter, false, 1.5),
        key_button("⌄", OskKey::Dismiss, false, 1.0),
    ];
    Row::new(nodes)
        .with_gap(5.0)
        .with_align(Align::Center)
        .node()
        .fill_width()
        .grow(1.0)
}

fn numeric_row(keys: &[(&str, OskKey)]) -> Node<Msg> {
    let nodes = keys
        .iter()
        .map(|(label, key)| key_button(label, key.clone(), false, 1.0))
        .collect();
    Row::new(nodes)
        .with_gap(6.0)
        .with_align(Align::Center)
        .node()
        .fill_width()
        .grow(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shift_is_oneshot_and_double_tap_locks_caps() {
        let mut osk = OnScreenKeyboard::default();
        assert_eq!(osk.layer(), Layer::Lower);

        // One-shot shift returns to Lower after typing a letter.
        assert_eq!(osk.press(&OskKey::Shift), OskAction::Redraw);
        assert_eq!(osk.layer(), Layer::Upper);
        assert_eq!(
            osk.press(&OskKey::Text("A")),
            OskAction::Commit("A".to_owned())
        );
        assert_eq!(osk.layer(), Layer::Lower);

        // Double-tapping Shift locks Caps across multiple letters.
        assert_eq!(osk.press(&OskKey::Shift), OskAction::Redraw);
        assert_eq!(osk.press(&OskKey::Shift), OskAction::Redraw);
        assert_eq!(osk.layer(), Layer::Caps);
        assert_eq!(
            osk.press(&OskKey::Text("B")),
            OskAction::Commit("B".to_owned())
        );
        assert_eq!(osk.layer(), Layer::Caps);
        assert_eq!(osk.press(&OskKey::Shift), OskAction::Redraw);
        assert_eq!(osk.layer(), Layer::Lower);
    }

    #[test]
    fn numeric_content_type_selects_keypad_and_control_keys_emit_evdev() {
        let mut osk = OnScreenKeyboard::default();
        osk.apply_content_type(ContentType {
            hint: 0,
            purpose: PURPOSE_PIN,
        });
        assert_eq!(osk.layer(), Layer::Numeric);
        assert_eq!(
            osk.press(&OskKey::Text("7")),
            OskAction::Commit("7".to_owned())
        );
        assert_eq!(
            osk.press(&OskKey::Backspace),
            OskAction::VirtualKey(KEY_BACKSPACE)
        );
        assert_eq!(osk.press(&OskKey::Enter), OskAction::VirtualKey(KEY_ENTER));
        assert_eq!(osk.press(&OskKey::Dismiss), OskAction::Dismiss);
        assert_eq!(osk.press(&OskKey::Letters), OskAction::Redraw);
        assert_eq!(osk.layer(), Layer::Lower);
    }

    #[test]
    fn osk_size_clamps_to_phone_and_tablet_bounds() {
        assert_eq!(osk_size(390), (390, OSK_HEIGHT));
        assert_eq!(osk_size(240), (MIN_WIDTH, OSK_HEIGHT));
        assert_eq!(osk_size(1920), (MAX_WIDTH, OSK_HEIGHT));
    }
}
