use crate::gui::{Msg, Page, Refract};
use crystal_config::Config;
use crystal_ui::ViewCx;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Column, Row};
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::{footnote, group, hero, row, select, stacked_row, value};
use crystal_ui::widgets::{Button, Icon, Logo, Slider};

pub(crate) type Item = Node<Msg>;

pub(crate) fn shown(label: &str, text: impl Into<String>) -> Item {
    row(label, value(text))
}
pub(crate) fn change(key: &'static str, on: bool) -> Msg {
    Msg::Set(key, if on { "on" } else { "off" }.into())
}
pub(crate) fn action(label: &str, title: &str, msg: Msg) -> Item {
    row(label, Node::button(Button::new(title).on_click(msg)))
}
pub(crate) fn small(label: &str, msg: Msg) -> Item {
    Node::button(Button::new(label).ghost().on_click(msg))
        .height_px(28.0 * crystal_ui::text::control_scale())
}
pub(crate) fn action_sub(
    label: impl Into<String>,
    sub: impl Into<String>,
    title: &str,
    msg: Msg,
) -> Item {
    row(
        &label.into(),
        Row::new(vec![
            value(sub),
            Node::button(Button::new(title).on_click(msg)),
        ])
        .with_gap(10.0)
        .with_align(crystal_ui::layout::Align::Center)
        .node(),
    )
}
pub(crate) fn section(rows: Vec<Item>, note: &str) -> Item {
    Column::new(vec![group(rows), footnote(note)])
        .with_gap(6.0)
        .node()
        .fill_width()
}
pub(crate) fn graphic(icon: IconName) -> Item {
    Node::icon(Icon::new(icon).with_size(46.0))
}
pub(crate) fn percent(key: &'static str, fraction: f32) -> Msg {
    let value = (fraction * 100.0).round() as u8;
    Msg::Slide(
        key,
        if key == "brightness" {
            value.max(crystal_config::MIN_BRIGHTNESS)
        } else {
            value
        },
    )
}
pub(crate) fn wall_name(preset: crystal_config::WallpaperPreset) -> String {
    let name = preset.as_str();
    format!("{}{}", name[..1].to_uppercase(), &name[1..])
}

pub(crate) fn wallpaper_short_label(configured: &str) -> String {
    if let Some(preset) = crystal_config::WallpaperPreset::parse(configured) {
        return wall_name(preset);
    }
    std::path::Path::new(configured)
        .file_name()
        .and_then(|name| name.to_str())
        .map_or_else(|| configured.to_owned(), str::to_owned)
}

impl Refract {
    pub(crate) fn slider(&self, label: &str, key: &str, value: u8, to_msg: fn(f32) -> Msg) -> Item {
        let value = self
            .slider
            .filter(|(active, _)| *active == key)
            .map_or(value, |(_, value)| value);
        stacked_row(
            label,
            Node::slider(
                Slider::new(f32::from(value) / 100.0)
                    .on_change(to_msg)
                    .on_release(Msg::CommitSlider),
            )
            .fill_width(),
        )
    }

    pub(crate) fn choice(
        &self,
        label: &str,
        key: &'static str,
        current: &str,
        choices: &[&str],
    ) -> Item {
        self.choices(
            label,
            key,
            current,
            choices.iter().map(|&option| (option, option)),
        )
    }

    pub(crate) fn choices<'a>(
        &self,
        label: &str,
        key: &'static str,
        current: &str,
        choices: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> Item {
        let field = row(label, select(current, Msg::Select(key)));
        if self.selected != Some(key) {
            return field;
        }
        let buttons = choices
            .map(|(id, label)| {
                Node::button(Button::new(label).on_click(Msg::Set(key, id.to_owned()))).fill_width()
            })
            .collect();
        self.open_dropdown(field, buttons)
    }

    /// `field` with its open dropdown of `buttons` below it.
    pub(crate) fn open_dropdown(&self, field: Item, buttons: Vec<Item>) -> Item {
        Node::column(vec![
            field,
            Column::new(buttons)
                .with_gap(4.0)
                .node()
                .padding(self.dropdown_insets()),
        ])
        .fill_width()
    }

    /// A dropdown whose options each send their own message, for settings
    /// the system keeps (not `config.json`).
    pub(crate) fn picker<'a>(
        &self,
        label: &str,
        key: &'static str,
        current: &str,
        options: impl Iterator<Item = (&'a str, Msg)>,
    ) -> Item {
        let field = row(label, select(current, Msg::Select(key)));
        if self.selected != Some(key) {
            return field;
        }
        let buttons = options
            .map(|(text, msg)| Node::button(Button::new(text).on_click(msg)).fill_width())
            .collect();
        self.open_dropdown(field, buttons)
    }

    fn default_app(&self, label: &str, key: &'static str, category: &str, default: &str) -> Item {
        let config = self.store.current();
        let choices = self.hardware.apps.iter().filter(|app| {
            app.kind.eq_ignore_ascii_case(category)
                || (category == "Text Editor" && app.id == "crystal.beryl")
        });
        if choices.clone().next().is_none() {
            return shown(label, "None installed");
        }
        let current = config.preference(key, default);
        let name = choices
            .clone()
            .find(|app| app.id == current)
            .map_or("Choose app…", |app| app.name.as_str());
        self.choices(
            label,
            key,
            name,
            choices.map(|app| (app.id.as_str(), app.name.as_str())),
        )
    }

    pub fn content(&self, cx: &ViewCx<'_, Msg>) -> Vec<Item> {
        let c = self.store.current();
        match self.page() {
            Page::Wifi => self.wifi_page(c),
            Page::Bluetooth => self.bluetooth_page(),
            Page::Network => self.network_page(c),
            Page::Notifications => self.notifications_page(c),
            Page::Sound => self.sound_page(c),
            Page::Appearance => self.appearance_page(c, cx),
            Page::Windows => self.windows_page(c, cx),
            Page::Wallpaper => self.wallpaper_page(c, cx),
            Page::Display => self.display_page(c, cx),
            Page::Accessibility => self.accessibility_page(c),
            Page::Battery => self.battery_page(c),
            Page::Storage => self.storage_page(),
            Page::Keyboard => self.keyboard_page(c),
            Page::Mouse => self.mouse_page(c),
            Page::Printers => self.printers_page(),
            Page::Users => self.users_page(),
            Page::Privacy => self.privacy_page(),
            Page::DateTime => self.datetime_page(c),
            Page::Language => self.language_page(c),
            Page::Defaults => self.defaults_page(),
            Page::Updates => self.updates_page(c),
            Page::About => self.about_page(c),
        }
    }

    /// A dropdown for the preference `key`, which defaults to its first
    /// choice.
    pub(crate) fn pref_choice(
        &self,
        c: &Config,
        label: &str,
        key: &'static str,
        choices: &[&str],
    ) -> Item {
        self.choice(label, key, c.preference(key, choices[0]), choices)
    }

    /// Language, region, formats, and spelling.
    pub(crate) fn language_page(&self, c: &Config) -> Vec<Item> {
        vec![group(vec![
            self.pref_choice(
                c,
                "Language",
                "language",
                &[
                    "English (UK)",
                    "English (US)",
                    "Deutsch",
                    "Français",
                    "Español",
                ],
            ),
            self.pref_choice(
                c,
                "Region",
                "region",
                &["United Kingdom", "United States", "Germany", "France"],
            ),
            shown(
                "Formats",
                self.hardware.time().map_or_else(
                    || "Date unavailable".into(),
                    |t| {
                        let (d, m, y) = (t.day, t.month, t.year);
                        match c.preference("region", "United Kingdom") {
                            "United States" => format!("1,234.56 · {m:02}/{d:02}/{y}"),
                            "Germany" => format!("1.234,56 · {d:02}.{m:02}.{y}"),
                            "France" => format!("1 234,56 · {d:02}/{m:02}/{y}"),
                            _ => format!("1,234.56 · {d:02}/{m:02}/{y}"),
                        }
                    },
                ),
            ),
            self.flag(c, "Check spelling", "spellcheck", true),
        ])]
    }

    /// Default apps by kind, then file viewers.
    pub(crate) fn defaults_page(&self) -> Vec<Item> {
        let mut content = vec![group(vec![
            self.default_app("Terminal", "default_terminal", "Terminal", "crystal.onyx"),
            self.default_app("Files", "default_files", "Files", "crystal.lattice"),
            self.default_app(
                "Text editor",
                "default_editor",
                "Text Editor",
                "crystal.beryl",
            ),
            self.default_app("Web browser", "default_browser", "Web Browser", ""),
        ])];
        content.extend(self.viewer_defaults());
        content
    }

    fn about_page(&self, c: &crystal_config::Config) -> Vec<Item> {
        let Some(info) = self.hardware.about.as_ref() else {
            if self.hardware.about_loading() {
                return vec![
                    hero(
                        Node::logo(Logo::new(56.0)),
                        "Crystal",
                        concat!("Version ", env!("CARGO_PKG_VERSION")),
                    ),
                    group(vec![shown("System & hardware", "Reading…")]),
                    group(vec![
                        shown("Licence", "GPL-3.0-or-later"),
                        shown("Icons", "Font Awesome Free · CC BY 4.0"),
                    ]),
                ];
            }
            // Deterministic / acceptance fallback when live probing is disabled.
            return vec![
                hero(
                    Node::logo(Logo::new(56.0)),
                    "Crystal",
                    concat!("Version ", env!("CARGO_PKG_VERSION")),
                ),
                group(vec![
                    shown("System", crate::about::system_name(std::env::consts::OS)),
                    shown("Display", self.hardware.display()),
                    shown("Licence", "GPL-3.0-or-later"),
                    shown("Icons", "Font Awesome Free · CC BY 4.0"),
                ]),
            ];
        };

        let subtitle = format!("Version {} · {}", env!("CARGO_PKG_VERSION"), info.os_name);

        let mut hardware_rows = Vec::new();
        if let Some(model) = &info.hardware_model {
            hardware_rows.push(shown("Hardware model", model));
        }
        if let Some(board) = &info.motherboard {
            hardware_rows.push(shown("Motherboard", board));
        }
        if let Some(firmware) = &info.firmware {
            hardware_rows.push(shown("Firmware", firmware));
        }
        hardware_rows.push(shown(
            "Processor",
            info.cpu.as_deref().unwrap_or("Unavailable"),
        ));
        hardware_rows.push(shown(
            "Memory",
            info.memory.as_deref().unwrap_or("Unavailable"),
        ));
        if let Some(swap) = &info.swap {
            hardware_rows.push(shown("Swap", swap));
        }
        if info.gpus.is_empty() {
            hardware_rows.push(shown("Graphics", "Unavailable"));
        } else if info.gpus.len() == 1 {
            hardware_rows.push(shown("Graphics", &info.gpus[0]));
        } else {
            for (index, gpu) in info.gpus.iter().enumerate() {
                hardware_rows.push(shown(&format!("Graphics {}", index + 1), gpu));
            }
        }
        if info.displays.is_empty() {
            hardware_rows.push(shown("Display", self.hardware.display()));
        } else if info.displays.len() == 1 {
            hardware_rows.push(shown("Display", &info.displays[0]));
        } else {
            for (index, display) in info.displays.iter().enumerate() {
                hardware_rows.push(shown(&format!("Display {}", index + 1), display));
            }
        }
        if info.disks.len() == 1 {
            hardware_rows.push(shown("Storage", &info.disks[0]));
        } else {
            for (index, disk) in info.disks.iter().enumerate() {
                hardware_rows.push(shown(&format!("Storage {}", index + 1), disk));
            }
        }

        let renderer = c.preference("renderer", "Automatic");
        let mut system_rows = Vec::new();
        if let Some(name) = &info.device_name {
            system_rows.push(shown("Device name", name));
        }
        system_rows.push(shown("Operating system", &info.os_name));
        system_rows.push(shown("Architecture", &info.architecture));
        if let Some(kernel) = &info.kernel {
            system_rows.push(shown("Kernel", kernel));
        }
        system_rows.push(shown(
            "Desktop",
            format!(
                "Crystal {} · Wayland · {renderer}",
                env!("CARGO_PKG_VERSION")
            ),
        ));
        if let Some(uptime) = &info.uptime {
            system_rows.push(shown("Uptime", uptime));
        }
        let copy_label = if self.hardware.about_copied {
            "Copied"
        } else {
            "Copy system info"
        };
        let refresh_label = if self.hardware.about_loading() {
            "Refreshing…"
        } else {
            "Refresh"
        };
        system_rows.push(row(
            "System report",
            Row::new(vec![
                Node::button(
                    Button::new(refresh_label)
                        .disabled(self.hardware.about_loading())
                        .on_click(Msg::RefreshAbout),
                ),
                Node::button(Button::new(copy_label).on_click(Msg::CopySystemInfo)),
            ])
            .with_gap(6.0)
            .node(),
        ));

        vec![
            hero(Node::logo(Logo::new(56.0)), "Crystal", &subtitle),
            section(
                hardware_rows,
                "Hardware details are read when this page opens. Use Refresh to update memory and uptime.",
            ),
            group(system_rows),
            group(vec![
                shown("Licence", "GPL-3.0-or-later"),
                shown("Icons", "Font Awesome Free · CC BY 4.0"),
            ]),
        ]
    }
}
