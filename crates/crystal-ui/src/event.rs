//! Pointer, keyboard, focus, long-press, double-click, and responsive
//! breakpoint handling.

use crate::geom::{Point, Radii, Rect, Scale};
use crate::tree::{Tree, WidgetId};
use crystal_renderer::{Canvas, Tokens};
use std::time::{Duration, Instant};

/// Logical widths strictly below this threshold select [`Breakpoint::Compact`]
/// (phone layout in `plan/ui_design_spec.md`).
pub const COMPACT_MAX_WIDTH: f32 = 640.0;

/// Hold duration before a primary press triggers a long-press action.
pub const LONG_PRESS_DURATION: Duration = Duration::from_millis(480);

/// Maximum pointer travel in logical pixels before a pending long-press cancels.
pub const LONG_PRESS_SLOP_PX: f32 = 8.0;

/// Primary-press travel in logical pixels past which a node with a swipe
/// handler reports a swipe instead of a click.
pub const SWIPE_SLOP_PX: f32 = 4.0;

/// Maximum interval between two primary clicks to increment click count.
pub const DOUBLE_CLICK_DURATION: Duration = Duration::from_millis(400);

/// Maximum pointer movement in logical pixels between double-click taps.
pub const DOUBLE_CLICK_SLOP_PX: f32 = 6.0;

/// Width of the keyboard focus ring in logical pixels.
pub const FOCUS_RING_WIDTH: f32 = 2.0;

/// Gap between the focused widget edge and the focus ring in logical pixels.
pub const FOCUS_RING_OFFSET: f32 = 2.0;

/// Responsive layout mode derived from surface width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Breakpoint {
    Compact,
    #[default]
    Desktop,
}

impl Breakpoint {
    pub fn from_logical_width(width: f32) -> Self {
        if width < COMPACT_MAX_WIDTH {
            Self::Compact
        } else {
            Self::Desktop
        }
    }

    pub const fn is_compact(self) -> bool {
        matches!(self, Self::Compact)
    }
}

/// Wayland `wl_keyboard.modifiers` state decoded per Crystal's XKB masks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub super_key: bool,
    pub caps_lock: bool,
    /// Num Lock (XKB `Mod2`): keypad keys type digits instead of moving.
    pub num_lock: bool,
}

impl Modifiers {
    pub const fn from_wayland(depressed: u32, locked: u32) -> Self {
        Self {
            shift: (depressed & (1 << 0)) != 0,
            ctrl: (depressed & (1 << 2)) != 0,
            alt: (depressed & (1 << 3)) != 0,
            super_key: (depressed & (1 << 6)) != 0,
            caps_lock: (locked & (1 << 1)) != 0,
            num_lock: (locked & (1 << 4)) != 0,
        }
    }
}

/// Mouse / touch pointer button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PointerButton {
    Left,
    Right,
    Middle,
    Other(u32),
}

impl PointerButton {
    pub const fn from_raw(code: u32) -> Self {
        match code {
            0x110 => Self::Left,
            0x111 => Self::Right,
            0x112 => Self::Middle,
            other => Self::Other(other),
        }
    }
}

/// Normalized Linux evdev keyboard key codes relevant to UI navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    Escape,
    Backspace,
    Tab,
    Enter,
    Space,
    Home,
    Up,
    PageUp,
    Left,
    Right,
    End,
    Down,
    PageDown,
    Delete,
    Raw(u32),
}

impl Key {
    pub const fn from_evdev(code: u32) -> Self {
        match code {
            1 => Self::Escape,
            14 => Self::Backspace,
            15 => Self::Tab,
            28 => Self::Enter,
            57 => Self::Space,
            102 => Self::Home,
            103 => Self::Up,
            104 => Self::PageUp,
            105 => Self::Left,
            106 => Self::Right,
            107 => Self::End,
            108 => Self::Down,
            109 => Self::PageDown,
            111 => Self::Delete,
            other => Self::Raw(other),
        }
    }
}

/// One key press or release as offered to [`crate::App::on_key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyEvent {
    pub key: Key,
    /// Raw evdev code.
    pub code: u32,
    pub pressed: bool,
    pub modifiers: Modifiers,
    /// The character the key types under the active keymap when no Ctrl/Alt/Super
    /// modifier is held, or `None`.
    pub text: Option<char>,
    /// The character mapped by the active keymap for `(code, shift, caps_lock)`,
    /// even when Ctrl or Alt is held (used by terminals for `Ctrl+\`, `Alt+key`, etc.).
    pub mapped: Option<char>,
}

impl KeyEvent {
    pub fn new(code: u32, pressed: bool, modifiers: Modifiers) -> Self {
        Self::with_keymap(code, pressed, modifiers, None)
    }

    pub fn with_keymap(
        code: u32,
        pressed: bool,
        modifiers: Modifiers,
        keymap: Option<&Keymap>,
    ) -> Self {
        let digits = modifiers.num_lock && !modifiers.shift;
        let mapped = match keymap {
            Some(km) if !km.is_empty() => {
                km.lookup_with(code, modifiers.shift, modifiers.caps_lock, digits)
            }
            _ => key_text_with_caps(code, modifiers.shift, modifiers.caps_lock)
                .or_else(|| keypad_text(code, digits)),
        };
        let text = if modifiers.ctrl || modifiers.alt || modifiers.super_key {
            None
        } else {
            mapped
        };
        Self {
            key: keypad_key(code, digits).unwrap_or(Key::from_evdev(code)),
            code,
            pressed,
            modifiers,
            text,
            mapped,
        }
    }
}

/// The navigation key a keypad key acts as when it does not type a digit
/// (Num Lock off, or Shift held), and Enter for keypad Enter.
const fn keypad_key(code: u32, digits: bool) -> Option<Key> {
    if code == 96 {
        return Some(Key::Enter);
    }
    if digits {
        return None;
    }
    Some(match code {
        71 => Key::Home,
        72 => Key::Up,
        73 => Key::PageUp,
        75 => Key::Left,
        77 => Key::Right,
        79 => Key::End,
        80 => Key::Down,
        81 => Key::PageDown,
        83 => Key::Delete,
        _ => return None,
    })
}

/// What a keypad key types without a keymap: operators always, digits and
/// the decimal point only with `digits` (Num Lock on, Shift up).
const fn keypad_text(code: u32, digits: bool) -> Option<char> {
    match code {
        55 => Some('*'),
        74 => Some('-'),
        78 => Some('+'),
        98 => Some('/'),
        _ if !digits => None,
        71 => Some('7'),
        72 => Some('8'),
        73 => Some('9'),
        75 => Some('4'),
        76 => Some('5'),
        77 => Some('6'),
        79 => Some('1'),
        80 => Some('2'),
        81 => Some('3'),
        82 => Some('0'),
        83 => Some('.'),
        _ => None,
    }
}

/// Compact keyboard layout parsed from the compositor's `wl_keyboard.keymap`
/// XKB text (evdev keycode -> plain and shifted characters, and whether the
/// key is a two-level keypad key whose second level Num Lock selects).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Keymap {
    entries: std::collections::HashMap<u32, (Option<char>, Option<char>, bool)>,
}

impl Keymap {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Parses the `xkb_keycodes` and `xkb_symbols` blocks of a Wayland XKB
    /// keymap. Works with both Crystal's built-in keymaps (`<Inn>`) and host
    /// `libxkbcommon` keymaps (`<AE02>`, `<AC11>`, aliases, etc.).
    pub fn parse_xkb(text: &str) -> Self {
        use std::collections::HashMap;

        let mut name_to_evdev: HashMap<&str, u32> = HashMap::new();
        let mut aliases: Vec<(&str, &str)> = Vec::new();
        if let Some(block) = xkb_section(text, "xkb_keycodes") {
            for stmt in block.split(';') {
                let stmt = stmt.trim();
                if let Some(rest) = stmt.strip_prefix("alias") {
                    let rest = rest.trim();
                    if let Some((lhs, rhs)) = rest.split_once('=')
                        && let (Some(a), Some(b)) = (angle_name(lhs), angle_name(rhs))
                    {
                        aliases.push((a, b));
                    }
                } else if let Some((lhs, rhs)) = stmt.split_once('=')
                    && let Some(name) = angle_name(lhs)
                    && let Ok(code) = rhs.trim().parse::<u32>()
                    && code >= 8
                {
                    name_to_evdev.insert(name, code - 8);
                }
            }
        }
        // Resolve aliases (up to 4 hops to avoid cycles).
        for _ in 0..4 {
            let mut progress = false;
            for &(a, b) in &aliases {
                if !name_to_evdev.contains_key(a)
                    && let Some(&code) = name_to_evdev.get(b)
                {
                    name_to_evdev.insert(a, code);
                    progress = true;
                }
            }
            if !progress {
                break;
            }
        }

        let mut entries = HashMap::new();
        if let Some(block) = xkb_section(text, "xkb_symbols") {
            let mut rest = block;
            while let Some(pos) = rest.find("key") {
                let before_ok = pos == 0
                    || !rest.as_bytes()[pos - 1].is_ascii_alphanumeric()
                        && rest.as_bytes()[pos - 1] != b'_';
                rest = &rest[pos + 3..];
                if !before_ok {
                    continue;
                }
                let trimmed = rest.trim_start();
                if !trimmed.starts_with('<') {
                    continue;
                }
                let Some(end_name) = trimmed.find('>') else {
                    break;
                };
                let key_name = &trimmed[1..end_name];
                let after_name = &trimmed[end_name + 1..];
                let Some(open_brace) = after_name.find('{') else {
                    break;
                };
                let body_start = &after_name[open_brace + 1..];
                let Some(close_brace) = matching_brace(body_start) else {
                    break;
                };
                let body = &body_start[..close_brace];
                rest = &body_start[close_brace + 1..];

                let Some(&evdev) = name_to_evdev.get(key_name) else {
                    continue;
                };
                if let Some(levels) = group1_symbols(body) {
                    let mut iter = levels.split(',').map(str::trim);
                    let (first, second) = (iter.next(), iter.next());
                    let plain = first.and_then(xkb_keysym_to_char);
                    let shifted = second.and_then(xkb_keysym_to_char);
                    // `[ KP_Home, KP_7 ]`: the XKB KEYPAD type.
                    let keypad = first.is_some_and(|sym| sym.starts_with("KP_"))
                        && second.is_some_and(|sym| sym.starts_with("KP_"));
                    if plain.is_some() || shifted.is_some() {
                        entries.insert(evdev, (plain, shifted, keypad));
                    }
                }
            }
        }
        Self { entries }
    }

    pub fn lookup(&self, code: u32, shift: bool, caps_lock: bool) -> Option<char> {
        self.lookup_with(code, shift, caps_lock, false)
    }

    /// Like [`Self::lookup`]; a keypad key types its second level (the
    /// digit) only when `digits` (Num Lock on and Shift up), as XKB's
    /// KEYPAD type does.
    pub fn lookup_with(
        &self,
        code: u32,
        shift: bool,
        caps_lock: bool,
        digits: bool,
    ) -> Option<char> {
        let &(plain, shifted, keypad) = self.entries.get(&code)?;
        if keypad {
            return if digits { shifted } else { plain };
        }
        let alphabetic = plain.is_some_and(char::is_alphabetic);
        let level2 = if alphabetic { shift ^ caps_lock } else { shift };
        if level2 { shifted.or(plain) } else { plain }
    }
}

fn xkb_section<'a>(text: &'a str, header: &str) -> Option<&'a str> {
    let start = text.find(header)?;
    let after = &text[start + header.len()..];
    let open = after.find('{')?;
    let body = &after[open + 1..];
    let close = matching_brace(body)?;
    Some(&body[..close])
}

fn matching_brace(s: &str) -> Option<usize> {
    let mut depth = 1usize;
    for (idx, b) in s.bytes().enumerate() {
        match b {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

fn angle_name(s: &str) -> Option<&str> {
    let s = s.trim();
    let open = s.find('<')?;
    let rest = &s[open + 1..];
    let close = rest.find('>')?;
    Some(&rest[..close])
}

fn group1_symbols(body: &str) -> Option<&str> {
    // Prefer explicit `symbols[Group1]= [ ... ]` when present (host xkbcommon),
    // otherwise fall back to the first `[ ... ]` list that isn't an index like `[Group1]`.
    if let Some(pos) = body.find("symbols[Group1]") {
        let after = &body[pos + "symbols[Group1]".len()..];
        let open = after.find('[')?;
        let inner = &after[open + 1..];
        let close = inner.find(']')?;
        return Some(&inner[..close]);
    }
    let mut rest = body;
    while let Some(open) = rest.find('[') {
        let inner = &rest[open + 1..];
        let close = inner.find(']')?;
        let candidate = inner[..close].trim();
        let before = rest[..open].trim_end();
        let is_attr_index = before.ends_with("type")
            || before.ends_with("symbols")
            || before.ends_with("actions")
            || candidate.starts_with("Group");
        if !is_attr_index {
            return Some(candidate);
        }
        rest = &inner[close + 1..];
    }
    None
}

/// Names of the X11 keysyms 0xA0..=0xFF (`keysymdef.h`), in order. Host
/// keymaps name accented letters this way (`adiaeresis`, `eacute`).
const LATIN1_KEYSYMS: [&str; 96] = [
    "nobreakspace",
    "exclamdown",
    "cent",
    "sterling",
    "currency",
    "yen",
    "brokenbar",
    "section",
    "diaeresis",
    "copyright",
    "ordfeminine",
    "guillemotleft",
    "notsign",
    "hyphen",
    "registered",
    "macron",
    "degree",
    "plusminus",
    "twosuperior",
    "threesuperior",
    "acute",
    "mu",
    "paragraph",
    "periodcentered",
    "cedilla",
    "onesuperior",
    "masculine",
    "guillemotright",
    "onequarter",
    "onehalf",
    "threequarters",
    "questiondown",
    "Agrave",
    "Aacute",
    "Acircumflex",
    "Atilde",
    "Adiaeresis",
    "Aring",
    "AE",
    "Ccedilla",
    "Egrave",
    "Eacute",
    "Ecircumflex",
    "Ediaeresis",
    "Igrave",
    "Iacute",
    "Icircumflex",
    "Idiaeresis",
    "ETH",
    "Ntilde",
    "Ograve",
    "Oacute",
    "Ocircumflex",
    "Otilde",
    "Odiaeresis",
    "multiply",
    "Oslash",
    "Ugrave",
    "Uacute",
    "Ucircumflex",
    "Udiaeresis",
    "Yacute",
    "THORN",
    "ssharp",
    "agrave",
    "aacute",
    "acircumflex",
    "atilde",
    "adiaeresis",
    "aring",
    "ae",
    "ccedilla",
    "egrave",
    "eacute",
    "ecircumflex",
    "ediaeresis",
    "igrave",
    "iacute",
    "icircumflex",
    "idiaeresis",
    "eth",
    "ntilde",
    "ograve",
    "oacute",
    "ocircumflex",
    "otilde",
    "odiaeresis",
    "division",
    "oslash",
    "ugrave",
    "uacute",
    "ucircumflex",
    "udiaeresis",
    "yacute",
    "thorn",
    "ydiaeresis",
];

fn xkb_keysym_to_char(sym: &str) -> Option<char> {
    let sym = sym.trim();
    if sym.len() == 1 {
        let ch = sym.chars().next()?;
        return ch.is_ascii_alphanumeric().then_some(ch);
    }
    if let Some(hex) = sym.strip_prefix('U')
        && (4..=6).contains(&hex.len())
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return u32::from_str_radix(hex, 16)
            .ok()
            .and_then(char::from_u32)
            .filter(|c| !c.is_control());
    }
    if let Some(hex) = sym
        .strip_prefix("0x0100")
        .or_else(|| sym.strip_prefix("0x100"))
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return u32::from_str_radix(hex, 16)
            .ok()
            .and_then(char::from_u32)
            .filter(|c| !c.is_control());
    }
    // X11 Latin-1 keysyms 0xA0..=0xFF are their Unicode code points.
    if let Some(index) = LATIN1_KEYSYMS.iter().position(|&name| name == sym) {
        return char::from_u32(0xa0 + index as u32);
    }
    if let Some(alias) = match sym {
        "guillemetleft" => Some('«'),
        "guillemetright" => Some('»'),
        "ordmasculine" => Some('º'),
        "Ooblique" => Some('Ø'),
        "ooblique" => Some('ø'),
        "Eth" => Some('Ð'),
        "Thorn" => Some('Þ'),
        _ => None,
    } {
        return Some(alias);
    }
    if let Some(digit) = sym.strip_prefix("KP_")
        && let [byte @ b'0'..=b'9'] = digit.as_bytes()
    {
        return Some(char::from(*byte));
    }
    Some(match sym {
        "space" | "KP_Space" => ' ',
        "KP_Decimal" => '.',
        "KP_Separator" => ',',
        "KP_Equal" => '=',
        "exclam" => '!',
        "quotedbl" => '"',
        "numbersign" => '#',
        "dollar" => '$',
        "percent" => '%',
        "ampersand" => '&',
        "apostrophe" | "quoteright" => '\'',
        "parenleft" => '(',
        "parenright" => ')',
        "asterisk" | "KP_Multiply" => '*',
        "plus" | "KP_Add" => '+',
        "comma" => ',',
        "minus" | "KP_Subtract" => '-',
        "period" => '.',
        "slash" | "KP_Divide" => '/',
        "colon" => ':',
        "semicolon" => ';',
        "less" => '<',
        "equal" => '=',
        "greater" => '>',
        "question" => '?',
        "at" => '@',
        "bracketleft" => '[',
        "backslash" => '\\',
        "bracketright" => ']',
        "asciicircum" => '^',
        "underscore" => '_',
        "grave" | "quoteleft" => '`',
        "braceleft" => '{',
        "bar" => '|',
        "braceright" => '}',
        "asciitilde" => '~',
        "sterling" => '£',
        "notsign" => '¬',
        "brokenbar" => '¦',
        "EuroSign" => '€',
        "section" => '§',
        "degree" => '°',
        "plusminus" => '±',
        "mu" => 'µ',
        "currency" => '¤',
        "cent" => '¢',
        "yen" => '¥',
        "cedilla" => '¸',
        "diaeresis" => '¨',
        "acute" => '´',
        "masculine" => 'º',
        "ordfeminine" => 'ª',
        "guillemotleft" => '«',
        "guillemotright" => '»',
        "questiondown" => '¿',
        "exclamdown" => '¡',
        "nobreakspace" => '\u{00A0}',
        _ => return None,
    })
}

fn key_text_with_caps(code: u32, shift: bool, caps_lock: bool) -> Option<char> {
    let plain = key_text(code, false)?;
    let level2 = if plain.is_ascii_alphabetic() {
        shift ^ caps_lock
    } else {
        shift
    };
    key_text(code, level2)
}

/// The character evdev key `code` types on the fallback US layout, or `None`
/// for keys that type nothing.
pub fn key_text(code: u32, shift: bool) -> Option<char> {
    const ROWS: [(u32, &str, &str); 4] = [
        (2, "1234567890-=", "!@#$%^&*()_+"),
        (16, "qwertyuiop[]", "QWERTYUIOP{}"),
        (30, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
        (44, "zxcvbnm,./", "ZXCVBNM<>?"),
    ];
    if code == 57 {
        return Some(' ');
    }
    if code == 43 {
        return Some(if shift { '|' } else { '\\' });
    }
    if code == 86 {
        return Some(if shift { '>' } else { '<' });
    }
    ROWS.iter().find_map(|&(start, plain, shifted)| {
        let index = code.checked_sub(start)? as usize;
        let row = if shift { shifted } else { plain };
        row.chars().nth(index)
    })
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct LongPress {
    pub origin: Point,
    pub deadline: Instant,
}

impl LongPress {
    pub fn new(origin: Point, now: Instant) -> Self {
        Self {
            origin,
            deadline: now + LONG_PRESS_DURATION,
        }
    }

    pub fn moved(self, point: Point) -> bool {
        self.origin.distance_to(point) > LONG_PRESS_SLOP_PX
    }
}

#[derive(Clone, Copy, Debug)]
struct PendingLongPress {
    target: WidgetId,
    press: LongPress,
    fired: bool,
}

#[derive(Clone, Copy, Debug)]
struct ClickRecord {
    target: WidgetId,
    at: Point,
    time: Instant,
    count: u32,
}

/// Per-surface pointer, focus, long-press, and double-click recognizer state.
#[derive(Debug, Default)]
pub struct InputState {
    pointer: Option<Point>,
    hovered: Option<WidgetId>,
    pressed: Option<(WidgetId, PointerButton, Point)>,
    focused: Option<WidgetId>,
    focus_visible: bool,
    long_press: Option<PendingLongPress>,
    swallow_next_click: bool,
    last_click: Option<ClickRecord>,
    modifiers: Modifiers,
    dragging: Option<WidgetId>,
    /// The innermost node with a hover handler under the pointer.
    hover_region: Option<WidgetId>,
    /// The scroll container whose scrollbar strip is under the pointer.
    scrollbar_hover: Option<WidgetId>,
    /// The scroll container whose thumb is held, and where it was grabbed.
    scrollbar_drag: Option<(WidgetId, f32)>,
}

impl InputState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pointer(&self) -> Option<Point> {
        self.pointer
    }

    pub fn hovered(&self) -> Option<WidgetId> {
        self.hovered
    }

    pub fn pressed(&self) -> Option<WidgetId> {
        self.pressed.map(|(id, _, _)| id)
    }

    pub fn focused(&self) -> Option<WidgetId> {
        self.focused
    }

    pub fn focus_visible(&self) -> bool {
        self.focus_visible
    }

    pub fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    pub fn set_modifiers(&mut self, modifiers: Modifiers) {
        self.modifiers = modifiers;
    }

    /// Programs keyboard focus explicitly (useful for tests or initial modal focus).
    pub fn set_focused<Msg>(
        &mut self,
        tree: &mut Tree<Msg>,
        target: Option<WidgetId>,
        visible: bool,
    ) {
        if self.focused == target && self.focus_visible == visible {
            return;
        }
        let prev = self.focused;
        self.focused = target;
        self.focus_visible = visible && target.is_some();
        if let Some(prev_id) = prev {
            tree.set_focus_state(prev_id, false, false);
        }
        if let Some(next_id) = target {
            tree.set_focus_state(next_id, true, self.focus_visible);
        }
    }

    /// Next input-driven deadline (`Some(deadline)` only while a primary press is
    /// held awaiting long-press; `None` whenever idle).
    pub fn next_deadline(&self) -> Option<Instant> {
        self.long_press
            .filter(|lp| !lp.fired)
            .map(|lp| lp.press.deadline)
    }

    /// Re-syncs hover/focus state after a tree reconcile (e.g. if a focused or
    /// hovered widget was removed).
    pub fn sync_after_reconcile<Msg>(&mut self, tree: &mut Tree<Msg>) {
        if let Some(hovered) = self.hovered
            && !tree.contains(hovered)
        {
            self.hovered = None;
        }
        if let Some((pressed, _, _)) = self.pressed
            && !tree.contains(pressed)
        {
            self.pressed = None;
            self.long_press = None;
        }
        if self.dragging.is_some_and(|id| !tree.contains(id)) {
            self.dragging = None;
        }
        if self
            .scrollbar_drag
            .is_some_and(|(id, _)| !tree.contains(id))
        {
            self.scrollbar_drag = None;
        }
        if self.scrollbar_hover.is_some_and(|id| !tree.contains(id)) {
            self.scrollbar_hover = None;
        }
        if let Some(focused) = self.focused
            && !tree.contains(focused)
        {
            self.focused = None;
            self.focus_visible = false;
        }
        if let Some(p) = self.pointer {
            let hit = tree.hit_test(p);
            if hit != self.hovered {
                if let Some(old) = self.hovered {
                    tree.set_hovered(old, false);
                }
                self.hovered = hit;
                if let Some(new) = hit {
                    tree.set_hovered(new, true);
                }
            }
            // A rebuilt view keeps keyed regions; one that vanished left
            // with its node, so nothing is sent for it.
            self.hover_region = tree.hover_region(hit);
        } else {
            self.hover_region = None;
        }
        if let Some(focused) = self.focused {
            tree.set_focus_state(focused, true, self.focus_visible);
        }
        if let Some((pressed, _, _)) = self.pressed {
            tree.set_pressed(pressed, true);
        }
    }

    pub fn pointer_enter<Msg: Clone>(&mut self, tree: &mut Tree<Msg>, pos: Point) -> Vec<Msg> {
        self.pointer_motion(tree, pos)
    }

    /// The pointer left the surface; returns the hover region's leave
    /// message, if any.
    pub fn pointer_leave<Msg: Clone>(&mut self, tree: &mut Tree<Msg>) -> Vec<Msg> {
        self.pointer = None;
        if self.long_press.is_some_and(|press| !press.fired) {
            self.long_press = None;
        }
        if let Some(old) = self.hovered.take() {
            tree.set_hovered(old, false);
        }
        if self.scrollbar_drag.is_none() {
            self.set_scrollbar_hover(tree, None);
        }
        self.set_hover_region(tree, None)
    }

    fn set_scrollbar_hover<Msg>(&mut self, tree: &mut Tree<Msg>, bar: Option<WidgetId>) {
        if bar == self.scrollbar_hover {
            return;
        }
        if let Some(old) = self.scrollbar_hover.take() {
            tree.set_scrollbar_pointer(old, false, false);
        }
        if let Some(new) = bar {
            tree.set_scrollbar_pointer(new, true, false);
        }
        self.scrollbar_hover = bar;
    }

    /// Moves the hover region, returning the old region's leave and the new
    /// one's enter messages.
    fn set_hover_region<Msg: Clone>(
        &mut self,
        tree: &Tree<Msg>,
        region: Option<WidgetId>,
    ) -> Vec<Msg> {
        if region == self.hover_region {
            return Vec::new();
        }
        let mut messages = Vec::new();
        if let Some(old) = self.hover_region.take() {
            messages.extend(tree.hover_msg(old, false));
        }
        if let Some(new) = region {
            messages.extend(tree.hover_msg(new, true));
        }
        self.hover_region = region;
        messages
    }

    /// Tracks hover; while a drag is held, returns its messages.
    pub fn pointer_motion<Msg: Clone>(&mut self, tree: &mut Tree<Msg>, pos: Point) -> Vec<Msg> {
        self.pointer = Some(pos);
        if let Some(lp) = self.long_press.as_mut()
            && !lp.fired
            && lp.press.moved(pos)
        {
            self.long_press = None;
        }
        if let Some((target, grab)) = self.scrollbar_drag {
            return if tree.scrollbar_drag_to(target, pos, grab) {
                tree.scroll_position_msg(target).into_iter().collect()
            } else {
                Vec::new()
            };
        }
        if let Some(target) = self.dragging {
            let mut messages = Vec::new();
            messages.extend(tree.drag_msg(target, pos));
            messages.extend(tree.pointer_drag_msg(target, pos));
            return messages;
        }
        let bar = tree.scrollbar_at(pos);
        self.set_scrollbar_hover(tree, bar);
        let hit = tree.hit_test(pos);
        // The scrollbar strip sits over the content: nothing under it hovers.
        let hovered = if bar.is_some() { None } else { hit };
        if hovered != self.hovered {
            if let Some(old) = self.hovered {
                tree.set_hovered(old, false);
            }
            self.hovered = hovered;
            if let Some(new) = hovered {
                tree.set_hovered(new, true);
            }
        }
        let region = tree.hover_region(hit);
        self.set_hover_region(tree, region)
    }

    pub fn pointer_button<Msg: Clone>(
        &mut self,
        tree: &mut Tree<Msg>,
        button: PointerButton,
        pressed: bool,
        now: Instant,
    ) -> Vec<Msg> {
        let mut messages = Vec::new();
        let pos = self.pointer.unwrap_or(Point::ZERO);
        if button == PointerButton::Left
            && pressed
            && let Some(bar) = tree.scrollbar_at(pos)
            && let Some(grab) = tree.scrollbar_grab(bar, pos)
        {
            self.long_press = None;
            self.scrollbar_drag = Some((bar, grab));
            tree.set_scrollbar_pointer(bar, true, true);
            if tree.scrollbar_drag_to(bar, pos, grab) {
                messages.extend(tree.scroll_position_msg(bar));
            }
            return messages;
        }
        if button == PointerButton::Left
            && !pressed
            && let Some((bar, _)) = self.scrollbar_drag.take()
        {
            let still_over = tree.scrollbar_at(pos) == Some(bar);
            tree.set_scrollbar_pointer(bar, still_over, false);
            self.scrollbar_hover = still_over.then_some(bar);
            return messages;
        }
        if pressed {
            self.focus_visible = false;
            if let Some(prev_focus) = self.focused {
                tree.set_focus_state(prev_focus, true, false);
            }
            let hit = tree.hit_test(pos);
            if let Some(target) = hit {
                self.pressed = Some((target, button, pos));
                tree.set_pressed(target, true);
                if tree.is_focusable(target) {
                    self.set_focused(tree, Some(target), false);
                }
                if button == PointerButton::Left {
                    messages.extend(tree.pointer_down_msg(target, pos));
                }
                if button == PointerButton::Left && tree.is_draggable(target) {
                    self.dragging = Some(target);
                    messages.extend(tree.drag_msg(target, pos));
                }
                if button == PointerButton::Left {
                    self.swallow_next_click = false;
                    if tree.has_long_press(target) {
                        self.long_press = Some(PendingLongPress {
                            target,
                            press: LongPress::new(pos, now),
                            fired: false,
                        });
                    } else {
                        self.long_press = None;
                    }
                }
            } else {
                self.set_focused(tree, None, false);
            }
            return messages;
        }

        // Release
        let mut dragged_target = None;
        if button == PointerButton::Left
            && let Some(target) = self.dragging.take()
        {
            dragged_target = Some(target);
            messages.extend(tree.drag_end_msg(target));
            messages.extend(tree.pointer_up_msg(target, pos));
        }
        let pending_lp = self.long_press.take();
        let was_long_pressed = pending_lp.is_some_and(|lp| lp.fired) || self.swallow_next_click;
        self.swallow_next_click = false;

        if let Some((target, press_btn, origin)) = self.pressed.take() {
            tree.set_pressed(target, false);
            if press_btn == button
                && button == PointerButton::Left
                && dragged_target != Some(target)
            {
                messages.extend(tree.pointer_up_msg(target, pos));
            }
            if press_btn == button
                && button == PointerButton::Left
                && pos.distance_to(origin) > SWIPE_SLOP_PX
                && let Some(swipe) = tree.swipe_handler(target)
            {
                messages.push(swipe(pos.x - origin.x, pos.y - origin.y));
                return messages;
            }
            if press_btn == button
                && matches!(button, PointerButton::Right | PointerButton::Middle)
                && tree.hit_test(pos) == Some(target)
            {
                if button == PointerButton::Right {
                    messages.extend(tree.secondary_msg(target));
                    messages.extend(tree.secondary_at_msg(target, pos));
                } else {
                    messages.extend(tree.middle_msg(target));
                }
            }
            if press_btn == button && button == PointerButton::Left && !was_long_pressed {
                let hit = tree.hit_test(pos);
                if hit == Some(target) {
                    let count = match self.last_click {
                        Some(prev)
                            if prev.target == target
                                && now.saturating_duration_since(prev.time)
                                    <= DOUBLE_CLICK_DURATION
                                && pos.distance_to(prev.at) <= DOUBLE_CLICK_SLOP_PX =>
                        {
                            prev.count.saturating_add(1)
                        }
                        _ => 1,
                    };
                    self.last_click = Some(ClickRecord {
                        target,
                        at: pos,
                        time: now,
                        count,
                    });
                    if count >= 2
                        && let Some(msg) = tree.double_click_msg(target)
                    {
                        messages.push(msg);
                    }
                    if let Some(msg) = tree.click_msg(target) {
                        messages.push(msg);
                    }
                }
            }
        }
        messages
    }

    /// The wheel message for one axis event over the pointer, if a node there
    /// handles the wheel (see [`crate::tree::Node::on_scroll`]).
    pub fn axis_msg<Msg: Clone>(&self, tree: &Tree<Msg>, delta: f32) -> Option<Msg> {
        if delta == 0.0 {
            return None;
        }
        tree.scroll_msg_at(self.pointer?, delta < 0.0)
    }

    pub fn pointer_axis<Msg>(
        &mut self,
        tree: &mut Tree<Msg>,
        axis: crate::layout::Axis,
        delta: f32,
        now: Instant,
        policy: crate::anim::MotionPolicy,
    ) -> bool {
        let Some(pos) = self.pointer else {
            return false;
        };
        let Some(scroll_id) = tree.scroll_target_at(pos, axis) else {
            return false;
        };
        // Wayland axis values are roughly 10px per discrete wheel notch; scale
        // smoothly in logical pixels.
        let step = delta * 3.0;
        tree.scroll_by(scroll_id, step, now, policy)
    }

    /// Checks and fires an expired long-press deadline. Returns emitted messages
    /// if the 480ms threshold elapsed without leaving the 8px slop radius.
    pub fn check_deadlines<Msg: Clone>(&mut self, tree: &mut Tree<Msg>, now: Instant) -> Vec<Msg> {
        let mut messages = Vec::new();
        if let Some(lp) = self.long_press.as_mut()
            && !lp.fired
            && now >= lp.press.deadline
        {
            lp.fired = true;
            self.swallow_next_click = true;
            messages.extend(tree.long_press_msg(lp.target));
            messages.extend(tree.long_press_at_msg(lp.target, lp.press.origin));
        }
        messages
    }

    pub fn key<Msg: Clone>(&mut self, tree: &mut Tree<Msg>, key: Key, pressed: bool) -> Vec<Msg> {
        let mut messages = Vec::new();
        if !pressed {
            return messages;
        }
        match key {
            Key::Tab => {
                let focusables = tree.focusable_ids();
                if focusables.is_empty() {
                    self.set_focused(tree, None, false);
                    return messages;
                }
                let next = match self
                    .focused
                    .and_then(|id| focusables.iter().position(|&f| f == id))
                {
                    Some(idx) => {
                        if self.modifiers.shift {
                            if idx == 0 {
                                focusables[focusables.len() - 1]
                            } else {
                                focusables[idx - 1]
                            }
                        } else {
                            focusables[(idx + 1) % focusables.len()]
                        }
                    }
                    None => {
                        if self.modifiers.shift {
                            focusables[focusables.len() - 1]
                        } else {
                            focusables[0]
                        }
                    }
                };
                self.set_focused(tree, Some(next), true);
            }
            Key::Enter | Key::Space => {
                if let Some(target) = self.focused
                    && tree.is_focusable(target)
                    && let Some(msg) = tree.click_msg(target)
                {
                    self.focus_visible = true;
                    tree.set_focus_state(target, true, true);
                    messages.push(msg);
                }
            }
            _ => {}
        }
        messages
    }
}

/// Draws the 2px accent focus ring (`FOCUS_RING_WIDTH` at `FOCUS_RING_OFFSET`
/// outside `rect_logical`) onto `canvas`.
pub fn draw_focus_ring(
    canvas: &mut Canvas<'_>,
    rect_logical: Rect,
    radii_logical: Radii,
    scale: Scale,
    tokens: &Tokens,
) {
    if rect_logical.is_empty() {
        return;
    }
    let outset = FOCUS_RING_OFFSET + FOCUS_RING_WIDTH;
    let ring_logical = rect_logical.outset(outset);
    let ring_radii = Radii::new(
        radii_logical.top_left + outset,
        radii_logical.top_right + outset,
        radii_logical.bottom_right + outset,
        radii_logical.bottom_left + outset,
    );
    let ring_px = scale.to_physical_rect(ring_logical);
    let thickness_px = scale.to_physical_f32(FOCUS_RING_WIDTH).max(2.0);
    canvas.rounded_border_corners(
        ring_px,
        ring_radii.to_physical(scale),
        thickness_px,
        tokens.accent,
    );
}

/// Client-side key repeat, paced by `wl_keyboard.repeat_info`. The deadline
/// exists only while a repeating key is held, so an idle app never wakes.
#[derive(Clone, Debug)]
pub(crate) struct KeyRepeat<S> {
    /// Repeats per second; zero disables repeat.
    rate: u32,
    delay: Duration,
    held: Option<HeldKey<S>>,
}

#[derive(Clone, Copy, Debug)]
struct HeldKey<S> {
    surface: S,
    code: u32,
    next: Instant,
}

impl<S: Copy + PartialEq> KeyRepeat<S> {
    /// The compositor's default (25 Hz after 600 ms) until it says otherwise.
    pub(crate) const fn new() -> Self {
        Self {
            rate: 25,
            delay: Duration::from_millis(600),
            held: None,
        }
    }

    /// Applies `wl_keyboard.repeat_info`: a rate of zero turns repeat off.
    pub(crate) fn set_info(&mut self, rate: i32, delay: i32) {
        self.rate = u32::try_from(rate).unwrap_or(0).min(1000);
        self.delay = Duration::from_millis(u64::try_from(delay).unwrap_or(0));
        if self.rate == 0 {
            self.held = None;
        }
    }

    /// Tracks one key event. Modifiers never repeat and pressing one keeps
    /// the held key repeating (so Shift can join a held letter).
    pub(crate) fn key(&mut self, surface: S, code: u32, pressed: bool, now: Instant) {
        if is_modifier_code(code) {
            return;
        }
        if pressed {
            self.held = (self.rate > 0).then_some(HeldKey {
                surface,
                code,
                next: now + self.delay,
            });
        } else if self.held.is_some_and(|held| held.code == code) {
            self.held = None;
        }
    }

    /// Stops repeating (focus left, or the surface went away).
    pub(crate) fn cancel(&mut self) {
        self.held = None;
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.held.map(|held| held.next)
    }

    /// The key to press again if its repeat is due. A late wakeup yields one
    /// repeat and re-paces from `now` rather than replaying a burst.
    pub(crate) fn due(&mut self, now: Instant) -> Option<(S, u32)> {
        let held = self.held.as_mut()?;
        if now < held.next {
            return None;
        }
        let interval = Duration::from_secs(1) / self.rate.max(1);
        held.next = (held.next + interval).max(now + interval / 2);
        Some((held.surface, held.code))
    }
}

/// Evdev codes of keys that modify others and so never repeat: Ctrl, Shift,
/// Alt, Super, and the lock keys.
const fn is_modifier_code(code: u32) -> bool {
    matches!(
        code,
        29 | 97 | 42 | 54 | 56 | 100 | 125 | 126 | 58 | 69 | 70
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_keys_repeat_at_the_compositor_rate_until_released() {
        let t0 = Instant::now();
        let mut repeat = KeyRepeat::<u8>::new();
        repeat.set_info(10, 300);
        assert_eq!(repeat.deadline(), None);
        // Backspace held on surface 1.
        repeat.key(1, 14, true, t0);
        assert_eq!(repeat.deadline(), Some(t0 + Duration::from_millis(300)));
        assert_eq!(repeat.due(t0 + Duration::from_millis(299)), None);
        assert_eq!(repeat.due(t0 + Duration::from_millis(300)), Some((1, 14)));
        assert_eq!(repeat.deadline(), Some(t0 + Duration::from_millis(400)));
        // Shift joins without stopping it; releasing another key does not stop it.
        repeat.key(1, 42, true, t0 + Duration::from_millis(350));
        repeat.key(1, 30, false, t0 + Duration::from_millis(360));
        assert_eq!(repeat.due(t0 + Duration::from_millis(400)), Some((1, 14)));
        // A long stall yields one repeat, then re-paces from now.
        let late = t0 + Duration::from_secs(5);
        assert_eq!(repeat.due(late), Some((1, 14)));
        assert_eq!(repeat.due(late), None);
        assert!(repeat.deadline().unwrap() > late);
        repeat.key(1, 14, false, late);
        assert_eq!(repeat.deadline(), None);

        // Modifiers alone never repeat, a new key replaces the held one,
        // and a zero rate turns repeat off.
        repeat.key(2, 29, true, t0);
        assert_eq!(repeat.deadline(), None);
        repeat.key(2, 30, true, t0);
        repeat.key(2, 31, true, t0);
        assert_eq!(repeat.due(t0 + Duration::from_secs(1)), Some((2, 31)));
        repeat.set_info(0, 300);
        assert_eq!(repeat.deadline(), None);
        repeat.key(2, 30, true, t0);
        assert_eq!(repeat.deadline(), None);
    }
    use crate::geom::Size;
    use crate::layout::Column;
    use crate::text::TextEngine;
    use crate::theme::Theme;
    use crate::tree::Node;
    use crate::widgets::Button;

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Msg {
        ClickA,
        DoubleA,
        LongA,
        ClickB,
    }

    fn test_tree() -> Tree<Msg> {
        let mut tree = Tree::new();
        let root = Node::column(
            Column::new(vec![
                Node::button(
                    Button::new("First")
                        .on_click(Msg::ClickA)
                        .on_double_click(Msg::DoubleA)
                        .on_long_press(Msg::LongA),
                )
                .key("btn_a"),
                Node::button(Button::new("Second").on_click(Msg::ClickB)).key("btn_b"),
            ])
            .with_gap(12.0),
        );
        tree.reconcile(root);
        let font = crystal_renderer::SoftwareFont::from_bytes(minimal_ttf()).unwrap();
        let text = TextEngine::from_font(font);
        crate::layout::layout_tree(
            &mut tree,
            Size::new(300.0, 200.0),
            Scale::ONE,
            Breakpoint::Desktop,
            &text,
            &Theme::default(),
        );
        tree
    }

    #[derive(Clone, Debug, PartialEq)]
    enum CardMsg {
        Open,
        Close,
        Enter,
        Leave,
        Swipe(f32, f32),
    }

    /// A 200×80 card at (0, 0) with a 20×20 close button in its corner,
    /// inside a 300×200 surface.
    fn card_tree() -> Tree<CardMsg> {
        use crate::layout::{PanelBox, Stack};
        let mut tree = Tree::new();
        let close = Node::panel_box(PanelBox::new(Node::column(Column::new(Vec::new()))))
            .width_px(20.0)
            .height_px(20.0)
            .on_click(CardMsg::Close)
            .key("close");
        let card = Node::stack(Stack::new(vec![close]))
            .width_px(200.0)
            .height_px(80.0)
            .on_click(CardMsg::Open)
            .on_hover(CardMsg::Enter, CardMsg::Leave)
            .on_swipe(CardMsg::Swipe)
            .key("card");
        tree.reconcile(Node::column(Column::new(vec![card])));
        let font = crystal_renderer::SoftwareFont::from_bytes(minimal_ttf()).unwrap();
        crate::layout::layout_tree(
            &mut tree,
            Size::new(300.0, 200.0),
            Scale::ONE,
            Breakpoint::Desktop,
            &TextEngine::from_font(font),
            &Theme::default(),
        );
        tree
    }

    #[test]
    fn hover_regions_include_descendants_and_end_on_leave() {
        let mut tree = card_tree();
        let mut input = InputState::new();
        assert_eq!(
            input.pointer_motion(&mut tree, Point::new(100.0, 40.0)),
            vec![CardMsg::Enter]
        );
        // Onto the close button: still inside the card.
        assert!(
            input
                .pointer_motion(&mut tree, Point::new(10.0, 10.0))
                .is_empty()
        );
        assert_eq!(
            input.pointer_motion(&mut tree, Point::new(250.0, 150.0)),
            vec![CardMsg::Leave]
        );
        input.pointer_motion(&mut tree, Point::new(100.0, 40.0));
        assert_eq!(input.pointer_leave(&mut tree), vec![CardMsg::Leave]);
        assert!(input.pointer_leave(&mut tree).is_empty());
    }

    #[test]
    fn a_press_that_travels_swipes_instead_of_clicking() {
        let mut tree = card_tree();
        let mut input = InputState::new();
        let t0 = Instant::now();
        input.pointer_motion(&mut tree, Point::new(100.0, 60.0));
        input.pointer_button(&mut tree, PointerButton::Left, true, t0);
        input.pointer_motion(&mut tree, Point::new(102.0, 30.0));
        assert_eq!(
            input.pointer_button(&mut tree, PointerButton::Left, false, t0),
            vec![CardMsg::Swipe(2.0, -30.0)]
        );
        // Within the slop it is a click.
        input.pointer_button(&mut tree, PointerButton::Left, true, t0);
        input.pointer_motion(&mut tree, Point::new(103.0, 28.0));
        assert_eq!(
            input.pointer_button(&mut tree, PointerButton::Left, false, t0),
            vec![CardMsg::Open]
        );
        // The close button has no swipe handler of its own.
        input.pointer_motion(&mut tree, Point::new(10.0, 10.0));
        input.pointer_button(&mut tree, PointerButton::Left, true, t0);
        assert_eq!(
            input.pointer_button(&mut tree, PointerButton::Left, false, t0),
            vec![CardMsg::Close]
        );
    }

    #[test]
    fn compact_breakpoint_switches_below_640_logical_px() {
        assert_eq!(Breakpoint::from_logical_width(639.9), Breakpoint::Compact);
        assert_eq!(Breakpoint::from_logical_width(390.0), Breakpoint::Compact);
        assert_eq!(Breakpoint::from_logical_width(640.0), Breakpoint::Desktop);
        assert_eq!(Breakpoint::from_logical_width(1280.0), Breakpoint::Desktop);
    }

    #[test]
    fn long_press_fires_after_480ms_swallows_tap_and_cancels_past_8px_slop() {
        let mut tree = test_tree();
        let mut input = InputState::new();
        let t0 = Instant::now();

        // Press inside First button (approx (20, 16)).
        input.pointer_motion(&mut tree, Point::new(20.0, 16.0));
        assert!(
            input
                .pointer_button(&mut tree, PointerButton::Left, true, t0)
                .is_empty()
        );
        assert_eq!(input.next_deadline(), Some(t0 + LONG_PRESS_DURATION));

        // Move within 8px slop -> still armed.
        input.pointer_motion(&mut tree, Point::new(24.0, 18.0));
        assert!(input.next_deadline().is_some());

        // Not expired yet at 479 ms.
        assert!(
            input
                .check_deadlines(&mut tree, t0 + Duration::from_millis(479))
                .is_empty()
        );

        // Fires at 480 ms.
        let msgs = input.check_deadlines(&mut tree, t0 + LONG_PRESS_DURATION);
        assert_eq!(msgs, vec![Msg::LongA]);
        assert_eq!(input.next_deadline(), None);

        // Following release is swallowed (does NOT emit ClickA).
        let rel = input.pointer_button(
            &mut tree,
            PointerButton::Left,
            false,
            t0 + Duration::from_millis(520),
        );
        assert!(rel.is_empty());

        // Now press again and drag > 8px (while staying inside button) -> cancels long-press, does not fire.
        let t1 = t0 + Duration::from_secs(1);
        input.pointer_motion(&mut tree, Point::new(20.0, 16.0));
        input.pointer_button(&mut tree, PointerButton::Left, true, t1);
        input.pointer_motion(&mut tree, Point::new(10.0, 16.0));
        assert_eq!(input.next_deadline(), None);
        assert!(
            input
                .check_deadlines(&mut tree, t1 + Duration::from_secs(1))
                .is_empty()
        );
        // Releasing still on button emits normal click.
        let msgs = input.pointer_button(
            &mut tree,
            PointerButton::Left,
            false,
            t1 + Duration::from_secs(1),
        );
        assert_eq!(msgs, vec![Msg::ClickA]);
    }

    #[test]
    fn double_click_threshold_and_keyboard_tab_navigation_work() {
        let mut tree = test_tree();
        let mut input = InputState::new();
        let t0 = Instant::now();

        input.pointer_motion(&mut tree, Point::new(20.0, 16.0));
        input.pointer_button(&mut tree, PointerButton::Left, true, t0);
        let first = input.pointer_button(
            &mut tree,
            PointerButton::Left,
            false,
            t0 + Duration::from_millis(20),
        );
        assert_eq!(first, vec![Msg::ClickA]);

        // Second tap inside 400ms emits DoubleA + ClickA.
        let t1 = t0 + Duration::from_millis(150);
        input.pointer_button(&mut tree, PointerButton::Left, true, t1);
        let second = input.pointer_button(
            &mut tree,
            PointerButton::Left,
            false,
            t1 + Duration::from_millis(20),
        );
        assert_eq!(second, vec![Msg::DoubleA, Msg::ClickA]);

        // Third tap well past 400ms resets count to 1.
        let t2 = t1 + Duration::from_millis(700);
        input.pointer_button(&mut tree, PointerButton::Left, true, t2);
        let third = input.pointer_button(
            &mut tree,
            PointerButton::Left,
            false,
            t2 + Duration::from_millis(20),
        );
        assert_eq!(third, vec![Msg::ClickA]);

        // Tab focuses first, then second, Shift+Tab moves back, Enter activates.
        input.set_focused(&mut tree, None, false);
        assert!(input.key(&mut tree, Key::Tab, true).is_empty());
        assert_eq!(input.focused(), Some(WidgetId::from_str("btn_a")));
        assert!(input.focus_visible());
        assert!(input.key(&mut tree, Key::Tab, true).is_empty());
        assert_eq!(input.focused(), Some(WidgetId::from_str("btn_b")));
        assert_eq!(input.key(&mut tree, Key::Enter, true), vec![Msg::ClickB]);
        input.set_modifiers(Modifiers {
            shift: true,
            ..Modifiers::default()
        });
        assert!(input.key(&mut tree, Key::Tab, true).is_empty());
        assert_eq!(input.focused(), Some(WidgetId::from_str("btn_a")));
        assert_eq!(input.key(&mut tree, Key::Space, true), vec![Msg::ClickA]);
    }

    fn minimal_ttf() -> Vec<u8> {
        let mut cmap = vec![0, 0, 0, 1, 0, 3, 0, 1, 0, 0, 0, 12];
        let u16_be = |b: &mut Vec<u8>, v: u16| b.extend_from_slice(&v.to_be_bytes());
        let i16_be = |b: &mut Vec<u8>, v: i16| b.extend_from_slice(&v.to_be_bytes());
        let u32_be = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_be_bytes());
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 32);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 4);
        u16_be(&mut cmap, 1);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0x0020);
        u16_be(&mut cmap, 0xFFFF);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0x0020);
        u16_be(&mut cmap, 0xFFFF);
        i16_be(&mut cmap, -31);
        i16_be(&mut cmap, 1);
        u16_be(&mut cmap, 0);
        u16_be(&mut cmap, 0);

        let mut head = vec![
            0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0x5F, 0x0F, 0x3C, 0xF5, 0, 3,
        ];
        u16_be(&mut head, 1000);
        head.resize(54, 0);
        head[51] = 1;

        let mut hhea = vec![0, 1, 0, 0];
        i16_be(&mut hhea, 800);
        i16_be(&mut hhea, -200);
        hhea.resize(34, 0);
        u16_be(&mut hhea, 2);

        let mut hmtx = Vec::new();
        u16_be(&mut hmtx, 500);
        i16_be(&mut hmtx, 0);
        u16_be(&mut hmtx, 300);
        i16_be(&mut hmtx, 0);

        let mut maxp = Vec::new();
        u32_be(&mut maxp, 0x0001_0000);
        u16_be(&mut maxp, 2);
        maxp.resize(32, 0);

        let tables: [(&[u8; 4], Vec<u8>); 7] = [
            (b"cmap", cmap),
            (b"glyf", vec![0; 4]),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", hmtx),
            (b"loca", vec![0; 12]),
            (b"maxp", maxp),
        ];
        let mut out = Vec::new();
        u32_be(&mut out, 0x0001_0000);
        u16_be(&mut out, tables.len() as u16);
        u16_be(&mut out, 64);
        u16_be(&mut out, 2);
        u16_be(&mut out, 0);
        let mut offset = 12 + tables.len() * 16;
        for (tag, data) in &tables {
            out.extend_from_slice(*tag);
            u32_be(&mut out, 0);
            u32_be(&mut out, offset as u32);
            u32_be(&mut out, data.len() as u32);
            offset += (data.len() + 3) & !3;
        }
        for (_, data) in &tables {
            out.extend_from_slice(data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
        out
    }

    #[test]
    fn xkb_keymap_maps_uk_symbols_aliases_and_caps_lock_only_on_letters() {
        let uk_crystal = r#"xkb_keymap {
    xkb_keycodes "crystal" {
        minimum = 8;
        maximum = 255;
        <I11> = 11;
        <I12> = 12;
        <I38> = 38;
        <I48> = 48;
        <I49> = 49;
        <I51> = 51;
        <I94> = 94;
    };
    xkb_symbols "crystal" {
        key <I11> { type = "TWO_LEVEL", [ 2, quotedbl ] };
        key <I12> { type = "TWO_LEVEL", [ 3, sterling ] };
        key <I38> { type = "ALPHABETIC", [ a, A ] };
        key <I48> { type = "TWO_LEVEL", [ apostrophe, at ] };
        key <I49> { type = "TWO_LEVEL", [ grave, notsign ] };
        key <I51> { type = "TWO_LEVEL", [ numbersign, asciitilde ] };
        key <I94> { type = "TWO_LEVEL", [ backslash, bar ] };
    };
};"#;
        let km = Keymap::parse_xkb(uk_crystal);
        assert_eq!(km.lookup(3, false, false), Some('2'));
        assert_eq!(km.lookup(3, true, false), Some('"'));
        assert_eq!(km.lookup(3, false, true), Some('2')); // Caps Lock must not shift digits
        assert_eq!(km.lookup(4, true, false), Some('£'));
        assert_eq!(km.lookup(40, false, false), Some('\''));
        assert_eq!(km.lookup(40, true, false), Some('@'));
        assert_eq!(km.lookup(41, true, false), Some('¬'));
        assert_eq!(km.lookup(43, false, false), Some('#'));
        assert_eq!(km.lookup(43, true, false), Some('~'));
        assert_eq!(km.lookup(86, false, false), Some('\\'));
        assert_eq!(km.lookup(86, true, false), Some('|'));
        assert_eq!(km.lookup(30, false, true), Some('A')); // Caps Lock shifts letters
        assert_eq!(km.lookup(30, true, true), Some('a'));

        // Also test standard host xkbcommon format with named keys and aliases.
        let uk_host = r#"xkb_keymap {
    xkb_keycodes "evdev" {
        <AE02> = 11;
        <AE03> = 12;
        <BKSL> = 51;
        alias <AC12> = <BKSL>;
        <LSGT> = 94;
    };
    xkb_symbols "pc+gb" {
        key <AE02> { type= "TWO_LEVEL", symbols[Group1]= [ 2, quotedbl ] };
        key <AE03> { [ 3, sterling, sterling, sterling ] };
        key <AC12> { [ numbersign, asciitilde ] };
        key <LSGT> { [ backslash, bar ] };
    };
};"#;
        let host = Keymap::parse_xkb(uk_host);
        assert_eq!(host.lookup(3, true, false), Some('"'));
        assert_eq!(host.lookup(4, true, false), Some('£'));
        assert_eq!(host.lookup(43, false, false), Some('#'));
        assert_eq!(host.lookup(43, true, false), Some('~'));
        assert_eq!(host.lookup(86, false, false), Some('\\'));
        assert_eq!(host.lookup(86, true, false), Some('|'));
    }

    #[test]
    fn host_latin1_keysyms_type_accented_letters() {
        assert_eq!(LATIN1_KEYSYMS.len(), 96);
        assert_eq!(xkb_keysym_to_char("adiaeresis"), Some('ä'));
        assert_eq!(xkb_keysym_to_char("Odiaeresis"), Some('Ö'));
        assert_eq!(xkb_keysym_to_char("ssharp"), Some('ß'));
        assert_eq!(xkb_keysym_to_char("eacute"), Some('é'));
        assert_eq!(xkb_keysym_to_char("ntilde"), Some('ñ'));
        assert_eq!(xkb_keysym_to_char("ydiaeresis"), Some('ÿ'));
        assert_eq!(xkb_keysym_to_char("multiply"), Some('×'));
        assert_eq!(xkb_keysym_to_char("guillemetleft"), Some('«'));
        let de = r#"xkb_keymap {
    xkb_keycodes "evdev" { <AC10> = 47; <AE11> = 20; };
    xkb_symbols "pc+de" {
        key <AC10> { type= "ALPHABETIC", symbols[Group1]= [ odiaeresis, Odiaeresis ] };
        key <AE11> { [ ssharp, question, backslash, questiondown ] };
    };
};"#;
        let keymap = Keymap::parse_xkb(de);
        assert_eq!(keymap.lookup(39, false, false), Some('ö'));
        assert_eq!(keymap.lookup(39, false, true), Some('Ö'));
        assert_eq!(keymap.lookup(12, false, false), Some('ß'));
        assert_eq!(keymap.lookup(12, true, false), Some('?'));
    }

    #[test]
    fn keypad_types_digits_with_num_lock_and_moves_without() {
        let text = r#"xkb_keymap {
    xkb_keycodes "crystal" {
        <I79> = 79;
        <I82> = 82;
        <I91> = 91;
        <I104> = 104;
        <I86> = 86;
    };
    xkb_symbols "crystal" {
        key <I79> { type = "KEYPAD", [ KP_Home, KP_7 ] };
        key <I82> { type = "ONE_LEVEL", [ KP_Subtract ] };
        key <I91> { type = "KEYPAD", [ KP_Delete, KP_Decimal ] };
        key <I104> { type = "ONE_LEVEL", [ KP_Enter ] };
        key <I86> { type = "ONE_LEVEL", [ KP_Add ] };
    };
};"#;
        let keymap = Keymap::parse_xkb(text);
        let event = |code: u32, num_lock: bool, shift: bool| {
            let modifiers = Modifiers {
                num_lock,
                shift,
                ..Modifiers::default()
            };
            KeyEvent::with_keymap(code, true, modifiers, Some(&keymap))
        };
        // Num Lock on: digits and the decimal point; Shift selects movement.
        assert_eq!(event(71, true, false).text, Some('7'));
        assert_eq!(event(83, true, false).text, Some('.'));
        assert_eq!(event(71, true, true).text, None);
        assert_eq!(event(71, true, true).key, Key::Home);
        // Num Lock off: Home and Delete, no text.
        assert_eq!(event(71, false, false).text, None);
        assert_eq!(event(71, false, false).key, Key::Home);
        assert_eq!(event(83, false, false).key, Key::Delete);
        // Operators always type; keypad Enter is Enter.
        assert_eq!(event(74, false, false).text, Some('-'));
        assert_eq!(event(78, false, false).text, Some('+'));
        assert_eq!(event(96, false, false).key, Key::Enter);
        // Without a keymap the same rules hold.
        let bare = KeyEvent::new(
            80,
            true,
            Modifiers {
                num_lock: true,
                ..Modifiers::default()
            },
        );
        assert_eq!(bare.text, Some('2'));
        assert_eq!(KeyEvent::new(80, true, Modifiers::default()).key, Key::Down);
        assert!(Modifiers::from_wayland(0, 1 << 4).num_lock);
    }
}
