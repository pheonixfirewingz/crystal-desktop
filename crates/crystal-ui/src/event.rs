//! Pointer, keyboard, focus, long-press, double-click, and responsive
//! breakpoint handling.

use crate::geom::{Point, Radii, Rect, Scale};
use crate::tree::{Tree, WidgetId};
use crystal_renderer::{Canvas, Tokens};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Logical widths strictly below this threshold select [`Breakpoint::Compact`]
/// (phone layout in `plan/design.md`).
pub const COMPACT_MAX_WIDTH: f32 = 640.0;

/// Hold duration before a primary press triggers a long-press action.
pub const LONG_PRESS_DURATION: Duration = Duration::from_millis(480);

/// Maximum pointer travel in logical pixels before a pending long-press cancels.
pub const LONG_PRESS_SLOP_PX: f32 = 8.0;

/// Primary-press travel in logical pixels past which a node with a swipe
/// handler reports a swipe instead of a click.
pub const SWIPE_SLOP_PX: f32 = 4.0;

/// Default longest interval between two primary clicks of a double click
/// (the `double_click` preference, Refract › Mouse & Touchpad).
pub const DOUBLE_CLICK_DURATION: Duration = Duration::from_millis(600);

/// The double-click time in milliseconds: one user preference for the whole
/// process, set by [`set_double_click_duration`].
static DOUBLE_CLICK_MS: AtomicU64 = AtomicU64::new(DOUBLE_CLICK_DURATION.as_millis() as u64);

/// Longest interval between two primary clicks of a double click.
pub fn double_click_duration() -> Duration {
    Duration::from_millis(DOUBLE_CLICK_MS.load(Ordering::Relaxed))
}

/// Sets the double-click time for every surface of this process.
pub fn set_double_click_duration(duration: Duration) {
    let ms = u64::try_from(duration.as_millis()).unwrap_or(u64::MAX);
    DOUBLE_CLICK_MS.store(ms, Ordering::Relaxed);
}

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
    /// AltGr / ISO Level 3 Shift (XKB `Mod5`).
    pub alt_gr: bool,
    /// Active XKB layout group index (`0..4`).
    pub group: u32,
}

/// The real-modifier masks of the default XKB keymap, as
/// `wl_keyboard.modifiers` reports them (`xkbcommon`'s `XKB_MOD_NAME_*`
/// in keymap order).
pub mod xkb_mod {
    pub const SHIFT: u32 = 1 << 0;
    /// Caps Lock.
    pub const LOCK: u32 = 1 << 1;
    pub const CONTROL: u32 = 1 << 2;
    /// Alt.
    pub const MOD1: u32 = 1 << 3;
    /// Num Lock.
    pub const MOD2: u32 = 1 << 4;
    /// Super (Logo).
    pub const MOD4: u32 = 1 << 6;
    /// AltGr (ISO Level 3 Shift).
    pub const MOD5: u32 = 1 << 7;
}

impl Modifiers {
    #[cfg(test)]
    pub const fn from_wayland(depressed: u32, locked: u32) -> Self {
        Self::from_wayland_full(depressed, 0, locked, 0)
    }

    pub const fn from_wayland_full(depressed: u32, _latched: u32, locked: u32, group: u32) -> Self {
        Self {
            shift: (depressed & xkb_mod::SHIFT) != 0,
            ctrl: (depressed & xkb_mod::CONTROL) != 0,
            alt: (depressed & xkb_mod::MOD1) != 0,
            super_key: (depressed & xkb_mod::MOD4) != 0,
            caps_lock: (locked & xkb_mod::LOCK) != 0,
            num_lock: (locked & xkb_mod::MOD2) != 0,
            alt_gr: (depressed & xkb_mod::MOD5) != 0,
            group,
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
    /// With Ctrl, Alt, or Super held, a key whose active layout is not Latin
    /// maps through the first Latin layout, as GTK and Qt do.
    pub mapped: Option<char>,
    /// The character shortcuts match this key by: the base level of the
    /// active layout, lower-case, so Ctrl+Z is the key marked Z on QWERTZ and
    /// AZERTY alike. A key whose active layout gives no Latin character (a
    /// Cyrillic or Greek letter) falls back to the first layout that does,
    /// then to the US position; a digit-row key whose base level is a symbol
    /// (AZERTY `&`) gives its shifted digit. See [`KeyEvent::is_shortcut`].
    pub shortcut: Option<char>,
}

impl KeyEvent {
    pub fn new(code: u32, pressed: bool, modifiers: Modifiers) -> Self {
        let digits = modifiers.num_lock && !modifiers.shift;
        let mapped = key_text_with_caps(code, modifiers.shift, modifiers.caps_lock)
            .or_else(|| keypad_text(code, digits));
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
            shortcut: key_text(code, false).filter(char::is_ascii_graphic),
        }
    }

    /// Whether this key is the shortcut key `letter` (lower-case ASCII) under
    /// the active layout; modifiers are the caller's to check.
    pub fn is_shortcut(&self, letter: char) -> bool {
        self.shortcut == Some(letter)
    }
}

/// The shortcut character of one layout for a key, from its levels: the
/// base level lower-cased when it is a Latin letter or digit, the shifted
/// digit when the base level is a symbol over one (AZERTY), any other ASCII
/// symbol as it is, and `None` when the layout is not Latin there.
fn layout_shortcut(level: impl Fn(u32) -> Option<char>) -> Option<char> {
    let base = level(0)?;
    if base.is_ascii_alphanumeric() {
        return Some(base.to_ascii_lowercase());
    }
    if let Some(digit) = level(1).filter(char::is_ascii_digit) {
        return Some(digit);
    }
    base.is_ascii_graphic().then_some(base)
}

/// What a key gives at its shift level in one layout (Caps Lock inverting
/// letters), or `None` when the layout gives it no Latin character.
fn layout_latin(level: impl Fn(u32) -> Option<char>, shift: bool, caps_lock: bool) -> Option<char> {
    let base = level(0)?;
    let shifted = if base.is_alphabetic() {
        shift ^ caps_lock
    } else {
        shift
    };
    let c = if shifted { level(1)? } else { base };
    c.is_ascii().then_some(c)
}

/// The most XKB layout groups a keymap can have.
const MAX_LAYOUTS: u32 = 4;

/// `pick` applied to the active layout, then to the other layouts in order.
fn latin_first(active: u32, pick: impl Fn(u32) -> Option<char>) -> Option<char> {
    pick(active).or_else(|| (0..MAX_LAYOUTS).filter(|&l| l != active).find_map(&pick))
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

/// Stateful client-side XKB translator with AltGr, multi-layout groups,
/// dead keys, and Compose sequences (`crystal_sys::xkb`).
pub struct XkbInput {
    state: Option<crystal_sys::xkb::State>,
    compose: Option<crystal_sys::xkb::ComposeState>,
}

impl std::fmt::Debug for XkbInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("XkbInput")
            .field("has_state", &self.state.is_some())
            .field("has_compose", &self.compose.is_some())
            .finish_non_exhaustive()
    }
}

impl XkbInput {
    /// Compiles a Wayland `wl_keyboard.keymap` XKB text string into a live
    /// state machine with Compose support for the current locale.
    pub fn from_xkb_text(text: &str) -> Self {
        if let Ok(keymap) = crystal_sys::xkb::Keymap::from_string(text) {
            let state = keymap.new_state().ok();
            let locale = std::env::var("LC_ALL")
                .ok()
                .filter(|v| !v.is_empty())
                .or_else(|| std::env::var("LC_CTYPE").ok().filter(|v| !v.is_empty()))
                .or_else(|| std::env::var("LANG").ok().filter(|v| !v.is_empty()))
                .unwrap_or_else(|| "C.UTF-8".to_owned());
            let compose = keymap
                .new_compose(&locale)
                .or_else(|_| keymap.new_compose("en_US.UTF-8"))
                .or_else(|_| keymap.new_compose("C.UTF-8"))
                .ok();
            Self { state, compose }
        } else {
            Self {
                state: None,
                compose: None,
            }
        }
    }

    pub fn update_modifiers(&mut self, depressed: u32, latched: u32, locked: u32, group: u32) {
        if let Some(state) = &mut self.state {
            state.update_mask(depressed, latched, locked, 0, 0, group);
        }
    }

    pub fn reset_compose(&mut self) {
        if let Some(compose) = &mut self.compose {
            compose.reset();
        }
    }

    /// Translates one evdev key press or release into one or more [`KeyEvent`]s.
    /// Multi-character Compose outputs emit one event per character so all
    /// `crystal-ui` widgets handle them without API changes.
    pub fn translate(&mut self, code: u32, pressed: bool, modifiers: Modifiers) -> Vec<KeyEvent> {
        let Some(state) = &self.state else {
            return vec![KeyEvent::new(code, pressed, modifiers)];
        };
        let digits = modifiers.num_lock && !modifiers.shift;
        let nav_keypad = code != 96 && keypad_key(code, digits).is_some();
        let key = keypad_key(code, digits).unwrap_or(Key::from_evdev(code));
        let level = |layout: u32| move |level: u32| state.key_level_char(code, layout, level);
        let shortcut = if nav_keypad {
            None
        } else {
            latin_first(modifiers.group, |layout| layout_shortcut(level(layout)))
                .or_else(|| key_text(code, false).filter(char::is_ascii_graphic))
        };
        if !pressed || nav_keypad {
            return vec![KeyEvent {
                key,
                code,
                pressed,
                modifiers,
                text: None,
                mapped: None,
                shortcut,
            }];
        }

        let shortcut_mod = modifiers.ctrl || modifiers.alt || modifiers.super_key;
        if shortcut_mod {
            let mapped = latin_first(modifiers.group, |layout| {
                layout_latin(level(layout), modifiers.shift, modifiers.caps_lock)
            })
            .or_else(|| key_text_with_caps(code, modifiers.shift, modifiers.caps_lock))
            .or_else(|| keypad_text(code, digits));
            return vec![KeyEvent {
                key,
                code,
                pressed: true,
                modifiers,
                text: None,
                mapped,
                shortcut,
            }];
        }

        let sym = state.key_sym(code);
        let composed = if let Some(compose) = &mut self.compose {
            match compose.feed(sym) {
                crystal_sys::xkb::ComposeStatus::Composing
                | crystal_sys::xkb::ComposeStatus::Cancelled => {
                    return vec![KeyEvent {
                        key,
                        code,
                        pressed: true,
                        modifiers,
                        text: None,
                        mapped: None,
                        shortcut,
                    }];
                }
                crystal_sys::xkb::ComposeStatus::Composed(text) => Some(text),
                crystal_sys::xkb::ComposeStatus::Nothing => None,
            }
        } else {
            None
        };

        let utf8 = composed.or_else(|| state.key_utf8(code));
        if let Some(text) = utf8 {
            let chars: Vec<char> = text.chars().filter(|c| !c.is_control()).collect();
            if !chars.is_empty() {
                return chars
                    .into_iter()
                    .map(|ch| KeyEvent {
                        key,
                        code,
                        pressed: true,
                        modifiers,
                        text: Some(ch),
                        mapped: Some(ch),
                        shortcut,
                    })
                    .collect();
            }
        }

        vec![KeyEvent {
            key,
            code,
            pressed: true,
            modifiers,
            text: None,
            mapped: None,
            shortcut,
        }]
    }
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

    /// Drops the primary press without a click or release message: a drag
    /// and drop took the pointer, and its release goes to the drop target.
    pub fn cancel_press<Msg>(&mut self, tree: &mut Tree<Msg>) {
        if let Some((pressed, _, _)) = self.pressed.take() {
            tree.set_pressed(pressed, false);
        }
        self.long_press = None;
        self.dragging = None;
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
        self.set_hovered(tree, if bar.is_some() { None } else { hit });
        let region = tree.hover_region(hit);
        self.set_hover_region(tree, region)
    }

    fn set_hovered<Msg>(&mut self, tree: &mut Tree<Msg>, hovered: Option<WidgetId>) {
        if hovered != self.hovered {
            if let Some(old) = self.hovered {
                tree.set_hovered(old, false);
            }
            self.hovered = hovered;
            if let Some(new) = hovered {
                tree.set_hovered(new, true);
            }
        }
    }

    /// Content scrolled under the pointer: hovers what is there now. Hover
    /// messages wait for the pointer to move.
    pub(crate) fn sync_after_scroll<Msg>(&mut self, tree: &mut Tree<Msg>) {
        let held = self.scrollbar_drag.is_some() || self.dragging.is_some();
        if let Some(pos) = self.pointer.filter(|_| !held) {
            let hovered = match tree.scrollbar_at(pos) {
                Some(_) => None,
                None => tree.hit_test(pos),
            };
            self.set_hovered(tree, hovered);
        }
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
                    messages.extend(tree.press_msg(target));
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
                    messages.extend(tree.middle_at_msg(target, pos));
                }
            }
            if press_btn == button && button == PointerButton::Left && !was_long_pressed {
                let hit = tree.hit_test(pos);
                if hit == Some(target) {
                    let count = match self.last_click {
                        Some(prev)
                            if prev.target == target
                                && now.saturating_duration_since(prev.time)
                                    <= double_click_duration()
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
                tree.reveal(next);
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
            Key::Left
            | Key::Right
            | Key::Up
            | Key::Down
            | Key::PageUp
            | Key::PageDown
            | Key::Home
            | Key::End => {
                if let Some(target) = self.focused
                    && let Some(slider) = tree.slider(target)
                    && let Some(change) = slider.on_change
                    && let Some(value) = slider_step(slider.value, key)
                {
                    self.focus_visible = true;
                    messages.push(change(value));
                    messages.extend(slider.on_release.clone());
                }
            }
            _ => {}
        }
        messages
    }
}

/// Where a key moves a slider at `value` (0–1): arrows by 5%, Page Up and
/// Page Down by 20%, Home and End to the ends (WCAG 2.1.1 and 2.5.7: no
/// slider needs dragging). `None` when the value would not change.
fn slider_step(value: f32, key: Key) -> Option<f32> {
    const STEP: f32 = 0.05;
    const PAGE: f32 = 0.20;
    let next = match key {
        Key::Left | Key::Down => value - STEP,
        Key::Right | Key::Up => value + STEP,
        Key::PageDown => value - PAGE,
        Key::PageUp => value + PAGE,
        Key::Home => 0.0,
        Key::End => 1.0,
        _ => return None,
    };
    // Snap to the step grid so repeated presses land on round values.
    let next = ((next / STEP).round() * STEP).clamp(0.0, 1.0);
    ((next - value).abs() > f32::EPSILON).then_some(next)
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
        let root = Column::new(vec![
            Node::button(
                Button::new("First")
                    .on_click(Msg::ClickA)
                    .on_double_click(Msg::DoubleA)
                    .on_long_press(Msg::LongA),
            )
            .key("btn_a"),
            Node::button(Button::new("Second").on_click(Msg::ClickB)).key("btn_b"),
        ])
        .with_gap(12.0)
        .node();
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
        let close = Node::panel_box(PanelBox::new(Node::column(Vec::new())))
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
        tree.reconcile(Node::column(vec![card]));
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

        // Second tap inside the double-click time emits DoubleA + ClickA.
        let t1 = t0 + Duration::from_millis(150);
        input.pointer_button(&mut tree, PointerButton::Left, true, t1);
        let second = input.pointer_button(
            &mut tree,
            PointerButton::Left,
            false,
            t1 + Duration::from_millis(20),
        );
        assert_eq!(second, vec![Msg::DoubleA, Msg::ClickA]);

        // Third tap well past the double-click time resets count to 1.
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

    #[derive(Clone, Debug, PartialEq)]
    enum SliderMsg {
        Set(f32),
        Done,
    }

    #[test]
    fn a_focused_slider_steps_by_keyboard_without_dragging() {
        let slider = |value: f32| {
            let mut tree = Tree::new();
            tree.reconcile(
                Column::new(vec![
                    Node::slider(
                        crate::widgets::Slider::new(value)
                            .on_change(SliderMsg::Set)
                            .on_release(SliderMsg::Done),
                    )
                    .key("volume"),
                ])
                .node(),
            );
            tree
        };
        let mut tree = slider(0.5);
        let mut input = InputState::new();
        assert!(input.key(&mut tree, Key::Tab, true).is_empty());
        assert_eq!(input.focused(), Some(WidgetId::from_str("volume")));
        let set = |msgs: Vec<SliderMsg>| match msgs.as_slice() {
            [SliderMsg::Set(v), SliderMsg::Done] => Some((v * 100.0).round()),
            _ => None,
        };
        assert_eq!(set(input.key(&mut tree, Key::Right, true)), Some(55.0));
        assert_eq!(set(input.key(&mut tree, Key::Down, true)), Some(45.0));
        assert_eq!(set(input.key(&mut tree, Key::PageUp, true)), Some(70.0));
        assert_eq!(set(input.key(&mut tree, Key::Home, true)), Some(0.0));
        assert_eq!(set(input.key(&mut tree, Key::End, true)), Some(100.0));
        // At an end, a step past it sends nothing.
        let mut full = slider(1.0);
        input.key(&mut full, Key::Tab, true);
        assert!(input.key(&mut full, Key::Right, true).is_empty());
        assert!(input.key(&mut full, Key::End, true).is_empty());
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
    fn xkb_input_handles_uk_german_keypad_altgr_dead_keys_and_groups() {
        // UK layout: Shift+2 = ", Shift+3 = £, Caps Lock shifts letters but not digits.
        let uk_km = crystal_sys::xkb::Keymap::from_names(&crystal_sys::xkb::RuleNames {
            layout: Some("gb"),
            ..crystal_sys::xkb::RuleNames::default()
        })
        .expect("compile gb");
        let mut uk = XkbInput::from_xkb_text(&uk_km.to_string().expect("serialize gb"));
        let shift = Modifiers::from_wayland(xkb_mod::SHIFT, 0);
        let caps = Modifiers::from_wayland(0, xkb_mod::LOCK);
        uk.update_modifiers(xkb_mod::SHIFT, 0, 0, 0);
        assert_eq!(uk.translate(3, true, shift)[0].text, Some('"'));
        assert_eq!(uk.translate(4, true, shift)[0].text, Some('£'));
        assert_eq!(uk.translate(40, true, shift)[0].text, Some('@'));
        uk.update_modifiers(0, 0, xkb_mod::LOCK, 0);
        assert_eq!(uk.translate(3, true, caps)[0].text, Some('2'));
        assert_eq!(uk.translate(30, true, caps)[0].text, Some('A'));

        // Keypad with Num Lock on vs off vs Shift.
        let num = Modifiers::from_wayland(0, xkb_mod::MOD2);
        uk.update_modifiers(0, 0, xkb_mod::MOD2, 0);
        assert_eq!(uk.translate(71, true, num)[0].text, Some('7'));
        assert_eq!(uk.translate(83, true, num)[0].text, Some('.'));
        let num_shift = Modifiers::from_wayland(xkb_mod::SHIFT, xkb_mod::MOD2);
        uk.update_modifiers(xkb_mod::SHIFT, 0, xkb_mod::MOD2, 0);
        assert_eq!(uk.translate(71, true, num_shift)[0].text, None);
        assert_eq!(uk.translate(71, true, num_shift)[0].key, Key::Home);
        uk.update_modifiers(0, 0, 0, 0);
        assert_eq!(
            uk.translate(71, true, Modifiers::default())[0].key,
            Key::Home
        );
        assert_eq!(
            uk.translate(96, true, Modifiers::default())[0].key,
            Key::Enter
        );

        // Multi-layout: us(intl) + de (dead keys, accented letters, AltGr, group switching).
        let km = crystal_sys::xkb::Keymap::from_names(&crystal_sys::xkb::RuleNames {
            layout: Some("us,de"),
            variant: Some("intl,"),
            ..crystal_sys::xkb::RuleNames::default()
        })
        .expect("compile us(intl),de");
        let mut input = XkbInput::from_xkb_text(&km.to_string().expect("serialize"));

        // Group 0: us(intl) dead_acute (evdev 40) + e (evdev 18) -> 'é'.
        let mods = Modifiers::default();
        assert_eq!(input.translate(40, true, mods)[0].text, None);
        assert_eq!(input.translate(18, true, mods)[0].text, Some('é'));

        // Group 1 (de): ö, ß, Y/Z swap, and AltGr (Mod5 = 1<<7) + E (18) -> '€'.
        input.update_modifiers(0, 0, 0, 1);
        let mods_de = Modifiers::from_wayland_full(0, 0, 0, 1);
        assert_eq!(input.translate(39, true, mods_de)[0].text, Some('ö'));
        assert_eq!(input.translate(12, true, mods_de)[0].text, Some('ß'));
        assert_eq!(input.translate(21, true, mods_de)[0].text, Some('z'));

        input.update_modifiers(xkb_mod::MOD5, 0, 0, 1);
        let mods_altgr = Modifiers::from_wayland_full(xkb_mod::MOD5, 0, 0, 1);
        assert!(mods_altgr.alt_gr);
        assert_eq!(input.translate(18, true, mods_altgr)[0].text, Some('€'));
    }

    #[test]
    fn shortcuts_follow_the_layout_with_a_latin_fallback() {
        let input = |layout: &str| {
            let km = crystal_sys::xkb::Keymap::from_names(&crystal_sys::xkb::RuleNames {
                layout: Some(layout),
                ..crystal_sys::xkb::RuleNames::default()
            })
            .expect("compile keymap");
            XkbInput::from_xkb_text(&km.to_string().expect("serialize"))
        };
        let ctrl = Modifiers::from_wayland(xkb_mod::CONTROL, 0);
        let ctrl_shift = Modifiers::from_wayland(xkb_mod::CONTROL | xkb_mod::SHIFT, 0);
        let press = |input: &mut XkbInput, code: u32, mods: Modifiers| {
            input.update_modifiers(0, 0, 0, mods.group);
            input.translate(code, true, mods).remove(0)
        };

        // German QWERTZ: the key in the US Y position (21) is Z, so Ctrl+Z
        // there undoes, and Ctrl+Shift+Z still names z.
        let mut de = input("de");
        assert!(press(&mut de, 21, ctrl).is_shortcut('z'));
        assert!(press(&mut de, 44, ctrl).is_shortcut('y'));
        assert!(press(&mut de, 21, ctrl_shift).is_shortcut('z'));
        assert_eq!(press(&mut de, 21, ctrl).mapped, Some('z'));

        // AZERTY: A and Q swap; the digit row's base level is a symbol, so
        // shortcuts get the digit printed over it.
        let mut fr = input("fr");
        assert!(press(&mut fr, 16, ctrl).is_shortcut('a'));
        assert!(press(&mut fr, 30, ctrl).is_shortcut('q'));
        assert!(press(&mut fr, 2, ctrl).is_shortcut('1'));
        assert!(press(&mut fr, 3, Modifiers::default()).is_shortcut('2'));

        // Russian alone: no Latin layout, so the US position.
        let mut ru = input("ru");
        assert!(press(&mut ru, 46, ctrl).is_shortcut('c'));
        assert_eq!(press(&mut ru, 46, ctrl).mapped, Some('c'));

        // Greek beside German: Greek keys use the German layout, as GTK
        // does; with German active it is used directly.
        let mut gr = input("de,gr");
        let greek = Modifiers::from_wayland_full(xkb_mod::CONTROL, 0, 0, 1);
        assert!(press(&mut gr, 21, greek).is_shortcut('z'));
        let german = Modifiers::from_wayland_full(xkb_mod::CONTROL, 0, 0, 0);
        assert!(press(&mut gr, 21, german).is_shortcut('z'));

        // Without a keymap, the US table.
        assert!(KeyEvent::new(30, true, ctrl).is_shortcut('a'));
        assert_eq!(KeyEvent::new(1, true, ctrl).shortcut, None);
        assert_eq!(KeyEvent::new(57, true, ctrl).shortcut, None);

        // Level selection picks letters, digits, and symbols.
        let levels = |base: char, shifted: char| {
            move |level: u32| match level {
                0 => Some(base),
                1 => Some(shifted),
                _ => None,
            }
        };
        assert_eq!(layout_shortcut(levels('Z', 'z')), Some('z'));
        assert_eq!(layout_shortcut(levels('&', '1')), Some('1'));
        assert_eq!(layout_shortcut(levels('-', '_')), Some('-'));
        assert_eq!(layout_shortcut(levels('я', 'Я')), None);
        assert_eq!(layout_latin(levels('a', 'A'), true, true), Some('a'));
        assert_eq!(layout_latin(levels('a', 'A'), false, true), Some('A'));
        assert_eq!(layout_latin(levels('1', '!'), false, true), Some('1'));
        assert_eq!(layout_latin(levels('я', 'Я'), false, false), None);
        let pick = |layout: u32| (layout == 2).then_some('x');
        assert_eq!(latin_first(0, pick), Some('x'));
        assert_eq!(latin_first(2, pick), Some('x'));
        assert_eq!(latin_first(0, |_| None), None);
    }
}
