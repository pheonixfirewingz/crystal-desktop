use crystal_config::Config;
use crystal_sys::fd::AsFd;
use crystal_sys::{power, route, time, uevent};
use crystal_ui::{Redraw, Source, SourceSet, pulse, wifi};
use std::io;

const WPA_COMMAND: u32 = 1;
const WPA_EVENTS: u32 = 2;
const ROUTE: u32 = 3;
const POWER: u32 = 4;
const PULSE: u32 = 5;
const BLUEZ: u32 = 6;

#[derive(Default)]
pub struct Hardware {
    page: &'static str,
    wifi_enabled: bool,
    pub bluetooth: Option<crystal_ui::dbus::Bluetooth>,
    pub bluetooth_error: Option<String>,
    wifi: Option<Wireless>,
    pub ssid: Option<String>,
    pub networks: Vec<Network>,
    pub known_networks: usize,
    profiles: Vec<(u32, String)>,
    pub wifi_error: Option<String>,
    routes: Option<route::Monitor>,
    links: Vec<route::Link>,
    pub hostname: String,
    pub apps: Vec<crystal_ui::apps::AppEntry>,
    power_events: Option<uevent::UeventSocket>,
    pub battery: Option<power::Battery>,
    pub brightness: Option<u8>,
    pulse_events: Option<pulse::Subscription>,
    pub sink: Option<pulse::SinkState>,
    local_time: Option<time::LocalTime>,
    pub viewport: (u32, u32),
}

pub struct Network {
    pub bssid: String,
    pub name: String,
    pub signal: u8,
    pub secured: bool,
}

#[derive(Clone, Copy)]
enum Reply {
    Status,
    Known,
    Scan,
    Results,
    Join,
}

struct Wireless {
    commands: wifi::Control,
    events: wifi::Control,
    pending: std::collections::VecDeque<Reply>,
    scanning: bool,
}

impl Drop for Wireless {
    fn drop(&mut self) {
        if self.scanning {
            let _ = self.commands.send("ABORT_SCAN");
        }
        let _ = self.events.send("DETACH");
    }
}

impl Wireless {
    fn open() -> io::Result<Self> {
        let (commands, path) = wifi::Control::open()?;
        let events = wifi::Control::connect(&path)?;
        events.send("ATTACH")?;
        let mut wlan = Self {
            commands,
            events,
            pending: Default::default(),
            scanning: false,
        };
        wlan.send("STATUS", Reply::Status)?;
        wlan.send("LIST_NETWORKS", Reply::Known)?;
        Ok(wlan)
    }

    fn send(&mut self, command: &str, reply: Reply) -> io::Result<()> {
        if self.pending.len() >= 12 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "Wi-Fi control queue is full",
            ));
        }
        self.commands.send(command)?;
        self.pending.push_back(reply);
        Ok(())
    }
}

impl Hardware {
    pub fn show(&mut self, page: &'static str, config: &Config) {
        if self.page == page {
            self.refresh_config(config);
            return;
        }
        let viewport = self.viewport;
        *self = Self {
            page,
            viewport,
            ..Self::default()
        };
        if matches!(page, "notifications" | "defaults") {
            self.apps = crystal_ui::apps::discover_apps();
        }
        if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
            return;
        }
        match page {
            "bluetooth" => match crystal_ui::dbus::Bluetooth::open(config.quick.bluetooth) {
                Ok(bluetooth) => self.bluetooth = Some(bluetooth),
                Err(error) => self.bluetooth_error = Some(error.to_string()),
            },
            "network" => {
                self.routes = route::Monitor::open().ok();
                self.links = route::links().unwrap_or_default();
                self.hostname = route::hostname().unwrap_or_else(|_| "Unavailable".into());
            }
            "battery" | "display" => {
                self.power_events = uevent::UeventSocket::open().ok();
                self.read_power();
            }
            "sound" => {
                self.pulse_events = pulse::Subscription::connect().ok();
                self.sink = pulse::read_default_sink().ok();
            }
            "datetime" | "language" => self.read_clock(),
            _ => {}
        }
        self.refresh_config(config);
    }

    pub fn refresh_config(&mut self, config: &Config) {
        if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
            return;
        }
        if let Some(bluetooth) = &mut self.bluetooth
            && let Err(error) = bluetooth.set_enabled(config.quick.bluetooth)
        {
            self.bluetooth_error = Some(error.to_string());
            self.bluetooth = None;
        }
        let enabled = self.page == "wifi" && config.quick.wifi;
        if self.wifi_enabled != enabled {
            self.wifi_enabled = enabled;
            self.wifi = if enabled { Wireless::open().ok() } else { None };
            self.ssid = None;
            self.known_networks = 0;
            self.networks.clear();
        }
    }

    pub fn set_output(&mut self, key: &str, config: &Config) -> io::Result<()> {
        if std::env::var_os("CRYSTAL_DETERMINISTIC").is_some() {
            return Ok(());
        }
        match key {
            "volume" => {
                if let Some(sink) = &self.sink {
                    pulse::set_volume(sink, u32::from(config.quick.volume))?;
                    self.sink = pulse::read_default_sink().ok();
                }
            }
            "mute" => {
                if let Some(sink) = &self.sink {
                    pulse::set_muted(sink, config.preference("mute", "off") == "on")?;
                    self.sink = pulse::read_default_sink().ok();
                }
            }
            "brightness" if self.brightness.is_some() => {
                power::set_brightness(config.quick.brightness)?;
                self.brightness = power::brightness();
            }
            _ => {}
        }
        Ok(())
    }

    pub fn toggle_bluetooth_device(&mut self, path: &str) -> io::Result<()> {
        let bluetooth = self
            .bluetooth
            .as_mut()
            .ok_or_else(|| io::Error::other("Bluetooth is unavailable"))?;
        bluetooth.toggle_device(path)
    }

    pub fn read_clock(&mut self) {
        self.local_time = time::local_time();
    }

    pub fn time(&self) -> Option<time::LocalTime> {
        self.local_time
    }

    pub fn clock(&self, h24: bool) -> String {
        self.local_time.map_or_else(
            || "Unavailable".into(),
            |local| {
                if h24 {
                    format!("{:02}:{:02}", local.hour, local.minute)
                } else {
                    format!(
                        "{}:{:02} {}",
                        (local.hour + 11) % 12 + 1,
                        local.minute,
                        if local.hour < 12 { "AM" } else { "PM" }
                    )
                }
            },
        )
    }

    pub fn display(&self) -> String {
        format!("{} × {}", self.viewport.0, self.viewport.1)
    }

    pub fn ethernet(&self) -> &str {
        if self.links.iter().any(|link| link.ethernet && link.up) {
            "Connected"
        } else if self.links.iter().any(|link| link.ethernet) {
            "Disconnected"
        } else {
            "No Ethernet interface"
        }
    }

    pub fn address(&self) -> String {
        self.links
            .iter()
            .filter(|link| link.up)
            .flat_map(|link| &link.addresses)
            .max_by_key(|ip| ip.is_ipv4())
            .map_or_else(|| "—".into(), ToString::to_string)
    }

    fn read_power(&mut self) {
        if self.page == "battery" {
            self.battery = power::battery();
        }
        if self.page == "display" {
            self.brightness = power::brightness();
        }
    }

    pub fn sources<'a>(&'a self, sources: &mut SourceSet<'a>) {
        if let Some(wifi) = &self.wifi {
            sources.push(Source::new(WPA_COMMAND, wifi.commands.as_fd()));
            sources.push(Source::new(WPA_EVENTS, wifi.events.as_fd()));
        }
        if let Some(monitor) = &self.routes {
            sources.push(Source::new(ROUTE, monitor.as_fd()));
        }
        if let Some(events) = &self.power_events {
            sources.push(Source::new(POWER, events.as_fd()));
        }
        if let Some(bluetooth) = &self.bluetooth {
            sources.push(Source::new(BLUEZ, bluetooth.as_fd()));
        }
        if let Some(events) = &self.pulse_events {
            sources.push(Source::new(PULSE, events.as_fd()));
        }
    }

    pub fn ready(&mut self, id: u32) -> Redraw {
        match id {
            BLUEZ => {
                let Some(bluetooth) = &mut self.bluetooth else {
                    return Redraw::None;
                };
                match bluetooth
                    .ready()
                    .and_then(|changed| bluetooth.flush_refresh().map(|()| changed))
                {
                    Ok(false) => return Redraw::None,
                    Ok(true) => {}
                    Err(error) => {
                        self.bluetooth_error = Some(error.to_string());
                        self.bluetooth = None;
                    }
                }
            }
            WPA_COMMAND | WPA_EVENTS => match self.wifi_event(id) {
                Ok(false) => return Redraw::None,
                Ok(true) => {}
                Err(_) => {
                    self.wifi = None;
                    self.networks.clear();
                    self.ssid = None;
                }
            },
            ROUTE => match self.routes.as_mut().map(route::Monitor::changed) {
                Some(Ok(true)) => self.links = route::links().unwrap_or_default(),
                Some(Err(_)) => self.routes = None,
                _ => return Redraw::None,
            },
            POWER => {
                let mut changed = false;
                for _ in 0..64 {
                    match self.power_events.as_mut().map(uevent::UeventSocket::read) {
                        Some(Ok(Some(event))) => {
                            changed |= (event.subsystem == "power_supply" && self.page == "battery")
                                || (event.subsystem == "backlight" && self.page == "display")
                        }
                        Some(Err(_)) => {
                            self.power_events = None;
                            break;
                        }
                        _ => break,
                    }
                }
                if !changed {
                    return Redraw::None;
                }
                self.read_power();
            }
            PULSE => match self.pulse_events.as_mut().map(pulse::Subscription::drain) {
                Some(Ok(true)) => self.sink = pulse::read_default_sink().ok(),
                Some(Err(_)) => {
                    self.pulse_events = None;
                    self.sink = None;
                }
                _ => return Redraw::None,
            },
            _ => return Redraw::None,
        }
        Redraw::View
    }

    pub fn join(&mut self, bssid: &str) -> io::Result<()> {
        let network = self
            .networks
            .iter()
            .find(|net| net.bssid == bssid)
            .ok_or_else(|| io::Error::other("Network is no longer available"))?;
        let name = network.name.clone();
        self.join_named(&name)
    }

    pub fn join_named(&mut self, name: &str) -> io::Result<()> {
        let wireless = self
            .wifi
            .as_mut()
            .ok_or_else(|| io::Error::other("Wi-Fi is unavailable"))?;
        let (id, _) = wireless_profiles(&self.profiles)
            .find(|(_, saved)| *saved == name)
            .ok_or_else(|| io::Error::other("This network needs a saved Wi-Fi profile"))?;
        wireless.send(&format!("SELECT_NETWORK {id}"), Reply::Join)
    }

    fn wifi_event(&mut self, id: u32) -> io::Result<bool> {
        let Some(wlan) = &mut self.wifi else {
            return Ok(false);
        };
        let mut bytes = [0; 16_384];
        if id == WPA_EVENTS {
            let Some(length) = wlan.events.receive(&mut bytes)? else {
                return Ok(false);
            };
            let event = String::from_utf8_lossy(&bytes[..length]);
            if event.trim() == "OK" {
                wlan.send("SCAN", Reply::Scan)?;
                wlan.send("SCAN_RESULTS", Reply::Results)?;
            } else if event.contains("CTRL-EVENT-SCAN-RESULTS") {
                wlan.scanning = false;
                wlan.send("SCAN_RESULTS", Reply::Results)?;
            } else if event.contains("CTRL-EVENT-CONNECTED")
                || event.contains("CTRL-EVENT-DISCONNECTED")
            {
                wlan.send("STATUS", Reply::Status)?;
            }
            return Ok(false);
        }
        let Some(length) = wlan.commands.receive(&mut bytes)? else {
            return Ok(false);
        };
        let response = String::from_utf8_lossy(&bytes[..length]);
        match wlan.pending.pop_front() {
            Some(Reply::Status) => self.ssid = wifi::connected_ssid(&response),
            Some(Reply::Known) => {
                self.profiles = response
                    .lines()
                    .skip(1)
                    .take(128)
                    .filter_map(|line| {
                        let mut fields = line.split('\t');
                        Some((fields.next()?.parse().ok()?, fields.next()?.to_owned()))
                    })
                    .collect();
                self.known_networks = self.profiles.len();
            }
            Some(Reply::Scan) => {
                wlan.scanning = response.trim() == "OK";
                return Ok(false);
            }
            Some(Reply::Results) => {
                self.networks = response
                    .lines()
                    .skip(1)
                    .take(64)
                    .filter_map(network)
                    .collect();
                self.networks
                    .sort_by_key(|network| std::cmp::Reverse(network.signal));
            }
            Some(Reply::Join) => {
                if response.trim() == "OK" {
                    wlan.send("STATUS", Reply::Status)?;
                } else {
                    self.wifi_error = Some("The supplicant rejected the connection request".into());
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

fn wireless_profiles(profiles: &[(u32, String)]) -> impl Iterator<Item = (u32, &str)> {
    profiles.iter().map(|(id, name)| (*id, name.as_str()))
}

fn network(line: &str) -> Option<Network> {
    let mut parts = line.splitn(5, '\t');
    let bssid = parts.next()?;
    if bssid.len() != 17 || !bssid.bytes().all(|b| b == b':' || b.is_ascii_hexdigit()) {
        return None;
    }
    parts.next()?;
    let dbm = parts.next()?.parse::<i16>().ok()?;
    let flags = parts.next()?;
    let name = parts.next()?;
    if name.is_empty() {
        return None;
    }
    Some(Network {
        bssid: bssid.into(),
        name: name.chars().take(128).collect(),
        signal: match dbm {
            -55.. => 4,
            -67..=-56 => 3,
            -78..=-68 => 2,
            _ => 1,
        },
        secured: flags.contains("WPA") || flags.contains("WEP") || flags.contains("RSN"),
    })
}
