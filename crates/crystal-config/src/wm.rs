//! Window management configuration: window rules, hot corners, keyboard
//! shortcuts (with conflict detection), and session restore.

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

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
            let needle = self.app_id.to_ascii_lowercase();
            let hay = app_id.to_ascii_lowercase();
            let exact = hay == needle;
            let suffix = hay.ends_with(&format!(".{needle}"));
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
            match token.to_ascii_lowercase().as_str() {
                "shift" | "⇧" => mods |= MOD_SHIFT,
                "ctrl" | "control" => mods |= MOD_CTRL,
                "alt" => mods |= MOD_ALT,
                "super" | "meta" | "logo" => mods |= MOD_SUPER,
                other => {
                    if key.is_some() {
                        return None;
                    }
                    key = parse_evdev_key(other);
                    key?;
                }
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

    /// Formats the combo in canonical human-readable order (`Super+Ctrl+Alt+Shift+Key`).
    pub fn format(self) -> String {
        let mut parts: Vec<&str> = Vec::with_capacity(5);
        if self.mods & MOD_SUPER != 0 {
            parts.push("Super");
        }
        if self.mods & MOD_CTRL != 0 {
            parts.push("Ctrl");
        }
        if self.mods & MOD_ALT != 0 {
            parts.push("Alt");
        }
        if self.mods & MOD_SHIFT != 0 {
            parts.push("Shift");
        }
        parts.push(evdev_key_name(self.key).unwrap_or("Unknown"));
        parts.join("+")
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

/// Maps a Linux evdev keycode to a display name.
pub const fn evdev_key_name(key: u32) -> Option<&'static str> {
    match key {
        1 => Some("Escape"),
        2 => Some("1"),
        3 => Some("2"),
        4 => Some("3"),
        5 => Some("4"),
        6 => Some("5"),
        7 => Some("6"),
        8 => Some("7"),
        9 => Some("8"),
        10 => Some("9"),
        11 => Some("0"),
        12 => Some("Minus"),
        13 => Some("Equal"),
        14 => Some("Backspace"),
        15 => Some("Tab"),
        16 => Some("Q"),
        17 => Some("W"),
        18 => Some("E"),
        19 => Some("R"),
        20 => Some("T"),
        21 => Some("Y"),
        22 => Some("U"),
        23 => Some("I"),
        24 => Some("O"),
        25 => Some("P"),
        26 => Some("LeftBracket"),
        27 => Some("RightBracket"),
        28 => Some("Return"),
        30 => Some("A"),
        31 => Some("S"),
        32 => Some("D"),
        33 => Some("F"),
        34 => Some("G"),
        35 => Some("H"),
        36 => Some("J"),
        37 => Some("K"),
        38 => Some("L"),
        39 => Some("Semicolon"),
        40 => Some("Apostrophe"),
        41 => Some("Grave"),
        43 => Some("Backslash"),
        44 => Some("Z"),
        45 => Some("X"),
        46 => Some("C"),
        47 => Some("V"),
        48 => Some("B"),
        49 => Some("N"),
        50 => Some("M"),
        51 => Some("Comma"),
        52 => Some("Period"),
        53 => Some("Slash"),
        57 => Some("Space"),
        59 => Some("F1"),
        60 => Some("F2"),
        61 => Some("F3"),
        62 => Some("F4"),
        63 => Some("F5"),
        64 => Some("F6"),
        65 => Some("F7"),
        66 => Some("F8"),
        67 => Some("F9"),
        68 => Some("F10"),
        87 => Some("F11"),
        88 => Some("F12"),
        102 => Some("Home"),
        103 => Some("Up"),
        104 => Some("PageUp"),
        105 => Some("Left"),
        106 => Some("Right"),
        107 => Some("End"),
        108 => Some("Down"),
        109 => Some("PageDown"),
        111 => Some("Delete"),
        _ => None,
    }
}

/// Parses a key name (case-insensitive) into a Linux evdev keycode.
pub fn parse_evdev_key(name: &str) -> Option<u32> {
    match name.trim().to_ascii_lowercase().as_str() {
        "escape" | "esc" => Some(1),
        "1" => Some(2),
        "2" => Some(3),
        "3" => Some(4),
        "4" => Some(5),
        "5" => Some(6),
        "6" => Some(7),
        "7" => Some(8),
        "8" => Some(9),
        "9" => Some(10),
        "0" => Some(11),
        "minus" | "-" => Some(12),
        "equal" | "=" => Some(13),
        "backspace" => Some(14),
        "tab" => Some(15),
        "q" => Some(16),
        "w" => Some(17),
        "e" => Some(18),
        "r" => Some(19),
        "t" => Some(20),
        "y" => Some(21),
        "u" => Some(22),
        "i" => Some(23),
        "o" => Some(24),
        "p" => Some(25),
        "leftbracket" | "[" => Some(26),
        "rightbracket" | "]" => Some(27),
        "return" | "enter" => Some(28),
        "a" => Some(30),
        "s" => Some(31),
        "d" => Some(32),
        "f" => Some(33),
        "g" => Some(34),
        "h" => Some(35),
        "j" => Some(36),
        "k" => Some(37),
        "l" => Some(38),
        "semicolon" | ";" => Some(39),
        "apostrophe" | "'" => Some(40),
        "grave" | "`" => Some(41),
        "backslash" | "\\" => Some(43),
        "z" => Some(44),
        "x" => Some(45),
        "c" => Some(46),
        "v" => Some(47),
        "b" => Some(48),
        "n" => Some(49),
        "m" => Some(50),
        "comma" | "," => Some(51),
        "period" | "." => Some(52),
        "slash" | "/" => Some(53),
        "space" => Some(57),
        "f1" => Some(59),
        "f2" => Some(60),
        "f3" => Some(61),
        "f4" => Some(62),
        "f5" => Some(63),
        "f6" => Some(64),
        "f7" => Some(65),
        "f8" => Some(66),
        "f9" => Some(67),
        "f10" => Some(68),
        "f11" => Some(87),
        "f12" => Some(88),
        "home" => Some(102),
        "up" => Some(103),
        "pageup" => Some(104),
        "left" => Some(105),
        "right" => Some(106),
        "end" => Some(107),
        "down" => Some(108),
        "pagedown" => Some(109),
        "delete" | "del" => Some(111),
        _ => None,
    }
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
            out.insert(key.clone(), combo.format());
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
        assert_eq!(combo.format(), "Super+Shift+Space");
        assert_eq!(KeyCombo::parse("plain_a"), None);
        assert_eq!(KeyCombo::parse("F11").unwrap().format(), "F11");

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
    fn hot_corner_roundtrip() {
        for action in HOT_CORNER_ACTIONS {
            assert_eq!(HotCornerAction::parse(action.as_str()), Some(action));
            assert_eq!(HotCornerAction::parse(action.label()), Some(action));
        }
    }
}
