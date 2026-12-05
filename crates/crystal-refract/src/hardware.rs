//! Live system state behind Refract's pages. Each page opens only the
//! services it shows, and everything is dropped when the page changes, so a
//! closed page holds no connection and wakes nothing.
use crate::gui::Page;
use crystal_config::Config;
use crystal_sys::fd::AsFd;
use crystal_sys::rfkill::{RadioKind, Rfkill};
use crystal_sys::{power, route, time, uevent};
use crystal_ui::dbus::bluez::Bluetooth;
use crystal_ui::dbus::nm::{Join, NetworkManager, Primary};
use crystal_ui::dbus::system::TimeDate;
use crystal_ui::dbus::{Bus, BusKind};
use crystal_ui::task::Task;
use crystal_ui::{Redraw, Source, SourceSet, pulse};
use std::io;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const BUS: u32 = 1;
const ROUTE: u32 = 3;
const POWER: u32 = 4;
const PULSE: u32 = 5;
const RFKILL: u32 = 6;
const STORAGE: u32 = 7;
const UPDATES: u32 = 8;
const APPS: u32 = 9;
const METER: u32 = 10;
const ACCOUNTS: u32 = 11;
const ACCOUNT_JOB: u32 = 12;
const PRIVACY: u32 = 13;
const PRIVACY_JOB: u32 = 14;
const PRINTING: u32 = 15;
const PRINTING_JOB: u32 = 16;
const POWER_POLICY: u32 = 17;
const POWER_JOB: u32 = 18;
const DEFAULTS: u32 = 19;
const DEFAULTS_JOB: u32 = 20;
const FINGERPRINT: u32 = 21;
const FINGERPRINT_JOB: u32 = 22;
const FINGERPRINT_ENROL: u32 = 23;
const FIRMWARE: u32 = 24;
const FIRMWARE_JOB: u32 = 25;
const THUNDERBOLT: u32 = 26;
const THUNDERBOLT_JOB: u32 = 27;
const PRINTING_BUS: u32 = 28;
const VPN_IMPORT: u32 = 29;

/// App volume sliders and card profile choices the Sound page shows at
/// most. Their keys name a position in [`pulse::Mixer::streams`] and
/// [`Hardware::cards`].
pub const APP_SLOTS: usize = 8;
pub const CARD_SLOTS: usize = 4;

const SLIDER_PREVIEW_INTERVAL: Duration = Duration::from_millis(25);

/// Starts importing a VPN file with `nmcli` on a short-lived thread:
/// NetworkManager has no D-Bus call for it, and each VPN plugin parses its
/// own format.
fn start_vpn_import(path: std::path::PathBuf) -> io::Result<Task<Result<String, String>>> {
    let kind = vpn_file_kind(&path).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a WireGuard (.conf), OpenVPN (.ovpn), or Cisco (.pcf) file",
        )
    })?;
    Task::spawn("refract-vpn-import", move || run_import(kind, &path))
}

/// The `nmcli connection import` type of a VPN file.
pub fn vpn_file_kind(path: &std::path::Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "conf" => Some("wireguard"),
        "ovpn" => Some("openvpn"),
        "pcf" => Some("vpnc"),
        _ => None,
    }
}

fn run_import(kind: &str, path: &std::path::Path) -> Result<String, String> {
    let mut command = std::process::Command::new("nmcli");
    command
        .args(["connection", "import", "type", kind, "file"])
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = crystal_sys::process::spawn(&mut command)
        .and_then(std::process::Child::wait_with_output)
        .map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => "nmcli is not installed".to_owned(),
            _ => format!("Could not import the VPN: {error}"),
        })?;
    let text = |bytes: &[u8]| {
        String::from_utf8_lossy(bytes)
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect::<String>()
    };
    if output.status.success() {
        // "Connection 'name' (uuid) successfully added."
        let out = text(&output.stdout);
        let name = out.split('\'').nth(1).unwrap_or("the VPN");
        Ok(format!("Added {name}."))
    } else {
        let error = text(&output.stderr);
        let error = error.strip_prefix("Error: ").unwrap_or(&error);
        Err(if error.is_empty() {
            "Could not import the VPN".into()
        } else if kind != "wireguard" && error.contains("plugin") {
            format!("{error}. Install the NetworkManager {kind} plugin.")
        } else {
            error.to_owned()
        })
    }
}

#[derive(Default)]
pub struct Hardware {
    page: Option<Page>,
    bus: Option<Bus>,
    pub wifi: Option<NetworkManager>,
    pub bluetooth: Option<Bluetooth>,
    pub timedate: Option<TimeDate>,
    /// Why the system bus or a service is unavailable.
    pub bus_error: Option<String>,
    rfkill: Option<Rfkill>,
    routes: Option<route::Monitor>,
    links: Vec<route::Link>,
    pub hostname: String,
    pub apps: Vec<crystal_ui::apps::AppEntry>,
    /// Scans `.desktop` files off the event loop, so opening Notifications
    /// or Default Apps renders at once.
    apps_loader: Option<Task<Vec<crystal_ui::apps::AppEntry>>>,
    power_events: Option<uevent::UeventSocket>,
    pub battery: Option<power::Battery>,
    pub charge_limit: Option<power::ChargeLimit>,
    pub platform_profile: Option<power::PlatformProfile>,
    pub efficiency_cores: usize,
    pub brightness: Option<u8>,
    pulse_events: Option<pulse::Subscription>,
    pub mixer: Option<pulse::Mixer>,
    pub mixer_error: Option<String>,
    /// Sound cards with a profile to choose, re-read only on card events.
    pub cards: Vec<pulse::Card>,
    /// The microphone test: a record stream that runs only while the
    /// Sound page asks for it.
    meter: Option<pulse::LevelMeter>,
    /// The newest microphone peak (0–1) while the test runs.
    pub level: Option<f32>,
    last_preview: Option<Instant>,
    local_time: Option<time::LocalTime>,
    pub native_mode: Option<String>,
    /// The connected display's EDID (name, HDR support), read with the
    /// Displays page.
    pub display_edid: Option<crystal_renderer::color::EdidInfo>,
    /// ICC profiles installed for displays, listed with the Displays page.
    pub icc_profiles: Vec<std::path::PathBuf>,
    pub viewport: (u32, u32),
    pub storage: Option<crate::storage::Storage>,
    pub storage_status: Option<String>,
    pub updates: Option<crate::updates::Updates>,
    pub firmware: Option<crate::firmware::Firmware>,
    pub updates_status: Option<String>,
    pub accounts: Option<crate::accounts::Accounts>,
    pub fingerprint: Option<crate::fingerprint::Fingerprint>,
    pub privacy: Option<crate::privacy::Privacy>,
    pub thunderbolt: Option<crate::thunderbolt::Thunderbolt>,
    pub printing: Option<crate::printing::Printing>,
    pub power: Option<crate::power::Power>,
    pub defaults: Option<crate::defaults::Defaults>,
    vpn_import: Option<Task<Result<String, String>>>,
    /// The last VPN import's outcome, for the Network page.
    pub vpn_status: Option<String>,
}

fn deterministic() -> bool {
    std::env::var_os("CRYSTAL_DETERMINISTIC").is_some()
}

impl Hardware {
    pub fn show(&mut self, page: Option<Page>) {
        if self.page == page {
            return;
        }
        // Replacing the state drops the old page's services (see `Drop`).
        let mut fresh = Self::default();
        fresh.page = page;
        fresh.viewport = self.viewport;
        *self = fresh;
        let Some(page) = page else {
            return;
        };
        if matches!(page, Page::Notifications | Page::Defaults | Page::Privacy) {
            if deterministic() {
                self.apps = crystal_ui::apps::discover_apps();
            } else {
                self.apps_loader =
                    Task::spawn("refract-apps", crystal_ui::apps::discover_apps).ok();
            }
        }
        if deterministic() {
            return;
        }
        match page {
            Page::Wifi => {
                self.rfkill = Rfkill::open().ok();
                self.open_bus(|bus, hardware| {
                    let mut nm = NetworkManager::full();
                    nm.start(bus)?;
                    hardware.wifi = Some(nm);
                    Ok(())
                });
            }
            Page::Bluetooth => {
                self.rfkill = Rfkill::open().ok();
                self.open_bus(|bus, hardware| {
                    let mut bluetooth = Bluetooth::full();
                    bluetooth.start(bus)?;
                    hardware.bluetooth = Some(bluetooth);
                    Ok(())
                });
            }
            Page::Network => {
                self.rfkill = Rfkill::open().ok();
                self.routes = route::Monitor::open().ok();
                self.links = route::links().unwrap_or_default();
                self.hostname = route::hostname().unwrap_or_else(|_| "Unavailable".into());
                self.open_bus(|bus, hardware| {
                    let mut nm = NetworkManager::network();
                    nm.start(bus)?;
                    hardware.wifi = Some(nm);
                    Ok(())
                });
            }
            Page::Battery => {
                self.power = Some(crate::power::Power::open());
                self.power_events = uevent::UeventSocket::open().ok();
                self.read_power();
            }
            Page::Display => {
                self.power_events = uevent::UeventSocket::open().ok();
                self.native_mode = native_mode();
                self.display_edid = display_edid();
                self.icc_profiles = crystal_config::installed_icc_profiles();
                self.read_power();
                // logind sets the backlight when sysfs is not writable.
                if power::backlight().is_some_and(|backlight| !backlight.writable) {
                    self.open_bus(|_, _| Ok(()));
                }
            }
            Page::Sound => {
                self.pulse_events = pulse::Subscription::connect_detailed().ok();
                self.read_mixer();
                self.read_cards();
            }
            Page::DateTime => {
                self.read_clock();
                self.open_bus(|bus, hardware| {
                    let mut timedate = TimeDate::default();
                    timedate.start(bus)?;
                    hardware.timedate = Some(timedate);
                    Ok(())
                });
            }
            Page::Language => self.read_clock(),
            Page::Storage => self.storage = crate::storage::Storage::open(),
            Page::Updates => {
                self.updates = crate::updates::Updates::open();
                self.firmware = Some(crate::firmware::Firmware::open());
            }
            Page::Users => {
                self.accounts = Some(crate::accounts::Accounts::open());
                self.fingerprint = Some(crate::fingerprint::Fingerprint::open());
            }
            Page::Privacy => {
                self.privacy = Some(crate::privacy::Privacy::open());
                self.thunderbolt = Some(crate::thunderbolt::Thunderbolt::open());
            }
            Page::Printers => self.printing = Some(crate::printing::Printing::open()),
            Page::Defaults => self.defaults = Some(crate::defaults::Defaults::open()),
            Page::Notifications
            | Page::Appearance
            | Page::Windows
            | Page::Wallpaper
            | Page::Accessibility
            | Page::Keyboard
            | Page::Mouse
            | Page::Startup
            | Page::About => {}
        }
    }

    fn open_bus(&mut self, start: impl FnOnce(&mut Bus, &mut Self) -> io::Result<()>) {
        let result = Bus::open(BusKind::System).and_then(|mut bus| {
            start(&mut bus, self)?;
            Ok(bus)
        });
        match result {
            Ok(bus) => self.bus = Some(bus),
            Err(error) => self.bus_error = Some(format!("The system bus is unavailable: {error}")),
        }
    }

    /// Leaves services as the page found them (discoverability, pending
    /// pairing questions).
    pub fn close(&mut self) {
        if let (Some(bluetooth), Some(bus)) = (&mut self.bluetooth, &mut self.bus) {
            bluetooth.stop(bus);
        }
    }

    pub fn read_mixer(&mut self) {
        match pulse::Mixer::read_detailed() {
            Ok(mixer) => {
                self.mixer = Some(mixer);
                self.mixer_error = None;
            }
            Err(error) => {
                self.mixer = None;
                self.mixer_error = Some(error.to_string());
            }
        }
    }

    fn read_cards(&mut self) {
        self.cards = pulse::read_cards().unwrap_or_default();
    }

    /// Starts or stops the microphone test on the current input.
    pub fn toggle_meter(&mut self) -> io::Result<()> {
        if self.meter.take().is_some() {
            self.level = None;
            return Ok(());
        }
        self.start_meter()
    }

    fn start_meter(&mut self) -> io::Result<()> {
        if deterministic() {
            self.level = Some(0.0);
            return Ok(());
        }
        let source = self
            .mixer
            .as_ref()
            .and_then(pulse::Mixer::source)
            .ok_or_else(|| io::Error::other("There is no microphone to test"))?;
        self.meter = Some(pulse::LevelMeter::start(&source.name)?);
        self.level = Some(0.0);
        Ok(())
    }

    /// Whether `key` is a sound setting the audio server keeps itself, so
    /// it is applied by [`Self::set_sound`] and never written to config.
    pub fn is_sound_key(key: &str) -> bool {
        matches!(key, "mute" | "input_mute" | "input_volume" | "balance")
            || key.starts_with("app_volume_")
            || key.starts_with("card_profile_")
    }

    /// Applies a sound setting from a switch, released slider, or choice.
    pub fn set_sound(&mut self, key: &str, value: &str) -> io::Result<()> {
        if deterministic() {
            return Ok(());
        }
        let Some(mixer) = &self.mixer else {
            return Err(io::Error::other("The audio server is not running"));
        };
        let on = value == "on";
        let level = || value.parse::<u32>().unwrap_or(0).min(100);
        match key {
            "mute" => {
                if let Some(sink) = mixer.sink() {
                    pulse::set_muted(&sink_state(sink), on)?;
                }
            }
            "input_mute" => {
                if let Some(source) = mixer.source() {
                    pulse::set_source_muted(source, on)?;
                }
            }
            "input_volume" => {
                if let Some(source) = mixer.source() {
                    pulse::set_source_volume(source, level())?;
                }
            }
            "balance" => {
                if let Some(sink) = mixer.sink() {
                    pulse::set_sink_balance(sink, balance(level()))?;
                }
            }
            _ => {
                if let Some(stream) = slot(key, "app_volume_").and_then(|i| mixer.streams.get(i)) {
                    pulse::set_stream_volume(stream, level())?;
                } else if let Some(card) =
                    slot(key, "card_profile_").and_then(|i| self.cards.get(i))
                {
                    pulse::set_card_profile(card, value)?;
                    self.read_cards();
                }
            }
        }
        self.read_mixer();
        Ok(())
    }

    /// Applies a slider or switch that has a live consumer.
    pub fn set_output(&mut self, key: &str, config: &Config) -> io::Result<()> {
        if deterministic() {
            return Ok(());
        }
        match key {
            "volume" => {
                if let Some(sink) = self.mixer.as_ref().and_then(pulse::Mixer::sink) {
                    let state = sink_state(sink);
                    pulse::set_volume(&state, u32::from(config.quick.volume))?;
                    let muted = state.muted;
                    self.read_mixer();
                    if !muted && config.preference("volume_feedback", "on") == "on" {
                        crystal_ui::sound::play_feedback()?;
                    }
                }
            }
            // Choosing an alert or turning feedback on plays it.
            "alert_sound" => {
                crystal_ui::sound::Alert::from_preference(config.preference("alert_sound", ""))
                    .play()?;
            }
            "volume_feedback" if config.preference("volume_feedback", "on") == "on" => {
                crystal_ui::sound::play_feedback()?;
            }
            "brightness" if self.brightness.is_some() => {
                crystal_ui::dbus::system::set_brightness(
                    self.bus.as_mut(),
                    config.quick.brightness,
                )?;
                self.brightness = Some(config.quick.brightness);
            }
            "charge_limit" => {
                power::set_charge_limit(config.preference("charge_limit", "off") == "on")?;
                self.charge_limit = power::charge_limit();
            }
            _ => {}
        }
        Ok(())
    }

    /// Applies a volume slider while it is dragged; the configuration is
    /// written when it is released. Throttled to avoid flooding PulseAudio IPC
    /// on high-rate pointer motion.
    pub fn preview_level(&mut self, key: &str, percent: u8) -> io::Result<()> {
        if deterministic() {
            return Ok(());
        }
        let now = Instant::now();
        if self
            .last_preview
            .is_some_and(|prev| now.saturating_duration_since(prev) < SLIDER_PREVIEW_INTERVAL)
        {
            return Ok(());
        }
        let Some(mixer) = &self.mixer else {
            return Ok(());
        };
        self.last_preview = Some(now);
        match key {
            "volume" => {
                if let Some(sink) = mixer.sink() {
                    pulse::set_volume(&sink_state(sink), u32::from(percent))?;
                }
            }
            "input_volume" => {
                if let Some(source) = mixer.source() {
                    pulse::set_source_volume(source, u32::from(percent))?;
                }
            }
            "balance" => {
                if let Some(sink) = mixer.sink() {
                    pulse::set_sink_balance(sink, balance(u32::from(percent)))?;
                }
            }
            _ => {
                if let Some(stream) = slot(key, "app_volume_").and_then(|i| mixer.streams.get(i)) {
                    pulse::set_stream_volume(stream, u32::from(percent))?;
                }
            }
        }
        Ok(())
    }

    pub fn set_output_device(&mut self, name: &str) -> io::Result<()> {
        pulse::set_default_sink(name)?;
        self.read_mixer();
        Ok(())
    }

    pub fn set_input_device(&mut self, name: &str) -> io::Result<()> {
        pulse::set_default_source(name)?;
        self.read_mixer();
        // The test follows the new microphone.
        if self.meter.take().is_some() {
            self.start_meter()?;
        }
        Ok(())
    }

    fn with_bus<T>(
        &mut self,
        action: impl FnOnce(&mut Bus, &mut Self) -> io::Result<T>,
    ) -> io::Result<T> {
        let mut bus = self
            .bus
            .take()
            .ok_or_else(|| io::Error::other("The system bus is unavailable"))?;
        let result = action(&mut bus, self);
        self.bus = Some(bus);
        result
    }

    /// Switches Wi-Fi through NetworkManager, lifting an rfkill block first.
    pub fn set_wifi(&mut self, on: bool) -> io::Result<()> {
        if deterministic() {
            return Ok(());
        }
        if on {
            self.unblock(RadioKind::Wlan)?;
        }
        self.with_bus(|bus, hardware| match &mut hardware.wifi {
            Some(nm) => nm.set_enabled(bus, on),
            None => Ok(()),
        })
    }

    pub fn set_bluetooth(&mut self, on: bool) -> io::Result<()> {
        if deterministic() {
            return Ok(());
        }
        self.with_bus(|bus, hardware| match &mut hardware.bluetooth {
            Some(bluetooth) => bluetooth.set_powered(bus, on),
            None => Ok(()),
        })
    }

    fn unblock(&mut self, kind: RadioKind) -> io::Result<()> {
        if let Some(rfkill) = &mut self.rfkill
            && rfkill
                .radios()
                .iter()
                .any(|radio| radio.kind == kind && radio.soft_blocked)
        {
            rfkill.set_blocked(Some(kind), false)?;
        }
        Ok(())
    }

    /// Airplane mode: every radio soft-blocked.
    pub fn airplane(&self) -> Option<bool> {
        let radios = self.rfkill.as_ref()?.radios();
        (!radios.is_empty()).then(|| radios.iter().all(|radio| radio.soft_blocked))
    }

    pub fn set_airplane(&mut self, on: bool) -> io::Result<()> {
        if deterministic() {
            return Ok(());
        }
        let rfkill = self
            .rfkill
            .as_mut()
            .ok_or_else(|| io::Error::other("Radio switches are unavailable"))?;
        rfkill.set_blocked(None, on)
    }

    /// A hardware switch blocks this kind of radio.
    pub fn hard_blocked(&self, kind: RadioKind) -> bool {
        self.rfkill.as_ref().is_some_and(|rfkill| {
            rfkill
                .radios()
                .iter()
                .any(|radio| radio.kind == kind && radio.hard_blocked)
        })
    }

    pub fn soft_blocked(&self, kind: RadioKind) -> bool {
        self.rfkill.as_ref().is_some_and(|rfkill| {
            rfkill
                .radios()
                .iter()
                .any(|radio| radio.kind == kind && radio.soft_blocked)
        })
    }

    pub fn join(
        &mut self,
        ssid: &str,
        secret: crystal_ui::dbus::nm::Secret<'_>,
        hidden: bool,
        hint: Option<crystal_ui::dbus::nm::Security>,
    ) -> io::Result<Join> {
        self.with_bus(|bus, hardware| match &mut hardware.wifi {
            Some(nm) => nm.join(bus, ssid, secret, hidden, hint),
            None => Err(io::Error::other("NetworkManager is unavailable")),
        })
    }

    fn with_nm(
        &mut self,
        action: impl FnOnce(&mut Bus, &mut NetworkManager) -> io::Result<()>,
    ) -> io::Result<()> {
        if deterministic() {
            return Ok(());
        }
        self.with_bus(|bus, hardware| match &mut hardware.wifi {
            Some(nm) => action(bus, nm),
            None => Err(io::Error::other("NetworkManager is unavailable")),
        })
    }

    pub fn set_vpn(&mut self, path: &str, on: bool) -> io::Result<()> {
        self.with_nm(|bus, nm| nm.set_vpn(bus, path, on))
    }

    pub fn remove_vpn(&mut self, path: &str) -> io::Result<()> {
        self.with_nm(|bus, nm| nm.remove_vpn(bus, path))
    }

    pub fn sign_in_vpn(&mut self, path: &str, user: &str, password: &str) -> io::Result<()> {
        self.with_nm(|bus, nm| nm.sign_in_vpn(bus, path, user, password))
    }

    /// Turns the hotspot on, named after the computer the first time.
    pub fn set_hotspot(&mut self, on: bool) -> io::Result<()> {
        let name: String = match self.hostname.trim() {
            "" | "Unavailable" | "localhost" => "Crystal".into(),
            name => name.chars().take(32).collect(),
        };
        self.with_nm(|bus, nm| nm.set_hotspot(bus, on, &name))
    }

    pub fn configure_hotspot(&mut self, name: &str, password: &str) -> io::Result<()> {
        self.with_nm(|bus, nm| nm.configure_hotspot(bus, name, password))
    }

    /// Imports a WireGuard, OpenVPN, or Cisco file in the background.
    pub fn import_vpn(&mut self, path: std::path::PathBuf) -> io::Result<()> {
        if self.vpn_import.is_some() {
            return Ok(());
        }
        self.vpn_status = Some("Adding the VPN…".into());
        match start_vpn_import(path) {
            Ok(import) => {
                self.vpn_import = Some(import);
                Ok(())
            }
            Err(error) => {
                self.vpn_status = None;
                Err(error)
            }
        }
    }

    pub fn disconnect_wifi(&mut self) -> io::Result<()> {
        self.with_bus(|bus, hardware| match &mut hardware.wifi {
            Some(nm) => nm.disconnect(bus),
            None => Ok(()),
        })
    }

    pub fn forget_wifi(&mut self, ssid: &str) -> io::Result<()> {
        self.with_bus(|bus, hardware| match &mut hardware.wifi {
            Some(nm) => nm.forget(bus, ssid),
            None => Ok(()),
        })
    }

    pub fn bluetooth_device(&mut self, path: &str, action: DeviceAction) -> io::Result<()> {
        self.with_bus(|bus, hardware| {
            let Some(bluetooth) = &mut hardware.bluetooth else {
                return Ok(());
            };
            match action {
                DeviceAction::Toggle => {
                    if bluetooth
                        .device(path)
                        .is_some_and(|device| device.connected)
                    {
                        bluetooth.disconnect(bus, path)
                    } else {
                        bluetooth.connect(bus, path)
                    }
                }
                DeviceAction::Remove => bluetooth.remove(bus, path),
            }
        })
    }

    pub fn answer_agent(&mut self, accept: bool, text: Option<&str>) -> io::Result<()> {
        self.with_bus(|bus, hardware| {
            let Some(bluetooth) = &mut hardware.bluetooth else {
                return Ok(());
            };
            if accept {
                bluetooth.accept(bus, text)
            } else {
                bluetooth.reject(bus)
            }
        })
    }

    pub fn set_timezone(&mut self, zone: &str) -> io::Result<()> {
        self.with_bus(|bus, hardware| match &mut hardware.timedate {
            Some(timedate) => timedate.set_timezone(bus, zone),
            None => Err(io::Error::other("timedated is unavailable")),
        })
    }

    pub fn set_ntp(&mut self, on: bool) -> io::Result<()> {
        self.with_bus(|bus, hardware| match &mut hardware.timedate {
            Some(timedate) => timedate.set_ntp(bus, on),
            None => Err(io::Error::other("timedated is unavailable")),
        })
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
        self.native_mode
            .clone()
            .unwrap_or_else(|| format!("{} × {}", self.viewport.0, self.viewport.1))
    }

    /// Ethernet state, preferring NetworkManager's view of the primary
    /// connection.
    pub fn ethernet(&self) -> &str {
        if self
            .wifi
            .as_ref()
            .is_some_and(|nm| nm.primary == Primary::Wired)
            || self.links.iter().any(|link| link.ethernet && link.up)
        {
            "Connected"
        } else if self.links.iter().any(|link| link.ethernet) {
            "Cable unplugged"
        } else {
            "No Ethernet port"
        }
    }

    pub fn primary(&self) -> String {
        match self.wifi.as_ref().map(|nm| &nm.primary) {
            Some(Primary::Wifi(ssid)) => format!("Wi-Fi · {ssid}"),
            Some(Primary::Wired) => "Ethernet".into(),
            Some(Primary::Other(name)) => name.clone(),
            _ => "Offline".into(),
        }
    }

    pub fn address(&self) -> String {
        self.links
            .iter()
            .filter(|link| link.up)
            .flat_map(|link| &link.addresses)
            .filter(|ip| !ip.is_loopback())
            .max_by_key(|ip| ip.is_ipv4())
            .map_or_else(|| "—".into(), ToString::to_string)
    }

    fn read_power(&mut self) {
        if self.page == Some(Page::Battery) {
            static EFFICIENCY_CORES: OnceLock<usize> = OnceLock::new();
            self.battery = power::battery();
            self.charge_limit = power::charge_limit();
            self.platform_profile = power::platform_profile();
            self.efficiency_cores =
                *EFFICIENCY_CORES.get_or_init(crystal_sys::process::efficiency_core_count);
        }
        if self.page == Some(Page::Display) {
            self.brightness = power::brightness();
        }
    }

    pub fn sources<'a>(&'a self, sources: &mut SourceSet<'a>) {
        if let Some(bus) = &self.bus {
            sources.push(Source::new(BUS, bus.as_fd()));
        }
        if let Some(rfkill) = &self.rfkill {
            sources.push(Source::new(RFKILL, rfkill.as_fd()));
        }
        if let Some(monitor) = &self.routes {
            sources.push(Source::new(ROUTE, monitor.as_fd()));
        }
        if let Some(events) = &self.power_events {
            sources.push(Source::new(POWER, events.as_fd()));
        }
        if let Some(events) = &self.pulse_events {
            sources.push(Source::new(PULSE, events.as_fd()));
        }
        if let Some(storage) = &self.storage {
            sources.push(Source::new(STORAGE, storage.as_fd()));
        }
        if let Some(updates) = &self.updates {
            sources.push(Source::new(UPDATES, updates.as_fd()));
        }
        if let Some(loader) = &self.apps_loader {
            sources.push(Source::new(APPS, loader.as_fd()));
        }
        if let Some(import) = &self.vpn_import {
            sources.push(Source::new(VPN_IMPORT, import.as_fd()));
        }
        if let Some(meter) = &self.meter {
            sources.push(Source::new(METER, meter.as_fd()));
        }
        if let Some(defaults) = &self.defaults {
            let (loader, job) = defaults.fds();
            if let Some(fd) = loader {
                sources.push(Source::new(DEFAULTS, fd));
            }
            if let Some(fd) = job {
                sources.push(Source::new(DEFAULTS_JOB, fd));
            }
        }
        if let Some(power) = &self.power {
            let (loader, job) = power.fds();
            if let Some(fd) = loader {
                sources.push(Source::new(POWER_POLICY, fd));
            }
            if let Some(fd) = job {
                sources.push(Source::new(POWER_JOB, fd));
            }
        }
        if let Some(printing) = &self.printing {
            for (id, fd) in [PRINTING, PRINTING_JOB, PRINTING_BUS]
                .into_iter()
                .zip(printing.fds())
            {
                if let Some(fd) = fd {
                    sources.push(Source::new(id, fd));
                }
            }
        }
        if let Some(privacy) = &self.privacy {
            let (loader, job) = privacy.fds();
            if let Some(fd) = loader {
                sources.push(Source::new(PRIVACY, fd));
            }
            if let Some(fd) = job {
                sources.push(Source::new(PRIVACY_JOB, fd));
            }
        }
        if let Some(thunderbolt) = &self.thunderbolt {
            let (loader, job) = thunderbolt.fds();
            if let Some(fd) = loader {
                sources.push(Source::new(THUNDERBOLT, fd));
            }
            if let Some(fd) = job {
                sources.push(Source::new(THUNDERBOLT_JOB, fd));
            }
        }
        if let Some(firmware) = &self.firmware {
            let (loader, job) = firmware.fds();
            if let Some(fd) = loader {
                sources.push(Source::new(FIRMWARE, fd));
            }
            if let Some(fd) = job {
                sources.push(Source::new(FIRMWARE_JOB, fd));
            }
        }
        if let Some(fingerprint) = &self.fingerprint {
            for (id, fd) in [FINGERPRINT, FINGERPRINT_JOB, FINGERPRINT_ENROL]
                .into_iter()
                .zip(fingerprint.fds())
            {
                if let Some(fd) = fd {
                    sources.push(Source::new(id, fd));
                }
            }
        }
        if let Some(accounts) = &self.accounts {
            let (loader, job) = accounts.fds();
            if let Some(fd) = loader {
                sources.push(Source::new(ACCOUNTS, fd));
            }
            if let Some(fd) = job {
                sources.push(Source::new(ACCOUNT_JOB, fd));
            }
        }
    }

    pub fn ready(&mut self, id: u32) -> Redraw {
        let changed = match id {
            BUS => self.bus_ready(),
            DEFAULTS | DEFAULTS_JOB => self
                .defaults
                .as_mut()
                .is_some_and(crate::defaults::Defaults::ready),
            POWER_POLICY | POWER_JOB => self.power.as_mut().is_some_and(crate::power::Power::ready),
            PRINTING | PRINTING_JOB | PRINTING_BUS => self
                .printing
                .as_mut()
                .is_some_and(crate::printing::Printing::ready),
            PRIVACY | PRIVACY_JOB => self
                .privacy
                .as_mut()
                .is_some_and(crate::privacy::Privacy::ready),
            THUNDERBOLT | THUNDERBOLT_JOB => self
                .thunderbolt
                .as_mut()
                .is_some_and(crate::thunderbolt::Thunderbolt::ready),
            FIRMWARE | FIRMWARE_JOB => self
                .firmware
                .as_mut()
                .is_some_and(crate::firmware::Firmware::ready),
            FINGERPRINT | FINGERPRINT_JOB | FINGERPRINT_ENROL => self
                .fingerprint
                .as_mut()
                .is_some_and(crate::fingerprint::Fingerprint::ready),
            ACCOUNTS | ACCOUNT_JOB => self
                .accounts
                .as_mut()
                .is_some_and(crate::accounts::Accounts::ready),
            RFKILL => match self.rfkill.as_mut().map(Rfkill::read) {
                Some(Ok(changed)) => changed,
                Some(Err(_)) => {
                    self.rfkill = None;
                    true
                }
                None => false,
            },
            ROUTE => match self.routes.as_mut().map(route::Monitor::changed) {
                Some(Ok(true)) => {
                    self.links = route::links().unwrap_or_default();
                    true
                }
                Some(Err(_)) => {
                    self.routes = None;
                    false
                }
                _ => false,
            },
            POWER => {
                let mut changed = false;
                for _ in 0..64 {
                    match self.power_events.as_mut().map(uevent::UeventSocket::read) {
                        Some(Ok(Some(event))) => {
                            changed |= (event.subsystem == "power_supply"
                                && self.page == Some(Page::Battery))
                                || (event.subsystem == "backlight"
                                    && self.page == Some(Page::Display))
                        }
                        Some(Err(_)) => {
                            self.power_events = None;
                            break;
                        }
                        _ => break,
                    }
                }
                if changed {
                    self.read_power();
                }
                changed
            }
            PULSE => {
                let (mut changed, mut cards) = (false, false);
                // Drain every queued event, then read the mixer once.
                for _ in 0..64 {
                    match self
                        .pulse_events
                        .as_mut()
                        .map(pulse::Subscription::next_change)
                    {
                        Some(Ok(Some(change))) => {
                            changed = true;
                            cards |= change == pulse::Change::Card;
                        }
                        Some(Ok(None)) => {}
                        Some(Err(_)) => {
                            self.pulse_events = None;
                            break;
                        }
                        None => break,
                    }
                    if !self.pulse_events.as_ref().is_some_and(readable) {
                        break;
                    }
                }
                if cards {
                    self.read_cards();
                }
                if changed || self.pulse_events.is_none() {
                    self.read_mixer();
                    true
                } else {
                    false
                }
            }
            METER => {
                let mut changed = false;
                // Keep only the newest of any queued peaks.
                for _ in 0..16 {
                    match self.meter.as_mut().map(pulse::LevelMeter::read) {
                        Some(Ok(Some(peak))) => {
                            changed |= self.level != Some(peak);
                            self.level = Some(peak);
                        }
                        Some(Ok(None)) => {}
                        Some(Err(_)) => {
                            self.meter = None;
                            self.level = None;
                            changed = true;
                            break;
                        }
                        None => break,
                    }
                    if !self.meter.as_ref().is_some_and(readable) {
                        break;
                    }
                }
                changed
            }
            STORAGE => match self
                .storage
                .as_mut()
                .map(crate::storage::Storage::poll_ready)
            {
                Some((changed, status)) => {
                    if status.is_some() {
                        self.storage_status = status;
                    }
                    changed
                }
                None => false,
            },
            UPDATES => match self
                .updates
                .as_mut()
                .map(crate::updates::Updates::poll_ready)
            {
                Some((changed, status)) => {
                    if status.is_some() {
                        self.updates_status = status;
                    }
                    changed
                }
                None => false,
            },
            VPN_IMPORT => match self.vpn_import.as_ref().and_then(Task::take) {
                Some(outcome) => {
                    self.vpn_import = None;
                    self.vpn_status = Some(outcome.unwrap_or_else(|error| error));
                    true
                }
                None => false,
            },
            APPS => {
                if let Some(apps) = self.apps_loader.as_ref().and_then(Task::take) {
                    self.apps = apps;
                    self.apps_loader = None;
                    true
                } else {
                    false
                }
            }
            _ => false,
        };
        if changed { Redraw::View } else { Redraw::None }
    }

    fn bus_ready(&mut self) -> bool {
        let Some(mut bus) = self.bus.take() else {
            return false;
        };
        let messages = match bus.receive() {
            Ok(messages) => messages,
            Err(error) => {
                self.bus_error = Some(format!("The system bus disconnected: {error}"));
                self.wifi = None;
                self.bluetooth = None;
                self.timedate = None;
                return true;
            }
        };
        let mut changed = false;
        for message in &messages {
            if let Some(nm) = &mut self.wifi {
                changed |= nm.handle(&mut bus, message).unwrap_or(false);
            }
            if let Some(bluetooth) = &mut self.bluetooth {
                changed |= bluetooth.handle(&mut bus, message).unwrap_or(false);
            }
            if let Some(timedate) = &mut self.timedate {
                changed |= timedate.handle(message);
            }
        }
        if changed && self.page == Some(Page::DateTime) {
            self.read_clock();
        }
        self.bus = Some(bus);
        changed
    }
}

impl Drop for Hardware {
    fn drop(&mut self) {
        self.close();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceAction {
    Toggle,
    Remove,
}

fn readable(source: &impl AsFd) -> bool {
    let mut fds = [crystal_sys::poll::PollFd::readable(source.as_fd())];
    crystal_sys::poll::wait(&mut fds, Some(std::time::Duration::ZERO)).unwrap_or(0) > 0
}

/// The position in a slot key such as `app_volume_3`.
fn slot(key: &str, prefix: &str) -> Option<usize> {
    key.strip_prefix(prefix)?.parse().ok()
}

/// A balance slider's 0–100 as −100 (left) … 100 (right), snapped to the
/// centre near it.
fn balance(level: u32) -> i32 {
    let balance = level.min(100) as i32 * 2 - 100;
    if balance.abs() <= 4 { 0 } else { balance }
}

fn sink_state(device: &pulse::AudioDevice) -> pulse::SinkState {
    pulse::SinkState {
        index: device.index,
        name: device.name.clone(),
        volumes: device.volumes.clone(),
        muted: device.muted,
    }
}

/// Connected DRM connectors, the internal panel first.
fn connected_connectors() -> Option<Vec<std::path::PathBuf>> {
    let mut connectors: Vec<_> = std::fs::read_dir("/sys/class/drm")
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            std::fs::read_to_string(path.join("status")).is_ok_and(|s| s.trim() == "connected")
        })
        .collect();
    // The internal panel first.
    connectors.sort_by_key(|path| !path.to_string_lossy().contains("eDP"));
    Some(connectors)
}

/// The built-in panel's native mode, from the kernel's connector list.
fn native_mode() -> Option<String> {
    let connectors = connected_connectors()?;
    let modes = std::fs::read_to_string(connectors.first()?.join("modes")).ok()?;
    let (width, height) = modes.lines().next()?.split_once('x')?;
    Some(format!("{width} × {height}"))
}

/// The display Crystal drives (the first connected one, as the
/// compositor picks it), from the kernel's EDID copy.
fn display_edid() -> Option<crystal_renderer::color::EdidInfo> {
    let connectors = connected_connectors()?;
    let bytes = std::fs::read(connectors.first()?.join("edid")).ok()?;
    crystal_renderer::color::parse_edid(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crystal_sys::poll::{PollFd, wait};

    #[test]
    fn unsupported_vpn_file_does_not_leave_a_pending_import() {
        let mut hardware = Hardware::default();
        let error = hardware.import_vpn("office.zip".into()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(hardware.vpn_import.is_none());
        assert!(hardware.vpn_status.is_none());
    }

    #[test]
    fn vpn_worker_completion_reports_the_outcome_and_retires_the_source() {
        let mut hardware = Hardware::default();
        for outcome in [
            Ok("Added Office.".to_owned()),
            Err("Could not import the VPN".to_owned()),
        ] {
            let message = outcome.as_ref().unwrap_or_else(|error| error).clone();
            hardware.vpn_import = Some(Task::spawn("test-vpn-import", move || outcome).unwrap());

            {
                let mut sources = SourceSet::new();
                hardware.sources(&mut sources);
                let source = sources
                    .iter()
                    .find(|source| source.id == VPN_IMPORT)
                    .unwrap();
                let mut fds = [PollFd::readable(source.fd)];
                assert_eq!(wait(&mut fds, Some(Duration::from_secs(3))).unwrap(), 1);
            }
            assert_eq!(hardware.ready(VPN_IMPORT), Redraw::View);
            assert_eq!(hardware.vpn_status.as_deref(), Some(message.as_str()));
            let mut sources = SourceSet::new();
            hardware.sources(&mut sources);
            assert!(sources.iter().all(|source| source.id != VPN_IMPORT));
            assert_eq!(hardware.ready(VPN_IMPORT), Redraw::None);
        }
    }
}
