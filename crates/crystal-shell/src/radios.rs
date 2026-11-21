//! The shell's view of Wi-Fi, Bluetooth, and the backlight on one
//! system-bus connection. It follows only NetworkManager's manager object
//! and BlueZ's adapter, so access-point and device chatter never wakes the
//! shell. Quick Settings, the tray, and Refract share this state: each
//! switches the service, and every surface follows its signals.
use crystal_sys::fd::{AsFd, BorrowedFd};
use crystal_sys::rfkill::{RadioKind, Rfkill};
use crystal_ui::dbus::bluez::Bluetooth;
use crystal_ui::dbus::nm::{NetworkManager, Primary};
use crystal_ui::dbus::{Bus, BusKind};
use std::io;

pub struct Radios {
    bus: Option<Bus>,
    pub wifi: NetworkManager,
    pub bluetooth: Bluetooth,
}

impl Radios {
    pub fn open() -> Self {
        let mut radios = Self {
            bus: None,
            wifi: NetworkManager::light(),
            bluetooth: Bluetooth::light(),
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
        }
        changed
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
