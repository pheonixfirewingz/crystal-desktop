//! XKB keyboard settings: validation, the layout catalog, and the
//! system keymap `localectl` wrote.

use crate::ConfigError;

/// Validates a comma-separated list of 1–4 XKB layout codes (e.g. `"us"`, `"de"`, `"us,ru"`).
///
/// # Errors
///
/// [`ConfigError::Invalid`] when empty, longer than 128 bytes, listing more
/// than 4 layouts, or containing non-XKB characters.
pub fn validate_xkb_layouts(layouts: &str) -> Result<(), ConfigError> {
    if layouts.is_empty() || layouts.len() > 128 {
        return Err(ConfigError::Invalid(
            "keyboard_layout must be 1–4 comma-separated XKB layout names",
        ));
    }
    let parts: Vec<&str> = layouts.split(',').collect();
    if parts.is_empty() || parts.len() > 4 {
        return Err(ConfigError::Invalid(
            "keyboard_layout must list 1–4 XKB layouts",
        ));
    }
    for part in parts {
        if part.is_empty()
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(ConfigError::Invalid(
                "keyboard_layout entries must be ASCII XKB layout names",
            ));
        }
    }
    Ok(())
}

/// Validates comma-separated XKB variants aligned with `keyboard_layout`
/// (empty entries like `",phonetic"` are valid).
///
/// # Errors
///
/// [`ConfigError::Invalid`] when longer than 128 bytes, listing more than 4
/// entries, or containing non-XKB characters.
pub fn validate_xkb_variants(variants: &str) -> Result<(), ConfigError> {
    if variants.len() > 128 {
        return Err(ConfigError::Invalid(
            "keyboard_variant must be at most 128 bytes",
        ));
    }
    if variants.is_empty() {
        return Ok(());
    }
    let parts: Vec<&str> = variants.split(',').collect();
    if parts.len() > 4 {
        return Err(ConfigError::Invalid(
            "keyboard_variant may list at most 4 variants",
        ));
    }
    for part in parts {
        if !part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(ConfigError::Invalid(
                "keyboard_variant entries must be ASCII XKB variant names",
            ));
        }
    }
    Ok(())
}

/// Validates comma-separated XKB options (e.g. `"compose:ralt,grp:alt_shift_toggle"`).
///
/// # Errors
///
/// [`ConfigError::Invalid`] when longer than 256 bytes or containing empty or
/// non-XKB entries.
pub fn validate_xkb_options(options: &str) -> Result<(), ConfigError> {
    if options.len() > 256 {
        return Err(ConfigError::Invalid(
            "keyboard_options must be at most 256 bytes",
        ));
    }
    if options.is_empty() {
        return Ok(());
    }
    for part in options.split(',') {
        if part.is_empty()
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b':'))
        {
            return Err(ConfigError::Invalid(
                "keyboard_options entries must be ASCII XKB option names",
            ));
        }
    }
    Ok(())
}

/// Validates an optional XKB keyboard model name.
///
/// # Errors
///
/// [`ConfigError::Invalid`] when longer than 64 bytes or containing non-XKB
/// characters.
pub fn validate_xkb_model(model: &str) -> Result<(), ConfigError> {
    if model.len() > 64 {
        return Err(ConfigError::Invalid(
            "keyboard_model must be at most 64 bytes",
        ));
    }
    if !model
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(ConfigError::Invalid(
            "keyboard_model must be an ASCII XKB model name",
        ));
    }
    Ok(())
}

/// One XKB layout entry discovered from `evdev.lst` or built-in defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XkbLayoutInfo {
    pub code: String,
    pub description: String,
}

/// One XKB variant entry belonging to `layout`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XkbVariantInfo {
    pub layout: String,
    pub code: String,
    pub description: String,
}

/// Catalog of available XKB layouts and variants parsed from the system's
/// `evdev.lst` rules table (with a compact built-in fallback).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct XkbCatalog {
    pub layouts: Vec<XkbLayoutInfo>,
    pub variants: Vec<XkbVariantInfo>,
}

impl XkbCatalog {
    /// Loads the system XKB catalog from `/usr/share/X11/xkb/rules/evdev.lst`
    /// (falling back to `/usr/share/xkeyboard-config-2/rules/evdev.lst` or
    /// built-in common international layouts).
    pub fn load() -> Self {
        for path in [
            "/usr/share/X11/xkb/rules/evdev.lst",
            "/usr/share/xkeyboard-config-2/rules/evdev.lst",
        ] {
            if let Ok(text) = std::fs::read_to_string(path) {
                let catalog = Self::parse_evdev_lst(&text);
                if !catalog.layouts.is_empty() {
                    return catalog;
                }
            }
        }
        Self::fallback()
    }

    pub fn parse_evdev_lst(text: &str) -> Self {
        enum Section {
            Other,
            Layout,
            Variant,
        }
        let mut section = Section::Other;
        let mut layouts = Vec::new();
        let mut variants = Vec::new();
        for raw in text.lines() {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some(name) = trimmed.strip_prefix('!') {
                section = match name.trim() {
                    "layout" => Section::Layout,
                    "variant" => Section::Variant,
                    _ => Section::Other,
                };
                continue;
            }
            match section {
                Section::Layout => {
                    let mut parts = trimmed.splitn(2, char::is_whitespace);
                    if let (Some(code), Some(desc)) = (parts.next(), parts.next()) {
                        let desc = desc.trim();
                        if !code.is_empty() && !desc.is_empty() {
                            layouts.push(XkbLayoutInfo {
                                code: code.to_owned(),
                                description: desc.to_owned(),
                            });
                        }
                    }
                }
                Section::Variant => {
                    let mut parts = trimmed.splitn(2, char::is_whitespace);
                    if let (Some(code), Some(rest)) = (parts.next(), parts.next()) {
                        let rest = rest.trim();
                        if let Some((layout, desc)) = rest.split_once(':') {
                            let layout = layout.trim();
                            let desc = desc.trim();
                            if !code.is_empty() && !layout.is_empty() && !desc.is_empty() {
                                variants.push(XkbVariantInfo {
                                    layout: layout.to_owned(),
                                    code: code.to_owned(),
                                    description: desc.to_owned(),
                                });
                            }
                        }
                    }
                }
                Section::Other => {}
            }
        }
        Self { layouts, variants }
    }

    pub fn fallback() -> Self {
        const FALLBACK: &[(&str, &str)] = &[
            ("us", "English (US)"),
            ("gb", "English (UK)"),
            ("de", "German"),
            ("fr", "French"),
            ("es", "Spanish"),
            ("it", "Italian"),
            ("pt", "Portuguese"),
            ("nl", "Dutch"),
            ("pl", "Polish"),
            ("se", "Swedish"),
            ("no", "Norwegian"),
            ("dk", "Danish"),
            ("fi", "Finnish"),
            ("cz", "Czech"),
            ("ch", "Swiss"),
            ("ru", "Russian"),
            ("ua", "Ukrainian"),
            ("gr", "Greek"),
            ("tr", "Turkish"),
            ("jp", "Japanese"),
            ("kr", "Korean"),
            ("ara", "Arabic"),
            ("il", "Hebrew"),
        ];
        Self {
            layouts: FALLBACK
                .iter()
                .map(|(code, desc)| XkbLayoutInfo {
                    code: (*code).to_owned(),
                    description: (*desc).to_owned(),
                })
                .collect(),
            variants: vec![
                XkbVariantInfo {
                    layout: "us".into(),
                    code: "intl".into(),
                    description: "English (US, intl., with dead keys)".into(),
                },
                XkbVariantInfo {
                    layout: "us".into(),
                    code: "dvorak".into(),
                    description: "English (Dvorak)".into(),
                },
                XkbVariantInfo {
                    layout: "us".into(),
                    code: "colemak".into(),
                    description: "English (Colemak)".into(),
                },
            ],
        }
    }

    pub fn layout_description(&self, code: &str) -> Option<&str> {
        self.layouts
            .iter()
            .find(|l| l.code == code)
            .map(|l| l.description.as_str())
    }

    pub fn variants_for<'a>(&'a self, layout: &'a str) -> Vec<&'a XkbVariantInfo> {
        self.variants
            .iter()
            .filter(|v| v.layout == layout)
            .collect()
    }
}

/// The system keyboard layout `localectl` set, for the login screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemKeyboard {
    pub layout: String,
    pub variant: String,
    pub options: String,
    pub model: String,
}

/// Reads the X11 keymap from `xorg.conf.d/00-keyboard.conf` text
/// (`Option "XkbLayout" "gb"`) or `vconsole.conf` text (`XKBLAYOUT=gb`).
pub fn parse_system_keyboard(xorg: &str, vconsole: &str) -> Option<SystemKeyboard> {
    let mut keyboard = SystemKeyboard::default();
    for line in xorg.lines() {
        let words: Vec<&str> = line.split('"').map(str::trim).collect();
        if let [option, key, _, value, ..] = words.as_slice()
            && *option == "Option"
        {
            let value = (*value).to_owned();
            match *key {
                "XkbLayout" => keyboard.layout = value,
                "XkbVariant" => keyboard.variant = value,
                "XkbOptions" => keyboard.options = value,
                "XkbModel" => keyboard.model = value,
                _ => {}
            }
        }
    }
    if keyboard.layout.is_empty() {
        for line in vconsole.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim().trim_matches('"').to_owned();
            match key.trim() {
                "XKBLAYOUT" => keyboard.layout = value,
                "XKBVARIANT" => keyboard.variant = value,
                "XKBOPTIONS" => keyboard.options = value,
                "XKBMODEL" => keyboard.model = value,
                _ => {}
            }
        }
    }
    (!keyboard.layout.is_empty()).then_some(keyboard)
}

pub fn system_keyboard() -> Option<SystemKeyboard> {
    let read = |path: &str| std::fs::read_to_string(path).unwrap_or_default();
    parse_system_keyboard(
        &read("/etc/X11/xorg.conf.d/00-keyboard.conf"),
        &read("/etc/vconsole.conf"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_localectl_files() {
        let xorg = "Section \"InputClass\"\n        Identifier \"system-keyboard\"\n        \
            Option \"XkbLayout\" \"gb\"\n        Option \"XkbOptions\" \"compose:ralt\"\nEndSection\n";
        let keyboard = parse_system_keyboard(xorg, "").unwrap();
        assert_eq!(keyboard.layout, "gb");
        assert_eq!(keyboard.options, "compose:ralt");
        let vconsole =
            parse_system_keyboard("", "KEYMAP=de\nXKBLAYOUT=de\nXKBVARIANT=nodeadkeys\n").unwrap();
        assert_eq!(
            (vconsole.layout.as_str(), vconsole.variant.as_str()),
            ("de", "nodeadkeys")
        );
        assert_eq!(parse_system_keyboard("", "KEYMAP=us\n"), None);
    }
}
