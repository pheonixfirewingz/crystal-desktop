//! Window management configuration: window rules, hot corners, keyboard
//! shortcuts (with conflict detection), and session restore.

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fmt;

/// Maximum number of configured window rules.
pub const MAX_WINDOW_RULES: usize = 64;
/// Maximum length of a window rule matcher string (`app_id` or `tag`).
pub const MAX_RULE_MATCH_BYTES: usize = 255;

/// Modifier bitmask matching `crystal_shell_v1.register_shortcut`.
pub const MOD_SHIFT: u8 = 1;
pub const MOD_CTRL: u8 = 2;
pub const MOD_ALT: u8 = 4;
pub const MOD_SUPER: u8 = 8;

/// A per-window placement and appearance rule matched on `xdg_toplevel.app_id`
/// and/or `xdg_toplevel_tag_v1`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowRule {
    /// Matches `app_id` (case-insensitive exact or dot-suffix match). Empty matches any.
    pub app_id: String,
    /// Matches `xdg_toplevel_tag_v1` tag (exact). Empty matches any.
    pub tag: String,
    /// Target workspace `1..=9` (1-based).
    pub workspace: Option<u8>,
    /// Initial floating frame size `(width, height)` in logical pixels.
    pub size: Option<(u32, u32)>,
    /// Initial floating frame position `(x, y)` in logical pixels.
    pub position: Option<(i32, i32)>,
    /// Force floating (`Some(true)`) or tiled (`Some(false)`).
    pub floating: Option<bool>,
    /// Force always-on-top.
    pub always_on_top: Option<bool>,
    /// Force Picture-in-Picture mode.
    pub pip: Option<bool>,
    /// Surface content opacity percentage `10..=100`.
    pub opacity: Option<u8>,
}

impl WindowRule {
    pub fn is_valid(&self) -> bool {
        if self.app_id.is_empty() && self.tag.is_empty() {
            return false;
        }
        if self.app_id.len() > MAX_RULE_MATCH_BYTES
            || self.tag.len() > MAX_RULE_MATCH_BYTES
            || self.app_id.chars().any(char::is_control)
            || self.tag.chars().any(char::is_control)
        {
            return false;
        }
        if let Some(ws) = self.workspace
            && !(1..=9).contains(&ws)
        {
            return false;
        }
        if let Some((w, h)) = self.size
            && (w < 64 || h < 64 || w > 16384 || h > 16384)
        {
            return false;
        }
        if let Some(op) = self.opacity
            && !(10..=100).contains(&op)
        {
            return false;
        }
        true
    }

    /// Whether this rule matches a toplevel with `app_id` and optional `tag`.
    pub fn matches(&self, app_id: &str, tag: Option<&str>) -> bool {
        if self.app_id.is_empty() && self.tag.is_empty() {
            return false;
        }
        if !self.app_id.is_empty() {
            let (needle, hay) = (self.app_id.as_bytes(), app_id.as_bytes());
            let exact = hay.eq_ignore_ascii_case(needle);
            let suffix = hay.len() > needle.len() && {
                let (head, tail) = hay.split_at(hay.len() - needle.len());
                head.ends_with(b".") && tail.eq_ignore_ascii_case(needle)
            };
            if !exact && !suffix {
                return false;
            }
        }
        if !self.tag.is_empty() && tag != Some(self.tag.as_str()) {
            return false;
        }
        true
    }

    /// Converts `opacity` (10..=100) into a `wp_alpha_modifier_v1` `u32` multiplier.
    pub fn opacity_u32(&self) -> Option<u32> {
        self.opacity.map(|pct| {
            let pct = pct.clamp(10, 100);
            if pct == 100 {
                u32::MAX
            } else {
                ((u64::from(pct) * u64::from(u32::MAX) + 50) / 100) as u32
            }
        })
    }

    /// Human-readable summary of matcher and effects for Refract.
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(ws) = self.workspace {
            parts.push(format!("Workspace {ws}"));
        }
        if let Some(f) = self.floating {
            parts.push(if f { "Floating" } else { "Tiled" }.into());
        }
        if self.always_on_top == Some(true) {
            parts.push("Always on top".into());
        }
        if self.pip == Some(true) {
            parts.push("PiP".into());
        }
        if let Some((w, h)) = self.size {
            parts.push(format!("{w}×{h}"));
        }
        if let Some((x, y)) = self.position {
            parts.push(format!("at {x},{y}"));
        }
        if let Some(op) = self.opacity {
            parts.push(format!("{op}% opacity"));
        }
        if parts.is_empty() {
            "No overrides".into()
        } else {
            parts.join(" · ")
        }
    }
}

/// Action triggered when the pointer hits a configured screen corner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HotCornerAction {
    #[default]
    None,
    Overview,
    Start,
    QuickSettings,
    Notifications,
    ShowDesktop,
    Lock,
}

pub const HOT_CORNER_ACTIONS: [HotCornerAction; 7] = [
    HotCornerAction::None,
    HotCornerAction::Overview,
    HotCornerAction::Start,
    HotCornerAction::QuickSettings,
    HotCornerAction::Notifications,
    HotCornerAction::ShowDesktop,
    HotCornerAction::Lock,
];

impl HotCornerAction {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Overview => "overview",
            Self::Start => "start",
            Self::QuickSettings => "quick_settings",
            Self::Notifications => "notifications",
            Self::ShowDesktop => "show_desktop",
            Self::Lock => "lock",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::None => "Off",
            Self::Overview => "Overview",
            Self::Start => "Start menu",
            Self::QuickSettings => "Quick Settings",
            Self::Notifications => "Notification centre",
            Self::ShowDesktop => "Show desktop",
            Self::Lock => "Lock screen",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "none" | "off" | "" => Some(Self::None),
            "overview" => Some(Self::Overview),
            "start" | "start menu" => Some(Self::Start),
            "quick_settings" | "quick settings" => Some(Self::QuickSettings),
            "notifications" | "notification centre" | "notification center" => {
                Some(Self::Notifications)
            }
            "show_desktop" | "show desktop" => Some(Self::ShowDesktop),
            "lock" | "lock screen" => Some(Self::Lock),
            _ => None,
        }
    }
}

/// Per-corner hot-corner assignments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HotCorners {
    pub top_left: HotCornerAction,
    pub top_right: HotCornerAction,
    pub bottom_left: HotCornerAction,
    pub bottom_right: HotCornerAction,
}

/// A parsed keyboard shortcut (`mods` bitmask + Linux evdev keycode).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    pub mods: u8,
    pub key: u32,
}

impl KeyCombo {
    pub const fn new(mods: u8, key: u32) -> Self {
        Self { mods, key }
    }

    /// Parses a string like `"Super+Shift+Space"` or `"Ctrl+Alt+T"`.
    pub fn parse(input: &str) -> Option<Self> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return None;
        }
        let mut mods = 0u8;
        let mut key = None;
        for part in trimmed.split('+') {
            let token = part.trim();
            if token.is_empty() {
                return None;
            }
            let is = |names: &[&str]| names.iter().any(|name| token.eq_ignore_ascii_case(name));
            if is(&["shift", "⇧"]) {
                mods |= MOD_SHIFT;
            } else if is(&["ctrl", "control"]) {
                mods |= MOD_CTRL;
            } else if is(&["alt"]) {
                mods |= MOD_ALT;
            } else if is(&["super", "meta", "logo"]) {
                mods |= MOD_SUPER;
            } else if key.is_some() {
                return None;
            } else {
                key = Some(parse_evdev_key(token)?);
            }
        }
        // Compositor shortcuts require at least one modifier unless it's a function key.
        let key = key?;
        let is_fn = (59..=68).contains(&key) || matches!(key, 87 | 88);
        if mods == 0 && !is_fn {
            return None;
        }
        Some(Self { mods, key })
    }
}

/// The canonical spelling, modifiers first: `Super+Ctrl+Alt+Shift+Key`.
/// [`KeyCombo::parse`] reads it back.
impl fmt::Display for KeyCombo {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (bit, name) in [
            (MOD_SUPER, "Super"),
            (MOD_CTRL, "Ctrl"),
            (MOD_ALT, "Alt"),
            (MOD_SHIFT, "Shift"),
        ] {
            if self.mods & bit != 0 {
                write!(formatter, "{name}+")?;
            }
        }
        formatter.write_str(evdev_key_name(self.key).unwrap_or("Unknown"))
    }
}

/// Every configurable compositor keyboard shortcut action.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShortcutAction {
    StartSearch,
    OpenTerminal,
    OpenTerminalAlt,
    OpenFiles,
    OpenBrowser,
    CloseWindow,
    ClipboardHistory,
    FlipSplit,
    ToggleFullscreen,
    ToggleLayout,
    QuickSettings,
    Notifications,
    Overview,
    ShowDesktop,
    ToggleAlwaysOnTop,
    TogglePip,
    LockScreen,
    Screenshot,
    SwitchKeyboardLayout,
    ToggleScreenReader,
    EmojiPicker,
    ZoomIn,
    ZoomOut,
    FocusLeft,
    FocusRight,
    FocusUp,
    FocusDown,
    MoveOrSnapLeft,
    MoveOrSnapRight,
    MoveOrSnapUp,
    MoveOrSnapDown,
    SnapTopLeft,
    SnapTopRight,
    SnapBottomLeft,
    SnapBottomRight,
}

pub const SHORTCUT_ACTIONS: [ShortcutAction; 35] = [
    ShortcutAction::StartSearch,
    ShortcutAction::OpenTerminal,
    ShortcutAction::OpenTerminalAlt,
    ShortcutAction::OpenFiles,
    ShortcutAction::OpenBrowser,
    ShortcutAction::CloseWindow,
    ShortcutAction::ClipboardHistory,
    ShortcutAction::FlipSplit,
    ShortcutAction::ToggleFullscreen,
    ShortcutAction::ToggleLayout,
    ShortcutAction::QuickSettings,
    ShortcutAction::Notifications,
    ShortcutAction::Overview,
    ShortcutAction::ShowDesktop,
    ShortcutAction::ToggleAlwaysOnTop,
    ShortcutAction::TogglePip,
    ShortcutAction::LockScreen,
    ShortcutAction::Screenshot,
    ShortcutAction::SwitchKeyboardLayout,
    ShortcutAction::ToggleScreenReader,
    ShortcutAction::EmojiPicker,
    ShortcutAction::ZoomIn,
    ShortcutAction::ZoomOut,
    ShortcutAction::FocusLeft,
    ShortcutAction::FocusRight,
    ShortcutAction::FocusUp,
    ShortcutAction::FocusDown,
    ShortcutAction::MoveOrSnapLeft,
    ShortcutAction::MoveOrSnapRight,
    ShortcutAction::MoveOrSnapUp,
    ShortcutAction::MoveOrSnapDown,
    ShortcutAction::SnapTopLeft,
    ShortcutAction::SnapTopRight,
    ShortcutAction::SnapBottomLeft,
    ShortcutAction::SnapBottomRight,
];

impl ShortcutAction {
    pub const fn id(self) -> &'static str {
        match self {
            Self::StartSearch => "start_search",
            Self::OpenTerminal => "open_terminal",
            Self::OpenTerminalAlt => "open_terminal_alt",
            Self::OpenFiles => "open_files",
            Self::OpenBrowser => "open_browser",
            Self::CloseWindow => "close_window",
            Self::ClipboardHistory => "clipboard_history",
            Self::FlipSplit => "flip_split",
            Self::ToggleFullscreen => "toggle_fullscreen",
            Self::ToggleLayout => "toggle_layout",
            Self::QuickSettings => "quick_settings",
            Self::Notifications => "notifications",
            Self::Overview => "overview",
            Self::ShowDesktop => "show_desktop",
            Self::ToggleAlwaysOnTop => "toggle_always_on_top",
            Self::TogglePip => "toggle_pip",
            Self::LockScreen => "lock_screen",
            Self::Screenshot => "screenshot",
            Self::SwitchKeyboardLayout => "switch_keyboard_layout",
            Self::ToggleScreenReader => "toggle_screen_reader",
            Self::EmojiPicker => "emoji_picker",
            Self::ZoomIn => "zoom_in",
            Self::ZoomOut => "zoom_out",
            Self::FocusLeft => "focus_left",
            Self::FocusRight => "focus_right",
            Self::FocusUp => "focus_up",
            Self::FocusDown => "focus_down",
            Self::MoveOrSnapLeft => "move_or_snap_left",
            Self::MoveOrSnapRight => "move_or_snap_right",
            Self::MoveOrSnapUp => "move_or_snap_up",
            Self::MoveOrSnapDown => "move_or_snap_down",
            Self::SnapTopLeft => "snap_top_left",
            Self::SnapTopRight => "snap_top_right",
            Self::SnapBottomLeft => "snap_bottom_left",
            Self::SnapBottomRight => "snap_bottom_right",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::StartSearch => "Start with search",
            Self::OpenTerminal => "Open terminal",
            Self::OpenTerminalAlt => "Open terminal (alt)",
            Self::OpenFiles => "Open files",
            Self::OpenBrowser => "Open web browser",
            Self::CloseWindow => "Close window",
            Self::ClipboardHistory => "Clipboard history",
            Self::FlipSplit => "Flip tiling split",
            Self::ToggleFullscreen => "Toggle fullscreen",
            Self::ToggleLayout => "Switch tiling / floating",
            Self::QuickSettings => "Quick Settings",
            Self::Notifications => "Notification centre",
            Self::Overview => "Workspace overview",
            Self::ShowDesktop => "Show desktop",
            Self::ToggleAlwaysOnTop => "Always on top",
            Self::TogglePip => "Picture-in-Picture",
            Self::LockScreen => "Lock screen",
            Self::Screenshot => "Take a screenshot",
            Self::SwitchKeyboardLayout => "Switch keyboard layout",
            Self::ToggleScreenReader => "Screen reader on or off",
            Self::EmojiPicker => "Emoji and symbols",
            Self::ZoomIn => "Magnifier: zoom in",
            Self::ZoomOut => "Magnifier: zoom out",
            Self::FocusLeft => "Focus left",
            Self::FocusRight => "Focus right",
            Self::FocusUp => "Focus up",
            Self::FocusDown => "Focus down",
            Self::MoveOrSnapLeft => "Swap / snap left",
            Self::MoveOrSnapRight => "Swap / snap right",
            Self::MoveOrSnapUp => "Swap / maximize",
            Self::MoveOrSnapDown => "Swap / restore or minimize",
            Self::SnapTopLeft => "Snap top-left quarter",
            Self::SnapTopRight => "Snap top-right quarter",
            Self::SnapBottomLeft => "Snap bottom-left quarter",
            Self::SnapBottomRight => "Snap bottom-right quarter",
        }
    }

    pub const fn category(self) -> &'static str {
        match self {
            Self::StartSearch
            | Self::QuickSettings
            | Self::Notifications
            | Self::Overview
            | Self::ShowDesktop
            | Self::ClipboardHistory
            | Self::LockScreen
            | Self::Screenshot
            | Self::SwitchKeyboardLayout
            | Self::ToggleScreenReader
            | Self::EmojiPicker
            | Self::ZoomIn
            | Self::ZoomOut => "Desktop & Shell",
            Self::OpenTerminal | Self::OpenTerminalAlt | Self::OpenFiles | Self::OpenBrowser => {
                "Applications"
            }
            Self::CloseWindow
            | Self::FlipSplit
            | Self::ToggleFullscreen
            | Self::ToggleLayout
            | Self::ToggleAlwaysOnTop
            | Self::TogglePip
            | Self::FocusLeft
            | Self::FocusRight
            | Self::FocusUp
            | Self::FocusDown
            | Self::MoveOrSnapLeft
            | Self::MoveOrSnapRight
            | Self::MoveOrSnapUp
            | Self::MoveOrSnapDown
            | Self::SnapTopLeft
            | Self::SnapTopRight
            | Self::SnapBottomLeft
            | Self::SnapBottomRight => "Windows",
        }
    }

    pub const fn default_combo(self) -> KeyCombo {
        match self {
            Self::StartSearch => KeyCombo::new(MOD_SUPER, 19), // R
            Self::OpenTerminal => KeyCombo::new(MOD_SUPER, 16), // Q
            Self::OpenTerminalAlt => KeyCombo::new(MOD_SUPER, 20), // T
            Self::OpenFiles => KeyCombo::new(MOD_SUPER, 18),   // E
            Self::OpenBrowser => KeyCombo::new(MOD_SUPER, 48), // B
            Self::CloseWindow => KeyCombo::new(MOD_SUPER, 46), // C
            Self::ClipboardHistory => KeyCombo::new(MOD_SUPER, 47), // V
            Self::FlipSplit => KeyCombo::new(MOD_SUPER, 36),   // J
            Self::ToggleFullscreen => KeyCombo::new(MOD_SUPER, 33), // F
            Self::ToggleLayout => KeyCombo::new(MOD_SUPER | MOD_SHIFT, 57), // Space
            Self::QuickSettings => KeyCombo::new(MOD_SUPER, 30), // A
            Self::Notifications => KeyCombo::new(MOD_SUPER, 49), // N
            Self::Overview => KeyCombo::new(MOD_SUPER, 15),    // Tab
            Self::ShowDesktop => KeyCombo::new(MOD_SUPER, 32), // D
            Self::ToggleAlwaysOnTop => KeyCombo::new(MOD_SUPER, 25), // P
            Self::TogglePip => KeyCombo::new(MOD_SUPER | MOD_SHIFT, 25), // P
            Self::LockScreen => KeyCombo::new(MOD_SUPER, 38),  // L
            Self::Screenshot => KeyCombo::new(0, 99),          // Print
            Self::SwitchKeyboardLayout => KeyCombo::new(MOD_SUPER, 57), // Space
            Self::ToggleScreenReader => KeyCombo::new(MOD_SUPER | MOD_CTRL, 28), // Enter
            Self::EmojiPicker => KeyCombo::new(MOD_SUPER, 52), // .
            Self::ZoomIn => KeyCombo::new(MOD_SUPER, 13),      // =
            Self::ZoomOut => KeyCombo::new(MOD_SUPER, 12),     // -
            Self::FocusLeft => KeyCombo::new(MOD_SUPER, 105),
            Self::FocusRight => KeyCombo::new(MOD_SUPER, 106),
            Self::FocusUp => KeyCombo::new(MOD_SUPER, 103),
            Self::FocusDown => KeyCombo::new(MOD_SUPER, 108),
            Self::MoveOrSnapLeft => KeyCombo::new(MOD_SUPER | MOD_SHIFT, 105),
            Self::MoveOrSnapRight => KeyCombo::new(MOD_SUPER | MOD_SHIFT, 106),
            Self::MoveOrSnapUp => KeyCombo::new(MOD_SUPER | MOD_SHIFT, 103),
            Self::MoveOrSnapDown => KeyCombo::new(MOD_SUPER | MOD_SHIFT, 108),
            Self::SnapTopLeft => KeyCombo::new(MOD_SUPER | MOD_CTRL, 2), // 1
            Self::SnapTopRight => KeyCombo::new(MOD_SUPER | MOD_CTRL, 3), // 2
            Self::SnapBottomLeft => KeyCombo::new(MOD_SUPER | MOD_CTRL, 4), // 3
            Self::SnapBottomRight => KeyCombo::new(MOD_SUPER | MOD_CTRL, 5), // 4
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        SHORTCUT_ACTIONS
            .into_iter()
            .find(|action| action.id() == id)
    }
}

/// Resolves the effective shortcut for `action`, honouring overrides in `shortcuts`
/// (`""` disables an action).
pub fn effective_shortcut(
    shortcuts: &BTreeMap<String, String>,
    action: ShortcutAction,
) -> Option<KeyCombo> {
    match shortcuts.get(action.id()) {
        None => Some(action.default_combo()),
        Some(raw) if raw.trim().is_empty() => None,
        Some(raw) => KeyCombo::parse(raw).or_else(|| Some(action.default_combo())),
    }
}

/// Returns every other [`ShortcutAction`] currently bound to `combo`.
pub fn shortcut_conflicts(
    shortcuts: &BTreeMap<String, String>,
    for_action: ShortcutAction,
    combo: KeyCombo,
) -> Vec<ShortcutAction> {
    SHORTCUT_ACTIONS
        .into_iter()
        .filter(|&other| other != for_action && effective_shortcut(shortcuts, other) == Some(combo))
        .collect()
}

/// Looks up the first action bound to `(mods, key)`.
pub fn shortcut_action_for(
    shortcuts: &BTreeMap<String, String>,
    mods: u8,
    key: u32,
) -> Option<ShortcutAction> {
    let combo = KeyCombo::new(mods, key);
    SHORTCUT_ACTIONS
        .into_iter()
        .find(|&action| effective_shortcut(shortcuts, action) == Some(combo))
}

/// Linux evdev keycodes Crystal can bind, with their display names.
/// [`parse_evdev_key`] accepts every name in any case.
const KEY_NAMES: [(u32, &str); 73] = [
    (1, "Escape"),
    (2, "1"),
    (3, "2"),
    (4, "3"),
    (5, "4"),
    (6, "5"),
    (7, "6"),
    (8, "7"),
    (9, "8"),
    (10, "9"),
    (11, "0"),
    (12, "Minus"),
    (13, "Equal"),
    (14, "Backspace"),
    (15, "Tab"),
    (16, "Q"),
    (17, "W"),
    (18, "E"),
    (19, "R"),
    (20, "T"),
    (21, "Y"),
    (22, "U"),
    (23, "I"),
    (24, "O"),
    (25, "P"),
    (26, "LeftBracket"),
    (27, "RightBracket"),
    (28, "Return"),
    (30, "A"),
    (31, "S"),
    (32, "D"),
    (33, "F"),
    (34, "G"),
    (35, "H"),
    (36, "J"),
    (37, "K"),
    (38, "L"),
    (39, "Semicolon"),
    (40, "Apostrophe"),
    (41, "Grave"),
    (43, "Backslash"),
    (44, "Z"),
    (45, "X"),
    (46, "C"),
    (47, "V"),
    (48, "B"),
    (49, "N"),
    (50, "M"),
    (51, "Comma"),
    (52, "Period"),
    (53, "Slash"),
    (57, "Space"),
    (59, "F1"),
    (60, "F2"),
    (61, "F3"),
    (62, "F4"),
    (63, "F5"),
    (64, "F6"),
    (65, "F7"),
    (66, "F8"),
    (67, "F9"),
    (68, "F10"),
    (87, "F11"),
    (88, "F12"),
    (102, "Home"),
    (103, "Up"),
    (104, "PageUp"),
    (105, "Left"),
    (106, "Right"),
    (107, "End"),
    (108, "Down"),
    (109, "PageDown"),
    (111, "Delete"),
];

/// Further spellings [`parse_evdev_key`] accepts.
const KEY_ALIASES: [(&str, u32); 14] = [
    ("esc", 1),
    ("-", 12),
    ("=", 13),
    ("[", 26),
    ("]", 27),
    ("enter", 28),
    (";", 39),
    ("'", 40),
    ("`", 41),
    ("\\", 43),
    (",", 51),
    (".", 52),
    ("/", 53),
    ("del", 111),
];

/// Maps a Linux evdev keycode to a display name.
pub const fn evdev_key_name(key: u32) -> Option<&'static str> {
    let mut index = 0;
    while index < KEY_NAMES.len() {
        if KEY_NAMES[index].0 == key {
            return Some(KEY_NAMES[index].1);
        }
        index += 1;
    }
    None
}

/// Parses a key name (case-insensitive) into a Linux evdev keycode.
pub fn parse_evdev_key(name: &str) -> Option<u32> {
    let name = name.trim();
    KEY_NAMES
        .iter()
        .find_map(|&(key, known)| name.eq_ignore_ascii_case(known).then_some(key))
        .or_else(|| {
            KEY_ALIASES
                .iter()
                .find_map(|&(alias, key)| name.eq_ignore_ascii_case(alias).then_some(key))
        })
}

pub(crate) fn parse_window_rules(object: &Map<String, Value>) -> Vec<WindowRule> {
    let Some(items) = object.get("window_rules").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut rules = Vec::new();
    for item in items.iter().take(MAX_WINDOW_RULES) {
        let Some(map) = item.as_object() else {
            continue;
        };
        let app_id = map
            .get("app_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let tag = map
            .get("tag")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let workspace = map
            .get("workspace")
            .and_then(Value::as_u64)
            .and_then(|v| u8::try_from(v).ok());
        let size = map.get("size").and_then(Value::as_array).and_then(|arr| {
            if arr.len() == 2 {
                Some((
                    u32::try_from(arr[0].as_u64()?).ok()?,
                    u32::try_from(arr[1].as_u64()?).ok()?,
                ))
            } else {
                None
            }
        });
        let position = map
            .get("position")
            .and_then(Value::as_array)
            .and_then(|arr| {
                if arr.len() == 2 {
                    Some((
                        i32::try_from(arr[0].as_i64()?).ok()?,
                        i32::try_from(arr[1].as_i64()?).ok()?,
                    ))
                } else {
                    None
                }
            });
        let floating = map.get("floating").and_then(Value::as_bool);
        let always_on_top = map.get("always_on_top").and_then(Value::as_bool);
        let pip = map.get("pip").and_then(Value::as_bool);
        let opacity = map
            .get("opacity")
            .and_then(Value::as_u64)
            .and_then(|v| u8::try_from(v).ok());
        let rule = WindowRule {
            app_id,
            tag,
            workspace,
            size,
            position,
            floating,
            always_on_top,
            pip,
            opacity,
        };
        if rule.is_valid() {
            rules.push(rule);
        }
    }
    rules
}

pub(crate) fn serialize_window_rules(rules: &[WindowRule]) -> Value {
    Value::Array(
        rules
            .iter()
            .filter(|rule| rule.is_valid())
            .map(|rule| {
                let mut map = Map::new();
                if !rule.app_id.is_empty() {
                    map.insert("app_id".into(), json!(rule.app_id));
                }
                if !rule.tag.is_empty() {
                    map.insert("tag".into(), json!(rule.tag));
                }
                if let Some(ws) = rule.workspace {
                    map.insert("workspace".into(), json!(ws));
                }
                if let Some((w, h)) = rule.size {
                    map.insert("size".into(), json!([w, h]));
                }
                if let Some((x, y)) = rule.position {
                    map.insert("position".into(), json!([x, y]));
                }
                if let Some(f) = rule.floating {
                    map.insert("floating".into(), json!(f));
                }
                if let Some(aot) = rule.always_on_top {
                    map.insert("always_on_top".into(), json!(aot));
                }
                if let Some(pip) = rule.pip {
                    map.insert("pip".into(), json!(pip));
                }
                if let Some(op) = rule.opacity {
                    map.insert("opacity".into(), json!(op));
                }
                Value::Object(map)
            })
            .collect(),
    )
}

pub(crate) fn parse_hot_corners(object: &Map<String, Value>) -> HotCorners {
    let Some(map) = object.get("hot_corners").and_then(Value::as_object) else {
        return HotCorners::default();
    };
    let field = |name: &str| {
        map.get(name)
            .and_then(Value::as_str)
            .and_then(HotCornerAction::parse)
            .unwrap_or_default()
    };
    HotCorners {
        top_left: field("top_left"),
        top_right: field("top_right"),
        bottom_left: field("bottom_left"),
        bottom_right: field("bottom_right"),
    }
}

pub(crate) fn serialize_hot_corners(corners: HotCorners) -> Value {
    json!({
        "top_left": corners.top_left.as_str(),
        "top_right": corners.top_right.as_str(),
        "bottom_left": corners.bottom_left.as_str(),
        "bottom_right": corners.bottom_right.as_str(),
    })
}

pub(crate) fn parse_shortcuts(object: &Map<String, Value>) -> BTreeMap<String, String> {
    let Some(map) = object.get("shortcuts").and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (key, value) in map {
        if ShortcutAction::from_id(key).is_none() {
            continue;
        }
        let Some(raw) = value.as_str() else {
            continue;
        };
        if raw.trim().is_empty() {
            out.insert(key.clone(), String::new());
        } else if let Some(combo) = KeyCombo::parse(raw) {
            out.insert(key.clone(), combo.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_rule_matching_and_opacity() {
        let rule = WindowRule {
            app_id: "onyx".into(),
            tag: "scratch".into(),
            workspace: Some(2),
            opacity: Some(85),
            ..Default::default()
        };
        assert!(rule.is_valid());
        assert!(rule.matches("crystal.onyx", Some("scratch")));
        assert!(!rule.matches("crystal.onyx", Some("other")));
        assert!(!rule.matches("crystal.lattice", Some("scratch")));
        let op = rule.opacity_u32().unwrap();
        assert!(op > u32::MAX / 2 && op < u32::MAX);
    }

    #[test]
    fn key_combo_roundtrip_and_conflict_detection() {
        let combo = KeyCombo::parse("super+shift+space").unwrap();
        assert_eq!(combo.to_string(), "Super+Shift+Space");
        assert_eq!(KeyCombo::parse("plain_a"), None);
        assert_eq!(KeyCombo::parse("F11").unwrap().to_string(), "F11");

        let mut map = BTreeMap::new();
        // Bind CloseWindow to Super+Q, which conflicts with OpenTerminal.
        let conflict_combo = KeyCombo::parse("Super+Q").unwrap();
        let conflicts = shortcut_conflicts(&map, ShortcutAction::CloseWindow, conflict_combo);
        assert_eq!(conflicts, vec![ShortcutAction::OpenTerminal]);

        map.insert(ShortcutAction::OpenTerminal.id().into(), String::new());
        assert!(shortcut_conflicts(&map, ShortcutAction::CloseWindow, conflict_combo).is_empty());
        assert_eq!(effective_shortcut(&map, ShortcutAction::OpenTerminal), None);
    }

    #[test]
    fn key_names_and_aliases_parse_back() {
        for key in 0..256 {
            if let Some(name) = evdev_key_name(key) {
                assert_eq!(parse_evdev_key(name), Some(key), "{name}");
                assert_eq!(parse_evdev_key(&name.to_ascii_uppercase()), Some(key));
            }
        }
        for (alias, key) in [
            ("esc", 1),
            ("Enter", 28),
            ("\\", 43),
            ("DEL", 111),
            (" . ", 52),
        ] {
            assert_eq!(parse_evdev_key(alias), Some(key), "{alias}");
        }
        assert_eq!(parse_evdev_key("nope"), None);
        assert_eq!(
            KeyCombo::parse("CONTROL+⇧+enter"),
            Some(KeyCombo::new(MOD_CTRL | MOD_SHIFT, 28))
        );
        assert_eq!(KeyCombo::parse("Super+A+B"), None);
        assert_eq!(KeyCombo::parse("Super+"), None);
    }

    #[test]
    fn window_rule_app_id_matches_whole_or_after_a_dot() {
        let rule = WindowRule {
            app_id: "Onyx".into(),
            ..Default::default()
        };
        assert!(rule.matches("onyx", None));
        assert!(rule.matches("CRYSTAL.ONYX", None));
        assert!(!rule.matches("crystalonyx", None));
        assert!(!rule.matches("x.onyx2", None));
        assert!(!rule.matches("é.onyxé", None));
        assert!(rule.matches("é.onyx", None));
    }

    #[test]
    fn hot_corner_roundtrip() {
        for action in HOT_CORNER_ACTIONS {
            assert_eq!(HotCornerAction::parse(action.as_str()), Some(action));
            assert_eq!(HotCornerAction::parse(action.label()), Some(action));
        }
    }
}
