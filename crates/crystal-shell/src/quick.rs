//! Quick Settings (`plan/tray_widgets_design_spec.md`): four toggle tiles,
//! brightness and volume sliders, the Tiling/Floating radio cards (not on
//! phones), and the battery line with settings and power buttons. The
//! toggles and sliders share state with Refract through crystal-config.

use crate::{
    LAYOUT_FLOATING, LAYOUT_TILING, Msg, SHADOW_BOTTOM, SHADOW_SIDE, SHADOW_TOP, Shell, Toggle,
};
use crystal_ui::geom::Insets;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Column, Grid, Justify, Row};
use crystal_ui::text::{FontWeight, TextStyle};
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::{
    DiagramKind, Icon, IconButton, Label, Slider, popover, radio_cards, slider_row, toggle_tile,
};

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
    let tiles = Node::grid(
        Grid::fixed(
            2,
            vec![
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
            ],
        )
        .with_gap(8.0),
    );
    let min = f32::from(crystal_config::MIN_BRIGHTNESS);
    let brightness = slider_row(
        IconName::Sun,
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
                let caption = || TextStyle::caption().with_size(12.0).with_tabular(true);
                Node::row(
                    Row::new(vec![
                        Node::row(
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
                            .with_align(Align::Center),
                        ),
                        Node::label(
                            Label::new(format!("{percent}%"))
                                .with_style(caption())
                                .with_color(tone),
                        ),
                    ])
                    .with_align(Align::Center)
                    .with_justify(Justify::SpaceBetween),
                )
                .fill_width()
            })
            .collect();
        children.push(Node::column(Column::new(rows).with_gap(6.0)));
    }
    if !shell.compact() {
        children.push(Node::label(
            Label::new("Window layout")
                .with_style(
                    TextStyle::caption()
                        .with_size(12.0)
                        .with_weight(FontWeight::Semibold),
                )
                .secondary(),
        ));
        children.push(radio_cards(vec![
            (
                DiagramKind::Tiling,
                "Tiling",
                shell.layout == LAYOUT_TILING,
                Msg::Layout(LAYOUT_TILING),
            ),
            (
                DiagramKind::Floating,
                "Floating",
                shell.layout == LAYOUT_FLOATING,
                Msg::Layout(LAYOUT_FLOATING),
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
            Node::row(
                Row::new(vec![
                    Node::icon(
                        Icon::new(icon)
                            .with_size(14.0)
                            .with_box_size(16.0)
                            .with_color(icon_color),
                    ),
                    Node::label(
                        Label::new(line)
                            .with_style(TextStyle::caption().with_size(12.0).with_tabular(true))
                            .secondary(),
                    ),
                ])
                .with_gap(6.0)
                .with_align(Align::Center),
            )
        }
        _ => Node::row(Row::new(Vec::new())),
    };
    children.push(
        Node::row(
            Row::new(vec![
                battery,
                Node::row(Row::new(vec![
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
                ])),
            ])
            .with_align(Align::Center)
            .with_justify(Justify::SpaceBetween),
        )
        .fill_width(),
    );
    let content = Node::column(Column::new(children).with_gap(14.0));
    Node::column(
        Column::new(vec![popover(content, 16.0).fill_width()]).with_padding(Insets::new(
            SHADOW_TOP as f32,
            SHADOW_SIDE as f32,
            SHADOW_BOTTOM as f32,
            SHADOW_SIDE as f32,
        )),
    )
}
