use crate::gui::{Msg, Refract};
use crystal_ui::ViewCx;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Column, Grid, Row};
use crystal_ui::theme::Side;
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::*;
use crystal_ui::widgets::{
    Avatar, Button, DiagramKind, Icon, IconButton, Logo, Slider, radio_cards,
};

pub(crate) type Item = Node<Msg>;
const APPS_PER_PAGE: usize = 24;

pub(crate) fn shown(label: &str, text: impl Into<String>) -> Item {
    row(label, value(text))
}
pub(crate) fn change(key: &'static str, on: bool) -> Msg {
    Msg::Set(key, if on { "on" } else { "off" }.into())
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

fn wallpaper_short_label(configured: &str) -> String {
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
        Node::column(Column::new(vec![
            field,
            Node::column(Column::new(buttons).with_gap(4.0)).padding(self.dropdown_insets()),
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
            self.toggle_row(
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
                        let switch_key = format!("allow:{}", app.id);
                        icon_row(
                            &app.name,
                            icon,
                            color,
                            self.switch(&switch_key, on, Msg::Allow(app.id.clone(), !on)),
                        )
                    })
                    .collect();
                let on = c.notifications.allowed("system");
                apps.push(icon_row(
                    "System",
                    IconName::Bell,
                    crystal_ui::theme::ColorToken::Accent,
                    self.switch("allow:system", on, Msg::Allow("system".into(), !on)),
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
                            self.toggle_row("Do not disturb", "dnd", c.quick.do_not_disturb),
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
                            self.toggle_row("Frosted glass", "glass", c.blur != 0),
                            self.toggle_row("Motion", "motion", c.animations),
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
                        self.toggle_row(
                            "Snap desktop icons to grid",
                            "desktop_snap",
                            c.desktop_snap_to_grid,
                        ),
                    ]),
                ]
            }
            "wallpaper" => {
                let now = self.hardware.time();
                let active_rule = c.active_wallpaper_rule(now);
                let active_wallpaper = c.effective_wallpaper(now);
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
                let name = if let Some((_, rule)) = active_rule {
                    format!("{} · Scheduled", rule.name)
                } else {
                    c.wallpaper_preset()
                        .map_or_else(|| "Custom wallpaper".into(), wall_name)
                };
                let look = if cx.tokens().side == Side::Bright {
                    "Clear glass · dark text"
                } else {
                    "Smoked glass · light text"
                };

                let mut schedule_rows = vec![self.toggle_row(
                    "Scheduled wallpapers",
                    "wallpaper_schedule",
                    c.wallpaper_schedule.enabled,
                )];
                let active_index = active_rule.map(|(index, _)| index);
                for (index, rule) in c.wallpaper_schedule.rules.iter().enumerate() {
                    let is_active = active_index == Some(index);
                    let icon = match rule.when {
                        crystal_config::WallpaperWindow::Season(_) => IconName::Leaf,
                        crystal_config::WallpaperWindow::Holiday { .. } => IconName::Star,
                        crystal_config::WallpaperWindow::DateRange { .. } => IconName::Sun,
                        crystal_config::WallpaperWindow::TimeRange { .. } => IconName::Clock,
                    };
                    let wallpaper_label = wallpaper_short_label(&rule.wallpaper);
                    let subtitle = if is_active {
                        format!("{} · {wallpaper_label} · Active", rule.when.summary())
                    } else {
                        format!("{} · {wallpaper_label}", rule.when.summary())
                    };
                    let mut trailing = Vec::new();
                    if let crystal_config::WallpaperWindow::Holiday { span, .. } = rule.when {
                        trailing.push(select(span.label(), Msg::SelectRuleSpan(index)));
                    }
                    let rule_key = format!("rule:{index}");
                    trailing.extend([
                        Node::button(Button::new("Browse…").on_click(Msg::RuleWallpaper(index))),
                        self.switch(&rule_key, rule.enabled, Msg::ToggleRule(index)),
                        Node::icon_button(
                            IconButton::new(IconName::TrashCan, "Remove")
                                .with_size(28.0)
                                .on_click(Msg::RemoveRule(index)),
                        ),
                    ]);
                    let rule_row = detail_row(
                        device_glyph(icon, is_active),
                        &rule.name,
                        &subtitle,
                        trailing,
                        None,
                    );
                    if let crystal_config::WallpaperWindow::Holiday { holiday, .. } = rule.when
                        && self.selected_rule_span == Some(index)
                    {
                        let span_buttons = crystal_config::HOLIDAY_SPANS
                            .into_iter()
                            .map(|option| {
                                Node::button(
                                    Button::new(format!(
                                        "{} ({})",
                                        option.label(),
                                        holiday.summary_for_span(option)
                                    ))
                                    .on_click(Msg::SetRuleSpan(index, option)),
                                )
                                .fill_width()
                            })
                            .collect();
                        schedule_rows.push(
                            Node::column(Column::new(vec![
                                rule_row,
                                Node::column(Column::new(span_buttons).with_gap(4.0))
                                    .padding(self.dropdown_insets()),
                            ]))
                            .fill_width(),
                        );
                    } else {
                        schedule_rows.push(rule_row);
                    }
                }
                if c.wallpaper_schedule.rules.len() < crystal_config::MAX_WALLPAPER_RULES {
                    let add_preset_row = row(
                        "Add holiday or season",
                        select("Choose…", Msg::Select("add_schedule_preset")),
                    );
                    if self.selected == Some("add_schedule_preset") {
                        let mut preset_buttons = Vec::new();
                        for holiday in crystal_config::HOLIDAYS {
                            preset_buttons.push(
                                Node::button(
                                    Button::new(format!(
                                        "{} ({})",
                                        holiday.label(),
                                        holiday.summary()
                                    ))
                                    .on_click(
                                        Msg::AddSchedulePreset(
                                            crystal_config::WallpaperWindow::Holiday {
                                                holiday,
                                                span: crystal_config::HolidaySpan::default(),
                                            },
                                        ),
                                    ),
                                )
                                .fill_width(),
                            );
                        }
                        for season in crystal_config::SEASONS {
                            preset_buttons.push(
                                Node::button(
                                    Button::new(format!(
                                        "{} ({})",
                                        season.label(),
                                        season.summary()
                                    ))
                                    .on_click(
                                        Msg::AddSchedulePreset(
                                            crystal_config::WallpaperWindow::Season(season),
                                        ),
                                    ),
                                )
                                .fill_width(),
                            );
                        }
                        schedule_rows.push(
                            Node::column(Column::new(vec![
                                add_preset_row,
                                Node::column(Column::new(preset_buttons).with_gap(4.0))
                                    .padding(self.dropdown_insets()),
                            ]))
                            .fill_width(),
                        );
                    } else {
                        schedule_rows.push(add_preset_row);
                    }
                    schedule_rows.push(action("Custom date range", "Add…", Msg::AddDateRule));
                    schedule_rows.push(action("Custom time of day", "Add…", Msg::AddTimeRule));
                }
                schedule_rows.push(action(
                    "Match Pictures folder",
                    "Auto-fill",
                    Msg::AutoMatchWallpapers,
                ));

                vec![
                    hero(
                        match &self.custom_preview {
                            Some((path, thumbnail)) if path == active_wallpaper => thumbnail
                                .node(10.0)
                                .width_px(crate::gui::WALLPAPER_PREVIEW.0)
                                .height_px(crate::gui::WALLPAPER_PREVIEW.1),
                            _ => wallpaper_preview(active_wallpaper),
                        },
                        &name,
                        look,
                    ),
                    section(
                        vec![
                            stacked_row(
                                "Default wallpaper",
                                Node::grid(
                                    Grid::fixed(if cx.is_compact() { 2 } else { 3 }, tiles)
                                        .with_gap(8.0),
                                ),
                            ),
                            action("Wallpaper file", "Browse…", Msg::WallpaperFile),
                        ],
                        "Gradient wallpapers are drawn at the screen resolution.",
                    ),
                    section(
                        schedule_rows,
                        "Holidays and custom dates override seasons; time-of-day rules take priority over dates. Checked on the shell’s minute clock with no extra wakeups.",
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
                            self.switch("reduce_glass", c.blur == 0, change("glass", c.blur == 0)),
                        ),
                        row(
                            "Reduce motion",
                            self.switch(
                                "reduce_motion",
                                !c.animations,
                                change("motion", !c.animations),
                            ),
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
            "storage" => self.storage_page(),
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
            "updates" => self.updates_page(c),
            "about" => vec![
                hero(
                    Node::logo(Logo::new(56.0)),
                    "Crystal",
                    concat!("Version ", env!("CARGO_PKG_VERSION")),
                ),
                group(vec![
                    shown("System", system_name(std::env::consts::OS)),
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

/// The operating system's display name (`std::env::consts::OS` is a
/// lowercase target name such as `linux`).
fn system_name(os: &str) -> &str {
    match os {
        "linux" => "Linux",
        os if os.contains("luna") => "LunaOS",
        os => os,
    }
}
