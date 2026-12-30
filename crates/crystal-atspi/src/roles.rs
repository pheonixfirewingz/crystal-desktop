//! AT-SPI roles, states, and interfaces as Crystal's semantic tree sees
//! them (`crystal_wayland::a11y`).

use crystal_wayland::a11y::{ActionFlags, Role, StateFlags};

/// `AtspiRole` values the mapping names.
pub mod role {
    pub const ALERT: u32 = 2;
    pub const ARROW: u32 = 4;
    pub const CHECK_BOX: u32 = 7;
    pub const CHECK_MENU_ITEM: u32 = 8;
    pub const COLOR_CHOOSER: u32 = 9;
    pub const COLUMN_HEADER: u32 = 10;
    pub const COMBO_BOX: u32 = 11;
    pub const DIAL: u32 = 15;
    pub const DIALOG: u32 = 16;
    pub const FILE_CHOOSER: u32 = 19;
    pub const FONT_CHOOSER: u32 = 22;
    pub const FRAME: u32 = 23;
    pub const ICON: u32 = 26;
    pub const IMAGE: u32 = 27;
    pub const LABEL: u32 = 29;
    pub const LIST: u32 = 31;
    pub const LIST_ITEM: u32 = 32;
    pub const MENU: u32 = 33;
    pub const MENU_BAR: u32 = 34;
    pub const MENU_ITEM: u32 = 35;
    pub const PAGE_TAB: u32 = 37;
    pub const PAGE_TAB_LIST: u32 = 38;
    pub const PASSWORD_TEXT: u32 = 40;
    pub const POPUP_MENU: u32 = 41;
    pub const PROGRESS_BAR: u32 = 42;
    pub const PUSH_BUTTON: u32 = 43;
    pub const RADIO_BUTTON: u32 = 44;
    pub const RADIO_MENU_ITEM: u32 = 45;
    pub const ROW_HEADER: u32 = 47;
    pub const SCROLL_BAR: u32 = 48;
    pub const SLIDER: u32 = 51;
    pub const SPIN_BUTTON: u32 = 52;
    pub const STATUS_BAR: u32 = 54;
    pub const TABLE: u32 = 55;
    pub const TABLE_CELL: u32 = 56;
    pub const TABLE_COLUMN_HEADER: u32 = 57;
    pub const TABLE_ROW_HEADER: u32 = 58;
    pub const TEAROFF_MENU_ITEM: u32 = 59;
    pub const TERMINAL: u32 = 60;
    pub const TEXT: u32 = 61;
    pub const TOGGLE_BUTTON: u32 = 62;
    pub const TREE: u32 = 65;
    pub const TREE_TABLE: u32 = 66;
    pub const WINDOW: u32 = 69;
    pub const PARAGRAPH: u32 = 73;
    pub const ENTRY: u32 = 79;
    pub const CAPTION: u32 = 81;
    pub const HEADING: u32 = 83;
    pub const LINK: u32 = 88;
    pub const TREE_ITEM: u32 = 91;
    pub const DOCUMENT_SPREADSHEET: u32 = 92;
    pub const DOCUMENT_TEXT: u32 = 94;
    pub const LIST_BOX: u32 = 98;
    pub const IMAGE_MAP: u32 = 100;
    pub const NOTIFICATION: u32 = 101;
    pub const INFO_BAR: u32 = 102;
    pub const LEVEL_BAR: u32 = 103;
    pub const LOG: u32 = 111;
    pub const RATING: u32 = 114;
    pub const STATIC: u32 = 116;
    pub const DESCRIPTION_LIST: u32 = 121;
    pub const PUSH_BUTTON_MENU: u32 = 129;
    pub const SWITCH: u32 = 130;
}

/// `AtspiStateType` bit positions the mapping reads.
pub mod state {
    pub const ACTIVE: u32 = 1;
    pub const CHECKED: u32 = 4;
    pub const EDITABLE: u32 = 7;
    pub const ENABLED: u32 = 8;
    pub const EXPANDED: u32 = 10;
    pub const FOCUSABLE: u32 = 11;
    pub const FOCUSED: u32 = 12;
    pub const MULTI_LINE: u32 = 17;
    pub const PRESSED: u32 = 20;
    pub const SELECTED: u32 = 23;
    pub const SENSITIVE: u32 = 24;
    pub const SHOWING: u32 = 25;
}

/// An object's state set (`GetState`: two 32-bit words).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct States(pub u64);

impl States {
    pub fn from_words(words: &[u32]) -> Self {
        let low = words.first().copied().unwrap_or(0);
        let high = words.get(1).copied().unwrap_or(0);
        Self(u64::from(low) | (u64::from(high) << 32))
    }

    pub fn has(self, bit: u32) -> bool {
        bit < 64 && self.0 & (1 << bit) != 0
    }
}

/// The interfaces of an object the bridge uses.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Interfaces {
    pub action: bool,
    pub component: bool,
    pub text: bool,
    pub editable_text: bool,
    pub value: bool,
}

impl Interfaces {
    pub fn from_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let mut interfaces = Self::default();
        for name in names {
            match name.strip_prefix("org.a11y.atspi.").unwrap_or(name) {
                "Action" => interfaces.action = true,
                "Component" => interfaces.component = true,
                "Text" => interfaces.text = true,
                "EditableText" => interfaces.editable_text = true,
                "Value" => interfaces.value = true,
                _ => {}
            }
        }
        interfaces
    }
}

/// A password field: its text is never read, only written.
pub fn is_secret(role: u32) -> bool {
    role == role::PASSWORD_TEXT
}

/// Whether the bridge reads the object's text as its value: editable text,
/// terminals, and text-bearing leaves without a name. Never a password.
pub fn wants_text(role: u32, states: States, has_name: bool) -> bool {
    if is_secret(role) {
        return false;
    }
    if states.has(state::EDITABLE) || role == role::TERMINAL {
        return true;
    }
    !has_name
        && matches!(
            role,
            role::LABEL
                | role::TEXT
                | role::PARAGRAPH
                | role::STATIC
                | role::HEADING
                | role::CAPTION
                | role::DOCUMENT_TEXT
        )
}

/// Crystal's role for an AT-SPI object.
pub fn map_role(role: u32, states: States) -> Role {
    let editable = states.has(state::EDITABLE);
    let multi_line = states.has(state::MULTI_LINE);
    match role {
        role::PUSH_BUTTON | role::PUSH_BUTTON_MENU | role::ARROW | role::COMBO_BOX => Role::Button,
        role::CHECK_BOX | role::RADIO_BUTTON | role::TOGGLE_BUTTON | role::SWITCH => Role::Toggle,
        role::HEADING => Role::Heading,
        role::IMAGE | role::ICON | role::IMAGE_MAP => Role::Image,
        role::PASSWORD_TEXT | role::ENTRY => {
            if multi_line {
                Role::TextArea
            } else {
                Role::TextField
            }
        }
        role::TERMINAL => Role::TextArea,
        role::TEXT
        | role::PARAGRAPH
        | role::STATIC
        | role::DOCUMENT_TEXT
        | role::LABEL
        | role::CAPTION => {
            if !editable {
                Role::Label
            } else if multi_line || role == role::DOCUMENT_TEXT {
                Role::TextArea
            } else {
                Role::TextField
            }
        }
        role::SLIDER | role::SCROLL_BAR | role::DIAL | role::SPIN_BUTTON | role::RATING => {
            Role::Slider
        }
        role::LIST | role::LIST_BOX | role::TREE | role::DESCRIPTION_LIST => Role::List,
        role::LIST_ITEM | role::TREE_ITEM => Role::ListItem,
        role::TABLE | role::TREE_TABLE | role::DOCUMENT_SPREADSHEET => Role::Grid,
        role::TABLE_CELL
        | role::COLUMN_HEADER
        | role::ROW_HEADER
        | role::TABLE_COLUMN_HEADER
        | role::TABLE_ROW_HEADER => Role::Cell,
        role::PAGE_TAB => Role::Tab,
        role::PAGE_TAB_LIST => Role::TabList,
        role::MENU | role::MENU_BAR | role::POPUP_MENU => Role::Menu,
        role::MENU_ITEM
        | role::CHECK_MENU_ITEM
        | role::RADIO_MENU_ITEM
        | role::TEAROFF_MENU_ITEM => Role::MenuItem,
        role::DIALOG | role::FILE_CHOOSER | role::COLOR_CHOOSER | role::FONT_CHOOSER => {
            Role::Dialog
        }
        role::ALERT | role::NOTIFICATION | role::INFO_BAR => Role::Alert,
        role::PROGRESS_BAR | role::LEVEL_BAR => Role::ProgressBar,
        role::LINK => Role::Link,
        role::FRAME | role::WINDOW => Role::Window,
        _ => Role::Group,
    }
}

/// Crystal's states for an AT-SPI object.
pub fn map_states(role: u32, states: States) -> StateFlags {
    let mut flags = StateFlags::NONE;
    if !states.has(state::ENABLED) && !states.has(state::SENSITIVE) {
        flags.insert(StateFlags::DISABLED);
    }
    if states.has(state::FOCUSED) {
        flags.insert(StateFlags::FOCUSED);
    }
    if states.has(state::SELECTED) {
        flags.insert(StateFlags::SELECTED);
    }
    if states.has(state::CHECKED) || (role == role::TOGGLE_BUTTON && states.has(state::PRESSED)) {
        flags.insert(StateFlags::CHECKED);
    }
    if states.has(state::EXPANDED) {
        flags.insert(StateFlags::EXPANDED);
    }
    if is_secret(role) {
        flags.insert(StateFlags::SECRET);
    }
    if matches!(
        role,
        role::ALERT
            | role::NOTIFICATION
            | role::INFO_BAR
            | role::STATUS_BAR
            | role::LOG
            | role::PROGRESS_BAR
    ) {
        flags.insert(StateFlags::LIVE);
    }
    flags
}

/// The actions Crystal offers on an AT-SPI object.
pub fn map_actions(role: u32, states: States, interfaces: Interfaces, actions: u32) -> ActionFlags {
    let mut flags = ActionFlags::NONE;
    let disabled = !states.has(state::ENABLED) && !states.has(state::SENSITIVE);
    if disabled {
        return flags;
    }
    if interfaces.action && actions > 0 {
        flags.insert(ActionFlags::ACTIVATE);
    }
    if interfaces.component {
        if states.has(state::FOCUSABLE) {
            flags.insert(ActionFlags::FOCUS);
        }
        flags.insert(ActionFlags::SCROLL_INTO_VIEW);
    }
    if (interfaces.editable_text && states.has(state::EDITABLE))
        || (interfaces.value
            && matches!(
                role,
                role::SLIDER | role::SPIN_BUTTON | role::SCROLL_BAR | role::DIAL | role::RATING
            ))
    {
        flags.insert(ActionFlags::SET_VALUE);
    }
    flags
}

/// Whether the object is drawn now (subtrees of hidden objects are not
/// walked).
pub fn is_shown(states: States) -> bool {
    states.has(state::SHOWING)
}

/// A number as a person reads it: no trailing zeros.
pub fn format_number(value: f64) -> String {
    if !value.is_finite() {
        return String::new();
    }
    let text = format!("{value:.3}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".into()
    } else {
        text.into()
    }
}

/// The action index `DoAction` gets for Crystal's activate: the first named
/// like a click, else the first.
pub fn activate_index<'a>(names: impl IntoIterator<Item = &'a str>) -> i32 {
    const PREFERRED: &[&str] = &[
        "click", "press", "activate", "jump", "toggle", "open", "select", "invoke",
    ];
    let names: Vec<String> = names.into_iter().map(str::to_ascii_lowercase).collect();
    PREFERRED
        .iter()
        .find_map(|wanted| names.iter().position(|name| name == wanted))
        .map_or(0, |index| index as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn states(bits: &[u32]) -> States {
        States(bits.iter().fold(0, |all, bit| all | (1 << bit)))
    }

    #[test]
    fn roles_follow_editability() {
        let plain = states(&[state::ENABLED, state::SHOWING]);
        let editable = states(&[state::ENABLED, state::EDITABLE]);
        let multi = states(&[state::EDITABLE, state::MULTI_LINE]);
        assert_eq!(map_role(role::PUSH_BUTTON, plain), Role::Button);
        assert_eq!(map_role(role::CHECK_BOX, plain), Role::Toggle);
        assert_eq!(map_role(role::TEXT, plain), Role::Label);
        assert_eq!(map_role(role::TEXT, editable), Role::TextField);
        assert_eq!(map_role(role::TEXT, multi), Role::TextArea);
        assert_eq!(map_role(role::ENTRY, editable), Role::TextField);
        assert_eq!(map_role(role::PASSWORD_TEXT, editable), Role::TextField);
        assert_eq!(map_role(role::TERMINAL, plain), Role::TextArea);
        assert_eq!(map_role(role::FRAME, plain), Role::Window);
        assert_eq!(map_role(role::LINK, plain), Role::Link);
        assert_eq!(map_role(500, plain), Role::Group);
    }

    #[test]
    fn passwords_are_secret_and_never_read() {
        let editable = states(&[state::ENABLED, state::EDITABLE, state::SHOWING]);
        assert!(map_states(role::PASSWORD_TEXT, editable).contains(StateFlags::SECRET));
        assert!(!wants_text(role::PASSWORD_TEXT, editable, false));
        assert!(wants_text(role::ENTRY, editable, true));
        // Written, never read.
        let interfaces = Interfaces {
            editable_text: true,
            component: true,
            ..Interfaces::default()
        };
        assert!(
            map_actions(role::PASSWORD_TEXT, editable, interfaces, 0)
                .contains(ActionFlags::SET_VALUE)
        );
    }

    #[test]
    fn states_and_actions_map() {
        let words = States::from_words(&[
            (1 << state::ENABLED)
                | (1 << state::FOCUSABLE)
                | (1 << state::FOCUSED)
                | (1 << state::CHECKED),
            0,
        ]);
        let flags = map_states(role::CHECK_BOX, words);
        assert!(flags.contains(StateFlags::FOCUSED));
        assert!(flags.contains(StateFlags::CHECKED));
        assert!(!flags.contains(StateFlags::DISABLED));
        let interfaces = Interfaces::from_names([
            "org.a11y.atspi.Accessible",
            "org.a11y.atspi.Action",
            "org.a11y.atspi.Component",
        ]);
        let actions = map_actions(role::CHECK_BOX, words, interfaces, 1);
        assert!(actions.contains(ActionFlags::ACTIVATE));
        assert!(actions.contains(ActionFlags::FOCUS));
        assert!(!actions.contains(ActionFlags::SET_VALUE));
        // A disabled object offers nothing.
        assert_eq!(
            map_actions(role::CHECK_BOX, States(0), interfaces, 1),
            ActionFlags::NONE
        );
        assert!(map_states(role::CHECK_BOX, States(0)).contains(StateFlags::DISABLED));
    }

    #[test]
    fn numbers_and_action_names() {
        assert_eq!(format_number(50.0), "50");
        assert_eq!(format_number(0.25), "0.25");
        assert_eq!(format_number(-0.0001), "0");
        assert_eq!(activate_index(["Expand", "Press"]), 1);
        assert_eq!(activate_index(["custom"]), 0);
    }
}
