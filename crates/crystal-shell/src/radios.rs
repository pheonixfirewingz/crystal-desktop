//! The shell's view of Wi-Fi, Bluetooth, and the backlight on one
//! system-bus connection. It follows only NetworkManager's manager object
//! and BlueZ's adapter, so access-point and device chatter never wakes the
//! shell. Quick Settings, the tray, and Refract share this state: each
//! switches the service, and every surface follows its signals.
//!
//! It also listens for boltd's `DeviceAdded`, so a Thunderbolt or USB4
//! device that waits for approval raises a notification, and serves as
//! GeoClue's agent ([`crate::geo_agent`]).
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::rfkill::{RadioKind, Rfkill};
use crystal_ui::dbus::bluez::Bluetooth;
use crystal_ui::dbus::nm::{Hotspot, LinkState, NetworkManager, Primary, Vpn};
use crystal_ui::dbus::{Bus, BusKind, Kind, Value};
use std::io;

const BOLT: &str = "org.freedesktop.bolt";
const BOLT_MANAGER: &str = "org.freedesktop.bolt1.Manager";
const BOLT_DEVICE: &str = "org.freedesktop.bolt1.Device";
/// Device lookups in flight at most.
const MAX_BOLT_LOOKUPS: usize = 8;

pub struct Radios {
    bus: Option<Bus>,
    pub wifi: NetworkManager,
    pub bluetooth: Bluetooth,
    /// `GetAll` calls for newly added Thunderbolt devices.
    bolt_lookups: Vec<u32>,
    /// Names of Thunderbolt devices that wait for approval, until shown.
    pub thunderbolt_waiting: Vec<String>,
    pub geo_agent: crate::geo_agent::GeoAgent,
}

impl Radios {
    pub fn open(location: bool) -> Self {
        let mut radios = Self {
            bus: None,
            wifi: NetworkManager::light(),
            bluetooth: Bluetooth::light(),
            bolt_lookups: Vec::new(),
            thunderbolt_waiting: Vec::new(),
            geo_agent: crate::geo_agent::GeoAgent::new(location),
        };
        radios.connect();
        radios
    }

    fn connect(&mut self) {
        self.wifi = NetworkManager::light();
        self.bluetooth = Bluetooth::light();
        self.bus = Bus::open(BusKind::System)
            .and_then(|mut bus| {
                self.wifi.start(&mut bus)?;
                self.bluetooth.start(&mut bus)?;
                bus.add_match(&format!(
                    "type='signal',sender='{BOLT}',interface='{BOLT_MANAGER}',member='DeviceAdded'"
                ))?;
                self.geo_agent.start(&mut bus)?;
                Ok(bus)
            })
            .map_err(|error| eprintln!("crystal-shell: system bus unavailable: {error}"))
            .ok();
    }

    /// Reconnects after the bus went away (called once a minute).
    pub fn reconnect_if_lost(&mut self) -> bool {
        if self.bus.is_some() {
            return false;
        }
        self.connect();
        self.bus.is_some()
    }

    pub fn fd(&self) -> Option<BorrowedFd<'_>> {
        self.bus.as_ref().map(AsFd::as_fd)
    }

    /// Handles readable bus data; returns whether anything shown changed.
    pub fn ready(&mut self) -> bool {
        let Some(bus) = &mut self.bus else {
            return false;
        };
        let messages = match bus.receive() {
            Ok(messages) => messages,
            Err(error) => {
                eprintln!("crystal-shell: system bus lost: {error}");
                self.bus = None;
                self.wifi = NetworkManager::light();
                self.bluetooth = Bluetooth::light();
                return true;
            }
        };
        let mut changed = false;
        for message in &messages {
            changed |= self.wifi.handle(bus, message).unwrap_or(false);
            changed |= self.bluetooth.handle(bus, message).unwrap_or(false);
            self.geo_agent.handle(bus, message);
            changed |= bolt(
                &mut self.bolt_lookups,
                &mut self.thunderbolt_waiting,
                bus,
                message,
            );
        }
        // A hotspot with nothing left to share would keep Wi-Fi from its
        // network.
        if changed && let Err(error) = self.wifi.stop_stranded_hotspot(bus) {
            eprintln!("crystal-shell: cannot stop the hotspot: {error}");
        }
        changed
    }

    /// Sends finished GeoClue answers; returns whether an app asked for
    /// the location for the first time.
    pub fn geo_agent_ready(&mut self) -> bool {
        match &mut self.bus {
            Some(bus) => self.geo_agent.ready(bus),
            None => false,
        }
    }

    /// Follows Location services.
    pub fn set_location(&mut self, on: bool) {
        if let Some(bus) = &mut self.bus {
            self.geo_agent.set_enabled(bus, on);
        }
    }

    /// Wi-Fi's switch, when NetworkManager answers.
    pub fn wifi_on(&self) -> Option<bool> {
        self.wifi.present.then(|| self.wifi.enabled())
    }

    /// Bluetooth's switch, when an adapter is present.
    pub fn bluetooth_on(&self) -> Option<bool> {
        (self.bluetooth.present && self.bluetooth.has_adapter()).then_some(self.bluetooth.powered)
    }

    /// The primary connection: an SSID, `Wired`, a profile name, or
    /// offline. `None` without NetworkManager.
    pub fn network(&self) -> Option<Option<String>> {
        self.wifi.present.then(|| match &self.wifi.primary {
            Primary::Wifi(ssid) => Some(ssid.clone()),
            Primary::Wired => Some("Wired".into()),
            Primary::Other(name) => Some(name.clone()),
            Primary::None => None,
        })
    }

    pub fn set_wifi(&mut self, on: bool) -> io::Result<()> {
        if on {
            unblock(RadioKind::Wlan)?;
        }
        match &mut self.bus {
            Some(bus) if self.wifi.present => self.wifi.set_enabled(bus, on),
            _ => Ok(()),
        }
    }

    /// The VPN Quick Settings switches: the one that is up, else the one
    /// named `preferred` (the last turned on), else the first.
    pub fn vpn(&self, preferred: &str) -> Option<&Vpn> {
        let vpns = self.wifi.vpns();
        self.wifi
            .vpn_active()
            .or_else(|| vpns.iter().find(|vpn| vpn.id == preferred))
            .or_else(|| vpns.first())
    }

    /// The VPN is up or coming up.
    pub fn vpn_on(&self) -> bool {
        self.wifi.vpn_active().is_some()
    }

    /// Turns the VPN Quick Settings shows on or off; returns its name when
    /// it was turned on.
    pub fn toggle_vpn(&mut self, preferred: &str) -> io::Result<Option<String>> {
        let Some(vpn) = self.vpn(preferred).cloned() else {
            return Ok(None);
        };
        let Some(bus) = &mut self.bus else {
            return Ok(None);
        };
        let on = vpn.state == LinkState::Off;
        self.wifi.set_vpn(bus, &vpn.path, on)?;
        Ok(on.then_some(vpn.id))
    }

    pub fn hotspot(&self) -> Option<&Hotspot> {
        self.wifi.hotspot()
    }

    pub fn toggle_hotspot(&mut self) -> io::Result<()> {
        let on = self
            .wifi
            .hotspot()
            .is_some_and(|hotspot| hotspot.state == LinkState::Off);
        match &mut self.bus {
            Some(bus) => self.wifi.set_hotspot(bus, on, ""),
            None => Ok(()),
        }
    }

    pub fn set_bluetooth(&mut self, on: bool) -> io::Result<()> {
        match &mut self.bus {
            Some(bus) if self.bluetooth.present => self.bluetooth.set_powered(bus, on),
            _ if on => unblock(RadioKind::Bluetooth),
            _ => Ok(()),
        }
    }

    pub fn set_brightness(&mut self, percent: u8) -> io::Result<()> {
        crystal_ui::dbus::system::set_brightness(self.bus.as_mut(), percent)
    }
}

/// Lifts a soft rfkill block (airplane mode) so a switch works at once.
fn unblock(kind: RadioKind) -> io::Result<()> {
    let mut rfkill = match Rfkill::open() {
        Ok(rfkill) => rfkill,
        Err(_) => return Ok(()),
    };
    if rfkill
        .radios()
        .iter()
        .any(|radio| radio.kind == kind && radio.soft_blocked)
    {
        rfkill.set_blocked(Some(kind), false)?;
    }
    Ok(())
}

/// Looks up each added Thunderbolt device and keeps the ones waiting
/// for approval.
fn bolt(
    lookups: &mut Vec<u32>,
    waiting: &mut Vec<String>,
    bus: &mut Bus,
    message: &crystal_ui::dbus::Message,
) -> bool {
    if message.is_signal(BOLT_MANAGER, "DeviceAdded") {
        if let Some(path) = message.args.first().and_then(Value::as_str)
            && lookups.len() < MAX_BOLT_LOOKUPS
            && let Ok(serial) = bus.get_all(BOLT, path, BOLT_DEVICE)
        {
            lookups.push(serial);
        }
        return false;
    }
    let Some(index) = message
        .reply_serial
        .and_then(|serial| lookups.iter().position(|s| *s == serial))
    else {
        return false;
    };
    lookups.swap_remove(index);
    let Some(properties) = message
        .args
        .first()
        .filter(|_| message.kind == Some(Kind::Return))
    else {
        return false;
    };
    let text = |key| properties.get(key).and_then(Value::as_str).unwrap_or("");
    let stored = properties.get("Stored").and_then(Value::as_bool) == Some(true);
    if text("Status") != "connected" || stored || text("Type") == "host" {
        return false;
    }
    let name = match (text("Vendor"), text("Name")) {
        ("", name) => name.to_owned(),
        (vendor, name) if name.starts_with(vendor) => name.to_owned(),
        (vendor, name) => format!("{vendor} {name}"),
    };
    if waiting.len() < MAX_BOLT_LOOKUPS {
        waiting.push(name.trim().chars().take(80).collect());
    }
    true
}
