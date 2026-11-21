//! The built-in US XKB keymap sent to clients in direct (DRM) sessions.
//!
//! Nested sessions forward the host's keymap. On bare hardware there is no
//! host and Crystal does not link libxkbcommon, so it serves this compact
//! keymap text instead. Keycodes are evdev codes plus 8, named `<Inn>`.

use std::fmt::Write;

/// Real-modifier masks as clients decode them from `wl_keyboard.modifiers`.
pub const SHIFT: u32 = 1 << 0;
pub const LOCK: u32 = 1 << 1;
pub const CONTROL: u32 = 1 << 2;
pub const MOD1: u32 = 1 << 3;
pub const MOD2: u32 = 1 << 4;
pub const MOD4: u32 = 1 << 6;

/// `(evdev code, type, symbols)`. An empty type picks one from the symbol
/// count; letters use `ALPHABETIC` so Caps Lock applies.
const KEYS: &[(u16, &str, &[&str])] = &[
    (1, "", &["Escape"]),
    (2, "", &["1", "exclam"]),
    (3, "", &["2", "at"]),
    (4, "", &["3", "numbersign"]),
    (5, "", &["4", "dollar"]),
    (6, "", &["5", "percent"]),
    (7, "", &["6", "asciicircum"]),
    (8, "", &["7", "ampersand"]),
    (9, "", &["8", "asterisk"]),
    (10, "", &["9", "parenleft"]),
    (11, "", &["0", "parenright"]),
    (12, "", &["minus", "underscore"]),
    (13, "", &["equal", "plus"]),
    (14, "", &["BackSpace"]),
    (15, "", &["Tab", "ISO_Left_Tab"]),
    (16, "ALPHABETIC", &["q", "Q"]),
    (17, "ALPHABETIC", &["w", "W"]),
    (18, "ALPHABETIC", &["e", "E"]),
    (19, "ALPHABETIC", &["r", "R"]),
    (20, "ALPHABETIC", &["t", "T"]),
    (21, "ALPHABETIC", &["y", "Y"]),
    (22, "ALPHABETIC", &["u", "U"]),
    (23, "ALPHABETIC", &["i", "I"]),
    (24, "ALPHABETIC", &["o", "O"]),
    (25, "ALPHABETIC", &["p", "P"]),
    (26, "", &["bracketleft", "braceleft"]),
    (27, "", &["bracketright", "braceright"]),
    (28, "", &["Return"]),
    (29, "", &["Control_L"]),
    (30, "ALPHABETIC", &["a", "A"]),
    (31, "ALPHABETIC", &["s", "S"]),
    (32, "ALPHABETIC", &["d", "D"]),
    (33, "ALPHABETIC", &["f", "F"]),
    (34, "ALPHABETIC", &["g", "G"]),
    (35, "ALPHABETIC", &["h", "H"]),
    (36, "ALPHABETIC", &["j", "J"]),
    (37, "ALPHABETIC", &["k", "K"]),
    (38, "ALPHABETIC", &["l", "L"]),
    (39, "", &["semicolon", "colon"]),
    (40, "", &["apostrophe", "quotedbl"]),
    (41, "", &["grave", "asciitilde"]),
    (42, "", &["Shift_L"]),
    (43, "", &["backslash", "bar"]),
    (44, "ALPHABETIC", &["z", "Z"]),
    (45, "ALPHABETIC", &["x", "X"]),
    (46, "ALPHABETIC", &["c", "C"]),
    (47, "ALPHABETIC", &["v", "V"]),
    (48, "ALPHABETIC", &["b", "B"]),
    (49, "ALPHABETIC", &["n", "N"]),
    (50, "ALPHABETIC", &["m", "M"]),
    (51, "", &["comma", "less"]),
    (52, "", &["period", "greater"]),
    (53, "", &["slash", "question"]),
    (54, "", &["Shift_R"]),
    (55, "", &["KP_Multiply"]),
    (56, "", &["Alt_L"]),
    (57, "", &["space"]),
    (58, "", &["Caps_Lock"]),
    (59, "", &["F1"]),
    (60, "", &["F2"]),
    (61, "", &["F3"]),
    (62, "", &["F4"]),
    (63, "", &["F5"]),
    (64, "", &["F6"]),
    (65, "", &["F7"]),
    (66, "", &["F8"]),
    (67, "", &["F9"]),
    (68, "", &["F10"]),
    (69, "", &["Num_Lock"]),
    (70, "", &["Scroll_Lock"]),
    (71, "KEYPAD", &["KP_Home", "KP_7"]),
    (72, "KEYPAD", &["KP_Up", "KP_8"]),
    (73, "KEYPAD", &["KP_Prior", "KP_9"]),
    (74, "", &["KP_Subtract"]),
    (75, "KEYPAD", &["KP_Left", "KP_4"]),
    (76, "KEYPAD", &["KP_Begin", "KP_5"]),
    (77, "KEYPAD", &["KP_Right", "KP_6"]),
    (78, "", &["KP_Add"]),
    (79, "KEYPAD", &["KP_End", "KP_1"]),
    (80, "KEYPAD", &["KP_Down", "KP_2"]),
    (81, "KEYPAD", &["KP_Next", "KP_3"]),
    (82, "KEYPAD", &["KP_Insert", "KP_0"]),
    (83, "KEYPAD", &["KP_Delete", "KP_Decimal"]),
    (86, "", &["less", "greater"]),
    (87, "", &["F11"]),
    (88, "", &["F12"]),
    (96, "", &["KP_Enter"]),
    (97, "", &["Control_R"]),
    (98, "", &["KP_Divide"]),
    (99, "", &["Print"]),
    (100, "", &["Alt_R"]),
    (102, "", &["Home"]),
    (103, "", &["Up"]),
    (104, "", &["Prior"]),
    (105, "", &["Left"]),
    (106, "", &["Right"]),
    (107, "", &["End"]),
    (108, "", &["Down"]),
    (109, "", &["Next"]),
    (110, "", &["Insert"]),
    (111, "", &["Delete"]),
    (113, "", &["XF86AudioMute"]),
    (114, "", &["XF86AudioLowerVolume"]),
    (115, "", &["XF86AudioRaiseVolume"]),
    (119, "", &["Pause"]),
    (125, "", &["Super_L"]),
    (126, "", &["Super_R"]),
    (127, "", &["Menu"]),
    (224, "", &["XF86MonBrightnessDown"]),
    (225, "", &["XF86MonBrightnessUp"]),
];

const TYPES: &str = r#"
    xkb_types "crystal" {
        virtual_modifiers NumLock,Alt,Super;
        type "ONE_LEVEL" {
            modifiers = none;
            level_name[Level1] = "Any";
        };
        type "TWO_LEVEL" {
            modifiers = Shift;
            map[Shift] = Level2;
            level_name[Level1] = "Base";
            level_name[Level2] = "Shift";
        };
        type "ALPHABETIC" {
            modifiers = Shift+Lock;
            map[Shift] = Level2;
            map[Lock] = Level2;
            level_name[Level1] = "Base";
            level_name[Level2] = "Caps";
        };
        type "KEYPAD" {
            modifiers = Shift+NumLock;
            map[NumLock] = Level2;
            map[Shift] = Level1;
            map[Shift+NumLock] = Level1;
            level_name[Level1] = "Base";
            level_name[Level2] = "Number";
        };
    };
"#;

const COMPAT: &str = r#"
    xkb_compat "crystal" {
        virtual_modifiers NumLock,Alt,Super;
        interpret Shift_L { action = SetMods(modifiers=Shift); };
        interpret Shift_R { action = SetMods(modifiers=Shift); };
        interpret Control_L { action = SetMods(modifiers=Control); };
        interpret Control_R { action = SetMods(modifiers=Control); };
        interpret Caps_Lock { action = LockMods(modifiers=Lock); };
        interpret Alt_L { virtualModifier = Alt; action = SetMods(modifiers=modMapMods); };
        interpret Alt_R { virtualModifier = Alt; action = SetMods(modifiers=modMapMods); };
        interpret Super_L { virtualModifier = Super; action = SetMods(modifiers=modMapMods); };
        interpret Super_R { virtualModifier = Super; action = SetMods(modifiers=modMapMods); };
        interpret Num_Lock { virtualModifier = NumLock; action = LockMods(modifiers=NumLock); };
    };
"#;

const MODIFIER_MAPS: &str = r#"
        modifier_map Shift { <I50>, <I62> };
        modifier_map Lock { <I66> };
        modifier_map Control { <I37>, <I105> };
        modifier_map Mod1 { <I64>, <I108> };
        modifier_map Mod2 { <I77> };
        modifier_map Mod4 { <I133>, <I134> };
"#;

/// Keys that differ from the US layout in the UK (`gb`) layout.
const GB: &[(u16, &[&str])] = &[
    (3, &["2", "quotedbl"]),
    (4, &["3", "sterling"]),
    (40, &["apostrophe", "at"]),
    (41, &["grave", "notsign"]),
    (43, &["numbersign", "asciitilde"]),
    (86, &["backslash", "bar"]),
];

/// The complete US keymap text, NUL-terminated as `wl_keyboard.keymap`
/// requires.
pub fn us_keymap() -> String {
    keymap("us")
}

/// The keymap for `layout` (`us` or `gb`; anything else is US).
pub fn keymap(layout: &str) -> String {
    let mut text = String::from("xkb_keymap {\n    xkb_keycodes \"crystal\" {\n");
    text.push_str("        minimum = 8;\n        maximum = 255;\n");
    for (code, _, _) in KEYS {
        let _ = writeln!(text, "        <I{0}> = {0};", code + 8);
    }
    text.push_str("    };\n");
    text.push_str(TYPES);
    text.push_str(COMPAT);
    text.push_str("    xkb_symbols \"crystal\" {\n");
    let overrides: &[(u16, &[&str])] = if layout == "gb" { GB } else { &[] };
    for (code, kind, symbols) in KEYS {
        let symbols = overrides
            .iter()
            .find(|(key, _)| key == code)
            .map_or(*symbols, |(_, symbols)| *symbols);
        let kind = match (*kind, symbols.len()) {
            ("", 1) => "ONE_LEVEL",
            ("", _) => "TWO_LEVEL",
            (kind, _) => kind,
        };
        let _ = writeln!(
            text,
            "        key <I{}> {{ type = \"{kind}\", [ {} ] }};",
            code + 8,
            symbols.join(", ")
        );
    }
    text.push_str(MODIFIER_MAPS);
    text.push_str("    };\n};\n\0");
    text
}

/// Tracks modifier state from raw key transitions, mirroring what the
/// keymap's actions do so clients can be sent `wl_keyboard.modifiers`.
#[derive(Default)]
pub struct Modifiers {
    held: u32,
    locked: u32,
    shift_keys: u8,
    control_keys: u8,
    alt_keys: u8,
    super_keys: u8,
}

impl Modifiers {
    /// Applies one key transition; returns `true` when the state changed.
    pub fn update(&mut self, key: u16, pressed: bool) -> bool {
        let before = (self.held, self.locked);
        let count = |slot: &mut u8| {
            *slot = if pressed {
                slot.saturating_add(1)
            } else {
                slot.saturating_sub(1)
            };
        };
        match key {
            42 | 54 => count(&mut self.shift_keys),
            29 | 97 => count(&mut self.control_keys),
            56 | 100 => count(&mut self.alt_keys),
            125 | 126 => count(&mut self.super_keys),
            58 if pressed => self.locked ^= LOCK,
            69 if pressed => self.locked ^= MOD2,
            _ => {}
        }
        self.held = [
            (self.shift_keys, SHIFT),
            (self.control_keys, CONTROL),
            (self.alt_keys, MOD1),
            (self.super_keys, MOD4),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .fold(0, |mask, (_, bit)| mask | bit);
        before != (self.held, self.locked)
    }

    /// Releases every held modifier (locks persist), e.g. on VT switch.
    pub fn release_all(&mut self) {
        self.held = 0;
        self.shift_keys = 0;
        self.control_keys = 0;
        self.alt_keys = 0;
        self.super_keys = 0;
    }

    pub fn depressed(&self) -> u32 {
        self.held
    }

    pub fn locked(&self) -> u32 {
        self.locked
    }

    pub fn control_alt(&self) -> bool {
        self.held & (CONTROL | MOD1) == CONTROL | MOD1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uk_layout_moves_the_punctuation_keys() {
        let uk = keymap("gb");
        assert!(uk.contains("key <I12> { type = \"TWO_LEVEL\", [ 3, sterling ] };"));
        assert!(uk.contains("key <I48> { type = \"TWO_LEVEL\", [ apostrophe, at ] };"));
        assert!(uk.contains("key <I51> { type = \"TWO_LEVEL\", [ numbersign, asciitilde ] };"));
        assert!(!us_keymap().contains("sterling"));
        assert_eq!(keymap("fr"), us_keymap());
    }

    #[test]
    fn keymap_is_terminated_and_names_every_modifier_key() {
        let text = us_keymap();
        assert!(text.ends_with("};\n\0"));
        for name in ["<I50>", "<I66>", "<I37>", "<I64>", "<I77>", "<I133>"] {
            assert!(
                text.contains(&format!("{name} = ")),
                "{name} lacks a keycode"
            );
        }
        assert!(text.contains("key <I38> { type = \"ALPHABETIC\", [ a, A ] };"));
        assert_eq!(text.matches('{').count(), text.matches('}').count());
    }

    #[test]
    fn modifiers_count_both_sides_and_toggle_locks() {
        let mut state = Modifiers::default();
        assert!(state.update(42, true));
        assert!(!state.update(54, true));
        assert!(!state.update(42, false));
        assert_eq!(state.depressed(), SHIFT);
        assert!(state.update(54, false));
        assert!(state.update(58, true));
        assert!(!state.update(58, false));
        assert_eq!(state.locked(), LOCK);
        state.update(29, true);
        state.update(56, true);
        assert!(state.control_alt());
        state.release_all();
        assert_eq!((state.depressed(), state.locked()), (0, LOCK));
    }
}
