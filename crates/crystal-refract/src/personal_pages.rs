//! Pages that personalise the desktop: Notifications, Appearance,
//! Windows & Workspaces, Wallpaper, and Accessibility.
use crate::gui::{Msg, Refract};
use crate::pages::{
    Item, action, action_sub, change, section, shown, wall_name, wallpaper_short_label,
};
use crystal_config::{Config, WallpaperRule, WallpaperWindow};
use crystal_ui::ViewCx;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Column, Grid, Row};
use crystal_ui::theme::Side;
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::{
    detail_row, device_glyph, gauge, group, hero, icon_row, row, select, stacked_row, swatches,
    value, wallpaper_preview, wallpaper_tile,
};
use crystal_ui::widgets::{Button, DiagramKind, IconButton, radio_cards};

/// Apps listed on one page of notification switches.
const APPS_PER_PAGE: usize = 24;

/// A row per window rule with its Remove button, then Add.
fn window_rule_rows(c: &Config) -> Vec<Item> {
    let mut rows: Vec<Item> = c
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
    if rows.is_empty() {
        rows.push(shown("No window rules", "Matches app ID or toplevel tag"));
    }
    rows.push(action("Add window rule", "Add…", Msg::AddWindowRule));
    rows
}

impl Refract {
    /// Do not disturb, the lock screen, banners, and a switch per app.
    pub(crate) fn notifications_page(&self, c: &Config) -> Vec<Item> {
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
                Row::new(vec![Node::button(back), Node::button(more)])
                    .with_gap(6.0)
                    .node(),
            ));
        }
        vec![
            section(
                vec![
                    self.toggle_row("Do not disturb", "dnd", c.quick.do_not_disturb),
                    self.flag(c, "Turn on automatically", "dnd_schedule", false),
                    self.pref_choice(
                        c,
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

    /// The adaptive look, accent colour, glass, and motion.
    pub(crate) fn appearance_page(&self, c: &Config, cx: &ViewCx<'_, Msg>) -> Vec<Item> {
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
                        Column::new(vec![
                            gauge(luma),
                            value(format!("{:.0}% · {look}", luma * 100.0)),
                        ])
                        .with_gap(6.0)
                        .node(),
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

    /// Window layout, hot corners, window rules, and X11 apps; phones only
    /// show their fixed layout.
    pub(crate) fn windows_page(&self, c: &Config, cx: &ViewCx<'_, Msg>) -> Vec<Item> {
        if cx.is_compact() {
            return vec![section(
                vec![
                    shown("Window layout", "Full screen"),
                    shown("Workspaces", "Off on phones"),
                ],
                "Swipe up on the home bar to switch apps.",
            )];
        }
        let layout = c.preference("window_layout", "Tiling");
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
                self.toggle_row("Jelly windows", "jelly_windows", c.jelly_windows),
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
            self.hot_corners_section(c),
            section(
                window_rule_rows(c),
                "Rules match an app ID or xdg_toplevel_tag_v1 tag when a window opens.",
            ),
        ];
        // X11 is Linux's legacy; LunaOS has no XWayland to switch.
        #[cfg(target_os = "linux")]
        items.insert(
            items.len() - 1,
            section(
                vec![self.flag(c, "X11 apps", "xwayland", true)],
                "Older X11 apps and games, such as Steam, run through XWayland, which starts only when one opens. Needs the xwayland-satellite package. Applies at next sign-in.",
            ),
        );
        items
    }

    /// A dropdown per screen corner choosing its action.
    fn hot_corners_section(&self, c: &Config) -> Item {
        let labels: Vec<&'static str> = crystal_config::HOT_CORNER_ACTIONS
            .iter()
            .map(|a| a.label())
            .collect();
        let corners = &c.hot_corners;
        section(
            [
                ("Top-left corner", "hot_corner_tl", corners.top_left),
                ("Top-right corner", "hot_corner_tr", corners.top_right),
                ("Bottom-left corner", "hot_corner_bl", corners.bottom_left),
                ("Bottom-right corner", "hot_corner_br", corners.bottom_right),
            ]
            .into_iter()
            .map(|(label, key, action)| self.choice(label, key, action.label(), &labels))
            .collect(),
            "Move the pointer into a screen corner to trigger its action.",
        )
    }

    /// The wallpaper preview, presets, and the wallpaper schedule.
    pub(crate) fn wallpaper_page(&self, c: &Config, cx: &ViewCx<'_, Msg>) -> Vec<Item> {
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
            schedule_rows.push(self.schedule_rule_row(index, rule, active_index == Some(index)));
        }
        if c.wallpaper_schedule.rules.len() < crystal_config::MAX_WALLPAPER_RULES {
            schedule_rows.push(self.add_schedule_preset_row());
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
                            Grid::fixed(if cx.is_compact() { 2 } else { 3 }, tiles).with_gap(8.0),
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

    /// One wallpaper schedule rule, with its span dropdown open when chosen.
    fn schedule_rule_row(&self, index: usize, rule: &WallpaperRule, is_active: bool) -> Item {
        let icon = match rule.when {
            WallpaperWindow::Season(_) => IconName::Leaf,
            WallpaperWindow::Holiday { .. } => IconName::Star,
            WallpaperWindow::DateRange { .. } => IconName::Sun,
            WallpaperWindow::TimeRange { .. } => IconName::Clock,
        };
        let wallpaper_label = wallpaper_short_label(&rule.wallpaper);
        let subtitle = if is_active {
            format!("{} · {wallpaper_label} · Active", rule.when.summary())
        } else {
            format!("{} · {wallpaper_label}", rule.when.summary())
        };
        let mut trailing = Vec::new();
        if let WallpaperWindow::Holiday { span, .. } = rule.when {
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
        let WallpaperWindow::Holiday { holiday, .. } = rule.when else {
            return rule_row;
        };
        if self.selected_rule_span != Some(index) {
            return rule_row;
        }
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
        self.open_dropdown(rule_row, span_buttons)
    }

    /// The dropdown that adds a holiday or season rule.
    fn add_schedule_preset_row(&self) -> Item {
        let field = row(
            "Add holiday or season",
            select("Choose…", Msg::Select("add_schedule_preset")),
        );
        if self.selected != Some("add_schedule_preset") {
            return field;
        }
        let preset = |label: String, when: WallpaperWindow| {
            Node::button(Button::new(label).on_click(Msg::AddSchedulePreset(when))).fill_width()
        };
        let holidays = crystal_config::HOLIDAYS.into_iter().map(|holiday| {
            preset(
                format!("{} ({})", holiday.label(), holiday.summary()),
                WallpaperWindow::Holiday {
                    holiday,
                    span: crystal_config::HolidaySpan::default(),
                },
            )
        });
        let seasons = crystal_config::SEASONS.into_iter().map(|season| {
            preset(
                format!("{} ({})", season.label(), season.summary()),
                WallpaperWindow::Season(season),
            )
        });
        self.open_dropdown(field, holidays.chain(seasons).collect())
    }

    /// Vision, motion, the screen reader, and keyboard and mouse aids.
    pub(crate) fn accessibility_page(&self, c: &Config) -> Vec<Item> {
        vec![
            group(vec![
                self.pref_choice(
                    c,
                    "Text size",
                    "text_size",
                    &crystal_config::TEXT_SIZE_CHOICES,
                ),
                self.flag(c, "Bold text", "bold_text", false),
                self.flag(c, "Increase contrast", "contrast", false),
            ]),
            section(
                vec![
                    self.pref_choice(
                        c,
                        "Magnifier",
                        "magnifier",
                        &crystal_config::MAGNIFIER_CHOICES,
                    ),
                    self.choice(
                        "Magnification",
                        "magnification",
                        c.preference("magnification", "2×"),
                        &crystal_config::MAGNIFICATION_CHOICES,
                    ),
                    self.pref_choice(
                        c,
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
                self.pref_choice(
                    c,
                    "Pointer size",
                    "pointer_size",
                    &["Normal", "Large", "Extra large"],
                ),
                self.flag(c, "Flash the screen for alerts", "visual_bell", false),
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
                    self.pref_choice(
                        c,
                        "Speaking rate",
                        "reader_rate",
                        &crystal_config::READER_RATE_CHOICES,
                    ),
                    self.pref_choice(
                        c,
                        "Voice",
                        "reader_voice",
                        &crystal_config::READER_VOICE_CHOICES,
                    ),
                    self.pref_choice(
                        c,
                        "Typing echo",
                        "reader_echo",
                        &crystal_config::READER_ECHO_CHOICES,
                    ),
                    self.flag(c, "Speak hints", "reader_hints", true),
                ],
                "Super+Ctrl+Enter turns it on or off anywhere. While it runs, hold Super+Alt: arrows move and repeat, Enter activates, Space focuses, H finds headings, W says where you are, Page Up and Page Down read other windows, I opens the item chooser, C draws the screen curtain, and Escape stops speech. Add Shift: Left and Right turn the rotor (headings, links, form fields, controls, lists, windows, lines, words, characters), Up and Down move by it. A ring shows the item being read. On a touchscreen, touch to hear what is under your finger, double-tap to activate, swipe left or right to move, swipe up or down to move by the rotor, turn two fingers to turn it, tap two fingers to stop speech, swipe two fingers up or down to read all, swipe three fingers to change window, and triple-tap three fingers for the screen curtain. Rate, voice, typing echo, and hints apply at once. It speaks through speech-dispatcher, or espeak-ng when that is missing, and reads the lock screen too.",
            ),
            section(
                vec![
                    row(
                        "Let AI assistants ask for access",
                        self.switch(
                            "assistant",
                            c.assistant.enabled,
                            change("assistant", !c.assistant.enabled),
                        ),
                    ),
                    row(
                        "Let them control apps",
                        self.switch(
                            "assistant_act",
                            c.assistant.act,
                            change("assistant_act", !c.assistant.act),
                        ),
                    ),
                ],
                "The AI connection lets an assistant read and use your apps and desktop through the same tree the screen reader uses, never screenshots, and type, click, and scroll in apps that show no tree. It can fill in password fields but never read them, and never sees the lock screen, sign-in and permission prompts, or private windows. An assistant connects by running crystal-agent as its MCP server. Each session asks you first; your answer lasts only that session. While one reads windows, an eye shows in the taskbar: select it to end the session.",
            ),
            section(
                vec![
                    self.flag(c, "Sticky keys", "sticky_keys", false),
                    self.pref_choice(
                        c,
                        "Slow keys",
                        "slow_keys",
                        &crystal_config::KEY_DELAY_CHOICES,
                    ),
                    self.pref_choice(
                        c,
                        "Bounce keys",
                        "bounce_keys",
                        &crystal_config::KEY_DELAY_CHOICES,
                    ),
                ],
                "Sticky keys: tap Shift, Ctrl, Alt, or Super to hold it for the next key or click; tap Shift, Ctrl, or left Alt twice to lock it. Slow keys: hold a key this long for it to count. Bounce keys: ignore a key pressed again this soon.",
            ),
            section(
                vec![
                    self.flag(c, "Mouse keys", "mouse_keys", false),
                    self.pref_choice(
                        c,
                        "Click by resting the pointer",
                        "dwell_click",
                        &crystal_config::DWELL_CHOICES,
                    ),
                ],
                "Mouse keys use the number pad while Num Lock is off: 5 clicks, + double-clicks, 0 holds, . lets go, and /, *, and - choose the left, middle, or right button. The keyboard and mouse aids apply when Crystal runs on its own VT; a nested session follows its host.",
            ),
        ]
    }
}
