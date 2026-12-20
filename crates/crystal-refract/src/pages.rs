use crate::gui::{Msg, Page, Refract};
use crystal_ui::ViewCx;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Column, Grid, Row};
use crystal_ui::theme::Side;
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::{
    detail_row, device_glyph, footnote, gauge, group, hero, icon_row, row, select, stacked_row,
    swatches, value, wallpaper_preview, wallpaper_tile,
};
use crystal_ui::widgets::{Button, DiagramKind, Icon, IconButton, Logo, Slider, radio_cards};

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
pub(crate) fn small(label: &str, msg: Msg) -> Item {
    Node::button(Button::new(label).ghost().on_click(msg)).height_px(28.0)
}
pub(crate) fn action_sub(
    label: impl Into<String>,
    sub: impl Into<String>,
    title: &str,
    msg: Msg,
) -> Item {
    row(
        &label.into(),
        Node::row(
            Row::new(vec![
                value(sub),
                Node::button(Button::new(title).on_click(msg)),
            ])
            .with_gap(10.0)
            .with_align(crystal_ui::layout::Align::Center),
        ),
    )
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
        match self.page() {
            Page::Wifi => self.wifi_page(c),
            Page::Bluetooth => self.bluetooth_page(),
            Page::Network => self.network_page(c),
            Page::Notifications => {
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
                            {
                                let shown = match c.preference("lock_notifications", "count") {
                                    "previews" => "Previews",
                                    "off" => "Nothing",
                                    _ => "A count",
                                };
                                self.choices(
                                    "On the lock screen",
                                    "lock_notifications",
                                    shown,
                                    [
                                        ("count", "A count"),
                                        ("previews", "Previews"),
                                        ("off", "Nothing"),
                                    ]
                                    .into_iter(),
                                )
                            },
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
            Page::Sound => self.sound_page(c),
            Page::Appearance => {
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
            Page::Windows if cx.is_compact() => vec![section(
                vec![
                    shown("Window layout", "Full screen"),
                    shown("Workspaces", "Off on phones"),
                ],
                "Swipe up on the home bar to switch apps.",
            )],
            Page::Windows => {
                let layout = p("window_layout", "Tiling");
                let corner_labels: Vec<&'static str> = crystal_config::HOT_CORNER_ACTIONS
                    .iter()
                    .map(|a| a.label())
                    .collect();
                let mut rule_rows: Vec<Item> = c
                    .window_rules
                    .iter()
                    .enumerate()
                    .map(|(index, rule)| {
                        let matcher = match (rule.app_id.is_empty(), rule.tag.is_empty()) {
                            (false, false) => format!("{} ({})", rule.app_id, rule.tag),
                            (false, true) => rule.app_id.clone(),
                            (true, false) => format!("tag: {}", rule.tag),
                            (true, true) => "Any window".into(),
                        };
                        action_sub(
                            matcher,
                            rule.summary(),
                            "Remove",
                            Msg::RemoveWindowRule(index),
                        )
                    })
                    .collect();
                if rule_rows.is_empty() {
                    rule_rows.push(shown("No window rules", "Matches app ID or toplevel tag"));
                }
                rule_rows.push(action("Add window rule", "Add…", Msg::AddWindowRule));
                #[allow(unused_mut)]
                let mut items = vec![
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
                        "Tiling places windows side by side. Floating lets you move, quarter-snap, and hover Maximize for snap layouts.",
                    ),
                    group(vec![
                        shown("Workspaces", "1–9"),
                        shown("Gaps between tiled windows", "10 px"),
                        shown("Snap to screen edges", "Halves, quarters, and snap layouts"),
                        self.toggle_row(
                            "Restore windows after logout",
                            "session_restore",
                            c.session_restore,
                        ),
                        self.toggle_row(
                            "Snap desktop icons to grid",
                            "desktop_snap",
                            c.desktop_snap_to_grid,
                        ),
                    ]),
                    section(
                        vec![
                            self.choice(
                                "Top-left corner",
                                "hot_corner_tl",
                                c.hot_corners.top_left.label(),
                                &corner_labels,
                            ),
                            self.choice(
                                "Top-right corner",
                                "hot_corner_tr",
                                c.hot_corners.top_right.label(),
                                &corner_labels,
                            ),
                            self.choice(
                                "Bottom-left corner",
                                "hot_corner_bl",
                                c.hot_corners.bottom_left.label(),
                                &corner_labels,
                            ),
                            self.choice(
                                "Bottom-right corner",
                                "hot_corner_br",
                                c.hot_corners.bottom_right.label(),
                                &corner_labels,
                            ),
                        ],
                        "Move the pointer into a screen corner to trigger its action.",
                    ),
                    section(
                        rule_rows,
                        "Rules match an app ID or xdg_toplevel_tag_v1 tag when a window opens.",
                    ),
                ];
                // X11 is Linux's legacy; LunaOS has no XWayland to switch.
                #[cfg(target_os = "linux")]
                items.insert(
                    items.len() - 1,
                    section(
                        vec![flag("X11 apps", "xwayland", true)],
                        "Older X11 apps and games, such as Steam, run through XWayland, which starts only when one opens. Needs the xwayland-satellite package. Applies at next sign-in.",
                    ),
                );
                items
            }
            Page::Wallpaper => {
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
            Page::Display => self.display_page(c, cx),
            Page::Accessibility => vec![
                group(vec![
                    choice("Text size", "text_size", &["Default", "Large", "Larger"]),
                    flag("Bold text", "bold_text", false),
                    flag("Increase contrast", "contrast", false),
                ]),
                section(
                    vec![
                        choice("Magnifier", "magnifier", &crystal_config::MAGNIFIER_CHOICES),
                        self.choice(
                            "Magnification",
                            "magnification",
                            c.preference("magnification", "2×"),
                            &crystal_config::MAGNIFICATION_CHOICES,
                        ),
                        choice(
                            "Colour filter",
                            "color_filter",
                            &crystal_config::COLOR_FILTER_CHOICES,
                        ),
                    ],
                    "Full screen zooms around the pointer; the lens enlarges what is under it. Super+= and Super+- zoom in and out at any time. Screenshots and recordings show neither the magnifier nor the filter.",
                ),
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
                    flag("Flash the screen for alerts", "visual_bell", false),
                ]),
                section(
                    vec![
                        row(
                            "Screen reader",
                            self.switch(
                                "screen_reader",
                                c.accessibility.screen_reader,
                                change("screen_reader", !c.accessibility.screen_reader),
                            ),
                        ),
                        choice(
                            "Speaking rate",
                            "reader_rate",
                            &crystal_config::READER_RATE_CHOICES,
                        ),
                        choice(
                            "Voice",
                            "reader_voice",
                            &crystal_config::READER_VOICE_CHOICES,
                        ),
                        choice(
                            "Typing echo",
                            "reader_echo",
                            &crystal_config::READER_ECHO_CHOICES,
                        ),
                    ],
                    "Super+Ctrl+Enter turns it on or off anywhere. While it runs, hold Super+Alt: arrows move and repeat, Enter activates, Space focuses, H finds headings, W says where you are, Page Up and Page Down read other windows, and Escape stops speech. Rate, voice, and typing echo apply at once. It speaks through speech-dispatcher, or espeak-ng when that is missing, and reads the lock screen too.",
                ),
                section(
                    vec![
                        flag("Sticky keys", "sticky_keys", false),
                        choice("Slow keys", "slow_keys", &crystal_config::KEY_DELAY_CHOICES),
                        choice(
                            "Bounce keys",
                            "bounce_keys",
                            &crystal_config::KEY_DELAY_CHOICES,
                        ),
                    ],
                    "Sticky keys: tap Shift, Ctrl, Alt, or Super to hold it for the next key or click; tap Shift, Ctrl, or left Alt twice to lock it. Slow keys: hold a key this long for it to count. Bounce keys: ignore a key pressed again this soon.",
                ),
                section(
                    vec![
                        flag("Mouse keys", "mouse_keys", false),
                        choice(
                            "Click by resting the pointer",
                            "dwell_click",
                            &crystal_config::DWELL_CHOICES,
                        ),
                    ],
                    "Mouse keys use the number pad while Num Lock is off: 5 clicks, + double-clicks, 0 holds, . lets go, and /, *, and - choose the left, middle, or right button. The keyboard and mouse aids apply when Crystal runs on its own VT; a nested session follows its host.",
                ),
            ],
            Page::Battery => self.battery_page(c),
            Page::Storage => self.storage_page(),
            Page::Keyboard => self.keyboard_page(c),
            Page::Mouse => self.mouse_page(c),
            Page::Printers => self.printers_page(),
            Page::Users => self.users_page(),
            Page::Privacy => self.privacy_page(),
            Page::DateTime => self.datetime_page(c),
            Page::Language => vec![group(vec![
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
            Page::Defaults => {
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
            Page::Updates => self.updates_page(c),
            Page::About => self.about_page(c),
        }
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
            Node::row(
                Row::new(vec![
                    Node::button(
                        Button::new(refresh_label)
                            .disabled(self.hardware.about_loading())
                            .on_click(Msg::RefreshAbout),
                    ),
                    Node::button(Button::new(copy_label).on_click(Msg::CopySystemInfo)),
                ])
                .with_gap(6.0),
            ),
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
