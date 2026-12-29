//! Quick Settings (`plan/tray_widgets_design_spec.md`): four toggle tiles
//! (six with a VPN and the hotspot),
//! brightness and volume sliders, the Tiling/Floating radio cards (not on
//! phones), and the battery line with settings and power buttons. The
//! toggles and sliders share state with Refract through crystal-config.

use crate::{Layout, Msg, SHADOW_BOTTOM, SHADOW_SIDE, SHADOW_TOP, Shell, Toggle};
use crystal_renderer::Theme;
use crystal_ui::dbus::nm::LinkState;
use crystal_ui::geom::Insets;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Grid, Justify, Row, Scroll};
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    DiagramKind, Icon, IconButton, Label, Slider, popover_shimmer, radio_cards, slider_row,
    toggle_tile,
};

/// VPN and Hotspot tiles, shown once a profile exists (Refract ›
/// Network makes them).
fn connection_tiles(shell: &Shell) -> Vec<Node<Msg>> {
    let Some(radios) = &shell.radios else {
        return Vec::new();
    };
    let mut tiles = Vec::new();
    let preferred = shell.config.current().preference("vpn", "");
    if let Some(vpn) = radios.vpn(preferred) {
        let failure = radios
            .wifi
            .vpn_failure
            .as_ref()
            .filter(|failure| failure.path == vpn.path);
        let state = match (vpn.state, failure) {
            (LinkState::On, _) => vpn.id.clone(),
            (LinkState::Connecting, _) => "Connecting…".into(),
            (LinkState::Off, Some(failure)) if failure.needs_sign_in => {
                "Sign in from Settings".into()
            }
            (LinkState::Off, Some(_)) => "Could not connect".into(),
            (LinkState::Off, None) => "Off".into(),
        };
        tiles.push(toggle_tile(
            IconName::ShieldHalved,
            "VPN",
            &state,
            vpn.state != LinkState::Off,
            Msg::Toggle(Toggle::Vpn),
        ));
    }
    if let Some(hotspot) = radios.hotspot() {
        let state = match hotspot.state {
            LinkState::On => hotspot.ssid.as_str(),
            LinkState::Connecting => "Starting…",
            LinkState::Off => radios.wifi.hotspot_blocker().map_or(
                if radios.wifi.hotspot_error.is_some() {
                    "Could not start"
                } else {
                    "Off"
                },
                |blocker| blocker.short(),
            ),
        };
        tiles.push(toggle_tile(
            IconName::ShareNodes,
            "Hotspot",
            state,
            hotspot.state != LinkState::Off,
            Msg::Toggle(Toggle::Hotspot),
        ));
    }
    tiles
}

/// The tallest the panel's content may be: the screen above the taskbar
/// (or under the phone's status strip), less the panel's padding, its top
/// shadow margin (the bottom one overlaps the taskbar's reserve), and a gap
/// at the far edge.
fn max_content_height(shell: &Shell, padding: f32) -> f32 {
    const EDGE_GAP: f32 = 8.0;
    let reserve = if shell.compact() {
        crate::notify::COMPACT_CENTRE_TOP as u32 + Theme::PHONE_TASKBAR_RESERVE
    } else {
        Theme::TASKBAR_RESERVE
    };
    let available = shell.output.1.saturating_sub(reserve) as f32;
    (available - padding * 2.0 - EDGE_GAP - SHADOW_TOP as f32).max(160.0)
}

pub fn view(shell: &Shell) -> Node<Msg> {
    let quick = shell.quick();
    let wifi_on = shell.wifi_on();
    let bluetooth_on = shell.bluetooth_on();
    let wifi_state = if !wifi_on {
        "Off".to_owned()
    } else {
        shell
            .status
            .network
            .clone()
            .unwrap_or_else(|| "Not connected".into())
    };
    let on_off = |on: bool| if on { "On" } else { "Off" };
    let mut tiles = vec![
        toggle_tile(
            IconName::Wifi,
            "Wi-Fi",
            &wifi_state,
            wifi_on,
            Msg::Toggle(Toggle::Wifi),
        ),
        toggle_tile(
            IconName::Bluetooth,
            "Bluetooth",
            bluetooth_on.map_or("Unavailable", on_off),
            bluetooth_on == Some(true),
            Msg::Toggle(Toggle::Bluetooth),
        ),
        toggle_tile(
            IconName::Moon,
            "Do not disturb",
            if quick.do_not_disturb {
                "Banners muted"
            } else {
                "Off"
            },
            quick.do_not_disturb,
            Msg::Toggle(Toggle::DoNotDisturb),
        ),
        toggle_tile(
            IconName::Leaf,
            "Power saver",
            if quick.power_saver {
                "No blur or motion"
            } else {
                "Off"
            },
            quick.power_saver,
            Msg::Toggle(Toggle::PowerSaver),
        ),
    ];
    tiles.extend(connection_tiles(shell));
    let tiles = Node::grid(Grid::fixed(2, tiles).with_gap(8.0));
    let min = f32::from(crystal_config::MIN_BRIGHTNESS);
    let brightness = slider_row(
        IconName::Sun,
        "Brightness",
        Slider::new((f32::from(shell.brightness()) - min) / (100.0 - min))
            .on_change(Msg::Brightness)
            .on_release(Msg::BrightnessDone)
            .disabled(shell.status.brightness.is_none()),
    );
    let volume_icon = if shell.status.muted() || shell.volume() == 0 {
        IconName::VolumeXmark
    } else {
        IconName::VolumeHigh
    };
    let volume = slider_row(
        volume_icon,
        "Volume",
        Slider::new(f32::from(shell.volume()) / 100.0)
            .on_change(Msg::Volume)
            .on_release(Msg::VolumeDone)
            .disabled(shell.status.sink.is_none()),
    );
    let mut children = vec![tiles, brightness, volume];
    if let Some(card) = shell.media_card() {
        children.push(card);
    }
    let batteries = shell.device_batteries();
    if !batteries.is_empty() {
        let rows = batteries
            .into_iter()
            .map(|(kind, name, percent)| {
                let icon = match kind {
                    "Headphones" | "Speaker" => IconName::Headphones,
                    "Keyboard" => IconName::Keyboard,
                    "Mouse" => IconName::ComputerMouse,
                    _ => IconName::Bluetooth,
                };
                let tone = if percent <= 15 {
                    ColorToken::Error
                } else {
                    ColorToken::Text2
                };
                let caption = || TextStyle::small().with_tabular(true);
                Row::new(vec![
                    Row::new(vec![
                        Node::icon(
                            Icon::new(icon)
                                .with_size(14.0)
                                .with_box_size(16.0)
                                .with_color(ColorToken::Text2),
                        ),
                        Node::label(
                            Label::new(name)
                                .with_style(caption().with_ellipsis(true))
                                .secondary(),
                        ),
                    ])
                    .with_gap(6.0)
                    .with_align(Align::Center)
                    .node(),
                    Node::label(
                        Label::new(format!("{percent}%"))
                            .with_style(caption())
                            .with_color(tone),
                    ),
                ])
                .with_align(Align::Center)
                .with_justify(Justify::SpaceBetween)
                .node()
                .fill_width()
            })
            .collect();
        children.push(Column::new(rows).with_gap(6.0).node());
    }
    if !shell.compact() {
        children.push(Node::label(
            Label::new("Window layout")
                .with_style(TextStyle::small().with_weight(FontWeight::Semibold))
                .secondary(),
        ));
        children.push(radio_cards(vec![
            (
                DiagramKind::Tiling,
                "Tiling",
                shell.layout == Layout::Tiling,
                Msg::Layout(Layout::Tiling),
            ),
            (
                DiagramKind::Floating,
                "Floating",
                shell.layout == Layout::Floating,
                Msg::Layout(Layout::Floating),
            ),
        ]));
    }
    let battery = match (shell.status.battery, shell.status.battery_line()) {
        (Some(battery), Some(line)) => {
            let (icon, tone) = crate::taskbar::battery_icon_for(battery, quick.power_saver);
            let icon_color = if tone == ColorToken::Text {
                ColorToken::Text2
            } else {
                tone
            };
            Row::new(vec![
                Node::icon(
                    Icon::new(icon)
                        .with_size(14.0)
                        .with_box_size(16.0)
                        .with_color(icon_color),
                ),
                Node::label(
                    Label::new(line)
                        .with_style(TextStyle::small().with_tabular(true).with_ellipsis(true))
                        .secondary(),
                )
                .grow(1.0),
            ])
            .with_gap(6.0)
            .with_align(Align::Center)
            .node()
            .grow(1.0)
        }
        _ => Node::row(Vec::new()).grow(1.0),
    };
    children.push(
        Row::new(vec![
            battery,
            Node::row(vec![
                Node::icon_button(
                    IconButton::new(IconName::Gear, "Open Refract settings")
                        .with_icon_size(14.0)
                        .on_click(Msg::OpenSettings),
                ),
                Node::icon_button(
                    IconButton::new(IconName::PowerOff, "Power options")
                        .with_icon_size(14.0)
                        .on_click(Msg::QuickPower),
                ),
            ]),
        ])
        .with_align(Align::Center)
        .with_justify(Justify::SpaceBetween)
        .node()
        .fill_width(),
    );
    // Large text can make the panel taller than the screen; tighten spacing
    // slightly so everything fits on 720p, and scroll if it still overflows.
    let large = crystal_ui::text::view_text_scale() > crystal_ui::widgets::LARGE_TEXT_SCALE;
    let gap = if large { 10.0 } else { 14.0 };
    let padding = if large { 12.0 } else { 16.0 };
    let mut content = Node::scroll(Scroll::vertical(
        Column::new(children).with_gap(gap).node().fill_width(),
    ))
    .fill_width();
    content.layout.max_height = Some(max_content_height(shell, padding));
    Column::new(vec![
        popover_shimmer(content, padding, shell.popover_shimmer(crate::Panel::Quick)).fill_width(),
    ])
    .with_padding(Insets::new(
        SHADOW_TOP as f32,
        SHADOW_SIDE as f32,
        SHADOW_BOTTOM as f32,
        SHADOW_SIDE as f32,
    ))
    .node()
}
