//! Key names for the `press_keys` tool: `ctrl+s`, `shift+Tab`, `Enter`,
//! several separated by spaces. Letters, digits, and punctuation name keys
//! by where they sit on a US keyboard; the person's layout decides what
//! they type (`type_text` types characters instead).

use crystal_wayland::a11y::wire::{MOD_ALT, MOD_ALTGR, MOD_CTRL, MOD_SHIFT, MOD_SUPER};

/// Most key presses one call sends.
pub const MAX_KEYS: usize = 32;

const MODIFIERS: [(&str, u32); 10] = [
    ("ctrl", MOD_CTRL),
    ("control", MOD_CTRL),
    ("shift", MOD_SHIFT),
    ("alt", MOD_ALT),
    ("option", MOD_ALT),
    ("super", MOD_SUPER),
    ("meta", MOD_SUPER),
    ("win", MOD_SUPER),
    ("logo", MOD_SUPER),
    ("altgr", MOD_ALTGR),
];

/// Named keys and their evdev codes.
const NAMED: [(&str, u32); 43] = [
    ("enter", 28),
    ("return", 28),
    ("escape", 1),
    ("esc", 1),
    ("backspace", 14),
    ("tab", 15),
    ("space", 57),
    ("capslock", 58),
    ("home", 102),
    ("end", 107),
    ("pageup", 104),
    ("pagedown", 109),
    ("up", 103),
    ("down", 108),
    ("left", 105),
    ("right", 106),
    ("insert", 110),
    ("delete", 111),
    ("del", 111),
    ("menu", 139),
    ("print", 99),
    ("pause", 119),
    ("minus", 12),
    ("equal", 13),
    ("plus", 13),
    ("comma", 51),
    ("period", 52),
    ("dot", 52),
    ("slash", 53),
    ("backslash", 43),
    ("semicolon", 39),
    ("apostrophe", 40),
    ("grave", 41),
    ("bracketleft", 26),
    ("bracketright", 27),
    ("f1", 59),
    ("f2", 60),
    ("f3", 61),
    ("f4", 62),
    ("f5", 63),
    ("f6", 64),
    ("f7", 65),
    ("f8", 66),
];

/// Keys named by one character, by US position.
const CHARACTERS: &str = "1234567890-=qwertyuiop[]asdfghjkl;'`\\zxcvbnm,./";
const CHARACTER_KEYS: [u32; 47] = [
    2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 30, 31,
    32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52, 53,
];

fn key_code(name: &str) -> Option<u32> {
    let lower = name.to_lowercase();
    match lower.as_str() {
        "f9" => return Some(67),
        "f10" => return Some(68),
        "f11" => return Some(87),
        "f12" => return Some(88),
        _ => {}
    }
    if let Some(&(_, code)) = NAMED.iter().find(|(named, _)| *named == lower) {
        return Some(code);
    }
    let mut chars = lower.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return None;
    };
    CHARACTERS
        .chars()
        .position(|candidate| candidate == c)
        .map(|index| CHARACTER_KEYS[index])
}

/// Parses `spec` into presses: the modifier mask and the evdev key of each.
pub fn parse(spec: &str) -> Result<Vec<(u32, u32)>, String> {
    let combos: Vec<&str> = spec.split_whitespace().collect();
    if combos.is_empty() {
        return Err("keys is empty: name keys like ctrl+s, shift+Tab, or Enter.".into());
    }
    if combos.len() > MAX_KEYS {
        return Err(format!("At most {MAX_KEYS} key presses per call."));
    }
    combos
        .into_iter()
        .map(|combo| {
            if combo == "+" {
                return Ok((0, 13));
            }
            // "ctrl++" is Ctrl with the plus key.
            let (held, key) = match combo.strip_suffix("++") {
                Some(held) => (held, "+"),
                None => combo.rsplit_once('+').unwrap_or(("", combo)),
            };
            let mut mask = 0;
            for name in held.split('+').filter(|name| !name.is_empty()) {
                let lower = name.to_lowercase();
                let Some(&(_, bit)) = MODIFIERS.iter().find(|(modifier, _)| *modifier == lower)
                else {
                    return Err(format!("{name:?} in {combo:?} is not a modifier."));
                };
                mask |= bit;
            }
            let key = if key == "+" { Some(13) } else { key_code(key) };
            key.map(|key| (mask, key))
                .ok_or_else(|| format!("{combo:?} names no key I know."))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combos_parse_into_masks_and_keys() {
        assert_eq!(parse("ctrl+s").unwrap(), [(MOD_CTRL, 31)]);
        assert_eq!(
            parse("Ctrl+Shift+T Enter").unwrap(),
            [(MOD_CTRL | MOD_SHIFT, 20), (0, 28)]
        );
        assert_eq!(
            parse("super+1 F12 ctrl++").unwrap(),
            [(MOD_SUPER, 2), (0, 88), (MOD_CTRL, 13)]
        );
        assert_eq!(parse("/").unwrap(), [(0, 53)]);
        assert!(parse("").is_err());
        assert!(parse("hyper+a").is_err());
        assert!(parse("ctrl+nothing").is_err());
        assert!(parse(&"a ".repeat(MAX_KEYS + 1)).is_err());
    }
}
