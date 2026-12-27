//! Full XKB keymap compilation and state tracking for direct (DRM) sessions.
//!
//! Compiles any RMLVO specification (international layouts, variants, dead keys,
//! Compose options, AltGr, multi-layout groups) through `crystal_sys::xkb`
//! (`libxkbcommon.so.0` on Linux).

use crystal_sys::input::KeyboardLeds;
use crystal_sys::xkb::{Keymap as XkbKeymap, RuleNames, State as XkbState};
use std::io;

/// RMLVO specification for compiling an XKB keymap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeymapSpec<'a> {
    pub layout: &'a str,
    pub variant: &'a str,
    pub options: &'a str,
    pub model: &'a str,
}

impl<'a> KeymapSpec<'a> {
    pub const fn us() -> Self {
        Self {
            layout: "us",
            variant: "",
            options: "",
            model: "",
        }
    }
}

/// A compiled XKB keymap (NUL-terminated `XKB_KEYMAP_FORMAT_TEXT_V1` text for
/// `wl_keyboard.keymap`) together with its live compositor state.
pub struct CompiledKeymap {
    pub text: String,
    pub num_layouts: u32,
    pub state: XkbState,
}

/// Compiles `spec` via `crystal_sys::xkb`.
pub fn compile(spec: &KeymapSpec<'_>) -> io::Result<CompiledKeymap> {
    let layout = if spec.layout.is_empty() {
        "us"
    } else {
        spec.layout
    };
    let names = RuleNames {
        rules: None,
        model: (!spec.model.is_empty()).then_some(spec.model),
        layout: Some(layout),
        variant: (!spec.variant.is_empty()).then_some(spec.variant),
        options: (!spec.options.is_empty()).then_some(spec.options),
    };
    let xkb = XkbKeymap::from_names(&names)?;
    let text = xkb.to_string()?;
    let num_layouts = xkb.num_layouts().max(1);
    let state = xkb.new_state()?;
    Ok(CompiledKeymap {
        text,
        num_layouts,
        state,
    })
}

/// Whether Right Alt (evdev 100) types the third or fifth level (AltGr)
/// in any layout of `spec`: then it must stay AltGr, or `€`, `ł`, `ą` and
/// the like could not be typed. US has none; most others do. A keymap that
/// fails to compile falls back to US, which has none.
pub fn right_alt_is_altgr(spec: &KeymapSpec<'_>) -> bool {
    /// `ISO_Level3_Shift`, `Mode_switch`, `ISO_Level5_Shift`.
    const ALTGR: [u32; 3] = [0xfe03, 0xff7e, 0xfe11];
    let Ok(mut compiled) = compile(spec) else {
        return false;
    };
    (0..compiled.num_layouts).any(|group| {
        compiled.state.set_locked_layout(group);
        ALTGR.contains(&compiled.state.key_sym(100))
    })
}

/// The XKB keymap text for `layout` (NUL-terminated).
pub fn keymap(layout: &str) -> io::Result<String> {
    Ok(compile(&KeymapSpec {
        layout,
        ..KeymapSpec::default()
    })?
    .text)
}

/// Tracks modifier, layout group, and LED state from raw evdev key transitions
/// through `crystal_sys::xkb::State`.
pub struct Modifiers {
    xkb: XkbState,
    num_layouts: u32,
    held: u32,
    latched: u32,
    locked: u32,
    group: u32,
}

impl Modifiers {
    pub fn new(state: XkbState, num_layouts: u32) -> Self {
        let mut this = Self {
            xkb: state,
            num_layouts: num_layouts.max(1),
            held: 0,
            latched: 0,
            locked: 0,
            group: 0,
        };
        this.sync();
        this
    }

    fn sync(&mut self) {
        let state = self.xkb.modifiers();
        self.held = state.depressed;
        self.latched = state.latched;
        self.locked = state.locked;
        self.group = state.group;
    }

    /// Applies one evdev key transition; returns `true` when the serialized
    /// modifier/group/LED state changed.
    pub fn update(&mut self, key: u16, pressed: bool) -> bool {
        let before = (self.held, self.latched, self.locked, self.group);
        let changed = self.xkb.update_key(u32::from(key), pressed);
        self.sync();
        changed || before != (self.held, self.latched, self.locked, self.group)
    }

    /// Switches the active locked layout group (modulo `num_layouts`).
    /// Returns `true` if the active group changed.
    pub fn set_group(&mut self, group: u32) -> bool {
        let target = group % self.num_layouts.max(1);
        let before = self.group;
        self.xkb.set_locked_layout(target);
        self.sync();
        self.group != before
    }

    /// Releases every held modifier (locks and active layout group persist),
    /// e.g. on VT switch.
    pub fn release_all(&mut self) {
        self.xkb.update_mask(0, 0, self.locked, 0, 0, self.group);
        self.sync();
    }

    pub fn depressed(&self) -> u32 {
        self.held
    }

    pub fn latched(&self) -> u32 {
        self.latched
    }

    pub fn locked(&self) -> u32 {
        self.locked
    }

    pub fn group(&self) -> u32 {
        self.group
    }

    pub fn num_layouts(&self) -> u32 {
        self.num_layouts
    }

    pub fn leds(&self) -> KeyboardLeds {
        self.xkb.leds()
    }

    pub fn control_alt(&self) -> bool {
        self.xkb.mod_active("Control") && self.xkb.mod_active("Mod1")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_alt_is_altgr_except_on_us() {
        let spec = |layout| KeymapSpec {
            layout,
            ..KeymapSpec::default()
        };
        assert!(!right_alt_is_altgr(&spec("us")));
        for layout in ["gb", "de", "pl", "fr", "us,pl"] {
            assert!(right_alt_is_altgr(&spec(layout)), "{layout}");
        }
        assert!(right_alt_is_altgr(&KeymapSpec {
            layout: "us",
            variant: "altgr-intl",
            ..KeymapSpec::default()
        }));
        assert!(right_alt_is_altgr(&KeymapSpec {
            layout: "us",
            options: "lv3:ralt_switch",
            ..KeymapSpec::default()
        }));
    }

    #[test]
    fn compiles_international_layouts_and_variants() {
        let uk = compile(&KeymapSpec {
            layout: "gb",
            ..KeymapSpec::default()
        })
        .expect("compile gb");
        assert!(uk.text.ends_with('\0'));
        let mut uk_state = uk.state;
        uk_state.update_key(42, true); // Shift_L
        assert_eq!(uk_state.key_utf8(4).as_deref(), Some("£")); // Shift+3 = £
        assert_eq!(uk_state.key_utf8(3).as_deref(), Some("\"")); // Shift+2 = "

        // German layout: Y/Z swapped and AltGr+E = '€'.
        let de = compile(&KeymapSpec {
            layout: "de",
            ..KeymapSpec::default()
        })
        .expect("compile de");
        assert_eq!(de.num_layouts, 1);
        let mut de_state = de.state;
        assert_eq!(de_state.key_utf8(21).as_deref(), Some("z"));
        de_state.update_key(100, true); // Right Alt (AltGr)
        assert_eq!(de_state.key_utf8(18).as_deref(), Some("€"));

        // French AZERTY layout: key 16 (Q on US) -> 'a'.
        let fr = compile(&KeymapSpec {
            layout: "fr",
            ..KeymapSpec::default()
        })
        .expect("compile fr");
        assert_eq!(fr.state.key_utf8(16).as_deref(), Some("a"));
        assert_ne!(fr.text, keymap("us").expect("compile us"));
    }

    #[test]
    fn multi_layout_and_xkb_modifiers_track_groups_and_locks() {
        let compiled = compile(&KeymapSpec {
            layout: "us,de",
            ..KeymapSpec::default()
        })
        .expect("compile us,de");
        assert_eq!(compiled.num_layouts, 2);
        let mut state = Modifiers::new(compiled.state, compiled.num_layouts);
        assert_eq!(state.group(), 0);
        assert!(state.set_group(1));
        assert_eq!(state.group(), 1);
        assert!(!state.set_group(1));
        assert!(state.set_group(2)); // wraps modulo 2 -> 0
        assert_eq!(state.group(), 0);

        // Shift, Caps Lock, Ctrl+Alt, and release_all.
        assert!(state.update(42, true));
        assert_ne!(state.depressed() & 1, 0);
        assert!(state.update(42, false));
        assert!(state.update(58, true));
        assert!(state.update(58, false));
        assert!(state.leds().caps_lock);
        state.update(29, true);
        state.update(56, true);
        assert!(state.control_alt());
        state.release_all();
        assert_eq!(state.depressed(), 0);
        assert!(state.leds().caps_lock);
    }
}
