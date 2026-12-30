//! Pages backed by live services: Wi-Fi, Bluetooth, Network, Sound,
//! Displays, Battery, Date & Time, Keyboard, and Mouse & Touchpad.
use crate::gui::{Msg, Refract};
use crate::hardware::{APP_SLOTS, CARD_SLOTS};
use crate::pages::{Item, action, action_sub, graphic, percent, section, shown, small};
use crystal_config::Config;
use crystal_sys::rfkill::RadioKind;
use crystal_ui::ViewCx;
use crystal_ui::a11y::Semantics;
use crystal_ui::dbus::nm::LinkState;
use crystal_ui::icon::IconName;
use crystal_ui::layout::{Align, Row};
use crystal_ui::sound::Alert;
use crystal_ui::theme::ColorToken;
use crystal_ui::tree::Node;
use crystal_ui::widgets::settings::{
    color_dot_row, detail_row, device_glyph, footnote, group, hero, row, segmented, signal_bars,
    stacked_row, storage_hero, usage_bar, value,
};
use crystal_ui::widgets::{Button, Icon};

/// Keys for the app volume sliders, by position in the stream list.
macro_rules! app_volume_slots {
    ($($slot:literal),*) => {
        [$((concat!("app_volume_", $slot), |v| percent(concat!("app_volume_", $slot), v))),*]
    };
}
type SliderSlot = (&'static str, fn(f32) -> Msg);
const APP_VOLUME: [SliderSlot; APP_SLOTS] = app_volume_slots!(0, 1, 2, 3, 4, 5, 6, 7);
const CARD_PROFILE: [&str; CARD_SLOTS] = [
    "card_profile_0",
    "card_profile_1",
    "card_profile_2",
    "card_profile_3",
];

/// A peak (0–1) on the level bar: −60 dBFS at the left end, full scale at
/// the right, so speech fills the middle.
fn level_fraction(peak: f32) -> f32 {
    if peak <= 0.001 {
        0.0
    } else {
        ((20.0 * peak.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
    }
}

/// "Centre", "20% left", or "35% right".
fn balance_label(balance: i32) -> String {
    match balance {
        0 => "Balance · Centre".into(),
        b if b < 0 => format!("Balance · {}% left", -b),
        b => format!("Balance · {b}% right"),
    }
}

/// "Brave", "Brave and Discord", or "Brave, Discord, and 2 more".
fn app_list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [a, b, rest @ ..] => format!("{a}, {b}, and {} more", rest.len()),
    }
}

/// Time zones offered besides the current one.
pub const TIME_ZONES: &[&str] = &[
    "Europe/London",
    "Europe/Dublin",
    "Europe/Lisbon",
    "Europe/Paris",
    "Europe/Berlin",
    "Europe/Madrid",
    "Europe/Rome",
    "Europe/Amsterdam",
    "Europe/Stockholm",
    "Europe/Warsaw",
    "Europe/Athens",
    "Europe/Helsinki",
    "Europe/Istanbul",
    "Europe/Moscow",
    "Africa/Cairo",
    "Africa/Johannesburg",
    "Africa/Lagos",
    "Asia/Dubai",
    "Asia/Kolkata",
    "Asia/Bangkok",
    "Asia/Singapore",
    "Asia/Shanghai",
    "Asia/Tokyo",
    "Asia/Seoul",
    "Australia/Perth",
    "Australia/Sydney",
    "Pacific/Auckland",
    "America/Sao_Paulo",
    "America/New_York",
    "America/Chicago",
    "America/Denver",
    "America/Los_Angeles",
    "America/Anchorage",
    "Pacific/Honolulu",
    "UTC",
];

pub const SCREEN_OFF: &[&str] = &[
    "After 1 minute",
    "After 2 minutes",
    "After 5 minutes",
    "After 10 minutes",
    "After 15 minutes",
    "Never",
];

fn icon(name: IconName, color: ColorToken) -> Item {
    Node::icon(
        Icon::new(name)
            .with_size(14.0)
            .with_box_size(18.0)
            .with_color(color),
    )
}

fn device_icon(kind: &str) -> IconName {
    match kind {
        "Headphones" | "Speaker" => IconName::Headphones,
        "Keyboard" => IconName::Keyboard,
        "Mouse" => IconName::ComputerMouse,
        "Computer" => IconName::Display,
        "Camera" => IconName::Camera,
        _ => IconName::Bluetooth,
    }
}

impl Refract {
    /// A switch for the `on`/`off` preference `key`.
    pub(crate) fn flag(&self, c: &Config, label: &str, key: &'static str, default: bool) -> Item {
        self.toggle_row(
            label,
            key,
            c.preference(key, if default { "on" } else { "off" }) == "on",
        )
    }

    fn errors(&self, rows: &mut Vec<Item>, error: Option<&String>) {
        for error in error.into_iter().chain(&self.hardware.bus_error) {
            rows.push(footnote(error));
        }
    }

    pub(crate) fn wifi_page(&self, c: &Config) -> Vec<Item> {
        let hw = &self.hardware;
        let Some(nm) = hw.wifi.as_ref().filter(|nm| nm.present) else {
            let note = match hw.wifi.as_ref().and_then(|nm| nm.error.as_ref()) {
                Some(error) => format!("{error}. Crystal manages Wi-Fi through NetworkManager."),
                None => hw.bus_error.clone().unwrap_or_else(|| {
                    "Networks appear here when NetworkManager is running.".into()
                }),
            };
            let state = if c.quick.wifi { "On" } else { "Off" };
            return vec![section(vec![shown("Wi-Fi", state)], &note)];
        };
        let on = nm.enabled();
        let mut first = vec![self.toggle_row("Wi-Fi", "wifi", on)];
        let networks = nm.networks();
        if on {
            if let Some(current) = networks.iter().find(|network| network.active) {
                first.push(detail_row(
                    icon(IconName::Wifi, ColorToken::Accent),
                    &current.ssid,
                    &format!(
                        "Connected · {} · {}",
                        current.band(),
                        if current.security.secured() {
                            "Secured"
                        } else {
                            "Open"
                        }
                    ),
                    vec![icon(IconName::Check, ColorToken::Accent)],
                    None,
                ));
                first.push(row(
                    "",
                    crystal_ui::layout::Row::new(vec![
                        small("Forget", Msg::Forget(current.ssid.clone())),
                        small("Disconnect", Msg::Disconnect),
                    ])
                    .with_gap(6.0)
                    .node(),
                ));
            } else if let crystal_ui::dbus::nm::Activity::Connecting(ssid) = &nm.activity {
                first.push(detail_row(
                    icon(IconName::Wifi, ColorToken::Text2),
                    ssid,
                    "Joining…",
                    Vec::new(),
                    None,
                ));
            }
        }
        let note = if hw.hard_blocked(RadioKind::Wlan) || (!nm.hardware_enabled && nm.present) {
            "A hardware switch turns Wi-Fi off."
        } else if !on && hw.soft_blocked(RadioKind::Wlan) {
            "Wi-Fi is off. Airplane mode is on."
        } else if !on {
            "Wi-Fi is off."
        } else if !nm.has_wifi_device() {
            "No Wi-Fi adapter was found."
        } else {
            ""
        };
        let mut content = vec![if note.is_empty() {
            group(first)
        } else {
            section(first, note)
        }];
        if on && nm.has_wifi_device() {
            let mut rows: Vec<Item> = networks
                .iter()
                .filter(|network| !network.active)
                .map(|network| {
                    let mut trailing = Vec::new();
                    if network.saved {
                        trailing.push(small("Forget", Msg::Forget(network.ssid.clone())));
                    }
                    if network.security.secured() {
                        trailing.push(icon(IconName::Lock, ColorToken::Text3));
                    }
                    detail_row(
                        signal_bars(network.bars()),
                        &network.ssid,
                        if network.saved {
                            "Saved"
                        } else {
                            network.band()
                        },
                        trailing,
                        Some(Msg::Join(network.ssid.clone())),
                    )
                })
                .collect();
            if rows.is_empty() {
                rows.push(shown("Networks", "Searching…"));
            }
            rows.push(action("Other network…", "Join", Msg::OtherNetwork));
            self.errors(&mut rows, nm.error.as_ref());
            content.push(section(
                rows,
                "Crystal asks for a scan when this page opens and never scans in the background.",
            ));
        }
        content.push(group(vec![shown(
            "Known networks",
            format!("{} saved", nm.known_networks()),
        )]));
        content
    }

    pub(crate) fn bluetooth_page(&self) -> Vec<Item> {
        let hw = &self.hardware;
        let c = self.store.current();
        let Some(bluetooth) = hw.bluetooth.as_ref().filter(|bluetooth| bluetooth.present) else {
            let note = match hw.bluetooth.as_ref().and_then(|b| b.error.as_ref()) {
                Some(error) => {
                    if std::path::Path::new("/run/systemd/system").is_dir() {
                        format!(
                            "{error}. Start it once with “sudo systemctl enable --now bluetooth.service”; Crystal picks it up as soon as it runs."
                        )
                    } else {
                        format!(
                            "{error}. Start the Bluetooth service (bluetoothd) in your init manager; Crystal picks it up as soon as it runs."
                        )
                    }
                }
                None => hw
                    .bus_error
                    .clone()
                    .unwrap_or_else(|| "Devices appear here when bluetoothd is running.".into()),
            };
            let _ = c;
            return vec![section(vec![shown("Bluetooth", "Unavailable")], &note)];
        };
        if !bluetooth.has_adapter() {
            return vec![section(
                vec![shown("Bluetooth", "No adapter")],
                "No Bluetooth adapter was found.",
            )];
        }
        let on = bluetooth.powered;
        let note = if hw.hard_blocked(RadioKind::Bluetooth) {
            "A hardware switch turns Bluetooth off.".to_owned()
        } else if on && bluetooth.discoverable {
            format!(
                "Visible to nearby devices as “{}” while this page is open.",
                bluetooth.alias
            )
        } else if on {
            "Bluetooth is on.".into()
        } else if hw.soft_blocked(RadioKind::Bluetooth) {
            "Bluetooth is off. Airplane mode is on.".into()
        } else {
            "Bluetooth is off.".into()
        };
        let mut content = vec![section(
            vec![self.toggle_row("Bluetooth", "bluetooth", on)],
            &note,
        )];
        if !on {
            if let Some(error) = &bluetooth.error {
                content.push(footnote(error));
            }
            return content;
        }
        let devices = bluetooth.devices();
        let row = |device: &crystal_ui::dbus::BluetoothDevice| {
            let busy = bluetooth
                .busy
                .as_ref()
                .filter(|(path, _)| *path == device.path)
                .map(|(_, what)| *what);
            let kind = device.kind();
            let status = match (busy, device.connected, device.battery) {
                (Some(busy), ..) => busy.to_owned(),
                (None, true, Some(battery)) => format!("Connected · battery {battery}%"),
                (None, true, None) => "Connected".into(),
                (None, false, _) if device.paired => "Not connected".into(),
                (None, false, _) => "Click to pair".into(),
            };
            let mut trailing = Vec::new();
            if device.paired {
                trailing.push(small("Remove", Msg::RemoveDevice(device.path.clone())));
            }
            if device.connected {
                trailing.push(icon(IconName::Check, ColorToken::Accent));
            }
            detail_row(
                device_glyph(device_icon(kind), device.connected),
                device.label(),
                &format!("{kind} · {status}"),
                trailing,
                Some(Msg::BluetoothDevice(device.path.clone())),
            )
        };
        let mut known: Vec<Item> = devices
            .iter()
            .filter(|d| d.paired)
            .map(|d| row(d))
            .collect();
        if known.is_empty() {
            known.push(shown("My devices", "None paired yet"));
        }
        content.push(section(
            known,
            "Click a device to connect or disconnect it. Paired devices are trusted, so they reconnect by themselves.",
        ));
        let mut nearby: Vec<Item> = devices
            .iter()
            .filter(|d| !d.paired)
            .map(|d| row(d))
            .collect();
        if nearby.is_empty() {
            nearby.push(shown(
                "Nearby devices",
                if bluetooth.discovering {
                    "Searching…"
                } else {
                    "None found"
                },
            ));
        }
        if let Some(error) = &bluetooth.error {
            nearby.push(footnote(error));
        }
        content.push(section(
            nearby,
            "Put a device in pairing mode to see it here. Crystal searches only while this page is open.",
        ));
        content
    }

    pub(crate) fn network_page(&self, c: &Config) -> Vec<Item> {
        let hw = &self.hardware;
        let airplane = hw
            .airplane()
            .unwrap_or_else(|| c.preference("airplane", "off") == "on");
        vec![
            section(
                vec![
                    self.toggle_row("Airplane mode", "airplane", airplane),
                    shown("Ethernet", hw.ethernet()),
                    shown("Connection", hw.primary()),
                ],
                "Airplane mode turns Wi-Fi and Bluetooth off together.",
            ),
            group(vec![
                shown("Host name", &hw.hostname),
                shown("IP address", hw.address()),
            ]),
            self.vpn_section(),
            self.hotspot_section(),
            self.proxy_section(c),
        ]
    }

    fn vpn_section(&self) -> Item {
        let hw = &self.hardware;
        let nm = hw.wifi.as_ref().filter(|nm| nm.present);
        let mut rows: Vec<Item> = nm
            .map(crystal_ui::dbus::nm::NetworkManager::vpns)
            .unwrap_or_default()
            .iter()
            .map(|vpn| {
                let failure = nm
                    .and_then(|nm| nm.vpn_failure.as_ref())
                    .filter(|failure| failure.path == vpn.path);
                let status = match (vpn.state, failure) {
                    (LinkState::On, _) => "Connected".to_owned(),
                    (LinkState::Connecting, _) => "Connecting…".to_owned(),
                    (LinkState::Off, Some(failure)) => failure.message.clone(),
                    (LinkState::Off, None) => vpn.kind(),
                };
                let on = vpn.state != LinkState::Off;
                detail_row(
                    icon(
                        IconName::ShieldHalved,
                        if vpn.state == LinkState::On {
                            ColorToken::Accent
                        } else {
                            ColorToken::Text2
                        },
                    ),
                    &vpn.id,
                    &status,
                    vec![
                        small("Remove", Msg::RemoveVpn(vpn.path.clone())),
                        self.switch(
                            &format!("vpn:{}", vpn.path),
                            on,
                            Msg::Vpn(vpn.path.clone(), !on),
                        ),
                    ],
                    None,
                )
            })
            .collect();
        rows.push(action("Add VPN…", "Import", Msg::AddVpn));
        for note in hw
            .vpn_status
            .iter()
            .chain(nm.and_then(|nm| nm.error.as_ref()))
        {
            rows.push(footnote(note));
        }
        if nm.is_none() {
            rows.push(footnote("VPNs appear here when NetworkManager is running."));
        }
        section(
            rows,
            "Import a WireGuard (.conf), OpenVPN (.ovpn), or Cisco (.pcf) file. OpenVPN and others need their NetworkManager plugin. Quick Settings switches the VPN you used last.",
        )
    }

    fn hotspot_section(&self) -> Item {
        let hw = &self.hardware;
        let Some(nm) = hw.wifi.as_ref().filter(|nm| nm.present) else {
            return group(vec![shown("Hotspot", "Unavailable")]);
        };
        let hotspot = nm.hotspot();
        let on = hotspot.is_some_and(|hotspot| hotspot.state != LinkState::Off);
        let mut rows = vec![row(
            "Hotspot",
            self.switch("hotspot", on, Msg::Hotspot(!on)),
        )];
        if let Some(hotspot) = hotspot {
            rows.push(shown("Network name", &hotspot.ssid));
            // Screen readers may read the password out; the agent may not.
            rows.push(
                action_sub(
                    "Password",
                    hotspot.password.as_deref().unwrap_or("Hidden"),
                    "Change…",
                    Msg::EditHotspot,
                )
                .semantics(Semantics::private()),
            );
            if hotspot.state == LinkState::On
                && let Some(password) = &hotspot.password
                && let Some(code) = crystal_ui::widgets::QrCode::encode(
                    // The hotspot is always WPA2 personal and broadcasts its name.
                    crystal_ui::widgets::wifi_join_text(
                        &hotspot.ssid,
                        crystal_ui::widgets::WifiAuth::Wpa,
                        password,
                        false,
                    )
                    .as_bytes(),
                )
            {
                rows.push(
                    Row::new(vec![
                        crystal_ui::widgets::QrView::new(code, 168).node(),
                        Node::label(
                            crystal_ui::widgets::Label::new(
                                "Point a phone's camera at the code to join.",
                            )
                            .secondary(),
                        ),
                    ])
                    .with_gap(16.0)
                    .with_align(Align::Center)
                    .node()
                    .semantics(Semantics::private().with_label("Hotspot join code")),
                );
            }
        } else {
            rows.push(action("Name and password", "Set…", Msg::EditHotspot));
        }
        if hotspot.is_some_and(|hotspot| hotspot.state == LinkState::Connecting) {
            rows.push(shown("Status", "Starting…"));
        }
        if let Some(error) = &nm.hotspot_error {
            rows.push(footnote(error));
        }
        let note = nm.hotspot_blocker().filter(|_| !on).map_or(
            "Shares this computer's wired or mobile connection over Wi-Fi. Wi-Fi leaves its network while the hotspot runs.",
            |blocker| blocker.message(),
        );
        section(rows, note)
    }

    fn proxy_section(&self, c: &Config) -> Item {
        use crystal_config::ProxyMode;
        let mode = c.proxy_mode();
        let mut rows = vec![self.choices(
            "Proxy",
            "proxy",
            mode.label(),
            ProxyMode::CHOICES.iter().copied(),
        )];
        let field = |label: &str, key: &'static str, empty: &str| {
            let value = c.preference(key, "");
            action_sub(
                label,
                if value.is_empty() { empty } else { value },
                "Edit…",
                Msg::EditProxy(key),
            )
        };
        match mode {
            ProxyMode::Off => {}
            ProxyMode::Manual => {
                rows.push(field("Web proxy", "proxy_http", "None"));
                rows.push(field("Secure web proxy", "proxy_https", "Same as web"));
                rows.push(field("SOCKS proxy", "proxy_socks", "None"));
                let ignore = c.preference("proxy_ignore", crystal_config::DEFAULT_PROXY_IGNORE);
                rows.push(action_sub(
                    "Bypass for",
                    ignore,
                    "Edit…",
                    Msg::EditProxy("proxy_ignore"),
                ));
            }
            ProxyMode::Automatic => {
                rows.push(field(
                    "Configuration URL",
                    "proxy_pac",
                    "Find on the network",
                ));
            }
        }
        section(
            rows,
            match mode {
                ProxyMode::Off => "Apps connect directly, or as your shell profile sets.",
                _ => {
                    "Apps you open from now on use it, and so does the proxy portal of sandboxed apps. Crystal sets http_proxy and its kin; GLib apps read a PAC file through libproxy."
                }
            },
        )
    }

    /// Alert sound and volume feedback, kept in the configuration and
    /// played by the shell.
    fn sound_alerts(&self, c: &Config) -> Item {
        let alert = Alert::from_preference(c.preference("alert_sound", "crystal"));
        section(
            vec![
                self.choices(
                    "Alert sound",
                    "alert_sound",
                    alert.label(),
                    Alert::CHOICES.iter().copied(),
                ),
                self.toggle_row(
                    "Play feedback when volume changes",
                    "volume_feedback",
                    c.preference("volume_feedback", "on") == "on",
                ),
            ],
            "Notifications play the alert sound unless Do not disturb is on. The volume keys show the level above the taskbar.",
        )
    }

    pub(crate) fn sound_page(&self, c: &Config) -> Vec<Item> {
        let hw = &self.hardware;
        let Some(mixer) = &hw.mixer else {
            return vec![
                section(
                    vec![
                        self.slider("Output volume", "volume", c.quick.volume, |v| {
                            percent("volume", v)
                        }),
                        shown("Output", "Unavailable"),
                    ],
                    hw.mixer_error
                        .as_deref()
                        .unwrap_or("The audio server is not running."),
                ),
                self.sound_alerts(c),
            ];
        };
        let sink = mixer.sink();
        let source = mixer.source();
        let mut output = vec![
            self.slider(
                "Output volume",
                "volume",
                sink.map_or(c.quick.volume, |sink| sink.percent().min(100) as u8),
                |v| percent("volume", v),
            ),
            self.toggle_row("Mute", "mute", sink.is_some_and(|sink| sink.muted)),
        ];
        if let Some(balance) = sink.and_then(crystal_ui::pulse::AudioDevice::balance) {
            let shown = self
                .slider
                .filter(|(key, _)| *key == "balance")
                .map_or(balance, |(_, level)| i32::from(level) * 2 - 100);
            output.push(self.slider(
                &balance_label(shown),
                "balance",
                u8::try_from(i32::midpoint(balance, 100).clamp(0, 100)).unwrap_or_default(),
                |v| percent("balance", v),
            ));
        }
        output.push(
            self.choices(
                "Output",
                "output_device",
                sink.map_or("None", |sink| sink.description.as_str()),
                mixer
                    .sinks
                    .iter()
                    .map(|sink| (sink.name.as_str(), sink.description.as_str())),
            ),
        );
        let mut input = Vec::new();
        if mixer.sources.is_empty() {
            input.push(shown("Input", "No microphone"));
        } else {
            input.push(
                self.choices(
                    "Input",
                    "input_device",
                    source.map_or("None", |source| source.description.as_str()),
                    mixer
                        .sources
                        .iter()
                        .map(|source| (source.name.as_str(), source.description.as_str())),
                ),
            );
            if let Some(source) = source {
                input.push(self.slider(
                    "Input volume",
                    "input_volume",
                    source.percent().min(100) as u8,
                    |v| percent("input_volume", v),
                ));
                input.push(self.toggle_row("Mute microphone", "input_mute", source.muted));
                input.push(self.input_level());
            }
        }
        let input_note = match source {
            None => "Plug in or connect a microphone to use it.".to_owned(),
            Some(source) if source.muted => {
                "The microphone is muted: apps that record hear silence.".to_owned()
            }
            Some(_) if !mixer.recorders.is_empty() => {
                format!("In use by {}.", app_list(&mixer.recorders))
            }
            Some(_) => "No app is using the microphone. Test it to see its level.".to_owned(),
        };
        let mut page = vec![
            section(
                output,
                "The audio server keeps the device choice. Bluetooth headphones appear here once connected.",
            ),
            section(input, &input_note),
            self.app_volumes(mixer),
        ];
        if !hw.cards.is_empty() {
            page.push(section(
                hw.cards
                    .iter()
                    .zip(CARD_PROFILE)
                    .map(|(card, key)| {
                        self.choices(
                            &card.description,
                            key,
                            card.active_description(),
                            card.profiles
                                .iter()
                                .map(|(name, description)| (name.as_str(), description.as_str())),
                        )
                    })
                    .collect(),
                "A profile chooses which of a card's outputs and inputs are on. A Bluetooth headset needs its headset profile for the microphone.",
            ));
        }
        page.push(self.sound_alerts(c));
        page
    }

    /// The microphone level bar and the button that starts its test.
    fn input_level(&self) -> Item {
        let level = self.hardware.level;
        stacked_row(
            "Input level",
            Row::new(vec![
                usage_bar(level.map_or(0.0, level_fraction)).grow(1.0),
                Node::button(
                    Button::new(if level.is_some() { "Stop" } else { "Test" })
                        .on_click(Msg::TestMicrophone),
                ),
            ])
            .with_align(Align::Center)
            .with_gap(12.0)
            .node()
            .fill_width(),
        )
    }

    /// One volume slider per app that is playing.
    fn app_volumes(&self, mixer: &crystal_ui::pulse::Mixer) -> Item {
        let note = "Apps appear here while they play sound. Each keeps its own level within the output volume.";
        if mixer.streams.is_empty() {
            return section(vec![shown("Apps", "Nothing is playing")], note);
        }
        section(
            mixer
                .streams
                .iter()
                .zip(APP_VOLUME)
                .map(|(stream, (key, to_msg))| {
                    let label = if stream.muted {
                        format!("{} · Muted", stream.app)
                    } else {
                        stream.app.clone()
                    };
                    self.slider(&label, key, stream.percent().min(100) as u8, to_msg)
                })
                .collect(),
            note,
        )
    }

    pub(crate) fn display_page(&self, c: &Config, cx: &ViewCx<'_, Msg>) -> Vec<Item> {
        let hw = &self.hardware;
        let mut brightness = vec![if hw.brightness.is_some() {
            self.slider(
                "Brightness",
                "brightness",
                hw.brightness.unwrap_or(c.quick.brightness),
                |v| percent("brightness", v),
            )
        } else {
            shown("Brightness", "No backlight")
        }];
        brightness.extend(self.night_light_rows(c));
        let arrangement = self.arrangement_section();
        // With several screens, scale is chosen per screen above.
        let mut screen = Vec::new();
        if arrangement.is_none() {
            screen.extend([
                shown("Resolution", hw.display()),
                self.choice(
                    "Scale",
                    "display_scale",
                    c.preference("display_scale", crystal_config::DISPLAY_SCALE_CHOICES[0]),
                    &crystal_config::DISPLAY_SCALE_CHOICES,
                ),
                shown(
                    "Active scale",
                    format!("{:.0}%", cx.scale().factor() * 100.0),
                ),
            ]);
        }
        screen.push(self.choice(
            "Turn off screen",
            "screen_off",
            c.preference("screen_off", "After 5 minutes"),
            SCREEN_OFF,
        ));
        let mut items: Vec<Item> = arrangement.into_iter().collect();
        items.extend([
            section(
                brightness,
                "Night light warms the screen in the evening. The display applies it, so it costs nothing while the screen is still; Crystal wakes only when the schedule changes.",
            ),
            self.color_section(c),
            section(
                screen,
                "Crystal draws only when something changes. Scale applies immediately without restarting apps; Auto picks 100% at 1080p, 125% at 1440p, and 200% at 4K.",
            ),
            section(
                vec![self.choice(
                    "Rendering",
                    "renderer",
                    c.preference("renderer", crystal_config::RENDERER_CHOICES[0]),
                    &crystal_config::RENDERER_CHOICES,
                )],
                "Automatic draws with the GPU when it supports Vulkan. Software draws the whole desktop on the CPU, apps included: use it if the GPU shows glitches. Applies the next time you sign in.",
            ),
        ]);
        items
    }

    fn night_light_rows(&self, c: &Config) -> Vec<Item> {
        use crystal_config::{
            NIGHT_LIGHT_FROM_CHOICES, NIGHT_LIGHT_SCHEDULES, NIGHT_LIGHT_TO_CHOICES, NightLight,
            NightSchedule, SunTimes, format_clock,
        };
        let night = NightLight::from_config(c);
        let mut rows = vec![self.toggle_row("Night light", "night_light", night.enabled)];
        if !night.enabled {
            return rows;
        }
        rows.push(
            self.slider("Warmth", "night_light_warmth", night.warmth, |v| {
                percent("night_light_warmth", v)
            }),
        );
        rows.push(self.choice(
            "Schedule",
            "night_light_schedule",
            c.preference("night_light_schedule", NIGHT_LIGHT_SCHEDULES[0]),
            &NIGHT_LIGHT_SCHEDULES,
        ));
        match night.schedule {
            NightSchedule::Custom { from, to } => {
                let (from, to) = (format_clock(from), format_clock(to));
                rows.push(self.choice(
                    "From",
                    "night_light_from",
                    &from,
                    &NIGHT_LIGHT_FROM_CHOICES,
                ));
                rows.push(self.choice("To", "night_light_to", &to, &NIGHT_LIGHT_TO_CHOICES));
            }
            NightSchedule::Sun => {
                let today = crystal_sys::time::local_time().and_then(|now| {
                    let (latitude, longitude) = night.location?;
                    let offset = crystal_config::utc_offset_minutes(&now);
                    Some(crystal_config::sun_times(&now, latitude, longitude, offset))
                });
                rows.push(shown(
                    "Today",
                    match today {
                        Some(SunTimes::Rises { sunrise, sunset }) => format!(
                            "Sunset {} · Sunrise {}",
                            format_clock(sunset),
                            format_clock(sunrise)
                        ),
                        Some(SunTimes::AlwaysDown) => "Polar night: on all day".into(),
                        Some(SunTimes::AlwaysUp) => "Midnight sun: off all day".into(),
                        None => "No location for this time zone: 20:00 to 07:00".into(),
                    },
                ));
            }
            NightSchedule::Manual => rows.push(shown("While on", "Always warm")),
        }
        rows
    }

    fn color_section(&self, c: &Config) -> Item {
        let hw = &self.hardware;
        let mut rows = Vec::new();
        let hdr_display = hw
            .display_edid
            .as_ref()
            .is_some_and(crystal_renderer::color::EdidInfo::supports_pq);
        let hdr_on = c.preference("hdr", "off") == "on";
        // With several screens, HDR is chosen per screen in Arrangement.
        let several = self.displays.outputs.len() > 1;
        if several || hdr_display || hdr_on {
            if !several {
                rows.push(self.toggle_row("HDR", "hdr", hdr_on));
            }
            if crate::displays::any_hdr(c) {
                let current =
                    c.preference("hdr_sdr_white", crystal_config::HDR_SDR_WHITE_CHOICES[2]);
                rows.push(
                    self.choices(
                        "SDR content brightness",
                        "hdr_sdr_white",
                        &format!("{current} cd/m²"),
                        crystal_config::HDR_SDR_WHITE_CHOICES
                            .iter()
                            .zip([
                                "120 cd/m²",
                                "160 cd/m²",
                                "203 cd/m² (standard)",
                                "250 cd/m²",
                                "300 cd/m²",
                            ])
                            .map(|(&id, label)| (id, label)),
                    ),
                );
            }
        } else {
            rows.push(shown("HDR", "This display does not support HDR"));
        }
        let current = c.preference("color_profile", "");
        let name = |path: &std::path::Path| {
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("Profile")
                .to_owned()
        };
        let current_name = if current.is_empty() {
            "None (sRGB)".to_owned()
        } else {
            name(std::path::Path::new(current))
        };
        let profiles: Vec<(String, String)> =
            std::iter::once((String::new(), "None (sRGB)".to_owned()))
                .chain(
                    hw.icc_profiles
                        .iter()
                        .filter_map(|path| Some((path.to_str()?.to_owned(), name(path)))),
                )
                .collect();
        rows.push(
            self.choices(
                "Color profile",
                "color_profile",
                &current_name,
                profiles
                    .iter()
                    .map(|(id, label)| (id.as_str(), label.as_str())),
            ),
        );
        let display = hw
            .display_edid
            .as_ref()
            .and_then(|edid| edid.name.as_deref())
            .map_or(String::new(), |name| format!("{name}: "));
        section(
            rows,
            &format!(
                "{display}HDR needs a display that accepts HDR10 and the Automatic renderer; it switches immediately. A color profile's calibration is loaded into the display; add profiles to ~/.local/share/icc."
            ),
        )
    }

    pub(crate) fn battery_page(&self, c: &Config) -> Vec<Item> {
        let hw = &self.hardware;
        let (charge, detail) = hw.battery.as_ref().map_or_else(
            || ("No battery".into(), String::new()),
            |b| {
                let detail = if b.charging {
                    "Plugged in".into()
                } else {
                    b.minutes_left.map_or_else(
                        || "On battery".into(),
                        |m| format!("About {} h {} min left", m / 60, m % 60),
                    )
                };
                (format!("{}%", b.percent), detail)
            },
        );
        let health_value = hw.battery.map_or_else(
            || "Unavailable".to_owned(),
            |b| match (b.health_percent, b.cycle_count) {
                (Some(percent), Some(cycles)) => {
                    format!("{percent}% of design capacity · {cycles} cycles")
                }
                (Some(percent), None) => format!("{percent}% of design capacity"),
                (None, Some(cycles)) => format!("{cycles} cycles"),
                (None, None) => "Unavailable".to_owned(),
            },
        );
        let mut health = vec![shown("Battery health", health_value)];
        let mut health_note = "";
        match hw.charge_limit {
            Some(limit) if limit.writable => {
                health.push(self.toggle_row("Limit charging", "charge_limit", limit.enabled));
            }
            Some(limit) => {
                health.push(shown(
                    "Limit charging",
                    if limit.enabled { "On" } else { "Off" },
                ));
                health_note = "Changing the charge limit needs write access to the battery's charge control file (a udev rule).";
            }
            None => {}
        }
        let hero_icon = if hw.battery.is_some_and(|b| b.charging) {
            IconName::Bolt
        } else {
            IconName::BatteryThreeQuarters
        };
        let mut efficiency = vec![
            shown("Wakeups when idle", "0 per second target"),
            shown("Clock", "Once a minute"),
        ];
        if hw.efficiency_cores > 0 {
            efficiency.push(shown(
                "Efficiency cores",
                format!("Desktop pinned ({} cores)", hw.efficiency_cores),
            ));
        }
        if let Some(profile) = &hw.platform_profile {
            efficiency.push(shown("Platform profile", profile.active.as_str()));
        }
        let mut content = vec![
            hero(graphic(hero_icon), &charge, &detail),
            section(
                vec![
                    self.toggle_row("Power saver", "power_saver", c.quick.power_saver),
                    self.choice(
                        "Turn on power saver at",
                        "auto_saver",
                        c.preference("auto_saver", "30%"),
                        &["10%", "15%", "20%", "30%", "Never"],
                    ),
                ],
                "Power saver turns off glass and motion and caps the frame rate at 30 Hz.",
            ),
            if health_note.is_empty() {
                group(health)
            } else {
                section(health, health_note)
            },
            group(efficiency),
        ];
        content.extend(self.power_policy());
        content
    }

    pub(crate) fn storage_page(&self) -> Vec<Item> {
        use crate::storage::format_bytes;
        use crystal_ui::layout::{Align, Row};

        const APPS_COLOR: ColorToken = ColorToken::IconData(0x3d8bf2);
        const DOCS_COLOR: ColorToken = ColorToken::IconData(0xf0a01c);
        const PICS_COLOR: ColorToken = ColorToken::IconData(0x17a2e6);
        const DOWNLOADS_COLOR: ColorToken = ColorToken::IconData(0x22a85a);
        const SYSTEM_COLOR: ColorToken = ColorToken::IconData(0x7e8596);

        let Some(storage) = &self.hardware.storage else {
            return vec![
                hero(
                    graphic(IconName::HardDrive),
                    "Storage",
                    "Storage statistics unavailable",
                ),
                group(vec![
                    color_dot_row("Apps", APPS_COLOR, value("—")),
                    color_dot_row("Documents", DOCS_COLOR, value("—")),
                    color_dot_row("Pictures & Media", PICS_COLOR, value("—")),
                    color_dot_row("Downloads", DOWNLOADS_COLOR, value("—")),
                    color_dot_row("System & Other", SYSTEM_COLOR, value("—")),
                ]),
                group(vec![
                    action("Trash", "Empty", Msg::Info("Storage is unavailable.")),
                    action(
                        "Temporary files",
                        "Clean",
                        Msg::Info("Storage is unavailable."),
                    ),
                ]),
            ];
        };

        let primary = storage.primary;
        let used = primary.map_or(0, crystal_sys::fs::FsSpace::used_bytes);
        let total = primary.map_or(0, |s| s.total_bytes);
        let available = primary.map_or(0, |s| s.available_bytes);

        let (segments, system_bytes) = if let Some(b) = &storage.breakdown {
            let user_sum = b
                .apps_bytes
                .saturating_add(b.documents_bytes)
                .saturating_add(b.pictures_bytes)
                .saturating_add(b.downloads_bytes);
            let sys = used.saturating_sub(user_sum);
            let scale = self.storage_bar_progress();
            let frac = |bytes: u64| {
                if total == 0 {
                    0.0
                } else {
                    ((bytes as f64 / total as f64).clamp(0.0, 1.0) as f32) * scale
                }
            };
            (
                vec![
                    (frac(b.apps_bytes), APPS_COLOR),
                    (frac(b.documents_bytes), DOCS_COLOR),
                    (frac(b.pictures_bytes), PICS_COLOR),
                    (frac(b.downloads_bytes), DOWNLOADS_COLOR),
                    (frac(sys), SYSTEM_COLOR),
                ],
                Some(sys),
            )
        } else {
            let used_frac = if total == 0 {
                0.0
            } else {
                (used as f64 / total as f64).clamp(0.0, 1.0) as f32
            };
            (vec![(used_frac, SYSTEM_COLOR)], None)
        };

        let hero_block = if primary.is_some() {
            let detail = if storage.primary_mount == "/" {
                format!(
                    "used of {} · {} free",
                    format_bytes(total),
                    format_bytes(available)
                )
            } else {
                format!(
                    "used of {} on {} · {} free",
                    format_bytes(total),
                    storage.primary_mount,
                    format_bytes(available)
                )
            };
            storage_hero(&format_bytes(used), &detail, &segments)
        } else {
            hero(
                graphic(IconName::HardDrive),
                "Storage",
                "Capacity unavailable",
            )
        };

        let cat_size = |bytes: Option<u64>| match bytes {
            Some(bytes) => format_bytes(bytes),
            None if storage.scanning => "Calculating…".into(),
            None => "—".into(),
        };

        let categories = vec![
            color_dot_row(
                "Apps",
                APPS_COLOR,
                value(cat_size(storage.breakdown.as_ref().map(|b| b.apps_bytes))),
            ),
            color_dot_row(
                "Documents",
                DOCS_COLOR,
                value(cat_size(
                    storage.breakdown.as_ref().map(|b| b.documents_bytes),
                )),
            ),
            color_dot_row(
                "Pictures & Media",
                PICS_COLOR,
                value(cat_size(
                    storage.breakdown.as_ref().map(|b| b.pictures_bytes),
                )),
            ),
            color_dot_row(
                "Downloads",
                DOWNLOADS_COLOR,
                value(cat_size(
                    storage.breakdown.as_ref().map(|b| b.downloads_bytes),
                )),
            ),
            color_dot_row(
                "System & Other",
                SYSTEM_COLOR,
                value(cat_size(system_bytes)),
            ),
        ];
        let cat_note = if storage.breakdown.as_ref().is_some_and(|b| b.truncated) {
            "Categories measure your user folders; remaining used space is grouped under System & Other. Very large folders were capped to keep scanning quick."
        } else {
            "Categories measure your user folders; remaining used space is grouped under System & Other."
        };

        let (trash_text, trash_can_empty) = match &storage.breakdown {
            Some(b) if b.trash.items == 0 => ("Empty".into(), false),
            Some(b) => {
                let noun = if b.trash.items == 1 { "item" } else { "items" };
                (
                    format!("{} {noun} · {}", b.trash.items, format_bytes(b.trash.bytes)),
                    true,
                )
            }
            None if storage.scanning => ("Calculating…".into(), false),
            None => ("—".into(), false),
        };
        let (temp_text, temp_can_clean) = match &storage.breakdown {
            Some(b) if b.temp_bytes == 0 => ("Empty".into(), false),
            Some(b) => (format_bytes(b.temp_bytes), true),
            None if storage.scanning => ("Calculating…".into(), false),
            None => ("—".into(), false),
        };

        let cleanup_row = |label: &str, detail: String, button: &str, enabled: bool, msg: Msg| {
            row(
                label,
                Row::new(vec![
                    value(detail),
                    Node::button(Button::new(button).disabled(!enabled).on_click(msg)),
                ])
                .with_align(Align::Center)
                .with_gap(10.0)
                .node(),
            )
        };

        let scan_status = if storage.scanning {
            "Scanning…".into()
        } else if let Some(age) = storage.cache_age_secs() {
            crate::storage::format_age(age)
        } else {
            "—".into()
        };
        let cleanup = vec![
            cleanup_row(
                "Trash",
                trash_text,
                "Empty",
                trash_can_empty && !storage.scanning,
                Msg::EmptyTrash,
            ),
            cleanup_row(
                "Temporary files",
                temp_text,
                "Clean",
                temp_can_clean && !storage.scanning,
                Msg::CleanTemp,
            ),
            cleanup_row(
                "Usage scan",
                scan_status,
                "Recalculate",
                !storage.scanning,
                Msg::RefreshStorage,
            ),
        ];

        let mut content = vec![
            hero_block,
            section(categories, cat_note),
            section(
                cleanup,
                "Temporary files only count unused cache files in ~/.cache older than 24 hours, skipping active app and GPU caches. Category usage is cached for 2 hours.",
            ),
        ];

        if !storage.volumes.is_empty() {
            let volume_rows: Vec<Item> = storage
                .volumes
                .iter()
                .map(|vol| {
                    let used = vol.space.used_bytes();
                    let subtitle = format!(
                        "{} · {} used of {}",
                        vol.fs_type,
                        format_bytes(used),
                        format_bytes(vol.space.total_bytes)
                    );
                    detail_row(
                        icon(IconName::HardDrive, ColorToken::Text2),
                        &vol.mount_point,
                        &subtitle,
                        vec![value(format!(
                            "{} free",
                            format_bytes(vol.space.available_bytes)
                        ))],
                        None,
                    )
                })
                .collect();
            content.push(group(volume_rows));
        }

        content
    }

    pub(crate) fn updates_page(&self, c: &Config) -> Vec<Item> {
        use crate::updates::{Activity, PackageManager};
        use crystal_ui::layout::{Align, Row};

        const PENDING_PER_PAGE: usize = 12;
        const INSTALLED_PER_PAGE: usize = 20;

        let prefs = group(vec![
            self.flag(c, "Automatic updates", "automatic_updates", true),
            self.flag(
                c,
                "Download on metered connections",
                "metered_updates",
                false,
            ),
        ]);

        let Some(updates) = &self.hardware.updates else {
            return vec![
                hero(
                    graphic(IconName::ArrowsRotate),
                    "Software Update",
                    "Update service unavailable",
                ),
                group(vec![
                    shown("Updates", "Unavailable"),
                    shown("Last checked", "Never"),
                ]),
                prefs,
            ];
        };

        let snap = &updates.snapshot;
        let busy = updates.busy();
        let pending_count = snap.pending.len();

        let (hero_title, hero_subtitle) = match updates.activity {
            Activity::Checking => (
                "Checking for updates…".to_owned(),
                "Querying installed packages and available updates".to_owned(),
            ),
            Activity::Updating => (
                "Updating…".to_owned(),
                updates
                    .current_progress
                    .clone()
                    .unwrap_or_else(|| "Installing updates…".into()),
            ),
            Activity::UpdatingInTerminal => (
                "Updating in Onyx…".to_owned(),
                "Finish the update in the terminal window to refresh".to_owned(),
            ),
            Activity::Uninstalling => (
                "Uninstalling…".to_owned(),
                updates
                    .current_progress
                    .clone()
                    .unwrap_or_else(|| "Removing package…".into()),
            ),
            Activity::Idle => {
                let manager_label = match (snap.manager, snap.has_flatpak) {
                    (Some(m), true) => format!("{} + Flatpak", m.label()),
                    (Some(m), false) => m.label().to_owned(),
                    (None, true) => "Flatpak".to_owned(),
                    (None, false) => "No package manager detected".to_owned(),
                };
                let subtitle = if snap.total_installed > 0 {
                    format!("{manager_label} · {} installed", snap.total_installed)
                } else {
                    manager_label
                };
                let title = if let Some(version) = &snap.staged {
                    match (snap.manager, version.is_empty()) {
                        (Some(PackageManager::CrystalLinux), false) => {
                            format!("Crystal Linux {version} is ready")
                        }
                        _ => "An update is ready".to_owned(),
                    }
                } else if (snap.manager.is_none() && !snap.has_flatpak)
                    || (snap.system_unlisted && pending_count == 0)
                {
                    "Software Update".to_owned()
                } else if pending_count == 0 {
                    "System is up to date".to_owned()
                } else {
                    format!(
                        "{pending_count} {} available",
                        if pending_count == 1 {
                            "update"
                        } else {
                            "updates"
                        }
                    )
                };
                let subtitle = if snap.staged.is_some() {
                    "Restart to finish updating".to_owned()
                } else {
                    subtitle
                };
                (title, subtitle)
            }
        };

        let mut summary_rows = Vec::new();
        let is_image = snap.manager.is_some_and(PackageManager::is_image);
        let can_update = !busy && (pending_count > 0 || snap.system_unlisted);
        let can_terminal = !busy && (snap.manager.is_some() || snap.has_flatpak);
        let update_label = if pending_count == 0 && snap.system_unlisted {
            "Not counted".into()
        } else if pending_count == 0 {
            "Up to date".into()
        } else {
            format!(
                "{pending_count} {}",
                if pending_count == 1 {
                    "package"
                } else {
                    "packages"
                }
            )
        };
        let mut update_controls = vec![
            value(update_label),
            Node::button(
                Button::new("Update now")
                    .primary()
                    .disabled(!can_update)
                    .on_click(Msg::RunUpdates),
            ),
        ];
        if can_terminal || busy {
            update_controls.push(Node::button(
                Button::new("Terminal")
                    .disabled(!can_terminal)
                    .on_click(Msg::RunUpdatesTerminal),
            ));
        }
        if snap.staged.is_some() {
            summary_rows.push(row(
                "Installed update",
                Node::button(
                    Button::new("Restart now")
                        .primary()
                        .disabled(busy)
                        .on_click(Msg::RestartForUpdate),
                ),
            ));
        }
        summary_rows.push(row(
            "Updates",
            Row::new(update_controls)
                .with_align(Align::Center)
                .with_gap(8.0)
                .node(),
        ));

        if let Some(progress) = &updates.current_progress {
            let label = if updates.activity == Activity::Uninstalling {
                "Now removing"
            } else {
                "Now updating"
            };
            summary_rows.push(shown(label, progress));
        }

        let checked_text = if updates.activity == Activity::Checking {
            "Checking…".into()
        } else if let Some(age) = updates.last_checked_age_secs() {
            crate::storage::format_age(age)
        } else {
            "Never".into()
        };
        summary_rows.push(row(
            "Last checked",
            Row::new(vec![
                value(checked_text),
                Node::button(
                    Button::new("Check now")
                        .disabled(busy)
                        .on_click(Msg::CheckUpdates),
                ),
            ])
            .with_align(Align::Center)
            .with_gap(10.0)
            .node(),
        ));

        let mut content = vec![
            hero(graphic(IconName::ArrowsRotate), &hero_title, &hero_subtitle),
            if let Some(error) = &snap.error {
                section(summary_rows, error)
            } else {
                group(summary_rows)
            },
        ];

        // On Crystal Linux, show running/pending/installed image slots
        // (`systemd-sysupdate list`) and the last `crystal-update` run.
        if snap.manager == Some(PackageManager::CrystalLinux)
            && let Some(status) = &snap.image_status
        {
            let mut image_rows = Vec::new();
            if let Some(running) = &status.running_version {
                image_rows.push(shown("Running image", running));
            }
            if let Some(pending) = &status.pending_version {
                image_rows.push(row(
                    "Pending image",
                    Row::new(vec![
                        value(format!("{pending} · next restart")),
                        Node::button(
                            Button::new("Restart now")
                                .primary()
                                .disabled(busy)
                                .on_click(Msg::RestartForUpdate),
                        ),
                    ])
                    .with_align(Align::Center)
                    .with_gap(10.0)
                    .node(),
                ));
            }
            let last_run_text = status.last_run.as_ref().map_or_else(
                || "Never".to_owned(),
                crate::updates::LastUpdateRun::summary,
            );
            image_rows.push(shown("Last crystal-update run", &last_run_text));
            for ver in &status.versions {
                image_rows.push(shown(&format!("Image {}", ver.version), ver.status_label()));
            }
            if !image_rows.is_empty() {
                content.push(section(
                    image_rows,
                    "System image versions from systemd-sysupdate. Updates apply to the inactive slot and take effect on restart; individual system packages cannot be removed.",
                ));
            }
        }

        // Pending updates list ("what will be updated" / "what is being updated")
        if !snap.pending.is_empty() {
            let pages = snap.pending.len().div_ceil(PENDING_PER_PAGE);
            let page = self.updates_page.min(pages.saturating_sub(1));
            let mut rows: Vec<Item> = snap
                .pending
                .iter()
                .skip(page * PENDING_PER_PAGE)
                .take(PENDING_PER_PAGE)
                .map(|item| {
                    let mut trailing = vec![value(item.source.label())];
                    // A Flatpak updates on its own, like any package; native
                    // packages only update as a whole system.
                    if let Some(scope) = item.scope {
                        trailing.push(
                            Node::button(Button::new("Update").ghost().disabled(busy).on_click(
                                Msg::UpdateFlatpak {
                                    name: item.name.clone(),
                                    id: item.id.clone(),
                                    scope,
                                },
                            ))
                            .height_px(28.0 * crystal_ui::text::control_scale()),
                        );
                    }
                    detail_row(
                        icon(
                            IconName::ArrowsRotate,
                            if matches!(
                                updates.activity,
                                Activity::Updating | Activity::UpdatingInTerminal
                            ) {
                                ColorToken::Accent
                            } else {
                                ColorToken::Text2
                            },
                        ),
                        &item.name,
                        &format!("{} → {}", item.current, item.available),
                        trailing,
                        None,
                    )
                })
                .collect();
            if pages > 1 {
                let back = Button::new("Back")
                    .disabled(page == 0)
                    .on_click(Msg::UpdatesPage(page.saturating_sub(1)));
                let next = Button::new("Next")
                    .disabled(page + 1 >= pages)
                    .on_click(Msg::UpdatesPage(page + 1));
                rows.push(row(
                    &format!(
                        "Pending updates · {} of {pages} ({} total)",
                        page + 1,
                        snap.pending.len()
                    ),
                    Row::new(vec![Node::button(back), Node::button(next)])
                        .with_gap(6.0)
                        .node(),
                ));
            }
            let note = if matches!(
                updates.activity,
                Activity::Updating | Activity::UpdatingInTerminal
            ) {
                "Packages currently being updated."
            } else {
                "Packages queued for the next update."
            };
            content.push(section(rows, note));
        }

        // Installed packages browser
        if !snap.installed.is_empty() {
            use crate::updates::PackageSource;
            let (sys_count, aur_count, fp_count) = snap.installed_source_counts();
            let mut filter_options: Vec<(&'static str, bool, Msg)> = vec![(
                "All",
                self.installed_filter.is_none(),
                Msg::InstalledFilter(None),
            )];
            for (source, count) in [
                (PackageSource::System, sys_count),
                (PackageSource::Aur, aur_count),
                (PackageSource::Flatpak, fp_count),
            ] {
                if count > 0 {
                    filter_options.push((
                        source.label(),
                        self.installed_filter == Some(source),
                        Msg::InstalledFilter(Some(source)),
                    ));
                }
            }

            let query = self.installed_query.trim();
            let shown_pkg = |pkg: &&crate::updates::InstalledPackage| {
                self.installed_filter
                    .is_none_or(|filter| pkg.source == filter)
                    && (crate::gui::contains_ignore_ascii_case(&pkg.name, query)
                        || crate::gui::contains_ignore_ascii_case(pkg.package_id(), query))
            };
            let filtered_len = if query.is_empty() {
                match self.installed_filter {
                    Some(PackageSource::System) => sys_count,
                    Some(PackageSource::Aur) => aur_count,
                    Some(PackageSource::Flatpak) => fp_count,
                    None => snap.installed.len(),
                }
            } else {
                snap.installed.iter().filter(shown_pkg).count()
            };
            let pages = filtered_len.div_ceil(INSTALLED_PER_PAGE).max(1);
            let page = self.installed_page.min(pages.saturating_sub(1));

            let search = Node::search_field(
                crystal_ui::widgets::SearchField::new(
                    &self.installed_query,
                    "Search installed packages",
                )
                .focused(self.installed_searching),
            )
            .height_px(30.0 * crystal_ui::text::control_scale())
            .fill_width()
            .on_click(Msg::SearchInstalled);
            let mut controls = vec![search];
            if filter_options.len() > 2 {
                controls.push(segmented(filter_options));
            }
            let mut rows = vec![stacked_row(
                "Installed packages",
                crystal_ui::layout::Column::new(controls)
                    .with_gap(8.0)
                    .node(),
            )];
            if filtered_len == 0 {
                rows.push(shown(&format!("No packages match “{query}”"), ""));
            }
            for pkg in snap
                .installed
                .iter()
                .filter(shown_pkg)
                .skip(page * INSTALLED_PER_PAGE)
                .take(INSTALLED_PER_PAGE)
            {
                // The Flatpak filter still names each app's installation.
                let meta = if self.installed_filter.is_none() || pkg.scope.is_some() {
                    if pkg.version.is_empty() {
                        pkg.source_label().to_owned()
                    } else {
                        format!("{} · {}", pkg.version, pkg.source_label())
                    }
                } else if pkg.version.is_empty() {
                    pkg.source.label().to_owned()
                } else {
                    pkg.version.clone()
                };
                // An image's own packages leave only with an update.
                let actions = if is_image && pkg.source == PackageSource::System {
                    Vec::new()
                } else {
                    vec![
                        Node::button(Button::new("Uninstall").ghost().disabled(busy).on_click(
                            Msg::UninstallPackage {
                                name: pkg.name.clone(),
                                id: pkg.package_id().to_owned(),
                                source: pkg.source,
                                scope: pkg.scope,
                            },
                        ))
                        .height_px(28.0 * crystal_ui::text::control_scale()),
                    ]
                };
                rows.push(detail_row(
                    icon(IconName::TableCellsLarge, ColorToken::Text2),
                    &pkg.name,
                    &meta,
                    actions,
                    None,
                ));
            }
            if pages > 1 {
                let back = Button::new("Back")
                    .disabled(page == 0)
                    .on_click(Msg::InstalledPage(page.saturating_sub(1)));
                let next = Button::new("Next")
                    .disabled(page + 1 >= pages)
                    .on_click(Msg::InstalledPage(page + 1));
                rows.push(row(
                    &format!("Installed · {} of {pages} ({filtered_len} shown)", page + 1,),
                    Row::new(vec![Node::button(back), Node::button(next)])
                        .with_gap(6.0)
                        .node(),
                ));
            }
            let note = if is_image {
                format!(
                    "Showing the packages the system image is built with and Flatpak apps ({} total including dependencies). The image is read-only: its packages change only with updates.",
                    snap.total_installed
                )
            } else {
                format!(
                    "Showing explicitly installed packages and Flatpak apps ({} total installed including dependencies).",
                    snap.total_installed
                )
            };
            content.push(section(rows, &note));
        }

        if let Some(section) = self.firmware_section() {
            content.push(section);
        }
        content.push(prefs);
        content
    }

    /// Devices fwupd can update, with an Update button each.
    fn firmware_section(&self) -> Option<Item> {
        use crystal_ui::layout::{Align, Row};
        let firmware = self.hardware.firmware.as_ref()?;
        let Some(snapshot) = firmware.snapshot.as_ref() else {
            return Some(group(vec![shown("Firmware", "Reading devices…")]));
        };
        if !snapshot.available || snapshot.updatable_devices == 0 {
            return None;
        }
        let busy = firmware.busy();
        let mut rows: Vec<Item> = snapshot
            .updates
            .iter()
            .map(|update| {
                let installing = firmware.installing.as_deref() == Some(update.device_id.as_str());
                let subtitle = if installing {
                    "Installing… do not turn off the computer".to_owned()
                } else {
                    format!("{} → {}", update.current, update.available)
                };
                detail_row(
                    icon(
                        IconName::Microchip,
                        if installing {
                            ColorToken::Accent
                        } else {
                            ColorToken::Text2
                        },
                    ),
                    &update.title(),
                    &subtitle,
                    vec![
                        Node::button(
                            Button::new("Update")
                                .ghost()
                                .disabled(busy)
                                .on_click(Msg::UpdateFirmware(update.device_id.clone())),
                        )
                        .height_px(28.0 * crystal_ui::text::control_scale()),
                    ],
                    None,
                )
            })
            .collect();
        if rows.is_empty() {
            rows.push(row(
                "Firmware",
                Row::new(vec![value(if busy {
                    "Checking…".to_owned()
                } else {
                    format!(
                        "{} {} up to date",
                        snapshot.updatable_devices,
                        if snapshot.updatable_devices == 1 {
                            "device"
                        } else {
                            "devices"
                        }
                    )
                })])
                .with_align(Align::Center)
                .node(),
            ));
        }
        Some(section(
            rows,
            "Firmware for the computer and its devices, from the Linux Vendor Firmware Service. Installing asks for an administrator; some updates finish when you restart.",
        ))
    }

    pub(crate) fn datetime_page(&self, c: &Config) -> Vec<Item> {
        let hw = &self.hardware;
        let mut rows = Vec::new();
        let timedate = hw.timedate.as_ref().filter(|t| t.present);
        match timedate {
            Some(timedate) if timedate.can_ntp => {
                rows.push(self.toggle_row("Set time automatically", "auto_time", timedate.ntp))
            }
            Some(_) => rows.push(shown("Set time automatically", "No time service")),
            None => rows.push(shown("Set time automatically", "Unavailable")),
        }
        let local_tz = local_timezone();
        let current = timedate
            .map(|t| t.timezone.as_str())
            .or(local_tz.as_deref())
            .unwrap_or("System local time");
        let mut zones: Vec<&str> = TIME_ZONES.to_vec();
        if !zones.contains(&current) && (timedate.is_some() || local_tz.is_some()) {
            zones.insert(0, current);
        }
        if timedate.is_some() {
            if c.preference("location", "off") == "on" {
                rows.push(self.flag(c, "Set time zone automatically", "auto_timezone", false));
            } else {
                rows.push(shown(
                    "Set time zone automatically",
                    "Needs Location services",
                ));
            }
        }
        if timedate.is_some() && c.preference("auto_timezone", "off") != "on" {
            rows.push(self.choices(
                "Time zone",
                "timezone",
                current,
                zones.into_iter().map(|zone| (zone, zone)),
            ));
        } else {
            rows.push(shown("Time zone", current));
        }
        rows.push(self.flag(c, "24-hour time", "clock_24h", true));
        rows.push(shown(
            "Time",
            hw.clock(c.preference("clock_24h", "on") == "on"),
        ));
        let mut content = vec![section(
            rows,
            "The clock never shows seconds: that would wake the processor every second.",
        )];
        // World clocks for the clock's Today view.
        let clocks: Vec<&str> = c
            .preference("world_clocks", "")
            .split(',')
            .map(str::trim)
            .filter(|zone| !zone.is_empty())
            .collect();
        let mut clock_rows: Vec<Item> = clocks
            .iter()
            .map(|zone| {
                let rest: Vec<&str> = clocks.iter().copied().filter(|z| z != zone).collect();
                action(
                    &zone.rsplit('/').next().unwrap_or(zone).replace('_', " "),
                    "Remove",
                    Msg::Set("world_clocks", rest.join(",")),
                )
            })
            .collect();
        if clocks.len() < 4 {
            let offered: Vec<(&str, String)> = TIME_ZONES
                .iter()
                .copied()
                .filter(|zone| !clocks.contains(zone))
                .map(|zone| {
                    let mut next = clocks.clone();
                    next.push(zone);
                    (zone, next.join(","))
                })
                .collect();
            clock_rows.push(self.choices(
                "Add a world clock",
                "world_clocks",
                "Choose a city",
                offered.iter().map(|(zone, value)| (value.as_str(), *zone)),
            ));
        }
        content.push(section(
            clock_rows,
            "World clocks show in Today, under the clock in the taskbar.",
        ));
        content.push(section(
            vec![self.flag(c, "Show the weather", "weather", false)],
            "Today shows the current weather from Open-Meteo. Turning it on sends your approximate location (rounded to about 10 km) to Open-Meteo when Today opens, at most every 30 minutes.",
        ));
        if let Some(error) = hw
            .timedate
            .as_ref()
            .and_then(|t| t.error.as_ref())
            .or(hw.bus_error.as_ref())
        {
            content.push(footnote(error));
        }
        content
    }

    pub(crate) fn keyboard_page(&self, c: &Config) -> Vec<Item> {
        let pref = |key, default| c.preference(key, default).parse().unwrap_or(0);
        let rate = pref("repeat_rate", crystal_config::DEFAULT_REPEAT_RATE);
        let delay = pref("repeat_delay", crystal_config::DEFAULT_REPEAT_DELAY);
        let catalog = crystal_config::XkbCatalog::load();
        let primary_layout = c.keyboard_layout.split(',').next().unwrap_or("us");
        let layout_label = if c.keyboard_layout.contains(',') {
            c.keyboard_layout.clone()
        } else {
            catalog
                .layout_description(primary_layout)
                .unwrap_or(primary_layout)
                .to_owned()
        };
        let layout_options: Vec<(&str, &str)> = catalog
            .layouts
            .iter()
            .map(|l| (l.description.as_str(), l.code.as_str()))
            .collect();
        let primary_variant = c.keyboard_variant.split(',').next().unwrap_or("");
        let variants = catalog.variants_for(primary_layout);
        let variant_label = if primary_variant.is_empty() {
            "Default"
        } else {
            variants
                .iter()
                .find(|v| v.code == primary_variant)
                .map_or(primary_variant, |v| v.description.as_str())
        };
        let mut variant_options: Vec<(&str, &str)> = vec![("Default", "")];
        variant_options.extend(
            variants
                .iter()
                .map(|v| (v.description.as_str(), v.code.as_str())),
        );
        let compose_opt = c
            .keyboard_options
            .split(',')
            .find(|opt| opt.starts_with("compose:"))
            .unwrap_or("");
        let compose_label = match compose_opt {
            "compose:ralt" => "Right Alt",
            "compose:menu" => "Menu",
            "compose:rctrl" => "Right Ctrl",
            "compose:caps" => "Caps Lock",
            "compose:sclk" => "Scroll Lock",
            "" => "None",
            other => other,
        };
        let mut group_items = vec![
            self.choices(
                "Layout",
                "keyboard",
                &layout_label,
                layout_options.into_iter(),
            ),
            self.choices(
                "Variant",
                "keyboard_variant",
                variant_label,
                variant_options.into_iter(),
            ),
            self.choices(
                "Compose key",
                "keyboard_compose",
                compose_label,
                [
                    ("None", ""),
                    ("Right Alt", "compose:ralt"),
                    ("Menu", "compose:menu"),
                    ("Right Ctrl", "compose:rctrl"),
                    ("Caps Lock", "compose:caps"),
                    ("Scroll Lock", "compose:sclk"),
                ]
                .into_iter(),
            ),
            self.toggle_row(
                "Per-window layout",
                "keyboard_per_window",
                c.keyboard_per_window,
            ),
            self.slider("Key repeat rate", "repeat_rate", rate, |v| {
                percent("repeat_rate", v)
            }),
            self.slider("Delay until repeat", "repeat_delay", delay, |v| {
                percent("repeat_delay", v)
            }),
            shown(
                "Repeat",
                format!(
                    "{} per second after {} ms",
                    crystal_config::repeat_rate_hz(rate),
                    crystal_config::repeat_delay_ms(delay)
                ),
            ),
        ];
        if c.keyboard_layout.contains(',') {
            group_items.insert(1, shown("Active layouts", c.keyboard_layout.clone()));
        }
        let input_method = input_method_rows(self, c);
        let mut items = vec![
            group(group_items),
            section(
                vec![
                    self.choice(
                        "Caps Lock key",
                        "caps_key",
                        c.preference("caps_key", "Caps Lock"),
                        &["Caps Lock", "Escape", "Control"],
                    ),
                    {
                        // Automatic keeps AltGr on layouts that type with
                        // it (UK, German, Polish, ...).
                        const RIGHT_ALT: [(&str, &str); 3] =
                            [("auto", "Automatic"), ("on", "Always"), ("off", "Never")];
                        let current = c.preference("right_alt_super", "auto");
                        let label = RIGHT_ALT
                            .iter()
                            .find(|(id, _)| *id == current)
                            .map_or("Automatic", |(_, label)| label);
                        self.choices(
                            "Right Alt acts as Super",
                            "right_alt_super",
                            label,
                            RIGHT_ALT.iter().copied(),
                        )
                    },
                ],
                "Repeat applies to every app at once. Full XKB layouts, variants, dead keys, Compose, AltGr, and Super+Space switching apply when Crystal runs on its own VT; a nested session follows its host. Right Alt acts as Super automatically only when the layout has no AltGr on it.",
            ),
            section(
                input_method,
                "Fcitx5 or IBus composes Chinese, Japanese, Korean, and other scripts; candidates show under the text cursor. Super+. opens emoji and symbols in any text field; with none, the pick is copied. Password fields never go through the input method.",
            ),
        ];
        for category in ["Desktop & Shell", "Applications", "Windows"] {
            let mut rows = Vec::new();
            for &act in &crystal_config::SHORTCUT_ACTIONS {
                if act.category() != category {
                    continue;
                }
                let binding = match crystal_config::effective_shortcut(&c.shortcuts, act) {
                    Some(combo) => combo.to_string(),
                    None => "Off".into(),
                };
                rows.push(action_sub(
                    act.label(),
                    binding,
                    "Edit…",
                    Msg::EditShortcut(act),
                ));
            }
            if !rows.is_empty() {
                items.push(section(rows, category));
            }
        }
        items.push(group(vec![
            shown("Super+1…9 / Super+Shift+1…9", "Switch or move to workspace"),
            action("Reset all shortcuts", "Reset", Msg::ResetAllShortcuts),
        ]));
        items
    }

    pub(crate) fn mouse_page(&self, c: &Config) -> Vec<Item> {
        let speed = c.preference("pointer_speed", "50").parse().unwrap_or(50);
        let double_click = c
            .preference("double_click", crystal_config::DEFAULT_DOUBLE_CLICK)
            .parse()
            .unwrap_or(50);
        vec![
            group(vec![
                self.slider("Pointer speed", "pointer_speed", speed, |v| {
                    percent("pointer_speed", v)
                }),
                self.flag(c, "Natural scrolling", "natural_scroll", false),
                self.slider("Double-click speed", "double_click", double_click, |v| {
                    percent("double_click", v)
                }),
                shown(
                    "Double click",
                    format!(
                        "Second click within {} ms",
                        crystal_config::double_click_ms(double_click)
                    ),
                ),
            ]),
            section(
                vec![
                    self.flag(c, "Two-finger scrolling", "two_finger_scroll", false),
                    self.flag(c, "Tap to click", "tap_click", true),
                    self.flag(c, "Two-finger click for menus", "two_finger", false),
                ],
                "These apply at once when Crystal runs on its own VT; a nested session follows its host.",
            ),
        ]
    }
}

/// Whether `program` is on the session's `PATH`.
pub(crate) fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .any(|dir| dir.join(program).is_file())
}

/// The engine `crystal-ime` uses for the `input_method` preference (as
/// `crystal_comp::ime::Engine::from_preference` decides it).
pub(crate) fn input_method_engine(preference: &str) -> Option<&'static str> {
    match preference {
        "none" => None,
        "fcitx5" => Some("Fcitx5"),
        "ibus" => Some("IBus"),
        _ if on_path("fcitx5") => Some("Fcitx5"),
        _ if on_path("ibus-daemon") => Some("IBus"),
        _ => None,
    }
}

/// The engine's own settings program, when installed.
pub(crate) fn engine_settings_program(engine: &str) -> Option<&'static str> {
    let program = match engine {
        "Fcitx5" => "fcitx5-configtool",
        "IBus" => "ibus-setup",
        _ => return None,
    };
    on_path(program).then_some(program)
}

fn input_method_rows(refract: &Refract, c: &Config) -> Vec<Item> {
    let preference = c.preference("input_method", "auto");
    let label = match preference {
        "fcitx5" => "Fcitx5",
        "ibus" => "IBus",
        "none" => "None",
        _ => "Automatic",
    };
    let engine = input_method_engine(preference);
    let mut rows = vec![
        refract.choices(
            "Input method",
            "input_method",
            label,
            [
                ("auto", "Automatic"),
                ("fcitx5", "Fcitx5"),
                ("ibus", "IBus"),
                ("none", "None"),
            ]
            .into_iter(),
        ),
        shown(
            "In use",
            match engine {
                Some(engine) => engine.to_owned(),
                None if preference == "none" => "None: keys go straight to apps".into(),
                None => "None installed: only emoji and symbols".into(),
            },
        ),
    ];
    if let Some(program) = engine.and_then(engine_settings_program) {
        rows.push(action(
            "Languages and engines",
            "Open…",
            Msg::OpenEngineSettings(program),
        ));
    }
    rows
}

/// Reads the system timezone directly from `/etc/localtime` (symlink target
/// under `zoneinfo/`) or `/etc/timezone` without requiring `timedated`.
fn local_timezone() -> Option<String> {
    if let Ok(target) = std::fs::read_link("/etc/localtime")
        && let Some(zone) = parse_zoneinfo_link(&target)
    {
        return Some(zone);
    }
    std::fs::read_to_string("/etc/timezone")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && s.len() <= 64 && !s.contains(".."))
}

fn parse_zoneinfo_link(target: &std::path::Path) -> Option<String> {
    let text = target.to_str()?;
    let idx = text.find("zoneinfo/")?;
    let zone = text[idx + "zoneinfo/".len()..].trim_matches('/');
    (!zone.is_empty() && zone.len() <= 64 && !zone.contains("..")).then(|| zone.to_owned())
}

#[cfg(test)]
mod local_tz_tests {
    use super::parse_zoneinfo_link;
    use std::path::Path;

    #[test]
    fn parses_localtime_zoneinfo_symlink_directly() {
        assert_eq!(
            parse_zoneinfo_link(Path::new("/usr/share/zoneinfo/America/New_York")).as_deref(),
            Some("America/New_York")
        );
        assert_eq!(
            parse_zoneinfo_link(Path::new("../usr/share/zoneinfo/UTC")).as_deref(),
            Some("UTC")
        );
        assert_eq!(
            parse_zoneinfo_link(Path::new("/usr/share/zoneinfo/../etc/passwd")),
            None
        );
    }
}
