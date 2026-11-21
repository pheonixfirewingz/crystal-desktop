use crate::gui::{Msg, Refract};
use crystal_ui::ViewCx;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Column, Grid, Row};
use crystal_ui::theme::Side;
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::*;
use crystal_ui::widgets::{Avatar, Button, DiagramKind, Icon, Logo, Slider, radio_cards};

pub(crate) type Item = Node<Msg>;
const APPS_PER_PAGE: usize = 24;

pub(crate) fn shown(label: &str, text: impl Into<String>) -> Item {
    row(label, value(text))
}
pub(crate) fn change(key: &'static str, on: bool) -> Msg {
    Msg::Set(key, if on { "on" } else { "off" }.into())
}
pub(crate) fn toggle(label: &str, key: &'static str, on: bool) -> Item {
    row(label, switch(on, change(key, !on)))
}
pub(crate) fn action(label: &str, title: &str, msg: Msg) -> Item {
    row(label, Node::button(Button::new(title).on_click(msg)))
}
pub(crate) fn section(rows: Vec<Item>, note: &str) -> Item {
    Node::column(Column::new(vec![group(rows), footnote(note)]).with_gap(6.0)).fill_width()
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
fn wall_name(preset: crystal_config::WallpaperPreset) -> String {
    let name = preset.as_str();
    format!("{}{}", name[..1].to_uppercase(), &name[1..])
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
        Node::column(Column::new(vec![
            field,
            Node::column(Column::new(buttons).with_gap(4.0))
                .padding(crystal_ui::geom::Insets::xy(14.0, 6.0)),
        ]))
        .fill_width()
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
        let p = |key, default| c.preference(key, default);
        let flag = |label, key, default| {
            toggle(
                label,
                key,
                p(key, if default { "on" } else { "off" }) == "on",
            )
        };
        let choice = |label, key, choices: &[&str]| {
            self.choice(label, key, c.preference(key, choices[0]), choices)
        };
        let unavailable = "Unavailable on this system";
        match self.page() {
            "wifi" => self.wifi_page(c),
            "bluetooth" => self.bluetooth_page(),
            "network" => self.network_page(c),
            "notifications" => {
                let mut apps: Vec<_> = self
                    .hardware
                    .apps
                    .iter()
                    .skip(self.app_page * APPS_PER_PAGE)
                    .take(APPS_PER_PAGE)
                    .map(|app| {
                        let on = c.notifications.allowed(&app.id);
                        let (icon, color) = crystal_ui::icon::app_glyph(&app.id);
                        icon_row(
                            &app.name,
                            icon,
                            color,
                            switch(on, Msg::Allow(app.id.clone(), !on)),
                        )
                    })
                    .collect();
                let on = c.notifications.allowed("system");
                apps.push(icon_row(
                    "System",
                    IconName::Bell,
                    crystal_ui::theme::ColorToken::Accent,
                    switch(on, Msg::Allow("system".into(), !on)),
                ));
                let pages = self.hardware.apps.len().div_ceil(APPS_PER_PAGE);
                if pages > 1 {
                    let back = Button::new("Back")
                        .disabled(self.app_page == 0)
                        .on_click(Msg::AppPage(self.app_page.saturating_sub(1)));
                    let more = Button::new("Next")
                        .disabled(self.app_page + 1 >= pages)
                        .on_click(Msg::AppPage(self.app_page + 1));
                    apps.push(row(
                        &format!("Apps · {} of {pages}", self.app_page + 1),
                        Node::row(
                            Row::new(vec![Node::button(back), Node::button(more)]).with_gap(6.0),
                        ),
                    ));
                }
                vec![
                    section(
                        vec![
                            toggle("Do not disturb", "dnd", c.quick.do_not_disturb),
                            flag("Turn on automatically", "dnd_schedule", false),
                            choice(
                                "Schedule",
                                "dnd_hours",
                                &["22:00 to 07:00", "23:00 to 08:00"],
                            ),
                            choice(
                                "Show previews",
                                "previews",
                                &["Always", "When unlocked", "Never"],
                            ),
                            self.choice(
                                "Banner time",
                                "banner",
                                &format!("{} seconds", c.notifications.banner_seconds),
                                &["3 seconds", "5 seconds", "8 seconds"],
                            ),
                        ],
                        "With Do not disturb on, banners go straight to the notification centre.",
                    ),
                    section(
                        apps,
                        "Notifications from apps that are off are dropped by the notification service.",
                    ),
                    group(vec![
                        shown("Grouping", "By app"),
                        shown("History", "50 newest"),
                        action("Test notification", "Send", Msg::TestNotification),
                    ]),
                ]
            }
            "sound" => self.sound_page(c),
            "appearance" => {
                let luma = cx.tokens().luma;
                let look = if cx.tokens().side == Side::Bright {
                    "clear glass, dark text"
                } else {
                    "smoked glass, light text"
                };
                vec![
                    section(
                        vec![
                            shown("Appearance", "Adaptive"),
                            stacked_row(
                                "Wallpaper brightness",
                                Node::column(
                                    Column::new(vec![
                                        gauge(luma),
                                        value(format!("{:.0}% · {look}", luma * 100.0)),
                                    ])
                                    .with_gap(6.0),
                                ),
                            ),
                            stacked_row(
                                "Accent colour",
                                swatches(c.accent.as_str(), |accent| {
                                    Msg::Set("accent", accent.into())
                                }),
                            ),
                        ],
                        "Glass and text follow the wallpaper. The 45–55% band marks the transition between looks.",
                    ),
                    section(
                        vec![
                            toggle("Frosted glass", "glass", c.blur != 0),
                            toggle("Motion", "motion", c.animations),
                        ],
                        "Power saver turns off glass and motion to save energy.",
                    ),
                ]
            }
            "windows" if cx.is_compact() => vec![section(
                vec![
                    shown("Window layout", "Full screen"),
                    shown("Workspaces", "Off on phones"),
                ],
                "Swipe up on the home bar to switch apps.",
            )],
            "windows" => {
                let layout = p("window_layout", "Tiling");
                vec![
                    section(
                        vec![stacked_row(
                            "Window layout",
                            radio_cards(vec![
                                (
                                    DiagramKind::Tiling,
                                    "Tiling",
                                    layout == "Tiling",
                                    Msg::Set("window_layout", "Tiling".into()),
                                ),
                                (
                                    DiagramKind::Floating,
                                    "Floating",
                                    layout == "Floating",
                                    Msg::Set("window_layout", "Floating".into()),
                                ),
                            ]),
                        )],
                        "Tiling places windows side by side. Floating lets you move and overlap them.",
                    ),
                    group(vec![
                        shown("Workspaces", "1–9"),
                        shown("Gaps between tiled windows", "10 px"),
                        shown("Snap to screen edges", "Floating only"),
                        toggle(
                            "Snap desktop icons to grid",
                            "desktop_snap",
                            c.desktop_snap_to_grid,
                        ),
                    ]),
                ]
            }
            "wallpaper" => {
                let tiles = crystal_config::WALLPAPER_PRESETS
                    .into_iter()
                    .map(|preset| {
                        wallpaper_tile(
                            preset,
                            &wall_name(preset),
                            c.wallpaper == preset.as_str(),
                            Msg::Set("wallpaper", preset.as_str().into()),
                        )
                    })
                    .collect();
                let name = c
                    .wallpaper_preset()
                    .map_or_else(|| "Custom wallpaper".into(), wall_name);
                let look = if cx.tokens().side == Side::Bright {
                    "Clear glass · dark text"
                } else {
                    "Smoked glass · light text"
                };
                vec![
                    hero(
                        match &self.custom_preview {
                            Some((_, thumbnail)) => thumbnail
                                .node(10.0)
                                .width_px(crate::gui::WALLPAPER_PREVIEW.0)
                                .height_px(crate::gui::WALLPAPER_PREVIEW.1),
                            None => wallpaper_preview(&c.wallpaper),
                        },
                        &name,
                        look,
                    ),
                    section(
                        vec![
                            stacked_row(
                                "Wallpapers",
                                Node::grid(
                                    Grid::fixed(if cx.is_compact() { 2 } else { 3 }, tiles)
                                        .with_gap(8.0),
                                ),
                            ),
                            action("Wallpaper file", "Browse…", Msg::WallpaperFile),
                        ],
                        "Gradient wallpapers are drawn at the screen resolution.",
                    ),
                ]
            }
            "display" => self.display_page(c, cx),
            "accessibility" => vec![
                group(vec![
                    choice("Text size", "text_size", &["Default", "Large", "Larger"]),
                    flag("Bold text", "bold_text", false),
                    flag("Increase contrast", "contrast", false),
                ]),
                section(
                    vec![
                        row(
                            "Reduce transparency",
                            switch(c.blur == 0, change("glass", c.blur == 0)),
                        ),
                        row(
                            "Reduce motion",
                            switch(!c.animations, change("motion", !c.animations)),
                        ),
                    ],
                    "Both also save energy.",
                ),
                group(vec![
                    choice(
                        "Pointer size",
                        "pointer_size",
                        &["Normal", "Large", "Extra large"],
                    ),
                    flag("Sticky keys", "sticky_keys", false),
                    shown("Screen reader", "Not installed"),
                ]),
            ],
            "battery" => self.battery_page(c),
            "storage" => vec![
                hero(
                    graphic(IconName::HardDrive),
                    "Storage",
                    "Category usage unavailable",
                ),
                group(
                    ["Apps", "Documents", "Pictures", "System"]
                        .into_iter()
                        .map(|label| shown(label, "—"))
                        .collect(),
                ),
                group(vec![
                    action("Trash", "Empty", Msg::Info("Empty the Trash from Lattice.")),
                    action(
                        "Temporary files",
                        "Clean",
                        Msg::Info("Automatic cleanup is unavailable."),
                    ),
                ]),
            ],
            "keyboard" => self.keyboard_page(c),
            "mouse" => self.mouse_page(c),
            "users" => vec![
                hero(
                    Node::avatar(Avatar::new(&self.name, 56.0)),
                    &self.name,
                    "Local account",
                ),
                group(vec![
                    action(
                        "Password",
                        "Change…",
                        Msg::Info("Password management is unavailable."),
                    ),
                    flag("Log in automatically", "auto_login", false),
                ]),
                group(vec![
                    flag("Guest user", "guest", false),
                    action(
                        "Other users",
                        "Add user…",
                        Msg::Info("Account creation is unavailable."),
                    ),
                ]),
            ],
            "privacy" => vec![
                group(vec![
                    self.choice(
                        "Screen lock",
                        "screen_lock",
                        p("screen_lock", "After 5 minutes"),
                        &[
                            "After 1 minute",
                            "After 5 minutes",
                            "After 15 minutes",
                            "Never",
                        ],
                    ),
                    flag("Require password after sleep", "password_after_sleep", true),
                    flag("Firewall", "firewall", true),
                    shown("Disk encryption", unavailable),
                ]),
                section(
                    vec![
                        flag("Location services", "location", false),
                        shown("Camera", "No permission records"),
                        shown("Microphone", "No permission records"),
                    ],
                    "Apps must ask before using location, the camera, or the microphone.",
                ),
                section(
                    vec![flag("Share diagnostics", "diagnostics", false)],
                    "Crystal currently sends no diagnostics.",
                ),
            ],
            "datetime" => self.datetime_page(c),
            "language" => vec![group(vec![
                choice(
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
                choice(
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
                            match p("region", "United Kingdom") {
                                "United States" => format!("1,234.56 · {m:02}/{d:02}/{y}"),
                                "Germany" => format!("1.234,56 · {d:02}.{m:02}.{y}"),
                                "France" => format!("1 234,56 · {d:02}/{m:02}/{y}"),
                                _ => format!("1,234.56 · {d:02}/{m:02}/{y}"),
                            }
                        },
                    ),
                ),
                flag("Check spelling", "spellcheck", true),
            ])],
            "defaults" => vec![group(vec![
                self.default_app("Terminal", "default_terminal", "Terminal", "crystal.onyx"),
                self.default_app("Files", "default_files", "Files", "crystal.lattice"),
                self.default_app(
                    "Text editor",
                    "default_editor",
                    "Text Editor",
                    "crystal.beryl",
                ),
                self.default_app("Web browser", "default_browser", "Web Browser", ""),
            ])],
            "updates" => vec![
                hero(
                    graphic(IconName::ArrowsRotate),
                    "Software Update",
                    "Update service unavailable",
                ),
                group(vec![
                    shown("Restart now", "No pending update"),
                    shown("Last checked", "Never"),
                ]),
                group(vec![
                    flag("Automatic updates", "automatic_updates", true),
                    flag("Download on metered connections", "metered_updates", false),
                ]),
            ],
            "about" => vec![
                hero(
                    Node::logo(Logo::new(56.0)),
                    "Crystal",
                    concat!("Version ", env!("CARGO_PKG_VERSION")),
                ),
                group(vec![
                    shown("System", std::env::consts::OS),
                    shown("Display", self.hardware.display()),
                    shown("Memory", "128 MB ceiling at 1080p"),
                    shown("Licence", "GPL-3.0-or-later"),
                    shown("Icons", "Font Awesome Free · CC BY 4.0"),
                ]),
                section(
                    vec![
                        shown("Compositor", "7 MB"),
                        shown("Shell", "5 MB"),
                        shown("Glyph cache", "2 MB"),
                        shown("Icon cache", "1 MB"),
                        shown("1080p scanout", "16.6 MB"),
                        shown("Refract", "12 MB"),
                    ],
                    "These are design targets. Window buffers are excluded from Refract’s budget.",
                ),
            ],
            _ => unreachable!("page keys are validated before navigation"),
        }
    }
}
